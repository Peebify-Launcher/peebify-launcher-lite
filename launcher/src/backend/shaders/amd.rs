// ------------ AMD Shader Caches ------------
// What compiling on AMD needs: the careful compile that steps around driver crashes, the cache files kept between
// compiles, and which cache key a game uses on AMD.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::ErrorKind;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use peebify_helpers::common::process::list_processes;
use peebify_helpers::shaders::d3d12::NONE;
use peebify_helpers::shaders::pack::{Key, Record};
use peebify_helpers::shaders::warm_states::State;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use windows_sys::Win32::Storage::FileSystem::FILE_WRITE_ATTRIBUTES;

use crate::backend::library::game_profiles::{self, Engine};
use crate::backend::shaders::cache::{self, api_for, folder, list, locked, CacheFile, Folder, Listing, SHARE_ALL};
use crate::backend::shaders::compile::{
    note_unsaved, pick, prepare_run, refresh_library, wait_out, write_leg, Prepared, CRASHED,
};
use crate::backend::shaders::gpu::{Caps, Gpu};
use crate::backend::shaders::jobs::{Code, Failure, Outcome};
use crate::backend::shaders::library::{item_key, write_atomic};
use crate::backend::shaders::plan::{self, PlanBudget};
use crate::backend::shaders::recorder::RECORD_SETTLE;
use crate::backend::shaders::status::{
    failure_mark, game_dir, load_keys, load_state, load_warmed, same_target, save_keys, update_state, view_keys,
    GameState, Support, CRASHED_FILE, WARMED_FILE,
};
use crate::backend::shaders::warm::{
    self, after_run, blame, crashed_for, ending, gave_up, memory_budget_mb, reset_pause, secs_for, skip_hung,
    threads_for, AfterRun, Culprit, Ended, Next, Slow, Target, Tries, Warm,
};
use crate::backend::shaders::{compile, ShaderService};
use crate::backend::system::host;

// ------------ Careful Compile ------------
// Where what the driver keeps depends on how it compiled (AMD), a compiled Direct3D 12 game whose compile crashed is
// compiled again carefully, once: every pipeline replayed in passes on a few workers, each shader set spread across them.

pub(super) const CAREFUL_FILE: &str = "careful.bin";
const NOT_CAREFUL: &str = "A careful compile is only for DirectX 12 games on an AMD graphics card.";
const PASSES: usize = 32;
const MAX_WORKERS: usize = 4;
const CAREFUL_RATE: f64 = 67.0;

// Tells whether a card and graphics API take a careful compile, only Direct3D 12 on cards that need it.
pub(super) fn careful_fits(caps: Caps, api: &str) -> bool {
    caps.careful_compile && api == "dx12"
}

// Returns the workers a careful compile uses, between one and four.
fn careful_threads(threads: usize) -> usize {
    threads.clamp(1, MAX_WORKERS)
}

// ------------ When A Compile Runs Carefully ------------
// A crashed queued compile of a compiled game owes one careful compile for that driver and build.
// The next queued compile, never one before a launch, runs carefully and clears the debt however it ends.

// Tells whether a failure code means the compiler or driver crashed or hung.
pub(super) fn crash_code(code: Code) -> bool {
    matches!(code, Code::CompilerCrashed | Code::DriverCrashed | Code::DriverHung)
}

// Owes or clears a game's careful compile after a compile ended, once per driver and build.
pub(super) fn settle_careful(state: &mut GameState, careful: bool, ended: bool, crashed: bool) {
    if careful {
        state.careful_owed &= !ended;
        return;
    }
    let mark = failure_mark(&state.driver, &state.print);
    if crashed && state.last.is_some() && state.careful_mark != mark {
        (state.careful_owed, state.careful_mark) = (true, mark);
    }
}

impl ShaderService {
    // Tells whether this machine's card takes a careful compile for the given graphics API.
    fn careful_here(&self, api: &str) -> bool {
        self.gpu().is_some_and(|gpu| careful_fits(gpu.caps(), api))
    }

    // Marks a game's queued compile as careful when one is owed and the card takes it.
    pub(super) fn begin_careful(&self, game_id: &str) {
        let Support { api, state, .. } = self.support_of(game_id);
        let careful = state.careful_owed && self.careful_here(&api);
        if self.inner.lock().queue.set_careful(game_id, careful) && careful {
            log::info!("shaders: {game_id}'s last compile crashed, so this one runs carefully");
        }
    }

    // Saves whether a game now owes a careful compile, after a careful or crashed compile.
    pub(super) fn note_careful(&self, game_id: &str, careful: bool, ended: bool, crashed: bool) {
        if !careful && !crashed {
            return;
        }
        let crashed = crashed && self.careful_here(&self.support_of(game_id).api);
        let _ = update_state(&game_dir(&self.app, game_id), |state| settle_careful(state, careful, ended, crashed));
    }
}

// ------------ Passes ------------
// An item's shader set is its stages and shaders, sorted; the k-th item of a set goes to pass k mod 32, so a pass holds
// one item per set (sets above 32 wrap). A careful compile resumes at the first unsettled pass and counts every item.

// Returns an item's shader set, its stages and shaders sorted, root signature left out.
fn shader_set(item: &Record) -> Vec<(u8, Key)> {
    let mut set: Vec<(u8, Key)> = match item {
        Record::Graphics12(pso) => {
            pso.shaders.iter().zip(0u8..).filter(|(key, _)| **key != NONE).map(|(key, stage)| (stage, *key)).collect()
        }
        Record::Compute12(pso) => vec![(5, pso.shader)],
        other => {
            let roots = other.roots();
            other.keys().into_iter().filter(|key| !roots.contains(key)).map(|key| (6, key)).collect()
        }
    };
    set.sort();
    set
}

// Splits the items into passes so each pass holds one item per shader set.
fn passes(items: &[Record]) -> Vec<Vec<usize>> {
    let (mut seen, mut passes): (HashMap<Vec<(u8, Key)>, usize>, Vec<Vec<usize>>) = (HashMap::new(), Vec::new());
    for (at, item) in items.iter().enumerate() {
        let count = seen.entry(shader_set(item)).or_default();
        let pass = *count % PASSES;
        *count += 1;
        if passes.len() <= pass {
            passes.resize_with(pass + 1, Vec::new);
        }
        passes[pass].push(at);
    }
    passes
}

// Returns the first pass with unsettled items and those items, or nothing when all are settled.
fn next_pass(passes: &[Vec<usize>], settled: impl Fn(usize) -> bool) -> Option<(usize, Vec<usize>)> {
    passes.iter().enumerate().find_map(|(pass, items)| {
        let left: Vec<usize> = items.iter().copied().filter(|at| !settled(*at)).collect();
        (!left.is_empty()).then_some((pass, left))
    })
}

// Counts the settled items among the first so many.
fn settled_count(total: usize, settled: impl Fn(usize) -> bool) -> usize {
    (0..total).filter(|at| settled(*at)).count()
}

// Tells whether a key is in any of the done, crashed or skipped sets.
fn gone(key: &Key, sets: [&HashSet<Key>; 3]) -> bool {
    sets.iter().any(|set| set.contains(key))
}

// Splits a run's items into settled ones and ones that hung or ran out of memory.
fn settle(states: &[u8], written: &[Key]) -> (Vec<Key>, Vec<Key>) {
    let (mut settled, mut hung) = (Vec::new(), Vec::new());
    for (key, byte) in written.iter().zip(states) {
        match State::from_byte(*byte) {
            Some(State::Created | State::Refused | State::Unbuildable | State::Unsupported) => settled.push(*key),
            Some(State::Hung | State::Starved) => hung.push(*key),
            _ => {}
        }
    }
    (settled, hung)
}

// Estimates the seconds a careful compile needs for the items it hasn't settled yet.
pub(super) fn careful_secs(dir: &Path, state: &GameState, items: usize) -> Option<f64> {
    let bytes = std::fs::read(dir.join(CAREFUL_FILE)).unwrap_or_default();
    let settled = view_keys(&bytes, state).and_then(|view| view.sections.first().map(|keys| keys.len()));
    secs_for(items.saturating_sub(settled.unwrap_or(0)), Some(CAREFUL_RATE))
}

// ------------ The Job ------------
// Replays every item but driver crashers, one compiler run per pass, with careful.bin keeping each run's progress.
// A created item counts only once the driver confirmed it saved, and no speed is kept.
impl ShaderService {
    // Runs a careful compile of a game pass by pass, resuming where an earlier one stopped.
    pub(super) async fn careful(self: &Arc<Self>, game_id: &str, cancel: &Arc<AtomicBool>) -> Outcome {
        let target = match self.target(game_id).await {
            Ok(target) => target,
            Err(reason) => return Outcome::Unsupported(reason),
        };
        let (caps, traced) = (target.gpu.caps(), target.ray_tracing);
        if !careful_fits(caps, &target.api) {
            return Outcome::failed(Code::Other, NOT_CAREFUL);
        }
        if self.held_for_card(game_id) {
            return Outcome::Stopped;
        }
        let service = Arc::clone(self);
        let (dir, api, plan_cancel) = (target.dir.clone(), target.api.clone(), Arc::clone(cancel));
        let planned = host::spawn_blocking(move || {
            let (library, _) = refresh_library(&dir, None, &plan_cancel, &service)?;
            let sized = plan::sized_caps(&dir, caps);
            let planned = library.plan(&api, sized, traced, &mut PlanBudget::new(&plan_cancel));
            Ok::<_, String>((library, planned))
        })
        .await;
        let (library, plan) = match planned {
            Ok(Ok((library, Ok((plan, _))))) => (library, plan),
            Ok(Ok((_, Err(stop)))) => return plan::stopped(stop),
            Ok(Err(_)) if cancel.load(Ordering::Acquire) => return Outcome::Stopped,
            Ok(Err(e)) => return Outcome::failed(Code::ReadFailed, e),
            Err(e) => return Outcome::failed(Code::Other, e.to_string()),
        };
        if plan.items.is_empty() {
            return Outcome::Nothing;
        }
        self.wait_for_warm_exit(game_id, Some(cancel)).await;
        if cancel.load(Ordering::Acquire) || self.held_by_game(game_id) {
            return Outcome::Stopped;
        }
        let state = load_state(&target.dir);
        let identity = target.identity();
        let (careful_path, crashed_path) = (target.dir.join(CAREFUL_FILE), target.dir.join(CRASHED_FILE));
        let mut crashed = crashed_for(&crashed_path, &identity, caps);
        let mut done = load_keys(&careful_path, &state)
            .filter(|file| !file.legacy && same_target(&file.identity, &identity, caps))
            .map(|file| file.keys)
            .unwrap_or_default();
        let mut skipped: HashSet<Key> = HashSet::new();
        let keys: Vec<Key> = plan.items.iter().map(item_key).collect();
        let (passes, total) = (passes(&plan.items), keys.len());
        let before = settled_count(total, |at| gone(&keys[at], [&done, &crashed.skip, &skipped]));
        let count = passes.len();
        log::info!("shaders: {game_id}: careful compile of {total} pipelines in {count} passes, {before} settled");

        let prepared = match prepare_run(&target, cancel).await {
            Ok(prepared) => prepared,
            Err(outcome) => return outcome,
        };
        let Prepared { staged, sdk_version, work, pack: pack_path, states } = prepared;
        let library = Arc::new(library);
        let (mut tries, mut culprits, mut learned) = (Tries::default(), 0, BTreeSet::new());
        let (mut slow, mut resets) = (Slow::default(), Vec::<i64>::new());
        tries.for_total(total);
        let mut again: Option<(Vec<Record<'static>>, usize)> = None;
        let outcome = loop {
            let (items, isolate) = match again.take() {
                Some(again) => again,
                None => match next_pass(&passes, |at| gone(&keys[at], [&done, &crashed.skip, &skipped])) {
                    Some((pass, left)) => {
                        let (at, size) = (pass + 1, left.len());
                        log::info!("shaders: {game_id}: careful pass {at} of {count}, {size} pipelines");
                        (left.iter().map(|at| plan.items[*at].clone()).collect(), 0)
                    }
                    None => break Outcome::Done,
                },
            };
            let before = settled_count(total, |at| gone(&keys[at], [&done, &crashed.skip, &skipped]));
            let (written, kept) = match write_leg(&work, &identity, items, &library).await {
                Ok(leg) => leg,
                Err(e) => break Outcome::failed(Code::PackWrite, e),
            };
            if cancel.load(Ordering::Acquire) {
                break Outcome::Stopped;
            }
            let background = self.is_background();
            let threads = careful_threads(threads_for(&self.app, background));
            if let Some(active) = self.inner.lock().active.as_mut() {
                (active.background_speed, active.expected) = (background, Some(CAREFUL_RATE));
            }
            let run = Warm {
                game_id,
                staged: &staged,
                pack: &pack_path,
                states: &states,
                order: None,
                items: written.len(),
                isolate,
                before,
                total,
                target: &target,
                prelaunch: false,
                background,
                threads,
                eased: tries.eased(threads),
                memory_mb: memory_budget_mb(&self.app, background),
                cache_before: cache::measure(target.gpu.vendor, &target.api).await,
                known_keys: state.cache_keys.clone(),
                sdk_version,
                hung_ms: slow.ms,
            };
            let mut checkpoint = |item_states: &[u8], durable: usize| {
                let had = done.len();
                let mut saved = item_states.to_vec();
                warm::cap_states(&mut saved, durable);
                done.extend(settle(&saved, &written).0);
                if done.len() > had {
                    let _ = save_keys(&careful_path, &identity, &done);
                }
            };
            let mut end = match warm::warm(&**self, run, &mut checkpoint).await {
                Ok(end) => end,
                Err(e) => break Outcome::Failed(e),
            };
            if end.ended == Ended::Removed {
                resets.push(crate::backend::now_ms());
            }
            let unsaved = note_unsaved(game_id, &mut end);
            let AfterRun { next, culprit, hung_out, .. } =
                after_run(&mut end, cancel, &mut learned, isolate, &mut tries, &mut slow, &written);
            if let Some(item_states) = end.states.as_deref() {
                let (settled, hung) = settle(item_states, &written);
                done.extend(settled);
                skipped.extend(hung);
            }
            if end.ended == Ended::Complete {
                skipped.extend(unsaved.iter().filter_map(|at| written.get(*at)));
                let saved = written.iter().take(end.durable);
                done.extend(saved.filter(|key| !skipped.contains(*key)).copied());
            }
            match blame(game_id, culprit, &written, &mut crashed, &crashed_path, &identity) {
                Ok(Some((Culprit::Skip(_) | Culprit::Memory(_), key))) => {
                    culprits += 1;
                    skipped.insert(key);
                }
                Ok(found) => culprits += usize::from(found.is_some()),
                Err(e) => break Outcome::failed(Code::PackWrite, e),
            }
            if let Err(e) = skip_hung(game_id, &hung_out, &mut crashed, &crashed_path, &identity) {
                break Outcome::failed(Code::PackWrite, e);
            }
            if let Err(e) = save_keys(&careful_path, &identity, &done) {
                break Outcome::failed(Code::PackWrite, e);
            }
            match next {
                Some(Next::GiveUp(_)) if cancel.load(Ordering::Acquire) => break Outcome::Stopped,
                Some(Next::GiveUp(why)) => break Outcome::Failed(gave_up(end.ended, culprits, why)),
                Some(Next::Relaunch { order, isolate, .. }) => {
                    if let Some(ms) = reset_pause(&resets, crate::backend::now_ms()) {
                        log::warn!(
                            "shaders: {game_id}: the graphics driver reset 3 times within a minute, so the careful \
                             compile waits {}s before it goes on",
                            ms.div_ceil(1000)
                        );
                        if !wait_out(ms, cancel).await {
                            break Outcome::Stopped;
                        }
                    }
                    if cancel.load(Ordering::Acquire) {
                        break Outcome::Stopped;
                    }
                    let why = ending(end.ended);
                    log::info!("shaders: {game_id}: {why}, so the careful pass goes on with {} items", order.len());
                    again = Some((pick(kept, &order), isolate));
                }
                None => match end.ended {
                    Ended::Complete => {}
                    Ended::Stopped | Ended::Killed => break Outcome::Stopped,
                    _ => {
                        let crashed = || Failure::new(Code::CompilerCrashed, CRASHED);
                        break Outcome::Failed(end.error.unwrap_or_else(crashed));
                    }
                },
            }
        };
        warm::clear_work(&target.dir);
        match outcome {
            Outcome::Done => careful_done(game_id, &target, &learned, skipped.len()).await,
            outcome => outcome,
        }
    }
}

// Finishes a careful compile by dropping its progress file and saving the cache it filled.
async fn careful_done(game_id: &str, target: &Target, learned: &BTreeSet<String>, skipped: usize) -> Outcome {
    let _ = std::fs::remove_file(target.dir.join(CAREFUL_FILE));
    let after = cache::measure(target.gpu.vendor, &target.api).await;
    let state = load_state(&target.dir);
    let compiled = load_warmed(&target.dir.join(WARMED_FILE), &state).map_or(0, |file| file.items.len());
    let saved = update_state(&target.dir, |state| {
        cache::record(state, &after, learned, compiled, crate::backend::now_ms());
        state.last_compile_ms = Some(crate::backend::now_ms());
    });
    log::info!(
        "shaders: {game_id}: careful compile done, {skipped} pipelines left that hung, closed the compiler or weren't \
         saved by the driver"
    );
    match saved {
        Ok(_) => Outcome::Done,
        Err(e) => Outcome::failed(Code::StateWrite, e),
    }
}

// ------------ Kept Cache Files ------------
// On AMD a compiled game's DxcCache files are kept aside as hard links, so an eviction at the cap removes only names
// that come back before the game or a compile runs. Off unless turned on, and it never fails a compile or a launch.

pub(super) const KEPT_DIR: &str = "kept";
const KEPT_FILE: &str = "kept.json";
const RADEON_OVERLAY: &str = "AMDRSSrcExt.exe";

static TURN: Mutex<()> = Mutex::new(());

// Takes the lock that lets only one keep, put back or release run at a time.
fn turn() -> std::sync::MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(|p| p.into_inner())
}

// ------------ The Record ------------
// kept.json, written atomically: the driver and each link's name, NTFS file id and length. Only a link with its
// recorded id is ever removed or put back, so nothing Peebify didn't link is touched.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Kept {
    pub(super) driver: String,
    pub(super) files: Vec<KeptFile>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub(super) struct KeptFile {
    pub(super) name: String,
    pub(super) id: (u32, u64),
    pub(super) len: u64,
}

// Reads the game's kept record, or an empty one when it is missing or damaged.
pub(super) fn load(dir: &Path) -> Kept {
    let bytes = std::fs::read(dir.join(KEPT_FILE)).ok();
    bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

// Saves the kept record, removing it and the empty kept folder when nothing is kept.
fn save(dir: &Path, kept: &Kept) {
    let path = dir.join(KEPT_FILE);
    let saved = match kept.files.is_empty() {
        true => {
            let _ = std::fs::remove_dir(dir.join(KEPT_DIR));
            std::fs::remove_file(&path).or_else(|e| if e.kind() == ErrorKind::NotFound { Ok(()) } else { Err(e) })
        }
        false => serde_json::to_vec_pretty(kept)
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_atomic(&path, &bytes)),
    };
    if let Err(e) = saved {
        log::warn!("shaders: {} couldn't be saved ({e})", path.display());
    }
}

// Tells whether the kept link is still the very file the record names.
fn linked(kept_dir: &Path, file: &KeptFile) -> bool {
    cache::file_id(&kept_dir.join(&file.name)) == Some(file.id)
}

// ------------ Where Links Can Be Made ------------
// Hard links need one NTFS volume: DxcCache has to be a real folder, with no junction or link on it or on any folder
// above it, and on the same volume as the game's data folder, both judged by their final paths.

// Returns the volume a folder is on, or nothing when it cannot be read.
fn volume(dir: &Path) -> Option<u32> {
    cache::file_id(dir).map(|(volume, _)| volume)
}

// Returns a path in lowercase without its long-path prefix or trailing slash, for comparing.
fn plain_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.strip_prefix(r"\\?\").unwrap_or(&text).trim_end_matches('\\').to_lowercase()
}

// Tells whether a folder is reached with no junction or link on it or above it.
fn real_folder(dir: &Path) -> bool {
    std::fs::canonicalize(dir).is_ok_and(|real| plain_path(&real) == plain_path(dir))
}

// Tells whether links can be made, needing a real folder on the same known volume as the data folder.
fn fits(real: bool, cache_volume: Option<u32>, data_volume: Option<u32>) -> bool {
    real && cache_volume.is_some() && cache_volume == data_volume
}

// Tells whether hard links can be made between the cache folder and the game's data folder.
pub(super) fn usable(cache: &Path, data: &Path) -> bool {
    fits(real_folder(cache), volume(cache), volume(data))
}

// ------------ Which Files Are The Game's Own ------------
// The game's files are those of its learned keys and of the key a launch proved, less any key another game holds too.

// Returns the game's cache keys and its proven launch key, less any key another game holds too.
pub(super) fn own_keys(state: &GameState, others: &[GameState]) -> BTreeSet<String> {
    let keys = |state: &GameState| -> BTreeSet<String> {
        state.cache_keys.iter().cloned().chain(state.game_key.as_ref().map(|game| game.key.clone())).collect()
    };
    let shared: BTreeSet<String> = others.iter().flat_map(keys).collect();
    keys(state).into_iter().filter(|key| !shared.contains(key)).collect()
}

// Tells whether a DxcCache file name belongs to one of the game's own keys.
fn owned(name: &str, own: &BTreeSet<String>) -> bool {
    Folder::AmdD3d12.key(name).is_some_and(|key| own.contains(&key))
}

// ------------ Keeping Files Aside ------------
// After a complete compile and when the game closes, each of its DxcCache files is linked into kept unless already
// there; stale links go, and one held open without delete sharing stays for next time, naming the program holding it.
#[derive(Default, Debug)]
pub(super) struct Held {
    pub(super) count: usize,
    pub(super) holders: BTreeSet<String>,
}

// Returns the name to show for a program holding a file, calling the Radeon overlay by name.
pub(super) fn holder_name(exe: &str) -> String {
    match exe.eq_ignore_ascii_case(RADEON_OVERLAY) {
        true => "the Radeon overlay".into(),
        false => exe.to_string(),
    }
}

// Returns the names of the programs holding a file open, empty when Windows cannot tell.
fn holder_names(path: &Path) -> Vec<String> {
    let Some(pids) = compile::holders(path) else {
        return Vec::new();
    };
    let processes = list_processes();
    let name = |pid: &usize| processes.iter().find(|(_, id, _)| *id as usize == *pid).map(|(name, ..)| name.as_str());
    pids.iter().filter_map(name).map(holder_name).collect()
}

// Removes a link and tells whether it is gone, noting who holds it when it cannot be removed.
fn remove_link(path: &Path, held: &mut Held) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => true,
        Err(_) => {
            held.count += 1;
            held.holders.extend(holder_names(path));
            false
        }
    }
}

// Links the game's cache files into the kept folder and drops stale links, returning what stays held.
pub(super) fn keep(cache: &Path, kept_dir: &Path, listing: &Listing, own: &BTreeSet<String>, kept: &mut Kept) -> Held {
    let mut held = Held::default();
    kept.files.retain(|file| {
        linked(kept_dir, file) && (owned(&file.name, own) || !remove_link(&kept_dir.join(&file.name), &mut held))
    });
    let mut files: Vec<(&String, &CacheFile)> = listing.files.iter().filter(|(name, _)| owned(name, own)).collect();
    files.sort_by(|a, b| a.0.cmp(b.0));
    for (name, file) in files {
        let Some(id) = file.id else {
            continue;
        };
        let link = kept_dir.join(name);
        if let Some(at) = kept.files.iter().position(|was| was.name == *name) {
            let ours = linked(kept_dir, &kept.files[at]);
            if ours && kept.files[at].id == id {
                kept.files[at].len = file.len;
                continue;
            }
            if ours && !remove_link(&link, &mut held) {
                continue;
            }
            kept.files.remove(at);
        }
        if std::fs::symlink_metadata(&link).is_ok() || std::fs::create_dir_all(kept_dir).is_err() {
            continue;
        }
        if std::fs::hard_link(cache.join(name), &link).is_err() {
            continue;
        }
        if let Some(now) = cache::file_id(&link) {
            kept.files.push(KeptFile { name: name.clone(), id: now, len: file.len });
        }
    }
    held
}

// ------------ Putting Files Back ------------
// Before every launch and compile, a kept file whose name is gone is linked back, never over a name that is there, with
// only its access time set to now, so the driver's next trim takes other files first.

// Links kept files back into the cache where their names are gone and returns how many went back.
pub(super) fn put_back(cache: &Path, kept_dir: &Path, kept: &Kept) -> usize {
    let mut back = 0;
    for file in &kept.files {
        let name = cache.join(&file.name);
        if std::fs::symlink_metadata(&name).is_ok() || !linked(kept_dir, file) {
            continue;
        }
        if std::fs::hard_link(kept_dir.join(&file.name), &name).is_ok() {
            touch(&name);
            back += 1;
        }
    }
    back
}

// Sets a file's last access time to now so the driver's next trim takes other files first.
fn touch(path: &Path) {
    let opened = std::fs::OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES).share_mode(SHARE_ALL).open(path);
    if let Ok(file) = opened {
        let _ = file.set_times(std::fs::FileTimes::new().set_accessed(SystemTime::now()));
    }
}

// ------------ Letting Go ------------
// The links go, never the driver's files, on a driver change, a card without use for them, Clear, or a reset cache (no
// kept name left and the cache under half its cap, which an eviction never leaves).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Release {
    Card,
    Driver,
    Reset,
    Cleared,
}

impl Release {
    // Returns the reason the log gives for letting the kept files go.
    fn why(self) -> &'static str {
        match self {
            Release::Card => "the graphics card has no use for compiled files kept aside",
            Release::Driver => "the graphics driver changed",
            Release::Reset => "the driver's shader cache was reset",
            Release::Cleared => "it was cleared",
        }
    }
}

// Tells whether the driver's cache was reset, with no kept name left and the cache under half its cap.
pub(super) fn was_reset(kept: &Kept, listing: &Listing, caps: Caps) -> bool {
    let half = caps.fixed_cap_bytes.unwrap_or(0) / 2;
    !kept.files.iter().any(|file| listing.files.contains_key(&file.name)) && listing.total < half
}

// Returns why the kept files should be let go on this card, driver or cache, or nothing to keep them.
pub(super) fn release_for(gpu: &Gpu, kept: &Kept, listing: Option<&Listing>) -> Option<Release> {
    let caps = gpu.caps();
    let driver_changed = !gpu.driver_id.is_empty() && !kept.driver.is_empty() && gpu.driver_id != kept.driver;
    if !caps.keep_aside {
        Some(Release::Card)
    } else if driver_changed {
        Some(Release::Driver)
    } else {
        listing.filter(|listing| was_reset(kept, listing, caps)).map(|_| Release::Reset)
    }
}

// Removes every kept link Peebify made, returning the ones another program still holds open.
pub(super) fn release(kept_dir: &Path, kept: &mut Kept) -> Held {
    let mut held = Held::default();
    kept.files.retain(|file| linked(kept_dir, file) && !remove_link(&kept_dir.join(&file.name), &mut held));
    held
}

// Lets every kept file of a game go, saves the record and logs why.
fn let_go(game_id: &str, dir: &Path, kept: &mut Kept, why: Release) {
    let had = kept.files.len();
    let held = release(&dir.join(KEPT_DIR), kept);
    save(dir, kept);
    log::info!("shaders: {game_id}: {}, so the {had} compiled files kept aside for it were let go", why.why());
    note_held(game_id, &held);
}

// Logs which programs hold kept files open so they go later, and nothing when none are held.
fn note_held(game_id: &str, held: &Held) {
    if held.count == 0 {
        return;
    }
    let by = match held.holders.is_empty() {
        true => "another program".to_string(),
        false => held.holders.iter().cloned().collect::<Vec<_>>().join(", "),
    };
    log::info!("shaders: {game_id}: {} kept files are held open by {by}, so they go later", held.count);
}

// Lets every file kept aside for a game go, as Clear asks.
pub(super) fn clear_kept(game_id: &str, dir: &Path) {
    let _turn = turn();
    let mut kept = load(dir);
    if !kept.files.is_empty() {
        let_go(game_id, dir, &mut kept, Release::Cleared);
    }
}

// ------------ What The Cache Holds With Its Kept Files ------------
// A kept file whose name was removed still counts, since it goes back before the game runs; after a reset kept files
// count for nothing. The page shows what is kept and how much only the kept links hold.

// Returns the cache listing with kept files whose names were removed added back, or nothing if none count.
pub(super) fn with_kept(
    listing: &Listing,
    kept: &Kept,
    caps: Caps,
    linked: impl Fn(&KeptFile) -> bool,
) -> Option<Listing> {
    let usable = listing.folder == Some(Folder::AmdD3d12) && !kept.files.is_empty() && !was_reset(kept, listing, caps);
    let missing: Vec<&KeptFile> = match usable {
        true => kept.files.iter().filter(|file| !listing.files.contains_key(&file.name) && linked(file)).collect(),
        false => Vec::new(),
    };
    if missing.is_empty() {
        return None;
    }
    let mut seen = listing.clone();
    for file in missing {
        seen.files.insert(file.name.clone(), CacheFile { len: file.len, used: None, created_ms: 0, id: Some(file.id) });
    }
    Some(seen)
}

// Returns the cache listing as it will be once kept files go back, or nothing when nothing is added.
pub(super) fn seen_with_kept(dir: &Path, listing: &Listing, caps: Caps) -> Option<Listing> {
    let kept = caps.keep_aside.then(|| load(dir)).filter(|kept| !kept.files.is_empty())?;
    let kept_dir = dir.join(KEPT_DIR);
    with_kept(listing, &kept, caps, |file| linked(&kept_dir, file))
}

// Returns what the Shaders page shows of the game's kept files, read against the cache right now.
pub(super) fn kept_now(dir: &Path) -> Value {
    kept_json(dir, cache::listing(Folder::AmdD3d12).as_deref())
}

// Returns the bytes kept for a game and how much only the kept links hold, or null when nothing is kept.
pub(super) fn kept_json(dir: &Path, listing: Option<&Listing>) -> Value {
    let kept = load(dir);
    if kept.files.is_empty() {
        return Value::Null;
    }
    let held_here = |l: &Listing, file: &KeptFile| l.files.get(&file.name).is_none_or(|now| now.id != Some(file.id));
    let outside = |file: &&KeptFile| listing.is_some_and(|l| held_here(l, file));
    json!({
        "bytes": kept.files.iter().map(|file| file.len).sum::<u64>(),
        "outside": kept.files.iter().filter(outside).map(|file| file.len).sum::<u64>(),
    })
}

// ------------ When ------------
// Files go back before every Peebify launch and every compile, are kept after a complete compile and once a closed
// game has settled, and are let go on a new driver or card, or a Clear.
impl ShaderService {
    // Puts the game's kept files back in the cache before a launch or compile, off the async threads.
    pub(super) async fn put_back(self: &Arc<Self>, game_id: &str) {
        let id = game_id.to_string();
        self.blocking(move |service| service.put_back_now(&id)).await;
    }

    // Keeps the game's cache files aside after a complete compile, off the async threads.
    pub(super) async fn keep_aside(self: &Arc<Self>, game_id: &str) {
        let id = game_id.to_string();
        self.blocking(move |service| service.keep_now(&id)).await;
    }

    // Keeps the game's cache files aside once its closed session has settled, without waiting for it.
    pub(super) fn keep_after_session(&self, game_id: &str) {
        let (app, id) = (self.app.clone(), game_id.to_string());
        host::spawn(async move {
            tokio::time::sleep(RECORD_SETTLE).await;
            super::service(&app).keep_aside(&id).await;
        });
    }

    // Lets go, in the background, the kept files of every game whose card or driver no longer fits them.
    pub(super) fn sweep_kept(&self) {
        let app = self.app.clone();
        host::spawn_blocking(move || {
            let service = super::service(&app);
            for id in game_profiles::shader_game_ids() {
                service.release_stale(id);
            }
        });
    }

    // Lets the game's kept files go when the card has no use for them or the driver changed.
    fn release_stale(&self, game_id: &str) {
        let _turn = turn();
        let dir = game_dir(&self.app, game_id);
        let mut kept = load(&dir);
        let Some(gpu) = self.gpu().filter(|_| !kept.files.is_empty()) else {
            return;
        };
        if let Some(why) = release_for(&gpu, &kept, None) {
            let_go(game_id, &dir, &mut kept, why);
        }
    }

    // Links the game's kept files back into the cache, first letting them go if they no longer fit.
    fn put_back_now(&self, game_id: &str) {
        let _turn = turn();
        let dir = game_dir(&self.app, game_id);
        let mut kept = load(&dir);
        let Some(gpu) = self.gpu().filter(|_| !kept.files.is_empty()) else {
            return;
        };
        let Some(cache) = Folder::AmdD3d12.path() else {
            return;
        };
        let listing = cache::list(&cache, Folder::AmdD3d12);
        if let Some(why) = release_for(&gpu, &kept, listing.as_ref()) {
            return let_go(game_id, &dir, &mut kept, why);
        }
        if !usable(&cache, &dir) {
            return;
        }
        let back = put_back(&cache, &dir.join(KEPT_DIR), &kept);
        if back > 0 {
            cache::forget_cache_used();
            log::info!("shaders: {game_id}: put {back} compiled files the AMD driver had removed back in its cache");
        }
    }

    // Keeps the game's Direct3D 12 cache files aside on AMD when the folders allow hard links.
    fn keep_now(&self, game_id: &str) {
        let _turn = turn();
        let Some(gpu) = self.gpu().filter(|gpu| gpu.caps().keep_aside) else {
            return;
        };
        let dir = game_dir(&self.app, game_id);
        let state = load_state(&dir);
        let api = api_for(&self.app, game_id, game_profiles::profile(game_id), &state);
        let Some(cache) = Folder::AmdD3d12.path().filter(|_| api == "dx12") else {
            return;
        };
        if !usable(&cache, &dir) {
            log::debug!("shaders: {game_id}: DxcCache isn't a plain folder on the data folder's drive, so none is kept");
            return;
        }
        let Some(listing) = cache::list(&cache, Folder::AmdD3d12) else {
            return;
        };
        let mut kept = load(&dir);
        if let Some(why) = release_for(&gpu, &kept, None) {
            let_go(game_id, &dir, &mut kept, why);
        }
        let others: Vec<GameState> = game_profiles::shader_game_ids()
            .filter(|id| *id != game_id)
            .map(|id| load_state(&game_dir(&self.app, id)))
            .collect();
        let own = own_keys(&state, &others);
        if own.is_empty() && kept.files.is_empty() {
            return;
        }
        if !gpu.driver_id.is_empty() {
            kept.driver = gpu.driver_id.clone();
        }
        let held = keep(&cache, &dir.join(KEPT_DIR), &listing, &own, &mut kept);
        save(&dir, &kept);
        let bytes: u64 = kept.files.iter().map(|file| file.len).sum();
        log::info!("shaders: {game_id}: {} compiled files ({bytes} bytes) are kept aside", kept.files.len());
        note_held(game_id, &held);
    }
}

// ------------ Which Key A Game Uses On AMD ------------
// AMD keys a D3D12 app by FNV-1a-32 of its launched exe name (or a profile or AGS app name); DxcCache listed around a
// launch proves which candidate key grew, and the warm is staged under the proven name, else the launched one.

const FNV_BASIS: u32 = 0x811C_9DC5;
const FNV_PRIME: u32 = 0x0100_0193;

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub(in crate::backend::shaders) struct GameKey {
    pub(in crate::backend::shaders) key: String,
    pub(in crate::backend::shaders) name: String,
    pub(in crate::backend::shaders) ags: bool,
    #[serde(default)]
    pub(in crate::backend::shaders) reachable: bool,
}

// Returns the AMD DxcCache key for an exe or app name, its FNV-1a-32 hash.
pub(in crate::backend::shaders) fn name_key(name: &str) -> String {
    let bytes = name.encode_utf16().flat_map(u16::to_le_bytes);
    let hash = bytes.fold(FNV_BASIS, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(FNV_PRIME));
    format!("dxc:{hash:08x}")
}

// Tells whether the driver's cache keys depend on the exe name's case.
pub(super) fn keys_by_case(caps: Caps) -> bool {
    caps.key_case_sensitive && caps.cache_files_named
}

// Returns an Unreal game's project name, the folder above its Binaries folder.
pub(super) fn project_name(exe: &Path) -> Option<String> {
    let binaries = |dir: &&Path| dir.file_name().is_some_and(|name| name.eq_ignore_ascii_case("Binaries"));
    let binaries = exe.parent()?.ancestors().find(binaries)?;
    binaries.parent()?.file_name().map(|name| name.to_string_lossy().into_owned())
}

// Builds the distinct candidate keys for a game's exe names and its AGS app name.
pub(super) fn candidates(names: &[&str], ags: Option<&str>) -> Vec<GameKey> {
    let mut found: Vec<GameKey> = Vec::new();
    let named = names.iter().map(|name| (*name, false)).chain(ags.map(|app| (app, true)));
    for (name, ags) in named.filter(|(name, _)| !name.is_empty()) {
        let key = name_key(name);
        if !found.iter().any(|known| known.key == key) {
            found.push(GameKey { key, name: name.to_string(), ags, reachable: false });
        }
    }
    found
}

// Returns the candidate key whose files a launch made or grew the most, or nothing if none moved.
pub(super) fn evidence(before: &Listing, after: &Listing, candidates: &[GameKey]) -> Option<GameKey> {
    let mut best: Option<((bool, u64), &GameKey)> = None;
    for candidate in candidates {
        let (mut made, mut grown) = (false, 0);
        for (name, file) in after.files.iter().filter(|(name, _)| after.key(name).as_deref() == Some(&candidate.key)) {
            match before.files.get(name) {
                None => made = true,
                Some(was) => grown += file.len.saturating_sub(was.len),
            }
        }
        let score = (made, grown);
        if (made || grown > 0) && best.is_none_or(|(top, _)| score > top) {
            best = Some((score, candidate));
        }
    }
    best.map(|(_, candidate)| candidate.clone())
}

// Returns a proven exe-name key's name when it matches the exe on disk, ignoring case.
fn proven_name<'a>(key: Option<&'a GameKey>, on_disk: &str) -> Option<&'a str> {
    let proven = key.filter(|key| !key.ags).map(|key| key.name.as_str());
    proven.filter(|name| name.eq_ignore_ascii_case(on_disk))
}

// Returns the name to stage a warm under, the proven one first, then the launched, then the exe's.
pub(super) fn staging_name(state: &GameState, passed: Option<&str>, on_disk: &str) -> String {
    let same = |name: &&str| name.eq_ignore_ascii_case(on_disk);
    let launched = Some(state.launched_name.as_str()).filter(same);
    let proven = proven_name(state.game_key.as_ref(), on_disk);
    proven.or(launched).or(passed.filter(same)).unwrap_or(on_disk).to_string()
}

// Tells whether a compile run under this exe and AGS app name fills the given key.
pub(in crate::backend::shaders) fn fills(key: &GameKey, exe_name: &str, ags: &str) -> bool {
    match key.ags {
        true => ags == key.name,
        false => ags.is_empty() && exe_name == key.name,
    }
}

// Tells whether a compile can run under the name that fills the given key.
pub(super) fn reaches(key: &GameKey, on_disk: &str, ags: Option<&str>) -> bool {
    match key.ags {
        true => ags == Some(key.name.as_str()),
        false => proven_name(Some(key), on_disk).is_some(),
    }
}

// Returns the running game's exe name as written, preferring the process with the given id.
pub(super) fn launched_name(processes: &[(String, u32, u32)], pid: Option<u32>, client: &str) -> Option<String> {
    let named = |(name, ..): &&(String, u32, u32)| name.eq_ignore_ascii_case(client);
    let by_pid = processes.iter().filter(named).find(|(_, id, _)| Some(*id) == pid);
    by_pid.or_else(|| processes.iter().find(named)).map(|(name, ..)| name.clone())
}

// Returns the exe file name a game's profile launches.
fn launched_file(root: &Path, profile: &Value) -> Option<String> {
    let (exe, _) = game_profiles::resolve_launch(root, profile);
    exe.file_name().map(|name| name.to_string_lossy().into_owned())
}

// Returns the exe name a compile is staged under, matching case where the driver's keys need it.
pub(in crate::backend::shaders) fn warm_name(
    caps: Caps,
    state: &GameState,
    root: &Path,
    game_id: &str,
    on_disk: &str,
) -> String {
    match keys_by_case(caps) {
        true => staging_name(state, launched_file(root, game_profiles::profile(game_id)).as_deref(), on_disk),
        false => on_disk.to_string(),
    }
}

static PROFILE_KEYS: Mutex<Option<BTreeSet<String>>> = Mutex::new(None);

// Logs once per game when an AMD launch filled a key no exe or AGS name explains.
pub(in crate::backend::shaders) fn note_profile_key(
    game_id: &str,
    folder: Option<Folder>,
    names: [&str; 2],
    learned: &BTreeSet<String>,
) {
    let own: Vec<String> = names.iter().filter(|name| !name.is_empty()).map(|name| name_key(name)).collect();
    let other = learned.iter().find(|key| !own.contains(key));
    let expected = own.iter().any(|key| learned.contains(key));
    let Some(other) = other.filter(|_| folder == Some(Folder::AmdD3d12) && !expected) else {
        return;
    };
    if locked(&PROFILE_KEYS).get_or_insert_default().insert(game_id.to_string()) {
        let exe_name = names[0];
        log::info!(
            "shaders: {game_id}: the AMD driver filled key {other}, not the hash of {exe_name} or its AGS app, so a \
             driver app profile names it and the exe name's case doesn't matter"
        );
    }
}

impl ShaderService {
    // Saves the exe name a launched game runs as, in the background, where cache keys depend on case.
    pub(in crate::backend::shaders) fn note_launched(&self, game_id: &str, pid: Option<u32>) {
        if game_profiles::shader_profile(game_profiles::profile(game_id)).is_none() {
            return;
        }
        let (app, id) = (self.app.clone(), game_id.to_string());
        host::spawn_blocking(move || {
            if !super::service(&app).gpu().is_some_and(|gpu| keys_by_case(gpu.caps())) {
                return;
            }
            let client = game_profiles::client_process_name(game_profiles::profile(&id));
            let Some(name) = launched_name(&list_processes(), pid, client) else {
                return;
            };
            let _ = update_state(&game_dir(&app, &id), |state| {
                if state.launched_name != name {
                    log::info!("shaders: {id} runs as {name}, so its compiles are staged under that name");
                    state.launched_name = name;
                }
            });
        });
    }

    // Returns the AMD DxcCache folder for a game when key learning applies to it, else nothing.
    fn key_folder(&self, game_id: &str) -> Option<Folder> {
        let gpu = self.gpu().filter(|gpu| keys_by_case(gpu.caps()))?;
        let state = load_state(&game_dir(&self.app, game_id));
        let api = api_for(&self.app, game_id, game_profiles::profile(game_id), &state);
        folder(gpu.vendor, &api).filter(|folder| *folder == Folder::AmdD3d12)
    }

    // Lists a game's AMD cache folder before launch so its key can be learned after the session.
    pub(in crate::backend::shaders) async fn list_before_launch(self: &Arc<Self>, game_id: &str) {
        let id = game_id.to_string();
        let listed = self
            .blocking(move |service| {
                let saving = service.inner.lock().exiting.contains_key(&id);
                service.key_folder(&id).filter(|_| !saving).and_then(|folder| list(&folder.path()?, folder))
            })
            .await
            .flatten();
        let mut inner = self.inner.lock();
        match listed {
            Some(listing) => inner.launch_listing.insert(game_id.to_string(), Arc::new(listing)),
            None => inner.launch_listing.remove(game_id),
        };
    }

    // Learns which AMD key a game used, a short while after its session ended.
    pub(in crate::backend::shaders) fn learn_game_key(&self, game_id: &str) {
        let Some(before) = self.inner.lock().launch_listing.remove(game_id) else {
            return;
        };
        let (app, id) = (self.app.clone(), game_id.to_string());
        host::spawn(async move {
            tokio::time::sleep(RECORD_SETTLE).await;
            let service = super::service(&app);
            let Ok((root, exe, on_disk)) = service.locate(&id).await else {
                return;
            };
            service.blocking(move |service| service.settle_game_key(&id, &before, &root, &exe, &on_disk)).await;
        });
    }

    // Compares the cache before and after a session and saves the key the game proved it uses.
    fn settle_game_key(&self, game_id: &str, before: &Listing, root: &Path, exe: &Path, on_disk: &str) {
        let Some(after) = before.folder.and_then(|folder| list(&folder.path()?, folder)) else {
            return;
        };
        let profile = game_profiles::profile(game_id);
        let unreal = game_profiles::shader_profile(profile).is_some_and(|shaders| shaders.engine == Engine::Unreal);
        let project = unreal.then(|| project_name(exe)).flatten();
        let passed = launched_file(root, profile).unwrap_or_default();
        let dir = game_dir(&self.app, game_id);
        let state = load_state(&dir);
        let client = game_profiles::client_process_name(profile);
        let names = [state.launched_name.as_str(), on_disk, client, passed.as_str()];
        let Some(mut found) = evidence(before, &after, &candidates(&names, project.as_deref())) else {
            log::debug!("shaders: {game_id}'s session added nothing to a key Peebify knows, so its key stays");
            return;
        };
        let api = api_for(&self.app, game_id, profile, &state);
        let shipped = warm::shipped_ags;
        let ags = self.gpu().and_then(|gpu| warm::ags_for(gpu.caps(), &api, Some(&found), exe, unreal, shipped));
        found.reachable = reaches(&found, on_disk, ags.as_ref().map(|ags| ags.app.as_str()));
        if state.game_key.as_ref() == Some(&found) {
            return;
        }
        if state.game_key.as_ref().is_none_or(|was| was.key != found.key) {
            let from = if found.ags { "its AGS app name" } else { "its exe name" };
            log::info!("shaders: {game_id} keeps its AMD shader cache under {} ({from} {})", found.key, found.name);
        }
        if !found.reachable {
            log::info!("shaders: {game_id}: a compile can't run under {}, so it fills another key", found.name);
        }
        let _ = update_state(&dir, |state| state.game_key = Some(found));
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use peebify_helpers::shaders::d3d12::{self as d12, ComputePso};

    use crate::backend::shaders::cache::{loss, CacheLoss, WarmedFile};
    use crate::backend::shaders::gpu::{self, Vendor};

    use super::{GameKey, *};

    // ------------ Careful Compile Tests ------------

    fn compute(shader: u8, root: u8) -> Record<'static> {
        Record::Compute12(ComputePso { root_signature: [root; 20], shader: [shader; 20], node_mask: 0, flags: 0 })
    }

    fn graphics(vs: u8, ps: u8, root: u8, topology: u32) -> Record<'static> {
        Record::Graphics12(Box::new(d12::GraphicsPso {
            root_signature: [root; 20],
            shaders: [[vs; 20], [ps; 20], d12::NONE, d12::NONE, d12::NONE],
            blend: d12::default_blend(),
            sample_mask: u32::MAX,
            rasterizer: d12::default_rasterizer(),
            depth_stencil: d12::default_depth_stencil(),
            input: Vec::new(),
            ib_strip_cut: 0,
            topology,
            num_render_targets: 1,
            rtv_formats: [28, 0, 0, 0, 0, 0, 0, 0],
            dsv_format: 0,
            sample_count: 1,
            sample_quality: 0,
            node_mask: 0,
            flags: 0,
        }))
    }

    #[test]
    fn a_shader_set_is_the_stages_and_shaders_sorted_without_the_root_signature() {
        assert_eq!(shader_set(&graphics(7, 3, 1, 3)), vec![(0, [7; 20]), (1, [3; 20])]);
        assert_eq!(shader_set(&graphics(7, 3, 2, 4)), shader_set(&graphics(7, 3, 1, 3)), "state and root aside");
        assert_ne!(shader_set(&graphics(3, 7, 1, 3)), shader_set(&graphics(7, 3, 1, 3)), "the stage counts");
        assert_eq!(shader_set(&compute(4, 1)), vec![(5, [4; 20])]);
    }

    #[test]
    fn siblings_spread_over_the_passes_and_a_set_of_more_than_32_wraps_to_the_first() {
        let items = [graphics(1, 2, 1, 3), graphics(1, 2, 1, 4), compute(9, 1), graphics(1, 2, 2, 3), compute(8, 1)];
        assert_eq!(passes(&items), vec![vec![0, 2, 4], vec![1], vec![3]], "the k-th item of a set goes to pass k");
        let many: Vec<Record> = (0..34u8).map(|root| compute(5, root)).chain([compute(6, 0)]).collect();
        let split = passes(&many);
        assert_eq!(split.len(), PASSES);
        assert_eq!(split[0], vec![0, 32, 34], "the 33rd sibling wraps to the first pass");
        assert_eq!(split[1], vec![1, 33]);
        assert!(split[2..].iter().all(|pass| pass.len() == 1));
        assert!(passes(&[]).is_empty());
    }

    #[test]
    fn progress_counts_every_pass_and_a_stopped_compile_goes_on_inside_its_pass() {
        let passes = vec![vec![0, 2, 4], vec![1, 3], vec![5]];
        let settled = |done: &'static [usize]| move |at: usize| done.contains(&at);
        assert_eq!(next_pass(&passes, settled(&[])), Some((0, vec![0, 2, 4])));
        assert_eq!(settled_count(6, settled(&[])), 0);
        assert_eq!(next_pass(&passes, settled(&[0, 2, 4])), Some((1, vec![1, 3])), "the first pass is done");
        assert_eq!(settled_count(6, settled(&[0, 2, 4])), 3, "a run of the second pass starts at 3 of 6");
        assert_eq!(next_pass(&passes, settled(&[0, 2, 4, 1])), Some((1, vec![3])), "it goes on inside its pass");
        assert_eq!(settled_count(6, settled(&[0, 2, 4, 1])), 4);
        assert_eq!(next_pass(&passes, settled(&[0, 2, 4, 3, 1, 5])), None);
        assert_eq!(next_pass(&passes, settled(&[0, 2, 4, 1, 3])), Some((2, vec![5])));
    }

    #[test]
    fn a_run_settles_what_was_created_refused_or_cant_be_built_and_sets_hung_ones_aside() {
        let written = [[1u8; 20], [2; 20], [3; 20], [4; 20], [5; 20], [6; 20]];
        let states = [State::Created, State::Refused, State::Unbuildable, State::Hung, State::Left, State::Suspect];
        let (settled, hung) = settle(&states.map(|s| s as u8), &written);
        assert_eq!((settled, hung), (written[..3].to_vec(), vec![written[3]]));
        let (crashed, skipped, done) = (HashSet::from([[7u8; 20]]), HashSet::new(), HashSet::from([[1u8; 20]]));
        assert!(gone(&[7; 20], [&done, &crashed, &skipped]) && gone(&[1; 20], [&done, &crashed, &skipped]));
        assert!(!gone(&[2; 20], [&done, &crashed, &skipped]));
    }

    #[test]
    fn a_careful_run_settles_a_created_item_only_once_the_driver_confirmed_it_saved() {
        let written = [[1u8; 20], [2; 20], [3; 20]];
        let mut states = [State::Created, State::Unsupported, State::Created].map(|s| s as u8);
        warm::cap_states(&mut states, 2);
        assert_eq!(settle(&states, &written), (written[..2].to_vec(), Vec::new()), "the third is made again");
    }

    #[test]
    fn a_crashed_compile_of_a_compiled_game_owes_one_careful_compile_for_its_driver_and_build() {
        let compiled = || GameState {
            driver: "d".into(),
            print: "p".into(),
            last: Some(Default::default()),
            ..GameState::default()
        };
        let mut state = compiled();
        settle_careful(&mut state, false, true, true);
        assert!(state.careful_owed && state.careful_mark == "d|p");
        settle_careful(&mut state, true, false, false);
        assert!(state.careful_owed, "a stopped careful compile goes on next time");
        settle_careful(&mut state, true, true, true);
        assert!(!state.careful_owed, "it ended, so nothing more is owed even though it crashed too");
        settle_careful(&mut state, false, true, true);
        assert!(!state.careful_owed, "the same driver and build never owe a second one");
        state.driver = "e".into();
        settle_careful(&mut state, false, true, true);
        assert!(state.careful_owed, "a new driver may");
        let mut first = GameState { last: None, ..compiled() };
        settle_careful(&mut first, false, true, true);
        assert!(!first.careful_owed, "a game never compiled carries on with a plain compile");
        let mut fine = compiled();
        settle_careful(&mut fine, false, true, false);
        assert!(!fine.careful_owed, "a healthy compile never turns careful");
        assert!(crash_code(Code::DriverHung) && crash_code(Code::CompilerCrashed) && !crash_code(Code::PlanTime));
    }

    #[test]
    fn only_a_direct3d_12_game_on_a_card_that_compiles_carefully_takes_one_on_at_most_4_workers() {
        assert!(careful_fits(gpu::caps(Vendor::Amd), "dx12"));
        assert!(!careful_fits(gpu::caps(Vendor::Amd), "dx11"));
        assert!(!careful_fits(gpu::caps(Vendor::Nvidia), "dx12"), "NVIDIA has no careful compile");
        assert!(!careful_fits(gpu::caps(Vendor::Intel), "dx12"));
        assert_eq!((careful_threads(30), careful_threads(3), careful_threads(0)), (4, 3, 1));
    }

    #[test]
    fn a_careful_compile_is_estimated_at_67_pipelines_a_second_for_what_it_hasnt_settled() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-careful-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = GameState::default();
        assert_eq!(careful_secs(&dir, &state, 670), Some(10.0));
        let settled: HashSet<Key> = (0..67u8).map(|n| [n; 20]).collect();
        save_keys(&dir.join(CAREFUL_FILE), "d|game.exe|dx12", &settled).unwrap();
        assert_eq!(careful_secs(&dir, &state, 670), Some(9.0));
        assert_eq!(careful_secs(&dir, &state, 0), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------ Kept Cache Files Tests ------------

    const A: &str = "1a2b3c4d.1.2.3.0.parc";
    const B: &str = "1a2b3c4d.1.2.3.1.parc";
    const OTHER: &str = "99.1.2.3.0.parc";

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-kept-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("DxcCache")).unwrap();
        std::fs::create_dir_all(dir.join("game")).unwrap();
        dir
    }

    fn listed(cache: &Path) -> Listing {
        cache::list(cache, Folder::AmdD3d12).unwrap()
    }

    fn own() -> BTreeSet<String> {
        ["dxc:1a2b3c4d".to_string()].into()
    }

    fn amd(driver: &str) -> Gpu {
        Gpu {
            vendor: Vendor::Amd,
            name: "Radeon".into(),
            luid: 1,
            ids: (0x1002, 0x744c, 0),
            memory: 0,
            driver_id: driver.into(),
            driver_version: String::new(),
        }
    }

    #[test]
    fn a_kept_file_goes_back_as_the_same_file_and_never_over_a_name_that_is_there() {
        let dir = temp_dir("back");
        let (cache, kept_dir) = (dir.join("DxcCache"), dir.join("game").join(KEPT_DIR));
        std::fs::write(cache.join(A), vec![1; 4096]).unwrap();
        std::fs::write(cache.join(B), vec![2; 2048]).unwrap();
        std::fs::write(cache.join(OTHER), vec![3; 1024]).unwrap();
        let mut kept = Kept::default();
        let held = keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        assert_eq!((held.count, kept.files.len()), (0, 2), "another app's file isn't kept");
        let id = cache::file_id(&cache.join(A)).unwrap();
        assert_eq!(kept.files.iter().find(|file| file.name == A).map(|file| (file.id, file.len)), Some((id, 4096)));
        std::fs::remove_file(cache.join(A)).unwrap();
        std::fs::remove_file(cache.join(B)).unwrap();
        std::fs::write(cache.join(B), vec![9; 16]).unwrap();
        assert_eq!(put_back(&cache, &kept_dir, &kept), 1, "only the name that is gone");
        assert_eq!(cache::file_id(&cache.join(A)), Some(id), "the same file, so the compile stays on record");
        assert_eq!(std::fs::read(cache.join(B)).unwrap(), vec![9; 16], "a name that is there is never replaced");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_made_again_replaces_its_link_and_a_link_someone_else_made_is_left_alone() {
        let dir = temp_dir("again");
        let (cache, kept_dir) = (dir.join("DxcCache"), dir.join("game").join(KEPT_DIR));
        std::fs::write(cache.join(A), vec![1; 4096]).unwrap();
        let mut kept = Kept::default();
        keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        assert_eq!(kept.files.len(), 1);
        std::fs::remove_file(cache.join(A)).unwrap();
        std::fs::remove_file(kept_dir.join(A)).unwrap();
        std::fs::write(kept_dir.join(A), b"not ours").unwrap();
        std::fs::write(cache.join(A), vec![2; 8192]).unwrap();
        keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        assert!(kept.files.is_empty(), "the stale record goes, and a file Peebify didn't link isn't replaced");
        assert_eq!(std::fs::read(kept_dir.join(A)).unwrap(), b"not ours");
        std::fs::remove_file(kept_dir.join(A)).unwrap();
        keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        std::fs::remove_file(cache.join(A)).unwrap();
        std::fs::write(cache.join(A), vec![3; 100]).unwrap();
        keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        let again = cache::file_id(&cache.join(A)).unwrap();
        assert_eq!(kept.files.iter().map(|file| (file.id, file.len)).collect::<Vec<_>>(), vec![(again, 100)]);
        assert_eq!(cache::file_id(&kept_dir.join(A)), Some(again), "the link follows the file made again");
        keep(&cache, &kept_dir, &listed(&cache), &BTreeSet::new(), &mut kept);
        assert!(kept.files.is_empty() && !kept_dir.join(A).exists(), "a key that is no longer the game's goes");
        assert!(cache.join(A).exists(), "the driver's own file is never touched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reset_cache_a_new_driver_or_the_setting_turned_off_let_the_links_go() {
        let dir = temp_dir("release");
        let (cache, kept_dir) = (dir.join("DxcCache"), dir.join("game").join(KEPT_DIR));
        std::fs::write(cache.join(A), vec![1; 4096]).unwrap();
        let mut kept = Kept { driver: "d".into(), ..Kept::default() };
        keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        let caps = gpu::caps(Vendor::Amd);
        let present = listed(&cache);
        assert_eq!(release_for(&amd("d"), &kept, Some(&present)), None, "its file is still there");
        assert_eq!(release_for(&amd(""), &kept, None), None, "a driver that can't be read is the same one");
        assert_eq!(release_for(&amd("e"), &kept, None), Some(Release::Driver));
        let nvidia = Gpu { vendor: Vendor::Nvidia, ..amd("d") };
        assert_eq!(release_for(&nvidia, &kept, None), Some(Release::Card));
        std::fs::remove_file(cache.join(A)).unwrap();
        let reset = listed(&cache);
        assert!(was_reset(&kept, &reset, caps), "none of its files left and the cache far under its cap");
        assert_eq!(release_for(&amd("d"), &kept, Some(&reset)), Some(Release::Reset));
        let evicted = Listing { total: 16 << 30, ..reset.clone() };
        assert!(!was_reset(&kept, &evicted, caps), "an eviction leaves the cache just under its cap");
        let held = release(&kept_dir, &mut kept);
        assert_eq!((held.count, kept.files.len()), (0, 0));
        assert!(!kept_dir.join(A).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn links_need_a_real_cache_folder_on_the_data_folders_volume() {
        let dir = temp_dir("usable");
        let (cache, data) = (dir.join("DxcCache"), dir.join("game"));
        assert!(usable(&cache, &data));
        let target = dir.join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        let junction = dir.join("Linked");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&target)
            .output()
            .is_ok_and(|out| out.status.success());
        if made {
            assert!(!usable(&junction, &data), "a junction on the folder");
            std::fs::create_dir_all(junction.join("DxcCache")).unwrap();
            assert!(!usable(&junction.join("DxcCache"), &data), "a junction above it");
            let _ = std::fs::remove_dir(&junction);
        }
        assert!(!usable(&dir.join("missing"), &data));
        assert!(!fits(true, Some(1), Some(2)), "another volume");
        assert!(!fits(true, None, None) && !fits(false, Some(1), Some(1)) && fits(true, Some(1), Some(1)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_kept_aside_as_the_same_file_is_not_trimmed() {
        let dir = temp_dir("trimmed");
        let (cache, kept_dir) = (dir.join("DxcCache"), dir.join("game").join(KEPT_DIR));
        std::fs::write(cache.join(A), vec![1; 4096]).unwrap();
        std::fs::write(cache.join(B), vec![2; 4096]).unwrap();
        let mut kept = Kept::default();
        keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        let warmed = |name: &str| WarmedFile {
            name: name.into(),
            len: 4096,
            used: None,
            created_ms: 0,
            id: cache::file_id(&cache.join(name)),
        };
        let state = GameState {
            api: "dx12".into(),
            warmed_files: vec![warmed(A), warmed(B)],
            warmed_at_ms: Some(i64::MAX),
            ..GameState::default()
        };
        std::fs::remove_file(cache.join(A)).unwrap();
        let caps = gpu::caps(Vendor::Amd);
        let after = Listing { total: 16 << 30, ..listed(&cache) };
        assert_eq!(loss(&state, caps, None, Some(&after), 0), Some(CacheLoss::PartGone), "without what is kept");
        let seen = with_kept(&after, &kept, caps, |file| linked(&kept_dir, file)).unwrap();
        assert_eq!(loss(&state, caps, None, Some(&seen), 0), None, "kept aside as the same file");
        let reset = Listing { total: 0, files: Default::default(), ..after.clone() };
        assert!(with_kept(&reset, &kept, caps, |_| true).is_none(), "after a reset what is kept counts for nothing");
        let elsewhere = Listing { folder: Some(Folder::AmdD3d11), ..after.clone() };
        assert!(with_kept(&elsewhere, &kept, caps, |_| true).is_none(), "only DxcCache files are kept");
        save(&dir.join("game"), &kept);
        let shown = kept_json(&dir.join("game"), Some(&after));
        assert_eq!((shown["bytes"].as_u64(), shown["outside"].as_u64()), (Some(8192), Some(4096)), "what only the link holds");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_game_keeps_only_keys_no_other_game_holds_and_the_radeon_overlay_is_named() {
        let mine = GameState {
            cache_keys: ["dxc:00000001".to_string(), "dxc:00000002".to_string()].into(),
            game_key: Some(GameKey { key: "dxc:00000003".into(), name: "Client".into(), ags: true, reachable: true }),
            ..GameState::default()
        };
        let other = GameState { cache_keys: ["dxc:00000002".to_string()].into(), ..GameState::default() };
        let keys: Vec<String> = own_keys(&mine, &[other]).into_iter().collect();
        assert_eq!(keys, ["dxc:00000001", "dxc:00000003"]);
        assert_eq!(holder_name("amdrssrcext.exe"), "the Radeon overlay");
        assert_eq!(holder_name("Game.exe"), "Game.exe");
    }

    #[test]
    fn the_record_round_trips_and_an_empty_one_leaves_nothing_behind() {
        let dir = temp_dir("record");
        let game = dir.join("game");
        let kept = Kept { driver: "d".into(), files: vec![KeptFile { name: A.into(), id: (7, 9), len: 3 }] };
        save(&game, &kept);
        assert_eq!(load(&game), kept);
        std::fs::create_dir_all(game.join(KEPT_DIR)).unwrap();
        save(&game, &Kept::default());
        assert!(!game.join(KEPT_FILE).exists() && !game.join(KEPT_DIR).exists());
        assert_eq!(load(&game), Kept::default());
        assert_eq!(kept_json(&game, None), Value::Null);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
