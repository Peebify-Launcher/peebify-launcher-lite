// ------------ Overlay Manager ------------
// Owns the helper process for the current game: spawning it, watching its status, restarting it if it dies,
// and handling hotkey presses and the drawer.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use peebify_helpers::overlay::section::{SectionView, Signal};
use peebify_helpers::overlay::shared::{
    HELPER_PROTOCOL, HOTKEY_COUNT, HOTKEY_RECORD, HOTKEY_SHOT, HOTKEY_TOGGLE, SIGNAL_TO_HELPER,
    SIGNAL_TO_LAUNCHER, STATUS_RUNNING,
};
use serde_json::{json, Value};
use tokio::process::Child;

use crate::backend::system::host::{self, App};
use crate::backend::system::{config, fs_util, platform, process_utils};
use super::super::{err_response, ok_with};
use super::windows::{
    activate_drawer, client_rect, create_windows, destroy_windows, drawer_blocked_by_fullscreen, drawer_is_open,
    drawer_window_exists, ensure_hud, find_game_window, focus_game, foreground_is_game_or_overlay,
    hide_drawer_window, pending_feedback, set_drawer_open, show_drawer_window, start_tracking, stop_tracking,
    tracking_ended, tracking_may_have_ended, we_hold_foreground,
};
use super::{capture, recorder};
use super::{hotkey_report, hotkey_text, parse_accelerator, process_started_ms, retire_helper, HOTKEYS};

const HELPER_NAME: &str = "peebify-overlay-helper.exe";
pub(super) const STATUS_INTERVAL: Duration = Duration::from_millis(1500);
pub(super) const STALE_AFTER: Duration = Duration::from_secs(3);
pub(super) const STALE_TICKS: u32 = (STALE_AFTER.as_millis() / STATUS_INTERVAL.as_millis()) as u32;
const TRACKING_CHECK: Duration = Duration::from_secs(2);
const INFINITE: u32 = u32::MAX;
const HOTKEYS_REGISTERED_EVENT: &str = "overlay-hotkeys-registered";
const WINDOW_WAIT_TICKS: u32 = 120;

// Wakes the hotkey watcher thread so it notices a session change.
fn wake_hotkey_watcher() {
    if let Ok(signal) = Signal::open_or_create(SIGNAL_TO_LAUNCHER) {
        signal.raise();
    }
}

enum HelperCheck {
    NotReady,
    Mismatch { theirs: u32 },
    Live,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HelperState {
    Idle,
    Starting,
    Running,
    Mismatched,
    Failed,
}

impl HelperState {
    // Returns the helper state's name as the overlay status reports it.
    fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Mismatched => "mismatched",
            Self::Failed => "failed",
        }
    }
}

struct Link {
    section: SectionView,
    to_helper: Option<Signal>,
}

pub(crate) struct OverlayManager {
    pub(super) app: App,
    link: Mutex<Option<Link>>,
    state: Mutex<HelperState>,
    attached_game: Mutex<Option<String>>,
    owner_game: Mutex<Option<String>>,
    generation: AtomicU64,
    helper: tokio::sync::Mutex<Option<Child>>,
    respawned: AtomicU64,
    window_error: Mutex<Option<String>>,
    suspend_token: AtomicU64,
    pub(super) recorder: std::sync::OnceLock<recorder::RecorderHandle>,
}

impl OverlayManager {
    // Creates an idle overlay manager with no helper or session yet.
    pub fn new(app: App) -> Arc<Self> {
        Arc::new(Self {
            app,
            link: Mutex::new(None),
            state: Mutex::new(HelperState::Idle),
            attached_game: Mutex::new(None),
            owner_game: Mutex::new(None),
            generation: AtomicU64::new(0),
            helper: tokio::sync::Mutex::new(None),
            respawned: AtomicU64::new(0),
            window_error: Mutex::new(None),
            suspend_token: AtomicU64::new(0),
            recorder: std::sync::OnceLock::new(),
        })
    }

    // Returns the game's pid from the shared section, or zero when no session is live.
    pub(super) fn game_pid(&self) -> u32 {
        self.link
            .lock()
            .as_ref()
            .map(|link| link.section.shared().game_pid.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    // Returns the launcher's current config.
    pub(super) fn config(&self) -> Arc<config::LauncherConfig> {
        self.app.backend().config.clone()
    }

    // Tells whether the overlay is turned on in the settings.
    fn enabled(&self) -> bool {
        self.config().get("behavior.overlayEnabled") == Value::Bool(true)
    }

    // Sets the helper state and announces it with the helper's error message.
    fn set_state(&self, state: HelperState) {
        *self.state.lock() = state;
        let _ = self.app.emit(
            "overlay-status",
            json!({ "state": state.label(), "error": self.error_message() }),
        );
    }

    // Returns the helper's error message from the shared section, empty when none.
    fn error_message(&self) -> String {
        self.link
            .lock()
            .as_ref()
            .map(|l| l.section.shared().error_message())
            .unwrap_or_default()
    }

    // Records that the overlay window could not be made, announces it and notifies the user.
    pub(super) fn window_failed(&self, error: String) {
        log::error!("overlay: {error}");
        *self.window_error.lock() = Some(error.clone());
        self.set_game_in_front(false);
        let state = *self.state.lock();
        let _ = self.app.emit(
            "overlay-status",
            json!({ "state": state.label(), "error": error, "windowError": error }),
        );
        platform::notify_if_backgrounded(
            &self.app,
            "Peebify overlay",
            "The overlay window could not be created. Restart the game to try again.",
        );
    }

    // Writes the hotkey settings into the shared section and tells the helper to reload them.
    pub fn publish_hotkeys(&self) {
        let link = self.link.lock();
        let Some(link) = link.as_ref() else {
            return;
        };
        let shared = link.section.shared();
        let config = self.config();

        for (index, (key, label, default)) in HOTKEYS.iter().enumerate() {
            let text = hotkey_text(|k| config.get(k), key, default);
            match parse_accelerator(&text) {
                Some((modifiers, vk)) => {
                    shared.hotkey_mods[index].store(modifiers, Ordering::Relaxed);
                    shared.hotkey_vk[index].store(vk, Ordering::Relaxed);
                    log::debug!("overlay: hotkey {index} is {text} (vk {vk}, mods {modifiers})");
                    if modifiers == 0 {
                        log::warn!("overlay: {label} is bound to the bare key {text}, which Windows will not deliver while an elevated game is in front");
                    }
                }
                None => {
                    log::warn!("overlay: \"{text}\" is not a usable shortcut for {label}");
                    shared.hotkey_vk[index].store(0, Ordering::Relaxed);
                }
            }
        }
        shared.hotkey_generation.fetch_add(1, Ordering::Release);
        if let Some(signal) = link.to_helper.as_ref() {
            signal.raise();
        }
    }

    // Pauses or resumes the helper's hotkeys, resuming on its own after 12 seconds if never ended.
    pub fn suspend_hotkeys(self: &Arc<Self>, on: bool) {
        let token = self.suspend_token.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let link = self.link.lock();
            let Some(link) = link.as_ref() else {
                return;
            };
            link.section
                .shared()
                .hotkey_suspend
                .store(u32::from(on), Ordering::Release);
            if let Some(signal) = link.to_helper.as_ref() {
                signal.raise();
            }
        }
        if !on {
            return;
        }
        let manager = self.clone();
        host::spawn(async move {
            tokio::time::sleep(Duration::from_secs(12)).await;
            if manager.suspend_token.load(Ordering::SeqCst) != token {
                return;
            }
            log::info!("overlay: the hotkey editor never finished, putting the shortcuts back");
            manager.suspend_hotkeys(false);
        });
    }

    // Tells the helper whether the game is in front, so it takes or hands back the shortcuts.
    pub fn set_game_in_front(&self, in_front: bool) {
        let link = self.link.lock();
        let Some(link) = link.as_ref() else {
            return;
        };
        let wanted = u32::from(in_front);
        if link.section.shared().game_in_front.swap(wanted, Ordering::AcqRel) == wanted {
            return;
        }
        log::info!(
            "overlay: {}",
            if in_front {
                "the game is in front again, taking the shortcuts back"
            } else {
                "another app is in front, handing the shortcuts back to it"
            }
        );
        if let Some(signal) = link.to_helper.as_ref() {
            signal.raise();
        }
    }

    // Tells whether the game or the overlay is the foreground window.
    fn hotkey_target_in_front(&self) -> bool {
        foreground_is_game_or_overlay(self.game_pid())
    }

    // Starts an overlay session for the game, replacing any live one, when the overlay is on.
    pub fn on_game_started(self: &Arc<Self>, game_id: &str, pid: Option<u32>) {
        if !self.enabled() {
            return;
        }
        let previous = self.owner_game.lock().replace(game_id.to_string());
        if let Some(previous) = previous.filter(|p| p != game_id) {
            log::info!("overlay: moving from {previous} to {game_id}");
        }
        let live = self.link.lock().is_some();
        if live {
            stop_tracking();
            self.end_session();
        }
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        wake_hotkey_watcher();

        let manager = self.clone();
        let game = game_id.to_string();
        host::spawn(async move {
            manager.attach_windows(game, pid, generation).await;
        });

        let section = match SectionView::create() {
            Ok(section) => section,
            Err(code) => {
                log::error!("overlay: could not create the shared section (error {code})");
                self.set_state(HelperState::Failed);
                return;
            }
        };
        section
            .shared()
            .game_pid
            .store(pid.unwrap_or(0), Ordering::Relaxed);
        section.shared().game_in_front.store(0, Ordering::Relaxed);

        *self.link.lock() = Some(Link {
            section,
            to_helper: Signal::open_or_create(SIGNAL_TO_HELPER).ok(),
        });
        self.publish_hotkeys();
        self.set_state(HelperState::Starting);

        let manager = self.clone();
        let helper_game_id = game_id.to_string();
        host::spawn(async move {
            manager.spawn_helper(generation, &helper_game_id).await;
        });
    }

    // Starts the helper after retiring the old one and waits up to ten seconds for it to report in.
    async fn spawn_helper(self: &Arc<Self>, generation: u64, game_id: &str) {
        let Some(helper) = fs_util::resource(HELPER_NAME) else {
            log::error!("overlay: {HELPER_NAME} is missing from this install");
            self.set_state(HelperState::Failed);
            return;
        };
        let cwd = helper
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_default();
        let launcher_pid = std::process::id().to_string();

        {
            let mut slot = self.helper.lock().await;
            if let Some(previous) = slot.take() {
                retire_helper(previous).await;
            }
            if self.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            match self.link.lock().as_ref() {
                Some(link) => link.section.shared().reset_session(),
                None => return,
            }
            match process_utils::spawn_tool(&helper, &[launcher_pid], &[], &cwd).await {
                Ok(child) => *slot = Some(child),
                Err(e) => {
                    log::warn!("overlay: the helper was not started ({e})");
                    self.set_state(HelperState::Failed);
                    return;
                }
            }
        }

        for _ in 0..40 {
            if self.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            match self.helper_check() {
                HelperCheck::Live => {
                    let bits = self
                        .link
                        .lock()
                        .as_ref()
                        .map(|l| l.section.shared().hotkey_registered.load(Ordering::Acquire))
                        .unwrap_or(0);
                    let config = self.config();
                    let report = hotkey_report(|key| config.get(key), bits);
                    log::info!(
                        "overlay: helper is running for {game_id} (protocol {HELPER_PROTOCOL:#x}; {})",
                        report.describe()
                    );
                    self.set_state(HelperState::Running);
                    self.clone().start_status_loop(generation);
                    return;
                }
                HelperCheck::Mismatch { theirs } => {
                    log::error!(
                        "overlay: the attached helper reports protocol {theirs:#x} but this launcher speaks {HELPER_PROTOCOL:#x}. It is a different build, so its readings are not being used. Helper: {}",
                        helper.display()
                    );
                    self.set_state(HelperState::Mismatched);
                    return;
                }
                HelperCheck::NotReady => {}
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }

        let status = self
            .link
            .lock()
            .as_ref()
            .map(|l| l.section.shared().status.load(Ordering::Acquire));
        let error = self.error_message();
        log::warn!(
            "overlay: the helper did not report in within 10s (status {}, error: {})",
            status.map_or_else(|| "unknown".to_string(), |s| s.to_string()),
            if error.is_empty() { "none" } else { error.as_str() }
        );
        self.set_state(HelperState::Failed);
        self.clone().start_status_loop(generation);
    }

    // Waits for the game's window, attaches the overlay windows and reattaches when it reopens one.
    async fn attach_windows(self: Arc<Self>, game_id: String, pid: Option<u32>, generation: u64) {
        if pid.filter(|p| *p != 0).is_none() {
            log::warn!("overlay: no pid for {game_id} — cannot attach");
            return;
        }
        let games = { self.app.backend().game.clone() };
        let mut watching = false;

        loop {
            let mut found = None;
            for _ in 0..WINDOW_WAIT_TICKS {
                if self.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                let Some(probe) = games.running_pid(&game_id).or(pid).filter(|p| *p != 0) else {
                    self.set_game_in_front(false);
                    return;
                };
                if let Some(hwnd) = host::spawn_blocking(move || {
                    find_game_window(probe).map(|h| h as i64)
                })
                .await
                .ok()
                .flatten()
                {
                    found = Some((hwnd, probe));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }

            let Some((raw, probe)) = found else {
                log::warn!(
                    "overlay: {game_id} never showed a window — the overlay will not attach"
                );
                self.set_game_in_front(false);
                return;
            };

            if self.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            *self.attached_game.lock() = Some(game_id.clone());
            let handle = raw as windows_sys::Win32::Foundation::HWND;
            let rect = client_rect(handle).unwrap_or_default();
            *self.window_error.lock() = None;
            if let Err(e) = create_windows(&self.app, rect) {
                self.window_failed(e);
                return;
            }
            if let Some(link) = self.link.lock().as_ref() {
                link.section.shared().game_pid.store(probe, Ordering::Relaxed);
            }
            start_tracking(self.app.clone(), handle, probe);
            log::info!("overlay: attached to {game_id} (pid {probe})");

            if !watching {
                watching = true;
                self.clone().start_hotkey_watcher(generation);
            }

            loop {
                tracking_may_have_ended(TRACKING_CHECK).await;
                if self.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                if tracking_ended() {
                    break;
                }
            }
            self.set_game_in_front(false);

            if !games.is_game_running_id(&game_id) {
                return;
            }
            log::info!(
                "overlay: {game_id} closed its window (pid {probe}), waiting for a new one or for the game to exit"
            );
        }
    }

    // Starts the thread that turns the helper's hotkey signals into actions for this session.
    fn start_hotkey_watcher(self: Arc<Self>, generation: u64) {
        std::thread::Builder::new()
            .name("overlay-ipc".into())
            .spawn(move || {
                let Ok(signal) = Signal::open_or_create(SIGNAL_TO_LAUNCHER) else {
                    log::warn!("overlay: could not open the hotkey signal");
                    return;
                };
                let mut seen = [0u32; HOTKEY_COUNT];
                {
                    let link = self.link.lock();
                    if let Some(link) = link.as_ref() {
                        let shared = link.section.shared();
                        for (index, slot) in seen.iter_mut().enumerate() {
                            *slot = shared.hotkey_epoch[index].load(Ordering::Acquire);
                        }
                    }
                }

                loop {
                    if self.generation.load(Ordering::SeqCst) != generation {
                        return;
                    }
                    signal.wait(INFINITE);
                    if self.generation.load(Ordering::SeqCst) != generation {
                        return;
                    }
                    let fired: Vec<usize> = {
                        let link = self.link.lock();
                        let Some(link) = link.as_ref() else { return };
                        let shared = link.section.shared();
                        (0..HOTKEY_COUNT)
                            .filter(|index| {
                                let now = shared.hotkey_epoch[*index].load(Ordering::Acquire);
                                let changed = now != seen[*index];
                                seen[*index] = now;
                                changed
                            })
                            .collect()
                    };
                    for index in fired {
                        self.on_hotkey(index);
                    }
                }
            })
            .map(|_| ())
            .unwrap_or_else(|e| log::error!("overlay: could not start the hotkey watcher: {e}"));
    }

    // Runs the action for a fired hotkey, ignoring it when the game is not in front.
    fn on_hotkey(&self, index: usize) {
        let name = HOTKEYS
            .get(index)
            .map(|(_, label, _)| *label)
            .unwrap_or("unknown");
        if !self.hotkey_target_in_front() {
            log::info!("overlay: hotkey {index} ({name}) ignored because the game is not in front");
            return;
        }
        log::info!("overlay: hotkey {index} fired ({name})");
        match index {
            HOTKEY_TOGGLE => self.toggle_drawer(),
            HOTKEY_SHOT => {
                ensure_hud(&self.app);
                let app = self.app.clone();
                host::spawn(async move {
                    let _ = capture::take_screenshot(&app, &[]).await;
                });
            }
            HOTKEY_RECORD => {
                ensure_hud(&self.app);
                let _ = self.toggle_recording();
            }
            _ => {}
        }
    }

    // Republishes the hotkeys or starts or ends the session when an overlay setting changes.
    pub fn on_setting_changed(self: &Arc<Self>, key: &str) {
        if HOTKEYS.iter().any(|(hotkey, _, _)| *hotkey == key) {
            self.publish_hotkeys();
            return;
        }
        if key == "overlayEnabled" {
            self.apply_enabled();
        }
    }

    // Starts a session for the running game when the overlay is turned on, or ends it when off.
    fn apply_enabled(self: &Arc<Self>) {
        let live = self.link.lock().is_some();
        if !self.enabled() {
            if live || self.owner_game.lock().is_some() {
                log::info!("overlay: turned off while a game runs, so the session ends now");
                self.on_game_stopped();
            }
            return;
        }
        if live {
            return;
        }
        let games = self.app.backend().game.clone();
        let running = games.presence_target().map(|(game_id, _)| {
            let pid = games.running_pid(&game_id);
            (game_id, pid)
        });
        if let Some((game_id, pid)) = running {
            log::info!("overlay: turned on while {game_id} runs, so the session starts now");
            self.on_game_started(&game_id, pid);
        }
    }

    // Opens or closes the overlay drawer, never opening it over exclusive fullscreen.
    pub fn toggle_drawer(&self) {
        if !drawer_window_exists() {
            log::warn!("overlay: the drawer window does not exist, so there is nothing to open");
            return;
        }
        if drawer_is_open() {
            log::info!("overlay: closing the drawer");
            self.close_drawer(true);
        } else if !drawer_blocked_by_fullscreen(&self.app) {
            log::info!("overlay: opening the drawer");
            set_drawer_open(true);
            show_drawer_window();
            activate_drawer();
            let _ = self.app.emit("overlay-opened", Value::Null);
        }
    }

    // Hides the drawer and gives focus back to the game when the overlay held it.
    pub fn close_drawer(&self, refocus_game: bool) {
        let held_foreground = refocus_game && we_hold_foreground();
        set_drawer_open(false);
        hide_drawer_window();
        if held_foreground {
            focus_game();
        }
        let _ = self.app.emit("overlay-closed", Value::Null);
    }

    // Checks whether the helper is running and speaks the same protocol as the launcher.
    fn helper_check(&self) -> HelperCheck {
        let link = self.link.lock();
        let Some(link) = link.as_ref() else {
            return HelperCheck::NotReady;
        };
        let shared = link.section.shared();
        if !shared.is_valid() || shared.status.load(Ordering::Acquire) != STATUS_RUNNING {
            return HelperCheck::NotReady;
        }
        let theirs = shared.helper_protocol.load(Ordering::Acquire);
        if theirs != HELPER_PROTOCOL {
            return HelperCheck::Mismatch { theirs };
        }
        HelperCheck::Live
    }

    // Watches the helper's heartbeat, marking it failed when it goes quiet and restarting it if it exited.
    fn start_status_loop(self: Arc<Self>, generation: u64) {
        host::spawn(async move {
            let mut last_sample = 0u32;
            let mut stale_ticks = 0u32;
            let mut last_registered: Option<u32> = None;
            loop {
                tokio::time::sleep(STATUS_INTERVAL).await;
                if self.generation.load(Ordering::SeqCst) != generation {
                    return;
                }

                let registered = {
                    let link = self.link.lock();
                    let Some(link) = link.as_ref() else { return };
                    let shared = link.section.shared();
                    if !shared.is_valid() {
                        return;
                    }

                    let sample = shared.sample_seq.load(Ordering::Acquire);
                    if sample == last_sample {
                        stale_ticks += 1;
                    } else {
                        stale_ticks = 0;
                        last_sample = sample;
                    }

                    shared.hotkey_registered.load(Ordering::Acquire)
                };

                if last_registered.replace(registered) != Some(registered) {
                    let _ = self.app.emit(HOTKEYS_REGISTERED_EVENT, ());
                }
                if stale_ticks >= STALE_TICKS && self.restart_exited_helper(generation) {
                    return;
                }
                if stale_ticks == STALE_TICKS {
                    log::warn!("overlay: the helper stopped responding");
                    self.set_state(HelperState::Failed);
                } else if stale_ticks == 0 && *self.state.lock() == HelperState::Failed {
                    log::info!("overlay: the helper is responding again");
                    self.set_state(HelperState::Running);
                }
            }
        });
    }

    // Starts the helper again once per session after it exited, telling whether it did.
    fn restart_exited_helper(self: &Arc<Self>, generation: u64) -> bool {
        let status = {
            let Ok(mut slot) = self.helper.try_lock() else {
                return false;
            };
            match slot.as_mut().map(Child::try_wait) {
                Some(Ok(Some(status))) => status,
                _ => return false,
            }
        };
        if self.respawned.swap(generation, Ordering::SeqCst) == generation {
            return false;
        }
        log::warn!("overlay: the helper exited ({status}), starting it again");
        self.set_state(HelperState::Starting);
        let manager = self.clone();
        let game_id = self.owner().unwrap_or_default();
        host::spawn(async move {
            manager.spawn_helper(generation, &game_id).await;
        });
        true
    }

    // Returns the game the overlay session belongs to, if any.
    pub fn owner(&self) -> Option<String> {
        self.owner_game.lock().clone()
    }

    // Returns the game captures are filed under, the session's or else the running or active one.
    pub fn capture_game_id(&self) -> String {
        let state = self.app.backend();
        self.owner()
            .or_else(|| state.game.running_game().map(|(id, _)| id))
            .unwrap_or_else(|| state.config.active_game_id())
    }

    // Ends the overlay session, stopping recording, closing the windows and retiring the helper.
    pub fn on_game_stopped(self: &Arc<Self>) {
        if let Some(recorder) = self.recorder.get() {
            recorder.stop();
        }
        stop_tracking();
        destroy_windows();
        self.end_session();
        let generation = self.generation.load(Ordering::SeqCst);
        if let Some(game_id) = self.owner_game.lock().take() {
            log::info!("overlay: session ended for {game_id}");
        }
        self.set_state(HelperState::Idle);

        let manager = self.clone();
        host::spawn(async move {
            let mut slot = manager.helper.lock().await;
            if manager.generation.load(Ordering::SeqCst) != generation {
                return;
            }
            if let Some(child) = slot.take() {
                retire_helper(child).await;
            }
        });
    }

    // Ends the session's link to the helper and tells it to stop.
    fn end_session(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        wake_hotkey_watcher();
        *self.attached_game.lock() = None;
        *self.window_error.lock() = None;

        let link = self.link.lock().take();
        if let Some(link) = link {
            link.section.shared().stop.store(1, Ordering::Release);
            if let Some(signal) = link.to_helper.as_ref() {
                signal.raise();
            }
        }
    }

    // Returns the overlay status: helper state, hotkey problems, recording and pending readout feedback.
    pub fn status(&self) -> Value {
        let state = *self.state.lock();
        let config = self.config();
        let (error, bits, game_pid) = {
            let link = self.link.lock();
            link.as_ref()
                .map(|l| {
                    let shared = l.section.shared();
                    (
                        shared.error_message(),
                        shared.hotkey_registered.load(Ordering::Acquire),
                        shared.game_pid.load(Ordering::Relaxed),
                    )
                })
                .unwrap_or((String::new(), 0, 0))
        };

        let live = matches!(state, HelperState::Running | HelperState::Mismatched);
        let mut report = hotkey_report(|key| config.get(key), bits);
        if !live {
            report.unregistered.clear();
        }

        json!({
            "state": state.label(),
            "gameId": self.attached_game.lock().clone(),
            "error": error,
            "unregistered": report.unregistered,
            "invalid": report.invalid,
            "windowError": self.window_error.lock().clone(),
            "recording": self.is_recording(),
            "recordingSinceMs": self.recording_since_ms(),
            "sessionStartedMs": process_started_ms(game_pid),
            "hudFeedback": pending_feedback(),
        })
    }
}

// Answers with the overlay's current status.
pub(in crate::backend) async fn get_overlay_status(app: &App) -> Result<Value, String> {
    Ok(ok_with(app.backend().overlay.status()))
}

// Pauses or resumes the overlay hotkeys while the hotkey editor is open.
pub(in crate::backend) async fn suspend_overlay_hotkeys(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let on = args.first().and_then(Value::as_bool).unwrap_or(false);
    app.backend().overlay.suspend_hotkeys(on);
    Ok(ok_with(json!({ "suspended": on })))
}

// Starts or stops a clip recording, answering that the change is pending.
pub(in crate::backend) async fn overlay_record(app: &App) -> Result<Value, String> {
    let overlay = app.backend().overlay.clone();
    Ok(match overlay.toggle_recording() {
        Ok(()) => ok_with(json!({ "pending": true })),
        Err(e) => err_response(e),
    })
}

// Closes the overlay drawer and gives focus back to the game.
pub(in crate::backend) async fn overlay_toggle(app: &App, _args: &[Value]) -> Result<Value, String> {
    app.backend().overlay.close_drawer(true);
    Ok(ok_with(json!({})))
}

