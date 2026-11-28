// ------------ Backend Bridge Tests ------------
// Config, library and settings reads that fail or come back partly filled, the customization and quality readers,
// playtime, the window events, the normalisers and the word lists.

use crate::views::data::games::{game, GraphicsApi, ResourceQuality};
use super::*;
use super::customizing::{customization, customization_keys, norm_slice, quality_check, QualityFiles};

fn reply(value: Value) -> Reply {
    Reply::new(value)
}

fn values(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs.iter().map(|(key, value)| (key.to_string(), value.clone())).collect()
}

#[test]
fn reads_a_games_settings_in_one_targeted_get_config_call() {
    let keys = game_config_keys(GameId::Wuwa);
    assert_eq!(keys.len(), 6);
    assert!(keys.iter().all(|key| key.starts_with("games.wuwa.")));
    let mut cfg: Map<String, Value> = keys.iter().map(|key| (key.clone(), Value::Null)).collect();
    cfg.extend(values(&[
        ("games.wuwa.autoUpdate", json!(false)),
        ("games.wuwa.autoUpdateSchedule", json!("weekly")),
        ("games.wuwa.launchArgs", json!("-dx11")),
        ("games.wuwa.launchViaSteam", json!(false)),
    ]));
    let config = game_config(GameId::Wuwa, &cfg);
    let prefs = GameUpdatePrefs {
        auto_update: false,
        auto_update_on_startup: true,
        auto_update_schedule: UpdateSchedule::Weekly,
    };
    let wanted =
        GameConfig { prefs, launch_args: "-dx11".to_string(), custom_launcher: String::new(), launch_via_steam: false };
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
    let plain = settings_reply(Some(&reply(json!({ "configNotice": { "title": "T", "text": "X", "type": "odd" } }))));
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
    let named: Named = parse(&json!({ "name": null, "playCount": 4, "rows": [{ "name": "a", "playCount": null }] }));
    assert_eq!(named.name, "");
    assert_eq!(named.play_count, 4);
    assert_eq!(named.rows, vec![Named { name: "a".into(), ..Named::default() }]);
}
