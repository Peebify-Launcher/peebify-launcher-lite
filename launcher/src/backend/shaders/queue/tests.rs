// ------------ Shader Queue Tests ------------
// Saving the queue, which items run and when (manual, now, background, idle), what holds the run back, reordering,
// removing and clearing, and the run state and finished list.

use crate::backend::shaders::outcome::Ended;
use super::*;

const QUIET: Conditions = Conditions { game_running: false, idle_long: false, idle_off: Vec::new(), on_battery: false };
const IDLE: Conditions = Conditions { game_running: false, idle_long: true, idle_off: Vec::new(), on_battery: false };

fn queue(items: &[(&str, Source)]) -> Queue {
    let mut queue = Queue::default();
    for (id, source) in items {
        queue.add(id, *source, Kind::Compile);
    }
    queue
}

fn ids(queue: &Queue) -> Vec<&str> {
    queue.items.iter().map(|i| i.game_id.as_str()).collect()
}

fn entry(id: &str, ended: Ended) -> Finished {
    Finished { at_ms: 1, ..Finished::now(id, ended) }
}

#[test]
fn a_save_waiting_its_turn_writes_the_queue_as_it_is_when_it_runs_and_the_last_save_writes_the_last_change() {
    let dir = std::env::temp_dir().join(format!("peebify-queue-turn-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join(QUEUE_FILE);
    let (turn, inner) = (Mutex::new(()), Mutex::new(Inner::default()));
    let games: Vec<&str> = game_profiles::shader_game_ids().take(2).collect();
    let saved = |file: &Path| {
        let mut saved: Vec<String> = ids(&load_queue(file)).into_iter().map(String::from).collect();
        saved.sort();
        saved
    };
    std::thread::scope(|scope| {
        let in_flight = turn.lock();
        let waiting = scope.spawn(|| save_queue_to(&turn, &inner, &file));
        add_to(&mut inner.lock(), games[0], Source::Manual, Kind::Compile);
        drop(in_flight);
        waiting.join().unwrap();
    });
    assert_eq!(saved(&file), vec![games[0].to_string()], "it writes the change made while it waited");
    add_to(&mut inner.lock(), games[1], Source::Manual, Kind::Compile);
    save_queue_to(&turn, &inner, &file);
    let mut both: Vec<String> = games.iter().map(|g| g.to_string()).collect();
    both.sort();
    assert_eq!(saved(&file), both, "a change followed at once by the exit save is on disk");
    save_queue_to(&turn, &inner, &file);
    assert_eq!(saved(&file), both, "a later save with nothing new leaves it as it is");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_queue_save_that_failed_is_tried_again_by_the_next_save() {
    let dir = std::env::temp_dir().join(format!("peebify-queue-retry-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let blocked = dir.join("not-a-folder");
    std::fs::write(&blocked, b"").unwrap();
    let (turn, inner) = (Mutex::new(()), Mutex::new(Inner::default()));
    let game = game_profiles::shader_game_ids().next().unwrap();
    add_to(&mut inner.lock(), game, Source::Manual, Kind::Compile);
    save_queue_to(&turn, &inner, &blocked.join(QUEUE_FILE));
    assert!(inner.lock().last_saved.is_empty(), "nothing was written");
    let file = dir.join(QUEUE_FILE);
    save_queue_to(&turn, &inner, &file);
    assert_eq!(ids(&load_queue(&file)), vec![game], "the same queue is written once the drive takes it");
    let _ = std::fs::remove_dir_all(&dir);
}

fn free(_: &str) -> Option<Wait> {
    None
}

fn plain(_: &Item) -> (Option<f64>, CacheSize) {
    (None, CacheSize::default())
}

fn finish(queue: &mut Queue, id: &str, keep: bool, entry: Option<Finished>) {
    let job = queue.get(id).map_or(0, |i| i.job);
    queue.finish(id, job, keep, false, entry);
}

#[test]
fn only_a_running_compile_turns_careful_and_a_stopped_one_stays_careful() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Background)]);
    assert!(!q.set_careful("a", true), "a waiting compile doesn't");
    q.begin("a");
    assert!(q.set_careful("a", true));
    assert!(!q.set_careful("a", true), "it already is");
    finish(&mut q, "a", true, None);
    assert!(
        q.get("a").is_some_and(|item| item.careful && !item.running),
        "a stopped careful compile stays careful"
    );
    assert!(matches!(q.add("a", Source::Now, Kind::Compile), Added::Promoted));
    assert!(q.get("a").is_some_and(|item| item.careful), "a plain compile asked for later doesn't undo it");
    q.begin("a");
    assert!(q.set_careful("a", false), "nothing owed any more, so it runs as a plain compile");
    let mut scans = Queue::default();
    scans.add("s", Source::Background, Kind::Scan);
    scans.begin("s");
    assert!(!scans.set_careful("s", true), "a scan never is");
    let old = r#"{"items":[{"gameId":"a","source":"now","kind":"compile","held":true}]}"#;
    let saved: Saved = serde_json::from_str(old).unwrap();
    assert!(!saved.items[0].careful, "a queue saved by an older Peebify loads as plain compiles");
}

#[test]
fn a_manual_item_runs_only_while_the_queue_is_started() {
    let mut q = queue(&[("a", Source::Manual)]);
    assert_eq!(q.next(&QUIET, free), None);
    assert_eq!(q.next(&IDLE, free), None);
    assert!(q.start());
    assert_eq!(q.next(&QUIET, free), Some("a".into()));
}

#[test]
fn a_now_item_runs_at_once_and_ahead_of_the_waiting_ones() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Background)]);
    q.add("c", Source::Now, Kind::Compile);
    assert_eq!(ids(&q), ["c", "a", "b"]);
    assert_eq!(q.next(&QUIET, free), Some("c".into()));
    q.begin("a");
    q.add("d", Source::Now, Kind::Compile);
    assert_eq!(ids(&q), ["a", "c", "d", "b"], "now items run in the order they were asked for");
    assert_eq!(q.next(&QUIET, free), None, "only one item runs at a time");
    finish(&mut q, "a", false, None);
    assert_eq!(q.next(&QUIET, free), Some("c".into()));
    q.add("b", Source::Now, Kind::Compile);
    assert_eq!(ids(&q), ["c", "d", "b"], "a promoted item joins the now items at their end");
}

#[test]
fn a_background_item_runs_when_the_pc_is_idle_or_while_the_queue_is_started() {
    let mut q = queue(&[("a", Source::Background)]);
    assert_eq!(q.next(&QUIET, free), None);
    assert_eq!(q.next(&IDLE, free), Some("a".into()));
    assert!(q.start());
    assert_eq!(q.next(&QUIET, free), Some("a".into()));
    let mut scans = Queue::default();
    scans.add("z", Source::Background, Kind::Scan);
    assert_eq!(scans.next(&QUIET, free), None, "a background scan waits for the PC to be idle too");
    assert_eq!(scans.next(&IDLE, free), Some("z".into()));
    let playing = Conditions { game_running: true, ..IDLE };
    assert_eq!(scans.next(&playing, free), None);
    scans.add("m", Source::Manual, Kind::Compile);
    assert!(scans.start());
    assert_eq!(scans.next(&QUIET, free), Some("z".into()), "or for the person's run");
}

#[test]
fn a_waiting_background_scan_says_it_waits_for_idle() {
    let mut q = Queue::default();
    q.add("z", Source::Background, Kind::Scan);
    let z = q.get("z").unwrap().clone();
    assert_eq!(q.blocker(&z, &QUIET), Some(Wait::Idle));
    assert_eq!(q.blocker(&z, &IDLE), None);
    let json = q.state_json(&QUIET, None, free, plain);
    let waiting = &json["items"][0];
    assert_eq!((waiting["kind"].as_str(), waiting["waitingFor"].as_str()), (Some("scan"), Some("idle")));
}

#[test]
fn a_settings_change_takes_out_background_work_unless_the_mode_is_when_idle_or_the_run_is_started() {
    assert!(leaves_queue(true, true, true, false, false), "the mode left when idle");
    assert!(!leaves_queue(true, true, true, true, false));
    assert!(!leaves_queue(true, true, true, false, true), "the person started the run");
    assert!(!leaves_queue(false, true, true, false, false), "a manual item stays");
    assert!(leaves_queue(false, false, true, true, true), "pre-compiling turned off");
    assert!(leaves_queue(false, true, false, true, true), "the game turned off");
    let mut q = Queue::default();
    q.add("scan", Source::Background, Kind::Scan);
    q.add("compile", Source::Background, Kind::Compile);
    q.add("manual", Source::Manual, Kind::Compile);
    let dropped = q.drop_waiting(|item| leaves_queue(item.source == Source::Background, true, true, false, false));
    assert_eq!(dropped, ["scan", "compile"]);
    assert_eq!(ids(&q), ["manual"]);
}

#[test]
fn a_running_game_or_a_pause_holds_everything_back() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Background)]);
    q.add("n", Source::Now, Kind::Compile);
    q.start();
    let playing = Conditions { game_running: true, ..IDLE };
    assert_eq!(q.next(&playing, free), None);
    assert!(q.set_paused(true));
    assert_eq!(q.next(&IDLE, free), None);
    assert!(q.set_paused(false));
    assert_eq!(q.next(&IDLE, free), Some("n".into()));
}

#[test]
fn a_blocked_game_is_passed_over_for_the_next_one() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual)]);
    q.start();
    assert_eq!(q.next(&QUIET, |id| (id == "a").then_some(Wait::Busy)), Some("b".into()));
}

#[test]
fn a_drag_reorder_keeps_unlisted_items_after_the_listed_ones_in_their_own_order() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual), ("c", Source::Manual), ("d", Source::Manual)]);
    let list = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(q.reorder(&list(&["c", "ghost", "a"])));
    assert_eq!(ids(&q), ["c", "a", "b", "d"]);
    assert!(!q.reorder(&list(&["c", "a"])));
    q.begin("d");
    assert!(q.reorder(&list(&["b", "d", "a"])));
    assert_eq!(ids(&q), ["d", "b", "a", "c"], "the running item stays first");
}

#[test]
fn a_waiting_item_is_removed_and_the_run_ends_when_none_are_left() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Background)]);
    q.start();
    assert!(q.remove("a").is_some());
    assert!(q.started());
    assert!(q.remove("b").is_some());
    assert!(!q.started(), "the run ends by itself");
    assert!(q.remove("b").is_none());
}

#[test]
fn clear_queue_keeps_the_running_item_a_paused_head_and_background_scans() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Background), ("c", Source::Now)]);
    q.add("s", Source::Background, Kind::Scan);
    q.add("m", Source::Manual, Kind::Scan);
    q.start();
    q.begin("a");
    assert_eq!(q.clear(None), ["c", "b", "m"]);
    assert_eq!(ids(&q), ["a", "s"]);
    assert!(q.started(), "the run goes on while its item runs");
    let mut paused = queue(&[("a", Source::Manual), ("b", Source::Manual)]);
    paused.start();
    paused.begin("a");
    paused.set_paused(true);
    finish(&mut paused, "a", true, None);
    assert_eq!(paused.clear(None), ["b"]);
    assert_eq!(ids(&paused), ["a"], "the paused head stays");
    assert!(Queue::default().clear(None).is_empty());
}

#[test]
fn removing_a_list_of_games_skips_the_running_one_and_those_not_listed() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual), ("c", Source::Manual)]);
    q.add("s", Source::Background, Kind::Scan);
    q.begin("a");
    let list = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(q.clear(Some(&list(&["a", "c", "s", "ghost"]))), ["c", "s"]);
    assert_eq!(ids(&q), ["a", "b"]);
    assert!(q.clear(Some(&[])).is_empty());
}

#[test]
fn pausing_keeps_the_stopped_item_first_and_resuming_lets_it_run_again() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual)]);
    q.start();
    q.begin("a");
    assert!(q.set_paused(true));
    finish(&mut q, "a", true, None);
    assert_eq!(ids(&q), ["a", "b"]);
    let a = q.get("a").unwrap().clone();
    assert!(!a.running);
    assert_eq!(q.blocker(&a, &QUIET), Some(Wait::Paused));
    assert_eq!(q.next(&QUIET, free), None);
    q.set_paused(false);
    assert_eq!(q.next(&QUIET, free), Some("a".into()));
}

#[test]
fn nothing_pauses_unless_a_run_is_going() {
    let mut q = queue(&[("a", Source::Manual)]);
    assert!(!q.set_paused(true));
    assert_eq!(q.next(&IDLE, free), None);
}

#[test]
fn an_item_something_else_interrupted_earlier_is_not_kept_first() {
    let mut q = queue(&[("a", Source::Background), ("b", Source::Manual)]);
    q.begin("a");
    finish(&mut q, "a", true, None);
    assert_eq!(q.state_json(&QUIET, None, free, plain)["head"], Value::Null);
    let list = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert!(q.reorder(&list(&["b", "a"])));
    assert_eq!(ids(&q), ["b", "a"]);
}

#[test]
fn the_paused_head_stays_first_through_reorders_and_now_requests() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual), ("c", Source::Manual)]);
    q.start();
    q.begin("a");
    q.set_paused(true);
    finish(&mut q, "a", true, None);
    assert_eq!(q.state_json(&QUIET, None, free, plain)["head"], "a");
    let list = |ids: &[&str]| ids.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    q.reorder(&list(&["c", "b"]));
    assert_eq!(ids(&q), ["a", "c", "b"], "the page sends the waiting items without the head");
    assert!(q.reorder(&list(&["b", "c"])));
    assert_eq!(ids(&q), ["a", "b", "c"]);
    q.add("n", Source::Now, Kind::Compile);
    q.add("c", Source::Now, Kind::Compile);
    assert_eq!(ids(&q), ["a", "n", "c", "b"]);
    let (at, item) = q.remove("b").unwrap();
    q.restore(0, item);
    assert_eq!(ids(&q)[0], "a", "an item put back after a launch never goes above the head");
    assert_eq!(at, 3);
    q.set_paused(false);
    assert_eq!(q.next(&QUIET, free), Some("a".into()), "Resume runs the head");
}

#[test]
fn an_item_stopped_for_a_game_stays_queued_and_waits_for_it() {
    let mut q = queue(&[("a", Source::Background)]);
    q.begin("a");
    finish(&mut q, "a", true, None);
    let a = q.get("a").unwrap().clone();
    let playing = Conditions { game_running: true, ..IDLE };
    assert_eq!(q.blocker(&a, &playing), Some(Wait::Game));
    assert_eq!(q.blocker(&a, &QUIET), Some(Wait::Idle));
    assert_eq!(q.blocker(&a, &IDLE), None);
}

#[test]
fn waiting_items_say_why_they_are_not_running() {
    let mut q = queue(&[("m", Source::Manual), ("b", Source::Background)]);
    let get = |q: &Queue, id: &str| q.get(id).unwrap().clone();
    assert_eq!(q.blocker(&get(&q, "m"), &IDLE), Some(Wait::Start));
    assert_eq!(q.blocker(&get(&q, "b"), &QUIET), Some(Wait::Idle));
    assert_eq!(q.blocker(&get(&q, "b"), &IDLE), None);
    q.start();
    let playing = Conditions { game_running: true, ..QUIET };
    assert_eq!(q.blocker(&get(&q, "m"), &playing), Some(Wait::Game));
    assert_eq!(q.blocker(&get(&q, "b"), &QUIET), None);
}

#[test]
fn an_item_behind_the_running_one_or_held_by_its_download_says_so() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual), ("c", Source::Manual)]);
    let get = |q: &Queue, id: &str| q.get(id).unwrap().clone();
    let downloading = |id: &str| (id == "c").then_some(Wait::Busy);
    assert_eq!(q.waiting_for(&get(&q, "b"), &QUIET, downloading), Some(Wait::Start), "a manual item before Start");
    q.start();
    q.begin("a");
    assert_eq!(q.waiting_for(&get(&q, "a"), &QUIET, downloading), None, "the running item doesn't wait");
    assert_eq!(q.waiting_for(&get(&q, "b"), &QUIET, downloading), Some(Wait::Turn));
    assert_eq!(q.waiting_for(&get(&q, "c"), &QUIET, downloading), Some(Wait::Busy));
    let playing = Conditions { game_running: true, ..QUIET };
    assert_eq!(q.waiting_for(&get(&q, "c"), &playing, downloading), Some(Wait::Game));
    q.set_paused(true);
    assert_eq!(q.waiting_for(&get(&q, "c"), &playing, downloading), Some(Wait::Paused));
    let idle = queue(&[("z", Source::Background)]);
    let z = get(&idle, "z");
    assert_eq!(idle.waiting_for(&z, &QUIET, free), Some(Wait::Idle), "a background compile outside idle");
    assert_eq!(idle.waiting_for(&z, &IDLE, free), Some(Wait::Turn));
}

#[test]
fn an_item_held_back_says_whether_it_is_turned_off_busy_or_waiting_for_a_card() {
    let mut q = queue(&[("off", Source::Manual), ("busy", Source::Manual), ("card", Source::Manual), ("d", Source::Manual)]);
    q.start();
    let held = |id: &str| match id {
        "off" => Some(Wait::Disabled),
        "busy" => Some(Wait::Busy),
        "card" => Some(Wait::NoCard),
        _ => None,
    };
    let get = |q: &Queue, id: &str| q.get(id).unwrap().clone();
    assert_eq!(q.waiting_for(&get(&q, "off"), &QUIET, held), Some(Wait::Disabled));
    assert_eq!(q.waiting_for(&get(&q, "busy"), &QUIET, held), Some(Wait::Busy));
    assert_eq!(q.waiting_for(&get(&q, "card"), &QUIET, held), Some(Wait::NoCard));
    assert_eq!(q.next(&QUIET, held), Some("d".into()), "only the item nothing holds back runs");
    let json = q.state_json(&QUIET, None, held, plain);
    let waits: Vec<_> = (0..4).map(|at| json["items"][at]["waitingFor"].as_str().map(str::to_string)).collect();
    assert_eq!(waits, [Some("disabled".into()), Some("busy".into()), Some("noCard".into()), Some("turn".into())]);
    let playing = Conditions { game_running: true, ..QUIET };
    assert_eq!(q.waiting_for(&get(&q, "card"), &playing, held), Some(Wait::Game), "a running game is said first");
}

#[test]
fn the_page_is_told_whether_the_persons_run_is_started_not_whether_something_runs() {
    let mut now = queue(&[("n", Source::Now)]);
    now.begin("n");
    assert_eq!(now.state_json(&QUIET, None, free, plain)["started"], false, "only a now item runs");
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual)]);
    q.start();
    q.begin("a");
    finish(&mut q, "a", true, None);
    let playing = Conditions { game_running: true, ..QUIET };
    let waits = |json: &Value| [0, 1].map(|at| json["items"][at]["waitingFor"].as_str().map(str::to_string));
    let json = q.state_json(&playing, None, |id| (id == "b").then_some(Wait::Busy), plain);
    assert_eq!(json["started"], true, "a started run that waits for a game");
    assert_eq!(waits(&json), [Some("game".into()), Some("game".into())]);
    let json = q.state_json(&QUIET, None, |id| (id == "b").then_some(Wait::Busy), plain);
    assert_eq!(waits(&json), [Some("turn".into()), Some("busy".into())]);
}

#[test]
fn the_finished_list_is_newest_first_capped_and_one_entry_per_game() {
    let mut q = Queue::default();
    for n in 0..FINISHED_KEEP + 10 {
        q.record(entry(&format!("g{n}"), Ended::Done));
    }
    assert_eq!(q.finished.len(), FINISHED_KEEP);
    assert_eq!(q.finished[0].game_id, format!("g{}", FINISHED_KEEP + 9));
    q.record(entry("g59", Ended::Failed));
    assert_eq!(q.finished.len(), FINISHED_KEEP);
    assert_eq!(q.finished[0].ended, Ended::Failed);
    q.add("g59", Source::Manual, Kind::Compile);
    assert!(q.finished.iter().all(|f| f.game_id != "g59"), "queueing a game again clears its old entry");
}

#[test]
fn finishing_an_item_records_it_and_removes_it() {
    let mut q = queue(&[("a", Source::Now)]);
    q.begin("a");
    finish(&mut q, "a", false, Some(entry("a", Ended::Unsupported)));
    assert!(ids(&q).is_empty());
    assert_eq!(q.finished[0].ended, Ended::Unsupported);
}

#[test]
fn adding_again_promotes_the_source_and_a_compile_replaces_a_scan() {
    let mut q = Queue::default();
    assert!(matches!(q.add("a", Source::Background, Kind::Scan), Added::New));
    assert!(matches!(q.add("a", Source::Background, Kind::Scan), Added::Same));
    assert!(matches!(q.add("a", Source::Manual, Kind::Compile), Added::Promoted));
    assert_eq!(q.get("a").map(|i| (i.source, i.kind)), Some((Source::Manual, Kind::Compile)));
    assert!(matches!(q.add("a", Source::Background, Kind::Scan), Added::Same));
    assert_eq!(q.get("a").map(|i| i.kind), Some(Kind::Compile));
    q.add("b", Source::Manual, Kind::Compile);
    assert!(matches!(q.add("b", Source::Now, Kind::Compile), Added::Promoted));
    assert_eq!(ids(&q), ["b", "a"]);
    q.begin("b");
    assert!(matches!(q.add("b", Source::Now, Kind::Compile), Added::Same));
}

#[test]
fn a_request_for_a_running_background_item_promotes_it_so_it_is_not_yielded() {
    let mut q = Queue::default();
    q.add("a", Source::Background, Kind::Compile);
    q.begin("a");
    assert!(matches!(q.add("a", Source::Background, Kind::Compile), Added::Same));
    assert!(matches!(q.add("a", Source::Manual, Kind::Compile), Added::Promoted));
    assert_eq!(q.get("a").map(|i| i.source), Some(Source::Manual));
    assert!(matches!(q.add("a", Source::Now, Kind::Compile), Added::Promoted));
    assert_eq!(q.get("a").map(|i| i.source), Some(Source::Now));
    assert!(matches!(q.add("a", Source::Manual, Kind::Compile), Added::Same), "a source never goes down");
}

#[test]
fn moving_up_a_running_background_compile_restarts_it_once_at_full_speed() {
    let mut q = Queue::default();
    q.add("a", Source::Background, Kind::Compile);
    let job = q.begin("a").unwrap().job;
    assert!(matches!(q.add("a", Source::Now, Kind::Compile), Added::Promoted));
    let (bg, now, manual) = (Source::Background, Source::Now, Source::Manual);
    assert!(promotion_restarts(bg, now, q.started(), true, None), "still preparing, or no speed yet");
    assert!(promotion_restarts(bg, now, false, true, Some(31.0)));
    assert!(!promotion_restarts(bg, now, false, true, Some(20.0)), "it ends soon anyway");
    assert!(!promotion_restarts(bg, now, false, false, None), "already at full speed");
    assert!(!promotion_restarts(bg, manual, false, true, None), "it would wait for Start");
    assert!(promotion_restarts(bg, manual, true, true, None));
    q.finish("a", job, true, false, None);
    assert_eq!(q.next(&QUIET, |_| None).as_deref(), Some("a"), "the kept item runs again straight away");
    q.begin("a");
    let source = q.get("a").map(|i| i.source).unwrap();
    assert_eq!(source, Source::Now);
    assert!(!promotion_restarts(source, Source::Now, true, true, None), "a restart happens once");
}

#[test]
fn a_scan_request_never_touches_an_item_that_compiles() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Background), ("c", Source::Manual)]);
    assert!(matches!(q.add("b", Source::Now, Kind::Scan), Added::Same));
    assert_eq!(ids(&q), ["a", "b", "c"]);
    assert_eq!(q.get("b").map(|i| (i.source, i.kind)), Some((Source::Background, Kind::Compile)));
    q.begin("c");
    assert!(matches!(q.add("c", Source::Now, Kind::Scan), Added::Same));
    assert_eq!(q.get("c").map(|i| i.source), Some(Source::Manual));
    let mut scans = Queue::default();
    scans.add("s", Source::Background, Kind::Scan);
    assert!(matches!(scans.add("s", Source::Now, Kind::Scan), Added::Promoted));
}

#[test]
fn a_job_that_was_replaced_cannot_remove_the_item_that_took_its_place() {
    let mut q = queue(&[("a", Source::Manual)]);
    let job = q.begin("a").unwrap().job;
    q.remove("a");
    q.add("a", Source::Manual, Kind::Compile);
    q.finish("a", job, false, false, Some(entry("a", Ended::Stopped)));
    assert_eq!(ids(&q), ["a"], "the new item stays");
    assert!(q.finished.is_empty());
    let again = q.begin("a").unwrap().job;
    assert_ne!(again, job);
    q.finish("a", again, true, false, None);
    assert!(!q.get("a").unwrap().running);
    let gone = q.remove("a");
    assert!(gone.is_some());
    q.finish("a", again, false, false, Some(entry("a", Ended::Stopped)));
    assert_eq!(q.finished.len(), 1, "a stopped job whose item was taken out is still listed");
}

#[test]
fn an_item_taken_out_for_a_launch_goes_back_to_its_place_with_its_source() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Manual), ("c", Source::Background)]);
    let (at, item) = q.remove("b").unwrap();
    assert_eq!(at, 1);
    q.restore(at, item);
    assert_eq!(ids(&q), ["a", "b", "c"]);
    assert_eq!(q.get("b").map(|i| (i.source, i.kind)), Some((Source::Manual, Kind::Compile)));
    let (_, item) = q.remove("a").unwrap();
    q.begin("c");
    q.restore(0, item);
    assert_eq!(ids(&q), ["c", "a", "b"], "never above the running item");
    let (at, item) = q.remove("b").unwrap();
    q.add("b", Source::Now, Kind::Compile);
    assert!(matches!(q.restore(at, item), Added::Same));
}

#[test]
fn a_run_with_only_now_items_left_ends() {
    let mut q = queue(&[("a", Source::Manual)]);
    q.add("n", Source::Now, Kind::Compile);
    q.start();
    q.begin("a");
    finish(&mut q, "a", false, None);
    assert!(!q.started());
    assert_eq!(q.next(&QUIET, free), Some("n".into()));
}

#[test]
fn the_state_the_page_reads_lists_items_with_why_they_wait() {
    let mut q = queue(&[("a", Source::Manual), ("b", Source::Background)]);
    q.begin("a");
    q.record(entry("z", Ended::Scanned));
    let sized = CacheSize { bytes: Some(1), estimate: Some(30), growth: Some(20), capped: true };
    let json = q.state_json(&QUIET, None, free, |item| match item.game_id.as_str() {
        "a" => (Some(10.0), sized),
        _ => plain(item),
    });
    assert_eq!((&json["items"][0]["cacheBytes"], &json["items"][0]["cacheEstimate"]), (&json!(1), &json!(30)));
    assert_eq!((&json["items"][0]["cacheGrowth"], &json["items"][1]["cacheGrowth"]), (&json!(20), &Value::Null));
    assert_eq!((&json["items"][0]["cacheCapped"], &json["items"][1]["cacheCapped"]), (&json!(true), &json!(false)));
    assert_eq!(json["started"], false);
    assert_eq!(json["paused"], false);
    assert_eq!(json["totalEstimateSecs"], 10.0);
    assert_eq!(json["items"][0]["running"], true);
    assert_eq!(json["items"][0]["waitingFor"], Value::Null);
    assert_eq!(json["items"][1]["source"], "background");
    assert_eq!(json["items"][1]["waitingFor"], "idle");
    assert_eq!(json["items"][1]["estimateSecs"], Value::Null);
    assert_eq!(json["finished"][0]["outcome"], "scanned");
    let held = q.state_json(&QUIET, Some(("a", Wait::Paused)), free, plain);
    assert_eq!((&held["items"][0]["running"], &held["items"][0]["waitingFor"]), (&json!(true), &json!("paused")));
    assert_eq!(held["items"][1]["waitingFor"], "idle", "only the suspended item reads as paused");
    assert_eq!(q.state_json(&QUIET, Some(("b", Wait::Paused)), free, plain)["items"][1]["waitingFor"], "idle");
    let short = q.state_json(&QUIET, Some(("a", Wait::Disk)), free, plain);
    assert_eq!(short["items"][0]["waitingFor"], "disk", "a compile held for disk space says so");
}

#[test]
fn an_item_is_picked_exactly_when_nothing_blocks_it() {
    assert!(Source::Background < Source::Manual && Source::Manual < Source::Now, "a source is promoted upwards");
    let flags = [(false, false), (false, true), (true, false), (true, true)];
    for source in [Source::Background, Source::Manual, Source::Now] {
        for kind in [Kind::Compile, Kind::Scan] {
            let triples = flags.iter().flat_map(|a| [false, true].map(|b| (*a, b)));
            for ((game_running, idle_compile), on_battery) in triples {
                for (started, paused) in flags {
                    let c = Conditions { game_running, idle_long: idle_compile, idle_off: Vec::new(), on_battery };
                    let mut q = Queue::default();
                    q.add("a", source, kind);
                    q.started = started;
                    q.paused = paused;
                    let item = q.get("a").unwrap().clone();
                    let allowed = match source {
                        Source::Now => true,
                        Source::Manual => started,
                        Source::Background => started || (idle_compile && !on_battery),
                    };
                    let runs = allowed && !paused && !game_running;
                    let case = format!("{source:?} {kind:?} {c:?} started {started} paused {paused}");
                    assert_eq!(q.blocker(&item, &c).is_none(), runs, "{case}");
                    assert_eq!(q.next(&c, free).is_some(), runs, "{case}");
                    assert!(q.waiting_for(&item, &c, free).is_some(), "{case}");
                }
            }
        }
    }
}

#[test]
fn items_run_as_soon_as_the_game_closes_and_background_work_waits_while_on_battery() {
    let mut q = queue(&[("bd2", Source::Manual), ("hsr", Source::Manual), ("bg", Source::Background)]);
    q.add("now", Source::Now, Kind::Compile);
    let get = |q: &Queue, id: &str| q.get(id).unwrap().clone();
    let playing = Conditions { game_running: true, ..IDLE };
    assert_eq!(q.blocker(&get(&q, "bg"), &playing), Some(Wait::Game));
    assert_eq!(q.blocker(&get(&q, "bg"), &IDLE), None, "nothing to wait for once it closed");
    q.start();
    assert_eq!(q.waiting_for(&get(&q, "bd2"), &playing, free), Some(Wait::Game));
    assert_eq!(q.waiting_for(&get(&q, "hsr"), &IDLE, free), Some(Wait::Turn));
    assert_eq!(q.next(&IDLE, free), Some("now".into()));
    q.remove("now");
    assert_eq!(q.next(&IDLE, free), Some("bd2".into()));
    let battery = Conditions { on_battery: true, ..IDLE };
    assert_eq!(q.blocker(&get(&q, "bg"), &battery), None, "the person's run goes on on battery");
    q.started = false;
    assert_eq!(q.waiting_for(&get(&q, "bg"), &battery, free), Some(Wait::Battery));
    assert_eq!(q.waiting_for(&get(&q, "bg"), &Conditions { on_battery: true, ..QUIET }, free), Some(Wait::Battery));
    assert_eq!(q.state_json(&battery, None, free, plain)["items"][2]["waitingFor"], "battery");
}

#[test]
fn a_background_compile_runs_when_idle_only_while_the_setting_is_when_idle_and_a_scan_runs_either_way() {
    let mut q = queue(&[("bd2", Source::Background), ("hsr", Source::Background)]);
    let others_ask = Conditions { idle_off: vec!["hsr".into()], ..IDLE };
    assert_eq!(q.next(&others_ask, free), Some("bd2".into()));
    let bd2_off = Conditions { idle_off: vec!["bd2".into()], ..IDLE };
    assert_eq!(q.next(&bd2_off, free), Some("hsr".into()));
    assert_eq!(q.blocker(&q.get("bd2").unwrap().clone(), &bd2_off), Some(Wait::Idle));
    assert_eq!(q.next(&Conditions { idle_off: vec!["bd2".into()], ..QUIET }, free), None, "not idle long enough");
    q.start();
    assert_eq!(q.next(&bd2_off, free), Some("bd2".into()), "the person's run takes it anyway");
    let mut scans = Queue::default();
    scans.add("s", Source::Background, Kind::Scan);
    let all_off = Conditions { idle_off: vec!["s".into()], ..IDLE };
    assert_eq!(scans.next(&all_off, free), Some("s".into()), "a scan compiles nothing, so it runs when idle");
    assert_eq!(scans.next(&Conditions { idle_off: vec!["s".into()], ..QUIET }, free), None);
}

#[test]
fn compile_now_for_several_games_queues_them_in_order_behind_the_now_items_already_waiting() {
    let mut inner = Inner::default();
    inner.queue.add("m", Source::Manual, Kind::Compile);
    inner.queue.add("n", Source::Now, Kind::Compile);
    assert!(add_now(&mut inner, &["c", "a", "b"]));
    assert_eq!(ids(&inner.queue), ["n", "c", "a", "b", "m"]);
    assert!(!add_now(&mut inner, &["a"]), "already asked for");
    assert!(add_now(&mut inner, &["m", "z"]));
    assert_eq!(ids(&inner.queue), ["n", "c", "a", "b", "m", "z"], "a promoted item joins the end of the now items");
    inner.queue.add("bg", Source::Background, Kind::Compile);
    assert!(matches!(inner.queue.add("bg", Source::Background, Kind::Compile), Added::Same), "a trigger adds it once");
}

#[test]
fn a_compile_asked_for_during_the_games_scan_runs_right_after_it() {
    let mut q = queue(&[("a", Source::Manual)]);
    q.add("s", Source::Background, Kind::Scan);
    let job = q.begin("s").unwrap().job;
    assert!(matches!(q.add("s", Source::Background, Kind::Scan), Added::Same), "a scan request changes nothing");
    assert!(matches!(q.add("s", Source::Now, Kind::Compile), Added::Promoted));
    assert!(matches!(q.add("s", Source::Now, Kind::Compile), Added::Same));
    assert!(matches!(q.add("s", Source::Now, Kind::Scan), Added::Same), "it compiles now");
    let json = &q.state_json(&QUIET, None, free, plain)["items"][0];
    assert_eq!((json["kind"].as_str(), json["thenCompile"].as_bool()), (Some("scan"), Some(true)));
    q.finish("s", job, false, false, Some(entry("s", Ended::Scanned)));
    let s = q.get("s").unwrap().clone();
    assert_eq!((s.kind, s.source, s.running, s.then_compile), (Kind::Compile, Source::Now, false, false));
    assert_eq!(ids(&q), ["s", "a"], "first among the waiting items");
    assert!(q.finished.is_empty(), "it is still queued");
    assert_eq!(q.next(&QUIET, free), Some("s".into()));
}

#[test]
fn a_compile_that_follows_a_scan_goes_when_the_scan_is_dropped_or_removed() {
    let mut dropped = Queue::default();
    dropped.add("s", Source::Background, Kind::Scan);
    let job = dropped.begin("s").unwrap().job;
    dropped.add("s", Source::Manual, Kind::Compile);
    dropped.finish("s", job, false, true, Some(entry("s", Ended::Stopped)));
    assert!(dropped.get("s").is_none(), "a settings change took it out");
    let mut removed = Queue::default();
    removed.add("s", Source::Background, Kind::Scan);
    let job = removed.begin("s").unwrap().job;
    removed.add("s", Source::Manual, Kind::Compile);
    removed.remove("s");
    removed.finish("s", job, false, true, Some(entry("s", Ended::Stopped)));
    assert!(removed.get("s").is_none());
    let mut stopped = Queue::default();
    stopped.add("s", Source::Background, Kind::Scan);
    let job = stopped.begin("s").unwrap().job;
    stopped.add("s", Source::Manual, Kind::Compile);
    stopped.finish("s", job, true, false, None);
    let s = stopped.get("s").unwrap();
    assert!(s.then_compile && s.kind == Kind::Scan, "a stop for a game keeps the scan and the compile after it");
}

#[test]
fn the_queue_is_saved_and_loads_without_its_run_state() {
    let mut q = queue(&[("bd2", Source::Manual), ("gone", Source::Background)]);
    q.add("hsr", Source::Now, Kind::Scan);
    q.add("arknights", Source::Manual, Kind::Compile);
    q.record(entry("re1999", Ended::Done));
    q.record(entry("gone", Ended::Failed));
    q.record(entry("hsr", Ended::Scanned));
    q.start();
    q.begin("bd2");
    q.set_paused(true);
    q.add("hsr", Source::Now, Kind::Compile);
    let round_trip = |q: &Queue, known: fn(&str) -> bool| {
        let text = serde_json::to_string(&q.saved()).unwrap();
        Queue::from_saved(serde_json::from_str(&text).unwrap(), known)
    };
    let loaded = round_trip(&q, |id| id != "gone");
    assert_eq!(ids(&loaded), ["bd2", "hsr", "arknights"]);
    assert!(!loaded.started && !loaded.paused && loaded.head.is_none());
    assert!(loaded.items.iter().all(|i| !i.running && i.job == 0));
    assert_eq!(loaded.get("hsr").map(|i| (i.source, i.kind)), Some((Source::Now, Kind::Compile)));
    let finished: Vec<&str> = loaded.finished.iter().map(|f| f.game_id.as_str()).collect();
    assert_eq!(finished, ["hsr", "re1999"]);
    assert_eq!(loaded.finished[0].ended, Ended::Scanned);
    let empty = Queue::from_saved(serde_json::from_str("{}").unwrap(), |_| true);
    assert!(empty.items.is_empty() && empty.finished.is_empty());
}

#[test]
fn adding_games_by_hand_counts_only_the_ones_that_were_not_queued() {
    let mut inner = Inner::default();
    inner.queue.add("c", Source::Background, Kind::Compile);
    assert_eq!(add_manual(&mut inner, &["a", "b", "a"]), (2, true));
    assert_eq!(add_manual(&mut inner, &["a"]), (0, false), "nothing changed");
    assert_eq!(add_manual(&mut inner, &["c"]), (0, true), "a background item is promoted, not added");
    assert_eq!(inner.queue.get("c").map(|i| i.source), Some(Source::Manual));
    assert_eq!(ids(&inner.queue), ["c", "a", "b"]);
    inner.queue.add("s", Source::Background, Kind::Scan);
    inner.queue.begin("s");
    assert_eq!(add_manual(&mut inner, &["s"]), (1, true), "a compile after the running scan counts as added");
    assert_eq!(add_manual(&mut inner, &["s"]), (0, false));
}
