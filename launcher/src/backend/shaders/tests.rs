// ------------ Shader Pre-compilation Tests ------------
// Held-back reasons and the missing card, stops, suspends and requeues, new drivers and switches turned on, the
// uninstall's folder, and what progress events, phases, time left and stalls say.

use crate::backend::shaders::outcome::Code;
use crate::backend::shaders::status::STATE_FILE;
use super::*;
use super::status::{PLAN_FILE, WARMED_FILE};

#[test]
fn the_queue_holds_compiles_while_the_followed_card_is_missing() {
    assert!(waits_for_card(true, Some(Kind::Compile)));
    assert!(!waits_for_card(true, Some(Kind::Scan)), "reading the game's files needs no card");
    assert!(!waits_for_card(false, Some(Kind::Compile)));
    assert!(waits_for_card(true, None));
}

#[test]
fn a_held_back_game_says_whether_it_is_turned_off_busy_or_waiting_for_its_card() {
    assert_eq!(blocked_by(false, true, true, Some(Kind::Compile)), Some(Wait::Disabled), "turned off is said first");
    assert_eq!(blocked_by(true, true, true, Some(Kind::Compile)), Some(Wait::Busy));
    assert_eq!(blocked_by(true, false, true, Some(Kind::Compile)), Some(Wait::NoCard));
    assert_eq!(blocked_by(true, false, true, Some(Kind::Scan)), None, "reading the game's files needs no card");
    assert_eq!(blocked_by(true, false, false, Some(Kind::Compile)), None);
}

#[test]
fn a_compiler_that_lost_its_graphics_card_runs_once_more_and_then_the_compile_fails() {
    let lost = Outcome::failed(Code::Device, ADAPTER_CHANGED);
    assert!(compile_again(&lost, false), "the card is looked for again and the compile runs once more");
    assert!(!compile_again(&lost, true), "a stopped compile isn't run again");
    assert!(!compile_again(&Outcome::failed(Code::CompilerCrashed, "the shader compiler closed partway"), false));
    assert!(!compile_again(&Outcome::Done, false));
}

#[test]
fn a_finished_job_says_how_far_its_compile_got_but_not_how_many_files_a_scan_read() {
    let compiling = Progress { phase: Phase::Compiling, done: 300, total: 900, ..Progress::default() };
    let ran = ran_of(Some(&Active { progress: compiling, source: Source::Manual, ..active() }), Kind::Compile, 2.0);
    assert_eq!((ran.done, ran.total, ran.source, ran.prelaunch, ran.secs), (300, 900, Source::Manual, false, 2.0));
    let scanning = Progress { phase: Phase::Scanning, done: 3, total: 9, ..Progress::default() };
    let scan = ran_of(Some(&Active { progress: scanning, kind: Kind::Scan, ..active() }), Kind::Scan, 1.0);
    assert_eq!((scan.done, scan.total, scan.kind), (0, 0, Kind::Scan));
    let launch = ran_of(Some(&Active { prelaunch: true, source: Source::Now, ..active() }), Kind::Compile, 1.0);
    assert!(launch.prelaunch);
}

#[test]
fn a_new_driver_is_noticed_only_when_a_known_one_is_replaced() {
    assert!(driver_changed(Some("10de:2684:0:1"), Some("10de:2684:0:2")));
    assert!(!driver_changed(Some("10de:2684:0:1"), Some("10de:2684:0:1")));
    assert!(!driver_changed(None, Some("10de:2684:0:1")), "the first look isn't a change");
    assert!(!driver_changed(Some("10de:2684:0:1"), None), "a card that wasn't found this time isn't one either");
}

#[test]
fn uninstalling_removes_the_whole_shader_folder_recording_and_shared_shaders_included() {
    let dir = std::env::temp_dir().join(format!("peebify-uninstall-{}", std::process::id()));
    let shared = [crate::backend::shaders::library::SHARED_FILE, "shared-index.bin", "shared.json"];
    std::fs::create_dir_all(dir.join("stage")).unwrap();
    for file in [RECORDING_FILE, WARMED_FILE, STATE_FILE, PLAN_FILE].into_iter().chain(shared) {
        std::fs::write(dir.join(file), b"x").unwrap();
    }
    remove_game_folder("uninstall-test", &dir).unwrap();
    assert!(!dir.exists());
}

fn switches(games: &[(&str, Background)]) -> Switches {
    Switches { master: true, games: games.iter().map(|(id, mode)| (id.to_string(), *mode)).collect() }
}

#[test]
fn a_game_turned_on_or_pre_compiling_turned_back_on_is_looked_at_for_a_scan_whatever_the_mode() {
    let one = switches(&[("bd2", Background::Off)]);
    let both = switches(&[("bd2", Background::Off), ("hsr", Background::Off)]);
    assert_eq!(newly_on(&one, &both), ["hsr"]);
    assert!(newly_on(&both, &both).is_empty());
    let master_off = Switches { master: false, ..both.clone() };
    assert_eq!(newly_on(&master_off, &both), ["bd2", "hsr"]);
    assert!(newly_on(&both, &master_off).is_empty());
}

#[test]
fn turning_pre_compiling_on_again_plans_the_games_it_turned_on() {
    let both = |mode| switches(&[("bd2", mode), ("hsr", mode)]);
    let (on, off, ask) = (both(Background::Idle), both(Background::Off), both(Background::Ask));
    assert!(switched_on(&on, &off).is_empty());
    assert_eq!(switched_on(&off, &on), ["bd2", "hsr"], "on, off and on again plans them again");
    assert!(switched_on(&on, &on).is_empty(), "nothing changed");
    let one_off = switches(&[("hsr", Background::Idle)]);
    assert_eq!(switched_on(&one_off, &on), ["bd2"], "only the game turned back on");
    assert!(switched_on(&on, &one_off).is_empty());
    assert_eq!(switched_on(&ask, &on), ["bd2", "hsr"], "from asking to compiling when idle");
    assert!(switched_on(&on, &ask).is_empty(), "from compiling when idle to asking prompts for nothing");
    assert_eq!(switched_on(&off, &ask), ["bd2", "hsr"], "from off to asking");
    assert!(switched_on(&on, &switches(&[])).is_empty());
    let own = switches(&[("bd2", Background::Idle), ("hsr", Background::Ask)]);
    assert_eq!(switched_on(&ask, &own), ["bd2"], "a game's own setting turned to when idle");
    assert!(switched_on(&own, &switches(&[("bd2", Background::Off), ("hsr", Background::Ask)])).is_empty());
}

fn active() -> Active {
    Active {
        game_id: "bd2".into(),
        kind: Kind::Compile,
        source: Source::Background,
        prelaunch: false,
        listed: true,
        cancel: Arc::new(AtomicBool::new(false)),
        stop_event: None,
        process: None,
        suspended: Suspended::default(),
        requeue: false,
        dropped: false,
        job: 1,
        held: None,
        progress: Progress::default(),
        visible: false,
        started_at: Instant::now(),
        last_emit: None,
        background_speed: false,
        expected: None,
        moved_at: Instant::now(),
        skipped: 0,
        overall: Overall::default(),
    }
}

#[test]
fn a_stop_that_removes_the_item_is_not_turned_into_a_requeue_by_a_later_one() {
    let mut dropping = active();
    dropping.ask_to_stop(false);
    dropping.ask_to_stop(true);
    assert!(!dropping.requeue && dropping.cancel.load(Ordering::Acquire));
    let mut waiting = active();
    waiting.ask_to_stop(true);
    assert!(waiting.requeue);
    waiting.ask_to_stop(false);
    assert!(!waiting.requeue, "a stop that removes the item wins");
    waiting.ask_to_stop(true);
    assert!(!waiting.requeue);
}

#[test]
fn every_stop_resumes_a_suspended_compiler_before_it_signals_the_stop() {
    let calls = std::cell::RefCell::new(Vec::new());
    let mut os = |handle: usize, suspend: bool| calls.borrow_mut().push(format!("{handle} suspend {suspend}"));
    let mut paused = Active { process: Some(7), stop_event: Some(3), ..active() };
    let by_person = Suspended { paused: true, ..Suspended::default() };
    assert!(paused.hold_with(by_person, &mut os));
    assert!(paused.hold_with(Suspended { yielded: true, ..by_person }, &mut os), "already suspended");
    paused.stop_with(true, &mut os, |handle| calls.borrow_mut().push(format!("{handle} stop")));
    assert_eq!(*calls.borrow(), ["7 suspend true", "7 suspend false", "3 stop"]);
    assert_eq!(paused.suspended, Suspended::default());
    assert!(paused.requeue && paused.cancel.load(Ordering::Acquire));

    calls.borrow_mut().clear();
    let mut unbound = active();
    assert!(!unbound.hold_with(by_person, &mut os), "no compiler to suspend yet");
    assert_eq!(unbound.suspended, Suspended::default());
    unbound.stop_with(false, &mut os, |_| calls.borrow_mut().push("stop".into()));
    assert!(calls.borrow().is_empty(), "nothing to resume and no stop signal yet");
}

#[test]
fn a_compile_held_for_disk_space_says_so_unless_the_person_paused_it() {
    let disk = Suspended { disk: true, ..Suspended::default() };
    assert!(disk.any());
    assert_eq!(disk.wait(), Some(Wait::Disk));
    assert_eq!(Suspended { yielded: true, ..disk }.wait(), Some(Wait::Disk), "the drive is what keeps it waiting");
    assert_eq!(Suspended { paused: true, ..disk }.wait(), Some(Wait::Paused));
    assert_eq!(Suspended { yielded: true, ..Suspended::default() }.wait(), Some(Wait::Paused));
    assert_eq!(Suspended::default().wait(), None);
}

#[test]
fn progress_events_say_which_kind_of_job_they_belong_to() {
    let progress = Progress { phase: Phase::Scanning, done: 3, total: 9, ..Progress::default() };
    let scan = progress_json(&Active { kind: Kind::Scan, progress, ..active() });
    assert_eq!((scan["kind"].as_str(), scan["phase"].as_str()), (Some("scan"), Some("scanning")));
    assert_eq!(scan["eta"], 0.0);
    assert_eq!(progress_json(&active())["kind"], "compile");
}

#[test]
fn a_compile_says_how_many_of_its_threads_take_items_and_a_scan_does_not() {
    let compiling =
        Progress { phase: Phase::Compiling, done: 3, total: 9, workers: 4, threads: 32, ..Progress::default() };
    let json = progress_json(&Active { progress: compiling.clone(), ..active() });
    assert_eq!((json["workers"].as_u64(), json["threads"].as_u64()), (Some(4), Some(32)));
    let scanning = Progress { phase: Phase::Scanning, ..compiling.clone() };
    assert!(progress_json(&Active { progress: scanning, ..active() }).get("workers").is_none());
    let unknown = Progress { workers: 0, threads: 0, ..compiling };
    assert!(progress_json(&Active { progress: unknown, ..active() }).get("threads").is_none());
}

#[test]
fn time_left_counts_a_compile_or_hand_over_and_uses_the_fallback_speed_only_for_a_compile() {
    let compiling = |done, total, rate| Progress { phase: Phase::Compiling, done, total, rate, ..Progress::default() };
    assert_eq!(compiling(100, 500, 0.0).left_secs(None), 0.0, "no measured speed and no fallback");
    assert_eq!(compiling(100, 500, 0.0).left_secs(Some(400.0)), 1.0);
    assert_eq!(compiling(100, 500, 200.0).left_secs(Some(400.0)), 2.0, "a measured speed wins");
    assert_eq!(compiling(100, 500, 200.0).left_secs(None), 2.0);
    assert_eq!(compiling(500, 500, 200.0).left_secs(Some(400.0)), 0.0);
    let scanning = Progress { phase: Phase::Scanning, done: 1, total: 9, rate: 50.0, ..Progress::default() };
    assert_eq!(scanning.left_secs(Some(400.0)), 0.0);
    let handing = |rate| Progress { phase: Phase::Handing, done: 100, total: 500, rate, ..Progress::default() };
    assert_eq!(handing(40.0).left_secs(None), 10.0, "megabytes left at the hand-over's speed");
    assert_eq!(handing(0.0).left_secs(Some(400.0)), 0.0, "a compile's speed is no hand-over's");
    assert_eq!(shown_rate(&handing(40.0)), 0.0, "the page reads a rate as pipelines");
}

#[test]
fn a_compile_that_has_not_moved_for_a_minute_while_running_has_stalled() {
    let minute = Duration::from_secs(60);
    assert_eq!(stalled(Phase::Compiling, false, minute - Duration::from_secs(1)), None, "59 seconds");
    assert_eq!(stalled(Phase::Compiling, false, minute), Some(60));
    assert_eq!(stalled(Phase::Compiling, true, minute * 5), None, "a paused compile hasn't stalled");
    assert_eq!(stalled(Phase::Finishing, false, minute * 5), None, "the driver saves its cache");
    assert_eq!(stalled(Phase::Scanning, false, minute * 5), None);
    let compiling = Progress { phase: Phase::Compiling, done: 3, total: 9, refused: 2, ..Progress::default() };
    let still = Active { progress: compiling, moved_at: Instant::now() - minute * 2, ..active() };
    let json = progress_json(&still);
    assert_eq!((json["stalledSecs"].as_u64(), json["refused"].as_u64()), (Some(120), Some(2)));
    assert!(progress_json(&Active { moved_at: Instant::now(), ..still }).get("stalledSecs").is_none());
}

#[test]
fn only_a_launch_shows_the_finishing_phase() {
    let finishing = Progress { phase: Phase::Finishing, done: 9, total: 9, ..Progress::default() };
    let queued = progress_json(&Active { progress: finishing.clone(), ..active() });
    assert_eq!(queued["phase"], "compiling");
    let launch = progress_json(&Active { progress: finishing, prelaunch: true, ..active() });
    assert_eq!((launch["phase"].as_str(), launch["eta"].as_f64()), (Some("finishing"), Some(0.0)));
    assert_eq!(finishing_json("bd2")["phase"], launch["phase"], "a launch waiting on a leftover compiler reads the same");
}

#[test]
fn a_background_compile_runs_slow_until_it_has_printed_done() {
    let preparing = active();
    assert!(preparing.slow(), "still preparing");
    let compiling = Progress { phase: Phase::Compiling, done: 1, total: 9, rate: 1.0, ..Progress::default() };
    assert!(Active { progress: compiling.clone(), background_speed: true, ..active() }.slow());
    assert!(!Active { progress: compiling.clone(), ..active() }.slow(), "already at full speed");
    assert!(!Active { progress: compiling.clone(), background_speed: true, prelaunch: true, ..active() }.slow());
    assert!(!Active { kind: Kind::Scan, ..active() }.slow());
    let finishing = Progress { phase: Phase::Finishing, ..compiling };
    assert!(!Active { progress: finishing, background_speed: true, ..active() }.slow());
    let stopping = active();
    stopping.cancel.store(true, Ordering::Release);
    assert!(!stopping.slow());
}
