// ------------ Operation Queue ------------
// Lines up the heavy jobs (downloads, repairs, moves) so only one runs at a time, lets a paused one park and resume
// later, and saves the download-type jobs so a restart picks them up again. Also logs transfer speed now and then.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::backend::system::fs_util;
use crate::backend::system::host::{self, App};
use crate::views::text::{has, t, tv, Arg};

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
    let backgrounded = crate::backend::system::window::is_backgrounded();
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
    pub restart: Option<Value>,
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

    // Tells whether this game has a job of the given type running, waiting or parked.
    pub fn has_op_for(&self, game_id: &str, op_type: &str) -> bool {
        let state = self.state.lock();
        let matches = |m: &JobMeta| m.game_id == game_id && m.op_type == op_type;
        state.current.as_ref().is_some_and(matches)
            || state.pending.iter().any(|j| matches(&j.meta))
            || state.parked.iter().any(matches)
    }

    // Tells whether this game has a job of any other type running, waiting or parked.
    pub fn has_job_besides(&self, game_id: &str, op_type: &str) -> bool {
        let state = self.state.lock();
        let other = |m: &JobMeta| m.game_id == game_id && m.op_type != op_type;
        state.current.as_ref().is_some_and(other)
            || state.pending.iter().any(|j| other(&j.meta))
            || state.parked.iter().any(other)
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
        restart: Option<Value>,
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
                restart,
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

    // Writes the download-type jobs to the saved queue file when they changed, never while the launcher is ending.
    pub fn save(&self) {
        if host::exiting() {
            return;
        }
        let Some(path) = SAVED_PATH.lock().clone() else {
            return;
        };
        let mut last = LAST_SAVED.lock();
        let (current, parked, pending) = {
            let state = self.state.lock();
            let pending: Vec<JobMeta> = state.pending.iter().map(|j| j.meta.clone()).collect();
            (state.current.clone(), state.parked.clone(), pending)
        };
        let current_paused = current
            .as_ref()
            .is_some_and(|m| BOARD.lock().jobs.iter().any(|j| j.game_id == m.game_id && j.paused));
        let restoring = RESTORING.lock().clone();
        let jobs = saved_jobs(current.as_ref().map(|m| (m, current_paused)), &parked, &pending, &restoring);
        let bytes = saved_file(&jobs);
        if last.as_deref() == Some(bytes.as_slice()) {
            return;
        }
        match fs_util::write_atomic(&path, &bytes) {
            Ok(()) => *last = Some(bytes),
            Err(e) => log::warn!("[queue] Could not save the download queue: {e}"),
        }
    }

    // Sends the waiting and parked jobs to the status board, saves the queue and refreshes the tray menu.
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
        self.save();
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

// ------------ Status Board ------------
// What the UI sees. Workers publish updates here and they are merged into one list of jobs sent to the frontend,
// so a late or stray event cannot bring a finished job back.

const EVENT: &str = "download-queue-state";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Queued,
    Downloading,
    Scanning,
    Verifying,
    Patching,
    Repairing,
    Extracting,
    Finalizing,
    Moving,
    Done,
    Cancelled,
    Deferred,
    Error,
}

impl Phase {
    // Returns the phase name the UI reads.
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Queued => "queued",
            Phase::Downloading => "downloading",
            Phase::Scanning => "scanning",
            Phase::Verifying => "verifying",
            Phase::Patching => "patching",
            Phase::Repairing => "repairing",
            Phase::Extracting => "extracting",
            Phase::Finalizing => "finalizing",
            Phase::Moving => "moving",
            Phase::Done => "done",
            Phase::Cancelled => "cancelled",
            Phase::Deferred => "deferred",
            Phase::Error => "error",
        }
    }

    // Tells whether the phase ends the job, as done, cancelled, deferred or error do.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Phase::Done | Phase::Cancelled | Phase::Deferred | Phase::Error
        )
    }
}

#[derive(Clone, Debug)]
pub struct Update {
    phase: Phase,
    kind: Option<String>,
    paused: bool,
    resumed: bool,
    warning: bool,
    waiting_network: bool,
    network_parked: bool,
    held_for_game: bool,
    checking: bool,
}

impl From<Phase> for Update {
    // Makes a plain update in this phase with no flags set.
    fn from(phase: Phase) -> Self {
        Self {
            phase,
            kind: None,
            paused: false,
            resumed: false,
            warning: false,
            waiting_network: false,
            network_parked: false,
            held_for_game: false,
            checking: false,
        }
    }
}

impl Update {
    // Makes a plain update in this phase with no flags set.
    pub fn new(phase: Phase) -> Self {
        phase.into()
    }

    // Returns the phase the update reports.
    pub fn phase(&self) -> Phase {
        self.phase
    }

    // Sets the activity kind the update shows, such as verify or update.
    pub fn kind(mut self, kind: impl Into<String>) -> Self {
        self.kind = Some(kind.into());
        self
    }

    // Marks whether the job is paused, which keeps its current stage on the board.
    pub fn paused(mut self, paused: bool) -> Self {
        self.paused = paused;
        self
    }

    // Marks the update as a resume, so the job goes on in the stage it was paused in.
    pub fn resumed(mut self) -> Self {
        self.resumed = true;
        self
    }

    // Tells whether the update is a resume.
    pub fn is_resumed(&self) -> bool {
        self.resumed
    }

    // Marks whether the job is checking files.
    pub fn checking(mut self, checking: bool) -> Self {
        self.checking = checking;
        self
    }

    // Marks whether a finished job should show a warning.
    pub fn warning(mut self, warning: bool) -> Self {
        self.warning = warning;
        self
    }

    // Marks whether the job is waiting for the network to come back.
    pub fn waiting_network(mut self, waiting: bool) -> Self {
        self.waiting_network = waiting;
        self
    }

    // Marks whether the job is parked until its server answers again.
    pub fn network_parked(mut self, parked: bool) -> Self {
        self.network_parked = parked;
        self
    }

    // Marks whether the job is held back because its game is running.
    pub fn held_for_game(mut self, held: bool) -> Self {
        self.held_for_game = held;
        self
    }
}

#[derive(Clone)]
struct Job {
    game_id: String,
    kind: String,
    base: String,
    phase: Phase,
    total: f64,
    downloaded: f64,
    percent: f64,
    speed: f64,
    network_speed: f64,
    disk_speed: f64,
    eta_secs: f64,
    paused: bool,
    error: Option<String>,
    error_code: Option<String>,
    message: Option<String>,
    warning: bool,
    parked: bool,
    waiting_network: bool,
    network_parked: bool,
    held_for_game: bool,
    checking: bool,
    cleaned: [f64; 4],
}

const CLEANED_KEYS: [&str; 4] = ["freedBytes", "freedFiles", "unknownBytes", "unknownFiles"];

impl Job {
    // Turns the job into the JSON the UI reads, with its clean-up counts.
    fn to_json(&self) -> Value {
        let mut job = json!({
            "id": self.game_id,
            "gameId": self.game_id,
            "kind": self.kind,
            "baseKind": self.base,
            "phase": self.phase.as_str(),
            "total": self.total,
            "downloaded": self.downloaded,
            "percent": self.percent,
            "speed": self.speed,
            "networkSpeed": self.network_speed,
            "diskSpeed": self.disk_speed,
            "etaSecs": self.eta_secs,
            "paused": self.paused,
            "error": self.error,
            "errorCode": self.error_code,
            "message": self.message,
            "warning": self.warning,
            "parked": self.parked,
            "waitingNetwork": self.waiting_network,
            "networkParked": self.network_parked,
            "heldForGame": self.held_for_game,
            "checking": self.checking,
        });
        for (key, value) in CLEANED_KEYS.iter().zip(self.cleaned) {
            job[*key] = json!(value);
        }
        job
    }
}

#[derive(Default)]
struct Live {
    running: Option<u64>,
    kind: Option<String>,
}

struct Board {
    jobs: Vec<Job>,
    emitted: Vec<Job>,
    ended: Vec<(String, u64)>,
}

static EMITTING: Mutex<()> = Mutex::new(());
static BOARD: Mutex<Board> = Mutex::new(Board {
    jobs: Vec::new(),
    emitted: Vec::new(),
    ended: Vec::new(),
});

// Reads a finite number from the payload, keeping the previous value when it is missing.
fn num(payload: &Value, key: &str, prev: f64) -> f64 {
    payload
        .get(key)
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .unwrap_or(prev)
}

// Returns the trimmed message of a finished job, or None for any other phase or an empty message.
fn done_message(payload: &Value, phase: Phase) -> Option<String> {
    if phase != Phase::Done {
        return None;
    }
    payload
        .get("message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

// Returns the fixed kind a repair, move or uninstall event always shows, or None for downloads.
fn source_kind(source: &str) -> Option<&'static str> {
    match source {
        "repair-progress" => Some("repair"),
        "move-progress" => Some("move"),
        "uninstall-progress" => Some("uninstall"),
        _ => None,
    }
}

// Builds the job the board shows from an update, keeping a paused job's stage and earlier numbers.
fn resolve(
    prev: Option<&Job>,
    game_id: &str,
    source: &str,
    update: &Update,
    payload: &Value,
    live_kind: Option<&str>,
) -> Job {
    let terminal = update.phase.is_terminal();
    let held = prev.filter(|p| {
        (update.paused || update.resumed)
            && !terminal
            && !p.phase.is_terminal()
            && p.phase != Phase::Queued
    });
    let phase = held.map_or(update.phase, |p| p.phase);
    let fixed = source_kind(source);
    let base = [
        fixed,
        live_kind,
        prev.map(|p| p.base.as_str()),
        update.kind.as_deref(),
    ]
    .into_iter()
    .flatten()
    .find(|k| !k.is_empty())
    .unwrap_or("install")
    .to_string();
    let kind = match (fixed, held) {
        (Some(fixed), _) => fixed.to_string(),
        (None, Some(p)) => p.kind.clone(),
        (None, None) => update
            .kind
            .clone()
            .filter(|k| !k.is_empty())
            .unwrap_or_else(|| base.clone()),
    };
    let paused = update.paused && !terminal;
    Job {
        game_id: game_id.to_string(),
        kind,
        base,
        error: (phase == Phase::Error).then(|| {
            payload
                .get("error")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Operation failed")
                .to_string()
        }),
        error_code: payload
            .get("errorCode")
            .and_then(Value::as_str)
            .filter(|_| phase == Phase::Error)
            .map(str::to_string),
        message: done_message(payload, phase),
        warning: phase == Phase::Done && update.warning,
        phase,
        total: num(payload, "totalBytes", prev.map_or(0.0, |p| p.total)),
        downloaded: num(
            payload,
            "processedBytes",
            prev.map_or(0.0, |p| p.downloaded),
        ),
        percent: num(payload, "percentage", prev.map_or(0.0, |p| p.percent)),
        speed: num(payload, "speed", prev.map_or(0.0, |p| p.speed)),
        network_speed: num(payload, "networkSpeed", prev.map_or(0.0, |p| p.network_speed)),
        disk_speed: num(payload, "diskSpeed", prev.map_or(0.0, |p| p.disk_speed)),
        eta_secs: num(payload, "eta", prev.map_or(0.0, |p| p.eta_secs)),
        paused,
        parked: !terminal && prev.is_some_and(|p| p.parked),
        waiting_network: !terminal && !paused && update.waiting_network,
        network_parked: !terminal && !paused && update.waiting_network && update.network_parked,
        held_for_game: !terminal && !paused && update.held_for_game,
        checking: !terminal && !paused && update.checking,
        cleaned: CLEANED_KEYS.map(|key| if phase == Phase::Done { num(payload, key, 0.0) } else { 0.0 }),
    }
}

// Builds the jobs snapshot sent to the UI.
fn snapshot(jobs: &[Job]) -> Value {
    json!({ "jobs": jobs.iter().map(Job::to_json).collect::<Vec<_>>() })
}

// Tells whether two jobs look the same on screen, ignoring tiny speed and time changes.
fn looks_unchanged(a: &Job, b: &Job) -> bool {
    a.phase == b.phase
        && a.kind == b.kind
        && a.base == b.base
        && a.paused == b.paused
        && a.error == b.error
        && a.error_code == b.error_code
        && a.message == b.message
        && a.warning == b.warning
        && a.parked == b.parked
        && a.waiting_network == b.waiting_network
        && a.network_parked == b.network_parked
        && a.held_for_game == b.held_for_game
        && a.checking == b.checking
        && a.total == b.total
        && a.downloaded == b.downloaded
        && a.percent == b.percent
        && (a.speed - b.speed).abs() < 1.0
        && (a.network_speed - b.network_speed).abs() < 1.0
        && (a.disk_speed - b.disk_speed).abs() < 1.0
        && (a.eta_secs - b.eta_secs).abs() < 0.5
}

impl Board {
    // Tells whether an event may change the board, dropping late events for a job that already ended.
    fn admits(&mut self, game_id: &str, source: &str, terminal: bool, live: &Live) -> bool {
        let ended = self.ended.iter().position(|(g, _)| g == game_id);
        if terminal {
            if let Some(id) = live.running {
                match ended {
                    Some(i) => self.ended[i].1 = id,
                    None => self.ended.push((game_id.to_string(), id)),
                }
            }
            return true;
        }
        let Some(i) = ended else {
            return true;
        };
        if source == "uninstall-progress" {
            return true;
        }
        match live.running {
            Some(id) if id != self.ended[i].1 => {
                self.ended.remove(i);
                true
            }
            _ => false,
        }
    }

    // Applies an update to the board and returns the job with the snapshots to send, or None if dropped.
    fn apply(
        &mut self,
        game_id: &str,
        source: &str,
        update: &Update,
        payload: &Value,
        live: &Live,
    ) -> Option<(Job, Vec<Value>)> {
        let terminal = update.phase.is_terminal();
        if !self.admits(game_id, source, terminal, live) {
            log::debug!(
                "Dropped a late {source} event for {game_id} ({}) after its job ended.",
                update.phase.as_str()
            );
            return None;
        }
        let idx = self.jobs.iter().position(|j| j.game_id == game_id);
        let job = resolve(
            idx.map(|i| &self.jobs[i]),
            game_id,
            source,
            update,
            payload,
            live.kind.as_deref(),
        );
        let unchanged = !terminal
            && self
                .emitted
                .iter()
                .find(|j| j.game_id == game_id)
                .is_some_and(|last| looks_unchanged(&job, last));
        match idx {
            Some(i) => self.jobs[i] = job.clone(),
            None => self.jobs.push(job.clone()),
        }
        let snaps = if unchanged {
            Vec::new()
        } else if terminal {
            self.emitted.retain(|j| j.game_id != game_id);
            let with = snapshot(&self.jobs);
            self.jobs.retain(|j| j.game_id != game_id);
            vec![with, snapshot(&self.jobs)]
        } else {
            match self.emitted.iter().position(|j| j.game_id == game_id) {
                Some(i) => self.emitted[i] = job.clone(),
                None => self.emitted.push(job.clone()),
            }
            vec![snapshot(&self.jobs)]
        };
        Some((job, snaps))
    }

    // Tells whether this job left its game on the board without ever sending a final event.
    fn needs_closing(&self, game_id: &str, job_id: u64) -> bool {
        let ended_it = self
            .ended
            .iter()
            .any(|(g, id)| g == game_id && *id == job_id);
        !ended_it
            && self
                .jobs
                .iter()
                .any(|j| j.game_id == game_id && !j.phase.is_terminal())
    }

    // Takes a game's queued row off the board and tells whether there was one.
    fn forget_queued(&mut self, game_id: &str) -> bool {
        let queued = |j: &Job| j.game_id == game_id && j.phase == Phase::Queued;
        let before = self.jobs.len();
        self.jobs.retain(|j| !queued(j));
        self.emitted.retain(|j| !queued(j));
        before != self.jobs.len()
    }
}

// Sends a queue snapshot to the UI.
fn emit(app: &App, snap: Value) {
    let _ = app.emit(EVENT, snap);
}

// Returns the queue's live job for a game, or an empty one when the backend is not ready.
fn live_job(app: &App, game_id: &str) -> Live {
    app.try_backend()
        .map(|state| state.engine.queue.live(game_id))
        .unwrap_or_default()
}

// Takes the lock that keeps queue events going out in the order they were made.
pub fn in_order() -> parking_lot::MutexGuard<'static, ()> {
    EMITTING.lock()
}

// Publishes a job update for the game named in the payload, taking the order lock itself.
pub fn publish(app: &App, source: &str, update: impl Into<Update>, payload: Value) {
    publish_in_order(&in_order(), app, source, update, payload);
}

// Publishes a job update under an order lock the caller already holds, ignoring payloads without a game.
pub fn publish_in_order(
    _order: &parking_lot::MutexGuard<'static, ()>,
    app: &App,
    source: &str,
    update: impl Into<Update>,
    payload: Value,
) {
    let Some(game_id) = payload
        .get("gameId")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
    else {
        return;
    };
    let update = update.into();
    let live = live_job(app, &game_id);
    let was_paused = BOARD.lock().jobs.iter().any(|j| j.game_id == game_id && j.paused);
    let was_ended = BOARD.lock().jobs.iter().any(|j| j.game_id == game_id && j.phase.is_terminal());
    let Some((job, snaps)) = BOARD
        .lock()
        .apply(&game_id, source, &update, &payload, &live)
    else {
        return;
    };
    log_throughput(&job, job.paused, job.phase.is_terminal());
    for snap in snaps {
        emit(app, snap);
    }
    if job.phase.is_terminal() && !was_ended {
        toast_job(app, &job);
    }
    if let Some(state) = app.try_backend() {
        state.window.update_tray_tip();
    }
    if job.paused != was_paused && !job.phase.is_terminal() {
        save_queue(app);
    }
}

const TOASTED_DONE: [&str; 5] = ["install", "update", "repair", "move", "uninstall"];

// Shows a Windows toast for a job that finished or failed, worded as the notification center words it.
fn toast_job(app: &App, job: &Job) {
    use crate::backend::system::platform::{launch_link, notify, open_link, Toast};

    let kind = if job.base.is_empty() { job.kind.as_str() } else { job.base.as_str() };
    let done = job.phase == Phase::Done;
    let wanted = if done { TOASTED_DONE.contains(&kind) } else { job.phase == Phase::Error && kind != "predownload" };
    if !wanted {
        return;
    }
    let (title, body) = job_words(job, kind, done);
    let game = job.game_id.as_str();
    let playable = done && matches!(kind, "install" | "update");
    let page = if playable { "home" } else { "downloads" };
    let mut toast = Toast::new(format!("job-{game}"), title, body).opens(open_link(page, Some(game)));
    if playable {
        toast = toast.button(t("home.startBar.buttons.launch"), launch_link(game));
    }
    notify(app, toast);
}

// Gives the title and text for a finished or failed job from the language files.
fn job_words(job: &Job, kind: &str, done: bool) -> (String, String) {
    use crate::backend::library::game_profiles::{display_name, profile};

    let name = display_name(profile(&job.game_id));
    let vars = [("game", Arg::Text(name.to_string())), ("kind", Arg::Text(kind.to_string()))];
    let pick = |key: String, other: &str| tv(if has(&key) { &key } else { other }, &vars);
    if done {
        let text = job.message.clone().filter(|message| !message.is_empty());
        let text = text.unwrap_or_else(|| pick(format!("app.jobDone.text.{kind}"), "app.jobDone.textOther"));
        (pick(format!("app.jobDone.title.{kind}"), "app.jobDone.titleOther"), text)
    } else {
        let text = job.error.clone().filter(|error| !error.is_empty()).unwrap_or_else(|| t("common.genericError"));
        (pick(format!("app.jobFailed.title.{kind}"), "app.jobFailed.titleOther"), text)
    }
}

pub(crate) struct Headline {
    pub game_id: String,
    pub kind: String,
    pub percent: f64,
    pub paused: bool,
}

// Returns the job under way that the tray names: the first on the board that is neither waiting nor ended.
pub(crate) fn headline() -> Option<Headline> {
    let board = BOARD.lock();
    let job = board.jobs.iter().find(|j| !j.phase.is_terminal() && j.phase != Phase::Queued && !j.parked)?;
    let kind = if job.base.is_empty() { &job.kind } else { &job.base };
    Some(Headline { game_id: job.game_id.clone(), kind: kind.clone(), percent: job.percent, paused: job.paused })
}

// Counts the jobs on the board that have not ended.
pub(crate) fn jobs_left() -> usize {
    BOARD.lock().jobs.iter().filter(|j| !j.phase.is_terminal()).count()
}

// Returns the event source a job type reports its progress on.
fn source_of(op_type: &str) -> &'static str {
    match op_type {
        "repair" => "repair-progress",
        "move" => "move-progress",
        _ => "download-progress",
    }
}

// Builds the final update a job's result implies, as done, deferred, cancelled or error.
fn closing_update(meta: &JobMeta, result: &Value) -> (Update, Value) {
    let phase = if result.get("success") == Some(&Value::Bool(true)) {
        Phase::Done
    } else if is_deferred(result) {
        Phase::Deferred
    } else if result.get("cancelled") == Some(&Value::Bool(true)) {
        Phase::Cancelled
    } else {
        Phase::Error
    };
    let mut payload = json!({ "gameId": meta.game_id, "status": phase.as_str() });
    if phase == Phase::Error {
        payload["error"] = result.get("error").cloned().unwrap_or(Value::Null);
    }
    (Update::new(phase).kind(meta.kind.clone()), payload)
}

// Closes a job on the board that ended without its own final event, logging a warning.
fn close_silent_job(app: &App, meta: &JobMeta, result: &Value) {
    if !BOARD.lock().needs_closing(&meta.game_id, meta.id) {
        return;
    }
    let (update, payload) = closing_update(meta, result);
    log::warn!(
        "{} for {} (job #{}) ended without a final progress event, so it is shown as {}.",
        meta.op_type,
        meta.game_id,
        meta.id,
        update.phase().as_str()
    );
    publish(app, source_of(&meta.op_type), update, payload);
}

// Returns a queued board row for the game, of the given kind or install when none is named.
fn queued_job(game_id: &str, kind: &str) -> Job {
    let kind = if kind.is_empty() { "install" } else { kind };
    Job {
        game_id: game_id.to_string(),
        kind: kind.to_string(),
        base: kind.to_string(),
        phase: Phase::Queued,
        total: 0.0,
        downloaded: 0.0,
        percent: 0.0,
        speed: 0.0,
        network_speed: 0.0,
        disk_speed: 0.0,
        eta_secs: 0.0,
        paused: false,
        error: None,
        error_code: None,
        message: None,
        warning: false,
        parked: false,
        waiting_network: false,
        network_parked: false,
        held_for_game: false,
        checking: false,
        cleaned: [0.0; 4],
    }
}

// Adds waiting jobs to the board as queued and sets each job's parked flag.
fn merge_pending(jobs: &mut Vec<Job>, pending: &[(String, String)], parked: &[String]) {
    for (game_id, kind) in pending {
        if game_id.is_empty() || jobs.iter().any(|j| &j.game_id == game_id) {
            continue;
        }
        jobs.push(queued_job(game_id, kind));
    }
    for job in jobs.iter_mut() {
        job.parked = parked.contains(&job.game_id);
    }
}

// Brings the queued and parked jobs onto the board and sends the new snapshot.
pub fn sync_pending(app: &App, pending: &[(String, String)], parked: &[String]) {
    let _in_order = EMITTING.lock();
    let snap = {
        let mut board = BOARD.lock();
        merge_pending(&mut board.jobs, pending, parked);
        snapshot(&board.jobs)
    };
    emit(app, snap);
}

// Returns the current list of jobs on the status board.
pub async fn get_state() -> Result<Value, String> {
    Ok(crate::backend::ok_with(snapshot(&BOARD.lock().jobs)))
}

// ------------ Saved Queue ------------
// Installs, updates, pre-downloads and repairs are written to download-queue.json in the data folder on every change,
// so the next start queues them again in the same order. A job the user paused comes back paused.

const SAVED_FILE: &str = "download-queue.json";
const RESTORED_OPS: [&str; 3] = ["download", "predownload", "repair"];
const START_PAUSED: &str = "startPaused";

#[derive(Clone, Debug, PartialEq)]
pub struct SavedJob {
    pub game_id: String,
    pub op_type: String,
    pub kind: String,
    pub paused: bool,
    pub args: Value,
}

impl SavedJob {
    // Builds the saved form of a queued job, or nothing when its type is not restored or it has no restart arguments.
    fn of(meta: &JobMeta, paused: bool) -> Option<Self> {
        if !RESTORED_OPS.contains(&meta.op_type.as_str()) {
            return None;
        }
        let mut args = meta.restart.clone().filter(Value::is_object)?;
        if let Some(map) = args.as_object_mut() {
            map.remove(START_PAUSED);
        }
        Some(Self {
            game_id: meta.game_id.clone(),
            op_type: meta.op_type.clone(),
            kind: meta.kind.clone(),
            paused,
            args,
        })
    }

    // Turns the job into the JSON the saved queue file holds.
    fn to_json(&self) -> Value {
        json!({
            "gameId": self.game_id,
            "opType": self.op_type,
            "kind": self.kind,
            "paused": self.paused,
            "args": self.args,
        })
    }

    // Reads one job from the saved queue file, or nothing when it is malformed or of a type that is not restored.
    fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
        let op_type = text("opType").filter(|op| RESTORED_OPS.contains(&op.as_str()))?;
        Some(Self {
            game_id: text("gameId")?,
            kind: text("kind").unwrap_or_else(|| op_type.clone()),
            op_type,
            paused: value.get("paused") == Some(&Value::Bool(true)),
            args: value.get("args").filter(|args| args.is_object())?.clone(),
        })
    }

    // Tells whether the other job is the same type of job for the same game.
    fn same_as(&self, other: &SavedJob) -> bool {
        self.game_id == other.game_id && self.op_type == other.op_type
    }
}

static SAVED_PATH: Mutex<Option<std::path::PathBuf>> = Mutex::new(None);
static LAST_SAVED: Mutex<Option<Vec<u8>>> = Mutex::new(None);
static RESTORING: Mutex<Vec<SavedJob>> = Mutex::new(Vec::new());

// Adds the job to the list unless the list already holds the same type of job for its game.
fn push_unique(jobs: &mut Vec<SavedJob>, job: SavedJob) {
    if !jobs.iter().any(|j| j.same_as(&job)) {
        jobs.push(job);
    }
}

// Tells whether a waiting job was queued to start paused.
fn starts_paused(meta: &JobMeta) -> bool {
    meta.restart.as_ref().is_some_and(|r| r.get(START_PAUSED) == Some(&Value::Bool(true)))
}

// Lists the jobs to keep across a restart in run order: running, parked newest first, waiting, then not yet restored.
fn saved_jobs(
    current: Option<(&JobMeta, bool)>,
    parked: &[JobMeta],
    pending: &[JobMeta],
    restoring: &[SavedJob],
) -> Vec<SavedJob> {
    let queued = current
        .into_iter()
        .chain(parked.iter().rev().map(|m| (m, m.was_paused)))
        .chain(pending.iter().map(|m| (m, starts_paused(m))));
    let mut jobs = Vec::new();
    for job in queued.filter_map(|(meta, paused)| SavedJob::of(meta, paused)) {
        push_unique(&mut jobs, job);
    }
    for job in restoring {
        push_unique(&mut jobs, job.clone());
    }
    jobs
}

// Builds the saved queue file's contents.
fn saved_file(jobs: &[SavedJob]) -> Vec<u8> {
    let jobs: Vec<Value> = jobs.iter().map(SavedJob::to_json).collect();
    serde_json::to_vec_pretty(&json!({ "version": 1, "jobs": jobs })).unwrap_or_default()
}

// Reads the saved jobs from the stored file, skipping malformed ones and a second job of the same type for a game.
fn parse_saved(stored: Option<&Value>) -> Vec<SavedJob> {
    let listed = stored.and_then(|s| s.get("jobs")).and_then(Value::as_array).into_iter().flatten();
    let mut jobs = Vec::new();
    for value in listed {
        match SavedJob::from_json(value) {
            Some(job) => push_unique(&mut jobs, job),
            None => log::warn!("[queue] Skipped a saved job that could not be read: {value}"),
        }
    }
    jobs
}

// Reads the saved queue file, setting a damaged one aside and treating it as empty so start-up never stops on it.
fn read_saved(path: &std::path::Path) -> Vec<SavedJob> {
    match fs_util::read_json_store(path) {
        Ok(stored) => parse_saved(stored.as_ref()),
        Err(e) => {
            log::warn!("[queue] {e}, so no saved downloads are restored");
            Vec::new()
        }
    }
}

// Puts the jobs waiting to be restored on the board as queued, keeping each one's pause.
fn merge_restoring(jobs: &mut Vec<Job>, restoring: &[SavedJob]) {
    for saved in restoring {
        if jobs.iter().any(|j| j.game_id == saved.game_id) {
            continue;
        }
        let mut job = queued_job(&saved.game_id, &saved.kind);
        job.paused = saved.paused;
        jobs.push(job);
    }
}

// Reads the queue saved before the last exit, keeps its jobs for the restore and shows them as queued at once.
pub fn load_saved(dir: &std::path::Path) {
    let path = dir.join(SAVED_FILE);
    let jobs = read_saved(&path);
    if !jobs.is_empty() {
        let names: Vec<String> = jobs.iter().map(|j| format!("{} {}", j.kind, j.game_id)).collect();
        log::info!("[queue] {} saved job(s) wait to be restored: {}.", jobs.len(), names.join(", "));
    }
    *SAVED_PATH.lock() = Some(path);
    merge_restoring(&mut BOARD.lock().jobs, &jobs);
    *RESTORING.lock() = jobs;
}

// Deletes the saved queue file and forgets the jobs waiting to be restored.
pub fn wipe_saved() {
    RESTORING.lock().clear();
    *LAST_SAVED.lock() = None;
    if let Some(path) = SAVED_PATH.lock().as_ref() {
        match std::fs::remove_file(path) {
            Ok(()) => log::info!("[queue] Saved download queue cleared"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("[queue] Could not delete the saved download queue: {e}"),
        }
    }
}

// Saves the queue through the app's backend, doing nothing before it is ready.
fn save_queue(app: &App) {
    if let Some(state) = app.try_backend() {
        state.engine.queue.save();
    }
}

// Tells whether the game has a job running, waiting or parked in the live queue.
fn has_live_job(app: &App, game_id: &str) -> bool {
    app.try_backend().is_some_and(|state| state.engine.queue.has_job_for(game_id))
}

// Returns the first job still waiting to be restored, if any.
pub fn next_restoring() -> Option<SavedJob> {
    RESTORING.lock().first().cloned()
}

// Returns the game's job of that type still waiting to be restored, with its latest pause, if any.
pub fn restoring_job(game_id: &str, op_type: &str) -> Option<SavedJob> {
    RESTORING.lock().iter().find(|j| j.game_id == game_id && j.op_type == op_type).cloned()
}

// Takes a job off the restore list once it is queued or dropped, telling whether it was still there.
pub fn finish_restoring(game_id: &str, op_type: &str) -> bool {
    let mut list = RESTORING.lock();
    let before = list.len();
    list.retain(|j| !(j.game_id == game_id && j.op_type == op_type));
    before != list.len()
}

// Drops a saved job that no longer applies, logging why and clearing its queued row unless a live job holds the game.
pub fn drop_restored(app: &App, job: &SavedJob, reason: &str) {
    finish_restoring(&job.game_id, &job.op_type);
    log::info!("[queue] The saved {} for {} was not restored: {reason}.", job.kind, job.game_id);
    if !has_live_job(app, &job.game_id) {
        let _in_order = EMITTING.lock();
        let snap = {
            let mut board = BOARD.lock();
            board.forget_queued(&job.game_id).then(|| snapshot(&board.jobs))
        };
        if let Some(snap) = snap {
            emit(app, snap);
        }
    }
    save_queue(app);
}

// Takes a game's jobs of these types off the restore list when the user cancels them, telling whether there were any.
pub fn cancel_restoring(app: &App, game_id: &str, op_types: &[&str], source: &str) -> bool {
    let removed = {
        let mut list = RESTORING.lock();
        let before = list.len();
        list.retain(|j| !(j.game_id == game_id && op_types.contains(&j.op_type.as_str())));
        before != list.len()
    };
    if !removed {
        return false;
    }
    log::info!("[queue] The saved job for {game_id} was cancelled before it was restored.");
    if !has_live_job(app, game_id) {
        publish(app, source, Phase::Cancelled, json!({ "status": "Cancelled", "gameId": game_id, "percentage": 0 }));
    }
    save_queue(app);
    true
}

// Notes a pause or resume on a job still waiting to be restored and shows it, telling whether there was one.
pub fn pause_restoring(app: &App, game_id: &str, op_types: &[&str], paused: bool) -> bool {
    if has_live_job(app, game_id) {
        return false;
    }
    let found = {
        let mut list = RESTORING.lock();
        let mut found = false;
        for job in list.iter_mut().filter(|j| j.game_id == game_id && op_types.contains(&j.op_type.as_str())) {
            job.paused = paused;
            found = true;
        }
        found
    };
    if !found {
        return false;
    }
    {
        let _in_order = EMITTING.lock();
        let snap = {
            let mut board = BOARD.lock();
            for job in board.jobs.iter_mut().filter(|j| j.game_id == game_id && j.phase == Phase::Queued) {
                job.paused = paused;
            }
            snapshot(&board.jobs)
        };
        emit(app, snap);
    }
    save_queue(app);
    true
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::{closing_update, done_message, merge_pending, resolve, source_of, Board, *};

    // ------------ Queue Tests ------------
    // Covers how status updates are routed and how the queue picks the next job.

    fn live(running: Option<u64>, kind: Option<&str>) -> Live {
        Live {
            running,
            kind: kind.map(str::to_string),
        }
    }

    fn board() -> Board {
        Board {
            jobs: Vec::new(),
            emitted: Vec::new(),
            ended: Vec::new(),
        }
    }

    fn send(
        board: &mut Board,
        source: &str,
        update: impl Into<Update>,
        payload: Value,
        live: &Live,
    ) -> Option<Job> {
        board
            .apply("wuwa", source, &update.into(), &payload, live)
            .map(|(job, _)| job)
    }

    fn fresh(source: &str, update: impl Into<Update>, live_kind: Option<&str>) -> Job {
        resolve(None, "wuwa", source, &update.into(), &json!({}), live_kind)
    }

    #[test]
    fn phases_use_the_names_the_ui_reads() {
        let names: Vec<&str> = [
            Phase::Queued,
            Phase::Downloading,
            Phase::Scanning,
            Phase::Verifying,
            Phase::Patching,
            Phase::Repairing,
            Phase::Extracting,
            Phase::Finalizing,
            Phase::Moving,
            Phase::Done,
            Phase::Cancelled,
            Phase::Deferred,
            Phase::Error,
        ]
        .into_iter()
        .map(Phase::as_str)
        .collect();
        assert_eq!(
            names,
            [
                "queued",
                "downloading",
                "scanning",
                "verifying",
                "patching",
                "repairing",
                "extracting",
                "finalizing",
                "moving",
                "done",
                "cancelled",
                "deferred",
                "error"
            ]
        );
        assert!(Phase::Done.is_terminal() && Phase::Cancelled.is_terminal());
        assert!(Phase::Error.is_terminal() && !Phase::Queued.is_terminal());
        assert!(Phase::Deferred.is_terminal() && !Phase::Moving.is_terminal());
    }

    #[test]
    fn a_failure_word_in_the_status_never_ends_the_job() {
        let mut b = board();
        let running = live(Some(3), Some("update"));
        send(
            &mut b,
            "download-progress",
            Phase::Downloading,
            json!({ "status": "Downloading Patch 1.2" }),
            &running,
        );
        let job = send(
            &mut b,
            "download-progress",
            Phase::Scanning,
            json!({ "status": "Patch download failed, switching to a full download..." }),
            &running,
        )
        .expect("event accepted");
        assert_eq!(job.phase, Phase::Scanning);
        assert_eq!((job.kind.as_str(), job.base.as_str()), ("update", "update"));
        assert!(job.error.is_none());
        assert_eq!(b.jobs.len(), 1, "the job stays on the board");

        let job = send(
            &mut b,
            "download-progress",
            Phase::Downloading,
            json!({ "status": "Error correction failed, cancelled and completed" }),
            &running,
        )
        .expect("event accepted");
        assert_eq!(job.phase, Phase::Downloading);
        assert_eq!(job.base, "update");
    }

    #[test]
    fn a_cancelled_cleanup_ends_as_cancelled_under_its_own_kind() {
        let mut b = board();
        let running = live(Some(4), Some("cleanup"));
        let finalizing = send(
            &mut b,
            "download-progress",
            Phase::Finalizing,
            json!({ "status": super::super::engine::status::CLEANING_UP }),
            &running,
        )
        .expect("event accepted");
        assert_eq!((finalizing.kind.as_str(), finalizing.base.as_str()), ("cleanup", "cleanup"));
        let (job, snaps) = b
            .apply(
                "wuwa",
                "download-progress",
                &Phase::Cancelled.into(),
                &json!({ "status": "Cancelled", "error": "Clean-up aborted" }),
                &running,
            )
            .expect("event accepted");
        assert_eq!(job.phase, Phase::Cancelled);
        assert!(job.error.is_none());
        assert_eq!(snaps[0]["jobs"][0]["phase"], json!("cancelled"));
        assert_eq!(snaps[0]["jobs"][0]["kind"], json!("cleanup"));
        assert_eq!(snaps[1]["jobs"], json!([]));
        assert_eq!(outcome_of(&json!({ "success": false, "cancelled": true })), "cancelled");
    }

    #[test]
    fn a_repair_scan_shows_as_verifying() {
        let mut b = board();
        let job = send(
            &mut b,
            "repair-progress",
            super::super::engine::SCAN_PHASE,
            json!({ "status": super::super::engine::status::VALIDATING }),
            &live(Some(5), Some("repair")),
        )
        .expect("event accepted");
        assert_eq!(job.phase.as_str(), "verifying");
        assert_eq!((job.kind.as_str(), job.base.as_str()), ("repair", "repair"));
    }

    #[test]
    fn a_paused_job_keeps_its_stage_and_a_resume_goes_on_in_it() {
        let mut b = board();
        let running = live(Some(6), Some("update"));
        send(
            &mut b,
            "download-progress",
            Phase::Scanning,
            json!({ "status": "Checking existing files..." }),
            &running,
        );
        let paused = send(
            &mut b,
            "download-progress",
            Update::new(Phase::Downloading).paused(true),
            json!({ "status": "Paused" }),
            &running,
        )
        .expect("event accepted");
        assert_eq!((paused.phase, paused.paused), (Phase::Scanning, true));
        let resumed = send(
            &mut b,
            "download-progress",
            Update::new(Phase::Downloading).resumed(),
            json!({ "status": "Downloading..." }),
            &running,
        )
        .expect("event accepted");
        assert_eq!((resumed.phase, resumed.paused), (Phase::Scanning, false));
        let next = send(
            &mut b,
            "download-progress",
            Phase::Downloading,
            json!({}),
            &running,
        )
        .expect("event accepted");
        assert_eq!(next.phase, Phase::Downloading);

        let mut r = board();
        let repair = live(Some(7), Some("repair"));
        send(&mut r, "repair-progress", Phase::Verifying, json!({}), &repair);
        let resumed = send(
            &mut r,
            "repair-progress",
            Update::new(Phase::Repairing).resumed(),
            json!({}),
            &repair,
        )
        .expect("event accepted");
        assert_eq!(resumed.phase, Phase::Verifying);
    }

    #[test]
    fn a_pause_keeps_the_activity_kind_and_a_new_job_takes_the_phase_sent() {
        let verifying = fresh(
            "download-progress",
            Update::new(Phase::Verifying).kind("verify"),
            Some("install"),
        );
        let paused = resolve(
            Some(&verifying),
            "wuwa",
            "download-progress",
            &Update::new(Phase::Downloading).paused(true),
            &json!({}),
            Some("install"),
        );
        assert_eq!(
            (paused.phase, paused.kind.as_str(), paused.base.as_str()),
            (Phase::Verifying, "verify", "install")
        );
        let queued = fresh("download-progress", Phase::Queued, Some("install"));
        let first = resolve(
            Some(&queued),
            "wuwa",
            "download-progress",
            &Update::new(Phase::Downloading).paused(true),
            &json!({}),
            Some("install"),
        );
        assert_eq!((first.phase, first.paused), (Phase::Downloading, true));
        let ended = resolve(
            Some(&paused),
            "wuwa",
            "download-progress",
            &Update::new(Phase::Cancelled).paused(true),
            &json!({}),
            Some("install"),
        );
        assert_eq!((ended.phase, ended.paused), (Phase::Cancelled, false));
    }

    #[test]
    fn a_lost_connection_flags_the_job_without_changing_its_phase() {
        let job = fresh(
            "download-progress",
            Update::new(Phase::Downloading).waiting_network(true),
            None,
        );
        assert!(job.waiting_network);
        assert_eq!(job.phase, Phase::Downloading);
        let job = fresh(
            "repair-progress",
            Update::new(Phase::Repairing).waiting_network(true),
            None,
        );
        assert!(job.waiting_network);
        assert!(
            !fresh(
                "download-progress",
                Update::new(Phase::Downloading)
                    .waiting_network(true)
                    .paused(true),
                None
            )
            .waiting_network
        );
        assert!(
            !fresh(
                "download-progress",
                Update::new(Phase::Error).waiting_network(true),
                None
            )
            .waiting_network
        );
        assert!(!fresh("download-progress", Phase::Downloading, None).waiting_network);
        let parked = fresh(
            "download-progress",
            Update::new(Phase::Downloading).waiting_network(true).network_parked(true),
            None,
        );
        assert!(parked.waiting_network && parked.network_parked);
        assert!(!fresh("download-progress", Update::new(Phase::Downloading).network_parked(true), None).network_parked);
    }

    #[test]
    fn only_a_finished_job_carries_its_message() {
        let payload = json!({ "message": "  Cleared 2 leftover update folders.  " });
        assert_eq!(
            done_message(&payload, Phase::Done).as_deref(),
            Some("Cleared 2 leftover update folders.")
        );
        assert_eq!(done_message(&payload, Phase::Repairing), None);
        assert_eq!(done_message(&payload, Phase::Error), None);
        assert_eq!(done_message(&json!({ "message": " " }), Phase::Done), None);
        assert_eq!(done_message(&json!({}), Phase::Done), None);
    }

    #[test]
    fn only_a_finished_job_carries_a_warning() {
        let done = fresh("move-progress", Update::new(Phase::Done).warning(true), None);
        assert!(done.warning);
        assert_eq!(done.kind, "move");
        assert!(!fresh("move-progress", Phase::Done, None).warning);
        assert!(
            !fresh(
                "move-progress",
                Update::new(Phase::Downloading).warning(true),
                None
            )
            .warning
        );
    }

    #[test]
    fn a_failed_job_carries_its_error() {
        let job = resolve(
            None,
            "wuwa",
            "download-progress",
            &Phase::Error.into(),
            &json!({ "error": "Disk full." }),
            None,
        );
        assert_eq!(job.error.as_deref(), Some("Disk full."));
        assert_eq!(
            fresh("download-progress", Phase::Error, None).error.as_deref(),
            Some("Operation failed")
        );
        assert!(fresh("download-progress", Phase::Cancelled, None)
            .error
            .is_none());
    }

    #[test]
    fn a_failed_job_carries_its_error_code_next_to_the_text() {
        let payload = json!({ "error": "Update first.", "errorCode": "repairNeedsUpdate" });
        let failed = resolve(None, "wuwa", "repair-progress", &Phase::Error.into(), &payload, None);
        assert_eq!(failed.error.as_deref(), Some("Update first."));
        assert_eq!(failed.error_code.as_deref(), Some("repairNeedsUpdate"));
        let snapshot = failed.to_json();
        assert_eq!(snapshot["errorCode"], json!("repairNeedsUpdate"));
        assert_eq!(snapshot["error"], json!("Update first."));
        let running = resolve(None, "wuwa", "repair-progress", &Phase::Repairing.into(), &payload, None);
        assert!(running.error_code.is_none());
        let plain = resolve(
            None,
            "wuwa",
            "repair-progress",
            &Phase::Error.into(),
            &json!({ "error": "Disk full.", "errorCode": null }),
            None,
        );
        assert_eq!(plain.to_json()["errorCode"], Value::Null);
    }

    #[test]
    fn the_base_kind_comes_from_the_queue_and_outlasts_a_verify_stage() {
        let checking = fresh("download-progress", Phase::Scanning, Some("update"));
        assert_eq!(
            (checking.kind.as_str(), checking.base.as_str()),
            ("update", "update")
        );
        let verifying = resolve(
            Some(&checking),
            "wuwa",
            "download-progress",
            &Update::new(Phase::Verifying).kind("verify"),
            &json!({}),
            Some("update"),
        );
        assert_eq!(
            (verifying.kind.as_str(), verifying.base.as_str()),
            ("verify", "update")
        );
        let snapshot = verifying.to_json();
        assert_eq!(snapshot["kind"], json!("verify"));
        assert_eq!(snapshot["baseKind"], json!("update"));
        let done = resolve(
            Some(&verifying),
            "wuwa",
            "download-progress",
            &Phase::Done.into(),
            &json!({}),
            None,
        );
        assert_eq!((done.kind.as_str(), done.base.as_str()), ("update", "update"));

        let verify = fresh(
            "download-progress",
            Update::new(Phase::Verifying).kind("verify"),
            Some("verify"),
        );
        assert_eq!((verify.kind.as_str(), verify.base.as_str()), ("verify", "verify"));
        let queued = fresh(
            "download-progress",
            Update::new(Phase::Queued).kind("update"),
            None,
        );
        assert_eq!(queued.base, "update");
        let unknown = fresh("download-progress", Phase::Downloading, None);
        assert_eq!((unknown.kind.as_str(), unknown.base.as_str()), ("install", "install"));
        let repair = fresh(
            "repair-progress",
            Update::new(Phase::Repairing).kind("verify"),
            Some("update"),
        );
        assert_eq!((repair.kind.as_str(), repair.base.as_str()), ("repair", "repair"));
    }

    #[test]
    fn late_worker_events_cannot_bring_back_an_ended_job() {
        let mut b = board();
        let running = live(Some(7), Some("verify"));
        assert!(send(&mut b, "download-progress", Phase::Verifying, json!({}), &running).is_some());
        assert!(send(&mut b, "download-progress", Phase::Cancelled, json!({}), &running).is_some());
        assert!(b.jobs.is_empty());

        assert!(send(&mut b, "download-progress", Phase::Verifying, json!({}), &running).is_none());
        assert!(send(
            &mut b,
            "download-progress",
            Phase::Verifying,
            json!({}),
            &live(None, None)
        )
        .is_none());
        assert!(b.jobs.is_empty(), "no ghost job is left behind");

        assert!(send(
            &mut b,
            "uninstall-progress",
            Phase::Downloading,
            json!({}),
            &live(None, None)
        )
        .is_some());
        let outside = live(None, None);
        assert!(send(&mut b, "uninstall-progress", Phase::Done, json!({}), &outside).is_some());

        assert!(send(
            &mut b,
            "download-progress",
            Phase::Downloading,
            json!({}),
            &live(Some(8), Some("update"))
        )
        .is_some());
        assert!(b.ended.is_empty());
        assert_eq!(b.jobs[0].base, "update");
    }

    #[test]
    fn a_job_that_ends_without_a_final_event_is_closed() {
        let mut b = board();
        merge_pending(&mut b.jobs, &[("wuwa".to_string(), "cleanup".to_string())], &[]);
        let meta = JobMeta {
            id: 9,
            game_id: "wuwa".to_string(),
            op_type: "cleanup".to_string(),
            kind: "cleanup".to_string(),
            was_paused: false,
            restart: None,
        };
        assert!(b.needs_closing("wuwa", 9));
        let (update, payload) = closing_update(
            &meta,
            &json!({ "success": false, "error": "No install manifest found." }),
        );
        assert_eq!(update.phase(), Phase::Error);
        let (job, _) = b
            .apply(
                "wuwa",
                source_of(&meta.op_type),
                &update,
                &payload,
                &live(Some(9), Some("cleanup")),
            )
            .expect("event accepted");
        assert_eq!(job.error.as_deref(), Some("No install manifest found."));
        assert_eq!(job.kind, "cleanup");
        assert!(b.jobs.is_empty());
        assert!(!b.needs_closing("wuwa", 9));

        merge_pending(&mut b.jobs, &[("wuwa".to_string(), "update".to_string())], &[]);
        assert!(!b.needs_closing("wuwa", 9));

        let ok = closing_update(&meta, &json!({ "success": true })).0;
        assert_eq!(ok.phase(), Phase::Done);
        let stopped = closing_update(&meta, &json!({ "success": false, "cancelled": true })).0;
        assert_eq!(stopped.phase(), Phase::Cancelled);
        let deferred = json!({ "success": false, "deferredBusy": "A game is running." });
        assert_eq!(closing_update(&meta, &deferred).0.phase(), Phase::Deferred);
        assert_eq!(source_of("repair"), "repair-progress");
        assert_eq!(source_of("move"), "move-progress");
        assert_eq!(source_of("download"), "download-progress");
    }

    fn meta(id: u64, game_id: &str, op_type: &str) -> JobMeta {
        JobMeta {
            id,
            game_id: game_id.to_string(),
            op_type: op_type.to_string(),
            kind: op_type.to_string(),
            was_paused: false,
            restart: None,
        }
    }

    fn pending(id: u64, game_id: &str, op_type: &str) -> PendingJob {
        PendingJob {
            meta: meta(id, game_id, op_type),
            run: Box::pin(async { Value::Null }),
            tx: oneshot::channel().0,
        }
    }

    fn state(pending: Vec<PendingJob>, parked: Vec<JobMeta>) -> QueueState {
        QueueState {
            seq: 0,
            current: None,
            pending,
            parked,
        }
    }

    #[test]
    fn a_parked_job_resumes_before_fresh_pending_jobs() {
        let s = state(vec![pending(2, "zzz", "download")], vec![meta(1, "wuwa", "download")]);
        assert!(matches!(s.pick_next(false), Pick::Resume(0)));
        assert!(matches!(s.pick_next(true), Pick::Fresh(0)));
    }

    #[test]
    fn a_pending_job_never_runs_beside_its_own_parked_download() {
        let s = state(
            vec![pending(2, "wuwa", "move"), pending(3, "zzz", "download")],
            vec![meta(1, "genshin", "download"), meta(4, "wuwa", "download")],
        );
        assert!(matches!(s.pick_next(true), Pick::Resume(1)));
        assert!(matches!(s.pick_next(false), Pick::Resume(1)));
        let free = state(
            vec![pending(3, "zzz", "download"), pending(2, "wuwa", "move")],
            vec![meta(4, "wuwa", "download")],
        );
        assert!(matches!(free.pick_next(true), Pick::Fresh(0)));
        assert!(matches!(free.pick_next(false), Pick::Resume(0)));
    }

    #[test]
    fn the_job_parked_last_resumes_first() {
        let s = state(
            Vec::new(),
            vec![meta(1, "a", "download"), meta(2, "b", "download")],
        );
        assert!(matches!(s.pick_next(false), Pick::Resume(1)));
    }

    #[test]
    fn only_the_job_that_was_paused_is_parked() {
        let mut s = state(Vec::new(), Vec::new());
        s.current = Some(meta(5, "b", "download"));
        assert!(!s.park(4, false));
        assert_eq!(s.current.as_ref().map(|m| m.id), Some(5));
        assert!(s.parked.is_empty());
        assert!(s.park(5, true));
        assert!(s.current.is_none());
        assert!(s.parked[0].was_paused);
        assert!(!s.park(5, false), "nothing is current any more");
    }

    #[test]
    fn a_deferred_update_ends_as_deferred_not_cancelled() {
        let mut b = board();
        merge_pending(&mut b.jobs, &[("wuwa".to_string(), "update".to_string())], &[]);
        let (job, snaps) = b
            .apply(
                "wuwa",
                "download-progress",
                &Phase::Deferred.into(),
                &json!({ "status": "Deferred", "percentage": 0 }),
                &live(Some(10), Some("update")),
            )
            .expect("event accepted");
        assert_eq!(job.phase, Phase::Deferred);
        assert!(job.error.is_none());
        assert_eq!(snaps[0]["jobs"][0]["phase"], json!("deferred"));
        assert_eq!(snaps[1]["jobs"], json!([]));
    }

    #[test]
    fn an_empty_queue_is_idle_and_pending_runs_in_order() {
        assert!(matches!(state(Vec::new(), Vec::new()).pick_next(false), Pick::Idle));
        let s = state(vec![pending(1, "a", "download"), pending(2, "b", "cleanup")], Vec::new());
        assert!(matches!(s.pick_next(false), Pick::Fresh(0)));
    }

    #[test]
    fn launch_blockers_are_the_games_own_file_changing_ops() {
        let mut s = state(
            vec![pending(2, "zzz", "cleanup"), pending(3, "wuwa", "move")],
            vec![meta(1, "genshin", "download")],
        );
        s.current = Some(meta(4, "hsr", "repair"));
        assert_eq!(s.launch_blocker("genshin"), Some("download"));
        assert_eq!(s.launch_blocker("wuwa"), Some("move"));
        assert_eq!(s.launch_blocker("hsr"), Some("repair"));
        assert_eq!(s.launch_blocker("zzz"), None);
        assert_eq!(s.launch_blocker("bd2"), None);
    }

    #[test]
    fn download_checks_count_current_pending_and_parked() {
        let mut s = state(vec![pending(2, "zzz", "download")], vec![meta(1, "wuwa", "download")]);
        s.current = Some(meta(3, "genshin", "cleanup"));
        assert!(s.download_in_flight("wuwa"));
        assert!(!s.download_in_flight("zzz"));
        assert!(s.has_download_for("zzz"));
        assert!(!s.has_download_for("genshin"));
        s.current = Some(meta(5, "genshin", "download"));
        assert!(s.download_in_flight("genshin"));
    }

    fn job(phase: Phase, downloaded: f64) -> Job {
        Job {
            game_id: "wuwa".to_string(),
            kind: "update".to_string(),
            base: "update".to_string(),
            phase,
            total: 10.0 * GIB,
            downloaded,
            percent: 0.0,
            speed: 0.0,
            network_speed: 0.0,
            disk_speed: 0.0,
            eta_secs: 0.0,
            paused: false,
            error: None,
            error_code: None,
            message: None,
            warning: false,
            parked: false,
            waiting_network: false,
            network_parked: false,
            held_for_game: false,
            checking: false,
            cleaned: [0.0; 4],
        }
    }

    #[test]
    fn merged_snapshots_flag_parked_jobs_and_clear_the_flag_once_they_leave() {
        let mut jobs = vec![job(Phase::Downloading, 0.0)];
        merge_pending(
            &mut jobs,
            &[("zzz".to_string(), "install".to_string())],
            &["wuwa".to_string()],
        );
        assert_eq!(jobs.len(), 2);
        assert!(jobs[0].parked);
        assert_eq!(jobs[1].phase, Phase::Queued);
        assert!(!jobs[1].parked);
        assert_eq!(jobs[0].to_json()["parked"], json!(true));
        merge_pending(&mut jobs, &[], &[]);
        assert!(!jobs[0].parked);
        assert_eq!(jobs.len(), 2);
    }

    #[test]
    fn throughput_logs_on_the_heartbeat_and_on_flips_only() {
        let t0 = Instant::now();
        let mut t = Transfer::new(&job(Phase::Downloading, 0.0), false, false, t0);
        assert!(t
            .observe(&job(Phase::Downloading, 100.0 * MIB), false, false, t0 + Duration::from_secs(30))
            .is_none());
        let (rate, elapsed) = t
            .observe(&job(Phase::Downloading, 600.0 * MIB), false, false, t0 + Duration::from_secs(60))
            .unwrap();
        assert_eq!(elapsed, Duration::from_secs(60));
        assert!((rate - 10.0).abs() < 1e-9);
        assert!(t
            .observe(&job(Phase::Downloading, 650.0 * MIB), false, true, t0 + Duration::from_secs(65))
            .is_some());
        assert!(t
            .observe(&job(Phase::Downloading, 700.0 * MIB), true, true, t0 + Duration::from_secs(70))
            .is_some());
    }

    #[test]
    fn throughput_restarts_its_window_on_a_phase_change_and_counts_download_bytes_only() {
        let t0 = Instant::now();
        let mut t = Transfer::new(&job(Phase::Downloading, 0.0), false, false, t0);
        t.observe(&job(Phase::Downloading, 300.0 * MIB), false, false, t0 + Duration::from_secs(30));
        assert!(t
            .observe(&job(Phase::Verifying, 0.0), false, false, t0 + Duration::from_secs(40))
            .is_none());
        assert_eq!(t.since, t0 + Duration::from_secs(40));
        t.observe(&job(Phase::Verifying, 900.0 * MIB), false, false, t0 + Duration::from_secs(50));
        assert!((t.moved - 300.0 * MIB).abs() < 1e-6);
        assert_eq!(t.active, Duration::from_secs(40));
    }

    #[test]
    fn throughput_logs_a_sharp_drop() {
        let t0 = Instant::now();
        let mut t = Transfer::new(&job(Phase::Downloading, 0.0), false, false, t0);
        t.observe(&job(Phase::Downloading, 6000.0 * MIB), false, false, t0 + Duration::from_secs(60))
            .expect("heartbeat line");
        let (rate, _) = t
            .observe(&job(Phase::Downloading, 6005.0 * MIB), false, false, t0 + Duration::from_secs(72))
            .expect("drop line");
        assert!(rate < 10.0);
    }

    #[test]
    fn job_outcomes_read_the_result_fields() {
        assert_eq!(outcome_of(&json!({ "success": true })), "completed");
        assert_eq!(outcome_of(&json!({ "success": false, "cancelled": true })), "cancelled");
        assert_eq!(
            outcome_of(&json!({ "success": false, "error": "Disk full." })),
            "failed (Disk full)"
        );
        assert_eq!(outcome_of(&Value::Null), "finished");
        assert_eq!(
            outcome_of(&json!({ "success": false, "deferredBusy": "A game is running." })),
            "deferred"
        );
        assert_eq!(format_elapsed(Duration::from_secs(1384)), "23m04s");
        assert_eq!(format_elapsed(Duration::from_secs(3725)), "1h02m05s");
    }

    // ------------ Saved Queue Tests ------------
    // Which jobs are kept across a restart, in what order, and how the saved file is read back.

    fn restartable(id: u64, game_id: &str, op_type: &str, kind: &str, args: Value) -> JobMeta {
        JobMeta {
            kind: kind.to_string(),
            restart: Some(args),
            ..meta(id, game_id, op_type)
        }
    }

    fn saved(game_id: &str, op_type: &str, kind: &str, paused: bool) -> SavedJob {
        SavedJob {
            game_id: game_id.to_string(),
            op_type: op_type.to_string(),
            kind: kind.to_string(),
            paused,
            args: json!({ "gameId": game_id }),
        }
    }

    #[test]
    fn the_saved_queue_keeps_the_running_order_and_the_users_pause() {
        let args = json!({ "gameId": "pgr", "installPath": "D:\\PGR" });
        let current = restartable(1, "pgr", "download", "install", args);
        let mut parked_old = restartable(2, "gf2", "repair", "repair", json!({ "gameId": "gf2", "mode": "quick" }));
        parked_old.was_paused = true;
        let parked_new = restartable(3, "bd2", "download", "update", json!({ "gameId": "bd2" }));
        let waiting = restartable(4, "r1999", "predownload", "predownload", json!({ "gameId": "r1999" }));
        let paused_waiting =
            restartable(5, "dna", "download", "install", json!({ "gameId": "dna", "startPaused": true }));
        let jobs = saved_jobs(
            Some((&current, true)),
            &[parked_old, parked_new],
            &[waiting, paused_waiting],
            &[],
        );
        let order: Vec<(&str, bool)> = jobs.iter().map(|j| (j.game_id.as_str(), j.paused)).collect();
        assert_eq!(order, [("pgr", true), ("bd2", false), ("gf2", true), ("r1999", false), ("dna", true)]);
        assert_eq!(jobs[0].args["installPath"], json!("D:\\PGR"));
        assert!(jobs[4].args.get("startPaused").is_none(), "the pause is kept beside the arguments");
        assert_eq!(jobs[2].kind, "repair");
    }

    #[test]
    fn moves_uninstalls_and_clean_ups_are_never_saved() {
        let current = restartable(1, "wuwa", "move", "move", json!({ "gameId": "wuwa" }));
        let pending = [
            restartable(2, "hsr", "cleanup", "cleanup", json!({ "gameId": "hsr" })),
            restartable(3, "zzz", "uninstall", "uninstall", json!({ "gameId": "zzz" })),
            meta(4, "genshin", "download"),
            restartable(5, "nte", "download", "install", json!({ "gameId": "nte", "installPath": "E:\\NTE" })),
        ];
        let jobs = saved_jobs(Some((&current, false)), &[], &pending, &[]);
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].game_id, "nte");
        let moved = json!({ "gameId": "wuwa", "opType": "move", "kind": "move", "args": {} });
        assert!(SavedJob::from_json(&moved).is_none());
    }

    #[test]
    fn jobs_still_waiting_to_be_restored_stay_saved_behind_the_live_ones() {
        let live = restartable(1, "pgr", "download", "install", json!({ "gameId": "pgr" }));
        let restoring = [saved("pgr", "download", "install", true), saved("gf2", "download", "install", false)];
        let jobs = saved_jobs(Some((&live, false)), &[], &[], &restoring);
        let order: Vec<(&str, bool)> = jobs.iter().map(|j| (j.game_id.as_str(), j.paused)).collect();
        assert_eq!(order, [("pgr", false), ("gf2", false)]);
        assert!(saved_jobs(None, &[], &[], &[]).is_empty());
    }

    #[test]
    fn the_saved_file_reads_back_the_same_jobs() {
        let jobs = vec![
            saved("pgr", "download", "install", true),
            saved("gf2", "predownload", "predownload", false),
            saved("arknights", "repair", "repair", false),
        ];
        let stored: Value = serde_json::from_slice(&saved_file(&jobs)).unwrap();
        assert_eq!(stored["version"], json!(1));
        assert_eq!(parse_saved(Some(&stored)), jobs);
    }

    #[test]
    fn malformed_and_repeated_saved_jobs_are_skipped() {
        let stored = json!({ "jobs": [
            {
                "gameId": "pgr", "opType": "download", "kind": "install", "paused": true,
                "args": { "installPath": "D:\\PGR" },
            },
            { "gameId": "pgr", "opType": "download", "kind": "update", "args": {} },
            { "gameId": "", "opType": "download", "args": {} },
            { "gameId": "gf2", "opType": "download", "args": "D:\\GF2" },
            { "gameId": "bd2", "opType": "repair", "args": { "mode": "full" } },
            "nonsense",
        ] });
        let jobs = parse_saved(Some(&stored));
        let names: Vec<(&str, &str)> = jobs.iter().map(|j| (j.game_id.as_str(), j.kind.as_str())).collect();
        assert_eq!(names, [("pgr", "install"), ("bd2", "repair")]);
        assert!(jobs[0].paused && !jobs[1].paused);
        assert!(parse_saved(None).is_empty());
        assert!(parse_saved(Some(&json!({ "jobs": "none" }))).is_empty());
    }

    #[test]
    fn a_damaged_saved_queue_is_set_aside_and_read_as_empty() {
        let tmp = fs_util::TempDir::new("saved-queue");
        let path = tmp.path().join(SAVED_FILE);
        assert!(read_saved(&path).is_empty(), "a missing file is an empty queue");
        std::fs::write(&path, b"{\"jobs\": [").unwrap();
        assert!(read_saved(&path).is_empty());
        assert!(!path.exists(), "the damaged file is moved aside so the next save replaces it");
        std::fs::write(&path, saved_file(&[saved("pgr", "download", "install", false)])).unwrap();
        assert_eq!(read_saved(&path).len(), 1);
    }

    #[test]
    fn restored_jobs_show_as_queued_with_their_pause_until_dropped() {
        let mut b = board();
        b.jobs.push(job(Phase::Downloading, 0.0));
        merge_restoring(
            &mut b.jobs,
            &[saved("pgr", "download", "install", true), saved("wuwa", "download", "update", false)],
        );
        assert_eq!(b.jobs.len(), 2, "a game already on the board keeps its own row");
        assert_eq!((b.jobs[1].phase, b.jobs[1].paused), (Phase::Queued, true));
        assert_eq!(b.jobs[1].to_json()["kind"], json!("install"));
        assert!(!b.forget_queued("wuwa"), "a running row is never dropped");
        assert!(b.forget_queued("pgr"));
        assert_eq!(b.jobs.len(), 1);
    }
}
