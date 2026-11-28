// ------------ Banners ------------
// The status cards that drop in at the top of the window and their parts, the column they hang in between the rail and
// the window controls, the offline banner and the launcher update card.

use std::time::Duration;

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{Fit, ImageLook};
use peebify_ui::look::{Align, Clip, Content, Corners, Dim, Direction, Display, Edges, Position, Shadow, Style};
use peebify_ui::motion::Timed;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::Color;

use super::update_banner::UpdateBanner;
use crate::views::app::{self, Cx};
use crate::views::components::ui::tooltip::{IconButton, IconButtonProps, IconLook, Placement};
use crate::views::components::ui::{
    activated, flow, label, lit, plain_box, plain_text, plant_icon, plate, pressable, Icon, Ink,
};
use crate::views::lib::assets;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{LOADER_2, WIFI, WIFI_OFF, X};
use crate::views::lib::ipc::network_recheck;
use crate::views::lib::motion::{EASE_BUD, EASE_IN, LINEAR, SPRING_DRIP};
use crate::views::store::ui_store::network_changed;
use crate::views::store::Changed;
use crate::views::theme::{self, progress_fill, white, Recipe, RADIUS_KEY, RADIUS_SMALL, RADIUS_UI};

pub const WIDE: f32 = 560.0;
pub const UPDATE_WIDTH: f32 = 520.0;
const SHOW_FADE: Timed = Timed { curve: EASE_BUD, ms: 160 };
const HIDE: Timed = Timed { curve: EASE_IN, ms: 240 };
const STRIP_TICK: Timed = Timed { curve: LINEAR, ms: 1000 };
const DROP: [(Property, f32); 4] =
    [(Property::Opacity, 0.0), (Property::OffsetY, -44.0), (Property::ScaleX, 0.55), (Property::ScaleY, 0.7)];
const RAISE: [(Property, f32); 4] =
    [(Property::Opacity, 0.0), (Property::OffsetY, -44.0), (Property::ScaleX, 0.7), (Property::ScaleY, 0.8)];
const RETRY_SECONDS: f64 = 15.0;
const RECOVERED: Duration = Duration::from_millis(2400);
const TICK: Duration = Duration::from_secs(1);

// ------------ What A Card Shows ------------
// A tone tile with its icon or the app's own mark, a title with its detail line or one message, pill buttons, a close
// button, and the countdown strip along the bottom edge.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Amber,
    Green,
    Red,
    Neutral,
}

// Returns a tone's tile fill and icon colour.
fn tone_colors(tone: Tone) -> (Color, Color) {
    let rgba = |r, g, b, a| Color { r, g, b, a };
    match tone {
        Tone::Amber => (rgba(252, 211, 77, 0.14), rgba(252, 211, 77, 1.0)),
        Tone::Green => (rgba(110, 231, 183, 0.14), rgba(110, 231, 183, 1.0)),
        Tone::Red => (rgba(248, 113, 113, 0.14), rgba(252, 165, 165, 1.0)),
        Tone::Neutral => (white(0.08), white(0.8)),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Mark {
    Tone(Tone, Icon),
    App,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Words {
    Status { title: String, detail: String },
    Message(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PillSpec {
    pub label: String,
    pub primary: bool,
    pub disabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Strip {
    pub left: f32,
    pub paused: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Width {
    Most(f32),
    Fixed(f32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct CardSpec {
    pub width: Width,
    pub tall: bool,
    pub mark: Mark,
    pub words: Words,
    pub pills: Vec<PillSpec>,
    pub close: Option<String>,
    pub strip: Option<Strip>,
}

impl CardSpec {
    // Returns the card's kinds of parts, which decide whether a change plants them again.
    fn shape(&self) -> (bool, bool, usize, bool, bool) {
        let words = matches!(self.words, Words::Message(_));
        (self.mark == Mark::App, words, self.pills.len(), self.close.is_some(), self.strip.is_some())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardOut {
    Pill(usize),
    Close,
    Hover(bool),
    Gone,
}

// ------------ Pill Button ------------
// The small rounded button of a card: white when it is the main action, a hairline otherwise, faded while off.

pub struct Pill {
    pub node: NodeId,
    text: NodeId,
    spec: PillSpec,
}

impl Pill {
    // Builds a pill button for a card.
    fn plant(scene: &mut Scene, parent: NodeId, spec: PillSpec) -> Pill {
        let node = scene.add(parent, plain_box());
        let text = scene.add(node, plain_text());
        let mut pill = Pill { node, text, spec: PillSpec::default() };
        pill.dress(scene, spec);
        pill
    }

    // Draws the pill, white for the main action and a hairline otherwise, faded and inert while off.
    fn dress(&mut self, scene: &mut Scene, spec: PillSpec) {
        let ink = Color { r: 18, g: 18, b: 22, a: 1.0 };
        let (rest, hover, color, side) = if spec.primary {
            (plate(white(1.0), None, 13.0), plate(theme::ACCENT_B, None, 13.0), ink, 12.0)
        } else {
            let line = Some((white(0.15), false));
            (plate(white(0.0), line, 13.0), plate(white(0.1), line, 13.0), white(0.85), 13.0)
        };
        let style = Style {
            size: (Dim::Auto, Dim::Px(26.0)),
            align: Align::Center,
            padding: Edges { top: 0.0, right: side, bottom: 0.0, left: side },
            shrink: 0.0,
            ..flow()
        };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_style(self.node, style);
        let inert = Input { inert: true, cursor: Cursor::NotAllowed, ..pressable(Focus::Stop, false) };
        scene.set_input(self.node, if spec.disabled { inert } else { pressable(Focus::Stop, false) });
        scene.set_states(self.node, lit(&rest, hover, None));
        scene.set_access(self.node, Access::new(Role::Button, &spec.label));
        scene.set(self.node, Property::Opacity, if spec.disabled { 0.45 } else { 1.0 });
        scene.set_content(self.text, Content::Text(label(&spec.label, theme::sans(12.0, 600), color)));
        self.spec = spec;
    }

    // Tells whether the pill was activated while it is on.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        !self.spec.disabled && activated(cx, self.node, event)
    }
}

// ------------ Status Card ------------
// The card drips down from the top edge on the drip spring and rises away when it goes; its parts are planted again
// only when their kinds change, so a countdown or a changed line never replays the entrance.

#[derive(Default)]
struct Parts {
    nodes: Vec<NodeId>,
    tile: Option<NodeId>,
    icon: Option<NodeId>,
    title: Option<NodeId>,
    detail: Option<NodeId>,
    pills: Vec<Pill>,
    close: Option<IconButton>,
    strip: Option<NodeId>,
}

pub struct StatusCard {
    pub node: NodeId,
    parts: Parts,
    spec: CardSpec,
    leaving: Option<u32>,
}

// Returns the status card's rounded glass.
fn card_look() -> Content {
    Content::Glass(GlassLook { radius: Corners::all(RADIUS_UI), ..theme::glass(Recipe::Status) })
}

// Returns the card's style for its width rule and height.
fn card_style(spec: &CardSpec) -> Style {
    let (size, max) = match spec.width {
        Width::Most(most) => ((Dim::Auto, Dim::Auto), (Dim::Px(most), Dim::Auto)),
        Width::Fixed(width) => ((Dim::Px(width), Dim::Auto), (Dim::Pct(100.0), Dim::Auto)),
    };
    let bottom = if spec.tall { 14.0 } else { 10.0 };
    Style {
        direction: Direction::Row,
        align: Align::Center,
        gap: (12.0, 0.0),
        padding: Edges { top: 10.0, right: 11.0, bottom, left: 10.0 },
        size,
        max,
        shrink: 1.0,
        ..flow()
    }
}

impl StatusCard {
    // Builds a status card that drips down from the top edge, with its parts.
    pub fn plant(cx: &mut Cx, parent: NodeId, spec: CardSpec) -> StatusCard {
        let mut card = StatusCard { node: parent, parts: Parts::default(), spec: spec.clone(), leaving: None };
        let Some(scene) = cx.scene() else {
            return card;
        };
        card.node = scene.add(parent, card_look());
        scene.set_style(card.node, card_style(&spec));
        scene.set_origin(card.node, (0.5, 0.0));
        scene.set_input(card.node, Input { hit: Hit::Box, ..Input::default() });
        scene.set_access(card.node, Access::new(Role::Status, ""));
        for (property, value) in DROP {
            scene.set(card.node, property, value);
        }
        let rest = [(Property::OffsetY, 0.0), (Property::ScaleX, 1.0), (Property::ScaleY, 1.0)];
        scene.animate(card.node, &rest, SPRING_DRIP);
        scene.animate(card.node, &[(Property::Opacity, 1.0)], SHOW_FADE);
        card.build(cx);
        card
    }

    // Shows a new spec, planting the parts again only when their kinds change and never while leaving.
    pub fn set(&mut self, cx: &mut Cx, spec: CardSpec) {
        if spec == self.spec || self.leaving.is_some() {
            return;
        }
        let rebuild = spec.shape() != self.spec.shape();
        let old = std::mem::replace(&mut self.spec, spec);
        if let Some(scene) = cx.scene() {
            scene.set_style(self.node, card_style(&self.spec));
        }
        if rebuild {
            self.clear(cx);
            self.build(cx);
            return;
        }
        self.refresh(cx, &old);
    }

    // Raises the card away and sets the timer that removes it, safe to call twice.
    pub fn leave(&mut self, cx: &mut Cx) {
        if self.leaving.is_some() {
            return;
        }
        if let Some(scene) = cx.scene() {
            scene.animate(self.node, &RAISE, HIDE);
        }
        self.leaving = Some(cx.timer(Duration::from_millis(u64::from(HIDE.ms))));
    }

    // Reports the card's hover, close, pill presses and when it has gone after leaving.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<CardOut> {
        if let Event::Timer(id) = event {
            if self.leaving == Some(*id) {
                if let Some(scene) = cx.scene() {
                    scene.remove(self.node);
                }
                return Some(CardOut::Gone);
            }
        }
        if self.leaving.is_some() {
            return None;
        }
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                return Some(CardOut::Hover(*on));
            }
        }
        if let Some(close) = self.parts.close.as_mut() {
            if close.event(cx, event).is_some() {
                return Some(CardOut::Close);
            }
        }
        self.parts.pills.iter_mut().position(|pill| pill.event(cx, event)).map(CardOut::Pill)
    }

    // Removes the card's parts and its close button.
    fn clear(&mut self, cx: &mut Cx) {
        let parts = std::mem::take(&mut self.parts);
        if let Some(close) = parts.close {
            close.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            for node in parts.nodes {
                scene.remove(node);
            }
        }
    }

    // Plants the card's tile, words, pills, countdown strip and close button for its spec.
    fn build(&mut self, cx: &mut Cx) {
        let spec = self.spec.clone();
        let Some(scene) = cx.scene() else {
            return;
        };
        let mut parts = Parts::default();
        let tile = scene.add(self.node, plain_box());
        scene.set_style(
            tile,
            Style {
                size: (Dim::Px(32.0), Dim::Px(32.0)),
                align: Align::Center,
                justify: Align::Center,
                shrink: 0.0,
                ..flow()
            },
        );
        parts.nodes.push(tile);
        parts.tile = Some(tile);
        let column = scene.add(self.node, Content::Group);
        scene.set_style(
            column,
            Style { direction: Direction::Column, grow: 1.0, shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() },
        );
        parts.nodes.push(column);
        parts.title = Some(scene.add(column, plain_text()));
        if matches!(spec.words, Words::Status { .. }) {
            parts.detail = Some(scene.add(column, plain_text()));
        }
        if !spec.pills.is_empty() {
            let row = scene.add(self.node, Content::Group);
            scene.set_style(row, Style { direction: Direction::Row, gap: (6.0, 0.0), shrink: 0.0, ..flow() });
            parts.nodes.push(row);
            parts.pills = spec.pills.iter().map(|pill| Pill::plant(scene, row, pill.clone())).collect();
        }
        if spec.strip.is_some() {
            let edge = scene.add(self.node, Content::Group);
            let within = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(1.0)), ..Style::default() };
            scene.set_style(edge, within);
            scene.set_input(edge, Input { hit: Hit::None, ..Input::default() });
            scene.set_clip(edge, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
            let track = scene.add(edge, Content::Box(plate(white(0.06), None, 0.0)));
            let inset = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
            scene.set_style(
                track,
                Style { position: Position::Absolute, inset, size: (Dim::Auto, Dim::Px(3.0)), ..Style::default() },
            );
            let glow = Shadow { dx: 0.0, dy: 0.0, blur: 8.0, spread: 0.0, color: white(0.45), inset: false };
            let fill = peebify_ui::look::BoxLook {
                fill: progress_fill(),
                border: None,
                radius: Corners { tl: 0.0, tr: 1.5, br: 1.5, bl: 0.0 },
                shadows: vec![glow],
            };
            let bar = scene.add(track, Content::Box(fill));
            scene.set_style(
                bar,
                Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() },
            );
            scene.set_origin(bar, (0.0, 0.5));
            parts.nodes.push(edge);
            parts.strip = Some(bar);
        }
        self.parts = parts;
        if let Some(close) = spec.close.clone() {
            self.parts.close = Some(IconButton::plant(cx, self.node, close_props(close)));
        }
        let unset = Mark::Tone(Tone::Neutral, Icon { shape: &[], size: 0.0, spin: false });
        let blank = CardSpec { mark: unset, strip: None, ..spec.clone() };
        self.refresh(cx, &blank);
    }

    // Redraws only the parts that changed, easing the countdown strip each tick.
    fn refresh(&mut self, cx: &mut Cx, old: &CardSpec) {
        let spec = self.spec.clone();
        if let Some(close) = self.parts.close.as_mut() {
            close.set(cx, close_props(spec.close.clone().unwrap_or_default()));
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        if spec.mark != old.mark {
            if let Some(icon) = self.parts.icon.take() {
                scene.remove(icon);
            }
            if let Some(tile) = self.parts.tile {
                self.parts.icon = Some(dress_mark(scene, tile, &spec.mark));
            }
        }
        match (&spec.words, self.parts.title, self.parts.detail) {
            (Words::Status { title, detail }, Some(head), Some(line)) => {
                let mut head_look = label(title, theme::sans(13.0, 600), white(1.0));
                head_look.line_height = peebify_ui::text::LineHeight::Times(1.3);
                scene.set_content(head, Content::Text(head_look));
                let mut line_look = label(detail, theme::sans(12.0, 400), white(0.6));
                line_look.tabular = true;
                scene.set_content(line, Content::Text(line_look));
            }
            (Words::Message(message), Some(head), _) => {
                let mut look = label(message, theme::sans(13.0, 500), white(0.85));
                (look.line_height, look.wrap) = (peebify_ui::text::LineHeight::Times(1.4), Some(100_000.0));
                scene.set_content(head, Content::Text(look));
            }
            _ => {}
        }
        for (pill, wanted) in self.parts.pills.iter_mut().zip(spec.pills.iter()) {
            if pill.spec != *wanted {
                pill.dress(scene, wanted.clone());
            }
        }
        if let (Some(bar), Some(strip)) = (self.parts.strip, spec.strip) {
            let to = [
                (Property::ScaleX, strip.left.clamp(0.0, 1.0)),
                (Property::Opacity, if strip.paused { 0.35 } else { 1.0 }),
            ];
            if old.strip.is_none() {
                for (property, value) in to {
                    scene.set(bar, property, value);
                }
            } else {
                scene.animate(bar, &to, STRIP_TICK);
            }
        }
    }
}

// Draws the tone tile with its icon, or the app's own mark, and returns the mark's node.
fn dress_mark(scene: &mut Scene, tile: NodeId, mark: &Mark) -> NodeId {
    match mark {
        Mark::Tone(tone, icon) => {
            let (fill, ink) = tone_colors(*tone);
            scene.set_content(tile, Content::Box(plate(fill, None, RADIUS_KEY)));
            plant_icon(scene, tile, *icon, ink)
        }
        Mark::App => {
            scene.set_content(tile, Content::Box(plate(white(0.0), None, RADIUS_KEY)));
            let image = assets::source("/icons/app.png").map(|source| ImageLook {
                fit: Fit::Contain,
                radius: Corners::all(RADIUS_KEY),
                ..ImageLook::of(source)
            });
            let node = scene.add(tile, image.map_or(Content::Group, Content::Image));
            scene.set_style(node, Style { size: (Dim::Px(32.0), Dim::Px(32.0)), ..flow() });
            node
        }
    }
}

// Returns the props for the card's small close button.
fn close_props(label: String) -> IconButtonProps {
    let look = IconLook {
        side: 22.0,
        radius: RADIUS_SMALL,
        fill: white(0.0),
        hover_fill: white(0.1),
        ink: Ink { rest: white(0.45), hover: white(1.0) },
        press_scale: None,
    };
    let icon = Some(Icon { shape: X, size: 12.0, spin: false });
    IconButtonProps {
        label,
        tip: Some(String::new()),
        placement: Placement::Bottom,
        look,
        icon,
        ..IconButtonProps::default()
    }
}

// ------------ One Card At A Time ------------
// A banner's card while it shows, and the cards still rising away. With `wait` a new card follows only once the old
// one has gone, as AnimatePresence's wait mode; otherwise both move at once.

#[derive(Default)]
pub struct Presence {
    shown: Option<(String, StatusCard)>,
    leaving: Vec<StatusCard>,
    wait: bool,
}

impl Presence {
    // Returns a presence where a new card waits until the old one has gone.
    pub fn waiting() -> Presence {
        Presence { wait: true, ..Presence::default() }
    }

    // Shows the wanted card, updating it in place when its key is the same and replacing it otherwise.
    pub fn show(&mut self, cx: &mut Cx, slot: NodeId, wanted: Option<(String, CardSpec)>) {
        let same = matches!((&self.shown, &wanted), (Some((key, _)), Some((next, _))) if key == next);
        if same {
            if let (Some((_, card)), Some((_, spec))) = (self.shown.as_mut(), wanted) {
                card.set(cx, spec);
            }
            return;
        }
        if let Some((_, mut card)) = self.shown.take() {
            card.leave(cx);
            self.leaving.push(card);
        }
        if self.wait && !self.leaving.is_empty() {
            return;
        }
        if let Some((key, spec)) = wanted {
            self.shown = Some((key, StatusCard::plant(cx, slot, spec)));
        }
    }

    // Tells whether no card is shown or still leaving.
    pub fn idle(&self) -> bool {
        self.shown.is_none() && self.leaving.is_empty()
    }

    // Drops cards that have gone and passes other events to the shown card.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<CardOut> {
        if let Some(at) = self.leaving.iter_mut().position(|card| card.event(cx, event) == Some(CardOut::Gone)) {
            self.leaving.remove(at);
            return Some(CardOut::Gone);
        }
        self.shown.as_mut().and_then(|(_, card)| card.event(cx, event))
    }
}

// Returns a banner slot's style, hidden while it is empty.
fn slot_style(empty: bool) -> Style {
    Style {
        display: if empty { Display::None } else { Display::Flex },
        direction: Direction::Column,
        align: Align::Center,
        gap: (0.0, 8.0),
        align_self: Some(Align::Stretch),
        ..flow()
    }
}

// Adds an empty, hidden slot for one banner kind.
pub fn plant_slot(scene: &mut Scene, parent: NodeId) -> NodeId {
    let slot = scene.add(parent, Content::Group);
    scene.set_style(slot, slot_style(true));
    scene.set_input(slot, Input { hit: Hit::Children, ..Input::default() });
    slot
}

// Hides the slot while its banner has no card and shows it otherwise.
pub fn show_slot(cx: &mut Cx, slot: NodeId, presence: &Presence) {
    if let Some(scene) = cx.scene() {
        scene.set_style(slot, slot_style(presence.idle()));
    }
}

// ------------ Offline Banner ------------
// "You're offline" while the network is down, counting down to the backend's next try (the number restarts after a
// manual check), with Retry and a close; coming back shows "Back online" for 2.4 s. Going offline again un-dismisses.

pub struct OfflineBanner {
    slot: NodeId,
    presence: Presence,
    online: bool,
    was_offline: bool,
    dismissed: bool,
    checking: bool,
    recovered: Option<u32>,
    next: f64,
    tick: Option<u32>,
}

impl OfflineBanner {
    // Builds the offline banner in its own slot.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> OfflineBanner {
        let slot = cx.scene().map_or(parent, |scene| plant_slot(scene, parent));
        let mut banner = OfflineBanner {
            slot,
            presence: Presence::default(),
            online: true,
            was_offline: false,
            dismissed: false,
            checking: false,
            recovered: None,
            next: RETRY_SECONDS,
            tick: None,
        };
        banner.update(cx);
        banner
    }

    // Follows the network state, showing Back online for a moment after an outage.
    pub fn update(&mut self, cx: &mut Cx) {
        let online = cx.stores.ui.online;
        if online != self.online {
            self.online = online;
            if !online {
                (self.was_offline, self.dismissed, self.recovered, self.next) = (true, false, None, RETRY_SECONDS);
            } else if self.was_offline {
                self.was_offline = false;
                self.recovered = Some(cx.timer(RECOVERED));
            }
        }
        self.arm(cx);
        self.draw(cx);
    }

    // Takes the result of a manual check and restarts the countdown.
    pub fn rechecked(&mut self, cx: &mut Cx, online: Option<bool>) {
        if let Some(online) = online {
            network_changed(cx.stores, online);
        }
        (self.next, self.checking) = (RETRY_SECONDS, false);
        self.update(cx);
    }

    // Handles the countdown, Back online timer, close and Retry, which starts a manual network check.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Timer(id) = event {
            if self.recovered == Some(*id) {
                self.recovered = None;
                self.draw(cx);
                return true;
            }
            if self.tick == Some(*id) {
                self.tick = None;
                self.next = if self.next <= 1.0 { RETRY_SECONDS } else { self.next - 1.0 };
                self.arm(cx);
                self.draw(cx);
                return true;
            }
        }
        match self.presence.event(cx, event) {
            Some(CardOut::Close) => {
                self.dismissed = true;
                self.draw(cx);
            }
            Some(CardOut::Pill(_)) if !self.checking => {
                self.checking = true;
                network_recheck(cx, |cx, screens, online| {
                    if let Some(shell) = app::shell(screens) {
                        shell.banners.offline.rechecked(cx, online);
                    }
                    cx.stores.changed.insert(Changed::UI);
                });
                self.draw(cx);
            }
            Some(CardOut::Gone) => show_slot(cx, self.slot, &self.presence),
            Some(_) => {}
            None => return false,
        }
        true
    }

    // Runs the one second countdown only while offline, not dismissed and not checking.
    fn arm(&mut self, cx: &mut Cx) {
        let counting = !self.online && !self.dismissed && !self.checking;
        if counting && self.tick.is_none() {
            self.tick = Some(cx.timer(TICK));
        } else if !counting {
            self.tick = None;
        }
    }

    // Draws the offline, checking or back online card, or none when dismissed or online.
    fn draw(&mut self, cx: &mut Cx) {
        let shown = !self.dismissed && (!self.online || self.recovered.is_some());
        let spec = shown.then(|| {
            let (mark, words, pills) = if self.online {
                let words =
                    Words::Status { title: t("layout.offline.backOnline"), detail: t("layout.offline.restored") };
                (Mark::Tone(Tone::Green, Icon { shape: WIFI, size: 16.0, spin: false }), words, Vec::new())
            } else {
                let icon = if self.checking { LOADER_2 } else { WIFI_OFF };
                let detail = if self.checking {
                    t("layout.offline.checking")
                } else {
                    tv("layout.offline.retrying", &[("seconds", Arg::Number(self.next))])
                };
                let words = Words::Status { title: t("layout.offline.title"), detail };
                let pill = PillSpec { label: t("common.retry"), primary: false, disabled: self.checking };
                (Mark::Tone(Tone::Amber, Icon { shape: icon, size: 16.0, spin: self.checking }), words, vec![pill])
            };
            let close = Some(t("layout.offline.dismiss"));
            let spec = CardSpec { width: Width::Most(WIDE), tall: false, mark, words, pills, close, strip: None };
            ("offline".to_string(), spec)
        });
        self.presence.show(cx, self.slot, spec);
        show_slot(cx, self.slot, &self.presence);
    }
}

// ------------ The Column ------------
// Centred between the rail and the window controls, 12 px from the top; one slot per banner kind keeps their order.

pub struct Banners {
    pub node: NodeId,
    pub offline: OfflineBanner,
    pub update: UpdateBanner,
}

// Returns the store changes the banners redraw for.
pub fn reads() -> Changed {
    Changed::UI | Changed::LAUNCHER_UPDATE | Changed::SETTINGS | Changed::MODAL | Changed::LANGUAGE
}

impl Banners {
    // Builds the banner column between the rail and the window controls with the offline and update banners.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Banners {
        let node = cx.scene().map_or(parent, |scene| {
            let node = scene.add(parent, Content::Group);
            let inset = Edges { top: Dim::Px(12.0), right: Dim::Px(158.0), bottom: Dim::Auto, left: Dim::Px(60.0) };
            let column = Style {
                position: Position::Absolute,
                inset,
                direction: Direction::Column,
                align: Align::Center,
                gap: (0.0, 8.0),
                padding: Edges { top: 0.0, right: 16.0, bottom: 0.0, left: 16.0 },
                ..Style::default()
            };
            scene.set_style(node, column);
            scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
            node
        });
        let offline = OfflineBanner::plant(cx, node);
        let update = UpdateBanner::plant(cx, node);
        Banners { node, offline, update }
    }

    // Redraws the offline banner and the update banner.
    pub fn update(&mut self, cx: &mut Cx) {
        self.offline.update(cx);
        self.update.update(cx);
    }

    // Hands an event to the offline banner, then the update banner, and tells whether one took it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.offline.event(cx, event) || self.update.event(cx, event)
    }
}

// ------------ Tests ------------
// The tone colours of Banners.tsx, which changes plant a card's parts again, and the drip's start and end.

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(pills: usize) -> CardSpec {
        CardSpec {
            width: Width::Most(WIDE),
            tall: false,
            mark: Mark::App,
            words: Words::Status { title: "A".into(), detail: "B".into() },
            pills: vec![PillSpec::default(); pills],
            close: None,
            strip: None,
        }
    }

    #[test]
    fn the_tones_are_the_banner_colours() {
        assert_eq!(tone_colors(Tone::Amber).1, theme::WARNING);
        assert_eq!(tone_colors(Tone::Red), (Color { r: 248, g: 113, b: 113, a: 0.14 }, theme::DANGER_SOFT));
        assert_eq!(tone_colors(Tone::Neutral), (white(0.08), white(0.8)));
        assert_eq!(tone_colors(Tone::Green).0.a, 0.14);
    }

    #[test]
    fn only_a_change_of_kinds_plants_the_parts_again() {
        let a = spec(2);
        let texts = CardSpec { words: Words::Status { title: "C".into(), detail: "D".into() }, ..a.clone() };
        assert_eq!(a.shape(), texts.shape());
        assert_ne!(a.shape(), spec(1).shape());
        let message = CardSpec { words: Words::Message("M".into()), ..a.clone() };
        assert_ne!(a.shape(), message.shape());
        assert_ne!(a.shape(), CardSpec { strip: Some(Strip { left: 1.0, paused: false }), ..a.clone() }.shape());
    }

    #[test]
    fn a_card_drips_from_its_top_and_rises_away() {
        assert_eq!(DROP.map(|(_, value)| value), [0.0, -44.0, 0.55, 0.7]);
        assert_eq!(RAISE.map(|(_, value)| value), [0.0, -44.0, 0.7, 0.8]);
        assert_eq!((SHOW_FADE.ms, HIDE.ms, HIDE.curve), (160, 240, EASE_IN));
        let fixed = card_style(&CardSpec { width: Width::Fixed(UPDATE_WIDTH), tall: true, ..spec(0) });
        assert_eq!((fixed.size.0, fixed.padding.bottom), (Dim::Px(520.0), 14.0));
    }
}
