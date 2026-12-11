// ------------ Update Checks ------------
// Asks each game's server for its latest version and compares it with what is installed, caching answers briefly so the UI does not hammer the servers.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::backend::downloads::manifest;
use crate::backend::library::game_profiles;
use crate::backend::library::launch::{
    flight_lock, local_game_version_for, local_version_label, reuse_cached_check, GameManager, UPDATE_CACHE_TIMEOUT,
};
use crate::backend::library::playtime::local_day_key;
use crate::backend::system::host::{self, App};
use crate::backend::system::{fs_util, http, process};
use crate::backend::{err_response, ok_with};
use crate::backend::system::platform::{notify, open_link, Toast};
use crate::views::text::{t, tv, Arg};

impl GameManager {
    // Compares a game's installed version with its server's latest, answering from a fresh cache when allowed.
    pub async fn check_for_updates(
        &self,
        force_check: bool,
        target_game_id: Option<&str>,
        reason: &str,
    ) -> Value {
        let game_id = self.resolve_game_id(target_game_id);
        let profile = game_profiles::profile(&game_id);
        let profile_id = game_profiles::profile_id(profile).to_string();

        if !game_profiles::is_managed(profile) {
            return ok_with(json!({
                "gameId": profile_id,
                "updateAvailable": false,
                "currentVersion": null,
                "latestVersion": null,
            }));
        }

        if !force_check {
            if let Some((cached, at)) = self.cached_update_entry(&profile_id) {
                log::debug!(
                    "Using cached update check result for {profile_id} ({reason}, {}s old)",
                    at.elapsed().as_secs()
                );
                return ok_with(cached);
            }
        }

        if !http::is_online_cached() {
            log::info!("No internet connection, skipping game update check ({profile_id}, {reason}).");
            return err_response("No internet connection.");
        }

        let requested_at = Instant::now();
        let flight = self.update_lock(&profile_id);
        let _flight = flight.lock().await;
        if let Some((cached, at)) = self.cached_update_entry(&profile_id) {
            if reuse_cached_check(force_check, at, requested_at) {
                log::debug!(
                    "Reusing the update check for {profile_id} that finished while this one waited ({reason})"
                );
                return ok_with(cached);
            }
        }

        let started = Instant::now();
        let game_path = self.config().get(&format!("games.{profile_id}.gamePath"));
        let path = game_path.as_str().unwrap_or("").to_string();
        let local_version =
            host::spawn_blocking(move || local_game_version_for(profile, &path)).await.ok().flatten();
        let local_label = local_version_label(
            local_version.as_deref(),
            game_path.as_str().is_some_and(|p| !p.is_empty()),
        );
        let feed = game_profiles::install_mode(profile).unwrap_or("game config");
        log::debug!("Checking for updates ({profile_id}, {reason}). Local version: {local_label}");

        let publisher = manifest::publisher(profile);
        let game_config = match publisher.latest(profile, force_check).await {
            Ok(config) => config,
            Err(e) => {
                log::warn!("Game update check failed ({game_id}, {reason}, via {feed}): {e}");
                crate::backend::system::remote_config::endpoints_wanted();
                return err_response(e);
            }
        };

        let raw_remote = publisher.latest_version(&game_config);
        let Some(remote_version) = raw_remote.as_deref() else {
            let msg = "No default game configuration found in remote.";
            log::error!("Game update check failed ({game_id}, {reason}, via {feed}): {msg}");
            return err_response(msg);
        };
        note_early_keys(&profile_id, remote_version, &game_config);

        let update_available = local_version
            .as_deref()
            .map(|local| fs_util::is_version_newer(remote_version, local))
            .unwrap_or(false)
            || (local_version.is_some() && publisher.update_pending(&game_config, Path::new(game_path.as_str().unwrap_or(""))));

        let dir = Path::new(game_path.as_str().unwrap_or(""));
        let (predownload, too_old) = match (&local_version, update_available) {
            (Some(_), false) => {
                (crate::backend::downloads::engine::offer(&self.app, profile, dir, remote_version).await, Value::Null)
            }
            (Some(_), true) => (Value::Null, crate::backend::downloads::engine::patch_gap(&self.app, profile, dir).await),
            _ => (Value::Null, Value::Null),
        };
        let result = json!({
            "gameId": profile_id,
            "updateAvailable": update_available,
            "currentVersion": local_version,
            "latestVersion": remote_version,
            "predownload": predownload,
            "tooOldToPatch": too_old,
        });
        self.update_cache
            .lock()
            .insert(profile_id.clone(), (result.clone(), Instant::now()));

        log::info!(
            "Update check ({profile_id}, {reason}): local {local_label}, remote {remote_version} via {feed}, update available: {update_available}, {} ms",
            started.elapsed().as_millis()
        );
        ok_with(result)
    }

    // Returns the game's cached update check and when it ran, or nothing once it is too old.
    fn cached_update_entry(&self, game_id: &str) -> Option<(Value, Instant)> {
        let cache = self.update_cache.lock();
        let (result, at) = cache.get(game_id)?;
        (at.elapsed() < UPDATE_CACHE_TIMEOUT).then(|| (result.clone(), *at))
    }

    // Returns the lock that lets only one update check per game run at a time.
    fn update_lock(&self, game_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        flight_lock(&self.update_locks, game_id)
    }

    // Forgets the game's cached update check so the next one asks the server.
    pub fn clear_update_cache(&self, game_id: &str) {
        self.update_cache.lock().remove(game_id);
    }
}

// ------------ Early Feed Keys ------------
// Only some publishers are known to offer pre-downloads. Any feed key that sounds like one is logged once per game
// and version, so a real capture can show where another publisher announces it.

const EARLY_WORDS: [&str; 5] = ["predownload", "pre_download", "preload", "advance", "reserve"];
const EARLY_DEPTH: usize = 6;
const EARLY_MAX: usize = 12;

static EARLY_NOTED: Mutex<Vec<String>> = Mutex::new(Vec::new());

// Tells whether a feed key sounds like a pre-download, preload, advance or reservation window.
fn looks_early(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    EARLY_WORDS.iter().any(|word| key.contains(word))
}

// Collects the paths of feed keys that sound early and hold something, down to a few levels.
fn early_keys(value: &Value, path: &str, depth: usize, found: &mut Vec<String>) {
    if depth > EARLY_DEPTH || found.len() >= EARLY_MAX {
        return;
    }
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                let at = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
                let empty = matches!(inner, Value::Null | Value::Bool(false)) || inner.as_str() == Some("");
                if looks_early(key) && !empty && found.len() < EARLY_MAX {
                    found.push(at.clone());
                }
                early_keys(inner, &at, depth + 1, found);
            }
        }
        Value::Array(items) => {
            for (index, inner) in items.iter().enumerate().take(EARLY_MAX) {
                early_keys(inner, &format!("{path}[{index}]"), depth + 1, found);
            }
        }
        _ => {}
    }
}

// Logs once per game and version the feed keys that sound like an early download window.
fn note_early_keys(game_id: &str, version: &str, feed: &Value) {
    let mut found = Vec::new();
    early_keys(feed, "", 0, &mut found);
    if found.is_empty() {
        return;
    }
    let seen = format!("{game_id}@{version}");
    let mut noted = EARLY_NOTED.lock();
    if noted.contains(&seen) {
        return;
    }
    noted.push(seen);
    log::info!("{game_id}: the feed for {version} names {}, which may announce a pre-download.", found.join(", "));
}

// ------------ Game Auto Updater ------------
// Checks each game daily or weekly, and hourly while a finished pre-download waits, which also counts as consent.
// Checks run while games play; an update waits for its game, staged meanwhile; nothing starts on a metered connection.

const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);
const STARTUP_DELAY: std::time::Duration = std::time::Duration::from_secs(20);
const POST_CLOSE_DELAY: std::time::Duration = std::time::Duration::from_secs(5);
const PROCESS_WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

const BUSY_RUNNING: &str = "running";
const BUSY_LAUNCHING: &str = "launching";
const BUSY_EXTERNAL: &str = "external";
const BUSY_OTHER_SESSION: &str = "session";
const PREDOWNLOAD: &str = "predownload";
const STAGED: &str = "staged";

// Returns why a game cannot update now: running, launching, open outside Peebify or another session.
pub(in crate::backend) async fn busy_reason(app: &App, game_id: &str) -> Option<&'static str> {
    let game = app.backend().game.clone();
    if game.is_game_running_id(game_id) {
        return Some(BUSY_RUNNING);
    }
    if game.is_game_active_id(game_id) {
        return Some(BUSY_LAUNCHING);
    }
    if app.backend().shaders.exe_running_now(game_id) {
        return Some(BUSY_EXTERNAL);
    }
    if game.is_any_game_active() {
        return Some(BUSY_OTHER_SESSION);
    }
    None
}

// Tells whether Windows reports the connection as metered, read off the async thread.
async fn metered() -> bool {
    host::spawn_blocking(crate::backend::system::platform::connection_metered).await.unwrap_or(false)
}

// Tells whether the game folder holds a finished pre-download, read off the async thread.
async fn holds_finished_staging(dir: &Path) -> bool {
    let dir = dir.to_path_buf();
    host::spawn_blocking(move || crate::backend::downloads::engine::holds_finished_staging(&dir)).await.unwrap_or(false)
}

// Returns the reason a deferred update check runs again under, keeping startup ones apart.
fn replay_reason(reason: &str) -> &'static str {
    if reason.starts_with("startup") {
        "startup-deferred"
    } else {
        "deferred"
    }
}

// Tells whether an auto update check should skip the cache, which startup checks do not.
fn force_update_check(reason: &str) -> bool {
    !matches!(reason, "startup" | "startup-online")
}

pub struct GameUpdater {
    app: App,
    sweeping: AtomicBool,
    startup_skipped: AtomicBool,
    deferred: Mutex<HashMap<String, &'static str>>,
    watching: Mutex<HashSet<String>>,
    staged_tried: Mutex<HashSet<String>>,
}

impl GameUpdater {
    // Creates the auto updater with nothing deferred or watched.
    pub fn new(app: App) -> Arc<Self> {
        Arc::new(Self {
            app,
            sweeping: AtomicBool::new(false),
            startup_skipped: AtomicBool::new(false),
            deferred: Mutex::new(HashMap::new()),
            watching: Mutex::new(HashSet::new()),
            staged_tried: Mutex::new(HashSet::new()),
        })
    }

    // Returns the launcher's shared config.
    fn config(&self) -> Arc<crate::backend::system::config::LauncherConfig> {
        self.app.backend().config.clone()
    }

    // Reads one of the game's saved settings.
    fn game_key(&self, game_id: &str, key: &str) -> Value {
        self.config().get(&format!("games.{game_id}.{key}"))
    }

    // Tells whether auto update is on for the game, which it is unless turned off.
    fn auto_update_enabled(&self, game_id: &str) -> bool {
        self.game_key(game_id, "autoUpdate") != Value::Bool(false)
    }

    // Tells whether any game has auto update on.
    fn any_enabled(&self) -> bool {
        game_profiles::GAME_IDS
            .iter()
            .any(|id| self.auto_update_enabled(id))
    }

    // Tells whether the game already has a job other than a pre-download running, waiting or parked in the queue.
    async fn already_queued(&self, game_id: &str) -> bool {
        self.app.backend().engine.queue.has_job_besides(game_id, PREDOWNLOAD)
    }

    // Tells once about a newly open pre-download and starts it when asked, as auto update does for an update.
    fn offer_predownload(self: &Arc<Self>, game_id: &str, result: &Value, start: bool) {
        let offer = &result["predownload"];
        let Some(version) = offer["version"].as_str().filter(|_| offer["done"] != Value::Bool(true)) else {
            return;
        };
        let name = game_profiles::display_name(game_profiles::profile(game_id));
        let key = format!("games.{game_id}.predownloadNotified");
        if self.config().get(&key).as_str() != Some(version) {
            crate::backend::system::config::set_config_value(&self.app, &key, json!(version));
            let title = tv("app.toast.predownloadTitle", &[("game", Arg::Text(name.to_string()))]);
            let body = tv("home.startBar.predownloadTip", &[("version", Arg::Text(version.to_string()))]);
            let open = open_link("downloads", Some(game_id));
            notify(&self.app, Toast::new(format!("update-{game_id}"), title, body).opens(open));
            let _ = self.app.emit("update-available", result.clone());
        }
        if !start || self.app.backend().engine.queue.has_op_for(game_id, PREDOWNLOAD) {
            return;
        }
        let (me, game_id) = (Arc::clone(self), game_id.to_string());
        let (name, version) = (name.to_string(), version.to_string());
        host::spawn(async move {
            if metered().await {
                log::info!("Auto-update: {name} {version} is open for pre-download, but the connection is metered.");
                return;
            }
            log::info!("Auto-update: {name} {version} is open for pre-download, queuing it.");
            let args = [json!({ "gameId": game_id, "versionType": PREDOWNLOAD })];
            match crate::backend::downloads::commands::start_download(&me.app, &args).await {
                Ok(outcome) if outcome.get("success") == Some(&Value::Bool(false)) => log::warn!(
                    "Auto-update pre-download failed for {game_id}: {}",
                    outcome.get("error").and_then(Value::as_str).unwrap_or("(no detail)")
                ),
                Ok(_) => {}
                Err(e) => log::warn!("Auto-update pre-download failed for {game_id}: {e}"),
            }
        });
    }

    // Puts off a game's auto update until it closes or the game session ends.
    fn defer(self: &Arc<Self>, game_id: &str, busy: &str, reason: &str) {
        let name = game_profiles::display_name(game_profiles::profile(game_id));
        match busy {
            BUSY_RUNNING => log::info!(
                "Auto-update: {name} is running, the update will retry when it closes ({reason})."
            ),
            BUSY_EXTERNAL => {
                log::info!(
                    "Auto-update: {name} is running, the update will retry when it closes ({reason})."
                );
                self.watch_until_closed(game_id, reason);
            }
            BUSY_LAUNCHING => {
                log::info!("Auto-update: {name} launch in progress, deferring update ({reason}).");
                self.deferred
                    .lock()
                    .insert(game_id.to_string(), replay_reason(reason));
            }
            _ => {
                log::info!("Auto-update: a game session is running, deferring {name} ({reason}).");
                self.deferred
                    .lock()
                    .insert(game_id.to_string(), replay_reason(reason));
            }
        }
    }

    // Watches a game running outside Peebify and tries its update once it closes.
    fn watch_until_closed(self: &Arc<Self>, game_id: &str, reason: &str) {
        if !self.watching.lock().insert(game_id.to_string()) {
            return;
        }
        let me = Arc::clone(self);
        let game_id = game_id.to_string();
        let replay = replay_reason(reason);
        host::spawn(async move {
            let proc_name = game_profiles::client_process_name(game_profiles::profile(&game_id));
            loop {
                tokio::time::sleep(PROCESS_WATCH_INTERVAL).await;
                if !process::is_process_running(proc_name).await {
                    break;
                }
            }
            me.watching.lock().remove(&game_id);
            me.maybe_update_game(&game_id, replay).await;
        });
    }

    // Checks one game and queues its update when one is out, staging it meanwhile while that game itself runs.
    async fn maybe_update_game(self: &Arc<Self>, game_id: &str, reason: &str) {
        let profile = game_profiles::profile(game_id);
        if !game_profiles::is_managed(profile) {
            return;
        }
        let game_path = self.game_key(game_id, "gamePath");
        let Some(dir) = game_path.as_str().filter(|path| !path.is_empty()).map(std::path::PathBuf::from) else {
            return;
        };
        if !self.auto_update_enabled(game_id) {
            if holds_finished_staging(&dir).await {
                self.notify_update(game_id).await;
            }
            return;
        }
        if reason.starts_with("startup")
            && self.game_key(game_id, "autoUpdateOnStartup") == Value::Bool(false)
        {
            return;
        }
        if self.already_queued(game_id).await {
            log::info!("Auto-update: {game_id} already downloading/queued — skipping ({reason}).");
            return;
        }
        if !http::is_online_cached() {
            return;
        }
        let busy = busy_reason(&self.app, game_id).await;
        if busy == Some(BUSY_LAUNCHING) {
            self.defer(game_id, BUSY_LAUNCHING, reason);
            return;
        }
        if busy.is_none() {
            self.deferred.lock().remove(game_id);
        }

        let state = self.app.backend();
        let result = state
            .game
            .check_for_updates(force_update_check(reason), Some(game_id), reason)
            .await;
        if result["success"] != Value::Bool(true) {
            return;
        }
        let stamp_key = format!("games.{game_id}.lastAutoUpdateCheck");
        let previous_stamp = self.config().get(&stamp_key);
        crate::backend::system::config::set_config_value(
            &self.app,
            &stamp_key,
            json!(chrono::Utc::now().timestamp_millis()),
        );
        if result["updateAvailable"] != Value::Bool(true) {
            self.offer_predownload(game_id, &result, true);
            return;
        }
        let _ = self.app.emit("update-available", result.clone());
        if !result["tooOldToPatch"].is_null() {
            log::info!(
                "Auto-update: {} is too old to patch, so the whole download waits for the user ({reason}).",
                game_profiles::display_name(profile)
            );
            return;
        }
        if let Some(busy) = busy {
            if matches!(busy, BUSY_RUNNING | BUSY_EXTERNAL) {
                self.stage_while_playing(game_id, &result);
            }
            self.defer(game_id, busy, reason);
            return;
        }
        if metered().await {
            log::info!(
                "Auto-update: {} has an update, which waits off a metered connection ({reason}).",
                game_profiles::display_name(profile)
            );
            crate::backend::system::config::set_config_value(&self.app, &stamp_key, previous_stamp);
            return;
        }
        if reason == STAGED && !self.first_staged_try(game_id, &result) {
            return;
        }
        log::info!(
            "Auto-update: {} {} -> {}, queuing download ({reason}).",
            game_profiles::display_name(profile),
            result["currentVersion"].as_str().unwrap_or("?"),
            result["latestVersion"].as_str().unwrap_or("?")
        );
        self.queue_update(game_id, reason, stamp_key, previous_stamp);
    }

    // Tells whether this is the session's first try at the released version a finished pre-download waited for.
    fn first_staged_try(&self, game_id: &str, result: &Value) -> bool {
        let version = result["latestVersion"].as_str().unwrap_or("");
        self.staged_tried.lock().insert(format!("{game_id}@{version}"))
    }

    // Queues the game's update, deferring it and putting the check's stamp back when the game became busy first.
    fn queue_update(self: &Arc<Self>, game_id: &str, reason: &str, stamp_key: String, previous_stamp: Value) {
        let me = Arc::clone(self);
        let game_id = game_id.to_string();
        let reason = reason.to_string();
        host::spawn(async move {
            let args = [json!({ "gameId": game_id, "versionType": "default", "deferIfBusy": true })];
            match crate::backend::downloads::commands::start_download(&me.app, &args).await {
                Ok(outcome) => {
                    if let Some(busy) = outcome.get("deferredBusy").and_then(Value::as_str) {
                        let tried = format!("{game_id}@");
                        me.staged_tried.lock().retain(|key| !key.starts_with(&tried));
                        crate::backend::system::config::set_config_value(
                            &me.app,
                            &stamp_key,
                            previous_stamp,
                        );
                        log::info!(
                            "Auto-update: {} became busy before its queued update ran.",
                            game_profiles::display_name(game_profiles::profile(&game_id))
                        );
                        me.defer(&game_id, busy, &reason);
                    } else if outcome.get("success") == Some(&Value::Bool(false)) {
                        log::warn!(
                            "Auto-update start-download failed for {game_id}: {}",
                            outcome.get("error").and_then(Value::as_str).unwrap_or("(no detail)")
                        );
                    }
                }
                Err(e) => log::warn!("Auto-update start-download failed for {game_id}: {e}"),
            }
        });
    }

    // Stages an update that came out while its game runs, so closing the game only has to move the files in.
    fn stage_while_playing(self: &Arc<Self>, game_id: &str, result: &Value) {
        let name = game_profiles::display_name(game_profiles::profile(game_id)).to_string();
        if self.app.backend().engine.queue.has_op_for(game_id, PREDOWNLOAD) {
            return;
        }
        if crate::backend::downloads::engine::packaged_update(game_id) != Some(false) {
            log::info!("Auto-update: {name}'s update comes in packages, so it is fetched once the game closes.");
            return;
        }
        let version = result["latestVersion"].as_str().unwrap_or("?").to_string();
        let (me, game_id) = (Arc::clone(self), game_id.to_string());
        host::spawn(async move {
            if metered().await {
                log::info!("Auto-update: {name} {version} came out while it runs, but the connection is metered.");
                return;
            }
            log::info!("Auto-update: {name} {version} came out while it runs, so it is staged until the game closes.");
            let args = [json!({ "gameId": game_id, "versionType": PREDOWNLOAD, "stageUpdate": true })];
            match crate::backend::downloads::commands::start_download(&me.app, &args).await {
                Ok(outcome) if outcome.get("success") == Some(&Value::Bool(false)) => log::info!(
                    "Auto-update: staging {game_id}'s update did not run: {}",
                    outcome.get("error").and_then(Value::as_str).unwrap_or("(no detail)")
                ),
                Ok(_) => {}
                Err(e) => log::warn!("Auto-update: staging {game_id}'s update failed: {e}"),
            }
        });
    }

    // Shows one Windows toast per version for a game update that waits because auto update is off.
    fn toast_update(&self, game_id: &str, name: &str, version: &str) {
        let key = format!("games.{game_id}.updateNotified");
        if version.is_empty() || self.config().get(&key).as_str() == Some(version) {
            return;
        }
        crate::backend::system::config::set_config_value(&self.app, &key, json!(version));
        let title = t("actions.game.updateAvailable.title");
        let body = tv("actions.game.updateAvailable.text", &[("game", Arg::Text(name.to_string()))]);
        let open = open_link("home", Some(game_id));
        notify(&self.app, Toast::new(format!("update-{game_id}"), title, body).opens(open));
    }

    // Checks a game with auto update off and tells the UI what is out, installing an update it pre-downloaded.
    async fn notify_update(self: &Arc<Self>, game_id: &str) {
        let profile = game_profiles::profile(game_id);
        if !game_profiles::is_managed(profile) {
            return;
        }
        let game_path = self.game_key(game_id, "gamePath");
        let Some(dir) = game_path.as_str().filter(|path| !path.is_empty()).map(std::path::PathBuf::from) else {
            return;
        };
        if !http::is_online_cached() {
            return;
        }
        let state = self.app.backend();
        let result = state.game.check_for_updates(true, Some(game_id), "notify").await;
        if result["success"] != Value::Bool(true) {
            return;
        }
        let stamp_key = format!("games.{game_id}.lastUpdateNotifyCheck");
        let previous_stamp = self.config().get(&stamp_key);
        crate::backend::system::config::set_config_value(
            &self.app,
            &stamp_key,
            json!(chrono::Utc::now().timestamp_millis()),
        );
        if result["updateAvailable"] != Value::Bool(true) {
            self.offer_predownload(game_id, &result, false);
            return;
        }
        let _ = self.app.emit("update-available", result.clone());
        let name = game_profiles::display_name(profile);
        let latest = result["latestVersion"].as_str().unwrap_or("").to_string();
        let staged = {
            let (dir, latest) = (dir.clone(), latest.clone());
            host::spawn_blocking(move || crate::backend::downloads::engine::staged_done(&dir, &latest))
                .await
                .unwrap_or(false)
        };
        if !staged || !result["tooOldToPatch"].is_null() || self.already_queued(game_id).await {
            log::info!("Update available for {name} with auto-update off, notifying only.");
            self.toast_update(game_id, name, &latest);
            return;
        }
        if let Some(busy) = busy_reason(&self.app, game_id).await {
            self.defer(game_id, busy, STAGED);
            return;
        }
        if metered().await {
            log::info!("{name} {latest} was pre-downloaded, and its install waits off a metered connection.");
            return;
        }
        if !self.first_staged_try(game_id, &result) {
            return;
        }
        log::info!("{name} {latest} was pre-downloaded, so it is installed now although auto-update is off.");
        self.queue_update(game_id, STAGED, stamp_key, previous_stamp);
    }

    // Runs the auto update check for every game once, noting a startup sweep skipped while offline.
    async fn run_sweep(self: &Arc<Self>, reason: &str) {
        if self.sweeping.swap(true, Ordering::SeqCst) {
            return;
        }
        if !self.any_enabled() {
            self.sweeping.store(false, Ordering::SeqCst);
            return;
        }
        if !http::is_online_cached() {
            log::info!("Auto-update sweep skipped ({reason}) — offline.");
            if reason == "startup" {
                self.startup_skipped.store(true, Ordering::SeqCst);
            }
            self.sweeping.store(false, Ordering::SeqCst);
            return;
        }

        log::info!("Running game auto-update sweep ({reason}).");
        for game_id in game_profiles::GAME_IDS {
            if !self.auto_update_enabled(game_id) {
                continue;
            }
            self.maybe_update_game(game_id, reason).await;
        }
        self.sweeping.store(false, Ordering::SeqCst);
    }

    // Runs the startup sweep that was skipped for being offline, once the launcher is online.
    pub fn resume_skipped_startup_sweep(self: &Arc<Self>) {
        if !self.startup_skipped.swap(false, Ordering::SeqCst) {
            return;
        }
        let me = Arc::clone(self);
        host::spawn(async move {
            me.run_sweep("startup-online").await;
        });
    }

    // Retries the deferred auto updates once no game is active.
    async fn replay_deferred(self: &Arc<Self>) {
        if self.app.backend().game.is_any_game_active() {
            return;
        }
        let pending: Vec<(String, &'static str)> = self.deferred.lock().drain().collect();
        for (game_id, reason) in pending {
            self.maybe_update_game(&game_id, reason).await;
        }
    }

    // Tells whether the game holds a finished pre-download that waits for its version to be released.
    async fn waits_for_release(&self, game_id: &str) -> bool {
        match self.game_key(game_id, "gamePath").as_str().filter(|path| !path.is_empty()) {
            Some(path) => holds_finished_staging(std::path::Path::new(path)).await,
            None => false,
        }
    }

    // Starts the startup sweep and the hourly loop that runs daily or weekly checks, and hourly ones for pre-downloads.
    pub fn start(self: &Arc<Self>) {
        if self.any_enabled() {
            let me = Arc::clone(self);
            host::spawn(async move {
                tokio::time::sleep(STARTUP_DELAY).await;
                me.run_sweep("startup").await;
            });
        }

        let me = Arc::clone(self);
        host::spawn(async move {
            loop {
                tokio::time::sleep(POLL_INTERVAL).await;
                let now = chrono::Utc::now().timestamp_millis();
                for game_id in game_profiles::GAME_IDS {
                    if me.waits_for_release(game_id).await {
                        me.maybe_update_game(game_id, STAGED).await;
                        continue;
                    }
                    if !me.auto_update_enabled(game_id) {
                        let last_ts = me
                            .game_key(game_id, "lastUpdateNotifyCheck")
                            .as_i64()
                            .unwrap_or(0);
                        if daily_weekly_due("daily", last_ts, now) {
                            me.notify_update(game_id).await;
                        }
                        continue;
                    }
                    let schedule = me.game_key(game_id, "autoUpdateSchedule");
                    let schedule = match schedule.as_str() {
                        Some("off") => "off",
                        Some("weekly") => "weekly",
                        _ => "daily",
                    };
                    if schedule == "off" {
                        continue;
                    }
                    let last_ts = me
                        .game_key(game_id, "lastAutoUpdateCheck")
                        .as_i64()
                        .unwrap_or(0);
                    if daily_weekly_due(schedule, last_ts, now) {
                        me.maybe_update_game(game_id, &format!("schedule:{schedule}"))
                            .await;
                    }
                }
            }
        });
    }

    // Tries the closed game's update shortly after it stops, then the deferred ones.
    pub fn on_game_stopped(self: &Arc<Self>, game_id: &str) {
        let me = Arc::clone(self);
        let game_id = game_id.to_string();
        host::spawn(async move {
            tokio::time::sleep(POST_CLOSE_DELAY).await;
            if !game_id.is_empty() {
                me.maybe_update_game(&game_id, "game-stopped").await;
            }
            me.replay_deferred().await;
        });
    }
}

const WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;

// Tells whether a daily or weekly check is due, treating a missing or future stamp as due.
pub(crate) fn daily_weekly_due(kind: &str, last_ts: i64, now: i64) -> bool {
    match kind {
        "daily" => last_ts == 0 || local_day_key(last_ts) != local_day_key(now),
        "weekly" => last_ts == 0 || last_ts > now || (now - last_ts) >= WEEK_MS,
        _ => false,
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Update Checks Tests ------------

    const NOW: i64 = 1_790_000_000_000;

    #[test]
    fn weekly_due_after_a_week() {
        assert!(daily_weekly_due("weekly", 0, NOW));
        assert!(!daily_weekly_due("weekly", NOW - WEEK_MS + 1, NOW));
        assert!(daily_weekly_due("weekly", NOW - WEEK_MS, NOW));
    }

    #[test]
    fn future_stamp_counts_as_due() {
        assert!(daily_weekly_due("weekly", NOW + 365 * 24 * 60 * 60 * 1000, NOW));
        assert!(daily_weekly_due("daily", NOW + 365 * 24 * 60 * 60 * 1000, NOW));
    }

    #[test]
    fn unknown_schedule_is_never_due() {
        assert!(!daily_weekly_due("off", 0, NOW));
    }
}
