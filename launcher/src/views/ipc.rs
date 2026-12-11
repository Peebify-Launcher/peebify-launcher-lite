// ------------ Backend Bridge ------------
// The calls into the backend: the low-level call, action and read, then typed calls and safe readers for the app,
// settings, customization, library and the launcher's update. Games, mods, overlay and shaders follow.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;

use chrono::DateTime;
use peebify_ui::thread::Ui;
use peebify_ui::window::WindowId;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::backend::system::host::App;
use crate::views::app::{self, Cx, Screens};
use crate::views::data::{game, is_game_color, GameId, GraphicsApi, ResourceQuality, REGIONS};
use crate::views::store::{job_key, Changed, Notice, NotifType, OnQueued, Stores, WatchId};
use crate::views::text::{now_ms, t};

// ------------ RPC Calls ------------
// The lowest level calls into the backend: `call` is the plain call, `action` also tells about a failure, `read` is a
// quiet read. Each reply comes back in a views turn for the window that asked, or is dropped if it has closed.

// ------------ Reply ------------
// One reply envelope: `{ success: true, ...fields }` or `{ success: false, error, cancelled? }`. A call the backend
// could not answer arrives as a failure with its message, or with no message when no handler took the channel.

#[derive(Clone, Debug, PartialEq)]
pub struct Reply(Value);

impl Reply {
    // Wraps a raw backend value as a reply.
    pub fn new(value: Value) -> Reply {
        Reply(value)
    }

    // Turns a call outcome into a reply, failing with its message or bare when no handler took it.
    fn from_outcome(channel: &str, outcome: Option<Result<Value, String>>) -> Reply {
        match outcome {
            Some(Ok(value)) => Reply(value),
            Some(Err(error)) => Reply(json!({ "success": false, "error": error })),
            None => {
                log::error!("[rpc] no backend handler took {channel}");
                Reply(json!({ "success": false }))
            }
        }
    }

    // Tells whether the reply says it succeeded.
    pub fn ok(&self) -> bool {
        self.0.get("success").and_then(Value::as_bool) == Some(true)
    }

    // Tells whether the reply says plainly that it failed.
    pub fn failed(&self) -> bool {
        self.0.get("success") == Some(&Value::Bool(false))
    }

    // Tells whether the reply says the action was cancelled.
    pub fn cancelled(&self) -> bool {
        self.0.get("cancelled").and_then(Value::as_bool) == Some(true)
    }

    // Returns the reply's error message, or none when it is missing or empty.
    pub fn error(&self) -> Option<String> {
        self.0.get("error").and_then(Value::as_str).filter(|error| !error.is_empty()).map(str::to_string)
    }

    // Reads one field of the reply as the wanted type, or none when it is missing or of another shape.
    pub fn get<T: DeserializeOwned>(&self, field: &str) -> Option<T> {
        self.0.get(field).and_then(|value| T::deserialize(value).ok())
    }

    // Returns the reply's raw value.
    pub fn value(&self) -> &Value {
        &self.0
    }

    // Gives up the reply's raw value.
    pub fn into_value(self) -> Value {
        self.0
    }

    // Returns the reply when it succeeded, or none otherwise.
    pub fn succeeded(self) -> Option<Reply> {
        self.ok().then_some(self)
    }

    // Returns the reply's error message, or the given fallback text when it has none.
    pub fn error_or(&self, err_key: &str) -> String {
        self.error().unwrap_or_else(|| t(err_key))
    }

    // Returns the reply when it succeeded, or else its error message or the fallback text.
    pub fn checked(self, err_key: &str) -> Result<Reply, String> {
        if self.ok() {
            Ok(self)
        } else {
            Err(self.error_or(err_key))
        }
    }

    // Tells whether a failure should be reported, which a cancelled one never is.
    fn tells(&self) -> bool {
        self.failed() && !self.cancelled()
    }

    // Passes the reply on for a quiet read unless it carries a success flag that is not true.
    fn readable(self) -> Option<Reply> {
        let refused = self.0.as_object().is_some_and(|reply| reply.contains_key("success")) && !self.ok();
        (!refused).then_some(self)
    }
}

// ------------ Failures ------------
// A failed action is logged; with a label it also shows an error notification, its text the backend's error or the
// generic one, folded with others of the same key.

// Logs a failed action and, when it has a label, shows an error notification for it.
pub fn surface_failure(
    stores: &mut Stores,
    label: Option<&str>,
    channel: &str,
    detail: Option<&str>,
    key: Option<String>,
) {
    log::warn!("[action] {}: {}", label.unwrap_or(channel), detail.unwrap_or("(no detail)"));
    let Some(label) = label else {
        return;
    };
    let text = detail.filter(|detail| !detail.is_empty()).map_or_else(|| t("common.genericError"), str::to_string);
    stores.notifications.push(Notice::new(NotifType::Error, t(label), text).key(key), now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// ------------ The Backend Handle ------------
// Set once when the views start; every call runs `dispatch` against it on the backend's task runtime.

static APP: OnceLock<App> = OnceLock::new();

// Keeps the backend handle every call runs against, keeping the first one if set twice.
pub(crate) fn set_app(app: &App) {
    if APP.set(app.clone()).is_err() {
        log::warn!("the views' backend handle was set a second time; the first one stays");
    }
}

// ------------ Calls ------------
// A call keeps its `then` on the UI thread under its id while the backend works, so `then` need not be Send. A
// snapshot run answers from its fixture instead, on the held clock.

type Then = Box<dyn FnOnce(&mut Cx<'_>, &mut Screens, Reply)>;

#[derive(Default)]
struct Pending {
    last: u64,
    waiting: HashMap<u64, (WindowId, Then)>,
}

// Sends a call to the backend and runs the caller's follow-up with its reply in the asking window.
pub fn call(
    cx: &mut Cx<'_>,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Reply) + 'static,
) {
    #[cfg(debug_assertions)]
    if let Some(answer) = super::snapshot::answer(channel, &args) {
        let pending = cx.ui.slot::<Pending>();
        pending.last += 1;
        let id = pending.last;
        pending.waiting.insert(id, (cx.window, Box::new(then)));
        if let Some(delay) = answer.delay {
            cx.ui.after(delay, move |ui| {
                arrive(ui, id, Reply::from_outcome(channel, answer.outcome));
                super::snapshot::follow(ui, answer.then);
            });
        }
        return;
    }
    let Some(app) = APP.get().cloned() else {
        log::warn!("[rpc] {channel} was called before the views started");
        cx.after(Duration::ZERO, move |cx, screens| then(cx, screens, Reply::from_outcome(channel, None)));
        return;
    };
    let pending = cx.ui.slot::<Pending>();
    pending.last += 1;
    let id = pending.last;
    pending.waiting.insert(id, (cx.window, Box::new(then)));
    crate::backend::system::host::spawn(async move {
        let started = std::time::Instant::now();
        let outcome = crate::backend::dispatch(&app, channel, &args).await;
        if let Some(result) = &outcome {
            crate::backend::system::logger::record_rpc(channel, started.elapsed(), result);
        }
        let reply = Reply::from_outcome(channel, outcome);
        crate::backend::system::host::post(move |ui| arrive(ui, id, reply));
    });
}

// Hands a reply to the follow-up waiting under its id, dropping it when that window has closed.
fn arrive(ui: &mut Ui, id: u64, reply: Reply) {
    let Some((window, then)) = ui.slot::<Pending>().waiting.remove(&id) else {
        return;
    };
    app::with(ui, window, move |cx, screens| then(cx, screens, reply));
}

// Sends a call and reports a failure that was not cancelled before running the follow-up.
pub fn action(
    cx: &mut Cx<'_>,
    label: Option<&'static str>,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Reply) + 'static,
) {
    call(cx, channel, args, move |cx, screens, reply| {
        if reply.tells() {
            surface_failure(cx.stores, label, channel, reply.error().as_deref(), None);
        }
        then(cx, screens, reply);
    });
}

// Sends a quiet read, logging a failure and passing none instead of a refused reply.
pub fn read(
    cx: &mut Cx<'_>,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Reply>) + 'static,
) {
    call(cx, channel, args, move |cx, screens, reply| {
        let readable = reply.clone().readable();
        if readable.is_none() && !reply.cancelled() {
            log::warn!("[read] {channel} failed: {}", reply.error().as_deref().unwrap_or("(no detail)"));
        }
        then(cx, screens, readable);
    });
}

// ------------ Typed Calls ------------
// Typed calls into the backend and readers that give their replies safe defaults: the app, settings and config,
// customization and library, network and window, and playtime. Games, mods, overlay and shaders have their own files.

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
    read(cx, "get-app-version", vec![], move |cx, _, version| {
        call(cx, "get-build-info", vec![], move |cx, screens, build| {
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
    read(cx, "get-settings", vec![], move |cx, screens, reply| then(cx, screens, settings_reply(reply.as_ref())));
}

// Saves one launcher setting and shows any warning the backend sends back as a notification.
pub fn set_setting(
    cx: &mut Cx<'_>,
    key: &str,
    value: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = vec![json!(key), json!(value)];
    action(cx, Some("actions.failed.saveSettings"), "set-setting", args, move |cx, screens, reply| {
        if let Some(warning) = reply.get::<String>("warning").filter(|warning| !warning.is_empty()) {
            let title = reply.get::<String>("warningTitle").unwrap_or_else(|| t("ipc.settingSaved"));
            cx.stores.notifications.push(Notice::new(NotifType::Warning, title, warning), super::text::now_ms());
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
    action(cx, Some("actions.failed.saveSetting"), "set-config", args, move |cx, screens, reply| {
        then(cx, screens, reply.ok());
    });
}

// Reads one config key, handing the caller none when the read fails.
pub fn get_config_value(
    cx: &mut Cx<'_>,
    key: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Value>) + 'static,
) {
    read(cx, "get-config", vec![json!(key)], move |cx, screens, reply| {
        then(cx, screens, reply.and_then(|reply| reply.into_value().get("value").cloned()));
    });
}

// Reads several config keys at once, handing the caller none when the read fails.
pub fn get_config_values(
    cx: &mut Cx<'_>,
    keys: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Map<String, Value>>) + 'static,
) {
    read(cx, "get-config", vec![json!(keys)], move |cx, screens, reply| {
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

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameUpdatePrefs {
    pub auto_update: bool,
    pub auto_update_on_startup: bool,
    pub auto_update_schedule: UpdateSchedule,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameConfig {
    pub prefs: GameUpdatePrefs,
    pub launch_args: String,
    pub custom_launcher: String,
    pub custom_launcher_args: String,
    pub launch_via_steam: bool,
    pub launch_env: String,
    pub before_launch: String,
    pub after_exit: String,
    pub high_priority: bool,
    pub resolution: String,
    pub borderless: bool,
    pub server_region: String,
    pub overlay: bool,
}

const GAME_CONFIG_KEYS: [&str; 15] = [
    "autoUpdate",
    "autoUpdateOnStartup",
    "autoUpdateSchedule",
    "launchArgs",
    "customLauncher",
    "customLauncherArgs",
    "launchViaSteam",
    "launchEnv",
    "beforeLaunch",
    "afterExit",
    "highPriority",
    "resolution",
    "borderless",
    "serverRegion",
    "overlay",
];

// Lists the config keys that hold the game's update and launch preferences.
pub fn game_config_keys(id: GameId) -> Vec<String> {
    GAME_CONFIG_KEYS.iter().map(|field| format!("games.{}.{field}", id.as_str())).collect()
}

// Reads the game's update and launch preferences from config values, treating missing flags as on.
pub fn game_config(id: GameId, values: &Map<String, Value>) -> GameConfig {
    let field = |name: &str| values.get(&format!("games.{}.{name}", id.as_str())).unwrap_or(&Value::Null);
    let not_false = |name: &str| field(name) != &Value::Bool(false);
    let on = |name: &str| field(name) == &Value::Bool(true) || field(name).as_str() == Some("true");
    let schedule = field("autoUpdateSchedule").as_str().and_then(|s| s.parse().ok()).unwrap_or_default();
    GameConfig {
        prefs: GameUpdatePrefs {
            auto_update: not_false("autoUpdate"),
            auto_update_on_startup: not_false("autoUpdateOnStartup"),
            auto_update_schedule: schedule,
        },
        launch_args: string(field("launchArgs")),
        custom_launcher: string(field("customLauncher")),
        custom_launcher_args: string(field("customLauncherArgs")),
        launch_via_steam: not_false("launchViaSteam"),
        launch_env: string(field("launchEnv")),
        before_launch: string(field("beforeLaunch")),
        after_exit: string(field("afterExit")),
        high_priority: on("highPriority"),
        resolution: string(field("resolution")),
        borderless: on("borderless"),
        server_region: string(field("serverRegion")),
        overlay: not_false("overlay"),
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
    action(cx, Some("actions.failed.changeCustomLauncher"), "set-custom-launcher", args, move |cx, screens, r| {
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
    pub fixed_fps: Option<f64>,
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
            fixed_fps: None,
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
    read(cx, "get-fps-unlock", vec![json!(id.as_str())], move |cx, screens, reply| {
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
    action(cx, Some("actions.failed.saveFpsUnlock"), "set-fps-unlock", args, move |cx, screens, reply| {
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
    read(cx, "get-steam-install", vec![json!(id.as_str())], move |cx, screens, detected| {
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
    read(cx, "get-playtime-data", vec![], move |cx, screens, reply| {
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
    action(cx, label, "get-playtime-sessions", vec![json!(before)], move |cx, screens, reply| {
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
    action(cx, Some("actions.failed.removeSession"), "playtime-delete-session", args, move |cx, screens, r| {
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
    read(cx, "get-network-status", vec![], move |cx, screens, reply| then(cx, screens, online(reply)));
}

// Asks the backend to check the network again and hands the caller the new answer.
pub fn network_recheck(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<bool>) + 'static) {
    read(cx, "network-recheck", vec![], move |cx, screens, reply| then(cx, screens, online(reply)));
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
    read(cx, channel, vec![], move |cx, screens, reply| {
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
    call(cx, channel, vec![], move |_, _, reply| {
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

// Tells the backend the quit prompt's answer: quit, keep running in the tray, or cancel.
pub fn answer_quit(cx: &mut Cx<'_>, answer: &'static str) {
    call(cx, "quit-prompt-answer", vec![json!(answer)], move |_, _, reply| {
        if reply.failed() {
            log::warn!("[window] the quit answer {answer} failed: {}", reply.error().as_deref().unwrap_or("(no detail)"));
        }
    });
}

// Opens a link in the default browser, doing nothing for an empty one.
pub fn open_external(cx: &mut Cx<'_>, url: &str) {
    if url.is_empty() {
        return;
    }
    action(cx, Some("actions.failed.openLink"), "open-external-url", vec![json!(url)], |_, _, _| {});
}

// ------------ Customization and Library ------------
// Wallpapers, game icons, graphics API, quality and voice packs, the list of games shown in the sidebar, and the
// official wallpapers fetched from the server.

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
    read(cx, "get-resource-quality", vec![json!(id.as_str()), json!(with_sizes)], move |cx, screens, reply| {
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
    call(cx, "check-resource-quality", vec![json!(id.as_str())], move |cx, screens, reply| {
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
    read(cx, "get-applied-voice-packs", vec![json!(id.as_str())], move |cx, screens, reply| {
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
    read(cx, "get-config", vec![json!("library")], move |cx, screens, reply| {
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
        action(cx, Some("actions.failed.saveSetting"), "set-config", args, move |cx, screens, reply| {
            let saved = reply.ok();
            cx.ui.slot::<SavedSetup>().0 = saved.then_some(setup_complete);
            then(cx, screens, shown && saved);
        });
    });
}

// Reads the regional entries a get-game-regions reply names as ready.
pub fn ready_regions(p: &Value) -> Vec<GameId> {
    let named = p.get("ready").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
    named.filter_map(|id| id.parse().ok()).collect()
}

// Reads which regional entries can be chosen now, or nothing when the read fails.
pub fn get_game_regions(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<GameId>>) + 'static) {
    read(cx, "get-game-regions", vec![], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| ready_regions(reply.value())));
    });
}

// Returns the path the file picker gave, or none when it was cancelled.
fn picked_path(reply: Option<Reply>) -> Option<String> {
    reply.and_then(|reply| reply.get::<String>("path")).filter(|path| !path.is_empty())
}

// Opens the file picker for a wallpaper and hands the caller the chosen path or none.
pub fn select_wallpaper_file(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    read(cx, "select-wallpaper-file", vec![], move |cx, screens, reply| then(cx, screens, picked_path(reply)));
}

// Opens the file picker for a game icon and hands the caller the chosen path or none.
pub fn select_game_icon_file(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    read(cx, "select-game-icon-file", vec![], move |cx, screens, reply| then(cx, screens, picked_path(reply)));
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
    action(cx, label, "save-wallpaper", slice_args(id, slice), move |cx, screens, r| then(cx, screens, r.ok()));
}

// Saves the game's icon choice and tells the caller whether it was saved.
pub fn save_game_icon(
    cx: &mut Cx<'_>,
    id: GameId,
    slice: &MediaSlice,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let label = Some("actions.failed.saveGameIcon");
    action(cx, label, "save-game-icon", slice_args(id, slice), move |cx, screens, r| then(cx, screens, r.ok()));
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RemoteMedia {
    pub wallpaper: Option<String>,
    pub still: Option<String>,
}

// Reads the server's official wallpapers per game, the moving one and its still; a regional entry wears its base's.
pub fn remote_media(p: &Value) -> HashMap<GameId, RemoteMedia> {
    let media = |v: &Value| RemoteMedia { wallpaper: str_or_null(&v["wallpaper"]), still: str_or_null(&v["static"]) };
    let entries = p.get("media").and_then(rec).into_iter().flatten();
    let mut read: HashMap<GameId, RemoteMedia> =
        entries.filter_map(|(key, v)| Some((key.parse().ok()?, media(v)))).collect();
    for entry in &REGIONS {
        match read.get(&entry.base).cloned() {
            Some(base) => read.insert(entry.id, base),
            None => read.remove(&entry.id),
        };
    }
    read
}

// Reads the official wallpapers fetched from the server, or none when the read fails.
pub fn get_wallpaper_media(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, HashMap<GameId, RemoteMedia>) + 'static,
) {
    read(cx, "get-wallpaper-media", vec![], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| remote_media(reply.value())).unwrap_or_default());
    });
}

// ------------ Launcher Update Bridge ------------
// The launcher's own update as the backend reports it: the update (or rollback) it has downloaded and checked, its
// release page, checking again, installing it now or on its own, and the events that announce or withdraw it.

// ------------ Update ------------
// What the backend has ready, and the answer to installing it: a missing reply is a failure with the fallback text,
// a refused one a failure with its own error.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub url: String,
    pub is_downgrade: Option<bool>,
    pub rollback_allowed: Option<bool>,
}

// Reads an announced launcher update into its version, release page and downgrade flags.
pub fn update_info(p: &Value) -> UpdateInfo {
    let text = |name: &str| p.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
    UpdateInfo {
        version: text("version"),
        current_version: text("currentVersion"),
        url: text("url"),
        is_downgrade: p.get("isDowngrade").and_then(Value::as_bool),
        rollback_allowed: p.get("rollbackAllowed").and_then(Value::as_bool),
    }
}

// Reads an updater reply as success, or as its error, using the fallback text when none.
pub fn updater_result(reply: &Reply, fallback: &str) -> Result<(), String> {
    if reply.value().is_null() {
        return Err(t(fallback));
    }
    if reply.failed() {
        return Err(reply.error_or(fallback));
    }
    Ok(())
}

// Asks the backend to install the ready update and restart, logging a failure.
fn updater_call(
    cx: &mut Cx<'_>,
    label: &'static str,
    auto: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Reply) + 'static,
) {
    call(cx, "restart-and-install-update", vec![json!({ "auto": auto })], move |cx, screens, reply| {
        if reply.failed() {
            log::warn!("[action] {label} failed: {}", reply.error().as_deref().unwrap_or("(no detail)"));
        }
        then(cx, screens, reply);
    });
}

// Installs the ready launcher update and restarts, handing back the error if it could not.
pub fn updater_install_and_restart(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<(), String>) + 'static,
) {
    updater_call(cx, "Update restart", false, move |cx, screens, reply| {
        then(cx, screens, updater_result(&reply, "ipc.restartFailed"));
    });
}

#[derive(Clone, Debug, PartialEq)]
pub enum AutoInstall {
    Started,
    Deferred { exhausted: bool },
    Failed(Option<String>),
}

// Reads an automatic install reply as started, put off for now, or failed.
pub fn auto_install_result(reply: &Reply) -> AutoInstall {
    if reply.value().is_null() {
        return AutoInstall::Failed(None);
    }
    if reply.get::<bool>("exhausted") == Some(true) {
        return AutoInstall::Deferred { exhausted: true };
    }
    if reply.failed() {
        return AutoInstall::Failed(reply.error());
    }
    if reply.get::<bool>("deferred") == Some(true) {
        AutoInstall::Deferred { exhausted: false }
    } else {
        AutoInstall::Started
    }
}

// Installs the ready update on its own, which the backend may put off until later.
pub fn updater_auto_install(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, AutoInstall) + 'static) {
    updater_call(cx, "Automatic update install", true, move |cx, screens, reply| {
        then(cx, screens, auto_install_result(&reply));
    });
}

vocab!(UpdatePhase {
    #[default]
    Idle = "idle",
    Ready = "ready",
    Error = "error",
});

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UpdateSnapshot {
    pub state: UpdatePhase,
    pub version: Option<String>,
    pub url: Option<String>,
    pub is_downgrade: bool,
    pub error: Option<String>,
    pub auto_exhausted: bool,
}

// Reads the launcher update state, or none when its phase is missing or unknown.
pub fn update_snapshot(raw: Option<&Value>) -> Option<UpdateSnapshot> {
    let r = raw?;
    let state = r.get("state")?.as_str()?.parse().ok()?;
    Some(UpdateSnapshot {
        state,
        version: str_or_null(&r["version"]),
        url: str_or_null(&r["url"]),
        is_downgrade: r.get("isDowngrade") == Some(&Value::Bool(true)),
        error: str_or_null(&r["error"]),
        auto_exhausted: r.get("autoExhausted") == Some(&Value::Bool(true)),
    })
}

// Reads whether a launcher update is ready or failed, handing none when the read fails.
pub fn get_launcher_update_state(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<UpdateSnapshot>) + 'static,
) {
    read(cx, "get-launcher-update-state", vec![], move |cx, screens, reply| {
        then(cx, screens, update_snapshot(reply.as_ref().map(Reply::value)));
    });
}

// Reads what is new as its version and notes, or nothing when the backend kept no note for this version.
pub fn whats_new(raw: Option<&Value>) -> Option<(String, String)> {
    let note = &raw?["whatsNew"];
    let version = note["version"].as_str().filter(|v| !v.is_empty())?.to_string();
    Some((version, note["notes"].as_str().unwrap_or_default().to_string()))
}

// Takes what is new in this version once after an update, handing nothing when there is no note.
pub fn take_whats_new(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<(String, String)>) + 'static,
) {
    read(cx, "take-whats-new", vec![], move |cx, screens, reply| {
        then(cx, screens, whats_new(reply.as_ref().map(Reply::value)));
    });
}

// Asks the backend to check for a launcher update now and hands the result on.
pub fn check_launcher_update(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<(), String>) + 'static,
) {
    let label = Some("actions.failed.updateCheck");
    action(cx, label, "check-launcher-update", vec![], move |cx, screens, reply| {
        then(cx, screens, updater_result(&reply, "ipc.updateCheckFailed"));
    });
}

// ------------ Games Bridge ------------
// Typed calls and readers for games and launching, the download queue and where a job failure becomes a
// notification, the news panel and game upkeep, and everything the install dialog needs.

// ------------ Games and Launching ------------
// Listing games, launching them, and the events for a game starting, stopping, failing to launch, or having an update
// available.

#[derive(Clone, Debug, PartialEq)]
pub struct GameInfo {
    pub id: GameId,
    pub installed: bool,
    pub pending_install: Option<PendingInstall>,
    pub quality_switch: Option<ResourceQuality>,
}

// Lists the config keys every game's entry in the game list is read from.
fn list_keys() -> Vec<String> {
    let fields = ["gamePath", "pendingInstall", "qualitySwitch", "resourceQuality"];
    GameId::ALL.iter().flat_map(|id| fields.map(|field| format!("games.{}.{field}", id.as_str()))).collect()
}

// Reads each game's installed state, pending install and quality switch from config values.
pub fn game_infos(cfg: &Map<String, Value>) -> Vec<GameInfo> {
    let quality = |v: Option<&Value>| v.and_then(Value::as_str).and_then(|q| q.parse::<ResourceQuality>().ok());
    GameId::ALL
        .into_iter()
        .map(|id| {
            let field = |name: &str| cfg.get(&format!("games.{}.{name}", id.as_str()));
            let switch_to = quality(field("qualitySwitch"));
            let chosen = quality(field("resourceQuality"));
            let pending = field("pendingInstall").filter(|p| p.get("path").is_some_and(truthy));
            GameInfo {
                id,
                installed: field("gamePath").is_some_and(truthy),
                quality_switch: switch_to.filter(|target| chosen.is_none_or(|chosen| chosen == *target)),
                pending_install: pending.map(|p| PendingInstall {
                    path: p
                        .get("path")
                        .map(|path| path.as_str().map_or_else(|| path.to_string(), str::to_string))
                        .unwrap_or_default(),
                    version_type: p.get("versionType").filter(|v| truthy(v)).map_or_else(
                        || "default".to_string(),
                        |v| v.as_str().map_or_else(|| v.to_string(), str::to_string),
                    ),
                }),
            }
        })
        .collect()
}

// Reads every game's entry for the game list, handing the caller none when the read fails.
pub fn list_games(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<GameInfo>>) + 'static) {
    get_config_values(cx, list_keys(), move |cx, screens, cfg| then(cx, screens, cfg.map(|cfg| game_infos(&cfg))));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Launched {
    pub accepted: bool,
    pub via_steam: bool,
}

// Launches the game and tells the caller whether it was accepted and whether Steam runs it.
pub fn launch_game(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Launched) + 'static) {
    action(cx, Some("actions.failed.launch"), "launch-game", vec![json!(id.as_str())], move |cx, screens, r| {
        let accepted = r.ok();
        let via_steam = accepted && r.get::<bool>("viaSteam") == Some(true);
        then(cx, screens, Launched { accepted, via_steam });
    });
}

// Returns which of the given games are running, or none when the reply has no list.
pub fn running_ids(reply: Option<&Reply>, ids: &[GameId]) -> Option<Vec<GameId>> {
    let running = reply?.value().get("runningIds")?.as_array()?;
    let running: Vec<String> =
        running.iter().map(|id| id.as_str().map_or_else(|| id.to_string(), str::to_string)).collect();
    Some(ids.iter().copied().filter(|id| running.iter().any(|on| on == id.as_str())).collect())
}

// Asks which of the given games are running and hands them to the caller.
pub fn get_running_game_ids(
    cx: &mut Cx<'_>,
    ids: Vec<GameId>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<GameId>>) + 'static,
) {
    read(cx, "get-running-game", vec![], move |cx, screens, reply| {
        then(cx, screens, running_ids(reply.as_ref(), &ids));
    });
}

// Reads the id of the game that just started.
pub fn game_started(p: &Value) -> String {
    id_of(p)
}

// Reads the id of the game that just stopped.
pub fn game_stopped(p: &Value) -> String {
    id_of(p)
}

// Reads the game id and reason of a launch that failed.
pub fn game_launch_failed(p: &Value) -> (String, String) {
    (id_of(p), string(&p["reason"]))
}

// Reads the game id, error and message of mods that failed to load.
pub fn mods_load_failed(p: &Value) -> (String, String, String) {
    (string(&p["gameId"]), string(&p["error"]), string(&p["message"]))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModsNoticeKind {
    Tidied,
    Settings,
    CustomLauncher,
    Unconfirmed,
    GameUpdated,
    Restarted { mods: bool, fps: bool },
}

// Reads a mods notice into its kind, game id and message, or none when there is nothing to tell.
pub fn mods_notice(p: &Value) -> Option<(ModsNoticeKind, String, String)> {
    let message = p.get("message").and_then(Value::as_str).unwrap_or_default().to_string();
    let flag = |name: &str| p.get(name).and_then(Value::as_bool).unwrap_or(false);
    let kind = match p.get("kind").and_then(Value::as_str) {
        Some("customLauncher") => ModsNoticeKind::CustomLauncher,
        Some("unconfirmed") => ModsNoticeKind::Unconfirmed,
        Some("gameUpdated") => ModsNoticeKind::GameUpdated,
        Some("restarted") => ModsNoticeKind::Restarted { mods: flag("mods"), fps: flag("fps") },
        Some("settings") if !message.is_empty() => ModsNoticeKind::Settings,
        _ if !message.is_empty() => ModsNoticeKind::Tidied,
        _ => return None,
    };
    Some((kind, id_of(p), message))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameUpdateVersions {
    pub current_version: Option<String>,
    pub latest_version: Option<String>,
    pub predownload: Option<PreDownload>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PreDownload {
    pub version: String,
    pub bytes: Option<f64>,
    pub done: bool,
}

// Reads the pre-download an update check offers, or none when no version is named.
fn predownload_of(r: &Value) -> Option<PreDownload> {
    let offer = r.get("predownload")?;
    let version = offer.get("version").and_then(Value::as_str).filter(|v| !v.trim().is_empty())?.to_string();
    let bytes = offer.get("downloadBytes").and_then(Value::as_f64).filter(|b| *b > 0.0);
    Some(PreDownload { version, bytes, done: offer.get("done").is_some_and(truthy) })
}

// Reads the current and latest versions and any pre-download offer from an update reply or event.
pub fn update_versions(r: &Value) -> GameUpdateVersions {
    let version = |name: &str| r.get(name).and_then(Value::as_str).map(str::to_string);
    let (current_version, latest_version) = (version("currentVersion"), version("latestVersion"));
    GameUpdateVersions { current_version, latest_version, predownload: predownload_of(r) }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GameUpdate {
    pub available: bool,
    pub versions: GameUpdateVersions,
}

// Reads an update check into whether one is available and its versions, or an error.
pub fn game_update(reply: &Reply) -> Result<GameUpdate, String> {
    if reply.failed() || reply.value().is_null() {
        return Err(reply.error_or("ipc.updateServerNoAnswer"));
    }
    let available = reply.value().get("updateAvailable").is_some_and(truthy);
    Ok(GameUpdate { available, versions: update_versions(reply.value()) })
}

// Checks the game for an update, forcing a fresh check when asked, and hands the result back.
pub fn check_game_update(
    cx: &mut Cx<'_>,
    id: GameId,
    force: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<GameUpdate, String>) + 'static,
) {
    call(cx, "check-for-updates", vec![json!(id.as_str()), json!(force)], move |cx, screens, reply| {
        then(cx, screens, game_update(&reply));
    });
}

// Reads an update available event into the game id, whether an update is out and the versions, or none without an id.
pub fn update_available(p: &Value) -> Option<(String, bool, GameUpdateVersions)> {
    let id = p.get("gameId").filter(|id| truthy(id))?;
    let available = p.get("updateAvailable").is_none_or(truthy);
    Some((id.as_str().map_or_else(|| id.to_string(), str::to_string), available, update_versions(p)))
}

// ------------ Download Queue ------------
// The queue's jobs, pausing, resuming, prioritising or cancelling one, and a job failure told once: by the queue when
// the job reached it, else by the call's own reply.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct QueueJob {
    pub id: String,
    pub game_id: String,
    pub kind: String,
    pub base_kind: Option<String>,
    pub phase: String,
    pub total: f64,
    pub downloaded: f64,
    pub percent: f64,
    pub speed: f64,
    pub network_speed: f64,
    pub disk_speed: f64,
    pub eta_secs: f64,
    pub paused: bool,
    pub error: Option<String>,
    pub error_code: Option<String>,
    pub message: Option<String>,
    pub warning: bool,
    pub parked: bool,
    pub waiting_network: bool,
    pub network_parked: bool,
    pub held_for_game: bool,
    pub checking: bool,
    pub freed_bytes: f64,
    pub freed_files: f64,
}

impl QueueJob {
    // Returns the job's base kind, or its own kind when it has none.
    pub fn base_kind_or_kind(&self) -> &str {
        self.base_kind.as_deref().filter(|kind| !kind.is_empty()).unwrap_or(&self.kind)
    }
}

// Reads the queue's jobs from a queue state reply or event, skipping malformed ones.
pub fn queue_state(p: &Value) -> Vec<QueueJob> {
    let jobs = p.get("jobs").and_then(Value::as_array).into_iter().flatten();
    jobs.filter(|job| job.is_object()).map(parse).collect()
}

// Reads the download queue's jobs, giving an empty list when the read fails.
pub fn download_state(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Vec<QueueJob>) + 'static) {
    read(cx, "get-download-queue-state", vec![], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| queue_state(reply.value())).unwrap_or_default());
    });
}

// Puts the jobs in the queue store and runs the callbacks of watched jobs that just appeared.
pub fn apply_queue_jobs(cx: &mut Cx<'_>, screens: &mut Screens, jobs: Vec<QueueJob>) {
    let set = cx.stores.queue.set_jobs(jobs);
    if set.changed {
        cx.stores.changed.insert(Changed::QUEUE);
    }
    for on_queued in set.queued {
        on_queued(cx, screens);
    }
}

pub const ENDED_PHASES: [&str; 4] = ["done", "cancelled", "deferred", "error"];

pub const STARTS_DOWNLOAD: &[&str] = &["install", "update"];

pub const STARTS_PREDOWNLOAD: &[&str] = &["predownload"];
const UPDATE_TOO_OLD: &str = "updateTooOld";

// Watches the queue for a job of the given kinds for the game, so its failure is told once.
pub fn watch_queued_job(
    stores: &mut Stores,
    game_id: &str,
    kinds: &'static [&'static str],
    on_queued: Option<OnQueued>,
) -> WatchId {
    stores.queue.watch(game_id, kinds, on_queued)
}

// Tells a job's failure, only logging it when the queue already reported the job.
pub fn report_job_failure(stores: &mut Stores, label: &str, game_id: &str, detail: Option<&str>, queued: bool) {
    if queued {
        log::warn!("[action] {label}: {}", detail.unwrap_or("(no detail)"));
    } else {
        surface_failure(stores, Some(label), label, detail, Some(job_key(game_id)));
    }
}

struct QueuedJob {
    game_id: String,
    kinds: &'static [&'static str],
    on_queued: Option<OnQueued>,
}

// Starts a queued job and reports its failure unless the queue took it or it was cancelled.
fn queued_action(
    cx: &mut Cx<'_>,
    label: &'static str,
    channel: &'static str,
    job: QueuedJob,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Reply) + 'static,
) {
    let watch = watch_queued_job(cx.stores, &job.game_id, job.kinds, job.on_queued);
    let game_id = job.game_id;
    call(cx, channel, args, move |cx, screens, reply| {
        let taken = cx.stores.queue.stop(watch);
        if reply.failed() && !reply.cancelled() {
            report_job_failure(cx.stores, label, &game_id, reply.error().as_deref(), taken);
        }
        then(cx, screens, reply);
    });
}

// Describes an install or update job the queue should watch for the game.
fn download_job(game_id: &str, on_queued: Option<OnQueued>) -> QueuedJob {
    QueuedJob { game_id: game_id.to_string(), kinds: STARTS_DOWNLOAD, on_queued }
}

// Queues the game's download into its default folder, asking first when the update is too old to patch.
pub fn download_enqueue(cx: &mut Cx<'_>, id: GameId, on_queued: Option<OnQueued>) {
    send_download(cx, id, on_queued, false);
}

// Queues the game's update once the user agreed to download the whole game again.
pub fn whole_download_enqueue(cx: &mut Cx<'_>, id: GameId) {
    send_download(cx, id, None, true);
}

// Sends the default download, turning the backend's too-old-to-patch answer into the question it needs.
fn send_download(cx: &mut Cx<'_>, id: GameId, on_queued: Option<OnQueued>, confirmed: bool) {
    let args = vec![json!({ "gameId": id.as_str(), "versionType": "default", "confirmedFull": confirmed })];
    let job = download_job(id.as_str(), on_queued);
    let watch = watch_queued_job(cx.stores, &job.game_id, job.kinds, job.on_queued);
    call(cx, "start-download", args, move |cx, _, reply| {
        let taken = cx.stores.queue.stop(watch);
        if reply.get::<String>("code").as_deref() == Some(UPDATE_TOO_OLD) {
            let bytes = reply.get::<f64>("downloadBytes").unwrap_or(0.0);
            return super::actions::confirm_whole_download(cx, id, bytes);
        }
        if reply.failed() && !reply.cancelled() {
            report_job_failure(cx.stores, "actions.failed.download", id.as_str(), reply.error().as_deref(), taken);
        }
    });
}

// Queues the pre-download of the game's next version into its staging folder.
pub fn predownload_enqueue(cx: &mut Cx<'_>, id: GameId) {
    let args = vec![json!({ "gameId": id.as_str(), "versionType": "predownload" })];
    let job = QueuedJob { game_id: id.as_str().to_string(), kinds: STARTS_PREDOWNLOAD, on_queued: None };
    queued_action(cx, "actions.failed.predownload", "start-download", job, args, |_, _, _| {});
}

// Sends the repair or download command matching the job's kind, reporting a failure.
fn job_call(cx: &mut Cx<'_>, label: &'static str, job: &QueueJob, repair: &'static str, download: &'static str) {
    let (channel, arg) = if job.kind == "repair" { (repair, &job.game_id) } else { (download, &job.id) };
    action(cx, Some(label), channel, vec![json!(arg)], |_, _, _| {});
}

// Pauses the job, whether a repair or a download.
pub fn pause_job(cx: &mut Cx<'_>, job: &QueueJob) {
    job_call(cx, "actions.failed.pause", job, "pause-repair", "pause-download");
}

// Resumes the job, whether a repair or a download.
pub fn resume_job(cx: &mut Cx<'_>, job: &QueueJob) {
    job_call(cx, "actions.failed.resume", job, "resume-repair", "resume-download");
}

// Lets the game's job keep running while the game is being played.
pub fn keep_going_while_playing(cx: &mut Cx<'_>, job: &QueueJob) {
    let args = vec![json!(job.game_id)];
    action(cx, Some("actions.failed.keepGoing"), "keep-going-while-playing", args, |_, _, _| {});
}

// Moves a download to the front and tells the player which job was put back.
pub fn prioritize_download(cx: &mut Cx<'_>, id: &str) {
    let label = Some("actions.failed.prioritizeDownload");
    action(cx, label, "prioritize-download", vec![json!(id)], |cx, _, reply| {
        if let Some(deferred) = reply.get::<String>("deferred").filter(|deferred| !deferred.is_empty()) {
            let notice = Notice::new(NotifType::Info, t("ipc.upNext"), deferred);
            cx.stores.notifications.push(notice, super::text::now_ms());
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
        }
    });
}

// Returns the cancel command for a job's kind, a download's by default.
pub fn cancel_channel(kind: &str) -> &'static str {
    match kind {
        "repair" => "cancel-repair",
        "cleanup" => "cancel-cleanup",
        "move" => "cancel-move",
        _ => "cancel-download",
    }
}

// Cancels the job with the command its kind needs.
pub fn download_cancel(cx: &mut Cx<'_>, id: &str, kind: &str) {
    action(cx, Some("actions.failed.cancel"), cancel_channel(kind), vec![json!(id)], |_, _, _| {});
}

// ------------ News and Maintenance ------------
// The news panel and game links, the active game, wiping launcher data, and game upkeep: repair, clean-up, move,
// uninstall.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct NewsEntry {
    pub content: String,
    pub time: String,
    pub jump_url: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct NewsSlide {
    pub url: Option<String>,
    pub jump_url: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct NewsList {
    pub contents: Vec<NewsEntry>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct NewsGuidance {
    pub notice: Option<NewsList>,
    pub news: Option<NewsList>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct NewsData {
    pub guidance: Option<NewsGuidance>,
    pub slideshow: Vec<NewsSlide>,
}

#[derive(Default)]
struct ActiveGame {
    wanted: Option<String>,
    sending: bool,
}

impl ActiveGame {
    // Records the wanted active game and returns it when no send is already running.
    fn want(&mut self, id: &str) -> Option<String> {
        self.wanted = Some(id.to_string());
        if self.sending {
            return None;
        }
        self.sending = true;
        self.wanted.clone()
    }

    // Returns the newer wanted game after a send, or none once the backend has caught up.
    fn sent(&mut self, sent: &str) -> Option<String> {
        match &self.wanted {
            Some(wanted) if wanted != sent => Some(wanted.clone()),
            _ => {
                self.sending = false;
                None
            }
        }
    }
}

// Tells the backend which game is active, sending only the latest choice after a running send.
pub fn apply_active_game(cx: &mut Cx<'_>, id: GameId) {
    if let Some(first) = cx.ui.slot::<ActiveGame>().want(id.as_str()) {
        send_active_game(cx, first);
    }
}

// Sends the active game and follows up with any game chosen while it was sending.
fn send_active_game(cx: &mut Cx<'_>, id: String) {
    let args = vec![json!(id)];
    action(cx, Some("actions.failed.switchGame"), "set-active-game", args, move |cx, _, _| {
        if let Some(next) = cx.ui.slot::<ActiveGame>().sent(&id) {
            send_active_game(cx, next);
        }
    });
}

// Reads the game's news panel data, handing the caller none when the read fails.
pub fn get_news_data(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<NewsData>) + 'static,
) {
    read(cx, "get-news-data", vec![json!(id.as_str())], move |cx, screens, outer| {
        then(cx, screens, outer.map(|outer| parse(&outer.value()["data"])));
    });
}

// Reads the game's last saved news panel data, or none when nothing is saved.
pub fn get_saved_news_data(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<NewsData>) + 'static,
) {
    let args = vec![json!(id.as_str()), json!({ "saved": true })];
    read(cx, "get-news-data", args, move |cx, screens, outer| {
        let data = outer.map(Reply::into_value).and_then(|outer| outer.get("data").filter(|d| !d.is_null()).cloned());
        then(cx, screens, data.map(|data| parse(&data)));
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Social {
    pub platform: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct CommunityTool {
    pub name: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GameLinks {
    pub socials: Vec<Social>,
    pub community_tools: Vec<CommunityTool>,
}

// Reads every game's social and community tool links, empty when the read fails.
pub fn get_game_links(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, HashMap<String, GameLinks>) + 'static,
) {
    read(cx, "get-game-links", vec![], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| parse(&reply.value()["links"])).unwrap_or_default());
    });
}

// Sends a command, reporting a failure, and tells the caller whether it worked.
fn ok_action(
    cx: &mut Cx<'_>,
    label: &'static str,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    action(cx, Some(label), channel, args, move |cx, screens, reply| then(cx, screens, reply.ok()));
}

// Opens the launcher's logs folder.
pub fn open_logs_folder(cx: &mut Cx<'_>) {
    ok_action(cx, "actions.failed.openLogsFolder", "open-logs-folder", vec![], |_, _, _| {});
}

// Saves a diagnostics zip to the Downloads folder and tells the caller whether it worked.
pub fn save_diagnostics(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_action(cx, "actions.failed.saveDiagnostics", "save-diagnostics", vec![], then);
}

// Wipes the launcher's own data and tells the caller whether it worked.
pub fn wipe_launcher_data(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_action(cx, "actions.failed.wipeLauncherData", "wipe-launcher-data", vec![], then);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepairMode {
    Quick,
    Full,
}

#[derive(Default)]
struct RepairModes(HashMap<GameId, RepairMode>);

// Returns whether the game's last repair this session was quick or full, if any.
pub fn last_repair_mode(cx: &mut Cx<'_>, id: GameId) -> Option<RepairMode> {
    cx.ui.slot::<RepairModes>().0.get(&id).copied()
}

// Starts a quick or full repair of the game and remembers which one was chosen.
pub fn repair_game(
    cx: &mut Cx<'_>,
    id: GameId,
    quick: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    cx.ui.slot::<RepairModes>().0.insert(id, if quick { RepairMode::Quick } else { RepairMode::Full });
    let channel = if quick { "start-quick-repair" } else { "start-repair" };
    ok_action(cx, "actions.failed.repair", channel, vec![json!(id.as_str())], then);
}

// Queues a clean-up of files that do not belong to the game, removing only the ones the user confirmed.
pub fn clean_game_files(cx: &mut Cx<'_>, id: GameId, paths: Vec<String>) {
    let job = QueuedJob { game_id: id.as_str().to_string(), kinds: &["cleanup"], on_queued: None };
    let args = vec![json!(id.as_str()), json!(paths)];
    queued_action(cx, "actions.failed.cleanGameFiles", "clean-game-files", job, args, |_, _, _| {});
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CleanupPreview {
    pub bytes: f64,
    pub paths: Vec<String>,
}

// Reads a clean-up preview into the files it would remove and their total size.
pub fn cleanup_preview(r: &Value) -> CleanupPreview {
    let files = r.get("files").and_then(Value::as_array).into_iter().flatten();
    let paths = files.filter_map(|file| file.get("path").and_then(Value::as_str)).map(str::to_string).collect();
    CleanupPreview { bytes: r.get("bytes").and_then(Value::as_f64).unwrap_or(0.0), paths }
}

// Asks which files a clean-up of the game would remove, handing back nothing when it could not tell.
pub fn preview_cleanup(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<CleanupPreview>) + 'static,
) {
    let label = Some("actions.failed.cleanGameFiles");
    action(cx, label, "preview-cleanup", vec![json!(id.as_str())], move |cx, screens, reply| {
        let preview = reply.ok().then(|| cleanup_preview(reply.value()));
        then(cx, screens, preview);
    });
}

// Queues moving the game to another folder.
pub fn move_game(cx: &mut Cx<'_>, id: GameId) {
    let job = QueuedJob { game_id: id.as_str().to_string(), kinds: &["move"], on_queued: None };
    queued_action(cx, "actions.failed.moveGame", "move-game-location", job, vec![json!(id.as_str())], |_, _, _| {});
}

// Queues uninstalling the game and tells the caller whether it was accepted.
pub fn uninstall_game(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    let job = QueuedJob { game_id: id.as_str().to_string(), kinds: &["uninstall"], on_queued: None };
    let args = vec![json!(id.as_str())];
    queued_action(cx, "actions.failed.uninstall", "uninstall-game", job, args, move |cx, screens, reply| {
        then(cx, screens, reply.ok());
    });
}

// Opens the folder an uninstall left behind for the game.
pub fn open_leftover_folder(cx: &mut Cx<'_>, id: GameId) {
    ok_action(cx, "actions.failed.openFolder", "open-leftover-folder", vec![json!(id.as_str())], |_, _, _| {});
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DiskSpace {
    pub free: f64,
    pub total: f64,
    pub path: Option<String>,
}

// Reads a disk space reply, treating missing or invalid sizes as zero.
pub fn disk_space(r: &Value) -> DiskSpace {
    let bytes = |name: &str| r.get(name).and_then(Value::as_f64).filter(|n| *n != 0.0 && !n.is_nan()).unwrap_or(0.0);
    DiskSpace {
        free: bytes("free"),
        total: bytes("total"),
        path: r.get("path").and_then(Value::as_str).map(str::to_string),
    }
}

// Reads the free and total space of the drive holding a path, or none when the read fails.
pub fn get_disk_space(
    cx: &mut Cx<'_>,
    path: Option<&str>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<DiskSpace>) + 'static,
) {
    read(cx, "get-disk-space", vec![json!(path)], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| disk_space(reply.value())));
    });
}

// ------------ Install Flow ------------
// Everything the install dialog needs: disk space, default paths, size preview, content packs, starting or resuming a
// download, and finding a game that is already installed.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ModsStorage {
    pub bytes: f64,
    pub installed: f64,
    pub enabled: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShadersStorage {
    pub bytes: f64,
    pub cache_bytes: f64,
    pub windows_bytes: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct MediaStorage {
    pub bytes: f64,
    pub screenshots: f64,
    pub clips: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GameStorage {
    pub game_path: String,
    pub game_bytes: f64,
    pub mods: Option<ModsStorage>,
    pub shaders: Option<ShadersStorage>,
    pub media: MediaStorage,
    pub drive: String,
    pub free: Option<f64>,
    pub total: Option<f64>,
    pub unknown_files: Option<f64>,
    pub unknown_bytes: Option<f64>,
}

// Reads how much space the game, its mods, shaders and captures take, or none on failure.
pub fn get_game_storage(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<GameStorage>) + 'static,
) {
    read(cx, "get-game-storage", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| parse(reply.value())));
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct InstallPathHealth {
    pub path: String,
    pub too_deep: bool,
    pub not_writable: bool,
    pub missing: bool,
    pub message: String,
}

// Reads an install folder check, falling back to a healthy empty one when missing.
pub fn install_path_health(raw: Option<&Value>) -> InstallPathHealth {
    raw.map(parse).unwrap_or_default()
}

// Checks whether the game's install folder is too deep, missing or not writable.
pub fn get_install_path_health(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, InstallPathHealth) + 'static,
) {
    read(cx, "get-install-path-health", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, install_path_health(reply.as_ref().map(Reply::value)));
    });
}

#[derive(Clone, Debug, PartialEq)]
pub struct DefaultInstallPath {
    pub path: String,
    pub max_root_length: f64,
    pub folder_name: Option<String>,
}

// Reads the suggested install folder, or none when the reply has no path.
pub fn default_install_path(r: &Value) -> Option<DefaultInstallPath> {
    let path = r.get("path").and_then(Value::as_str).filter(|path| !path.is_empty())?;
    Some(DefaultInstallPath {
        path: path.to_string(),
        max_root_length: r.get("maxRootLength").and_then(Value::as_f64).unwrap_or(0.0),
        folder_name: r.get("folderName").and_then(Value::as_str).map(str::to_string),
    })
}

// Reads the suggested install folder for the game, or none when there is none.
pub fn get_default_install_path(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<DefaultInstallPath>) + 'static,
) {
    read(cx, "get-default-install-path", vec![json!({ "gameId": id.as_str() })], move |cx, screens, reply| {
        then(cx, screens, reply.and_then(|reply| default_install_path(reply.value())));
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct InstallPreviewPart {
    pub key: String,
    pub label: String,
    pub bytes: f64,
    pub files: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct InstallPreview {
    pub game_id: String,
    pub version: Option<String>,
    pub download_bytes: Option<f64>,
    pub install_bytes: Option<f64>,
    pub required_bytes: Option<f64>,
    pub file_count: Option<f64>,
    pub approximate: bool,
    pub parts: Vec<InstallPreviewPart>,
    pub not_supported: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct InstallPreviewResult {
    pub preview: Option<InstallPreview>,
    pub error: Option<String>,
}

// Reads an install size preview, filling in the game id, or the error when it failed.
pub fn install_preview(id: GameId, reply: &Reply) -> InstallPreviewResult {
    if reply.failed() || reply.value().is_null() {
        if let Some(error) = reply.error() {
            log::warn!("[read] get-install-preview failed: {error}");
        }
        return InstallPreviewResult { preview: None, error: reply.error() };
    }
    let mut preview: InstallPreview = parse(reply.value());
    if preview.game_id.is_empty() {
        preview.game_id = id.as_str().to_string();
    }
    InstallPreviewResult { preview: Some(preview), error: None }
}

// Asks the server for the game's download and install sizes and hands the result back.
pub fn get_install_preview(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, InstallPreviewResult) + 'static,
) {
    call(cx, "get-install-preview", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, install_preview(id, &reply));
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ContentPack {
    pub tag: String,
    pub language: Option<String>,
    pub bytes: f64,
    pub files: f64,
    pub selected: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ContentPackList {
    pub supported: bool,
    pub packs: Vec<ContentPack>,
    pub error: bool,
}

// Reads the game's content packs, telling a failed read from a game without packs.
pub fn content_packs(raw: Option<&Value>) -> ContentPackList {
    let Some(raw) = raw else {
        return ContentPackList { supported: true, packs: Vec::new(), error: true };
    };
    if !raw.get("supported").is_some_and(truthy) {
        return ContentPackList { supported: false, packs: Vec::new(), error: false };
    }
    let packs = raw.get("packs").filter(|packs| packs.is_array()).map(parse).unwrap_or_default();
    ContentPackList { supported: true, packs, error: false }
}

// Reads the game's optional content packs and which are selected.
pub fn get_content_packs(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, ContentPackList) + 'static,
) {
    read(cx, "get-content-packs", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, content_packs(reply.as_ref().map(Reply::value)));
    });
}

// Saves the content packs chosen for the game and tells the caller whether it was saved.
pub fn set_content_packs(
    cx: &mut Cx<'_>,
    id: GameId,
    tags: Option<Vec<String>>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = vec![json!(format!("games.{}.contentTags", id.as_str())), json!(tags)];
    action(cx, Some("actions.failed.saveSetting"), "set-config", args, move |cx, screens, reply| {
        then(cx, screens, !reply.failed());
    });
}

// Opens a folder picker for the install folder and hands back the path, or none when cancelled.
pub fn select_install_directory(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    read(cx, "select-install-directory", vec![], move |cx, screens, reply| {
        let picked = reply.filter(|reply| reply.get::<bool>("canceled") != Some(true));
        then(cx, screens, picked.and_then(|reply| reply.get::<String>("path")).filter(|path| !path.is_empty()));
    });
}

// Queues the game's install into the chosen folder.
pub fn start_download(cx: &mut Cx<'_>, install_path: &str, id: GameId, on_queued: Option<OnQueued>) {
    let args = vec![json!({ "installPath": install_path, "versionType": "default", "gameId": id.as_str() })];
    let job = download_job(id.as_str(), on_queued);
    queued_action(cx, "actions.failed.install", "start-download", job, args, |_, _, _| {});
}

// Queues an install that was started but not finished again, into its saved folder.
pub fn resume_install(cx: &mut Cx<'_>, id: GameId, pending: &PendingInstall) {
    let wire = json!({ "installPath": pending.path, "versionType": pending.version_type, "gameId": id.as_str() });
    let job = download_job(id.as_str(), None);
    queued_action(cx, "actions.failed.resumeInstall", "start-download", job, vec![wire], |_, _, _| {});
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LocateResult {
    pub ok: bool,
    pub path: Option<String>,
    pub error: Option<String>,
    pub cancelled: bool,
}

// Reads a locate reply into the found path, or why nothing was found.
pub fn located(reply: &Reply) -> LocateResult {
    match reply.get::<String>("path").filter(|path| reply.ok() && !path.is_empty()) {
        Some(path) => LocateResult { ok: true, path: Some(path), ..LocateResult::default() },
        None => LocateResult { ok: false, path: None, error: reply.error(), cancelled: reply.cancelled() },
    }
}

// Runs a locate command for the game and hands the result to the caller.
fn locate(
    cx: &mut Cx<'_>,
    channel: &'static str,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, LocateResult) + 'static,
) {
    call(cx, channel, vec![json!(id.as_str())], move |cx, screens, reply| then(cx, screens, located(&reply)));
}

// Lets the player browse to an existing install of the game.
pub fn locate_game_install(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, LocateResult) + 'static,
) {
    locate(cx, "browse-game-path", id, then);
}

// Looks for the game in its usual install folder without asking the player.
pub fn detect_default_game_install(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, LocateResult) + 'static,
) {
    locate(cx, "detect-default-game-path", id, then);
}

// Opens the game's install folder.
pub fn open_game_folder(cx: &mut Cx<'_>, id: GameId) {
    ok_action(cx, "actions.failed.openGameFolder", "open-game-folder", vec![json!(id.as_str())], |_, _, _| {});
}

// Opens the game's screenshots folder.
pub fn open_screenshot_folder(cx: &mut Cx<'_>, id: GameId) {
    let args = vec![json!(id.as_str())];
    ok_action(cx, "actions.failed.openScreenshotsFolder", "open-screenshot-folder", args, |_, _, _| {});
}

// ------------ Mods Bridge ------------
// Typed calls and readers for mod support: a game's status, the loader's settings, importing and toggling mods, mod
// profiles (named sets of mods you can swap between), the mods folder and mod install progress.

// ------------ Mods ------------
// Mod support for a game, the loader's own settings, and the installed mods with their profiles.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModSupportedGame {
    pub id: String,
    pub variant: String,
    pub game_banana_id: Option<f64>,
    pub installed: bool,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ModGameSetting {
    pub key: String,
    pub label: String,
    pub description: String,
    pub value: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModsStatus {
    pub master_enabled: bool,
    pub game_enabled: bool,
    pub game_id: String,
    pub supports_mods: bool,
    pub experimental: bool,
    pub forces_dx11: bool,
    pub loaded_in_game: bool,
    pub variant: Option<String>,
    pub toolchain_installed: bool,
    pub toolchain_path: String,
    pub is_default: bool,
    pub versions: HashMap<String, String>,
    pub tools_installing: bool,
    pub progress_running: Option<bool>,
    pub supported_games: Vec<ModSupportedGame>,
    pub game_settings: Vec<ModGameSetting>,
    pub previous_version: Option<String>,
}

impl Default for ModsStatus {
    // Returns the status of a game without mod support, with the default mods folder.
    fn default() -> ModsStatus {
        ModsStatus {
            master_enabled: false,
            game_enabled: false,
            game_id: String::new(),
            supports_mods: false,
            experimental: false,
            forces_dx11: false,
            loaded_in_game: false,
            variant: None,
            toolchain_installed: false,
            toolchain_path: String::new(),
            is_default: true,
            versions: HashMap::new(),
            tools_installing: false,
            progress_running: None,
            supported_games: Vec::new(),
            game_settings: Vec::new(),
            previous_version: None,
        }
    }
}

// Reads a game's mod status, falling back to no mod support when the read failed.
pub fn mods_status(raw: Option<&Value>) -> ModsStatus {
    raw.map(parse).unwrap_or_default()
}

// Reads the game's mod support, loader and toolchain status and hands it to the caller.
pub fn get_mods_status(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, ModsStatus) + 'static,
) {
    read(cx, "mods-status", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, mods_status(reply.as_ref().map(Reply::value)));
    });
}

// Reads whether mods are switched on for the launcher as a whole.
pub fn get_mods_master_enabled(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    get_config_value(cx, "behavior.modsEnabled", move |cx, screens, value| {
        then(cx, screens, value == Some(Value::Bool(true)));
    });
}

// Saves one of the game's own mod settings without telling the caller how it went.
pub fn set_mod_game_setting(cx: &mut Cx<'_>, id: GameId, key: &str, value: bool) {
    set_config_value(cx, &format!("games.{}.{key}", id.as_str()), json!(value), |_, _, _| {});
}

vocab!(LoaderSettingKind {
    #[default]
    Bool = "bool",
    Millis = "millis",
    Key = "key",
    Choice = "choice",
});

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct LoaderOption {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct LoaderSetting {
    pub id: String,
    pub label: String,
    pub description: String,
    pub kind: LoaderSettingKind,
    pub options: Option<Vec<LoaderOption>>,
    pub value: String,
    pub accelerator: Option<String>,
    pub default_accelerator: Option<String>,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoaderSettings {
    pub game_id: Option<String>,
    pub rows: Vec<LoaderSetting>,
}

// Reads the loader's settings rows and the game they belong to, empty when the read failed.
pub fn loader_settings(raw: Option<&Value>) -> LoaderSettings {
    let Some(raw) = raw else {
        return LoaderSettings::default();
    };
    LoaderSettings {
        game_id: raw.get("gameId").and_then(Value::as_str).map(str::to_string),
        rows: raw.get("settings").map(parse).unwrap_or_default(),
    }
}

// Builds the arguments for a loader settings read, empty for the shared settings.
pub fn loader_settings_args(id: Option<GameId>) -> Vec<Value> {
    id.map(|id| json!(id.as_str())).into_iter().collect()
}

// Reads the loader's settings for a game, or the shared ones when no game is given.
pub fn get_loader_settings(
    cx: &mut Cx<'_>,
    id: Option<GameId>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, LoaderSettings) + 'static,
) {
    read(cx, "mod-ini-settings", loader_settings_args(id), move |cx, screens, reply| {
        then(cx, screens, loader_settings(reply.as_ref().map(Reply::value)));
    });
}

#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub ok: bool,
    pub error: Option<String>,
}

// Saves one loader setting, reporting a failure unless asked to stay quiet.
pub fn set_loader_setting(
    cx: &mut Cx<'_>,
    game_id: Option<&str>,
    id: &str,
    value: &str,
    quiet: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Saved) + 'static,
) {
    let label = (!quiet).then_some("actions.failed.saveLoaderSetting");
    let args = vec![json!(game_id), json!(id), json!(value)];
    action(cx, label, "set-mod-ini-setting", args, move |cx, screens, reply| {
        then(cx, screens, Saved { ok: reply.ok(), error: reply.error() });
    });
}

vocab!(ModSourceKind {
    #[default]
    Archive = "archive",
    Gamebanana = "gamebanana",
    Manual = "manual",
});

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModSource {
    pub kind: ModSourceKind,
    pub gb_mod_id: Option<f64>,
    pub gb_file_id: Option<f64>,
    pub version: Option<String>,
    pub thumbnail_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModEntry {
    pub mod_id: String,
    pub folder_name: String,
    pub name: String,
    pub enabled: bool,
    pub size_bytes: Option<f64>,
    pub source: ModSource,
    pub version: Option<String>,
    pub installed_at: Option<String>,
    pub thumbnail_url: Option<String>,
    pub can_roll_back: bool,
    pub keys: Vec<String>,
    pub clashes_with: Vec<String>,
}

// Reads the game's installed mods, handing the caller none when the read fails.
pub fn list_mods(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<ModEntry>>) + 'static,
) {
    read(cx, "list-mods", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| reply.value().get("mods").map(parse).unwrap_or_default()));
    });
}

// Switches mods on or off for the game.
pub fn set_game_mods_enabled(cx: &mut Cx<'_>, id: GameId, enabled: bool) {
    let args = vec![json!(id.as_str()), json!(enabled)];
    action(cx, Some("actions.failed.saveSetting"), "set-game-mods-enabled", args, |_, _, _| {});
}

#[derive(Clone, Debug, PartialEq)]
pub enum Imported {
    Done { installed: Vec<String>, failed: Vec<String> },
    Cancelled,
}

// Reads an import reply into the installed and failed mods, cancelled, or none on failure.
pub fn imported(reply: &Reply) -> Option<Imported> {
    if reply.cancelled() {
        return Some(Imported::Cancelled);
    }
    let list = |name: &str| reply.get::<Vec<String>>(name).unwrap_or_default();
    reply.ok().then(|| Imported::Done { installed: list("installed"), failed: list("failed") })
}

// Imports mod archives for the game, asking the player to pick them when no paths are given.
pub fn import_mod_archive(
    cx: &mut Cx<'_>,
    id: GameId,
    paths: Option<Vec<String>>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Imported>) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(paths)];
    action(cx, Some("actions.failed.importMod"), "import-mod-archive", args, move |cx, screens, reply| {
        then(cx, screens, imported(&reply));
    });
}

// Turns one mod on or off and hands back its folder name, which may change, or none on failure.
pub fn set_mod_enabled(
    cx: &mut Cx<'_>,
    id: GameId,
    folder_name: &str,
    enabled: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let label = if enabled { "actions.failed.enableMod" } else { "actions.failed.disableMod" };
    let (folder, args) = (folder_name.to_string(), vec![json!(id.as_str()), json!(folder_name), json!(enabled)]);
    action(cx, Some(label), "set-mod-enabled", args, move |cx, screens, reply| {
        let renamed = reply.succeeded().map(|reply| reply.get::<String>("folderName").unwrap_or(folder));
        then(cx, screens, renamed);
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModToggled {
    pub folder_name: String,
    pub previous_folder_name: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModFailure {
    pub folder_name: String,
    pub error: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct BulkToggleResult {
    pub changed: Vec<ModToggled>,
    pub failed: Vec<ModFailure>,
}

// Turns several mods on or off at once and hands back which changed and which failed.
pub fn set_mods_enabled_bulk(
    cx: &mut Cx<'_>,
    id: GameId,
    folder_names: Vec<String>,
    enabled: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<BulkToggleResult>) + 'static,
) {
    let label = if enabled { "actions.failed.enableMods" } else { "actions.failed.disableMods" };
    let args = vec![json!(id.as_str()), json!(folder_names), json!(enabled)];
    action(cx, Some(label), "set-mods-enabled-bulk", args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().map(|reply| parse(reply.value())));
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModProfile {
    pub id: String,
    pub name: String,
    pub mod_ids: Vec<String>,
    pub created_at: String,
    pub mod_count: f64,
    pub resolved_count: f64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ProfileCounts {
    pub mod_count: Option<f64>,
    pub resolved_count: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModProfileList {
    pub game_id: String,
    pub profiles: Vec<ModProfile>,
    pub active_id: String,
}

// Reads the game's mod profiles and which one is active, or none when the read fails.
pub fn list_mod_profiles(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ModProfileList>) + 'static,
) {
    read(cx, "list-mod-profiles", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| parse(reply.value())));
    });
}

// Sends a profile command and hands the caller the profile it returns, or none on failure.
fn profile_call(
    cx: &mut Cx<'_>,
    label: &'static str,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ModProfile>) + 'static,
) {
    action(cx, Some(label), channel, args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().and_then(|reply| reply.value().get("profile").map(parse)));
    });
}

// Creates a mod profile with the given name for the game.
pub fn create_mod_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    name: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ModProfile>) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(name)];
    profile_call(cx, "actions.failed.createProfile", "create-mod-profile", args, then);
}

// Makes a copy of one of the game's mod profiles.
pub fn duplicate_mod_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ModProfile>) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(profile_id)];
    profile_call(cx, "actions.failed.duplicateProfile", "duplicate-mod-profile", args, then);
}

// Adds and removes mods in a profile and hands back the profile with its counts.
pub fn set_mod_profile_members(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    add: Vec<String>,
    remove: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<(ModProfile, ProfileCounts)>) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(profile_id), json!(add), json!(remove)];
    let label = Some("actions.failed.updateProfile");
    action(cx, label, "set-mod-profile-members", args, move |cx, screens, reply| {
        let raw = reply.succeeded().and_then(|reply| reply.value().get("profile").cloned());
        then(cx, screens, raw.map(|raw| (parse(&raw), parse(&raw))));
    });
}

// Renames one of the game's mod profiles and tells the caller whether it worked.
pub fn rename_mod_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    name: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(profile_id), json!(name)];
    ok_action(cx, "actions.failed.renameProfile", "rename-mod-profile", args, then);
}

// Deletes one of the game's mod profiles and tells the caller whether it worked.
pub fn delete_mod_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(profile_id)];
    ok_action(cx, "actions.failed.deleteProfile", "delete-mod-profile", args, then);
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ProfileMod {
    pub folder_name: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ApplyProfileResult {
    pub active_id: String,
    pub enabled: Vec<ProfileMod>,
    pub disabled: Vec<ProfileMod>,
    pub failed: Vec<ModFailure>,
    pub missing: Vec<String>,
}

// Reads the result of applying a profile, keeping the asked profile as active if the reply names none.
pub fn applied_profile(reply: &Reply, profile_id: &str) -> ApplyProfileResult {
    let mut result: ApplyProfileResult = parse(reply.value());
    if result.active_id.is_empty() {
        result.active_id = profile_id.to_string();
    }
    result
}

// Applies a mod profile and hands back which mods were turned on, off, failed or missing.
pub fn apply_mod_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ApplyProfileResult>) + 'static,
) {
    let (profile, args) = (profile_id.to_string(), vec![json!(id.as_str()), json!(profile_id)]);
    action(cx, Some("actions.failed.applyProfile"), "apply-mod-profile", args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().map(|reply| applied_profile(&reply, &profile)));
    });
}

// Deletes one of the game's mods by folder, and by mod id when one is known.
pub fn delete_mod(
    cx: &mut Cx<'_>,
    id: GameId,
    folder_name: &str,
    mod_id: Option<&str>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let mut args = vec![json!(id.as_str()), json!(folder_name)];
    args.extend(mod_id.filter(|mod_id| !mod_id.is_empty()).map(|mod_id| json!(mod_id)));
    ok_action(cx, "actions.failed.deleteMod", "delete-mod", args, then);
}

// Puts back the copy of a mod its last GameBanana update replaced.
pub fn roll_back_mod(
    cx: &mut Cx<'_>,
    id: GameId,
    folder_name: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(folder_name)];
    ok_action(cx, "actions.failed.rollBackMod", "roll-back-mod", args, then);
}

// Puts back the game's previous mod loader version.
pub fn roll_back_mod_tools(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_action(cx, "actions.failed.rollBackModTools", "roll-back-mod-tools", vec![json!(id.as_str())], then);
}

// ------------ Mods Folder ------------
// Opening and choosing the mods folder, and the progress of a mod install.

// Opens the game's mods folder.
pub fn open_mods_folder(cx: &mut Cx<'_>, id: GameId) {
    ok_action(cx, "actions.failed.openModsFolder", "open-mods-folder", vec![json!(id.as_str())], |_, _, _| {});
}

// Picks a new mods folder or resets it to the default, handing back the folder now in use.
fn mods_path(
    cx: &mut Cx<'_>,
    label: &'static str,
    pick: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let args = vec![if pick { json!("pick") } else { Value::Null }];
    action(cx, Some(label), "set-mods-path", args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().and_then(|reply| reply.get("path")));
    });
}

// Lets the player choose a new mods folder and hands back the folder now in use.
pub fn choose_mods_path(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    mods_path(cx, "actions.failed.changeModsFolder", true, then);
}

// Puts the mods folder back to the default and hands back the folder now in use.
pub fn reset_mods_path(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    mods_path(cx, "actions.failed.resetModsFolder", false, then);
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModProgress {
    pub game_id: String,
    pub message: String,
    pub percentage: f64,
    pub done: bool,
    pub failed: bool,
}

// Reads a mod install progress event, defaulting any missing field.
pub fn mod_progress(p: &Value) -> ModProgress {
    let message = match p.get("message") {
        None | Some(Value::Null) => String::new(),
        Some(other) => other.as_str().map_or_else(|| other.to_string(), str::to_string),
    };
    ModProgress {
        game_id: id_of(p),
        message,
        percentage: p.get("percentage").and_then(Value::as_f64).unwrap_or(0.0),
        done: p.get("done") == Some(&Value::Bool(true)),
        failed: p.get("failed") == Some(&Value::Bool(true)),
    }
}

// Reads the id of the game whose loader settings changed.
pub fn mod_ini_changed(p: &Value) -> String {
    string(&p["gameId"])
}

// Reads the id of the game whose mod status changed, or none without one.
pub fn mods_status_changed(p: &Value) -> Option<String> {
    p.get("gameId").and_then(Value::as_str).filter(|id| !id.is_empty()).map(str::to_string)
}

// ------------ GameBanana Client ------------
// Talks to the backend to browse GameBanana: the mod feed, categories, mod pages, update checks, and installing a mod
// from a link.

// ------------ Feed and Pages ------------
// A page of the feed with its paging, the categories, a mod's own page, and what a failed feed tells the user.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GameBananaMod {
    pub id: i64,
    pub name: String,
    pub profile_url: Option<String>,
    pub version: Option<String>,
    pub updated_at: Option<f64>,
    pub likes: f64,
    pub views: f64,
    pub category: Option<String>,
    pub submitter: Option<String>,
    pub thumbnail_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GameBananaFile {
    pub id: i64,
    pub file_name: String,
    pub size_bytes: f64,
    pub version: Option<String>,
    pub description: Option<String>,
    pub av_result: String,
    pub installable: bool,
    pub date_added: Option<f64>,
    pub family: Option<String>,
}

vocab!(GameBananaSort {
    Relevance = "relevance",
    #[default]
    New = "new",
    Updated = "updated",
    Likes = "likes",
    Views = "views",
    Downloads = "downloads",
});

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct GameBananaCategory {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GameBananaImage {
    pub url: String,
    pub thumb_url: String,
    pub hero_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct GameBananaProfile {
    pub id: i64,
    pub name: String,
    pub profile_url: Option<String>,
    pub version: Option<String>,
    pub likes: f64,
    pub views: f64,
    pub updated_at: Option<f64>,
    pub submitter: Option<String>,
    pub category: Option<String>,
    pub tagline: Option<String>,
    pub description: String,
    pub images: Vec<GameBananaImage>,
    pub files: Vec<GameBananaFile>,
    pub files_error: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FeedPage {
    pub mods: Vec<GameBananaMod>,
    pub total_pages: f64,
    pub has_more: bool,
    pub matches: f64,
    pub total_matches: f64,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FeedQuery {
    pub page: u32,
    pub sort: GameBananaSort,
    pub query: String,
    pub category: Option<i64>,
    pub per_page: u32,
}

// Builds the backend arguments for a feed page, sending category zero when none is picked.
pub fn feed_args(game: GameId, q: &FeedQuery) -> Vec<Value> {
    vec![
        json!(game.as_str()),
        json!(q.page),
        json!(q.sort.as_str()),
        json!(q.query),
        json!(q.category.unwrap_or(0)),
        json!(q.per_page),
    ]
}

// Reads a feed page and its paging from the reply, or returns the backend's error.
pub fn feed_page(reply: &Reply, page: u32) -> Result<FeedPage, String> {
    if !reply.ok() {
        return Err(reply.error().unwrap_or_default());
    }
    let number = |name: &str| reply.get::<f64>(name);
    let total_pages = number("totalPages").unwrap_or(1.0);
    Ok(FeedPage {
        mods: reply.value().get("mods").map(parse).unwrap_or_default(),
        total_pages,
        has_more: reply.get::<bool>("hasMore").unwrap_or(f64::from(page) < total_pages),
        matches: number("matches").unwrap_or(0.0),
        total_matches: number("totalMatches").unwrap_or(0.0),
        truncated: reply.get::<bool>("truncated") == Some(true),
    })
}

// Asks the backend for one page of a game's GameBanana mod feed.
pub fn game_banana_feed(
    cx: &mut Cx<'_>,
    game: GameId,
    q: FeedQuery,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<FeedPage, String>) + 'static,
) {
    let (args, page) = (feed_args(game, &q), q.page);
    call(cx, "gamebanana-feed", args, move |cx, screens, reply| then(cx, screens, feed_page(&reply, page)));
}

#[derive(Clone, Debug, PartialEq)]
pub struct FeedError {
    pub title: String,
    pub text: String,
}

// Tells whether an error names an HTTP 429 or 5xx status, meaning GameBanana is busy.
fn http_busy(error: &str) -> bool {
    error.match_indices("HTTP ").any(|(at, _)| {
        let code = &error.as_bytes()[at + 5..];
        code.starts_with(b"429") || (code.len() >= 3 && code[0] == b'5' && code[1..3].iter().all(u8::is_ascii_digit))
    })
}

// Returns the title and text a failed feed shows, for unreachable, busy or other errors.
pub fn feed_error_text(error: &str) -> FeedError {
    let lower = error.to_lowercase();
    let unreachable = lower.starts_with("request error") || lower.contains("timed out");
    if error.is_empty() || unreachable || lower.contains("error sending request") {
        return FeedError { title: t("ipc.gamebanana.unreachable.title"), text: t("ipc.gamebanana.unreachable.text") };
    }
    if http_busy(error) || error.contains("Invalid JSON") || error.contains("empty response") {
        return FeedError { title: t("ipc.gamebanana.loadFailed"), text: t("ipc.gamebanana.busy") };
    }
    FeedError { title: t("ipc.gamebanana.loadFailed"), text: error.to_string() }
}

// Reads the category list from a reply, or an empty list when the call failed.
pub fn categories(reply: Option<&Reply>) -> Vec<GameBananaCategory> {
    let listed = reply.filter(|reply| reply.ok()).and_then(|reply| reply.value().get("categories"));
    listed.map(parse).unwrap_or_default()
}

// Asks the backend for a game's GameBanana mod categories.
pub fn game_banana_categories(
    cx: &mut Cx<'_>,
    game: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Vec<GameBananaCategory>) + 'static,
) {
    read(cx, "gamebanana-categories", vec![json!(game.as_str())], move |cx, screens, reply| {
        then(cx, screens, categories(reply.as_ref()));
    });
}

// Asks the backend for a mod's GameBanana page, giving nothing when it failed.
pub fn game_banana_mod_profile(
    cx: &mut Cx<'_>,
    mod_id: i64,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<GameBananaProfile>) + 'static,
) {
    let label = Some("actions.failed.loadMod");
    action(cx, label, "gamebanana-mod-profile", vec![json!(mod_id)], move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().map(|reply| parse(reply.value())));
    });
}

// ------------ Updates ------------
// Filling in missing thumbnails, which installed mods have a newer file, and updating one.

// Returns how many thumbnails the backfill filled in, zero when the reply says nothing.
pub fn backfilled(reply: Option<&Reply>) -> f64 {
    reply.and_then(|reply| reply.get::<f64>("updated")).unwrap_or(0.0)
}

// Asks the backend to fill in missing thumbnails for a game's installed mods.
pub fn backfill_mod_thumbnails(
    cx: &mut Cx<'_>,
    game: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, f64) + 'static,
) {
    read(cx, "gamebanana-backfill-thumbnails", vec![json!(game)], move |cx, screens, reply| {
        then(cx, screens, backfilled(reply.as_ref()));
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModUpdate {
    pub mod_id: String,
    pub name: String,
    pub file_id: i64,
    pub version: Option<String>,
    pub removed: bool,
}

// Reads which installed mods have a newer file, or nothing when the check failed.
pub fn mod_updates(reply: Option<&Reply>) -> Option<Vec<ModUpdate>> {
    let reply = reply.filter(|reply| !reply.failed())?;
    Some(reply.value().get("updates").map(parse).unwrap_or_default())
}

// Asks the backend which of a game's installed mods have updates, forcing a fresh check if asked.
pub fn check_mod_updates(
    cx: &mut Cx<'_>,
    game: &str,
    force: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<ModUpdate>>) + 'static,
) {
    read(cx, "check-mod-updates", vec![json!(game), json!(force)], move |cx, screens, reply| {
        then(cx, screens, mod_updates(reply.as_ref()));
    });
}

// Builds the backend arguments for updating one installed mod.
pub fn update_args(game: GameId, mod_id: &str, file_id: Option<i64>) -> Vec<Value> {
    vec![json!(game.as_str()), json!(mod_id), json!(file_id)]
}

// Updates an installed mod from GameBanana and gives back its folder name when it worked.
pub fn update_game_banana_mod(
    cx: &mut Cx<'_>,
    game: GameId,
    mod_id: &str,
    file_id: Option<i64>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let args = update_args(game, mod_id, file_id);
    action(cx, Some("actions.failed.updateMod"), "update-gamebanana-mod", args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().and_then(|reply| reply.get::<String>("folderName")));
    });
}

// ------------ Installing ------------
// What an install is called, putting a mod in from GameBanana, and stopping a download.

// Returns what an install is called, adding the file's name when the mod has several files.
pub fn install_label(mod_name: &str, file_count: usize, file_name: &str) -> String {
    if file_count < 2 {
        return mod_name.to_string();
    }
    let base = match file_name.rfind('.') {
        Some(dot) if dot + 1 < file_name.len() => &file_name[..dot],
        _ => file_name,
    };
    let base = base.trim();
    if base.is_empty() {
        mod_name.to_string()
    } else {
        format!("{mod_name} ({base})")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ModInstall {
    Installed { installed: Vec<String>, already_installed: bool },
    Cancelled,
    Failed(String),
}

// Reads whether a mod install finished, was cancelled or failed, with its reason.
pub fn mod_install(reply: &Reply) -> ModInstall {
    if reply.ok() {
        let installed = reply.get::<Vec<String>>("installed").unwrap_or_default();
        return ModInstall::Installed {
            installed,
            already_installed: reply.get::<bool>("alreadyInstalled") == Some(true),
        };
    }
    if reply.cancelled() {
        return ModInstall::Cancelled;
    }
    ModInstall::Failed(reply.error_or("ipc.gamebanana.installUnfinished"))
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstallRequest {
    pub mod_id: i64,
    pub file_id: i64,
    pub mod_name: String,
    pub thumbnail_url: Option<String>,
}

// Builds the backend arguments for installing a mod file from GameBanana.
pub fn install_args(game: GameId, request: &InstallRequest) -> Vec<Value> {
    vec![
        json!(game.as_str()),
        json!(request.mod_id),
        json!(request.file_id),
        json!(request.mod_name),
        json!(request.thumbnail_url),
    ]
}

// Installs a mod file from GameBanana for a game and reports how it went.
pub fn install_game_banana_mod(
    cx: &mut Cx<'_>,
    game: GameId,
    request: &InstallRequest,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, ModInstall) + 'static,
) {
    let args = install_args(game, request);
    call(cx, "install-gamebanana-mod", args, move |cx, screens, reply| then(cx, screens, mod_install(&reply)));
}

// Stops a game's GameBanana mod download that is under way.
pub fn cancel_game_banana_install(cx: &mut Cx<'_>, game: GameId) {
    let label = Some("actions.failed.cancelModDownload");
    action(cx, label, "cancel-gamebanana-install", vec![json!(game.as_str())], |_, _, _| {});
}

// ------------ Overlay Bridge ------------
// Typed calls and readers for the overlay: its shortcuts, audio tracks and capture folder, its status, the Discord
// apps Rich Presence can show on, and the screenshots and clips it took.

// ------------ Overlay ------------
// Overlay shortcuts and audio tracks named from the UI's own strings, the overlay's config and status, capture
// support, and the capture folder.

const HOTKEY_LABELS: [(&str, &str); 4] = [
    ("overlayHotkey", "overlay.hotkeys.open"),
    ("overlayShotHotkey", "overlay.hotkeys.screenshot"),
    ("overlayRecHotkey", "overlay.hotkeys.record"),
    ("overlayReplayHotkey", "overlay.hotkeys.replay"),
];

const TRACK_LABELS: [(&str, &str); 4] = [
    ("desktop", "overlay.tracks.desktop"),
    ("mic", "overlay.tracks.mic"),
    ("game", "overlay.tracks.game"),
    ("discord", "overlay.tracks.discord"),
];

const CAPTURE_TRACK_LABELS: [(&str, &str); 4] = [
    ("desktop", "overlay.tracks.desktop"),
    ("mic", "overlay.tracks.mic"),
    ("game", "overlay.tracks.gameOnly"),
    ("discord", "overlay.tracks.discordOnly"),
];

// Names a known option from the UI's own strings, else keeps the label the backend sent.
fn option_label(labels: &[(&str, &str)], id: &str, label: &str) -> String {
    labels.iter().find(|(known, _)| *known == id).map_or_else(|| label.to_string(), |(_, key)| t(key))
}

// Names an overlay shortcut from the UI's own strings, else keeps the backend's label.
pub fn hotkey_label(id: &str, label: &str) -> String {
    option_label(&HOTKEY_LABELS, id, label)
}

// Names an overlay audio track from the UI's own strings, else keeps the backend's label.
pub fn audio_track_label(id: &str, label: &str) -> String {
    option_label(&TRACK_LABELS, id, label)
}

// Names an audio track as the captures tab shows it, else keeps the backend's label.
pub fn capture_track_label(id: &str, label: &str) -> String {
    option_label(&CAPTURE_TRACK_LABELS, id, label)
}

const PER_APP_TRACKS: [&str; 2] = ["game", "discord"];

// Turns one audio track on or off, dropping the desktop track and per-app tracks for each other.
pub fn toggled_audio_tracks(selected: &[String], id: &str) -> Vec<String> {
    if selected.iter().any(|track| track == id) {
        return selected.iter().filter(|track| *track != id).cloned().collect();
    }
    let next = selected.iter().cloned().chain(std::iter::once(id.to_string()));
    if id == "desktop" {
        return next.filter(|track| !PER_APP_TRACKS.contains(&track.as_str())).collect();
    }
    if PER_APP_TRACKS.contains(&id) {
        return next.filter(|track| track != "desktop").collect();
    }
    next.collect()
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct OverlayHotkey {
    pub id: String,
    pub label: String,
    pub accelerator: String,
    pub default: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct OverlayAudioTrack {
    pub id: String,
    pub label: String,
    pub available: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct OverlayRecEstimate {
    pub bits_per_pixel: HashMap<String, f64>,
    pub modern_codec_factor: f64,
    pub min_bps: f64,
    pub max_bps: f64,
    pub audio_bps: f64,
    pub source_width: f64,
    pub source_height: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct OverlayConfig {
    pub hotkeys: Vec<OverlayHotkey>,
    pub audio_tracks: Vec<OverlayAudioTrack>,
    pub selected_audio_tracks: Vec<String>,
    pub per_app_audio: bool,
    pub capture_folder: String,
    pub capture_folder_is_default: bool,
    pub launch_action: String,
    pub rec_estimate: Option<OverlayRecEstimate>,
    pub replay_game: Option<String>,
    pub instant_replay: bool,
}

// Reads the overlay's shortcuts, audio tracks and capture folder, or none when the read fails.
pub fn get_overlay_config(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<OverlayConfig>) + 'static,
) {
    read(cx, "get-overlay-config", vec![], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| parse(reply.value())));
    });
}

#[derive(Clone, Debug, PartialEq)]
pub struct HotkeySaved {
    pub ok: bool,
    pub warning: Option<String>,
    pub error: Option<String>,
}

// Saves an overlay shortcut and hands back whether it took, with any warning or error.
pub fn set_overlay_hotkey(
    cx: &mut Cx<'_>,
    id: &str,
    accelerator: &str,
    quiet: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, HotkeySaved) + 'static,
) {
    let label = (!quiet).then_some("actions.failed.changeShortcut");
    action(cx, label, "set-overlay-hotkey", vec![json!(id), json!(accelerator)], move |cx, screens, reply| {
        let warning = reply.get::<String>("warning");
        then(cx, screens, HotkeySaved { ok: reply.ok(), warning, error: reply.error() });
    });
}

// Pauses or resumes the overlay's shortcuts, ignoring the reply.
pub fn suspend_overlay_hotkeys(cx: &mut Cx<'_>, on: bool) {
    read(cx, "suspend-overlay-hotkeys", vec![json!(on)], |_, _, _| {});
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct HudFeedback {
    pub event: Option<String>,
    pub payload: Option<Map<String, Value>>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct OverlayStatus {
    pub state: Option<String>,
    pub error: Option<String>,
    pub unregistered: Vec<String>,
    pub invalid: Vec<String>,
    pub window_error: Option<String>,
    pub game_id: Option<String>,
    pub session_started_ms: Option<f64>,
    pub recording: bool,
    pub recording_since_ms: Option<f64>,
    pub hud_feedback: Option<HudFeedback>,
}

// Reads an overlay status payload, or none when it is not an object.
pub fn overlay_status(p: &Value) -> Option<OverlayStatus> {
    p.is_object().then(|| parse(p))
}

// Reads the overlay's current status, handing the caller none when the read fails.
pub fn get_overlay_status(
    cx: &mut Cx<'_>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<OverlayStatus>) + 'static,
) {
    read(cx, "get-overlay-status", vec![], move |cx, screens, reply| {
        then(cx, screens, reply.and_then(|reply| overlay_status(reply.value())));
    });
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureSupport {
    pub supported: bool,
    pub recording_supported: bool,
}

// Reads whether captures work, treating recording as supported unless told otherwise.
pub fn capture_support(raw: Option<&Value>) -> CaptureSupport {
    let flag = |name: &str| raw.and_then(|raw| raw.get(name));
    CaptureSupport {
        supported: flag("supported") == Some(&Value::Bool(true)),
        recording_supported: flag("recordingSupported") != Some(&Value::Bool(false)),
    }
}

// Reads whether screenshots and recording are supported and hands the answer to the caller.
pub fn get_capture_support(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureSupport) + 'static) {
    read(cx, "overlay-capture-status", vec![], move |cx, screens, reply| {
        then(cx, screens, capture_support(reply.as_ref().map(Reply::value)));
    });
}

// Closes the in-game overlay without reporting a failure.
pub fn close_overlay(cx: &mut Cx<'_>) {
    action(cx, None, "overlay-toggle", vec![json!("close")], |_, _, _| {});
}

// Picks a new capture folder or resets it to the default, handing back the folder now in use.
fn capture_folder(
    cx: &mut Cx<'_>,
    label: &'static str,
    pick: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let args = vec![if pick { json!("pick") } else { Value::Null }];
    action(cx, Some(label), "set-overlay-capture-folder", args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().and_then(|reply| reply.get("path")));
    });
}

// Lets the player choose a new capture folder and hands back the folder now in use.
pub fn choose_capture_folder(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    capture_folder(cx, "actions.failed.changeCapturesFolder", true, then);
}

// Puts the capture folder back to the default and hands back the folder now in use.
pub fn reset_capture_folder(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    capture_folder(cx, "actions.failed.resetCapturesFolder", false, then);
}

// Opens the folder screenshots and clips are saved in.
pub fn open_capture_folder(cx: &mut Cx<'_>) {
    action(cx, Some("actions.failed.openCapturesFolder"), "open-capture-folder", vec![], |_, _, _| {});
}

// ------------ Discord ------------
// The Discord apps signed in on this PC, for picking which account Rich Presence shows on.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct DiscordClient {
    pub id: String,
    pub name: String,
    pub tag: String,
    pub avatar: String,
}

// Lists the Discord apps signed in on this PC, checking again when forced, or none on failure.
pub fn discord_clients(
    cx: &mut Cx<'_>,
    force: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Vec<DiscordClient>) + 'static,
) {
    read(cx, "discord-clients", vec![json!(force)], move |cx, screens, reply| {
        let clients = reply.filter(Reply::ok).and_then(|reply| reply.value().get("clients").map(parse));
        then(cx, screens, clients.unwrap_or_default());
    });
}

// ------------ Captures ------------
// Listing, revealing, copying, marking as favourite and deleting screenshots and clips, and the events that say the
// list changed.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaKind {
    #[default]
    Screenshot,
    Clip,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MediaItem {
    pub path: String,
    pub kind: MediaKind,
    pub game_id: Option<String>,
    pub name: String,
    pub size_bytes: f64,
    pub taken_at: f64,
    pub thumb_path: Option<String>,
    pub favourite: bool,
    pub duration_ms: Option<f64>,
    pub read_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CaptureList {
    pub ok: bool,
    pub items: Vec<MediaItem>,
    pub folder: String,
    pub error: Option<String>,
    pub truncated: bool,
}

// Reads one screenshot or clip, or none when it has no path, defaulting the other fields.
pub fn as_media_item(raw: &Value) -> Option<MediaItem> {
    let m = rec(raw)?;
    let path = m.get("path")?.as_str()?;
    let field = |name: &str| m.get(name).unwrap_or(&Value::Null);
    let taken_at = field("takenAt").as_str().and_then(|at| DateTime::parse_from_rfc3339(at).ok());
    Some(MediaItem {
        path: path.to_string(),
        kind: if field("kind").as_str() == Some("clip") { MediaKind::Clip } else { MediaKind::Screenshot },
        game_id: str_or_null(field("gameId")),
        name: string(field("name")),
        size_bytes: num(field("sizeBytes"), 0.0),
        taken_at: taken_at.map_or(0.0, |at| at.timestamp_millis() as f64),
        thumb_path: str_or_null(field("thumbPath")),
        favourite: field("favourite").as_bool() == Some(true),
        duration_ms: field("durationMs").as_f64().filter(|ms| *ms > 0.0),
        read_only: field("readOnly").as_bool() == Some(true),
    })
}

// Reads the capture list into its items and folder, or keeps the error when it failed.
pub fn capture_list(reply: Result<Reply, String>) -> CaptureList {
    match reply {
        Err(error) => CaptureList { ok: false, error: Some(error), ..CaptureList::default() },
        Ok(reply) => {
            let captures = reply.value().get("captures").and_then(Value::as_array).into_iter().flatten();
            CaptureList {
                ok: true,
                items: captures.filter_map(as_media_item).collect(),
                folder: string(&reply.value()["folder"]),
                error: None,
                truncated: reply.value()["truncated"].as_bool() == Some(true),
            }
        }
    }
}

// Lists the screenshots and clips in the capture folder and hands them to the caller.
pub fn list_captures(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureList) + 'static) {
    call(cx, "overlay-list-captures", vec![], move |cx, screens, reply| {
        then(cx, screens, capture_list(reply.checked("ipc.captures.readFailed")));
    });
}

// Tells whether a changed settings key is the capture folder.
fn is_capture_folder_key(key: &Value) -> bool {
    matches!(key.as_str(), Some("overlayCaptureFolder" | "behavior.overlayCaptureFolder"))
}

// Tells whether an event means the capture list should be read again.
pub fn captures_changed(name: &str, payload: &Value) -> bool {
    match name {
        "overlay-capture"
        | "overlay-record-stopped"
        | "overlay-capture-deleted"
        | "overlay-capture-added"
        | "overlay-replay-saved"
        | "overlay-thumbs-ready" => true,
        "settings-changed" => payload.get("key").is_some_and(is_capture_folder_key),
        _ => false,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CaptureDone {
    pub ok: bool,
    pub error: Option<String>,
}

// Deletes one capture and tells the caller whether it worked, with the error if not.
pub fn delete_capture(
    cx: &mut Cx<'_>,
    path: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureDone) + 'static,
) {
    call(cx, "overlay-delete-capture", vec![json!(path)], move |cx, screens, reply| {
        let done = match reply.checked("ipc.captures.deleteFailed") {
            Ok(_) => CaptureDone { ok: true, error: None },
            Err(error) => CaptureDone { ok: false, error: Some(error) },
        };
        then(cx, screens, done);
    });
}

// Runs a command on one capture, reporting a failure unless asked to stay quiet.
fn capture_action(
    cx: &mut Cx<'_>,
    label: &'static str,
    channel: &'static str,
    path: &str,
    quiet: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureDone) + 'static,
) {
    action(cx, (!quiet).then_some(label), channel, vec![json!(path)], move |cx, screens, reply| {
        then(cx, screens, CaptureDone { ok: !reply.failed(), error: reply.error() });
    });
}

// Cuts a clip between two times into a new clip beside it and tells the caller whether it worked.
pub fn trim_clip(
    cx: &mut Cx<'_>,
    path: &str,
    start_ms: u32,
    end_ms: u32,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureDone) + 'static,
) {
    let args = vec![json!(path), json!(start_ms), json!(end_ms)];
    action(cx, Some("gallery.viewer.cutFailed"), "overlay-trim-clip", args, move |cx, screens, reply| {
        then(cx, screens, CaptureDone { ok: !reply.failed(), error: reply.error() });
    });
}

// Shows one capture in its folder, reporting a failure unless asked to stay quiet.
pub fn reveal_capture(
    cx: &mut Cx<'_>,
    path: &str,
    quiet: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, CaptureDone) + 'static,
) {
    capture_action(cx, "actions.failed.showInFolder", "overlay-reveal-capture", path, quiet, then);
}

// Marks captures as favourites or clears the mark, and tells the caller whether it worked.
pub fn set_favourite(
    cx: &mut Cx<'_>,
    paths: &[String],
    on: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = vec![json!(paths), json!(on)];
    action(cx, Some("actions.failed.favourite"), "overlay-set-favourite", args, move |cx, screens, reply| {
        then(cx, screens, reply.ok());
    });
}

// Copies the captures to the clipboard and tells the caller whether it worked.
pub fn copy_captures(cx: &mut Cx<'_>, paths: &[String], then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    action(
        cx,
        Some("actions.failed.copy"),
        "overlay-copy-captures",
        vec![json!(paths)],
        move |cx, screens, reply| {
            then(cx, screens, reply.ok());
        },
    );
}

// ------------ Shader Bridge ------------
// The shader pre-compilation calls into the backend: each game's compile status, the compile queue and its controls,
// the live progress of the compile that is running, and how the check for shared shaders on peebify.net went.

// ------------ Words ------------
// Every word the backend uses for a shader state, each read with its own default when it is missing or unknown.

vocab!(ShaderPhase {
    #[default]
    Idle = "idle",
    Scanning = "scanning",
    Compiling = "compiling",
    Finishing = "finishing",
    Handing = "handing",
    Done = "done",
    Stopped = "stopped",
    Error = "error",
});

vocab!(ShaderReason {
    #[default]
    Game = "game",
    NotDirectX = "notDirectX",
    NeedsRecording = "needsRecording",
    Gpu = "gpu",
    NotInstalled = "notInstalled",
    CacheOff = "cacheOff",
    CacheMissing = "cacheMissing",
});

vocab!(ShaderVendor {
    Nvidia = "nvidia",
    Amd = "amd",
    Intel = "intel",
    #[default]
    Other = "other",
});

vocab!(ShaderJobKind {
    #[default]
    Compile = "compile",
    Scan = "scan",
});

vocab!(ShaderQueueSource {
    #[default]
    Manual = "manual",
    Background = "background",
    Now = "now",
});

vocab!(ShaderWaitingFor {
    #[default]
    Start = "start",
    Idle = "idle",
    Battery = "battery",
    Paused = "paused",
    Game = "game",
    Disabled = "disabled",
    Busy = "busy",
    NoCard = "noCard",
    Disk = "disk",
    Turn = "turn",
});

vocab!(ShaderOutcome {
    Done = "done",
    Nothing = "nothing",
    Stopped = "stopped",
    #[default]
    Failed = "failed",
    Unsupported = "unsupported",
    Scanned = "scanned",
});

vocab!(ShaderCoverage {
    Files = "files",
    Partial = "partial",
    Recording = "recording",
    #[default]
    None = "none",
});

vocab!(ShaderCacheVerdict {
    #[default]
    Gone = "gone",
    PartGone = "partGone",
    OverLimit = "overLimit",
    Full = "full",
    GameFull = "gameFull",
    Missed = "missed",
});

vocab!(ShaderStatusCode {
    #[default]
    Unsupported = "unsupported",
    NeedsRecording = "needsRecording",
    Ready = "ready",
    Stale = "stale",
    Compiled = "compiled",
});

vocab!(ShaderWhy {
    #[default]
    Game = "game",
    NotDirectX = "notDirectX",
    NeedsRecording = "needsRecording",
    Gpu = "gpu",
    NotInstalled = "notInstalled",
    CacheOff = "cacheOff",
    CacheMissing = "cacheMissing",
    LastFailed = "lastFailed",
    Unfinished = "unfinished",
    NotPlanned = "notPlanned",
    NothingFound = "nothingFound",
    NeverCompiled = "neverCompiled",
    Driver = "driver",
    Api = "api",
    Damaged = "damaged",
    CacheGone = "cacheGone",
    CachePartlyGone = "cachePartlyGone",
    CacheMissed = "cacheMissed",
    New = "new",
    CanCompileMore = "canCompileMore",
    PlanChanged = "planChanged",
    Unreached = "unreached",
    NotReached = "notReached",
    CloseFirst = "closeFirst",
    RunOnce = "runOnce",
    TooBig = "tooBig",
    CacheFull = "cacheFull",
    GameCacheFull = "gameCacheFull",
    Partly = "partly",
    NewBelow = "newBelow",
});

vocab!(ShaderRecordBlock {
    NotDirectX = "notDirectX",
    Gpu = "gpu",
    Protected = "protected",
    #[default]
    Blocked = "blocked",
});

vocab!(ShaderTraversalBlock {
    NotDx12 = "notDx12",
    Gpu = "gpu",
    Protected = "protected",
    #[default]
    Blocked = "blocked",
});

vocab!(ShaderRecorderPhase {
    #[default]
    Waiting = "waiting",
    Attaching = "attaching",
    Attached = "attached",
    Recording = "recording",
    Full = "full",
    Failed = "failed",
    Stopped = "stopped",
});

vocab!(ShaderFailureCode {
    DataFolderMissing = "dataFolderMissing",
    CompilerMissing = "compilerMissing",
    CompilerStart = "compilerStart",
    CompilerSilent = "compilerSilent",
    CompilerCrashed = "compilerCrashed",
    StoppedAtStart = "stoppedAtStart",
    LargePages = "largePages",
    DriverCrashed = "driverCrashed",
    DriverHung = "driverHung",
    Prepare = "prepare",
    PackWrite = "packWrite",
    StateWrite = "stateWrite",
    ReadFailed = "readFailed",
    Device = "device",
    DriverRejectedAll = "driverRejectedAll",
    CantBuildAll = "cantBuildAll",
    PlanTime = "planTime",
    PlanMemory = "planMemory",
    NothingToCompile = "nothingToCompile",
    NoCacheFile = "noCacheFile",
    #[default]
    Other = "other",
});

vocab!(ShaderRecordedStatus {
    Modded = "modded",
    AntiCheat = "anti-cheat",
    Unchecked = "unchecked",
    KeptOut = "kept-out",
    Missing = "missing",
    NoPipelines = "no-pipelines",
    Recorded = "recorded",
    Full = "full",
    NothingNew = "nothing-new",
    Stopped = "stopped",
    HelperExited = "helper-exited",
    #[default]
    Failed = "failed",
    NotHooked = "not-hooked",
    NotStarted = "not-started",
    NotAttached = "not-attached",
    TooShort = "too-short",
});

vocab!(CloudState {
    Synced = "synced",
    Checking = "checking",
    Offline = "offline",
    Unavailable = "unavailable",
    #[default]
    Off = "off",
    Paused = "paused",
    Waiting = "waiting",
    Error = "error",
});

vocab!(ShaderEngine {
    #[default]
    Unity = "unity",
    Unreal = "unreal",
});

vocab!(ShaderBackground {
    #[default]
    Ask = "ask",
    Idle = "idle",
    Off = "off",
});

vocab!(ShaderCacheMode {
    #[default]
    Default = "default",
    Unlimited = "unlimited",
    Off = "off",
    Size = "size",
});

// ------------ Jobs And The Queue ------------
// The compile or scan that is running, the queue's items and what it finished.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderJob {
    pub game_id: String,
    pub kind: ShaderJobKind,
    pub phase: ShaderPhase,
    pub done: f64,
    pub total: f64,
    pub rate: f64,
    pub eta: f64,
    pub prelaunch: bool,
    pub workers: Option<f64>,
    pub threads: Option<f64>,
    pub refused: Option<f64>,
    pub stalled_secs: Option<f64>,
    pub skipped: Option<f64>,
    pub exe_name: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderQueueItem {
    pub game_id: String,
    pub kind: ShaderJobKind,
    pub then_compile: bool,
    pub source: ShaderQueueSource,
    pub running: bool,
    pub estimate_secs: Option<f64>,
    pub cache_bytes: Option<f64>,
    pub cache_estimate: Option<f64>,
    pub cache_growth: Option<f64>,
    pub cache_capped: bool,
    pub waiting_for: Option<ShaderWaitingFor>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderFinishedScan {
    pub files: f64,
    pub with_shaders: f64,
    pub blobs: f64,
    pub unreadable: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderFinishedItem {
    pub game_id: String,
    pub outcome: ShaderOutcome,
    pub code: Option<String>,
    pub kind: Option<ShaderJobKind>,
    pub source: Option<ShaderQueueSource>,
    pub prelaunch: bool,
    pub scan: Option<ShaderFinishedScan>,
    pub done: f64,
    pub total: f64,
    pub refused: f64,
    pub skipped: f64,
    pub secs: Option<f64>,
    pub at_ms: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderQueueState {
    pub started: bool,
    pub paused: bool,
    pub head: Option<String>,
    pub total_estimate_secs: f64,
    pub items: Vec<ShaderQueueItem>,
    pub finished: Vec<ShaderFinishedItem>,
}

// ------------ Game Status ------------
// What the backend knows about one game's shaders: the verdict and why, the counts, the caches, the recorder and the
// shared shaders.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderRecorder {
    pub phase: ShaderRecorderPhase,
    pub hooked: bool,
    pub total: f64,
    pub new_shaders: f64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderTraversalRun {
    pub active: bool,
    pub placed: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderWhyVars {
    pub done: Option<f64>,
    pub total: Option<f64>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub count: Option<f64>,
    pub refused: Option<f64>,
    pub items: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderScan {
    pub files: f64,
    pub files_with_shaders: f64,
    pub unreadable: f64,
    pub blobs: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderCompileCounts {
    pub items: f64,
    pub created: f64,
    pub refused: f64,
    pub unbuilt: f64,
    pub crashed: f64,
    pub hung: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderLastCompile {
    pub at_ms: Option<f64>,
    pub secs: Option<f64>,
    pub driver_version: Option<String>,
    pub api: Option<String>,
    pub cache_bytes: Option<f64>,
    pub counts: Option<ShaderCompileCounts>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderKept {
    pub bytes: f64,
    pub outside: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderGameCloud {
    pub entries: f64,
    pub mine: Option<f64>,
    pub foreign: Option<f64>,
    pub have: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderGameStatus {
    pub game_id: String,
    pub engine: Option<ShaderEngine>,
    pub supported: bool,
    pub reason: Option<ShaderReason>,
    pub ready: bool,
    pub plan_stale: bool,
    pub status: ShaderStatusCode,
    pub why: Option<ShaderWhy>,
    pub why_vars: ShaderWhyVars,
    pub api: String,
    pub enabled: bool,
    pub mods_active: bool,
    pub ray_tracing_objects: f64,
    pub shaders: f64,
    pub items: f64,
    pub pending: f64,
    pub compiled: f64,
    pub unsupported: f64,
    pub refused: Option<f64>,
    pub crashed: f64,
    pub hung: Option<f64>,
    pub left_out: f64,
    pub recorded_only: bool,
    pub coverage_percent: Option<f64>,
    pub last_compile_ms: Option<f64>,
    pub last_compile: Option<ShaderLastCompile>,
    pub last_compile_secs: Option<f64>,
    pub estimate_secs: Option<f64>,
    pub job: Option<ShaderJob>,
    pub cache_bytes: Option<f64>,
    pub cache_on_disk: Option<f64>,
    pub windows_cache_bytes: Option<f64>,
    pub cache_estimate: Option<f64>,
    pub cache_verdict: Option<ShaderCacheVerdict>,
    pub own_cache: bool,
    pub kept: Option<ShaderKept>,
    pub scan: Option<ShaderScan>,
    pub coverage: ShaderCoverage,
    pub recordable: bool,
    pub record_block: Option<ShaderRecordBlock>,
    pub record_enabled: bool,
    pub record_again: bool,
    pub recorded: f64,
    pub recorder_missed: bool,
    pub traversal_block: Option<ShaderTraversalBlock>,
    pub traversal_enabled: bool,
    pub traversal_run: Option<ShaderTraversalRun>,
    pub shared: f64,
    pub shared_pipelines: f64,
    pub recording_bytes: f64,
    pub recording_aside_bytes: f64,
    pub shared_bytes: f64,
    pub library_bytes: f64,
    pub recorder: Option<ShaderRecorder>,
    pub recorder_stays: bool,
    pub cloud: Option<ShaderGameCloud>,
}

// ------------ Overview ------------
// The whole Shaders page in one read: the card, the driver's cache and its limit, Windows' cleanup of compiled shaders,
// threads and memory, the queue, every game and the shared shaders.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct CloudStatus {
    pub state: CloudState,
    pub retry_at_ms: Option<f64>,
    pub have: f64,
    pub uploading: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderCacheLimit {
    pub raw: f64,
    pub is_default: bool,
    pub bytes: Option<f64>,
    pub off: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderCleanup {
    pub present: bool,
    pub kept: bool,
    pub clears: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderGpu {
    pub vendor: ShaderVendor,
    pub name: String,
    pub driver_version: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderCache {
    pub used_bytes: f64,
    pub free_bytes: Option<f64>,
    pub link_missing: Option<String>,
    pub limit: Option<ShaderCacheLimit>,
    pub can_change: bool,
    pub fixed_cap_bytes: Option<f64>,
    pub cap_used_bytes: Option<f64>,
    pub game_cap_bytes: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderAutoCount {
    pub auto: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderThreads {
    pub auto: f64,
    pub max: f64,
    pub background: ShaderAutoCount,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderMemory {
    pub auto: f64,
    pub max: f64,
    pub ram_gb: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderOverview {
    pub gpu: Option<ShaderGpu>,
    pub cache: ShaderCache,
    pub cleanup: Option<ShaderCleanup>,
    pub threads: ShaderThreads,
    pub memory: ShaderMemory,
    pub queue: ShaderQueueState,
    pub games: Vec<ShaderGameStatus>,
    pub cloud: CloudStatus,
}

// ------------ Calls ------------
// Reading the overview, the cache limit and Windows' cleanup, compiling, and the queue's controls.

// Reads the shader overview quietly, asking the backend to measure afresh when told to, or nothing.
pub fn get_shader_overview(
    cx: &mut Cx<'_>,
    fresh: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ShaderOverview>) + 'static,
) {
    let args = if fresh { vec![json!({ "fresh": true })] } else { Vec::new() };
    read(cx, "shaders-overview", args, move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| parse(reply.value())));
    });
}

// Sets the driver's shader cache limit and hands back the reply or the failure text.
pub fn set_shader_cache_limit(
    cx: &mut Cx<'_>,
    mode: ShaderCacheMode,
    gigabytes: Option<f64>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<Reply, String>) + 'static,
) {
    call(cx, "shaders-set-cache-limit", vec![json!(mode.as_str()), json!(gigabytes)], move |cx, screens, r| {
        then(cx, screens, r.checked("actions.failed.setShaderCacheLimit"));
    });
}

// Sets whether Windows' disk cleanup keeps the shader cache and hands back the reply or the failure.
pub fn set_shader_cleanup(
    cx: &mut Cx<'_>,
    keep: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<Reply, String>) + 'static,
) {
    call(cx, "shaders-set-cleanup", vec![json!(keep)], move |cx, screens, reply| {
        then(cx, screens, reply.checked("actions.failed.setShaderCleanup"));
    });
}

// Calls a shader action, telling about a failure under the label, and hands back whether it worked.
fn ok_call(
    cx: &mut Cx<'_>,
    label: Option<&'static str>,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    action(cx, label, channel, args, move |cx, screens, reply| then(cx, screens, reply.ok()));
}

// Starts compiling the given games right away and hands back whether the backend took it.
pub fn compile_shaders(
    cx: &mut Cx<'_>,
    game_ids: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    ok_call(cx, Some("actions.failed.compileShaders"), "shaders-compile", vec![json!(game_ids)], then);
}

// Calls a queue-adding action and hands back how many games were added, or nothing when it failed.
fn added(
    cx: &mut Cx<'_>,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<f64>) + 'static,
) {
    action(cx, Some("actions.failed.queueShaders"), channel, args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().map(|reply| reply.get::<f64>("added").unwrap_or(0.0)));
    });
}

// Adds the given games to the compile queue and hands back how many were added.
pub fn add_to_shader_queue(
    cx: &mut Cx<'_>,
    game_ids: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<f64>) + 'static,
) {
    added(cx, "shaders-queue-add", vec![json!(game_ids)], then);
}

// Adds every game ready to compile to the queue and hands back how many were added.
pub fn add_ready_shaders(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<f64>) + 'static) {
    added(cx, "shaders-queue-add-ready", Vec::new(), then);
}

// Takes a game out of the compile queue and hands back whether it worked.
pub fn remove_from_shader_queue(
    cx: &mut Cx<'_>,
    game_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    ok_call(cx, Some("actions.failed.queueShaders"), "shaders-queue-remove", vec![json!(game_id)], then);
}

// Sets the compile queue's order to the given games and hands back whether it worked.
pub fn order_shader_queue(
    cx: &mut Cx<'_>,
    game_ids: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    ok_call(cx, Some("actions.failed.queueShaders"), "shaders-queue-order", vec![json!(game_ids)], then);
}

// Starts the compile queue and hands back whether the backend took it.
pub fn start_shader_queue(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_call(cx, Some("actions.failed.compileShaders"), "shaders-queue-start", Vec::new(), then);
}

// Pauses or resumes the compile queue and hands back whether it worked.
pub fn pause_shader_queue(cx: &mut Cx<'_>, paused: bool, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_call(cx, Some("actions.failed.queueShaders"), "shaders-queue-pause", vec![json!(paused)], then);
}

// Clears the given games from the compile queue, or the whole queue when none are given.
pub fn clear_shader_queue(
    cx: &mut Cx<'_>,
    game_ids: Option<Vec<String>>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = game_ids.map(|ids| json!(ids)).into_iter().collect();
    ok_call(cx, Some("actions.failed.queueShaders"), "shaders-queue-clear", args, then);
}

// Skips the compile a game is running, quietly, and hands back whether it worked.
pub fn skip_shaders(cx: &mut Cx<'_>, game_id: &str, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_call(cx, None, "shaders-skip", vec![json!(game_id)], then);
}

// Clears a game's compiled shaders and hands back whether it worked.
pub fn clear_shaders(cx: &mut Cx<'_>, game_id: &str, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_call(cx, Some("actions.failed.clearShaders"), "shaders-clear", vec![json!(game_id)], then);
}

// Deletes a game's shader recording and hands back whether it worked.
pub fn delete_shader_recording(
    cx: &mut Cx<'_>,
    game_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    ok_call(cx, Some("actions.failed.deleteShaderRecording"), "shaders-delete-recording", vec![json!(game_id)], then);
}

// Asks the backend to check for shared shaders now, quietly, and hands back whether it worked.
pub fn sync_shared_shaders(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_call(cx, None, "shaders-cloud-sync", Vec::new(), then);
}

// ------------ Events ------------
// Each shader event's payload with every missing field defaulted, as the web's listeners read them.

// Returns a payload field, treating a null value as missing.
fn field<'a>(p: &'a Value, name: &str) -> Option<&'a Value> {
    p.get(name).filter(|value| !value.is_null())
}

// Reads a payload field as a number, or nothing when it is missing or not a number.
fn number(p: &Value, name: &str) -> Option<f64> {
    field(p, name).and_then(Value::as_f64)
}

// Reads a payload field as a known word, or the fallback when it is missing.
fn word<T: Default + for<'de> Deserialize<'de>>(p: &Value, name: &str, fallback: T) -> T {
    field(p, name).map_or(fallback, parse)
}

// Reads the shared shaders check status from an event, off when the state is missing.
pub fn cloud_status_of(p: &Value) -> CloudStatus {
    CloudStatus {
        state: word(p, "state", CloudState::Off),
        retry_at_ms: number(p, "retryAtMs"),
        have: number(p, "have").unwrap_or(0.0),
        uploading: field(p, "uploading").is_some_and(truthy),
        error: field(p, "error").and_then(Value::as_str).map(str::to_string),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderHeld {
    pub game_id: String,
    pub bytes: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderAsk {
    pub game_ids: Vec<String>,
    pub held: Vec<ShaderHeld>,
}

// Reads which games the backend asks about and the cache bytes each holds, skipping broken entries.
pub fn shader_ask(p: &Value) -> ShaderAsk {
    let list = |name: &str| p.get(name).and_then(Value::as_array).into_iter().flatten();
    let held = |h: &Value| {
        Some(ShaderHeld { game_id: h.get("gameId")?.as_str()?.to_string(), bytes: h.get("bytes")?.as_f64()? })
    };
    ShaderAsk {
        game_ids: list("gameIds").filter_map(Value::as_str).map(str::to_string).collect(),
        held: list("held").filter_map(held).collect(),
    }
}

// Reads the compile queue from an event with every missing field defaulted.
pub fn shader_queue(p: &Value) -> ShaderQueueState {
    let list = |name: &str| p.get(name).and_then(Value::as_array).into_iter().flatten();
    ShaderQueueState {
        started: field(p, "started").is_some_and(truthy),
        paused: field(p, "paused").is_some_and(truthy),
        head: field(p, "head").and_then(Value::as_str).map(str::to_string),
        total_estimate_secs: number(p, "totalEstimateSecs").unwrap_or(0.0),
        items: list("items").map(parse).collect(),
        finished: list("finished").map(parse).collect(),
    }
}

// Reads the id of the game whose fold into Windows' shader cache waits.
pub fn shader_fold_waits(p: &Value) -> String {
    id_of(p)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderRecorded {
    pub game_id: String,
    pub added: f64,
    pub total: f64,
    pub attached: bool,
    pub error: Option<String>,
    pub status: ShaderRecordedStatus,
    pub api: Option<String>,
    pub before_recorder: f64,
}

// Reads what a recorded session added from an event, failed when the status is missing.
pub fn shader_recorded(p: &Value) -> ShaderRecorded {
    ShaderRecorded {
        game_id: id_of(p),
        added: number(p, "added").unwrap_or(0.0),
        total: number(p, "total").unwrap_or(0.0),
        attached: field(p, "attached").is_some_and(truthy),
        error: field(p, "error").and_then(Value::as_str).map(str::to_string),
        status: word(p, "status", ShaderRecordedStatus::Failed),
        api: field(p, "api").and_then(Value::as_str).map(str::to_string),
        before_recorder: number(p, "beforeRecorder").unwrap_or(0.0),
    }
}

// Reads the running compile's live progress from an event with every missing field defaulted.
pub fn shader_progress(p: &Value) -> ShaderJob {
    ShaderJob {
        game_id: id_of(p),
        kind: word(p, "kind", ShaderJobKind::Compile),
        phase: word(p, "phase", ShaderPhase::Idle),
        done: number(p, "done").unwrap_or(0.0),
        total: number(p, "total").unwrap_or(0.0),
        rate: number(p, "rate").unwrap_or(0.0),
        eta: number(p, "eta").unwrap_or(0.0),
        prelaunch: field(p, "prelaunch").is_some_and(truthy),
        workers: number(p, "workers"),
        threads: number(p, "threads"),
        refused: number(p, "refused"),
        stalled_secs: number(p, "stalledSecs"),
        skipped: number(p, "skipped"),
        exe_name: field(p, "exeName").and_then(Value::as_str).unwrap_or_default().to_string(),
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ RPC Calls Tests ------------
    // The envelope rules every helper keeps: what counts as success, failure and a cancel, what a quiet read passes on,
    // and when a failed action tells about itself.

    fn reply(value: Value) -> Reply {
        Reply::new(value)
    }

    fn errors(stores: &Stores) -> Vec<String> {
        stores.notifications.items.iter().filter(|n| n.kind == NotifType::Error).map(|n| n.text.clone()).collect()
    }

    #[test]
    fn act_keeps_a_successful_reply_and_drops_a_failed_one_telling_about_the_failure() {
        let good = reply(json!({ "success": true, "path": "C:/Mods" }));
        assert_eq!(good.clone().succeeded(), Some(good.clone()));
        assert_eq!(good.get::<String>("path").as_deref(), Some("C:/Mods"));
        let bad = reply(json!({ "success": false, "error": "Access denied." }));
        assert!(bad.tells());
        assert_eq!(bad.clone().succeeded(), None);
        let mut stores = Stores::default();
        surface_failure(
            &mut stores,
            Some("actions.failed.changeModsFolder"),
            "set-mods-path",
            bad.error().as_deref(),
            None,
        );
        assert_eq!(errors(&stores), ["Access denied."]);
        assert!(stores.changed.meets(Changed::NOTIFICATIONS));
    }

    #[test]
    fn act_treats_a_reply_without_success_as_a_failure_quietly() {
        let bare = reply(json!({ "path": "C:/Mods" }));
        assert!(!bare.tells());
        assert_eq!(bare.succeeded(), None);
    }

    #[test]
    fn ok_says_whether_it_worked_and_a_thrown_call_fails_with_its_message() {
        assert!(reply(json!({ "success": true })).ok());
        let thrown = Reply::from_outcome("delete-mod", Some(Err("Backend gone.".to_string())));
        assert!(!thrown.ok() && thrown.tells());
        assert_eq!(thrown.error().as_deref(), Some("Backend gone."));
        let unknown = Reply::from_outcome("no-such-channel", None);
        assert!(unknown.tells());
        assert_eq!(unknown.error(), None);
    }

    #[test]
    fn does_not_tell_about_a_cancelled_action_or_one_with_no_label() {
        let cancelled = reply(json!({ "success": false, "cancelled": true }));
        assert!(cancelled.cancelled() && !cancelled.tells());
        let mut stores = Stores::default();
        surface_failure(&mut stores, None, "set-overlay-hotkey", Some("Nope."), None);
        assert!(errors(&stores).is_empty());
        assert!(!stores.changed.meets(Changed::NOTIFICATIONS));
    }

    #[test]
    fn call_returns_the_reply_or_the_backends_error_or_the_fallback_text() {
        let good = reply(json!({ "success": true, "folder": "C:/Shots" })).checked("ipc.captures.readFailed");
        assert_eq!(good.ok().and_then(|r| r.get::<String>("folder")).as_deref(), Some("C:/Shots"));
        let bad = reply(json!({ "success": false, "error": "Disk unplugged." })).checked("ipc.captures.readFailed");
        assert_eq!(bad, Err("Disk unplugged.".to_string()));
        let empty = reply(Value::Null).checked("ipc.captures.readFailed");
        assert!(empty.as_ref().is_err_and(|error| !error.is_empty()));
        assert_eq!(empty, Err(t("ipc.captures.readFailed")));
    }

    #[test]
    fn call_gives_the_message_when_the_backend_call_fails() {
        let thrown = Reply::from_outcome("overlay-list-captures", Some(Err("Backend gone.".to_string())));
        assert_eq!(thrown.checked("ipc.captures.readFailed"), Err("Backend gone.".to_string()));
    }

    #[test]
    fn a_quiet_read_passes_success_and_replies_without_success_and_drops_failures() {
        assert!(reply(json!({ "success": true, "value": 1 })).readable().is_some());
        assert!(reply(json!({ "buildType": "beta" })).readable().is_some());
        assert!(reply(json!("plain")).readable().is_some());
        assert!(reply(json!({ "success": false, "error": "Config locked." })).readable().is_none());
        assert!(reply(json!({ "success": 0 })).readable().is_none());
        assert!(Reply::from_outcome("get-config", Some(Err("gone".to_string()))).readable().is_none());
    }

    #[test]
    fn a_failure_without_detail_shows_the_generic_text() {
        let mut stores = Stores::default();
        surface_failure(&mut stores, Some("actions.failed.deleteMod"), "delete-mod", Some(""), Some("k".to_string()));
        assert_eq!(errors(&stores), [t("common.genericError")]);
        assert_eq!(stores.notifications.items[0].title, t("actions.failed.deleteMod"));
        assert_eq!(stores.notifications.items[0].key.as_deref(), Some("k"));
    }

    // ------------ Launcher Update Bridge Tests ------------
    // The install, automatic install and check readers, the state and the announced update.

    #[test]
    fn a_missing_reply_fails_with_the_fallback_and_a_refused_one_with_its_error() {
        assert_eq!(updater_result(&Reply::new(Value::Null), "ipc.restartFailed"), Err(t("ipc.restartFailed")));
        let refused = Reply::new(json!({ "success": false, "error": "Busy." }));
        assert_eq!(updater_result(&refused, "ipc.restartFailed"), Err("Busy.".to_string()));
        let bare = Reply::new(json!({ "success": false }));
        assert_eq!(updater_result(&bare, "ipc.updateCheckFailed"), Err(t("ipc.updateCheckFailed")));
        assert_eq!(updater_result(&Reply::new(json!({ "success": true })), "ipc.restartFailed"), Ok(()));
    }

    #[test]
    fn an_automatic_install_starts_waits_or_fails() {
        let auto = |reply: Value| auto_install_result(&Reply::new(reply));
        assert_eq!(auto(Value::Null), AutoInstall::Failed(None));
        assert_eq!(auto(json!({ "success": false, "exhausted": true })), AutoInstall::Deferred { exhausted: true });
        assert_eq!(auto(json!({ "success": false, "error": "No." })), AutoInstall::Failed(Some("No.".to_string())));
        assert_eq!(auto(json!({ "success": true, "deferred": true })), AutoInstall::Deferred { exhausted: false });
        assert_eq!(auto(json!({ "success": true })), AutoInstall::Started);
    }

    #[test]
    fn the_state_needs_a_known_phase_and_keeps_the_release_page() {
        let raw = json!({ "state": "ready", "version": "5.3.3", "url": "https://github.com/x", "autoExhausted": true });
        let ready = update_snapshot(Some(&raw)).unwrap();
        assert_eq!((ready.state, ready.version.as_deref()), (UpdatePhase::Ready, Some("5.3.3")));
        assert_eq!(
            (ready.url.as_deref(), ready.auto_exhausted, ready.is_downgrade),
            (Some("https://github.com/x"), true, false)
        );
        assert_eq!(update_snapshot(Some(&json!({ "state": "downloading" }))), None);
        assert_eq!(update_snapshot(Some(&json!({ "version": "5.3.3" }))), None);
        assert_eq!(update_snapshot(None), None);
    }

    #[test]
    fn reads_what_is_new_only_with_a_version() {
        let note = json!({ "success": true, "whatsNew": { "version": "5.2.0", "notes": "- Faster" } });
        assert_eq!(whats_new(Some(&note)), Some(("5.2.0".to_string(), "- Faster".to_string())));
        assert_eq!(whats_new(Some(&json!({ "success": true, "whatsNew": null }))), None);
        assert_eq!(whats_new(None), None);
    }

    #[test]
    fn an_announced_update_reads_its_version_page_and_downgrade_flags() {
        let info = update_info(&json!({
            "version": "5.3.1", "currentVersion": "5.3.2", "url": "https://github.com/x", "isDowngrade": true,
        }));
        assert_eq!((info.version.as_str(), info.url.as_str()), ("5.3.1", "https://github.com/x"));
        assert_eq!((info.is_downgrade, info.rollback_allowed), (Some(true), None));
    }

    // ------------ Mods Bridge Tests ------------
    // The readers' defaults: mod status, loader settings, imports, profiles and progress.

    #[test]
    fn a_failed_status_read_gives_the_no_mods_status() {
        let none = mods_status(None);
        assert!(!none.master_enabled && !none.supports_mods && none.is_default);
        let some = mods_status(Some(&json!({ "success": true, "masterEnabled": true, "gameId": "zzz" })));
        assert!(some.master_enabled && some.is_default);
        assert_eq!(some.game_id, "zzz");
    }

    #[test]
    fn loader_settings_read_their_rows_and_kinds() {
        let raw = json!({ "gameId": "wuwa", "settings": [{ "id": "reloadMods", "kind": "key", "value": "F10" }] });
        let read = loader_settings(Some(&raw));
        assert_eq!(read.game_id.as_deref(), Some("wuwa"));
        assert_eq!(read.rows[0].kind, LoaderSettingKind::Key);
        assert_eq!(read.rows[0].min, None);
        assert_eq!(loader_settings(None), LoaderSettings::default());
        assert_eq!(loader_settings_args(None), Vec::<Value>::new());
        assert_eq!(loader_settings_args(Some(GameId::Zzz)), vec![json!("zzz")]);
    }

    #[test]
    fn an_import_is_cancelled_done_or_failed() {
        assert_eq!(imported(&Reply::new(json!({ "success": false, "cancelled": true }))), Some(Imported::Cancelled));
        assert_eq!(imported(&Reply::new(json!({ "success": false, "error": "Bad zip." }))), None);
        let done = imported(&Reply::new(json!({ "success": true, "installed": ["A"] })));
        assert_eq!(done, Some(Imported::Done { installed: vec!["A".to_string()], failed: Vec::new() }));
    }

    #[test]
    fn an_applied_profile_keeps_its_own_id_when_the_reply_has_none() {
        let reply = Reply::new(json!({ "success": true, "enabled": [{ "folderName": "A" }] }));
        let result = applied_profile(&reply, "p1");
        assert_eq!(result.active_id, "p1");
        assert_eq!(result.enabled[0].folder_name, "A");
        assert!(result.missing.is_empty());
    }

    #[test]
    fn mod_progress_defaults_every_missing_field() {
        let progress = mod_progress(&json!({ "gameId": "wuwa", "percentage": 40, "done": "yes" }));
        assert_eq!(progress, ModProgress { game_id: "wuwa".to_string(), percentage: 40.0, ..ModProgress::default() });
        assert_eq!(mod_progress(&Value::Null), ModProgress::default());
        assert_eq!(mods_status_changed(&json!({})), None);
        assert_eq!(mods_status_changed(&json!({ "gameId": "zzz" })).as_deref(), Some("zzz"));
        assert_eq!(mod_ini_changed(&json!({ "gameId": "zzz", "settingId": "x" })), "zzz");
    }

    // ------------ GameBanana Client Tests ------------
    // How the GameBanana calls read the backend's replies: complete ones, ones missing optional fields, and broken
    // ones.

    fn rejected() -> Reply {
        Reply::new(json!({ "success": false, "error": "Backend gone." }))
    }

    fn hat() -> GameBananaMod {
        GameBananaMod {
            id: 7,
            name: "Hat".to_string(),
            profile_url: Some("https://gamebanana.com/mods/7".to_string()),
            version: Some("1.2".to_string()),
            updated_at: Some(1_700_000_000.0),
            likes: 3.0,
            views: 40.0,
            category: Some("Skins".to_string()),
            submitter: Some("Ana".to_string()),
            thumbnail_url: None,
        }
    }

    fn query(page: u32, sort: GameBananaSort, text: &str, category: Option<i64>) -> FeedQuery {
        FeedQuery { page, sort, query: text.to_string(), category, per_page: 20 }
    }

    #[test]
    fn reads_a_complete_page() {
        let reply = Reply::new(json!({
            "success": true,
            "mods": [{ "id": 7, "name": "Hat", "profileUrl": "https://gamebanana.com/mods/7", "version": "1.2",
                "updatedAt": 1_700_000_000, "likes": 3, "views": 40, "category": "Skins", "submitter": "Ana", "thumbnailUrl": null }],
            "totalPages": 4, "hasMore": false, "matches": 12, "totalMatches": 90, "truncated": true,
        }));
        let page = FeedPage {
            mods: vec![hat()],
            total_pages: 4.0,
            has_more: false,
            matches: 12.0,
            total_matches: 90.0,
            truncated: true,
        };
        assert_eq!(feed_page(&reply, 2), Ok(page));
        let args = feed_args(GameId::Wuwa, &query(2, GameBananaSort::Likes, "hat", Some(5)));
        assert_eq!(args, vec![json!("wuwa"), json!(2), json!("likes"), json!("hat"), json!(5), json!(20)]);
    }

    #[test]
    fn fills_in_what_a_page_leaves_out() {
        let page = feed_page(&Reply::new(json!({ "success": true, "totalPages": 3 })), 1).unwrap();
        assert_eq!(page, FeedPage { total_pages: 3.0, has_more: true, ..FeedPage::default() });
        assert_eq!(feed_args(GameId::Wuwa, &query(1, GameBananaSort::New, "", None))[4], json!(0));
        let bare = feed_page(&Reply::new(json!({ "success": true })), 1).unwrap();
        assert_eq!((bare.total_pages, bare.has_more), (1.0, false));
    }

    #[test]
    fn gives_the_error_for_a_failed_empty_broken_or_rejected_reply() {
        let error = |reply: Value| feed_page(&Reply::new(reply), 1);
        assert_eq!(error(json!({ "success": false, "error": "HTTP 503" })), Err("HTTP 503".to_string()));
        assert_eq!(error(json!({ "success": false })), Err(String::new()));
        assert_eq!(error(Value::Null), Err(String::new()));
        assert_eq!(error(json!("not json")), Err(String::new()));
        assert_eq!(feed_page(&rejected(), 1), Err("Backend gone.".to_string()));
    }

    #[test]
    fn says_gamebanana_cant_be_reached_for_no_error_or_a_network_error() {
        let unreachable =
            FeedError { title: t("ipc.gamebanana.unreachable.title"), text: t("ipc.gamebanana.unreachable.text") };
        assert_eq!(feed_error_text(""), unreachable);
        assert_eq!(feed_error_text("Request error: dns"), unreachable);
        assert_eq!(feed_error_text("operation timed out"), unreachable);
    }

    #[test]
    fn says_gamebanana_is_busy_for_rate_limits_server_errors_and_bad_bodies() {
        let busy = FeedError { title: t("ipc.gamebanana.loadFailed"), text: t("ipc.gamebanana.busy") };
        assert_eq!(feed_error_text("HTTP 429"), busy);
        assert_eq!(feed_error_text("HTTP 502"), busy);
        assert_eq!(feed_error_text("Invalid JSON at 3"), busy);
    }

    #[test]
    fn shows_any_other_error_as_it_is() {
        let shown = FeedError { title: t("ipc.gamebanana.loadFailed"), text: "HTTP 404".to_string() };
        assert_eq!(feed_error_text("HTTP 404"), shown);
        assert_eq!(feed_error_text("HTTP 5x").text, "HTTP 5x");
    }

    #[test]
    fn lists_categories_or_none_when_the_reply_is_missing_them_or_failed() {
        let skins = GameBananaCategory { id: 1, name: "Skins".to_string() };
        let listed = Reply::new(json!({ "success": true, "categories": [{ "id": 1, "name": "Skins" }] }));
        assert_eq!(categories(Some(&listed)), vec![skins]);
        assert!(categories(Some(&Reply::new(json!({ "success": true })))).is_empty());
        assert!(categories(None).is_empty());
    }

    #[test]
    fn reads_the_mod_updates_none_when_left_out_and_no_answer_when_the_check_failed() {
        let update = ModUpdate {
            mod_id: "7".to_string(),
            name: "Hat".to_string(),
            file_id: 70,
            version: Some("1.3".to_string()),
            removed: false,
        };
        let listed = Reply::new(
            json!({ "success": true, "updates": [{ "modId": "7", "name": "Hat", "fileId": 70, "version": "1.3" }] }),
        );
        assert_eq!(mod_updates(Some(&listed)), Some(vec![update]));
        assert_eq!(mod_updates(Some(&Reply::new(json!({ "success": true })))), Some(Vec::new()));
        assert_eq!(mod_updates(Some(&Reply::new(json!({ "success": false, "error": "HTTP 500" })))), None);
        assert_eq!(mod_updates(None), None);
    }

    #[test]
    fn counts_the_thumbnails_filled_in_zero_when_the_reply_has_no_count() {
        assert_eq!(backfilled(Some(&Reply::new(json!({ "updated": 4 })))), 4.0);
        assert_eq!(backfilled(Some(&Reply::new(json!({})))), 0.0);
        assert_eq!(backfilled(None), 0.0);
    }

    #[test]
    fn keeps_a_mod_page_with_its_files() {
        let page: GameBananaProfile = parse(&json!({ "success": true, "id": 7, "name": "Hat", "files": [] }));
        assert_eq!((page.id, page.name.as_str(), page.files.len()), (7, "Hat", 0));
    }

    #[test]
    fn reads_what_an_install_put_in() {
        let full = Reply::new(json!({ "success": true, "installed": ["Hat"], "alreadyInstalled": true }));
        let expected = ModInstall::Installed { installed: vec!["Hat".to_string()], already_installed: true };
        assert_eq!(mod_install(&full), expected);
        let bare = ModInstall::Installed { installed: Vec::new(), already_installed: false };
        assert_eq!(mod_install(&Reply::new(json!({ "success": true }))), bare);
        let request = InstallRequest { mod_id: 7, file_id: 70, mod_name: "Hat".to_string(), thumbnail_url: None };
        assert_eq!(
            install_args(GameId::Wuwa, &request),
            vec![json!("wuwa"), json!(7), json!(70), json!("Hat"), Value::Null]
        );
    }

    #[test]
    fn gives_no_error_for_a_cancelled_install_and_an_error_for_any_other_failure() {
        let install = |reply: Value| mod_install(&Reply::new(reply));
        let unfinished = ModInstall::Failed(t("ipc.gamebanana.installUnfinished"));
        assert_eq!(install(json!({ "success": false, "cancelled": true })), ModInstall::Cancelled);
        assert_eq!(
            install(json!({ "success": false, "error": "Archive damaged." })),
            ModInstall::Failed("Archive damaged.".to_string())
        );
        assert_eq!(install(json!({ "success": false })), unfinished);
        assert_eq!(install(Value::Null), unfinished);
        assert_eq!(mod_install(&rejected()), ModInstall::Failed("Backend gone.".to_string()));
    }

    #[test]
    fn sends_the_update_with_its_file_or_none() {
        assert_eq!(update_args(GameId::Wuwa, "7", Some(70)), vec![json!("wuwa"), json!("7"), json!(70)]);
        assert_eq!(update_args(GameId::Wuwa, "7", None), vec![json!("wuwa"), json!("7"), Value::Null]);
    }

    #[test]
    fn names_an_install_by_its_file_only_when_the_mod_has_more_than_one() {
        assert_eq!(install_label("Hat", 1, "hat.zip"), "Hat");
        assert_eq!(install_label("Hat", 2, "Red Hat.7z"), "Hat (Red Hat)");
        assert_eq!(install_label("Hat", 2, ".zip"), "Hat");
    }

    // ------------ Overlay Bridge Tests ------------
    // Every overlay shortcut and audio track the backend lists is named from the UI's own strings, the track rules, and
    // the capture readers.

    const HOTKEYS: [(&str, &str); 4] = [
        ("overlayHotkey", "Open the overlay"),
        ("overlayShotHotkey", "Screenshot"),
        ("overlayRecHotkey", "Start or stop recording"),
        ("overlayReplayHotkey", "Save the last 30 seconds"),
    ];

    const TRACKS: [(&str, &str); 4] =
        [("desktop", "Desktop"), ("mic", "Microphone"), ("game", "Game"), ("discord", "Discord")];

    const CAPTURE_TRACKS: [(&str, &str); 4] =
        [("desktop", "Desktop"), ("mic", "Microphone"), ("game", "Game only"), ("discord", "Discord only")];

    fn owned(list: &[&str]) -> Vec<String> {
        list.iter().map(|item| item.to_string()).collect()
    }

    #[test]
    fn names_every_overlay_shortcut_from_the_uis_strings() {
        for (id, text) in HOTKEYS {
            assert_eq!(hotkey_label(id, "sent"), text);
        }
    }

    #[test]
    fn keeps_the_label_the_backend_sent_for_a_shortcut_it_does_not_know() {
        assert_eq!(hotkey_label("overlayNewHotkey", "Something new"), "Something new");
    }

    #[test]
    fn names_every_audio_track_from_the_uis_strings() {
        for (id, text) in TRACKS {
            assert_eq!(audio_track_label(id, "sent"), text);
        }
    }

    #[test]
    fn keeps_the_label_the_backend_sent_for_a_track_it_does_not_know() {
        assert_eq!(audio_track_label("constructor", "Something new"), "Something new");
    }

    #[test]
    fn names_every_audio_track_on_the_captures_tab_from_the_uis_strings() {
        for (id, text) in CAPTURE_TRACKS {
            assert_eq!(capture_track_label(id, "sent"), text);
        }
    }

    #[test]
    fn keeps_the_label_the_backend_sent_for_a_capture_track_it_does_not_know() {
        assert_eq!(capture_track_label("constructor", "Something new"), "Something new");
    }

    #[test]
    fn the_desktop_track_and_the_per_app_tracks_exclude_each_other() {
        assert_eq!(toggled_audio_tracks(&owned(&["game", "mic", "discord"]), "desktop"), owned(&["mic", "desktop"]));
        assert_eq!(toggled_audio_tracks(&owned(&["desktop", "mic"]), "game"), owned(&["mic", "game"]));
        assert_eq!(toggled_audio_tracks(&owned(&["desktop"]), "mic"), owned(&["desktop", "mic"]));
        assert_eq!(toggled_audio_tracks(&owned(&["desktop", "mic"]), "desktop"), owned(&["mic"]));
    }

    #[test]
    fn overlay_readers_take_their_defaults() {
        let config: OverlayConfig =
            parse(&json!({ "hotkeys": [{ "id": "overlayHotkey", "accelerator": "Alt+Z" }], "perAppAudio": true }));
        assert_eq!(config.hotkeys[0].accelerator, "Alt+Z");
        assert!(config.per_app_audio && config.rec_estimate.is_none());
        assert_eq!(overlay_status(&Value::Null), None);
        let status =
            overlay_status(&json!({ "state": "ready", "recording": true, "hudFeedback": { "event": "shot" } }))
                .unwrap();
        assert_eq!((status.state.as_deref(), status.recording), (Some("ready"), true));
        assert_eq!(status.hud_feedback.and_then(|feedback| feedback.event).as_deref(), Some("shot"));
        assert_eq!(capture_support(None), CaptureSupport { supported: false, recording_supported: true });
        let support = capture_support(Some(&json!({ "supported": true, "recordingSupported": false })));
        assert_eq!(support, CaptureSupport { supported: true, recording_supported: false });
    }

    #[test]
    fn capture_items_need_a_path_and_read_their_time_as_ms() {
        assert_eq!(as_media_item(&json!({ "kind": "clip" })), None);
        assert_eq!(as_media_item(&json!("C:/a.png")), None);
        let item = as_media_item(&json!({
            "path": "C:/Shots/a.mp4", "kind": "clip", "gameId": "", "name": 4, "sizeBytes": "big",
            "takenAt": "2026-03-15T09:00:00Z", "thumbPath": "C:/t.jpg", "favourite": true, "durationMs": 42_000,
        }))
        .unwrap();
        assert_eq!((item.kind, item.game_id, item.name.as_str(), item.size_bytes), (MediaKind::Clip, None, "", 0.0));
        assert_eq!(item.taken_at, 1_773_565_200_000.0);
        assert_eq!(item.thumb_path.as_deref(), Some("C:/t.jpg"));
        assert_eq!((item.favourite, item.duration_ms), (true, Some(42_000.0)));
        let shot = as_media_item(&json!({ "path": "C:/b.png", "takenAt": "soon", "durationMs": 0 })).unwrap();
        assert_eq!((shot.kind, shot.taken_at), (MediaKind::Screenshot, 0.0));
        assert_eq!((shot.favourite, shot.duration_ms), (false, None));
    }

    #[test]
    fn the_capture_list_keeps_its_items_or_its_error() {
        let reply =
            Reply::new(json!({ "success": true, "captures": [{ "path": "C:/a.png" }, {}], "folder": "C:/Shots" }));
        let list = capture_list(Ok(reply));
        assert_eq!((list.ok, list.items.len(), list.folder.as_str()), (true, 1, "C:/Shots"));
        let failed = capture_list(Err("Disk unplugged.".to_string()));
        assert_eq!((failed.ok, failed.error.as_deref()), (false, Some("Disk unplugged.")));
    }

    #[test]
    fn the_capture_list_refreshes_on_new_and_deleted_captures_and_a_new_folder() {
        for name in ["overlay-capture", "overlay-record-stopped", "overlay-capture-deleted"] {
            assert!(captures_changed(name, &Value::Null));
        }
        assert!(captures_changed("settings-changed", &json!({ "key": "overlayCaptureFolder" })));
        assert!(captures_changed("settings-changed", &json!({ "key": "behavior.overlayCaptureFolder" })));
        assert!(!captures_changed("settings-changed", &json!({ "key": "language" })));
        assert!(!captures_changed("settings-changed", &Value::Null));
        assert!(!captures_changed("overlay-record-started", &Value::Null));
    }

    // ------------ Shader Bridge Tests ------------
    // The shader events keep what they carry and default the rest, and the overview reads a partial reply.

    #[test]
    fn progress_keeps_the_refused_count_and_how_long_a_compile_has_not_moved() {
        let payload = json!({ "gameId": "bd2", "kind": "compile", "phase": "compiling", "done": 5, "total": 9, "refused": 2, "stalledSecs": 90 });
        let job = shader_progress(&payload);
        assert_eq!((job.game_id.as_str(), job.done, job.total), ("bd2", 5.0, 9.0));
        assert_eq!((job.refused, job.stalled_secs), (Some(2.0), Some(90.0)));
        let next = shader_progress(&json!({ "gameId": "bd2", "phase": "compiling", "done": 6, "total": 9 }));
        assert_eq!((next.refused, next.stalled_secs, next.kind), (None, None, ShaderJobKind::Compile));
        assert_eq!(shader_progress(&Value::Null), ShaderJob::default());
        assert_eq!(shader_progress(&json!({ "exeName": "BrownDust II.exe" })).exe_name, "BrownDust II.exe");
    }

    #[test]
    fn the_queue_event_defaults_every_missing_field() {
        let queue = shader_queue(
            &json!({ "started": 1, "head": "zzz", "items": [{ "gameId": "zzz", "waitingFor": "battery" }], "finished": "x" }),
        );
        assert!(queue.started && !queue.paused);
        assert_eq!(queue.head.as_deref(), Some("zzz"));
        assert_eq!(queue.items[0].waiting_for, Some(ShaderWaitingFor::Battery));
        assert_eq!(queue.items[0].source, ShaderQueueSource::Manual);
        assert!(queue.finished.is_empty());
        assert_eq!(shader_queue(&Value::Null), ShaderQueueState::default());
    }

    #[test]
    fn recorded_cloud_ask_and_fold_events_take_the_web_defaults() {
        let recorded = shader_recorded(&json!({ "gameId": "wuwa", "status": "anti-cheat" }));
        assert_eq!((recorded.status, recorded.added, recorded.attached), (ShaderRecordedStatus::AntiCheat, 0.0, false));
        assert_eq!(shader_recorded(&json!({})).status, ShaderRecordedStatus::Failed);
        let cloud = cloud_status_of(&json!({ "state": "waiting", "retryAtMs": 9 }));
        assert_eq!((cloud.state, cloud.retry_at_ms, cloud.uploading), (CloudState::Waiting, Some(9.0), false));
        assert_eq!(cloud_status_of(&Value::Null).state, CloudState::Off);
        let ask = shader_ask(
            &json!({ "gameIds": ["zzz", 4], "held": [{ "gameId": "zzz", "bytes": 10 }, { "gameId": "x" }] }),
        );
        assert_eq!(ask.game_ids, ["zzz"]);
        assert_eq!(ask.held, [ShaderHeld { game_id: "zzz".to_string(), bytes: 10.0 }]);
        assert_eq!(shader_ask(&Value::Null), ShaderAsk::default());
        assert_eq!(shader_fold_waits(&json!({ "gameId": "hsr" })), "hsr");
    }

    #[test]
    fn the_overview_reads_a_partial_reply() {
        let overview: ShaderOverview = parse(&json!({
            "gpu": { "vendor": "amd", "name": "RX", "driverVersion": "24.1" },
            "cache": { "usedBytes": 5, "limit": { "raw": 0, "isDefault": true } },
            "games": [{ "gameId": "zzz", "status": "stale", "why": "canCompileMore", "whyVars": { "from": "1" }, "reason": null }],
            "cloud": { "state": "synced" },
        }));
        assert_eq!(overview.gpu.map(|gpu| gpu.vendor), Some(ShaderVendor::Amd));
        assert_eq!(overview.cache.limit.map(|limit| limit.is_default), Some(true));
        let game = &overview.games[0];
        assert_eq!(
            (game.status, game.why, game.reason),
            (ShaderStatusCode::Stale, Some(ShaderWhy::CanCompileMore), None)
        );
        assert_eq!(game.why_vars.from.as_deref(), Some("1"));
        assert_eq!((game.coverage, overview.cloud.state), (ShaderCoverage::None, CloudState::Synced));
        assert!(overview.cleanup.is_none() && overview.queue.items.is_empty());
    }

    #[test]
    fn every_word_reads_back_from_its_wire_text() {
        for why in ShaderWhy::ALL {
            assert_eq!(why.as_str().parse::<ShaderWhy>(), Ok(*why));
        }
        assert_eq!("not-attached".parse::<ShaderRecordedStatus>(), Ok(ShaderRecordedStatus::NotAttached));
        assert_eq!(ShaderFailureCode::ALL.len(), 21);
        assert_eq!(ShaderCacheMode::Size.as_str(), "size");
    }
}

#[cfg(test)]
mod games_tests {
    use crate::views::store::Notification;

    use super::*;

    // ------------ Games Bridge Tests ------------
    // Running games, the game list's quality-switch rule, update checks, queue jobs, a failed queued job told once
    // whether the queue or the reply hears of it first, the active game's coalescing, and the install readers.

    fn reply(value: Value) -> Reply {
        Reply::new(value)
    }

    fn job(game_id: &str, kind: &str, phase: &str, error: Option<&str>) -> QueueJob {
        QueueJob {
            id: game_id.to_string(),
            game_id: game_id.to_string(),
            kind: kind.to_string(),
            base_kind: Some(kind.to_string()),
            phase: phase.to_string(),
            error: error.map(str::to_string),
            ..QueueJob::default()
        }
    }

    fn errors(stores: &Stores) -> Vec<&Notification> {
        stores.notifications.items.iter().filter(|n| n.kind == NotifType::Error).collect()
    }

    fn queue_notice(stores: &mut Stores, game_id: &str, error: &str) {
        let notice = Notice::new(NotifType::Error, "Genshin Impact update failed".to_string(), error.to_string())
            .key(Some(job_key(game_id)));
        stores.notifications.push(notice, crate::views::text::now_ms());
    }

    // ------------ Running Games ------------

    #[test]
    fn lists_running_games_when_the_backend_sends_running_ids() {
        let r = reply(json!({ "success": true, "running": true, "gameId": "wuwa", "runningIds": ["wuwa", "zzz"] }));
        let ids = [GameId::Genshin, GameId::Wuwa, GameId::Zzz];
        assert_eq!(running_ids(Some(&r), &ids), Some(vec![GameId::Wuwa, GameId::Zzz]));
    }

    #[test]
    fn reports_no_answer_when_the_reply_has_no_running_ids() {
        let r = reply(json!({ "success": true, "running": false }));
        assert_eq!(running_ids(Some(&r), &[GameId::Genshin, GameId::Zzz]), None);
        assert_eq!(running_ids(None, &[GameId::Zzz]), None);
    }

    // ------------ Game List ------------

    #[test]
    fn a_quality_switch_counts_only_while_the_chosen_quality_is_unset_or_its_target() {
        let cfg: Map<String, Value> = [
            ("games.wuwa.gamePath", json!("D:/Games/WuWa")),
            ("games.wuwa.qualitySwitch", json!("uhd")),
            ("games.zzz.qualitySwitch", json!("uhd")),
            ("games.zzz.resourceQuality", json!("hd")),
            ("games.hsr.qualitySwitch", json!("sd")),
            ("games.hsr.resourceQuality", json!("sd")),
            ("games.genshin.pendingInstall", json!({ "path": "E:/Genshin" })),
            ("games.nte.pendingInstall", json!({ "path": "" })),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
        let games = game_infos(&cfg);
        assert_eq!(games.len(), GameId::ALL.len());
        let of = |id: GameId| games.iter().find(|info| info.id == id).unwrap();
        assert!(of(GameId::Wuwa).installed && !of(GameId::Zzz).installed);
        assert_eq!(of(GameId::Wuwa).quality_switch, Some(ResourceQuality::Uhd));
        assert_eq!(of(GameId::Zzz).quality_switch, None);
        assert_eq!(of(GameId::Hsr).quality_switch, Some(ResourceQuality::Sd));
        let pending = PendingInstall { path: "E:/Genshin".to_string(), version_type: "default".to_string() };
        assert_eq!(of(GameId::Genshin).pending_install, Some(pending));
        assert_eq!(of(GameId::Nte).pending_install, None);
        assert_eq!(list_keys().len(), 4 * GameId::ALL.len());
    }

    // ------------ Updates And Events ------------

    #[test]
    fn an_update_check_reads_its_versions_or_its_error() {
        let found = game_update(&reply(
            json!({ "success": true, "updateAvailable": true, "currentVersion": "1.0", "latestVersion": 2 }),
        ));
        let versions =
            GameUpdateVersions { current_version: Some("1.0".to_string()), latest_version: None, predownload: None };
        assert_eq!(found, Ok(GameUpdate { available: true, versions }));
        let offered = json!({ "updateAvailable": false, "predownload": { "version": "2.1", "downloadBytes": 512, "done": false } });
        let offer = game_update(&reply(offered)).unwrap().versions.predownload;
        assert_eq!(offer, Some(PreDownload { version: "2.1".to_string(), bytes: Some(512.0), done: false }));
        let no_size = json!({ "predownload": { "version": "2.1", "downloadBytes": null, "done": true } });
        assert_eq!(
            game_update(&reply(no_size)).unwrap().versions.predownload.map(|p| (p.bytes, p.done)),
            Some((None, true))
        );
        assert_eq!(game_update(&reply(json!({ "predownload": null }))).unwrap().versions.predownload, None);
        assert_eq!(game_update(&reply(json!({ "success": false, "error": "Offline." }))), Err("Offline.".to_string()));
        assert_eq!(game_update(&reply(Value::Null)), Err(t("ipc.updateServerNoAnswer")));
        assert_eq!(game_update(&reply(json!({ "updateAvailable": 0 }))).map(|u| u.available), Ok(false));
    }

    #[test]
    fn game_events_take_their_defaults() {
        assert_eq!(game_started(&json!({ "gameId": "wuwa", "pid": 4 })), "wuwa");
        assert_eq!(game_stopped(&Value::Null), "");
        assert_eq!(game_launch_failed(&json!({ "gameId": "zzz" })), ("zzz".to_string(), String::new()));
        assert_eq!(update_available(&json!({ "currentVersion": "1" })), None);
        assert_eq!(update_available(&json!({ "gameId": "zzz" })).map(|(id, ..)| id).as_deref(), Some("zzz"));
        assert_eq!(update_available(&json!({ "gameId": "zzz" })).map(|(_, available, _)| available), Some(true));
        let offer_only = json!({ "gameId": "zzz", "updateAvailable": false });
        assert_eq!(update_available(&offer_only).map(|(_, available, _)| available), Some(false));
        assert_eq!(mods_notice(&json!({ "kind": "settings" })), None);
        assert_eq!(
            mods_notice(&json!({ "kind": "settings", "message": "m" })),
            Some((ModsNoticeKind::Settings, String::new(), "m".to_string()))
        );
        assert_eq!(
            mods_notice(&json!({ "kind": "x", "message": "m" })).map(|(kind, ..)| kind),
            Some(ModsNoticeKind::Tidied)
        );
        assert_eq!(
            mods_notice(&json!({ "gameId": "wuwa", "kind": "customLauncher" })).map(|(kind, id, _)| (kind, id)),
            Some((ModsNoticeKind::CustomLauncher, "wuwa".to_string()))
        );
        assert_eq!(
            mods_notice(&json!({ "gameId": "genshin", "kind": "restarted", "fps": true })).map(|(kind, ..)| kind),
            Some(ModsNoticeKind::Restarted { mods: false, fps: true })
        );
        assert_eq!(
            mods_notice(&json!({ "kind": "unconfirmed" })).map(|(kind, ..)| kind),
            Some(ModsNoticeKind::Unconfirmed)
        );
        assert_eq!(
            mods_notice(&json!({ "gameId": "zzz", "kind": "gameUpdated" })).map(|(kind, ..)| kind),
            Some(ModsNoticeKind::GameUpdated)
        );
        assert_eq!(mods_load_failed(&json!({ "gameId": "wuwa", "error": "e" })).1, "e");
    }

    // ------------ Queue ------------

    #[test]
    fn queue_jobs_read_their_fields_and_skip_what_is_not_a_job() {
        let jobs = queue_state(
            &json!({ "jobs": [{ "id": "j1", "gameId": "wuwa", "kind": "update", "phase": "downloading", "etaSecs": 9, "error": null }, 4] }),
        );
        assert_eq!(jobs.len(), 1);
        assert_eq!((jobs[0].eta_secs, jobs[0].base_kind_or_kind()), (9.0, "update"));
        assert!(queue_state(&json!({ "jobs": "none" })).is_empty());
        assert!(queue_state(&Value::Null).is_empty());
        let based = QueueJob { base_kind: Some("install".to_string()), ..job("zzz", "update", "queued", None) };
        assert_eq!(based.base_kind_or_kind(), "install");
    }

    #[test]
    fn the_cancel_channel_follows_the_jobs_kind() {
        assert_eq!(cancel_channel("repair"), "cancel-repair");
        assert_eq!(cancel_channel("cleanup"), "cancel-cleanup");
        assert_eq!(cancel_channel("move"), "cancel-move");
        assert_eq!(cancel_channel("install"), "cancel-download");
        assert_eq!(cancel_channel("update"), "cancel-download");
        assert!(ENDED_PHASES.contains(&"deferred") && STARTS_DOWNLOAD == ["install", "update"]);
    }

    // ------------ A Failed Queued Job ------------

    #[test]
    fn is_told_once_by_the_queue_when_the_job_reached_the_queue() {
        let mut stores = Stores::default();
        stores.queue.set_jobs(Vec::new());
        let watch = watch_queued_job(&mut stores, "genshin", STARTS_DOWNLOAD, Some(Box::new(|_, _| {})));
        let mut queued = stores.queue.set_jobs(vec![job("genshin", "update", "queued", None)]).queued.len();
        queued += stores.queue.set_jobs(vec![job("genshin", "update", "downloading", None)]).queued.len();
        queued += stores.queue.set_jobs(vec![job("genshin", "update", "error", Some("Disk full."))]).queued.len();
        queue_notice(&mut stores, "genshin", "Disk full.");
        let taken = stores.queue.taken(watch);
        report_job_failure(
            &mut stores,
            "actions.failed.download",
            "genshin",
            Some("Download failed: Disk full."),
            taken,
        );
        stores.queue.stop(watch);
        assert_eq!(queued, 1);
        assert_eq!(errors(&stores).len(), 1);
        assert_eq!(errors(&stores)[0].title, "Genshin Impact update failed");
    }

    #[test]
    fn is_told_once_when_the_reply_arrives_before_the_queues_last_event() {
        let mut stores = Stores::default();
        report_job_failure(
            &mut stores,
            "actions.failed.moveGame",
            "genshin",
            Some("Move failed: Access denied."),
            false,
        );
        queue_notice(&mut stores, "genshin", "Access denied.");
        assert_eq!(errors(&stores).len(), 1);
    }

    #[test]
    fn is_told_by_the_reply_when_the_backend_refused_it_before_queueing() {
        let mut stores = Stores::default();
        let watch = watch_queued_job(&mut stores, "genshin", &["move"], Some(Box::new(|_, _| {})));
        let taken = stores.queue.stop(watch);
        report_job_failure(
            &mut stores,
            "actions.failed.moveGame",
            "genshin",
            Some("Close Genshin Impact first."),
            taken,
        );
        assert!(!taken);
        assert_eq!(errors(&stores).len(), 1);
        assert_eq!(errors(&stores)[0].text, "Close Genshin Impact first.");
    }

    #[test]
    fn does_not_take_a_job_of_that_kind_that_was_already_running_as_its_own() {
        let mut stores = Stores::default();
        stores.queue.set_jobs(vec![job("genshin", "move", "downloading", None)]);
        let watch = watch_queued_job(&mut stores, "genshin", &["move"], None);
        stores.queue.set_jobs(vec![job("genshin", "move", "downloading", None)]);
        stores.queue.set_jobs(vec![job("genshin", "move", "moving", None)]);
        assert!(!stores.queue.taken(watch));
        stores.queue.stop(watch);
    }

    #[test]
    fn keeps_failures_of_different_games_apart() {
        let mut stores = Stores::default();
        report_job_failure(&mut stores, "actions.failed.download", "genshin", Some("Offline."), false);
        report_job_failure(&mut stores, "actions.failed.download", "hsr", Some("Server error."), false);
        assert_eq!(errors(&stores).len(), 2);
    }

    // ------------ Active Game ------------

    #[test]
    fn sends_only_the_latest_game_after_the_one_in_flight() {
        let mut active = ActiveGame::default();
        let mut sent = Vec::new();
        sent.extend(active.want("genshin"));
        sent.extend(active.want("wuwa"));
        sent.extend(active.want("zzz"));
        let next = active.sent("genshin");
        sent.extend(next.clone());
        assert_eq!(active.sent(&next.unwrap()), None);
        assert_eq!(sent, ["genshin", "zzz"]);
        assert_eq!(active.want("hsr").as_deref(), Some("hsr"));
    }

    // ------------ Install Readers ------------

    #[test]
    fn install_readers_take_the_web_defaults() {
        let storage: GameStorage = parse(&json!({ "gamePath": "D:/G", "gameBytes": 5, "mods": null }));
        assert_eq!((storage.game_path.as_str(), storage.mods, storage.free), ("D:/G", None, None));
        assert_eq!(storage.media, MediaStorage::default());
        let health = install_path_health(Some(&json!({ "tooDeep": true })));
        assert!(health.too_deep && !health.missing && health.path.is_empty());
        assert_eq!(install_path_health(None), InstallPathHealth::default());
        assert_eq!(default_install_path(&json!({ "path": "" })), None);
        let path = default_install_path(&json!({ "path": "D:/Games", "folderName": "WuWa" })).unwrap();
        assert_eq!((path.max_root_length, path.folder_name.as_deref()), (0.0, Some("WuWa")));
        assert_eq!(disk_space(&json!({ "free": 9, "total": null })), DiskSpace { free: 9.0, total: 0.0, path: None });
    }

    #[test]
    fn content_packs_tell_a_failed_read_from_an_unsupported_game() {
        assert_eq!(content_packs(None), ContentPackList { supported: true, packs: Vec::new(), error: true });
        assert_eq!(
            content_packs(Some(&json!({ "packs": [] }))),
            ContentPackList { supported: false, packs: Vec::new(), error: false }
        );
        let listed = content_packs(Some(
            &json!({ "supported": true, "packs": [{ "tag": "ja", "bytes": 3, "selected": true }] }),
        ));
        assert_eq!((listed.packs.len(), listed.packs[0].selected, listed.error), (1, true, false));
    }

    #[test]
    fn the_install_preview_keeps_its_game_and_an_error_drops_it() {
        let read = install_preview(
            GameId::Zzz,
            &reply(json!({ "success": true, "downloadBytes": 10, "parts": [{ "key": "base" }] })),
        );
        let preview = read.preview.unwrap();
        assert_eq!(
            (preview.game_id.as_str(), preview.download_bytes, preview.install_bytes),
            ("zzz", Some(10.0), None)
        );
        assert_eq!(preview.parts[0].key, "base");
        let failed = install_preview(GameId::Zzz, &reply(json!({ "success": false, "error": "Offline." })));
        assert_eq!(failed, InstallPreviewResult { preview: None, error: Some("Offline.".to_string()) });
    }

    #[test]
    fn a_located_install_needs_success_and_a_path() {
        let found = located(&reply(json!({ "success": true, "path": "D:/G" })));
        assert_eq!((found.ok, found.path.as_deref()), (true, Some("D:/G")));
        let cancelled = located(&reply(json!({ "success": false, "cancelled": true })));
        assert_eq!((cancelled.ok, cancelled.cancelled, cancelled.error), (false, true, None));
        assert!(!located(&reply(json!({ "success": true }))).ok);
    }

    #[test]
    fn news_reads_its_lists_and_slides() {
        let data: NewsData = parse(&json!({
            "guidance": { "news": { "contents": [{ "content": "Patch", "time": "03/15", "jumpUrl": "https://x" }] } },
            "slideshow": [{ "jumpUrl": "https://y" }],
        }));
        let news = data.guidance.and_then(|g| g.news).unwrap();
        assert_eq!(news.contents[0].jump_url, "https://x");
        assert_eq!(data.slideshow[0].url, None);
    }
}

#[cfg(test)]
mod ipc_tests {
    use crate::views::data::{game, GraphicsApi, ResourceQuality};

    use super::{customization, customization_keys, norm_slice, quality_check, QualityFiles, *};

    // ------------ Backend Bridge Tests ------------
    // Config, library and settings reads that fail or come back partly filled, the customization and quality readers,
    // playtime, the window events, the normalisers and the word lists.

    fn reply(value: Value) -> Reply {
        Reply::new(value)
    }

    fn values(pairs: &[(&str, Value)]) -> Map<String, Value> {
        pairs.iter().map(|(key, value)| (key.to_string(), value.clone())).collect()
    }

    #[test]
    fn reads_a_games_settings_in_one_targeted_get_config_call() {
        let keys = game_config_keys(GameId::Wuwa);
        assert_eq!(keys.len(), 15);
        assert!(keys.iter().all(|key| key.starts_with("games.wuwa.")));
        let mut cfg: Map<String, Value> = keys.iter().map(|key| (key.clone(), Value::Null)).collect();
        cfg.extend(values(&[
            ("games.wuwa.autoUpdate", json!(false)),
            ("games.wuwa.autoUpdateSchedule", json!("weekly")),
            ("games.wuwa.launchArgs", json!("-dx11")),
            ("games.wuwa.launchViaSteam", json!(false)),
            ("games.wuwa.launchEnv", json!("DXVK_HUD=1")),
            ("games.wuwa.highPriority", json!("true")),
        ]));
        let config = game_config(GameId::Wuwa, &cfg);
        let prefs = GameUpdatePrefs {
            auto_update: false,
            auto_update_on_startup: true,
            auto_update_schedule: UpdateSchedule::Weekly,
        };
        let wanted = GameConfig {
            prefs,
            launch_args: "-dx11".to_string(),
            launch_env: "DXVK_HUD=1".to_string(),
            high_priority: true,
            overlay: true,
            ..GameConfig::default()
        };
        assert_eq!(config, wanted);
    }

    #[test]
    fn an_unknown_schedule_falls_back_to_daily() {
        let cfg = values(&[("games.zzz.autoUpdateSchedule", json!("hourly"))]);
        assert_eq!(game_config(GameId::Zzz, &cfg).prefs.auto_update_schedule, UpdateSchedule::Daily);
    }

    #[test]
    fn reads_only_the_library_key_for_the_library() {
        let read = library(Some(&reply(
            json!({ "success": true, "value": { "visible": ["wuwa", "wuwa", "nope"], "setupComplete": true } }),
        )));
        assert_eq!(read, LibraryRead::Saved(LibraryConfig { visible: vec![GameId::Wuwa], setup_complete: true }));
    }

    #[test]
    fn tells_a_failed_library_read_from_a_first_run_with_nothing_saved() {
        assert_eq!(library(None), LibraryRead::Failed);
        assert_eq!(library(Some(&reply(json!({ "success": true, "value": null })))), LibraryRead::Empty);
        assert_eq!(library(Some(&reply(json!({ "success": true })))), LibraryRead::Empty);
        let odd = library(Some(&reply(json!({ "success": true, "value": { "visible": "wuwa" } }))));
        assert_eq!(odd, LibraryRead::Saved(LibraryConfig::default()));
    }

    #[test]
    fn gives_no_game_list_customization_or_game_settings_when_the_config_read_has_no_values() {
        assert_eq!(config_values(&reply(json!({ "success": true }))), None);
        assert_eq!(config_values(&reply(json!({ "success": true, "values": [1] }))), None);
        let found = config_values(&reply(json!({ "success": true, "values": { "a": 1 } })));
        assert_eq!(found, Some(values(&[("a", json!(1))])));
    }

    #[test]
    fn the_settings_read_keeps_string_values_and_a_well_formed_notice() {
        let raw = json!({
            "success": true,
            "settings": { "language": "en", "uiScale": "100", "odd": 5 },
            "configNotice": { "type": "warning", "title": "Config", "text": "Read only.", "saveBlocked": true },
        });
        let read = settings_reply(Some(&reply(raw)));
        assert_eq!(read.settings.len(), 2);
        assert_eq!(read.settings["uiScale"], "100");
        let notice = read.config_notice.unwrap();
        assert_eq!((notice.kind, notice.save_blocked), (NotifType::Warning, true));
        let partial = settings_reply(Some(&reply(json!({ "configNotice": { "title": "No text" } }))));
        assert_eq!(partial.config_notice, None);
        let plain =
            settings_reply(Some(&reply(json!({ "configNotice": { "title": "T", "text": "X", "type": "odd" } }))));
        assert_eq!(plain.config_notice.map(|n| (n.kind, n.save_blocked)), Some((NotifType::Info, false)));
        assert_eq!(settings_reply(None), SettingsReply::default());
    }

    #[test]
    fn customization_keeps_known_values_and_lowercases_colors() {
        let cfg = values(&[
            ("wallpaper", json!({ "wuwa": { "type": "custom", "path": "C:/a.png" }, "nope": {}, "zzz": null })),
            ("gameIcons", json!([])),
            ("games.wuwa.graphicsApi", json!("dx12")),
            ("games.zzz.graphicsApi", json!("vulkan")),
            ("games.wuwa.resourceQuality", json!("uhd")),
            ("games.wuwa.playtimeColor", json!(" #A1B2C3 ")),
            ("games.zzz.playtimeColor", json!("red")),
            ("games.wuwa.voicePackLanguage", json!("ja-jp")),
            ("games.zzz.voicePackLanguage", json!("fr-fr")),
        ]);
        let read = customization(&cfg);
        assert_eq!(
            read.wallpaper[&GameId::Wuwa],
            MediaSlice { kind: MediaType::Custom, path: Some("C:/a.png".to_string()) }
        );
        assert_eq!(read.wallpaper[&GameId::Zzz], MediaSlice::default());
        assert_eq!(read.wallpaper.len(), 2);
        assert!(read.game_icons.is_empty());
        assert_eq!(read.graphics_api, HashMap::from([(GameId::Wuwa, GraphicsApi::Dx12)]));
        assert_eq!(read.resource_quality, HashMap::from([(GameId::Wuwa, ResourceQuality::Uhd)]));
        assert_eq!(read.playtime_color, HashMap::from([(GameId::Wuwa, "#a1b2c3".to_string())]));
        assert_eq!(read.voice_pack, HashMap::from([(GameId::Wuwa, VoicePackLanguage::JaJp)]));
        assert_eq!(customization_keys().len(), 2 + 4 * GameId::ALL.len());
    }

    #[test]
    fn resource_quality_drops_unknown_qualities_and_half_sizes() {
        let raw = json!({
            "installed": ["hd", "8k", 3],
            "sizes": { "hd": { "downloadBytes": 10, "installBytes": 20 }, "sd": { "downloadBytes": 1 }, "8k": {} },
            "steamQuality": "sd",
        });
        let read = resource_quality(Some(&raw));
        assert_eq!(read.installed, [ResourceQuality::Hd]);
        let sizes = read.sizes.unwrap();
        assert_eq!(sizes.len(), 1);
        assert_eq!(sizes[&ResourceQuality::Hd], QualitySize { download_bytes: 10.0, install_bytes: 20.0 });
        assert_eq!(read.steam_quality, Some(ResourceQuality::Sd));
        let empty = resource_quality(Some(&json!({ "sizes": {} })));
        assert_eq!((empty.sizes, empty.steam_quality), (None, None));
        assert_eq!(resource_quality(None), ResourceQualityInfo::default());
    }

    #[test]
    fn a_quality_check_needs_both_qualities_and_keeps_counted_files() {
        let good = reply(json!({
            "success": true, "selected": "hd", "launchWith": "sd", "onDisk": ["sd", "x"],
            "files": { "hd": { "present": 3, "total": 9 }, "sd": { "present": "all" } },
        }));
        let check = quality_check(&good).unwrap();
        assert_eq!((check.selected, check.launch_with), (ResourceQuality::Hd, ResourceQuality::Sd));
        assert_eq!(check.on_disk, [ResourceQuality::Sd]);
        assert_eq!(check.files, HashMap::from([(ResourceQuality::Hd, QualityFiles { present: 3.0, total: 9.0 })]));
        let failed = reply(json!({ "success": false, "error": "No files.", "selected": "hd", "launchWith": "hd" }));
        assert_eq!(quality_check(&failed), Err("No files.".to_string()));
        assert_eq!(quality_check(&reply(json!({ "success": true, "selected": "hd" }))), Err(t("common.genericError")));
    }

    #[test]
    fn the_fps_unlock_and_steam_reads_start_from_their_defaults() {
        let fps: FpsUnlock = parse(&json!({ "supported": true, "session": { "state": "ready" } }));
        assert!(fps.supported && !fps.enabled);
        assert_eq!((fps.target_fps, fps.background_fps), (120.0, 30.0));
        assert_eq!(fps.session.state, FpsUnlockState::Ready);
        assert_eq!(parse::<FpsUnlock>(&Value::Null), FpsUnlock::default());
        let status = fps_unlock_status(&json!({ "gameId": "hsr", "state": "weird" }));
        assert_eq!(status, FpsUnlockStatus { game_id: "hsr".to_string(), state: FpsUnlockState::Idle, error: None });
        let patch = FpsUnlockPatch { enabled: Some(true), target_fps: Some(144.0), ..FpsUnlockPatch::default() };
        assert_eq!(json!(patch), json!({ "enabled": true, "targetFps": 144.0 }));
        let none = steam_install(None, false);
        assert_eq!((none.is_steam_install, none.launch_via_steam), (false, true));
        let found = steam_install(Some(&json!({ "isSteamInstall": true, "steamFound": 1 })), false);
        assert_eq!(found, SteamInstall { is_steam_install: true, steam_found: false, launch_via_steam: false });
    }

    #[test]
    fn playtime_without_a_dashboard_is_empty() {
        assert_eq!(playtime(None), PlaytimeData::default());
        assert_eq!(playtime(Some(&json!({ "pill": { "wuwa": {} } }))), PlaytimeData::default());
        let raw = json!({
            "pill": { "wuwa": { "allTimeMinutes": 90, "sessions": 3, "lastPlayed": null } },
            "dashboard": { "daily": { "2026-03-15": { "wuwa": 30 } }, "recentSessions": [{ "gameId": "wuwa", "start": 5, "minutes": 2 }] },
        });
        let data = playtime(Some(&raw));
        assert_eq!(data.pill["wuwa"].all_time_minutes, 90.0);
        assert_eq!(data.dashboard.daily["2026-03-15"]["wuwa"], 30.0);
        let session = &data.dashboard.recent_sessions[0];
        assert_eq!((session.start, session.end, session.live), (5.0, None, false));
    }

    #[test]
    fn the_app_version_and_build_fall_back() {
        let none = app_info_of(None, &reply(Value::Null));
        assert_eq!(none, AppInfo { version: "0.0.0".to_string(), build_type: BuildType::Stable });
        let beta = app_info_of(Some(&reply(json!({ "version": "5.1.1" }))), &reply(json!({ "buildType": "beta" })));
        assert_eq!(beta, AppInfo { version: "5.1.1".to_string(), build_type: BuildType::Beta });
        assert_eq!(channel_label(BuildType::Beta), t("ipc.channel.beta"));
    }

    #[test]
    fn window_and_network_events_read_as_the_web_did() {
        assert!(network_status_changed(&Value::Null));
        assert!(!network_status_changed(&json!({ "isOnline": false })));
        assert!(renderer_power_save(&Value::Null));
        assert!(!renderer_power_save(&json!(false)));
        assert!(window_covered(&json!(true)));
        assert!(!window_covered(&json!(1)));
        assert!(window_maximized_changed(&json!({ "maximized": 1 })));
        assert!(!window_maximized_changed(&json!({})));
        assert_eq!(games_detected(&json!({ "gameIds": ["wuwa", 5] })), ["wuwa", "5"]);
        assert!(games_detected(&json!({ "gameIds": "wuwa" })).is_empty());
        assert_eq!(installation_complete(&json!({ "gameId": "zzz" })), ("zzz".to_string(), None));
    }

    #[test]
    fn media_slices_and_server_wallpapers_take_their_defaults() {
        assert_eq!(norm_slice(&Value::Null), MediaSlice::default());
        let slice = MediaSlice { kind: MediaType::Custom, path: Some("C:/w.mp4".to_string()) };
        assert_eq!(slice.wire(), json!({ "type": "custom", "path": "C:/w.mp4" }));
        let media = remote_media(&json!({ "media": { "dna": { "wallpaper": "", "static": "C:/s.webp" }, "x": {} } }));
        assert_eq!(media.len(), 1);
        assert_eq!(media[&GameId::Dna], RemoteMedia { wallpaper: None, still: Some("C:/s.webp".to_string()) });
        assert!(remote_media(&Value::Null).is_empty());
        assert_eq!(ready_regions(&json!({ "ready": ["hi3-jp", "nope", 3] })), [GameId::Hi3Jp]);
        assert!(ready_regions(&Value::Null).is_empty());
        let read = json!({ "media": { "hi3": { "static": "C:/h.webp" }, "hi3-jp": { "static": "C:/old.webp" } } });
        let shared = remote_media(&read);
        assert_eq!(shared[&GameId::Hi3Jp], shared[&GameId::Hi3]);
        assert_eq!(shared.len(), 6);
        assert_eq!(default_graphics_api(GameId::Wuwa), game(GameId::Wuwa).graphics_api_default);
        assert_eq!(applied_voice_packs(Some(&json!({ "languages": null }))), None);
        assert_eq!(applied_voice_packs(Some(&json!({ "languages": ["ja-jp"] }))), Some(vec!["ja-jp".to_string()]));
    }

    #[test]
    fn the_normalisers_coerce_untrusted_values() {
        assert_eq!(num(&json!(3.5), 0.0), 3.5);
        assert_eq!(num(&json!("3"), 7.0), 7.0);
        assert_eq!(str_or_null(&json!("")), None);
        assert_eq!(str_or_null(&json!("a")).as_deref(), Some("a"));
        assert_eq!(string(&json!(5)), "");
        assert!(rec(&json!([])).is_none() && rec(&json!({})).is_some());
        assert_eq!(id_of(&json!({ "gameId": "wuwa" })), "wuwa");
        assert_eq!(id_of(&json!({ "gameId": 7 })), "7");
        assert_eq!(id_of(&Value::Null), "");
        assert_eq!(id_of(&json!({ "gameId": null })), "");
    }

    #[test]
    fn word_lists_name_every_choice_and_vocabularies_read_unknowns_as_their_default() {
        let qualities: Vec<ResourceQuality> = RESOURCE_QUALITY_OPTIONS.iter().map(|choice| choice.value).collect();
        assert_eq!(qualities, ResourceQuality::ALL);
        assert_eq!(RESOURCE_QUALITY_OPTIONS[2].label(), t("ipc.quality.uhd"));
        assert_eq!(DEFAULT_RESOURCE_QUALITY, ResourceQuality::Hd);
        let voices: Vec<VoicePackLanguage> = VOICE_PACK_OPTIONS.iter().map(|choice| choice.value).collect();
        assert_eq!(voices, VoicePackLanguage::ALL);
        assert_eq!(VOICE_PACK_OPTIONS[0].label(), t("ipc.voicePack.en"));
        assert_eq!(DEFAULT_VOICE_PACK, VoicePackLanguage::default());
        assert_eq!(parse::<FpsSession>(&json!({ "state": 3 })).state, FpsUnlockState::Idle);
        assert_eq!("weekly".parse::<UpdateSchedule>(), Ok(UpdateSchedule::Weekly));
        assert_eq!(UpdateSchedule::Off.as_str(), "off");
    }

    #[derive(serde::Deserialize, Default, Debug, PartialEq)]
    #[serde(default, rename_all = "camelCase")]
    struct Named {
        name: String,
        play_count: u32,
        rows: Vec<Named>,
    }

    #[test]
    fn a_null_field_counts_as_missing_instead_of_dropping_the_whole_reply() {
        let named: Named =
            parse(&json!({ "name": null, "playCount": 4, "rows": [{ "name": "a", "playCount": null }] }));
        assert_eq!(named.name, "");
        assert_eq!(named.play_count, 4);
        assert_eq!(named.rows, vec![Named { name: "a".into(), ..Named::default() }]);
    }
}
