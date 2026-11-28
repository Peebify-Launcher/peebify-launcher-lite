// ------------ Shader Compile Jobs ------------
// The scan and compile jobs the service runs, a compile driving the warm helper and counting what each item became.
// A compile runs again past a pipeline that crashes or hangs the driver, or runs out of memory, from the first pack.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use peebify_helpers::shaders::pack::{Key, Record};

use crate::backend::library::game_profiles::{self, Engine};
use crate::backend::system::host;
use super::api::{is_directx, profile_api};
use super::cache;
use super::cloud::{fetch_for_compile, game_version};
use super::crashes::{
    after_run, blame, crashed_for, ending, gave_up, hex, leading, order_leg, probe_failed, probe_order, reset_pause,
    skip_hung, without_probed, AfterRun, Next, Probed, Slow, Tries,
};
use super::d3dscache;
use super::freshness::{kept_stamp, Print};
use super::gpu;
use super::learned::LEARN_BEFORE_LAUNCH;
use super::library::{self, Library, ScanReport, SHARED_FILE};
use super::outcome::{Code, Failure, Outcome, ScanCounts};
use super::plan::{
    self, extend_units, keep_plan, pack_stamps, plan_stamp, planned_units, save_plan, sweep_covered, to_compile_covered,
    trim_to_plan, PlanBudget, PlanStop, PlanTarget,
};
use super::queue::Source;
use super::speed::{add_leg, measured, memory_budget_mb, rate_for, threads_for, workers, ColdRun};
use super::stage;
use super::status::{
    failed_identity, failure_mark, game_dir, has_file_reader, known_driver, load_failed, load_state, load_warmed,
    ray_tracing_on, same_target, save_failed, save_warmed, scan_found, shared_on, target_identity, update_state,
    with_ags, Counts, FailedKeys, GameState, ScanRecord, Support, Unsupported, CRASHED_FILE, FAILED_FILE, WARMED_FILE,
};
use super::unity;
use super::warm::{self, Ended, Target, Warm, WarmEnd, ADAPTER_CHANGED, AGS_DLL, ORDER_FILE, PACK_FILE, STATES_FILE};
use super::{Phase, ShaderService, QUICK_LIMIT_SECS};
use legs::{count_starved, settle_leg, sort_leg, writes_mark, LegEnd};

mod legs;

pub(super) const SHOW_AFTER_SECS: f64 = 1.5;
const YIELD_CHECK_EVERY: Duration = Duration::from_secs(1);
const FIRST_REFUSED: usize = 20;
pub(super) const CRASHED: &str = "the shader compiler closed partway";
const NO_DATA: &str = "the game's data folder wasn't found";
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
        let exe = stage::client_exe(&root, profile).ok_or(Unsupported::NotInstalled)?;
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
        let exe_name = cache::warm_name(gpu.caps(), &state, &root, game_id, &on_disk);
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
            |gpu| cache::warm_name(gpu.caps(), &state, &root, game_id, &on_disk),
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
            game.reachable = cache::fills(game, &target.exe_name, target.ags_app());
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
                cache::note_profile_key(game_id, folder, [&target.exe_name, target.ags_app()], &learned);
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
    let staged = stage::stage_warm(target).map_err(Outcome::Failed)?;
    let sdk_version = stage::stage_agility(target, &staged).await;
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

#[cfg(test)]
mod tests;
