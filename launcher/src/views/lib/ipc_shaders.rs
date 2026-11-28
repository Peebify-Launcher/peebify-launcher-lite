// ------------ Shader Bridge ------------
// The shader pre-compilation calls into the backend: each game's compile status, the compile queue and its controls,
// the live progress of the compile that is running, and how the check for shared shaders on peebify.net went.

use serde::Deserialize;
use serde_json::{json, Value};

use super::ipc::{id_of, parse, vocab};
use super::rpc::{self, Reply};
use crate::views::app::{Cx, Screens};

// ------------ Words ------------
// Every word the backend uses for a shader state, each read with its own default when it is missing or unknown.

vocab!(ShaderPhase {
    #[default]
    Idle = "idle",
    Scanning = "scanning",
    Compiling = "compiling",
    Finishing = "finishing",
    Handing = "handing",
    Done = "done",
    Stopped = "stopped",
    Error = "error",
});

vocab!(ShaderReason {
    #[default]
    Game = "game",
    NotDirectX = "notDirectX",
    NeedsRecording = "needsRecording",
    Gpu = "gpu",
    NotInstalled = "notInstalled",
    CacheOff = "cacheOff",
    CacheMissing = "cacheMissing",
});

vocab!(ShaderVendor {
    Nvidia = "nvidia",
    Amd = "amd",
    Intel = "intel",
    #[default]
    Other = "other",
});

vocab!(ShaderJobKind {
    #[default]
    Compile = "compile",
    Scan = "scan",
});

vocab!(ShaderQueueSource {
    #[default]
    Manual = "manual",
    Background = "background",
    Now = "now",
});

vocab!(ShaderWaitingFor {
    #[default]
    Start = "start",
    Idle = "idle",
    Battery = "battery",
    Paused = "paused",
    Game = "game",
    Disabled = "disabled",
    Busy = "busy",
    NoCard = "noCard",
    Disk = "disk",
    Turn = "turn",
});

vocab!(ShaderOutcome {
    Done = "done",
    Nothing = "nothing",
    Stopped = "stopped",
    #[default]
    Failed = "failed",
    Unsupported = "unsupported",
    Scanned = "scanned",
});

vocab!(ShaderCoverage {
    Files = "files",
    Partial = "partial",
    Recording = "recording",
    #[default]
    None = "none",
});

vocab!(ShaderCacheVerdict {
    #[default]
    Gone = "gone",
    PartGone = "partGone",
    OverLimit = "overLimit",
    Full = "full",
    GameFull = "gameFull",
    Missed = "missed",
});

vocab!(ShaderStatusCode {
    #[default]
    Unsupported = "unsupported",
    NeedsRecording = "needsRecording",
    Ready = "ready",
    Stale = "stale",
    Compiled = "compiled",
});

vocab!(ShaderWhy {
    #[default]
    Game = "game",
    NotDirectX = "notDirectX",
    NeedsRecording = "needsRecording",
    Gpu = "gpu",
    NotInstalled = "notInstalled",
    CacheOff = "cacheOff",
    CacheMissing = "cacheMissing",
    LastFailed = "lastFailed",
    Unfinished = "unfinished",
    NotPlanned = "notPlanned",
    NothingFound = "nothingFound",
    NeverCompiled = "neverCompiled",
    Driver = "driver",
    Api = "api",
    Damaged = "damaged",
    CacheGone = "cacheGone",
    CachePartlyGone = "cachePartlyGone",
    CacheMissed = "cacheMissed",
    New = "new",
    CanCompileMore = "canCompileMore",
    PlanChanged = "planChanged",
    Unreached = "unreached",
    NotReached = "notReached",
    CloseFirst = "closeFirst",
    RunOnce = "runOnce",
    TooBig = "tooBig",
    CacheFull = "cacheFull",
    GameCacheFull = "gameCacheFull",
    Partly = "partly",
    NewBelow = "newBelow",
});

vocab!(ShaderRecordBlock {
    NotDirectX = "notDirectX",
    Gpu = "gpu",
    #[default]
    Blocked = "blocked",
});

vocab!(ShaderRecorderPhase {
    #[default]
    Waiting = "waiting",
    Attaching = "attaching",
    Attached = "attached",
    Recording = "recording",
    Full = "full",
    Failed = "failed",
    Stopped = "stopped",
});

vocab!(ShaderFailureCode {
    DataFolderMissing = "dataFolderMissing",
    CompilerMissing = "compilerMissing",
    CompilerStart = "compilerStart",
    CompilerSilent = "compilerSilent",
    CompilerCrashed = "compilerCrashed",
    StoppedAtStart = "stoppedAtStart",
    LargePages = "largePages",
    DriverCrashed = "driverCrashed",
    DriverHung = "driverHung",
    Prepare = "prepare",
    PackWrite = "packWrite",
    StateWrite = "stateWrite",
    ReadFailed = "readFailed",
    Device = "device",
    DriverRejectedAll = "driverRejectedAll",
    CantBuildAll = "cantBuildAll",
    PlanTime = "planTime",
    PlanMemory = "planMemory",
    NothingToCompile = "nothingToCompile",
    #[default]
    Other = "other",
});

vocab!(ShaderRecordedStatus {
    Busy = "busy",
    Modded = "modded",
    AntiCheat = "anti-cheat",
    Unchecked = "unchecked",
    Missing = "missing",
    NoPipelines = "no-pipelines",
    Recorded = "recorded",
    Full = "full",
    NothingNew = "nothing-new",
    Stopped = "stopped",
    HelperExited = "helper-exited",
    #[default]
    Failed = "failed",
    NotHooked = "not-hooked",
    NotStarted = "not-started",
    NotAttached = "not-attached",
    TooShort = "too-short",
});

vocab!(CloudState {
    Synced = "synced",
    Checking = "checking",
    Offline = "offline",
    Unavailable = "unavailable",
    #[default]
    Off = "off",
    Paused = "paused",
    Waiting = "waiting",
    Error = "error",
});

vocab!(ShaderEngine {
    #[default]
    Unity = "unity",
    Unreal = "unreal",
});

vocab!(ShaderBackground {
    #[default]
    Ask = "ask",
    Idle = "idle",
    Off = "off",
});

vocab!(ShaderCacheMode {
    #[default]
    Default = "default",
    Unlimited = "unlimited",
    Off = "off",
    Size = "size",
});

// ------------ Jobs And The Queue ------------
// The compile or scan that is running, the queue's items and what it finished.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderJob {
    pub game_id: String,
    pub kind: ShaderJobKind,
    pub phase: ShaderPhase,
    pub done: f64,
    pub total: f64,
    pub rate: f64,
    pub eta: f64,
    pub prelaunch: bool,
    pub workers: Option<f64>,
    pub threads: Option<f64>,
    pub refused: Option<f64>,
    pub stalled_secs: Option<f64>,
    pub skipped: Option<f64>,
    pub exe_name: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderQueueItem {
    pub game_id: String,
    pub kind: ShaderJobKind,
    pub then_compile: bool,
    pub source: ShaderQueueSource,
    pub running: bool,
    pub estimate_secs: Option<f64>,
    pub cache_bytes: Option<f64>,
    pub cache_estimate: Option<f64>,
    pub cache_growth: Option<f64>,
    pub cache_capped: bool,
    pub waiting_for: Option<ShaderWaitingFor>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderFinishedScan {
    pub files: f64,
    pub with_shaders: f64,
    pub blobs: f64,
    pub unreadable: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderFinishedItem {
    pub game_id: String,
    pub outcome: ShaderOutcome,
    pub code: Option<String>,
    pub kind: Option<ShaderJobKind>,
    pub source: Option<ShaderQueueSource>,
    pub prelaunch: bool,
    pub scan: Option<ShaderFinishedScan>,
    pub done: f64,
    pub total: f64,
    pub refused: f64,
    pub skipped: f64,
    pub secs: Option<f64>,
    pub at_ms: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderQueueState {
    pub started: bool,
    pub paused: bool,
    pub head: Option<String>,
    pub total_estimate_secs: f64,
    pub items: Vec<ShaderQueueItem>,
    pub finished: Vec<ShaderFinishedItem>,
}

// ------------ Game Status ------------
// What the backend knows about one game's shaders: the verdict and why, the counts, the caches, the recorder and the
// shared shaders.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderRecorder {
    pub phase: ShaderRecorderPhase,
    pub hooked: bool,
    pub total: f64,
    pub new_shaders: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderWhyVars {
    pub done: Option<f64>,
    pub total: Option<f64>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub count: Option<f64>,
    pub refused: Option<f64>,
    pub items: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderScan {
    pub files: f64,
    pub files_with_shaders: f64,
    pub unreadable: f64,
    pub blobs: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderCompileCounts {
    pub items: f64,
    pub created: f64,
    pub refused: f64,
    pub unbuilt: f64,
    pub crashed: f64,
    pub hung: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderLastCompile {
    pub at_ms: Option<f64>,
    pub secs: Option<f64>,
    pub driver_version: Option<String>,
    pub api: Option<String>,
    pub cache_bytes: Option<f64>,
    pub counts: Option<ShaderCompileCounts>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderKept {
    pub bytes: f64,
    pub outside: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderGameCloud {
    pub entries: f64,
    pub mine: Option<f64>,
    pub foreign: Option<f64>,
    pub have: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderGameStatus {
    pub game_id: String,
    pub engine: Option<ShaderEngine>,
    pub supported: bool,
    pub reason: Option<ShaderReason>,
    pub ready: bool,
    pub plan_stale: bool,
    pub status: ShaderStatusCode,
    pub why: Option<ShaderWhy>,
    pub why_vars: ShaderWhyVars,
    pub api: String,
    pub enabled: bool,
    pub mods_active: bool,
    pub ray_tracing_objects: f64,
    pub shaders: f64,
    pub items: f64,
    pub pending: f64,
    pub compiled: f64,
    pub unsupported: f64,
    pub refused: Option<f64>,
    pub crashed: f64,
    pub hung: Option<f64>,
    pub left_out: f64,
    pub recorded_only: bool,
    pub coverage_percent: Option<f64>,
    pub last_compile_ms: Option<f64>,
    pub last_compile: Option<ShaderLastCompile>,
    pub last_compile_secs: Option<f64>,
    pub estimate_secs: Option<f64>,
    pub job: Option<ShaderJob>,
    pub cache_bytes: Option<f64>,
    pub cache_on_disk: Option<f64>,
    pub windows_cache_bytes: Option<f64>,
    pub cache_estimate: Option<f64>,
    pub cache_verdict: Option<ShaderCacheVerdict>,
    pub own_cache: bool,
    pub kept: Option<ShaderKept>,
    pub scan: Option<ShaderScan>,
    pub coverage: ShaderCoverage,
    pub recordable: bool,
    pub record_block: Option<ShaderRecordBlock>,
    pub record_enabled: bool,
    pub recorded: f64,
    pub recorder_missed: bool,
    pub shared: f64,
    pub shared_pipelines: f64,
    pub recording_bytes: f64,
    pub recording_aside_bytes: f64,
    pub shared_bytes: f64,
    pub library_bytes: f64,
    pub recorder: Option<ShaderRecorder>,
    pub recorder_stays: bool,
    pub cloud: Option<ShaderGameCloud>,
}

// ------------ Overview ------------
// The whole Shaders page in one read: the card, the driver's cache and its limit, Windows' cleanup of compiled shaders,
// threads and memory, the queue, every game and the shared shaders.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct CloudStatus {
    pub state: CloudState,
    pub retry_at_ms: Option<f64>,
    pub have: f64,
    pub uploading: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderCacheLimit {
    pub raw: f64,
    pub is_default: bool,
    pub bytes: Option<f64>,
    pub off: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderCleanup {
    pub present: bool,
    pub kept: bool,
    pub clears: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderGpu {
    pub vendor: ShaderVendor,
    pub name: String,
    pub driver_version: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderCache {
    pub used_bytes: f64,
    pub free_bytes: Option<f64>,
    pub link_missing: Option<String>,
    pub limit: Option<ShaderCacheLimit>,
    pub can_change: bool,
    pub fixed_cap_bytes: Option<f64>,
    pub cap_used_bytes: Option<f64>,
    pub game_cap_bytes: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderAutoCount {
    pub auto: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ShaderThreads {
    pub auto: f64,
    pub max: f64,
    pub background: ShaderAutoCount,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderMemory {
    pub auto: f64,
    pub max: f64,
    pub ram_gb: f64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ShaderOverview {
    pub gpu: Option<ShaderGpu>,
    pub cache: ShaderCache,
    pub cleanup: Option<ShaderCleanup>,
    pub threads: ShaderThreads,
    pub memory: ShaderMemory,
    pub queue: ShaderQueueState,
    pub games: Vec<ShaderGameStatus>,
    pub cloud: CloudStatus,
}

// ------------ Calls ------------
// Reading the overview, the cache limit and Windows' cleanup, compiling, and the queue's controls.

// Reads the shader overview quietly, asking the backend to measure afresh when told to, or nothing.
pub fn get_shader_overview(
    cx: &mut Cx<'_>,
    fresh: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ShaderOverview>) + 'static,
) {
    let args = if fresh { vec![json!({ "fresh": true })] } else { Vec::new() };
    rpc::read(cx, "shaders-overview", args, move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| parse(reply.value())));
    });
}

// Sets the driver's shader cache limit and hands back the reply or the failure text.
pub fn set_shader_cache_limit(
    cx: &mut Cx<'_>,
    mode: ShaderCacheMode,
    gigabytes: Option<f64>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<Reply, String>) + 'static,
) {
    rpc::call(cx, "shaders-set-cache-limit", vec![json!(mode.as_str()), json!(gigabytes)], move |cx, screens, r| {
        then(cx, screens, r.checked("actions.failed.setShaderCacheLimit"));
    });
}

// Sets whether Windows' disk cleanup keeps the shader cache and hands back the reply or the failure.
pub fn set_shader_cleanup(
    cx: &mut Cx<'_>,
    keep: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Result<Reply, String>) + 'static,
) {
    rpc::call(cx, "shaders-set-cleanup", vec![json!(keep)], move |cx, screens, reply| {
        then(cx, screens, reply.checked("actions.failed.setShaderCleanup"));
    });
}

// Calls a shader action, telling about a failure under the label, and hands back whether it worked.
fn ok_call(
    cx: &mut Cx<'_>,
    label: Option<&'static str>,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    rpc::action(cx, label, channel, args, move |cx, screens, reply| then(cx, screens, reply.ok()));
}

// Starts compiling the given games right away and hands back whether the backend took it.
pub fn compile_shaders(
    cx: &mut Cx<'_>,
    game_ids: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    ok_call(cx, Some("actions.failed.compileShaders"), "shaders-compile", vec![json!(game_ids)], then);
}

// Calls a queue-adding action and hands back how many games were added, or nothing when it failed.
fn added(
    cx: &mut Cx<'_>,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<f64>) + 'static,
) {
    rpc::action(cx, Some("actions.failed.queueShaders"), channel, args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().map(|reply| reply.get::<f64>("added").unwrap_or(0.0)));
    });
}

// Adds the given games to the compile queue and hands back how many were added.
pub fn add_to_shader_queue(
    cx: &mut Cx<'_>,
    game_ids: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<f64>) + 'static,
) {
    added(cx, "shaders-queue-add", vec![json!(game_ids)], then);
}

// Adds every game ready to compile to the queue and hands back how many were added.
pub fn add_ready_shaders(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<f64>) + 'static) {
    added(cx, "shaders-queue-add-ready", Vec::new(), then);
}

// Takes a game out of the compile queue and hands back whether it worked.
pub fn remove_from_shader_queue(
    cx: &mut Cx<'_>,
    game_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    ok_call(cx, Some("actions.failed.queueShaders"), "shaders-queue-remove", vec![json!(game_id)], then);
}

// Sets the compile queue's order to the given games and hands back whether it worked.
pub fn order_shader_queue(
    cx: &mut Cx<'_>,
    game_ids: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    ok_call(cx, Some("actions.failed.queueShaders"), "shaders-queue-order", vec![json!(game_ids)], then);
}

// Starts the compile queue and hands back whether the backend took it.
pub fn start_shader_queue(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_call(cx, Some("actions.failed.compileShaders"), "shaders-queue-start", Vec::new(), then);
}

// Pauses or resumes the compile queue and hands back whether it worked.
pub fn pause_shader_queue(cx: &mut Cx<'_>, paused: bool, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_call(cx, Some("actions.failed.queueShaders"), "shaders-queue-pause", vec![json!(paused)], then);
}

// Clears the given games from the compile queue, or the whole queue when none are given.
pub fn clear_shader_queue(
    cx: &mut Cx<'_>,
    game_ids: Option<Vec<String>>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = game_ids.map(|ids| json!(ids)).into_iter().collect();
    ok_call(cx, Some("actions.failed.queueShaders"), "shaders-queue-clear", args, then);
}

// Skips the compile a game is running, quietly, and hands back whether it worked.
pub fn skip_shaders(cx: &mut Cx<'_>, game_id: &str, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_call(cx, None, "shaders-skip", vec![json!(game_id)], then);
}

// Clears a game's compiled shaders and hands back whether it worked.
pub fn clear_shaders(cx: &mut Cx<'_>, game_id: &str, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_call(cx, Some("actions.failed.clearShaders"), "shaders-clear", vec![json!(game_id)], then);
}

// Deletes a game's shader recording and hands back whether it worked.
pub fn delete_shader_recording(
    cx: &mut Cx<'_>,
    game_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    ok_call(cx, Some("actions.failed.deleteShaderRecording"), "shaders-delete-recording", vec![json!(game_id)], then);
}

// Asks the backend to check for shared shaders now, quietly, and hands back whether it worked.
pub fn sync_shared_shaders(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    ok_call(cx, None, "shaders-cloud-sync", Vec::new(), then);
}

// ------------ Events ------------
// Each shader event's payload with every missing field defaulted, as the web's listeners read them.

// Returns a payload field, treating a null value as missing.
fn field<'a>(p: &'a Value, name: &str) -> Option<&'a Value> {
    p.get(name).filter(|value| !value.is_null())
}

// Reads a payload field as a number, or nothing when it is missing or not a number.
fn number(p: &Value, name: &str) -> Option<f64> {
    field(p, name).and_then(Value::as_f64)
}

// Reads a payload field as a known word, or the fallback when it is missing.
fn word<T: Default + for<'de> Deserialize<'de>>(p: &Value, name: &str, fallback: T) -> T {
    field(p, name).map_or(fallback, parse)
}

// Reads the shared shaders check status from an event, off when the state is missing.
pub fn cloud_status_of(p: &Value) -> CloudStatus {
    CloudStatus {
        state: word(p, "state", CloudState::Off),
        retry_at_ms: number(p, "retryAtMs"),
        have: number(p, "have").unwrap_or(0.0),
        uploading: field(p, "uploading").is_some_and(super::ipc::truthy),
        error: field(p, "error").and_then(Value::as_str).map(str::to_string),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderHeld {
    pub game_id: String,
    pub bytes: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderAsk {
    pub game_ids: Vec<String>,
    pub held: Vec<ShaderHeld>,
}

// Reads which games the backend asks about and the cache bytes each holds, skipping broken entries.
pub fn shader_ask(p: &Value) -> ShaderAsk {
    let list = |name: &str| p.get(name).and_then(Value::as_array).into_iter().flatten();
    let held = |h: &Value| {
        Some(ShaderHeld { game_id: h.get("gameId")?.as_str()?.to_string(), bytes: h.get("bytes")?.as_f64()? })
    };
    ShaderAsk {
        game_ids: list("gameIds").filter_map(Value::as_str).map(str::to_string).collect(),
        held: list("held").filter_map(held).collect(),
    }
}

// Reads the compile queue from an event with every missing field defaulted.
pub fn shader_queue(p: &Value) -> ShaderQueueState {
    let list = |name: &str| p.get(name).and_then(Value::as_array).into_iter().flatten();
    ShaderQueueState {
        started: field(p, "started").is_some_and(super::ipc::truthy),
        paused: field(p, "paused").is_some_and(super::ipc::truthy),
        head: field(p, "head").and_then(Value::as_str).map(str::to_string),
        total_estimate_secs: number(p, "totalEstimateSecs").unwrap_or(0.0),
        items: list("items").map(parse).collect(),
        finished: list("finished").map(parse).collect(),
    }
}

// Reads the id of the game whose fold into Windows' shader cache waits.
pub fn shader_fold_waits(p: &Value) -> String {
    id_of(p)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShaderRecorded {
    pub game_id: String,
    pub added: f64,
    pub total: f64,
    pub attached: bool,
    pub error: Option<String>,
    pub status: ShaderRecordedStatus,
    pub api: Option<String>,
    pub before_recorder: f64,
}

// Reads what a recorded session added from an event, failed when the status is missing.
pub fn shader_recorded(p: &Value) -> ShaderRecorded {
    ShaderRecorded {
        game_id: id_of(p),
        added: number(p, "added").unwrap_or(0.0),
        total: number(p, "total").unwrap_or(0.0),
        attached: field(p, "attached").is_some_and(super::ipc::truthy),
        error: field(p, "error").and_then(Value::as_str).map(str::to_string),
        status: word(p, "status", ShaderRecordedStatus::Failed),
        api: field(p, "api").and_then(Value::as_str).map(str::to_string),
        before_recorder: number(p, "beforeRecorder").unwrap_or(0.0),
    }
}

// Reads the running compile's live progress from an event with every missing field defaulted.
pub fn shader_progress(p: &Value) -> ShaderJob {
    ShaderJob {
        game_id: id_of(p),
        kind: word(p, "kind", ShaderJobKind::Compile),
        phase: word(p, "phase", ShaderPhase::Idle),
        done: number(p, "done").unwrap_or(0.0),
        total: number(p, "total").unwrap_or(0.0),
        rate: number(p, "rate").unwrap_or(0.0),
        eta: number(p, "eta").unwrap_or(0.0),
        prelaunch: field(p, "prelaunch").is_some_and(super::ipc::truthy),
        workers: number(p, "workers"),
        threads: number(p, "threads"),
        refused: number(p, "refused"),
        stalled_secs: number(p, "stalledSecs"),
        skipped: number(p, "skipped"),
        exe_name: field(p, "exeName").and_then(Value::as_str).unwrap_or_default().to_string(),
    }
}

// ------------ Tests ------------
// The shader events keep what they carry and default the rest, and the overview reads a partial reply.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_keeps_the_refused_count_and_how_long_a_compile_has_not_moved() {
        let payload = json!({ "gameId": "bd2", "kind": "compile", "phase": "compiling", "done": 5, "total": 9, "refused": 2, "stalledSecs": 90 });
        let job = shader_progress(&payload);
        assert_eq!((job.game_id.as_str(), job.done, job.total), ("bd2", 5.0, 9.0));
        assert_eq!((job.refused, job.stalled_secs), (Some(2.0), Some(90.0)));
        let next = shader_progress(&json!({ "gameId": "bd2", "phase": "compiling", "done": 6, "total": 9 }));
        assert_eq!((next.refused, next.stalled_secs, next.kind), (None, None, ShaderJobKind::Compile));
        assert_eq!(shader_progress(&Value::Null), ShaderJob::default());
        assert_eq!(shader_progress(&json!({ "exeName": "BrownDust II.exe" })).exe_name, "BrownDust II.exe");
    }

    #[test]
    fn the_queue_event_defaults_every_missing_field() {
        let queue = shader_queue(
            &json!({ "started": 1, "head": "zzz", "items": [{ "gameId": "zzz", "waitingFor": "battery" }], "finished": "x" }),
        );
        assert!(queue.started && !queue.paused);
        assert_eq!(queue.head.as_deref(), Some("zzz"));
        assert_eq!(queue.items[0].waiting_for, Some(ShaderWaitingFor::Battery));
        assert_eq!(queue.items[0].source, ShaderQueueSource::Manual);
        assert!(queue.finished.is_empty());
        assert_eq!(shader_queue(&Value::Null), ShaderQueueState::default());
    }

    #[test]
    fn recorded_cloud_ask_and_fold_events_take_the_web_defaults() {
        let recorded = shader_recorded(&json!({ "gameId": "wuwa", "status": "anti-cheat" }));
        assert_eq!((recorded.status, recorded.added, recorded.attached), (ShaderRecordedStatus::AntiCheat, 0.0, false));
        assert_eq!(shader_recorded(&json!({})).status, ShaderRecordedStatus::Failed);
        let cloud = cloud_status_of(&json!({ "state": "waiting", "retryAtMs": 9 }));
        assert_eq!((cloud.state, cloud.retry_at_ms, cloud.uploading), (CloudState::Waiting, Some(9.0), false));
        assert_eq!(cloud_status_of(&Value::Null).state, CloudState::Off);
        let ask = shader_ask(
            &json!({ "gameIds": ["zzz", 4], "held": [{ "gameId": "zzz", "bytes": 10 }, { "gameId": "x" }] }),
        );
        assert_eq!(ask.game_ids, ["zzz"]);
        assert_eq!(ask.held, [ShaderHeld { game_id: "zzz".to_string(), bytes: 10.0 }]);
        assert_eq!(shader_ask(&Value::Null), ShaderAsk::default());
        assert_eq!(shader_fold_waits(&json!({ "gameId": "hsr" })), "hsr");
    }

    #[test]
    fn the_overview_reads_a_partial_reply() {
        let overview: ShaderOverview = parse(&json!({
            "gpu": { "vendor": "amd", "name": "RX", "driverVersion": "24.1" },
            "cache": { "usedBytes": 5, "limit": { "raw": 0, "isDefault": true } },
            "games": [{ "gameId": "zzz", "status": "stale", "why": "canCompileMore", "whyVars": { "from": "1" }, "reason": null }],
            "cloud": { "state": "synced" },
        }));
        assert_eq!(overview.gpu.map(|gpu| gpu.vendor), Some(ShaderVendor::Amd));
        assert_eq!(overview.cache.limit.map(|limit| limit.is_default), Some(true));
        let game = &overview.games[0];
        assert_eq!(
            (game.status, game.why, game.reason),
            (ShaderStatusCode::Stale, Some(ShaderWhy::CanCompileMore), None)
        );
        assert_eq!(game.why_vars.from.as_deref(), Some("1"));
        assert_eq!((game.coverage, overview.cloud.state), (ShaderCoverage::None, CloudState::Synced));
        assert!(overview.cleanup.is_none() && overview.queue.items.is_empty());
    }

    #[test]
    fn every_word_reads_back_from_its_wire_text() {
        for why in ShaderWhy::ALL {
            assert_eq!(why.as_str().parse::<ShaderWhy>(), Ok(*why));
        }
        assert_eq!("not-attached".parse::<ShaderRecordedStatus>(), Ok(ShaderRecordedStatus::NotAttached));
        assert_eq!(ShaderFailureCode::ALL.len(), 20);
        assert_eq!(ShaderCacheMode::Size.as_str(), "size");
    }
}
