// ------------ Window Manager ------------
// Looks after the main window and the tray icon: showing, hiding and minimizing, remembering size and position, the
// Interface size, and deciding when it is safe to quit.

use std::num::NonZeroIsize;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use peebify_ui::thread::Ui;
use peebify_ui::window::WindowId;
use peebify_ui::{frame, Px};
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, RawWindowHandle, Win32WindowHandle, WindowHandle,
};
use serde_json::{json, Value};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::{RegisterPowerSettingNotification, POWERBROADCAST_SETTING};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, RegisterClassW, SetWindowPos,
    DEVICE_NOTIFY_WINDOW_HANDLE, GWL_EXSTYLE, GW_HWNDPREV, HWND_MESSAGE, MSG, PBT_POWERSETTINGCHANGE, SWP_NOACTIVATE,
    SWP_NOZORDER, WM_POWERBROADCAST, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};
use windows_sys::core::GUID;

use crate::backend::library::game_profiles;
use crate::backend::system::host::{self, App};
use crate::backend::system::tray;
use crate::backend::{ok_response, ok_with, BackendState};
use crate::views::assets::Phase;
use crate::views::text::t;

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
pub(crate) const QUIT_ASK_EVENT: &str = "quit-confirm";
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

    // Sets the tray icon's tooltip to the launcher's live fact when the icon is up.
    pub fn update_tray_tip(&self) {
        if self.tray_active.load(Ordering::SeqCst) {
            tray::refresh_tip(self.state());
        }
    }

    // Tells whether the launcher waits in the tray to quit once its work is done.
    pub fn quit_pending(&self) -> bool {
        self.quit_when_idle.load(Ordering::SeqCst)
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
        show_main(self, announce_restore);
    }

    // Hides the main window to the tray.
    pub fn hide_window(self: &Arc<Self>) {
        hide_window(self);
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
        minimize_native(self);
    }

    // Finishes any recording, saves playtime and settings, then ends the launcher.
    pub fn quit_app(&self) {
        self.is_quitting.store(true, Ordering::SeqCst);
        self.finish_recording_before_exit();
        crate::backend::library::file_ops::log_unfinished_work(&self.app);
        self.save_open_sessions();
        self.state().config.flush();
        crate::backend::library::discord::shutdown();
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

    // Asks whether to quit, keep running in the tray or cancel while risky work runs, asking again on a repeat.
    fn confirm_quit(self: &Arc<Self>, work: RiskyWork) {
        let in_app = hwnd().is_some() && self.renderer_signaled();
        if self.quit_prompt_open.swap(true, Ordering::SeqCst) {
            self.bring_forward();
            if in_app {
                self.ask_views(&work);
            }
            return;
        }
        log::info!(
            "Quit requested during a {} ({}). Asking first.",
            work.op.label(),
            work.game_id.as_deref().unwrap_or("launcher")
        );
        if !in_app {
            self.confirm_quit_natively(work);
            return;
        }
        self.bring_forward();
        self.ask_views(&work);
    }

    // Asks the views to open the launcher's own quit prompt for the risky work.
    fn ask_views(&self, work: &RiskyWork) {
        let ask = json!({ "kind": work.op.kind(), "gameId": work.game_id });
        let _ = self.app.emit(QUIT_ASK_EVENT, ask);
    }

    // Shows and focuses the main window from the tray or taskbar, or just focuses it when already shown.
    fn bring_forward(self: &Arc<Self>) {
        if shown_main().is_some() {
            focus();
        } else {
            self.show_window();
        }
    }

    // Carries out the answer to the launcher's own quit prompt and lets the next quit ask again.
    pub fn answer_quit(self: &Arc<Self>, answer: QuitAnswer) {
        self.quit_prompt_open.store(false, Ordering::SeqCst);
        match answer {
            QuitAnswer::Quit => {
                log::info!("Quit confirmed while risky work runs.");
                self.quit_app();
            }
            QuitAnswer::Tray => self.hide_window(),
            QuitAnswer::Cancel => log::info!("Quit cancelled."),
        }
    }

    // Asks through a Windows dialog, for when the views are not there to ask.
    fn confirm_quit_natively(self: &Arc<Self>, work: RiskyWork) {
        use rfd::{AsyncMessageDialog, MessageButtons, MessageDialogResult, MessageLevel};
        let (keep, quit) = (t("app.quit.keepInTray"), t("app.quit.quitAnyway"));
        let mut dialog = AsyncMessageDialog::new()
            .set_title(t("app.quit.title"))
            .set_description(crate::views::events::quit_warning(work.op.kind(), work.game_id.as_deref()))
            .set_level(MessageLevel::Warning)
            .set_buttons(MessageButtons::YesNoCancelCustom(keep.clone(), quit.clone(), t("common.cancel")));
        if let Some(hwnd) = shown_main() {
            dialog = dialog.set_parent(&Owner(hwnd));
        }
        let me = Arc::clone(self);
        std::thread::spawn(move || {
            let answer = match host::runtime().block_on(dialog.show()) {
                MessageDialogResult::Custom(choice) if choice == quit => QuitAnswer::Quit,
                MessageDialogResult::Custom(choice) if choice == keep => QuitAnswer::Tray,
                _ => QuitAnswer::Cancel,
            };
            me.answer_quit(answer);
        });
    }

    // Tells whether a download job or an uninstall still runs.
    fn has_unfinished_work(&self) -> bool {
        let state = self.state();
        state.engine.queue.is_busy()
            || game_profiles::GAME_IDS
                .iter()
                .any(|id| crate::backend::library::file_ops::is_uninstalling(id))
    }

    // Keeps the launcher in the tray and quits once the remaining work and the game are done.
    fn quit_when_work_finishes(self: &Arc<Self>) {
        log::info!("Other work is still running, so the launcher waits in the tray and exits when it finishes.");
        self.create_tray();
        if self.quit_when_idle.swap(true, Ordering::SeqCst) {
            return;
        }
        self.update_tray_menu();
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
        if self.tray_active() && action != "close" {
            log::info!("Skipping the post-launch action \"{action}\": the launcher is already in the tray.");
            return;
        }
        log::info!("Performing post-launch action: \"{action}\"");
        match action {
            "tray" => self.hide_window(),
            "close" => self.close_until_game_exits(),
            "minimize" => minimized_quietly(self),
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
        hide();
        resting(self, true);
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
            "minimize" => minimized_quietly(self),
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
        self.rearm(|me| &me.save_due, Duration::from_millis(500), |me| save_state(me));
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
        open(self);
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
            rezoom(&me).await;
        });
    }

    // Checks the zoom for the window's monitor shortly after a move, unless a zoom animation runs.
    pub fn schedule_zoom_check(self: &Arc<Self>) {
        if self.zoom_animations.load(Ordering::SeqCst) > 0 {
            return;
        }
        self.rearm(|me| &me.zoom_due, Duration::from_millis(400), |me| rezoom_for_monitor(me));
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
        match rect() {
            Some(bounds) => log::info!(
                "display: main window at {},{} size {}x{} zoom {} maximized {}",
                bounds.x,
                bounds.y,
                bounds.w,
                bounds.h,
                self.ui_zoom(),
                maximized()
            ),
            None => log::info!("display: the main window opens at interface zoom {}", self.ui_zoom()),
        }
    }

    // Reveals the main window in the background.
    fn reveal_main_window(self: &Arc<Self>, full: bool) {
        let me = Arc::clone(self);
        host::spawn(async move { reveal(&me, full) });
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
                    "minimized" => show_minimized(self),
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
}

// Gives whether the main window is visible and minimized.
pub(crate) fn main_view() -> Option<MainView> {
    native_main_view()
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
    let view = native_main_view()?;
    let shown = view.visible == Some(true) && view.minimized != Some(true);
    hwnd().filter(|_| shown).and_then(NonZeroIsize::new)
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
    host::request_exit(code);
}

// Asks the main thread to restart the launcher.
pub(crate) fn restart() {
    host::request_restart();
}

// Hides the main window.
pub(crate) fn hide_main() {
    hide();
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

    // Names the risky job for the views, which word its warning.
    fn kind(self) -> &'static str {
        match self {
            RiskyOp::Move => "move",
            RiskyOp::Uninstall => "uninstall",
            RiskyOp::Unpack => "unpack",
            RiskyOp::Patch => "patch",
            RiskyOp::Repair => "repair",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuitAnswer {
    Quit,
    Tray,
    Cancel,
}

impl QuitAnswer {
    // Reads the views' answer, taking anything unknown as Cancel.
    pub fn from_word(word: &str) -> QuitAnswer {
        match word {
            "quit" => QuitAnswer::Quit,
            "tray" => QuitAnswer::Tray,
            _ => QuitAnswer::Cancel,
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
        .find(|id| crate::backend::library::file_ops::is_uninstalling(id))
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

// Carries out the answer the views' quit prompt gave.
pub(in crate::backend) async fn quit_prompt_answer(app: &App, args: &[Value]) -> Result<Value, String> {
    manager(app).answer_quit(QuitAnswer::from_word(args.first().and_then(Value::as_str).unwrap_or_default()));
    Ok(ok_response())
}

// Does the close action for the title bar button.
pub(in crate::backend) async fn close_window(app: &App) -> Result<Value, String> {
    manager(app).handle_close_requested();
    Ok(ok_response())
}

// Maximizes or restores the main window and tells which it now is.
pub(in crate::backend) async fn toggle_maximize_window(_app: &App) -> Result<Value, String> {
    Ok(ok_with(json!({ "maximized": toggle_maximize() })))
}

// Gives the main window's state for the views.
pub(in crate::backend) async fn get_window_state(_app: &App) -> Result<Value, String> {
    Ok(ok_with(window_state()))
}

// ------------ Handoff ------------
// The update splash hands the screen to the launcher without a gap: the launcher says through a named event when its
// window is up, so the splash only closes once it is showing.
pub const LAUNCHER_SHOWN_EVENT: &str = r"Local\PeebifyLauncherShown";

// Sets the named event that tells the update splash the launcher window is up.
fn signal_launcher_shown() {
    if let Some(event) = super::process::NamedEvent::create(LAUNCHER_SHOWN_EVENT) {
        event.set();
    }
}

// ------------ Cover Watch ------------
// Notices when another window covers the main window or the display goes off, so what moves can pause, and rests the
// views a few seconds after the window is put away while a game runs.

// ------------ Resting While Playing ------------
// While a game runs and the launcher is put away, the views park the wallpaper and give back their GPU and image
// memory a few seconds later. Showing the window again plays the wallpaper on its own.

const REST_AFTER: std::time::Duration = std::time::Duration::from_secs(5);

// Rests the views five seconds later if a game still runs and the window is still put away.
pub fn rest_while_playing(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        tokio::time::sleep(REST_AFTER).await;
        let playing = app.try_backend().is_some_and(|state| state.game.is_any_game_active());
        if !playing || !RESTING.load(Ordering::SeqCst) {
            return;
        }
        log::info!("The launcher's views are resting while the game runs.");
        host::post(crate::views::rest);
    });
}

// ------------ Display Off ------------
// A message-only window on its own thread hears Windows turn the display off and on again.
// An off display pauses what moves, a dimmed one counts as on, and Windows tells the state once at start.

const CONSOLE_DISPLAY_STATE: GUID = GUID {
    data1: 0x6fe6_9556,
    data2: 0x704a,
    data3: 0x47a0,
    data4: [0x8f, 0x24, 0xc2, 0x8d, 0x93, 0x6f, 0xda, 0x47],
};
const DISPLAY_OFF: u8 = 0;
static DISPLAY_APP: OnceLock<App> = OnceLock::new();

// Starts the display watch thread once, logging when it cannot start.
pub fn start_display_watch(app: &App) {
    if DISPLAY_APP.set(app.clone()).is_err() {
        return;
    }
    if let Err(e) = std::thread::Builder::new().name("display-watch".to_string()).spawn(display_loop) {
        log::warn!("The display watch could not start, so a display that is off pauses nothing: {e}");
    }
}

// Makes the message-only window, registers for display state changes and pumps its messages.
fn display_loop() {
    let class: Vec<u16> = "PeebifyDisplayWatch".encode_utf16().chain([0]).collect();
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let mut wanted: WNDCLASSW = std::mem::zeroed();
        wanted.lpfnWndProc = Some(display_proc);
        wanted.hInstance = instance;
        wanted.lpszClassName = class.as_ptr();
        if RegisterClassW(&wanted) == 0 {
            log::warn!("The display watch has no window class, so a display that is off pauses nothing.");
            return;
        }
        let none = std::ptr::null_mut();
        let hwnd = CreateWindowExW(0, class.as_ptr(), class.as_ptr(), 0, 0, 0, 0, 0, HWND_MESSAGE, none, instance, std::ptr::null());
        if hwnd.is_null() {
            log::warn!("The display watch has no window, so a display that is off pauses nothing.");
            return;
        }
        RegisterPowerSettingNotification(hwnd, &CONSOLE_DISPLAY_STATE, DEVICE_NOTIFY_WINDOW_HANDLE);
        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, none, 0, 0) > 0 {
            DispatchMessageW(&message);
        }
    }
}

// Tells whether two GUIDs are equal.
fn same(a: &GUID, b: &GUID) -> bool {
    (a.data1, a.data2, a.data3, a.data4) == (b.data1, b.data2, b.data3, b.data4)
}

// Sends display-off to the views when Windows reports the display turning off or on.
unsafe extern "system" fn display_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message != WM_POWERBROADCAST || wparam as u32 != PBT_POWERSETTINGCHANGE || lparam == 0 {
        return DefWindowProcW(hwnd, message, wparam, lparam);
    }
    let setting = &*(lparam as *const POWERBROADCAST_SETTING);
    if same(&setting.PowerSetting, &CONSOLE_DISPLAY_STATE) && setting.DataLength >= 1 {
        let off = setting.Data[0] == DISPLAY_OFF;
        if let Some(app) = DISPLAY_APP.get() {
            let _ = app.emit("display-off", off);
        }
    }
    1
}

// ------------ Covered ------------
// Every second while the main window is shown but not in front, checks if it is covered or elsewhere.
// Otherwise it waits for a show, restore or focus loss. Only this sends window-covered.

const COVER_CHECK: std::time::Duration = std::time::Duration::from_secs(1);
static COVERED: AtomicBool = AtomicBool::new(false);
static COVER_WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

// Wakes the cover watch to check again at once.
fn wake_cover_watch() {
    COVER_WAKE.notify_one();
}

// Starts the loop that sends window-covered whenever the covered state changes.
pub fn start_cover_watch(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        loop {
            let watching = hwnd().filter(|hwnd| watchable(*hwnd as HWND));
            let covered = watching.is_some_and(|hwnd| covered_by_another(hwnd as HWND));
            if COVERED.swap(covered, Ordering::SeqCst) != covered {
                let _ = app.emit("window-covered", covered);
            }
            if watching.is_some() {
                let _ = tokio::time::timeout(COVER_CHECK, COVER_WAKE.notified()).await;
            } else {
                COVER_WAKE.notified().await;
            }
        }
    });
}

// Tells whether the window is worth watching: shown, not minimized, not in front and not resting.
fn watchable(hwnd: HWND) -> bool {
    !RESTING.load(Ordering::SeqCst)
        && unsafe { IsWindowVisible(hwnd) } != 0
        && unsafe { IsIconic(hwnd) } == 0
        && unsafe { GetForegroundWindow() } != hwnd
}

// Tells whether the window is on another desktop or one window above it covers it whole.
fn covered_by_another(ours: HWND) -> bool {
    if is_cloaked(ours) {
        return true;
    }
    let Some(mine) = frame_rect(ours) else {
        return false;
    };
    let own_pid = std::process::id();
    let mut above = unsafe { GetWindow(ours, GW_HWNDPREV) };
    while !above.is_null() {
        if covers(above, &mine, own_pid) {
            return true;
        }
        above = unsafe { GetWindow(above, GW_HWNDPREV) };
    }
    false
}

// Tells whether a visible, solid window of another process covers the given rectangle whole.
fn covers(hwnd: HWND, mine: &RECT, own_pid: u32) -> bool {
    if unsafe { IsWindowVisible(hwnd) } == 0 || unsafe { IsIconic(hwnd) } != 0 || is_cloaked(hwnd) {
        return false;
    }
    let style = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    if style & (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) != 0 {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
    if pid == own_pid {
        return false;
    }
    frame_rect(hwnd).is_some_and(|r| {
        r.left <= mine.left && r.top <= mine.top && r.right >= mine.right && r.bottom >= mine.bottom
    })
}

// Tells whether Windows hides the window, as on another virtual desktop.
fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    let read = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    };
    read == 0 && cloaked != 0
}

// Gives the window's visible frame, falling back to its plain rectangle, or nothing when empty.
fn frame_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let read = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut rect as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if read != 0 && unsafe { GetWindowRect(hwnd, &mut rect) } == 0 {
        return None;
    }
    (rect.right > rect.left && rect.bottom > rect.top).then_some(rect)
}

// ------------ Native Window ------------
// The window manager's acts on the views' main window: placing and opening it, showing, hiding, minimising and
// maximising it, its saved state, the Interface size and the close decision.

static HANDLE: AtomicIsize = AtomicIsize::new(0);
static MAXIMIZE_ON_SHOW: AtomicBool = AtomicBool::new(false);

// ------------ The Handle ------------
// The views set the window's handle when it opens; Windows answers questions about it from any thread.

// Records the main window's handle once the views have opened it.
pub(crate) fn set_hwnd(hwnd: isize) {
    HANDLE.store(hwnd, Ordering::SeqCst);
}

// Returns the main window's handle, or nothing before the window exists.
pub(crate) fn hwnd() -> Option<isize> {
    Some(HANDLE.load(Ordering::SeqCst)).filter(|hwnd| *hwnd != 0)
}

// Returns the main window's handle as a Windows handle, or nothing before it exists.
fn raw() -> Option<HWND> {
    hwnd().map(|hwnd| hwnd as HWND)
}

// Tells whether the main window is visible, answering no when there is no window.
pub(crate) fn visible() -> bool {
    raw().is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd) } != 0)
}

// Tells whether the main window is minimised to the taskbar.
fn minimized() -> bool {
    raw().is_some_and(|hwnd| unsafe { IsIconic(hwnd) } != 0)
}

// Tells whether the main window is maximised.
fn maximized() -> bool {
    raw().is_some_and(|hwnd| unsafe { IsZoomed(hwnd) } != 0)
}

// Returns the main window's outer rectangle in physical pixels, or nothing without a window.
fn rect() -> Option<Bounds> {
    window_rect(raw()?)
}

// Moves and resizes the main window, doing nothing during a quiet debug run.
fn place(bounds: Bounds) {
    if crate::backend::debug_quiet_run() {
        return;
    }
    if let Some(hwnd) = raw() {
        set_bounds(hwnd, bounds);
    }
}

// Returns the work area and scale of the monitor under the bounds' centre, else the primary one.
fn monitor_of(bounds: Bounds) -> Option<(Bounds, f64)> {
    monitor_at(bounds.centre()).or_else(primary)
}

// Runs a job on the UI thread with the main window, skipping it when that window is gone.
fn on_main(job: impl FnOnce(&mut Ui, WindowId) + Send + 'static) {
    host::post(move |ui| {
        if let Some(main) = crate::views::main_window(ui) {
            job(ui, main);
        }
    });
}

// ------------ Opening ------------
// Opens at the saved size and place, or the design size centred on the main monitor, at that monitor's zoom.
// A window saved maximised opens maximised on first show. A quiet debug run keeps it off screen and inactive.

// Works out the window's first size, place and zoom from the saved state and asks the views to open it.
fn open(manager: &WindowManager) {
    let saved = if manager.behavior("rememberWindowState") == Value::Bool(false) {
        Value::Null
    } else {
        manager.state().config.get("window")
    };
    let get = |key: &str| saved.get(key).and_then(Value::as_f64);
    let (w, h) = match (get("width"), get("height")) {
        (Some(w), Some(h)) if w > 0.0 && h > 0.0 => (w, h),
        _ => DESIGN_SIZE_LOGICAL,
    };
    let saved_at = get("x").zip(get("y")).map(|(x, y)| Bounds { x, y, w, h });
    if saved.is_object() {
        log::info!("display: restoring saved window state {saved}");
    }
    let zoom = zoom_for_landing_monitor(saved_at, manager.user_ui_scale());
    manager.ui_zoom.store(zoom.to_bits(), Ordering::SeqCst);
    let (w, h) = (w * zoom, h * zoom);
    let bounds = match saved_at.and_then(|at| place_on_monitors(Bounds { w, h, ..at })) {
        Some((bounds, centered)) => {
            if centered {
                log::info!(
                    "display: saved window bounds are off every monitor, centering at {},{}",
                    bounds.x,
                    bounds.y
                );
            }
            bounds
        }
        None => {
            let (area, scale) = primary().unwrap_or((Bounds { x: 0.0, y: 0.0, w: w * 1.2, h: h * 1.2 }, 1.0));
            let (w, h) = ((w * scale).min(area.w), (h * scale).min(area.h));
            Bounds { x: area.x + (area.w - w) / 2.0, y: area.y + (area.h - h) / 2.0, w, h }
        }
    };
    let bounds = fit_to_work_area(bounds, zoom).unwrap_or(bounds);
    MAXIMIZE_ON_SHOW.store(saved.get("maximized") == Some(&Value::Bool(true)), Ordering::SeqCst);
    let rect = Px {
        x: bounds.x.round() as i32,
        y: bounds.y.round() as i32,
        w: bounds.w.round() as i32,
        h: bounds.h.round() as i32,
    };
    let zoom = zoom as f32;
    let rect = if crate::backend::debug_quiet_run() { off_screen(rect) } else { rect };
    host::post(move |ui| crate::views::open_main(ui, rect, zoom));
}

// Moves a rectangle just past the right edge of the whole desktop so it cannot be seen.
fn off_screen(rect: Px) -> Px {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_XVIRTUALSCREEN};
    let right = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    Px { x: right + 64, ..rect }
}

// Shows the window as a tool window that never activates or joins the taskbar, for quiet debug runs.
fn show_quietly(ui: &mut Ui, main: WindowId) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    };
    if let Some(hwnd) = peebify_ui::window::hwnd(ui, main) {
        unsafe {
            let style = GetWindowLongPtrW(hwnd as HWND, GWL_EXSTYLE) as u32;
            let quiet = (style & !WS_EX_APPWINDOW) | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
            SetWindowLongPtrW(hwnd as HWND, GWL_EXSTYLE, quiet as isize);
        }
    }
    frame::show(ui, main, false);
}

// ------------ Showing And Hiding ------------

// Shows the main window, maximising it once if it was saved that way, and brings it forward when asked.
fn show(activate: bool) {
    let maximize = MAXIMIZE_ON_SHOW.swap(false, Ordering::SeqCst);
    on_main(move |ui, main| {
        if crate::backend::debug_quiet_run() {
            show_quietly(ui, main);
            return;
        }
        if maximize && !frame::maximized(ui, main) {
            frame::toggle_maximize(ui, main);
        } else if frame::maximized(ui, main) || !minimized() {
            frame::show(ui, main, activate);
        } else {
            frame::restore(ui, main);
        }
        if activate {
            frame::foreground(ui, main);
        }
    });
}

// Asks the views to draw their returning frame and then shows and activates the window.
fn show_drawn(held: bool) {
    host::post(move |ui| crate::views::returning(ui, held, Box::new(|| show(true))));
}

// Brings the window back from the tray or taskbar, pulls it on screen and leaves power save.
fn show_main(manager: &Arc<WindowManager>, announce_restore: bool) {
    if minimized() {
        manager.was_minimized.store(false, Ordering::SeqCst);
    }
    host::post(|_| {
        if let Some(hwnd) = raw().filter(|_| !crate::backend::debug_quiet_run()) {
            bring_on_screen(hwnd);
        }
    });
    show_drawn(announce_restore);
    resting(manager, false);
    manager.destroy_tray();
    manager.notify_power_save(false);
    if announce_restore {
        let _ = manager.app.emit("window-restored", Value::Null);
    }
}

// Shows the window at boot, either fully restored or just drawn, and signals that the launcher is shown.
fn reveal(manager: &Arc<WindowManager>, full: bool) {
    if full {
        manager.show_main_window(false);
    } else {
        show_drawn(false);
        if RESTING.load(Ordering::SeqCst) {
            resting(manager, false);
            manager.notify_power_save(false);
        }
    }
    log::info!("ready-to-show: the native window was shown at {} ms.", crate::backend::system::logger::since_boot_ms());
    signal_launcher_shown();
}

// Hides the main window.
pub(crate) fn hide() {
    on_main(|ui, main| frame::hide(ui, main));
}

// Hides the window to the tray, or minimises it when the tray icon is unavailable, and enters power save.
fn hide_window(manager: &Arc<WindowManager>) {
    manager.create_tray();
    if manager.tray_active() {
        hide();
    } else {
        log::warn!("The tray icon is unavailable, so the launcher is minimized instead of hidden.");
        on_main(|ui, main| {
            frame::minimize(ui, main);
            frame::show(ui, main, false);
        });
    }
    resting(manager, true);
    manager.notify_power_save(true);
}

// Minimises the window to the taskbar and enters power save.
fn minimized_quietly(manager: &WindowManager) {
    on_main(|ui, main| frame::minimize(ui, main));
    resting(manager, true);
    manager.notify_power_save(true);
}

// Shows the window already minimised, for a start in the taskbar, and enters power save.
fn show_minimized(manager: &WindowManager) {
    on_main(|ui, main| {
        frame::minimize(ui, main);
        frame::show(ui, main, false);
    });
    resting(manager, true);
    manager.notify_power_save(true);
}

// Carries out the minimise button as the user set it: to the tray, quit, or a plain minimise.
fn minimize_native(manager: &Arc<WindowManager>) {
    match manager.behavior("minimizeAction").as_str().unwrap_or("minimize") {
        "tray" => manager.hide_window(),
        "close" => manager.request_quit(),
        _ => minimized_quietly(manager),
    }
}

// Brings the main window to the foreground, except during a quiet debug run.
pub(crate) fn focus() {
    if crate::backend::debug_quiet_run() {
        return;
    }
    on_main(|ui, main| {
        frame::foreground(ui, main);
    });
}

// Marks the window as resting or awake and wakes the cover watch, which rests it while a game plays.
fn resting(manager: &WindowManager, low: bool) {
    RESTING.store(low, Ordering::SeqCst);
    wake_cover_watch();
    if low {
        rest_while_playing(&manager.app);
    }
}

// Wakes the cover watch when the window is activated.
pub(crate) fn activated() {
    wake_cover_watch();
}

// Toggles the window between maximised and restored and returns whether it will be maximised.
fn toggle_maximize() -> bool {
    let now = !maximized();
    on_main(|ui, main| {
        frame::toggle_maximize(ui, main);
    });
    now
}

// Returns whether the main window is visible and minimised, or nothing without a window.
fn native_main_view() -> Option<MainView> {
    hwnd()?;
    Some(MainView { visible: Some(visible()), minimized: Some(minimized()) })
}

// Returns whether the window is maximised and whether the launcher is in power save.
fn window_state() -> Value {
    json!({ "maximized": maximized(), "powerSave": is_backgrounded() })
}

// ------------ What The Window Tells ------------
// The views pass on what Windows says about the window: a resize (minimised, restored, a new display scale), a move,
// the ready signal of the boot reveal and its 8 s failsafe, and a close.

// Returns the window manager from the backend state, or nothing before the backend is built.
fn try_manager(app: &App) -> Option<Arc<WindowManager>> {
    app.try_backend().map(|state| state.window.clone())
}

// Notes that the views drew their first frame and lets the boot reveal go ahead.
pub(crate) fn views_ready(app: &App) {
    let Some(manager) = try_manager(app) else {
        return;
    };
    if !manager.mark_renderer_signaled() {
        log::info!("startup: the native window is ready at {} ms", crate::backend::system::logger::since_boot_ms());
    }
    manager.ready_to_show(ReadySource::Renderer);
}

// Shows the window if still hidden after the boot failsafe delay, unless the tray or an update holds it.
pub(crate) fn failsafe(app: &App) {
    let Some(manager) = try_manager(app) else {
        return;
    };
    if visible() || manager.tray_active() || crate::backend::system::updater::startup_update_active() {
        return;
    }
    manager.show_window();
    log::error!("FAILSAFE: the native window was still hidden after 8s, so it was shown");
}

// Enters or leaves power save on minimise and restore, then saves the state and rechecks the zoom.
pub(crate) fn resized(app: &App, rescaled: bool) {
    let Some(manager) = try_manager(app) else {
        return;
    };
    wake_cover_watch();
    let now = minimized();
    let was = manager.was_minimized.swap(now, Ordering::SeqCst);
    if now && !was {
        resting(&manager, true);
        manager.notify_power_save(true);
    } else if !now && (was || (RESTING.load(Ordering::SeqCst) && visible())) {
        resting(&manager, false);
        manager.notify_power_save(false);
        if was {
            let _ = manager.app.emit("window-restored", Value::Null);
        }
    }
    manager.schedule_window_state_save();
    if rescaled {
        manager.schedule_zoom_check();
    }
}

// Rechecks the zoom for the new monitor and saves the window state after a move.
pub(crate) fn moved(app: &App) {
    if let Some(manager) = try_manager(app) {
        manager.schedule_zoom_check();
        manager.schedule_window_state_save();
    }
}

// Passes the window's close request to the window manager's close decision.
pub(crate) fn close_requested(app: &App) {
    if let Some(manager) = try_manager(app) {
        manager.handle_close_requested();
    }
}

// ------------ Saved State ------------
// The size in design units (physical over the display scale and the zoom), the place in logical px, and whether it
// is maximised; a maximised window keeps the size and place it had before.

// Saves the window's size in design units, place and maximised flag, keeping the old size while maximised.
fn save_state(manager: &WindowManager) {
    if minimized() || !visible() {
        return;
    }
    let Some(bounds) = rect() else {
        return;
    };
    let scale = monitor_of(bounds).map_or(1.0, |(_, scale)| scale);
    let zoom = manager.ui_zoom();
    let is_maximized = maximized();
    let (design_w, design_h) = (bounds.w / scale / zoom, bounds.h / scale / zoom);
    if !is_maximized && (design_w <= 0.0 || design_h <= 0.0) {
        return;
    }
    let current = manager.state().config.get("window");
    let pick = |key: &str, live: f64| {
        if is_maximized {
            current.get(key).cloned().unwrap_or(Value::Null)
        } else {
            json!(live.round())
        }
    };
    let saved = json!({
        "width": pick("width", design_w),
        "height": pick("height", design_h),
        "x": pick("x", bounds.x / scale),
        "y": pick("y", bounds.y / scale),
        "maximized": is_maximized,
    });
    crate::backend::system::config::set_config_value(&manager.app, "window", saved);
}

// ------------ Interface Size ------------
// The zoom for the monitor the window is on. A change runs the views' scale transition: freeze, grow the window first
// when zooming in, scale over 240 ms, then the new zoom with the final size; a maximised window swaps under a veil.

// Returns the interface zoom for the monitor the window is on, or nothing while minimised.
fn zoom_here(manager: &WindowManager) -> Option<f64> {
    if minimized() {
        return None;
    }
    let (area, scale) = monitor_of(rect()?)?;
    Some(interface_zoom(area, scale, manager.user_ui_scale()))
}

// Asks the views to run one phase of the scale transition.
fn phase(phase: Phase) {
    host::post(move |ui| crate::views::rescale(ui, phase));
}

// Stores the new interface zoom, applies it in the views and then places the window at the given bounds.
fn set_zoom(manager: &WindowManager, zoom: f64, focus: bool, then: Option<Bounds>) {
    let previous = manager.ui_zoom.swap(zoom.to_bits(), Ordering::SeqCst);
    if f64::from_bits(previous) != zoom {
        log::info!("display: interface zoom {} -> {zoom}", f64::from_bits(previous));
    }
    let zoom = zoom as f32;
    host::post(move |ui| {
        crate::views::rescale(ui, Phase::Zoom { zoom, focus });
        if let Some(bounds) = then {
            place(bounds);
        }
    });
}

// Animates the window to the zoom of its current monitor, using a veil for a maximised window.
async fn rezoom(manager: &WindowManager) {
    let Some(to) = zoom_here(manager) else {
        return;
    };
    let from = manager.ui_zoom();
    if to == from {
        return;
    }
    manager.zoom_animations.fetch_add(1, Ordering::SeqCst);
    if maximized() {
        phase(Phase::Darken);
        tokio::time::sleep(SCALE_FADE).await;
        set_zoom(manager, to, false, None);
        tokio::time::sleep(SCALE_SETTLE).await;
        phase(Phase::Lighten);
    } else if let Some(start) = rect() {
        let ratio = to / from;
        let end = Bounds { w: start.w * ratio, h: start.h * ratio, ..start };
        let end = fit_to_work_area(end, to).unwrap_or(end);
        phase(Phase::Pin);
        tokio::time::sleep(SCALE_PIN).await;
        if ratio > 1.0 {
            place(end);
        }
        tokio::time::sleep(SCALE_SETTLE).await;
        phase(Phase::Start { ratio: ratio as f32, zoom: to as f32, ms: SCALE_ANIMATION.as_millis() as u32 });
        tokio::time::sleep(SCALE_ANIMATION + SCALE_TAIL).await;
        set_zoom(manager, to, true, Some(end));
    } else {
        set_zoom(manager, to, false, None);
    }
    manager.zoom_animations.fetch_sub(1, Ordering::SeqCst);
}

// Applies the zoom of the window's current monitor at once, resizing the window around its centre.
fn rezoom_for_monitor(manager: &WindowManager) {
    let Some(zoom) = zoom_here(manager) else {
        return;
    };
    let previous = manager.ui_zoom();
    if zoom == previous {
        return;
    }
    let Some(start) = rect().filter(|_| !maximized()) else {
        set_zoom(manager, zoom, false, None);
        return;
    };
    let ratio = zoom / previous;
    let (w, h) = (start.w * ratio, start.h * ratio);
    let end = Bounds { x: start.x + (start.w - w) / 2.0, y: start.y + (start.h - h) / 2.0, w, h };
    let end = fit_to_work_area(end, zoom).unwrap_or(end);
    set_zoom(manager, zoom, false, Some(end));
}

// ------------ Window Placement ------------
// Keeps the window on a real monitor, fits it to the work area, and picks an interface zoom for the monitor it lands on.
// The monitors come from Windows in physical pixels, each with its effective display scale.

const BASE_DPI: f64 = 96.0;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Bounds {
    x: f64,
    y: f64,
    w: f64,
    h: f64,
}

impl Bounds {
    // Returns the bounds multiplied by a display scale, turning logical pixels into physical ones.
    fn scaled(self, scale: f64) -> Bounds {
        Bounds {
            x: self.x * scale,
            y: self.y * scale,
            w: self.w * scale,
            h: self.h * scale,
        }
    }

    // Returns the area two rectangles share, or zero when they do not touch.
    fn overlap(self, other: Bounds) -> f64 {
        let w = (self.x + self.w).min(other.x + other.w) - self.x.max(other.x);
        let h = (self.y + self.h).min(other.y + other.h) - self.y.max(other.y);
        if w > 0.0 && h > 0.0 {
            w * h
        } else {
            0.0
        }
    }

    // Shrinks the bounds to fit the area if needed and slides them inside it, keeping their place if possible.
    fn clamped_into(self, area: Bounds) -> Bounds {
        let w = self.w.min(area.w);
        let h = self.h.min(area.h);
        Bounds {
            x: self.x.clamp(area.x, area.x + area.w - w),
            y: self.y.clamp(area.y, area.y + area.h - h),
            w,
            h,
        }
    }

    // Shrinks the bounds to fit the area if needed and centres them in it.
    fn centered_in(self, area: Bounds) -> Bounds {
        let w = self.w.min(area.w);
        let h = self.h.min(area.h);
        Bounds {
            x: area.x + (area.w - w) / 2.0,
            y: area.y + (area.h - h) / 2.0,
            w,
            h,
        }
    }

    // Returns the centre point of the bounds.
    fn centre(self) -> (f64, f64) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }

    // Converts a Windows rectangle into bounds.
    fn of(rect: RECT) -> Bounds {
        let (x, y) = (f64::from(rect.left), f64::from(rect.top));
        Bounds { x, y, w: f64::from(rect.right) - x, h: f64::from(rect.bottom) - y }
    }
}

// Picks the work area the saved bounds overlap most at its scale, or nothing when they are off every one.
fn landing_area(saved: Bounds, work_areas: &[(Bounds, f64)]) -> Option<(Bounds, f64)> {
    work_areas
        .iter()
        .map(|&(area, scale)| (saved.scaled(scale).overlap(area), area, scale))
        .filter(|(overlap, _, _)| *overlap > 0.0)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, area, scale)| (area, scale))
}

// Places saved bounds on the monitor they land on, or centres them on the fallback and says it did.
fn place_saved_bounds(
    saved: Bounds,
    work_areas: &[(Bounds, f64)],
    fallback: Option<(Bounds, f64)>,
) -> Option<(Bounds, bool)> {
    if let Some((area, scale)) = landing_area(saved, work_areas) {
        return Some((saved.scaled(scale).clamped_into(area), false));
    }
    let (area, scale) = fallback?;
    Some((saved.scaled(scale).centered_in(area), true))
}

// ------------ Monitors ------------
// Each monitor's whole rectangle, its work area and its scale; the primary one, the one nearest a point, and all.

#[derive(Clone, Copy, Debug, PartialEq)]
struct Screen {
    full: Bounds,
    work: Bounds,
    scale: f64,
}

const NO_RECT: RECT = RECT { left: 0, top: 0, right: 0, bottom: 0 };

// Reads a monitor's whole rectangle, work area and effective display scale, or nothing for a bad monitor.
fn screen_of(monitor: HMONITOR) -> Option<Screen> {
    if monitor.is_null() {
        return None;
    }
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        rcMonitor: NO_RECT,
        rcWork: NO_RECT,
        dwFlags: 0,
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return None;
    }
    let (mut dpi_x, mut dpi_y) = (0u32, 0u32);
    let read = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
    let scale = if read == 0 && dpi_x > 0 { f64::from(dpi_x) / BASE_DPI } else { 1.0 };
    Some(Screen { full: Bounds::of(info.rcMonitor), work: Bounds::of(info.rcWork), scale })
}

// Returns a monitor's work area and display scale.
fn work_area_of(monitor: HMONITOR) -> Option<(Bounds, f64)> {
    screen_of(monitor).map(|screen| (screen.work, screen.scale))
}

// Collects each monitor Windows lists into the vector it was handed and keeps the listing going.
unsafe extern "system" fn gather(monitor: HMONITOR, _: HDC, _: *mut RECT, found: LPARAM) -> i32 {
    let found = unsafe { &mut *(found as *mut Vec<HMONITOR>) };
    found.push(monitor);
    1
}

// Lists every connected monitor with its rectangle, work area and scale.
fn screens() -> Vec<Screen> {
    let mut found: Vec<HMONITOR> = Vec::new();
    let listed = unsafe {
        EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(gather), &mut found as *mut Vec<HMONITOR> as LPARAM)
    };
    if listed == 0 {
        log::warn!("display: could not list the monitors");
    }
    found.into_iter().filter_map(screen_of).collect()
}

// Lists the work area and scale of every connected monitor.
fn monitors() -> Vec<(Bounds, f64)> {
    screens().into_iter().map(|screen| (screen.work, screen.scale)).collect()
}

// Returns the primary monitor's work area and scale.
fn primary() -> Option<(Bounds, f64)> {
    work_area_of(unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) })
}

// Returns the work area and scale of the monitor nearest a point.
fn monitor_at(point: (f64, f64)) -> Option<(Bounds, f64)> {
    let point = POINT { x: point.0.round() as i32, y: point.1.round() as i32 };
    work_area_of(unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) })
}

// Places saved bounds on the current monitors, falling back to the primary one when they land on none.
fn place_on_monitors(saved: Bounds) -> Option<(Bounds, bool)> {
    let areas = monitors();
    let fallback = primary().or_else(|| areas.first().copied());
    place_saved_bounds(saved, &areas, fallback)
}

// ------------ The Window ------------
// Its outer rectangle, moving it, and pulling its title strip back onto a monitor when it is off every one.

// Returns a window's outer rectangle, or nothing when Windows cannot read it.
fn window_rect(hwnd: HWND) -> Option<Bounds> {
    let mut area = NO_RECT;
    if unsafe { GetWindowRect(hwnd, &mut area) } == 0 {
        return None;
    }
    Some(Bounds::of(area))
}

// Moves and resizes a window without activating it or changing its stacking order.
fn set_bounds(hwnd: HWND, bounds: Bounds) {
    let (x, y, w, h) =
        (bounds.x.round() as i32, bounds.y.round() as i32, bounds.w.round() as i32, bounds.h.round() as i32);
    unsafe { SetWindowPos(hwnd, std::ptr::null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE) };
}

// Tells whether the window's top drag strip overlaps any monitor's work area.
fn drag_strip_visible(window: Bounds, areas: &[Bounds], strip: f64) -> bool {
    let top = Bounds {
        h: window.h.min(strip),
        ..window
    };
    areas.iter().any(|area| top.overlap(*area) > 0.0)
}

// Centres a restored window on the primary monitor when its title strip is off every monitor.
fn bring_on_screen(hwnd: HWND) {
    if unsafe { IsIconic(hwnd) } != 0 || unsafe { IsZoomed(hwnd) } != 0 {
        return;
    }
    let Some(window) = window_rect(hwnd) else {
        return;
    };
    let areas: Vec<Bounds> = monitors().into_iter().map(|(area, _)| area).collect();
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let scale = if dpi > 0 { f64::from(dpi) / BASE_DPI } else { 1.0 };
    if areas.is_empty() || drag_strip_visible(window, &areas, DRAG_STRIP_LOGICAL * scale) {
        return;
    }
    let fallback = primary().map(|(area, _)| (area, 1.0)).or_else(|| areas.first().map(|&area| (area, 1.0)));
    let Some((placed, _)) = place_saved_bounds(window, &[], fallback) else {
        return;
    };
    log::info!(
        "display: the window title strip is off every monitor, moving the window to {},{}",
        placed.x,
        placed.y
    );
    set_bounds(hwnd, placed);
}

// ------------ Interface Zoom ------------
// The zoom that fits the design size into the work area, times the user's Interface size, kept above the minimum.

const MIN_WINDOW_LOGICAL: (f64, f64) = (940.0, 560.0);
const WORK_AREA_FILL: f64 = 0.92;

const DESIGN_SIZE_LOGICAL: (f64, f64) = (1280.0, 720.0);
const SCREEN_SHARE: f64 = 0.5;
const UI_ZOOM_RANGE: (f64, f64) = (0.75, 1.5);
const UI_ZOOM_STEPS: f64 = 20.0;

// Returns the automatic zoom that fits the design size to half the width and most of the height, in steps.
fn ui_zoom(area: Bounds, scale: f64) -> f64 {
    let (design_w, design_h) = DESIGN_SIZE_LOGICAL;
    let by_width = area.w / scale * SCREEN_SHARE / design_w;
    let by_height = area.h / scale * WORK_AREA_FILL / design_h;
    let zoom = (by_width.min(by_height) * UI_ZOOM_STEPS).round() / UI_ZOOM_STEPS;
    zoom.clamp(UI_ZOOM_RANGE.0, UI_ZOOM_RANGE.1)
}

const UI_SCALE_RANGE: (f64, f64) = (0.5, 2.0);

// Reads the Interface size percent setting as a factor, giving 1 for anything missing or invalid.
fn parse_ui_scale(value: &Value) -> f64 {
    let percent = match value {
        Value::String(s) => s.trim().parse::<f64>().ok(),
        Value::Number(n) => n.as_f64(),
        _ => None,
    };
    percent
        .filter(|p| p.is_finite() && *p > 0.0)
        .map_or(1.0, |p| (p / 100.0).clamp(UI_SCALE_RANGE.0, UI_SCALE_RANGE.1))
}

// Multiplies the automatic zoom by the user's Interface size, rounded to hundredths.
fn scaled_zoom(auto: f64, user: f64) -> f64 {
    (auto * user * 100.0).round() / 100.0
}

// Returns a monitor's interface zoom, letting a bigger Interface size grow only while the minimum fits.
fn interface_zoom(area: Bounds, scale: f64, user: f64) -> f64 {
    let auto = ui_zoom(area, scale);
    let zoom = scaled_zoom(auto, user);
    if zoom <= auto {
        return zoom;
    }
    let (min_w, min_h) = MIN_WINDOW_LOGICAL;
    let fits = (area.w / scale / min_w).min(area.h / scale / min_h);
    zoom.min((fits * 100.0).floor() / 100.0).max(auto)
}

// Returns the interface zoom for the monitor the saved window will land on, else the primary one.
fn zoom_for_landing_monitor(saved: Option<Bounds>, user: f64) -> f64 {
    let areas = monitors();
    let primary = primary().or_else(|| areas.first().copied());
    saved
        .and_then(|saved| landing_area(saved, &areas))
        .or(primary)
        .map_or(user, |(area, scale)| interface_zoom(area, scale, user))
}

// ------------ Fitting ------------
// A window bigger than its monitor's work area shrinks to 92 % of it, never below the minimum, and is centred.

// Shrinks a window larger than the work area to 92 percent of it, never below the minimum, and centres it.
fn fitted_into(window: Bounds, area: Bounds, scale: f64, zoom: f64) -> Option<Bounds> {
    if window.w <= area.w && window.h <= area.h {
        return None;
    }
    let (min_w, min_h) = (MIN_WINDOW_LOGICAL.0 * zoom, MIN_WINDOW_LOGICAL.1 * zoom);
    let w = window
        .w
        .min((area.w * WORK_AREA_FILL).floor())
        .max((min_w * scale).min(area.w));
    let h = window
        .h
        .min((area.h * WORK_AREA_FILL).floor())
        .max((min_h * scale).min(area.h));
    Some(Bounds { w, h, ..window }.centered_in(area))
}

// Fits the window to the work area of the monitor it sits on, or returns nothing when it already fits.
fn fit_to_work_area(window: Bounds, zoom: f64) -> Option<Bounds> {
    let (area, scale) = monitor_at(window.centre()).or_else(primary)?;
    let fitted = fitted_into(window, area, scale, zoom)?;
    log::info!(
        "display: window {}x{} does not fit the work area {}x{}, resizing to {}x{}",
        window.w,
        window.h,
        area.w,
        area.h,
        fitted.w,
        fitted.h
    );
    Some(fitted)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Window Manager Tests ------------
    // Covers which jobs ask before quitting, and a show asked before the first reveal waiting for it.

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
    fn each_risky_job_names_its_own_quit_warning_and_answers_read_safely() {
        let ops = [RiskyOp::Move, RiskyOp::Uninstall, RiskyOp::Unpack, RiskyOp::Patch, RiskyOp::Repair];
        let kinds: std::collections::HashSet<&str> = ops.iter().map(|op| op.kind()).collect();
        assert_eq!(kinds.len(), ops.len());
        for op in ops {
            assert!(crate::views::events::quit_warning_key(op.kind()).is_some(), "{op:?}");
        }
        assert_eq!(QuitAnswer::from_word("quit"), QuitAnswer::Quit);
        assert_eq!(QuitAnswer::from_word("tray"), QuitAnswer::Tray);
        for other in ["cancel", "", "Quit anyway"] {
            assert_eq!(QuitAnswer::from_word(other), QuitAnswer::Cancel, "{other}");
        }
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

    // ------------ Native Window Tests ------------
    // With no native window open, as in every test, the acts do nothing and the questions answer "no".

    #[test]
    fn with_no_window_the_questions_answer_no() {
        assert!(hwnd().is_none() && raw().is_none());
        assert!(!visible() && !minimized() && !maximized());
        assert!(rect().is_none() && native_main_view().is_none());
        assert_eq!(window_state()["maximized"], json!(false));
        hide();
        focus();
    }
}

#[cfg(test)]
mod placement_tests {
    use serde_json::json;

    use super::*;

    // ------------ Window Placement Tests ------------
    // Covers window placement, the minimum window size, fitting and the interface zoom, and that the monitor reads
    // answer the way the placement needs on whatever desktop the tests run on.

    fn rect(x: f64, y: f64, w: f64, h: f64) -> Bounds {
        Bounds { x, y, w, h }
    }

    #[test]
    fn saved_bounds_on_a_monitor_are_kept() {
        let areas = [(rect(0.0, 0.0, 1920.0, 1040.0), 1.0)];
        let placed = place_saved_bounds(rect(100.0, 80.0, 1280.0, 720.0), &areas, Some(areas[0]));
        assert_eq!(placed, Some((rect(100.0, 80.0, 1280.0, 720.0), false)));
    }

    #[test]
    fn saved_bounds_hanging_off_the_edge_are_pulled_in() {
        let areas = [(rect(0.0, 0.0, 1920.0, 1040.0), 1.0)];
        let placed = place_saved_bounds(rect(1800.0, 900.0, 1280.0, 720.0), &areas, Some(areas[0]));
        assert_eq!(placed, Some((rect(640.0, 320.0, 1280.0, 720.0), false)));
    }

    #[test]
    fn saved_bounds_larger_than_the_monitor_shrink_to_fit() {
        let areas = [(rect(0.0, 0.0, 1366.0, 728.0), 1.0)];
        let placed = place_saved_bounds(rect(10.0, 10.0, 1920.0, 1080.0), &areas, Some(areas[0]));
        assert_eq!(placed, Some((rect(0.0, 0.0, 1366.0, 728.0), false)));
    }

    #[test]
    fn saved_bounds_on_a_disconnected_monitor_are_centered_on_the_primary() {
        let areas = [(rect(0.0, 0.0, 1920.0, 1040.0), 1.0)];
        let placed = place_saved_bounds(rect(-2400.0, 100.0, 1280.0, 720.0), &areas, Some(areas[0]));
        assert_eq!(placed, Some((rect(320.0, 160.0, 1280.0, 720.0), true)));
    }

    #[test]
    fn saved_bounds_use_the_scale_of_the_monitor_they_land_on() {
        let areas = [
            (rect(0.0, 0.0, 1920.0, 1040.0), 1.0),
            (rect(1920.0, 0.0, 3840.0, 2080.0), 2.0),
        ];
        let placed = place_saved_bounds(rect(1200.0, 100.0, 1280.0, 720.0), &areas, Some(areas[0]));
        assert_eq!(placed, Some((rect(2400.0, 200.0, 2560.0, 1440.0), false)));
    }

    #[test]
    fn no_monitors_means_no_placement() {
        assert_eq!(place_saved_bounds(rect(0.0, 0.0, 1280.0, 720.0), &[], None), None);
    }

    #[test]
    fn interface_size_multiplies_the_automatic_zoom() {
        assert_eq!(parse_ui_scale(&json!("100")), 1.0);
        assert_eq!(parse_ui_scale(&json!("125")), 1.25);
        assert_eq!(parse_ui_scale(&json!("900")), UI_SCALE_RANGE.1);
        assert_eq!(parse_ui_scale(&json!("junk")), 1.0);
        assert_eq!(parse_ui_scale(&Value::Null), 1.0);
        assert_eq!(scaled_zoom(1.15, 1.25), 1.44);
    }

    #[test]
    fn a_bigger_interface_size_still_fits_the_minimum_window() {
        let desktop = rect(0.0, 0.0, 2560.0, 1400.0);
        assert_eq!(interface_zoom(desktop, 1.0, 1.25), 1.25);
        let laptop = rect(0.0, 0.0, 1366.0, 728.0);
        assert_eq!(interface_zoom(laptop, 1.0, 0.8), 0.6);
        assert_eq!(interface_zoom(laptop, 1.0, 2.0), 1.3);
        let tiny = rect(0.0, 0.0, 640.0, 400.0);
        assert_eq!(interface_zoom(tiny, 1.0, 1.5), ui_zoom(tiny, 1.0));
    }

    #[test]
    fn minimum_window_size_matches_the_config() {
        assert_eq!(MIN_WINDOW_LOGICAL, (940.0, 560.0));
        let (w, h) = crate::views::MIN_SIZE;
        assert_eq!((f64::from(w), f64::from(h)), MIN_WINDOW_LOGICAL);
    }

    #[test]
    fn a_window_that_fits_the_work_area_is_left_alone() {
        let area = rect(0.0, 0.0, 1920.0, 1040.0);
        assert_eq!(fitted_into(rect(320.0, 160.0, 1280.0, 720.0), area, 1.0, 1.0), None);
    }

    #[test]
    fn the_default_window_at_150_percent_shrinks_and_centers() {
        let area = rect(0.0, 0.0, 1920.0, 1000.0);
        let fitted = fitted_into(rect(0.0, -40.0, 1920.0, 1080.0), area, 1.5, 1.0);
        assert_eq!(fitted, Some(rect(77.0, 40.0, 1766.0, 920.0)));
    }

    #[test]
    fn the_fitted_window_never_drops_below_the_minimum_size() {
        let area = rect(0.0, 0.0, 1920.0, 1032.0);
        let fitted = fitted_into(rect(-160.0, -114.0, 2240.0, 1260.0), area, 1.75, 1.0);
        assert_eq!(fitted, Some(rect(77.0, 26.0, 1766.0, 980.0)));
    }

    #[test]
    fn a_window_whose_title_strip_is_on_a_monitor_stays_put() {
        let areas = [rect(0.0, 0.0, 1920.0, 1040.0)];
        assert!(drag_strip_visible(rect(1800.0, 1000.0, 1280.0, 720.0), &areas, 32.0));
        assert!(drag_strip_visible(rect(-1200.0, 10.0, 1280.0, 720.0), &areas, 32.0));
    }

    #[test]
    fn a_window_whose_title_strip_is_off_every_monitor_is_detected() {
        let areas = [rect(0.0, 0.0, 1920.0, 1040.0), rect(1920.0, 0.0, 1920.0, 1040.0)];
        assert!(!drag_strip_visible(rect(-2400.0, 100.0, 1280.0, 720.0), &areas, 32.0));
        assert!(!drag_strip_visible(rect(200.0, -600.0, 1280.0, 620.0), &areas, 48.0));
        assert!(!drag_strip_visible(rect(200.0, 100.0, 1280.0, 720.0), &[], 32.0));
    }

    #[test]
    fn a_work_area_below_the_minimum_is_filled() {
        let area = rect(0.0, 0.0, 1920.0, 1032.0);
        let fitted = fitted_into(rect(-320.0, -204.0, 2560.0, 1440.0), area, 2.0, 1.0);
        assert_eq!(fitted, Some(rect(20.0, 0.0, 1880.0, 1032.0)));
    }

    #[test]
    fn a_4k_desktop_at_150_percent_keeps_the_designed_size() {
        assert_eq!(ui_zoom(rect(0.0, 0.0, 3840.0, 2088.0), 1.5), 1.0);
        assert_eq!(ui_zoom(rect(0.0, 0.0, 2560.0, 1392.0), 1.0), 1.0);
    }

    #[test]
    fn a_1080p_desktop_zooms_the_interface_out() {
        assert_eq!(ui_zoom(rect(0.0, 0.0, 1920.0, 1040.0), 1.0), 0.75);
        assert_eq!(ui_zoom(rect(0.0, 0.0, 1920.0, 1032.0), 1.25), 0.75);
        assert_eq!(ui_zoom(rect(0.0, 0.0, 1920.0, 1032.0), 1.5), 0.75);
    }

    #[test]
    fn large_desktops_zoom_the_interface_in_up_to_the_limit() {
        assert_eq!(ui_zoom(rect(0.0, 0.0, 3840.0, 2088.0), 1.25), 1.2);
        assert_eq!(ui_zoom(rect(0.0, 0.0, 3840.0, 2088.0), 1.0), 1.5);
        assert_eq!(ui_zoom(rect(0.0, 0.0, 7680.0, 4280.0), 1.0), 1.5);
    }

    #[test]
    fn a_short_desktop_zooms_by_its_height() {
        assert_eq!(ui_zoom(rect(0.0, 0.0, 3840.0, 1040.0), 1.0), 1.35);
    }

    #[test]
    fn the_zoom_follows_the_monitor_the_saved_window_lands_on() {
        let areas = [
            (rect(0.0, 0.0, 1920.0, 1040.0), 1.0),
            (rect(1920.0, 0.0, 3840.0, 2088.0), 1.5),
        ];
        let on_4k = landing_area(rect(1400.0, 100.0, 1280.0, 720.0), &areas).unwrap();
        assert_eq!(ui_zoom(on_4k.0, on_4k.1), 1.0);
        let on_1080p = landing_area(rect(100.0, 100.0, 1280.0, 720.0), &areas).unwrap();
        assert_eq!(ui_zoom(on_1080p.0, on_1080p.1), 0.75);
    }

    #[test]
    fn the_monitor_reads_give_work_areas_inside_their_monitors() {
        for screen in screens() {
            assert!(screen.scale > 0.0);
            assert!(screen.work.w > 0.0 && screen.work.h > 0.0);
            assert!(screen.work.overlap(screen.full) > 0.0);
        }
        if let Some(primary) = primary() {
            assert!(monitors().contains(&primary));
            assert_eq!(monitor_at(primary.0.centre()), Some(primary));
        }
        assert!(work_area_of(std::ptr::null_mut()).is_none());
    }
}
