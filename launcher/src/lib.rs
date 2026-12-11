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

// Logs and saves each panic with its place and backtrace, and shows the failure box when it is fatal at startup.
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

        let backtrace = std::backtrace::Backtrace::force_capture().to_string();
        backend::system::logger::append(
            "crash",
            &format!("panic in thread '{thread_name}' at {location}: {message}\n{backtrace}"),
        );
        backend::system::remote_config::record_crash(&thread_name, &location, &message, &backtrace);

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

// Exits when another copy runs, after passing it the start, when only asked to quit for an update, or to roll back.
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
    if hand_over_failed_update() {
        backend::system::process::release_bound_helpers();
        std::process::exit(0);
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
        backend::system::remote_config::start_check_ins(host);
        backend::system::remote_config::start_endpoints(host);
        backend::system::http::start_monitoring(host);
        backend::system::updater::start(host);
        watch_update_trial(host);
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
        if code == 0 && (state.window.renderer_signaled() || state.window.tray_active()) {
            end_update_trial();
        }
    }
    backend::system::tray::flush();
    backend::library::discord::shutdown();
    backend::system::process::release_bound_helpers();
    backend::system::host::shutdown(NATIVE_SHUTDOWN_WAIT);
    backend::system::logger::end_session("exit");
    backend::system::host::relaunch_if_wanted();
    std::process::exit(code);
}

// ------------ Update On Trial ------------
// Setup keeps .backup after an update until the new version has been up for a minute. Each start counts; after two
// starts that never got there, the next one hands over to setup with --failed-update, which puts the old one back.

const AFTER_RECOVERY_FLAG: &str = "--after-recovery";
const FAILED_UPDATE_FLAG: &str = "--failed-update";
const UPDATE_TRIAL_NAME: &str = ".update-trial.json";
const UPDATE_STATE_NAME: &str = ".update-state.json";
const UPDATE_BACKUP_DIR: &str = ".backup";
const SETUP_STUB_NAME: &str = "uninstall.exe";
const RECOVER_RUN_PREFIX: &str = "peebify-recover";
const SETUP_RUNNING_MUTEX: &str = r"Local\PeebifyLauncherSetup";
const UNINSTALL_RUN_EXE: &str = "peebify-uninstall.exe";
const TRIAL_STARTS: u32 = 2;
const HEALTHY_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateTrial {
    from: String,
    to: String,
    starts: u32,
    #[serde(default)]
    healthy: bool,
}

#[derive(Debug, PartialEq)]
enum TrialStep {
    Nothing,
    Drop,
    Count,
    RollBack,
}

// Picks what this start does about an update on trial: nothing, drop a stale trial, count the start or roll back.
fn trial_step(trial: &UpdateTrial, version: &str, backup: bool, state_file: bool, after_recovery: bool) -> TrialStep {
    if state_file || after_recovery {
        TrialStep::Nothing
    } else if trial.healthy || trial.to != version || !backup {
        TrialStep::Drop
    } else if trial.starts >= TRIAL_STARTS {
        TrialStep::RollBack
    } else {
        TrialStep::Count
    }
}

// Tells whether setup or its uninstall copy is running, answering yes when it cannot tell.
fn setup_running() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_FILE_NOT_FOUND};
    use windows_sys::Win32::System::Threading::{OpenMutexW, SYNCHRONIZATION_SYNCHRONIZE};
    let name = peebify_helpers::common::wide(SETUP_RUNNING_MUTEX);
    let handle = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
    if !handle.is_null() {
        unsafe { CloseHandle(handle) };
        return true;
    }
    if unsafe { GetLastError() } != ERROR_FILE_NOT_FOUND {
        return true;
    }
    backend::system::process::snapshot_processes()
        .is_none_or(|processes| processes.iter().any(|(name, _)| name == UNINSTALL_RUN_EXE))
}

// Returns the folder the running launcher exe is in.
fn exe_dir() -> Option<std::path::PathBuf> {
    std::env::current_exe().ok().and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
}

// Reads the update trial record beside the exe, deleting one that cannot be read.
fn read_trial(dir: &std::path::Path) -> Option<UpdateTrial> {
    let path = dir.join(UPDATE_TRIAL_NAME);
    let bytes = std::fs::read(&path).ok()?;
    let trial = serde_json::from_slice(&bytes).ok();
    if trial.is_none() {
        let _ = std::fs::remove_file(&path);
    }
    trial
}

// Copies setup's stub from the install folder into a fresh temp run folder, so the rollback can replace the original.
fn copy_recover_stub(dir: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |age| age.as_nanos());
    let run_dir = std::env::temp_dir().join(format!("{RECOVER_RUN_PREFIX}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&run_dir)?;
    let stub = run_dir.join(SETUP_STUB_NAME);
    if let Err(e) = std::fs::copy(dir.join(SETUP_STUB_NAME), &stub) {
        let _ = std::fs::remove_dir_all(&run_dir);
        return Err(e);
    }
    Ok(stub)
}

// Counts this start of an updated version on trial and hands one that keeps failing to setup, telling whether it did.
fn hand_over_failed_update() -> bool {
    let Some(dir) = exe_dir() else {
        return false;
    };
    let Some(mut trial) = read_trial(&dir) else {
        return false;
    };
    let trial_path = dir.join(UPDATE_TRIAL_NAME);
    let backup = dir.join(UPDATE_BACKUP_DIR);
    let after_recovery = std::env::args().any(|a| a == AFTER_RECOVERY_FLAG);
    let state_file = dir.join(UPDATE_STATE_NAME).is_file();
    let step = trial_step(&trial, backend::system::host::VERSION, backup.is_dir(), state_file, after_recovery);
    if step == TrialStep::Drop {
        drop_trial(&dir);
        return false;
    }
    if step == TrialStep::Nothing {
        return false;
    }
    trial.starts = trial.starts.saturating_add(1);
    if let Err(e) = serde_json::to_vec(&trial).map_err(|e| e.to_string()).and_then(|bytes| {
        backend::system::fs_util::write_atomic(&trial_path, &bytes)
    }) {
        log::warn!("startup: could not count this start of v{} on trial: {e}", trial.to);
    }
    if step == TrialStep::Count {
        log::info!("startup: v{} is on trial after the update from v{}, start {}", trial.to, trial.from, trial.starts);
        return false;
    }
    let note = format!(
        "v{} did not start cleanly {} times after the update from v{}, handing it to setup to roll back",
        trial.to,
        trial.starts - 1,
        trial.from
    );
    log::error!("startup: {note}");
    if trial.starts == TRIAL_STARTS + 1 {
        backend::system::logger::append("crash", &note);
    }
    let stub = match copy_recover_stub(&dir) {
        Ok(stub) => stub,
        Err(e) => {
            log::warn!("startup: setup could not be copied to roll back the update: {e}");
            return false;
        }
    };
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    let started = std::process::Command::new(&stub)
        .args(["--recover", FAILED_UPDATE_FLAG, "--pid", &std::process::id().to_string(), "--install-dir"])
        .arg(&dir)
        .creation_flags(DETACHED_PROCESS)
        .current_dir(stub.parent().unwrap_or(&dir))
        .spawn();
    match started {
        Ok(_) => true,
        Err(e) => {
            log::warn!("startup: setup could not start to roll back the update: {e}");
            if let Some(run_dir) = stub.parent() {
                let _ = std::fs::remove_dir_all(run_dir);
            }
            false
        }
    }
}

// Ends this version's update trial once the window or tray has been up for a minute.
fn watch_update_trial(host: &App) {
    if !exe_dir().is_some_and(|dir| dir.join(UPDATE_TRIAL_NAME).is_file()) {
        return;
    }
    let app = host.clone();
    backend::system::host::spawn(async move {
        while !app.try_backend().is_some_and(|s| s.window.renderer_signaled() || s.window.tray_active()) {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }
        tokio::time::sleep(HEALTHY_AFTER).await;
        let _ = backend::system::host::spawn_blocking(end_update_trial).await;
    });
}

// Marks this version healthy, then deletes its trial record and the kept backup.
fn end_update_trial() {
    let Some(dir) = exe_dir() else {
        return;
    };
    let Some(mut trial) = read_trial(&dir).filter(|trial| trial.to == backend::system::host::VERSION) else {
        return;
    };
    if !trial.healthy {
        trial.healthy = true;
        if let Ok(bytes) = serde_json::to_vec(&trial) {
            let _ = backend::system::fs_util::write_atomic(&dir.join(UPDATE_TRIAL_NAME), &bytes);
        }
    }
    drop_trial(&dir);
    log::info!("update: v{} started cleanly after the update from v{}", trial.to, trial.from);
}

// Deletes the kept backup when no setup needs it, then the trial record once the backup is gone.
fn drop_trial(dir: &std::path::Path) {
    let backup = dir.join(UPDATE_BACKUP_DIR);
    if backup.is_dir() && !dir.join(UPDATE_STATE_NAME).exists() && !setup_running() {
        let _ = std::fs::remove_dir_all(&backup);
    }
    if !backup.exists() {
        let _ = std::fs::remove_file(dir.join(UPDATE_TRIAL_NAME));
    }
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

    #[test]
    fn an_update_on_trial_counts_two_starts_then_rolls_back() {
        let trial = |to: &str, starts: u32| UpdateTrial { from: "1.0.0".into(), to: to.into(), starts, healthy: false };
        assert_eq!(trial_step(&trial("2.0.0", 0), "2.0.0", true, false, false), TrialStep::Count);
        assert_eq!(trial_step(&trial("2.0.0", 1), "2.0.0", true, false, false), TrialStep::Count);
        assert_eq!(trial_step(&trial("2.0.0", 2), "2.0.0", true, false, false), TrialStep::RollBack);
        assert_eq!(trial_step(&trial("2.0.0", 5), "2.0.0", true, false, true), TrialStep::Nothing);
        assert_eq!(trial_step(&trial("2.0.0", 5), "2.0.0", true, true, false), TrialStep::Nothing);
        assert_eq!(trial_step(&trial("2.0.0", 0), "1.0.0", true, false, false), TrialStep::Drop);
        assert_eq!(trial_step(&trial("2.0.0", 0), "2.0.0", false, false, false), TrialStep::Drop);
        let healthy = UpdateTrial { healthy: true, ..trial("2.0.0", 2) };
        assert_eq!(trial_step(&healthy, "2.0.0", true, false, false), TrialStep::Drop);
    }

    #[test]
    fn the_rollback_names_match_setup() {
        let consts = include_str!("../../installer/src/consts.rs");
        assert!(consts.contains(&format!("pub const UPDATE_TRIAL_NAME: &str = \"{UPDATE_TRIAL_NAME}\";")));
        assert!(consts.contains(&format!("pub const UPDATE_STATE_NAME: &str = \"{UPDATE_STATE_NAME}\";")));
        assert!(consts.contains(&format!("pub const BACKUP_DIR_NAME: &str = \"{UPDATE_BACKUP_DIR}\";")));
        assert!(consts.contains(&format!("pub const UNINSTALLER_NAME: &str = \"{SETUP_STUB_NAME}\";")));
        let win = include_str!("../../installer/src/win.rs");
        assert!(win.contains(&format!("HSTRING::from(r\"{SETUP_RUNNING_MUTEX}\")")));
        let install = include_str!("../../installer/src/install.rs");
        let prefix = UNINSTALL_RUN_EXE.strip_suffix(".exe").unwrap();
        assert!(install.contains(&format!("const UNINSTALL_RUN_PREFIX: &str = \"{prefix}\";")));
    }
}
