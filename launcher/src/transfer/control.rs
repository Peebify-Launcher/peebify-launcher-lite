// ------------ Pause, Cancel and the Gaming Hold ------------
// The controls a running download obeys: the user's pause and cancel, and the hold that stops game downloads while a game runs.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use tokio::sync::Notify;

pub trait Control: Send + Sync {
    // Tells whether the job has been cancelled, which every control must provide.
    fn is_cancelled(&self) -> bool;
    // Returns the run gate behind this control, or nothing when it has none.
    fn gate(&self) -> Option<&RunGate> {
        None
    }
    // Tells whether the job is paused, answering no when the control has no run gate.
    fn is_paused(&self) -> bool {
        self.gate().is_some_and(RunGate::is_paused)
    }
    // Blocks the thread while the job is paused, returning early when it is cancelled.
    fn wait_if_paused(&self) {
        while self.is_paused() && !self.is_cancelled() {
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

// Waits while the job is paused, waking on resume or cancel instead of polling when there is a gate.
pub async fn wait_while_paused<C: Control + ?Sized>(control: &C) {
    if let Some(gate) = control.gate() {
        gate.wait_while_paused().await;
        return;
    }
    while control.is_paused() && !control.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

pub enum FileEvent<'a> {
    Bytes { path: &'a str, delta: u64 },
    Written { delta: u64 },
    FileDone { path: &'a str },
}

pub trait FileHooks: Control {
    // Receives a progress event for a file being written, which every file hook must provide.
    fn event(&self, event: FileEvent);
    // Receives a status line for the user, ignored unless the hooks show it.
    fn status(&self, _message: &str) {}
    // Gives another address to fetch a file from, or nothing to keep the original.
    fn rebase_url(&self, _url: &str) -> Option<String> {
        None
    }
}

// Returns the given error when the job is cancelled, waiting through any pause first.
pub fn check_cancel(control: &dyn Control, message: &str) -> Result<(), String> {
    if control.is_cancelled() {
        return Err(message.to_string());
    }
    control.wait_if_paused();
    if control.is_cancelled() {
        return Err(message.to_string());
    }
    Ok(())
}

pub struct Hold {
    held: AtomicBool,
    epoch: AtomicU64,
    released: Notify,
    wanted: parking_lot::Mutex<u64>,
}

impl Hold {
    // Creates a hold that is not engaged, usable as a static.
    const fn new() -> Self {
        Self {
            held: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            released: Notify::const_new(),
            wanted: parking_lot::Mutex::new(0),
        }
    }

    // Engages the hold after the grace period unless the game closes or the hold is ended first.
    pub fn begin_after(&'static self, grace: Duration) {
        let generation = {
            let mut wanted = self.wanted.lock();
            *wanted += 1;
            if grace.is_zero() {
                self.set(true);
                return;
            }
            *wanted
        };
        std::thread::spawn(move || {
            std::thread::sleep(grace);
            let wanted = self.wanted.lock();
            if *wanted == generation {
                self.set(true);
            }
        });
    }

    // Releases the hold and cancels any grace period still counting down.
    pub fn end(&self) {
        let mut wanted = self.wanted.lock();
        *wanted += 1;
        self.set(false);
    }

    // Engages or releases the hold, starting a new epoch on engage and waking held downloads on release.
    pub fn set(&self, held: bool) {
        let was = self.held.swap(held, Ordering::SeqCst);
        if held && !was {
            self.epoch.fetch_add(1, Ordering::SeqCst);
        }
        if was && !held {
            self.released.notify_waiters();
        }
    }

    // Tells whether the hold is engaged.
    pub fn is_held(&self) -> bool {
        self.held.load(Ordering::SeqCst)
    }

    // Returns how many times the hold has been engaged.
    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }
}

pub static GAMING_HOLD: Hold = Hold::new();

pub struct RunGate {
    paused: AtomicBool,
    cancelled: Arc<AtomicBool>,
    pause_gate: Notify,
    cancel_gate: Notify,
    pause_epoch: AtomicU64,
    holdable: bool,
    hold_override: AtomicU64,
}

impl Default for RunGate {
    // Creates an idle tracker with nothing counted.
    fn default() -> Self {
        Self::new()
    }
}

impl RunGate {
    // Creates a fresh run gate that is not paused or cancelled and obeys the gaming hold.
    pub fn new() -> Self {
        Self::build(true)
    }

    // Creates a run gate that shares an existing cancel flag, choosing whether the gaming hold applies.
    pub fn sharing(cancelled: Arc<AtomicBool>, holdable: bool) -> Self {
        Self {
            cancelled,
            ..Self::build(holdable)
        }
    }

    // Builds an unpaused, uncancelled gate with its own cancel flag.
    fn build(holdable: bool) -> Self {
        Self {
            paused: AtomicBool::new(false),
            cancelled: Arc::new(AtomicBool::new(false)),
            pause_gate: Notify::new(),
            cancel_gate: Notify::new(),
            pause_epoch: AtomicU64::new(0),
            holdable,
            hold_override: AtomicU64::new(0),
        }
    }

    // Returns how many times the user has paused this job.
    pub fn pause_epoch(&self) -> u64 {
        self.pause_epoch.load(Ordering::SeqCst)
    }

    // Returns a number that changes whenever the job is paused or the gaming hold engages.
    pub fn transfer_epoch(&self) -> u64 {
        self.pause_epoch().wrapping_add(GAMING_HOLD.epoch())
    }

    // Returns the shared cancel flag.
    pub fn flag(&self) -> &Arc<AtomicBool> {
        &self.cancelled
    }

    // Tells whether the job has been cancelled.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    // Tells whether the user has paused the job.
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    // Tells whether the gaming hold stops this job, which it does not after the user chose to keep going.
    pub fn is_held(&self) -> bool {
        self.holdable && GAMING_HOLD.is_held() && !self.hold_overridden()
    }

    // Tells whether the job should wait, either paused by the user or held for a running game.
    pub fn is_stopped(&self) -> bool {
        self.is_paused() || self.is_held()
    }

    // Lets this job keep going through the current gaming hold, or takes that choice back.
    pub fn set_hold_override(&self, keep_going: bool) {
        let value = if keep_going { GAMING_HOLD.epoch() + 1 } else { 0 };
        self.hold_override.store(value, Ordering::SeqCst);
        if keep_going {
            GAMING_HOLD.released.notify_waiters();
        }
    }

    // Tells whether the user chose to keep this job going through the current gaming hold.
    pub fn hold_overridden(&self) -> bool {
        self.hold_override.load(Ordering::SeqCst) == GAMING_HOLD.epoch() + 1
    }

    // Clears the pause, the cancel and any hold override so the gate can run a new job.
    pub fn reset(&self) {
        self.paused.store(false, Ordering::SeqCst);
        self.cancelled.store(false, Ordering::SeqCst);
        self.hold_override.store(0, Ordering::SeqCst);
    }

    // Clears the pause without waking anything that waits on it.
    pub fn clear_paused(&self) {
        self.paused.store(false, Ordering::SeqCst);
    }

    // Pauses the job and returns whether it was running before.
    pub fn pause(&self) -> bool {
        let newly = !self.paused.swap(true, Ordering::SeqCst);
        if newly {
            self.pause_epoch.fetch_add(1, Ordering::SeqCst);
        }
        newly
    }

    // Resumes the job, wakes its waiting tasks and returns whether it had been paused.
    pub fn resume(&self) -> bool {
        let was_paused = self.paused.swap(false, Ordering::SeqCst);
        if was_paused {
            self.pause_gate.notify_waiters();
        }
        was_paused
    }

    // Cancels the job and wakes everything waiting on its pause, its cancel or the gaming hold.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.cancel_gate.notify_waiters();
        self.pause_gate.notify_waiters();
        GAMING_HOLD.released.notify_waiters();
    }

    // Waits until the job is resumed or cancelled, returning at once when it is not paused.
    pub async fn wait_while_paused(&self) {
        loop {
            let resumed = self.pause_gate.notified();
            tokio::pin!(resumed);
            resumed.as_mut().enable();
            if !self.is_paused() || self.is_cancelled() {
                return;
            }
            resumed.await;
        }
    }

    // Waits until the job is neither paused nor held, or is cancelled.
    pub async fn wait_while_stopped(&self) {
        loop {
            let resumed = self.pause_gate.notified();
            let released = GAMING_HOLD.released.notified();
            tokio::pin!(resumed);
            tokio::pin!(released);
            resumed.as_mut().enable();
            released.as_mut().enable();
            if !self.is_stopped() || self.is_cancelled() {
                return;
            }
            tokio::select! {
                _ = resumed => {}
                _ = released => {}
            }
        }
    }

    // Runs an operation and returns a cancelled error as soon as the job is cancelled.
    pub async fn cancellable<T, F>(&self, operation: F) -> Result<T, String>
    where
        F: Future<Output = Result<T, String>>,
    {
        tokio::pin!(operation);
        loop {
            let cancelled = self.cancel_gate.notified();
            tokio::pin!(cancelled);
            cancelled.as_mut().enable();
            if self.is_cancelled() {
                return Err("cancelled".to_string());
            }
            tokio::select! {
                outcome = &mut operation => return outcome,
                _ = cancelled => {}
            }
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Pause, Cancel and the Gaming Hold Tests ------------

    #[tokio::test]
    async fn an_overridden_gate_ignores_the_hold_and_an_unheld_gate_never_sees_it() {
        let gate = RunGate::new();
        let mods = RunGate::sharing(Arc::default(), false);
        let epoch = gate.transfer_epoch();
        GAMING_HOLD.set(true);
        assert!(gate.is_held() && gate.is_stopped());
        assert!(!mods.is_held());
        assert_ne!(gate.transfer_epoch(), epoch);
        assert!(!gate.is_paused(), "the hold is not the user's pause");

        gate.set_hold_override(true);
        assert!(!gate.is_stopped());
        gate.wait_while_stopped().await;

        GAMING_HOLD.set(false);
        GAMING_HOLD.set(true);
        assert!(gate.is_held(), "keeping on lasts until that game closes, not through the next");
        GAMING_HOLD.set(false);
        gate.set_hold_override(true);
        gate.reset();
        assert!(!gate.hold_overridden());
    }

    #[test]
    fn the_hold_starts_after_its_grace_and_never_for_a_game_that_closes_within_it() {
        let _hold = crate::testing::hold_lock();
        let grace = Duration::from_millis(150);
        GAMING_HOLD.begin_after(grace);
        assert!(!GAMING_HOLD.is_held(), "downloads keep going through the grace");
        GAMING_HOLD.end();
        std::thread::sleep(grace * 2);
        assert!(!GAMING_HOLD.is_held(), "the game closed within the grace");

        GAMING_HOLD.begin_after(grace);
        GAMING_HOLD.end();
        GAMING_HOLD.begin_after(grace);
        std::thread::sleep(grace * 2);
        assert!(GAMING_HOLD.is_held(), "a game that kept running holds downloads");
        GAMING_HOLD.end();
        assert!(!GAMING_HOLD.is_held());
    }
}
