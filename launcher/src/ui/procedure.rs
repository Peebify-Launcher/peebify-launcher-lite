// ------------ Window Procedure ------------
// The procedure every kit window shares: each message gets an answer from its block, a record or the default.
// A finger's pointer messages are kept from the default, so Windows makes no mouse of them.

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::OnceLock;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, GetMonitorInfoW, MonitorFromRect, MonitorFromWindow, ScreenToClient, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::Ime::{
    ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext, GCS_COMPATTR, GCS_COMPSTR, GCS_CURSORPOS, GCS_RESULTSTR,
    HIMC, IMECHARPOSITION, IME_COMPOSITION_STRING, IMR_QUERYCHARPOSITION, ISC_SHOWUICOMPOSITIONWINDOW,
};
use windows::Win32::UI::Input::Pointer::GetPointerType;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateCursor, DefWindowProcW, GetClientRect, GetWindowLongPtrW, IsZoomed, LoadCursorW, SetCursor, SetWindowLongPtrW,
    SetWindowPos, CREATESTRUCTW, GWLP_USERDATA, HCURSOR, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT,
    HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT, HTTRANSPARENT, IDC_ARROW, IDC_CROSS, IDC_HAND, IDC_IBEAM, IDC_NO,
    IDC_SIZEALL, IDC_WAIT, MA_NOACTIVATE, MINMAXINFO, NCCALCSIZE_PARAMS, PA_NOACTIVATE, POINTER_INPUT_TYPE, PT_TOUCH,
    SWP_NOACTIVATE, SWP_NOZORDER, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_COPYDATA, WM_DPICHANGED,
    WM_ENDSESSION, WM_ENTERSIZEMOVE, WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_GETDPISCALEDSIZE, WM_GETMINMAXINFO, WM_IME_CHAR,
    WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_NOTIFY, WM_IME_REQUEST, WM_IME_SETCONTEXT,
    WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_MOVE, WM_NCACTIVATE, WM_NCCALCSIZE, WM_NCCREATE, WM_NCHITTEST, WM_POINTERACTIVATE, WM_POINTERCAPTURECHANGED,
    WM_POINTERDOWN, WM_POINTERUP, WM_POINTERUPDATE, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR,
    WM_SETFOCUS, WM_SIZE, WM_SYSCHAR, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::Rect;
use crate::event::Cursor;
use crate::thread::{record, Message, Payload};
use crate::window::{taskbar_created, Answers, TRAY_CALLBACK};

const REGISTERED_FROM: u32 = 0xC000;

pub(crate) type Received = Rc<dyn Fn(usize, &[u8])>;

static SESSION_END: OnceLock<fn()> = OnceLock::new();

// Sets the hook run when Windows ends the session, keeping the first one set.
pub fn on_session_end(hook: fn()) {
    let _ = SESSION_END.set(hook);
}

// ------------ Window Blocks ------------
// What a window's procedure reaches through the window itself: its answers, scale, zoom, character boxes and cursor.
// So it can answer while a turn runs and never needs the state.

pub(crate) struct Block {
    pub answers: RefCell<Answers>,
    pub dpi: Cell<f32>,
    pub zoom: Cell<f32>,
    pub char_boxes: RefCell<Vec<Rect>>,
    pub cursor: Cell<Cursor>,
    pub activate: Cell<u32>,
    pub focus: Cell<u32>,
    pub nc_activate: Cell<u32>,
    pub client: Cell<(i32, i32)>,
    received: Option<Received>,
}

enum Reply {
    Now(isize),
    Record,
    RecordThenDefault,
    Data(Received),
    Hit,
    Calc,
    Limits,
    CharPosition,
    Pointer,
    Finger,
    Context,
    Rescale,
    SessionEnd,
    Default,
}

impl Block {
    // Makes a window's block with its answers and, on a listening window, who receives its data.
    pub(crate) fn new(answers: Answers, received: Option<Received>) -> Self {
        Self {
            answers: RefCell::new(answers),
            dpi: Cell::new(1.0),
            zoom: Cell::new(1.0),
            char_boxes: RefCell::new(Vec::new()),
            cursor: Cell::new(Cursor::Default),
            activate: Cell::new(0),
            focus: Cell::new(0),
            nc_activate: Cell::new(0),
            client: Cell::new((0, 0)),
            received,
        }
    }

    // Returns the window's display scale times its zoom.
    pub(crate) fn scale(&self) -> f32 {
        self.dpi.get() * self.zoom.get()
    }

    // Decides what a message gets, falling back to the default when the answers are busy.
    fn reply(&self, id: u32, wparam: usize, lparam: isize) -> Reply {
        let Ok(answers) = self.answers.try_borrow() else {
            return Reply::Default;
        };
        match id {
            WM_GETDPISCALEDSIZE if answers.keep_scaled_size => Reply::Now(1),
            WM_NCHITTEST if answers.hit_transparent => Reply::Now(HTTRANSPARENT as isize),
            WM_NCHITTEST if answers.frameless => Reply::Hit,
            WM_NCCALCSIZE if answers.frameless => Reply::Calc,
            WM_GETMINMAXINFO if answers.frameless => Reply::Limits,
            WM_MOUSEACTIVATE if answers.no_activate => Reply::Now(MA_NOACTIVATE as isize),
            WM_POINTERACTIVATE if answers.no_activate => Reply::Now(PA_NOACTIVATE as isize),
            WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP => Reply::Finger,
            WM_POINTERCAPTURECHANGED => Reply::RecordThenDefault,
            WM_ERASEBKGND => Reply::Now(1),
            WM_IME_REQUEST if wparam == IMR_QUERYCHARPOSITION as usize => Reply::CharPosition,
            WM_IME_CHAR => Reply::Now(0),
            WM_SETCURSOR if (lparam & 0xFFFF) as u32 == HTCLIENT => Reply::Pointer,
            WM_CLOSE if answers.close_event => Reply::Record,
            WM_CLOSE => Reply::Now(0),
            WM_ACTIVATE if answers.activates => count(&self.activate, Reply::RecordThenDefault),
            WM_ACTIVATE => count(&self.activate, Reply::Default),
            WM_SETFOCUS => count(&self.focus, Reply::Record),
            WM_NCACTIVATE => count(&self.nc_activate, Reply::Default),
            WM_COPYDATA => match &self.received {
                Some(received) => Reply::Data(received.clone()),
                None => Reply::Default,
            },
            WM_SYSKEYDOWN | WM_SYSKEYUP | WM_SYSCHAR | WM_IME_NOTIFY => Reply::RecordThenDefault,
            WM_IME_SETCONTEXT => Reply::Context,
            WM_DPICHANGED => Reply::Rescale,
            WM_ENDSESSION if wparam != 0 => Reply::SessionEnd,
            WM_MOUSEMOVE
            | WM_MOUSELEAVE
            | WM_LBUTTONDOWN
            | WM_LBUTTONUP
            | WM_LBUTTONDBLCLK
            | WM_RBUTTONDOWN
            | WM_RBUTTONUP
            | WM_RBUTTONDBLCLK
            | WM_MBUTTONDOWN
            | WM_MBUTTONUP
            | WM_MBUTTONDBLCLK
            | WM_MOUSEWHEEL
            | WM_MOUSEHWHEEL
            | WM_CAPTURECHANGED
            | WM_KEYDOWN
            | WM_KEYUP
            | WM_CHAR
            | WM_KILLFOCUS
            | WM_ENTERSIZEMOVE
            | WM_EXITSIZEMOVE
            | WM_IME_STARTCOMPOSITION
            | WM_IME_COMPOSITION
            | WM_IME_ENDCOMPOSITION
            | WM_SIZE
            | WM_MOVE
            | TRAY_CALLBACK => Reply::Record,
            _ if id >= REGISTERED_FROM && id == taskbar_created() => Reply::Record,
            _ => Reply::Default,
        }
    }

    // Returns a border width in physical px at the window's display scale.
    fn frame(&self, border: i32) -> i32 {
        (border as f32 * self.dpi.get()).round() as i32
    }

    // Returns what a client point is for Windows: a resize border, the caption, or the client.
    fn hit(&self, x: i32, y: i32, size: (i32, i32), maximized: bool) -> u32 {
        let Ok(answers) = self.answers.try_borrow() else {
            return HTCLIENT;
        };
        let edge = self.frame(answers.border);
        if !maximized && edge > 0 {
            let (left, right) = (x < edge, x >= size.0 - edge);
            let (top, bottom) = (y < edge, y >= size.1 - edge);
            let side = match (top, bottom, left, right) {
                (true, _, true, _) => Some(HTTOPLEFT),
                (true, _, _, true) => Some(HTTOPRIGHT),
                (_, true, true, _) => Some(HTBOTTOMLEFT),
                (_, true, _, true) => Some(HTBOTTOMRIGHT),
                (true, ..) => Some(HTTOP),
                (_, true, ..) => Some(HTBOTTOM),
                (_, _, true, _) => Some(HTLEFT),
                (_, _, _, true) => Some(HTRIGHT),
                _ => None,
            };
            if let Some(side) = side {
                return side;
            }
        }
        let scale = self.scale().max(f32::MIN_POSITIVE);
        let (cx, cy) = (x as f32 / scale, y as f32 / scale);
        let inside = |rect: &&Rect| cx >= rect.x && cx < rect.x + rect.w && cy >= rect.y && cy < rect.y + rect.h;
        let caption = answers.caption.iter().any(|rect| inside(&rect));
        if caption && !answers.holes.iter().any(|rect| inside(&rect)) {
            HTCAPTION
        } else {
            HTCLIENT
        }
    }

    // Returns the smallest window size and the maximized position and size, grown by the frame.
    fn limits(&self, work: RECT, monitor: RECT) -> (POINT, POINT, POINT) {
        let Ok(answers) = self.answers.try_borrow() else {
            return (POINT::default(), POINT::default(), POINT::default());
        };
        let scale = self.scale();
        let least = POINT {
            x: (answers.min.0 as f32 * scale).round() as i32,
            y: (answers.min.1 as f32 * scale).round() as i32,
        };
        let edge = self.frame(answers.border);
        let at = POINT { x: work.left - monitor.left - edge, y: work.top - monitor.top - edge };
        let size = POINT { x: work.right - work.left + 2 * edge, y: work.bottom - work.top + 2 * edge };
        (least, at, size)
    }

    // Returns where a character sits for the input method, its line height and the text's whole box.
    fn char_spot(&self, index: usize) -> Option<(POINT, u32, RECT)> {
        let boxes = self.char_boxes.try_borrow().ok()?;
        let scale = self.scale();
        let last = boxes.last()?;
        let spot = match boxes.get(index) {
            Some(found) => *found,
            None => Rect { x: last.x + last.w, w: 0.0, ..*last },
        };
        let px = |value: f32| (value * scale).round() as i32;
        let left = boxes.iter().map(|found| found.x).fold(f32::INFINITY, f32::min);
        let top = boxes.iter().map(|found| found.y).fold(f32::INFINITY, f32::min);
        let right = boxes.iter().map(|found| found.x + found.w).fold(f32::NEG_INFINITY, f32::max);
        let bottom = boxes.iter().map(|found| found.y + found.h).fold(f32::NEG_INFINITY, f32::max);
        let document = RECT { left: px(left), top: px(top), right: px(right), bottom: px(bottom) };
        Some((POINT { x: px(spot.x), y: px(spot.y) }, px(spot.h).max(0) as u32, document))
    }
}

// Counts one more of a message and passes its reply through.
fn count(counter: &Cell<u32>, reply: Reply) -> Reply {
    counter.set(counter.get().wrapping_add(1));
    reply
}

// Returns the display scale a DPI message carries.
pub(crate) fn scale_of(wparam: usize) -> f32 {
    (wparam & 0xFFFF) as f32 / 96.0
}

// Clears the flag that would show the input method's own composition window.
fn without_composition_window(lparam: isize) -> isize {
    ((lparam as u32) & !ISC_SHOWUICOMPOSITIONWINDOW) as i32 as isize
}

// Shrinks a rectangle by the same amount on every side.
fn inset(rect: RECT, by: i32) -> RECT {
    RECT { left: rect.left + by, top: rect.top + by, right: rect.right - by, bottom: rect.bottom - by }
}

// Returns the signed low word of a message parameter.
fn low(value: isize) -> i32 {
    i32::from(value as u16 as i16)
}

// Returns the signed high word of a message parameter.
fn high(value: isize) -> i32 {
    i32::from((value >> 16) as u16 as i16)
}

// ------------ Pointers ------------
// The stock cursor each kit cursor stands for, plus a drawn 32 px zoom-in magnifier Windows has no stock cursor for.
// A magnifier that could not be made falls back to the hand.

const ZOOM_SIDE: i32 = 32;
const LENS: (f32, f32) = (12.0, 12.0);

// Returns the stock cursor a kit cursor stands for, the hand for the zoom-in magnifier.
fn cursor_of(cursor: Cursor) -> windows::core::PCWSTR {
    match cursor {
        Cursor::Default => IDC_ARROW,
        Cursor::Pointer | Cursor::Grab | Cursor::ZoomIn => IDC_HAND,
        Cursor::Text => IDC_IBEAM,
        Cursor::Crosshair => IDC_CROSS,
        Cursor::NotAllowed => IDC_NO,
        Cursor::Grabbing => IDC_SIZEALL,
        Cursor::Wait => IDC_WAIT,
    }
}

// Tells whether a magnifier pixel is white, black, or left clear when nothing is drawn there.
fn zoom_ink(x: i32, y: i32) -> Option<bool> {
    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
    let (dx, dy) = (px - LENS.0, py - LENS.1);
    let lens = (dx * dx + dy * dy).sqrt();
    let along = ((px - 18.5 + py - 18.5) / 2.0).clamp(0.0, 8.5);
    let (hx, hy) = (px - 18.5 - along, py - 18.5 - along);
    let handle = (hx * hx + hy * hy).sqrt();
    let plus = lens < 7.5 && ((dx.abs() < 1.0 && dy.abs() < 4.5) || (dy.abs() < 1.0 && dx.abs() < 4.5));
    if plus || (7.5..10.0).contains(&lens) || (handle < 2.0 && lens >= 9.0) {
        Some(false)
    } else if lens < 11.0 || handle < 3.0 {
        Some(true)
    } else {
        None
    }
}

// Draws the magnifier into the two masks a monochrome cursor is made from.
fn zoom_planes() -> (Vec<u8>, Vec<u8>) {
    let bytes = (ZOOM_SIDE * ZOOM_SIDE / 8) as usize;
    let (mut and, mut xor) = (vec![0u8; bytes], vec![0u8; bytes]);
    for y in 0..ZOOM_SIDE {
        for x in 0..ZOOM_SIDE {
            let (at, bit) = (((y * ZOOM_SIDE + x) / 8) as usize, 0x80u8 >> (x % 8));
            match zoom_ink(x, y) {
                None => and[at] |= bit,
                Some(true) => xor[at] |= bit,
                Some(false) => {}
            }
        }
    }
    (and, xor)
}

// Returns the zoom-in magnifier cursor, made once and kept, or nothing when it could not be made.
fn zoom_in() -> Option<HCURSOR> {
    static MADE: OnceLock<isize> = OnceLock::new();
    let made = *MADE.get_or_init(|| {
        let (and, xor) = zoom_planes();
        let (hot_x, hot_y) = (LENS.0 as i32, LENS.1 as i32);
        let made =
            unsafe { CreateCursor(None, hot_x, hot_y, ZOOM_SIDE, ZOOM_SIDE, and.as_ptr().cast(), xor.as_ptr().cast()) };
        made.map_or(0, |cursor| cursor.0 as isize)
    });
    (made != 0).then_some(HCURSOR(made as *mut c_void))
}

// Returns the cursor to show for a kit cursor, falling back to the hand when the magnifier is missing.
fn shape_of(cursor: Cursor) -> Option<HCURSOR> {
    let made = if cursor == Cursor::ZoomIn { zoom_in() } else { None };
    made.or_else(|| unsafe { LoadCursorW(None, cursor_of(cursor)) }.ok())
}

// ------------ The Procedure ------------
// Each reply acted on: the answers that need Windows (the hit-test, the client area, the size limits, the character
// position, the pointer) and the copies made before a message is recorded.

// Handles every message of a kit window from its block, recording what the UI thread handles later.
pub(crate) unsafe extern "system" fn procedure(hwnd: HWND, id: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if id == WM_NCCREATE {
        if let Some(created) = unsafe { (lparam.0 as *const CREATESTRUCTW).as_ref() } {
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, created.lpCreateParams as isize) };
        }
    }
    let block = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const Block;
    let Some(block) = (unsafe { block.as_ref() }) else {
        return unsafe { DefWindowProcW(hwnd, id, wparam, lparam) };
    };
    let message = |payload| Message { hwnd: hwnd.0 as isize, id, wparam: wparam.0, lparam: lparam.0, payload };
    match block.reply(id, wparam.0, lparam.0) {
        Reply::Now(value) => LRESULT(value),
        Reply::Record => {
            let payload = if id == WM_IME_COMPOSITION { composed(hwnd) } else { None };
            record(message(payload));
            LRESULT(0)
        }
        Reply::RecordThenDefault => {
            record(message(None));
            unsafe { DefWindowProcW(hwnd, id, wparam, lparam) }
        }
        Reply::Data(received) => {
            receive(received.as_ref(), lparam.0);
            LRESULT(1)
        }
        Reply::Hit => LRESULT(hit_at(block, hwnd, lparam.0) as isize),
        Reply::Calc => {
            calc(block, hwnd, wparam.0, lparam.0);
            LRESULT(0)
        }
        Reply::Limits => {
            limit(block, hwnd, lparam.0);
            LRESULT(0)
        }
        Reply::CharPosition => LRESULT(isize::from(char_position(block, hwnd, lparam.0))),
        Reply::Pointer => {
            if let Some(shape) = shape_of(block.cursor.get()) {
                unsafe { SetCursor(Some(shape)) };
            }
            LRESULT(1)
        }
        Reply::Finger if finger(wparam.0) => {
            record(message(None));
            LRESULT(0)
        }
        Reply::Finger => unsafe { DefWindowProcW(hwnd, id, wparam, lparam) },
        Reply::Context => unsafe { DefWindowProcW(hwnd, id, wparam, LPARAM(without_composition_window(lparam.0))) },
        Reply::Rescale => {
            let suggested = unsafe { (lparam.0 as *const RECT).as_ref() }.copied();
            if scale_of(wparam.0) > 0.0 {
                block.dpi.set(scale_of(wparam.0));
            }
            if let Some(rect) = suggested {
                let (wide, tall) = (rect.right - rect.left, rect.bottom - rect.top);
                let flags = SWP_NOZORDER | SWP_NOACTIVATE;
                if let Err(error) = unsafe { SetWindowPos(hwnd, None, rect.left, rect.top, wide, tall, flags) } {
                    log::warn!("A native window could not take its new display scale's size: {error}");
                }
            }
            record(message(suggested.map(Payload::Rect)));
            LRESULT(0)
        }
        Reply::SessionEnd => {
            if let Some(hook) = SESSION_END.get() {
                hook();
            }
            LRESULT(0)
        }
        Reply::Default => unsafe { DefWindowProcW(hwnd, id, wparam, lparam) },
    }
}

// Tells whether a pointer message comes from a finger rather than a pen or touchpad.
fn finger(wparam: usize) -> bool {
    let mut kind = POINTER_INPUT_TYPE::default();
    unsafe { GetPointerType((wparam & 0xFFFF) as u32, &mut kind) }.is_ok() && kind == PT_TOUCH
}

// Hands the data another process sent to the window's receiver.
fn receive(received: &dyn Fn(usize, &[u8]), lparam: isize) {
    let Some(data) = (unsafe { (lparam as *const COPYDATASTRUCT).as_ref() }) else {
        return;
    };
    let bytes: &[u8] = if data.lpData.is_null() || data.cbData == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize) }
    };
    received(data.dwData, bytes);
}

// Returns the window's client size, or zero when it cannot be read.
fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut area = RECT::default();
    match unsafe { GetClientRect(hwnd, &mut area) } {
        Ok(()) => (area.right - area.left, area.bottom - area.top),
        Err(_) => (0, 0),
    }
}

// Answers a hit-test from a screen point, treating a maximized window as having no resize border.
fn hit_at(block: &Block, hwnd: HWND, lparam: isize) -> u32 {
    let mut point = POINT { x: low(lparam), y: high(lparam) };
    if !unsafe { ScreenToClient(hwnd, &mut point) }.as_bool() {
        return HTCLIENT;
    }
    let maximized = unsafe { IsZoomed(hwnd) }.as_bool();
    block.hit(point.x, point.y, client_size(hwnd), maximized)
}

// Fits a maximized frameless window's client area to the monitor's work area.
fn calc(block: &Block, hwnd: HWND, wparam: usize, lparam: isize) {
    if wparam == 0 || !unsafe { IsZoomed(hwnd) }.as_bool() {
        return;
    }
    let border = block.answers.try_borrow().map_or(0, |answers| answers.border);
    if let Some(sizes) = unsafe { (lparam as *mut NCCALCSIZE_PARAMS).as_mut() } {
        let window = sizes.rgrc[0];
        let monitor = unsafe { MonitorFromRect(&window, MONITOR_DEFAULTTONEAREST) };
        let mut found = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let work = unsafe { GetMonitorInfoW(monitor, &mut found) }.as_bool().then_some(found.rcWork);
        sizes.rgrc[0] = maximized_client(window, block.frame(border), work);
    }
}

// Returns the work area clipped to the window, or the window less its frame when there is no work area.
fn maximized_client(window: RECT, edge: i32, work: Option<RECT>) -> RECT {
    let within = |work: RECT| RECT {
        left: window.left.max(work.left),
        top: window.top.max(work.top),
        right: window.right.min(work.right),
        bottom: window.bottom.min(work.bottom),
    };
    work.map(within)
        .filter(|rect| rect.right > rect.left && rect.bottom > rect.top)
        .unwrap_or_else(|| inset(window, edge))
}

// Fills in the window's size limits and its maximized place on its monitor.
fn limit(block: &Block, hwnd: HWND, lparam: isize) {
    let Some(info) = (unsafe { (lparam as *mut MINMAXINFO).as_mut() }) else {
        return;
    };
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut found = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let known = unsafe { GetMonitorInfoW(monitor, &mut found) }.as_bool();
    let (least, at, size) = block.limits(found.rcWork, found.rcMonitor);
    info.ptMinTrackSize = least;
    if known {
        (info.ptMaxPosition, info.ptMaxSize) = (at, size);
    }
}

// Tells the input method where a character is on screen, and whether it could.
fn char_position(block: &Block, hwnd: HWND, lparam: isize) -> bool {
    let Some(asked) = (unsafe { (lparam as *mut IMECHARPOSITION).as_mut() }) else {
        return false;
    };
    let Some((mut at, height, document)) = block.char_spot(asked.dwCharPos as usize) else {
        return false;
    };
    let mut corner = POINT { x: document.left, y: document.top };
    unsafe {
        let _ = ClientToScreen(hwnd, &mut at);
        let _ = ClientToScreen(hwnd, &mut corner);
    }
    asked.pt = at;
    asked.cLineHeight = height;
    asked.rcDocument = RECT {
        left: corner.x,
        top: corner.y,
        right: corner.x + document.right - document.left,
        bottom: corner.y + document.bottom - document.top,
    };
    true
}

// ------------ Copies ------------
// The input method's strings, read from the window's context while the composition message lives, so the turn that
// handles it later reads what the message meant.

// Copies the input method's composition, result, attributes and cursor while the message lives.
fn composed(hwnd: HWND) -> Option<Payload> {
    let context = unsafe { ImmGetContext(hwnd) };
    if context.is_invalid() {
        return None;
    }
    let read = |index| units(context, index);
    let composition = String::from_utf16_lossy(&read(GCS_COMPSTR));
    let result = String::from_utf16_lossy(&read(GCS_RESULTSTR));
    let attrs = bytes(context, GCS_COMPATTR);
    let cursor = unsafe { ImmGetCompositionStringW(context, GCS_CURSORPOS, None, 0) } & 0xFFFF;
    let _ = unsafe { ImmReleaseContext(hwnd, context) };
    Some(Payload::Ime { composition, result, attrs, cursor })
}

// Reads one of the input method's composition strings as raw bytes, empty when there is none.
fn bytes(context: HIMC, index: IME_COMPOSITION_STRING) -> Vec<u8> {
    let length = unsafe { ImmGetCompositionStringW(context, index, None, 0) };
    if length <= 0 {
        return Vec::new();
    }
    let mut found = vec![0u8; length as usize];
    let into = Some(found.as_mut_ptr() as *mut c_void);
    let got = unsafe { ImmGetCompositionStringW(context, index, into, length as u32) };
    found.truncate(got.max(0) as usize);
    found
}

// Reads one of the input method's composition strings as UTF-16 units.
fn units(context: HIMC, index: IME_COMPOSITION_STRING) -> Vec<u16> {
    bytes(context, index).chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect()
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Window Procedure Tests ------------
    // The procedure's answers from a block alone: the message table, the hit-test over caption strips, holes and
    // borders, the size limits, the character position and the parameters it changes.

    fn block(answers: Answers) -> Block {
        Block::new(answers, None)
    }

    fn main_window() -> Answers {
        Answers {
            caption: vec![Rect { x: 0.0, y: 0.0, w: 800.0, h: 40.0 }],
            holes: vec![Rect { x: 700.0, y: 0.0, w: 100.0, h: 40.0 }],
            border: 8,
            min: (900, 600),
            frameless: true,
            activates: true,
            close_event: true,
            ..Answers::default()
        }
    }

    fn named(reply: Reply) -> &'static str {
        match reply {
            Reply::Now(_) => "now",
            Reply::Record => "record",
            Reply::RecordThenDefault => "record then default",
            Reply::Data(_) => "data",
            Reply::Hit => "hit",
            Reply::Calc => "calc",
            Reply::Limits => "limits",
            Reply::CharPosition => "char position",
            Reply::Pointer => "pointer",
            Reply::Finger => "finger",
            Reply::Context => "context",
            Reply::Rescale => "rescale",
            Reply::SessionEnd => "session end",
            Reply::Default => "default",
        }
    }

    #[test]
    fn a_window_that_keeps_its_scaled_size_answers_with_the_size_it_was_asked() {
        let keeps = block(Answers { keep_scaled_size: true, ..Default::default() });
        assert!(matches!(keeps.reply(WM_GETDPISCALEDSIZE, 144, 0), Reply::Now(1)));
        assert!(matches!(block(Answers::default()).reply(WM_GETDPISCALEDSIZE, 144, 0), Reply::Default));
    }

    #[test]
    fn a_click_through_window_answers_transparent_to_hit_tests() {
        let through = block(Answers { hit_transparent: true, no_activate: true, ..Default::default() });
        assert!(matches!(through.reply(WM_NCHITTEST, 0, 0), Reply::Now(-1)));
        assert!(matches!(through.reply(WM_MOUSEACTIVATE, 0, 0), Reply::Now(3)));
        assert!(matches!(through.reply(WM_POINTERACTIVATE, 0, 0), Reply::Now(3)));
        assert!(matches!(through.reply(WM_CLOSE, 0, 0), Reply::Now(0)));
        assert!(matches!(through.reply(WM_ERASEBKGND, 0, 0), Reply::Now(1)));
        let solid = block(Answers::default());
        assert!(matches!(solid.reply(WM_NCHITTEST, 0, 0), Reply::Default));
        assert!(matches!(solid.reply(WM_NCCALCSIZE, 1, 0), Reply::Default));
        assert!(matches!(solid.reply(WM_MOUSEACTIVATE, 0, 0), Reply::Default));
        assert!(matches!(solid.reply(WM_COPYDATA, 0, 0), Reply::Default));
        assert!(matches!(solid.reply(TRAY_CALLBACK, 0, 0), Reply::Record));
        assert!(matches!(solid.reply(taskbar_created(), 0, 0), Reply::Record));
    }

    #[test]
    fn every_message_gets_the_disposition_of_the_table() {
        let main = block(main_window());
        let table = [
            (WM_NCHITTEST, 0, 0, "hit"),
            (WM_NCCALCSIZE, 1, 0, "calc"),
            (WM_GETMINMAXINFO, 0, 0, "limits"),
            (WM_IME_REQUEST, IMR_QUERYCHARPOSITION as usize, 0, "char position"),
            (WM_IME_REQUEST, 1, 0, "default"),
            (WM_IME_CHAR, 0x3042, 0, "now"),
            (WM_SETCURSOR, 0, HTCLIENT as isize, "pointer"),
            (WM_SETCURSOR, 0, HTCAPTION as isize, "default"),
            (WM_SETCURSOR, 0, HTLEFT as isize | (0x0200 << 16), "default"),
            (WM_MOUSEMOVE, 0, 0, "record"),
            (WM_LBUTTONDBLCLK, 0, 0, "record"),
            (WM_MOUSEHWHEEL, 0, 0, "record"),
            (WM_POINTERDOWN, 1, 0, "finger"),
            (WM_POINTERUP, 1, 0, "finger"),
            (WM_POINTERCAPTURECHANGED, 1, 0, "record then default"),
            (WM_KEYDOWN, 0, 0, "record"),
            (WM_KILLFOCUS, 0, 0, "record"),
            (WM_SETFOCUS, 0, 0, "record"),
            (WM_EXITSIZEMOVE, 0, 0, "record"),
            (WM_IME_COMPOSITION, 0, 0, "record"),
            (WM_MOVE, 0, 0, "record"),
            (WM_CLOSE, 0, 0, "record"),
            (WM_SYSKEYDOWN, 0, 0, "record then default"),
            (WM_SYSCHAR, 0, 0, "record then default"),
            (WM_ACTIVATE, 1, 0, "record then default"),
            (WM_IME_NOTIFY, 0, 0, "record then default"),
            (WM_IME_SETCONTEXT, 1, 0, "context"),
            (WM_DPICHANGED, 0x0090_0090, 0, "rescale"),
            (WM_ENDSESSION, 1, 0, "session end"),
            (WM_ENDSESSION, 0, 0, "default"),
            (0x003D, 0, 0, "default"),
        ];
        for (id, wparam, lparam, expected) in table {
            assert_eq!(named(main.reply(id, wparam, lparam)), expected, "message {id:#x}");
        }
        assert_eq!((main.activate.get(), main.focus.get()), (1, 1));
        let overlay = block(Answers { no_activate: true, ..Answers::default() });
        assert_eq!(named(overlay.reply(WM_ACTIVATE, 1, 0)), "default");
        assert_eq!(named(overlay.reply(WM_NCACTIVATE, 1, 0)), "default");
        assert_eq!((overlay.activate.get(), overlay.nc_activate.get()), (1, 1));
        let held = main.answers.borrow_mut();
        assert_eq!(named(main.reply(WM_NCHITTEST, 0, 0)), "default");
        drop(held);
    }

    #[test]
    fn the_caption_answers_caption_except_over_its_holes_and_the_borders_resize() {
        let main = block(main_window());
        main.dpi.set(1.5);
        let size = (1500, 1000);
        assert_eq!(main.hit(300, 30, size, false), HTCAPTION);
        assert_eq!(main.hit(1100, 30, size, false), HTCLIENT);
        assert_eq!(main.hit(300, 70, size, false), HTCLIENT);
        assert_eq!(main.hit(5, 5, size, false), HTTOPLEFT);
        assert_eq!(main.hit(1495, 5, size, false), HTTOPRIGHT);
        assert_eq!(main.hit(5, 995, size, false), HTBOTTOMLEFT);
        assert_eq!(main.hit(1495, 995, size, false), HTBOTTOMRIGHT);
        assert_eq!(main.hit(600, 5, size, false), HTTOP);
        assert_eq!(main.hit(600, 990, size, false), HTBOTTOM);
        assert_eq!(main.hit(11, 500, size, false), HTLEFT);
        assert_eq!(main.hit(12, 500, size, false), HTCLIENT);
        assert_eq!(main.hit(1488, 500, size, false), HTRIGHT);
        assert_eq!(main.hit(5, 5, size, true), HTCAPTION);
        main.zoom.set(2.0);
        assert_eq!(main.scale(), 3.0);
        assert_eq!(main.hit(1100, 30, size, false), HTCAPTION);
        assert_eq!(main.hit(2200, 30, (2500, 1000), false), HTCLIENT);
        main.answers.borrow_mut().holes.clear();
        assert_eq!(main.hit(2200, 30, (2500, 1000), false), HTCAPTION);
    }

    #[test]
    fn the_limits_are_the_minimum_times_the_zoom_and_the_work_area_grown_by_the_frame() {
        let main = block(main_window());
        main.dpi.set(1.25);
        main.zoom.set(1.2);
        let monitor = RECT { left: 1920, top: 0, right: 3840, bottom: 1080 };
        let work = RECT { left: 1920, top: 0, right: 3840, bottom: 1032 };
        let (least, at, size) = main.limits(work, monitor);
        assert_eq!((least.x, least.y), (1350, 900));
        assert_eq!((at.x, at.y), (-10, -10));
        assert_eq!((size.x, size.y), (1940, 1052));
        assert_eq!(inset(RECT { left: -10, top: -10, right: 1930, bottom: 1042 }, 10), work_at_origin());
    }

    fn work_at_origin() -> RECT {
        RECT { left: 0, top: 0, right: 1920, bottom: 1032 }
    }

    #[test]
    fn a_maximized_client_is_the_work_area_whatever_frame_windows_gave_it() {
        let work = RECT { left: 0, top: 0, right: 3840, bottom: 2088 };
        let window = RECT { left: -11, top: -11, right: 3853, bottom: 2101 };
        assert_eq!(maximized_client(window, 12, Some(work)), work);
        let unknown = maximized_client(window, 12, None);
        assert_eq!(unknown, RECT { left: 1, top: 1, right: 3841, bottom: 2089 });
        let elsewhere = RECT { left: 5000, top: 0, right: 6000, bottom: 1000 };
        assert_eq!(maximized_client(window, 12, Some(elsewhere)), unknown);
    }

    #[test]
    fn the_input_method_is_told_where_a_character_is_from_the_last_flush() {
        let field = block(Answers::default());
        assert!(field.char_spot(0).is_none());
        field.dpi.set(1.5);
        *field.char_boxes.borrow_mut() =
            vec![Rect { x: 20.0, y: 10.0, w: 8.0, h: 18.0 }, Rect { x: 28.0, y: 10.0, w: 10.0, h: 18.0 }];
        let (at, height, document) = field.char_spot(1).unwrap();
        assert_eq!((at.x, at.y, height), (42, 15, 27));
        assert_eq!((document.left, document.top, document.right, document.bottom), (30, 15, 57, 42));
        let (after, ..) = field.char_spot(5).unwrap();
        assert_eq!((after.x, after.y), (57, 15));
    }

    #[test]
    fn the_input_methods_own_composition_window_is_turned_off_and_nothing_else() {
        assert_eq!(without_composition_window(0xC000_000F_u32 as i32 as isize), 0x4000_000F);
        assert_eq!(without_composition_window(0x0000_000F), 0x0000_000F);
        assert_eq!(scale_of((144 << 16) | 144), 1.5);
        assert_eq!(scale_of((96 << 16) | 120), 1.25);
        assert_eq!(scale_of(96), 1.0);
        let left = -30isize as u16 as isize | (12 << 16);
        assert_eq!((low(left), high(left)), (-30, 12));
        assert_eq!(cursor_of(Cursor::Text), IDC_IBEAM);
        assert_eq!(cursor_of(Cursor::Grabbing), IDC_SIZEALL);
        assert_eq!((cursor_of(Cursor::Wait), cursor_of(Cursor::ZoomIn)), (IDC_WAIT, IDC_HAND));
    }

    #[test]
    fn the_magnifier_is_a_white_lens_with_a_black_ring_plus_and_handle() {
        let (and, xor) = zoom_planes();
        assert_eq!((and.len(), xor.len()), (128, 128));
        let pixel = |x: i32, y: i32| {
            let (at, bit) = (((y * ZOOM_SIDE + x) / 8) as usize, 0x80u8 >> (x % 8));
            (and[at] & bit != 0, xor[at] & bit != 0)
        };
        assert_eq!([pixel(31, 0), pixel(0, 31)], [(true, false); 2]);
        assert_eq!([pixel(8, 8), pixel(12, 1)], [(false, true); 2]);
        assert_eq!([pixel(12, 12), pixel(12, 3), pixel(24, 24)], [(false, false); 3]);
    }
}
