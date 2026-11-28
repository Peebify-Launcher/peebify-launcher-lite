// ------------ Launcher Tab ------------
// The Launcher tab in Settings: the launcher's banner with its update status, the update rows, the credits and the
// troubleshooting rows.

use peebify_ui::event::Event;
use peebify_ui::look::{Align, Content, Dim, Direction, Display, Edges, Style};
use peebify_ui::scene::NodeId;
use peebify_ui::Color;

use super::about_credits::{AboutCredits, AboutHero};
use super::settings_page::{everyone, Groups};
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps, Size};
use crate::views::components::ui::{flow, label, plain_text, plant_icon, Icon};
use crate::views::data::settings::{Setting, UPDATES_GROUP};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{ALERT_TRIANGLE, DOWNLOAD, EXTERNAL_LINK, HISTORY, REFRESH_CW, ROTATE_CCW, SHIELD_CHECK};
use crate::views::lib::ipc::open_external;
use crate::views::lib::launcher_update::UpdatePhase;
use crate::views::store::launcher_update_store::{self, restart_for_update, LauncherUpdateStore};
use crate::views::store::Changed;
use crate::views::theme::{self, white, RED_300};

const CREDITS_NARROW: f32 = 760.0;

// ------------ Update Status ------------
// Up to date (or checks turned off), an update or a rollback downloaded and ready, or the last attempt failed; with
// the line under the version and the buttons the banner offers for each.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Idle,
    Off,
    Available,
    Rollback,
    Error,
}

// Returns the update status the tab shows: an error, a rollback, an update, up to date or checks off.
pub fn view_status(store: &LauncherUpdateStore, checks_on: bool) -> Status {
    if store.status == UpdatePhase::Error {
        return Status::Error;
    }
    match (&store.offer, checks_on) {
        (Some(offer), _) if offer.is_downgrade => Status::Rollback,
        (Some(_), _) => Status::Available,
        (None, true) => Status::Idle,
        (None, false) => Status::Off,
    }
}

// Returns the icon, words and tone of the line under the version for the status.
pub fn status_line(status: Status, version: &str) -> (&'static [&'static str], String, Color) {
    let v = || [("version", Arg::Text(version.to_string()))];
    match status {
        Status::Idle => (SHIELD_CHECK, t("launcherUpdate.upToDate"), white(0.7)),
        Status::Off => (REFRESH_CW, t("launcherUpdate.checksOff"), white(0.7)),
        Status::Available => (DOWNLOAD, tv("launcherUpdate.available", &v()), white(1.0)),
        Status::Rollback => (HISTORY, tv("launcherUpdate.rollback", &v()), white(0.7)),
        Status::Error => (ALERT_TRIANGLE, t("launcherUpdate.failed"), RED_300),
    }
}

// Returns the main button for the status: restart, roll back, try again or check now.
fn action_props(status: Status, store: &LauncherUpdateStore) -> ButtonProps {
    let (label, icon, disabled) = match status {
        Status::Available => (t("launcherUpdate.restartNow"), ROTATE_CCW, store.installing),
        Status::Rollback => (t("launcherUpdate.rollBack"), HISTORY, store.installing),
        Status::Error => (t("launcherUpdate.tryAgain"), ROTATE_CCW, store.checking || store.installing),
        Status::Idle | Status::Off if store.checking => (t("common.checking"), REFRESH_CW, true),
        Status::Idle | Status::Off => (t("launcherUpdate.checkNow"), REFRESH_CW, false),
    };
    let icon = Some(Icon { shape: icon, size: 15.0, spin: false });
    ButtonProps { label, size: Size::Sm, icon, disabled, ..ButtonProps::default() }
}

// Returns the What's new button when an update or rollback has a release page, else nothing.
fn notes_props(status: Status, store: &LauncherUpdateStore) -> Option<ButtonProps> {
    let page = store.offer.as_ref().map(|offer| offer.info.url.as_str()).filter(|url| !url.is_empty());
    (matches!(status, Status::Available | Status::Rollback) && page.is_some()).then(|| ButtonProps {
        label: t("launcherUpdate.whatsNew"),
        size: Size::Sm,
        icon: Some(Icon { shape: EXTERNAL_LINK, size: 15.0, spin: false }),
        ..ButtonProps::default()
    })
}

// ------------ The Tab ------------

pub struct LauncherTab {
    hero: AboutHero,
    updates: Groups,
    credits: Option<AboutCredits>,
    rest: Groups,
    line: NodeId,
    icon: Option<(Status, NodeId)>,
    text: NodeId,
    error: NodeId,
    action: Option<(Status, ActionButton)>,
    notes: Option<ActionButton>,
}

impl LauncherTab {
    // Returns the store changes the Launcher tab redraws for.
    pub fn reads() -> Changed {
        Changed::LAUNCHER_UPDATE | Changed::SETTINGS | Changed::UI | Changed::LANGUAGE
    }

    // Plants the banner, update rows, credits and remaining rows into the column.
    pub fn plant(cx: &mut Cx, column: NodeId, settings: &'static [Setting], width: f32) -> Option<LauncherTab> {
        launcher_update_store::hydrate(cx, |_, _| {});
        let hero = AboutHero::plant(cx, column)?;
        let scene = cx.scene()?;
        let line = scene.add(hero.status, Content::Group);
        let margin = Edges { top: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(line, Style { align: Align::Center, gap: (7.0, 0.0), margin, ..flow() });
        let text = scene.add(line, plain_text());
        scene.set_style(text, flow());
        let error = scene.add(hero.status, plain_text());
        let updates = Groups::plant(cx, column, settings, |name| name == Some(UPDATES_GROUP), None);
        let credits = AboutCredits::plant(cx, column, width <= CREDITS_NARROW);
        let rest = Groups::plant(cx, column, settings, |name| name != Some(UPDATES_GROUP), None);
        let mut tab =
            LauncherTab { hero, updates, credits, rest, line, icon: None, text, error, action: None, notes: None };
        tab.dress(cx);
        Some(tab)
    }

    // Redraws the banner, update status, credits and rows for what the turn changed.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if changed.meets(Self::reads()) {
            self.hero.update(cx);
            self.dress(cx);
        }
        if let (true, Some(credits)) = (changed.meets(AboutCredits::reads()), self.credits.as_mut()) {
            credits.update(cx);
        }
        self.updates.update(cx, changed);
        self.rest.update(cx, changed);
    }

    // Switches the credits to their narrow layout when the width drops to 760 px or less.
    pub fn fit(&mut self, cx: &mut Cx, width: f32) {
        if let Some(credits) = self.credits.as_mut() {
            credits.fit(cx, width <= CREDITS_NARROW);
        }
    }

    // Runs the update button or opens the release notes, else hands the event to the banner, rows and credits.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let all = everyone(event);
        let mut took = false;
        if let Some((status, button)) = self.action.as_mut() {
            if button.event(cx, event).is_some() {
                match status {
                    Status::Available | Status::Rollback => restart_for_update(cx),
                    Status::Error => launcher_update_store::retry(cx),
                    Status::Idle | Status::Off => launcher_update_store::check_now(cx),
                }
                return true;
            }
        }
        if self.notes.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            let page = cx.stores.launcher_update.offer.as_ref().map(|offer| offer.info.url.clone());
            if let Some(page) = page.filter(|page| !page.is_empty()) {
                open_external(cx, &page);
            }
            return true;
        }
        took |= self.hero.event(cx, event);
        if took && !all {
            return true;
        }
        took |= self.updates.event(cx, event);
        if took && !all {
            return true;
        }
        took |= self.credits.as_mut().is_some_and(|credits| credits.event(cx, event));
        if took && !all {
            return true;
        }
        took | self.rest.event(cx, event)
    }

    // Removes the tab's buttons, rows and banner from the scene.
    pub fn remove(self, cx: &mut Cx) {
        if let Some((_, button)) = self.action {
            button.remove(cx);
        }
        if let Some(button) = self.notes {
            button.remove(cx);
        }
        self.updates.remove(cx);
        self.rest.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.hero.node);
        }
    }

    // Writes the status line, error text and buttons for the current update state.
    fn dress(&mut self, cx: &mut Cx) {
        let checks_on = cx.stores.settings.value("checkForUpdates") != "false";
        let store = &cx.stores.launcher_update;
        let status = view_status(store, checks_on);
        let version = store.offer.as_ref().map(|offer| offer.info.version.clone()).unwrap_or_default();
        let (shape, words, tone) = status_line(status, &version);
        let failure = (status == Status::Error).then(|| store.error.clone()).filter(|error| !error.is_empty());
        let wanted = action_props(status, store);
        let notes = notes_props(status, store);
        match self.action.as_mut() {
            Some((shown, button)) if *shown == status => button.set(cx, wanted),
            _ => {
                if let Some((_, button)) = self.action.take() {
                    button.remove(cx);
                }
                let button = ActionButton::plant(cx, self.hero.actions, wanted);
                if let Some(scene) = cx.scene() {
                    scene.reorder(button.node, 0);
                }
                self.action = Some((status, button));
            }
        }
        match (notes, self.notes.as_mut()) {
            (Some(props), Some(button)) => button.set(cx, props),
            (Some(props), None) => {
                let button = ActionButton::plant(cx, self.hero.actions, props);
                if let Some(scene) = cx.scene() {
                    scene.reorder(button.node, 1);
                }
                self.notes = Some(button);
            }
            (None, _) => {
                if let Some(button) = self.notes.take() {
                    button.remove(cx);
                }
            }
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        if self.icon.is_none_or(|(shown, _)| shown != status) {
            if let Some((_, old)) = self.icon.take() {
                scene.remove(old);
            }
            let icon = plant_icon(scene, self.line, Icon { shape, size: 14.0, spin: false }, tone);
            scene.reorder(icon, 0);
            self.icon = Some((status, icon));
        }
        let mut look = label(&words, theme::sans(12.5, 400), tone);
        look.line_height = theme::LEADING_SNUG;
        scene.set_content(self.text, Content::Text(look));
        let mut error = label(failure.as_deref().unwrap_or_default(), theme::sans(12.0, 400), RED_300);
        error.wrap = Some(100_000.0);
        scene.set_content(self.error, Content::Text(error));
        let display = if failure.is_some() { Display::Flex } else { Display::None };
        let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(self.error, Style { display, margin, direction: Direction::Column, ..flow() });
    }
}

// ------------ Tests ------------
// The status the banner shows for each update state, its line and the buttons it offers.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::launcher_update::UpdateInfo;
    use crate::views::store::launcher_update_store::Offer;

    fn offer(url: &str) -> Option<Offer> {
        let info = UpdateInfo { version: "5.3.3".to_string(), url: url.to_string(), ..UpdateInfo::default() };
        Some(Offer { info, is_downgrade: false })
    }

    #[test]
    fn the_banner_reads_the_update_state() {
        let mut store = LauncherUpdateStore::default();
        assert_eq!(view_status(&store, true), Status::Idle);
        assert_eq!(view_status(&store, false), Status::Off);
        store.offer = offer("");
        assert_eq!(view_status(&store, false), Status::Available);
        store.offer = offer("").map(|offer| Offer { is_downgrade: true, ..offer });
        assert_eq!(view_status(&store, true), Status::Rollback);
        store.status = UpdatePhase::Error;
        assert_eq!(view_status(&store, true), Status::Error);
    }

    #[test]
    fn each_status_has_its_line_and_buttons() {
        let (_, words, tone) = status_line(Status::Available, "5.3.3");
        assert_eq!((words.contains("5.3.3"), tone), (true, white(1.0)));
        assert_eq!(status_line(Status::Error, "").2, RED_300);
        let mut store = LauncherUpdateStore::default();
        assert_eq!(action_props(Status::Idle, &store).label, t("launcherUpdate.checkNow"));
        store.checking = true;
        let checking = action_props(Status::Off, &store);
        assert_eq!((checking.label, checking.disabled), (t("common.checking"), true));
        let retry = action_props(Status::Error, &store);
        assert_eq!((retry.label, retry.disabled, retry.size), (t("launcherUpdate.tryAgain"), true, Size::Sm));
        assert_eq!(notes_props(Status::Available, &store), None, "no page, no What's new");
        store.offer = offer("https://github.com/Peebify-Launcher/peebify-launcher-lite/releases/tag/v5.3.3");
        assert_eq!(notes_props(Status::Available, &store).map(|props| props.label), Some(t("launcherUpdate.whatsNew")));
        assert_eq!(notes_props(Status::Error, &store), None);
        let back = action_props(Status::Rollback, &store);
        assert_eq!((back.label, back.disabled), (t("launcherUpdate.rollBack"), false));
    }
}
