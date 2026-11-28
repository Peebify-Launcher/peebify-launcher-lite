// ------------ Shader Recorder Report ------------
// What a recorded session tells once the game has closed, from the recorder's shared memory, the helper's exit code,
// both logs and how the recording grew since the launch began.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use peebify_helpers::shaders::helper_log::{
    failure_of, message_of, DLL_LOG_KEPT, DLL_LOG_MARK, DLL_LOG_NAME, EARLY_ROOTS_LINE, LIMIT_REACHED_LINE, LOG_NAME,
    NO_PIPELINES_LINE, PIPELINES_AFTER_ALL_LINE,
};
use peebify_helpers::shaders::session::{
    Session, EXIT_ALREADY_RECORDING, EXIT_ANTI_CHEAT, EXIT_BAD_ARGUMENTS, EXIT_FAILED, EXIT_FOREIGN_SECTION,
    EXIT_NO_SECTION, EXIT_OK, EXIT_STOPPED, EXIT_UNCHECKED, SKIP_BEFORE_RECORDER, SKIP_QUEUE_FULL, SKIP_REASONS,
    SKIP_UNREADABLE, SKIP_UNSUPPORTED, STAGE_HOOKED, STAGE_NONE, STATUS_ATTACHED, STATUS_FAILED, STATUS_IDLE,
    STATUS_RECORDING, STATUS_STOPPED,
};
use serde_json::{json, Value};

use super::library;

const LOG_READ_LIMIT: u64 = 256 * 1024;
const SHORTEST_JUDGED_SECS: f64 = 30.0;
pub(super) const DECLINED: u32 = 0xFFFF_FFF0;
pub(super) const NOT_STARTED: u32 = 0xFFFF_FFF1;
pub(super) const BUSY: u32 = 0xFFFF_FFF2;
pub(super) const LEFT_RUNNING: u32 = 0xFFFF_FFF3;
pub(super) const CANCELLED: u32 = 0xFFFF_FFF4;
pub(super) const MODDED: u32 = 0xFFFF_FFF5;
pub(super) const NEW_ANTI_CHEAT: u32 = 0xFFFF_FFF6;
pub(super) const UNCHECKED: u32 = 0xFFFF_FFF7;
pub(super) const MISSING: u32 = 0xFFFF_FFF8;

#[derive(Clone, Copy)]
pub(super) struct Baseline {
    since: SystemTime,
    dll_log_start: u64,
    bytes: u64,
    pub(super) shaders: Option<usize>,
}

impl Baseline {
    // Returns a baseline with no start time or sizes, for when the launch moment is not known.
    pub(super) fn unknown() -> Self {
        Baseline { since: UNIX_EPOCH, dll_log_start: 0, bytes: 0, shaders: None }
    }

    // Records the recording's size, shader count and recorder log position as the launch begins.
    pub(super) fn now(dir: &Path) -> Self {
        Baseline {
            since: SystemTime::now(),
            dll_log_start: dll_log_start(&dir.join(DLL_LOG_NAME)),
            bytes: file_len(&dir.join(library::RECORDING_FILE)),
            shaders: Some(library::Library::pack_shaders(dir, library::RECORDING_FILE)),
        }
    }
}

// Returns a file's size in bytes, or zero when it cannot be read.
pub(super) fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

// Returns where this launch's recorder log lines will start, or zero when the log is about to be trimmed.
fn dll_log_start(path: &Path) -> u64 {
    let length = file_len(path);
    if length > DLL_LOG_KEPT {
        0
    } else {
        length
    }
}

// Explains a recorder helper exit code as a short phrase for the report.
pub(super) fn explain_exit(code: u32) -> String {
    match code {
        EXIT_FAILED => "it reported a failure".to_string(),
        EXIT_BAD_ARGUMENTS => {
            "it did not understand its arguments, so it is a different version than this launcher".to_string()
        }
        EXIT_NO_SECTION => "it could not open the shared memory".to_string(),
        EXIT_ALREADY_RECORDING => "another recorder was already recording".to_string(),
        EXIT_FOREIGN_SECTION => "it would not use shared memory that another program had made".to_string(),
        EXIT_STOPPED => "Peebify stopped the recording".to_string(),
        EXIT_ANTI_CHEAT => "it found anti-cheat files that weren't accepted, so it stayed out of the game".to_string(),
        EXIT_UNCHECKED => {
            "it could not check the game's folder for anti-cheat files, so it stayed out of the game".to_string()
        }
        CANCELLED => "the game did not start, so Peebify called it off".to_string(),
        0xC000_0135 => "a library it needs is missing".to_string(),
        0xC000_007B => "it is not a valid program for this Windows".to_string(),
        other => format!("exit code {other:#x}"),
    }
}

pub(super) struct Snapshot {
    status: u32,
    stage: u32,
    recorded: u32,
    error: String,
    limit_mb: u32,
    skipped: [u32; SKIP_REASONS],
}

// Copies the recorder's status, stage, counts, error and skips out of the shared memory.
pub(super) fn snapshot(session: &Session) -> Snapshot {
    Snapshot {
        status: session.status.load(Ordering::Acquire),
        stage: session.dll_stage.load(Ordering::Acquire),
        recorded: session.recorded.load(Ordering::Relaxed),
        error: session.error_message(),
        limit_mb: session.limit_mb.load(Ordering::Relaxed),
        skipped: session.skips(),
    }
}

#[derive(Default)]
struct LogFacts {
    failure: Option<String>,
    saved: u32,
    hooked: bool,
    early: u32,
    no_pipelines: bool,
    full: bool,
}

// Picks the failure, saved count, hook, skip and limit facts out of the latest session's logs.
fn log_facts(helper_log: &str, dll_log: &str) -> LogFacts {
    let current = dll_log.rfind(DLL_LOG_MARK).map_or("", |at| &dll_log[at..]);
    let messages = || current.lines().map(message_of);
    let saved = messages()
        .filter(|line| line.contains(" new entries saved"))
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .last()
        .unwrap_or(0);
    let early = messages().filter_map(|line| line.strip_suffix(EARLY_ROOTS_LINE)?.trim().parse().ok()).last();
    let no_pipelines = messages().fold(false, |stalled, line| match line {
        NO_PIPELINES_LINE => true,
        PIPELINES_AFTER_ALL_LINE => false,
        _ => stalled,
    });
    LogFacts {
        failure: failure_of(helper_log),
        saved,
        hooked: messages().any(|line| line.starts_with("hooked ")),
        early: early.unwrap_or(0),
        no_pipelines,
        full: messages().any(|line| line.ends_with(LIMIT_REACHED_LINE)),
    }
}

pub(super) struct Facts {
    snapshot: Option<Snapshot>,
    log: LogFacts,
    exit: Option<u32>,
    helper_log: bool,
    dll_log: bool,
    bytes_before: u64,
    bytes_after: u64,
    shaders_before: Option<usize>,
    shaders_after: Option<usize>,
    secs: Option<f64>,
}

// Returns the sentence a report shows for an exit code, or nothing for a normal or stopped exit.
fn exit_sentence(code: u32) -> Option<String> {
    match code {
        EXIT_OK | EXIT_STOPPED | LEFT_RUNNING | CANCELLED => None,
        DECLINED => Some("The Windows permission prompt for the recorder was declined.".to_string()),
        NOT_STARTED => Some("Windows could not start the recorder.".to_string()),
        BUSY => Some("Peebify was recording another game at the time.".to_string()),
        MODDED => Some("Mods were on, so the recorder stayed out of the game.".to_string()),
        NEW_ANTI_CHEAT => Some("New anti-cheat files appeared in the game's folder, so recording was turned off.".to_string()),
        UNCHECKED => Some("The game's folder could not be checked for anti-cheat files.".to_string()),
        MISSING => Some("The recorder's files are missing from Peebify's folder, so it couldn't go into the game.".to_string()),
        other => Some(format!("The recorder helper stopped: {}.", explain_exit(other))),
    }
}

// Returns the report state for an exit where the recorder deliberately stayed out of the game.
fn left_out(code: u32) -> Option<&'static str> {
    match code {
        BUSY => Some("busy"),
        MODDED => Some("modded"),
        NEW_ANTI_CHEAT => Some("anti-cheat"),
        UNCHECKED => Some("unchecked"),
        MISSING => Some("missing"),
        _ => None,
    }
}

// Turns a session's facts into the report with its state, added count, error and skipped pipelines.
pub(super) fn build_report(facts: &Facts) -> Value {
    let (status, stage, saved, reported) = match &facts.snapshot {
        Some(s) => (s.status, s.stage, s.recorded, Some(s.error.clone()).filter(|e| !e.is_empty())),
        None => (STATUS_IDLE, STAGE_NONE, 0, None),
    };
    let limit = facts.snapshot.as_ref().map_or(0, |s| u64::from(s.limit_mb) << 20);
    let mut skipped = facts.snapshot.as_ref().map_or([0; SKIP_REASONS], |s| s.skipped);
    skipped[SKIP_BEFORE_RECORDER] = skipped[SKIP_BEFORE_RECORDER].max(facts.log.early);
    let added = match (facts.shaders_before, facts.shaders_after) {
        (Some(before), Some(after)) => after.saturating_sub(before),
        _ => saved.max(facts.log.saved) as usize,
    };
    let hooked = stage >= STAGE_HOOKED || status == STATUS_RECORDING || facts.log.hooked;
    let attached = hooked
        || stage > STAGE_NONE
        || status == STATUS_ATTACHED
        || facts.dll_log
        || facts.bytes_after > facts.bytes_before;
    let exited = facts.exit.and_then(exit_sentence);
    let error = reported
        .filter(|_| status == STATUS_FAILED)
        .or_else(|| facts.log.failure.clone())
        .or_else(|| exited.clone());
    let stopped = status == STATUS_STOPPED || facts.exit == Some(EXIT_STOPPED);
    let full = facts.log.full || (hooked && limit > 0 && facts.bytes_after >= limit);
    let short = facts.secs.is_some_and(|secs| secs < SHORTEST_JUDGED_SECS);
    let say = |text: &str| Some(text.to_string());
    let (state, error) = if let Some(state) = facts.exit.and_then(left_out) {
        (state, exited)
    } else if hooked && facts.log.no_pipelines && error.is_none() {
        ("no-pipelines", None)
    } else if added > 0 {
        ("recorded", error)
    } else if full && error.is_none() {
        ("full", None)
    } else if hooked && error.is_none() {
        ("nothing-new", None)
    } else if stopped && error.is_none() {
        ("stopped", None)
    } else if exited.is_some() && !facts.helper_log {
        ("helper-exited", error)
    } else if error.is_some() {
        ("failed", error)
    } else if short && (attached || facts.helper_log || status != STATUS_IDLE) {
        ("too-short", None)
    } else if attached {
        ("not-hooked", say("The game never used the Direct3D version the recorder watches."))
    } else if !facts.helper_log && status == STATUS_IDLE {
        ("not-started", say("The recorder helper never started. The Windows prompt may have been declined, or the helper is out of date."))
    } else {
        ("not-attached", say("The recorder could not get into the game. The game's protection or Windows may have blocked it; recorder-helper.log has the steps."))
    };
    json!({
        "attached": attached,
        "status": state,
        "added": added,
        "total": facts.shaders_after.unwrap_or(0),
        "error": error,
        "skipped": {
            "beforeRecorder": skipped[SKIP_BEFORE_RECORDER],
            "unsupported": skipped[SKIP_UNSUPPORTED],
            "unreadable": skipped[SKIP_UNREADABLE],
            "queueFull": skipped[SKIP_QUEUE_FULL],
        },
    })
}

// Builds the sentence listing how many pipelines were left out and why, or nothing when none were.
pub(super) fn skip_sentence(report: &Value) -> Option<String> {
    let count = |name: &str| report["skipped"][name].as_u64().unwrap_or(0);
    let parts: Vec<String> = [
        ("beforeRecorder", "were made with a root signature from before the recorder attached"),
        ("unsupported", "use something a recording can't hold"),
        ("unreadable", "could not be read"),
        ("queueFull", "came while the recorder's queue was full"),
    ]
    .into_iter()
    .filter(|(name, _)| count(name) > 0)
    .map(|(name, words)| format!("{} {words}", count(name)))
    .collect();
    (!parts.is_empty()).then(|| format!("pipelines left out of the recording: {}", parts.join(", ")))
}

// Turns log bytes into text, dropping the first partial line when the read started mid-line.
fn recent_text(mut bytes: Vec<u8>, trim_first_line: bool) -> String {
    if trim_first_line {
        let skip = bytes.iter().position(|b| *b == b'\n').map_or(bytes.len(), |at| at + 1);
        bytes.drain(..skip);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

// Reads the tail of a log written since the launch, or nothing when it was not touched since then.
fn read_log(path: &Path, since: SystemTime, start: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.modified().is_ok_and(|written| written >= since) {
        return None;
    }
    let length = meta.len();
    let begin = if start > length { 0 } else { start };
    let from = begin.max(length.saturating_sub(LOG_READ_LIMIT));
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(LOG_READ_LIMIT).read_to_end(&mut bytes).ok()?;
    Some(recent_text(bytes, from > begin))
}

// Gathers the logs, recording size and shader count after the game closes into report facts.
pub(super) fn facts_for(dir: &Path, snapshot: Option<Snapshot>, exit: Option<u32>, baseline: Baseline) -> Facts {
    let helper_log = read_log(&dir.join(LOG_NAME), baseline.since, 0);
    let dll_log = read_log(&dir.join(DLL_LOG_NAME), baseline.since, baseline.dll_log_start).filter(|text| !text.trim().is_empty());
    let recording = dir.join(library::RECORDING_FILE);
    let readable = std::fs::metadata(&recording).is_ok_and(|meta| meta.len() > 0);
    Facts {
        snapshot,
        log: log_facts(helper_log.as_deref().unwrap_or(""), dll_log.as_deref().unwrap_or("")),
        exit,
        helper_log: helper_log.is_some(),
        dll_log: dll_log.is_some(),
        bytes_before: baseline.bytes,
        bytes_after: file_len(&recording),
        shaders_before: baseline.shaders,
        shaders_after: readable.then(|| library::Library::pack_shaders(dir, library::RECORDING_FILE)),
        secs: (baseline.since != UNIX_EPOCH)
            .then(|| baseline.since.elapsed().map_or(0.0, |lasted| lasted.as_secs_f64())),
    }
}

// Tells whether the recorder failed to get into the game, or nothing when the report cannot say.
pub(super) fn recorder_missed(payload: &Value) -> Option<bool> {
    if payload["attached"] == Value::Bool(true) {
        return Some(false);
    }
    let status = payload["status"].as_str().unwrap_or_default();
    matches!(status, "not-attached" | "not-started" | "helper-exited" | "failed").then_some(true)
}

// Builds the event payload the page gets for a finished recording session.
pub(super) fn recorded_payload(game_id: &str, report: &Value, api: Option<&str>) -> Value {
    let added = report.get("added").and_then(Value::as_u64).unwrap_or(0);
    let total = report.get("total").and_then(Value::as_u64).unwrap_or(0);
    let attached = report.get("attached").and_then(Value::as_bool).unwrap_or(false) || added > 0;
    let error = report.get("error").and_then(Value::as_str).filter(|e| !e.is_empty());
    let status = report.get("status").and_then(Value::as_str).unwrap_or_default();
    let before_recorder = report.pointer("/skipped/beforeRecorder").and_then(Value::as_u64).unwrap_or(0);
    json!({
        "gameId": game_id,
        "added": added,
        "total": total,
        "attached": attached,
        "error": error,
        "status": status,
        "api": api,
        "beforeRecorder": before_recorder,
    })
}

#[cfg(test)]
mod tests;
