// ------------ Shared Clock ------------
// One shared 30 second clock so every "5m ago" label on screen moves together, paused while the window is hidden.
// A snapshot run pins now, the time zone (UTC) and the locale (en-US) to its fixture.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use peebify_ui::thread::{Delay, Ui};

use crate::views::app::{self, Windows};
use crate::views::store::Changed;

const TICK: Duration = Duration::from_secs(30);

// Returns the current time in milliseconds, or the snapshot's pinned time during a snapshot run.
pub fn now_ms() -> f64 {
    #[cfg(debug_assertions)]
    if let Some(ms) = super::snapshot::now_ms() {
        return ms;
    }
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |since| since.as_millis() as f64)
}

// Tells whether a snapshot run has pinned the clock, time zone and locale.
#[cfg(debug_assertions)]
pub fn pinned() -> bool {
    super::snapshot::active()
}

// Tells whether a snapshot run pinned the clock, which never happens in a release build.
#[cfg(not(debug_assertions))]
pub fn pinned() -> bool {
    false
}

// ------------ Clock Rules ------------
// Who is watching and whether the clock is held, and what each change asks of the timer.

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Nothing,
    Start,
    Stop,
    TickAndStart,
}

#[derive(Default)]
struct Clock {
    watchers: u32,
    suspended: bool,
    running: bool,
}

impl Clock {
    // Adds a watcher and starts the clock if it was the first one and nothing holds it.
    fn watch(&mut self) -> Step {
        self.watchers += 1;
        self.start()
    }

    // Removes a watcher and stops the clock once nobody watches, safe to call too often.
    fn unwatch(&mut self) -> Step {
        self.watchers = self.watchers.saturating_sub(1);
        if self.watchers == 0 && self.running {
            self.running = false;
            return Step::Stop;
        }
        Step::Nothing
    }

    // Holds or releases the clock, ticking at once on release when someone is watching.
    fn suspend(&mut self, value: bool) -> Step {
        if self.suspended == value {
            return Step::Nothing;
        }
        self.suspended = value;
        if value {
            let was = std::mem::take(&mut self.running);
            return if was { Step::Stop } else { Step::Nothing };
        }
        if self.start() == Step::Start {
            Step::TickAndStart
        } else {
            Step::Nothing
        }
    }

    // Starts the clock unless it runs already, is held or has no watchers.
    fn start(&mut self) -> Step {
        if self.running || self.suspended || self.watchers == 0 {
            return Step::Nothing;
        }
        self.running = true;
        Step::Start
    }
}

// ------------ The Timer ------------
// The clock's state on the UI thread, the time it last read, and the one turn per open views window each tick runs.

#[derive(Default)]
struct Shared {
    clock: Clock,
    now: f64,
    timer: Option<Delay>,
}

// Returns the time the shared clock last read, reading the wall clock the first time.
pub fn now(ui: &mut Ui) -> f64 {
    let shared = ui.slot::<Shared>();
    if shared.now == 0.0 {
        shared.now = now_ms();
    }
    shared.now
}

// Starts watching the shared clock for a screen that shows relative times.
pub fn watch_now(ui: &mut Ui) {
    let step = ui.slot::<Shared>().clock.watch();
    if step == Step::Start {
        ui.slot::<Shared>().now = now_ms();
    }
    apply(ui, step);
}

// Stops watching the shared clock, stopping its timer once nobody watches.
pub fn unwatch_now(ui: &mut Ui) {
    let step = ui.slot::<Shared>().clock.unwatch();
    apply(ui, step);
}

// Holds the shared clock while the window is hidden, or releases it with an immediate tick.
pub fn set_now_suspended(ui: &mut Ui, value: bool) {
    let step = ui.slot::<Shared>().clock.suspend(value);
    apply(ui, step);
}

// Arms, cancels or fires the timer as a clock change asks.
fn apply(ui: &mut Ui, step: Step) {
    match step {
        Step::Nothing => {}
        Step::Start => arm(ui, TICK),
        Step::Stop => {
            if let Some(timer) = ui.slot::<Shared>().timer.take() {
                ui.cancel(timer);
            }
        }
        Step::TickAndStart => arm(ui, Duration::ZERO),
    }
}

// Replaces any pending timer with one that ticks after the given delay.
fn arm(ui: &mut Ui, delay: Duration) {
    if let Some(old) = ui.slot::<Shared>().timer.take() {
        ui.cancel(old);
    }
    let timer = ui.after(delay, tick);
    ui.slot::<Shared>().timer = Some(timer);
}

// Reads the time, tells every open views window that now moved and arms the next tick.
fn tick(ui: &mut Ui) {
    let shared = ui.slot::<Shared>();
    shared.timer = None;
    if !shared.clock.running {
        return;
    }
    shared.now = now_ms();
    let windows: Vec<_> = ui.slot::<Windows>().screens.iter().map(|(window, _)| *window).collect();
    for window in windows {
        app::with(ui, window, |cx, _| cx.stores.changed.insert(Changed::NOW));
    }
    if ui.slot::<Shared>().clock.running {
        arm(ui, TICK);
    }
}

// ------------ Tests ------------
// The clock runs only while someone watches and nothing holds it, and coming back from a hold ticks at once.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_watcher_starts_it_and_the_last_one_stops_it() {
        let mut clock = Clock::default();
        assert_eq!(clock.watch(), Step::Start);
        assert_eq!(clock.watch(), Step::Nothing);
        assert_eq!(clock.unwatch(), Step::Nothing);
        assert_eq!(clock.unwatch(), Step::Stop);
        assert_eq!(clock.unwatch(), Step::Nothing);
        assert_eq!(clock.watch(), Step::Start);
    }

    #[test]
    fn a_hold_stops_it_and_its_end_ticks_at_once() {
        let mut clock = Clock::default();
        clock.watch();
        assert_eq!(clock.suspend(true), Step::Stop);
        assert_eq!(clock.suspend(true), Step::Nothing);
        assert_eq!(clock.watch(), Step::Nothing);
        assert_eq!(clock.suspend(false), Step::TickAndStart);
        assert!(clock.running);
    }

    #[test]
    fn nobody_watching_means_no_tick_after_a_hold() {
        let mut clock = Clock::default();
        assert_eq!(clock.suspend(true), Step::Nothing);
        assert_eq!(clock.suspend(false), Step::Nothing);
        assert!(!clock.running);
    }

    #[test]
    fn the_wall_clock_reads_milliseconds() {
        assert!(now_ms() > 1_700_000_000_000.0);
    }
}
