// ------------ Overlay Panel ------------
// The Overlay tab of Settings. Turns the in-game overlay on, sets its shortcuts, and covers screenshot and
// recording options including which audio (even Discord voice) goes into clips.

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Key, Role};
use peebify_ui::look::{Align, BoxLook, Content, Dim, Direction, Display, Edges, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::stage::Stage;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use super::game_launch_options::{CardRow, Control, Picked};
use super::setting_row::{setting_on, SettingRow};
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps};
use crate::views::components::ui::panels::{CardProps, GroupProps, SettingCard, SettingsGroup};
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement, NARROW};
use crate::views::components::ui::{activated, flow, ink_to, label, lit, plain_box, plain_text, plant_icon, plate};
use crate::views::components::ui::{pressable, Icon, Ink};
use crate::views::data::games::{game, GameId};
use crate::views::data::settings::{section, setting, Setting, SettingsCategory};
use crate::views::lib::hooks::now_ms;
use crate::views::lib::hotkeys::{accelerator_of, capture_hint, Keys, KeysProps, ShortcutCapture};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{
    ALERT_TRIANGLE, CHECK, FOLDER_OPEN, GAMEPAD_2, INFO, KEYBOARD, MESSAGE_CIRCLE, MIC, VOLUME_2,
};
use crate::views::lib::ipc::set_setting;
use crate::views::lib::ipc_mods::{get_loader_settings, set_loader_setting, LoaderSetting, LoaderSettingKind};
use crate::views::lib::ipc_overlay::{
    audio_track_label, choose_capture_folder, get_overlay_config, hotkey_label, open_capture_folder,
    reset_capture_folder, set_overlay_hotkey, toggled_audio_tracks, OverlayAudioTrack, OverlayConfig,
};
use crate::views::store::notifications_store::{Notice, NotifType};
use crate::views::store::{overlay_store, settings_store, Changed, Stores};
use crate::views::theme::{self, black, white, RADIUS_TILE, RADIUS_UI};

const MEASURE: f32 = 56.0;
const NOTE_MEASURE: f32 = 72.0;
const TRACKS_WIDTH: f32 = 460.0;
const INFO_INK: Ink = Ink { rest: white(0.55), hover: white(1.0) };
const TRACK_INK: Ink = Ink { rest: white(0.65), hover: white(1.0) };

// Returns the Overlay tab's settings in the named group, in table order.
fn overlay_rows(group: &str) -> Vec<&'static Setting> {
    section(SettingsCategory::Overlay).settings.iter().filter(|row| row.group == Some(group)).collect()
}

// Returns the icon an audio track wears, a speaker for any track it does not know.
fn track_icon(id: &str) -> &'static [&'static str] {
    match id {
        "mic" => MIC,
        "game" => GAMEPAD_2,
        "discord" => MESSAGE_CIRCLE,
        _ => VOLUME_2,
    }
}

// Tells whether a change to the setting means the overlay config must be read again.
fn reloads_on(key: &str) -> bool {
    key.starts_with("overlay") || key == "launchAction"
}

// Returns the sorted overlay and launch action settings, to spot when one changed.
fn watched_settings(stores: &Stores) -> Vec<(String, String)> {
    let mut watched: Vec<(String, String)> =
        stores.settings.values.iter().filter(|(key, _)| reloads_on(key)).map(|(k, v)| (k.clone(), v.clone())).collect();
    watched.sort();
    watched
}

// Returns the screenshot rows, with the quality row only while the format is JPEG.
fn shot_rows(values: &Stores) -> Vec<&'static Setting> {
    let jpeg = values.settings.value("overlayShotFormat") == "jpeg";
    overlay_rows("common.screenshots").into_iter().filter(|row| row.id != "overlayShotQuality" || jpeg).collect()
}

// Pushes a notification into the list and marks the notifications as changed.
fn push(stores: &mut Stores, kind: NotifType, title: String, text: String) {
    stores.notifications.push(Notice::new(kind, title, text), now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// Returns the width of one digit in body text, used to size line lengths.
fn measure_of(cx: &mut Cx<'_>) -> f32 {
    Stage::of(cx.ui).measure(&label("0", theme::sans(12.5, 400), white(1.0)), 1.0).width.max(1.0)
}

// ------------ Reading ------------
// The config and the loader's own shortcuts are read again when the tab opens, when an overlay setting changes and
// when the loader's file changes (that event refreshes the store). The loader answers for the game it picks.

#[derive(Default)]
struct Reads {
    failed: bool,
    loader_game: Option<GameId>,
    unbound: Vec<LoaderSetting>,
}

// Reads the overlay config and the loader's settings again, storing them for the game the loader picks.
fn load(cx: &mut Cx<'_>) {
    get_overlay_config(cx, |cx, _, config| {
        cx.ui.slot::<Reads>().failed = config.is_none();
        cx.stores.changed.insert(Changed::OVERLAY);
        overlay_store::set_config(cx.stores, config);
    });
    get_loader_settings(cx, None, |cx, _, read| {
        let game = read.game_id.as_deref().and_then(|id| id.parse::<GameId>().ok());
        let reads = cx.ui.slot::<Reads>();
        reads.loader_game = game;
        match game {
            Some(id) => {
                reads.unbound.clear();
                overlay_store::set_loader(cx.stores, id, read.rows);
            }
            None => {
                reads.unbound = read.rows;
                cx.stores.changed.insert(Changed::LOADER);
            }
        }
    });
}

// Returns the loader's game and its key shortcuts, from the store or from the unbound read.
fn loader_keys(cx: &mut Cx<'_>) -> (Option<GameId>, Vec<LoaderSetting>) {
    let reads = cx.ui.slot::<Reads>();
    let game = reads.loader_game;
    let rows = match game {
        Some(id) => cx.stores.overlay.loader.get(&id).cloned().unwrap_or_default(),
        None => reads.unbound.clone(),
    };
    (game, rows.into_iter().filter(|row| row.kind == LoaderSettingKind::Key).collect())
}

// ------------ Notes And Slots ------------
// A slot is an empty column a part plants into, so optional parts keep their place in a box. A note is the dimmed
// line under a row, indented to its text.

// Plants an empty column that an optional part plants into later.
fn slot(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { direction: Direction::Column, ..flow() });
    node
}

struct Note {
    node: NodeId,
    text: NodeId,
}

impl Note {
    // Plants an empty dimmed note indented to the row text.
    fn plant(scene: &mut Scene, parent: NodeId) -> Note {
        let node = scene.add(parent, Content::Box(plate(black(0.12), None, 0.0)));
        let padding = Edges { top: 12.0, right: 20.0, bottom: 12.0, left: 68.0 };
        scene.set_style(node, Style { align: Align::Start, padding, ..flow() });
        let text = scene.add(node, plain_text());
        Note { node, text }
    }

    // Sets the note's words, wrapped to the note's line length.
    fn dress(&self, scene: &mut Scene, words: &str, measure: f32) {
        let mut look = label(words, theme::sans(12.5, 400), white(0.55));
        (look.line_height, look.wrap) = (theme::LEADING_SNUG, Some(NOTE_MEASURE * measure));
        scene.set_content(self.text, Content::Text(look));
        scene.set_style(self.text, Style { max: (Dim::Px(NOTE_MEASURE * measure), Dim::Auto), ..flow() });
    }
}

// ------------ Shortcut Rows ------------
// A row per shortcut: its key caps in a button, which listens for a new shortcut when pressed ("Press shortcut...")
// and, when the shortcut differs from its default, a Reset button.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bound {
    Overlay,
    Loader,
}

#[derive(Clone, Debug, PartialEq)]
struct ShortcutLook {
    title: String,
    description: Option<String>,
    accelerator: String,
    default: String,
    capturing: bool,
    disabled: bool,
}

struct ShortcutRow {
    id: String,
    bound: Bound,
    card: SettingCard,
    reset: Option<ActionButton>,
    button: NodeId,
    inside: Vec<NodeId>,
    keys: Option<Keys>,
    look: Option<ShortcutLook>,
}

// Returns the shortcut button's frame, bright while listening and lighter on hover.
fn capture_frame(capturing: bool, hovered: bool) -> BoxLook {
    match (capturing, hovered) {
        (true, _) => plate(white(0.12), Some((white(1.0), false)), RADIUS_UI),
        (false, true) => plate(white(0.09), Some((white(0.25), false)), RADIUS_UI),
        (false, false) => plate(white(0.05), Some((white(0.15), false)), RADIUS_UI),
    }
}

impl ShortcutRow {
    // Plants a shortcut card with an empty key button.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, id: &str, bound: Bound) -> ShortcutRow {
        let card = SettingCard::plant(cx, parent, CardProps::default());
        let button = match cx.scene() {
            Some(scene) => {
                let node = scene.add(card.control, plain_box());
                let padding = Edges { top: 5.0, right: 9.0, bottom: 5.0, left: 9.0 };
                let style =
                    Style { align: Align::Center, gap: (5.0, 0.0), padding, min: (Dim::Auto, Dim::Px(34.0)), ..flow() };
                scene.set_style(node, style);
                node
            }
            None => card.control,
        };
        ShortcutRow { id: id.to_string(), bound, card, reset: None, button, inside: Vec::new(), keys: None, look: None }
    }

    // Updates the card, the Reset button and the key caps or placeholder words, skipping an unchanged look.
    fn dress(&mut self, cx: &mut Cx<'_>, look: ShortcutLook) {
        if self.look.as_ref() == Some(&look) {
            return;
        }
        let icon = Some(Icon { shape: KEYBOARD, size: 18.0, spin: false });
        let card = CardProps {
            title: look.title.clone(),
            description: look.description.clone(),
            icon,
            disabled: look.disabled,
            ..CardProps::default()
        };
        self.card.set(cx, card);
        let changed = !look.default.is_empty() && look.accelerator != look.default;
        match (changed, self.reset.as_mut()) {
            (true, Some(_)) => {}
            (true, None) => {
                let props = ButtonProps { label: t("common.reset"), ..ButtonProps::default() };
                let reset = ActionButton::plant(cx, self.card.control, props);
                if let Some(scene) = cx.scene() {
                    scene.reorder(reset.node, 0);
                }
                self.reset = Some(reset);
            }
            (false, _) => {
                if let Some(reset) = self.reset.take() {
                    reset.remove(cx);
                }
            }
        }
        let redraw = self
            .look
            .as_ref()
            .is_none_or(|old| (old.capturing, &old.accelerator) != (look.capturing, &look.accelerator));
        if redraw {
            if let Some(keys) = self.keys.take() {
                keys.remove(cx);
            }
            if let Some(scene) = cx.scene() {
                for node in self.inside.drain(..) {
                    scene.remove(node);
                }
            }
            let words = match (look.capturing, look.accelerator.is_empty()) {
                (true, _) => Some((t("overlay.settings.pressShortcut"), white(1.0))),
                (false, true) => Some((t("settings.overlay.notSet"), white(0.7))),
                (false, false) => None,
            };
            match words {
                Some((words, tone)) => {
                    if let Some(scene) = cx.scene() {
                        let text = scene.add(self.button, Content::Text(label(&words, theme::sans(12.5, 500), tone)));
                        let padding = Edges { left: 6.0, right: 6.0, ..Edges::all(0.0) };
                        scene.set_style(text, Style { padding, ..flow() });
                        scene.set_input(text, Input { hit: Hit::None, ..Input::default() });
                        self.inside.push(text);
                    }
                }
                None => {
                    let keys = Keys::plant(
                        cx,
                        self.button,
                        KeysProps { accelerator: look.accelerator.clone(), compact: false },
                    );
                    if let Some(scene) = cx.scene() {
                        scene.set_input(keys.node, Input { hit: Hit::None, ..Input::default() });
                    }
                    self.keys = Some(keys);
                }
            }
        }
        if let Some(scene) = cx.scene() {
            let shown =
                if look.accelerator.is_empty() { t("settings.overlay.notSet") } else { look.accelerator.clone() };
            let name = format!("{}: {shown}", look.title);
            let rest = capture_frame(look.capturing, false);
            let hover = capture_frame(look.capturing, true);
            scene.set_content(self.button, Content::Box(rest.clone()));
            scene.set_states(self.button, lit(&rest, hover, None));
            scene.set_input(self.button, pressable(Focus::Stop, look.disabled));
            scene.set_access(self.button, Access::new(Role::Button, &name));
        }
        self.look = Some(look);
    }

    // Removes the shortcut row's card.
    fn remove(self, cx: &mut Cx<'_>) {
        self.card.remove(cx);
    }
}

// ------------ Audio Tracks ------------
// Pill checkboxes for the sound that goes into clips; one that is not available rests with a tip saying why.

struct TrackPill {
    id: String,
    hint: Hint,
    node: NodeId,
    ink: NodeId,
    drawn: Option<(bool, bool, String)>,
    hovered: bool,
}

impl TrackPill {
    // Plants an empty audio track pill with its tooltip.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, track: &OverlayAudioTrack) -> Option<TrackPill> {
        let mut hint = Hint::plant(cx, parent, HintProps::default());
        let scene = cx.scene()?;
        let node = scene.add(hint.node, plain_box());
        let padding = Edges { top: 0.0, right: 14.0, bottom: 0.0, left: 12.0 };
        scene.set_style(node, Style { align: Align::Center, size: (Dim::Auto, Dim::Px(34.0)), padding, ..flow() });
        let ink = scene.add(node, Content::Group);
        scene.set_style(ink, Style { align: Align::Center, gap: (8.0, 0.0), ..flow() });
        scene.set_input(ink, Input { hit: Hit::None, ..Input::default() });
        hint.focus_with(node);
        Some(TrackPill { id: track.id.clone(), hint, node, ink, drawn: None, hovered: false })
    }

    // Draws the pill as checked or not, dimmed with a tip when the track is unavailable.
    fn dress(&mut self, cx: &mut Cx<'_>, track: &OverlayAudioTrack, on: bool) {
        let words = audio_track_label(&track.id, &track.label);
        let drawn = (on, track.available, words.clone());
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let tip = (!track.available).then(|| t("settings.overlay.trackUnavailable"));
        self.hint.set(cx, HintProps { tip, placement: Placement::Bottom, wrap: None });
        let Some(scene) = cx.scene() else {
            return;
        };
        let (fill, border) = if on { (white(0.12), white(0.5)) } else { (white(0.0), white(0.12)) };
        let rest = plate(fill, Some((border, false)), RADIUS_UI);
        let hover =
            if on || !track.available { rest.clone() } else { plate(fill, Some((white(0.25), false)), RADIUS_UI) };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, hover, None));
        scene.set_input(self.node, pressable(Focus::Stop, !track.available));
        scene.set_access(self.node, Access { checked: Some(on), ..Access::new(Role::Checkbox, &words) });
        scene.set(self.node, Property::Opacity, if track.available { 1.0 } else { 0.4 });
        scene.remove(self.ink);
        self.ink = scene.add(self.node, Content::Group);
        scene.set_style(self.ink, Style { align: Align::Center, gap: (8.0, 0.0), ..flow() });
        scene.set_input(self.ink, Input { hit: Hit::None, ..Input::default() });
        plant_icon(scene, self.ink, Icon { shape: track_icon(&track.id), size: 14.0, spin: false }, white(1.0));
        let text = scene.add(self.ink, Content::Text(label(&words, theme::sans(13.0, 500), white(1.0))));
        scene.set_style(text, flow());
        if on {
            plant_icon(scene, self.ink, Icon { shape: CHECK, size: 13.0, spin: false }, white(1.0));
        }
        self.drawn = Some(drawn);
        self.shade(scene);
    }

    // Fades the pill's icon and words for hover, staying bright while it is checked.
    fn shade(&self, scene: &mut Scene) {
        let (on, available) = self.drawn.as_ref().map_or((false, true), |drawn| (drawn.0, drawn.1));
        let ink = if on { Ink::fixed(white(1.0)) } else { TRACK_INK };
        ink_to(scene, self.ink, ink, self.hovered && available);
    }
}

struct Tracks {
    node: NodeId,
    row: NodeId,
    title: NodeId,
    description: NodeId,
    pills_node: NodeId,
    pills: Vec<TrackPill>,
    note: Note,
}

impl Tracks {
    // Plants the audio tracks row with its title, description, pill area and the Windows 11 note.
    fn plant(cx: &mut Cx<'_>, parent: NodeId) -> Option<Tracks> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { direction: Direction::Column, ..flow() });
        let row = scene.add(node, Content::Group);
        let padding = Edges { top: 16.0, right: 20.0, bottom: 16.0, left: 20.0 };
        scene.set_style(
            row,
            Style { align: Align::Start, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() },
        );
        let left = scene.add(row, Content::Group);
        let min = (Dim::Px(0.0), Dim::Auto);
        scene.set_style(left, Style { align: Align::Center, gap: (12.0, 0.0), min, ..flow() });
        let tile = scene.add(left, Content::Box(plate(white(0.05), None, RADIUS_TILE)));
        let middle = Align::Center;
        let side = (Dim::Px(36.0), Dim::Px(36.0));
        scene.set_style(tile, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
        plant_icon(scene, tile, Icon { shape: VOLUME_2, size: 18.0, spin: false }, white(0.7));
        let column = scene.add(left, Content::Group);
        scene.set_style(column, Style { direction: Direction::Column, min, ..flow() });
        let title = scene.add(column, plain_text());
        scene.set_style(title, flow());
        let description = scene.add(column, plain_text());
        let pills_node = scene.add(row, Content::Group);
        let max = (Dim::Px(TRACKS_WIDTH), Dim::Auto);
        scene.set_style(pills_node, Style { wrap: true, justify: Align::End, gap: (8.0, 8.0), max, ..flow() });
        let note = Note::plant(scene, node);
        Some(Tracks { node, row, title, description, pills_node, pills: Vec::new(), note })
    }

    // Updates the pills to the config's tracks, dims the row when the overlay is off and shows the note.
    fn dress(&mut self, cx: &mut Cx<'_>, config: &OverlayConfig, enabled: bool) {
        let measure = measure_of(cx);
        if config.audio_tracks.iter().map(|track| &track.id).ne(self.pills.iter().map(|pill| &pill.id)) {
            for pill in self.pills.drain(..) {
                pill.hint.remove(cx);
            }
            for track in &config.audio_tracks {
                if let Some(pill) = TrackPill::plant(cx, self.pills_node, track) {
                    self.pills.push(pill);
                }
            }
        }
        for (pill, track) in self.pills.iter_mut().zip(&config.audio_tracks) {
            let on = config.selected_audio_tracks.contains(&track.id);
            pill.dress(cx, track, on);
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let title = t("settings.overlay.audio");
        scene.set_content(self.title, Content::Text(label(&title, theme::sans(14.0, 500), white(1.0))));
        let room = MEASURE * measure;
        let mut line = label(&t("settings.overlay.audioDescription"), theme::sans(12.5, 400), white(0.55));
        (line.line_height, line.wrap) = (theme::LEADING_SNUG, Some(room));
        scene.set_content(self.description, Content::Text(line));
        let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(self.description, Style { margin, max: (Dim::Px(room), Dim::Auto), ..flow() });
        scene.set_access(self.pills_node, Access::new(Role::Group, &title));
        scene.set_input(self.row, Input { disabled: !enabled, ..Input::default() });
        scene.set(self.row, Property::Opacity, if enabled { 1.0 } else { 0.5 });
        let display = if config.per_app_audio { Display::None } else { Display::Flex };
        let padding = Edges { top: 12.0, right: 20.0, bottom: 12.0, left: 68.0 };
        scene.set_style(self.note.node, Style { display, align: Align::Start, padding, ..flow() });
        self.note.dress(scene, &t("settings.overlay.perAppNeedsWindows11"), measure);
    }
}

// ------------ The Panel ------------

struct Master {
    row: SettingRow,
    info: Option<(Hint, NodeId, NodeId)>,
    closes: CardRow,
    window_error: CardRow,
    note: Note,
}

pub struct OverlayPanel {
    pub node: NodeId,
    overlay: SettingsGroup,
    master: Option<Master>,
    shortcuts: SettingsGroup,
    shortcut_rows: Vec<ShortcutRow>,
    screenshots: SettingsGroup,
    shot_rows: Vec<(&'static str, SettingRow)>,
    recording: SettingsGroup,
    rec_rows: Vec<SettingRow>,
    tracks_slot: NodeId,
    tracks: Option<Tracks>,
    files_group: SettingsGroup,
    folder: CardRow,
    failed: CardRow,
    capture: ShortcutCapture,
    hinted: bool,
    watched: Vec<(String, String)>,
}

impl OverlayPanel {
    // Returns the stores whose changes redraw the Overlay tab.
    pub fn reads() -> Changed {
        Changed::SETTINGS | Changed::MODS | Changed::OVERLAY | Changed::LOADER | Changed::LANGUAGE | Changed::UI
    }

    // Plants the overlay, shortcut, screenshot, recording and files groups and starts reading the config.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> OverlayPanel {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, gap: (0.0, 28.0), ..flow() });
                node
            }
            None => parent,
        };
        let group = |cx: &mut Cx<'_>| SettingsGroup::plant(cx, node, GroupProps::default());
        let overlay = group(cx);
        let master = setting("overlayEnabled").and_then(|row| {
            let row = SettingRow::plant(cx, overlay.body.node, row);
            let closes = CardRow::plant(cx, overlay.body.node);
            let window_error = CardRow::plant(cx, overlay.body.node);
            let note = Note::plant(cx.scene()?, overlay.body.node);
            Some(Master { row, info: None, closes, window_error, note })
        });
        let shortcuts = group(cx);
        let screenshots = group(cx);
        let recording = group(cx);
        let rec_rows: Vec<SettingRow> = overlay_rows("settings.groups.recording")
            .into_iter()
            .map(|row| SettingRow::plant(cx, recording.body.node, row))
            .collect();
        let tracks_slot = cx.scene().map_or(recording.body.node, |scene| slot(scene, recording.body.node));
        let files_group = group(cx);
        let folder = CardRow::plant(cx, files_group.body.node);
        let failed = CardRow::plant(cx, files_group.body.node);
        let mut panel = OverlayPanel {
            node,
            overlay,
            master,
            shortcuts,
            shortcut_rows: Vec::new(),
            screenshots,
            shot_rows: Vec::new(),
            recording,
            rec_rows,
            tracks_slot,
            tracks: None,
            files_group,
            folder,
            failed,
            capture: ShortcutCapture::default(),
            hinted: false,
            watched: watched_settings(cx.stores),
        };
        load(cx);
        overlay_store::reload_status(cx);
        panel.update(cx, Changed::NONE);
        panel
    }

    // Tells whether the overlay switch is on.
    fn enabled(stores: &Stores) -> bool {
        setting("overlayEnabled").is_some_and(|row| setting_on(row, stores.settings.value(row.id)))
    }

    // Reads the config again when a watched setting changed and redraws every group.
    pub fn update(&mut self, cx: &mut Cx<'_>, changed: Changed) {
        if !cx.stores.ui.focused && self.capture.capturing().is_some() {
            self.capture.end(cx);
        }
        if changed.meets(Changed::SETTINGS) {
            let watched = watched_settings(cx.stores);
            if watched != self.watched {
                self.watched = watched;
                load(cx);
            }
        }
        let enabled = Self::enabled(cx.stores);
        let config = cx.stores.overlay.config.clone();
        let window_error =
            cx.stores.overlay.status.as_ref().and_then(|status| status.window_error.clone()).filter(|e| !e.is_empty());
        self.overlay.set(cx, GroupProps { label: Some(t("common.overlay")), ..GroupProps::default() });
        self.dress_master(cx, enabled, config.as_ref(), window_error);
        self.dress_shortcuts(cx, enabled, config.as_ref());
        self.screenshots.set(cx, GroupProps { label: Some(t("common.screenshots")), ..GroupProps::default() });
        let wanted = shot_rows(cx.stores);
        if wanted.iter().map(|row| row.id).ne(self.shot_rows.iter().map(|(id, _)| *id)) {
            for (_, row) in self.shot_rows.drain(..) {
                row.remove(cx);
            }
            for row in wanted {
                self.shot_rows.push((row.id, SettingRow::plant(cx, self.screenshots.body.node, row)));
            }
        }
        for row in self.shot_rows.iter_mut().map(|(_, row)| row).chain(self.rec_rows.iter_mut()) {
            row.update(cx);
        }
        if let Some(master) = self.master.as_mut() {
            master.row.update(cx);
        }
        self.recording.set(cx, GroupProps { label: Some(t("settings.groups.recording")), ..GroupProps::default() });
        match (&config, self.tracks.as_mut()) {
            (Some(config), Some(tracks)) => tracks.dress(cx, config, enabled),
            (Some(config), None) => {
                self.tracks = Tracks::plant(cx, self.tracks_slot);
                if let Some(tracks) = self.tracks.as_mut() {
                    tracks.dress(cx, config, enabled);
                }
            }
            (None, _) => {
                if let (Some(tracks), Some(scene)) = (self.tracks.take(), cx.scene()) {
                    scene.remove(tracks.node);
                }
            }
        }
        self.files_group.set(cx, GroupProps { label: Some(t("settings.groups.files")), ..GroupProps::default() });
        self.dress_files(cx, config.as_ref());
    }

    // Draws the master switch's info button, the closes-on-launch warning, the window error and the off note.
    fn dress_master(&mut self, cx: &mut Cx<'_>, enabled: bool, config: Option<&OverlayConfig>, error: Option<String>) {
        let measure = measure_of(cx);
        let Some(master) = self.master.as_mut() else {
            return;
        };
        match (enabled, master.info.is_some()) {
            (true, false) => {
                let tip = Some(t("settings.overlay.borderlessDescription"));
                let mut hint = Hint::plant(
                    cx,
                    master.row.card.badge,
                    HintProps { tip, placement: Placement::Bottom, wrap: Some(NARROW) },
                );
                if let Some(scene) = cx.scene() {
                    let button = scene.add(hint.node, Content::Box(plate(white(0.0), None, 10.0)));
                    let rest = plate(white(0.0), None, 10.0);
                    scene.set_states(button, lit(&rest, plate(white(0.1), None, 10.0), None));
                    let middle = Align::Center;
                    let side = (Dim::Px(20.0), Dim::Px(20.0));
                    scene.set_style(button, Style { size: side, align: middle, justify: middle, ..flow() });
                    scene.set_input(button, pressable(Focus::Stop, false));
                    scene.set_access(button, Access::new(Role::Button, &t("settings.overlay.borderlessDescription")));
                    let icon = plant_icon(scene, button, Icon { shape: INFO, size: 15.0, spin: false }, white(1.0));
                    scene.set_input(icon, Input { hit: Hit::None, ..Input::default() });
                    scene.set(icon, Property::Opacity, INFO_INK.opacity(false));
                    hint.focus_with(button);
                    master.info = Some((hint, button, icon));
                }
            }
            (false, true) => {
                if let Some((hint, ..)) = master.info.take() {
                    hint.remove(cx);
                }
            }
            _ => {}
        }
        let alert = Some(Icon { shape: ALERT_TRIANGLE, size: 18.0, spin: false });
        let closes = config.filter(|config| config.launch_action == "close").map(|_| {
            let props = CardProps {
                title: t("settings.overlay.closesTitle"),
                description: Some(t("settings.overlay.closesDescription")),
                icon: alert,
                danger: true,
                ..CardProps::default()
            };
            let instead = ButtonProps { label: t("settings.overlay.minimizeInstead"), ..ButtonProps::default() };
            (props, vec![Control::Button { id: "minimize", props: instead, tip: None }])
        });
        master.closes.set(cx, closes);
        let error = error.filter(|_| enabled).map(|error| {
            let props = CardProps {
                title: t("settings.overlay.windowErrorTitle"),
                description: Some(tv("settings.overlay.windowErrorDescription", &[("error", Arg::Text(error))])),
                icon: alert,
                danger: true,
                ..CardProps::default()
            };
            (props, Vec::new())
        });
        master.window_error.set(cx, error);
        if let Some(scene) = cx.scene() {
            let display = if enabled { Display::None } else { Display::Flex };
            let padding = Edges { top: 12.0, right: 20.0, bottom: 12.0, left: 68.0 };
            scene.set_style(master.note.node, Style { display, align: Align::Start, padding, ..flow() });
            master.note.dress(scene, &t("settings.overlay.featuresHint"), measure);
        }
    }

    // Builds the overlay and loader shortcut rows, planting them again only when the set of shortcuts changed.
    fn dress_shortcuts(&mut self, cx: &mut Cx<'_>, enabled: bool, config: Option<&OverlayConfig>) {
        let hint = Some(t("settings.overlay.shortcutsDescription"));
        self.shortcuts.set(cx, GroupProps { label: Some(t("settings.groups.shortcuts")), hint });
        if let Some(scene) = cx.scene() {
            let display = if config.is_some() { Display::Flex } else { Display::None };
            scene.set_style(self.shortcuts.node, Style { display, direction: Direction::Column, ..flow() });
        }
        let (loader_game, loader) = loader_keys(cx);
        let capturing = self.capture.capturing().map(str::to_string);
        let mut wanted: Vec<(String, Bound, ShortcutLook)> = Vec::new();
        for hotkey in config.map(|config| config.hotkeys.as_slice()).unwrap_or_default() {
            let look = ShortcutLook {
                title: hotkey_label(&hotkey.id, &hotkey.label),
                description: None,
                accelerator: hotkey.accelerator.clone(),
                default: hotkey.default.clone(),
                capturing: capturing.as_deref() == Some(hotkey.id.as_str()),
                disabled: !enabled,
            };
            wanted.push((hotkey.id.clone(), Bound::Overlay, look));
        }
        let game_name = loader_game.map(|id| game(id).name);
        for row in loader.iter().filter(|_| config.is_some()) {
            let description = Some(match game_name {
                Some(name) => tv(
                    "settings.overlay.loaderKeyDescription",
                    &[("description", Arg::Text(row.description.clone())), ("game", Arg::Text(name.to_string()))],
                ),
                None => tv(
                    "settings.overlay.loaderKeyDescriptionActiveGame",
                    &[("description", Arg::Text(row.description.clone()))],
                ),
            });
            let look = ShortcutLook {
                title: row.label.clone(),
                description,
                accelerator: row.accelerator.clone().unwrap_or_default(),
                default: row.default_accelerator.clone().unwrap_or_default(),
                capturing: capturing.as_deref() == Some(row.id.as_str()),
                disabled: !enabled,
            };
            wanted.push((row.id.clone(), Bound::Loader, look));
        }
        let same = wanted
            .iter()
            .map(|(id, bound, _)| (id, bound))
            .eq(self.shortcut_rows.iter().map(|row| (&row.id, &row.bound)));
        if !same {
            for row in self.shortcut_rows.drain(..) {
                row.remove(cx);
            }
            for (id, bound, _) in &wanted {
                self.shortcut_rows.push(ShortcutRow::plant(cx, self.shortcuts.body.node, id, *bound));
            }
        }
        for (row, (_, _, look)) in self.shortcut_rows.iter_mut().zip(wanted) {
            row.dress(cx, look);
        }
    }

    // Draws the captures folder row with its buttons and the card shown when the config could not be read.
    fn dress_files(&mut self, cx: &mut Cx<'_>, config: Option<&OverlayConfig>) {
        let button = |id: &'static str, key: &str| Control::Button {
            id,
            props: ButtonProps { label: t(key), ..ButtonProps::default() },
            tip: None,
        };
        let folder = config.map(|config| {
            let props = CardProps {
                title: t("settings.overlay.capturesFolder"),
                description: Some(config.capture_folder.clone()),
                icon: Some(Icon { shape: FOLDER_OPEN, size: 18.0, spin: false }),
                ..CardProps::default()
            };
            let reset = (!config.capture_folder_is_default).then(|| button("reset", "common.reset"));
            let controls =
                [Some(button("open", "common.open")), reset, Some(button("change", "settings.overlay.change"))];
            (props, controls.into_iter().flatten().collect())
        });
        self.folder.set(cx, folder);
        let failed = cx.ui.slot::<Reads>().failed.then(|| {
            let props = CardProps {
                title: t("settings.overlay.readFailedTitle"),
                description: Some(t("settings.overlay.readFailedDescription")),
                icon: Some(Icon { shape: INFO, size: 18.0, spin: false }),
                ..CardProps::default()
            };
            (props, Vec::new())
        });
        self.failed.set(cx, failed);
    }

    // Handles shortcut capture, rows, the info tip, track toggles and the captures folder buttons.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        if self.capture_event(cx, event) {
            return true;
        }
        let mut took = false;
        if let Some(master) = self.master.as_mut() {
            took |= master.row.event(cx, event);
            if let Some((hint, button, icon)) = master.info.as_mut() {
                took |= hint.event(cx, event);
                if let Event::Hover { node, on } = event {
                    if node == button {
                        if let Some(scene) = cx.scene() {
                            ink_to(scene, *icon, INFO_INK, *on);
                        }
                    }
                }
            }
            if master.closes.event(cx, event) == Some(Picked::Pressed("minimize")) {
                settings_store::set(cx, "launchAction", "minimize");
                return true;
            }
        }
        for row in self.shot_rows.iter_mut().map(|(_, row)| row).chain(self.rec_rows.iter_mut()) {
            took |= row.event(cx, event);
        }
        if let Some(out) = self.shortcut_event(cx, event) {
            return out;
        }
        if let Some(tracks) = self.tracks.as_mut() {
            let mut toggled = None;
            for pill in &mut tracks.pills {
                took |= pill.hint.event(cx, event);
                if let Event::Hover { node, on } = event {
                    if *node == pill.node {
                        pill.hovered = *on;
                        if let Some(scene) = cx.scene() {
                            pill.shade(scene);
                        }
                    }
                }
                let available = pill.drawn.as_ref().is_some_and(|drawn| drawn.1);
                if available && activated(cx, pill.node, event) {
                    toggled = Some(pill.id.clone());
                }
            }
            if let Some(id) = toggled {
                toggle_track(cx, &id);
                return true;
            }
        }
        match self.folder.event(cx, event) {
            Some(Picked::Pressed("open")) => open_capture_folder(cx),
            Some(Picked::Pressed("reset")) => reset_capture_folder(cx, |cx, _, _| load(cx)),
            Some(Picked::Pressed(_)) => choose_capture_folder(cx, |cx, _, picked| {
                if let Some(picked) = picked {
                    load(cx);
                    push(cx.stores, NotifType::Success, t("settings.overlay.capturesFolderChanged"), picked);
                }
            }),
            _ => return took,
        }
        true
    }

    // Starts or stops listening on a pressed shortcut, or resets one, returning nothing otherwise.
    fn shortcut_event(&mut self, cx: &mut Cx<'_>, event: &Event) -> Option<bool> {
        let mut picked = None;
        let mut reset = None;
        for row in &mut self.shortcut_rows {
            let disabled = row.look.as_ref().is_none_or(|look| look.disabled);
            if !disabled && activated(cx, row.button, event) {
                picked = Some(row.id.clone());
            }
            if row.reset.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
                let default = row.look.as_ref().map(|look| look.default.clone()).unwrap_or_default();
                reset = Some((row.id.clone(), row.bound, default));
            }
        }
        if let Some(id) = picked {
            if self.capture.capturing() == Some(id.as_str()) {
                self.capture.end(cx);
            } else {
                self.hinted = false;
                self.capture.start(cx, &id);
            }
            self.update(cx, Changed::NONE);
            return Some(true);
        }
        if let Some((id, bound, default)) = reset {
            apply(cx, &id, bound, &default);
            return Some(true);
        }
        None
    }

    // Takes every key while a shortcut is listening and stops listening when focus moves elsewhere.
    fn capture_event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let Some(capturing) = self.capture.capturing().map(str::to_string) else {
            return false;
        };
        let Some(row) = self.shortcut_rows.iter().find(|row| row.id == capturing) else {
            self.capture.end(cx);
            return false;
        };
        let (button, bound) = (row.button, row.bound);
        match event {
            Event::Key(key) => {
                if key.down {
                    self.keyed(cx, key, &capturing, bound);
                }
                true
            }
            Event::Focus { node, .. } if *node != Some(button) => {
                self.capture.end(cx);
                self.update(cx, Changed::NONE);
                false
            }
            _ => false,
        }
    }

    // Feeds a key to the shortcut capture, warning once about keys that cannot be used, and saves the result.
    fn keyed(&mut self, cx: &mut Cx<'_>, key: &Key, id: &str, bound: Bound) {
        let hint = (key.vk != VK_ESCAPE && accelerator_of(key).is_none()).then(|| capture_hint(key)).flatten();
        if let Some(hint) = hint.filter(|_| !self.hinted) {
            self.hinted = true;
            let notice = Notice::new(NotifType::Warning, t("settings.overlay.pickDifferent"), hint);
            cx.stores.notifications.toast(notice, now_ms());
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
        }
        let accelerator = self.capture.key(cx, key);
        if self.capture.capturing().is_none() {
            self.update(cx, Changed::NONE);
        }
        if let Some(accelerator) = accelerator {
            apply(cx, id, bound, &accelerator);
        }
    }

    // Stops any capture and removes the tab and its tooltips.
    pub fn remove(self, cx: &mut Cx<'_>) {
        self.capture.remove(cx);
        if let Some((hint, ..)) = self.master.and_then(|master| master.info) {
            hint.remove(cx);
        }
        for pill in self.tracks.into_iter().flat_map(|tracks| tracks.pills) {
            pill.hint.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Saving ------------
// A new overlay shortcut is saved and read back, with a notice when it saved with a catch; a loader shortcut is
// written to the loader's file for its game. A track is toggled at once and read back if saving fails.

// Saves an overlay or loader shortcut and reads the config back, with a notice on a warning or failure.
fn apply(cx: &mut Cx<'_>, id: &str, bound: Bound, accelerator: &str) {
    match bound {
        Bound::Overlay => set_overlay_hotkey(cx, id, accelerator, false, |cx, _, saved| {
            if let Some(warning) = saved.warning.filter(|warning| !warning.is_empty()) {
                push(cx.stores, NotifType::Warning, t("settings.overlay.savedWithCatch"), warning);
            }
            if saved.ok {
                load(cx);
            }
        }),
        Bound::Loader => {
            let game = cx.ui.slot::<Reads>().loader_game.map(|id| id.as_str());
            set_loader_setting(cx, game, id, accelerator, true, |cx, _, saved| {
                if saved.ok {
                    return load(cx);
                }
                let text = saved.error.unwrap_or_else(|| t("settings.overlay.loaderRejected"));
                push(cx.stores, NotifType::Error, t("settings.overlay.notSaved"), text);
            });
        }
    }
}

// Toggles an audio track at once and saves the list, reading the config back if saving fails.
fn toggle_track(cx: &mut Cx<'_>, id: &str) {
    let Some(mut latest) = cx.stores.overlay.config.clone() else {
        return;
    };
    let next = toggled_audio_tracks(&latest.selected_audio_tracks, id);
    let joined = next.join(",");
    latest.selected_audio_tracks = next;
    overlay_store::set_config(cx.stores, Some(latest));
    set_setting(cx, "overlayAudioTracks", &joined, |cx, _, saved| {
        if !saved {
            load(cx);
        }
    });
}

// ------------ Tests ------------
// Which setting changes read the config again, the screenshot rows JPEG adds, and the icon each track wears.

#[cfg(test)]
mod tests;
