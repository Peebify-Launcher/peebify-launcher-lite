// ------------ Windows Platform ------------
// Thin wrappers over Windows: toast notifications and the app identity behind them, the Run registry entry that starts
// the launcher at sign in, and the power settings that keep transfers fast and the PC awake.

use std::sync::atomic::{AtomicI64, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Once, OnceLock};

use parking_lot::Mutex;
use serde_json::Value;
use windows_sys::Win32::System::Power::{
    PowerRegisterSuspendResumeNotification, DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND,
};

use crate::backend::now_ms;
use super::host::App;

// ------------ System Notifications ------------
// Shows Windows toast notifications, but only when the launcher is in the background and the player has turned
// them on. Also registers the app's identity with Windows so the toast shows the Peebify name and icon.

// Shows a Windows toast when notifications are on and the launcher window is not focused.
pub fn notify_if_backgrounded(app: &App, title: &str, body: &str) {
    let enabled = matches!(
        app.backend()
            .config
            .get("behavior.osNotifications"),
        Value::Bool(true)
    );
    if !enabled {
        log::debug!("[os-notify] Skipped \"{title}\": system notifications are off");
        return;
    }

    if let Some(view) = super::window_manager::main_view() {
        let visible = view.visible.unwrap_or(true);
        let minimized = view.minimized.unwrap_or(false);
        let focused = view.focused.unwrap_or(false);
        if visible && !minimized && focused {
            log::debug!("[os-notify] Skipped \"{title}\": the launcher window is focused");
            return;
        }
    }

    if let Err(e) = show(app, title, body) {
        log::warn!("[os-notify] Failed to show system notification \"{title}\": {e}");
    }
}

// Escapes a text so it is safe inside the toast's XML.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

// Builds the toast XML with an escaped title and body.
fn toast_xml(title: &str, body: &str) -> String {
    format!(
        "<toast duration=\"short\"><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        escaped(title),
        escaped(body)
    )
}

// Shows a toast under the launcher's app identity that brings the window back when clicked.
fn show(app: &App, title: &str, body: &str) -> Result<(), String> {
    use windows::core::HSTRING;
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};

    let app = app.clone();
    let shown = || -> windows::core::Result<()> {
        let xml = XmlDocument::new()?;
        xml.LoadXml(&HSTRING::from(toast_xml(title, body)))?;
        let toast = ToastNotification::CreateToastNotification(&xml)?;
        toast.Activated(&TypedEventHandler::new(move |_, _| {
            if let Some(state) = app.try_backend() {
                state.window.show_window();
            }
            Ok(())
        }))?;
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?.Show(&toast)
    };
    shown().map_err(|e| e.to_string())
}

pub const AUMID: &str = "com.peebify.launcher";

const DISPLAY_NAME: &str = "Peebify Launcher";

// Finds the app icon beside the exe or in the source tree, or None when neither has it.
pub fn icon_path() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;

    let installed = dir.join("icons").join("app.png");
    if installed.exists() {
        return Some(installed);
    }

    let dev = dir.parent()?.parent()?.join("launcher/assets/icons/app.png");
    dev.exists().then_some(dev)
}

// Writes the app identity's name and icon to the registry so toasts show them.
fn describe_to_shell() -> std::io::Result<()> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let (key, _) = RegKey::predef(HKEY_CURRENT_USER)
        .create_subkey(format!(r"Software\Classes\AppUserModelId\{AUMID}"))?;
    key.set_value("DisplayName", &DISPLAY_NAME)?;
    key.set_value("ShowInSettings", &1u32)?;

    match icon_path() {
        Some(icon) => key.set_value("IconUri", &icon.as_os_str())?,
        None => log::warn!("[aumid] app.png not found; toasts will show no icon"),
    }
    Ok(())
}

// Registers the launcher's app identity with Windows and sets it for this process.
pub fn register_app_id() {
    use windows_sys::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;

    if let Err(e) = describe_to_shell() {
        log::warn!("[aumid] could not describe {AUMID} to the shell: {e}");
    }

    let hr = unsafe { SetCurrentProcessExplicitAppUserModelID(peebify_helpers::common::wide(AUMID).as_ptr()) };
    if hr < 0 {
        log::warn!("[aumid] SetCurrentProcessExplicitAppUserModelID failed: 0x{hr:08X}");
    } else {
        log::info!("[aumid] process identity set to {AUMID}");
    }
}

// ------------ Windows Startup ------------
// Adds or removes the launcher from Windows sign in through the Run registry key, clears the flag Windows keeps
// when someone turned it off in Startup Apps, and mends the entry at startup. Boot launches are marked with --from-boot.

const APP_NAME: &str = "PeebifyLauncher";
const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const STARTUP_APPROVED_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

static BOOT_LAUNCH: OnceLock<bool> = OnceLock::new();

// Tells whether this run was started at Windows sign in, worked out once.
pub fn is_boot_launch() -> bool {
    *BOOT_LAUNCH.get_or_init(|| std::env::args().any(|a| a == "--from-boot"))
}

pub type StartupNote = Option<String>;

// Tells whether a Startup Apps approval value marks the launcher as turned off.
fn approval_disables(bytes: &[u8]) -> bool {
    bytes.first().is_some_and(|b| b & 1 == 1)
}

// Returns the current user's registry root.
fn hkcu() -> winreg::RegKey {
    winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
}

// Removes the launcher's value under a registry key, telling whether there was one.
fn delete_app_value(subkey: &str) -> std::io::Result<bool> {
    use std::io::ErrorKind::NotFound;

    let key = match hkcu().open_subkey_with_flags(subkey, winreg::enums::KEY_SET_VALUE) {
        Ok(key) => key,
        Err(e) if e.kind() == NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    match key.delete_value(APP_NAME) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

// Tells whether the launcher is turned off in the Windows Startup Apps settings.
fn disabled_in_startup_apps() -> bool {
    hkcu()
        .open_subkey(STARTUP_APPROVED_SUBKEY)
        .and_then(|key| key.get_raw_value(APP_NAME))
        .is_ok_and(|value| approval_disables(&value.bytes))
}

// Returns the command that starts this exe at sign in, marked with the boot flag.
fn boot_command() -> Result<String, String> {
    let exe =
        std::env::current_exe().map_err(|e| format!("could not resolve launcher path: {e}"))?;
    Ok(format!("\"{}\" --from-boot", exe.to_string_lossy()))
}

// Writes the launcher's command to the Run registry key.
fn write_run_value(command: &str) -> Result<(), String> {
    hkcu()
        .create_subkey(RUN_SUBKEY)
        .and_then(|(key, _)| key.set_value(APP_NAME, &command))
        .map_err(|e| format!("could not write the Windows sign in entry: {e}"))
}

// Reads the start-on-boot command registered for the launcher, if any.
fn registered_boot_command() -> Option<String> {
    hkcu().open_subkey(RUN_SUBKEY).ok()?.get_value::<String, _>(APP_NAME).ok()
}

// Fixes the start-on-boot entry when it drifted, or turns the switch off when Windows disabled it.
pub fn heal_startup_registration(app: &App) {
    let config = app.backend().config.clone();
    if cfg!(debug_assertions) || config.get("behavior.startOnBoot") != Value::Bool(true) {
        return;
    }
    if disabled_in_startup_apps() {
        log::info!(
            "[startup] {APP_NAME} is turned off in Windows startup apps, so it will not start at \
             sign in; turning the switch off to match"
        );
        config.set("behavior.startOnBoot", Value::Bool(false));
        let _ = app.emit("settings-changed", serde_json::json!({ "key": "behavior.startOnBoot", "value": false }));
        return;
    }
    let Ok(expected) = boot_command() else {
        return;
    };
    if registered_boot_command().as_deref() == Some(expected.as_str()) {
        return;
    }
    match write_run_value(&expected) {
        Ok(()) => log::info!("[startup] re-registered start-on-boot as {expected}"),
        Err(e) => log::warn!("[startup] failed to heal start-on-boot registration: {e}"),
    }
}

// Adds or removes the launcher from Windows sign in, returning a note when Startup Apps still blocks it.
pub async fn manage_windows_startup(enable: bool) -> Result<StartupNote, String> {
    if enable {
        write_run_value(&boot_command()?)?;
        if !disabled_in_startup_apps() {
            return Ok(None);
        }
        return Ok(match delete_app_value(STARTUP_APPROVED_SUBKEY) {
            Ok(_) => {
                log::info!(
                    "[startup] cleared the disabled flag Windows startup apps kept for {APP_NAME}"
                );
                None
            }
            Err(e) => {
                log::warn!("[startup] could not clear the Windows startup apps flag: {e}");
                Some(
                    "Peebify was added to Windows sign in, but Windows startup apps still has it \
                     turned off. Turn it on in Settings > Apps > Startup."
                        .to_string(),
                )
            }
        });
    }

    delete_app_value(RUN_SUBKEY)
        .map_err(|e| format!("could not remove the Windows sign in entry: {e}"))?;
    Ok(None)
}

// ------------ Transfer Performance ------------
// How many threads verify files. While a transfer or a shader compile runs it asks Windows not to throttle us or put
// the PC to sleep (the screen may still turn off), and after the PC wakes up it rechecks the network.

// Returns how many threads verify files, half the cores kept between four and eight.
pub fn validation_workers() -> usize {
    (peebify_transfer::cores() / 2).clamp(4, 8)
}

static TRANSFERS_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static TRANSFERS_IDLE: AtomicUsize = AtomicUsize::new(0);
static COMPILES_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static HOLDING_AWAKE: Mutex<bool> = Mutex::new(false);

const IDLE_PAUSED: u8 = 1;
const IDLE_OFFLINE: u8 = 2;

// ------------ Power Throttling ------------
// While a transfer or a shader compile runs Windows is asked not to throttle the launcher. With no job, Windows decides
// while the window is shown, and the launcher runs in efficiency mode while it is hidden, minimized or resting.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Throttle {
    FullSpeed,
    Windows,
    Efficient,
}

static THROTTLE: Mutex<Option<Throttle>> = Mutex::new(None);
static TRIM_GENERATION: AtomicU64 = AtomicU64::new(0);

const TRIM_AFTER_HIDE: std::time::Duration = std::time::Duration::from_secs(15);
const TRIM_AFTER_JOB: std::time::Duration = std::time::Duration::from_secs(30);

// Picks the power throttling mode from whether a job runs and whether the window is in the background.
fn throttle_for(jobs: bool, backgrounded: bool) -> Throttle {
    match (jobs, backgrounded) {
        (true, _) => Throttle::FullSpeed,
        (false, false) => Throttle::Windows,
        (false, true) => Throttle::Efficient,
    }
}

// Tells whether a transfer or a shader compile is running.
fn jobs_active() -> bool {
    TRANSFERS_ACTIVE.load(Ordering::SeqCst) > 0 || COMPILES_ACTIVE.load(Ordering::SeqCst) > 0
}

// Asks Windows for the given power throttling mode and tells whether it agreed.
fn apply_throttle(throttle: Throttle) -> bool {
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE,
    };

    let (control, state) = match throttle {
        Throttle::FullSpeed => (PROCESS_POWER_THROTTLING_EXECUTION_SPEED, 0),
        Throttle::Windows => (0, 0),
        Throttle::Efficient => (PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_EXECUTION_SPEED),
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: control,
        StateMask: state,
    };
    let ok = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            std::ptr::addr_of!(state).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    if ok == 0 {
        log::warn!(
            "[perf] Could not set processor power throttling to {throttle:?} ({}).",
            std::io::Error::last_os_error()
        );
    }
    ok != 0
}

// Applies the power throttling mode that fits now, skipping the call when it is already set.
pub fn refresh_throttle() {
    let want = throttle_for(jobs_active(), super::window_manager::is_backgrounded());
    let mut applied = THROTTLE.lock();
    if *applied == Some(want) {
        return;
    }
    if apply_throttle(want) {
        log::debug!("[perf] Processor power throttling: {want:?}.");
        *applied = Some(want);
    }
}

// Trims the working set after a delay if the launcher is still in the background with no job.
fn schedule_trim(after: std::time::Duration) {
    let generation = TRIM_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    super::host::spawn(async move {
        tokio::time::sleep(after).await;
        if TRIM_GENERATION.load(Ordering::SeqCst) != generation
            || !super::window_manager::is_backgrounded()
            || jobs_active()
        {
            return;
        }
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
        if unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) } != 0 {
            log::debug!("[perf] Trimmed the working set while in the background.");
        }
    });
}

// Updates throttling and progress pacing when the window goes to or leaves the background.
pub fn window_backgrounded(backgrounded: bool) {
    peebify_transfer::progress::set_background(backgrounded);
    refresh_throttle();
    if backgrounded {
        schedule_trim(TRIM_AFTER_HIDE);
    } else {
        TRIM_GENERATION.fetch_add(1, Ordering::SeqCst);
    }
}

// Updates throttling when a job ends and schedules a trim if the launcher is in the background.
fn job_ended() {
    refresh_throttle();
    if !jobs_active() && super::window_manager::is_backgrounded() {
        schedule_trim(TRIM_AFTER_JOB);
    }
}

// Returns the channel to the thread that holds or releases the system sleep request.
fn awake_channel() -> &'static std::sync::mpsc::Sender<bool> {
    use std::sync::mpsc;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
    };

    static TX: OnceLock<mpsc::Sender<bool>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<bool>();
        std::thread::Builder::new()
            .name("peebify-power".into())
            .spawn(move || {
                while let Ok(keep_awake) = rx.recv() {
                    let flags = if keep_awake {
                        ES_CONTINUOUS | ES_SYSTEM_REQUIRED
                    } else {
                        ES_CONTINUOUS
                    };
                    if unsafe { SetThreadExecutionState(flags) } == 0 {
                        log::warn!("[perf] Could not update the system sleep request.");
                    }
                }
            })
            .expect("the power thread cannot fail to spawn");
        tx
    })
}

// Asks the power thread to hold or release the system sleep request.
fn set_awake(keep_awake: bool) {
    let _ = awake_channel().send(keep_awake);
}

// Returns how many transfers are running.
pub fn transfers_active() -> usize {
    TRANSFERS_ACTIVE.load(Ordering::SeqCst)
}

// Holds the PC awake while a transfer moves or a compile runs, telling whether the request changed.
fn refresh_awake() -> bool {
    let mut holding = HOLDING_AWAKE.lock();
    let want = TRANSFERS_ACTIVE.load(Ordering::SeqCst) > TRANSFERS_IDLE.load(Ordering::SeqCst)
        || COMPILES_ACTIVE.load(Ordering::SeqCst) > 0;
    if want == *holding {
        return false;
    }
    *holding = want;
    set_awake(want);
    true
}

// Tells whether setting an idle reason makes a transfer idle, busy again or changes nothing.
fn idle_change(before: u8, reason: u8, on: bool) -> Option<bool> {
    let after = if on { before | reason } else { before & !reason };
    match (before != 0, after != 0) {
        (false, true) => Some(true),
        (true, false) => Some(false),
        _ => None,
    }
}

pub struct TransferGuard {
    idle: AtomicU8,
}

impl TransferGuard {
    // Counts a transfer as running, holding the PC awake and unthrottled.
    pub fn acquire() -> Self {
        if TRANSFERS_ACTIVE.fetch_add(1, Ordering::SeqCst) == 0 {
            log::info!("[perf] Transfer started — holding the system awake and unthrottled.");
        }
        refresh_awake();
        refresh_throttle();
        Self {
            idle: AtomicU8::new(0),
        }
    }

    // Marks the transfer paused or moving, so a pause lets the PC sleep.
    pub fn set_paused(&self, paused: bool) {
        self.set_idle_reason(IDLE_PAUSED, paused);
    }

    // Marks the transfer waiting for the network or online again, so waiting lets the PC sleep.
    pub fn set_offline(&self, offline: bool) {
        self.set_idle_reason(IDLE_OFFLINE, offline);
    }

    // Sets or clears one idle reason and updates the sleep request when the transfer's idle state flips.
    fn set_idle_reason(&self, reason: u8, on: bool) {
        let before = if on {
            self.idle.fetch_or(reason, Ordering::SeqCst)
        } else {
            self.idle.fetch_and(!reason, Ordering::SeqCst)
        };
        match idle_change(before, reason, on) {
            Some(true) => {
                TRANSFERS_IDLE.fetch_add(1, Ordering::SeqCst);
                if refresh_awake() {
                    log::info!("[perf] Transfer paused or waiting for the network, released the sleep request.");
                }
            }
            Some(false) => {
                TRANSFERS_IDLE.fetch_sub(1, Ordering::SeqCst);
                if refresh_awake() {
                    log::info!("[perf] Transfer moving again, holding the system awake.");
                }
            }
            None => {}
        }
    }
}

impl Drop for TransferGuard {
    // Stops counting the transfer and releases the sleep request and throttling when it was the last job.
    fn drop(&mut self) {
        if *self.idle.get_mut() != 0 {
            TRANSFERS_IDLE.fetch_sub(1, Ordering::SeqCst);
        }
        if TRANSFERS_ACTIVE.fetch_sub(1, Ordering::SeqCst) == 1 {
            log::info!("[perf] Transfers finished — released the system sleep request.");
        }
        refresh_awake();
        job_ended();
    }
}

pub struct CompileGuard;

impl CompileGuard {
    // Counts a shader compile as running, holding the PC awake and unthrottled.
    pub fn acquire() -> Self {
        COMPILES_ACTIVE.fetch_add(1, Ordering::SeqCst);
        if refresh_awake() {
            log::info!("[perf] Shader compile started — holding the system awake.");
        }
        refresh_throttle();
        Self
    }
}

impl Drop for CompileGuard {
    // Stops counting the shader compile and releases the sleep request when no job is left.
    fn drop(&mut self) {
        COMPILES_ACTIVE.fetch_sub(1, Ordering::SeqCst);
        if refresh_awake() {
            log::info!("[perf] Shader compile ended — released the system sleep request.");
        }
        job_ended();
    }
}

static SUSPENDED_AT_MS: AtomicI64 = AtomicI64::new(0);
static REGISTER: Once = Once::new();

// Returns the log line for the PC suspending, with the number of running transfers.
fn suspend_message(transfers_active: usize) -> String {
    format!("[power] System suspending (transfers active: {transfers_active}).")
}

// Returns the log line for the PC resuming, with whole seconds asleep when the suspend was seen.
fn resume_message(suspended_at_ms: i64, now_ms: i64) -> String {
    if suspended_at_ms <= 0 {
        return "[power] System resumed.".to_string();
    }
    let secs = (now_ms - suspended_at_ms).max(0) / 1000;
    format!("[power] Resumed after {secs}s.")
}

// Logs suspend and resume, and asks the network monitor to recheck after a resume.
unsafe extern "system" fn on_power_event(
    _context: *const core::ffi::c_void,
    kind: u32,
    _setting: *const core::ffi::c_void,
) -> u32 {
    match kind {
        PBT_APMSUSPEND => {
            SUSPENDED_AT_MS.store(now_ms(), Ordering::SeqCst);
            log::info!("{}", suspend_message(transfers_active()));
        }
        PBT_APMRESUMEAUTOMATIC => {
            let suspended_at = SUSPENDED_AT_MS.swap(0, Ordering::SeqCst);
            log::info!("{}", resume_message(suspended_at, now_ms()));
            super::http::recheck_after_resume();
        }
        _ => {}
    }
    0
}

// Subscribes to Windows suspend and resume notifications once.
pub fn watch_suspend_resume() {
    REGISTER.call_once(|| {
        let params: &'static DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS =
            Box::leak(Box::new(DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
                Callback: Some(on_power_event),
                Context: std::ptr::null_mut(),
            }));
        let mut handle: *mut core::ffi::c_void = std::ptr::null_mut();
        let status = unsafe {
            PowerRegisterSuspendResumeNotification(
                DEVICE_NOTIFY_CALLBACK,
                (params as *const DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS)
                    .cast_mut()
                    .cast(),
                &mut handle,
            )
        };
        if status != 0 {
            log::warn!(
                "[power] Could not subscribe to suspend and resume notifications ({}).",
                std::io::Error::from_raw_os_error(status as i32)
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_toast_escapes_its_title_and_body() {
        let xml = toast_xml("Tom & \"Jerry\"", "<b>it's</b>");
        assert!(xml.contains("<text>Tom &amp; &quot;Jerry&quot;</text>"));
        assert!(xml.contains("<text>&lt;b&gt;it&apos;s&lt;/b&gt;</text>"));
        assert!(xml.starts_with("<toast duration=\"short\">"));
    }

    #[test]
    fn startup_approval_odd_first_byte_means_disabled() {
        assert!(approval_disables(&[0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(approval_disables(&[0x07, 0, 0, 0]));
        assert!(approval_disables(&[0x01]));
    }

    #[test]
    fn startup_approval_even_or_missing_first_byte_means_enabled() {
        assert!(!approval_disables(&[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert!(!approval_disables(&[0x06]));
        assert!(!approval_disables(&[]));
    }

    #[test]
    fn a_job_counts_as_idle_once_whatever_the_reasons() {
        assert_eq!(idle_change(0, IDLE_PAUSED, true), Some(true));
        assert_eq!(idle_change(IDLE_PAUSED, IDLE_PAUSED, true), None);
        assert_eq!(idle_change(IDLE_PAUSED, IDLE_OFFLINE, true), None);
        assert_eq!(idle_change(IDLE_PAUSED | IDLE_OFFLINE, IDLE_OFFLINE, false), None);
        assert_eq!(idle_change(IDLE_PAUSED, IDLE_PAUSED, false), Some(false));
        assert_eq!(idle_change(0, IDLE_OFFLINE, false), None);
    }

    #[test]
    fn a_job_runs_full_speed_and_the_background_runs_efficient() {
        assert_eq!(throttle_for(true, false), Throttle::FullSpeed);
        assert_eq!(throttle_for(true, true), Throttle::FullSpeed);
        assert_eq!(throttle_for(false, false), Throttle::Windows);
        assert_eq!(throttle_for(false, true), Throttle::Efficient);
    }

    #[test]
    fn resume_message_reports_whole_seconds_asleep() {
        assert_eq!(
            resume_message(1_000_000, 1_125_900),
            "[power] Resumed after 125s."
        );
    }

    #[test]
    fn resume_message_without_a_recorded_suspend() {
        assert_eq!(resume_message(0, 1_125_900), "[power] System resumed.");
    }

    #[test]
    fn resume_message_clamps_a_backwards_clock() {
        assert_eq!(
            resume_message(2_000_000, 1_000_000),
            "[power] Resumed after 0s."
        );
    }
}
