// ------------ Operation Queue ------------
// Lines up the heavy jobs (downloads, repairs, moves) so only one runs at a time, and lets a paused one park
// and resume later. Also logs transfer speed now and then so slow downloads are easy to spot in the logs.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::backend::system::host::{self, App};

mod board;
pub use board::{get_state, in_order, publish, publish_in_order, Phase, Update};
use board::{close_silent_job, sync_pending, Job, Live};

type JobFuture = Pin<Box<dyn Future<Output = Value> + Send + 'static>>;

const THROUGHPUT_LOG_INTERVAL: Duration = Duration::from_secs(60);
const THROUGHPUT_DROP_WINDOW: Duration = Duration::from_secs(10);
const MIB: f64 = 1024.0 * 1024.0;
const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

struct Transfer {
    game_id: String,
    kind: String,
    phase: Phase,
    since: Instant,
    bytes_then: f64,
    last_rate: f64,
    last_seen: Instant,
    last_bytes: f64,
    paused: bool,
    backgrounded: bool,
    moved: f64,
    active: Duration,
}

impl Transfer {
    // Starts tracking a game's transfer from the job's current byte count.
    fn new(job: &Job, paused: bool, backgrounded: bool, now: Instant) -> Self {
        Self {
            game_id: job.game_id.clone(),
            kind: job.kind.clone(),
            phase: job.phase,
            since: now,
            bytes_then: job.downloaded,
            last_rate: 0.0,
            last_seen: now,
            last_bytes: job.downloaded,
            paused,
            backgrounded,
            moved: 0.0,
            active: Duration::ZERO,
        }
    }

    // Adds the time since the last look to the active download time, unless paused or not downloading.
    fn settle(&mut self, now: Instant) {
        if self.phase == Phase::Downloading && !self.paused {
            self.active += now.saturating_duration_since(self.last_seen);
        }
        self.last_seen = now;
    }

    // Returns the rate and window to log when a minute passed, the speed fell sharply or pause flipped.
    fn observe(
        &mut self,
        job: &Job,
        paused: bool,
        backgrounded: bool,
        now: Instant,
    ) -> Option<(f64, Duration)> {
        self.settle(now);
        let same_stage = job.phase == self.phase && job.kind == self.kind;
        if same_stage && self.phase == Phase::Downloading && job.downloaded > self.last_bytes {
            self.moved += job.downloaded - self.last_bytes;
        }
        self.last_bytes = job.downloaded;
        let flipped = paused != self.paused || backgrounded != self.backgrounded;
        self.paused = paused;
        self.backgrounded = backgrounded;
        if !same_stage || job.downloaded < self.bytes_then {
            self.phase = job.phase;
            self.kind = job.kind.clone();
            self.since = now;
            self.bytes_then = job.downloaded;
            self.last_rate = 0.0;
            return None;
        }
        let elapsed = now.saturating_duration_since(self.since);
        let secs = elapsed.as_secs_f64();
        let rate = if secs > 0.0 {
            (job.downloaded - self.bytes_then) / secs / MIB
        } else {
            0.0
        };
        let dropped = self.last_rate > 0.0
            && elapsed >= THROUGHPUT_DROP_WINDOW
            && rate < self.last_rate * 0.1;
        if !(flipped || dropped || elapsed >= THROUGHPUT_LOG_INTERVAL) {
            return None;
        }
        self.since = now;
        self.bytes_then = job.downloaded;
        self.last_rate = rate;
        Some((rate, elapsed))
    }
}

struct TransferSummary {
    game_id: String,
    moved: f64,
    active: Duration,
}

static THROUGHPUT_LOG: Mutex<Vec<Transfer>> = Mutex::new(Vec::new());
static TRANSFER_SUMMARIES: Mutex<Vec<TransferSummary>> = Mutex::new(Vec::new());

// Logs a game's transfer speed now and then, and keeps a summary of the bytes moved when the job ends.
fn log_throughput(job: &Job, paused: bool, terminal: bool) {
    let now = Instant::now();
    let mut log_state = THROUGHPUT_LOG.lock();
    let idx = log_state.iter().position(|t| t.game_id == job.game_id);
    if terminal {
        if let Some(i) = idx {
            let mut transfer = log_state.remove(i);
            transfer.settle(now);
            if transfer.moved > 0.0 {
                let mut summaries = TRANSFER_SUMMARIES.lock();
                summaries.retain(|s| s.game_id != job.game_id);
                summaries.push(TransferSummary {
                    game_id: job.game_id.clone(),
                    moved: transfer.moved,
                    active: transfer.active,
                });
            }
        }
        return;
    }
    let backgrounded = crate::backend::system::window_manager::is_backgrounded();
    let Some(i) = idx else {
        log_state.push(Transfer::new(job, paused, backgrounded, now));
        return;
    };
    let Some((rate_mb, elapsed)) = log_state[i].observe(job, paused, backgrounded, now) else {
        return;
    };
    log::info!(
        "transfer: {} {} {} {:.2}/{:.2} GB at {rate_mb:.1} MB/s over {}s ({:.1}% done, paused={paused}, window backgrounded={backgrounded})",
        job.game_id,
        job.kind,
        job.phase.as_str(),
        job.downloaded / GIB,
        job.total / GIB,
        elapsed.as_secs(),
        job.percent
    );
}

// Drops a game's speed tracking and its saved transfer summary before a fresh job starts.
fn forget_transfer(game_id: &str) {
    THROUGHPUT_LOG.lock().retain(|t| t.game_id != game_id);
    TRANSFER_SUMMARIES.lock().retain(|s| s.game_id != game_id);
}

// Takes out a game's transfer summary so the finish line can report it, or None if nothing moved.
fn take_transfer_summary(game_id: &str) -> Option<TransferSummary> {
    let mut summaries = TRANSFER_SUMMARIES.lock();
    let i = summaries.iter().position(|s| s.game_id == game_id)?;
    Some(summaries.remove(i))
}

// Formats a duration as hours, minutes and seconds for the log, or tenths of a second when short.
fn format_elapsed(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs >= 3600 {
        format!("{}h{:02}m{:02}s", secs / 3600, secs % 3600 / 60, secs % 60)
    } else if secs >= 60 {
        format!("{}m{:02}s", secs / 60, secs % 60)
    } else {
        format!("{:.1}s", elapsed.as_secs_f64())
    }
}

// Tells in one word how a job ended for the log, with the error text when it failed.
fn outcome_of(result: &Value) -> String {
    if result.get("success") == Some(&Value::Bool(true)) {
        "completed".to_string()
    } else if is_deferred(result) {
        "deferred".to_string()
    } else if result.get("cancelled") == Some(&Value::Bool(true)) {
        "cancelled".to_string()
    } else if let Some(error) = result
        .get("error")
        .and_then(Value::as_str)
        .filter(|e| !e.is_empty())
    {
        format!("failed ({})", error.trim_end_matches('.'))
    } else if result.is_null() {
        "finished".to_string()
    } else {
        "failed".to_string()
    }
}

// Tells whether a job result says it was put off because something else was busy.
fn is_deferred(result: &Value) -> bool {
    result.get("deferredBusy").is_some_and(Value::is_string)
}

// Builds the log suffix with the bytes downloaded and the average speed, or nothing if none moved.
fn transfer_note(summary: Option<TransferSummary>) -> String {
    match summary {
        Some(s) if s.moved > 0.0 => {
            let secs = s.active.as_secs_f64();
            let avg = if secs > 0.0 { s.moved / secs / MIB } else { 0.0 };
            format!(
                ", downloaded {:.2} GB in {} (avg {avg:.1} MB/s)",
                s.moved / GIB,
                format_elapsed(s.active)
            )
        }
        _ => String::new(),
    }
}

type ResumeHook = Box<dyn Fn(&JobMeta) + Send + Sync>;

// ------------ Job Queue ------------
// The queue itself: what is running, what is waiting, and what is parked.
#[derive(Clone)]
pub struct JobMeta {
    pub id: u64,
    pub game_id: String,
    pub op_type: String,
    pub kind: String,
    pub was_paused: bool,
}

struct PendingJob {
    meta: JobMeta,
    run: JobFuture,
    tx: oneshot::Sender<Value>,
}

struct QueueState {
    seq: u64,
    current: Option<JobMeta>,
    pending: Vec<PendingJob>,
    parked: Vec<JobMeta>,
}

enum Pick {
    Fresh(usize),
    Resume(usize),
    Idle,
}

impl QueueState {
    // Returns the download, repair or move for this game that stops it from launching, if any.
    fn launch_blocker(&self, game_id: &str) -> Option<&str> {
        let blocks = |m: &&JobMeta| {
            m.game_id == game_id && matches!(m.op_type.as_str(), "download" | "repair" | "move")
        };
        self.current
            .iter()
            .chain(self.pending.iter().map(|j| &j.meta))
            .chain(self.parked.iter())
            .find(blocks)
            .map(|m| m.op_type.as_str())
    }

    // Tells whether a download for this game is running or parked, not counting queued ones.
    fn download_in_flight(&self, game_id: &str) -> bool {
        let is_download = |m: &JobMeta| m.game_id == game_id && m.op_type == "download";
        self.current.as_ref().is_some_and(is_download) || self.parked.iter().any(is_download)
    }

    // Tells whether a download for this game is running, parked or waiting in the queue.
    fn has_download_for(&self, game_id: &str) -> bool {
        self.download_in_flight(game_id)
            || self
                .pending
                .iter()
                .any(|j| j.meta.game_id == game_id && j.meta.op_type == "download")
    }

    // Moves the current job to the parked list if it is the given job, remembering whether it was paused.
    fn park(&mut self, job_id: u64, was_paused: bool) -> bool {
        if self.current.as_ref().map(|m| m.id) != Some(job_id) {
            return false;
        }
        let Some(mut meta) = self.current.take() else {
            return false;
        };
        log::info!(
            "Parking {} for {} (yielding to a prioritized op{}).",
            meta.op_type,
            meta.game_id,
            if was_paused { ", it was already paused" } else { "" }
        );
        meta.was_paused = was_paused;
        self.parked.push(meta);
        true
    }

    // Chooses the next job, preferring the newest parked one unless a prioritized pending job comes first.
    fn pick_next(&self, prefer_pending: bool) -> Pick {
        if let (true, Some(first)) = (prefer_pending, self.pending.first()) {
            return match self
                .parked
                .iter()
                .position(|m| m.game_id == first.meta.game_id)
            {
                Some(i) => Pick::Resume(i),
                None => Pick::Fresh(0),
            };
        }
        if let Some(last) = self.parked.len().checked_sub(1) {
            Pick::Resume(last)
        } else if !self.pending.is_empty() {
            Pick::Fresh(0)
        } else {
            Pick::Idle
        }
    }
}

pub struct OperationQueue {
    app: App,
    state: Mutex<QueueState>,
    on_resume_parked: Mutex<Option<ResumeHook>>,
}

impl OperationQueue {
    // Creates an empty queue with nothing running, waiting or parked.
    pub fn new(app: App) -> Arc<Self> {
        Arc::new(Self {
            app,
            state: Mutex::new(QueueState {
                seq: 0,
                current: None,
                pending: Vec::new(),
                parked: Vec::new(),
            }),
            on_resume_parked: Mutex::new(None),
        })
    }

    // Sets what runs when a parked job that was not paused becomes current again.
    pub fn set_resume_hook(&self, hook: impl Fn(&JobMeta) + Send + Sync + 'static) {
        *self.on_resume_parked.lock() = Some(Box::new(hook));
    }

    // Tells whether a job is running right now.
    pub fn is_busy(&self) -> bool {
        self.state.lock().current.is_some()
    }

    // Returns a copy of the running job's details, or None when idle.
    pub fn current_meta(&self) -> Option<JobMeta> {
        self.state.lock().current.clone()
    }

    // Tells whether this game has a job waiting in the queue, of the given type when one is named.
    pub fn has_pending(&self, game_id: &str, op_type: Option<&str>) -> bool {
        self.state.lock().pending.iter().any(|j| {
            j.meta.game_id == game_id && op_type.map(|t| j.meta.op_type == t).unwrap_or(true)
        })
    }

    // Tells whether this game has any job running, waiting or parked.
    pub fn has_job_for(&self, game_id: &str) -> bool {
        let state = self.state.lock();
        state.current.as_ref().is_some_and(|m| m.game_id == game_id)
            || state.pending.iter().any(|j| j.meta.game_id == game_id)
            || state.parked.iter().any(|m| m.game_id == game_id)
    }

    // Returns the job type that stops this game from launching, or None when it may launch.
    pub fn launch_blocker(&self, game_id: &str) -> Option<String> {
        self.state.lock().launch_blocker(game_id).map(str::to_string)
    }

    // Tells whether this game has a parked job.
    pub fn has_parked(&self, game_id: &str) -> bool {
        self.state.lock().parked.iter().any(|m| m.game_id == game_id)
    }

    // Tells whether a download for this game is running or parked.
    pub fn download_in_flight(&self, game_id: &str) -> bool {
        self.state.lock().download_in_flight(game_id)
    }

    // Tells whether a download for this game is running, parked or queued.
    pub fn has_download_for(&self, game_id: &str) -> bool {
        self.state.lock().has_download_for(game_id)
    }

    // Returns the running or parked job id and the job kind the status board should show for a game.
    fn live(&self, game_id: &str) -> Live {
        let state = self.state.lock();
        let running = state
            .current
            .iter()
            .chain(state.parked.iter())
            .find(|m| m.game_id == game_id);
        let queued = || state.pending.iter().map(|j| &j.meta).find(|m| m.game_id == game_id);
        Live {
            running: running.map(|m| m.id),
            kind: running.or_else(queued).map(|m| m.kind.clone()),
        }
    }

    // Queues a job and starts it when the queue is free, joining an existing download for the same game.
    pub fn enqueue(
        self: &Arc<Self>,
        game_id: &str,
        op_type: &str,
        kind: &str,
        run: JobFuture,
    ) -> oneshot::Receiver<Value> {
        let (tx, rx) = oneshot::channel();
        {
            let mut state = self.state.lock();
            if op_type == "download" && state.has_download_for(game_id) {
                drop(state);
                log::info!(
                    "A download for {game_id} is already running or queued, so the new request joins it."
                );
                let _ = tx.send(already_queued(game_id));
                return rx;
            }
            state.seq += 1;
            let meta = JobMeta {
                id: state.seq,
                game_id: game_id.to_string(),
                op_type: op_type.to_string(),
                kind: kind.to_string(),
                was_paused: false,
            };
            let will_wait = state.current.is_some() || !state.pending.is_empty();
            state.pending.push(PendingJob { meta, run, tx });
            if will_wait {
                log::info!(
                    "Queued {op_type} for {game_id} (position {}); waiting for current operation.",
                    state.pending.len()
                );
            }
        }
        self.emit_status();
        self.drain();
        rx
    }

    // Removes this game's waiting job and answers it as cancelled, returning false when none was queued.
    pub fn cancel_pending(&self, game_id: &str, op_type: Option<&str>) -> bool {
        let removed = {
            let mut state = self.state.lock();
            let idx = state.pending.iter().position(|j| {
                j.meta.game_id == game_id && op_type.map(|t| j.meta.op_type == t).unwrap_or(true)
            });
            idx.map(|i| state.pending.remove(i))
        };
        let Some(job) = removed else {
            return false;
        };
        log::info!(
            "Removed queued {} for {game_id} (cancelled while waiting).",
            job.meta.op_type
        );
        let _ = job.tx.send(json!({
            "success": false,
            "cancelled": true,
            "error": "Cancelled while queued.",
        }));
        self.emit_status();
        true
    }

    // Moves this game's waiting job to the front of the queue, returning false when it has none.
    pub fn prioritize(&self, game_id: &str) -> bool {
        let found = {
            let mut state = self.state.lock();
            match state.pending.iter().position(|j| j.meta.game_id == game_id) {
                None => false,
                Some(0) => true,
                Some(idx) => {
                    let job = state.pending.remove(idx);
                    state.pending.insert(0, job);
                    true
                }
            }
        };
        if found {
            self.emit_status();
        }
        found
    }

    // Parks the running job so the prioritized one can start, returning false if it is no longer current.
    pub fn park_current(self: &Arc<Self>, job_id: u64, was_paused: bool) -> bool {
        if !self.state.lock().park(job_id, was_paused) {
            return false;
        }
        self.emit_status();
        self.drain_next(true);
        true
    }

    // Starts the next job if nothing is running.
    fn drain(self: &Arc<Self>) {
        self.drain_next(false);
    }

    // Starts or resumes the next job and frees the slot when it ends, doing nothing while one is running.
    fn drain_next(self: &Arc<Self>, prefer_pending: bool) {
        enum Next {
            Fresh(JobMeta, JobFuture, oneshot::Sender<Value>),
            Resumed(JobMeta),
            Idle,
        }

        let next = {
            let mut state = self.state.lock();
            if state.current.is_some() {
                return;
            }
            match state.pick_next(prefer_pending) {
                Pick::Fresh(i) => {
                    let job = state.pending.remove(i);
                    state.current = Some(job.meta.clone());
                    Next::Fresh(job.meta, job.run, job.tx)
                }
                Pick::Resume(i) => {
                    let meta = state.parked.remove(i);
                    state.current = Some(meta.clone());
                    Next::Resumed(meta)
                }
                Pick::Idle => Next::Idle,
            }
        };

        match next {
            Next::Idle => self.emit_status(),
            Next::Resumed(meta) => {
                self.emit_status();
                if meta.was_paused {
                    log::info!(
                        "Parked {} for {} is current again and stays paused until it is resumed.",
                        meta.op_type,
                        meta.game_id
                    );
                } else {
                    log::info!("Resuming parked {} for {}.", meta.op_type, meta.game_id);
                    if let Some(hook) = self.on_resume_parked.lock().as_ref() {
                        hook(&meta);
                    }
                }
            }
            Next::Fresh(meta, run, tx) => {
                log::info!("Starting {} for {}.", meta.op_type, meta.game_id);
                forget_transfer(&meta.game_id);
                self.emit_status();
                let queue = Arc::clone(self);
                host::spawn(async move {
                    let started = Instant::now();
                    let result = run.await;
                    log::info!(
                        "Finished {} for {} (job #{}) in {}: {}{}.",
                        meta.op_type,
                        meta.game_id,
                        meta.id,
                        format_elapsed(started.elapsed()),
                        outcome_of(&result),
                        transfer_note(take_transfer_summary(&meta.game_id))
                    );
                    if !queue.has_pending(&meta.game_id, None) {
                        close_silent_job(&queue.app, &meta, &result);
                    }
                    let _ = tx.send(result);

                    let owned_slot = {
                        let mut state = queue.state.lock();
                        state.parked.retain(|m| m.id != meta.id);
                        if state.current.as_ref().map(|m| m.id) == Some(meta.id) {
                            state.current = None;
                            true
                        } else {
                            false
                        }
                    };
                    queue.emit_status();
                    if owned_slot {
                        queue.drain();
                    }
                });
            }
        }
    }

    // Sends the waiting and parked jobs to the status board and refreshes the tray menu.
    fn emit_status(&self) {
        let (pending, parked): (Vec<(String, String)>, Vec<String>) = {
            let state = self.state.lock();
            (
                state
                    .pending
                    .iter()
                    .map(|j| (j.meta.game_id.clone(), j.meta.kind.clone()))
                    .collect(),
                state.parked.iter().map(|m| m.game_id.clone()).collect(),
            )
        };
        sync_pending(&self.app, &pending, &parked);
        if let Some(state) = self.app.try_backend() {
            state.window.update_tray_menu();
        }
    }
}

// Returns the answer given when a download request joins one already running or queued.
pub fn already_queued(game_id: &str) -> Value {
    json!({
        "success": true,
        "alreadyQueued": true,
        "gameId": game_id,
    })
}

// ------------ Queue Tests ------------
// Covers how status updates are routed and how the queue picks the next job.
#[cfg(test)]
mod status_routing_tests;
