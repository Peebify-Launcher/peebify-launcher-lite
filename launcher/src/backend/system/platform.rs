// ------------ Windows Platform ------------
// Thin wrappers over Windows: toast notifications and the app identity behind them, the launch link, the Run registry
// entry that starts the launcher at sign in, and the power settings that keep transfers fast and the PC awake.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Once, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use peebify_ui::thread::Ui;
use peebify_ui::window::{self, Sent};
use serde_json::{json, Value};
use windows_sys::Win32::System::Power::{PowerRegisterSuspendResumeNotification, DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS};
use windows_sys::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND};

use crate::backend::system::host;
use crate::backend::system::host::{App, IDENTIFIER};
use crate::backend::{now_ms, BackendState};
use crate::views::text::{tv, Arg};

// ------------ System Notifications ------------
// Windows toasts, worded from the language files, for what happened out of sight, each with a replacing tag and a link.
// While a game runs, Windows is busy or Quiet is on they are held, and one toast sums them up when that ends.

pub(crate) struct Toast {
    tag: String,
    title: String,
    body: String,
    open: String,
    button: Option<(String, String)>,
}

impl Toast {
    // Makes a toast under a tag, with a title and body, that opens the launcher's Home page.
    pub(crate) fn new(tag: impl Into<String>, title: impl Into<String>, body: impl Into<String>) -> Self {
        let (tag, title, body) = (tag.into(), title.into(), body.into());
        Self { tag, title, body, open: open_link("home", None), button: None }
    }

    // Sets the link a click on the toast opens.
    pub(crate) fn opens(mut self, link: String) -> Self {
        self.open = link;
        self
    }

    // Adds a button with this label that opens a link.
    pub(crate) fn button(mut self, label: String, link: String) -> Self {
        self.button = Some((label, link));
        self
    }
}

// Returns the link that opens a page of the launcher, on a game when one is given.
pub(crate) fn open_link(page: &str, game: Option<&str>) -> String {
    match game {
        Some(game) => format!("{LINK_SCHEME}://open/{page}/{game}"),
        None => format!("{LINK_SCHEME}://open/{page}"),
    }
}

// Returns the link that starts a game.
pub(crate) fn launch_link(game: &str) -> String {
    format!("{LINK_SCHEME}://launch/{game}")
}

const HELD_CAP: usize = 20;
const HELD_CHECK: Duration = Duration::from_secs(20);
const HELD_NAMES: usize = 3;

static QUIET: AtomicBool = AtomicBool::new(false);
static WATCHING: AtomicBool = AtomicBool::new(false);
static HELD_TOASTS: Mutex<Vec<Toast>> = Mutex::new(Vec::new());

// Tells whether Quiet holds toasts back for this session.
pub(crate) fn quiet() -> bool {
    QUIET.load(Ordering::SeqCst)
}

// Turns Quiet on or off for this session, showing what it held once it is turned off.
pub(crate) fn set_quiet(app: &App, on: bool) {
    if QUIET.swap(on, Ordering::SeqCst) && !on && !held_back(app) {
        show_held(app);
    }
}

// Shows a Windows toast when notifications are on and the window is hidden or minimized, or holds it for later.
pub(crate) fn notify(app: &App, toast: Toast) {
    if !notifications_on(app) {
        log::debug!("[os-notify] Skipped \"{}\": system notifications are off", toast.title);
        return;
    }
    if !out_of_sight() {
        log::debug!("[os-notify] Skipped \"{}\": the launcher window is open", toast.title);
        return;
    }
    if held_back(app) {
        hold(&mut HELD_TOASTS.lock(), toast);
        watch(app);
        return;
    }
    if let Err(e) = show(app, &toast) {
        log::warn!("[os-notify] Failed to show system notification \"{}\": {e}", toast.title);
    }
}

// Tells whether the player has turned system notifications on.
fn notifications_on(app: &App) -> bool {
    app.try_backend().is_some_and(|state| matches!(state.config.get("behavior.osNotifications"), Value::Bool(true)))
}

// Tells whether the main window is hidden in the tray or minimized.
fn out_of_sight() -> bool {
    super::window::main_view()
        .is_none_or(|view| !view.visible.unwrap_or(true) || view.minimized.unwrap_or(false))
}

// Tells whether toasts wait: Quiet is on, a game runs or Windows says the player is busy.
fn held_back(app: &App) -> bool {
    quiet() || app.try_backend().is_some_and(|state| state.game.is_any_game_active()) || windows_busy()
}

// Tells whether Windows reports a fullscreen app, a presentation or a busy state.
fn windows_busy() -> bool {
    use windows_sys::Win32::UI::Shell::{
        SHQueryUserNotificationState, QUNS_APP, QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
    };

    let mut state = 0;
    let read = unsafe { SHQueryUserNotificationState(&mut state) };
    read >= 0
        && [QUNS_BUSY, QUNS_RUNNING_D3D_FULL_SCREEN, QUNS_PRESENTATION_MODE, QUNS_APP].contains(&state)
}

// Keeps a toast for later, replacing an older one under the same tag and keeping the newest twenty.
fn hold(held: &mut Vec<Toast>, toast: Toast) {
    held.retain(|kept| kept.tag != toast.tag);
    held.push(toast);
    let extra = held.len().saturating_sub(HELD_CAP);
    held.drain(..extra);
}

// Starts one background check that shows the held toasts once nothing holds them back.
fn watch(app: &App) {
    if WATCHING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    host::spawn(async move {
        loop {
            tokio::time::sleep(HELD_CHECK).await;
            if host::exiting() {
                WATCHING.store(false, Ordering::SeqCst);
                return;
            }
            if !held_back(&app) {
                WATCHING.store(false, Ordering::SeqCst);
                show_held(&app);
                return;
            }
        }
    });
}

// Shows the held toasts as one, or drops them when the window is open again or notifications were turned off.
fn show_held(app: &App) {
    let held = std::mem::take(&mut *HELD_TOASTS.lock());
    if !notifications_on(app) || !out_of_sight() {
        return;
    }
    if let Some(toast) = summary(held) {
        if let Err(e) = show(app, &toast) {
            log::warn!("[os-notify] Failed to show the held notifications: {e}");
        }
    }
}

// Gives the one toast that stands for the held ones: the toast itself, or a count with the first titles.
fn summary(mut held: Vec<Toast>) -> Option<Toast> {
    if held.len() <= 1 {
        return held.pop();
    }
    let title = tv("app.toast.heldTitle", &[("count", Arg::Number(held.len() as f64))]);
    let names: Vec<&str> = held.iter().rev().take(HELD_NAMES).map(|toast| toast.title.as_str()).collect();
    Some(Toast::new("held", title, names.join("\n")).opens(open_link("notifications", None)))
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

// Builds the toast XML with its escaped texts, its link and its button, activated by link or in the process.
fn toast_xml(toast: &Toast, by_link: bool) -> String {
    let activation = if by_link { "protocol" } else { "foreground" };
    let button = toast.button.as_ref().map_or_else(String::new, |(label, link)| {
        format!(
            "<actions><action content=\"{}\" arguments=\"{}\" activationType=\"{activation}\"/></actions>",
            escaped(label),
            escaped(link)
        )
    });
    format!(
        "<toast duration=\"short\" launch=\"{}\" activationType=\"{activation}\"><visual><binding \
         template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual>{button}</toast>",
        escaped(&toast.open),
        escaped(&toast.title),
        escaped(&toast.body)
    )
}

// Shows a toast under the launcher's app identity, replacing one with the same tag, that opens its link when clicked.
fn show(app: &App, toast: &Toast) -> Result<(), String> {
    use windows::core::{Interface, HSTRING};
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{ToastActivatedEventArgs, ToastNotification, ToastNotificationManager};

    let by_link = link_registered();
    let app = app.clone();
    let shown = || -> windows::core::Result<()> {
        let xml = XmlDocument::new()?;
        xml.LoadXml(&HSTRING::from(toast_xml(toast, by_link)))?;
        let made = ToastNotification::CreateToastNotification(&xml)?;
        made.SetTag(&HSTRING::from(tag_of(&toast.tag)))?;
        made.SetGroup(&HSTRING::from(TOAST_GROUP))?;
        if !by_link {
            made.Activated(&TypedEventHandler::new(move |_, args: windows::core::Ref<windows::core::IInspectable>| {
                let link = args
                    .as_ref()
                    .and_then(|args| args.cast::<ToastActivatedEventArgs>().ok())
                    .and_then(|args| args.Arguments().ok())
                    .map(|link| link.to_string())
                    .unwrap_or_default();
                follow(&app, &link);
                Ok(())
            }))?;
        }
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?.Show(&made)
    };
    shown().map_err(|e| e.to_string())
}

const TOAST_GROUP: &str = "peebify";
const TAG_LIMIT: usize = 64;

// Cuts a tag to the length Windows accepts.
fn tag_of(tag: &str) -> String {
    tag.chars().take(TAG_LIMIT).collect()
}

// Opens what a clicked toast links to, or shows the window when the link says nothing known.
fn follow(app: &App, link: &str) {
    let Some(state) = app.try_backend() else {
        return;
    };
    act(app, state, request(&[link.to_string()]));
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

// ------------ Launch Links ------------
// The peebify:// link scheme, registered for this user under Software\Classes so a link starts a game through the
// launcher. A release build writes it again whenever it points at another exe.

pub(crate) const LINK_SCHEME: &str = "peebify";

// Returns the command the launch link runs for this exe.
fn link_command(exe: &str) -> String {
    format!("\"{exe}\" \"%1\"")
}

// Returns the command the launch link runs now, if it is registered.
fn registered_link() -> Option<String> {
    let path = format!(r"Software\Classes\{LINK_SCHEME}\shell\open\command");
    hkcu().open_subkey(path).ok().and_then(|key| key.get_value("").ok())
}

// Tells whether the launch link starts this exe, so a toast can open its links through it.
fn link_registered() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    registered_link().is_some_and(|command| command == link_command(&exe.to_string_lossy()))
}

// Points the launch link at this exe for the current user, writing it only when it is missing or stale.
pub(crate) fn register_launch_link() {
    if cfg!(debug_assertions) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let exe = exe.to_string_lossy();
    let command = link_command(&exe);
    let root = format!(r"Software\Classes\{LINK_SCHEME}");
    if registered_link().as_deref() == Some(command.as_str()) {
        return;
    }
    let written = (|| -> std::io::Result<()> {
        let (key, _) = hkcu().create_subkey(&root)?;
        key.set_value("", &format!("URL:{DISPLAY_NAME}"))?;
        key.set_value("URL Protocol", &"")?;
        hkcu().create_subkey(format!(r"{root}\DefaultIcon"))?.0.set_value("", &format!("\"{exe}\",0"))?;
        hkcu().create_subkey(format!(r"{root}\shell\open\command"))?.0.set_value("", &command)
    })();
    match written {
        Ok(()) => log::info!("[links] {LINK_SCHEME}:// now starts games through {exe}"),
        Err(e) => log::warn!("[links] could not register the {LINK_SCHEME}:// link: {e}"),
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

// ------------ Metered Connection ------------
// Windows marks a connection metered for a phone hotspot or a capped plan; downloads that start on their own skip it.

// Tells whether Windows reports the internet connection as metered, roaming or over its data limit.
pub fn connection_metered() -> bool {
    use windows::Networking::Connectivity::{NetworkCostType, NetworkInformation};
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    let joined = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    let read = || -> windows::core::Result<bool> {
        let cost = NetworkInformation::GetInternetConnectionProfile()?.GetConnectionCost()?;
        let capped = matches!(cost.NetworkCostType()?, NetworkCostType::Fixed | NetworkCostType::Variable);
        Ok(capped || cost.Roaming()? || cost.OverDataLimit()?)
    };
    let metered = read().unwrap_or(false);
    if joined {
        unsafe { CoUninitialize() };
    }
    metered
}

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
    let want = throttle_for(jobs_active(), super::window::is_backgrounded());
    let mut applied = THROTTLE.lock();
    if *applied == Some(want) {
        return;
    }
    if apply_throttle(want) {
        log::debug!("[perf] Processor power throttling: {want:?}.");
        *applied = Some(want);
    }
}

// Updates throttling and progress pacing when the window goes to or leaves the background.
pub fn window_backgrounded(backgrounded: bool) {
    peebify_transfer::progress::set_background(backgrounded);
    refresh_throttle();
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
        refresh_throttle();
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
        refresh_throttle();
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

// ------------ Single Instance ------------
// Keeps one copy of the launcher running: the three names, the claim, the sender and receiver of a second start
// with both payload formats, and the release.

pub(crate) const QUIT_FOR_UPDATE_FLAG: &str = "--quit-for-update";
pub(crate) const LAUNCH_FLAG: &str = "--launch";

const BAR_PAYLOAD: usize = 1542;
const NUL_PAYLOAD: usize = 1543;
const FIND_TRIES: u32 = 40;
const FIND_EVERY: Duration = Duration::from_millis(25);
const FORWARD_WAIT: Duration = Duration::from_secs(10);

pub(crate) enum Claim {
    First,
    Second,
}

struct Names {
    mutex: String,
    class: String,
    window: String,
}

struct Held(isize);

static HELD: parking_lot::Mutex<Option<Held>> = parking_lot::Mutex::new(None);

// Claims the single-instance mutex and tells whether this copy is the first or a second start.
pub(crate) fn claim() -> Claim {
    match claim_as(&names(instance_id())) {
        Some(held) => {
            *HELD.lock() = Some(held);
            Claim::First
        }
        None => Claim::Second,
    }
}

// Lets go of the single-instance claim so a new copy can start as the first.
pub(crate) fn release() {
    HELD.lock().take();
}

// Returns the app identifier with the user's SID, which an elevated and a normal copy of one user share.
fn instance_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| match peebify_helpers::common::process::user_sid() {
        Some(sid) => format!("{IDENTIFIER}-{sid}"),
        None => {
            log::warn!("The user's SID could not be read, so the single-instance names carry none.");
            IDENTIFIER.to_string()
        }
    })
}

// Builds the mutex, window class and window names from an app identifier.
fn names(identifier: &str) -> Names {
    Names {
        mutex: format!("{identifier}-sim"),
        class: format!("{identifier}-sic"),
        window: format!("{identifier}-siw"),
    }
}

// Creates the named mutex, or None when another copy already holds it.
fn claim_as(names: &Names) -> Option<Held> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name = peebify_helpers::common::wide(&names.mutex);
    let handle = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
    let error = unsafe { GetLastError() };
    if error == ERROR_ALREADY_EXISTS {
        if !handle.is_null() {
            unsafe { CloseHandle(handle) };
        }
        return None;
    }
    // A copy run as administrator owns the mutex with a DACL a normal copy may not open.
    if handle.is_null() && error == ERROR_ACCESS_DENIED {
        log::info!("The single-instance mutex is held by a copy this one may not open, so this start is a second one.");
        return None;
    }
    if handle.is_null() {
        log::warn!("The single-instance mutex could not be made (error {error}), so this copy starts as the first.");
    }
    Some(Held(handle as isize))
}

impl Drop for Held {
    // Closes the single-instance mutex handle.
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0 as _) };
        }
    }
}

// ------------ The Sender ------------
// What a second start does: it finds the first copy's window and hands over its folder and arguments in the one
// payload every receiver reads, then leaves.

// Hands this start's folder and arguments to the running copy, logging when it cannot be reached.
pub(crate) fn forward() {
    let cwd = std::env::current_dir().unwrap_or_default().to_string_lossy().into_owned();
    let args: Vec<String> = std::env::args_os().map(|arg| arg.to_string_lossy().into_owned()).collect();
    match forward_to(&names(instance_id()), &cwd, &args) {
        Sent::Delivered => {}
        Sent::NotFound => log::warn!("A launcher is already running, but its single-instance window was not found."),
        Sent::TimedOut => log::warn!(
            "A launcher is already running, but it did not take this start's arguments within {} s.",
            FORWARD_WAIT.as_secs()
        ),
    }
}

// Sends the folder and arguments to the running copy's hidden window and reports how it went.
fn forward_to(names: &Names, cwd: &str, args: &[String]) -> Sent {
    let payload = encode(cwd, args);
    window::send_data(&names.class, &names.window, BAR_PAYLOAD, &payload, FIND_TRIES, FIND_EVERY, FORWARD_WAIT)
}

// Builds the bar-separated payload with one closing NUL that every receiver reads.
fn encode(cwd: &str, args: &[String]) -> Vec<u8> {
    format!("{cwd}|{}\0", args.join("|")).into_bytes()
}

// ------------ The Receiver ------------
// What the first copy does with a second start: it reads either payload format, then quits for setup or shows the
// window. A start that comes before the backend is built is kept (a quit outranks a show) and served once it is.

#[derive(Clone, Debug, PartialEq, Eq)]
enum Request {
    Quit,
    Show,
    Launch(String),
    Open(String, Option<String>),
}

// Opens the hidden window that receives second starts, logging when it cannot be made.
pub(crate) fn listen(ui: &mut Ui, host: App) {
    if !listen_as(ui, &names(instance_id()), move |args| second_start(&host, &args)) {
        log::error!("The single-instance window could not be made, so a second start will not reach this launcher.");
    }
}

// Opens the hidden window under the given names and passes each decoded argument list on.
fn listen_as(ui: &mut Ui, names: &Names, received: impl Fn(Vec<String>) + 'static) -> bool {
    window::listen(ui, &names.class, &names.window, move |kind, bytes| {
        if let Some(args) = decode(kind, bytes) {
            received(args);
        }
    })
}

// Reads the arguments from a bar or NUL separated payload, or None for an unknown kind.
fn decode(kind: usize, bytes: &[u8]) -> Option<Vec<String>> {
    let (bytes, separator) = match kind {
        NUL_PAYLOAD => (bytes, '\0'),
        BAR_PAYLOAD => (bytes.split(|byte| *byte == 0).next().unwrap_or_default(), '|'),
        _ => return None,
    };
    let text = String::from_utf8_lossy(bytes);
    Some(text.split(separator).skip(1).map(str::to_string).collect())
}

// Tells whether a second start asks the launcher to quit for an update, start a game or show itself.
fn request(args: &[String]) -> Request {
    if args.iter().any(|arg| arg == QUIT_FOR_UPDATE_FLAG) {
        Request::Quit
    } else if let Some(game_id) = launch_target(args) {
        Request::Launch(game_id)
    } else if let Some((page, game)) = open_target(args) {
        Request::Open(page, game)
    } else {
        Request::Show
    }
}

// Returns the game a start asks for, from --launch <id> or a launch link, when it is a known game.
fn launch_target(args: &[String]) -> Option<String> {
    let link = format!("{}://launch/", LINK_SCHEME);
    let wanted = args.iter().enumerate().find_map(|(at, arg)| {
        if arg == LAUNCH_FLAG {
            return args.get(at + 1).map(|id| id.trim().to_lowercase());
        }
        let lowered = arg.trim().trim_matches('"').to_lowercase();
        lowered.strip_prefix(&link).map(|id| id.trim_end_matches('/').to_string())
    })?;
    crate::backend::library::game_profiles::is_known_game_id(&wanted).then_some(wanted)
}

const OPEN_PAGES: [&str; 7] = ["home", "playtime", "gallery", "mods", "settings", "downloads", "notifications"];

// Returns the page and game an open link asks for, when the page is one the launcher has.
fn open_target(args: &[String]) -> Option<(String, Option<String>)> {
    let link = format!("{LINK_SCHEME}://open/");
    let wanted = args.iter().find_map(|arg| {
        let lowered = arg.trim().trim_matches('"').to_lowercase();
        lowered.strip_prefix(&link).map(|rest| rest.trim_end_matches('/').to_string())
    })?;
    let (page, game) = wanted.split_once('/').map_or((wanted.as_str(), None), |(page, game)| (page, Some(game)));
    let game = game.filter(|game| crate::backend::library::game_profiles::is_known_game_id(game));
    OPEN_PAGES.contains(&page).then(|| (page.to_string(), game.map(str::to_string)))
}

static WANTED: Mutex<Option<Request>> = Mutex::new(None);

// Quits the launcher, shows its window or starts the asked-for game, as the second start asked.
fn act(host: &App, state: &BackendState, request: Request) {
    match request {
        Request::Quit => {
            log::info!("quit requested by setup");
            state.window.quit_app();
        }
        Request::Show => state.window.show_asked(),
        Request::Launch(game_id) => super::tray::launch_in_background(host, game_id),
        Request::Open(page, game) => {
            let _ = host.emit("open-view", json!({ "page": page, "gameId": game }));
            state.window.show_asked();
        }
    }
}

// Handles a second start's arguments as a quit or show request.
fn second_start(host: &App, args: &[String]) {
    serve(&WANTED, host, request(args), |state, request| act(host, state, request));
}

// Serves a second start that arrived before the backend was built.
pub(crate) fn serve_early_start(host: &App) {
    serve_kept(&WANTED, host, |state, request| act(host, state, request));
}

// Starts the game this start's own arguments ask for, if any.
pub(crate) fn launch_at_start(host: &App) {
    let args: Vec<String> = std::env::args().collect();
    if let Some(game_id) = launch_target(&args) {
        super::tray::launch_in_background(host, game_id);
    }
}

// Keeps a request for later, never letting a show replace a kept quit.
fn keep(kept: &mut Option<Request>, request: Request) {
    if *kept != Some(Request::Quit) {
        *kept = Some(request);
    }
}

// Acts on a request now, keeping it when the backend is not built and ignoring all but a quit while leaving.
fn serve(wanted: &Mutex<Option<Request>>, host: &App, request: Request, act: impl FnOnce(&BackendState, Request)) {
    let state = {
        let mut kept = wanted.lock();
        match host.try_backend() {
            Some(state) => state,
            None => {
                log::info!("A second start came before the backend was built; it is served once it is.");
                keep(&mut kept, request);
                return;
            }
        }
    };
    let leaving = host::exiting() || state.window.is_quitting();
    if request != Request::Quit && leaving {
        return;
    }
    act(state, request);
}

// Takes the kept request, if any, and serves it.
fn serve_kept(wanted: &Mutex<Option<Request>>, host: &App, act: impl FnOnce(&BackendState, Request)) {
    let kept = wanted.lock().take();
    if let Some(request) = kept {
        serve(wanted, host, request, act);
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::ffi::CStr;
    use std::sync::{mpsc, Arc, Mutex};

    use crate::backend::system::config::LauncherConfig;
    use crate::backend::system::fs_util::TempDir;

    use super::*;

    // ------------ Windows Platform Tests ------------

    #[test]
    fn a_toast_escapes_its_texts_and_carries_its_link_and_button() {
        let toast = Toast::new("job-zzz", "Tom & \"Jerry\"", "<b>it's</b>")
            .opens(open_link("downloads", Some("zzz")))
            .button("Launch".to_string(), launch_link("zzz"));
        let xml = toast_xml(&toast, true);
        assert!(xml.contains("<text>Tom &amp; &quot;Jerry&quot;</text>"));
        assert!(xml.contains("<text>&lt;b&gt;it&apos;s&lt;/b&gt;</text>"));
        assert!(xml.starts_with("<toast duration=\"short\" launch=\"peebify://open/downloads/zzz\""));
        assert!(xml.contains("arguments=\"peebify://launch/zzz\" activationType=\"protocol\""));
        let plain = toast_xml(&Toast::new("a", "b", "c"), false);
        assert!(plain.contains("launch=\"peebify://open/home\" activationType=\"foreground\""));
        assert!(!plain.contains("<actions>"));
        assert_eq!(tag_of(&"x".repeat(100)).len(), 64);
    }

    #[test]
    fn a_held_toast_replaces_its_tag_and_many_become_one_summary() {
        let mut held = Vec::new();
        hold(&mut held, Toast::new("job-zzz", "ZZZ installing", ""));
        hold(&mut held, Toast::new("job-hsr", "HSR updated", ""));
        hold(&mut held, Toast::new("job-zzz", "ZZZ installed", ""));
        let titles: Vec<&str> = held.iter().map(|toast| toast.title.as_str()).collect();
        assert_eq!(titles, vec!["HSR updated", "ZZZ installed"]);
        for n in 0..30 {
            hold(&mut held, Toast::new(format!("t{n}"), format!("n{n}"), ""));
        }
        assert_eq!(held.len(), HELD_CAP);
        assert_eq!(held.last().map(|toast| toast.title.as_str()), Some("n29"));

        assert!(summary(Vec::new()).is_none());
        let one = summary(vec![Toast::new("job-zzz", "ZZZ installed", "body")]).unwrap();
        assert_eq!((one.tag.as_str(), one.body.as_str()), ("job-zzz", "body"));
        let many = summary(held).unwrap();
        assert_eq!(many.tag, "held");
        assert_eq!(many.open, "peebify://open/notifications");
        assert_eq!(many.body, "n29\nn28\nn27");
        assert!(many.title.contains("20"));
    }

    #[test]
    fn an_open_link_names_a_known_page_and_maybe_a_known_game() {
        let strings = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        let open = |page: &str, game: Option<&str>| Request::Open(page.to_string(), game.map(str::to_string));
        assert_eq!(request(&strings(&["peebify://open/downloads"])), open("downloads", None));
        assert_eq!(request(&strings(&["\"peebify://open/Downloads/ZZZ/\""])), open("downloads", Some("zzz")));
        assert_eq!(request(&strings(&["peebify://open/home/not-a-game"])), open("home", None));
        assert_eq!(request(&strings(&["peebify://open/notifications"])), open("notifications", None));
        assert_eq!(request(&strings(&["peebify://open/nowhere"])), Request::Show);
        assert_eq!(request(&strings(&[&open_link("gallery", None)])), open("gallery", None));
        assert_eq!(request(&strings(&[&launch_link("hsr")])), Request::Launch("hsr".to_string()));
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

    // ------------ Single Instance Tests ------------
    // The payload bytes against the steps of the plugin this replaces, the second start's rules, and a real mutex and
    // hidden window under names made from this process's id.

    const LONG_WAIT: Duration = Duration::from_secs(30);

    fn test_names(tag: &str) -> Names {
        names(&format!("peebify-instance-test-{}-{tag}", std::process::id()))
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    fn samples() -> Vec<(&'static str, Vec<String>)> {
        vec![
            ("C:\\Program Files\\Peebify", strings(&["C:\\Program Files\\Peebify\\Peebify Launcher.exe"])),
            ("C:\\Games", strings(&["Peebify Launcher.exe", QUIT_FOR_UPDATE_FLAG])),
            ("D:\\Spiele\\Größe 東京", strings(&["launcher.exe", "--after-recovery", "名前"])),
            ("", strings(&["launcher.exe", "", "--last"])),
        ]
    }

    fn the_older_plugins_payload(cwd: &str, args: &[String]) -> Vec<u8> {
        let args = args.join("|");
        let data = format!("{cwd}|{args}\0",);
        data.as_bytes().to_vec()
    }

    fn the_newer_plugins_payload(cwd: &str, args: &[String]) -> Vec<u8> {
        let mut data = cwd.to_string();
        for arg in args {
            data.push('\0');
            data.push_str(arg);
        }
        data.as_bytes().to_vec()
    }

    fn the_older_plugins_receiver(kind: usize, bytes: &[u8]) -> Option<(String, Vec<String>)> {
        assert_eq!(bytes.last(), Some(&0));
        if kind != 1542 {
            return None;
        }
        let data = unsafe { CStr::from_ptr(bytes.as_ptr() as _).to_string_lossy() };
        let mut s = data.split('|');
        let cwd = s.next().unwrap();
        let args = s.map(|s| s.to_string()).collect();
        Some((cwd.to_string(), args))
    }

    fn the_newer_plugins_receiver(kind: usize, bytes: &[u8]) -> Option<(String, Vec<String>)> {
        let separator = match kind {
            1543 => '\0',
            1542 => '|',
            _ => return None,
        };
        let bytes = if separator == '|' { bytes.split(|b| *b == 0).next().unwrap_or_default() } else { bytes };
        let data = String::from_utf8_lossy(bytes);
        let mut s = data.split(separator);
        let cwd = s.next().unwrap_or_default().to_string();
        let args = s.map(|s| s.to_string()).collect();
        Some((cwd, args))
    }

    fn with_a_backend(dir: &TempDir) -> App {
        let app = App::new();
        let config = LauncherConfig::load(dir.path());
        app.set_backend(BackendState::assemble(&app, dir.path().to_path_buf(), config));
        app
    }

    #[test]
    fn the_instance_names_come_from_the_app_identifier() {
        assert_eq!(IDENTIFIER, "com.peebify.launcher");
        let real = names(IDENTIFIER);
        assert_eq!(real.mutex, "com.peebify.launcher-sim");
        assert_eq!(real.class, "com.peebify.launcher-sic");
        assert_eq!(real.window, "com.peebify.launcher-siw");
        let other = names("some.other.app");
        assert_eq!(other.mutex, "some.other.app-sim");
        assert_eq!(other.class, "some.other.app-sic");
        assert_eq!(other.window, "some.other.app-siw");
        let sid = peebify_helpers::common::process::user_sid().unwrap();
        assert!(sid.starts_with("S-1-"));
        assert_eq!(instance_id(), format!("{IDENTIFIER}-{sid}"), "the user's SID, not the elevation, names it");
    }

    #[test]
    fn a_second_instance_sends_the_payload_every_receiver_reads() {
        let names = test_names("sends");
        let cwd = "C:\\Program Files\\Peebify Launcher";
        let args = strings(&["C:\\Program Files\\Peebify Launcher\\Peebify Launcher.exe", QUIT_FOR_UPDATE_FLAG]);
        let running = peebify_ui::thread::start(|_| {}).unwrap();
        assert!(running.wait_ready(LONG_WAIT));
        let got = Arc::new(Mutex::new(Vec::new()));
        let (kept, class, title) = (got.clone(), names.class.clone(), names.window.clone());
        let (opened, open) = mpsc::channel();
        running.poster().post(move |ui| {
            let keep = move |kind: usize, bytes: &[u8]| kept.lock().unwrap().push((kind, bytes.to_vec()));
            opened.send(window::listen(ui, &class, &title, keep)).unwrap();
        });
        assert!(open.recv_timeout(LONG_WAIT).unwrap());

        assert_eq!(forward_to(&names, cwd, &args), Sent::Delivered);
        let got = got.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        let (kind, bytes) = &got[0];
        assert_eq!(*kind, 1542);
        assert_eq!(*bytes, the_older_plugins_payload(cwd, &args));
        assert_eq!(the_older_plugins_receiver(*kind, bytes), Some((cwd.to_string(), args.clone())));
        assert_eq!(the_newer_plugins_receiver(*kind, bytes), Some((cwd.to_string(), args.clone())));
        assert_eq!(decode(*kind, bytes), Some(args));
        assert!(running.stop(LONG_WAIT));
    }

    #[test]
    fn the_legacy_payload_ends_with_one_counted_nul() {
        let bytes = encode("C:\\dir", &strings(&["launcher.exe", "--flag"]));
        assert_eq!(bytes, b"C:\\dir|launcher.exe|--flag\0");
        for (cwd, args) in samples().into_iter().chain([("C:\\none", Vec::new())]) {
            let bytes = encode(cwd, &args);
            assert_eq!(bytes, the_older_plugins_payload(cwd, &args));
            assert_eq!(bytes.last(), Some(&0));
            assert_eq!(bytes.iter().filter(|byte| **byte == 0).count(), 1);
        }
    }

    #[test]
    fn the_payload_an_old_receiver_parses_gives_back_the_arguments_sent() {
        for (cwd, args) in samples() {
            let bytes = encode(cwd, &args);
            assert_eq!(the_older_plugins_receiver(BAR_PAYLOAD, &bytes), Some((cwd.to_string(), args.clone())));
            assert_eq!(the_newer_plugins_receiver(BAR_PAYLOAD, &bytes), Some((cwd.to_string(), args.clone())));
            assert_eq!(request(&the_older_plugins_receiver(BAR_PAYLOAD, &bytes).unwrap().1), request(&args));
        }
    }

    #[test]
    fn the_receiver_reads_the_nul_separated_payload_of_newer_senders() {
        let mut all = samples();
        all.push(("C:\\bars", strings(&["launcher.exe", "one|two", "--name=a|b"])));
        all.push(("C:\\empty-last", strings(&["launcher.exe", ""])));
        all.push(("C:\\none", Vec::new()));
        for (cwd, args) in all {
            let bytes = the_newer_plugins_payload(cwd, &args);
            assert_eq!(decode(1543, &bytes), Some(args.clone()));
            assert_eq!(decode(1543, &bytes), the_newer_plugins_receiver(1543, &bytes).map(|(_, args)| args));
        }
        assert_eq!(decode(1543, b""), Some(Vec::new()));
        assert_eq!(decode(1543, b"C:\\dir\0a\0"), Some(strings(&["a", ""])));
    }

    #[test]
    fn the_receiver_reads_the_bar_separated_payload_of_older_senders() {
        for (cwd, args) in samples() {
            let bytes = the_older_plugins_payload(cwd, &args);
            assert_eq!(decode(1542, &bytes), Some(args.clone()));
            assert_eq!(decode(1542, &bytes), the_newer_plugins_receiver(1542, &bytes).map(|(_, args)| args));
        }
        assert_eq!(decode(1542, b"C:\\dir|a|b\0left|over"), Some(strings(&["a", "b"])));
        assert_eq!(decode(1542, b"C:\\dir|a|b"), Some(strings(&["a", "b"])));
        assert_eq!(decode(1542, b"C:\\dir|\0"), Some(strings(&[""])));
        assert_eq!(decode(1542, b""), Some(Vec::new()));
    }

    #[test]
    fn an_unknown_payload_kind_is_ignored() {
        let bytes = encode("C:\\dir", &strings(&["launcher.exe", QUIT_FOR_UPDATE_FLAG]));
        for kind in [0, 1, 1541, 1544, usize::MAX] {
            assert_eq!(decode(kind, &bytes), None);
            assert_eq!(the_newer_plugins_receiver(kind, &bytes), None);
        }
        assert!(decode(BAR_PAYLOAD, &bytes).is_some());
        assert!(decode(NUL_PAYLOAD, &bytes).is_some());
    }

    #[test]
    fn only_the_exact_quit_flag_means_quit_and_everything_else_means_show() {
        assert_eq!(request(&strings(&["launcher.exe", "--quit-for-update"])), Request::Quit);
        assert_eq!(request(&strings(&["--quit-for-update"])), Request::Quit);
        assert_eq!(request(&strings(&["launcher.exe", "--other", "--quit-for-update", "--more"])), Request::Quit);
        for args in [
            strings(&[]),
            strings(&["launcher.exe"]),
            strings(&["launcher.exe", "--quit-for-update=1"]),
            strings(&["launcher.exe", "--QUIT-FOR-UPDATE"]),
            strings(&["launcher.exe", " --quit-for-update"]),
            strings(&["launcher.exe", "quit-for-update"]),
            strings(&["launcher.exe", "--after-recovery"]),
        ] {
            assert_eq!(request(&args), Request::Show);
        }
    }

    #[test]
    fn a_launch_flag_or_link_names_a_known_game_and_a_quit_still_wins() {
        let link = format!("{}://launch/ZZZ/", super::LINK_SCHEME);
        assert_eq!(request(&strings(&["launcher.exe", LAUNCH_FLAG, "hsr"])), Request::Launch("hsr".to_string()));
        assert_eq!(request(&strings(&["launcher.exe", &link])), Request::Launch("zzz".to_string()));
        assert_eq!(request(&strings(&["launcher.exe", LAUNCH_FLAG, "nothing"])), Request::Show);
        assert_eq!(request(&strings(&["launcher.exe", LAUNCH_FLAG])), Request::Show);
        assert_eq!(request(&strings(&["launcher.exe", LAUNCH_FLAG, "hsr", QUIT_FOR_UPDATE_FLAG])), Request::Quit);
    }

    #[test]
    fn the_quit_flag_is_the_one_setup_passes() {
        let setup = include_str!("../../../../installer/src/win.rs");
        assert!(setup.contains(&format!("const QUIT_FOR_UPDATE_FLAG: &str = \"{QUIT_FOR_UPDATE_FLAG}\";")));
        assert!(setup.contains("cmd.arg(QUIT_FOR_UPDATE_FLAG)"));
    }

    #[test]
    fn a_request_before_the_backend_exists_is_kept_without_waiting_and_served_once_it_does() {
        let dir = TempDir::new("instance-early");
        let app = App::new();
        let wanted = parking_lot::Mutex::new(None);
        let mut served = Vec::new();
        serve(&wanted, &app, request(&strings(&["launcher.exe"])), |_, request| served.push(request));
        assert!(served.is_empty());
        assert_eq!(*wanted.lock(), Some(Request::Show));
        serve_kept(&wanted, &app, |_, request| served.push(request));
        assert!(served.is_empty(), "still no backend, so the start stays kept");
        assert_eq!(*wanted.lock(), Some(Request::Show));
        let config = LauncherConfig::load(dir.path());
        app.set_backend(BackendState::assemble(&app, dir.path().to_path_buf(), config));
        serve_kept(&wanted, &app, |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show]);
        assert_eq!(*wanted.lock(), None);
        serve_kept(&wanted, &app, |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show]);
    }

    #[test]
    fn a_kept_quit_outranks_a_later_show() {
        let app = App::new();
        let wanted = parking_lot::Mutex::new(None);
        let quit = request(&strings(&["launcher.exe", QUIT_FOR_UPDATE_FLAG]));
        serve(&wanted, &app, request(&strings(&["launcher.exe"])), |_, _| {});
        serve(&wanted, &app, quit, |_, _| {});
        serve(&wanted, &app, request(&strings(&["launcher.exe"])), |_, _| {});
        assert_eq!(*wanted.lock(), Some(Request::Quit));
    }

    #[test]
    fn a_show_request_while_the_launcher_leaves_is_ignored_and_a_quit_request_is_not() {
        let dir = TempDir::new("instance-leaving");
        let app = with_a_backend(&dir);
        let wanted = parking_lot::Mutex::new(None);
        let show = request(&strings(&["launcher.exe"]));
        let quit = request(&strings(&["launcher.exe", QUIT_FOR_UPDATE_FLAG]));
        let mut served = Vec::new();
        serve(&wanted, &app, show.clone(), |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show]);
        app.backend().window.begin_exit();
        serve(&wanted, &app, show, |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show]);
        serve(&wanted, &app, quit, |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show, Request::Quit]);
        assert_eq!(*wanted.lock(), None);
    }

    #[test]
    fn a_test_never_uses_the_launchers_own_instance_names() {
        let tests = include_str!("platform.rs").split_once("mod tests {").unwrap().1;
        for public in ["claim", "forward", "release"] {
            assert!(!tests.contains(&format!("{public}()")), "a test calls {public}");
        }
        let listens = ["listen", "("].concat();
        assert_eq!(tests.matches(&listens).count(), tests.matches(&format!("window::{listens}")).count());
        assert_eq!(tests.matches(&["names(IDENT", "IFIER)"].concat()).count(), 1);
        assert_eq!(tests.matches(&[IDENTIFIER, "-si"].concat()).count(), 3);
        assert!(test_names("any").mutex.starts_with("peebify-instance-test-"));
        assert!(!test_names("any").class.contains(IDENTIFIER));
    }

    #[test]
    fn a_second_claim_under_the_same_names_is_second() {
        let names = test_names("second");
        let first = claim_as(&names);
        assert!(first.as_ref().is_some_and(|held| held.0 != 0));
        assert!(claim_as(&names).is_none());
        assert!(claim_as(&names).is_none());
        assert!(claim_as(&test_names("second-other")).is_some());
        drop(first);
    }

    #[test]
    fn a_released_claim_lets_the_next_one_be_first() {
        let names = test_names("released");
        let first = claim_as(&names);
        assert!(first.is_some());
        assert!(claim_as(&names).is_none());
        std::thread::spawn(move || drop(first)).join().unwrap();
        let next = claim_as(&names);
        assert!(next.as_ref().is_some_and(|held| held.0 != 0));
        assert!(claim_as(&names).is_none());
    }
}
