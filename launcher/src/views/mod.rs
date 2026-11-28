// ------------ Views ------------
// The launcher's own screens, drawn by the native kit: their start, the main window and its events, resting while
// a game runs, the crash dialog, and the entry every backend event takes on the UI thread.

#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used))]

pub mod app;
pub mod components;
pub mod data;
pub mod lib;
pub mod overlay;
pub mod store;
pub mod theme;

use std::sync::OnceLock;

use peebify_ui::frame::{self, MainSpec};
use peebify_ui::surface::WindowEvent;
use peebify_ui::thread::Ui;
use peebify_ui::window::{self, WindowId};
use peebify_ui::{clipboard, pacer, Px};
use serde_json::Value;

use crate::backend::overlay::DRAWER_LABEL;
use crate::backend::system::host::App;
use crate::backend::system::window_manager::native_window;
use lib::scale_transition::Phase;

const MAIN_LABEL: &str = "main";
const TITLE: &str = "Peebify Launcher";
pub(crate) const MIN_SIZE: (f32, f32) = (940.0, 560.0);
const APP_ICON: usize = 32512;
const UI_THREAD: &str = "native-ui";

static HOST: OnceLock<App> = OnceLock::new();

// Returns the backend handle the views were started with, or nothing before the start.
pub(crate) fn host() -> Option<&'static App> {
    HOST.get()
}

// ------------ Start ------------
// The backend handle for every call, the crash dialog, and one subscription that hands each backend event to the UI
// thread. The main window opens once the backend has placed it (`open_main`).

// Keeps the backend handle, installs the crash dialog and forwards backend events to the UI thread.
pub(crate) fn start(host: &App) {
    lib::rpc::set_app(host);
    let _ = HOST.set(host.clone());
    install_crash_dialog();
    host.subscribe(|event| {
        if !for_views(event.window) {
            return;
        }
        let name = event.name.to_string();
        let payload = event.payload.clone();
        crate::backend::system::native::post(move |ui| self::event(ui, &name, payload));
    });
}

// Tells whether an event is a broadcast or is meant for the main window or the drawer.
fn for_views(window: Option<&str>) -> bool {
    window.is_none_or(|label| label == MAIN_LABEL || label == DRAWER_LABEL)
}

// Routes a backend event to the views of the main window, or the drawer when no main window is open.
pub fn event(ui: &mut Ui, name: &str, payload: Value) {
    let windows = ui.slot::<app::Windows>();
    let Some(window) = windows.main.or(windows.drawer) else {
        return;
    };
    app::heard(ui, window, |cx, screens| lib::app_events::route(cx, screens, name, &payload));
}

// Returns the main window, or nothing while it is not open.
pub(crate) fn main_window(ui: &mut Ui) -> Option<WindowId> {
    ui.slot::<app::Windows>().main
}

// ------------ The Main Window ------------
// Opened hidden at the place and zoom the backend picked, with the app's icon; the pacer's line is made once so the
// first smooth scroll does not jump; then the first turn boots the views.

// Loads the app's icon from the exe's resources, or nothing when it is missing.
fn app_icon() -> Option<isize> {
    use windows_sys::Win32::UI::WindowsAndMessaging::LoadIconW;
    let module = unsafe { windows::Win32::System::LibraryLoader::GetModuleHandleW(None) }.ok()?;
    let icon = unsafe { LoadIconW(module.0, APP_ICON as *const u16) };
    (!icon.is_null()).then_some(icon as isize)
}

// Opens the main window hidden at the backend's place and zoom and boots its views, once only.
pub(crate) fn open_main(ui: &mut Ui, rect: Px, zoom: f32) {
    if main_window(ui).is_some() {
        return;
    }
    let spec = MainSpec { title: TITLE, rect, min: MIN_SIZE, icon: app_icon() };
    let Some(window) = frame::open_main(ui, &spec, on) else {
        log::error!("The native main window could not be opened.");
        return;
    };
    window::set_zoom(ui, window, zoom);
    if let Some(hwnd) = window::hwnd(ui, window) {
        native_window::set_hwnd(hwnd);
    }
    let windows = ui.slot::<app::Windows>();
    windows.main = Some(window);
    windows.screens.push((window, app::Screens::default()));
    pacer::frames(ui, window, true);
    pacer::frames(ui, window, false);
    clipboard::set_menu_words(ui, lib::i18n::menu_words());
    peebify_ui::devices::on_released(ui, lib::remote_image::forget);
    app::with(ui, window, app::boot);
}

// Hands the main window's events to its screens and tells the backend of moves, resizes and close.
fn on(ui: &mut Ui, window: WindowId, event: WindowEvent) {
    match event {
        WindowEvent::Resized | WindowEvent::Rescaled => {
            app::with(ui, window, |cx, screens| screens.resized(cx));
            if let Some(app) = host() {
                native_window::resized(app, event == WindowEvent::Rescaled);
            }
        }
        WindowEvent::Input(input) => app::with(ui, window, |cx, screens| {
            screens.event(cx, &input);
        }),
        WindowEvent::Frame(now) => app::with(ui, window, |cx, screens| {
            screens.event(cx, &peebify_ui::event::Event::Frame(now));
        }),
        WindowEvent::Activated(on) => {
            native_window::activated();
            app::with(ui, window, |cx, screens| screens.activated(cx, on));
        }
        WindowEvent::Maximized(maximized) => {
            app::with(ui, window, |cx, _| store::ui_store::maximized_changed(cx.stores, maximized));
        }
        WindowEvent::Moved => {
            if let Some(app) = host() {
                native_window::moved(app);
            }
        }
        WindowEvent::Close => {
            if let Some(app) = host() {
                native_window::close_requested(app);
            }
        }
    }
}

// Hands one phase of the Interface size transition to the main window's screens.
pub(crate) fn rescale(ui: &mut Ui, phase: Phase) {
    if let Some(main) = main_window(ui) {
        app::with(ui, main, |cx, screens| screens.rescale(cx, phase));
    }
}

// Lets the views get ready for a return from a game, then shows the window if they did not take that job.
pub(crate) fn returning(ui: &mut Ui, held: bool, show: Box<dyn FnOnce()>) {
    let kept = std::rc::Rc::new(std::cell::Cell::new(Some(show)));
    if let Some(main) = main_window(ui) {
        let lent = kept.clone();
        app::with(ui, main, move |cx, screens| lib::page_preload::returning(cx, screens, held, lent));
    }
    if let Some(show) = kept.take() {
        show();
    }
}

// Lets the views rest while a game runs and drops spare images and device resources.
pub(crate) fn rest(ui: &mut Ui) {
    if let Some(main) = main_window(ui) {
        app::with(ui, main, |cx, screens| screens.rest(cx));
    }
    peebify_ui::image::drop_spares(ui);
    lib::remote_image::forget(ui);
    peebify_ui::devices::rest(ui);
}

// ------------ Crash Dialog ------------
// Release builds abort on a panic, so a crash cannot be drawn in the window and gets a system dialog instead.
// A panic on the UI thread also asks the main thread to end the launcher.

// Adds a panic hook that flushes the log and shows the crash dialog, ending the launcher on a UI panic.
fn install_crash_dialog() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        previous(info);
        crate::backend::system::logger::flush();
        let ui_thread = std::thread::current().name() == Some(UI_THREAD);
        if ui_thread || cfg!(panic = "abort") {
            crash_dialog();
        }
        if ui_thread {
            crate::backend::system::native::request_exit(1);
        }
    }));
}

// Shows the crash dialog until it is dismissed, opening the logs folder or restarting the launcher.
fn crash_dialog() {
    use rfd::{MessageButtons, MessageDialog, MessageDialogResult, MessageLevel};
    let (logs, restart) = (lib::i18n::t("common.openLogsFolder"), lib::i18n::t("layout.autoRestart.restartNow"));
    loop {
        let shown = MessageDialog::new()
            .set_title(lib::i18n::t("crash.title"))
            .set_description(lib::i18n::t("crash.body"))
            .set_level(MessageLevel::Error)
            .set_buttons(MessageButtons::OkCancelCustom(logs.clone(), restart.clone()))
            .show();
        match shown {
            MessageDialogResult::Custom(choice) if choice == logs => {
                if let Some(app) = host() {
                    let _ = crate::backend::system::host::runtime().block_on(crate::backend::dispatch(
                        app,
                        "open-logs-folder",
                        &[],
                    ));
                }
            }
            MessageDialogResult::Custom(choice) if choice == restart => {
                crate::backend::system::instance::release();
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).spawn();
                }
                return;
            }
            _ => return,
        }
    }
}

// ------------ Tests ------------
// Search the views' own sources, every folder down: above its tests, no file may name the old web shell or unwrap a
// result. Events sent to one window reach the views only when it is the main one or the drawer.

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::for_views;

    fn collect(folder: &Path, found: &mut Vec<(PathBuf, String)>) {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect(&path, found);
                continue;
            }
            let rust = path.extension().is_some_and(|ext| ext == "rs");
            if rust && path.file_name().is_some_and(|name| name != "tests.rs") {
                let text = std::fs::read_to_string(&path).unwrap();
                found.push((path, text));
            }
        }
    }

    fn sources() -> Vec<(PathBuf, String)> {
        let mut found = Vec::new();
        collect(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("views"), &mut found);
        assert!(found.len() >= 30, "the views folder was not found");
        found
    }

    fn above_tests(text: &str) -> &str {
        let mut at = 0;
        for line in text.split_inclusive('\n') {
            let trimmed = line.trim();
            if trimmed.starts_with("// ------------ ") && trimmed.ends_with("Tests ------------") {
                return &text[..at];
            }
            at += line.len();
        }
        text
    }

    #[test]
    fn the_views_name_no_tauri() {
        for (path, text) in sources() {
            let code = above_tests(&text);
            for word in code.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                assert!(!word.to_ascii_lowercase().starts_with("tauri"), "{} names {word}", path.display());
            }
        }
    }

    #[test]
    fn the_views_never_unwrap_outside_their_tests() {
        for (path, text) in sources() {
            let code = above_tests(&text);
            for banned in [".unwrap()", ".expect("] {
                assert!(!code.contains(banned), "{} calls {banned} outside its tests", path.display());
            }
        }
    }

    #[test]
    fn only_broadcasts_and_events_for_the_main_window_or_the_drawer_reach_the_views() {
        assert!(for_views(None));
        assert!(for_views(Some("main")));
        assert!(for_views(Some("overlay")));
        assert!(!for_views(Some("overlay-hud")));
        assert!(!for_views(Some("")));
    }

    #[test]
    fn the_main_window_keeps_the_web_windows_least_size() {
        assert_eq!(super::MIN_SIZE, (940.0, 560.0));
        assert_eq!(super::APP_ICON, 32512);
    }
}
