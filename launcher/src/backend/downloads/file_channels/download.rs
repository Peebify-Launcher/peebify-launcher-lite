// ------------ Download Commands ------------
// Start, pause, resume, cancel and prioritize a game download or update.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::backend::system::fs_util::dialog::{pick_folder, Pick};
use crate::backend::system::host::{self, App};
use crate::backend::{
    arg_str, err_response, library::{game_file_ops, game_profiles}, ok_response, ok_with, resolve_profile,
};
use super::super::manifest;
use super::super::queue::Phase;
use super::{
    cancelled_before_start, configured_game_path, discard_cancelled_install, drive_offline_error,
    forget_pending_install, nested_install_dir, pending_install_key, pools, record_pending_install,
    renderer_install_path_refusal, run_queued, with_game_folder, PreparedStart,
};

const LIVE_VERSION: &str = "default";

// Returns the refusal for any version channel other than the live one.
pub(super) fn unsupported_channel(version_type: &str) -> Option<String> {
    (version_type != LIVE_VERSION).then(|| {
        format!(
            "The '{version_type}' version cannot be installed yet. Only the live version is supported, so nothing was written to the game folder."
        )
    })
}

// Starts a game's install or update after checking the folder, then records the final game path.
pub(in crate::backend) async fn start_download(app: &App, args: &[Value]) -> Result<Value, String> {
    let opts = args.first().cloned().unwrap_or(Value::Null);
    let requested_game_id = opts
        .get("gameId")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let version_type = opts
        .get("versionType")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_string();
    if let Some(refusal) = unsupported_channel(&version_type) {
        return Ok(err_response(refusal));
    }
    if crate::backend::debug_quiet_run() {
        log::info!("A quiet debug run never downloads, so {opts} was not started.");
        return Ok(err_response("A quiet debug run never downloads."));
    }
    let profile = match resolve_profile(app, requested_game_id.as_deref()) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let profile_id = game_profiles::profile_id(profile).to_string();

    if !game_profiles::is_managed(profile) {
        return Ok(err_response(format!(
            "{} install/update isn't managed by Peebify Launcher yet. Install it with the official launcher, then use \"Locate existing install\".",
            game_profiles::display_name(profile)
        )));
    }

    if pools(app).queue.has_download_for(&profile_id) {
        log::info!("A download for {profile_id} is already running or queued, so the new request joins it.");
        return Ok(super::super::queue::already_queued(&profile_id));
    }

    let state = app.backend();
    let previous_path = configured_game_path(app, &profile_id);
    let was_installed = if previous_path.is_empty() {
        false
    } else {
        let prev = previous_path.clone();
        host::spawn_blocking(move || {
            game_profiles::validate_game_path_for_profile(&prev, profile).is_valid
        })
        .await
        .unwrap_or(false)
    };

    let mut selected_path = opts
        .get("installPath")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| previous_path.clone());

    let recorded_pending = state
        .config
        .get(&format!("{}.path", pending_install_key(&profile_id)))
        .as_str()
        .map(str::to_string);
    let known_path = crate::backend::system::fs_util::same_path(&selected_path, &previous_path)
        || recorded_pending
            .as_deref()
            .is_some_and(|p| crate::backend::system::fs_util::same_path(p, &selected_path));
    if !selected_path.is_empty() && !known_path {
        if let Some(refusal) = renderer_install_path_refusal(profile, &selected_path) {
            log::warn!("Refusing to download {profile_id} into {selected_path}: {refusal}");
            return Ok(err_response(refusal));
        }
    }

    if was_installed && !crate::backend::system::fs_util::same_path(&selected_path, &previous_path) {
        let pending_path = state
            .config
            .get(&format!("{}.path", pending_install_key(&profile_id)));
        if pending_path.as_str().is_some_and(|p| crate::backend::system::fs_util::same_path(p, &selected_path)) {
            log::info!(
                "{profile_id} is installed at {previous_path}, so its stale unfinished-install path {selected_path} is not used."
            );
            selected_path = previous_path.clone();
        }
    }

    if selected_path.is_empty() {
        let picked = pick_folder(
            Pick {
                title: "Select Installation Folder".into(),
                default_path: crate::backend::system::config::browse_start_dir(app, profile),
                ..Pick::default()
            },
        )
        .await?;
        match picked {
            Some(p) => {
                selected_path = with_game_folder(&p, &game_profiles::install_folder_name(profile));
                let target = Path::new(&selected_path);
                if !target.exists() {
                    if let Some(too_deep) = game_profiles::path_budget_error(target, profile) {
                        return Ok(err_response(too_deep));
                    }
                }
            }
            None => {
                return Ok(json!({
                    "success": false,
                    "cancelled": true,
                    "error": "Installation path not selected.",
                }))
            }
        }
    }

    if let Some(offline) = drive_offline_error(game_profiles::display_name(profile), &selected_path)
    {
        log::warn!("Refusing to download {profile_id}: {offline}");
        return Ok(err_response(offline));
    }

    if !was_installed && game_file_ops::inside_launcher_payload(Path::new(&selected_path)) {
        log::warn!("Refusing to download {profile_id} into the launcher's own folder: {selected_path}");
        return Ok(err_response(game_file_ops::LAUNCHER_PAYLOAD));
    }

    let defer_if_busy = opts.get("deferIfBusy") == Some(&Value::Bool(true));
    if was_installed && !defer_if_busy {
        if let Some(refusal) = game_file_ops::refuse_if_running(app, profile).await {
            return Ok(refusal);
        }
    }

    let previous_pending = state.config.get(&pending_install_key(&profile_id));
    let had_pending = !previous_pending.is_null();
    record_pending_install(app, &profile_id, &selected_path, &version_type);

    let manager = pools(app).download_manager(app, profile);
    let install_path = PathBuf::from(&selected_path);
    let path_was_empty = previous_path.is_empty();
    let in_place = was_installed && crate::backend::system::fs_util::same_path(&selected_path, &previous_path);
    let ran = Arc::new(AtomicBool::new(false));
    let run = Box::pin({
        let manager = Arc::clone(&manager);
        let install_path = install_path.clone();
        let app = app.clone();
        let game_id = profile_id.clone();
        let ran = Arc::clone(&ran);
        async move {
            ran.store(true, Ordering::SeqCst);
            manager.prepare_start();
            let _prepared = PreparedStart(|| manager.abandon_start());
            if defer_if_busy {
                if let Some(busy) = crate::backend::library::game_manager::busy_reason(&app, &game_id).await {
                    forget_pending_install(&app, &game_id);
                    if manager.start_cancelled() {
                        return cancelled_before_start(&app, &game_id);
                    }
                    super::super::queue::publish(
                        &app,
                        "download-progress",
                        Phase::Deferred,
                        json!({ "status": "Deferred", "gameId": game_id, "percentage": 0 }),
                    );
                    return json!({
                        "success": false,
                        "deferredBusy": busy,
                        "gameId": game_id,
                        "error": "Update deferred while a game is running.",
                    });
                }
            }
            if was_installed {
                if let Some(message) =
                    game_file_ops::running_refusal(&app, profile).await
                {
                    if !had_pending {
                        forget_pending_install(&app, &game_id);
                    }
                    if manager.start_cancelled() {
                        return cancelled_before_start(&app, &game_id);
                    }
                    super::super::queue::publish(
                        &app,
                        "download-progress",
                        Phase::Error,
                        json!({
                            "status": "Error",
                            "gameId": game_id,
                            "percentage": 0,
                            "error": message,
                        }),
                    );
                    return json!({
                        "success": false,
                        "gameRunning": true,
                        "gameId": game_id,
                        "error": message,
                    });
                }
            } else {
                crate::backend::system::fs_util::create_shared_root_for(
                    &install_path,
                    &game_profiles::system_drive_games_root(),
                );
            }
            let on_complete: super::super::engine::CompletionHook = {
                let app = app.clone();
                let game_id = game_id.clone();
                Box::new(move |path: PathBuf| {
                    let final_path = nested_install_dir(profile, &path).unwrap_or(path);
                    crate::backend::system::config::set_config_value(
                        &app,
                        &format!("games.{game_id}.gamePath"),
                        json!(final_path.to_string_lossy()),
                    );
                    forget_pending_install(&app, &game_id);
                })
            };
            let result = manager
                .download_game_with(&install_path, in_place, Some(on_complete))
                .await;
            if result.get("cancelled") == Some(&Value::Bool(true)) {
                if !was_installed {
                    discard_cancelled_install(&game_id, &install_path).await;
                    if path_was_empty {
                        crate::backend::system::config::set_config_value(
                            &app,
                            &format!("games.{game_id}.gamePath"),
                            json!(""),
                        );
                    }
                }
                forget_pending_install(&app, &game_id);
            }
            result
        }
    });
    let kind = if was_installed { "update" } else { "install" };
    let result = run_queued(app, &profile_id, "download", kind, "download-progress", run).await;

    if result.get("alreadyQueued") == Some(&Value::Bool(true)) {
        return Ok(result);
    }

    if result.get("deferredBusy").is_some_and(Value::is_string)
        || result.get("gameRunning") == Some(&Value::Bool(true))
    {
        return Ok(result);
    }

    if result["success"] == Value::Bool(true) {
        forget_pending_install(app, &profile_id);
        let mut final_path = result
            .get("installPath")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| selected_path.clone());

        let base = PathBuf::from(&selected_path);
        let resolved =
            host::spawn_blocking(move || nested_install_dir(profile, &base))
                .await
                .ok()
                .flatten();
        if let Some(resolved) = resolved {
            final_path = resolved.to_string_lossy().to_string();
        }

        crate::backend::system::config::set_config_value(
            app,
            &format!("games.{profile_id}.gamePath"),
            json!(final_path),
        );
        let _ = app.emit(
            "installation-complete",
            json!({
                "gamePath": final_path,
                "version": result.get("version").cloned().unwrap_or(Value::Null),
                "gameId": profile_id,
            }),
        );
        app.backend().shaders.on_game_updated(&profile_id);
        crate::backend::system::platform::notify_if_backgrounded(
            app,
            &format!("{} is ready", game_profiles::display_name(profile)),
            "Download complete. The game is ready to play.",
        );
    } else {
        let error = result
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let cancelled = result.get("cancelled") == Some(&Value::Bool(true));
        if !cancelled && !error.is_empty() {
            crate::backend::system::platform::notify_if_backgrounded(
                app,
                &format!("{} download failed", game_profiles::display_name(profile)),
                &error,
            );
        }
        if cancelled && !ran.load(Ordering::SeqCst) {
            if !was_installed {
                if let Some(path) = previous_pending.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()) {
                    discard_cancelled_install(&profile_id, Path::new(path)).await;
                }
                if path_was_empty {
                    crate::backend::system::config::set_config_value(
                        app,
                        &format!("games.{profile_id}.gamePath"),
                        json!(""),
                    );
                }
            }
            forget_pending_install(app, &profile_id);
        }
        if !cancelled && !was_installed && path_was_empty {
            crate::backend::system::config::set_config_value(
                app,
                &format!("games.{profile_id}.gamePath"),
                json!(""),
            );
        }
    }

    Ok(result)
}

// Resolves the game named by the first argument and returns its profile and id.
pub(super) fn profile_arg(app: &App, args: &[Value]) -> Result<(&'static Value, &'static str), Value> {
    let profile = resolve_profile(app, arg_str(args, 0))?;
    Ok((profile, game_profiles::profile_id(profile)))
}

// Cancels the game's queued job of that kind and tells whether one was removed.
pub(super) fn cancel_queued(
    app: &App,
    profile_id: &str,
    kind: &str,
    event: &str,
    percentage: bool,
) -> bool {
    let pools = pools(app);
    if !pools.queue.cancel_pending(profile_id, Some(kind)) {
        return false;
    }
    let running = pools
        .queue
        .current_meta()
        .is_some_and(|m| m.game_id == profile_id)
        || pools.queue.has_parked(profile_id);
    if running {
        log::info!(
            "Removed a queued {kind} for {profile_id} while another of its operations runs."
        );
        return true;
    }
    let mut payload = json!({ "status": "Cancelled", "gameId": profile_id });
    if percentage {
        if let Some(map) = payload.as_object_mut() {
            map.insert("percentage".to_string(), json!(0));
        }
    }
    super::super::queue::publish(app, event, Phase::Cancelled, payload);
    true
}

// Pauses the game's running download, doing nothing when there is none.
pub(in crate::backend) async fn pause_download(app: &App, args: &[Value]) -> Result<Value, String> {
    let (_, profile_id) = match profile_arg(app, args) {
        Ok(resolved) => resolved,
        Err(refusal) => return Ok(refusal),
    };
    if let Some(mgr) = pools(app).existing_download_manager(profile_id) {
        mgr.pause_download();
    }
    Ok(ok_response())
}

// Lets the game's download and repair keep running while a game is being played.
pub(in crate::backend) async fn keep_going_while_playing(app: &App, args: &[Value]) -> Result<Value, String> {
    let (_, profile_id) = match profile_arg(app, args) {
        Ok(resolved) => resolved,
        Err(refusal) => return Ok(refusal),
    };
    let pools = pools(app);
    if let Some(mgr) = pools.existing_download_manager(profile_id) {
        mgr.keep_downloading_while_playing();
    }
    if let Some(mgr) = pools.existing_repair_manager(profile_id) {
        mgr.keep_repairing_while_playing();
    }
    Ok(ok_response())
}

// Resumes the game's download unless it is parked behind a prioritized job.
pub(in crate::backend) async fn resume_download(app: &App, args: &[Value]) -> Result<Value, String> {
    let (_, profile_id) = match profile_arg(app, args) {
        Ok(resolved) => resolved,
        Err(refusal) => return Ok(refusal),
    };
    let pools = pools(app);
    if pools.queue.has_parked(profile_id) {
        log::info!(
            "resume-download for {profile_id}: parked behind a prioritized op, it resumes when that finishes."
        );
        return Ok(ok_response());
    }
    if let Some(mgr) = pools.existing_download_manager(profile_id) {
        mgr.resume_download();
    }
    Ok(ok_response())
}

// Cancels the game's queued or running download and forgets its unfinished install.
pub(in crate::backend) async fn cancel_download(app: &App, args: &[Value]) -> Result<Value, String> {
    let (profile, profile_id) = match profile_arg(app, args) {
        Ok(resolved) => resolved,
        Err(refusal) => return Ok(refusal),
    };
    manifest::publisher(profile).forget_pending(app, profile_id);
    let pools = pools(app);
    if pools.queue.has_pending(profile_id, Some("download")) || pools.queue.download_in_flight(profile_id) {
        forget_pending_install(app, profile_id);
    }
    if cancel_queued(app, profile_id, "download", "download-progress", true) {
        return Ok(ok_response());
    }
    match pools.existing_download_manager(profile_id) {
        Some(mgr) => mgr.cancel_download(),
        None => log::info!("cancel-download for {profile_id}: nothing to cancel."),
    }
    Ok(ok_response())
}

// Moves the game to the front of the queue and parks the running job when it can pause.
pub(in crate::backend) async fn prioritize_download(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let profile_id = game_profiles::profile_id(profile);
    let pools = pools(app);
    if pools
        .queue
        .current_meta()
        .map(|m| m.game_id == profile_id)
        .unwrap_or(false)
    {
        return Ok(ok_response());
    }
    if !pools.queue.prioritize(profile_id) {
        return Ok(ok_response());
    }
    let Some(active) = pools.queue.current_meta() else {
        return Ok(ok_response());
    };
    if active.game_id == profile_id {
        return Ok(ok_response());
    }
    let defer = |other: &str| -> Result<Value, String> {
        log::info!(
            "Moved {profile_id} to the front of the queue; it starts after the current {other} for {} finishes.",
            active.game_id
        );
        Ok(ok_with(json!({
            "deferred": format!(
                "{} starts after the current {other} finishes.",
                game_profiles::display_name(profile)
            ),
        })))
    };
    match active.op_type.as_str() {
        "download" => {
            let Some(mgr) = pools.existing_download_manager(&active.game_id) else {
                return defer("download");
            };
            if mgr.is_extracting() {
                log::info!(
                    "Moved {profile_id} to the front of the queue; it starts after {} finishes unpacking.",
                    active.game_id
                );
                return Ok(ok_with(json!({
                    "deferred": format!(
                        "{} starts after the current install finishes unpacking.",
                        game_profiles::display_name(profile)
                    ),
                })));
            }
            let was_paused = mgr.is_paused();
            mgr.pause_download();
            if !mgr.is_paused() {
                return defer("download");
            }
            if !pools.queue.park_current(active.id, was_paused) && !was_paused {
                mgr.resume_download();
            }
        }
        "repair" => {
            let mgr = pools.repairs.lock().get(&active.game_id).cloned();
            let Some(mgr) = mgr else {
                return defer("repair");
            };
            let was_paused = mgr.is_paused();
            mgr.pause_repair();
            if !mgr.is_paused() {
                return defer("repair");
            }
            if !pools.queue.park_current(active.id, was_paused) && !was_paused {
                mgr.resume_repair();
            }
        }
        other => return defer(other),
    }
    Ok(ok_response())
}
