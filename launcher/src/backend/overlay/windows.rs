// ------------ Overlay Windows ------------
// Opens the native drawer and the recording readout window and keeps them lined up on top of the game window,
// following it as it moves, resizes or loses focus. Every drawer move is a job posted to the UI thread. Windows only.

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Once, OnceLock};

use parking_lot::Mutex;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::System::Threading::{CreateEventW, SetEvent};
use windows_sys::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetClientRect, GetForegroundWindow, GetWindow, GetWindowThreadProcessId, IsIconic,
    MsgWaitForMultipleObjectsEx, PeekMessageW, SetForegroundWindow, SetWindowPos, TranslateMessage, CHILDID_SELF,
    EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MINIMIZEEND,
    EVENT_SYSTEM_MINIMIZESTART, GW_OWNER, HWND_NOTOPMOST, HWND_TOPMOST, MSG, MWMO_INPUTAVAILABLE, OBJID_WINDOW,
    PM_REMOVE, QS_ALLINPUT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

use crate::backend::system::host::{self, App};
use crate::backend::system::{native, platform};
use super::FEEDBACK_HOLD_MS;
use super::super::now_ms;
use super::{hud, hud_rules};

pub(crate) const DRAWER_LABEL: &str = "overlay";

const FULLSCREEN_BLOCKED_EVENT: &str = "overlay-fullscreen-blocked";
const DRAWER_FAILED: &str = "the native drawer window could not be opened, so this session has no drawer";

pub(super) const RECONCILE_MS: u128 = 500;
const RECONCILE_HOOKED_MS: u128 = 2000;
pub(super) const DEBOUNCE_MS: u128 = 16;
const GAME_EVENT_RANGES: [(u32, u32); 3] = [
    (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
    (EVENT_OBJECT_DESTROY, EVENT_OBJECT_DESTROY),
    (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
];
const FEEDBACK_EVENTS: [&str; 7] = [
    "overlay-capture",
    "overlay-capture-failed",
    "overlay-record-started",
    "overlay-record-stopped",
    "overlay-record-failed",
    "mods-load-failed",
    "fps-unlock-status",
];

static FEEDBACK_UNTIL_MS: AtomicI64 = AtomicI64::new(0);
static DRAWER_WANTED: AtomicBool = AtomicBool::new(false);
static HOST: OnceLock<App> = OnceLock::new();

struct HookState {
    dirty: AtomicBool,
    foreground_changed: AtomicBool,
    windows_changed: AtomicBool,
    destroyed: AtomicBool,
    game_hwnd: AtomicI64,
}

// Returns the flags the window event hooks set for the tracker to read.
fn hook_state() -> &'static HookState {
    static STATE: OnceLock<HookState> = OnceLock::new();
    STATE.get_or_init(|| HookState {
        dirty: AtomicBool::new(false),
        foreground_changed: AtomicBool::new(false),
        windows_changed: AtomicBool::new(false),
        destroyed: AtomicBool::new(false),
        game_hwnd: AtomicI64::new(0),
    })
}

// Marks the tracker dirty on game window moves, minimizes and focus changes, and notes its destruction.
unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object_id: i32,
    child_id: i32,
    _thread: u32,
    _time: u32,
) {
    let state = hook_state();
    if event == EVENT_OBJECT_LOCATIONCHANGE && object_id != OBJID_WINDOW {
        return;
    }
    let tracked = state.game_hwnd.load(Ordering::Relaxed);
    if tracked != 0
        && hwnd as i64 != tracked
        && (event == EVENT_OBJECT_LOCATIONCHANGE || event == EVENT_OBJECT_DESTROY)
    {
        return;
    }

    match event {
        EVENT_OBJECT_DESTROY if object_id == OBJID_WINDOW && child_id == CHILDID_SELF as i32 => {
            state.destroyed.store(true, Ordering::Relaxed)
        }
        EVENT_OBJECT_DESTROY => {}
        EVENT_SYSTEM_FOREGROUND | EVENT_SYSTEM_MINIMIZESTART | EVENT_SYSTEM_MINIMIZEEND => {
            state.foreground_changed.store(true, Ordering::Relaxed);
            state.dirty.store(true, Ordering::Relaxed);
        }
        _ => state.dirty.store(true, Ordering::Relaxed),
    }
}

// Marks the tracker dirty when any window on the desktop takes the foreground.
unsafe extern "system" fn foreground_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _object_id: i32,
    _child_id: i32,
    _thread: u32,
    _time: u32,
) {
    let state = hook_state();
    state.foreground_changed.store(true, Ordering::Relaxed);
    state.dirty.store(true, Ordering::Relaxed);
}

// Returns the game's largest visible top-level window, or nothing when it has none.
pub(super) fn find_game_window(pid: u32) -> Option<HWND> {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect;
    if pid == 0 {
        return None;
    }
    peebify_helpers::common::process::visible_windows_of(pid)
        .into_iter()
        .filter(|&hwnd| unsafe { GetWindow(hwnd, GW_OWNER) }.is_null())
        .filter_map(|hwnd| {
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            let read = unsafe { GetWindowRect(hwnd, &mut rect) } != 0;
            read.then(|| ((rect.right - rect.left) as i64 * (rect.bottom - rect.top) as i64, hwnd))
        })
        .filter(|(area, _)| *area > 0)
        .rev()
        .max_by_key(|(area, _)| *area)
        .map(|(_, hwnd)| hwnd)
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::backend) struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

// Returns a window's client area in screen coordinates, or nothing when it is empty.
pub(in crate::backend) fn client_rect(hwnd: HWND) -> Option<Rect> {
    let mut client = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if unsafe { GetClientRect(hwnd, &mut client) } == 0 {
        return None;
    }
    let mut origin = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
    if unsafe { ClientToScreen(hwnd, &mut origin) } == 0 {
        return None;
    }
    let width = client.right - client.left;
    let height = client.bottom - client.top;
    (width > 0 && height > 0).then_some(Rect {
        x: origin.x,
        y: origin.y,
        width,
        height,
    })
}

// Tells whether a window is in exclusive fullscreen, which the overlay cannot draw over.
pub(in crate::backend) fn is_exclusive_fullscreen(hwnd: HWND) -> bool {
    use windows_sys::Win32::UI::Shell::{
        SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN,
    };

    let mut state = 0;
    let shell_says_fullscreen = unsafe { SHQueryUserNotificationState(&mut state) } >= 0
        && state == QUNS_RUNNING_D3D_FULL_SCREEN;
    if !shell_says_fullscreen {
        return false;
    }

    let mut window = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut window) } == 0
    {
        return false;
    }

    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info: MONITORINFO = unsafe { core::mem::zeroed() };
    info.cbSize = core::mem::size_of::<MONITORINFO>() as u32;
    if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return false;
    }

    window.left == info.rcMonitor.left
        && window.top == info.rcMonitor.top
        && window.right == info.rcMonitor.right
        && window.bottom == info.rcMonitor.bottom
}

// Tells whether exclusive fullscreen blocks the drawer, telling the UI when it does.
pub(super) fn drawer_blocked_by_fullscreen(app: &App) -> bool {
    let Some(hwnd) = game_hwnd() else {
        return false;
    };
    if !is_exclusive_fullscreen(hwnd) {
        return false;
    }
    log::info!("overlay: not opening the drawer because the game is in exclusive fullscreen");
    let _ = app.emit(FULLSCREEN_BLOCKED_EVENT, serde_json::Value::Null);
    true
}

pub(super) struct Feedback {
    pub(super) at_ms: i64,
    pub(super) event: &'static str,
    pub(super) payload: String,
}

// Returns the slot that holds the last capture or recording feedback.
fn last_feedback() -> &'static Mutex<Option<Feedback>> {
    static LAST: OnceLock<Mutex<Option<Feedback>>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new(None))
}

// Remembers a feedback event and keeps the readout showing for a while.
fn note_capture_feedback(event: &'static str, payload: &str) {
    let now = now_ms();
    FEEDBACK_UNTIL_MS.store(now + FEEDBACK_HOLD_MS, Ordering::Relaxed);
    *last_feedback().lock() = Some(Feedback {
        at_ms: now,
        event,
        payload: payload.to_string(),
    });
    hook_state().dirty.store(true, Ordering::Relaxed);
    wake_tracker();
}

// Returns the feedback as an event and payload, or nothing once it is too old to show.
pub(super) fn feedback_json(feedback: &Feedback, now: i64) -> Option<serde_json::Value> {
    if now - feedback.at_ms > FEEDBACK_HOLD_MS {
        return None;
    }
    let payload =
        serde_json::from_str(&feedback.payload).unwrap_or(serde_json::Value::Null);
    Some(serde_json::json!({ "event": feedback.event, "payload": payload }))
}

// Returns the latest feedback while it is still fresh enough to show.
pub(super) fn pending_feedback() -> Option<serde_json::Value> {
    last_feedback()
        .lock()
        .as_ref()
        .and_then(|feedback| feedback_json(feedback, now_ms()))
}

// Listens once for capture, recording and mod events and shows them on the readout.
fn install_feedback_listeners(app: &App) {
    static INSTALLED: Once = Once::new();
    INSTALLED.call_once(|| {
        let host = app.clone();
        app.subscribe(move |event| {
            let wanted = FEEDBACK_EVENTS.iter().find(|name| **name == event.name);
            if let Some(name) = wanted.filter(|name| hud_rules::decode(name, event.payload).is_some()) {
                note_capture_feedback(name, &event.payload.to_string());
                ensure_hud(&host);
                hud::feedback(&host, name, event.payload);
            }
        });
    });
}

static DRAWER_HWND: AtomicI64 = AtomicI64::new(0);
static HUD_HWND: AtomicI64 = AtomicI64::new(0);

// Returns the drawer's window handle, or nothing when it is not open.
pub(crate) fn drawer_hwnd() -> Option<isize> {
    let raw = DRAWER_HWND.load(Ordering::Relaxed);
    (raw != 0).then_some(raw as isize)
}

// Converts a rectangle into the native UI's pixel rectangle.
fn px(rect: Rect) -> peebify_ui::Px {
    peebify_ui::Px { x: rect.x, y: rect.y, w: rect.width, h: rect.height }
}

// Returns the handles of the drawer and readout windows that are open.
fn our_hwnds() -> Vec<HWND> {
    [&DRAWER_HWND, &HUD_HWND]
        .iter()
        .map(|slot| slot.load(Ordering::Relaxed))
        .filter(|raw| *raw != 0)
        .map(|raw| raw as HWND)
        .collect()
}

// Puts a window into or out of the always on top layer without moving or focusing it.
fn set_topmost(hwnd: HWND, topmost: bool) {
    let order = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
    unsafe { SetWindowPos(hwnd, order, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
}

// Tells whether the game window sits above one of the overlay's windows.
fn is_covered_by(ours: HWND, game: HWND) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindow, GW_HWNDPREV};
    let mut cursor = ours;
    for _ in 0..64 {
        cursor = unsafe { GetWindow(cursor, GW_HWNDPREV) };
        if cursor.is_null() {
            return false;
        }
        if cursor == game {
            return true;
        }
    }
    false
}

// Gives the foreground back to the game window.
pub(super) fn focus_game() {
    let Some(hwnd) = game_hwnd() else { return };
    let raw = hwnd as isize;
    native::post(move |_| {
        if unsafe { SetForegroundWindow(raw as HWND) } == 0 {
            log::debug!("overlay: the game did not take the foreground back");
        }
    });
}

// Gives the drawer the foreground and keeps the readout above it.
pub(super) fn activate_drawer() {
    if drawer_hwnd().is_none() {
        log::warn!("overlay: no drawer handle yet, cannot give it the foreground");
        return;
    }
    native::post(crate::views::overlay::activate);
    hud_above_drawer();
}

// Tells whether the drawer or readout holds the foreground.
pub(super) fn we_hold_foreground() -> bool {
    let foreground = unsafe { GetForegroundWindow() };
    !foreground.is_null() && our_hwnds().contains(&foreground)
}

// Tells whether the foreground window is the game, one of its process's windows, or the overlay.
pub(super) fn is_game_or_overlay(foreground: HWND, game_hwnd: Option<HWND>, game_pid: u32, ours: &[HWND]) -> bool {
    if foreground.is_null() {
        return false;
    }
    if Some(foreground) == game_hwnd || ours.contains(&foreground) {
        return true;
    }
    if game_pid == 0 {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(foreground, &mut pid) };
    pid == game_pid
}

// Tells whether the current foreground window is the game or the overlay.
pub(super) fn foreground_is_game_or_overlay(game_pid: u32) -> bool {
    let foreground = unsafe { GetForegroundWindow() };
    is_game_or_overlay(foreground, game_hwnd(), game_pid, &our_hwnds())
}

// Returns the tracked game window, or nothing when no session is running.
pub(in crate::backend) fn game_hwnd() -> Option<HWND> {
    session()
        .lock()
        .as_ref()
        .map(|s| s.game_hwnd as HWND)
        .filter(|h| !h.is_null())
}

struct Wake(HANDLE);

unsafe impl Send for Wake {}
unsafe impl Sync for Wake {}

impl Wake {
    // Creates the auto reset event that wakes the tracker.
    fn new() -> Self {
        Self(unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) })
    }

    // Wakes the tracker, doing nothing when the event could not be created.
    fn raise(&self) {
        if !self.0.is_null() {
            unsafe { SetEvent(self.0) };
        }
    }

    // Waits until woken, a window message arrives or the timeout passes.
    fn wait_or_message(&self, timeout_ms: u32) {
        let (count, handles) = if self.0.is_null() {
            (0, std::ptr::null())
        } else {
            (1, &self.0 as *const HANDLE)
        };
        unsafe {
            MsgWaitForMultipleObjectsEx(count, handles, timeout_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
    }
}

impl Drop for Wake {
    // Closes the wake event.
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0) };
        }
    }
}

struct Session {
    stop: Arc<AtomicBool>,
    drawer_open: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    wake: Arc<Wake>,
    game_hwnd: i64,
}

static SESSION: OnceLock<Mutex<Option<Session>>> = OnceLock::new();

// Returns the slot that holds the current tracking session.
fn session() -> &'static Mutex<Option<Session>> {
    SESSION.get_or_init(|| Mutex::new(None))
}

// Wakes the current session's tracker, if one is running.
fn wake_tracker() {
    if let Some(session) = session().lock().as_ref() {
        session.wake.raise();
    }
}

// Opens the drawer on the UI thread and the readout where composition is available.
pub(super) fn create_windows(app: &App, rect: Rect) -> Result<(), String> {
    install_feedback_listeners(app);
    HOST.get_or_init(|| app.clone());
    if !native::up() {
        return Err("the overlay window could not be created because the native UI thread is not running".into());
    }
    DRAWER_WANTED.store(true, Ordering::SeqCst);
    let at = px(rect);
    native::post(move |ui| crate::views::overlay::open(ui, at));
    if composed() && !HUD_OPEN.swap(true, Ordering::SeqCst) {
        hud::open(app, rect);
    }
    Ok(())
}

// Opens the readout over the game if it is not open yet and gets it ready to show.
pub(super) fn ensure_hud(app: &App) {
    let Some(target) = game_hwnd() else {
        return;
    };
    if !composed() {
        return;
    }
    if !HUD_OPEN.swap(true, Ordering::SeqCst) {
        hud::open(app, client_rect(target).unwrap_or_default());
    }
    hud::prepare();
}

// Closes the drawer and readout and forgets their window handles.
pub(super) fn destroy_windows() {
    let hud_open = HUD_OPEN.swap(false, Ordering::SeqCst);
    DRAWER_WANTED.store(false, Ordering::SeqCst);
    DRAWER_HWND.store(0, Ordering::Relaxed);
    HUD_HWND.store(0, Ordering::Relaxed);
    native::post(crate::views::overlay::close);
    if hud_open {
        hud::close();
    }
}

// Records the drawer's handle once its window opens, ignoring it when the drawer is no longer wanted.
pub(crate) fn drawer_ready(hwnd: isize) {
    if !DRAWER_WANTED.load(Ordering::SeqCst) {
        return;
    }
    DRAWER_HWND.store(hwnd as i64, Ordering::Relaxed);
    log::info!("overlay: the native drawer window is open");
    let state = hook_state();
    state.windows_changed.store(true, Ordering::Relaxed);
    state.dirty.store(true, Ordering::Relaxed);
    wake_tracker();
}

// Tells the overlay that the drawer window could not be opened.
pub(crate) fn drawer_failed() {
    if !DRAWER_WANTED.load(Ordering::SeqCst) {
        return;
    }
    let Some(app) = HOST.get().cloned() else {
        log::error!("overlay: {DRAWER_FAILED}");
        return;
    };
    host::spawn_blocking(move || {
        if let Some(state) = app.try_backend() {
            state.overlay.window_failed(DRAWER_FAILED.into());
        }
    });
}

// Tells whether the drawer window is open.
pub(super) fn drawer_window_exists() -> bool {
    drawer_hwnd().is_some()
}

// Shows the drawer window.
pub(super) fn show_drawer_window() {
    native::post(crate::views::overlay::show);
}

// Hides the drawer window.
pub(super) fn hide_drawer_window() {
    native::post(crate::views::overlay::hide);
}

// Starts tracking a game window on its own thread, ending any earlier tracking first.
pub(super) fn start_tracking(app: App, game_hwnd: HWND, game_pid: u32) {
    stop_tracking();

    let stop = Arc::new(AtomicBool::new(false));
    let drawer_open = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(Wake::new());
    if wake.0.is_null() {
        log::warn!("overlay: could not create the tracker's wake event, so it falls back to the reconciliation tick");
    }

    *session().lock() = Some(Session {
        stop: stop.clone(),
        drawer_open: drawer_open.clone(),
        finished: finished.clone(),
        wake: wake.clone(),
        game_hwnd: game_hwnd as i64,
    });

    let state = hook_state();
    state.game_hwnd.store(game_hwnd as i64, Ordering::Relaxed);
    state.destroyed.store(false, Ordering::Relaxed);
    state.dirty.store(true, Ordering::Relaxed);
    state.foreground_changed.store(true, Ordering::Relaxed);

    let raw_hwnd = game_hwnd as i64;
    std::thread::Builder::new()
        .name("overlay-winevent".into())
        .spawn(move || {
            track_loop(app, raw_hwnd, game_pid, stop, &wake, drawer_open);
            finished.store(true, Ordering::Relaxed);
            TRACKING_FINISHED.notify_one();
        })
        .map(|_| ())
        .unwrap_or_else(|e| log::error!("overlay: could not start the tracker thread: {e}"));
}

static TRACKING_FINISHED: tokio::sync::Notify = tokio::sync::Notify::const_new();

// Waits until a tracker ends or the time limit passes.
pub(super) async fn tracking_may_have_ended(limit: std::time::Duration) {
    let _ = tokio::time::timeout(limit, TRACKING_FINISHED.notified()).await;
}

// Tells whether the tracker has finished, true when none is running.
pub(super) fn tracking_ended() -> bool {
    session()
        .lock()
        .as_ref()
        .map(|s| s.finished.load(Ordering::Relaxed))
        .unwrap_or(true)
}

// Asks the current tracker to stop and wakes it.
pub(super) fn stop_tracking() {
    if let Some(session) = session().lock().take() {
        session.stop.store(true, Ordering::Relaxed);
        session.wake.raise();
    }
}

// Records whether the drawer is open for the tracker.
pub(super) fn set_drawer_open(open: bool) {
    if let Some(session) = session().lock().as_ref() {
        session.drawer_open.store(open, Ordering::Relaxed);
    }
}

// Tells whether the drawer is open in the current session.
pub(super) fn drawer_is_open() -> bool {
    session()
        .lock()
        .as_ref()
        .is_some_and(|s| s.drawer_open.load(Ordering::Relaxed))
}

// Follows the game window through event hooks and a timer until stopped or the window goes away.
fn track_loop(
    app: App,
    raw_hwnd: i64,
    game_pid: u32,
    stop: Arc<AtomicBool>,
    wake: &Wake,
    drawer_open: Arc<AtomicBool>,
) {
    let game_hwnd = raw_hwnd as HWND;
    let hooks: Vec<HWINEVENTHOOK> = GAME_EVENT_RANGES
        .iter()
        .map(|&(first, last)| unsafe {
            SetWinEventHook(
                first,
                last,
                std::ptr::null_mut(),
                Some(win_event_proc),
                game_pid,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            )
        })
        .filter(|hook| !hook.is_null())
        .collect();
    if hooks.len() < GAME_EVENT_RANGES.len() {
        log::warn!("overlay: SetWinEventHook failed — falling back to the reconciliation tick");
    }

    let foreground_hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            std::ptr::null_mut(),
            Some(foreground_event_proc),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if foreground_hook.is_null() {
        log::warn!("overlay: the desktop foreground hook failed — leaving another app will take up to half a second to register");
    }

    let hooked = hooks.len() == GAME_EVENT_RANGES.len() && !foreground_hook.is_null();
    let reconcile_ms = if hooked { RECONCILE_HOOKED_MS } else { RECONCILE_MS };
    let state = hook_state();
    let mut last_rect = Rect::default();
    let mut last_visible: Option<(bool, bool)> = None;
    let mut last_reconcile = std::time::Instant::now();
    let mut warned_fullscreen = false;
    let mut dirty_since: Option<std::time::Instant> = None;

    while !stop.load(Ordering::Relaxed) {
        pump_messages();

        if state.destroyed.load(Ordering::Relaxed) {
            log::debug!("overlay: the game window went away");
            break;
        }

        if state.windows_changed.swap(false, Ordering::Relaxed) {
            last_rect = Rect::default();
            last_visible = None;
        }

        if state.dirty.swap(false, Ordering::Relaxed) {
            dirty_since = Some(std::time::Instant::now());
        }

        let now = std::time::Instant::now();
        let debounced =
            dirty_since.is_some_and(|t| now.duration_since(t).as_millis() >= DEBOUNCE_MS);
        let due = now.duration_since(last_reconcile).as_millis() >= reconcile_ms;

        if debounced || due {
            dirty_since = None;
            last_reconcile = now;
            reconcile(
                &app,
                game_hwnd,
                game_pid,
                &mut last_rect,
                &mut last_visible,
                &drawer_open,
                &mut warned_fullscreen,
                state.foreground_changed.swap(false, Ordering::Relaxed),
            );
        }

        if stop.load(Ordering::Relaxed) {
            break;
        }
        wake.wait_or_message(wait_ms(
            dirty_since,
            last_reconcile,
            std::time::Instant::now(),
            reconcile_ms,
        ));
    }

    for hook in hooks {
        unsafe { UnhookWinEvent(hook) };
    }
    if !foreground_hook.is_null() {
        unsafe { UnhookWinEvent(foreground_hook) };
    }
    if drawer_open.swap(false, Ordering::Relaxed) {
        let _ = app.emit("overlay-closed", serde_json::Value::Null);
    }
    let newer = session().lock().as_ref().is_some_and(|session| !Arc::ptr_eq(&session.stop, &stop));
    if newer {
        log::debug!("overlay: a newer session took over, so this tracker leaves its windows alone");
        return;
    }
    hud::place(None, Some(false), false);
    hide_drawer_window();
}

// Returns how long the tracker may wait before its next debounce or timed check.
pub(super) fn wait_ms(
    dirty_since: Option<std::time::Instant>,
    last_reconcile: std::time::Instant,
    now: std::time::Instant,
    reconcile_ms: u128,
) -> u32 {
    let left = |since: std::time::Instant, span: u128| {
        span.saturating_sub(now.saturating_duration_since(since).as_millis())
    };
    let reconcile = left(last_reconcile, reconcile_ms);
    let settle = dirty_since.map_or(reconcile, |since| left(since, DEBOUNCE_MS));
    settle.min(reconcile) as u32
}

// Dispatches every waiting window message on the tracker thread.
fn pump_messages() {
    let mut message: MSG = unsafe { core::mem::zeroed() };
    while unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

// Shows, hides and places the drawer and readout to match the game's state and focus.
#[allow(clippy::too_many_arguments)]
fn reconcile(
    app: &App,
    game_hwnd: HWND,
    game_pid: u32,
    last_rect: &mut Rect,
    last_visible: &mut Option<(bool, bool)>,
    drawer_open: &Arc<AtomicBool>,
    warned_fullscreen: &mut bool,
    foreground_changed: bool,
) {
    let minimized = unsafe { IsIconic(game_hwnd) } != 0;
    let foreground = unsafe { GetForegroundWindow() };

    let ours: Vec<HWND> = our_hwnds();
    let foreground_is_relevant = foreground == game_hwnd || ours.contains(&foreground);
    if !foreground.is_null() {
        if let Some(state) = app.try_backend() {
            state.overlay.set_game_in_front(is_game_or_overlay(
                foreground,
                Some(game_hwnd),
                game_pid,
                &ours,
            ));
        }
    }

    let should_show = !minimized && foreground_is_relevant;
    let recording = app
        .try_backend()
        .is_some_and(|state| state.overlay.is_recording());
    let feedback = FEEDBACK_UNTIL_MS.load(Ordering::Relaxed) > now_ms();
    let hud_wanted = should_show && (recording || feedback);

    if !should_show && drawer_open.swap(false, Ordering::Relaxed) {
        log::info!("overlay: the foreground left the game, closing the drawer");
        let _ = app.emit("overlay-closed", serde_json::Value::Null);
        *last_visible = None;
    }
    let drawer_wanted = should_show && drawer_open.load(Ordering::Relaxed);

    if should_show {
        follow_client_rect(game_hwnd, last_rect);
    }

    if Some((drawer_wanted, hud_wanted)) != *last_visible {
        *last_visible = Some((drawer_wanted, hud_wanted));
        let rect = Some(*last_rect).filter(|rect| *rect != Rect::default());
        hud::place(rect, Some(hud_wanted), false);
        let at = rect.map(px);
        native::post(move |ui| {
            crate::views::overlay::place(ui, at, Some(drawer_wanted), Some(drawer_wanted));
        });
        if drawer_wanted {
            hud_above_drawer();
        }
    }

    if !should_show {
        return;
    }

    if foreground_changed {
        let covered: Vec<isize> = ours
            .iter()
            .filter(|hwnd| is_covered_by(**hwnd, game_hwnd))
            .map(|hwnd| *hwnd as isize)
            .collect();
        if !covered.is_empty() {
            native::post(move |_| {
                for raw in covered {
                    set_topmost(raw as HWND, true);
                }
            });
            hud_above_drawer();
        }

        if !*warned_fullscreen && is_exclusive_fullscreen(game_hwnd) {
            *warned_fullscreen = true;
            log::info!(
                "overlay: the game is in exclusive fullscreen, so the overlay cannot draw over it"
            );
            let _ = app.emit(FULLSCREEN_BLOCKED_EVENT, serde_json::Value::Null);
            platform::notify_if_backgrounded(
                app,
                "Peebify overlay",
                "Switch the game to Borderless or Windowed for the overlay to appear.",
            );
        }
    }
}

// Moves the drawer and readout when the game's client area has changed.
fn follow_client_rect(game_hwnd: HWND, last_rect: &mut Rect) {
    if let Some(rect) = client_rect(game_hwnd) {
        if rect != *last_rect {
            let level = if *last_rect == Rect::default() {
                log::Level::Info
            } else {
                log::Level::Debug
            };
            log::log!(
                level,
                "overlay: game client area at {},{} size {}x{}",
                rect.x,
                rect.y,
                rect.width,
                rect.height
            );
            *last_rect = rect;
            hud::place(Some(rect), None, false);
            let at = px(rect);
            native::post(move |ui| crate::views::overlay::place(ui, Some(at), None, None));
        }
    }
}

// ------------ Readout ------------
// The native readout opens once per session, with the drawer or on the first capture, and only where Windows has
// composition. It is always raised after the drawer.

static HUD_OPEN: AtomicBool = AtomicBool::new(false);

// Tells whether Windows has composition, which the readout needs, checking once.
fn composed() -> bool {
    static COMPOSED: OnceLock<bool> = OnceLock::new();
    *COMPOSED.get_or_init(|| {
        let composed = peebify_ui::surface::composition_available();
        if !composed {
            log::warn!("overlay: Windows composition is missing, so no session has a readout");
        }
        composed
    })
}

// Raises the readout above the drawer.
fn hud_above_drawer() {
    hud::place(None, None, true);
}

// Records the readout's handle once its window opens and asks the tracker to place it.
pub(in crate::backend) fn hud_ready(hwnd: isize) {
    if !HUD_OPEN.load(Ordering::SeqCst) {
        return;
    }
    HUD_HWND.store(hwnd as i64, Ordering::Relaxed);
    log::info!("overlay: the native readout window is open");
    let state = hook_state();
    state.windows_changed.store(true, Ordering::Relaxed);
    state.dirty.store(true, Ordering::Relaxed);
    wake_tracker();
}

// Logs that the readout window could not be opened.
pub(in crate::backend) fn hud_failed() {
    log::error!("overlay: the native readout window could not be opened, so this session has no readout");
}

