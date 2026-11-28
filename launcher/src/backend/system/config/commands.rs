// ------------ Settings Commands ------------
// What the window calls to read and change settings: the keys it may write and how each value is checked, switching
// games and finding their install folders, and the general behavior settings.
use std::path::Path;

use serde_json::{json, Map, Value};

use crate::backend::library::game_profiles::{self, GAME_IDS};
use crate::backend::{
    arg_str, backend, err_response, known_profile_or_error, library::game_file_ops, ok_response, ok_with,
};
use super::super::fs_util::dialog::{pick_file, pick_folder, Pick};
use super::super::host::{self, App};
use super::super::platform;
use super::{sanitize_behavior, transfer_settings, LauncherConfig};

// ------------ Config Commands ------------
// Reading config for the window, with some keys kept out of its reach, setting a value from the backend, and applying
// each game's voice pack language and content tags.

// Stores a config value from the backend, bypassing the window's write checks.
pub(crate) fn set_config_value(app: &App, key: &str, value: Value) {
    backend(app).config.set(key, value);
}

// Tells whether the window may read a config key, which keeps the account out of its reach.
fn config_key_readable(key: &str) -> bool {
    key != "account" && !key.starts_with("account.")
}

// Answers the window's request for one config key or a list of keys, refusing account keys.
pub(in crate::backend) async fn get_config(app: &App, args: &[Value]) -> Result<Value, String> {
    if let Some(key) = arg_str(args, 0) {
        if !config_key_readable(key) {
            return Ok(err_response(format!("'{key}' cannot be read by the interface")));
        }
        return Ok(ok_with(json!({ "value": backend(app).config.get(key) })));
    }
    if let Some(keys) = args.first().and_then(Value::as_array) {
        let config = &backend(app).config;
        let mut values = Map::new();
        for key in keys {
            let Some(key) = key.as_str().filter(|k| !k.is_empty()) else {
                return Ok(err_response("Config keys must be non-empty strings"));
            };
            if !config_key_readable(key) {
                return Ok(err_response(format!("'{key}' cannot be read by the interface")));
            }
            values.insert(key.to_string(), config.get(key));
        }
        return Ok(ok_with(json!({ "values": values })));
    }
    Ok(err_response("Name the config keys to read."))
}

// Reads a content tag list from a config value, or none when it isn't a list.
pub(crate) fn parse_content_tags(value: &Value) -> Option<Vec<String>> {
    let list = value.as_array()?;
    Some(
        list.iter()
            .filter_map(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

// Applies each game's saved voice pack language and content tags to its profile.
pub(crate) fn apply_game_packs(config: &LauncherConfig) {
    for id in GAME_IDS {
        if let Value::String(lang) = config.get(&format!("games.{id}.voicePackLanguage")) {
            game_profiles::set_audio_language(id, &lang);
        }
        let tags = config.get(&format!("games.{id}.contentTags"));
        game_profiles::set_content_tags(id, parse_content_tags(&tags));
    }
}

// ------------ What the Window May Change ------------
// The list of settings the interface can write, with the type each one must have, and the handler that applies a change.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ValueKind {
    Bool,
    Str,
    StrArray,
    StrArrayOrNull,
}

impl ValueKind {
    // Tells whether a value has the type this setting kind needs.
    fn accepts(self, value: &Value) -> bool {
        match self {
            ValueKind::Bool => value.is_boolean(),
            ValueKind::Str => value.is_string(),
            ValueKind::StrArray => value
                .as_array()
                .is_some_and(|list| list.iter().all(Value::is_string)),
            ValueKind::StrArrayOrNull => value.is_null() || ValueKind::StrArray.accepts(value),
        }
    }
}

const WRITABLE_KEYS: &[(&str, ValueKind)] = &[
    ("behavior.modsEnabled", ValueKind::Bool),
    ("library.visible", ValueKind::StrArray),
    ("library.setupComplete", ValueKind::Bool),
];

const WRITABLE_GAME_KEYS: &[(&str, ValueKind)] = &[
    ("autoUpdate", ValueKind::Bool),
    ("autoUpdateOnStartup", ValueKind::Bool),
    ("autoUpdateSchedule", ValueKind::Str),
    ("contentTags", ValueKind::StrArrayOrNull),
    ("graphicsApi", ValueKind::Str),
    ("launchArgs", ValueKind::Str),
    ("launchViaSteam", ValueKind::Bool),
    ("playtimeColor", ValueKind::Str),
    ("resourceQuality", ValueKind::Str),
    ("shaderPrecompile", ValueKind::Bool),
    ("shaderRecord", ValueKind::Bool),
    ("voicePackLanguage", ValueKind::Str),
];

// Checks that the window may write this key with a value of the right type.
fn renderer_may_write(key: &str, value: &Value) -> Result<(), String> {
    if let Some((_, kind)) = WRITABLE_KEYS.iter().find(|(k, _)| *k == key) {
        return if kind.accepts(value) {
            Ok(())
        } else {
            Err(format!("the value for '{key}' has the wrong type"))
        };
    }

    if let Some(rest) = key.strip_prefix("games.") {
        if let Some((id, leaf)) = rest.split_once('.') {
            if !game_profiles::is_known_game_id(id) {
                return Err(format!("'{id}' is not a known game"));
            }
            if let Some((_, kind)) = WRITABLE_GAME_KEYS.iter().find(|(k, _)| *k == leaf) {
                return if kind.accepts(value) {
                    Ok(())
                } else {
                    Err(format!("the value for '{key}' has the wrong type"))
                };
            }
        }
    }

    Err(format!("'{key}' is not a setting the interface may change"))
}

const SETTING_LOG_MAX_CHARS: usize = 120;

// Shortens a setting value for the log to at most 120 characters.
pub(super) fn setting_log_value(value: &str) -> String {
    if value.chars().count() <= SETTING_LOG_MAX_CHARS {
        return value.to_string();
    }
    let head: String = value.chars().take(SETTING_LOG_MAX_CHARS).collect();
    format!("{head}...")
}

// Tells whether a library change matters, ignoring a reordered visible list.
fn library_change_needs_sync(key: &str, previous: &Value, value: &Value) -> bool {
    if key != "library.visible" {
        return previous != value;
    }
    let ids = |list: &Value| -> std::collections::BTreeSet<String> {
        list.as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    };
    ids(previous) != ids(value)
}

// Applies a config write from the window after checking it, then wakes what depends on that key.
pub(in crate::backend) async fn set_config(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(key) = args
        .first()
        .and_then(|v| v.as_str())
        .filter(|k| !k.is_empty())
    else {
        return Ok(err_response("Failed to set config value"));
    };
    let value = args.get(1).cloned().unwrap_or(Value::Null);

    if let Err(reason) = renderer_may_write(key, &value) {
        log::warn!("[config] Rejected a set-config write: {reason}");
        return Ok(err_response(format!(
            "Failed to set config value: {reason}"
        )));
    }
    if let Some(id) = key
        .strip_prefix("games.")
        .and_then(|rest| rest.strip_suffix(".voicePackLanguage"))
    {
        super::game_profiles::set_audio_language(id, value.as_str().unwrap_or_default());
        crate::backend::downloads::engine::invalidate_preview(id);
    }
    if let Some(id) = key
        .strip_prefix("games.")
        .and_then(|rest| rest.strip_suffix(".contentTags"))
    {
        super::game_profiles::set_content_tags(id, parse_content_tags(&value));
        crate::backend::downloads::engine::invalidate_preview(id);
    }
    let previous = key
        .starts_with("library.")
        .then(|| backend(app).config.get(key));
    set_config_value(app, key, value.clone());
    let shown = value.as_str().map_or_else(|| value.to_string(), str::to_string);
    log::info!("[settings] {key} = {}", setting_log_value(&shown));
    let game_key = key.strip_prefix("games.").and_then(|rest| rest.split_once('.'));
    if let Some((id, "shaderRecord")) = game_key.filter(|_| value == Value::Bool(false)) {
        crate::backend::shaders::recorder::stop(app, id, crate::backend::shaders::recorder::TURNED_OFF);
    }
    if let Some((id, "shaderRecord")) = game_key.filter(|_| value == Value::Bool(true)) {
        crate::backend::shaders::markers::accept_now(app, id);
    }
    let game_key = game_key.map(|(_, name)| name);
    let shader_key =
        matches!(game_key, Some("shaderPrecompile" | "graphicsApi" | "modsEnabled"));
    if key == "behavior.modsEnabled" || shader_key {
        backend(app).shaders.settings_changed();
    }
    if key == "behavior.modsEnabled" {
        crate::backend::mods::xxmi::wake();
    }
    if previous.is_some_and(|previous| library_change_needs_sync(key, &previous, &value)) {
        backend(app).wallpaper.wake("after a library change");
    }
    let _ = app.emit("settings-changed", json!({ "key": key, "value": value }));
    Ok(ok_response())
}

// Returns the launcher's version to the window.
pub(in crate::backend) async fn get_app_version(_app: &App) -> Result<Value, String> {
    Ok(ok_with(json!({
        "version": host::VERSION
    })))
}

// ------------ Game Selection and Paths ------------
// Switching the active game, browsing for or auto-detecting an install folder, and choosing a custom launcher.

// Switches the active game and fetches its wallpaper when it isn't cached yet.
pub(in crate::backend) async fn set_active_game(app: &App, args: &[Value]) -> Result<Value, String> {
    let requested = args.first().and_then(|v| v.as_str()).unwrap_or("");
    if let Some(refusal) = crate::backend::unknown_game_refusal(Some(requested)) {
        return Ok(refusal);
    }
    let profile = game_profiles::profile(requested);
    let id = game_profiles::profile_id(profile).to_string();
    set_config_value(app, "behavior.activeGameId", json!(id));
    backend(app).wallpaper.wake_if_uncached(&id);
    Ok(ok_with(json!({ "activeGameId": id })))
}

// Returns the folder a game path picker opens in, from the current path or a default install folder.
pub(in crate::backend) fn browse_start_dir(app: &App, profile: &Value) -> Option<String> {
    let key = format!("games.{}.gamePath", game_profiles::profile_id(profile));
    let current = backend(app).config.get(&key);
    let current_parent = current
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| Path::new(s).parent().map(Path::to_path_buf));
    current_parent
        .into_iter()
        .chain(
            game_profiles::default_install_dirs(profile)
                .into_iter()
                .filter_map(|(_, dir)| dir.parent().map(Path::to_path_buf)),
        )
        .find(|dir| dir.is_dir())
        .map(|dir| dir.to_string_lossy().into_owned())
}

// Refuses to locate a game while it has a download, repair, move or uninstall running or queued.
fn refuse_locate_beside_job(app: &App, profile: &Value) -> Option<Value> {
    let id = game_profiles::profile_id(profile);
    if !backend(app).engine.queue.has_job_for(id) && !game_file_ops::is_uninstalling(id) {
        return None;
    }
    log::info!("Refusing to locate {id} because it has an operation running or queued.");
    Some(err_response(format!(
        "Finish or cancel {}'s current download, repair or move first.",
        game_profiles::display_name(profile)
    )))
}

// Saves a located install path and clears any pending install and its install markers.
fn adopt_located_path(app: &App, profile: &Value, resolved: &str, picked: Option<&str>) {
    let id = game_profiles::profile_id(profile);
    set_config_value(app, &format!("games.{id}.gamePath"), json!(resolved));
    crate::backend::downloads::file_channels::clear_pending_install(app, id);
    crate::backend::downloads::validator::clear_install_marker(Path::new(resolved));
    if let Some(picked) = picked.filter(|p| *p != resolved) {
        crate::backend::downloads::validator::clear_install_marker(Path::new(picked));
    }
}

// Lets the user pick a game's install folder, checks it and saves the resolved path.
pub(in crate::backend) async fn browse_game_path(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match known_profile_or_error(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    if let Some(refusal) = refuse_locate_beside_job(app, profile) {
        return Ok(refusal);
    }

    let selected = pick_folder(
        Pick {
            title: format!("Select {} Installation Folder", game_profiles::display_name(profile)),
            default_path: browse_start_dir(app, profile),
            ..Pick::default()
        },
    )
    .await?;
    let Some(selected) = selected else {
        return Ok(cancelled_pick());
    };

    let selected_for_walk = selected.clone();
    let validation = host::spawn_blocking(move || {
        game_profiles::validate_game_path_for_profile(&selected_for_walk, profile)
    })
    .await
    .map_err(|e| e.to_string())?;

    if validation.is_valid {
        if let Some(refusal) = refuse_locate_beside_job(app, profile) {
            return Ok(refusal);
        }
        let resolved = validation.resolved_path.unwrap_or_else(|| selected.clone());
        adopt_located_path(app, profile, &resolved, Some(&selected));
        game_profiles::resolve_audio_language(app, profile, Path::new(&resolved), None).await;
        Ok(ok_with(json!({ "path": resolved })))
    } else {
        Ok(err_response(
            validation.error.as_deref().unwrap_or("Invalid game path"),
        ))
    }
}

const LAUNCHER_EXTENSIONS: [&str; 3] = ["exe", "bat", "cmd"];

// Returns the answer the window gets when the user cancels a picker.
pub(super) fn cancelled_pick() -> Value {
    json!({ "success": false, "cancelled": true })
}

// Lets the user pick a program that starts the game, or clears the custom launcher.
pub(in crate::backend) async fn set_custom_launcher(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(game_id) = args.first().and_then(Value::as_str) else {
        return Ok(err_response("No game was given."));
    };
    if !game_profiles::is_known_game_id(game_id) {
        return Ok(err_response(format!("'{game_id}' is not a known game.")));
    }
    let key = format!("games.{game_id}.customLauncher");

    if args.get(1).and_then(Value::as_str) != Some("pick") {
        set_config_value(app, &key, Value::String(String::new()));
        log::info!("[config] the custom launcher for {game_id} was cleared");
        return Ok(ok_with(json!({ "path": "" })));
    }

    let picked = pick_file(
        Pick {
            title: "Choose the program that starts the game".into(),
            filters: &[("Program", &LAUNCHER_EXTENSIONS)],
            ..Pick::default()
        },
    )
    .await?;
    let Some(path) = picked else {
        return Ok(cancelled_pick());
    };

    let candidate = Path::new(&path);
    if !candidate
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            LAUNCHER_EXTENSIONS
                .iter()
                .any(|ok| e.eq_ignore_ascii_case(ok))
        })
    {
        return Ok(err_response("Pick a program: an .exe, .bat or .cmd file."));
    }
    if !candidate.is_file() {
        return Ok(err_response(format!("There is no file at {path}.")));
    }

    set_config_value(app, &key, Value::String(path.clone()));
    log::info!("[config] the custom launcher for {game_id} is now {path}");
    Ok(ok_with(json!({ "path": path })))
}

// Looks for the game in Peebify's default install folders and saves it when found.
pub(in crate::backend) async fn detect_default_game_path(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let profile = match known_profile_or_error(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    if let Some(refusal) = refuse_locate_beside_job(app, profile) {
        return Ok(refusal);
    }

    let (found, unfinished) = host::spawn_blocking(move || {
        let found = game_profiles::install_in_default_dirs(profile);
        let unfinished = found.is_none()
            && game_profiles::default_install_dirs(profile)
                .iter()
                .any(|(_, dir)| {
                    dir.is_dir() && game_profiles::is_unfinished_fresh_install(dir, dir)
                });
        (found, unfinished)
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Some(resolved) = found {
        if let Some(refusal) = refuse_locate_beside_job(app, profile) {
            return Ok(refusal);
        }
        adopt_located_path(app, profile, &resolved, None);
        game_profiles::resolve_audio_language(app, profile, Path::new(&resolved), None).await;
        return Ok(ok_with(json!({ "path": resolved })));
    }
    if unfinished {
        return Ok(err_response(
            "The install at Peebify's default location never finished. Install the game again to pick up where it stopped.",
        ));
    }
    Ok(err_response(
        "Nothing installed at Peebify's default install location.",
    ))
}

// ------------ Behavior Settings ------------
// Reads and saves the general launcher settings, merging in only what changed.

// Returns the general settings as flat text values, with the startup config notice.
pub(in crate::backend) async fn get_settings(app: &App) -> Result<Value, String> {
    let behavior = backend(app).config.get("behavior");
    let mut flat = Map::new();
    if let Some(b) = behavior.as_object() {
        for (k, v) in b {
            let s = match v {
                Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            flat.insert(k.clone(), json!(s));
        }
        let truthy = |v: Option<&Value>| match v {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
            Some(Value::String(s)) => !s.is_empty(),
            _ => false,
        };
        flat.insert(
            "animatedWallpaper".to_string(),
            json!(if truthy(b.get("disableAnimations")) {
                "false"
            } else {
                "true"
            }),
        );
        super::super::updater::settings_view(b, &mut flat);
    }
    Ok(ok_with(json!({
        "settings": Value::Object(flat),
        "configNotice": backend(app).config.startup_notice(),
    })))
}

const BACKEND_OWNED_BEHAVIOR: [&str; 3] = ["modsPath", "overlayCaptureFolder", "activeGameId"];

// Checks that a setting id may be set directly, refusing those with their own control.
fn setting_may_write(key: &str) -> Result<(), String> {
    if key.is_empty() || key.contains('.') {
        return Err(format!("'{key}' is not a setting id"));
    }
    if BACKEND_OWNED_BEHAVIOR.contains(&key)
        || crate::backend::overlay::HOTKEYS.iter().any(|(id, _, _)| *id == key)
    {
        return Err(format!("'{key}' has its own control and cannot be set directly"));
    }
    Ok(())
}

// Turns a setting id and text value into the stored behavior changes.
fn setting_delta(key: &str, value: &str) -> Map<String, Value> {
    if let Some(delta) = super::super::updater::setting_delta(key, value) {
        return delta;
    }
    let mut delta = Map::new();
    match key {
        "animatedWallpaper" => {
            delta.insert("disableAnimations".to_string(), json!(value != "true"));
        }
        _ if value == "true" || value == "false" => {
            delta.insert(key.to_string(), json!(value == "true"));
        }
        _ => {
            delta.insert(key.to_string(), json!(value));
        }
    }
    delta
}

// Saves one general setting from the window and wakes what depends on it.
pub(in crate::backend) async fn set_setting(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(key) = args
        .first()
        .and_then(|v| v.as_str())
        .filter(|k| !k.is_empty())
    else {
        return Ok(err_response("Missing setting id"));
    };
    let value = args
        .get(1)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    if let Err(reason) = setting_may_write(key) {
        log::warn!("[config] Rejected a set-setting write: {reason}");
        return Ok(err_response(format!("Failed to save the setting: {reason}")));
    }

    let saved = save_behavior_settings(app, &[Value::Object(setting_delta(key, &value))]).await?;
    if saved.get("success") != Some(&Value::Bool(true)) {
        return Ok(saved);
    }
    log::info!("[settings] {key} = {}", setting_log_value(&value));
    if key == "animatedWallpaper" && value == "true" {
        backend(app).wallpaper.wake("after animated wallpapers were turned on");
    }
    if key == "peebifyContent" && value == "true" {
        backend(app).wallpaper.wake("after Peebify online content was turned on");
        crate::backend::shaders::policy::spawn_refresh(app);
    }
    if key.starts_with("overlay") {
        backend(app).overlay.on_setting_changed(key);
    }
    if key == "uiScale" {
        backend(app).window.apply_ui_scale();
    }
    if key.starts_with("shader") || key == "modsEnabled" || key == "peebifyContent" {
        backend(app).shaders.settings_changed();
    }
    if key == "checkForUpdates" || key == "allowRollback" {
        super::super::updater::setting_changed(app, key, &value);
    }
    if key.starts_with("download") {
        let behavior = backend(app).config.get("behavior");
        super::super::http::shared_transfer().apply_settings(transfer_settings(&behavior));
    }
    let _ = app.emit("settings-changed", json!({ "key": key, "value": value }));
    Ok(saved)
}

// Merges changes into the behavior settings and tells whether remembering the window was just turned on.
fn merge_behavior(behavior: &mut Value, delta: &Map<String, Value>) -> bool {
    let current = behavior.take();
    let mut updated = current.as_object().cloned().unwrap_or_default();
    for (k, v) in delta {
        updated.insert(k.clone(), v.clone());
    }
    let mut wrapper = json!({ "behavior": Value::Object(updated) });
    sanitize_behavior(&mut wrapper);
    *behavior = wrapper["behavior"].take();
    delta.get("rememberWindowState") == Some(&Value::Bool(true))
        && current["rememberWindowState"] != Value::Bool(true)
}

// Saves changed behavior settings, updating start with Windows first and failing if that can't be changed.
pub(super) async fn save_behavior_settings(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let Some(new_behavior) = args.first().and_then(|v| v.as_object()) else {
        return Ok(err_response("Invalid behavior settings payload"));
    };

    let before = backend(app).config.get("behavior");

    let mut note = None;
    if let Some(new_boot) = new_behavior.get("startOnBoot") {
        if *new_boot != before["startOnBoot"] {
            let enable = new_boot.as_bool().unwrap_or(false);
            match platform::manage_windows_startup(enable).await {
                Ok(partial) => {
                    log::info!(
                        "[config] Start on boot {}",
                        if enable { "enabled" } else { "disabled" }
                    );
                    note = partial;
                }
                Err(e) => {
                    log::error!("[config] Failed to manage startup methods: {e}");
                    return Ok(err_response(format!(
                        "Could not update \"start on boot\": {e}"
                    )));
                }
            }
        }
    }

    let mut remember_turned_on = false;
    backend(app).config.update("behavior", |behavior| {
        remember_turned_on = merge_behavior(behavior, new_behavior);
        true
    });
    if remember_turned_on {
        backend(app).window.schedule_window_state_save();
    }
    if new_behavior.contains_key("modsEnabled") || new_behavior.contains_key("modsPath") {
        crate::backend::mods::xxmi::wake();
    }

    match note {
        Some(text) => Ok(ok_with(json!({
            "warningTitle": "Start with Windows",
            "warning": text,
        }))),
        None => Ok(ok_response()),
    }
}

#[cfg(test)]
mod write_allowlist_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_keys_the_interface_actually_writes_are_allowed() {
        for (key, value) in [
            ("behavior.modsEnabled", json!(true)),
            ("library.setupComplete", json!(true)),
            ("library.visible", json!(["wuwa", "zzz"])),
            ("games.wuwa.launchArgs", json!("-dx11")),
            ("games.wuwa.launchViaSteam", json!(false)),
            ("games.zzz.graphicsApi", json!("dx12")),
            ("games.genshin.voicePackLanguage", json!("ja-jp")),
            ("games.hsr.contentTags", json!(["en-us"])),
            ("games.pgr.autoUpdate", json!(true)),
            ("games.pgr.autoUpdateOnStartup", json!(false)),
            ("games.pgr.autoUpdateSchedule", json!("daily")),
        ] {
            assert!(
                renderer_may_write(key, &value).is_ok(),
                "the interface writes {key} but the allowlist rejects it"
            );
        }
    }

    #[test]
    fn state_the_backend_owns_is_refused() {
        for (key, value) in [
            ("games.wuwa.gamePath", json!(r"C:\Windows\System32")),
            ("behavior.modsPath", json!(r"C:\Users\me")),
            ("account.token", json!("stolen")),
            ("account", json!({ "token": "stolen" })),
            ("deviceId", json!("spoofed")),
            ("games.wuwa.pendingInstall", json!({})),
        ] {
            assert!(
                renderer_may_write(key, &value).is_err(),
                "{key} must not be renderer-writable"
            );
        }
    }

    #[test]
    fn a_whole_subtree_cannot_be_written_in_one_go() {
        assert!(
            renderer_may_write("games", &json!({ "wuwa": { "gamePath": r"C:\Windows" } })).is_err()
        );
        assert!(renderer_may_write("behavior", &json!({ "modsEnabled": true })).is_err());
        assert!(renderer_may_write("library", &json!({ "visible": [] })).is_err());
    }

    #[test]
    fn content_tags_accept_null_to_mean_every_pack() {
        assert!(renderer_may_write("games.nte.contentTags", &Value::Null).is_ok());
        assert_eq!(parse_content_tags(&Value::Null), None);
        assert!(renderer_may_write("games.nte.launchArgs", &Value::Null).is_err());
        assert!(renderer_may_write("games.nte.contentTags", &json!([1])).is_err());
    }

    #[test]
    fn set_setting_accepts_every_key_the_interface_writes() {
        for key in [
            "startOnBoot",
            "startOnBootAction",
            "launchAction",
            "closeAction",
            "animatedWallpaper",
            "timeFormat",
            "uiScale",
            "showNsfwMods",
            "overlayEnabled",
            "overlayAudioTracks",
            "overlayAudioDiscord",
            "modsEnabled",
            "modsPerPage",
            "downloadSpeedLimit",
            "downloadConnections",
            "downloadWhileGaming",
            "shaderPrecompile",
            "shaderBeforeLaunch",
            "shaderBackground",
            "shaderShareDownload",
            "shaderShareUpload",
            "shaderThreads",
            "shaderBackgroundThreads",
            "shaderCompileMemory",
            "shaderRecordLimit",
            "shaderRayTracing",
        ] {
            assert!(setting_may_write(key).is_ok(), "the interface writes {key}");
        }
    }

    #[test]
    fn set_setting_refuses_state_with_its_own_channel() {
        for key in [
            "modsPath",
            "overlayCaptureFolder",
            "activeGameId",
            "overlayHotkey",
            "overlayShotHotkey",
            "overlayRecHotkey",
            "",
            "account.token",
            "games.wuwa.gamePath",
        ] {
            assert!(setting_may_write(key).is_err(), "{key} must not be set-setting writable");
        }
    }

    #[test]
    fn a_behavior_merge_keeps_the_other_keys_and_reports_its_side_effects() {
        let delta = |v: Value| v.as_object().cloned().unwrap();
        let mut behavior = json!({
            "hideSocials": true,
            "rememberWindowState": false
        });
        let turned_on = merge_behavior(&mut behavior, &delta(json!({ "rememberWindowState": true })));
        assert!(turned_on);
        assert_eq!(behavior["hideSocials"], json!(true));
        assert_eq!(behavior["rememberWindowState"], json!(true));
        assert_eq!(behavior["closeAction"], json!("close"));

        let turned_on = merge_behavior(&mut behavior, &delta(json!({ "hideSocials": false })));
        assert!(!turned_on);
        assert_eq!(behavior["rememberWindowState"], json!(true));
        assert_eq!(behavior["hideSocials"], json!(false));
    }

    #[test]
    fn single_key_reads_never_reach_the_account() {
        assert!(!config_key_readable("account"));
        assert!(!config_key_readable("account.token"));
        assert!(config_key_readable("behavior.modsEnabled"));
        assert!(config_key_readable("games.wuwa"));
        assert!(config_key_readable("accountless"));
    }

    #[test]
    fn unknown_games_and_wrong_types_are_refused() {
        assert!(renderer_may_write("games.notagame.launchArgs", &json!("x")).is_err());
        assert!(renderer_may_write("games.wuwa.launchArgs", &json!(42)).is_err());
        assert!(renderer_may_write("games.wuwa.launchViaSteam", &json!("true")).is_err());
        assert!(renderer_may_write("library.visible", &json!([1, 2])).is_err());
        assert!(renderer_may_write("games.wuwa", &json!({})).is_err());
    }
}
