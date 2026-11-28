// ------------ Overlay Mod Rows ------------
// The two lists of the drawer's Mods tab, their rows and the drags between them.
// A row's three-dot menu opens as a strip under it and asks before anything that cannot be undone.

// ------------ Mod Rows ------------
// A row in the profile's list has Remove and the switch; one in the installed list has the switch and a 26 px "···"
// button. A row being carried fades.

use std::collections::HashSet;

use peebify_ui::event::{Access, Event, Focus, Input, Phase, Role};
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::text::LineHeight;

use super::{compact, entry_of, group, held, items_for, line, loading_line, query_of, question};
use super::{set_membership, toggle_for, toggle_mod, uninstall, words, Ask, Item, OverlayMods, RowMenu, Switch, Work};
use crate::views::app::Cx;
use crate::views::components::mods::mods_hub_drag::{drag_input, fade_dragged, DragOut, ListKind};
use crate::views::components::mods::mods_hub_row::{by_name, matches, profile_members, shared, tone, Empty};
use crate::views::components::mods::mods_hub_row::{ModSection, RowBody, SectionProps, Tone};
use crate::views::components::ui::controls::{ActionButton, ButtonProps, Toggle, ToggleProps, Variant};
use crate::views::components::ui::panels::{BoxProps, GroupBox};
use crate::views::components::ui::{activated, flow, ink_to, label, pad, plain_box, plate, pressable, Ink};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::ipc_mods::{ModEntry, ModProfile};
use crate::views::theme::{self, black, white};

#[derive(Clone, Debug, PartialEq)]
pub struct StripView {
    pub items: Vec<(String, bool, bool)>,
    pub asking: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RowView {
    pub entry: ModEntry,
    pub toggle: ToggleProps,
    pub locked: bool,
    pub draggable: bool,
    pub dragging: bool,
    pub strip: Option<StripView>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowOut {
    Toggle(bool),
    Remove,
    More,
    Item(usize),
    Close,
    Yes,
}

struct Strip {
    node: NodeId,
    buttons: Vec<(ActionButton, RowOut)>,
}

struct ModRow {
    key: String,
    node: NodeId,
    row: NodeId,
    body: RowBody,
    toggle: Toggle,
    remove: Option<ActionButton>,
    more: Option<(NodeId, NodeId)>,
    strip: Option<Strip>,
    view: Option<RowView>,
    hovered: bool,
}

// Draws a row's three-dot menu button for its open, disabled and hovered state.
fn more_look(scene: &mut Scene, (node, dots): (NodeId, NodeId), open: bool, disabled: bool, hovered: bool, name: &str) {
    let (fill, border) = if open { (white(0.1), white(0.22)) } else { (white(0.04), white(0.1)) };
    let look = plate(fill, Some((border, false)), 7.0);
    let side = (Dim::Px(26.0), Dim::Px(26.0));
    let style = Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() };
    let access = Access {
        expanded: Some(open),
        ..Access::new(Role::Button, &tv("mods.row.more", &[("name", Arg::Text(name.to_string()))]))
    };
    scene.set_content(node, Content::Box(look));
    scene.set_style(node, style);
    scene.set_input(node, Input { disabled: false, inert: disabled, ..pressable(Focus::Stop, disabled) });
    scene.set_access(node, access);
    scene.set(node, Property::Opacity, if disabled { 0.4 } else { 1.0 });
    let ink = if open { Ink::fixed(white(1.0)) } else { Ink { rest: white(0.55), hover: white(0.85) } };
    let mut text = label("\u{b7}\u{b7}\u{b7}", theme::sans(14.0, 400), ink.drawn(hovered));
    text.line_height = LineHeight::Times(1.0);
    scene.set_content(dots, Content::Text(text));
    ink_to(scene, dots, ink, hovered);
}

impl ModRow {
    // Plants a mod row with its body, switch and either Remove or the menu button for its list.
    fn plant(cx: &mut Cx, parent: NodeId, kind: ListKind, view: RowView) -> Option<ModRow> {
        let (node, row) = {
            let scene = cx.scene()?;
            let node = group(scene, parent, Style { direction: Direction::Column, ..flow() });
            let row = group(
                scene,
                node,
                Style { align: Align::Center, gap: (12.0, 0.0), padding: pad(16.0, 10.0), ..flow() },
            );
            (node, row)
        };
        let body = RowBody::compact(cx, row, &view.entry);
        let remove = (kind == ListKind::Profile)
            .then(|| ActionButton::plant(cx, row, compact(t("common.remove"), Variant::Neutral, true)));
        let toggle = Toggle::plant(cx, row, view.toggle.clone());
        let more = match (kind, cx.scene()) {
            (ListKind::Installed, Some(scene)) => {
                let button = scene.add(row, plain_box());
                Some((button, words(scene, button, label("", theme::sans(14.0, 400), white(1.0)))))
            }
            _ => None,
        };
        let key = view.entry.mod_id.clone();
        let mut made = ModRow { key, node, row, body, toggle, remove, more, strip: None, view: None, hovered: false };
        made.set(cx, view);
        Some(made)
    }

    // Redraws the row for a new view, refilling the strip and drag state only when they changed.
    fn set(&mut self, cx: &mut Cx, view: RowView) {
        self.body.set(cx, &view.entry);
        if self.view.as_ref() == Some(&view) {
            return;
        }
        let first = self.view.is_none();
        let was = self.view.take();
        self.toggle.set(cx, view.toggle.clone());
        if let Some(remove) = self.remove.as_mut() {
            remove.set(cx, compact(t("common.remove"), Variant::Neutral, view.locked));
        }
        if was.as_ref().map(|was| &was.strip) != Some(&view.strip) {
            self.fill_strip(cx, view.strip.clone());
        }
        if let Some(scene) = cx.scene() {
            if let Some(more) = self.more {
                more_look(scene, more, view.strip.is_some(), view.locked, self.hovered, &view.entry.name);
            }
            if first || was.as_ref().is_some_and(|was| was.draggable != view.draggable) {
                scene.set_input(self.row, drag_input(view.draggable));
                scene.set_input(self.body.hint.node, drag_input(view.draggable));
            }
            if first || was.as_ref().is_some_and(|was| was.dragging != view.dragging) {
                fade_dragged(scene, self.node, view.dragging);
            }
        }
        self.view = Some(view);
    }

    // Replaces the row's menu strip with its actions, or with the question and Yes and No.
    fn fill_strip(&mut self, cx: &mut Cx, wanted: Option<StripView>) {
        if let Some(old) = self.strip.take() {
            for (button, _) in old.buttons {
                button.remove(cx);
            }
            if let Some(scene) = cx.scene() {
                scene.remove(old.node);
            }
        }
        let Some(view) = wanted else {
            return;
        };
        let Some(node) = cx.scene().map(|scene| {
            let node = scene.add(self.node, Content::Box(plate(black(0.2), None, 0.0)));
            scene.set_style(node, Style { padding: pad(16.0, 8.0), ..line(8.0, true) });
            node
        }) else {
            return;
        };
        let mut buttons = Vec::new();
        let plain = |text: String, out: RowOut| (compact(text, Variant::Neutral, false), out);
        let wanted: Vec<(ButtonProps, RowOut)> = match &view.asking {
            Some(text) => {
                if let Some(scene) = cx.scene() {
                    let mut look = label(text, theme::sans(12.0, 400), white(0.7));
                    look.wrap = Some(100_000.0);
                    let ask = words(scene, node, look);
                    scene.set_style(
                        ask,
                        Style { grow: 1.0, basis: Dim::Px(0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() },
                    );
                }
                vec![
                    (compact(t("common.yes"), Variant::Danger, false), RowOut::Yes),
                    plain(t("common.no"), RowOut::Close),
                ]
            }
            None => {
                let items = view.items.iter().enumerate().map(|(at, (text, danger, disabled))| {
                    let variant = if *danger { Variant::Danger } else { Variant::Neutral };
                    (compact(text.clone(), variant, *disabled), RowOut::Item(at))
                });
                items.collect()
            }
        };
        for (props, out) in wanted {
            buttons.push((ActionButton::plant(cx, node, props), out));
        }
        if view.asking.is_none() {
            let holder = cx.scene().map_or(node, |scene| {
                let margin = Edges { left: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
                group(scene, node, Style { margin, ..flow() })
            });
            buttons.push((
                ActionButton::plant(cx, holder, compact(t("common.close"), Variant::Neutral, false)),
                RowOut::Close,
            ));
        }
        self.strip = Some(Strip { node, buttons });
    }

    // Tells whether a node is the row or its name, the parts a drag may start from.
    fn grabbed(&self, node: NodeId) -> bool {
        node == self.row || node == self.body.hint.node
    }

    // Passes an event to the row's parts and returns what the user asked of the row, if anything.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RowOut> {
        self.body.event(cx, event);
        if let Some(on) = self.toggle.event(cx, event) {
            return Some(RowOut::Toggle(on));
        }
        if self.remove.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            return Some(RowOut::Remove);
        }
        if let Some(strip) = self.strip.as_mut() {
            let picked = strip.buttons.iter_mut().find_map(|(button, out)| button.event(cx, event).map(|_| *out));
            if picked.is_some() {
                return picked;
            }
        }
        let (button, dots) = self.more?;
        if let Event::Hover { node, on } = event {
            if *node == button {
                self.hovered = *on;
                if let (Some(view), Some(scene)) = (self.view.as_ref(), cx.scene()) {
                    more_look(scene, (button, dots), view.strip.is_some(), view.locked, self.hovered, &view.entry.name);
                }
            }
            return None;
        }
        let locked = self.view.as_ref().is_none_or(|view| view.locked);
        (!locked && activated(cx, button, event)).then_some(RowOut::More)
    }

    // Removes the row with its strip and body.
    fn remove(mut self, cx: &mut Cx) {
        self.fill_strip(cx, None);
        self.body.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ The Lists ------------
// Each list shows a loading line, a dashed box when empty, or its rows kept by mod in the new order.
// A press on a row's body or name starts a drag when the panel allows one.

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Loading,
    Empty(String),
    Rows(Vec<RowView>),
}

enum Body {
    Loading(NodeId),
    Empty(Empty, String),
    Rows(GroupBox, Vec<ModRow>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ListOut {
    Row(String, RowOut),
    Grab(String, (f32, f32)),
}

pub struct ModList {
    kind: ListKind,
    pub section: ModSection,
    body: Option<Body>,
}

// Tells whether the list's current body already has the wanted shape and can be kept.
fn same(body: &Body, shape: &Shape) -> bool {
    match (body, shape) {
        (Body::Loading(_), Shape::Loading) | (Body::Rows(..), Shape::Rows(_)) => true,
        (Body::Empty(_, had), Shape::Empty(text)) => had == text,
        _ => false,
    }
}

impl ModList {
    // Plants an empty compact list section with its title.
    pub fn plant(cx: &mut Cx, parent: NodeId, kind: ListKind, title: String) -> ModList {
        let props = SectionProps { title, count: None, tone: Some(Tone::Rest) };
        ModList { kind, section: ModSection::compact(cx, parent, props), body: None }
    }

    // Sets the section and swaps its body when the shape changed, then fills in the rows.
    pub fn update(&mut self, cx: &mut Cx, props: SectionProps, shape: Shape) {
        self.section.set(cx, props);
        if !self.body.as_ref().is_some_and(|body| same(body, &shape)) {
            if let Some(body) = self.body.take() {
                drop_body(cx, body);
            }
            let parent = self.section.node;
            self.body = match &shape {
                Shape::Loading => cx.scene().map(|scene| Body::Loading(loading_line(scene, parent))),
                Shape::Empty(text) => Some(Body::Empty(Empty::compact(cx, parent, text.clone()), text.clone())),
                Shape::Rows(_) => {
                    Some(Body::Rows(GroupBox::plant(cx, parent, BoxProps { compact: true }), Vec::new()))
                }
            };
        }
        if let (Some(Body::Rows(group, rows)), Shape::Rows(wanted)) = (self.body.as_mut(), shape) {
            fill_rows(cx, group.node, self.kind, rows, wanted);
        }
    }

    // Returns a drag start on a row or what a row asked for, or nothing outside the rows.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ListOut> {
        let Some(Body::Rows(_, rows)) = self.body.as_mut() else {
            return None;
        };
        if let Event::Drag { node, phase: Phase::Start, x, y } = event {
            let row = rows.iter().find(|row| row.grabbed(*node))?;
            return Some(ListOut::Grab(row.key.clone(), (*x, *y)));
        }
        let everyone = shared(event);
        let mut picked = None;
        for row in rows.iter_mut() {
            if let Some(out) = row.event(cx, event) {
                picked = Some(ListOut::Row(row.key.clone(), out));
                if !everyone {
                    break;
                }
            }
        }
        picked
    }

    // Removes the list with its body and section.
    pub fn remove(mut self, cx: &mut Cx) {
        if let Some(body) = self.body.take() {
            drop_body(cx, body);
        }
        self.section.remove(cx);
    }
}

// Removes a list body with everything it holds.
fn drop_body(cx: &mut Cx, body: Body) {
    match body {
        Body::Loading(node) => {
            if let Some(scene) = cx.scene() {
                scene.remove(node);
            }
        }
        Body::Empty(empty, _) => empty.remove(cx),
        Body::Rows(group, rows) => {
            for row in rows {
                row.remove(cx);
            }
            group.remove(cx);
        }
    }
}

// Keeps the rows by mod, adds new ones, drops gone ones and reorders only when the order changed.
fn fill_rows(cx: &mut Cx, group: NodeId, kind: ListKind, rows: &mut Vec<ModRow>, wanted: Vec<RowView>) {
    let mut old = std::mem::take(rows);
    let before: Vec<String> = old.iter().map(|row| row.key.clone()).collect();
    let mut kept = Vec::with_capacity(wanted.len());
    for view in wanted {
        match old.iter().position(|row| row.key == view.entry.mod_id) {
            Some(at) => {
                let mut row = old.remove(at);
                row.set(cx, view);
                kept.push(row);
            }
            None => kept.extend(ModRow::plant(cx, group, kind, view)),
        }
    }
    for row in old {
        row.remove(cx);
    }
    let moved = !before.iter().map(String::as_str).eq(kept.iter().map(|row| row.key.as_str()));
    if let (true, Some(scene)) = (moved, cx.scene()) {
        for (at, row) in kept.iter().enumerate() {
            scene.reorder(row.node, at);
        }
    }
    *rows = kept;
}

// ------------ Filling The Lists ------------
// The profile's mods and every installed one, by name and narrowed by the filter, with what each row's switch
// does, whether it can be dragged, and the open menu's strip; then the drags between them and what a row asks for.

pub(super) struct Lists<'a> {
    pub(super) listed: &'a [ModEntry],
    pub(super) loaded: bool,
    pub(super) profiles_loaded: bool,
    pub(super) active: &'a str,
    pub(super) profile: Option<&'a ModProfile>,
}

impl OverlayMods {
    // Fills both lists, filtered and by name, with each row's switch, drag state and open menu strip.
    pub(super) fn dress_lists(&mut self, cx: &mut Cx, lists: &Lists, locked: bool, toggling: &HashSet<String>) {
        let query = query_of(&self.search);
        let installed = by_name(lists.listed);
        let members = profile_members(lists.listed, lists.profile, &query);
        let visible: Vec<&ModEntry> = installed.iter().filter(|entry| matches(entry, &query)).collect();
        let dragged = self.drag.dragging().map(|(key, from)| (key.to_string(), from));
        let over = self.drag.over();
        let tone_of = |armed: ListKind| tone(dragged.as_ref().is_some_and(|(_, from)| *from == armed), over);
        let open = self.menu.clone();
        let strip = match open.as_ref().and_then(|menu| installed.iter().find(|entry| entry.mod_id == menu.key)) {
            Some(entry) => {
                let items = items_for(entry, lists.profile, &members.in_profile);
                let asking = open.as_ref().and_then(|menu| menu.ask).map(question);
                let buttons = items.iter().map(|item| {
                    let danger = item.ask().is_some();
                    (item.label(), danger, !danger && locked)
                });
                Some(StripView { items: buttons.collect(), asking })
            }
            None => None,
        };
        let view = |entry: &ModEntry, kind: ListKind| {
            let (_, toggle) = toggle_for(entry, lists.profile, lists.active, locked, toggling, &members.in_profile);
            let joined = members.in_profile.contains(&entry.mod_id);
            RowView {
                entry: entry.clone(),
                toggle,
                locked,
                draggable: lists.profile.is_some() && (kind == ListKind::Profile || !joined),
                dragging: dragged.as_ref().is_some_and(|(key, _)| *key == entry.mod_id),
                strip: strip.clone().filter(|_| {
                    kind == ListKind::Installed && open.as_ref().is_some_and(|menu| menu.key == entry.mod_id)
                }),
            }
        };
        let ready = lists.loaded && lists.profiles_loaded;
        let profile_shape = match lists.profile {
            _ if !ready => Shape::Loading,
            None => Shape::Empty(t("overlay.mods.pickProfile")),
            Some(_) if members.members.is_empty() => Shape::Empty(t("overlay.mods.profileEmpty")),
            Some(_) if members.shown.is_empty() => Shape::Empty(t("overlay.mods.noMatch")),
            Some(_) => Shape::Rows(members.shown.iter().map(|entry| view(entry, ListKind::Profile)).collect()),
        };
        let profile_count = (lists.loaded && lists.profile.is_some()).then_some(members.members.len());
        let title = t("mods.list.inProfile.title");
        let props = SectionProps { title, count: profile_count, tone: Some(tone_of(ListKind::Installed)) };
        self.in_profile.update(cx, props, profile_shape);
        let installed_shape = if !lists.loaded {
            Shape::Loading
        } else if installed.is_empty() {
            Shape::Empty(t("overlay.mods.noneInstalled"))
        } else if visible.is_empty() {
            Shape::Empty(t("overlay.mods.noMatch"))
        } else {
            Shape::Rows(visible.iter().map(|entry| view(entry, ListKind::Installed)).collect())
        };
        let count = lists.loaded.then_some(installed.len());
        let props =
            SectionProps { title: t("mods.list.installed.title"), count, tone: Some(tone_of(ListKind::Profile)) };
        self.installed.update(cx, props, installed_shape);
        let carried = dragged.and_then(|(key, _)| installed.into_iter().find(|entry| entry.mod_id == key));
        self.drag.refresh(cx, carried.as_ref());
    }

    // Runs a row drag and moves the mod into or out of the profile when it is dropped.
    pub(super) fn drag_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.drag.ghost_event(cx, event) {
            return true;
        }
        if !matches!(event, Event::Drag { .. } | Event::Key(_)) {
            return false;
        }
        let Some(key) = self.drag.pressed().map(str::to_string) else {
            return false;
        };
        let (profile_node, installed_node) = (self.in_profile.section.node, self.installed.section.node);
        let targets =
            cx.scene().map_or((None, None), |scene| (scene.bounds(profile_node), scene.bounds(installed_node)));
        let entry = entry_of(cx, &key);
        let was = self.drag.dragging().is_some();
        let Some(out) = self.drag.event(cx, event, targets, entry.as_ref()) else {
            return matches!(event, Event::Drag { .. });
        };
        if !was && self.drag.dragging().is_some() {
            self.menu = None;
        }
        if let (DragOut::Dropped { from }, Some(entry), Some(profile)) = (out, entry, self.profile(cx)) {
            set_membership(cx, self.props.game, &profile.id, &entry.mod_id, from == ListKind::Installed);
        }
        self.redraw(cx);
        true
    }

    // Acts on what a row asked for: starting a drag, switching, removing, or a menu action.
    pub(super) fn lists_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let from_profile = self.in_profile.event(cx, event).map(|out| (out, ListKind::Profile));
        let from_installed = self.installed.event(cx, event).map(|out| (out, ListKind::Installed));
        let Some((out, from)) = from_profile.or(from_installed) else {
            return false;
        };
        let (id, profile) = (self.props.game, self.profile(cx));
        let in_profile: HashSet<String> =
            profile.as_ref().map(|p| p.mod_ids.iter().cloned().collect()).unwrap_or_default();
        let locked = {
            let busy = cx.ui.slot::<Work>().busy;
            let loaded = cx.stores.mods.loaded_game.as_deref() == Some(id.as_str());
            held(
                busy,
                cx.stores.profiles.applying.is_some(),
                loaded,
                cx.stores.profiles.loaded_game.as_deref() == Some(id.as_str()),
            )
        };
        let (key, out) = match out {
            ListOut::Grab(key, at) => {
                if !locked && profile.is_some() && !(from == ListKind::Installed && in_profile.contains(&key)) {
                    self.drag.start(&key, from, at);
                }
                return true;
            }
            ListOut::Row(key, out) => (key, out),
        };
        let Some(entry) = entry_of(cx, &key) else {
            return true;
        };
        let profile_id = profile.as_ref().map(|p| p.id.clone()).unwrap_or_default();
        let joined = in_profile.contains(&entry.mod_id);
        match out {
            RowOut::Toggle(on) => {
                let active = cx.stores.profiles.active_id.clone();
                let toggling = cx.ui.slot::<Work>().toggling.clone();
                match toggle_for(&entry, profile.as_ref(), &active, locked, &toggling, &in_profile).0 {
                    Switch::Enable => toggle_mod(cx, id, &entry, on),
                    Switch::Include => set_membership(cx, id, &profile_id, &entry.mod_id, on),
                }
            }
            RowOut::Remove => set_membership(cx, id, &profile_id, &entry.mod_id, false),
            RowOut::More => {
                let open = self.menu.as_ref().is_some_and(|menu| menu.key == key);
                self.menu = (!open).then_some(RowMenu { key, ask: None });
            }
            RowOut::Item(at) => {
                let item = items_for(&entry, profile.as_ref(), &in_profile).into_iter().nth(at);
                self.menu = item.as_ref().and_then(Item::ask).map(|ask| RowMenu { key, ask: Some(ask) });
                if item.as_ref().is_some_and(|item| matches!(item, Item::Membership { .. })) {
                    set_membership(cx, id, &profile_id, &entry.mod_id, !joined);
                }
            }
            RowOut::Close => self.menu = None,
            RowOut::Yes => match self.menu.take().and_then(|menu| menu.ask) {
                Some(Ask::Uninstall) => uninstall(cx, id, &entry),
                None => {}
            },
        }
        self.redraw(cx);
        true
    }
}
