// ------------ Shader Recorder Anti-Cheat Markers ------------
// The anti-cheat files in a game's install that the person accepted by turning recording on. The recorder helper reads
// the whole folder again before every attach, and one that appeared since turns recording off until confirmed again.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use peebify_helpers::shaders::{MarkerWalk, Walked, MARKER_WAIT};
use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use crate::backend::{library::game_profiles, system::{config, fs_util}};
use super::report::recorded_payload;
use super::{recorder, status};

const MARKERS_FILE: &str = "recorder-markers.json";

enum Check {
    Clear,
    Added(Vec<String>),
    Unchecked,
}

// ------------ The Whole Walk ------------
// Every name under the install root, through folder links, matched against the markers by name alone, one walk per disk
// at a time. A walk that can't read a folder or link, or doesn't finish within its wait, never clears.

// Returns the anti-cheats found under the install root, or nothing when the walk does not finish in time.
fn walk(root: &Path, wait: Duration) -> Option<BTreeSet<String>> {
    match MarkerWalk::start(root, wait).wait_for(wait) {
        Walked::Finished(found) => Some(found),
        Walked::Pending | Walked::Unfinished => None,
    }
}

// ------------ What Was Accepted ------------
// Beside the shader state: the anti-cheats found at the opt-in. An older file's stamp is left unread. Without a saved
// file the install as it is now counts as accepted.

// Reads the anti-cheats accepted for the game, or nothing when no snapshot is saved.
fn read_accepted(dir: &Path) -> Option<BTreeSet<String>> {
    let value: Value = serde_json::from_slice(&std::fs::read(dir.join(MARKERS_FILE)).ok()?).ok()?;
    value.get("accepted")?.as_array()?.iter().map(|id| id.as_str().map(str::to_string)).collect()
}

// Saves the anti-cheats accepted for the game, logging a warning when it cannot.
fn save_accepted(dir: &Path, ids: &BTreeSet<String>) {
    let value = json!({ "accepted": ids });
    let saved = std::fs::create_dir_all(dir)
        .map_err(|e| e.to_string())
        .and_then(|()| fs_util::write_atomic(&dir.join(MARKERS_FILE), value.to_string().as_bytes()));
    if let Err(e) = saved {
        log::warn!("shaders: could not save the anti-cheat files accepted for recording: {e}");
    }
}

// Returns the anti-cheat names joined for the log, or none when there are none.
fn named(ids: &BTreeSet<String>) -> String {
    if ids.is_empty() {
        "none".to_string()
    } else {
        ids.iter().cloned().collect::<Vec<_>>().join(", ")
    }
}

// Logs and saves the anti-cheats found as the ones accepted for recording.
fn accept_found(game_id: &str, dir: &Path, found: &BTreeSet<String>) {
    log::info!("shaders: {game_id} is recorded with these anti-cheat files in its folder: {}", named(found));
    save_accepted(dir, found);
}

// Saves the anti-cheats found when recording is turned on, or drops the snapshot so a launch checks again.
fn accept_dirs(game_id: &str, dir: &Path, root: &Path, wait: Duration) {
    match walk(root, wait) {
        Some(ids) => {
            log::info!("shaders: recording {game_id} was turned on with these anti-cheat files in its folder: {}", named(&ids));
            save_accepted(dir, &ids);
        }
        None => {
            log::warn!("shaders: {game_id}'s folder could not be checked for anti-cheat files, so it is checked again at launch");
            let _ = std::fs::remove_file(dir.join(MARKERS_FILE));
        }
    }
}

// Tells whether anti-cheats appeared in the install that were not accepted, saving a first snapshot.
fn check_dirs(game_id: &str, dir: &Path, root: &Path, wait: Duration) -> Check {
    let accepted = read_accepted(dir);
    let Some(found) = walk(root, wait) else {
        log::warn!("shaders: {game_id}'s folder could not be checked for anti-cheat files");
        return Check::Unchecked;
    };
    let Some(accepted) = accepted else {
        accept_found(game_id, dir, &found);
        return Check::Clear;
    };
    let added: Vec<String> = found.difference(&accepted).cloned().collect();
    if added.is_empty() {
        Check::Clear
    } else {
        Check::Added(added)
    }
}

// Returns the accepted anti-cheats, walking the install to take a first snapshot when none is saved.
fn accepted_dirs(game_id: &str, dir: &Path, root: &Path, wait: Duration) -> Option<BTreeSet<String>> {
    if let Some(ids) = read_accepted(dir) {
        return Some(ids);
    }
    let Some(found) = walk(root, wait) else {
        log::warn!("shaders: {game_id}'s folder could not be checked for anti-cheat files");
        return None;
    };
    accept_found(game_id, dir, &found);
    Some(found)
}

// Returns the anti-cheats accepted for the game to hand to the recorder helper, or nothing if unchecked.
pub(super) fn accepted(game_id: &str, dir: &Path, root: &Path) -> Option<BTreeSet<String>> {
    accepted_dirs(game_id, dir, root, MARKER_WAIT)
}

// ------------ When The Launcher Checks ------------
// Turning recording on takes the snapshot, which a launch hands to the recorder helper; an update or repair by Peebify
// checks again, so a new anti-cheat turns recording off at once. Turning it off asks the person to say yes again.

// Returns the game's install folder when the game has shaders, or nothing.
async fn install_root(app: &App, game_id: &str) -> Option<PathBuf> {
    let profile = game_profiles::profile(game_id);
    game_profiles::shader_profile(profile)?;
    app.backend().game.resolve_install_root(game_id, profile).await
}

// Takes the anti-cheat snapshot in the background as recording is turned on for a game.
pub fn accept_now(app: &App, game_id: &str) {
    let (app, game_id) = (app.clone(), game_id.to_string());
    host::spawn(async move {
        let dir = status::game_dir(&app, &game_id);
        let Some(root) = install_root(&app, &game_id).await else {
            let _ = std::fs::remove_file(dir.join(MARKERS_FILE));
            return;
        };
        let _ = host::spawn_blocking(move || accept_dirs(&game_id, &dir, &root, MARKER_WAIT)).await;
    });
}

// Checks an opted-in game after an update or repair and turns recording off if a new anti-cheat appeared.
pub(super) async fn after_update(app: &App, game_id: &str) {
    if !recorder::opted_in(app, game_id) {
        return;
    }
    let Some(root) = install_root(app, game_id).await else {
        return;
    };
    let (id, dir) = (game_id.to_string(), status::game_dir(app, game_id));
    if let Ok(Check::Added(added)) = host::spawn_blocking(move || check_dirs(&id, &dir, &root, MARKER_WAIT)).await {
        revoke(app, game_id, &added.join(", "));
        recorder::stop(app, game_id, recorder::NEW_ANTI_CHEAT_REASON);
        let _ = app.emit(recorder::RECORDED_EVENT, recorded_payload(game_id, &json!({ "status": "anti-cheat" }), None));
    }
}

// Turns recording off for the game, tells the settings page and logs which anti-cheats appeared.
pub(super) fn revoke(app: &App, game_id: &str, added: &str) {
    let key = format!("games.{game_id}.shaderRecord");
    config::set_config_value(app, &key, Value::Bool(false));
    let _ = app.emit("settings-changed", json!({ "key": key, "value": false }));
    log::warn!(
        "shaders: anti-cheat files that weren't there when recording {game_id} was turned on appeared in its folder ({added}), \
         so recording is turned off until the warning is confirmed again"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-markers-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn ids(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|id| id.to_string()).collect()
    }

    fn install(name: &str) -> PathBuf {
        let root = scratch(name);
        put(&root.join("Client").join("Binaries").join("Win64").join("Client-Win64-Shipping.exe"), b"exe");
        put(&root.join("Client").join("Saved").join("Config").join("Engine.ini"), b"ini");
        put(&root.join("launcher.exe"), b"launcher");
        root
    }

    #[test]
    fn a_new_anti_cheat_three_folders_deep_is_caught_while_the_ones_accepted_at_the_opt_in_never_block() {
        let root = install("check");
        let state = scratch("check-state");
        put(&root.join("HoYoKProtect.sys"), b"hoyo");
        accept_dirs("game", &state, &root, MARKER_WAIT);
        assert_eq!(read_accepted(&state), Some(ids(&["hoyo"])));
        assert!(matches!(check_dirs("game", &state, &root, MARKER_WAIT), Check::Clear));

        put(&root.join("ScreenShot").join("1.png"), b"png");
        put(&root.join("mhypbase.dll"), b"hoyo");
        assert!(matches!(check_dirs("game", &state, &root, MARKER_WAIT), Check::Clear), "the same anti-cheat again");

        put(&root.join("Client").join("Binaries").join("AntiCheatExpert").join("ACE-Base64.dll"), b"ace");
        match check_dirs("game", &state, &root, MARKER_WAIT) {
            Check::Added(added) => assert_eq!(added, ["ace"]),
            _ => panic!("a new anti-cheat inside folders that were already there is caught"),
        }
        assert!(matches!(check_dirs("game", &state, &root, Duration::ZERO), Check::Unchecked), "no time to walk");
        assert_eq!(read_accepted(&state), Some(ids(&["hoyo"])), "what was accepted does not grow by itself");
        assert_eq!(accepted_dirs("game", &state, &root, Duration::ZERO), Some(ids(&["hoyo"])), "handed to a launch");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn without_a_saved_snapshot_the_install_as_it_is_is_accepted() {
        let root = install("first");
        let state = scratch("first-state");
        put(&root.join("NEP2.dll"), b"nep");
        assert_eq!(accepted_dirs("game", &state, &root, MARKER_WAIT), Some(ids(&["netease"])));
        assert_eq!(read_accepted(&state), Some(ids(&["netease"])));
        let missing = scratch("first-missing");
        assert_eq!(accepted_dirs("game", &missing, &root.join("gone"), MARKER_WAIT), None);
        assert!(read_accepted(&missing).is_none(), "an unfinished walk accepts nothing");
        std::fs::write(missing.join(MARKERS_FILE), r#"{"accepted":["hoyo"],"stamp":"0123abcd"}"#).unwrap();
        assert_eq!(read_accepted(&missing), Some(ids(&["hoyo"])), "a file saved with a stamp still reads");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state);
        let _ = std::fs::remove_dir_all(&missing);
    }
}
