// ------------ Shader Status Tests ------------
// Which games each card can pre-compile and why not, scans and coverage, saved state from older builds, the last
// compile, the settings, and what the Shaders page's overview and queue read.

use serde_json::json;
use crate::backend::shaders::gpu::Gpu;
use super::*;
use super::ipc::{last_compile, wants_fresh};
use super::super::gpu;
use super::super::cache::CacheLoss;
use super::super::library::RECORDING_FILE;

fn unity(files: bool) -> Option<ShaderProfile<'static>> {
    Some(ShaderProfile { engine: Engine::Unity, api: None, admin: false, files, cache_bytes_per_item: None, log: None })
}

fn on(vendor: Vendor) -> Option<(Vendor, Caps)> {
    Some((vendor, gpu::caps(vendor)))
}

#[test]
fn support_needs_a_profile_key_dx11_nvidia_or_amd_and_shaders_from_files_or_a_recording() {
    let files = unity(true);
    assert_eq!(check_support(files, "dx11", on(Vendor::Nvidia), false, false), Ok(()));
    assert_eq!(check_support(files, "dx12", on(Vendor::Nvidia), false, false), Err(Unsupported::NeedsRecording));
    assert_eq!(check_support(files, "dx12", on(Vendor::Nvidia), true, false), Ok(()));
    assert_eq!(check_support(files, "dx11", on(Vendor::Amd), false, false), Ok(()));
    assert_eq!(check_support(files, "dx11", on(Vendor::Other), false, false), Err(Unsupported::Gpu));
    assert_eq!(check_support(files, "dx11", None, false, false), Err(Unsupported::Gpu));
    let hidden = unity(false);
    assert_eq!(check_support(hidden, "dx11", on(Vendor::Nvidia), false, false), Err(Unsupported::NeedsRecording));
    assert_eq!(check_support(hidden, "dx11", on(Vendor::Nvidia), true, false), Ok(()));
    assert_eq!(check_support(hidden, "dx12", on(Vendor::Amd), true, false), Ok(()));
    assert_eq!(check_support(None, "dx11", on(Vendor::Nvidia), true, false), Err(Unsupported::Game));
}

#[test]
fn amd_compiles_directx_11_from_files_and_any_game_from_recorded_or_shared_pipelines() {
    let (files, hidden) = (unity(true), unity(false));
    let amd = on(Vendor::Amd);
    assert_eq!(check_support(files, "dx11", amd, false, false), Ok(()), "DirectX 11 from its files");
    assert_eq!(check_support(hidden, "dx11", amd, false, true), Ok(()), "or from what a scan found");
    assert_eq!(check_support(files, "dx12", amd, true, false), Ok(()), "DirectX 12 with recorded or shared pipelines");
    assert_eq!(check_support(files, "dx12", amd, false, false), Err(Unsupported::NeedsRecording));
    assert_eq!(check_support(hidden, "dx11", amd, false, false), Err(Unsupported::NeedsRecording));
    assert_eq!(check_support(files, "dx11", on(Vendor::Other), true, true), Err(Unsupported::Gpu));
    assert_eq!(check_support(files, "vulkan", amd, true, true), Err(Unsupported::NotDirectX));
    assert_eq!(check_support(files, "dx11", on(Vendor::Nvidia), false, false), Ok(()), "NVIDIA as before");
    assert_eq!(check_support(files, "dx12", on(Vendor::Nvidia), false, false), Err(Unsupported::NeedsRecording));
}

#[test]
fn intel_compiles_like_nvidia_and_any_other_unknown_card_is_just_unsupported() {
    let (files, hidden) = (unity(true), unity(false));
    let intel = on(Vendor::Intel);
    assert_eq!(check_support(files, "dx11", intel, false, false), Ok(()), "DirectX 11 from its files");
    assert_eq!(check_support(hidden, "dx11", intel, false, true), Ok(()), "or from what a scan found");
    assert_eq!(check_support(hidden, "dx12", intel, true, false), Ok(()), "DirectX 12 with recorded or shared pipelines");
    assert_eq!(check_support(files, "dx12", intel, false, false), Err(Unsupported::NeedsRecording));
    assert_eq!(check_support(hidden, "dx11", intel, false, false), Err(Unsupported::NeedsRecording));
    assert_eq!(check_support(None, "dx11", intel, true, true), Err(Unsupported::Game), "no shaders key first");
    assert_eq!(check_support(files, "dx11", on(Vendor::Other), true, true), Err(Unsupported::Gpu));
    assert_eq!(check_support(files, "dx11", None, true, true), Err(Unsupported::Gpu));
    assert_eq!(Unsupported::Gpu.code(), "gpu");
}

#[test]
fn what_a_card_compiles_comes_from_its_capabilities() {
    let files = unity(true);
    let no_files = Some((Vendor::Nvidia, Caps { compile_files_dx11: false, ..gpu::caps(Vendor::Nvidia) }));
    assert_eq!(check_support(files, "dx11", no_files, false, true), Err(Unsupported::NeedsRecording));
    assert_eq!(check_support(files, "dx11", no_files, true, false), Ok(()));
    let no_recordings = Some((Vendor::Nvidia, Caps { compile_recorded: false, ..gpu::caps(Vendor::Nvidia) }));
    assert_eq!(check_support(unity(false), "dx12", no_recordings, true, false), Err(Unsupported::NeedsRecording));
    assert_eq!(check_support(files, "dx11", no_recordings, false, false), Ok(()));
}

#[test]
fn a_game_that_does_not_run_on_directx_is_named_for_its_api_before_the_gpu() {
    let files = unity(true);
    for vendor in [on(Vendor::Nvidia), on(Vendor::Amd), on(Vendor::Intel), on(Vendor::Other), None] {
        assert_eq!(check_support(files, "vulkan", vendor, true, true), Err(Unsupported::NotDirectX), "{vendor:?}");
    }
    assert_eq!(check_support(None, "vulkan", on(Vendor::Nvidia), false, false), Err(Unsupported::Game));
    assert_eq!(check_support(files, "dx11", on(Vendor::Nvidia), false, false), Ok(()));
    assert_eq!(check_support(files, "dx12", on(Vendor::Nvidia), true, false), Ok(()));
    assert_eq!(Unsupported::NotDirectX.code(), "notDirectX");
    assert!(is_directx("dx11") && is_directx("dx12") && !is_directx("vulkan") && !is_directx(""));
}

#[test]
fn a_scan_that_found_shaders_makes_a_directx_11_game_readable() {
    let hidden = unity(false);
    assert_eq!(check_support(hidden, "dx11", on(Vendor::Nvidia), false, true), Ok(()));
    assert_eq!(check_support(hidden, "dx12", on(Vendor::Nvidia), false, true), Err(Unsupported::NeedsRecording));
    assert_eq!(check_support(hidden, "dx11", on(Vendor::Amd), false, true), Ok(()));
    assert_eq!(check_support(hidden, "dx11", None, false, true), Err(Unsupported::Gpu));
}

#[test]
fn a_supported_game_that_is_not_installed_reports_not_installed() {
    assert_eq!(support_verdict(Ok(()), true), Ok(()));
    assert_eq!(support_verdict(Ok(()), false), Err(Unsupported::NotInstalled));
    assert_eq!(support_verdict(Err(Unsupported::Gpu), false), Err(Unsupported::Gpu), "the reason comes first");
    assert_eq!(support_verdict(Err(Unsupported::NeedsRecording), true), Err(Unsupported::NeedsRecording));
}

#[test]
fn the_routes_take_only_a_game_with_a_shaders_profile() {
    let plain = game_profiles::GAME_IDS
        .iter()
        .find(|id| game_profiles::profile(id).get("shaders").is_none())
        .expect("a game without a shaders key");
    assert_eq!(shader_game_arg(&[json!("bd2")], 0), Some("bd2"));
    assert_eq!(shader_game_arg(&[json!("not-a-game")], 0), None, "an unknown id doesn't fall back to another game");
    assert_eq!(shader_game_arg(&[json!(plain)], 0), None);
    assert_eq!(shader_game_arg(&[json!(5)], 0), None);
    assert_eq!(shader_game_arg(&[], 0), None);
}

#[test]
fn only_a_scan_with_shaders_counts_and_a_changed_game_is_scanned_again() {
    let none = GameState::default();
    let empty = GameState { scan: Some(ScanRecord { fingerprint: "a".into(), ..ScanRecord::default() }), ..GameState::default() };
    let found = GameState {
        scan: Some(ScanRecord { blobs: 759, groups: 56, fingerprint: "a".into(), ..ScanRecord::default() }),
        ..GameState::default()
    };
    assert!(!scan_found(&none) && !scan_found(&empty) && scan_found(&found));
    let blobs_only = GameState { scan: Some(ScanRecord { blobs: 3, ..ScanRecord::default() }), ..GameState::default() };
    let groups_only = GameState { scan: Some(ScanRecord { groups: 2, ..ScanRecord::default() }), ..GameState::default() };
    assert!(scan_found(&blobs_only) && scan_found(&groups_only));
    assert!(needs_scan(&none, "a"), "never scanned");
    assert!(!needs_scan(&empty, "a"), "a scan with nothing readable is remembered");
    assert!(needs_scan(&empty, "b"), "the game's files changed");
    assert!(!needs_scan(&found, "a"));
}

#[test]
fn coverage_says_where_a_games_shaders_come_from() {
    assert_eq!(coverage(true, false, false, true), "files");
    assert_eq!(coverage(true, true, true, true), "files");
    assert_eq!(coverage(false, true, true, true), "partial");
    assert_eq!(coverage(false, false, true, true), "recording");
    assert_eq!(coverage(false, false, false, true), "none");
    assert_eq!(coverage(true, true, false, false), "none", "files only help on DirectX 11");
    assert_eq!(coverage(true, true, true, false), "recording");
}

#[test]
fn saved_state_from_before_the_scan_still_loads() {
    let old = r#"{"driver":"d","exe":"Game.exe","api":"dx11","shaders":3,"unreadable":4,"lastCompileMs":5}"#;
    let state: GameState = serde_json::from_str(old).unwrap();
    assert_eq!((state.shaders, state.last_compile_ms), (3, Some(5)));
    assert!(state.scan.is_none() && state.cache_bytes.is_none());
    let scan = ScanRecord { at_ms: 9, files: 4, files_with_shaders: 2, groups: 56, blobs: 759, ..ScanRecord::default() };
    let text = serde_json::to_string(&GameState { scan: Some(scan.clone()), cache_bytes: Some(7), ..GameState::default() }).unwrap();
    let back: GameState = serde_json::from_str(&text).unwrap();
    assert_eq!((back.scan, back.cache_bytes), (Some(scan), Some(7)));
    assert!(text.contains("\"filesWithShaders\":2") && text.contains("\"groups\":56") && text.contains("\"blobs\":759"));
    assert!(serde_json::to_value(GameState::default()).unwrap().get("unreadable").is_none());
    assert!(!state.recorded_only, "a state saved before plans had limits holds a whole plan");
    let recorded = serde_json::to_string(&GameState { recorded_only: true, ..GameState::default() }).unwrap();
    assert!(recorded.contains("\"recordedOnly\":true"));
    assert!(serde_json::from_str::<GameState>(&recorded).unwrap().recorded_only);
}

#[test]
fn a_missed_attach_round_trips_an_older_state_has_none_and_clear_drops_it() {
    let old: GameState = serde_json::from_str(r#"{"driver":"d","print":"p"}"#).unwrap();
    assert!(!old.recorder_missed);
    let missed = GameState { recorder_missed: true, scan: Some(ScanRecord::default()), ..GameState::default() };
    let text = serde_json::to_string(&missed).unwrap();
    assert!(text.contains("\"recorderMissed\":true"));
    assert!(serde_json::from_str::<GameState>(&text).unwrap().recorder_missed);
    assert!(!cleared_state(missed).unwrap().recorder_missed);
}

#[test]
fn a_scan_saved_with_the_older_names_loads_its_groups_and_blobs() {
    let old = r#"{"driver":"d","scan":{"atMs":9,"files":10,"filesWithShaders":2,"unreadable":3,"shaders":56,"containers":759,"fingerprint":"a"}}"#;
    let state: GameState = serde_json::from_str(old).unwrap();
    let scan = state.scan.clone().unwrap();
    assert_eq!((scan.groups, scan.blobs, scan.files, scan.unreadable), (56, 759, 10, 3));
    assert!(scan_found(&state));
}

#[test]
fn the_last_compile_says_when_how_long_on_which_driver_and_what_became_of_its_items() {
    let last = Counts { items: 100, created: 90, refused: 6, unbuilt: 3, crashed: 1, hung: 0 };
    let state = GameState {
        driver_label: "617.14".into(),
        api: "dx12".into(),
        last_compile_ms: Some(9),
        complete_ms: Some(8),
        last_compile_secs: Some(42.0),
        cache_bytes: Some(4096),
        last: Some(last),
        ..GameState::default()
    };
    let json = last_compile(&state);
    assert_eq!((json["atMs"].as_i64(), json["secs"].as_f64()), (Some(8), Some(42.0)));
    assert_eq!((json["driverVersion"].as_str(), json["api"].as_str()), (Some("617.14"), Some("dx12")));
    assert_eq!(json["counts"], json!({ "items": 100, "created": 90, "refused": 6, "unbuilt": 3, "crashed": 1, "hung": 0 }));
    let old = GameState { complete_ms: Some(COMPLETE_UNKNOWN), last: None, driver_label: String::new(), ..state };
    let json = last_compile(&old);
    assert_eq!((json["atMs"].as_i64(), json["counts"].clone(), json["driverVersion"].clone()), (Some(9), Value::Null, Value::Null));
}

#[test]
fn sharing_needs_the_server_the_precompile_switch_and_its_own_setting() {
    let (on, off, unset) = (json!(true), json!(false), Value::Null);
    assert_eq!(share_flags_from(true, true, &on, &unset), (true, true), "a missing setting is on");
    assert_eq!(share_flags_from(false, true, &on, &on), (false, false), "the server turned sharing off");
    assert_eq!(share_flags_from(true, false, &on, &on), (false, false), "pre-compiling is off");
    assert_eq!(share_flags_from(true, true, &off, &on), (false, true));
    assert_eq!(share_flags_from(true, true, &json!("false"), &off), (true, false), "only a real false turns it off");
}

#[test]
fn clear_keeps_the_measured_speed_and_forgets_what_automatic_compiles_did() {
    let speed = Speed { rate: 450.0, workers: 30, api: "dx12".into(), vendor: "nvidia".into(), items: 9_000, driver: String::new(), noflush: false };
    let auto = Auto { at_ms: Some(5), failed_key: Some("d|p|s".into()), ..Auto::default() };
    let state = GameState { speed: Some(speed.clone()), cold: Some(ColdRun::default()), auto, ..GameState::default() };
    let kept = cleared_state(state).unwrap();
    assert_eq!((kept.speed, kept.cold, kept.auto), (Some(speed), None, Auto::default()));
    let mut held = GameState { auto: Auto { held_key: Some("k".into()), ..Auto::default() }, ..GameState::default() };
    assert!(!forget_failure(&mut held, false) && held.auto.held_key.is_some(), "the same build keeps it");
    assert!(forget_failure(&mut held, true) && held.auto.held_key.is_none(), "an update asks again");
    let old: GameState = serde_json::from_str(r#"{"driver":"d","rate":12.5}"#).unwrap();
    assert_eq!((old.rate, old.speed.is_none(), old.auto.clone()), (Some(12.5), true, Auto::default()));
}

#[test]
fn the_overview_refreshes_the_cache_limit_only_when_asked() {
    assert!(!wants_fresh(&[]));
    assert!(!wants_fresh(&[json!(false)]));
    assert!(wants_fresh(&[json!(true)]));
    assert!(wants_fresh(&[json!({ "fresh": true })]));
    assert!(!wants_fresh(&[json!({ "fresh": 1 })]));
}

fn gpu(driver: &str) -> Gpu {
    Gpu {
        vendor: Vendor::Nvidia,
        name: "GPU".into(),
        luid: 1,
        ids: (0x10de, 0x2b85, 0),
        memory: 0,
        driver_id: driver.into(),
        driver_version: "1.0.0.0".into(),
    }
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("peebify-shader-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn keys(bytes: &[u8]) -> HashSet<Key> {
    bytes.iter().map(|b| [*b; 20]).collect()
}

fn legacy_bytes(keys: &HashSet<Key>) -> Vec<u8> {
    let mut sorted: Vec<&Key> = keys.iter().collect();
    sorted.sort();
    sorted.into_iter().flatten().copied().collect()
}

fn saved_for(driver: &str) -> GameState {
    GameState { driver: driver.into(), exe: "Game.exe".into(), api: "dx11".into(), ..GameState::default() }
}

#[test]
fn a_new_driver_exe_name_or_api_is_a_different_owner_of_the_keys() {
    let id = target_identity("10de:2b85:0:1", "Game.exe", "dx11");
    assert_eq!(id, "10de:2b85:0:1|Game.exe|dx11");
    assert_ne!(id, target_identity("10de:2b85:0:1", "game.exe", "dx11"));
    assert_ne!(id, target_identity("10de:2b85:0:1", "Game.exe", "dx12"));
    assert_ne!(id, target_identity("10de:2b85:0:2", "Game.exe", "dx11"));
    let nvidia = gpu::caps(Vendor::Nvidia);
    assert!(same_target(&id, &target_identity("10de:2b85:0:1", "Game.exe", "dx11"), nvidia));
    assert!(!same_target(&id, &target_identity("10de:2b85:0:2", "Game.exe", "dx11"), nvidia));
    assert!(!same_target(&id, &target_identity("10de:2b85:0:1", "Game.exe", "dx12"), nvidia));
    assert!(!same_target("", &target_identity("10de:2b85:0:1", "Game.exe", "dx11"), nvidia));
}

#[test]
fn a_compile_registered_under_another_ags_app_is_not_the_same_target() {
    let amd = gpu::caps(Vendor::Amd);
    let plain = target_identity("d", "Client-Win64-Shipping.exe", "dx12");
    let client = with_ags(plain.clone(), "Client");
    assert_eq!(client, "d|Client-Win64-Shipping.exe|dx12|ags=Client");
    assert_eq!(with_ags(plain.clone(), ""), plain, "a plain device adds nothing, so NVIDIA's owners stay the same");
    assert!(same_target(&client, &with_ags(plain.clone(), "Client"), amd));
    assert!(!same_target(&client, &plain, amd), "a compile that starts registering starts over");
    assert!(!same_target(&plain, &client, amd));
    assert!(!same_target(&client, &with_ags(plain.clone(), "Other"), amd));
    assert!(!same_target(&failed_identity(&client), &failed_identity(&plain), amd));
    let named = game_profiles::client_process_name(game_profiles::profile("wuwa"));
    let warmed = GameState { exe: named.into(), warmed_ags: "Client".into(), ..saved_for("d") };
    let now = target_now("wuwa", &warmed, &gpu("d"), "dx12");
    assert_eq!(now, with_ags(target_identity("d", named, "dx12"), "Client"), "what the last compile registered");
}

#[test]
fn counting_uses_the_target_a_compile_would_run_under() {
    let named = game_profiles::client_process_name(game_profiles::profile("bd2"));
    let saved = GameState { exe: named.to_ascii_uppercase(), ..saved_for("d") };
    let upper = target_identity("d", &named.to_ascii_uppercase(), "dx11");
    assert_eq!(target_now("bd2", &saved, &gpu("d"), "dx11"), upper, "the saved exe name, as the file is named");
    assert_eq!(target_now("bd2", &saved, &gpu(""), "dx11"), upper, "a driver that can't be read is the saved one");
    let other = GameState { exe: "Other.exe".into(), ..saved_for("d") };
    assert_eq!(target_now("bd2", &other, &gpu("e"), "dx12"), target_identity("e", named, "dx12"));
}

#[test]
fn nvidia_ignores_the_case_of_the_exe_name_and_a_case_sensitive_vendor_does_not() {
    let saved = target_identity("d", "Game.exe", "dx11");
    let nvidia = gpu::caps(Vendor::Nvidia);
    assert!(same_target(&saved, &target_identity("d", "game.exe", "dx11"), nvidia));
    assert!(!same_target(&saved, &target_identity("d", "game.exe", "dx11"), gpu::caps(Vendor::Amd)));
    assert!(same_target(&saved, &saved, gpu::caps(Vendor::Amd)));
    assert!(!same_target(&saved, &target_identity("e", "Game.exe", "dx11"), nvidia), "another driver");
    assert!(!same_target(&saved, &target_identity("d", "Game.exe", "dx12"), nvidia), "another API");
    let failed = failed_identity(&saved);
    assert!(same_target(&failed, &failed_identity(&target_identity("d", "GAME.EXE", "dx11")), nvidia));
    assert!(!same_target(&failed, &saved, nvidia), "the planner version is part of a failed file's owner");
    assert!(!same_target("", &saved, nvidia));
}

#[test]
fn an_unread_driver_keeps_the_compiled_set_and_a_known_new_one_still_starts_it_over() {
    let dir = temp_dir("unknown-driver");
    let identity = target_identity("d", "Game.exe", "dx11");
    save_keys(&dir.join(PLAN_FILE), &identity, &keys(&[1, 2, 3])).unwrap();
    save_keys(&dir.join(WARMED_FILE), &identity, &keys(&[1, 2])).unwrap();
    let state = saved_for("d");
    assert_eq!(pending_count(&dir, &state, &gpu(""), "dx11"), (3, 1), "nothing is judged while it can't be read");
    assert_eq!(pending_count(&dir, &state, &gpu("e"), "dx11"), (3, 3));
    assert_eq!(pending_count(&dir, &state, &gpu(""), "dx12"), (3, 3), "the API still counts");
    assert_eq!(known_driver(&gpu(""), &state), "d", "a compile goes on under the saved driver");
    assert_eq!(known_driver(&gpu("e"), &state), "e");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn keys_round_trip_through_their_file_with_who_they_belong_to() {
    let dir = temp_dir("keys");
    let path = dir.join("keys.bin");
    let set = keys(&[1, 9, 3]);
    save_keys(&path, "d|Game.exe|dx11", &set).unwrap();
    let file = load_keys(&path, &GameState::default()).unwrap();
    assert_eq!(file, KeyFile { identity: "d|Game.exe|dx11".into(), keys: set, legacy: false });
    save_keys(&path, "", &HashSet::new()).unwrap();
    assert_eq!(load_keys(&path, &GameState::default()).map(|f| f.keys.len()), Some(0));
    assert!(load_keys(&dir.join("missing.bin"), &GameState::default()).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_truncated_foreign_or_odd_length_key_file_reads_as_nothing() {
    let good = encode_keys("d|Game.exe|dx11", &[&keys(&[1, 2, 3])]);
    assert!(decode_keys(&good).is_some());
    assert!(decode_keys(&good[..good.len() - 1]).is_none(), "truncated");
    assert!(decode_keys(&good[..good.len() - 20]).is_none(), "a whole key missing");
    assert!(decode_keys(&good[..10]).is_none(), "cut inside the header");
    let mut longer = good.clone();
    longer.extend([7u8; 20]);
    assert!(decode_keys(&longer).is_none(), "more keys than it counts");
    let mut foreign = good.clone();
    foreign[0] = b'X';
    assert!(decode_keys(&foreign).is_none(), "another magic");
    let mut newer = good.clone();
    newer[8] = 4;
    newer.extend([0u8; 4]);
    let read = decode_keys(&newer).map(|(_, found)| found);
    assert_eq!(read, Some(vec![keys(&[1, 2, 3])]), "a later format keeps the keys where this one put them");
    let mut first = good[..good.len() - 4].to_vec();
    first[8] = 1;
    assert_eq!(decode_keys(&first).map(|(_, found)| found), Some(vec![keys(&[1, 2, 3])]), "a version 1 file");
    first.extend([0u8; 4]);
    assert!(decode_keys(&first).is_none(), "version 1 had nothing after its keys");
    let mut older = good.clone();
    older[8] = 0;
    assert!(decode_keys(&older).is_none());
    let mut doubled = encode_keys("", &[&keys(&[1, 2])]);
    let at = doubled.len() - 4 - 20;
    doubled.copy_within(at - 20..at, at);
    assert!(decode_keys(&doubled).is_none(), "a key counted twice");
    let two = encode_keys("d", &[&keys(&[1]), &keys(&[2, 3])]);
    assert_eq!(decode_keys(&two).map(|(_, found)| found), Some(vec![keys(&[1]), keys(&[2, 3])]));
    assert!(decode_keys(&two[..two.len() - 20]).is_none(), "the second section cut short");
    let mut counted = two.clone();
    let more_at = counted.len() - 4 - 2 * 20 - 4;
    counted[more_at] = 2;
    assert!(decode_keys(&counted).is_none(), "a section it counts is missing");

    let dir = temp_dir("keys-bad");
    let state = saved_for("d");
    let path = dir.join("warmed.bin");
    for bytes in [good[..good.len() - 1].to_vec(), vec![5u8; 21], [[9u8; 20], [1u8; 20]].concat()] {
        std::fs::write(&path, &bytes).unwrap();
        assert!(load_keys(&path, &state).is_none(), "{} bytes", bytes.len());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_key_file_from_before_the_header_is_taken_on_only_under_a_saved_identity() {
    let dir = temp_dir("keys-legacy");
    let path = dir.join("warmed.bin");
    let set = keys(&[4, 2, 8]);
    std::fs::write(&path, legacy_bytes(&set)).unwrap();
    let state = saved_for("d");
    let adopted = load_keys(&path, &state).unwrap();
    let identity = target_identity("d", "Game.exe", "dx11");
    assert_eq!(adopted, KeyFile { identity, keys: set.clone(), legacy: true });
    assert!(load_keys(&path, &GameState::default()).is_none(), "nothing says whose keys they are");
    let other = saved_for("e");
    assert_ne!(load_keys(&path, &other).unwrap().identity, target_identity("d", "Game.exe", "dx11"));
    std::fs::write(&path, []).unwrap();
    assert_eq!(load_keys(&path, &state).map(|f| f.keys.len()), Some(0));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_old_plan_written_by_a_scan_alone_still_counts_its_items() {
    let dir = temp_dir("plan-legacy");
    std::fs::write(dir.join(PLAN_FILE), legacy_bytes(&keys(&[1, 2, 3]))).unwrap();
    assert_eq!(pending_count(&dir, &GameState::default(), &gpu("d"), "dx11"), (3, 3));
    let _ = std::fs::remove_dir_all(&dir);
}

fn counted(dir: &Path, state: &GameState, gpu: &Gpu, api: &str, lost: bool) -> KeyCounts {
    let target = target_identity(&known_driver(gpu, state), "Game.exe", api);
    verdict::key_counts(dir, state, &target, gpu.caps(), lost)
}

fn pending_count(dir: &Path, state: &GameState, gpu: &Gpu, api: &str) -> (usize, usize) {
    let counts = counted(dir, state, gpu, api, false);
    (counts.items, counts.pending)
}

#[test]
fn refused_unbuildable_and_crashing_items_are_kept_apart_and_not_pending() {
    let dir = temp_dir("failed");
    let identity = target_identity("d", "Game.exe", "dx11");
    save_keys(&dir.join(PLAN_FILE), &identity, &keys(&[1, 2, 3, 4, 5, 6, 7])).unwrap();
    save_keys(&dir.join(WARMED_FILE), &identity, &keys(&[1])).unwrap();
    let (refused, unbuilt, unsupported) = (keys(&[2, 9]), keys(&[3]), keys(&[7]));
    let failed = FailedKeys { identity: failed_identity(&identity), refused, unbuilt, unsupported };
    save_failed(&dir.join(FAILED_FILE), &failed).unwrap();
    assert_eq!(load_failed(&dir.join(FAILED_FILE)), Some(failed.clone()));
    save_keys(&dir.join(CRASHED_FILE), &identity, &keys(&[4])).unwrap();
    let state = saved_for("d");
    let counts = counted(&dir, &state, &gpu("d"), "dx11", false);
    assert_eq!((counts.items, counts.pending, counts.refused, counts.crashed), (7, 2, Some(1), 1));
    assert_eq!((counts.compiled, counts.unbuilt, counts.unsupported), (1, 1, 1));
    let other = counted(&dir, &state, &gpu("e"), "dx11", false);
    assert_eq!((other.pending, other.refused, other.crashed), (7, None, 0), "a new driver tries them all again");

    let older = [&failed.refused, &failed.unbuilt];
    write_key_file(&dir.join(FAILED_FILE), &encode_keys(&failed.identity, &older)).unwrap();
    let read = load_failed(&dir.join(FAILED_FILE)).unwrap();
    assert!(read.unsupported.is_empty() && read.refused == failed.refused, "a failed.bin of an older build");
    let counts = counted(&dir, &state, &gpu("d"), "dx11", false);
    assert_eq!((counts.pending, counts.unsupported), (3, 0), "its unsupported items are tried again");

    let planner = FailedKeys { identity: format!("{identity}|{}", PLANNER_VERSION + 1), ..failed.clone() };
    save_failed(&dir.join(FAILED_FILE), &planner).unwrap();
    let counts = counted(&dir, &state, &gpu("d"), "dx11", false);
    assert_eq!((counts.pending, counts.refused), (5, None), "a new planner tries them again");
    save_keys(&dir.join(FAILED_FILE), &failed_identity(&identity), &keys(&[2])).unwrap();
    assert_eq!(load_failed(&dir.join(FAILED_FILE)), None, "a failed file needs both of its sections");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_lost_driver_cache_makes_every_item_pending_and_one_over_the_limit_nothing_extra() {
    let dir = temp_dir("cache-lost");
    let identity = target_identity("d", "Game.exe", "dx11");
    save_keys(&dir.join(PLAN_FILE), &identity, &keys(&[1, 2, 3, 4])).unwrap();
    save_keys(&dir.join(WARMED_FILE), &identity, &keys(&[1, 2, 3])).unwrap();
    save_keys(&dir.join(CRASHED_FILE), &identity, &keys(&[4])).unwrap();
    let state = saved_for("d");
    let verdicts = [(None, 0), (Some(CacheLoss::OverLimit), 0), (Some(CacheLoss::PartGone), 3)];
    for (verdict, pending) in verdicts.into_iter().chain([(Some(CacheLoss::Gone), 3)]) {
        let counts = counted(&dir, &state, &gpu("d"), "dx11", verdict.is_some_and(CacheLoss::lost));
        assert_eq!((counts.items, counts.pending), (4, pending), "{verdict:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_driver_cache_keys_outlive_clear_and_an_older_state_loads_without_them() {
    let old: GameState = serde_json::from_str(r#"{"driver":"d","exe":"Game.exe","cacheBytes":5}"#).unwrap();
    assert!(old.cache_keys.is_empty() && old.warmed_files.is_empty() && old.warmed_at_ms.is_none());
    let file = WarmedFile { name: "0f6da91d1a2b3c4d.nvph".into(), len: 4096, used: Some(9), created_ms: 3, id: None };
    let keys: BTreeSet<String> = ["1a2b3c4d".to_string()].into_iter().collect();
    let saved = GameState { cache_keys: keys.clone(), warmed_files: vec![file.clone()], warmed_at_ms: Some(4), ..old };
    let text = serde_json::to_string(&saved).unwrap();
    assert!(text.contains("\"cacheKeys\":[\"1a2b3c4d\"]") && text.contains("\"warmedAtMs\":4"));
    let back: GameState = serde_json::from_str(&text).unwrap();
    assert_eq!((back.cache_keys.clone(), back.warmed_files.clone()), (keys.clone(), vec![file]));
    let cleared = cleared_state(back).unwrap();
    assert_eq!((cleared.cache_keys, cleared.warmed_files, cleared.shaders), (keys, Vec::new(), 0));
    assert!(cleared.driver.is_empty() && cleared.scan.is_none() && cleared.warmed_at_ms.is_none());
}

#[test]
fn a_corrupt_state_file_is_set_aside_and_the_compiled_set_survives_it() {
    let dir = temp_dir("state-bad");
    let identity = target_identity("d", "Game.exe", "dx11");
    save_keys(&dir.join(WARMED_FILE), &identity, &keys(&[1, 2])).unwrap();
    save_keys(&dir.join(PLAN_FILE), &identity, &keys(&[1, 2, 3])).unwrap();
    std::fs::write(dir.join(STATE_FILE), b"{\"driver\": \"d\", \"exe").unwrap();
    let state = load_state(&dir);
    assert!(state.driver.is_empty() && state.last_compile_ms.is_none());
    assert!(!dir.join(STATE_FILE).exists() && dir.join(BAD_STATE_FILE).exists());
    let warmed = load_keys(&dir.join(WARMED_FILE), &state).unwrap();
    assert_eq!((warmed.identity, warmed.keys.len()), (identity, 2));
    assert_eq!(pending_count(&dir, &state, &gpu("d"), "dx11"), (3, 1));
    assert_eq!(pending_count(&dir, &state, &gpu("e"), "dx11"), (3, 3), "a new driver has everything pending");
    assert_eq!(pending_count(&dir, &state, &gpu("d"), "dx12"), (3, 3));
    save_state(&dir, &GameState { driver: "d".into(), ..GameState::default() }).unwrap();
    assert_eq!(load_state(&dir).driver, "d");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_update_reads_the_saved_state_fresh_starts_from_nothing_without_one_and_says_when_it_cant_save() {
    let dir = temp_dir("state-update");
    let mut seen = None;
    let made = update_state(&dir, |state| {
        seen = Some((state.driver.clone(), state.complete_ms, state.scan.is_none()));
        state.exe = "Game.exe".into();
    });
    assert_eq!(seen, Some((String::new(), None, true)), "a missing file reads as a new state, as load_state reads it");
    assert_eq!(made.map(|state| state.exe), Ok("Game.exe".to_string()));
    save_state(&dir, &GameState { driver: "d".into(), ..load_state(&dir) }).unwrap();
    let both = update_state(&dir, |state| state.api = "dx12".into()).unwrap();
    assert_eq!((both.driver.as_str(), both.exe.as_str(), both.api.as_str()), ("d", "Game.exe", "dx12"));
    assert_eq!(load_state(&dir).api, "dx12", "the update is saved");
    let blocked = dir.join("a file, not a folder");
    std::fs::write(&blocked, b"x").unwrap();
    assert!(update_state(&blocked, |state| state.exe = "Game.exe".into()).is_err(), "a save that fails is an error");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_update_never_saves_over_a_state_file_it_could_not_read() {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
    let dir = temp_dir("state-locked");
    let path = dir.join(STATE_FILE);
    save_state(&dir, &GameState { launched_name: "Game.exe".into(), ..GameState::default() }).unwrap();
    let before = std::fs::read(&path).unwrap();
    let held = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_DELETE).open(&path).unwrap();
    let tried = update_state(&dir, |state| state.exe = "Game.exe".into());
    drop(held);
    assert!(tried.is_err(), "a file that is there but can't be read is an error, not a new state");
    assert_eq!(std::fs::read(&path).unwrap(), before, "and what is on disk stays as it was");
    assert_eq!(load_state(&dir).launched_name, "Game.exe");
    std::fs::remove_file(&path).unwrap();
    assert_eq!(update_state(&dir, |state| state.exe = "Game.exe".into()).map(|state| state.exe), Ok("Game.exe".into()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_update_that_changes_nothing_writes_nothing() {
    let dir = temp_dir("state-same");
    let path = dir.join(STATE_FILE);
    update_state(&dir, |_| {}).unwrap();
    update_state(&dir, |state| *state = cleared_state(std::mem::take(state)).unwrap_or_default()).unwrap();
    assert!(!path.exists(), "nothing to keep on a missing file leaves no file");
    std::fs::write(&path, br#"{"driver":"d"}"#).unwrap();
    update_state(&dir, |state| state.driver = "d".into()).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), br#"{"driver":"d"}"#, "a state left as it was isn't written again");
    update_state(&dir, |state| state.exe = "Game.exe".into()).unwrap();
    assert_eq!(load_state(&dir).exe, "Game.exe", "a change is");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_damaged_compiled_set_leaves_everything_pending() {
    let dir = temp_dir("warmed-bad");
    let identity = target_identity("d", "Game.exe", "dx11");
    save_keys(&dir.join(PLAN_FILE), &identity, &keys(&[1, 2, 3])).unwrap();
    let warmed = encode_keys(&identity, &[&keys(&[1, 2])]);
    std::fs::write(dir.join(WARMED_FILE), &warmed[..warmed.len() - 7]).unwrap();
    let state = saved_for("d");
    assert_eq!(pending_count(&dir, &state, &gpu("d"), "dx11"), (3, 3));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_refused_compile_is_kept_for_its_driver_and_build_until_the_game_changes() {
    let old: GameState = serde_json::from_str(r#"{"driver":"d","print":"p","lastCompileMs":5}"#).unwrap();
    assert_eq!((old.created, old.failed_at.as_deref()), (None, None));
    assert!(!last_failed(&old, "d"));
    let mark = Some(failure_mark("d", "p"));
    let saved = GameState { print: "p".into(), created: Some(7), failed_at: mark, ..GameState::default() };
    let mut state: GameState = serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
    assert_eq!((state.created, state.failed_at.as_deref()), (Some(7), Some("d|p")));
    assert!(last_failed(&state, "d"));
    assert!(!last_failed(&state, "e"), "another driver may accept it");
    assert!(!forget_failure(&mut state, false));
    assert!(last_failed(&state, "d"), "the same build keeps it");
    assert!(forget_failure(&mut state, true), "an update changed the game");
    assert!(!last_failed(&state, "d") && !forget_failure(&mut state, true));
    let cleared = cleared_state(GameState { scan: Some(ScanRecord::default()), ..saved }).unwrap();
    assert_eq!((cleared.created, cleared.failed_at), (None, None));
}

#[test]
fn a_compile_that_missed_the_cache_is_released_when_the_game_changes() {
    let missed = Some(Reach { compile_ms: 5, reached: false });
    let mut state = GameState { reach: missed, complete_ms: Some(5), ..GameState::default() };
    assert!(!forget_failure(&mut state, false) && unreached(&state), "the same build keeps it");
    assert!(forget_failure(&mut state, true) && !unreached(&state), "an update tries again");
    let reached = Some(Reach { compile_ms: 5, reached: true });
    let mut state = GameState { reach: reached, complete_ms: Some(5), ..GameState::default() };
    assert!(!forget_failure(&mut state, true) && state.reach.is_some(), "a reached cache stays known");
}

#[test]
fn clearing_keeps_what_the_scan_found_and_drops_the_rest() {
    let scan = ScanRecord { blobs: 56, fingerprint: "a".into(), ..ScanRecord::default() };
    let state = GameState {
        driver: "d".into(),
        shaders: 40,
        last_compile_ms: Some(9),
        cache_bytes: Some(5),
        cache_partial: 2,
        print: "p".into(),
        plan_stamp: "s".into(),
        scan: Some(scan.clone()),
        shader_files: vec!["level0".into()],
        ..GameState::default()
    };
    let kept = cleared_state(state).unwrap();
    assert_eq!((kept.shaders, kept.scan), (40, Some(scan)));
    assert_eq!(kept.shader_files, vec!["level0".to_string()], "the scan's fingerprint is taken over them");
    assert!(kept.driver.is_empty() && kept.last_compile_ms.is_none() && kept.cache_bytes.is_none());
    assert_eq!((kept.cache_partial, kept.print.as_str(), kept.plan_stamp.as_str()), (0, "", ""));
    assert!(cleared_state(GameState { shaders: 4, ..GameState::default() }).is_none());
}

#[test]
fn a_state_saved_before_plans_were_stamped_still_loads() {
    let old: GameState = serde_json::from_str(r#"{"driver":"d","print":"p","leftOut":3}"#).unwrap();
    assert_eq!((old.plan_stamp.as_str(), old.shader_files.len(), old.left_out), ("", 0, 3));
}

#[test]
fn a_resumed_compile_adds_up_its_cache_growth_time_and_counts() {
    let leg = |created: usize, refused: usize| Counts { items: created + refused, created, refused, ..Counts::default() };
    let mut state = GameState::default();
    record_leg(&mut state, &leg(100, 0), 10.0, 400, false, false);
    record_leg(&mut state, &leg(0, 0), 3.0, 50, false, false);
    assert_eq!((state.cache_partial, state.cache_bytes, state.last_compile_secs), (400, None, None));
    assert_eq!(state.secs_partial, 10.0);
    record_leg(&mut state, &Counts { items: 50, crashed: 2, ..leg(48, 0) }, 4.0, 300, false, true);
    assert_eq!((state.cache_partial, state.secs_partial), (700, 10.0), "a crash adds growth but no time");
    assert_eq!(state.counts_partial, Counts { items: 150, created: 148, crashed: 2, ..Counts::default() });
    assert_eq!(state.last, None, "nothing complete yet");
    record_leg(&mut state, &leg(190, 10), 6.0, 100, true, false);
    assert_eq!((state.cache_bytes, state.cache_partial), (Some(800), 0));
    assert_eq!((state.last_compile_secs, state.secs_partial), (Some(16.0), 0.0));
    let whole = Counts { items: 350, created: 338, refused: 10, crashed: 2, ..Counts::default() };
    assert_eq!((state.last, state.counts_partial), (Some(whole), Counts::default()), "summed over its legs");
    record_leg(&mut state, &leg(5, 0), 1.0, 0, true, false);
    assert_eq!(state.cache_bytes, Some(800), "no growth measured keeps the old figure");
    assert_eq!(state.last, Some(leg(5, 0)), "each complete compile has counts of its own");
}

#[test]
fn a_new_plan_between_legs_starts_the_compiles_figures_over() {
    let leg = |created: usize| Counts { items: created, created, ..Counts::default() };
    let mut kept = GameState { plan_stamp: "a".into(), ..GameState::default() };
    record_leg(&mut kept, &leg(100), 10.0, 400, false, false);
    let mut replanned = kept.clone();
    restamp(&mut kept, "a".into());
    restamp(&mut replanned, "b".into());
    assert_eq!((kept.secs_partial, kept.cache_partial, kept.counts_partial.items), (10.0, 400, 100));
    assert_eq!((replanned.secs_partial, replanned.cache_partial, replanned.counts_partial.items), (0.0, 0, 0));
    assert_eq!(replanned.plan_stamp, "b");
    record_leg(&mut replanned, &leg(50), 2.0, 100, true, false);
    let figures = (replanned.last_compile_secs, replanned.cache_bytes);
    assert_eq!(figures, (Some(2.0), Some(100)), "only the new plan's legs");
    assert_eq!(replanned.last, Some(leg(50)));
    let mut empty = GameState::default();
    record_leg(&mut empty, &leg(100), 10.0, 400, false, false);
    restamp(&mut empty, "a".into());
    assert_eq!(empty.counts_partial, Counts::default(), "a plan stamped for the first time starts them over too");
}

#[test]
fn a_leg_that_completes_with_nothing_of_its_own_still_closes_the_compile() {
    let leg = |created: usize| Counts { items: created, created, ..Counts::default() };
    let mut state = GameState::default();
    record_leg(&mut state, &leg(100), 10.0, 400, false, false);
    record_leg(&mut state, &leg(0), 2.0, 0, true, false);
    assert_eq!((state.last_compile_secs, state.cache_bytes), (Some(12.0), Some(400)), "the compile's own figures");
    assert_eq!((state.secs_partial, state.cache_partial), (0.0, 0), "nothing carries over to the next compile");
    assert_eq!(state.last, Some(leg(100)));
    record_leg(&mut state, &leg(0), 1.0, 0, true, false);
    assert_eq!((state.last_compile_secs, state.cache_bytes), (Some(12.0), Some(400)), "an empty compile measures nothing");
    assert_eq!(state.last, Some(leg(0)));
}

#[test]
fn the_counts_round_trip_and_older_state_makes_no_claim() {
    let old: GameState = serde_json::from_str(r#"{"driver":"d","created":4,"lastCompileMs":5}"#).unwrap();
    assert_eq!((old.last, old.counts_partial), (None, Counts::default()));
    let last = Counts { items: 9, created: 5, refused: 2, unbuilt: 1, crashed: 1, hung: 0 };
    let saved = GameState { last: Some(last), counts_partial: Counts { hung: 3, ..Counts::default() }, ..old };
    let text = serde_json::to_string(&saved).unwrap();
    assert!(text.contains("\"countsPartial\"") && text.contains("\"unbuilt\":1"));
    let back: GameState = serde_json::from_str(&text).unwrap();
    assert_eq!((back.last, back.counts_partial.hung), (Some(last), 3));
    assert_eq!(last.failed(), 4);
    let cleared = cleared_state(GameState { scan: Some(ScanRecord::default()), ..back }).unwrap();
    assert_eq!((cleared.last, cleared.counts_partial), (None, Counts::default()));
}

#[test]
fn a_games_cache_comes_from_its_plan_or_before_one_from_its_recorded_pipelines() {
    use peebify_helpers::shaders::d3d12::ComputePso;
    use peebify_helpers::shaders::pack::{self, Record};
    let dir = temp_dir("estimate");
    let pso = |cs: u8| Record::Compute12(ComputePso { root_signature: [9; 20], shader: [cs; 20], node_mask: 0, flags: 0 });
    std::fs::write(dir.join(RECORDING_FILE), [pack::header(), pack::encode(&pso(1)), pack::encode(&pso(2))].concat())
        .unwrap();
    let none = KeyCounts::default();
    let wuwa = cache_size("wuwa", &dir, &GameState::default(), &gpu("d"), &none, None);
    assert_eq!((wuwa.estimate, wuwa.growth), (Some(2 * 46_700), Some(2 * 46_700)), "the recorded pipelines, no plan yet");
    let planned = KeyCounts { items: 10, pending: 4, ..none };
    let bd2 = cache_size("bd2", &dir, &GameState::default(), &gpu("d"), &planned, None);
    assert_eq!((bd2.estimate, bd2.growth), (Some(10 * 24_576), Some(4 * 24_576)), "the vendor's figure");
    let done = cache_size("bd2", &dir, &GameState::default(), &gpu("d"), &KeyCounts { pending: 0, ..planned }, None);
    assert_eq!(done.growth, Some(0), "a compiled game queued again adds nothing");
    let measured = GameState { bytes_per_item: Some(1_000), cache_bytes: Some(7), ..GameState::default() };
    let running = cache_size("wuwa", &dir, &measured, &gpu("d"), &planned, Some(1));
    let left = CacheSize { bytes: Some(7), estimate: Some(10_000), growth: Some(1_000), capped: false };
    assert_eq!(running, left, "measured, and left");
    let old: GameState = serde_json::from_str(r#"{"driver":"d","cacheBytes":5}"#).unwrap();
    assert_eq!(old.bytes_per_item, None, "an older state has no measured figure");
    let _ = std::fs::remove_dir_all(&dir);
}
