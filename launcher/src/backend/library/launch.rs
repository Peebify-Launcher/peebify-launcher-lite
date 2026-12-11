// ------------ Game Manager ------------
// Tracks which games are running for the rest of the launcher, and reads installed versions off disk.
// Also answers the launch, running game, Steam, update check and game link commands.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::process::Child;

use crate::backend::downloads::manifest;
use crate::backend::downloads::validator::GAME_CONFIG_FILE;
use crate::backend::library::playtime::{PlaytimeTracker, ProcessIdentity};
use crate::backend::library::{game_profiles, steam};
use crate::backend::mods::{self, fps_unlock, xxmi};
use crate::backend::system::config::LauncherConfig;
use crate::backend::system::host::{self, App};
use crate::backend::system::process::CREATE_NO_WINDOW;
use crate::backend::system::{config, fs_util, platform, process};
use crate::backend::{err_response, ok_with};
use crate::views::text::{tv, Arg};

const PROCESS_MONITOR_INTERVAL: Duration = Duration::from_secs(1);
const PID_RECONFIRM_INTERVAL: Duration = Duration::from_secs(12);
const LAUNCH_CONFIRM_TIMEOUT: Duration = Duration::from_secs(90);
const STEAM_LAUNCH_CONFIRM_TIMEOUT: Duration = Duration::from_secs(6 * 60);
const CUSTOM_LAUNCH_CONFIRM_TIMEOUT: Duration = Duration::from_secs(6 * 60);
const LAUNCH_SHIM: &str = peebify_helpers::common::ELEVATED_EXE;
const STEAM_UPDATE_WATCH_TIMEOUT: Duration = Duration::from_secs(3 * 60 * 60);
const PASSIVE_WATCH_PROBE_INTERVAL: Duration = Duration::from_secs(5);
const LAUNCH_FAILED_GRACE: Duration = Duration::from_secs(3);
const LAUNCH_HANDOFF_MAX_WAIT: Duration = Duration::from_secs(10 * 60);
const LAUNCH_NEVER_STARTED: &str = "The game never started. It may have been cancelled at the Windows permission prompt or blocked by security software.";
const STEAM_LAUNCH_NEVER_STARTED: &str =
    "Steam never started the game. Check Steam for an update or a prompt.";
const STEAM_LAUNCH_STILL_WAITING: &str = "Steam hasn't started the game yet. Check Steam for an update or a prompt. Peebify still tracks the game once Steam starts it.";
const FPS_PROMPT_DECLINED: &str = "You declined the Windows prompt.";
pub(super) const UPDATE_CACHE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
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
    end_watch: Option<ProcessWait>,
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
            self.end_watch = ProcessWait::start(pid);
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
    pub(super) app: App,
    pub playtime: PlaytimeTracker,
    monitor: Mutex<Monitor>,
    launching: Mutex<HashSet<String>>,
    pub(super) update_cache: Mutex<HashMap<String, (Value, Instant)>>,
    pub(super) update_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    armed: Mutex<HashMap<String, Armed>>,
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
            armed: Mutex::new(HashMap::new()),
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
    pub(super) fn config(&self) -> Arc<crate::backend::system::config::LauncherConfig> {
        self.app.backend().config.clone()
    }

    // Returns the id of the game selected in the launcher.
    fn active_game_id(&self) -> String {
        self.config().active_game_id()
    }

    // Returns the given game id, or the selected game when none is given.
    pub(super) fn resolve_game_id(&self, target: Option<&str>) -> String {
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
pub(super) fn flight_lock(
    locks: &Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    game_id: &str,
) -> Arc<tokio::sync::Mutex<()>> {
    Arc::clone(locks.lock().entry(game_id.to_string()).or_default())
}

// Tells whether a cached update check may answer, which a forced one allows only if newer.
pub(super) fn reuse_cached_check(force_check: bool, cached_at: Instant, requested_at: Instant) -> bool {
    !force_check || cached_at >= requested_at
}

// Returns the installed version for the log, or why there is none.
pub(super) fn local_version_label(local_version: Option<&str>, has_game_path: bool) -> String {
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

// ------------ Launching Games ------------
// Works out the install folder, launch arguments, FPS unlocker, mods and Steam or custom launcher hand off, then starts the game and begins watching it.

impl GameManager {
    // Starts a game with its mods, FPS unlocker and launcher of choice, or adopts a copy already running.
    pub async fn launch_game(self: &Arc<Self>, target_game_id: Option<&str>) -> Value {
        let game_id = self.resolve_game_id(target_game_id);
        let profile = game_profiles::profile(&game_id);
        let profile_id = game_profiles::profile_id(profile).to_string();
        let display_name = game_profiles::display_name(profile).to_string();

        match self.monitor.lock().sessions.get(&profile_id) {
            Some(session) if session.is_running() => {
                log::warn!("Launch attempted while {profile_id} is already running");
                return err_response(format!("{display_name} is already running."));
            }
            Some(session) if session.passive => {}
            Some(_) => {
                log::warn!("Launch attempted while {profile_id} is still starting");
                return err_response(format!("{display_name} is already starting."));
            }
            None => {}
        }
        if let Some(op) = self
            .app
            .backend()
            .engine
            .queue
            .launch_blocker(&profile_id)
        {
            log::warn!("Launch attempted while a {op} for {profile_id} is queued or running");
            return err_response(busy_launch_message(&display_name, &op));
        }
        if super::file_ops::is_uninstalling(&profile_id) {
            log::warn!("Launch refused: {profile_id} is being uninstalled");
            return err_response(format!("{display_name} is being uninstalled."));
        }
        if self.update_left_unfinished(&profile_id) {
            log::warn!("Launch refused: the last update of {profile_id} didn't finish");
            return err_response(format!(
                "{display_name}'s last update didn't finish. Finish the update before playing."
            ));
        }
        if !self.launching.lock().insert(profile_id.clone()) {
            log::warn!("Launch attempted while {profile_id} is still starting");
            return err_response(format!("{display_name} is already starting."));
        }
        let _launching = LaunchingGuard {
            manager: Arc::clone(self),
            game_id: profile_id.clone(),
        };
        self.app.backend().window.update_tray_menu();

        let Some(install_root) = self.resolve_install_root(&profile_id, profile).await else {
            return err_response("Game executable not found. Run a full repair from Settings.");
        };

        let proc_name = game_profiles::client_process_name(profile).to_string();
        if let Some(pid) = process::find_by_name_under(&proc_name, &install_root).await {
            log::info!(
                "{profile_id} is already running outside Peebify (pid {pid}), tracking it instead of starting another copy"
            );
            if self.adopt_running(&profile_id, proc_name, pid) {
                self.handle_game_started(&profile_id).await;
                if mods::active_for(&self.app, &profile_id, profile) {
                    let message = format!(
                        "{display_name} was already running, so mods were not loaded. Close it and start it from Peebify to play with mods."
                    );
                    log::warn!("mods: {message}");
                    self.emit_game_event(
                        "mods-load-failed",
                        json!({ "gameId": profile_id, "error": "The game was already running.", "message": message }),
                    )
                    .await;
                }
            }
            return ok_with(json!({ "viaSteam": false }));
        }

        let shaders = self.app.backend().shaders.clone();
        shaders.before_launch(&profile_id).await;

        let publisher = manifest::publisher(profile);
        let extras = Extras::read(&self.config(), &profile_id);
        let unity = game_profiles::is_unity(profile);
        let (executable_path, mut launch_args) = game_profiles::resolve_launch(&install_root, profile);
        launch_args.extend(self.graphics_api_args(&profile_id, profile));
        launch_args.extend(publisher.launch_args(&self.app, profile, &install_root));
        launch_args.extend(extras.display_args(unity));
        if let Value::String(custom) = self.config().get(&format!("games.{profile_id}.launchArgs"))
        {
            launch_args.extend(split_launch_args(&custom));
        }

        if !executable_path.exists() {
            log::error!("Game executable not found at {}", executable_path.display());
            return err_response("Game executable not found. Run a full repair from Settings.");
        }

        let args_suffix = if launch_args.is_empty() {
            String::new()
        } else {
            format!(" {}", launch_args.join(" "))
        };

        let custom_launcher = self.custom_launcher(&profile_id);
        let via_steam = match custom_launcher {
            Some(_) => None,
            None => self.steam_launch_target(&profile_id, &install_root, profile),
        };
        if let Some(refusal) = publisher.launch_refusal(&self.app, profile, &install_root, via_steam.is_some()) {
            return err_response(refusal);
        }
        let (readied, root) = (Arc::clone(&publisher), install_root.clone());
        let _ = host::spawn_blocking(move || readied.before_launch(profile, &root)).await;
        if let Some(command) = &extras.before {
            run_before(&profile_id, command, &install_root, &executable_path).await;
        }
        let unity = unity && custom_launcher.is_none();
        if unity && extras.windowed() {
            write_display(&publisher, profile, &extras);
        }
        if fps_unlock::raises_setting(&self.app, &profile_id, profile) {
            let (publisher, root) = (Arc::clone(&publisher), install_root.clone());
            let raised = host::spawn_blocking(move || publisher.set_frame_rate(profile, &root))
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            if let Err(e) = raised {
                fps_unlock::report_failure(&self.app, &profile_id, &e);
            }
        }
        let steam_launch = via_steam.is_some();
        let loader_wait = if custom_launcher.is_some() {
            CUSTOM_LAUNCH_CONFIRM_TIMEOUT
        } else if via_steam.is_some() {
            STEAM_LAUNCH_CONFIRM_TIMEOUT
        } else {
            LAUNCH_CONFIRM_TIMEOUT
        };
        let steam_copy = steam::detect(&install_root, profile).is_some();
        let parent_launch = match game_profiles::launch_parent(profile) {
            Some(name) if custom_launcher.is_none() && via_steam.is_none() && !steam_copy => {
                match through_launch_parent(&self.app, profile, name, &executable_path, &launch_args).await {
                    Ok(launch) => Some(launch),
                    Err(e) => {
                        log::error!("Could not prepare the launch parent for {profile_id}: {e}");
                        return err_response(format!("{display_name} couldn't be started: {e}"));
                    }
                }
            }
            _ => None,
        };
        let front_end_launch = match game_profiles::front_end(profile, &executable_path) {
            Some(front_end)
                if custom_launcher.is_none() && via_steam.is_none() && !steam_copy && parent_launch.is_none() =>
            {
                let (root, args) = (&install_root, &launch_args);
                match through_front_end(&self.app, profile, &front_end, root, &executable_path, args) {
                    Ok(launch) => Some(launch),
                    Err(e) => {
                        log::error!("Could not prepare the official launcher for {profile_id}: {e}");
                        return err_response(format!("{display_name} couldn't be started: {e}"));
                    }
                }
            }
            _ => None,
        };

        let mut mods_armed = false;
        if mods::active_for(&self.app, &profile_id, profile) {
            let state = self.app.backend();
            let root = xxmi::root(&state.config, &state.user_data);
            mods::files::log_launch_state(&self.app, &profile_id, profile);
            if mods::take_update_notice(&self.app, &profile_id) {
                self.emit_game_event("mods-notice", json!({ "gameId": profile_id, "kind": "gameUpdated" })).await;
            }

            let adjusted = {
                let (config, game_id) = (state.config.clone(), profile_id.clone());
                let (root_dir, exe) = (install_root.clone(), executable_path.clone());
                host::spawn_blocking(move || {
                    crate::backend::mods::game_settings::apply(profile, &config, &game_id, &root_dir, &exe)
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
            };
            if let Err(e) = adjusted {
                log::warn!("mods: could not adjust {profile_id}'s game settings: {e}");
                let message = format!("{display_name} is starting with its own settings, so some mods may not look right. {e}");
                self.emit_game_event(
                    "mods-notice",
                    json!({ "gameId": profile_id, "kind": "settings", "message": message }),
                )
                .await;
            }

            if custom_launcher.is_some() && !game_profiles::mod_force_dx11_args(profile).is_empty() {
                log::warn!("mods: {profile_id} needs DX11 for mods, which its custom launcher isn't told");
                self.emit_game_event("mods-notice", json!({ "gameId": profile_id, "kind": "customLauncher" }))
                    .await;
            }

            match xxmi::prepare_and_spawn(&self.app, &root, &install_root, profile, loader_wait).await {
                Ok(()) => mods_armed = true,
                Err(e) => {
                    log::error!("Mod loader failed to start for {profile_id}: {e}");
                    self.emit_game_event(
                        "mods-load-failed",
                        json!({ "gameId": profile_id, "error": e }),
                    )
                    .await;
                }
            }
        }

        let unlock = match via_steam {
            Some(_) => None,
            None => match fps_unlock::prepare(
                &self.app,
                &profile_id,
                profile,
                &executable_path,
                &launch_args,
                custom_launcher
                    .is_some()
                    .then(|| (game_profiles::client_process_name(profile), install_root.as_path())),
            ) {
                Ok(prepared) => prepared,
                Err(e) => {
                    fps_unlock::report_failure(&self.app, &profile_id, &e);
                    None
                }
            },
        };
        let mut unlocked = unlock.is_some();
        let via_helper = custom_launcher.is_none() && via_steam.is_none() && unlocked;

        let through_shim = unlock.is_none() && (parent_launch.is_some() || front_end_launch.is_some());
        let layer_armed = crate::backend::shaders::recorder::prepare(
            &self.app,
            &profile_id,
            &crate::backend::shaders::status::game_dir(&self.app, &profile_id),
            &install_root,
            mods_armed,
            through_shim,
        )
        .await;
        let record_env = crate::backend::shaders::recorder::launch_env(&profile_id, layer_armed);
        let env = EnvGuard::set(&extras.env);
        let child = match custom_launcher {
            Some(launcher) => {
                if let Some(unlock) = &unlock {
                    log::info!(
                        "Starting the FPS unlocker first so it can attach once the game appears"
                    );
                    if let Err(e) = process::launch_game_via_shell(
                        &unlock.helper,
                        &unlock.arguments,
                        unlock.helper.parent(),
                    )
                    .await
                    {
                        let reason = if e.declined {
                            FPS_PROMPT_DECLINED.to_string()
                        } else {
                            e.message
                        };
                        fps_unlock::end_session(&self.app, &profile_id);
                        fps_unlock::report_failure(&self.app, &profile_id, &reason);
                        unlocked = false;
                    }
                }
                let launcher_args = match self.config().get(&format!("games.{profile_id}.customLauncherArgs")) {
                    Value::String(text) => split_launch_args(&text),
                    _ => Vec::new(),
                };
                log::info!(
                    "Handing the launch to {}{}, which starts the game itself{}",
                    launcher.display(),
                    if launcher_args.is_empty() {
                        String::new()
                    } else {
                        format!(" with {}", launcher_args.join(" "))
                    },
                    if launch_args.is_empty() {
                        String::new()
                    } else {
                        format!(" (leaving{args_suffix} behind)")
                    }
                );
                let launched =
                    process::launch_game_via_shell(&launcher, &launcher_args, launcher.parent())
                        .await
                        .map(|()| None);
                launched
            }
            None => match via_steam {
                Some((steam_exe, app_id)) => {
                    log::info!("Launching game through Steam (app {app_id}):{args_suffix}");
                    steam::launch(&steam_exe, &app_id, &launch_args)
                        .await
                        .map(Some)
                        .map_err(|message| process::SpawnError {
                            declined: false,
                            message,
                        })
                }
                None => match (unlock, parent_launch, front_end_launch) {
                    (Some(unlock), _, _) => {
                        log::info!(
                            "Launching game through the FPS unlocker: {}{args_suffix}",
                            executable_path.display()
                        );
                        process::launch_game_via_shell(
                            &unlock.helper,
                            &unlock.arguments,
                            executable_path.parent(),
                        )
                        .await
                        .map(|()| None)
                    }
                    (None, Some(parent_launch), _) => {
                        log::info!(
                            "Launching game under its publisher's launcher: {}{args_suffix}",
                            executable_path.display()
                        );
                        process::launch_game_via_shell(
                            &parent_launch.helper,
                            &with_env(&record_env, &parent_launch.arguments),
                            executable_path.parent(),
                        )
                        .await
                        .map(|()| None)
                    }
                    (None, None, Some(front_end_launch)) => {
                        log::info!(
                            "Launching game through its official launcher, kept out of sight: {}{args_suffix}",
                            executable_path.display()
                        );
                        process::launch_game_via_shell(
                            &front_end_launch.helper,
                            &with_env(&record_env, &front_end_launch.arguments),
                            executable_path.parent(),
                        )
                        .await
                        .map(|()| None)
                    }
                    (None, None, None) => {
                        log::info!("Launching game from: {}{args_suffix}", executable_path.display());
                        process::launch_game_via_shell(
                            &executable_path,
                            &launch_args,
                            executable_path.parent(),
                        )
                        .await
                        .map(|()| None)
                    }
                },
            },
        };
        drop(env);
        let child = match child {
            Ok(child) => child,
            Err(e) => {
                log::error!(
                    "Failed to launch game ({profile_id}): {}{}",
                    e.message,
                    if e.declined { " (permission prompt declined)" } else { "" }
                );
                if unlocked {
                    fps_unlock::end_session(&self.app, &profile_id);
                }
                crate::backend::shaders::recorder::cancel(&profile_id);
                if mods_armed {
                    xxmi::forget_in_game(&self.app, &profile_id);
                    if !self.has_other_session(&profile_id) {
                        xxmi::kill_orphan_loader().await;
                    }
                }
                return err_response(launch_error(&display_name, &e, via_helper));
            }
        };

        if mods_armed {
            xxmi::handed_off(&profile_id);
        }
        if extras.needs_watch(unity) {
            let armed = Armed { extras, unity, install_dir: install_root.clone(), game_exe: executable_path.clone() };
            self.arm_extras(&profile_id, armed);
        }
        self.begin_launch(&profile_id, proc_name, child, loader_wait, steam_launch);
        if unlocked {
            fps_unlock::watch(&self.app, &profile_id);
        }
        ok_with(json!({ "viaSteam": steam_launch }))
    }

    // Returns the user's custom launcher, warning and starting the game directly when it is missing.
    fn custom_launcher(&self, profile_id: &str) -> Option<PathBuf> {
        let Value::String(configured) = self
            .config()
            .get(&format!("games.{profile_id}.customLauncher"))
        else {
            return None;
        };
        let trimmed = configured.trim();
        if trimmed.is_empty() {
            return None;
        }

        let path = PathBuf::from(trimmed);
        if path.is_file() {
            return Some(path);
        }

        log::warn!(
            "{profile_id}: the custom launcher {trimmed} is missing, starting the game directly"
        );
        let _ = self.app.emit(
            "custom-launcher-missing",
            json!({ "gameId": profile_id, "path": trimmed }),
        );
        None
    }

    // Returns Steam and the app id when a Steam copy should launch through Steam.
    fn steam_launch_target(
        &self,
        profile_id: &str,
        install_root: &Path,
        profile: &Value,
    ) -> Option<(PathBuf, String)> {
        if self
            .config()
            .get(&format!("games.{profile_id}.launchViaSteam"))
            == Value::Bool(false)
        {
            if let Some((app_id, signal)) = steam::detect_signal(install_root, profile) {
                log::info!(
                    "{profile_id}: Steam copy detected (app {app_id} via {signal}) but \
                     launchViaSteam is off, launching directly"
                );
            }
            return None;
        }
        let (app_id, signal) = steam::detect_signal(install_root, profile)?;
        log::info!("{profile_id}: Steam copy detected (app {app_id} via {signal})");
        match steam::steam_exe() {
            Some(exe) => Some((exe, app_id)),
            None => {
                log::warn!(
                    "{profile_id} is the Steam build (app {app_id}) but steam.exe could not be \
                     found — launching the game directly, without the Steam overlay."
                );
                None
            }
        }
    }

    // Starts watching for a launched game's process, keeping a session that already runs.
    fn begin_launch(
        self: &Arc<Self>,
        game_id: &str,
        proc_name: String,
        child: Option<Child>,
        confirm_timeout: Duration,
        via_steam: bool,
    ) {
        {
            let mut monitor = self.monitor.lock();
            if monitor
                .sessions
                .get(game_id)
                .is_some_and(GameSession::is_running)
            {
                log::info!("{game_id} is already being watched, keeping that session");
                return;
            }
            log::info!("Watching for {game_id} process ({proc_name})");
            monitor.sessions.insert(
                game_id.to_string(),
                GameSession {
                    launch_deadline: child.is_none().then(|| Instant::now() + confirm_timeout),
                    via_steam,
                    handed_off: child.is_none(),
                    ..GameSession::new(proc_name)
                },
            );
            self.ensure_ticker(&mut monitor);
        }
        if let Some(child) = child {
            self.watch_launch_handoff(game_id, child, confirm_timeout, via_steam);
        }
    }

    // Tracks a game already running outside Peebify, returning false if it is already tracked.
    fn adopt_running(self: &Arc<Self>, game_id: &str, proc_name: String, pid: u32) -> bool {
        let mut monitor = self.monitor.lock();
        if monitor
            .sessions
            .get(game_id)
            .is_some_and(GameSession::is_running)
        {
            return false;
        }
        let now_ms = chrono::Utc::now().timestamp_millis();
        monitor.sessions.insert(
            game_id.to_string(),
            GameSession {
                pid: Some(pid),
                started_at: Some(now_ms),
                last_seen_ms: now_ms,
                ..GameSession::new(proc_name)
            },
        );
        self.ensure_ticker(&mut monitor);
        true
    }

    // Tells whether the game's last update stopped before it finished.
    pub fn update_left_unfinished(&self, game_id: &str) -> bool {
        self.config()
            .get(&crate::backend::downloads::commands::update_incomplete_key(game_id))
            .as_bool()
            == Some(true)
    }

    // Starts the process watch ticker if it is not running, else asks it to look right away.
    fn ensure_ticker(self: &Arc<Self>, monitor: &mut Monitor) {
        if monitor.task.is_some() {
            check_now();
            return;
        }
        log::info!("Starting game process monitoring");
        let me = Arc::clone(self);
        monitor.task = Some(host::spawn(async move {
            loop {
                if !me.check_game_processes().await {
                    log::info!("Stopped game process monitoring");
                    break;
                }
                rest(me.next_check()).await;
            }
        }));
    }

    // Waits for the shell hand off and sets how long the game has to appear after it.
    fn watch_launch_handoff(
        self: &Arc<Self>,
        game_id: &str,
        mut child: Child,
        confirm_timeout: Duration,
        via_steam: bool,
    ) {
        let me = Arc::clone(self);
        let game_id = game_id.to_string();
        let spawned = Instant::now();
        host::spawn(async move {
            let handed_off = match tokio::time::timeout(LAUNCH_HANDOFF_MAX_WAIT, child.wait()).await
            {
                Ok(Ok(status)) if !status.success() => {
                    log::warn!("Shell hand-off for {game_id} failed ({status})");
                    false
                }
                _ => true,
            };
            let deadline =
                handoff_deadline(spawned, Instant::now(), handed_off, confirm_timeout, via_steam);
            if let Some(session) = me.monitor.lock().sessions.get_mut(&game_id) {
                if !session.is_running() && !session.passive {
                    session.launch_deadline = Some(deadline);
                    session.handed_off = handed_off;
                }
            }
        });
    }
}

// Puts environment values after the shim's job name and before its arguments, which sets them for the game alone.
fn with_env(env: &[(String, String)], arguments: &[String]) -> Vec<String> {
    let env = env.iter().flat_map(|(name, value)| ["--env".to_string(), format!("{name}={value}")]);
    let (job, rest) = arguments.split_at(arguments.len().min(1));
    job.iter().cloned().chain(env).chain(rest.iter().cloned()).collect()
}

// Builds the launch shim call that starts the game under its publisher's launcher.
async fn through_launch_parent(
    app: &App,
    profile: &Value,
    parent_name: &str,
    executable: &Path,
    game_arguments: &[String],
) -> Result<fps_unlock::Launch, String> {
    let shim = fs_util::resource(LAUNCH_SHIM).ok_or("The launch shim is missing from this install.")?;
    let (user_data, log_path) = {
        let state = app.backend();
        (state.user_data.clone(), state.logs_dir.join("launch-shim.log"))
    };
    let parent = crate::backend::games::hypergryph::launch_parent(&user_data, profile, parent_name).await?;
    let elevated = |path: &Path| process::resolve_subst(path).to_string_lossy().to_string();
    let mut arguments = vec![
        peebify_helpers::common::MODE_SHIM.to_string(),
        "--parent".to_string(),
        elevated(&parent),
        "--game".to_string(),
        elevated(executable),
        "--log".to_string(),
        elevated(&log_path),
    ];
    arguments.push("--".to_string());
    arguments.extend(game_arguments.iter().cloned());
    Ok(fps_unlock::Launch { helper: process::resolve_subst(&shim), arguments })
}

// Builds the launch shim call that drives the game's official launcher out of sight.
fn through_front_end(
    app: &App,
    profile: &Value,
    front_end: &game_profiles::FrontEnd,
    install_root: &Path,
    executable: &Path,
    game_arguments: &[String],
) -> Result<fps_unlock::Launch, String> {
    let shim = fs_util::resource(LAUNCH_SHIM).ok_or("The launch shim is missing from this install.")?;
    let log_path = app.backend().logs_dir.join("launch-shim.log");
    let ready_log = front_end.ready_log.iter().fold(install_root.to_path_buf(), |path, part| path.join(part));
    let elevated = |path: &Path| process::resolve_subst(path).to_string_lossy().to_string();
    let mut arguments = vec![
        peebify_helpers::common::MODE_SHIM.to_string(),
        "--front-end".to_string(),
        elevated(executable),
        "--client".to_string(),
        game_profiles::client_process_name(profile).to_string(),
        "--ready-log".to_string(),
        elevated(&ready_log),
        "--ready-line".to_string(),
        front_end.ready_line.clone(),
        "--button".to_string(),
        front_end.button.clone(),
        "--log".to_string(),
        elevated(&log_path),
    ];
    arguments.push("--".to_string());
    arguments.extend(game_arguments.iter().cloned());
    Ok(fps_unlock::Launch { helper: process::resolve_subst(&shim), arguments })
}

// Returns the launch failure message, naming the FPS unlocker when its prompt was declined.
fn launch_error(display_name: &str, error: &process::SpawnError, via_helper: bool) -> String {
    match (error.declined, via_helper) {
        (true, true) => format!(
            "You declined the Windows prompt for the FPS unlocker, so {display_name} didn't start."
        ),
        (true, false) => format!("You declined the Windows prompt, so {display_name} didn't start."),
        (false, _) => format!("Failed to launch: {}", error.message),
    }
}

// Returns when a launch counts as failed, capping Steam starts at the hand off limit.
fn handoff_deadline(
    spawned: Instant,
    now: Instant,
    handed_off: bool,
    confirm_timeout: Duration,
    via_steam: bool,
) -> Instant {
    let deadline = now
        + if handed_off {
            confirm_timeout
        } else {
            LAUNCH_FAILED_GRACE
        };
    if via_steam {
        deadline.min(spawned + LAUNCH_HANDOFF_MAX_WAIT)
    } else {
        deadline
    }
}

// Splits custom launch arguments on spaces, keeping quoted parts together.
pub(in crate::backend) fn split_launch_args(input: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for c in input.chars() {
        match c {
            '"' => in_quotes = !in_quotes,
            c if c.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    args.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}

// ------------ Launch Extras ------------
// The per-game additions to a launch: environment values, commands before the start and after the exit, a higher
// priority, and for Unity games a window size and borderless mode written again once the game has started.

const BEFORE_LAUNCH_WAIT: Duration = Duration::from_secs(60);
const DISPLAY_REAPPLY_DELAY: Duration = Duration::from_secs(20);
const SIZE_RANGE: std::ops::RangeInclusive<u32> = 320..=16384;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Extras {
    pub(super) env: Vec<(String, String)>,
    pub(super) before: Option<String>,
    pub(super) after: Option<String>,
    pub(super) high_priority: bool,
    pub(super) size: Option<(u32, u32)>,
    pub(super) borderless: bool,
}

#[derive(Clone, Debug)]
pub(super) struct Armed {
    pub(super) extras: Extras,
    pub(super) unity: bool,
    pub(super) install_dir: PathBuf,
    pub(super) game_exe: PathBuf,
}

impl Extras {
    // Reads the game's launch extras from the config, skipping empty or unreadable values.
    pub(super) fn read(config: &LauncherConfig, game_id: &str) -> Extras {
        let value = |key: &str| config.get(&format!("games.{game_id}.{key}"));
        let text = |key: &str| match value(key) {
            Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
            _ => None,
        };
        let on = |key: &str| matches!(value(key), Value::Bool(true)) || value(key) == Value::String("true".into());
        Extras {
            env: text("launchEnv").map(|text| parse_env(&text)).unwrap_or_default(),
            before: text("beforeLaunch"),
            after: text("afterExit"),
            high_priority: on("highPriority"),
            size: text("resolution").and_then(|text| parse_size(&text)),
            borderless: on("borderless"),
        }
    }

    // Tells whether the game should start in a window rather than full screen.
    pub(super) fn windowed(&self) -> bool {
        self.size.is_some() || self.borderless
    }

    // Returns the Unity arguments for the chosen window size and mode, none for other engines.
    pub(super) fn display_args(&self, unity: bool) -> Vec<String> {
        if !unity || !self.windowed() {
            return Vec::new();
        }
        let mut args = Vec::new();
        if let Some((width, height)) = self.size {
            args.extend(["-screen-width".to_string(), width.to_string(), "-screen-height".to_string(), height.to_string()]);
        }
        if self.borderless {
            args.push("-popupwindow".to_string());
        }
        args.extend(["-screen-fullscreen".to_string(), "0".to_string()]);
        args
    }

    // Tells whether anything has to happen once the game runs or after it exits.
    pub(super) fn needs_watch(&self, unity: bool) -> bool {
        self.after.is_some() || self.high_priority || (unity && self.windowed())
    }
}

// Reads KEY=VALUE pairs split like launch arguments, dropping any Windows would refuse.
pub(super) fn parse_env(text: &str) -> Vec<(String, String)> {
    split_launch_args(text)
        .into_iter()
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            let key = key.trim();
            let usable = !key.is_empty() && !key.contains(['=', '\0']) && !value.contains('\0');
            usable.then(|| (key.to_string(), value.to_string()))
        })
        .collect()
}

// Reads a window size written as width x height, or nothing when it is not a sensible size.
pub(super) fn parse_size(text: &str) -> Option<(u32, u32)> {
    let lowered = text.to_lowercase();
    let (width, height) = lowered.split_once(['x', '×', '*'])?;
    let (width, height) = (width.trim().parse().ok()?, height.trim().parse().ok()?);
    (SIZE_RANGE.contains(&width) && SIZE_RANGE.contains(&height)).then_some((width, height))
}

// Replaces the install folder and game executable placeholders in a command.
pub(super) fn expand(command: &str, install_dir: &Path, game_exe: &Path) -> String {
    command
        .replace("%install_dir%", &install_dir.to_string_lossy())
        .replace("%game_exe%", &game_exe.to_string_lossy())
}

// Starts a command through the Windows command processor with no window, in the install folder.
fn spawn_hidden(command: &str, install_dir: &Path) -> std::io::Result<tokio::process::Child> {
    let shell = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
    let mut cmd = tokio::process::Command::new(shell);
    cmd.raw_arg(format!("/d /s /c \"{command}\""))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW);
    if install_dir.is_dir() {
        cmd.current_dir(install_dir);
    }
    cmd.spawn()
}

// Runs the before-launch command and waits up to a minute for it, starting the game either way.
pub(super) async fn run_before(game_id: &str, command: &str, install_dir: &Path, game_exe: &Path) {
    let expanded = expand(command, install_dir, game_exe);
    log::info!("{game_id}: running the before-launch command");
    match spawn_hidden(&expanded, install_dir) {
        Ok(mut child) => match tokio::time::timeout(BEFORE_LAUNCH_WAIT, child.wait()).await {
            Ok(Ok(status)) => log::info!("{game_id}: the before-launch command finished ({status})"),
            Ok(Err(e)) => log::warn!("{game_id}: could not wait for the before-launch command: {e}"),
            Err(_) => log::warn!(
                "{game_id}: the before-launch command still runs after {} s, so the game starts anyway",
                BEFORE_LAUNCH_WAIT.as_secs()
            ),
        },
        Err(e) => log::warn!("{game_id}: the before-launch command could not start: {e}"),
    }
}

// Raises a running game to above normal priority, telling whether Windows allowed it.
fn raise_priority(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, SetPriorityClass, ABOVE_NORMAL_PRIORITY_CLASS, PROCESS_SET_INFORMATION,
    };
    let handle = unsafe { OpenProcess(PROCESS_SET_INFORMATION, 0, pid) };
    if handle.is_null() {
        return false;
    }
    let raised = unsafe { SetPriorityClass(handle, ABOVE_NORMAL_PRIORITY_CLASS) } != 0;
    unsafe { CloseHandle(handle) };
    raised
}

pub(super) struct EnvGuard(Vec<(String, Option<std::ffi::OsString>)>);

impl EnvGuard {
    // Sets the game's environment values on the launcher for the start, so the game inherits them.
    pub(super) fn set(env: &[(String, String)]) -> EnvGuard {
        let saved = env
            .iter()
            .map(|(key, value)| {
                let before = std::env::var_os(key);
                std::env::set_var(key, value);
                (key.clone(), before)
            })
            .collect();
        EnvGuard(saved)
    }
}

impl Drop for EnvGuard {
    // Puts the launcher's own environment values back.
    fn drop(&mut self) {
        for (key, before) in self.0.drain(..).rev() {
            match before {
                Some(value) => std::env::set_var(&key, value),
                None => std::env::remove_var(&key),
            }
        }
    }
}

impl GameManager {
    // Keeps a launch's extras until the game starts and exits.
    pub(super) fn arm_extras(&self, game_id: &str, armed: Armed) {
        self.armed.lock().insert(game_id.to_string(), armed);
    }

    // Raises the game's priority and writes its window settings again a little after it starts.
    pub(super) fn extras_started(&self, game_id: &str, pid: Option<u32>) {
        let Some(armed) = self.armed.lock().get(game_id).cloned() else {
            return;
        };
        if armed.extras.high_priority {
            match pid {
                Some(pid) if raise_priority(pid) => log::info!("{game_id}: raised to above normal priority"),
                _ => log::warn!("{game_id}: Windows did not let Peebify raise its priority (it may run as administrator)"),
            }
        }
        if armed.unity && armed.extras.windowed() {
            let (profile, size) = (game_profiles::profile(game_id), armed.extras.size);
            host::spawn(async move {
                tokio::time::sleep(DISPLAY_REAPPLY_DELAY).await;
                let written = host::spawn_blocking(move || manifest::publisher(profile).set_display(profile, size, true));
                if let Ok(Err(e)) = written.await {
                    log::warn!("{}: could not write the window settings again: {e}", game_profiles::profile_id(profile));
                }
            });
        }
    }

    // Runs the game's after-exit command, with no window and without waiting for it.
    pub(super) fn extras_stopped(&self, game_id: &str) {
        let Some(armed) = self.armed.lock().remove(game_id) else {
            return;
        };
        let Some(command) = &armed.extras.after else {
            return;
        };
        log::info!("{game_id}: running the after-exit command");
        if let Err(e) = spawn_hidden(&expand(command, &armed.install_dir, &armed.game_exe), &armed.install_dir) {
            log::warn!("{game_id}: the after-exit command could not start: {e}");
        }
    }

    // Forgets a launch's extras when the game never started.
    pub(super) fn drop_extras(&self, game_id: &str) {
        self.armed.lock().remove(game_id);
    }
}

// Writes the window settings into the game's own settings before a start, logging when it cannot.
pub(super) fn write_display(publisher: &Arc<dyn manifest::Publisher>, profile: &Value, extras: &Extras) {
    if let Err(e) = publisher.set_display(profile, extras.size, true) {
        log::warn!("{}: could not write the window settings: {e}", game_profiles::profile_id(profile));
    }
}

// ------------ Process Watching ------------
// A ticker that notices when a game starts, stops or restarts itself, and picks up games that were already running when
// Peebify opened. It checks every second while a game launches or is missing, and rests while Windows waits on it.

// ------------ Waiting For A Game To End ------------
// While a running game's pid is known, Windows says the moment its process ends, so the ticker can rest between name
// checks. A process that cannot be waited on is checked every second.

static CHECK_NOW: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub(super) struct ProcessWait {
    pub(super) pid: u32,
    process: isize,
    wait: isize,
    ended_ms: Box<AtomicI64>,
}

// Records when the watched process ended and wakes the ticker, called by Windows.
unsafe extern "system" fn process_ended(context: *mut core::ffi::c_void, _timed_out: bool) {
    let ended = unsafe { &*(context as *const AtomicI64) };
    ended.store(chrono::Utc::now().timestamp_millis(), Ordering::SeqCst);
    CHECK_NOW.notify_one();
}

impl ProcessWait {
    // Asks Windows to signal when the process ends, or returns nothing if it cannot be waited on.
    pub(super) fn start(pid: u32) -> Option<Self> {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, RegisterWaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE, WT_EXECUTEONLYONCE,
        };
        let process = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
        if process.is_null() {
            return None;
        }
        let ended_ms = Box::new(AtomicI64::new(0));
        let context = std::ptr::from_ref::<AtomicI64>(&*ended_ms).cast::<core::ffi::c_void>();
        let mut wait = std::ptr::null_mut();
        let registered = unsafe {
            RegisterWaitForSingleObject(&mut wait, process, Some(process_ended), context, INFINITE, WT_EXECUTEONLYONCE)
        };
        if registered == 0 {
            unsafe { CloseHandle(process) };
            return None;
        }
        Some(Self { pid, process: process as isize, wait: wait as isize, ended_ms })
    }

    // Returns when the watched process ended, or nothing while it still runs.
    pub(super) fn ended_ms(&self) -> Option<i64> {
        Some(self.ended_ms.load(Ordering::SeqCst)).filter(|ms| *ms > 0)
    }
}

impl Drop for ProcessWait {
    // Stops waiting on the process and closes its handle.
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Threading::UnregisterWaitEx;
        unsafe {
            UnregisterWaitEx(self.wait as _, INVALID_HANDLE_VALUE);
            CloseHandle(self.process as _);
        }
    }
}

// Wakes the process watch ticker so it looks right away.
pub(super) fn check_now() {
    CHECK_NOW.notify_one();
}

// Sleeps until the next check is due or something asks for one sooner.
pub(super) async fn rest(wait: Duration) {
    let _ = tokio::time::timeout(wait, CHECK_NOW.notified()).await;
}

impl GameManager {
    // Looks for every watched game's process once, returning false when nothing is left to watch.
    pub(super) async fn check_game_processes(self: &Arc<Self>) -> bool {
        struct Probe {
            game_id: String,
            proc_name: String,
            by_name: bool,
            via_steam: bool,
            missing: bool,
        }

        let probes: Vec<Probe> = {
            let mut monitor = self.monitor.lock();
            if monitor.sessions.is_empty() {
                monitor.task = None;
                return false;
            }
            let now = Instant::now();
            monitor
                .sessions
                .iter_mut()
                .filter_map(|(game_id, session)| {
                    if !session.probe_due(now) {
                        return None;
                    }
                    let ended = session.end_watch.as_ref().and_then(ProcessWait::ended_ms);
                    if let Some(ended) = ended {
                        session.last_seen_ms = session.last_seen_ms.max(ended);
                    }
                    let pid_alive = session.is_running()
                        && ended.is_none()
                        && session.pid.is_some_and(process::is_pid_alive);
                    let reconfirm_due =
                        session.last_pid_reconfirm.elapsed() >= PID_RECONFIRM_INTERVAL;
                    Some(Probe {
                        game_id: game_id.clone(),
                        proc_name: session.proc_name.clone(),
                        by_name: !pid_alive || reconfirm_due,
                        via_steam: session.via_steam,
                        missing: session.missing_since.is_some(),
                    })
                })
                .collect()
        };
        let held: Vec<String> = probes
            .iter()
            .filter(|probe| probe.missing)
            .map(|probe| probe.game_id.clone())
            .collect();
        self.playtime.tick_holding(&held);

        let names: Vec<String> = probes
            .iter()
            .filter(|probe| probe.by_name)
            .map(|probe| probe.proc_name.clone())
            .collect();
        let Some(found) = process::pids_by_name(&names).await else {
            return true;
        };

        for probe in probes {
            let (seen, pid) = if probe.by_name {
                match found.get(&probe.proc_name.to_lowercase()) {
                    Some(&pid) => (true, Some(pid)),
                    None => (false, None),
                }
            } else {
                (true, None)
            };
            match self.apply_probe(&probe.game_id, seen, pid, probe.by_name) {
                Transition::Started => self.handle_game_started(&probe.game_id).await,
                Transition::Stopped {
                    duration_ms,
                    ended_ms,
                } => {
                    self.handle_game_stopped(&probe.game_id, duration_ms, ended_ms)
                        .await
                }
                Transition::LaunchFailed => {
                    self.handle_launch_failed(&probe.game_id, probe.via_steam)
                        .await
                }
                Transition::SteamStillStarting => {
                    self.handle_steam_still_starting(&probe.game_id).await
                }
                Transition::WatchExpired => {
                    log::info!("Stopped waiting for Steam to start {}", probe.game_id);
                    self.drop_extras(&probe.game_id);
                }
                Transition::None => {}
            }
        }
        true
    }

    // Returns the shortest wait any watched game needs before the next check.
    pub(super) fn next_check(&self) -> Duration {
        let mut monitor = self.monitor.lock();
        monitor.sessions.values_mut().map(GameSession::next_check).min().unwrap_or(PROCESS_MONITOR_INTERVAL)
    }

    // Applies one look to a game's session, ending it when stopped and noting a new process.
    fn apply_probe(
        &self,
        game_id: &str,
        seen: bool,
        pid: Option<u32>,
        by_name: bool,
    ) -> Transition {
        let now_ms = chrono::Utc::now().timestamp_millis();
        let mut monitor = self.monitor.lock();
        let Some(session) = monitor.sessions.get_mut(game_id) else {
            return Transition::None;
        };
        let before = session.pid;
        let transition = fold_probe(session, seen, pid, by_name, now_ms, Instant::now());
        let moved = session
            .pid
            .filter(|now| session.is_running() && before != Some(*now));
        if matches!(
            transition,
            Transition::Stopped { .. } | Transition::LaunchFailed | Transition::WatchExpired
        ) {
            monitor.sessions.remove(game_id);
        }
        drop(monitor);
        if let (Transition::None, Some(pid)) = (&transition, moved) {
            self.note_game_process(game_id, pid);
            if before.is_none_or(|old| !process::is_pid_alive(old)) {
                self.note_restart(game_id);
            }
        }
        transition
    }

    // Warns the user when a restarted game lost its mods or FPS unlocker.
    fn note_restart(&self, game_id: &str) {
        let mods = xxmi::loaded_in_game(game_id) && !xxmi::loader_active_for(game_id);
        let fps = fps_unlock::holding(game_id);
        if !mods && !fps {
            return;
        }
        log::warn!("{game_id} restarted itself, so it runs without {}", restart_losses(mods, fps));
        if mods {
            xxmi::forget_in_game(&self.app, game_id);
        }
        if fps {
            fps_unlock::end_session(&self.app, game_id);
        }
        let _ = self.app.emit("mods-notice", json!({ "gameId": game_id, "kind": "restarted", "mods": mods, "fps": fps }));
    }

    // Tells playtime which process the game now runs as and when it started.
    fn note_game_process(&self, game_id: &str, pid: u32) {
        let created_ms = process_identity(pid).map(|id| id.created_ms);
        if created_ms.is_none() {
            log::debug!("Could not read when {game_id}'s process (pid {pid}) started");
        }
        self.playtime.set_process(game_id, pid, created_ms);
    }

    // Starts playtime and tells the overlay, shaders, tray and UI that a game is running.
    pub(super) async fn handle_game_started(self: &Arc<Self>, game_id: &str) {
        let pid = self.running_pid(game_id);
        log::info!(
            "Game process started ({game_id}, pid {}, also running: {})",
            pid.map_or_else(|| "unknown".to_string(), |p| p.to_string()),
            describe_games(&self.other_running_games(game_id))
        );

        let proc_name = self
            .monitor
            .lock()
            .sessions
            .get(game_id)
            .map(|session| session.proc_name.clone())
            .unwrap_or_default();
        self.playtime.start_tracking(game_id, &proc_name);
        if let Some(pid) = pid {
            self.note_game_process(game_id, pid);
        }
        self.extras_started(game_id, pid);
        crate::backend::library::discord::refresh(&self.app);
        self.emit_game_event("game-started", json!({ "gameId": game_id, "pid": pid }))
            .await;
        let state = self.app.backend();
        crate::backend::system::http::shared_transfer().set_playing(true);
        state.overlay.on_game_started(game_id, pid);
        state.shaders.on_game_started(game_id, pid);
        state.window.update_tray_menu();
        state.window.perform_launch_action();
        crate::backend::system::window::rest_while_playing(&self.app);
    }

    // Ends a game's session, saving playtime and tidying helpers, and reopens the window when all are closed.
    async fn handle_game_stopped(
        self: &Arc<Self>,
        game_id: &str,
        session_duration: i64,
        ended_ms: i64,
    ) {
        let session_ms = self
            .playtime
            .stop_tracking_at(&self.app, game_id, ended_ms)
            .unwrap_or(session_duration)
            .max(0);
        log::info!(
            "Game process stopped ({game_id}). Session duration: {}s, active: {}s, still running: {}",
            session_duration / 1000,
            session_ms / 1000,
            describe_games(&self.other_running_games(game_id))
        );

        fps_unlock::end_session(&self.app, game_id);
        xxmi::forget_in_game(&self.app, game_id);
        crate::backend::library::discord::refresh(&self.app);
        self.close_exit_companions(game_id).await;
        self.extras_stopped(game_id);
        self.emit_game_event("game-stopped", json!({ "gameId": game_id }))
            .await;
        self.clear_update_cache(game_id);

        let state = self.app.backend();
        match state.overlay.owner() {
            Some(owner) if owner != game_id && self.is_game_running_id(&owner) => {
                log::info!("overlay: staying on {owner} after {game_id} stopped");
            }
            _ => {
                state.overlay.on_game_stopped();
                if let Some((next, _)) = self.presence_target() {
                    log::info!("overlay: moving from {game_id} to {next}, which is still running");
                    state.overlay.on_game_started(&next, self.running_pid(&next));
                }
            }
        }
        crate::backend::system::http::shared_transfer().set_playing(self.is_any_game_active());
        state.game_updater.on_game_stopped(game_id);
        state.shaders.on_game_stopped(game_id);
        state.window.update_tray_menu();
        if !self.is_any_game_active() {
            state.window.reopen_after_game();
        }

        if !self.is_any_game_active() {
            xxmi::kill_orphan_loader().await;
            crate::backend::mods::xxmi_tools::on_game_stopped(&self.app);
            self.app
                .backend()
                .window
                .exit_if_closed_for_game();
        } else {
            crate::backend::system::window::rest_while_playing(&self.app);
        }
    }

    // Picks up games still running from before Peebify started, closing sessions that cannot resume.
    pub fn resume_open_sessions(self: &Arc<Self>) {
        let leftovers = self.playtime.take_leftovers();
        if leftovers.is_empty() {
            return;
        }
        let me = Arc::clone(self);
        host::spawn(async move {
            let names: Vec<String> = leftovers
                .iter()
                .filter(|session| !session.proc_name.is_empty())
                .map(|session| session.proc_name.clone())
                .collect();
            let found = process::pids_by_name(&names).await.unwrap_or_default();
            let mut adopted = Vec::new();
            for session in leftovers {
                let by_name = found.get(&session.proc_name.to_lowercase()).copied();
                let pid = session.resumable_pid(by_name, process_identity);
                if pid.is_none() && by_name.is_some() {
                    log::info!(
                        "{} is running, but not as the process its open session tracked, so that session ends at its last checkpoint.",
                        session.game_id
                    );
                }
                let adoptable = pid.is_some() && {
                    let mut monitor = me.monitor.lock();
                    if monitor.sessions.contains_key(&session.game_id) {
                        false
                    } else {
                        monitor.sessions.insert(
                            session.game_id.clone(),
                            GameSession {
                                pid,
                                started_at: Some(session.start_ms),
                                last_seen_ms: chrono::Utc::now().timestamp_millis(),
                                ..GameSession::new(session.proc_name.clone())
                            },
                        );
                        me.ensure_ticker(&mut monitor);
                        true
                    }
                };
                if adoptable {
                    let game_id = session.game_id.clone();
                    me.playtime.adopt(session);
                    if let Some(pid) = pid {
                        me.note_game_process(&game_id, pid);
                    }
                    adopted.push(game_id);
                } else {
                    me.playtime.close_leftover(&me.app, &session);
                }
            }
            me.playtime.checkpoint();
            if !adopted.is_empty() {
                me.resume_started(&adopted).await;
            }
        });
    }

    // Tells the UI, overlay and tray about games picked up again after a restart.
    async fn resume_started(self: &Arc<Self>, adopted: &[String]) {
        for game_id in adopted {
            if !self.is_game_running_id(game_id) {
                continue;
            }
            let pid = self.running_pid(game_id);
            log::info!(
                "Game process picked up again after a restart ({game_id}, pid {})",
                pid.map_or_else(|| "unknown".to_string(), |p| p.to_string())
            );
            self.emit_game_event("game-started", json!({ "gameId": game_id, "pid": pid }))
                .await;
        }
        crate::backend::system::window::rest_while_playing(&self.app);
        crate::backend::library::discord::refresh(&self.app);
        let state = self.app.backend();
        if state.overlay.owner().is_none() {
            if let Some((id, _)) = self.presence_target() {
                state.overlay.on_game_started(&id, self.running_pid(&id));
            }
        }
        state.window.update_tray_menu();
    }

    // Returns the ids of the other running games, sorted.
    fn other_running_games(&self, game_id: &str) -> Vec<String> {
        let mut ids: Vec<String> = self
            .monitor
            .lock()
            .sessions
            .iter()
            .filter(|(id, session)| id.as_str() != game_id && session.is_running())
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    // Returns the most recently started running game and when it started.
    pub(crate) fn presence_target(&self) -> Option<(String, i64)> {
        self.monitor
            .lock()
            .sessions
            .iter()
            .filter_map(|(id, s)| s.started_at.map(|t| (id.clone(), t)))
            .max_by_key(|(_, t)| *t)
    }

    // Closes the game's leftover helper processes once it exits, sparing the game itself.
    async fn close_exit_companions(&self, game_id: &str) {
        let profile = game_profiles::profile(game_id);
        let client = game_profiles::client_process_name(profile).to_lowercase();
        let root = match self.config().get(&format!("games.{game_id}.gamePath")) {
            Value::String(s) if !s.is_empty() => PathBuf::from(s),
            _ => {
                log::debug!("{game_id} has no configured game path, so its exit companions stay");
                return;
            }
        };
        for name in game_profiles::exit_companions(profile) {
            if name.to_lowercase() == client {
                continue;
            }
            let closed = process::terminate_by_name_under(&name, &root).await;
            if closed > 0 {
                log::info!("Closed {closed} leftover {name} process(es) after {game_id} exited.");
            }
        }
    }

    // Reports that a launched game never started, with the reason for Steam or a direct start.
    async fn handle_launch_failed(self: &Arc<Self>, game_id: &str, via_steam: bool) {
        log::warn!("Launch of {game_id} never produced a running process");
        self.drop_extras(game_id);
        let reason = if via_steam {
            STEAM_LAUNCH_NEVER_STARTED
        } else {
            LAUNCH_NEVER_STARTED
        };
        let name = game_profiles::display_name(game_profiles::profile(game_id));
        let title = tv("app.launchFailed.title", &[("game", Arg::Text(name.to_string()))]);
        self.announce_stalled_launch(game_id, "game-launch-failed", reason, title).await;
    }

    // Reports that Steam has not started the game yet while it keeps watching for it.
    async fn handle_steam_still_starting(self: &Arc<Self>, game_id: &str) {
        log::warn!(
            "Steam hasn't started {game_id} yet, watching for it for up to {} h",
            STEAM_UPDATE_WATCH_TIMEOUT.as_secs() / 3600
        );
        let name = game_profiles::display_name(game_profiles::profile(game_id));
        self.announce_stalled_launch(
            game_id,
            "game-launch-waiting",
            STEAM_LAUNCH_STILL_WAITING,
            tv("app.launchWaiting.title", &[("game", Arg::Text(name.to_string()))]),
        )
        .await;
    }

    // Undoes a stalled launch's mods, unlocker and recorder and tells the UI and user why.
    async fn announce_stalled_launch(&self, game_id: &str, event: &str, reason: &str, title: String) {
        fps_unlock::end_session(&self.app, game_id);
        xxmi::forget_in_game(&self.app, game_id);
        crate::backend::shaders::recorder::cancel(game_id);
        if !self.is_any_game_active() {
            xxmi::kill_orphan_loader().await;
        }
        self.emit_game_event(event, json!({ "gameId": game_id, "reason": reason }))
            .await;
        let open = platform::open_link("home", Some(game_id));
        platform::notify(&self.app, platform::Toast::new(format!("launch-{game_id}"), title, reason).opens(open));
        self.app.backend().window.update_tray_menu();
    }
}

// Names what a restarted game lost: mods, the FPS unlocker or both.
fn restart_losses(mods: bool, fps: bool) -> &'static str {
    match (mods, fps) {
        (true, true) => "mods and the FPS unlocker",
        (true, false) => "mods",
        _ => "the FPS unlocker",
    }
}

// Folds one look into a session and says whether the game started, stopped or never came.
fn fold_probe(
    session: &mut GameSession,
    seen: bool,
    pid: Option<u32>,
    by_name: bool,
    now_ms: i64,
    now: Instant,
) -> Transition {
    if by_name {
        session.last_pid_reconfirm = now;
        session.pid = pid;
    }
    match (session.started_at, seen) {
        (None, true) => {
            session.started_at = Some(now_ms);
            session.last_seen_ms = now_ms;
            Transition::Started
        }
        (Some(_), true) => {
            if session.missing_since.take().is_some() {
                log::info!("{} is back, keeping its session", session.proc_name);
            }
            session.last_seen_ms = now_ms;
            Transition::None
        }
        (Some(start), false) => {
            let since = *session.missing_since.get_or_insert_with(|| {
                log::info!(
                    "{} is gone, waiting {}s in case it restarts itself",
                    session.proc_name,
                    MISSING_GRACE.as_secs()
                );
                now
            });
            if now.saturating_duration_since(since) < MISSING_GRACE {
                return Transition::None;
            }
            let ended_ms = session.last_seen_ms.max(start);
            Transition::Stopped {
                duration_ms: ended_ms - start,
                ended_ms,
            }
        }
        (None, false)
            if session
                .launch_deadline
                .is_some_and(|deadline| now >= deadline) =>
        {
            if session.passive {
                Transition::WatchExpired
            } else if session.via_steam && session.handed_off {
                session.passive = true;
                session.launch_deadline = Some(now + STEAM_UPDATE_WATCH_TIMEOUT);
                Transition::SteamStillStarting
            } else {
                Transition::LaunchFailed
            }
        }
        _ => Transition::None,
    }
}

// Returns a live process's image name and start time, or nothing when it cannot be read.
fn process_identity(pid: u32) -> Option<ProcessIdentity> {
    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const UNIX_EPOCH_MS: i64 = 11_644_473_600_000;

    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut code: u32 = 0;
        let alive = GetExitCodeProcess(handle, &mut code) != 0 && code == STILL_ACTIVE as u32;
        let image = process::image_path(handle);
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        let timed =
            GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) != 0;
        CloseHandle(handle);
        if !alive || !timed {
            return None;
        }
        let image = Path::new(&image?).file_name()?.to_string_lossy().to_string();
        let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        Some(ProcessIdentity {
            image,
            created_ms: (ticks / 10_000) as i64 - UNIX_EPOCH_MS,
        })
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{fold_probe, Transition, *};

    // ------------ Game Manager Tests ------------
    // Covers the process watch's ticks, session tracking and how update checks share their results and locks.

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

    // ------------ Launching Games Tests ------------

    #[test]
    fn a_cold_steam_start_becomes_a_background_watch_at_the_hand_off_cap() {
        let spawned = Instant::now();
        let now = spawned + LAUNCH_HANDOFF_MAX_WAIT;
        let deadline = handoff_deadline(spawned, now, true, STEAM_LAUNCH_CONFIRM_TIMEOUT, true);
        assert_eq!(deadline, spawned + LAUNCH_HANDOFF_MAX_WAIT);
        let mut launch = session(false, Some(deadline));
        launch.via_steam = true;
        assert!(matches!(
            fold_probe(&mut launch, false, None, true, 0, now),
            Transition::SteamStillStarting
        ));
        assert!(launch.passive);
        let slow = spawned + Duration::from_secs(7 * 60);
        assert_eq!(
            handoff_deadline(spawned, slow, true, STEAM_LAUNCH_CONFIRM_TIMEOUT, true),
            spawned + LAUNCH_HANDOFF_MAX_WAIT
        );
    }

    // ------------ Launch Extras Tests ------------
    // Environment pairs, window sizes, placeholders and the Unity arguments each choice gives.

    #[test]
    fn environment_pairs_keep_quoted_values_and_drop_bad_keys() {
        let pairs = parse_env(r#"DXVK_HUD=1 NAME="two words" =x novalue EMPTY="#);
        let expected = [("DXVK_HUD", "1"), ("NAME", "two words"), ("EMPTY", "")];
        let expected: Vec<(String, String)> = expected.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        assert_eq!(pairs, expected);
    }

    #[test]
    fn the_recorders_variable_goes_to_the_shim_for_the_game_alone_and_never_into_the_launcher() {
        let shim: Vec<String> =
            ["shim", "--parent", "P.exe", "--game", "G.exe", "--", "-arg"].map(String::from).to_vec();
        let env = crate::backend::shaders::recorder::launch_env("endfield", true);
        let handed = with_env(&env, &shim);
        let pairs = ["--env", "PEEBIFY_VK_RECORD=1", "--env", "PEEBIFY_VK_RECORD_GAME=endfield"].map(String::from);
        assert_eq!(handed[0], peebify_helpers::common::MODE_SHIM, "the job name stays first");
        assert_eq!(handed[1..5], pairs);
        assert_eq!(handed[5..], shim[1..], "the shim's own arguments and the game's follow unchanged");
        assert_eq!(with_env(&crate::backend::shaders::recorder::launch_env("endfield", false), &shim), shim);
        assert!(std::env::var_os("PEEBIFY_VK_RECORD").is_none(), "nothing set on the launcher itself");
    }

    #[test]
    fn a_window_size_needs_two_sensible_numbers() {
        assert_eq!(parse_size("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse_size(" 2560 X 1440 "), Some((2560, 1440)));
        assert_eq!(parse_size("1280×720"), Some((1280, 720)));
        assert_eq!(parse_size("10x10"), None);
        assert_eq!(parse_size("wide"), None);
    }

    #[test]
    fn placeholders_become_the_install_folder_and_the_game() {
        let line = expand("\"%game_exe%\" in %install_dir%", Path::new(r"C:\Games\G"), Path::new(r"C:\Games\G\g.exe"));
        assert_eq!(line, r#""C:\Games\G\g.exe" in C:\Games\G"#);
    }

    #[test]
    fn only_a_unity_game_with_a_choice_gets_window_arguments() {
        let sized = Extras { size: Some((1600, 900)), ..Extras::default() };
        let words = ["-screen-width", "1600", "-screen-height", "900", "-screen-fullscreen", "0"];
        assert_eq!(sized.display_args(true), words);
        assert!(sized.display_args(false).is_empty());
        let borderless = Extras { borderless: true, ..Extras::default() };
        assert_eq!(borderless.display_args(true), ["-popupwindow", "-screen-fullscreen", "0"]);
        assert!(Extras::default().display_args(true).is_empty());
        assert!(!Extras::default().needs_watch(true));
        assert!(sized.needs_watch(true) && !sized.needs_watch(false));
    }

    // ------------ Process Watching Tests ------------

    #[test]
    fn a_game_that_restarts_itself_keeps_its_session() {
        let now = Instant::now();
        let mut game = session(false, None);
        assert!(matches!(
            fold_probe(&mut game, true, Some(7), true, 1_000, now),
            Transition::Started
        ));
        assert!(matches!(
            fold_probe(&mut game, true, None, false, 60_000, now),
            Transition::None
        ));
        let gone = now + Duration::from_secs(1);
        assert!(matches!(
            fold_probe(&mut game, false, None, true, 61_000, gone),
            Transition::None
        ));
        assert!(matches!(
            fold_probe(&mut game, false, None, true, 66_000, gone + Duration::from_secs(5)),
            Transition::None
        ));
        assert!(matches!(
            fold_probe(&mut game, true, Some(8), true, 67_000, gone + Duration::from_secs(6)),
            Transition::None
        ));
        assert!(game.missing_since.is_none());
        assert_eq!(game.pid, Some(8));
        assert_eq!(game.last_seen_ms, 67_000);
    }

    #[test]
    fn a_closed_game_ends_when_it_was_last_seen() {
        let now = Instant::now();
        let mut game = session(false, None);
        fold_probe(&mut game, true, Some(7), true, 1_000, now);
        fold_probe(&mut game, true, None, false, 60_000, now);
        let gone = now + Duration::from_secs(1);
        fold_probe(&mut game, false, None, true, 61_000, gone);
        assert!(matches!(
            fold_probe(&mut game, false, None, true, 71_000, gone + MISSING_GRACE),
            Transition::Stopped {
                duration_ms: 59_000,
                ended_ms: 60_000,
            }
        ));
    }

    #[test]
    fn a_slow_steam_start_becomes_a_background_watch() {
        let now = Instant::now();
        let mut launch = session(false, Some(now));
        launch.via_steam = true;
        assert!(matches!(
            fold_probe(&mut launch, false, None, true, 0, now),
            Transition::SteamStillStarting
        ));
        assert!(launch.passive);
        assert!(!launch.counts_as_active());
        assert_eq!(launch.launch_deadline, Some(now + STEAM_UPDATE_WATCH_TIMEOUT));
        assert!(matches!(
            fold_probe(&mut launch, true, Some(9), true, 1_000, now),
            Transition::Started
        ));
    }

    #[test]
    fn a_failed_steam_hand_off_still_fails() {
        let now = Instant::now();
        let mut launch = session(false, Some(now));
        launch.via_steam = true;
        launch.handed_off = false;
        assert!(matches!(
            fold_probe(&mut launch, false, None, true, 0, now),
            Transition::LaunchFailed
        ));
    }

    #[test]
    fn passive_watch_expires_quietly_instead_of_failing() {
        let now = Instant::now();
        let mut watch = session(true, Some(now));
        assert!(matches!(
            fold_probe(&mut watch, false, None, true, 0, now),
            Transition::WatchExpired
        ));
        let mut launch = session(false, Some(now));
        assert!(matches!(
            fold_probe(&mut launch, false, None, true, 0, now),
            Transition::LaunchFailed
        ));
    }

    #[test]
    fn passive_watch_adopts_the_game_when_it_appears() {
        let now = Instant::now();
        let mut watch = session(true, Some(now + STEAM_UPDATE_WATCH_TIMEOUT));
        assert!(!watch.counts_as_active());
        assert!(matches!(
            fold_probe(&mut watch, false, None, true, 0, now),
            Transition::None
        ));
        assert!(matches!(
            fold_probe(&mut watch, true, Some(42), true, 1_000, now),
            Transition::Started
        ));
        assert!(watch.is_running());
        assert!(watch.counts_as_active());
        assert_eq!(watch.pid, Some(42));
    }
}
