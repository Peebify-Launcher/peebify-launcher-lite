// ------------ Shader Queue Tests ------------
// The head and the waiting list, what counts as a compile, the reorders and the running compile's progress line.

use super::*;
use crate::views::lib::shaders::tests::{game, item, job, queue};

fn ids(queue: &ShaderQueueState) -> Vec<String> {
    queue.items.iter().map(|item| item.game_id.clone()).collect()
}

fn strings(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

fn running(game_id: &str) -> ShaderQueueItem {
    ShaderQueueItem { running: true, waiting_for: None, ..item(game_id) }
}

fn state() -> ShaderQueueState {
    ShaderQueueState { head: Some("a".into()), ..queue(vec![running("a"), item("b"), item("c"), item("d")]) }
}

// ------------ Head And Waiting ------------

#[test]
fn keeps_the_running_item_out_of_the_waiting_list() {
    let state = state();
    assert_eq!(queue_head(&state), Some(&running("a")));
    assert_eq!(queue_waiting(&state).iter().map(|i| i.game_id.as_str()).collect::<Vec<_>>(), ["b", "c", "d"]);
    let entry = ShaderQueueEntry {
        kind: ShaderJobKind::Compile,
        source: ShaderQueueSource::Manual,
        running: false,
        waiting_for: Some(ShaderWaitingFor::Start),
        position: 3,
    };
    assert_eq!(queue_entry(&state, "c"), Some(entry));
    assert_eq!(queue_entry(&state, "zzz"), None);
}

#[test]
fn counts_only_compile_items_as_queued_for_compiling_and_a_scan_that_compiles_after_it() {
    let scan = |id: &str, then_compile| ShaderQueueItem { kind: ShaderJobKind::Scan, then_compile, ..item(id) };
    let mixed = queue(vec![scan("a", false), item("b"), item("c")]);
    assert_eq!(queued_compile_ids(&mixed), ["b", "c"]);
    let then = queue(vec![scan("a", true), scan("b", false)]);
    assert_eq!(queued_compile_ids(&then), ["a"]);
    assert_eq!(waiting_compile_count(&then), 1);
    assert_eq!(queue_entry(&mixed, "a").map(|e| e.kind), Some(ShaderJobKind::Scan));
    assert_eq!(queue_entry(&mixed, "c").map(|e| e.kind), Some(ShaderJobKind::Compile));
}

#[test]
fn treats_a_paused_first_item_as_the_head_and_counts_only_compiles_as_waiting() {
    let first = ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Paused), ..item("a") };
    let scan = ShaderQueueItem { kind: ShaderJobKind::Scan, ..item("b") };
    let paused = ShaderQueueState { paused: true, head: Some("a".into()), ..queue(vec![first, scan, item("c")]) };
    assert_eq!(queue_head(&paused).map(|i| i.game_id.as_str()), Some("a"));
    assert_eq!(waiting_compile_count(&paused), 1);
    assert_eq!(queue_head(&queue(vec![item("a")])), None);
}

#[test]
fn takes_the_head_the_queue_names_not_a_guess_from_why_the_first_item_waits() {
    let waiting = |id: &str| ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Game), ..item(id) };
    let waits = ShaderQueueState { started: true, ..queue(vec![waiting("a"), waiting("b")]) };
    assert_eq!(queue_head(&waits), None);
    assert_eq!(queue_waiting(&waits).len(), 2);
    let named = ShaderQueueState { head: Some("a".into()), ..waits.clone() };
    assert_eq!(queue_head(&named).map(|i| i.game_id.as_str()), Some("a"));
    assert_eq!(queue_waiting(&named).iter().map(|i| i.game_id.as_str()).collect::<Vec<_>>(), ["b"]);
    assert_eq!(queue_head(&ShaderQueueState { head: Some("zzz".into()), ..waits }), None);
}

#[test]
fn offers_compile_queue_only_while_the_run_isnt_started_and_something_besides_a_now_item_waits() {
    let from = |source, waiting_for, running| ShaderQueueItem { source, waiting_for, running, ..item("a") };
    let idle = from(ShaderQueueSource::Background, Some(ShaderWaitingFor::Idle), false);
    assert!(waits_to_start(&queue(vec![item("a")])));
    assert!(waits_to_start(&queue(vec![idle])));
    assert!(!waits_to_start(&ShaderQueueState { started: true, ..queue(vec![item("a")]) }));
    assert!(!waits_to_start(&queue(vec![from(ShaderQueueSource::Now, Some(ShaderWaitingFor::Turn), false)])));
    assert!(!waits_to_start(&queue(vec![from(ShaderQueueSource::Background, None, true)])));
    assert!(!waits_to_start(&ShaderQueueState::default()));
}

// ------------ Reorders ------------

#[test]
fn orders_by_a_list_ignoring_unknown_ids_and_keeping_unlisted_items_after_the_listed_ones() {
    assert_eq!(ids(&ordered_queue(&state(), &strings(&["d", "x", "b"]))), ["a", "d", "b", "c"]);
    let waiting = strings(&["b", "c", "d"]);
    assert_eq!(reordered_ids(&waiting, "d", 0), ["d", "b", "c"]);
    assert_eq!(reordered_ids(&waiting, "b", 2), ["c", "d", "b"]);
    assert_eq!(reordered_ids(&waiting, "b", -1), ["b", "c", "d"]);
    assert_eq!(reordered_ids(&strings(&["b", "c"]), "zzz", 1), ["b", "c"]);
}

// ------------ Running Compile ------------

#[test]
fn puts_the_memory_limit_beside_a_running_compiles_progress_only_while_it_holds_threads_back() {
    let head = running("bd2");
    let note = |j: ShaderJob, paused| head_progress(&head, Some(&j), paused, None).threads;
    let limited = ShaderJob { done: 5.0, total: 50.0, workers: Some(4.0), threads: Some(32.0), ..job() };
    assert_eq!(note(limited.clone(), false), "memory limit: 4 of 32 threads");
    assert_eq!(note(ShaderJob { workers: Some(32.0), ..limited.clone() }, false), "");
    assert_eq!(note(ShaderJob { done: 5.0, total: 50.0, ..job() }, false), "");
    assert_eq!(note(limited.clone(), true), "");
    let waiting = ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Game), ..running("bd2") };
    let held =
        head_progress(&waiting, Some(&ShaderJob { workers: Some(4.0), threads: Some(32.0), ..job() }), false, None);
    assert_eq!([held.threads.as_str(), held.threads_tip.as_str()], ["", ""]);
    assert!(!head_progress(&head, Some(&limited), false, None).threads_tip.is_empty());
}

#[test]
fn says_a_compile_that_hasnt_moved_for_a_minute_has_no_progress_instead_of_a_speed_and_a_time_left() {
    let head = running("bd2");
    let at = |j: ShaderJob| head_progress(&head, Some(&j), false, None);
    let stuck = at(ShaderJob { done: 5.0, total: 50.0, rate: 0.1, eta: 450.0, stalled_secs: Some(179.0), ..job() });
    assert!(stuck.text.contains("No progress for 2 min"), "{}", stuck.text);
    assert_eq!((stuck.left.as_str(), stuck.rate.as_str(), stuck.stalled), ("", "", true));
    assert!(at(ShaderJob { done: 5.0, total: 50.0, stalled_secs: Some(60.0), ..job() }).text.contains("for 1 min"));
    let moving = at(ShaderJob { done: 5.0, total: 50.0, rate: 10.0, eta: 4.5, refused: Some(3.0), ..job() });
    assert!(moving.text.contains("3 refused"), "{}", moving.text);
    assert_eq!((moving.left.is_empty(), moving.rate.as_str(), moving.stalled), (false, "10/s", false));
}

#[test]
fn keeps_a_paused_heads_numbers_from_its_game_once_its_job_has_ended() {
    let paused = ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Paused), ..item("bd2") };
    let kept_from = ShaderGameStatus { items: 80.0, compiled: 20.0, ..game() };
    let kept = head_progress(&paused, None, true, Some(&kept_from));
    assert_eq!((kept.percent, kept.counted, kept.held), (25.0, true, true));
    assert!(kept.text.contains("20 of 80 pipelines"), "{}", kept.text);
    assert!(!head_progress(&paused, None, true, None).counted);
}

#[test]
fn names_the_running_compiles_stage_and_counts_what_it_can() {
    let head = running("bd2");
    let compiling = head_progress(&head, Some(&ShaderJob { done: 25.0, total: 100.0, ..job() }), false, None);
    assert_eq!(
        (compiling.stage.clone(), compiling.percent, compiling.counted, compiling.held),
        (t("shaders.queue.compiling"), 25.0, true, false)
    );
    assert!(compiling.text.contains("25 of 100 pipelines"), "{}", compiling.text);
    let scan_head = ShaderQueueItem { kind: ShaderJobKind::Scan, ..running("bd2") };
    let scan_job =
        ShaderJob { kind: ShaderJobKind::Scan, phase: ShaderPhase::Scanning, done: 3.0, total: 4.0, ..job() };
    let scanning = head_progress(&scan_head, Some(&scan_job), false, None);
    assert_eq!(scanning.stage, t("shaders.queue.scanning"));
    assert!(scanning.text.contains("3 of 4 files"), "{}", scanning.text);
    let checking = ShaderJob { phase: ShaderPhase::Scanning, done: 1.0, total: 2.0, ..job() };
    assert_eq!(head_progress(&head, Some(&checking), false, None).stage, t("shaders.queue.checking"));
    let moving = ShaderJob { done: 5.0, total: 50.0, rate: 10.0, eta: 4.5, ..job() };
    let paused = head_progress(&head, Some(&moving), true, None);
    assert_eq!(
        (paused.stage.clone(), paused.held, paused.left.clone(), paused.rate.as_str()),
        (t("shaders.queue.paused"), true, fmt_secs(4.5), "10/s"),
        "a paused compile keeps its last time left and speed"
    );
    let waiting = ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Game), ..running("bd2") };
    let held = head_progress(&waiting, Some(&ShaderJob { done: 5.0, total: 50.0, ..job() }), false, None);
    assert_eq!(held.stage, t("shaders.queue.pausedGame"));
    let starting = head_progress(&head, None, false, None);
    assert_eq!(
        (starting.stage.clone(), starting.text.clone(), starting.counted, starting.percent),
        (t("shaders.queue.starting"), t("shaders.queue.starting"), false, 0.0)
    );
}
