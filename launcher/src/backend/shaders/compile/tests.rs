// ------------ Shader Compile Jobs Tests ------------
// Scans saved with their fingerprint, budgets and launch cards, the tally of what became of every item from the
// states file, refusals and failed legs, and compiles run again past a crash.

use std::collections::HashMap;
use peebify_helpers::shaders::warm_states::{Reason, State};
use super::*;
use super::Ended::{Complete, Crashed, Failed, Hang, Killed, Removed, Stopped};
use super::super::crashes::next_run;
use super::legs::{failure_code, failure_reason, leg_end};
use super::super::warm::Tally;

fn report(files: usize, with_shaders: usize, objects: usize, containers: usize, unreadable: usize) -> ScanReport {
    ScanReport { files, with_shaders, objects, containers, unreadable, ..ScanReport::default() }
}

#[test]
fn a_scan_reports_and_saves_the_same_shader_count_with_the_games_fingerprint() {
    use super::super::status::needs_scan;
    let found = report(10, 2, 56, 759, 3);
    let record = scan_record(&found, "a|b".into());
    assert_eq!(
        (record.files, record.files_with_shaders, record.groups, record.blobs, record.unreadable),
        (10, 2, 56, 759, 3)
    );
    assert_eq!(record.fingerprint, "a|b");
    let counts = scan_counts(&found);
    assert_eq!(counts, ScanCounts { files: 10, with_shaders: 2, blobs: 759, unreadable: 3 });
    assert_eq!(counts.blobs, record.blobs, "the finished list and the details count the same shaders");
    assert_eq!(scan_counts(&report(3400, 0, 0, 0, 3000)).blobs, 0);
    let scanned = |r: &ScanReport| GameState { scan: Some(scan_record(r, "a|b".into())), ..GameState::default() };
    assert!(!needs_scan(&scanned(&found), "a|b"));
    let failed = ScanReport { failed: 1, ..found };
    assert!(needs_scan(&scanned(&failed), "a|b"), "a file that failed to read is read by the next scan");
}

#[test]
fn background_scans_and_compiles_plan_on_the_background_budget_and_a_launch_learns_briefly() {
    let go = AtomicBool::new(false);
    let ram = peebify_helpers::shaders::physical_memory().map_or(0, |(total, _)| total);
    let limit = (ram / 4).clamp(2 << 30, 8 << 30);
    let mut background = plan_budget(true, &go);
    assert!(background.charge(limit).is_ok() && background.charge(1).is_err());
    let mut launch = plan_budget(false, &go);
    assert!(launch.charge(limit + 1).is_ok(), "a launch has the larger foreground share");
    assert_eq!((launch.learn, background.learn), (LEARN_BEFORE_LAUNCH, PlanBudget::new(&go).learn));
}

#[test]
fn the_pill_only_shows_for_a_compile_that_takes_a_noticeable_time() {
    assert!(!worth_showing(0, 400.0));
    assert!(!worth_showing(300, 400.0));
    assert!(worth_showing(600, 400.0));
    assert!(worth_showing(12_326, 400.0));
    assert!(worth_showing(2, 0.0));
}

#[test]
fn a_launch_card_shows_after_a_second_and_a_half_or_for_a_long_plan_and_is_never_hidden_again() {
    assert!(!shown(false, 0.4, false), "a quick check stays hidden");
    assert!(!shown(false, SHOW_AFTER_SECS - 0.01, false));
    assert!(shown(false, SHOW_AFTER_SECS, false), "a long check before the plan shows its card");
    assert!(shown(false, 0.2, true), "a long plan shows at once");
    assert!(shown(true, 0.2, false), "a card once shown stays, however small the plan");
}

const CREATED: u8 = State::Created as u8;
const REFUSED: u8 = State::Refused as u8;
const UNBUILT: u8 = State::Unbuildable as u8;
const RUNNING: u8 = State::Running as u8;
const WAITING: u8 = State::Waiting as u8;

fn counts(created: usize, refused: usize, unbuilt: usize) -> Counts {
    Counts { items: created + refused + unbuilt, created, refused, unbuilt, ..Counts::default() }
}

fn states(parts: &[(u8, usize)]) -> Vec<u8> {
    parts.iter().flat_map(|(state, count)| std::iter::repeat_n(*state, *count)).collect()
}

fn end(states: Vec<u8>, ended: Ended) -> WarmEnd {
    WarmEnd {
        reported: Counts::default(),
        seconds: 10.0,
        ended,
        error: None,
        flushing: false,
        noflush: false,
        states: Some(states),
        top: Vec::new(),
        first: Vec::new(),
        keys: BTreeSet::new(),
        durable: usize::MAX,
    }
}

fn keys(from: u8, count: u8) -> Vec<Key> {
    (from..from + count).map(|b| [b; 20]).collect()
}

fn tally(reason: Reason, count: usize) -> Tally {
    Tally { reason, hr: 0x8007_0057, count }
}

#[test]
fn a_leg_fails_only_when_it_created_nothing_and_nothing_was_created_before() {
    assert_eq!(leg_end(0, &counts(0, 120, 0), Complete), LegEnd::Refused, "all refused on a first leg");
    assert_eq!(leg_end(0, &counts(0, 0, 120), Complete), LegEnd::Refused, "nothing Peebify could build");
    assert_eq!(leg_end(0, &counts(0, 70, 50), Complete), LegEnd::Refused);
    assert_eq!(leg_end(40, &counts(0, 120, 0), Complete), LegEnd::Done, "earlier legs created pipelines");
    assert_eq!(leg_end(0, &counts(90, 30, 0), Complete), LegEnd::Done, "partial refusals");
    assert_eq!(leg_end(0, &Counts::default(), Complete), LegEnd::Done);
    assert_eq!(leg_end(0, &counts(0, 120, 0), Stopped), LegEnd::Stopped);
    assert_eq!(leg_end(0, &counts(0, 120, 0), Crashed), LegEnd::Crashed);
    assert_eq!(leg_end(9, &counts(5, 0, 0), Removed), LegEnd::Crashed);
    assert_eq!(leg_end(9, &counts(5, 0, 0), Hang), LegEnd::Crashed);
    assert_eq!(leg_end(0, &counts(0, 120, 0), Killed), LegEnd::Killed);
    assert_eq!(leg_end(0, &counts(5, 0, 0), Failed), LegEnd::Failed);
    let plain = end(Vec::new(), Complete);
    let none = Counts::default();
    let failure = |code, detail: &str| Failure::new(code, detail);
    assert!(matches!(LegEnd::Killed.outcome(&plain, &none), Outcome::Stopped), "a stop that needed a kill is a stop");
    let crashed = failure(Code::CompilerCrashed, CRASHED);
    assert!(matches!(LegEnd::Crashed.outcome(&plain, &none), Outcome::Failed(f) if f == crashed));
    let boom = failure(Code::CompilerCrashed, "the shader compiler failed: boom");
    let said = WarmEnd { error: Some(boom.clone()), ..end(Vec::new(), Failed) };
    assert!(matches!(LegEnd::Failed.outcome(&said, &none), Outcome::Failed(f) if f == boom));
    assert!(matches!(LegEnd::Done.outcome(&plain, &none), Outcome::Done));
    assert!(matches!(LegEnd::Stopped.outcome(&plain, &none), Outcome::Stopped));
}

#[test]
fn a_compile_that_created_nothing_says_what_most_of_its_items_failed_for() {
    let pipeline = [tally(Reason::Pipeline, 120)];
    let root = [tally(Reason::RootSignature, 100), tally(Reason::Pipeline, 20)];
    assert_eq!(failure_reason(&counts(0, 120, 0), &pipeline), "the driver refused all 120 pipelines");
    assert_eq!(failure_reason(&counts(0, 120, 0), &[]), "the driver refused all 120 pipelines");
    assert_eq!(failure_reason(&counts(0, 120, 0), &root), "the driver refused the root signature of all 120 pipelines");
    let link = [tally(Reason::Link, 80)];
    assert_eq!(failure_reason(&counts(0, 0, 80), &link), "Peebify can't build any of the 80 pipelines yet");
    let mixed = failure_reason(&counts(0, 70, 50), &pipeline);
    assert_eq!(mixed, "all 120 pipelines failed, most were refused by the driver");
    let mixed = failure_reason(&counts(0, 20, 50), &root);
    assert_eq!(mixed, "all 70 pipelines failed, most can't be built by Peebify yet");
    let hung = Counts { hung: 9, refused: 2, items: 11, ..Counts::default() };
    assert_eq!(failure_reason(&hung, &[]), "all 11 pipelines failed, most hung the graphics driver");
    let outcome = LegEnd::Refused.outcome(&WarmEnd { top: root.to_vec(), ..end(Vec::new(), Complete) }, &counts(0, 120, 0));
    assert!(matches!(outcome, Outcome::Failed(f) if f.code == Code::DriverRejectedAll && f.detail.contains("root signature of all 120")));
    assert_eq!(failure_code(&counts(0, 120, 0)), Code::DriverRejectedAll);
    assert_eq!(failure_code(&counts(0, 0, 80)), Code::CantBuildAll);
    assert_eq!(failure_code(&counts(0, 70, 50)), Code::DriverRejectedAll, "most were refused");
    assert_eq!(failure_code(&counts(0, 20, 50)), Code::CantBuildAll);
    assert_eq!(failure_code(&hung), Code::Other, "most hung the driver");
}

#[test]
fn the_states_file_sorts_each_item_into_compiled_failed_or_still_to_do() {
    let written = keys(0, 8);
    let all = [CREATED, REFUSED, UNBUILT, State::Hung as u8, RUNNING, WAITING, State::Left as u8, State::Suspect as u8];
    let sorted = sort_leg(&written, &end(all.to_vec(), Complete));
    assert_eq!((sorted.created, sorted.refused, sorted.unbuilt), (vec![[0; 20]], vec![[1; 20]], vec![[2; 20]]));
    let want = Counts { items: 4, created: 1, refused: 1, unbuilt: 1, crashed: 0, hung: 1 };
    assert_eq!(sorted.counts, want, "running, waiting and left items are simply still to do");
    let crashed = sort_leg(&written, &end(all.to_vec(), Crashed)).counts;
    assert_eq!((crashed.crashed, crashed.items), (0, 4), "items in flight at a crash are run again, not counted");
    let unread = WarmEnd { states: None, ..end(Vec::new(), Complete) };
    assert_eq!(sort_leg(&written, &unread).counts, Counts::default(), "without its states nothing counts");
    let short = end(vec![CREATED; 7], Complete);
    assert!(sort_leg(&written, &short).created.is_empty(), "states of another pack");
    let all_made = WarmEnd { reported: counts(8, 0, 0), ..unread };
    assert_eq!(sort_leg(&written, &all_made).created, written, "a clean run that created everything");
    let unsaved = WarmEnd { durable: 7, ..all_made };
    assert!(sort_leg(&written, &unsaved).created.is_empty(), "unless the driver didn't confirm it saved them all");
}

#[test]
fn a_pipeline_this_gpu_cant_build_is_kept_apart_but_counts_with_the_unbuilt_ones() {
    let unsupported = State::Unsupported as u8;
    let sorted = sort_leg(&keys(0, 4), &end(vec![CREATED, UNBUILT, unsupported, unsupported], Complete));
    assert_eq!((sorted.unbuilt, sorted.unsupported), (vec![[1; 20]], vec![[2; 20], [3; 20]]));
    assert_eq!((sorted.counts.items, sorted.counts.unbuilt), (4, 3), "the finished line reads as before");
    let (mut state, mut warmed, mut failed) = (GameState::default(), HashSet::new(), FailedKeys::default());
    let only = end(vec![CREATED, UNBUILT, unsupported, unsupported], Complete);
    settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 4), &only, "d|p".into(), 0, || 9);
    assert_eq!((failed.unbuilt.len(), failed.unsupported.len()), (1, 2));
}

#[test]
fn where_the_driver_saves_behind_only_items_below_its_last_confirmed_mark_count_as_compiled() {
    let mut capped = vec![CREATED, REFUSED, CREATED, CREATED, UNBUILT, CREATED];
    assert_eq!(warm::cap_states(&mut capped, 3), vec![3, 5], "created above the mark");
    assert_eq!(capped, vec![CREATED, REFUSED, CREATED, LEFT, UNBUILT, LEFT], "other states stay as they are");
    let mut all = vec![CREATED; 3];
    assert!(warm::cap_states(&mut all, usize::MAX).is_empty(), "everything saved");
    let mut leg = WarmEnd { durable: 2, ..end(vec![CREATED; 4], Complete) };
    assert_eq!(note_unsaved("game", &mut leg), vec![2, 3]);
    let (mut state, mut warmed, mut failed) = (GameState::default(), HashSet::new(), FailedKeys::default());
    let done = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 4), &leg, "d|p".into(), 0, || 9);
    assert_eq!((done, warmed.len()), (LegEnd::Done, 2), "the rest stay to compile");
}

#[test]
fn a_refused_compile_marks_nothing_compiled_even_after_a_stopped_leg_that_created_nothing() {
    let mut state = GameState { created: Some(0), ..GameState::default() };
    let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
    let first = end(states(&[(REFUSED, 40), (WAITING, 80)]), Stopped);
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 120), &first, "d|p".into(), 0, || 9);
    assert_eq!(leg, LegEnd::Stopped);
    assert_eq!((warmed.len(), failed.refused.len(), state.created), (0, 40, Some(0)), "a resume skips them");
    let second = end(states(&[(REFUSED, 80)]), Complete);
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(40, 80), &second, "d|p".into(), 0, || 9);
    assert_eq!(leg, LegEnd::Refused);
    assert!(warmed.is_empty(), "nothing is marked compiled");
    assert_eq!(failed.refused.len(), 120, "and none of it is tried again on this driver");
    assert_eq!(state.failed_at.as_deref(), Some("d|p"));
    assert_eq!((state.last_compile_secs, state.cache_bytes), (None, None));
    assert_eq!((state.cache_partial, state.secs_partial), (0, 0.0));
    assert_eq!(state.last, Some(counts(0, 120, 0)));
    assert_eq!(state.counts_partial, Counts::default());
}

#[test]
fn a_compile_that_created_anything_ends_done_and_forgets_an_earlier_refusal() {
    let mut state = GameState { created: Some(0), failed_at: Some("d|p".into()), ..GameState::default() };
    let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
    let first = end(states(&[(CREATED, 30), (REFUSED, 10)]), Stopped);
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 40), &first, "d|p".into(), 0, || 9);
    assert_eq!((leg, state.created, state.failed_at.clone()), (LegEnd::Stopped, Some(30), None));
    let second = end(states(&[(REFUSED, 80)]), Complete);
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(40, 80), &second, "d|p".into(), 0, || 9);
    assert_eq!(leg, LegEnd::Done, "all refused, but an earlier leg created pipelines");
    assert_eq!((warmed.len(), failed.refused.len(), state.created), (30, 90, Some(30)));
    assert_eq!(state.last, Some(counts(30, 90, 0)), "the counts of both legs");

    let mut partly = GameState { created: Some(0), ..GameState::default() };
    let (mut some, mut failed) = (HashSet::new(), FailedKeys::default());
    let only = end(states(&[(CREATED, 30), (REFUSED, 15), (UNBUILT, 5)]), Complete);
    let leg = settle_leg(&mut partly, &mut some, &mut failed, &keys(0, 50), &only, "d|p".into(), 0, || 9);
    assert_eq!((some.len(), failed.refused.len(), failed.unbuilt.len()), (30, 15, 5), "only created items count");
    assert_eq!((leg, partly.created, partly.cache_bytes), (LegEnd::Done, Some(30), Some(9)));
}

#[test]
fn a_crashed_leg_keeps_what_it_created_and_counts_only_the_pipeline_it_blamed() {
    let mut state = GameState { created: Some(0), ..GameState::default() };
    let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
    let crashed = end(states(&[(CREATED, 12), (RUNNING, 4), (WAITING, 34)]), Crashed);
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 50), &crashed, "d|p".into(), 1, || 9);
    assert_eq!((leg, warmed.len(), state.created), (LegEnd::Crashed, 12, Some(12)));
    assert_eq!((state.counts_partial.crashed, state.secs_partial), (1, 0.0), "no time for a crash");
    let mut hung = GameState { created: Some(0), ..GameState::default() };
    let (mut made, mut kept_out) = (HashSet::new(), FailedKeys::default());
    let hang = end(states(&[(CREATED, 3), (State::Hung as u8, 9), (State::Left as u8, 8)]), Hang);
    let leg = settle_leg(&mut hung, &mut made, &mut kept_out, &keys(0, 20), &hang, "d|p".into(), 0, || 0);
    assert_eq!((leg, made.len(), hung.counts_partial.hung), (LegEnd::Crashed, 3, 9));
    assert_eq!(kept_out, FailedKeys::default(), "hung items are kept out of compiled and failed alike");
    assert_eq!(hung.secs_partial, 10.0, "a hung run still compiled for its time");
    let mut legacy = GameState::default();
    let clean = end(vec![CREATED; 5], Complete);
    settle_leg(&mut legacy, &mut HashSet::new(), &mut FailedKeys::default(), &keys(0, 5), &clean, "d|p".into(), 0, || 0);
    assert_eq!(legacy.created, Some(5));
}

#[test]
fn a_leg_closed_after_a_stuck_stop_counts_only_what_its_states_file_marks_created() {
    let mut state = GameState { created: Some(0), ..GameState::default() };
    let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
    let stuck = end(states(&[(CREATED, 25), (REFUSED, 5), (RUNNING, 3), (WAITING, 17)]), Killed);
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 50), &stuck, "d|p".into(), 0, || 9);
    assert_eq!((leg, warmed.len(), state.created), (LegEnd::Killed, 25, Some(25)));
    assert_eq!((failed.refused.len(), state.counts_partial.crashed), (5, 0), "items stuck in the driver aren't blamed");
    assert_eq!((state.secs_partial, state.cache_partial, state.last_compile_secs), (10.0, 9, None));
}

#[test]
fn pipelines_given_up_for_memory_count_as_skipped_and_never_make_a_compile_refused() {
    let mut state = GameState { created: Some(0), ..GameState::default() };
    let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
    let starved = State::Starved as u8;
    let grown = end(states(&[(CREATED, 2), (starved, 1), (RUNNING, 1), (WAITING, 4)]), Ended::Memory);
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 8), &grown, "d|p".into(), 0, || 0);
    count_starved(&mut state, leg, 1);
    assert_eq!((leg, state.counts_partial.crashed, state.counts_partial.items), (LegEnd::Crashed, 1, 3));
    assert_eq!(failed, FailedKeys::default(), "it is neither refused nor kept out next time");
    let mut only = GameState { created: Some(0), ..GameState::default() };
    let alone = end(vec![starved; 3], Complete);
    let leg = settle_leg(&mut only, &mut warmed, &mut failed, &keys(10, 3), &alone, "d|p".into(), 0, || 0);
    count_starved(&mut only, leg, 3);
    assert_eq!((leg, only.failed_at.clone()), (LegEnd::Done, None), "a PC short of memory is not a refusal");
    assert_eq!(only.last.map(|last| (last.items, last.created, last.crashed)), Some((3, 0, 3)));
    assert_eq!(warmed.len(), 2, "so they are planned again at the next compile");
}

#[test]
fn an_item_a_checkpoint_or_an_earlier_run_saved_counts_once() {
    let mut state = GameState { created: Some(2), ..GameState::default() };
    let mut warmed: HashSet<Key> = keys(0, 2).into_iter().collect();
    assert_eq!(add_created(&mut state, &mut warmed, keys(1, 3)), 2, "one of them was compiled already");
    assert_eq!((warmed.len(), state.created), (4, Some(4)));
    let written = keys(10, 4);
    let checkpoint = states(&[(CREATED, 2), (RUNNING, 1), (WAITING, 1)]);
    add_created(&mut state, &mut warmed, warm::created_keys(&checkpoint, &written));
    assert_eq!(state.created, Some(6), "running and waiting items don't count yet");
    let finished = end(states(&[(CREATED, 3), (REFUSED, 1)]), Complete);
    let mut failed = FailedKeys::default();
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &written, &finished, "d|p".into(), 0, || 0);
    assert_eq!((leg, state.created, warmed.len()), (LegEnd::Done, Some(7), 7));
    assert_eq!(state.last.map(|last| last.created), Some(3), "the leg still counts all it created");
    let mut first = GameState::default();
    add_created(&mut first, &mut HashSet::new(), Vec::new());
    assert_eq!(first.created, Some(0));
}

#[test]
fn what_unfinished_runs_created_counts_once_the_compile_completes_unless_a_run_saw_earlier_files_vanish() {
    let mut state = GameState { created: Some(0), ..GameState::default() };
    let mut warmed: HashSet<Key> = keys(0, 2).into_iter().collect();
    let (mut partial, mut failed) = (HashSet::new(), FailedKeys::default());
    let stopped = end(states(&[(CREATED, 3), (WAITING, 2)]), Stopped);
    let leg = settle_leg(&mut state, &mut partial, &mut failed, &keys(10, 5), &stopped, "d|p".into(), 0, || 0);
    assert_eq!((leg, warmed.len(), partial.len()), (LegEnd::Stopped, 2, 3), "a stopped run waits in the partial set");
    let finished = end(states(&[(CREATED, 2)]), Complete);
    let last = keys(13, 2);
    assert_eq!(settle_leg(&mut state, &mut partial, &mut failed, &last, &finished, "d|p".into(), 0, || 0), LegEnd::Done);
    let (mut kept, mut waiting) = (warmed.clone(), partial.clone());
    settle_partial(&mut kept, &mut waiting, sort_leg(&last, &finished).created, false, true);
    assert_eq!((kept.len(), waiting.len()), (7, 0), "earlier compiles, the partial set and this run");
    let (mut lost, mut held) = (warmed.clone(), partial.clone());
    settle_partial(&mut lost, &mut held, sort_leg(&last, &finished).created, true, false);
    assert_eq!((lost.len(), held.len()), (0, 2), "a stopped run that saw them vanish keeps only its own, waiting");
    settle_partial(&mut lost, &mut held, Vec::new(), false, true);
    assert_eq!(lost, last.iter().copied().collect(), "and they count once the compile completes");
    settle_partial(&mut warmed, &mut partial, sort_leg(&last, &finished).created, true, true);
    assert_eq!(warmed, last.into_iter().collect(), "only what the completing run created");
    assert!(partial.is_empty());
}

#[test]
fn a_game_that_needs_no_files_compiles_from_its_recordings_when_its_data_folder_is_gone() {
    let data = PathBuf::from("Game_Data");
    assert_eq!(data_folder(Some(data.clone()), || panic!("not asked when the folder is there")), Ok(Some(data)));
    assert_eq!(data_folder(None, || false), Ok(None), "refresh_recorded reads the recordings alone");
    let missing = Err(Failure::new(Code::DataFolderMissing, NO_DATA));
    assert_eq!(data_folder(None, || true), missing, "a game read from its files can't go on");
}

#[test]
fn the_log_names_the_first_refused_items_and_sums_up_a_compile() {
    let written = keys(0, 3);
    let refused = WarmEnd { first: vec![(1, 0x8007_0057), (9, 1)], ..end(Vec::new(), Complete) };
    let note = refusal_note(&refused, &written).unwrap();
    assert_eq!(note, format!("the driver refused {} (0x80070057)", "01".repeat(20)), "unknown items are left out");
    assert_eq!(refusal_note(&end(Vec::new(), Complete), &written), None);
    let line = summary(&counts(90, 6, 4), 123.4);
    assert!(line.starts_with("done in 2m03s, 90 of 100 created, 6 refused by the driver, 4 skipped"), "{line}");
    assert!(summary(&Counts::default(), 9.0).starts_with("done in 9s"));
}

const SUSPECT: u8 = State::Suspect as u8;
const LEFT: u8 = State::Left as u8;

#[test]
fn a_d3d11_batch_lost_with_its_device_never_reaches_failed_and_runs_again_one_at_a_time() {
    let mut state = GameState { created: Some(0), ..GameState::default() };
    let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
    let lost = end(states(&[(CREATED, 8), (SUSPECT, 16), (LEFT, 26)]), Removed);
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 50), &lost, "d|p".into(), 0, || 0);
    assert_eq!((leg, warmed.len(), state.counts_partial.refused), (LegEnd::Crashed, 8, 0));
    assert_eq!(failed, FailedKeys::default(), "nothing in the lost batch is kept out for good");
    let order: Vec<usize> = (8..50).collect();
    let next = next_run(lost.states.as_deref().unwrap(), Removed, 0, &mut Tries::default());
    let first = Next::Relaunch { culprit: None, order, isolate: 16, stuck: Vec::new() };
    assert_eq!(next, first, "the batch runs first, each item confirmed on its own");
}

#[test]
fn crashing_pipelines_are_left_out_and_the_next_run_takes_the_items_in_the_order_given() {
    let items = vec![Record::Vertex { vs: [1; 20] }, Record::Vertex { vs: [2; 20] }, Record::Vertex { vs: [3; 20] }];
    let item_keys = keys(0, 3);
    let crashed: HashSet<Key> = [[1; 20]].into_iter().collect();
    let skip = |k: &Key| crashed.contains(k);
    let mut warmed = HashSet::new();
    let pending =
        to_compile_covered(items.clone(), &item_keys, &mut warmed, skip, &HashSet::new(), &HashMap::new()).pending;
    assert_eq!(pending.len(), 2);
    assert!(matches!(pending[1], Record::Vertex { vs } if vs == [3; 20]));
    let picked: Vec<Key> = pick(items, &[2, 0, 7, 2]).iter().flat_map(Record::keys).collect();
    assert_eq!(picked, vec![[3; 20], [1; 20]], "an index past the end or taken twice is skipped");
}

#[test]
fn only_a_compile_someone_asks_for_starts_a_game_over_its_cache_limit_over() {
    use crate::backend::shaders::cache::{starts_over, CacheLoss};
    assert!(starts_over(CacheLoss::OverLimit, asked_for(Source::Now, false)), "Compile now");
    assert!(starts_over(CacheLoss::OverLimit, asked_for(Source::Manual, false)), "the queue");
    assert!(!starts_over(CacheLoss::OverLimit, asked_for(Source::Now, true)), "not before every launch");
    assert!(!starts_over(CacheLoss::OverLimit, asked_for(Source::Background, false)));
    assert!(starts_over(CacheLoss::PartGone, asked_for(Source::Now, true)), "a lost cache always starts over");
}

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("peebify-compile-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_setting_saved_while_a_compile_runs_survives_the_compiles_save() {
    use super::super::status::save_state;
    use super::super::verdict::Auto;
    let dir = temp("setting");
    save_state(&dir, &GameState { exe: "Game.exe".into(), ..GameState::default() }).unwrap();
    let mut compiling = load_state(&dir);
    let asked = Auto { asked: Some("d|p|0|new1".into()), held_key: Some("k".into()), ..Auto::default() };
    update_state(&dir, |state| state.auto = asked.clone()).unwrap();
    (compiling.last_compile_ms, compiling.created) = (Some(9), Some(4));
    update_state(&dir, |fresh| take_compile_fields(fresh, &compiling, false)).unwrap();
    let saved = load_state(&dir);
    assert_eq!(saved.auto, asked, "what another path saved meanwhile stays");
    assert_eq!((saved.last_compile_ms, saved.created, saved.exe.as_str()), (Some(9), Some(4), "Game.exe"));
    let _ = std::fs::remove_dir_all(&dir);
}

fn others_saved() -> GameState {
    use super::super::verdict::Auto;
    GameState {
        replan_failed: "stamp".into(),
        launched_name: "GAME.exe".into(),
        auto: Auto { asked: Some("ask".into()), ..Auto::default() },
        reach: Some(super::super::status::Reach { compile_ms: 3, reached: true }),
        ..GameState::default()
    }
}

#[test]
fn a_compile_saves_its_target_plan_and_scan_over_what_others_saved() {
    let read = ScanRecord { fingerprint: "r1|2.6".into(), blobs: 7, ..ScanRecord::default() };
    let compiled = GameState {
        driver: "10de:2684:0:1".into(),
        driver_label: "625.00".into(),
        exe: "Game.exe".into(),
        warmed_ags: "App".into(),
        api: "dx12".into(),
        left_out: 4,
        recorded_only: true,
        plan_stamp: "plan".into(),
        shaders: 7,
        shader_files: vec!["level0".into()],
        scan: Some(read.clone()),
        print: "r1|2.6".into(),
        nothing_found: true,
        planned_more: true,
        ..GameState::default()
    };
    let mut fresh = others_saved();
    take_compile_fields(&mut fresh, &compiled, true);
    assert_eq!((fresh.driver.as_str(), fresh.driver_label.as_str()), ("10de:2684:0:1", "625.00"));
    assert_eq!((fresh.exe.as_str(), fresh.warmed_ags.as_str(), fresh.api.as_str()), ("Game.exe", "App", "dx12"));
    assert_eq!((fresh.left_out, fresh.recorded_only, fresh.plan_stamp.as_str()), (4, true, "plan"));
    assert_eq!((fresh.shaders, fresh.shader_files.clone(), fresh.scan.clone()), (7, vec!["level0".to_string()], Some(read)));
    assert_eq!((fresh.print.as_str(), fresh.nothing_found, fresh.planned_more), ("r1|2.6", true, true));
    let others = others_saved();
    assert_eq!((fresh.replan_failed, fresh.launched_name), (others.replan_failed, others.launched_name));
    assert_eq!((fresh.auto, fresh.reach), (others.auto, others.reach), "fields the compile never writes stay");
}

#[test]
fn a_compile_saves_its_results_progress_and_measures_over_what_others_saved() {
    use super::super::cache::WarmedFile;
    use super::super::speed::Speed;
    let file = WarmedFile { name: "0f6da91d.nvph".into(), len: 9, used: None, created_ms: 1, id: None };
    let (api, vendor, driver) = ("dx12".to_string(), "nvidia".to_string(), "d".to_string());
    let speed = Speed { rate: 400.0, workers: 8, api, vendor, items: 9, driver, noflush: false };
    let compiled = GameState {
        last_compile_ms: Some(10),
        complete_ms: Some(11),
        failed_at: Some("d|p".into()),
        created: Some(12),
        last: Some(counts(12, 1, 0)),
        counts_partial: counts(2, 0, 0),
        cache_partial: 13,
        secs_partial: 1.5,
        last_compile_secs: Some(14.0),
        cache_bytes: Some(15),
        cache_keys: ["0f6da91d".to_string()].into_iter().collect(),
        warmed_files: vec![file.clone()],
        warmed_at_ms: Some(16),
        bytes_per_item: Some(17),
        speed: Some(speed.clone()),
        cold: Some(ColdRun { items: 18, ..ColdRun::default() }),
        ..GameState::default()
    };
    let mut fresh = GameState { complete_ms: Some(1), last_compile_ms: Some(1), ..others_saved() };
    take_compile_fields(&mut fresh, &compiled, true);
    assert_eq!((fresh.last_compile_ms, fresh.complete_ms, fresh.failed_at.as_deref()), (Some(10), Some(11), Some("d|p")));
    assert_eq!((fresh.created, fresh.last, fresh.counts_partial), (Some(12), Some(counts(12, 1, 0)), counts(2, 0, 0)));
    assert_eq!((fresh.cache_partial, fresh.secs_partial), (13, 1.5));
    assert_eq!((fresh.last_compile_secs, fresh.cache_bytes), (Some(14.0), Some(15)));
    assert_eq!((fresh.cache_keys, fresh.warmed_files), (compiled.cache_keys, vec![file]));
    assert_eq!((fresh.warmed_at_ms, fresh.bytes_per_item, fresh.speed), (Some(16), Some(17), Some(speed)));
    assert_eq!(fresh.cold.map(|cold| cold.items), Some(18));
    assert_eq!(fresh.auto, others_saved().auto);
}

#[test]
fn a_mark_a_refused_leg_saved_is_cleared_on_disk_once_a_later_leg_creates_pipelines() {
    let dir = temp("mark-cleared");
    let mut state = GameState { created: Some(0), ..load_state(&dir) };
    let mut marked = false;
    let save = |state: &GameState, marked| {
        update_state(&dir, |fresh| take_compile_fields(fresh, state, marked)).unwrap();
    };
    let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
    let refused = end(states(&[(REFUSED, 10)]), Complete);
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 10), &refused, "d|p".into(), 0, || 0);
    marked |= writes_mark(leg, &state);
    save(&state, marked);
    assert_eq!((leg, load_state(&dir).failed_at.as_deref()), (LegEnd::Refused, Some("d|p")));
    let created = end(states(&[(CREATED, 5)]), Complete);
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(10, 5), &created, "d|p".into(), 0, || 0);
    marked |= writes_mark(leg, &state);
    save(&state, marked);
    assert_eq!((leg, load_state(&dir).failed_at), (LegEnd::Done, None), "the compile succeeded in the end");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_mark_the_compile_loaded_goes_back_only_once_a_leg_wrote_it_and_a_leg_that_clears_it_clears_it() {
    use super::super::status::{forget_failure, save_state};
    let dir = temp("mark-loaded");
    let seed = || save_state(&dir, &GameState { failed_at: Some("d|p".into()), ..GameState::default() }).unwrap();
    let save = |state: &GameState, marked| {
        update_state(&dir, |fresh| take_compile_fields(fresh, state, marked)).unwrap();
    };
    let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
    seed();
    let mut state = load_state(&dir);
    let mut marked = false;
    update_state(&dir, |fresh| {
        forget_failure(fresh, true);
    })
    .unwrap();
    save(&state, marked);
    assert_eq!(load_state(&dir).failed_at, None, "a game update forgot it before the compile judged its target");
    let stopped = end(states(&[(WAITING, 10)]), Stopped);
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 10), &stopped, "d|p".into(), 0, || 0);
    marked |= writes_mark(leg, &state);
    save(&state, marked);
    assert_eq!(load_state(&dir).failed_at, None, "a leg that judged nothing leaves it forgotten");
    let refused = end(states(&[(REFUSED, 10)]), Complete);
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 10), &refused, "d|p".into(), 0, || 0);
    marked |= writes_mark(leg, &state);
    save(&state, marked);
    assert_eq!(load_state(&dir).failed_at.as_deref(), Some("d|p"), "a refused leg marks it again, same mark or not");

    seed();
    let (mut state, mut marked) = (load_state(&dir), false);
    let created = end(states(&[(CREATED, 5)]), Complete);
    let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(20, 5), &created, "d|p".into(), 0, || 0);
    marked |= writes_mark(leg, &state);
    save(&state, marked);
    assert_eq!(load_state(&dir).failed_at, None, "a compile that created pipelines clears the mark it loaded");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_compile_saves_only_its_fold_flags_and_the_reach_of_the_amd_key_it_judged() {
    use super::super::cache::GameKey;
    use super::super::d3dscache::FoldState;
    let key = |key: &str, reachable| GameKey { key: key.into(), name: "Game.exe".into(), ags: false, reachable };
    let folded = FoldState { folder: "abc".into(), since_ms: Some(7), kept: true, read_ms: Some(8), ..FoldState::default() };
    let compiled = GameState {
        d3dscache: FoldState { damaged: true, traced: true, ..FoldState::default() },
        game_key: Some(key("dxc:1", true)),
        ..GameState::default()
    };
    let mut fresh = GameState { d3dscache: folded.clone(), game_key: Some(key("dxc:1", false)), ..GameState::default() };
    take_compile_fields(&mut fresh, &compiled, true);
    assert_eq!(fresh.d3dscache, FoldState { damaged: true, traced: true, ..folded }, "the fold's fields stay");
    assert_eq!(fresh.game_key, Some(key("dxc:1", true)), "the compile judged this key");
    let mut learned = GameState { game_key: Some(key("dxc:2", false)), ..GameState::default() };
    take_compile_fields(&mut learned, &compiled, false);
    assert_eq!(learned.game_key, Some(key("dxc:2", false)), "a key learned meanwhile keeps its own reach");
    let mut none = GameState::default();
    take_compile_fields(&mut none, &compiled, false);
    assert_eq!(none.game_key, None, "nor is a key brought back");
}
