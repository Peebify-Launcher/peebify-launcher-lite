// ------------ Shader Status ------------
// Decides what each game's status on the Shaders page says, plus the pure helpers its views share: what a game can
// do, the sections, and the finished, failure and scan wording.

use std::collections::{HashMap, HashSet};

use crate::views::data::game_meta;
use crate::views::ipc::{
    vocab, CloudState, CloudStatus, ShaderBackground, ShaderCache, ShaderCacheLimit, ShaderCacheMode, ShaderCoverage,
    ShaderFailureCode, ShaderFinishedItem, ShaderFinishedScan, ShaderGameStatus, ShaderJob, ShaderJobKind,
    ShaderOutcome, ShaderPhase, ShaderQueueItem, ShaderQueueSource, ShaderQueueState, ShaderReason, ShaderRecordBlock,
    ShaderRecorderPhase, ShaderStatusCode, ShaderTraversalBlock, ShaderVendor, ShaderWaitingFor, ShaderWhy,
};
use crate::views::text::{fmt_bytes, fmt_number, percent_text, t, tv, Arg};

pub type Vars = Vec<(&'static str, Arg)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShaderTone {
    Good,
    Warn,
    Info,
    Busy,
    Idle,
    Bad,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShaderRowStatus {
    pub tone: ShaderTone,
    pub label: &'static str,
    pub detail: Option<&'static str>,
    pub note: Option<&'static str>,
    pub count: Option<f64>,
    pub total: Option<f64>,
    pub percent: Option<f64>,
    pub eta_secs: Option<f64>,
    pub workers: Option<f64>,
    pub threads: Option<f64>,
    pub stalled: bool,
    pub long: Option<&'static str>,
    pub vars: Vars,
}

impl ShaderRowStatus {
    // Creates a row status with only its tone and label, every other field empty.
    pub fn new(tone: ShaderTone, label: &'static str) -> Self {
        ShaderRowStatus {
            tone,
            label,
            detail: None,
            note: None,
            count: None,
            total: None,
            percent: None,
            eta_secs: None,
            workers: None,
            threads: None,
            stalled: false,
            long: None,
            vars: Vec::new(),
        }
    }

    // Creates a row status with its tone, label and a detail line.
    fn told(tone: ShaderTone, label: &'static str, detail: &'static str) -> Self {
        ShaderRowStatus { detail: Some(detail), ..ShaderRowStatus::new(tone, label) }
    }
}

// Wraps a number as a wording argument.
fn num(n: f64) -> Arg {
    Arg::Number(n)
}

// Wraps a piece of text as a wording argument.
fn text(s: impl Into<String>) -> Arg {
    Arg::Text(s.into())
}

// Keeps a number only when it is set, nonzero and not NaN, and gives nothing otherwise.
fn truthy(n: Option<f64>) -> Option<f64> {
    n.filter(|n| *n != 0.0 && !n.is_nan())
}

// ------------ Modes ------------
// The background and before-launch settings, read the way the web read them.

pub const BACKGROUND_MODES: &[ShaderBackground] = ShaderBackground::ALL;

pub const BEFORE_LAUNCH_MODES: [&str; 3] = ["always", "quick", "never"];

// Reads the background compile setting, idle when it is missing or unknown.
pub fn background_mode_of(value: Option<&str>) -> ShaderBackground {
    match value {
        Some("ask") => ShaderBackground::Ask,
        Some("off" | "false") => ShaderBackground::Off,
        _ => ShaderBackground::Idle,
    }
}

// ------------ What A Game Can Do ------------
// Compiling, scanning, recording and the notes a game's row adds.

// Returns the wording for a recorder still getting ready, or nothing once it records or stops.
fn recorder_starting_key(phase: ShaderRecorderPhase) -> Option<&'static str> {
    match phase {
        ShaderRecorderPhase::Waiting => Some("shaders.status.recorderWaiting"),
        ShaderRecorderPhase::Attaching => Some("shaders.status.recorderAttaching"),
        ShaderRecorderPhase::Attached => Some("shaders.status.recorderAttached"),
        _ => None,
    }
}

// Tells whether the game's recorder is waiting, attaching or just attached.
pub fn recorder_starting(game: &ShaderGameStatus) -> bool {
    game.recorder.as_ref().is_some_and(|recorder| recorder_starting_key(recorder.phase).is_some())
}

// Tells whether the game's recorder is getting ready or recording.
pub fn recorder_busy(game: &ShaderGameStatus) -> bool {
    recorder_starting(game) || game.recorder.as_ref().is_some_and(|r| r.phase == ShaderRecorderPhase::Recording)
}

// Tells whether the game's row shows the recording card, also when recording is blocked.
pub fn shows_recording_card(game: &ShaderGameStatus) -> bool {
    game.recordable
        || game.recording_bytes > 0.0
        || matches!(
            game.record_block,
            Some(ShaderRecordBlock::Gpu | ShaderRecordBlock::Blocked | ShaderRecordBlock::Protected)
        )
}

// Tells whether the game's row shows the traversal fix card: a Direct3D 12 game, also when the fix is blocked.
pub fn shows_traversal_card(game: &ShaderGameStatus) -> bool {
    game.traversal_block != Some(ShaderTraversalBlock::NotDx12)
}

// Tells whether a game can compile, with shaders on and the game enabled and supported.
pub fn can_compile(game: &ShaderGameStatus, master: bool) -> bool {
    master && game.enabled && game.supported
}

// Tells whether a game has shaders ready to compile while shaders are on.
pub fn is_ready(game: &ShaderGameStatus, master: bool) -> bool {
    master && game.ready
}

// Returns the ready games not already in the compile queue.
pub fn addable_games<'a>(
    games: &'a [ShaderGameStatus],
    queue: &ShaderQueueState,
    master: bool,
) -> Vec<&'a ShaderGameStatus> {
    let in_queue = queued_compile_ids(queue);
    games.iter().filter(|g| is_ready(g, master) && !in_queue.contains(&g.game_id.as_str())).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PartialNote {
    pub status: &'static str,
    pub scan: &'static str,
}

// Returns the status and scan wording for a game whose shaders are only partly covered.
pub fn partial_note(game: &ShaderGameStatus) -> PartialNote {
    if game.record_enabled {
        return PartialNote { status: "shaders.status.partialRecording", scan: "shaders.scan.partialRecording" };
    }
    let scan = if game.recordable { "shaders.scan.partial" } else { "shaders.scan.partialOnly" };
    PartialNote { status: "shaders.status.partial", scan }
}

// Returns the note that the game has mods on, or nothing when it has none.
pub fn mods_note(game: &ShaderGameStatus) -> Option<&'static str> {
    game.mods_active.then_some("shaders.games.modsNote")
}

// ------------ Numbers ------------
// Times, percents and counts in the reader's format, and how far a job got; out of a game's items those this GPU can't
// build at all are left out, so a compile that did everything it could reads 100%.

// Formats seconds as a short time in seconds, minutes or hours, empty when there is no time.
pub fn fmt_secs(secs: f64) -> String {
    if !secs.is_finite() || secs <= 0.0 {
        return String::new();
    }
    let whole = secs.round();
    if whole < 60.0 {
        return tv("shaders.time.s", &[("n", num(whole.max(1.0)))]);
    }
    let mins = (whole / 60.0).round();
    if mins < 60.0 {
        return tv("shaders.time.min", &[("n", num(mins))]);
    }
    let h = (mins / 60.0).floor();
    let m = mins % 60.0;
    if m == 0.0 {
        tv("shaders.time.h", &[("h", num(h))])
    } else {
        tv("shaders.time.hm", &[("h", num(h)), ("m", num(m))])
    }
}

// Formats a count as a whole number in the reader's format.
pub fn fmt_count(n: f64) -> String {
    fmt_number(n, 0, 3)
}

// Formats a percent with one decimal in the reader's format.
pub fn fmt_percent(percent: f64) -> String {
    percent_text(fmt_number(percent, 1, 1))
}

// Returns how far done is of total as a percent held to 0 to 100, zero when there is no total.
pub fn percent_of(done: f64, total: f64) -> f64 {
    if total > 0.0 {
        100f64.min(0f64.max(done / total * 100.0))
    } else {
        0.0
    }
}

// Returns how far the job got as a whole percent.
fn whole_percent(job: &ShaderJob) -> f64 {
    percent_of(job.done, job.total).round()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MemoryLimit {
    pub workers: f64,
    pub threads: f64,
}

// Returns the workers and threads when memory holds a running compile to fewer workers than threads.
pub fn memory_limit(job: Option<&ShaderJob>, paused: bool) -> Option<MemoryLimit> {
    let job = job.filter(|job| !paused && job.phase == ShaderPhase::Compiling)?;
    let (workers, threads) = (job.workers.unwrap_or(0.0), job.threads.unwrap_or(0.0));
    (workers > 0.0 && workers < threads).then_some(MemoryLimit { workers, threads })
}

// Returns how many whole minutes a compile has not moved, at least one once it stalls, else zero.
pub fn stalled_minutes(job: Option<&ShaderJob>) -> f64 {
    match job.and_then(|job| truthy(job.stalled_secs)) {
        Some(secs) => (secs / 60.0).floor().max(1.0),
        None => 0.0,
    }
}

// Returns the job's kind, a compile whenever it runs before a launch.
pub fn job_kind(job: &ShaderJob) -> ShaderJobKind {
    if job.prelaunch {
        ShaderJobKind::Compile
    } else {
        job.kind
    }
}

// Tells whether the job is a scan that is scanning now.
pub fn is_scanning(job: Option<&ShaderJob>) -> bool {
    job.is_some_and(|job| job.phase == ShaderPhase::Scanning && job_kind(job) == ShaderJobKind::Scan)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowCounts {
    pub done: f64,
    pub total: f64,
}

// Returns a row's done and total counts, from the running compile or else the items the GPU can build.
pub fn row_counts(game: &ShaderGameStatus, job: Option<&ShaderJob>) -> RowCounts {
    match job {
        Some(job) if job.phase == ShaderPhase::Compiling && job.total > 0.0 => {
            RowCounts { done: job.done, total: job.total }
        }
        _ => {
            let total = (game.items - game.unsupported.max(0.0)).max(0.0);
            RowCounts { done: total.min(game.compiled.max(0.0)), total }
        }
    }
}

// ------------ Names ------------
// Graphics API and game names as the rows show them.

pub const API_NAME: [(&str, &str); 3] = [("dx11", "DirectX 11"), ("dx12", "DirectX 12"), ("vulkan", "Vulkan")];

// Returns the display name of a graphics API, or nothing when it is unknown.
pub fn api_label(api: &str) -> Option<&'static str> {
    API_NAME.iter().find(|(wire, _)| *wire == api).map(|(_, name)| *name)
}

// Returns the display name of a graphics API, or its wire text when it is unknown.
fn api_name(api: &str) -> String {
    api_label(api).map_or_else(|| api.to_string(), str::to_string)
}

// Returns the game's display name for a shader row.
pub fn shader_game_name(game_id: &str) -> String {
    game_meta(Some(game_id)).name
}

// ------------ Row Status ------------
// The decision order: a job, the recorder, the queue, why a game can't compile, off, unchecked, then its status.

// Returns the detail wording for what a queued item waits for, with its own start and idle words.
fn waiting_detail(waiting: ShaderWaitingFor, start: &'static str, idle: &'static str) -> &'static str {
    match waiting {
        ShaderWaitingFor::Start => start,
        ShaderWaitingFor::Idle => idle,
        ShaderWaitingFor::Battery => "shaders.queue.waitBattery",
        ShaderWaitingFor::Paused => "shaders.status.queuePaused",
        ShaderWaitingFor::Game => "shaders.status.waitsForGame",
        ShaderWaitingFor::Disabled => "shaders.status.waitsDisabled",
        ShaderWaitingFor::Busy => "shaders.status.waitsBusy",
        ShaderWaitingFor::NoCard => "shaders.status.waitsNoCard",
        ShaderWaitingFor::Disk => "shaders.queue.pausedDisk",
        ShaderWaitingFor::Turn => "shaders.status.waitsTurn",
    }
}

// Words the status of a game waiting in the compile queue by how it was queued and what it waits for.
fn queued_status(source: ShaderQueueSource, waiting_for: Option<ShaderWaitingFor>) -> ShaderRowStatus {
    let waiting = waiting_for.unwrap_or(ShaderWaitingFor::Turn);
    let (label, detail) = match source {
        ShaderQueueSource::Background => {
            let idle = "shaders.status.scheduledIdle";
            ("shaders.status.scheduled", waiting_detail(waiting, idle, idle))
        }
        ShaderQueueSource::Now if waiting == ShaderWaitingFor::Turn => {
            ("shaders.status.inQueue", "shaders.status.startsNext")
        }
        ShaderQueueSource::Now => {
            let next = "shaders.status.startsNext";
            ("shaders.status.inQueue", waiting_detail(waiting, next, next))
        }
        ShaderQueueSource::Manual => {
            let press = "shaders.status.pressStart";
            ("shaders.status.inQueue", waiting_detail(waiting, press, press))
        }
    };
    ShaderRowStatus::told(ShaderTone::Busy, label, detail)
}

// Words the status of a game waiting in the queue for a scan.
fn scan_queued_status(source: ShaderQueueSource, waiting_for: Option<ShaderWaitingFor>) -> ShaderRowStatus {
    let idle = "shaders.status.scheduledIdle";
    let start = if source == ShaderQueueSource::Background { idle } else { "shaders.status.startsNext" };
    let detail = waiting_detail(waiting_for.unwrap_or(ShaderWaitingFor::Turn), start, idle);
    ShaderRowStatus::told(ShaderTone::Busy, "shaders.status.scanWaiting", detail)
}

// Returns the short reason a game needs compiling again, or nothing for other reasons.
fn stale_key(why: ShaderWhy) -> Option<&'static str> {
    Some(match why {
        ShaderWhy::Driver => "shaders.status.why.driver",
        ShaderWhy::Api => "shaders.status.why.api",
        ShaderWhy::Damaged => "shaders.status.why.damaged",
        ShaderWhy::CacheGone => "shaders.status.why.cacheGone",
        ShaderWhy::CachePartlyGone => "shaders.status.why.cachePartlyGone",
        ShaderWhy::CacheMissed => "shaders.status.why.cacheMissed",
        ShaderWhy::New => "shaders.status.why.new",
        ShaderWhy::CanCompileMore => "shaders.status.canCompileMore",
        ShaderWhy::PlanChanged => "shaders.status.why.planChanged",
        _ => return None,
    })
}

// Returns the long explanation for a status reason, or nothing when it has none.
fn long_key(why: ShaderWhy) -> Option<&'static str> {
    Some(match why {
        ShaderWhy::LastFailed => "shaders.status.whyLong.lastFailed",
        ShaderWhy::NotPlanned => "shaders.status.whyLong.notPlanned",
        ShaderWhy::NothingFound => "shaders.status.whyLong.nothingFound",
        ShaderWhy::NeverCompiled => "shaders.status.whyLong.neverCompiled",
        ShaderWhy::Unfinished => "shaders.status.whyLong.unfinished",
        ShaderWhy::Driver => "shaders.status.whyLong.driver",
        ShaderWhy::Api => "shaders.status.whyLong.api",
        ShaderWhy::Damaged => "shaders.status.whyLong.damaged",
        ShaderWhy::CacheGone => "shaders.status.whyLong.cacheGone",
        ShaderWhy::CachePartlyGone => "shaders.status.whyLong.cachePartlyGone",
        ShaderWhy::CacheMissed => "shaders.status.whyLong.cacheMissed",
        ShaderWhy::New => "shaders.status.whyLong.new",
        ShaderWhy::TooBig => "shaders.status.whyLong.tooBig",
        ShaderWhy::CacheFull => "shaders.status.whyLong.cacheFull",
        ShaderWhy::GameCacheFull => "shaders.status.whyLong.gameCacheFull",
        ShaderWhy::Partly => "shaders.status.whyLong.partly",
        ShaderWhy::NewBelow => "shaders.status.whyLong.newBelow",
        ShaderWhy::Unreached => "shaders.status.whyLong.unreached",
        ShaderWhy::NotReached => "shaders.status.whyLong.notReached",
        ShaderWhy::CloseFirst => "shaders.status.whyLong.closeFirst",
        ShaderWhy::RunOnce => "shaders.status.whyLong.runOnce",
        _ => return None,
    })
}

// Returns a game's long explanation, with the new driver wording when the old driver is unnamed.
fn long_of(game: &ShaderGameStatus) -> Option<&'static str> {
    let unnamed = game.why_vars.from.as_deref().is_none_or(str::is_empty);
    if game.why == Some(ShaderWhy::Driver) && unnamed {
        return Some("shaders.status.whyLong.newDriver");
    }
    game.why.and_then(long_key)
}

// Words the status of a game with shaders ready to compile, by why it is not compiled.
fn ready_status(game: &ShaderGameStatus, note: Option<&'static str>) -> ShaderRowStatus {
    let long = long_of(game);
    let eta_secs = game.estimate_secs;
    let warn = |label, detail| ShaderRowStatus { note, long, ..ShaderRowStatus::told(ShaderTone::Warn, label, detail) };
    match game.why {
        Some(ShaderWhy::LastFailed) => ShaderRowStatus {
            long,
            ..ShaderRowStatus::told(ShaderTone::Bad, "shaders.status.lastFailed", "shaders.status.lastFailedDetail")
        },
        Some(ShaderWhy::NotPlanned) => warn("shaders.status.notCompiled", "shaders.status.notPlannedDetail"),
        Some(ShaderWhy::NothingFound) => ShaderRowStatus {
            long: if game.recordable { long } else { Some("shaders.status.whyLong.nothingFoundUpdate") },
            ..ShaderRowStatus::told(
                ShaderTone::Warn,
                "shaders.status.nothingFound",
                "shaders.status.nothingFoundDetail",
            )
        },
        Some(ShaderWhy::Unfinished) => ShaderRowStatus {
            count: Some(game.pending),
            total: Some(game.why_vars.total.unwrap_or(game.items)),
            vars: vec![("done", text(fmt_count(game.why_vars.done.unwrap_or(0.0))))],
            eta_secs,
            ..warn("shaders.status.unfinished", "shaders.status.unfinishedDetail")
        },
        _ => ShaderRowStatus {
            count: Some(game.pending),
            eta_secs,
            ..warn("shaders.status.notCompiled", "shaders.status.pendingDetail")
        },
    }
}

// Words the status of a game that needs compiling again, naming what changed.
fn stale_status(game: &ShaderGameStatus, note: Option<&'static str>) -> ShaderRowStatus {
    let from = game.why_vars.from.clone().unwrap_or_default();
    let to = game.why_vars.to.clone().unwrap_or_default();
    let (from, to) = if game.why == Some(ShaderWhy::Api) { (api_name(&from), api_name(&to)) } else { (from, to) };
    let detail = game.why.and_then(stale_key).unwrap_or("shaders.status.pendingDetail");
    ShaderRowStatus {
        note,
        long: long_of(game),
        count: Some(game.pending),
        vars: vec![("from", text(from)), ("to", text(to))],
        eta_secs: game.estimate_secs,
        ..ShaderRowStatus::told(ShaderTone::Warn, "shaders.status.needsCompiling", detail)
    }
}

// Words the status of a compiled game, warning when the compile fell short or the cache filled.
fn compiled_status(game: &ShaderGameStatus, note: Option<&'static str>, before_launch: &str) -> ShaderRowStatus {
    if game.items == 0.0 {
        let empty = ShaderRowStatus { note, ..ShaderRowStatus::new(ShaderTone::Idle, "shaders.status.empty") };
        return if game.recorded > 0.0 && game.record_enabled {
            ShaderRowStatus { detail: Some("shaders.status.noPipelinesDetail"), ..empty }
        } else {
            empty
        };
    }
    let long = long_of(game);
    let warn = |label, detail| ShaderRowStatus { note, long, ..ShaderRowStatus::told(ShaderTone::Warn, label, detail) };
    let good = |detail, count| ShaderRowStatus {
        note,
        count: Some(count),
        ..ShaderRowStatus::told(ShaderTone::Good, "shaders.status.compiled", detail)
    };
    let new_count = game.why_vars.count.unwrap_or(game.pending);
    match game.why {
        Some(ShaderWhy::Unreached) => warn("shaders.status.unreached", "shaders.status.unreachedDetail"),
        Some(ShaderWhy::NotReached) => warn("shaders.status.notReached", "shaders.status.notReachedDetail"),
        Some(ShaderWhy::CloseFirst) => ShaderRowStatus { long, ..good("shaders.status.closeFirst", game.items) },
        Some(ShaderWhy::RunOnce) => ShaderRowStatus { long, ..good("shaders.status.runOnce", game.items) },
        Some(ShaderWhy::TooBig) => warn("shaders.status.overLimit", "shaders.status.overLimitDetail"),
        Some(ShaderWhy::CacheFull) => warn("shaders.status.cacheFull", "shaders.status.cacheFullDetail"),
        Some(ShaderWhy::GameCacheFull) => warn("shaders.status.gameCacheFull", "shaders.status.gameCacheFullDetail"),
        Some(ShaderWhy::Partly) => ShaderRowStatus {
            count: Some(game.why_vars.refused.unwrap_or(game.refused.unwrap_or(0.0) + game.crashed)),
            total: Some(game.why_vars.items.unwrap_or(game.items)),
            ..warn("shaders.status.partly", "shaders.status.partlyDetail")
        },
        Some(ShaderWhy::NewBelow) => {
            let detail = if before_launch == "never" { "shaders.status.fewNewLater" } else { "shaders.status.fewNew" };
            ShaderRowStatus { long, ..good(detail, new_count) }
        }
        Some(ShaderWhy::CanCompileMore) => good("shaders.status.canCompileMore", new_count),
        _ => good("shaders.status.compiledDetail", game.items),
    }
}

// Words the status of a game waiting for a recording, by whether sharing is on.
fn needs_status(game: &ShaderGameStatus, sharing: bool) -> ShaderRowStatus {
    let (label, detail, long) = if sharing {
        ("shaders.status.waitingShared", "shaders.status.waitingSharedDetail", "shaders.status.whyLong.waitingShared")
    } else {
        ("shaders.status.sharingOff", "shaders.status.sharingOffDetail", "shaders.status.whyLong.sharingOff")
    };
    let long = (game.recordable && !game.record_enabled).then_some(long);
    ShaderRowStatus { long, ..ShaderRowStatus::told(ShaderTone::Info, label, detail) }
}

// Tells whether a game's plan is stale enough that its status is shown as not checked yet.
fn unchecked(game: &ShaderGameStatus) -> bool {
    game.plan_stale
        && (game.items == 0.0 || game.status == ShaderStatusCode::Compiled)
        && !matches!(
            game.why,
            Some(
                ShaderWhy::LastFailed
                    | ShaderWhy::Unreached
                    | ShaderWhy::NotReached
                    | ShaderWhy::CloseFirst
                    | ShaderWhy::RunOnce
            )
        )
}

// Words the status of a running job with its percent and time left, or nothing when it is not active.
fn job_status(job: &ShaderJob, entry: Option<&ShaderQueueEntry>) -> Option<ShaderRowStatus> {
    let busy =
        |label, percent| ShaderRowStatus { percent: Some(percent), ..ShaderRowStatus::new(ShaderTone::Busy, label) };
    match job.phase {
        ShaderPhase::Handing => {
            return Some(ShaderRowStatus { eta_secs: Some(job.eta), ..busy("shaders.status.handing", whole_percent(job)) })
        }
        ShaderPhase::Compiling | ShaderPhase::Scanning | ShaderPhase::Finishing => {}
        _ => return None,
    }
    let percent = if job.phase == ShaderPhase::Finishing { 100.0 } else { whole_percent(job) };
    if job_kind(job) == ShaderJobKind::Scan {
        return Some(busy("shaders.status.scanning", percent));
    }
    let waiting = entry.and_then(|e| e.waiting_for);
    let held = matches!(waiting, Some(ShaderWaitingFor::Paused | ShaderWaitingFor::Game | ShaderWaitingFor::Disk));
    let limit = memory_limit(Some(job), held);
    let stalled = stalled_minutes(Some(job));
    let timed = |label| {
        let base = ShaderRowStatus {
            workers: limit.map(|limit| limit.workers),
            threads: limit.map(|limit| limit.threads),
            ..busy(label, percent)
        };
        if stalled > 0.0 {
            ShaderRowStatus { detail: Some("shaders.queue.stalled"), count: Some(stalled), stalled: true, ..base }
        } else {
            ShaderRowStatus { eta_secs: Some(job.eta), ..base }
        }
    };
    if !job.prelaunch && entry.is_some_and(|e| e.source == ShaderQueueSource::Background) {
        return Some(timed("shaders.status.background"));
    }
    Some(if job.phase == ShaderPhase::Scanning {
        busy("shaders.status.checking", percent)
    } else {
        timed("shaders.status.compiling")
    })
}

// Words the recorder's status while it starts, records or is full, or nothing otherwise.
fn recorder_status(game: &ShaderGameStatus) -> Option<ShaderRowStatus> {
    let recorder = game.recorder.as_ref()?;
    if recorder.phase == ShaderRecorderPhase::Recording {
        let recording = ShaderRowStatus::new(ShaderTone::Busy, "shaders.status.recording");
        return Some(ShaderRowStatus { count: Some(recorder.new_shaders), ..recording });
    }
    if let Some(starting) = recorder_starting_key(recorder.phase) {
        return Some(ShaderRowStatus::new(ShaderTone::Busy, starting));
    }
    (recorder.phase == ShaderRecorderPhase::Full).then(|| {
        ShaderRowStatus::told(ShaderTone::Warn, "shaders.status.recordPaused", "shaders.status.recordPausedDetail")
    })
}

// Words why a game cannot compile, or nothing when no reason applies.
fn reason_status(game: &ShaderGameStatus, master: bool, sharing: bool) -> Option<ShaderRowStatus> {
    Some(match game.reason? {
        ShaderReason::NotDirectX => ShaderRowStatus {
            vars: vec![("api", text(api_name(&game.api)))],
            ..ShaderRowStatus::told(ShaderTone::Idle, "shaders.status.notDirectX", "shaders.status.notDirectXDetail")
        },
        ShaderReason::NeedsRecording if master => needs_status(game, sharing),
        ShaderReason::Gpu if game.api == "vulkan" => {
            ShaderRowStatus::told(ShaderTone::Idle, "shaders.status.gpuVulkan", "shaders.status.gpuVulkanDetail")
        }
        ShaderReason::Gpu => ShaderRowStatus::new(ShaderTone::Bad, "shaders.status.gpu"),
        ShaderReason::CacheOff => {
            ShaderRowStatus::told(ShaderTone::Warn, "shaders.status.cacheOff", "shaders.status.cacheOffDetail")
        }
        ShaderReason::CacheMissing => ShaderRowStatus::new(ShaderTone::Bad, "shaders.status.cacheMissing"),
        _ => return None,
    })
}

// Decides what a game's shader row says: a job, recorder, queue, reason, off, unchecked, then status.
pub fn shader_row_status(
    game: &ShaderGameStatus,
    live: Option<&ShaderJob>,
    master: bool,
    entry: Option<&ShaderQueueEntry>,
    before_launch: &str,
    vendor: Option<ShaderVendor>,
    sharing: bool,
) -> ShaderRowStatus {
    if let Some(status) = live.or(game.job.as_ref()).and_then(|job| job_status(job, entry)) {
        return status;
    }
    if let Some(status) = recorder_status(game) {
        return status;
    }
    if let Some(entry) = entry {
        if entry.kind == ShaderJobKind::Scan {
            return if entry.running {
                ShaderRowStatus {
                    percent: Some(0.0),
                    ..ShaderRowStatus::new(ShaderTone::Busy, "shaders.status.scanning")
                }
            } else {
                scan_queued_status(entry.source, entry.waiting_for)
            };
        }
        return queued_status(entry.source, entry.waiting_for);
    }
    if let Some(status) = reason_status(game, master, sharing) {
        return status;
    }
    if !game.enabled || !master {
        return ShaderRowStatus::new(ShaderTone::Idle, "shaders.status.off");
    }
    let partial = (game.coverage == ShaderCoverage::Partial).then(|| partial_note(game).status);
    let stages = (vendor == Some(ShaderVendor::Amd) && game.api == "dx11").then_some("shaders.status.amdPartial");
    let note = if game.recorded_only { Some("shaders.status.recordedOnly") } else { partial.or(stages) };
    if unchecked(game) {
        let told =
            ShaderRowStatus::told(ShaderTone::Idle, "shaders.status.unchecked", "shaders.status.uncheckedDetail");
        return ShaderRowStatus { note, ..told };
    }
    match game.status {
        ShaderStatusCode::Ready => ready_status(game, note),
        ShaderStatusCode::Stale => stale_status(game, note),
        _ => compiled_status(game, note, before_launch),
    }
}

// ------------ Sections ------------
// Ready games first by name, then the rest: normal, waiting for a recording, then unsupported or switched off.

#[derive(Clone, Debug, PartialEq)]
pub struct ShaderSections<'a> {
    pub ready: Vec<&'a ShaderGameStatus>,
    pub other: Vec<&'a ShaderGameStatus>,
}

// Ranks a game among the other games: normal first, then waiting for a recording, then off.
fn rank_of(game: &ShaderGameStatus) -> u8 {
    if game.reason == Some(ShaderReason::NeedsRecording) {
        1
    } else if !game.supported || !game.enabled {
        2
    } else {
        0
    }
}

// Splits the games into ready ones sorted by name and the rest sorted by rank, then name.
pub fn section_games<'a>(
    games: &'a [ShaderGameStatus],
    name_of: impl Fn(&str) -> String,
    master: bool,
) -> ShaderSections<'a> {
    let name = |game: &ShaderGameStatus| name_of(&game.game_id).to_lowercase();
    let (mut ready, mut other): (Vec<_>, Vec<_>) = games.iter().partition(|g| is_ready(g, master));
    ready.sort_by_cached_key(|g| name(g));
    other.sort_by_cached_key(|g| (rank_of(g), name(g)));
    ShaderSections { ready, other }
}

// ------------ Finished, Failure And Scan Wording ------------
// Each outcome is worded from its code, never from English the backend wrote.

#[derive(Clone, Debug, PartialEq)]
pub struct FinishedNote {
    pub key: &'static str,
    pub vars: Vars,
}

impl FinishedNote {
    // Creates a finished note with only its wording key.
    fn plain(key: &'static str) -> Self {
        FinishedNote { key, vars: Vec::new() }
    }
}

// Returns the count arguments for a wording, as a number and as formatted text.
fn counted(n: f64) -> Vars {
    vec![("count", num(n)), ("n", text(fmt_count(n)))]
}

// Returns the wording for a failure code, the general failure for an unknown one.
pub fn failure_key(code: Option<&str>) -> &'static str {
    match code.and_then(|code| code.parse::<ShaderFailureCode>().ok()) {
        Some(ShaderFailureCode::DataFolderMissing) => "shaders.failure.dataFolderMissing",
        Some(ShaderFailureCode::CompilerMissing) => "shaders.failure.compilerMissing",
        Some(ShaderFailureCode::CompilerStart) => "shaders.failure.compilerStart",
        Some(ShaderFailureCode::CompilerSilent) => "shaders.failure.compilerSilent",
        Some(ShaderFailureCode::CompilerCrashed) => "shaders.failure.compilerCrashed",
        Some(ShaderFailureCode::StoppedAtStart) => "shaders.failure.stoppedAtStart",
        Some(ShaderFailureCode::LargePages) => "shaders.failure.largePages",
        Some(ShaderFailureCode::DriverCrashed) => "shaders.failure.driverCrashed",
        Some(ShaderFailureCode::DriverHung) => "shaders.failure.driverHung",
        Some(ShaderFailureCode::Prepare) => "shaders.failure.prepare",
        Some(ShaderFailureCode::PackWrite) => "shaders.failure.packWrite",
        Some(ShaderFailureCode::StateWrite) => "shaders.failure.stateWrite",
        Some(ShaderFailureCode::ReadFailed) => "shaders.failure.readFailed",
        Some(ShaderFailureCode::Device) => "shaders.failure.device",
        Some(ShaderFailureCode::DriverRejectedAll) => "shaders.failure.driverRejectedAll",
        Some(ShaderFailureCode::CantBuildAll) => "shaders.failure.cantBuildAll",
        Some(ShaderFailureCode::PlanTime) => "shaders.failure.planTime",
        Some(ShaderFailureCode::PlanMemory) => "shaders.failure.planMemory",
        Some(ShaderFailureCode::NothingToCompile) => "shaders.failure.nothingToCompile",
        Some(ShaderFailureCode::NoCacheFile) => "shaders.failure.noCacheFile",
        Some(ShaderFailureCode::Other) | None => "shaders.failure.other",
    }
}

// Returns the wording for why a finished item was unsupported, a general one for unknown codes.
fn unsupported_key(code: Option<&str>) -> &'static str {
    match code {
        Some("notDirectX") => "shaders.finished.notDirectX",
        Some("needsRecording") => "shaders.finished.needsRecording",
        Some("gpu") => "shaders.finished.gpu",
        Some("notInstalled") => "shaders.finished.notInstalled",
        Some("cacheOff") => "shaders.finished.cacheOff",
        Some("cacheMissing") => "shaders.finished.cacheMissing",
        _ => "shaders.finished.unsupported",
    }
}

// Words what a finished scan found, or why it found nothing.
pub fn scan_note(found: &ShaderFinishedScan) -> FinishedNote {
    if found.blobs > 0.0 {
        let mut vars = counted(found.blobs);
        vars.push(("withShaders", text(fmt_count(found.with_shaders))));
        vars.push(("files", text(fmt_count(found.files))));
        return FinishedNote { key: "shaders.scan.found", vars };
    }
    FinishedNote::plain(if found.unreadable > 0.0 {
        "shaders.scan.nothingUnreadable"
    } else {
        "shaders.scan.nothingFound"
    })
}

// Words how a finished compile or scan ended, from its outcome code and counts.
pub fn finished_note(item: &ShaderFinishedItem) -> FinishedNote {
    match item.outcome {
        ShaderOutcome::Done => {
            let skipped = item.refused + item.skipped;
            if skipped > 0.0 {
                FinishedNote { key: "shaders.finished.doneSkipped", vars: counted(skipped) }
            } else {
                FinishedNote::plain("shaders.finished.done")
            }
        }
        ShaderOutcome::Nothing if item.refused > 0.0 => {
            let mut vars = counted(item.refused);
            vars.push(("kept", text(fmt_count(item.done))));
            FinishedNote { key: "shaders.finished.onlyRefused", vars }
        }
        ShaderOutcome::Nothing => FinishedNote::plain("shaders.finished.nothing"),
        ShaderOutcome::Stopped if item.total > 0.0 => FinishedNote {
            key: "shaders.finished.stoppedAt",
            vars: vec![("done", text(fmt_count(item.done))), ("total", text(fmt_count(item.total)))],
        },
        ShaderOutcome::Stopped => FinishedNote::plain("shaders.finished.stopped"),
        ShaderOutcome::Failed => FinishedNote::plain(failure_key(item.code.as_deref())),
        ShaderOutcome::Scanned => item.scan.as_ref().map_or(FinishedNote::plain("shaders.finished.scanned"), scan_note),
        ShaderOutcome::Unsupported => FinishedNote::plain(unsupported_key(item.code.as_deref())),
    }
}

pub const SHADER_NOTICE_MAX_AGE_MS: f64 = 15_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinishedNotice {
    Failed,
    Prelaunch,
    Unsupported,
}

// Tells which notice a recent finished item raises, or nothing when it is old or ran in the background.
pub fn finished_notice(item: &ShaderFinishedItem, now_ms: f64) -> Option<FinishedNotice> {
    if now_ms - item.at_ms > SHADER_NOTICE_MAX_AGE_MS {
        return None;
    }
    if item.outcome == ShaderOutcome::Failed && item.prelaunch {
        let code = item.code.as_deref().and_then(|code| code.parse::<ShaderFailureCode>().ok());
        return (code != Some(ShaderFailureCode::NothingToCompile)).then_some(FinishedNotice::Prelaunch);
    }
    if item.source == Some(ShaderQueueSource::Background) {
        return None;
    }
    match item.outcome {
        ShaderOutcome::Failed => Some(FinishedNotice::Failed),
        ShaderOutcome::Unsupported => Some(FinishedNotice::Unsupported),
        _ => None,
    }
}

// ------------ Shader Cache ------------
// The driver's shader cache and its limit as the Shaders page words, sets and warns about them, the recording limits,
// and the sharing status line with the settings it follows.

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const MIB: f64 = 1024.0 * 1024.0;
const BIG_COMPILE_BYTES: f64 = 16.0 * GIB;
const FIXED_FULL_SHARE: f64 = 0.9;
const GAME_FOOTPRINT_BYTES: f64 = 16.0 * GIB;
const RAM_SHARE: f64 = 0.9;

#[derive(Clone, Debug, PartialEq)]
pub struct GameBytes {
    pub game_id: String,
    pub bytes: f64,
}

// ------------ The Driver's Limit ------------
// Warnings about the cache as it is, whether a limit is already set, and the limit in words.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CacheWarning {
    Default,
    Full,
    FixedFull,
}

// Tells which cache warning to show, if any: a nearly full cap, the driver default, or a filling limit.
pub fn cache_warning(cache: &ShaderCache) -> Option<CacheWarning> {
    if let Some(cap) = truthy(cache.fixed_cap_bytes) {
        return (cache.cap_used_bytes.unwrap_or(0.0) >= cap * FIXED_FULL_SHARE).then_some(CacheWarning::FixedFull);
    }
    let limit = cache.limit.as_ref().filter(|limit| !limit.off)?;
    let bytes = limit.bytes.filter(|bytes| *bytes > 0.0)?;
    if limit.is_default {
        return Some(CacheWarning::Default);
    }
    (cache.used_bytes / bytes > 0.75).then_some(CacheWarning::Full)
}

// Tells whether the limit already set is the one a mode and size would ask for.
pub fn cache_limit_matches(limit: Option<&ShaderCacheLimit>, mode: ShaderCacheMode, gb: f64) -> bool {
    let Some(limit) = limit else {
        return false;
    };
    match mode {
        ShaderCacheMode::Default => limit.is_default,
        ShaderCacheMode::Unlimited => !limit.is_default && limit.bytes.is_none(),
        ShaderCacheMode::Off => !limit.is_default && limit.off,
        ShaderCacheMode::Size => !limit.is_default && limit.raw == gb * 1024.0,
    }
}

// ------------ The Cache Size Option ------------
// NVIDIA's limit as one dropdown: the driver's default, three sizes and no limit, with any other size already set
// listed in its place. A cache that is off shows as Off, which can't be picked; one that can't be read shows a dash.

pub const CACHE_SIZES_MB: [f64; 3] = [10_240.0, 51_200.0, 102_400.0];

// Gives the cache size dropdown's value for the limit, with a dash when it can't be read.
pub fn cache_size_value(limit: Option<&ShaderCacheLimit>) -> String {
    match limit {
        None => "–".to_string(),
        Some(limit) if limit.is_default => "default".to_string(),
        Some(limit) if limit.off => t("shaders.cache.mode.off"),
        Some(limit) if limit.bytes.is_none() => "unlimited".to_string(),
        Some(limit) => limit.raw.to_string(),
    }
}

// Lists the cache size choices, adding the size already set in its sorted place when it is not a preset.
pub fn cache_size_options(value: &str) -> Vec<(String, String)> {
    let mut sizes = CACHE_SIZES_MB.to_vec();
    if let Some(mb) = value.parse::<f64>().ok().filter(|mb| *mb > 0.0 && !sizes.contains(mb)) {
        sizes.push(mb);
        sizes.sort_by(f64::total_cmp);
    }
    let named = sizes.into_iter().map(|mb| (mb.to_string(), record_limit_text(mb)));
    let first = ("default".to_string(), t("shaders.cache.mode.default"));
    let last = ("unlimited".to_string(), t("shaders.cache.mode.unlimited"));
    std::iter::once(first).chain(named).chain([last]).collect()
}

// Turns a picked cache size value into the mode and gigabytes to ask the backend for.
pub fn cache_size_request(value: &str) -> Option<(ShaderCacheMode, Option<f64>)> {
    match value {
        "default" => Some((ShaderCacheMode::Default, None)),
        "unlimited" => Some((ShaderCacheMode::Unlimited, None)),
        mb => mb.parse::<f64>().ok().filter(|mb| *mb > 0.0).map(|mb| (ShaderCacheMode::Size, Some(mb / 1024.0))),
    }
}

// Returns the cache's limit in bytes, a fixed cap first, and nothing when off or unlimited.
pub fn cache_limit_bytes(cache: &ShaderCache) -> Option<f64> {
    cache.fixed_cap_bytes.or_else(|| cache.limit.as_ref().filter(|limit| !limit.off).and_then(|limit| limit.bytes))
}

// Words the driver's cache limit, with empty text when the limit is unknown.
pub fn limit_text(limit: Option<&ShaderCacheLimit>) -> String {
    let Some(limit) = limit else {
        return String::new();
    };
    let size = |bytes: f64| [("size", Arg::Text(fmt_bytes(bytes)))];
    match (limit.off, limit.is_default, limit.bytes) {
        (true, _, _) => t("shaders.cache.off"),
        (_, true, None) => t("shaders.cache.driverDefaultUnlimited"),
        (_, true, Some(bytes)) => tv("shaders.cache.driverDefault", &size(bytes)),
        (_, false, None) => t("shaders.cache.noLimit"),
        (_, false, Some(bytes)) => tv("shaders.cache.limit", &size(bytes)),
    }
}

// Words the per-game cache cap, or gives empty text when there is none.
pub fn per_game_text(cache: &ShaderCache) -> String {
    truthy(cache.game_cap_bytes)
        .map_or_else(String::new, |bytes| tv("shaders.cache.perGame", &[("size", Arg::Text(fmt_bytes(bytes)))]))
}

// Picks the note for a limit that can't be read or one that can't be changed.
pub fn cache_note_key(cache: &ShaderCache) -> &'static str {
    if cache.can_change {
        "shaders.cache.cantRead"
    } else {
        "shaders.cache.cantChange"
    }
}

// Tells whether the page may offer to raise the limit: changeable and not already unlimited.
pub fn can_raise_limit(cache: &ShaderCache) -> bool {
    let unlimited = cache.limit.as_ref().is_some_and(|limit| !limit.off && limit.bytes.is_none());
    cache.can_change && !unlimited
}

// ------------ What The Queue Adds ------------
// The one warning the queue shows about the cache it will fill, most pressing first.

vocab!(QueueWarningKind {
    #[default]
    CacheOff = "cacheOff",
    TooBig = "tooBig",
    Over = "over",
    Big = "big",
    Close = "close",
    AmdOver = "amdOver",
    AmdBig = "amdBig",
    GameTooBig = "gameTooBig",
    BigRam = "bigRam",
});

#[derive(Clone, Debug, PartialEq)]
pub struct QueueCacheWarning {
    pub kind: QueueWarningKind,
    pub bytes: f64,
    pub limit: Option<f64>,
    pub game_id: Option<String>,
    pub over: Option<f64>,
    pub games: Vec<GameBytes>,
}

impl QueueCacheWarning {
    // Builds a queue warning of one kind and size with every other detail left empty.
    fn of(kind: QueueWarningKind, bytes: f64) -> Self {
        QueueCacheWarning { kind, bytes, limit: None, game_id: None, over: None, games: Vec::new() }
    }
}

// Returns how much an item will grow the cache, never below zero.
fn growth_of(item: &ShaderQueueItem) -> f64 {
    item.cache_growth.unwrap_or(0.0).max(0.0)
}

// Returns the item with the largest size by the given measure, the first one on ties.
fn largest_by<'a>(
    items: &[&'a ShaderQueueItem],
    size: impl Fn(&ShaderQueueItem) -> f64,
) -> Option<&'a ShaderQueueItem> {
    items.iter().copied().fold(None, |top, item| match top {
        Some(top) if size(item) <= size(top) => Some(top),
        _ => Some(item),
    })
}

// Warns when a capped game alone outgrows the fixed cap or the queued growth overfills its room.
fn fixed_cap_warning(queued: &[&ShaderQueueItem], cap: f64, used: f64) -> Option<QueueCacheWarning> {
    let growing: Vec<&ShaderQueueItem> =
        queued.iter().copied().filter(|i| i.cache_capped && growth_of(i) > 0.0).collect();
    let planned: f64 = growing.iter().map(|i| growth_of(i)).sum();
    if let Some(largest) = largest_by(&growing, growth_of).filter(|largest| growth_of(largest) > cap) {
        return Some(QueueCacheWarning {
            limit: Some(cap),
            game_id: Some(largest.game_id.clone()),
            ..QueueCacheWarning::of(QueueWarningKind::AmdBig, growth_of(largest))
        });
    }
    let room = (cap - used).max(0.0);
    if planned <= room {
        return None;
    }
    let games = growing.iter().map(|i| GameBytes { game_id: i.game_id.clone(), bytes: growth_of(i) }).collect();
    Some(QueueCacheWarning {
        limit: Some(room),
        over: Some(planned - room),
        games,
        ..QueueCacheWarning::of(QueueWarningKind::AmdOver, planned)
    })
}

// Warns about the largest queued game whose estimated cache is bigger than the limit.
fn too_big_warning(queued: &[&ShaderQueueItem], limit: f64, kind: QueueWarningKind) -> Option<QueueCacheWarning> {
    let estimate = |item: &ShaderQueueItem| item.cache_estimate.unwrap_or(0.0);
    let over: Vec<&ShaderQueueItem> =
        queued.iter().copied().filter(|i| growth_of(i) > 0.0 && estimate(i) > limit).collect();
    let largest = largest_by(&over, estimate)?;
    Some(QueueCacheWarning {
        limit: Some(limit),
        game_id: Some(largest.game_id.clone()),
        ..QueueCacheWarning::of(kind, estimate(largest))
    })
}

// Picks the most pressing warning about how the queued compiles will fill the driver's cache.
pub fn queue_cache_warning(queue: &ShaderQueueState, cache: &ShaderCache) -> Option<QueueCacheWarning> {
    let queued: Vec<&ShaderQueueItem> = queue.items.iter().filter(|i| compiles(i)).collect();
    let largest = largest_by(&queued, growth_of)?;
    if let Some(cap) = truthy(cache.fixed_cap_bytes) {
        return fixed_cap_warning(&queued, cap, cache.cap_used_bytes.unwrap_or(0.0));
    }
    if let Some(cap) = truthy(cache.game_cap_bytes) {
        return too_big_warning(&queued, cap, QueueWarningKind::GameTooBig);
    }
    if cache.limit.as_ref().is_some_and(|limit| limit.off) {
        return Some(QueueCacheWarning::of(QueueWarningKind::CacheOff, 0.0));
    }
    let planned: f64 = queued.iter().map(|i| growth_of(i)).sum();
    let large = growth_of(largest) > BIG_COMPILE_BYTES;
    let big = large.then(|| QueueCacheWarning {
        game_id: Some(largest.game_id.clone()),
        ..QueueCacheWarning::of(QueueWarningKind::Big, growth_of(largest))
    });
    let Some(limit) = truthy(cache.limit.as_ref().and_then(|limit| limit.bytes)) else {
        return big;
    };
    if let Some(too_big) = too_big_warning(&queued, limit, QueueWarningKind::TooBig) {
        return Some(too_big);
    }
    let over = |kind| QueueCacheWarning { limit: Some(limit), ..QueueCacheWarning::of(kind, planned) };
    if large && cache.used_bytes + planned > limit {
        return Some(over(QueueWarningKind::Over));
    }
    if big.is_some() {
        return big;
    }
    (planned > 0.0 && cache.used_bytes + planned > limit * 0.9).then(|| over(QueueWarningKind::Close))
}

// Turns a big compile warning into a memory warning on NVIDIA when the game would run short of RAM.
pub fn with_game_memory(
    warning: Option<QueueCacheWarning>,
    queue: &ShaderQueueState,
    vendor: Option<ShaderVendor>,
    ram_gb: f64,
) -> Option<QueueCacheWarning> {
    let warning = warning?;
    if warning.kind != QueueWarningKind::Big || vendor != Some(ShaderVendor::Nvidia) || ram_gb <= 0.0 {
        return Some(warning);
    }
    let item = queue.items.iter().find(|item| Some(&item.game_id) == warning.game_id.as_ref());
    let cache = item.and_then(|item| item.cache_estimate).unwrap_or(0.0).max(warning.bytes);
    let short = cache / 2.0 + GAME_FOOTPRINT_BYTES > ram_gb * GIB * RAM_SHARE;
    Some(QueueCacheWarning { kind: if short { QueueWarningKind::BigRam } else { warning.kind }, ..warning })
}

// ------------ Recordings ------------
// The recording size limits offered and when a recording has reached one.

pub const RECORD_LIMITS_MB: [f64; 7] = [256.0, 512.0, 1024.0, 2048.0, 4096.0, 8192.0, 0.0];

// Words a recording size limit in megabytes below one gigabyte and in gigabytes above.
pub fn record_limit_text(limit_mb: f64) -> String {
    if limit_mb < 1024.0 {
        return tv("format.mb", &[("n", Arg::Number(limit_mb))]);
    }
    tv("format.gb", &[("n", Arg::Number((limit_mb / 1024.0 * 10.0).round() / 10.0))])
}

// Tells whether a game's recording, less what is kept aside, has reached a nonzero limit.
pub fn record_limit_reached(game: &ShaderGameStatus, limit_mb: f64) -> bool {
    limit_mb > 0.0 && game.recording_bytes - game.recording_aside_bytes >= limit_mb * MIB
}

// ------------ Sharing Status ------------
// The line said about peebify.net, whether it is trouble worth showing and offers Check now, and the sharing settings
// it follows.

const OFFLINE_RETRY_MS: f64 = 5.0 * 60_000.0;

#[derive(Clone, Debug, PartialEq)]
pub struct CloudLine {
    pub tone: ShaderTone,
    pub key: &'static str,
    pub vars: Vars,
}

impl CloudLine {
    // Builds a sharing line of one tone and key with no values filled in.
    fn plain(tone: ShaderTone, key: &'static str) -> Self {
        CloudLine { tone, key, vars: Vec::new() }
    }
}

// Words the time until the next try, never less than a minute.
fn retry_in(cloud: &CloudStatus, now_ms: f64, fallback_ms: f64) -> Arg {
    Arg::Text(fmt_secs(60f64.max((cloud.retry_at_ms.unwrap_or(fallback_ms) - now_ms) / 1000.0)))
}

// Words the sharing status line for peebify.net from the cloud state, with its tone.
pub fn cloud_line(cloud: &CloudStatus, now_ms: f64) -> CloudLine {
    match cloud.state {
        CloudState::Synced => CloudLine::plain(ShaderTone::Good, "shaders.cloud.synced"),
        CloudState::Checking if cloud.uploading => CloudLine::plain(ShaderTone::Busy, "shaders.cloud.uploading"),
        CloudState::Checking => CloudLine::plain(ShaderTone::Busy, "shaders.cloud.checking"),
        CloudState::Offline => {
            let time = retry_in(cloud, now_ms, now_ms + OFFLINE_RETRY_MS);
            if cloud.have > 0.0 {
                let vars =
                    vec![("count", Arg::Number(cloud.have)), ("n", Arg::Text(fmt_count(cloud.have))), ("time", time)];
                CloudLine { tone: ShaderTone::Idle, key: "shaders.cloud.offline", vars }
            } else {
                CloudLine { tone: ShaderTone::Idle, key: "shaders.cloud.offlineEmpty", vars: vec![("time", time)] }
            }
        }
        CloudState::Unavailable => CloudLine::plain(ShaderTone::Idle, "shaders.cloud.unavailable"),
        CloudState::Off => CloudLine::plain(ShaderTone::Idle, "shaders.cloud.off"),
        CloudState::Paused => CloudLine::plain(ShaderTone::Idle, "shaders.cloud.paused"),
        CloudState::Waiting => CloudLine {
            tone: ShaderTone::Idle,
            key: "shaders.cloud.waiting",
            vars: vec![("time", retry_in(cloud, now_ms, now_ms))],
        },
        CloudState::Error => {
            let error = cloud.error.as_deref().map(|e| e.trim().trim_end_matches('.')).filter(|e| !e.is_empty());
            match error {
                Some(error) => CloudLine {
                    tone: ShaderTone::Warn,
                    key: "shaders.cloud.error",
                    vars: vec![("error", Arg::Text(error.to_string()))],
                },
                None => CloudLine::plain(ShaderTone::Warn, "shaders.cloud.errorUnknown"),
            }
        }
    }
}

// Tells whether the sharing line should offer Check now.
pub fn offers_check_now(cloud: &CloudStatus) -> bool {
    matches!(cloud.state, CloudState::Offline | CloudState::Error | CloudState::Synced)
}

// Tells whether a setting is anything but false, so a missing one counts as on.
fn not_false(values: &HashMap<String, String>, key: &str) -> bool {
    values.get(key).map(String::as_str) != Some("false")
}

// Tells whether shared shaders are downloaded, needing both pre-compilation and downloads on.
pub fn shares_download(values: &HashMap<String, String>) -> bool {
    not_false(values, "shaderPrecompile") && not_false(values, "shaderShareDownload")
}

// Picks the share upload description, with its own wording for Intel graphics.
pub fn share_upload_key(vendor: Option<ShaderVendor>) -> &'static str {
    if vendor == Some(ShaderVendor::Intel) {
        "shaders.options.shareUpload.descriptionIntel"
    } else {
        "shaders.options.shareUpload.description"
    }
}

// Picks the recording consent message for Intel, for uploads on, or for a recording kept on this PC.
pub fn record_consent_key(values: &HashMap<String, String>, vendor: Option<ShaderVendor>) -> &'static str {
    if vendor == Some(ShaderVendor::Intel) {
        return "shaders.record.confirmMessageIntel";
    }
    if not_false(values, "shaderPrecompile") && not_false(values, "shaderShareUpload") {
        "shaders.record.confirmMessage"
    } else {
        "shaders.record.confirmMessageLocal"
    }
}

// ------------ Shader Chart Numbers ------------
// The numbers behind the Shaders charts: library buckets and counts, each game's share of the driver's cache
// (Windows' shader cache kept apart) and each game's recent speed.

// ------------ Library ------------
// Each game in one group, most specific reason first, and how many games each group holds.

vocab!(LibraryBucket {
    #[default]
    Current = "current",
    Pending = "pending",
    Attention = "attention",
    Off = "off",
});

pub const LIBRARY_BUCKETS: &[LibraryBucket] = LibraryBucket::ALL;

// Sorts a game into one library group, most specific reason first, and Off while shaders are off.
pub fn library_bucket(game: &ShaderGameStatus, master: bool) -> LibraryBucket {
    if !master {
        return LibraryBucket::Off;
    }
    if game.reason == Some(ShaderReason::NeedsRecording) {
        return LibraryBucket::Attention;
    }
    if !game.supported || !game.enabled {
        return LibraryBucket::Off;
    }
    if game.why == Some(ShaderWhy::LastFailed) {
        return LibraryBucket::Attention;
    }
    if is_ready(game, master) {
        return LibraryBucket::Pending;
    }
    let noted = matches!(
        game.why,
        Some(
            ShaderWhy::TooBig
                | ShaderWhy::CacheFull
                | ShaderWhy::GameCacheFull
                | ShaderWhy::Partly
                | ShaderWhy::Unreached
                | ShaderWhy::NotReached
        )
    );
    if game.coverage == ShaderCoverage::Partial || noted {
        LibraryBucket::Attention
    } else if game.items > 0.0 {
        LibraryBucket::Current
    } else {
        LibraryBucket::Off
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LibraryCounts {
    pub current: usize,
    pub pending: usize,
    pub attention: usize,
    pub off: usize,
}

impl LibraryCounts {
    // Returns how many games the given library group holds.
    pub fn of(&self, bucket: LibraryBucket) -> usize {
        match bucket {
            LibraryBucket::Current => self.current,
            LibraryBucket::Pending => self.pending,
            LibraryBucket::Attention => self.attention,
            LibraryBucket::Off => self.off,
        }
    }
}

// Counts the games in each library group, empty groups included.
pub fn library_counts(games: &[ShaderGameStatus], master: bool) -> LibraryCounts {
    let mut counts = LibraryCounts::default();
    for game in games {
        match library_bucket(game, master) {
            LibraryBucket::Current => counts.current += 1,
            LibraryBucket::Pending => counts.pending += 1,
            LibraryBucket::Attention => counts.attention += 1,
            LibraryBucket::Off => counts.off += 1,
        }
    }
    counts
}

// ------------ Cache Share ------------
// The driver's cache split by game, largest first, with what no game claims as one other slice.

#[derive(Clone, Debug, PartialEq)]
pub struct CacheSlice {
    pub game_id: Option<String>,
    pub bytes: f64,
}

// Returns a game's bytes in the driver's cache, leaving out Windows' shader cache.
pub fn driver_bytes(game: &ShaderGameStatus) -> f64 {
    match game.cache_on_disk {
        None => game.cache_bytes.unwrap_or(0.0),
        Some(on_disk) => (on_disk - game.windows_cache_bytes.unwrap_or(0.0)).max(0.0),
    }
}

// Splits the driver's cache by game, largest first, with any unclaimed bytes as one other slice.
pub fn cache_slices(games: &[ShaderGameStatus], used_bytes: f64) -> Vec<CacheSlice> {
    let mut slices: Vec<CacheSlice> = games
        .iter()
        .map(|g| CacheSlice { game_id: Some(g.game_id.clone()), bytes: driver_bytes(g) })
        .filter(|slice| slice.bytes > 0.0)
        .collect();
    slices.sort_by(|a, b| b.bytes.total_cmp(&a.bytes));
    let other = used_bytes - slices.iter().map(|slice| slice.bytes).sum::<f64>();
    if other > 0.0 {
        slices.push(CacheSlice { game_id: None, bytes: other });
    }
    slices
}

// Adds up every game's part of Windows' shader cache.
pub fn windows_bytes(games: &[ShaderGameStatus]) -> f64 {
    games.iter().map(|game| game.windows_cache_bytes.unwrap_or(0.0)).sum()
}

// ------------ Pipelines And Sources ------------
// How many pipelines the games that can compile have compiled and have left, and where a game's shaders come from.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PipelineTotals {
    pub compiled: f64,
    pub pending: f64,
}

// Adds up the compiled and pending pipelines of every game that can compile.
pub fn pipeline_totals(games: &[ShaderGameStatus], master: bool) -> PipelineTotals {
    let mut totals = PipelineTotals::default();
    for game in games.iter().filter(|game| can_compile(game, master)) {
        totals.compiled += game.compiled.max(0.0);
        totals.pending += game.pending;
    }
    totals
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShaderSources {
    pub files: f64,
    pub recorded: f64,
    pub shared: f64,
    pub total: f64,
}

// Counts a game's shaders by where they came from: its files, its recording and other players.
pub fn shader_sources(game: &ShaderGameStatus) -> ShaderSources {
    let (files, recorded, shared) = (game.shaders.max(0.0), game.recorded.max(0.0), game.shared.max(0.0));
    ShaderSources { files, recorded, shared, total: files + recorded + shared }
}

// ------------ Speed ------------
// A compile's speed sampled at most every two seconds, the last thirty kept, and forgotten once its game leaves the
// queue. Both return whether the history changed.

pub const RATE_SAMPLES: usize = 30;
pub const RATE_SAMPLE_MS: f64 = 2000.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RateHistory {
    pub at: f64,
    pub values: Vec<f64>,
}

// Records the running compile's speed at most every two seconds and tells whether the history changed.
pub fn next_rates(rates: &mut HashMap<String, RateHistory>, job: &ShaderJob, now_ms: f64) -> bool {
    let prev = rates.get(&job.game_id);
    let early = prev.is_some_and(|prev| now_ms - prev.at < RATE_SAMPLE_MS);
    if job.phase != ShaderPhase::Compiling || job.rate <= 0.0 || early {
        return false;
    }
    let mut values = prev.map(|prev| prev.values.clone()).unwrap_or_default();
    values.push(job.rate);
    let cut = values.len().saturating_sub(RATE_SAMPLES);
    values.drain(..cut);
    rates.insert(job.game_id.clone(), RateHistory { at: now_ms, values });
    true
}

// Forgets the speed of games no longer in the queue and tells whether any was dropped.
pub fn listed_rates(rates: &mut HashMap<String, RateHistory>, queue: &ShaderQueueState) -> bool {
    let listed: HashSet<&str> = queue.items.iter().map(|item| item.game_id.as_str()).collect();
    let before = rates.len();
    rates.retain(|id, _| listed.contains(id.as_str()));
    rates.len() != before
}

// ------------ Shader Queue ------------
// The compile queue as the Shaders page reads it: each game's place in it, the head and the waiting list, the reorders
// shown before the backend answers, and the running compile's progress line.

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

// Tells whether a compile in the queue has no plan yet, so the total time leaves it out.
pub fn unplanned_in_queue(items: &[ShaderQueueItem]) -> bool {
    items.iter().any(|item| compiles(item) && item.estimate_secs.is_none())
}

// ------------ Selection ------------
// Picking several waiting games: Ctrl-click adds or drops one, Shift-click takes the range from the last one picked
// (with Ctrl it adds the range), and a plain click lets go of them all.

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    pub selected: Vec<String>,
    pub anchor: Option<String>,
}

// Works out the picked games after a click on one, kept in the list's order.
pub fn next_selection(ids: &[String], now: &Selection, id: &str, ctrl: bool, shift: bool) -> Selection {
    let in_order = |picked: &dyn Fn(&String) -> bool| ids.iter().filter(|x| picked(x)).cloned().collect();
    if shift {
        let from = now.anchor.clone().filter(|anchor| ids.contains(anchor)).unwrap_or_else(|| id.to_string());
        let at = |x: &str| ids.iter().position(|y| y == x);
        let (Some(a), Some(b)) = (at(&from), at(id)) else {
            return now.clone();
        };
        let (low, high) = (a.min(b), a.max(b));
        let range = &ids[low..=high];
        let selected = in_order(&|x| range.contains(x) || (ctrl && now.selected.contains(x)));
        return Selection { selected, anchor: Some(from) };
    }
    if ctrl {
        let had = now.selected.iter().any(|x| x == id);
        let selected = in_order(&|x| if x == id { !had } else { now.selected.contains(x) });
        return Selection { selected, anchor: Some(id.to_string()) };
    }
    Selection::default()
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

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::views::data::{default_value, self as game_list, GameId, SettingsCategory, SETTINGS_SECTIONS};
    use crate::views::ipc::{
        ShaderCacheVerdict as Verdict, ShaderCoverage as Coverage, ShaderEngine, ShaderJobKind as Kind,
        ShaderOutcome as Outcome, ShaderPhase as Phase, ShaderQueueItem, ShaderQueueSource as Source,
        ShaderReason as Reason, ShaderRecorder, ShaderRecorderPhase as Rec, ShaderStatusCode, ShaderStatusCode as Code,
        ShaderVendor as Vendor, ShaderWaitingFor, ShaderWaitingFor as Wait, ShaderWhy as Why, ShaderWhyVars,
    };
    use crate::views::text::{has, t};

    use super::ShaderTone::{Bad, Busy, Good, Idle, Info, Warn};
    use super::{library_bucket, queue_entry, LibraryBucket, ShaderQueueEntry, *};

    // ------------ Shader Status Tests ------------
    // What each game's row says and what a game can do, the sections, the finished, failure and scan wording, the small
    // helpers and the shader settings; the fixtures the other shader tests share are here too.

    // ------------ Fixtures ------------
    // A compiled Unity DirectX 11 game, a compiling job, a queue item waiting for Start, and a queue of items.

    pub(crate) fn game() -> ShaderGameStatus {
        ShaderGameStatus {
            game_id: "bd2".into(),
            engine: Some(ShaderEngine::Unity),
            supported: true,
            status: Code::Compiled,
            api: "dx11".into(),
            enabled: true,
            shaders: 100.0,
            items: 80.0,
            compiled: 80.0,
            coverage: Coverage::Files,
            recordable: true,
            ..ShaderGameStatus::default()
        }
    }

    pub(crate) fn job() -> ShaderJob {
        ShaderJob { game_id: "bd2".into(), phase: Phase::Compiling, ..ShaderJob::default() }
    }

    pub(crate) fn item(game_id: &str) -> ShaderQueueItem {
        ShaderQueueItem { game_id: game_id.into(), waiting_for: Some(Wait::Start), ..ShaderQueueItem::default() }
    }

    pub(crate) fn queue(items: Vec<ShaderQueueItem>) -> ShaderQueueState {
        ShaderQueueState { items, ..ShaderQueueState::default() }
    }

    fn with(change: impl FnOnce(&mut ShaderGameStatus)) -> ShaderGameStatus {
        let mut g = game();
        change(&mut g);
        g
    }

    fn jobbed(change: impl FnOnce(&mut ShaderJob)) -> ShaderJob {
        let mut j = job();
        change(&mut j);
        j
    }

    fn entry(source: Source, kind: Kind, waiting_for: Option<Wait>, running: bool) -> ShaderQueueEntry {
        ShaderQueueEntry { kind, source, running, waiting_for, position: 1 }
    }

    fn manual() -> ShaderQueueEntry {
        entry(Source::Manual, Kind::Compile, Some(Wait::Start), false)
    }

    fn row(g: &ShaderGameStatus) -> ShaderRowStatus {
        shader_row_status(g, None, true, None, "always", None, true)
    }

    fn live(g: &ShaderGameStatus, j: &ShaderJob) -> ShaderRowStatus {
        shader_row_status(g, Some(j), true, None, "always", None, true)
    }

    fn queued(g: &ShaderGameStatus, e: ShaderQueueEntry) -> ShaderRowStatus {
        shader_row_status(g, None, true, Some(&e), "always", None, true)
    }

    fn both(g: &ShaderGameStatus, j: &ShaderJob, e: ShaderQueueEntry) -> ShaderRowStatus {
        shader_row_status(g, Some(j), true, Some(&e), "always", None, true)
    }

    fn on(g: &ShaderGameStatus, vendor: Vendor) -> ShaderRowStatus {
        shader_row_status(g, None, true, None, "always", Some(vendor), true)
    }

    fn off(g: &ShaderGameStatus) -> ShaderRowStatus {
        shader_row_status(g, None, false, None, "always", None, true)
    }

    fn short(key: Option<&'static str>) -> &'static str {
        key.map_or("", |key| key.strip_prefix("shaders.status.").unwrap_or(key))
    }

    fn brief(s: &ShaderRowStatus) -> (ShaderTone, &'static str, &'static str, &'static str) {
        (s.tone, short(Some(s.label)), short(s.detail), short(s.long))
    }

    fn label(s: ShaderRowStatus) -> &'static str {
        short(Some(s.label))
    }

    fn names(list: &[&ShaderGameStatus]) -> Vec<String> {
        list.iter().map(|g| g.game_id.clone()).collect()
    }

    fn counted_vars(n: f64, text: &str) -> Vars {
        vec![("count", Arg::Number(n)), ("n", Arg::Text(text.into()))]
    }

    // ------------ Row Status: Jobs And The Recorder ------------

    #[test]
    fn shows_a_running_compile_with_its_percent_and_time_left() {
        let s = live(&game(), &jobbed(|j| (j.done, j.total, j.eta) = (25.0, 100.0, 12.0)));
        assert_eq!((brief(&s), s.percent, s.eta_secs), ((Busy, "compiling", "", ""), Some(25.0), Some(12.0)));
    }

    #[test]
    fn tells_a_scan_of_the_games_files_from_the_check_before_a_compile() {
        let checking = jobbed(|j| j.phase = Phase::Scanning);
        assert_eq!(label(live(&game(), &checking)), "checking");
        let scan = jobbed(|j| (j.phase, j.kind, j.done, j.total) = (Phase::Scanning, Kind::Scan, 3.0, 4.0));
        let s = live(&game(), &scan);
        assert_eq!((label(s.clone()), s.percent), ("scanning", Some(75.0)));
        assert_eq!(live(&game(), &checking).percent, Some(0.0));
    }

    #[test]
    fn takes_the_kind_from_the_progress_job_with_or_without_a_queue_item() {
        let scanning = jobbed(|j| (j.phase, j.kind, j.done, j.total) = (Phase::Scanning, Kind::Scan, 1.0, 4.0));
        let s = live(&game(), &scanning);
        assert_eq!((label(s.clone()), s.percent), ("scanning", Some(25.0)));
        let s = row(&with(|g| g.job = Some(scanning)));
        assert_eq!((label(s.clone()), s.percent), ("scanning", Some(25.0)));
        let scan_entry = entry(Source::Manual, Kind::Scan, None, true);
        assert_eq!(label(both(&game(), &jobbed(|j| j.phase = Phase::Scanning), scan_entry)), "checking");
    }

    #[test]
    fn says_how_many_threads_a_compile_runs_only_while_its_memory_limit_holds_some_back() {
        let limited = jobbed(|j| (j.done, j.total, j.workers, j.threads) = (5.0, 50.0, Some(4.0), Some(32.0)));
        assert_eq!(memory_limit(Some(&limited), false), Some(MemoryLimit { workers: 4.0, threads: 32.0 }));
        let full = jobbed(|j| (j.workers, j.threads) = (Some(32.0), Some(32.0)));
        assert_eq!(memory_limit(Some(&full), false), None);
        assert_eq!(memory_limit(Some(&job()), false), None);
        assert_eq!(memory_limit(Some(&limited), true), None);
        let scanning = ShaderJob { phase: Phase::Scanning, ..limited.clone() };
        assert_eq!(memory_limit(Some(&scanning), false), None);
        assert_eq!(memory_limit(None, false), None);
        let s = live(&game(), &limited);
        assert_eq!((label(s.clone()), s.workers, s.threads), ("compiling", Some(4.0), Some(32.0)));
        let s = live(&game(), &full);
        assert_eq!((s.workers, s.threads), (None, None));
        let paused = entry(Source::Manual, Kind::Compile, Some(Wait::Paused), true);
        assert_eq!(both(&game(), &limited, paused).workers, None);
        let s = both(&game(), &limited, entry(Source::Background, Kind::Compile, None, true));
        assert_eq!((label(s.clone()), s.workers, s.threads), ("background", Some(4.0), Some(32.0)));
    }

    #[test]
    fn shows_a_compile_that_has_not_moved_for_a_minute_as_stalled_instead_of_a_time_left() {
        let s = live(&game(), &jobbed(|j| (j.done, j.total, j.eta, j.stalled_secs) = (5.0, 50.0, 9.0, Some(61.0))));
        assert_eq!((s.detail, s.count, s.stalled, s.eta_secs), (Some("shaders.queue.stalled"), Some(1.0), true, None));
        assert_eq!(stalled_minutes(Some(&jobbed(|j| j.stalled_secs = Some(179.0)))), 2.0);
        assert_eq!(stalled_minutes(Some(&jobbed(|j| j.stalled_secs = Some(0.0)))), 0.0);
        assert_eq!(stalled_minutes(None), 0.0);
    }

    #[test]
    fn finds_the_kind_of_a_job_and_whether_it_is_a_scan() {
        assert_eq!(job_kind(&jobbed(|j| j.kind = Kind::Scan)), Kind::Scan);
        assert_eq!(job_kind(&job()), Kind::Compile);
        assert_eq!(job_kind(&jobbed(|j| (j.kind, j.prelaunch) = (Kind::Scan, true))), Kind::Compile);
        assert!(is_scanning(Some(&jobbed(|j| (j.phase, j.kind) = (Phase::Scanning, Kind::Scan)))));
        assert!(!is_scanning(Some(&jobbed(|j| j.phase = Phase::Scanning))));
        assert!(!is_scanning(Some(&jobbed(|j| j.kind = Kind::Scan))));
        assert!(!is_scanning(None));
    }

    #[test]
    fn shows_a_waiting_scan_as_a_scan_and_not_as_a_compile_in_the_queue() {
        let idle = entry(Source::Background, Kind::Scan, Some(Wait::Idle), false);
        assert_eq!(brief(&queued(&with(|g| g.pending = 5.0), idle)), (Busy, "scanWaiting", "scheduledIdle", ""));
        let next = entry(Source::Now, Kind::Scan, Some(Wait::Start), false);
        assert_eq!(brief(&queued(&game(), next)), (Busy, "scanWaiting", "startsNext", ""));
        assert_eq!(label(queued(&game(), entry(Source::Now, Kind::Scan, None, true))), "scanning");
    }

    #[test]
    fn shows_a_running_background_compile_as_background_work_not_as_compiling() {
        let background = entry(Source::Background, Kind::Compile, None, true);
        let compiling = jobbed(|j| (j.done, j.total, j.eta) = (25.0, 100.0, 30.0));
        let s = both(&game(), &compiling, background);
        assert_eq!((brief(&s), s.percent, s.eta_secs), ((Busy, "background", "", ""), Some(25.0), Some(30.0)));
        assert_eq!(label(both(&game(), &jobbed(|j| j.phase = Phase::Scanning), background)), "background");
        assert_eq!(label(both(&game(), &ShaderJob { prelaunch: true, ..compiling.clone() }, background)), "compiling");
        assert_eq!(label(both(&game(), &compiling, entry(Source::Manual, Kind::Compile, None, true))), "compiling");
    }

    #[test]
    fn keeps_a_launch_compile_that_is_finishing_busy_instead_of_waiting_for_its_turn() {
        let finishing = jobbed(|j| (j.phase, j.done, j.total, j.prelaunch) = (Phase::Finishing, 80.0, 80.0, true));
        let pending = with(|g| g.pending = 80.0);
        let s = both(&pending, &finishing, entry(Source::Manual, Kind::Compile, None, true));
        assert_eq!((brief(&s), s.percent), ((Busy, "compiling", "", ""), Some(100.0)));
        let s = live(&pending, &jobbed(|j| (j.phase, j.prelaunch) = (Phase::Finishing, true)));
        assert_eq!((label(s.clone()), s.percent), ("compiling", Some(100.0)));
    }

    #[test]
    fn shows_a_live_recording_with_the_shaders_this_session_added_not_the_recordings_total() {
        let recorder = ShaderRecorder { phase: Rec::Recording, hooked: true, total: 1042.0, new_shaders: 42.0 };
        let s = row(&with(|g| (g.recorded, g.recorder) = (1042.0, Some(recorder))));
        assert_eq!((brief(&s), s.count), ((Busy, "recording", "", ""), Some(42.0)));
    }

    #[test]
    fn shows_where_a_recorder_is_before_it_records_and_a_recording_paused_at_its_limit() {
        let at =
            |phase| with(|g| g.recorder = Some(ShaderRecorder { phase, total: 10.0, ..ShaderRecorder::default() }));
        assert_eq!(brief(&row(&at(Rec::Waiting))), (Busy, "recorderWaiting", "", ""));
        assert_eq!(label(row(&at(Rec::Attaching))), "recorderAttaching");
        assert_eq!(label(row(&at(Rec::Attached))), "recorderAttached");
        assert_eq!(brief(&row(&at(Rec::Full))), (Warn, "recordPaused", "recordPausedDetail", ""));
        assert_eq!(label(row(&at(Rec::Failed))), "compiled");
        let (attached, full) = (at(Rec::Attached), at(Rec::Full));
        assert_eq!([recorder_starting(&attached), recorder_busy(&attached)], [true, true]);
        assert_eq!([recorder_starting(&full), recorder_busy(&full), recorder_busy(&game())], [false, false, false]);
        assert_eq!(label(live(&at(Rec::Waiting), &jobbed(|j| (j.done, j.total) = (10.0, 80.0)))), "compiling");
    }

    // ------------ Row Status: Shared Recordings ------------

    fn needs() -> ShaderGameStatus {
        with(|g| (g.supported, g.reason, g.coverage) = (false, Some(Reason::NeedsRecording), Coverage::None))
    }

    #[test]
    fn says_a_game_that_compiles_from_shared_recordings_waits_for_them_or_has_sharing_off() {
        assert_eq!(brief(&row(&needs())), (Info, "waitingShared", "waitingSharedDetail", "whyLong.waitingShared"));
        let sharing_off = shader_row_status(&needs(), None, true, None, "always", None, false);
        assert_eq!(brief(&sharing_off), (Info, "sharingOff", "sharingOffDetail", "whyLong.sharingOff"));
        let master_off = shader_row_status(&needs(), None, false, None, "always", None, false);
        assert_eq!(master_off, ShaderRowStatus::new(Idle, "shaders.status.off"));
        let gpu = ShaderGameStatus { recordable: false, record_block: Some(ShaderRecordBlock::Gpu), ..needs() };
        assert_eq!(row(&gpu).long, None);
        assert_eq!(row(&ShaderGameStatus { record_enabled: true, ..needs() }).long, None);
        for key in ["shaders.status.whyLong.waitingShared", "shaders.status.whyLong.sharingOff"] {
            assert!(t(key).contains("peebify.net") && t(key).contains("optional"), "{key}");
        }
        for key in ["shaders.status.waitingSharedDetail", "shaders.status.sharingOffDetail"] {
            assert!(!t(key).split(|c: char| !c.is_alphanumeric()).any(|word| word == "Record"), "{key}");
        }
        let unsupported = tv("app.shaderUnsupported.needsRecording", &[("game", Arg::Text("BD2".into()))]);
        assert!(unsupported.contains("shared on peebify.net"));
    }

    #[test]
    fn keeps_the_recording_card_for_a_recording_on_disk_or_a_reason_it_cant_record() {
        assert!(shows_recording_card(&game()));
        let cut =
            |block, bytes| with(|g| (g.recordable, g.record_block, g.recording_bytes) = (false, Some(block), bytes));
        assert!(shows_recording_card(&cut(ShaderRecordBlock::Gpu, 0.0)));
        assert!(shows_recording_card(&cut(ShaderRecordBlock::Blocked, 0.0)));
        assert!(!shows_recording_card(&cut(ShaderRecordBlock::NotDirectX, 0.0)));
        assert!(shows_recording_card(&cut(ShaderRecordBlock::NotDirectX, 4096.0)));
    }

    #[test]
    fn shows_the_traversal_card_for_direct3d_12_games_also_when_the_fix_is_blocked() {
        let cut = |block| with(|g| g.traversal_block = block);
        assert!(shows_traversal_card(&cut(None)));
        assert!(shows_traversal_card(&cut(Some(ShaderTraversalBlock::Gpu))));
        assert!(shows_traversal_card(&cut(Some(ShaderTraversalBlock::Blocked))));
        assert!(!shows_traversal_card(&cut(Some(ShaderTraversalBlock::NotDx12))));
    }

    #[test]
    fn tells_an_amd_card_what_an_nvidia_card_is_told_about_a_game_without_a_recording() {
        let blocked = ShaderGameStatus { recordable: false, record_block: Some(ShaderRecordBlock::Blocked), ..needs() };
        let amd = on(&blocked, Vendor::Amd);
        assert_eq!(brief(&amd), (Info, "waitingShared", "waitingSharedDetail", ""));
        assert_eq!(on(&blocked, Vendor::Nvidia), amd);
        let recordable = ShaderGameStatus { recordable: true, record_block: None, ..blocked };
        assert_eq!(on(&recordable, Vendor::Amd).long, Some("shaders.status.whyLong.waitingShared"));
        assert!(shows_recording_card(&with(|g| (g.recordable, g.record_block) = (true, None))));
    }

    // ------------ Row Status: The Queue ------------

    fn detail_for(source: Source, kind: Kind, waiting: Wait) -> &'static str {
        short(queued(&game(), entry(source, kind, Some(waiting), false)).detail)
    }

    #[test]
    fn never_calls_a_queued_game_waiting_to_compile() {
        assert_eq!(brief(&queued(&game(), manual())), (Busy, "inQueue", "pressStart", ""));
        let background = entry(Source::Background, Kind::Compile, Some(Wait::Idle), false);
        assert_eq!(brief(&queued(&game(), background)), (Busy, "scheduled", "scheduledIdle", ""));
        assert_eq!(detail_for(Source::Background, Kind::Compile, Wait::Game), "waitsForGame");
        assert_eq!(detail_for(Source::Now, Kind::Compile, Wait::Start), "startsNext");
    }

    #[test]
    fn says_a_queued_game_waits_for_the_compile_before_it_or_for_its_download() {
        for source in [Source::Manual, Source::Background] {
            for kind in [Kind::Compile, Kind::Scan] {
                assert_eq!(detail_for(source, kind, Wait::Turn), "waitsTurn");
                assert_eq!(detail_for(source, kind, Wait::Busy), "waitsBusy");
            }
        }
        assert_eq!(detail_for(Source::Now, Kind::Compile, Wait::Turn), "startsNext");
        assert_eq!(detail_for(Source::Now, Kind::Compile, Wait::Busy), "waitsBusy");
        assert_eq!(detail_for(Source::Now, Kind::Compile, Wait::Game), "waitsForGame");
        assert_eq!(detail_for(Source::Manual, Kind::Compile, Wait::Game), "waitsForGame");
    }

    #[test]
    fn says_whether_a_held_back_game_waits_for_pre_compilation_its_download_or_a_graphics_card() {
        for source in [Source::Manual, Source::Background, Source::Now] {
            assert_eq!(detail_for(source, Kind::Compile, Wait::Disabled), "waitsDisabled");
            assert_eq!(detail_for(source, Kind::Compile, Wait::Busy), "waitsBusy");
            assert_eq!(detail_for(source, Kind::Compile, Wait::NoCard), "waitsNoCard");
            assert_eq!(detail_for(source, Kind::Scan, Wait::Disabled), "waitsDisabled");
        }
        for key in ["shaders.status.waitsDisabled", "shaders.status.waitsBusy", "shaders.status.waitsNoCard"] {
            assert_ne!(t(key), key);
        }
    }

    #[test]
    fn says_a_queued_game_waits_for_the_charger() {
        assert_eq!(detail_for(Source::Background, Kind::Compile, Wait::Battery), "shaders.queue.waitBattery");
        assert_eq!(detail_for(Source::Background, Kind::Scan, Wait::Battery), "shaders.queue.waitBattery");
    }

    // ------------ Row Status: Why A Game Needs Compiling ------------

    #[test]
    fn says_when_a_compile_didnt_reach_the_games_cache() {
        let missed = with(|g| g.why = Some(Why::Unreached));
        assert_eq!(brief(&row(&missed)), (Warn, "unreached", "unreachedDetail", "whyLong.unreached"));
        assert_eq!(library_bucket(&missed, true), LibraryBucket::Attention);
    }

    #[test]
    fn says_when_compiled_pipelines_havent_gone_into_the_games_cache_yet() {
        let waiting = with(|g| g.why = Some(Why::NotReached));
        assert_eq!(brief(&row(&waiting)), (Warn, "notReached", "notReachedDetail", "whyLong.notReached"));
        assert_eq!(library_bucket(&waiting, true), LibraryBucket::Attention);
        assert_eq!(label(row(&ShaderGameStatus { plan_stale: true, ..waiting })), "notReached");
    }

    #[test]
    fn a_compile_waiting_for_the_game_to_close_or_run_once_reads_up_to_date_with_what_to_do() {
        let closing = with(|g| g.why = Some(Why::CloseFirst));
        assert_eq!(brief(&row(&closing)), (Good, "compiled", "closeFirst", "whyLong.closeFirst"));
        assert_eq!(library_bucket(&closing, true), LibraryBucket::Current);
        let run = with(|g| g.why = Some(Why::RunOnce));
        assert_eq!(brief(&row(&run)), (Good, "compiled", "runOnce", "whyLong.runOnce"));
        assert_eq!(label(row(&ShaderGameStatus { plan_stale: true, ..run })), "compiled");
    }

    #[test]
    fn asks_for_a_compile_again_when_the_windows_shader_cache_was_damaged() {
        let damaged = with(|g| (g.status, g.why, g.items, g.pending) = (Code::Stale, Some(Why::Damaged), 40.0, 40.0));
        assert_eq!(brief(&row(&damaged)), (Warn, "needsCompiling", "why.damaged", "whyLong.damaged"));
    }

    #[test]
    fn shows_a_game_whose_last_compile_the_driver_refused_as_failed_until_it_is_queued_again() {
        let refused = with(|g| (g.status, g.why, g.pending) = (Code::Ready, Some(Why::LastFailed), 80.0));
        let refused = ShaderGameStatus { last_compile_ms: Some(5.0), ..refused };
        assert_eq!(brief(&row(&refused)), (Bad, "lastFailed", "lastFailedDetail", "whyLong.lastFailed"));
        assert_eq!(label(queued(&refused, manual())), "inQueue");
        assert_eq!(label(off(&refused)), "off");
    }

    #[test]
    fn keeps_a_game_amds_full_cache_trimmed_compiled_and_says_why() {
        let trimmed = with(|g| (g.why, g.items, g.compiled) = (Some(Why::CacheFull), 40.0, 40.0));
        let trimmed = ShaderGameStatus { cache_verdict: Some(Verdict::Full), ..trimmed };
        assert_eq!(brief(&row(&trimmed)), (Warn, "cacheFull", "cacheFullDetail", "whyLong.cacheFull"));
        let missed = with(|g| {
            (g.status, g.why, g.items, g.pending) = (Code::Stale, Some(Why::CacheMissed), 40.0, 40.0);
            g.cache_verdict = Some(Verdict::Missed);
        });
        assert_eq!(brief(&row(&missed)), (Warn, "needsCompiling", "why.cacheMissed", "whyLong.cacheMissed"));
    }

    #[test]
    fn keeps_a_game_whose_own_intel_cache_share_is_full_compiled_and_says_why() {
        let full = with(|g| (g.why, g.items, g.compiled) = (Some(Why::GameCacheFull), 40.0, 40.0));
        let full = ShaderGameStatus { cache_verdict: Some(Verdict::GameFull), ..full };
        let s = on(&full, Vendor::Intel);
        assert_eq!(brief(&s), (Warn, "gameCacheFull", "gameCacheFullDetail", "whyLong.gameCacheFull"));
        assert_eq!(s.note, None);
        assert_eq!(library_bucket(&full, true), LibraryBucket::Attention);
        let dx12 =
            with(|g| (g.api, g.status, g.ready, g.why) = ("dx12".into(), Code::Ready, true, Some(Why::NeverCompiled)));
        let dx12 = ShaderGameStatus { pending: 9.0, compiled: 0.0, ..dx12 };
        assert_eq!(label(on(&dx12, Vendor::Intel)), "notCompiled");
        assert_eq!(on(&game(), Vendor::Intel).note, None);
    }

    #[test]
    fn explains_why_a_game_cant_compile_most_specific_reason_first() {
        let cannot = |reason| with(|g| (g.supported, g.reason) = (false, Some(reason)));
        assert_eq!(row(&cannot(Reason::NeedsRecording)).tone, Info);
        assert_eq!(row(&cannot(Reason::Gpu)), ShaderRowStatus::new(Bad, "shaders.status.gpu"));
        let vulkan = row(&ShaderGameStatus { api: "vulkan".into(), ..cannot(Reason::Gpu) });
        assert_eq!(brief(&vulkan), (Idle, "gpuVulkan", "gpuVulkanDetail", ""), "Vulkan waits for NVIDIA");
        let s = row(&ShaderGameStatus { api: "vulkan".into(), ..cannot(Reason::NotDirectX) });
        assert_eq!(brief(&s), (Idle, "notDirectX", "notDirectXDetail", ""));
        assert_eq!(s.vars, [("api", Arg::Text("Vulkan".into()))]);
    }

    #[test]
    fn calls_a_ready_game_that_never_compiled_not_compiled_yet_with_or_without_a_plan() {
        let base = |why| with(|g| (g.ready, g.status, g.compiled, g.why) = (true, Code::Ready, 0.0, Some(why)));
        let ready = |why, items, pending| ShaderGameStatus { items, pending, ..base(why) };
        let unplanned = ready(Why::NotPlanned, 0.0, 0.0);
        assert_eq!(brief(&row(&unplanned)), (Warn, "notCompiled", "notPlannedDetail", "whyLong.notPlanned"));
        let planned = ShaderGameStatus { estimate_secs: Some(6.0), ..ready(Why::NeverCompiled, 40.0, 40.0) };
        let s = row(&planned);
        assert_eq!(brief(&s), (Warn, "notCompiled", "pendingDetail", "whyLong.neverCompiled"));
        assert_eq!((s.count, s.eta_secs), (Some(40.0), Some(6.0)));
        let why_vars = ShaderWhyVars { done: Some(2500.0), total: Some(4000.0), ..ShaderWhyVars::default() };
        let s = row(&ShaderGameStatus { why_vars, ..ready(Why::Unfinished, 4000.0, 1500.0) });
        assert_eq!(
            (brief(&s), s.total),
            ((Warn, "unfinished", "unfinishedDetail", "whyLong.unfinished"), Some(4000.0))
        );
        assert_eq!(s.vars, [("done", Arg::Text(fmt_number(2500.0, 0, 3)))]);
        assert_eq!(label(off(&unplanned)), "off");
        assert_eq!(label(row(&with(|g| g.items = 0.0))), "empty");
    }

    #[test]
    fn says_why_a_compiled_game_needs_compiling_again() {
        let stale = |why, from: &str, to: &str| {
            with(|g| {
                (g.ready, g.status, g.items, g.pending, g.compiled) = (true, Code::Stale, 4000.0, 4000.0, 0.0);
                (g.last_compile_ms, g.why) = (Some(5.0), Some(why));
                (g.why_vars.from, g.why_vars.to) = (Some(from.into()), Some(to.into()));
            })
        };
        let fresh = ShaderGameStatus { pending: 600.0, compiled: 3400.0, ..stale(Why::New, "", "") };
        let fresh =
            ShaderGameStatus { why_vars: ShaderWhyVars { count: Some(600.0), ..ShaderWhyVars::default() }, ..fresh };
        let s = row(&fresh);
        assert_eq!((brief(&s), s.count), ((Warn, "needsCompiling", "why.new", "whyLong.new"), Some(600.0)));
        let s = row(&stale(Why::Driver, "617.14", "618.02"));
        assert_eq!((brief(&s), s.count), ((Warn, "needsCompiling", "why.driver", "whyLong.driver"), Some(4000.0)));
        assert_eq!(s.vars, [("from", Arg::Text("617.14".into())), ("to", Arg::Text("618.02".into()))]);
        assert_eq!(row(&stale(Why::Driver, "", "618.02")).long, Some("shaders.status.whyLong.newDriver"));
        let api = row(&stale(Why::Api, "dx11", "dx12"));
        assert_eq!(short(api.detail), "why.api");
        assert_eq!(api.vars, [("from", Arg::Text("DirectX 11".into())), ("to", Arg::Text("DirectX 12".into()))]);
        let sentence = tv("shaders.status.whyLong.api", &api.vars);
        assert!(sentence.contains("DirectX 11") && sentence.contains("DirectX 12"));
    }

    #[test]
    fn separates_turned_off_needs_compiling_up_to_date_and_nothing_yet() {
        assert_eq!(label(row(&with(|g| (g.enabled, g.pending) = (false, 5.0)))), "off");
        let new =
            with(|g| (g.status, g.why, g.pending, g.estimate_secs) = (Code::Stale, Some(Why::New), 600.0, Some(9.0)));
        let s = row(&new);
        assert_eq!((s.tone, s.count, s.eta_secs), (Warn, Some(600.0), Some(9.0)));
        let many = |n: f64| ShaderWhyVars { count: Some(n), ..ShaderWhyVars::default() };
        let below = with(|g| (g.why, g.why_vars, g.pending, g.compiled) = (Some(Why::NewBelow), many(5.0), 5.0, 75.0));
        let s = row(&below);
        assert_eq!((brief(&s), s.count), ((Good, "compiled", "fewNew", "whyLong.newBelow"), Some(5.0)));
        let launch = |mode| short(shader_row_status(&below, None, true, None, mode, None, true).detail);
        assert_eq!((launch("quick"), launch("never")), ("fewNew", "fewNewLater"));
        assert_eq!(tv("shaders.status.fewNew", &counted_vars(5.0, "5")), "5 new, compiled before it next starts");
        let more = |status, n| {
            with(|g| (g.status, g.why, g.why_vars, g.pending) = (status, Some(Why::CanCompileMore), many(n), n))
        };
        let s = row(&more(Code::Stale, 600.0));
        assert_eq!((brief(&s), s.count), ((Warn, "needsCompiling", "canCompileMore", ""), Some(600.0)));
        let s = row(&more(Code::Compiled, 5.0));
        assert_eq!((brief(&s), s.count), ((Good, "compiled", "canCompileMore", ""), Some(5.0)));
        assert_eq!(
            tv("shaders.status.canCompileMore", &counted_vars(1.0, "1")),
            "Peebify can now compile 1 more pipeline"
        );
        let s = row(&game());
        assert_eq!((brief(&s), s.count), ((Good, "compiled", "compiledDetail", ""), Some(80.0)));
        assert_eq!(brief(&row(&with(|g| g.items = 0.0))), (Idle, "empty", "", ""));
        let recorded = with(|g| (g.items, g.recorded, g.record_enabled) = (0.0, 325.0, true));
        assert_eq!(short(row(&recorded).detail), "noPipelinesDetail");
        assert_eq!(
            row(&ShaderGameStatus { record_enabled: false, ..recorded }).detail,
            None,
            "it can't record them now"
        );
    }

    #[test]
    fn nothing_found_asks_for_a_recording_only_where_the_recorder_can_run() {
        let empty = with(|g| (g.status, g.why, g.items, g.compiled) = (Code::Ready, Some(Why::NothingFound), 0.0, 0.0));
        assert_eq!(row(&empty).long, Some("shaders.status.whyLong.nothingFound"));
        let blocked = ShaderGameStatus { recordable: false, ..empty };
        assert_eq!(row(&blocked).long, Some("shaders.status.whyLong.nothingFoundUpdate"));
    }

    #[test]
    fn says_a_game_whose_plan_is_stale_is_not_checked_yet_until_its_plan_is_made_again() {
        let unchecked = (Idle, "unchecked", "uncheckedDetail", "");
        let stale = with(|g| (g.plan_stale, g.ready) = (true, true));
        let recorded = ShaderGameStatus { items: 0.0, recorded: 325.0, ..stale.clone() };
        assert_eq!(brief(&row(&recorded)), unchecked);
        assert!(is_ready(&recorded, true));
        assert_eq!(brief(&row(&stale)), unchecked);
        let not_planned =
            ShaderGameStatus { status: Code::Ready, why: Some(Why::NotPlanned), items: 0.0, ..stale.clone() };
        assert_eq!(brief(&row(&not_planned)), unchecked);
        let due =
            ShaderGameStatus { status: Code::Ready, why: Some(Why::NeverCompiled), pending: 80.0, ..stale.clone() };
        let s = row(&due);
        assert_eq!((label(s.clone()), s.count), ("notCompiled", Some(80.0)));
        let failed =
            with(|g| (g.plan_stale, g.status, g.why, g.items) = (true, Code::Ready, Some(Why::LastFailed), 0.0));
        assert_eq!(label(row(&failed)), "lastFailed");
        assert_eq!(label(row(&with(|g| (g.plan_stale, g.why) = (true, Some(Why::Unreached))))), "unreached");
        assert_eq!(label(row(&ShaderGameStatus { enabled: false, ..stale })), "off");
    }

    #[test]
    fn calls_a_game_partly_compiled_when_the_driver_refused_or_crashed_on_too_much_of_its_plan() {
        let partly = with(|g| {
            (g.why, g.refused, g.crashed, g.compiled) = (Some(Why::Partly), Some(9.0), 3.0, 68.0);
            (g.why_vars.refused, g.why_vars.items) = (Some(12.0), Some(80.0));
        });
        let s = row(&partly);
        assert_eq!(brief(&s), (Warn, "partly", "partlyDetail", "whyLong.partly"));
        assert_eq!((s.count, s.total), (Some(12.0), Some(80.0)));
        assert_eq!(label(row(&with(|g| g.refused = Some(4.0)))), "compiled");
        let new = ShaderWhyVars { count: Some(600.0), ..ShaderWhyVars::default() };
        let stale = ShaderGameStatus { status: Code::Stale, why: Some(Why::New), why_vars: new, ..partly.clone() };
        assert_eq!(label(row(&stale)), "needsCompiling");
        let failed = ShaderGameStatus { status: Code::Ready, why: Some(Why::LastFailed), ..partly.clone() };
        assert_eq!(label(row(&failed)), "lastFailed");
        let unnamed = ShaderGameStatus { why_vars: ShaderWhyVars::default(), refused: None, ..partly };
        assert_eq!(row(&unnamed).count, Some(3.0));
    }

    #[test]
    fn holds_a_game_while_the_drivers_cache_is_off_or_its_folder_cant_be_reached() {
        let cannot = |reason| with(|g| (g.supported, g.reason) = (false, Some(reason)));
        let cache_off = ShaderRowStatus::told(Warn, "shaders.status.cacheOff", "shaders.status.cacheOffDetail");
        assert_eq!(row(&cannot(Reason::CacheOff)), cache_off);
        assert_eq!(brief(&row(&cannot(Reason::CacheMissing))), (Bad, "cacheMissing", "", ""));
    }

    #[test]
    fn says_when_the_driver_lost_a_compiled_games_cache_and_asks_to_raise_a_limit_it_cant_fit_in() {
        let gone = with(|g| {
            (g.status, g.why, g.pending, g.compiled) = (Code::Stale, Some(Why::CacheGone), 80.0, 0.0);
            (g.last_compile_ms, g.cache_verdict) = (Some(5.0), Some(Verdict::Gone));
        });
        let s = row(&gone);
        assert_eq!(brief(&s), (Warn, "needsCompiling", "why.cacheGone", "whyLong.cacheGone"));
        assert_eq!((s.count, s.note), (Some(80.0), None));
        let part = ShaderGameStatus {
            why: Some(Why::CachePartlyGone),
            cache_verdict: Some(Verdict::PartGone),
            ..gone.clone()
        };
        assert_eq!(short(row(&part).detail), "why.cachePartlyGone");
        assert_eq!(row(&ShaderGameStatus { coverage: Coverage::Partial, ..gone }).note, Some("shaders.status.partial"));
        let too_big = with(|g| (g.why, g.last_compile_ms) = (Some(Why::TooBig), Some(5.0)));
        let too_big = ShaderGameStatus { cache_verdict: Some(Verdict::OverLimit), ..too_big };
        assert_eq!(brief(&row(&too_big)), (Warn, "overLimit", "overLimitDetail", "whyLong.tooBig"));
        assert_eq!(label(row(&ShaderGameStatus { pending: 3.0, ..too_big.clone() })), "overLimit");
        assert_eq!(label(row(&ShaderGameStatus { enabled: false, ..too_big })), "off");
    }

    #[test]
    fn counts_what_the_driver_holds_in_a_row_or_the_running_compiles_progress() {
        let partly = with(|g| (g.items, g.compiled, g.pending, g.refused) = (80.0, 40.0, 30.0, Some(10.0)));
        assert_eq!(row_counts(&partly, None), RowCounts { done: 40.0, total: 80.0 });
        assert_eq!(percent_of(row_counts(&partly, None).done, 80.0).floor(), 50.0);
        let almost = with(|g| (g.items, g.compiled) = (1000.0, 999.0));
        assert_eq!(percent_of(row_counts(&almost, None).done, 1000.0).floor(), 99.0);
        let running = jobbed(|j| (j.done, j.total) = (5.0, 30.0));
        assert_eq!(row_counts(&partly, Some(&running)), RowCounts { done: 5.0, total: 30.0 });
        let scanning = ShaderJob { phase: Phase::Scanning, ..running };
        assert_eq!(row_counts(&partly, Some(&scanning)), RowCounts { done: 40.0, total: 80.0 });
        assert_eq!(
            row_counts(&with(|g| (g.items, g.compiled) = (0.0, 0.0)), None),
            RowCounts { done: 0.0, total: 0.0 }
        );
    }

    #[test]
    fn pipelines_this_gpu_cant_build_leave_the_total_so_a_complete_compile_reads_a_hundred_percent() {
        let complete = with(|g| (g.items, g.compiled, g.unsupported) = (10.0, 9.0, 1.0));
        assert_eq!(row_counts(&complete, None), RowCounts { done: 9.0, total: 9.0 });
        assert_eq!(percent_of(row_counts(&complete, None).done, 9.0), 100.0);
        let refused = with(|g| (g.items, g.compiled, g.unsupported, g.refused) = (10.0, 8.0, 1.0, Some(1.0)));
        assert_eq!(row_counts(&refused, None), RowCounts { done: 8.0, total: 9.0 }, "a refusal still shows");
        let none_left = with(|g| (g.items, g.compiled, g.unsupported) = (3.0, 0.0, 3.0));
        assert_eq!(row_counts(&none_left, None), RowCounts { done: 0.0, total: 0.0 });
    }

    #[test]
    fn notes_partial_coverage_a_recorded_only_plan_and_amds_vertex_shaders() {
        let partial = |pending, items| with(|g| (g.coverage, g.pending, g.items) = (Coverage::Partial, pending, items));
        assert_eq!(row(&partial(3.0, 80.0)).note, Some("shaders.status.partial"));
        assert_eq!(row(&partial(0.0, 0.0)).note, Some("shaders.status.partial"));
        assert_eq!(row(&with(|g| g.pending = 3.0)).note, None);
        let recorded_only = with(|g| g.recorded_only = true);
        let recorded_note = Some("shaders.status.recordedOnly");
        assert_eq!(row(&ShaderGameStatus { coverage: Coverage::Partial, ..recorded_only.clone() }).note, recorded_note);
        assert_eq!(row(&ShaderGameStatus { pending: 3.0, ..recorded_only.clone() }).note, recorded_note);
        assert_ne!(t("shaders.status.recordedOnly"), "shaders.status.recordedOnly");
        let amd = Some("shaders.status.amdPartial");
        assert_eq!(on(&game(), Vendor::Amd).note, amd);
        assert_eq!(on(&with(|g| (g.pending, g.status) = (3.0, Code::Ready)), Vendor::Amd).note, amd);
        assert_eq!(on(&game(), Vendor::Nvidia).note, None);
        assert_eq!(on(&with(|g| g.api = "dx12".into()), Vendor::Amd).note, None);
        assert_eq!(on(&partial(0.0, 80.0), Vendor::Amd).note, Some("shaders.status.partial"));
        assert_eq!(on(&recorded_only, Vendor::Amd).note, recorded_note);
        assert_ne!(t("shaders.status.amdPartial"), "shaders.status.amdPartial");
    }

    // ------------ What A Game Can Do ------------

    #[test]
    fn compiles_only_when_supported_switched_on_and_the_master_switch_is_on() {
        assert!(can_compile(&game(), true));
        assert!(!can_compile(&with(|g| g.enabled = false), true));
        assert!(!can_compile(&with(|g| g.supported = false), true));
        let needs_recording = with(|g| (g.supported, g.reason, g.pending) = (false, Some(Reason::NeedsRecording), 4.0));
        assert!(!can_compile(&needs_recording, true) && !is_ready(&needs_recording, true));
        assert!(!can_compile(&game(), false));
        assert!(!is_ready(&with(|g| (g.ready, g.pending) = (true, 2.0)), false));
        assert_eq!(label(off(&with(|g| g.pending = 2.0))), "off");
    }

    #[test]
    fn is_ready_exactly_when_the_backend_says_so() {
        assert!(is_ready(&with(|g| (g.ready, g.pending) = (true, 1.0)), true));
        assert!(is_ready(&with(|g| (g.ready, g.items, g.pending) = (true, 0.0, 0.0)), true));
        assert!(!is_ready(&with(|g| (g.ready, g.pending) = (false, 3.0)), true));
    }

    #[test]
    fn words_a_partial_game_for_whether_recording_is_on_or_can_be_turned_on() {
        let note = |status, scan| PartialNote { status, scan };
        let recording = note("shaders.status.partialRecording", "shaders.scan.partialRecording");
        assert_eq!(partial_note(&with(|g| g.record_enabled = true)), recording);
        assert_eq!(partial_note(&game()), note("shaders.status.partial", "shaders.scan.partial"));
        assert_eq!(
            partial_note(&with(|g| g.recordable = false)),
            note("shaders.status.partial", "shaders.scan.partialOnly")
        );
        let on = with(|g| (g.coverage, g.pending, g.record_enabled) = (Coverage::Partial, 3.0, true));
        assert_eq!(row(&on).note, Some("shaders.status.partialRecording"));
    }

    #[test]
    fn notes_mods_only_while_they_are_on() {
        assert_eq!(mods_note(&game()), None);
        assert_eq!(mods_note(&with(|g| g.mods_active = true)), Some("shaders.games.modsNote"));
    }

    #[test]
    fn counts_a_ready_game_as_addable_unless_it_is_already_queued() {
        let ready = |id: &str| with(|g| (g.game_id, g.ready) = (id.into(), true));
        let games = [ready("a"), ready("c"), with(|g| g.game_id = "d".into())];
        assert_eq!(names(&addable_games(&games, &ShaderQueueState::default(), true)), ["a", "c"]);
        assert_eq!(names(&addable_games(&games, &queue(vec![item("c")]), true)), ["a"]);
        assert!(addable_games(&games, &ShaderQueueState::default(), false).is_empty());
        assert_eq!(queue_entry(&queue(vec![item("c")]), "c").map(|e| e.position), Some(1));
    }

    // ------------ Sections ------------

    const NAMES: [(&str, &str); 4] = [("a", "Alpha"), ("b", "Bravo"), ("c", "Charlie"), ("d", "Delta")];

    fn name_of(id: &str) -> String {
        NAMES.iter().find(|(at, _)| *at == id).map_or_else(String::new, |(_, name)| name.to_string())
    }

    #[test]
    fn puts_games_that_are_ready_first_then_the_rest_with_switched_off_games_last() {
        let games = [
            with(|g| (g.game_id, g.enabled) = ("d".into(), false)),
            with(|g| g.game_id = "c".into()),
            with(|g| (g.game_id, g.ready, g.pending) = ("b".into(), true, 2.0)),
            with(|g| (g.game_id, g.ready, g.items) = ("a".into(), true, 0.0)),
        ];
        let sections = section_games(&games, name_of, true);
        assert_eq!(names(&sections.ready), ["a", "b"]);
        assert_eq!(names(&sections.other), ["c", "d"]);
        assert!(section_games(&games, name_of, false).ready.is_empty());
    }

    // ------------ Finished Notes And Notices ------------

    fn finished(outcome: Outcome, code: Option<&str>) -> ShaderFinishedItem {
        ShaderFinishedItem {
            game_id: "a".into(),
            outcome,
            code: code.map(str::to_string),
            kind: Some(Kind::Compile),
            source: Some(Source::Manual),
            at_ms: 1.0,
            ..ShaderFinishedItem::default()
        }
    }

    #[test]
    fn explains_each_outcome_from_its_code_never_from_english_the_backend_wrote() {
        assert_eq!(finished_note(&finished(Outcome::Done, None)).key, "shaders.finished.done");
        assert_eq!(finished_note(&finished(Outcome::Nothing, None)).key, "shaders.finished.nothing");
        let unsupported = |code| finished_note(&finished(Outcome::Unsupported, Some(code))).key;
        for code in ["needsRecording", "notDirectX", "gpu", "cacheOff", "cacheMissing"] {
            assert_eq!(unsupported(code), format!("shaders.finished.{code}"));
        }
        assert_eq!(unsupported("somethingNew"), "shaders.finished.unsupported");
        assert_eq!(unsupported("game"), "shaders.finished.unsupported");
    }

    #[test]
    fn translates_every_failure_code_and_falls_back_for_an_unknown_or_old_one() {
        assert_eq!(ShaderFailureCode::ALL.len(), 21);
        for code in ShaderFailureCode::ALL.iter().map(|code| code.as_str()) {
            let key = format!("shaders.failure.{code}");
            assert_eq!(
                finished_note(&finished(Outcome::Failed, Some(code))),
                FinishedNote::plain(failure_key(Some(code)))
            );
            assert_eq!(failure_key(Some(code)), key);
            assert_ne!(t(failure_key(Some(code))), key);
        }
        let english = finished(Outcome::Failed, Some("the shader compiler closed partway"));
        assert_eq!(finished_note(&english).key, "shaders.failure.other");
        assert_eq!(finished_note(&finished(Outcome::Failed, None)).key, "shaders.failure.other");
    }

    #[test]
    fn counts_a_scan_the_way_the_details_do() {
        let scanned =
            |scan| ShaderFinishedItem { scan: Some(scan), kind: Some(Kind::Scan), ..finished(Outcome::Scanned, None) };
        let found = ShaderFinishedScan { files: 10.0, with_shaders: 2.0, blobs: 759.0, unreadable: 3.0 };
        let mut vars = counted_vars(759.0, "759");
        vars.extend([("withShaders", Arg::Text("2".into())), ("files", Arg::Text("10".into()))]);
        assert_eq!(finished_note(&scanned(found)), FinishedNote { key: "shaders.scan.found", vars });
        let unreadable = ShaderFinishedScan { files: 3400.0, with_shaders: 0.0, blobs: 0.0, unreadable: 3000.0 };
        assert_eq!(finished_note(&scanned(unreadable)).key, "shaders.scan.nothingUnreadable");
        let plain = ShaderFinishedScan { files: 40.0, ..ShaderFinishedScan::default() };
        assert_eq!(finished_note(&scanned(plain)).key, "shaders.scan.nothingFound");
        let worded = finished(Outcome::Scanned, Some("759 shaders in 2 of 10 files"));
        assert_eq!(finished_note(&worded).key, "shaders.finished.scanned");
    }

    #[test]
    fn says_how_far_a_stopped_compile_got_and_what_a_done_one_left_out() {
        let stopped = ShaderFinishedItem { done: 300.0, total: 900.0, ..finished(Outcome::Stopped, None) };
        let vars = vec![("done", Arg::Text("300".into())), ("total", Arg::Text("900".into()))];
        assert_eq!(finished_note(&stopped), FinishedNote { key: "shaders.finished.stoppedAt", vars });
        assert_eq!(finished_note(&finished(Outcome::Stopped, None)).key, "shaders.finished.stopped");
        let skipped = ShaderFinishedItem { refused: 3.0, skipped: 2.0, ..finished(Outcome::Done, None) };
        let five = FinishedNote { key: "shaders.finished.doneSkipped", vars: counted_vars(5.0, "5") };
        assert_eq!(finished_note(&skipped), five);
        let refused = ShaderFinishedItem { refused: 4.0, done: 6.0, ..finished(Outcome::Nothing, None) };
        assert_eq!(finished_note(&refused).key, "shaders.finished.onlyRefused");
    }

    const NOW: f64 = 100_000.0;

    fn fresh(outcome: Outcome, source: Source) -> ShaderFinishedItem {
        ShaderFinishedItem { source: Some(source), at_ms: NOW, ..finished(outcome, None) }
    }

    #[test]
    fn notifies_only_fresh_failures_and_unsupported_games_the_person_asked_for() {
        let failed = ShaderFinishedItem { code: Some("device".into()), ..fresh(Outcome::Failed, Source::Manual) };
        assert_eq!(finished_notice(&failed, NOW), Some(FinishedNotice::Failed));
        assert_eq!(finished_notice(&fresh(Outcome::Failed, Source::Now), NOW), Some(FinishedNotice::Failed));
        assert_eq!(
            finished_notice(&fresh(Outcome::Unsupported, Source::Manual), NOW),
            Some(FinishedNotice::Unsupported)
        );
        assert_eq!(finished_notice(&fresh(Outcome::Failed, Source::Background), NOW), None);
        assert_eq!(finished_notice(&fresh(Outcome::Unsupported, Source::Background), NOW), None);
        assert_eq!(finished_notice(&fresh(Outcome::Done, Source::Manual), NOW), None);
        assert_eq!(finished_notice(&fresh(Outcome::Stopped, Source::Manual), NOW), None);
        let old = ShaderFinishedItem {
            at_ms: NOW - SHADER_NOTICE_MAX_AGE_MS - 1.0,
            ..fresh(Outcome::Failed, Source::Manual)
        };
        assert_eq!(finished_notice(&old, NOW), None);
    }

    #[test]
    fn warns_that_the_compile_before_a_launch_failed_also_one_the_launch_took_over_from_the_background() {
        let crashed =
            ShaderFinishedItem { code: Some("compilerCrashed".into()), ..fresh(Outcome::Failed, Source::Now) };
        let launch = ShaderFinishedItem { prelaunch: true, ..crashed };
        assert_eq!(finished_notice(&launch, NOW), Some(FinishedNotice::Prelaunch));
        let taken_over = ShaderFinishedItem { prelaunch: true, ..fresh(Outcome::Failed, Source::Background) };
        assert_eq!(finished_notice(&taken_over, NOW), Some(FinishedNotice::Prelaunch));
        let old = ShaderFinishedItem { at_ms: NOW - SHADER_NOTICE_MAX_AGE_MS - 1.0, ..taken_over };
        assert_eq!(finished_notice(&old, NOW), None);
        let empty = ShaderFinishedItem { code: Some("nothingToCompile".into()), ..old };
        assert_eq!(finished_notice(&ShaderFinishedItem { at_ms: NOW, ..empty }, NOW), None, "nothing went wrong");
    }

    // ------------ Small Helpers ------------

    #[test]
    fn formats_a_time_as_seconds_minutes_or_hours_and_minutes() {
        assert_eq!(fmt_secs(45.0), "45 s");
        assert_eq!(fmt_secs(59.6), "1 min");
        assert_eq!(fmt_secs(8.0 * 60.0), "8 min");
        assert_eq!(fmt_secs(2.0 * 3600.0 + 5.0 * 60.0), "2 h 5 min");
        assert_eq!(fmt_secs(3.0 * 3600.0), "3 h");
        assert_eq!(fmt_secs(f64::NAN), "");
        assert_eq!(fmt_secs(0.0), "");
    }

    #[test]
    fn writes_a_big_percent_with_one_decimal_in_the_readers_format() {
        assert_eq!(fmt_percent(45.25), format!("{}%", fmt_number(45.3, 1, 1)));
        assert_eq!(fmt_percent(100.0), format!("{}%", fmt_number(100.0, 1, 1)));
        assert!(fmt_percent(100.0).ends_with("0%") && fmt_percent(100.0).starts_with("100"));
    }

    #[test]
    fn names_a_game_the_way_the_game_list_does() {
        assert_eq!(shader_game_name("bd2"), game_list::game(GameId::Bd2).name);
        assert_eq!(shader_game_name("unknownGame"), "unknownGame");
        assert_eq!((api_label("vulkan"), api_label("metal")), (Some("Vulkan"), None));
    }

    #[test]
    fn reads_the_three_background_modes_treats_anything_else_as_when_idle_and_keeps_an_old_off_off() {
        let (ask, idle, off) = (ShaderBackground::Ask, ShaderBackground::Idle, ShaderBackground::Off);
        for (value, mode) in
            [(Some("ask"), ask), (Some("off"), off), (Some("idle"), idle), (Some("true"), idle), (None, idle)]
        {
            assert_eq!(background_mode_of(value), mode, "{value:?}");
        }
        assert_eq!(background_mode_of(Some("false")), off);
    }

    #[test]
    fn offers_each_mode_settings_default_among_its_choices() {
        let shaders = SETTINGS_SECTIONS.iter().find(|s| s.category == SettingsCategory::Shaders).map(|s| s.settings);
        assert!(shaders.unwrap_or_default().is_empty(), "every shader option is on the Shaders page");
        assert!(default_value("shaderBeforeLaunch").is_some_and(|mode| BEFORE_LAUNCH_MODES.contains(&mode)));
        let background = default_value("shaderBackground");
        assert!(BACKGROUND_MODES.iter().any(|mode| Some(mode.as_str()) == background));
    }

    #[test]
    fn every_key_a_row_can_show_is_in_the_strings() {
        let mut keys = Vec::new();
        for why in ShaderWhy::ALL {
            keys.extend(stale_key(*why));
            keys.extend(long_key(*why));
        }
        for waiting in ShaderWaitingFor::ALL {
            keys.push(waiting_detail(*waiting, "shaders.status.pressStart", "shaders.status.scheduledIdle"));
        }
        for code in ShaderFailureCode::ALL {
            keys.push(failure_key(Some(code.as_str())));
        }
        for key in keys {
            assert!(has(key), "{key}");
        }
    }

    // ------------ Shader Chart Numbers Tests ------------
    // The chart numbers from the web's shaders tests.

    #[test]
    fn sorts_each_game_into_one_library_group_most_specific_reason_first() {
        let bucket = |g: ShaderGameStatus| library_bucket(&g, true);
        assert_eq!(bucket(game()), LibraryBucket::Current);
        assert_eq!(bucket(ShaderGameStatus { ready: true, pending: 4.0, ..game() }), LibraryBucket::Pending);
        assert_eq!(bucket(ShaderGameStatus { ready: true, items: 0.0, ..game() }), LibraryBucket::Pending);
        assert_eq!(bucket(ShaderGameStatus { coverage: ShaderCoverage::Partial, ..game() }), LibraryBucket::Attention);
        let needs = ShaderGameStatus { supported: false, reason: Some(ShaderReason::NeedsRecording), ..game() };
        assert_eq!(bucket(needs), LibraryBucket::Attention);
        assert_eq!(bucket(ShaderGameStatus { enabled: false, ..game() }), LibraryBucket::Off);
        assert_eq!(
            library_bucket(&ShaderGameStatus { ready: true, pending: 4.0, ..game() }, false),
            LibraryBucket::Off
        );
        assert_eq!(bucket(ShaderGameStatus { items: 0.0, ..game() }), LibraryBucket::Off);
        let vulkan = ShaderGameStatus {
            supported: false,
            reason: Some(ShaderReason::NotDirectX),
            api: "vulkan".into(),
            ..game()
        };
        assert_eq!(bucket(vulkan), LibraryBucket::Off);
        let driver = ShaderGameStatus {
            ready: true,
            status: ShaderStatusCode::Stale,
            why: Some(ShaderWhy::Driver),
            pending: 80.0,
            ..game()
        };
        assert_eq!(bucket(driver), LibraryBucket::Pending);
        assert_eq!(bucket(ShaderGameStatus { why: Some(ShaderWhy::TooBig), ..game() }), LibraryBucket::Attention);
        assert_eq!(bucket(ShaderGameStatus { why: Some(ShaderWhy::Partly), ..game() }), LibraryBucket::Attention);
        let failed = ShaderGameStatus { status: ShaderStatusCode::Ready, why: Some(ShaderWhy::LastFailed), ..game() };
        assert_eq!(bucket(failed), LibraryBucket::Attention);
        let below = ShaderGameStatus { why: Some(ShaderWhy::NewBelow), pending: 3.0, ..game() };
        assert_eq!(bucket(below), LibraryBucket::Current);
        assert_eq!(
            LIBRARY_BUCKETS.iter().map(|b| b.as_str()).collect::<Vec<_>>(),
            ["current", "pending", "attention", "off"]
        );
    }

    #[test]
    fn counts_every_group_including_empty_ones() {
        let games = [
            game(),
            ShaderGameStatus { ready: true, pending: 2.0, ..game() },
            ShaderGameStatus { ready: true, pending: 3.0, ..game() },
        ];
        let counts = library_counts(&games, true);
        assert_eq!(counts, LibraryCounts { current: 1, pending: 2, attention: 0, off: 0 });
        assert_eq!(counts.of(LibraryBucket::Pending), 2);
    }

    #[test]
    fn splits_the_cache_by_game_largest_first_with_the_rest_as_one_other_slice() {
        let at = |id: &str, bytes: f64| CacheSlice { game_id: Some(id.into()), bytes };
        let rest = |bytes: f64| CacheSlice { game_id: None, bytes };
        let games = [
            ShaderGameStatus { game_id: "a".into(), cache_bytes: Some(10.0), ..game() },
            ShaderGameStatus { game_id: "b".into(), cache_bytes: Some(30.0), ..game() },
            ShaderGameStatus { game_id: "c".into(), ..game() },
        ];
        assert_eq!(cache_slices(&games, 50.0), [at("b", 30.0), at("a", 10.0), rest(10.0)]);
        assert_eq!(cache_slices(&games, 40.0).len(), 2);
        let measured = [
            ShaderGameStatus { game_id: "a".into(), cache_bytes: Some(10.0), cache_on_disk: Some(25.0), ..game() },
            ShaderGameStatus { game_id: "b".into(), cache_bytes: Some(30.0), cache_on_disk: Some(0.0), ..game() },
        ];
        assert_eq!(cache_slices(&measured, 25.0), [at("a", 25.0)]);
        let windows = [
            ShaderGameStatus {
                game_id: "a".into(),
                cache_on_disk: Some(70.0),
                windows_cache_bytes: Some(60.0),
                ..game()
            },
            ShaderGameStatus { game_id: "b".into(), cache_on_disk: Some(20.0), ..game() },
        ];
        assert_eq!(cache_slices(&windows, 40.0), [at("b", 20.0), at("a", 10.0), rest(10.0)]);
        assert_eq!(driver_bytes(&ShaderGameStatus { cache_bytes: Some(9.0), cache_on_disk: None, ..game() }), 9.0);
        let held = ShaderGameStatus { cache_on_disk: Some(5.0), windows_cache_bytes: Some(8.0), ..game() };
        assert_eq!(driver_bytes(&held), 0.0);
    }

    #[test]
    fn samples_the_compile_speed_at_most_every_couple_of_seconds_and_keeps_the_last_few() {
        let mut rates = HashMap::new();
        assert!(next_rates(&mut rates, &ShaderJob { rate: 10.0, ..job() }, 0.0));
        assert_eq!(rates["bd2"].values, [10.0]);
        let before = rates.clone();
        assert!(!next_rates(&mut rates, &ShaderJob { rate: 20.0, ..job() }, RATE_SAMPLE_MS - 1.0));
        assert_eq!(rates, before);
        for i in 1..=RATE_SAMPLES + 5 {
            next_rates(&mut rates, &ShaderJob { rate: i as f64, ..job() }, i as f64 * RATE_SAMPLE_MS);
        }
        assert_eq!(rates["bd2"].values.len(), RATE_SAMPLES);
        assert_eq!(rates["bd2"].values[RATE_SAMPLES - 1], (RATE_SAMPLES + 5) as f64);
    }

    #[test]
    fn keeps_the_speed_while_the_game_is_still_queued_and_forgets_it_once_the_game_leaves_the_queue() {
        let mut rates = HashMap::new();
        next_rates(&mut rates, &ShaderJob { rate: 10.0, ..job() }, 0.0);
        let before = rates.clone();
        assert!(!next_rates(&mut rates, &ShaderJob { phase: ShaderPhase::Scanning, ..job() }, 5000.0));
        assert!(!next_rates(&mut rates, &ShaderJob { phase: ShaderPhase::Stopped, ..job() }, 5000.0));
        assert_eq!(rates, before);
        let mut empty = HashMap::new();
        assert!(!next_rates(&mut empty, &ShaderJob { rate: 0.0, ..job() }, 0.0));
        assert!(empty.is_empty());
        let listed = queue(vec![ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Paused), ..item("bd2") }]);
        assert!(!listed_rates(&mut rates, &listed));
        assert_eq!(rates, before);
        assert!(listed_rates(&mut rates, &queue(vec![item("hsr")])));
        assert!(rates.is_empty());
    }
}

#[cfg(test)]
mod cache_tests {
    use crate::views::ipc::ShaderJobKind;

    use super::*;
    use super::tests::{game, item, queue};

    // ------------ Shader Cache Tests ------------
    // Cache warnings, the limit in words and its dropdown, what the queue adds to the cache, recording limits, the
    // sharing line and the sharing settings.

    fn cache(used_bytes: f64, limit: Option<ShaderCacheLimit>) -> ShaderCache {
        ShaderCache { used_bytes, limit, can_change: true, ..ShaderCache::default() }
    }

    fn amd(cap_used_bytes: f64) -> ShaderCache {
        ShaderCache {
            can_change: false,
            fixed_cap_bytes: Some(16.0 * GIB),
            cap_used_bytes: Some(cap_used_bytes),
            ..cache(cap_used_bytes, None)
        }
    }

    fn intel(used_bytes: f64) -> ShaderCache {
        ShaderCache { can_change: false, game_cap_bytes: Some(512.0 * MIB), ..cache(used_bytes, None) }
    }

    fn limit(gb: f64, is_default: bool) -> Option<ShaderCacheLimit> {
        Some(ShaderCacheLimit { raw: gb * 1024.0, is_default, bytes: Some(gb * GIB), off: false })
    }

    fn unlimited() -> Option<ShaderCacheLimit> {
        Some(ShaderCacheLimit { raw: f64::from(u32::MAX), is_default: false, bytes: None, off: false })
    }

    fn off() -> Option<ShaderCacheLimit> {
        Some(ShaderCacheLimit { raw: 0.0, is_default: false, bytes: Some(0.0), off: true })
    }

    fn adds(game_id: &str, growth: f64, estimate: f64) -> ShaderQueueItem {
        ShaderQueueItem { cache_growth: Some(growth), cache_estimate: Some(estimate), ..item(game_id) }
    }

    fn capped(game_id: &str, growth: f64) -> ShaderQueueItem {
        ShaderQueueItem { cache_capped: true, ..adds(game_id, growth, growth) }
    }

    fn warn(
        kind: QueueWarningKind,
        bytes: f64,
        limit: Option<f64>,
        game_id: Option<&str>,
    ) -> Option<QueueCacheWarning> {
        Some(QueueCacheWarning { limit, game_id: game_id.map(str::to_string), ..QueueCacheWarning::of(kind, bytes) })
    }

    fn warned(items: Vec<ShaderQueueItem>, cache: &ShaderCache) -> Option<QueueCacheWarning> {
        queue_cache_warning(&queue(items), cache)
    }

    fn kind_of(items: Vec<ShaderQueueItem>, cache: &ShaderCache) -> Option<QueueWarningKind> {
        warned(items, cache).map(|warning| warning.kind)
    }

    // ------------ The Driver's Limit ------------

    #[test]
    fn warns_about_the_driver_default_and_about_a_cache_that_is_nearly_full() {
        assert_eq!(cache_warning(&cache(GIB, limit(16.0, true))), Some(CacheWarning::Default));
        assert_eq!(cache_warning(&cache(70.0 * GIB, limit(100.0, false))), None);
        assert_eq!(cache_warning(&cache(76.0 * GIB, limit(100.0, false))), Some(CacheWarning::Full));
        let no_bytes = Some(ShaderCacheLimit { raw: 0.0, is_default: false, bytes: None, off: false });
        assert_eq!(cache_warning(&cache(76.0 * GIB, no_bytes)), None);
        assert_eq!(cache_warning(&cache(1.0, None)), None);
    }

    #[test]
    fn knows_when_the_driver_already_has_the_limit_asked_for() {
        let matches = |limit: Option<ShaderCacheLimit>, mode, gb| cache_limit_matches(limit.as_ref(), mode, gb);
        assert!(matches(limit(16.0, true), ShaderCacheMode::Default, 16.0));
        assert!(!matches(limit(16.0, false), ShaderCacheMode::Default, 16.0));
        assert!(matches(unlimited(), ShaderCacheMode::Unlimited, 16.0));
        assert!(!matches(limit(16.0, false), ShaderCacheMode::Unlimited, 16.0));
        assert!(matches(off(), ShaderCacheMode::Off, 16.0));
        assert!(!matches(unlimited(), ShaderCacheMode::Off, 16.0));
        assert!(matches(limit(100.0, false), ShaderCacheMode::Size, 100.0));
        assert!(!matches(limit(100.0, false), ShaderCacheMode::Size, 64.0));
        assert!(!matches(limit(100.0, true), ShaderCacheMode::Size, 100.0));
        assert!(!matches(None, ShaderCacheMode::Default, 16.0));
    }

    #[test]
    fn words_the_drivers_limit_and_says_why_it_cant_be_shown() {
        let size = |bytes: f64| [("size", Arg::Text(fmt_bytes(bytes)))];
        assert_eq!(limit_text(None), "");
        assert_eq!(limit_text(off().as_ref()), t("shaders.cache.off"));
        assert_eq!(limit_text(limit(16.0, true).as_ref()), tv("shaders.cache.driverDefault", &size(16.0 * GIB)));
        let default_unlimited = ShaderCacheLimit { raw: 0.0, is_default: true, bytes: None, off: false };
        assert_eq!(limit_text(Some(&default_unlimited)), t("shaders.cache.driverDefaultUnlimited"));
        assert_eq!(limit_text(unlimited().as_ref()), t("shaders.cache.noLimit"));
        assert_eq!(limit_text(limit(100.0, false).as_ref()), tv("shaders.cache.limit", &size(100.0 * GIB)));
        assert_eq!(cache_note_key(&cache(GIB, None)), "shaders.cache.cantRead");
        assert_eq!(cache_note_key(&ShaderCache { can_change: false, ..cache(GIB, None) }), "shaders.cache.cantChange");
    }

    #[test]
    fn the_cache_size_dropdown_shows_the_limit_set_and_asks_for_the_one_picked() {
        let values = |value: &str| cache_size_options(value).into_iter().map(|(value, _)| value).collect::<Vec<_>>();
        assert_eq!(values("default"), ["default", "10240", "51200", "102400", "unlimited"]);
        assert_eq!(
            values("24576"),
            ["default", "10240", "24576", "51200", "102400", "unlimited"],
            "another size in its place"
        );
        assert_eq!(cache_size_options("51200")[2].1, record_limit_text(51_200.0));
        assert_eq!(cache_size_value(limit(16.0, true).as_ref()), "default");
        assert_eq!(cache_size_value(unlimited().as_ref()), "unlimited");
        assert_eq!(cache_size_value(limit(24.0, false).as_ref()), "24576");
        assert_eq!(cache_size_value(off().as_ref()), t("shaders.cache.mode.off"), "Off shows but isn't offered");
        assert!(!values(&t("shaders.cache.mode.off")).contains(&t("shaders.cache.mode.off")));
        assert_eq!(cache_size_value(None), "–");
        assert_eq!(cache_size_request("default"), Some((ShaderCacheMode::Default, None)));
        assert_eq!(cache_size_request("unlimited"), Some((ShaderCacheMode::Unlimited, None)));
        assert_eq!(cache_size_request("51200"), Some((ShaderCacheMode::Size, Some(50.0))));
        assert_eq!(cache_size_request("–"), None);
        assert!(cache_limit_matches(limit(50.0, false).as_ref(), ShaderCacheMode::Size, 50.0));
    }

    #[test]
    fn draws_amds_dxccache_against_its_fixed_16_gb_and_warns_from_90_percent() {
        assert_eq!(cache_limit_bytes(&amd(GIB)), Some(16.0 * GIB));
        assert_eq!(cache_limit_bytes(&cache(GIB, limit(100.0, false))), Some(100.0 * GIB));
        assert_eq!(cache_limit_bytes(&cache(GIB, None)), None);
        assert_eq!(cache_warning(&amd(14.4 * GIB)), Some(CacheWarning::FixedFull));
        assert_eq!(cache_warning(&amd(14.4 * GIB - 1.0)), None);
        assert!(!can_raise_limit(&amd(GIB)));
    }

    #[test]
    fn offers_to_raise_the_limit_only_when_it_can_be_raised() {
        assert!(can_raise_limit(&cache(GIB, limit(16.0, false))));
        assert!(can_raise_limit(&cache(GIB, None)));
        assert!(can_raise_limit(&cache(GIB, off())));
        assert!(!can_raise_limit(&cache(GIB, unlimited())));
        assert!(!can_raise_limit(&ShaderCache { can_change: false, ..cache(GIB, limit(16.0, false)) }));
    }

    #[test]
    fn shows_intels_fixed_share_per_game_instead_of_a_limit_on_the_whole_cache() {
        let c = intel(30.0 * GIB);
        assert_eq!(cache_limit_bytes(&c), None);
        assert_eq!(cache_warning(&c), None);
        assert!(!can_raise_limit(&c));
        assert_eq!(per_game_text(&c), tv("shaders.cache.perGame", &[("size", Arg::Text(fmt_bytes(512.0 * MIB)))]));
        assert_eq!(per_game_text(&cache(GIB, None)), "");
        assert_eq!(per_game_text(&amd(GIB)), "");
    }

    // ------------ What The Queue Adds ------------

    #[test]
    fn first_warns_when_one_game_alone_needs_more_than_the_limit() {
        let c = cache(GIB, limit(16.0, false));
        let wuwa = warn(QueueWarningKind::TooBig, 32.0 * GIB, Some(16.0 * GIB), Some("wuwa"));
        assert_eq!(warned(vec![adds("wuwa", 32.0 * GIB, 32.0 * GIB)], &c), wuwa);
        let both = vec![adds("a", GIB, GIB), adds("wuwa", 20.0 * GIB, 80.0 * GIB)];
        let w = warned(both, &cache(15.0 * GIB, limit(16.0, false)));
        assert_eq!(
            w.map(|w| (w.kind, w.game_id, w.bytes)),
            Some((QueueWarningKind::TooBig, Some("wuwa".into()), 80.0 * GIB))
        );
        assert_eq!(warned(vec![adds("a", GIB, GIB)], &c), None);
        assert_eq!(warned(vec![adds("a", 0.0, 20.0 * GIB)], &c), None);
    }

    #[test]
    fn then_warns_when_the_queue_passes_the_limit_adds_a_lot_or_nearly_fills_it() {
        let over = warn(QueueWarningKind::Over, 20.0 * GIB, Some(50.0 * GIB), None);
        assert_eq!(warned(vec![adds("a", 20.0 * GIB, 20.0 * GIB)], &cache(40.0 * GIB, limit(50.0, false))), over);
        let big = warn(QueueWarningKind::Big, 20.0 * GIB, None, Some("a"));
        assert_eq!(warned(vec![adds("a", 20.0 * GIB, 20.0 * GIB)], &cache(10.0 * GIB, limit(100.0, false))), big);
        assert_eq!(warned(vec![adds("a", 16.0 * GIB, 16.0 * GIB)], &cache(10.0 * GIB, limit(100.0, false))), None);
        let close = warn(QueueWarningKind::Close, GIB / 2.0, Some(16.0 * GIB), None);
        assert_eq!(warned(vec![adds("a", GIB / 2.0, GIB / 2.0)], &cache(15.0 * GIB, limit(16.0, false))), close);
        assert_eq!(warned(vec![adds("a", GIB / 2.0, GIB / 2.0)], &cache(12.0 * GIB, limit(16.0, false))), None);
        assert_eq!(warned(vec![item("a")], &cache(15.9 * GIB, limit(16.0, false))), None);
    }

    #[test]
    fn does_not_call_a_game_that_is_already_compiled_big() {
        assert_eq!(warned(vec![adds("a", 0.0, 20.0 * GIB)], &cache(10.0 * GIB, limit(100.0, false))), None);
    }

    #[test]
    fn keeps_the_exact_size_so_a_small_queue_never_reads_as_0_gb() {
        let close = warn(QueueWarningKind::Close, 400.0 * MIB, Some(100.0 * GIB), None);
        assert_eq!(warned(vec![adds("a", 400.0 * MIB, 400.0 * MIB)], &cache(99.8 * GIB, limit(100.0, false))), close);
    }

    #[test]
    fn counts_what_the_running_compile_still_adds_but_not_scans() {
        let c = cache(95.0 * GIB, limit(100.0, false));
        let running = ShaderQueueItem { running: true, waiting_for: None, ..adds("a", 3.0 * GIB, 8.0 * GIB) };
        let close = |bytes| warn(QueueWarningKind::Close, bytes, Some(100.0 * GIB), None);
        assert_eq!(warned(vec![running.clone()], &c), close(3.0 * GIB));
        assert_eq!(warned(vec![running.clone(), adds("b", 3.0 * GIB, 3.0 * GIB)], &c), close(6.0 * GIB));
        let large = adds("b", 17.0 * GIB, 17.0 * GIB);
        let w = warned(vec![running, large], &cache(85.0 * GIB, limit(100.0, false)));
        assert_eq!(w.map(|w| (w.kind, w.bytes)), Some((QueueWarningKind::Over, 20.0 * GIB)));
        let scan = ShaderQueueItem { kind: ShaderJobKind::Scan, ..adds("s", 20.0 * GIB, 20.0 * GIB) };
        assert_eq!(warned(vec![scan], &c), None);
    }

    #[test]
    fn knows_only_big_without_a_byte_limit_and_says_when_the_cache_is_off() {
        let big = warn(QueueWarningKind::Big, 80.0 * GIB, None, Some("wuwa"));
        assert_eq!(warned(vec![adds("wuwa", 80.0 * GIB, 80.0 * GIB)], &cache(GIB, unlimited())), big);
        assert_eq!(warned(vec![adds("a", 15.0 * GIB, 15.0 * GIB)], &cache(GIB, None)), None);
        assert_eq!(
            warned(vec![adds("a", GIB, GIB)], &cache(GIB, off())),
            warn(QueueWarningKind::CacheOff, 0.0, None, None)
        );
        assert_eq!(warned(Vec::new(), &cache(GIB, off())), None);
    }

    #[test]
    fn a_big_nvidia_compile_says_when_half_its_cache_and_the_game_wont_fit_in_ram() {
        let kind = |grows: f64, whole: f64, vendor, ram_gb| {
            let queued = queue(vec![adds("wuwa", grows, whole)]);
            let found = queue_cache_warning(&queued, &cache(GIB, unlimited()));
            with_game_memory(found, &queued, vendor, ram_gb).map(|warning| warning.kind)
        };
        let nvidia = Some(ShaderVendor::Nvidia);
        assert_eq!(
            kind(20.0 * GIB, 32.0 * GIB, nvidia, 32.0),
            Some(QueueWarningKind::BigRam),
            "16 + 16 GiB > 28.8 GiB"
        );
        assert_eq!(kind(20.0 * GIB, 20.0 * GIB, nvidia, 64.0), Some(QueueWarningKind::Big), "26 GiB fits");
        assert_eq!(kind(20.0 * GIB, 32.0 * GIB, Some(ShaderVendor::Amd), 32.0), Some(QueueWarningKind::Big));
        assert_eq!(kind(20.0 * GIB, 32.0 * GIB, nvidia, 0.0), Some(QueueWarningKind::Big), "RAM unknown");
        assert_eq!(kind(15.0 * GIB, 32.0 * GIB, nvidia, 16.0), None, "only where the big warning shows");
        assert_eq!(QueueWarningKind::BigRam.as_str(), "bigRam");
    }

    #[test]
    fn on_amd_names_each_game_and_the_overshoot_once_the_queue_passes_the_room_left() {
        let room = 4.0 * GIB;
        let used = 16.0 * GIB - room;
        assert_eq!(warned(vec![capped("a", 3.0 * GIB), capped("b", GIB)], &amd(used)), None);
        let dx11 = vec![capped("a", 3.0 * GIB), capped("b", GIB), adds("d", 8.0 * GIB, 8.0 * GIB)];
        assert_eq!(warned(dx11, &amd(used)), None);
        let over = vec![capped("a", 3.0 * GIB), capped("b", GIB + 1.0), capped("c", 0.0), adds("d", GIB, GIB)];
        let games = vec![
            GameBytes { game_id: "a".into(), bytes: 3.0 * GIB },
            GameBytes { game_id: "b".into(), bytes: GIB + 1.0 },
        ];
        let expected = QueueCacheWarning {
            limit: Some(room),
            over: Some(1.0),
            games,
            ..QueueCacheWarning::of(QueueWarningKind::AmdOver, 4.0 * GIB + 1.0)
        };
        assert_eq!(warned(over, &amd(used)), Some(expected));
        let full = warned(vec![capped("a", GIB)], &amd(20.0 * GIB));
        assert_eq!(full.map(|w| (w.kind, w.limit, w.over)), Some((QueueWarningKind::AmdOver, Some(0.0), Some(GIB))));
        let big = warn(QueueWarningKind::AmdBig, 17.0 * GIB, Some(16.0 * GIB), Some("w"));
        assert_eq!(warned(vec![capped("w", 17.0 * GIB)], &amd(0.0)), big);
        assert_eq!(warned(vec![capped("w", 16.0 * GIB)], &amd(0.0)), None);
        assert_eq!(warned(vec![adds("w", 17.0 * GIB, 17.0 * GIB)], &amd(0.0)), None);
        assert_eq!(warned(Vec::new(), &amd(used)), None);
    }

    #[test]
    fn on_intel_warns_about_the_game_whose_shaders_come_to_more_than_its_share_and_about_nothing_else() {
        assert_eq!(warned(vec![adds("a", 100.0 * MIB, 400.0 * MIB)], &intel(90.0 * GIB)), None);
        assert_eq!(warned(vec![adds("a", 100.0 * MIB, 512.0 * MIB)], &intel(0.0)), None);
        let both = vec![
            adds("a", 100.0 * MIB, 600.0 * MIB),
            adds("b", 50.0 * MIB, 900.0 * MIB),
            adds("c", 10.0 * MIB, 700.0 * MIB),
        ];
        let b = warn(QueueWarningKind::GameTooBig, 900.0 * MIB, Some(512.0 * MIB), Some("b"));
        assert_eq!(warned(both, &intel(0.0)), b);
        assert_eq!(warned(vec![adds("done", 0.0, 900.0 * MIB)], &intel(0.0)), None);
        let scan = ShaderQueueItem { kind: ShaderJobKind::Scan, ..adds("s", 0.0, 900.0 * MIB) };
        assert_eq!(warned(vec![scan], &intel(0.0)), None);
        assert_eq!(
            kind_of(vec![adds("huge", 20.0 * GIB, 20.0 * GIB)], &intel(0.0)),
            Some(QueueWarningKind::GameTooBig)
        );
        assert_eq!(warned(vec![capped("a", 100.0 * MIB)], &intel(0.0)), None);
        assert_eq!(QueueWarningKind::GameTooBig.as_str(), "gameTooBig");
    }

    // ------------ Recordings ------------

    #[test]
    fn names_the_recording_limits_as_the_round_sizes_they_are() {
        let named: Vec<String> =
            RECORD_LIMITS_MB.iter().filter(|mb| **mb > 0.0).map(|mb| record_limit_text(*mb)).collect();
        assert_eq!(named, ["256 MB", "512 MB", "1 GB", "2 GB", "4 GB", "8 GB"]);
        assert_eq!(record_limit_text(1536.0), "1.5 GB");
        assert_eq!(record_limit_text(100.0), "100 MB");
    }

    #[test]
    fn a_recording_limit_is_reached_once_the_recording_is_as_large_as_it_without_what_was_set_aside() {
        let at = |bytes: f64, aside: f64| ShaderGameStatus {
            recording_bytes: bytes,
            recording_aside_bytes: aside,
            ..game()
        };
        assert!(record_limit_reached(&at(1024.0 * MIB, 0.0), 1024.0));
        assert!(!record_limit_reached(&at(1024.0 * MIB - 1.0, 0.0), 1024.0));
        assert!(!record_limit_reached(&at(90_000.0 * MIB, 0.0), 0.0));
        assert!(!record_limit_reached(&at(1200.0 * MIB, 900.0 * MIB), 1024.0));
        assert!(record_limit_reached(&at(1924.0 * MIB, 900.0 * MIB), 1024.0));
    }

    // ------------ Sharing Status ------------

    const NOW: f64 = 1_700_000_000_000.0;
    const MIN: f64 = 60_000.0;

    fn cloud(state: CloudState) -> CloudStatus {
        CloudStatus { state, retry_at_ms: None, have: 12.0, uploading: false, error: None }
    }

    fn retry(state: CloudState, retry_at_ms: Option<f64>) -> CloudStatus {
        CloudStatus { retry_at_ms, ..cloud(state) }
    }

    fn said(c: &CloudStatus) -> String {
        let line = cloud_line(c, NOW);
        tv(line.key, &line.vars)
    }

    #[test]
    fn just_says_it_is_synced() {
        assert_eq!(
            cloud_line(&cloud(CloudState::Synced), NOW),
            CloudLine::plain(ShaderTone::Good, "shaders.cloud.synced")
        );
        assert_eq!(said(&CloudStatus { have: 2197.0, ..cloud(CloudState::Synced) }), "Synced with peebify.net");
    }

    #[test]
    fn counts_only_the_shared_shaders_this_pc_has_when_offline() {
        let offline = CloudStatus { have: 3.0, ..retry(CloudState::Offline, Some(NOW + 5.0 * MIN)) };
        assert!(said(&offline).contains("Using the 3 shared shaders"));
    }

    #[test]
    fn shows_a_check_that_is_running_as_busy_and_says_when_it_sends_this_pcs_recording() {
        assert_eq!(
            cloud_line(&cloud(CloudState::Checking), NOW),
            CloudLine::plain(ShaderTone::Busy, "shaders.cloud.checking")
        );
        let sending = CloudStatus { uploading: true, ..cloud(CloudState::Checking) };
        assert_eq!(cloud_line(&sending, NOW), CloudLine::plain(ShaderTone::Busy, "shaders.cloud.uploading"));
        assert_eq!(said(&sending), "Sending your recorded shaders to peebify.net…");
    }

    #[test]
    fn tells_a_pause_by_peebify_net_from_sharing_the_player_switched_off() {
        let paused = cloud(CloudState::Paused);
        assert_eq!(cloud_line(&paused, NOW), CloudLine::plain(ShaderTone::Idle, "shaders.cloud.paused"));
        assert_eq!(said(&paused), "peebify.net has paused shader sharing.");
        assert!(!offers_check_now(&paused) && !offers_check_now(&cloud(CloudState::Off)));
    }

    #[test]
    fn offers_a_check_now_only_when_nothing_is_checking_or_holding_peebify_off() {
        for state in [CloudState::Synced, CloudState::Offline, CloudState::Error] {
            assert!(offers_check_now(&cloud(state)), "{state:?}");
        }
        for state in [CloudState::Checking, CloudState::Waiting, CloudState::Unavailable] {
            assert!(!offers_check_now(&cloud(state)), "{state:?}");
        }
        assert!(!offers_check_now(&CloudStatus { uploading: true, ..cloud(CloudState::Checking) }));
    }

    #[test]
    fn stays_calm_offline_with_the_shaders_still_in_use_and_when_it_checks_again() {
        let offline = retry(CloudState::Offline, Some(NOW + 5.0 * MIN));
        assert_eq!(cloud_line(&offline, NOW).tone, ShaderTone::Idle);
        assert_eq!(
            said(&offline),
            "peebify.net is offline right now. Using the 12 shared shaders you already have; checking again in about 5 min."
        );
        assert!(said(&retry(CloudState::Offline, Some(NOW + 90.0 * MIN))).contains("in about 1 h 30 min"));
        assert!(said(&retry(CloudState::Offline, Some(NOW - MIN))).contains("in about 1 min"));
        assert!(said(&retry(CloudState::Offline, None)).contains("in about 5 min"));
        let empty = CloudStatus { have: 0.0, ..offline };
        assert_eq!(cloud_line(&empty, NOW).key, "shaders.cloud.offlineEmpty");
    }

    #[test]
    fn names_a_server_without_sharing_and_sharing_that_is_switched_off() {
        let unavailable = cloud_line(&cloud(CloudState::Unavailable), NOW);
        assert_eq!(unavailable, CloudLine::plain(ShaderTone::Idle, "shaders.cloud.unavailable"));
        assert_eq!(cloud_line(&cloud(CloudState::Off), NOW), CloudLine::plain(ShaderTone::Idle, "shaders.cloud.off"));
    }

    #[test]
    fn stays_calm_while_peebify_net_asks_for_a_wait_with_when_it_checks_again() {
        let waiting = retry(CloudState::Waiting, Some(NOW + 45.0 * MIN));
        assert_eq!(cloud_line(&waiting, NOW).tone, ShaderTone::Idle);
        assert_eq!(said(&waiting), "peebify.net asked Peebify to wait. Checking again in about 45 min.");
        assert!(said(&retry(CloudState::Waiting, Some(NOW + 12.0 * 60.0 * MIN))).contains("in about 12 h"));
        assert!(said(&retry(CloudState::Waiting, None)).contains("in about 1 min"));
    }

    #[test]
    fn gives_the_error_without_a_doubled_full_stop_or_a_plain_line_without_one() {
        let error = |text: &str| CloudStatus { error: Some(text.into()), ..cloud(CloudState::Error) };
        assert_eq!(said(&error("bad gateway.")), "Couldn't check peebify.net: bad gateway. Trying again soon.");
        assert_eq!(cloud_line(&error("  "), NOW), CloudLine::plain(ShaderTone::Warn, "shaders.cloud.errorUnknown"));
    }

    fn values(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
    }

    #[test]
    fn names_sharing_whenever_this_pcs_own_upload_setting_is_on() {
        let on = [("shaderPrecompile", "true"), ("shaderShareUpload", "true")];
        assert_eq!(record_consent_key(&values(&on), None), "shaders.record.confirmMessage");
        let local = [("shaderPrecompile", "true"), ("shaderShareUpload", "false")];
        assert_eq!(record_consent_key(&values(&local), None), "shaders.record.confirmMessageLocal");
        let master_off = [("shaderPrecompile", "false"), ("shaderShareUpload", "true")];
        assert_eq!(record_consent_key(&values(&master_off), None), "shaders.record.confirmMessageLocal");
    }

    #[test]
    fn calls_sharing_off_only_when_this_pcs_own_download_setting_or_the_master_switch_is_off() {
        assert!(shares_download(&values(&[("shaderPrecompile", "true"), ("shaderShareDownload", "true")])));
        assert!(!shares_download(&values(&[("shaderPrecompile", "true"), ("shaderShareDownload", "false")])));
        assert!(!shares_download(&values(&[("shaderPrecompile", "false"), ("shaderShareDownload", "true")])));
        assert!(shares_download(&HashMap::new()));
    }

    #[test]
    fn describes_sharing_on_an_intel_pc_as_keeping_its_recordings_here() {
        assert_eq!(share_upload_key(Some(ShaderVendor::Intel)), "shaders.options.shareUpload.descriptionIntel");
        let intel = t(share_upload_key(Some(ShaderVendor::Intel)));
        assert!(intel.contains("Intel") && !intel.contains("without your name"));
        for vendor in [Some(ShaderVendor::Nvidia), Some(ShaderVendor::Amd), Some(ShaderVendor::Other), None] {
            assert_eq!(share_upload_key(vendor), "shaders.options.shareUpload.description");
        }
    }

    #[test]
    fn tells_an_intel_pc_its_recordings_stay_on_it_and_leaves_the_sharing_clause_out_of_the_local_message() {
        let on = values(&[("shaderPrecompile", "true"), ("shaderShareUpload", "true")]);
        let local = values(&[("shaderPrecompile", "true"), ("shaderShareUpload", "false")]);
        assert_eq!(record_consent_key(&on, Some(ShaderVendor::Intel)), "shaders.record.confirmMessageIntel");
        assert_eq!(record_consent_key(&local, Some(ShaderVendor::Intel)), "shaders.record.confirmMessageIntel");
        assert_eq!(record_consent_key(&on, Some(ShaderVendor::Nvidia)), "shaders.record.confirmMessage");
        assert_eq!(record_consent_key(&on, Some(ShaderVendor::Amd)), "shaders.record.confirmMessage");
        let game = [("game", Arg::Text("Brown Dust 2".into()))];
        let intel = tv(record_consent_key(&on, Some(ShaderVendor::Intel)), &game);
        assert!(intel.contains("stay on this PC") && !intel.contains("shares them with other"));
        assert!(tv(record_consent_key(&on, None), &game).contains("shares them with other"));
        assert!(!tv(record_consent_key(&local, None), &game).contains("shares them with other"));
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;
    use super::tests::{game, item, job, queue};

    // ------------ Shader Queue Tests ------------
    // The head and the waiting list, what counts as a compile, the reorders and the running compile's progress line.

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

    // ------------ Selection And Totals ------------

    #[test]
    fn ctrl_toggles_one_game_shift_takes_a_range_and_a_plain_click_lets_go() {
        let list = strings(&["a", "b", "c", "d", "e"]);
        let none = Selection::default();
        let one = next_selection(&list, &none, "b", true, false);
        assert_eq!((one.selected.clone(), one.anchor.clone()), (strings(&["b"]), Some("b".to_string())));
        let two = next_selection(&list, &one, "d", true, false);
        assert_eq!(two.selected, strings(&["b", "d"]), "kept in the list's order");
        assert_eq!(next_selection(&list, &two, "b", true, false).selected, strings(&["d"]));
        let range = next_selection(&list, &one, "d", false, true);
        assert_eq!((range.selected.clone(), range.anchor.clone()), (strings(&["b", "c", "d"]), Some("b".into())));
        let back = next_selection(&list, &range, "a", false, true);
        assert_eq!(back.selected, strings(&["a", "b"]), "the range runs from the same anchor");
        let joined = next_selection(&list, &Selection { anchor: Some("e".into()), ..two }, "e", true, true);
        assert_eq!(joined.selected, strings(&["b", "d", "e"]), "Ctrl and Shift add the range");
        let fresh = next_selection(&list, &none, "c", false, true);
        assert_eq!(fresh.selected, strings(&["c"]), "with no anchor the range starts at the click");
        assert_eq!(next_selection(&list, &range, "c", false, false), Selection::default());
    }

    #[test]
    fn totals_count_only_games_that_can_compile_and_sources_add_up() {
        let ready = ShaderGameStatus { compiled: 30.0, pending: 10.0, status: ShaderStatusCode::Ready, ..game() };
        let off = ShaderGameStatus { enabled: false, compiled: 99.0, pending: 99.0, ..game() };
        assert_eq!(pipeline_totals(&[ready.clone(), off], true), PipelineTotals { compiled: 30.0, pending: 10.0 });
        assert_eq!(pipeline_totals(&[ready], false), PipelineTotals::default());
        let windows = ShaderGameStatus { windows_cache_bytes: Some(5.0), ..game() };
        assert_eq!(windows_bytes(&[windows.clone(), game(), windows]), 10.0);
        let mixed = ShaderGameStatus { shaders: 100.0, recorded: 20.0, shared: -3.0, ..game() };
        let sources = shader_sources(&mixed);
        assert_eq!((sources.files, sources.recorded, sources.shared, sources.total), (100.0, 20.0, 0.0, 120.0));
        let planned = ShaderQueueItem { estimate_secs: Some(60.0), ..item("a") };
        assert!(!unplanned_in_queue(&[planned.clone()]));
        assert!(unplanned_in_queue(&[planned, item("b")]));
        let scan = ShaderQueueItem { kind: ShaderJobKind::Scan, ..item("c") };
        assert!(!unplanned_in_queue(&[scan]), "a scan alone builds no plan");
    }
}
