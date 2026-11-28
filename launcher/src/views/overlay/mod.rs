// ------------ Overlay Views ------------
// The in-game drawer's window: the jobs the backend posts to open, place, show, hide, bring forward and close it,
// the events its window gives, and the turn that boots its screens.

pub mod overlay_app;
pub mod overlay_capture_library;
pub mod overlay_captures;
pub mod overlay_chrome;
pub mod overlay_mods;
pub mod overlay_settings;

use peebify_helpers::overlay::shared::DRAWER_TITLE as TITLE;
use peebify_ui::surface::{self, WindowEvent};
use peebify_ui::thread::Ui;
use peebify_ui::window::{self, WindowId};
use peebify_ui::{clipboard, frame, image, pacer, Px};

use super::app::{self, Cx, Screens};
use super::lib::i18n;
use super::store::{customization_store, mods_store, overlay_store, settings_store};
use crate::backend::overlay;
use overlay_app::OverlayApp;

const ZOOM: f32 = 1.0;

// ------------ Where It Stands ------------
// The drawer's last rectangle, whether it shows and whether it is topmost, so a job that names only one of them keeps
// the others.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Placed {
    rect: Px,
    shown: bool,
    topmost: bool,
}

impl Placed {
    // Returns the place with the named parts changed and the rest kept as they were.
    fn moved(self, rect: Option<Px>, shown: Option<bool>, topmost: Option<bool>) -> Placed {
        Placed {
            rect: rect.unwrap_or(self.rect),
            shown: shown.unwrap_or(self.shown),
            topmost: topmost.unwrap_or(self.topmost),
        }
    }
}

// Returns the drawer's window, or nothing while it is not open.
fn drawer(ui: &mut Ui) -> Option<WindowId> {
    ui.slot::<app::Windows>().drawer
}

// ------------ Opening And Closing ------------
// Opened hidden over the game's client area at zoom 1; opening it again only moves it and gives the handle again.
// Closing removes its screens first, so its shortcut pick and its clock end.

// Opens the drawer hidden over the game and boots it, or just moves it when open, then tells the backend.
pub(crate) fn open(ui: &mut Ui, rect: Px) {
    if let Some(window) = drawer(ui) {
        place(ui, Some(rect), None, None);
        match window::hwnd(ui, window) {
            Some(hwnd) => overlay::drawer_ready(hwnd),
            None => overlay::drawer_failed(),
        }
        return;
    }
    let Some(window) = frame::open_panel(ui, TITLE, rect, on) else {
        overlay::drawer_failed();
        return;
    };
    window::set_zoom(ui, window, ZOOM);
    let windows = ui.slot::<app::Windows>();
    windows.drawer = Some(window);
    windows.screens.push((window, app::drawer_screens()));
    *ui.slot::<Placed>() = Placed { rect, shown: false, topmost: true };
    pacer::frames(ui, window, true);
    pacer::frames(ui, window, false);
    clipboard::set_menu_words(ui, i18n::menu_words());
    app::with(ui, window, boot);
    match window::hwnd(ui, window) {
        Some(hwnd) => overlay::drawer_ready(hwnd),
        None => overlay::drawer_failed(),
    }
}

// Loads the settings, customization, mods switch and overlay status, then plants the overlay.
fn boot(cx: &mut Cx, screens: &mut Screens) {
    settings_store::hydrate(cx);
    customization_store::hydrate(cx, |_, _| {});
    mods_store::hydrate_master_enabled(cx);
    overlay_store::reload_status(cx);
    overlay_store::reload_config(cx);
    *app::overlay_app(screens) = OverlayApp::plant(cx);
}

// Removes the overlay's screens and closes the drawer window, doing nothing when it is not open.
pub(crate) fn close(ui: &mut Ui) {
    let Some(window) = drawer(ui) else {
        return;
    };
    app::with(ui, window, |cx, screens| {
        if let Some(gone) = app::overlay_app(screens).take() {
            gone.remove(cx);
        }
    });
    let windows = ui.slot::<app::Windows>();
    windows.drawer = None;
    windows.screens.retain(|(open, _)| *open != window);
    *ui.slot::<Placed>() = Placed::default();
    surface::close(ui, window);
}

// ------------ Placing, Showing And Hiding ------------
// The tracker's moves land here. Showing plays the drawer's way in; hiding snaps it back, holds every repeat and lets
// the image cache trim, so nothing is kept while the drawer is closed.

// Moves, shows or raises the drawer, keeping whatever the job does not name.
pub(crate) fn place(ui: &mut Ui, rect: Option<Px>, shown: Option<bool>, topmost: Option<bool>) {
    let Some(window) = drawer(ui) else {
        return;
    };
    let was = *ui.slot::<Placed>();
    let now = was.moved(rect, shown, topmost);
    *ui.slot::<Placed>() = now;
    surface::place(ui, window, now.rect, now.shown, now.topmost);
    turned(ui, window, was.shown, now.shown);
}

// Shows the drawer and lets the overlay play its way in.
pub(crate) fn show(ui: &mut Ui) {
    let Some(window) = drawer(ui) else {
        return;
    };
    let was = std::mem::replace(&mut ui.slot::<Placed>().shown, true);
    frame::show(ui, window, true);
    turned(ui, window, was, true);
}

// Hides the drawer and lets the overlay know it is gone.
pub(crate) fn hide(ui: &mut Ui) {
    let Some(window) = drawer(ui) else {
        return;
    };
    let was = std::mem::replace(&mut ui.slot::<Placed>().shown, false);
    frame::hide(ui, window);
    turned(ui, window, was, false);
}

// Tells the overlay the drawer was shown or hidden, pausing repeats and trimming images when hidden.
fn turned(ui: &mut Ui, window: WindowId, was: bool, now: bool) {
    if was == now {
        return;
    }
    app::with(ui, window, |cx, screens| {
        if let Some(scene) = cx.scene() {
            scene.pause_repeats(!now);
        }
        if let Some(drawer) = app::overlay_app(screens).as_mut() {
            drawer.shown(cx, now);
        }
    });
    if !now {
        image::trim_soon(ui);
    }
}

// Brings the drawer to the foreground, logging a warning when Windows refuses.
pub(crate) fn activate(ui: &mut Ui) {
    let Some(window) = drawer(ui) else {
        return;
    };
    if !frame::foreground(ui, window) {
        log::warn!("overlay: the drawer did not take the foreground, the game may keep the cursor");
    }
}

// ------------ The Window's Events ------------
// A resize re-lays the drawer and drops what floats over it; input, frames and activation go to its screens; the
// window's own close asks the backend to close the drawer, unless the launcher is quitting.

// Hands the drawer window's events to its screens and turns its close into a backend close.
fn on(ui: &mut Ui, window: WindowId, event: WindowEvent) {
    match event {
        WindowEvent::Resized | WindowEvent::Rescaled => app::with(ui, window, |cx, screens| screens.resized(cx)),
        WindowEvent::Input(input) => app::with(ui, window, |cx, screens| {
            screens.event(cx, &input);
        }),
        WindowEvent::Frame(now) => app::with(ui, window, |cx, screens| {
            screens.event(cx, &peebify_ui::event::Event::Frame(now));
        }),
        WindowEvent::Activated(on) => app::with(ui, window, |cx, screens| screens.activated(cx, on)),
        WindowEvent::Close => closed(),
        WindowEvent::Maximized(_) | WindowEvent::Moved => {}
    }
}

// Asks the backend to close the drawer, unless the launcher is quitting.
fn closed() {
    let Some(state) = super::host().and_then(|host| host.try_backend()) else {
        return;
    };
    if !state.window.is_quitting() {
        state.overlay.close_drawer(true);
    }
}

// ------------ Tests ------------
// A move that names only some of the place keeps the rest.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_move_keeps_what_it_does_not_name() {
        let first = Placed { rect: Px { x: 10, y: 20, w: 1920, h: 1080 }, shown: false, topmost: true };
        let wider = Px { x: 10, y: 20, w: 2560, h: 1440 };
        assert_eq!(first.moved(Some(wider), None, None), Placed { rect: wider, ..first });
        assert_eq!(first.moved(None, Some(true), Some(false)), Placed { shown: true, topmost: false, ..first });
        assert_eq!(first.moved(None, None, None), first);
        assert_eq!(Placed::default().rect, Px::default());
    }
}
