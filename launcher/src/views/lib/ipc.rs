// ------------ Backend Bridge ------------
// Typed calls into the backend and readers that give their replies safe defaults: the app, settings and config,
// customization and library, network and window, and playtime. Games, mods, overlay and shaders have their own files.

use std::collections::HashMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use super::i18n::t;
use super::rpc::{self, Reply};
use crate::views::app::{Cx, Screens};
use crate::views::data::games::GameId;
use crate::views::store::notifications_store::{Notice, NotifType};
use crate::views::store::Changed;

mod customizing;
pub use customizing::{
    applied_voice_packs, check_resource_quality, default_graphics_api, get_applied_voice_packs, get_customization,
    get_library, get_resource_quality, get_wallpaper_media, library, remote_media, resource_quality, save_game_icon,
    save_library, save_wallpaper, select_game_icon_file, select_wallpaper_file, Customization, LibraryConfig,
    LibraryRead, MediaSlice, MediaType, QualityCheck, QualityFiles, QualitySize, RemoteMedia, ResourceQualityInfo,
    VoicePackLanguage, DEFAULT_RESOURCE_QUALITY, DEFAULT_VOICE_PACK, RESOURCE_QUALITY_OPTIONS, VOICE_PACK_OPTIONS,
};

// ------------ Normalisers ------------
// Readers for untrusted JSON (numbers, strings, objects, game ids, whole typed replies that fall back to their
// defaults, JavaScript's truthiness), the backend's word lists, and a choice labelled from the strings.

// Reads a finite number from the reply, or the fallback when it is missing or not a number.
pub fn num(v: &Value, fallback: f64) -> f64 {
    v.as_f64().filter(|n| n.is_finite()).unwrap_or(fallback)
}

// Reads a non-empty string from the reply, or none when it is empty or not a string.
pub fn str_or_null(v: &Value) -> Option<String> {
    v.as_str().filter(|s| !s.is_empty()).map(str::to_string)
}

// Reads a string from the reply, or an empty one when it is not a string.
pub fn string(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

// Returns the value as an object map, or none when it is not an object.
pub fn rec(v: &Value) -> Option<&Map<String, Value>> {
    v.as_object()
}

// Reads the payload's game id as text, giving an empty string when it is missing or null.
pub fn id_of(p: &Value) -> String {
    match p.get("gameId") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(id)) => id.clone(),
        Some(other) => other.to_string(),
    }
}

// Reads a whole typed reply, retrying without nulls, else falling back to its defaults.
pub fn parse<T: DeserializeOwned + Default>(v: &Value) -> T {
    if v.is_null() {
        return T::default();
    }
    T::deserialize(v).or_else(|_| T::deserialize(&without_nulls(v))).unwrap_or_else(|error| {
        log::warn!("[ipc] a {} reply did not fit its shape, so its defaults stand: {error}", std::any::type_name::<T>());
        T::default()
    })
}

// Returns a copy of the value with every null object field dropped, at any depth.
fn without_nulls(v: &Value) -> Value {
    match v {
        Value::Object(map) => map.iter().filter(|(_, item)| !item.is_null()).map(|(k, item)| (k.clone(), without_nulls(item))).collect(),
        Value::Array(list) => list.iter().map(without_nulls).collect(),
        other => other.clone(),
    }
}

// Reads a list as strings, writing non-string items out as JSON, or an empty list.
pub fn strings(v: &Value) -> Vec<String> {
    let text = |item: &Value| item.as_str().map_or_else(|| item.to_string(), str::to_string);
    v.as_array().map(|list| list.iter().map(text).collect()).unwrap_or_default()
}

// Tells whether the value counts as true the way JavaScript would judge it.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

macro_rules! vocab {
    ($name:ident { $($(#[$attr:meta])* $variant:ident = $wire:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$attr])* $variant),+
        }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            // Returns the word the backend uses for this choice.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $wire),+
                }
            }
        }

        impl std::str::FromStr for $name {
            type Err = ();

            // Reads a choice from the backend's word, refusing any word it does not know.
            fn from_str(value: &str) -> Result<$name, ()> {
                match value {
                    $($wire => Ok($name::$variant),)+
                    _ => Err(()),
                }
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            // Reads a choice from the reply, falling back to the default for an unknown or missing word.
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<$name, D::Error> {
                let value = serde_json::Value::deserialize(deserializer)?;
                Ok(value.as_str().and_then(|wire| wire.parse().ok()).unwrap_or_default())
            }
        }
    };
}

pub(crate) use vocab;

pub struct Choice<V: 'static> {
    pub value: V,
    label_key: &'static str,
}

impl<V> Choice<V> {
    // Returns the choice's label in the current language.
    pub fn label(&self) -> String {
        t(self.label_key)
    }
}

// ------------ App ------------
// The launcher's version and build channel, and an install that was started but not finished.

#[derive(Clone, Debug, PartialEq)]
pub struct PendingInstall {
    pub path: String,
    pub version_type: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BuildType {
    #[default]
    Stable,
    Beta,
}

// Returns the translated name of the stable or beta build channel.
pub fn channel_label(build: BuildType) -> String {
    match build {
        BuildType::Stable => t("ipc.channel.stable"),
        BuildType::Beta => t("ipc.channel.beta"),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppInfo {
    pub version: String,
    pub build_type: BuildType,
}

// Builds the app info from the version and build replies, using 0.0.0 when the version is missing.
fn app_info_of(version: Option<&Reply>, build: &Reply) -> AppInfo {
    let version = version.and_then(|reply| reply.value().get("version")).and_then(Value::as_str).unwrap_or_default();
    let beta = build.value().get("buildType").and_then(Value::as_str) == Some("beta");
    AppInfo {
        version: if version.is_empty() { "0.0.0".to_string() } else { version.to_string() },
        build_type: if beta { BuildType::Beta } else { BuildType::Stable },
    }
}

// Reads the launcher's version and build channel and hands them to the caller.
pub fn app_info(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, AppInfo) + 'static) {
    rpc::read(cx, "get-app-version", vec![], move |cx, _, version| {
        rpc::call(cx, "get-build-info", vec![], move |cx, screens, build| {
            then(cx, screens, app_info_of(version.as_ref(), &build));
        });
    });
}

// ------------ Settings and Config ------------
// Reading and saving launcher settings and config keys, a game's update and launch preferences, a custom launcher,
// the FPS unlock, and Steam installs.

#[derive(Clone, Debug, PartialEq)]
pub struct ConfigNotice {
    pub kind: NotifType,
    pub title: String,
    pub text: String,
    pub save_blocked: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SettingsReply {
    pub settings: HashMap<String, String>,
    pub config_notice: Option<ConfigNotice>,
}

// Reads the settings reply into string settings and an optional config notice, empty when it failed.
pub fn settings_reply(reply: Option<&Reply>) -> SettingsReply {
    let Some(value) = reply.map(Reply::value) else {
        return SettingsReply::default();
    };
    let settings = value
        .get("settings")
        .and_then(Value::as_object)
        .map(|map| map.iter().filter_map(|(key, v)| v.as_str().map(|v| (key.clone(), v.to_string()))).collect());
    SettingsReply { settings: settings.unwrap_or_default(), config_notice: config_notice(value.get("configNotice")) }
}

// Reads the config notice the backend attached, or none when it lacks a title or text.
fn config_notice(raw: Option<&Value>) -> Option<ConfigNotice> {
    let raw = raw?;
    let (title, text) = (raw.get("title")?.as_str()?, raw.get("text")?.as_str()?);
    let warning = raw.get("type").and_then(Value::as_str) == Some("warning");
    Some(ConfigNotice {
        kind: if warning { NotifType::Warning } else { NotifType::Info },
        title: title.to_string(),
        text: text.to_string(),
        save_blocked: raw.get("saveBlocked") == Some(&Value::Bool(true)),
    })
}

// Reads the launcher settings and any config notice and hands them to the caller.
pub fn get_settings(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, SettingsReply) + 'static) {
    rpc::read(cx, "get-settings", vec![], move |cx, screens, reply| then(cx, screens, settings_reply(reply.as_ref())));
}

// Saves one launcher setting and shows any warning the backend sends back as a notification.
pub fn set_setting(
    cx: &mut Cx<'_>,
    key: &str,
    value: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = vec![json!(key), json!(value)];
    rpc::action(cx, Some("actions.failed.saveSettings"), "set-setting", args, move |cx, screens, reply| {
        if let Some(warning) = reply.get::<String>("warning").filter(|warning| !warning.is_empty()) {
            let title = reply.get::<String>("warningTitle").unwrap_or_else(|| t("ipc.settingSaved"));
            cx.stores.notifications.push(Notice::new(NotifType::Warning, title, warning), super::hooks::now_ms());
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
        }
        then(cx, screens, reply.ok());
    });
}

// Saves one config key and tells the caller whether it was saved, reporting a failure.
pub fn set_config_value(
    cx: &mut Cx<'_>,
    key: &str,
    value: Value,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = vec![json!(key), value];
    rpc::action(cx, Some("actions.failed.saveSetting"), "set-config", args, move |cx, screens, reply| {
        then(cx, screens, reply.ok());
    });
}

// Reads one config key, handing the caller none when the read fails.
pub fn get_config_value(
    cx: &mut Cx<'_>,
    key: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Value>) + 'static,
) {
    rpc::read(cx, "get-config", vec![json!(key)], move |cx, screens, reply| {
        then(cx, screens, reply.and_then(|reply| reply.into_value().get("value").cloned()));
    });
}

// Reads several config keys at once, handing the caller none when the read fails.
pub fn get_config_values(
    cx: &mut Cx<'_>,
    keys: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Map<String, Value>>) + 'static,
) {
    rpc::read(cx, "get-config", vec![json!(keys)], move |cx, screens, reply| {
        then(cx, screens, reply.as_ref().and_then(config_values));
    });
}

// Returns the values map of a config reply, or none when it has none.
pub fn config_values(reply: &Reply) -> Option<Map<String, Value>> {
    reply.value().get("values").and_then(Value::as_object).cloned()
}

vocab!(UpdateSchedule {
    Off = "off",
    #[default]
    Daily = "daily",
    Weekly = "weekly",
});

#[derive(Clone, Debug, PartialEq)]
pub struct GameUpdatePrefs {
    pub auto_update: bool,
    pub auto_update_on_startup: bool,
    pub auto_update_schedule: UpdateSchedule,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GameConfig {
    pub prefs: GameUpdatePrefs,
    pub launch_args: String,
    pub custom_launcher: String,
    pub launch_via_steam: bool,
}

const GAME_CONFIG_KEYS: [&str; 6] =
    ["autoUpdate", "autoUpdateOnStartup", "autoUpdateSchedule", "launchArgs", "customLauncher", "launchViaSteam"];

// Lists the config keys that hold the game's update and launch preferences.
pub fn game_config_keys(id: GameId) -> Vec<String> {
    GAME_CONFIG_KEYS.iter().map(|field| format!("games.{}.{field}", id.as_str())).collect()
}

// Reads the game's update and launch preferences from config values, treating missing flags as on.
pub fn game_config(id: GameId, values: &Map<String, Value>) -> GameConfig {
    let field = |name: &str| values.get(&format!("games.{}.{name}", id.as_str())).unwrap_or(&Value::Null);
    let not_false = |name: &str| field(name) != &Value::Bool(false);
    let schedule = field("autoUpdateSchedule").as_str().and_then(|s| s.parse().ok()).unwrap_or_default();
    GameConfig {
        prefs: GameUpdatePrefs {
            auto_update: not_false("autoUpdate"),
            auto_update_on_startup: not_false("autoUpdateOnStartup"),
            auto_update_schedule: schedule,
        },
        launch_args: string(field("launchArgs")),
        custom_launcher: string(field("customLauncher")),
        launch_via_steam: not_false("launchViaSteam"),
    }
}

// Reads the game's update and launch preferences, handing the caller none when the read fails.
pub fn get_game_config(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<GameConfig>) + 'static,
) {
    get_config_values(cx, game_config_keys(id), move |cx, screens, values| {
        then(cx, screens, values.map(|values| game_config(id, &values)));
    });
}

// Reads the game's custom launcher path, or an empty string when none is set.
pub fn get_custom_launcher(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, String) + 'static,
) {
    let key = format!("games.{}.customLauncher", id.as_str());
    get_config_value(cx, &key, move |cx, screens, value| then(cx, screens, string(&value.unwrap_or_default())));
}

// Picks a new custom launcher for the game or clears it, handing the caller the saved path.
pub fn set_custom_launcher(
    cx: &mut Cx<'_>,
    id: GameId,
    pick: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let args = vec![json!(id.as_str()), if pick { json!("pick") } else { Value::Null }];
    rpc::action(cx, Some("actions.failed.changeCustomLauncher"), "set-custom-launcher", args, move |cx, screens, r| {
        then(cx, screens, r.succeeded().and_then(|r| r.get("path")));
    });
}

vocab!(FpsUnlockState {
    #[default]
    Idle = "idle",
    Launching = "launching",
    Attaching = "attaching",
    Locating = "locating",
    Ready = "ready",
    Failed = "failed",
});

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct FpsSession {
    pub state: FpsUnlockState,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct FpsUnlock {
    pub supported: bool,
    pub enabled: bool,
    pub target_fps: f64,
    pub power_save: bool,
    pub background_fps: f64,
    pub session: FpsSession,
    pub applies_next_launch: bool,
}

impl Default for FpsUnlock {
    // Returns the FPS unlock settings a game starts with: off, 120 fps and 30 fps in the background.
    fn default() -> FpsUnlock {
        FpsUnlock {
            supported: false,
            enabled: false,
            target_fps: 120.0,
            power_save: false,
            background_fps: 30.0,
            session: FpsSession::default(),
            applies_next_launch: false,
        }
    }
}

// Reads the game's FPS unlock settings and session, falling back to the defaults on failure.
pub fn get_fps_unlock(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens, FpsUnlock) + 'static) {
    rpc::read(cx, "get-fps-unlock", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, reply.map_or_else(FpsUnlock::default, |reply| parse(reply.value())));
    });
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FpsUnlockPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_fps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub power_save: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background_fps: Option<f64>,
}

// Saves changes to the game's FPS unlock and tells the caller whether they apply at next launch.
pub fn set_fps_unlock(
    cx: &mut Cx<'_>,
    id: GameId,
    patch: &FpsUnlockPatch,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<bool>) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(patch)];
    rpc::action(cx, Some("actions.failed.saveFpsUnlock"), "set-fps-unlock", args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().map(|reply| reply.get::<bool>("appliesNextLaunch") == Some(true)));
    });
}

#[derive(Clone, Debug, PartialEq)]
pub struct FpsUnlockStatus {
    pub game_id: String,
    pub state: FpsUnlockState,
    pub error: Option<String>,
}

// Reads an FPS unlock status event into the game id, its state and any error.
pub fn fps_unlock_status(p: &Value) -> FpsUnlockStatus {
    FpsUnlockStatus {
        game_id: id_of(p),
        state: p.get("state").map(parse).unwrap_or_default(),
        error: p.get("error").and_then(Value::as_str).map(str::to_string),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SteamInstall {
    pub is_steam_install: bool,
    pub steam_found: bool,
    pub launch_via_steam: bool,
}

// Reads a Steam install check, taking no reply as a plain install that launches through Steam.
pub fn steam_install(detected: Option<&Value>, launch_via_steam: bool) -> SteamInstall {
    let Some(detected) = detected else {
        return SteamInstall { is_steam_install: false, steam_found: false, launch_via_steam: true };
    };
    let flag = |name: &str| detected.get(name).and_then(Value::as_bool) == Some(true);
    SteamInstall { is_steam_install: flag("isSteamInstall"), steam_found: flag("steamFound"), launch_via_steam }
}

// Checks whether the game is a Steam install, reading the launch-via-Steam choice when not given.
pub fn get_steam_install(
    cx: &mut Cx<'_>,
    id: GameId,
    launch_via_steam: Option<bool>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, SteamInstall) + 'static,
) {
    rpc::read(cx, "get-steam-install", vec![json!(id.as_str())], move |cx, screens, detected| {
        let detected = detected.map(Reply::into_value);
        match launch_via_steam {
            Some(via) => then(cx, screens, steam_install(detected.as_ref(), via)),
            None => {
                let key = format!("games.{}.launchViaSteam", id.as_str());
                get_config_value(cx, &key, move |cx, screens, via| {
                    let via = via != Some(Value::Bool(false));
                    then(cx, screens, steam_install(detected.as_ref(), via));
                });
            }
        }
    });
}

// ------------ Playtime ------------
// Playtime totals, sessions and daily minutes, and removing a session.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct PillStats {
    pub all_time_minutes: f64,
    pub sessions: f64,
    pub last_played: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GameStat {
    pub id: String,
    pub minutes: f64,
    pub sessions: f64,
    pub longest_session_minutes: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct SessionEntry {
    pub game_id: String,
    pub start: f64,
    pub minutes: f64,
    pub local: bool,
    pub end: Option<f64>,
    pub live: bool,
}

pub type DailyMap = HashMap<String, HashMap<String, f64>>;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct PlaytimeDashboard {
    pub games: Vec<GameStat>,
    pub daily: DailyMap,
    pub recent_sessions: Vec<SessionEntry>,
    pub sessions_truncated: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct PlaytimeData {
    pub pill: HashMap<String, PillStats>,
    pub dashboard: PlaytimeDashboard,
}

// Reads the playtime totals and dashboard, giving empty data when the dashboard is missing.
pub fn playtime(raw: Option<&Value>) -> PlaytimeData {
    match raw {
        Some(raw) if raw.get("dashboard").is_some_and(|dashboard| !dashboard.is_null()) => parse(raw),
        _ => PlaytimeData::default(),
    }
}

// Reads the playtime totals, sessions and daily minutes and hands them to the caller.
pub fn get_playtime(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, PlaytimeData) + 'static) {
    rpc::read(cx, "get-playtime-data", vec![], move |cx, screens, reply| {
        then(cx, screens, playtime(reply.as_ref().map(Reply::value)));
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct OlderSessions {
    pub sessions: Vec<SessionEntry>,
    pub has_more: bool,
}

// Loads the sessions played before a given time, handing the caller none when it fails.
pub fn get_older_sessions(
    cx: &mut Cx<'_>,
    before: f64,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<OlderSessions>) + 'static,
) {
    let label = Some("actions.failed.loadEarlierSessions");
    rpc::action(cx, label, "get-playtime-sessions", vec![json!(before)], move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().map(|reply| parse(reply.value())));
    });
}

// Removes one playtime session of a game and tells the caller whether it was removed.
pub fn delete_playtime_session(
    cx: &mut Cx<'_>,
    game_id: &str,
    start: f64,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = vec![json!(game_id), json!(start)];
    rpc::action(cx, Some("actions.failed.removeSession"), "playtime-delete-session", args, move |cx, screens, r| {
        then(cx, screens, r.ok());
    });
}

// ------------ Network and Window ------------
// Online status, the window's own buttons, maximize and power saving, opening a link, and the events that say a game
// finished installing or was found on disk.

// Reads whether the network is online from a reply, or none when it failed.
fn online(reply: Option<Reply>) -> Option<bool> {
    reply.and_then(|reply| reply.value().get("isOnline").and_then(Value::as_bool))
}

// Reads whether the launcher is online and hands the answer to the caller.
pub fn get_network_status(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<bool>) + 'static) {
    rpc::read(cx, "get-network-status", vec![], move |cx, screens, reply| then(cx, screens, online(reply)));
}

// Asks the backend to check the network again and hands the caller the new answer.
pub fn network_recheck(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<bool>) + 'static) {
    rpc::read(cx, "network-recheck", vec![], move |cx, screens, reply| then(cx, screens, online(reply)));
}

// Reads a network change event, counting anything but an explicit offline as online.
pub fn network_status_changed(p: &Value) -> bool {
    p.get("isOnline") != Some(&Value::Bool(false))
}

// Reads an install finished event into the game id and its version, if given.
pub fn installation_complete(p: &Value) -> (String, Option<String>) {
    (string(&p["gameId"]), p.get("version").and_then(Value::as_str).map(str::to_string))
}

// Reads the ids of games just found on disk.
pub fn games_detected(p: &Value) -> Vec<String> {
    p.get("gameIds").map(strings).unwrap_or_default()
}

// Reads a power saving event, counting anything but an explicit false as on.
pub fn renderer_power_save(p: &Value) -> bool {
    p != &Value::Bool(false)
}

// Reads whether the window is now covered, counting only an explicit true.
pub fn window_covered(p: &Value) -> bool {
    p == &Value::Bool(true)
}

// Reads whether the window is maximized from a window state.
pub fn window_maximized_changed(p: &Value) -> bool {
    p.get("maximized").is_some_and(truthy)
}

// Reads a window state reply and hands it to the caller, empty when the read fails.
fn window_state(cx: &mut Cx<'_>, channel: &'static str, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Value) + 'static) {
    rpc::read(cx, channel, vec![], move |cx, screens, reply| {
        then(cx, screens, reply.map(Reply::into_value).unwrap_or_default());
    });
}

// Maximizes or restores the window and tells the caller whether it is now maximized.
pub fn toggle_maximize_window(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    window_state(cx, "toggle-maximize-window", move |cx, screens, state| {
        then(cx, screens, window_maximized_changed(&state))
    });
}

// Reads whether the window is maximized and hands the answer to the caller.
pub fn get_window_maximized(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    window_state(cx, "get-window-state", move |cx, screens, state| then(cx, screens, window_maximized_changed(&state)));
}

// Reads whether the renderer is saving power and hands the answer to the caller.
pub fn get_renderer_power_save(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    window_state(cx, "get-window-state", move |cx, screens, state| {
        then(cx, screens, state.get("powerSave") == Some(&Value::Bool(true)));
    });
}

// Sends a window command and only logs a failure.
fn window_call(cx: &mut Cx<'_>, channel: &'static str) {
    rpc::call(cx, channel, vec![], move |_, _, reply| {
        if reply.failed() {
            log::warn!("[window] {channel} failed: {}", reply.error().as_deref().unwrap_or("(no detail)"));
        }
    });
}

// Minimizes the launcher window.
pub fn minimize_window(cx: &mut Cx<'_>) {
    window_call(cx, "minimize-window");
}

// Closes the launcher window.
pub fn close_window(cx: &mut Cx<'_>) {
    window_call(cx, "close-window");
}

// Opens a link in the default browser, doing nothing for an empty one.
pub fn open_external(cx: &mut Cx<'_>, url: &str) {
    if url.is_empty() {
        return;
    }
    rpc::action(cx, Some("actions.failed.openLink"), "open-external-url", vec![json!(url)], |_, _, _| {});
}

// ------------ Tests ------------
// The readers' defaults for config, library, settings, customization, quality, playtime and window replies, the
// normalisers, and the word lists.

#[cfg(test)]
mod tests;
