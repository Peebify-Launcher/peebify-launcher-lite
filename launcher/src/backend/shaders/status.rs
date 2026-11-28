// ------------ Shader Status ------------
// Whether a game can be pre-compiled here and why not, what Peebify saved for it (its last compile, what it compiled,
// its last scan), the shader settings, and the overview and queue state the Shaders page reads.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use peebify_helpers::shaders::pack::Key;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::library::game_profiles::{self, Engine, ShaderProfile};
use crate::backend::system::host::{self, App};
use super::api::{api_for, is_directx, ApiSeen};
use super::cache::{self, CacheSize, GameKey, WarmedFile};
use super::careful::careful_secs;
use super::d3dscache::FoldState;
use super::d3dsdisk;
use super::gpu::{Caps, Gpu, Vendor};
use super::library::{write_atomic, Library};
use super::plan::PLANNER_VERSION;
use super::queue::{Conditions, Kind, Source};
use super::speed::{rate_for, secs_for, threads_for, ColdRun, Speed};
use super::verdict::{self, Auto, KeyCounts};
use super::{Phase, ShaderService};

mod ipc;
pub(super) use ipc::shader_game_arg;
pub use ipc::overview;
#[cfg(test)]
pub(in crate::backend::shaders) use ipc::recording_bytes;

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
// A game opts in with a profile "shaders" key and runs DirectX 11 or 12 on an NVIDIA, AMD or Intel card; it compiles
// from files or recordings as the card allows (shared ones while downloading), with the driver cache on.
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
    if !is_directx(api) {
        return Err(Unsupported::NotDirectX);
    }
    let caps = match gpu {
        Some((Vendor::Nvidia | Vendor::Amd | Vendor::Intel, caps)) => caps,
        Some((Vendor::Other, _)) | None => return Err(Unsupported::Gpu),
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
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub(super) struct Reach {
    pub(super) compile_ms: i64,
    pub(super) reached: bool,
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
    let windows = d3dsdisk::game_bytes(state, None, gpu);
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
        precompile_on(app) && crate::backend::system::api_config::peebify_content_on(app),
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

#[cfg(test)]
mod tests;
