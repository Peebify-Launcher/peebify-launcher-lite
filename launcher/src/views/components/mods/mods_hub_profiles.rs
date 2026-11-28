// ------------ Mod Profiles ------------
// The profiles list in the Mods Library. Create, rename, duplicate, delete and pick a profile, and apply one so only
// its mods are switched on in the game.

use std::rc::Rc;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::focus;
use peebify_ui::look::{Align, Content, Dim, Direction, Display, Edges, Style};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::Color;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use super::mods_hub::{edit_work_from, planted};
use super::mods_hub_row::{commit_of, shared, Commit, EditMode, SquareButton, SquareProps};
use crate::views::app::{Cx, Screens};
use crate::views::components::ui::controls::{ActionButton, ButtonProps, Variant};
use crate::views::components::ui::panels::{pulse, BoxProps, GroupBox};
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement};
use crate::views::components::ui::{activated, flow, ink_to, label, lit, pad, plain_box, plain_text, plant_icon};
use crate::views::components::ui::{plate, pressable, Icon, Ink};
use crate::views::data::games::GameId;
use crate::views::lib::hooks::now_ms;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{CHECK, COPY, LAYERS, PENCIL, PLAY, PLUS, TRASH_2, X};
use crate::views::lib::ipc_mods::{ApplyProfileResult, ModProfile};
use crate::views::store::modal_store::{self, Confirm};
use crate::views::store::mods_store::{
    apply_profile, create_profile, duplicate_profile, refresh_if_current, remove_profile, rename_profile,
};
use crate::views::store::notifications_store::{Notice, NotifType};
use crate::views::store::Changed;
use crate::views::theme::{self, white, ACCENT_B, RADIUS_KEY};

const NAME_LIMIT: usize = 60;
const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };

// ------------ Applying ------------
// What the notice says after a profile is applied: what changed, a note when mods are not loaded for this game yet,
// and the failures when some mods could not be switched.

// Builds the notice kind, title and text shown after a profile is applied, listing any failures.
fn apply_notice(result: &ApplyProfileResult, can_apply: bool, name: &str) -> (NotifType, String, String) {
    let count = |n: usize| [("count", Arg::Number(n as f64))];
    let mut parts = Vec::new();
    if !result.enabled.is_empty() {
        parts.push(tv("mods.profiles.partOn", &count(result.enabled.len())));
    }
    if !result.disabled.is_empty() {
        parts.push(tv("mods.profiles.partOff", &count(result.disabled.len())));
    }
    if !result.missing.is_empty() {
        parts.push(tv("mods.profiles.partMissing", &count(result.missing.len())));
    }
    let joined = parts.join(", ");
    let note = t("mods.profiles.offNote");
    let summary = match (can_apply, parts.is_empty()) {
        (true, true) => t("mods.profiles.nothingNeeded"),
        (true, false) => joined,
        (false, true) => note,
        (false, false) => {
            tv("mods.profiles.summaryWithNote", &[("summary", Arg::Text(joined)), ("note", Arg::Text(note))])
        }
    };
    let named = [("name", Arg::Text(name.to_string()))];
    let changed = result.enabled.len() + result.disabled.len() > 0;
    let title = tv(if changed { "mods.profiles.switchedTo" } else { "mods.profiles.alreadyApplied" }, &named);
    if result.failed.is_empty() {
        return (NotifType::Success, title, summary);
    }
    let failed: Vec<String> = result.failed.iter().map(|f| format!("{}: {}", f.folder_name, f.error)).collect();
    (NotifType::Warning, title, failed.join("; "))
}

// Applies the profile to the game, then refreshes its mods and pushes the result notice.
fn apply(cx: &mut Cx<'_>, id: GameId, profile: &ModProfile, can_apply: bool) {
    let name = profile.name.clone();
    apply_profile(cx, id, &profile.id, move |cx, _, result| {
        refresh_if_current(cx, id.as_str());
        let Some(result) = result else {
            return;
        };
        let (kind, title, text) = apply_notice(&result, can_apply, &name);
        cx.stores.notifications.push(Notice::new(kind, title, text), now_ms());
        cx.stores.changed.insert(Changed::NOTIFICATIONS);
    });
}

// Opens the danger confirm that deletes the profile once the user agrees.
fn confirm_delete(cx: &mut Cx<'_>, id: GameId, profile: &ModProfile) {
    let profile_id = profile.id.clone();
    let confirm = Confirm {
        title: tv("mods.profiles.deleteTitle", &[("name", Arg::Text(profile.name.clone()))]),
        message: t("mods.profiles.deleteMessage"),
        confirm_label: Some(t("mods.profiles.deleteConfirm")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| remove_profile(cx, id, &profile_id)),
    };
    modal_store::open_confirm(cx.stores, confirm);
}

// ------------ Profile Rows ------------
// A row per profile: its name, a check on the active one and its count of installed mods, each with a tooltip. One
// click picks it, a second one renames it.

#[derive(Clone, Debug, PartialEq)]
struct RowProps {
    name: String,
    count: usize,
    active: bool,
    selected: bool,
}

const ROW_INK: Ink = Ink { rest: white(0.7), hover: white(1.0) };

// Returns the white check icon shown on the active profile.
fn check_mark() -> Content {
    let stroke = Some((2.5, white(1.0)));
    let shape = Shape::Icon(CHECK);
    Content::Path(PathLook { shape, view: (24.0, 24.0), stroke, fill: None, round: true, fixed_stroke: false })
}

// Returns a profile row's layout, collapsed while that row is being renamed.
fn row_style(hidden: bool) -> Style {
    let display = if hidden { Display::None } else { Display::Flex };
    Style { display, align: Align::Center, gap: (8.0, 0.0), padding: pad(10.0, 8.0), ..flow() }
}

struct ProfileRow {
    node: NodeId,
    key: String,
    name: NodeId,
    active: Option<Hint>,
    count: Hint,
    number: NodeId,
    props: Option<RowProps>,
    hovered: bool,
    hidden: bool,
}

impl ProfileRow {
    // Plants a profile row with its name and installed count, then dresses it.
    fn plant(cx: &mut Cx, parent: NodeId, key: &str, props: RowProps) -> ProfileRow {
        let (node, name) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, plain_box());
                let name = scene.add(node, plain_text());
                let grow = Style { grow: 1.0, basis: Dim::Px(0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() };
                scene.set_style(name, grow);
                (node, name)
            }
            None => (parent, parent),
        };
        let count = Hint::plant(cx, node, HintProps::default());
        let number = match cx.scene() {
            Some(scene) => {
                scene.set_style(count.node, Style { shrink: 0.0, ..flow() });
                let number = scene.add(count.node, plain_text());
                scene.set_style(number, flow());
                number
            }
            None => node,
        };
        let key = key.to_string();
        let mut row =
            ProfileRow { node, key, name, active: None, count, number, props: None, hovered: false, hidden: false };
        row.set(cx, props);
        row
    }

    // Updates the row's tooltips, active check and look, doing nothing when the props are unchanged.
    fn set(&mut self, cx: &mut Cx, props: RowProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        let tip = tv("mods.profiles.installedCount", &[("count", Arg::Number(props.count as f64))]);
        self.count.set(cx, HintProps { tip: Some(tip), placement: Placement::Bottom, wrap: None });
        match (props.active, self.active.is_some()) {
            (true, false) => {
                let tip = Some(t("mods.profiles.active"));
                let hint = Hint::plant(cx, self.node, HintProps { tip, placement: Placement::Bottom, wrap: None });
                if let Some(scene) = cx.scene() {
                    scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
                    let mark = scene.add(hint.node, check_mark());
                    scene.set_style(mark, Style { size: (Dim::Px(13.0), Dim::Px(13.0)), ..flow() });
                    scene.set_access(mark, Access::new(Role::Image, &t("mods.profiles.active")));
                    scene.reorder(hint.node, 1);
                }
                self.active = Some(hint);
            }
            (false, true) => {
                if let Some(hint) = self.active.take() {
                    hint.remove(cx);
                }
            }
            _ => {}
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, &props);
        }
        self.props = Some(props);
    }

    // Draws the row's fill, hover state, spoken label and installed count.
    fn dress(&self, scene: &mut Scene, props: &RowProps) {
        let fill = if props.selected { white(0.1) } else { white(0.0) };
        let hover = if props.selected { white(0.1) } else { white(0.06) };
        let rest = plate(fill, None, RADIUS_KEY);
        let style = row_style(self.hidden);
        let suffix = tv("mods.profiles.installedSuffix", &[("count", Arg::Number(props.count as f64))]);
        let access = Access {
            checked: Some(props.selected),
            ..Access::new(Role::Button, &format!("{}, {} {suffix}", props.name, props.count))
        };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_style(self.node, style);
        scene.set_input(self.node, pressable(Focus::Stop, false));
        scene.set_states(self.node, lit(&rest, plate(hover, None, RADIUS_KEY), None));
        scene.set_access(self.node, access);
        let mut number = label(&props.count.to_string(), theme::sans(11.0, 400), white(0.35));
        number.tabular = true;
        scene.set_content(self.number, Content::Text(number));
        self.shade(scene, props);
    }

    // Redraws the row's name in its picked or hovered brightness.
    fn shade(&self, scene: &mut Scene, props: &RowProps) {
        let ink = if props.selected { Ink::fixed(white(1.0)) } else { ROW_INK };
        let mut name = label(&props.name, theme::sans(12.5, 500), ink.drawn(self.hovered));
        name.trim = Trim::Ellipsis;
        scene.set_content(self.name, Content::Text(name));
        ink_to(scene, self.name, ink, self.hovered);
    }

    // Hides or shows the row, restyling it only when that changes.
    fn hidden(&mut self, scene: &mut Scene, hidden: bool) {
        if std::mem::replace(&mut self.hidden, hidden) != hidden {
            scene.set_style(self.node, row_style(hidden));
        }
    }

    // Returns the click count when a click lands on the row or one of its hints.
    fn clicked(&self, event: &Event) -> Option<u8> {
        let mine = |node: NodeId| {
            node == self.node || node == self.count.node || self.active.as_ref().is_some_and(|hint| hint.node == node)
        };
        match event {
            Event::Click { node, count, .. } if mine(*node) => Some(*count),
            _ => None,
        }
    }

    // Passes the event to the row's hints, tracks hover and returns the click count of a press.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<u8> {
        self.count.event(cx, event);
        if let Some(hint) = self.active.as_mut() {
            hint.event(cx, event);
        }
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let (Some(props), Some(scene)) = (self.props.clone(), cx.scene()) {
                    self.shade(scene, &props);
                }
            }
            return None;
        }
        self.clicked(event).or_else(|| activated(cx, self.node, event).then_some(1))
    }

    // Removes the row and its tooltips from the scene.
    fn remove(self, cx: &mut Cx) {
        if let Some(hint) = self.active {
            hint.remove(cx);
        }
        self.count.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Name Field ------------
// The inline field a new or renamed profile is typed into: Enter or leaving it saves, Escape gives up.

struct Editor {
    mode: EditMode,
    frame: NodeId,
    field: NodeId,
    focused: bool,
}

// Plants the focused name field with the draft selected, for a new or renamed profile.
fn plant_editor(scene: &mut Scene, parent: NodeId, mode: EditMode, draft: &str) -> Editor {
    let ring = Some((Color { a: 0.5, ..ACCENT_B }, false));
    let frame = scene.add(parent, Content::Box(plate(white(0.06), ring, RADIUS_KEY)));
    scene.set_style(frame, Style { padding: pad(11.0, 8.0), ..flow() });
    scene.set_input(frame, Input { hit: Hit::Box, ..Input::default() });
    let placeholder = if mode == EditMode::New { t("mods.profiles.namePlaceholder") } else { String::new() };
    let look = FieldLook {
        text: label("", theme::sans(12.5, 400), white(1.0)),
        placeholder,
        placeholder_color: white(0.3),
        caret: white(1.0),
        selection: SELECTION,
        mask: false,
        max_len: Some(NAME_LIMIT),
        digits: false,
        hidden: false,
    };
    let field = scene.add(frame, Content::Field(look));
    scene.set_input(field, field::INPUT);
    scene.set_style(field, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    scene.set_access(field, Access::new(Role::TextInput, &t("mods.profiles.namePlaceholder")));
    field::set_value(scene, field, draft);
    focus::focus(scene, Some(field), false);
    field::select_all(scene, field);
    Editor { mode, frame, field, focused: false }
}

// ------------ The Profiles Box ------------
// A header with the new-profile button, the rows (a pulse while they load), the field when typing a name, a note on
// mods the picked profile lists that are gone, and Apply with Rename, Duplicate and Delete.

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct ProfilesProps {
    pub can_apply: bool,
    pub selected: Option<String>,
    pub disabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ProfilesOut {
    Took,
    Select(String),
}

struct Missing {
    node: NodeId,
    text: NodeId,
}

pub(super) struct ModsHubProfiles {
    pub group: GroupBox,
    id: GameId,
    add: SquareButton,
    list: NodeId,
    loading: Option<NodeId>,
    rows: Vec<ProfileRow>,
    none: Option<NodeId>,
    missing: Option<Missing>,
    apply: ActionButton,
    rename: SquareButton,
    duplicate: SquareButton,
    delete: SquareButton,
    editor: Option<Editor>,
    order: Vec<NodeId>,
    props: ProfilesProps,
}

// Builds the props of a profiles square button whose tooltip repeats its label.
fn square(label: String, icon: &'static [&'static str], disabled: bool, danger: bool) -> SquareProps {
    SquareProps { tip: Some(label.clone()), label, icon, size: 14.0, disabled, danger, expanded: None }
}

impl ModsHubProfiles {
    // Plants the profiles box with its header, list, Apply and edit buttons, all disabled until data comes.
    pub fn plant(cx: &mut Cx, parent: NodeId, id: GameId) -> ModsHubProfiles {
        let group = GroupBox::plant(cx, parent, BoxProps::default());
        let (header, list, footer, tools) = match cx.scene() {
            Some(scene) => {
                let (column, middle) = (Direction::Column, Align::Center);
                let size = (Dim::Px(240.0), Dim::Auto);
                let boxed = Style { direction: column, padding: Edges::all(1.0), ..flow() };
                scene.set_style(group.node, Style { size, shrink: 0.0, align_self: Some(Align::Start), ..boxed });
                let header = scene.add(group.node, Content::Group);
                let heading = Style { align: middle, justify: Align::Between, padding: pad(16.0, 12.0), ..flow() };
                scene.set_style(header, heading);
                let title = scene.add(header, Content::Group);
                scene.set_style(title, Style { align: middle, gap: (8.0, 0.0), ..flow() });
                plant_icon(scene, title, Icon { shape: LAYERS, size: 14.0, spin: false }, white(0.55));
                let text = label(&t("mods.profiles.title"), theme::sans(12.5, 500), white(0.55));
                let text = scene.add(title, Content::Text(text));
                scene.set_style(text, flow());
                let list = scene.add(group.node, Content::Group);
                let listing = Style { direction: column, gap: (0.0, 2.0), padding: Edges::all(5.0), ..flow() };
                scene.set_style(list, listing);
                let footer = scene.add(group.node, Content::Group);
                let footing = Style { wrap: true, align: middle, gap: (6.0, 6.0), padding: pad(12.0, 12.0), ..flow() };
                scene.set_style(footer, footing);
                (header, list, footer, footer)
            }
            None => (parent, parent, parent, parent),
        };
        let add = SquareButton::plant(cx, header, square(t("mods.profiles.newProfile"), PLUS, true, false));
        let apply_props = ButtonProps {
            label: t("common.apply"),
            variant: Variant::Accent,
            icon: Some(Icon { shape: PLAY, size: 14.0, spin: false }),
            disabled: true,
            ..ButtonProps::default()
        };
        let apply = ActionButton::plant(cx, footer, apply_props);
        let tools = match cx.scene() {
            Some(scene) => {
                let tools = scene.add(tools, Content::Group);
                let margin = Edges { left: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(tools, Style { gap: (6.0, 0.0), margin, ..flow() });
                tools
            }
            None => tools,
        };
        let rename = SquareButton::plant(cx, tools, square(t("common.rename"), PENCIL, true, false));
        let duplicate = SquareButton::plant(cx, tools, square(t("common.duplicate"), COPY, true, false));
        let delete = SquareButton::plant(cx, tools, square(t("common.delete"), TRASH_2, true, true));
        ModsHubProfiles {
            group,
            id,
            add,
            list,
            loading: None,
            rows: Vec::new(),
            none: None,
            missing: None,
            apply,
            rename,
            duplicate,
            delete,
            editor: None,
            order: Vec::new(),
            props: ProfilesProps::default(),
        }
    }

    // Redraws the box from the profiles store, locking the buttons while a profile applies or the box is off.
    pub fn update(&mut self, cx: &mut Cx, props: ProfilesProps) {
        self.props = props;
        let store = &cx.stores.profiles;
        let loaded = store.loaded_game.as_deref() == Some(self.id.as_str());
        let profiles = store.profiles.clone();
        let active = store.active_id.clone();
        let applying = store.applying.is_some();
        let locked = self.props.disabled || applying;
        let selected = self.selected(cx);
        let editing = self.editor.as_ref().map(|editor| editor.mode);
        self.add.set(cx, square(t("mods.profiles.newProfile"), PLUS, locked || editing.is_some(), false));
        self.fill_rows(cx, loaded, &profiles, &active, selected.as_ref());
        let missing = selected.as_ref().map_or(0.0, |p| p.mod_count - p.resolved_count).max(0.0) as usize;
        self.show_missing(cx, missing);
        let apply_label = if applying { t("mods.profiles.applying") } else { t("common.apply") };
        let apply_props = ButtonProps {
            label: apply_label,
            variant: Variant::Accent,
            icon: Some(Icon { shape: PLAY, size: 14.0, spin: false }),
            disabled: locked || selected.is_none(),
            ..ButtonProps::default()
        };
        self.apply.set(cx, apply_props);
        let none_picked = locked || selected.is_none();
        self.rename.set(cx, square(t("common.rename"), PENCIL, none_picked || editing.is_some(), false));
        self.duplicate.set(cx, square(t("common.duplicate"), COPY, none_picked, false));
        let delete_label = if profiles.len() > 1 { t("common.delete") } else { t("mods.profiles.needOne") };
        self.delete.set(cx, square(delete_label, TRASH_2, none_picked || profiles.len() <= 1, true));
        let none = loaded && profiles.is_empty() && editing != Some(EditMode::New);
        self.show_none(cx, none);
    }

    // Returns the picked profile from the store, or none when nothing is picked.
    fn selected(&self, cx: &mut Cx) -> Option<ModProfile> {
        let wanted = self.props.selected.as_deref()?;
        cx.stores.profiles.profiles.iter().find(|p| p.id == wanted).cloned()
    }

    // Keeps one row per loaded profile, pulses while loading and places the name field beside its row.
    fn fill_rows(
        &mut self,
        cx: &mut Cx,
        loaded: bool,
        profiles: &[ModProfile],
        active: &str,
        selected: Option<&ModProfile>,
    ) {
        match (loaded, self.loading) {
            (false, None) => {
                if let Some(scene) = cx.scene() {
                    let node = scene.insert(self.list, 0, Content::Box(plate(white(0.04), None, RADIUS_KEY)));
                    scene.set_style(node, Style { size: (Dim::Auto, Dim::Px(34.0)), ..flow() });
                    pulse(scene, node);
                    self.loading = Some(node);
                }
            }
            (true, Some(node)) => {
                if let Some(scene) = cx.scene() {
                    scene.remove(node);
                }
                self.loading = None;
            }
            _ => {}
        }
        let wanted: &[ModProfile] = if loaded { profiles } else { &[] };
        let mut old = std::mem::take(&mut self.rows);
        let mut kept = Vec::with_capacity(wanted.len());
        for profile in wanted {
            let props = RowProps {
                name: profile.name.clone(),
                count: profile.resolved_count.max(0.0) as usize,
                active: profile.id == active,
                selected: selected.is_some_and(|s| s.id == profile.id),
            };
            match old.iter().position(|row| row.key == profile.id) {
                Some(at) => {
                    let mut row = old.remove(at);
                    row.set(cx, props);
                    kept.push(row);
                }
                None => kept.push(ProfileRow::plant(cx, self.list, &profile.id, props)),
            }
        }
        for row in old {
            row.remove(cx);
        }
        self.rows = kept;
        let renaming = self.editor.as_ref().filter(|editor| editor.mode == EditMode::Rename).is_some();
        let Some(scene) = cx.scene() else {
            return;
        };
        let mut order: Vec<NodeId> = self.loading.into_iter().collect();
        for row in self.rows.iter_mut() {
            let editing = renaming && selected.is_some_and(|s| s.id == row.key);
            row.hidden(scene, editing);
            order.push(row.node);
            if let (true, Some(editor)) = (editing, self.editor.as_ref()) {
                order.push(editor.frame);
            }
        }
        if let Some(editor) = self.editor.as_ref().filter(|editor| editor.mode == EditMode::New) {
            order.push(editor.frame);
        }
        if order != self.order {
            for (at, node) in order.iter().enumerate() {
                scene.reorder(*node, at);
            }
            self.order = order;
        }
    }

    // Shows or hides the note counting mods the picked profile lists that are no longer installed.
    fn show_missing(&mut self, cx: &mut Cx, missing: usize) {
        let Some(scene) = cx.scene() else {
            return;
        };
        match (missing > 0, self.missing.as_ref()) {
            (true, None) => {
                let node = scene.insert(self.group.node, 2, Content::Group);
                let line = Style { align: Align::Center, gap: (6.0, 0.0), padding: pad(16.0, 12.0), ..flow() };
                scene.set_style(node, line);
                plant_icon(scene, node, Icon { shape: X, size: 12.0, spin: false }, white(0.45));
                let text = scene.add(node, plain_text());
                scene.set_style(text, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
                self.missing = Some(Missing { node, text });
            }
            (false, Some(note)) => {
                scene.remove(note.node);
                self.missing = None;
            }
            _ => {}
        }
        if let Some(note) = self.missing.as_ref() {
            let text = tv("mods.profiles.missing", &[("count", Arg::Number(missing as f64))]);
            let mut look = label(&text, theme::sans(12.0, 400), white(0.45));
            look.wrap = Some(100_000.0);
            scene.set_content(note.text, Content::Text(look));
        }
    }

    // Shows the no-profiles line at the end of the list, or removes it.
    fn show_none(&mut self, cx: &mut Cx, shown: bool) {
        let Some(scene) = cx.scene() else {
            return;
        };
        match (shown, self.none) {
            (true, None) => {
                let text = label(&t("mods.profiles.none"), theme::sans(12.0, 400), white(0.4));
                let node = scene.add(self.list, Content::Text(text));
                scene.set_style(node, Style { padding: pad(10.0, 8.0), ..flow() });
                self.none = Some(node);
            }
            (false, Some(node)) => {
                scene.remove(node);
                self.none = None;
            }
            (true, Some(node)) => scene.reorder(node, usize::MAX),
            (false, None) => {}
        }
    }

    // Handles the name field, row picks and the box's buttons; a double click on a row renames it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ProfilesOut> {
        let edited = self.editor_event(cx, event);
        if edited.is_some() && !shared(event) {
            return edited;
        }
        let locked = self.props.disabled || cx.stores.profiles.applying.is_some();
        let mut picked = None;
        for row in self.rows.iter_mut() {
            if let Some(count) = row.event(cx, event) {
                picked = Some((row.key.clone(), count));
            }
        }
        if let Some((key, count)) = picked {
            if count >= 2 && !locked {
                let name = cx.stores.profiles.profiles.iter().find(|p| p.id == key).map(|p| p.name.clone());
                self.props.selected = Some(key.clone());
                self.edit(cx, EditMode::Rename, &name.unwrap_or_default());
            }
            return Some(ProfilesOut::Select(key));
        }
        let selected = self.selected(cx);
        if self.add.event(cx, event).is_some() {
            self.edit(cx, EditMode::New, "");
            return Some(ProfilesOut::Took);
        }
        if self.apply.event(cx, event).is_some() {
            if let Some(profile) = selected.as_ref().filter(|_| !locked) {
                apply(cx, self.id, profile, self.props.can_apply);
            }
            return Some(ProfilesOut::Took);
        }
        if self.rename.event(cx, event).is_some() {
            if let Some(profile) = selected.as_ref() {
                self.edit(cx, EditMode::Rename, &profile.name);
            }
            return Some(ProfilesOut::Took);
        }
        if self.duplicate.event(cx, event).is_some() {
            if let Some(profile) = selected.as_ref() {
                duplicate_profile(cx, self.id, &profile.id);
            }
            return Some(ProfilesOut::Took);
        }
        if self.delete.event(cx, event).is_some() {
            if let Some(profile) = selected.as_ref() {
                confirm_delete(cx, self.id, profile);
            }
            return Some(ProfilesOut::Took);
        }
        edited
    }

    // Removes the rows, the buttons and the whole box from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        for row in std::mem::take(&mut self.rows) {
            row.remove(cx);
        }
        self.add.remove(cx);
        self.rename.remove(cx);
        self.duplicate.remove(cx);
        self.delete.remove(cx);
        self.group.remove(cx);
    }

    // Opens a fresh name field in the given mode, closing any open one first.
    fn edit(&mut self, cx: &mut Cx, mode: EditMode, draft: &str) {
        self.close_editor(cx);
        if let Some(scene) = cx.scene() {
            self.editor = Some(plant_editor(scene, self.list, mode, draft));
        }
        let props = self.props.clone();
        self.update(cx, props);
    }

    // Removes the name field if one is open.
    fn close_editor(&mut self, cx: &mut Cx) {
        if let (Some(editor), Some(scene)) = (self.editor.take(), cx.scene()) {
            scene.remove(editor.frame);
        }
    }

    // Saves the name on Enter or when focus leaves, and gives up on Escape unless text is being composed.
    fn editor_event(&mut self, cx: &mut Cx, event: &Event) -> Option<ProfilesOut> {
        let editor = self.editor.as_mut()?;
        let field = editor.field;
        match event {
            Event::Submit { node } if *node == field => self.commit(cx),
            Event::Key(key) if key.vk == VK_ESCAPE && key.down => {
                let scene = cx.scene()?;
                if focus::focused(scene) != Some(field) || field::composing(scene, field) {
                    return None;
                }
                self.close_editor(cx);
                let props = self.props.clone();
                self.update(cx, props);
            }
            Event::Focus { node, .. } if *node == Some(field) => {
                editor.focused = true;
                return None;
            }
            Event::Focus { .. } if editor.focused => self.commit(cx),
            Event::Click { node, .. } if *node == editor.frame => {
                if let Some(scene) = cx.scene() {
                    focus::focus(scene, Some(field), false);
                }
            }
            _ => return None,
        }
        Some(ProfilesOut::Took)
    }

    // Closes the field and creates or renames the profile from the typed name, remembering a new one.
    fn commit(&mut self, cx: &mut Cx) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let draft = cx.scene().map(|scene| field::value(scene, editor.field)).unwrap_or_default();
        let mode = editor.mode;
        let selected = self.selected(cx);
        self.close_editor(cx);
        let id = self.id;
        let planted = planted(cx, id);
        match commit_of(Some(mode), &draft, selected.as_ref()) {
            Commit::Nothing => {}
            Commit::Create(name) => create_profile(cx, id, &name, move |cx, _, created| {
                if let Some(created) = created {
                    edit_work_from(cx, id, planted, |work| work.created = Some(created.id));
                }
            }),
            Commit::Rename { profile_id, name } => rename_profile(cx, id, &profile_id, &name),
        }
        let props = self.props.clone();
        self.update(cx, props);
    }
}

// ------------ Tests ------------
// The notice after applying a profile: what changed, the note while mods are off, and the failures.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc_mods::{ModFailure, ProfileMod};

    fn folders(n: usize) -> Vec<ProfileMod> {
        (0..n).map(|i| ProfileMod { folder_name: format!("m{i}") }).collect()
    }

    #[test]
    fn the_notice_lists_what_changed_or_says_nothing_needed() {
        let result = ApplyProfileResult { enabled: folders(2), disabled: folders(1), ..ApplyProfileResult::default() };
        let (kind, title, text) = apply_notice(&result, true, "Raid");
        assert_eq!(kind, NotifType::Success);
        assert_eq!(title, tv("mods.profiles.switchedTo", &[("name", Arg::Text("Raid".into()))]));
        assert_eq!(text, "2 on, 1 off");
        let (_, title, text) = apply_notice(&ApplyProfileResult::default(), true, "Raid");
        assert_eq!(title, tv("mods.profiles.alreadyApplied", &[("name", Arg::Text("Raid".into()))]));
        assert_eq!(text, t("mods.profiles.nothingNeeded"));
    }

    #[test]
    fn with_mods_off_the_notice_adds_the_note_and_failures_replace_the_summary() {
        let (_, _, text) = apply_notice(&ApplyProfileResult::default(), false, "Raid");
        assert_eq!(text, t("mods.profiles.offNote"));
        let result = ApplyProfileResult { missing: vec!["x".to_string()], ..ApplyProfileResult::default() };
        let (_, _, text) = apply_notice(&result, false, "Raid");
        assert_eq!(text, format!("1 no longer installed. {}", t("mods.profiles.offNote")));
        let failed = vec![ModFailure { folder_name: "Hat".to_string(), error: "Locked".to_string() }];
        let result = ApplyProfileResult { enabled: folders(1), failed, ..ApplyProfileResult::default() };
        let (kind, _, text) = apply_notice(&result, true, "Raid");
        assert_eq!((kind, text.as_str()), (NotifType::Warning, "Hat: Locked"));
    }
}
