// ------------ Process Watching ------------
// A ticker that notices when a game starts, stops or restarts itself, and picks up games that were already running when
// Peebify opened. It checks every second while a game launches or is missing, and rests while Windows waits on it.
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::backend::system::host;
use crate::backend::{mods::{fps_unlock, xxmi}, system::process_utils};
use super::super::game_profiles;
use super::super::playtime::ProcessIdentity;
use super::{
    describe_games, GameManager, GameSession, Transition, LAUNCH_NEVER_STARTED, MISSING_GRACE, PID_RECONFIRM_INTERVAL,
    PROCESS_MONITOR_INTERVAL, STEAM_LAUNCH_NEVER_STARTED, STEAM_LAUNCH_STILL_WAITING, STEAM_UPDATE_WATCH_TIMEOUT,
};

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
                        && session.pid.is_some_and(process_utils::is_pid_alive);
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
        let Some(found) = process_utils::pids_by_name(&names).await else {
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
                    log::info!("Stopped waiting for Steam to start {}", probe.game_id)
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
            if before.is_none_or(|old| !process_utils::is_pid_alive(old)) {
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
        let name = game_profiles::display_name(game_profiles::profile(game_id));
        crate::backend::system::platform::notify_if_backgrounded(
            &self.app,
            &format!("{name} restarted itself"),
            &format!("Start it from Peebify again to get {} back.", restart_losses(mods, fps)),
        );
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
        self.emit_game_event("game-started", json!({ "gameId": game_id, "pid": pid }))
            .await;
        let state = self.app.backend();
        crate::backend::system::http::shared_transfer().set_playing(true);
        state.overlay.on_game_started(game_id, pid);
        state.shaders.on_game_started(game_id, pid);
        state.window.update_tray_menu();
        state.window.perform_launch_action();
        crate::backend::system::window_manager::rest_while_playing(&self.app);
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
        self.close_exit_companions(game_id).await;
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
            crate::backend::mods::xxmi::on_game_stopped(&self.app);
            self.app
                .backend()
                .window
                .exit_if_closed_for_game();
        } else {
            crate::backend::system::window_manager::rest_while_playing(&self.app);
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
            let found = process_utils::pids_by_name(&names).await.unwrap_or_default();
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
        crate::backend::system::window_manager::rest_while_playing(&self.app);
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
            let closed = process_utils::terminate_by_name_under(&name, &root).await;
            if closed > 0 {
                log::info!("Closed {closed} leftover {name} process(es) after {game_id} exited.");
            }
        }
    }

    // Reports that a launched game never started, with the reason for Steam or a direct start.
    async fn handle_launch_failed(self: &Arc<Self>, game_id: &str, via_steam: bool) {
        log::warn!("Launch of {game_id} never produced a running process");
        let reason = if via_steam {
            STEAM_LAUNCH_NEVER_STARTED
        } else {
            LAUNCH_NEVER_STARTED
        };
        let name = game_profiles::display_name(game_profiles::profile(game_id));
        self.announce_stalled_launch(game_id, "game-launch-failed", reason, format!("{name} did not start"))
            .await;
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
            format!("{name} hasn't started yet"),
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
        crate::backend::system::platform::notify_if_backgrounded(&self.app, &title, reason);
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
pub(super) fn fold_probe(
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
        let image = process_utils::image_path(handle);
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

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::session;
    use std::time::Duration;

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
