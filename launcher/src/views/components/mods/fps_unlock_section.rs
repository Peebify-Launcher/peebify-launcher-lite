// ------------ FPS Unlock Section ------------
// The frame rate unlock settings on the Mods page: the switch with its live status, and under it the target frame
// rate and a lower cap while tabbed out.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use peebify_ui::event::Event;
use peebify_ui::look::{BoxLook, Content, Dim, Direction, Display, Edges, Fill, Style};
use peebify_ui::scene::{NodeId, Scene};
use serde_json::{json, Value};

use crate::views::app::Cx;
use crate::views::components::ui::controls::{SegmentProps, SegmentedControl, Toggle, ToggleProps};
use crate::views::components::ui::panels::{BoxProps, CardProps, GroupBox, GroupLabel, LabelProps, SettingCard};
use crate::views::components::ui::popover_menu::Fold;
use crate::views::components::ui::slider::{Slider, SliderOut, SliderProps};
use crate::views::components::ui::{flow, label, pad, plain_text, plate, Icon};
use crate::views::data::games::{game, GameId};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{GAUGE, MONITOR_OFF, TARGET};
use crate::views::lib::ipc::{parse, set_fps_unlock, FpsUnlock, FpsUnlockPatch, FpsUnlockState, FpsUnlockStatus};
use crate::views::lib::launcher_hooks::{fetch_remembered, reads, recall, remember_answer};
use crate::views::store::Changed;
use crate::views::theme::{self, black, hairline, pill, white, ACCENT_B, DANGER_SOFT, RED};

const MIN_FPS: f64 = 30.0;
const MAX_FPS: f64 = 360.0;
const FPS_STEP: f64 = 10.0;
const BACKGROUND_PRESETS: [&str; 4] = ["off", "10", "30", "60"];
const PILL_HEIGHT: f32 = 23.0;

// ------------ Config Rules ------------
// What the live status says once the game starts, a change merged over the shown config, the target kept in range,
// the tabbed-out choice read from and written to the config, and the config remembered for the next open.

// Returns the status tag's text and whether it is red, or nothing while idle.
pub fn status_pill(state: FpsUnlockState) -> Option<(&'static str, bool)> {
    match state {
        FpsUnlockState::Launching => Some(("settings.fpsUnlock.status.launching", false)),
        FpsUnlockState::Attaching => Some(("settings.fpsUnlock.status.attaching", false)),
        FpsUnlockState::Locating => Some(("settings.fpsUnlock.status.locating", false)),
        FpsUnlockState::Ready => Some(("settings.fpsUnlock.status.ready", false)),
        FpsUnlockState::Failed => Some(("common.failed", true)),
        FpsUnlockState::Idle => None,
    }
}

// Applies the live status to the config, clearing the next-launch note once the unlock attaches.
pub fn heard(config: FpsUnlock, status: &FpsUnlockStatus) -> FpsUnlock {
    let attached = !matches!(status.state, FpsUnlockState::Idle | FpsUnlockState::Failed);
    let mut next = config;
    next.session.state = status.state;
    next.session.error = status.error.clone();
    if attached {
        next.applies_next_launch = false;
    }
    next
}

// Merges a change over the config, keeping every field it does not name.
pub fn patched(config: FpsUnlock, patch: &FpsUnlockPatch) -> FpsUnlock {
    FpsUnlock {
        enabled: patch.enabled.unwrap_or(config.enabled),
        target_fps: patch.target_fps.unwrap_or(config.target_fps),
        power_save: patch.power_save.unwrap_or(config.power_save),
        background_fps: patch.background_fps.unwrap_or(config.background_fps),
        ..config
    }
}

// Keeps a target frame rate between 30 and 360.
pub fn clamped_target(value: f64) -> f64 {
    value.clamp(MIN_FPS, MAX_FPS)
}

// Formats a number without a decimal point when it is whole.
pub fn whole(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

// Returns the tabbed-out choice for the config, off or the cap.
pub fn tabbed_value(config: &FpsUnlock) -> String {
    if config.power_save {
        whole(config.background_fps)
    } else {
        "off".to_string()
    }
}

// Turns a tabbed-out choice into the matching change, or nothing for an unknown value.
pub fn tabbed_patch(value: &str) -> Option<FpsUnlockPatch> {
    if value == "off" {
        return Some(FpsUnlockPatch { power_save: Some(false), ..FpsUnlockPatch::default() });
    }
    let fps = value.parse::<f64>().ok()?;
    Some(FpsUnlockPatch { power_save: Some(true), background_fps: Some(fps), ..FpsUnlockPatch::default() })
}

// Writes the config in the answer shape remembered for the next open.
pub fn remembered(config: &FpsUnlock) -> Value {
    json!({
        "success": true,
        "supported": config.supported,
        "enabled": config.enabled,
        "targetFps": config.target_fps,
        "powerSave": config.power_save,
        "backgroundFps": config.background_fps,
        "session": { "state": config.session.state.as_str(), "error": config.session.error },
        "appliesNextLaunch": config.applies_next_launch,
    })
}

// ------------ Status Pill ------------
// The small rounded tag beside the title while the game starts: accent for the steps, red when it failed.

struct Pill {
    node: NodeId,
    text: NodeId,
    drawn: (&'static str, bool),
}

// Returns the status tag's box and ink, red when it failed and accent otherwise.
fn pill_look(danger: bool) -> (BoxLook, peebify_ui::Color) {
    let (fill, line, ink) = if danger {
        (peebify_ui::Color { a: 0.14, ..RED }, peebify_ui::Color { a: 0.28, ..RED }, DANGER_SOFT)
    } else {
        (peebify_ui::Color { a: 0.14, ..ACCENT_B }, peebify_ui::Color { a: 0.28, ..ACCENT_B }, white(1.0))
    };
    let (fill, border) = (Fill::Solid(fill), Some(hairline(line)));
    let look = BoxLook { fill, border, radius: pill(PILL_HEIGHT), shadows: Vec::new() };
    (look, ink)
}

// Draws the status tag's box and its upper-case text.
fn dress_pill(scene: &mut Scene, pill: &Pill) {
    let (look, ink) = pill_look(pill.drawn.1);
    let mut text = label(&t(pill.drawn.0), theme::sans(10.0, 500), ink);
    (text.upper, text.tracking_em) = (true, 0.08);
    scene.set_content(pill.node, Content::Box(look));
    scene.set_style(pill.node, Style { padding: pad(9.0, 4.0), shrink: 0.0, ..flow() });
    scene.set_content(pill.text, Content::Text(text));
}

// ------------ The Section ------------
// The config shows the last remembered answer until the fresh one is in, and the switch waits for either.
// A game without the unlock hides the whole section once its answer says so.

#[derive(Default)]
struct Inbox {
    fetched: Option<FpsUnlock>,
    applies: Option<bool>,
}

pub struct FpsUnlockSection {
    pub node: NodeId,
    heading: GroupLabel,
    group: GroupBox,
    card: SettingCard,
    toggle: Toggle,
    pill: Option<Pill>,
    fold: Fold,
    failure_slot: NodeId,
    failure: Option<NodeId>,
    next_slot: NodeId,
    next: Option<NodeId>,
    cap: SettingCard,
    slider: Slider,
    tabbed: SettingCard,
    presets: SegmentedControl,
    id: GameId,
    loaded: Option<FpsUnlock>,
    inbox: Rc<RefCell<Inbox>>,
    heard: Option<FpsUnlockStatus>,
    running: bool,
    drawn: bool,
}

// Adds a column node to the scene.
fn column(scene: &mut Scene, parent: NodeId, content: Content) -> NodeId {
    let node = scene.add(parent, content);
    scene.set_style(node, Style { direction: Direction::Column, ..flow() });
    node
}

// Adds a column node, or hands back the parent when there is no scene.
fn group_of(cx: &mut Cx, parent: NodeId, content: Content) -> NodeId {
    cx.scene().map_or(parent, |scene| column(scene, parent, content))
}

// Returns the section's style, taking no room when hidden.
fn section_style(hidden: bool) -> Style {
    let display = if hidden { Display::None } else { Display::Flex };
    let margin = Edges { top: Dim::Px(24.0), ..Edges::all(Dim::Px(0.0)) };
    Style { display, direction: Direction::Column, margin, ..flow() }
}

// Returns a setting card's 18 px icon.
fn tile(shape: &'static [&'static str]) -> Option<Icon> {
    Some(Icon { shape, size: 18.0, spin: false })
}

// Returns the tabbed-out cap choices, with off shown as no cap.
fn preset_options() -> Vec<(String, String)> {
    let shown = |value: &str| if value == "off" { t("settings.fpsUnlock.noCap") } else { value.to_string() };
    BACKGROUND_PRESETS.iter().map(|value| (value.to_string(), shown(value))).collect()
}

impl FpsUnlockSection {
    // Plants the FPS unlock section for a game and asks for its config.
    pub fn plant(cx: &mut Cx, parent: NodeId, id: GameId) -> FpsUnlockSection {
        let node = group_of(cx, parent, Content::Group);
        let heading = GroupLabel::plant(cx, node, LabelProps::default());
        let group = GroupBox::plant(cx, node, BoxProps::default());
        let card = SettingCard::plant(cx, group.node, CardProps::default());
        let toggle = Toggle::plant(cx, card.control, ToggleProps::default());
        let fold = match cx.scene() {
            Some(scene) => Fold::plant(scene, group.node),
            None => Fold::empty(group.node),
        };
        let inner = group_of(cx, fold.body, Content::Box(plate(black(0.14), None, 0.0)));
        let failure_slot = group_of(cx, inner, Content::Group);
        let next_slot = group_of(cx, inner, Content::Group);
        let cap = SettingCard::plant(cx, inner, CardProps::default());
        let slider = Slider::plant(cx, cap.control, SliderProps::default());
        let tabbed = SettingCard::plant(cx, inner, CardProps::default());
        let presets = SegmentedControl::plant(cx, tabbed.control, SegmentProps::default());
        let heard = cx.stores.games.fps_unlock.get(&id).cloned();
        let running = cx.stores.games.running.contains(&id);
        let mut section = FpsUnlockSection {
            node,
            heading,
            group,
            card,
            toggle,
            pill: None,
            fold,
            failure_slot,
            failure: None,
            next_slot,
            next: None,
            cap,
            slider,
            tabbed,
            presets,
            id,
            loaded: None,
            inbox: Rc::new(RefCell::new(Inbox::default())),
            heard,
            running,
            drawn: false,
        };
        section.fetch(cx);
        section.draw(cx);
        section
    }

    // Keeps a section planted for the game on screen when it has the unlock, and none otherwise.
    pub fn place(cx: &mut Cx, slot: NodeId, held: &mut Option<FpsUnlockSection>, shown: GameId) {
        let wanted = game(shown).fps_unlock.then_some(shown);
        match held.as_mut() {
            Some(section) if Some(section.id) == wanted => section.update(cx),
            _ => {
                if let Some(old) = held.take() {
                    old.remove(cx);
                }
                *held = wanted.map(|id| FpsUnlockSection::plant(cx, slot, id));
            }
        }
    }

    // Takes in fetched answers, live status and a game stop, then redraws.
    pub fn update(&mut self, cx: &mut Cx) {
        let inbox = std::mem::take(&mut *self.inbox.borrow_mut());
        if let Some(fetched) = inbox.fetched {
            self.loaded = Some(fetched);
        }
        if let Some(applies) = inbox.applies {
            self.change(cx, |config| FpsUnlock { applies_next_launch: applies, ..config });
        }
        let status = cx.stores.games.fps_unlock.get(&self.id).cloned();
        if status != self.heard {
            self.heard = status.clone();
            if let Some(status) = status {
                self.change(cx, |config| heard(config, &status));
            }
        }
        let running = cx.stores.games.running.contains(&self.id);
        if self.running && !running {
            self.change(cx, |config| FpsUnlock { applies_next_launch: false, ..config });
        }
        self.running = running;
        self.draw(cx);
    }

    // Saves switch, slider and tabbed-out changes, telling whether it took the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut took = false;
        self.fold.event(cx, event);
        if let Some(on) = self.toggle.event(cx, event) {
            self.save(cx, FpsUnlockPatch { enabled: Some(on), ..FpsUnlockPatch::default() });
            took = true;
        }
        match self.slider.event(cx, event) {
            Some(SliderOut::Commit(value)) => {
                self.set_target(cx, f64::from(value));
                took = true;
            }
            Some(SliderOut::Draft(_)) => took = true,
            None => {}
        }
        if let Some(patch) = self.presets.event(cx, event).as_deref().and_then(tabbed_patch) {
            self.save(cx, patch);
            took = true;
        }
        took
    }

    // Removes the section and its controls from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.fold.stop(cx);
        self.toggle.remove(cx);
        self.slider.remove(cx);
        self.presets.remove(cx);
        self.cap.remove(cx);
        self.tabbed.remove(cx);
        self.card.remove(cx);
        self.heading.remove(cx);
        self.group.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Returns the config to show, the fresh one or else the last remembered answer.
    fn shown(&self, cx: &mut Cx) -> Option<FpsUnlock> {
        self.loaded.clone().or_else(|| recall(cx.ui, &reads::fps_unlock(self.id)).map(parse))
    }

    // Changes the shown config, doing nothing until one is known.
    fn change(&mut self, cx: &mut Cx, change: impl FnOnce(FpsUnlock) -> FpsUnlock) {
        if let Some(base) = self.shown(cx) {
            self.loaded = Some(change(base));
        }
    }

    // Asks for the game's config and posts the answer to the section's inbox.
    fn fetch(&self, cx: &mut Cx) {
        let inbox = Rc::downgrade(&self.inbox);
        fetch_remembered(cx, &reads::fps_unlock(self.id), move |cx, _, answer| {
            if let (Some(inbox), Some(answer)) = (Weak::upgrade(&inbox), answer) {
                inbox.borrow_mut().fetched = Some(parse(&answer));
                cx.stores.changed.insert(Changed::FPS);
            }
        });
    }

    // Shows a change at once, remembers it and sends it, taking the next-launch reply later.
    fn save(&mut self, cx: &mut Cx, patch: FpsUnlockPatch) {
        let shown = self.shown(cx);
        self.change(cx, |config| patched(config, &patch));
        if let Some(shown) = shown {
            remember_answer(cx.ui, &reads::fps_unlock(self.id), remembered(&patched(shown, &patch)));
        }
        let inbox = Rc::downgrade(&self.inbox);
        set_fps_unlock(cx, self.id, &patch, move |cx, _, applies| {
            if let (Some(inbox), Some(applies)) = (Weak::upgrade(&inbox), applies) {
                inbox.borrow_mut().applies = Some(applies);
                cx.stores.changed.insert(Changed::FPS);
            }
        });
        self.draw(cx);
    }

    // Saves a new target frame rate when it differs from the current one.
    fn set_target(&mut self, cx: &mut Cx, value: f64) {
        let clamped = clamped_target(value);
        let config = self.shown(cx).filter(|config| config.supported);
        if config.is_some_and(|config| config.target_fps != clamped) {
            self.save(cx, FpsUnlockPatch { target_fps: Some(clamped), ..FpsUnlockPatch::default() });
        }
    }

    // Draws the switch, status tag, notes, slider and tabbed-out cap from the shown config.
    fn draw(&mut self, cx: &mut Cx) {
        let shown = self.shown(cx);
        let ready = shown.is_some();
        let config = shown.filter(|config| config.supported);
        let enabled = config.as_ref().is_some_and(|config| config.enabled);
        let name = game(self.id).name;
        let title = t("settings.fpsUnlock.title");
        if let Some(scene) = cx.scene() {
            scene.set_style(self.node, section_style(ready && config.is_none()));
        }
        self.heading.set(cx, LabelProps { label: t("settings.groups.fpsUnlock"), ..LabelProps::default() });
        let description = tv("settings.fpsUnlock.description", &[("game", Arg::Text(name.to_string()))]);
        let (icon, description) = (tile(GAUGE), Some(description));
        self.card.set(cx, CardProps { title: title.clone(), description, icon, ..CardProps::default() });
        self.toggle.set(cx, ToggleProps { checked: enabled, disabled: !ready, aria: Some(title), compact: false });
        let pill = config.as_ref().and_then(|config| status_pill(config.session.state));
        self.draw_pill(cx, pill);
        match (self.drawn, enabled) {
            (true, _) => self.fold.go(cx, enabled),
            (false, true) => self.fold.set_now(cx, true),
            (false, false) => {}
        }
        self.drawn = true;
        let failure = config
            .as_ref()
            .filter(|config| config.session.state == FpsUnlockState::Failed)
            .and_then(|config| config.session.error.clone())
            .filter(|error| !error.is_empty());
        let next = config
            .as_ref()
            .filter(|config| config.applies_next_launch)
            .map(|_| tv("settings.fpsUnlock.nextLaunch", &[("game", Arg::Text(name.to_string()))]));
        if let Some(scene) = cx.scene() {
            line(scene, self.failure_slot, &mut self.failure, failure.map(|text| (text, DANGER_SOFT)));
            line(scene, self.next_slot, &mut self.next, next.map(|text| (text, white(0.55))));
        }
        let fallback = FpsUnlock::default();
        let values = config.as_ref().unwrap_or(&fallback);
        let cap_title = t("settings.fpsUnlock.capTitle");
        let cap = CardProps {
            title: cap_title.clone(),
            description: Some(t("settings.fpsUnlock.capDescription")),
            icon: tile(TARGET),
            disabled: !ready,
            ..CardProps::default()
        };
        self.cap.set(cx, cap);
        let slider = SliderProps {
            min: MIN_FPS as f32,
            max: MAX_FPS as f32,
            step: FPS_STEP as f32,
            value: values.target_fps as f32,
            unit: t("settings.fpsUnlock.fpsUnit"),
            ticks: vec![whole(MIN_FPS), whole(MAX_FPS)],
            disabled: false,
            aria: Some(cap_title),
            compact: false,
        };
        self.slider.set(cx, slider);
        let tabbed = CardProps {
            title: t("settings.fpsUnlock.tabbedOut"),
            description: Some(t("settings.fpsUnlock.tabbedOutDescription")),
            icon: tile(MONITOR_OFF),
            disabled: !ready,
            ..CardProps::default()
        };
        self.tabbed.set(cx, tabbed);
        let presets = SegmentProps {
            options: preset_options(),
            value: tabbed_value(values),
            aria: Some(t("settings.fpsUnlock.tabbedOutAria")),
            ..SegmentProps::default()
        };
        self.presets.set(cx, presets);
    }

    // Adds, updates or removes the status tag beside the title.
    fn draw_pill(&mut self, cx: &mut Cx, wanted: Option<(&'static str, bool)>) {
        let badge = self.card.badge;
        let Some(scene) = cx.scene() else {
            return;
        };
        match (wanted, self.pill.as_mut()) {
            (Some(drawn), Some(pill)) => {
                pill.drawn = drawn;
                dress_pill(scene, pill);
            }
            (Some(drawn), None) => {
                let node = scene.add(badge, Content::Box(BoxLook::default()));
                let text = scene.add(node, plain_text());
                scene.set_style(text, flow());
                let pill = Pill { node, text, drawn };
                dress_pill(scene, &pill);
                self.pill = Some(pill);
            }
            (None, _) => {
                if let Some(pill) = self.pill.take() {
                    scene.remove(pill.node);
                }
            }
        }
    }
}

// Shows, updates or removes a wrapped note line in its slot.
fn line(scene: &mut Scene, slot: NodeId, at: &mut Option<NodeId>, wanted: Option<(String, peebify_ui::Color)>) {
    match (wanted, *at) {
        (Some((text, color)), node) => {
            let node = node.unwrap_or_else(|| {
                let node = scene.add(slot, plain_text());
                scene.set_style(node, Style { padding: pad(20.0, 12.0), ..flow() });
                node
            });
            let mut look = label(&text, theme::sans(12.5, 400), color);
            (look.line_height, look.wrap) = (theme::LEADING_SNUG, Some(100_000.0));
            scene.set_content(node, Content::Text(look));
            *at = Some(node);
        }
        (None, Some(node)) => {
            scene.remove(node);
            *at = None;
        }
        (None, None) => {}
    }
}

// ------------ Tests ------------
// The status tags, what the live status and a change do to the config, the target range, the tabbed-out choice both
// ways, and a remembered config reading back as itself.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc::FpsSession;

    fn config() -> FpsUnlock {
        FpsUnlock { supported: true, enabled: true, applies_next_launch: true, ..FpsUnlock::default() }
    }

    fn status(state: FpsUnlockState, error: Option<&str>) -> FpsUnlockStatus {
        FpsUnlockStatus { game_id: "genshin".to_string(), state, error: error.map(str::to_string) }
    }

    #[test]
    fn the_steps_show_an_accent_tag_a_failure_a_red_one_and_idle_none() {
        assert_eq!(status_pill(FpsUnlockState::Ready), Some(("settings.fpsUnlock.status.ready", false)));
        assert_eq!(status_pill(FpsUnlockState::Locating), Some(("settings.fpsUnlock.status.locating", false)));
        assert_eq!(status_pill(FpsUnlockState::Failed), Some(("common.failed", true)));
        assert_eq!(status_pill(FpsUnlockState::Idle), None);
    }

    #[test]
    fn an_attached_status_clears_the_next_launch_note_and_a_failure_keeps_it() {
        let attached = heard(config(), &status(FpsUnlockState::Attaching, None));
        assert_eq!((attached.session.state, attached.applies_next_launch), (FpsUnlockState::Attaching, false));
        let failed = heard(config(), &status(FpsUnlockState::Failed, Some("No access.")));
        assert_eq!(failed.session, FpsSession { state: FpsUnlockState::Failed, error: Some("No access.".to_string()) });
        assert!(failed.applies_next_launch);
        assert!(heard(config(), &status(FpsUnlockState::Idle, None)).applies_next_launch);
    }

    #[test]
    fn a_change_merges_only_the_fields_it_names() {
        let patch = FpsUnlockPatch { target_fps: Some(144.0), ..FpsUnlockPatch::default() };
        let next = patched(config(), &patch);
        assert_eq!((next.target_fps, next.enabled, next.background_fps), (144.0, true, 30.0));
        assert_eq!(clamped_target(10.0), 30.0);
        assert_eq!(clamped_target(500.0), 360.0);
        assert_eq!(clamped_target(144.0), 144.0);
    }

    #[test]
    fn the_tabbed_out_choice_reads_off_or_the_cap_and_writes_the_matching_change() {
        let mut shown = config();
        assert_eq!(tabbed_value(&shown), "off");
        shown.power_save = true;
        shown.background_fps = 10.0;
        assert_eq!(tabbed_value(&shown), "10");
        assert_eq!(tabbed_patch("off"), Some(FpsUnlockPatch { power_save: Some(false), ..FpsUnlockPatch::default() }));
        let capped = tabbed_patch("60").map(|patch| (patch.power_save, patch.background_fps));
        assert_eq!(capped, Some((Some(true), Some(60.0))));
        assert_eq!(tabbed_patch("fast"), None);
        assert_eq!((whole(360.0), whole(2.5)), ("360".to_string(), "2.5".to_string()));
        let options = preset_options();
        assert_eq!(options.iter().map(|(value, _)| value.as_str()).collect::<Vec<_>>(), BACKGROUND_PRESETS);
    }

    #[test]
    fn a_remembered_config_reads_back_as_itself() {
        let mut shown = config();
        shown.session = FpsSession { state: FpsUnlockState::Failed, error: Some("Denied.".to_string()) };
        shown.target_fps = 165.0;
        assert_eq!(parse::<FpsUnlock>(&remembered(&shown)), shown);
    }

    #[test]
    fn a_section_hidden_for_an_unsupported_game_takes_no_room() {
        assert_eq!(section_style(true).display, Display::None);
        assert_eq!(section_style(false).margin.top, Dim::Px(24.0));
        assert_eq!(pill_look(true).1, DANGER_SOFT);
        assert_eq!(pill_look(false).0.radius, pill(PILL_HEIGHT));
    }
}
