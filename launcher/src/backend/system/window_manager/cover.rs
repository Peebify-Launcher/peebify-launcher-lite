// ------------ Cover Watch ------------
// Notices when another window covers the main window or the display goes off, so what moves can pause, and rests the
// views a few seconds after the window is put away while a game runs.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Power::{RegisterPowerSettingNotification, POWERBROADCAST_SETTING};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetForegroundWindow, GetMessageW, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, RegisterClassW, DEVICE_NOTIFY_WINDOW_HANDLE,
    GWL_EXSTYLE, GW_HWNDPREV, HWND_MESSAGE, MSG, PBT_POWERSETTINGCHANGE, WM_POWERBROADCAST, WNDCLASSW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
};

use super::super::host::{self, App};
use super::super::native;
use super::{native_window, RESTING};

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
        native::post(crate::views::rest);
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
pub(super) fn wake_cover_watch() {
    COVER_WAKE.notify_one();
}

// Starts the loop that sends window-covered whenever the covered state changes.
pub fn start_cover_watch(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        loop {
            let watching = native_window::hwnd().filter(|hwnd| watchable(*hwnd as HWND));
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
