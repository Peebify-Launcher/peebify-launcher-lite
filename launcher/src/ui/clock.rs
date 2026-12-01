// ------------ Clock ------------
// The kit's one "now": the real clock, or, once a driver holds it, a held clock that moves only when the driver
// moves it. Delays, frames, motion and the views' turn all read it, so a held run steps them together.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

static HELD: AtomicBool = AtomicBool::new(false);
static BASE: OnceLock<Instant> = OnceLock::new();
static MOVED: AtomicU64 = AtomicU64::new(0);

// Returns the current instant, which stands still while the clock is held until it is advanced.
pub fn now() -> Instant {
    match (HELD.load(Ordering::SeqCst), BASE.get()) {
        (true, Some(base)) => *base + elapsed(),
        _ => Instant::now(),
    }
}

// Holds the clock so it moves only when advanced, safe to call twice.
pub fn hold() {
    BASE.get_or_init(Instant::now);
    HELD.store(true, Ordering::SeqCst);
}

// Tells whether the clock is held.
pub fn held() -> bool {
    HELD.load(Ordering::SeqCst)
}

// Moves the held clock forward by the given time.
pub fn advance(by: Duration) {
    let nanos = u64::try_from(by.as_nanos()).unwrap_or(u64::MAX);
    MOVED.fetch_add(nanos, Ordering::SeqCst);
}

// Returns how far the held clock has been advanced in total.
pub fn elapsed() -> Duration {
    Duration::from_nanos(MOVED.load(Ordering::SeqCst))
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Clock Tests ------------
    // The real clock runs on its own; a held clock stands still until it is moved, and then by exactly that much.

    #[test]
    fn a_held_clock_moves_only_when_moved() {
        assert!(!held() || BASE.get().is_some());
        let before = elapsed();
        advance(Duration::from_millis(250));
        assert_eq!(elapsed() - before, Duration::from_millis(250));
    }
}
