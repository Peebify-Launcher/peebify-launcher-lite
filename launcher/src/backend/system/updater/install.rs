// ------------ Installing Updates ------------
// Hands the checked setup over in /UPDATE mode, tried once per build for an automatic install, and the startup gate
// that installs an unpacked newer update before the main window shows.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::backend::{ok_response, ok_with};
use super::super::host::{self, App};
use super::{
    auto_install_blocker, auto_install_chosen, auto_order_allowed, checks_on, drop_unannounced_offer, forget_offer,
    order_of, rollback_allowed, verify_ready, Ready, VersionOrder, ALREADY_CURRENT, ATTEMPT_MARKER_NAME,
    AUTO_INSTALL_ATTEMPTS, AUTO_NOT_NEWER, DAMAGED, GATE_REVEAL_GRACE, INSTALL_SPAWNED, LAST_ERROR, NOTHING_READY,
    OFFER, SETUP_WONT_START, STAGED_DIR_NAME, STAGE_STAMP_NAME, STARTUP_UPDATE_ACTIVE,
};
use super::download::{
    applies, discard, install_dir, read_json, ready_on_disk, setup_path, still_whole, updates_dir, write_json,
};

// ------------ Installing ------------
// Setup runs in /UPDATE mode with this process and folder, waits for the exit, swaps the version in and reopens it.
// An automatic install takes only a newer version, once per build, without a window on a hidden boot launch.

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct AttemptMarker {
    version: String,
    sha512_base64: String,
    attempts: u32,
    #[serde(default)]
    from_version: String,
}

impl AttemptMarker {
    // Tells whether this marker is for the same update and the same running version.
    pub(super) fn covers(&self, ready: &Ready, local_version: &str) -> bool {
        self.version == ready.release.version
            && self.sha512_base64 == ready.sha512_base64
            && self.from_version == local_version
    }

    // Tells whether the automatic install attempts for the release are used up.
    pub(super) fn exhausted(&self) -> bool {
        self.attempts >= AUTO_INSTALL_ATTEMPTS
    }
}

// Reads the saved record of automatic install attempts, if any.
pub(super) fn read_attempts(dir: &Path) -> Option<AttemptMarker> {
    read_json(&dir.join(ATTEMPT_MARKER_NAME))
}

// Counts one more install attempt for this update from this version and saves it.
pub(super) fn record_attempt(dir: &Path, ready: &Ready, local_version: &str) -> Result<(), String> {
    let attempts =
        read_attempts(dir).filter(|marker| marker.covers(ready, local_version)).map_or(0, |marker| marker.attempts);
    let marker = AttemptMarker {
        version: ready.release.version.clone(),
        sha512_base64: ready.sha512_base64.clone(),
        attempts: attempts.saturating_add(1),
        from_version: local_version.to_string(),
    };
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    write_json(&dir.join(ATTEMPT_MARKER_NAME), &marker)
}

// Tells whether this update already used up its automatic install attempts.
pub(super) fn auto_attempts_exhausted(dir: &Path, ready: &Ready) -> bool {
    read_attempts(dir).is_some_and(|marker| marker.covers(ready, host::VERSION) && marker.exhausted())
}

// Tells whether start-on-boot is on with a minimized or tray start.
pub(super) fn boot_action_hides_window(start_on_boot: &Value, action: &Value) -> bool {
    *start_on_boot == Value::Bool(true) && matches!(action.as_str(), Some("minimized") | Some("tray"))
}

// Tells whether this is a boot start that keeps the window hidden.
fn boot_launch_stays_hidden(app: &App) -> bool {
    super::super::platform::is_boot_launch()
        && app.try_backend().is_some_and(|state| {
            boot_action_hides_window(
                &state.config.get("behavior.startOnBoot"),
                &state.config.get("behavior.startOnBootAction"),
            )
        })
}

// Builds setup's /UPDATE arguments with this process and the install folder, silent when headless.
pub(super) fn setup_args(pid: u32, install_dir: &Path, headless: bool) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> =
        vec!["/UPDATE".into(), "--pid".into(), pid.to_string().into(), "--install-dir".into(), install_dir.into()];
    if headless {
        args.push("/S".into());
    }
    args
}

// Starts setup detached from the launcher so it survives the exit.
fn spawn_setup(setup: &Path, args: Vec<std::ffi::OsString>) -> Result<(), String> {
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    use std::os::windows::process::CommandExt;

    let mut command = std::process::Command::new(setup);
    command.args(args).creation_flags(DETACHED_PROCESS);
    if let Some(dir) = setup.parent() {
        command.current_dir(dir);
    }
    command.spawn().map(|_| ()).map_err(|e| format!("failed to start setup: {e}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InstallOutcome {
    Spawned,
    AutoExhausted,
}

// Hands off to setup once, and lets a later try run again when it did not start.
pub(super) async fn install_and_restart(app: &App, auto: bool) -> Result<InstallOutcome, String> {
    if INSTALL_SPAWNED.swap(true, Ordering::SeqCst) {
        log::info!("install-and-restart: setup already started, ignoring.");
        return Ok(InstallOutcome::Spawned);
    }
    let result = hand_off(app, auto).await;
    if result != Ok(InstallOutcome::Spawned) {
        INSTALL_SPAWNED.store(false, Ordering::SeqCst);
    }
    result
}

// Checks the offered update once more, starts setup and exits the launcher, refusing what may not install.
async fn hand_off(app: &App, auto: bool) -> Result<InstallOutcome, String> {
    let ready = OFFER.read().clone().ok_or(NOTHING_READY)?;
    let dir = updates_dir(app).ok_or(NOTHING_READY)?;
    let order = order_of(&ready);
    match order {
        VersionOrder::Same => return Err(ALREADY_CURRENT.into()),
        VersionOrder::RemoteOlder if !rollback_allowed(app) => {
            return Err(format!(
                "Peebify {} is older than your v{} and rolling back is turned off.",
                ready.release.version,
                host::VERSION
            ));
        }
        _ => {}
    }
    if !auto_order_allowed(auto, order) {
        log::warn!("install-and-restart: automatic install of v{} refused, it is not newer", ready.release.version);
        return Err(AUTO_NOT_NEWER.into());
    }
    if auto && auto_attempts_exhausted(&dir, &ready) {
        log::warn!(
            "install-and-restart: automatic update to v{} skipped, it already failed once",
            ready.release.version
        );
        return Ok(InstallOutcome::AutoExhausted);
    }
    if !still_whole(&dir, &ready).await {
        log::warn!("install-and-restart: the downloaded v{} no longer matches its signature", ready.release.version);
        forget_offer(app, "the download is damaged");
        discard(&dir);
        return Err(DAMAGED.into());
    }
    let install = install_dir().ok_or(SETUP_WONT_START)?;
    let visible = super::super::window_manager::main_view().is_some_and(|view| view.visible.unwrap_or(false));
    let headless = auto && !visible && boot_launch_stays_hidden(app);
    if let Err(e) = record_attempt(&dir, &ready, host::VERSION) {
        log::warn!("install-and-restart: could not record the update attempt: {e}");
    }
    spawn_setup(&setup_path(&dir, &ready), setup_args(std::process::id(), &install, headless)).map_err(|e| {
        log::warn!("install-and-restart: {e}");
        SETUP_WONT_START.to_string()
    })?;

    if let Some(state) = app.try_backend() {
        state.window.begin_exit();
    }
    super::super::window_manager::hide_main();
    log::info!("install-and-restart: setup is installing v{}, exiting", ready.release.version);
    super::super::logger::flush();

    let app = app.clone();
    host::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        if let Some(state) = app.try_backend() {
            state.game.playtime.checkpoint();
        }
        super::super::logger::end_session("update handoff");
        super::super::window_manager::exit(0);
    });
    Ok(InstallOutcome::Spawned)
}

// Installs the offered update for the window, deferring an automatic one while something runs.
pub(crate) async fn restart_and_install_update(app: &App, args: &[Value]) -> Result<Value, String> {
    log::info!("Restart and update triggered from the views.");
    let auto = args.first().and_then(|params| params.get("auto")).and_then(Value::as_bool) == Some(true);
    if auto {
        if let Some(reason) = auto_install_blocker(app) {
            log::info!("Automatic launcher update deferred because {reason}.");
            return Ok(ok_with(json!({ "deferred": true })));
        }
    }
    match install_and_restart(app, auto).await {
        Ok(InstallOutcome::Spawned) => Ok(ok_response()),
        Ok(InstallOutcome::AutoExhausted) => Ok(ok_with(json!({ "deferred": true, "exhausted": true }))),
        Err(e) => {
            log::error!("updater.installAndRestart failed: {e}");
            *LAST_ERROR.write() = Some(e.clone());
            Ok(json!({ "success": false, "error": e }))
        }
    }
}

// ------------ Startup Gate ------------
// With automatic updates, a newer update already unpacked installs at the next start before the main window shows.
// The gate holds the window back while setup takes over, and lets it show if setup does not start.

// Reads the version stamped on the unpacked update beside the install, if any.
fn stamped_version(install: &Path) -> Option<String> {
    let stamp: Value = read_json(&install.join(STAGED_DIR_NAME).join(STAGE_STAMP_NAME))?;
    stamp["version"].as_str().map(str::to_string)
}

// Returns the downloaded update when it is newer, signed, unpacked and still has automatic attempts left.
fn staged_startup_update(app: &App) -> Option<Ready> {
    if !applies() || !checks_on(app) {
        return None;
    }
    let dir = updates_dir(app)?;
    let ready = ready_on_disk(&dir)?;
    let staged = install_dir().and_then(|install| stamped_version(&install));
    let usable = verify_ready(&ready).is_ok()
        && order_of(&ready) == VersionOrder::RemoteNewer
        && staged.as_deref() == Some(ready.release.version.as_str())
        && !auto_attempts_exhausted(&dir, &ready);
    usable.then_some(ready)
}

// Tells whether the main window is held back for a start-up install.
pub(crate) fn startup_update_active() -> bool {
    STARTUP_UPDATE_ACTIVE.load(Ordering::SeqCst)
}

// Holds the main window back when an unpacked update will install at start, and tells whether it did.
pub(crate) fn begin_startup_update_gate(app: &App) -> bool {
    let Some(state) = app.try_backend() else {
        return false;
    };
    if !auto_install_chosen(&state.config.get("behavior.updateBehavior")) || boot_launch_stays_hidden(app) {
        return false;
    }
    if auto_install_blocker(app).is_some() || staged_startup_update(app).is_none() {
        return false;
    }
    STARTUP_UPDATE_ACTIVE.store(true, Ordering::SeqCst);
    log::info!("Holding the main window to install the update unpacked in the background.");
    true
}

// Lets the held main window show, after a short grace when the view has not signalled yet.
fn release_startup_update_gate(app: &App) {
    if !STARTUP_UPDATE_ACTIVE.swap(false, Ordering::SeqCst) {
        return;
    }
    let Some(state) = app.try_backend() else {
        return;
    };
    let window = state.window.clone();
    if window.renderer_signaled() {
        window.ready_to_show(super::super::window_manager::ReadySource::GateRelease);
        return;
    }
    host::spawn(async move {
        tokio::time::sleep(GATE_REVEAL_GRACE).await;
        window.ready_to_show(super::super::window_manager::ReadySource::GateRelease);
    });
}

pub(super) struct StartupGateGuard {
    app: App,
    armed: bool,
}

impl StartupGateGuard {
    // Makes a guard that releases the start-up window hold when dropped.
    pub(super) fn new(app: &App) -> Self {
        Self { app: app.clone(), armed: true }
    }

    // Keeps the start-up window hold in place because setup took over.
    pub(super) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StartupGateGuard {
    // Releases the start-up window hold unless the guard was disarmed.
    fn drop(&mut self) {
        if self.armed {
            release_startup_update_gate(&self.app);
        }
    }
}

// Installs the unpacked update before the window opens, and tells whether setup started.
pub(super) async fn run_startup_auto_update(app: &App) -> bool {
    let Some(ready) = staged_startup_update(app) else {
        return false;
    };
    log::info!(
        "Pre-window update: v{} -> v{}, unpacked in the background, handing off to setup before launch.",
        host::VERSION,
        ready.release.version
    );
    *OFFER.write() = Some(ready.clone());
    match install_and_restart(app, true).await {
        Ok(InstallOutcome::Spawned) => true,
        Ok(InstallOutcome::AutoExhausted) => {
            drop_unannounced_offer(&ready);
            false
        }
        Err(e) => {
            log::warn!("Pre-window update could not start setup: {e}");
            drop_unannounced_offer(&ready);
            false
        }
    }
}
