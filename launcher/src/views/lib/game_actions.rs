// ------------ Game Actions ------------
// The shared logic behind a game's buttons: update, repair, move, uninstall, locate an existing install, and pick the
// download quality. Used by the home page and by settings.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use peebify_ui::thread::Ui;

use super::download::is_active_job;
use super::hooks::now_ms;
use super::i18n::{t, tv, Arg};
use super::ipc::{
    check_resource_quality, get_steam_install, resource_quality, steam_install, QualityCheck, QualitySize,
    ResourceQualityInfo, SteamInstall, DEFAULT_RESOURCE_QUALITY, RESOURCE_QUALITY_OPTIONS,
};
use super::ipc_games::{
    check_game_update, download_enqueue, locate_game_install, move_game, repair_game, uninstall_game,
};
use super::ipc_mods::{get_mods_status, list_mods, mods_status};
use super::launcher_hooks::{fetch_remembered, reads, recall};
use crate::views::app::{Cx, Screens};
use crate::views::data::games::{game, is_managed, supports_quick_repair, Game, GameId, ResourceQuality};
use crate::views::store::modal_store::{self, Confirm};
use crate::views::store::notifications_store::{Notice, NotifType};
use crate::views::store::{customization_store, games_store, Changed, Stores};

// Wraps a piece of text as a string variable.
fn text(value: &str) -> Arg {
    Arg::Text(value.to_string())
}

// Builds the single game name variable that notification strings take.
fn named(name: &str) -> [(&'static str, Arg); 1] {
    [("game", text(name))]
}

// Pushes a notification into the list and marks the notifications as changed.
fn push(stores: &mut Stores, kind: NotifType, title: String, text: String) {
    stores.notifications.push(Notice::new(kind, title, text), now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// Shows a passing toast notification and marks the notifications as changed.
fn toast(stores: &mut Stores, kind: NotifType, title: String, text: String) {
    stores.notifications.toast(Notice::new(kind, title, text), now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// ------------ Quality Check ------------
// What the quality check says: all of the selected quality's files are in place and it launches with them, they are in
// place but another quality launches, only some are there, or none are (naming the qualities that are on disk).

// Returns the on-screen name of a download quality, or its raw id when it has no option.
pub fn quality_label(quality: ResourceQuality) -> String {
    let option = RESOURCE_QUALITY_OPTIONS.iter().find(|option| option.value == quality);
    option.map_or_else(|| quality.as_str().to_string(), |option| option.label())
}

// Joins quality names into one phrase with the language's word for and.
fn join_labels(qualities: &[ResourceQuality]) -> String {
    qualities.iter().map(|quality| quality_label(*quality)).fold(String::new(), |first, second| {
        if first.is_empty() {
            second
        } else {
            tv("actions.game.joinAnd", &[("first", Arg::Text(first)), ("second", Arg::Text(second))])
        }
    })
}

#[derive(Clone, Debug, PartialEq)]
pub struct QualityNotice {
    pub kind: NotifType,
    pub title: String,
    pub text: String,
}

// Describes what the quality check found: all in place, another quality launches, some or none present.
pub fn describe_quality_check(check: &QualityCheck, game_name: &str) -> QualityNotice {
    let quality = quality_label(check.selected);
    let launch = quality_label(check.launch_with);
    let found = check.files.get(&check.selected);
    let whole = found.is_some_and(|found| found.total > 0.0 && found.present == found.total);
    let vars = [("game", text(game_name)), ("quality", text(&quality)), ("launch", text(&launch))];
    let said = |key: &str| tv(key, &vars);
    if whole && check.launch_with == check.selected {
        return QualityNotice {
            kind: NotifType::Success,
            title: said("maintenance.resourceQuality.check.okTitle"),
            text: said("maintenance.resourceQuality.check.okText"),
        };
    }
    if whole {
        return QualityNotice {
            kind: NotifType::Warning,
            title: said("maintenance.resourceQuality.check.behindTitle"),
            text: said("maintenance.resourceQuality.check.behindText"),
        };
    }
    if let Some(found) = found.filter(|found| found.present > 0.0) {
        let counts =
            [("quality", text(&quality)), ("present", Arg::Number(found.present)), ("total", Arg::Number(found.total))];
        return QualityNotice {
            kind: NotifType::Warning,
            title: said("maintenance.resourceQuality.check.incompleteTitle"),
            text: tv("maintenance.resourceQuality.check.incompleteText", &counts),
        };
    }
    let others: Vec<ResourceQuality> = check.on_disk.iter().copied().filter(|q| *q != check.selected).collect();
    let body = if others.is_empty() {
        said("maintenance.resourceQuality.check.missingNoneText")
    } else {
        let installed = [("quality", text(&quality)), ("installed", Arg::Text(join_labels(&others)))];
        tv("maintenance.resourceQuality.check.missingText", &installed)
    };
    let title = said("maintenance.resourceQuality.check.missingTitle");
    QualityNotice { kind: NotifType::Warning, title, text: body }
}

// ------------ Resource Quality ------------
// The quality a game downloads is the chosen one, HD unless set, unless its Steam copy locks it.
// The answer is kept per game and size flag, and a screen's own answer leads until a fresh one arrives.

#[derive(Default)]
struct Checking(HashSet<GameId>);

#[derive(Default)]
struct Answered(HashSet<(GameId, bool)>);

#[derive(Clone, Debug, PartialEq)]
pub struct QualityState {
    pub quality: ResourceQuality,
    pub steam_locked: bool,
    pub installed_label: String,
    pub loaded: bool,
    pub sizes: Option<HashMap<ResourceQuality, QualitySize>>,
    pub pending: bool,
    pub checking: bool,
    pub on_disk: Vec<ResourceQuality>,
}

// Builds a game's quality state, with the Steam copy's quality winning and pending when files differ.
fn quality_of(
    id: GameId,
    chosen: ResourceQuality,
    info: Option<&ResourceQualityInfo>,
    installed: bool,
    checking: bool,
) -> QualityState {
    let on_disk = info.map(|info| info.installed.clone()).unwrap_or_default();
    let steam = info.and_then(|info| info.steam_quality);
    let quality = steam.unwrap_or(chosen);
    QualityState {
        quality,
        steam_locked: steam.is_some(),
        installed_label: on_disk.iter().map(|q| quality_label(*q)).collect::<Vec<_>>().join(" + "),
        loaded: info.is_some(),
        sizes: info.and_then(|info| info.sizes.clone()),
        pending: installed && is_managed(id) && !on_disk.is_empty() && !on_disk.contains(&quality),
        checking,
        on_disk,
    }
}

// Returns a game's quality state, using the fresh answer once loaded and the preloaded one until then.
pub fn quality_state(
    cx: &mut Cx<'_>,
    id: GameId,
    installed: bool,
    with_sizes: bool,
    initial: Option<&ResourceQualityInfo>,
) -> QualityState {
    let chosen = cx.stores.customization.resource_quality.get(&id).copied().unwrap_or(DEFAULT_RESOURCE_QUALITY);
    let recalled = recall(cx.ui, &reads::resource_quality(id, with_sizes)).map(|raw| resource_quality(Some(raw)));
    let info = if cx.ui.slot::<Answered>().0.contains(&(id, with_sizes)) {
        recalled.or_else(|| initial.cloned())
    } else {
        initial.cloned().or(recalled)
    };
    let checking = cx.ui.slot::<Checking>().0.contains(&id);
    quality_of(id, chosen, info.as_ref(), installed, checking)
}

// Reads a game's quality info again, if the game offers a quality choice at all.
pub fn load_quality(cx: &mut Cx<'_>, id: GameId, with_sizes: bool) {
    if !game(id).resource_quality_choice {
        return;
    }
    cx.ui.slot::<Answered>().0.remove(&(id, with_sizes));
    fetch_remembered(cx, &reads::resource_quality(id, with_sizes), move |cx, _, _| {
        cx.ui.slot::<Answered>().0.insert((id, with_sizes));
        cx.stores.changed.insert(Changed::GAMES);
    });
}

// Saves the chosen download quality, unless the Steam copy locks it.
pub fn set_quality(cx: &mut Cx<'_>, id: GameId, quality: ResourceQuality, with_sizes: bool) {
    if !quality_state(cx, id, false, with_sizes, None).steam_locked {
        customization_store::set_resource_quality(cx, id, quality);
    }
}

// Queues the download that switches a game to its chosen quality and tells it once queued.
pub fn apply_quality(cx: &mut Cx<'_>, id: GameId, with_sizes: bool) {
    let state = quality_state(cx, id, false, with_sizes, None);
    let (name, quality, from) = (game(id).name, quality_label(state.quality), join_labels(&state.on_disk));
    let on_queued = Box::new(move |cx: &mut Cx<'_>, _: &mut Screens| {
        let title = tv("actions.game.switchingQuality.title", &[("game", text(name)), ("quality", text(&quality))]);
        let said = tv("actions.game.switchingQuality.text", &[("quality", text(&quality)), ("from", text(&from))]);
        push(cx.stores, NotifType::Progress, title, said);
    });
    download_enqueue(cx, id, Some(on_queued));
}

// Checks a game's quality files on disk once at a time and tells what the check found.
pub fn check_quality(cx: &mut Cx<'_>, id: GameId, with_sizes: bool) {
    if !cx.ui.slot::<Checking>().0.insert(id) {
        return;
    }
    cx.stores.changed.insert(Changed::GAMES);
    let name = game(id).name;
    let quality = quality_label(quality_state(cx, id, false, with_sizes, None).quality);
    let title = tv("maintenance.resourceQuality.check.checkingTitle", &named(name));
    let said = tv("maintenance.resourceQuality.check.checkingText", &[("quality", Arg::Text(quality))]);
    toast(cx.stores, NotifType::Progress, title, said);
    check_resource_quality(cx, id, move |cx, _, result| {
        cx.ui.slot::<Checking>().0.remove(&id);
        cx.stores.changed.insert(Changed::GAMES);
        load_quality(cx, id, with_sizes);
        let notice = match result {
            Ok(check) => describe_quality_check(&check, name),
            Err(error) => QualityNotice {
                kind: NotifType::Warning,
                title: tv("maintenance.resourceQuality.check.failedTitle", &named(name)),
                text: error,
            },
        };
        push(cx.stores, notice.kind, notice.title, notice.text);
    });
}

// Tells whether the game's mods are on and force it to run in DirectX 11.
pub fn mods_force_dx11(ui: &mut Ui, id: GameId) -> bool {
    let status = recall(ui, &reads::mods_status(id)).map(|raw| mods_status(Some(raw)));
    status.is_some_and(|s| s.master_enabled && s.game_enabled && s.forces_dx11)
}

// Reads the game's mods status again so its DirectX 11 rule stays current.
pub fn load_mods_force_dx11(cx: &mut Cx<'_>, id: GameId) {
    fetch_remembered(cx, &reads::mods_status(id), |cx, _, _| cx.stores.changed.insert(Changed::MODS));
}

// ------------ Steam Install ------------
// Whether a game's install is a Steam copy, kept per game once read, with a page-preloaded answer used until then.

#[derive(Default)]
struct SteamInstalls(HashMap<GameId, SteamInstall>);

// Returns whether a game is a Steam copy, the read answer first and the preloaded one until then.
pub fn steam_of(ui: &mut Ui, id: GameId) -> Option<SteamInstall> {
    if let Some(known) = ui.slot::<SteamInstalls>().0.get(&id) {
        return Some(known.clone());
    }
    recall(ui, &reads::steam_install(id)).map(|raw| steam_install(Some(raw), true))
}

// Keeps a game's Steam install answer and marks the games as changed.
pub fn set_steam(cx: &mut Cx<'_>, id: GameId, info: SteamInstall) {
    cx.ui.slot::<SteamInstalls>().0.insert(id, info);
    cx.stores.changed.insert(Changed::GAMES);
}

// Asks the backend whether a game is a Steam copy and keeps the answer.
pub fn load_steam(cx: &mut Cx<'_>, id: GameId) {
    get_steam_install(cx, id, None, move |cx, _, info| set_steam(cx, id, info));
}

// ------------ Linked Installs ------------
// After an existing install is linked, a managed game gets a repair check (quick when it can), except the games whose
// files cannot be checked that way.

const SKIP_LINKED_CHECK: [GameId; 2] = [GameId::Bd2, GameId::Re1999];

// Returns the text that says the game has a job running.
pub fn job_active_blocker() -> String {
    t("actions.game.jobActiveBlocker")
}

// Returns the text that says a linked install was not checked.
pub fn linked_unchecked_text() -> String {
    t("actions.game.located.linkedUnchecked")
}

// Starts a repair check on a just-linked install and tells whether one started.
pub fn check_linked_install(cx: &mut Cx<'_>, id: GameId) -> bool {
    if SKIP_LINKED_CHECK.contains(&id) {
        return false;
    }
    repair_game(cx, id, supports_quick_repair(id), |_, _, _| {});
    true
}

// ------------ The Game's Actions ------------
// Uninstalling is blocked while the game runs or has a job, and a partial install can only be discarded.
// A Steam copy is uninstalled through Steam, and every action that changes files asks first.

pub struct GameActions {
    pub id: GameId,
    pub game: &'static Game,
    pub managed: bool,
    pub installed: bool,
    pub partial: bool,
    pub running: bool,
    pub job_active: bool,
    pub steam: Option<SteamInstall>,
    pub steam_copy: bool,
    pub uninstall_blocker: Option<String>,
}

// Returns the uninstall question's text, worded for a Steam copy and for installed mods.
fn uninstall_message(name: &str, steam_copy: bool, mod_count: usize) -> String {
    let counted = [("game", text(name)), ("count", Arg::Number(mod_count as f64))];
    match (steam_copy, mod_count) {
        (true, 0) => tv("actions.game.uninstall.steam", &counted),
        (true, _) => tv("actions.game.uninstall.steamMods", &counted),
        (false, 0) => t("actions.game.uninstall.files"),
        (false, _) => tv("actions.game.uninstall.filesMods", &counted),
    }
}

// Counts a game's installed mods, giving zero when the game has no mod support.
fn count_mods(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, usize) + 'static) {
    get_mods_status(cx, id, move |cx, _, status| {
        if !status.supports_mods {
            return then(cx, 0);
        }
        list_mods(cx, id, move |cx, _, listed| then(cx, listed.map_or(0, |mods| mods.len())));
    });
}

// Builds a confirm dialog with the given wording that runs the action when accepted.
fn confirm(
    title: String,
    message: String,
    label: String,
    danger: bool,
    on_confirm: impl Fn(&mut Cx<'_>) + 'static,
) -> Confirm {
    Confirm {
        title,
        message,
        confirm_label: Some(label),
        cancel_label: None,
        danger,
        on_confirm: Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| on_confirm(cx)),
    }
}

impl GameActions {
    // Reads a game's state for its buttons from the stores and its Steam answer.
    pub fn of(cx: &mut Cx<'_>, id: GameId) -> GameActions {
        let steam = steam_of(cx.ui, id);
        GameActions::read(cx.stores, id, steam)
    }

    // Builds a game's button state, with the reason uninstalling is blocked while it runs or has a job.
    fn read(stores: &Stores, id: GameId, steam: Option<SteamInstall>) -> GameActions {
        let game = game(id);
        let games = &stores.games;
        let installed = games.installed.contains(&id);
        let running = games.running.contains(&id);
        let job_active = stores.queue.jobs.iter().any(|job| job.game_id == id.as_str() && is_active_job(job));
        let uninstall_blocker = if running {
            Some(tv("actions.game.closeFirst", &named(game.name)))
        } else if job_active {
            Some(job_active_blocker())
        } else {
            None
        };
        GameActions {
            id,
            game,
            managed: is_managed(id),
            installed,
            partial: !installed && games.pending_installs.contains_key(&id),
            running,
            job_active,
            steam_copy: installed && steam.as_ref().is_some_and(|steam| steam.is_steam_install),
            steam,
            uninstall_blocker,
        }
    }

    // Checks a game for an update now and tells whether it is up to date or has one.
    pub fn check_updates(&self, cx: &mut Cx<'_>) {
        let (id, name) = (self.id, self.game.name);
        let title = tv("actions.game.checking.title", &named(name));
        toast(cx.stores, NotifType::Progress, title, t("actions.game.checking.text"));
        check_game_update(cx, id, true, move |cx, _, result| {
            let update = match result {
                Ok(update) => update,
                Err(error) => return push(cx.stores, NotifType::Warning, t("actions.game.checkFailed"), error),
            };
            games_store::set_update(cx.stores, id, update.available, Some(update.versions));
            if !update.available {
                let said = tv("actions.game.upToDate.text", &named(name));
                return toast(cx.stores, NotifType::Success, t("actions.game.upToDate.title"), said);
            }
            let said = tv("actions.game.updateAvailable.text", &named(name));
            push(cx.stores, NotifType::Info, t("actions.game.updateAvailable.title"), said);
        });
    }

    // Queues a quick repair of the game and tells once it is queued.
    pub fn quick_repair(&self, cx: &mut Cx<'_>) {
        let name = self.game.name;
        repair_game(cx, self.id, true, move |cx, _, queued| {
            if queued {
                let title = tv("actions.game.quickRepair.title", &named(name));
                push(cx.stores, NotifType::Progress, title, t("actions.game.quickRepair.text"));
            }
        });
    }

    // Asks first, then queues a full repair of the game and tells once it is queued.
    pub fn confirm_full_repair(&self, cx: &mut Cx<'_>) {
        let (id, name) = (self.id, self.game.name);
        let title = tv("actions.game.fullRepair.title", &named(name));
        let repair = move |cx: &mut Cx<'_>| {
            repair_game(cx, id, false, move |cx, _, queued| {
                if queued {
                    let title = tv("actions.game.repairing.title", &named(name));
                    push(cx.stores, NotifType::Progress, title, t("actions.game.repairing.text"));
                }
            });
        };
        let message = t("actions.game.fullRepair.message");
        let ask = confirm(title, message, t("actions.game.fullRepair.confirm"), false, repair);
        modal_store::open_confirm(cx.stores, ask);
    }

    // Links an existing install of the game picked by the user, then checks it when managed.
    pub fn locate(&self, cx: &mut Cx<'_>) {
        let (id, name, managed) = (self.id, self.game.name, self.managed);
        locate_game_install(cx, id, move |cx, _, located| {
            if !located.ok {
                if let Some(error) = located.error.filter(|error| !error.is_empty()) {
                    push(cx.stores, NotifType::Warning, tv("actions.game.locateFailed", &named(name)), error);
                }
                return;
            }
            customization_store::hydrate(cx, |_, _| {});
            fetch_remembered(cx, &reads::install_path_health(id), |cx, _, _| cx.stores.changed.insert(Changed::GAMES));
            if !cx.stores.games.installed.contains(&id) {
                let mut installed = cx.stores.games.installed.clone();
                installed.push(id);
                cx.stores.games.set_installed(installed);
                cx.stores.changed.insert(Changed::GAMES);
            }
            get_steam_install(cx, id, None, move |cx, _, info| {
                set_steam(cx, id, info);
                let checking = managed && check_linked_install(cx, id);
                let said = match (checking, managed) {
                    (true, _) => t("actions.game.located.checking"),
                    (false, true) => linked_unchecked_text(),
                    (false, false) => t("actions.game.located.linked"),
                };
                push(cx.stores, NotifType::Success, tv("actions.game.located.title", &named(name)), said);
            });
        });
    }

    // Asks first, then moves the game's files to a new folder.
    pub fn confirm_move(&self, cx: &mut Cx<'_>) {
        let id = self.id;
        let title = tv("actions.game.move.title", &named(self.game.name));
        let ask = confirm(title, t("actions.game.move.message"), t("actions.game.move.confirm"), false, move |cx| {
            move_game(cx, id);
        });
        modal_store::open_confirm(cx.stores, ask);
    }

    // Asks first, then discards a partial install's downloaded files.
    fn confirm_discard(&self, cx: &mut Cx<'_>) {
        let (id, name) = (self.id, self.game.name);
        let title = tv("actions.game.discard.title", &named(name));
        let discard = move |cx: &mut Cx<'_>| {
            let title = tv("actions.game.discarding.title", &named(name));
            push(cx.stores, NotifType::Progress, title, t("actions.game.discarding.text"));
            uninstall_game(cx, id, move |cx, _, ok| {
                if ok && cx.stores.games.pending_installs.remove(&id).is_some() {
                    cx.stores.changed.insert(Changed::GAMES);
                }
            });
        };
        let message = t("actions.game.discard.message");
        let ask = confirm(title, message, t("actions.game.discard.confirm"), true, discard);
        modal_store::open_confirm(cx.stores, ask);
    }

    // Asks first, worded with its mod count, then uninstalls the game or discards a partial install.
    pub fn confirm_uninstall(&self, cx: &mut Cx<'_>) {
        if self.partial {
            return self.confirm_discard(cx);
        }
        let (id, name, steam_copy) = (self.id, self.game.name, self.steam_copy);
        count_mods(cx, id, move |cx, mod_count| {
            let title = tv("actions.game.uninstall.title", &named(name));
            let message = uninstall_message(name, steam_copy, mod_count);
            let ask = confirm(title, message, t("common.uninstall"), true, move |cx| {
                let title = tv("actions.game.uninstalling.title", &named(name));
                let steam = t("actions.game.uninstalling.textSteam");
                let said = if steam_copy { steam } else { t("actions.game.uninstalling.text") };
                push(cx.stores, NotifType::Progress, title, said);
                uninstall_game(cx, id, |_, _, _| {});
            });
            modal_store::open_confirm(cx.stores, ask);
        });
    }
}

// ------------ Tests ------------
// What the quality check says about the selected quality, the one that launches and the files on disk; when a quality
// switch is pending; and what blocks or words an uninstall.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::data::games::ResourceQuality::{Hd, Sd, Uhd};
    use crate::views::lib::ipc::{PendingInstall, QualityFiles};
    use crate::views::lib::ipc_games::QueueJob;

    const WUWA: &str = "Wuthering Waves";

    fn check(change: impl FnOnce(&mut QualityCheck)) -> QualityCheck {
        let mut check = QualityCheck {
            selected: Uhd,
            launch_with: Uhd,
            on_disk: vec![Uhd],
            files: HashMap::from([(Uhd, QualityFiles { present: 100.0, total: 100.0 })]),
        };
        change(&mut check);
        check
    }

    fn files(list: &[(ResourceQuality, f64)]) -> HashMap<ResourceQuality, QualityFiles> {
        list.iter().map(|(q, present)| (*q, QualityFiles { present: *present, total: 100.0 })).collect()
    }

    #[test]
    fn is_happy_when_the_selected_quality_is_whole_and_is_what_launches() {
        let said = describe_quality_check(&check(|_| {}), WUWA);
        assert_eq!(said.kind, NotifType::Success);
        assert_eq!(said.title, "Wuthering Waves is set up for UHD");
    }

    #[test]
    fn says_when_the_files_are_all_there_but_a_different_quality_launches() {
        let said = describe_quality_check(
            &check(|c| {
                c.launch_with = Hd;
                c.on_disk = vec![Hd];
            }),
            WUWA,
        );
        assert_eq!(said.kind, NotifType::Warning);
        assert_eq!(said.title, "Wuthering Waves launches at HD, not UHD");
    }

    #[test]
    fn counts_the_files_of_an_unfinished_quality() {
        let said = describe_quality_check(
            &check(|c| {
                c.launch_with = Hd;
                c.on_disk = vec![Hd];
                c.files = files(&[(Hd, 100.0), (Uhd, 40.0)]);
            }),
            WUWA,
        );
        assert_eq!(said.title, "Wuthering Waves's UHD files are incomplete");
        assert!(said.text.contains("40 of 100 UHD files"), "{}", said.text);
    }

    #[test]
    fn names_the_quality_that_is_on_disk_when_the_selected_one_is_not() {
        let said = describe_quality_check(
            &check(|c| {
                c.launch_with = Hd;
                c.on_disk = vec![Hd];
                c.files = files(&[(Hd, 100.0), (Uhd, 0.0)]);
            }),
            WUWA,
        );
        assert_eq!(said.title, "Wuthering Waves isn't on UHD");
        assert!(said.text.contains("HD is what is on disk"), "{}", said.text);
        assert!(said.text.contains("Apply downloads"), "{}", said.text);
    }

    #[test]
    fn copes_with_nothing_on_disk_at_all() {
        let said = describe_quality_check(
            &check(|c| {
                c.on_disk = Vec::new();
                c.files = HashMap::new();
            }),
            WUWA,
        );
        assert_eq!(said.text, "UHD is selected, but none of its files are on disk. Apply downloads them.");
    }

    #[test]
    fn joins_the_qualities_on_disk_two_at_a_time() {
        assert_eq!(join_labels(&[]), "");
        assert_eq!(join_labels(&[Sd]), "SD");
        assert_eq!(join_labels(&[Sd, Hd]), "SD and HD");
        assert_eq!(join_labels(&[Sd, Hd, Uhd]), "SD and HD and UHD");
    }

    #[test]
    fn a_switch_is_pending_only_for_an_installed_managed_game_whose_files_are_another_quality() {
        let info = |installed: Vec<ResourceQuality>, steam| ResourceQualityInfo {
            installed,
            sizes: None,
            steam_quality: steam,
        };
        let hd_only = info(vec![Hd], None);
        let state = quality_of(GameId::Wuwa, Uhd, Some(&hd_only), true, false);
        assert!(state.pending && state.loaded && !state.steam_locked);
        assert_eq!((state.quality, state.installed_label.as_str()), (Uhd, "HD"));
        assert!(!quality_of(GameId::Wuwa, Uhd, Some(&hd_only), false, false).pending);
        assert!(!quality_of(GameId::Wuwa, Hd, Some(&hd_only), true, false).pending);
        assert!(!quality_of(GameId::Wuwa, Uhd, Some(&info(Vec::new(), None)), true, false).pending);
        let unloaded = quality_of(GameId::Wuwa, Uhd, None, true, true);
        assert!(!unloaded.loaded && !unloaded.pending && unloaded.checking);
        let locked = quality_of(GameId::Wuwa, Uhd, Some(&info(vec![Hd, Uhd], Some(Hd))), true, false);
        assert_eq!((locked.quality, locked.steam_locked, locked.pending), (Hd, true, false));
        assert_eq!(locked.installed_label, "HD + UHD");
    }

    #[test]
    fn a_running_game_or_one_with_a_job_cannot_be_uninstalled() {
        let mut stores = Stores::default();
        stores.games.installed.push(GameId::Wuwa);
        let free = GameActions::read(&stores, GameId::Wuwa, None);
        assert!(free.installed && !free.partial && free.uninstall_blocker.is_none());
        stores.queue.jobs.push(QueueJob { game_id: "wuwa".into(), phase: "downloading".into(), ..QueueJob::default() });
        let busy = GameActions::read(&stores, GameId::Wuwa, None);
        assert!(busy.job_active);
        assert_eq!(busy.uninstall_blocker, Some(job_active_blocker()));
        stores.games.running.push(GameId::Wuwa);
        let running = GameActions::read(&stores, GameId::Wuwa, None);
        assert_eq!(running.uninstall_blocker.as_deref(), Some("Close Wuthering Waves first."));
        stores.queue.jobs[0].phase = "done".into();
        assert!(!GameActions::read(&stores, GameId::Wuwa, None).job_active);
    }

    #[test]
    fn only_an_unfinished_install_is_partial_and_only_an_installed_steam_game_is_a_steam_copy() {
        let mut stores = Stores::default();
        let pending = PendingInstall { path: "D:/Games".into(), version_type: "default".into() };
        stores.games.pending_installs.insert(GameId::Zzz, pending);
        let steam = SteamInstall { is_steam_install: true, steam_found: true, launch_via_steam: true };
        let partial = GameActions::read(&stores, GameId::Zzz, Some(steam.clone()));
        assert!(partial.partial && !partial.steam_copy);
        stores.games.installed.push(GameId::Zzz);
        let installed = GameActions::read(&stores, GameId::Zzz, Some(steam));
        assert!(!installed.partial && installed.steam_copy);
        assert!(!GameActions::read(&stores, GameId::Zzz, None).steam_copy);
    }

    #[test]
    fn the_uninstall_message_tells_a_steam_copy_and_the_mods_that_go_with_it() {
        assert_eq!(uninstall_message(WUWA, false, 0), t("actions.game.uninstall.files"));
        assert!(uninstall_message(WUWA, false, 1).contains("along with the mod you installed"));
        assert!(uninstall_message(WUWA, false, 3).contains("the 3 mods"));
        assert!(uninstall_message(WUWA, true, 0).starts_with("Steam will ask you"));
        assert!(uninstall_message(WUWA, true, 0).contains(WUWA));
        assert!(uninstall_message(WUWA, true, 2).contains("The 2 mods"));
    }

    #[test]
    fn a_quality_is_called_by_its_label() {
        assert_eq!([quality_label(Sd), quality_label(Hd), quality_label(Uhd)], ["SD", "HD", "UHD"]);
        assert!(SKIP_LINKED_CHECK.contains(&GameId::Bd2) && !SKIP_LINKED_CHECK.contains(&GameId::Wuwa));
    }
}
