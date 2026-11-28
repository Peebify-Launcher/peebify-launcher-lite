// ------------ Status Board ------------
// What the UI sees. Workers publish updates here and they are merged into one list of jobs sent to the frontend,
// so a late or stray event cannot bring a finished job back.

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::backend::system::host::App;
use super::{is_deferred, log_throughput, JobMeta};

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

    // Marks whether the job is held back because its game is running.
    pub fn held_for_game(mut self, held: bool) -> Self {
        self.held_for_game = held;
        self
    }
}

#[derive(Clone)]
pub(super) struct Job {
    pub(super) game_id: String,
    pub(super) kind: String,
    pub(super) base: String,
    pub(super) phase: Phase,
    pub(super) total: f64,
    pub(super) downloaded: f64,
    pub(super) percent: f64,
    pub(super) speed: f64,
    pub(super) network_speed: f64,
    pub(super) disk_speed: f64,
    pub(super) eta_secs: f64,
    pub(super) paused: bool,
    pub(super) error: Option<String>,
    pub(super) error_code: Option<String>,
    pub(super) message: Option<String>,
    pub(super) warning: bool,
    pub(super) parked: bool,
    pub(super) waiting_network: bool,
    pub(super) held_for_game: bool,
    pub(super) checking: bool,
    pub(super) cleaned: [f64; 4],
}

const CLEANED_KEYS: [&str; 4] = ["freedBytes", "freedFiles", "unknownBytes", "unknownFiles"];

impl Job {
    // Turns the job into the JSON the UI reads, with its clean-up counts.
    pub(super) fn to_json(&self) -> Value {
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
pub(super) struct Live {
    pub(super) running: Option<u64>,
    pub(super) kind: Option<String>,
}

pub(super) struct Board {
    pub(super) jobs: Vec<Job>,
    pub(super) emitted: Vec<Job>,
    pub(super) ended: Vec<(String, u64)>,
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
pub(super) fn done_message(payload: &Value, phase: Phase) -> Option<String> {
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
pub(super) fn resolve(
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
    pub(super) fn apply(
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
    pub(super) fn needs_closing(&self, game_id: &str, job_id: u64) -> bool {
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
}

// Returns the event source a job type reports its progress on.
pub(super) fn source_of(op_type: &str) -> &'static str {
    match op_type {
        "repair" => "repair-progress",
        "move" => "move-progress",
        _ => "download-progress",
    }
}

// Builds the final update a job's result implies, as done, deferred, cancelled or error.
pub(super) fn closing_update(meta: &JobMeta, result: &Value) -> (Update, Value) {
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
pub(super) fn close_silent_job(app: &App, meta: &JobMeta, result: &Value) {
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

// Adds waiting jobs to the board as queued and sets each job's parked flag.
pub(super) fn merge_pending(jobs: &mut Vec<Job>, pending: &[(String, String)], parked: &[String]) {
    for (game_id, kind) in pending {
        if game_id.is_empty() || jobs.iter().any(|j| &j.game_id == game_id) {
            continue;
        }
        let kind = if kind.is_empty() { "install" } else { kind.as_str() };
        jobs.push(Job {
            game_id: game_id.clone(),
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
            held_for_game: false,
            checking: false,
            cleaned: [0.0; 4],
        });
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
