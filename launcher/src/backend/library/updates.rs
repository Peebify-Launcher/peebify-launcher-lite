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
                return err_response(e);
            }
        };

        let raw_remote = publisher.latest_version(&game_config);
        let Some(remote_version) = raw_remote.as_deref() else {
            let msg = "No default game configuration found in remote.";
            log::error!("Game update check failed ({game_id}, {reason}, via {feed}): {msg}");
            return err_response(msg);
        };

        let update_available = local_version
            .as_deref()
            .map(|local| fs_util::is_version_newer(remote_version, local))
            .unwrap_or(false)
            || (local_version.is_some() && publisher.update_pending(&game_config, Path::new(game_path.as_str().unwrap_or(""))));

        let dir = Path::new(game_path.as_str().unwrap_or(""));
        let (predownload, too_old) = match (&local_version, update_available) {
            (Some(_), false) => (crate::backend::downloads::engine::offer(&self.app, profile, dir).await, Value::Null),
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

// ------------ Game Auto Updater ------------
// Checks once an hour whether a game is due for its daily or weekly update check, and queues the update if auto update is on. If it is off, it only sends a notification.
// It waits for the game to be closed first, and does a first sweep shortly after Peebify starts.

const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);
const STARTUP_DELAY: std::time::Duration = std::time::Duration::from_secs(20);
const POST_CLOSE_DELAY: std::time::Duration = std::time::Duration::from_secs(5);
const PROCESS_WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

const BUSY_RUNNING: &str = "running";
const BUSY_LAUNCHING: &str = "launching";
const BUSY_EXTERNAL: &str = "external";
const BUSY_OTHER_SESSION: &str = "session";
const PREDOWNLOAD: &str = "predownload";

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
            crate::backend::system::platform::notify_if_backgrounded(
                &self.app,
                &format!("{name} pre-download is available"),
                &format!("Version {version} can be downloaded ahead of its release."),
            );
            let _ = self.app.emit("update-available", result.clone());
        }
        if !start || self.app.backend().engine.queue.has_op_for(game_id, PREDOWNLOAD) {
            return;
        }
        log::info!("Auto-update: {name} {version} is open for pre-download, queuing it.");
        let (me, game_id) = (Arc::clone(self), game_id.to_string());
        host::spawn(async move {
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

    // Checks one game and queues its update when one is out and nothing keeps it busy.
    async fn maybe_update_game(self: &Arc<Self>, game_id: &str, reason: &str) {
        if !self.auto_update_enabled(game_id) {
            return;
        }
        if reason.starts_with("startup")
            && self.game_key(game_id, "autoUpdateOnStartup") == Value::Bool(false)
        {
            return;
        }
        let profile = game_profiles::profile(game_id);
        if !game_profiles::is_managed(profile) {
            return;
        }
        let game_path = self.game_key(game_id, "gamePath");
        if game_path.as_str().map(str::is_empty).unwrap_or(true) {
            return;
        }
        if self.already_queued(game_id).await {
            log::info!("Auto-update: {game_id} already downloading/queued — skipping ({reason}).");
            return;
        }
        if !http::is_online_cached() {
            return;
        }
        if let Some(busy) = busy_reason(&self.app, game_id).await {
            self.defer(game_id, busy, reason);
            return;
        }
        self.deferred.lock().remove(game_id);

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
        log::info!(
            "Auto-update: {} {} -> {}, queuing download ({reason}).",
            game_profiles::display_name(profile),
            result["currentVersion"].as_str().unwrap_or("?"),
            result["latestVersion"].as_str().unwrap_or("?")
        );
        let me = Arc::clone(self);
        let game_id = game_id.to_string();
        let reason = reason.to_string();
        host::spawn(async move {
            let args = [json!({ "gameId": game_id, "versionType": "default", "deferIfBusy": true })];
            match crate::backend::downloads::commands::start_download(&me.app, &args).await {
                Ok(outcome) => {
                    if let Some(busy) = outcome.get("deferredBusy").and_then(Value::as_str) {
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

    // Checks a game with auto update off and only tells the UI when an update or a pre-download is out.
    async fn notify_update(self: &Arc<Self>, game_id: &str) {
        let profile = game_profiles::profile(game_id);
        if !game_profiles::is_managed(profile) {
            return;
        }
        let game_path = self.game_key(game_id, "gamePath");
        if game_path.as_str().map(str::is_empty).unwrap_or(true) {
            return;
        }
        if !http::is_online_cached() {
            return;
        }
        let state = self.app.backend();
        let result = state.game.check_for_updates(true, Some(game_id), "notify").await;
        if result["success"] != Value::Bool(true) {
            return;
        }
        crate::backend::system::config::set_config_value(
            &self.app,
            &format!("games.{game_id}.lastUpdateNotifyCheck"),
            json!(chrono::Utc::now().timestamp_millis()),
        );
        if result["updateAvailable"] == Value::Bool(true) {
            log::info!(
                "Update available for {} with auto-update off, notifying only.",
                game_profiles::display_name(profile)
            );
            let _ = self.app.emit("update-available", result);
        } else {
            self.offer_predownload(game_id, &result, false);
        }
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

    // Starts the startup sweep and the hourly loop that runs daily or weekly checks.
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
