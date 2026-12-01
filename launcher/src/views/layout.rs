// ------------ Layout ------------
// The window's frame: sidebar, wallpaper, banners, toasts, notifications, first-run setup and window controls.

use std::time::{Duration, Instant};

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, LayerId, Live, Phase, Role};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{
    Align, Border, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow,
    Sides, Style,
};
use peebify_ui::motion::Timed;
use peebify_ui::path::PathLook;
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{self, Axis, Bar, ScrollLook};
use peebify_ui::spring::Motion;
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::thread::Ui;
use peebify_ui::{access, focus, frame, motion, video, window, Color, Rect};

use crate::views::actions::{is_active_job, media_look};
use crate::views::app::{self, Cx};
use crate::views::assets::{
    aim, crossed, css, css_curve, fade, icon_fallback, icon_src_for, key_target, preview_order, rest_offset, shift_for,
    step_of, wallpaper_for, DragPhase as Lift, Held, MediaSrc, Slot, X, BELL, CHECK, DOWNLOAD, EASE_BUD, EASE_IN,
    EASE_OUT, EASE_OUT_SOFT, HOME, HOVER_MS, IMAGES, KEY_HINT, LAYOUT_TWEEN, LIFT_SCALE, LINEAR, LINE_CHART, LOADER_2,
    MINUS, PANEL_SLIDE, PUZZLE, RAIL_STRETCH_DOWN, RAIL_STRETCH_SCALE, RAIL_STRETCH_UP, SETTINGS, SETTLE_MS, SHIFT_MS,
    SPRING_BADGE, SPRING_DRIP, SPRING_THUMB, SQUARE, SWAP_MS, TRASH_2, WIFI, WIFI_OFF,
};
use crate::views::data::{game, region, GameId};
use crate::views::ipc::{
    channel_label, close_window, minimize_window, network_recheck, open_logs_folder, toggle_maximize_window,
};
use crate::views::menus::{Hint, HintProps, IconButton, IconButtonProps, IconLook, Placement};
use crate::views::mods::tile_border;
use crate::views::store::{
    auto_install, dismiss_auto_restart, dismiss_ready_card, dismiss_rollback_card, maximized_changed, move_to,
    network_changed, notif_icon, notif_icon_colors, postpone_auto_restart, restart_for_update, seen, set_active_game,
    set_preview, set_view, Changed, NotifAction, NotifType, Notification, SettingsStore, View,
};
use crate::views::text::{self, fmt_rel_time, t, tv, unwatch_now, watch_now, Arg};
use crate::views::widgets::{
    activated, flow, glyph, label, lit, name_of, pad, plain_box, plain_text, plant_icon, plate, pressable, ActionButton,
    ButtonProps, CrossfadeMedia, CrossfadeProps, Icon, Ink, MediaOut, Wave,
};
use crate::views::{
    accent_grad, assets, black, pill, progress_fill, store, white, Recipe, ACCENT_A, ACCENT_B, CLEAR, LEADING_SNUG,
    LEADING_TIGHT, LG, ON_ACCENT, RADIUS_KEY, RADIUS_SMALL, RADIUS_UI, SHADOW_2XL, XL, Z_PANEL,
};

// ------------ Window Chrome ------------
// What frames every page: the window controls, the status banners with the launcher's update cards, the
// wallpaper layer and the page drawn when one fails.

// ------------ Window Controls ------------
// The bell and the minimise, maximise and close buttons in the top right corner, in one glass pill that never changes
// size, and the transparent strips around them that drag the window. First run draws its own copy without the bell.

const STRIP_HEIGHT: f32 = 32.0;
const BADGE_FROM: f32 = 0.4;
const RESTORE: &[&str] = &[
    "M4 8H14a2 2 0 0 1 2 2V20a2 2 0 0 1 -2 2H4a2 2 0 0 1 -2 -2V10a2 2 0 0 1 2 -2Z",
    "M20 16c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2H10c-1.1 0-2 .9-2 2",
];

// Returns the store changes that make the window controls redraw.
pub fn chrome_reads() -> Changed {
    Changed::NOTIFICATIONS | Changed::UI | Changed::LANGUAGE
}

// ------------ Drag Strips ------------
// The 32 px strip along the top between the rail and the controls (first run: from the left edge to its controls).

// Returns the drag strip along the top between the rail and the controls, or the setup's controls.
pub fn strips(width: f32, setup_open: bool) -> Rect {
    let (left, right) = if setup_open { (0.0, 124.0) } else { (60.0, 158.0) };
    Rect { x: left, y: 0.0, w: (width - left - right).max(0.0), h: STRIP_HEIGHT }
}

// Sets the window's draggable caption to the drag strip for the current width.
pub fn set_caption(cx: &mut Cx, setup_open: bool) {
    let client = window::client(cx.ui, cx.window);
    frame::set_caption(cx.ui, cx.window, &[strips(client.w, setup_open)]);
}

// Returns a window control button with its label, icon and the pill's button look.
fn button(label: String, aria: Option<String>, shape: &'static [&'static str], size: f32) -> IconButtonProps {
    let look = IconLook {
        side: 30.0,
        radius: RADIUS_KEY,
        fill: white(0.0),
        hover_fill: white(0.1),
        ink: Ink::fixed(white(1.0)),
        press_scale: None,
    };
    let icon = Some(Icon { shape, size, spin: false });
    IconButtonProps { label, aria, placement: Placement::Bottom, look, icon, ..IconButtonProps::default() }
}

// Returns the bell button, naming the unread count when there is one.
fn bell_props(unread: usize) -> IconButtonProps {
    let aria = (unread > 0).then(|| tv("layout.window.notificationsUnread", &[("count", Arg::Number(unread as f64))]));
    button(t("common.notifications"), aria, BELL, 15.0)
}

// Returns the maximise button, or the restore button while the window is maximised.
fn maximize_props(maximized: bool) -> IconButtonProps {
    if maximized {
        button(t("layout.window.restore"), None, RESTORE, 14.0)
    } else {
        button(t("common.maximize"), None, SQUARE, 14.0)
    }
}

// ------------ The Pill ------------

pub struct WindowControls {
    pub node: NodeId,
    pub bell: Option<IconButton>,
    badge: Option<(NodeId, NodeId)>,
    minimize: IconButton,
    maximize: IconButton,
    close: IconButton,
    unread: usize,
    maximized: bool,
}

impl WindowControls {
    // Builds the controls pill, with or without the bell.
    pub fn plant(cx: &mut Cx, parent: NodeId, with_bell: bool) -> WindowControls {
        let node = cx.scene().map_or(parent, |scene| {
            let node = scene.add(parent, pill_look());
            let inset = Edges { top: Dim::Px(12.0), right: Dim::Px(14.0), bottom: Dim::Auto, left: Dim::Auto };
            let pill = Style {
                position: Position::Absolute,
                inset,
                direction: Direction::Row,
                align: Align::Center,
                padding: Edges { top: 3.0, right: 7.0, bottom: 3.0, left: 7.0 },
                ..Style::default()
            };
            scene.set_style(node, pill);
            node
        });
        let unread = cx.stores.notifications.items.iter().filter(|item| !item.read).count();
        let maximized = cx.stores.ui.maximized;
        let bell = with_bell.then(|| IconButton::plant(cx, node, bell_props(unread)));
        let minimize = IconButton::plant(cx, node, button(t("common.minimize"), None, MINUS, 15.0));
        let maximize = IconButton::plant(cx, node, maximize_props(maximized));
        let close = IconButton::plant(cx, node, button(t("common.close"), None, X, 15.0));
        let mut controls = WindowControls { node, bell, badge: None, minimize, maximize, close, unread: 0, maximized };
        controls.expand_bell(cx, unread);
        controls.show_unread(cx, unread);
        controls
    }

    // Tells screen readers whether the bell's panel is open.
    fn expand_bell(&self, cx: &mut Cx, unread: usize) {
        let open = cx.stores.notifications.open;
        let (Some(bell), Some(scene)) = (self.bell.as_ref().map(|bell| bell.node), cx.scene()) else {
            return;
        };
        let props = bell_props(unread);
        let name = name_of(&props.aria, &props.label);
        scene.set_access(bell, Access { expanded: Some(open), ..Access::new(Role::Button, &name) });
    }

    // Refreshes the buttons' words, the maximise state and the unread badge.
    pub fn update(&mut self, cx: &mut Cx) {
        let unread = cx.stores.notifications.items.iter().filter(|item| !item.read).count();
        let maximized = cx.stores.ui.maximized;
        if let Some(bell) = self.bell.as_mut() {
            bell.set(cx, bell_props(unread));
        }
        self.expand_bell(cx, unread);
        self.minimize.set(cx, button(t("common.minimize"), None, MINUS, 15.0));
        self.maximize.set(cx, maximize_props(maximized));
        self.close.set(cx, button(t("common.close"), None, X, 15.0));
        self.maximized = maximized;
        if unread != self.unread {
            self.show_unread(cx, unread);
        }
    }

    // Handles the bell, minimise, maximise and close buttons.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.bell.as_mut().and_then(|bell| bell.event(cx, event)).is_some() {
            cx.stores.notifications.toggle_panel();
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
            return true;
        }
        if self.minimize.event(cx, event).is_some() {
            minimize_window(cx);
            return true;
        }
        if self.maximize.event(cx, event).is_some() {
            toggle_maximize_window(cx, |cx, _, maximized| maximized_changed(cx.stores, maximized));
            return true;
        }
        if self.close.event(cx, event).is_some() {
            close_window(cx);
            return true;
        }
        false
    }

    // Takes the controls and their buttons out of the scene.
    pub fn remove(self, cx: &mut Cx) {
        for button in [self.bell, Some(self.minimize), Some(self.maximize), Some(self.close)].into_iter().flatten() {
            button.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Shows the unread count badge on the bell with a pop, or removes it at zero.
    fn show_unread(&mut self, cx: &mut Cx, unread: usize) {
        self.unread = unread;
        let Some(bell) = self.bell.as_ref().map(|bell| bell.node) else {
            return;
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        if unread == 0 {
            if let Some((badge, _)) = self.badge.take() {
                scene.remove(badge);
            }
            return;
        }
        let (badge, text) = match self.badge {
            Some(badge) => badge,
            None => {
                let rim = Border {
                    width: 1.5,
                    color: Color { r: 18, g: 18, b: 22, a: 0.8 },
                    sides: Sides::all(),
                    dashed: false,
                };
                let look =
                    BoxLook { fill: accent_grad(), border: Some(rim), radius: Corners::all(7.5), shadows: Vec::new() };
                let badge = scene.add(bell, Content::Box(look));
                let inset = Edges { top: Dim::Px(1.0), right: Dim::Px(1.0), bottom: Dim::Auto, left: Dim::Auto };
                let style = Style {
                    position: Position::Absolute,
                    inset,
                    size: (Dim::Auto, Dim::Px(15.0)),
                    min: (Dim::Px(15.0), Dim::Auto),
                    padding: Edges { top: 0.0, right: 4.5, bottom: 0.0, left: 4.5 },
                    align: Align::Center,
                    justify: Align::Center,
                    ..Style::default()
                };
                scene.set_style(badge, style);
                let text = scene.add(badge, Content::Text(label("", super::sans(9.0, 500), ON_ACCENT)));
                self.badge = Some((badge, text));
                (badge, text)
            }
        };
        let mut look = label(&unread.to_string(), super::sans(9.0, 500), ON_ACCENT);
        look.line_height = peebify_ui::text::LineHeight::Times(1.0);
        scene.set_content(text, Content::Text(look));
        scene.set(badge, Property::Scale, BADGE_FROM);
        scene.animate(badge, &[(Property::Scale, 1.0)], SPRING_BADGE);
    }
}

// ------------ Banners ------------
// The status cards that drop in at the top of the window and their parts, the column they hang in between the rail and
// the window controls, the offline banner and the launcher update card.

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
            (plate(white(1.0), None, 13.0), plate(super::ACCENT_B, None, 13.0), ink, 12.0)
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
        scene.set_content(self.text, Content::Text(label(&spec.label, super::sans(12.0, 600), color)));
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
    Content::Glass(GlassLook { radius: Corners::all(RADIUS_UI), ..super::glass(Recipe::Status) })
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
                let mut head_look = label(title, super::sans(13.0, 600), white(1.0));
                head_look.line_height = peebify_ui::text::LineHeight::Times(1.3);
                scene.set_content(head, Content::Text(head_look));
                let mut line_look = label(detail, super::sans(12.0, 400), white(0.6));
                line_look.tabular = true;
                scene.set_content(line, Content::Text(line_look));
            }
            (Words::Message(message), Some(head), _) => {
                let mut look = label(message, super::sans(13.0, 500), white(0.85));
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
pub fn banners_reads() -> Changed {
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

// ------------ Update Banner ------------
// The cards for the launcher's own update: the countdown to an automatic restart (paused while hovered or while a
// dialog is open), a ready update that needs a restart, and a rollback offered while rollbacks are allowed.

const COUNTDOWN: u32 = 10;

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

// ------------ Wallpaper Layer ------------
// The active game's background (own, server or built-in, over its gradient, under a scrim), playing only on Home while
// seen, its still after a minute not playing (at once when a game runs), failed ones retried; the boot reveal.

pub const PARK_AFTER: Duration = Duration::from_secs(60);
const WAVE_WINDOW: Duration = Duration::from_millis(1500);
const FIRST_PAINT_CAP: Duration = Duration::from_millis(1500);
const BACKSTOP: Duration = Duration::from_secs(8);
const RETRY_AFTER: Duration = Duration::from_secs(5);
const RECENT: Duration = Duration::from_secs(600);
const TRIES: usize = 3;

// Returns the store changes that make the wallpaper update.
pub fn wallpaper_reads() -> Changed {
    Changed::UI | Changed::SETTINGS | Changed::CUSTOMIZATION | Changed::REMOTE | Changed::GAMES
}

// Returns a style that fills its parent from edge to edge.
fn filled() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

// Returns the scrim gradient, darkening the top a little and the bottom more.
fn scrim() -> Fill {
    let ink = |a| Color { r: 8, g: 8, b: 12, a };
    Fill::Linear { angle: 180.0, stops: vec![(0.0, ink(0.28)), (0.3, ink(0.0)), (1.0, ink(0.45))] }
}

// ------------ Game Switch Wave ------------
// For 1.5 s after a game switch, the wallpaper (on Home only), news banner and Games banner read the clicked icon.
// Each measures from its own corner and reaches the window's farthest corner, or its own if scrolled out further.

#[derive(Default)]
struct SwitchWave {
    point: Option<(f32, f32, Instant)>,
    stamp: u64,
}

// Notes where the clicked game icon is so the wallpaper and banners can wave from it.
pub fn start_game_switch_wave(ui: &mut Ui, x: f32, y: f32, now: Instant) {
    let wave = ui.slot::<SwitchWave>();
    wave.stamp += 1;
    wave.point = Some((x, y, now));
}

// Returns the current game switch wave seen from the given box, or nothing once it has passed.
pub fn game_switch_wave(ui: &mut Ui, now: Instant, own: Rect, window: (f32, f32)) -> Option<Wave> {
    let wave = ui.slot::<SwitchWave>();
    let (x, y, at) = wave.point?;
    wave_at((x, y), now.saturating_duration_since(at), own, window, wave.stamp)
}

// Returns the wave from a point reaching the farthest corner of the window and of the box, or nothing after 1.5 s.
fn wave_at(point: (f32, f32), age: Duration, own: Rect, window: (f32, f32), stamp: u64) -> Option<Wave> {
    if age > WAVE_WINDOW {
        return None;
    }
    let whole = Rect { x: 0.0, y: 0.0, w: window.0, h: window.1 };
    let r = reach(point, whole).max(reach(point, own));
    Some(Wave { x: point.0 - own.x, y: point.1 - own.y, r, at: stamp })
}

// Returns how far a point is from a box's farthest corner.
fn reach((x, y): (f32, f32), area: Rect) -> f32 {
    let wide = (x - area.x).abs().max((area.x + area.w - x).abs());
    let tall = (y - area.y).abs().max((area.y + area.h - y).abs());
    wide.hypot(tall)
}

// ------------ Boot Reveal ------------
// The window stays hidden until the first wallpaper paints and first-run setup is decided, at most 1.5 s.
// The backend then shows it as the start asks, and its failsafe shows a still hidden window after 8 s.

pub struct Reveal {
    done: bool,
    painted: bool,
    settled: bool,
    cap: Option<u32>,
    backstop: Option<u32>,
}

impl Reveal {
    // Starts waiting for the first paint, with the 1.5 s cap and the 8 s failsafe timers.
    pub fn start(cx: &mut Cx) -> Reveal {
        Reveal {
            done: false,
            painted: false,
            settled: false,
            cap: Some(cx.timer(FIRST_PAINT_CAP)),
            backstop: Some(cx.timer(BACKSTOP)),
        }
    }

    // Tells whether the window has been shown.
    pub fn revealed(&self) -> bool {
        self.done
    }

    // Notes that the first wallpaper has painted and shows the window if setup is decided too.
    pub fn painted(&mut self) {
        self.painted = true;
        self.ready();
    }

    // Notes that first-run setup is decided and shows the window if the wallpaper has painted too.
    pub fn settled(&mut self) {
        self.settled = true;
        self.ready();
    }

    // Tells whether the window is still hidden with both the paint and setup ready.
    fn due(&self) -> bool {
        !self.done && self.painted && self.settled
    }

    // Tells the backend the views are ready to show, once both conditions are met.
    fn ready(&mut self) {
        if !self.due() {
            return;
        }
        self.done = true;
        self.cap = None;
        if let Some(app) = crate::views::host() {
            crate::backend::system::window::views_ready(app);
        }
    }

    // Handles the cap timer, which shows the window anyway, and the failsafe timer.
    pub fn event(&mut self, event: &Event) -> bool {
        let Event::Timer(id) = event else {
            return false;
        };
        if self.cap == Some(*id) {
            (self.painted, self.settled) = (true, true);
            self.ready();
            return true;
        }
        if self.backstop == Some(*id) {
            self.backstop = None;
            if let Some(app) = crate::views::host() {
                crate::backend::system::window::failsafe(app);
            }
            return true;
        }
        false
    }
}

// ------------ Failed Sources ------------
// A source that failed gives way to the next one down until it is tried again: 5 s after it failed and whenever the
// window comes back, unless it failed three times in the last ten minutes.

#[derive(Debug, Default)]
struct Failures {
    kept: Vec<(MediaSrc, Vec<Instant>, bool)>,
}

impl Failures {
    // Records a source's failure and tells whether it may be retried, false after three in ten minutes.
    fn failed(&mut self, src: MediaSrc, now: Instant) -> bool {
        let at = match self.kept.iter().position(|(kept, _, _)| *kept == src) {
            Some(at) => at,
            None => {
                self.kept.push((src, Vec::new(), true));
                self.kept.len() - 1
            }
        };
        let (_, times, skipped) = &mut self.kept[at];
        times.retain(|when| now.saturating_duration_since(*when) < RECENT);
        times.push(now);
        *skipped = true;
        times.len() < TRIES
    }

    // Tells whether a failed source is being skipped for now.
    fn skips(&self, src: &MediaSrc) -> bool {
        self.kept.iter().any(|(kept, _, skipped)| kept == src && *skipped)
    }

    // Lets failed sources be tried again unless they failed three times recently, forgetting old failures.
    fn retry(&mut self, now: Instant) {
        for (_, times, skipped) in &mut self.kept {
            times.retain(|when| now.saturating_duration_since(*when) < RECENT);
            *skipped = times.len() >= TRIES;
        }
        self.kept.retain(|(_, times, _)| !times.is_empty());
    }
}

// ------------ The Layer ------------

pub struct WallpaperLayer {
    pub node: NodeId,
    wash: NodeId,
    glow: NodeId,
    media: Option<CrossfadeMedia>,
    game: Option<GameId>,
    failures: Failures,
    retry: Option<u32>,
    suspended: bool,
    idle: bool,
    parked: bool,
    park: Option<u32>,
}

// Tells whether the wallpaper is not playing, because of power save or not being on a seen Home.
fn unplayed(suspended: bool, on_home: bool, seen: bool) -> bool {
    suspended || !(on_home && seen)
}

// Adds a full-size box with the given fill.
fn plant_fill(scene: &mut Scene, parent: NodeId, fill: Fill) -> NodeId {
    let node = scene.add(parent, Content::Box(BoxLook { fill, ..BoxLook::default() }));
    scene.set_style(node, filled());
    node
}

impl WallpaperLayer {
    // Builds the wallpaper layer with the game's gradient wash and glow under the media.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> WallpaperLayer {
        let (node, wash, glow) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, filled());
                scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
                let wash = plant_fill(scene, node, Fill::None);
                let glow = plant_fill(scene, node, Fill::None);
                (node, wash, glow)
            }
            None => (parent, parent, parent),
        };
        WallpaperLayer {
            node,
            wash,
            glow,
            media: None,
            game: None,
            failures: Failures::default(),
            retry: None,
            suspended: false,
            idle: false,
            parked: false,
            park: None,
        }
    }

    // Follows power save, idling and the active game, showing the right wallpaper once the stores load.
    pub fn update(&mut self, cx: &mut Cx, focused: bool) {
        let (id, suspended) = (cx.stores.ui.active_game, cx.stores.ui.power_save);
        if suspended != self.suspended {
            self.suspended = suspended;
            video::hidden(cx.ui, suspended);
            if !suspended {
                self.failures.retry(cx.now);
            }
        }
        let idle = unplayed(suspended, cx.stores.ui.active_view == View::Home, seen(&cx.stores.ui, focused));
        if idle != self.idle {
            self.idle = idle;
            match idle {
                true => self.park = Some(cx.timer(PARK_AFTER)),
                false => (self.park, self.parked) = (None, false),
            }
        }
        if self.game != Some(id) {
            self.game = Some(id);
            let fallback = &game(id).wallpaper_fallback;
            let (wash, glow) = (fallback.wash(), fallback.glow());
            if let Some(scene) = cx.scene() {
                scene.set_content(self.wash, Content::Box(BoxLook { fill: wash, ..BoxLook::default() }));
                scene.set_content(self.glow, Content::Box(BoxLook { fill: glow, ..BoxLook::default() }));
            }
        }
        let stores = &cx.stores;
        let ready = stores.settings.hydrated && stores.customization.hydrated && stores.remote.media_hydrated;
        if !ready {
            return;
        }
        let props = self.props(cx, focused);
        match self.media.as_mut() {
            Some(media) => media.set(cx, props),
            None => {
                let media = CrossfadeMedia::plant(cx, self.node, props);
                if let Some(scene) = cx.scene() {
                    scene.reorder(media.node, 2);
                    let shade = plant_fill(scene, self.node, scrim());
                    scene.reorder(shade, 3);
                }
                self.media = Some(media);
            }
        }
    }

    // Swaps to the still at once while power save is on, doing nothing if already parked.
    pub fn park_now(&mut self, cx: &mut Cx, focused: bool) {
        if !self.suspended || self.parked {
            return;
        }
        (self.park, self.parked) = (None, true);
        self.update(cx, focused);
    }

    // Returns the still image of the newest wallpaper, or nothing while a video plays.
    pub fn still(&self) -> Option<ImageLook> {
        let media = self.media.as_ref()?;
        let newest = media.newest()?;
        let playing = matches!(newest, MediaSrc::Video(_)) && media.showing() == Some(newest);
        media_look(newest).filter(|_| !playing)
    }

    // Handles park and retry timers and media results, telling whether the wallpaper became ready.
    pub fn event(&mut self, cx: &mut Cx, event: &Event, focused: bool) -> Option<bool> {
        if let Event::Timer(id) = event {
            if self.park == Some(*id) {
                self.park = None;
                self.parked = self.idle;
                self.update(cx, focused);
                return Some(false);
            }
            if self.retry == Some(*id) {
                self.retry = None;
                self.failures.retry(cx.now);
                self.update(cx, focused);
                return Some(false);
            }
        }
        match self.media.as_mut()?.event(cx, event)? {
            MediaOut::Ready => Some(true),
            MediaOut::Failed(src) => {
                if self.failures.failed(src, cx.now) {
                    self.retry = Some(cx.timer(RETRY_AFTER));
                }
                self.update(cx, focused);
                Some(false)
            }
        }
    }

    // Returns the wallpaper to show, the first source not skipped, and whether it plays and waves.
    fn props(&self, cx: &mut Cx, focused: bool) -> CrossfadeProps {
        let stores = &cx.stores;
        let id = stores.ui.active_game;
        let animated = stores.settings.value("animatedWallpaper") != "false";
        let slice = stores.customization.wallpaper.get(&id);
        let remote = stores.remote.media.get(&id);
        let parked = self.parked;
        let shown = game(id);
        let built_in = assets::source(shown.wallpaper_static).map_or_else(
            || MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() },
            MediaSrc::Image,
        );
        let candidates =
            [wallpaper_for(id, slice, remote, animated && !parked), wallpaper_for(id, None, remote, false), built_in];
        let src = candidates.iter().find(|src| !self.failures.skips(src)).unwrap_or(&candidates[2]).clone();
        let on_home = stores.ui.active_view == View::Home;
        let playing = !self.suspended && on_home && seen(&stores.ui, focused);
        let client = window::client(cx.ui, cx.window);
        let waves = on_home && !motion::reduced();
        let wave = if waves { game_switch_wave(cx.ui, cx.now, client, (client.w, client.h)) } else { None };
        CrossfadeProps {
            src,
            playing,
            instant: self.suspended,
            wave,
            mask: None,
            takes_failures: true,
            at: None,
            quick: false,
        }
    }
}

// ------------ Error Boundary ------------
// The page drawn in place of one whose data could not be built: the failure is written to the log with where it
// happened, then Try again, Back home (off Home) and Open logs folder. A second try within 10 s rebuilds the window.

const RETRY_WINDOW: Duration = Duration::from_secs(10);

#[derive(Default)]
struct LastRetry(Option<Instant>);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageErrorOut {
    Retry,
    Reload,
    Home,
    Logs,
}

// Writes the page failure to the log with the page, active game and version, then flushes it.
pub fn report(cx: &mut Cx, view: View, error: &str) {
    let ui = &cx.stores.ui;
    let version = if ui.app_version.is_empty() { "unknown" } else { ui.app_version.as_str() };
    log::error!(
        "Page build failure (page {}): {error} (view {}, active game {}, version {version})",
        view.as_str(),
        view.as_str(),
        ui.active_game.as_str()
    );
    crate::backend::system::logger::flush();
}

// Tells whether the last try was less than ten seconds ago.
fn retried_lately(last: Option<Instant>, now: Instant) -> bool {
    last.is_some_and(|last| now.saturating_duration_since(last) < RETRY_WINDOW)
}

pub struct PageError {
    pub node: NodeId,
    retry: ActionButton,
    home: Option<ActionButton>,
    logs: ActionButton,
}

impl PageError {
    // Builds the error page with its message and Try again, Back home off Home, and Open logs folder.
    pub fn plant(cx: &mut Cx, parent: NodeId, view: View) -> PageError {
        let node = cx.scene().map_or(parent, |scene| {
            let node = scene.add(parent, Content::Group);
            let center = Style {
                position: Position::Absolute,
                inset: Edges::all(Dim::Px(0.0)),
                direction: Direction::Column,
                align: Align::Center,
                justify: Align::Center,
                gap: (0.0, 16.0),
                padding: Edges { top: 0.0, right: 24.0, bottom: 0.0, left: 24.0 },
                ..Style::default()
            };
            scene.set_style(node, center);
            let title = scene.add(node, plain_text());
            let mut heading = label(&t("crash.page.title"), super::sans(18.0, 600), white(1.0));
            heading.line_height = LineHeight::Times(28.0 / 18.0);
            scene.set_content(title, Content::Text(heading));
            scene.set_style(title, flow());
            scene.set_access(title, Access::new(Role::Heading(2), &t("crash.page.title")));
            let mut body = label(&t("crash.page.body"), super::sans(14.0, 400), white(0.6));
            (body.centered, body.wrap, body.line_height) = (true, Some(420.0), LineHeight::Times(20.0 / 14.0));
            let body = scene.add(node, Content::Text(body));
            scene.set_style(body, flow());
            node
        });
        let row = cx.scene().map_or(node, |scene| {
            let row = scene.add(node, Content::Group);
            scene.set_style(row, Style { direction: Direction::Row, align: Align::Center, gap: (8.0, 0.0), ..flow() });
            row
        });
        let button = |key: &str| ButtonProps { label: t(key), ..ButtonProps::default() };
        let retry = ActionButton::plant(cx, row, button("common.tryAgain"));
        let home = (view != View::Home).then(|| ActionButton::plant(cx, row, button("crash.page.backHome")));
        let logs = ActionButton::plant(cx, row, button("common.openLogsFolder"));
        PageError { node, retry, home, logs }
    }

    // Returns the button pressed, asking for a window rebuild when Try again comes twice within 10 s.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<PageErrorOut> {
        if self.retry.event(cx, event).is_some() {
            let last = cx.ui.slot::<LastRetry>();
            let reload = retried_lately(last.0, cx.now);
            last.0 = Some(cx.now);
            return Some(if reload { PageErrorOut::Reload } else { PageErrorOut::Retry });
        }
        if self.home.as_mut().and_then(|home| home.event(cx, event)).is_some() {
            return Some(PageErrorOut::Home);
        }
        if self.logs.event(cx, event).is_some() {
            open_logs_folder(cx);
            return Some(PageErrorOut::Logs);
        }
        None
    }
}

// ------------ Notifications ------------
// The toasts under the window controls and the panel of recent notifications that slides in under the bell.

// ------------ Toast Layer ------------
// Short messages under the window controls, errors first: each buds from the bell and slides off when its time is up.
// The drawer's toasts sit over the game, where nothing can be blurred, so they take the opaque panel fill.

const TOAST_MS: u64 = 5000;
const ERROR_TOAST_MS: u64 = 8000;
const MIN_RESUME: Duration = Duration::from_millis(700);
const COLUMN_RIGHT: f32 = 14.0;
const COLUMN_TOP: f32 = 56.0;
const WIDTH: f32 = 330.0;
const BUD_SCALE: f32 = 0.12;
const BUD_FADE: u32 = 140;
const SLIDE_IN: f32 = 24.0;
const SLIDE_OUT: f32 = 48.0;
const SLIDE: Timed = Timed { curve: EASE_OUT, ms: 200 };
const LEAVE: Timed = Timed { curve: EASE_IN, ms: 200 };
const WRAPS: f32 = 100_000.0;

// ------------ Shared Pieces ------------
// The type tile, the small action button and the dismiss cross, the same in a toast and in a panel row.

// Adds the coloured tile with the notification type's icon.
pub fn plant_tile(scene: &mut Scene, parent: NodeId, kind: NotifType) -> NodeId {
    let colors = notif_icon_colors(kind);
    let tile = scene.add(parent, Content::Box(plate(colors.bg, None, RADIUS_SMALL)));
    let margin = Edges { top: Dim::Px(1.0), ..Edges::all(Dim::Px(0.0)) };
    let style = Style {
        size: (Dim::Px(26.0), Dim::Px(26.0)),
        align: Align::Center,
        justify: Align::Center,
        margin,
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(tile, style);
    plant_icon(scene, tile, Icon { shape: notif_icon(kind), size: 14.0, spin: false }, colors.fg);
    tile
}

// Adds a notification's small action button.
pub fn plant_action(scene: &mut Scene, parent: NodeId, action: &NotifAction, top: f32) -> NodeId {
    let rest = plate(white(0.1), None, RADIUS_SMALL);
    let button = scene.add(parent, Content::Box(rest.clone()));
    let margin = Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) };
    let style = Style {
        padding: Edges { top: 4.0, right: 10.0, bottom: 4.0, left: 10.0 },
        margin,
        align_self: Some(Align::Start),
        ..flow()
    };
    scene.set_style(button, style);
    scene.set_input(button, pressable(Focus::Stop, false));
    scene.set_states(button, lit(&rest, plate(white(0.16), None, RADIUS_SMALL), None));
    scene.set_access(button, Access::new(Role::Button, &action.label));
    scene.add(button, Content::Text(label(&action.label, super::sans(12.0, 500), white(1.0))));
    button
}

// Returns the small dismiss cross used on toasts and panel rows.
pub fn dismiss_props() -> IconButtonProps {
    let look = IconLook {
        side: 22.0,
        radius: RADIUS_SMALL,
        fill: white(0.0),
        hover_fill: white(0.1),
        ink: Ink { rest: white(0.45), hover: white(1.0) },
        press_scale: None,
    };
    IconButtonProps {
        label: t("common.dismiss"),
        tip: Some(String::new()),
        placement: Placement::Bottom,
        icon: Some(Icon { shape: X, size: 12.0, spin: false }),
        look,
        ..IconButtonProps::default()
    }
}

// Adds a notification's wrapped title and text.
pub fn words(scene: &mut Scene, parent: NodeId, item: &Notification) {
    let mut title = label(&item.title, super::sans(13.0, 500), white(1.0));
    (title.line_height, title.wrap) = (LEADING_TIGHT, Some(WRAPS));
    scene.add(parent, Content::Text(title));
    let mut text = label(&item.text, super::sans(12.0, 400), white(0.65));
    (text.line_height, text.wrap) = (LEADING_SNUG, Some(WRAPS));
    let line = scene.add(parent, Content::Text(text));
    scene.set_style(line, Style { margin: Edges { top: Dim::Px(2.0), ..Edges::all(Dim::Px(0.0)) }, ..flow() });
}

// Returns the panel glass with its large shadow.
pub fn glass_look() -> Content {
    panel_look(Recipe::Panel, vec![SHADOW_2XL])
}

// Returns the panel glass without a shadow.
pub fn pill_look() -> Content {
    panel_look(Recipe::Panel, Vec::new())
}

// Returns a rounded glass of the given recipe with the given shadows.
fn panel_look(recipe: Recipe, shadows: Vec<Shadow>) -> Content {
    Content::Glass(GlassLook { radius: Corners::all(RADIUS_UI), shadows, ..super::glass(recipe) })
}

// Returns a toast's fill, the opaque panel for the drawer and the glass otherwise.
fn toast_look(lite: bool) -> Content {
    if lite {
        panel_look(Recipe::Opaque, vec![SHADOW_2XL])
    } else {
        glass_look()
    }
}

// ------------ One Toast ------------
// A toast keeps its own clock: hovering or focusing it pauses the time left, and leaving it gives at least 0.7 s more.

struct Toast {
    id: u64,
    error: bool,
    node: NodeId,
    body: NodeId,
    action: Option<(NodeId, NotifAction)>,
    dismiss: IconButton,
    timer: Option<u32>,
    left: Duration,
    armed: Instant,
    hovered: bool,
    focused: bool,
}

impl Toast {
    // Tells whether the toast is hovered or focused, which pauses its clock.
    fn held(&self) -> bool {
        self.hovered || self.focused
    }

    // Starts the toast's clock with the given time left.
    fn arm(&mut self, cx: &mut Cx, left: Duration) {
        self.armed = cx.now;
        self.timer = Some(cx.timer(left));
    }

    // Applies a hover or focus change, pausing the clock or resuming it with at least 0.7 s left.
    fn hold(&mut self, cx: &mut Cx, change: impl FnOnce(&mut Toast)) {
        let was = self.held();
        change(self);
        match (was, self.held()) {
            (false, true) => {
                self.timer = None;
                self.left = self.left.saturating_sub(cx.now.saturating_duration_since(self.armed));
            }
            (true, false) => {
                let left = self.left.max(MIN_RESUME);
                self.arm(cx, left);
            }
            _ => {}
        }
    }

    // Tells whether a node is one of the toast's pressable parts.
    fn owns(&self, node: NodeId) -> bool {
        node == self.body
            || node == self.dismiss.node
            || self.action.as_ref().is_some_and(|(action, _)| *action == node)
    }
}

// ------------ The Layer ------------

pub struct ToastLayer {
    pub node: NodeId,
    errors: NodeId,
    others: NodeId,
    toasts: Vec<Toast>,
    leaving: Vec<(u32, NodeId, bool)>,
    synced: bool,
    lite: bool,
}

// Returns the store changes that make the toasts redraw.
pub fn notifications_reads() -> Changed {
    Changed::NOTIFICATIONS | Changed::LANGUAGE
}

// Returns a toast group's column style, with a gap below when asked.
fn group_style(gap_below: bool) -> Style {
    let margin = Edges { bottom: Dim::Px(if gap_below { 8.0 } else { 0.0 }), ..Edges::all(Dim::Px(0.0)) };
    Style { direction: Direction::Column, align: Align::End, gap: (0.0, 8.0), margin, ..flow() }
}

impl ToastLayer {
    // Builds the toast column with its error and other groups.
    pub fn plant(cx: &mut Cx, parent: NodeId, lite: bool) -> ToastLayer {
        let Some(scene) = cx.scene() else {
            return ToastLayer {
                node: parent,
                errors: parent,
                others: parent,
                toasts: Vec::new(),
                leaving: Vec::new(),
                synced: false,
                lite,
            };
        };
        let node = scene.add(parent, Content::Group);
        let inset =
            Edges { top: Dim::Px(COLUMN_TOP), right: Dim::Px(COLUMN_RIGHT), bottom: Dim::Auto, left: Dim::Auto };
        scene.set_style(
            node,
            Style {
                position: Position::Absolute,
                inset,
                direction: Direction::Column,
                align: Align::End,
                ..Style::default()
            },
        );
        scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
        let errors = scene.add(node, Content::Group);
        scene.set_style(errors, group_style(false));
        let alert = Access { live: Live::Assertive, ..Access::new(Role::Alert, "") };
        scene.set_access(errors, alert);
        let others = scene.add(node, Content::Group);
        scene.set_style(others, group_style(false));
        scene.set_access(others, Access { live: Live::Polite, ..Access::new(Role::Group, "") });
        ToastLayer { node, errors, others, toasts: Vec::new(), leaving: Vec::new(), synced: false, lite }
    }

    // Sends off toasts no longer wanted and adds new ones, budding from the bell after the first sync.
    pub fn update(&mut self, cx: &mut Cx, bell: Option<Rect>) {
        let wanted: Vec<Notification> = cx.stores.notifications.toasts.clone();
        let gone: Vec<usize> = (0..self.toasts.len())
            .rev()
            .filter(|at| !wanted.iter().any(|item| item.id == self.toasts[*at].id))
            .collect();
        for at in gone {
            let toast = self.toasts.remove(at);
            self.leave(cx, toast);
        }
        let from = (self.synced && !motion::reduced()).then_some(bell).flatten();
        let animate = self.synced;
        let fresh: Vec<&Notification> =
            wanted.iter().filter(|item| !self.toasts.iter().any(|toast| toast.id == item.id)).collect();
        for item in fresh {
            if let Some(toast) = self.plant_toast(cx, item, animate.then_some(from)) {
                self.toasts.push(toast);
            }
        }
        self.synced = true;
        self.regroup(cx);
    }

    // Leaves a gap under the error group only while it holds a toast.
    fn regroup(&mut self, cx: &mut Cx) {
        let has_errors = self.toasts.iter().any(|toast| toast.error) || self.leaving.iter().any(|(_, _, error)| *error);
        if let Some(scene) = cx.scene() {
            scene.set_style(self.errors, group_style(has_errors));
        }
    }

    // Handles toast clocks, hover, focus, dismiss, opening the panel and running a toast's action.
    pub fn event(&mut self, cx: &mut Cx, event: &Event, setup_open: bool) -> bool {
        if let Event::Timer(id) = event {
            if let Some(at) = self.leaving.iter().position(|(timer, ..)| timer == id) {
                let (_, node, error) = self.leaving.remove(at);
                if let Some(scene) = cx.scene() {
                    scene.remove(node);
                }
                if error {
                    self.regroup(cx);
                }
                return true;
            }
            if let Some(toast) = self.toasts.iter().find(|toast| toast.timer == Some(*id)) {
                let id = toast.id;
                cx.stores.notifications.dismiss_toast(id);
                cx.stores.changed.insert(Changed::NOTIFICATIONS);
                return true;
            }
        }
        if let Event::Focus { node, .. } = event {
            for toast in &mut self.toasts {
                let inside = node.is_some_and(|node| toast.owns(node));
                if inside != toast.focused {
                    toast.hold(cx, |toast| toast.focused = inside);
                }
            }
        }
        if let Event::Hover { node, on } = event {
            if let Some(toast) = self.toasts.iter_mut().find(|toast| toast.node == *node) {
                let on = *on;
                toast.hold(cx, |toast| toast.hovered = on);
                return true;
            }
        }
        let mut picked = None;
        for (at, toast) in self.toasts.iter_mut().enumerate() {
            if toast.dismiss.event(cx, event).is_some() {
                picked = Some((at, Pick::Dismiss));
                break;
            }
            if activated(cx, toast.body, event) {
                picked = Some((at, Pick::Open));
                break;
            }
            if toast.action.as_ref().is_some_and(|(node, _)| activated(cx, *node, event)) {
                picked = Some((at, Pick::Action));
                break;
            }
        }
        let Some((at, pick)) = picked else {
            return false;
        };
        let id = self.toasts[at].id;
        let notes = &mut cx.stores.notifications;
        match pick {
            Pick::Open if !setup_open => notes.set_open(true),
            Pick::Open | Pick::Dismiss => notes.dismiss_toast(id),
            Pick::Action => {
                notes.dismiss_toast(id);
                if let Some((_, action)) = self.toasts[at].action.clone() {
                    let run = action.run.clone();
                    cx.after(Duration::ZERO, move |cx, screens| run(cx, screens));
                }
            }
        }
        cx.stores.changed.insert(Changed::NOTIFICATIONS);
        true
    }

    // Builds a toast in its group with its tile, words, action and dismiss button and starts its clock.
    fn plant_toast(&mut self, cx: &mut Cx, item: &Notification, from: Option<Option<Rect>>) -> Option<Toast> {
        let client = window::client(cx.ui, cx.window);
        let look = toast_look(self.lite);
        let error = item.kind == NotifType::Error;
        let parent = if error { self.errors } else { self.others };
        let left = Duration::from_millis(if error { ERROR_TOAST_MS } else { TOAST_MS });
        let (node, body, action) = {
            let scene = cx.scene()?;
            let node = scene.add(parent, look);
            let style = Style {
                direction: Direction::Row,
                gap: (10.0, 0.0),
                size: (Dim::Px(WIDTH), Dim::Auto),
                padding: Edges { top: 12.0, right: 13.0, bottom: 12.0, left: 13.0 },
                glide: Some(Motion::Timed(LAYOUT_TWEEN)),
                ..flow()
            };
            scene.set_style(node, style);
            scene.set_origin(node, (1.0, 0.0));
            scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
            plant_tile(scene, node, item.kind);
            let middle = scene.add(node, Content::Group);
            let column = Style {
                direction: Direction::Column,
                grow: 1.0,
                shrink: 1.0,
                min: (Dim::Px(0.0), Dim::Auto),
                ..flow()
            };
            scene.set_style(middle, column);
            let body = scene.add(middle, plain_box());
            scene.set_style(body, Style { direction: Direction::Column, ..flow() });
            scene.set_input(body, pressable(Focus::Stop, false));
            scene.set_access(body, Access::new(Role::Button, &item.title));
            words(scene, body, item);
            let action = item.action.as_ref().map(|action| (plant_action(scene, middle, action, 8.0), action.clone()));
            enter(scene, node, from, client.w);
            (node, body, action)
        };
        let dismiss = IconButton::plant(cx, node, dismiss_props());
        if let Some(scene) = cx.scene() {
            let top = Style {
                align: Align::Center,
                justify: Align::Center,
                align_self: Some(Align::Start),
                shrink: 0.0,
                size: (Dim::Px(22.0), Dim::Px(22.0)),
                ..flow()
            };
            scene.set_style(dismiss.node, top);
        }
        let mut toast = Toast {
            id: item.id,
            error,
            node,
            body,
            action,
            dismiss,
            timer: None,
            left,
            armed: cx.now,
            hovered: false,
            focused: false,
        };
        toast.arm(cx, left);
        Some(toast)
    }

    // Slides a toast off to the right and removes it once the slide ends.
    fn leave(&mut self, cx: &mut Cx, mut toast: Toast) {
        toast.timer = None;
        let node = toast.node;
        toast.dismiss.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
            scene.animate(node, &[(Property::Opacity, 0.0), (Property::OffsetX, SLIDE_OUT)], LEAVE);
        }
        let timer = cx.timer(Duration::from_millis(u64::from(LEAVE.ms)));
        self.leaving.push((timer, node, toast.error));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pick {
    Open,
    Dismiss,
    Action,
}

// Animates a new toast in, budding from the bell, sliding in, or appearing at once.
fn enter(scene: &mut Scene, node: NodeId, from: Option<Option<Rect>>, width: f32) {
    match from {
        None => {}
        Some(Some(bell)) => {
            let (x, y) = bud_offset(bell, width);
            for (property, value) in
                [(Property::OffsetX, x), (Property::OffsetY, y), (Property::Scale, BUD_SCALE), (Property::Opacity, 0.0)]
            {
                scene.set(node, property, value);
            }
            scene.animate(
                node,
                &[(Property::OffsetX, 0.0), (Property::OffsetY, 0.0), (Property::Scale, 1.0)],
                SPRING_DRIP,
            );
            scene.animate(node, &[(Property::Opacity, 1.0)], fade(BUD_FADE));
        }
        Some(None) => {
            scene.set(node, Property::OffsetX, SLIDE_IN);
            scene.set(node, Property::Opacity, 0.0);
            scene.animate(node, &[(Property::OffsetX, 0.0), (Property::Opacity, 1.0)], SLIDE);
        }
    }
}

// Returns how far the bell's centre sits from the toast column's top right corner.
fn bud_offset(bell: Rect, width: f32) -> (f32, f32) {
    (bell.x + bell.w / 2.0 - (width - COLUMN_RIGHT), bell.y + bell.h / 2.0 - COLUMN_TOP)
}

// ------------ Notification Panel ------------
// The panel sliding in under the bell with recent notifications, closing on Escape or a press outside the controls.
// Once slid out it leaves the layout entirely, so nothing of it can show or take a press.

const CLOSED_X: f32 = 376.0;
const UNMOUNT_AFTER: Duration = Duration::from_millis(700);
const LIST: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

struct Row {
    id: u64,
    time: f64,
    stamp: NodeId,
    action: Option<(NodeId, NotifAction)>,
    dismiss: IconButton,
}

pub struct NotificationPanel {
    pub node: NodeId,
    title: Option<(NodeId, String)>,
    list: NodeId,
    clear: IconButton,
    close: IconButton,
    rows: Vec<Row>,
    list_children: Vec<NodeId>,
    empty: Option<NodeId>,
    open: bool,
    dismissal: Option<LayerId>,
    unmount: Option<u32>,
    watching: bool,
}

// Returns the store changes that make the panel redraw.
pub fn panel_reads() -> Changed {
    Changed::NOTIFICATIONS | Changed::NOW | Changed::LANGUAGE
}

// Returns the panel's place under the bell, out of the layout when not shown.
fn panel_style(shown: bool) -> Style {
    Style {
        display: if shown { Display::Flex } else { Display::None },
        position: Position::Absolute,
        inset: Edges { top: Dim::Px(52.0), right: Dim::Px(8.0), bottom: Dim::Px(8.0), left: Dim::Auto },
        size: (Dim::Px(360.0), Dim::Auto),
        direction: Direction::Column,
        padding: Edges::all(1.0),
        ..Style::default()
    }
}

// Returns a row's fill and edge colours, tinted by its type while unread.
fn row_look(item: &Notification) -> (peebify_ui::Color, peebify_ui::Color) {
    let colors = notif_icon_colors(item.kind);
    if item.read {
        (white(0.03), white(0.05))
    } else {
        (colors.tint, colors.edge)
    }
}

// Returns the clear-all button, disabled and without a tip when there is nothing to clear.
fn clear_props(empty: bool) -> IconButtonProps {
    let label = t("layout.notifications.clearAll");
    let tip = Some(if empty { String::new() } else { label.clone() });
    IconButtonProps {
        tip,
        icon: Some(Icon { shape: TRASH_2, size: 14.0, spin: false }),
        disabled: empty,
        label,
        ..IconButtonProps::default()
    }
}

// Returns the panel's close button.
fn panel_close_props() -> IconButtonProps {
    IconButtonProps {
        label: t("common.close"),
        icon: Some(Icon { shape: X, size: 15.0, spin: false }),
        ..IconButtonProps::default()
    }
}

impl NotificationPanel {
    // Builds the shut panel with its title, clear-all and close buttons and an empty list.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> NotificationPanel {
        let (node, header, list, title) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, glass_look());
                scene.set_style(node, panel_style(false));
                scene.set(node, Property::OffsetX, CLOSED_X);
                let inner = scene.add(node, Content::Group);
                let column =
                    Style { direction: Direction::Column, grow: 1.0, min: (Dim::Auto, Dim::Px(0.0)), ..flow() };
                scene.set_style(inner, column.clone());
                scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
                let header = scene.add(inner, Content::Group);
                let between = Style {
                    direction: Direction::Row,
                    align: Align::Center,
                    justify: Align::Between,
                    gap: (12.0, 0.0),
                    padding: Edges { top: 14.0, right: 18.0, bottom: 14.0, left: 18.0 },
                    shrink: 0.0,
                    ..flow()
                };
                scene.set_style(header, between);
                let title = scene
                    .add(header, Content::Text(label(&t("common.notifications"), super::sans(15.0, 600), white(1.0))));
                scene.set_access(title, Access::new(Role::Heading(3), &t("common.notifications")));
                let title = Some((title, t("common.notifications")));
                let tools = scene.add(header, Content::Group);
                scene.set_style(
                    tools,
                    Style { direction: Direction::Row, align: Align::Center, gap: (4.0, 0.0), ..flow() },
                );
                let scroll = scene.add(inner, Content::Scroll(LIST));
                scene.set_style(scroll, Style { grow: 1.0, min: (Dim::Auto, Dim::Px(0.0)), ..column });
                let list = scene.add(scroll, Content::Group);
                scene.set_style(list, Style { direction: Direction::Column, padding: Edges::all(12.0), ..flow() });
                (node, tools, list, title)
            }
            None => (parent, parent, parent, None),
        };
        let clear = IconButton::plant(cx, header, clear_props(true));
        let close = IconButton::plant(cx, header, panel_close_props());
        let mut panel = NotificationPanel {
            node,
            title,
            list,
            clear,
            close,
            rows: Vec::new(),
            list_children: Vec::new(),
            empty: None,
            open: false,
            dismissal: None,
            unmount: None,
            watching: false,
        };
        panel.shut_input(cx);
        panel
    }

    // Opens or closes the panel to match the store and refreshes its list and times.
    pub fn update(&mut self, cx: &mut Cx, controls: NodeId) {
        let open = cx.stores.notifications.open;
        let empty = cx.stores.notifications.items.is_empty();
        self.restyle(cx);
        self.clear.set(cx, clear_props(empty));
        self.close.set(cx, panel_close_props());
        if open != self.open {
            self.open = open;
            self.slide(cx, controls);
        }
        if self.open {
            self.fill(cx);
        }
        if self.watching {
            self.stamp(cx);
        }
    }

    // Updates the title when the language changes.
    fn restyle(&mut self, cx: &mut Cx) {
        let words = t("common.notifications");
        let Some(scene) = cx.scene() else {
            return;
        };
        if let Some((title, shown)) = self.title.as_mut().filter(|(_, shown)| *shown != words) {
            scene.set_content(*title, Content::Text(label(&words, super::sans(15.0, 600), white(1.0))));
            scene.set_access(*title, Access::new(Role::Heading(3), &words));
            *shown = words;
        }
    }

    // Handles closing, clearing, dismissing a row and running a row's action.
    pub fn event(&mut self, cx: &mut Cx, event: &Event, bell: NodeId) -> bool {
        match event {
            Event::Timer(id) if self.unmount == Some(*id) => {
                self.unmount = None;
                self.empty_list(cx);
                if let Some(scene) = cx.scene() {
                    scene.set_style(self.node, panel_style(false));
                }
                return true;
            }
            Event::Dismiss(layer) if Some(*layer) == self.dismissal => {
                self.close(cx, bell);
                return true;
            }
            _ => {}
        }
        if self.close.event(cx, event).is_some() {
            self.close(cx, bell);
            return true;
        }
        if self.clear.event(cx, event).is_some() {
            cx.stores.notifications.clear_all();
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
            return true;
        }
        let mut picked = None;
        for row in &mut self.rows {
            if row.dismiss.event(cx, event).is_some() {
                picked = Some((row.id, None));
                break;
            }
            if let Some((node, action)) = &row.action {
                if activated(cx, *node, event) {
                    picked = Some((row.id, Some(action.run.clone())));
                    break;
                }
            }
        }
        let Some((id, run)) = picked else {
            return false;
        };
        let notes = &mut cx.stores.notifications;
        match run {
            None => notes.dismiss(id),
            Some(run) => {
                notes.set_open(false);
                cx.after(Duration::ZERO, move |cx, screens| run(cx, screens));
            }
        }
        cx.stores.changed.insert(Changed::NOTIFICATIONS);
        true
    }

    // Closes the panel, moving focus back to the bell when it was inside the panel.
    fn close(&mut self, cx: &mut Cx, bell: NodeId) {
        if let Some(scene) = cx.scene() {
            let panel = scene.bounds(self.node);
            let focused = focus::focused(scene).and_then(|node| scene.bounds(node));
            if let (Some(panel), Some(focused)) = (panel, focused) {
                if within(focused, panel) {
                    focus::focus(scene, Some(bell), true);
                }
            }
        }
        cx.stores.notifications.set_open(false);
        cx.stores.changed.insert(Changed::NOTIFICATIONS);
    }

    // Slides the panel in or out, opening its dismiss layer and the clock only while open.
    fn slide(&mut self, cx: &mut Cx, controls: NodeId) {
        let to = if self.open { 0.0 } else { CLOSED_X };
        if let Some(scene) = cx.scene() {
            if self.open {
                scene.set_style(self.node, panel_style(true));
            }
            scene.animate(self.node, &[(Property::OffsetX, to)], Motion::Spring(PANEL_SLIDE));
            if self.open {
                let (layer, group) =
                    layer::open_layer(scene, Z_PANEL, Dismiss { escape: true, outside: true, viewport: false });
                scene.set_input(group, Input { hit: Hit::None, ..Input::default() });
                layer::hold_inside(scene, layer, self.node);
                layer::hold_inside(scene, layer, controls);
                self.dismissal = Some(layer);
            } else if let Some(layer) = self.dismissal.take() {
                layer::close_layer(scene, layer);
            }
        }
        if self.open {
            self.unmount = None;
            if !self.watching {
                watch_now(cx.ui);
                self.watching = true;
            }
        } else {
            self.unmount = Some(cx.timer(UNMOUNT_AFTER));
            if self.watching {
                unwatch_now(cx.ui);
                self.watching = false;
            }
        }
        self.shut_input(cx);
    }

    // Lets the panel take presses and be heard only while it is open.
    fn shut_input(&mut self, cx: &mut Cx) {
        let open = self.open;
        if let Some(scene) = cx.scene() {
            scene.set_input(self.node, Input { hit: Hit::Box, disabled: !open, ..Input::default() });
            let access = Access { hidden: !open, ..Access::new(Role::Region, &t("common.notifications")) };
            scene.set_access(self.node, access);
        }
    }

    // Removes every row and the empty note from the list.
    fn empty_list(&mut self, cx: &mut Cx) {
        for row in std::mem::take(&mut self.rows) {
            row.dismiss.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            if let Some(empty) = self.empty.take() {
                scene.remove(empty);
            }
            for child in std::mem::take(&mut self.list_children) {
                scene.remove(child);
            }
        }
    }

    // Rebuilds the rows when the notifications changed, or shows the empty note when there are none.
    fn fill(&mut self, cx: &mut Cx) {
        let items: Vec<Notification> = cx.stores.notifications.items.clone();
        let same = items.len() == self.rows.len() && items.iter().zip(&self.rows).all(|(item, row)| item.id == row.id);
        if same && (self.empty.is_some() || !items.is_empty()) {
            return;
        }
        self.empty_list(cx);
        let now = text::now(cx.ui);
        if items.is_empty() {
            if let Some(scene) = cx.scene() {
                let mut look = label(&t("layout.notifications.empty"), super::sans(13.0, 400), white(0.45));
                look.centered = true;
                let empty = scene.add(self.list, Content::Group);
                let block = Style {
                    direction: Direction::Column,
                    align: Align::Center,
                    align_self: Some(Align::Stretch),
                    padding: Edges { top: 64.0, right: 20.0, bottom: 64.0, left: 20.0 },
                    ..flow()
                };
                scene.set_style(empty, block);
                let text = scene.add(empty, Content::Text(look));
                scene.set_style(text, flow());
                self.empty = Some(empty);
            }
            return;
        }
        for item in &items {
            let Some(scene) = cx.scene() else {
                return;
            };
            let (fill, edge) = row_look(item);
            let node = scene.add(self.list, Content::Box(plate(fill, Some((edge, false)), RADIUS_UI)));
            let style = Style {
                direction: Direction::Row,
                gap: (10.0, 0.0),
                padding: Edges::all(11.0),
                margin: Edges { bottom: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) },
                ..flow()
            };
            scene.set_style(node, style);
            plant_tile(scene, node, item.kind);
            let middle = scene.add(node, Content::Group);
            let column = Style {
                direction: Direction::Column,
                grow: 1.0,
                shrink: 1.0,
                min: (Dim::Px(0.0), Dim::Auto),
                ..flow()
            };
            scene.set_style(middle, column);
            words(scene, middle, item);
            let action = item.action.as_ref().map(|action| (plant_action(scene, middle, action, 7.0), action.clone()));
            let stamp = scene
                .add(middle, Content::Text(label(&fmt_rel_time(item.time, now), super::sans(11.0, 400), white(0.55))));
            scene.set_style(stamp, Style { margin: Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) }, ..flow() });
            self.list_children.push(node);
            let dismiss = IconButton::plant(cx, node, IconButtonProps { tip: None, ..dismiss_props() });
            if let Some(scene) = cx.scene() {
                let top = Style {
                    align: Align::Center,
                    justify: Align::Center,
                    align_self: Some(Align::Start),
                    shrink: 0.0,
                    size: (Dim::Px(22.0), Dim::Px(22.0)),
                    ..flow()
                };
                scene.set_style(dismiss.node, top);
            }
            self.rows.push(Row { id: item.id, time: item.time, stamp, action, dismiss });
        }
    }

    // Refreshes each row's relative time.
    fn stamp(&mut self, cx: &mut Cx) {
        let now = text::now(cx.ui);
        let Some(scene) = cx.scene() else {
            return;
        };
        for row in &self.rows {
            let text = label(&fmt_rel_time(row.time, now), super::sans(11.0, 400), white(0.55));
            scene.set_content(row.stamp, Content::Text(text));
        }
    }
}

// Tells whether one rectangle lies wholly inside another.
fn within(inner: Rect, outer: Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x + inner.w <= outer.x + outer.w
        && inner.y + inner.h <= outer.y + outer.h
}

// ------------ Sidebar ------------
// The slim rail on the left: the page buttons, the user's games (dragged or Alt+arrowed to reorder, with marks for
// updates and active downloads), the version, and the two pills that slide to the active page and game.

const SOURCE: &str = "sidebar";
const RAIL_WIDTH: f32 = 60.0;
const BUTTON: f32 = 40.0;
pub(crate) const ICON: f32 = 34.0;
const RAIL_LIST: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::None, fade: 12.0, contain: true };
const PRESS: f32 = 0.94;
const RETIP: Duration = Duration::from_millis(350);
const NAV_PILL: (f32, f32, f32) = (3.0, 22.0, 9.0);
const GAME_PILL: (f32, f32, f32) = (2.0, 18.0, 11.0);
const DOT_RING: Color = Color { r: 14, g: 14, b: 18, a: 1.0 };

pub type RailNav = (View, &'static [&'static str], &'static str, Option<&'static str>);

const NAV: [RailNav; 6] = [
    (View::Home, HOME, "layout.sidebar.home", None),
    (View::Playtime, LINE_CHART, "common.playtime", Some("hideSidebarPlaytime")),
    (View::Gallery, IMAGES, "common.gallery", Some("hideSidebarGallery")),
    (View::Downloads, DOWNLOAD, "common.downloads", Some("hideSidebarDownloads")),
    (View::Mods, PUZZLE, "common.mods", Some("hideSidebarMods")),
    (View::Settings, SETTINGS, "common.settings", None),
];

// ------------ Shared With Settings ------------
// The rail's glass, its page buttons left after the hide switches, and the words a keyboard move announces; the
// Appearance preview and the Settings library list use them too.

// Returns the rail's glass backdrop.
pub fn rail_backdrop() -> Content {
    Content::Glass(super::glass(Recipe::Rail))
}

// Returns the page buttons left on the rail after the hide switches in settings.
pub fn rail_nav(settings: &SettingsStore) -> Vec<RailNav> {
    NAV.iter().filter(|(_, _, _, hide)| hide.is_none_or(|key| settings.value(key) != "true")).copied().collect()
}

// Announces a game's new place in the list to screen readers.
pub fn announce_moved(cx: &mut Cx, key: &str, id: GameId, to: usize, total: usize) {
    let words = tv(
        key,
        &[
            ("game", Arg::Text(game(id).name.to_string())),
            ("position", Arg::Number((to + 1) as f64)),
            ("total", Arg::Number(total as f64)),
        ],
    );
    access::announce(cx.ui, cx.window, &words, Live::Polite);
}

// Returns the store changes that make the sidebar redraw.
pub fn sidebar_reads() -> Changed {
    Changed::UI
        | Changed::SETTINGS
        | Changed::GAMES
        | Changed::QUEUE
        | Changed::CUSTOMIZATION
        | Changed::LIBRARY
        | Changed::LANGUAGE
       
}

// Returns a game's spoken name, adding whether it is playing and has an update.
fn game_label(name: &str, running: bool, update: bool) -> String {
    let named = [("game", Arg::Text(name.to_string()))];
    match (running, update) {
        (true, true) => tv("layout.sidebar.gamePlayingUpdate", &named),
        (true, false) => tv("layout.sidebar.gamePlaying", &named),
        (false, true) => tv("layout.sidebar.gameUpdate", &named),
        (false, false) => name.to_string(),
    }
}

// Returns the eased motion the other rows shift with while one is held.
fn shift() -> Motion {
    css_curve(EASE_OUT_SOFT, SHIFT_MS)
}

// Returns the glide a game row uses when the list order changes.
fn swap_glide() -> Option<Motion> {
    Some(Motion::Timed(peebify_ui::motion::Timed { curve: EASE_OUT_SOFT, ms: SWAP_MS }))
}

// ------------ Game Rows ------------
// A game's row holds its button and the held shadow behind it. A running game wears no mark here: Home's buttons and
// job cards show what a game is doing.

struct GameRow {
    id: GameId,
    wrap: NodeId,
    button: RailButton,
    shadow: NodeId,
    source: Option<Source>,
    laid: Option<Rect>,
}

// Returns the look a game icon is drawn with in the list, cover-fitted with rounded corners.
fn icon_look(source: Source) -> ImageLook {
    ImageLook { fit: Fit::Cover, radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) }
}

// Centres a square of the given side inside its parent.
fn square(scene: &mut Scene, node: NodeId, side: f32) {
    let inset = Edges { top: Dim::Pct(50.0), left: Dim::Pct(50.0), ..Edges::all(Dim::Auto) };
    let half = -side / 2.0;
    let margin = Edges { top: Dim::Px(half), left: Dim::Px(half), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(
        node,
        Style { position: Position::Absolute, inset, margin, size: (Dim::Px(side), Dim::Px(side)), ..Style::default() },
    );
}

// Returns a clear rounded box that casts only the given shadow.
fn ringed(color: Color, blur: f32, spread: f32) -> BoxLook {
    let shadow = Shadow { dx: 0.0, dy: 0.0, blur, spread, color, inset: false };
    BoxLook { fill: Fill::Solid(black(0.0)), border: None, radius: Corners::all(RADIUS_UI), shadows: vec![shadow] }
}

impl GameRow {
    // Adds a game's row with its icon button and the hidden shadow shown while held.
    fn plant(cx: &mut Cx, parent: NodeId, id: GameId, source: Option<Source>) -> GameRow {
        let wrap = cx.scene().map_or(parent, |scene| {
            let wrap = scene.add(parent, Content::Group);
            scene.set_style(wrap, Style { shrink: 0.0, glide: swap_glide(), ..flow() });
            scene.watch_size(wrap, true);
            wrap
        });
        let mut shadow = wrap;
        let shown = source.clone();
        let button = RailButton::plant(cx, wrap, true, |scene, node| {
            let held = scene.add(node, Content::Box(ringed(black(0.5), 16.0, 0.0)));
            square(scene, held, ICON);
            scene.set(held, Property::OffsetY, 8.0);
            scene.set(held, Property::Opacity, 0.0);
            shadow = held;
            let image = scene.add(node, shown.map_or(Content::Group, |source| Content::Image(icon_look(source))));
            scene.set_style(image, Style { size: (Dim::Px(ICON), Dim::Px(ICON)), ..flow() });
            if let Some(entry) = region(id) {
                plant_region_tag(scene, node, entry.tag);
            }
            image
        });
        GameRow { id, wrap, button, shadow, source, laid: None }
    }
}

// Adds the short region tag in the bottom right corner of a regional entry's icon.
fn plant_region_tag(scene: &mut Scene, parent: NodeId, tag: &str) {
    let chip = scene.add(parent, Content::Box(plate(DOT_RING, None, 4.0)));
    let inset = Edges { top: Dim::Auto, right: Dim::Px(-1.0), bottom: Dim::Px(-1.0), left: Dim::Auto };
    let style = Style {
        position: Position::Absolute,
        inset,
        size: (Dim::Auto, Dim::Px(13.0)),
        padding: Edges { top: 0.0, right: 3.0, bottom: 0.0, left: 3.0 },
        align: Align::Center,
        justify: Align::Center,
        ..Style::default()
    };
    scene.set_style(chip, style);
    scene.set_input(chip, Input { hit: Hit::None, ..Input::default() });
    scene.add(chip, Content::Text(label(tag, super::sans(8.0, 600), white(0.92))));
}

// ------------ Version ------------
// The channel and version under the games, left out of layout when hidden, and the version line only once it is known.

// Returns the version block's style, out of the layout when hidden.
fn version_block_style(shown: bool) -> Style {
    Style {
        display: if shown { Display::Flex } else { Display::None },
        direction: Direction::Column,
        align: Align::Center,
        gap: (0.0, 5.0),
        margin: Edges { top: Dim::Auto, ..Edges::all(Dim::Px(0.0)) },
        shrink: 0.0,
        ..flow()
    }
}

// Returns the version line's style, out of the layout until the version is known.
fn version_line_style(shown: bool) -> Style {
    Style { display: if shown { Display::Flex } else { Display::None }, ..flow() }
}

// ------------ Pills ------------
// The active page's and game's markers on the rail's left edge, springing to their button on the thumb spring (the game
// pill stretching); the first placement stays put, and a new owner fades the pill in over a fading ghost of the old.

struct RailPill {
    node: NodeId,
    bar: NodeId,
    ghost: NodeId,
    rest: f32,
    at: Option<(usize, f32)>,
}

// Places a pill at the rail's left edge, hidden and ignoring presses.
fn place_pill(scene: &mut Scene, node: NodeId, (width, height): (f32, f32), left: f32) {
    let inset = Edges { top: Dim::Px(0.0), left: Dim::Px(left), ..Edges::all(Dim::Auto) };
    scene.set_style(
        node,
        Style { position: Position::Absolute, inset, size: (Dim::Px(width), Dim::Px(height)), ..Style::default() },
    );
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    scene.set(node, Property::Opacity, 0.0);
}

// Adds a pill and its ghost, with an inner bar that stretches for the game pill.
fn plant_pill(
    scene: &mut Scene,
    parent: NodeId,
    (width, height, _): (f32, f32, f32),
    left: f32,
    game: bool,
) -> RailPill {
    let radius = Corners { tl: 0.0, tr: width, br: width, bl: 0.0 };
    let look = BoxLook { fill: accent_grad(), radius, ..BoxLook::default() };
    let node = scene.add(parent, if game { Content::Group } else { Content::Box(look.clone()) });
    place_pill(scene, node, (width, height), left);
    let ghost = scene.add(parent, Content::Box(look.clone()));
    place_pill(scene, ghost, (width, height), left);
    let bar = if game {
        let bar = scene.add(node, Content::Box(look));
        scene.set_style(
            bar,
            Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() },
        );
        bar
    } else {
        node
    };
    RailPill { node, bar, ghost, rest: if game { 0.8 } else { 1.0 }, at: None }
}

impl RailPill {
    // Springs the pill to its target, placing it at once the first time and hiding it when there is none.
    fn aim(&mut self, scene: &mut Scene, target: Option<(usize, f32)>, stretch: bool, now: Instant) {
        let Some((who, y)) = target else {
            if self.at.take().is_some() {
                scene.set(self.node, Property::Opacity, 0.0);
                scene.set(self.ghost, Property::Opacity, 0.0);
            }
            return;
        };
        match self.at {
            None => {
                scene.set(self.node, Property::OffsetY, y);
                scene.set(self.node, Property::Opacity, self.rest);
            }
            Some((was, from)) if was != who || (from - y).abs() > 0.25 => {
                if was != who {
                    self.cross(scene, now);
                }
                scene.animate(self.node, &[(Property::OffsetY, y)], SPRING_THUMB);
                if stretch && !motion::reduced() {
                    scene.animate(self.bar, &[(Property::ScaleY, RAIL_STRETCH_SCALE)], RAIL_STRETCH_UP);
                    let later = Duration::from_millis(u64::from(RAIL_STRETCH_UP.ms));
                    scene.animate_after(self.bar, &[(Property::ScaleY, 1.0)], RAIL_STRETCH_DOWN, later);
                }
            }
            Some(_) => {}
        }
        self.at = Some((who, y));
    }

    // Fades a ghost out where the pill was and fades the pill in for its new owner.
    fn cross(&self, scene: &mut Scene, now: Instant) {
        let left = scene.value(self.node, Property::OffsetY, now);
        let shown = scene.value(self.node, Property::Opacity, now);
        scene.set(self.ghost, Property::OffsetY, left);
        scene.set(self.ghost, Property::Opacity, shown);
        scene.animate(self.ghost, &[(Property::Opacity, 0.0)], SPRING_THUMB);
        scene.set(self.node, Property::Opacity, 0.0);
        scene.animate(self.node, &[(Property::Opacity, self.rest)], SPRING_THUMB);
    }
}

// ------------ Dragging ------------
// A press on a game that moves 4 px picks it up; the rest is in assets.rs.

struct Drag {
    id: GameId,
    start: f32,
    moved: bool,
    slots: Vec<Slot>,
    scroll_at: f32,
    held: Option<Held>,
    previewed: Option<usize>,
    settle: Option<u32>,
}

// ------------ Rail Button ------------
// A 40 px button with its tooltip to the right: white/60 at rest, white on hover and while active, a faint plate under
// it, pressing in a little; a count badge or an update dot in its corner.

struct RailButton {
    hint: Hint,
    node: NodeId,
    plate: NodeId,
    mark: NodeId,
    badge: Option<(NodeId, NodeId)>,
    dot: Option<NodeId>,
    active: bool,
    hovered: bool,
    game: bool,
    look: Option<ButtonLook>,
}

#[derive(Clone, Debug, PartialEq)]
struct ButtonLook {
    label: String,
    spoken: String,
    active: bool,
    badge: usize,
    dot: bool,
    described: bool,
}

impl RailButton {
    // Adds a rail button with its right-side tooltip, letting the caller plant its icon.
    fn plant(
        cx: &mut Cx,
        parent: NodeId,
        game: bool,
        mark: impl FnOnce(&mut Scene, NodeId) -> NodeId,
    ) -> RailButton {
        let hint = Hint::plant(cx, parent, HintProps { tip: None, placement: Placement::Right, wrap: None });
        let (node, active_plate, mark) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(hint.node, plain_box());
                let style = Style {
                    size: (Dim::Px(BUTTON), Dim::Px(BUTTON)),
                    align: Align::Center,
                    justify: Align::Center,
                    shrink: 0.0,
                    ..flow()
                };
                scene.set_style(node, style);
                let input = Input { hit: Hit::Box, focus: Focus::Stop, cursor: Cursor::Pointer, drag: game, ..Default::default() };
                scene.set_input(node, input);
                let active_plate = scene.add(node, Content::Box(plate(white(0.08), None, RADIUS_UI)));
                scene.set_style(
                    active_plate,
                    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() },
                );
                scene.set_input(active_plate, Input { hit: Hit::None, ..Input::default() });
                scene.set(active_plate, Property::Opacity, 0.0);
                let mark = mark(scene, node);
                (node, active_plate, mark)
            }
            None => (hint.node, hint.node, hint.node),
        };
        let mut button = RailButton {
            hint,
            node,
            plate: active_plate,
            mark,
            badge: None,
            dot: None,
            active: false,
            hovered: false,
            game,
            look: None,
        };
        button.hint.focus_with(node);
        button
    }

    // Updates the button's tooltip, active plate, spoken name, badge and dot, skipping when unchanged.
    fn dress(&mut self, cx: &mut Cx, look: &ButtonLook) {
        if self.look.as_ref() == Some(look) {
            return;
        }
        let first = self.look.is_none();
        let switched = first || self.active != look.active;
        self.look = Some(look.clone());
        self.hint.set(cx, HintProps { tip: Some(look.label.clone()), placement: Placement::Right, wrap: None });
        self.active = look.active;
        let Some(scene) = cx.scene() else {
            return;
        };
        let rest = plate(white(0.0), None, RADIUS_UI);
        let hover = plate(if look.active { white(0.0) } else { white(0.06) }, None, RADIUS_UI);
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, hover, Some(PRESS)));
        let shown = if look.active { 1.0 } else { 0.0 };
        if first {
            scene.set(self.plate, Property::Opacity, shown);
        } else if switched {
            scene.animate(self.plate, &[(Property::Opacity, shown)], motion_css());
        }
        let access = Access {
            current: look.active,
            description: look.described.then(|| t(KEY_HINT)),
            ..Access::new(Role::Button, &look.spoken)
        };
        scene.set_access(self.node, access);
        match (look.badge, self.badge) {
            (0, Some((badge, _))) => {
                scene.remove(badge);
                self.badge = None;
            }
            (0, None) => {}
            (count, kept) => {
                let (badge, text) = kept.unwrap_or_else(|| plant_badge(scene, self.node));
                scene.set_content(text, Content::Text(label(&count.to_string(), super::sans(9.0, 500), ON_ACCENT)));
                self.badge = Some((badge, text));
            }
        }
        match (look.dot, self.dot) {
            (true, None) => self.dot = Some(plant_dot(scene, self.node)),
            (false, Some(dot)) => {
                scene.remove(dot);
                self.dot = None;
            }
            _ => {}
        }
        self.shade(scene);
    }

    // Brightens a page button's icon on hover or while active, leaving game icons alone.
    fn shade(&self, scene: &mut Scene) {
        if self.game {
            return;
        }
        let ink = if self.active { Ink::fixed(white(1.0)) } else { Ink { rest: white(0.6), hover: white(1.0) } };
        scene.animate(self.mark, &[(Property::Opacity, ink.opacity(self.hovered))], motion_css());
    }

    // Tracks hover and reports when the button was pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        self.hint.event(cx, event);
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
            return None;
        }
        activated(cx, self.node, event).then_some(())
    }

    // Removes the chip together with its tooltip.
    fn remove(self, cx: &mut Cx) {
        self.hint.remove(cx);
    }
}

// Returns the hover-length motion the grip fades with.
fn motion_css() -> Motion {
    crate::views::assets::css(crate::views::assets::HOVER_MS)
}

// Adds the accent count badge in a button's top right corner.
fn plant_badge(scene: &mut Scene, parent: NodeId) -> (NodeId, NodeId) {
    let badge = scene
        .add(parent, Content::Box(BoxLook { fill: accent_grad(), radius: Corners::all(7.5), ..BoxLook::default() }));
    let inset = Edges { top: Dim::Px(-2.0), right: Dim::Px(-2.0), bottom: Dim::Auto, left: Dim::Auto };
    let style = Style {
        position: Position::Absolute,
        inset,
        size: (Dim::Auto, Dim::Px(15.0)),
        min: (Dim::Px(15.0), Dim::Auto),
        padding: Edges { top: 0.0, right: 3.0, bottom: 0.0, left: 3.0 },
        align: Align::Center,
        justify: Align::Center,
        ..Style::default()
    };
    scene.set_style(badge, style);
    let text = scene.add(badge, Content::Text(label("", super::sans(9.0, 500), ON_ACCENT)));
    (badge, text)
}

// Adds the ringed update dot in a button's top right corner.
fn plant_dot(scene: &mut Scene, parent: NodeId) -> NodeId {
    let ring = scene.add(parent, Content::Box(plate(DOT_RING, None, 6.5)));
    let inset = Edges { top: Dim::Px(-1.0), right: Dim::Px(-1.0), bottom: Dim::Auto, left: Dim::Auto };
    let style = Style {
        position: Position::Absolute,
        inset,
        size: (Dim::Px(13.0), Dim::Px(13.0)),
        align: Align::Center,
        justify: Align::Center,
        ..Style::default()
    };
    scene.set_style(ring, style);
    let dot = scene.add(ring, Content::Box(plate(white(1.0), None, 4.5)));
    scene.set_style(dot, Style { size: (Dim::Px(9.0), Dim::Px(9.0)), ..flow() });
    ring
}

// ------------ The Rail ------------

pub struct Sidebar {
    pub node: NodeId,
    nav_column: NodeId,
    nav: Vec<(View, RailButton, Option<Rect>)>,
    nav_pill: RailPill,
    list_scroll: NodeId,
    list: NodeId,
    games: Vec<GameRow>,
    game_pill: RailPill,
    version: (NodeId, NodeId, NodeId),
    drag: Option<Drag>,
    suppress_click: bool,
    reglide: Option<u32>,
    retip: Option<(u32, View)>,
}

impl Sidebar {
    // Builds the rail with its logo, page buttons, game list, version and pills.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<Sidebar> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Group);
        let aside = Style {
            size: (Dim::Px(RAIL_WIDTH), Dim::Auto),
            align_self: Some(Align::Stretch),
            direction: Direction::Column,
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(node, aside);
        let backdrop = scene.add(node, rail_backdrop());
        scene.set_style(
            backdrop,
            Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() },
        );
        let inner = scene.add(node, Content::Group);
        let column = Style {
            direction: Direction::Column,
            align: Align::Center,
            grow: 1.0,
            min: (Dim::Auto, Dim::Px(0.0)),
            padding: Edges { top: 13.0, right: 0.0, bottom: 11.0, left: 0.0 },
            ..flow()
        };
        scene.set_style(inner, column);
        let logo = assets::source("/icons/app.png").map(|source| ImageLook {
            fit: Fit::Contain,
            radius: Corners::all(RADIUS_UI),
            ..ImageLook::of(source)
        });
        let logo = scene.add(inner, logo.map_or(Content::Group, Content::Image));
        let below = |gap: f32| Edges { bottom: Dim::Px(gap), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(
            logo,
            Style { size: (Dim::Px(32.0), Dim::Px(32.0)), margin: below(14.0), shrink: 0.0, ..flow() },
        );
        let nav_column = scene.add(inner, Content::Group);
        scene.set_style(
            nav_column,
            Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 6.0), shrink: 0.0, ..flow() },
        );
        let nav_pill = plant_pill(scene, nav_column, NAV_PILL, -10.0, false);
        let rule = scene.add(inner, Content::Box(plate(white(0.1), None, 0.0)));
        let above = Edges { top: Dim::Px(11.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(rule, Style { size: (Dim::Px(26.0), Dim::Px(1.0)), margin: above, shrink: 0.0, ..flow() });
        let list_scroll = scene.add(inner, Content::Scroll(RAIL_LIST));
        let fills = Style {
            grow: 1.0,
            size: (Dim::Px(40.0), Dim::Auto),
            min: (Dim::Auto, Dim::Px(0.0)),
            align_self: Some(Align::Center),
            direction: Direction::Column,
            ..flow()
        };
        scene.set_style(list_scroll, fills);
        let list = scene.add(list_scroll, Content::Group);
        let rows = Style {
            direction: Direction::Column,
            align: Align::Center,
            gap: (0.0, 6.0),
            padding: Edges { top: 12.0, right: 0.0, bottom: 12.0, left: 0.0 },
            ..flow()
        };
        scene.set_style(list, rows);
        let game_pill = plant_pill(scene, list, GAME_PILL, -10.0, true);
        let block = scene.add(inner, Content::Group);
        scene.set_style(block, version_block_style(false));
        let channel = scene.add(block, Content::Text(label("", super::sans(9.0, 500), white(0.5))));
        scene.set_style(channel, flow());
        let version = scene.add(block, Content::Text(label("", super::sans(9.0, 400), white(0.5))));
        scene.set_style(version, version_line_style(false));
        let mut sidebar = Sidebar {
            node,
            nav_column,
            nav: Vec::new(),
            nav_pill,
            list_scroll,
            list,
            games: Vec::new(),
            game_pill,
            version: (block, channel, version),
            drag: None,
            suppress_click: false,
            reglide: None,
            retip: None,
        };
        sidebar.update(cx);
        Some(sidebar)
    }

    // Returns the games to show, using another view's reorder preview when there is one.
    fn visible(cx: &Cx) -> Vec<GameId> {
        let library = &cx.stores.library;
        match &library.preview {
            Some(preview) if preview.source != SOURCE => preview.order.clone(),
            _ => library.visible.clone(),
        }
    }

    // Brings the page buttons, games, version and pills up to date.
    pub fn update(&mut self, cx: &mut Cx) {
        self.update_nav(cx);
        self.update_games(cx);
        self.update_version(cx);
        self.aim_pills(cx);
    }

    // Rebuilds the page buttons when the hidden set changes and marks the active page and download count.
    fn update_nav(&mut self, cx: &mut Cx) {
        let wanted = rail_nav(&cx.stores.settings);
        if wanted.iter().map(|(view, ..)| *view).ne(self.nav.iter().map(|(view, ..)| *view)) {
            for (_, button, _) in std::mem::take(&mut self.nav) {
                button.remove(cx);
            }
            for (view, shape, _, _) in &wanted {
                let icon = Icon { shape, size: 18.0, spin: false };
                let button = RailButton::plant(cx, self.nav_column, false, |scene, node| {
                    plant_icon(scene, node, icon, white(1.0))
                });
                if let Some(scene) = cx.scene() {
                    scene.watch_size(button.hint.node, true);
                }
                self.nav.push((*view, button, None));
            }
            self.nav_pill.at = None;
        }
        let active_view = cx.stores.ui.active_view;
        let active_jobs = cx.stores.queue.jobs.iter().filter(|job| is_active_job(job)).count();
        for ((view, _, key, _), (_, button, _)) in wanted.iter().zip(self.nav.iter_mut()) {
            let label = t(key);
            let badge = if *view == View::Downloads { active_jobs } else { 0 };
            let spoken = if badge > 0 {
                tv(
                    "layout.sidebar.activeBadge",
                    &[("label", Arg::Text(label.clone())), ("count", Arg::Number(badge as f64))],
                )
            } else {
                label.clone()
            };
            let look = ButtonLook { label, spoken, active: active_view == *view, badge, dot: false, described: false };
            button.dress(cx, &look);
        }
    }

    // Adds, removes and orders game rows to match the list, refreshing their names, marks and icons.
    fn update_games(&mut self, cx: &mut Cx) {
        let order = Self::visible(cx);
        let gone: Vec<usize> = (0..self.games.len()).rev().filter(|at| !order.contains(&self.games[*at].id)).collect();
        for at in gone {
            let row = self.games.remove(at);
            let wrap = row.wrap;
            row.button.remove(cx);
            if let Some(scene) = cx.scene() {
                scene.remove(wrap);
            }
        }
        let before: Vec<GameId> = self.games.iter().map(|row| row.id).collect();
        for id in &order {
            if !self.games.iter().any(|row| row.id == *id) {
                let source = icon_src_for(*id, &cx.stores.customization.game_icons).or_else(|| icon_fallback(*id));
                let row = GameRow::plant(cx, self.list, *id, source);
                self.games.push(row);
            }
        }
        self.games.sort_by_key(|row| order.iter().position(|id| *id == row.id));
        let moved = before != order;
        let (active, count) = (cx.stores.ui.active_game, order.len());
        for (index, row) in self.games.iter_mut().enumerate() {
            let running = cx.stores.games.running.contains(&row.id);
            let update = cx.stores.games.updates.contains(&row.id);
            let source = icon_src_for(row.id, &cx.stores.customization.game_icons).or_else(|| icon_fallback(row.id));
            let label = game_label(game(row.id).name, running, update);
            let look = ButtonLook {
                label: label.clone(),
                spoken: label,
                active: row.id == active,
                badge: 0,
                dot: update,
                described: count > 1,
            };
            row.button.dress(cx, &look);
            if let Some(scene) = cx.scene() {
                if moved {
                    scene.reorder(row.wrap, index + 2);
                }
                if source != row.source {
                    if let Some(source) = source.clone() {
                        scene.set_content(row.button.mark, Content::Image(icon_look(source)));
                    }
                    row.source = source;
                }
            }
        }
    }

    // Shows or hides the channel and version under the games.
    fn update_version(&mut self, cx: &mut Cx) {
        let shown = cx.stores.settings.value("hideSidebarVersion") != "true";
        let channel = channel_label(cx.stores.ui.build_type);
        let version = cx.stores.ui.app_version.clone();
        let Some(scene) = cx.scene() else {
            return;
        };
        let (block, channel_node, version_node) = self.version;
        scene.set_style(block, version_block_style(shown));
        scene.set_style(version_node, version_line_style(!version.is_empty()));
        let mut channel_look = label(&channel, super::sans(9.0, 500), white(0.5));
        (channel_look.upper, channel_look.tracking_em) = (true, 0.1);
        scene.set_content(channel_node, Content::Text(channel_look));
        let text = if version.is_empty() { String::new() } else { format!("v{version}") };
        let mut version_look = label(&text, super::sans(9.0, 400), white(0.5));
        version_look.tracking_em = 0.06;
        scene.set_content(version_node, Content::Text(version_look));
    }

    // Aims both pills at the active page and game, following a held game while dragged.
    fn aim_pills(&mut self, cx: &mut Cx) {
        let nav_y = self
            .nav
            .iter()
            .find(|(_, button, _)| button.active)
            .and_then(|(view, _, laid)| (*laid).map(|laid| (*view as usize, laid.y + NAV_PILL.2)));
        let held = self.drag.as_ref().and_then(|drag| drag.held.map(|held| (drag.id, held.offset)));
        let active = cx.stores.ui.active_game;
        let game_y = self.games.iter().find(|row| row.id == active).and_then(|row| {
            let pulled = held.filter(|(id, _)| *id == row.id).map_or(0.0, |(_, offset)| offset);
            row.laid.map(|laid| (row.id as usize, laid.y + GAME_PILL.2 + pulled))
        });
        let now = cx.now;
        if let Some(scene) = cx.scene() {
            self.nav_pill.aim(scene, nav_y, false, now);
            self.game_pill.aim(scene, game_y, true, now);
        }
    }

    // Handles sizes, timers, drags, Alt+arrow moves and presses on page and game buttons.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Sized { node, rect } => {
                if self.sized(cx, *node, *rect) {
                    return true;
                }
            }
            Event::Timer(id) if self.reglide == Some(*id) => {
                self.reglide = None;
                if let Some(scene) = cx.scene() {
                    for row in &self.games {
                        scene.set_style(row.wrap, Style { shrink: 0.0, glide: swap_glide(), ..flow() });
                    }
                }
                return true;
            }
            Event::Timer(id) if self.retip.is_some_and(|(timer, _)| timer == *id) => {
                let view = self.retip.take().map(|(_, view)| view);
                if let Some((_, button, _)) = self.nav.iter_mut().find(|(at, _, _)| Some(*at) == view) {
                    button.hint.rehover(cx);
                }
                return true;
            }
            Event::Timer(id) if self.drag.as_ref().is_some_and(|drag| drag.settle == Some(*id)) => {
                self.land(cx);
                return true;
            }
            Event::Drag { node, phase, y, .. } => {
                if let Some(at) = self.games.iter().position(|row| row.button.node == *node) {
                    self.dragged(cx, at, *phase, *y);
                    return true;
                }
            }
            Event::Key(key) => {
                let focused = cx.scene().and_then(|scene| focus::focused(scene));
                let at = self.games.iter().position(|row| Some(row.button.node) == focused);
                if let (Some(at), None) = (at, self.drag.as_ref()) {
                    if let Some(to) = key_target(key, at, self.games.len()) {
                        self.keyed(cx, at, to);
                        return true;
                    }
                }
            }
            _ => {}
        }
        let mut took = false;
        let mut picked_view = None;
        for (view, button, _) in &mut self.nav {
            if button.event(cx, event).is_some() {
                picked_view = Some(*view);
            }
        }
        if let Some(view) = picked_view {
            let changed = cx.stores.ui.active_view != view;
            set_view(cx, view);
            if changed {
                self.retip = Some((cx.timer(RETIP), view));
            }
            took = true;
        }
        let mut picked_game = None;
        for row in &mut self.games {
            if row.button.event(cx, event).is_some() {
                picked_game = Some((row.id, row.button.node));
            }
        }
        if let Some((id, node)) = picked_game {
            if std::mem::take(&mut self.suppress_click) && matches!(event, Event::Click { .. }) {
                return true;
            }
            if id != cx.stores.ui.active_game {
                if let Some(rect) = cx.scene().and_then(|scene| scene.bounds(node)) {
                    let now = cx.now;
                    start_game_switch_wave(cx.ui, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, now);
                }
            }
            set_active_game(cx, id);
            set_view(cx, View::Home);
            took = true;
        }
        took
    }

    // Records where a page button or game row was laid out and re-aims the pills.
    fn sized(&mut self, cx: &mut Cx, node: NodeId, rect: Rect) -> bool {
        let mut took = false;
        for (_, button, laid) in &mut self.nav {
            if button.hint.node == node {
                *laid = Some(rect);
                took = true;
            }
        }
        for row in &mut self.games {
            if row.wrap == node {
                row.laid = Some(rect);
                took = true;
            }
        }
        if took {
            self.aim_pills(cx);
        }
        took
    }

    // Moves a game by keyboard, announces its new place and scrolls it into view.
    fn keyed(&mut self, cx: &mut Cx, at: usize, to: usize) {
        let id = self.games[at].id;
        let total = self.games.len();
        move_to(cx, id, to);
        announce_moved(cx, "layout.sidebar.moved", id, to, total);
        let wrap = self.games[at].wrap;
        if let Some(scene) = cx.scene() {
            scroll::into_view(scene, self.list_scroll, wrap);
        }
    }

    // Starts, moves or ends a game drag, ignored when fewer than two games show.
    fn dragged(&mut self, cx: &mut Cx, at: usize, phase: Phase, y: f32) {
        match phase {
            Phase::Start => {
                if self.games.len() < 2 {
                    return;
                }
                if self.drag.as_ref().is_some_and(|drag| drag.settle.is_some()) {
                    self.land(cx);
                }
                self.suppress_click = false;
                let scroll_at = cx.scene().map_or(0.0, |scene| scroll::offset(scene, self.list_scroll));
                let id = self.games[at].id;
                self.drag = Some(Drag {
                    id,
                    start: y,
                    moved: false,
                    slots: Vec::new(),
                    scroll_at,
                    held: None,
                    previewed: None,
                    settle: None,
                });
            }
            Phase::Move => self.pulled(cx, y),
            Phase::End | Phase::Cancel => self.dropped(cx),
        }
    }

    // Lifts the game once moved far enough, then follows the pointer and previews the new order.
    fn pulled(&mut self, cx: &mut Cx, y: f32) {
        let Some(drag) = self.drag.as_mut().filter(|drag| drag.settle.is_none()) else {
            return;
        };
        if !drag.moved {
            if !crossed(drag.start, y) {
                return;
            }
            let slots: Option<Vec<Slot>> = self
                .games
                .iter()
                .map(|row| row.laid.map(|laid| Slot { top: laid.y, bottom: laid.y + laid.h }))
                .collect();
            let Some(slots) = slots.filter(|slots| slots.len() >= 2) else {
                self.drag = None;
                return;
            };
            drag.slots = slots;
            drag.moved = true;
            self.suppress_click = true;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        scroll::edge_scroll(scene, self.list_scroll, y);
        let Some(from) = self.games.iter().position(|row| row.id == drag.id) else {
            return;
        };
        let step = step_of(&drag.slots, from);
        let scrolled = scroll::offset(scene, self.list_scroll) - drag.scroll_at;
        let Some((offset, to)) = aim(&drag.slots, from, step, y - drag.start + scrolled) else {
            return;
        };
        let held = Held { from, to, offset, step, phase: Lift::Drag };
        drag.held = Some(held);
        for (index, row) in self.games.iter().enumerate() {
            if index == from {
                scene.set(row.wrap, Property::OffsetY, offset);
                scene.set(row.wrap, Property::Scale, LIFT_SCALE);
                scene.set_on_top(row.wrap, true);
                scene.animate(row.shadow, &[(Property::Opacity, 1.0)], shift());
            } else {
                scene.animate(row.wrap, &[(Property::OffsetY, shift_for(&held, index))], shift());
            }
        }
        let changed = drag.previewed != Some(to);
        drag.previewed = Some(to);
        let ids: Vec<GameId> = self.games.iter().map(|row| row.id).collect();
        if changed {
            set_preview(cx, SOURCE, preview_order(&ids, from, to));
        }
        self.aim_pills(cx);
    }

    // Settles a dropped game into its new slot before landing it, or lands at once when motion is reduced.
    fn dropped(&mut self, cx: &mut Cx) {
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        let Some(held) = drag.held.filter(|_| drag.moved) else {
            self.drag = None;
            return;
        };
        if motion::reduced() {
            self.land(cx);
            return;
        }
        let rest = rest_offset(&drag.slots, held.from, held.to);
        drag.held = Some(Held { offset: rest, phase: Lift::Settle, ..held });
        let settle = css_curve(EASE_OUT_SOFT, SETTLE_MS);
        if let (Some(row), Some(scene)) = (self.games.get(held.from), cx.scene()) {
            scene.animate(row.wrap, &[(Property::OffsetY, rest), (Property::Scale, 1.0)], settle);
        }
        let timer = cx.timer(Duration::from_millis(u64::from(SETTLE_MS)));
        if let Some(drag) = self.drag.as_mut() {
            drag.settle = Some(timer);
        }
        self.aim_pills(cx);
    }

    // Ends a drag, saving the new order when the game moved and clearing the preview.
    fn land(&mut self, cx: &mut Cx) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        let held = drag.held.filter(|held| held.to != held.from);
        if let Some(scene) = cx.scene() {
            for row in &self.games {
                if held.is_some() {
                    scene.set_style(row.wrap, Style { shrink: 0.0, ..flow() });
                }
                scene.set(row.wrap, Property::OffsetY, 0.0);
                scene.set(row.wrap, Property::Scale, 1.0);
                scene.set_on_top(row.wrap, false);
                scene.animate(row.shadow, &[(Property::Opacity, 0.0)], shift());
            }
        }
        if let Some(held) = held {
            move_to(cx, drag.id, held.to);
            self.reglide = Some(cx.timer(Duration::ZERO));
        }
        set_preview(cx, SOURCE, None);
        self.aim_pills(cx);
    }

    // Takes the rail and its button tooltips out of the scene.
    pub fn remove(self, cx: &mut Cx) {
        for (_, button, _) in self.nav {
            button.remove(cx);
        }
        for row in self.games {
            row.button.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ First Run Setup ------------
// The "Which games do you play?" screen shown the first time the launcher opens. Games already installed are
// pre-ticked, and the ones picked become the sidebar. Can be changed later in Settings under Games.

const STATUS_MS: u32 = 120;
const BODY_SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };
const INSTALLED: Color = Color { r: 94, g: 233, b: 181, a: 0.8 };
const APP_ICON: &str = "/icons/app.png";

// Returns the store changes the setup screen redraws for.
pub fn first_run_reads() -> Changed {
    Changed::GAMES | Changed::CUSTOMIZATION | chrome_reads()
}

// Returns how many game tiles fit in a row at this window width, from two to four.
fn columns_for(width: f32) -> u16 {
    if width >= XL {
        4
    } else if width >= LG {
        3
    } else {
        2
    }
}

// Adds a text node that may shrink below its natural width.
fn text(scene: &mut Scene, parent: NodeId, look: TextLook) -> NodeId {
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    node
}

// Returns the step title's wrapped display text, larger on wide windows.
fn title_look(words: &str, xl: bool) -> Content {
    let mut look = label(words, super::display(if xl { 34.0 } else { 28.0 }, 600), white(1.0));
    (look.wrap, look.tracking_em) = (Some(WRAPS), -0.02);
    Content::Text(look)
}

// Returns the step blurb's wrapped muted text, larger on wide windows.
fn blurb_look(words: &str, xl: bool) -> Content {
    let mut look = label(words, super::sans(if xl { 14.0 } else { 13.0 }, 400), white(0.5));
    (look.wrap, look.line_height) = (Some(WRAPS), LineHeight::Times(1.55));
    Content::Text(look)
}

// Returns the status line for how many games are picked, and whether any are.
fn status_words(picked: usize) -> (String, bool) {
    if picked > 0 {
        (tv("setup.status.picked", &[("count", Arg::Number(picked as f64))]), true)
    } else {
        (t("setup.status.nothingPicked"), false)
    }
}

// ------------ The Game Tiles ------------
// A tile per game, two to four to a row by the window's width: its icon (dimmed while off, the stock one if a custom
// one fails), its name and whether it is installed. A picked tile takes the accent tint.

struct GameTile {
    id: GameId,
    node: NodeId,
    icon: NodeId,
    pictured: Option<Source>,
    failed: Option<Source>,
    name: NodeId,
    installed: NodeId,
    drawn: Option<(bool, bool)>,
}

// Returns the rounded icon image, or a plain box when there is no picture.
fn icon_content(source: Option<Source>) -> Content {
    match source {
        Some(source) => Content::Image(ImageLook { radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) }),
        None => Content::Box(plate(white(0.06), None, RADIUS_UI)),
    }
}

// Returns the fixed size style of a game tile's icon.
fn icon_style() -> Style {
    Style { size: (Dim::Px(38.0), Dim::Px(38.0)), shrink: 0.0, ..flow() }
}

// Returns the faint accent gradient a picked tile takes.
fn accent_tint() -> Fill {
    Fill::Linear {
        angle: 135.0,
        stops: vec![(0.0, Color { a: 0.13, ..ACCENT_A }), (1.0, Color { a: 0.13, ..ACCENT_B })],
    }
}

impl GameTile {
    // Adds a game tile with its icon, name line and installed tag.
    fn plant(scene: &mut Scene, grid: NodeId, id: GameId, source: Option<Source>) -> GameTile {
        let node = scene.add(grid, Content::Box(tile_border(false).0));
        let style = Style { align: Align::Center, gap: (10.0, 0.0), padding: Edges::all(12.0), ..flow() };
        scene.set_style(node, Style { min: (Dim::Px(0.0), Dim::Auto), ..style });
        scene.set_input(node, pressable(Focus::Stop, false));
        let icon = scene.add(node, icon_content(source.clone()));
        scene.set_style(icon, icon_style());
        let lines = scene.add(node, Content::Group);
        scene.set_style(lines, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let name = text(scene, lines, label("", super::sans(12.5, 500), white(1.0)));
        let installed = text(scene, lines, label(&t("setup.games.installed"), super::sans(11.0, 400), INSTALLED));
        GameTile { id, node, icon, pictured: source, failed: None, name, installed, drawn: None }
    }

    // Shows the wanted icon, falling back to the stock one when that custom icon failed.
    fn picture(&mut self, scene: &mut Scene, wanted: Option<Source>) {
        let wanted = match wanted {
            Some(source) if Some(&source) == self.failed.as_ref() => icon_fallback(self.id),
            other => other,
        };
        if wanted == self.pictured {
            return;
        }
        match (&self.pictured, &wanted) {
            (Some(_), Some(source)) => scene.set_content(self.icon, icon_content(Some(source.clone()))),
            _ => {
                scene.remove(self.icon);
                self.icon = scene.insert(self.node, 0, icon_content(wanted.clone()));
                scene.set_style(self.icon, icon_style());
                let on = self.drawn.is_some_and(|(on, _)| on);
                scene.set(self.icon, Property::Opacity, if on { 1.0 } else { 0.7 });
            }
        }
        self.pictured = wanted;
    }

    // Draws the tile as picked or not and shows the installed tag, skipping when unchanged.
    fn draw(&mut self, scene: &mut Scene, on: bool, installed: bool) {
        if self.drawn == Some((on, installed)) {
            return;
        }
        let (rest, hover) = if on {
            let look = BoxLook { fill: accent_tint(), ..tile_border(true).0 };
            (look.clone(), look)
        } else {
            tile_border(false)
        };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, hover, Some(0.98)));
        let shown = game(self.id).name;
        scene.set_access(self.node, Access { checked: Some(on), ..Access::new(Role::Button, shown) });
        let mut name = label(shown, super::sans(12.5, 500), if on { white(1.0) } else { white(0.75) });
        name.trim = Trim::Ellipsis;
        scene.set_content(self.name, Content::Text(name));
        let display = if installed { Display::Flex } else { Display::None };
        scene.set_style(self.installed, Style { display, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let opacity = if on { 1.0 } else { 0.7 };
        match self.drawn {
            Some(_) => scene.animate(self.icon, &[(Property::Opacity, opacity)], css(HOVER_MS)),
            None => scene.set(self.icon, Property::Opacity, opacity),
        }
        self.drawn = Some((on, installed));
    }
}

// ------------ The Finish Button ------------
// The accent primary with its check, dimmed a touch while hovered.

struct FinishButton {
    node: NodeId,
    label: NodeId,
    hovered: bool,
}

impl FinishButton {
    // Plants the accent Finish button with its label and check icon.
    fn plant(scene: &mut Scene, parent: NodeId) -> FinishButton {
        let node = scene.add(parent, Content::Box(BoxLook::default()));
        let style = Style { align: Align::Center, gap: (8.0, 0.0), padding: pad(18.0, 9.0), shrink: 0.0, ..flow() };
        scene.set_style(node, style);
        let look = BoxLook { fill: accent_grad(), ..plate(CLEAR, None, RADIUS_UI) };
        scene.set_content(node, Content::Box(look.clone()));
        scene.set_states(node, lit(&look, look.clone(), Some(0.97)));
        scene.set_input(node, pressable(Focus::Stop, false));
        let label = text(scene, node, label("", super::sans(13.0, 600), ON_ACCENT));
        let look = PathLook { stroke: Some((2.6, ON_ACCENT)), ..glyph(CHECK, ON_ACCENT) };
        let icon = scene.add(node, Content::Path(look));
        scene.set_style(icon, Style { size: (Dim::Px(15.0), Dim::Px(15.0)), shrink: 0.0, ..flow() });
        let mut button = FinishButton { node, label, hovered: false };
        button.words(scene);
        button
    }

    // Writes the Finish button's label in the current language.
    fn words(&mut self, scene: &mut Scene) {
        let words = t("setup.action.finish");
        scene.set_access(self.node, Access::new(Role::Button, &words));
        scene.set_content(self.label, Content::Text(label(&words, super::sans(13.0, 600), ON_ACCENT)));
    }

    // Fades the Finish button on hover and tells whether it was pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                let opacity = if self.hovered { 0.9 } else { 1.0 };
                if let Some(scene) = cx.scene() {
                    scene.animate(self.node, &[(Property::Opacity, opacity)], css(HOVER_MS));
                }
            }
            return false;
        }
        activated(cx, self.node, event)
    }
}

// ------------ The Screen ------------
// Over the blurred, darkened wallpaper: the brand and the status line on the left; the title, the blurb, the games
// grid and the finish button on the right. The window controls sit on top, without the bell.

struct Panel {
    title: NodeId,
    blurb: NodeId,
    content: NodeId,
    tiles: Vec<GameTile>,
}

pub struct FirstRunSetup {
    pub node: NodeId,
    glow: NodeId,
    aside: NodeId,
    status: NodeId,
    status_key: Option<bool>,
    status_swap: Option<(u32, String)>,
    right: NodeId,
    stage: NodeId,
    panel: Option<Panel>,
    finish: FinishButton,
    controls: WindowControls,
    picked: Vec<GameId>,
    touched: bool,
    size: (f32, f32),
}

impl FirstRunSetup {
    // Builds the whole setup screen with installed games ticked, or nothing when there is no scene.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<FirstRunSetup> {
        let client = window::client(cx.ui, cx.window);
        let look = super::glass(Recipe::Setup);
        let scene = cx.scene()?;
        let whole = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
        let node = scene.add(parent, Content::Glass(look));
        scene.set_style(node, whole.clone());
        scene.watch_size(node, true);
        let glow = scene.add(node, Content::Box(BoxLook::default()));
        let shade = vec![(0.0, black(0.45)), (0.46, black(0.05)), (1.0, black(0.42))];
        let shade = scene.add(
            node,
            Content::Box(BoxLook { fill: Fill::Linear { angle: 118.0, stops: shade }, ..BoxLook::default() }),
        );
        for layer in [glow, shade] {
            scene.set_style(layer, whole.clone());
            scene.set_input(layer, Input { hit: Hit::None, ..Input::default() });
        }
        let row = scene.add(node, Content::Group);
        scene.set_style(row, Style { direction: Direction::Row, ..whole });
        let aside = scene.add(row, Content::Box(plate(black(0.25), None, 0.0)));
        let brand = scene.add(aside, Content::Group);
        scene.set_style(brand, Style { align: Align::Center, gap: (10.0, 0.0), shrink: 0.0, ..flow() });
        let mark = match assets::source(APP_ICON) {
            Some(source) => Content::Image(ImageLook {
                fit: Fit::Contain,
                radius: Corners::all(RADIUS_UI),
                ..ImageLook::of(source)
            }),
            None => Content::Box(plate(white(0.06), None, RADIUS_UI)),
        };
        let mark = scene.add(brand, mark);
        scene.set_style(mark, Style { size: (Dim::Px(34.0), Dim::Px(34.0)), shrink: 0.0, ..flow() });
        let mut name = label("Peebify", super::sans(15.0, 600), white(1.0));
        name.tracking_em = -0.01;
        text(scene, brand, name);
        let badge = scene.add(
            brand,
            Content::Box(BoxLook { radius: pill(21.0), ..plate(white(0.05), Some((white(0.1), false)), 0.0) }),
        );
        let pushed = Edges { left: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(badge, Style { padding: pad(10.0, 4.0), margin: pushed, shrink: 0.0, ..flow() });
        let mut words = label(&t("setup.badge"), super::sans(10.5, 500), white(0.45));
        (words.upper, words.tracking_em) = (true, 0.08);
        text(scene, badge, words);
        let foot = scene.add(aside, Content::Group);
        let pushed = Edges { top: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(
            foot,
            Style {
                direction: Direction::Column,
                margin: pushed,
                padding: Edges { top: 24.0, ..Edges::all(0.0) },
                ..flow()
            },
        );
        let status = text(scene, foot, Self::status_look(""));
        let right = scene.add(row, Content::Group);
        let stage = scene.add(right, Content::Group);
        let filling = Style { direction: Direction::Column, grow: 1.0, min: (Dim::Auto, Dim::Px(0.0)), ..flow() };
        scene.set_style(stage, filling);
        let footer = scene.add(right, Content::Group);
        let ends = Style { align: Align::Center, justify: Align::End, gap: (16.0, 0.0), shrink: 0.0, ..flow() };
        scene.set_style(footer, Style { padding: Edges { top: 20.0, ..Edges::all(0.0) }, ..ends });
        let finish = FinishButton::plant(scene, footer);
        let controls = WindowControls::plant(cx, node, false);
        let mut setup = FirstRunSetup {
            node,
            glow,
            aside,
            status,
            status_key: None,
            status_swap: None,
            right,
            stage,
            panel: None,
            finish,
            controls,
            picked: Vec::new(),
            touched: false,
            size: (client.w, client.h),
        };
        setup.pick_installed(cx);
        setup.plant_panel(cx);
        setup.restyle(cx);
        setup.refresh(cx, false);
        Some(setup)
    }

    // Redraws the setup screen, ticking newly installed games and following the language.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if changed.meets(chrome_reads()) {
            self.controls.update(cx);
        }
        if changed.meets(Changed::GAMES) {
            self.pick_installed(cx);
        }
        if changed.meets(Changed::LANGUAGE) {
            self.replant(cx);
        }
        self.refresh(cx, true);
    }

    // Handles the status fade, resizes, the window controls, Finish and the game tiles.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Timer(id) if self.status_swap.as_ref().is_some_and(|(timer, _)| timer == id) => {
                if let (Some((_, words)), Some(scene)) = (self.status_swap.take(), cx.scene()) {
                    scene.set_content(self.status, Content::Text(Self::status_look(&words)));
                    scene.animate(self.status, &[(Property::Opacity, 1.0)], fade(STATUS_MS));
                }
                return true;
            }
            Event::Sized { node, rect } if *node == self.node => {
                self.size = (rect.w, rect.h);
                self.restyle(cx);
                return true;
            }
            _ => {}
        }
        if self.controls.event(cx, event) {
            return true;
        }
        if self.finish.event(cx, event) {
            store::finish_setup(cx, &self.picked);
            return true;
        }
        self.tile_event(cx, event)
    }

    // Removes the setup screen and its window controls from the scene.
    pub fn remove(self, cx: &mut Cx) {
        self.controls.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // ------------ Acting ------------

    // Ticks or unticks a pressed game tile, or shows its fallback when its icon fails to load.
    fn tile_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Some(panel) = self.panel.as_mut() else {
            return false;
        };
        if let Event::Image { node, ok: false } = event {
            let Some(tile) = panel.tiles.iter_mut().find(|tile| tile.icon == *node) else {
                return false;
            };
            tile.failed = tile.pictured.clone();
            let wanted = tile.pictured.clone();
            if let Some(scene) = cx.scene() {
                tile.picture(scene, wanted);
            }
            return true;
        }
        let Some(id) = panel.tiles.iter().find(|tile| activated(cx, tile.node, event)).map(|tile| tile.id) else {
            return false;
        };
        self.touched = true;
        match self.picked.iter().position(|picked| *picked == id) {
            Some(at) => {
                self.picked.remove(at);
            }
            None => self.picked.push(id),
        }
        self.refresh(cx, true);
        true
    }

    // Ticks the installed games, unless the user has already changed the picks.
    fn pick_installed(&mut self, cx: &mut Cx) {
        if !self.touched {
            let installed = &cx.stores.games.installed;
            self.picked = GameId::ALL.into_iter().filter(|id| installed.contains(id)).collect();
        }
    }

    // ------------ Drawing ------------

    // Redraws the status line and every game tile's icon, tick and installed mark.
    fn refresh(&mut self, cx: &mut Cx, eased: bool) {
        self.draw_status(cx, eased);
        let installed = cx.stores.games.installed.clone();
        let icons: Vec<Option<Source>> =
            GameId::BASE.iter().map(|id| icon_src_for(*id, &cx.stores.customization.game_icons)).collect();
        let (Some(panel), Some(scene)) = (self.panel.as_mut(), cx.scene()) else {
            return;
        };
        for (tile, source) in panel.tiles.iter_mut().zip(icons) {
            tile.picture(scene, source);
            tile.draw(scene, self.picked.contains(&tile.id), installed.contains(&tile.id));
        }
    }

    // Plants the title, blurb and scrolling grid of game tiles.
    fn plant_panel(&mut self, cx: &mut Cx) {
        let xl = self.size.0 >= XL;
        let columns = columns_for(self.size.0);
        let icons: Vec<Option<Source>> =
            GameId::BASE.iter().map(|id| icon_src_for(*id, &cx.stores.customization.game_icons)).collect();
        let Some(scene) = cx.scene() else {
            return;
        };
        let (title_words, blurb_words) = (t("setup.title.games"), t("setup.blurb.games"));
        let node = scene.add(self.stage, Content::Group);
        scene.set_style(
            node,
            Style { direction: Direction::Column, grow: 1.0, min: (Dim::Auto, Dim::Px(0.0)), ..flow() },
        );
        let title = scene.add(node, title_look(&title_words, xl));
        scene.set_style(title, Style { shrink: 0.0, ..flow() });
        scene.set_access(title, Access::new(Role::Heading(1), &title_words));
        scene.set_access(self.node, Access { modal: true, labelled_by: Some(title), ..Access::new(Role::Dialog, "") });
        let blurb = scene.add(node, blurb_look(&blurb_words, xl));
        let below = Edges { top: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(blurb, Style { margin: below, max: (Dim::Px(620.0), Dim::Auto), shrink: 0.0, ..flow() });
        let scroll = scene.add(node, Content::Scroll(BODY_SCROLL));
        let around = Edges { top: Dim::Px(28.0), bottom: Dim::Px(28.0), ..Edges::all(Dim::Px(0.0)) };
        let filling = Style { direction: Direction::Column, grow: 1.0, min: (Dim::Auto, Dim::Px(0.0)), ..flow() };
        scene.set_style(scroll, Style { margin: around, padding: Edges { right: 4.0, ..Edges::all(0.0) }, ..filling });
        let content = scene.add(scroll, Content::Group);
        scene.set_style(content, Self::grid(columns));
        let tiles = GameId::BASE.iter().zip(icons).map(|(id, source)| GameTile::plant(scene, content, *id, source));
        let tiles = tiles.collect();
        self.panel = Some(Panel { title, blurb, content, tiles });
    }

    // Returns the grid style for the given number of tile columns.
    fn grid(columns: u16) -> Style {
        Style { display: Display::Grid, columns: Columns::Count(columns), gap: (8.0, 8.0), shrink: 0.0, ..flow() }
    }

    // Writes the title, blurb, installed marks and Finish label again in the new language.
    fn replant(&mut self, cx: &mut Cx) {
        let xl = self.size.0 >= XL;
        let (title_words, blurb_words) = (t("setup.title.games"), t("setup.blurb.games"));
        if let (Some(panel), Some(scene)) = (self.panel.as_mut(), cx.scene()) {
            scene.set_content(panel.title, title_look(&title_words, xl));
            scene.set_access(panel.title, Access::new(Role::Heading(1), &title_words));
            scene.set_content(panel.blurb, blurb_look(&blurb_words, xl));
            let installed = t("setup.games.installed");
            for tile in &panel.tiles {
                scene.set_content(
                    tile.installed,
                    Content::Text(label(&installed, super::sans(11.0, 400), INSTALLED)),
                );
            }
            self.finish.words(scene);
        }
        self.status_key = None;
    }

    // Returns the look of the status line text.
    fn status_look(words: &str) -> TextLook {
        let mut look = label(words, super::sans(12.0, 400), white(0.35));
        look.wrap = Some(WRAPS);
        look
    }

    // Updates the status line, fading between texts when the picked state changes.
    fn draw_status(&mut self, cx: &mut Cx, eased: bool) {
        let (words, key) = status_words(self.picked.len());
        if self.status_key == Some(key) {
            match self.status_swap.as_mut() {
                Some((_, pending)) => *pending = words,
                None => {
                    if let Some(scene) = cx.scene() {
                        scene.set_content(self.status, Content::Text(Self::status_look(&words)));
                    }
                }
            }
            return;
        }
        let first = self.status_key.is_none() || !eased;
        self.status_key = Some(key);
        if first {
            if let Some(scene) = cx.scene() {
                scene.set_content(self.status, Content::Text(Self::status_look(&words)));
            }
            return;
        }
        if let Some(scene) = cx.scene() {
            scene.animate(self.status, &[(Property::Opacity, 0.0)], fade(STATUS_MS));
        }
        let timer = cx.timer(Duration::from_millis(u64::from(STATUS_MS)));
        self.status_swap = Some((timer, words));
    }

    // Sizes the side column, glow, padding and games grid to the current window size.
    fn restyle(&mut self, cx: &mut Cx) {
        let (width, height) = self.size;
        let xl = width >= XL;
        let Some(scene) = cx.scene() else {
            return;
        };
        let size = (760.0 / width.max(1.0), 520.0 / height.max(1.0));
        let stops = vec![(0.0, Color { a: 0.1, ..ACCENT_B }), (0.68, Color { a: 0.0, ..ACCENT_B })];
        scene.set_content(
            self.glow,
            Content::Box(BoxLook { fill: Fill::Radial { at: (0.16, 0.1), size, stops }, ..BoxLook::default() }),
        );
        let (aside, (x, y)) = if xl { (328.0, (36.0, 40.0)) } else { (264.0, (28.0, 32.0)) };
        let column = Style {
            direction: Direction::Column,
            size: (Dim::Px(aside), Dim::Auto),
            padding: pad(x, y),
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(self.aside, column);
        let (x, y) = if xl { (64.0, 48.0) } else { (36.0, 32.0) };
        let filling = Style { direction: Direction::Column, grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() };
        scene.set_style(self.right, Style { padding: pad(x, y), ..filling });
        if let Some(panel) = self.panel.as_ref() {
            scene.set_content(panel.title, title_look(&t("setup.title.games"), xl));
            scene.set_content(panel.blurb, blurb_look(&t("setup.blurb.games"), xl));
            scene.set_style(panel.content, Self::grid(columns_for(width)));
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crate::views::store::NotifType;

    use super::*;

    // ------------ Window Controls Tests ------------
    // The drag strip sits between the rail and the pill, or from the left edge to first run's own controls.

    #[test]
    fn the_strip_leaves_the_rail_and_the_controls_out() {
        assert_eq!(strips(1280.0, false), Rect { x: 60.0, y: 0.0, w: 1062.0, h: 32.0 });
        assert_eq!(strips(1280.0, true), Rect { x: 0.0, y: 0.0, w: 1156.0, h: 32.0 });
        assert_eq!(strips(100.0, false).w, 0.0);
        assert_eq!(maximize_props(true).icon.map(|icon| icon.shape), Some(RESTORE));
        assert_eq!(bell_props(0).aria, None);
        assert_eq!(bell_props(3).aria.as_deref(), Some("Notifications, 3 unread"));
    }

    // ------------ Banners Tests ------------
    // The tone colours of Banners.tsx, which changes plant a card's parts again, and the drip's start and end.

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
        assert_eq!(tone_colors(Tone::Amber).1, super::super::WARNING);
        assert_eq!(tone_colors(Tone::Red), (Color { r: 248, g: 113, b: 113, a: 0.14 }, super::super::DANGER_SOFT));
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

    // ------------ Update Banner Tests ------------
    // The countdown's line: counting, paused by a hover or by a dialog, and restarting.

    #[test]
    fn the_countdown_line_says_why_it_waits() {
        assert_eq!(countdown_detail(0, true, true), t("layout.autoRestart.restartingDetail"));
        assert_eq!(countdown_detail(4, true, false), t("layout.autoRestart.pausedHovered"));
        assert_eq!(countdown_detail(4, false, true), t("layout.autoRestart.paused"));
        assert_eq!(countdown_detail(1, false, false), "Restarting to install in 1 second.");
        assert_eq!(countdown_detail(7, false, false), "Restarting to install in 7 seconds.");
    }

    // ------------ Wallpaper Layer Tests ------------
    // The wave's reach and its 1.5 s window, a full wave covering every device pixel at each scale and a scrolled-out
    // banner, the pour's start square, the scrim's stops, failed sources tried again, what the boot reveal waits for.

    #[test]
    fn the_window_is_revealed_once_the_wallpaper_painted_and_setup_is_decided() {
        let reveal = |painted, settled| Reveal { done: false, painted, settled, cap: None, backstop: None };
        assert!(reveal(true, true).due());
        assert!(!reveal(true, false).due() && !reveal(false, true).due());
        assert!(!Reveal { done: true, ..reveal(true, true) }.due());
    }

    #[test]
    fn a_failed_source_is_tried_again_until_it_fails_three_times_in_ten_minutes() {
        let (now, video) = (Instant::now(), MediaSrc::Video(PathBuf::from("C:/cache/wuwa/loop.mp4")));
        let still = MediaSrc::Image(peebify_ui::image::Source::File(PathBuf::from("C:/cache/wuwa/still.webp")));
        let mut failures = Failures::default();
        assert!(!failures.skips(&video));
        assert!(failures.failed(video.clone(), now));
        assert!(failures.skips(&video) && !failures.skips(&still));
        failures.retry(now + RETRY_AFTER);
        assert!(!failures.skips(&video));
        assert!(failures.failed(video.clone(), now + RETRY_AFTER));
        assert!(!failures.failed(video.clone(), now + RETRY_AFTER * 2));
        failures.retry(now + RETRY_AFTER * 3);
        assert!(failures.skips(&video));
        failures.retry(now + RECENT + RETRY_AFTER);
        assert!(!failures.skips(&video));
        failures.retry(now + RECENT * 2);
        assert!(failures.kept.is_empty());
    }

    #[test]
    fn the_wallpaper_waits_to_park_whenever_it_is_not_playing() {
        assert!(!unplayed(false, true, true));
        assert!(unplayed(true, true, true));
        assert!(unplayed(false, false, true));
        assert!(unplayed(false, true, false));
        assert_eq!(PARK_AFTER, Duration::from_secs(60));
    }

    fn boxed(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn the_wave_reaches_the_farthest_corner_and_fades_out_of_reach_after_its_window() {
        let whole = boxed(0.0, 0.0, 1280.0, 720.0);
        let wave = wave_at((30.0, 200.0), Duration::from_millis(100), whole, (1280.0, 720.0), 3);
        let reach = (1250.0f32).hypot(520.0);
        assert_eq!(wave, Some(Wave { x: 30.0, y: 200.0, r: reach, at: 3 }));
        let banner = wave_at((30.0, 200.0), Duration::ZERO, boxed(60.0, 40.0, 500.0, 176.0), (1280.0, 720.0), 3);
        assert_eq!(banner.map(|wave| (wave.x, wave.y, wave.r)), Some((-30.0, 160.0, reach)));
        assert_eq!(wave_at((30.0, 200.0), Duration::from_millis(1600), whole, (1280.0, 720.0), 3), None);
    }

    #[test]
    fn a_wave_still_reaches_every_corner_of_a_banner_scrolled_out_of_the_window() {
        let (point, window) = ((200.0, 600.0), (1280.0, 800.0));
        let scrolled = boxed(420.0, -900.0, 520.0, 176.0);
        let wave = wave_at(point, Duration::ZERO, scrolled, window, 2).unwrap();
        assert_eq!((wave.x, wave.y), (-220.0, 1500.0));
        for (x, y) in [(0.0, 0.0), (scrolled.w, 0.0), (0.0, scrolled.h), (scrolled.w, scrolled.h)] {
            assert!((x - wave.x).hypot(y - wave.y) <= wave.r, "({x}, {y}) is outside {}", wave.r);
        }
        let seen = wave_at(point, Duration::ZERO, boxed(420.0, 100.0, 520.0, 176.0), window, 2);
        assert_eq!(seen.map(|wave| wave.r), Some((1080.0f32).hypot(600.0)));
    }

    #[test]
    fn a_full_wave_covers_every_device_pixel_of_the_window_at_every_scale() {
        for scale in [1.0f32, 1.25, 1.5, 1.75] {
            for (wide, tall) in [(1280.0f32, 800.0f32), (1921.0, 1201.0), (3840.0, 2091.0), (3840.0, 2160.0)] {
                let window = (wide / scale, tall / scale);
                for point in [(30.0, window.1 * 0.6), (30.0, window.1 - 40.0), (window.0 - 30.0, 30.0)] {
                    let wave = wave_at(point, Duration::ZERO, boxed(0.0, 0.0, window.0, window.1), window, 1).unwrap();
                    let (cx, cy, r) = (wave.x * scale, wave.y * scale, wave.r * scale);
                    for (px, py) in [(0.5, 0.5), (wide - 0.5, 0.5), (0.5, tall - 0.5), (wide - 0.5, tall - 0.5)] {
                        let inside = r - (px - cx).hypot(py - cy);
                        assert!(inside > 0.25, "scale {scale}, {wide}x{tall} from {point:?}: ({px}, {py}) {inside}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_scrim_darkens_the_top_a_little_and_the_bottom_more() {
        let Fill::Linear { angle, stops } = scrim() else {
            panic!("the scrim is a linear gradient");
        };
        assert_eq!(
            (angle, stops.iter().map(|(at, color)| (*at, color.a)).collect::<Vec<_>>()),
            (180.0, vec![(0.0, 0.28), (0.3, 0.0), (1.0, 0.45)])
        );
    }

    // ------------ Error Boundary Tests ------------
    // A second try within ten seconds of the first rebuilds the window instead.

    #[test]
    fn a_second_try_within_ten_seconds_reloads() {
        let now = Instant::now();
        assert!(!retried_lately(None, now));
        assert!(retried_lately(Some(now), now + Duration::from_secs(9)));
        assert!(!retried_lately(Some(now), now + Duration::from_secs(10)));
    }

    // ------------ Toast Layer Tests ------------
    // A toast buds from the bell's centre measured from the column's top-right corner, the timings are the web's, and
    // the drawer's fill is the opaque panel.

    #[test]
    fn a_toast_buds_from_the_bells_centre() {
        let bell = Rect { x: 1112.0, y: 15.0, w: 30.0, h: 30.0 };
        assert_eq!(bud_offset(bell, 1280.0), (1127.0 - 1266.0, 30.0 - 56.0));
    }

    #[test]
    fn the_timings_follow_toast_layer_tsx() {
        assert_eq!((TOAST_MS, ERROR_TOAST_MS, MIN_RESUME.as_millis()), (5000, 8000, 700));
        assert_eq!((SLIDE.ms, LEAVE.ms, SLIDE_IN, SLIDE_OUT, BUD_SCALE), (200, 200, 24.0, 48.0, 0.12));
        assert_eq!(LAYOUT_TWEEN.ms, 450);
        assert_eq!(group_style(true).margin.bottom, Dim::Px(8.0));
    }

    #[test]
    fn the_drawer_fill_is_the_opaque_panel_with_no_blur() {
        let Content::Glass(look) = toast_look(true) else {
            panic!("the drawer toast is not a glass look");
        };
        assert_eq!(
            (look.blur, look.tint.a, look.radius, look.shadows),
            (0.0, 0.9, Corners::all(9.0), vec![SHADOW_2XL])
        );
        let Content::Glass(full) = toast_look(false) else {
            panic!("the main toast is not a glass look");
        };
        assert_eq!((full.blur, full.tint.a), (20.0, 0.6));
    }

    // ------------ Notification Panel Tests ------------
    // Read and unread rows, the clear button off with nothing to clear, what counts as focus inside the panel, and a
    // shut panel taken out of the layout.

    fn item(read: bool) -> Notification {
        Notification {
            id: 1,
            kind: NotifType::Error,
            title: String::new(),
            text: String::new(),
            time: 0.0,
            read,
            action: None,
            key: None,
        }
    }

    #[test]
    fn an_unread_row_takes_its_types_tint_and_edge() {
        assert_eq!(row_look(&item(true)), (white(0.03), white(0.05)));
        let colors = notif_icon_colors(NotifType::Error);
        assert_eq!(row_look(&item(false)), (colors.tint, colors.edge));
        assert!(clear_props(true).disabled && clear_props(true).tip == Some(String::new()));
        assert!(!clear_props(false).disabled);
    }

    #[test]
    fn a_shut_panel_is_out_of_the_layout_and_an_open_one_keeps_its_place() {
        let (shut, open) = (panel_style(false), panel_style(true));
        assert_eq!((shut.display, open.display), (Display::None, Display::Flex));
        assert_eq!((open.inset.top, open.inset.right, open.size.0), (Dim::Px(52.0), Dim::Px(8.0), Dim::Px(360.0)));
        assert_eq!((shut.inset, shut.size), (open.inset, open.size));
    }

    #[test]
    fn focus_counts_as_inside_when_its_box_is_within_the_panel() {
        let panel = Rect { x: 900.0, y: 52.0, w: 360.0, h: 600.0 };
        assert!(within(Rect { x: 910.0, y: 60.0, w: 22.0, h: 22.0 }, panel));
        assert!(!within(Rect { x: 1120.0, y: 15.0, w: 30.0, h: 30.0 }, panel));
    }

    // ------------ Sidebar Tests ------------
    // A game's spoken name says whether it runs and has an update, as Sidebar.tsx builds it.

    #[test]
    fn a_games_name_says_it_runs_or_has_an_update() {
        assert_eq!(game_label("Genshin Impact", false, false), "Genshin Impact");
        assert_eq!(game_label("Genshin Impact", true, false), "Genshin Impact, playing now");
        assert_eq!(game_label("Genshin Impact", false, true), "Genshin Impact, update available");
        assert_eq!(game_label("Genshin Impact", true, true), "Genshin Impact, playing now, update available");
        assert_eq!(
            NAV.map(|(view, ..)| view),
            [View::Home, View::Playtime, View::Gallery, View::Downloads, View::Mods, View::Settings]
        );
        assert_eq!((NAV_PILL, GAME_PILL), ((3.0, 22.0, 9.0), (2.0, 18.0, 11.0)));
    }

    // ------------ First Run Setup Tests ------------
    // The games grid's columns by width, the accent tint of a picked tile and the status line.

    #[test]
    fn the_games_grid_has_two_columns_then_three_at_lg_and_four_at_xl() {
        assert_eq!(columns_for(900.0), 2);
        assert_eq!(columns_for(LG), 3);
        assert_eq!(columns_for(1279.0), 3);
        assert_eq!(columns_for(XL), 4);
    }

    #[test]
    fn the_screen_redraws_for_the_games_and_the_window_controls() {
        assert!(first_run_reads().meets(Changed::GAMES) && first_run_reads().meets(Changed::NOTIFICATIONS));
    }

    #[test]
    fn a_picked_tile_takes_the_accent_tint_at_thirteen_percent() {
        let Fill::Linear { angle, stops } = accent_tint() else {
            panic!("the tint is a linear gradient");
        };
        assert_eq!(angle, 135.0);
        assert_eq!(stops.iter().map(|(_, color)| color.a).collect::<Vec<_>>(), [0.13, 0.13]);
    }

    #[test]
    fn the_status_line_counts_the_picked_games() {
        assert_eq!(status_words(0), (t("setup.status.nothingPicked"), false));
        assert_eq!(status_words(2), (tv("setup.status.picked", &[("count", Arg::Number(2.0))]), true));
    }
}
