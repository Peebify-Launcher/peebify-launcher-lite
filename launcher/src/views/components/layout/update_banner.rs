// ------------ Update Banner ------------
// The cards for the launcher's own update: the countdown to an automatic restart (paused while hovered or while a
// dialog is open), a ready update that needs a restart, and a rollback offered while rollbacks are allowed.

use std::time::Duration;

use peebify_ui::event::Event;
use peebify_ui::scene::NodeId;

use super::banners::UPDATE_WIDTH;
use super::banners::{plant_slot, show_slot, CardOut, CardSpec, Mark, PillSpec, Presence, Strip, Width, Words};
use crate::views::app::Cx;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::store::launcher_update_store::{
    auto_install, dismiss_auto_restart, dismiss_ready_card, dismiss_rollback_card, postpone_auto_restart,
    restart_for_update,
};

const COUNTDOWN: u32 = 10;
const TICK: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Auto,
    Ready,
    Rollback,
}

struct Countdown {
    version: String,
    left: u32,
    hovered: bool,
    started: bool,
    tick: Option<u32>,
}

pub struct UpdateBanner {
    slot: NodeId,
    presence: Presence,
    kind: Option<Kind>,
    countdown: Option<Countdown>,
}

// Returns the countdown card's detail line: counting, paused and why, or restarting.
fn countdown_detail(left: u32, hovered: bool, held: bool) -> String {
    if left == 0 {
        t("layout.autoRestart.restartingDetail")
    } else if hovered {
        t("layout.autoRestart.pausedHovered")
    } else if held {
        t("layout.autoRestart.paused")
    } else {
        tv("layout.autoRestart.countdown", &[("count", Arg::Number(f64::from(left)))])
    }
}

impl UpdateBanner {
    // Builds the update banner slot and shows the card the update state calls for.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> UpdateBanner {
        let slot = cx.scene().map_or(parent, |scene| plant_slot(scene, parent));
        let mut banner = UpdateBanner { slot, presence: Presence::default(), kind: None, countdown: None };
        banner.update(cx);
        banner
    }

    // Picks the auto restart, ready or rollback card and shows it, restarting the countdown for a new version.
    pub fn update(&mut self, cx: &mut Cx) {
        let update = &cx.stores.launcher_update;
        let rollback_allowed = cx.stores.settings.value("allowRollback") == "true";
        let picked = match (&update.auto_restart_version, &update.ready_card_version, &update.rollback_card_version) {
            (Some(version), _, _) => Some((Kind::Auto, version.clone())),
            (None, Some(version), _) => Some((Kind::Ready, version.clone())),
            (None, None, Some(version)) if rollback_allowed => Some((Kind::Rollback, version.clone())),
            _ => None,
        };
        self.kind = picked.as_ref().map(|(kind, _)| *kind);
        match &picked {
            Some((Kind::Auto, version)) if self.countdown.as_ref().is_none_or(|count| count.version != *version) => {
                let version = version.clone();
                self.countdown =
                    Some(Countdown { version, left: COUNTDOWN, hovered: false, started: false, tick: None });
            }
            Some((Kind::Auto, _)) => {}
            _ => self.countdown = None,
        }
        self.run(cx);
        let wanted = picked.map(|(kind, version)| self.card(cx, kind, &version));
        self.presence.show(cx, self.slot, wanted);
        show_slot(cx, self.slot, &self.presence);
    }

    // Handles countdown ticks, hover and the card's buttons, postponing, dismissing or restarting.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let (Event::Timer(id), Some(count)) = (event, self.countdown.as_mut()) {
            if count.tick == Some(*id) {
                count.tick = None;
                count.left = count.left.saturating_sub(1);
                self.update(cx);
                return true;
            }
        }
        let Some(out) = self.presence.event(cx, event) else {
            return false;
        };
        match (self.kind, out) {
            (_, CardOut::Hover(on)) => {
                if let Some(count) = self.countdown.as_mut() {
                    count.hovered = on;
                }
            }
            (Some(Kind::Auto), CardOut::Pill(0) | CardOut::Close) => postpone_auto_restart(cx.stores),
            (Some(Kind::Auto), CardOut::Pill(_)) => {
                dismiss_auto_restart(cx.stores);
                restart_for_update(cx);
            }
            (Some(Kind::Ready), CardOut::Pill(0) | CardOut::Close) => dismiss_ready_card(cx.stores),
            (Some(Kind::Ready), CardOut::Pill(_)) => {
                dismiss_ready_card(cx.stores);
                restart_for_update(cx);
            }
            (Some(Kind::Rollback), CardOut::Pill(0) | CardOut::Close) => dismiss_rollback_card(cx.stores),
            (Some(Kind::Rollback), CardOut::Pill(_)) => {
                dismiss_rollback_card(cx.stores);
                restart_for_update(cx);
            }
            _ => {}
        }
        self.update(cx);
        true
    }

    // Tells whether a dialog is open, which pauses the countdown.
    fn held(cx: &Cx) -> bool {
        cx.stores.modal.modal.is_some()
    }

    // Ticks the countdown while not paused and starts the install once it reaches zero.
    fn run(&mut self, cx: &mut Cx) {
        let held = Self::held(cx);
        let Some(count) = self.countdown.as_mut() else {
            return;
        };
        if count.left == 0 {
            if !count.started {
                count.started = true;
                auto_install(cx);
            }
            return;
        }
        let paused = count.hovered || held;
        if paused {
            count.tick = None;
        } else if count.tick.is_none() {
            count.tick = Some(cx.timer(TICK));
        }
    }

    // Returns the card's key and look for the given kind of update and version.
    fn card(&self, cx: &Cx, kind: Kind, version: &str) -> (String, CardSpec) {
        let installing = cx.stores.launcher_update.installing;
        let named = [("version", Arg::Text(version.to_string()))];
        let pill = |label: &str, primary: bool, disabled: bool| PillSpec { label: t(label), primary, disabled };
        let base = CardSpec {
            width: Width::Fixed(UPDATE_WIDTH),
            tall: false,
            mark: Mark::App,
            words: Words::Message(String::new()),
            pills: Vec::new(),
            close: None,
            strip: None,
        };
        let spec = match kind {
            Kind::Auto => {
                let (left, hovered) =
                    self.countdown.as_ref().map_or((COUNTDOWN, false), |count| (count.left, count.hovered));
                let held = Self::held(cx);
                let restarting = left == 0;
                let title = if restarting {
                    t("layout.autoRestart.restarting")
                } else {
                    tv("layout.autoRestart.updateReady", &named)
                };
                let words = Words::Status { title, detail: countdown_detail(left, hovered, held) };
                let pills = if restarting {
                    Vec::new()
                } else {
                    vec![pill("common.notNow", false, false), pill("layout.autoRestart.restartNow", true, false)]
                };
                let close = (!restarting).then(|| t("layout.autoRestart.dismissUpdate"));
                let strip = Strip { left: left as f32 / COUNTDOWN as f32, paused: !restarting && (hovered || held) };
                CardSpec { tall: true, words, pills, close, strip: Some(strip), ..base }
            }
            Kind::Ready => {
                let title = tv("layout.autoRestart.updateReady", &named);
                let words = Words::Status { title, detail: t("layout.autoRestart.restartToInstall") };
                let pills =
                    vec![pill("common.notNow", false, false), pill("launcherUpdate.restartNow", true, installing)];
                CardSpec { words, pills, close: Some(t("layout.autoRestart.dismissUpdate")), ..base }
            }
            Kind::Rollback => {
                let current = &cx.stores.ui.app_version;
                let detail = if current.is_empty() {
                    t("layout.autoRestart.thisVersionPulled")
                } else {
                    tv("layout.autoRestart.versionPulled", &[("version", Arg::Text(current.clone()))])
                };
                let words = Words::Status { title: tv("layout.autoRestart.rollbackAvailable", &named), detail };
                let pills =
                    vec![pill("common.notNow", false, false), pill("layout.autoRestart.rollBack", true, installing)];
                CardSpec { words, pills, close: Some(t("layout.autoRestart.dismissRollback")), ..base }
            }
        };
        let key = match kind {
            Kind::Auto => format!("auto-{version}"),
            Kind::Ready => format!("ready-{version}"),
            Kind::Rollback => format!("rollback-{version}"),
        };
        (key, spec)
    }
}

// ------------ Tests ------------
// The countdown's line: counting, paused by a hover or by a dialog, and restarting.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_countdown_line_says_why_it_waits() {
        assert_eq!(countdown_detail(0, true, true), t("layout.autoRestart.restartingDetail"));
        assert_eq!(countdown_detail(4, true, false), t("layout.autoRestart.pausedHovered"));
        assert_eq!(countdown_detail(4, false, true), t("layout.autoRestart.paused"));
        assert_eq!(countdown_detail(1, false, false), "Restarting to install in 1 second.");
        assert_eq!(countdown_detail(7, false, false), "Restarting to install in 7 seconds.");
    }
}
