// ------------ Shader Verdict Tests ------------
// Counts and status with their reasons: new pipelines, drivers and graphics APIs, damaged, lost or full caches,
// failed and cleared games, older saved states, coverage and when to queue or ask.

use crate::backend::shaders::gpu::{self, Vendor};
use crate::backend::shaders::status::{save_failed, save_keys, FailedKeys};
use super::*;

const NO_FOLD: FoldView = FoldView { damaged: false, waits: Waits::Nothing };

fn gpu(driver: &str, version: &str) -> Gpu {
    Gpu {
        vendor: Vendor::Nvidia,
        name: "GPU".into(),
        luid: 1,
        ids: (0x10de, 0x2b85, 0),
        memory: 0,
        driver_id: driver.into(),
        driver_version: version.into(),
    }
}

fn compiled_on(driver: &str) -> GameState {
    GameState {
        driver: driver.into(),
        driver_label: "617.14".into(),
        exe: "Game.exe".into(),
        api: "dx11".into(),
        last_compile_ms: Some(5),
        complete_ms: Some(5),
        ..GameState::default()
    }
}

fn counts(items: usize, compiled: usize, pending: usize) -> KeyCounts {
    KeyCounts { items, compiled, pending, refused: Some(0), ..KeyCounts::default() }
}

fn status(state: &GameState, counts: &KeyCounts) -> Status {
    status_of(Ok(()), state, Some(&gpu("d", "618.02")), "dx11", None, counts, NO_FOLD)
}

#[test]
fn a_compiled_game_needs_compiling_again_only_from_500_new_pipelines_or_a_hundredth_of_its_plan() {
    assert_eq!((new_minimum(0), new_minimum(2_484), new_minimum(490_695)), (500, 500, 4_906));
    let state = compiled_on("d");
    assert_eq!(status(&state, &counts(2_484, 1_985, 499)), Status::Compiled(Some(Note::NewBelow { count: 499 })));
    assert_eq!(status(&state, &counts(2_484, 1_984, 500)), Status::Stale(Stale::New { count: 500 }));
    let big = counts(490_695, 485_790, 4_905);
    assert_eq!(status(&state, &big), Status::Compiled(Some(Note::NewBelow { count: 4_905 })));
    let more = counts(490_695, 485_789, 4_906);
    assert_eq!(status(&state, &more), Status::Stale(Stale::New { count: 4_906 }));
    assert_eq!(status(&state, &counts(2_484, 2_484, 0)), Status::Compiled(None));
}

#[test]
fn what_a_newer_peebify_planned_reads_as_more_it_can_compile_with_the_same_minimum() {
    let state = GameState { planned_more: true, ..compiled_on("d") };
    let grown = status(&state, &counts(2_484, 1_984, 500));
    assert_eq!(grown, Status::Stale(Stale::More { count: 500 }));
    assert_eq!((grown.code(), grown.why(), grown.wants_compile()), ("stale", Some("canCompileMore"), true));
    assert_eq!(grown.why_vars(), json!({ "count": 500 }));
    let remade = status(&state, &counts(2_484, 900, 1_584));
    assert_eq!(remade, Status::Stale(Stale::PlanChanged { count: 1_584 }), "mostly new: the plan changed");
    assert_eq!((remade.why(), remade.wants_compile()), (Some("planChanged"), true));
    let few = status(&state, &counts(2_484, 1_985, 499));
    assert_eq!(few, Status::Compiled(Some(Note::More { count: 499 })));
    assert_eq!((few.code(), few.why(), few.wants_compile()), ("compiled", Some("canCompileMore"), false));
    assert_eq!(status(&state, &counts(2_484, 2_484, 0)), Status::Compiled(None), "nothing left, nothing to say");
    let never = GameState { complete_ms: None, last_compile_ms: None, ..state.clone() };
    assert_eq!(status(&never, &counts(40, 0, 40)), Status::Ready(Ready::NeverCompiled), "only a compiled game");
    let driver = status_of(Ok(()), &state, Some(&gpu("e", "618.02")), "dx11", None, &counts(2_484, 0, 2_484), NO_FOLD);
    assert!(matches!(driver, Status::Stale(Stale::Driver { .. })), "a new driver still comes first");
    let asked = ask_key("d", &state, &grown, 2_484);
    assert_eq!(asked, ask_key("d", &compiled_on("d"), &Status::Stale(Stale::New { count: 500 }), 2_484));
}

#[test]
fn a_new_driver_comes_before_new_pipelines_and_names_both_drivers() {
    let state = compiled_on("c");
    let all = counts(2_000, 0, 2_000);
    let driver = Stale::Driver { from: "617.14".into(), to: "618.02".into() };
    assert_eq!(status(&state, &all), Status::Stale(driver));
    let unread = status_of(Ok(()), &state, Some(&gpu("", "")), "dx11", None, &counts(2_000, 2_000, 0), NO_FOLD);
    assert_eq!(unread, Status::Compiled(None), "a driver that can't be read is the saved one");
    assert_eq!(status(&state, &all).why_vars(), json!({ "from": "617.14", "to": "618.02" }));
}

#[test]
fn a_new_graphics_api_needs_compiling_again() {
    let state = compiled_on("d");
    let api = status_of(Ok(()), &state, Some(&gpu("d", "618.02")), "dx12", None, &counts(40, 0, 40), NO_FOLD);
    assert_eq!(api, Status::Stale(Stale::Api { from: "dx11".into(), to: "dx12".into() }));
    assert_eq!((api.code(), api.why()), ("stale", Some("api")));
}

#[test]
fn a_damaged_windows_cache_compiles_again_and_output_not_folded_in_yet_is_named() {
    let state = compiled_on("d");
    let judged = |fold, counts: &KeyCounts| status_of(Ok(()), &state, Some(&gpu("d", "")), "dx11", None, counts, fold);
    let damaged = judged(FoldView { damaged: true, waits: Waits::Fold }, &counts(40, 0, 40));
    assert_eq!(damaged, Status::Stale(Stale::Damaged));
    assert_eq!((damaged.code(), damaged.why(), damaged.wants_compile()), ("stale", Some("damaged"), true));
    let pending = judged(FoldView { damaged: false, waits: Waits::Fold }, &counts(40, 40, 0));
    assert_eq!(pending, Status::Compiled(Some(Note::NotReached)));
    assert_eq!((pending.code(), pending.why(), pending.wants_compile()), ("compiled", Some("notReached"), false));
    assert!(!pending.unreached(), "a background compile still runs for it");
    let api = status_of(Ok(()), &state, Some(&gpu("d", "")), "dx12", None, &counts(40, 0, 40), FoldView { damaged: true, waits: Waits::Nothing });
    assert_eq!(api.why(), Some("api"), "only a new driver or API comes first");
    let unfinished = GameState { complete_ms: None, last_compile_ms: None, ..state.clone() };
    let ready = status_of(Ok(()), &unfinished, None, "dx11", None, &counts(40, 20, 20), FoldView { damaged: false, waits: Waits::Fold });
    assert!(matches!(ready, Status::Ready(Ready::Unfinished { .. })), "only a compiled game waits to be reached");
}

#[test]
fn a_compile_that_waits_for_the_game_to_close_or_run_once_reads_as_compiled_with_what_to_do() {
    let state = compiled_on("d");
    let judged = |waits| status_of(Ok(()), &state, Some(&gpu("d", "")), "dx11", None, &counts(40, 40, 0), FoldView { damaged: false, waits });
    let exit = judged(Waits::Exit);
    assert_eq!((exit.code(), exit.why(), exit.wants_compile()), ("compiled", Some("closeFirst"), false));
    let run = judged(Waits::Run);
    assert_eq!((run.code(), run.why(), run.wants_compile()), ("compiled", Some("runOnce"), false));
    assert_eq!(judged(Waits::Nothing), Status::Compiled(None));
    assert_eq!(d3dscache::waits_of(false, false, true, "compiler"), Waits::Nothing, "nothing waits");
    assert_eq!(d3dscache::waits_of(true, false, true, ""), Waits::Exit, "staged while the game runs");
    assert_eq!(d3dscache::waits_of(false, true, true, "compiler"), Waits::Exit, "closing comes first");
    assert_eq!(d3dscache::waits_of(false, true, false, "compiler"), Waits::Run, "another driver's row");
    assert_eq!(d3dscache::waits_of(false, true, false, "ran"), Waits::Fold, "a run didn't clear it");
    assert_eq!(d3dscache::waits_of(true, true, false, "compiler"), Waits::Fold, "a new compile goes in first");
    assert_eq!(d3dscache::waits_of(true, false, false, ""), Waits::Fold);
}

#[test]
fn a_driver_cache_that_lost_the_games_files_needs_compiling_again_and_one_too_small_asks_for_a_bigger_limit() {
    let state = compiled_on("d");
    let judged = |cache, counts: &KeyCounts| status_of(Ok(()), &state, Some(&gpu("d", "")), "dx11", cache, counts, NO_FOLD);
    assert_eq!(judged(Some(CacheLoss::Gone), &counts(40, 0, 40)), Status::Stale(Stale::CacheGone));
    assert_eq!(judged(Some(CacheLoss::PartGone), &counts(40, 0, 40)), Status::Stale(Stale::CachePartlyGone));
    let full = KeyCounts { refused: Some(30), ..counts(40, 10, 0) };
    assert_eq!(judged(Some(CacheLoss::OverLimit), &full), Status::Compiled(Some(Note::TooBig)));
    let moved = status_of(Ok(()), &state, Some(&gpu("e", "")), "dx11", Some(CacheLoss::Gone), &counts(40, 0, 40), NO_FOLD);
    assert!(matches!(moved, Status::Stale(Stale::Driver { .. })), "a new driver wins over a missing file");
}

#[test]
fn a_full_amd_cache_stays_compiled_and_a_compile_that_missed_the_games_key_needs_compiling_again() {
    let state = GameState { api: "dx12".into(), ..compiled_on("d") };
    let judged = |cache, counts: &KeyCounts| status_of(Ok(()), &state, Some(&gpu("d", "")), "dx12", cache, counts, NO_FOLD);
    let kept = judged(Some(CacheLoss::Full), &counts(40, 40, 0));
    assert_eq!(kept, Status::Compiled(Some(Note::CacheFull)), "nothing is reset, so nothing is pending");
    assert_eq!((kept.why(), kept.wants_compile()), (Some("cacheFull"), false), "no recompile is offered");
    let missed = judged(Some(CacheLoss::Missed), &counts(40, 0, 40));
    assert_eq!(missed, Status::Stale(Stale::CacheMissed));
    assert_eq!((missed.why(), missed.wants_compile()), (Some("cacheMissed"), true));
}

#[test]
fn a_game_whose_own_intel_cache_is_full_stays_compiled_with_a_note() {
    let state = GameState { api: "dx12".into(), ..compiled_on("d") };
    let full = status_of(Ok(()), &state, Some(&gpu("d", "")), "dx12", Some(CacheLoss::GameFull), &counts(40, 40, 0), NO_FOLD);
    assert_eq!(full, Status::Compiled(Some(Note::GameCacheFull)), "nothing is reset, so nothing is pending");
    assert_eq!((full.code(), full.why(), full.wants_compile()), ("compiled", Some("gameCacheFull"), false));
}

#[test]
fn a_failed_compile_comes_before_never_compiled_and_a_cleared_game_is_ready() {
    let failed = GameState { print: "p".into(), failed_at: Some("d|p".into()), ..compiled_on("d") };
    assert_eq!(status(&failed, &counts(40, 0, 0)), Status::Ready(Ready::LastFailed));
    let never = GameState { complete_ms: None, last_compile_ms: None, ..failed.clone() };
    assert_eq!(status(&never, &counts(40, 0, 40)), Status::Ready(Ready::LastFailed));
    assert!(status(&never, &counts(40, 0, 40)).failed() && !status(&never, &counts(40, 0, 40)).wants_compile());
    let cleared = GameState::default();
    assert_eq!(status(&cleared, &counts(0, 0, 0)), Status::Ready(Ready::NotPlanned));
    let empty = GameState { nothing_found: true, ..GameState::default() };
    let nothing = status(&empty, &counts(0, 0, 0));
    assert_eq!((nothing.why(), nothing.wants_compile()), (Some("nothingFound"), false), "Add all ready skips it");
    assert_eq!(status(&empty, &counts(40, 0, 40)), Status::Ready(Ready::NeverCompiled), "until something is found");
    assert_eq!(status(&cleared, &counts(40, 0, 40)), Status::Ready(Ready::NeverCompiled));
    let part = GameState { complete_ms: None, ..compiled_on("d") };
    let unfinished = status(&part, &counts(40, 25, 15));
    assert_eq!(unfinished, Status::Ready(Ready::Unfinished { done: 25, total: 40 }));
    assert_eq!(unfinished.why_vars(), json!({ "done": 25, "total": 40 }));
    assert!(unfinished.wants_compile());
}

#[test]
fn an_older_state_counts_as_complete_after_a_timed_compile_or_with_nothing_left_but_not_after_a_stop() {
    let old: GameState = serde_json::from_str(r#"{"driver":"d","exe":"Game.exe","api":"dx11","lastCompileMs":5}"#).unwrap();
    assert_eq!(old.complete_ms, Some(COMPLETE_UNKNOWN));
    assert!(!complete(&old, 40), "only stopped legs on record");
    assert!(complete(&old, 0), "nothing left to compile");
    let timed: GameState = serde_json::from_str(r#"{"driver":"d","lastCompileMs":5,"lastCompileSecs":3.5}"#).unwrap();
    assert!(complete(&timed, 40));
    assert!(!complete(&GameState::default(), 0), "a new state is never complete");
    let fresh: GameState = serde_json::from_str(&serde_json::to_string(&GameState::default()).unwrap()).unwrap();
    assert_eq!(fresh.complete_ms, None, "a state saved now keeps its own answer");
    assert_eq!(status(&old, &counts(40, 10, 30)), Status::Ready(Ready::Unfinished { done: 10, total: 40 }));
}

#[test]
fn a_game_is_partly_compiled_past_a_tenth_of_its_plan_and_that_ranks_after_too_big_and_before_new_ones() {
    let at = |items: usize, refused: Option<usize>, crashed: usize| {
        partly(&KeyCounts { items, refused, crashed, ..KeyCounts::default() })
    };
    assert_eq!(at(100, Some(10), 0), None, "exactly a tenth");
    assert_eq!(at(100, Some(11), 0), Some(Note::Partly { refused: 11, items: 100 }));
    assert_eq!(at(100, Some(6), 5), Some(Note::Partly { refused: 11, items: 100 }), "crashing items count too");
    assert_eq!(at(100, None, 50), None, "unknown counts make no claim");
    assert_eq!(at(0, Some(0), 0), None);
    let state = compiled_on("d");
    let both = KeyCounts { refused: Some(20), ..counts(100, 75, 5) };
    assert_eq!(status(&state, &both), Status::Compiled(Some(Note::Partly { refused: 20, items: 100 })));
    let judged = status_of(Ok(()), &state, Some(&gpu("d", "")), "dx11", Some(CacheLoss::OverLimit), &both, NO_FOLD);
    assert_eq!(judged, Status::Compiled(Some(Note::TooBig)));
    let mostly = KeyCounts { refused: Some(9), ..counts(1_000, 991, 0) };
    assert_eq!(status(&state, &mostly), Status::Compiled(None), "judged on the plan, not on the last top-up");
}

#[test]
fn coverage_is_what_the_cache_holds_of_everything_found_and_never_100_with_anything_left() {
    assert_eq!(coverage_percent(29, 100, 0), Some(29));
    assert_eq!(coverage_percent(100, 100, 0), Some(100));
    assert_eq!(coverage_percent(100, 100, 1), Some(99), "something was left out");
    assert_eq!(coverage_percent(9_999, 10_000, 0), Some(99));
    assert_eq!(coverage_percent(50, 100, 100), Some(25));
    assert_eq!(coverage_percent(0, 0, 0), None);
    assert_eq!(coverage_percent(0, 0, 7), Some(0));
}

#[test]
fn a_compile_that_missed_the_games_cache_says_so_until_a_later_complete_compile_and_nothing_compiles_it_alone() {
    let missed = |compile_ms| GameState {
        reach: Some(crate::backend::shaders::status::Reach { compile_ms, reached: false }),
        ..compiled_on("d")
    };
    let unreached = status(&missed(5), &counts(2_484, 1_000, 900));
    assert_eq!(unreached, Status::Compiled(Some(Note::Unreached)), "ahead of new pipelines");
    assert_eq!((unreached.code(), unreached.why()), ("compiled", Some("unreached")));
    assert!(!unreached.wants_compile());
    for trigger in [Trigger::Startup, Trigger::Recorded, Trigger::Updated(true), Trigger::Driver] {
        let auto = Auto::default();
        assert_eq!(decide(trigger, &gate(&unreached, counts(2_484, 1_000, 900), &auto)), Decision::Skip, "{trigger:?}");
    }
    assert_eq!(status(&missed(4), &counts(40, 40, 0)), Status::Compiled(None), "a later complete compile ends it");
    let reached = GameState {
        reach: Some(crate::backend::shaders::status::Reach { compile_ms: 5, reached: true }),
        ..compiled_on("d")
    };
    assert_eq!(status(&reached, &counts(40, 40, 0)), Status::Compiled(None));
    let driver = status_of(Ok(()), &missed(5), Some(&gpu("e", "618.02")), "dx11", None, &counts(40, 0, 40), NO_FOLD);
    assert!(matches!(driver, Status::Stale(Stale::Driver { .. })), "a new driver is worth a try");
}

#[test]
fn statuses_carry_codes_and_reasons_for_the_page() {
    assert_eq!(Status::Unsupported(Unsupported::NeedsRecording).code(), "needsRecording");
    assert_eq!(Status::Unsupported(Unsupported::Gpu).why(), Some("gpu"));
    assert_eq!(Status::Compiled(None).why(), None);
    let below = Status::Compiled(Some(Note::NewBelow { count: 3 }));
    assert_eq!((below.code(), below.why(), below.why_vars()), ("compiled", Some("newBelow"), json!({ "count": 3 })));
    assert!(!below.wants_compile());
    assert!(Status::Stale(Stale::CacheGone).wants_compile());
}

const NOW: i64 = 100 * DAY_MS;
const KEY: &str = "d|p|s";
const GIB: u64 = 1 << 30;

fn gate<'a>(status: &'a Status, counts: KeyCounts, auto: &'a Auto) -> Gate<'a> {
    let room = Room::default();
    Gate { status, counts, complete_ms: Some(5), auto, key: KEY, now_ms: NOW, room, found_nothing: false }
}

fn new_ones(count: usize) -> Status {
    Status::Stale(Stale::New { count })
}

#[test]
fn a_background_compile_needs_enough_new_for_its_trigger_and_a_game_never_compiled_runs() {
    let fresh = Auto::default();
    let below = Status::Compiled(Some(Note::NewBelow { count: 499 }));
    for trigger in [Trigger::Recorded, Trigger::Shared, Trigger::Startup, Trigger::Interrupted] {
        assert_eq!(decide(trigger, &gate(&below, counts(2_484, 1_985, 499), &fresh)), Decision::Skip, "{trigger:?}");
        assert_eq!(decide(trigger, &gate(&new_ones(500), counts(2_484, 1_984, 500), &fresh)), Decision::Run);
    }
    for trigger in [Trigger::Updated(false), Trigger::Updated(true), Trigger::Driver] {
        assert_eq!(decide(trigger, &gate(&below, counts(2_484, 1_985, 499), &fresh)), Decision::Run, "{trigger:?}");
        assert_eq!(decide(trigger, &gate(&Status::Compiled(None), counts(80, 80, 0), &fresh)), Decision::Skip);
    }
    let never = Status::Ready(Ready::NeverCompiled);
    assert_eq!(decide(Trigger::Startup, &gate(&never, counts(40, 0, 40), &fresh)), Decision::Run, "a first compile");
    let unplanned = Status::Ready(Ready::NotPlanned);
    assert_eq!(decide(Trigger::Recorded, &gate(&unplanned, counts(0, 0, 0), &fresh)), Decision::Run, "it plans too");
    let refused = Status::Ready(Ready::LastFailed);
    assert_eq!(decide(Trigger::Startup, &gate(&refused, counts(40, 0, 0), &fresh)), Decision::Skip);
    assert_eq!(decide(Trigger::Updated(true), &gate(&refused, counts(40, 0, 0), &fresh)), Decision::Run, "new files");
    assert!(wants_work(&Status::Compiled(None), true) && !wants_work(&Status::Compiled(None), false));
    assert!(!wants_work(&refused, true) && !wants_work(&Status::Compiled(Some(Note::Unreached)), true));
}

#[test]
fn one_automatic_compile_a_day_unless_twenty_minimums_arrive_counted_from_nothing_after_a_complete_compile() {
    let hour_ago = Auto { at_ms: Some(NOW - DAY_MS / 24), pending: 300, key: KEY.into(), ..Auto::default() };
    let done_since = |status: &'static Status, items, pending| Gate {
        complete_ms: Some(NOW - DAY_MS / 48),
        ..gate(status, counts(items, items - pending, pending), &hour_ago)
    };
    static JUMP: Status = Status::Stale(Stale::New { count: 32_249 });
    assert_eq!(decide(Trigger::Shared, &done_since(&JUMP, 40_530, 32_249)), Decision::Run, "8,281 + 32,249 at once");
    static FEW: Status = Status::Stale(Stale::New { count: 600 });
    assert_eq!(decide(Trigger::Shared, &done_since(&FEW, 8_881, 600)), Decision::Skip, "600 an hour later");
    let day_later = Gate { now_ms: NOW + DAY_MS, ..done_since(&FEW, 8_881, 600) };
    assert_eq!(decide(Trigger::Shared, &day_later), Decision::Run, "600 after 25 hours");
    let few = Gate { now_ms: NOW + 9 * DAY_MS, ..done_since(&FEW, 8_581, 300) };
    assert_eq!(decide(Trigger::Shared, &few), Decision::Skip, "300 never are");
    let jumped = Auto { pending: 32_249, ..hour_ago.clone() };
    let more = new_ones(37_249);
    assert_eq!(decide(Trigger::Shared, &gate(&more, counts(45_530, 8_281, 37_249), &jumped)), Decision::Skip, "+5,000");
    let more = new_ones(42_449);
    assert_eq!(decide(Trigger::Shared, &gate(&more, counts(50_730, 8_281, 42_449), &jumped)), Decision::Run, "+10,200");
    let mut auto = Auto::default();
    stamp(&mut auto, NOW, 900, KEY);
    assert_eq!((auto.at_ms, auto.pending, auto.tries), (Some(NOW), 900, 0), "stamped when a compile starts");
}

#[test]
fn only_a_background_compile_that_begins_on_its_own_counts_as_an_automatic_one() {
    assert!(stamps_auto(Kind::Compile, Source::Background, false, false));
    assert!(!stamps_auto(Kind::Scan, Source::Background, false, false), "a background scan");
    assert!(!stamps_auto(Kind::Compile, Source::Background, true, false), "a launch took it over");
    assert!(!stamps_auto(Kind::Compile, Source::Background, false, true), "someone started the queue");
    assert!(!stamps_auto(Kind::Compile, Source::Manual, false, false));
    assert!(!stamps_auto(Kind::Compile, Source::Now, false, false));
}

#[test]
fn two_automatic_compiles_that_left_as_much_pending_stop_them_until_new_items_or_a_new_identity() {
    let mut auto = Auto::default();
    stamp(&mut auto, NOW - 3 * DAY_MS, 900, KEY);
    stamp(&mut auto, NOW - 2 * DAY_MS, 900, KEY);
    assert_eq!(auto.tries, 1, "the first left 900 pending");
    let stale = new_ones(900);
    assert_eq!(decide(Trigger::Startup, &gate(&stale, counts(5_000, 4_100, 900), &auto)), Decision::Skip);
    let grown = new_ones(1_500);
    assert_eq!(decide(Trigger::Startup, &gate(&grown, counts(5_600, 4_100, 1_500), &auto)), Decision::Run, "new items");
    let driver = Gate { key: "e|p|s", ..gate(&stale, counts(5_000, 4_100, 900), &auto) };
    assert_eq!(decide(Trigger::Startup, &driver), Decision::Run, "a new driver");
    stamp(&mut auto, NOW - DAY_MS, 400, KEY);
    assert_eq!(auto.tries, 0, "that one lowered it");
    let failed = Auto { failed_key: Some(KEY.into()), ..Auto::default() };
    assert_eq!(decide(Trigger::Updated(true), &gate(&stale, counts(5_000, 4_100, 900), &failed)), Decision::Skip);
    let rebuilt = Gate { key: "d|q|s", ..gate(&stale, counts(5_000, 4_100, 900), &failed) };
    assert_eq!(decide(Trigger::Startup, &rebuilt), Decision::Run, "a new build is tried again");
}

#[test]
fn a_compile_too_big_for_the_drive_the_limit_or_after_new_rules_is_asked_about_once() {
    let fresh = Auto::default();
    let stale = new_ones(40_000);
    let room = |growth: u64, free: Option<u64>, used: u64, limit: Option<u64>| Room {
        growth: Some(growth),
        limited: None,
        free,
        used,
        limit,
        full: false,
        last_created: 8_281,
    };
    let with = |trigger, room| decide(trigger, &Gate { room, ..gate(&stale, counts(48_281, 8_281, 40_000), &fresh) });
    assert_eq!(with(Trigger::Shared, room(25 * GIB, Some(30 * GIB), 0, None)), Decision::Hold(Held::Disk));
    assert_eq!(with(Trigger::Shared, room(25 * GIB, Some(40 * GIB), 0, None)), Decision::Run);
    assert_eq!(with(Trigger::Recorded, room(15 * GIB, None, 90 * GIB, Some(100 * GIB))), Decision::Hold(Held::Limit));
    assert_eq!(with(Trigger::Recorded, room(5 * GIB, None, 90 * GIB, Some(100 * GIB))), Decision::Run);
    let windows = Room { limited: Some(dxcache_share(Some(15 * GIB), 0, 40_000)), ..room(15 * GIB, None, 90 * GIB, Some(100 * GIB)) };
    assert_eq!(with(Trigger::Recorded, windows), Decision::Run, "on 621 D3D12 pipelines go to D3DSCache, past the limit");
    assert_eq!(dxcache_share(Some(10 * GIB), 4_000, 40_000), GIB, "ray tracing state objects stay in DXCache");
    assert_eq!(dxcache_share(Some(GIB), 9, 0), 0);
    let traced = Room { limited: Some(dxcache_share(Some(15 * GIB), 40_000, 40_000)), ..windows };
    assert_eq!(with(Trigger::Recorded, traced), Decision::Hold(Held::Limit));
    assert_eq!(with(Trigger::Shared, Room { free: Some(GIB), ..windows }), Decision::Hold(Held::Disk), "the drive counts it all");
    assert_eq!(with(Trigger::Driver, room(GIB, None, 0, None)), Decision::Hold(Held::Big), "past twice 8,281 and 20,000");
    assert_eq!(with(Trigger::Startup, Room { last_created: 30_000, ..room(GIB, None, 0, None) }), Decision::Run);
    assert_eq!(with(Trigger::Shared, room(GIB, None, 0, None)), Decision::Run, "shared shaders aren't held for size");
    let held = Auto { held_key: Some(KEY.into()), ..Auto::default() };
    let again = Gate { room: room(25 * GIB, Some(30 * GIB), 0, None), ..gate(&stale, counts(48_281, 8_281, 40_000), &held) };
    assert_eq!(decide(Trigger::Shared, &again), Decision::Skip, "not asked twice");
    let full = Room { full: true, ..room(GIB, None, 0, None) };
    assert_eq!(with(Trigger::Shared, full), Decision::Hold(Held::Full), "no automatic compile into AMD's full cache");
    assert_eq!(with(Trigger::Shared, Room { free: Some(0), ..full }), Decision::Hold(Held::Disk), "the drive first");
}

#[test]
fn a_launchs_compile_put_off_for_later_skips_the_daily_limit_and_the_size_check() {
    let stale = new_ones(40_000);
    let today = Auto { at_ms: Some(NOW - DAY_MS / 24), pending: 39_000, key: KEY.into(), ..Auto::default() };
    let big = Room { growth: Some(GIB), last_created: 8_281, ..Room::default() };
    let put_off = Gate { room: big, ..gate(&stale, counts(48_281, 8_281, 40_000), &today) };
    assert_eq!(decide(Trigger::Interrupted, &put_off), Decision::Run);
    assert_eq!(decide(Trigger::Recorded, &put_off), Decision::Skip, "a recording waits a day");
    let held = Auto { held_key: Some(KEY.into()), ..Auto::default() };
    let asked = Gate { room: big, ..gate(&stale, counts(48_281, 8_281, 40_000), &held) };
    assert_eq!(decide(Trigger::Interrupted, &asked), Decision::Run);
    assert_eq!(decide(Trigger::Startup, &Gate { auto: &Auto::default(), ..asked }), Decision::Hold(Held::Big));
    let full = Gate { room: Room { free: Some(0), ..big }, ..asked };
    assert_eq!(decide(Trigger::Interrupted, &full), Decision::Hold(Held::Disk), "a full drive still asks");
    assert_eq!(put_off_note(Put::Queued, Background::Idle), "so it is queued for when the PC is idle");
    assert_eq!(put_off_note(Put::Not, Background::Ask), "and it isn't queued on its own this time");
}

#[test]
fn a_first_recording_after_an_empty_plan_compiles_the_same_day_once() {
    let never = Status::Ready(Ready::NeverCompiled);
    let empty_today = Auto { at_ms: Some(NOW - DAY_MS / 24), pending: 0, key: KEY.into(), ..Auto::default() };
    let recorded = Gate { found_nothing: true, ..gate(&never, counts(300, 0, 300), &empty_today) };
    assert_eq!(decide(Trigger::Recorded, &recorded), Decision::Run);
    assert_eq!(decide(Trigger::Recorded, &Gate { found_nothing: false, ..recorded }), Decision::Skip, "a day after");
}

#[test]
fn nothing_to_compile_waits_for_the_game_to_change_not_the_driver() {
    let (empty, fresh) = (Status::Ready(Ready::NothingFound), Auto::default());
    for trigger in [Trigger::Driver, Trigger::Startup, Trigger::Updated(false)] {
        assert_eq!(decide(trigger, &gate(&empty, counts(0, 0, 0), &fresh)), Decision::Skip, "{trigger:?}");
    }
    assert_eq!(decide(Trigger::Updated(true), &gate(&empty, counts(0, 0, 0), &fresh)), Decision::Run);
}

#[test]
fn ask_mode_asks_again_only_for_a_new_driver_build_complete_compile_or_another_minimum() {
    let state = GameState { print: "p".into(), complete_ms: Some(5), ..GameState::default() };
    let key = ask_key("d", &state, &new_ones(600), 2_484);
    assert_eq!(key, ask_key("d", &state, &new_ones(900), 2_484), "still one minimum");
    assert_ne!(key, ask_key("d", &state, &new_ones(1_000), 2_484), "another minimum arrived");
    assert_ne!(key, ask_key("e", &state, &new_ones(600), 2_484));
    assert_ne!(key, ask_key("d", &GameState { print: "q".into(), ..state.clone() }, &new_ones(600), 2_484));
    assert_ne!(key, ask_key("d", &GameState { complete_ms: Some(6), ..state.clone() }, &new_ones(600), 2_484));
    assert!(should_ask(&new_ones(600), &key, None));
    assert!(!should_ask(&new_ones(600), &key, Some(&key)), "asked already");
    assert!(should_ask(&new_ones(600), &key, Some("d|p|4|new1")));
    assert!(!should_ask(&Status::Compiled(None), &key, None), "nothing to compile");
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("peebify-verdict-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn keys(bytes: &[u8]) -> HashSet<Key> {
    bytes.iter().map(|b| [*b; 20]).collect()
}

fn saved_for(driver: &str) -> GameState {
    GameState { driver: driver.into(), exe: "Game.exe".into(), api: "dx11".into(), ..GameState::default() }
}

#[test]
fn counts_are_kept_until_a_key_file_changes_and_found_again_after_one_is_written() {
    let dir = temp_dir("cache");
    let target = target_identity("d", "Game.exe", "dx11");
    let nvidia = gpu::caps(Vendor::Nvidia);
    save_keys(&dir.join(PLAN_FILE), &target, &keys(&[1, 2, 3, 4])).unwrap();
    save_keys(&dir.join(WARMED_FILE), &target, &keys(&[1])).unwrap();
    let state = saved_for("d");
    assert_eq!(key_counts(&dir, &state, &target, nvidia, false).pending, 3);
    let seen = COUNTED.lock().get(&dir).cloned().map(|(stamp, _)| stamp);
    assert!(seen.is_some(), "kept after the first count");
    assert_eq!(key_counts(&dir, &state, &target, nvidia, false).pending, 3, "reused for unchanged files");
    save_keys(&dir.join(WARMED_FILE), &target, &keys(&[1, 2, 3])).unwrap();
    assert!(COUNTED.lock().get(&dir).is_none(), "writing a key file drops what was kept");
    assert_eq!(key_counts(&dir, &state, &target, nvidia, false).pending, 1);
    let other = target_identity("e", "Game.exe", "dx11");
    assert_eq!(key_counts(&dir, &state, &other, nvidia, false).pending, 4, "another target is counted again");
    assert_eq!(key_counts(&dir, &state, &target, nvidia, true).compiled, 0, "a lost cache counts nothing compiled");
    std::fs::write(dir.join(PLAN_FILE), b"PEEBKEYS-broken").unwrap();
    assert_eq!(key_counts(&dir, &state, &target, nvidia, false), KeyCounts::default());
    assert!(COUNTED.lock().get(&dir).is_none(), "a plan that can't be read isn't kept");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn each_plan_item_counts_once_and_only_files_of_the_same_target_count() {
    let dir = temp_dir("walk");
    let target = target_identity("d", "Game.exe", "dx11");
    let nvidia = gpu::caps(Vendor::Nvidia);
    save_keys(&dir.join(PLAN_FILE), &target, &keys(&[1, 2, 3, 4, 5, 6])).unwrap();
    save_keys(&dir.join(WARMED_FILE), &target_identity("d", "GAME.EXE", "dx11"), &keys(&[1, 7])).unwrap();
    let (refused, unbuilt, unsupported) = (keys(&[2, 9]), keys(&[3]), keys(&[5]));
    let failed = FailedKeys { identity: failed_identity(&target), refused, unbuilt, unsupported };
    save_failed(&dir.join(FAILED_FILE), &failed).unwrap();
    save_keys(&dir.join(CRASHED_FILE), &target, &keys(&[4])).unwrap();
    let state = saved_for("d");
    let found = key_counts(&dir, &state, &target, nvidia, false);
    let want =
        KeyCounts { items: 6, compiled: 1, pending: 1, refused: Some(1), unbuilt: 1, unsupported: 1, crashed: 1 };
    assert_eq!(found, want, "NVIDIA ignores the exe name's case");
    let amd = Caps { key_case_sensitive: true, ..nvidia };
    assert_eq!(key_counts(&dir, &state, &target, amd, false).compiled, 0, "a case-sensitive key doesn't");
    let planner = FailedKeys { identity: format!("{target}|{}", u32::MAX), ..failed };
    save_failed(&dir.join(FAILED_FILE), &planner).unwrap();
    let found = key_counts(&dir, &state, &target, nvidia, false);
    assert_eq!((found.pending, found.refused, found.unbuilt), (4, None, 0), "another planner tries them again");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_merge_walk_counts_the_same_as_sets_on_random_sorted_lists() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for _ in 0..50 {
        let mut list = |share: u64| -> Vec<Key> {
            let key = |n: u16| {
                let mut key = [0u8; 20];
                key[..2].copy_from_slice(&n.to_be_bytes());
                key
            };
            (0..400u16).filter(|_| next() % 100 < share).map(key).collect()
        };
        let (plan, warmed, refused, unbuilt, crashed) = (list(60), list(40), list(10), list(5), list(5));
        let unsupported = list(5);
        let sets = [&warmed, &refused, &unsupported, &unbuilt, &crashed];
        let sets = sets.map(|keys| keys.iter().collect::<HashSet<_>>());
        let mut want = KeyCounts { items: plan.len(), refused: Some(0), ..KeyCounts::default() };
        for key in &plan {
            match sets.iter().position(|set| set.contains(key)) {
                Some(0) => want.compiled += 1,
                Some(1) => want.refused = want.refused.map(|n| n + 1),
                Some(2) => want.unsupported += 1,
                Some(3) => want.unbuilt += 1,
                Some(_) => want.crashed += 1,
                None => want.pending += 1,
            }
        }
        assert_eq!(walk(&plan, &warmed, [&refused, &unbuilt, &unsupported], &crashed), want);
    }
    let plan: Vec<Key> = (0..10u8).map(|n| [n; 20]).collect();
    let complete = walk(&plan, &plan[..9], [&[], &[], &plan[9..]], &[]);
    assert_eq!((complete.compiled, complete.unsupported, complete.pending), (9, 1, 0), "nothing left to compile");
    let unsorted = [[3u8; 20], [1u8; 20], [2u8; 20]];
    assert_eq!(ordered(&unsorted).as_deref(), Some(&[[1u8; 20], [2u8; 20], [3u8; 20]][..]));
    assert_eq!(ordered(&[[1u8; 20], [1u8; 20]]), None, "a key listed twice");
}

#[test]
fn asked_games_are_listed_in_a_stable_order_with_the_size_of_those_held_back() {
    let asked: HashMap<String, Option<u64>> =
        [("zzz", None), ("bd2", Some(9)), ("hsr", None)].into_iter().map(|(id, held)| (id.to_string(), held)).collect();
    let json = ask_json(&asked);
    assert_eq!(json["gameIds"], json!(["bd2", "hsr", "zzz"]));
    assert_eq!(json["held"], json!([{ "gameId": "bd2", "bytes": 9 }]));
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("peebify-reach-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn launch(started_secs: u32, keys: std::ops::Range<u8>, micros: u32) -> Creates {
    Creates { started_secs, times: keys.map(|k| ([k; 20], micros)).collect() }
}

fn compiled(keys: std::ops::Range<u8>) -> HashSet<Key> {
    keys.map(|k| [k; 20]).collect()
}

#[test]
fn a_hundred_slow_first_creates_of_compiled_pipelines_mean_the_compile_missed_the_cache() {
    let warmed = compiled(0..200);
    assert_eq!(reach_verdict(&[launch(2_000, 0..120, 42_000)], 1_000_000, &warmed), Some((false, 42_000)));
    assert_eq!(reach_verdict(&[launch(2_000, 0..120, 5_000)], 1_000_000, &warmed), Some((true, 5_000)));
    assert_eq!(reach_verdict(&[launch(2_000, 0..100, 20_000)], 1_000_000, &warmed), Some((false, 20_000)), "20 ms counts");
    assert_eq!(reach_verdict(&[launch(2_000, 0..99, 42_000)], 1_000_000, &warmed), None, "too few to tell");
    let mixed = Creates { started_secs: 2_000, times: (0..120).map(|k| ([k; 20], if k < 70 { 600 } else { 90_000 })).collect() };
    assert_eq!(reach_verdict(&[mixed], 1_000_000, &warmed).map(|(reached, _)| reached), Some(true), "the median decides");
    let others = launch(2_000, 200..250, 90_000);
    assert_eq!(reach_verdict(&[others], 1_000_000, &warmed), None, "pipelines the compile never made don't count");
}

#[test]
fn a_launch_before_the_compile_ended_is_ignored_and_pipelines_seen_in_an_earlier_launch_do_not_count_again() {
    let warmed = compiled(0..250);
    let before = launch(999, 0..150, 90_000);
    assert_eq!(reach_verdict(&[before], 1_000_000, &warmed), None, "it started before the compile ended");
    let first = launch(2_000, 0..60, 90_000);
    let again = Creates { started_secs: 3_000, times: (0..60).chain(100..160).map(|k| ([k; 20], 1_000)).collect() };
    assert_eq!(reach_verdict(&[first, again], 1_000_000, &warmed), None, "the game made the first 60 itself last time");
    let sessions = [launch(2_000, 0..30, 90_000), launch(3_000, 30..60, 1_000), launch(4_000, 40..160, 3_000)];
    assert_eq!(reach_verdict(&sessions, 1_000_000, &warmed), Some((true, 3_000)), "only the 100 not made before count");
}

#[test]
fn the_times_file_is_started_over_only_when_it_holds_nothing_since_the_compile() {
    use peebify_helpers::shaders::session::{create_record, session_mark};
    let dir = scratch("creates");
    let path = dir.join(CREATES_NAME);
    assert_eq!(first_session_secs(&path), None, "no file");
    std::fs::write(&path, []).unwrap();
    assert_eq!(first_session_secs(&path), None, "nothing recorded yet");
    std::fs::write(&path, [session_mark(1_700), create_record(&[1; 20], 5)].concat()).unwrap();
    assert_eq!(first_session_secs(&path), Some(1_700));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn only_a_direct3d_12_game_on_nvidia_with_a_complete_compile_not_judged_yet_is_asked() {
    let state = GameState { api: "dx12".into(), complete_ms: Some(5_000), ..GameState::default() };
    assert_eq!(reach_compile(&state, true), Some(5_000));
    assert_eq!(reach_compile(&state, false), None, "not NVIDIA");
    assert_eq!(reach_compile(&GameState { api: "dx11".into(), ..state.clone() }, true), None);
    assert_eq!(
        reach_compile(&GameState { complete_ms: Some(status::COMPLETE_UNKNOWN), ..state.clone() }, true),
        None
    );
    assert_eq!(reach_compile(&GameState { complete_ms: None, ..state.clone() }, true), None);
    let missed = GameState { reach: Some(Reach { compile_ms: 5_000, reached: false }), ..state.clone() };
    assert_eq!(reach_compile(&missed, true), Some(5_000), "a miss is checked again, so a later launch can clear it");
    let judged = GameState { reach: Some(Reach { compile_ms: 5_000, reached: true }), ..state.clone() };
    assert_eq!(reach_compile(&judged, true), None, "a hit is final");
    let compiled_again = GameState { complete_ms: Some(9_000), ..judged };
    assert_eq!(reach_compile(&compiled_again, true), Some(9_000), "a later complete compile asks again");
}
