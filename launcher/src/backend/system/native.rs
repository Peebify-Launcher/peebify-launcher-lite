// ------------ Native UI ------------
// Starts the native UI thread and its hang watch, posts jobs to it and shuts it down.
// Holds the launcher's exit, a restart or a Windows sign out until the main thread has run the exit sequence.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use peebify_ui::thread::{Running, Ui};

use super::host::App;
use super::{hang_watch, instance, tray};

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
        instance::listen(ui, host);
        tray::prepare(ui);
        UP.store(true, Ordering::SeqCst);
    });
    if let Some(running) = started {
        running.wait_ready(READY_WAIT);
        let _ = RUNNING.set(running);
        hang_watch::start();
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
        hang_watch::start();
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
        instance::release();
        return;
    }
    if let Some(running) = RUNNING.get() {
        if !running.stop(within) {
            log::warn!("The native UI thread did not shut down within {} ms.", within.as_millis());
        }
    }
    instance::release();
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

// Returns the arguments for a restart without the quit-for-update flag.
pub(crate) fn relaunch_args(args: impl IntoIterator<Item = String>) -> Vec<String> {
    args.into_iter()
        .filter(|arg| arg != instance::QUIT_FOR_UPDATE_FLAG)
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
// With no UI thread started, as in every test, a post is dropped and a shut-down is harmless and can be repeated. The
// latch wakes its waiter with the first ask, and a relaunch leaves out the one-shot flags.

#[cfg(test)]
mod tests {
    use super::*;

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
        let args = ["--autostart", instance::QUIT_FOR_UPDATE_FLAG, "名前", "--x"];
        assert_eq!(relaunch_args(args.map(String::from)), ["--autostart", "名前", "--x"]);
        assert!(relaunch_args(Vec::new()).is_empty());
    }
}
