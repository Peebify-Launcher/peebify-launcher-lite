// ------------ Overlay Mods ------------
// The left card of the overlay's Mods section: switch mods on and off, drag them into profiles, apply a profile and
// remove mods without leaving the game, from the Mods page's row parts in their compact look.

mod profiles;
mod rows;

use std::collections::HashSet;

use peebify_ui::event::{Access, Cursor, Event, Hit, Input, Role};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::focus;
use peebify_ui::look::{Align, Content, Dim, Direction, Display, Edges, Style};
use peebify_ui::runs::{Run, Trim};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::stage::Stage;
use peebify_ui::text::TextLook;
use peebify_ui::Color;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use super::overlay_app::PanelProps;
use super::overlay_chrome::{measure_of, RELAXED};
use crate::views::app::Cx;
use crate::views::components::mods::mods_hub::refresh_all;
use crate::views::components::mods::mods_hub_drag::{ListKind, ModDrag};
use crate::views::components::mods::mods_hub_row::{selected_profile, shared};
use crate::views::components::ui::controls::{ActionButton, ButtonProps, Size, ToggleProps, Variant};
use crate::views::components::ui::panels::{BarSize, ProgressBar, ProgressProps};
use crate::views::components::ui::{flow, label, pad, plant_icon, plate, Icon};
use crate::views::data::games::GameId;
use crate::views::lib::hooks::now_ms;
use crate::views::lib::hotkeys::spaced_accelerator;
use crate::views::lib::i18n::{rich, t, tv, Arg, Piece};
use crate::views::lib::icons::SEARCH;
use crate::views::lib::ipc_mods::ModsStatus;
use crate::views::lib::ipc_mods::{delete_mod, set_mods_enabled_bulk, ModEntry, ModFailure, ModProfile, ModProgress};
use crate::views::store::mods_store::{self, active_install_for};
use crate::views::store::notifications_store::{Notice, NotifType};
use crate::views::store::Changed;
use crate::views::theme::{self, black, white, AMBER, LEADING_TIGHT, RADIUS_TINY, RADIUS_UI, WARNING};
use profiles::{plant_profiles, Editor, Profiles, Shown};
use rows::{Lists, ModList};

const DEFAULT_RELOAD_KEY: &str = "F10";
const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };

// ------------ Work In Flight ------------
// Replies cannot reach the panel, so what is running sits in a slot of the drawer's thread and marks the mods bit:
// the busy hold, the mods being switched and a profile just created, which the panel then picks.

#[derive(Clone, Default)]
pub struct Work {
    pub busy: bool,
    pub toggling: HashSet<String>,
    pub created: Option<String>,
}

// Changes the work in flight held on the drawer's thread and marks the mods as changed.
pub fn edit_work(cx: &mut Cx, change: impl FnOnce(&mut Work)) {
    change(cx.ui.slot::<Work>());
    cx.stores.changed.insert(Changed::MODS);
}

// Posts one warning listing each mod that failed and why, or nothing when none failed.
fn warn_failed(cx: &mut Cx, title: String, failed: &[ModFailure]) {
    if failed.is_empty() {
        return;
    }
    let text: Vec<String> = failed.iter().map(|f| format!("{}: {}", f.folder_name, f.error)).collect();
    cx.stores.notifications.push(Notice::new(NotifType::Warning, title, text.join("; ")), now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// Switches one mod on or off right away and counts it as pending once the backend takes it.
fn toggle_mod(cx: &mut Cx, id: GameId, entry: &ModEntry, on: bool) {
    if cx.ui.slot::<Work>().toggling.contains(&entry.mod_id) {
        return;
    }
    let (key, name) = (entry.mod_id.clone(), entry.name.clone());
    edit_work(cx, |work| {
        work.toggling.insert(key.clone());
    });
    let folder = entry.folder_name.clone();
    mods_store::edit(cx, |store| store.set_mods_enabled_local(std::slice::from_ref(&folder), on));
    set_mods_enabled_bulk(cx, id, vec![folder], on, move |cx, _, result| {
        edit_work(cx, |work| {
            work.toggling.remove(&key);
        });
        let changed = result.as_ref().map_or(0, |result| result.changed.len());
        if let Some(result) = result {
            mods_store::edit(cx, |store| store.add_pending(id.as_str(), changed as u32));
            let title = if on { "overlay.mods.switchOnFailed" } else { "overlay.mods.switchOffFailed" };
            warn_failed(cx, tv(title, &[("name", Arg::Text(name))]), &result.failed);
        }
        if changed == 0 {
            mods_store::refresh_if_current(cx, id.as_str());
        }
    });
}

// Adds a mod to a profile or takes it out, holding the tab busy until the reply comes.
fn set_membership(cx: &mut Cx, id: GameId, profile_id: &str, mod_id: &str, joining: bool) {
    edit_work(cx, |work| work.busy = true);
    let listed = vec![mod_id.to_string()];
    let (add, remove) = if joining { (listed, Vec::new()) } else { (Vec::new(), listed) };
    mods_store::set_profile_members(cx, id, profile_id, add, remove, |cx, _, _| {
        edit_work(cx, |work| work.busy = false)
    });
}

// Deletes a mod's folder, then reloads the mod lists.
fn uninstall(cx: &mut Cx, id: GameId, entry: &ModEntry) {
    edit_work(cx, |work| work.busy = true);
    delete_mod(cx, id, &entry.folder_name, Some(&entry.mod_id), move |cx, _, _| {
        edit_work(cx, |work| work.busy = false);
        refresh_all(cx, id);
    });
}

// Applies a profile unless one is already applying and warns about any mods it failed to switch.
fn apply(cx: &mut Cx, id: GameId, profile: &ModProfile, can_apply: bool) {
    if cx.stores.profiles.applying.is_some() {
        return;
    }
    let name = profile.name.clone();
    mods_store::apply_profile(cx, id, &profile.id, move |cx, _, result| {
        mods_store::refresh_if_current(cx, id.as_str());
        let Some(result) = result else {
            return;
        };
        if can_apply {
            let count = (result.enabled.len() + result.disabled.len()) as u32;
            mods_store::edit(cx, |store| store.add_pending(id.as_str(), count));
        }
        warn_failed(cx, tv("overlay.mods.profileSwitchFailed", &[("profile", Arg::Text(name))]), &result.failed);
    });
}

// ------------ Rules ------------
// What the tab works out from the stores: whether it is held, the loader line, the mods a profile lists that are gone,
// the search, what each row's switch does and what its menu offers.

// Tells whether the tab is held because work is running or either list is still loading.
pub fn held(busy: bool, applying: bool, loaded: bool, profiles_loaded: bool) -> bool {
    busy || applying || !loaded || !profiles_loaded
}

// Returns the loader line naming the loader and its version, or that it is not installed.
pub fn loader_label(status: Option<&ModsStatus>) -> String {
    let variant = status.and_then(|status| status.variant.clone());
    match (status.filter(|status| status.toolchain_installed), variant) {
        (Some(status), Some(variant)) => {
            let version = status.versions.get(&variant).map(|v| format!(" {v}")).unwrap_or_default();
            tv("overlay.mods.loaderLoaded", &[("loader", Arg::Text(format!("{}{version}", variant.to_uppercase())))])
        }
        (_, variant) => {
            let loader = variant.unwrap_or_else(|| "xxmi".to_string()).to_uppercase();
            tv("overlay.mods.loaderNotInstalled", &[("loader", Arg::Text(loader))])
        }
    }
}

// Returns how many mods a profile lists that are gone, never below zero.
pub fn missing(profile: Option<&ModProfile>) -> usize {
    profile.map_or(0.0, |p| p.mod_count - p.resolved_count).max(0.0) as usize
}

// Returns the filter text trimmed and lowercased for matching.
pub fn query_of(search: &str) -> String {
    search.trim().to_lowercase()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    Enable,
    Include,
}

// Works out whether a row's switch turns the mod on or puts it in the shown profile, and its state.
pub fn toggle_for(
    entry: &ModEntry,
    profile: Option<&ModProfile>,
    active: &str,
    locked: bool,
    toggling: &HashSet<String>,
    in_profile: &HashSet<String>,
) -> (Switch, ToggleProps) {
    match profile.filter(|profile| profile.id != active) {
        None => {
            let aria = tv("overlay.mods.useMod", &[("name", Arg::Text(entry.name.clone()))]);
            let disabled = locked || toggling.contains(&entry.mod_id);
            (Switch::Enable, ToggleProps { checked: entry.enabled, disabled, aria: Some(aria), compact: true })
        }
        Some(profile) => {
            let vars = [("name", Arg::Text(entry.name.clone())), ("profile", Arg::Text(profile.name.clone()))];
            let checked = in_profile.contains(&entry.mod_id);
            let aria = Some(tv("mods.list.toggleInclude", &vars));
            (Switch::Include, ToggleProps { checked, disabled: locked, aria, compact: true })
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Membership { member: bool, profile: String },
    Uninstall,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Uninstall,
}

impl Item {
    // Returns the menu item's label in the current language.
    fn label(&self) -> String {
        match self {
            Item::Membership { member: true, .. } => t("mods.row.removeFromProfile"),
            Item::Membership { profile, .. } => tv("mods.row.addTo", &[("profile", Arg::Text(profile.clone()))]),
            Item::Uninstall => t("common.uninstall"),
        }
    }

    // Returns the question an item asks before it runs, or none for profile moves.
    fn ask(&self) -> Option<Ask> {
        match self {
            Item::Membership { .. } => None,
            Item::Uninstall => Some(Ask::Uninstall),
        }
    }
}

// Returns the confirmation question shown before an uninstall.
fn question(ask: Ask) -> String {
    match ask {
        Ask::Uninstall => t("overlay.mods.uninstallConfirm"),
    }
}

// Returns a row's menu items: the profile move when a profile is shown, then Uninstall.
pub fn items_for(entry: &ModEntry, profile: Option<&ModProfile>, in_profile: &HashSet<String>) -> Vec<Item> {
    let membership = profile
        .map(|profile| Item::Membership { member: in_profile.contains(&entry.mod_id), profile: profile.name.clone() });
    membership.into_iter().chain([Item::Uninstall]).collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RowMenu {
    key: String,
    ask: Option<Ask>,
}

// ------------ Small Parts ------------
// The compact button, a plain line of text, the line shown while a list loads, the key-cap chip inside the pending
// note, and a slot that shows only while it holds something.

// Returns the props of a compact button with the given label and variant.
fn compact(label: String, variant: Variant, disabled: bool) -> ButtonProps {
    ButtonProps { label, variant, size: Size::Compact, disabled, ..ButtonProps::default() }
}

// Adds a text node that shrinks to fit and lets clicks pass through.
pub(super) fn words(scene: &mut Scene, parent: NodeId, look: TextLook) -> NodeId {
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    node
}

// Adds the dimmed loading line shown while a list loads.
pub fn loading_line(scene: &mut Scene, parent: NodeId) -> NodeId {
    words(scene, parent, label(&t("common.loading"), theme::sans(12.5, 400), white(0.45)))
}

// Adds a plain group node with the given style.
fn group(scene: &mut Scene, parent: NodeId, style: Style) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, style);
    node
}

// Returns a centred row style with the given gap that may wrap.
fn line(gap: f32, wrap: bool) -> Style {
    Style { align: Align::Center, gap: (gap, gap), wrap, ..flow() }
}

// Sets a node's style and shows or hides it.
fn show(scene: &mut Scene, node: NodeId, style: Style, on: bool) {
    scene.set_style(node, Style { display: if on { Display::Flex } else { Display::None }, ..style });
}

// Builds the amber pending note with the reload key drawn in a key-cap chip.
fn pending_look(cx: &mut Cx, count: u32, key: &str) -> TextLook {
    let vars = [("count", Arg::Number(f64::from(count))), ("key", Arg::Text(spaced_accelerator(key)))];
    let mut text = String::new();
    let mut runs = Vec::new();
    for piece in rich("overlay.mods.pending", &vars) {
        match piece {
            Piece::Text(part) => text.push_str(&part),
            Piece::Chip(part) => {
                let mut cap = label(&part, theme::mono(12.5, 400), white(1.0));
                cap.line_height = LEADING_TIGHT;
                let size = Stage::of(cx.ui).measure(&cap, 1.0);
                let chip = Some((size.width + 12.0, size.height + 4.0));
                let range = text.len()..text.len() + part.len();
                text.push_str(&part);
                runs.push(Run { range, chip, code: true, mono: true, color: Some(white(0.85)), ..Run::default() });
            }
            _ => {}
        }
    }
    let mut look = label(&text, theme::sans(12.5, 400), WARNING);
    (look.wrap, look.line_height, look.runs) = (Some(100_000.0), RELAXED, runs);
    look
}

// Builds the amber note saying the changes load at the next launch.
fn next_launch_look(count: u32) -> TextLook {
    let text = tv("overlay.mods.nextLaunch", &[("count", Arg::Number(f64::from(count)))]);
    let mut look = label(&text, theme::sans(12.5, 400), WARNING);
    (look.wrap, look.line_height) = (Some(100_000.0), RELAXED);
    look
}

// Tells whether the mod loader is running inside the game.
fn loaded_in_game(props: &PanelProps) -> bool {
    props.mods.as_ref().is_some_and(|status| status.loaded_in_game)
}

// Builds the dimmed wrapped line shown when mods are off for the game.
fn off_look(key: &str, measure: f32) -> TextLook {
    let mut look = label(&t(key), theme::sans(13.0, 400), white(0.45));
    (look.wrap, look.line_height) = (Some(measure), RELAXED);
    look
}

// ------------ The Tab ------------
// The profiles (their label and the loader, the chips, the actions and the missing note), the pending note, the
// install progress, the filter and the two lists; with mods off for the game, one line instead.

// Returns the store changes the overlay's Mods tab redraws for.
pub fn reads() -> Changed {
    Changed::MODS | Changed::PROFILES | Changed::OVERLAY | Changed::LANGUAGE
}

struct Cards {
    pending: NodeId,
    pending_text: NodeId,
    done: ActionButton,
    progress: NodeId,
    message: NodeId,
    percent: NodeId,
    bar: ProgressBar,
    filter: NodeId,
    field: NodeId,
    placeholder: String,
}

pub struct OverlayMods {
    node: NodeId,
    off: NodeId,
    off_in_game: bool,
    measure: f32,
    content: NodeId,
    profiles: Profiles,
    cards: Cards,
    in_profile: ModList,
    installed: ModList,
    drag: ModDrag,
    editor: Option<Editor>,
    props: PanelProps,
    selected: Option<String>,
    confirm_delete: bool,
    menu: Option<RowMenu>,
    search: String,
    following: bool,
    dragged_for: Option<String>,
}

// Returns the error given when the drawer's window has gone away.
fn gone() -> String {
    "the drawer's window is gone".to_string()
}

// Returns a column style with the given gap between children.
fn column(gap: f32) -> Style {
    Style { direction: Direction::Column, gap: (0.0, gap), ..flow() }
}

// Returns a style that takes the spare width and may shrink to nothing.
fn grown() -> Style {
    Style { grow: 1.0, basis: Dim::Px(0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() }
}

// Returns the style of the pending note card.
fn pending_style() -> Style {
    Style { align: Align::Start, gap: (12.0, 0.0), padding: pad(17.0, 13.0), ..flow() }
}

// Returns the style of the install progress card.
fn progress_style() -> Style {
    Style { padding: pad(17.0, 13.0), ..column(0.0) }
}

// Returns the style of the filter box.
fn filter_style() -> Style {
    Style { padding: pad(13.0, 9.0), ..line(9.0, false) }
}

// Plants the pending note, the install progress and the filter, all hidden at first.
fn plant_cards(cx: &mut Cx, parent: NodeId) -> Result<Cards, String> {
    let scene = cx.scene().ok_or_else(gone)?;
    let amber = |a: f32| Color { a, ..AMBER };
    let pending = scene.add(parent, Content::Box(plate(amber(0.08), Some((amber(0.3), false)), 10.0)));
    let pending_text = words(scene, pending, label("", theme::sans(12.5, 400), WARNING));
    scene.set_style(pending_text, grown());
    let done = ActionButton::plant(cx, pending, compact(t("common.done"), Variant::Neutral, false));
    let scene = cx.scene().ok_or_else(gone)?;
    let progress = scene.add(parent, Content::Box(plate(white(0.04), Some((white(0.08), false)), 10.0)));
    let margin = Edges { bottom: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
    let top = group(scene, progress, Style { justify: Align::Between, margin, ..line(0.0, false) });
    let message = words(scene, top, label("", theme::sans(12.0, 400), white(0.6)));
    scene.set_style(message, grown());
    let percent = words(scene, top, label("", theme::mono(12.0, 400), white(0.6)));
    let left = Edges { left: Dim::Px(12.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(percent, Style { margin: left, shrink: 0.0, ..flow() });
    let bar_props = ProgressProps { value: 0.0, size: BarSize::Md, aria: None, compact: true };
    let bar = ProgressBar::plant(cx, progress, bar_props);
    let scene = cx.scene().ok_or_else(gone)?;
    let filter = scene.add(parent, Content::Box(plate(black(0.28), Some((white(0.12), false)), RADIUS_UI)));
    scene.set_input(filter, Input { hit: Hit::Box, cursor: Cursor::Text, ..Input::default() });
    let icon = plant_icon(scene, filter, Icon { shape: SEARCH, size: 14.0, spin: false }, white(0.45));
    scene.set_input(icon, Input { hit: Hit::None, ..Input::default() });
    let field = scene.add(filter, Content::Field(filter_look(String::new())));
    scene.set_input(field, field::INPUT);
    let lift = Edges { top: Dim::Px(-1.0), bottom: Dim::Px(1.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(field, Style { size: (Dim::Auto, Dim::Px(18.75)), margin: lift, ..grown() });
    let cap =scene.add(filter, Content::Box(plate(white(0.08), None, RADIUS_TINY)));
    let auto = Edges { left: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(cap, Style { padding: pad(6.0, 2.0), margin: auto, shrink: 0.0, ..flow() });
    words(scene, cap, label("/", theme::mono(10.5, 400), white(0.55)));
    for (node, style) in [(pending, pending_style()), (progress, progress_style()), (filter, filter_style())] {
        show(scene, node, style, false);
    }
    let placeholder = String::new();
    Ok(Cards { pending, pending_text, done, progress, message, percent, bar, filter, field, placeholder })
}

// Returns the look of the filter field with the given placeholder.
fn filter_look(placeholder: String) -> FieldLook {
    FieldLook {
        text: label("", theme::sans(12.5, 400), white(1.0)),
        placeholder,
        placeholder_color: white(0.4),
        caret: white(1.0),
        selection: SELECTION,
        mask: false,
        max_len: None,
        digits: false,
        hidden: false,
    }
}

// Tells whether the loader is installed and mods are on for the game, so changes count as pending.
fn can_apply(props: &PanelProps) -> bool {
    props.mods.as_ref().is_some_and(|status| status.toolchain_installed && status.game_enabled)
}

// Finds the listed mod with the given id, or none when it is gone.
fn entry_of(cx: &Cx, key: &str) -> Option<ModEntry> {
    cx.stores.mods.mods.iter().find(|entry| entry.mod_id == key).cloned()
}

// Returns the install progress as a percent kept between 0 and 100, or 0 with none.
pub fn percent_of(progress: Option<&ModProgress>) -> f32 {
    progress.map_or(0.0, |progress| progress.percentage.clamp(0.0, 100.0) as f32)
}

impl OverlayMods {
    // Plants the Mods tab with its profiles, cards and lists, then loads the game's mods.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: &PanelProps, above: NodeId) -> Result<OverlayMods, String> {
        let measure = measure_of(cx, 13.0) * 70.0;
        let scene = cx.scene().ok_or_else(gone)?;
        let node = group(scene, parent, column(0.0));
        let off = words(scene, node, off_look("overlay.mods.modSupportOff", measure));
        scene.set_style(off, Style { max: (Dim::Px(measure), Dim::Auto), ..flow() });
        let content = group(scene, node, column(18.0));
        let profiles = plant_profiles(cx, content)?;
        let cards = plant_cards(cx, content)?;
        let in_profile = ModList::plant(cx, content, ListKind::Profile, t("mods.list.inProfile.title"));
        let installed = ModList::plant(cx, content, ListKind::Installed, t("mods.list.installed.title"));
        let mut panel = OverlayMods {
            node,
            off,
            off_in_game: false,
            measure,
            content,
            profiles,
            cards,
            in_profile,
            installed,
            drag: ModDrag::in_room(above),
            editor: None,
            props: props.clone(),
            selected: None,
            confirm_delete: false,
            menu: None,
            search: String::new(),
            following: false,
            dragged_for: None,
        };
        panel.reset(cx);
        panel.redraw(cx);
        Ok(panel)
    }

    // Takes new panel props, starting over when the game or its mod support changed.
    pub fn set(&mut self, cx: &mut Cx, props: &PanelProps) {
        let moved = (props.game, props.mods_usable) != (self.props.game, self.props.mods_usable);
        if !moved && *props == self.props {
            return;
        }
        self.props = props.clone();
        if moved {
            self.reset(cx);
        }
        self.redraw(cx);
    }

    // Redraws the tab for the turn's changes, reading profiles again once an install for the game ends.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(reads()) {
            return;
        }
        let (id, usable) = (self.props.game, self.props.mods_usable);
        let following = cx.stores.mods.progress.as_ref().is_some_and(|progress| progress.game_id == id.as_str());
        if std::mem::replace(&mut self.following, following) && !following && usable {
            mods_store::refresh_profiles_if_current(cx, id.as_str());
        }
        self.redraw(cx);
    }

    // Ends any drag and removes the profile chips, both lists and the tab from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.drag.end(cx);
        for chip in std::mem::take(&mut self.profiles.chips) {
            chip.remove(cx);
        }
        self.in_profile.remove(cx);
        self.installed.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Clears the selection, menu, filter, editor and drag, then reloads the game's mods and profiles.
    fn reset(&mut self, cx: &mut Cx) {
        let (id, usable) = (self.props.game, self.props.mods_usable);
        (self.selected, self.confirm_delete, self.menu) = (None, false, None);
        self.search.clear();
        self.close_editor(cx);
        self.drag.end(cx);
        if let Some(scene) = cx.scene() {
            field::set_value(scene, self.cards.field, "");
        }
        if usable {
            mods_store::refresh(cx, id.as_str());
            mods_store::refresh_profiles(cx, id.as_str());
        }
    }

    // Returns the selected profile, or the active one, once the game's profiles are loaded.
    fn profile(&self, cx: &Cx) -> Option<ModProfile> {
        let store = &cx.stores.profiles;
        if store.loaded_game.as_deref() != Some(self.props.game.as_str()) {
            return None;
        }
        selected_profile(&store.profiles, self.selected.as_deref(), &store.active_id).cloned()
    }

    // ------------ Drawing ------------
    // Everything is worked out again from the stores and only what changed is drawn.

    // Redraws the off note or the profiles, cards and lists from the stores and the props.
    fn redraw(&mut self, cx: &mut Cx) {
        let usable = self.props.mods_usable;
        let in_game = loaded_in_game(&self.props);
        let (off, measure) = (self.off, self.measure);
        let reworded = !usable && std::mem::replace(&mut self.off_in_game, in_game) != in_game;
        if let Some(scene) = cx.scene() {
            if reworded {
                let key = if in_game { "overlay.mods.offInGame" } else { "overlay.mods.modSupportOff" };
                scene.set_content(off, Content::Text(off_look(key, measure)));
            }
            show(scene, off, flow(), !usable && self.props.mods.is_some());
            show(scene, self.content, column(18.0), usable);
        }
        if !usable {
            return;
        }
        if let Some(created) = cx.ui.slot::<Work>().created.take() {
            self.selected = Some(created);
        }
        let work = cx.ui.slot::<Work>().clone();
        let game = self.props.game.as_str();
        let store = &cx.stores.mods;
        let loaded = store.loaded_game.as_deref() == Some(game);
        let listed = if loaded { store.mods.clone() } else { Vec::new() };
        let progress = store.progress.clone().filter(|progress| progress.game_id == game);
        let downloading = active_install_for(&store.installing, game);
        let pending = store.pending.get(game).copied().unwrap_or(0);
        let key = store.reload_keys.get(game).cloned().unwrap_or_else(|| DEFAULT_RELOAD_KEY.to_string());
        let profiles_store = &cx.stores.profiles;
        let profiles_loaded = profiles_store.loaded_game.as_deref() == Some(game);
        let profiles = if profiles_loaded { profiles_store.profiles.clone() } else { Vec::new() };
        let active = profiles_store.active_id.clone();
        let applying = profiles_store.applying.is_some();
        let locked = held(work.busy, applying, loaded, profiles_loaded);
        let profile = self.profile(cx);
        if self.dragged_for != profile.as_ref().map(|p| p.id.clone()) {
            self.dragged_for = profile.as_ref().map(|p| p.id.clone());
            self.drag.end(cx);
        }
        let shown = Shown { profiles: &profiles, loaded: profiles_loaded, active: &active, profile: profile.as_ref() };
        self.dress_profiles(cx, &shown, locked, applying);
        let (key, shown_progress) = (in_game.then_some(key), progress.as_ref().filter(|_| downloading.is_none()));
        self.dress_cards(cx, pending, key.as_deref(), shown_progress, loaded, &listed);
        let lists = Lists { listed: &listed, loaded, profiles_loaded, active: &active, profile: profile.as_ref() };
        self.dress_lists(cx, &lists, locked, &work.toggling);
    }
}

// ------------ The Cards ------------
// The amber note on changes still to load, with the reload key in a chip, or the next launch when the loader isn't in
// the game; the install progress while no download holds it, and the filter while there are mods.

impl OverlayMods {
    // Shows or hides the pending note, the install progress and the filter and fills them in.
    fn dress_cards(
        &mut self,
        cx: &mut Cx,
        pending: u32,
        key: Option<&str>,
        progress: Option<&ModProgress>,
        loaded: bool,
        listed: &[ModEntry],
    ) {
        let text = (pending > 0).then(|| match key {
            Some(key) => pending_look(cx, pending, key),
            None => next_launch_look(pending),
        });
        self.cards.done.set(cx, compact(t("common.done"), Variant::Neutral, false));
        if let Some(progress) = progress {
            self.cards.bar.set(
                cx,
                ProgressProps { value: percent_of(Some(progress)), size: BarSize::Md, aria: None, compact: true },
            );
        }
        let placeholder = tv("overlay.mods.filter", &[("count", Arg::Number(listed.len() as f64))]);
        let Some(scene) = cx.scene() else {
            return;
        };
        let c = &mut self.cards;
        show(scene, c.pending, pending_style(), text.is_some());
        if let Some(text) = text {
            scene.set_content(c.pending_text, Content::Text(text));
        }
        show(scene, c.progress, progress_style(), progress.is_some());
        if let Some(progress) = progress {
            let mut message = label(&progress.message, theme::sans(12.0, 400), white(0.6));
            message.trim = Trim::Ellipsis;
            scene.set_content(c.message, Content::Text(message));
            let mut figures =
                label(&format!("{}%", percent_of(Some(progress)).round()), theme::mono(12.0, 400), white(0.6));
            figures.tabular = true;
            scene.set_content(c.percent, Content::Text(figures));
        }
        show(scene, c.filter, filter_style(), loaded && !listed.is_empty());
        if placeholder != c.placeholder {
            scene.set_content(c.field, Content::Field(filter_look(placeholder.clone())));
            scene.set_access(c.field, Access::new(Role::TextInput, &placeholder));
            c.placeholder = placeholder;
        }
    }

    // ------------ Input ------------
    // Escape calls off a drag, gives up the name being typed or clears the filter, and "/" focuses the filter.
    // Each part is offered an event in turn, and the ones every part must see go to all of them.

    // Handles drags, Escape and the filter key, then hands the event to each part in turn.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if !self.props.mods_usable {
            return false;
        }
        if self.drag_event(cx, event) {
            return true;
        }
        match event {
            Event::Key(key) if key.vk == VK_ESCAPE && key.down => return self.escape(cx),
            Event::Char('/') => return self.focus_filter(cx),
            _ => {}
        }
        let everyone = shared(event);
        let parts: [fn(&mut OverlayMods, &mut Cx, &Event) -> bool; 5] = [
            OverlayMods::editor_event,
            OverlayMods::filter_event,
            OverlayMods::profiles_event,
            OverlayMods::cards_event,
            OverlayMods::lists_event,
        ];
        let mut took = false;
        for part in parts {
            took |= part(self, cx, event);
            if took && !everyone {
                return true;
            }
        }
        took
    }

    // Closes the profile name editor or clears the focused filter, and tells whether Escape was used.
    fn escape(&mut self, cx: &mut Cx) -> bool {
        let Some(scene) = cx.scene() else {
            return false;
        };
        let focused = focus::focused(scene);
        if let Some(editor) = self.editor.as_ref().filter(|editor| focused == Some(editor.field)) {
            if field::composing(scene, editor.field) {
                return true;
            }
            self.close_editor(cx);
            self.redraw(cx);
            return true;
        }
        if focused != Some(self.cards.field) || self.search.is_empty() {
            return false;
        }
        field::set_value(scene, self.cards.field, "");
        self.search.clear();
        self.redraw(cx);
        true
    }

    // Focuses the filter when the game has mods listed, and tells whether it did.
    fn focus_filter(&mut self, cx: &mut Cx) -> bool {
        let listed =
            cx.stores.mods.loaded_game.as_deref() == Some(self.props.game.as_str()) && !cx.stores.mods.mods.is_empty();
        let field = self.cards.field;
        match cx.scene().filter(|_| listed) {
            Some(scene) => {
                focus::focus(scene, Some(field), true);
                true
            }
            None => false,
        }
    }

    // Keeps the search in step with the filter field and focuses it when its box is clicked.
    fn filter_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let (field, frame) = (self.cards.field, self.cards.filter);
        let Some(scene) = cx.scene() else {
            return false;
        };
        match event {
            Event::Edited { node } if *node == field => self.search = field::value(scene, field),
            Event::Click { node, .. } if *node == frame => focus::focus(scene, Some(field), false),
            _ => return false,
        }
        self.redraw(cx);
        true
    }

    // Clears the pending count when Done on the pending note is pressed.
    fn cards_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.cards.bar.event(cx, event) {
            return false;
        }
        if self.cards.done.event(cx, event).is_none() {
            return false;
        }
        let game = self.props.game;
        mods_store::edit(cx, |store| store.clear_pending(game.as_str()));
        true
    }
}

// ------------ Tests ------------
// When the tab is held, the loader line, the gone count, the filter's query, what a row's switch does, what its menu
// offers and asks, and the install percent.

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn entry(id: &str, name: &str, enabled: bool) -> ModEntry {
        ModEntry { mod_id: id.to_string(), name: name.to_string(), enabled, ..ModEntry::default() }
    }

    fn profile(id: &str, name: &str) -> ModProfile {
        ModProfile { id: id.to_string(), name: name.to_string(), ..ModProfile::default() }
    }

    #[test]
    fn the_tab_is_held_while_busy_applying_or_either_list_is_loading() {
        assert!(!held(false, false, true, true));
        assert!(held(true, false, true, true) && held(false, true, true, true));
        assert!(held(false, false, false, true) && held(false, false, true, false));
    }

    #[test]
    fn the_loader_line_names_the_loader_its_version_and_whether_it_is_installed() {
        let loader = |text: &str| [("loader", Arg::Text(text.to_string()))];
        let versions = HashMap::from([("xxmi".to_string(), "1.4".to_string())]);
        let mut status =
            ModsStatus { toolchain_installed: true, variant: Some("xxmi".into()), versions, ..ModsStatus::default() };
        assert_eq!(loader_label(Some(&status)), tv("overlay.mods.loaderLoaded", &loader("XXMI 1.4")));
        status.versions.clear();
        assert_eq!(loader_label(Some(&status)), tv("overlay.mods.loaderLoaded", &loader("XXMI")));
        status.toolchain_installed = false;
        status.variant = Some("gimi".into());
        assert_eq!(loader_label(Some(&status)), tv("overlay.mods.loaderNotInstalled", &loader("GIMI")));
        assert_eq!(loader_label(None), tv("overlay.mods.loaderNotInstalled", &loader("XXMI")));
    }

    #[test]
    fn the_gone_count_and_the_query_never_go_wrong() {
        let mut picked = profile("p", "Raid");
        (picked.mod_count, picked.resolved_count) = (5.0, 3.0);
        assert_eq!((missing(Some(&picked)), missing(None)), (2, 0));
        (picked.mod_count, picked.resolved_count) = (1.0, 4.0);
        assert_eq!(missing(Some(&picked)), 0);
        assert_eq!(query_of("  HaT "), "hat");
        assert_eq!(percent_of(None), 0.0);
        let progress = |percentage: f64| ModProgress { percentage, ..ModProgress::default() };
        assert_eq!((percent_of(Some(&progress(140.0))), percent_of(Some(&progress(-5.0)))), (100.0, 0.0));
    }

    #[test]
    fn the_switch_turns_mods_on_unless_another_profile_is_shown() {
        let hat = entry("a", "Hat", true);
        let (none, busy) = (HashSet::new(), HashSet::from(["a".to_string()]));
        let raid = profile("p2", "Raid");
        let (switch, toggle) = toggle_for(&hat, None, "p1", false, &busy, &none);
        assert_eq!((switch, toggle.checked, toggle.disabled, toggle.compact), (Switch::Enable, true, true, true));
        assert_eq!(toggle.aria, Some(tv("overlay.mods.useMod", &[("name", Arg::Text("Hat".into()))])));
        assert_eq!(toggle_for(&hat, Some(&raid), "p2", false, &none, &none).0, Switch::Enable);
        let (switch, toggle) = toggle_for(&hat, Some(&raid), "p1", true, &none, &busy);
        assert_eq!((switch, toggle.checked, toggle.disabled), (Switch::Include, true, true));
        let vars = [("name", Arg::Text("Hat".into())), ("profile", Arg::Text("Raid".into()))];
        assert_eq!(toggle.aria, Some(tv("mods.list.toggleInclude", &vars)));
    }

    #[test]
    fn the_menu_offers_the_profile_move_and_uninstall_and_asks_first() {
        let hat = entry("a", "Hat", true);
        let raid = profile("p", "Raid");
        let (none, member) = (HashSet::new(), HashSet::from(["a".to_string()]));
        let joining = Item::Membership { member: false, profile: "Raid".into() };
        assert_eq!(items_for(&hat, Some(&raid), &none), [joining.clone(), Item::Uninstall]);
        let leaving = Item::Membership { member: true, profile: "Raid".into() };
        assert_eq!(items_for(&hat, Some(&raid), &member), [leaving.clone(), Item::Uninstall]);
        assert_eq!(items_for(&hat, None, &member), [Item::Uninstall]);
        assert_eq!(joining.label(), tv("mods.row.addTo", &[("profile", Arg::Text("Raid".into()))]));
        assert_eq!(leaving.label(), t("mods.row.removeFromProfile"));
        assert_eq!((leaving.ask(), Item::Uninstall.ask()), (None, Some(Ask::Uninstall)));
        assert_eq!(question(Ask::Uninstall), t("overlay.mods.uninstallConfirm"));
    }
}
