// ------------ Shaders IPC ------------
// The channels the Shaders page calls for a game: compile, skip, delete the recording and clear what was kept.

use std::sync::Arc;

use serde_json::{json, Value};

use crate::backend::system::host::App;
use crate::backend::library::game_profiles;
use super::super::{err_response, ok_response, ok_with};
use super::careful::CAREFUL_FILE;
use super::d3dscache::When;
use super::queue::ids_arg;
use super::status::{
    cleared_state, game_dir, shader_game_arg, update_state, CRASHED_FILE, FAILED_FILE, PLAN_FILE, WARMED_FILE,
};
use super::{kept, recorder, verdict, warm, ShaderService};

// Returns the launcher's shader service.
pub(in crate::backend) fn service(app: &App) -> Arc<ShaderService> {
    Arc::clone(&app.backend().shaders)
}

// Compiles the given known games now.
pub async fn compile(app: &App, args: &[Value]) -> Result<Value, String> {
    let ids: Vec<String> =
        ids_arg(args).into_iter().filter(|id| game_profiles::shader_game_ids().any(|known| known == id)).collect();
    if ids.is_empty() {
        return Ok(err_response("Unknown game"));
    }
    Ok(match service(app).compile_now(&ids) {
        Ok(()) => ok_response(),
        Err(message) => err_response(message),
    })
}

// Skips the game's waiting compile.
pub async fn skip(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(game_id) = shader_game_arg(args, 0) else {
        return Ok(err_response("Unknown game"));
    };
    Ok(ok_with(json!({ "skipped": service(app).skip(game_id) })))
}

// Deletes the game's shader recording once the game is closed and its job has stopped.
pub async fn delete_recording(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(game_id) = shader_game_arg(args, 0) else {
        return Ok(err_response("Unknown game"));
    };
    if app.backend().game.is_game_active_id(game_id) {
        return Ok(err_response("Close the game before deleting its recording."));
    }
    let service = service(app);
    service.forget(game_id);
    if !service.wait_until_idle(game_id).await {
        return Ok(err_response("The compile is still stopping. Try again in a moment."));
    }
    recorder::delete_recording(&game_dir(app, game_id));
    log::info!("shaders: deleted the recording of {game_id}");
    service.emit_idle(game_id);
    service.refresh_stale();
    Ok(ok_response())
}

// Clears every compiled and kept file for the game once it is closed and idle.
pub async fn clear(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(game_id) = shader_game_arg(args, 0) else {
        return Ok(err_response("Unknown game"));
    };
    let service = service(app);
    if service.game_running(game_id, When::Start) {
        return Ok(err_response("Close the game before clearing its compiled shaders."));
    }
    service.forget(game_id);
    if !service.wait_until_idle(game_id).await || service.warm_busy(game_id, false) {
        return Ok(err_response("The compile is still stopping. Try again in a moment."));
    }
    let dir = game_dir(app, game_id);
    service.clear_d3dscache(game_id, &dir).await;
    let _ = update_state(&dir, |state| *state = cleared_state(std::mem::take(state)).unwrap_or_default());
    for file in [WARMED_FILE, PLAN_FILE, FAILED_FILE, CRASHED_FILE, CAREFUL_FILE] {
        let _ = std::fs::remove_file(dir.join(file));
    }
    verdict::forget_counts(&dir);
    kept::clear_kept(game_id, &dir);
    let _ = std::fs::remove_dir_all(dir.join("stage"));
    warm::clear_work(&dir);
    log::info!("shaders: cleared what Peebify kept for {game_id}");
    service.emit_idle(game_id);
    service.refresh_stale();
    Ok(ok_response())
}
