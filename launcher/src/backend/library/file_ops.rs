// ------------ Game Move And Uninstall ------------
// Moves a game to another folder or drive and uninstalls it, with progress, cancelling, retries for locked files, and recovery if Peebify was closed halfway through.
// Refuses to touch a folder shared with another game or Peebify's own install.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::backend::downloads::queue::{Phase, Update};
use crate::backend::library::game_profiles;
use crate::backend::system::fs_util::dialog::Pick;
use crate::backend::system::fs_util::{
    fmt_io, is_same_or_inside, list_files, nearest_existing_dir, normalize_path as normalized,
};
use crate::backend::system::host::{self, App};
use crate::backend::{err_response, named_known_profile, ok_response, ok_with};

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

// Returns a message when the game or its publisher's launcher is running, or nothing when its files are safe to touch.
pub(in crate::backend) async fn running_refusal(app: &App, profile: &Value) -> Option<String> {
    let profile_id = game_profiles::profile_id(profile);
    let tracked = app.backend().game.is_game_running_id(profile_id);
    let live = tracked || app.backend().shaders.exe_running_now(profile_id);
    if live {
        return Some(format!(
            "{} is currently running. Close the game and try again.",
            game_profiles::display_name(profile)
        ));
    }
    official_launcher_refusal(app, profile).await
}

// Returns a message when the publisher's own launcher runs on the game's folder and may write the same files.
async fn official_launcher_refusal(app: &App, profile: &Value) -> Option<String> {
    let official = crate::backend::downloads::manifest::publisher(profile).official_launcher()?;
    let game_path = app.backend().config.get(&format!("games.{}.gamePath", game_profiles::profile_id(profile)));
    let dir = PathBuf::from(game_path.as_str().filter(|path| !path.is_empty())?);
    let near: Vec<PathBuf> = match official.beside_game {
        true => std::iter::once(dir.clone()).chain(dir.parent().map(Path::to_path_buf)).collect(),
        false => Vec::new(),
    };
    let process = official.process;
    let running = host::spawn_blocking(move || crate::backend::system::process::runs_from(process, &near))
        .await
        .unwrap_or(false);
    let profile_id = game_profiles::profile_id(profile);
    running.then(|| {
        log::warn!("{profile_id}: {} ({process}) is running, so Peebify leaves the files alone.", official.name);
        format!(
            "Quit {} first (also from the tray): it may be updating {} at the same time.",
            official.name,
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

// ------------ Moving A Game ------------
// Copies a game's files to another folder (or just renames on the same drive) and removes the old copy, and writes
// a move down first so the next launch can finish or undo one that was cut short.

// ------------ Interrupted Move Recovery ------------
// Writes down a move before it starts so the next launch can finish or undo it, and cleans up old copies that were left behind.

// Returns the config key that records a game's move in progress.
fn pending_move_key(profile_id: &str) -> String {
    format!("games.{profile_id}.pendingMove")
}

// Saves a move's source and target to the config before any file is touched.
fn record_pending_move(app: &App, profile_id: &str, from: &Path, to: &Path) {
    crate::backend::system::config::set_config_value(
        app,
        &pending_move_key(profile_id),
        json!({
            "from": from.to_string_lossy(),
            "to": to.to_string_lossy(),
            "startedAt": chrono::Utc::now().to_rfc3339(),
        }),
    );
    app.backend().config.flush();
}

// Forgets a game's move in progress and saves the config.
fn clear_pending_move(app: &App, profile_id: &str) {
    crate::backend::system::config::set_config_value(app, &pending_move_key(profile_id), Value::Null);
    app.backend().config.flush();
}

// Returns the config key that holds a game's old copy still waiting to be removed.
fn old_copy_key(profile_id: &str) -> String {
    format!("games.{profile_id}.leftoverFolder")
}

// Returns the saved install paths of every other game, skipping empty ones.
fn other_game_paths(
    config: &crate::backend::system::config::LauncherConfig,
    profile_id: &str,
) -> Vec<String> {
    game_profiles::GAME_IDS
        .iter()
        .filter(|other| **other != profile_id)
        .filter_map(|other| {
            config
                .get(&format!("games.{other}.gamePath"))
                .as_str()
                .filter(|p| !p.is_empty())
                .map(str::to_string)
        })
        .collect()
}

#[derive(Debug, PartialEq)]
enum Recovery {
    Keep,
    Adopt(String),
    OldCopy(PathBuf),
}

// Decides what an interrupted move left behind, removing a partial copy when that is safe.
fn recover_move(profile_id: &str, game_path: &str, from: &Path, to: &Path, others: &[String]) -> Recovery {
    let from_text = from.to_string_lossy().into_owned();
    let to_text = to.to_string_lossy().into_owned();
    if is_nested(&to_text, &from_text) {
        return Recovery::Keep;
    }
    if normalized(game_path) == normalized(&to_text) {
        if from.exists() {
            log::warn!(
                "Startup: an interrupted move of {profile_id} left the old copy at {from_text}."
            );
            return Recovery::OldCopy(from.to_path_buf());
        }
        return Recovery::Keep;
    }
    if normalized(game_path) != normalized(&from_text) || !to.is_dir() {
        return Recovery::Keep;
    }
    if !from.exists() {
        log::info!(
            "Startup: the interrupted move of {profile_id} had already finished, so the game now points at {to_text}."
        );
        return Recovery::Adopt(to_text);
    }
    if Protected::current().refuses(&resolved(to)) || others.iter().any(|o| is_nested(o, &to_text)) {
        log::warn!(
            "Startup: kept {to_text} from an interrupted move of {profile_id} because it is a shared folder."
        );
        return Recovery::Keep;
    }
    match std::fs::remove_dir_all(to) {
        Ok(()) => log::info!(
            "Startup: removed the partial copy at {to_text} left by an interrupted move of {profile_id}."
        ),
        Err(e) => log::warn!(
            "Startup: {}",
            fmt_io(&format!("Could not remove the partial copy {to_text}"), &e)
        ),
    }
    Recovery::Keep
}

// Tells whether an old copy may be deleted: not linked, protected, shared or still in use.
fn old_copy_deletable(game_path: &str, from: &Path, others: &[String]) -> bool {
    let from_text = from.to_string_lossy().into_owned();
    let from_real = resolved(from);
    if !Path::new(game_path).is_dir()
        || is_nested(game_path, &from_text)
        || is_nested(&resolved(Path::new(game_path)), &from_real)
    {
        return false;
    }
    if !std::fs::symlink_metadata(from).is_ok_and(|m| !m.file_type().is_symlink()) {
        return false;
    }
    let protected = Protected::current();
    !protected.refuses(&from_text)
        && !protected.refuses(&from_real)
        && !others
            .iter()
            .any(|o| is_nested(o, &from_text) || is_nested(o, &from_real))
}

// Finishes or undoes moves cut short by a closed launcher, then cleans old copies later.
pub(in crate::backend) async fn recover_interrupted_moves(app: &App) {
    let config = app.backend().config.clone();
    for id in game_profiles::GAME_IDS {
        let record = config.get(&pending_move_key(id));
        if record.is_null() {
            continue;
        }
        let (Some(from), Some(to)) = (record["from"].as_str(), record["to"].as_str()) else {
            clear_pending_move(app, id);
            continue;
        };
        let from = PathBuf::from(from);
        let to = PathBuf::from(to);
        let game_path = config
            .get(&format!("games.{id}.gamePath"))
            .as_str()
            .unwrap_or("")
            .to_string();
        let others = other_game_paths(&config, id);
        let recovery = host::spawn_blocking(move || {
            recover_move(id, &game_path, &from, &to, &others)
        })
        .await
        .unwrap_or(Recovery::Keep);
        match recovery {
            Recovery::Adopt(path) => {
                crate::backend::system::config::set_config_value(app, &format!("games.{id}.gamePath"), json!(path));
            }
            Recovery::OldCopy(dir) => {
                crate::backend::system::config::set_config_value(app, &old_copy_key(id), json!(dir.to_string_lossy()));
            }
            Recovery::Keep => {}
        }
        clear_pending_move(app, id);
    }
    let unfinished = game_profiles::GAME_IDS
        .iter()
        .any(|id| config.get(&old_copy_key(id)).as_str().is_some_and(|p| !p.is_empty()));
    if unfinished {
        let app = app.clone();
        host::spawn(async move { finish_old_copy_cleanup(&app).await });
    }
}

// Removes old copies left by interrupted moves once the window is up, reporting what stayed.
async fn finish_old_copy_cleanup(app: &App) {
    crate::backend::system::window::wait_for_renderer(app).await;
    let config = app.backend().config.clone();
    for id in game_profiles::GAME_IDS {
        let key = old_copy_key(id);
        let Some(from) = config
            .get(&key)
            .as_str()
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
        else {
            continue;
        };
        let Some(_mark) = mark_uninstalling(id) else {
            continue;
        };
        if app.backend().engine.queue.has_job_for(id) {
            log::info!("Startup: left the old copy of {id} for later because it has work queued.");
            continue;
        }
        let profile = game_profiles::profile(id);
        let name = game_profiles::display_name(profile);
        let game_path = config
            .get(&format!("games.{id}.gamePath"))
            .as_str()
            .unwrap_or("")
            .to_string();
        let others = other_game_paths(&config, id);
        let check = from.clone();
        let deletable = host::spawn_blocking(move || {
            check.exists().then(|| old_copy_deletable(&game_path, &check, &others))
        })
        .await
        .unwrap_or(Some(false));
        let Some(deletable) = deletable else {
            log::info!("Startup: the old copy of {id} at {} is already gone.", from.display());
            crate::backend::system::config::set_config_value(app, &key, Value::Null);
            app.backend().config.flush();
            continue;
        };

        crate::backend::downloads::queue::publish(
            app,
            "move-progress",
            Phase::Moving,
            json!({
                "status": REMOVING_OLD_COPY,
                "percentage": 100,
                "speed": 0,
                "eta": 0,
                "gameId": id,
            }),
        );
        let failures = if deletable {
            log::info!("Startup: finishing the removal of the old copy of {id} at {}.", from.display());
            let target = from.clone();
            Some(
                host::spawn_blocking(move || remove_old_copy(&target))
                    .await
                    .unwrap_or_else(|e| {
                        vec![json!({ "file": from.to_string_lossy(), "error": e.to_string() })]
                    }),
            )
        } else {
            log::warn!(
                "Startup: kept the old copy of {id} at {} because it is shared, linked or the new copy is not reachable.",
                from.display()
            );
            None
        };
        crate::backend::system::config::set_config_value(app, &key, Value::Null);
        app.backend().config.flush();

        let warning = match &failures {
            Some(failures) if failures.is_empty() => None,
            Some(failures) => Some(format!(
                "Peebify closed before it finished removing the old copy of {name}. {} item{} in {} could not be removed. Delete them manually if needed.",
                failures.len(),
                if failures.len() == 1 { "" } else { "s" },
                from.display()
            )),
            None => Some(format!(
                "Peebify closed before it finished removing the old copy of {name}. The old files are still in {}.",
                from.display()
            )),
        };
        if let Some(warning) = &warning {
            log::warn!("Move ({id}): {warning}");
            remember_leftovers(id, &from);
        }
        let message = warning.clone().unwrap_or_else(|| {
            format!("Finished removing the old copy of {name} from {}.", from.display())
        });
        crate::backend::downloads::queue::publish(
            app,
            "move-progress",
            Update::new(Phase::Done).warning(warning.is_some()),
            json!({
                "percentage": 100,
                "gameId": id,
                "status": if warning.is_some() { "completed-with-warnings" } else { "completed" },
                "message": message,
            }),
        );
    }
}

// ------------ Move Game ------------
// Asks where to move to, then copies the files across (or just renames on the same drive) and removes the old copy.

// Asks the user for a new game location, returning an error reply when it cannot be used.
pub async fn pick_move_destination(
    profile: &'static Value,
    old_path: &str,
) -> Result<Result<PathBuf, Value>, String> {
    let picked = crate::backend::system::fs_util::dialog::pick_folder(
        Pick {
            title: format!("Select New {} Location", game_profiles::display_name(profile)),
            ..Pick::default()
        },
    )
    .await?;
    let Some(picked) = picked else {
        return Ok(Err(json!({
            "success": false,
            "cancelled": true,
            "error": "No new location selected."
        })));
    };

    let folder_name = game_profiles::install_folder_name(profile);
    let new_path = Path::new(&picked).join(&folder_name);

    if normalized(&new_path.to_string_lossy()) == normalized(old_path) {
        return Ok(Err(err_response(
            "The new location is the same as the current one.",
        )));
    }
    let old_real = resolved(Path::new(old_path));
    let new_real = format!("{}\\{}", resolved(Path::new(&picked)), folder_name);
    if is_nested(&new_real, &old_real) || is_nested(&new_path.to_string_lossy(), old_path) {
        return Ok(Err(err_response(MOVE_NESTED)));
    }
    if inside_launcher_payload(&new_path) {
        return Ok(Err(err_response(LAUNCHER_PAYLOAD)));
    }
    if new_path.exists() {
        return Ok(Err(err_response(format!(
            "A \"{folder_name}\" folder already exists at that location."
        ))));
    }
    if let Some(too_deep) = game_profiles::path_budget_error(&new_path, profile) {
        return Ok(Err(err_response(too_deep)));
    }
    Ok(Ok(new_path))
}

struct Transfer {
    renamed: bool,
    files: usize,
    bytes: u64,
    skipped_links: Vec<PathBuf>,
}

#[derive(Default)]
struct Scan {
    files: Vec<(PathBuf, u64)>,
    links: Vec<PathBuf>,
    total: u64,
}

// Lists every file with its size and every link under a folder, relative to the base.
fn scan_tree(dir: &Path, base: &Path, scan: &mut Scan) -> Result<(), String> {
    let list_error = |e: std::io::Error| fmt_io(&format!("Could not list {}", dir.display()), &e);
    for entry in std::fs::read_dir(dir).map_err(list_error)? {
        let entry = entry.map_err(list_error)?;
        let path = entry.path();
        let read_error = |e: std::io::Error| fmt_io(&format!("Could not read {}", path.display()), &e);
        let file_type = entry.file_type().map_err(read_error)?;
        if file_type.is_symlink() {
            let rel = path.strip_prefix(base).map_err(|e| e.to_string())?.to_path_buf();
            scan.links.push(rel);
        } else if file_type.is_dir() {
            scan_tree(&path, base, scan)?;
        } else {
            let size = entry.metadata().map_err(read_error)?.len();
            let rel = path.strip_prefix(base).map_err(|e| e.to_string())?.to_path_buf();
            scan.files.push((rel, size));
            scan.total += size;
        }
    }
    Ok(())
}

// Points a link target that was inside the old folder at the same place in the new one.
fn link_target_in(new_root: &Path, old_root: &Path, target: &Path) -> PathBuf {
    let target = PathBuf::from(crate::backend::system::fs_util::plain_path(target));
    let target_text = target.to_string_lossy();
    let old_text = old_root.to_string_lossy();
    let old_text = old_text.trim_end_matches(['\\', '/']);
    if !is_same_or_inside(&target_text, old_text) {
        return target;
    }
    match target_text.get(old_text.len()..) {
        Some(rest) => new_root.join(rest.trim_start_matches(['\\', '/'])),
        None => target,
    }
}

// Recreates a file or folder link in the new folder, following it if it pointed inside.
fn recreate_link(source: &Path, dest: &Path, old_root: &Path, new_root: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::FileTypeExt;
    let target = std::fs::read_link(source)?;
    let target = if target.is_absolute() {
        link_target_in(new_root, old_root, &target)
    } else {
        target
    };
    if std::fs::symlink_metadata(source)?.file_type().is_symlink_dir() {
        std::os::windows::fs::symlink_dir(&target, dest)
    } else {
        std::os::windows::fs::symlink_file(&target, dest)
    }
}

// Flushes a copied file to disk, briefly lifting read-only so it can be opened.
fn sync_copied(dest: &Path) -> std::io::Result<()> {
    let open = || std::fs::OpenOptions::new().write(true).open(dest);
    match open() {
        Ok(file) => file.sync_all(),
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            let perms = std::fs::metadata(dest)?.permissions();
            if !perms.readonly() {
                return Err(e);
            }
            let mut writable = perms.clone();
            #[allow(clippy::permissions_set_readonly_false)]
            writable.set_readonly(false);
            std::fs::set_permissions(dest, writable)?;
            let synced = open().and_then(|file| file.sync_all());
            std::fs::set_permissions(dest, perms)?;
            synced
        }
        Err(e) => Err(e),
    }
}

// Tells whether two paths are on the same drive.
fn same_volume(a: &Path, b: &Path) -> bool {
    match (
        crate::backend::system::fs_util::drive_root(&a.to_string_lossy()),
        crate::backend::system::fs_util::drive_root(&b.to_string_lossy()),
    ) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(&b),
        _ => false,
    }
}

// Copies a large file in chunks so progress shows and a cancel stops it midway.
fn stream_copy(
    source: &Path,
    dest: &Path,
    check_cancel: &dyn Fn() -> Result<(), String>,
    on_chunk: &mut dyn FnMut(u64),
) -> Result<(), String> {
    let read_error = |e: std::io::Error| fmt_io(&format!("Could not read {}", source.display()), &e);
    let write_error = |e: std::io::Error| fmt_io(&format!("Could not write {}", dest.display()), &e);
    let mut src = std::fs::File::open(source).map_err(read_error)?;
    let mut dst = std::fs::File::create(dest).map_err(write_error)?;
    let mut buf = vec![0u8; 4 * 1024 * 1024];
    loop {
        check_cancel()?;
        let n = src.read(&mut buf).map_err(read_error)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n]).map_err(write_error)?;
        on_chunk(n as u64);
    }
    let modified = src.metadata().and_then(|m| m.modified()).map_err(read_error)?;
    dst.set_modified(modified).map_err(write_error)?;
    dst.sync_all().map_err(write_error)
}

type MoveEmit<'a> = &'a dyn Fn(f64, u64, u64, f64, f64);

// Moves a game folder by renaming on the same drive, else copies every file and link across.
fn transfer(
    emit: MoveEmit,
    cancel: &AtomicBool,
    old_path: &Path,
    new_path: &Path,
) -> Result<Transfer, String> {
    let check_cancel = || {
        if cancel.load(Ordering::SeqCst) {
            Err(MOVE_CANCELLED.to_string())
        } else {
            Ok(())
        }
    };
    emit(0.0, 0, 0, 0.0, 0.0);
    check_cancel()?;

    if same_volume(old_path, new_path) {
        if let Some(parent) = new_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| fmt_io(&format!("Could not create {}", parent.display()), &e))?;
        }
        match std::fs::rename(old_path, new_path) {
            Ok(()) => {
                emit(100.0, 0, 0, 0.0, 0.0);
                return Ok(Transfer {
                    renamed: true,
                    files: 0,
                    bytes: 0,
                    skipped_links: Vec::new(),
                });
            }
            Err(e) if e.raw_os_error() == Some(ERROR_NOT_SAME_DEVICE) => {
                log::info!(
                    "Move: {} is on another volume, copying the files instead.",
                    new_path.display()
                );
            }
            Err(e) if matches!(e.raw_os_error(), Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)) => {
                return Err(format!(
                    "{}. Close the game and any program using its folder, then try again.",
                    fmt_io(&format!("Could not move {}", old_path.display()), &e)
                ));
            }
            Err(e) => {
                return Err(fmt_io(
                    &format!("Could not move {} to {}", old_path.display(), new_path.display()),
                    &e,
                ));
            }
        }
    }

    let mut scan = Scan::default();
    scan_tree(old_path, old_path, &mut scan)?;
    let Scan { files, links, total: total_bytes } = scan;
    check_cancel()?;

    crate::backend::downloads::engine::ensure_disk_space(
        new_path,
        total_bytes,
        1.0,
        crate::backend::downloads::engine::HEADROOM_INSTALL,
    )?;
    let largest = files.iter().map(|(_, size)| *size).max().unwrap_or(0);
    if let Some(hint) = crate::backend::system::fs_util::fat_limit_message(new_path, largest) {
        return Err(hint);
    }

    let mut bytes_copied: u64 = 0;
    let mut last_emit: Option<Instant> = None;
    let mut rate = CopyRate::new(Instant::now());
    let mut report = |bytes_copied: u64| {
        let now = Instant::now();
        if last_emit.is_some_and(|at| now.saturating_duration_since(at) < MOVE_REPORT_INTERVAL) {
            return;
        }
        last_emit = Some(now);
        let pct = if total_bytes > 0 {
            (bytes_copied as f64 / total_bytes as f64) * 100.0
        } else {
            0.0
        };
        let speed = rate.sample(now, bytes_copied);
        emit(
            pct,
            bytes_copied,
            total_bytes,
            speed,
            eta_secs(speed, bytes_copied, total_bytes),
        );
    };
    for (rel, size) in &files {
        check_cancel()?;
        let source = old_path.join(rel);
        let dest = new_path.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| fmt_io(&format!("Could not create {}", parent.display()), &e))?;
        }

        if *size > STREAM_THRESHOLD {
            stream_copy(&source, &dest, &check_cancel, &mut |n| {
                bytes_copied += n;
                report(bytes_copied);
            })?;
        } else {
            let copied = std::fs::copy(&source, &dest).map_err(|e| {
                fmt_io(
                    &format!("Could not copy {} to {}", source.display(), dest.display()),
                    &e,
                )
            })?;
            sync_copied(&dest)
                .map_err(|e| fmt_io(&format!("Could not write {}", dest.display()), &e))?;
            bytes_copied += copied;
            report(bytes_copied);
        }
    }

    let mut skipped_links = Vec::new();
    for rel in &links {
        check_cancel()?;
        let source = old_path.join(rel);
        let dest = new_path.join(rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| fmt_io(&format!("Could not create {}", parent.display()), &e))?;
        }
        let Err(e) = recreate_link(&source, &dest, old_path, new_path) else {
            continue;
        };
        let copied = std::fs::metadata(&source).is_ok_and(|m| m.is_file())
            && std::fs::copy(&source, &dest).and_then(|_| sync_copied(&dest)).is_ok();
        if !copied {
            log::warn!(
                "Move: {}",
                fmt_io(&format!("could not recreate the link {} in the new folder", rel.display()), &e)
            );
            skipped_links.push(rel.clone());
        }
    }

    emit(100.0, bytes_copied, total_bytes, 0.0, 0.0);
    Ok(Transfer {
        renamed: false,
        files: files.len(),
        bytes: bytes_copied,
        skipped_links,
    })
}

// Deletes a file or a folder link without following the link.
fn remove_entry(path: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::FileTypeExt;
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink_dir()) {
        return std::fs::remove_dir(path);
    }
    std::fs::remove_file(path)
}

// Deletes one file, clearing read-only once and retrying locked files within a shared budget.
fn remove_with_retry(path: &Path, budget_ms: &mut u64) -> Result<(), String> {
    let mut retries = 0u32;
    let mut cleared_readonly = false;
    loop {
        let e = match remove_entry(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => e,
        };
        if e.raw_os_error() == Some(ERROR_ACCESS_DENIED) {
            let readonly = std::fs::symlink_metadata(path)
                .ok()
                .filter(|m| !m.file_type().is_symlink() && m.permissions().readonly());
            let Some(meta) = readonly.filter(|_| !cleared_readonly) else {
                return Err(e.to_string());
            };
            let mut perms = meta.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            std::fs::set_permissions(path, perms).map_err(|_| e.to_string())?;
            cleared_readonly = true;
            continue;
        }
        if retries >= REMOVE_RETRIES_PER_FILE || *budget_ms < REMOVE_RETRY_DELAY_MS {
            return Err(e.to_string());
        }
        retries += 1;
        *budget_ms -= REMOVE_RETRY_DELAY_MS;
        std::thread::sleep(std::time::Duration::from_millis(REMOVE_RETRY_DELAY_MS));
    }
}

// Removes a folder and all it holds, trying five times before giving up.
fn remove_root(root: &Path) -> Result<(), String> {
    for i in 0..5 {
        match std::fs::remove_dir_all(root) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                if i == 4 {
                    return Err(e.to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
        }
    }
    Ok(())
}

// Deletes the old copy of a moved game and returns each item that could not be removed.
fn remove_old_copy(root: &Path) -> Vec<Value> {
    let files = list_files(root);
    let mut failures: Vec<Value> = Vec::new();
    let mut budget_ms = REMOVE_RETRY_BUDGET_MS;
    for (file, _) in &files {
        if let Err(e) = remove_with_retry(file, &mut budget_ms) {
            log::warn!("Move: could not remove the old copy {}: {e}", file.display());
            failures.push(json!({ "file": file.to_string_lossy(), "error": e }));
        }
    }
    if let Err(e) = remove_root(root) {
        log::warn!("Move: could not remove the old folder {}: {e}", root.display());
        failures.push(json!({ "file": root.to_string_lossy(), "error": e }));
    }
    failures
}

// Tells whether a folder, even one not made yet, is or holds another game's install or lies inside one.
fn holds_other_game(app: &App, profile_id: &str, path: &Path) -> bool {
    let others = other_game_paths(&app.backend().config, profile_id);
    let real = match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => format!("{}\\{}", resolved(parent), name.to_string_lossy()),
        _ => resolved(path),
    };
    let written = path.to_string_lossy();
    others.iter().any(|other| is_nested(other, &written) || is_nested(&resolved(Path::new(other)), &real))
}

// Moves a game to a new folder with progress, rolling back on failure or cancel.
pub async fn run_move(
    app: &App,
    profile: &'static Value,
    old_path: PathBuf,
    new_path: PathBuf,
) -> Value {
    let profile_id = game_profiles::profile_id(profile).to_string();
    let fail = |message: String| -> Value {
        crate::backend::downloads::queue::publish(
            app,
            "move-progress",
            Phase::Error,
            json!({
                "percentage": 0,
                "processedBytes": 0,
                "totalBytes": 0,
                "speed": 0,
                "eta": 0,
                "gameId": profile_id,
                "status": "error",
                "error": message,
            }),
        );
        err_response(format!("Move failed: {message}"))
    };
    let cancel = MoveCancel::register(&profile_id);

    if let Some(message) = running_refusal(app, profile).await {
        return fail(message);
    }
    let configured = app
        .backend()
        .config
        .get(&format!("games.{profile_id}.gamePath"));
    if normalized(configured.as_str().unwrap_or("")) != normalized(&old_path.to_string_lossy()) {
        return fail(format!(
            "{} is no longer at {}. Nothing was moved.",
            game_profiles::display_name(profile),
            old_path.display()
        ));
    }
    if is_nested(&new_path.to_string_lossy(), &old_path.to_string_lossy()) {
        return fail(MOVE_NESTED.to_string());
    }
    if !old_path.is_dir() {
        return fail(format!("{} was not found.", old_path.display()));
    }
    if is_shared_folder(app, &profile_id, &old_path.to_string_lossy()) {
        return fail(format!(
            "{} is not used by this game alone, so Peebify will not move it. Locate the game's own folder first.",
            old_path.display()
        ));
    }
    if new_path.exists() {
        return fail(format!(
            "{} already exists. Pick another location.",
            new_path.display()
        ));
    }
    if holds_other_game(app, &profile_id, &new_path) {
        return fail(format!(
            "{} holds or sits inside another game's install. Pick another location.",
            new_path.display()
        ));
    }

    log::info!(
        "Moving {profile_id} from {} to {}...",
        old_path.display(),
        new_path.display()
    );
    let _power = crate::backend::system::platform::TransferGuard::acquire();
    let started = Instant::now();
    record_pending_move(app, &profile_id, &old_path, &new_path);

    let app_for_task = app.clone();
    let profile_id_task = profile_id.clone();
    let old_for_task = old_path.clone();
    let new_for_task = new_path.clone();
    let cancel_for_task = Arc::clone(&cancel.flag);
    let result = host::spawn_blocking(move || -> Result<Transfer, String> {
        let emit = |percentage: f64, bytes_copied: u64, total_bytes: u64, speed: f64, eta: f64| {
            crate::backend::downloads::queue::publish(
                &app_for_task,
                "move-progress",
                Phase::Downloading,
                json!({
                    "percentage": percentage,
                    "processedBytes": bytes_copied,
                    "totalBytes": total_bytes,
                    "speed": speed,
                    "eta": eta,
                    "gameId": profile_id_task,
                }),
            );
        };
        transfer(&emit, &cancel_for_task, &old_for_task, &new_for_task)
    })
    .await
    .map_err(|e| format!("move task panicked: {e}"))
    .and_then(|r| r);
    drop(cancel);

    let moved = match result {
        Ok(moved) => moved,
        Err(e) => {
            let cancelled = e == MOVE_CANCELLED;
            if cancelled {
                log::info!(
                    "Move of {profile_id} cancelled after {:.1} s; removing the partial copy at {}.",
                    started.elapsed().as_secs_f64(),
                    new_path.display()
                );
            } else {
                log::error!(
                    "Failed to move {profile_id} after {:.1} s: {e}",
                    started.elapsed().as_secs_f64()
                );
            }
            if old_path.is_dir() {
                let partial = new_path.clone();
                let removed = host::spawn_blocking(move || std::fs::remove_dir_all(&partial))
                    .await
                    .unwrap_or_else(|e| Err(std::io::Error::other(e.to_string())));
                if let Err(rm_err) = removed {
                    if rm_err.kind() != std::io::ErrorKind::NotFound {
                        log::warn!(
                            "Move rollback: {}",
                            fmt_io(
                                &format!("could not remove partial copy at {}", new_path.display()),
                                &rm_err
                            )
                        );
                    }
                }
            } else {
                log::warn!(
                    "Move rollback skipped: {} is gone, so {} was kept.",
                    old_path.display(),
                    new_path.display()
                );
            }
            clear_pending_move(app, &profile_id);
            if cancelled {
                crate::backend::downloads::queue::publish(
                    app,
                    "move-progress",
                    Phase::Cancelled,
                    json!({
                        "percentage": 0,
                        "speed": 0,
                        "eta": 0,
                        "gameId": profile_id,
                        "status": "cancelled",
                    }),
                );
                return json!({ "success": false, "cancelled": true, "error": MOVE_CANCELLED });
            }
            return fail(e);
        }
    };

    crate::backend::system::config::set_config_value(
        app,
        &format!("games.{profile_id}.gamePath"),
        json!(new_path.to_string_lossy()),
    );
    crate::backend::downloads::commands::follow_moved_pending_install(
        app,
        &profile_id,
        &old_path.to_string_lossy(),
        &new_path.to_string_lossy(),
    );
    app.backend().config.flush();

    let failures = if moved.renamed {
        Vec::new()
    } else {
        crate::backend::downloads::queue::publish(
            app,
            "move-progress",
            Phase::Moving,
            json!({
                "status": REMOVING_OLD_COPY,
                "percentage": 100,
                "processedBytes": moved.bytes,
                "totalBytes": moved.bytes,
                "speed": 0,
                "eta": 0,
                "gameId": profile_id,
            }),
        );
        let old_for_cleanup = old_path.clone();
        host::spawn_blocking(move || remove_old_copy(&old_for_cleanup))
            .await
            .unwrap_or_else(|e| {
                vec![json!({ "file": old_path.to_string_lossy(), "error": e.to_string() })]
            })
    };
    clear_pending_move(app, &profile_id);
    app.backend().shaders.on_game_updated(&profile_id);

    if moved.renamed {
        log::info!(
            "Moved {profile_id} to {} by rename in {:.1} s.",
            new_path.display(),
            started.elapsed().as_secs_f64(),
        );
    } else {
        log::info!(
            "Moved {profile_id} to {} by copy in {:.1} s: {} files, {:.2} GB, {} left in the old folder.",
            new_path.display(),
            started.elapsed().as_secs_f64(),
            moved.files,
            peebify_transfer::progress::gib(moved.bytes as f64),
            failures.len()
        );
    }

    let mut warnings: Vec<String> = Vec::new();
    if !failures.is_empty() {
        warnings.push(format!(
            "Moved {} to the new folder. {} item{} in {} could not be removed. Delete them manually if needed.",
            game_profiles::display_name(profile),
            failures.len(),
            if failures.len() == 1 { "" } else { "s" },
            old_path.display()
        ));
        remember_leftovers(&profile_id, &old_path);
    } else if !moved.skipped_links.is_empty() {
        remember_leftovers(&profile_id, &new_path);
    }
    if !moved.skipped_links.is_empty() {
        let names: Vec<String> = moved
            .skipped_links
            .iter()
            .take(3)
            .map(|rel| rel.display().to_string())
            .collect();
        warnings.push(format!(
            "Peebify could not recreate {} linked item{} in the new folder ({}{}). Recreate {} if you still need {}.",
            moved.skipped_links.len(),
            if moved.skipped_links.len() == 1 { "" } else { "s" },
            names.join(", "),
            if moved.skipped_links.len() > names.len() { ", …" } else { "" },
            if moved.skipped_links.len() == 1 { "it" } else { "them" },
            if moved.skipped_links.len() == 1 { "it" } else { "them" },
        ));
    }
    let warning = (!warnings.is_empty()).then(|| warnings.join(" "));
    crate::backend::downloads::queue::publish(
        app,
        "move-progress",
        Update::new(Phase::Done).warning(warning.is_some()),
        json!({
            "percentage": 100,
            "processedBytes": moved.bytes,
            "totalBytes": moved.bytes,
            "gameId": profile_id,
            "status": if warning.is_some() { "completed-with-warnings" } else { "completed" },
            "message": warning,
        }),
    );

    let Some(warning) = warning else {
        return ok_with(json!({ "newPath": new_path.to_string_lossy() }));
    };
    log::warn!("Move ({profile_id}): {warning}");
    ok_with(json!({
        "newPath": new_path.to_string_lossy(),
        "warning": warning,
    }))
}

// ------------ Uninstall Game ------------
// Deletes the game's files, forgets its saved install path and removes its mods, and reports anything that could not be deleted.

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
    crate::backend::downloads::commands::clear_pending_install(app, profile_id);
}

const KEPT_FOLDER: &str = "Kept from uninstall";
const KEPT_SEARCH_DEPTH: usize = 8;

#[derive(Debug, Default)]
struct Kept {
    moved: usize,
    stuck: usize,
    captures_inside: bool,
    left: Vec<PathBuf>,
}

// Finds the screenshot folders the game saved inside its folder that hold a file, never through a link.
pub(in crate::backend) fn player_folders(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let real_dir = entry.file_type().is_ok_and(|kind| kind.is_dir() && !kind.is_symlink());
            if !real_dir {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let shots =
                crate::backend::downloads::repair::SCREENSHOT_DIRS.iter().any(|dir| dir.eq_ignore_ascii_case(&name));
            if shots && !list_files(&entry.path()).is_empty() {
                found.push(entry.path());
            } else if !shots && depth + 1 < KEPT_SEARCH_DEPTH {
                pending.push((entry.path(), depth + 1));
            }
        }
    }
    found.sort();
    found
}

// Returns a folder path under the base named after the folder, with a number added while that name is taken.
fn free_destination(base: &Path, name: &str) -> PathBuf {
    let mut picked = base.join(name);
    let mut number = 2;
    while picked.exists() {
        picked = base.join(format!("{name} ({number})"));
        number += 1;
    }
    picked
}

// Copies a folder's files and subfolders into an empty folder, skipping links, and fails on the first error.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            continue;
        }
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            std::fs::create_dir(&target)?;
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

// Moves the screenshot folders out of the game folder before an uninstall and lists the ones that must stay.
fn keep_player_folders(game_dir: &Path, kept_base: &Path, captures: &Path) -> Kept {
    let mut kept = Kept::default();
    let game_text = resolved(game_dir);
    let captures_real = resolved(captures);
    let own_name = kept_base.parent().and_then(Path::file_name).map(|name| name.to_string_lossy().to_lowercase());
    let own_captures = own_name.map(|name| format!("{captures_real}\\{name}"));
    for protected in std::iter::once(captures_real.clone()).chain(own_captures) {
        if !is_same_or_inside(&protected, &game_text) || kept.captures_inside {
            continue;
        }
        log::warn!("Uninstall: the captures folder {protected} is inside the game folder, so it stays.");
        let rest = protected[game_text.len()..].trim_start_matches('\\');
        kept.left.push(if rest.is_empty() { game_dir.to_path_buf() } else { game_dir.join(rest) });
        kept.captures_inside = true;
    }
    let mut folders = Vec::new();
    for folder in player_folders(game_dir) {
        if within(&folder, &kept.left) {
            continue;
        }
        if kept.left.iter().any(|left| within(left, std::slice::from_ref(&folder))) {
            log::warn!("Uninstall: {} holds the captures folder, so it stays.", folder.display());
            kept.left.push(folder);
            continue;
        }
        folders.push(folder);
    }
    if folders.is_empty() {
        return kept;
    }
    let base_inside = is_same_or_inside(&kept_base.to_string_lossy(), &game_text)
        || std::fs::create_dir_all(kept_base).is_err()
        || is_same_or_inside(&resolved(kept_base), &game_text);
    for folder in folders {
        let name = folder.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        if base_inside || name.is_empty() {
            log::warn!("Uninstall: {} stays, because there is nowhere safe to move it.", folder.display());
            kept.stuck += 1;
            kept.left.push(folder);
            continue;
        }
        let dest = free_destination(kept_base, &name);
        match std::fs::rename(&folder, &dest) {
            Ok(()) => {
                log::info!("Uninstall: moved {} to {}.", folder.display(), dest.display());
                kept.moved += 1;
                continue;
            }
            Err(e) => log::info!("Uninstall: {} could not be moved ({e}), so it is copied.", folder.display()),
        }
        if let Err(e) = std::fs::create_dir(&dest) {
            log::warn!("Uninstall: {} stays, because {} could not be made ({e}).", folder.display(), dest.display());
            kept.stuck += 1;
            kept.left.push(folder);
            continue;
        }
        match copy_tree(&folder, &dest) {
            Ok(()) => {
                log::info!("Uninstall: copied {} to {}.", folder.display(), dest.display());
                kept.moved += 1;
            }
            Err(e) => {
                log::warn!("Uninstall: {} could not be copied ({e}), so it stays.", folder.display());
                if let Err(e) = std::fs::remove_dir_all(&dest) {
                    log::warn!("Uninstall: the partial copy {} stays ({e}).", dest.display());
                }
                kept.stuck += 1;
                kept.left.push(folder);
            }
        }
    }
    kept
}

// Tells whether the path is one of the kept folders or inside one.
fn within(path: &Path, kept: &[PathBuf]) -> bool {
    let text = path.to_string_lossy();
    kept.iter().any(|folder| is_same_or_inside(&text, &folder.to_string_lossy()))
}

// Removes the empty folders under the root and the root itself, deepest first, leaving the kept folders alone.
fn remove_empty_folders(root: &Path, kept: &[PathBuf]) {
    if within(root, kept) {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            if entry.file_type().is_ok_and(|kind| kind.is_dir() && !kind.is_symlink()) {
                remove_empty_folders(&entry.path(), kept);
            }
        }
    }
    let _ = std::fs::remove_dir(root);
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
            let (files, bytes) = crate::backend::downloads::commands::discard_partial_install(
                Path::new(&pending_path),
                &profile_id,
            )
            .await;
            log::info!(
                "Uninstall ({profile_id}): discarded {files} unfinished download file(s), {:.2} GB.",
                bytes as f64 / 1e9
            );
            crate::backend::downloads::commands::clear_pending_install(app, &profile_id);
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
        crate::backend::mods::files::remove_game_mods(app, profile).await;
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

    if let Some(app_id) = crate::backend::downloads::commands::steam_copy_at(&game_path, profile).await {
        let name = game_profiles::display_name(profile);
        let Some(steam_exe) = super::steam::steam_exe() else {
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
        if let Err(e) = super::steam::request_uninstall(&steam_exe, &app_id).await {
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
        crate::backend::mods::files::remove_game_mods(app, profile).await;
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
        crate::backend::shaders::recorder::forget_opt_in(app, &profile_id);
        crate::backend::mods::files::remove_game_mods(app, profile).await;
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
    let captures = crate::backend::overlay::capture_dir(app);
    let kept_base = captures.join(crate::backend::overlay::capture::game_folder(&profile_id)).join(KEPT_FOLDER);
    let kept_base_task = kept_base.clone();

    let outcome = host::spawn_blocking(move || {
        let app = app_for_task;
        let profile_id = profile_id_task;
        let send = |payload: Value| {
            publish_uninstall_progress(&app, &profile_id, Phase::Downloading, payload)
        };

        send(json!({ "percentage": 0 }));
        let kept = keep_player_folders(&game_path_buf, &kept_base_task, &captures);
        let mut files = list_files(&game_path_buf);
        files.retain(|(file, _)| !within(file, &kept.left));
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

        if !kept.left.is_empty() {
            remove_empty_folders(&game_path_buf, &kept.left);
        } else if let Err(e) = remove_root(&game_path_buf) {
            log::warn!(
                "Uninstall: root removal failed for {}: {e}",
                game_path_buf.display()
            );
            failures.push(json!({ "file": game_path_buf.to_string_lossy(), "error": e }));
        }

        (deleted, total_files, removed_bytes, failures, kept)
    })
    .await;

    let (deleted, total_files, removed_bytes, failures, kept) = match outcome {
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
    crate::backend::mods::files::remove_game_mods(app, profile).await;

    log::info!(
        "Uninstall {profile_id}: removed {deleted} of {total_files} files ({:.2} GB) in {:.1} s, {} failures.",
        peebify_transfer::progress::gib(removed_bytes as f64),
        started.elapsed().as_secs_f64(),
        failures.len()
    );

    let name = game_profiles::display_name(profile);
    let mut notes: Vec<String> = Vec::new();
    if !failures.is_empty() {
        notes.push(format!(
            "Removed {deleted} of {total_files} files. {} item{} could not be removed (likely held by another program or antivirus). Delete the leftovers manually if needed.",
            failures.len(),
            if failures.len() == 1 { "" } else { "s" }
        ));
    }
    if kept.captures_inside {
        notes.push(format!("Your captures folder is inside {game_path}, so it was left in place."));
    }
    if kept.stuck > 0 {
        notes.push(format!(
            "{} screenshot folder{} could not be moved out, so {} left in {game_path}.",
            kept.stuck,
            if kept.stuck == 1 { "" } else { "s" },
            if kept.stuck == 1 { "it was" } else { "they were" }
        ));
    }
    let summary = (!notes.is_empty()).then(|| notes.join(" "));
    if summary.is_some() {
        remember_leftovers(&profile_id, Path::new(&game_path));
    }
    let moved_note = (kept.moved > 0)
        .then(|| format!("Screenshots from {name}'s folder were moved to {}.", kept_base.display()));
    if let Some(note) = &moved_note {
        log::info!("Uninstall ({profile_id}): {note}");
    }
    let message = match (&summary, &moved_note) {
        (Some(summary), Some(note)) => Some(format!("{summary} {note}")),
        (summary, note) => summary.clone().or_else(|| note.clone()),
    };
    send_progress(
        Update::new(Phase::Done).warning(summary.is_some()),
        json!({
            "percentage": 100,
            "status": if summary.is_some() { "completed-with-warnings" } else { "completed" },
            "message": message,
        }),
    );

    if let Some(summary) = summary {
        log::warn!("Uninstall ({profile_id}): {summary}");
        return ok_with(json!({ "warning": summary, "path": game_path }));
    }

    log::info!("Game ({profile_id}) uninstalled successfully ({deleted} files).");
    ok_response()
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        link_target_in, old_copy_deletable, recover_move, remove_with_retry, scan_tree, stream_copy, sync_copied,
        transfer, Recovery, Scan, *,
    };

    // ------------ Move And Uninstall Tests ------------
    // Covers the move and uninstall rules.

    #[test]
    fn leftovers_open_the_nearest_folder_that_still_exists() {
        let root = std::env::temp_dir().join(format!("peebify-leftovers-{}", std::process::id()));
        let kept = root.join("Wuthering Waves");
        std::fs::create_dir_all(&kept).unwrap();
        assert_eq!(nearest_existing_dir(&kept), Some(kept.as_path()));
        assert_eq!(
            nearest_existing_dir(&kept.join("Client").join("Binaries")),
            Some(kept.as_path())
        );
        std::fs::remove_dir_all(&kept).unwrap();
        assert_eq!(nearest_existing_dir(&kept), Some(root.as_path()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_folder_name_keeps_the_existing_default_folders() {
        assert_eq!(
            game_profiles::install_folder_name(game_profiles::profile("hsr")),
            "Honkai Star Rail"
        );
        assert_eq!(
            game_profiles::install_folder_name(game_profiles::profile("gf2")),
            "Girls' Frontline 2 Exilium"
        );
        assert_eq!(
            game_profiles::install_folder_name(game_profiles::profile("wuwa")),
            "Wuthering Waves"
        );
    }

    #[test]
    fn install_folder_name_strips_trailing_dots_and_falls_back_to_the_id() {
        let dotted = json!({ "id": "x", "displayName": "Game: Name. . " });
        assert_eq!(game_profiles::install_folder_name(&dotted), "Game Name");
        let unnamed = json!({ "id": "nameless", "displayName": "" });
        assert_eq!(game_profiles::install_folder_name(&unnamed), "nameless");
    }

    fn protected() -> Protected {
        Protected {
            exact: vec![
                r"C:\Program Files".to_string(),
                r"C:\Users\me\Desktop".to_string(),
                r"D:\Peebify\games".to_string(),
            ],
            tree: vec![r"C:\Windows".to_string()],
            keep: vec![
                r"C:\Users\me".to_string(),
                r"D:\Peebify".to_string(),
                r"E:\Games\Other".to_string(),
            ],
        }
    }

    #[test]
    fn nested_same_folder() {
        assert!(is_nested(r"D:\Games\WW", r"D:\Games\WW"));
    }

    #[test]
    fn nested_child_folder() {
        assert!(is_nested(r"D:\Games\WW\Wuthering Waves", r"D:\Games\WW"));
        assert!(is_nested(r"D:\Games\WW", r"D:\Games\WW\Client"));
    }

    #[test]
    fn nested_ignores_case_slashes_and_trailing_separator() {
        assert!(is_nested(r"d:\games\ww\sub", r"D:\Games\WW\"));
        assert!(is_nested("D:/Games/WW/sub", r"D:\Games\WW"));
    }

    #[test]
    fn sibling_with_shared_prefix_is_not_nested() {
        assert!(!is_nested(r"D:\Games\WW2", r"D:\Games\WW"));
        assert!(!is_nested(r"D:\Games\WW", r"D:\Games\WW2\Wuthering Waves"));
    }

    #[test]
    fn drive_root_nests_everything_on_it() {
        assert!(is_nested(r"D:\Games\WW", r"D:\"));
        assert!(!is_nested(r"E:\Games\WW", r"D:\"));
    }

    #[test]
    fn uninstall_refuses_drive_and_share_roots() {
        let p = protected();
        assert!(p.refuses(r"E:\"));
        assert!(p.refuses("E:"));
        assert!(p.refuses(r"\\server\share"));
        assert!(p.refuses(""));
    }

    #[test]
    fn uninstall_refuses_known_and_system_folders() {
        let p = protected();
        assert!(p.refuses(r"C:\Program Files"));
        assert!(p.refuses(r"c:\users\me\desktop\"));
        assert!(p.refuses(r"C:\Windows\System32"));
        assert!(p.refuses(r"D:\Peebify\games"));
        assert!(p.refuses(r"F:\SteamLibrary\steamapps\common"));
        assert!(p.refuses(r"F:\SteamLibrary\steamapps"));
    }

    #[test]
    fn uninstall_refuses_ancestors_of_kept_folders() {
        let p = protected();
        assert!(p.refuses(r"C:\Users"));
        assert!(p.refuses(r"C:\Users\me"));
        assert!(p.refuses(r"D:\Peebify"));
        assert!(p.refuses(r"E:\Games"));
    }

    #[test]
    fn uninstall_allows_real_game_folders() {
        let p = protected();
        assert!(!p.refuses(r"C:\Program Files\HoYoPlay\games\Genshin Impact game"));
        assert!(!p.refuses(r"D:\Peebify\games\Wuthering Waves"));
        assert!(!p.refuses(r"C:\Users\me\Peebify Games\Zenless Zone Zero"));
        assert!(!p.refuses(r"F:\SteamLibrary\steamapps\common\Wuthering Waves"));
        assert!(!p.refuses(r"E:\Games\Other2"));
    }

    #[test]
    fn uninstall_mark_is_exclusive_and_released_on_drop() {
        let first = mark_uninstalling("test-mark-game");
        assert!(first.is_some());
        assert!(is_uninstalling("test-mark-game"));
        assert!(mark_uninstalling("test-mark-game").is_none());
        drop(first);
        assert!(!is_uninstalling("test-mark-game"));
    }

    #[test]
    fn recover_move_deletes_only_a_partial_destination() {
        let root = std::env::temp_dir().join(format!("peebify-move-test-{}", std::process::id()));
        let from = root.join("old");
        let to = root.join("new");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("partial.bin"), b"x").unwrap();
        let from_text = from.to_string_lossy().into_owned();

        assert_eq!(recover_move("wuwa", &from_text, &from, &to, &[]), Recovery::Keep);
        assert!(!to.exists());
        assert!(from.exists());

        std::fs::create_dir_all(&to).unwrap();
        std::fs::remove_dir_all(&from).unwrap();
        assert_eq!(
            recover_move("wuwa", &from_text, &from, &to, &[]),
            Recovery::Adopt(to.to_string_lossy().into_owned())
        );
        assert!(to.exists());

        let to_text = to.to_string_lossy().into_owned();
        assert_eq!(recover_move("wuwa", &to_text, &from, &to, &[]), Recovery::Keep);
        assert!(to.exists());

        std::fs::create_dir_all(&from).unwrap();
        assert_eq!(
            recover_move("wuwa", &from_text, &from, &to, std::slice::from_ref(&to_text)),
            Recovery::Keep
        );
        assert!(to.exists());

        assert_eq!(
            recover_move("wuwa", &to_text, &from, &to, &[]),
            Recovery::OldCopy(from.clone())
        );
        assert!(from.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_old_copy_is_only_deleted_when_it_is_the_games_own_folder() {
        let root = std::env::temp_dir().join(format!("peebify-old-copy-{}", uuid::Uuid::new_v4()));
        let from = root.join("old");
        let to = root.join("new");
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let to_text = to.to_string_lossy().into_owned();
        let missing = root.join("gone").to_string_lossy().into_owned();
        let other = from.join("Other Game").to_string_lossy().into_owned();

        let own = old_copy_deletable(&to_text, &from, &[]);
        let new_copy_missing = old_copy_deletable(&missing, &from, &[]);
        let holds_other_game = old_copy_deletable(&to_text, &from, &[other]);
        let holds_new_copy = old_copy_deletable(&to_text, &root, &[]);
        let _ = std::fs::remove_dir_all(&root);

        assert!(own);
        assert!(!new_copy_missing);
        assert!(!holds_other_game);
        assert!(!holds_new_copy);
    }

    #[test]
    fn the_launcher_folder_is_refused_except_its_games_folder() {
        let launcher = r"D:\Peebify";
        assert!(in_launcher_payload(r"D:\Peebify\Wuthering Waves", launcher));
        assert!(in_launcher_payload(r"d:\peebify\resources\Wuthering Waves", launcher));
        assert!(in_launcher_payload(r"D:\Peebify", launcher));
        assert!(!in_launcher_payload(r"D:\Peebify\games\Wuthering Waves", launcher));
        assert!(!in_launcher_payload(r"D:\Peebify Games\Wuthering Waves", launcher));
        assert!(!in_launcher_payload(r"E:\Wuthering Waves", launcher));
        assert!(!in_launcher_payload(r"E:\Wuthering Waves", ""));
    }

    #[test]
    fn links_into_the_old_folder_follow_the_move() {
        let old_root = Path::new(r"D:\Games\WW");
        let new_root = Path::new(r"E:\WW");
        assert_eq!(
            link_target_in(new_root, old_root, Path::new(r"D:\Games\WW\Client\Mods")),
            PathBuf::from(r"E:\WW\Client\Mods")
        );
        assert_eq!(
            link_target_in(new_root, old_root, Path::new(r"\\?\d:\games\ww\Shots")),
            PathBuf::from(r"E:\WW\Shots")
        );
        assert_eq!(
            link_target_in(new_root, old_root, Path::new(r"F:\Mods")),
            PathBuf::from(r"F:\Mods")
        );
        assert_eq!(
            link_target_in(new_root, old_root, Path::new(r"D:\Games\WW2\Mods")),
            PathBuf::from(r"D:\Games\WW2\Mods")
        );
    }

    #[test]
    fn deletes_clear_read_only_and_spend_no_budget_on_success() {
        let dir = std::env::temp_dir().join(format!("peebify-remove-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let locked = dir.join("readonly.bin");
        std::fs::write(&locked, b"x").unwrap();
        let mut perms = std::fs::metadata(&locked).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&locked, perms).unwrap();

        let mut budget = REMOVE_RETRY_BUDGET_MS;
        let removed = remove_with_retry(&locked, &mut budget);
        let gone = !locked.exists();
        let missing = remove_with_retry(&dir.join("absent.bin"), &mut budget);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(removed.is_ok());
        assert!(gone);
        assert!(missing.is_ok());
        assert_eq!(budget, REMOVE_RETRY_BUDGET_MS);
    }

    #[test]
    fn a_read_only_copy_is_flushed_and_stays_read_only() {
        let dir = std::env::temp_dir().join(format!("peebify-sync-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.ini");
        std::fs::write(&file, b"x").unwrap();
        let mut perms = std::fs::metadata(&file).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&file, perms).unwrap();

        let synced = sync_copied(&file);
        let still_readonly = std::fs::metadata(&file).unwrap().permissions().readonly();
        let mut writable = std::fs::metadata(&file).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        writable.set_readonly(false);
        let _ = std::fs::set_permissions(&file, writable);
        let _ = std::fs::remove_dir_all(&dir);

        assert!(synced.is_ok());
        assert!(still_readonly);
    }

    #[test]
    fn a_cancelled_move_stops_before_it_changes_anything() {
        let root = std::env::temp_dir().join(format!("peebify-move-cancel-{}", uuid::Uuid::new_v4()));
        let old = root.join("old");
        let new = root.join("new");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("game.exe"), b"x").unwrap();
        let cancel = AtomicBool::new(true);
        let result = transfer(&|_, _, _, _, _| {}, &cancel, &old, &new);
        let kept = old.join("game.exe").is_file();
        let created = new.exists();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(result.err().as_deref(), Some(MOVE_CANCELLED));
        assert!(kept && !created);
    }

    #[test]
    fn a_same_drive_move_is_a_rename_without_a_walk() {
        let root = std::env::temp_dir().join(format!("peebify-move-rename-{}", uuid::Uuid::new_v4()));
        let old = root.join("old");
        let new = root.join("nested").join("new");
        std::fs::create_dir_all(old.join("Data")).unwrap();
        std::fs::write(old.join("Data").join("a.pak"), b"abc").unwrap();
        let cancel = AtomicBool::new(false);
        let result = transfer(&|_, _, _, _, _| {}, &cancel, &old, &new);
        let moved = new.join("Data").join("a.pak").is_file();
        let old_gone = !old.exists();
        let _ = std::fs::remove_dir_all(&root);
        let result = result.unwrap();
        assert!(result.renamed);
        assert_eq!((result.files, result.bytes), (0, 0));
        assert!(moved && old_gone);
    }

    #[test]
    fn a_streamed_copy_keeps_the_modified_time() {
        let root = std::env::temp_dir().join(format!("peebify-stream-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("big.pak");
        let dest = root.join("copy.pak");
        std::fs::write(&source, vec![7u8; 5 * 1024 * 1024 + 3]).unwrap();
        let stamp = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        std::fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(stamp)
            .unwrap();

        let mut copied = 0u64;
        let result = stream_copy(&source, &dest, &|| Ok(()), &mut |n| copied += n);
        let source_mtime = std::fs::metadata(&source).and_then(|m| m.modified()).unwrap();
        let dest_meta = std::fs::metadata(&dest).unwrap();
        let _ = std::fs::remove_dir_all(&root);

        assert!(result.is_ok());
        assert_eq!(copied, 5 * 1024 * 1024 + 3);
        assert_eq!(dest_meta.len(), copied);
        assert_eq!(dest_meta.modified().unwrap(), source_mtime);
    }

    #[test]
    fn only_a_move_still_copying_can_be_cancelled() {
        let id = "test-move-cancel-game";
        assert!(!cancel_running_move(id));
        let running = MoveCancel::register(id);
        assert!(cancel_running_move(id));
        assert!(running.flag.load(Ordering::SeqCst));
        drop(running);
        assert!(!cancel_running_move(id), "the copy finished, so nothing is left to stop");
    }

    #[test]
    fn move_speed_is_smoothed_over_a_window_and_gives_the_time_left() {
        let t0 = Instant::now();
        let mut rate = CopyRate::new(t0);
        assert_eq!(rate.sample(t0 + Duration::from_millis(100), 50), 0.0);
        let first = rate.sample(t0 + Duration::from_secs(1), 100_000_000);
        assert!((first - 100_000_000.0).abs() < 1.0);
        let second = rate.sample(t0 + Duration::from_secs(2), 100_000_000);
        assert!((second - 60_000_000.0).abs() < 1.0, "a stall only pulls it down part way");
        assert_eq!(eta_secs(50.0, 100, 600), 10.0);
        assert_eq!(eta_secs(0.0, 100, 600), 0.0);
        assert_eq!(eta_secs(50.0, 700, 600), 0.0);
    }

    #[cfg(windows)]
    #[test]
    fn a_junction_is_scanned_as_a_link_and_deleted_without_its_target() {
        let root = std::env::temp_dir().join(format!("peebify-junction-{}", uuid::Uuid::new_v4()));
        let game = root.join("game");
        let outside = root.join("outside");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(game.join("a.pak"), b"abc").unwrap();
        std::fs::write(outside.join("keep.txt"), b"keep").unwrap();
        let junction = game.join("Mods");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&outside)
            .output()
            .is_ok_and(|o| o.status.success());
        if !made {
            let _ = std::fs::remove_dir_all(&root);
            return;
        }

        let mut scan = Scan::default();
        let scanned = scan_tree(&game, &game, &mut scan);
        let mut budget = REMOVE_RETRY_BUDGET_MS;
        let removed = remove_with_retry(&junction, &mut budget);
        let target_kept = outside.join("keep.txt").exists();
        let link_gone = std::fs::symlink_metadata(&junction).is_err();
        let _ = std::fs::remove_dir_all(&root);

        assert!(scanned.is_ok());
        assert_eq!(scan.files.len(), 1);
        assert_eq!(scan.links, vec![PathBuf::from("Mods")]);
        assert_eq!(scan.total, 3);
        assert!(removed.is_ok());
        assert!(target_kept);
        assert!(link_gone);
    }

    #[test]
    fn an_uninstall_moves_the_screenshots_out_and_deletes_the_rest() {
        let root = std::env::temp_dir().join(format!("peebify-kept-{}", uuid::Uuid::new_v4()));
        let game = root.join("Game");
        let shots = game.join("Client").join("ScreenShot");
        std::fs::create_dir_all(shots.join("2026")).unwrap();
        std::fs::create_dir_all(game.join("Screenshots")).unwrap();
        std::fs::write(shots.join("2026").join("a.png"), b"shot").unwrap();
        std::fs::write(game.join("Client").join("game.pak"), b"pak").unwrap();
        let captures = root.join("Captures");
        let base = captures.join("Game").join(KEPT_FOLDER);

        let found = player_folders(&game);
        let kept = keep_player_folders(&game, &base, &captures);
        let moved = std::fs::read(base.join("ScreenShot").join("2026").join("a.png")).ok();
        let source_gone = !shots.exists();
        let pak_still_there = game.join("Client").join("game.pak").exists();
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(found, vec![shots]);
        assert_eq!(kept.moved, 1);
        assert!(kept.left.is_empty());
        assert_eq!(moved.as_deref(), Some(&b"shot"[..]));
        assert!(source_gone);
        assert!(pak_still_there);
    }

    #[test]
    fn an_uninstall_keeps_a_photo_album_in_the_game_folder() {
        let root = std::env::temp_dir().join(format!("peebify-kept-album-{}", uuid::Uuid::new_v4()));
        let game = root.join("Game");
        std::fs::create_dir_all(game.join("PhotoAlbum")).unwrap();
        std::fs::write(game.join("PhotoAlbum").join("a.png"), b"photo").unwrap();
        std::fs::create_dir_all(game.join("PetitPlanet_Data")).unwrap();
        let base = root.join("Captures").join("Game").join(KEPT_FOLDER);

        let found = player_folders(&game);
        let kept = keep_player_folders(&game, &base, &root.join("Captures"));
        let moved = std::fs::read(base.join("PhotoAlbum").join("a.png")).ok();
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(found, vec![game.join("PhotoAlbum")]);
        assert_eq!(kept.moved, 1);
        assert_eq!(moved.as_deref(), Some(&b"photo"[..]));
    }

    #[test]
    fn a_second_uninstall_keeps_the_first_screenshots_beside_the_new_ones() {
        let root = std::env::temp_dir().join(format!("peebify-kept-again-{}", uuid::Uuid::new_v4()));
        let game = root.join("Game");
        std::fs::create_dir_all(game.join("ScreenShot")).unwrap();
        std::fs::write(game.join("ScreenShot").join("new.png"), b"new").unwrap();
        let base = root.join("Captures").join("Game").join(KEPT_FOLDER);
        std::fs::create_dir_all(base.join("ScreenShot")).unwrap();
        std::fs::write(base.join("ScreenShot").join("old.png"), b"old").unwrap();

        let kept = keep_player_folders(&game, &base, &root.join("Captures"));
        let old = base.join("ScreenShot").join("old.png").exists();
        let new = base.join("ScreenShot (2)").join("new.png").exists();
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(kept.moved, 1);
        assert!(old);
        assert!(new);
    }

    #[test]
    fn a_captures_folder_inside_the_game_folder_is_left_alone() {
        let root = std::env::temp_dir().join(format!("peebify-kept-inside-{}", uuid::Uuid::new_v4()));
        let game = root.join("Game");
        let captures = game.join("Captures");
        std::fs::create_dir_all(captures.join("Game")).unwrap();
        std::fs::write(captures.join("Game").join("clip.mp4"), b"clip").unwrap();
        std::fs::create_dir_all(game.join("ScreenShot")).unwrap();
        std::fs::write(game.join("ScreenShot").join("a.png"), b"shot").unwrap();
        std::fs::write(game.join("game.exe"), b"exe").unwrap();
        let base = captures.join("Game").join(KEPT_FOLDER);

        let kept = keep_player_folders(&game, &base, &captures);
        let mut files = list_files(&game);
        files.retain(|(file, _)| !within(file, &kept.left));
        let doomed: Vec<PathBuf> = files.into_iter().map(|(file, _)| file).collect();
        for file in &doomed {
            std::fs::remove_file(file).unwrap();
        }
        remove_empty_folders(&game, &kept.left);
        let clip = captures.join("Game").join("clip.mp4").exists();
        let shot = game.join("ScreenShot").join("a.png").exists();
        let exe = game.join("game.exe").exists();
        let _ = std::fs::remove_dir_all(&root);

        assert_eq!(kept.moved, 0);
        assert_eq!(kept.left.len(), 2);
        assert!(kept.captures_inside);
        assert_eq!(kept.stuck, 1);
        assert!(clip);
        assert!(shot);
        assert!(!exe);
        assert!(doomed.iter().all(|file| file.ends_with("game.exe")));
    }

    #[test]
    fn empty_folders_go_but_a_kept_folder_and_its_parents_stay() {
        let root = std::env::temp_dir().join(format!("peebify-kept-empty-{}", uuid::Uuid::new_v4()));
        let game = root.join("Game");
        let kept = game.join("Client").join("ScreenShot");
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::create_dir_all(game.join("Data").join("Deep")).unwrap();

        remove_empty_folders(&game, std::slice::from_ref(&kept));
        let kept_there = kept.is_dir();
        let data_gone = !game.join("Data").exists();
        remove_empty_folders(&game, &[]);
        let all_gone = !game.exists();
        let _ = std::fs::remove_dir_all(&root);

        assert!(kept_there);
        assert!(data_gone);
        assert!(all_gone);
    }

    #[test]
    fn a_game_folder_that_is_also_its_captures_folder_loses_nothing() {
        let root = std::env::temp_dir().join(format!("peebify-kept-same-{}", uuid::Uuid::new_v4()));
        let game = root.join("Game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("clip.mp4"), b"clip").unwrap();
        std::fs::write(game.join("game.exe"), b"exe").unwrap();

        let kept = keep_player_folders(&game, &game.join(KEPT_FOLDER), &root);
        let mut files = list_files(&game);
        files.retain(|(file, _)| !within(file, &kept.left));
        let _ = std::fs::remove_dir_all(&root);

        assert!(kept.captures_inside);
        assert!(files.is_empty());
    }

    #[test]
    fn a_screenshot_folder_holding_the_captures_folder_stays_whole() {
        let root = std::env::temp_dir().join(format!("peebify-kept-around-{}", uuid::Uuid::new_v4()));
        let game = root.join("Game");
        let shots = game.join("ScreenShot");
        let captures = shots.join("Peebify");
        std::fs::create_dir_all(&captures).unwrap();
        std::fs::write(shots.join("a.png"), b"shot").unwrap();
        std::fs::write(game.join("game.exe"), b"exe").unwrap();

        let kept = keep_player_folders(&game, &captures.join("Game").join(KEPT_FOLDER), &captures);
        let mut files = list_files(&game);
        files.retain(|(file, _)| !within(file, &kept.left));
        let _ = std::fs::remove_dir_all(&root);

        assert!(kept.captures_inside);
        assert_eq!(kept.moved, 0);
        assert!(files.iter().all(|(file, _)| file.ends_with("game.exe")));
        assert_eq!(files.len(), 1);
    }
}
