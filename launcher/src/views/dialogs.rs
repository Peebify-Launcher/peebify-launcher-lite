// ------------ Install Dialog ------------
// The install dialog's two panes: the game's art, size and disk on the left, and the region, folder, quality,
// voice and pack options with the actions, or a Steam guide, on the right.

use std::collections::HashMap;

use peebify_ui::Color;
use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role};
use peebify_ui::image::ImageLook;
use peebify_ui::look::{
    Align, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow, Style,
};
use peebify_ui::runs::{Run, Trim};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::text::{Font, LineHeight, TextLook};
use serde_json::json;

use crate::views::actions::{
    check_linked_install, linked_unchecked_text, load_quality, peek_install, preload_install, quality_state,
    refresh_install, region_select, GameActions, InstallSnapshot,
};
use crate::views::app::{self, Cx, Screens};
use crate::views::assets::{
    css, icon_fallback, ALERT_TRIANGLE, EXTERNAL_LINK, FOLDER_OPEN, FOLDER_SEARCH, HARD_DRIVE, HOVER_MS, LOADER_2,
    SCAN_SEARCH,
};
use crate::views::data::{base_of, game, is_managed, regions_of, GameId, ResourceQuality};
use crate::views::ipc::{
    detect_default_game_install, get_content_packs, get_disk_space, get_install_preview, locate_game_install,
    open_external, select_install_directory, set_config_value, set_content_packs, start_download, ContentPack,
    ContentPackList, DiskSpace, InstallPreview, InstallPreviewResult, LocateResult, QualitySize, ResourceQualityInfo,
    VoicePackLanguage, DEFAULT_RESOURCE_QUALITY, DEFAULT_VOICE_PACK, RESOURCE_QUALITY_OPTIONS, VOICE_PACK_OPTIONS,
};
use crate::views::menus::{one_line, Hint, HintProps, Select, SelectProps, WRAPPED};
use crate::views::store::{self, Changed, ConfigSection, Modal, Notice, NotifType, Stores};
use crate::views::text::{fmt_bytes, now_ms, t, tv, Arg};
use crate::views::widgets::{
    activated, flow, label, lit, pad, plant_icon, plate, pressable, pulse, ActionButton, ButtonProps, Icon, Ink,
    SegmentProps, SegmentedControl, Toggle, ToggleProps, Variant,
};
use crate::views::{assets, black, pill, white, ACCENT_A, ACCENT_B, CLEAR, DANGER, DANGER_SOFT, RADIUS_UI, WARNING};

// ------------ Install Dialog Options ------------
// The install dialog's right pane: the region, folder, quality, voice and pack options and the actions, or a Steam
// guide. It is seeded from the preloaded snapshot and every late line keeps its height, so the dialog never resizes.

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
        store::close(stores);
    }
}

// Returns the region dropdown for the entry the dialog installs, preselecting it, locked while it runs or is busy.
fn region_props(cx: &mut Cx, id: GameId) -> Option<SelectProps> {
    let blocked = GameActions::of(cx, id).uninstall_blocker.is_some();
    region_select(cx.stores, id, blocked)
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
    parent: NodeId,
    id: GameId,
    side: InstallSide,
    region: Option<Select>,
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
            let title = words(scene, pane, TextLook { font: super::display(16.0, 600), ..look });
            scene.set_access(title, Access::new(Role::Heading(2), &heading));
            (pane, title)
        });
        let region = region_props(cx, id).and_then(|props| plant_region(cx, pane_node, props));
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
        let mut dialog = InstallModalBody { node, title, parent, id, side, region, pane, cancel, action, state };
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

    // Returns the region dropdown, which takes the focus when another region's body replaces this one.
    pub fn region(&self) -> Option<NodeId> {
        self.region.as_ref().map(|select| select.node)
    }

    // Draws the dialog again from the stores, or plants another region's body in its place inside the same frame.
    pub fn set(&mut self, cx: &mut Cx, props: InstallProps) {
        if props.id == self.id {
            return self.redraw(cx);
        }
        let fresh = InstallModalBody::plant(cx, self.parent, props);
        std::mem::replace(self, fresh).remove(cx);
    }

    // Handles the buttons, the region, the Steam help step and the managed pane, returning Close to shut the dialog.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<InstallOut> {
        if self.cancel.event(cx, event).is_some() {
            return Some(InstallOut::Close);
        }
        if let Some(picked) = self.region.as_mut().and_then(|select| select.event(cx, event)) {
            if let Ok(id) = picked.parse::<GameId>() {
                store::open(cx.stores, Modal::Install(id));
            }
            return None;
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
        if let Some(select) = self.region {
            select.remove(cx);
        }
        self.side.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Starts the download, shows the entry in its game's sidebar place and closes, or locates a Steam game's install.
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
        let (id, name) = (self.id, game(self.id).name);
        let on_queued = Box::new(move |cx: &mut Cx<'_>, _: &mut Screens| {
            let title = tv("install.toast.installingTitle", &[("game", Arg::Text(name.to_string()))]);
            store::job_working(cx.stores, id, title, t("install.toast.installingText"));
        });
        let path = state.path.clone();
        start_download(cx, &path, self.id, Some(on_queued));
        store::switch_region(cx, self.id);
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

// Marks the game installed, shows it in its game's sidebar place, tells the user and closes its install dialog.
fn link_game(cx: &mut Cx, id: GameId, title: String, text: String) {
    store::hydrate_customization(cx, |_, _| {});
    store::switch_region(cx, id);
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
// The region block when the game has a ready region. The managed pane: the folder block, the beta note, the quality
// cards, the voice row, and the slots for the packs, size, details and callouts. The Steam pane: its body and steps.

// Plants the region block under the title, with the dropdown at its options' own width.
fn plant_region(cx: &mut Cx, pane: NodeId, props: SelectProps) -> Option<Select> {
    let scene = cx.scene()?;
    let block = section(scene, pane, &t("install.region"));
    let row = scene.add(block, Content::Group);
    scene.set_style(row, flow());
    Some(Select::plant(cx, row, props))
}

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
    let parent = words(scene, field, label("", super::sans(12.5, 400), white(0.45)));
    scene.set_style(parent, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let leaf = words(scene, field, label("", super::sans(12.5, 400), white(0.9)));
    scene.set_style(leaf, Style { shrink: 0.0, max: (Dim::Pct(100.0), Dim::Auto), ..flow() });
    let rest = card();
    let browse = scene.add(row, Content::Box(rest.clone()));
    let style = Style { align: Align::Center, gap: (7.0, 0.0), padding: pad(13.0, 10.0), shrink: 0.0, ..flow() };
    scene.set_style(browse, style);
    scene.set_input(browse, pressable(Focus::Stop, false));
    scene.set_states(browse, lit(&rest, plate(white(0.08), Some((white(0.08), false)), RADIUS_UI), Some(0.97)));
    let named = t("install.folder.browse");
    scene.set_access(browse, Access::new(Role::Button, &named));
    plant_icon(scene, browse, Icon { shape: FOLDER_OPEN, size: 14.0, spin: false }, white(1.0));
    words(scene, browse, label(&named, super::sans(12.5, 500), white(1.0)));
    let line = scene.add(block, Content::Group);
    scene.set_style(line, Style { wrap: true, align: Align::Center, gap: (14.0, 4.0), ..flow() });
    words(scene, line, label(&t("install.folder.alreadyInstalled"), super::sans(12.0, 400), white(0.5)));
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
        words(scene, text, label(&t("install.voice.title"), super::sans(12.5, 500), white(1.0)));
        words(scene, text, label(&t("install.voice.hint"), super::sans(11.5, 400), white(0.5)));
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
    // Draws the side pane, the region, the buttons and the managed pane again from the state and the stores.
    fn redraw(&mut self, cx: &mut Cx) {
        let id = self.id;
        self.side.set(cx, side_props(id, &self.state));
        if let Some(props) = self.region.is_some().then(|| region_props(cx, id)).flatten() {
            if let Some(select) = self.region.as_mut() {
                select.set(cx, props);
            }
        }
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
            (label(&note, super::sans(12.5, 400), white(0.8)), String::new())
        } else {
            (label(parent_of(&state.path), super::sans(12.5, 400), white(0.45)), leaf_of(&state.path).to_string())
        };
        parent.trim = Trim::Ellipsis;
        scene.set_content(folder.parent, Content::Text(parent));
        scene.set_content(folder.leaf, Content::Text(one_line(&leaf, super::sans(12.5, 400), white(0.9))));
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
                        words(scene, row, label(&t("install.voice.loadFailed"), super::sans(12.5, 400), white(0.5)));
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

// ------------ Install Dialog Side ------------
// The install dialog's left pane: the game's still, icon, name, version, size summary, disk bar and drive line.
// Also the path and space maths and the pieces both panes draw with, quality cards and the details line included.

pub const LINK: Ink = Ink { rest: white(0.75), hover: white(1.0) };
pub const RETRY: Ink = Ink { rest: white(0.6), hover: white(1.0) };

const WIDTH: f32 = 250.0;
const ICON: f32 = 44.0;
const WRAPS: f32 = 100_000.0;
const SEPARATORS: [char; 2] = ['\\', '/'];
const DIM: Color = Color { r: 10, g: 10, b: 14, a: 1.0 };
const UNKNOWN: &str = "\u{2014}";
const VERSION_LINE: f32 = 12.0 * 1.5;
const PACK_CARD: f32 = 18.0 + 12.5 * 1.5 + 11.0 * 1.5;
const STEAM_TALL: f32 = 380.0;
const MANAGED_TALL: f32 = 260.0;
const BETA_TALL: f32 = 76.0;
const REGION_TALL: f32 = 76.0;
const QUALITY_TALL: f32 = 226.0;
const VOICE_TALL: f32 = 72.0;
const PACKS_TALL: f32 = 155.0;
const SIDE_LEAST: f32 = 290.0;
const DETAILS_LINE: f32 = 11.5 * 1.5;

// ------------ Space Maths ------------
// What the install takes (its size on disk, else its download), what it needs free while installing, whether the
// drive is short of that, what is left after, and the used and install shares of the drive for the bar.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Space {
    pub install: Option<f64>,
    pub required: Option<f64>,
    pub short: bool,
    pub free_after: Option<f64>,
    pub used_pct: f64,
    pub install_pct: f64,
}

// Works out what the install takes and needs, whether the drive is short, and the bar's shares.
pub fn space(preview: Option<&InstallPreview>, free: f64, total: f64) -> Space {
    let install = preview.and_then(|p| p.install_bytes.or(p.download_bytes));
    let required = preview.and_then(|p| p.required_bytes).or(install);
    let share = |bytes: f64| if total > 0.0 { bytes / total * 100.0 } else { 0.0 };
    Space {
        install,
        required,
        short: required.is_some_and(|needed| free > 0.0 && free < needed),
        free_after: install.filter(|_| free > 0.0).map(|bytes| (free - bytes).max(0.0)),
        used_pct: share(total - free),
        install_pct: install.map_or(0.0, share),
    }
}

// Formats a size, marked approximate when asked, or a dash when it is unknown or zero.
pub fn fmt_size(bytes: Option<f64>, approximate: bool) -> String {
    match bytes.filter(|bytes| *bytes > 0.0) {
        Some(bytes) => format!("{}{}", if approximate { "~" } else { "" }, fmt_bytes(bytes)),
        None => UNKNOWN.to_string(),
    }
}

// Returns the path's drive letter with its colon, or empty when the path has none.
pub fn drive_of(path: &str) -> String {
    let mut chars = path.chars();
    match (chars.next(), chars.next()) {
        (Some(letter), Some(':')) if letter.is_ascii_alphabetic() => format!("{}:", letter.to_ascii_uppercase()),
        _ => String::new(),
    }
}

// Returns the drive's free and total line, or a checking note while the space is unknown.
pub fn drive_text(path: &str, free: f64, total: f64) -> String {
    if free <= 0.0 || total <= 0.0 {
        return t("install.drive.checking");
    }
    let (free, total) = (Arg::Text(fmt_bytes(free)), Arg::Text(fmt_bytes(total)));
    match drive_of(path) {
        drive if drive.is_empty() => tv("install.drive.free", &[("free", free), ("total", total)]),
        drive => tv("install.drive.freeOnDrive", &[("drive", Arg::Text(drive)), ("free", free), ("total", total)]),
    }
}

// Returns the accent gradient the install share is filled with.
fn accent() -> Fill {
    Fill::Linear { angle: 135.0, stops: vec![(0.0, ACCENT_A), (1.0, ACCENT_B)] }
}

// ------------ Path Rules ------------
// The game's folder name without the characters Windows refuses in a path (and no trailing dots or spaces), added to
// a picked folder unless it already ends in it; the parent and leaf of a path; and how deep a path is.

// Returns the game's folder name without the characters Windows refuses or trailing dots and spaces.
pub fn folder_name_for(name: &str) -> String {
    let kept: String = name.chars().filter(|c| !INVALID_PATH_CHARS.contains(c)).collect();
    kept.trim().trim_end_matches(|c: char| c == '.' || c.is_whitespace()).to_string()
}

// Adds the game's folder to a picked folder, unless the pick already ends in it.
pub fn with_game_folder(picked: &str, folder: &str) -> String {
    if folder.is_empty() {
        return picked.to_string();
    }
    let trimmed = picked.trim_end_matches(SEPARATORS);
    let last = trimmed.rsplit(SEPARATORS).next().unwrap_or_default();
    if last.to_lowercase() == folder.to_lowercase() {
        return trimmed.to_string();
    }
    format!("{trimmed}\\{folder}")
}

// Returns the last part of a path, ignoring trailing separators.
pub fn leaf_of(path: &str) -> &str {
    let trimmed = path.trim_end_matches(SEPARATORS);
    trimmed.rfind(SEPARATORS).map_or(trimmed, |cut| &trimmed[cut + 1..])
}

// Returns a path without its last part, keeping the separator before it.
pub fn parent_of(path: &str) -> &str {
    let trimmed = path.trim_end_matches(SEPARATORS);
    &trimmed[..trimmed.len() - leaf_of(trimmed).len()]
}

// Returns the path's length in UTF-16 units, ignoring trailing separators.
pub fn root_length(path: &str) -> usize {
    path.trim_end_matches(SEPARATORS).encode_utf16().count()
}

// Tells whether the path is longer than the game allows, never when there is no limit.
pub fn too_deep(path: &str, max_root_length: f64) -> bool {
    max_root_length > 0.0 && root_length(path) as f64 > max_root_length
}

// ------------ Pieces ------------
// Small parts both panes draw with: text, labelled sections, slots kept out of layout while empty, callouts.
// Buttons drawn as links brighten on hover, and Retry also underlines.

// Adds a text node that may shrink below its content's width.
pub fn words(scene: &mut Scene, parent: NodeId, look: TextLook) -> NodeId {
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    node
}

// Returns a text look that wraps at the given size, weight, colour and line height.
pub fn wrapped(text: &str, size: f32, weight: u16, color: Color, leading: f32) -> TextLook {
    let mut look = label(text, super::sans(size, weight), color);
    (look.wrap, look.line_height) = (Some(WRAPS), LineHeight::Times(leading));
    look
}

// Returns the small capitals look of a section label.
pub fn section_label(text: &str) -> TextLook {
    let mut look = label(text, super::sans(11.0, 500), white(0.55));
    (look.upper, look.tracking_em) = (true, 0.6 / 11.0);
    look
}

// Returns a column style with the given gap between children.
pub fn column(gap: f32) -> Style {
    Style { direction: Direction::Column, gap: (0.0, gap), ..flow() }
}

// Returns the faint card box with a hairline that the options sit in.
pub fn card() -> BoxLook {
    plate(white(0.04), Some((white(0.08), false)), RADIUS_UI)
}

// Adds a warning callout with its sign, red when it is a danger.
pub fn callout(scene: &mut Scene, parent: NodeId, text: &str, danger: bool, lift: f32) {
    let (tone, icon) = if danger { (DANGER, DANGER_SOFT) } else { (WARNING, WARNING) };
    let look = plate(Color { a: 0.08, ..tone }, Some((Color { a: 0.3, ..tone }, false)), RADIUS_UI);
    let node = scene.add(parent, Content::Box(look));
    scene.set_style(node, Style { align: Align::Start, gap: (9.0, 0.0), padding: pad(13.0, 11.0), ..flow() });
    let sign = plant_icon(scene, node, Icon { shape: ALERT_TRIANGLE, size: 15.0, spin: false }, icon);
    let top = Edges { top: Dim::Px(lift), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(sign, Style { size: (Dim::Px(15.0), Dim::Px(15.0)), shrink: 0.0, margin: top, ..flow() });
    let text = words(scene, node, wrapped(text, 12.5, 400, white(0.85), 1.5));
    scene.set_style(text, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
}

#[derive(Default)]
pub struct Slot {
    pub node: Option<NodeId>,
    pub inner: Option<NodeId>,
}

impl Slot {
    // Plants an empty slot that stays out of layout until filled.
    pub fn plant(scene: &mut Scene, parent: NodeId) -> Slot {
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { display: Display::None, ..flow() });
        Slot { node: Some(node), inner: None }
    }

    // Replaces the slot's contents with a new inner box of the given style and shows the slot.
    pub fn fill(&mut self, scene: &mut Scene, style: Style) -> Option<NodeId> {
        self.clear(scene);
        let node = self.node?;
        scene.set_style(node, column(0.0));
        let inner = scene.add(node, Content::Group);
        scene.set_style(inner, style);
        self.inner = Some(inner);
        Some(inner)
    }

    // Removes the slot's contents and takes it out of layout again.
    pub fn clear(&mut self, scene: &mut Scene) {
        if let Some(inner) = self.inner.take() {
            scene.remove(inner);
        }
        if let Some(node) = self.node {
            scene.set_style(node, Style { display: Display::None, ..flow() });
        }
    }
}

pub struct LinkButton {
    pub node: NodeId,
    text: NodeId,
    words: String,
    size: f32,
    ink: Ink,
    underline: bool,
    hovered: bool,
    disabled: bool,
}

impl LinkButton {
    // Plants a button drawn as a link, with an optional icon, underlining on hover when it is Retry.
    pub fn plant(scene: &mut Scene, parent: NodeId, icon: Option<Icon>, said: &str, size: f32, ink: Ink) -> LinkButton {
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { align: Align::Center, gap: (5.0, 0.0), shrink: 0.0, ..flow() });
        if let Some(icon) = icon {
            plant_icon(scene, node, icon, white(1.0));
        }
        let text = words(scene, node, label("", super::sans(size, 400), white(1.0)));
        let underline = ink == RETRY;
        let words = said.to_string();
        let mut link = LinkButton { node, text, words, size, ink, underline, hovered: false, disabled: false };
        link.shade(scene, false);
        link
    }

    // Dims the link and makes it inert while disabled, doing nothing when unchanged.
    pub fn set_disabled(&mut self, scene: &mut Scene, disabled: bool) {
        if disabled != self.disabled {
            self.disabled = disabled;
            self.shade(scene, true);
        }
    }

    // Draws the link's text, input and opacity for its hover and disabled state, eased when asked.
    fn shade(&mut self, scene: &mut Scene, eased: bool) {
        let lined = self.underline && self.hovered;
        let weight = if self.underline { 500 } else { 400 };
        scene.set_content(self.text, Content::Text(link_look(&self.words, super::sans(self.size, weight), lined)));
        let input = pressable(Focus::Stop, self.disabled);
        scene.set_input(self.node, Input { disabled: false, inert: self.disabled, ..input });
        scene.set_access(self.node, Access::new(Role::Button, &self.words));
        let dim = if self.disabled { 0.5 } else { 1.0 };
        let opacity = self.ink.opacity(self.hovered) * dim;
        if eased {
            scene.animate(self.node, &[(Property::Opacity, opacity)], css(HOVER_MS));
        } else {
            scene.set(self.node, Property::Opacity, opacity);
        }
    }

    // Follows hover on the link and reports a press while it is enabled.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                let scene = cx.scene()?;
                self.shade(scene, true);
            }
            return None;
        }
        (!self.disabled && activated(cx, self.node, event)).then_some(())
    }
}

// Returns the link's text look, underlined when asked.
fn link_look(text: &str, font: Font, underline: bool) -> TextLook {
    let mut look = label(text, font, white(1.0));
    if underline {
        look.runs = vec![Run { range: 0..text.len(), underline: true, ink_underline: true, ..Run::default() }];
    }
    look
}

// Adds a section with its small capitals label and returns the section to fill.
pub fn section(scene: &mut Scene, parent: NodeId, title: &str) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, column(7.0));
    words(scene, node, section_label(title));
    node
}

// Adds a numbered step card, pressable with an external link icon when it opens a page.
fn step_row(scene: &mut Scene, parent: NodeId, step: u8, title: &str, text: &str, link: bool) -> NodeId {
    let rest = card();
    let node = scene.add(parent, Content::Box(rest.clone()));
    scene.set_style(node, Style { align: Align::Center, gap: (12.0, 0.0), padding: pad(13.0, 12.0), ..flow() });
    if link {
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_states(node, lit(&rest, plate(white(0.08), Some((white(0.08), false)), RADIUS_UI), Some(0.99)));
        scene.set_access(node, Access::new(Role::Button, title));
    }
    let badge = scene.add(node, Content::Box(BoxLook { radius: pill(24.0), ..plate(white(0.1), None, 0.0) }));
    let square = (Dim::Px(24.0), Dim::Px(24.0));
    scene.set_style(badge, Style { size: square, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() });
    words(scene, badge, label(&step.to_string(), super::sans(12.0, 600), white(1.0)));
    let lines = scene.add(node, Content::Group);
    let filling = Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() };
    scene.set_style(lines, Style { direction: Direction::Column, ..filling });
    words(scene, lines, label(title, super::sans(13.0, 500), white(1.0)));
    words(scene, lines, wrapped(text, 12.0, 400, white(0.55), 1.5));
    if link {
        plant_icon(scene, node, Icon { shape: EXTERNAL_LINK, size: 14.0, spin: false }, white(0.55));
    }
    node
}

// Plants the Steam guide text and its two steps, returning the first step when it opens a help page.
pub fn steam_guide(scene: &mut Scene, pane: NodeId, id: GameId) -> Option<NodeId> {
    let shown = game(id);
    let name = [("game", Arg::Text(shown.name.to_string()))];
    let text = shown.beta_note().unwrap_or_else(|| tv("install.steam.body", &name));
    words(scene, pane, wrapped(&text, 13.0, 400, white(0.65), 1.55));
    let steps = scene.add(pane, Content::Group);
    scene.set_style(steps, column(8.0));
    let url = shown.install_help_url.is_some();
    let install = (t("install.steam.stepInstall"), tv("install.steam.stepInstallText", &name));
    let first = step_row(scene, steps, 1, &install.0, &install.1, url);
    step_row(scene, steps, 2, &t("install.locateInstall"), &t("install.steam.stepLocateText"), false);
    url.then_some(first)
}

// Adds a pulsing placeholder in a row as tall as the line it stands for.
pub fn bone_line(scene: &mut Scene, parent: NodeId, bone_size: (f32, f32), line: f32, top: f32) -> NodeId {
    let row = scene.add(parent, Content::Group);
    let margin = Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(row, Style { align: Align::Center, size: (Dim::Auto, Dim::Px(line)), margin, ..flow() });
    bone(scene, row, bone_size.0, bone_size.1, 0.0)
}

// Adds a pulsing rounded placeholder of the given size.
pub fn bone(scene: &mut Scene, parent: NodeId, width: f32, height: f32, top: f32) -> NodeId {
    let look = BoxLook { radius: pill(height), ..plate(white(0.1), None, 0.0) };
    let node = scene.add(parent, Content::Box(look));
    let margin = Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(node, Style { size: (Dim::Px(width), Dim::Px(height)), margin, shrink: 0.0, ..flow() });
    pulse(scene, node);
    node
}

// Adds a thin usage bar track, filled to the given share when one is given.
pub fn usage_bar(scene: &mut Scene, parent: NodeId, fill: Option<(f64, Fill)>) {
    let track = scene.add(parent, Content::Box(BoxLook { radius: pill(4.0), ..plate(white(0.1), None, 0.0) }));
    let margin = Edges { top: Dim::Px(5.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(track, Style { size: (Dim::Auto, Dim::Px(4.0)), margin, ..flow() });
    scene.set_clip(track, Clip::Rounded(pill(4.0)));
    if let Some((share, fill)) = fill {
        let part = scene.add(track, Content::Box(BoxLook { fill, radius: pill(4.0), ..BoxLook::default() }));
        scene.set_style(part, Style { size: (Dim::Pct(share as f32), Dim::Pct(100.0)), ..flow() });
    }
}

// ------------ The Pictures ------------
// What the pane paints, the game's own still across it and its own icon, with the size each is drawn at, so both can
// be decoded before the dialog opens. The still is as tall as the dialog, estimated from the parts the game shows.

// Returns the game's still wallpaper as an image, if it has one.
fn still_look(id: GameId) -> Option<ImageLook> {
    assets::source(game(id).wallpaper_static).map(ImageLook::of)
}

// Returns the game's icon as a rounded image, if it has one.
fn icon_look(id: GameId) -> Option<ImageLook> {
    icon_fallback(id).map(|source| ImageLook { radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) })
}

// Estimates how tall the dialog is for this game from the parts it shows, the region block for a game with regions.
pub fn art_height(id: GameId) -> f32 {
    let shown = game(id);
    if !is_managed(id) {
        return STEAM_TALL;
    }
    let parts = [
        (regions_of(base_of(id)).next().is_some(), REGION_TALL),
        (shown.beta_note().is_some(), BETA_TALL),
        (shown.resource_quality_choice, QUALITY_TALL),
        (shown.voice_pack_choice, VOICE_TALL),
        (shown.content_pack_choice, PACKS_TALL),
    ];
    let tall = parts.iter().filter(|(shows, _)| *shows).map(|(_, tall)| tall).sum::<f32>() + MANAGED_TALL;
    tall.max(SIDE_LEAST)
}

// Returns the still and icon the pane paints, each with its drawn size, for decoding early.
pub fn pictures(id: GameId) -> Vec<(ImageLook, (f32, f32))> {
    let still = still_look(id).map(|look| (look, (WIDTH, art_height(id))));
    still.into_iter().chain(icon_look(id).map(|look| (look, (ICON, ICON)))).collect()
}

// ------------ The Pane ------------
// The still covers the pane under a wash that darkens downward, with the identity and the summary at the bottom.
// The summary dims while sizes are fetched again.

#[derive(Clone, Debug, PartialEq)]
pub struct SideProps {
    pub id: GameId,
    pub preview: Option<InstallPreview>,
    pub pending: bool,
    pub refreshing: bool,
    pub path: String,
    pub free: f64,
    pub total: f64,
}

pub struct InstallSide {
    pub node: NodeId,
    version: (NodeId, Option<NodeId>),
    summary: Option<(NodeId, Option<NodeId>)>,
    drawn: Option<SideProps>,
}

// Returns a style that covers its parent edge to edge.
fn cover() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

// Adds the version line's text under the game's name.
fn version_line(scene: &mut Scene, parent: NodeId, text: &str) -> NodeId {
    words(scene, parent, label(text, super::sans(12.0, 400), white(0.6)))
}

// Returns the wash that darkens the still towards the bottom.
fn wash() -> Fill {
    let at = |a: f32| Color { a, ..DIM };
    Fill::Linear { angle: 180.0, stops: vec![(0.0, at(0.1)), (0.45, at(0.55)), (1.0, at(0.95))] }
}

impl InstallSide {
    // Plants the side pane with its backdrop layers, icon, name, version line and summary.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: SideProps) -> InstallSide {
        let shown = game(props.id);
        let (still, icon_look) = (still_look(props.id), icon_look(props.id));
        let Some(scene) = cx.scene() else {
            return InstallSide { node: parent, version: (parent, None), summary: None, drawn: None };
        };
        let node = scene.add(parent, Content::Group);
        let style = Style {
            direction: Direction::Column,
            justify: Align::End,
            gap: (0.0, 16.0),
            padding: Edges::all(20.0),
            size: (Dim::Px(WIDTH), Dim::Auto),
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(node, style);
        let fallback = &shown.wallpaper_fallback;
        let mut layers = vec![Content::Box(BoxLook { fill: fallback.wash(), ..BoxLook::default() })];
        layers.push(Content::Box(BoxLook { fill: fallback.glow(), ..BoxLook::default() }));
        if let Some(look) = still {
            layers.push(Content::Image(look));
        }
        layers.push(Content::Box(BoxLook { fill: wash(), ..BoxLook::default() }));
        for layer in layers {
            let back = scene.add(node, layer);
            scene.set_style(back, cover());
            scene.set_input(back, Input { hit: Hit::None, ..Input::default() });
        }
        let identity = scene.add(node, Content::Group);
        scene.set_style(identity, Style { direction: Direction::Column, gap: (0.0, 10.0), ..flow() });
        let shadow = Shadow { dx: 0.0, dy: 6.0, blur: 16.0, spread: 0.0, color: black(0.5), inset: false };
        let frame = BoxLook { shadows: vec![shadow], ..plate(CLEAR, None, RADIUS_UI) };
        let holder = scene.add(identity, Content::Box(frame));
        scene.set_style(
            holder,
            Style { size: (Dim::Px(ICON), Dim::Px(ICON)), align_self: Some(Align::Start), ..flow() },
        );
        let icon = match icon_look {
            Some(look) => Content::Image(look),
            None => Content::Box(plate(white(0.06), None, RADIUS_UI)),
        };
        let picture = scene.add(holder, icon);
        scene.set_style(picture, Style { size: (Dim::Pct(100.0), Dim::Pct(100.0)), ..flow() });
        let words = scene.add(identity, Content::Group);
        scene.set_style(words, Style { direction: Direction::Column, ..flow() });
        let mut name = label(shown.name, super::display(19.0, 600), white(1.0));
        (name.wrap, name.line_height) = (Some(WRAPS), LineHeight::Times(1.2));
        let name = scene.add(words, Content::Text(name));
        scene.set_style(name, flow());
        let version = scene.add(words, Content::Group);
        let below = Edges { top: Dim::Px(3.0), ..Edges::all(Dim::Px(0.0)) };
        let line = (Dim::Auto, Dim::Px(VERSION_LINE));
        scene.set_style(version, Style { align: Align::Center, margin: below, size: line, ..flow() });
        let summary = is_managed(props.id).then(|| {
            let summary = scene.add(node, Content::Group);
            let style =
                Style { direction: Direction::Column, padding: Edges { top: 14.0, ..Edges::all(0.0) }, ..flow() };
            scene.set_style(summary, style);
            summary
        });
        let summary = summary.map(|node| (node, None));
        let mut side = InstallSide { node, version: (version, None), summary, drawn: None };
        side.dress(scene, props);
        side
    }

    // Draws the pane again when its props have changed.
    pub fn set(&mut self, cx: &mut Cx, props: SideProps) {
        if self.drawn.as_ref() == Some(&props) {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the version line and the summary again, dimming the summary while sizes refresh.
    fn dress(&mut self, scene: &mut Scene, props: SideProps) {
        let was = self.drawn.take();
        let (line, old) = self.version;
        if let Some(old) = old {
            scene.remove(old);
        }
        let version = props.preview.as_ref().and_then(|preview| preview.version.clone());
        let shown = match (is_managed(props.id), version) {
            (false, _) => version_line(scene, line, &t("install.distributedSteam")),
            (true, Some(version)) => {
                let words = tv("install.version", &[("version", Arg::Text(version))]);
                version_line(scene, line, &words)
            }
            (true, None) if props.pending => bone(scene, line, 72.0, 11.0, 0.0),
            (true, None) => version_line(scene, line, &t("install.versionUnavailable")),
        };
        self.version = (line, Some(shown));
        if let Some((summary, old)) = self.summary {
            if let Some(old) = old {
                scene.remove(old);
            }
            self.summary = Some((summary, Some(Self::summary(scene, summary, &props))));
            let dim = if props.refreshing { 0.6 } else { 1.0 };
            match was {
                Some(_) => scene.animate(summary, &[(Property::Opacity, dim)], css(HOVER_MS)),
                None => scene.set(summary, Property::Opacity, dim),
            }
        }
        self.drawn = Some(props);
    }

    // Adds the size summary rows, the drive usage bar and the drive line, with placeholders while pending.
    fn summary(scene: &mut Scene, parent: NodeId, props: &SideProps) -> NodeId {
        let inner = scene.add(parent, Content::Group);
        scene.set_style(inner, Style { direction: Direction::Column, gap: (0.0, 9.0), ..flow() });
        let preview = props.preview.as_ref();
        let room = space(preview, props.free, props.total);
        let approximate = preview.is_some_and(|preview| preview.approximate);
        let sized = |bytes: Option<f64>| preview.map_or_else(|| UNKNOWN.to_string(), |_| fmt_size(bytes, approximate));
        let mut lines = vec![(t("install.summary.download"), sized(preview.and_then(|p| p.download_bytes)))];
        if preview.is_none_or(|preview| preview.install_bytes.is_some()) {
            lines.push((t("install.summary.sizeOnDisk"), sized(preview.and_then(|p| p.install_bytes))));
        }
        let after = room.free_after.map_or_else(|| UNKNOWN.to_string(), fmt_bytes);
        lines.push((t("install.summary.freeAfter"), after));
        for (name, value) in lines {
            let row = scene.add(inner, Content::Group);
            scene.set_style(row, Style { align: Align::Center, justify: Align::Between, ..flow() });
            let mut look = label(&name, super::sans(12.5, 400), white(0.55));
            look.tabular = true;
            let name = scene.add(row, Content::Text(look));
            scene.set_style(name, flow());
            if props.pending {
                bone(scene, row, 56.0, 11.0, 0.0);
            } else {
                let mut look = label(&value, super::sans(12.5, 500), white(1.0));
                look.tabular = true;
                let value = scene.add(row, Content::Text(look));
                scene.set_style(value, flow());
            }
        }
        let bar = scene.add(inner, Content::Box(BoxLook { radius: pill(6.0), ..plate(white(0.1), None, 0.0) }));
        scene.set_style(bar, Style { size: (Dim::Auto, Dim::Px(6.0)), ..flow() });
        scene.set_clip(bar, Clip::Rounded(pill(6.0)));
        let used = scene.add(bar, Content::Box(plate(white(0.3), None, 0.0)));
        scene.set_style(used, Style { size: (Dim::Pct(room.used_pct as f32), Dim::Pct(100.0)), ..flow() });
        let taken = scene.add(bar, Content::Box(BoxLook { fill: accent(), ..BoxLook::default() }));
        scene.set_style(taken, Style { size: (Dim::Pct(room.install_pct as f32), Dim::Pct(100.0)), ..flow() });
        let line = scene.add(inner, Content::Group);
        scene.set_style(line, Style { align: Align::Center, gap: (6.0, 0.0), ..flow() });
        let ink = if room.short { WARNING } else { white(0.5) };
        plant_icon(scene, line, Icon { shape: HARD_DRIVE, size: 12.0, spin: false }, ink);
        let mut look = label(&drive_text(&props.path, props.free, props.total), super::sans(11.5, 400), ink);
        (look.wrap, look.tabular) = (Some(WRAPS), true);
        let words = scene.add(line, Content::Text(look));
        scene.set_style(words, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        inner
    }
}

// ------------ The Details Line ------------
// The details line is one line high whatever it holds, cut with an ellipsis and told in full by its tooltip.
// So picking packs never makes it wrap and the dialog keeps its size.

#[derive(Clone, Debug, PartialEq)]
pub enum DetailsLook {
    Hidden,
    Pending,
    Line { text: String, failed: bool },
}

pub struct Details {
    row: NodeId,
    pub hint: Hint,
    text: NodeId,
    bone: Option<NodeId>,
    pub retry: Option<LinkButton>,
    drawn: Option<DetailsLook>,
}

impl Details {
    // Plants the details line, hidden, with its tooltip and empty text.
    pub fn plant(cx: &mut Cx, pane: NodeId) -> Option<Details> {
        let row = cx.scene().map(|scene| {
            let row = scene.add(pane, Content::Group);
            scene.set_style(row, details_style(&DetailsLook::Hidden));
            row
        })?;
        let hint = Hint::plant(cx, row, HintProps::default());
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { align: Align::Center, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let text = words(scene, hint.node, details_words(""));
        Some(Details { row, hint, text, bone: None, retry: None, drawn: None })
    }

    // Draws the details line for its look, with a placeholder or Retry, only when it changed.
    pub fn draw(&mut self, cx: &mut Cx, look: DetailsLook) {
        if self.drawn.as_ref() == Some(&look) {
            return;
        }
        let tip = match &look {
            DetailsLook::Line { text, .. } => Some(text.clone()),
            DetailsLook::Hidden | DetailsLook::Pending => None,
        };
        self.hint.set(cx, HintProps { tip: tip.clone(), wrap: Some(WRAPPED), ..HintProps::default() });
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_style(self.row, details_style(&look));
        if let Some(bone) = self.bone.take() {
            scene.remove(bone);
        }
        if let Some(retry) = self.retry.take() {
            scene.remove(retry.node);
        }
        scene.set_content(self.text, Content::Text(details_words(tip.as_deref().unwrap_or_default())));
        match &look {
            DetailsLook::Pending => self.bone = Some(bone(scene, self.hint.node, 180.0, 11.0, 0.0)),
            DetailsLook::Line { failed: true, .. } => {
                self.retry = Some(LinkButton::plant(scene, self.row, None, &t("common.retry"), 11.5, RETRY));
            }
            DetailsLook::Hidden | DetailsLook::Line { .. } => {}
        }
        self.drawn = Some(look);
    }
}

// Returns the details row's one-line style, hidden when there is nothing to show.
fn details_style(look: &DetailsLook) -> Style {
    let display = if *look == DetailsLook::Hidden { Display::None } else { Display::Flex };
    let size = (Dim::Auto, Dim::Px(DETAILS_LINE));
    Style { display, align: Align::Center, gap: (3.2, 0.0), size, ..flow() }
}

// Returns the details text look, cut with an ellipsis.
fn details_words(text: &str) -> TextLook {
    let mut look = label(text, super::sans(11.5, 400), white(0.55));
    look.trim = Trim::Ellipsis;
    look
}

// ------------ Quality Cards And Content Packs ------------
// The three quality cards with their sizes and drive share (placeholders until the sizes are known), and the content
// pack grid with a switch per pack, or four placeholders while the list loads.

// Returns the description shown on a quality card.
fn quality_description(quality: ResourceQuality) -> String {
    match quality {
        ResourceQuality::Sd => t("install.quality.sd"),
        ResourceQuality::Hd => t("install.quality.hd"),
        ResourceQuality::Uhd => t("install.quality.uhd"),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PacksLook {
    None,
    List(Vec<(String, String, String)>),
    Loading,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CardLook {
    pub active: bool,
    pub busy: bool,
    pub size: Option<(String, f64, String)>,
    pub sized: bool,
}

pub struct QualityCard {
    pub quality: ResourceQuality,
    pub node: NodeId,
    pub inner: Option<NodeId>,
    pub drawn: Option<CardLook>,
}

// Adds the voice pack header and grid, returning each pack's tag, name and row, or placeholders.
pub fn packs_grid(scene: &mut Scene, inner: NodeId, look: &PacksLook) -> Vec<(String, String, NodeId)> {
    let head = scene.add(inner, Content::Group);
    scene.set_style(head, Style { align: Align::Baseline, justify: Align::Between, ..flow() });
    words(scene, head, section_label(&t("common.voicePacks")));
    words(scene, head, label(&t("install.voice.changeLater"), super::sans(11.5, 400), white(0.5)));
    let grid = scene.add(inner, Content::Group);
    scene.set_style(grid, Style { display: Display::Grid, columns: Columns::Count(2), gap: (8.0, 8.0), ..flow() });
    let PacksLook::List(packs) = look else {
        for _ in 0..4 {
            let placeholder = scene.add(grid, Content::Box(card()));
            scene.set_style(placeholder, Style { size: (Dim::Auto, Dim::Px(PACK_CARD)), ..flow() });
            pulse(scene, placeholder);
        }
        return Vec::new();
    };
    let mut rows = Vec::new();
    for (tag, name, meta) in packs {
        let row = scene.add(grid, Content::Box(card()));
        let spread = Style { align: Align::Center, justify: Align::Between, gap: (8.0, 0.0), ..flow() };
        scene.set_style(row, Style { padding: pad(13.0, 9.0), ..spread });
        let text = scene.add(row, Content::Group);
        scene.set_style(
            text,
            Style { direction: Direction::Column, shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() },
        );
        let mut title = label(name, super::sans(12.5, 500), white(1.0));
        title.trim = Trim::Ellipsis;
        words(scene, text, title);
        let mut line = label(meta, super::sans(11.0, 400), white(0.5));
        (line.trim, line.tabular) = (Trim::Ellipsis, true);
        words(scene, text, line);
        rows.push((tag.clone(), name.clone(), row));
    }
    rows
}

// Draws a quality card for its look, with placeholders until the sizes are known.
pub fn draw_card(scene: &mut Scene, card: &mut QualityCard, look: CardLook) {
    if card.drawn.as_ref() == Some(&look) {
        return;
    }
    let rest = if look.active { plate(white(0.09), Some((ACCENT_A, false)), RADIUS_UI) } else { self::card() };
    let hover = if look.active { rest.clone() } else { plate(white(0.08), Some((white(0.08), false)), RADIUS_UI) };
    scene.set_content(card.node, Content::Box(rest.clone()));
    scene.set_states(card.node, lit(&rest, hover, Some(0.98)));
    let waiting = Input { cursor: Cursor::Wait, ..pressable(Focus::Stop, true) };
    scene.set_input(card.node, if look.busy { waiting } else { pressable(Focus::Stop, false) });
    let option = RESOURCE_QUALITY_OPTIONS.iter().find(|option| option.value == card.quality);
    let name = option.map_or_else(|| card.quality.as_str().to_string(), |option| option.label());
    scene.set_access(card.node, Access { checked: Some(look.active), ..Access::new(Role::Radio, &name) });
    if let Some(old) = card.inner.take() {
        scene.remove(old);
    }
    let inner = scene.add(card.node, Content::Group);
    scene.set_style(inner, column(2.0));
    let head = scene.add(inner, Content::Group);
    scene.set_style(head, Style { align: Align::Center, justify: Align::Between, gap: (6.0, 0.0), ..flow() });
    words(scene, head, label(&name, super::sans(14.0, 600), white(1.0)));
    if card.quality == DEFAULT_RESOURCE_QUALITY {
        let tag = scene.add(head, Content::Box(BoxLook { radius: pill(17.0), ..plate(white(0.12), None, 0.0) }));
        scene.set_style(tag, Style { padding: pad(7.0, 1.0), shrink: 0.0, ..flow() });
        words(scene, tag, label(&t("install.quality.default"), super::sans(10.5, 500), white(0.8)));
    }
    let about = words(scene, inner, wrapped(&quality_description(card.quality), 11.5, 400, white(0.55), 1.4));
    scene.set_style(about, Style { min: (Dim::Auto, Dim::Px(34.0)), ..flow() });
    let above = |top: f32| Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) };
    if !look.sized {
        bone_line(scene, inner, (56.0, 15.0), 15.0 * 1.5, 6.0);
        usage_bar(scene, inner, None);
        bone_line(scene, inner, (72.0, 9.0), 11.0 * 1.5, 3.0);
        card.inner = Some(inner);
        card.drawn = Some(look);
        return;
    }
    let unknown = || "\u{2014}".to_string();
    let (size, share, download) = look.size.clone().unwrap_or_else(|| (unknown(), 0.0, unknown()));
    let mut big = label(&size, super::sans(15.0, 600), white(1.0));
    big.tabular = true;
    let big = words(scene, inner, big);
    scene.set_style(big, Style { margin: above(6.0), ..flow() });
    let fill = if look.active { accent() } else { Fill::Solid(white(0.35)) };
    usage_bar(scene, inner, Some((share, fill)));
    let mut small = label(&download, super::sans(11.0, 400), white(0.5));
    small.tabular = true;
    let small = words(scene, inner, small);
    scene.set_style(small, Style { margin: above(3.0), ..flow() });
    card.inner = Some(inner);
    card.drawn = Some(look);
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Install Dialog Side Tests ------------
    // Checks the space maths and wording, the pictures warmed at the pane's size, and the placeholder heights. Also
    // checks the folder name and path rules and that the details line keeps one line.

    fn preview(download: Option<f64>, install: Option<f64>, required: Option<f64>) -> InstallPreview {
        InstallPreview {
            download_bytes: download,
            install_bytes: install,
            required_bytes: required,
            ..InstallPreview::default()
        }
    }

    #[test]
    fn the_install_takes_its_size_on_disk_else_its_download() {
        let both = preview(Some(10.0), Some(30.0), None);
        let room = space(Some(&both), 100.0, 400.0);
        assert_eq!((room.install, room.required, room.free_after), (Some(30.0), Some(30.0), Some(70.0)));
        assert_eq!((room.used_pct, room.install_pct), (75.0, 7.5));
        let download_only = preview(Some(10.0), None, Some(50.0));
        let room = space(Some(&download_only), 40.0, 400.0);
        assert_eq!((room.install, room.required, room.short), (Some(10.0), Some(50.0), true));
        assert_eq!(space(None, 40.0, 400.0), Space { used_pct: 90.0, ..Space::default() });
    }

    #[test]
    fn unknown_free_space_is_never_short_and_leaves_nothing_after() {
        let big = preview(None, Some(500.0), None);
        let room = space(Some(&big), 0.0, 0.0);
        assert!(!room.short);
        assert_eq!((room.free_after, room.used_pct, room.install_pct), (None, 0.0, 0.0));
        assert_eq!(space(Some(&big), 100.0, 1000.0).free_after, Some(0.0));
    }

    #[test]
    fn sizes_and_drives_read_as_the_web_wrote_them() {
        assert_eq!(fmt_size(None, false), UNKNOWN);
        assert_eq!(fmt_size(Some(0.0), true), UNKNOWN);
        assert_eq!(fmt_size(Some(2.5e9), true), format!("~{}", fmt_bytes(2.5e9)));
        assert_eq!(drive_of("d:\\Games\\Wuthering"), "D:");
        assert_eq!(drive_of("\\\\server\\share"), "");
        assert_eq!(drive_of(""), "");
        assert_eq!(drive_text("D:\\Games", 0.0, 10.0), t("install.drive.checking"));
        let free = fmt_bytes(1e9);
        let total = fmt_bytes(5e9);
        let on_drive = drive_text("D:\\Games", 1e9, 5e9);
        assert!(on_drive.starts_with("D:") && on_drive.contains(&free) && on_drive.contains(&total), "{on_drive}");
        assert!(!drive_text("Games", 1e9, 5e9).starts_with("D:"));
    }

    #[test]
    fn the_pictures_warmed_are_the_ones_the_pane_paints_at_its_size() {
        for id in GameId::ALL {
            let warmed = pictures(id);
            let (still, icon) = (still_look(id), icon_look(id));
            assert_eq!(warmed.len(), usize::from(still.is_some()) + usize::from(icon.is_some()), "{id:?}");
            if let Some(look) = still {
                assert!(warmed.contains(&(look, (WIDTH, art_height(id)))), "{id:?}");
            }
            if let Some(look) = icon {
                assert!(warmed.contains(&(look, (ICON, ICON))), "{id:?}");
            }
            assert!(art_height(id) >= SIDE_LEAST);
        }
        assert!(art_height(GameId::Nte) >= MANAGED_TALL + PACKS_TALL);
        assert!(icon_look(GameId::Nte).is_some_and(|look| look.radius == Corners::all(RADIUS_UI)));
    }

    #[test]
    fn placeholders_stand_as_tall_as_the_lines_they_wait_for() {
        assert_eq!(VERSION_LINE, 18.0);
        assert_eq!(PACK_CARD, 9.0 * 2.0 + 18.75 + 16.5);
    }

    #[test]
    fn the_details_line_is_one_line_high_whatever_it_holds() {
        let every = "game files \u{b7} Korean voice \u{b7} Japanese voice \u{b7} English voice \u{b7} Chinese voice";
        let looks = [
            DetailsLook::Pending,
            DetailsLook::Line { text: "game files \u{b7} launcher runtime".to_string(), failed: false },
            DetailsLook::Line { text: format!("{every} \u{b7} launcher runtime"), failed: false },
            DetailsLook::Line { text: "Size details unavailable.".to_string(), failed: true },
        ];
        for look in &looks {
            let style = details_style(look);
            assert_eq!((style.size, style.wrap, style.display), ((Dim::Auto, Dim::Px(DETAILS_LINE)), false, Display::Flex));
        }
        assert_eq!(details_style(&DetailsLook::Hidden).display, Display::None);
        let words = details_words(every);
        assert_eq!((words.wrap, words.trim, words.line_height), (None, Trim::Ellipsis, super::super::LEADING));
        assert_eq!(DETAILS_LINE, 11.5 * 1.5);
    }

    #[test]
    fn a_folder_name_drops_what_windows_refuses_and_trailing_dots() {
        assert_eq!(folder_name_for("Wuthering: Waves?"), "Wuthering Waves");
        assert_eq!(folder_name_for("  Zenless Zone Zero. . "), "Zenless Zone Zero");
        assert_eq!(folder_name_for("<>:\"/\\|?*"), "");
        assert_eq!(INVALID_PATH_CHARS.len(), 9);
    }

    #[test]
    fn the_game_folder_is_added_unless_the_pick_already_ends_in_it() {
        assert_eq!(with_game_folder("D:\\Games", "Wuthering Waves"), "D:\\Games\\Wuthering Waves");
        assert_eq!(with_game_folder("D:\\Games\\", "Wuthering Waves"), "D:\\Games\\Wuthering Waves");
        assert_eq!(with_game_folder("D:\\Games\\wuthering waves\\", "Wuthering Waves"), "D:\\Games\\wuthering waves");
        assert_eq!(with_game_folder("D:/Games", ""), "D:/Games");
    }

    #[test]
    fn a_path_splits_into_its_parent_and_leaf_and_has_a_depth() {
        assert_eq!((parent_of("D:\\Games\\Wuwa"), leaf_of("D:\\Games\\Wuwa")), ("D:\\Games\\", "Wuwa"));
        assert_eq!((parent_of("D:/Games/Wuwa/"), leaf_of("D:/Games/Wuwa/")), ("D:/Games/", "Wuwa"));
        assert_eq!((parent_of("Wuwa"), leaf_of("Wuwa")), ("", "Wuwa"));
        assert_eq!(root_length("C:\\Games\\"), 8);
        assert!(too_deep("C:\\Games\\Wuthering Waves", 10.0));
        assert!(!too_deep("C:\\Games", 10.0));
        assert!(!too_deep("C:\\A very long folder name indeed", 0.0));
    }
}

#[cfg(test)]
mod install_modal_body_tests {
    use crate::views::ipc::InstallPreviewPart;

    use super::*;

    // ------------ Install Dialog Tests ------------
    // The folder rules, the path's depth, which preview errors are shown, and the packs sent when every one is chosen.
    // Also the lines under the options, the details line's look, a warm snapshot's final look, the region preselected.

    #[test]
    fn only_a_short_plain_sentence_is_shown_as_the_reason() {
        assert_eq!(preview_reason(Some("The server is busy.")), "The server is busy.");
        assert_eq!(preview_reason(Some("Try again later!")), "Try again later!");
        let fallback = t("install.details.unreachable");
        assert_eq!(preview_reason(None), fallback);
        assert_eq!(preview_reason(Some("No full stop")), fallback);
        assert_eq!(preview_reason(Some("HTTP 503 from the server.")), fallback);
        assert_eq!(preview_reason(Some("Request error.")), fallback);
        assert_eq!(preview_reason(Some("{\"code\":1}.")), fallback);
        assert_eq!(preview_reason(Some(&format!("{}.", "x".repeat(100)))), fallback);
    }

    #[test]
    fn every_pack_chosen_sends_no_list() {
        let pack = |tag: &str, selected: bool| ContentPack { tag: tag.to_string(), selected, ..ContentPack::default() };
        assert_eq!(chosen_tags(&[pack("en", true), pack("ja", true)]), None);
        assert_eq!(chosen_tags(&[pack("en", true), pack("ja", false)]), Some(vec!["en".to_string()]));
        assert_eq!(chosen_tags(&[pack("en", false)]), Some(Vec::new()));
        let named = ContentPack { language: Some("English".to_string()), bytes: 2e9, ..pack("en", true) };
        assert_eq!(pack_meta(&named), format!("en \u{b7} {}", fmt_bytes(2e9)));
        assert_eq!(pack_meta(&pack("en", true)), fmt_bytes(0.0));
    }

    #[test]
    fn the_lines_under_the_options_follow_the_state() {
        let failed = State { preview_failed: true, preview_error: Some("Busy.".to_string()), ..State::default() };
        assert_eq!(
            details_text(&failed),
            Some(tv("install.details.unavailable", &[("reason", Arg::Text("Busy.".into()))]))
        );
        assert_eq!(details_text(&State::default()), None);
        let preview = InstallPreview { install_bytes: Some(50.0), ..Default::default() };
        let short = State { preview: Some(preview), free: 10.0, total: 100.0, ..State::default() };
        assert!(short_text(&short).is_some() && !short.pending());
        assert_eq!(short_text(&State { free: 100.0, ..State::default() }), None);
        let deep = State { path: "C:\\Games\\Somewhere".to_string(), max_root_length: 8.0, ..State::default() };
        assert!(deep_text(GameId::Wuwa, &deep).is_some());
        assert_eq!(deep_text(GameId::Wuwa, &State::default()), None);
    }

    fn including(labels: &[&str]) -> InstallPreview {
        let part = |label: &&str| InstallPreviewPart { label: label.to_string(), ..InstallPreviewPart::default() };
        InstallPreview { install_bytes: Some(5e10), parts: labels.iter().map(part).collect(), ..Default::default() }
    }

    fn voices(selected: bool) -> Vec<ContentPack> {
        let pack = |tag: &str, language: &str| ContentPack {
            tag: tag.to_string(),
            language: Some(language.to_string()),
            bytes: 4e9,
            selected,
            ..ContentPack::default()
        };
        vec![pack("ko", "Korean"), pack("ja", "Japanese"), pack("en", "English"), pack("zh", "Chinese")]
    }

    #[test]
    fn the_details_line_keeps_one_line_whatever_packs_are_picked() {
        let none = State { preview: Some(including(&["game files", "launcher runtime"])), ..State::default() };
        let every =
            ["game files", "Korean voice", "Japanese voice", "English voice", "Chinese voice", "launcher runtime"];
        let all = State { preview: Some(including(&every)), packs: Some(voices(true)), ..State::default() };
        let failed = State { preview_failed: true, preview_error: Some("Busy.".to_string()), ..State::default() };
        let looks = [&none, &all, &failed, &State::default()].map(details_look);
        assert!(matches!(&looks[1], DetailsLook::Line { text, failed: false } if text.contains("Chinese voice")));
        assert!(matches!(looks[2], DetailsLook::Line { failed: true, .. }));
        assert_eq!(looks[3], DetailsLook::Pending);
    }

    #[test]
    fn a_warm_snapshot_plants_the_final_look_and_a_cold_one_waits_in_place() {
        let snap = InstallSnapshot {
            path: "D:\\Games\\Neverness to Everness".to_string(),
            max_root_length: 80.0,
            free: 2e11,
            total: 1e12,
            preview: Some(including(&["game files", "launcher runtime"])),
            packs: Some(voices(false)),
            ..InstallSnapshot::default()
        };
        let warm = State::seeded(Some(snap), true);
        assert!(!warm.loading && !warm.pending() && !warm.deep());
        assert!(matches!(packs_look(GameId::Nte, &warm), PacksLook::List(rows) if rows.len() == 4));
        assert!(matches!(details_look(&warm), DetailsLook::Line { failed: false, .. }));
        assert_eq!(side_props(GameId::Nte, &warm).pending, false);
        let cold = State::seeded(None, true);
        assert!(cold.loading && cold.pending());
        assert_eq!(details_look(&cold), DetailsLook::Pending);
        assert!(!State::seeded(None, false).loading);
    }

    #[test]
    fn the_region_choice_preselects_the_entry_the_dialog_installs() {
        let mut stores = Stores::default();
        stores.library.ready_regions = vec![GameId::Hi3Jp, GameId::Hi3Sea];
        let value = |id: GameId| region_select(&stores, id, false).map(|select| select.value);
        assert_eq!(value(GameId::Hi3).as_deref(), Some("hi3"));
        assert_eq!(value(GameId::Hi3Jp).as_deref(), Some("hi3-jp"));
        assert_eq!(value(GameId::Nte), None);
        let options = region_select(&stores, GameId::Hi3, false).map(|select| select.options.len());
        assert_eq!(options, Some(3));
    }
}
