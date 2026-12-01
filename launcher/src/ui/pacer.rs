// ------------ Frame Pacer ------------
// Frames for the motion the kit steps itself: one thread that sleeps while nothing moves and posts frame jobs.
// When only animated pictures move, it first sleeps until shortly before the soonest one is due.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Dwm::DwmFlush;

use crate::stage::Stage;
use crate::thread::{lock, Ui};
use crate::window::WindowId;
use crate::{flush, image, scroll, surface};

const THREAD_NAME: &str = "native-ui-frames";
const NO_COMPOSITION: Duration = Duration::from_millis(16);
const AHEAD: Duration = Duration::from_millis(20);

// ------------ The Line ------------
// Shared by the UI and pacer threads, with a pending flag so a slow turn gets one job however many frames went by.
// Frames close to the due one stay paced by the compositor, so a picture shows on the same frame as when fully paced.

#[derive(Default)]
struct Wanted {
    on: bool,
    quit: bool,
    until: Option<Instant>,
}

#[derive(Default)]
struct Line {
    wanted: Mutex<Wanted>,
    changed: Condvar,
    pending: AtomicBool,
}

impl Line {
    // Sets whether frames are wanted and wakes the pacer thread, with no deadline to wait for.
    fn want(&self, on: bool, quit: bool) {
        self.want_until(on, quit, None);
    }

    // Sets whether frames are wanted and until when the next can wait, then wakes the pacer thread.
    fn want_until(&self, on: bool, quit: bool, until: Option<Instant>) {
        let mut wanted = lock(&self.wanted);
        (wanted.on, wanted.quit, wanted.until) = (on, wanted.quit || quit, until);
        self.changed.notify_all();
    }

    // Sleeps until shortly before the deadline, waking early when frames stop or the pacer must end.
    fn nap(&self) {
        let mut wanted = lock(&self.wanted);
        while let Some(left) = rest_for(wanted.until, Instant::now()) {
            if !wanted.on || wanted.quit {
                return;
            }
            wanted = self.changed.wait_timeout(wanted, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    // Blocks until frames are wanted or the pacer must end, and tells whether it should keep running.
    fn wait(&self) -> bool {
        let mut wanted = lock(&self.wanted);
        while !wanted.on && !wanted.quit {
            wanted = self.changed.wait(wanted).unwrap_or_else(PoisonError::into_inner);
        }
        !wanted.quit
    }
}

// Returns how long the pacer may sleep before a deadline, or nothing when it is too close.
fn rest_for(until: Option<Instant>, now: Instant) -> Option<Duration> {
    until?.checked_duration_since(now)?.checked_sub(AHEAD).filter(|left| !left.is_zero())
}

// Runs the pacer loop, posting a frame job after each composed frame unless one is already waiting.
fn pace(line: Arc<Line>, flushed: fn() -> bool, tick: impl Fn(Arc<Line>)) {
    while line.wait() {
        line.nap();
        if !flushed() {
            std::thread::sleep(NO_COMPOSITION);
        }
        if !line.pending.swap(true, Ordering::AcqRel) {
            tick(line.clone());
        }
    }
}

// Starts the pacer thread, logging and returning nothing when it cannot be started.
fn spawn(line: Arc<Line>, flushed: fn() -> bool, tick: impl Fn(Arc<Line>) + Send + 'static) -> Option<JoinHandle<()>> {
    let spawned = std::thread::Builder::new().name(THREAD_NAME.to_string()).spawn(move || pace(line, flushed, tick));
    match spawned {
        Ok(handle) => Some(handle),
        Err(error) => {
            log::error!("The native UI's frame pacer could not be started: {error}");
            None
        }
    }
}

// Waits for the next composed frame and tells whether composition was there to wait on.
fn composed() -> bool {
    unsafe { DwmFlush() }.is_ok()
}

// ------------ Frames ------------
// The pacer runs while a window wants frames, a scroll eases or an animated picture plays.
// The UI thread keeps the line so a scroll can wake it, and while the clock is held the driver steps itself.

#[derive(Default)]
struct Pacer {
    counts: Vec<(WindowId, u32)>,
}

thread_local! {
    static LINE: RefCell<Option<Arc<Line>>> = const { RefCell::new(None) };
}

// Returns the line the UI thread keeps, or nothing when no pacer runs.
fn line() -> Option<Arc<Line>> {
    LINE.try_with(|line| line.borrow().clone()).ok().flatten()
}

// Swaps the kept line for another and returns the old one.
fn hold(line: Option<Arc<Line>>) -> Option<Arc<Line>> {
    LINE.try_with(|kept| std::mem::replace(&mut *kept.borrow_mut(), line)).ok().flatten()
}

// Asks the pacer for frames, as a moving scroll does, and tells whether a pacer was there to wake.
pub(crate) fn wake() -> bool {
    line().map(|line| line.want(true, false)).is_some()
}

// Tells whether any window wants frames, a scroll is easing or an animated picture is playing.
fn wanted(ui: &mut Ui) -> bool {
    !ui.slot::<Pacer>().counts.is_empty() || !scroll::moving().is_empty() || image::film::rolling()
}

// Counts one more or one fewer part of a window that wants frames, and starts or rests the pacer to match.
pub fn frames(ui: &mut Ui, window: WindowId, on: bool) {
    count(&mut ui.slot::<Pacer>().counts, window, on);
    keep(ui);
}

// Starts the pacer thread when frames are first wanted and tells the line whether they still are.
pub(crate) fn keep(ui: &mut Ui) {
    let wanted = wanted(ui);
    if wanted && line().is_none() && !crate::clock::held() {
        let poster = ui.poster();
        let line = Arc::new(Line::default());
        let tick = move |line: Arc<Line>| poster.post(move |ui| framed(ui, &line));
        if spawn(line.clone(), composed, tick).is_some() {
            hold(Some(line));
        }
    }
    if let Some(line) = line() {
        line.want(wanted, false);
    }
    ui.on_quit(quit);
}

// Raises or lowers a window's count, dropping the window when its count reaches zero.
fn count<K: PartialEq>(counts: &mut Vec<(K, u32)>, window: K, on: bool) {
    match counts.iter().position(|(kept, _)| *kept == window) {
        Some(at) if on => counts[at].1 += 1,
        Some(at) if counts[at].1 > 1 => counts[at].1 -= 1,
        Some(at) => {
            counts.remove(at);
        }
        None if on => counts.push((window, 1)),
        None => {}
    }
}

// Handles a frame job on the UI thread by stepping everything and telling the line what comes next.
fn framed(ui: &mut Ui, line: &Line) {
    line.pending.store(false, Ordering::Release);
    let on = step(ui);
    line.want_until(on, false, deadline(ui));
}

// Returns the due time of the next picture frame when only pictures move, or nothing otherwise.
fn deadline(ui: &mut Ui) -> Option<Instant> {
    let counted = !ui.slot::<Pacer>().counts.is_empty();
    pictures_only(counted, !scroll::moving().is_empty(), image::film::rolling(), image::film::due())
}

// Returns the due time only when pictures are the sole thing moving.
fn pictures_only(counted: bool, scrolling: bool, rolling: bool, due: Option<Instant>) -> Option<Instant> {
    due.filter(|_| !counted && !scrolling && rolling)
}

// Steps windows that want frames, easing scrolls and moving pictures, and tells if more are wanted.
pub fn step(ui: &mut Ui) -> bool {
    let now = crate::clock::now();
    let windows: Vec<WindowId> = ui.slot::<Pacer>().counts.iter().map(|(window, _)| *window).collect();
    let scrolled = scrolling(ui, &windows);
    flush::frame(ui, now, &windows);
    for window in scrolled {
        flush::scrolled(ui, now, window);
    }
    image::film::roll(ui, now);
    wanted(ui)
}

// Returns windows with an easing scroll not already stepped, forgetting scrolls of closed scenes.
fn scrolling(ui: &mut Ui, counted: &[WindowId]) -> Vec<WindowId> {
    let moving = scroll::moving();
    if moving.is_empty() {
        return Vec::new();
    }
    let (mut live, mut found) = (Vec::new(), Vec::new());
    for window in surface::panes(ui) {
        let Some(serial) = ui.slot::<Stage>().scene(window).map(|scene| scene.serial) else {
            continue;
        };
        live.push(serial);
        if moving.contains(&serial) && !counted.contains(&window) {
            found.push(window);
        }
    }
    scroll::retain(&live);
    found
}

// Tells the pacer thread to end when the UI thread quits.
fn quit(_: &mut Ui) {
    if let Some(line) = hold(None) {
        line.want(false, true);
    }
}

// ------------ Tests ------------

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    use crate::Rect;
    use crate::look::Content;
    use crate::scroll::{Axis, Bar, ScrollLook};
    use crate::thread::seat;

    use super::*;

    // ------------ Frame Pacer Tests ------------
    // The counts, then a real pacer thread whose frame wait only sleeps: one post per waiting job, sleeping and waking.
    // It wakes for a moving scroll, sleeps once it settles, ends when asked, and holds back for a due picture frame.

    pub(crate) fn awake() {
        hold(Some(Arc::new(Line::default())));
    }

    fn slept() -> bool {
        std::thread::sleep(Duration::from_millis(2));
        true
    }

    fn settle_until(done: impl Fn() -> bool) -> bool {
        let until = Instant::now() + Duration::from_secs(5);
        while Instant::now() < until {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn counting(line: &Arc<Line>) -> (Arc<AtomicUsize>, JoinHandle<()>) {
        let ticks = Arc::new(AtomicUsize::new(0));
        let counted = ticks.clone();
        let handle = spawn(line.clone(), slept, move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
        (ticks, handle)
    }

    #[test]
    fn only_pictures_alone_let_the_line_wait_and_it_waits_until_shortly_before_the_due_frame() {
        let now = Instant::now();
        let due = Some(now + Duration::from_millis(100));
        assert_eq!(pictures_only(false, false, true, due), due);
        assert_eq!(pictures_only(true, false, true, due), None);
        assert_eq!(pictures_only(false, true, true, due), None);
        assert_eq!(pictures_only(false, false, false, due), None);
        assert_eq!(pictures_only(false, false, true, None), None);
        assert_eq!(rest_for(due, now), Some(Duration::from_millis(80)));
        assert_eq!(rest_for(Some(now + AHEAD), now), None);
        assert_eq!(rest_for(Some(now), now + Duration::from_millis(5)), None);
        assert_eq!(rest_for(None, now), None);
        let line = Arc::new(Line::default());
        let (ticks, handle) = counting(&line);
        let started = Instant::now();
        line.want_until(true, false, Some(started + Duration::from_millis(120)));
        assert!(settle_until(|| ticks.load(Ordering::SeqCst) == 1));
        assert!(started.elapsed() >= Duration::from_millis(90), "{:?}", started.elapsed());
        line.pending.store(false, Ordering::Release);
        line.want_until(true, false, Some(Instant::now() + Duration::from_secs(30)));
        line.want(true, false);
        assert!(settle_until(|| ticks.load(Ordering::SeqCst) == 2));
        line.want(false, true);
        assert!(settle_until(|| handle.is_finished()) && handle.join().is_ok());
    }

    #[test]
    fn each_window_counts_the_parts_that_want_frames() {
        let mut counts = Vec::new();
        count(&mut counts, 1u32, true);
        count(&mut counts, 1, true);
        count(&mut counts, 2, true);
        assert_eq!(counts, [(1, 2), (2, 1)]);
        count(&mut counts, 2, false);
        count(&mut counts, 2, false);
        count(&mut counts, 1, false);
        assert_eq!(counts, [(1, 1)]);
        count(&mut counts, 1, false);
        count(&mut counts, 3, false);
        assert!(counts.is_empty());
    }

    #[test]
    fn the_pacer_posts_one_job_while_one_waits_and_sleeps_with_nothing_wanted() {
        let line = Arc::new(Line::default());
        let (ticks, handle) = counting(&line);
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(ticks.load(Ordering::SeqCst), 0);
        line.want(true, false);
        assert!(settle_until(|| ticks.load(Ordering::SeqCst) == 1));
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(ticks.load(Ordering::SeqCst), 1);
        line.pending.store(false, Ordering::Release);
        assert!(settle_until(|| ticks.load(Ordering::SeqCst) == 2));
        line.want(false, false);
        line.pending.store(false, Ordering::Release);
        std::thread::sleep(Duration::from_millis(30));
        let idle = ticks.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(ticks.load(Ordering::SeqCst), idle);
        assert!(idle <= 3);
        line.want(false, true);
        assert!(settle_until(|| handle.is_finished()));
        line.want(true, false);
        assert!(handle.join().is_ok());
    }

    #[test]
    fn a_frame_job_clears_its_mark_and_steps_no_window_when_none_has_a_scene() {
        seat::take();
        let waiting = Line::default();
        waiting.pending.store(true, Ordering::Release);
        seat::enter(|ui| framed(ui, &waiting));
        assert!(!waiting.pending.load(Ordering::Acquire));
        assert!(!lock(&waiting.wanted).on);
        awake();
        assert!(wake());
        seat::enter(quit);
        assert!(line().is_none() && !wake());
    }

    #[test]
    fn a_scroll_that_starts_to_move_wakes_the_line_and_it_sleeps_once_the_scroll_settles() {
        seat::take();
        let line = Arc::new(Line::default());
        let (ticks, handle) = counting(&line);
        hold(Some(line.clone()));
        let (mut scene, _) = crate::flush::tests::scene();
        let look = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: false };
        let viewport = scene.add(scene.root(), Content::Scroll(look));
        let content = scene.add(viewport, Content::Group);
        scene.set_rect(viewport, Rect { x: 0.0, y: 0.0, w: 200.0, h: 300.0 });
        scene.set_rect(content, Rect { x: 0.0, y: 0.0, w: 200.0, h: 1000.0 });
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(ticks.load(Ordering::SeqCst), 0);
        assert!(!seat::enter(wanted));
        assert!(scroll::wheel(&mut scene, content, 100.0, 0.0));
        assert!(lock(&line.wanted).on && seat::enter(wanted));
        assert!(settle_until(|| ticks.load(Ordering::SeqCst) == 1));
        let later = Instant::now() + Duration::from_millis(16);
        assert!(scroll::tick(&mut scene, later) && seat::enter(wanted));
        assert!(scroll::offset(&scene, viewport) > 0.0 && scroll::offset(&scene, viewport) < 100.0);
        assert!(scroll::tick(&mut scene, later + Duration::from_secs(2)));
        assert_eq!(scroll::offset(&scene, viewport), 100.0);
        assert!(!seat::enter(wanted));
        seat::enter(|ui| framed(ui, &line));
        assert!(!lock(&line.wanted).on);
        std::thread::sleep(Duration::from_millis(30));
        let idle = ticks.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(ticks.load(Ordering::SeqCst), idle);
        assert!(idle <= 2);
        seat::enter(quit);
        assert!(settle_until(|| handle.is_finished()) && handle.join().is_ok());
    }
}
