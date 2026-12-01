// ------------ Game Install Commands ------------
// The commands behind a game's Install, Repair, Clean up, Move and Uninstall buttons, plus the disk space and default install folder lookups.
// Each one resolves the game profile, refuses if something else is already using the game, and hands the real work to the operation queue.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::backend::downloads::engine::{JobCore, JobKind};
use crate::backend::downloads::install::GameDownloadManager;
use crate::backend::downloads::manifest;
use crate::backend::downloads::queue::{OperationQueue, Phase, SavedJob, Update};
use crate::backend::downloads::repair::{GameRepairManager, CLEANUP_KIND};
use crate::backend::library::{file_ops, game_profiles, steam};
use crate::backend::system::fs_util::dialog::{pick_folder, Pick};
use crate::backend::system::fs_util::manifest_key;
use crate::backend::system::host::{self, App};
use crate::backend::{arg_str, err_response, named_known_profile, ok_response, ok_with, resolve_profile};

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
    restart: Option<Value>,
    run: QueuedRun,
) -> Value {
    match enqueue_or_refuse(app, game_id, op_type, kind, status_event, restart, run) {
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
    restart: Option<Value>,
    run: QueuedRun,
) -> Result<tokio::sync::oneshot::Receiver<Value>, Value> {
    if file_ops::is_uninstalling(game_id) {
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
        let paused = restart.as_ref().is_some_and(starts_paused);
        super::queue::publish(
            app,
            status_event,
            Update::new(Phase::Queued).kind(kind).paused(paused),
            json!({
                "status": "Queued",
                "percentage": 0,
                "gameId": game_id,
                "kind": kind,
            }),
        );
    }
    Ok(pools.queue.enqueue(game_id, op_type, kind, restart, run))
}

// Tells whether a job's arguments ask it to start paused, as a restored job the user had paused does.
fn starts_paused(args: &Value) -> bool {
    args.get("startPaused") == Some(&Value::Bool(true))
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

// ------------ Download Commands ------------
// Start, pause, resume, cancel and prioritize a game download or update.

const LIVE_VERSION: &str = "default";
const PREDOWNLOAD: &str = "predownload";
const DOWNLOAD_OPS: [&str; 2] = ["download", PREDOWNLOAD];
const REPAIR_OPS: [&str; 1] = ["repair"];

// Returns the refusal for any version channel other than the live one and the pre-download of the next.
fn unsupported_channel(version_type: &str) -> Option<String> {
    (version_type != LIVE_VERSION && version_type != PREDOWNLOAD).then(|| {
        format!(
            "The '{version_type}' version cannot be installed yet. Only the live version is supported, so nothing was written to the game folder."
        )
    })
}

// Returns the question to ask before an update that is too old to patch downloads most of the game, or nothing.
async fn whole_download_question(app: &App, profile_id: &str) -> Option<Value> {
    let checked = app.backend().game.check_for_updates(false, Some(profile_id), "start").await;
    let gap = checked.get("tooOldToPatch").filter(|gap| !gap.is_null())?;
    log::info!("{profile_id}: the update is too old to patch, so it waits for the user to confirm the whole download.");
    let mut asked = err_response("This version is too old to patch, so the whole game is downloaded again.");
    asked["code"] = json!("updateTooOld");
    asked["downloadBytes"] = gap["downloadBytes"].clone();
    Some(asked)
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
    let start_paused = starts_paused(&opts);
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

    if version_type == PREDOWNLOAD {
        return Ok(start_predownload(app, profile, start_paused).await);
    }

    if pools(app).queue.has_download_for(&profile_id) {
        log::info!("A download for {profile_id} is already running or queued, so the new request joins it.");
        return Ok(super::queue::already_queued(&profile_id));
    }
    if opts.get("confirmedFull").and_then(Value::as_bool) != Some(true) {
        if let Some(asked) = whole_download_question(app, &profile_id).await {
            return Ok(asked);
        }
    }
    if cancel_predownload(app, &profile_id) {
        log::info!("{profile_id}: its pre-download was stopped so the update can run; what it fetched is kept.");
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

    if !was_installed && file_ops::inside_launcher_payload(Path::new(&selected_path)) {
        log::warn!("Refusing to download {profile_id} into the launcher's own folder: {selected_path}");
        return Ok(err_response(file_ops::LAUNCHER_PAYLOAD));
    }

    let defer_if_busy = opts.get("deferIfBusy") == Some(&Value::Bool(true));
    if was_installed && !defer_if_busy {
        if let Some(refusal) = file_ops::refuse_if_running(app, profile).await {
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
            if start_paused {
                manager.gate.pause();
            }
            if defer_if_busy {
                if let Some(busy) = crate::backend::library::updates::busy_reason(&app, &game_id).await {
                    forget_pending_install(&app, &game_id);
                    if manager.start_cancelled() {
                        return cancelled_before_start(&app, &game_id);
                    }
                    super::queue::publish(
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
                    file_ops::running_refusal(&app, profile).await
                {
                    if !had_pending {
                        forget_pending_install(&app, &game_id);
                    }
                    if manager.start_cancelled() {
                        return cancelled_before_start(&app, &game_id);
                    }
                    super::queue::publish(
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
            let on_complete: super::install::CompletionHook = {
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
    let restart = json!({
        "gameId": profile_id,
        "versionType": version_type,
        "installPath": selected_path,
        "confirmedFull": opts.get("confirmedFull") == Some(&Value::Bool(true)),
        "deferIfBusy": defer_if_busy,
        "startPaused": start_paused,
    });
    let result = run_queued(app, &profile_id, "download", kind, "download-progress", Some(restart), run).await;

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

// Queues a pre-download of the next version into the installed game's staging folder and waits for it.
async fn start_predownload(app: &App, profile: &'static Value, start_paused: bool) -> Value {
    let profile_id = game_profiles::profile_id(profile).to_string();
    let pools = pools(app);
    if pools.queue.has_op_for(&profile_id, PREDOWNLOAD) {
        return super::queue::already_queued(&profile_id);
    }
    if pools.queue.has_download_for(&profile_id) {
        return err_response(format!("{} already has a download queued.", game_profiles::display_name(profile)));
    }
    let game_path = configured_game_path(app, &profile_id);
    let missing = "Install the game before pre-downloading its next version.";
    if let Some(blocker) = install_blocker(profile, &game_path, missing).await {
        return err_response(blocker);
    }
    let manager = pools.download_manager(app, profile);
    let dir = PathBuf::from(&game_path);
    let run = Box::pin({
        let manager = Arc::clone(&manager);
        async move {
            manager.prepare_start();
            let _prepared = PreparedStart(|| manager.abandon_start());
            if start_paused {
                manager.gate.pause();
            }
            manager.predownload_game(&dir).await
        }
    });
    let restart = json!({ "gameId": profile_id, "versionType": PREDOWNLOAD, "startPaused": start_paused });
    let result =
        run_queued(app, &profile_id, PREDOWNLOAD, PREDOWNLOAD, "download-progress", Some(restart), run).await;
    if result["success"] == Value::Bool(true) && result.get("alreadyQueued").is_none() {
        crate::backend::system::platform::notify_if_backgrounded(
            app,
            &format!("{} is pre-downloaded", game_profiles::display_name(profile)),
            "The next version is ready to install on its release day.",
        );
    }
    let check = app.backend().game.check_for_updates(false, Some(&profile_id), "predownload").await;
    if check["success"] == Value::Bool(true) {
        let _ = app.emit("update-available", check);
    }
    result
}

// Cancels the game's queued or running pre-download and tells whether there was one.
fn cancel_predownload(app: &App, profile_id: &str) -> bool {
    if cancel_queued(app, profile_id, PREDOWNLOAD, "download-progress", true) {
        return true;
    }
    let pools = pools(app);
    if !pools.queue.has_op_for(profile_id, PREDOWNLOAD) {
        return false;
    }
    if let Some(mgr) = pools.existing_download_manager(profile_id) {
        mgr.cancel_download();
    }
    true
}

// Resolves the game named by the first argument and returns its profile and id.
fn profile_arg(app: &App, args: &[Value]) -> Result<(&'static Value, &'static str), Value> {
    let profile = resolve_profile(app, arg_str(args, 0))?;
    Ok((profile, game_profiles::profile_id(profile)))
}

// Cancels the game's queued job of that kind and tells whether one was removed.
fn cancel_queued(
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
    super::queue::publish(app, event, Phase::Cancelled, payload);
    true
}

// Pauses the game's running download, doing nothing when there is none.
pub(in crate::backend) async fn pause_download(app: &App, args: &[Value]) -> Result<Value, String> {
    let (_, profile_id) = match profile_arg(app, args) {
        Ok(resolved) => resolved,
        Err(refusal) => return Ok(refusal),
    };
    if super::queue::pause_restoring(app, profile_id, &DOWNLOAD_OPS, true) {
        return Ok(ok_response());
    }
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
    if super::queue::pause_restoring(app, profile_id, &DOWNLOAD_OPS, false) {
        return Ok(ok_response());
    }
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
    if super::queue::cancel_restoring(app, profile_id, &DOWNLOAD_OPS, "download-progress") {
        return Ok(ok_response());
    }
    if cancel_predownload(app, profile_id) {
        return Ok(ok_response());
    }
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
        "download" | PREDOWNLOAD => {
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

// ------------ Repair, Clean-up, Move And Uninstall Commands ------------
// The commands behind a game's Repair, Clean up, Move and Uninstall buttons, the install folder picker and the
// leftover folder.

// ------------ Repair Commands ------------
// Full and quick repair, plus pause, resume and cancel for repairs and moves.

// Checks the game can be repaired and queues a full or quick repair, ignoring a duplicate request.
async fn handle_repair_request(app: &App, mode: &str, game_id: Option<&str>, start_paused: bool) -> Value {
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
    let restart = json!({ "gameId": profile_id, "mode": mode, "startPaused": start_paused });
    let run = Box::pin({
        let manager = Arc::clone(&manager);
        let app = app.clone();
        let profile_id = profile_id.clone();
        async move {
            manager.prepare_start();
            let _prepared = PreparedStart(|| manager.abandon_start());
            if start_paused {
                manager.gate.pause();
            }
            let game_path = configured_game_path(&app, &profile_id);
            if let Some(problem) = install_blocker(profile, &game_path, "Game path is not configured.").await {
                log::warn!("Repair of {profile_id} stopped before it began: {problem}");
                super::queue::publish(
                    &app,
                    "repair-progress",
                    Phase::Error,
                    json!({
                        "status": super::engine::status::ERROR,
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
    match enqueue_or_refuse(app, &profile_id, "repair", "repair", "repair-progress", Some(restart), run) {
        Ok(_) => ok_response(),
        Err(refusal) => {
            log::info!("Repair of {profile_id} was refused before it was queued.");
            refusal
        }
    }
}

// Starts a full repair of the game.
pub(in crate::backend) async fn start_repair(app: &App, args: &[Value]) -> Result<Value, String> {
    Ok(handle_repair_request(app, "full", arg_str(args, 0), false).await)
}

// Starts a quick repair of the game.
pub(in crate::backend) async fn start_quick_repair(app: &App, args: &[Value]) -> Result<Value, String> {
    Ok(handle_repair_request(app, "quick", arg_str(args, 0), false).await)
}

// Cancels the game's queued or running repair.
pub(in crate::backend) async fn cancel_repair(app: &App, args: &[Value]) -> Result<Value, String> {
    let (_, profile_id) = match profile_arg(app, args) {
        Ok(resolved) => resolved,
        Err(refusal) => return Ok(refusal),
    };
    if super::queue::cancel_restoring(app, profile_id, &REPAIR_OPS, "repair-progress") {
        return Ok(ok_response());
    }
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
    if !file_ops::cancel_running_move(profile_id) {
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
    if super::queue::pause_restoring(app, profile_id, &REPAIR_OPS, true) {
        return Ok(ok_response());
    }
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
    if super::queue::pause_restoring(app, profile_id, &REPAIR_OPS, false) {
        return Ok(ok_response());
    }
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
// Lists what a clean-up would remove first, then queues the clean-up of the files the user confirmed, and cancels it
// while it waits or runs.

// Returns the game a clean-up command names with its folder, or the refusal when it is unmanaged or not there.
async fn cleanup_target(app: &App, args: &[Value]) -> Result<(&'static Value, String), Value> {
    let profile = resolve_profile(app, arg_str(args, 0))?;
    let profile_id = game_profiles::profile_id(profile).to_string();
    if !game_profiles::is_managed(profile) {
        let name = game_profiles::display_name(profile);
        return Err(err_response(format!("{name} clean-up is not managed by Peebify Launcher yet.")));
    }
    let game_path = configured_game_path(app, &profile_id);
    if let Some(problem) = install_blocker(profile, &game_path, "Game path is not configured.").await {
        log::warn!("Refusing to clean up {profile_id}: {problem}");
        return Err(err_response(problem));
    }
    Ok((profile, game_path))
}

// Lists the files a clean-up of the game's folder would remove, with their sizes, removing nothing.
pub(in crate::backend) async fn preview_cleanup(app: &App, args: &[Value]) -> Result<Value, String> {
    let (profile, game_path) = match cleanup_target(app, args).await {
        Ok(target) => target,
        Err(refusal) => return Ok(refusal),
    };
    let job = JobCore::new(app.clone(), JobKind::Cleanup, profile);
    Ok(super::repair::preview_clean_up(&job, Path::new(&game_path)).await)
}

// Queues a clean-up of the game's folder after checking the install, limited to the confirmed files if listed.
pub(in crate::backend) async fn clean_game_files(app: &App, args: &[Value]) -> Result<Value, String> {
    let (profile, _) = match cleanup_target(app, args).await {
        Ok(target) => target,
        Err(refusal) => return Ok(refusal),
    };
    let profile_id = game_profiles::profile_id(profile).to_string();
    let confirmed: Option<HashSet<String>> = args
        .get(1)
        .and_then(Value::as_array)
        .map(|paths| paths.iter().filter_map(Value::as_str).map(manifest_key).collect());

    let app_for_job = app.clone();
    let id = profile_id.clone();
    let run = Box::pin(async move {
        let game_path = configured_game_path(&app_for_job, &id);
        if let Some(problem) = install_blocker(profile, &game_path, "Game path is not configured.").await {
            log::warn!("Clean-up of {id} stopped before it began: {problem}");
            super::queue::publish(
                &app_for_job,
                "download-progress",
                Update::new(Phase::Error).kind(CLEANUP_KIND),
                json!({ "status": super::engine::status::ERROR, "gameId": id, "error": problem }),
            );
            return err_response(problem);
        }
        let job = JobCore::new(app_for_job.clone(), JobKind::Cleanup, profile);
        job.prepare_start();
        let pools = pools(&app_for_job);
        pools.cleanups.lock().insert(id.clone(), Arc::clone(&job));
        let reply = super::repair::clean_up(&job, Path::new(&game_path), confirmed).await;
        pools.cleanups.lock().remove(&id);
        reply
    });
    Ok(run_queued(app, &profile_id, CLEANUP_KIND, CLEANUP_KIND, "download-progress", None, run).await)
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
    if let Some(refusal) = file_ops::refuse_if_running(app, profile).await {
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

    let new_path = match file_ops::pick_move_destination(profile, &old_path).await? {
        Ok(path) => path,
        Err(early_response) => return Ok(early_response),
    };

    let app_for_job = app.clone();
    let run = Box::pin(async move {
        file_ops::run_move(&app_for_job, profile, PathBuf::from(old_path), new_path).await
    });
    Ok(run_queued(app, &profile_id, "move", "move", "move-progress", None, run).await)
}

// Uninstalls the named game.
pub(in crate::backend) async fn uninstall_game(app: &App, args: &[Value]) -> Result<Value, String> {
    let target = arg_str(args, 0).map(str::to_string);
    Ok(file_ops::uninstall_game(app, target.as_deref()).await)
}

// Opens the folder an uninstall left behind for the named game.
pub(in crate::backend) async fn open_leftover_folder(args: &[Value]) -> Result<Value, String> {
    Ok(file_ops::open_leftover_folder(arg_str(args, 0)).await)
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

// ------------ Restoring The Saved Queue ------------
// After a restart the jobs saved before the exit are queued again in their old order through the usual commands, so
// every start-up rule still applies. A job that no longer applies is dropped and logged.

const RESTORE_POLL: std::time::Duration = std::time::Duration::from_millis(50);

#[derive(Default)]
struct RestoreFacts {
    known: bool,
    managed: bool,
    pending_path: Option<String>,
    game_dir: Option<String>,
    update_incomplete: bool,
    check: Option<Value>,
}

// Tells whether an update check still offers a pre-download that has not finished.
fn pre_download_open(check: &Value) -> bool {
    let offer = &check["predownload"];
    offer["version"].is_string() && offer["done"] != Value::Bool(true)
}

// Tells why a saved job should not be queued again, or nothing when it still applies.
fn restore_refusal(job: &SavedJob, facts: &RestoreFacts) -> Option<&'static str> {
    if !facts.known {
        return Some("the game is no longer known");
    }
    if !facts.managed {
        return Some("Peebify does not manage this game's files");
    }
    let check = facts.check.as_ref();
    let up_to_date = check.is_some_and(|c| c["updateAvailable"] == Value::Bool(false)) && !facts.update_incomplete;
    let offer_gone = check.is_some_and(|c| !pre_download_open(c));
    let no_mode = !matches!(job.args["mode"].as_str(), Some("full" | "quick"));
    let no_folder = facts.game_dir.is_none();
    match (job.op_type.as_str(), job.kind.as_str()) {
        ("download", _) if facts.pending_path.is_none() => Some("its download already finished or was cancelled"),
        ("download", "update") | (PREDOWNLOAD | "repair", _) if no_folder => Some("the game folder is gone"),
        ("download", "update") if up_to_date => Some("the game is already up to date"),
        ("download", "install" | "update") => None,
        (PREDOWNLOAD, _) if offer_gone => Some("no pre-download is open for it any more"),
        (PREDOWNLOAD, _) => None,
        ("repair", _) if no_mode => Some("the saved repair has no mode"),
        ("repair", _) => None,
        _ => Some("this kind of job is not restored"),
    }
}

// Builds the arguments a saved job is queued again with, carrying its pause and the folder the config names now.
fn restore_args(job: &SavedJob, facts: &RestoreFacts) -> Value {
    let mut args = job.args.clone();
    args["gameId"] = json!(job.game_id);
    args["startPaused"] = json!(job.paused);
    if job.op_type == "download" {
        let folder = if job.kind == "update" { &facts.game_dir } else { &facts.pending_path };
        args["versionType"] = json!(LIVE_VERSION);
        args["installPath"] = json!(folder);
        if job.kind == "install" {
            args["confirmedFull"] = json!(true);
        }
    }
    args
}

// Gathers what decides whether a saved job still applies, asking the game's server only for updates and pre-downloads.
async fn restore_facts(app: &App, job: &SavedJob) -> RestoreFacts {
    if !game_profiles::is_known_game_id(&job.game_id) {
        return RestoreFacts::default();
    }
    let config = app.backend().config.clone();
    let pending_path = config
        .get(&format!("{}.path", pending_install_key(&job.game_id)))
        .as_str()
        .filter(|p| !p.is_empty())
        .map(str::to_string);
    let game_path = configured_game_path(app, &job.game_id);
    let probe = game_path.clone();
    let present = !game_path.is_empty()
        && host::spawn_blocking(move || Path::new(&probe).is_dir()).await.unwrap_or(false);
    let game_dir = present.then_some(game_path);
    let asks = (job.op_type == PREDOWNLOAD || job.kind == "update") && game_dir.is_some();
    let check = if asks {
        let checked = app.backend().game.check_for_updates(false, Some(&job.game_id), "restore").await;
        (checked["success"] == Value::Bool(true)).then_some(checked)
    } else {
        None
    };
    RestoreFacts {
        known: true,
        managed: game_profiles::is_managed(game_profiles::profile(&job.game_id)),
        pending_path,
        game_dir,
        update_incomplete: config.get(&update_incomplete_key(&job.game_id)) == Value::Bool(true),
        check,
    }
}

// Queues one saved job through its usual command and returns the command's reply.
async fn start_restored(app: App, job: SavedJob, args: Value) -> Value {
    if job.op_type == "repair" {
        let mode = args["mode"].as_str().unwrap_or("full");
        return handle_repair_request(&app, mode, Some(&job.game_id), job.paused).await;
    }
    start_download(&app, &[args]).await.unwrap_or_else(err_response)
}

// Waits until the restored job is in the queue or its command gave up, returning why it was not queued.
async fn until_queued(app: &App, job: &SavedJob, mut task: tokio::task::JoinHandle<Value>) -> Result<(), String> {
    let queue = Arc::clone(&pools(app).queue);
    loop {
        if queue.has_op_for(&job.game_id, &job.op_type) {
            return Ok(());
        }
        if task.is_finished() {
            let reply = (&mut task).await.unwrap_or(Value::Null);
            if reply["success"] == Value::Bool(true) || queue.has_op_for(&job.game_id, &job.op_type) {
                return Ok(());
            }
            let error = reply["error"].as_str().filter(|e| !e.is_empty()).unwrap_or("its command refused it");
            return Err(error.trim_end_matches('.').to_string());
        }
        tokio::time::sleep(RESTORE_POLL).await;
    }
}

// Cancels a restored job the user cancelled while it was being queued again.
async fn cancel_restored(app: &App, job: &SavedJob) {
    let args = [json!(job.game_id)];
    let cancelled = match job.op_type.as_str() {
        "repair" => cancel_repair(app, &args).await,
        _ => cancel_download(app, &args).await,
    };
    if let Err(e) = cancelled {
        log::warn!("Could not cancel the restored {} for {}: {e}", job.kind, job.game_id);
    }
}

// Queues the jobs saved before the last exit again in their old order, dropping those that no longer apply.
pub(crate) async fn restore_saved_queue(app: &App) {
    let mut restored = 0;
    while let Some(next) = super::queue::next_restoring() {
        let facts = restore_facts(app, &next).await;
        if let Some(reason) = restore_refusal(&next, &facts) {
            super::queue::drop_restored(app, &next, reason);
            continue;
        }
        let Some(job) = super::queue::restoring_job(&next.game_id, &next.op_type) else {
            continue;
        };
        log::info!(
            "Restoring the saved {} for {}{}.",
            job.kind,
            job.game_id,
            if job.paused { ", paused as it was left" } else { "" }
        );
        let task = host::spawn(start_restored(app.clone(), job.clone(), restore_args(&job, &facts)));
        match until_queued(app, &job, task).await {
            Ok(()) if super::queue::finish_restoring(&job.game_id, &job.op_type) => restored += 1,
            Ok(()) => cancel_restored(app, &job).await,
            Err(reason) => super::queue::drop_restored(app, &job, &reason),
        }
    }
    if restored > 0 {
        log::info!("Restored {restored} saved download job(s) in their old order.");
    }
}

// ------------ Game Storage And Disk Space ------------
// What a game's folder holds (game files, screenshots, clips), the free space on its drive, and the default install
// folder with the installs found there.

// ------------ Game Storage ------------
// Measures how much disk a game uses, for the Storage section on the Games settings tab: the install folder, the
// game's mods folder and the screenshots and clips Peebify saved for it, plus free space on the drive.
const IMAGE_EXT: &[&str] = &["png", "jpg", "jpeg", "webp", "bmp", "jxr"];
const VIDEO_EXT: &[&str] = &["mp4", "webm", "mkv", "mov", "m4v"];

#[derive(Default, Debug, PartialEq, Eq)]
struct MediaTally {
    bytes: u64,
    screenshots: u64,
    clips: u64,
}

// Measures the game's install, mods, shaders and saved media, plus the drive's free space.
pub(in crate::backend) async fn get_game_storage(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(game_id) = arg_str(args, 0).filter(|id| game_profiles::is_known_game_id(id)) else {
        return Ok(err_response("Unknown game."));
    };
    let game_id = game_id.to_string();
    let profile = match named_known_profile(Some(&game_id)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let game_path = configured_game_path(app, game_profiles::profile_id(profile));
    let mods = crate::backend::mods::files::storage_dir(app, &game_id);
    let capture_root = crate::backend::overlay::capture_dir(app);
    let media_dir = capture_root.join(crate::backend::overlay::capture::game_folder(&game_id));
    let shader_dir =
        game_profiles::shader_profile(profile).map(|_| crate::backend::shaders::status::game_dir(app, &game_id));
    let (handle, gpu) = (app.clone(), app.backend().shaders.gpu());

    let measured = host::spawn_blocking(move || {
        let game_dir = PathBuf::from(&game_path);
        let has_game = !game_path.is_empty() && game_dir.is_dir();
        let size = |dir: &Path| crate::backend::system::fs_util::directory_size(dir);
        let mut game_bytes = if has_game { size(&game_dir) } else { 0 };

        let mods = mods.map(|(dir, installed, enabled)| {
            let bytes = if dir.is_dir() { size(&dir) } else { 0 };
            if has_game && dir.starts_with(&game_dir) {
                game_bytes = game_bytes.saturating_sub(bytes);
            }
            json!({ "bytes": bytes, "installed": installed, "enabled": enabled })
        });

        let media = if media_dir.is_dir() {
            tally_media(&media_dir)
        } else {
            MediaTally::default()
        };

        let shaders = shader_dir.map(|dir| {
            let on_disk = dir.is_dir();
            let bytes = if on_disk { size(&dir) } else { 0 };
            let state = crate::backend::shaders::status::load_state(&dir);
            let windows = gpu
                .as_ref()
                .and_then(|gpu| crate::backend::shaders::d3dscache::launched_bytes(&handle, &game_id, &state, gpu));
            let driver = gpu.as_ref().filter(|_| windows.is_some());
            let driver = driver.and_then(|gpu| crate::backend::shaders::cache::on_disk(gpu.vendor, &state.cache_keys));
            let cache = driver.or(state.cache_bytes).unwrap_or(0) + windows.unwrap_or(0);
            json!({ "bytes": bytes, "cacheBytes": cache, "windowsBytes": windows.unwrap_or(0) })
        });

        let unknown = has_game.then(|| super::validator::Record::load(&game_dir).unknown()).flatten();
        let probe = if has_game { game_dir.clone() } else { capture_root };
        let disk = crate::backend::system::fs_util::disk_space_for(&probe);
        let drive = crate::backend::system::fs_util::drive_root(&probe.to_string_lossy()).unwrap_or_default();

        json!({
            "gamePath": if has_game { game_path } else { String::new() },
            "gameBytes": game_bytes,
            "mods": mods,
            "shaders": shaders,
            "media": {
                "bytes": media.bytes,
                "screenshots": media.screenshots,
                "clips": media.clips,
            },
            "unknownFiles": unknown.map(|unknown| unknown.files),
            "unknownBytes": unknown.map(|unknown| unknown.bytes),
            "drive": drive.trim_end_matches('\\'),
            "free": disk.map(|(free, _)| free),
            "total": disk.map(|(_, total)| total),
        })
    })
    .await
    .map_err(|e| e.to_string())?;

    Ok(ok_with(measured))
}

// Adds up the bytes, screenshots and clips in a media folder, skipping hidden folders.
fn tally_media(dir: &Path) -> MediaTally {
    let mut tally = MediaTally::default();
    crate::backend::system::fs_util::walk_files(dir, &AtomicBool::new(false), |path, len| {
        let hidden = path
            .strip_prefix(dir)
            .is_ok_and(|rel| rel.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')));
        if hidden {
            return;
        }
        tally.bytes = tally.bytes.saturating_add(len);
        match media_kind(path) {
            Some(MediaKind::Image) => tally.screenshots += 1,
            Some(MediaKind::Video) => tally.clips += 1,
            None => {}
        }
    });
    tally
}

#[derive(Debug, PartialEq, Eq)]
enum MediaKind {
    Image,
    Video,
}

// Tells whether a file is an image or a video by its extension.
fn media_kind(path: &Path) -> Option<MediaKind> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if IMAGE_EXT.contains(&ext.as_str()) {
        Some(MediaKind::Image)
    } else if VIDEO_EXT.contains(&ext.as_str()) {
        Some(MediaKind::Video)
    } else {
        None
    }
}

// ------------ Disk Space And Default Folders ------------
// The free space and default install folder commands, and the startup scan that adopts a game it finds already sitting in one of the default folders.

// Returns free and total space for the drive holding the given path, falling back to user data.
pub(in crate::backend) async fn get_disk_space(app: &App, args: &[Value]) -> Result<Value, String> {
    let target = arg_str(args, 0).unwrap_or("");
    let probe = crate::backend::system::fs_util::existing_probe_dir(Path::new(target))
        .or_else(|| crate::backend::system::fs_util::existing_probe_dir(&app.backend().user_data))
        .or_else(|| std::env::var("USERPROFILE").ok());
    let Some(probe) = probe else {
        return Ok(err_response("Could not resolve a probe path."));
    };

    match crate::backend::system::fs_util::disk_free_total(&probe) {
        Ok((free, total)) => Ok(ok_with(
            json!({ "free": free, "total": total, "path": probe }),
        )),
        Err(e) => {
            log::error!("Failed to read disk space: {e}");
            Ok(err_response(e))
        }
    }
}

// Tells whether the config records an unfinished install with a path for the game.
fn has_pending_install(config: &crate::backend::system::config::LauncherConfig, profile_id: &str) -> bool {
    config
        .get(&pending_install_key(profile_id))
        .get("path")
        .and_then(Value::as_str)
        .is_some_and(|p| !p.is_empty())
}

// Adds games found in the default install folders to the library and returns their ids.
pub(crate) async fn adopt_default_location_installs(app: &App) -> Vec<String> {
    file_ops::recover_interrupted_moves(app).await;
    let config = app.backend().config.clone();
    let mut adopted = Vec::new();

    for id in game_profiles::GAME_IDS {
        let configured = config.get(&format!("games.{id}.gamePath"));
        if !configured.as_str().unwrap_or("").is_empty() {
            continue;
        }
        if has_pending_install(&config, id) {
            log::debug!("Startup scan: {id} has an unfinished install, so it is not adopted.");
            continue;
        }
        let profile = game_profiles::profile(id);
        let found = host::spawn_blocking(move || game_profiles::install_in_default_dirs(profile))
            .await
            .unwrap_or(None);
        let Some(path) = found else {
            continue;
        };
        log::info!(
            "Startup scan: {} is already installed at {path}, adding it to the library.",
            game_profiles::display_name(profile)
        );
        crate::backend::system::config::set_config_value(app, &format!("games.{id}.gamePath"), json!(path));
        game_profiles::resolve_audio_language(app, profile, Path::new(&path), None).await;
        adopted.push(id.to_string());
    }

    if adopted.is_empty() {
        log::debug!("Startup scan: no unregistered games in Peebify's default install folders.");
    }
    adopted
}

// Reports whether the game's folder is missing, too deep or not writable, with the message to show.
pub(in crate::backend) async fn get_install_path_health(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let (profile, profile_id) = match profile_arg(app, args) {
        Ok(resolved) => resolved,
        Err(refusal) => return Ok(refusal),
    };
    let game_path = configured_game_path(app, profile_id);

    let too_deep = (!game_path.is_empty())
        .then(|| game_profiles::path_budget_error(Path::new(&game_path), profile))
        .flatten();
    let (not_writable, missing) = if game_path.is_empty() {
        (false, None)
    } else {
        let path = game_path.clone();
        host::spawn_blocking(move || {
            let not_writable = crate::backend::system::fs_util::dir_denies_writes(Path::new(&path));
            let missing = missing_install_error(game_profiles::display_name(profile), &path);
            (not_writable, missing)
        })
        .await
        .unwrap_or((false, None))
    };
    let message = missing.clone().or_else(|| too_deep.clone()).or_else(|| {
        not_writable.then(|| crate::backend::system::fs_util::not_writable_message(Path::new(&game_path)))
    });

    Ok(ok_with(json!({
        "gameId": profile_id,
        "path": game_path,
        "tooDeep": too_deep.is_some(),
        "notWritable": not_writable,
        "missing": missing.is_some(),
        "message": message,
    })))
}

// Returns the first writable default install folder for the game, or why none could be used.
pub(in crate::backend) async fn get_default_install_path(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let opts = args.first().cloned().unwrap_or(Value::Null);
    let profile = match resolve_profile(app, opts.get("gameId").and_then(|v| v.as_str())) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };

    let attempts = game_profiles::default_install_dirs(profile);
    let mut last_error: Option<String> = None;
    for (_, dir) in &attempts {
        match crate::backend::system::fs_util::preview_writable(dir) {
            Ok(()) => {
                return Ok(ok_with(json!({
                    "path": dir.to_string_lossy(),
                    "maxRootLength": game_profiles::max_install_root_len(profile),
                    "folderName": game_profiles::install_folder_name(profile),
                })));
            }
            Err(e) => {
                log::warn!(
                    "Default install path candidate {} unwritable: {e}",
                    dir.display()
                );
                last_error = Some(e);
            }
        }
    }

    let message = match &last_error {
        Some(e) if e.to_lowercase().contains("denied") || e.to_lowercase().contains("access") => {
            "Could not create the default install folder. Pick a folder you have write access to."
                .to_string()
        }
        Some(e) => e.clone(),
        None => "Could not resolve a writable default install path.".to_string(),
    };
    Ok(err_response(message))
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::system::fs_util::TempDir;

    use super::{tally_media, unsupported_channel, MediaTally, *};

    // ------------ Game Install Commands Tests ------------
    // Where a renderer may install, missing installs, and measuring a game's storage.

    #[test]
    fn only_the_live_version_and_the_next_ones_pre_download_may_be_fetched() {
        assert!(unsupported_channel("default").is_none());
        assert!(unsupported_channel("predownload").is_none());
        assert!(unsupported_channel("beta").is_some());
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

    // ------------ Restored Queue Tests ------------
    // Which saved jobs are queued again after a restart, and with what arguments.

    fn facts() -> RestoreFacts {
        RestoreFacts {
            known: true,
            managed: true,
            pending_path: Some(r"D:\Games\PGR".to_string()),
            game_dir: Some(r"D:\Games\PGR".to_string()),
            update_incomplete: false,
            check: None,
        }
    }

    fn saved(op_type: &str, kind: &str, args: Value) -> SavedJob {
        SavedJob {
            game_id: "pgr".to_string(),
            op_type: op_type.to_string(),
            kind: kind.to_string(),
            paused: false,
            args,
        }
    }

    #[test]
    fn saved_jobs_that_still_apply_are_queued_again() {
        let f = facts();
        assert_eq!(restore_refusal(&saved("download", "install", json!({})), &f), None);
        assert_eq!(restore_refusal(&saved("download", "update", json!({})), &f), None);
        assert_eq!(restore_refusal(&saved(PREDOWNLOAD, PREDOWNLOAD, json!({})), &f), None);
        assert_eq!(restore_refusal(&saved("repair", "repair", json!({ "mode": "quick" })), &f), None);
        let offline = RestoreFacts { check: None, ..facts() };
        assert_eq!(restore_refusal(&saved("download", "update", json!({})), &offline), None, "no answer keeps it");
        let open = RestoreFacts { check: Some(json!({ "predownload": { "version": "2.1" } })), ..facts() };
        assert_eq!(restore_refusal(&saved(PREDOWNLOAD, PREDOWNLOAD, json!({})), &open), None);
    }

    #[test]
    fn saved_jobs_that_no_longer_apply_are_dropped() {
        let install = saved("download", "install", json!({}));
        let update = saved("download", "update", json!({}));
        let unknown = RestoreFacts::default();
        assert!(restore_refusal(&install, &unknown).is_some());
        let finished = RestoreFacts { pending_path: None, ..facts() };
        assert!(restore_refusal(&install, &finished).is_some());
        assert!(restore_refusal(&update, &finished).is_some());
        let gone = RestoreFacts { game_dir: None, ..facts() };
        assert_eq!(restore_refusal(&install, &gone), None, "a fresh install has no game folder yet");
        assert!(restore_refusal(&update, &gone).is_some());
        assert!(restore_refusal(&saved("repair", "repair", json!({ "mode": "full" })), &gone).is_some());
        let current = RestoreFacts { check: Some(json!({ "updateAvailable": false })), ..facts() };
        assert_eq!(restore_refusal(&update, &current), Some("the game is already up to date"));
        let half_done = RestoreFacts { update_incomplete: true, ..current };
        assert_eq!(restore_refusal(&update, &half_done), None, "an unfinished update still runs");
        let released = RestoreFacts { check: Some(json!({ "updateAvailable": true, "predownload": null })), ..facts() };
        assert!(restore_refusal(&saved(PREDOWNLOAD, PREDOWNLOAD, json!({})), &released).is_some());
        let done = json!({ "predownload": { "version": "2.1", "done": true } });
        let fetched = RestoreFacts { check: Some(done), ..facts() };
        assert!(restore_refusal(&saved(PREDOWNLOAD, PREDOWNLOAD, json!({})), &fetched).is_some());
        assert!(restore_refusal(&saved("repair", "repair", json!({})), &facts()).is_some());
        assert!(restore_refusal(&saved("move", "move", json!({})), &facts()).is_some());
    }

    #[test]
    fn a_restored_job_carries_its_pause_and_the_folder_known_now() {
        let mut install = saved("download", "install", json!({ "installPath": r"C:\Old\PGR", "deferIfBusy": false }));
        install.paused = true;
        let f = RestoreFacts { pending_path: Some(r"E:\Moved\PGR".to_string()), ..facts() };
        let args = restore_args(&install, &f);
        assert_eq!(args["gameId"], json!("pgr"));
        assert_eq!(args["installPath"], json!(r"E:\Moved\PGR"));
        assert_eq!(args["versionType"], json!("default"));
        assert!(starts_paused(&args));
        assert_eq!(args["confirmedFull"], json!(true));
        let update = saved("download", "update", json!({ "confirmedFull": false }));
        let args = restore_args(&update, &f);
        assert_eq!(args["installPath"], json!(r"D:\Games\PGR"));
        assert_eq!(args["confirmedFull"], json!(false), "a whole download is still asked about");
        assert!(!starts_paused(&args));
        let repair = restore_args(&saved("repair", "repair", json!({ "mode": "quick" })), &f);
        assert_eq!(repair["mode"], json!("quick"));
        assert!(repair.get("installPath").is_none());
    }
}
