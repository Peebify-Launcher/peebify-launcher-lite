// ------------ Game Move And Uninstall ------------
// Moves a game to another folder or drive and uninstalls it, with progress, cancelling, retries for locked files, and recovery if Peebify was closed halfway through.
// Refuses to touch a folder shared with another game or Peebify's own install.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::backend::system::fs_util::{is_same_or_inside, nearest_existing_dir, normalize_path as normalized};
use crate::backend::system::host::App;
use crate::backend::{err_response, named_known_profile, ok_response};
use super::game_profiles;

mod move_game;
mod uninstall;
pub use move_game::{pick_move_destination, run_move};
pub use uninstall::uninstall_game;
pub(in crate::backend) use move_game::recover_interrupted_moves;
use move_game::other_game_paths;

const STREAM_THRESHOLD: u64 = 64 * 1024 * 1024;
const ERROR_ACCESS_DENIED: i32 = 5;
const ERROR_NOT_SAME_DEVICE: i32 = 17;
const ERROR_SHARING_VIOLATION: i32 = 32;
const MOVE_NESTED: &str = "Pick a folder outside the current install.";
pub(in crate::backend) const LAUNCHER_PAYLOAD: &str =
    "That folder is part of Peebify's own install. Pick a folder outside it, or use its games folder.";
const REMOVE_RETRY_BUDGET_MS: u64 = 5_000;
const REMOVE_RETRY_DELAY_MS: u64 = 100;
const REMOVE_RETRIES_PER_FILE: u32 = 3;
const MOVE_CANCELLED: &str = "Move cancelled.";
const REMOVING_OLD_COPY: &str = "Removing the old copy";
const MOVE_REPORT_INTERVAL: Duration = Duration::from_millis(120);
const MOVE_RATE_WINDOW: Duration = Duration::from_millis(500);

static UNINSTALLING: parking_lot::Mutex<Vec<String>> = parking_lot::Mutex::new(Vec::new());
static MOVE_CANCELS: parking_lot::Mutex<Vec<(String, Arc<AtomicBool>)>> =
    parking_lot::Mutex::new(Vec::new());

struct MoveCancel {
    profile_id: String,
    flag: Arc<AtomicBool>,
}

impl MoveCancel {
    // Registers a fresh cancel flag for this game's move, replacing any older one.
    fn register(profile_id: &str) -> Self {
        let flag = Arc::new(AtomicBool::new(false));
        let mut cancels = MOVE_CANCELS.lock();
        cancels.retain(|(id, _)| id != profile_id);
        cancels.push((profile_id.to_string(), Arc::clone(&flag)));
        Self {
            profile_id: profile_id.to_string(),
            flag,
        }
    }
}

impl Drop for MoveCancel {
    // Removes this move's cancel flag, leaving a newer move's flag for the same game alone.
    fn drop(&mut self) {
        MOVE_CANCELS
            .lock()
            .retain(|(id, flag)| !(id == &self.profile_id && Arc::ptr_eq(flag, &self.flag)));
    }
}

// Asks the game's running move to stop, returning false when no move is running.
pub(in crate::backend) fn cancel_running_move(profile_id: &str) -> bool {
    let cancels = MOVE_CANCELS.lock();
    let Some((_, flag)) = cancels.iter().find(|(id, _)| id == profile_id) else {
        return false;
    };
    log::info!("cancel-move for {profile_id}: stopping the copy.");
    flag.store(true, Ordering::SeqCst);
    true
}

struct CopyRate {
    at: Instant,
    bytes: u64,
    speed: f64,
}

impl CopyRate {
    // Starts a copy speed meter at zero bytes.
    fn new(now: Instant) -> Self {
        Self {
            at: now,
            bytes: 0,
            speed: 0.0,
        }
    }

    // Returns the smoothed copy speed in bytes per second, updating it every half second.
    fn sample(&mut self, now: Instant, bytes: u64) -> f64 {
        let elapsed = now.saturating_duration_since(self.at);
        if elapsed >= MOVE_RATE_WINDOW {
            let rate = bytes.saturating_sub(self.bytes) as f64 / elapsed.as_secs_f64();
            self.speed = if self.speed > 0.0 {
                0.6 * self.speed + 0.4 * rate
            } else {
                rate
            };
            self.at = now;
            self.bytes = bytes;
        }
        self.speed
    }
}

// Returns the seconds left at the given speed, or zero while the speed is unknown.
fn eta_secs(speed: f64, done: u64, total: u64) -> f64 {
    if speed > 0.0 {
        total.saturating_sub(done) as f64 / speed
    } else {
        0.0
    }
}
static LEFTOVER_FOLDERS: parking_lot::Mutex<Vec<(String, PathBuf)>> =
    parking_lot::Mutex::new(Vec::new());

// Remembers the folder where a game's leftover files sit so the user can open it later.
fn remember_leftovers(profile_id: &str, dir: &Path) {
    let mut folders = LEFTOVER_FOLDERS.lock();
    folders.retain(|(id, _)| id != profile_id);
    folders.push((profile_id.to_string(), dir.to_path_buf()));
}

// Opens the folder of a game's leftover files, or explains that it or its drive is gone.
pub async fn open_leftover_folder(target_game_id: Option<&str>) -> Value {
    let profile = match named_known_profile(target_game_id) {
        Ok(profile) => profile,
        Err(refusal) => return refusal,
    };
    let profile_id = game_profiles::profile_id(profile);
    let recorded = LEFTOVER_FOLDERS
        .lock()
        .iter()
        .find(|(id, _)| id == profile_id)
        .map(|(_, dir)| dir.clone());
    let Some(dir) = recorded.as_deref().and_then(nearest_existing_dir) else {
        if let Some(root) = recorded
            .as_deref()
            .and_then(|dir| crate::backend::system::fs_util::drive_root(&dir.to_string_lossy()))
            .filter(|root| !Path::new(root).is_dir())
        {
            return err_response(format!(
                "The drive that holds the leftover folder ({root}) isn't connected. Reconnect it and try again."
            ));
        }
        return err_response("The leftover folder is gone.");
    };
    match crate::backend::system::fs_util::dialog::open_folder(dir) {
        Ok(()) => ok_response(),
        Err(e) => err_response(e),
    }
}

// Returns the path with links resolved and normalized, or the path as given if it cannot be.
fn resolved(path: &Path) -> String {
    let real = std::fs::canonicalize(path)
        .map(|p| crate::backend::system::fs_util::plain_path(&p))
        .unwrap_or_else(|_| path.to_string_lossy().into_owned());
    normalized(&real)
}

// Tells whether either path is the same as or inside the other.
fn is_nested(a: &str, b: &str) -> bool {
    is_same_or_inside(a, b) || is_same_or_inside(b, a)
}

// Tells whether a path lies in Peebify's install folder but outside its games folder.
fn in_launcher_payload(path: &str, launcher: &str) -> bool {
    is_same_or_inside(path, launcher)
        && !is_same_or_inside(
            path,
            &format!("{launcher}\\{}", super::game_profiles::GAMES_DIR_NAME),
        )
}

// Tells whether a path, even one not created yet, lies in Peebify's own install files.
pub(in crate::backend) fn inside_launcher_payload(path: &Path) -> bool {
    let launcher = super::game_profiles::launcher_dir();
    if launcher.as_os_str().is_empty() {
        return false;
    }
    let real = match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if !path.exists() => {
            format!("{}\\{}", resolved(parent), name.to_string_lossy())
        }
        _ => resolved(path),
    };
    in_launcher_payload(&path.to_string_lossy(), &launcher.to_string_lossy())
        || in_launcher_payload(&real, &resolved(&launcher))
}

struct Protected {
    exact: Vec<String>,
    tree: Vec<String>,
    keep: Vec<String>,
}

impl Protected {
    // Collects the Windows, user and Peebify folders that must never be moved or deleted.
    fn current() -> Self {
        let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let mut exact: Vec<String> = [
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramW6432",
            "ProgramData",
            "PUBLIC",
        ]
        .iter()
        .filter_map(|name| env(name))
        .collect();
        if let Some(home) = env("USERPROFILE") {
            for sub in [
                "Desktop",
                "Documents",
                "Downloads",
                "Pictures",
                "Videos",
                "Music",
                "Saved Games",
                "Peebify Games",
            ] {
                exact.push(Path::new(&home).join(sub).to_string_lossy().into_owned());
            }
        }
        if let Some(one_drive) = env("OneDrive") {
            for sub in ["Desktop", "Documents", "Pictures"] {
                exact.push(Path::new(&one_drive).join(sub).to_string_lossy().into_owned());
            }
        }
        let system_drive = env("SystemDrive").unwrap_or_else(|| "C:".to_string());
        exact.push(format!("{system_drive}\\Peebify Games"));

        let tree: Vec<String> = ["SystemRoot", "windir"]
            .iter()
            .filter_map(|name| env(name))
            .collect();
        let mut keep: Vec<String> = ["USERPROFILE", "APPDATA", "LOCALAPPDATA", "OneDrive"]
            .iter()
            .filter_map(|name| env(name))
            .collect();

        let launcher = super::game_profiles::launcher_dir();
        if !launcher.as_os_str().is_empty() {
            exact.push(launcher.join("games").to_string_lossy().into_owned());
            keep.push(launcher.to_string_lossy().into_owned());
        }
        Self { exact, tree, keep }
    }

    // Tells whether a folder is a drive root, a Steam library or a protected system or user folder.
    fn refuses(&self, target: &str) -> bool {
        let key = normalized(target);
        if key.is_empty() || Path::new(&key).parent().is_none() {
            return true;
        }
        if key.ends_with("\\steamapps") || key.ends_with("\\steamapps\\common") {
            return true;
        }
        self.exact.iter().any(|p| normalized(p) == key)
            || self.tree.iter().any(|p| is_same_or_inside(&key, p))
            || self.keep.iter().any(|p| is_same_or_inside(p, &key))
    }
}

// Tells whether a game folder is protected or holds or sits in another game's install.
fn is_shared_folder(app: &App, profile_id: &str, path: &str) -> bool {
    let config = app.backend().config.clone();
    let mut protected = Protected::current();
    protected.keep.extend(other_game_paths(&config, profile_id));
    protected.refuses(&resolved(Path::new(path))) || protected.refuses(path)
}

// Returns a message when the game is running, or nothing when it is safe to touch its files.
pub(in crate::backend) async fn running_refusal(app: &App, profile: &Value) -> Option<String> {
    let profile_id = game_profiles::profile_id(profile);
    let tracked = app.backend().game.is_game_running_id(profile_id);
    let live = tracked || app.backend().shaders.exe_running_now(profile_id);
    live.then(|| {
        format!(
            "{} is currently running. Close the game and try again.",
            game_profiles::display_name(profile)
        )
    })
}

// Returns an error reply when the game is running, or nothing when it is closed.
pub(in crate::backend) async fn refuse_if_running(app: &App, profile: &Value) -> Option<Value> {
    running_refusal(app, profile).await.map(err_response)
}

struct UninstallMark(String);

impl Drop for UninstallMark {
    // Clears the game's uninstalling mark when the uninstall ends.
    fn drop(&mut self) {
        UNINSTALLING.lock().retain(|id| id != &self.0);
    }
}

// Marks a game as being uninstalled, or returns nothing if it already is.
fn mark_uninstalling(profile_id: &str) -> Option<UninstallMark> {
    let mut active = UNINSTALLING.lock();
    if active.iter().any(|id| id == profile_id) {
        return None;
    }
    active.push(profile_id.to_string());
    Some(UninstallMark(profile_id.to_string()))
}

// Tells whether the game is being uninstalled right now.
pub(in crate::backend) fn is_uninstalling(game_id: &str) -> bool {
    UNINSTALLING.lock().iter().any(|id| id == game_id)
}

// Logs any job or uninstall still running when the launcher quits.
pub(in crate::backend) fn log_unfinished_work(app: &App) {
    if let Some(meta) = app.backend().engine.queue.current_meta() {
        log::warn!(
            "Quitting while a {} for {} is still running.",
            meta.op_type,
            meta.game_id
        );
    }
    for id in UNINSTALLING.lock().iter() {
        log::warn!("Quitting while {id} is still being uninstalled.");
    }
}

// ------------ Move And Uninstall Tests ------------
// Covers the move and uninstall rules.
#[cfg(test)]
mod tests;
