// ------------ Select ------------
// The dropdown used instead of a system one, in the same glass as Quick settings. The panel opens right over its
// button and the list grows out of it (upwards when there is no room below), with arrow keys and type-to-jump.

use std::time::Duration;

use peebify_ui::event::{Access, Action, Event, Focus, Hit, Input, Key, LayerId, Role};
use peebify_ui::layer;
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{self, Axis, Bar, ScrollLook};
use peebify_ui::{focus, window, Rect};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_END, VK_HOME, VK_RETURN, VK_SPACE, VK_UP};

use super::popover_menu::{light, menu_panel, menu_surface, open_pane, plant_highlight, refocus, Across, Along};
use super::popover_menu::{dismissal, Fold, Shut, Spot};
use super::{flow, ink_to, label, name_of, plain_box, plain_text, plant_icon, plate, pressable, Icon, Ink};
use crate::views::app::Cx;
use crate::views::lib::icons::{CHECK, CHEVRON_DOWN};
use crate::views::lib::motion::SPRING_THUMB;
use crate::views::lib::scale_transition::rescaling;
use crate::views::theme::{self, white};

const TYPEAHEAD_MS: u64 = 500;
const ROW_ESTIMATE: f32 = 33.0;
const LIST_MOST: f32 = 320.0;
const LIST_LEAST: f32 = 66.0;
const LIST_PAD: f32 = 12.0;
const WINDOW_MARGIN: f32 = 8.0;
const ROOM_KEPT: f32 = 20.0;
const ROW_INK: Ink = Ink { rest: white(0.85), hover: white(1.0) };
const LIST_SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

// ------------ Where The List Goes ------------
// The panel takes the button's exact place, right edges aligned, and opens downwards when the list fits below.
// It flips up when the list fits above or there is more room there, and never shrinks under 66 px.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ListLayout {
    pub spot: Spot,
    pub flip_up: bool,
    pub row_h: f32,
    pub max_h: f32,
}

// Works out where the list panel sits, whether it flips up, its row height and its tallest height.
pub fn list_layout(button: Rect, window: (f32, f32), count: usize) -> ListLayout {
    let estimated = (count as f32 * ROW_ESTIMATE).min(LIST_MOST) + LIST_PAD;
    let bottom = button.y + button.h;
    let below = window.1 - bottom;
    let fits_below = below >= estimated + WINDOW_MARGIN;
    let fits_above = button.y > estimated + WINDOW_MARGIN;
    let flip_up = !fits_below && (fits_above || button.y > below);
    let available = if flip_up { button.y - WINDOW_MARGIN } else { below - WINDOW_MARGIN };
    let max_h = (available - ROOM_KEPT).min(LIST_MOST).max(LIST_LEAST);
    let x = Across::Right(window.0 - (button.x + button.w));
    let y = if flip_up { Along::Bottom(window.1 - bottom) } else { Along::Top(button.y) };
    ListLayout { spot: Spot { x, y, width: button.w }, flip_up, row_h: button.h - 2.0, max_h }
}

// ------------ Type To Jump ------------
// Letters typed within half a second find the next label they start, and repeating one letter steps through them.
// The search starts at the active row, or the picked one while the list is shut, and wraps.

// Returns the row the typed letters jump to, or nothing when no label starts with them.
pub fn type_ahead(typed: &str, labels: &[&str], from: Option<usize>) -> Option<usize> {
    let first = typed.chars().next()?;
    let cycling = typed.chars().all(|letter| letter == first);
    let needle = if cycling { first.to_string() } else { typed.to_string() };
    let count = labels.len();
    let start = if cycling { from.map_or(0, |at| at + 1) } else { from.unwrap_or(0) };
    (0..count).map(|step| (start + step) % count).find(|at| labels[*at].to_lowercase().starts_with(&needle))
}

// ------------ The Button ------------
// A glass button as wide as the widest option, so it never changes width: every label is laid out unseen beside the
// one shown. It shows the picked label and a chevron, and lights up under the pointer.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SelectProps {
    pub value: String,
    pub options: Vec<(String, String)>,
    pub disabled: bool,
    pub aria: Option<String>,
}

struct Row {
    node: NodeId,
    highlight: NodeId,
    label: NodeId,
}

struct List {
    layer: LayerId,
    glass: NodeId,
    head: NodeId,
    head_highlight: NodeId,
    head_label: NodeId,
    chevron: NodeId,
    fold: Fold,
    scroll: NodeId,
    content: NodeId,
    rows: Vec<Row>,
    client: Rect,
    closing: bool,
}

pub struct Select {
    pub node: NodeId,
    highlight: NodeId,
    sizer: NodeId,
    sizers: Vec<NodeId>,
    shown: NodeId,
    props: SelectProps,
    hot: bool,
    active: usize,
    typed: String,
    timer: Option<u32>,
    list: Option<List>,
}

impl Select {
    // Plants the dropdown button, sized to its widest option, showing the picked label and a chevron.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: SelectProps) -> Select {
        let Some(scene) = cx.scene() else {
            return Select::empty(parent, props);
        };
        let node = scene.add(parent, Content::Glass(menu_surface()));
        let sizer = scene.add(node, Content::Group);
        let shown = scene.add(sizer, plain_text());
        let chevron = plant_icon(scene, node, Icon { shape: CHEVRON_DOWN, size: 15.0, spin: false }, white(0.45));
        let highlight = plant_highlight(scene, node, Edges::all(5.0));
        let style = Style {
            direction: Direction::Row,
            align: Align::Center,
            gap: (8.0, 0.0),
            padding: Edges { top: 9.0, right: 12.0, bottom: 9.0, left: 15.0 },
            ..flow()
        };
        scene.set_style(node, style);
        let padding = Edges { right: 4.0, ..Edges::all(0.0) };
        let column = Direction::Column;
        scene.set_style(sizer, Style { direction: column, padding, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        scene.set_style(shown, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        scene.set_input(chevron, Input { hit: Hit::None, ..Input::default() });
        let mut select = Select { node, highlight, sizer, shown, ..Select::empty(parent, SelectProps::default()) };
        select.dress(scene, props);
        select
    }

    // Returns a select with every node pointing at the given one, used when there is no scene.
    fn empty(node: NodeId, props: SelectProps) -> Select {
        Select {
            node,
            highlight: node,
            sizer: node,
            sizers: Vec::new(),
            shown: node,
            props,
            hot: false,
            active: 0,
            typed: String::new(),
            timer: None,
            list: None,
        }
    }

    // Applies new props, shutting the list when it becomes disabled and rebuilding rows when options change.
    pub fn set(&mut self, cx: &mut Cx, props: SelectProps) {
        if props == self.props {
            return;
        }
        let reworded = props.options != self.props.options || props.value != self.props.value;
        if props.disabled && self.list.is_some() {
            self.drop_list(cx);
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
            if reworded {
                self.relist(scene);
            }
        }
    }

    // Handles an event and returns the newly picked value, if the user picked a different one.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<String> {
        if let Some(list) = self.list.as_mut() {
            let sized = matches!(event, Event::Sized { node, .. } if *node == list.fold.body);
            match list.fold.event(cx, event) {
                Some(false) => {
                    self.drop_list(cx);
                    return None;
                }
                _ if sized => {
                    self.reveal(cx);
                    return None;
                }
                _ => {}
            }
        }
        match event {
            Event::Hover { node, on } => {
                self.hover(cx, *node, *on);
                None
            }
            Event::Click { node, .. } | Event::Access { node, action: Action::Click } => self.clicked(cx, *node),
            Event::Access { node, action: Action::Expand } if *node == self.node => {
                self.open_list(cx);
                None
            }
            Event::Access { node, action: Action::Collapse } if *node == self.node => {
                self.close(cx);
                None
            }
            Event::Key(key) if key.down && self.focused(cx) => self.key(cx, key),
            Event::Char(typed) if self.focused(cx) => {
                self.jump(cx, *typed);
                None
            }
            Event::Timer(id) if self.timer == Some(*id) => {
                (self.typed, self.timer) = (String::new(), None);
                None
            }
            Event::Focus { node, .. } => {
                self.focus_moved(cx, *node);
                None
            }
            Event::Dismiss(layer) => {
                self.dismissed(cx, *layer);
                None
            }
            _ => None,
        }
    }

    // Drops the open list and removes the dropdown from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.drop_list(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Tells whether the list panel is on screen, including while it pours back.
    pub fn list_shown(&self) -> bool {
        self.list.is_some()
    }

    // Returns the index of the option matching the current value, if any.
    fn selected(&self) -> Option<usize> {
        self.props.options.iter().position(|(value, _)| *value == self.props.value)
    }

    // Returns the picked option's label, or the raw value when no option matches it.
    fn label_of(&self) -> String {
        let picked = self.selected().and_then(|at| self.props.options.get(at));
        picked.map_or_else(|| self.props.value.clone(), |(_, text)| text.clone())
    }

    // Tells whether the list is open and not on its way shut.
    fn open(&self) -> bool {
        self.list.as_ref().is_some_and(|list| !list.closing)
    }

    // Tells whether the dropdown button holds the keyboard focus.
    fn focused(&mut self, cx: &mut Cx) -> bool {
        cx.scene().and_then(|scene| focus::focused(scene)) == Some(self.node)
    }

    // Redraws the button from props, rebuilding the hidden width sizers only when the labels change.
    fn dress(&mut self, scene: &mut Scene, props: SelectProps) {
        if props.options.iter().map(|(_, text)| text).ne(self.props.options.iter().map(|(_, text)| text))
            || self.sizers.is_empty() != props.options.is_empty()
        {
            for sizer in self.sizers.drain(..) {
                scene.remove(sizer);
            }
            for (_, text) in &props.options {
                let sizer = scene.insert(self.sizer, 0, Content::Text(label(text, theme::sans(13.0, 500), white(1.0))));
                scene.set_style(sizer, Style { size: (Dim::Auto, Dim::Px(0.0)), ..flow() });
                scene.set_input(sizer, Input { hit: Hit::None, ..Input::default() });
                scene.set_access(sizer, Access { hidden: true, ..Access::new(Role::Label, text) });
                scene.set(sizer, Property::Opacity, 0.0);
                self.sizers.push(sizer);
            }
        }
        self.props = props;
        let mut shown = label(&self.label_of(), theme::sans(13.0, 500), white(1.0));
        shown.trim = Trim::Ellipsis;
        scene.set_content(self.shown, Content::Text(shown));
        let name = name_of(&self.props.aria, "");
        let access = Access { expanded: Some(self.open()), ..Access::new(Role::Combobox, &name) };
        scene.set_input(self.node, pressable(Focus::Stop, self.props.disabled));
        scene.set_access(self.node, access);
        let opacity = match (self.list.is_some(), self.props.disabled) {
            (true, _) => 0.0,
            (false, true) => 0.5,
            (false, false) => 1.0,
        };
        scene.set(self.node, Property::Opacity, opacity);
        if self.props.disabled {
            self.hot = false;
        }
        self.shade_hot(scene);
    }

    // Lights the button and the copied head row while the pointer is over them.
    fn shade_hot(&self, scene: &mut Scene) {
        light(scene, self.highlight, self.hot && !self.props.disabled);
        if let Some(list) = &self.list {
            light(scene, list.head_highlight, self.hot);
        }
    }

    // ------------ Pointer And Keys ------------
    // Shut, the arrows, Enter and Space open the list. Open, the arrows move without wrapping and Enter picks.
    // Focus leaving shuts the list, and a press inside it that leaves no focus gives the focus back.

    // Tracks the pointer over the button or head, and makes a hovered row the active one.
    fn hover(&mut self, cx: &mut Cx, node: NodeId, on: bool) {
        let head = self.list.as_ref().map(|list| list.head);
        if node == self.node || Some(node) == head {
            self.hot = on;
            if let Some(scene) = cx.scene() {
                self.shade_hot(scene);
            }
            return;
        }
        let row = self.list.as_ref().and_then(|list| list.rows.iter().position(|row| row.node == node));
        if let (true, Some(at)) = (on, row) {
            self.active = at;
            if let Some(scene) = cx.scene() {
                self.shade_rows(scene);
            }
        }
    }

    // Toggles the list from the button, shuts it from the head row, and picks a clicked row.
    fn clicked(&mut self, cx: &mut Cx, node: NodeId) -> Option<String> {
        if node == self.node {
            if self.open() {
                self.close(cx);
            } else {
                self.open_list(cx);
            }
            return None;
        }
        let list = self.list.as_ref()?;
        if node == list.head {
            self.close(cx);
            return None;
        }
        let at = list.rows.iter().position(|row| row.node == node)?;
        self.pick(cx, at)
    }

    // Handles arrow, Home, End, Enter and Space keys, opening the list or moving and picking in it.
    fn key(&mut self, cx: &mut Cx, key: &Key) -> Option<String> {
        if key.mods.ctrl || key.mods.alt {
            return None;
        }
        let space = key.vk == VK_SPACE && self.typed.is_empty();
        if !self.open() {
            if matches!(key.vk, VK_DOWN | VK_UP | VK_RETURN) || space {
                self.open_list(cx);
            }
            return None;
        }
        let last = self.props.options.len().saturating_sub(1);
        let to = match key.vk {
            VK_DOWN => (self.active + 1).min(last),
            VK_UP => self.active.saturating_sub(1),
            VK_HOME => 0,
            VK_END => last,
            VK_RETURN => return self.pick(cx, self.active),
            _ if space => return self.pick(cx, self.active),
            _ => return None,
        };
        self.move_to(cx, to);
        None
    }

    // Adds a typed letter to the type-to-jump search and moves to the matching row, opening the list.
    fn jump(&mut self, cx: &mut Cx, typed: char) {
        if typed.is_control() || self.props.options.is_empty() || (typed == ' ' && self.typed.is_empty()) {
            return;
        }
        self.typed.extend(typed.to_lowercase());
        self.timer = Some(cx.timer(Duration::from_millis(TYPEAHEAD_MS)));
        let from = if self.open() { Some(self.active) } else { self.selected() };
        let labels: Vec<&str> = self.props.options.iter().map(|(_, text)| text.as_str()).collect();
        let Some(at) = type_ahead(&self.typed, &labels, from) else {
            return;
        };
        if !self.open() {
            self.open_list(cx);
        }
        self.move_to(cx, at);
    }

    // Shuts the open list when focus goes elsewhere, or takes focus back when it went nowhere.
    fn focus_moved(&mut self, cx: &mut Cx, node: Option<NodeId>) {
        if !self.open() {
            return;
        }
        match node {
            None => refocus(cx, self.node),
            Some(node) if node != self.node => self.close(cx),
            Some(_) => {}
        }
    }

    // Responds to its layer being dismissed, dropping the list at once on a resize or rescale.
    fn dismissed(&mut self, cx: &mut Cx, layer: LayerId) {
        let Some(list) = self.list.as_ref().filter(|list| list.layer == layer) else {
            return;
        };
        let client = window::client(cx.ui, cx.window);
        let resized = (client.w, client.h) != (list.client.w, list.client.h);
        match dismissal(list.closing, resized || rescaling(cx)) {
            Shut::Now => self.drop_list(cx),
            Shut::Slide => self.close(cx),
            Shut::Stay => {}
        }
    }

    // Picks the row at the index, shuts the list and returns the value only if it changed.
    fn pick(&mut self, cx: &mut Cx, at: usize) -> Option<String> {
        let value = self.props.options.get(at)?.0.clone();
        self.close(cx);
        refocus(cx, self.node);
        (value != self.props.value).then_some(value)
    }

    // Makes the row at the index active and scrolls it into view.
    fn move_to(&mut self, cx: &mut Cx, at: usize) {
        self.active = at;
        if let Some(scene) = cx.scene() {
            self.shade_rows(scene);
        }
        self.reveal(cx);
    }

    // Scrolls the list so the active row is visible.
    fn reveal(&mut self, cx: &mut Cx) {
        let Some((scroll, row)) =
            self.list.as_ref().and_then(|list| Some((list.scroll, list.rows.get(self.active)?.node)))
        else {
            return;
        };
        if let Some(scene) = cx.scene() {
            scroll::into_view(scene, scroll, row);
        }
    }

    // ------------ The List ------------
    // Opening covers the button with a panel holding a copy of its row and the list growing out of it.
    // The panel stays until the list has poured back, and a resize or an Interface size change drops it at once.

    // Opens the list panel over the button with the head row and every option, unless disabled.
    fn open_list(&mut self, cx: &mut Cx) {
        if self.props.disabled {
            return;
        }
        self.active = self.selected().unwrap_or(0);
        if self.list.as_ref().is_some_and(|list| list.closing) {
            return self.reopen(cx);
        }
        if self.list.is_some() {
            return;
        }
        let client = window::client(cx.ui, cx.window);
        let Some(button) = cx.scene().and_then(|scene| scene.exact_bounds(self.node)) else {
            return;
        };
        let layout = list_layout(button, (client.w, client.h), self.props.options.len());
        let Some(pane) = open_pane(cx, layout.spot, menu_panel(), Some(self.node)) else {
            return;
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        let name = name_of(&self.props.aria, "");
        scene.set_access(pane.glass, Access::new(Role::ListBox, &name));
        let mut head = None;
        if !layout.flip_up {
            head = Some(plant_head(scene, pane.inner, layout.row_h));
        }
        let fold = Fold::plant(scene, pane.inner);
        let (head, head_highlight, head_label, chevron) =
            head.unwrap_or_else(|| plant_head(scene, pane.inner, layout.row_h));
        let scroll = scene.add(fold.body, Content::Scroll(LIST_SCROLL));
        let content = scene.add(scroll, Content::Group);
        let full = (Dim::Pct(100.0), Dim::Auto);
        let max = (Dim::Auto, Dim::Px(layout.max_h));
        scene.set_style(scroll, Style { direction: Direction::Column, size: full, max, shrink: 0.0, ..flow() });
        let padding = Edges { top: 6.0, right: 0.0, bottom: 6.0, left: 0.0 };
        scene.set_style(content, Style { direction: Direction::Column, padding, size: full, shrink: 0.0, ..flow() });
        scene.set(chevron, Property::Rotation, 180.0);
        scene.set(self.node, Property::Opacity, 0.0);
        let mut list = List {
            layer: pane.layer,
            glass: pane.glass,
            head,
            head_highlight,
            head_label,
            chevron,
            fold,
            scroll,
            content,
            rows: Vec::new(),
            client,
            closing: false,
        };
        for (value, text) in &self.props.options {
            list.rows.push(plant_row(scene, content, text, *value == self.props.value));
        }
        self.list = Some(list);
        self.relabel(scene);
        self.shade_rows(scene);
        self.shade_hot(scene);
        if let Some(list) = self.list.as_mut() {
            scene.set(list.head_highlight, Property::Opacity, if self.hot { 1.0 } else { 0.0 });
            list.fold.go(cx, true);
        }
    }

    // Turns a list that is pouring back around so it opens again.
    fn reopen(&mut self, cx: &mut Cx) {
        let Some(list) = self.list.as_mut() else {
            return;
        };
        list.closing = false;
        list.fold.go(cx, true);
        if let Some(scene) = cx.scene() {
            scene.set_content(list.glass, Content::Glass(menu_panel()));
            scene.animate(list.chevron, &[(Property::Rotation, 180.0)], SPRING_THUMB);
            self.shade_rows(scene);
        }
    }

    // Starts shutting the list, turning the chevron back, while the panel stays until it has poured in.
    fn close(&mut self, cx: &mut Cx) {
        let Some(list) = self.list.as_mut().filter(|list| !list.closing) else {
            return;
        };
        list.closing = true;
        list.fold.go(cx, false);
        if let Some(scene) = cx.scene() {
            scene.set_content(list.glass, Content::Glass(menu_surface()));
            scene.animate(list.chevron, &[(Property::Rotation, 0.0)], SPRING_THUMB);
            let name = name_of(&self.props.aria, "");
            scene.set_access(self.node, Access { expanded: Some(false), ..Access::new(Role::Combobox, &name) });
        }
    }

    // Removes the list panel at once and shows the button again.
    fn drop_list(&mut self, cx: &mut Cx) {
        let Some(mut list) = self.list.take() else {
            return;
        };
        list.fold.stop(cx);
        if let Some(scene) = cx.scene() {
            layer::close_layer(scene, list.layer);
            let props = self.props.clone();
            self.dress(scene, props);
        }
    }

    // Replants the open list's rows after the options or value changed, keeping the active row in range.
    fn relist(&mut self, scene: &mut Scene) {
        let Some(list) = self.list.as_mut() else {
            return;
        };
        for row in list.rows.drain(..) {
            scene.remove(row.node);
        }
        for (value, text) in &self.props.options {
            list.rows.push(plant_row(scene, list.content, text, *value == self.props.value));
        }
        self.active = self.active.min(self.props.options.len().saturating_sub(1));
        self.relabel(scene);
        self.shade_rows(scene);
    }

    // Puts the picked label on the open list's head row.
    fn relabel(&self, scene: &mut Scene) {
        if let Some(list) = &self.list {
            let mut text = label(&self.label_of(), theme::sans(13.0, 500), white(1.0));
            text.trim = Trim::Ellipsis;
            scene.set_content(list.head_label, Content::Text(text));
        }
    }

    // Lights the active row and dims the others.
    fn shade_rows(&self, scene: &mut Scene) {
        let Some(list) = &self.list else {
            return;
        };
        for (at, row) in list.rows.iter().enumerate() {
            light(scene, row.highlight, at == self.active);
            ink_to(scene, row.label, ROW_INK, at == self.active);
        }
    }
}

// Plants the head row that copies the button inside the panel, returning its nodes and chevron.
fn plant_head(scene: &mut Scene, parent: NodeId, height: f32) -> (NodeId, NodeId, NodeId, NodeId) {
    let head = scene.add(parent, plain_box());
    let text = scene.add(head, plain_text());
    let chevron = plant_icon(scene, head, Icon { shape: CHEVRON_DOWN, size: 15.0, spin: false }, white(0.45));
    let highlight = plant_highlight(scene, head, Edges::all(4.0));
    let style = Style {
        direction: Direction::Row,
        align: Align::Center,
        gap: (8.0, 0.0),
        padding: Edges { top: 0.0, right: 11.0, bottom: 0.0, left: 14.0 },
        size: (Dim::Auto, Dim::Px(height.max(0.0))),
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(head, style);
    scene.set_input(head, pressable(Focus::None, false));
    scene.set_access(head, Access { hidden: true, ..Access::new(Role::Button, "") });
    scene.set_style(text, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    scene.set_input(chevron, Input { hit: Hit::None, ..Input::default() });
    (head, highlight, text, chevron)
}

// Plants one option row, with a check mark when it is the picked one.
fn plant_row(scene: &mut Scene, parent: NodeId, text: &str, picked: bool) -> Row {
    let node = scene.add(parent, Content::Box(plate(white(0.0), None, 0.0)));
    let mut look = label(text, theme::sans(13.0, 400), ROW_INK.drawn(true));
    look.trim = Trim::Ellipsis;
    let label = scene.add(node, Content::Text(look));
    let style = Style {
        direction: Direction::Row,
        align: Align::Center,
        justify: Align::Between,
        gap: (8.0, 0.0),
        padding: Edges { top: 7.0, right: 11.0, bottom: 7.0, left: 14.0 },
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(node, style);
    scene.set_input(node, pressable(Focus::None, false));
    scene.set_access(node, Access { selected: Some(picked), ..Access::new(Role::Option, text) });
    scene.set_style(label, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    if picked {
        let check = plant_icon(scene, node, Icon { shape: CHECK, size: 14.0, spin: false }, white(1.0));
        scene.set_input(check, Input { hit: Hit::None, ..Input::default() });
    }
    let highlight = plant_highlight(scene, node, Edges { top: 1.0, right: 4.0, bottom: 1.0, left: 4.0 });
    Row { node, highlight, label }
}

// ------------ Tests ------------
// The list's flip, its height limits and the copied row, and type-to-jump as Select.tsx runs it.

#[cfg(test)]
mod tests {
    use super::*;

    fn button(y: f32) -> Rect {
        Rect { x: 500.0, y, w: 180.0, h: 38.0 }
    }

    #[test]
    fn the_list_opens_over_its_button_and_flips_up_without_room_below() {
        let down = list_layout(button(100.0), (1000.0, 800.0), 4);
        assert_eq!(down.spot, Spot { x: Across::Right(320.0), y: Along::Top(100.0), width: 180.0 });
        assert_eq!((down.flip_up, down.row_h, down.max_h), (false, 36.0, 320.0));
        let up = list_layout(button(700.0), (1000.0, 800.0), 4);
        assert_eq!((up.flip_up, up.spot.y, up.max_h), (true, Along::Bottom(62.0), 320.0));
        let cramped = list_layout(button(100.0), (1000.0, 240.0), 20);
        assert_eq!((cramped.flip_up, cramped.max_h), (false, 74.0));
        let tiny = list_layout(button(30.0), (1000.0, 120.0), 20);
        assert_eq!((tiny.flip_up, tiny.max_h), (false, 66.0));
        let middle = list_layout(button(300.0), (1000.0, 600.0), 20);
        assert!(middle.flip_up);
        assert_eq!(middle.max_h, (300.0f32 - 8.0 - 20.0).min(320.0));
    }

    #[test]
    fn a_letter_jumps_to_the_next_label_it_starts_and_repeating_it_cycles() {
        let labels = ["Apple", "Banana", "Blueberry", "Cherry"];
        assert_eq!(type_ahead("b", &labels, Some(0)), Some(1));
        assert_eq!(type_ahead("b", &labels, Some(1)), Some(2));
        assert_eq!(type_ahead("bb", &labels, Some(2)), Some(1));
        assert_eq!(type_ahead("bl", &labels, Some(1)), Some(2));
        assert_eq!(type_ahead("ba", &labels, Some(2)), Some(1));
        assert_eq!(type_ahead("c", &labels, None), Some(3));
        assert_eq!(type_ahead("a", &labels, None), Some(0));
        assert_eq!(type_ahead("z", &labels, Some(0)), None);
        assert_eq!(type_ahead("", &labels, Some(0)), None);
        assert_eq!(type_ahead("a", &[], None), None);
        assert_eq!(type_ahead("é", &["Été", "école"], Some(0)), Some(1));
    }
}
