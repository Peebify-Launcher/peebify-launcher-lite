// ------------ Tray Icon ------------
// The notify icon, its tip and its popup menu, built from plain data, and placing a popup beside the icon. The shell
// call sits behind a small seam for tests.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconGetRect, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NIM_SETVERSION, NINF_KEY, NIN_SELECT, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER, NOTIFYICON_VERSION_4,
    NOTIFY_ICON_MESSAGE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CalculatePopupWindowPosition, ChangeWindowMessageFilterEx, CreateIcon, CreatePopupMenu, DestroyMenu,
    GetCursorPos, GetSystemMetrics, PostMessageW, SetForegroundWindow, TrackPopupMenu, CW_USEDEFAULT, HICON, HMENU,
    MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSGFLT_ALLOW, SM_MENUDROPALIGNMENT, TPM_BOTTOMALIGN, TPM_CENTERALIGN,
    TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_VERTICAL, TPM_WORKAREA, WM_CONTEXTMENU,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_OVERLAPPED,
};
use windows::core::{PCSTR, PCWSTR};

use crate::Px;
use crate::thread::{lock, Message, Ui};
use crate::window::{self, taskbar_created, wide, Answers, Spec, WindowId, TRAY_CALLBACK};

const WINDOW_CLASS: &str = "PeebifyTray";
const TIP_ROOM: usize = 127;
const BASE_DPI: u32 = 96;
const UXTHEME: &str = "uxtheme.dll";
const SET_PREFERRED_APP_MODE: usize = 135;
const FLUSH_MENU_THEMES: usize = 136;
const FORCE_DARK: i32 = 2;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub id: u32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
    pub children: Vec<Entry>,
}

pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayEvent {
    Open,
    Flyout(Px),
    Chosen(u32),
}

// ------------ The Icon ------------
// The icon's facts behind one lock, held only around a shell call, as any thread may add or remove it: its window, id,
// whether it shows, whether the shell took version 4 of the callback, its handle and its tip.

trait Shell: Sync {
    // Sends one notify-icon call to the shell and tells whether it took it.
    fn notify(&self, message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool;
}

struct Explorer;

impl Shell for Explorer {
    // Passes the notify-icon call to Windows and tells whether it took it.
    fn notify(&self, message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool {
        unsafe { Shell_NotifyIconW(message, data) }.as_bool()
    }
}

struct Icon {
    window: isize,
    id: u32,
    showing: bool,
    v4: bool,
    handle: isize,
    tip: Vec<u16>,
}

struct Tray {
    shell: &'static dyn Shell,
    icon: Mutex<Icon>,
}

static TRAY: Tray = Tray::new(&Explorer);

// Shows the tray icon with its tip and tells whether it is showing.
pub fn show(icon: &Pixels, tip: &str) -> bool {
    TRAY.show(icon, tip)
}

// Removes the tray icon, doing nothing when it is not showing.
pub fn hide() {
    TRAY.hide();
}

// Changes the icon's tip, keeping it for the next add while the icon is not showing.
pub fn set_tip(tip: &str) {
    TRAY.set_tip(tip);
}

impl Icon {
    // Builds the shell data that adds the icon with its callback message, handle and tip.
    fn added(&self) -> NOTIFYICONDATAW {
        let mut data = self.tipped();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = TRAY_CALLBACK;
        data.hIcon = HICON(self.handle as _);
        data
    }

    // Builds the shell data that changes only the icon's tip, shown as the standard tip under version 4.
    fn tipped(&self) -> NOTIFYICONDATAW {
        let mut data = self.removed();
        data.uFlags = NIF_TIP | NIF_SHOWTIP;
        for (to, from) in data.szTip.iter_mut().take(TIP_ROOM).zip(&self.tip) {
            *to = *from;
        }
        data
    }

    // Builds the shell data that asks for version 4 of the callback, which reports keyboard use and a menu key.
    fn versioned(&self) -> NOTIFYICONDATAW {
        let mut data = self.removed();
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        data
    }

    // Builds the shell data that names this icon by its window and id, enough to remove it.
    fn removed(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: HWND(self.window as _),
            uID: self.id,
            uFlags: NIF_ICON,
            ..Default::default()
        }
    }
}

impl Tray {
    // Makes a tray with no window and no icon that talks to the given shell.
    const fn new(shell: &'static dyn Shell) -> Self {
        let icon = Icon { window: 0, id: 0, showing: false, v4: false, handle: 0, tip: Vec::new() };
        Self { shell, icon: Mutex::new(icon) }
    }

    // Adds the icon under a fresh id, returning false before its window exists or if the icon or the shell fails.
    fn show(&self, pixels: &Pixels, tip: &str) -> bool {
        let mut icon = lock(&self.icon);
        if icon.window == 0 {
            return false;
        }
        if icon.showing {
            return true;
        }
        if icon.handle == 0 {
            let Some(handle) = icon_handle(pixels) else {
                return false;
            };
            icon.handle = handle;
        }
        icon.id = icon.id.wrapping_add(1);
        icon.tip = wide(tip);
        if self.shell.notify(NIM_ADD, &icon.added()) {
            icon.showing = true;
            icon.v4 = self.shell.notify(NIM_SETVERSION, &icon.versioned());
            return true;
        }
        // A busy shell can time out an add it still carries out, so a refused add is taken back.
        self.shell.notify(NIM_DELETE, &icon.removed());
        false
    }

    // Removes the icon if it is showing.
    fn hide(&self) {
        let mut icon = lock(&self.icon);
        if !icon.showing {
            return;
        }
        icon.showing = false;
        let _ = self.shell.notify(NIM_DELETE, &icon.removed());
    }

    // Keeps a new tip and gives it to the shell while the icon shows, skipping a tip that did not change.
    fn set_tip(&self, tip: &str) {
        let mut icon = lock(&self.icon);
        let tip = wide(tip);
        if icon.tip == tip {
            return;
        }
        icon.tip = tip;
        if icon.showing {
            let _ = self.shell.notify(NIM_MODIFY, &icon.tipped());
        }
    }

    // Removes and adds the icon again under the same id after the taskbar restarts, only while it shows.
    fn add_again(&self) {
        let mut icon = lock(&self.icon);
        if !icon.showing {
            return;
        }
        let _ = self.shell.notify(NIM_DELETE, &icon.removed());
        if self.shell.notify(NIM_ADD, &icon.added()) {
            icon.v4 = self.shell.notify(NIM_SETVERSION, &icon.versioned());
        } else {
            log::warn!("The tray icon could not be added again after the taskbar restarted.");
        }
    }

    // Tells whether the shell reports clicks to the icon in version 4 of the callback.
    fn v4(&self) -> bool {
        lock(&self.icon).v4
    }

    // Returns where the icon sits on screen, or nothing while it is not showing or sits in the hidden overflow.
    fn rect(&self) -> Option<Px> {
        let icon = lock(&self.icon);
        if !icon.showing {
            return None;
        }
        let named = NOTIFYICONIDENTIFIER {
            cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: HWND(icon.window as _),
            uID: icon.id,
            ..Default::default()
        };
        let rect = unsafe { Shell_NotifyIconGetRect(&named) }.ok()?;
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        (w > 0 && h > 0).then_some(Px { x: rect.left, y: rect.top, w, h })
    }
}

// Makes a Windows icon from the RGBA pixels, or returns nothing when they do not fill the size.
fn icon_handle(pixels: &Pixels) -> Option<isize> {
    let count = pixels.width as usize * pixels.height as usize;
    if count == 0 || pixels.rgba.len() != count * 4 {
        log::error!("The tray icon's pixels do not fill {} x {}", pixels.width, pixels.height);
        return None;
    }
    let mut colors = pixels.rgba.clone();
    let mut mask = Vec::with_capacity(count);
    for pixel in colors.chunks_exact_mut(4) {
        if let [red, _, blue, alpha] = pixel {
            mask.push(alpha.wrapping_sub(u8::MAX));
            std::mem::swap(red, blue);
        }
    }
    let made =
        unsafe { CreateIcon(None, pixels.width as i32, pixels.height as i32, 1, 32, mask.as_ptr(), colors.as_ptr()) };
    match made {
        Ok(icon) => Some(icon.0 as isize),
        Err(error) => {
            log::error!("The tray icon could not be made: {error}");
            None
        }
    }
}

// ------------ Placing A Popup ------------
// A popup opened from the icon sits beside it inside the work area: above it on a bottom taskbar, flipped where there
// is no room, and sized for the dots per inch of the monitor the icon is on.

// Returns the dots per inch of the monitor a screen rectangle is on, 96 when Windows cannot say.
pub fn dpi_at(rect: Px) -> u32 {
    let area = RECT { left: rect.x, top: rect.y, right: rect.x + rect.w, bottom: rect.y + rect.h };
    let monitor = unsafe { MonitorFromRect(&area, MONITOR_DEFAULTTONEAREST) };
    let (mut x, mut y) = (0, 0);
    match unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) } {
        Ok(()) if x > 0 => x,
        _ => BASE_DPI,
    }
}

// Returns where a popup of the given size goes beside the icon's rectangle, kept inside the work area.
pub fn popup_rect(anchor: Px, size: (i32, i32)) -> Px {
    let point = POINT { x: anchor.x + anchor.w / 2, y: anchor.y };
    let wanted = SIZE { cx: size.0, cy: size.1 };
    let avoid = RECT { left: anchor.x, top: anchor.y, right: anchor.x + anchor.w, bottom: anchor.y + anchor.h };
    let flags = TPM_CENTERALIGN | TPM_BOTTOMALIGN | TPM_VERTICAL | TPM_WORKAREA;
    let mut placed = RECT::default();
    match unsafe { CalculatePopupWindowPosition(&point, &wanted, flags.0, Some(&avoid), &mut placed) } {
        Ok(()) => Px { x: placed.left, y: placed.top, w: size.0, h: size.1 },
        Err(_) => Px { x: point.x - size.0 / 2, y: point.y - size.1, w: size.0, h: size.1 },
    }
}

// ------------ The Menu ------------
// The hidden window the icon reports to, the newest entries and the popup, run as an effect as it pumps messages. A
// double click opens the launcher once; the clicks the shell sends around it within the double-click time are dropped.

struct Menu {
    tray: &'static Tray,
    hwnd: isize,
    on: Option<fn(&mut Ui, TrayEvent)>,
    entries: Vec<Entry>,
    open: bool,
    opened: Option<Instant>,
    popup: fn(isize, POINT, &[Entry]) -> u32,
}

impl Default for Menu {
    // Makes the menu state with no window, no entries and the real popup.
    fn default() -> Self {
        Self { tray: &TRAY, hwnd: 0, on: None, entries: Vec::new(), open: false, opened: None, popup }
    }
}

// Sets the tray's event handler and makes its hidden window once, telling whether the window exists.
pub fn prepare(ui: &mut Ui, on: fn(&mut Ui, TrayEvent)) -> bool {
    let menu = ui.slot::<Menu>();
    menu.on = Some(on);
    if menu.hwnd != 0 {
        return true;
    }
    let tray = menu.tray;
    let spec = Spec {
        class: WINDOW_CLASS,
        title: "",
        style: WS_OVERLAPPED.0,
        ex_style: (WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW).0,
        rect: Px { x: CW_USEDEFAULT, y: 0, w: CW_USEDEFAULT, h: 0 },
        answers: Answers::default(),
    };
    let Some(hwnd) = window::create(ui, &spec, on_window).and_then(|made| window::hwnd(ui, made)) else {
        return false;
    };
    let allowed = unsafe { ChangeWindowMessageFilterEx(HWND(hwnd as _), taskbar_created(), MSGFLT_ALLOW, None) };
    if let Err(error) = allowed {
        log::warn!("The tray window may miss a restarted taskbar: {error}");
    }
    prefer_dark_menus();
    ui.slot::<Menu>().hwnd = hwnd;
    lock(&tray.icon).window = hwnd;
    true
}

// Asks Windows once to draw this app's popup menus dark, through uxtheme's unnamed exports, when they exist.
fn prefer_dark_menus() {
    static ASKED: AtomicBool = AtomicBool::new(false);
    if ASKED.swap(true, Ordering::SeqCst) {
        return;
    }
    type SetMode = unsafe extern "system" fn(i32) -> i32;
    type Flush = unsafe extern "system" fn();
    let (Some(set), Some(flush)) = (ordinal(SET_PREFERRED_APP_MODE), ordinal(FLUSH_MENU_THEMES)) else {
        return;
    };
    unsafe {
        std::mem::transmute::<usize, SetMode>(set)(FORCE_DARK);
        std::mem::transmute::<usize, Flush>(flush)();
    }
}

// Finds an export of uxtheme by its number, which is how these two are reached.
fn ordinal(number: usize) -> Option<usize> {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    let name = wide(UXTHEME);
    let module = unsafe { GetModuleHandleW(PCWSTR(name.as_ptr())) }
        .or_else(|_| unsafe { LoadLibraryW(PCWSTR(name.as_ptr())) })
        .ok()?;
    unsafe { GetProcAddress(module, PCSTR(number as *const u8)) }.map(|found| found as usize)
}

// Replaces the entries the next popup menu shows.
pub fn set_menu(ui: &mut Ui, menu: Vec<Entry>) {
    ui.slot::<Menu>().entries = menu;
}

// Passes the tray window's messages to the tray handler.
fn on_window(ui: &mut Ui, _: WindowId, message: &Message) {
    handle(ui, message);
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Asked {
    Select(POINT),
    Open,
    Menu(POINT),
}

// Reads a callback's event and anchor point, under version 4 from its own fields, else from the pointer.
fn asked(message: &Message, v4: bool) -> Option<Asked> {
    let event = (message.lparam as usize & 0xFFFF) as u32;
    let at = if v4 {
        let (x, y) = (message.wparam & 0xFFFF, message.wparam >> 16 & 0xFFFF);
        POINT { x: x as u16 as i16 as i32, y: y as u16 as i16 as i32 }
    } else {
        let mut at = POINT::default();
        let _ = unsafe { GetCursorPos(&mut at) };
        at
    };
    match (v4, event) {
        (true, NIN_SELECT) | (false, WM_LBUTTONUP) => Some(Asked::Select(at)),
        (true, event) if event == NIN_SELECT | NINF_KEY => Some(Asked::Select(at)),
        (_, WM_LBUTTONDBLCLK) => Some(Asked::Open),
        (true, WM_CONTEXTMENU) | (false, WM_RBUTTONUP) => Some(Asked::Menu(at)),
        _ => None,
    }
}

// Opens the flyout on a click, the launcher on a double click and the menu on a right click; re-adds it for a taskbar.
fn handle(ui: &mut Ui, message: &Message) {
    if message.id == taskbar_created() {
        ui.slot::<Menu>().tray.add_again();
        return;
    }
    if message.id != TRAY_CALLBACK {
        return;
    }
    let tray = ui.slot::<Menu>().tray;
    let just_opened = ui.slot::<Menu>().opened.is_some_and(|at| at.elapsed() < double_click());
    match asked(message, tray.v4()) {
        Some(Asked::Select(_)) if just_opened => {}
        Some(Asked::Select(at)) => {
            let rect = tray.rect().unwrap_or(Px { x: at.x, y: at.y, w: 1, h: 1 });
            emit(ui, TrayEvent::Flyout(rect));
        }
        Some(Asked::Open) if just_opened => {}
        Some(Asked::Open) => {
            ui.slot::<Menu>().opened = Some(Instant::now());
            emit(ui, TrayEvent::Open);
        }
        Some(Asked::Menu(at)) => open_menu(ui, at),
        None => {}
    }
}

// Returns the double-click time Windows uses.
fn double_click() -> Duration {
    Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }))
}

// Hands a tray event to the handler set by prepare, if there is one.
fn emit(ui: &mut Ui, event: TrayEvent) {
    if let Some(on) = ui.slot::<Menu>().on {
        on(ui, event);
    }
}

// Opens the popup menu at the point as an effect, at most one at a time, and reports the entry chosen.
fn open_menu(ui: &mut Ui, at: POINT) {
    let menu = ui.slot::<Menu>();
    if menu.open || menu.hwnd == 0 {
        return;
    }
    menu.open = true;
    let (hwnd, entries, popup) = (menu.hwnd, menu.entries.clone(), menu.popup);
    ui.effect(
        move || popup(hwnd, at, &entries),
        |ui, chosen| {
            ui.slot::<Menu>().open = false;
            if chosen != 0 {
                emit(ui, TrayEvent::Chosen(chosen));
            }
        },
    );
}

// Shows the popup menu at the point on the user's menu side, blocking until it closes, and returns the chosen id or 0.
fn popup(hwnd: isize, at: POINT, entries: &[Entry]) -> u32 {
    let Some(menu) = build(entries) else {
        return 0;
    };
    let hwnd = HWND(hwnd as _);
    let side = if unsafe { GetSystemMetrics(SM_MENUDROPALIGNMENT) } != 0 { TPM_RIGHTALIGN } else { TPM_LEFTALIGN };
    let flags = TPM_BOTTOMALIGN | side | TPM_RETURNCMD | TPM_NONOTIFY;
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let chosen = TrackPopupMenu(menu, flags, at.x, at.y, None, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        chosen.0 as u32
    }
}

// Builds a Windows popup menu from the entries, with submenus, separators and greyed items.
fn build(entries: &[Entry]) -> Option<HMENU> {
    let menu = match unsafe { CreatePopupMenu() } {
        Ok(menu) => menu,
        Err(error) => {
            log::error!("The tray menu could not be made: {error}");
            return None;
        }
    };
    for entry in entries {
        let label = wide(&entry.label);
        let state = if entry.enabled { MF_STRING } else { MF_STRING | MF_GRAYED };
        let added = if entry.separator {
            unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) }
        } else if entry.children.is_empty() {
            unsafe { AppendMenuW(menu, state, entry.id as usize, PCWSTR(label.as_ptr())) }
        } else {
            let Some(children) = build(&entry.children) else {
                continue;
            };
            unsafe { AppendMenuW(menu, state | MF_POPUP, children.0 as usize, PCWSTR(label.as_ptr())) }
        };
        if let Err(error) = added {
            log::error!("The tray menu entry {} could not be added: {error}", entry.label);
        }
    }
    Some(menu)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::Duration;

    use windows::Win32::UI::Shell::NIF_GUID;
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, GetMenuItemCount, GetMenuItemInfoW, IsWindow, SendMessageW, MENUITEMINFOW, MFS_GRAYED,
        MFT_SEPARATOR, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU, WM_CLOSE, WM_MOUSEMOVE,
    };
    use windows::core::{GUID, PWSTR};

    use crate::thread::{seat, Running};

    use super::*;

    // ------------ Tray Icon Tests ------------
    // Every test uses a fake shell that writes down its calls, so none puts an icon in the notification area, and no
    // test shows a menu.

    const TIP: &str = "Peebify Launcher";
    const ADD: u32 = NIM_ADD.0;
    const VERSION: u32 = NIM_SETVERSION.0;
    const DELETE: u32 = NIM_DELETE.0;
    const MODIFY: u32 = NIM_MODIFY.0;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Call {
        message: u32,
        id: u32,
        window: isize,
        flags: u32,
        callback: u32,
        icon: bool,
        tip: String,
        version: u32,
        guid: bool,
    }

    #[derive(Default)]
    struct FakeShell {
        calls: Mutex<Vec<Call>>,
        refuses: std::sync::atomic::AtomicBool,
    }

    impl Shell for FakeShell {
        fn notify(&self, message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool {
            let length = data.szTip.iter().position(|unit| *unit == 0).unwrap_or(data.szTip.len());
            lock(&self.calls).push(Call {
                message: message.0,
                id: data.uID,
                window: data.hWnd.0 as isize,
                flags: data.uFlags.0,
                callback: data.uCallbackMessage,
                icon: !data.hIcon.0.is_null(),
                tip: String::from_utf16_lossy(&data.szTip[..length]),
                version: unsafe { data.Anonymous.uVersion },
                guid: data.uFlags.contains(NIF_GUID) || data.guidItem != GUID::zeroed(),
            });
            !self.refuses.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    #[derive(Default)]
    struct Noted(Vec<TrayEvent>);

    fn noted(ui: &mut Ui, event: TrayEvent) {
        ui.slot::<Noted>().0.push(event);
    }

    fn fake() -> (&'static Tray, &'static FakeShell) {
        let shell: &'static FakeShell = Box::leak(Box::default());
        (Box::leak(Box::new(Tray::new(shell))), shell)
    }

    fn prepared(running: &Running, tray: &'static Tray) -> isize {
        seat::ask(running, move |ui| {
            ui.slot::<Menu>().tray = tray;
            assert!(prepare(ui, noted));
            assert!(prepare(ui, noted));
        });
        lock(&tray.icon).window
    }

    fn pixels() -> Pixels {
        Pixels { width: 256, height: 256, rgba: vec![128; 256 * 256 * 4] }
    }

    fn blank(message: u32, id: u32, window: isize) -> Call {
        let (flags, callback, icon, tip, version, guid) = (NIF_ICON.0, 0, false, String::new(), 0, false);
        Call { message, id, window, flags, callback, icon, tip, version, guid }
    }

    fn added(id: u32, window: isize) -> Call {
        Call {
            flags: (NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP).0,
            callback: TRAY_CALLBACK,
            icon: true,
            tip: TIP.to_string(),
            ..blank(ADD, id, window)
        }
    }

    fn versioned(id: u32, window: isize) -> Call {
        Call { version: NOTIFYICON_VERSION_4, ..blank(VERSION, id, window) }
    }

    fn removed(id: u32, window: isize) -> Call {
        blank(DELETE, id, window)
    }

    fn click(button: u32) -> Message {
        Message { hwnd: 99, id: TRAY_CALLBACK, wparam: 1, lparam: button as isize, payload: None }
    }

    fn item(id: u32, label: &str, enabled: bool) -> Entry {
        Entry { id, label: label.to_string(), enabled, ..Default::default() }
    }

    fn read(menu: HMENU) -> Vec<Entry> {
        let count = unsafe { GetMenuItemCount(Some(menu)) };
        (0..count as u32)
            .map(|at| {
                let mut label = [0u16; 128];
                let mut info = MENUITEMINFOW {
                    cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_SUBMENU | MIIM_STRING,
                    dwTypeData: PWSTR(label.as_mut_ptr()),
                    cch: label.len() as u32,
                    ..Default::default()
                };
                unsafe { GetMenuItemInfoW(menu, at, true, &mut info) }.unwrap();
                if info.fType.contains(MFT_SEPARATOR) {
                    return Entry { separator: true, ..Default::default() };
                }
                let children = if info.hSubMenu.is_invalid() { Vec::new() } else { read(info.hSubMenu) };
                Entry {
                    id: if children.is_empty() { info.wID } else { 0 },
                    label: String::from_utf16_lossy(&label[..info.cch as usize]),
                    enabled: info.fState.0 & MFS_GRAYED.0 == 0,
                    separator: false,
                    children,
                }
            })
            .collect()
    }

    #[test]
    fn the_popup_menu_has_the_items_and_states_of_the_entries() {
        let entries = vec![
            item(1, "Show Launcher", true),
            Entry { separator: true, ..Default::default() },
            Entry {
                children: vec![item(100, "A game that is ready", true), item(101, "A game that is not", false)],
                ..item(0, "Launch a game", true)
            },
            Entry { separator: true, ..Default::default() },
            item(2, "Quit", true),
        ];
        let menu = build(&entries).unwrap();
        assert_eq!(read(menu), entries);
        unsafe { DestroyMenu(menu) }.unwrap();
    }

    #[test]
    fn an_icon_handle_is_made_from_a_256_pixel_buffer() {
        let handle = icon_handle(&pixels()).unwrap();
        assert_ne!(handle, 0);
        unsafe { DestroyIcon(HICON(handle as _)) }.unwrap();
        assert!(icon_handle(&Pixels { width: 256, height: 256, rgba: vec![0; 64] }).is_none());
        assert!(icon_handle(&Pixels { width: 0, height: 0, rgba: Vec::new() }).is_none());
    }

    #[test]
    fn a_shell_that_refuses_the_icon_leaves_it_not_showing_and_taken_back() {
        let (tray, shell) = fake();
        lock(&tray.icon).window = 99;
        shell.refuses.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!tray.show(&pixels(), TIP));
        assert!(!lock(&tray.icon).showing);
        assert_eq!(*lock(&shell.calls), vec![added(1, 99), removed(1, 99)]);
        tray.hide();
        assert_eq!(lock(&shell.calls).len(), 2, "nothing is showing, so nothing is removed");
        shell.refuses.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(tray.show(&pixels(), TIP));
        assert_eq!(lock(&shell.calls)[2..], [added(2, 99), versioned(2, 99)]);
        assert!(tray.v4());
    }

    #[test]
    fn the_icon_is_added_before_show_returns_and_gone_before_hide_returns() {
        let (unprepared, silent) = fake();
        assert!(!unprepared.show(&pixels(), TIP));
        assert!(lock(&silent.calls).is_empty());

        let (tray, shell) = fake();
        let running = seat::started();
        let window = prepared(&running, tray);
        assert_ne!(window, 0);
        assert!(tray.show(&pixels(), TIP));
        assert_eq!(*lock(&shell.calls), vec![added(1, window), versioned(1, window)]);
        assert!(tray.show(&pixels(), TIP));
        assert_eq!(lock(&shell.calls).len(), 2);
        tray.hide();
        assert_eq!(*lock(&shell.calls), vec![added(1, window), versioned(1, window), removed(1, window)]);
        tray.hide();
        assert_eq!(lock(&shell.calls).len(), 3);
        assert!(running.stop(Duration::from_secs(10)));
    }

    #[test]
    fn each_show_takes_the_next_id_starting_at_one_and_no_call_sets_a_guid() {
        let (tray, shell) = fake();
        lock(&tray.icon).window = 99;
        for _ in 0..3 {
            assert!(tray.show(&pixels(), TIP));
            tray.hide();
        }
        let calls = lock(&shell.calls);
        let ids: Vec<(u32, u32)> =
            calls.iter().filter(|call| call.message != VERSION).map(|call| (call.message, call.id)).collect();
        assert_eq!(ids, vec![(ADD, 1), (DELETE, 1), (ADD, 2), (DELETE, 2), (ADD, 3), (DELETE, 3)]);
        assert!(calls.iter().all(|call| !call.guid));
    }

    #[test]
    fn a_new_tip_is_kept_while_hidden_and_sent_while_showing_once() {
        let (tray, shell) = fake();
        lock(&tray.icon).window = 99;
        tray.set_tip("Downloading");
        assert!(lock(&shell.calls).is_empty());
        assert!(tray.show(&pixels(), TIP));
        tray.set_tip("Downloading 42%");
        tray.set_tip("Downloading 42%");
        let calls = lock(&shell.calls);
        assert_eq!(calls.len(), 3);
        let tipped = &calls[2];
        assert_eq!((tipped.message, tipped.id, tipped.tip.as_str()), (MODIFY, 1, "Downloading 42%"));
        assert_eq!(tipped.flags, (NIF_TIP | NIF_SHOWTIP).0);
    }

    #[test]
    fn a_posted_taskbar_created_adds_the_icon_again_with_the_same_id_only_while_it_should_show() {
        let (tray, shell) = fake();
        let running = seat::started();
        let window = prepared(&running, tray);
        let restart = || {
            unsafe { PostMessageW(Some(HWND(window as _)), taskbar_created(), WPARAM(0), LPARAM(0)) }.unwrap();
            seat::ask(&running, |_| ());
            seat::ask(&running, |_| ());
        };
        restart();
        assert!(lock(&shell.calls).is_empty());
        assert!(tray.show(&pixels(), TIP));
        restart();
        let wanted = vec![
            added(1, window),
            versioned(1, window),
            removed(1, window),
            added(1, window),
            versioned(1, window),
        ];
        assert_eq!(*lock(&shell.calls), wanted);
        tray.hide();
        restart();
        assert_eq!(lock(&shell.calls).len(), 6);
        assert!(running.stop(Duration::from_secs(10)));
    }

    #[test]
    fn show_and_hide_from_two_threads_leave_one_consistent_state() {
        let (tray, shell) = fake();
        lock(&tray.icon).window = 99;
        let workers: Vec<_> = (0..2)
            .map(|_| {
                std::thread::spawn(move || {
                    let pixels = pixels();
                    for _ in 0..200 {
                        tray.show(&pixels, TIP);
                        tray.hide();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        let (mut showing, mut last) = (false, 0);
        for call in lock(&shell.calls).iter().filter(|call| call.message != VERSION) {
            if call.message == ADD {
                assert!(!showing);
                assert_eq!(call.id, last + 1);
                last = call.id;
            } else {
                assert!(showing);
                assert_eq!(call.id, last);
            }
            showing = call.message == ADD;
        }
        assert!(!showing);
        assert!(!lock(&tray.icon).showing);
        assert!(last >= 200);
    }

    #[test]
    fn version_4_callbacks_read_their_event_and_anchor_and_the_old_ones_their_buttons() {
        let at = |x: i16, y: i16| (x as u16 as usize) | (y as u16 as usize) << 16;
        let message = |event: u32, wparam: usize| Message {
            hwnd: 99,
            id: TRAY_CALLBACK,
            wparam,
            lparam: (7u32 << 16 | event) as isize,
            payload: None,
        };
        let point = |x: i32, y: i32| POINT { x, y };
        assert_eq!(asked(&message(NIN_SELECT, at(-20, 900)), true), Some(Asked::Select(point(-20, 900))));
        assert_eq!(asked(&message(NIN_SELECT | NINF_KEY, at(5, 6)), true), Some(Asked::Select(point(5, 6))));
        assert_eq!(asked(&message(WM_CONTEXTMENU, at(1900, 1060)), true), Some(Asked::Menu(point(1900, 1060))));
        assert_eq!(asked(&message(WM_LBUTTONDBLCLK, 0), true), Some(Asked::Open));
        for ignored in [WM_LBUTTONUP, WM_RBUTTONUP, WM_MOUSEMOVE] {
            assert_eq!(asked(&message(ignored, 0), true), None);
        }
        assert!(matches!(asked(&click(WM_LBUTTONUP), false), Some(Asked::Select(_))));
        assert!(matches!(asked(&click(WM_RBUTTONUP), false), Some(Asked::Menu(_))));
        assert_eq!(asked(&click(WM_LBUTTONDBLCLK), false), Some(Asked::Open));
        assert_eq!(asked(&click(NIN_SELECT), false), None);
    }

    #[test]
    fn a_popup_keeps_its_size_and_the_dpi_is_never_zero() {
        let icon = Px { x: 1800, y: 1050, w: 24, h: 24 };
        let placed = popup_rect(icon, (340, 420));
        assert_eq!((placed.w, placed.h), (340, 420));
        assert!(dpi_at(icon) >= BASE_DPI / 2);
    }

    thread_local! {
        static POPUPS: Cell<u32> = const { Cell::new(0) };
    }

    fn a_menu_that_is_clicked_again(_: isize, _: POINT, _: &[Entry]) -> u32 {
        POPUPS.set(POPUPS.get() + 1);
        seat::enter(|ui| handle(ui, &click(WM_RBUTTONUP)));
        2
    }

    #[test]
    fn a_tray_click_while_the_menu_is_open_opens_no_second_menu() {
        seat::take();
        seat::enter(|ui| {
            let menu = ui.slot::<Menu>();
            menu.hwnd = 99;
            menu.on = Some(noted);
            menu.popup = a_menu_that_is_clicked_again;
        });
        seat::enter(|ui| handle(ui, &click(WM_RBUTTONUP)));
        assert_eq!(POPUPS.get(), 1);
        assert_eq!(seat::enter(|ui| std::mem::take(&mut ui.slot::<Noted>().0)), vec![TrayEvent::Chosen(2)]);
        seat::enter(|ui| handle(ui, &click(WM_RBUTTONUP)));
        assert_eq!(POPUPS.get(), 2);
        seat::enter(|ui| {
            ui.slot::<Noted>().0.clear();
            handle(ui, &click(WM_LBUTTONUP));
            handle(ui, &click(WM_LBUTTONDBLCLK));
            handle(ui, &click(WM_MOUSEMOVE));
        });
        let heard = seat::enter(|ui| std::mem::take(&mut ui.slot::<Noted>().0));
        assert!(matches!(heard[..], [TrayEvent::Flyout(_), TrayEvent::Open]), "{heard:?}");
        assert_eq!(POPUPS.get(), 2);
    }

    #[test]
    fn a_double_click_opens_the_launcher_once_and_swallows_the_clicks_around_it() {
        seat::take();
        seat::enter(|ui| {
            let menu = ui.slot::<Menu>();
            menu.hwnd = 99;
            menu.on = Some(noted);
            handle(ui, &click(WM_LBUTTONDBLCLK));
            handle(ui, &click(WM_LBUTTONUP));
            handle(ui, &click(WM_LBUTTONDBLCLK));
        });
        assert_eq!(seat::enter(|ui| std::mem::take(&mut ui.slot::<Noted>().0)), vec![TrayEvent::Open]);
        seat::enter(|ui| ui.slot::<Menu>().opened = Instant::now().checked_sub(Duration::from_secs(10)));
        seat::enter(|ui| handle(ui, &click(WM_LBUTTONDBLCLK)));
        assert_eq!(seat::enter(|ui| std::mem::take(&mut ui.slot::<Noted>().0)), vec![TrayEvent::Open]);
    }

    #[test]
    fn a_close_message_to_the_tray_window_is_ignored() {
        let (tray, _) = fake();
        let running = seat::started();
        let window = prepared(&running, tray);
        unsafe { PostMessageW(Some(HWND(window as _)), WM_CLOSE, WPARAM(0), LPARAM(0)) }.unwrap();
        unsafe { SendMessageW(HWND(window as _), WM_CLOSE, None, None) };
        seat::ask(&running, |_| ());
        assert!(unsafe { IsWindow(Some(HWND(window as _))) }.as_bool());
        assert!(running.stop(Duration::from_secs(10)));
    }
}
