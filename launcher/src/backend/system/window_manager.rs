// ------------ Window Manager ------------
// Looks after the main window and the tray icon: showing, hiding and minimizing, remembering size and position, the
// Interface size, and deciding when it is safe to quit.

use std::num::NonZeroIsize;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use serde_json::{json, Value};

use crate::backend::BackendState;
use crate::backend::{library::game_profiles, ok_response, ok_with};
use super::host::{self, App};
use super::{native, tray};

mod cover;
pub(crate) mod native_window;
mod placement;

pub use cover::{rest_while_playing, start_cover_watch, start_display_watch};
use placement::{parse_ui_scale, screens};

static BACKGROUNDED: AtomicBool = AtomicBool::new(false);
static RESTING: AtomicBool = AtomicBool::new(false);

// Tells whether the main window is put away, so background work can hold off.
pub fn is_backgrounded() -> bool {
    BACKGROUNDED.load(Ordering::SeqCst)
}

const RECORDING_FINALIZE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
pub(crate) const SCALE_ANIMATION: std::time::Duration = std::time::Duration::from_millis(240);
pub(crate) const SCALE_PIN: std::time::Duration = std::time::Duration::from_millis(40);
pub(crate) const SCALE_SETTLE: std::time::Duration = std::time::Duration::from_millis(60);
pub(crate) const SCALE_TAIL: std::time::Duration = std::time::Duration::from_millis(40);
pub(crate) const SCALE_FADE: std::time::Duration = std::time::Duration::from_millis(110);
const QUIT_WHEN_IDLE_POLL: std::time::Duration = std::time::Duration::from_secs(2);
const KEEP_IN_TRAY_LABEL: &str = "Keep running in tray";
const QUIT_ANYWAY_LABEL: &str = "Quit anyway";
const CANCEL_QUIT_LABEL: &str = "Cancel";
const DRAG_STRIP_LOGICAL: f64 = 32.0;

type Timer = parking_lot::Mutex<Option<std::time::Instant>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadySource {
    Renderer,
    GateRelease,
}

impl ReadySource {
    // Names where a ready-to-show came from, for the log.
    fn label(self) -> &'static str {
        match self {
            ReadySource::Renderer => "the renderer",
            ReadySource::GateRelease => "the update gate release",
        }
    }
}

pub struct WindowManager {
    app: App,
    tray_active: AtomicBool,
    is_quitting: AtomicBool,
    save_due: Timer,
    zoom_due: Timer,
    zoom_animations: AtomicUsize,
    zoom_gate: tokio::sync::Mutex<()>,
    ui_zoom: AtomicU64,
    ready_shown: AtomicBool,
    show_wanted: AtomicBool,
    was_minimized: AtomicBool,
    renderer_signaled: AtomicBool,
    exit_after_game: AtomicBool,
    quit_when_idle: AtomicBool,
    quit_prompt_open: AtomicBool,
}

impl WindowManager {
    // Makes the window manager with nothing shown, no tray and an interface zoom of one.
    pub fn new(app: App) -> Arc<Self> {
        Arc::new(Self {
            app,
            tray_active: AtomicBool::new(false),
            is_quitting: AtomicBool::new(false),
            save_due: Timer::new(None),
            zoom_due: Timer::new(None),
            zoom_animations: AtomicUsize::new(0),
            zoom_gate: tokio::sync::Mutex::new(()),
            ui_zoom: AtomicU64::new(1.0f64.to_bits()),
            ready_shown: AtomicBool::new(false),
            show_wanted: AtomicBool::new(false),
            was_minimized: AtomicBool::new(false),
            renderer_signaled: AtomicBool::new(false),
            exit_after_game: AtomicBool::new(false),
            quit_when_idle: AtomicBool::new(false),
            quit_prompt_open: AtomicBool::new(false),
        })
    }

    // Tells whether the views have said they are ready.
    pub fn renderer_signaled(&self) -> bool {
        self.renderer_signaled.load(Ordering::SeqCst)
    }

    // Tells whether the tray icon is up.
    pub fn tray_active(&self) -> bool {
        self.tray_active.load(Ordering::SeqCst)
    }

    // Gives the app handle the manager works for.
    pub(crate) fn app(&self) -> &App {
        &self.app
    }

    // Gives the backend state.
    fn state(&self) -> &BackendState {
        self.app.backend()
    }

    // Reads one behavior setting.
    fn behavior(&self, key: &str) -> Value {
        self.state().config.get(&format!("behavior.{key}"))
    }

    // Adds the tray icon once, marking it inactive again when it could not be made.
    pub fn create_tray(self: &Arc<Self>) {
        if self.tray_active.swap(true, Ordering::SeqCst) {
            return;
        }
        match tray::add(self.state()) {
            Ok(()) => log::info!("System tray created"),
            Err(e) => {
                self.tray_active.store(false, Ordering::SeqCst);
                log::error!("Failed to create system tray: {e}");
            }
        }
    }

    // Rebuilds the tray menu when the tray icon is up.
    pub fn update_tray_menu(self: &Arc<Self>) {
        if !self.tray_active.load(Ordering::SeqCst) {
            return;
        }
        tray::update(self.state());
    }

    // Removes the tray icon when it is up.
    pub fn destroy_tray(&self) {
        if self.tray_active.swap(false, Ordering::SeqCst) {
            tray::remove();
            log::info!("System tray destroyed");
        }
    }

    // Shows the main window and announces the restore.
    pub fn show_window(self: &Arc<Self>) {
        self.show_main_window(true);
    }

    // Shows the window for a second start, or saves the wish until the first reveal.
    pub fn show_asked(self: &Arc<Self>) {
        if super::updater::startup_update_active() || !self.ready_shown.load(Ordering::SeqCst) {
            self.show_wanted.store(true, Ordering::SeqCst);
            let missed = self.ready_shown.load(Ordering::SeqCst) && !super::updater::startup_update_active();
            if !missed || !self.show_wanted.swap(false, Ordering::SeqCst) {
                return;
            }
        }
        self.show_window();
    }

    // Shows the main window and cancels any pending exit, unless a start-up install holds it back.
    fn show_main_window(self: &Arc<Self>, announce_restore: bool) {
        self.exit_after_game.store(false, Ordering::SeqCst);
        self.quit_when_idle.store(false, Ordering::SeqCst);
        if super::updater::startup_update_active() {
            return;
        }
        native_window::show_main(self, announce_restore);
    }

    // Hides the main window to the tray.
    pub fn hide_window(self: &Arc<Self>) {
        native_window::hide_window(self);
    }

    // Waits up to five seconds for an active recording to finish saving before exit.
    pub fn finish_recording_before_exit(&self) {
        let overlay = self.state().overlay.clone();
        if overlay.active_recording_path().is_none() {
            return;
        }
        log::info!("Saving the active recording before exit.");
        if !overlay.stop_recording_and_wait(RECORDING_FINALIZE_TIMEOUT) {
            log::warn!(
                "The active recording did not finish saving within {}s of exit.",
                RECORDING_FINALIZE_TIMEOUT.as_secs()
            );
        }
    }

    // Minimizes the main window.
    pub fn minimize_window(self: &Arc<Self>) {
        native_window::minimize_window(self);
    }

    // Finishes any recording, saves playtime and settings, then ends the launcher.
    pub fn quit_app(&self) {
        self.is_quitting.store(true, Ordering::SeqCst);
        self.finish_recording_before_exit();
        crate::backend::library::game_file_ops::log_unfinished_work(&self.app);
        self.save_open_sessions();
        self.state().config.flush();
        super::logger::flush();
        exit(0);
    }

    // Tells whether the launcher is on its way out.
    pub fn is_quitting(&self) -> bool {
        self.is_quitting.load(Ordering::SeqCst)
    }

    // Marks the launcher as leaving without ending it yet.
    pub fn begin_exit(&self) {
        self.is_quitting.store(true, Ordering::SeqCst);
    }

    // Saves playtime, checkpointing while a game runs and closing sessions otherwise.
    fn save_open_sessions(&self) {
        let game = self.state().game.clone();
        if game.is_game_running() {
            game.playtime.checkpoint();
        } else {
            game.playtime.flush_all(&self.app);
        }
    }

    // Quits at once, or asks first when risky work runs, quitting straight away when Windows shuts down.
    pub fn request_quit(self: &Arc<Self>) {
        if self.is_quitting() {
            return;
        }
        if session_ending() {
            self.quit_app();
            return;
        }
        let me = Arc::clone(self);
        host::spawn(async move {
            match unfinished_risky_work(&me.app).await {
                Some(work) => me.confirm_quit(work),
                None => me.quit_app(),
            }
        });
    }

    // Asks whether to quit, keep running in the tray or cancel while risky work runs, once at a time.
    fn confirm_quit(self: &Arc<Self>, work: RiskyWork) {
        if self.quit_prompt_open.swap(true, Ordering::SeqCst) {
            native_window::focus();
            return;
        }
        log::info!(
            "Quit requested during a {} ({}). Asking first.",
            work.op.label(),
            work.game_id.as_deref().unwrap_or("launcher")
        );
        use rfd::{AsyncMessageDialog, MessageButtons, MessageDialogResult, MessageLevel};
        let name = work
            .game_id
            .as_deref()
            .map(|id| game_profiles::display_name(game_profiles::profile(id)).to_string());
        let mut dialog = AsyncMessageDialog::new()
            .set_title("Quit Peebify?")
            .set_description(work.op.warning(name.as_deref().unwrap_or("The game")))
            .set_level(MessageLevel::Warning)
            .set_buttons(MessageButtons::YesNoCancelCustom(
                KEEP_IN_TRAY_LABEL.to_string(),
                QUIT_ANYWAY_LABEL.to_string(),
                CANCEL_QUIT_LABEL.to_string(),
            ));
        if let Some(hwnd) = shown_main() {
            dialog = dialog.set_parent(&Owner(hwnd));
        }
        let me = Arc::clone(self);
        std::thread::spawn(move || {
            let result = host::runtime().block_on(dialog.show());
            me.quit_prompt_open.store(false, Ordering::SeqCst);
            match result {
                MessageDialogResult::Custom(choice) if choice == QUIT_ANYWAY_LABEL => {
                    log::info!("Quit confirmed during a {}.", work.op.label());
                    me.quit_app();
                }
                MessageDialogResult::Custom(choice) if choice == KEEP_IN_TRAY_LABEL => {
                    me.hide_window();
                }
                _ => log::info!("Quit cancelled."),
            }
        });
    }

    // Tells whether a download job or an uninstall still runs.
    fn has_unfinished_work(&self) -> bool {
        let state = self.state();
        state.engine.queue.is_busy()
            || game_profiles::GAME_IDS
                .iter()
                .any(|id| crate::backend::library::game_file_ops::is_uninstalling(id))
    }

    // Keeps the launcher in the tray and quits once the remaining work and the game are done.
    fn quit_when_work_finishes(self: &Arc<Self>) {
        log::info!("Other work is still running, so the launcher waits in the tray and exits when it finishes.");
        self.create_tray();
        if self.quit_when_idle.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = Arc::clone(self);
        host::spawn(async move {
            loop {
                tokio::time::sleep(QUIT_WHEN_IDLE_POLL).await;
                if !me.quit_when_idle.load(Ordering::SeqCst) {
                    return;
                }
                if !me.has_unfinished_work() && !me.state().game.is_game_running() {
                    break;
                }
            }
            if me.quit_when_idle.swap(false, Ordering::SeqCst) {
                log::info!("The remaining work finished. Exiting now.");
                me.quit_app();
            }
        });
    }

    // Tells the views and background work whether the window is put away or back.
    fn notify_power_save(&self, suspended: bool) {
        BACKGROUNDED.store(suspended, Ordering::SeqCst);
        super::platform::window_backgrounded(suspended);
        if let Some(state) = self.app.try_backend().filter(|_| !suspended) {
            state.wallpaper.window_shown();
        }
        let _ = self.app.emit("renderer-power-save", suspended);
    }

    // Does the after-launch action the user chose: tray, close or minimize.
    pub fn perform_launch_action(self: &Arc<Self>) {
        let action = self.behavior("launchAction");
        let action = action.as_str().unwrap_or("minimize");
        log::info!("Performing post-launch action: \"{action}\"");
        match action {
            "tray" => self.hide_window(),
            "close" => self.close_until_game_exits(),
            "minimize" => native_window::minimized_quietly(self),
            _ => {}
        }
    }

    // Closes the launcher for the running game, leaving it tracking playtime until the game exits.
    fn close_until_game_exits(self: &Arc<Self>) {
        if !self.state().game.is_game_running() {
            if self.has_unfinished_work() {
                self.hide_window();
                self.quit_when_work_finishes();
            } else {
                self.quit_app();
            }
            return;
        }
        self.exit_after_game.store(true, Ordering::SeqCst);
        self.destroy_tray();
        native_window::hide();
        native_window::resting(self, true);
        self.notify_power_save(true);
        log::info!("Launcher closed for the game. It keeps tracking playtime and exits when the game does.");
    }

    // Quits after the game when the launcher was closed for it, waiting for unfinished work first.
    pub fn exit_if_closed_for_game(self: &Arc<Self>) {
        if !self.exit_after_game.swap(false, Ordering::SeqCst) {
            return;
        }
        log::info!("Game closed after the launcher was closed for it. Exiting now.");
        if self.has_unfinished_work() {
            self.quit_when_work_finishes();
        } else {
            self.quit_app();
        }
    }

    // Shows the launcher again after the game closes, unless the user turned that off.
    pub fn reopen_after_game(self: &Arc<Self>) {
        if self.exit_after_game.load(Ordering::SeqCst) {
            return;
        }
        if self.behavior("reopenAfterGameClose") == Value::Bool(false) {
            return;
        }
        log::info!("Reopening launcher after game close");
        self.show_window();
    }

    // Does the close action the user chose and tells whether the close was handled.
    pub fn handle_close_requested(self: &Arc<Self>) -> bool {
        if self.is_quitting.load(Ordering::SeqCst) {
            return false;
        }
        match self.behavior("closeAction").as_str().unwrap_or("close") {
            "minimize" => native_window::minimized_quietly(self),
            "tray" => self.hide_window(),
            _ => self.request_quit(),
        }
        true
    }

    // Saves the window size and position half a second after the last change, when remembered.
    pub fn schedule_window_state_save(self: &Arc<Self>) {
        if self.behavior("rememberWindowState") == Value::Bool(false) {
            return;
        }
        self.rearm(|me| &me.save_due, Duration::from_millis(500), |me| native_window::save_state(me));
    }

    // Pushes a timer's deadline back and runs the action once it passes without another push.
    fn rearm(self: &Arc<Self>, timer: fn(&WindowManager) -> &Timer, delay: Duration, act: fn(&WindowManager)) {
        if timer(self).lock().replace(std::time::Instant::now() + delay).is_some() {
            return;
        }
        let me = Arc::clone(self);
        host::spawn(async move {
            loop {
                let wait = {
                    let mut due = timer(&me).lock();
                    match due.map(|at| at.saturating_duration_since(std::time::Instant::now())) {
                        Some(wait) if !wait.is_zero() => wait,
                        _ => {
                            *due = None;
                            break;
                        }
                    }
                };
                tokio::time::sleep(wait).await;
            }
            act(&me);
        });
    }

    // Opens the main window at its saved place.
    pub fn restore_window_state(&self) {
        native_window::open(self);
    }

    // Gives the interface zoom now applied.
    fn ui_zoom(&self) -> f64 {
        f64::from_bits(self.ui_zoom.load(Ordering::SeqCst))
    }

    // Reads the interface size the user chose.
    fn user_ui_scale(&self) -> f64 {
        parse_ui_scale(&self.behavior("uiScale"))
    }

    // Applies the interface size again, one change at a time.
    pub fn apply_ui_scale(self: &Arc<Self>) {
        let me = Arc::clone(self);
        host::spawn(async move {
            let _turn = me.zoom_gate.lock().await;
            native_window::rezoom(&me).await;
        });
    }

    // Checks the zoom for the window's monitor shortly after a move, unless a zoom animation runs.
    pub fn schedule_zoom_check(self: &Arc<Self>) {
        if self.zoom_animations.load(Ordering::SeqCst) > 0 {
            return;
        }
        self.rearm(|me| &me.zoom_due, Duration::from_millis(400), |me| native_window::rezoom_for_monitor(me));
    }

    // Logs each monitor and the main window's place and zoom.
    pub fn log_display_environment(&self) {
        let screens = screens();
        if screens.is_empty() {
            log::warn!("display: Windows listed no monitors");
        }
        for (index, screen) in screens.iter().enumerate() {
            let (full, work) = (screen.full, screen.work);
            log::info!(
                "display: monitor {index} at {},{} size {}x{} scale {} work area {},{} {}x{}",
                full.x,
                full.y,
                full.w,
                full.h,
                screen.scale,
                work.x,
                work.y,
                work.w,
                work.h
            );
        }
        match native_window::rect() {
            Some(bounds) => log::info!(
                "display: main window at {},{} size {}x{} zoom {} maximized {}",
                bounds.x,
                bounds.y,
                bounds.w,
                bounds.h,
                self.ui_zoom(),
                native_window::maximized()
            ),
            None => log::info!("display: the main window opens at interface zoom {}", self.ui_zoom()),
        }
    }

    // Reveals the main window in the background.
    fn reveal_main_window(self: &Arc<Self>, full: bool) {
        let me = Arc::clone(self);
        host::spawn(async move { native_window::reveal(&me, full) });
    }

    // Marks that the views are ready and tells whether they already were.
    pub fn mark_renderer_signaled(&self) -> bool {
        self.renderer_signaled.swap(true, Ordering::SeqCst)
    }

    // Shows the window the first time it is ready, as the boot action, a relaunch or a second start asks.
    pub fn ready_to_show(self: &Arc<Self>, source: ReadySource) {
        if super::updater::startup_update_active() {
            log::info!("ready-to-show from {}: deferred while the pre-window update runs.", source.label());
            return;
        }
        if !self.ready_shown.swap(true, Ordering::SeqCst) {
            log::info!("ready-to-show from {}.", source.label());
            let is_boot_launch = super::platform::is_boot_launch();
            let start_on_boot = self.behavior("startOnBoot") == Value::Bool(true);
            if self.show_wanted.swap(false, Ordering::SeqCst) {
                log::info!("ready-to-show: a second start asked for the window, so it opens");
                self.reveal_main_window(true);
            } else if is_boot_launch && start_on_boot {
                let action = self.behavior("startOnBootAction");
                let action = action.as_str().unwrap_or("open");
                log::info!("ready-to-show: boot launch, action={action}");
                match action {
                    "minimized" => native_window::show_minimized(self),
                    "tray" => self.hide_window(),
                    _ => self.reveal_main_window(true),
                }
            } else {
                self.reveal_main_window(false);
            }
        } else {
            log::debug!("ready-to-show from {}: already shown, leaving window visibility unchanged.", source.label());
        }
    }
}

// ------------ The Main Window ------------
// What other backend code asks of the main window, dialogs owned by it while it is shown, and ending or restarting
// the launcher, which the main thread carries out.

#[derive(Clone, Copy)]
pub(crate) struct MainView {
    pub(crate) visible: Option<bool>,
    pub(crate) minimized: Option<bool>,
    pub(crate) focused: Option<bool>,
}

// Gives whether the main window is visible, minimized and focused.
pub(crate) fn main_view() -> Option<MainView> {
    native_window::main_view()
}

struct Owner(NonZeroIsize);

impl HasWindowHandle for Owner {
    // Gives the owner window handle for a dialog.
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let raw = RawWindowHandle::Win32(Win32WindowHandle::new(self.0));
        Ok(unsafe { WindowHandle::borrow_raw(raw) })
    }
}

impl HasDisplayHandle for Owner {
    // Gives the Windows display handle for a dialog.
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::windows())
    }
}

// Gives the main window handle while it is shown and not minimized.
pub(crate) fn shown_main() -> Option<NonZeroIsize> {
    let view = native_window::main_view()?;
    let shown = view.visible == Some(true) && view.minimized != Some(true);
    native_window::hwnd().filter(|_| shown).and_then(NonZeroIsize::new)
}

// Makes a file dialog owned by the given window, when there is one.
pub(crate) fn parent_dialog(hwnd: Option<NonZeroIsize>, dialog: rfd::AsyncFileDialog) -> rfd::AsyncFileDialog {
    match hwnd {
        Some(hwnd) => dialog.set_parent(&Owner(hwnd)),
        None => dialog,
    }
}

// Asks the main thread to end the launcher with this exit code.
pub(crate) fn exit(code: i32) {
    native::request_exit(code);
}

// Asks the main thread to restart the launcher.
pub(crate) fn restart() {
    native::request_restart();
}

// Hides the main window.
pub(crate) fn hide_main() {
    native_window::hide();
}

// ------------ Quit Confirmation ------------
// Some jobs are risky to cut off (moves, uninstalls, unpacking, patching, repairs). Quitting while one runs asks first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RiskyOp {
    Move,
    Uninstall,
    Unpack,
    Patch,
    Repair,
}

impl RiskyOp {
    // Returns the short word the log uses for this risky job.
    fn label(self) -> &'static str {
        match self {
            RiskyOp::Move => "move",
            RiskyOp::Uninstall => "uninstall",
            RiskyOp::Unpack => "unpack",
            RiskyOp::Patch => "update",
            RiskyOp::Repair => "repair",
        }
    }

    // Gives the warning the quit prompt shows for this risky job.
    fn warning(self, name: &str) -> String {
        match self {
            RiskyOp::Move => format!(
                "{name} is still being moved. If you quit now, the move is undone and has to start over."
            ),
            RiskyOp::Uninstall => format!(
                "{name} is still being uninstalled. If you quit now, its folder is left partly removed."
            ),
            RiskyOp::Unpack => format!(
                "{name} is still being unpacked. If you quit now, the unpack has to start over."
            ),
            RiskyOp::Patch => format!(
                "{name} is still being updated. If you quit now, it can't be played until the update finishes."
            ),
            RiskyOp::Repair => format!(
                "{name} is still being repaired. If you quit now, it can't be played until the repair finishes."
            ),
        }
    }
}

#[derive(Debug)]
struct RiskyWork {
    game_id: Option<String>,
    op: RiskyOp,
}

// Tells which risky job the current download job is, or nothing when paused or safe to stop.
fn risky_job(op_type: &str, kind: &str, job: Option<&Value>) -> Option<RiskyOp> {
    match op_type {
        "move" => return Some(RiskyOp::Move),
        "repair" => return Some(RiskyOp::Repair),
        _ => {}
    }
    let job = job?;
    if job["paused"] == Value::Bool(true) {
        return None;
    }
    match job["phase"].as_str().unwrap_or_default() {
        "extracting" => Some(RiskyOp::Unpack),
        "moving" => Some(RiskyOp::Move),
        "repairing" => Some(RiskyOp::Repair),
        "downloading" | "patching" | "finalizing" if kind == "update" => Some(RiskyOp::Patch),
        _ => None,
    }
}

// Finds risky work still running: an uninstall or a risky queue job.
async fn unfinished_risky_work(app: &App) -> Option<RiskyWork> {
    if let Some(id) = game_profiles::GAME_IDS
        .iter()
        .find(|id| crate::backend::library::game_file_ops::is_uninstalling(id))
    {
        return Some(RiskyWork {
            game_id: Some((*id).to_string()),
            op: RiskyOp::Uninstall,
        });
    }
    let meta = app.backend().engine.queue.current_meta()?;
    let board = crate::backend::downloads::queue::get_state().await.unwrap_or(Value::Null);
    let job = board["jobs"]
        .as_array()
        .and_then(|jobs| jobs.iter().find(|j| j["gameId"] == meta.game_id.as_str()));
    risky_job(&meta.op_type, &meta.kind, job).map(|op| RiskyWork {
        game_id: Some(meta.game_id),
        op,
    })
}

// Tells whether Windows is shutting down.
fn session_ending() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};
    unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
}

// Waits until the views are ready, at most twenty seconds, plus a short grace to subscribe.
pub(crate) async fn wait_for_renderer(app: &App) {
    const RENDERER_WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);
    const RENDERER_POLL: std::time::Duration = std::time::Duration::from_millis(100);
    const RENDERER_SUBSCRIBE_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

    let started = std::time::Instant::now();
    loop {
        let signaled = app
            .try_backend()
            .map(|s| s.window.renderer_signaled())
            .unwrap_or(false);
        if signaled || started.elapsed() >= RENDERER_WAIT_LIMIT {
            break;
        }
        tokio::time::sleep(RENDERER_POLL).await;
    }
    tokio::time::sleep(RENDERER_SUBSCRIBE_GRACE).await;
}

// ------------ Window Commands ------------
// The channels the views' title bar buttons call through rpc.

// Gives the window manager.
fn manager(app: &App) -> Arc<WindowManager> {
    app.backend().window.clone()
}

// Minimizes the main window for the title bar button.
pub(in crate::backend) async fn minimize_window(app: &App) -> Result<Value, String> {
    manager(app).minimize_window();
    Ok(ok_response())
}

// Does the close action for the title bar button.
pub(in crate::backend) async fn close_window(app: &App) -> Result<Value, String> {
    manager(app).handle_close_requested();
    Ok(ok_response())
}

// Maximizes or restores the main window and tells which it now is.
pub(in crate::backend) async fn toggle_maximize_window(_app: &App) -> Result<Value, String> {
    Ok(ok_with(json!({ "maximized": native_window::toggle_maximize() })))
}

// Gives the main window's state for the views.
pub(in crate::backend) async fn get_window_state(_app: &App) -> Result<Value, String> {
    Ok(ok_with(native_window::window_state()))
}

// ------------ Handoff ------------
// The update splash hands the screen to the launcher without a gap: the launcher says through a named event when its
// window is up, so the splash only closes once it is showing.
pub const LAUNCHER_SHOWN_EVENT: &str = r"Local\PeebifyLauncherShown";

// Sets the named event that tells the update splash the launcher window is up.
fn signal_launcher_shown() {
    if let Some(event) = super::process_utils::NamedEvent::create(LAUNCHER_SHOWN_EVENT) {
        event.set();
    }
}

// ------------ Window Manager Tests ------------
// Covers which jobs ask before quitting, and a show asked before the first reveal waiting for it.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_show_asked_before_the_first_reveal_waits_for_it_and_one_after_shows_at_once() {
        let manager = WindowManager::new(App::new());
        manager.show_asked();
        assert!(manager.show_wanted.load(Ordering::SeqCst));
        assert!(manager.show_wanted.swap(false, Ordering::SeqCst), "the reveal takes the wish once");
        manager.ready_shown.store(true, Ordering::SeqCst);
        manager.show_asked();
        assert!(!manager.show_wanted.load(Ordering::SeqCst));
    }

    fn board_job(phase: &str, paused: bool) -> Value {
        json!({ "gameId": "wuwa", "phase": phase, "paused": paused })
    }

    #[test]
    fn moves_and_repairs_always_ask_before_quitting() {
        assert_eq!(risky_job("move", "move", None), Some(RiskyOp::Move));
        assert_eq!(
            risky_job("repair", "repair", Some(&board_job("downloading", true))),
            Some(RiskyOp::Repair)
        );
    }

    #[test]
    fn unpacking_and_in_place_updates_ask_before_quitting() {
        let unpacking = board_job("extracting", false);
        assert_eq!(risky_job("download", "install", Some(&unpacking)), Some(RiskyOp::Unpack));
        let patching = board_job("downloading", false);
        assert_eq!(risky_job("download", "update", Some(&patching)), Some(RiskyOp::Patch));
        let finalizing = board_job("finalizing", false);
        assert_eq!(risky_job("download", "update", Some(&finalizing)), Some(RiskyOp::Patch));
        let repairing = board_job("repairing", false);
        assert_eq!(risky_job("cleanup", "cleanup", Some(&repairing)), Some(RiskyOp::Repair));
    }

    #[test]
    fn plain_downloads_and_idle_jobs_quit_without_asking() {
        let downloading = board_job("downloading", false);
        assert_eq!(risky_job("download", "install", Some(&downloading)), None);
        assert_eq!(risky_job("download", "update", Some(&board_job("queued", false))), None);
        assert_eq!(risky_job("download", "update", Some(&board_job("downloading", true))), None);
        assert_eq!(risky_job("download", "update", Some(&board_job("done", false))), None);
        assert_eq!(risky_job("download", "update", None), None);
        assert_eq!(risky_job("cleanup", "cleanup", Some(&board_job("scanning", false))), None);
    }
}
