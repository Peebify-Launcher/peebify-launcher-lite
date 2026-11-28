// ------------ Shader Compile Crashes Tests ------------
// Suspects blamed and run alone, giving up, running out of memory and starved pipelines, the order of a run
// started again, and crashed.bin across driver updates.

use crate::backend::shaders::gpu;
use crate::backend::shaders::status::{save_keys, Counts, CRASHED_FILE};
use super::*;
use super::Ended::{Crashed, Hang, Removed};

const CREATED: u8 = State::Created as u8;
const REFUSED: u8 = State::Refused as u8;
const RUNNING: u8 = State::Running as u8;
const WAITING: u8 = State::Waiting as u8;
const SUSPECT: u8 = State::Suspect as u8;
const LEFT: u8 = State::Left as u8;
const HUNG: u8 = State::Hung as u8;
const UNBUILT: u8 = State::Unbuildable as u8;
const STARVED: u8 = State::Starved as u8;

fn relaunch(culprit: Option<Culprit>, order: &[usize], isolate: usize) -> Next {
    Next::Relaunch { culprit, order: order.to_vec(), isolate, stuck: Vec::new() }
}

fn set(keys: &[u8]) -> HashSet<Key> {
    keys.iter().map(|b| [*b; 20]).collect()
}

fn keys(from: u8, count: u8) -> Vec<Key> {
    (from..from + count).map(|b| [b; 20]).collect()
}

#[test]
fn a_removed_device_with_one_suspect_blames_it_at_once() {
    let mut tries = Tries::default();
    let states = [CREATED, SUSPECT, LEFT, CREATED, LEFT];
    assert_eq!(next_run(&states, Removed, 0, &mut tries), relaunch(Some(Culprit::Crashes(1)), &[2, 4], 0));
    let isolated = [SUSPECT, CREATED, SUSPECT, LEFT];
    assert_eq!(
        next_run(&isolated, Removed, 1, &mut tries),
        relaunch(Some(Culprit::Crashes(0)), &[2, 3], 1),
        "the item compiled alone when the device went"
    );
    assert_eq!((tries.runs, tries.fruitless), (2, 0));
}

#[test]
fn a_compiler_that_closed_on_an_item_compiled_alone_skips_it_for_this_compile_only() {
    let mut tries = Tries::default();
    let states = [RUNNING, WAITING, WAITING];
    assert_eq!(next_run(&states, Crashed, 1, &mut tries), relaunch(Some(Culprit::Skip(0)), &[1, 2], 0));
    assert_eq!(
        next_run(&[CREATED, RUNNING, WAITING], Crashed, 0, &mut tries),
        relaunch(None, &[1, 2], 1),
        "an item that wasn't alone is isolated before it is blamed"
    );
    assert_eq!(tries.fruitless, 1);
}

#[test]
fn several_suspects_run_first_and_one_at_a_time_next() {
    let mut tries = Tries::default();
    let states = [CREATED, RUNNING, WAITING, RUNNING, REFUSED, RUNNING, WAITING];
    assert_eq!(next_run(&states, Crashed, 0, &mut tries), relaunch(None, &[1, 3, 5, 2, 6], 3));
    let removed = [SUSPECT, SUSPECT, LEFT];
    assert_eq!(next_run(&removed, Removed, 0, &mut tries), relaunch(None, &[0, 1, 2], 2));
    let hang = [CREATED, HUNG, LEFT, LEFT];
    assert_eq!(next_run(&hang, Hang, 0, &mut tries), relaunch(None, &[1, 2, 3], 1), "a hung item is tried alone");
    assert_eq!(tries.fruitless, 0, "a hang found something new");
    let alone = [HUNG, CREATED, LEFT];
    let stuck = Next::Relaunch { culprit: None, order: vec![2], isolate: 0, stuck: vec![0] };
    assert_eq!(next_run(&alone, Hang, 1, &mut tries), stuck, "one that hung alone is handed back");
}

#[test]
fn a_job_gives_up_after_twenty_fruitless_runs_twice_its_items_or_a_crash_storm() {
    let mut tries = Tries::default();
    tries.for_total(1000);
    let nothing = [CREATED, RUNNING, RUNNING, WAITING];
    for _ in 0..MAX_FRUITLESS - 1 {
        assert!(matches!(next_run(&nothing, Crashed, 0, &mut tries), Next::Relaunch { culprit: None, .. }));
    }
    assert_eq!(next_run(&nothing, Crashed, 0, &mut tries), Next::GiveUp(GiveUp::Fruitless));

    let mut tries = Tries::default();
    tries.for_total(10);
    let blamed = [SUSPECT, CREATED, WAITING];
    for _ in 0..10 * 2 + RUN_SLACK {
        assert!(matches!(next_run(&blamed, Removed, 0, &mut tries), Next::Relaunch { culprit: Some(_), .. }));
    }
    assert_eq!(next_run(&blamed, Removed, 0, &mut tries), Next::GiveUp(GiveUp::Runs), "past twice its items + 20");

    let mut storm = Tries { total: 1_000_000, crashed: STORM_CRASHES - 1, passed: 3000, ..Tries::default() };
    assert_eq!(next_run(&[SUSPECT, WAITING], Removed, 0, &mut storm), Next::GiveUp(GiveUp::Storm));
    let mut calm = Tries { total: 1_000_000, crashed: STORM_CRASHES - 1, passed: 10_000, ..Tries::default() };
    assert!(matches!(next_run(&[SUSPECT, WAITING], Removed, 0, &mut calm), Next::Relaunch { .. }), "a small share");

    let hung = gave_up(Hang, 3, GiveUp::Fruitless);
    assert_eq!(hung.detail, format!("the graphics driver kept hanging, so the compile stopped; {AGAIN}"));
    assert_eq!(hung.code, Code::DriverHung);
    assert!(gave_up(Removed, 0, GiveUp::Runs).detail.ends_with("no single pipeline could be blamed"));
    assert!(gave_up(Crashed, 1, GiveUp::Runs).detail.starts_with("1 pipeline that crashes"));
    let four = gave_up(Removed, 4, GiveUp::Runs);
    assert!(four.detail.starts_with("4 pipelines that crash") && four.detail.ends_with(AGAIN));
    assert_eq!(four.code, Code::DriverCrashed);
    assert!(gave_up(Removed, 1200, GiveUp::Storm).detail.starts_with("the graphics driver crashed on 1200"));
}

fn run_of(parts: &[(u8, usize)]) -> Vec<u8> {
    parts.iter().flat_map(|(state, count)| std::iter::repeat_n(*state, *count)).collect()
}

#[test]
fn a_compiler_that_outgrew_its_memory_goes_on_with_what_is_left_however_often_while_it_gets_further() {
    let mut tries = Tries::default();
    assert_eq!(tries.eased(16), 16);
    let states = [CREATED, RUNNING, REFUSED, WAITING, HUNG, LEFT];
    for _ in 0..MAX_FRESH_STARTS * 4 {
        assert_eq!(fresh_run(&states, 0, &mut tries), relaunch(None, &[1, 3, 5], 0), "nothing finished runs again");
    }
    assert_eq!((tries.runs, tries.stuck, tries.eased(16)), (0, 0, 16), "a fresh start is no try, nor slower");
    let lost = [CREATED, SUSPECT, WAITING];
    assert_eq!(fresh_run(&lost, 0, &mut tries), relaunch(None, &[1, 2], 0), "one in flight as the device went too");
    let big = run_of(&[(CREATED, FRESH_PROGRESS), (RUNNING, 2), (LEFT, 9_000)]);
    let Next::Relaunch { order, isolate, .. } = fresh_run(&big, 0, &mut tries) else {
        panic!("a run that finished 1,000 items goes on");
    };
    assert_eq!((order.len(), order[0], isolate), (9_002, FRESH_PROGRESS, 0), "in its order, nothing alone");
}

#[test]
fn a_run_that_got_little_done_before_its_memory_ran_out_takes_the_items_in_flight_alone_and_halves_its_threads() {
    let mut tries = Tries::default();
    let slow = run_of(&[(CREATED, 3), (RUNNING, 2), (LEFT, 40)]);
    let first: Vec<usize> = (3..45).collect();
    for threads in [16, 8, 4, 2, 1, 1] {
        assert_eq!(tries.eased(16), threads);
        assert_eq!(fresh_run(&slow, 0, &mut tries), relaunch(None, &first, 2), "the two in flight go first, alone");
    }
    assert_eq!(tries.stuck, 0, "it finished something every time, so nothing counts toward giving up");
    assert_eq!(tries.eased(16), 1);
    assert_eq!(tries.eased(1), 1, "never more than the job was given");
    let through = run_of(&[(CREATED, 12), (RUNNING, 1), (LEFT, 30)]);
    assert_eq!(fresh_run(&through, 0, &mut tries), relaunch(None, &(12..43).collect::<Vec<_>>(), 0));
    assert_eq!((tries.eased(16), tries.fewer()), (16, 0), "past the heavy stretch it has all its threads again");
}

#[test]
fn only_runs_that_finished_nothing_count_toward_giving_up_and_an_item_stuck_alone_is_skipped() {
    let mut tries = Tries::default();
    tries.eased(16);
    let crowd = [RUNNING, RUNNING, LEFT, LEFT];
    assert_eq!(fresh_run(&crowd, 0, &mut tries), relaunch(None, &[0, 1, 2, 3], 2), "nobody to blame beside others");
    assert_eq!((tries.stuck, tries.eased(16)), (1, 8));
    let alone = [RUNNING, LEFT, LEFT, LEFT];
    assert_eq!(fresh_run(&alone, 2, &mut tries), relaunch(Some(Culprit::Memory(0)), &[1, 2, 3], 0));
    assert_eq!(tries.stuck, 2);
    let some = [CREATED, RUNNING, LEFT, LEFT, LEFT, LEFT];
    assert_eq!(fresh_run(&some, 0, &mut tries), relaunch(None, &[1, 2, 3, 4, 5], 1));
    assert_eq!(tries.stuck, 0, "getting anywhere starts the count again");
    assert_eq!(tries.eased(16), 4);
    assert_eq!(tries.eased(1), 1);
    let one_thread = fresh_run(&[RUNNING, LEFT], 0, &mut tries);
    assert_eq!(one_thread, relaunch(Some(Culprit::Memory(0)), &[1], 0), "alone on the only thread");
    for _ in 1..MAX_FRESH_STARTS {
        assert!(matches!(fresh_run(&crowd, 0, &mut tries), Next::Relaunch { culprit: None, .. }));
    }
    assert_eq!(fresh_run(&crowd, 0, &mut tries), Next::GiveUp(GiveUp::Memory), "nine in a row got nowhere");
    let gone = gave_up(Ended::Memory, 0, GiveUp::Memory);
    assert_eq!(gone.code, Code::CompilerCrashed);
    assert!(gone.detail.starts_with("the compiler kept outgrowing") && gone.detail.ends_with(AGAIN));
    assert!(Culprit::Memory(0).note(&[7; 20]).ends_with("tried again next time"));
}

#[test]
fn a_starved_pipeline_is_tried_again_alone_and_one_starved_alone_is_left_for_the_next_compile() {
    let mut tries = Tries::default();
    tries.eased(16);
    let states = [STARVED, CREATED, STARVED, RUNNING, WAITING, CREATED, CREATED];
    assert_eq!(fresh_run(&states, 1, &mut tries), relaunch(None, &[2, 3, 4], 1), "the one starved beside others");
    assert_eq!(tries.eased(16), 16, "a run that got through enough keeps its threads");
    assert_eq!(starved(&states, Ended::Memory, 1), 1, "the one that was alone is given up for this compile");
    assert_eq!(starved(&states, Ended::Complete, 0), 2, "a run that ended otherwise doesn't try them again");
    assert_eq!(starved(&states, Crashed, 0), 2);
    assert_eq!(starved(&states, Ended::Stopped, 0), 0, "a stopped compile counts nothing as skipped");
    let crashed = next_run(&states, Crashed, 0, &mut tries);
    assert_eq!(crashed, relaunch(None, &[3, 4], 1), "a run after a crash leaves them out");
}

#[test]
fn a_run_started_again_names_the_first_packs_items_in_its_order_file_and_keeps_their_keys() {
    let (packed, written): Leg = ((0..5).collect(), keys(0, 5));
    let (second, second_keys) = reordered(&packed, &written, &[3, 1, 4]);
    assert_eq!((&second, &second_keys), (&vec![3, 1, 4], &vec![[3; 20], [1; 20], [4; 20]]));
    let (third, third_keys) = reordered(&second, &second_keys, &[2, 0, 9]);
    assert_eq!((&third, &third_keys), (&vec![4, 3], &vec![[4; 20], [3; 20]]), "its indices are the first pack's");
    assert_eq!(warm_states::order_of(&warm_states::encode_order(&third), 5), Some(third), "what the helper reads");
}

#[test]
fn a_slow_pipeline_doubles_the_hang_limit_up_to_five_minutes_then_is_skipped() {
    let written = keys(0, 3);
    let mut slow = Slow::default();
    assert_eq!(slow.ms, HUNG_MS);
    assert_eq!(slow.settle(&written, &[HUNG, CREATED, CREATED], &[]), (vec![], vec![]), "hung beside others");
    assert_eq!(slow.ms, HUNG_MS, "the limit stays until it hangs or finishes alone");
    assert_eq!(slow.settle(&written, &[CREATED, CREATED, CREATED], &[]), (vec![], vec![]));
    assert_eq!(slow.ms, HUNG_MS * 2, "it finished alone, so the limit was too short");
    assert_eq!(slow.settle(&written, &[HUNG, LEFT, LEFT], &[0]), (vec![0], vec![]));
    assert_eq!(slow.ms, 240_000);
    assert_eq!(slow.settle(&written, &[HUNG, LEFT, LEFT], &[0]), (vec![0], vec![]));
    assert_eq!(slow.ms, MAX_HUNG_MS);
    assert_eq!(slow.settle(&written, &[HUNG, LEFT, LEFT], &[0]), (vec![], vec![[0; 20]]), "hung alone at 300s");
    assert_eq!(slow.ms, MAX_HUNG_MS);
}

fn ended(ended: Ended, states: &[u8]) -> WarmEnd {
    WarmEnd {
        reported: Counts::default(),
        seconds: 0.0,
        ended,
        error: None,
        flushing: false,
        noflush: false,
        states: Some(states.to_vec()),
        top: Vec::new(),
        first: Vec::new(),
        keys: BTreeSet::new(),
        durable: usize::MAX,
    }
}

#[test]
fn a_stop_after_every_item_compiled_ends_complete_and_only_hung_items_left_make_it_stopped() {
    let after = |end: &mut WarmEnd, cancel: bool| {
        let (mut learned, mut tries, mut slow) = (BTreeSet::new(), Tries::default(), Slow::default());
        after_run(end, &AtomicBool::new(cancel), &mut learned, 0, &mut tries, &mut slow, &keys(0, 3))
    };
    let mut done = ended(Ended::Complete, &[CREATED, REFUSED, CREATED]);
    assert!(after(&mut done, true).next.is_none());
    assert_eq!(done.ended, Ended::Complete, "nothing was left to stop");
    let mut hung = ended(Ended::Complete, &[CREATED, HUNG, CREATED]);
    assert!(after(&mut hung, true).next.is_none());
    assert_eq!(hung.ended, Ended::Stopped, "the hung item isn't run again after a stop");
    let mut going = ended(Ended::Complete, &[CREATED, HUNG, CREATED]);
    assert!(matches!(after(&mut going, false).next, Some(Next::Relaunch { .. })), "tried alone without a stop");
    assert_eq!(going.ended, Ended::Complete);
}

#[test]
fn three_device_losses_in_a_minute_hold_the_next_run() {
    assert_eq!(reset_pause(&[], 0), None);
    assert_eq!(reset_pause(&[1_000, 2_000], 3_000), None);
    assert_eq!(reset_pause(&[1_000, 2_000, 3_000], 3_000), Some(58_000));
    assert_eq!(reset_pause(&[0, 30_000, 50_000, 55_000], 60_000), Some(30_000), "the three most recent count");
    assert_eq!(reset_pause(&[1_000, 2_000, 3_000], 70_000), None, "older than a minute");
}

#[test]
fn crashed_pipelines_belong_to_one_target_and_a_new_driver_probes_them() {
    let dir = std::env::temp_dir().join(format!("peebify-crashed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(CRASHED_FILE);
    let nvidia = gpu::caps(gpu::Vendor::Nvidia);
    save_keys(&path, "d|Game.exe|dx12", &set(&[4, 5])).unwrap();
    let same = Crashes { skip: set(&[4, 5]), probe: HashSet::new() };
    assert_eq!(crashed_for(&path, "d|Game.exe|dx12", nvidia), same);
    assert_eq!(crashed_for(&path, "d|game.exe|dx12", nvidia), same, "NVIDIA ignores the exe name's case");
    let probing = Crashes { skip: HashSet::new(), probe: set(&[4, 5]) };
    assert_eq!(crashed_for(&path, "new|Game.exe|dx12", nvidia), probing, "a new driver probes them");
    assert_eq!(crashed_for(&path, "new|Game.exe|dx12", nvidia), probing, "saved under the new driver");
    assert_eq!(crashed_for(&path, "d|Game.exe|dx11", nvidia), Crashes::default(), "another API starts afresh");
    assert!(!path.exists(), "and the old list is gone");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_driver_update_turns_both_lists_into_the_probe_and_anything_else_forgets_them() {
    let nvidia = gpu::caps(gpu::Vendor::Nvidia);
    let saved = |skip: &[u8], probe: &[u8]| {
        Some(("a|Game.exe|dx12".to_string(), Crashes { skip: set(skip), probe: set(probe) }))
    };
    let (kept, how) = carried(saved(&[1], &[2]), "a|Game.exe|dx12", nvidia);
    assert_eq!((kept, how), (Crashes { skip: set(&[1]), probe: set(&[2]) }, Kept::As));
    let (moved, how) = carried(saved(&[1], &[2]), "b|Game.exe|dx12", nvidia);
    assert_eq!((moved, how), (Crashes { skip: HashSet::new(), probe: set(&[1, 2]) }, Kept::Rewrite));
    assert_eq!(carried(saved(&[], &[]), "b|Game.exe|dx12", nvidia).1, Kept::Remove, "nothing to probe");
    assert_eq!(carried(saved(&[1], &[]), "a|Other.exe|dx12", nvidia), (Crashes::default(), Kept::Remove));
    let ags = carried(saved(&[1], &[]), "b|Game.exe|dx12|ags=App", nvidia);
    assert_eq!(ags, (Crashes::default(), Kept::Remove), "another AGS app is another target");
    assert_eq!(carried(None, "a|Game.exe|dx12", nvidia), (Crashes::default(), Kept::As));
}

#[test]
fn probes_go_first_and_only_the_ones_written_at_the_front_are_isolated() {
    let all = keys(0, 5);
    assert_eq!(probe_order(&all, &set(&[3, 1])), vec![1, 3, 0, 2, 4]);
    assert_eq!(probe_order(&all, &HashSet::new()), vec![0, 1, 2, 3, 4]);
    let written = [[1; 20], [3; 20], [0; 20], [2; 20]];
    assert_eq!(leading(&written, &set(&[3, 1])), 2);
    assert_eq!(leading(&written, &set(&[3, 1, 9])), 2, "a probe the pack left out isn't waited for");
    assert_eq!(leading(&written, &HashSet::new()), 0);
}

#[test]
fn a_probe_that_crashes_is_skipped_or_fails_alone_fails_them_all() {
    let (probe, written) = (set(&[0, 1]), keys(0, 4));
    let fine = [CREATED, CREATED, CREATED, WAITING];
    assert!(!probe_failed(&probe, &written, Some(&fine), None));
    assert!(probe_failed(&probe, &written, Some(&[CREATED, SUSPECT, LEFT, LEFT]), Some(Culprit::Crashes(1))));
    assert!(probe_failed(&probe, &written, Some(&[RUNNING, WAITING, WAITING, WAITING]), Some(Culprit::Skip(0))));
    assert!(probe_failed(&probe, &written, Some(&[REFUSED, CREATED, CREATED, CREATED]), None), "refused alone");
    assert!(probe_failed(&probe, &written, Some(&[CREATED, HUNG, CREATED, CREATED]), None), "hung alone");
    assert!(!probe_failed(&probe, &written, Some(&[UNBUILT, CREATED, CREATED, CREATED]), None), "not the driver");
    let others = [CREATED, CREATED, REFUSED, CREATED];
    assert!(!probe_failed(&probe, &written, Some(&others), Some(Culprit::Crashes(3))));
    assert!(!probe_failed(&HashSet::new(), &written, Some(&[SUSPECT]), Some(Culprit::Crashes(0))));
}

#[test]
fn a_failed_probe_skips_every_probe_key_and_a_complete_compile_drops_the_rest() {
    let mut crashes = Crashes { skip: set(&[9]), probe: set(&[1, 2, 3]) };
    assert_eq!(crashes.settle_probe(false, false), Probed::Going, "a stopped or crashed compile probes again");
    assert_eq!(crashes.settle_probe(true, false), Probed::Failed(set(&[1, 2, 3])));
    assert_eq!(crashes, Crashes { skip: set(&[1, 2, 3, 9]), probe: HashSet::new() });
    assert_eq!(crashes.settle_probe(true, true), Probed::Going, "probing has stopped");
    let mut passed = Crashes { skip: HashSet::new(), probe: set(&[1, 2]) };
    assert_eq!(passed.settle_probe(false, true), Probed::Passed(2));
    assert_eq!(passed, Crashes::default());
    assert!(crashes.contains(&[1; 20]) && !passed.contains(&[1; 20]));
}

#[test]
fn the_run_after_a_failed_probe_leaves_the_other_probes_out() {
    let written = keys(0, 6);
    let (order, suspects) = without_probed(vec![4, 1, 2, 5, 3], 2, &written, &set(&[1, 2]));
    assert_eq!((order, suspects), (vec![4, 5, 3], 1));
    assert_eq!(without_probed(vec![0, 9], 0, &written, &set(&[1])), (vec![0, 9], 0), "an index past the end stays");
}

#[test]
fn crashed_bin_keeps_its_probe_in_a_second_section_only_while_there_is_one() {
    let dir = std::env::temp_dir().join(format!("peebify-probe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(CRASHED_FILE);
    let nvidia = gpu::caps(gpu::Vendor::Nvidia);
    let both = Crashes { skip: set(&[1]), probe: set(&[2]) };
    both.save(&path, "d|Game.exe|dx12").unwrap();
    assert_eq!(crashed_for(&path, "d|Game.exe|dx12", nvidia), both);
    let first = crate::backend::shaders::status::load_crashed(&path).unwrap();
    assert_eq!(first.keys, set(&[1]), "readers of the skip list see only the skip list");
    Crashes { skip: set(&[1]), probe: HashSet::new() }.save(&path, "d|Game.exe|dx12").unwrap();
    assert_eq!(crashed_for(&path, "d|Game.exe|dx12", nvidia).probe, HashSet::new());
    let _ = std::fs::remove_dir_all(&dir);
}
