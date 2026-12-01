// ------------ Composition Windows ------------
// Windows drawn by the composition engine: the main window, the in-game drawer and the click-through overlay.
// Also the compositor made on first use, the table of open windows with the events their messages mean, and placing.

use std::ffi::c_void;
use std::time::Instant;

use windows::System::DispatcherQueueController;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{CompositionBorderMode, Compositor, ContainerVisual};
use windows::Win32::Foundation::{COLORREF, ERROR_PROC_NOT_FOUND, E_POINTER, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::System::WinRT::{DispatcherQueueOptions, DQTAT_COM_STA, DQTYPE_THREAD_CURRENT};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::WindowsAndMessaging::{
    SendMessageW, SetLayeredWindowAttributes, SetWindowPos, HWND_NOTOPMOST, HWND_TOPMOST, ICON_BIG, ICON_SMALL,
    LWA_ALPHA, SET_WINDOW_POS_FLAGS, SIZE_MAXIMIZED, SIZE_MINIMIZED, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, WA_INACTIVE, WM_ACTIVATE, WM_CLOSE, WM_DPICHANGED, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE,
    WM_MOVE, WM_SETICON, WM_SIZE, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_OVERLAPPEDWINDOW, WS_POPUP,
};
use windows::core::{Error, Interface, Result, HRESULT};

use crate::event::Event;
use crate::thread::{find_function, Message, Ui};
use crate::window::{self, Answers, Spec, WindowId};
use crate::{access, Px};

// ------------ The Overlay's Recipe ------------
// The one place that says what kind of window the click-through overlay is: its class, its extended styles and the
// call made once before it is first shown. Another recipe changes this section and nothing else.

const CLASS: &str = "PeebifyReadout";
const EX_STYLE: u32 =
    WS_EX_NOREDIRECTIONBITMAP.0 | WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0;

// Makes the overlay fully opaque as a layered window before it is first shown.
fn before_first_show(hwnd: isize) -> Result<()> {
    unsafe { SetLayeredWindowAttributes(HWND(hwnd as _), COLORREF(0), u8::MAX, LWA_ALPHA) }
}

// ------------ The Main Window's Recipe ------------
// The launcher's own window: overlapped styles for Snap, maximise and the taskbar, its whole area client.
// Windows adds no shadow, rounding or border, and the screen-reader adapter goes on before anything is drawn.

const MAIN_CLASS: &str = "PeebifyMain";
const MAIN_STYLE: u32 = WS_OVERLAPPEDWINDOW.0;
const MAIN_EX_STYLE: u32 = WS_EX_NOREDIRECTIONBITMAP.0 | WS_EX_APPWINDOW.0;

// Keeps the frame out of the main window's area, turns off rounding and border, and sets its icon.
fn before_main_show(hwnd: isize, icon: Option<isize>) {
    let hwnd = HWND(hwnd as _);
    let (corner, border) = (DWMWCP_DONOTROUND, DWMWA_COLOR_NONE);
    unsafe {
        if let Err(error) = DwmExtendFrameIntoClientArea(hwnd, &MARGINS::default()) {
            log::warn!("The main window's frame could not be kept out of its client area: {error}");
        }
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            std::mem::size_of_val(&corner) as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border as *const _ as *const c_void,
            std::mem::size_of_val(&border) as u32,
        );
        if let Some(icon) = icon {
            for kind in [ICON_BIG, ICON_SMALL] {
                SendMessageW(hwnd, WM_SETICON, Some(WPARAM(kind as usize)), Some(LPARAM(icon)));
            }
        }
    }
}

// Opens the launcher's main window drawn by the composition engine, none if it cannot be made.
pub(crate) fn open_main(
    ui: &mut Ui,
    title: &str,
    rect: Px,
    answers: Answers,
    icon: Option<isize>,
    on: fn(&mut Ui, WindowId, WindowEvent),
) -> Option<WindowId> {
    let spec = Spec { class: MAIN_CLASS, title, style: MAIN_STYLE, ex_style: MAIN_EX_STYLE, rect, answers };
    open_framed(ui, &spec, |hwnd| before_main_show(hwnd, icon), on)
}

// Creates a window with its screen-reader adapter and composition target, destroying it if either fails.
fn open_framed(
    ui: &mut Ui,
    spec: &Spec,
    before: impl FnOnce(isize),
    on: fn(&mut Ui, WindowId, WindowEvent),
) -> Option<WindowId> {
    let window = window::create(ui, spec, on_window)?;
    access::install(ui, window);
    let composed = match window::hwnd(ui, window) {
        Some(hwnd) => {
            before(hwnd);
            adopt(ui, window, on)
        }
        None => Err(Error::from(E_POINTER)),
    };
    match composed {
        Ok(()) => Some(window),
        Err(error) => {
            log::error!("The window {} could not be opened: {error}", spec.title);
            window::destroy(ui, window);
            None
        }
    }
}

// ------------ The Drawer's Recipe ------------
// The in-game drawer: an unowned topmost tool popup that takes clicks and the focus, its whole area client, made the
// same way as the main window.

const PANEL_CLASS: &str = "PeebifyDrawer";
const PANEL_EX_STYLE: u32 = WS_EX_TOOLWINDOW.0 | WS_EX_NOREDIRECTIONBITMAP.0 | WS_EX_TOPMOST.0;

// Opens the in-game drawer as a topmost tool popup that takes clicks and focus.
pub(crate) fn open_panel(
    ui: &mut Ui,
    title: &str,
    rect: Px,
    answers: Answers,
    on: fn(&mut Ui, WindowId, WindowEvent),
) -> Option<WindowId> {
    let spec = Spec { class: PANEL_CLASS, title, style: WS_POPUP.0, ex_style: PANEL_EX_STYLE, rect, answers };
    open_framed(ui, &spec, |_| (), on)
}

// ------------ The Compositor ------------
// The thread's dispatcher queue and its compositor, made when the first composition window opens and kept. A target
// that cannot be made is tried once more with a new compositor; the queue is never made twice.

const QUEUE_LIBRARY: &str = "coremessaging.dll";
const QUEUE_FUNCTION: &str = "CreateDispatcherQueueController";

#[derive(Default)]
struct Composition {
    queue: Option<DispatcherQueueController>,
    compositor: Option<Compositor>,
    panes: Vec<Pane>,
    epoch: u64,
}

// Tells whether this Windows can make the dispatcher queue composition needs.
pub fn composition_available() -> bool {
    find_function(QUEUE_LIBRARY, QUEUE_FUNCTION).is_some()
}

// Returns the thread's compositor, none before the first composition window opens.
pub(crate) fn compositor(ui: &mut Ui) -> Option<Compositor> {
    ui.slot::<Composition>().compositor.clone()
}

// Makes a dispatcher queue for the current thread, failing when Windows lacks the call.
fn open_queue() -> Result<DispatcherQueueController> {
    type Create = unsafe extern "system" fn(DispatcherQueueOptions, *mut *mut c_void) -> HRESULT;
    let Some(found) = find_function(QUEUE_LIBRARY, QUEUE_FUNCTION) else {
        return Err(Error::from(ERROR_PROC_NOT_FOUND));
    };
    let options = DispatcherQueueOptions {
        dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
        threadType: DQTYPE_THREAD_CURRENT,
        apartmentType: DQTAT_COM_STA,
    };
    let mut made = std::ptr::null_mut();
    unsafe { std::mem::transmute::<usize, Create>(found)(options, &mut made) }.ok()?;
    if made.is_null() {
        return Err(Error::from(E_POINTER));
    }
    Ok(unsafe { DispatcherQueueController::from_raw(made) })
}

// Runs an attempt, and once more with a new compositor if the first one fails.
fn twice<T>(mut attempt: impl FnMut(bool) -> Result<T>) -> Result<T> {
    attempt(false).or_else(|first| {
        log::warn!("A composition window's target could not be made ({first}); trying once with a new compositor");
        attempt(true)
    })
}

// Makes a window's composition target and soft-edged root visual, with a new compositor when asked.
fn attach(ui: &mut Ui, hwnd: isize, renew: bool) -> Result<(DesktopWindowTarget, ContainerVisual)> {
    let composition = ui.slot::<Composition>();
    if renew {
        composition.compositor = None;
    }
    let compositor = match &composition.compositor {
        Some(kept) => kept.clone(),
        None => {
            let made = Compositor::new()?;
            composition.compositor = Some(made.clone());
            made
        }
    };
    let desktop: ICompositorDesktopInterop = compositor.cast()?;
    let target = unsafe { desktop.CreateDesktopWindowTarget(HWND(hwnd as _), false) }?;
    let root = compositor.CreateContainerVisual()?;
    root.SetBorderMode(CompositionBorderMode::Soft)?;
    target.SetRoot(&root)?;
    Ok((target, root))
}

// Makes the dispatcher queue on first use, then a composition target for a window.
fn compose(ui: &mut Ui, hwnd: isize) -> Result<(DesktopWindowTarget, ContainerVisual)> {
    if ui.slot::<Composition>().queue.is_none() {
        let queue = open_queue()?;
        ui.slot::<Composition>().queue = Some(queue);
    }
    twice(|renew| attach(ui, hwnd, renew))
}

// ------------ Composition Windows ------------
// Every composition window, whatever its recipe: its target and root, who hears its events, and what they mean.
// A window counts as shown never while minimised, and opening or closing one moves the epoch on.

#[derive(Clone, Debug, PartialEq)]
pub enum WindowEvent {
    Resized,
    Rescaled,
    Input(Event),
    Frame(Instant),
    Activated(bool),
    Maximized(bool),
    Moved,
    Close,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sizing {
    maximized: bool,
    minimized: bool,
    looping: bool,
    moved: bool,
}

struct Pane {
    window: WindowId,
    shown: bool,
    on: fn(&mut Ui, WindowId, WindowEvent),
    target: DesktopWindowTarget,
    root: ContainerVisual,
    sizing: Sizing,
}

impl Sizing {
    // Turns a window message into the events its views hear, folding moves inside a drag into one.
    fn heard(&mut self, message: &Message) -> Vec<WindowEvent> {
        match message.id {
            WM_SIZE => {
                let maximized = message.wparam == SIZE_MAXIMIZED as usize;
                self.minimized = message.wparam == SIZE_MINIMIZED as usize;
                let turned = message.wparam != SIZE_MINIMIZED as usize && maximized != self.maximized;
                if turned {
                    self.maximized = maximized;
                }
                turned.then_some(WindowEvent::Maximized(maximized)).into_iter().chain([WindowEvent::Resized]).collect()
            }
            WM_DPICHANGED => vec![WindowEvent::Rescaled],
            WM_ACTIVATE => vec![WindowEvent::Activated((message.wparam & 0xFFFF) as u32 != WA_INACTIVE)],
            WM_CLOSE => vec![WindowEvent::Close],
            WM_ENTERSIZEMOVE => {
                (self.looping, self.moved) = (true, false);
                Vec::new()
            }
            WM_EXITSIZEMOVE => {
                let moved = std::mem::take(&mut self.moved);
                self.looping = false;
                moved.then_some(WindowEvent::Moved).into_iter().collect()
            }
            WM_MOVE if self.looping => {
                self.moved = true;
                Vec::new()
            }
            WM_MOVE => vec![WindowEvent::Moved],
            _ => Vec::new(),
        }
    }
}

// Gives a window its composition target and adds it to the table of composition windows.
fn adopt(ui: &mut Ui, window: WindowId, on: fn(&mut Ui, WindowId, WindowEvent)) -> Result<()> {
    let Some(hwnd) = window::hwnd(ui, window) else {
        return Err(Error::from(E_POINTER));
    };
    let (target, root) = compose(ui, hwnd)?;
    let pane = Pane { window, shown: false, on, target, root, sizing: Sizing::default() };
    let composition = ui.slot::<Composition>();
    composition.panes.push(pane);
    composition.epoch = composition.epoch.wrapping_add(1);
    Ok(())
}

// Closes a composition window's target and destroys the window, safe to call twice.
pub fn close(ui: &mut Ui, window: WindowId) {
    let panes = &mut ui.slot::<Composition>().panes;
    let Some(at) = panes.iter().position(|pane| pane.window == window) else {
        return;
    };
    let closed = panes.remove(at);
    let composition = ui.slot::<Composition>();
    composition.epoch = composition.epoch.wrapping_add(1);
    if let Err(error) = closed.target.Close() {
        log::warn!("A composition window's target could not be closed: {error}");
    }
    ui.mark();
    window::destroy(ui, window);
}

// Lists the open composition windows.
pub(crate) fn panes(ui: &mut Ui) -> Vec<WindowId> {
    ui.slot::<Composition>().panes.iter().map(|pane| pane.window).collect()
}

// Returns a composition window's root visual, none when it is not open.
pub(crate) fn root(ui: &mut Ui, window: WindowId) -> Option<ContainerVisual> {
    find(ui, window).map(|pane| pane.root.clone())
}

// Returns the count that moves on each time a composition window opens or closes.
pub(crate) fn epoch(ui: &mut Ui) -> u64 {
    ui.slot::<Composition>().epoch
}

// Tells whether a composition window is shown and not minimised.
pub(crate) fn shown(ui: &mut Ui, window: WindowId) -> bool {
    find(ui, window).is_some_and(|pane| pane.shown && !pane.sizing.minimized)
}

// Records whether a composition window is shown, asking for a flush when that changed.
pub(crate) fn set_shown(ui: &mut Ui, window: WindowId, shown: bool) {
    let Some(pane) = find(ui, window) else {
        return;
    };
    let changed = pane.shown != shown;
    pane.shown = shown;
    if changed {
        ui.mark();
    }
}

// Finds the table entry of a composition window.
fn find(ui: &mut Ui, window: WindowId) -> Option<&mut Pane> {
    ui.slot::<Composition>().panes.iter_mut().find(|pane| pane.window == window)
}

// Turns a composition window's message into events and tells images when a resize drag starts or ends.
fn on_window(ui: &mut Ui, window: WindowId, message: &Message) {
    let Some((was, events, now)) = find(ui, window).map(|pane| {
        let was = pane.sizing;
        let events = pane.sizing.heard(message);
        (was, events, pane.sizing)
    }) else {
        return;
    };
    if was.minimized != now.minimized {
        ui.mark();
    }
    if now.looping && message.id == WM_SIZE {
        crate::image::sizing(ui, true);
    } else if was.looping && !now.looping {
        crate::image::sizing(ui, false);
    }
    for event in events {
        deliver(ui, window, event);
    }
}

// Hands an event to a window's listener, asking for a flush for all but moves and frames.
pub(crate) fn deliver(ui: &mut Ui, window: WindowId, event: WindowEvent) {
    let Some(on) = find(ui, window).map(|pane| pane.on) else {
        return;
    };
    if !matches!(event, WindowEvent::Moved | WindowEvent::Frame(_)) {
        ui.mark();
    }
    on(ui, window, event);
}

// ------------ Overlay Windows ------------
// The click-through overlay: an unowned popup that never takes a click or the focus, with a composition target and
// a root visual for whatever is drawn in it.

// Opens the click-through overlay that never takes a click or the focus, none if it cannot be made.
pub fn open_overlay(ui: &mut Ui, title: &str, rect: Px, on: fn(&mut Ui, WindowId, WindowEvent)) -> Option<WindowId> {
    let answers = Answers { keep_scaled_size: true, hit_transparent: true, no_activate: true, ..Answers::default() };
    let spec = Spec { class: CLASS, title, style: WS_POPUP.0, ex_style: EX_STYLE, rect, answers };
    let window = window::create(ui, &spec, on_window)?;
    let composed = match window::hwnd(ui, window) {
        Some(hwnd) => before_first_show(hwnd).and_then(|()| adopt(ui, window, on)),
        None => Err(Error::from(E_POINTER)),
    };
    match composed {
        Ok(()) => Some(window),
        Err(error) => {
            log::error!("The composition window {title} could not be opened: {error}");
            window::destroy(ui, window);
            None
        }
    }
}

// ------------ Placement ------------
// Moving, showing, hiding and raising an overlay. Each is one call that never activates the window, queued as an
// effect because Windows sends the window messages before the call returns.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Move {
    after: isize,
    rect: Px,
    flags: u32,
}

// Builds the window move that places, shows or hides it without activating it.
fn placed(rect: Px, shown: bool, topmost: bool) -> Move {
    let after = if topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
    let show = if shown { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
    Move { after: after.0 as isize, rect, flags: (SWP_NOACTIVATE | show).0 }
}

// Builds the move that raises a shown window to the top, none while it is hidden.
fn raised(shown: bool) -> Option<Move> {
    let flags = (SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).0;
    shown.then_some(Move { after: HWND_TOPMOST.0 as isize, rect: Px::default(), flags })
}

// Moves, shows or hides a composition window and sets whether it stays on top.
pub fn place(ui: &mut Ui, window: WindowId, rect: Px, shown: bool, topmost: bool) {
    let Some(pane) = find(ui, window) else {
        return;
    };
    let changed = pane.shown != shown;
    pane.shown = shown;
    if changed {
        ui.mark();
    }
    apply(ui, window, placed(rect, shown, topmost));
}

// Raises a shown composition window above the others without activating it.
pub fn raise(ui: &mut Ui, window: WindowId) {
    if let Some(order) = raised(shown(ui, window)) {
        apply(ui, window, order);
    }
}

// Queues a window move as an effect, since Windows sends messages before the call returns.
fn apply(ui: &mut Ui, window: WindowId, order: Move) {
    let Some(hwnd) = window::hwnd(ui, window) else {
        return;
    };
    ui.effect(
        move || unsafe {
            let Px { x, y, w, h } = order.rect;
            SetWindowPos(HWND(hwnd as _), Some(HWND(order.after as _)), x, y, w, h, SET_WINDOW_POS_FLAGS(order.flags))
        },
        |_, moved| {
            if let Err(error) = moved {
                log::error!("A composition window could not be placed: {error}");
            }
        },
    );
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use windows::Win32::Foundation::{E_ACCESSDENIED, E_FAIL, LPARAM, RECT, SIZE, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, GetWindowRect, IsWindow, IsWindowVisible, SendMessageW, GWL_EXSTYLE, GWL_STYLE,
        HTTRANSPARENT, MA_NOACTIVATE, WM_GETDPISCALEDSIZE, WM_MOUSEACTIVATE, WM_NCHITTEST, WS_VISIBLE,
    };

    use crate::thread::seat;
    use crate::window::Activations;

    use super::*;

    // ------------ Composition Windows Tests ------------
    // The placement calls and the retry as plain values, then a real overlay on a real UI thread that is opened, placed
    // and closed without ever being shown.

    #[derive(Default)]
    struct Events(Vec<WindowEvent>);

    fn noted(ui: &mut Ui, _: WindowId, event: WindowEvent) {
        ui.slot::<Events>().0.push(event);
    }

    fn ignore(_: &mut Ui, _: WindowId, _: &Message) {}

    fn title(tag: &str) -> String {
        format!("peebify-ui-test-{}-{tag}", std::process::id())
    }

    fn area(hwnd: isize) -> (i32, i32, i32, i32) {
        let mut at = RECT::default();
        unsafe { GetWindowRect(HWND(hwnd as _), &mut at) }.unwrap();
        (at.left, at.top, at.right - at.left, at.bottom - at.top)
    }

    #[test]
    fn every_placement_carries_the_no_activate_flag() {
        let rect = Px { x: 10, y: 20, w: 640, h: 360 };
        for shown in [false, true] {
            for topmost in [false, true] {
                let made = placed(rect, shown, topmost);
                assert_ne!(made.flags & SWP_NOACTIVATE.0, 0);
                assert_eq!(made.flags & SWP_SHOWWINDOW.0 != 0, shown);
                assert_eq!(made.flags & SWP_HIDEWINDOW.0 != 0, !shown);
                assert_eq!(made.flags & (SWP_NOMOVE | SWP_NOSIZE).0, 0);
                assert_eq!(made.after, if topmost { -1 } else { -2 });
                assert_eq!(made.rect, rect);
            }
        }
        let made = raised(true).unwrap();
        assert_ne!(made.flags & SWP_NOACTIVATE.0, 0);
    }

    fn heard(sizing: &mut Sizing, id: u32, wparam: usize) -> Vec<WindowEvent> {
        sizing.heard(&Message { hwnd: 0, id, wparam, lparam: 0, payload: None })
    }

    #[test]
    fn a_windows_messages_become_the_events_its_views_hear() {
        let mut sizing = Sizing::default();
        let (maximized, restored) = (SIZE_MAXIMIZED as usize, 0);
        assert_eq!(heard(&mut sizing, WM_SIZE, restored), [WindowEvent::Resized]);
        assert_eq!(heard(&mut sizing, WM_SIZE, maximized), [WindowEvent::Maximized(true), WindowEvent::Resized]);
        assert_eq!(heard(&mut sizing, WM_SIZE, maximized), [WindowEvent::Resized]);
        assert_eq!(heard(&mut sizing, WM_SIZE, SIZE_MINIMIZED as usize), [WindowEvent::Resized]);
        assert_eq!(heard(&mut sizing, WM_SIZE, restored), [WindowEvent::Maximized(false), WindowEvent::Resized]);
        assert_eq!(heard(&mut sizing, WM_DPICHANGED, 0x0090_0090), [WindowEvent::Rescaled]);
        assert_eq!(heard(&mut sizing, WM_ACTIVATE, 1), [WindowEvent::Activated(true)]);
        assert_eq!(heard(&mut sizing, WM_ACTIVATE, 0x0001_0000), [WindowEvent::Activated(false)]);
        assert_eq!(heard(&mut sizing, WM_CLOSE, 0), [WindowEvent::Close]);
        assert_eq!(heard(&mut sizing, WM_MOVE, 0), [WindowEvent::Moved]);
        assert!(heard(&mut sizing, WM_ENTERSIZEMOVE, 0).is_empty());
        assert!(heard(&mut sizing, WM_MOVE, 0).is_empty() && heard(&mut sizing, WM_MOVE, 0).is_empty());
        assert_eq!(heard(&mut sizing, WM_EXITSIZEMOVE, 0), [WindowEvent::Moved]);
        heard(&mut sizing, WM_ENTERSIZEMOVE, 0);
        assert!(heard(&mut sizing, WM_EXITSIZEMOVE, 0).is_empty());
        assert!(heard(&mut sizing, 0x0200, 0).is_empty());
    }

    #[test]
    fn a_raise_is_made_only_while_the_window_is_shown() {
        assert_eq!(raised(false), None);
        let made = raised(true).unwrap();
        assert_eq!(made.after, HWND_TOPMOST.0 as isize);
        assert_eq!(made.flags, (SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE).0);
        assert_eq!(made.flags & (SWP_SHOWWINDOW | SWP_HIDEWINDOW).0, 0);
    }

    #[test]
    fn a_failed_open_is_tried_once_more_with_a_new_compositor_and_only_once() {
        let mut asked = Vec::new();
        let never: Result<u32> = twice(|renew| {
            asked.push(renew);
            Err(Error::from(if renew { E_ACCESSDENIED } else { E_FAIL }))
        });
        assert_eq!(never.unwrap_err().code(), E_ACCESSDENIED);
        assert_eq!(asked, [false, true]);

        let mut asked = Vec::new();
        let second = twice(|renew| {
            asked.push(renew);
            if renew {
                Ok(7)
            } else {
                Err(Error::from(E_FAIL))
            }
        });
        assert_eq!(second.unwrap(), 7);
        assert_eq!(asked, [false, true]);

        let mut asked = Vec::new();
        let first = twice(|renew| {
            asked.push(renew);
            Ok(3)
        });
        assert_eq!(first.unwrap(), 3);
        assert_eq!(asked, [false]);
    }

    #[test]
    fn an_overlay_is_opened_placed_and_closed_without_ever_being_shown() {
        assert!(composition_available());
        let running = seat::started();
        let (window, hwnd) = seat::ask(&running, |ui| {
            assert!(compositor(ui).is_none());
            let window = open_overlay(ui, &title("overlay"), Px { x: 0, y: 0, w: 320, h: 200 }, noted).unwrap();
            (window, window::hwnd(ui, window).unwrap())
        });
        let read = |index| unsafe { GetWindowLongPtrW(HWND(hwnd as _), index) } as u32;
        assert_eq!(read(GWL_STYLE) & (WS_POPUP | WS_VISIBLE).0, WS_POPUP.0);
        assert_eq!(read(GWL_EXSTYLE) & EX_STYLE, EX_STYLE);
        let mut asked = SIZE { cx: 480, cy: 300 };
        let answer =
            |id, lparam| unsafe { SendMessageW(HWND(hwnd as _), id, Some(WPARAM(144)), Some(LPARAM(lparam))) }.0;
        assert_eq!(answer(WM_NCHITTEST, 0), HTTRANSPARENT as isize);
        assert_eq!(answer(WM_MOUSEACTIVATE, 0), MA_NOACTIVATE as isize);
        assert_eq!(answer(WM_GETDPISCALEDSIZE, &mut asked as *mut SIZE as isize), 1);
        assert_eq!((asked.cx, asked.cy), (480, 300));
        seat::ask(&running, move |ui| {
            assert_eq!(area(hwnd), (0, 0, 320, 200));
            assert!(compositor(ui).is_some());
            assert!(root(ui, window).is_some());
            assert_eq!(panes(ui), vec![window]);
            assert!(!shown(ui, window));
            ui.slot::<Events>().0.clear();
            raise(ui, window);
            place(ui, window, Px { x: 10, y: 20, w: 640, h: 360 }, false, false);
            raise(ui, window);
        });
        seat::ask(&running, |_| ());
        let mut events = Vec::new();
        for _ in 0..100 {
            events.extend(seat::ask(&running, |ui| std::mem::take(&mut ui.slot::<Events>().0)));
            if events.len() >= 2 {
                break;
            }
        }
        let counted = seat::ask(&running, move |ui| {
            assert!(!shown(ui, window));
            assert_eq!(area(hwnd), (10, 20, 640, 360));
            window::activations(ui, window)
        });
        assert!(!unsafe { IsWindowVisible(HWND(hwnd as _)) }.as_bool());
        assert!(events.contains(&WindowEvent::Resized) && events.contains(&WindowEvent::Moved), "{events:?}");
        assert_eq!(events.len(), 2);
        assert_eq!(counted, Activations::default());
        seat::ask(&running, move |ui| {
            close(ui, window);
            close(ui, window);
            assert!(panes(ui).is_empty());
            assert!(root(ui, window).is_none());
            assert!(compositor(ui).is_some());
        });
        seat::settled(&running);
        assert!(!unsafe { IsWindow(Some(HWND(hwnd as _))) }.as_bool());
        assert!(running.stop(Duration::from_secs(10)));
    }

    #[test]
    fn a_new_compositor_makes_a_target_while_the_queue_is_kept() {
        let running = seat::started();
        seat::ask(&running, |ui| {
            let first = open_overlay(ui, &title("kept"), Px { x: 0, y: 0, w: 64, h: 64 }, noted).unwrap();
            let kept = compositor(ui).unwrap();
            let class = title("renewed");
            let spec = Spec {
                class: &class,
                title: "",
                style: WS_POPUP.0,
                ex_style: EX_STYLE,
                rect: Px { x: 0, y: 0, w: 64, h: 64 },
                answers: Answers::default(),
            };
            let plain = window::create(ui, &spec, ignore).unwrap();
            let hwnd = window::hwnd(ui, plain).unwrap();
            let with_kept = attach(ui, hwnd, false);
            assert!(with_kept.is_ok());
            assert!(compositor(ui).is_some_and(|same| same == kept));
            drop(with_kept);
            assert!(attach(ui, hwnd, true).is_ok());
            assert!(compositor(ui).is_some_and(|renewed| renewed != kept));
            assert!(ui.slot::<Composition>().queue.is_some());
            assert!(open_queue().is_err());
            close(ui, first);
        });
        assert!(running.stop(Duration::from_secs(10)));
    }
}
