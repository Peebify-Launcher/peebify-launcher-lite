// ------------ Config Defaults ------------
// What a fresh config looks like, for the launcher and for each game, and the repairs that put back anything missing or
// of the wrong type when a config loads.
use serde_json::{json, Map, Value};

use crate::backend::library::game_profiles::{self, GAME_IDS};

const EMPTY_OK: [&str; 1] = ["overlayAudioTracks"];

// Returns a game's empty playtime record, including the empty sessions list.
fn default_playtime_full() -> Value {
    json!({
        "totalPlaytime": 0,
        "dailyPlaytime": {},
        "sessionCount": 0,
        "mostRecentSession": null,
        "sessions": []
    })
}

// Returns the empty playtime record without its sessions list, for healing a game's playtime.
fn default_playtime_slice() -> Value {
    let mut slice = default_playtime_full();
    slice.as_object_mut().expect("the playtime default is an object").remove("sessions");
    slice
}

// Returns a media slice that uses the built-in image with no custom path.
fn default_media_slice() -> Value {
    json!({ "type": "default", "path": null })
}

// Returns the default media slice for every known game, keyed by game id.
fn per_game_media() -> Value {
    Value::Object(
        GAME_IDS
            .iter()
            .map(|id| (id.to_string(), default_media_slice()))
            .collect(),
    )
}

// Gives the default graphics API for a game that offers a choice, or None when it offers none.
pub(super) fn graphics_api_default(profile: &Value) -> Option<&str> {
    profile.get("graphicsApiArgs")?;
    Some(
        profile
            .get("graphicsApiDefault")
            .and_then(Value::as_str)
            .unwrap_or("dx11"),
    )
}

// Builds a fresh game entry with only the settings its profile supports.
fn default_game(id: &str) -> Value {
    let profile = game_profiles::profile(id);
    let mut game = Map::new();
    game.insert("gamePath".into(), json!(""));
    if let Some(api) = graphics_api_default(profile) {
        game.insert("graphicsApi".into(), json!(api));
    }
    if let Some(quality) = game_profiles::resource_quality_default(profile) {
        game.insert("resourceQuality".into(), json!(quality));
    }
    if profile.get("steamAppId").is_some() {
        game.insert("launchViaSteam".into(), json!(true));
    }
    if game_profiles::mod_config(profile).is_some() {
        game.insert("modsEnabled".into(), json!(false));
    }
    for (key, value) in crate::backend::mods::game_settings::defaults(profile) {
        game.insert(key.into(), value);
    }
    if profile.get("fpsUnlock") == Some(&Value::Bool(true)) {
        game.insert("fpsUnlock".into(), json!(false));
        game.insert("fpsUnlockTarget".into(), json!(120));
        game.insert("fpsUnlockPowerSave".into(), json!(false));
        game.insert("fpsUnlockBackgroundFps".into(), json!(30));
    }
    game.insert("playtime".into(), default_playtime_full());
    Value::Object(game)
}

// Builds the whole fresh config: every game, the window, behavior, media and library.
pub(super) fn default_config() -> Value {
    let games: Map<String, Value> = GAME_IDS
        .iter()
        .map(|id| (id.to_string(), default_game(id)))
        .collect();
    json!({
        "games": games,
        "window": {
            "width": 1280,
            "height": 720,
            "maximized": false
        },
        "behavior": default_behavior(),
        "wallpaper": per_game_media(),
        "gameIcons": per_game_media(),
        "library": {
            "visible": [],
            "setupComplete": false
        }
    })
}

// Returns the default value of every behavior setting.
fn default_behavior() -> Value {
    json!({
        "closeAction": "close",
        "minimizeAction": "minimize",
        "startOnBoot": false,
        "startOnBootAction": "open",
        "launchAction": "minimize",
        "reopenAfterGameClose": true,
        "rememberWindowState": true,
        "hideSocials": false,
        "hideBottomRightButtons": false,
        "hideSidebarPlaytime": false,
        "hideSidebarGallery": false,
        "hideSidebarDownloads": false,
        "hideSidebarMods": false,
        "hideSidebarVersion": false,
        "hidePlaytime": false,
        "hideNewsPanel": false,
        "disableAnimations": false,
        "osNotifications": true,
        "uiScale": "100",
        "activeGameId": "wuwa",

        "downloadSpeedLimit": "0",
        "downloadConnections": "0",
        "downloadWhileGaming": "off",

        "shaderPrecompile": true,
        "shaderBeforeLaunch": "always",
        "shaderBackground": "idle",
        "shaderShareDownload": true,
        "shaderShareUpload": true,
        "shaderThreads": "0",
        "shaderBackgroundThreads": "0",
        "shaderCompileMemory": "0",
        "shaderRecordLimit": "1024",
        "shaderRayTracing": true,

        "modsEnabled": false,
        "modsPath": "",
        "modsPerPage": "16",
        "showNsfwMods": false,

        "overlayEnabled": false,
        "overlayHotkey": "Alt+P",
        "overlayShotHotkey": "Alt+S",
        "overlayRecHotkey": "Alt+R",
        "overlayCaptureFolder": "",
        "overlayShotFormat": "png",
        "overlayShotQuality": "90",
        "overlayShotToast": true,
        "overlayRecRes": "native",
        "overlayRecFps": "60",
        "overlayRecCodec": "h264",
        "overlayRecQuality": "balanced",
        "overlayAudioTracks": "desktop,mic",
        "overlayAudioDiscord": "",

        "peebifyContent": true,
        "checkForUpdates": true,
        "updateBehavior": "auto-install",
        "allowRollback": true
    })
}

// ------------ Repairing Settings ------------
// Replaces anything missing or the wrong type with its default.

// Repairs the library section, keeping only known game ids once each and a boolean setup flag.
pub(super) fn heal_library(merged: &mut Value) {
    if !merged["library"].is_object() {
        merged["library"] = json!({});
    }
    let mut seen = std::collections::HashSet::new();
    let known: Vec<String> = merged["library"]["visible"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| GAME_IDS.contains(id) && seen.insert(*id))
        .map(str::to_string)
        .collect();
    merged["library"]["visible"] = json!(known);
    if !merged["library"]["setupComplete"].is_boolean() {
        merged["library"]["setupComplete"] = json!(false);
    }
}

// Merges the source into the target, recursing into shared objects and overwriting everything else.
pub(super) fn deep_merge(target: &mut Value, source: &Value) {
    let Some(source_map) = source.as_object() else {
        return;
    };
    let Some(target_map) = target.as_object_mut() else {
        return;
    };
    for (key, sv) in source_map {
        match target_map.get_mut(key) {
            Some(tv) if tv.is_object() && sv.is_object() => deep_merge(tv, sv),
            _ => {
                target_map.insert(key.clone(), sv.clone());
            }
        }
    }
}

// Puts back every behavior setting that is missing or of the wrong type, then heals the grouped ones.
pub fn sanitize_behavior(merged: &mut Value) {
    let defaults = default_behavior();
    let defaults_map = defaults
        .as_object()
        .expect("behavior defaults are an object");

    if !merged["behavior"].is_object() {
        merged["behavior"] = defaults.clone();
        return;
    }
    let behavior = merged["behavior"].as_object_mut().expect("checked above");

    if let Some(Value::Bool(on)) = behavior.get("shaderBackground") {
        let mode = if *on { "idle" } else { "off" };
        behavior.insert("shaderBackground".to_string(), json!(mode));
    }

    for (key, default_value) in defaults_map {
        let value = behavior.get(key);
        let heal = match default_value {
            Value::Bool(_) => !matches!(value, Some(Value::Bool(_))),
            Value::String(_) => !matches!(
                value,
                Some(Value::String(s))
                    if (!s.is_empty() || EMPTY_OK.contains(&key.as_str()))
                        && s != "null"
                        && s != "undefined"
            ),
            Value::Number(_) => !matches!(value, Some(Value::Number(_))),
            _ => matches!(value, None | Some(Value::Null)),
        };
        if heal {
            behavior.insert(key.clone(), default_value.clone());
        }
    }

    heal_download_settings(behavior);
    heal_shader_settings(behavior);
    super::super::updater::heal_update_settings(behavior);

    if behavior
        .get("activeGameId")
        .and_then(Value::as_str)
        .is_some_and(|id| !game_profiles::is_known_game_id(id))
    {
        behavior.insert(
            "activeGameId".to_string(),
            json!(game_profiles::DEFAULT_GAME_ID),
        );
    }
}

const MAX_SPEED_LIMIT_MB: u64 = 10_000;
const MAX_RECORD_LIMIT_MB: u32 = 65_536;

// Clamps the speed limit and connection count and resets an unknown while-gaming mode to off.
fn heal_download_settings(behavior: &mut serde_json::Map<String, Value>) {
    let mut clamp = |key: &str, max: u64| {
        let value = behavior
            .get(key)
            .and_then(Value::as_str)
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map_or(0, |n| n.min(max));
        behavior.insert(key.to_string(), json!(value.to_string()));
    };
    clamp("downloadSpeedLimit", MAX_SPEED_LIMIT_MB);
    clamp("downloadConnections", peebify_transfer::runtime::MAX_CONNECTIONS as u64);
    if !matches!(
        behavior.get("downloadWhileGaming").and_then(Value::as_str),
        Some("off" | "slow" | "pause")
    ) {
        behavior.insert("downloadWhileGaming".to_string(), json!("off"));
    }
}

// Clamps the shader thread, memory and record limit settings and resets unknown shader modes.
fn heal_shader_settings(behavior: &mut serde_json::Map<String, Value>) {
    for key in ["shaderThreads", "shaderBackgroundThreads"] {
        let value = behavior
            .get(key)
            .and_then(Value::as_str)
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        behavior.insert(key.to_string(), json!(value.to_string()));
    }
    let most = crate::backend::shaders::speed::max_memory_gb(crate::backend::shaders::speed::ram_gb());
    let memory = behavior
        .get("shaderCompileMemory")
        .and_then(Value::as_str)
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map_or(0, |gb| {
            if gb == 0 {
                0
            } else {
                gb.clamp(crate::backend::shaders::speed::MIN_COMPILE_MEMORY_GB, most)
            }
        });
    behavior.insert("shaderCompileMemory".to_string(), json!(memory.to_string()));
    let valid = behavior
        .get("shaderBackground")
        .and_then(Value::as_str)
        .is_some_and(|mode| matches!(mode, "ask" | "idle" | "off"));
    if !valid {
        behavior.insert("shaderBackground".to_string(), json!("idle"));
    }
    let valid = behavior
        .get("shaderBeforeLaunch")
        .and_then(Value::as_str)
        .is_some_and(|mode| matches!(mode, "always" | "quick" | "never"));
    if !valid {
        behavior.insert("shaderBeforeLaunch".to_string(), json!("always"));
    }
    let limit = behavior
        .get("shaderRecordLimit")
        .and_then(Value::as_str)
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|mb| *mb <= MAX_RECORD_LIMIT_MB)
        .unwrap_or(crate::backend::shaders::status::DEFAULT_RECORD_LIMIT_MB);
    behavior.insert("shaderRecordLimit".to_string(), json!(limit.to_string()));
}

// Reads the download settings into the transfer core's settings, treating unreadable numbers as zero.
pub fn transfer_settings(behavior: &Value) -> peebify_transfer::Settings {
    let number = |key: &str| {
        behavior
            .get(key)
            .and_then(Value::as_str)
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    peebify_transfer::Settings {
        speed_limit: number("downloadSpeedLimit").saturating_mul(1_000_000),
        connections: number("downloadConnections") as usize,
        while_gaming: peebify_transfer::WhileGaming::parse(
            behavior
                .get("downloadWhileGaming")
                .and_then(Value::as_str)
                .unwrap_or("off"),
        ),
    }
}

// Makes sure every known game has an entry and a playtime record.
pub(super) fn heal_games(merged: &mut Value) {
    if !merged["games"].is_object() {
        merged["games"] = json!({});
    }
    for id in GAME_IDS {
        if !merged["games"][id].is_object() {
            merged["games"][id] = json!({ "gamePath": "" });
        }
        if !merged["games"][id]["playtime"].is_object() {
            merged["games"][id]["playtime"] = default_playtime_slice();
        }
    }
}

// Repairs each game's graphics API, resource quality and mods switch, removing any its profile lacks.
pub(super) fn heal_game_settings(merged: &mut Value) {
    type Rule = (&'static str, fn(&Value) -> Option<Value>, fn(&Value, &Value) -> bool);
    const RULES: [Rule; 3] = [
        (
            "graphicsApi",
            |profile| graphics_api_default(profile).map(|api| json!(api)),
            |_, saved| matches!(saved.as_str(), Some("dx11" | "dx12")),
        ),
        (
            "resourceQuality",
            |profile| game_profiles::resource_quality_default(profile).map(|quality| json!(quality)),
            |profile, saved| saved.as_str().is_some_and(|q| profile["resourceQualityArgs"].get(q).is_some()),
        ),
        (
            "modsEnabled",
            |profile| game_profiles::mod_config(profile).map(|_| json!(false)),
            |_, saved| saved.is_boolean(),
        ),
    ];
    for id in GAME_IDS {
        let Some(game) = merged["games"].get_mut(id).and_then(Value::as_object_mut) else {
            continue;
        };
        let profile = game_profiles::profile(id);
        for (key, default, valid) in RULES {
            match default(profile) {
                None => {
                    game.remove(key);
                }
                Some(default) if !game.get(key).is_some_and(|saved| valid(profile, saved)) => {
                    game.insert(key.to_string(), default);
                }
                Some(_) => {}
            }
        }
    }
}

// Repairs a wallpaper or game icon section, replacing it whole when it is not an object.
pub(super) fn heal_media(merged: &mut Value, section: &str) {
    if !merged[section].is_object() {
        merged[section] = per_game_media();
        return;
    }
    for id in GAME_IDS {
        heal_media_slice(&mut merged[section], id);
    }
}

// Repairs one game's media slice so it has a type and a path field.
fn heal_media_slice(section: &mut Value, id: &str) {
    if !section[id].is_object() {
        section[id] = default_media_slice();
        return;
    }
    let slice = section[id].as_object_mut().expect("checked above");
    let type_ok = matches!(slice.get("type"), Some(Value::String(s)) if !s.is_empty());
    if !type_ok {
        slice.insert("type".to_string(), json!("default"));
    }
    if !slice.contains_key("path") {
        slice.insert("path".to_string(), Value::Null);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_settings_are_clamped_and_reach_the_transfer_core() {
        let mut merged = json!({ "behavior": {
            "downloadSpeedLimit": "999999",
            "downloadConnections": "lots",
            "downloadWhileGaming": "sometimes",
        }});
        sanitize_behavior(&mut merged);
        let behavior = &merged["behavior"];
        assert_eq!(behavior["downloadSpeedLimit"], json!("10000"));
        assert_eq!(behavior["downloadConnections"], json!("0"));
        assert_eq!(behavior["downloadWhileGaming"], json!("off"));

        let mut merged = json!({ "behavior": { "shaderThreads": "64" }});
        sanitize_behavior(&mut merged);
        assert_eq!(merged["behavior"]["shaderThreads"], json!("64"), "kept for a PC with more threads");
        let mut merged = json!({ "behavior": { "shaderThreads": "many", "shaderBackgroundThreads": " 500 " }});
        sanitize_behavior(&mut merged);
        assert_eq!(merged["behavior"]["shaderThreads"], json!("0"));
        assert_eq!(merged["behavior"]["shaderBackgroundThreads"], json!("500"));
        let most = crate::backend::shaders::speed::max_memory_gb(crate::backend::shaders::speed::ram_gb());
        for (saved, healed) in [("1", "2".to_string()), ("500", most.to_string()), ("abc", "0".into()), ("0", "0".into())] {
            let mut merged = json!({ "behavior": { "shaderCompileMemory": saved }});
            sanitize_behavior(&mut merged);
            assert_eq!(merged["behavior"]["shaderCompileMemory"], json!(healed), "{saved}");
        }

        for (saved, healed) in [
            (json!(true), "idle"),
            (json!(false), "off"),
            (json!("ask"), "ask"),
            (json!("sometimes"), "idle"),
        ] {
            let mut merged = json!({ "behavior": { "shaderBackground": saved }});
            sanitize_behavior(&mut merged);
            assert_eq!(merged["behavior"]["shaderBackground"], json!(healed));
        }
        for (saved, healed) in [
            (json!("always"), "always"),
            (json!("quick"), "quick"),
            (json!("never"), "never"),
            (json!("sometimes"), "always"),
            (json!(false), "always"),
        ] {
            let mut merged = json!({ "behavior": { "shaderBeforeLaunch": saved }});
            sanitize_behavior(&mut merged);
            assert_eq!(merged["behavior"]["shaderBeforeLaunch"], json!(healed));
        }
        for (saved, healed) in [("2048", "2048"), ("0", "0"), ("lots", "1024"), ("99999999", "1024")] {
            let mut merged = json!({ "behavior": { "shaderRecordLimit": saved }});
            sanitize_behavior(&mut merged);
            assert_eq!(merged["behavior"]["shaderRecordLimit"], json!(healed));
        }

        let settings = transfer_settings(&json!({
            "downloadSpeedLimit": "12",
            "downloadConnections": "8",
            "downloadWhileGaming": "pause",
        }));
        assert_eq!(settings.speed_limit, 12_000_000);
        assert_eq!(settings.connections, 8);
        assert_eq!(settings.while_gaming, peebify_transfer::WhileGaming::Pause);
        assert_eq!(transfer_settings(&default_behavior()), peebify_transfer::Settings::default());
    }

    #[test]
    fn an_empty_track_list_is_kept() {
        let mut merged = json!({ "behavior": {
            "overlayAudioTracks": "",
            "closeAction": ""
        } });
        sanitize_behavior(&mut merged);
        assert_eq!(merged["behavior"]["overlayAudioTracks"], json!(""));
        assert_eq!(merged["behavior"]["closeAction"], json!("close"));
    }

    #[test]
    fn a_missing_or_null_track_list_still_heals() {
        let mut merged = json!({ "behavior": { "overlayAudioTracks": "null" } });
        sanitize_behavior(&mut merged);
        assert_eq!(merged["behavior"]["overlayAudioTracks"], json!("desktop,mic"));
    }

    #[test]
    fn missing_behavior_defaults_are_filled() {
        let mut merged = json!({
            "behavior": {
                "closeAction": "tray",
                "showNsfwMods": "yes"
            }
        });
        sanitize_behavior(&mut merged);
        let behavior = merged["behavior"].as_object().unwrap();
        assert_eq!(behavior["closeAction"], json!("tray"));
        assert_eq!(behavior["showNsfwMods"], json!(false));
        assert_eq!(behavior["rememberWindowState"], json!(true));

        let mut fresh = json!({});
        sanitize_behavior(&mut fresh);
        assert_eq!(fresh["behavior"]["closeAction"], json!("close"));
    }

    #[test]
    fn graphics_api_choice_follows_the_profiles() {
        let mut merged = json!({
            "games": {
                "wuwa": {},
                "zzz": { "graphicsApi": "dx12" },
                "pgr": { "graphicsApi": "vulkan" },
                "hsr": { "graphicsApi": "dx12" }
            }
        });
        heal_game_settings(&mut merged);
        assert_eq!(merged["games"]["wuwa"]["graphicsApi"], json!("dx12"));
        assert_eq!(merged["games"]["zzz"]["graphicsApi"], json!("dx12"));
        assert_eq!(merged["games"]["pgr"]["graphicsApi"], json!("dx11"));
        assert!(merged["games"]["hsr"].get("graphicsApi").is_none());
    }

    #[test]
    fn resource_quality_choice_follows_the_profiles() {
        let mut merged = json!({
            "games": {
                "wuwa": { "resourceQuality": "8k" },
                "zzz": { "resourceQuality": "uhd" }
            }
        });
        heal_game_settings(&mut merged);
        assert_eq!(merged["games"]["wuwa"]["resourceQuality"], json!("hd"));
        assert!(merged["games"]["zzz"].get("resourceQuality").is_none());

        merged["games"]["wuwa"]["resourceQuality"] = json!("uhd");
        heal_game_settings(&mut merged);
        assert_eq!(merged["games"]["wuwa"]["resourceQuality"], json!("uhd"));
    }
}
