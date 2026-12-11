// ------------ Shader Status ------------
// Whether a game can be pre-compiled here and why not, what Peebify saved for it (its last compile, what it compiled,
// its last scan), the shader settings, and the overview and queue state the Shaders page reads.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::Mutex;
use peebify_helpers::shaders::pack::Key;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::backend::library::game_profiles::{self, Engine, ShaderProfile};
use crate::backend::shaders::amd::{careful_secs, GameKey};
use crate::backend::shaders::cache::{
    self, api_for, can_compile, profile_api, ApiSeen, CacheLoss, CacheSize, WarmedFile,
};
use crate::backend::shaders::cloud::game_version;
use crate::backend::shaders::compile::at_background_priority;
use crate::backend::shaders::d3dscache::{self, FoldState, When};
use crate::backend::shaders::gpu::{self, Caps, Gpu, Vendor};
use crate::backend::shaders::jobs::{Conditions, Kind, Outcome, Source, Trigger};
use crate::backend::shaders::library::{
    key_of, mtime_ms, write_atomic, Library, INDEX_FILE, LIBRARY_FILE, RECORDING_ASIDE_FILE, RECORDING_FILE,
    SHARED_FILE,
};
use crate::backend::shaders::plan::{self, file_stamp, stamp_now, PlanTarget, Replan, PLANNER_VERSION};
use crate::backend::shaders::recorder::RECORD_SETTLE;
use crate::backend::shaders::unity::{self, READER_VERSION};
use crate::backend::shaders::verdict::{self, complete, coverage_percent, key_counts, Auto, Judged, KeyCounts};
use crate::backend::shaders::warm::{
    auto_memory_gb, auto_threads, logical_cpus, max_memory_gb, ram_gb, rate_for, secs_for, threads_for, ColdRun, Speed,
};
use crate::backend::shaders::{amd, recorder, service, warm, Phase, ShaderService};
use crate::backend::system::host::{self, App};
use crate::backend::{arg_str, ok_with};

const QUEUE_EVENT: &str = "shader-queue";
pub(super) const STATE_FILE: &str = "state.json";
const BAD_STATE_FILE: &str = "state.json.bad";
pub(super) const WARMED_FILE: &str = "warmed.bin";
pub(super) const PLAN_FILE: &str = "plan.bin";
pub(super) const FAILED_FILE: &str = "failed.bin";
pub(super) const CRASHED_FILE: &str = "crashed.bin";
const KEYS_MAGIC: &[u8; 8] = b"PEEBKEYS";
const KEYS_VERSION: u32 = 3;
pub(in crate::backend) const DEFAULT_RECORD_LIMIT_MB: u32 = 1024;
static STATE_TURN: Mutex<()> = Mutex::new(());

// ------------ What Can Be Compiled ------------
// A game opts in with a profile "shaders" key and runs DirectX 11 or 12 on an NVIDIA, AMD or Intel card, or Vulkan on
// NVIDIA; it compiles from files or recordings as the card allows (shared ones while downloading), driver cache on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(in crate::backend) enum Unsupported {
    Game,
    NotDirectX,
    NeedsRecording,
    Gpu,
    NotInstalled,
    CacheOff,
    CacheMissing,
}

impl Unsupported {
    // Returns the code the Shaders page uses for this reason a game cannot be pre-compiled.
    pub(super) fn code(self) -> &'static str {
        match self {
            Unsupported::Game => "game",
            Unsupported::NotDirectX => "notDirectX",
            Unsupported::NeedsRecording => "needsRecording",
            Unsupported::Gpu => "gpu",
            Unsupported::NotInstalled => "notInstalled",
            Unsupported::CacheOff => "cacheOff",
            Unsupported::CacheMissing => "cacheMissing",
        }
    }
}

// Tells whether a game's profile, API and card let it compile from files or recordings, or why not.
fn check_support(
    shaders: Option<ShaderProfile>,
    api: &str,
    gpu: Option<(Vendor, Caps)>,
    recorded: bool,
    scanned: bool,
) -> Result<(), Unsupported> {
    let shaders = shaders.ok_or(Unsupported::Game)?;
    if !can_compile(api) {
        return Err(Unsupported::NotDirectX);
    }
    let caps = match gpu {
        Some((Vendor::Nvidia | Vendor::Amd | Vendor::Intel, caps)) if api != "vulkan" || caps.vulkan => caps,
        Some(_) | None => return Err(Unsupported::Gpu),
    };
    let readable = api == "dx11" && caps.compile_files_dx11 && (shaders.files || scanned);
    if readable || (recorded && caps.compile_recorded) {
        Ok(())
    } else {
        Err(Unsupported::NeedsRecording)
    }
}

// Adds the not-installed reason to a support check that otherwise passed.
fn support_verdict(check: Result<(), Unsupported>, installed: bool) -> Result<(), Unsupported> {
    check?;
    if installed {
        Ok(())
    } else {
        Err(Unsupported::NotInstalled)
    }
}

// Tells whether Peebify can read shaders straight from this engine's game files.
pub(super) fn has_file_reader(engine: Engine) -> bool {
    engine == Engine::Unity
}

// Returns the game's saved install path, or nothing when it is blank.
pub(super) fn game_path(app: &App, game_id: &str) -> Option<String> {
    let path = app.backend().config.get(&format!("games.{game_id}.gamePath"));
    path.as_str().map(str::trim).filter(|p| !p.is_empty()).map(str::to_string)
}

pub(super) struct Support {
    pub(super) api: String,
    pub(super) dir: PathBuf,
    pub(super) state: GameState,
    pub(super) recorded: bool,
    pub(super) verdict: Result<(), Unsupported>,
    pub(super) ray_tracing: bool,
}

impl ShaderService {
    // Gathers a game's API, folder, saved state, recording and whether it can be pre-compiled here.
    pub(super) fn support_of(&self, game_id: &str) -> Support {
        let profile = game_profiles::profile(game_id);
        let dir = game_dir(&self.app, game_id);
        let state = load_state(&dir);
        let api = api_for(&self.app, game_id, profile, &state);
        let recorded = Library::has_recorded_shaders(&dir, shared_on(&self.app));
        let gpu = self.gpu().map(|g| (g.vendor, g.caps()));
        let check = check_support(game_profiles::shader_profile(profile), &api, gpu, recorded, scan_found(&state))
            .and_then(|()| gpu.map_or(Ok(()), |(vendor, caps)| cache::cache_hold(vendor, caps)));
        let verdict = support_verdict(check, self.installed(game_id));
        Support { api, dir, state, recorded, verdict, ray_tracing: ray_tracing_on(&self.app) }
    }
}

// ------------ Saved State ------------
// Per game: the last compile's target, plan keys and stamp, results, measures and scans; a new driver, exe name or API
// starts the compiled set over. Scan, keys, speed and launch facts outlive Clear; a bad state.json is set aside.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct ScanRecord {
    pub(super) at_ms: i64,
    pub(super) files: usize,
    pub(super) files_with_shaders: usize,
    pub(super) unreadable: usize,
    #[serde(alias = "shaders")]
    pub(super) groups: usize,
    #[serde(alias = "containers")]
    pub(super) blobs: usize,
    pub(super) fingerprint: String,
}

#[derive(Serialize, Deserialize, Default, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Counts {
    pub(super) items: usize,
    pub(super) created: usize,
    pub(super) refused: usize,
    pub(super) unbuilt: usize,
    pub(super) crashed: usize,
    pub(super) hung: usize,
}

impl Counts {
    // Returns how many items failed in any way.
    pub(super) fn failed(&self) -> usize {
        self.refused + self.unbuilt + self.crashed + self.hung
    }

    // Adds another leg's counts to these.
    pub(super) fn add(&mut self, other: &Counts) {
        self.items += other.items;
        self.created += other.created;
        self.refused += other.refused;
        self.unbuilt += other.unbuilt;
        self.crashed += other.crashed;
        self.hung += other.hung;
    }
}

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default, rename_all = "camelCase")]
pub(in crate::backend) struct GameState {
    pub(super) nothing_found: bool,
    pub(super) replan_failed: String,
    pub(super) driver: String,
    pub(super) driver_label: String,
    pub(super) exe: String,
    pub(super) api: String,
    pub(super) shaders: usize,
    pub(super) last_compile_ms: Option<i64>,
    #[serde(default = "complete_unknown")]
    pub(super) complete_ms: Option<i64>,
    pub(super) rate: Option<f64>,
    pub(super) last_compile_secs: Option<f64>,
    pub(in crate::backend) cache_bytes: Option<u64>,
    pub(super) cache_partial: u64,
    pub(super) secs_partial: f64,
    pub(super) print: String,
    pub(super) created: Option<usize>,
    pub(super) counts_partial: Counts,
    pub(super) last: Option<Counts>,
    pub(super) failed_at: Option<String>,
    pub(super) left_out: usize,
    pub(super) recorded_only: bool,
    pub(super) plan_stamp: String,
    pub(super) planned_more: bool,
    pub(super) scan: Option<ScanRecord>,
    pub(super) shader_files: Vec<String>,
    pub(in crate::backend) cache_keys: BTreeSet<String>,
    pub(super) warmed_files: Vec<WarmedFile>,
    pub(super) warmed_at_ms: Option<i64>,
    pub(super) bytes_per_item: Option<u64>,
    pub(super) reach: Option<Reach>,
    pub(super) pso: PsoFile,
    pub(super) speed: Option<Speed>,
    pub(super) cold: Option<ColdRun>,
    pub(super) auto: Auto,
    pub(super) api_seen: ApiSeen,
    pub(super) launched_name: String,
    pub(super) game_key: Option<GameKey>,
    pub(super) warmed_ags: String,
    pub(super) d3dscache: FoldState,
    pub(super) careful_owed: bool,
    pub(super) careful_mark: String,
    pub(super) recorder_missed: bool,
    pub(super) traversal: Option<TraversalRun>,
}

#[derive(Serialize, Deserialize, Default, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct TraversalRun {
    pub(super) active: bool,
    pub(super) placed: u64,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub(super) struct Reach {
    pub(super) compile_ms: i64,
    pub(super) reached: bool,
}

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct PsoFile {
    pub(super) delivered_ms: Option<i64>,
    pub(super) header: String,
    pub(super) refused: String,
    pub(super) handed: String,
}

// Tells whether the last complete compile never reached the game's cache.
pub(super) fn unreached(state: &GameState) -> bool {
    state.reach.is_some_and(|reach| !reach.reached && Some(reach.compile_ms) == state.complete_ms)
}

pub(super) const COMPLETE_UNKNOWN: i64 = -1;

// Returns the marker for a completion time saved before completion times were kept.
fn complete_unknown() -> Option<i64> {
    Some(COMPLETE_UNKNOWN)
}

// Tells whether the last scan found any shaders in the game's files.
pub(super) fn scan_found(state: &GameState) -> bool {
    state.scan.as_ref().is_some_and(|scan| scan.blobs > 0 || scan.groups > 0)
}

// Builds the mark that ties a failed compile to its driver and plan print.
pub(super) fn failure_mark(driver: &str, print: &str) -> String {
    format!("{driver}|{print}")
}

// Tells whether the last compile failed on this driver with the current plan.
pub(super) fn last_failed(state: &GameState, driver: &str) -> bool {
    state.failed_at.as_deref() == Some(failure_mark(driver, &state.print).as_str())
}

// Forgets a game's failure, miss and hold marks when something changed, and tells whether any were set.
pub(super) fn forget_failure(state: &mut GameState, changed: bool) -> bool {
    if !changed {
        return false;
    }
    let owed = std::mem::take(&mut state.careful_owed);
    let miss = state.reach.take_if(|reach| !reach.reached).is_some();
    let marks = [state.failed_at.take(), state.auto.failed_key.take(), state.auto.held_key.take()];
    owed || miss || marks.iter().any(Option::is_some)
}

// Returns the state Clear keeps, the scan, keys, speed and launch facts, or nothing when none are left.
pub(super) fn cleared_state(state: GameState) -> Option<GameState> {
    let seen = state.api_seen != ApiSeen::default();
    let launch = !state.launched_name.is_empty() || state.game_key.is_some();
    if state.scan.is_none() && state.cache_keys.is_empty() && state.speed.is_none() && !seen && !launch {
        return None;
    }
    let shaders = if state.scan.is_some() { state.shaders } else { 0 };
    let (scan, shader_files, cache_keys, speed) = (state.scan, state.shader_files, state.cache_keys, state.speed);
    let (api_seen, launched_name, game_key) = (state.api_seen, state.launched_name, state.game_key);
    let kept = GameState { shaders, scan, shader_files, cache_keys, speed, api_seen, ..GameState::default() };
    Some(GameState { launched_name, game_key, ..kept })
}

// Sets the plan stamp, dropping the unfinished compile's totals when the plan changed.
pub(super) fn restamp(state: &mut GameState, stamp: String) {
    if state.plan_stamp != stamp {
        (state.cache_partial, state.secs_partial, state.counts_partial) = (0, 0.0, Counts::default());
    }
    state.plan_stamp = stamp;
}

// Adds a compile leg to the saved state, closing the compile's totals when it completed.
pub(super) fn record_leg(state: &mut GameState, leg: &Counts, seconds: f64, grown: u64, complete: bool, crashed: bool) {
    state.counts_partial.add(leg);
    if !complete {
        if leg.items > 0 {
            state.cache_partial += grown;
            if !crashed {
                state.secs_partial += seconds;
            }
        }
        return;
    }
    let whole = std::mem::take(&mut state.counts_partial);
    if whole.items > 0 && !crashed {
        state.last_compile_secs = Some(state.secs_partial + seconds);
    }
    let total = state.cache_partial + grown;
    if whole.items > 0 && total > 0 {
        state.cache_bytes = Some(total);
    }
    state.last = Some(whole);
    state.secs_partial = 0.0;
    state.cache_partial = 0;
}

// Tells whether the game's files changed since the last scan, or were never scanned.
pub(super) fn needs_scan(state: &GameState, fingerprint: &str) -> bool {
    state.scan.as_ref().is_none_or(|scan| scan.fingerprint != fingerprint)
}

// Returns where a game's shaders come from for the page: files, a partial scan, a recording or none.
fn coverage(files: bool, scanned: bool, recorded: bool, dx11: bool) -> &'static str {
    if dx11 && files {
        "files"
    } else if dx11 && scanned {
        "partial"
    } else if recorded {
        "recording"
    } else {
        "none"
    }
}

// Returns the folder Peebify keeps a game's shader data in.
pub(in crate::backend) fn game_dir(app: &App, game_id: &str) -> PathBuf {
    app.backend().user_data.join("shaders").join(game_id)
}

// Reads a game's saved shader state, or an empty one when it cannot be read.
pub(in crate::backend) fn load_state(dir: &Path) -> GameState {
    read_state(dir).unwrap_or_default()
}

// Reads a game's saved state, setting a damaged file aside and failing only when it cannot be read.
fn read_state(dir: &Path) -> Result<GameState, String> {
    let path = dir.join(STATE_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(GameState::default()),
        Err(e) => return Err(format!("could not read {}: {e}", path.display())),
    };
    Ok(serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        let aside = std::fs::rename(&path, dir.join(BAD_STATE_FILE)).is_ok();
        log::warn!(
            "shaders: {} couldn't be read ({e}){}",
            path.display(),
            if aside { ", so it was set aside as state.json.bad" } else { "" }
        );
        GameState::default()
    }))
}

// Writes a game's shader state to disk in one step.
pub(super) fn save_state(dir: &Path, state: &GameState) -> Result<(), String> {
    let path = dir.join(STATE_FILE);
    let bytes = serde_json::to_vec_pretty(state).map_err(|e| not_saved(&path, e.to_string()))?;
    write_atomic(&path, &bytes).map_err(|e| not_saved(&path, e.to_string()))
}

// Changes a game's saved state under a lock, writing only when the change made a difference.
pub(super) fn update_state(dir: &Path, change: impl FnOnce(&mut GameState)) -> Result<GameState, String> {
    let _turn = STATE_TURN.lock();
    let mut state = read_state(dir).inspect_err(|e| log::warn!("shaders: {e}, so nothing was saved over it"))?;
    let before = serde_json::to_vec(&state).ok();
    change(&mut state);
    if before.is_none() || serde_json::to_vec(&state).ok() != before {
        save_state(dir, &state)?;
    }
    Ok(state)
}

// Logs and returns the message for a file that could not be saved.
fn not_saved(path: &Path, error: String) -> String {
    let message = format!("could not save {}: {error}", path.display());
    log::warn!("shaders: {message}");
    message
}

// Estimates a game's driver cache size from what is on disk, measures and the pending work.
pub(super) fn cache_size(
    game_id: &str,
    dir: &Path,
    state: &GameState,
    gpu: &Gpu,
    counts: &KeyCounts,
    left: Option<usize>,
) -> CacheSize {
    let profile = game_profiles::shader_profile(game_profiles::profile(game_id)).and_then(|s| s.cache_bytes_per_item);
    let per_item = cache::bytes_per_item(state.bytes_per_item, profile, gpu.caps());
    let (items, pending) = match counts.items {
        0 => {
            let packed = Library::pack_pipelines(dir);
            (packed, packed)
        }
        items => (items, counts.pending),
    };
    let windows = d3dscache::game_bytes(state, None, gpu);
    let on_disk = disk_total(cache::on_disk_for(gpu.vendor, state), windows);
    let measured = on_disk.filter(|_| windows.is_some() && counts.compiled >= cache::MEASURED_FROM);
    let per_item = measured.map_or(per_item, |bytes| bytes / counts.compiled as u64);
    let bytes = if windows.is_some() { on_disk } else { state.cache_bytes };
    cache::sized(bytes, per_item, items, left.unwrap_or(pending), on_disk)
}

// Adds the driver's and Windows' cache bytes, or nothing when neither is known.
pub(super) fn disk_total(driver: Option<u64>, windows: Option<u64>) -> Option<u64> {
    match (driver, windows) {
        (None, None) => None,
        (driver, windows) => Some(driver.unwrap_or(0) + windows.unwrap_or(0)),
    }
}

// ------------ Key Files ------------
// plan.bin, warmed.bin, failed.bin and crashed.bin: magic, version, owner (driver, exe, API, AGS app), sorted keys and
// later sections; a damaged one reads as nothing, and a headerless old one belongs to the saved owner, or none.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct KeyFile {
    pub(super) identity: String,
    pub(super) keys: HashSet<Key>,
    pub(super) legacy: bool,
}

// Builds the owner a key file belongs to from the driver, exe name and API.
pub(super) fn target_identity(driver: &str, exe: &str, api: &str) -> String {
    format!("{driver}|{exe}|{api}")
}

// Adds the AGS app name to an owner when the compile used one.
pub(super) fn with_ags(identity: String, app: &str) -> String {
    match app {
        "" => identity,
        app => format!("{identity}|ags={app}"),
    }
}

// Returns the owner a game's key files should have now, on this card and API.
pub(super) fn target_now(game_id: &str, state: &GameState, gpu: &Gpu, api: &str) -> String {
    let named = game_profiles::client_process_name(game_profiles::profile(game_id));
    let exe = if state.exe.eq_ignore_ascii_case(named) { state.exe.as_str() } else { named };
    with_ags(target_identity(&known_driver(gpu, state), exe, api), &state.warmed_ags)
}

// Tells whether two owners match, comparing exe names without case where the card allows.
pub(super) fn same_target(saved: &str, identity: &str, caps: Caps) -> bool {
    let (mut saved, mut identity) = (saved.split('|'), identity.split('|'));
    let driver = saved.next() == identity.next();
    let exe = match (saved.next(), identity.next()) {
        (Some(a), Some(b)) if caps.key_case_sensitive => a == b,
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        _ => false,
    };
    driver && exe && saved.eq(identity)
}

// Returns the card's driver id, or the saved one when the card gives none.
pub(super) fn known_driver(gpu: &Gpu, state: &GameState) -> String {
    match gpu.driver_id.as_str() {
        "" => state.driver.clone(),
        known => known.to_string(),
    }
}

// Builds the owner of the failed keys, which also changes with the planner version.
pub(super) fn failed_identity(target: &str) -> String {
    format!("{target}|{PLANNER_VERSION}")
}

// Reads a key file, dropping a headerless old one when no owner was saved.
pub(super) fn load_keys(path: &Path, state: &GameState) -> Option<KeyFile> {
    read_keys(path, state).filter(|file| !file.legacy || !state.driver.is_empty())
}

// Reads a key file's owner and keys, giving a headerless old one the saved owner.
fn read_keys(path: &Path, state: &GameState) -> Option<KeyFile> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.starts_with(KEYS_MAGIC) {
        let (identity, sections) = decode_keys(&bytes)?;
        return Some(KeyFile { identity, keys: sections.into_iter().next()?, legacy: false });
    }
    let keys = legacy_keys(&bytes)?;
    Some(KeyFile { identity: target_identity(&state.driver, &state.exe, &state.api), keys, legacy: true })
}

// Writes a key file holding one set of keys under its owner.
pub(super) fn save_keys(path: &Path, identity: &str, keys: &HashSet<Key>) -> Result<(), String> {
    write_key_file(path, &encode_keys(identity, &[keys]))
}

// Writes a key file in one step and drops the cached counts for its folder.
pub(super) fn write_key_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let written = write_atomic(path, bytes).map_err(|e| not_saved(path, e.to_string()));
    if let Some(dir) = path.parent() {
        verdict::forget_counts(dir);
    }
    written
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub(super) struct FailedKeys {
    pub(super) identity: String,
    pub(super) refused: HashSet<Key>,
    pub(super) unbuilt: HashSet<Key>,
    pub(super) unsupported: HashSet<Key>,
}

impl FailedKeys {
    // Tells whether a key was refused, left unbuilt or unsupported.
    pub(super) fn contains(&self, key: &Key) -> bool {
        self.refused.contains(key) || self.unbuilt.contains(key) || self.unsupported.contains(key)
    }
}

// Reads the refused, unbuilt and unsupported keys, or nothing when the file is missing or damaged.
pub(super) fn load_failed(path: &Path) -> Option<FailedKeys> {
    let (identity, sections) = decode_keys(&std::fs::read(path).ok()?)?;
    let mut sections = sections.into_iter();
    let (refused, unbuilt) = (sections.next()?, sections.next()?);
    Some(FailedKeys { identity, refused, unbuilt, unsupported: sections.next().unwrap_or_default() })
}

// Writes the refused, unbuilt and unsupported keys under their owner.
pub(super) fn save_failed(path: &Path, failed: &FailedKeys) -> Result<(), String> {
    let sections = [&failed.refused, &failed.unbuilt, &failed.unsupported];
    write_key_file(path, &encode_keys(&failed.identity, &sections))
}

// Reads the keys that crashed the driver, or nothing when the file is missing or damaged.
pub(super) fn load_crashed(path: &Path) -> Option<KeyFile> {
    let (identity, sections) = decode_keys(&std::fs::read(path).ok()?)?;
    Some(KeyFile { identity, keys: sections.into_iter().next()?, legacy: false })
}

// ------------ Compiled Items And Their Units ------------
// warmed.bin holds the items the driver created and the units they turned on, so a later compile skips covered work; on
// AMD a third section holds what an unfinished compile created, counted once it completes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct WarmedKeys {
    pub(super) identity: String,
    pub(super) items: HashSet<Key>,
    pub(super) units: HashSet<Key>,
    pub(super) partial: HashSet<Key>,
    pub(super) legacy: bool,
}

// Reads the compiled items, their units and unfinished work, treating an old file as items only.
pub(super) fn load_warmed(path: &Path, state: &GameState) -> Option<WarmedKeys> {
    let bytes = std::fs::read(path).ok()?;
    if bytes.starts_with(KEYS_MAGIC) {
        let (identity, sections) = decode_keys(&bytes)?;
        let mut sections = sections.into_iter();
        let items = sections.next()?;
        let units = sections.next().unwrap_or_default();
        let partial = sections.next().unwrap_or_default();
        return Some(WarmedKeys { identity, items, units, partial, legacy: false });
    }
    let items = legacy_keys(&bytes)?;
    (!state.driver.is_empty()).then(|| WarmedKeys {
        identity: target_identity(&state.driver, &state.exe, &state.api),
        items,
        units: HashSet::new(),
        partial: HashSet::new(),
        legacy: true,
    })
}

// Writes the compiled items and units, adding the unfinished section only when it has keys.
pub(super) fn save_warmed(
    path: &Path,
    identity: &str,
    items: &HashSet<Key>,
    units: &HashSet<Key>,
    partial: &HashSet<Key>,
) -> Result<(), String> {
    match partial.is_empty() {
        true => write_key_file(path, &encode_keys(identity, &[items, units])),
        false => write_key_file(path, &encode_keys(identity, &[items, units, partial])),
    }
}

pub(super) struct KeyView<'a> {
    pub(super) identity: String,
    pub(super) sections: Vec<&'a [Key]>,
    pub(super) legacy: bool,
}

// Views a key file's sections in place without copying the keys.
pub(super) fn view_keys<'a>(bytes: &'a [u8], state: &GameState) -> Option<KeyView<'a>> {
    if bytes.starts_with(KEYS_MAGIC) {
        let (identity, sections) = key_sections(bytes)?;
        return Some(KeyView { identity, sections, legacy: false });
    }
    let keys = legacy_view(bytes)?;
    Some(KeyView { identity: target_identity(&state.driver, &state.exe, &state.api), sections: vec![keys], legacy: true })
}

// Encodes an owner and its key sections, sorted, into the key file format.
pub(super) fn encode_keys(identity: &str, sections: &[&HashSet<Key>]) -> Vec<u8> {
    let size: usize = sections.iter().map(|keys| 4 + keys.len() * 20).sum();
    let mut out = Vec::with_capacity(KEYS_MAGIC.len() + 16 + identity.len() + size);
    out.extend_from_slice(KEYS_MAGIC);
    out.extend_from_slice(&KEYS_VERSION.to_le_bytes());
    out.extend_from_slice(&(identity.len() as u32).to_le_bytes());
    out.extend_from_slice(identity.as_bytes());
    let more = sections.len().saturating_sub(1) as u32;
    for (index, keys) in sections.iter().enumerate() {
        if index == 1 {
            out.extend_from_slice(&more.to_le_bytes());
        }
        let mut sorted: Vec<&Key> = keys.iter().collect();
        sorted.sort();
        out.extend_from_slice(&(sorted.len() as u32).to_le_bytes());
        out.extend(sorted.into_iter().flatten());
    }
    if more == 0 {
        out.extend_from_slice(&more.to_le_bytes());
    }
    out
}

// Decodes a key file into its owner and key sets, or nothing when damaged or holding duplicates.
pub(super) fn decode_keys(bytes: &[u8]) -> Option<(String, Vec<HashSet<Key>>)> {
    let (identity, sections) = key_sections(bytes)?;
    Some((identity, sections.into_iter().map(key_set).collect::<Option<_>>()?))
}

// Splits a key file into its owner and key sections, or nothing when the bytes are damaged.
pub(super) fn key_sections(bytes: &[u8]) -> Option<(String, Vec<&[Key]>)> {
    let rest = bytes.strip_prefix(KEYS_MAGIC.as_slice())?;
    let (version, rest) = take_u32(rest)?;
    if version == 0 {
        return None;
    }
    let (len, rest) = take_u32(rest)?;
    let (identity, rest) = rest.split_at_checked(len as usize)?;
    let identity = std::str::from_utf8(identity).ok()?.to_string();
    let (first, mut rest) = take_section(rest)?;
    let mut sections = vec![first];
    if version >= 2 {
        let (more, after) = take_u32(rest)?;
        rest = after;
        for _ in 0..more {
            let (keys, after) = take_section(rest)?;
            sections.push(keys);
            rest = after;
        }
    }
    (version > KEYS_VERSION || rest.is_empty()).then_some((identity, sections))
}

// Takes one counted section of keys off the front of the bytes.
fn take_section(bytes: &[u8]) -> Option<(&[Key], &[u8])> {
    let (count, rest) = take_u32(bytes)?;
    let (listed, rest) = rest.split_at_checked((count as usize).checked_mul(20)?)?;
    Some((listed.as_chunks::<20>().0, rest))
}

// Turns a list of keys into a set, or nothing when a key repeats.
fn key_set(keys: &[Key]) -> Option<HashSet<Key>> {
    let set: HashSet<Key> = keys.iter().copied().collect();
    (set.len() == keys.len()).then_some(set)
}

// Takes a little-endian number off the front of the bytes.
pub(super) fn take_u32(bytes: &[u8]) -> Option<(u32, &[u8])> {
    let (head, rest) = bytes.split_first_chunk::<4>()?;
    Some((u32::from_le_bytes(*head), rest))
}

// Reads a headerless old key file into a set of keys.
fn legacy_keys(bytes: &[u8]) -> Option<HashSet<Key>> {
    legacy_view(bytes).map(|keys| keys.iter().copied().collect())
}

// Views a headerless old key file's keys, or nothing unless they are whole and strictly sorted.
fn legacy_view(bytes: &[u8]) -> Option<&[Key]> {
    let (keys, rest) = bytes.as_chunks::<20>();
    (rest.is_empty() && keys.is_sorted_by(|a, b| a < b)).then_some(keys)
}

// ------------ Settings ------------
// A game's own "After an update" and ray tracing choices win over the Shaders settings, pre-compiling off turns both
// off, and a game left out of Add all ready still compiles from its own buttons, before launch and in the background.

// Reads a shader setting from the behavior settings.
pub(super) fn behavior(app: &App, key: &str) -> Value {
    app.backend().config.get(&format!("behavior.{key}"))
}

// Tells whether shader pre-compiling is on, which it is unless turned off.
pub(super) fn precompile_on(app: &App) -> bool {
    behavior(app, "shaderPrecompile") != Value::Bool(false)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Background {
    Ask,
    Idle,
    Off,
}

// Returns how background compiles run: ask, when idle, or off when pre-compiling is off.
pub(super) fn background_mode(app: &App) -> Background {
    if !precompile_on(app) {
        return Background::Off;
    }
    match behavior(app, "shaderBackground") {
        Value::String(s) if s == "ask" => Background::Ask,
        Value::String(s) if s == "off" => Background::Off,
        _ => Background::Idle,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum BeforeLaunch {
    Always,
    Quick,
    Never,
}

// Returns whether a launch compiles first always, only when quick, or never.
pub(super) fn before_launch_mode(app: &App) -> BeforeLaunch {
    match behavior(app, "shaderBeforeLaunch").as_str() {
        Some("quick") => BeforeLaunch::Quick,
        Some("never") => BeforeLaunch::Never,
        _ => BeforeLaunch::Always,
    }
}

// Returns the recording size limit in MB, or the default when the setting is unreadable.
pub(super) fn record_limit_mb(app: &App) -> u32 {
    behavior(app, "shaderRecordLimit")
        .as_str()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_RECORD_LIMIT_MB)
}

// Works out the upload and download switches from the policy, pre-compiling and each setting.
fn share_flags_from(policy: bool, master: bool, upload: &Value, download: &Value) -> (bool, bool) {
    let on = |setting: &Value| policy && master && *setting != Value::Bool(false);
    (on(upload), on(download))
}

// Returns the user's own upload and download choices, ignoring the server policy.
pub(super) fn own_share_flags(app: &App) -> (bool, bool) {
    let (upload, download) = (behavior(app, "shaderShareUpload"), behavior(app, "shaderShareDownload"));
    share_flags_from(
        true,
        precompile_on(app) && crate::backend::system::remote_config::peebify_content_on(app),
        &upload,
        &download,
    )
}

// Returns whether shaders upload and download, with the server policy applied.
pub(super) fn share_flags(app: &App) -> (bool, bool) {
    let policy = app.backend().policy.shader_sharing();
    let (upload, download) = own_share_flags(app);
    (policy && upload, policy && download)
}

// Tells whether pre-compiling is on for this game, which it is unless turned off.
pub(super) fn game_enabled(app: &App, game_id: &str) -> bool {
    app.backend().config.get(&format!("games.{game_id}.shaderPrecompile")) != Value::Bool(false)
}

// Tells whether shared shaders are downloaded and used.
pub(super) fn shared_on(app: &App) -> bool {
    share_flags(app).1
}

// Tells whether ray tracing pipelines are compiled, which they are unless turned off.
pub(super) fn ray_tracing_on(app: &App) -> bool {
    behavior(app, "shaderRayTracing") != Value::Bool(false)
}

// ------------ Queue State ------------
// The queue as the page reads it, the same JSON in the overview and the "shader-queue" event, sent only on change, with
// estimates from each game's speed and remaining work; a compile stalled for a minute has none.
impl ShaderService {
    // Returns the queue as the page reads it, under the current conditions.
    pub(super) fn queue_json(&self) -> Value {
        self.queue_json_with(&self.conditions())
    }

    // Builds the queue state with each item's time left and cache size under these conditions.
    fn queue_json_with(&self, conditions: &Conditions) -> Value {
        let gpu = self.gpu();
        let (queue, running, suspended) = {
            let inner = self.inner.lock();
            (
                inner.queue.clone(),
                inner.active.as_ref().map(|a| (a.game_id.clone(), a.progress.clone(), a.expected, a.stalled_secs())),
                inner.active.as_ref().and_then(|a| Some((a.game_id.clone(), a.suspended.wait()?))),
            )
        };
        let (speeds, started, card_missing) = (self.speeds(), queue.started(), self.gpu_missing());
        let blocked = |id: &str| self.blocked(id, queue.get(id).map(|item| item.kind), card_missing);
        let suspended = suspended.as_ref().map(|(id, wait)| (id.as_str(), *wait));
        queue.state_json(conditions, suspended, blocked, |item| {
            let dir = game_dir(&self.app, &item.game_id);
            let state = load_state(&dir);
            let live = running
                .as_ref()
                .filter(|(id, p, ..)| item.running && *id == item.game_id && p.phase != Phase::Scanning)
                .map(|(_, p, expected, stalled)| (p, *expected, stalled.is_some()));
            let counts = gpu.as_ref().map(|gpu| (gpu, self.counts_for(&item.game_id, &dir, &state, gpu)));
            let pending = counts.as_ref().map_or(0, |(_, counts)| counts.pending);
            let api = api_for(&self.app, &item.game_id, game_profiles::profile(&item.game_id), &state);
            let estimate = match (live, item.kind) {
                (_, Kind::Scan) | (Some((_, _, true)), _) => None,
                (Some((p, expected, _)), _) => Some(p.left_secs(expected)),
                (None, _) if item.careful => careful_secs(&dir, &state, counts.as_ref().map_or(0, |(_, c)| c.items)),
                (None, _) => {
                    let threads = threads_for(&self.app, item.source == Source::Background && !started);
                    secs_for(pending, gpu.as_ref().and_then(|gpu| rate_for(&state, &api, gpu, &speeds, threads)))
                }
            };
            let left = live.filter(|(p, ..)| p.phase == Phase::Compiling).map(|(p, ..)| p.total.saturating_sub(p.done));
            let cache = match &counts {
                Some((gpu, counts)) => CacheSize {
                    capped: cache::evicts(gpu.caps(), gpu.vendor, &api),
                    ..cache_size(&item.game_id, &dir, &state, gpu, counts, left)
                },
                None => CacheSize { bytes: state.cache_bytes, ..CacheSize::default() },
            };
            (estimate, cache)
        })
    }

    // Sends the queue state to the page from a background thread.
    pub(super) fn emit_queue(&self) {
        let app = self.app.clone();
        host::spawn_blocking(move || {
            if let Some(state) = app.try_backend() {
                state.shaders.send_queue();
            }
        });
    }

    // Sends the queue state under these conditions from a background thread.
    pub(super) fn emit_queue_with(&self, conditions: Conditions) {
        let app = self.app.clone();
        host::spawn_blocking(move || {
            if let Some(state) = app.try_backend() {
                state.shaders.send_queue_with(Some(conditions));
            }
        });
    }

    // Sends the queue state to the page now, if it changed.
    pub(super) fn send_queue(&self) {
        self.send_queue_with(None);
    }

    // Sends the queue state event only when it differs from the last one sent.
    fn send_queue_with(&self, conditions: Option<Conditions>) {
        let _turn = self.emit_turn.lock();
        let json = match conditions {
            Some(conditions) => self.queue_json_with(&conditions),
            None => self.queue_json(),
        };
        let text = json.to_string();
        {
            let mut inner = self.inner.lock();
            if inner.last_queue == text {
                return;
            }
            inner.last_queue = text;
        }
        let _ = self.app.emit(QUEUE_EVENT, json);
    }
}

// ------------ Overview ------------
// The overview the Shaders page reads, with each game's status, recording size and last compile.

// Returns the game id argument when it names a known shader game.
pub(in crate::backend::shaders) fn shader_game_arg(args: &[Value], index: usize) -> Option<&str> {
    arg_str(args, index).filter(|id| game_profiles::shader_game_ids().any(|known| known == *id))
}

// Tells whether the caller asked for fresh cache figures instead of the remembered ones.
fn wants_fresh(args: &[Value]) -> bool {
    match args.first() {
        Some(Value::Bool(fresh)) => *fresh,
        Some(Value::Object(options)) => options.get("fresh") == Some(&Value::Bool(true)),
        _ => false,
    }
}

// Returns the Shaders page overview: card, cache, threads, memory, queue, cloud and every game.
pub async fn overview(app: &App, args: &[Value]) -> Result<Value, String> {
    let ram = ram_gb();
    if wants_fresh(args) {
        gpu::forget_cache_limit();
        cache::forget_cache_used();
    }
    let handle = app.clone();
    let (gpu, limit, (free, missing), games, used, queue, cleanup) = host::spawn_blocking(move || {
        let service = handle.backend().shaders.clone();
        let gpu = service.gpu();
        let vendor = gpu.as_ref().map(|g| g.vendor);
        let caps = gpu.as_ref().map(Gpu::caps);
        let limit = caps.filter(|c| c.cache_limit_settable).and_then(|_| gpu::cache_limit());
        let dir = vendor.and_then(cache::cache_dir);
        let missing = vendor.and_then(cache::missing_link).map(|dir| dir.display().to_string());
        let free = dir
            .as_deref()
            .filter(|_| missing.is_none())
            .and_then(|dir| crate::backend::system::fs_util::existing_probe_dir(dir))
            .and_then(|probe| crate::backend::system::fs_util::disk_free_total(&probe).ok())
            .map(|(free, _)| free);
        let speeds = service.speeds();
        let games: Vec<Value> = game_profiles::shader_game_ids()
            .filter(|id| service.installed(id))
            .map(|id| game_status(&handle, id, &speeds))
            .collect();
        let used = vendor.map(cache::cache_used).unwrap_or(0);
        let fixed = caps.and_then(|c| c.fixed_cap_bytes).zip(vendor.map(cache::cap_used));
        let cleanup = super::d3dscache::cleanup();
        (gpu, limit, (free, missing), games, (used, fixed), service.queue_json(), cleanup)
    })
    .await
    .map_err(|e| e.to_string())?;
    let (used, fixed) = used;
    let can_change = gpu.as_ref().is_some_and(|g| g.caps().cache_limit_settable);
    Ok(ok_with(json!({
        "gpu": gpu.as_ref().map(|g| json!({ "vendor": g.vendor.as_str(), "name": g.name, "driverVersion": g.driver_version })),
        "cache": {
            "usedBytes": used,
            "freeBytes": free,
            "linkMissing": missing,
            "limit": limit.map(|l| json!({ "raw": l.raw, "isDefault": l.is_default, "bytes": l.bytes(), "off": l.off() })),
            "canChange": can_change,
            "fixedCapBytes": fixed.map(|(cap, _)| cap),
            "capUsedBytes": fixed.map(|(_, used)| used),
            "gameCapBytes": gpu.as_ref().and_then(|g| g.caps().game_cap_bytes),
        },
        "cleanup": json!({ "present": cleanup.present, "kept": cleanup.kept, "clears": cleanup.clears }),
        "threads": {
            "auto": auto_threads(false),
            "max": logical_cpus(),
            "background": { "auto": auto_threads(true) },
        },
        "memory": { "auto": auto_memory_gb(ram), "max": max_memory_gb(ram), "ramGb": ram.round() },
        "queue": queue,
        "cloud": super::cloud::status(),
        "games": games,
    })))
}

// Returns a file's size in a game's shader folder, or zero when missing.
fn file_bytes(dir: &Path, name: &str) -> u64 {
    std::fs::metadata(dir.join(name)).map_or(0, |m| m.len())
}

// Returns the size of the game's recording together with the one set aside.
pub(in crate::backend::shaders) fn recording_bytes(dir: &Path) -> u64 {
    file_bytes(dir, RECORDING_FILE) + file_bytes(dir, RECORDING_ASIDE_FILE)
}

// Builds one game's row for the Shaders page, with its support, counts, sizes, recording and job.
fn game_status(app: &App, game_id: &str, speeds: &[Speed]) -> Value {
    let service = app.backend().shaders.clone();
    let shaders = game_profiles::shader_profile(game_profiles::profile(game_id));
    let judged = service.judge(game_id);
    let wants = judged.wants_compile();
    let Judged { support, gpu, cache, counts, status, plan_stale } = judged;
    let Support { api, dir, state, recorded: has_recording, verdict, .. } = support;
    let reason = verdict.err();
    let (items, pending) = (counts.items, counts.pending);
    let sized = |gpu: &Gpu| cache_size(game_id, &dir, &state, gpu, &counts, None);
    let windows = gpu.as_ref().and_then(|gpu| d3dscache::launched_bytes(app, game_id, &state, gpu));
    let driver = gpu.as_ref().and_then(|gpu| cache::on_disk_for(gpu.vendor, &state));
    let on_disk = disk_total(driver, windows);
    let size = gpu.as_ref().filter(|_| reason.is_none()).map(sized);
    let rate = gpu.as_ref().and_then(|gpu| rate_for(&state, &api, gpu, speeds, threads_for(app, false)));
    let block = recorder::record_block(app, game_id);
    let traversal_block = recorder::traversal_block(app, game_id);
    let recordable = block.is_none();
    let view = recordable.then(|| recorder::session_view(game_id)).flatten();
    let live = recorder::live_status(&dir, view.as_ref());
    let stays = app.backend().game.is_game_active_id(game_id) && recorder::left_in_game(&dir);
    let recorded = match live.get("total").and_then(Value::as_u64) {
        Some(count) => count as usize,
        None => Library::pack_shaders(&dir, RECORDING_FILE),
    };
    let compiled_once = state.last.is_some() || complete(&state, pending);
    let covered = if complete(&state, pending) { items.saturating_sub(pending) } else { items };
    let files = shaders.is_some_and(|s| s.files);
    let (enabled, use_shared) = (game_enabled(app, game_id), shared_on(app));
    json!({
        "gameId": game_id,
        "engine": shaders.map(|s| s.engine.as_str()),
        "lastCompileSecs": state.last_compile_secs,
        "cacheBytes": if windows.is_some() { on_disk } else { state.cache_bytes },
        "cacheOnDisk": on_disk,
        "windowsCacheBytes": windows,
        "cacheEstimate": size.and_then(|size| size.estimate),
        "cacheVerdict": cache.map(CacheLoss::code),
        "ownCache": game_path(app, game_id).is_some_and(|root| cache::own_cache(Path::new(&root))),
        "kept": gpu.as_ref().filter(|gpu| gpu.caps().keep_aside).map(|_| amd::kept_now(&dir)),
        "estimateSecs": secs_for(pending, rate),
        "supported": reason.is_none(),
        "reason": reason.map(Unsupported::code),
        "ready": reason.is_none() && enabled && wants,
        "planStale": plan_stale,
        "status": status.code(),
        "why": status.why(),
        "whyVars": status.why_vars(),
        "api": api,
        "enabled": enabled,
        "modsActive": crate::backend::mods::active_for(app, game_id, game_profiles::profile(game_id)),
        "rayTracingObjects": Library::ray_tracing_objects(&dir, use_shared),
        "shaders": state.shaders,
        "items": items,
        "pending": pending,
        "compiled": counts.compiled,
        "unsupported": counts.unsupported,
        "refused": counts.refused,
        "crashed": counts.crashed,
        "hung": state.last.map(|last| last.hung),
        "leftOut": state.left_out,
        "recordedOnly": state.recorded_only,
        "coveragePercent": reason.is_none().then(|| coverage_percent(counts.compiled, covered, state.left_out)).flatten(),
        "lastCompileMs": state.last_compile_ms,
        "lastCompile": compiled_once.then(|| last_compile(&state)),
        "job": service.job_json(game_id),
        "scan": state.scan.as_ref().map(|scan| json!({
            "filesWithShaders": scan.files_with_shaders,
            "files": scan.files,
            "unreadable": scan.unreadable,
            "blobs": scan.blobs,
        })),
        "coverage": coverage(files, scan_found(&state), has_recording, api == "dx11"),
        "recordable": recordable,
        "recordBlock": block,
        "recordEnabled": recordable && recorder::opted_in(app, game_id),
        "recordAgain": recordable && !recorder::opted_in(app, game_id) && recorder::asks_again(&dir),
        "recorded": recorded,
        "recorderMissed": recordable && state.recorder_missed,
        "traversalBlock": traversal_block,
        "traversalEnabled": traversal_block.is_none() && recorder::traversal_opted_in(app, game_id),
        "traversalRun": state.traversal,
        "recordingBytes": recording_bytes(&dir),
        "recordingAsideBytes": file_bytes(&dir, RECORDING_ASIDE_FILE),
        "sharedBytes": file_bytes(&dir, SHARED_FILE),
        "libraryBytes": file_bytes(&dir, LIBRARY_FILE),
        "shared": use_shared.then(|| Library::pack_shaders(&dir, SHARED_FILE)).unwrap_or(0),
        "sharedPipelines": use_shared.then(|| Library::shared_pipelines(&dir)).unwrap_or(0),
        "cloud": super::cloud::game_json(&dir),
        "recorder": live,
        "recorderStays": stays,
    })
}

// Builds the last compile's time, duration, driver, API, cache size and counts for the page.
fn last_compile(state: &GameState) -> Value {
    json!({
        "atMs": state.complete_ms.filter(|ms| *ms != COMPLETE_UNKNOWN).or(state.last_compile_ms),
        "secs": state.last_compile_secs,
        "driverVersion": Some(&state.driver_label).filter(|label| !label.is_empty()),
        "api": Some(&state.api).filter(|api| !api.is_empty()),
        "cacheBytes": state.cache_bytes,
        "counts": state.last,
    })
}

// ------------ Shader Freshness ------------
// Whether what Peebify saved for a game still matches the game and what its plan was made from: its fingerprint, plans
// made again without compiling, the background scan of a changed game, and Play skipping a compile it doesn't need.

const MANAGER_FILES: [&str; 4] = ["globalgamemanagers", "globalgamemanagers.assets", "data.unity3d", "mainData"];
const PRINT_HASH_BYTES: usize = 8;

// ------------ The Game's Fingerprint ------------
// The reader's version, installed version, exe and Unity manager sizes and times, and a hash over the shader files and
// their folders' times; with both versions known the version alone decides, and a reader change alone is an older read.

// Returns the size and time stamp of each shader file in the data folder, empty without one.
fn stat_files(data_dir: Option<&Path>, files: &[String]) -> Vec<(String, String)> {
    let Some(data_dir) = data_dir else {
        return Vec::new();
    };
    files.iter().map(|name| (name.clone(), file_stamp(&data_dir.join(name)))).collect()
}

// Builds the game's fingerprint from the reader and game versions, exe, manager files and shader files.
fn fingerprint_of(
    exe: &Path,
    data_dir: Option<&Path>,
    files: &[(String, String)],
    version: Option<&str>,
) -> String {
    let (managers, held) = match data_dir {
        Some(dir) => (managers_of(dir), files_hash(dir, files)),
        None => (String::new(), String::new()),
    };
    format!("r{READER_VERSION}|{}|{}|{managers}|{held}", version.unwrap_or_default(), file_stamp(exe))
}

// Lists the Unity manager files present with their stamps, as one text.
fn managers_of(data_dir: &Path) -> String {
    let present = MANAGER_FILES.iter().map(|name| (name, file_stamp(&data_dir.join(name))));
    let present: Vec<String> =
        present.filter(|(_, stamp)| !stamp.is_empty()).map(|(name, stamp)| format!("{name}={stamp}")).collect();
    present.join(",")
}

// Hashes the shader files' stamps and their folders' times into a short hex text.
fn files_hash(data_dir: &Path, files: &[(String, String)]) -> String {
    let mut folders = BTreeSet::from([""]);
    let mut text = String::new();
    for (name, stamp) in files {
        folders.insert(name.rsplit_once('/').map_or("", |(folder, _)| folder));
        text.push_str(&format!("{name}:{stamp}\n"));
    }
    for folder in folders {
        let path = if folder.is_empty() { data_dir.to_path_buf() } else { data_dir.join(folder) };
        let written = std::fs::metadata(&path).map(|m| mtime_ms(&m)).unwrap_or_default();
        text.push_str(&format!("{folder}/:{written}\n"));
    }
    hex::encode(&key_of(text.as_bytes())[..PRINT_HASH_BYTES])
}

// Returns the game version a fingerprint holds, or nothing when it has none.
fn print_version(print: &str) -> Option<&str> {
    let mut parts = print.split('|');
    parts.next().filter(|head| head.starts_with('r'))?;
    parts.next().filter(|version| !version.is_empty())
}

// Tells whether the game changed since its saved fingerprint, by version alone when both have one.
pub(super) fn game_changed(saved: &str, current: Option<&str>) -> bool {
    let Some(current) = current.filter(|_| !saved.is_empty()) else {
        return false;
    };
    match (print_version(saved), print_version(current)) {
        (Some(was), Some(now)) => was != now,
        _ => saved != current,
    }
}

// Tells whether two fingerprints differ only in the reader version, meaning an older reader read the game.
pub(super) fn read_by_older(was: &str, now: &str) -> bool {
    let (mut was, mut now) = (was.split('|'), now.split('|'));
    let readers = was.next().zip(now.next()).filter(|(a, b)| a.starts_with('r') && b.starts_with('r'));
    readers.is_some_and(|(a, b)| a != b) && was.take(3).eq(now.take(3))
}

pub(super) struct Print {
    exe: PathBuf,
    data_dir: Option<PathBuf>,
    files: Vec<String>,
    version: Option<String>,
    taken: String,
}

impl Print {
    // Takes the game's fingerprint before a scan reads its files.
    pub(super) fn before(exe: &Path, data_dir: Option<&Path>, files: Vec<String>, version: Option<String>) -> Print {
        let taken = fingerprint_of(exe, data_dir, &stat_files(data_dir, &files), version.as_deref());
        Print { exe: exe.to_path_buf(), data_dir: data_dir.map(Path::to_path_buf), files, version, taken }
    }

    // Returns the fingerprint with the files a scan found, or the earlier one when the game changed meanwhile.
    pub(super) fn settled(self, found: &[(String, String)]) -> String {
        let (data_dir, version) = (self.data_dir.as_deref(), self.version.as_deref());
        let again = fingerprint_of(&self.exe, data_dir, &stat_files(data_dir, &self.files), version);
        match again == self.taken {
            true => fingerprint_of(&self.exe, data_dir, found, version),
            false => self.taken,
        }
    }
}

impl ShaderService {
    // Returns the game's current fingerprint and its Unity data folder, or nothing when it isn't found.
    pub(super) async fn fingerprint(&self, game_id: &str) -> Option<(String, Option<PathBuf>)> {
        let (_, exe, _) = self.locate(game_id).await.ok()?;
        let (app, id) = (self.app.clone(), game_id.to_string());
        let printed = host::spawn_blocking(move || {
            let data_dir = unity::data_dir(&exe);
            let files = stat_files(data_dir.as_deref(), &load_state(&game_dir(&app, &id)).shader_files);
            (fingerprint_of(&exe, data_dir.as_deref(), &files, game_version(&app, &id).as_deref()), data_dir)
        });
        printed.await.ok()
    }
}

// ------------ Stale Plans ------------
// A plan is stale when its stamp differs from what it would be made from now (ray tracing choice included), plan.bin is
// gone with something to plan, a Unity game was never read, or a launch cut its learning short (made again once).
const CUT: &str = "|cut";

// Marks a plan stamp as cut short by a launch, so the plan is made again once.
pub(super) fn kept_stamp(stamp: String, cut: bool) -> String {
    if cut { format!("{stamp}{CUT}") } else { stamp }
}

// Tells whether the plan's stamp is out of date, or plan.bin is gone while there is something to plan.
fn stamp_stale(dir: &Path, state: &GameState, api: &str, vendor: Vendor, ray_tracing: bool) -> bool {
    let saved = [LIBRARY_FILE, RECORDING_FILE, SHARED_FILE].iter().any(|name| dir.join(name).exists());
    state.plan_stamp != stamp_now(dir, api, vendor, ray_tracing) || (saved && !dir.join(PLAN_FILE).exists())
}

// Tells whether the game's plan is stale, or a Unity game was never read.
pub(super) fn plan_stale(support: &Support, vendor: Vendor, engine: Option<Engine>) -> bool {
    let Support { dir, state, api, ray_tracing, .. } = support;
    let unread = engine == Some(Engine::Unity) && state.scan.is_none() && !dir.join(INDEX_FILE).exists();
    unread || stamp_stale(dir, state, api, vendor, *ray_tracing)
}

// ------------ Making The Plan Again ------------
// A stale plan is made again without compiling after sessions, shared arrivals, settings changes, Clear and at start,
// from Peebify's own files, giving way to any launch or running game.

// Tells whether the pending count grew from a known earlier count.
fn grew(before: Option<usize>, after: usize) -> bool {
    before.is_some_and(|before| after > before)
}

impl ShaderService {
    // Returns the game's support and GPU when its plan is stale and wasn't already failed for this stamp.
    fn stale_inputs(&self, game_id: &str) -> Option<(Support, Gpu)> {
        if !precompile_on(&self.app) || !game_enabled(&self.app, game_id) {
            return None;
        }
        let support = self.support_of(game_id);
        let gpu = self.gpu().filter(|_| support.verdict.is_ok())?;
        let stale = stamp_stale(&support.dir, &support.state, &support.api, gpu.vendor, support.ray_tracing);
        let failed = !support.state.replan_failed.is_empty()
            && support.state.replan_failed == stamp_now(&support.dir, &support.api, gpu.vendor, support.ray_tracing);
        (stale && !failed).then_some((support, gpu))
    }

    // Tells whether a plan may be made now, with no launch, waiting question or running game.
    fn may_plan(&self) -> bool {
        let inner = self.inner.lock();
        let free = inner.launching.is_empty() && !inner.queue.wants_person();
        drop(inner);
        free && !self.app.backend().game.is_any_game_active()
    }

    // Makes a stale plan again without compiling and tells whether it found more to compile.
    async fn refresh_plan(self: &Arc<Self>, game_id: &str) -> bool {
        if self.stale_inputs(game_id).is_none() {
            return false;
        }
        let _job = self.job.lock().await;
        let Some((support, gpu)) = self.stale_inputs(game_id).filter(|_| self.may_plan()) else {
            return false;
        };
        let profile = game_profiles::shader_profile(game_profiles::profile(game_id));
        let from_files = profile.is_some_and(|shaders| has_file_reader(shaders.engine));
        let identity = target_now(game_id, &support.state, &gpu, &support.api);
        let (id, dir, api) = (game_id.to_string(), support.dir, support.api);
        let (vendor, traced) = (gpu.vendor, support.ray_tracing);
        let (api_now, vendor_now, traced_now) = (api.clone(), vendor, traced);
        let made = self.blocking(move |service| {
            let before = dir.join(PLAN_FILE).exists().then(|| service.judge(&id).counts.pending);
            let made = at_background_priority(true, || {
                let to = PlanTarget { dir: &dir, api: &api, identity: &identity, vendor, ray_tracing: traced };
                plan::replan(&to, from_files, shared_on(&service.app), &|| service.may_plan())
            })?;
            let grown = matches!(made, Replan::Made(..)) && grew(before, service.judge(&id).counts.pending);
            Ok::<_, String>((made, grown))
        });
        match made.await.unwrap_or_else(|| Err("the plan's task ended early".into())) {
            Ok((Replan::Made(items, left_out), grown)) => {
                log::info!(
                    "shaders: {game_id}: its plan was made again from what Peebify saved, {items} items ({})",
                    left_out.describe()
                );
                grown
            }
            Ok((Replan::Later, _)) => {
                log::info!("shaders: a game runs or is starting, so {game_id}'s plan is made again later");
                false
            }
            Ok((Replan::Unread, _)) => {
                log::debug!("shaders: {game_id}'s plan waits for its files to be read again");
                false
            }
            Err(e) => {
                log::warn!("shaders: {game_id}'s plan couldn't be made again, so it isn't tried again until it changes: {e}");
                let dir = game_dir(&self.app, game_id);
                let stamp = stamp_now(&dir, &api_now, vendor_now, traced_now);
                let _ = update_state(&dir, |state| state.replan_failed = stamp);
                false
            }
        }
    }

    // Makes every shader game's stale plan again, queueing a compile where it found more.
    async fn refresh_all(self: &Arc<Self>) {
        for id in game_profiles::shader_game_ids() {
            if self.refresh_plan(id).await {
                self.background_trigger(id, Trigger::Startup).await;
            }
        }
    }

    // Starts making every stale plan again in the background.
    pub(super) fn refresh_stale(&self) {
        let app = self.app.clone();
        host::spawn(async move { service(&app).refresh_all().await });
    }

    // Folds, notes the run and makes the plan again after the game closes, then queues what it found.
    pub(super) fn after_session(&self, game_id: &str, recorded: bool) {
        let (app, id) = (self.app.clone(), game_id.to_string());
        host::spawn(async move {
            if recorded {
                tokio::time::sleep(RECORD_SETTLE).await;
            }
            let service = service(&app);
            d3dscache::note_played(&game_dir(&app, &id));
            service.fold(&id, When::Exit).await;
            let shaders = game_profiles::shader_profile(game_profiles::profile(&id));
            if shaders.is_some_and(|shaders| shaders.engine == Engine::Unity) {
                let _job = service.job.lock().await;
                service.note_last_run(&id).await;
            }
            let grew = service.refresh_plan(&id).await;
            match recorded {
                true => {
                    service.background_trigger(&id, Trigger::Recorded).await;
                }
                false if grew => {
                    service.background_trigger(&id, Trigger::Startup).await;
                }
                false => {}
            }
            service.refresh_all().await;
        });
    }

    // Makes the plan again after shared shaders arrived, then queues the game for them.
    pub(super) fn after_shared(&self, game_id: &str) {
        let (app, id) = (self.app.clone(), game_id.to_string());
        host::spawn(async move {
            let service = service(&app);
            service.refresh_plan(&id).await;
            service.background_trigger(&id, Trigger::Shared).await;
        });
    }

    // Rechecks each game's plan, compile and scan in the background after a settings change.
    pub(super) fn recheck(&self, ids: Vec<String>) {
        for id in ids {
            let app = self.app.clone();
            host::spawn(async move {
                let service = service(&app);
                service.refresh_plan(&id).await;
                service.background_trigger(&id, Trigger::Startup).await;
                service.scan_trigger(&id).await;
            });
        }
    }
}

// ------------ Nothing To Compile Before A Launch ------------
// Play skips the compile when nothing changed: same stamp and fingerprint, files noted as they are, nothing pending,
// and either a last plan that found nothing or the same target compiled whole with no lost cache or items left behind.
#[derive(Clone)]
struct Now {
    target: String,
    stamp: String,
    print: String,
    files_noted: bool,
    kept: bool,
    pending: usize,
}

// Tells whether nothing changed since the last plan or whole compile, so Play may skip compiling.
fn unchanged(state: &GameState, warmed: Option<&str>, now: &Now, caps: Caps) -> bool {
    let compiled = || {
        let same = warmed.is_some_and(|identity| same_target(identity, &now.target, caps));
        same && now.kept && complete(state, now.pending)
    };
    state.plan_stamp == now.stamp
        && state.print == now.print
        && now.files_noted
        && now.pending == 0
        && (state.nothing_found || compiled())
}

impl ShaderService {
    // Tells whether the game can launch without a compile, with plan, files, cache and target all unchanged.
    pub(super) async fn launch_unchanged(&self, game_id: &str) -> bool {
        let Support { api, dir, state, verdict, ray_tracing, .. } = self.support_of(game_id);
        let Some(gpu) = self.gpu_now().filter(|_| verdict.is_ok()) else {
            return false;
        };
        let Some((print, data_dir)) = self.fingerprint(game_id).await else {
            return false;
        };
        let profile = game_profiles::shader_profile(game_profiles::profile(game_id));
        let reads = profile.is_some_and(|shaders| has_file_reader(shaders.engine));
        let loss = cache::cache_loss_async(game_id, &dir, &state, &gpu).await;
        let cache_kept = !loss.is_some_and(cache::CacheLoss::lost);
        let exited = !self.inner.lock().exit_growth.contains_key(game_id);
        let id = game_id.to_string();
        let checked = host::spawn_blocking(move || {
            let (target, caps) = (target_now(&id, &state, &gpu, &api), gpu.caps());
            let warmed = load_warmed(&dir.join(WARMED_FILE), &state).map(|file| file.identity);
            let left = warm::leftover_created(&dir, |owner| same_target(owner, &target, caps));
            let now = Now {
                stamp: stamp_now(&dir, &api, gpu.vendor, ray_tracing),
                print,
                files_noted: !reads || data_dir.as_deref().is_none_or(|data| Library::index_matches(&dir, data)),
                kept: cache_kept && exited && left.is_empty(),
                pending: key_counts(&dir, &state, &target, caps, false).pending,
                target,
            };
            unchanged(&state, warmed.as_deref(), &now, caps)
        });
        checked.await.unwrap_or(false)
    }
}

// ------------ Auto Scan ------------
// A Unity game is scanned in the background before its first plan and whenever its fingerprint changes.
// A scan that finds or adds shaders is then compiled, offered or left as the after-update setting says.

// Tells whether a game gets scanned on its own, a DX11 game with a file reader on a GPU that allows it.
fn wants_auto_scan(master: bool, shaders: Option<ShaderProfile>, api: &str, caps: Option<Caps>) -> bool {
    master
        && shaders.is_some_and(|s| has_file_reader(s.engine))
        && api == "dx11"
        && caps.is_some_and(|caps| caps.auto_scan)
}

// Returns what a scan that found shaders should trigger, a first start or an update that added some.
pub(super) fn after_scan(outcome: &Outcome, before: (bool, usize), now: (bool, usize)) -> Option<Trigger> {
    if !matches!(outcome, Outcome::Scanned(_)) || !now.0 {
        return None;
    }
    match before.0 {
        false => Some(Trigger::Startup),
        true => (now.1 > before.1).then_some(Trigger::Updated(true)),
    }
}

impl ShaderService {
    // Returns whether a scan job's game had shaders found and how many are pending, for scan jobs only.
    pub(super) async fn scan_view(self: &Arc<Self>, game_id: &str, kind: Kind) -> Option<(bool, usize)> {
        if kind != Kind::Scan {
            return None;
        }
        let id = game_id.to_string();
        let view = move |service: &ShaderService| {
            (scan_found(&load_state(&game_dir(&service.app, &id))), service.judge(&id).counts.pending)
        };
        self.blocking(view).await
    }

    // Queues a background scan when the game wants one and its fingerprint shows it needs it.
    pub(super) async fn scan_trigger(&self, game_id: &str) {
        let profile = game_profiles::profile(game_id);
        let wanted = wants_auto_scan(
            precompile_on(&self.app),
            game_profiles::shader_profile(profile),
            &profile_api(&self.app, game_id, profile),
            self.gpu().map(|g| g.caps()),
        );
        if !wanted
            || !game_enabled(&self.app, game_id)
            || !self.installed(game_id)
            || self.inner.lock().queue.get(game_id).is_some()
        {
            return;
        }
        let state = load_state(&game_dir(&self.app, game_id));
        let Some((print, Some(_))) = self.fingerprint(game_id).await else {
            return;
        };
        if needs_scan(&state, &print) {
            self.add_item(game_id, Source::Background, Kind::Scan);
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;

    use crate::backend::shaders::cache::CacheLoss;
    use crate::backend::shaders::gpu::{self, Gpu, Vendor};
    use crate::backend::shaders::library::RECORDING_FILE;

    use super::{ScanRecord, *};

    // ------------ Shader Status Tests ------------
    // Which games each card can pre-compile and why not, scans and coverage, saved state from older builds, the last
    // compile, the settings, and what the Shaders page's overview and queue read.

    fn unity(files: bool) -> Option<ShaderProfile<'static>> {
        Some(ShaderProfile {
            engine: Engine::Unity,
            api: None,
            admin: false,
            files,
            cache_bytes_per_item: None,
            log: None,
            recorder: true,
        })
    }

    fn on(vendor: Vendor) -> Option<(Vendor, Caps)> {
        Some((vendor, gpu::caps(vendor)))
    }

    #[test]
    fn support_needs_a_profile_key_dx11_nvidia_or_amd_and_shaders_from_files_or_a_recording() {
        let files = unity(true);
        assert_eq!(check_support(files, "dx11", on(Vendor::Nvidia), false, false), Ok(()));
        assert_eq!(check_support(files, "dx12", on(Vendor::Nvidia), false, false), Err(Unsupported::NeedsRecording));
        assert_eq!(check_support(files, "dx12", on(Vendor::Nvidia), true, false), Ok(()));
        assert_eq!(check_support(files, "dx11", on(Vendor::Amd), false, false), Ok(()));
        assert_eq!(check_support(files, "dx11", on(Vendor::Other), false, false), Err(Unsupported::Gpu));
        assert_eq!(check_support(files, "dx11", None, false, false), Err(Unsupported::Gpu));
        let hidden = unity(false);
        assert_eq!(check_support(hidden, "dx11", on(Vendor::Nvidia), false, false), Err(Unsupported::NeedsRecording));
        assert_eq!(check_support(hidden, "dx11", on(Vendor::Nvidia), true, false), Ok(()));
        assert_eq!(check_support(hidden, "dx12", on(Vendor::Amd), true, false), Ok(()));
        assert_eq!(check_support(None, "dx11", on(Vendor::Nvidia), true, false), Err(Unsupported::Game));
    }

    #[test]
    fn amd_compiles_directx_11_from_files_and_any_game_from_recorded_or_shared_pipelines() {
        let (files, hidden) = (unity(true), unity(false));
        let amd = on(Vendor::Amd);
        assert_eq!(check_support(files, "dx11", amd, false, false), Ok(()), "DirectX 11 from its files");
        assert_eq!(check_support(hidden, "dx11", amd, false, true), Ok(()), "or from what a scan found");
        assert_eq!(
            check_support(files, "dx12", amd, true, false),
            Ok(()),
            "DirectX 12 with recorded or shared pipelines"
        );
        assert_eq!(check_support(files, "dx12", amd, false, false), Err(Unsupported::NeedsRecording));
        assert_eq!(check_support(hidden, "dx11", amd, false, false), Err(Unsupported::NeedsRecording));
        assert_eq!(check_support(files, "dx11", on(Vendor::Other), true, true), Err(Unsupported::Gpu));
        assert_eq!(check_support(files, "vulkan", amd, true, true), Err(Unsupported::Gpu), "Vulkan is NVIDIA's alone");
        assert_eq!(check_support(files, "dx11", on(Vendor::Nvidia), false, false), Ok(()), "NVIDIA as before");
        assert_eq!(check_support(files, "dx12", on(Vendor::Nvidia), false, false), Err(Unsupported::NeedsRecording));
    }

    #[test]
    fn intel_compiles_like_nvidia_and_any_other_unknown_card_is_just_unsupported() {
        let (files, hidden) = (unity(true), unity(false));
        let intel = on(Vendor::Intel);
        assert_eq!(check_support(files, "dx11", intel, false, false), Ok(()), "DirectX 11 from its files");
        assert_eq!(check_support(hidden, "dx11", intel, false, true), Ok(()), "or from what a scan found");
        assert_eq!(
            check_support(hidden, "dx12", intel, true, false),
            Ok(()),
            "DirectX 12 with recorded or shared pipelines"
        );
        assert_eq!(check_support(files, "dx12", intel, false, false), Err(Unsupported::NeedsRecording));
        assert_eq!(check_support(hidden, "dx11", intel, false, false), Err(Unsupported::NeedsRecording));
        assert_eq!(check_support(None, "dx11", intel, true, true), Err(Unsupported::Game), "no shaders key first");
        assert_eq!(check_support(files, "dx11", on(Vendor::Other), true, true), Err(Unsupported::Gpu));
        assert_eq!(check_support(files, "dx11", None, true, true), Err(Unsupported::Gpu));
        assert_eq!(Unsupported::Gpu.code(), "gpu");
    }

    #[test]
    fn what_a_card_compiles_comes_from_its_capabilities() {
        let files = unity(true);
        let no_files = Some((Vendor::Nvidia, Caps { compile_files_dx11: false, ..gpu::caps(Vendor::Nvidia) }));
        assert_eq!(check_support(files, "dx11", no_files, false, true), Err(Unsupported::NeedsRecording));
        assert_eq!(check_support(files, "dx11", no_files, true, false), Ok(()));
        let no_recordings = Some((Vendor::Nvidia, Caps { compile_recorded: false, ..gpu::caps(Vendor::Nvidia) }));
        assert_eq!(check_support(unity(false), "dx12", no_recordings, true, false), Err(Unsupported::NeedsRecording));
        assert_eq!(check_support(files, "dx11", no_recordings, false, false), Ok(()));
    }

    #[test]
    fn a_game_on_an_api_peebify_cannot_compile_is_named_for_its_api_before_the_gpu() {
        let files = unity(true);
        for vendor in [on(Vendor::Nvidia), on(Vendor::Amd), on(Vendor::Intel), on(Vendor::Other), None] {
            assert_eq!(check_support(files, "gl", vendor, true, true), Err(Unsupported::NotDirectX), "{vendor:?}");
        }
        assert_eq!(check_support(None, "vulkan", on(Vendor::Nvidia), false, false), Err(Unsupported::Game));
        assert_eq!(check_support(files, "vulkan", on(Vendor::Nvidia), true, true), Ok(()), "a Vulkan recording");
        assert_eq!(check_support(files, "vulkan", on(Vendor::Nvidia), false, true), Err(Unsupported::NeedsRecording));
        for vendor in [on(Vendor::Amd), on(Vendor::Intel), on(Vendor::Other), None] {
            assert_eq!(check_support(files, "vulkan", vendor, true, true), Err(Unsupported::Gpu), "{vendor:?}");
        }
        assert_eq!(check_support(files, "dx11", on(Vendor::Nvidia), false, false), Ok(()));
        assert_eq!(check_support(files, "dx12", on(Vendor::Nvidia), true, false), Ok(()));
        assert_eq!(Unsupported::NotDirectX.code(), "notDirectX");
        assert!(can_compile("dx11") && can_compile("dx12") && can_compile("vulkan"));
        assert!(!can_compile("gl") && !can_compile("") && !cache::is_directx("vulkan"));
    }

    #[test]
    fn a_scan_that_found_shaders_makes_a_directx_11_game_readable() {
        let hidden = unity(false);
        assert_eq!(check_support(hidden, "dx11", on(Vendor::Nvidia), false, true), Ok(()));
        assert_eq!(check_support(hidden, "dx12", on(Vendor::Nvidia), false, true), Err(Unsupported::NeedsRecording));
        assert_eq!(check_support(hidden, "dx11", on(Vendor::Amd), false, true), Ok(()));
        assert_eq!(check_support(hidden, "dx11", None, false, true), Err(Unsupported::Gpu));
    }

    #[test]
    fn a_supported_game_that_is_not_installed_reports_not_installed() {
        assert_eq!(support_verdict(Ok(()), true), Ok(()));
        assert_eq!(support_verdict(Ok(()), false), Err(Unsupported::NotInstalled));
        assert_eq!(support_verdict(Err(Unsupported::Gpu), false), Err(Unsupported::Gpu), "the reason comes first");
        assert_eq!(support_verdict(Err(Unsupported::NeedsRecording), true), Err(Unsupported::NeedsRecording));
    }

    #[test]
    fn the_routes_take_only_a_game_with_a_shaders_profile() {
        let plain = game_profiles::GAME_IDS
            .iter()
            .find(|id| game_profiles::profile(id).get("shaders").is_none())
            .expect("a game without a shaders key");
        assert_eq!(shader_game_arg(&[json!("bd2")], 0), Some("bd2"));
        assert_eq!(shader_game_arg(&[json!("not-a-game")], 0), None, "an unknown id doesn't fall back to another game");
        assert_eq!(shader_game_arg(&[json!(plain)], 0), None);
        assert_eq!(shader_game_arg(&[json!(5)], 0), None);
        assert_eq!(shader_game_arg(&[], 0), None);
    }

    #[test]
    fn only_a_scan_with_shaders_counts_and_a_changed_game_is_scanned_again() {
        let none = GameState::default();
        let empty = GameState {
            scan: Some(ScanRecord { fingerprint: "a".into(), ..ScanRecord::default() }),
            ..GameState::default()
        };
        let found = GameState {
            scan: Some(ScanRecord { blobs: 759, groups: 56, fingerprint: "a".into(), ..ScanRecord::default() }),
            ..GameState::default()
        };
        assert!(!scan_found(&none) && !scan_found(&empty) && scan_found(&found));
        let blobs_only =
            GameState { scan: Some(ScanRecord { blobs: 3, ..ScanRecord::default() }), ..GameState::default() };
        let groups_only =
            GameState { scan: Some(ScanRecord { groups: 2, ..ScanRecord::default() }), ..GameState::default() };
        assert!(scan_found(&blobs_only) && scan_found(&groups_only));
        assert!(needs_scan(&none, "a"), "never scanned");
        assert!(!needs_scan(&empty, "a"), "a scan with nothing readable is remembered");
        assert!(needs_scan(&empty, "b"), "the game's files changed");
        assert!(!needs_scan(&found, "a"));
    }

    #[test]
    fn coverage_says_where_a_games_shaders_come_from() {
        assert_eq!(coverage(true, false, false, true), "files");
        assert_eq!(coverage(true, true, true, true), "files");
        assert_eq!(coverage(false, true, true, true), "partial");
        assert_eq!(coverage(false, false, true, true), "recording");
        assert_eq!(coverage(false, false, false, true), "none");
        assert_eq!(coverage(true, true, false, false), "none", "files only help on DirectX 11");
        assert_eq!(coverage(true, true, true, false), "recording");
    }

    #[test]
    fn saved_state_from_before_the_scan_still_loads() {
        let old = r#"{"driver":"d","exe":"Game.exe","api":"dx11","shaders":3,"unreadable":4,"lastCompileMs":5}"#;
        let state: GameState = serde_json::from_str(old).unwrap();
        assert_eq!((state.shaders, state.last_compile_ms), (3, Some(5)));
        assert!(state.scan.is_none() && state.cache_bytes.is_none());
        let scan =
            ScanRecord { at_ms: 9, files: 4, files_with_shaders: 2, groups: 56, blobs: 759, ..ScanRecord::default() };
        let text = serde_json::to_string(&GameState {
            scan: Some(scan.clone()),
            cache_bytes: Some(7),
            ..GameState::default()
        })
        .unwrap();
        let back: GameState = serde_json::from_str(&text).unwrap();
        assert_eq!((back.scan, back.cache_bytes), (Some(scan), Some(7)));
        assert!(
            text.contains("\"filesWithShaders\":2") && text.contains("\"groups\":56") && text.contains("\"blobs\":759")
        );
        assert!(serde_json::to_value(GameState::default()).unwrap().get("unreadable").is_none());
        assert!(!state.recorded_only, "a state saved before plans had limits holds a whole plan");
        let recorded = serde_json::to_string(&GameState { recorded_only: true, ..GameState::default() }).unwrap();
        assert!(recorded.contains("\"recordedOnly\":true"));
        assert!(serde_json::from_str::<GameState>(&recorded).unwrap().recorded_only);
    }

    #[test]
    fn a_missed_attach_round_trips_an_older_state_has_none_and_clear_drops_it() {
        let old: GameState = serde_json::from_str(r#"{"driver":"d","print":"p"}"#).unwrap();
        assert!(!old.recorder_missed);
        let missed = GameState { recorder_missed: true, scan: Some(ScanRecord::default()), ..GameState::default() };
        let text = serde_json::to_string(&missed).unwrap();
        assert!(text.contains("\"recorderMissed\":true"));
        assert!(serde_json::from_str::<GameState>(&text).unwrap().recorder_missed);
        assert!(!cleared_state(missed).unwrap().recorder_missed);
    }

    #[test]
    fn a_traversal_run_round_trips_and_an_older_state_has_none() {
        let old: GameState = serde_json::from_str(r#"{"driver":"d","print":"p"}"#).unwrap();
        assert_eq!(old.traversal, None);
        let run = GameState { traversal: Some(TraversalRun { active: true, placed: 42 }), ..GameState::default() };
        let text = serde_json::to_string(&run).unwrap();
        assert!(text.contains(r#""traversal":{"active":true,"placed":42}"#), "{text}");
        assert_eq!(serde_json::from_str::<GameState>(&text).unwrap().traversal, run.traversal);
    }

    #[test]
    fn a_scan_saved_with_the_older_names_loads_its_groups_and_blobs() {
        let old = r#"{"driver":"d","scan":{"atMs":9,"files":10,"filesWithShaders":2,"unreadable":3,"shaders":56,"containers":759,"fingerprint":"a"}}"#;
        let state: GameState = serde_json::from_str(old).unwrap();
        let scan = state.scan.clone().unwrap();
        assert_eq!((scan.groups, scan.blobs, scan.files, scan.unreadable), (56, 759, 10, 3));
        assert!(scan_found(&state));
    }

    #[test]
    fn the_last_compile_says_when_how_long_on_which_driver_and_what_became_of_its_items() {
        let last = Counts { items: 100, created: 90, refused: 6, unbuilt: 3, crashed: 1, hung: 0 };
        let state = GameState {
            driver_label: "617.14".into(),
            api: "dx12".into(),
            last_compile_ms: Some(9),
            complete_ms: Some(8),
            last_compile_secs: Some(42.0),
            cache_bytes: Some(4096),
            last: Some(last),
            ..GameState::default()
        };
        let json = last_compile(&state);
        assert_eq!((json["atMs"].as_i64(), json["secs"].as_f64()), (Some(8), Some(42.0)));
        assert_eq!((json["driverVersion"].as_str(), json["api"].as_str()), (Some("617.14"), Some("dx12")));
        assert_eq!(
            json["counts"],
            json!({ "items": 100, "created": 90, "refused": 6, "unbuilt": 3, "crashed": 1, "hung": 0 })
        );
        let old = GameState { complete_ms: Some(COMPLETE_UNKNOWN), last: None, driver_label: String::new(), ..state };
        let json = last_compile(&old);
        assert_eq!(
            (json["atMs"].as_i64(), json["counts"].clone(), json["driverVersion"].clone()),
            (Some(9), Value::Null, Value::Null)
        );
    }

    #[test]
    fn sharing_needs_the_server_the_precompile_switch_and_its_own_setting() {
        let (on, off, unset) = (json!(true), json!(false), Value::Null);
        assert_eq!(share_flags_from(true, true, &on, &unset), (true, true), "a missing setting is on");
        assert_eq!(share_flags_from(false, true, &on, &on), (false, false), "the server turned sharing off");
        assert_eq!(share_flags_from(true, false, &on, &on), (false, false), "pre-compiling is off");
        assert_eq!(share_flags_from(true, true, &off, &on), (false, true));
        assert_eq!(
            share_flags_from(true, true, &json!("false"), &off),
            (true, false),
            "only a real false turns it off"
        );
    }

    #[test]
    fn clear_keeps_the_measured_speed_and_forgets_what_automatic_compiles_did() {
        let speed = Speed {
            rate: 450.0,
            workers: 30,
            api: "dx12".into(),
            vendor: "nvidia".into(),
            items: 9_000,
            driver: String::new(),
            noflush: false,
        };
        let auto = Auto { at_ms: Some(5), failed_key: Some("d|p|s".into()), ..Auto::default() };
        let state =
            GameState { speed: Some(speed.clone()), cold: Some(ColdRun::default()), auto, ..GameState::default() };
        let kept = cleared_state(state).unwrap();
        assert_eq!((kept.speed, kept.cold, kept.auto), (Some(speed), None, Auto::default()));
        let mut held =
            GameState { auto: Auto { held_key: Some("k".into()), ..Auto::default() }, ..GameState::default() };
        assert!(!forget_failure(&mut held, false) && held.auto.held_key.is_some(), "the same build keeps it");
        assert!(forget_failure(&mut held, true) && held.auto.held_key.is_none(), "an update asks again");
        let old: GameState = serde_json::from_str(r#"{"driver":"d","rate":12.5}"#).unwrap();
        assert_eq!((old.rate, old.speed.is_none(), old.auto.clone()), (Some(12.5), true, Auto::default()));
    }

    #[test]
    fn the_overview_refreshes_the_cache_limit_only_when_asked() {
        assert!(!wants_fresh(&[]));
        assert!(!wants_fresh(&[json!(false)]));
        assert!(wants_fresh(&[json!(true)]));
        assert!(wants_fresh(&[json!({ "fresh": true })]));
        assert!(!wants_fresh(&[json!({ "fresh": 1 })]));
    }

    fn gpu(driver: &str) -> Gpu {
        Gpu {
            vendor: Vendor::Nvidia,
            name: "GPU".into(),
            luid: 1,
            ids: (0x10de, 0x2b85, 0),
            memory: 0,
            driver_id: driver.into(),
            driver_version: "1.0.0.0".into(),
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-shader-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn keys(bytes: &[u8]) -> HashSet<Key> {
        bytes.iter().map(|b| [*b; 20]).collect()
    }

    fn legacy_bytes(keys: &HashSet<Key>) -> Vec<u8> {
        let mut sorted: Vec<&Key> = keys.iter().collect();
        sorted.sort();
        sorted.into_iter().flatten().copied().collect()
    }

    fn saved_for(driver: &str) -> GameState {
        GameState { driver: driver.into(), exe: "Game.exe".into(), api: "dx11".into(), ..GameState::default() }
    }

    #[test]
    fn a_new_driver_exe_name_or_api_is_a_different_owner_of_the_keys() {
        let id = target_identity("10de:2b85:0:1", "Game.exe", "dx11");
        assert_eq!(id, "10de:2b85:0:1|Game.exe|dx11");
        assert_ne!(id, target_identity("10de:2b85:0:1", "game.exe", "dx11"));
        assert_ne!(id, target_identity("10de:2b85:0:1", "Game.exe", "dx12"));
        assert_ne!(id, target_identity("10de:2b85:0:2", "Game.exe", "dx11"));
        let nvidia = gpu::caps(Vendor::Nvidia);
        assert!(same_target(&id, &target_identity("10de:2b85:0:1", "Game.exe", "dx11"), nvidia));
        assert!(!same_target(&id, &target_identity("10de:2b85:0:2", "Game.exe", "dx11"), nvidia));
        assert!(!same_target(&id, &target_identity("10de:2b85:0:1", "Game.exe", "dx12"), nvidia));
        assert!(!same_target("", &target_identity("10de:2b85:0:1", "Game.exe", "dx11"), nvidia));
    }

    #[test]
    fn a_compile_registered_under_another_ags_app_is_not_the_same_target() {
        let amd = gpu::caps(Vendor::Amd);
        let plain = target_identity("d", "Client-Win64-Shipping.exe", "dx12");
        let client = with_ags(plain.clone(), "Client");
        assert_eq!(client, "d|Client-Win64-Shipping.exe|dx12|ags=Client");
        assert_eq!(with_ags(plain.clone(), ""), plain, "a plain device adds nothing, so NVIDIA's owners stay the same");
        assert!(same_target(&client, &with_ags(plain.clone(), "Client"), amd));
        assert!(!same_target(&client, &plain, amd), "a compile that starts registering starts over");
        assert!(!same_target(&plain, &client, amd));
        assert!(!same_target(&client, &with_ags(plain.clone(), "Other"), amd));
        assert!(!same_target(&failed_identity(&client), &failed_identity(&plain), amd));
        let named = game_profiles::client_process_name(game_profiles::profile("wuwa"));
        let warmed = GameState { exe: named.into(), warmed_ags: "Client".into(), ..saved_for("d") };
        let now = target_now("wuwa", &warmed, &gpu("d"), "dx12");
        assert_eq!(now, with_ags(target_identity("d", named, "dx12"), "Client"), "what the last compile registered");
    }

    #[test]
    fn counting_uses_the_target_a_compile_would_run_under() {
        let named = game_profiles::client_process_name(game_profiles::profile("bd2"));
        let saved = GameState { exe: named.to_ascii_uppercase(), ..saved_for("d") };
        let upper = target_identity("d", &named.to_ascii_uppercase(), "dx11");
        assert_eq!(target_now("bd2", &saved, &gpu("d"), "dx11"), upper, "the saved exe name, as the file is named");
        assert_eq!(target_now("bd2", &saved, &gpu(""), "dx11"), upper, "a driver that can't be read is the saved one");
        let other = GameState { exe: "Other.exe".into(), ..saved_for("d") };
        assert_eq!(target_now("bd2", &other, &gpu("e"), "dx12"), target_identity("e", named, "dx12"));
    }

    #[test]
    fn nvidia_ignores_the_case_of_the_exe_name_and_a_case_sensitive_vendor_does_not() {
        let saved = target_identity("d", "Game.exe", "dx11");
        let nvidia = gpu::caps(Vendor::Nvidia);
        assert!(same_target(&saved, &target_identity("d", "game.exe", "dx11"), nvidia));
        assert!(!same_target(&saved, &target_identity("d", "game.exe", "dx11"), gpu::caps(Vendor::Amd)));
        assert!(same_target(&saved, &saved, gpu::caps(Vendor::Amd)));
        assert!(!same_target(&saved, &target_identity("e", "Game.exe", "dx11"), nvidia), "another driver");
        assert!(!same_target(&saved, &target_identity("d", "Game.exe", "dx12"), nvidia), "another API");
        let failed = failed_identity(&saved);
        assert!(same_target(&failed, &failed_identity(&target_identity("d", "GAME.EXE", "dx11")), nvidia));
        assert!(!same_target(&failed, &saved, nvidia), "the planner version is part of a failed file's owner");
        assert!(!same_target("", &saved, nvidia));
    }

    #[test]
    fn an_unread_driver_keeps_the_compiled_set_and_a_known_new_one_still_starts_it_over() {
        let dir = temp_dir("unknown-driver");
        let identity = target_identity("d", "Game.exe", "dx11");
        save_keys(&dir.join(PLAN_FILE), &identity, &keys(&[1, 2, 3])).unwrap();
        save_keys(&dir.join(WARMED_FILE), &identity, &keys(&[1, 2])).unwrap();
        let state = saved_for("d");
        assert_eq!(pending_count(&dir, &state, &gpu(""), "dx11"), (3, 1), "nothing is judged while it can't be read");
        assert_eq!(pending_count(&dir, &state, &gpu("e"), "dx11"), (3, 3));
        assert_eq!(pending_count(&dir, &state, &gpu(""), "dx12"), (3, 3), "the API still counts");
        assert_eq!(known_driver(&gpu(""), &state), "d", "a compile goes on under the saved driver");
        assert_eq!(known_driver(&gpu("e"), &state), "e");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn keys_round_trip_through_their_file_with_who_they_belong_to() {
        let dir = temp_dir("keys");
        let path = dir.join("keys.bin");
        let set = keys(&[1, 9, 3]);
        save_keys(&path, "d|Game.exe|dx11", &set).unwrap();
        let file = load_keys(&path, &GameState::default()).unwrap();
        assert_eq!(file, KeyFile { identity: "d|Game.exe|dx11".into(), keys: set, legacy: false });
        save_keys(&path, "", &HashSet::new()).unwrap();
        assert_eq!(load_keys(&path, &GameState::default()).map(|f| f.keys.len()), Some(0));
        assert!(load_keys(&dir.join("missing.bin"), &GameState::default()).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_truncated_foreign_or_odd_length_key_file_reads_as_nothing() {
        let good = encode_keys("d|Game.exe|dx11", &[&keys(&[1, 2, 3])]);
        assert!(decode_keys(&good).is_some());
        assert!(decode_keys(&good[..good.len() - 1]).is_none(), "truncated");
        assert!(decode_keys(&good[..good.len() - 20]).is_none(), "a whole key missing");
        assert!(decode_keys(&good[..10]).is_none(), "cut inside the header");
        let mut longer = good.clone();
        longer.extend([7u8; 20]);
        assert!(decode_keys(&longer).is_none(), "more keys than it counts");
        let mut foreign = good.clone();
        foreign[0] = b'X';
        assert!(decode_keys(&foreign).is_none(), "another magic");
        let mut newer = good.clone();
        newer[8] = 4;
        newer.extend([0u8; 4]);
        let read = decode_keys(&newer).map(|(_, found)| found);
        assert_eq!(read, Some(vec![keys(&[1, 2, 3])]), "a later format keeps the keys where this one put them");
        let mut first = good[..good.len() - 4].to_vec();
        first[8] = 1;
        assert_eq!(decode_keys(&first).map(|(_, found)| found), Some(vec![keys(&[1, 2, 3])]), "a version 1 file");
        first.extend([0u8; 4]);
        assert!(decode_keys(&first).is_none(), "version 1 had nothing after its keys");
        let mut older = good.clone();
        older[8] = 0;
        assert!(decode_keys(&older).is_none());
        let mut doubled = encode_keys("", &[&keys(&[1, 2])]);
        let at = doubled.len() - 4 - 20;
        doubled.copy_within(at - 20..at, at);
        assert!(decode_keys(&doubled).is_none(), "a key counted twice");
        let two = encode_keys("d", &[&keys(&[1]), &keys(&[2, 3])]);
        assert_eq!(decode_keys(&two).map(|(_, found)| found), Some(vec![keys(&[1]), keys(&[2, 3])]));
        assert!(decode_keys(&two[..two.len() - 20]).is_none(), "the second section cut short");
        let mut counted = two.clone();
        let more_at = counted.len() - 4 - 2 * 20 - 4;
        counted[more_at] = 2;
        assert!(decode_keys(&counted).is_none(), "a section it counts is missing");

        let dir = temp_dir("keys-bad");
        let state = saved_for("d");
        let path = dir.join("warmed.bin");
        for bytes in [good[..good.len() - 1].to_vec(), vec![5u8; 21], [[9u8; 20], [1u8; 20]].concat()] {
            std::fs::write(&path, &bytes).unwrap();
            assert!(load_keys(&path, &state).is_none(), "{} bytes", bytes.len());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_key_file_from_before_the_header_is_taken_on_only_under_a_saved_identity() {
        let dir = temp_dir("keys-legacy");
        let path = dir.join("warmed.bin");
        let set = keys(&[4, 2, 8]);
        std::fs::write(&path, legacy_bytes(&set)).unwrap();
        let state = saved_for("d");
        let adopted = load_keys(&path, &state).unwrap();
        let identity = target_identity("d", "Game.exe", "dx11");
        assert_eq!(adopted, KeyFile { identity, keys: set.clone(), legacy: true });
        assert!(load_keys(&path, &GameState::default()).is_none(), "nothing says whose keys they are");
        let other = saved_for("e");
        assert_ne!(load_keys(&path, &other).unwrap().identity, target_identity("d", "Game.exe", "dx11"));
        std::fs::write(&path, []).unwrap();
        assert_eq!(load_keys(&path, &state).map(|f| f.keys.len()), Some(0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_plan_written_by_a_scan_alone_still_counts_its_items() {
        let dir = temp_dir("plan-legacy");
        std::fs::write(dir.join(PLAN_FILE), legacy_bytes(&keys(&[1, 2, 3]))).unwrap();
        assert_eq!(pending_count(&dir, &GameState::default(), &gpu("d"), "dx11"), (3, 3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn counted(dir: &Path, state: &GameState, gpu: &Gpu, api: &str, lost: bool) -> KeyCounts {
        let target = target_identity(&known_driver(gpu, state), "Game.exe", api);
        verdict::key_counts(dir, state, &target, gpu.caps(), lost)
    }

    fn pending_count(dir: &Path, state: &GameState, gpu: &Gpu, api: &str) -> (usize, usize) {
        let counts = counted(dir, state, gpu, api, false);
        (counts.items, counts.pending)
    }

    #[test]
    fn refused_unbuildable_and_crashing_items_are_kept_apart_and_not_pending() {
        let dir = temp_dir("failed");
        let identity = target_identity("d", "Game.exe", "dx11");
        save_keys(&dir.join(PLAN_FILE), &identity, &keys(&[1, 2, 3, 4, 5, 6, 7])).unwrap();
        save_keys(&dir.join(WARMED_FILE), &identity, &keys(&[1])).unwrap();
        let (refused, unbuilt, unsupported) = (keys(&[2, 9]), keys(&[3]), keys(&[7]));
        let failed = FailedKeys { identity: failed_identity(&identity), refused, unbuilt, unsupported };
        save_failed(&dir.join(FAILED_FILE), &failed).unwrap();
        assert_eq!(load_failed(&dir.join(FAILED_FILE)), Some(failed.clone()));
        save_keys(&dir.join(CRASHED_FILE), &identity, &keys(&[4])).unwrap();
        let state = saved_for("d");
        let counts = counted(&dir, &state, &gpu("d"), "dx11", false);
        assert_eq!((counts.items, counts.pending, counts.refused, counts.crashed), (7, 2, Some(1), 1));
        assert_eq!((counts.compiled, counts.unbuilt, counts.unsupported), (1, 1, 1));
        let other = counted(&dir, &state, &gpu("e"), "dx11", false);
        assert_eq!((other.pending, other.refused, other.crashed), (7, None, 0), "a new driver tries them all again");

        let older = [&failed.refused, &failed.unbuilt];
        write_key_file(&dir.join(FAILED_FILE), &encode_keys(&failed.identity, &older)).unwrap();
        let read = load_failed(&dir.join(FAILED_FILE)).unwrap();
        assert!(read.unsupported.is_empty() && read.refused == failed.refused, "a failed.bin of an older build");
        let counts = counted(&dir, &state, &gpu("d"), "dx11", false);
        assert_eq!((counts.pending, counts.unsupported), (3, 0), "its unsupported items are tried again");

        let planner = FailedKeys { identity: format!("{identity}|{}", PLANNER_VERSION + 1), ..failed.clone() };
        save_failed(&dir.join(FAILED_FILE), &planner).unwrap();
        let counts = counted(&dir, &state, &gpu("d"), "dx11", false);
        assert_eq!((counts.pending, counts.refused), (5, None), "a new planner tries them again");
        save_keys(&dir.join(FAILED_FILE), &failed_identity(&identity), &keys(&[2])).unwrap();
        assert_eq!(load_failed(&dir.join(FAILED_FILE)), None, "a failed file needs both of its sections");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_lost_driver_cache_makes_every_item_pending_and_one_over_the_limit_nothing_extra() {
        let dir = temp_dir("cache-lost");
        let identity = target_identity("d", "Game.exe", "dx11");
        save_keys(&dir.join(PLAN_FILE), &identity, &keys(&[1, 2, 3, 4])).unwrap();
        save_keys(&dir.join(WARMED_FILE), &identity, &keys(&[1, 2, 3])).unwrap();
        save_keys(&dir.join(CRASHED_FILE), &identity, &keys(&[4])).unwrap();
        let state = saved_for("d");
        let verdicts = [(None, 0), (Some(CacheLoss::OverLimit), 0), (Some(CacheLoss::PartGone), 3)];
        for (verdict, pending) in verdicts.into_iter().chain([(Some(CacheLoss::Gone), 3)]) {
            let counts = counted(&dir, &state, &gpu("d"), "dx11", verdict.is_some_and(CacheLoss::lost));
            assert_eq!((counts.items, counts.pending), (4, pending), "{verdict:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_driver_cache_keys_outlive_clear_and_an_older_state_loads_without_them() {
        let old: GameState = serde_json::from_str(r#"{"driver":"d","exe":"Game.exe","cacheBytes":5}"#).unwrap();
        assert!(old.cache_keys.is_empty() && old.warmed_files.is_empty() && old.warmed_at_ms.is_none());
        let file =
            WarmedFile { name: "0f6da91d1a2b3c4d.nvph".into(), len: 4096, used: Some(9), created_ms: 3, id: None };
        let keys: BTreeSet<String> = ["1a2b3c4d".to_string()].into_iter().collect();
        let saved =
            GameState { cache_keys: keys.clone(), warmed_files: vec![file.clone()], warmed_at_ms: Some(4), ..old };
        let text = serde_json::to_string(&saved).unwrap();
        assert!(text.contains("\"cacheKeys\":[\"1a2b3c4d\"]") && text.contains("\"warmedAtMs\":4"));
        let back: GameState = serde_json::from_str(&text).unwrap();
        assert_eq!((back.cache_keys.clone(), back.warmed_files.clone()), (keys.clone(), vec![file]));
        let cleared = cleared_state(back).unwrap();
        assert_eq!((cleared.cache_keys, cleared.warmed_files, cleared.shaders), (keys, Vec::new(), 0));
        assert!(cleared.driver.is_empty() && cleared.scan.is_none() && cleared.warmed_at_ms.is_none());
    }

    #[test]
    fn a_corrupt_state_file_is_set_aside_and_the_compiled_set_survives_it() {
        let dir = temp_dir("state-bad");
        let identity = target_identity("d", "Game.exe", "dx11");
        save_keys(&dir.join(WARMED_FILE), &identity, &keys(&[1, 2])).unwrap();
        save_keys(&dir.join(PLAN_FILE), &identity, &keys(&[1, 2, 3])).unwrap();
        std::fs::write(dir.join(STATE_FILE), b"{\"driver\": \"d\", \"exe").unwrap();
        let state = load_state(&dir);
        assert!(state.driver.is_empty() && state.last_compile_ms.is_none());
        assert!(!dir.join(STATE_FILE).exists() && dir.join(BAD_STATE_FILE).exists());
        let warmed = load_keys(&dir.join(WARMED_FILE), &state).unwrap();
        assert_eq!((warmed.identity, warmed.keys.len()), (identity, 2));
        assert_eq!(pending_count(&dir, &state, &gpu("d"), "dx11"), (3, 1));
        assert_eq!(pending_count(&dir, &state, &gpu("e"), "dx11"), (3, 3), "a new driver has everything pending");
        assert_eq!(pending_count(&dir, &state, &gpu("d"), "dx12"), (3, 3));
        save_state(&dir, &GameState { driver: "d".into(), ..GameState::default() }).unwrap();
        assert_eq!(load_state(&dir).driver, "d");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_reads_the_saved_state_fresh_starts_from_nothing_without_one_and_says_when_it_cant_save() {
        let dir = temp_dir("state-update");
        let mut seen = None;
        let made = update_state(&dir, |state| {
            seen = Some((state.driver.clone(), state.complete_ms, state.scan.is_none()));
            state.exe = "Game.exe".into();
        });
        assert_eq!(
            seen,
            Some((String::new(), None, true)),
            "a missing file reads as a new state, as load_state reads it"
        );
        assert_eq!(made.map(|state| state.exe), Ok("Game.exe".to_string()));
        save_state(&dir, &GameState { driver: "d".into(), ..load_state(&dir) }).unwrap();
        let both = update_state(&dir, |state| state.api = "dx12".into()).unwrap();
        assert_eq!((both.driver.as_str(), both.exe.as_str(), both.api.as_str()), ("d", "Game.exe", "dx12"));
        assert_eq!(load_state(&dir).api, "dx12", "the update is saved");
        let blocked = dir.join("a file, not a folder");
        std::fs::write(&blocked, b"x").unwrap();
        assert!(
            update_state(&blocked, |state| state.exe = "Game.exe".into()).is_err(),
            "a save that fails is an error"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_never_saves_over_a_state_file_it_could_not_read() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
        let dir = temp_dir("state-locked");
        let path = dir.join(STATE_FILE);
        save_state(&dir, &GameState { launched_name: "Game.exe".into(), ..GameState::default() }).unwrap();
        let before = std::fs::read(&path).unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(FILE_SHARE_DELETE).open(&path).unwrap();
        let tried = update_state(&dir, |state| state.exe = "Game.exe".into());
        drop(held);
        assert!(tried.is_err(), "a file that is there but can't be read is an error, not a new state");
        assert_eq!(std::fs::read(&path).unwrap(), before, "and what is on disk stays as it was");
        assert_eq!(load_state(&dir).launched_name, "Game.exe");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            update_state(&dir, |state| state.exe = "Game.exe".into()).map(|state| state.exe),
            Ok("Game.exe".into())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_update_that_changes_nothing_writes_nothing() {
        let dir = temp_dir("state-same");
        let path = dir.join(STATE_FILE);
        update_state(&dir, |_| {}).unwrap();
        update_state(&dir, |state| *state = cleared_state(std::mem::take(state)).unwrap_or_default()).unwrap();
        assert!(!path.exists(), "nothing to keep on a missing file leaves no file");
        std::fs::write(&path, br#"{"driver":"d"}"#).unwrap();
        update_state(&dir, |state| state.driver = "d".into()).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), br#"{"driver":"d"}"#, "a state left as it was isn't written again");
        update_state(&dir, |state| state.exe = "Game.exe".into()).unwrap();
        assert_eq!(load_state(&dir).exe, "Game.exe", "a change is");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_compiled_set_leaves_everything_pending() {
        let dir = temp_dir("warmed-bad");
        let identity = target_identity("d", "Game.exe", "dx11");
        save_keys(&dir.join(PLAN_FILE), &identity, &keys(&[1, 2, 3])).unwrap();
        let warmed = encode_keys(&identity, &[&keys(&[1, 2])]);
        std::fs::write(dir.join(WARMED_FILE), &warmed[..warmed.len() - 7]).unwrap();
        let state = saved_for("d");
        assert_eq!(pending_count(&dir, &state, &gpu("d"), "dx11"), (3, 3));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refused_compile_is_kept_for_its_driver_and_build_until_the_game_changes() {
        let old: GameState = serde_json::from_str(r#"{"driver":"d","print":"p","lastCompileMs":5}"#).unwrap();
        assert_eq!((old.created, old.failed_at.as_deref()), (None, None));
        assert!(!last_failed(&old, "d"));
        let mark = Some(failure_mark("d", "p"));
        let saved = GameState { print: "p".into(), created: Some(7), failed_at: mark, ..GameState::default() };
        let mut state: GameState = serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        assert_eq!((state.created, state.failed_at.as_deref()), (Some(7), Some("d|p")));
        assert!(last_failed(&state, "d"));
        assert!(!last_failed(&state, "e"), "another driver may accept it");
        assert!(!forget_failure(&mut state, false));
        assert!(last_failed(&state, "d"), "the same build keeps it");
        assert!(forget_failure(&mut state, true), "an update changed the game");
        assert!(!last_failed(&state, "d") && !forget_failure(&mut state, true));
        let cleared = cleared_state(GameState { scan: Some(ScanRecord::default()), ..saved }).unwrap();
        assert_eq!((cleared.created, cleared.failed_at), (None, None));
    }

    #[test]
    fn a_compile_that_missed_the_cache_is_released_when_the_game_changes() {
        let missed = Some(Reach { compile_ms: 5, reached: false });
        let mut state = GameState { reach: missed, complete_ms: Some(5), ..GameState::default() };
        assert!(!forget_failure(&mut state, false) && unreached(&state), "the same build keeps it");
        assert!(forget_failure(&mut state, true) && !unreached(&state), "an update tries again");
        let reached = Some(Reach { compile_ms: 5, reached: true });
        let mut state = GameState { reach: reached, complete_ms: Some(5), ..GameState::default() };
        assert!(!forget_failure(&mut state, true) && state.reach.is_some(), "a reached cache stays known");
    }

    #[test]
    fn clearing_keeps_what_the_scan_found_and_drops_the_rest() {
        let scan = ScanRecord { blobs: 56, fingerprint: "a".into(), ..ScanRecord::default() };
        let state = GameState {
            driver: "d".into(),
            shaders: 40,
            last_compile_ms: Some(9),
            cache_bytes: Some(5),
            cache_partial: 2,
            print: "p".into(),
            plan_stamp: "s".into(),
            scan: Some(scan.clone()),
            shader_files: vec!["level0".into()],
            ..GameState::default()
        };
        let kept = cleared_state(state).unwrap();
        assert_eq!((kept.shaders, kept.scan), (40, Some(scan)));
        assert_eq!(kept.shader_files, vec!["level0".to_string()], "the scan's fingerprint is taken over them");
        assert!(kept.driver.is_empty() && kept.last_compile_ms.is_none() && kept.cache_bytes.is_none());
        assert_eq!((kept.cache_partial, kept.print.as_str(), kept.plan_stamp.as_str()), (0, "", ""));
        assert!(cleared_state(GameState { shaders: 4, ..GameState::default() }).is_none());
    }

    #[test]
    fn a_state_saved_before_plans_were_stamped_still_loads() {
        let old: GameState = serde_json::from_str(r#"{"driver":"d","print":"p","leftOut":3}"#).unwrap();
        assert_eq!((old.plan_stamp.as_str(), old.shader_files.len(), old.left_out), ("", 0, 3));
    }

    #[test]
    fn a_resumed_compile_adds_up_its_cache_growth_time_and_counts() {
        let leg =
            |created: usize, refused: usize| Counts { items: created + refused, created, refused, ..Counts::default() };
        let mut state = GameState::default();
        record_leg(&mut state, &leg(100, 0), 10.0, 400, false, false);
        record_leg(&mut state, &leg(0, 0), 3.0, 50, false, false);
        assert_eq!((state.cache_partial, state.cache_bytes, state.last_compile_secs), (400, None, None));
        assert_eq!(state.secs_partial, 10.0);
        record_leg(&mut state, &Counts { items: 50, crashed: 2, ..leg(48, 0) }, 4.0, 300, false, true);
        assert_eq!((state.cache_partial, state.secs_partial), (700, 10.0), "a crash adds growth but no time");
        assert_eq!(state.counts_partial, Counts { items: 150, created: 148, crashed: 2, ..Counts::default() });
        assert_eq!(state.last, None, "nothing complete yet");
        record_leg(&mut state, &leg(190, 10), 6.0, 100, true, false);
        assert_eq!((state.cache_bytes, state.cache_partial), (Some(800), 0));
        assert_eq!((state.last_compile_secs, state.secs_partial), (Some(16.0), 0.0));
        let whole = Counts { items: 350, created: 338, refused: 10, crashed: 2, ..Counts::default() };
        assert_eq!((state.last, state.counts_partial), (Some(whole), Counts::default()), "summed over its legs");
        record_leg(&mut state, &leg(5, 0), 1.0, 0, true, false);
        assert_eq!(state.cache_bytes, Some(800), "no growth measured keeps the old figure");
        assert_eq!(state.last, Some(leg(5, 0)), "each complete compile has counts of its own");
    }

    #[test]
    fn a_new_plan_between_legs_starts_the_compiles_figures_over() {
        let leg = |created: usize| Counts { items: created, created, ..Counts::default() };
        let mut kept = GameState { plan_stamp: "a".into(), ..GameState::default() };
        record_leg(&mut kept, &leg(100), 10.0, 400, false, false);
        let mut replanned = kept.clone();
        restamp(&mut kept, "a".into());
        restamp(&mut replanned, "b".into());
        assert_eq!((kept.secs_partial, kept.cache_partial, kept.counts_partial.items), (10.0, 400, 100));
        assert_eq!((replanned.secs_partial, replanned.cache_partial, replanned.counts_partial.items), (0.0, 0, 0));
        assert_eq!(replanned.plan_stamp, "b");
        record_leg(&mut replanned, &leg(50), 2.0, 100, true, false);
        let figures = (replanned.last_compile_secs, replanned.cache_bytes);
        assert_eq!(figures, (Some(2.0), Some(100)), "only the new plan's legs");
        assert_eq!(replanned.last, Some(leg(50)));
        let mut empty = GameState::default();
        record_leg(&mut empty, &leg(100), 10.0, 400, false, false);
        restamp(&mut empty, "a".into());
        assert_eq!(empty.counts_partial, Counts::default(), "a plan stamped for the first time starts them over too");
    }

    #[test]
    fn a_leg_that_completes_with_nothing_of_its_own_still_closes_the_compile() {
        let leg = |created: usize| Counts { items: created, created, ..Counts::default() };
        let mut state = GameState::default();
        record_leg(&mut state, &leg(100), 10.0, 400, false, false);
        record_leg(&mut state, &leg(0), 2.0, 0, true, false);
        assert_eq!((state.last_compile_secs, state.cache_bytes), (Some(12.0), Some(400)), "the compile's own figures");
        assert_eq!((state.secs_partial, state.cache_partial), (0.0, 0), "nothing carries over to the next compile");
        assert_eq!(state.last, Some(leg(100)));
        record_leg(&mut state, &leg(0), 1.0, 0, true, false);
        assert_eq!(
            (state.last_compile_secs, state.cache_bytes),
            (Some(12.0), Some(400)),
            "an empty compile measures nothing"
        );
        assert_eq!(state.last, Some(leg(0)));
    }

    #[test]
    fn the_counts_round_trip_and_older_state_makes_no_claim() {
        let old: GameState = serde_json::from_str(r#"{"driver":"d","created":4,"lastCompileMs":5}"#).unwrap();
        assert_eq!((old.last, old.counts_partial), (None, Counts::default()));
        let last = Counts { items: 9, created: 5, refused: 2, unbuilt: 1, crashed: 1, hung: 0 };
        let saved = GameState { last: Some(last), counts_partial: Counts { hung: 3, ..Counts::default() }, ..old };
        let text = serde_json::to_string(&saved).unwrap();
        assert!(text.contains("\"countsPartial\"") && text.contains("\"unbuilt\":1"));
        let back: GameState = serde_json::from_str(&text).unwrap();
        assert_eq!((back.last, back.counts_partial.hung), (Some(last), 3));
        assert_eq!(last.failed(), 4);
        let cleared = cleared_state(GameState { scan: Some(ScanRecord::default()), ..back }).unwrap();
        assert_eq!((cleared.last, cleared.counts_partial), (None, Counts::default()));
    }

    #[test]
    fn a_games_cache_comes_from_its_plan_or_before_one_from_its_recorded_pipelines() {
        use peebify_helpers::shaders::d3d12::ComputePso;
        use peebify_helpers::shaders::pack::{self, Record};
        let dir = temp_dir("estimate");
        let pso = |cs: u8| {
            Record::Compute12(ComputePso { root_signature: [9; 20], shader: [cs; 20], node_mask: 0, flags: 0 })
        };
        std::fs::write(
            dir.join(RECORDING_FILE),
            [pack::header(), pack::encode(&pso(1)), pack::encode(&pso(2))].concat(),
        )
        .unwrap();
        let none = KeyCounts::default();
        let wuwa = cache_size("wuwa", &dir, &GameState::default(), &gpu("d"), &none, None);
        assert_eq!(
            (wuwa.estimate, wuwa.growth),
            (Some(2 * 46_700), Some(2 * 46_700)),
            "the recorded pipelines, no plan yet"
        );
        let planned = KeyCounts { items: 10, pending: 4, ..none };
        let bd2 = cache_size("bd2", &dir, &GameState::default(), &gpu("d"), &planned, None);
        assert_eq!((bd2.estimate, bd2.growth), (Some(10 * 24_576), Some(4 * 24_576)), "the vendor's figure");
        let done =
            cache_size("bd2", &dir, &GameState::default(), &gpu("d"), &KeyCounts { pending: 0, ..planned }, None);
        assert_eq!(done.growth, Some(0), "a compiled game queued again adds nothing");
        let measured = GameState { bytes_per_item: Some(1_000), cache_bytes: Some(7), ..GameState::default() };
        let running = cache_size("wuwa", &dir, &measured, &gpu("d"), &planned, Some(1));
        let left = CacheSize { bytes: Some(7), estimate: Some(10_000), growth: Some(1_000), capped: false };
        assert_eq!(running, left, "measured, and left");
        let old: GameState = serde_json::from_str(r#"{"driver":"d","cacheBytes":5}"#).unwrap();
        assert_eq!(old.bytes_per_item, None, "an older state has no measured figure");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------ Shader Freshness Tests ------------

    fn temp_game(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("peebify-fresh-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data = dir.join("Game_Data");
        std::fs::create_dir_all(data.join("aa").join("StandaloneWindows64")).unwrap();
        std::fs::create_dir_all(data.join("Other")).unwrap();
        let exe = dir.join("Game.exe");
        std::fs::write(&exe, b"exe").unwrap();
        (dir, data, exe)
    }

    fn settle() {
        std::thread::sleep(Duration::from_millis(30));
    }

    fn print_now(exe: &Path, data: &Path, files: &[String]) -> String {
        fingerprint_of(exe, Some(data), &stat_files(Some(data), files), Some("2.6.0"))
    }

    #[test]
    fn the_fingerprint_follows_the_files_that_hold_shaders_and_nothing_else() {
        let (dir, data, exe) = temp_game("print");
        let bundle = "aa/StandaloneWindows64/shaders.bundle".to_string();
        std::fs::write(data.join(&bundle), [1u8; 40]).unwrap();
        std::fs::write(data.join("data.unity3d"), [1u8; 40]).unwrap();
        std::fs::write(data.join("Other").join("movie.usm"), [1u8; 40]).unwrap();
        let files = vec![bundle.clone()];
        let first = print_now(&exe, &data, &files);
        assert_eq!(first, print_now(&exe, &data, &files));
        assert!(first.starts_with(&format!("r{READER_VERSION}|2.6.0|3:")));

        settle();
        std::fs::write(data.join("Other").join("movie.usm"), [1u8; 41]).unwrap();
        assert_eq!(first, print_now(&exe, &data, &files), "an unrelated file elsewhere");

        std::fs::write(data.join("data.unity3d"), [1u8; 41]).unwrap();
        let managers = print_now(&exe, &data, &files);
        assert_ne!(first, managers, "data.unity3d changed and there is no globalgamemanagers");

        settle();
        std::fs::write(data.join(&bundle), [2u8; 42]).unwrap();
        let patched = print_now(&exe, &data, &files);
        assert_ne!(managers, patched, "a listed shader bundle changed");

        settle();
        std::fs::write(data.join("aa").join("StandaloneWindows64").join("new.bundle"), [1u8; 40]).unwrap();
        assert_ne!(patched, print_now(&exe, &data, &files), "a file added beside a shader file");
        assert_ne!(print_now(&exe, &data, &files), print_now(&exe, &data, &[]), "the list is part of it");
        assert_eq!(fingerprint_of(&exe, None, &[], None), format!("r{READER_VERSION}||3:{}||", mtime(&exe)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn mtime(path: &Path) -> i64 {
        mtime_ms(&std::fs::metadata(path).unwrap())
    }

    #[test]
    fn a_read_keeps_the_print_from_before_when_the_game_changed_while_it_read() {
        let (dir, data, exe) = temp_game("settle");
        let bundle = "aa/StandaloneWindows64/shaders.bundle".to_string();
        std::fs::write(data.join(&bundle), [1u8; 40]).unwrap();
        let found = vec![(bundle.clone(), file_stamp(&data.join(&bundle)))];

        let quiet = Print::before(&exe, Some(&data), Vec::new(), Some("2.6.0".into()));
        let settled = quiet.settled(&found);
        assert_eq!(settled, print_now(&exe, &data, &[bundle.clone()]), "the print over what the read found");

        let busy = Print::before(&exe, Some(&data), vec![bundle.clone()], Some("2.6.0".into()));
        let taken = busy.taken.clone();
        settle();
        std::fs::write(data.join(&bundle), [2u8; 41]).unwrap();
        assert_eq!(busy.settled(&found), taken, "patched during the read, so the next look reads it again");
        assert_ne!(taken, print_now(&exe, &data, &[bundle]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_game_changed_by_its_version_when_both_prints_know_it_and_else_by_its_files() {
        assert!(!game_changed("", Some("r1|2.6|a|b|c")), "nothing saved yet, so nothing to compare");
        assert!(!game_changed("r1|2.6|a|b|c", None), "an unlocatable game is not called changed");
        assert!(!game_changed("r1|2.6|a|b|c", Some("r1|2.6|a|b|c")));
        assert!(!game_changed("r1|2.6|a|b|c", Some("r1|2.6|x|y|z")), "a Steam verify touching the exe");
        assert!(game_changed("r1|2.6|a|b|c", Some("r1|2.7|a|b|c")), "a pak-only update still names a new version");
        assert!(game_changed("r1||a|b|c", Some("r1||a|b|d")), "no version known, so the files decide");
        assert!(game_changed("r1|2.6|a|b|c", Some("r1||a|b|d")));
        assert!(game_changed("684848:1792265889091|", Some("r1|2.6|684848:1792265889091|||")), "an old print");
        let scan = ScanRecord { fingerprint: "684848:1|".into(), ..ScanRecord::default() };
        let old = GameState { scan: Some(scan), ..GameState::default() };
        assert!(needs_scan(&old, "r1|2.6|684848:1|||"), "an old print is read again once");
    }

    #[test]
    fn a_read_by_another_reader_is_told_apart_only_while_the_game_build_stayed_the_same() {
        assert!(read_by_older("r1|2.6|e|m|a", "r2|2.6|e|m|b"), "the newer reader found shaders in more files");
        assert!(read_by_older("r1||e|m|a", "r2||e|m|a"));
        assert!(!read_by_older("r2|2.6|e|m|a", "r2|2.6|e|m|b"), "the same reader");
        assert!(!read_by_older("r1|2.6|e|m|a", "r2|2.7|e|m|a"), "a game update");
        assert!(!read_by_older("r1|2.6|e|m|a", "r2|2.6|x|m|a"), "a patched exe");
        assert!(!read_by_older("r1|2.6|e|m|a", "r2|2.6|e|n|a"), "patched manager files");
        assert!(!read_by_older("684848:1|", "r2|2.6|684848:1|||"), "a print from before readers were named");
        assert!(!read_by_older("", "r2|2.6|e|m|a"));
    }

    #[test]
    fn a_plan_is_stale_until_it_is_made_from_what_is_saved_now() {
        let dir = std::env::temp_dir().join(format!("peebify-fresh-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let unity = Some(Engine::Unity);
        let mut state = GameState::default();
        let support = |state: &GameState, api: &str, ray_tracing: bool| Support {
            api: api.into(),
            dir: dir.clone(),
            state: state.clone(),
            recorded: false,
            verdict: Ok(()),
            ray_tracing,
        };
        let stale = |state: &GameState, api: &str, vendor, engine| plan_stale(&support(state, api, true), vendor, engine);
        assert!(stale(&state, "dx11", Vendor::Nvidia, unity), "a Unity game nothing was read from");
        state.plan_stamp = stamp_now(&dir, "dx11", Vendor::Nvidia, true);
        assert!(!stale(&state, "dx11", Vendor::Nvidia, Some(Engine::Unreal)));
        assert!(stale(&state, "dx11", Vendor::Nvidia, unity));
        state.scan = Some(ScanRecord::default());
        assert!(!stale(&state, "dx11", Vendor::Nvidia, unity));
        assert!(stale(&state, "dx12", Vendor::Nvidia, unity), "another graphics API");
        assert!(stale(&state, "dx11", Vendor::Amd, unity), "another vendor");
        assert!(!plan_stale(&support(&state, "dx11", false), Vendor::Nvidia, unity), "DirectX 11 traces no rays");
        let dx12 = GameState { plan_stamp: stamp_now(&dir, "dx12", Vendor::Nvidia, true), ..state.clone() };
        assert!(!plan_stale(&support(&dx12, "dx12", true), Vendor::Nvidia, unity));
        assert!(plan_stale(&support(&dx12, "dx12", false), Vendor::Nvidia, unity), "ray tracing turned off");
        std::fs::write(dir.join(RECORDING_FILE), b"new").unwrap();
        assert!(stale(&state, "dx11", Vendor::Nvidia, unity), "a new recording");
        state.plan_stamp = stamp_now(&dir, "dx11", Vendor::Nvidia, true);
        assert!(stamp_stale(&dir, &state, "dx11", Vendor::Nvidia, true), "plan.bin is gone while there is a recording");
        std::fs::write(dir.join(PLAN_FILE), b"").unwrap();
        assert!(!stamp_stale(&dir, &state, "dx11", Vendor::Nvidia, true));
        let cut = GameState { plan_stamp: kept_stamp(state.plan_stamp.clone(), true), ..state.clone() };
        assert!(stamp_stale(&dir, &cut, "dx11", Vendor::Nvidia, true), "a launch cut its learning short");
        let plain = stamp_now(&dir, "dx11", Vendor::Nvidia, true);
        let replanned = GameState { plan_stamp: kept_stamp(plain, false), ..cut };
        assert!(!stamp_stale(&dir, &replanned, "dx11", Vendor::Nvidia, true), "the plan made again after the session");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plan_made_again_is_offered_only_when_it_grew_past_the_one_it_replaced() {
        assert!(grew(Some(3), 40));
        assert!(!grew(Some(40), 40), "the same work");
        assert!(!grew(Some(40), 3), "a deleted recording");
        assert!(!grew(None, 40), "a first plan, or one made again after Clear");
    }

    #[test]
    fn a_scan_offers_a_compile_when_it_first_finds_shaders_or_an_update_adds_pending_ones() {
        use crate::backend::shaders::jobs::ScanCounts;
        let scanned = Outcome::Scanned(ScanCounts { blobs: 56, ..ScanCounts::default() });
        assert_eq!(after_scan(&scanned, (false, 0), (true, 40)), Some(Trigger::Startup));
        assert_eq!(after_scan(&scanned, (true, 0), (true, 40)), Some(Trigger::Updated(true)), "an update added some");
        assert_eq!(after_scan(&scanned, (true, 40), (true, 40)), None, "nothing new");
        assert_eq!(after_scan(&scanned, (true, 40), (true, 12)), None, "fewer pending");
        assert_eq!(after_scan(&scanned, (false, 0), (false, 0)), None, "it found nothing");
        assert_eq!(after_scan(&Outcome::Stopped, (false, 0), (true, 40)), None);
    }

    #[test]
    fn play_skips_the_compile_only_when_nothing_changed() {
        let caps = gpu::caps(Vendor::Nvidia);
        let state = GameState {
            plan_stamp: "2|dx11|nvidia|a|b|c|d".into(),
            print: "r1|2.6|e|m|h".into(),
            complete_ms: Some(5),
            ..GameState::default()
        };
        let now = Now {
            target: "d|Game.exe|dx11".into(),
            stamp: state.plan_stamp.clone(),
            print: state.print.clone(),
            files_noted: true,
            kept: true,
            pending: 0,
        };
        assert!(unchanged(&state, Some("d|Game.exe|dx11"), &now, caps));
        assert!(unchanged(&state, Some("d|GAME.EXE|dx11"), &now, caps), "the exe name as NVIDIA keys it");
        assert!(!unchanged(&state, None, &now, caps), "nothing compiled yet");
        assert!(!unchanged(&state, Some("e|Game.exe|dx11"), &now, caps), "another driver");
        assert!(!unchanged(&state, Some("d|Game.exe|dx12"), &now, caps), "another graphics API");
        let warmed = Some("d|Game.exe|dx11");
        assert!(!unchanged(&state, warmed, &Now { stamp: "2|dx11|nvidia|a|b|x|d".into(), ..now.clone() }, caps));
        assert!(!unchanged(&state, warmed, &Now { print: "r1|2.6|e|m|patched".into(), ..now.clone() }, caps));
        assert!(!unchanged(&state, warmed, &Now { files_noted: false, ..now.clone() }, caps), "a bundle-only patch");
        assert!(!unchanged(&state, warmed, &Now { kept: false, ..now.clone() }, caps), "the cache lost files");
        assert!(!unchanged(&state, warmed, &Now { pending: 3, ..now.clone() }, caps));
        let unfinished = GameState { complete_ms: None, ..state.clone() };
        assert!(!unchanged(&unfinished, warmed, &now, caps), "the compile marks its plan finished");
        let empty = GameState { nothing_found: true, ..unfinished };
        assert!(unchanged(&empty, None, &Now { kept: false, ..now.clone() }, caps), "a last plan that found nothing");
        assert!(!unchanged(&empty, None, &Now { stamp: "2|dx11|nvidia|a|b|x|d".into(), ..now.clone() }, caps));
        assert!(!unchanged(&empty, None, &Now { print: "r1|2.6|e|m|patched".into(), ..now.clone() }, caps));
        assert!(!unchanged(&empty, None, &Now { files_noted: false, ..now }, caps));
    }

    #[test]
    fn a_unity_direct3d_11_game_is_scanned_on_its_own_whenever_pre_compiling_is_on() {
        let hidden = Some(ShaderProfile {
            engine: Engine::Unity,
            api: None,
            admin: false,
            files: false,
            cache_bytes_per_item: None,
            log: None,
            recorder: true,
        });
        let nvidia = Some(gpu::caps(Vendor::Nvidia));
        assert!(wants_auto_scan(true, hidden, "dx11", nvidia), "whatever happens after an update");
        assert!(!wants_auto_scan(false, hidden, "dx11", nvidia), "pre-compiling turned off");
        let readable = Some(ShaderProfile { files: true, ..hidden.unwrap() });
        assert!(wants_auto_scan(true, readable, "dx11", nvidia), "its first plan comes from a scan too");
        let unreal = Some(ShaderProfile { engine: Engine::Unreal, ..hidden.unwrap() });
        assert!(!wants_auto_scan(true, unreal, "dx11", nvidia));
        assert!(!wants_auto_scan(true, None, "dx11", nvidia));
        assert!(!wants_auto_scan(true, hidden, "dx12", nvidia));
        assert!(!wants_auto_scan(true, hidden, "vulkan", nvidia));
        assert!(wants_auto_scan(true, hidden, "dx11", Some(gpu::caps(Vendor::Amd))), "AMD scans too");
        assert!(wants_auto_scan(true, hidden, "dx11", Some(gpu::caps(Vendor::Intel))), "and Intel");
        assert!(!wants_auto_scan(true, hidden, "dx11", Some(gpu::caps(Vendor::Other))));
        assert!(!wants_auto_scan(true, hidden, "dx11", None));
        let scans = Caps { auto_scan: true, ..gpu::caps(Vendor::Other) };
        assert!(wants_auto_scan(true, hidden, "dx11", Some(scans)), "the capability decides, not the vendor");
    }
}
