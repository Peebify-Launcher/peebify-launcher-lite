// ------------ Install Dialog ------------
// The install dialog's right pane: the folder, quality, voice and pack options and the actions, or a Steam guide.
// It is seeded from the preloaded snapshot and every late line keeps its height, so the dialog never resizes.

use std::collections::HashMap;

use peebify_ui::event::{Access, Event, Focus, Role};
use peebify_ui::look::{Align, Columns, Content, Dim, Direction, Display, Edges, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::text::TextLook;
use serde_json::json;

use super::install_modal_side::{
    callout, card, column, draw_card, folder_name_for, leaf_of, packs_grid, parent_of, root_length, section, space,
    steam_guide, too_deep, with_game_folder, words, wrapped, CardLook, Details, DetailsLook, InstallSide, LinkButton,
    PacksLook, QualityCard, SideProps, Slot, LINK, RETRY,
};
use crate::views::app::{self, Cx, Screens};
use crate::views::components::ui::controls::{
    ActionButton, ButtonProps, SegmentProps, SegmentedControl, Toggle, ToggleProps, Variant,
};
use crate::views::components::ui::tooltip::{Hint, HintProps};
use crate::views::components::ui::{activated, flow, label, lit, pad, plant_icon, plate, pressable, Icon};
use crate::views::data::games::{game, is_managed, GameId, ResourceQuality};
use crate::views::lib::format::fmt_bytes;
use crate::views::lib::game_actions::{check_linked_install, linked_unchecked_text, load_quality, quality_state};
use crate::views::lib::hooks::now_ms;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{FOLDER_OPEN, FOLDER_SEARCH, LOADER_2, SCAN_SEARCH};
use crate::views::lib::install_preload::{peek_install, preload_install, refresh_install, InstallSnapshot};
use crate::views::lib::ipc::{
    open_external, set_config_value, QualitySize, ResourceQualityInfo, VoicePackLanguage, DEFAULT_VOICE_PACK,
    RESOURCE_QUALITY_OPTIONS, VOICE_PACK_OPTIONS,
};
use crate::views::lib::ipc_games::{
    detect_default_game_install, get_content_packs, get_disk_space, get_install_preview, locate_game_install,
    select_install_directory, set_content_packs, start_download, ContentPack, ContentPackList, DiskSpace,
    InstallPreview, InstallPreviewResult, LocateResult,
};
use crate::views::store::customization_store::{self, ConfigSection};
use crate::views::store::modal_store::{self, Modal};
use crate::views::store::notifications_store::{Notice, NotifType};
use crate::views::store::{Changed, Stores};
use crate::views::theme::{self, black, white, RADIUS_UI};

pub const INVALID_PATH_CHARS: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

// ------------ What The Lines Say ------------
// The reason a size preview failed, shown only when it is a short plain sentence; the content packs saved (none when
// every one is chosen); and how a pack reads.

// Returns the preview error when it is a short plain sentence, else the generic unreachable reason.
pub fn preview_reason(error: Option<&str>) -> String {
    let plain = |error: &&str| {
        let lower = error.to_lowercase();
        let technical = ["http", "{", "}", "status", "error"].iter().any(|word| lower.contains(word));
        error.encode_utf16().count() <= 100 && (error.ends_with('.') || error.ends_with('!')) && !technical
    };
    error.filter(plain).map_or_else(|| t("install.details.unreachable"), str::to_string)
}

// Returns the chosen pack tags, or nothing when every pack is chosen.
pub fn chosen_tags(packs: &[ContentPack]) -> Option<Vec<String>> {
    let chosen: Vec<String> = packs.iter().filter(|pack| pack.selected).map(|pack| pack.tag.clone()).collect();
    (chosen.len() != packs.len()).then_some(chosen)
}

// Returns a pack's size line, led by its tag when the pack has a language.
fn pack_meta(pack: &ContentPack) -> String {
    match &pack.language {
        Some(_) => format!("{} \u{b7} {}", pack.tag, fmt_bytes(pack.bytes)),
        None => fmt_bytes(pack.bytes),
    }
}

// ------------ Saving A Choice ------------
// The quality and the voice pack are saved as the customization store saves them, and the sizes are asked again
// only once the backend has the new choice.

// Saves a quality or voice choice through the customization store, then runs the follow-up once saved.
fn save_choice(
    cx: &mut Cx,
    id: GameId,
    section: ConfigSection,
    field: &str,
    value: &'static str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens) + 'static,
) {
    let n = cx.stores.customization.begin_config(section, id, value);
    cx.stores.changed.insert(Changed::CUSTOMIZATION);
    let key = format!("games.{}.{field}", id.as_str());
    set_config_value(cx, &key, json!(value), move |cx, screens, saved| {
        if cx.stores.customization.settle_config(section, id, value, n, saved) {
            cx.stores.changed.insert(Changed::CUSTOMIZATION);
        }
        then(cx, screens);
    });
}

// Pushes a toast with the given kind, title and text.
fn notify(stores: &mut Stores, kind: NotifType, title: String, text: String) {
    stores.notifications.push(Notice::new(kind, title, text), now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// Returns the open install dialog's body for this game, if it is still shown.
fn body(screens: &mut Screens, id: GameId) -> Option<&mut InstallModalBody> {
    app::modal_root(screens)?.install(id)
}

// Closes the modal when it is the install dialog for this game, and leaves any other one alone.
fn close_if_shown(stores: &mut Stores, id: GameId) {
    if matches!(stores.modal.modal, Some(Modal::Install(shown)) if shown == id) {
        modal_store::close(stores);
    }
}

// ------------ The Dialog's State ------------
// What the dialog shows, seeded from the preloaded snapshot. Sizes asked again drop answers a newer ask overtook, and
// content pack saves go one at a time, the newest choice last.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstallProps {
    pub id: GameId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallOut {
    Close,
}

#[derive(Default)]
struct State {
    path: String,
    max_root_length: f64,
    folder_name: String,
    free: f64,
    total: f64,
    loading: bool,
    starting: bool,
    detecting: bool,
    preview: Option<InstallPreview>,
    preview_failed: bool,
    preview_error: Option<String>,
    refreshing: bool,
    packs: Option<Vec<ContentPack>>,
    packs_failed: bool,
    quality_busy: bool,
    changed: bool,
    preview_request: u64,
    packs_request: u64,
    saving_packs: bool,
    next_packs: Option<Option<Vec<String>>>,
    seed_quality: Option<ResourceQualityInfo>,
}

impl State {
    // Builds the state from the preloaded snapshot, loading only for a managed game with no snapshot yet.
    fn seeded(seed: Option<InstallSnapshot>, managed: bool) -> State {
        let mut state = State { loading: managed && seed.is_none(), ..State::default() };
        if let Some(seed) = seed {
            state.seed_quality = seed.quality.clone();
            state.apply(seed);
        }
        state
    }

    // Copies a preloaded snapshot's folder, disk, sizes and packs into the state and ends loading.
    fn apply(&mut self, snap: InstallSnapshot) {
        (self.path, self.max_root_length, self.folder_name) = (snap.path, snap.max_root_length, snap.folder_name);
        (self.free, self.total) = (snap.free, snap.total);
        (self.preview, self.preview_failed, self.preview_error) =
            (snap.preview, snap.preview_failed, snap.preview_error);
        (self.packs, self.packs_failed, self.loading) = (snap.packs, snap.packs_failed, false);
    }

    // Tells whether the size preview is still awaited, neither in nor failed.
    fn pending(&self) -> bool {
        self.preview.is_none() && !self.preview_failed
    }

    // Tells whether the chosen folder is deeper than the game allows.
    fn deep(&self) -> bool {
        too_deep(&self.path, self.max_root_length)
    }
}

// ------------ The Drawn Parts ------------
// The pieces whose shape changes with the state: the quality cards, the content pack list, and the lines under them.

struct Folder {
    hint: Hint,
    parent: NodeId,
    leaf: NodeId,
    browse: NodeId,
    locate: LinkButton,
    detect: LinkButton,
    detect_icon: NodeId,
    drawn: Option<(String, bool, bool)>,
}

struct Managed {
    folder: Folder,
    cards: Vec<QualityCard>,
    voice: Option<SegmentedControl>,
    packs: Slot,
    packs_drawn: Option<PacksLook>,
    toggles: Vec<(String, Toggle)>,
    packs_retry: Option<LinkButton>,
    details: Details,
    short: Slot,
    deep: Slot,
    warned: Option<(Option<String>, Option<String>)>,
}

enum Pane {
    Managed(Box<Managed>),
    Steam(Option<NodeId>),
}

pub struct InstallModalBody {
    pub node: NodeId,
    pub title: NodeId,
    id: GameId,
    side: InstallSide,
    pane: Pane,
    cancel: ActionButton,
    action: ActionButton,
    state: State,
}

impl InstallModalBody {
    // Plants the dialog body with both panes and buttons, then fetches what the snapshot did not bring.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: InstallProps) -> InstallModalBody {
        let id = props.id;
        let managed = is_managed(id);
        let seed = if managed { peek_install(cx.ui, id) } else { None };
        let seed_path = seed.as_ref().map(|seed| seed.path.clone()).filter(|path| !path.is_empty());
        let had_seed = seed.is_some();
        let state = State::seeded(seed, managed);
        let node = cx.scene().map_or(parent, |scene| {
            let node = scene.add(parent, Content::Group);
            scene.set_style(node, flow());
            node
        });
        let side = InstallSide::plant(cx, node, side_props(id, &state));
        let (pane_node, title) = cx.scene().map_or((parent, parent), |scene| {
            let pane = scene.add(node, Content::Group);
            let style = Style { padding: Edges::all(22.0), grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(16.0) };
            scene.set_style(pane, style);
            let heading = tv("install.title", &[("game", Arg::Text(game(id).name.to_string()))]);
            let look = wrapped(&heading, 16.0, 600, white(1.0), 1.25);
            let title = words(scene, pane, TextLook { font: theme::display(16.0, 600), ..look });
            scene.set_access(title, Access::new(Role::Heading(2), &heading));
            (pane, title)
        });
        let pane = match managed {
            true => plant_managed(cx, pane_node, id).map_or(Pane::Steam(None), |pane| Pane::Managed(Box::new(pane))),
            false => plant_steam(cx, pane_node, id),
        };
        let footer = cx.scene().map_or(pane_node, |scene| {
            let footer = scene.add(pane_node, Content::Group);
            let top = Edges { top: Dim::Px(if managed { 0.0 } else { 4.0 }), ..Edges::all(Dim::Px(0.0)) };
            scene.set_style(footer, Style { justify: Align::End, gap: (10.0, 0.0), margin: top, ..flow() });
            footer
        });
        let cancel =
            ActionButton::plant(cx, footer, ButtonProps { label: t("common.cancel"), ..ButtonProps::default() });
        let action = ActionButton::plant(cx, footer, ButtonProps::default());
        let mut dialog = InstallModalBody { node, title, id, side, pane, cancel, action, state };
        dialog.redraw(cx);
        if let Some(path) = seed_path {
            get_disk_space(cx, Some(&path), move |cx, screens, disk| {
                if let Some(body) = body(screens, id) {
                    body.disk(cx, disk);
                }
            });
        }
        if managed && !had_seed {
            preload_install(cx, id, false, move |cx, screens, snap| {
                if let Some(body) = body(screens, id) {
                    body.state.apply(snap);
                    body.redraw(cx);
                }
            });
        }
        load_quality(cx, id, true);
        dialog
    }

    // Returns the game this dialog installs.
    pub fn game(&self) -> GameId {
        self.id
    }

    // Draws the dialog again from the stores when the props are for the same game.
    pub fn set(&mut self, cx: &mut Cx, props: InstallProps) {
        if props.id == self.id {
            self.redraw(cx);
        }
    }

    // Handles the buttons, the Steam help step and the managed pane, returning Close to shut the dialog.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<InstallOut> {
        if self.cancel.event(cx, event).is_some() {
            return Some(InstallOut::Close);
        }
        if self.action.event(cx, event).is_some() {
            return self.act(cx);
        }
        if let Pane::Steam(step) = self.pane {
            let url = game(self.id).install_help_url.filter(|_| step.is_some_and(|step| activated(cx, step, event)));
            if let Some(url) = url {
                open_external(cx, url);
            }
            return None;
        }
        self.managed_event(cx, event)
    }

    // Removes the dialog, refreshing the preloaded snapshot first when a choice was changed.
    pub fn remove(self, cx: &mut Cx) {
        if self.state.changed {
            refresh_install(cx, self.id);
        }
        if let Pane::Managed(managed) = self.pane {
            managed.folder.hint.remove(cx);
            managed.details.hint.remove(cx);
        }
        self.side.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Starts the download into the chosen folder and closes, or locates the install for a Steam game.
    fn act(&mut self, cx: &mut Cx) -> Option<InstallOut> {
        if !is_managed(self.id) {
            self.locate(cx);
            return None;
        }
        let state = &mut self.state;
        if state.path.is_empty() || state.starting || state.deep() {
            return None;
        }
        state.starting = true;
        let name = game(self.id).name;
        let on_queued = Box::new(move |cx: &mut Cx<'_>, _: &mut Screens| {
            let title = tv("install.toast.installingTitle", &[("game", Arg::Text(name.to_string()))]);
            notify(cx.stores, NotifType::Progress, title, t("install.toast.installingText"));
        });
        let path = state.path.clone();
        start_download(cx, &path, self.id, Some(on_queued));
        Some(InstallOut::Close)
    }

    // ------------ Managed Events ------------

    // Routes an event to the folder, quality, voice, pack and retry controls of the managed pane.
    fn managed_event(&mut self, cx: &mut Cx, event: &Event) -> Option<InstallOut> {
        let Pane::Managed(managed) = &mut self.pane else {
            return None;
        };
        if managed.folder.hint.event(cx, event) || managed.details.hint.event(cx, event) {
            return None;
        }
        if activated(cx, managed.folder.browse, event) {
            self.pick_folder(cx);
            return None;
        }
        if managed.folder.locate.event(cx, event).is_some() {
            self.locate(cx);
            return None;
        }
        if managed.folder.detect.event(cx, event).is_some() {
            self.detect(cx);
            return None;
        }
        if let Some(quality) =
            managed.cards.iter().find(|card| activated(cx, card.node, event)).map(|card| card.quality)
        {
            self.pick_quality(cx, quality);
            return None;
        }
        if let Some(value) = managed.voice.as_mut().and_then(|voice| voice.event(cx, event)) {
            if let Ok(language) = value.parse::<VoicePackLanguage>() {
                self.pick_voice(cx, language);
            }
            return None;
        }
        let toggled =
            managed.toggles.iter_mut().find_map(|(tag, toggle)| toggle.event(cx, event).map(|on| (tag.clone(), on)));
        if let Some((tag, on)) = toggled {
            self.toggle_pack(cx, &tag, on);
            return None;
        }
        if managed.packs_retry.as_mut().and_then(|retry| retry.event(cx, event)).is_some() {
            self.load_packs(cx);
            return None;
        }
        if managed.details.retry.as_mut().and_then(|retry| retry.event(cx, event)).is_some() {
            self.load_preview(cx, true);
            if self.state.packs.is_none() {
                self.load_packs(cx);
            }
        }
        None
    }

    // ------------ Acting ------------

    // Opens the folder picker, adds the game's folder to the pick and reads that drive's free space.
    fn pick_folder(&mut self, cx: &mut Cx) {
        let id = self.id;
        select_install_directory(cx, move |cx, screens, picked| {
            let (Some(picked), Some(dialog)) = (picked, body(screens, id)) else {
                return;
            };
            let folder = match dialog.state.folder_name.as_str() {
                "" => folder_name_for(game(id).name),
                named => named.to_string(),
            };
            let target = with_game_folder(&picked, &folder);
            dialog.state.path = target.clone();
            dialog.redraw(cx);
            get_disk_space(cx, Some(&target), move |cx, screens, disk| {
                if let Some(body) = body(screens, id) {
                    body.disk(cx, disk);
                }
            });
        });
    }

    // Takes in the drive's free and total space and redraws, ignoring a failed read.
    fn disk(&mut self, cx: &mut Cx, disk: Option<DiskSpace>) {
        if let Some(disk) = disk {
            (self.state.free, self.state.total) = (disk.free, disk.total);
            self.redraw(cx);
        }
    }

    // Asks the user for an existing install folder and links the game when it is found.
    fn locate(&mut self, cx: &mut Cx) {
        let id = self.id;
        locate_game_install(cx, id, move |cx, _, found| {
            let name = Arg::Text(game(id).name.to_string());
            match found {
                LocateResult { ok: true, .. } => {
                    let title = tv("install.toast.locatedTitle", &[("game", name)]);
                    link_game(cx, id, title, t("install.toast.locatedText"));
                }
                LocateResult { error: Some(error), .. } => {
                    let title = tv("install.toast.locateFailed", &[("game", name)]);
                    notify(cx.stores, NotifType::Warning, title, error);
                }
                _ => {}
            }
        });
    }

    // Checks the game's default install folder and links the game when it is there, once at a time.
    fn detect(&mut self, cx: &mut Cx) {
        if self.state.detecting {
            return;
        }
        self.state.detecting = true;
        self.redraw(cx);
        let id = self.id;
        detect_default_game_install(cx, id, move |cx, screens, found| {
            if let Some(body) = body(screens, id) {
                body.state.detecting = false;
                body.redraw(cx);
            }
            let name = Arg::Text(game(id).name.to_string());
            match found {
                LocateResult { ok: true, .. } => {
                    let title = tv("install.toast.foundTitle", &[("game", name)]);
                    link_game(cx, id, title, t("install.toast.foundText"));
                }
                LocateResult { error: Some(error), .. } => {
                    let title = tv("install.toast.findFailed", &[("game", name)]);
                    notify(cx.stores, NotifType::Warning, title, error);
                }
                _ => {}
            }
        });
    }

    // Saves a new quality and asks the sizes again, ignoring the current one or a save in progress.
    fn pick_quality(&mut self, cx: &mut Cx, quality: ResourceQuality) {
        let id = self.id;
        let current = quality_state(cx, id, false, true, self.state.seed_quality.as_ref());
        if quality == current.quality || self.state.quality_busy {
            return;
        }
        self.state.changed = true;
        if current.steam_locked {
            self.load_preview(cx, false);
            return;
        }
        self.state.quality_busy = true;
        self.redraw(cx);
        save_choice(cx, id, ConfigSection::ResourceQuality, "resourceQuality", quality.as_str(), move |cx, screens| {
            if let Some(body) = body(screens, id) {
                body.state.quality_busy = false;
                body.load_preview(cx, false);
            }
        });
    }

    // Saves a new voice pack language and asks the sizes again once saved.
    fn pick_voice(&mut self, cx: &mut Cx, language: VoicePackLanguage) {
        let id = self.id;
        let voice = cx.stores.customization.voice_pack.get(&id).copied().unwrap_or(DEFAULT_VOICE_PACK);
        if language == voice {
            return;
        }
        self.state.changed = true;
        save_choice(cx, id, ConfigSection::VoicePack, "voicePackLanguage", language.as_str(), move |cx, screens| {
            if let Some(body) = body(screens, id) {
                body.load_preview(cx, false);
            }
        });
    }

    // Switches a content pack on or off and saves the choice, queuing it behind a save in progress.
    fn toggle_pack(&mut self, cx: &mut Cx, tag: &str, on: bool) {
        let Some(packs) = self.state.packs.as_mut() else {
            return;
        };
        for pack in packs.iter_mut().filter(|pack| pack.tag == tag) {
            pack.selected = on;
        }
        let chosen = chosen_tags(packs);
        self.state.changed = true;
        self.redraw(cx);
        if self.state.saving_packs {
            self.state.next_packs = Some(chosen);
            return;
        }
        save_packs(cx, self.id, chosen);
        self.state.saving_packs = true;
    }

    // Asks the install sizes again, dropping the old answer first when asked to start from blank.
    fn load_preview(&mut self, cx: &mut Cx, from_blank: bool) {
        self.state.preview_request += 1;
        let (id, token) = (self.id, self.state.preview_request);
        if from_blank {
            (self.state.preview, self.state.preview_failed, self.state.preview_error) = (None, false, None);
        }
        self.state.refreshing = true;
        self.redraw(cx);
        get_install_preview(cx, id, move |cx, screens, result| {
            if let Some(body) = body(screens, id).filter(|body| body.state.preview_request == token) {
                body.previewed(cx, result);
            }
        });
    }

    // Takes in a size preview answer, treating an unsupported preview as a failure.
    fn previewed(&mut self, cx: &mut Cx, result: InstallPreviewResult) {
        let state = &mut self.state;
        state.refreshing = false;
        match result.preview.filter(|preview| !preview.not_supported) {
            Some(preview) => (state.preview, state.preview_failed, state.preview_error) = (Some(preview), false, None),
            None => (state.preview, state.preview_failed, state.preview_error) = (None, true, result.error),
        }
        self.redraw(cx);
    }

    // Asks the game's content pack list again, for games that offer a pack choice.
    fn load_packs(&mut self, cx: &mut Cx) {
        if !game(self.id).content_pack_choice {
            return;
        }
        self.state.packs_request += 1;
        self.state.packs_failed = false;
        self.redraw(cx);
        let (id, token) = (self.id, self.state.packs_request);
        get_content_packs(cx, id, move |cx, screens, list| {
            if let Some(body) = body(screens, id).filter(|body| body.state.packs_request == token) {
                body.packs_listed(cx, list);
            }
        });
    }

    // Takes in the content pack list, or marks it failed, and redraws.
    fn packs_listed(&mut self, cx: &mut Cx, list: ContentPackList) {
        if !list.supported {
            return;
        }
        if list.error {
            self.state.packs_failed = true;
        } else {
            self.state.packs = Some(list.packs);
        }
        self.redraw(cx);
    }

    // Sends the next queued pack choice, or reloads the list on failure and asks the sizes again.
    fn packs_saved(&mut self, cx: &mut Cx, saved: bool) {
        if let Some(next) = self.state.next_packs.take() {
            save_packs(cx, self.id, next);
            return;
        }
        self.state.saving_packs = false;
        if !saved {
            self.load_packs(cx);
        }
        self.load_preview(cx, false);
    }
}

// Returns what the side pane shows for the current state.
fn side_props(id: GameId, state: &State) -> SideProps {
    SideProps {
        id,
        preview: state.preview.clone(),
        pending: state.pending(),
        refreshing: state.refreshing,
        path: state.path.clone(),
        free: state.free,
        total: state.total,
    }
}

// Saves the chosen content packs and tells the dialog when the save is done.
fn save_packs(cx: &mut Cx, id: GameId, chosen: Option<Vec<String>>) {
    set_content_packs(cx, id, chosen, move |cx, screens, saved| {
        if let Some(body) = body(screens, id) {
            body.packs_saved(cx, saved);
        }
    });
}

// Marks the game installed, tells the user with a toast and closes its install dialog.
fn link_game(cx: &mut Cx, id: GameId, title: String, text: String) {
    customization_store::hydrate(cx, |_, _| {});
    let mut installed = cx.stores.games.installed.clone();
    if !installed.contains(&id) {
        installed.push(id);
        if cx.stores.games.set_installed(installed) {
            cx.stores.changed.insert(Changed::GAMES);
        }
    }
    let managed = is_managed(id);
    let checking = managed && check_linked_install(cx, id);
    let text = match (checking, managed) {
        (true, _) => text,
        (false, true) => linked_unchecked_text(),
        (false, false) => t("install.toast.linked"),
    };
    notify(cx.stores, NotifType::Success, title, text);
    close_if_shown(cx.stores, id);
}

// ------------ Planting ------------
// The managed pane: the folder block, the beta note, the quality cards, the voice row, and the slots for the packs,
// the pending size, the details line and the two callouts. The Steam pane: its body and the two steps.

// Plants the folder block: the path field with its tooltip, Browse, and the locate and check links.
fn plant_folder(cx: &mut Cx, pane: NodeId) -> Option<Folder> {
    let scene = cx.scene()?;
    let block = section(scene, pane, &t("install.folder.label"));
    let row = scene.add(block, Content::Group);
    scene.set_style(row, Style { align: Align::Center, gap: (8.0, 0.0), ..flow() });
    let hint = Hint::plant(cx, row, HintProps::default());
    let scene = cx.scene()?;
    scene.set_style(hint.node, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let field = scene.add(hint.node, Content::Box(plate(black(0.3), Some((white(0.08), false)), RADIUS_UI)));
    let filling = Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() };
    scene.set_style(field, Style { align: Align::Center, padding: pad(13.0, 10.0), ..filling });
    let parent = words(scene, field, label("", theme::sans(12.5, 400), white(0.45)));
    scene.set_style(parent, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let leaf = words(scene, field, label("", theme::sans(12.5, 400), white(0.9)));
    scene.set_style(leaf, Style { shrink: 0.0, ..flow() });
    let rest = card();
    let browse = scene.add(row, Content::Box(rest.clone()));
    let style = Style { align: Align::Center, gap: (7.0, 0.0), padding: pad(13.0, 10.0), shrink: 0.0, ..flow() };
    scene.set_style(browse, style);
    scene.set_input(browse, pressable(Focus::Stop, false));
    scene.set_states(browse, lit(&rest, plate(white(0.08), Some((white(0.08), false)), RADIUS_UI), Some(0.97)));
    let named = t("install.folder.browse");
    scene.set_access(browse, Access::new(Role::Button, &named));
    plant_icon(scene, browse, Icon { shape: FOLDER_OPEN, size: 14.0, spin: false }, white(1.0));
    words(scene, browse, label(&named, theme::sans(12.5, 500), white(1.0)));
    let line = scene.add(block, Content::Group);
    scene.set_style(line, Style { wrap: true, align: Align::Center, gap: (14.0, 4.0), ..flow() });
    words(scene, line, label(&t("install.folder.alreadyInstalled"), theme::sans(12.0, 400), white(0.5)));
    let locate_icon = Some(Icon { shape: FOLDER_SEARCH, size: 13.0, spin: false });
    let locate = LinkButton::plant(scene, line, locate_icon, &t("install.folder.locateExisting"), 12.0, LINK);
    let detect = LinkButton::plant(scene, line, None, &t("install.folder.checkDefault"), 12.0, LINK);
    let detect_icon = plant_icon(scene, detect.node, Icon { shape: SCAN_SEARCH, size: 13.0, spin: false }, white(1.0));
    scene.reorder(detect_icon, 0);
    Some(Folder { hint, parent, leaf, browse, locate, detect, detect_icon, drawn: None })
}


// Plants the managed pane with the folder, beta note, quality cards, voice row and the empty slots.
fn plant_managed(cx: &mut Cx, pane: NodeId, id: GameId) -> Option<Managed> {
    let shown = game(id);
    let folder = plant_folder(cx, pane)?;
    let scene = cx.scene()?;
    if let Some(note) = shown.beta_note() {
        callout(scene, pane, &note, false, 2.0);
    }
    let mut cards = Vec::new();
    if shown.resource_quality_choice {
        let title = t("install.quality.title");
        let block = section(scene, pane, &title);
        let grid = scene.add(block, Content::Group);
        let style = Style { display: Display::Grid, columns: Columns::Count(3), gap: (8.0, 8.0), ..flow() };
        scene.set_style(grid, style);
        scene.set_access(grid, Access::new(Role::RadioGroup, &title));
        for option in &RESOURCE_QUALITY_OPTIONS {
            let node = scene.add(grid, Content::Box(card()));
            let padding = Edges { top: 12.0, right: 13.0, bottom: 13.0, left: 13.0 };
            scene.set_style(node, Style { direction: Direction::Column, padding, ..flow() });
            cards.push(QualityCard { quality: option.value, node, inner: None, drawn: None });
        }
        words(scene, block, wrapped(&t("install.quality.note"), 11.5, 400, white(0.5), 1.5));
    }
    let voice_row = shown.voice_pack_choice.then(|| {
        let row = scene.add(pane, Content::Box(card()));
        let spread = Style { align: Align::Center, justify: Align::Between, gap: (12.0, 0.0), ..flow() };
        scene.set_style(row, Style { padding: pad(13.0, 10.0), ..spread });
        let text = scene.add(row, Content::Group);
        scene.set_style(text, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        words(scene, text, label(&t("install.voice.title"), theme::sans(12.5, 500), white(1.0)));
        words(scene, text, label(&t("install.voice.hint"), theme::sans(11.5, 400), white(0.5)));
        row
    });
    let packs = Slot::plant(scene, pane);
    let details = Details::plant(cx, pane)?;
    let scene = cx.scene()?;
    let [short, deep] = [(); 2].map(|_| Slot::plant(scene, pane));
    let voice = voice_row.map(|row| SegmentedControl::plant(cx, row, voice_props(DEFAULT_VOICE_PACK)));
    Some(Managed {
        folder,
        cards,
        voice,
        packs,
        packs_drawn: None,
        toggles: Vec::new(),
        packs_retry: None,
        details,
        short,
        deep,
        warned: None,
    })
}

// Returns the voice pack selector's options with the given language picked.
fn voice_props(value: VoicePackLanguage) -> SegmentProps {
    let options = VOICE_PACK_OPTIONS.iter().map(|option| (option.value.as_str().to_string(), option.label())).collect();
    let (value, aria) = (value.as_str().to_string(), Some(t("install.voice.aria")));
    SegmentProps { options, value, aria, ..SegmentProps::default() }
}

// Plants the Steam guide and keeps its help step when the game has a help link.
fn plant_steam(cx: &mut Cx, pane: NodeId, id: GameId) -> Pane {
    Pane::Steam(cx.scene().and_then(|scene| steam_guide(scene, pane, id)))
}

// ------------ Drawing ------------
// Each part is drawn again only when what it shows has changed, so focus, hover and the switches' motion survive.

type Sizes<'a> = Option<&'a HashMap<ResourceQuality, QualitySize>>;

impl InstallModalBody {
    // Draws the side pane, the buttons and the managed pane again from the state and the stores.
    fn redraw(&mut self, cx: &mut Cx) {
        let id = self.id;
        self.side.set(cx, side_props(id, &self.state));
        let accent = ButtonProps { variant: Variant::Accent, ..ButtonProps::default() };
        let action = if is_managed(id) {
            let state = &self.state;
            let icon = state.starting.then_some(Icon { shape: LOADER_2, size: 14.0, spin: true });
            let disabled = state.path.is_empty() || state.loading || state.starting || state.deep();
            ButtonProps { label: t("common.install"), icon, disabled, ..accent }
        } else {
            ButtonProps { label: t("install.locateInstall"), ..accent }
        };
        self.action.set(cx, action);
        self.cancel.set(cx, ButtonProps { label: t("common.cancel"), ..ButtonProps::default() });
        let quality = quality_state(cx, id, false, true, self.state.seed_quality.as_ref());
        let voice = cx.stores.customization.voice_pack.get(&id).copied().unwrap_or(DEFAULT_VOICE_PACK);
        if let Pane::Managed(managed) = &mut self.pane {
            if let Some(control) = managed.voice.as_mut() {
                control.set(cx, voice_props(voice));
            }
            managed.draw(cx, id, &self.state, quality.quality, (quality.loaded, quality.sizes.as_ref()));
        }
    }
}

impl Managed {
    // Draws the folder, quality cards, packs, details line and the space and depth callouts.
    fn draw(&mut self, cx: &mut Cx, id: GameId, state: &State, quality: ResourceQuality, sizes: (bool, Sizes)) {
        let tip = Some(state.path.clone()).filter(|path| !path.is_empty());
        self.folder.hint.set(cx, HintProps { tip, ..HintProps::default() });
        let Some(scene) = cx.scene() else {
            return;
        };
        self.draw_folder(scene, state);
        for card in &mut self.cards {
            let size = sizes.1.and_then(|sizes| sizes.get(&card.quality)).map(|size| {
                let share = if state.free > 0.0 { (size.install_bytes / state.free * 100.0).min(100.0) } else { 0.0 };
                let download = tv("install.quality.download", &[("size", Arg::Text(fmt_bytes(size.download_bytes)))]);
                (fmt_bytes(size.install_bytes), share, download)
            });
            let sized = size.is_some() || sizes.0;
            draw_card(scene, card, CardLook { active: card.quality == quality, busy: state.quality_busy, size, sized });
        }
        self.draw_packs(cx, id, state);
        self.details.draw(cx, details_look(state));
        let Some(scene) = cx.scene() else {
            return;
        };
        let warned = (short_text(state), deep_text(id, state));
        if self.warned.as_ref() == Some(&warned) {
            return;
        }
        for (slot, text, danger) in [(&mut self.short, &warned.0, false), (&mut self.deep, &warned.1, true)] {
            match text {
                Some(text) => {
                    if let Some(inner) = slot.fill(scene, column(0.0)) {
                        callout(scene, inner, text, danger, 1.0);
                    }
                }
                None => slot.clear(scene),
            }
        }
        self.warned = Some(warned);
    }

    // Draws the folder path and the check link's icon, only when the path or its status changed.
    fn draw_folder(&mut self, scene: &mut Scene, state: &State) {
        let drawn = (state.path.clone(), state.loading, state.detecting);
        if self.folder.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let folder = &mut self.folder;
        let (mut parent, leaf) = if state.loading || state.path.is_empty() {
            let note = if state.loading { t("install.folder.resolving") } else { t("install.folder.none") };
            (label(&note, theme::sans(12.5, 400), white(0.8)), String::new())
        } else {
            (label(parent_of(&state.path), theme::sans(12.5, 400), white(0.45)), leaf_of(&state.path).to_string())
        };
        parent.trim = Trim::Ellipsis;
        scene.set_content(folder.parent, Content::Text(parent));
        scene.set_content(folder.leaf, Content::Text(label(&leaf, theme::sans(12.5, 400), white(0.9))));
        if folder.drawn.as_ref().is_none_or(|old| old.2 != state.detecting) {
            scene.remove(folder.detect_icon);
            let shape = if state.detecting { LOADER_2 } else { SCAN_SEARCH };
            let icon = Icon { shape, size: 13.0, spin: state.detecting };
            folder.detect_icon = plant_icon(scene, folder.detect.node, icon, white(1.0));
            scene.reorder(folder.detect_icon, 0);
            folder.detect.set_disabled(scene, state.detecting);
        }
        folder.drawn = Some(drawn);
    }

    // Plants the pack rows again when the list's shape changes, then sets each switch.
    fn draw_packs(&mut self, cx: &mut Cx, id: GameId, state: &State) {
        let look = packs_look(id, state);
        if self.packs_drawn.as_ref() != Some(&look) {
            for (_, toggle) in self.toggles.drain(..) {
                toggle.remove(cx);
            }
            self.packs_retry = None;
            let Some(scene) = cx.scene() else {
                return;
            };
            let rows = match &look {
                PacksLook::None => {
                    self.packs.clear(scene);
                    Vec::new()
                }
                PacksLook::Failed => {
                    if let Some(inner) = self.packs.fill(scene, column(0.0)) {
                        let row = scene.add(inner, Content::Box(card()));
                        let spread =
                            Style { align: Align::Center, justify: Align::Between, gap: (10.0, 0.0), ..flow() };
                        scene.set_style(row, Style { padding: pad(13.0, 9.0), ..spread });
                        words(scene, row, label(&t("install.voice.loadFailed"), theme::sans(12.5, 400), white(0.5)));
                        self.packs_retry = Some(LinkButton::plant(scene, row, None, &t("common.retry"), 12.5, RETRY));
                    }
                    Vec::new()
                }
                PacksLook::Loading | PacksLook::List(_) => match self.packs.fill(scene, column(7.0)) {
                    Some(inner) => packs_grid(scene, inner, &look),
                    None => Vec::new(),
                },
            };
            let planted = state.packs.as_deref().unwrap_or_default();
            for (tag, name, row) in rows {
                let checked = planted.iter().any(|pack| pack.tag == tag && pack.selected);
                let props = ToggleProps { checked, aria: Some(name), ..ToggleProps::default() };
                self.toggles.push((tag, Toggle::plant(cx, row, props)));
            }
            self.packs_drawn = Some(look);
        }
        let packs = state.packs.as_deref().unwrap_or_default();
        for (tag, toggle) in &mut self.toggles {
            let pack = packs.iter().find(|pack| pack.tag == *tag);
            let aria = Some(pack.and_then(|pack| pack.language.clone()).unwrap_or_else(|| tag.clone()));
            toggle.set(
                cx,
                ToggleProps { checked: pack.is_some_and(|pack| pack.selected), aria, ..ToggleProps::default() },
            );
        }
    }
}

// Returns how the details line looks: a placeholder, a line, or hidden.
fn details_look(state: &State) -> DetailsLook {
    if state.pending() {
        return DetailsLook::Pending;
    }
    match details_text(state) {
        Some(text) => DetailsLook::Line { text, failed: state.preview_failed },
        None => DetailsLook::Hidden,
    }
}

// Returns how the pack list looks: rows, placeholders, failed with Retry, or nothing.
fn packs_look(id: GameId, state: &State) -> PacksLook {
    match (&state.packs, state.packs_failed) {
        (Some(packs), _) if !packs.is_empty() => {
            let name = |pack: &ContentPack| pack.language.clone().unwrap_or_else(|| pack.tag.clone());
            PacksLook::List(packs.iter().map(|pack| (pack.tag.clone(), name(pack), pack_meta(pack))).collect())
        }
        (None, false) if game(id).content_pack_choice => PacksLook::Loading,
        (None, true) => PacksLook::Failed,
        _ => PacksLook::None,
    }
}

// Returns the details line, the failure reason or what the install includes, or nothing.
fn details_text(state: &State) -> Option<String> {
    if state.preview_failed {
        let reason = Arg::Text(preview_reason(state.preview_error.as_deref()));
        return Some(tv("install.details.unavailable", &[("reason", reason)]));
    }
    let parts = state.preview.as_ref()?.parts.iter().map(|part| part.label.as_str()).collect::<Vec<_>>();
    (!parts.is_empty()).then(|| tv("install.details.includes", &[("parts", Arg::Text(parts.join(" \u{b7} ")))]))
}

// Returns the short-on-space warning when the drive lacks the room the install needs.
fn short_text(state: &State) -> Option<String> {
    let room = space(state.preview.as_ref(), state.free, state.total);
    let required = Arg::Text(fmt_bytes(room.required.filter(|_| room.short)?));
    Some(tv("install.shortOnSpace", &[("required", required), ("free", Arg::Text(fmt_bytes(state.free)))]))
}

// Returns the too-deep warning with how many characters the path is over, or nothing.
fn deep_text(id: GameId, state: &State) -> Option<String> {
    if !state.deep() {
        return None;
    }
    let over = root_length(&state.path) as f64 - state.max_root_length;
    let vars = [
        ("count", Arg::Number(over)),
        ("game", Arg::Text(game(id).name.to_string())),
        ("max", Arg::Number(state.max_root_length)),
        ("root", Arg::Text("C:\\".to_string())),
    ];
    Some(tv("install.tooDeep", &vars))
}

// ------------ Tests ------------
// Checks the folder rules, path depth, which preview errors show, the packs sent and the lines under the options.
// Also checks that a warm snapshot plants the dialog's final look and a cold one waits in place.

#[cfg(test)]
mod tests;
