// ------------ Notification Panel ------------
// The panel sliding in under the bell with recent notifications, closing on Escape or a press outside the controls.
// Once slid out it leaves the layout entirely, so nothing of it can show or take a press.

use std::time::Duration;

use peebify_ui::event::{Access, Event, Hit, Input, LayerId, Role};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{Align, Clip, Content, Corners, Dim, Direction, Display, Edges, Position, Style};
use peebify_ui::scene::{NodeId, Property};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::spring::Motion;
use peebify_ui::{focus, Rect};

use super::toast_layer::{dismiss_props, glass_look, plant_action, plant_tile, words};
use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{IconButton, IconButtonProps};
use crate::views::components::ui::{activated, flow, label, plate, Icon};
use crate::views::lib::format::fmt_rel_time;
use crate::views::lib::hooks::{self, unwatch_now, watch_now};
use crate::views::lib::i18n::t;
use crate::views::lib::icons::{TRASH_2, X};
use crate::views::lib::motion::PANEL_SLIDE;
use crate::views::store::notifications_store::{notif_icon_colors, NotifAction, Notification};
use crate::views::store::Changed;
use crate::views::theme::{self, white, RADIUS_UI, Z_PANEL};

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
pub fn reads() -> Changed {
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
fn close_props() -> IconButtonProps {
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
                    .add(header, Content::Text(label(&t("common.notifications"), theme::sans(15.0, 600), white(1.0))));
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
        let close = IconButton::plant(cx, header, close_props());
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
        self.close.set(cx, close_props());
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
            scene.set_content(*title, Content::Text(label(&words, theme::sans(15.0, 600), white(1.0))));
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
        let now = hooks::now(cx.ui);
        if items.is_empty() {
            if let Some(scene) = cx.scene() {
                let mut look = label(&t("layout.notifications.empty"), theme::sans(13.0, 400), white(0.45));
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
                .add(middle, Content::Text(label(&fmt_rel_time(item.time, now), theme::sans(11.0, 400), white(0.55))));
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
        let now = hooks::now(cx.ui);
        let Some(scene) = cx.scene() else {
            return;
        };
        for row in &self.rows {
            let text = label(&fmt_rel_time(row.time, now), theme::sans(11.0, 400), white(0.55));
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

// ------------ Tests ------------
// Read and unread rows, the clear button off with nothing to clear, what counts as focus inside the panel, and a shut
// panel taken out of the layout.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::store::notifications_store::NotifType;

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
}
