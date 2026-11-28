// ------------ Uninstall Game ------------
// Deletes the game's files, forgets its saved install path and removes its mods, and reports anything that could not be deleted.

use std::path::{Path, PathBuf};
use std::time::Instant;

use serde_json::{json, Value};

use crate::backend::downloads::queue::{Phase, Update};
use crate::backend::system::fs_util::list_files;
use crate::backend::system::host::{self, App};
use crate::backend::{err_response, named_known_profile, ok_response, ok_with};
use super::super::game_profiles;
use super::{is_shared_folder, mark_uninstalling, remember_leftovers, resolved, running_refusal, REMOVE_RETRY_BUDGET_MS};
use super::move_game::{remove_root, remove_with_retry};

// Sends an uninstall progress update with the game's id added.
fn publish_uninstall_progress(app: &App, game_id: &str, update: impl Into<Update>, payload: Value) {
    let mut merged = json!({ "gameId": game_id });
    if let (Some(map), Value::Object(extra)) = (merged.as_object_mut(), payload) {
        map.extend(extra);
    }
    crate::backend::downloads::queue::publish(app, "uninstall-progress", update, merged);
}

// Forgets a game's install path and any unfinished install.
fn clear_install_record(app: &App, profile_id: &str) {
    crate::backend::system::config::set_config_value(app, &format!("games.{profile_id}.gamePath"), json!(""));
    crate::backend::downloads::file_channels::clear_pending_install(app, profile_id);
}

// Uninstalls a game, or discards its unfinished install when it has no saved path yet.
pub async fn uninstall_game(app: &App, target_game_id: Option<&str>) -> Value {
    let profile = match named_known_profile(target_game_id) {
        Ok(profile) => profile,
        Err(refusal) => return refusal,
    };
    let state = app.backend();
    let profile_id = game_profiles::profile_id(profile).to_string();
    let game_path = state.config.get(&format!("games.{profile_id}.gamePath"));
    let game_path = game_path.as_str().unwrap_or("").to_string();

    let send_progress = |update: Update, payload: Value| {
        publish_uninstall_progress(app, &profile_id, update, payload)
    };

    if game_path.is_empty() {
        let pending_path = state
            .config
            .get(&format!("games.{profile_id}.pendingInstall.path"))
            .as_str()
            .unwrap_or("")
            .to_string();
        if !pending_path.is_empty() {
            let Some(_mark) = mark_uninstalling(&profile_id) else {
                return err_response(format!(
                    "{} is already being uninstalled.",
                    game_profiles::display_name(profile)
                ));
            };
            if state.engine.queue.has_job_for(&profile_id) {
                return err_response(format!(
                    "{} has a download in progress. Cancel it on the Downloads page, then discard it.",
                    game_profiles::display_name(profile)
                ));
            }
            log::info!("Uninstall ({profile_id}): discarding the unfinished install at {pending_path}.");
            let (files, bytes) = crate::backend::downloads::file_channels::discard_partial_install(
                Path::new(&pending_path),
                &profile_id,
            )
            .await;
            log::info!(
                "Uninstall ({profile_id}): discarded {files} unfinished download file(s), {:.2} GB.",
                bytes as f64 / 1e9
            );
            crate::backend::downloads::file_channels::clear_pending_install(app, &profile_id);
        }
        send_progress(
            Phase::Done.into(),
            json!({ "percentage": 100, "status": "completed" }),
        );
        return ok_response();
    }
    if !Path::new(&game_path).exists() {
        let name = game_profiles::display_name(profile);
        let offline_root = crate::backend::system::fs_util::drive_root(&game_path)
            .filter(|root| !Path::new(root).is_dir());
        clear_install_record(app, &profile_id);
        send_progress(
            Phase::Downloading.into(),
            json!({ "percentage": 0 }),
        );
        if let Some(root) = offline_root {
            let message = format!(
                "The drive that holds {name} ({root}) isn't connected, so its files weren't deleted. {name} was removed from your library; delete {game_path} yourself after reconnecting the drive."
            );
            log::warn!("Uninstall ({profile_id}): {root} is not connected; cleared the record only ({game_path}).");
            remember_leftovers(&profile_id, Path::new(&game_path));
            send_progress(
                Update::new(Phase::Done).warning(true),
                json!({
                    "percentage": 100,
                    "status": "completed-with-warnings",
                    "message": message,
                }),
            );
            return ok_with(json!({ "warning": message, "path": game_path }));
        }
        log::warn!(
            "Uninstall: {profile_id} path missing on disk; clearing launcher record ({game_path})."
        );
        crate::backend::mods::remove_game_mods(app, profile).await;
        send_progress(
            Phase::Done.into(),
            json!({
                "percentage": 100,
                "status": "completed",
                "message": format!("{name}'s folder was already gone, so it was only removed from your library."),
            }),
        );
        return ok_response();
    }

    if let Some(app_id) = crate::backend::downloads::file_channels::steam_copy_at(&game_path, profile).await {
        let name = game_profiles::display_name(profile);
        let Some(steam_exe) = super::super::steam::steam_exe() else {
            let message = format!(
                "{name} is installed through Steam, and Steam could not be found on this PC. Uninstall it from your Steam library. Nothing was deleted."
            );
            log::warn!("Uninstall ({profile_id}): Steam copy (app {app_id}) but no steam.exe; deleted nothing.");
            send_progress(
                Phase::Error.into(),
                json!({
                    "percentage": 100,
                    "status": "error",
                    "error": message,
                }),
            );
            return err_response(message);
        };
        if let Err(e) = super::super::steam::request_uninstall(&steam_exe, &app_id).await {
            log::error!("Uninstall ({profile_id}): could not hand the uninstall to Steam: {e}");
            let message = format!("Couldn't start Steam: {e}");
            send_progress(
                Phase::Error.into(),
                json!({
                    "percentage": 100,
                    "status": "error",
                    "error": message,
                }),
            );
            return err_response(message);
        }
        log::info!("Uninstall ({profile_id}): handed the Steam copy (app {app_id}) to Steam and removed it from the library.");
        clear_install_record(app, &profile_id);
        crate::backend::mods::remove_game_mods(app, profile).await;
        send_progress(
            Phase::Done.into(),
            json!({ "percentage": 100, "status": "completed" }),
        );
        return ok_with(json!({ "steamManaged": true, "appId": app_id }));
    }

    let Some(_mark) = mark_uninstalling(&profile_id) else {
        return err_response(format!(
            "{} is already being uninstalled.",
            game_profiles::display_name(profile)
        ));
    };
    if state.engine.queue.has_job_for(&profile_id) {
        return err_response(format!(
            "{} has a download, repair or move in progress. Cancel it on the Downloads page, then uninstall.",
            game_profiles::display_name(profile)
        ));
    }
    if let Some(message) = running_refusal(app, profile).await {
        return err_response(message);
    }

    let real_path = resolved(Path::new(&game_path));
    if is_shared_folder(app, &profile_id, &game_path) {
        let message = format!(
            "Peebify removed {} from the launcher but did not delete {game_path}, because that folder is not used by this game alone. Delete the game files there yourself if needed.",
            game_profiles::display_name(profile)
        );
        log::warn!("Uninstall ({profile_id}): refused to delete {game_path} ({real_path}).");
        clear_install_record(app, &profile_id);
        crate::backend::mods::remove_game_mods(app, profile).await;
        remember_leftovers(&profile_id, Path::new(&game_path));
        send_progress(
            Phase::Downloading.into(),
            json!({ "percentage": 0 }),
        );
        send_progress(
            Update::new(Phase::Done).warning(true),
            json!({
                "percentage": 100,
                "status": "completed-with-warnings",
                "message": message,
            }),
        );
        return ok_with(json!({ "warning": message, "path": game_path }));
    }

    let probe = PathBuf::from(&game_path);
    let protected_by_windows =
        host::spawn_blocking(move || crate::backend::system::fs_util::dir_denies_writes(&probe))
            .await
            .unwrap_or(false);
    if protected_by_windows {
        let name = game_profiles::display_name(profile);
        log::warn!("Uninstall ({profile_id}): {game_path} refuses writes, so nothing was deleted.");
        return err_response(format!(
            "Windows protects {game_path}, so Peebify can't delete it. Uninstall {name} with its official launcher."
        ));
    }

    log::info!("Uninstalling {profile_id} from {game_path}...");
    state.shaders.on_game_uninstalled(&profile_id).await;
    let started = Instant::now();
    let app_for_task = app.clone();
    let profile_id_task = profile_id.clone();
    let game_path_buf = PathBuf::from(&game_path);

    let outcome = host::spawn_blocking(move || {
        let app = app_for_task;
        let profile_id = profile_id_task;
        let send = |payload: Value| {
            publish_uninstall_progress(&app, &profile_id, Phase::Downloading, payload)
        };

        send(json!({ "percentage": 0 }));
        let files = list_files(&game_path_buf);
        let total_files = files.len();

        let mut failures: Vec<Value> = Vec::new();
        let mut deleted: usize = 0;
        let mut removed_bytes: u64 = 0;
        let mut last_emit: i64 = 0;
        let mut budget_ms = REMOVE_RETRY_BUDGET_MS;

        for (file, size) in &files {
            match remove_with_retry(file, &mut budget_ms) {
                Ok(()) => {
                    deleted += 1;
                    removed_bytes += size;
                }
                Err(e) => {
                    log::warn!("Uninstall: failed to remove {}: {e}", file.display());
                    failures.push(json!({ "file": file.to_string_lossy(), "error": e }));
                }
            }
            let now = chrono::Utc::now().timestamp_millis();
            if now - last_emit >= 100 || deleted == total_files {
                last_emit = now;
                send(json!({
                    "percentage": if total_files > 0 { (deleted as f64 / total_files as f64) * 100.0 } else { 100.0 },
                }));
            }
        }

        if let Err(e) = remove_root(&game_path_buf) {
            log::warn!(
                "Uninstall: root removal failed for {}: {e}",
                game_path_buf.display()
            );
            failures.push(json!({ "file": game_path_buf.to_string_lossy(), "error": e }));
        }

        (deleted, total_files, removed_bytes, failures)
    })
    .await;

    let (deleted, total_files, removed_bytes, failures) = match outcome {
        Ok(v) => v,
        Err(e) => {
            log::error!(
                "Uninstall ({profile_id}) failed after {:.1} s: {e}",
                started.elapsed().as_secs_f64()
            );
            crate::backend::system::config::set_config_value(app, &format!("games.{profile_id}.gamePath"), json!(""));
            send_progress(
                Phase::Error.into(),
                json!({ "percentage": 100, "status": "error", "error": e.to_string() }),
            );
            return err_response(format!("Uninstall failed: {e}"));
        }
    };

    clear_install_record(app, &profile_id);
    crate::backend::mods::remove_game_mods(app, profile).await;

    log::info!(
        "Uninstall {profile_id}: removed {deleted} of {total_files} files ({:.2} GB) in {:.1} s, {} failures.",
        peebify_transfer::progress::gib(removed_bytes as f64),
        started.elapsed().as_secs_f64(),
        failures.len()
    );

    let summary = (!failures.is_empty()).then(|| {
        format!(
            "Removed {deleted} of {total_files} files. {} item{} could not be removed (likely held by another program or antivirus). Delete the leftovers manually if needed.",
            failures.len(),
            if failures.len() == 1 { "" } else { "s" }
        )
    });
    if summary.is_some() {
        remember_leftovers(&profile_id, Path::new(&game_path));
    }
    send_progress(
        Update::new(Phase::Done).warning(summary.is_some()),
        json!({
            "percentage": 100,
            "status": if summary.is_some() { "completed-with-warnings" } else { "completed" },
            "message": summary,
        }),
    );

    if let Some(summary) = summary {
        log::warn!("Uninstall ({profile_id}): {summary}");
        return ok_with(json!({ "warning": summary, "path": game_path }));
    }

    log::info!("Game ({profile_id}) uninstalled successfully ({deleted} files).");
    ok_response()
}
