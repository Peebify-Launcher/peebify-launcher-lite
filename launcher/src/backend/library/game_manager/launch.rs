// ------------ Launching Games ------------
// Works out the install folder, launch arguments, FPS unlocker, mods and Steam or custom launcher hand off, then starts the game and begins watching it.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tokio::process::Child;

use crate::backend::downloads::manifest;
use crate::backend::system::host::{self, App};
use crate::backend::{err_response, mods::{self, fps_unlock, xxmi}, ok_with, system::{fs_util, process_utils}};
use super::super::{game_profiles, steam};
use super::{
    busy_launch_message, GameManager, GameSession, LaunchingGuard, Monitor, CUSTOM_LAUNCH_CONFIRM_TIMEOUT,
    FPS_PROMPT_DECLINED, LAUNCH_CONFIRM_TIMEOUT, LAUNCH_FAILED_GRACE, LAUNCH_HANDOFF_MAX_WAIT, LAUNCH_SHIM,
    STEAM_LAUNCH_CONFIRM_TIMEOUT,
};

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
        if let Some(pid) = process_utils::find_by_name_under(&proc_name, &install_root).await {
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
                    crate::backend::system::platform::notify_if_backgrounded(&self.app, "Mods didn't load", &message);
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
        let (executable_path, mut launch_args) = game_profiles::resolve_launch(&install_root, profile);
        launch_args.extend(self.graphics_api_args(&profile_id, profile));
        launch_args.extend(publisher.launch_args(&self.app, profile, &install_root));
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

        let custom_launcher = self.custom_launcher(&profile_id, &display_name);
        let via_steam = match custom_launcher {
            Some(_) => None,
            None => self.steam_launch_target(&profile_id, &install_root, profile),
        };
        if let Some(refusal) = publisher.launch_refusal(&self.app, profile, &install_root, via_steam.is_some()) {
            return err_response(refusal);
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
                match through_front_end(&self.app, profile, &front_end, &install_root, &executable_path, &launch_args) {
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
            mods::log_launch_state(&self.app, &profile_id, profile);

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
                crate::backend::system::platform::notify_if_backgrounded(
                    &self.app,
                    "Game settings weren't changed",
                    &message,
                );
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
                    crate::backend::system::platform::notify_if_backgrounded(
                        &self.app,
                        "Mods didn't load",
                        &format!("{display_name} is starting without mods. {e}"),
                    );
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
                    fps_unlock::report_failure(&self.app, &profile_id, &display_name, &e);
                    None
                }
            },
        };
        let mut unlocked = unlock.is_some();
        let via_helper = custom_launcher.is_none() && via_steam.is_none() && unlocked;

        crate::backend::shaders::recorder::prepare(
            &self.app,
            &profile_id,
            &crate::backend::shaders::status::game_dir(&self.app, &profile_id),
            &install_root,
            mods_armed,
        )
        .await;
        let child = match custom_launcher {
            Some(launcher) => {
                if let Some(unlock) = &unlock {
                    log::info!(
                        "Starting the FPS unlocker first so it can attach once the game appears"
                    );
                    if let Err(e) = process_utils::launch_game_via_shell(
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
                        fps_unlock::report_failure(&self.app, &profile_id, &display_name, &reason);
                        unlocked = false;
                    }
                }
                log::info!(
                    "Handing the launch to {}, which starts the game itself{}",
                    launcher.display(),
                    if launch_args.is_empty() {
                        String::new()
                    } else {
                        format!(" (leaving{args_suffix} behind)")
                    }
                );
                let launched =
                    process_utils::launch_game_via_shell(&launcher, &[], launcher.parent())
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
                        .map_err(|message| process_utils::SpawnError {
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
                        process_utils::launch_game_via_shell(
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
                        process_utils::launch_game_via_shell(
                            &parent_launch.helper,
                            &parent_launch.arguments,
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
                        process_utils::launch_game_via_shell(
                            &front_end_launch.helper,
                            &front_end_launch.arguments,
                            executable_path.parent(),
                        )
                        .await
                        .map(|()| None)
                    }
                    (None, None, None) => {
                        log::info!("Launching game from: {}{args_suffix}", executable_path.display());
                        process_utils::launch_game_via_shell(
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
        self.begin_launch(&profile_id, proc_name, child, loader_wait, steam_launch);
        if unlocked {
            fps_unlock::watch(&self.app, &profile_id);
        }
        ok_with(json!({ "viaSteam": steam_launch }))
    }

    // Returns the user's custom launcher, warning and starting the game directly when it is missing.
    fn custom_launcher(&self, profile_id: &str, display_name: &str) -> Option<PathBuf> {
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
        crate::backend::system::platform::notify_if_backgrounded(
            &self.app,
            "The custom launcher is missing",
            &format!("{trimmed} is no longer there, so {display_name} is starting on its own."),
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
            .get(&crate::backend::downloads::file_channels::update_incomplete_key(game_id))
            .as_bool()
            == Some(true)
    }

    // Starts the process watch ticker if it is not running, else asks it to look right away.
    pub(super) fn ensure_ticker(self: &Arc<Self>, monitor: &mut Monitor) {
        if monitor.task.is_some() {
            super::sessions::check_now();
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
                super::sessions::rest(me.next_check()).await;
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
    let elevated = |path: &Path| process_utils::resolve_subst(path).to_string_lossy().to_string();
    let mut arguments = vec![
        "--parent".to_string(),
        elevated(&parent),
        "--game".to_string(),
        elevated(executable),
        "--log".to_string(),
        elevated(&log_path),
        "--".to_string(),
    ];
    arguments.extend(game_arguments.iter().cloned());
    Ok(fps_unlock::Launch { helper: process_utils::resolve_subst(&shim), arguments })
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
    let elevated = |path: &Path| process_utils::resolve_subst(path).to_string_lossy().to_string();
    let mut arguments = vec![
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
        "--".to_string(),
    ];
    arguments.extend(game_arguments.iter().cloned());
    Ok(fps_unlock::Launch { helper: process_utils::resolve_subst(&shim), arguments })
}

// Returns the launch failure message, naming the FPS unlocker when its prompt was declined.
fn launch_error(display_name: &str, error: &process_utils::SpawnError, via_helper: bool) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::sessions::fold_probe;
    use super::super::tests::session;
    use super::super::Transition;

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
}
