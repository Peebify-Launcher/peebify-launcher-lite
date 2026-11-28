// ------------ Game Manager ------------
// Tracks which games are running for the rest of the launcher, and reads installed versions off disk.
// Also answers the launch, running game, Steam, update check and game link commands.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::backend::downloads::manifest;
use crate::backend::downloads::validator::GAME_CONFIG_FILE;
use crate::backend::system::host::{self, App};
use crate::backend::{err_response, mods, ok_with, system::{config, fs_util}};
use super::playtime::PlaytimeTracker;
use super::{game_profiles, steam};

mod launch;
mod sessions;
mod updates;

pub(in crate::backend) use launch::split_launch_args;
pub use updates::GameUpdater;
pub(in crate::backend) use updates::busy_reason;

const PROCESS_MONITOR_INTERVAL: Duration = Duration::from_secs(1);
const PID_RECONFIRM_INTERVAL: Duration = Duration::from_secs(12);
const LAUNCH_CONFIRM_TIMEOUT: Duration = Duration::from_secs(90);
const STEAM_LAUNCH_CONFIRM_TIMEOUT: Duration = Duration::from_secs(6 * 60);
const CUSTOM_LAUNCH_CONFIRM_TIMEOUT: Duration = Duration::from_secs(6 * 60);
const LAUNCH_SHIM: &str = "peebify-launch-shim.exe";
const STEAM_UPDATE_WATCH_TIMEOUT: Duration = Duration::from_secs(3 * 60 * 60);
const PASSIVE_WATCH_PROBE_INTERVAL: Duration = Duration::from_secs(5);
const LAUNCH_FAILED_GRACE: Duration = Duration::from_secs(3);
const LAUNCH_HANDOFF_MAX_WAIT: Duration = Duration::from_secs(10 * 60);
const LAUNCH_NEVER_STARTED: &str = "The game never started. It may have been cancelled at the Windows permission prompt or blocked by security software.";
const STEAM_LAUNCH_NEVER_STARTED: &str =
    "Steam never started the game. Check Steam for an update or a prompt.";
const STEAM_LAUNCH_STILL_WAITING: &str = "Steam hasn't started the game yet. Check Steam for an update or a prompt. Peebify still tracks the game once Steam starts it.";
const FPS_PROMPT_DECLINED: &str = "You declined the Windows prompt.";
const UPDATE_CACHE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const MISSING_GRACE: Duration = Duration::from_secs(10);

struct GameSession {
    proc_name: String,
    pid: Option<u32>,
    started_at: Option<i64>,
    last_pid_reconfirm: Instant,
    launch_deadline: Option<Instant>,
    passive: bool,
    via_steam: bool,
    handed_off: bool,
    last_seen_ms: i64,
    missing_since: Option<Instant>,
    next_probe: Instant,
    end_watch: Option<sessions::ProcessWait>,
}

impl GameSession {
    // Starts a session for a game's process that has not been seen running yet.
    fn new(proc_name: String) -> Self {
        Self {
            proc_name,
            pid: None,
            started_at: None,
            last_pid_reconfirm: Instant::now(),
            launch_deadline: None,
            passive: false,
            via_steam: false,
            handed_off: true,
            last_seen_ms: 0,
            missing_since: None,
            next_probe: Instant::now(),
            end_watch: None,
        }
    }

    // Tells whether the game's process has been seen running in this session.
    fn is_running(&self) -> bool {
        self.started_at.is_some()
    }

    // Tells whether this tick should look for the process, slowing idle passive watches down.
    fn probe_due(&mut self, now: Instant) -> bool {
        if !self.passive || self.is_running() {
            return true;
        }
        if now < self.next_probe {
            return false;
        }
        self.next_probe = now + PASSIVE_WATCH_PROBE_INTERVAL;
        true
    }

    // Tells whether the session counts as an active game, which an idle passive watch does not.
    fn counts_as_active(&self) -> bool {
        !self.passive || self.is_running()
    }

    // Returns how long to wait before the next look, resting while Windows watches the process end.
    fn next_check(&mut self) -> Duration {
        if self.passive && !self.is_running() {
            return PASSIVE_WATCH_PROBE_INTERVAL;
        }
        let Some(pid) = self.pid.filter(|_| self.is_running() && self.missing_since.is_none()) else {
            self.end_watch = None;
            return PROCESS_MONITOR_INTERVAL;
        };
        if self.end_watch.as_ref().is_none_or(|watch| watch.pid != pid) {
            self.end_watch = sessions::ProcessWait::start(pid);
        }
        match &self.end_watch {
            Some(watch) if watch.ended_ms().is_none() => PID_RECONFIRM_INTERVAL,
            _ => PROCESS_MONITOR_INTERVAL,
        }
    }
}

enum Transition {
    None,
    Started,
    Stopped { duration_ms: i64, ended_ms: i64 },
    LaunchFailed,
    SteamStillStarting,
    WatchExpired,
}

#[derive(Default)]
struct Monitor {
    sessions: HashMap<String, GameSession>,
    task: Option<tokio::task::JoinHandle<()>>,
}

pub struct GameManager {
    app: App,
    pub playtime: PlaytimeTracker,
    monitor: Mutex<Monitor>,
    launching: Mutex<HashSet<String>>,
    update_cache: Mutex<HashMap<String, (Value, Instant)>>,
    update_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

struct LaunchingGuard {
    manager: Arc<GameManager>,
    game_id: String,
}

impl Drop for LaunchingGuard {
    // Clears the game's launching mark and refreshes the tray menu.
    fn drop(&mut self) {
        self.manager.launching.lock().remove(&self.game_id);
        if let Some(state) = self.manager.app.try_backend() {
            state.window.update_tray_menu();
        }
    }
}

impl GameManager {
    // Creates the game manager with no sessions, launches or cached update checks.
    pub fn new(app: App) -> Arc<Self> {
        Arc::new(Self {
            app,
            playtime: PlaytimeTracker::new(),
            monitor: Mutex::new(Monitor::default()),
            launching: Mutex::new(HashSet::new()),
            update_cache: Mutex::new(HashMap::new()),
            update_locks: Mutex::new(HashMap::new()),
        })
    }

    // Tells whether the game is launching, running or being actively watched.
    pub fn is_game_active_id(&self, game_id: &str) -> bool {
        self.monitor
            .lock()
            .sessions
            .get(game_id)
            .is_some_and(GameSession::counts_as_active)
            || self.launching.lock().contains(game_id)
    }

    // Tells whether any game is launching, running or being actively watched.
    pub fn is_any_game_active(&self) -> bool {
        self.monitor
            .lock()
            .sessions
            .values()
            .any(GameSession::counts_as_active)
            || !self.launching.lock().is_empty()
    }

    // Tells whether some other game is launching, running or being actively watched.
    fn has_other_session(&self, game_id: &str) -> bool {
        self.monitor
            .lock()
            .sessions
            .iter()
            .any(|(id, session)| id != game_id && session.counts_as_active())
            || self.launching.lock().iter().any(|id| id != game_id)
    }

    // Tells whether any game's process is running right now.
    pub fn is_game_running(&self) -> bool {
        self.monitor
            .lock()
            .sessions
            .values()
            .any(GameSession::is_running)
    }

    // Tells whether this game's process is running right now.
    pub fn is_game_running_id(&self, game_id: &str) -> bool {
        self.monitor
            .lock()
            .sessions
            .get(game_id)
            .is_some_and(GameSession::is_running)
    }

    // Returns the process id of the running game, or nothing when it is not running or unknown.
    pub fn running_pid(&self, game_id: &str) -> Option<u32> {
        self.monitor
            .lock()
            .sessions
            .get(game_id)
            .filter(|s| s.is_running())
            .and_then(|s| s.pid)
    }

    // Returns one running game's id and process id, or nothing when no game runs.
    pub fn running_game(&self) -> Option<(String, Option<u32>)> {
        self.monitor
            .lock()
            .sessions
            .iter()
            .find(|(_, s)| s.is_running())
            .map(|(id, s)| (id.clone(), s.pid))
    }

    // Returns the ids of every running game, sorted.
    fn running_games(&self) -> Vec<String> {
        let mut games: Vec<String> = self
            .monitor
            .lock()
            .sessions
            .iter()
            .filter(|(_, s)| s.is_running())
            .map(|(id, _)| id.clone())
            .collect();
        games.sort();
        games
    }

    // Returns the launcher's shared config.
    fn config(&self) -> Arc<crate::backend::system::config::LauncherConfig> {
        self.app.backend().config.clone()
    }

    // Returns the id of the game selected in the launcher.
    fn active_game_id(&self) -> String {
        self.config().active_game_id()
    }

    // Returns the given game id, or the selected game when none is given.
    fn resolve_game_id(&self, target: Option<&str>) -> String {
        match target {
            Some(id) if !id.is_empty() => id.to_string(),
            _ => self.active_game_id(),
        }
    }

    // Sends an event to the UI, logging when it cannot be sent.
    async fn emit_game_event(&self, channel: &str, payload: Value) {
        if let Err(e) = self.app.emit(channel, payload.clone()) {
            log::warn!("failed to emit '{channel}': {e}");
        }
    }

    // Returns the graphics API the game will launch with, forcing DX11 while mods need it.
    pub(crate) fn graphics_api(&self, profile_id: &str, profile: &Value) -> Option<String> {
        if mods::active_for(&self.app, profile_id, profile)
            && !game_profiles::mod_force_dx11_args(profile).is_empty()
        {
            return Some("dx11".to_string());
        }
        let by_api = profile.get("graphicsApiArgs")?;
        Some(
            match self
                .config()
                .get(&format!("games.{profile_id}.graphicsApi"))
            {
                Value::String(s) if by_api.get(&s).is_some() => s,
                _ => profile
                    .get("graphicsApiDefault")
                    .and_then(Value::as_str)
                    .unwrap_or("dx11")
                    .to_string(),
            },
        )
    }

    // Returns the launch arguments for the chosen graphics API, or none when the game has no choice.
    fn graphics_api_args(&self, profile_id: &str, profile: &Value) -> Vec<String> {
        if mods::active_for(&self.app, profile_id, profile) {
            let forced = game_profiles::mod_force_dx11_args(profile);
            if !forced.is_empty() {
                log::info!("Mods are on for {profile_id} — forcing DX11 ({forced:?})");
                return forced;
            }
        }

        let Some(by_api) = profile.get("graphicsApiArgs") else {
            return Vec::new();
        };
        let Some(choice) = self.graphics_api(profile_id, profile) else {
            return Vec::new();
        };
        by_api
            .get(&choice)
            .and_then(Value::as_array)
            .map(|args| {
                args.iter()
                    .filter_map(|a| a.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    // Finds the game's real install folder under its saved path and saves it when it differs.
    pub(crate) async fn resolve_install_root(
        &self,
        profile_id: &str,
        profile: &'static Value,
    ) -> Option<PathBuf> {
        let game_path_str = match self.config().get(&format!("games.{profile_id}.gamePath")) {
            Value::String(s) if !s.is_empty() => s,
            _ => {
                log::debug!("{profile_id} has no configured game path");
                return None;
            }
        };

        let game_path_for_walk = game_path_str.clone();
        let install_root = host::spawn_blocking(move || {
            if let Some(marker) = game_profiles::install_root_marker(profile) {
                game_profiles::find_install_root_by_marker(Path::new(&game_path_for_walk), &marker, 4)
            } else {
                game_profiles::find_game_install_root(
                    Path::new(&game_path_for_walk),
                    game_profiles::executable_name(profile),
                    4,
                )
            }
        })
        .await
        .ok()
        .flatten();

        let Some(install_root) = install_root else {
            log::error!("Game executable not found under {game_path_str}");
            return None;
        };
        let install_root_str = install_root.to_string_lossy().to_string();
        if install_root_str != game_path_str {
            log::info!("Resolved {profile_id} install root: {install_root_str}");
            config::set_config_value(
                &self.app,
                &format!("games.{profile_id}.gamePath"),
                json!(install_root_str),
            );
        }
        Some(install_root)
    }

    // Returns the Steam app id when the game's install is a Steam copy.
    pub async fn steam_app_id(&self, profile_id: &str, profile: &'static Value) -> Option<String> {
        steam::app_id(profile)?;
        let root = self.resolve_install_root(profile_id, profile).await?;
        steam::detect(&root, profile)
    }

    // Tells the UI whether the game is a Steam copy and whether Steam was found.
    pub async fn steam_install_info(&self, target_game_id: Option<&str>) -> Value {
        let game_id = self.resolve_game_id(target_game_id);
        let profile = game_profiles::profile(&game_id);
        let profile_id = game_profiles::profile_id(profile).to_string();

        let app_id = self.steam_app_id(&profile_id, profile).await;

        ok_with(json!({
            "gameId": profile_id,
            "isSteamInstall": app_id.is_some(),
            "steamFound": app_id.is_some() && steam::steam_exe().is_some(),
        }))
    }
}

// ------------ Version Helpers ------------
// Reads the installed version off disk, which differs by game (a config file, an ini, a manifest).

// Reads the version from the install's game config file, or nothing when it is missing.
pub(in crate::backend) fn local_game_version_at(install_path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(install_path.join(GAME_CONFIG_FILE)).ok()?;
    let config: Value = serde_json::from_str(&text).ok()?;
    fs_util::json_version(&config["version"])
}

// Returns the installed version the game's publisher reads off disk, or nothing without a path.
pub(in crate::backend) fn local_game_version_for(profile: &Value, game_path: &str) -> Option<String> {
    (!game_path.is_empty()).then(|| manifest::publisher(profile).installed_version(Path::new(game_path))).flatten()
}

// Returns the message shown when a game cannot launch because it is being updated, repaired or moved.
fn busy_launch_message(display_name: &str, op: &str) -> String {
    let doing = match op {
        "repair" => "being repaired",
        "move" => "being moved",
        _ => "being updated",
    };
    format!("{display_name} is {doing}. Launch it when that finishes.")
}

// Joins game ids into one line for the log, or none when the list is empty.
fn describe_games(ids: &[String]) -> String {
    if ids.is_empty() {
        "none".to_string()
    } else {
        ids.join(", ")
    }
}

// Returns the game's shared update check lock, creating it on first use.
fn flight_lock(
    locks: &Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    game_id: &str,
) -> Arc<tokio::sync::Mutex<()>> {
    Arc::clone(locks.lock().entry(game_id.to_string()).or_default())
}

// Tells whether a cached update check may answer, which a forced one allows only if newer.
fn reuse_cached_check(force_check: bool, cached_at: Instant, requested_at: Instant) -> bool {
    !force_check || cached_at >= requested_at
}

// Returns the installed version for the log, or why there is none.
fn local_version_label(local_version: Option<&str>, has_game_path: bool) -> String {
    match local_version {
        Some(version) => version.to_string(),
        None if has_game_path => "unknown (no version file)".to_string(),
        None => "not installed".to_string(),
    }
}

// ------------ Command Handlers ------------
// The thin functions the UI's launch, running game, Steam, update check and game link commands call into.

// Returns the launcher's game manager.
fn game(app: &App) -> Arc<GameManager> {
    app.backend().game.clone()
}

// Handles the launch command, refusing unknown games.
pub(in crate::backend) async fn launch_game(app: &App, args: &[Value]) -> Result<Value, String> {
    let target = args.first().and_then(|v| v.as_str()).map(str::to_string);
    if let Some(refusal) = crate::backend::unknown_game_refusal(target.as_deref()) {
        return Ok(refusal);
    }
    Ok(game(app).launch_game(target.as_deref()).await)
}

// Tells whether the given game runs, or lists every running game when none is given.
pub(in crate::backend) async fn get_running_game(app: &App, args: &[Value]) -> Result<Value, String> {
    let manager = game(app);
    let Some(id) = crate::backend::arg_str(args, 0) else {
        return Ok(running_game_reply(&manager.running_games()));
    };
    Ok(crate::backend::ok_with(json!({ "running": manager.is_game_running_id(id) })))
}

// Builds the reply listing the running games.
fn running_game_reply(ids: &[String]) -> Value {
    crate::backend::ok_with(json!({
        "running": !ids.is_empty(),
        "runningIds": ids,
    }))
}

// Handles the Steam install question for a game, refusing unknown games.
pub(in crate::backend) async fn get_steam_install(app: &App, args: &[Value]) -> Result<Value, String> {
    let target = args.first().and_then(|v| v.as_str()).map(str::to_string);
    if let Some(refusal) = crate::backend::unknown_game_refusal(target.as_deref()) {
        return Ok(refusal);
    }
    Ok(game(app).steam_install_info(target.as_deref()).await)
}

// Handles the update check command, treating a forced check as a manual one.
pub(in crate::backend) async fn check_for_updates(app: &App, args: &[Value]) -> Result<Value, String> {
    let target = args.first().and_then(|v| v.as_str()).map(str::to_string);
    if let Some(refusal) = crate::backend::unknown_game_refusal(target.as_deref()) {
        return Ok(refusal);
    }
    let force_check = args.get(1).and_then(Value::as_bool).unwrap_or(false);
    let reason =
        crate::backend::arg_str(args, 2).unwrap_or(if force_check { "manual" } else { "ui" });
    Ok(game(app)
        .check_for_updates(force_check, target.as_deref(), reason)
        .await)
}

// Returns every game's social links and official and community tools.
pub(in crate::backend) async fn get_game_links() -> Result<Value, String> {
    let mut links = serde_json::Map::new();
    for id in game_profiles::GAME_IDS {
        let profile = game_profiles::profile(id);
        let mut socials = Vec::new();
        if let Some(map) = profile.get("socialUrls").and_then(|v| v.as_object()) {
            for (platform, url) in map {
                if let Some(url) = url.as_str().filter(|u| !u.is_empty()) {
                    socials.push(json!({ "platform": platform, "url": url }));
                }
            }
        }

        let mut tools = Vec::new();
        if let Some(ct) = profile.get("communityTools").and_then(|v| v.as_object()) {
            for group in ["official", "community"] {
                if let Some(arr) = ct.get(group).and_then(|v| v.as_array()) {
                    for t in arr {
                        if let (Some(name), Some(url)) = (
                            t.get("name").and_then(|v| v.as_str()),
                            t.get("url").and_then(|v| v.as_str()),
                        ) {
                            tools.push(json!({ "name": name, "url": url }));
                        }
                    }
                }
            }
        }

        links.insert(
            id.to_string(),
            json!({ "socials": socials, "communityTools": tools }),
        );
    }
    Ok(ok_with(json!({ "links": links })))
}

// Opens the game's install folder, failing when no path is saved.
pub(in crate::backend) async fn open_game_folder(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match crate::backend::known_profile_or_error(app, crate::backend::arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let game_path = app
        .backend()
        .config
        .get(&format!("games.{}.gamePath", game_profiles::profile_id(profile)));
    let game_path = game_path.as_str().unwrap_or("");
    if game_path.is_empty() {
        return Ok(err_response("Game path not configured."));
    }
    Ok(crate::backend::wrap_result(
        "open-game-folder",
        crate::backend::system::fs_util::dialog::open_folder(Path::new(game_path)),
    ))
}

// ------------ Game Manager Tests ------------
// Covers the process watch's ticks, session tracking and how update checks share their results and locks.

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn session(passive: bool, deadline: Option<Instant>) -> GameSession {
        GameSession {
            launch_deadline: deadline,
            passive,
            ..GameSession::new("Client-Win64-Shipping.exe".to_string())
        }
    }

    #[test]
    fn only_an_idle_passive_watch_skips_ticks() {
        let now = Instant::now();
        let mut launch = session(false, Some(now + Duration::from_secs(60)));
        assert!(launch.probe_due(now));
        assert!(launch.probe_due(now));

        let mut watch = session(true, Some(now + STEAM_UPDATE_WATCH_TIMEOUT));
        watch.next_probe = now;
        assert!(watch.probe_due(now));
        assert!(!watch.probe_due(now + Duration::from_secs(1)));
        assert!(watch.probe_due(now + PASSIVE_WATCH_PROBE_INTERVAL));

        watch.started_at = Some(1_000);
        assert!(watch.probe_due(now + PASSIVE_WATCH_PROBE_INTERVAL + Duration::from_secs(1)));
    }

    #[test]
    fn launched_sessions_count_as_active_before_the_game_appears() {
        assert!(session(false, None).counts_as_active());
    }

    #[test]
    fn forced_checks_reuse_only_results_that_finished_while_waiting() {
        let requested = Instant::now();
        let earlier = requested - Duration::from_secs(30);
        let later = requested + Duration::from_millis(5);
        assert!(reuse_cached_check(false, earlier, requested));
        assert!(!reuse_cached_check(true, earlier, requested));
        assert!(reuse_cached_check(true, later, requested));
        assert!(reuse_cached_check(true, requested, requested));
    }

    #[tokio::test]
    async fn concurrent_update_checks_share_one_lock_per_game() {
        let locks = Mutex::new(HashMap::new());
        let get = |id: &str| flight_lock(&locks, id);
        let first = get("zzz");
        let held = first.lock().await;
        assert!(get("zzz").try_lock().is_err());
        assert!(get("hsr").try_lock().is_ok());
        drop(held);
        assert!(get("zzz").try_lock().is_ok());
    }
}
