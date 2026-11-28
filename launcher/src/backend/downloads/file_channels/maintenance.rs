// ------------ Repair, Clean-up, Move And Uninstall Commands ------------
// The commands behind a game's Repair, Clean up, Move and Uninstall buttons, the install folder picker and the
// leftover folder.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::backend::system::fs_util::dialog::{pick_folder, Pick};
use crate::backend::system::host::App;
use crate::backend::{
    arg_str, err_response, library::{game_file_ops, game_profiles}, named_known_profile, ok_response, resolve_profile,
};
use super::super::engine::{self, JobCore, JobKind, CLEANUP_KIND};
use super::super::queue::{Phase, Update};
use super::{
    configured_game_path, enqueue_or_refuse, install_blocker, missing_install, pools, refuse_beside_download,
    run_queued, steam_copy_at, PreparedStart,
};
use super::download::{cancel_queued, profile_arg};

// ------------ Repair Commands ------------
// Full and quick repair, plus pause, resume and cancel for repairs and moves.

// Checks the game can be repaired and queues a full or quick repair, ignoring a duplicate request.
async fn handle_repair_request(app: &App, mode: &str, game_id: Option<&str>) -> Value {
    let profile = match resolve_profile(app, game_id) {
        Ok(profile) => profile,
        Err(refusal) => return refusal,
    };
    let profile_id = game_profiles::profile_id(profile).to_string();
    let game_path = configured_game_path(app, &profile_id);
    if game_path.is_empty() {
        log::warn!(
            "Repair attempted without a configured game path (mode: {mode}, game: {profile_id})."
        );
        return err_response("Game path is not configured.");
    }
    if !game_profiles::is_managed(profile) {
        return err_response(format!(
            "{} repair is not managed by Peebify Launcher yet.",
            game_profiles::display_name(profile)
        ));
    }
    if let Some(missing) = missing_install(profile, &game_path).await {
        log::warn!("Refusing to repair {profile_id}: {missing}");
        return err_response(missing);
    }

    let pools = pools(app);
    let repair_active = pools
        .queue
        .current_meta()
        .is_some_and(|m| m.game_id == profile_id && m.op_type == "repair");
    if repair_active || pools.queue.has_pending(&profile_id, Some("repair")) {
        log::info!("A repair for {profile_id} is already running or queued; ignoring the new {mode} request.");
        return ok_response();
    }
    if let Some(refusal) = refuse_beside_download(app, &profile_id, "repair") {
        return refusal;
    }

    let manager = pools.repair_manager(app, profile);
    let mode = mode.to_string();
    let run = Box::pin({
        let manager = Arc::clone(&manager);
        let app = app.clone();
        let profile_id = profile_id.clone();
        async move {
            manager.prepare_start();
            let _prepared = PreparedStart(|| manager.abandon_start());
            let game_path = configured_game_path(&app, &profile_id);
            if let Some(problem) = install_blocker(profile, &game_path, "Game path is not configured.").await {
                log::warn!("Repair of {profile_id} stopped before it began: {problem}");
                super::super::queue::publish(
                    &app,
                    "repair-progress",
                    Phase::Error,
                    json!({
                        "status": super::super::engine::status::ERROR,
                        "gameId": profile_id,
                        "error": problem,
                    }),
                );
                return err_response(problem);
            }
            manager.repair_game(Path::new(&game_path), &mode).await;
            app.backend().shaders.on_game_updated(&profile_id);
            Value::Null
        }
    });
    match enqueue_or_refuse(app, &profile_id, "repair", "repair", "repair-progress", run) {
        Ok(_) => ok_response(),
        Err(refusal) => {
            log::info!("Repair of {profile_id} was refused before it was queued.");
            refusal
        }
    }
}

// Starts a full repair of the game.
pub(in crate::backend) async fn start_repair(app: &App, args: &[Value]) -> Result<Value, String> {
    Ok(handle_repair_request(app, "full", arg_str(args, 0)).await)
}

// Starts a quick repair of the game.
pub(in crate::backend) async fn start_quick_repair(app: &App, args: &[Value]) -> Result<Value, String> {
    Ok(handle_repair_request(app, "quick", arg_str(args, 0)).await)
}

// Cancels the game's queued or running repair.
pub(in crate::backend) async fn cancel_repair(app: &App, args: &[Value]) -> Result<Value, String> {
    let (_, profile_id) = match profile_arg(app, args) {
        Ok(resolved) => resolved,
        Err(refusal) => return Ok(refusal),
    };
    if cancel_queued(app, profile_id, "repair", "repair-progress", false) {
        return Ok(ok_response());
    }
    let mgr = pools(app).repairs.lock().get(profile_id).cloned();
    match mgr {
        Some(mgr) => mgr.cancel_repair(),
        None => log::info!("cancel-repair for {profile_id}: nothing to cancel."),
    }
    Ok(ok_response())
}

// Cancels the game's queued or running folder move.
pub(in crate::backend) async fn cancel_move(app: &App, args: &[Value]) -> Result<Value, String> {
    let (_, profile_id) = match profile_arg(app, args) {
        Ok(resolved) => resolved,
        Err(refusal) => return Ok(refusal),
    };
    if cancel_queued(app, profile_id, "move", "move-progress", true) {
        return Ok(ok_response());
    }
    if !game_file_ops::cancel_running_move(profile_id) {
        log::info!("cancel-move for {profile_id}: no move to cancel.");
    }
    Ok(ok_response())
}

// Pauses the game's running repair, doing nothing when there is none.
pub(in crate::backend) async fn pause_repair(app: &App, args: &[Value]) -> Result<Value, String> {
    let (_, profile_id) = match profile_arg(app, args) {
        Ok(resolved) => resolved,
        Err(refusal) => return Ok(refusal),
    };
    if let Some(mgr) = pools(app).repairs.lock().get(profile_id) {
        mgr.pause_repair();
    }
    Ok(ok_response())
}

// Resumes the game's repair unless it is parked behind a prioritized job.
pub(in crate::backend) async fn resume_repair(app: &App, args: &[Value]) -> Result<Value, String> {
    let (_, profile_id) = match profile_arg(app, args) {
        Ok(resolved) => resolved,
        Err(refusal) => return Ok(refusal),
    };
    let pools = pools(app);
    if pools.queue.has_parked(profile_id) {
        log::info!(
            "resume-repair for {profile_id}: parked behind a prioritized op, it resumes when that finishes."
        );
        return Ok(ok_response());
    }
    if let Some(mgr) = pools.repairs.lock().get(profile_id) {
        mgr.resume_repair();
    }
    Ok(ok_response())
}

// ------------ Clean-up Commands ------------
// Queues the clean-up an update's Finalizing stage runs, on its own, and cancels it while it waits or runs.

// Queues a clean-up of the game's folder after checking the install is there.
pub(in crate::backend) async fn clean_game_files(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let profile_id = game_profiles::profile_id(profile).to_string();
    if !game_profiles::is_managed(profile) {
        return Ok(err_response(format!(
            "{} clean-up is not managed by Peebify Launcher yet.",
            game_profiles::display_name(profile)
        )));
    }
    let game_path = configured_game_path(app, &profile_id);
    if let Some(problem) = install_blocker(profile, &game_path, "Game path is not configured.").await {
        log::warn!("Refusing to clean up {profile_id}: {problem}");
        return Ok(err_response(problem));
    }

    let app_for_job = app.clone();
    let id = profile_id.clone();
    let run = Box::pin(async move {
        let game_path = configured_game_path(&app_for_job, &id);
        if let Some(problem) = install_blocker(profile, &game_path, "Game path is not configured.").await {
            log::warn!("Clean-up of {id} stopped before it began: {problem}");
            super::super::queue::publish(
                &app_for_job,
                "download-progress",
                Update::new(Phase::Error).kind(CLEANUP_KIND),
                json!({ "status": super::super::engine::status::ERROR, "gameId": id, "error": problem }),
            );
            return err_response(problem);
        }
        let job = JobCore::new(app_for_job.clone(), JobKind::Cleanup, profile);
        job.prepare_start();
        let pools = pools(&app_for_job);
        pools.cleanups.lock().insert(id.clone(), Arc::clone(&job));
        let reply = engine::clean_up(&job, Path::new(&game_path)).await;
        pools.cleanups.lock().remove(&id);
        reply
    });
    Ok(run_queued(app, &profile_id, CLEANUP_KIND, CLEANUP_KIND, "download-progress", run).await)
}

// Cancels the game's queued or running clean-up.
pub(in crate::backend) async fn cancel_cleanup(app: &App, args: &[Value]) -> Result<Value, String> {
    let (_, profile_id) = match profile_arg(app, args) {
        Ok(resolved) => resolved,
        Err(refusal) => return Ok(refusal),
    };
    if cancel_queued(app, profile_id, CLEANUP_KIND, "download-progress", true) {
        return Ok(ok_response());
    }
    let job = pools(app).cleanups.lock().get(profile_id).cloned();
    match job {
        Some(job) => job.cancel(),
        None => log::info!("cancel-cleanup for {profile_id}: nothing to cancel."),
    }
    Ok(ok_response())
}

// ------------ Move And Uninstall Commands ------------
// Moving a game's folder, uninstalling it, its leftover folder and the custom install folder picker.

// Asks where to move the game and queues the move, refusing a running game or a Steam copy.
pub(in crate::backend) async fn move_game_location(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match named_known_profile(arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    if let Some(refusal) = game_file_ops::refuse_if_running(app, profile).await {
        return Ok(refusal);
    }
    let profile_id = game_profiles::profile_id(profile).to_string();
    if let Some(refusal) = refuse_beside_download(app, &profile_id, "move") {
        return Ok(refusal);
    }
    let old_path = configured_game_path(app, &profile_id);
    if old_path.is_empty() {
        return Ok(err_response("Current game path is not set."));
    }
    if let Some(app_id) = steam_copy_at(&old_path, profile).await {
        log::info!("Refusing to move {profile_id} because it is the Steam copy (app {app_id}).");
        return Ok(err_response(format!(
            "{} is installed through Steam. Move it from Steam under Properties, Installed Files, then use Locate to point Peebify at the new folder.",
            game_profiles::display_name(profile)
        )));
    }

    let new_path = match game_file_ops::pick_move_destination(profile, &old_path).await? {
        Ok(path) => path,
        Err(early_response) => return Ok(early_response),
    };

    let app_for_job = app.clone();
    let run = Box::pin(async move {
        game_file_ops::run_move(&app_for_job, profile, PathBuf::from(old_path), new_path).await
    });
    Ok(run_queued(app, &profile_id, "move", "move", "move-progress", run).await)
}

// Uninstalls the named game.
pub(in crate::backend) async fn uninstall_game(app: &App, args: &[Value]) -> Result<Value, String> {
    let target = arg_str(args, 0).map(str::to_string);
    Ok(game_file_ops::uninstall_game(app, target.as_deref()).await)
}

// Opens the folder an uninstall left behind for the named game.
pub(in crate::backend) async fn open_leftover_folder(args: &[Value]) -> Result<Value, String> {
    Ok(game_file_ops::open_leftover_folder(arg_str(args, 0)).await)
}

// Shows a folder picker for a custom install folder and returns the pick or that it was cancelled.
pub(in crate::backend) async fn select_install_directory(_app: &App) -> Result<Value, String> {
    let path = pick_folder(
        Pick {
            title: "Select Custom Installation Folder".into(),
            ..Pick::default()
        },
    )
    .await?;
    Ok(json!({ "canceled": path.is_none(), "path": path }))
}
