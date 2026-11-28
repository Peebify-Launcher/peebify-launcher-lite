// ------------ Window Controls ------------
// The bell and the minimise, maximise and close buttons in the top right corner, in one glass pill that never changes
// size, and the transparent strips around them that drag the window. First run draws its own copy without the bell.

use peebify_ui::event::{Access, Event, Role};
use peebify_ui::look::{Align, Border, BoxLook, Content, Corners, Dim, Direction, Edges, Position, Sides, Style};
use peebify_ui::scene::{NodeId, Property};
use peebify_ui::{frame, window, Color, Rect};

use super::toast_layer::pill_look;
use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{IconButton, IconButtonProps, IconLook, Placement};
use crate::views::components::ui::{label, name_of, Icon, Ink};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{BELL, MINUS, SQUARE, X};
use crate::views::lib::ipc::{close_window, minimize_window, toggle_maximize_window};
use crate::views::lib::motion::SPRING_BADGE;
use crate::views::store::ui_store::maximized_changed;
use crate::views::store::Changed;
use crate::views::theme::{self, accent_grad, white, ON_ACCENT, RADIUS_KEY};

const STRIP_HEIGHT: f32 = 32.0;
const BADGE_FROM: f32 = 0.4;
const RESTORE: &[&str] = &[
    "M4 8H14a2 2 0 0 1 2 2V20a2 2 0 0 1 -2 2H4a2 2 0 0 1 -2 -2V10a2 2 0 0 1 2 -2Z",
    "M20 16c1.1 0 2-.9 2-2V4c0-1.1-.9-2-2-2H10c-1.1 0-2 .9-2 2",
];

// Returns the store changes that make the window controls redraw.
pub fn reads() -> Changed {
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
                let text = scene.add(badge, Content::Text(label("", theme::sans(9.0, 500), ON_ACCENT)));
                self.badge = Some((badge, text));
                (badge, text)
            }
        };
        let mut look = label(&unread.to_string(), theme::sans(9.0, 500), ON_ACCENT);
        look.line_height = peebify_ui::text::LineHeight::Times(1.0);
        scene.set_content(text, Content::Text(look));
        scene.set(badge, Property::Scale, BADGE_FROM);
        scene.animate(badge, &[(Property::Scale, 1.0)], SPRING_BADGE);
    }
}

// ------------ Tests ------------
// The drag strip sits between the rail and the pill, or from the left edge to first run's own controls.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strip_leaves_the_rail_and_the_controls_out() {
        assert_eq!(strips(1280.0, false), Rect { x: 60.0, y: 0.0, w: 1062.0, h: 32.0 });
        assert_eq!(strips(1280.0, true), Rect { x: 0.0, y: 0.0, w: 1156.0, h: 32.0 });
        assert_eq!(strips(100.0, false).w, 0.0);
        assert_eq!(maximize_props(true).icon.map(|icon| icon.shape), Some(RESTORE));
        assert_eq!(bell_props(0).aria, None);
        assert_eq!(bell_props(3).aria.as_deref(), Some("Notifications, 3 unread"));
    }
}
