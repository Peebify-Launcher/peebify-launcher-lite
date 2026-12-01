// ------------ Tray Icon ------------
// The notify icon and its popup menu, built from plain data. The shell call sits behind a small seam for tests.

use std::sync::Mutex;

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, NOTIFY_ICON_MESSAGE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreateIcon, CreatePopupMenu, DestroyMenu, GetCursorPos, PostMessageW,
    SetForegroundWindow, TrackPopupMenu, CW_USEDEFAULT, HICON, HMENU, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING,
    MSGFLT_ALLOW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL,
    WM_RBUTTONUP, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_OVERLAPPED,
};
use windows::core::PCWSTR;

use crate::Px;
use crate::thread::{lock, Message, Ui};
use crate::window::{self, taskbar_created, wide, Answers, Spec, WindowId, TRAY_CALLBACK};

const WINDOW_CLASS: &str = "PeebifyTray";
const TIP_ROOM: usize = 127;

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
    Chosen(u32),
}

// ------------ The Icon ------------
// The icon's facts behind one lock, because any thread may add or remove it: its window, its id, whether it is
// showing, its handle and its tip. The lock is held only around a shell call.

trait Shell: Sync {
    // Sends one notify-icon call to the shell.
    fn notify(&self, message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW);
}

struct Explorer;

impl Shell for Explorer {
    // Passes the notify-icon call to Windows, ignoring a shell that refuses it.
    fn notify(&self, message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) {
        let _ = unsafe { Shell_NotifyIconW(message, data) };
    }
}

struct Icon {
    window: isize,
    id: u32,
    showing: bool,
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

impl Icon {
    // Builds the shell data that adds the icon with its callback message, handle and tip.
    fn added(&self) -> NOTIFYICONDATAW {
        let mut data = self.removed();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = TRAY_CALLBACK;
        data.hIcon = HICON(self.handle as _);
        for (to, from) in data.szTip.iter_mut().take(TIP_ROOM).zip(&self.tip) {
            *to = *from;
        }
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
        Self { shell, icon: Mutex::new(Icon { window: 0, id: 0, showing: false, handle: 0, tip: Vec::new() }) }
    }

    // Adds the icon under a fresh id, returning false before its window exists or if the icon fails.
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
        icon.showing = true;
        self.shell.notify(NIM_ADD, &icon.added());
        true
    }

    // Removes the icon if it is showing.
    fn hide(&self) {
        let mut icon = lock(&self.icon);
        if !icon.showing {
            return;
        }
        icon.showing = false;
        self.shell.notify(NIM_DELETE, &icon.removed());
    }

    // Removes and adds the icon again under the same id after the taskbar restarts, only while it shows.
    fn add_again(&self) {
        let (gone, back) = {
            let icon = lock(&self.icon);
            if !icon.showing {
                return;
            }
            (icon.removed(), icon.added())
        };
        self.shell.notify(NIM_DELETE, &gone);
        self.shell.notify(NIM_ADD, &back);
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

// ------------ The Menu ------------
// What stays on the UI thread: the hidden window the icon reports to, the newest menu entries, and the popup, which
// runs as an effect because it pumps messages for as long as it is open.

struct Menu {
    tray: &'static Tray,
    hwnd: isize,
    on: Option<fn(&mut Ui, TrayEvent)>,
    entries: Vec<Entry>,
    open: bool,
    popup: fn(isize, &[Entry]) -> u32,
}

impl Default for Menu {
    // Makes the menu state with no window, no entries and the real popup.
    fn default() -> Self {
        Self { tray: &TRAY, hwnd: 0, on: None, entries: Vec::new(), open: false, popup }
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
    ui.slot::<Menu>().hwnd = hwnd;
    lock(&tray.icon).window = hwnd;
    true
}

// Replaces the entries the next popup menu shows.
pub fn set_menu(ui: &mut Ui, menu: Vec<Entry>) {
    ui.slot::<Menu>().entries = menu;
}

// Passes the tray window's messages to the tray handler.
fn on_window(ui: &mut Ui, _: WindowId, message: &Message) {
    handle(ui, message);
}

// Opens the launcher on a left click, the menu on a right click, and re-adds the icon for a new taskbar.
fn handle(ui: &mut Ui, message: &Message) {
    if message.id == TRAY_CALLBACK {
        match message.lparam as u32 {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => emit(ui, TrayEvent::Open),
            WM_RBUTTONUP => open_menu(ui),
            _ => {}
        }
    } else if message.id == taskbar_created() {
        ui.slot::<Menu>().tray.add_again();
    }
}

// Hands a tray event to the handler set by prepare, if there is one.
fn emit(ui: &mut Ui, event: TrayEvent) {
    if let Some(on) = ui.slot::<Menu>().on {
        on(ui, event);
    }
}

// Opens the popup menu as an effect, at most one at a time, and reports the entry chosen.
fn open_menu(ui: &mut Ui) {
    let menu = ui.slot::<Menu>();
    if menu.open || menu.hwnd == 0 {
        return;
    }
    menu.open = true;
    let (hwnd, entries, popup) = (menu.hwnd, menu.entries.clone(), menu.popup);
    ui.effect(
        move || popup(hwnd, &entries),
        |ui, chosen| {
            ui.slot::<Menu>().open = false;
            if chosen != 0 {
                emit(ui, TrayEvent::Chosen(chosen));
            }
        },
    );
}

// Shows the popup menu at the pointer and blocks until it closes, returning the chosen id or 0.
fn popup(hwnd: isize, entries: &[Entry]) -> u32 {
    let Some(menu) = build(entries) else {
        return 0;
    };
    let hwnd = HWND(hwnd as _);
    let mut at = POINT::default();
    let flags = TPM_BOTTOMALIGN | TPM_LEFTALIGN | TPM_RETURNCMD | TPM_NONOTIFY;
    unsafe {
        let _ = GetCursorPos(&mut at);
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

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct Call {
        add: bool,
        id: u32,
        window: isize,
        flags: u32,
        callback: u32,
        icon: bool,
        tip: String,
        guid: bool,
    }

    #[derive(Default)]
    struct FakeShell {
        calls: Mutex<Vec<Call>>,
    }

    impl Shell for FakeShell {
        fn notify(&self, message: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) {
            let length = data.szTip.iter().position(|unit| *unit == 0).unwrap_or(data.szTip.len());
            lock(&self.calls).push(Call {
                add: message == NIM_ADD,
                id: data.uID,
                window: data.hWnd.0 as isize,
                flags: data.uFlags.0,
                callback: data.uCallbackMessage,
                icon: !data.hIcon.0.is_null(),
                tip: String::from_utf16_lossy(&data.szTip[..length]),
                guid: data.uFlags.contains(NIF_GUID) || data.guidItem != GUID::zeroed(),
            });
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

    fn added(id: u32, window: isize) -> Call {
        Call {
            add: true,
            id,
            window,
            flags: (NIF_MESSAGE | NIF_ICON | NIF_TIP).0,
            callback: TRAY_CALLBACK,
            icon: true,
            tip: TIP.to_string(),
            guid: false,
        }
    }

    fn removed(id: u32, window: isize) -> Call {
        Call { add: false, id, window, flags: NIF_ICON.0, callback: 0, icon: false, tip: String::new(), guid: false }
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
    fn the_icon_is_added_before_show_returns_and_gone_before_hide_returns() {
        let (unprepared, silent) = fake();
        assert!(!unprepared.show(&pixels(), TIP));
        assert!(lock(&silent.calls).is_empty());

        let (tray, shell) = fake();
        let running = seat::started();
        let window = prepared(&running, tray);
        assert_ne!(window, 0);
        assert!(tray.show(&pixels(), TIP));
        assert_eq!(*lock(&shell.calls), vec![added(1, window)]);
        assert!(tray.show(&pixels(), TIP));
        assert_eq!(lock(&shell.calls).len(), 1);
        tray.hide();
        assert_eq!(*lock(&shell.calls), vec![added(1, window), removed(1, window)]);
        tray.hide();
        assert_eq!(lock(&shell.calls).len(), 2);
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
        let ids: Vec<(bool, u32)> = calls.iter().map(|call| (call.add, call.id)).collect();
        assert_eq!(ids, vec![(true, 1), (false, 1), (true, 2), (false, 2), (true, 3), (false, 3)]);
        assert!(calls.iter().all(|call| !call.guid));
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
        assert_eq!(*lock(&shell.calls), vec![added(1, window), removed(1, window), added(1, window)]);
        tray.hide();
        restart();
        assert_eq!(lock(&shell.calls).len(), 4);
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
        for call in lock(&shell.calls).iter() {
            if call.add {
                assert!(!showing);
                assert_eq!(call.id, last + 1);
                last = call.id;
            } else {
                assert!(showing);
                assert_eq!(call.id, last);
            }
            showing = call.add;
        }
        assert!(!showing);
        assert!(!lock(&tray.icon).showing);
        assert!(last >= 200);
    }

    thread_local! {
        static POPUPS: Cell<u32> = const { Cell::new(0) };
    }

    fn a_menu_that_is_clicked_again(_: isize, _: &[Entry]) -> u32 {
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
        assert_eq!(seat::enter(|ui| std::mem::take(&mut ui.slot::<Noted>().0)), vec![TrayEvent::Open, TrayEvent::Open]);
        assert_eq!(POPUPS.get(), 2);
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
