// ------------ Shader Status IPC ------------
// The overview the Shaders page reads, with each game's status, recording size and last compile.

use std::path::Path;

use peebify_helpers::shaders::session::SessionView;
use serde_json::{json, Value};

use crate::backend::library::game_profiles::{self};
use crate::backend::system::host::{self, App};
use crate::backend::{arg_str, ok_with};
use super::super::cache::{self, CacheLoss};
use super::super::d3dsdisk;
use super::super::gpu::{self, Gpu};
use super::super::library::{Library, LIBRARY_FILE, RECORDING_ASIDE_FILE, RECORDING_FILE, SHARED_FILE};
use super::super::speed::{
    auto_memory_gb, auto_threads, logical_cpus, max_memory_gb, ram_gb, rate_for, secs_for, threads_for, Speed,
};
use super::super::verdict::{complete, coverage_percent, Judged};
use super::super::{kept, recorder};
use super::{
    cache_size, coverage, disk_total, game_enabled, game_path, scan_found, shared_on, GameState, Support, Unsupported,
    COMPLETE_UNKNOWN,
};

// Returns the game id argument when it names a known shader game.
pub(in crate::backend::shaders) fn shader_game_arg(args: &[Value], index: usize) -> Option<&str> {
    arg_str(args, index).filter(|id| game_profiles::shader_game_ids().any(|known| known == *id))
}

// Tells whether the caller asked for fresh cache figures instead of the remembered ones.
pub(super) fn wants_fresh(args: &[Value]) -> bool {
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
        let (view, speeds) = (recorder::session_view(), service.speeds());
        let games: Vec<Value> = game_profiles::shader_game_ids()
            .filter(|id| service.installed(id))
            .map(|id| game_status(&handle, id, view.as_ref(), &speeds))
            .collect();
        let used = vendor.map(cache::cache_used).unwrap_or(0);
        let fixed = caps.and_then(|c| c.fixed_cap_bytes).zip(vendor.map(cache::cap_used));
        let cleanup = super::super::d3dsdisk::cleanup();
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
        "cloud": super::super::cloud::status(),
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
fn game_status(app: &App, game_id: &str, view: Option<&SessionView>, speeds: &[Speed]) -> Value {
    let service = app.backend().shaders.clone();
    let shaders = game_profiles::shader_profile(game_profiles::profile(game_id));
    let judged = service.judge(game_id);
    let wants = judged.wants_compile();
    let Judged { support, gpu, cache, counts, status, plan_stale } = judged;
    let Support { api, dir, state, recorded: has_recording, verdict, .. } = support;
    let reason = verdict.err();
    let (items, pending) = (counts.items, counts.pending);
    let sized = |gpu: &Gpu| cache_size(game_id, &dir, &state, gpu, &counts, None);
    let windows = gpu.as_ref().and_then(|gpu| d3dsdisk::launched_bytes(app, game_id, &state, gpu));
    let driver = gpu.as_ref().and_then(|gpu| cache::on_disk_for(gpu.vendor, &state));
    let on_disk = disk_total(driver, windows);
    let size = gpu.as_ref().filter(|_| reason.is_none()).map(sized);
    let rate = gpu.as_ref().and_then(|gpu| rate_for(&state, &api, gpu, speeds, threads_for(app, false)));
    let block = recorder::record_block(app, game_id);
    let recordable = block.is_none();
    let live = recorder::live_status(&dir, view.filter(|_| recordable));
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
        "kept": gpu.as_ref().filter(|gpu| gpu.caps().keep_aside).map(|_| kept::kept_now(&dir)),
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
        "recorded": recorded,
        "recorderMissed": recordable && state.recorder_missed,
        "recordingBytes": recording_bytes(&dir),
        "recordingAsideBytes": file_bytes(&dir, RECORDING_ASIDE_FILE),
        "sharedBytes": file_bytes(&dir, SHARED_FILE),
        "libraryBytes": file_bytes(&dir, LIBRARY_FILE),
        "shared": use_shared.then(|| Library::pack_shaders(&dir, SHARED_FILE)).unwrap_or(0),
        "sharedPipelines": use_shared.then(|| Library::shared_pipelines(&dir)).unwrap_or(0),
        "cloud": super::super::cloud::game_json(&dir),
        "recorder": live,
        "recorderStays": stays,
    })
}

// Builds the last compile's time, duration, driver, API, cache size and counts for the page.
pub(super) fn last_compile(state: &GameState) -> Value {
    json!({
        "atMs": state.complete_ms.filter(|ms| *ms != COMPLETE_UNKNOWN).or(state.last_compile_ms),
        "secs": state.last_compile_secs,
        "driverVersion": Some(&state.driver_label).filter(|label| !label.is_empty()),
        "api": Some(&state.api).filter(|api| !api.is_empty()),
        "cacheBytes": state.cache_bytes,
        "counts": state.last,
    })
}
