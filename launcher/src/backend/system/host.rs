// ------------ Backend Host ------------
// The backend's own handle and the services behind it: the task runtime, the event subscribers, Windows' folders
// and the version.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use serde::Serialize;

use crate::backend::BackendState;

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
