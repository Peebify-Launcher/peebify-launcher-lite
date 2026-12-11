// ------------ Backend Host ------------
// The backend's own handle and the services behind it: the task runtime, the event subscribers, Windows' folders
// and the version.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use peebify_ui::thread::{Running, Ui};
use serde::Serialize;

use crate::backend::BackendState;
use crate::backend::system::{platform, process, tray};

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const IDENTIFIER: &str = "com.peebify.launcher";

// ------------ Runtime ------------
// The one tokio runtime every backend task runs on. It can be reached from any thread.

// Returns the one task runtime, building it on first use.
pub(crate) fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().expect("the task runtime could not be built"))
}

// Starts an async task on the shared runtime from any thread.
pub(crate) fn spawn<F>(task: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    runtime().spawn(task)
}

// Runs blocking work on the shared runtime's blocking pool from any thread.
pub(crate) fn spawn_blocking<F, R>(work: F) -> tokio::task::JoinHandle<R>
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    runtime().spawn_blocking(work)
}

#[cfg(test)]
pub(crate) fn block_on<F: std::future::Future>(task: F) -> F::Output {
    runtime().block_on(task)
}

// ------------ Handle ------------
// What backend code holds: the state once it is built, and the event subscribers.

#[derive(Clone)]
pub(crate) struct App(Arc<Inner>);

struct Inner {
    state: OnceLock<BackendState>,
    subscribers: parking_lot::RwLock<Arc<[Subscriber]>>,
}

impl App {
    // Creates a handle with no backend state and no subscribers yet.
    pub(crate) fn new() -> Self {
        Self(Arc::new(Inner {
            state: OnceLock::new(),
            subscribers: parking_lot::RwLock::new(Arc::from(Vec::new())),
        }))
    }

    // Hands the built backend state to the handle, keeping the first one if called twice.
    pub(crate) fn set_backend(&self, state: BackendState) {
        if self.0.state.set(state).is_err() {
            log::warn!("the backend state was handed over a second time; the first one stays");
        }
    }

    // Returns the backend state, panicking when it is not built yet.
    pub(crate) fn backend(&self) -> &BackendState {
        self.try_backend().expect("the backend state is not built yet")
    }

    // Returns the backend state, or None while it is not built yet.
    pub(crate) fn try_backend(&self) -> Option<&BackendState> {
        self.0.state.get()
    }
}

// ------------ Events ------------
// An event goes to every subscriber in the order they subscribed, on the thread that emits it.

pub(crate) struct Event<'a> {
    pub(crate) name: &'a str,
    pub(crate) payload: &'a serde_json::Value,
    pub(crate) window: Option<&'a str>,
}

type Subscriber = Arc<dyn Fn(&Event<'_>) + Send + Sync>;

impl App {
    // Sends an event with its payload to every subscriber.
    pub(crate) fn emit(&self, event: &str, payload: impl Serialize) -> Result<(), String> {
        self.deliver(None, event, payload)
    }

    // Adds a subscriber that receives every event from now on.
    pub(crate) fn subscribe(&self, subscriber: impl Fn(&Event<'_>) + Send + Sync + 'static) {
        let mut subscribers = self.0.subscribers.write();
        let mut grown = subscribers.to_vec();
        grown.push(Arc::new(subscriber));
        *subscribers = grown.into();
    }

    // Turns the payload into JSON and calls each subscriber in order on this thread.
    fn deliver(&self, window: Option<&str>, name: &str, payload: impl Serialize) -> Result<(), String> {
        let payload = serde_json::to_value(payload).map_err(|e| e.to_string())?;
        let subscribers = Arc::clone(&self.0.subscribers.read());
        let event = Event { name, payload: &payload, window };
        for subscriber in subscribers.iter() {
            subscriber(&event);
        }
        Ok(())
    }
}

// ------------ Folders ------------
// The Windows folders the launcher keeps its data in, and the folder its exe runs from.

// Asks Windows for a known folder's path, or None when it has none.
fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;

    let mut path: *mut u16 = std::ptr::null_mut();
    let found = unsafe { SHGetKnownFolderPath(id, 0, std::ptr::null_mut(), &mut path) };
    let dir = (found == 0).then(|| {
        let len = (0..).take_while(|&i| unsafe { *path.add(i) } != 0).count();
        PathBuf::from(std::ffi::OsString::from_wide(unsafe { std::slice::from_raw_parts(path, len) }))
    });
    unsafe { CoTaskMemFree(path as *const _) };
    dir
}

// Returns the user's roaming AppData folder.
pub(crate) fn roaming_app_data() -> Option<PathBuf> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_RoamingAppData)
}

// Returns the user's Videos folder.
pub(crate) fn videos_dir() -> Option<PathBuf> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Videos)
}

// Returns the user's Downloads folder, or the desktop when Windows names none.
pub(crate) fn downloads_dir() -> Option<PathBuf> {
    known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Downloads)
        .or_else(|| known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Desktop))
}

// Returns the launcher's data folder under roaming AppData, or the debug override when one is set.
pub(crate) fn user_data_dir(roaming: Option<PathBuf>) -> Option<PathBuf> {
    crate::backend::debug_user_data_override().or_else(|| roaming.map(|dir| dir.join("Peebify Launcher")))
}

// Returns the folder the launcher's exe runs from, worked out once.
pub(crate) fn resource_dir() -> Option<&'static Path> {
    static EXE_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    EXE_DIR
        .get_or_init(|| {
            let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
            exe.parent().map(Path::to_path_buf)
        })
        .as_deref()
}

// ------------ Native UI ------------
// Starts the native UI thread and its hang watch, posts jobs to it and shuts it down.
// Holds the launcher's exit, a restart or a Windows sign out until the main thread has run the exit sequence.

const READY_WAIT: Duration = Duration::from_secs(2);
const SESSION_END_WAIT: Duration = Duration::from_secs(5);

static RUNNING: OnceLock<Running> = OnceLock::new();
static UP: AtomicBool = AtomicBool::new(false);
static EXITING: AtomicBool = AtomicBool::new(false);
static SESSION_ENDING: AtomicBool = AtomicBool::new(false);
static EXIT: Latch = Latch::new();

// Starts the UI thread with the views, the second-start window and the tray, then the hang watch.
pub(crate) fn start(host: &App) {
    let host = host.clone();
    peebify_ui::procedure::on_session_end(session_ending);
    let started = peebify_ui::thread::start(move |ui| {
        crate::views::start(&host);
        platform::listen(ui, host);
        tray::prepare(ui);
        UP.store(true, Ordering::SeqCst);
    });
    if let Some(running) = started {
        running.wait_ready(READY_WAIT);
        let _ = RUNNING.set(running);
        process::start();
    }
}

// Starts a bare UI thread with no single instance or tray, for a debug snapshot run.
#[cfg(debug_assertions)]
pub(crate) fn start_bare(build: impl FnOnce(&mut Ui) + Send + 'static) -> bool {
    let started = peebify_ui::thread::start(move |ui| {
        build(ui);
        UP.store(true, Ordering::SeqCst);
    });
    if let Some(running) = started {
        running.wait_ready(READY_WAIT);
        let _ = RUNNING.set(running);
        process::start();
    }
    up()
}

// Tells whether the UI thread has started and built its windows.
pub(crate) fn up() -> bool {
    UP.load(Ordering::SeqCst)
}

// Runs a job on the UI thread, dropping it when the thread never started.
pub(crate) fn post(job: impl FnOnce(&mut Ui) + Send + 'static) {
    if let Some(running) = RUNNING.get() {
        running.poster().post(job);
    }
}

// Marks that the launcher has started leaving.
pub(crate) fn begin_exit() {
    EXITING.store(true, Ordering::SeqCst);
}

// Tells whether the launcher has started leaving.
pub(crate) fn exiting() -> bool {
    EXITING.load(Ordering::SeqCst)
}

// Asks for the exit sequence when Windows signs out and holds the sign out a few seconds for it.
fn session_ending() {
    log::info!("Windows is signing out or shutting down; running the exit sequence first.");
    SESSION_ENDING.store(true, Ordering::SeqCst);
    request_exit(0);
    std::thread::sleep(SESSION_END_WAIT);
}

// Removes the tray icon, stops the UI thread within the time given and releases the single-instance claim.
pub(crate) fn shutdown(within: Duration) {
    tray::remove();
    if SESSION_ENDING.load(Ordering::SeqCst) {
        platform::release();
        return;
    }
    if let Some(running) = RUNNING.get() {
        if !running.stop(within) {
            log::warn!("The native UI thread did not shut down within {} ms.", within.as_millis());
        }
    }
    platform::release();
}

// ------------ Exit Latch ------------
// The main thread waits here until something asks the launcher to end. The first ask decides the exit code and whether
// the exe starts again; later asks change nothing.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Asked {
    code: i32,
    relaunch: bool,
}

struct Latch {
    asked: Mutex<Option<Asked>>,
    set: Condvar,
}

impl Latch {
    // Creates a latch that nothing has asked yet.
    const fn new() -> Latch {
        Latch { asked: Mutex::new(None), set: Condvar::new() }
    }

    // Locks the latch's answer, carrying on even if a holder panicked.
    fn held(&self) -> MutexGuard<'_, Option<Asked>> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // Records the exit code and restart wish and wakes the waiter, ignoring every ask after the first.
    fn ask(&self, code: i32, relaunch: bool) {
        let mut asked = self.held();
        if asked.is_none() {
            *asked = Some(Asked { code, relaunch });
            self.set.notify_all();
        }
    }

    // Blocks until something asks the launcher to end, then returns that ask.
    fn wait(&self) -> Asked {
        let mut asked = self.held();
        loop {
            if let Some(done) = *asked {
                return done;
            }
            asked = self.set.wait(asked).unwrap_or_else(PoisonError::into_inner);
        }
    }

    // Tells whether the first ask wanted the launcher to start again.
    fn relaunch(&self) -> bool {
        self.held().is_some_and(|asked| asked.relaunch)
    }
}

// Asks the launcher to exit with the given code.
pub(crate) fn request_exit(code: i32) {
    EXIT.ask(code, false);
}

// Asks the launcher to exit and start itself again.
pub(crate) fn request_restart() {
    EXIT.ask(0, true);
}

// Blocks the main thread until an exit is asked and returns its exit code.
pub(crate) fn wait_for_exit() -> i32 {
    EXIT.wait().code
}

// Tells whether the exit asked for a restart.
pub(crate) fn relaunch_wanted() -> bool {
    EXIT.relaunch()
}

// Returns the arguments for a restart without the quit-for-update and after-recovery flags.
pub(crate) fn relaunch_args(args: impl IntoIterator<Item = String>) -> Vec<String> {
    args.into_iter()
        .filter(|arg| arg != platform::QUIT_FOR_UPDATE_FLAG && arg != crate::AFTER_RECOVERY_FLAG)
        .collect()
}

// Starts the launcher again with this run's arguments when a restart was asked.
pub(crate) fn relaunch_if_wanted() {
    if !relaunch_wanted() {
        return;
    }
    let started = std::env::current_exe()
        .and_then(|exe| std::process::Command::new(exe).args(relaunch_args(std::env::args().skip(1))).spawn());
    if let Err(e) = started {
        log::warn!("The launcher could not start itself again: {e}");
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Native UI Tests ------------
    // With no UI thread started, as in every test, a post is dropped and a shut-down is harmless and can be repeated.
    // The latch wakes its waiter with the first ask, and a relaunch leaves out the one-shot flags.

    #[test]
    fn a_post_is_dropped_and_a_shut_down_is_harmless_when_the_thread_never_started() {
        static RAN: AtomicBool = AtomicBool::new(false);
        assert!(!up());
        post(|_| RAN.store(true, Ordering::SeqCst));
        shutdown(Duration::ZERO);
        shutdown(Duration::ZERO);
        assert!(!RAN.load(Ordering::SeqCst));
        assert!(!up());
    }

    #[test]
    fn an_ask_wakes_the_waiter_with_its_code() {
        static LATCH: Latch = Latch::new();
        let waiter = std::thread::spawn(|| LATCH.wait());
        std::thread::sleep(Duration::from_millis(20));
        LATCH.ask(3, false);
        assert_eq!(waiter.join().unwrap(), Asked { code: 3, relaunch: false });
        assert!(!LATCH.relaunch());
    }

    #[test]
    fn a_second_ask_changes_nothing() {
        let latch = Latch::new();
        latch.ask(0, true);
        latch.ask(5, false);
        assert_eq!(latch.wait(), Asked { code: 0, relaunch: true });
        assert!(latch.relaunch());
    }

    #[test]
    fn a_relaunch_drops_the_one_shot_flags_and_keeps_the_rest() {
        let args = ["--autostart", platform::QUIT_FOR_UPDATE_FLAG, "名前", "--x"];
        assert_eq!(relaunch_args(args.map(String::from)), ["--autostart", "名前", "--x"]);
        assert!(relaunch_args(Vec::new()).is_empty());
    }
}
