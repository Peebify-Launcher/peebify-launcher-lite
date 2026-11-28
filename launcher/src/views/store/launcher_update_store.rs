// ------------ Launcher Update Store ------------
// The update (or rollback) the backend has downloaded and checked, installing it now or on its own when nothing is
// running, checking again, and the cards that offer it and its release page.

use std::collections::HashSet;
use std::rc::Rc;

use serde_json::Value;

use super::modal_store::{self, Confirm};
use super::notifications_store::{Notice, NotifType};
use super::ui_store::View;
use super::{Changed, Stores};
use crate::views::app::{Cx, Screens};
use crate::views::data::settings::SettingsCategory;
use crate::views::lib::download::is_active_job;
use crate::views::lib::hooks::now_ms;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::launcher_update::{
    check_launcher_update, get_launcher_update_state, update_info, updater_auto_install, updater_install_and_restart,
    AutoInstall, UpdateInfo, UpdatePhase, UpdateSnapshot,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub info: UpdateInfo,
    pub is_downgrade: bool,
}

// ------------ The Store ------------
// Besides what the Launcher tab shows, the versions held back from installing on their own and those used up.
// Also the rollback cards closed, and two counters that drop answers made stale by a newer change or announcement.

#[derive(Default)]
pub struct LauncherUpdateStore {
    pub status: UpdatePhase,
    pub offer: Option<Offer>,
    pub ready_version: Option<String>,
    pub error: String,
    pub installing: bool,
    pub checking: bool,
    pub auto_restart_version: Option<String>,
    pub ready_card_version: Option<String>,
    pub rollback_card_version: Option<String>,
    change_seq: u64,
    announce_seq: u64,
    auto_install_in_flight: bool,
    held: HashSet<String>,
    exhausted: HashSet<String>,
    dismissed_rollbacks: HashSet<String>,
}

// Marks the launcher update as changed.
fn mark(stores: &mut Stores) {
    stores.changed.insert(Changed::LAUNCHER_UPDATE);
}

// Tells whether the user chose automatic launcher updates.
fn auto_behavior(stores: &Stores) -> bool {
    stores.settings.value("updateBehavior") == "auto"
}

// Holds a version back from installing on its own and shows its manual install card with the error.
fn hold_for_manual_install(stores: &mut Stores, version: &str, error: Option<String>) {
    let update = &mut stores.launcher_update;
    update.held.insert(version.to_string());
    update.change_seq += 1;
    update.status = UpdatePhase::Error;
    update.error = error
        .filter(|error| !error.is_empty())
        .unwrap_or_else(|| tv("stores.launcherUpdate.manualInstall", &[("version", Arg::Text(version.to_string()))]));
    if update.auto_restart_version.as_deref() == Some(version) {
        update.auto_restart_version = None;
    }
    update.ready_card_version = Some(version.to_string());
    mark(stores);
}

// Notes that a version's automatic tries are used up, holding it for a manual install once when on auto.
fn note_exhausted(stores: &mut Stores, version: &str) {
    if !stores.launcher_update.exhausted.insert(version.to_string()) {
        return;
    }
    if stores.launcher_update.auto_restart_version.as_deref() == Some(version) {
        dismiss_auto_restart(stores);
    }
    if stores.launcher_update.held.contains(version) || !auto_behavior(stores) {
        return;
    }
    hold_for_manual_install(stores, version, None);
}

// Posts an error notice unless the launcher settings are open and already show it.
fn notice_unless_shown(stores: &mut Stores, title: String, error: String) {
    let in_settings =
        stores.ui.active_view == View::Settings && stores.session.settings_cat == SettingsCategory::Launcher;
    if in_settings {
        return;
    }
    stores.notifications.push(Notice::new(NotifType::Error, title, error), now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// Builds the offer for a state read, keeping the current one when it is the same version.
fn offer_from_snapshot(stores: &Stores, s: &UpdateSnapshot) -> Option<Offer> {
    let version = s.version.as_ref()?;
    if let Some(current) = stores.launcher_update.offer.as_ref().filter(|offer| offer.info.version == *version) {
        return Some(current.clone());
    }
    let info = UpdateInfo {
        version: version.clone(),
        current_version: stores.ui.app_version.clone(),
        url: s.url.clone().unwrap_or_default(),
        is_downgrade: Some(s.is_downgrade),
        rollback_allowed: s.is_downgrade.then_some(true),
    };
    Some(Offer { info, is_downgrade: s.is_downgrade })
}

// Sets the version that is ready to install, marking a change only when it differs.
pub fn mark_update_ready(stores: &mut Stores, version: Option<String>) {
    if stores.launcher_update.ready_version != version {
        stores.launcher_update.ready_version = version;
        mark(stores);
    }
}

// Shows the rollback card for a version unless the user already closed it.
fn show_rollback(stores: &mut Stores, version: Option<String>) {
    let next = version.filter(|version| !stores.launcher_update.dismissed_rollbacks.contains(version));
    if stores.launcher_update.rollback_card_version != next {
        stores.launcher_update.rollback_card_version = next;
        mark(stores);
    }
}

// Tells whether a game, download or mod install is running, so a restart must wait or ask.
pub fn launcher_busy(stores: &Stores) -> bool {
    let (games, mods) = (&stores.games, &stores.mods);
    !games.running.is_empty()
        || !games.launching.is_empty()
        || stores.queue.jobs.iter().any(is_active_job)
        || !mods.installing.is_empty()
        || mods.progress.is_some()
}

// Tells whether a version may install on its own: on auto, not held, used up or a downgrade.
pub fn can_auto_install(stores: &Stores, version: &str) -> bool {
    let update = &stores.launcher_update;
    !update.auto_install_in_flight
        && !update.installing
        && !update.held.contains(version)
        && !update.exhausted.contains(version)
        && !update.offer.as_ref().is_some_and(|offer| offer.is_downgrade)
        && auto_behavior(stores)
}

// ------------ Reading the State ------------

// Takes a state read unless a change came since it was asked, keeping a held version's error.
pub fn hydrated(stores: &mut Stores, seq: u64, snapshot: Option<UpdateSnapshot>) {
    let Some(s) = snapshot.filter(|_| seq == stores.launcher_update.change_seq) else {
        return;
    };
    let ready = s.state == UpdatePhase::Ready;
    mark_update_ready(stores, s.version.clone().filter(|_| ready && !s.is_downgrade));
    show_rollback(stores, s.version.clone().filter(|_| ready && s.is_downgrade));
    let offer = offer_from_snapshot(stores, &s);
    let update = &mut stores.launcher_update;
    let held = s.version.as_ref().is_some_and(|version| update.held.contains(version));
    update.status = if held && update.status == UpdatePhase::Error { UpdatePhase::Error } else { s.state };
    if offer.is_none() {
        update.ready_card_version = None;
    }
    update.offer = offer;
    update.error = match (&s.state, s.error.clone()) {
        (UpdatePhase::Error, error) => error.unwrap_or_else(|| update.error.clone()),
        _ if held => update.error.clone(),
        _ => String::new(),
    };
    mark(stores);
    if let Some(version) = s.version.filter(|_| s.auto_exhausted && ready) {
        note_exhausted(stores, &version);
    }
}

// Reads the update state from the backend, then runs the follow-up.
pub fn hydrate(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static) {
    let seq = cx.stores.launcher_update.change_seq;
    get_launcher_update_state(cx, move |cx, screens, snapshot| {
        hydrated(cx.stores, seq, snapshot);
        then(cx, screens);
    });
}

// ------------ Installing and Checking ------------
// Installing now, Check now (Try again after a failure, which installs when an update is already waiting), and the
// automatic install once nothing is running. A restart while something runs asks first.

// Installs the update and restarts, showing an error notice if it could not start.
pub fn install(cx: &mut Cx<'_>) {
    let update = &mut cx.stores.launcher_update;
    if update.installing {
        return;
    }
    update.change_seq += 1;
    update.installing = true;
    update.error.clear();
    mark(cx.stores);
    updater_install_and_restart(cx, |cx, _, result| {
        let Err(error) = result else {
            return;
        };
        let update = &mut cx.stores.launcher_update;
        update.change_seq += 1;
        update.installing = false;
        update.status = UpdatePhase::Error;
        update.error = error.clone();
        mark(cx.stores);
        if !error.is_empty() {
            notice_unless_shown(cx.stores, t("stores.launcherUpdate.startFailed"), error);
        }
    });
}

// Checks for a launcher update now, unless one is checking or installing, then reads the state again.
pub fn check_now(cx: &mut Cx<'_>) {
    let update = &mut cx.stores.launcher_update;
    if update.checking || update.installing {
        return;
    }
    update.change_seq += 1;
    update.checking = true;
    mark(cx.stores);
    check_launcher_update(cx, |cx, _, result| {
        let update = &mut cx.stores.launcher_update;
        update.checking = false;
        if let Err(error) = result {
            update.change_seq += 1;
            update.status = UpdatePhase::Error;
            update.error = error;
            mark(cx.stores);
            return;
        }
        mark(cx.stores);
        hydrate(cx, |_, _| {});
    });
}

// Restarts to install when an offer is ready, or checks for an update again.
pub fn retry(cx: &mut Cx<'_>) {
    if cx.stores.launcher_update.offer.is_some() {
        restart_for_update(cx);
    } else {
        check_now(cx);
    }
}

// Installs the ready update on its own when allowed and idle, holding it for manual install on failure.
pub fn auto_install(cx: &mut Cx<'_>) {
    let version = cx.stores.launcher_update.ready_version.clone();
    let Some(version) = version.filter(|version| can_auto_install(cx.stores, version) && !launcher_busy(cx.stores))
    else {
        cx.stores.launcher_update.auto_restart_version = None;
        mark(cx.stores);
        return;
    };
    cx.stores.launcher_update.auto_install_in_flight = true;
    updater_auto_install(cx, move |cx, _, outcome| {
        if outcome == AutoInstall::Started {
            return;
        }
        let update = &mut cx.stores.launcher_update;
        update.auto_restart_version = None;
        update.auto_install_in_flight = false;
        mark(cx.stores);
        let error = match outcome {
            AutoInstall::Deferred { exhausted: false } | AutoInstall::Started => return,
            AutoInstall::Deferred { exhausted: true } => {
                cx.stores.launcher_update.exhausted.insert(version.clone());
                None
            }
            AutoInstall::Failed(error) => error,
        };
        hold_for_manual_install(cx.stores, &version, error);
    });
}

// Shows the automatic restart countdown for a version once a fresh read confirms it is still due.
pub fn announce_auto_restart(cx: &mut Cx<'_>, version: &str) {
    let update = &cx.stores.launcher_update;
    if update.auto_restart_version.as_deref() == Some(version) || !can_auto_install(cx.stores, version) {
        return;
    }
    cx.stores.launcher_update.announce_seq += 1;
    let (seq, version) = (cx.stores.launcher_update.announce_seq, version.to_string());
    get_launcher_update_state(cx, move |cx, _, snapshot| {
        let stores = &mut *cx.stores;
        if seq != stores.launcher_update.announce_seq {
            return;
        }
        if snapshot.is_some_and(|s| s.auto_exhausted && s.version.as_deref() == Some(version.as_str())) {
            note_exhausted(stores, &version);
            return;
        }
        let update = &stores.launcher_update;
        let shown = update.auto_restart_version.as_deref() == Some(version.as_str());
        if shown || !can_auto_install(stores, &version) || update.ready_version.as_deref() != Some(version.as_str()) {
            return;
        }
        if launcher_busy(stores) {
            return;
        }
        stores.launcher_update.auto_restart_version = Some(version);
        mark(stores);
    });
}

// Cancels the automatic restart and holds that version back from installing on its own.
pub fn postpone_auto_restart(stores: &mut Stores) {
    let update = &mut stores.launcher_update;
    update.announce_seq += 1;
    if let Some(version) = update.auto_restart_version.take() {
        update.held.insert(version);
    }
    mark(stores);
}

// Hides the automatic restart countdown and drops any pending announcement.
pub fn dismiss_auto_restart(stores: &mut Stores) {
    stores.launcher_update.announce_seq += 1;
    stores.launcher_update.auto_restart_version = None;
    mark(stores);
}

// Closes the update ready card.
pub fn dismiss_ready_card(stores: &mut Stores) {
    stores.launcher_update.ready_card_version = None;
    mark(stores);
}

// Closes the rollback card and remembers it stays closed for that version.
pub fn dismiss_rollback_card(stores: &mut Stores) {
    let update = &mut stores.launcher_update;
    if let Some(version) = update.rollback_card_version.take() {
        update.dismissed_rollbacks.insert(version);
    }
    mark(stores);
}

// Installs the update now, asking first when a game, download or mod install is running.
pub fn restart_for_update(cx: &mut Cx<'_>) {
    if cx.stores.launcher_update.installing {
        return;
    }
    if !launcher_busy(cx.stores) {
        install(cx);
        return;
    }
    let confirm = Confirm {
        title: t("stores.launcherUpdate.restart.title"),
        message: t("stores.launcherUpdate.restart.message"),
        confirm_label: Some(t("stores.launcherUpdate.restart.confirm")),
        cancel_label: None,
        danger: false,
        on_confirm: Rc::new(|cx: &mut Cx<'_>, _: &mut Screens| install(cx)),
    };
    modal_store::open_confirm(cx.stores, confirm);
}

// Starts the automatic update when allowed and idle, at once in power save or after a countdown.
pub fn try_auto_update(cx: &mut Cx<'_>) {
    let Some(version) = cx.stores.launcher_update.ready_version.clone() else {
        return;
    };
    if launcher_busy(cx.stores) || !can_auto_install(cx.stores, &version) {
        return;
    }
    if cx.stores.ui.power_save {
        auto_install(cx);
    } else {
        announce_auto_restart(cx, &version);
    }
}

// ------------ Events ------------
// An announced update becomes the offer (a rollback only while rollbacks are allowed) and is installed on its own or
// put up on its card; a withdrawn one clears every card and its notices.

// Makes an announced update the offer and sets the cards, keeping a held version's error.
pub fn offered(stores: &mut Stores, info: UpdateInfo) {
    let is_downgrade = info.is_downgrade == Some(true);
    let restartable = !is_downgrade || info.rollback_allowed != Some(false);
    let version = info.version.clone();
    stores.launcher_update.change_seq += 1;
    mark_update_ready(stores, (!is_downgrade).then(|| version.clone()));
    show_rollback(stores, (is_downgrade && restartable).then(|| version.clone()));
    let update = &mut stores.launcher_update;
    let held = update.held.contains(&version);
    update.offer = Some(Offer { info, is_downgrade });
    if !(held && update.status == UpdatePhase::Error) {
        update.status = if restartable { UpdatePhase::Ready } else { UpdatePhase::Idle };
    }
    if !held {
        update.error.clear();
    }
    mark(stores);
}

// Takes an update announcement, installing it on its own when on auto or showing its card otherwise.
pub fn update_available(cx: &mut Cx<'_>, payload: &Value) {
    let info = update_info(payload);
    if info.is_downgrade != Some(true) {
        mark_update_ready(cx.stores, Some(info.version.clone()));
        if auto_behavior(cx.stores) {
            try_auto_update(cx);
        } else {
            cx.stores.launcher_update.ready_card_version = Some(info.version.clone());
        }
    }
    offered(cx.stores, info);
}

// Clears a withdrawn update's offer, cards and ready notices.
pub fn discarded(stores: &mut Stores) {
    let update = &mut stores.launcher_update;
    update.change_seq += 1;
    update.announce_seq += 1;
    update.offer = None;
    update.status = UpdatePhase::Idle;
    update.error.clear();
    update.auto_restart_version = None;
    update.ready_card_version = None;
    update.rollback_card_version = None;
    mark_update_ready(stores, None);
    mark(stores);
}

// Clears a withdrawn update, then reads the update state again.
pub fn update_discarded(cx: &mut Cx<'_>) {
    discarded(cx.stores);
    hydrate(cx, |_, _| {});
}

// ------------ Tests ------------
// When the launcher counts as busy, when an update may install on its own, holding a version for a manual install,
// stale reads, the offer an event makes and the cards it puts up.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc_games::QueueJob;

    fn info(version: &str) -> UpdateInfo {
        UpdateInfo { version: version.to_string(), ..UpdateInfo::default() }
    }

    fn behaving(behavior: &str) -> Stores {
        let mut stores = Stores::default();
        stores.settings.values.insert("updateBehavior".to_string(), behavior.to_string());
        stores
    }

    fn snapshot(state: UpdatePhase, version: &str) -> UpdateSnapshot {
        UpdateSnapshot { state, version: Some(version.to_string()), ..UpdateSnapshot::default() }
    }

    #[test]
    fn the_launcher_is_busy_while_anything_runs() {
        let mut stores = Stores::default();
        assert!(!launcher_busy(&stores));
        stores.games.launching.push(crate::views::data::games::GameId::Wuwa);
        assert!(launcher_busy(&stores));
        stores.games.launching.clear();
        let job = QueueJob { phase: "downloading".to_string(), ..QueueJob::default() };
        stores.queue.set_jobs(vec![job]);
        assert!(launcher_busy(&stores));
        stores.queue.set_jobs(vec![QueueJob { phase: "done".to_string(), ..QueueJob::default() }]);
        assert!(!launcher_busy(&stores));
        stores.mods.installing.insert("wuwa:1:2".to_string());
        assert!(launcher_busy(&stores));
    }

    #[test]
    fn an_update_installs_on_its_own_only_when_set_to_auto_and_not_held_exhausted_or_a_rollback() {
        let mut stores = behaving("notify");
        assert!(!can_auto_install(&stores, "5.3.3"));
        stores.settings.values.insert("updateBehavior".to_string(), "auto".to_string());
        assert!(can_auto_install(&stores, "5.3.3"));
        stores.launcher_update.held.insert("5.3.3".to_string());
        assert!(!can_auto_install(&stores, "5.3.3"));
        assert!(can_auto_install(&stores, "5.3.4"));
        stores.launcher_update.offer = Some(Offer { info: info("5.3.1"), is_downgrade: true });
        assert!(!can_auto_install(&stores, "5.3.4"));
    }

    #[test]
    fn a_held_version_shows_the_manual_install_card_and_ends_its_countdown() {
        let mut stores = behaving("auto");
        stores.launcher_update.auto_restart_version = Some("5.3.3".to_string());
        hold_for_manual_install(&mut stores, "5.3.3", Some(String::new()));
        let update = &stores.launcher_update;
        assert_eq!(update.status, UpdatePhase::Error);
        let manual = tv("stores.launcherUpdate.manualInstall", &[("version", Arg::Text("5.3.3".to_string()))]);
        assert_eq!(update.error, manual);
        assert_eq!((update.auto_restart_version.clone(), update.ready_card_version.as_deref()), (None, Some("5.3.3")));
        assert!(!can_auto_install(&stores, "5.3.3"));
    }

    #[test]
    fn used_up_attempts_hold_the_version_only_once_and_only_on_auto() {
        let mut stores = behaving("notify");
        note_exhausted(&mut stores, "5.3.3");
        assert!(stores.launcher_update.ready_card_version.is_none());
        let mut stores = behaving("auto");
        note_exhausted(&mut stores, "5.3.3");
        assert_eq!(stores.launcher_update.ready_card_version.as_deref(), Some("5.3.3"));
        stores.launcher_update.ready_card_version = None;
        note_exhausted(&mut stores, "5.3.3");
        assert!(stores.launcher_update.ready_card_version.is_none());
    }

    #[test]
    fn a_state_read_made_before_a_change_is_dropped() {
        let mut stores = Stores::default();
        let seq = stores.launcher_update.change_seq;
        offered(&mut stores, info("5.3.3"));
        hydrated(&mut stores, seq, Some(snapshot(UpdatePhase::Idle, "5.3.3")));
        assert_eq!(stores.launcher_update.status, UpdatePhase::Ready);
        let seq = stores.launcher_update.change_seq;
        let failed = UpdateSnapshot { error: Some("Bad sig.".to_string()), ..snapshot(UpdatePhase::Error, "5.3.3") };
        hydrated(&mut stores, seq, Some(failed));
        let update = &stores.launcher_update;
        assert_eq!((update.status, update.error.as_str()), (UpdatePhase::Error, "Bad sig."));
    }

    #[test]
    fn a_ready_state_marks_the_version_and_a_ready_rollback_shows_its_card() {
        let mut stores = Stores::default();
        stores.ui.app_version = "5.3.2".to_string();
        let ready =
            UpdateSnapshot { url: Some("https://github.com/x".to_string()), ..snapshot(UpdatePhase::Ready, "5.3.3") };
        hydrated(&mut stores, 0, Some(ready));
        let offer = stores.launcher_update.offer.clone().unwrap();
        assert_eq!((offer.info.current_version.as_str(), offer.info.url.as_str()), ("5.3.2", "https://github.com/x"));
        assert_eq!(stores.launcher_update.ready_version.as_deref(), Some("5.3.3"));
        let seq = stores.launcher_update.change_seq;
        hydrated(
            &mut stores,
            seq,
            Some(UpdateSnapshot { is_downgrade: true, ..snapshot(UpdatePhase::Ready, "5.3.1") }),
        );
        assert_eq!(stores.launcher_update.ready_version, None);
        assert_eq!(stores.launcher_update.rollback_card_version.as_deref(), Some("5.3.1"));
        dismiss_rollback_card(&mut stores);
        show_rollback(&mut stores, Some("5.3.1".to_string()));
        assert!(stores.launcher_update.rollback_card_version.is_none());
    }

    #[test]
    fn an_announced_update_or_rollback_puts_up_its_card_and_a_withdrawn_one_clears_them() {
        let mut stores = Stores::default();
        offered(&mut stores, UpdateInfo { is_downgrade: Some(true), rollback_allowed: Some(true), ..info("5.3.1") });
        assert_eq!(stores.launcher_update.status, UpdatePhase::Ready);
        assert_eq!(stores.launcher_update.rollback_card_version.as_deref(), Some("5.3.1"));
        discarded(&mut stores);
        let update = &stores.launcher_update;
        assert!(update.offer.is_none() && update.rollback_card_version.is_none() && update.status == UpdatePhase::Idle);
    }

    #[test]
    fn a_held_version_keeps_its_error_through_a_new_announcement() {
        let mut stores = behaving("auto");
        hold_for_manual_install(&mut stores, "5.3.3", Some("Locked.".to_string()));
        offered(&mut stores, info("5.3.3"));
        assert_eq!(
            (stores.launcher_update.status, stores.launcher_update.error.as_str()),
            (UpdatePhase::Error, "Locked.")
        );
    }
}
