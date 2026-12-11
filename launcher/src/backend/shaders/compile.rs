// ------------ Shader Compile Jobs ------------
// The scan and compile jobs the service runs, a compile driving the warm helper and counting what each item became.
// A compile runs again past a pipeline that crashes or hangs the driver, or runs out of memory, from the first pack.

use std::collections::{BTreeSet, HashSet};
use std::ffi::c_void;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use peebify_helpers::shaders::pack::{Key, Record};
use peebify_helpers::shaders::pe;
use peebify_helpers::shaders::warm_states::{Reason, State};
use serde_json::Value;
use tokio::task::JoinHandle;
use windows_sys::Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH;
use windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES;

use crate::backend::library::game_profiles::{self, Engine};
use crate::backend::shaders::cache::{created_ms, folder, is_directx, profile_api, Folder, SHARE_ALL};
use crate::backend::shaders::cloud::{fetch_for_compile, game_version};
use crate::backend::shaders::gpu::{self, Caps, Vendor};
use crate::backend::shaders::jobs::{Code, Failure, Outcome, ScanCounts, Source};
use crate::backend::shaders::library::{self, Library, ScanReport, SHARED_FILE};
use crate::backend::shaders::plan::{
    self, extend_units, keep_plan, pack_stamps, plan_stamp, planned_units, save_plan, sweep_covered, to_compile_covered,
    trim_to_plan, PlanBudget, PlanStop, PlanTarget, LEARN_BEFORE_LAUNCH,
};
use crate::backend::shaders::status::{
    failed_identity, failure_mark, game_dir, has_file_reader, kept_stamp, known_driver, load_failed, load_state,
    load_warmed, ray_tracing_on, record_leg, same_target, save_failed, save_warmed, scan_found, shared_on,
    target_identity, update_state, with_ags, Counts, FailedKeys, GameState, Print, PsoFile, ScanRecord, Support,
    Unsupported, CRASHED_FILE, FAILED_FILE, WARMED_FILE,
};
use crate::backend::shaders::warm::{
    self, add_leg, after_run, blame, crashed_for, ending, gave_up, hex, leading, measured, memory_budget_mb, order_leg,
    probe_failed, probe_order, rate_for, reset_pause, skip_hung, threads_for, without_probed, workers, AfterRun,
    ColdRun, Ended, Next, Probed, Slow, Tally, Target, Tries, Warm, WarmEnd, ADAPTER_CHANGED, AGS_DLL, ORDER_FILE,
    PACK_FILE, STATES_FILE,
};
use crate::backend::shaders::{cache, d3dscache, unity, Phase, ShaderService, QUICK_LIMIT_SECS};
use crate::backend::system::{fs_util, host};

pub(super) const SHOW_AFTER_SECS: f64 = 1.5;
const YIELD_CHECK_EVERY: Duration = Duration::from_secs(1);
const FIRST_REFUSED: usize = 20;
pub(super) const CRASHED: &str = "the shader compiler closed partway";
const NO_DATA: &str = "the game's data folder wasn't found";
const NO_PSO: &str = "the game hasn't made its Vulkan pipeline cache file yet, so it needs one run first";
const RETRY: &str = "|retry";

// ------------ Finding The Game ------------
// The client exe on disk, and the name its compile is staged under: on a card whose cache key tells case apart, the
// name the game runs as (cache.rs).
impl ShaderService {
    // Finds a game's install folder, client exe and the exe's file name, or why it isn't installed.
    pub(super) async fn locate(&self, game_id: &str) -> Result<(PathBuf, PathBuf, String), Unsupported> {
        let profile = game_profiles::profile(game_id);
        let state = self.app.backend();
        let root = state
            .game
            .resolve_install_root(game_id, profile)
            .await
            .ok_or(Unsupported::NotInstalled)?;
        let exe = client_exe(&root, profile).ok_or(Unsupported::NotInstalled)?;
        let exe_name = exe
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .ok_or(Unsupported::NotInstalled)?;
        Ok((root, exe, exe_name))
    }

    // Works out what a game compiles for: its exe, staged name, graphics API, card, driver and AGS app.
    pub(super) async fn target(&self, game_id: &str) -> Result<Target, Unsupported> {
        let Support { api, dir, state, verdict, ray_tracing, .. } = self.support_of(game_id);
        verdict?;
        let mut gpu = self.gpu_now().ok_or(Unsupported::Gpu)?;
        gpu.driver_id = known_driver(&gpu, &state);
        let (root, exe, on_disk) = self.locate(game_id).await?;
        let exe_name = super::amd::warm_name(gpu.caps(), &state, &root, game_id, &on_disk);
        if exe_name != on_disk {
            log::info!("shaders: {game_id}: the compiler is staged as {exe_name}, the name the game runs as");
        }
        let shaders = game_profiles::shader_profile(game_profiles::profile(game_id));
        let unreal = shaders.is_some_and(|shaders| shaders.engine == Engine::Unreal);
        let shipped = warm::shipped_ags;
        let ags = warm::ags_for(gpu.caps(), &api, state.game_key.as_ref(), &exe, unreal, shipped);
        if let (None, Some(app)) = (&ags, warm::ags_app(gpu.caps(), &api, state.game_key.as_ref())) {
            log::warn!(
                "shaders: {game_id} keeps its cache under its AGS app name {app}, but the {AGS_DLL} Peebify ships is \
                 missing or changed, so the compile fills its exe name's cache"
            );
        }
        Ok(Target { root, exe, exe_name, api, gpu, dir, ags, ray_tracing })
    }
}

// ------------ Scanning ------------
// Notes the game's last run and build, reads its data folder's candidate files and keeps the library, notes, findings,
// fingerprint and plan, compiling nothing; unreadable files are logged and a read error leaves the scan to be redone.

// Builds the saved scan record from a scan report, marking the fingerprint for a redo after read errors.
pub(super) fn scan_record(report: &ScanReport, fingerprint: String) -> ScanRecord {
    ScanRecord {
        at_ms: crate::backend::now_ms(),
        files: report.files,
        files_with_shaders: report.with_shaders,
        unreadable: report.unreadable,
        groups: report.objects,
        blobs: report.containers,
        fingerprint: if report.failed > 0 { format!("{fingerprint}{RETRY}") } else { fingerprint },
    }
}

// Returns the plan budget for a job, the background one or the one that learns before a launch.
fn plan_budget(background: bool, cancel: &AtomicBool) -> PlanBudget<'_> {
    if background {
        return PlanBudget::background(cancel);
    }
    let mut budget = PlanBudget::new(cancel);
    budget.learn = LEARN_BEFORE_LAUNCH;
    budget
}

// Returns the counts a finished scan shows.
pub(super) fn scan_counts(report: &ScanReport) -> ScanCounts {
    ScanCounts {
        files: report.files,
        with_shaders: report.with_shaders,
        blobs: report.containers,
        unreadable: report.unreadable,
    }
}

impl ShaderService {
    // Scans a game's data folder and keeps its library and plan without compiling anything.
    pub(super) async fn scan(self: &Arc<Self>, game_id: &str, cancel: &Arc<AtomicBool>) -> Outcome {
        let profile = game_profiles::profile(game_id);
        if !game_profiles::shader_profile(profile).is_some_and(|s| has_file_reader(s.engine)) {
            return Outcome::Unsupported(Unsupported::Game);
        }
        self.note_last_run(game_id).await;
        let api = profile_api(&self.app, game_id, profile);
        if !is_directx(&api) {
            return Outcome::Unsupported(Unsupported::NotDirectX);
        }
        let (root, exe, on_disk) = match self.locate(game_id).await {
            Ok(found) => found,
            Err(reason) => return Outcome::Unsupported(reason),
        };
        let dir = game_dir(&self.app, game_id);
        let Some(data_dir) = unity::data_dir(&exe) else {
            return Outcome::failed(Code::DataFolderMissing, NO_DATA);
        };
        let state = load_state(&dir);
        let gpu = self.gpu();
        let driver = gpu.as_ref().map(|gpu| known_driver(gpu, &state)).unwrap_or_default();
        let vendor = gpu.as_ref().map_or(gpu::Vendor::Other, |gpu| gpu.vendor);
        let exe_name = gpu.as_ref().map_or_else(
            || on_disk.clone(),
            |gpu| super::amd::warm_name(gpu.caps(), &state, &root, game_id, &on_disk),
        );
        let identity = with_ags(target_identity(&driver, &exe_name, &api), &state.warmed_ags);
        let (files, version) = (state.shader_files, game_version(&self.app, game_id));
        let service = Arc::clone(self);
        let (scan_dir, scan_cancel, traced) = (dir.clone(), Arc::clone(cancel), ray_tracing_on(&self.app));
        let scanned = host::spawn_blocking(move || {
            at_background_priority(true, || {
                let before = Print::before(&exe, Some(&data_dir), files, version);
                let packs = pack_stamps(&scan_dir);
                let (library, report) = refresh_library(&scan_dir, Some(&data_dir), &scan_cancel, &service)
                    .map_err(|e| (Code::ReadFailed, e))?;
                let found = library.shader_files();
                let print = before.settled(&found);
                let to = PlanTarget { dir: &scan_dir, api: &api, identity: &identity, vendor, ray_tracing: traced };
                let kept = save_plan(&library, &to, &packs, plan_budget(true, &scan_cancel), |state| {
                    state.shaders = report.containers;
                    state.shader_files = found.into_iter().map(|(name, _)| name).collect();
                    state.scan = Some(scan_record(&report, print));
                })
                .map_err(|e| (Code::PackWrite, e))?;
                Ok((report, kept))
            })
        })
        .await;
        if let Ok(Ok((report, _))) = &scanned {
            report.log_skipped(game_id);
        }
        match scanned {
            Ok(Ok((_, Err(PlanStop::Cancelled)))) => Outcome::Stopped,
            Ok(Ok((report, _))) => Outcome::Scanned(scan_counts(&report)),
            Ok(Err(_)) if cancel.load(Ordering::Acquire) => Outcome::Stopped,
            Ok(Err((code, e))) => Outcome::failed(code, e),
            Err(e) => Outcome::failed(Code::Other, e.to_string()),
        }
    }
}

// ------------ Compiling ------------
// Plans what this target hasn't compiled, refused or crashed on and warms it while the exe isn't running; a lost cache
// starts over, a manual compile fetches shared shaders first, and where the driver may evict, runs count on completion.
impl ShaderService {
    // Compiles what a game hasn't compiled yet, running the warm helper again after crashes until done.
    pub(super) async fn compile(self: &Arc<Self>, game_id: &str, cancel: &Arc<AtomicBool>, quick: bool) -> Outcome {
        let target = match self.target(game_id).await {
            Ok(t) => t,
            Err(u) => return Outcome::Unsupported(u),
        };
        if self.held_for_card(game_id) {
            return Outcome::Stopped;
        }
        if without_pso(&target) {
            return Outcome::failed(Code::NoCacheFile, NO_PSO);
        }
        let unity_game =
            game_profiles::shader_profile(game_profiles::profile(game_id)).filter(|s| s.engine == Engine::Unity);
        let reads_files = || unity_game.is_some_and(|s| s.files || scan_found(&load_state(&target.dir)));
        let data_dir = match data_folder(unity_game.and_then(|_| unity::data_dir(&target.exe)), reads_files) {
            Ok(dir) => dir,
            Err(e) => return Outcome::Failed(e),
        };
        let active = self.inner.lock().active.as_ref().map(|a| (a.source, a.prelaunch));
        let (source, prelaunch) = active.unwrap_or((Source::Background, false));
        let fetched = fetch_for_compile(&self.app, game_id, cancel, asked_for(source, prelaunch)).await;
        let unplanned = |outcome: Outcome| {
            if fetched.entries > 0 {
                self.shared_arrived(game_id, fetched);
            }
            outcome
        };
        if cancel.load(Ordering::Acquire) {
            return unplanned(Outcome::Stopped);
        }
        let (files, version) = (load_state(&target.dir).shader_files, game_version(&self.app, game_id));
        let service = Arc::clone(self);
        let (dir, scan_cancel, api) = (target.dir.clone(), Arc::clone(cancel), target.api.clone());
        let (exe, vendor, read_dir) = (target.exe.clone(), target.gpu.vendor, data_dir.clone());
        let (background, traced) = (!prelaunch, target.ray_tracing);
        let scanned = host::spawn_blocking(move || {
            at_background_priority(background, || {
                let before = Print::before(&exe, read_dir.as_deref(), files, version);
                let packs = pack_stamps(&dir);
                let (library, report) = refresh_library(&dir, read_dir.as_deref(), &scan_cancel, &service)?;
                let mut budget = plan_budget(background, &scan_cancel);
                let planned = library.plan(&api, plan::sized_caps(&dir, gpu::caps(vendor)), traced, &mut budget);
                let found = library.shader_files();
                let read = (before.settled(&found), found, plan_stamp(&dir, &api, vendor, traced, &packs));
                Ok::<_, String>((library, planned, report, read))
            })
        })
        .await;
        let (library, planned, report, (print, found, stamp)) = match scanned {
            Ok(Ok(v)) => v,
            Ok(Err(_)) if cancel.load(Ordering::Acquire) => return unplanned(Outcome::Stopped),
            Ok(Err(e)) => return unplanned(Outcome::failed(Code::ReadFailed, e)),
            Err(e) => return unplanned(Outcome::failed(Code::Other, e.to_string())),
        };
        report.log_skipped(game_id);
        let (plan, recorded_only) = match planned {
            Ok(planned) => planned,
            Err(stop) => return unplanned(plan::stopped(stop)),
        };

        log::info!(
            "shaders: {game_id}: {} files checked ({} read again, {} unreadable), {} shaders, {} items planned ({})",
            report.files,
            report.read,
            report.unreadable,
            report.containers,
            plan.items.len(),
            plan.left_out.describe()
        );
        if plan.variants > 0 {
            log::info!(
                "shaders: {game_id}: {} shared pipelines left out for another texture filtering setting",
                plan.variants
            );
        }
        self.wait_for_warm_exit(game_id, Some(cancel)).await;
        d3dscache::wait_for_fold(game_id, cancel).await;
        if cancel.load(Ordering::Acquire) {
            return Outcome::Stopped;
        }
        let mut state = load_state(&target.dir);
        if let Some(game) = state.game_key.as_mut() {
            game.reachable = super::amd::fills(game, &target.exe_name, target.ags_app());
        }
        let mut marked = false;
        let save_compiled = |compiled: &GameState, marked: bool| {
            update_state(&target.dir, |fresh| take_compile_fields(fresh, compiled, marked))
        };
        let identity = target.identity();
        let caps = target.gpu.caps();
        let warmed_path = target.dir.join(WARMED_FILE);
        let saved = load_warmed(&warmed_path, &state);
        let same = saved.as_ref().is_some_and(|file| same_target(&file.identity, &identity, caps));
        let asked = self.inner.lock().active.as_ref().is_some_and(|a| asked_for(a.source, a.prelaunch));
        let loss = cache::cache_loss_async(game_id, &target.dir, &state, &target.gpu).await;
        let lost = loss.filter(|loss| cache::starts_over(*loss, asked));
        let fresh = !same || lost.is_some() || state.d3dscache.damaged;
        let rewrite = fresh || saved.as_ref().is_some_and(|file| file.legacy);
        if fresh {
            let why = match (&saved, lost) {
                (Some(_), Some(loss)) if same => loss.why(),
                (Some(_), None) if same => "the Windows shader cache its last compile wrote into was damaged",
                (Some(_), _) => "it was compiled for another driver, exe, graphics API or AGS app",
                (None, _) if warmed_path.exists() => "its saved compiled set couldn't be read",
                (None, _) => "nothing was compiled for it yet",
            };
            log::info!("shaders: {game_id} starts its compiled set over: {why}");
        }
        let (mut warmed, mut warmed_units, mut partial) = match saved.filter(|_| !fresh) {
            Some(file) => (file.items, file.units, file.partial),
            None => (HashSet::new(), HashSet::new(), HashSet::new()),
        };
        let evicts = cache::evicts(caps, target.gpu.vendor, &target.api);
        let failed_path = target.dir.join(FAILED_FILE);
        let owner = failed_identity(&identity);
        let mut failed = load_failed(&failed_path)
            .filter(|file| !fresh && same_target(&file.identity, &owner, caps))
            .unwrap_or_else(|| FailedKeys { identity: owner, ..FailedKeys::default() });
        let crashed_path = target.dir.join(CRASHED_FILE);
        let mut crashed = crashed_for(&crashed_path, &identity, caps);
        let (plan_keys, units_map) = planned_units(&plan.items, caps);
        let left_out = plan.left_out.total();
        let stamp = kept_stamp(stamp, prelaunch && recorded_only);
        if let Err(e) = keep_plan(&target.dir, &identity, &plan_keys, left_out, recorded_only, stamp, &mut state) {
            return Outcome::failed(Code::PackWrite, e);
        }
        state.driver = target.gpu.driver_id.clone();
        if !target.gpu.driver_version.is_empty() {
            state.driver_label = target.gpu.driver_version.clone();
        }
        cache::keep_keys(&mut state, &target.exe_name, target.ags_app(), caps);
        state.exe = target.exe_name.clone();
        state.warmed_ags = target.ags_app().to_string();
        state.api = target.api.clone();
        state.d3dscache.traced = plan.items.iter().any(|item| matches!(item, Record::State12(_)));
        state.shaders = report.containers;
        if data_dir.is_some() {
            state.shader_files = found.into_iter().map(|(name, _)| name).collect();
            state.scan = Some(scan_record(&report, print.clone()));
        }
        state.print = print;
        let grown_on_exit = self.inner.lock().exit_growth.remove(game_id).unwrap_or(0);
        if fresh {
            (state.complete_ms, state.d3dscache.damaged) = (None, false);
            state.cache_partial = 0;
            state.secs_partial = 0.0;
            state.created = Some(0);
            state.counts_partial = Counts::default();
            state.last = None;
            state.warmed_files.clear();
            state.warmed_at_ms = None;
            state.cold = Some(ColdRun::default());
        } else {
            state.cache_partial += grown_on_exit;
        }
        state.created.get_or_insert(warmed.len());
        let leftover = match target.saves_behind() {
            true => Vec::new(),
            false => warm::leftover_created(&target.dir, |owner| same_target(owner, &identity, caps)),
        };
        let recovered = add_created(&mut state, if evicts { &mut partial } else { &mut warmed }, leftover);
        if recovered > 0 {
            log::info!("shaders: {game_id}: keeps {recovered} items a compiler created before Peebify closed");
        }
        let trimmed = trim_to_plan(&mut warmed, &plan_keys) + trim_to_plan(&mut partial, &plan_keys);
        if trimmed > 0 {
            log::info!("shaders: {game_id}: {trimmed} compiled items are no longer in its plan");
        }
        extend_units(&mut warmed_units, &warmed, &units_map);
        if rewrite || recovered > 0 || trimmed > 0 {
            if let Err(e) = save_warmed(&warmed_path, &identity, &warmed, &warmed_units, &partial) {
                return Outcome::failed(Code::PackWrite, e);
            }
        }

        let skip = |k: &Key| failed.contains(k) || crashed.contains(k) || partial.contains(k);
        let covered = to_compile_covered(plan.items, &plan_keys, &mut warmed, skip, &warmed_units, &units_map);
        let pending = covered.pending;
        if covered.covered > 0 || covered.deduped > 0 {
            log::info!(
                "shaders: {game_id}: {} covered by shaders already compiled, {} duplicates left out",
                covered.covered,
                covered.deduped
            );
            let _ = save_warmed(&warmed_path, &identity, &warmed, &warmed_units, &partial);
        }
        state.nothing_found = plan_keys.is_empty();
        if state.nothing_found {
            state.last_compile_ms = Some(crate::backend::now_ms());
            (state.complete_ms, state.cold) = (None, None);
            let detail = match left_out {
                0 => "it found no shaders Peebify can compile".to_string(),
                n => format!("all {n} shaders it found were left out ({})", plan.left_out.describe()),
            };
            log::info!("shaders: {game_id}: nothing to compile: {detail}");
            return match save_compiled(&state, marked) {
                Ok(_) => Outcome::failed(Code::NothingToCompile, detail),
                Err(e) => Outcome::failed(Code::StateWrite, e),
            };
        }
        if pending.is_empty() {
            if !partial.is_empty() {
                warmed.extend(partial.drain());
                let _ = save_warmed(&warmed_path, &identity, &warmed, &warmed_units, &partial);
            }
            state.last_compile_ms = Some(crate::backend::now_ms());
            state.complete_ms = state.last_compile_ms;
            (state.cold, state.planned_more) = (None, false);
            return match save_compiled(&state, marked) {
                Ok(_) => Outcome::Nothing,
                Err(e) => Outcome::failed(Code::StateWrite, e),
            };
        }
        if let Err(e) = save_compiled(&state, marked) {
            return Outcome::failed(Code::StateWrite, e);
        }
        if cancel.load(Ordering::Acquire) {
            return Outcome::Stopped;
        }
        let (speeds, threads) = (self.speeds(), threads_for(&self.app, self.is_background()));
        let rate = rate_for(&state, &target.api, &target.gpu, &speeds, threads);
        if quick && rate.is_none_or(|rate| pending.len() as f64 / rate > QUICK_LIMIT_SECS) {
            return Outcome::Deferred;
        }
        if let Some(active) = self.inner.lock().active.as_mut() {
            let ran = active.started_at.elapsed().as_secs_f64();
            active.visible = shown(active.visible, ran, worth_showing(pending.len(), rate.unwrap_or(0.0)));
        }
        self.emit_active(true);
        if self.held_by_game(game_id) {
            return Outcome::Stopped;
        }

        self.inner.lock().launch_listing.remove(game_id);
        let prepared = match prepare_run(&target, cancel).await {
            Ok(prepared) => prepared,
            Err(outcome) => return outcome,
        };
        let Prepared { staged, sdk_version, work, pack: pack_path, states } = prepared;
        let noted = self.note_since(&target.dir, &mut state, marked, &target.gpu, &target.api).await;
        if let Err(e) = noted {
            return Outcome::failed(Code::StateWrite, e);
        }
        let mut library = Some(Arc::new(library));
        let mut probing = !crashed.probe.is_empty();
        let mut items = pending;
        if probing {
            let keys: Vec<Key> = items.iter().map(library::item_key).collect();
            items = pick(items, &probe_order(&keys, &crashed.probe));
            let count = crashed.probe.len();
            log::info!("shaders: {game_id}: {count} pipelines that crashed an older driver are compiled alone first");
        }
        let (mut isolate, mut before, mut whole) = (0, 0, None);
        let (mut tries, mut culprits, mut learned) = (Tries::default(), 0, BTreeSet::new());
        let (mut slow, mut resets, mut skipped) = (Slow::default(), Vec::<i64>::new(), 0);
        let (mut written, mut packed, mut again) = (Vec::new(), Vec::new(), Vec::new());
        let order_path = work.join(ORDER_FILE);
        let handover = handover(&target);
        let outcome = loop {
            let first = library.take();
            let ordered = first.is_none();
            let leg = match first {
                Some(library) => write_leg(&work, &identity, std::mem::take(&mut items), &library)
                    .await
                    .map(|(written, _)| ((0..written.len()).collect(), written)),
                None => order_leg(&work, &identity, (packed, written), std::mem::take(&mut again)).await,
            };
            (packed, written) = match leg {
                Ok(leg) => leg,
                Err(e) => break Outcome::failed(Code::PackWrite, e),
            };
            if std::mem::take(&mut probing) {
                isolate = leading(&written, &crashed.probe);
            }
            if cancel.load(Ordering::Acquire) {
                break Outcome::Stopped;
            }
            let total = *whole.get_or_insert(written.len());
            tries.for_total(total);
            let prelaunch = self.inner.lock().active.as_ref().is_some_and(|a| a.prelaunch);
            let background = self.is_background();
            let threads = threads_for(&self.app, background);
            let eased = tries.eased(threads);
            let expected = rate_for(&state, &target.api, &target.gpu, &speeds, threads);
            if let Some(active) = self.inner.lock().active.as_mut() {
                (active.background_speed, active.expected) = (background, expected);
            }
            let cache_before = cache::measure(target.gpu.vendor, &target.api).await;
            let run = Warm {
                game_id,
                staged: &staged,
                pack: &pack_path,
                states: &states,
                order: ordered.then_some(order_path.as_path()),
                items: written.len(),
                isolate,
                before,
                total,
                target: &target,
                prelaunch,
                background,
                threads,
                eased,
                memory_mb: memory_budget_mb(&self.app, background),
                cache_before: Arc::clone(&cache_before),
                known_keys: state.cache_keys.clone(),
                sdk_version,
                hung_ms: slow.ms,
            };
            let mut checkpoint = |item_states: &[u8], durable: usize| {
                let created = warm::created_keys(&item_states[..durable.min(item_states.len())], &written);
                if add_created(&mut state, if evicts { &mut partial } else { &mut warmed }, created) > 0 {
                    extend_units(&mut warmed_units, &warmed, &units_map);
                    let _ = save_warmed(&warmed_path, &identity, &warmed, &warmed_units, &partial)
                        .and_then(|()| save_compiled(&state, marked));
                }
            };
            let mut end = match warm::warm(&**self, run, &mut checkpoint).await {
                Ok(v) => v,
                Err(e) => break Outcome::Failed(e),
            };
            if end.ended == Ended::Removed {
                resets.push(crate::backend::now_ms());
                if self.driver_moved(&target.gpu) {
                    if let Some(item_states) = end.states.as_deref() {
                        tokio::task::block_in_place(|| checkpoint(item_states, end.durable));
                    }
                    log::warn!("shaders: {game_id}: the graphics driver changed while compiling, so nothing is blamed");
                    break Outcome::Failed(Failure::new(Code::Device, ADAPTER_CHANGED));
                }
            }
            let _ = note_unsaved(game_id, &mut end);
            let AfterRun { next, culprit, hung_out, starved } =
                after_run(&mut end, cancel, &mut learned, isolate, &mut tries, &mut slow, &written);
            if starved > 0 {
                log::warn!(
                    "shaders: {game_id}: {starved} pipelines ran out of memory compiled on their own, so they are \
                     skipped for this compile and tried again next time"
                );
            }
            let after = match end.flushing {
                true => None,
                false => Some(cache::measure(target.gpu.vendor, &target.api).await),
            };
            let keys: BTreeSet<String> = state.cache_keys.union(&learned).cloned().collect();
            let grown = after.as_ref().map_or(0, |after| cache::growth(&cache_before, after, &keys));
            if let Some(note) = refusal_note(&end, &written) {
                log::info!("shaders: {game_id}: {note}");
            }
            match blame(game_id, culprit, &written, &mut crashed, &crashed_path, &identity) {
                Ok(found) => culprits += usize::from(found.is_some()),
                Err(e) => break Outcome::failed(Code::PackWrite, e),
            }
            if let Err(e) = skip_hung(game_id, &hung_out, &mut crashed, &crashed_path, &identity) {
                break Outcome::failed(Code::PackWrite, e);
            }
            let blamed = usize::from(culprit.is_some());
            skipped += blamed + starved + hung_out.len();
            self.note_skipped(skipped);
            let mark = failure_mark(&target.gpu.driver_id, &state.print);
            let secs = state.secs_partial + end.seconds;
            let into = if evicts { &mut partial } else { &mut warmed };
            let leg = settle_leg(&mut state, into, &mut failed, &written, &end, mark, blamed, || grown);
            count_starved(&mut state, leg, starved);
            marked |= writes_mark(leg, &state);
            if evicts {
                let vanished = after.as_ref().is_some_and(|after| cache::evicted(&cache_before, after, &keys));
                if vanished {
                    log::info!(
                        "shaders: {game_id}: the driver removed earlier compiled files when this run made its device, \
                         so only what this run created counts as compiled"
                    );
                }
                let created = sort_leg(&written, &end).created;
                settle_partial(&mut warmed, &mut partial, created, vanished, leg == LegEnd::Done);
            }
            if let (LegEnd::Done, Some(after)) = (leg, &after) {
                cache::record(&mut state, after, &learned, warmed.len(), crate::backend::now_ms());
                let folder = cache::folder(target.gpu.vendor, &target.api);
                super::amd::note_profile_key(game_id, folder, [&target.exe_name, target.ags_app()], &learned);
            }
            let clean = matches!(end.ended, Ended::Complete | Ended::Stopped) && eased == threads;
            add_leg(&mut state.cold, &end.reported, end.seconds, workers(&target.api, threads), clean, end.noflush);
            if let Some(speed) = measured(state.cold, &target.api, &target.gpu, plan_keys.len()) {
                state.speed = Some(speed);
            }
            if leg == LegEnd::Done {
                (state.complete_ms, state.cold, state.planned_more) = (Some(crate::backend::now_ms()), None, false);
            }
            let failed_probe = probe_failed(&crashed.probe, &written, end.states.as_deref(), culprit);
            let probed = match crashed.settle_probe(failed_probe, leg == LegEnd::Done) {
                Probed::Going => None,
                Probed::Failed(probed) => {
                    let count = probed.len();
                    log::warn!(
                        "shaders: {game_id}: a pipeline that crashed an older driver failed again, so all {count} are \
                         skipped on this driver"
                    );
                    Some(probed)
                }
                Probed::Passed(count) => {
                    log::info!("shaders: {game_id}: the {count} pipelines that crashed an older driver passed on it");
                    Some(HashSet::new())
                }
            };
            if probed.is_some() {
                if let Err(e) = crashed.save(&crashed_path, &identity) {
                    break Outcome::failed(Code::PackWrite, e);
                }
            }
            if leg == LegEnd::Refused {
                warmed_units.clear();
            } else {
                extend_units(&mut warmed_units, &warmed, &units_map);
                sweep_covered(&mut warmed, &warmed_units, &units_map);
            }
            let compiled = state.last.unwrap_or_default();
            if matches!(leg, LegEnd::Done | LegEnd::Refused) {
                log::info!("shaders: compile {game_id}: {}", summary(&compiled, secs));
            }
            let keys_saved = save_warmed(&warmed_path, &identity, &warmed, &warmed_units, &partial)
                .and(save_failed(&failed_path, &failed));
            state.last_compile_ms = Some(crate::backend::now_ms());
            let state_saved = save_compiled(&state, marked);
            if let Err(e) = keys_saved {
                break Outcome::failed(Code::PackWrite, e);
            }
            if let Err(e) = state_saved {
                break Outcome::failed(Code::StateWrite, e);
            }
            let (order, suspects) = match next {
                None => break leg.outcome(&end, &compiled),
                Some(Next::GiveUp(_)) if cancel.load(Ordering::Acquire) => break Outcome::Stopped,
                Some(Next::GiveUp(why)) => break Outcome::Failed(gave_up(end.ended, culprits, why)),
                Some(Next::Relaunch { order, isolate, .. }) => {
                    without_probed(order, isolate, &written, &probed.unwrap_or_default())
                }
            };
            if let Some(ms) = reset_pause(&resets, crate::backend::now_ms()) {
                log::warn!(
                    "shaders: {game_id}: the graphics driver reset 3 times within a minute, so the compile waits {}s \
                     before it goes on",
                    ms.div_ceil(1000)
                );
                if !wait_out(ms, cancel).await {
                    break Outcome::Stopped;
                }
            }
            if cancel.load(Ordering::Acquire) {
                break Outcome::Stopped;
            }
            let first = match suspects {
                0 => String::new(),
                n => format!(", the {n} that were in flight one at a time first"),
            };
            let fewer = match tries.fewer() {
                0 => String::new(),
                n => format!(", starting on {n} threads at most"),
            };
            log::info!(
                "shaders: {game_id}: {}, so the compile goes on with the {} items left{first}{fewer}",
                ending(end.ended),
                order.len()
            );
            before = total - order.len();
            (isolate, again) = (suspects, order);
        };
        if let Some(before) = handover {
            self.hand_over(game_id, &target.dir, before).await;
        }
        self.fold_after_compile(game_id, &target, &outcome, cancel).await;
        warm::clear_work(&target.dir);
        outcome
    }
}

// Waits the given time unless stopped, telling whether the wait ran out without a stop.
pub(super) async fn wait_out(ms: u64, cancel: &AtomicBool) -> bool {
    let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    while std::time::Instant::now() < until {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    !cancel.load(Ordering::Acquire)
}

// Tells whether someone asked for this compile, rather than the background or a launch.
fn asked_for(source: Source, prelaunch: bool) -> bool {
    source != Source::Background && !prelaunch
}

// Returns the game's data folder, failing only when the compile needs to read the game's files.
fn data_folder(found: Option<PathBuf>, reads_files: impl FnOnce() -> bool) -> Result<Option<PathBuf>, Failure> {
    match found {
        None if reads_files() => Err(Failure::new(Code::DataFolderMissing, NO_DATA)),
        found => Ok(found),
    }
}

// Marks the items the driver hadn't saved when the compiler closed as not created and returns them.
pub(super) fn note_unsaved(game_id: &str, end: &mut WarmEnd) -> Vec<usize> {
    let durable = end.durable;
    let unsaved = end.states.as_deref_mut().map(|states| warm::cap_states(states, durable)).unwrap_or_default();
    if !unsaved.is_empty() {
        log::info!(
            "shaders: {game_id}: the driver hadn't saved the last {} pipelines when the compiler closed, so the next \
             compile makes them again",
            unsaved.len()
        );
    }
    unsaved
}

// Adds newly created keys to the compiled set and the created count, returning how many were new.
fn add_created(state: &mut GameState, warmed: &mut HashSet<Key>, created: Vec<Key>) -> usize {
    let added = created.into_iter().filter(|key| warmed.insert(*key)).count();
    state.created = Some(state.created.unwrap_or(0) + added);
    added
}

// Starts the compiled set over when the driver evicted older files, and keeps it all once a run completes.
fn settle_partial(warmed: &mut HashSet<Key>, partial: &mut HashSet<Key>, this_run: Vec<Key>, vanished: bool, done: bool) {
    if vanished {
        warmed.clear();
        partial.clear();
        partial.extend(this_run);
    }
    if done {
        warmed.extend(partial.drain());
    }
}

// ------------ Handing Unity's Cache File To The Game ------------
// A Vulkan compile needs the game's cache file or its own copy, and saves into the copy. That goes over the game's
// file when new, the game closed, its file untouched since the compile began and the header one it never refused.
struct Handover {
    game: PathBuf,
    stamp: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Handing {
    Nothing,
    Changed,
    Refused,
    Go,
}

// Notes the game's cache file as a Vulkan compile begins, or nothing for Direct3D or a game that has no folder for it.
fn handover(target: &Target) -> Option<Handover> {
    let data = unity::data_dir(&target.exe).filter(|_| target.api == "vulkan")?;
    let game = unity::pso_cache(&data).filter(|game| game.parent().is_some_and(Path::is_dir))?;
    Some(Handover { stamp: unity::file_stamp(&game), game })
}

// Tells whether a Vulkan compile has no Unity cache file to start from, neither the game's nor its own copy.
fn without_pso(target: &Target) -> bool {
    let game = unity::data_dir(&target.exe).and_then(|data| unity::pso_cache(&data));
    let found = game.is_some_and(|game| game.is_file()) || target.dir.join(unity::PSO_PENDING).is_file();
    target.api == "vulkan" && !found
}

// Decides whether the compile's copy goes over the game's file, from the copy's stamp and header.
fn handing(pso: &PsoFile, copy: Option<&str>, header: Option<&str>, untouched: bool) -> Handing {
    match () {
        _ if copy.is_none_or(|stamp| stamp == pso.handed) => Handing::Nothing,
        _ if !untouched => Handing::Changed,
        _ if header.is_some_and(|header| header == pso.refused) => Handing::Refused,
        _ => Handing::Go,
    }
}

impl ShaderService {
    // Copies a Vulkan compile's cache file over the game's when it may, and notes it so the game's next log is read.
    async fn hand_over(&self, game_id: &str, dir: &Path, before: Handover) {
        if self.exe_running_now(game_id) {
            log::info!("shaders: {game_id} is running, so its compiled Vulkan cache waits for a later compile");
            return;
        }
        let copy = dir.join(unity::PSO_PENDING);
        let (stamp, header) = (unity::file_stamp(&copy), unity::pso_header(&copy));
        let untouched = unity::file_stamp(&before.game) == before.stamp;
        match handing(&load_state(dir).pso, stamp.as_deref(), header.as_deref(), untouched) {
            Handing::Nothing => return,
            Handing::Changed => {
                log::info!(
                    "shaders: {game_id} wrote its own Vulkan cache file during the compile, so the compile's copy \
                     waits for the next one"
                );
                return;
            }
            Handing::Refused => {
                log::warn!("shaders: {game_id} refused this Vulkan cache header before, so it isn't handed over again");
                return;
            }
            Handing::Go => {}
        }
        let game = before.game;
        let copied = host::spawn_blocking(move || unity::hand_over_pso(&copy, &game).map_err(|e| e.to_string())).await;
        if let Err(e) = copied.unwrap_or_else(|e| Err(e.to_string())) {
            log::warn!("shaders: {game_id}: couldn't hand its compiled Vulkan cache to the game: {e}");
            return;
        }
        let (header, handed, at) = (header.unwrap_or_default(), stamp.unwrap_or_default(), crate::backend::now_ms());
        let noted = update_state(dir, |state| {
            (state.pso.delivered_ms, state.pso.header, state.pso.handed) = (Some(at), header, handed);
        });
        match noted {
            Ok(_) => log::info!("shaders: {game_id}: handed its compiled Vulkan cache to the game for its next run"),
            Err(e) => log::warn!("shaders: {game_id}: handed its compiled Vulkan cache over but couldn't note it: {e}"),
        }
    }
}

// ------------ What A Compile Saves ------------
// A compile saves only the fields it writes over the state read fresh, so what other paths saved meanwhile stays; its
// refusal mark once a leg wrote it, and a learned AMD key's reachability while the saved key is the one it judged.

// Copies only the fields a compile writes onto the state read fresh, leaving what others saved meanwhile.
pub(super) fn take_compile_fields(fresh: &mut GameState, compiled: &GameState, marked: bool) {
    (fresh.driver, fresh.driver_label) = (compiled.driver.clone(), compiled.driver_label.clone());
    (fresh.exe, fresh.warmed_ags, fresh.api) = (compiled.exe.clone(), compiled.warmed_ags.clone(), compiled.api.clone());
    (fresh.left_out, fresh.recorded_only, fresh.plan_stamp) =
        (compiled.left_out, compiled.recorded_only, compiled.plan_stamp.clone());
    (fresh.shaders, fresh.shader_files, fresh.scan) =
        (compiled.shaders, compiled.shader_files.clone(), compiled.scan.clone());
    (fresh.print, fresh.nothing_found, fresh.planned_more) =
        (compiled.print.clone(), compiled.nothing_found, compiled.planned_more);
    (fresh.last_compile_ms, fresh.complete_ms) = (compiled.last_compile_ms, compiled.complete_ms);
    if marked {
        fresh.failed_at = compiled.failed_at.clone();
    }
    (fresh.created, fresh.last, fresh.counts_partial) = (compiled.created, compiled.last, compiled.counts_partial);
    (fresh.cache_partial, fresh.secs_partial) = (compiled.cache_partial, compiled.secs_partial);
    (fresh.last_compile_secs, fresh.cache_bytes) = (compiled.last_compile_secs, compiled.cache_bytes);
    (fresh.cache_keys, fresh.warmed_files) = (compiled.cache_keys.clone(), compiled.warmed_files.clone());
    (fresh.warmed_at_ms, fresh.bytes_per_item) = (compiled.warmed_at_ms, compiled.bytes_per_item);
    (fresh.speed, fresh.cold) = (compiled.speed.clone(), compiled.cold);
    (fresh.d3dscache.damaged, fresh.d3dscache.traced) = (compiled.d3dscache.damaged, compiled.d3dscache.traced);
    if let (Some(saved), Some(judged)) = (fresh.game_key.as_mut(), compiled.game_key.as_ref()) {
        if (&saved.key, &saved.name, saved.ags) == (&judged.key, &judged.name, judged.ags) {
            saved.reachable = judged.reachable;
        }
    }
}

// Writes a leg's pack and item list off the async thread and returns the keys written with their items.
pub(super) async fn write_leg(
    work: &Path,
    identity: &str,
    items: Vec<Record<'static>>,
    library: &Arc<Library>,
) -> Result<(Vec<Key>, Vec<Record<'static>>), String> {
    let (work, identity, library) = (work.to_path_buf(), identity.to_string(), Arc::clone(library));
    host::spawn_blocking(move || {
        let _ = std::fs::remove_file(work.join(STATES_FILE));
        let written = plan::write_pack(&work.join(PACK_FILE), &items, &library)?;
        warm::write_items(&work, &identity, &written)?;
        let kept = match items.len() == written.len() {
            true => items,
            false => {
                let wanted: HashSet<&Key> = written.iter().collect();
                items.into_iter().filter(|item| wanted.contains(&library::item_key(item))).collect()
            }
        };
        Ok((written, kept))
    })
    .await
    .map_err(|e| e.to_string())?
}

// Returns the items in the given order, skipping indexes out of range or already taken.
pub(super) fn pick(items: Vec<Record<'static>>, order: &[usize]) -> Vec<Record<'static>> {
    let mut slots: Vec<Option<Record<'static>>> = items.into_iter().map(Some).collect();
    order.iter().filter_map(|index| slots.get_mut(*index)?.take()).collect()
}

// ------------ Preparing A Run ------------
// The compiler staged under the target's exe name with the game's own runtime, and its work folder.
pub(super) struct Prepared {
    pub(super) staged: PathBuf,
    pub(super) sdk_version: u32,
    pub(super) work: PathBuf,
    pub(super) pack: PathBuf,
    pub(super) states: PathBuf,
}

// Stages the warm helper with the game's runtime and makes its work folder, or tells how it ended.
pub(super) async fn prepare_run(target: &Target, cancel: &AtomicBool) -> Result<Prepared, Outcome> {
    let staged = stage_warm(target).map_err(Outcome::Failed)?;
    let sdk_version = stage_agility(target, &staged).await;
    if cancel.load(Ordering::Acquire) {
        return Err(Outcome::Stopped);
    }
    let work = warm::work_folder(&target.dir).await.map_err(Outcome::Failed)?;
    let (pack, states) = (work.join(PACK_FILE), work.join(STATES_FILE));
    Ok(Prepared { staged, sdk_version, work, pack, states })
}

// Returns a log line naming the first pipelines the driver refused, or nothing when none were.
fn refusal_note(end: &WarmEnd, written: &[Key]) -> Option<String> {
    let items: Vec<String> = end
        .first
        .iter()
        .take(FIRST_REFUSED)
        .filter_map(|(item, hr)| written.get(*item).map(|key| format!("{} ({hr:#010x})", hex(key))))
        .collect();
    (!items.is_empty()).then(|| format!("the driver refused {}", items.join(", ")))
}

// Returns the log line summing up a compile's time and what became of its items.
fn summary(counts: &Counts, secs: f64) -> String {
    let whole = secs.round() as u64;
    let took = if whole >= 60 { format!("{}m{:02}s", whole / 60, whole % 60) } else { format!("{whole}s") };
    format!(
        "done in {took}, {} of {} created, {} refused by the driver, {} skipped (Peebify can't build them yet), {} \
         skipped (they crash the graphics driver), {} skipped (they hung the driver)",
        counts.created, counts.items, counts.refused, counts.unbuilt, counts.crashed, counts.hung
    )
}

// ------------ Showing The Launch Card ------------
// A compile before a launch shows its card on the Play button once it is worth it: a plan expected to take 1.5s or
// more, or a job that has already run that long, even while it still reads the game's files. A card once shown stays.

// Tells whether a compile is expected to take at least 1.5 seconds.
fn worth_showing(pending: usize, rate: f64) -> bool {
    pending as f64 / rate.max(1.0) >= SHOW_AFTER_SECS
}

// Tells whether the launch card shows, staying shown once it was.
pub(super) fn shown(was: bool, ran_secs: f64, worth: bool) -> bool {
    was || worth || ran_secs >= SHOW_AFTER_SECS
}

// ------------ Library Refresh ------------
// Both jobs refresh the library on a background-priority thread unless a launch waits; a background read yields to the
// person, a stopped one resumes later, only changed files are rewritten, and shared shaders count while downloading.

// Loads a game's shader library and refreshes it from its data folder or recordings, then saves it.
pub(super) fn refresh_library(
    dir: &Path,
    data_dir: Option<&Path>,
    cancel: &AtomicBool,
    service: &ShaderService,
) -> Result<(Library, ScanReport), String> {
    let game = dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let use_shared = shared_on(&service.app);
    let mut library = Library::load(dir, use_shared);
    if !use_shared && dir.join(SHARED_FILE).is_file() {
        log::info!("shaders: {game}: shared shaders are not used, as downloading them is off");
    }
    let report = match data_dir {
        Some(data_dir) => refresh_keeping_progress(&mut library, data_dir, cancel, service)?,
        None => library.refresh_recorded(),
    };
    library.save()?;
    Ok((library, report))
}

// Refreshes the library from the data folder with progress, saving what was read when stopped.
fn refresh_keeping_progress(
    library: &mut Library,
    data_dir: &Path,
    cancel: &AtomicBool,
    service: &ShaderService,
) -> Result<ScanReport, String> {
    let mut checked = Instant::now();
    let result = library.refresh(data_dir, cancel, |done, total| {
        service.progress(Phase::Scanning, done, total, 0.0);
        if checked.elapsed() >= YIELD_CHECK_EVERY {
            checked = Instant::now();
            service.tick();
        }
    });
    if result.is_err() && cancel.load(Ordering::Acquire) {
        let _ = library.save();
    }
    result
}

// Runs work at background thread priority when asked, putting the priority back afterwards.
pub(super) fn at_background_priority<T>(background: bool, work: impl FnOnce() -> T) -> T {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END,
    };

    if !background {
        return work();
    }
    let lowered = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) } != 0;
    let result = work();
    if lowered {
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
    }
    result
}

// ------------ How A Leg Ends ------------
// A leg is one warm run, and only items its states file marks created count, once each, as far as the driver saved.
// A complete leg that created nothing on a fresh target fails, and memory give-ups never fail a compile.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LegEnd {
    Done,
    Stopped,
    Crashed,
    Failed,
    Refused,
    Killed,
}

impl LegEnd {
    // Returns how the compile ends after this leg, with the failure for a crashed or refused one.
    fn outcome(self, end: &WarmEnd, compiled: &Counts) -> Outcome {
        match self {
            LegEnd::Done => Outcome::Done,
            LegEnd::Stopped => Outcome::Stopped,
            LegEnd::Crashed | LegEnd::Failed => {
                Outcome::Failed(end.error.clone().unwrap_or_else(|| Failure::new(Code::CompilerCrashed, CRASHED)))
            }
            LegEnd::Refused => Outcome::failed(failure_code(compiled), failure_reason(compiled, &end.top)),
            LegEnd::Killed => Outcome::Stopped,
        }
    }
}

// Tells how a leg ended, as refused when a complete leg on a fresh target created nothing.
fn leg_end(created_before: usize, leg: &Counts, ended: Ended) -> LegEnd {
    match ended {
        Ended::Crashed | Ended::Removed | Ended::Hang | Ended::Memory => LegEnd::Crashed,
        Ended::Failed => LegEnd::Failed,
        Ended::Killed => LegEnd::Killed,
        Ended::Stopped => LegEnd::Stopped,
        Ended::Complete if leg.created == 0 && leg.failed() > 0 && created_before == 0 => LegEnd::Refused,
        Ended::Complete => LegEnd::Done,
    }
}

// Returns the failure code for a compile whose items all failed, from what most failed of.
fn failure_code(counts: &Counts) -> Code {
    match counts.refused.max(counts.unbuilt) {
        0 => Code::Other,
        most if most < counts.hung.max(counts.crashed) => Code::Other,
        most if most == counts.refused => Code::DriverRejectedAll,
        _ => Code::CantBuildAll,
    }
}

// Returns the reason shown for a compile whose items all failed, naming what most of them failed of.
fn failure_reason(counts: &Counts, top: &[Tally]) -> String {
    let n = counts.failed();
    if counts.refused == n && top.first().is_some_and(|t| t.reason == Reason::RootSignature) {
        format!("the driver refused the root signature of all {n} pipelines")
    } else if counts.refused == n {
        format!("the driver refused all {n} pipelines")
    } else if counts.unbuilt == n {
        format!("Peebify can't build any of the {n} pipelines yet")
    } else {
        let most = [
            (counts.refused, "were refused by the driver"),
            (counts.unbuilt, "can't be built by Peebify yet"),
            (counts.hung, "hung the graphics driver"),
            (counts.crashed, "crashed the graphics driver"),
        ]
        .into_iter()
        .max_by_key(|(count, _)| *count)
        .map_or("", |(_, why)| why);
        format!("all {n} pipelines failed, most {most}")
    }
}

#[derive(Default)]
struct Sorted {
    created: Vec<Key>,
    refused: Vec<Key>,
    unbuilt: Vec<Key>,
    unsupported: Vec<Key>,
    counts: Counts,
}

// Sorts a leg's items by what became of them, treating a complete saved run without states as all created.
fn sort_leg(written: &[Key], end: &WarmEnd) -> Sorted {
    let filled;
    let saved = end.durable >= written.len();
    let states: &[u8] = match &end.states {
        Some(states) if states.len() == written.len() => states,
        _ if end.ended == Ended::Complete && end.reported.created == written.len() && saved => {
            filled = vec![State::Created as u8; written.len()];
            &filled
        }
        _ => &[],
    };
    let mut sorted = Sorted::default();
    for (key, byte) in written.iter().zip(states) {
        match State::from_byte(*byte) {
            Some(State::Created) => sorted.created.push(*key),
            Some(State::Refused) => sorted.refused.push(*key),
            Some(State::Unbuildable) => sorted.unbuilt.push(*key),
            Some(State::Unsupported) => sorted.unsupported.push(*key),
            Some(State::Hung) => sorted.counts.hung += 1,
            _ => {}
        }
    }
    sorted.counts.created = sorted.created.len();
    sorted.counts.refused = sorted.refused.len();
    sorted.counts.unbuilt = sorted.unbuilt.len() + sorted.unsupported.len();
    sorted.counts.items = sorted.counts.created + sorted.counts.failed();
    sorted
}

// Records what a leg created, refused or couldn't build in the state and tells how the leg ended.
fn settle_leg(
    state: &mut GameState,
    warmed: &mut HashSet<Key>,
    failed: &mut FailedKeys,
    written: &[Key],
    end: &WarmEnd,
    mark: String,
    blamed: usize,
    grown: impl FnOnce() -> u64,
) -> LegEnd {
    let sorted = sort_leg(written, end);
    let counts = Counts { items: sorted.counts.items + blamed, crashed: blamed, ..sorted.counts };
    let created_before = state.created.unwrap_or(0);
    let leg = leg_end(created_before, &counts, end.ended);
    failed.refused.extend(sorted.refused);
    failed.unbuilt.extend(sorted.unbuilt);
    failed.unsupported.extend(sorted.unsupported);
    if leg == LegEnd::Refused {
        warmed.clear();
        state.failed_at = Some(mark);
        state.cache_partial = 0;
        state.secs_partial = 0.0;
        let mut compiled = std::mem::take(&mut state.counts_partial);
        compiled.add(&counts);
        state.last = Some(compiled);
        return leg;
    }
    add_created(state, warmed, sorted.created);
    if writes_mark(leg, state) {
        state.failed_at = None;
    }
    let broken = matches!(end.ended, Ended::Crashed | Ended::Failed);
    let grown = if counts.items > 0 { grown() } else { 0 };
    record_leg(state, &counts, end.seconds, grown, leg == LegEnd::Done, broken);
    leg
}

// Counts the pipelines given up for memory with the skipped ones of the compile.
fn count_starved(state: &mut GameState, leg: LegEnd, starved: usize) {
    let counts = match leg {
        LegEnd::Done | LegEnd::Refused => state.last.get_or_insert_default(),
        _ => &mut state.counts_partial,
    };
    (counts.items, counts.crashed) = (counts.items + starved, counts.crashed + starved);
}

// Tells whether this leg's result decides the game's refusal mark.
fn writes_mark(leg: LegEnd, state: &GameState) -> bool {
    leg == LegEnd::Refused || state.created.is_some_and(|created| created > 0)
}

// ------------ Shader Compiler Staging ------------
// Puts the shader compiler under the game's exe name, with the game's own D3D12 runtime beside it.
// Says why a copy Windows closed as it started never ran.

const WARM_EXE: &str = "peebify-shader-warm.exe";
const WARM_NT_EXE: &str = "peebify-shader-warm-nt.exe";
const MAX_STAGE_PATH: usize = 240;
const STAGE_SLOTS: usize = 10;
const AGILITY_DIR: &str = "D3D12";
const AGILITY_FILES: [&str; 3] = ["D3D12Core.dll", "d3d12SDKLayers.dll", "D3D12StateObjectCompiler.dll"];
const MAX_AGILITY_BYTES: u64 = 64 * 1024 * 1024;
const EXE_OPTIONS: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options";

// ------------ Staging The Compiler ------------
// The warm exe is copied under the game's exe name at a path mirroring the install's (AMD profiles match paths), else
// under stage/1 to stage/9 when locked; NVIDIA's segment-heap and AMD's NT-heap builds are told apart byte for byte.

// Finds the game's client exe beside its launch target, else under its install root.
pub(super) fn client_exe(root: &Path, profile: &Value) -> Option<PathBuf> {
    let name = game_profiles::client_process_name(profile);
    let (launch, _) = game_profiles::resolve_launch(root, profile);
    if let Some(dir) = launch.parent() {
        if let Some(found) = file_named(dir, name) {
            return Some(found);
        }
    }
    let dir = game_profiles::find_game_install_root(root, name, 6)?;
    file_named(&dir, name)
}

// Finds a file in a folder by name, ignoring case.
fn file_named(dir: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.is_file()
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(name))
        })
}

// Returns where a staging slot puts the compiler, mirroring the install's path unless that is too long.
fn stage_path(target: &Target, slot: usize) -> PathBuf {
    let stage = match slot {
        0 => target.dir.join("stage"),
        n => target.dir.join("stage").join(n.to_string()),
    };
    let folder = target.root.file_name().map(PathBuf::from).unwrap_or_default();
    let inside = target
        .exe
        .parent()
        .and_then(|p| p.strip_prefix(&target.root).ok())
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let mirrored = stage.join(folder).join(inside).join(&target.exe_name);
    if mirrored.as_os_str().len() <= MAX_STAGE_PATH {
        mirrored
    } else {
        stage.join(&target.exe_name)
    }
}

// Returns the compiler exe this card needs, the NT-heap build where its caps ask for it.
pub(super) fn warm_exe(caps: Caps) -> &'static str {
    match caps.nt_heap {
        true => WARM_NT_EXE,
        false => WARM_EXE,
    }
}

// Stages the right compiler build for the game and returns where it was put.
pub(super) fn stage_warm(target: &Target) -> Result<PathBuf, Failure> {
    let missing = || Failure::new(Code::CompilerMissing, "the shader compiler is missing from this install");
    let caps = target.gpu.caps();
    let source = fs_util::resource(warm_exe(caps)).ok_or_else(missing)?;
    let twin = [WARM_EXE, WARM_NT_EXE].into_iter().find(|name| *name != warm_exe(caps));
    let twin = twin.and_then(fs_util::resource);
    let place = |staged: &Path| place(&source, staged, twin.as_deref(), caps.key_case_sensitive);
    first_staged(target, place).map_err(|e| Failure::new(Code::Prepare, e))
}

// Places the compiler in the first staging slot that takes it, moving on when one is locked.
fn first_staged(target: &Target, mut place: impl FnMut(&Path) -> std::io::Result<()>) -> Result<PathBuf, String> {
    let mut error = None;
    for slot in 0..STAGE_SLOTS {
        let staged = stage_path(target, slot);
        match place(&staged) {
            Ok(()) => {
                if let Some(e) = &error {
                    let from = staged.display();
                    log::warn!("shaders: the staged compiler couldn't be replaced ({e}), so it runs from {from}");
                }
                return Ok(staged);
            }
            Err(e) => {
                error.get_or_insert(e);
            }
        }
    }
    Err(format!("could not prepare the compiler: {}", error.map(|e| e.to_string()).unwrap_or_default()))
}

// Tells whether the staged folder holds the same name in a different letter case.
fn recased(staged: &Path) -> bool {
    let (Some(dir), Some(name)) = (staged.parent(), staged.file_name().map(|n| n.to_string_lossy().into_owned())) else {
        return false;
    };
    let other_case = |found: String| found != name && found.eq_ignore_ascii_case(&name);
    std::fs::read_dir(dir).is_ok_and(|entries| entries.flatten().any(|e| other_case(e.file_name().to_string_lossy().into())))
}

// Returns a file's size and modified time, or nothing when it cannot be read.
fn stamp(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    std::fs::metadata(path).ok().map(|meta| (meta.len(), meta.modified().ok()))
}

// Copies a file into place with its modified time, skipping the copy when the staged one already matches.
fn place(source: &Path, staged: &Path, twin: Option<&Path>, case: bool) -> std::io::Result<()> {
    if case && recased(staged) {
        std::fs::remove_file(staged)?;
    }
    let made = stamp(source);
    let stamped = made.is_some() && made == stamp(staged);
    let alike = twin.is_some_and(|twin| stamp(twin) == made);
    if stamped && (!alike || std::fs::read(source).ok() == std::fs::read(staged).ok()) {
        return Ok(());
    }
    if let Some(parent) = staged.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(source, staged)?;
    if let (Ok(meta), Ok(file)) = (std::fs::metadata(source), std::fs::File::options().write(true).open(staged)) {
        if let Ok(modified) = meta.modified() {
            let _ = file.set_modified(modified);
        }
    }
    Ok(())
}

// ------------ Staging The Game's Direct3D 12 Runtime ------------
// A game naming its own Agility runtime in its exe's D3D12SDKVersion and D3D12SDKPath exports has it copied beside the
// compiler, with its version passed on, if the path stays inside the exe folder; otherwise the system runtime is used.

// Stages the game's own Direct3D 12 runtime beside the compiler and returns its version, or zero.
pub(super) async fn stage_agility(target: &Target, staged: &Path) -> u32 {
    if target.api != "dx12" {
        return 0;
    }
    let (exe, exe_name) = (target.exe.clone(), target.exe_name.clone());
    let dest = staged.parent().map(|p| p.join(AGILITY_DIR));
    host::spawn_blocking(move || agility_runtime(&exe, &exe_name, dest.as_deref())).await.unwrap_or(0)
}

// Copies the Agility runtime the game's exe names and returns its version, or zero for the system one.
fn agility_runtime(exe: &Path, exe_name: &str, dest: Option<&Path>) -> u32 {
    let Some(exports) = pe::Exports::read(exe) else {
        return 0;
    };
    let Some(version) = exports.u32("D3D12SDKVersion").filter(|v| *v > 0) else {
        return 0;
    };
    let sdk_path = exports.string("D3D12SDKPath");
    let (Some(exe_dir), Some(dest)) = (exe.parent(), dest) else {
        return 0;
    };
    let Some(folder) = agility_folder(exe_dir, sdk_path.as_deref(), |dir| dir.join("D3D12Core.dll").is_file()) else {
        log::info!(
            "shaders: {exe_name} ships a D3D12 runtime but its folder wasn't found, so the system runtime is used"
        );
        return 0;
    };
    match copy_agility(&folder, dest) {
        Ok(()) => version,
        Err(e) => {
            log::warn!("shaders: couldn't stage {exe_name}'s D3D12 runtime ({e}), so the system runtime is used");
            0
        }
    }
}

// Joins a relative path to the exe folder, or nothing when it would leave that folder.
fn safe_relative(exe_dir: &Path, path: &str) -> Option<PathBuf> {
    let relative = Path::new(path);
    let bad = relative
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::Prefix(_) | Component::RootDir));
    (!relative.as_os_str().is_empty() && !bad).then(|| exe_dir.join(relative))
}

// Finds the folder holding the game's D3D12Core.dll, trying its named path before the usual ones.
fn agility_folder(exe_dir: &Path, sdk_path: Option<&str>, has_core: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    sdk_path
        .and_then(|path| safe_relative(exe_dir, path))
        .into_iter()
        .chain([exe_dir.join(AGILITY_DIR), exe_dir.join(AGILITY_DIR).join("x64")])
        .find(|dir| has_core(dir))
}

// Copies the Agility runtime files beside the compiler, failing without a usable D3D12Core.dll.
fn copy_agility(folder: &Path, dest: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dest)?;
    let mut staged_core = false;
    for name in AGILITY_FILES {
        let source = folder.join(name);
        match std::fs::metadata(&source) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_AGILITY_BYTES => {
                place(&source, &dest.join(name), None, false)?;
                staged_core |= name == "D3D12Core.dll";
            }
            _ => {}
        }
    }
    if staged_core {
        Ok(())
    } else {
        Err(std::io::Error::other("D3D12Core.dll is missing or too large"))
    }
}

// ------------ A Copy Closed As It Started ------------
// The copy carries the game's exe name, so Windows settings for that name apply to it and can stop it before it runs.
// The large-page setting under Image File Execution Options is the known cause, in either registry view.

// Tells whether Windows has the large-page setting on for this exe name.
fn large_pages(exe_name: &str) -> bool {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_SUBKEY_WOW6432KEY, RRF_SUBKEY_WOW6464KEY,
    };
    let sub = peebify_helpers::common::wide(&format!(r"{EXE_OPTIONS}\{exe_name}"));
    let value = peebify_helpers::common::wide("UseLargePages");
    [RRF_SUBKEY_WOW6464KEY, RRF_SUBKEY_WOW6432KEY].into_iter().any(|view| {
        let (mut on, mut size) = (0u32, std::mem::size_of::<u32>() as u32);
        let (data, kind): (*mut u32, _) = (&mut on, RRF_RT_REG_DWORD | view);
        let (key, sub, value) = (HKEY_LOCAL_MACHINE, sub.as_ptr(), value.as_ptr());
        let read = unsafe { RegGetValueW(key, sub, value, kind, std::ptr::null_mut(), data.cast(), &mut size) };
        read == 0 && on != 0
    })
}

// Builds the failure for a compiler copy Windows closed as it started, naming large pages when on.
fn closed_at_start(exe_name: &str, large_pages: bool) -> Failure {
    match large_pages {
        true => Failure::new(
            Code::LargePages,
            format!(
                "Windows closed the compiler's copy of {exe_name} as it started: the large-page setting (UseLargePages \
                 under Image File Execution Options) is on for that exe name"
            ),
        ),
        false => Failure::new(
            Code::StoppedAtStart,
            format!(
                "Windows closed the compiler's copy of {exe_name} before its code ran; a Windows setting for that exe \
                 name or a security program can do that"
            ),
        ),
    }
}

// Returns the failure for a compiler copy that ended before its code ran.
pub(super) fn start_failure(exe_name: &str) -> Failure {
    closed_at_start(exe_name, large_pages(exe_name))
}

// ------------ Which Files A Warm Holds ------------
// Windows says which processes hold a file open: while a warm compiles, a sampler checks which of the game's known or
// new cache files it holds, every half second, then every few seconds once one is found.

const PROCESS_IDS_USING_FILE: u32 = 47;
const FIRST_HOLDERS: usize = 64;
const MAX_HOLDERS: usize = 65_536;
const SAMPLE_UNTIL_FOUND: Duration = Duration::from_millis(500);
const SAMPLE_AFTER_FOUND: Duration = Duration::from_secs(3);
const SAMPLE_STEP: Duration = Duration::from_millis(100);
const FULL_SAMPLE_EVERY: usize = 10;

#[link(name = "ntdll")]
extern "system" {
    // Asks Windows about an open file, used here for the ids of the processes holding it.
    fn NtQueryInformationFile(file: *mut c_void, io: *mut usize, info: *mut c_void, length: u32, class: u32) -> i32;
}

// Returns the ids of the processes holding a file open, or nothing when it cannot be opened or asked.
pub(super) fn holders(path: &Path) -> Option<Vec<usize>> {
    let file = std::fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).share_mode(SHARE_ALL).open(path).ok()?;
    let mut slots = FIRST_HOLDERS;
    loop {
        let mut list = vec![0usize; slots + 1];
        let mut io = [0usize; 2];
        let length = u32::try_from(list.len() * std::mem::size_of::<usize>()).ok()?;
        let status = unsafe {
            NtQueryInformationFile(file.as_raw_handle(), io.as_mut_ptr(), list.as_mut_ptr().cast(), length, PROCESS_IDS_USING_FILE)
        };
        if status == STATUS_INFO_LENGTH_MISMATCH && slots < MAX_HOLDERS {
            slots = (slots * 4).min(MAX_HOLDERS);
            continue;
        }
        if status < 0 {
            return None;
        }
        let count = (list[0] as u32 as usize).min(slots);
        return Some(list[1..=count].to_vec());
    }
}

// Returns the cache keys the process holds open in the folder, checking only wanted or new files if given.
fn sample_keys(
    dir: &Path,
    folder: Folder,
    pid: u32,
    wanted: Option<&BTreeSet<String>>,
    since_ms: i64,
    stop: &AtomicBool,
) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return keys;
    };
    for entry in entries.flatten() {
        if stop.load(Ordering::Acquire) {
            break;
        }
        let Some(key) = folder.key(&entry.file_name().to_string_lossy()).filter(|key| !keys.contains(key)) else {
            continue;
        };
        let new = entry.metadata().is_ok_and(|meta| created_ms(&meta) >= since_ms);
        if wanted.is_some_and(|wanted| !wanted.contains(&key) && !new) {
            continue;
        }
        if holders(&entry.path()).is_some_and(|ids| ids.contains(&(pid as usize))) {
            keys.insert(key);
        }
    }
    keys
}

// Samples which cache files the warm holds until told to stop, more slowly once it has found one.
fn sample_until(
    dir: &Path,
    folder: Folder,
    pid: u32,
    known: &BTreeSet<String>,
    since_ms: i64,
    stop: &AtomicBool,
) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut round = 0;
    while !stop.load(Ordering::Acquire) {
        let wanted: BTreeSet<String> = known.union(&found).cloned().collect();
        let full = wanted.is_empty() || (found.is_empty() && round % FULL_SAMPLE_EVERY == FULL_SAMPLE_EVERY - 1);
        found.extend(sample_keys(dir, folder, pid, (!full).then_some(&wanted), since_ms, stop));
        round += 1;
        let wait = if found.is_empty() { SAMPLE_UNTIL_FOUND } else { SAMPLE_AFTER_FOUND };
        let started = Instant::now();
        while started.elapsed() < wait && !stop.load(Ordering::Acquire) {
            std::thread::sleep(SAMPLE_STEP);
        }
    }
    found
}

pub(super) struct Sampler {
    stop: Arc<AtomicBool>,
    task: JoinHandle<BTreeSet<String>>,
}

impl Sampler {
    // Starts sampling which cache files a warm holds, or gives nothing when the vendor's files are not named.
    pub(super) fn start(
        vendor: Vendor,
        api: &str,
        pid: u32,
        known: &BTreeSet<String>,
        since_ms: i64,
    ) -> Option<Sampler> {
        let folder = folder(vendor, api).filter(|_| gpu::caps(vendor).cache_files_named)?;
        let dir = folder.path()?;
        let (stop, known) = (Arc::new(AtomicBool::new(false)), known.clone());
        let flag = Arc::clone(&stop);
        let task = host::spawn_blocking(move || sample_until(&dir, folder, pid, &known, since_ms, &flag));
        Some(Sampler { stop, task })
    }
}

// Stops the sampler and returns the cache keys it found, empty when there was none.
pub(super) async fn sampled(sampler: Option<Sampler>) -> BTreeSet<String> {
    let Some(sampler) = sampler else {
        return BTreeSet::new();
    };
    sampler.stop.store(true, Ordering::Release);
    sampler.task.await.unwrap_or_default()
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use peebify_helpers::shaders::warm_states::{Reason, State};

    use crate::backend::shaders::gpu::{self, Gpu, Vendor};
    use crate::backend::shaders::warm::Ended::{Complete, Crashed, Failed, Hang, Killed, Removed, Stopped};
    use crate::backend::shaders::warm::{next_run, Tally};

    use super::{failure_code, failure_reason, leg_end, *};

    // ------------ Shader Compile Jobs Tests ------------
    // Scans saved with their fingerprint, budgets and launch cards, the tally of what became of every item from the
    // states file, refusals and failed legs, and compiles run again past a crash.

    fn report(files: usize, with_shaders: usize, objects: usize, containers: usize, unreadable: usize) -> ScanReport {
        ScanReport { files, with_shaders, objects, containers, unreadable, ..ScanReport::default() }
    }

    #[test]
    fn a_scan_reports_and_saves_the_same_shader_count_with_the_games_fingerprint() {
        use super::super::status::needs_scan;
        let found = report(10, 2, 56, 759, 3);
        let record = scan_record(&found, "a|b".into());
        assert_eq!(
            (record.files, record.files_with_shaders, record.groups, record.blobs, record.unreadable),
            (10, 2, 56, 759, 3)
        );
        assert_eq!(record.fingerprint, "a|b");
        let counts = scan_counts(&found);
        assert_eq!(counts, ScanCounts { files: 10, with_shaders: 2, blobs: 759, unreadable: 3 });
        assert_eq!(counts.blobs, record.blobs, "the finished list and the details count the same shaders");
        assert_eq!(scan_counts(&report(3400, 0, 0, 0, 3000)).blobs, 0);
        let scanned = |r: &ScanReport| GameState { scan: Some(scan_record(r, "a|b".into())), ..GameState::default() };
        assert!(!needs_scan(&scanned(&found), "a|b"));
        let failed = ScanReport { failed: 1, ..found };
        assert!(needs_scan(&scanned(&failed), "a|b"), "a file that failed to read is read by the next scan");
    }

    #[test]
    fn background_scans_and_compiles_plan_on_the_background_budget_and_a_launch_learns_briefly() {
        let go = AtomicBool::new(false);
        let ram = peebify_helpers::shaders::physical_memory().map_or(0, |(total, _)| total);
        let limit = (ram / 4).clamp(2 << 30, 8 << 30);
        let mut background = plan_budget(true, &go);
        assert!(background.charge(limit).is_ok() && background.charge(1).is_err());
        let mut launch = plan_budget(false, &go);
        assert!(launch.charge(limit + 1).is_ok(), "a launch has the larger foreground share");
        assert_eq!((launch.learn, background.learn), (LEARN_BEFORE_LAUNCH, PlanBudget::new(&go).learn));
    }

    #[test]
    fn the_pill_only_shows_for_a_compile_that_takes_a_noticeable_time() {
        assert!(!worth_showing(0, 400.0));
        assert!(!worth_showing(300, 400.0));
        assert!(worth_showing(600, 400.0));
        assert!(worth_showing(12_326, 400.0));
        assert!(worth_showing(2, 0.0));
    }

    #[test]
    fn a_launch_card_shows_after_a_second_and_a_half_or_for_a_long_plan_and_is_never_hidden_again() {
        assert!(!shown(false, 0.4, false), "a quick check stays hidden");
        assert!(!shown(false, SHOW_AFTER_SECS - 0.01, false));
        assert!(shown(false, SHOW_AFTER_SECS, false), "a long check before the plan shows its card");
        assert!(shown(false, 0.2, true), "a long plan shows at once");
        assert!(shown(true, 0.2, false), "a card once shown stays, however small the plan");
    }

    const CREATED: u8 = State::Created as u8;
    const REFUSED: u8 = State::Refused as u8;
    const UNBUILT: u8 = State::Unbuildable as u8;
    const RUNNING: u8 = State::Running as u8;
    const WAITING: u8 = State::Waiting as u8;

    fn counts(created: usize, refused: usize, unbuilt: usize) -> Counts {
        Counts { items: created + refused + unbuilt, created, refused, unbuilt, ..Counts::default() }
    }

    fn states(parts: &[(u8, usize)]) -> Vec<u8> {
        parts.iter().flat_map(|(state, count)| std::iter::repeat_n(*state, *count)).collect()
    }

    fn end(states: Vec<u8>, ended: Ended) -> WarmEnd {
        WarmEnd {
            reported: Counts::default(),
            seconds: 10.0,
            ended,
            error: None,
            flushing: false,
            noflush: false,
            states: Some(states),
            top: Vec::new(),
            first: Vec::new(),
            keys: BTreeSet::new(),
            durable: usize::MAX,
        }
    }

    fn keys(from: u8, count: u8) -> Vec<Key> {
        (from..from + count).map(|b| [b; 20]).collect()
    }

    fn tally(reason: Reason, count: usize) -> Tally {
        Tally { reason, hr: 0x8007_0057, count }
    }

    #[test]
    fn a_leg_fails_only_when_it_created_nothing_and_nothing_was_created_before() {
        assert_eq!(leg_end(0, &counts(0, 120, 0), Complete), LegEnd::Refused, "all refused on a first leg");
        assert_eq!(leg_end(0, &counts(0, 0, 120), Complete), LegEnd::Refused, "nothing Peebify could build");
        assert_eq!(leg_end(0, &counts(0, 70, 50), Complete), LegEnd::Refused);
        assert_eq!(leg_end(40, &counts(0, 120, 0), Complete), LegEnd::Done, "earlier legs created pipelines");
        assert_eq!(leg_end(0, &counts(90, 30, 0), Complete), LegEnd::Done, "partial refusals");
        assert_eq!(leg_end(0, &Counts::default(), Complete), LegEnd::Done);
        assert_eq!(leg_end(0, &counts(0, 120, 0), Stopped), LegEnd::Stopped);
        assert_eq!(leg_end(0, &counts(0, 120, 0), Crashed), LegEnd::Crashed);
        assert_eq!(leg_end(9, &counts(5, 0, 0), Removed), LegEnd::Crashed);
        assert_eq!(leg_end(9, &counts(5, 0, 0), Hang), LegEnd::Crashed);
        assert_eq!(leg_end(0, &counts(0, 120, 0), Killed), LegEnd::Killed);
        assert_eq!(leg_end(0, &counts(5, 0, 0), Failed), LegEnd::Failed);
        let plain = end(Vec::new(), Complete);
        let none = Counts::default();
        let failure = |code, detail: &str| Failure::new(code, detail);
        assert!(
            matches!(LegEnd::Killed.outcome(&plain, &none), Outcome::Stopped),
            "a stop that needed a kill is a stop"
        );
        let crashed = failure(Code::CompilerCrashed, CRASHED);
        assert!(matches!(LegEnd::Crashed.outcome(&plain, &none), Outcome::Failed(f) if f == crashed));
        let boom = failure(Code::CompilerCrashed, "the shader compiler failed: boom");
        let said = WarmEnd { error: Some(boom.clone()), ..end(Vec::new(), Failed) };
        assert!(matches!(LegEnd::Failed.outcome(&said, &none), Outcome::Failed(f) if f == boom));
        assert!(matches!(LegEnd::Done.outcome(&plain, &none), Outcome::Done));
        assert!(matches!(LegEnd::Stopped.outcome(&plain, &none), Outcome::Stopped));
    }

    #[test]
    fn a_compile_that_created_nothing_says_what_most_of_its_items_failed_for() {
        let pipeline = [tally(Reason::Pipeline, 120)];
        let root = [tally(Reason::RootSignature, 100), tally(Reason::Pipeline, 20)];
        assert_eq!(failure_reason(&counts(0, 120, 0), &pipeline), "the driver refused all 120 pipelines");
        assert_eq!(failure_reason(&counts(0, 120, 0), &[]), "the driver refused all 120 pipelines");
        assert_eq!(
            failure_reason(&counts(0, 120, 0), &root),
            "the driver refused the root signature of all 120 pipelines"
        );
        let link = [tally(Reason::Link, 80)];
        assert_eq!(failure_reason(&counts(0, 0, 80), &link), "Peebify can't build any of the 80 pipelines yet");
        let mixed = failure_reason(&counts(0, 70, 50), &pipeline);
        assert_eq!(mixed, "all 120 pipelines failed, most were refused by the driver");
        let mixed = failure_reason(&counts(0, 20, 50), &root);
        assert_eq!(mixed, "all 70 pipelines failed, most can't be built by Peebify yet");
        let hung = Counts { hung: 9, refused: 2, items: 11, ..Counts::default() };
        assert_eq!(failure_reason(&hung, &[]), "all 11 pipelines failed, most hung the graphics driver");
        let outcome =
            LegEnd::Refused.outcome(&WarmEnd { top: root.to_vec(), ..end(Vec::new(), Complete) }, &counts(0, 120, 0));
        assert!(
            matches!(outcome, Outcome::Failed(f) if f.code == Code::DriverRejectedAll && f.detail.contains("root signature of all 120"))
        );
        assert_eq!(failure_code(&counts(0, 120, 0)), Code::DriverRejectedAll);
        assert_eq!(failure_code(&counts(0, 0, 80)), Code::CantBuildAll);
        assert_eq!(failure_code(&counts(0, 70, 50)), Code::DriverRejectedAll, "most were refused");
        assert_eq!(failure_code(&counts(0, 20, 50)), Code::CantBuildAll);
        assert_eq!(failure_code(&hung), Code::Other, "most hung the driver");
    }

    #[test]
    fn the_states_file_sorts_each_item_into_compiled_failed_or_still_to_do() {
        let written = keys(0, 8);
        let all =
            [CREATED, REFUSED, UNBUILT, State::Hung as u8, RUNNING, WAITING, State::Left as u8, State::Suspect as u8];
        let sorted = sort_leg(&written, &end(all.to_vec(), Complete));
        assert_eq!((sorted.created, sorted.refused, sorted.unbuilt), (vec![[0; 20]], vec![[1; 20]], vec![[2; 20]]));
        let want = Counts { items: 4, created: 1, refused: 1, unbuilt: 1, crashed: 0, hung: 1 };
        assert_eq!(sorted.counts, want, "running, waiting and left items are simply still to do");
        let crashed = sort_leg(&written, &end(all.to_vec(), Crashed)).counts;
        assert_eq!((crashed.crashed, crashed.items), (0, 4), "items in flight at a crash are run again, not counted");
        let unread = WarmEnd { states: None, ..end(Vec::new(), Complete) };
        assert_eq!(sort_leg(&written, &unread).counts, Counts::default(), "without its states nothing counts");
        let short = end(vec![CREATED; 7], Complete);
        assert!(sort_leg(&written, &short).created.is_empty(), "states of another pack");
        let all_made = WarmEnd { reported: counts(8, 0, 0), ..unread };
        assert_eq!(sort_leg(&written, &all_made).created, written, "a clean run that created everything");
        let unsaved = WarmEnd { durable: 7, ..all_made };
        assert!(sort_leg(&written, &unsaved).created.is_empty(), "unless the driver didn't confirm it saved them all");
    }

    #[test]
    fn a_pipeline_this_gpu_cant_build_is_kept_apart_but_counts_with_the_unbuilt_ones() {
        let unsupported = State::Unsupported as u8;
        let sorted = sort_leg(&keys(0, 4), &end(vec![CREATED, UNBUILT, unsupported, unsupported], Complete));
        assert_eq!((sorted.unbuilt, sorted.unsupported), (vec![[1; 20]], vec![[2; 20], [3; 20]]));
        assert_eq!((sorted.counts.items, sorted.counts.unbuilt), (4, 3), "the finished line reads as before");
        let (mut state, mut warmed, mut failed) = (GameState::default(), HashSet::new(), FailedKeys::default());
        let only = end(vec![CREATED, UNBUILT, unsupported, unsupported], Complete);
        settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 4), &only, "d|p".into(), 0, || 9);
        assert_eq!((failed.unbuilt.len(), failed.unsupported.len()), (1, 2));
    }

    #[test]
    fn where_the_driver_saves_behind_only_items_below_its_last_confirmed_mark_count_as_compiled() {
        let mut capped = vec![CREATED, REFUSED, CREATED, CREATED, UNBUILT, CREATED];
        assert_eq!(warm::cap_states(&mut capped, 3), vec![3, 5], "created above the mark");
        assert_eq!(capped, vec![CREATED, REFUSED, CREATED, LEFT, UNBUILT, LEFT], "other states stay as they are");
        let mut all = vec![CREATED; 3];
        assert!(warm::cap_states(&mut all, usize::MAX).is_empty(), "everything saved");
        let mut leg = WarmEnd { durable: 2, ..end(vec![CREATED; 4], Complete) };
        assert_eq!(note_unsaved("game", &mut leg), vec![2, 3]);
        let (mut state, mut warmed, mut failed) = (GameState::default(), HashSet::new(), FailedKeys::default());
        let done = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 4), &leg, "d|p".into(), 0, || 9);
        assert_eq!((done, warmed.len()), (LegEnd::Done, 2), "the rest stay to compile");
    }

    #[test]
    fn a_refused_compile_marks_nothing_compiled_even_after_a_stopped_leg_that_created_nothing() {
        let mut state = GameState { created: Some(0), ..GameState::default() };
        let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
        let first = end(states(&[(REFUSED, 40), (WAITING, 80)]), Stopped);
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 120), &first, "d|p".into(), 0, || 9);
        assert_eq!(leg, LegEnd::Stopped);
        assert_eq!((warmed.len(), failed.refused.len(), state.created), (0, 40, Some(0)), "a resume skips them");
        let second = end(states(&[(REFUSED, 80)]), Complete);
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(40, 80), &second, "d|p".into(), 0, || 9);
        assert_eq!(leg, LegEnd::Refused);
        assert!(warmed.is_empty(), "nothing is marked compiled");
        assert_eq!(failed.refused.len(), 120, "and none of it is tried again on this driver");
        assert_eq!(state.failed_at.as_deref(), Some("d|p"));
        assert_eq!((state.last_compile_secs, state.cache_bytes), (None, None));
        assert_eq!((state.cache_partial, state.secs_partial), (0, 0.0));
        assert_eq!(state.last, Some(counts(0, 120, 0)));
        assert_eq!(state.counts_partial, Counts::default());
    }

    #[test]
    fn a_compile_that_created_anything_ends_done_and_forgets_an_earlier_refusal() {
        let mut state = GameState { created: Some(0), failed_at: Some("d|p".into()), ..GameState::default() };
        let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
        let first = end(states(&[(CREATED, 30), (REFUSED, 10)]), Stopped);
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 40), &first, "d|p".into(), 0, || 9);
        assert_eq!((leg, state.created, state.failed_at.clone()), (LegEnd::Stopped, Some(30), None));
        let second = end(states(&[(REFUSED, 80)]), Complete);
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(40, 80), &second, "d|p".into(), 0, || 9);
        assert_eq!(leg, LegEnd::Done, "all refused, but an earlier leg created pipelines");
        assert_eq!((warmed.len(), failed.refused.len(), state.created), (30, 90, Some(30)));
        assert_eq!(state.last, Some(counts(30, 90, 0)), "the counts of both legs");

        let mut partly = GameState { created: Some(0), ..GameState::default() };
        let (mut some, mut failed) = (HashSet::new(), FailedKeys::default());
        let only = end(states(&[(CREATED, 30), (REFUSED, 15), (UNBUILT, 5)]), Complete);
        let leg = settle_leg(&mut partly, &mut some, &mut failed, &keys(0, 50), &only, "d|p".into(), 0, || 9);
        assert_eq!((some.len(), failed.refused.len(), failed.unbuilt.len()), (30, 15, 5), "only created items count");
        assert_eq!((leg, partly.created, partly.cache_bytes), (LegEnd::Done, Some(30), Some(9)));
    }

    #[test]
    fn a_crashed_leg_keeps_what_it_created_and_counts_only_the_pipeline_it_blamed() {
        let mut state = GameState { created: Some(0), ..GameState::default() };
        let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
        let crashed = end(states(&[(CREATED, 12), (RUNNING, 4), (WAITING, 34)]), Crashed);
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 50), &crashed, "d|p".into(), 1, || 9);
        assert_eq!((leg, warmed.len(), state.created), (LegEnd::Crashed, 12, Some(12)));
        assert_eq!((state.counts_partial.crashed, state.secs_partial), (1, 0.0), "no time for a crash");
        let mut hung = GameState { created: Some(0), ..GameState::default() };
        let (mut made, mut kept_out) = (HashSet::new(), FailedKeys::default());
        let hang = end(states(&[(CREATED, 3), (State::Hung as u8, 9), (State::Left as u8, 8)]), Hang);
        let leg = settle_leg(&mut hung, &mut made, &mut kept_out, &keys(0, 20), &hang, "d|p".into(), 0, || 0);
        assert_eq!((leg, made.len(), hung.counts_partial.hung), (LegEnd::Crashed, 3, 9));
        assert_eq!(kept_out, FailedKeys::default(), "hung items are kept out of compiled and failed alike");
        assert_eq!(hung.secs_partial, 10.0, "a hung run still compiled for its time");
        let mut legacy = GameState::default();
        let clean = end(vec![CREATED; 5], Complete);
        settle_leg(
            &mut legacy,
            &mut HashSet::new(),
            &mut FailedKeys::default(),
            &keys(0, 5),
            &clean,
            "d|p".into(),
            0,
            || 0,
        );
        assert_eq!(legacy.created, Some(5));
    }

    #[test]
    fn a_leg_closed_after_a_stuck_stop_counts_only_what_its_states_file_marks_created() {
        let mut state = GameState { created: Some(0), ..GameState::default() };
        let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
        let stuck = end(states(&[(CREATED, 25), (REFUSED, 5), (RUNNING, 3), (WAITING, 17)]), Killed);
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 50), &stuck, "d|p".into(), 0, || 9);
        assert_eq!((leg, warmed.len(), state.created), (LegEnd::Killed, 25, Some(25)));
        assert_eq!(
            (failed.refused.len(), state.counts_partial.crashed),
            (5, 0),
            "items stuck in the driver aren't blamed"
        );
        assert_eq!((state.secs_partial, state.cache_partial, state.last_compile_secs), (10.0, 9, None));
    }

    #[test]
    fn pipelines_given_up_for_memory_count_as_skipped_and_never_make_a_compile_refused() {
        let mut state = GameState { created: Some(0), ..GameState::default() };
        let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
        let starved = State::Starved as u8;
        let grown = end(states(&[(CREATED, 2), (starved, 1), (RUNNING, 1), (WAITING, 4)]), Ended::Memory);
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 8), &grown, "d|p".into(), 0, || 0);
        count_starved(&mut state, leg, 1);
        assert_eq!((leg, state.counts_partial.crashed, state.counts_partial.items), (LegEnd::Crashed, 1, 3));
        assert_eq!(failed, FailedKeys::default(), "it is neither refused nor kept out next time");
        let mut only = GameState { created: Some(0), ..GameState::default() };
        let alone = end(vec![starved; 3], Complete);
        let leg = settle_leg(&mut only, &mut warmed, &mut failed, &keys(10, 3), &alone, "d|p".into(), 0, || 0);
        count_starved(&mut only, leg, 3);
        assert_eq!((leg, only.failed_at.clone()), (LegEnd::Done, None), "a PC short of memory is not a refusal");
        assert_eq!(only.last.map(|last| (last.items, last.created, last.crashed)), Some((3, 0, 3)));
        assert_eq!(warmed.len(), 2, "so they are planned again at the next compile");
    }

    #[test]
    fn an_item_a_checkpoint_or_an_earlier_run_saved_counts_once() {
        let mut state = GameState { created: Some(2), ..GameState::default() };
        let mut warmed: HashSet<Key> = keys(0, 2).into_iter().collect();
        assert_eq!(add_created(&mut state, &mut warmed, keys(1, 3)), 2, "one of them was compiled already");
        assert_eq!((warmed.len(), state.created), (4, Some(4)));
        let written = keys(10, 4);
        let checkpoint = states(&[(CREATED, 2), (RUNNING, 1), (WAITING, 1)]);
        add_created(&mut state, &mut warmed, warm::created_keys(&checkpoint, &written));
        assert_eq!(state.created, Some(6), "running and waiting items don't count yet");
        let finished = end(states(&[(CREATED, 3), (REFUSED, 1)]), Complete);
        let mut failed = FailedKeys::default();
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &written, &finished, "d|p".into(), 0, || 0);
        assert_eq!((leg, state.created, warmed.len()), (LegEnd::Done, Some(7), 7));
        assert_eq!(state.last.map(|last| last.created), Some(3), "the leg still counts all it created");
        let mut first = GameState::default();
        add_created(&mut first, &mut HashSet::new(), Vec::new());
        assert_eq!(first.created, Some(0));
    }

    #[test]
    fn what_unfinished_runs_created_counts_once_the_compile_completes_unless_a_run_saw_earlier_files_vanish() {
        let mut state = GameState { created: Some(0), ..GameState::default() };
        let mut warmed: HashSet<Key> = keys(0, 2).into_iter().collect();
        let (mut partial, mut failed) = (HashSet::new(), FailedKeys::default());
        let stopped = end(states(&[(CREATED, 3), (WAITING, 2)]), Stopped);
        let leg = settle_leg(&mut state, &mut partial, &mut failed, &keys(10, 5), &stopped, "d|p".into(), 0, || 0);
        assert_eq!(
            (leg, warmed.len(), partial.len()),
            (LegEnd::Stopped, 2, 3),
            "a stopped run waits in the partial set"
        );
        let finished = end(states(&[(CREATED, 2)]), Complete);
        let last = keys(13, 2);
        assert_eq!(
            settle_leg(&mut state, &mut partial, &mut failed, &last, &finished, "d|p".into(), 0, || 0),
            LegEnd::Done
        );
        let (mut kept, mut waiting) = (warmed.clone(), partial.clone());
        settle_partial(&mut kept, &mut waiting, sort_leg(&last, &finished).created, false, true);
        assert_eq!((kept.len(), waiting.len()), (7, 0), "earlier compiles, the partial set and this run");
        let (mut lost, mut held) = (warmed.clone(), partial.clone());
        settle_partial(&mut lost, &mut held, sort_leg(&last, &finished).created, true, false);
        assert_eq!((lost.len(), held.len()), (0, 2), "a stopped run that saw them vanish keeps only its own, waiting");
        settle_partial(&mut lost, &mut held, Vec::new(), false, true);
        assert_eq!(lost, last.iter().copied().collect(), "and they count once the compile completes");
        settle_partial(&mut warmed, &mut partial, sort_leg(&last, &finished).created, true, true);
        assert_eq!(warmed, last.into_iter().collect(), "only what the completing run created");
        assert!(partial.is_empty());
    }

    #[test]
    fn a_game_that_needs_no_files_compiles_from_its_recordings_when_its_data_folder_is_gone() {
        let data = PathBuf::from("Game_Data");
        assert_eq!(data_folder(Some(data.clone()), || panic!("not asked when the folder is there")), Ok(Some(data)));
        assert_eq!(data_folder(None, || false), Ok(None), "refresh_recorded reads the recordings alone");
        let missing = Err(Failure::new(Code::DataFolderMissing, NO_DATA));
        assert_eq!(data_folder(None, || true), missing, "a game read from its files can't go on");
    }

    #[test]
    fn the_log_names_the_first_refused_items_and_sums_up_a_compile() {
        let written = keys(0, 3);
        let refused = WarmEnd { first: vec![(1, 0x8007_0057), (9, 1)], ..end(Vec::new(), Complete) };
        let note = refusal_note(&refused, &written).unwrap();
        assert_eq!(note, format!("the driver refused {} (0x80070057)", "01".repeat(20)), "unknown items are left out");
        assert_eq!(refusal_note(&end(Vec::new(), Complete), &written), None);
        let line = summary(&counts(90, 6, 4), 123.4);
        assert!(line.starts_with("done in 2m03s, 90 of 100 created, 6 refused by the driver, 4 skipped"), "{line}");
        assert!(summary(&Counts::default(), 9.0).starts_with("done in 9s"));
    }

    const SUSPECT: u8 = State::Suspect as u8;
    const LEFT: u8 = State::Left as u8;

    #[test]
    fn a_d3d11_batch_lost_with_its_device_never_reaches_failed_and_runs_again_one_at_a_time() {
        let mut state = GameState { created: Some(0), ..GameState::default() };
        let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
        let lost = end(states(&[(CREATED, 8), (SUSPECT, 16), (LEFT, 26)]), Removed);
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 50), &lost, "d|p".into(), 0, || 0);
        assert_eq!((leg, warmed.len(), state.counts_partial.refused), (LegEnd::Crashed, 8, 0));
        assert_eq!(failed, FailedKeys::default(), "nothing in the lost batch is kept out for good");
        let order: Vec<usize> = (8..50).collect();
        let next = next_run(lost.states.as_deref().unwrap(), Removed, 0, &mut Tries::default());
        let first = Next::Relaunch { culprit: None, order, isolate: 16, stuck: Vec::new() };
        assert_eq!(next, first, "the batch runs first, each item confirmed on its own");
    }

    #[test]
    fn crashing_pipelines_are_left_out_and_the_next_run_takes_the_items_in_the_order_given() {
        let items =
            vec![Record::Vertex { vs: [1; 20] }, Record::Vertex { vs: [2; 20] }, Record::Vertex { vs: [3; 20] }];
        let item_keys = keys(0, 3);
        let crashed: HashSet<Key> = [[1; 20]].into_iter().collect();
        let skip = |k: &Key| crashed.contains(k);
        let mut warmed = HashSet::new();
        let pending =
            to_compile_covered(items.clone(), &item_keys, &mut warmed, skip, &HashSet::new(), &HashMap::new()).pending;
        assert_eq!(pending.len(), 2);
        assert!(matches!(pending[1], Record::Vertex { vs } if vs == [3; 20]));
        let picked: Vec<Key> = pick(items, &[2, 0, 7, 2]).iter().flat_map(Record::keys).collect();
        assert_eq!(picked, vec![[3; 20], [1; 20]], "an index past the end or taken twice is skipped");
    }

    #[test]
    fn only_a_compile_someone_asks_for_starts_a_game_over_its_cache_limit_over() {
        use crate::backend::shaders::cache::{starts_over, CacheLoss};
        assert!(starts_over(CacheLoss::OverLimit, asked_for(Source::Now, false)), "Compile now");
        assert!(starts_over(CacheLoss::OverLimit, asked_for(Source::Manual, false)), "the queue");
        assert!(!starts_over(CacheLoss::OverLimit, asked_for(Source::Now, true)), "not before every launch");
        assert!(!starts_over(CacheLoss::OverLimit, asked_for(Source::Background, false)));
        assert!(starts_over(CacheLoss::PartGone, asked_for(Source::Now, true)), "a lost cache always starts over");
    }

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-compile-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_setting_saved_while_a_compile_runs_survives_the_compiles_save() {
        use super::super::status::save_state;
        use super::super::verdict::Auto;
        let dir = temp("setting");
        save_state(&dir, &GameState { exe: "Game.exe".into(), ..GameState::default() }).unwrap();
        let mut compiling = load_state(&dir);
        let asked = Auto { asked: Some("d|p|0|new1".into()), held_key: Some("k".into()), ..Auto::default() };
        update_state(&dir, |state| state.auto = asked.clone()).unwrap();
        (compiling.last_compile_ms, compiling.created) = (Some(9), Some(4));
        update_state(&dir, |fresh| take_compile_fields(fresh, &compiling, false)).unwrap();
        let saved = load_state(&dir);
        assert_eq!(saved.auto, asked, "what another path saved meanwhile stays");
        assert_eq!((saved.last_compile_ms, saved.created, saved.exe.as_str()), (Some(9), Some(4), "Game.exe"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn others_saved() -> GameState {
        use super::super::verdict::Auto;
        GameState {
            replan_failed: "stamp".into(),
            launched_name: "GAME.exe".into(),
            auto: Auto { asked: Some("ask".into()), ..Auto::default() },
            reach: Some(super::super::status::Reach { compile_ms: 3, reached: true }),
            ..GameState::default()
        }
    }

    #[test]
    fn a_compile_saves_its_target_plan_and_scan_over_what_others_saved() {
        let read = ScanRecord { fingerprint: "r1|2.6".into(), blobs: 7, ..ScanRecord::default() };
        let compiled = GameState {
            driver: "10de:2684:0:1".into(),
            driver_label: "625.00".into(),
            exe: "Game.exe".into(),
            warmed_ags: "App".into(),
            api: "dx12".into(),
            left_out: 4,
            recorded_only: true,
            plan_stamp: "plan".into(),
            shaders: 7,
            shader_files: vec!["level0".into()],
            scan: Some(read.clone()),
            print: "r1|2.6".into(),
            nothing_found: true,
            planned_more: true,
            ..GameState::default()
        };
        let mut fresh = others_saved();
        take_compile_fields(&mut fresh, &compiled, true);
        assert_eq!((fresh.driver.as_str(), fresh.driver_label.as_str()), ("10de:2684:0:1", "625.00"));
        assert_eq!((fresh.exe.as_str(), fresh.warmed_ags.as_str(), fresh.api.as_str()), ("Game.exe", "App", "dx12"));
        assert_eq!((fresh.left_out, fresh.recorded_only, fresh.plan_stamp.as_str()), (4, true, "plan"));
        assert_eq!(
            (fresh.shaders, fresh.shader_files.clone(), fresh.scan.clone()),
            (7, vec!["level0".to_string()], Some(read))
        );
        assert_eq!((fresh.print.as_str(), fresh.nothing_found, fresh.planned_more), ("r1|2.6", true, true));
        let others = others_saved();
        assert_eq!((fresh.replan_failed, fresh.launched_name), (others.replan_failed, others.launched_name));
        assert_eq!((fresh.auto, fresh.reach), (others.auto, others.reach), "fields the compile never writes stay");
    }

    #[test]
    fn a_compile_saves_its_results_progress_and_measures_over_what_others_saved() {
        use super::super::cache::WarmedFile;
        use super::super::warm::Speed;
        let file = WarmedFile { name: "0f6da91d.nvph".into(), len: 9, used: None, created_ms: 1, id: None };
        let (api, vendor, driver) = ("dx12".to_string(), "nvidia".to_string(), "d".to_string());
        let speed = Speed { rate: 400.0, workers: 8, api, vendor, items: 9, driver, noflush: false };
        let compiled = GameState {
            last_compile_ms: Some(10),
            complete_ms: Some(11),
            failed_at: Some("d|p".into()),
            created: Some(12),
            last: Some(counts(12, 1, 0)),
            counts_partial: counts(2, 0, 0),
            cache_partial: 13,
            secs_partial: 1.5,
            last_compile_secs: Some(14.0),
            cache_bytes: Some(15),
            cache_keys: ["0f6da91d".to_string()].into_iter().collect(),
            warmed_files: vec![file.clone()],
            warmed_at_ms: Some(16),
            bytes_per_item: Some(17),
            speed: Some(speed.clone()),
            cold: Some(ColdRun { items: 18, ..ColdRun::default() }),
            ..GameState::default()
        };
        let mut fresh = GameState { complete_ms: Some(1), last_compile_ms: Some(1), ..others_saved() };
        take_compile_fields(&mut fresh, &compiled, true);
        assert_eq!(
            (fresh.last_compile_ms, fresh.complete_ms, fresh.failed_at.as_deref()),
            (Some(10), Some(11), Some("d|p"))
        );
        assert_eq!(
            (fresh.created, fresh.last, fresh.counts_partial),
            (Some(12), Some(counts(12, 1, 0)), counts(2, 0, 0))
        );
        assert_eq!((fresh.cache_partial, fresh.secs_partial), (13, 1.5));
        assert_eq!((fresh.last_compile_secs, fresh.cache_bytes), (Some(14.0), Some(15)));
        assert_eq!((fresh.cache_keys, fresh.warmed_files), (compiled.cache_keys, vec![file]));
        assert_eq!((fresh.warmed_at_ms, fresh.bytes_per_item, fresh.speed), (Some(16), Some(17), Some(speed)));
        assert_eq!(fresh.cold.map(|cold| cold.items), Some(18));
        assert_eq!(fresh.auto, others_saved().auto);
    }

    #[test]
    fn a_mark_a_refused_leg_saved_is_cleared_on_disk_once_a_later_leg_creates_pipelines() {
        let dir = temp("mark-cleared");
        let mut state = GameState { created: Some(0), ..load_state(&dir) };
        let mut marked = false;
        let save = |state: &GameState, marked| {
            update_state(&dir, |fresh| take_compile_fields(fresh, state, marked)).unwrap();
        };
        let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
        let refused = end(states(&[(REFUSED, 10)]), Complete);
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 10), &refused, "d|p".into(), 0, || 0);
        marked |= writes_mark(leg, &state);
        save(&state, marked);
        assert_eq!((leg, load_state(&dir).failed_at.as_deref()), (LegEnd::Refused, Some("d|p")));
        let created = end(states(&[(CREATED, 5)]), Complete);
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(10, 5), &created, "d|p".into(), 0, || 0);
        marked |= writes_mark(leg, &state);
        save(&state, marked);
        assert_eq!((leg, load_state(&dir).failed_at), (LegEnd::Done, None), "the compile succeeded in the end");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_mark_the_compile_loaded_goes_back_only_once_a_leg_wrote_it_and_a_leg_that_clears_it_clears_it() {
        use super::super::status::{forget_failure, save_state};
        let dir = temp("mark-loaded");
        let seed = || save_state(&dir, &GameState { failed_at: Some("d|p".into()), ..GameState::default() }).unwrap();
        let save = |state: &GameState, marked| {
            update_state(&dir, |fresh| take_compile_fields(fresh, state, marked)).unwrap();
        };
        let (mut warmed, mut failed) = (HashSet::new(), FailedKeys::default());
        seed();
        let mut state = load_state(&dir);
        let mut marked = false;
        update_state(&dir, |fresh| {
            forget_failure(fresh, true);
        })
        .unwrap();
        save(&state, marked);
        assert_eq!(load_state(&dir).failed_at, None, "a game update forgot it before the compile judged its target");
        let stopped = end(states(&[(WAITING, 10)]), Stopped);
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 10), &stopped, "d|p".into(), 0, || 0);
        marked |= writes_mark(leg, &state);
        save(&state, marked);
        assert_eq!(load_state(&dir).failed_at, None, "a leg that judged nothing leaves it forgotten");
        let refused = end(states(&[(REFUSED, 10)]), Complete);
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(0, 10), &refused, "d|p".into(), 0, || 0);
        marked |= writes_mark(leg, &state);
        save(&state, marked);
        assert_eq!(
            load_state(&dir).failed_at.as_deref(),
            Some("d|p"),
            "a refused leg marks it again, same mark or not"
        );

        seed();
        let (mut state, mut marked) = (load_state(&dir), false);
        let created = end(states(&[(CREATED, 5)]), Complete);
        let leg = settle_leg(&mut state, &mut warmed, &mut failed, &keys(20, 5), &created, "d|p".into(), 0, || 0);
        marked |= writes_mark(leg, &state);
        save(&state, marked);
        assert_eq!(load_state(&dir).failed_at, None, "a compile that created pipelines clears the mark it loaded");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_compile_saves_only_its_fold_flags_and_the_reach_of_the_amd_key_it_judged() {
        use super::super::amd::GameKey;
        use super::super::d3dscache::FoldState;
        let key = |key: &str, reachable| GameKey { key: key.into(), name: "Game.exe".into(), ags: false, reachable };
        let folded =
            FoldState { folder: "abc".into(), since_ms: Some(7), kept: true, read_ms: Some(8), ..FoldState::default() };
        let compiled = GameState {
            d3dscache: FoldState { damaged: true, traced: true, ..FoldState::default() },
            game_key: Some(key("dxc:1", true)),
            ..GameState::default()
        };
        let mut fresh =
            GameState { d3dscache: folded.clone(), game_key: Some(key("dxc:1", false)), ..GameState::default() };
        take_compile_fields(&mut fresh, &compiled, true);
        assert_eq!(fresh.d3dscache, FoldState { damaged: true, traced: true, ..folded }, "the fold's fields stay");
        assert_eq!(fresh.game_key, Some(key("dxc:1", true)), "the compile judged this key");
        let mut learned = GameState { game_key: Some(key("dxc:2", false)), ..GameState::default() };
        take_compile_fields(&mut learned, &compiled, false);
        assert_eq!(learned.game_key, Some(key("dxc:2", false)), "a key learned meanwhile keeps its own reach");
        let mut none = GameState::default();
        take_compile_fields(&mut none, &compiled, false);
        assert_eq!(none.game_key, None, "nor is a key brought back");
    }

    // ------------ Shader Compiler Staging Tests ------------

    fn target(root: &str, exe: &str, dir: &str) -> Target {
        Target {
            root: PathBuf::from(root),
            exe: PathBuf::from(exe),
            exe_name: "Game.exe".into(),
            api: "dx11".into(),
            gpu: Gpu {
                vendor: Vendor::Nvidia,
                name: "GPU".into(),
                luid: 1,
                ids: (0x10de, 0x2b85, 0),
                memory: 0,
                driver_id: "id".into(),
                driver_version: "1.0.0.0".into(),
            },
            dir: PathBuf::from(dir),
            ags: None,
            ray_tracing: true,
        }
    }

    #[test]
    fn amd_stages_the_nt_heap_build_and_every_other_card_the_segment_heap_one() {
        assert_eq!(warm_exe(gpu::caps(Vendor::Amd)), "peebify-shader-warm-nt.exe");
        assert_eq!(warm_exe(gpu::caps(Vendor::Nvidia)), "peebify-shader-warm.exe", "NVIDIA keeps the segment heap");
        assert_eq!(warm_exe(gpu::caps(Vendor::Intel)), "peebify-shader-warm.exe");
    }

    #[test]
    fn a_copy_staged_from_one_build_is_staged_again_from_the_other() {
        let dir = std::env::temp_dir().join(format!("peebify-stage-heap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (segment, nt, staged) = (dir.join(WARM_EXE), dir.join(WARM_NT_EXE), dir.join("Game.exe"));
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_790_000_000);
        for (path, bytes) in [(&segment, b"segment"), (&nt, b"ntheap!")] {
            std::fs::write(path, bytes).unwrap();
            std::fs::File::options().write(true).open(path).unwrap().set_modified(at).unwrap();
        }
        place(&segment, &staged, Some(&nt), false).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"segment");
        place(&nt, &staged, Some(&segment), true).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"ntheap!", "the same size and write time, other bytes");
        place(&segment, &staged, None, false).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"ntheap!", "a runtime file is only checked by size and time");
        let later = at + std::time::Duration::from_secs(60);
        std::fs::File::options().write(true).open(&nt).unwrap().set_modified(later).unwrap();
        std::fs::write(&staged, b"segmenX").unwrap();
        std::fs::File::options().write(true).open(&staged).unwrap().set_modified(at).unwrap();
        place(&segment, &staged, Some(&nt), false).unwrap();
        assert_eq!(std::fs::read(&staged).unwrap(), b"segmenX", "builds told apart by their stamps are never read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_compiler_is_staged_at_a_path_that_mirrors_the_install() {
        let t = target("games\\Root", "games\\Root\\bin\\Game.exe", "data\\game");
        assert_eq!(stage_path(&t, 0), Path::new("data\\game\\stage\\Root\\bin\\Game.exe"));
    }

    #[test]
    fn a_path_too_long_for_windows_falls_back_to_the_exe_name_alone() {
        let long = "x".repeat(MAX_STAGE_PATH);
        let t = target(&format!("games\\{long}"), &format!("games\\{long}\\Game.exe"), "data\\game");
        assert_eq!(stage_path(&t, 0), Path::new("data\\game\\stage\\Game.exe"));
        assert_eq!(stage_path(&t, 4), Path::new("data\\game\\stage\\4\\Game.exe"));
    }

    #[test]
    fn a_staged_copy_that_cant_be_replaced_is_staged_again_under_stage_with_the_same_tail() {
        let t = target("games\\Root", "games\\Root\\bin\\Game.exe", "data\\game");
        let held = |path: &Path| match path.starts_with("data\\game\\stage\\2") {
            true => Ok(()),
            false => Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied)),
        };
        assert_eq!(first_staged(&t, held), Ok(PathBuf::from("data\\game\\stage\\2\\Root\\bin\\Game.exe")));
        let mut tried = Vec::new();
        let never = first_staged(&t, |path| {
            tried.push(path.to_path_buf());
            Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
        });
        assert!(never.is_err_and(|e| e.starts_with("could not prepare the compiler")));
        assert_eq!(tried.len(), STAGE_SLOTS);
        let mirrored = |path: &PathBuf| path.starts_with("data\\game\\stage") && path.ends_with("Root\\bin\\Game.exe");
        assert!(tried.iter().all(mirrored));
    }

    #[test]
    fn a_copy_staged_under_another_case_is_staged_again_under_the_new_one() {
        let dir = std::env::temp_dir().join(format!("peebify-stage-case-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("peebify-shader-warm.exe");
        std::fs::write(&source, b"warm").unwrap();
        place(&source, &dir.join("client-win64-shipping.exe"), None, true).unwrap();
        assert!(!recased(&dir.join("client-win64-shipping.exe")));
        assert!(recased(&dir.join("Client-Win64-Shipping.exe")));
        place(&source, &dir.join("Client-Win64-Shipping.exe"), None, true).unwrap();
        let names: Vec<String> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into()).collect();
        assert!(names.contains(&"Client-Win64-Shipping.exe".to_string()), "{names:?}");
        assert!(!names.contains(&"client-win64-shipping.exe".to_string()), "{names:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_agility_folder_takes_a_safe_relative_path_then_falls_back_in_order() {
        let exe = Path::new("C:\\Games\\WuWa\\Client\\Binaries\\Win64");
        let all = |_: &Path| true;
        assert_eq!(
            agility_folder(exe, Some(".\\D3D12\\"), all),
            Some(exe.join("D3D12")),
            "the exe's own relative path wins when its folder has the core"
        );
        assert_eq!(agility_folder(exe, Some("C:\\elsewhere"), all), Some(exe.join("D3D12")), "an absolute path is refused");
        assert_eq!(agility_folder(exe, Some("..\\..\\steal"), all), Some(exe.join("D3D12")), "a parent escape is refused");
        assert_eq!(agility_folder(exe, None, |dir| dir.ends_with("x64")), Some(exe.join("D3D12").join("x64")));
        assert_eq!(agility_folder(exe, Some("..\\no"), |_| false), None, "no folder holds the core");
        assert_eq!(safe_relative(exe, "sub\\D3D12"), Some(exe.join("sub").join("D3D12")));
        assert_eq!(safe_relative(exe, ""), None);
    }

    #[test]
    fn a_copy_closed_as_it_started_has_its_own_failure_and_names_the_large_page_setting_when_it_is_on() {
        let plain = closed_at_start("Game.exe", false);
        assert_eq!(plain.code, Code::StoppedAtStart);
        assert!(plain.detail.starts_with("Windows closed the compiler's copy of Game.exe before its code ran"));
        let pages = closed_at_start("Game.exe", true);
        assert_eq!(pages.code, Code::LargePages);
        assert!(pages.detail.contains("UseLargePages"), "{}", pages.detail);
        assert!(!large_pages("peebify-no-such-game.exe"), "an exe name without the setting");
        assert_eq!(start_failure("peebify-no-such-game.exe").code, Code::StoppedAtStart);
    }

    // ------------ Which Files A Warm Holds Tests ------------

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-holders-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_file_this_process_holds_open_names_this_process() {
        let dir = temp_dir("holders");
        let path = dir.join("0f6da91d1a2b3c4d.nvph");
        let held = std::fs::File::create(&path).unwrap();
        let ids = holders(&path).expect("Windows lists who holds the file");
        assert!(ids.contains(&(std::process::id() as usize)), "{ids:?}");
        drop(held);
        assert!(holders(&dir.join("missing.nvph")).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_compile_learns_the_file_it_holds() {
        const I1: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let dir = temp_dir("sample");
        std::fs::write(dir.join(I1), vec![0u8; 4_096]).unwrap();
        std::fs::write(dir.join("index.bin"), [0u8; 10]).unwrap();
        let held = std::fs::File::open(dir.join(I1)).unwrap();
        let stop = AtomicBool::new(false);
        let found = sample_keys(&dir, Folder::Intel, std::process::id(), None, 0, &stop);
        assert_eq!(found, BTreeSet::from([I1.to_string()]));
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_vulkan_cache_copy_goes_to_the_game_only_when_new_untouched_and_never_refused() {
        let pso = PsoFile { handed: "9:1".into(), refused: "aa".into(), ..PsoFile::default() };
        assert_eq!(handing(&pso, None, None, true), Handing::Nothing, "no copy was saved");
        assert_eq!(handing(&pso, Some("9:1"), Some("bb"), true), Handing::Nothing, "this copy was handed over");
        assert_eq!(handing(&pso, Some("9:2"), Some("bb"), false), Handing::Changed);
        assert_eq!(handing(&pso, Some("9:2"), Some("aa"), true), Handing::Refused);
        assert_eq!(handing(&pso, Some("9:2"), Some("bb"), true), Handing::Go);
        assert_eq!(handing(&PsoFile::default(), Some("9:2"), Some("bb"), true), Handing::Go, "nothing refused yet");
    }
}
