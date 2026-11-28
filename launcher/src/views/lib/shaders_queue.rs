// ------------ Shader Queue ------------
// The compile queue as the Shaders page reads it: each game's place in it, the head and the waiting list, the reorders
// shown before the backend answers, and the running compile's progress line.

use super::format::fmt_number;
use super::i18n::{t, tv, Arg};
use super::ipc_shaders::{
    ShaderGameStatus, ShaderJob, ShaderJobKind, ShaderPhase, ShaderQueueItem, ShaderQueueSource, ShaderQueueState,
    ShaderWaitingFor,
};
use super::shaders::{fmt_count, fmt_secs, memory_limit, percent_of, row_counts, stalled_minutes};

// ------------ Entries ------------
// A game's place in the queue, and which items compile.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShaderQueueEntry {
    pub kind: ShaderJobKind,
    pub source: ShaderQueueSource,
    pub running: bool,
    pub waiting_for: Option<ShaderWaitingFor>,
    pub position: usize,
}

// Returns a game's place in the queue with its kind, source and wait, or nothing when not queued.
pub fn queue_entry(queue: &ShaderQueueState, game_id: &str) -> Option<ShaderQueueEntry> {
    let index = queue.items.iter().position(|item| item.game_id == game_id)?;
    let item = &queue.items[index];
    Some(ShaderQueueEntry {
        kind: item.kind,
        source: item.source,
        running: item.running,
        waiting_for: item.waiting_for,
        position: index + 1,
    })
}

// Tells whether a queue item compiles, which a scan does only when a compile follows it.
pub fn compiles(item: &ShaderQueueItem) -> bool {
    item.kind != ShaderJobKind::Scan || item.then_compile
}

// Lists the games queued to compile, each once, in queue order.
pub fn queued_compile_ids(queue: &ShaderQueueState) -> Vec<&str> {
    let mut ids: Vec<&str> = Vec::new();
    for item in queue.items.iter().filter(|item| compiles(item)) {
        if !ids.contains(&item.game_id.as_str()) {
            ids.push(&item.game_id);
        }
    }
    ids
}

// ------------ Head And Waiting ------------
// The head is the item the queue names; everything else waits.

// Finds where the queue's named head sits in its items.
fn head_index(queue: &ShaderQueueState) -> Option<usize> {
    let head = queue.head.as_deref()?;
    queue.items.iter().position(|item| item.game_id == head)
}

// Returns the item at the head of the queue, or nothing when no head is named.
pub fn queue_head(queue: &ShaderQueueState) -> Option<&ShaderQueueItem> {
    head_index(queue).map(|index| &queue.items[index])
}

// Tells whether the queue holds items waiting for a start that has not been given.
pub fn waits_to_start(queue: &ShaderQueueState) -> bool {
    let waits = |item: &ShaderQueueItem| !item.running && item.source != ShaderQueueSource::Now;
    !queue.started && queue.items.iter().any(waits)
}

// Lists every queue item except the head.
pub fn queue_waiting(queue: &ShaderQueueState) -> Vec<&ShaderQueueItem> {
    let head = head_index(queue);
    queue.items.iter().enumerate().filter(|(index, _)| Some(*index) != head).map(|(_, item)| item).collect()
}

// Counts the waiting items that will compile.
pub fn waiting_compile_count(queue: &ShaderQueueState) -> usize {
    queue_waiting(queue).into_iter().filter(|item| compiles(item)).count()
}

// ------------ Reorders ------------
// What the queue looks like after a drag or a keyboard move, shown at once while the backend is asked.

// Moves one id to a new place in the list, leaving the list as it was when the id is absent.
pub fn reordered_ids(ids: &[String], id: &str, to_index: isize) -> Vec<String> {
    if !ids.iter().any(|x| x == id) {
        return ids.to_vec();
    }
    let mut next: Vec<String> = ids.iter().filter(|x| *x != id).cloned().collect();
    let at = to_index.clamp(0, next.len() as isize) as usize;
    next.insert(at, id.to_string());
    next
}

// Returns the queue with its waiting items in the given order behind the head, the unlisted ones last.
pub fn ordered_queue(queue: &ShaderQueueState, ids: &[String]) -> ShaderQueueState {
    let waiting = queue_waiting(queue);
    let listed = ids.iter().flat_map(|id| waiting.iter().filter(move |item| item.game_id == *id));
    let rest = waiting.iter().filter(|item| !ids.contains(&item.game_id));
    let items = queue_head(queue).into_iter().chain(listed.copied()).chain(rest.copied()).cloned().collect();
    ShaderQueueState { items, ..queue.clone() }
}

// Tells whether two queue states are the same in every field.
pub fn same_queue(a: &ShaderQueueState, b: &ShaderQueueState) -> bool {
    a == b
}

// ------------ Running Compile ------------
// The head's stage, counts, time left, speed and memory limit, or what holds it.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeadProgress {
    pub stage: String,
    pub text: String,
    pub percent: f64,
    pub counted: bool,
    pub left: String,
    pub rate: String,
    pub threads: String,
    pub threads_tip: String,
    pub held: bool,
    pub stalled: bool,
}

// Words the head's stage, what holds it first, then its scan, check, hand-off or compile.
fn head_stage(item: &ShaderQueueItem, job: Option<&ShaderJob>, held: bool) -> String {
    let scan = item.kind == ShaderJobKind::Scan;
    t(match job.map(|job| job.phase) {
        _ if held && item.waiting_for == Some(ShaderWaitingFor::Game) => "shaders.queue.pausedGame",
        _ if held && item.waiting_for == Some(ShaderWaitingFor::Disk) => "shaders.queue.pausedDisk",
        _ if held => "shaders.queue.paused",
        Some(ShaderPhase::Scanning) if scan => "shaders.queue.scanning",
        Some(ShaderPhase::Scanning) => "shaders.queue.checking",
        Some(ShaderPhase::Handing) => "shaders.queue.handing",
        Some(ShaderPhase::Compiling | ShaderPhase::Finishing) => "shaders.queue.compiling",
        _ if scan => "shaders.queue.scanning",
        _ => "shaders.queue.starting",
    })
}

// Words the head's percent and counts as files, hand-off or pipelines by the job's phase.
fn counted_text(job: Option<&ShaderJob>, stage: &str, percent: f64, done: f64, total: f64) -> String {
    let vars = [
        ("stage", Arg::Text(stage.to_string())),
        ("percent", Arg::Text(fmt_number(percent, 1, 1))),
        ("done", Arg::Text(fmt_count(done))),
        ("total", Arg::Text(fmt_count(total))),
    ];
    match job.map(|job| job.phase) {
        Some(ShaderPhase::Scanning) => tv("shaders.queue.progressFiles", &vars),
        Some(ShaderPhase::Handing) => tv("shaders.queue.progressHanding", &vars),
        _ => tv("shaders.queue.progressPipelines", &vars),
    }
}

// Gives the count values a plural message needs for one number.
fn many(n: f64) -> [(&'static str, Arg); 2] {
    [("count", Arg::Number(n)), ("n", Arg::Text(fmt_count(n)))]
}

// Builds the head's progress line with its stage, counts, time left, speed and memory limit.
pub fn head_progress(
    item: &ShaderQueueItem,
    job: Option<&ShaderJob>,
    paused: bool,
    game: Option<&ShaderGameStatus>,
) -> HeadProgress {
    let saved = game.filter(|_| job.is_none() && item.kind == ShaderJobKind::Compile).map(|g| row_counts(g, None));
    let total = saved.map_or_else(|| job.map_or(0.0, |job| job.total), |saved| saved.total);
    let done = saved.map_or_else(|| job.map_or(0.0, |job| job.done), |saved| saved.done);
    let percent = percent_of(done, total);
    let held = paused
        || matches!(item.waiting_for, Some(ShaderWaitingFor::Game | ShaderWaitingFor::Paused | ShaderWaitingFor::Disk));
    let stalled = stalled_minutes(job);
    let refused = job.and_then(|job| job.refused).unwrap_or(0.0);
    let skipped = job.and_then(|job| job.skipped).unwrap_or(0.0);
    let stage = head_stage(item, job, held);
    let mut parts = vec![if total > 0.0 { counted_text(job, &stage, percent, done, total) } else { stage.clone() }];
    if refused > 0.0 {
        parts.push(tv("shaders.queue.refused", &many(refused)));
    }
    if skipped > 0.0 {
        parts.push(tv("shaders.queue.crashSkipped", &many(skipped)));
    }
    if stalled > 0.0 {
        parts.push(tv("shaders.queue.stalled", &[("count", Arg::Number(stalled))]));
    }
    let limit = memory_limit(job, held);
    let measured = job.filter(|_| stalled == 0.0);
    let left = measured.filter(|job| job.eta > 0.0).map(|job| fmt_secs(job.eta)).unwrap_or_default();
    let rate = measured
        .filter(|job| job.rate > 0.0)
        .map(|job| tv("shaders.queue.rate", &[("rate", Arg::Text(fmt_count(job.rate.round())))]))
        .unwrap_or_default();
    let threads = limit.map_or_else(String::new, |limit| {
        tv(
            "shaders.queue.memoryLimit",
            &[("n", Arg::Text(fmt_count(limit.workers))), ("max", Arg::Text(fmt_count(limit.threads)))],
        )
    });
    let threads_tip = limit
        .map_or_else(String::new, |limit| tv("shaders.queue.memoryLimitTip", &[("count", Arg::Number(limit.workers))]));
    HeadProgress {
        stage,
        text: parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · "),
        percent,
        counted: total > 0.0,
        left,
        rate,
        threads,
        threads_tip,
        held,
        stalled: stalled > 0.0,
    }
}

#[cfg(test)]
mod tests;
