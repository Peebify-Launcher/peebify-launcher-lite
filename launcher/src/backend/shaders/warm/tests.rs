// ------------ Shader Warm Runner Tests ------------
// AGS registration on AMD, work folders and what a compile leaves behind, the item list and checkpoints, stopping
// a stuck or hung warm, and reading the helper's output lines.

use peebify_helpers::shaders::warm_states::{ADAPTER_MISSING_EXIT, AGILITY_FAILED_EXIT, COMMIT_UNSEEN_EXIT};
use crate::backend::shaders::gpu::{self, Vendor};
use super::*;
use super::runtime::{adapter_missing, agility_failed};

fn proven(name: &str, ags: bool) -> GameKey {
    GameKey { key: cache::name_key(name), name: name.into(), ags, reachable: true }
}

#[test]
fn only_amd_registers_a_proven_ags_app_through_the_dll_peebify_ships_and_only_for_direct3d_12() {
    let exe = Path::new("games/Client-Win64-Shipping.exe");
    let shipped = || Some(PathBuf::from("resources/amd_ags_x64.dll"));
    let unused = || -> Option<PathBuf> { panic!("only a compile that registers an app looks for the DLL") };
    let (amd, nvidia) = (gpu::caps(Vendor::Amd), gpu::caps(Vendor::Nvidia));
    let key = proven("Client", true);
    let ags = ags_for(amd, "dx12", Some(&key), exe, true, shipped).unwrap();
    assert_eq!((ags.dll, ags.app.as_str()), (PathBuf::from("resources/amd_ags_x64.dll"), "Client"));
    assert_eq!(ags.engine, "", "an exe without a version names no engine");
    assert_eq!(ags_for(amd, "dx12", Some(&key), exe, true, || None), None, "the shipped DLL missing or changed");
    assert_eq!(ags_for(nvidia, "dx12", Some(&key), exe, true, unused), None, "an NVIDIA compile never loads AGS");
    assert_eq!(ags_for(amd, "dx11", Some(&key), exe, true, unused), None, "AGS registers Direct3D 12 devices");
    assert_eq!(ags_for(amd, "dx12", Some(&proven("Client-Win64-Shipping.exe", false)), exe, true, unused), None);
    assert_eq!(ags_for(amd, "dx12", None, exe, true, unused), None, "an app name is used once a launch proved it");
    assert_eq!(ags_app(amd, "dx12", Some(&proven("", true))), None);
}

#[test]
fn only_the_ags_build_peebify_ships_passes_its_check() {
    let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources").join(AGS_DLL);
    assert!(trusted_ags(&shipped), "the pinned SHA-256 is the bundled build's");
    let dir = std::env::temp_dir().join(format!("peebify-warm-ags-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let bytes = std::fs::read(&shipped).unwrap();
    let changed = dir.join(AGS_DLL);
    std::fs::write(&changed, &bytes[..bytes.len() - 1]).unwrap();
    assert!(!trusted_ags(&changed), "a changed file");
    assert!(!trusted_ags(&dir.join("missing.dll")), "a missing one");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_compiler_gets_the_ags_arguments_only_with_a_registration_and_unreal_names_its_engine_version() {
    assert!(ags_args(None).is_empty());
    let (dll, engine) = (PathBuf::from("resources/amd_ags_x64.dll"), "UnrealEngine4.26".to_string());
    let ags = Ags { dll, app: "Client".into(), engine };
    let args: Vec<String> = ags_args(Some(&ags)).iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
    let wanted =
        ["--ags-dll", "resources/amd_ags_x64.dll", "--ags-app", "Client", "--ags-engine", "UnrealEngine4.26"];
    assert_eq!(args, wanted);
    assert_eq!(engine_name(true, Some((4, 26))), "UnrealEngine4.26");
    assert_eq!(engine_name(true, Some((5, 3))), "UnrealEngine5.3");
    assert_eq!(engine_name(true, Some((1, 0))), "", "a project version, not the engine's");
    assert_eq!(engine_name(false, Some((4, 26))), "", "only Unreal names its engine this way");
    assert_eq!(engine_name(true, None), "");
    let file = std::env::current_exe().unwrap();
    assert!(file_version(&file).is_none_or(|(major, _)| major < 100), "reads the fixed version when there is one");
}

#[test]
fn a_compile_registered_as_an_ags_app_is_a_target_of_its_own() {
    let mut target = Target {
        root: PathBuf::from("games"),
        exe: PathBuf::from("games/Client-Win64-Shipping.exe"),
        exe_name: "Client-Win64-Shipping.exe".into(),
        api: "dx12".into(),
        gpu: Gpu {
            vendor: Vendor::Amd,
            name: "GPU".into(),
            luid: 1,
            ids: (0x1002, 0x744c, 0),
            memory: 0,
            driver_id: "d".into(),
            driver_version: String::new(),
        },
        dir: PathBuf::from("data"),
        ags: None,
        ray_tracing: true,
    };
    assert_eq!(target.identity(), "d|Client-Win64-Shipping.exe|dx12");
    let dll = PathBuf::from("resources/amd_ags_x64.dll");
    target.ags = Some(Ags { dll, app: "Client".into(), engine: String::new() });
    assert_eq!(target.identity(), "d|Client-Win64-Shipping.exe|dx12|ags=Client");
    assert_eq!(target.ags_app(), "Client");
}

#[test]
fn the_first_work_folder_that_can_be_emptied_is_used() {
    let dir = Path::new("data\\game");
    assert_eq!(pick_work(dir, |_| true), Some(dir.join("work")));
    let mut tried = Vec::new();
    let held = |work: &Path| {
        tried.push(work.file_name().unwrap().to_string_lossy().to_string());
        !work.ends_with("work") && !work.ends_with("work-1")
    };
    assert_eq!(pick_work(dir, held), Some(dir.join("work-2")));
    assert_eq!(tried, ["work", "work-1", "work-2"], "the folders after it are left alone");
    assert_eq!(pick_work(dir, |_| false), None, "ten held folders and the compile can't run");
}

fn leftover(work: &Path, identity: &str, keys: &[Key], states: &[u8]) {
    std::fs::create_dir_all(work).unwrap();
    write_items(work, identity, keys).unwrap();
    let mut file = warm_states::header(4321, states.len() as u32).to_vec();
    file.extend(states);
    std::fs::write(work.join(STATES_FILE), file).unwrap();
}

#[test]
fn a_compile_peebify_didnt_see_end_leaves_only_its_created_items_behind() {
    let dir = std::env::temp_dir().join(format!("peebify-warm-left-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let keys: Vec<Key> = (1u8..=6).map(|b| [b; 20]).collect();
    let (created, running, left) = (State::Created as u8, State::Running as u8, State::Left as u8);
    let states = [created, running, State::Suspect as u8, created, left, State::Refused as u8];
    leftover(&dir.join("work"), "d|Game.exe|dx11", &keys, &states);
    leftover(&dir.join("work-3"), "d|Game.exe|dx11", &keys[..2], &[left, created]);
    leftover(&dir.join("work-4"), "old|Game.exe|dx11", &keys[2..], &[created; 4]);
    let owner = |id: &'static str| move |owner: &str| owner == id;
    let found = leftover_created(&dir, owner("d|Game.exe|dx11"));
    assert_eq!(found, vec![[1; 20], [4; 20], [2; 20]], "suspects, running and left items don't count");
    assert!(leftover_created(&dir, owner("new|Game.exe|dx11")).is_empty(), "another driver, exe or API");
    std::fs::write(dir.join("work").join(STATES_FILE), warm_states::header(4321, 5)).unwrap();
    assert_eq!(leftover_created(&dir, owner("d|Game.exe|dx11")), vec![[2; 20]], "states of another pack");
    clear_work(&dir);
    assert!(work_folders(&dir).all(|work| !work.exists()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_item_list_round_trips_and_anything_else_reads_as_nothing() {
    let keys: Vec<Key> = vec![[9; 20], [3; 20], [9; 20]];
    let bytes = encode_items("d|Game.exe|dx12", &keys);
    assert_eq!(decode_items(&bytes), Some(("d|Game.exe|dx12", keys.clone())), "order and repeats are kept");
    assert_eq!(decode_items(&bytes[..bytes.len() - 1]), None, "truncated");
    let mut longer = bytes.clone();
    longer.push(0);
    assert_eq!(decode_items(&longer), None);
    let mut newer = bytes.clone();
    newer[8] = 2;
    assert_eq!(decode_items(&newer), None, "another version");
    assert_eq!(decode_items(b"PEEBKEYS"), None);
    assert_eq!(decode_items(&encode_items("", &[])), Some(("", Vec::new())));
}

#[test]
fn a_checkpoint_takes_only_the_items_created_so_far() {
    let keys: Vec<Key> = (1u8..=5).map(|b| [b; 20]).collect();
    let states = [State::Created, State::Running, State::Waiting, State::Left, State::Created].map(|s| s as u8);
    assert_eq!(created_keys(&states, &keys), vec![[1; 20], [5; 20]]);
    assert!(created_keys(&[], &keys).is_empty());
}

#[test]
fn a_stuck_stop_is_closed_but_a_warm_saving_its_cache_is_left_alone() {
    let t0 = Instant::now();
    let at = |secs: f64| t0 + Duration::from_secs_f64(secs);
    let action = |stop, done, now| exit_action(stop, done, now, EXIT_LIMIT);
    assert_eq!(action(Some(t0), None, at(31.0)), Exit::Kill(STUCK), "progress lines don't keep it alive");
    assert_eq!(action(Some(t0), None, at(29.5)), Exit::Wait);
    assert_eq!(action(Some(t0), Some(at(5.0)), at(595.0)), Exit::Wait, "done, then 590s of silence");
    assert_eq!(action(None, Some(t0), at(590.0)), Exit::Wait, "a complete run saving its cache");
    assert_eq!(action(None, Some(t0), at(601.0)), Exit::Kill(UNSAVED));
    assert_eq!(action(Some(t0), Some(t0), at(601.0)), Exit::Kill(UNSAVED));
    assert_eq!(action(None, None, at(10_000.0)), Exit::Wait, "the helper's watchdog owns hangs");
}

#[test]
fn a_warm_that_left_a_hung_worker_in_the_driver_gets_a_minute_to_exit() {
    let t0 = Instant::now();
    let at = |secs: f64| t0 + Duration::from_secs_f64(secs);
    assert_eq!((exit_limit(0), exit_limit(2)), (EXIT_LIMIT, HUNG_EXIT_LIMIT));
    assert_eq!(exit_action(None, Some(t0), at(59.0), exit_limit(1)), Exit::Wait);
    assert_eq!(exit_action(None, Some(t0), at(61.0), exit_limit(1)), Exit::Kill(UNSAVED));
    assert_eq!(exit_wait(None, Some(t0), at(20.0), exit_limit(1)), (Duration::from_secs(40), UNSAVED));
    assert_eq!(exit_wait(Some(t0), None, at(10.0), EXIT_LIMIT), (Duration::from_secs(20), STUCK));
    assert_eq!(exit_wait(None, None, t0, EXIT_LIMIT), (EXIT_LIMIT, OPEN_AFTER_OUTPUT), "output closed early");
    assert_eq!(exit_wait(None, Some(t0), at(700.0), EXIT_LIMIT).0, Duration::ZERO);
}

#[test]
fn only_an_amd_direct3d_12_run_that_marks_counts_just_what_the_driver_confirmed_saved() {
    assert!(saves_behind(Vendor::Amd, "dx12"));
    assert!(!saves_behind(Vendor::Amd, "dx11") && !saves_behind(Vendor::Nvidia, "dx12"));
    assert!(!saves_behind(Vendor::Intel, "dx12"));
    assert_eq!(durable(false, 0), usize::MAX, "no marks at all counts as before");
    assert_eq!(durable(true, 0), 0, "a marking run that saw no confirmation counts nothing");
    assert_eq!(durable(true, 1500), 1500, "everything below the last confirmed mark");
    assert!(exit_fine(Some(0)) && exit_fine(Some(COMMIT_UNSEEN_EXIT)), "an unconfirmed commit isn't a failure");
    assert!(!exit_fine(Some(1)) && !exit_fine(None));
    let waits = Duration::from_millis(warm_states::COMMIT_WAIT_MS);
    assert!(waits < EXIT_LIMIT, "the compiler gives up before Peebify closes it");
}

#[test]
fn a_line_of_output_that_isnt_utf8_still_reads() {
    assert_eq!(line_of(b"{\"event\":\"alive\"}\r\n"), r#"{"event":"alive"}"#);
    assert_eq!(line_of(b"bad \xff\xfe line\n"), "bad \u{fffd}\u{fffd} line");
    assert_eq!(line_of(b"last words"), "last words", "the end of output without a newline");
    assert_eq!(line_of(b"\n"), "");
}

#[test]
fn done_lines_of_this_compiler_and_of_an_older_one_both_read() {
    let new = serde_json::json!({
        "event": "done", "done": 10, "total": 12, "created": 6, "refused": 2, "unbuilt": 1, "hung": 1,
        "seconds": 4.5, "ended": "stopped", "peakMb": 5_100, "budgetMb": 6_144, "workers": 3,
        "top": [{ "reason": "rootSignature", "hr": 2147942487u32, "count": 2 }, { "reason": "nope", "hr": 1, "count": 1 }],
        "first": [{ "item": 3, "hr": 2147942487u32 }, { "item": "x" }],
    });
    let done = parse_done(&new);
    let want = Counts { items: 10, created: 6, refused: 2, unbuilt: 1, crashed: 0, hung: 1 };
    assert_eq!((done.reported, done.ended, done.seconds), (want, Ended::Stopped, 4.5));
    assert_eq!(done.top, vec![Tally { reason: Reason::RootSignature, hr: 0x8007_0057, count: 2 }]);
    assert_eq!(done.first, vec![(3, 0x8007_0057)]);
    assert_eq!(done.memory, Memory { peak_mb: 5_100, budget_mb: 6_144, workers: 3 });
    assert!(done_note(&done, 12).ends_with("peaked at 5100 MB of a 6144 MB budget, with 3 workers at the end"));
    assert!(!done.noflush, "flushes as usual unless the compiler says it held them");
    let held = parse_done(&serde_json::json!({ "ended": "complete", "noflush": true }));
    assert!(held.noflush && done_note(&held, 0).ends_with("waited until every create was done"));
    let old = serde_json::json!({ "event": "done", "done": 10, "total": 10, "failed": 3, "seconds": 2.0, "stopped": false });
    let done = parse_done(&old);
    assert_eq!((done.reported.created, done.reported.refused, done.ended), (7, 3, Ended::Complete));
    let stopped = parse_done(&serde_json::json!({ "done": 1, "stopped": true }));
    assert_eq!(stopped.ended, Ended::Stopped);
    assert_eq!(parse_done(&serde_json::json!({ "ended": "removed" })).ended, Ended::Removed);
    assert_eq!(parse_done(&serde_json::json!({ "ended": "hang" })).ended, Ended::Hang);
    assert_eq!(parse_done(&serde_json::json!({ "ended": "odd" })).ended, Ended::Crashed, "anything else");
}

#[test]
fn a_progress_line_carries_the_threads_the_memory_budget_lets_take_items() {
    let line =
        serde_json::json!({ "event": "progress", "done": 40, "total": 100, "workers": 4, "threads": 32, "rate": 12.5 });
    let progress = progress_of(&line, 900, 1_000);
    assert_eq!((progress.phase, progress.done, progress.total, progress.rate), (Phase::Compiling, 940, 1_000, 12.5));
    assert_eq!((progress.workers, progress.threads), (4, 32));
    let older = progress_of(&serde_json::json!({ "done": 1 }), 0, 9);
    assert_eq!((older.workers, older.threads), (0, 0));
}

#[test]
fn a_run_ends_as_its_done_line_says_fails_on_an_error_line_and_crashed_otherwise() {
    let fault = Some(0xC000_0005);
    assert_eq!(classify(Some(Ended::Complete), None, false, fault), (Ended::Complete, None), "done wins");
    assert_eq!(classify(Some(Ended::Stopped), Some("late".into()), true, Some(1)), (Ended::Stopped, None));
    let panic = classify(None, Some("the shader compiler failed: boom".into()), false, Some(0xC000_0409));
    let failed = |code, detail: &str| Some(Failure::new(code, detail));
    assert_eq!(panic, (Ended::Failed, failed(Code::CompilerCrashed, "the shader compiler failed: boom")));
    assert_eq!(classify(None, None, true, Some(1)), (Ended::Killed, None), "closed for being stuck");
    let crashed = classify(None, None, false, fault);
    let closed = "the shader compiler closed partway (access violation)";
    assert_eq!(crashed, (Ended::Crashed, failed(Code::CompilerCrashed, closed)));
    assert_eq!(classify(None, None, false, None), (Ended::Crashed, failed(Code::CompilerCrashed, CLOSED)));
    assert_eq!(classify(None, None, false, Some(0)), (Ended::Crashed, failed(Code::CompilerCrashed, CLOSED)));
    let device = classify(None, Some("could not create a D3D12 device: 0x887a0004".into()), false, Some(1));
    assert_eq!(device.1.map(|f| f.code), Some(Code::Device));
    assert_eq!(classify(None, Some("states file busy".into()), false, Some(1)).1.map(|f| f.code), Some(Code::Other));
    assert_eq!(exit_text(0xC000_0409), "0xc0000409 (fail-fast abort)");
    assert_eq!(exit_text(0xC000_001D), "0xc000001d (illegal instruction)");
    assert_eq!(exit_text(0xC000_0135), "0xc0000135");
    assert_eq!(exit_text(1), "1");
}

#[test]
fn a_states_file_of_another_run_or_shape_is_not_read() {
    let dir = std::env::temp_dir().join(format!("peebify-warm-read-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("states.bin");
    let mut good = warm_states::header(40, 3).to_vec();
    good.extend([2, 3, 4]);
    std::fs::write(&path, &good).unwrap();
    assert_eq!(read_states(&path, Some(40), 3), Some(vec![2, 3, 4]));
    assert_eq!(read_states(&path, Some(41), 3), None, "another process");
    assert_eq!(read_states(&path, None, 3), None, "no process id");
    assert_eq!(read_states(&path, Some(40), 2), None, "another size");
    std::fs::write(&path, &good[..good.len() - 1]).unwrap();
    assert_eq!(read_states(&path, Some(40), 3), None, "truncated");
    let mut foreign = good.clone();
    foreign[0] = b'Z';
    std::fs::write(&path, &foreign).unwrap();
    assert_eq!(read_states(&path, Some(40), 3), None, "another magic");
    std::fs::write(&path, []).unwrap();
    assert_eq!(read_states(&path, Some(40), 0), None, "empty");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_compile_log_keeps_its_head_and_tail_says_what_it_left_out_and_masks_the_user_folder() {
    let home = std::env::var("USERPROFILE").unwrap();
    let mut log = WarmLog::default();
    log.push(&format!(r"first {}\AppData", home.trim_end_matches(['\\', '/'])));
    let line = "x".repeat(99);
    for _ in 0..4_000 {
        log.push(&line);
    }
    log.push("last");
    let text = log.text();
    let first = "first %USERPROFILE%\\AppData\n";
    assert!(text.starts_with(first), "{}", &text[..40]);
    assert!(text.ends_with(&format!("{line}\nlast\n")));
    assert!(text.len() <= LOG_CAP);
    assert!(log.head.len() <= LOG_CAP / 4 && log.head.len() > LOG_CAP / 4 - 100, "the first quarter");
    let gap = format!("[{} bytes left out]\n", log.left_out);
    assert!(text.contains(&gap));
    let written = first.len() + 4_000 * 100 + "last\n".len();
    assert_eq!(text.len() - gap.len() + log.left_out, written, "nothing is lost but what the gap line counts");
    let mut short = WarmLog::default();
    short.push("only");
    assert_eq!(short.text(), "only\n");
}

#[test]
fn every_run_is_below_normal_and_background_runs_idle() {
    assert_eq!(priority(true, false), "below", "a run before a launch is never normal");
    assert_eq!(priority(true, true), "below", "nor idle while a launch waits on it");
    assert_eq!(priority(false, true), "idle");
    assert_eq!(priority(false, false), "below");
    assert_eq!(priority_class("below"), BELOW_NORMAL_PRIORITY_CLASS, "set at spawn so the driver's threads inherit it");
    assert_eq!(priority_class("idle"), IDLE_PRIORITY_CLASS);
}

#[test]
fn the_compiler_reruns_on_the_system_runtime_only_for_the_agility_exit_code() {
    assert!(agility_failed(616, true, Some(AGILITY_FAILED_EXIT)), "asked for the game's runtime and it couldn't start");
    assert!(!agility_failed(0, true, Some(AGILITY_FAILED_EXIT)), "the system runtime never reports it");
    assert!(!agility_failed(616, false, Some(AGILITY_FAILED_EXIT)), "a done line means it did run");
    assert!(!agility_failed(616, true, Some(1)), "any other exit is an ordinary failure");
    assert!(!agility_failed(616, true, None));
}

#[test]
fn a_compiler_that_found_no_graphics_card_it_was_given_is_told_apart_by_its_exit_code() {
    assert!(adapter_missing(true, Some(ADAPTER_MISSING_EXIT)));
    assert!(!adapter_missing(false, Some(ADAPTER_MISSING_EXIT)), "a done line means it did run");
    assert!(!adapter_missing(true, Some(AGILITY_FAILED_EXIT)));
    assert!(!adapter_missing(true, Some(1)));
    assert!(!adapter_missing(true, None));
}
