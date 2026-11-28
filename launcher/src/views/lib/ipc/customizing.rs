// ------------ Customization and Library ------------
// Wallpapers, game icons, graphics API, quality and voice packs, the list of games shown in the sidebar, and the
// official wallpapers fetched from the server.

use std::collections::HashMap;

use serde_json::{json, Map, Value};

use super::super::rpc::{self, Reply};
use crate::views::app::{Cx, Screens};
use crate::views::data::games::{game, is_game_color, GameId, GraphicsApi, ResourceQuality};
use super::{get_config_values, rec, set_config_value, str_or_null, strings, truthy, vocab, Choice};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaType {
    #[default]
    Default,
    Custom,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaSlice {
    pub kind: MediaType,
    pub path: Option<String>,
}

impl MediaSlice {
    // Writes the wallpaper or icon choice in the shape the backend saves.
    pub(super) fn wire(&self) -> Value {
        let kind = if self.kind == MediaType::Custom { "custom" } else { "default" };
        json!({ "type": kind, "path": self.path })
    }
}

// Reads a saved wallpaper or icon choice, treating anything but custom as the default.
pub fn norm_slice(v: &Value) -> MediaSlice {
    let custom = v.get("type").and_then(Value::as_str) == Some("custom");
    MediaSlice {
        kind: if custom { MediaType::Custom } else { MediaType::Default },
        path: v.get("path").and_then(Value::as_str).map(str::to_string),
    }
}

// Returns the graphics API the game uses when the player has not chosen one.
pub fn default_graphics_api(id: GameId) -> GraphicsApi {
    game(id).graphics_api_default
}

pub const DEFAULT_RESOURCE_QUALITY: ResourceQuality = ResourceQuality::Hd;

pub static RESOURCE_QUALITY_OPTIONS: [Choice<ResourceQuality>; 3] = [
    Choice { value: ResourceQuality::Sd, label_key: "ipc.quality.sd" },
    Choice { value: ResourceQuality::Hd, label_key: "ipc.quality.hd" },
    Choice { value: ResourceQuality::Uhd, label_key: "ipc.quality.uhd" },
];

// Reads a resource quality from its word, or none when it is not one.
fn quality(v: &Value) -> Option<ResourceQuality> {
    v.as_str().and_then(|q| q.parse().ok())
}

// Reads a list of resource qualities, skipping unknown words.
fn qualities(v: Option<&Value>) -> Vec<ResourceQuality> {
    v.and_then(Value::as_array).map(|list| list.iter().filter_map(quality).collect()).unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QualitySize {
    pub download_bytes: f64,
    pub install_bytes: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResourceQualityInfo {
    pub installed: Vec<ResourceQuality>,
    pub sizes: Option<HashMap<ResourceQuality, QualitySize>>,
    pub steam_quality: Option<ResourceQuality>,
}

// Reads the game's installed qualities, their sizes and the Steam copy's quality, empty on failure.
pub fn resource_quality(raw: Option<&Value>) -> ResourceQualityInfo {
    let Some(raw) = raw else {
        return ResourceQualityInfo::default();
    };
    let mut sizes = HashMap::new();
    for (key, size) in raw.get("sizes").and_then(Value::as_object).into_iter().flatten() {
        let bytes = |name: &str| size.get(name).and_then(Value::as_f64);
        if let (Ok(q), Some(install_bytes), Some(download_bytes)) =
            (key.parse(), bytes("installBytes"), bytes("downloadBytes"))
        {
            sizes.insert(q, QualitySize { download_bytes, install_bytes });
        }
    }
    ResourceQualityInfo {
        installed: qualities(raw.get("installed")),
        sizes: (!sizes.is_empty()).then_some(sizes),
        steam_quality: raw.get("steamQuality").and_then(quality),
    }
}

// Reads the game's resource quality info, with download and install sizes when asked.
pub fn get_resource_quality(
    cx: &mut Cx<'_>,
    id: GameId,
    with_sizes: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, ResourceQualityInfo) + 'static,
) {
    rpc::read(cx, "get-resource-quality", vec![json!(id.as_str()), json!(with_sizes)], move |cx, screens, reply| {
        then(cx, screens, resource_quality(reply.as_ref().map(Reply::value)));
    });
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct QualityFiles {
    pub present: f64,
    pub total: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QualityCheck {
    pub selected: ResourceQuality,
    pub launch_with: ResourceQuality,
    pub on_disk: Vec<ResourceQuality>,
    pub files: HashMap<ResourceQuality, QualityFiles>,
}

// Reads a quality check into the chosen and launch qualities and file counts, or its error.
pub fn quality_check(reply: &Reply) -> Result<QualityCheck, String> {
    let raw = reply.value();
    let picked = |name: &str| raw.get(name).and_then(quality);
    let (Some(selected), Some(launch_with), false) = (picked("selected"), picked("launchWith"), reply.failed()) else {
        return Err(reply.error_or("common.genericError"));
    };
    let mut files = HashMap::new();
    for (key, f) in raw.get("files").and_then(Value::as_object).into_iter().flatten() {
        let count = |name: &str| f.get(name).and_then(Value::as_f64);
        if let (Ok(q), Some(present), Some(total)) = (key.parse(), count("present"), count("total")) {
            files.insert(q, QualityFiles { present, total });
        }
    }
    Ok(QualityCheck { selected, launch_with, on_disk: qualities(raw.get("onDisk")), files })
}

// Checks which resource qualities of the game are on disk and hands the result to the caller.
pub fn check_resource_quality(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<QualityCheck, String>) + 'static,
) {
    rpc::call(cx, "check-resource-quality", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, quality_check(&reply));
    });
}

vocab!(VoicePackLanguage {
    #[default]
    EnUs = "en-us",
    JaJp = "ja-jp",
    KoKr = "ko-kr",
    ZhCn = "zh-cn",
});

pub const DEFAULT_VOICE_PACK: VoicePackLanguage = VoicePackLanguage::EnUs;

pub static VOICE_PACK_OPTIONS: [Choice<VoicePackLanguage>; 4] = [
    Choice { value: VoicePackLanguage::EnUs, label_key: "ipc.voicePack.en" },
    Choice { value: VoicePackLanguage::JaJp, label_key: "ipc.voicePack.ja" },
    Choice { value: VoicePackLanguage::KoKr, label_key: "ipc.voicePack.ko" },
    Choice { value: VoicePackLanguage::ZhCn, label_key: "ipc.voicePack.zh" },
];

// Reads the voice pack languages applied to the game, or none when the reply lists none.
pub fn applied_voice_packs(raw: Option<&Value>) -> Option<Vec<String>> {
    raw?.get("languages").filter(|languages| languages.is_array()).map(strings)
}

// Reads the voice pack languages applied to the game and hands them to the caller.
pub fn get_applied_voice_packs(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<String>>) + 'static,
) {
    rpc::read(cx, "get-applied-voice-packs", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, applied_voice_packs(reply.as_ref().map(Reply::value)));
    });
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Customization {
    pub wallpaper: HashMap<GameId, MediaSlice>,
    pub game_icons: HashMap<GameId, MediaSlice>,
    pub graphics_api: HashMap<GameId, GraphicsApi>,
    pub resource_quality: HashMap<GameId, ResourceQuality>,
    pub voice_pack: HashMap<GameId, VoicePackLanguage>,
    pub playtime_color: HashMap<GameId, String>,
}

// Lists the config keys of wallpapers, game icons and every game's customization fields.
pub fn customization_keys() -> Vec<String> {
    let mut keys = vec!["wallpaper".to_string(), "gameIcons".to_string()];
    for id in GameId::ALL {
        for field in ["graphicsApi", "resourceQuality", "voicePackLanguage", "playtimeColor"] {
            keys.push(format!("games.{}.{field}", id.as_str()));
        }
    }
    keys
}

// Reads a map of per-game wallpaper or icon choices, skipping unknown game ids.
fn slices(raw: Option<&Value>) -> HashMap<GameId, MediaSlice> {
    let entries = raw.and_then(rec).into_iter().flatten();
    entries.filter_map(|(key, v)| Some((key.parse().ok()?, norm_slice(v)))).collect()
}

// Reads wallpapers, icons, graphics API, quality, voice pack and playtime color from config.
pub fn customization(cfg: &Map<String, Value>) -> Customization {
    let mut out = Customization {
        wallpaper: slices(cfg.get("wallpaper")),
        game_icons: slices(cfg.get("gameIcons")),
        ..Customization::default()
    };
    for id in GameId::ALL {
        let field = |name: &str| cfg.get(&format!("games.{}.{name}", id.as_str())).and_then(Value::as_str);
        if let Some(api) = field("graphicsApi").and_then(|api| api.parse().ok()) {
            out.graphics_api.insert(id, api);
        }
        if let Some(q) = field("resourceQuality").and_then(|q| q.parse().ok()) {
            out.resource_quality.insert(id, q);
        }
        if let Some(color) = field("playtimeColor").filter(|color| is_game_color(Some(color))) {
            out.playtime_color.insert(id, color.trim().to_lowercase());
        }
        if let Some(language) = field("voicePackLanguage").and_then(|language| language.parse().ok()) {
            out.voice_pack.insert(id, language);
        }
    }
    out
}

// Reads the whole customization from config, handing the caller none when the read fails.
pub fn get_customization(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Customization>) + 'static,
) {
    get_config_values(cx, customization_keys(), move |cx, screens, cfg| {
        then(cx, screens, cfg.map(|cfg| customization(&cfg)));
    });
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LibraryConfig {
    pub visible: Vec<GameId>,
    pub setup_complete: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LibraryRead {
    Failed,
    Empty,
    Saved(LibraryConfig),
}

#[derive(Default)]
struct SavedSetup(Option<bool>);

// Reads the saved library into its visible games and setup flag, telling failed from never saved.
pub fn library(reply: Option<&Reply>) -> LibraryRead {
    let Some(reply) = reply else {
        return LibraryRead::Failed;
    };
    let library = reply.value().get("value").filter(|library| truthy(library));
    let Some(library) = library else {
        return LibraryRead::Empty;
    };
    let mut visible = Vec::new();
    for id in library.get("visible").and_then(Value::as_array).into_iter().flatten() {
        if let Some(id) = id.as_str().and_then(|id| id.parse::<GameId>().ok()).filter(|id| !visible.contains(id)) {
            visible.push(id);
        }
    }
    let setup_complete = library.get("setupComplete") == Some(&Value::Bool(true));
    LibraryRead::Saved(LibraryConfig { visible, setup_complete })
}

// Reads the saved library and remembers its setup flag so a save can skip writing it again.
pub fn get_library(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, LibraryRead) + 'static) {
    rpc::read(cx, "get-config", vec![json!("library")], move |cx, screens, reply| {
        let read = library(reply.as_ref());
        match &read {
            LibraryRead::Saved(saved) => cx.ui.slot::<SavedSetup>().0 = Some(saved.setup_complete),
            LibraryRead::Empty => cx.ui.slot::<SavedSetup>().0 = None,
            LibraryRead::Failed => {}
        }
        then(cx, screens, read);
    });
}

// Saves the visible games and writes the setup flag only when it changed.
pub fn save_library(
    cx: &mut Cx<'_>,
    library: &LibraryConfig,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let visible: Vec<&str> = library.visible.iter().map(|id| id.as_str()).collect();
    let setup_complete = library.setup_complete;
    set_config_value(cx, "library.visible", json!(visible), move |cx, screens, shown| {
        if cx.ui.slot::<SavedSetup>().0 == Some(setup_complete) {
            return then(cx, screens, shown);
        }
        let args = vec![json!("library.setupComplete"), json!(setup_complete)];
        rpc::action(cx, Some("actions.failed.saveSetting"), "set-config", args, move |cx, screens, reply| {
            let saved = reply.ok();
            cx.ui.slot::<SavedSetup>().0 = saved.then_some(setup_complete);
            then(cx, screens, shown && saved);
        });
    });
}

// Returns the path the file picker gave, or none when it was cancelled.
fn picked_path(reply: Option<Reply>) -> Option<String> {
    reply.and_then(|reply| reply.get::<String>("path")).filter(|path| !path.is_empty())
}

// Opens the file picker for a wallpaper and hands the caller the chosen path or none.
pub fn select_wallpaper_file(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    rpc::read(cx, "select-wallpaper-file", vec![], move |cx, screens, reply| then(cx, screens, picked_path(reply)));
}

// Opens the file picker for a game icon and hands the caller the chosen path or none.
pub fn select_game_icon_file(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    rpc::read(cx, "select-game-icon-file", vec![], move |cx, screens, reply| then(cx, screens, picked_path(reply)));
}

// Builds the arguments that save one game's wallpaper or icon choice.
fn slice_args(id: GameId, slice: &MediaSlice) -> Vec<Value> {
    vec![json!({ "gameId": id.as_str(), "config": slice.wire() })]
}

// Saves the game's wallpaper choice and tells the caller whether it was saved.
pub fn save_wallpaper(
    cx: &mut Cx<'_>,
    id: GameId,
    slice: &MediaSlice,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let label = Some("actions.failed.saveWallpaper");
    rpc::action(cx, label, "save-wallpaper", slice_args(id, slice), move |cx, screens, r| then(cx, screens, r.ok()));
}

// Saves the game's icon choice and tells the caller whether it was saved.
pub fn save_game_icon(
    cx: &mut Cx<'_>,
    id: GameId,
    slice: &MediaSlice,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let label = Some("actions.failed.saveGameIcon");
    rpc::action(cx, label, "save-game-icon", slice_args(id, slice), move |cx, screens, r| then(cx, screens, r.ok()));
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RemoteMedia {
    pub wallpaper: Option<String>,
    pub still: Option<String>,
}

// Reads the server's official wallpapers per game, the moving one and its still.
pub fn remote_media(p: &Value) -> HashMap<GameId, RemoteMedia> {
    let media = |v: &Value| RemoteMedia { wallpaper: str_or_null(&v["wallpaper"]), still: str_or_null(&v["static"]) };
    let entries = p.get("media").and_then(rec).into_iter().flatten();
    entries.filter_map(|(key, v)| Some((key.parse().ok()?, media(v)))).collect()
}

// Reads the official wallpapers fetched from the server, or none when the read fails.
pub fn get_wallpaper_media(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, HashMap<GameId, RemoteMedia>) + 'static,
) {
    rpc::read(cx, "get-wallpaper-media", vec![], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| remote_media(reply.value())).unwrap_or_default());
    });
}
