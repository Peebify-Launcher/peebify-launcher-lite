#![recursion_limit = "256"]

// ------------ Launcher Entry Point ------------
// Where the launcher boots. Sets up logging and the startup crash dialog, keeps a single copy running, starts the
// native UI thread, builds the backend state and its background jobs, then waits for the exit and runs it. Windows only.

#[cfg(not(windows))]
compile_error!("Peebify Launcher only builds for Windows");

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{json, Value};

mod backend;
pub mod views;

use backend::BackendState;
use backend::system::host::App;

struct ShellLogger;

impl log::Log for ShellLogger {
    // Lets through every log record at debug level or more urgent.
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        metadata.level() <= log::Level::Debug
    }

    // Writes the launcher's own records to the log file, and other crates' only from warnings up.
    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let target = record.target();
        let ours = target.starts_with("peebify_launcher_lib") || target.starts_with("peebify_ui");
        if cfg!(debug_assertions) && (record.level() <= log::Level::Info || ours) {
            eprintln!("[{} {}] {}", record.level(), record.target(), record.args());
        }
        if ours {
            backend::system::logger::append(record.level().as_str(), &record.args().to_string());
        } else if record.level() <= log::Level::Warn {
            backend::system::logger::append(
                record.level().as_str(),
                &format!("[{}] {}", record.target(), record.args()),
            );
        }
    }

    // Does nothing, since every record is written to the log file as it comes.
    fn flush(&self) {}
}

static SHELL_LOGGER: ShellLogger = ShellLogger;

const MAX_DIALOG_DETAIL_CHARS: usize = 600;
const NATIVE_SHUTDOWN_WAIT: std::time::Duration = std::time::Duration::from_millis(500);

static STARTUP_FAILURE_DIALOG: AtomicBool = AtomicBool::new(false);

// Tells whether the launcher was started only to quit so an update can replace it.
fn quit_for_update_requested() -> bool {
    std::env::args().any(|a| a == backend::system::platform::QUIT_FOR_UPDATE_FLAG)
}

// ------------ Startup Failure ------------
// A start that cannot finish shows one Windows message box, with the first part of what went wrong, and exits.

// Builds the startup failure message, adding the first part of the detail when there is one.
fn startup_failure_text(detail: &str) -> String {
    let mut text = views::text::t("crash.startFailed");
    let detail: String = detail.trim().chars().take(MAX_DIALOG_DETAIL_CHARS).collect();
    if !detail.is_empty() {
        text.push_str("\n\n");
        text.push_str(&views::text::tv("crash.startDetails", &[("detail", views::text::Arg::Text(detail))]));
    }
    text
}

// Shows the startup failure in a Windows message box and waits until the user closes it.
fn show_startup_failure(text: String) {
    fn message_box(text: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
        };
        use peebify_helpers::common::wide;
        let body = wide(text);
        let title = wide("Peebify Launcher");
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                body.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR | MB_SETFOREGROUND | MB_TOPMOST,
            );
        }
    }
    let fallback = text.clone();
    match std::thread::Builder::new()
        .name("startup-failure".to_string())
        .spawn(move || message_box(&text))
    {
        Ok(handle) => {
            let _ = handle.join();
        }
        Err(_) => message_box(&fallback),
    }
}

// Logs why the start failed, shows the failure message box and exits the process.
fn fail_to_start(detail: &str) -> ! {
    log::error!("startup: {detail}");
    STARTUP_FAILURE_DIALOG.store(false, Ordering::SeqCst);
    show_startup_failure(startup_failure_text(detail));
    backend::system::logger::end_session("startup failure");
    std::process::exit(1);
}

// Logs each panic with its place and backtrace, and shows the failure box when it is fatal at startup.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown location".to_string());

        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic with a non-string payload".to_string());

        let thread = std::thread::current();
        let thread_name = thread.name().unwrap_or("unnamed").to_string();

        backend::system::logger::append(
            "crash",
            &format!(
                "panic in thread '{thread_name}' at {location}: {message}\n{}",
                std::backtrace::Backtrace::force_capture()
            ),
        );

        let fatal = cfg!(panic = "abort") || thread_name == "main";
        if fatal && STARTUP_FAILURE_DIALOG.swap(false, Ordering::SeqCst) {
            show_startup_failure(startup_failure_text(&message));
        }

        previous(info);
    }));
}

// ------------ Run ------------
// The main thread starts everything, then sleeps until something asks the launcher to end, and runs the exit once.

// Boots the launcher, waits on the main thread until something asks it to end, and then runs the exit.
pub fn run() {
    backend::system::logger::mark_boot();
    if log::set_logger(&SHELL_LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
    install_panic_hook();

    #[cfg(debug_assertions)]
    if views::snapshot::wanted() {
        views::snapshot::run();
    }

    if !backend::debug_quiet_run() {
        claim_the_single_copy();
    }

    STARTUP_FAILURE_DIALOG.store(true, Ordering::SeqCst);
    let host = App::new();
    backend::system::host::start(&host);
    if !backend::system::host::up() {
        fail_to_start("the native UI thread did not start");
    }

    backend::system::host::resource_dir();
    backend::system::platform::register_app_id();
    backend::system::platform::refresh_throttle();
    backend::system::platform::watch_suspend_resume();

    let Some(user_data) = backend::system::host::user_data_dir(backend::system::host::roaming_app_data()) else {
        fail_to_start("could not resolve data dir");
    };
    host.set_backend(BackendState::init(&host, user_data));
    let state = host.backend();
    backend::system::platform::serve_early_start(&host);

    state.window.restore_window_state();
    state.window.log_display_environment();

    backend::system::updater::begin_startup_update_gate(&host);
    start_background_jobs(&host, state);
    backend::system::platform::launch_at_start(&host);

    STARTUP_FAILURE_DIALOG.store(false, Ordering::SeqCst);
    log::info!("startup: setup done at {} ms", backend::system::logger::since_boot_ms());

    let code = backend::system::host::wait_for_exit();
    exit(&host, code);
}

// Exits when another copy runs, after passing it the start, or when only asked to quit for an update.
fn claim_the_single_copy() {
    match backend::system::platform::claim() {
        backend::system::platform::Claim::Second => {
            backend::system::platform::forward();
            std::process::exit(0);
        }
        backend::system::platform::Claim::First if quit_for_update_requested() => {
            backend::system::process::release_bound_helpers();
            std::process::exit(0);
        }
        backend::system::platform::Claim::First => {}
    }
}

// Starts the background jobs, the installed path checks, the saved queue's restore and the API config refresh.
fn start_background_jobs(host: &App, state: &BackendState) {
    {
        let wallpaper = state.wallpaper.clone();
        backend::system::host::spawn_blocking(move || {
            wallpaper.load_from_disk();
            wallpaper.start();
        });
        backend::mods::xxmi::boot(host);
        backend::system::host::spawn_blocking(backend::system::platform::register_launch_link);
        state.game_updater.start();
        state.game.resume_open_sessions();
        let app = host.clone();
        backend::system::host::spawn_blocking(move || backend::system::platform::heal_startup_registration(&app));
        backend::system::remote_config::start(host);
        backend::system::http::start_monitoring(host);
        backend::system::updater::start(host);
        backend::system::window::start_cover_watch(host);
        backend::system::window::start_display_watch(host);
    }

    {
        let config = state.config.clone();
        let app = host.clone();
        backend::system::host::spawn(async move {
            let game_paths = |config: &backend::system::config::LauncherConfig| -> Vec<Value> {
                backend::library::game_profiles::GAME_IDS
                    .iter()
                    .map(|id| config.get(&format!("games.{id}.gamePath")))
                    .collect()
            };
            let paths_before = game_paths(&config);
            let had_moves = backend::library::game_profiles::GAME_IDS.iter().any(|id| {
                config.get(&format!("games.{id}.pendingMove")).is_object()
            });
            let sanitizing = config.clone();
            let sanitized = backend::system::host::spawn_blocking(move || {
                sanitizing.sanitize_installed_paths_deferred()
            })
            .await
            .unwrap_or(false);
            let adopted =
                backend::downloads::commands::adopt_default_location_installs(&app).await;
            let resanitized = had_moves && {
                let sanitizing = config.clone();
                backend::system::host::spawn_blocking(move || {
                    sanitizing.sanitize_installed_paths_deferred()
                })
                .await
                .unwrap_or(false)
            };
            let paths_changed =
                sanitized || resanitized || game_paths(&config) != paths_before;
            if !adopted.is_empty() || paths_changed {
                backend::system::window::wait_for_renderer(&app).await;
                let _ = app.emit("games-detected", json!({ "gameIds": adopted }));
            }
            backend::downloads::commands::restore_saved_queue(&app).await;
        });
    }

    {
        let api_config = state.api_config.clone();
        let app = host.clone();
        backend::system::host::spawn(async move {
            api_config.start_periodic_refresh(app.clone());
            if !backend::system::remote_config::peebify_content_on(&app) {
                return;
            }
            if let Err(e) = api_config.initialize().await {
                log::warn!(
                    "API config bootstrap failed (news and wallpaper slogans may be unavailable): {e}"
                );
            }
        });
    }
}

// Flushes the state, stops helpers and the native UI, relaunches if wanted and ends the process.
fn exit(host: &App, code: i32) -> ! {
    backend::system::host::begin_exit();
    if let Some(state) = host.try_backend() {
        state.window.finish_recording_before_exit();
        state.shaders.on_exit();
        state.config.flush();
    }
    backend::system::tray::flush();
    backend::library::discord::shutdown();
    backend::system::process::release_bound_helpers();
    backend::system::host::shutdown(NATIVE_SHUTDOWN_WAIT);
    backend::system::logger::end_session("exit");
    backend::system::host::relaunch_if_wanted();
    std::process::exit(code);
}

// ------------ Launcher Entry Tests ------------
// The startup failure text, the folder the data lives under, and the DPI awareness.

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn startup_failure_text_adds_the_detail_only_when_there_is_one() {
        let plain = startup_failure_text("");
        assert_eq!(plain, "Peebify couldn't start. If this keeps happening, run the Peebify installer again.");
        assert_eq!(startup_failure_text("  "), plain);

        let data = startup_failure_text("could not resolve data dir");
        assert_eq!(data, format!("{plain}\n\nDetails: could not resolve data dir"));

        let long = startup_failure_text(&"x".repeat(2000));
        let detail = long.split("Details: ").nth(1).unwrap();
        assert_eq!(detail.chars().count(), MAX_DIALOG_DETAIL_CHARS);
    }

    #[test]
    fn the_user_data_folder_is_where_it_was_before_setup() {
        assert_eq!(
            backend::system::host::user_data_dir(backend::system::host::roaming_app_data())
                .map(PathBuf::into_os_string),
            backend::user_data_dir_before_setup().map(PathBuf::into_os_string)
        );
    }

    #[test]
    fn the_launcher_manifest_asks_for_per_monitor_v2_awareness() {
        let manifest = include_str!("../windows-app.manifest");
        let settings = manifest.split_once("<windowsSettings").unwrap().1.split_once("</windowsSettings>").unwrap().0;
        assert!(settings.contains("<ws2005:dpiAware>true/pm</ws2005:dpiAware>"));
        assert!(settings.contains("<ws2016:dpiAwareness>PerMonitorV2, PerMonitor</ws2016:dpiAwareness>"));
    }

    #[test]
    fn a_test_exe_runs_per_monitor_v2_aware() {
        #[link(name = "user32")]
        extern "system" {
            fn GetThreadDpiAwarenessContext() -> isize;
            fn AreDpiAwarenessContextsEqual(first: isize, second: isize) -> i32;
        }
        const PER_MONITOR_V2: isize = -4;
        let same = unsafe { AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), PER_MONITOR_V2) };
        assert_ne!(same, 0);
    }
}
