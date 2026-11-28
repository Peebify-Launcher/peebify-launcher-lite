// ------------ Game Install Commands ------------
// The commands behind a game's Install, Repair, Clean up, Move and Uninstall buttons, plus the disk space and default install folder lookups.
// Each one resolves the game profile, refuses if something else is already using the game, and hands the real work to the operation queue.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use crate::backend::{err_response, library::{game_file_ops, game_profiles, steam}};
use super::engine::{GameDownloadManager, GameRepairManager, JobCore, CLEANUP_KIND};
use super::manifest;
use super::queue::{OperationQueue, Phase, Update};

mod download;
mod maintenance;
mod storage;
pub(in crate::backend) use download::{
    cancel_download, keep_going_while_playing, pause_download, prioritize_download, resume_download, start_download,
};
pub(in crate::backend) use maintenance::{
    cancel_cleanup, cancel_move, cancel_repair, clean_game_files, move_game_location, open_leftover_folder,
    pause_repair, resume_repair, select_install_directory, start_quick_repair, start_repair, uninstall_game,
};
pub(in crate::backend) use storage::{
    get_default_install_path, get_disk_space, get_game_storage, get_install_path_health,
};
pub(crate) use storage::adopt_default_location_installs;

// ------------ Engine Pools ------------
// Keeps one download manager and one repair manager per game, and the running clean-ups, along with the shared operation queue, so every command here talks to the same running jobs.
pub struct EnginePools {
    pub queue: Arc<OperationQueue>,
    downloads: Mutex<HashMap<String, Arc<GameDownloadManager>>>,
    repairs: Mutex<HashMap<String, Arc<GameRepairManager>>>,
    cleanups: Mutex<HashMap<String, Arc<JobCore>>>,
}

impl EnginePools {
    // Builds the pools and hooks the queue's resume so a parked job's manager picks up again.
    pub fn new(app: App) -> Arc<Self> {
        let pools = Arc::new(Self {
            queue: OperationQueue::new(app),
            downloads: Mutex::new(HashMap::new()),
            repairs: Mutex::new(HashMap::new()),
            cleanups: Mutex::new(HashMap::new()),
        });
        let weak: Weak<EnginePools> = Arc::downgrade(&pools);
        pools.queue.set_resume_hook(move |meta| {
            let Some(pools) = weak.upgrade() else {
                return;
            };
            if meta.op_type == "repair" {
                if let Some(mgr) = pools.repairs.lock().get(&meta.game_id) {
                    mgr.resume_repair();
                }
            } else if let Some(mgr) = pools.downloads.lock().get(&meta.game_id) {
                mgr.resume_download();
            }
        });
        pools
    }

    // Returns the game's download manager, creating it on first use and refreshing its profile.
    fn download_manager(
        &self,
        app: &App,
        profile: &'static Value,
    ) -> Arc<GameDownloadManager> {
        let id = game_profiles::profile_id(profile).to_string();
        let mut pool = self.downloads.lock();
        let mgr = pool
            .entry(id)
            .or_insert_with(|| GameDownloadManager::new(app.clone(), profile));
        mgr.set_profile(profile);
        Arc::clone(mgr)
    }

    // Returns the game's download manager if one was ever made, without creating it.
    fn existing_download_manager(&self, game_id: &str) -> Option<Arc<GameDownloadManager>> {
        self.downloads.lock().get(game_id).cloned()
    }

    // Returns the game's repair manager if one was ever made, without creating it.
    fn existing_repair_manager(&self, game_id: &str) -> Option<Arc<GameRepairManager>> {
        self.repairs.lock().get(game_id).cloned()
    }

    // Returns the game's repair manager, creating it on first use and refreshing its profile.
    fn repair_manager(&self, app: &App, profile: &'static Value) -> Arc<GameRepairManager> {
        let id = game_profiles::profile_id(profile).to_string();
        let mut pool = self.repairs.lock();
        let mgr = pool
            .entry(id)
            .or_insert_with(|| GameRepairManager::new(app.clone(), profile));
        mgr.set_profile(profile);
        Arc::clone(mgr)
    }
}

// Returns the app's shared engine pools.
fn pools(app: &App) -> Arc<EnginePools> {
    app.backend().engine.clone()
}

// Reads the game's configured install folder, or an empty string when none is set.
fn configured_game_path(app: &App, profile_id: &str) -> String {
    app.backend()
        .config
        .get(&format!("games.{profile_id}.gamePath"))
        .as_str()
        .unwrap_or("")
        .to_string()
}

// Returns the Steam app id when the folder holds the game's Steam copy, or nothing otherwise.
pub(in crate::backend) async fn steam_copy_at(path: &str, profile: &'static Value) -> Option<String> {
    steam::app_id(profile)?;
    let path = PathBuf::from(path);
    host::spawn_blocking(move || steam::detect(&path, profile))
        .await
        .ok()
        .flatten()
}

// ------------ Pending Install Tracking ------------
// Remembers in the config where a fresh install is going, so an install that got interrupted can be picked up or cleaned up on the next start.

// Returns the config key that holds a game's unfinished install.
fn pending_install_key(profile_id: &str) -> String {
    format!("games.{profile_id}.pendingInstall")
}

// Saves where a fresh install is going and when it began, flushing the config at once.
fn record_pending_install(app: &App, profile_id: &str, path: &str, version_type: &str) {
    crate::backend::system::config::set_config_value(
        app,
        &pending_install_key(profile_id),
        json!({
            "path": path,
            "versionType": version_type,
            "startedAt": chrono::Utc::now().to_rfc3339(),
        }),
    );
    app.backend().config.flush();
}

// Forgets the unfinished install and clears the incomplete update mark for a game.
pub(in crate::backend) fn clear_pending_install(app: &App, profile_id: &str) {
    forget_pending_install(app, profile_id);
    clear_update_incomplete(app, profile_id);
}

// Removes the game's unfinished install record from the config and flushes it.
fn forget_pending_install(app: &App, profile_id: &str) {
    crate::backend::system::config::set_config_value(app, &pending_install_key(profile_id), Value::Null);
    app.backend().config.flush();
}

// Returns the config key that marks a game's update as unfinished.
pub(in crate::backend) fn update_incomplete_key(profile_id: &str) -> String {
    format!("games.{profile_id}.updateIncomplete")
}

// Marks the game's installed files as incomplete so it cannot be played until fixed.
pub(super) fn mark_update_incomplete(app: &App, profile_id: &str) {
    crate::backend::system::config::set_config_value(app, &update_incomplete_key(profile_id), json!(true));
    app.backend().config.flush();
}

// Clears the incomplete update mark and refreshes the tray menu, doing nothing when unset.
pub(super) fn clear_update_incomplete(app: &App, profile_id: &str) {
    let state = app.backend();
    let key = update_incomplete_key(profile_id);
    if state.config.get(&key).is_null() {
        return;
    }
    crate::backend::system::config::set_config_value(app, &key, Value::Null);
    state.config.flush();
    log::info!("{profile_id}: the installed files are complete again, so it can be played.");
    state.window.update_tray_menu();
}

// Points the unfinished install record at the new folder when the game's folder was moved.
pub(in crate::backend) fn follow_moved_pending_install(
    app: &App,
    profile_id: &str,
    old_path: &str,
    new_path: &str,
) {
    let key = format!("{}.path", pending_install_key(profile_id));
    let recorded = app.backend().config.get(&key);
    if recorded.as_str().is_some_and(|p| crate::backend::system::fs_util::same_path(p, old_path)) {
        crate::backend::system::config::set_config_value(app, &key, json!(new_path));
        app.backend().config.flush();
    }
}

// Deletes the files a partial install left behind and returns how many files and bytes went.
pub(in crate::backend) async fn discard_partial_install(install_path: &Path, profile_id: &str) -> (u64, u64) {
    let (path, id) = (install_path.to_path_buf(), profile_id.to_string());
    host::spawn_blocking(move || super::validator::discard_partial_install_for(&path, &id))
        .await
        .unwrap_or((0, 0))
}

// Discards a cancelled install's partial files and logs how much was removed.
async fn discard_cancelled_install(profile_id: &str, install_path: &Path) {
    let (files, bytes) = discard_partial_install(install_path, profile_id).await;
    if files > 0 {
        log::info!(
            "Cancelled {profile_id} install: discarded {files} file(s), {:.2} GB.",
            bytes as f64 / 1e9
        );
    }
}

// Tells why a requested install path is refused, requiring a full path ending in the game's folder.
fn renderer_install_path_refusal(profile: &Value, path: &str) -> Option<String> {
    use std::path::Component;
    let target = Path::new(path);
    let plain = target.is_absolute()
        && !target
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir));
    if !plain {
        return Some("The install folder must be a full path.".to_string());
    }
    let folder = game_profiles::install_folder_name(profile);
    let leaf = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    if folder.is_empty() || !leaf.eq_ignore_ascii_case(&folder) {
        return Some(format!(
            "Pick the install location again. Peebify installs into a \"{folder}\" folder."
        ));
    }
    None
}

// Appends the game's own folder name to a picked folder unless it already ends with it.
fn with_game_folder(picked: &str, folder: &str) -> String {
    let trimmed = picked.trim_end_matches(['\\', '/']);
    if folder.is_empty() {
        return picked.to_string();
    }
    let leaf = trimmed.rsplit(['\\', '/']).next().unwrap_or("");
    if leaf.eq_ignore_ascii_case(folder) {
        return trimmed.to_string();
    }
    format!("{trimmed}\\{folder}")
}

// Finds the folder that really holds the game's exe for publishers that install one level down.
fn nested_install_dir(profile: &Value, base: &Path) -> Option<PathBuf> {
    if !manifest::publisher(profile).policy(base).nested {
        return None;
    }
    let exe_name = game_profiles::executable_name(profile);
    if base.join(exe_name).exists() {
        return Some(base.to_path_buf());
    }
    std::fs::read_dir(base)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|entry| entry.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|entry| entry.path())
        .find(|nested| nested.join(exe_name).exists())
}

struct PreparedStart<F: FnMut()>(F);

impl<F: FnMut()> Drop for PreparedStart<F> {
    // Abandons the manager's prepared start when the queued run ends without starting.
    fn drop(&mut self) {
        (self.0)();
    }
}

// Publishes a cancelled status and returns the reply for a download cancelled before it began.
fn cancelled_before_start(app: &App, game_id: &str) -> Value {
    log::info!("Download for {game_id} was cancelled before it started.");
    super::queue::publish(
        app,
        "download-progress",
        Phase::Cancelled,
        json!({
            "status": super::engine::status::CANCELLED,
            "gameId": game_id,
            "percentage": 0,
        }),
    );
    json!({
        "success": false,
        "cancelled": true,
        "gameId": game_id,
        "error": "Download aborted by user.",
    })
}

// Returns a refusal when a move, repair or clean-up would run beside the game's download or other job.
fn refuse_beside_download(app: &App, game_id: &str, op_type: &str) -> Option<Value> {
    if !matches!(op_type, "move" | "repair" | CLEANUP_KIND) {
        return None;
    }
    let pools = pools(app);
    let name = game_profiles::display_name(game_profiles::profile(game_id));
    if pools.queue.download_in_flight(game_id) {
        log::info!("Refusing {op_type} for {game_id} because its download is still in progress.");
        return Some(err_response(format!(
            "{name} has a download in progress. Let it finish or cancel it on the Downloads page, then try again."
        )));
    }
    if pools.queue.has_job_for(game_id) {
        log::info!(
            "Refusing {op_type} for {game_id} because another operation for it is running or queued."
        );
        return Some(err_response(format!(
            "{name} already has an operation in progress. Let it finish or cancel it on the Downloads page, then try again."
        )));
    }
    None
}

type QueuedRun = std::pin::Pin<Box<dyn std::future::Future<Output = Value> + Send + 'static>>;

// Queues the run and waits for its reply, or returns the refusal when it may not be queued.
async fn run_queued(
    app: &App,
    game_id: &str,
    op_type: &str,
    kind: &str,
    status_event: &str,
    run: QueuedRun,
) -> Value {
    match enqueue_or_refuse(app, game_id, op_type, kind, status_event, run) {
        Ok(rx) => rx
            .await
            .unwrap_or_else(|_| err_response("Queued operation was dropped.")),
        Err(reply) => reply,
    }
}

// Queues a game operation after the uninstall and busy checks, announcing Queued when it must wait.
fn enqueue_or_refuse(
    app: &App,
    game_id: &str,
    op_type: &str,
    kind: &str,
    status_event: &str,
    run: QueuedRun,
) -> Result<tokio::sync::oneshot::Receiver<Value>, Value> {
    if game_file_ops::is_uninstalling(game_id) {
        return Err(err_response(format!(
            "{} is being uninstalled. Try again when it finishes.",
            game_profiles::display_name(game_profiles::profile(game_id))
        )));
    }
    if let Some(refusal) = refuse_beside_download(app, game_id, op_type) {
        return Err(refusal);
    }
    let pools = pools(app);
    if op_type == "download" && pools.queue.has_download_for(game_id) {
        log::info!("A download for {game_id} is already running or queued, so the new request joins it.");
        return Err(super::queue::already_queued(game_id));
    }
    if pools.queue.is_busy() || pools.queue.has_pending(game_id, None) {
        super::queue::publish(
            app,
            status_event,
            Update::new(Phase::Queued).kind(kind),
            json!({
                "status": "Queued",
                "percentage": 0,
                "gameId": game_id,
                "kind": kind,
            }),
        );
    }
    Ok(pools.queue.enqueue(game_id, op_type, kind, run))
}

// ------------ Install Checks ------------
// Whether the game's folder is there before a repair or a clean-up starts, and why not.

// Returns the message for a game whose drive is not connected, or nothing when it is.
fn drive_offline_error(name: &str, game_path: &str) -> Option<String> {
    let root = crate::backend::system::fs_util::drive_root(game_path)?;
    if Path::new(&root).is_dir() {
        return None;
    }
    Some(format!(
        "The drive that holds {name} ({root}) is not connected. Reconnect it and try again."
    ))
}

// Tells why the game cannot be worked on, using the given text when no folder is set.
async fn install_blocker(profile: &'static Value, game_path: &str, empty: &str) -> Option<String> {
    if game_path.is_empty() {
        return Some(empty.to_string());
    }
    missing_install(profile, game_path).await
}

// Checks off the main thread whether the game's folder is missing and returns why.
async fn missing_install(profile: &'static Value, game_path: &str) -> Option<String> {
    let path = game_path.to_string();
    host::spawn_blocking(move || {
        missing_install_error(game_profiles::display_name(profile), &path)
    })
    .await
    .unwrap_or(None)
}

// Returns the message for a missing game folder, naming an unplugged drive when that is the cause.
fn missing_install_error(name: &str, game_path: &str) -> Option<String> {
    if Path::new(game_path).is_dir() {
        return None;
    }
    Some(drive_offline_error(name, game_path).unwrap_or_else(|| {
        format!(
            "The {name} folder {game_path} is missing. Reconnect the drive, use Locate existing install, or reinstall the game."
        )
    }))
}

// ------------ Tests ------------
// Where a renderer may install, missing installs, and measuring a game's storage.
#[cfg(test)]
mod tests {
    use crate::backend::system::fs_util::TempDir;
    use super::*;
    use super::download::unsupported_channel;
    use super::storage::{tally_media, MediaTally};

    #[test]
    fn only_the_live_channel_may_install() {
        assert!(unsupported_channel("default").is_none());
        assert!(unsupported_channel("predownload").is_some());
        assert!(unsupported_channel("").is_some());
    }

    #[test]
    fn renderer_install_paths_must_name_the_games_own_folder() {
        let profile = game_profiles::profile("wuwa");
        assert_eq!(
            renderer_install_path_refusal(profile, r"D:\Games\Wuthering Waves"),
            None
        );
        assert_eq!(
            renderer_install_path_refusal(profile, r"D:\Games\wuthering waves\"),
            None
        );
        for bad in [
            r"D:\Projects",
            r"C:\",
            r"C:\Users\me",
            r"Games\Wuthering Waves",
            r"D:\x\..\Wuthering Waves",
            r"D:\Games\Wuthering Waves\..",
        ] {
            assert!(
                renderer_install_path_refusal(profile, bad).is_some(),
                "{bad} was accepted"
            );
        }
        for dir in game_profiles::default_install_dirs(profile) {
            assert_eq!(renderer_install_path_refusal(profile, &dir.1.to_string_lossy()), None);
        }
    }

    #[test]
    fn a_missing_install_folder_is_named_before_any_work_starts() {
        let tmp = TempDir::new("present");
        let dir = tmp.path().to_path_buf();
        assert_eq!(missing_install_error("Wuthering Waves", &dir.to_string_lossy()), None);
        let gone = dir.join("Wuthering Waves");
        let message = missing_install_error("Wuthering Waves", &gone.to_string_lossy()).unwrap();
        assert!(message.starts_with("The Wuthering Waves folder "));
        assert!(message.contains("is missing"));
    }

    #[cfg(windows)]
    #[test]
    fn an_unplugged_drive_is_told_apart_from_a_missing_folder() {
        let Some(letter) = ('D'..='Z')
            .rev()
            .find(|l| !Path::new(&format!("{l}:\\")).exists())
        else {
            return;
        };
        let path = format!("{letter}:\\Games\\Wuthering Waves");
        let message = missing_install_error("Wuthering Waves", &path).unwrap();
        assert_eq!(
            message,
            format!("The drive that holds Wuthering Waves ({letter}:\\) is not connected. Reconnect it and try again.")
        );
        assert_eq!(drive_offline_error("Wuthering Waves", &path), Some(message));
    }

    #[test]
    fn media_tally_counts_every_file_but_skips_hidden_folders() {
        let tmp = TempDir::new("tally");
        let dir = tmp.path().to_path_buf();
        std::fs::write(dir.join("one.png"), [0u8; 10]).unwrap();
        std::fs::write(dir.join("two.mp4"), [0u8; 30]).unwrap();
        std::fs::create_dir_all(dir.join(".thumbs")).unwrap();
        std::fs::write(dir.join(".thumbs").join("shot.jpg"), [0u8; 100]).unwrap();
        std::fs::create_dir_all(dir.join("Session")).unwrap();
        std::fs::write(dir.join("Session").join("three.jpg"), [0u8; 5]).unwrap();

        let tally = tally_media(&dir);
        assert_eq!(tally, MediaTally { bytes: 45, screenshots: 2, clips: 1 });
    }
}
