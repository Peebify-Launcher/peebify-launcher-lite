// ------------ Frames ------------
// The launcher's own windows: the main window with its caption strips and resize borders, the drawer panel, and
// showing, hiding, minimising, maximising and bringing them forward.

use std::cell::RefCell;

use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    ClipCursor, GetForegroundWindow, IsZoomed, SetForegroundWindow, ShowWindow, SHOW_WINDOW_CMD, SM_CXPADDEDBORDER,
    SM_CXSIZEFRAME, SW_HIDE, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWNA, SYSTEM_METRICS_INDEX,
};

use crate::event::Hit;
use crate::scene::{NodeId, Scene};
use crate::surface::{self, WindowEvent};
use crate::thread::{find_function, Ui};
use crate::window::{self, Answers, WindowId};
use crate::{Px, Rect};

const FALLBACK_BORDER: i32 = 8;
const BORDER_DPI: u32 = 96;

// ------------ Opening ------------
// The main window answers its caption strips, resize borders, least size (in CSS px, times the zoom) and close
// itself; the drawer answers every point as its client and closes through its views too. Both take the focus.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MainSpec<'a> {
    pub title: &'a str,
    pub rect: Px,
    pub min: (f32, f32),
    pub icon: Option<isize>,
}

// Opens the frameless main window with its least size, icon and event handler.
pub fn open_main(ui: &mut Ui, spec: &MainSpec, on: fn(&mut Ui, WindowId, WindowEvent)) -> Option<WindowId> {
    surface::open_main(ui, spec.title, spec.rect, main_answers(spec.min), spec.icon, on)
}

// Opens the drawer panel window, whose whole area is client and keeps its scaled size.
pub fn open_panel(ui: &mut Ui, title: &str, rect: Px, on: fn(&mut Ui, WindowId, WindowEvent)) -> Option<WindowId> {
    surface::open_panel(ui, title, rect, panel_answers(), on)
}

// Returns the main window answers: resize border, least size, frameless, activating, closing by event.
fn main_answers(min: (f32, f32)) -> Answers {
    Answers {
        border: resize_border(),
        min: (min.0.round() as i32, min.1.round() as i32),
        frameless: true,
        activates: true,
        close_event: true,
        ..Answers::default()
    }
}

// Returns the drawer's answers: it keeps its scaled size, activates and closes by event.
fn panel_answers() -> Answers {
    Answers { keep_scaled_size: true, activates: true, close_event: true, ..Answers::default() }
}

// Returns the resize border width at 96 DPI from the system, or 8 px when it cannot be asked.
fn resize_border() -> i32 {
    type ForDpi = unsafe extern "system" fn(SYSTEM_METRICS_INDEX, u32) -> i32;
    let Some(found) = find_function("user32.dll", "GetSystemMetricsForDpi") else {
        return FALLBACK_BORDER;
    };
    let metric = unsafe { std::mem::transmute::<usize, ForDpi>(found) };
    let border = unsafe { metric(SM_CXSIZEFRAME, BORDER_DPI) + metric(SM_CXPADDEDBORDER, BORDER_DPI) };
    if border > 0 {
        border
    } else {
        FALLBACK_BORDER
    }
}

// ------------ Showing And Sizing ------------
// Each a call Windows answers with window messages before it returns, so it is queued as an effect; the pane's shown
// flag changes at once, so the next flush draws for it. Bringing a window forward is answered at once.

// Queues a show command for the window and updates its shown flag at once when one is given.
fn command(ui: &mut Ui, window: WindowId, order: SHOW_WINDOW_CMD, shown: Option<bool>) {
    let Some(hwnd) = window::hwnd(ui, window) else {
        return;
    };
    if let Some(shown) = shown {
        surface::set_shown(ui, window, shown);
    }
    ui.effect(move || unsafe { ShowWindow(HWND(hwnd as _), order) }, |_, _| {});
}

// Returns the command that toggles maximising and whether the window ends up maximised.
fn toggled(maximized: bool) -> (SHOW_WINDOW_CMD, bool) {
    if maximized {
        (SW_RESTORE, false)
    } else {
        (SW_MAXIMIZE, true)
    }
}

// Shows the window, activating it or leaving the current window active.
pub fn show(ui: &mut Ui, window: WindowId, activate: bool) {
    command(ui, window, if activate { SW_SHOW } else { SW_SHOWNA }, Some(true));
}

// Hides the window and marks it not shown so the next flush skips it.
pub fn hide(ui: &mut Ui, window: WindowId) {
    command(ui, window, SW_HIDE, Some(false));
}

// Minimises the window to the taskbar.
pub fn minimize(ui: &mut Ui, window: WindowId) {
    command(ui, window, SW_MINIMIZE, None);
}

// Maximises or restores the window and returns whether it is now maximised.
pub fn toggle_maximize(ui: &mut Ui, window: WindowId) -> bool {
    let (order, now) = toggled(maximized(ui, window));
    command(ui, window, order, Some(true));
    now
}

// Tells whether the window is maximised, false when it no longer exists.
pub fn maximized(ui: &mut Ui, window: WindowId) -> bool {
    window::hwnd(ui, window).is_some_and(|hwnd| unsafe { IsZoomed(HWND(hwnd as _)) }.as_bool())
}

// Restores the window from minimised or maximised and marks it shown.
pub fn restore(ui: &mut Ui, window: WindowId) {
    command(ui, window, SW_RESTORE, Some(true));
}

// Brings the window forward with the keyboard, frees the cursor and tells whether it became foreground.
pub fn foreground(ui: &mut Ui, window: WindowId) -> bool {
    let Some(hwnd) = window::hwnd(ui, window) else {
        return false;
    };
    let hwnd = HWND(hwnd as _);
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
        let _ = ClipCursor(None);
        GetForegroundWindow() == hwnd
    }
}

// ------------ Caption Strips And Holes ------------
// Holes are the boxes over a caption strip that take the pointer, so their clicks are not window drags.
// A node covering a whole strip hides the holes beneath it, so a viewer drags by its own header.

thread_local! {
    static STRIPS: RefCell<Vec<(WindowId, Vec<Rect>)>> = const { RefCell::new(Vec::new()) };
    static FOUND: RefCell<Vec<(WindowId, (u32, u64), Vec<Rect>)>> = const { RefCell::new(Vec::new()) };
}

// Sets the caption strips that drag the window, for its procedure and for finding holes.
pub fn set_caption(ui: &mut Ui, window: WindowId, strips: &[Rect]) {
    window::set_caption(ui, window, strips.to_vec());
    let _ = STRIPS.try_with(|kept| {
        if let Ok(mut kept) = kept.try_borrow_mut() {
            kept.retain(|(id, _)| *id != window);
            if !strips.is_empty() {
                kept.push((window, strips.to_vec()));
            }
        }
    });
}

// Returns the caption holes, or none when neither the scene nor the strips changed since last time.
pub(crate) fn holes(scene: &Scene, window: WindowId) -> Option<Vec<Rect>> {
    let strips = STRIPS.try_with(|kept| {
        let kept = kept.try_borrow().ok()?;
        kept.iter().find(|(id, _)| *id == window).map(|(_, strips)| strips.clone())
    });
    let strips = strips.ok().flatten().unwrap_or_default();
    let mark = (scene.serial, scene.changes());
    let same = |(id, seen, kept): &(WindowId, (u32, u64), Vec<Rect>)| *id == window && *seen == mark && *kept == strips;
    let known = FOUND.try_with(|found| found.try_borrow().is_ok_and(|found| found.iter().any(same)));
    if known.unwrap_or(false) {
        return None;
    }
    let holes = covering(scene, &strips);
    let _ = FOUND.try_with(|found| {
        if let Ok(mut found) = found.try_borrow_mut() {
            found.retain(|(id, _, _)| *id != window);
            found.push((window, mark, strips));
        }
    });
    Some(holes)
}

// Finds the boxes over the strips that take the pointer, dropping those a later cover hides.
fn covering(scene: &Scene, strips: &[Rect]) -> Vec<Rect> {
    let mut found: Vec<Rect> = Vec::new();
    if strips.is_empty() {
        return found;
    }
    let mut waiting = vec![scene.root()];
    while let Some(id) = waiting.pop() {
        let input = scene.input(id);
        if input.refused() || input.hit == Hit::None {
            continue;
        }
        if input.hit == Hit::Box {
            if let Some(rect) = bounds(scene, id).filter(|rect| strips.iter().any(|strip| overlaps(strip, rect))) {
                if strips.iter().any(|strip| holds(&rect, strip)) {
                    found.retain(|hole| !overlaps(hole, &rect));
                } else {
                    found.push(rect);
                }
            }
        }
        let (children, tops) = (scene.children(id), scene.tops(id));
        let under = children.iter().filter(|child| !tops.contains(child));
        waiting.extend(under.chain(tops.iter().filter(|top| children.contains(top))).rev().copied());
    }
    found
}

// Returns a node's laid box transformed to window space, as its bounding rectangle.
fn bounds(scene: &Scene, id: NodeId) -> Option<Rect> {
    let laid = scene.laid(id)?;
    let world = scene.world(id);
    let corners = [(0.0, 0.0), (laid.w, 0.0), (0.0, laid.h), (laid.w, laid.h)]
        .map(|(x, y)| (x * world.M11 + y * world.M21 + world.M31, x * world.M12 + y * world.M22 + world.M32));
    let left = corners.iter().map(|corner| corner.0).fold(f32::INFINITY, f32::min);
    let top = corners.iter().map(|corner| corner.1).fold(f32::INFINITY, f32::min);
    let right = corners.iter().map(|corner| corner.0).fold(f32::NEG_INFINITY, f32::max);
    let bottom = corners.iter().map(|corner| corner.1).fold(f32::NEG_INFINITY, f32::max);
    Some(Rect { x: left, y: top, w: right - left, h: bottom - top })
}

// Tells whether two rectangles overlap by more than an edge.
fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

// Tells whether the outer rectangle wholly contains the inner one.
fn holds(outer: &Rect, inner: &Rect) -> bool {
    let (right, bottom) = (outer.x + outer.w, outer.y + outer.h);
    outer.x <= inner.x && outer.y <= inner.y && right >= inner.x + inner.w && bottom >= inner.y + inner.h
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use windows::Win32::Foundation::{LPARAM, RECT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClientRect, GetWindowLongPtrW, GetWindowRect, SendMessageW, GWL_EXSTYLE, GWL_STYLE, HTBOTTOMRIGHT, HTCAPTION,
        HTCLIENT, HTLEFT, HTTOP, MA_NOACTIVATE, MINMAXINFO, WM_GETMINMAXINFO, WM_MOUSEACTIVATE, WM_NCHITTEST,
        WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_EX_TRANSPARENT, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
    };

    use crate::event::Input;
    use crate::flush::tests::scene;
    use crate::look::{Content, Dim, Edges, Position, Style};
    use crate::scene::Property;
    use crate::stage::Stage;
    use crate::thread::seat;

    use super::*;

    // ------------ Frames Tests ------------
    // Holes from a recorded scene, the answers both window kinds open with, and real windows never shown.

    const STRIP: Rect = Rect { x: 60.0, y: 0.0, w: 1062.0, h: 32.0 };

    fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    fn button(scene: &mut Scene, parent: NodeId, rect: Rect) -> NodeId {
        let id = scene.add(parent, Content::Group);
        scene.set_input(id, Input { hit: Hit::Box, ..Input::default() });
        scene.set_laid(id, rect);
        id
    }

    fn ignore(_: &mut Ui, _: WindowId, _: WindowEvent) {}

    fn title(tag: &str) -> String {
        format!("peebify-ui-test-{}-{tag}", std::process::id())
    }

    fn styles(hwnd: isize) -> (u32, u32) {
        let read = |index| unsafe { GetWindowLongPtrW(HWND(hwnd as _), index) } as u32;
        (read(GWL_STYLE), read(GWL_EXSTYLE))
    }

    fn hit(hwnd: isize, x: i32, y: i32) -> u32 {
        let lparam = ((y as u32 as isize) << 16) | (x as u16 as isize);
        unsafe { SendMessageW(HWND(hwnd as _), WM_NCHITTEST, None, Some(LPARAM(lparam))) }.0 as u32
    }

    #[test]
    fn holes_are_the_world_boxes_of_enabled_hit_nodes_over_a_strip() {
        let (mut scene, _) = scene();
        let root = scene.root();
        button(&mut scene, root, at(1160.0, 4.0, 28.0, 24.0));
        let close = button(&mut scene, root, at(1100.0, 4.0, 28.0, 24.0));
        button(&mut scene, root, at(100.0, 200.0, 80.0, 30.0));
        let off = button(&mut scene, root, at(400.0, 4.0, 28.0, 24.0));
        scene.set_input(off, Input { hit: Hit::Box, disabled: true, ..Input::default() });
        let quiet = scene.add(root, Content::Group);
        scene.set_input(quiet, Input { hit: Hit::None, ..Input::default() });
        scene.set_laid(quiet, at(0.0, 0.0, 1280.0, 32.0));
        button(&mut scene, quiet, at(500.0, 4.0, 28.0, 24.0));
        let bar = scene.add(root, Content::Group);
        scene.set_laid(bar, at(600.0, 10.0, 300.0, 20.0));
        button(&mut scene, bar, at(20.0, -6.0, 40.0, 20.0));
        let pressed = button(&mut scene, root, at(700.0, 0.0, 40.0, 32.0));
        scene.set(pressed, Property::Scale, 0.5);
        let holes = covering(&scene, &[STRIP]);
        assert_eq!(holes.len(), 3, "{holes:?}");
        assert!(holes.contains(&at(1100.0, 4.0, 28.0, 24.0)));
        assert!(holes.contains(&at(620.0, 4.0, 40.0, 20.0)));
        assert!(holes.contains(&at(710.0, 8.0, 20.0, 16.0)));
        assert!(!holes.contains(&at(1160.0, 4.0, 28.0, 24.0)));
        assert_eq!(covering(&scene, &[at(1130.0, 0.0, 100.0, 32.0)]), vec![at(1160.0, 4.0, 28.0, 24.0)]);
        assert!(covering(&scene, &[]).is_empty());
        scene.set_input(close, Input { hit: Hit::Box, disabled: true, ..Input::default() });
        scene.set_input(bar, Input { disabled: true, ..Input::default() });
        assert_eq!(covering(&scene, &[STRIP]), vec![at(710.0, 8.0, 20.0, 16.0)]);
        let viewer = button(&mut scene, root, at(0.0, 0.0, 1280.0, 720.0));
        button(&mut scene, viewer, at(1080.0, 4.0, 28.0, 24.0));
        assert_eq!(covering(&scene, &[STRIP]), vec![at(1080.0, 4.0, 28.0, 24.0)]);
        scene.set_laid(viewer, at(0.0, 0.0, 1280.0, 20.0));
        assert_eq!(covering(&scene, &[STRIP]).len(), 3);
    }

    #[test]
    fn the_main_window_and_the_drawer_are_opened_with_their_own_answers() {
        let main = main_answers((939.6, 560.2));
        assert_eq!(main.min, (940, 560));
        assert!(main.frameless && main.activates && main.close_event);
        assert!(!main.keep_scaled_size && !main.hit_transparent && !main.no_activate);
        assert!((4..=16).contains(&main.border), "{}", main.border);
        assert!(main.caption.is_empty() && main.holes.is_empty());
        let panel = panel_answers();
        assert!(panel.activates && panel.close_event && panel.keep_scaled_size);
        assert!(!panel.frameless && !panel.hit_transparent && !panel.no_activate);
        assert_eq!(toggled(false), (SW_MAXIMIZE, true));
        assert_eq!(toggled(true), (SW_RESTORE, false));
    }

    #[test]
    fn a_main_window_is_all_client_and_answers_its_caption_holes_and_borders() {
        let running = seat::started();
        let (window, hwnd, scale) = seat::ask(&running, |ui| {
            let named = title("main");
            let rect = Px { x: 0, y: 0, w: 900, h: 600 };
            let spec = MainSpec { title: &named, rect, min: (400.0, 300.0), icon: None };
            let window = open_main(ui, &spec, ignore).unwrap();
            set_caption(ui, window, &[at(60.0, 0.0, 500.0, 32.0)]);
            assert!(!surface::shown(ui, window) && !maximized(ui, window));
            (window, window::hwnd(ui, window).unwrap(), window::scale(ui, window))
        });
        seat::ask(&running, move |ui| {
            let scene = Stage::of(ui).scene(window).unwrap();
            let size = (Dim::Px(40.0), Dim::Px(32.0));
            let inset = Edges { top: Dim::Px(0.0), left: Dim::Px(300.0), ..Edges::all(Dim::Auto) };
            let close = button(scene, scene.root(), at(300.0, 0.0, 40.0, 32.0));
            scene.set_style(close, Style { position: Position::Absolute, inset, size, ..Style::default() });
        });
        seat::settled(&running);
        let (style, ex) = styles(hwnd);
        assert_eq!(style & (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0, WS_OVERLAPPEDWINDOW.0);
        let wanted = (WS_EX_NOREDIRECTIONBITMAP | WS_EX_APPWINDOW).0;
        assert_eq!(ex & wanted, wanted);
        assert_eq!(ex & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT).0, 0);
        let px = move |css: f32| (css * scale).round() as i32;
        assert_eq!(seat::ask(&running, move |_| hit(hwnd, px(310.0), px(16.0))), HTCAPTION);
        seat::ask(&running, move |ui| surface::set_shown(ui, window, true));
        seat::settled(&running);
        seat::ask(&running, move |_| {
            let (mut outer, mut inner) = (RECT::default(), RECT::default());
            unsafe { GetWindowRect(HWND(hwnd as _), &mut outer).unwrap() };
            unsafe { GetClientRect(HWND(hwnd as _), &mut inner).unwrap() };
            assert_eq!((inner.right, inner.bottom), (outer.right - outer.left, outer.bottom - outer.top));
            assert_eq!(hit(hwnd, px(100.0), px(16.0)), HTCAPTION);
            assert_eq!(hit(hwnd, px(310.0), px(16.0)), HTCLIENT);
            assert_eq!(hit(hwnd, px(100.0), px(100.0)), HTCLIENT);
            assert_eq!(hit(hwnd, px(100.0), 1), HTTOP);
            assert_eq!(hit(hwnd, 1, 300), HTLEFT);
            assert_eq!(hit(hwnd, outer.right - 1, outer.bottom - 1), HTBOTTOMRIGHT);
            let mut limits = MINMAXINFO::default();
            let pointer = LPARAM(&mut limits as *mut MINMAXINFO as isize);
            unsafe { SendMessageW(HWND(hwnd as _), WM_GETMINMAXINFO, None, Some(pointer)) };
            assert_eq!((limits.ptMinTrackSize.x, limits.ptMinTrackSize.y), (px(400.0), px(300.0)));
        });
        seat::ask(&running, move |ui| {
            set_caption(ui, window, &[]);
            hide(ui, window);
            assert!(!surface::shown(ui, window));
            surface::close(ui, window);
            set_caption(ui, window, &[]);
        });
        seat::settled(&running);
        assert_eq!(hit(hwnd, px(100.0), px(16.0)), 0);
        assert!(running.stop(Duration::from_secs(10)));
    }

    #[test]
    fn a_drawer_is_a_topmost_tool_popup_that_activates_and_is_client_everywhere() {
        let running = seat::started();
        let (window, hwnd) = seat::ask(&running, |ui| {
            let window = open_panel(ui, &title("drawer"), Px { x: 0, y: 0, w: 300, h: 400 }, ignore).unwrap();
            (window, window::hwnd(ui, window).unwrap())
        });
        let (style, ex) = styles(hwnd);
        assert_eq!(style & (WS_POPUP | WS_VISIBLE).0, WS_POPUP.0);
        let wanted = (WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP | WS_EX_TOPMOST).0;
        assert_eq!(ex & wanted, wanted);
        assert_eq!(ex & (WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED).0, 0);
        seat::ask(&running, move |ui| {
            assert_eq!((hit(hwnd, 150, 200), hit(hwnd, 1, 1), hit(hwnd, 299, 399)), (HTCLIENT, HTCLIENT, HTCLIENT));
            let target = Some(WPARAM(hwnd as usize));
            let activate = unsafe { SendMessageW(HWND(hwnd as _), WM_MOUSEACTIVATE, target, None) };
            assert_ne!(activate.0, MA_NOACTIVATE as isize);
            surface::close(ui, window);
        });
        assert!(running.stop(Duration::from_secs(10)));
    }
}
