// ------------ Toast Layer ------------
// Short messages under the window controls, errors first: each buds from the bell and slides off when its time is up.
// The drawer's toasts sit over the game, where nothing can be blurred, so they take the opaque panel fill.

use std::time::{Duration, Instant};

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Live, Role};
use peebify_ui::glass::GlassLook;
use peebify_ui::look::{Align, Content, Corners, Dim, Direction, Edges, Position, Shadow, Style};
use peebify_ui::motion::Timed;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Motion;
use peebify_ui::{motion, window, Rect};

use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{IconButton, IconButtonProps, IconLook, Placement};
use crate::views::components::ui::{activated, flow, label, lit, plain_box, plant_icon, plate, pressable, Icon, Ink};
use crate::views::lib::i18n::t;
use crate::views::lib::icons::X;
use crate::views::lib::motion::{fade, EASE_IN, EASE_OUT, LAYOUT_TWEEN, SPRING_DRIP};
use crate::views::store::notifications_store::{notif_icon, notif_icon_colors, NotifAction, NotifType, Notification};
use crate::views::store::Changed;
use crate::views::theme::{
    self, white, Recipe, LEADING_SNUG, LEADING_TIGHT, RADIUS_SMALL, RADIUS_UI, SHADOW_2XL,
};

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
    scene.add(button, Content::Text(label(&action.label, theme::sans(12.0, 500), white(1.0))));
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
    let mut title = label(&item.title, theme::sans(13.0, 500), white(1.0));
    (title.line_height, title.wrap) = (LEADING_TIGHT, Some(WRAPS));
    scene.add(parent, Content::Text(title));
    let mut text = label(&item.text, theme::sans(12.0, 400), white(0.65));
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
    Content::Glass(GlassLook { radius: Corners::all(RADIUS_UI), shadows, ..theme::glass(recipe) })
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
pub fn reads() -> Changed {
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

// ------------ Tests ------------
// A toast buds from the bell's centre measured from the column's top-right corner, the timings are the web's, and the
// drawer's fill is the opaque panel.

#[cfg(test)]
mod tests {
    use super::*;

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
}
