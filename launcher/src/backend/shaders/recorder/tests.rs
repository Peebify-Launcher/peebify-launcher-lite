// ------------ Shader Recorder Tests ------------
// When the recorder attaches and what keeps a game from recording, the saved verdict and policy, the helper's
// arguments, where recordings live and what deleting them frees.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::Instant;
use peebify_helpers::shaders::session::{EXIT_ANTI_CHEAT, EXIT_STOPPED, EXIT_UNCHECKED};
use crate::backend::shaders::gpu;
use super::*;
use super::sessions::{
    continue_session, elsewhere, end_lingering, kept_out_by_helper, lingering, release_reported, release_stale,
    watch_helper, Running,
};
use super::super::report::{BUSY, DECLINED, NEW_ANTI_CHEAT, UNCHECKED};

#[test]
fn the_recorder_watches_direct3d_12_only_for_games_that_use_it() {
    assert_eq!(recorder_api("dx12"), "dx12");
    assert_eq!(recorder_api("dx11"), "dx11");
    assert_eq!(recorder_api("anything"), "dx11");
}

#[test]
fn the_recorder_never_attaches_to_a_game_that_does_not_run_on_directx() {
    let (nvidia, amd) = (Some(gpu::caps(Vendor::Nvidia)), Some(gpu::caps(Vendor::Amd)));
    assert_eq!(block_of(true, "dx11", nvidia, true), None);
    assert_eq!(block_of(true, "dx12", nvidia, true), None);
    assert_eq!(block_of(true, "vulkan", nvidia, true), Some("notDirectX"));
    assert_eq!(block_of(true, "dx11", amd, true), None, "an AMD card records Direct3D 11 with its layouts");
    assert_eq!(block_of(true, "dx12", amd, true), None);
    assert_eq!(block_of(true, "dx12", Some(gpu::caps(Vendor::Intel)), true), None, "an Intel card records");
    assert_eq!(block_of(true, "dx11", Some(gpu::caps(Vendor::Other)), true), Some("gpu"));
    assert_eq!(block_of(true, "dx11", None, true), Some("gpu"));
    assert_eq!(block_of(false, "dx11", nvidia, true), Some("notDirectX"));
    let records = Caps { record: true, ..gpu::caps(Vendor::Other) };
    assert_eq!(block_of(true, "dx11", Some(records), true), None, "the capability decides, not the vendor");
}

#[test]
fn what_keeps_a_game_from_recording_is_told_most_lasting_first() {
    let (nvidia, amd) = (Some(gpu::caps(Vendor::Nvidia)), Some(gpu::caps(Vendor::Amd)));
    let other = Some(gpu::caps(Vendor::Other));
    assert_eq!(block_of(true, "vulkan", amd, false), Some("notDirectX"), "a game off DirectX never records");
    assert_eq!(block_of(true, "dx12", other, false), Some("gpu"), "a card that can't record, whatever peebify.net says");
    assert_eq!(block_of(true, "dx12", nvidia, false), Some("blocked"));
    assert_eq!(block_of(true, "dx11", amd, false), Some("blocked"));
}

#[test]
fn only_a_card_that_compiles_a_vertex_shader_per_layout_has_the_recorder_save_layouts() {
    assert!(saves_layouts(gpu::caps(Vendor::Amd)));
    assert!(!saves_layouts(gpu::caps(Vendor::Nvidia)), "NVIDIA's recorder hooks what it always did");
    assert!(!saves_layouts(gpu::caps(Vendor::Intel)), "Intel warms every Direct3D 11 stage, as NVIDIA does");
    assert!(!saves_layouts(gpu::caps(Vendor::Other)), "a card that doesn't record");
}

#[test]
fn a_session_on_any_card_but_nvidia_is_marked_so_an_intel_recording_stays_on_this_pc() {
    assert_eq!(session_flags(false, Some(Vendor::Nvidia)), 0);
    assert_eq!(session_flags(false, Some(Vendor::Intel)), SESSION_OTHER_GPU, "kept off peebify.net");
    assert_eq!(session_flags(false, Some(Vendor::Amd)), SESSION_OTHER_GPU, "AMD shares its layouts alone");
    assert_eq!(session_flags(true, Some(Vendor::Intel)), SESSION_OTHER_GPU | SESSION_LAYERS);
    assert_eq!(session_flags(false, None), SESSION_OTHER_GPU, "no card known");
    assert!(!saves_layouts(gpu::caps(Vendor::Intel)), "so an Intel session has no layouts to share either");
}

#[test]
fn the_saved_verdict_keeps_only_the_two_recorder_switches_with_their_defaults_written_out() {
    let policy = json!({
        "features": { "shaderRecorder": false, "clipRecording": false },
        "shaders": { "recorderBlocked": ["hsr", 7], "sharing": false },
        "minimumVersion": "9.9.9"
    });
    assert_eq!(verdict_of(&policy), json!({ "features": { "shaderRecorder": false }, "shaders": { "recorderBlocked": ["hsr"] } }));
    assert_eq!(verdict_of(&json!({})), json!({ "features": { "shaderRecorder": true }, "shaders": { "recorderBlocked": [] } }));
    assert_eq!(verdict_of(&json!({ "features": { "shaderRecorder": "no" } }))["features"]["shaderRecorder"], true);
}

#[test]
fn a_saved_verdict_is_read_strictly_and_anything_unreadable_means_blocked() {
    let dir = scratch("verdict-read");
    let path = dir.join(VERDICT_FILE);
    assert_eq!(read_verdict(&path), Saved::Missing);
    std::fs::write(&path, r#"{"features":{"shaderRecorder":true},"shaders":{"recorderBlocked":["bd2"]},"extra":1}"#).unwrap();
    let kept = json!({ "features": { "shaderRecorder": true }, "shaders": { "recorderBlocked": ["bd2"] } });
    assert_eq!(read_verdict(&path), Saved::Verdict(kept));
    for bad in [
        "",
        "{\"features\":",
        "[]",
        r#"{"features":{"shaderRecorder":true}}"#,
        r#"{"features":{"shaderRecorder":"yes"},"shaders":{"recorderBlocked":[]}}"#,
        r#"{"features":{"shaderRecorder":true},"shaders":{"recorderBlocked":[5]}}"#,
    ] {
        std::fs::write(&path, bad).unwrap();
        assert_eq!(read_verdict(&path), Saved::Malformed, "{bad}");
    }
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    assert_eq!(read_verdict(&path), Saved::Malformed, "a folder in its place can't be read");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_policy_follows_the_saved_verdict_until_a_live_one_replaces_it() {
    let dir = scratch("verdict-seed");
    let nothing = Policy::new();
    seed_verdict(&nothing, &dir);
    assert!(nothing.shader_recorder("bd2"), "nothing was saved yet");

    save_verdict(&dir, &json!({ "shaders": { "recorderBlocked": ["bd2"], "sharing": false } }));
    let saved = Policy::new();
    seed_verdict(&saved, &dir);
    assert!(!saved.shader_recorder("bd2") && saved.shader_recorder("re1999"));
    assert!(saved.shader_sharing(), "only the recorder switches are kept");

    std::fs::write(dir.join(VERDICT_FILE), b"{\"features\": {").unwrap();
    let broken = Policy::new();
    seed_verdict(&broken, &dir);
    assert!(!broken.shader_recorder("re1999"), "a damaged verdict blocks every game");
    assert!(dir.join(VERDICT_FILE).exists(), "and keeps blocking on the next start");

    save_verdict(&dir, &json!({ "features": { "shaderRecorder": true } }));
    let live = Policy::new();
    seed_verdict(&live, &dir);
    assert!(live.shader_recorder("bd2") && live.shader_recorder("re1999"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_games_marked_as_administrator_get_an_elevated_helper() {
    assert!(needs_admin(&json!({ "shaders": { "engine": "unity", "admin": true } })));
    assert!(!needs_admin(&json!({ "shaders": { "engine": "unity" } })));
    assert!(!needs_admin(&json!({ "shaders": { "admin": true } })), "an entry without a known engine isn't a shaders profile");
    assert!(!needs_admin(&json!({})));
}

#[test]
fn the_helper_is_told_the_main_window_class_of_the_games_engine() {
    let unreal = json!({ "shaders": { "engine": "unreal", "api": "dx12" } });
    assert_eq!(window_args(&unreal), ["--window", "UnrealWindow"]);
    assert_eq!(window_args(&json!({ "shaders": { "engine": "unity" } })), ["--window", "UnityWndClass"]);
    assert!(window_args(&json!({})).is_empty());
    assert_eq!(window_args(game_profiles::profile("wuwa")), ["--window", "UnrealWindow"], "from the profile's engine");
}

#[test]
fn the_recording_lives_in_the_games_data_folder() {
    let dir = Path::new("data").join("shaders").join("bd2");
    assert_eq!(recording_path(&dir), dir.join("recording.pack"));
}

#[test]
fn a_session_published_with_the_subst_drive_resolved_still_belongs_to_the_game() {
    let dir = Path::new(r"S:\Peebify\shaders\bd2");
    let subst = |path: &Path| PathBuf::from(path.to_string_lossy().replacen(r"S:\", r"D:\Real\", 1));
    let resolved = r"D:\Real\Peebify\shaders\bd2\recording.pack";
    assert!(records_into(Some(resolved), dir, subst), "the path the helper was given");
    assert!(records_into(Some(r"S:\Peebify\shaders\bd2\recording.pack"), dir, subst));
    assert!(!records_into(Some(r"D:\Real\Peebify\shaders\hsr\recording.pack"), dir, subst), "another game");
    assert!(!records_into(None, dir, subst));
    assert!(records_into(Some(r"S:\Peebify\shaders\bd2\recording.pack"), dir, Path::to_path_buf), "no subst drive");
}

pub(crate) fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("peebify-recorder-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_recording_set_aside_counts_on_disk_until_delete_removes_it() {
    use peebify_helpers::shaders::session::RECORDING_ASIDE_SUFFIX;
    let aside = format!("{}{RECORDING_ASIDE_SUFFIX}", library::RECORDING_FILE);
    assert_eq!(library::RECORDING_ASIDE_FILE, aside, "the name the recorder sets a damaged recording aside under");
    let dir = scratch("aside");
    std::fs::write(recording_path(&dir), vec![1u8; 300]).unwrap();
    std::fs::write(dir.join(library::RECORDING_ASIDE_FILE), vec![2u8; 700]).unwrap();
    std::fs::write(dir.join(library::SHARED_FILE), vec![3u8; 50]).unwrap();
    assert_eq!(status::recording_bytes(&dir), 1000);
    delete_recording(&dir);
    assert!(!dir.join(library::RECORDING_ASIDE_FILE).exists() && !recording_path(&dir).exists());
    assert_eq!(status::recording_bytes(&dir), 0);
    assert!(dir.join(library::SHARED_FILE).exists(), "shared shaders are not the recording");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_proxy_dll_or_reshade_beside_the_game_counts_as_a_graphics_layer() {
    let (clean, proxied, shaded) = (scratch("layers-clean"), scratch("layers-dxgi"), scratch("layers-reshade"));
    std::fs::write(clean.join("Game.exe"), b"exe").unwrap();
    std::fs::write(proxied.join("dxgi.dll"), b"dll").unwrap();
    std::fs::write(shaded.join("ReShade.ini"), b"[GENERAL]").unwrap();
    assert!(!layers_beside(&[clean.clone()]));
    assert!(layers_beside(&[clean.clone(), proxied.clone()]));
    assert!(layers_beside(&[shaded.clone()]));
    assert!(!layers_beside(&[]));
    for dir in [clean, proxied, shaded] {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

fn blank_session() -> Box<Session> {
    let session: Box<Session> = Box::new(unsafe { core::mem::zeroed() });
    session.initialize();
    session
}

#[test]
fn the_live_answer_is_empty_once_the_game_is_gone_and_counts_the_recordings_total_while_it_runs() {
    let session = blank_session();
    session.status.store(STATUS_RECORDING, Ordering::Relaxed);
    session.recorded.store(5, Ordering::Relaxed);
    assert_eq!(status_value(&session, false, true, || false, |new| 10 + new, || 99), Value::Null);
    let live = status_value(&session, true, true, || false, |new| 10 + new, || 99);
    assert_eq!(live["phase"], "recording");
    assert_eq!((live["total"].clone(), live["newShaders"].clone()), (json!(15), json!(5)), "held 10, 5 new");
    assert_eq!(status_value(&session, true, true, || true, |new| new, || 0)["phase"], "full");
}

#[test]
fn a_kept_failure_is_shown_after_the_game_is_gone_with_the_recordings_own_count() {
    let session = blank_session();
    session.fail("it went wrong");
    session.recorded.store(5, Ordering::Relaxed);
    let kept = status_value(&session, false, true, || true, |new| new, || 12);
    assert_eq!((kept["phase"].as_str(), kept["hooked"].as_bool()), (Some("failed"), Some(false)));
    assert!(kept.get("error").is_none(), "the recorder's own words stay in the logs");
    assert_eq!((kept["total"].clone(), kept["newShaders"].clone()), (json!(12), json!(0)));
    assert_eq!(status_value(&session, false, false, || false, |new| new, || 12), Value::Null);
    session.dll_stage.store(STAGE_HOOKED, Ordering::Relaxed);
    assert_eq!(status_value(&session, false, true, || false, |new| new, || 12)["hooked"], true, "it failed while recording");
}

#[test]
fn each_recorder_status_has_its_phase_and_the_size_limit_pauses_only_a_recorder_in_the_game() {
    use peebify_helpers::shaders::session::{STATUS_IDLE, STATUS_WAITING};
    let table = [
        (STATUS_IDLE, false, "waiting"),
        (STATUS_WAITING, true, "waiting"),
        (STATUS_INJECTING, true, "attaching"),
        (STATUS_ATTACHED, false, "attached"),
        (STATUS_ATTACHED, true, "full"),
        (STATUS_RECORDING, false, "recording"),
        (STATUS_RECORDING, true, "full"),
        (STATUS_FAILED, true, "failed"),
        (STATUS_STOPPED, true, "stopped"),
    ];
    for (status, full, want) in table {
        assert_eq!(phase(status, full), want, "status {status}, full {full}");
    }
}

#[test]
fn a_recording_at_its_size_limit_is_full_and_no_limit_never_is() {
    let dir = scratch("at-limit");
    let session = blank_session();
    assert!(!at_limit(&session, &dir), "no limit");
    session.limit_mb.store(1, Ordering::Relaxed);
    assert!(!at_limit(&session, &dir), "no recording yet");
    std::fs::write(recording_path(&dir), vec![0u8; (1 << 20) - 1]).unwrap();
    assert!(!at_limit(&session, &dir));
    std::fs::write(recording_path(&dir), vec![0u8; 1 << 20]).unwrap();
    assert!(at_limit(&session, &dir));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_launch_waiting_for_its_game_shows_as_waiting_until_its_helper_ends_or_is_stopped() {
    let dir = scratch("waiting");
    let mut baseline = Baseline::unknown();
    baseline.shaders = Some(7);
    let held = Hold::new(&dir, None, false, None, baseline);
    let exit = Arc::clone(&held.exit);
    HOLDS.lock().insert("waiting-test".into(), held);
    let live = live_status(&dir, None);
    assert_eq!((live["phase"].as_str(), live["total"].as_u64()), (Some("waiting"), Some(7)));
    HOLDS.lock().get_mut("waiting-test").unwrap().reported = true;
    assert_eq!(live_status(&dir, None), Value::Null, "its game already closed and was reported");
    HOLDS.lock().get_mut("waiting-test").unwrap().reported = false;
    HOLDS.lock().get_mut("waiting-test").unwrap().stopped = true;
    assert_eq!(live_status(&dir, None), Value::Null, "stopped before the game came");
    assert!(!left_in_game(&dir), "nothing got into a game");
    HOLDS.lock().get_mut("waiting-test").unwrap().stopped = false;
    *exit.lock() = Some(0);
    assert_eq!(live_status(&dir, None), Value::Null, "the helper is done");
    HOLDS.lock().remove("waiting-test");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_stopped_recording_stays_in_its_game_only_once_the_recorder_was_loaded_there() {
    use peebify_helpers::shaders::session::STAGE_MATCHED;
    let dir = Path::new("data").join("bd2");
    let finished = recording(&dir, own_created());
    assert!(!recorder_loaded(&finished, &dir), "the helper stopped before the recorder got in");
    finished.dll_stage.store(STAGE_MATCHED, Ordering::Relaxed);
    assert!(recorder_loaded(&finished, &dir));
    assert!(finished.finish(std::process::id()));
    assert!(recorder_loaded(&finished, &dir), "still loaded in the game after its helper ended");
    let theirs = recording(&Path::new("data").join("hsr"), own_created());
    theirs.dll_stage.store(STAGE_HOOKED, Ordering::Relaxed);
    assert!(!recorder_loaded(&theirs, &dir), "the session now records another game");
}

#[test]
fn a_launcher_started_mid_session_reads_the_recording_once_for_its_baseline() {
    let dir = Path::new("data").join("baseline");
    let reads = std::cell::Cell::new(0);
    let read = || {
        reads.set(reads.get() + 1);
        40
    };
    assert_eq!(adopted_baseline(&dir, 7, 5, read), 35, "40 on disk, 5 of them from this session");
    assert_eq!(adopted_baseline(&dir, 7, 9, read), 35, "kept for the session");
    assert_eq!(reads.get(), 1);
    assert_eq!(adopted_baseline(&dir, 8, 0, read), 40, "another session reads again");
}

#[test]
fn an_opened_session_recording_another_game_has_no_live_answer_for_this_one() {
    let session = blank_session();
    let (here, other) = (Path::new("data").join("bd2"), Path::new("data").join("endfield"));
    assert!(session.publish(std::process::id(), own_created(), &recording_path(&other).to_string_lossy()));
    session.status.store(STATUS_RECORDING, Ordering::Relaxed);
    assert_eq!(session_status(&session, &here, false, Some(3)), Value::Null);
    assert_eq!(session_status(&session, &other, false, Some(3))["phase"], "recording");
    session.fail("their failure");
    assert_eq!(session_status(&session, &here, false, None), Value::Null, "only a held session keeps its failure");
}

fn own_created() -> u64 {
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    peebify_helpers::common::process::process_created(unsafe { GetCurrentProcess() }).unwrap()
}

fn recording(dir: &Path, created: u64) -> Box<Session> {
    let session = blank_session();
    assert!(session.publish(std::process::id(), created, &recording_path(dir).to_string_lossy()));
    session
}

#[test]
fn a_reused_pid_is_not_mistaken_for_a_live_recorder() {
    let dir = Path::new("data").join("bd2");
    assert!(game_alive(&recording(&dir, own_created())));
    assert!(!game_alive(&recording(&dir, own_created() + 1)), "same pid, another process");
    assert!(recording_into(&recording(&dir, own_created()), &dir));
    assert!(!recording_into(&recording(&dir, own_created() + 1), &dir));
    let finished = recording(&dir, own_created());
    assert!(finished.finish(std::process::id()));
    assert!(!game_alive(&finished) && !recording_into(&finished, &dir), "the helper cleared its game when it ended");
}

#[test]
fn another_games_live_recording_keeps_this_one_from_starting_a_helper() {
    let (here, other) = (Path::new("data").join("bd2"), Path::new("data").join("endfield"));
    let theirs = recording(&other, own_created());
    let path = recording_path(&other).to_string_lossy().to_string();
    assert_eq!(elsewhere(&theirs, &here), Some(path));
    assert_eq!(elsewhere(&theirs, &other), None, "a game's own session never refuses it");
    assert_eq!(elsewhere(&recording(&other, own_created() + 1), &here), None, "its game is gone");
    assert!(theirs.finish(std::process::id()));
    assert_eq!(elsewhere(&theirs, &here), None, "its helper finished");
}

#[test]
fn a_report_reads_its_own_or_a_finished_session_but_not_another_games() {
    let (here, other) = (Path::new("data").join("bd2"), Path::new("data").join("endfield"));
    assert!(belongs(&recording(&here, 5), &here));
    assert!(!belongs(&recording(&other, 5), &here));
    let finished = recording(&other, 5);
    assert!(finished.finish(std::process::id()));
    assert!(belongs(&finished, &here));
}

#[test]
fn a_session_left_by_an_earlier_launcher_is_taken_only_while_its_game_runs_and_for_a_known_game() {
    let games = || [("bd2", Path::new("data").join("bd2")), ("endfield", Path::new("data").join("endfield"))];
    let live = recording(&Path::new("data").join("endfield"), own_created());
    assert_eq!(leftover(&live, games()).map(|(id, _)| id), Some("endfield"));
    let reused = recording(&Path::new("data").join("endfield"), own_created() + 1);
    assert_eq!(leftover(&reused, games()), None, "the pid now belongs to another process");
    let unknown = recording(&Path::new("data").join("hsr"), own_created());
    assert_eq!(leftover(&unknown, games()), None);
    let broken = recording(&Path::new("data").join("bd2"), own_created());
    broken.magic.store(0, Ordering::Relaxed);
    assert_eq!(leftover(&broken, games()), None);
}

#[test]
fn a_policy_change_stops_only_the_recordings_it_no_longer_allows_and_a_failed_fetch_keeps_a_block() {
    let policy = Policy::new();
    let live = || vec!["bd2".to_string(), "re1999".to_string()];
    assert!(revoked(live(), &policy).is_empty());
    assert!(policy.adopt(json!({ "shaders": { "recorderBlocked": ["bd2"] } })));
    assert_eq!(revoked(live(), &policy), ["bd2"]);
    assert!(!policy.adopt(json!("peebify.net could not be reached")), "a failed fetch adopts nothing");
    assert_eq!(revoked(live(), &policy), ["bd2"]);
    assert_eq!(refusal(true, policy.shader_recorder("bd2"), None, None), Some(BLOCKED));
    assert!(policy.adopt(json!({ "features": { "shaderRecorder": false } })));
    assert_eq!(revoked(live(), &policy), ["bd2", "re1999"]);
}

#[test]
fn the_recheck_stops_for_an_opt_out_a_block_a_card_that_cannot_record_or_another_vendor() {
    let card = |vendor| Some((vendor, gpu::caps(vendor)));
    let (nvidia, amd, intel) = (card(Vendor::Nvidia), card(Vendor::Amd), card(Vendor::Intel));
    let from_nvidia = Some(Vendor::Nvidia);
    assert_eq!(refusal(true, true, nvidia, from_nvidia), None);
    assert_eq!(refusal(false, true, nvidia, from_nvidia), Some(TURNED_OFF));
    assert_eq!(refusal(true, false, nvidia, from_nvidia), Some(BLOCKED));
    assert_eq!(refusal(true, true, card(Vendor::Other), None), Some(NO_CARD));
    assert_eq!(refusal(true, true, intel, Some(Vendor::Intel)), None, "an Intel card records");
    assert_eq!(refusal(true, true, intel, from_nvidia), Some(NO_CARD), "NVIDIA to Intel");
    assert_eq!(refusal(true, true, amd, Some(Vendor::Amd)), None, "an AMD card records");
    assert_eq!(refusal(true, true, amd, from_nvidia), Some(NO_CARD), "NVIDIA to AMD");
    assert_eq!(refusal(true, true, nvidia, Some(Vendor::Amd)), Some(NO_CARD), "and AMD to NVIDIA");
    assert_eq!(refusal(true, true, amd, None), None, "a session taken over has no vendor to compare");
    assert_eq!(refusal(true, true, None, from_nvidia), None, "a card not read yet never stops a recording");
    assert_eq!(stop_signal_name("bd2"), "Local\\Peebify.ShaderRecorder.Stop.bd2");
}

#[test]
fn a_held_session_is_stale_when_the_folder_differs_it_was_stopped_or_the_helper_has_exited() {
    let dir = Path::new("data").join("bd2");
    let mut held = Hold::new(&dir, None, false, None, Baseline::unknown());
    assert!(!held.is_stale(&dir) && held.live());
    assert!(held.is_stale(&Path::new("data").join("other")));
    held.stopped = true;
    assert!(held.is_stale(&dir));
    held.stopped = false;
    *held.exit.lock() = Some(0);
    assert!(held.is_stale(&dir) && !held.live());
    let left = Hold::new(&dir, None, true, Some(LEFT_RUNNING), Baseline::unknown());
    assert!(left.is_stale(&dir) && !left.live(), "a taken-over session is never continued by a launch");
}

#[test]
fn a_helper_that_found_new_anti_cheat_or_could_not_check_the_folder_is_reported_as_a_launch_kept_out() {
    assert_eq!(kept_out_by_helper(EXIT_ANTI_CHEAT), NEW_ANTI_CHEAT);
    assert_eq!(kept_out_by_helper(EXIT_UNCHECKED), UNCHECKED);
    assert_eq!(kept_out_by_helper(EXIT_STOPPED), EXIT_STOPPED);
}

#[test]
fn a_launch_that_fails_calls_off_its_recorder_so_no_helper_waits_and_no_session_is_kept() {
    let dir = scratch("cancel");
    let kept = || HOLDS.lock().contains_key("cancel-test");
    let held = Hold::new(&dir, None, false, None, Baseline::unknown());
    let exit = Arc::clone(&held.exit);
    HOLDS.lock().insert("cancel-test".into(), held);
    cancel("cancel-test");
    assert!(!kept(), "nothing is left to show a recorder failure on the card");
    assert_eq!(*exit.lock(), Some(CANCELLED));

    let finished = Hold::new(&dir, None, false, Some(DECLINED), Baseline::unknown());
    let exit = Arc::clone(&finished.exit);
    HOLDS.lock().insert("cancel-test".into(), finished);
    cancel("cancel-test");
    assert!(!kept());
    assert_eq!(*exit.lock(), Some(DECLINED), "a helper that has already exited keeps its own code");
    cancel("cancel-test");

    let waiting = Command::new("ping")
        .args(["-n", "30", "127.0.0.1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(process_utils::CREATE_NO_WINDOW)
        .spawn()
        .unwrap();
    let pid = waiting.id();
    let started = Instant::now();
    watch_helper("cancel-test".into(), Running::Plain(waiting), Arc::new(Mutex::new(Some(CANCELLED))), || ());
    assert!(started.elapsed() < HELPER_WATCH_STEP, "a called-off helper is ended at once");
    assert!(!peebify_helpers::common::process::process_alive(pid));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn each_game_keeps_its_own_session_until_its_helper_is_done_and_its_report_is_read() {
    let (dir, other) = (scratch("hold-bd2"), scratch("hold-endfield"));
    let kept = |id: &str| HOLDS.lock().contains_key(id);
    let held = Hold::new(&dir, None, false, None, Baseline::now(&dir));
    let exit = Arc::clone(&held.exit);
    HOLDS.lock().insert("bd2".into(), held);
    HOLDS.lock().insert("endfield".into(), Hold::new(&other, None, false, None, Baseline::now(&other)));
    release_stale("endfield", &other);
    assert!(kept("bd2") && kept("endfield"), "launching another game never drops this one's session");

    session_report(&dir);
    assert!(kept("bd2"), "the helper is in its restart grace, so the session stays");
    assert!(HOLDS.lock()["bd2"].reported);
    release_stale("bd2", &dir);
    assert!(kept("bd2"));
    assert!(continue_session("bd2", &dir));
    assert!(!HOLDS.lock()["bd2"].reported);

    *exit.lock() = Some(0);
    release_stale("bd2", &dir);
    assert!(!kept("bd2") && kept("endfield"));

    HOLDS.lock().insert("bd2".into(), Hold::new(&dir, None, false, Some(DECLINED), Baseline::now(&dir)));
    assert_eq!(session_report(&dir)["status"], "helper-exited");
    assert!(!kept("bd2"), "a helper that has exited leaves nothing to keep");

    HOLDS.lock().insert("bd2".into(), Hold::new(&dir, None, false, Some(BUSY), Baseline::now(&dir)));
    assert_eq!(session_report(&dir)["status"], "busy");
    assert!(!kept("bd2"));
    HOLDS.lock().remove("endfield");
    for dir in [dir, other] {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_session_whose_report_was_read_goes_as_soon_as_its_helper_exits_so_it_holds_no_shared_memory() {
    let (dir, other) = (scratch("release-reported"), scratch("release-waiting"));
    let kept = |id: &str| HOLDS.lock().contains_key(id);
    let mut reported = Hold::new(&dir, None, false, None, Baseline::unknown());
    reported.reported = true;
    let exit = Arc::clone(&reported.exit);
    HOLDS.lock().insert("release-reported".into(), reported);
    let waiting = Hold::new(&other, None, false, None, Baseline::unknown());
    let still = Arc::clone(&waiting.exit);
    HOLDS.lock().insert("release-waiting".into(), waiting);

    release_reported(&still);
    assert!(kept("release-waiting"), "its game has not closed yet, so its report is still to come");
    *exit.lock() = Some(0);
    release_reported(&exit);
    assert!(!kept("release-reported") && kept("release-waiting"));
    HOLDS.lock().remove("release-waiting");
    for dir in [dir, other] {
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn a_launch_ends_a_helper_left_only_in_its_restart_grace_and_keeps_one_still_waiting_for_the_game() {
    let dir = scratch("lingering");
    let kept = || HOLDS.lock().contains_key("lingering-test");
    HOLDS.lock().insert("lingering-test".into(), Hold::new(&dir, None, false, None, Baseline::unknown()));
    assert!(end_lingering("lingering-test", &dir) && kept(), "its game has not started yet, so it is continued");

    HOLDS.lock().get_mut("lingering-test").unwrap().reported = true;
    let exit = lingering("lingering-test", &dir).expect("its game already closed");
    let helper = std::thread::spawn(move || {
        std::thread::sleep(LINGER_END_STEP * 2);
        *exit.lock() = Some(EXIT_STOPPED);
    });
    assert!(end_lingering("lingering-test", &dir));
    assert!(!kept(), "a new helper starts in its place");
    helper.join().unwrap();
    with_stop_signal("lingering-test", Signal::reset);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_data_folder_reached_through_a_junction_is_given_to_the_recorder_at_its_final_path() {
    use peebify_helpers::common::process::open_unlinked;
    let folder = scratch("final-path");
    let (real, linked) = (folder.join("real"), folder.join("linked"));
    std::fs::create_dir_all(&real).unwrap();
    let made = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&linked)
        .arg(&real)
        .output()
        .is_ok_and(|out| out.status.success());
    if made {
        let given = final_recording(&recording_path(&linked));
        assert_eq!(given, final_recording(&recording_path(&real)));
        assert!(open_unlinked(&recording_path(&linked)).is_err(), "the recorder refuses the path through the junction");
        assert!(open_unlinked(&given).is_ok(), "and opens the one it is given");
        assert!(records_into(Some(&given.to_string_lossy()), &linked, final_recording));
        assert!(records_into(Some(&recording_path(&linked).to_string_lossy()), &linked, final_recording));
    }
    let missing = folder.join("missing").join(library::RECORDING_FILE);
    assert_eq!(final_recording(&missing), missing, "a folder that isn't there keeps its path");
    let _ = std::fs::remove_dir_all(&folder);
}
