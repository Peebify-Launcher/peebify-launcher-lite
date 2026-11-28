// ------------ Mods Library Lists ------------
// The mod lists inside the Library: the mods in the chosen profile and every mod installed. Has search and sorting,
// and mods can be dragged between the two.

use std::collections::{HashMap, HashSet};

use peebify_ui::event::{Access, Event, Phase, Role};
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Style};
use peebify_ui::scene::{NodeId, Scene};

use super::mod_progress_row::ModProgressRow;
use super::mods_hub_drag::{drag_input, fade_dragged, held_input, DragOut, ListKind, ModDrag};
use super::mods_hub_row::{
    matches, name_order, profile_members, row_style, shared, tone, Badge, Empty, EmptyProps, ModSection, RowBody,
    SectionProps, SquareButton, SquareProps,
};
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps, Toggle, ToggleProps, Variant};
use crate::views::components::ui::panels::{pulse, BoxProps, GroupBox};
use crate::views::components::ui::popover_menu::{MenuItem, MenuOut, MenuProps, PopoverMenu};
use crate::views::components::ui::search_field::{SearchField, SearchOut, SearchProps};
use crate::views::components::ui::select::{Select, SelectProps};
use crate::views::components::ui::{flow, plate, Icon};
use crate::views::data::games::{game, GameId};
use crate::views::lib::gamebanana::ModUpdate;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{
    ALERT_TRIANGLE, ARROW_UP_CIRCLE, LAYERS, LIST_MINUS, LIST_PLUS, LOADER_2, MORE_HORIZONTAL, PUZZLE, SEARCH, TRASH_2,
};
use crate::views::lib::ipc_mods::{ModEntry, ModProfile};
use crate::views::theme::{white, RADIUS_UI};

// ------------ Sorting ------------
// By name, newest first (mods with no install time last, by name), or largest first.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SortKey {
    #[default]
    Name,
    Newest,
    Largest,
}

const SORTS: [(SortKey, &str, &str); 3] = [
    (SortKey::Name, "name", "mods.list.sort.name"),
    (SortKey::Newest, "newest", "mods.list.sort.newest"),
    (SortKey::Largest, "largest", "mods.list.sort.largest"),
];

// Returns the mods sorted by name, newest first with undated ones last, or largest first.
fn sort_mods(list: &[ModEntry], sort: SortKey) -> Vec<ModEntry> {
    let mut sorted = list.to_vec();
    match sort {
        SortKey::Name => sorted.sort_by(|a, b| name_order(&a.name, &b.name)),
        SortKey::Newest => sorted.sort_by(|a, b| {
            let (at, bt) = (a.installed_at.as_deref().unwrap_or(""), b.installed_at.as_deref().unwrap_or(""));
            match (at.is_empty(), bt.is_empty()) {
                (true, true) => name_order(&a.name, &b.name),
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                (false, false) => bt.cmp(at),
            }
        }),
        SortKey::Largest => sorted.sort_by(|a, b| b.size_bytes.unwrap_or(0.0).total_cmp(&a.size_bytes.unwrap_or(0.0))),
    }
    sorted
}

// ------------ Skeleton ------------
// Placeholder rows that pulse while the mods load.

pub(super) struct Skeleton {
    pub node: NodeId,
}

impl Skeleton {
    // Plants the given number of pulsing placeholder rows.
    pub fn plant(cx: &mut Cx, parent: NodeId, rows: usize) -> Skeleton {
        let Some(scene) = cx.scene() else {
            return Skeleton { node: parent };
        };
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { direction: Direction::Column, gap: (0.0, 8.0), ..flow() });
        scene.set_access(node, Access::new(Role::Status, &t("mods.list.loading")));
        for _ in 0..rows {
            let row = scene.add(node, Content::Box(plate(white(0.04), Some((white(0.08), false)), RADIUS_UI)));
            scene.set_style(row, Style { size: (Dim::Auto, Dim::Px(58.0)), ..flow() });
        }
        pulse(scene, node);
        Skeleton { node }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Row Rules ------------
// With no profile picked, or the active one, the switch turns a mod on and off, else it moves it in or out.
// The menu offers the profile move, Show in Browse for GameBanana mods and Uninstall.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Switch {
    Enable,
    Include,
}

// Returns what a row's switch does and its props, on and off or in and out of the shown profile.
fn toggle_for(
    entry: &ModEntry,
    profile: Option<&ModProfile>,
    profile_is_active: bool,
    busy: bool,
    toggling: &HashSet<String>,
    in_profile: &HashSet<String>,
) -> (Switch, ToggleProps) {
    match profile.filter(|_| !profile_is_active) {
        None => {
            let aria = tv("mods.list.toggleEnable", &[("name", Arg::Text(entry.name.clone()))]);
            let disabled = busy || toggling.contains(&entry.mod_id);
            (Switch::Enable, ToggleProps { checked: entry.enabled, disabled, aria: Some(aria), compact: false })
        }
        Some(profile) => {
            let vars = [("name", Arg::Text(entry.name.clone())), ("profile", Arg::Text(profile.name.clone()))];
            let aria = tv("mods.list.toggleInclude", &vars);
            let checked = in_profile.contains(&entry.mod_id);
            (Switch::Include, ToggleProps { checked, disabled: busy, aria: Some(aria), compact: false })
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum RowAction {
    RemoveFromProfile,
    AddToProfile(String),
    ShowInBrowse,
    Uninstall,
}

// Returns a row's menu actions: the profile move when allowed, Show in Browse and Uninstall.
fn menu_for(
    entry: &ModEntry,
    in_profile_list: bool,
    profile: Option<&ModProfile>,
    busy: bool,
    in_profile: &HashSet<String>,
    gamebanana: bool,
) -> Vec<RowAction> {
    let mut menu = Vec::new();
    if let Some(profile) = profile.filter(|_| !busy) {
        if in_profile_list || in_profile.contains(&entry.mod_id) {
            menu.push(RowAction::RemoveFromProfile);
        } else {
            menu.push(RowAction::AddToProfile(profile.name.clone()));
        }
    }
    if gamebanana && entry.source.gb_mod_id.is_some() {
        menu.push(RowAction::ShowInBrowse);
    }
    menu.push(RowAction::Uninstall);
    menu
}

// Returns the menu item for a row action, with Uninstall in red.
fn menu_item(action: &RowAction) -> MenuItem {
    let (text, shape, danger) = match action {
        RowAction::RemoveFromProfile => (t("mods.row.removeFromProfile"), LIST_MINUS, false),
        RowAction::AddToProfile(name) => {
            (tv("mods.row.addTo", &[("profile", Arg::Text(name.clone()))]), LIST_PLUS, false)
        }
        RowAction::ShowInBrowse => (t("mods.row.showInBrowse"), SEARCH, false),
        RowAction::Uninstall => (t("common.uninstall"), TRASH_2, true),
    };
    MenuItem { label: text, icon: Some(Icon { shape, size: 14.0, spin: false }), danger, disabled: false }
}

// ------------ Mod Rows ------------
// Each row shows the mod and an on/off switch, plus an Update badge and button and a menu with things like Remove
// from profile and Uninstall. A draggable row takes the grab cursor and fades while it is carried.

#[derive(Clone, Debug, PartialEq)]
struct RowProps {
    entry: ModEntry,
    update: Option<ModUpdate>,
    updating: bool,
    any_updating: bool,
    draggable: bool,
    dragging: bool,
    busy: bool,
    switch: Switch,
    toggle: ToggleProps,
    menu_open: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowOut {
    Toggle(bool),
    Update,
    Menu,
}

// Returns the row's Update button props, spinning while this mod updates.
fn update_props(props: &RowProps) -> ButtonProps {
    let (shape, spin, text) = if props.updating {
        (LOADER_2, true, t("common.updating"))
    } else {
        (ARROW_UP_CIRCLE, false, t("common.update"))
    };
    ButtonProps {
        label: text,
        variant: Variant::Accent,
        icon: Some(Icon { shape, size: 14.0, spin }),
        disabled: props.updating || props.busy || props.any_updating,
        ..ButtonProps::default()
    }
}

// Returns the props of the row's more button, marked expanded while its menu is open.
fn more_props(props: &RowProps) -> SquareProps {
    SquareProps {
        label: tv("mods.row.more", &[("name", Arg::Text(props.entry.name.clone()))]),
        icon: MORE_HORIZONTAL,
        size: 15.0,
        tip: None,
        disabled: false,
        danger: false,
        expanded: Some(props.menu_open),
    }
}

struct ModRow {
    node: NodeId,
    key: String,
    body: RowBody,
    badge: Option<Badge>,
    update: Option<ActionButton>,
    toggle: Toggle,
    menu: SquareButton,
    props: RowProps,
}

impl ModRow {
    // Plants a mod row with its body, switch and more button.
    fn plant(cx: &mut Cx, parent: NodeId, props: RowProps) -> ModRow {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, row_style());
                node
            }
            None => parent,
        };
        let body = RowBody::plant(cx, node, &props.entry);
        let toggle = Toggle::plant(cx, node, props.toggle.clone());
        let menu = SquareButton::plant(cx, node, more_props(&props));
        let key = props.entry.mod_id.clone();
        let mut row = ModRow { node, key, body, badge: None, update: None, toggle, menu, props: props.clone() };
        row.dress(cx, props, true);
        row
    }

    // Updates the row when its props changed, otherwise only refreshes its body.
    fn set(&mut self, cx: &mut Cx, props: RowProps) {
        if props == self.props {
            self.body.set(cx, &props.entry);
            return;
        }
        self.dress(cx, props, false);
    }

    // Redraws the row's update badge and button, switch, menu button and drag state.
    fn dress(&mut self, cx: &mut Cx, props: RowProps, first: bool) {
        self.body.set(cx, &props.entry);
        match (&props.update, self.badge.as_mut()) {
            (Some(update), Some(badge)) => badge.set(cx, update),
            (Some(update), None) => self.badge = Some(Badge::plant(cx, self.body.line, update)),
            (None, _) => {
                if let Some(badge) = self.badge.take() {
                    badge.hint.remove(cx);
                }
            }
        }
        match (props.update.is_some(), self.update.as_mut()) {
            (true, Some(button)) => button.set(cx, update_props(&props)),
            (true, None) => {
                let button = ActionButton::plant(cx, self.node, update_props(&props));
                if let Some(scene) = cx.scene() {
                    scene.reorder(button.node, 2);
                }
                self.update = Some(button);
            }
            (false, _) => {
                if let Some(button) = self.update.take() {
                    button.remove(cx);
                }
            }
        }
        self.toggle.set(cx, props.toggle.clone());
        self.menu.set(cx, more_props(&props));
        if let Some(scene) = cx.scene() {
            if first || props.draggable != self.props.draggable {
                scene.set_input(self.node, drag_input(props.draggable));
                scene.set_input(self.body.hint.node, drag_input(props.draggable));
            }
            if first || props.dragging != self.props.dragging {
                fade_dragged(scene, self.node, props.dragging);
            }
        }
        self.props = props;
    }

    // Tells whether a node is the row or its name, the parts a drag can grab.
    fn grabbed(&self, node: NodeId) -> bool {
        node == self.node || node == self.body.hint.node
    }

    // Shows the closed hand on a draggable row while the pointer holds it.
    fn hold(&self, scene: &mut Scene, held: bool) {
        if self.props.draggable {
            scene.set_input(self.node, held_input(held));
            scene.set_input(self.body.hint.node, held_input(held));
        }
    }

    // Returns the row's Update, switch or menu press, if any.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RowOut> {
        self.body.event(cx, event);
        if let Some(badge) = self.badge.as_mut() {
            badge.hint.event(cx, event);
        }
        if self.update.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            return Some(RowOut::Update);
        }
        if let Some(on) = self.toggle.event(cx, event) {
            return Some(RowOut::Toggle(on));
        }
        self.menu.event(cx, event).map(|_| RowOut::Menu)
    }

    // Removes the row and its badge, menu button and body from the scene.
    fn remove(self, cx: &mut Cx) {
        if let Some(badge) = self.badge {
            badge.hint.remove(cx);
        }
        self.menu.remove(cx);
        self.body.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Sections ------------
// Each list is a section that shows a pulse while loading, an empty state, or its rows in a box. Rows are kept by
// mod and moved into the new order.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EmptyAction {
    Retry,
    Browse,
}

#[derive(Clone, Debug, PartialEq)]
enum Shape {
    Loading(usize),
    Empty(EmptyProps, Option<EmptyAction>),
    Rows(Vec<RowProps>),
}

enum Body {
    Loading(Skeleton, usize),
    Empty(Empty, Option<EmptyAction>),
    Rows(GroupBox, Vec<ModRow>),
}

enum SectionOut {
    Empty(EmptyAction),
    Row(String, RowOut),
    Grab(String, (f32, f32)),
}

struct Section {
    section: ModSection,
    body: Option<Body>,
}

// Tells whether the planted body already fits the wanted shape.
fn same_body(body: &Body, shape: &Shape) -> bool {
    match (body, shape) {
        (Body::Loading(_, had), Shape::Loading(rows)) => had == rows,
        (Body::Empty(_, had), Shape::Empty(_, action)) => had == action,
        (Body::Rows(..), Shape::Rows(_)) => true,
        _ => false,
    }
}

impl Section {
    // Plants a list section with its title.
    fn plant(cx: &mut Cx, parent: NodeId, title: String) -> Section {
        let section = ModSection::plant(cx, parent, SectionProps { title, count: None, tone: None });
        Section { section, body: None }
    }

    // Updates the section's title and count, replanting its body when the shape changed.
    fn update(&mut self, cx: &mut Cx, props: SectionProps, shape: Shape) {
        self.section.set(cx, props);
        if !self.body.as_ref().is_some_and(|body| same_body(body, &shape)) {
            if let Some(body) = self.body.take() {
                drop_body(cx, body);
            }
            let parent = self.section.node;
            self.body = Some(match &shape {
                Shape::Loading(rows) => Body::Loading(Skeleton::plant(cx, parent, *rows), *rows),
                Shape::Empty(props, action) => Body::Empty(Empty::plant(cx, parent, props.clone()), *action),
                Shape::Rows(_) => Body::Rows(GroupBox::plant(cx, parent, BoxProps::default()), Vec::new()),
            });
        }
        match (self.body.as_mut(), shape) {
            (Some(Body::Empty(empty, _)), Shape::Empty(props, _)) => empty.set(cx, props),
            (Some(Body::Rows(group, rows)), Shape::Rows(wanted)) => fill_rows(cx, group.node, rows, wanted),
            _ => {}
        }
    }

    // Returns the section's rows, none while it shows a pulse or a message.
    fn rows(&self) -> &[ModRow] {
        match &self.body {
            Some(Body::Rows(_, rows)) => rows,
            _ => &[],
        }
    }

    // Returns a row press, a grab for dragging or an empty state's button press.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<SectionOut> {
        match self.body.as_mut()? {
            Body::Empty(empty, action) => {
                empty.event(cx, event)?;
                action.map(SectionOut::Empty)
            }
            Body::Rows(_, rows) => {
                if let Event::Drag { node, phase: Phase::Start, x, y } = event {
                    let row = rows.iter().find(|row| row.grabbed(*node))?;
                    return Some(SectionOut::Grab(row.key.clone(), (*x, *y)));
                }
                let mut picked = None;
                for row in rows.iter_mut() {
                    if let Some(out) = row.event(cx, event) {
                        picked = Some(SectionOut::Row(row.key.clone(), out));
                    }
                }
                picked
            }
            Body::Loading(..) => None,
        }
    }

    // Removes the list with its body and section.
    fn remove(mut self, cx: &mut Cx) {
        if let Some(body) = self.body.take() {
            drop_body(cx, body);
        }
        self.section.remove(cx);
    }
}

// Removes a section body and everything planted in it.
fn drop_body(cx: &mut Cx, body: Body) {
    match body {
        Body::Loading(skeleton, _) => skeleton.remove(cx),
        Body::Empty(empty, _) => empty.remove(cx),
        Body::Rows(group, rows) => {
            for row in rows {
                row.remove(cx);
            }
            group.remove(cx);
        }
    }
}

// Matches the rows to the wanted mods, keeping existing rows and moving them into order.
fn fill_rows(cx: &mut Cx, group: NodeId, rows: &mut Vec<ModRow>, wanted: Vec<RowProps>) {
    let mut old = std::mem::take(rows);
    let before: Vec<String> = old.iter().map(|row| row.key.clone()).collect();
    let mut kept = Vec::with_capacity(wanted.len());
    for props in wanted {
        match old.iter().position(|row| row.key == props.entry.mod_id) {
            Some(at) => {
                let mut row = old.remove(at);
                row.set(cx, props);
                kept.push(row);
            }
            None => kept.push(ModRow::plant(cx, group, props)),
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

// ------------ The Lists ------------
// The install progress, the search and sort row while there are mods, the profile's mods and every installed mod.
// One row menu is open at a time.

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct ListProps {
    pub loaded: bool,
    pub profile: Option<ModProfile>,
    pub profile_is_active: bool,
    pub busy: bool,
    pub toggling: HashSet<String>,
    pub downloading: Option<String>,
    pub updates: HashMap<String, ModUpdate>,
    pub updating: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum ListOut {
    Took,
    Toggle { entry: ModEntry, on: bool },
    Add(ModEntry),
    Remove(ModEntry),
    Uninstall(ModEntry),
    Update(ModEntry),
    Retry,
    Browse,
    OpenGameBanana(ModEntry),
}

struct Tools {
    node: NodeId,
    search: SearchField,
    select: Select,
}

struct OpenMenu {
    menu: PopoverMenu,
    key: String,
    from: ListKind,
    actions: Vec<RowAction>,
    closing: bool,
}

pub(super) struct ModsHubList {
    pub node: NodeId,
    id: GameId,
    gamebanana: bool,
    progress: ModProgressRow,
    tools: Option<Tools>,
    profile: Section,
    installed: Section,
    drag: ModDrag,
    menu: Option<OpenMenu>,
    search: String,
    sort: SortKey,
    shown_profile: Option<String>,
    props: ListProps,
}

// Returns the sort menu's choices.
fn sort_options() -> Vec<(String, String)> {
    SORTS.iter().map(|(_, value, key)| (value.to_string(), t(key))).collect()
}

impl ModsHubList {
    // Plants the progress row and the profile and installed sections.
    pub fn plant(cx: &mut Cx, parent: NodeId, id: GameId, gamebanana: bool) -> ModsHubList {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                let style = Style {
                    direction: Direction::Column,
                    gap: (0.0, 24.0),
                    grow: 1.0,
                    basis: Dim::Px(0.0),
                    min: (Dim::Px(0.0), Dim::Auto),
                    ..flow()
                };
                scene.set_style(node, style);
                node
            }
            None => parent,
        };
        let progress = ModProgressRow::plant(cx, node, id.as_str());
        let profile = Section::plant(cx, node, t("mods.list.inProfile.title"));
        let installed = Section::plant(cx, node, t("mods.list.installed.title"));
        ModsHubList {
            node,
            id,
            gamebanana,
            progress,
            tools: None,
            profile,
            installed,
            drag: ModDrag::default(),
            menu: None,
            search: String::new(),
            sort: SortKey::Name,
            shown_profile: None,
            props: ListProps::default(),
        }
    }

    // Takes new props and redraws, clearing the search and any drag when the profile changes.
    pub fn update(&mut self, cx: &mut Cx, props: ListProps) {
        let profile_id = props.profile.as_ref().map(|p| p.id.clone());
        if profile_id != self.shown_profile {
            self.shown_profile = profile_id;
            self.search.clear();
            self.drag.end(cx);
        }
        self.props = props;
        self.redraw(cx);
    }

    // Redraws the tools, both lists and the drag from the mods store and the props.
    fn redraw(&mut self, cx: &mut Cx) {
        let props = self.props.clone();
        let mods = cx.stores.mods.mods.clone();
        let error = cx.stores.mods.mods_error;
        self.progress.update(cx, self.id.as_str());
        self.show_tools(cx, props.loaded && !error && !mods.is_empty());
        let query = self.search.trim().to_lowercase();
        let members = profile_members(&mods, props.profile.as_ref(), &query);
        let filtered: Vec<ModEntry> = mods.iter().filter(|m| matches(m, &query)).cloned().collect();
        let visible = sort_mods(&filtered, self.sort);
        let dragged = self.drag.dragging().map(|(key, from)| (key.to_string(), from));
        let open = self.menu.as_ref().filter(|open| !open.closing).map(|open| (open.key.clone(), open.from));
        let any_updating = props.updating.is_some() || props.downloading.is_some();
        let row = |entry: &ModEntry, from: ListKind| {
            let (switch, toggle) = toggle_for(
                entry,
                props.profile.as_ref(),
                props.profile_is_active,
                props.busy,
                &props.toggling,
                &members.in_profile,
            );
            RowProps {
                entry: entry.clone(),
                update: props.updates.get(&entry.mod_id).cloned(),
                updating: props.updating.as_deref() == Some(entry.mod_id.as_str()),
                any_updating,
                draggable: from == ListKind::Profile
                    || (props.profile.is_some() && !members.in_profile.contains(&entry.mod_id)),
                dragging: dragged.as_ref().is_some_and(|(key, _)| *key == entry.mod_id),
                busy: props.busy,
                switch,
                toggle,
                menu_open: open.as_ref() == Some(&(entry.mod_id.clone(), from)),
            }
        };
        let over = self.drag.over();
        let tone_of = |armed: Option<ListKind>| Some(tone(dragged.as_ref().map(|(_, from)| *from) == armed, over));
        let ready = props.loaded && !error;
        let profile_count = (ready && props.profile.is_some()).then_some(members.members.len());
        let profile_props = SectionProps {
            title: t("mods.list.inProfile.title"),
            count: profile_count,
            tone: tone_of(Some(ListKind::Installed)),
        };
        let note = |icon, key: &str| Shape::Empty(EmptyProps { icon, text: t(key), narrow: false, button: None }, None);
        let profile_shape = if !props.loaded {
            Shape::Loading(1)
        } else if props.profile.is_none() {
            note(Some(LAYERS), "mods.list.inProfile.pickProfile")
        } else if error {
            note(None, "mods.list.inProfile.readError")
        } else if members.members.is_empty() {
            note(Some(LAYERS), "mods.list.inProfile.empty")
        } else if members.shown.is_empty() {
            note(None, "mods.list.noMatches")
        } else {
            Shape::Rows(members.shown.iter().map(|entry| row(entry, ListKind::Profile)).collect())
        };
        self.profile.update(cx, profile_props, profile_shape);
        let installed_props = SectionProps {
            title: t("mods.list.installed.title"),
            count: ready.then_some(mods.len()),
            tone: tone_of(Some(ListKind::Profile)),
        };
        let named = [("game", Arg::Text(game(self.id).name.to_string()))];
        let installed_shape = if !props.loaded {
            Shape::Loading(3)
        } else if error {
            let button = ButtonProps { label: t("common.retry"), ..ButtonProps::default() };
            let text = tv("mods.list.installed.readError", &named);
            let props = EmptyProps { icon: Some(ALERT_TRIANGLE), text, narrow: true, button: Some(button) };
            Shape::Empty(props, Some(EmptyAction::Retry))
        } else if mods.is_empty() {
            let (text, button) = if self.gamebanana {
                let button = ButtonProps { label: t("mods.list.installed.browseMods"), ..ButtonProps::default() };
                (tv("mods.list.installed.emptyBrowse", &named), Some(button))
            } else {
                (tv("mods.list.installed.empty", &named), None)
            };
            let action = button.is_some().then_some(EmptyAction::Browse);
            Shape::Empty(EmptyProps { icon: Some(PUZZLE), text, narrow: true, button }, action)
        } else if visible.is_empty() {
            note(None, "mods.list.noMatches")
        } else {
            Shape::Rows(visible.iter().map(|entry| row(entry, ListKind::Installed)).collect())
        };
        self.installed.update(cx, installed_props, installed_shape);
        let carried = dragged.and_then(|(key, _)| mods.into_iter().find(|m| m.mod_id == key));
        self.drag.refresh(cx, carried.as_ref());
    }

    // Shows, updates or removes the search and sort row.
    fn show_tools(&mut self, cx: &mut Cx, shown: bool) {
        let search = SearchProps {
            value: self.search.clone(),
            placeholder: t("mods.list.searchPlaceholder"),
            aria: t("mods.list.searchLabel"),
            min_width: 200.0,
        };
        let value = SORTS.iter().find(|(key, ..)| *key == self.sort).map_or("name", |(_, value, _)| value);
        let select = SelectProps {
            value: value.to_string(),
            options: sort_options(),
            disabled: false,
            aria: Some(t("common.sort")),
        };
        match (shown, self.tools.as_mut()) {
            (true, Some(tools)) => {
                tools.search.set(cx, search);
                tools.select.set(cx, select);
            }
            (true, None) => {
                let Some(node) = cx.scene().map(|scene| {
                    let node = scene.insert(self.node, 1, Content::Group);
                    let margin = Edges { bottom: Dim::Px(-8.0), ..Edges::all(Dim::Px(0.0)) };
                    let align = Align::Center;
                    scene.set_style(node, Style { wrap: true, align, gap: (8.0, 8.0), margin, ..flow() });
                    node
                }) else {
                    return;
                };
                let search = SearchField::plant(cx, node, search);
                let select = Select::plant(cx, node, select);
                self.tools = Some(Tools { node, search, select });
            }
            (false, _) => {
                if let Some(tools) = self.tools.take() {
                    tools.search.remove(cx);
                    tools.select.remove(cx);
                    if let Some(scene) = cx.scene() {
                        scene.remove(tools.node);
                    }
                }
            }
        }
    }

    // Routes an event to the menu, drag, progress, tools and sections, giving the first choice.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ListOut> {
        self.hold_row(cx, event);
        let everyone = shared(event);
        let menu = self.menu_event(cx, event);
        if menu.is_some() && !everyone {
            return menu;
        }
        if let Some(out) = self.drag_event(cx, event) {
            return Some(out);
        }
        let progressed = self.progress.event(cx, event);
        let tools = self.tools_event(cx, event);
        if tools.is_some() && !everyone {
            return tools;
        }
        let from_profile = self.profile.event(cx, event).map(|out| (out, ListKind::Profile));
        let from_installed = self.installed.event(cx, event).map(|out| (out, ListKind::Installed));
        if let Some((out, from)) = from_profile.or(from_installed) {
            return Some(self.section_out(cx, out, from));
        }
        (menu.is_some() || tools.is_some() || progressed).then_some(ListOut::Took)
    }

    // Ends any drag and removes the menu, tools, sections and progress row from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.drag.end(cx);
        if let Some(open) = self.menu.take() {
            open.menu.remove(cx);
        }
        if let Some(tools) = self.tools.take() {
            tools.search.remove(cx);
            tools.select.remove(cx);
        }
        self.profile.remove(cx);
        self.installed.remove(cx);
        self.progress.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Returns the installed mod with the given id, if it is still there.
    fn entry(&self, cx: &mut Cx, key: &str) -> Option<ModEntry> {
        cx.stores.mods.mods.iter().find(|m| m.mod_id == key).cloned()
    }

    // Turns a section's output into the list's choice, starting a drag or opening a menu.
    fn section_out(&mut self, cx: &mut Cx, out: SectionOut, from: ListKind) -> ListOut {
        match out {
            SectionOut::Empty(EmptyAction::Retry) => ListOut::Retry,
            SectionOut::Empty(EmptyAction::Browse) => ListOut::Browse,
            SectionOut::Grab(key, at) => {
                let Some(entry) = self.entry(cx, &key) else {
                    return ListOut::Took;
                };
                let props = &self.props;
                let inside = props.profile.as_ref().is_some_and(|p| p.mod_ids.contains(&entry.mod_id));
                if !props.busy && props.profile.is_some() && !(from == ListKind::Installed && inside) {
                    self.drag.start(&key, from, at);
                }
                ListOut::Took
            }
            SectionOut::Row(key, out) => {
                let Some(entry) = self.entry(cx, &key) else {
                    return ListOut::Took;
                };
                match out {
                    RowOut::Update => ListOut::Update(entry),
                    RowOut::Toggle(on) => {
                        let rows = if from == ListKind::Profile { self.profile.rows() } else { self.installed.rows() };
                        let switch = rows.iter().find(|row| row.key == key).map(|row| row.props.switch);
                        match (switch, on) {
                            (Some(Switch::Include), true) => ListOut::Add(entry),
                            (Some(Switch::Include), false) => ListOut::Remove(entry),
                            _ => ListOut::Toggle { entry, on },
                        }
                    }
                    RowOut::Menu => {
                        self.toggle_menu(cx, &entry, from);
                        ListOut::Took
                    }
                }
            }
        }
    }

    // Opens a row's menu, or closes it when the same row's menu is already open.
    fn toggle_menu(&mut self, cx: &mut Cx, entry: &ModEntry, from: ListKind) {
        if let Some(mut open) = self.menu.take() {
            let same = open.key == entry.mod_id && open.from == from && !open.closing;
            if same {
                open.menu.close(cx);
                open.closing = true;
                self.menu = Some(open);
                self.redraw(cx);
                return;
            }
            open.menu.remove(cx);
        }
        let rows = if from == ListKind::Profile { self.profile.rows() } else { self.installed.rows() };
        let Some(anchor) = rows.iter().find(|row| row.key == entry.mod_id).map(|row| row.menu.node) else {
            return;
        };
        let (profile, busy) = (self.props.profile.as_ref(), self.props.busy);
        let in_profile: HashSet<String> = profile.map(|p| p.mod_ids.iter().cloned().collect()).unwrap_or_default();
        let listed = from == ListKind::Profile;
        let actions = menu_for(entry, listed, profile, busy, &in_profile, self.gamebanana);
        let items: Vec<MenuItem> = actions.iter().map(menu_item).collect();
        let estimated_height = items.len() as f32 * 42.0 + 12.0;
        let menu = PopoverMenu::open(cx, MenuProps { anchor, width: 220.0, estimated_height, items });
        self.menu = menu.map(|menu| OpenMenu { menu, key: entry.mod_id.clone(), from, actions, closing: false });
        self.redraw(cx);
    }

    // Handles the open menu, turning a picked action into the list's choice.
    fn menu_event(&mut self, cx: &mut Cx, event: &Event) -> Option<ListOut> {
        let open = self.menu.as_mut()?;
        let out = open.menu.event(cx, event)?;
        let picked = match out {
            MenuOut::Picked(at) => {
                open.closing = true;
                open.actions.get(at).cloned().map(|action| (action, open.key.clone()))
            }
            MenuOut::Closed => {
                open.closing = true;
                None
            }
            MenuOut::Gone => {
                self.menu = None;
                None
            }
        };
        self.redraw(cx);
        let Some((action, key)) = picked else {
            return Some(ListOut::Took);
        };
        let Some(entry) = self.entry(cx, &key) else {
            return Some(ListOut::Took);
        };
        Some(match action {
            RowAction::RemoveFromProfile => ListOut::Remove(entry),
            RowAction::AddToProfile(_) => ListOut::Add(entry),
            RowAction::ShowInBrowse => ListOut::OpenGameBanana(entry),
            RowAction::Uninstall => ListOut::Uninstall(entry),
        })
    }

    // Shows the closed hand on the row a drag starts on and lifts it when the drag ends.
    fn hold_row(&self, cx: &mut Cx, event: &Event) {
        let Event::Drag { node, phase, .. } = event else {
            return;
        };
        let held = match phase {
            Phase::Start => true,
            Phase::End | Phase::Cancel => false,
            Phase::Move => return,
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        let rows = self.profile.rows().iter().chain(self.installed.rows());
        for row in rows.filter(|row| row.grabbed(*node)) {
            row.hold(scene, held);
        }
    }

    // Handles the drag, turning a drop on the other list into adding or removing the mod.
    fn drag_event(&mut self, cx: &mut Cx, event: &Event) -> Option<ListOut> {
        if self.drag.ghost_event(cx, event) {
            return Some(ListOut::Took);
        }
        if !matches!(event, Event::Drag { .. } | Event::Key(_)) {
            return None;
        }
        let key = self.drag.pressed()?.to_string();
        let (profile, installed) = (self.profile.section.node, self.installed.section.node);
        let targets = cx.scene().map_or((None, None), |scene| (scene.bounds(profile), scene.bounds(installed)));
        let entry = self.entry(cx, &key);
        let out = self.drag.event(cx, event, targets, entry.as_ref())?;
        self.redraw(cx);
        match (out, entry) {
            (DragOut::Dropped { from: ListKind::Installed, .. }, Some(entry)) => Some(ListOut::Add(entry)),
            (DragOut::Dropped { from: ListKind::Profile, .. }, Some(entry)) => Some(ListOut::Remove(entry)),
            _ => Some(ListOut::Took),
        }
    }

    // Applies a search or sort change and redraws, giving nothing when neither changed.
    fn tools_event(&mut self, cx: &mut Cx, event: &Event) -> Option<ListOut> {
        let tools = self.tools.as_mut()?;
        let searched = tools.search.event(cx, event);
        let sorted = tools.select.event(cx, event);
        match (searched, sorted) {
            (Some(SearchOut::Changed(text)), _) => self.search = text,
            (Some(SearchOut::Cleared), _) => self.search.clear(),
            (None, Some(value)) => {
                self.sort = SORTS.iter().find(|(_, v, _)| *v == value).map_or(SortKey::Name, |(key, ..)| *key);
            }
            (None, None) => return None,
        }
        self.redraw(cx);
        Some(ListOut::Took)
    }
}

// ------------ Tests ------------
// The three sorts, what the switch does for each profile, and which menu items a row offers.

#[cfg(test)]
mod tests;
