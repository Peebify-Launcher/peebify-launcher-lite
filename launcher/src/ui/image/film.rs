// ------------ Films ------------
// An animated picture on the UI thread: its frames on the graphics card or its stream, each node's roll stepping
// through them on the frame pacer while the node is seen, and the budget for frames kept on the card.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::UI::Composition::CompositionDrawingSurface;

use crate::decode::Pixels;
use crate::image::animated::{frame_bytes, Fed, Feed, Reel, Spec};
use crate::image::{with, Entry, Held, Images, Key};
use crate::look::{Content, Display};
use crate::scene::{NodeId, Scene};
use crate::thread::Ui;
use crate::{devices, motion, pacer, stage, surface, window, Rect};

const FILM_BYTES: u64 = 160 * 1024 * 1024;
const BEHIND: Duration = Duration::from_secs(1);

// ------------ Films And Their Budget ------------
// Held reels upload later frames as surfaces, within 160 MiB across pictures (80 on shared memory), oldest out first.
// A reel that still does not fit, or fails to upload, plays streamed, so it never turns into a still.

enum Reeled {
    Held(Vec<CompositionDrawingSurface>, Vec<u32>),
    Streamed(Arc<Spec>),
}

pub(crate) struct Film {
    reeled: Reeled,
    first: u32,
    plays: Option<u32>,
    pub(super) bytes: u64,
}

// Returns which spare films to drop so new frames fit the budget, or none when they cannot fit.
pub(crate) fn making_room(films: &[(u64, bool, u64)], bytes: u64, budget: u64) -> Option<Vec<usize>> {
    let mut held: u64 = films.iter().map(|film| film.0).sum();
    let mut spare: Vec<usize> = (0..films.len()).filter(|at| films[*at].1).collect();
    spare.sort_by_key(|at| films[*at].2);
    let mut gone = Vec::new();
    for at in spare {
        if held + bytes <= budget {
            break;
        }
        held -= films[at].0;
        gone.push(at);
    }
    (held + bytes <= budget).then_some(gone)
}

impl Images {
    // Drops spare films to make room for new frames, telling whether they fit and which slots were freed.
    fn room(&mut self, bytes: u64) -> (bool, Vec<u64>) {
        let films: Vec<(Key, (u64, bool, u64))> = self
            .entries
            .iter()
            .filter_map(|(key, entry)| match &entry.held {
                Held::Ready(picture) => {
                    picture.film.as_ref().map(|film| (key.clone(), (film.bytes, entry.users == 0, entry.used)))
                }
                _ => None,
            })
            .collect();
        let sizes: Vec<(u64, bool, u64)> = films.iter().map(|(_, film)| *film).collect();
        let Some(gone) = making_room(&sizes, bytes, FILM_BYTES / devices::budget_share()) else {
            return (false, Vec::new());
        };
        let mut slots = Vec::new();
        for at in gone {
            if let Some(Entry { held: Held::Ready(picture), .. }) = self.entries.remove(&films[at].0) {
                slots.extend(picture.slot);
            }
        }
        (true, slots)
    }
}

// Returns a film that streams its frames from the decode spec.
fn streamed(spec: &Arc<Spec>, first: u32, plays: Option<u32>) -> Option<Rc<Film>> {
    Some(Rc::new(Film { reeled: Reeled::Streamed(spec.clone()), first, plays, bytes: 0 }))
}

// Uploads a held reel's frames as a film within the budget, or streams it when there is no room.
pub(super) fn film(ui: &mut Ui, reel: &Reel) -> Option<Rc<Film>> {
    let (frames, delays, plays, spec) = match reel {
        Reel::Streamed { first, plays, spec } => return streamed(spec, *first, *plays),
        Reel::Held { frames, delays, plays, spec } => (frames, delays, *plays, spec),
    };
    let first = delays.first().copied().unwrap_or_default();
    let bytes: u64 = frames.iter().map(|frame| frame_bytes((frame.w, frame.h))).sum();
    let (room, slots) = with(|images| images.room(bytes)).unwrap_or((false, Vec::new()));
    if !slots.is_empty() {
        let shared = stage::devices(ui);
        let mut devices = shared.try_borrow_mut().ok();
        if let Some(current) = devices.as_mut().and_then(|devices| devices.current()) {
            slots.into_iter().for_each(|slot| current.forget(slot));
        }
    }
    if !room {
        log::info!("An animated picture plays streamed: the frames kept on the graphics card are at their budget");
        return streamed(spec, first, plays);
    }
    let mut surfaces = Vec::with_capacity(frames.len());
    for pixels in frames {
        match devices::upload_large(ui, pixels.w, pixels.h, &pixels.data) {
            Some(surface) => surfaces.push(surface),
            None => return streamed(spec, first, plays),
        }
    }
    Some(Rc::new(Film { reeled: Reeled::Held(surfaces, delays.clone()), first, plays, bytes }))
}

// ------------ Playback ------------
// A frame shows until its delay is up and the next is ready; a film over a second behind restarts its timing.
// The clock holds while the node is unseen, and under reduced motion it goes back to its first frame.

pub(crate) enum Step<F> {
    Ready(usize, u32, F),
    Waiting,
    Ended,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Show<F> {
    First,
    Frame(usize, F),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Playback {
    at: usize,
    ends: Option<Instant>,
    paused: Option<Instant>,
    played: u32,
    over: bool,
}

// Returns the milliseconds as a duration.
fn ms(ms: u32) -> Duration {
    Duration::from_millis(u64::from(ms))
}

impl Playback {
    // Advances playback to the frame due now, skipping late frames, and tells whether the film still plays.
    pub(crate) fn next<F>(
        &mut self,
        now: Instant,
        seen: bool,
        calm: bool,
        first: u32,
        mut after: impl FnMut(usize, u32) -> Step<F>,
    ) -> (Option<Show<F>>, bool) {
        if calm || !seen {
            self.paused.get_or_insert(now);
            if calm && self.at != 0 {
                (self.at, self.ends) = (0, None);
                return (Some(Show::First), false);
            }
            return (None, false);
        }
        if let (Some(paused), Some(ends)) = (self.paused.take(), self.ends.as_mut()) {
            *ends += now.saturating_duration_since(paused);
        }
        if self.over {
            return (None, false);
        }
        let mut ends = *self.ends.get_or_insert(now + ms(first));
        let mut shown = None;
        while now >= ends {
            match after(self.at, self.played) {
                Step::Ready(index, delay, frame) => {
                    if index == 0 {
                        self.played += 1;
                    }
                    self.at = index;
                    ends += ms(delay);
                    if now.saturating_duration_since(ends) > BEHIND {
                        ends = now + ms(delay);
                    }
                    shown = Some(if index == 0 { Show::First } else { Show::Frame(index, frame) });
                }
                Step::Waiting => break,
                Step::Ended => {
                    self.over = true;
                    break;
                }
            }
        }
        self.ends = Some(ends);
        (shown, !self.over)
    }

    // Returns when the next frame is due, or none while paused or after the last play.
    pub(crate) fn due(&self) -> Option<Instant> {
        self.ends.filter(|_| !self.over && self.paused.is_none())
    }
}

// Returns the next step of a held film: the next frame, back to the first, or the end after its last play.
pub(crate) fn held_step(delays: &[u32], plays: Option<u32>, at: usize, played: u32) -> Step<usize> {
    let next = at + 1;
    match (next < delays.len(), plays.is_some_and(|plays| played + 1 >= plays)) {
        (true, _) => Step::Ready(next, delays[next], next),
        (false, true) => Step::Ended,
        (false, false) => Step::Ready(0, delays.first().copied().unwrap_or_default(), 0),
    }
}

// ------------ Rolls ------------
// A stream's roll refills two surfaces in turn, so the frame on screen is never the one being written.

pub(crate) enum Frame {
    Surface(CompositionDrawingSurface),
    Pixels(Pixels),
}

thread_local! {
    static ROLLS: Cell<usize> = const { Cell::new(0) };
    static RESTING: Cell<bool> = const { Cell::new(false) };
    static WANTED: Cell<bool> = const { Cell::new(false) };
    static DUE: Cell<Option<Instant>> = const { Cell::new(None) };
}

pub(crate) struct Roll {
    film: Rc<Film>,
    first: CompositionDrawingSurface,
    play: Playback,
    feed: Option<Feed>,
    spare: [Option<CompositionDrawingSurface>; 2],
    front: usize,
}

impl Roll {
    // Starts a node's roll of a film from its first frame, counting it among the rolls.
    pub(super) fn new(film: Rc<Film>, first: CompositionDrawingSurface) -> Roll {
        let _ = ROLLS.try_with(|rolls| rolls.set(rolls.get() + 1));
        Roll { film, first, play: Playback::default(), feed: None, spare: [None, None], front: 1 }
    }

    // Tells whether this roll already plays that very film.
    pub(super) fn plays(&self, film: &Rc<Film>) -> bool {
        Rc::ptr_eq(&self.film, film)
    }

    // Steps the roll to the frame due now, starting a stream once seen, and tells if it still plays.
    pub(super) fn next(&mut self, now: Instant, seen: bool, calm: bool) -> (Option<Frame>, bool) {
        let (first, plays) = (self.film.first, self.film.plays);
        let (shown, going) = match &self.film.reeled {
            Reeled::Held(frames, delays) => {
                let (shown, going) =
                    self.play.next(now, seen, calm, first, |at, played| held_step(delays, plays, at, played));
                let frame = shown.map(|shown| match shown {
                    Show::First => self.first.clone(),
                    Show::Frame(at, _) => frames.get(at - 1).cloned().unwrap_or_else(|| self.first.clone()),
                });
                (frame.map(Frame::Surface), going)
            }
            Reeled::Streamed(spec) => {
                if seen && !calm && self.feed.is_none() {
                    self.feed = Some(Feed::start(spec.clone(), plays));
                }
                let feed = self.feed.as_ref();
                let (shown, going) = self.play.next(now, seen, calm, first, |_, _| match feed.map(Feed::take) {
                    Some(Fed::Frame(at, delay, pixels)) => Step::Ready(at, delay, pixels),
                    Some(Fed::Ended) => Step::Ended,
                    Some(Fed::Waiting) | None => Step::Waiting,
                });
                let frame = shown.map(|shown| match shown {
                    Show::First => Frame::Surface(self.first.clone()),
                    Show::Frame(_, pixels) => Frame::Pixels(pixels),
                });
                (frame, going)
            }
        };
        (shown, going)
    }

    // Returns when the roll's next frame is due, or none while paused or ended.
    pub(super) fn due(&self) -> Option<Instant> {
        self.play.due()
    }

    // Returns the surface not on screen, for the next streamed frame to be written into.
    pub(super) fn back(&self) -> Option<CompositionDrawingSurface> {
        self.spare[1 - self.front].clone()
    }

    // Makes the freshly filled surface the one on screen.
    pub(super) fn filled(&mut self, surface: CompositionDrawingSurface) {
        self.front = 1 - self.front;
        self.spare[self.front] = Some(surface);
    }
}

impl Drop for Roll {
    // Counts the roll out of the rolls still playing.
    fn drop(&mut self) {
        let _ = ROLLS.try_with(|rolls| rolls.set(rolls.get().saturating_sub(1)));
    }
}

// ------------ Playing ------------
// A node is seen when its window is shown and awake, it lies inside every scroll above it, and nothing hides it.
// Each roll notes when the soonest seen frame is due, and the pacer sleeps again once no node moves.

// Tells moving pictures whether the launcher rests, waking the pacer when it stops resting.
pub fn rest(ui: &mut Ui, resting: bool) {
    let was = RESTING.with(|kept| kept.replace(resting));
    if was && !resting {
        kick(ui);
    }
}

// Tells whether moving pictures want pacer frames and any roll exists.
pub(crate) fn rolling() -> bool {
    WANTED.with(Cell::get) && ROLLS.with(Cell::get) > 0
}

// Wakes the pacer for moving pictures, unless there are none or the launcher rests.
pub(crate) fn kick(ui: &mut Ui) {
    if ROLLS.with(Cell::get) > 0 && !RESTING.with(Cell::get) {
        WANTED.with(|wanted| wanted.set(true));
        pacer::keep(ui);
    }
}

// Returns when the soonest seen frame is due, or none.
pub(crate) fn due() -> Option<Instant> {
    DUE.with(Cell::get)
}

// Notes a frame due time, keeping the soonest one.
pub(super) fn due_at(at: Instant) {
    DUE.with(|due| due.set(Some(due.get().map_or(at, |kept| kept.min(at)))));
}

// Rolls every window's moving nodes one pacer frame and notes whether any still moves.
pub(crate) fn roll(ui: &mut Ui, now: Instant) {
    DUE.with(|due| due.set(None));
    if ROLLS.with(Cell::get) == 0 {
        WANTED.with(|wanted| wanted.set(false));
        return;
    }
    let (calm, resting) = (motion::reduced(), RESTING.with(Cell::get));
    let mut more = false;
    for window in surface::panes(ui) {
        let (view, still) = (window::client(ui, window), resting || !surface::shown(ui, window));
        let rolled = stage::lend(ui, window, |_, scene, _| roll_scene(scene, now, view, still, calm));
        more |= rolled.unwrap_or(false);
    }
    WANTED.with(|wanted| wanted.set(more));
}

// Rolls a scene's moving nodes, treating all as unseen while the window rests or motion is reduced.
fn roll_scene(scene: &mut Scene, now: Instant, view: Rect, still: bool, calm: bool) -> bool {
    let reels = scene.canvas.reels();
    if reels.is_empty() {
        return false;
    }
    let seen: Vec<NodeId> = match still || calm {
        true => Vec::new(),
        false => reels.into_iter().filter(|id| seen(scene, *id, view)).collect(),
    };
    scene.canvas.roll(now, &seen, calm)
}

// Returns the overlap of two rectangles, or none when they do not overlap.
fn overlap(a: Rect, b: Rect) -> Option<Rect> {
    let (left, top) = (a.x.max(b.x), a.y.max(b.y));
    let (right, bottom) = ((a.x + a.w).min(b.x + b.w), (a.y + a.h).min(b.y + b.h));
    (right > left && bottom > top).then_some(Rect { x: left, y: top, w: right - left, h: bottom - top })
}

// Tells whether a node shows in the window: inside every scroll above it and not hidden.
pub(crate) fn seen(scene: &Scene, id: NodeId, view: Rect) -> bool {
    let Some(mut area) = scene.bounds(id).and_then(|own| overlap(own, view)) else {
        return false;
    };
    let mut at = Some(id);
    while let Some(up) = at {
        let Some(node) = scene.node(up) else {
            return false;
        };
        if node.veiled || node.opacity.rest <= 0.0 || node.style.display == Display::None {
            return false;
        }
        if up != id && matches!(node.content, Content::Scroll(_)) {
            match scene.bounds(up).and_then(|frame| overlap(area, frame)) {
                Some(inside) => area = inside,
                None => return false,
            }
        }
        at = scene.parent(up);
    }
    true
}
