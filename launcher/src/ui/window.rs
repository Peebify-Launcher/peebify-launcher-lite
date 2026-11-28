// ------------ Windows ------------
// The windows the kit opens and closes, each window's own answers, scale, zoom and activation counters, and the
// hidden window that receives data from another process, with the call that sends it.

use std::cell::Cell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DestroyWindow, FindWindowW, GetClientRect, GetWindowThreadProcessId,
    IsIconic, RegisterClassExW, RegisterWindowMessageW, SendMessageTimeoutW, SetWindowLongPtrW, GWLP_USERDATA,
    GWL_STYLE, SMTO_NORMAL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_COPYDATA, WNDCLASSEXW, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_OVERLAPPED, WS_POPUP, WS_VISIBLE,
};

use crate::event::Cursor;
use crate::procedure::{procedure, Block, Received};
use crate::stage::Stage;
use crate::thread::{find_function, Message, Ui};
use crate::{Px, Rect};

pub(crate) const TRAY_CALLBACK: u32 = WM_APP + 3;

// Returns the message id Windows sends when the taskbar restarts, registering it once.
pub(crate) fn taskbar_created() -> u32 {
    static ID: AtomicU32 = AtomicU32::new(0);
    let known = ID.load(Ordering::Relaxed);
    if known != 0 {
        return known;
    }
    let registered = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    ID.store(registered, Ordering::Relaxed);
    registered
}

// Returns the text as a zero-terminated UTF-16 string for Windows calls.
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

// ------------ Answers ------------
// What a window answers by itself, read by its procedure from its block without asking the UI thread.
// Rectangles and the least size are scaled px of the client area, while the border is px at 96 DPI.

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Answers {
    pub keep_scaled_size: bool,
    pub hit_transparent: bool,
    pub no_activate: bool,
    pub caption: Vec<Rect>,
    pub holes: Vec<Rect>,
    pub border: i32,
    pub min: (i32, i32),
    pub frameless: bool,
    pub activates: bool,
    pub close_event: bool,
}

// ------------ Window Table ------------
// The windows the kit has open, kept in the state: making one, asking about one (a minimised window keeps the client
// size it last had), routing its recorded messages to its handler, and destroying it as an effect.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WindowId(u32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Activations {
    pub activate: u32,
    pub focus: u32,
    pub nc_activate: u32,
}

pub(crate) struct Spec<'a> {
    pub class: &'a str,
    pub title: &'a str,
    pub style: u32,
    pub ex_style: u32,
    pub rect: Px,
    pub answers: Answers,
}

struct Open {
    id: WindowId,
    hwnd: isize,
    block: *mut Block,
    on: fn(&mut Ui, WindowId, &Message),
    listening: bool,
}

#[derive(Default)]
struct Windows {
    last: u32,
    open: Vec<Open>,
}

// Returns the block an open window's procedure reads, or nothing for a closed window.
fn block(ui: &mut Ui, window: WindowId) -> Option<&Block> {
    let open = ui.slot::<Windows>().open.iter().find(|open| open.id == window)?;
    unsafe { open.block.as_ref() }
}

// Returns the Windows handle of an open window, or nothing once it is closed.
pub fn hwnd(ui: &mut Ui, window: WindowId) -> Option<isize> {
    ui.slot::<Windows>().open.iter().find(|open| open.id == window).map(|open| open.hwnd)
}

// Returns the window's display scale, or 1 for a closed window.
pub fn scale(ui: &mut Ui, window: WindowId) -> f32 {
    block(ui, window).map_or(1.0, Block::scale)
}

// Returns the window's interface zoom, or 1 for a closed window.
pub fn zoom(ui: &mut Ui, window: WindowId) -> f32 {
    block(ui, window).map_or(1.0, |block| block.zoom.get())
}

// Returns the client area in scaled px, keeping the last real size while the window is minimised.
pub fn client(ui: &mut Ui, window: WindowId) -> Rect {
    let (Some(hwnd), scale) = (hwnd(ui, window), scale(ui, window)) else {
        return Rect::default();
    };
    let mut area = RECT::default();
    if unsafe { GetClientRect(HWND(hwnd as _), &mut area) }.is_err() {
        return Rect::default();
    }
    let measured = (area.right - area.left, area.bottom - area.top);
    let iconic = unsafe { IsIconic(HWND(hwnd as _)) }.as_bool();
    let (w, h) = match block(ui, window) {
        Some(block) => kept_size(&block.client, measured, iconic),
        None => measured,
    };
    Rect { x: 0.0, y: 0.0, w: w as f32 / scale, h: h as f32 / scale }
}

// Returns the client size, giving the kept size for a minimised window that measures empty.
fn kept_size(kept: &Cell<(i32, i32)>, measured: (i32, i32), iconic: bool) -> (i32, i32) {
    let empty = measured.0 <= 0 || measured.1 <= 0;
    if iconic && empty && kept.get() != (0, 0) {
        return kept.get();
    }
    if !empty {
        kept.set(measured);
    }
    measured
}

// Returns how often the window was activated, focused and frame-activated, or zeros for a closed one.
pub fn activations(ui: &mut Ui, window: WindowId) -> Activations {
    let Some(block) = block(ui, window) else {
        return Activations::default();
    };
    Activations { activate: block.activate.get(), focus: block.focus.get(), nc_activate: block.nc_activate.get() }
}

// Opens a window from its spec with the handler for its messages, or returns nothing when it fails.
pub(crate) fn create(ui: &mut Ui, spec: &Spec, on: fn(&mut Ui, WindowId, &Message)) -> Option<WindowId> {
    open(ui, spec, on, None)
}

// Removes the window from the table and destroys it as an effect, ignoring one that is already closed.
pub(crate) fn destroy(ui: &mut Ui, window: WindowId) {
    let windows = ui.slot::<Windows>();
    let Some(at) = windows.open.iter().position(|open| open.id == window) else {
        return;
    };
    let open = windows.open.remove(at);
    let (hwnd, block) = (open.hwnd, open.block);
    ui.effect(
        move || unsafe {
            SetWindowLongPtrW(HWND(hwnd as _), GWLP_USERDATA, 0);
            let destroyed = DestroyWindow(HWND(hwnd as _));
            drop(Box::from_raw(block));
            destroyed
        },
        |_, destroyed| {
            if let Err(error) = destroyed {
                log::error!("A native window could not be destroyed: {error}");
            }
        },
    );
}

// Registers the class and makes the window with its block, adding it to the table under a new id.
fn open(ui: &mut Ui, spec: &Spec, on: fn(&mut Ui, WindowId, &Message), received: Option<Received>) -> Option<WindowId> {
    let instance = match unsafe { GetModuleHandleW(None) } {
        Ok(module) => HINSTANCE(module.0),
        Err(error) => {
            log::error!("The native window {} could not find its module: {error}", spec.class);
            return None;
        }
    };
    let (class, title) = (wide(spec.class), wide(spec.title));
    let registered = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(procedure),
        hInstance: instance,
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    unsafe { RegisterClassExW(&registered) };
    let listening = received.is_some();
    let block = Box::into_raw(Box::new(Block::new(spec.answers.clone(), received)));
    let made = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(spec.ex_style),
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WINDOW_STYLE(spec.style),
            spec.rect.x,
            spec.rect.y,
            spec.rect.w,
            spec.rect.h,
            None,
            None,
            Some(instance),
            Some(block as *const c_void),
        )
    };
    let hwnd = match made {
        Ok(hwnd) => hwnd,
        Err(error) => {
            drop(unsafe { Box::from_raw(block) });
            log::error!("The native window {} could not be made: {error}", spec.class);
            return None;
        }
    };
    if let Some(made) = unsafe { block.as_ref() } {
        made.dpi.set(scale_at(hwnd));
    }
    ui.on_message(route);
    ui.on_quit(close_all);
    let windows = ui.slot::<Windows>();
    windows.last = windows.last.wrapping_add(1);
    let id = WindowId(windows.last);
    windows.open.push(Open { id, hwnd: hwnd.0 as isize, block, on, listening });
    Some(id)
}

// Returns the display scale of the window's monitor, or 1 when this Windows cannot tell.
fn scale_at(hwnd: HWND) -> f32 {
    type GetDpiForWindow = unsafe extern "system" fn(HWND) -> u32;
    let Some(found) = find_function("user32.dll", "GetDpiForWindow") else {
        return 1.0;
    };
    match unsafe { std::mem::transmute::<usize, GetDpiForWindow>(found)(hwnd) } {
        0 => 1.0,
        dpi => dpi as f32 / 96.0,
    }
}

// Hands a recorded message to the handler of the window it belongs to.
fn route(ui: &mut Ui, message: &Message) {
    let windows = ui.slot::<Windows>();
    let Some(open) = windows.open.iter().find(|open| open.hwnd == message.hwnd) else {
        return;
    };
    let (id, on) = (open.id, open.on);
    on(ui, id, message);
}

// Destroys every open window when the UI quits, the windows that receive data last.
fn close_all(ui: &mut Ui) {
    let mut open: Vec<(bool, WindowId)> =
        ui.slot::<Windows>().open.iter().map(|open| (!open.listening, open.id)).collect();
    open.sort_by_key(|(later, _)| *later);
    for (_, id) in open {
        destroy(ui, id);
    }
}

// ------------ Zoom And What A Flush Leaves ------------
// The interface zoom on top of the display scale, whether the window is fully drawn for its scale, and its block.
// The block keeps what the procedure reads: caption strips, their holes, a field's character boxes and the pointer.

// Sets the window's interface zoom, 1 for a value that is not usable, and lays its scene out again.
pub fn set_zoom(ui: &mut Ui, window: WindowId, zoom: f32) {
    let zoom = if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 };
    if let Some(block) = block(ui, window) {
        block.zoom.set(zoom);
    }
    if let Some(scene) = Stage::of(ui).scene(window) {
        scene.relayout();
    }
}

// Tells whether every surface and picture of the window is already drawn for its scale.
pub fn sharp(ui: &mut Ui, window: WindowId) -> bool {
    let scale = scale(ui, window);
    let drawn = Stage::of(ui).scene(window).is_none_or(|scene| scene.drawn_at(scale));
    drawn && !crate::image::busy()
}

// Sets the caption strips the window drags by and asks for the turn-end hooks.
pub fn set_caption(ui: &mut Ui, window: WindowId, strips: Vec<Rect>) {
    if let Some(mut answers) = block(ui, window).and_then(|block| block.answers.try_borrow_mut().ok()) {
        answers.caption = strips;
    }
    ui.mark();
}

// Sets the pointer the window shows.
pub fn set_cursor(ui: &mut Ui, window: WindowId, cursor: Cursor) {
    if let Some(block) = block(ui, window) {
        block.cursor.set(cursor);
    }
}

// Sets the holes in the caption strips where clicks reach the views.
pub(crate) fn set_holes(ui: &mut Ui, window: WindowId, holes: Vec<Rect>) {
    if let Some(mut answers) = block(ui, window).and_then(|block| block.answers.try_borrow_mut().ok()) {
        answers.holes = holes;
    }
}

// Sets the character boxes of the focused field, which the procedure gives the input method.
pub(crate) fn set_char_boxes(ui: &mut Ui, window: WindowId, boxes: Vec<Rect>) {
    if let Some(mut kept) = block(ui, window).and_then(|block| block.char_boxes.try_borrow_mut().ok()) {
        *kept = boxes;
    }
}

// ------------ Data Between Processes ------------
// The hidden top-level window another process finds by its class and title, and the call that finds such a window
// and sends it bytes. Neither knows what the bytes mean.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
    Delivered,
    NotFound,
    TimedOut,
}

// Opens the hidden window another process finds by class and title, handing it every data message.
pub fn listen(ui: &mut Ui, class: &str, title: &str, received: impl Fn(usize, &[u8]) + 'static) -> bool {
    let spec = Spec {
        class,
        title,
        style: WS_OVERLAPPED.0,
        ex_style: (WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED | WS_EX_TOOLWINDOW).0,
        rect: Px::default(),
        answers: Answers::default(),
    };
    let Some(window) = open(ui, &spec, ignore, Some(Rc::new(received))) else {
        return false;
    };
    if let Some(hwnd) = hwnd(ui, window) {
        unsafe { SetWindowLongPtrW(HWND(hwnd as _), GWL_STYLE, (WS_VISIBLE | WS_POPUP).0 as isize) };
    }
    true
}

// Ignores every message, for a window that only receives data.
fn ignore(_: &mut Ui, _: WindowId, _: &Message) {}

// Finds another process's data window, trying a few times, and sends it bytes, telling how it went.
pub fn send_data(
    class: &str,
    title: &str,
    kind: usize,
    bytes: &[u8],
    tries: u32,
    every: Duration,
    wait: Duration,
) -> Sent {
    let (class, title) = (wide(class), wide(title));
    let mut found = None;
    for attempt in 0..tries {
        if attempt > 0 {
            std::thread::sleep(every);
        }
        if let Ok(hwnd) = unsafe { FindWindowW(PCWSTR(class.as_ptr()), PCWSTR(title.as_ptr())) } {
            found = Some(hwnd);
            break;
        }
    }
    let Some(hwnd) = found else {
        return Sent::NotFound;
    };
    let mut process = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut process)) };
    if process != 0 {
        let _ = unsafe { AllowSetForegroundWindow(process) };
    }
    let data = COPYDATASTRUCT { dwData: kind, cbData: bytes.len() as u32, lpData: bytes.as_ptr() as *mut c_void };
    let wait = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX);
    let handled = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&data as *const COPYDATASTRUCT as isize),
            SMTO_NORMAL,
            wait,
            None,
        )
    };
    if handled.0 != 0 {
        Sent::Delivered
    } else {
        Sent::TimedOut
    }
}

// ------------ Tests ------------
// Real hidden windows on a real UI thread, named from this process's id and a tag so runs never collide.
// They cover answers, zoom, flushes, nested messages, closing, counters, data between processes and minimised size.

#[cfg(test)]
mod tests;
