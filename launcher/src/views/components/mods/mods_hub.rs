// ------------ Mods Library ------------
// The Library view inside Mods. Ties together the mod list and the profiles list for one game, and handles turning
// mods on and off, uninstalling, checking for updates, rescanning the mods folder and dropping in mod files.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;

use peebify_ui::event::{Event, LayerId};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{Align, Border, BoxLook, Content, Corners, Dim, Direction, Edges, Fill, Style};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::{input, Color};

use super::mods_hub_list::{ListOut, ListProps, ModsHubList};
use super::mods_hub_profiles::{ModsHubProfiles, ProfilesOut, ProfilesProps};
use super::mods_hub_row::{filled, inert, selected_profile, shared};
use crate::views::app::{Cx, Screens};
use crate::views::components::ui::controls::{ActionButton, ButtonProps, Variant};
use crate::views::components::ui::popover_menu::menu_surface;
use crate::views::components::ui::{flow, label, pad, Icon};
use crate::views::data::games::{game, GameId};
use crate::views::lib::gamebanana::{update_game_banana_mod, ModUpdate};
use crate::views::lib::hooks::now_ms;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{ARROW_UP_CIRCLE, FOLDER_OPEN, REFRESH_CW, UPLOAD};
use crate::views::lib::ipc_mods::{delete_mod, import_mod_archive, open_mods_folder, set_mod_enabled};
use crate::views::lib::ipc_mods::{Imported, ModEntry, ModSourceKind};
use crate::views::store::modal_store::{self, Confirm};
use crate::views::store::mods_store::{self, active_install_for};
use crate::views::store::notifications_store::{Notice, NotifType};
use crate::views::store::Changed;
use crate::views::theme::{self, hairline, white, ACCENT_B, RADIUS_UI, Z_BANNER};

// ------------ Work In Flight ------------
// What the Library is doing for a game, kept outside the view so it outlives a redraw.
// A Library planted again starts idle, and a reply to a call made before that changes nothing.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Work {
    pub busy: bool,
    pub rescanning: bool,
    pub updating: Option<String>,
    pub updating_all: bool,
    pub toggling: HashSet<String>,
    pub created: Option<String>,
    pub planted: u64,
}

#[derive(Default)]
struct Works(HashMap<GameId, Work>);

// Returns the Library's work in flight for a game, idle when there is none.
pub fn work(cx: &mut Cx<'_>, id: GameId) -> Work {
    cx.ui.slot::<Works>().0.get(&id).cloned().unwrap_or_default()
}

// Changes the game's work in flight and marks the mods bit.
pub fn edit_work(cx: &mut Cx<'_>, id: GameId, change: impl FnOnce(&mut Work)) {
    change(cx.ui.slot::<Works>().0.entry(id).or_default());
    cx.stores.changed.insert(Changed::MODS);
}

// Returns the stamp of the Library planting the game's work belongs to.
pub fn planted(cx: &mut Cx<'_>, id: GameId) -> u64 {
    work(cx, id).planted
}

// Changes the game's work only when it still belongs to the same planting.
pub fn edit_work_from(cx: &mut Cx<'_>, id: GameId, planted: u64, change: impl FnOnce(&mut Work)) {
    let work = cx.ui.slot::<Works>().0.entry(id).or_default();
    if work.planted == planted {
        change(work);
        cx.stores.changed.insert(Changed::MODS);
    }
}

// Resets the game's work to idle under a new planting stamp.
fn restart_work(cx: &mut Cx<'_>, id: GameId) {
    let work = cx.ui.slot::<Works>().0.entry(id).or_default();
    *work = Work { planted: work.planted.wrapping_add(1), ..Work::default() };
}

// Reads the game's mods and profiles again when the game is still the one shown.
pub fn refresh_all(cx: &mut Cx<'_>, id: GameId) {
    mods_store::refresh_if_current(cx, id.as_str());
    mods_store::refresh_profiles_if_current(cx, id.as_str());
}

// Adds a notification and marks the notifications bit.
fn push(cx: &mut Cx<'_>, kind: NotifType, title: String, text: String) {
    cx.stores.notifications.push(Notice::new(kind, title, text), now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// Shows a short toast and marks the notifications bit.
fn toast(cx: &mut Cx<'_>, kind: NotifType, title: String, text: String) {
    cx.stores.notifications.toast(Notice::new(kind, title, text), now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// Warns that another mod is still installing.
fn still_installing(cx: &mut Cx<'_>) {
    push(cx, NotifType::Warning, t("mods.hub.stillInstallingTitle"), t("mods.hub.stillInstallingText"));
}

// Returns the game's name as a text argument.
fn game_name(id: GameId) -> Arg {
    Arg::Text(game(id).name.to_string())
}

// Builds the count argument for translated text.
fn count(n: usize) -> [(&'static str, Arg); 1] {
    [("count", Arg::Number(n as f64))]
}

// ------------ Rescan Summary ------------
// What a rescan found, worded as one list: new mods, mods gone, mods switched on or off outside Peebify, and mods
// renamed in their folder.

// Returns what a rescan changed as one line, or nothing when nothing changed.
pub fn rescan_summary(before: &[ModEntry], after: &[ModEntry]) -> Option<String> {
    let previous: HashMap<&str, &ModEntry> = before.iter().map(|m| (m.mod_id.as_str(), m)).collect();
    let current: HashSet<&str> = after.iter().map(|m| m.mod_id.as_str()).collect();
    let by_folder: HashMap<&str, &ModEntry> = before.iter().map(|m| (m.folder_name.as_str(), m)).collect();
    let added = after.iter().filter(|m| !previous.contains_key(m.mod_id.as_str())).count();
    let removed = before.iter().filter(|m| !current.contains(m.mod_id.as_str())).count();
    let switched =
        after.iter().filter(|m| previous.get(m.mod_id.as_str()).is_some_and(|prev| prev.enabled != m.enabled)).count();
    let renamed =
        after.iter().filter(|m| by_folder.get(m.folder_name.as_str()).is_some_and(|prev| prev.name != m.name)).count();
    let found = [
        (added, "mods.hub.rescan.newMods"),
        (removed, "mods.hub.rescan.goneMods"),
        (switched, "mods.hub.rescan.switched"),
        (renamed, "mods.hub.rescan.renamed"),
    ];
    let mut bits: Vec<String> = found.iter().filter(|(n, _)| *n > 0).map(|(n, key)| tv(key, &count(*n))).collect();
    let last = bits.pop()?;
    if bits.is_empty() {
        return Some(last);
    }
    let rest = bits.join(&t("mods.hub.rescan.listSeparator"));
    Some(tv("mods.hub.rescan.listLast", &[("rest", Arg::Text(rest)), ("last", Arg::Text(last))]))
}

// Tells whether a path ends in zip, 7z or rar, ignoring case.
pub fn is_archive(path: &str) -> bool {
    let lower = path.to_lowercase();
    [".zip", ".7z", ".rar"].iter().any(|ext| lower.ends_with(ext))
}

// Returns the updates for mods still installed, or none when they are for another game.
pub fn updates_for(updates: &[ModUpdate], shown: bool, mods: &[ModEntry]) -> Vec<ModUpdate> {
    let listed = |update: &&ModUpdate| mods.iter().any(|m| m.mod_id == update.mod_id);
    if !shown {
        return Vec::new();
    }
    updates.iter().filter(listed).cloned().collect()
}

// ------------ Calls ------------
// Importing, rescanning, checking and installing updates, switching mods, moving them in and out of a profile, and
// uninstalling. Only one install runs per game; a second asks to wait.

// Imports mod archives, picked or dropped, refusing while another install runs, and reports the result.
fn run_import(cx: &mut Cx<'_>, id: GameId, paths: Option<Vec<String>>) {
    let key = format!("{}:import", id.as_str());
    let updating = work(cx, id).updating.is_some();
    let installs = &mut cx.stores.mods;
    if updating || active_install_for(&installs.installing, id.as_str()).is_some() || !installs.begin_install(&key) {
        return still_installing(cx);
    }
    edit_work(cx, id, |work| work.busy = true);
    let planted = planted(cx, id);
    import_mod_archive(cx, id, paths, move |cx, _, result| {
        cx.stores.mods.end_install(&key);
        edit_work_from(cx, id, planted, |work| work.busy = false);
        match result {
            Some(Imported::Cancelled) => {}
            Some(Imported::Done { installed, failed }) => {
                let kind = if failed.is_empty() { NotifType::Success } else { NotifType::Warning };
                let title = if installed.is_empty() {
                    t("mods.hub.nothingInstalled")
                } else {
                    tv("mods.hub.importedTitle", &count(installed.len()))
                };
                let text = if failed.is_empty() { installed.join(", ") } else { failed.join("; ") };
                push(cx, kind, title, text);
            }
            None => refresh_all(cx, id),
        }
    });
}

// Reads the mods and profiles again and reports what changed once both are in.
fn rescan(cx: &mut Cx<'_>, id: GameId) {
    edit_work(cx, id, |work| work.rescanning = true);
    let before = cx.stores.mods.mods.clone();
    let scan = Rc::new(Rescan { planted: planted(cx, id), left: Cell::new(2), before });
    let profiles = Rc::clone(&scan);
    mods_store::prepare_profiles(cx, id, move |cx, _, prepared| {
        mods_store::commit_profiles(cx, prepared);
        rescanned(cx, id, &profiles);
    });
    mods_store::prepare(cx, id, move |cx, _, prepared| {
        mods_store::commit(cx, prepared);
        rescanned(cx, id, &scan);
    });
}

struct Rescan {
    planted: u64,
    left: Cell<u8>,
    before: Vec<ModEntry>,
}

// Counts down the rescan's replies and, after the last, tells what changed or that nothing did.
fn rescanned(cx: &mut Cx<'_>, id: GameId, scan: &Rescan) {
    scan.left.set(scan.left.get().saturating_sub(1));
    if scan.left.get() > 0 {
        return;
    }
    edit_work_from(cx, id, scan.planted, |work| work.rescanning = false);
    match rescan_summary(&scan.before, &cx.stores.mods.mods) {
        Some(changes) => {
            let text = tv("mods.hub.rescan.updatedText", &[("changes", Arg::Text(changes))]);
            push(cx, NotifType::Success, t("mods.hub.rescan.updatedTitle"), text);
        }
        None => {
            let text = tv("mods.hub.rescan.nothingText", &[("game", game_name(id))]);
            toast(cx, NotifType::Info, t("mods.hub.rescan.nothingTitle"), text);
        }
    }
}

// Checks GameBanana for mod updates and says what it found.
fn check_updates(cx: &mut Cx<'_>, id: GameId) {
    mods_store::check_updates(cx, id.as_str(), true, move |cx, _, found| match found {
        None => push(cx, NotifType::Warning, t("mods.hub.checkFailedTitle"), t("mods.hub.checkFailedText")),
        Some(found) if !found.is_empty() => {
            let names: Vec<String> = found.iter().map(|u| u.name.clone()).collect();
            push(cx, NotifType::Success, tv("mods.hub.updatesAvailable", &count(found.len())), names.join(", "));
        }
        Some(_) => {
            let text = tv("mods.hub.allCurrentText", &[("game", game_name(id))]);
            toast(cx, NotifType::Success, t("mods.hub.allCurrentTitle"), text);
        }
    });
}

// Takes the game's update install slot, warning and giving nothing when another install runs.
fn take_update_lock(cx: &mut Cx<'_>, id: GameId) -> Option<String> {
    let key = format!("{}:update", id.as_str());
    let installs = &mut cx.stores.mods;
    if active_install_for(&installs.installing, id.as_str()).is_some() || !installs.begin_install(&key) {
        still_installing(cx);
        return None;
    }
    cx.stores.changed.insert(Changed::MODS);
    Some(key)
}

// Updates one GameBanana mod to its newest file and says when it is done.
fn update_one(cx: &mut Cx<'_>, id: GameId, entry: ModEntry) {
    if work(cx, id).updating.is_some() {
        return;
    }
    let Some(key) = take_update_lock(cx, id) else {
        return;
    };
    let mod_id = entry.mod_id.clone();
    edit_work(cx, id, |work| work.updating = Some(mod_id.clone()));
    let planted = planted(cx, id);
    update_game_banana_mod(cx, id, &mod_id, None, move |cx, _, folder| {
        cx.stores.mods.end_install(&key);
        edit_work_from(cx, id, planted, |work| work.updating = None);
        mods_store::set_progress(cx, None);
        if folder.is_none() {
            return refresh_all(cx, id);
        }
        mods_store::edit(cx, |store| store.drop_update(&entry.mod_id));
        let text = tv("mods.hub.updatedNewest", &[("name", Arg::Text(entry.name.clone()))]);
        push(cx, NotifType::Success, t("mods.toast.updatedTitle"), text);
    });
}

// Starts updating every listed mod in turn, unless an update is already running.
fn update_all(cx: &mut Cx<'_>, id: GameId, queue: Vec<String>) {
    let now = work(cx, id);
    if now.updating_all || now.updating.is_some() {
        return;
    }
    let Some(key) = take_update_lock(cx, id) else {
        return;
    };
    edit_work(cx, id, |work| work.updating_all = true);
    let run = UpdateRun { id, key, planted: planted(cx, id) };
    update_next(cx, run, queue.into(), (0, 0));
}

struct UpdateRun {
    id: GameId,
    key: String,
    planted: u64,
}

// Updates the next mod in the queue, and after the last says how many were updated.
fn update_next(cx: &mut Cx<'_>, run: UpdateRun, mut queue: VecDeque<String>, (tried, done): (usize, usize)) {
    let (id, planted) = (run.id, run.planted);
    let Some(mod_id) = queue.pop_front() else {
        cx.stores.mods.end_install(&run.key);
        edit_work_from(cx, id, planted, |work| (work.updating, work.updating_all) = (None, false));
        mods_store::set_progress(cx, None);
        let (kind, title, text) = if done > 0 {
            let text = tv("mods.hub.updatedAllText", &[("game", game_name(id))]);
            (NotifType::Success, tv("mods.hub.updatedAllTitle", &count(done)), text)
        } else {
            (NotifType::Warning, t("mods.hub.nothingUpdated"), t("mods.hub.updatedAllFailed"))
        };
        push(cx, kind, title, text);
        if done < tried {
            refresh_all(cx, id);
        }
        return;
    };
    let listed = mod_id.clone();
    edit_work_from(cx, id, planted, |work| work.updating = Some(listed));
    let asked = mod_id.clone();
    update_game_banana_mod(cx, id, &asked, None, move |cx, _, folder| {
        let done = done + usize::from(folder.is_some());
        if folder.is_some() {
            mods_store::edit(cx, |store| store.drop_update(&mod_id));
        }
        update_next(cx, run, queue, (tried + 1, done));
    });
}

// Switches a mod on or off at once on screen, ignoring a mod already being switched.
fn toggle_enabled(cx: &mut Cx<'_>, id: GameId, entry: &ModEntry, on: bool, busy_from: Option<u64>) {
    let free = move |cx: &mut Cx<'_>| {
        if let Some(stamp) = busy_from {
            edit_work_from(cx, id, stamp, |work| work.busy = false);
        }
    };
    if work(cx, id).toggling.contains(&entry.mod_id) {
        return free(cx);
    }
    let mod_id = entry.mod_id.clone();
    edit_work(cx, id, |work| {
        work.toggling.insert(mod_id.clone());
    });
    let planted = planted(cx, id);
    mods_store::edit(cx, |store| store.patch_mod_local(&mod_id, Some(on), None));
    set_mod_enabled(cx, id, &entry.folder_name, on, move |cx, _, folder| {
        if let Some(folder) = folder.as_deref() {
            mods_store::edit(cx, |store| store.patch_mod_local(&mod_id, Some(on), Some(folder)));
        }
        edit_work_from(cx, id, planted, |work| {
            work.toggling.remove(&mod_id);
        });
        free(cx);
        if folder.is_none() {
            mods_store::refresh_if_current(cx, id.as_str());
        }
    });
}

// Puts a mod in or out of a profile, switching it too when that profile is active.
fn set_membership(cx: &mut Cx<'_>, id: GameId, profile: Option<(String, String)>, entry: ModEntry, inside: bool) {
    let Some((profile_id, active_id)) = profile else {
        return;
    };
    edit_work(cx, id, |work| work.busy = true);
    let planted = planted(cx, id);
    let moved = vec![entry.mod_id.clone()];
    let (add, remove) = if inside { (moved, Vec::new()) } else { (Vec::new(), moved) };
    let shown = profile_id.clone();
    mods_store::set_profile_members(cx, id, &profile_id, add, remove, move |cx, _, ok| {
        let now = cx.stores.mods.mods.iter().find(|m| m.mod_id == entry.mod_id).cloned().unwrap_or(entry);
        if ok && shown == active_id && now.enabled != inside {
            return toggle_enabled(cx, id, &now, inside, Some(planted));
        }
        edit_work_from(cx, id, planted, |work| work.busy = false);
    });
}

// Asks before uninstalling a mod, then deletes it and reads the lists again when that fails.
fn uninstall(cx: &mut Cx<'_>, id: GameId, entry: ModEntry) {
    let title = tv("mods.hub.uninstallTitle", &[("name", Arg::Text(entry.name.clone()))]);
    let on_confirm = Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| {
        edit_work(cx, id, |work| work.busy = true);
        let planted = planted(cx, id);
        delete_mod(cx, id, &entry.folder_name, Some(&entry.mod_id), move |cx, _, deleted| {
            edit_work_from(cx, id, planted, |work| work.busy = false);
            if !deleted {
                refresh_all(cx, id);
            }
        });
    });
    let confirm = Confirm {
        title,
        message: t("mods.hub.uninstallMessage"),
        confirm_label: Some(t("common.uninstall")),
        cancel_label: None,
        danger: true,
        on_confirm,
    };
    modal_store::open_confirm(cx.stores, confirm);
}

// ------------ Toolbar ------------
// Import, Open folder and Refresh always; Check for updates while some mod is from GameBanana, and Update all while
// more than one update waits.

struct Toolbar {
    node: NodeId,
    import: ActionButton,
    folder: ActionButton,
    refresh: ActionButton,
    check: Option<ActionButton>,
    update_all: Option<ActionButton>,
}

// Returns a toolbar button's 15 px icon.
fn icon(shape: &'static [&'static str], spin: bool) -> Option<Icon> {
    Some(Icon { shape, size: 15.0, spin })
}

// Returns a plain toolbar button's props.
fn plain(label: String, shape: &'static [&'static str], spin: bool, disabled: bool) -> ButtonProps {
    ButtonProps { label, icon: icon(shape, spin), disabled, ..ButtonProps::default() }
}

// Plants, updates or removes an optional toolbar button at its place in the bar.
fn keep(cx: &mut Cx, slot: &mut Option<ActionButton>, parent: NodeId, at: usize, props: Option<ButtonProps>) {
    match (props, slot.as_mut()) {
        (Some(props), Some(button)) => button.set(cx, props),
        (Some(props), None) => {
            let button = ActionButton::plant(cx, parent, props);
            if let Some(scene) = cx.scene() {
                scene.reorder(button.node, at);
            }
            *slot = Some(button);
        }
        (None, _) => {
            if let Some(button) = slot.take() {
                button.remove(cx);
            }
        }
    }
}

// ------------ Dropping Files ------------
// While files are held over the window the Library is outlined in the accent and a glass label in the middle of the
// window says to drop them.

struct DropLabel {
    layer: LayerId,
}

impl DropLabel {
    // Opens the glass Drop to import label in the middle of the window.
    fn open(cx: &mut Cx) -> Option<DropLabel> {
        let look = menu_surface();
        let scene = cx.scene()?;
        let (layer, group) = layer::open_layer(scene, Z_BANNER, Dismiss::default());
        scene.set_style(group, Style { align: Align::Center, justify: Align::Center, ..filled() });
        scene.set_input(group, inert());
        let card = scene.add(group, Content::Glass(look));
        scene.set_style(card, Style { padding: pad(33.0, 21.0), ..flow() });
        let text = label(&t("mods.hub.dropToImport"), theme::sans(15.0, 500), white(1.0));
        let text = scene.add(card, Content::Text(text));
        scene.set_style(text, flow());
        Some(DropLabel { layer })
    }

    // Closes the drop label's layer.
    fn close(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            layer::close_layer(scene, self.layer);
        }
    }
}

// Adds the accent ring drawn around the Library while files are held over it.
fn outline(scene: &mut Scene, parent: NodeId) -> NodeId {
    let ring = Border { width: 2.0, ..hairline(Color { a: 0.6, ..ACCENT_B }) };
    let radius = Corners::all(RADIUS_UI + 2.0);
    let look = BoxLook { fill: Fill::None, border: Some(ring), radius, shadows: Vec::new() };
    let node = scene.add(parent, Content::Box(look));
    scene.set_style(node, Style { inset: Edges::all(Dim::Px(-2.0)), ..filled() });
    scene.set_input(node, inert());
    node
}

// ------------ The Library ------------
// The toolbar above two columns: the profiles box and the lists.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubOut {
    Took,
    Browse,
    OpenGameBanana { mod_id: i64, name: String, thumbnail_url: Option<String> },
}

pub struct ModsHub {
    pub node: NodeId,
    id: GameId,
    toolbar: Toolbar,
    profiles: ModsHubProfiles,
    list: ModsHubList,
    selected: Option<String>,
    ring: Option<NodeId>,
    drop: Option<DropLabel>,
}

impl ModsHub {
    // Returns the store changes the Library redraws for.
    pub fn reads() -> Changed {
        Changed::MODS | Changed::PROFILES | Changed::LANGUAGE
    }

    // Plants the Library for a game with its toolbar, profiles and lists, and lets files be dropped on it.
    pub fn plant(cx: &mut Cx, parent: NodeId, id: GameId, gamebanana: bool) -> ModsHub {
        restart_work(cx, id);
        let (node, bar, grid) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, ..flow() });
                let bar = scene.add(node, Content::Group);
                let margin = Edges { bottom: Dim::Px(16.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(bar, Style { wrap: true, align: Align::Center, gap: (8.0, 8.0), margin, ..flow() });
                let grid = scene.add(node, Content::Group);
                scene.set_style(grid, Style { gap: (16.0, 16.0), ..flow() });
                (node, bar, grid)
            }
            None => (parent, parent, parent),
        };
        let import = ActionButton::plant(cx, bar, plain(t("mods.hub.importMod"), UPLOAD, false, false));
        let folder = ActionButton::plant(cx, bar, plain(t("common.openFolder"), FOLDER_OPEN, false, true));
        let refresh = ActionButton::plant(cx, bar, plain(t("common.refresh"), REFRESH_CW, false, true));
        let toolbar = Toolbar { node: bar, import, folder, refresh, check: None, update_all: None };
        let profiles = ModsHubProfiles::plant(cx, grid, id);
        let list = ModsHubList::plant(cx, grid, id, gamebanana);
        input::accept_files(cx.ui, cx.window, true);
        mods_store::refresh_profiles(cx, id.as_str());
        let mut hub = ModsHub { node, id, toolbar, profiles, list, selected: None, ring: None, drop: None };
        hub.update(cx);
        hub
    }

    // Redraws the toolbar, profiles and lists from the mods and profiles stores.
    pub fn update(&mut self, cx: &mut Cx) {
        let id = self.id;
        if let Some(created) = cx.ui.slot::<Works>().0.get_mut(&id).and_then(|work| work.created.take()) {
            self.selected = Some(created);
        }
        if cx.stores.mods.installed_game.take().is_some_and(|game| game == id.as_str()) {
            mods_store::refresh_profiles_if_current(cx, id.as_str());
        }
        let now = work(cx, id);
        let store = &cx.stores.mods;
        let loaded = store.status.is_some() && store.loaded_game.as_deref() == Some(id.as_str());
        let tools = loaded && store.status.as_ref().is_some_and(|s| s.toolchain_installed);
        let can_apply = tools && store.status.as_ref().is_some_and(|s| s.game_enabled);
        let downloading = active_install_for(&store.installing, id.as_str());
        let updates = updates_for(&store.updates, store.updates_game.as_deref() == Some(id.as_str()), &store.mods);
        let has_gamebanana = store.mods.iter().any(|m| m.source.kind == ModSourceKind::Gamebanana);
        let checking = store.checking_updates;
        let profiles = &cx.stores.profiles;
        let applying = profiles.applying.is_some();
        let profile = selected_profile(&profiles.profiles, self.selected.as_deref(), &profiles.active_id).cloned();
        let profile_is_active = profile.as_ref().is_some_and(|p| p.id == profiles.active_id);
        let busy = now.busy;
        let bar = self.toolbar.node;
        let import_off = busy || downloading.is_some() || now.updating.is_some();
        self.toolbar.import.set(cx, plain(t("mods.hub.importMod"), UPLOAD, false, import_off));
        self.toolbar.folder.set(cx, plain(t("common.openFolder"), FOLDER_OPEN, false, !tools));
        self.toolbar.refresh.set(cx, plain(t("common.refresh"), REFRESH_CW, now.rescanning, now.rescanning || !loaded));
        let check = has_gamebanana.then(|| {
            let text = if checking { t("common.checking") } else { t("common.checkForUpdates") };
            plain(text, ARROW_UP_CIRCLE, checking, checking || !loaded || busy)
        });
        keep(cx, &mut self.toolbar.check, bar, 3, check);
        let all = (updates.len() > 1).then(|| {
            let text =
                if now.updating_all { t("common.updating") } else { tv("mods.hub.updateAll", &count(updates.len())) };
            let disabled = now.updating_all || now.updating.is_some() || downloading.is_some() || busy;
            ButtonProps { label: text, variant: Variant::Accent, disabled, ..ButtonProps::default() }
        });
        let at = 3 + usize::from(self.toolbar.check.is_some());
        keep(cx, &mut self.toolbar.update_all, bar, at, all);
        let selected = profile.as_ref().map(|p| p.id.clone());
        self.profiles.update(cx, ProfilesProps { can_apply, selected, disabled: busy || !loaded });
        let list = ListProps {
            loaded,
            profile,
            profile_is_active,
            busy: busy || applying,
            toggling: now.toggling,
            downloading,
            updates: updates.into_iter().map(|u| (u.mod_id.clone(), u)).collect(),
            updating: now.updating,
        };
        self.list.update(cx, list);
    }

    // Routes dropped files, toolbar presses, profile picks and list choices to their calls.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<HubOut> {
        let id = self.id;
        if let Event::Files { over, paths, .. } = event {
            self.files(cx, *over, paths);
            return Some(HubOut::Took);
        }
        if let Some(out) = self.toolbar_event(cx, event) {
            return Some(out);
        }
        if shared(event) {
            let profiles = self.profiles.event(cx, event).is_some();
            let lists = self.list.event(cx, event).is_some();
            return (profiles || lists).then_some(HubOut::Took);
        }
        match self.profiles.event(cx, event) {
            Some(ProfilesOut::Select(picked)) => {
                self.selected = Some(picked);
                self.update(cx);
                return Some(HubOut::Took);
            }
            Some(ProfilesOut::Took) => return Some(HubOut::Took),
            None => {}
        }
        let out = self.list.event(cx, event)?;
        let profile = {
            let profiles = &cx.stores.profiles;
            let shown = selected_profile(&profiles.profiles, self.selected.as_deref(), &profiles.active_id);
            shown.map(|p| (p.id.clone(), profiles.active_id.clone()))
        };
        match out {
            ListOut::Took => {}
            ListOut::Toggle { entry, on } => toggle_enabled(cx, id, &entry, on, None),
            ListOut::Add(entry) => set_membership(cx, id, profile, entry, true),
            ListOut::Remove(entry) => set_membership(cx, id, profile, entry, false),
            ListOut::Uninstall(entry) => uninstall(cx, id, entry),
            ListOut::Update(entry) => update_one(cx, id, entry),
            ListOut::Retry => mods_store::refresh(cx, id.as_str()),
            ListOut::Browse => return Some(HubOut::Browse),
            ListOut::OpenGameBanana(entry) => {
                let Some(mod_id) = entry.source.gb_mod_id else {
                    return Some(HubOut::Took);
                };
                let (name, thumbnail_url) = (entry.name, entry.thumbnail_url);
                return Some(HubOut::OpenGameBanana { mod_id: mod_id as i64, name, thumbnail_url });
            }
        }
        Some(HubOut::Took)
    }

    // Removes the Library, closing the drop label and no longer accepting dropped files.
    pub fn remove(mut self, cx: &mut Cx) {
        input::accept_files(cx.ui, cx.window, false);
        if let Some(drop) = self.drop.take() {
            drop.close(cx);
        }
        self.profiles.remove(cx);
        self.list.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Runs the toolbar button that was pressed, giving nothing when none was.
    fn toolbar_event(&mut self, cx: &mut Cx, event: &Event) -> Option<HubOut> {
        let id = self.id;
        if self.toolbar.import.event(cx, event).is_some() {
            run_import(cx, id, None);
        } else if self.toolbar.folder.event(cx, event).is_some() {
            open_mods_folder(cx, id);
        } else if self.toolbar.refresh.event(cx, event).is_some() {
            rescan(cx, id);
        } else if self.toolbar.check.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            check_updates(cx, id);
        } else if self.toolbar.update_all.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            let store = &cx.stores.mods;
            let shown = store.updates_game.as_deref() == Some(id.as_str());
            let queue = updates_for(&store.updates, shown, &store.mods).into_iter().map(|u| u.mod_id).collect();
            update_all(cx, id, queue);
        } else {
            return None;
        }
        Some(HubOut::Took)
    }

    // Outlines the Library while files are held over it and imports the archives dropped.
    fn files(&mut self, cx: &mut Cx, over: bool, paths: &[PathBuf]) {
        self.dragging(cx, over);
        if over || paths.is_empty() {
            return;
        }
        let archives: Vec<String> =
            paths.iter().map(|path| path.to_string_lossy().into_owned()).filter(|path| is_archive(path)).collect();
        if archives.is_empty() {
            push(cx, NotifType::Warning, t("mods.hub.notModFileTitle"), t("mods.hub.notModFileText"));
            return;
        }
        run_import(cx, self.id, Some(archives));
    }

    // Shows or hides the drop outline and label.
    fn dragging(&mut self, cx: &mut Cx, on: bool) {
        match (on, self.ring) {
            (true, None) => {
                self.ring = cx.scene().map(|scene| outline(scene, self.node));
                self.drop = DropLabel::open(cx);
            }
            (false, Some(ring)) => {
                if let Some(scene) = cx.scene() {
                    scene.remove(ring);
                }
                self.ring = None;
                if let Some(drop) = self.drop.take() {
                    drop.close(cx);
                }
            }
            _ => {}
        }
    }
}

// ------------ Tests ------------
// The rescan summary's wording, which dropped files count as mods, and which updates the Library lists.

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, name: &str, folder: &str, enabled: bool) -> ModEntry {
        ModEntry {
            mod_id: id.to_string(),
            name: name.to_string(),
            folder_name: folder.to_string(),
            enabled,
            ..ModEntry::default()
        }
    }

    #[test]
    fn a_rescan_with_no_changes_says_nothing() {
        let list = vec![entry("a", "Hat", "hat", true)];
        assert_eq!(rescan_summary(&list, &list), None);
    }

    #[test]
    fn one_change_is_said_alone_and_several_are_joined_with_and() {
        let before = vec![entry("a", "Hat", "hat", true), entry("b", "Coat", "coat", true)];
        let mut added = before.clone();
        added.push(entry("c", "Bow", "bow", true));
        assert_eq!(rescan_summary(&before, &added).as_deref(), Some("1 new mod"));
        let after =
            vec![entry("a", "Cap", "hat", false), entry("c", "Bow", "bow", true), entry("d", "Axe", "axe", true)];
        let said = "2 new mods, 1 mod gone, 1 switched on or off and 1 renamed";
        assert_eq!(rescan_summary(&before, &after).as_deref(), Some(said));
    }

    #[test]
    fn only_zip_7z_and_rar_files_are_imported() {
        assert!(is_archive("C:\\Mods\\Hat.ZIP") && is_archive("a.7z") && is_archive("b.rar"));
        assert!(!is_archive("c.txt") && !is_archive("zip"));
    }

    #[test]
    fn updates_list_only_this_games_installed_mods() {
        let update = |id: &str| ModUpdate { mod_id: id.to_string(), ..ModUpdate::default() };
        let mods = vec![entry("a", "Hat", "hat", true)];
        let listed = updates_for(&[update("a"), update("gone")], true, &mods);
        assert_eq!(listed.iter().map(|u| u.mod_id.as_str()).collect::<Vec<_>>(), ["a"]);
        assert!(updates_for(&[update("a")], false, &mods).is_empty());
    }
}
