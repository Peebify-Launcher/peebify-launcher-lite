// ------------ Native Window ------------
// The window manager's acts on the views' main window: placing and opening it, showing, hiding, minimising and
// maximising it, its saved state, the Interface size and the close decision.

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Arc;

use peebify_ui::thread::Ui;
use peebify_ui::window::WindowId;
use peebify_ui::{frame, Px};
use serde_json::{json, Value};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic, IsWindowVisible, IsZoomed};

use crate::backend::system::host::App;
use crate::backend::system::native;
use crate::views::lib::scale_transition::Phase;
use super::placement::{
    bring_on_screen, fit_to_work_area, interface_zoom, monitor_at, place_on_monitors, primary, set_bounds, window_rect,
    zoom_for_landing_monitor, Bounds, DESIGN_SIZE_LOGICAL,
};
use super::{RESTING, SCALE_SETTLE, SCALE_TAIL};
use super::{cover, MainView, ReadySource, WindowManager, SCALE_ANIMATION, SCALE_FADE, SCALE_PIN};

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
pub(super) fn maximized() -> bool {
    raw().is_some_and(|hwnd| unsafe { IsZoomed(hwnd) } != 0)
}

// Tells whether the main window is the foreground window.
fn focused() -> bool {
    raw().is_some_and(|hwnd| unsafe { GetForegroundWindow() } == hwnd)
}

// Returns the main window's outer rectangle in physical pixels, or nothing without a window.
pub(super) fn rect() -> Option<Bounds> {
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
    native::post(move |ui| {
        if let Some(main) = crate::views::main_window(ui) {
            job(ui, main);
        }
    });
}

// ------------ Opening ------------
// Opens at the saved size and place, or the design size centred on the main monitor, at that monitor's zoom.
// A window saved maximised opens maximised on first show. A quiet debug run keeps it off screen and inactive.

// Works out the window's first size, place and zoom from the saved state and asks the views to open it.
pub(super) fn open(manager: &WindowManager) {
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
    native::post(move |ui| crate::views::open_main(ui, rect, zoom));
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
pub(super) fn show(activate: bool) {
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
    native::post(move |ui| crate::views::returning(ui, held, Box::new(|| show(true))));
}

// Brings the window back from the tray or taskbar, pulls it on screen and leaves power save.
pub(super) fn show_main(manager: &Arc<WindowManager>, announce_restore: bool) {
    if minimized() {
        manager.was_minimized.store(false, Ordering::SeqCst);
    }
    native::post(|_| {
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
pub(super) fn reveal(manager: &Arc<WindowManager>, full: bool) {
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
    super::signal_launcher_shown();
}

// Hides the main window.
pub(crate) fn hide() {
    on_main(|ui, main| frame::hide(ui, main));
}

// Hides the window to the tray, or minimises it when the tray icon is unavailable, and enters power save.
pub(super) fn hide_window(manager: &Arc<WindowManager>) {
    manager.create_tray();
    if manager.tray_active() {
        hide();
    } else {
        log::warn!("The tray icon is unavailable, so the launcher is minimized instead of hidden.");
        on_main(|ui, main| frame::minimize(ui, main));
    }
    resting(manager, true);
    manager.notify_power_save(true);
}

// Minimises the window to the taskbar and enters power save.
pub(super) fn minimized_quietly(manager: &WindowManager) {
    on_main(|ui, main| frame::minimize(ui, main));
    resting(manager, true);
    manager.notify_power_save(true);
}

// Shows the window already minimised, for a start in the taskbar, and enters power save.
pub(super) fn show_minimized(manager: &WindowManager) {
    on_main(|ui, main| {
        frame::minimize(ui, main);
        frame::show(ui, main, false);
    });
    resting(manager, true);
    manager.notify_power_save(true);
}

// Carries out the minimise button as the user set it: to the tray, quit, or a plain minimise.
pub(super) fn minimize_window(manager: &Arc<WindowManager>) {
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
pub(super) fn resting(manager: &WindowManager, low: bool) {
    RESTING.store(low, Ordering::SeqCst);
    cover::wake_cover_watch();
    if low {
        cover::rest_while_playing(&manager.app);
    }
}

// Wakes the cover watch when the window is activated.
pub(crate) fn activated() {
    cover::wake_cover_watch();
}

// Toggles the window between maximised and restored and returns whether it will be maximised.
pub(super) fn toggle_maximize() -> bool {
    let now = !maximized();
    on_main(|ui, main| {
        frame::toggle_maximize(ui, main);
    });
    now
}

// Returns whether the main window is visible, minimised and focused, or nothing without a window.
pub(super) fn main_view() -> Option<MainView> {
    hwnd()?;
    Some(MainView { visible: Some(visible()), minimized: Some(minimized()), focused: Some(focused()) })
}

// Returns whether the window is maximised and whether the launcher is in power save.
pub(super) fn window_state() -> Value {
    json!({ "maximized": maximized(), "powerSave": super::is_backgrounded() })
}

// ------------ What The Window Tells ------------
// The views pass on what Windows says about the window: a resize (minimised, restored, a new display scale), a move,
// the ready signal of the boot reveal and its 8 s failsafe, and a close.

// Returns the window manager from the backend state, or nothing before the backend is built.
fn manager(app: &App) -> Option<Arc<WindowManager>> {
    app.try_backend().map(|state| state.window.clone())
}

// Notes that the views drew their first frame and lets the boot reveal go ahead.
pub(crate) fn views_ready(app: &App) {
    let Some(manager) = manager(app) else {
        return;
    };
    if !manager.mark_renderer_signaled() {
        log::info!("startup: the native window is ready at {} ms", crate::backend::system::logger::since_boot_ms());
    }
    manager.ready_to_show(ReadySource::Renderer);
}

// Shows the window if still hidden after the boot failsafe delay, unless the tray or an update holds it.
pub(crate) fn failsafe(app: &App) {
    let Some(manager) = manager(app) else {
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
    let Some(manager) = manager(app) else {
        return;
    };
    cover::wake_cover_watch();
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
    if let Some(manager) = manager(app) {
        manager.schedule_zoom_check();
        manager.schedule_window_state_save();
    }
}

// Passes the window's close request to the window manager's close decision.
pub(crate) fn close_requested(app: &App) {
    if let Some(manager) = manager(app) {
        manager.handle_close_requested();
    }
}

// ------------ Saved State ------------
// The size in design units (physical over the display scale and the zoom), the place in logical px, and whether it
// is maximised; a maximised window keeps the size and place it had before.

// Saves the window's size in design units, place and maximised flag, keeping the old size while maximised.
pub(super) fn save_state(manager: &WindowManager) {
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
    native::post(move |ui| crate::views::rescale(ui, phase));
}

// Stores the new interface zoom, applies it in the views and then places the window at the given bounds.
fn set_zoom(manager: &WindowManager, zoom: f64, focus: bool, then: Option<Bounds>) {
    let previous = manager.ui_zoom.swap(zoom.to_bits(), Ordering::SeqCst);
    if f64::from_bits(previous) != zoom {
        log::info!("display: interface zoom {} -> {zoom}", f64::from_bits(previous));
    }
    let zoom = zoom as f32;
    native::post(move |ui| {
        crate::views::rescale(ui, Phase::Zoom { zoom, focus });
        if let Some(bounds) = then {
            place(bounds);
        }
    });
}

// Animates the window to the zoom of its current monitor, using a veil for a maximised window.
pub(super) async fn rezoom(manager: &WindowManager) {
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
pub(super) fn rezoom_for_monitor(manager: &WindowManager) {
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

// ------------ Tests ------------
// With no native window open, as in every test, the acts do nothing and the questions answer "no".

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_no_window_the_questions_answer_no() {
        assert!(hwnd().is_none() && raw().is_none());
        assert!(!visible() && !minimized() && !maximized() && !focused());
        assert!(rect().is_none() && main_view().is_none());
        assert_eq!(window_state()["maximized"], json!(false));
        hide();
        focus();
    }
}
