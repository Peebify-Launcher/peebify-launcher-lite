// ------------ Shader Status ------------
// Decides what each game's status on the Shaders page says, plus the pure helpers its views share: what a game can
// do, the sections, and the finished, failure and scan wording.

use super::format::{fmt_number, percent_text};
use super::i18n::{tv, Arg};
use super::ipc_shaders::{
    ShaderBackground, ShaderCoverage, ShaderFailureCode, ShaderFinishedItem, ShaderFinishedScan, ShaderGameStatus,
    ShaderJob, ShaderJobKind, ShaderOutcome, ShaderPhase, ShaderQueueSource, ShaderQueueState, ShaderReason,
    ShaderRecordBlock, ShaderRecorderPhase, ShaderStatusCode, ShaderVendor, ShaderWaitingFor, ShaderWhy,
};
use super::shaders_queue::{queued_compile_ids, ShaderQueueEntry};
use crate::views::data::games::game_meta;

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
        || matches!(game.record_block, Some(ShaderRecordBlock::Gpu | ShaderRecordBlock::Blocked))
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

#[cfg(test)]
pub(super) mod tests;
