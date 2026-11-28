// ------------ Video ------------
// Muted looping video for wallpapers and tiles: a file decoded on the graphics card into a swap chain of its own,
// shown in every node that names it, paused while hidden, opened again if it stalls on resuming, released, and stills.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::core::Interface;
use windows::Win32::System::WinRT::Composition::ICompositorInterop;
use windows::UI::Composition::{
    CompositionClip, CompositionStretch, CompositionSurfaceBrush, Compositor, ICompositionSurface, SpriteVisual, Visual,
};
use windows_numerics::Vector2;

use crate::compose::Compose;
use crate::devices;
use crate::event::{Event, VideoId};
use crate::image::{Fit, Source};
use crate::look::{Content, Corners};
use crate::scene::{NodeId, Property, Scene};
use crate::spring::Motion;
use crate::thread::{lock, Poster, Ui};
use crate::{stage, surface, Rect};

pub(crate) mod reader;

use reader::{start, Fault, Handle, Shown, Swap};

const MIN_SIDE: u32 = 8;
const STALL_AFTER: Duration = Duration::from_secs(4);
const MOVING: u64 = 2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoLook {
    pub video: VideoId,
    pub fit: Fit,
    pub at: (f32, f32),
    pub radius: Corners,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoState {
    FirstFrame { w: u32, h: u32 },
    Failed(VideoError),
    Released,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoError {
    CannotPlay,
    Hdr,
    SystemMemory,
    DeviceLost,
}

// ------------ Rules ------------
// The swap chain covers the video's largest node but never grows past the video's own size.
// While its nodes have no size, as in a minimised window, the chain keeps the size it has.

// Returns the swap chain size that covers the target without going above the video's own size.
pub(crate) fn chain_size(natural: (u32, u32), target: (u32, u32)) -> (u32, u32) {
    let (wide, tall) = (natural.0.max(1) as f32, natural.1.max(1) as f32);
    let k = match target {
        (0, _) | (_, 0) => 1.0,
        (w, h) => (w as f32 / wide).max(h as f32 / tall).min(1.0),
    };
    let side = |length: f32| ((length * k).round() as u32).max(MIN_SIDE);
    (side(wide), side(tall))
}

// Returns the next swap chain size, keeping the current one while the target has no size.
pub(crate) fn next_size(made: Option<(u32, u32)>, natural: (u32, u32), target: (u32, u32)) -> (u32, u32) {
    match (made, target) {
        (Some(made), (0, _) | (_, 0)) => made,
        _ => chain_size(natural, target),
    }
}

// Returns the next nonzero id that is not taken, moving the counter past it.
pub(crate) fn issue(next: &mut u32, taken: impl Fn(u32) -> bool) -> u32 {
    loop {
        *next = next.wrapping_add(1);
        if *next != 0 && !taken(*next) {
            return *next;
        }
    }
}

// Returns the corner radii in physical px, capped at half the short side, or nothing when all are square.
fn bends(radius: Corners, scale: f32, size: (f32, f32)) -> Option<[f32; 4]> {
    let corners = [radius.tl, radius.tr, radius.br, radius.bl];
    if corners.iter().all(|corner| *corner <= 0.0) {
        return None;
    }
    let most = (size.0.min(size.1) / 2.0).max(0.0);
    Some(corners.map(|corner| (corner * scale).clamp(0.0, most)))
}

// Packs a width and height into one number for an atomic.
fn pack(size: (u32, u32)) -> u64 {
    (u64::from(size.0) << 32) | u64::from(size.1)
}

// Unpacks a width and height packed into one number.
fn unpack(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, packed as u32)
}

// ------------ A Video's Life ------------
// Where one video is (opening, showing, failed, or lost with its devices and waiting for new ones), whether the views
// want it playing, the one reopen a lost video file gets, and a stall: under two new frames after it resumed.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Life {
    Opening,
    Showing,
    Failed(VideoError),
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Status {
    life: Life,
    wanted: bool,
    reopens: bool,
    reopened: bool,
}

impl Status {
    // Makes the status of a video that is opening and not yet wanted playing.
    fn new(reopens: bool) -> Status {
        Status { life: Life::Opening, wanted: false, reopens, reopened: false }
    }

    // Tells whether the video should be playing: wanted, window shown and not failed or lost.
    fn runs(&self, hidden: bool) -> bool {
        self.wanted && !hidden && matches!(self.life, Life::Opening | Life::Showing)
    }

    // Marks the video as showing its frames.
    fn shown(&mut self) {
        self.life = Life::Showing;
    }

    // Tells whether a running, shown video counts as stalled for the frames it showed since resuming.
    fn stalled(&self, hidden: bool, frames: u64) -> bool {
        self.runs(hidden) && self.life == Life::Showing && frames < MOVING
    }

    // Records a failure and tells whether the video should reopen, which a lost device allows only once.
    fn failed(&mut self, error: VideoError) -> bool {
        let reopen = error == VideoError::DeviceLost && self.reopens && !self.reopened;
        self.life = if reopen { Life::Lost } else { Life::Failed(error) };
        self.reopened |= reopen;
        reopen
    }

    // Moves a video lost with its devices back to opening and tells whether it was lost.
    fn recovered(&mut self) -> bool {
        let lost = self.life == Life::Lost;
        if lost {
            self.life = Life::Opening;
        }
        lost
    }
}

// ------------ The Feed ------------
// What the UI thread and a video's threads (the reader's or a player's) share, all behind atomics or one lock.
// Only the first swap chain is handed over, and the release is told once both the stop and the end have happened.

struct Handed {
    shown: Shown,
    natural: (u32, u32),
}

unsafe impl Send for Handed {}

pub(crate) struct Feed {
    pub(crate) id: VideoId,
    poster: Poster,
    wake: Handle,
    stop: AtomicBool,
    playing: AtomicBool,
    target: AtomicU64,
    attached: AtomicBool,
    asked: AtomicBool,
    pending: Mutex<Option<Handed>>,
    frames: AtomicU64,
    failed: AtomicBool,
    ended: AtomicBool,
    told: AtomicBool,
}

impl Feed {
    // Makes a stopped, empty feed for the video with its own wake event.
    fn new(id: VideoId, poster: Poster) -> Arc<Feed> {
        Arc::new(Feed {
            id,
            poster,
            wake: Handle::event(),
            stop: AtomicBool::new(false),
            playing: AtomicBool::new(false),
            target: AtomicU64::new(0),
            attached: AtomicBool::new(false),
            asked: AtomicBool::new(false),
            pending: Mutex::new(None),
            frames: AtomicU64::new(0),
            failed: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            told: AtomicBool::new(false),
        })
    }

    // Returns the size the video's largest node wants, or zero while none has a size.
    pub(crate) fn target(&self) -> (u32, u32) {
        unpack(self.target.load(Ordering::Acquire))
    }

    // Tells whether the video's threads were asked to stop.
    pub(crate) fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    // Tells whether the first swap chain was already attached on the UI thread.
    pub(crate) fn attached(&self) -> bool {
        self.attached.load(Ordering::Acquire)
    }

    // Counts one more frame shown.
    pub(crate) fn showed(&self) {
        self.frames.fetch_add(1, Ordering::AcqRel);
    }

    // Returns how many frames the video has shown.
    fn frames(&self) -> u64 {
        self.frames.load(Ordering::Acquire)
    }

    // Hands the first swap chain to the UI thread once, doing nothing after it was attached or asked for.
    pub(crate) fn hand(self: &Arc<Self>, swap: &Swap, natural: (u32, u32)) {
        if self.attached() || self.asked.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(shown) = swap.shown() else {
            self.asked.store(false, Ordering::Release);
            return;
        };
        *lock(&self.pending) = Some(Handed { shown, natural });
        let feed = self.clone();
        self.poster.post(move |ui| attach(ui, feed));
    }

    // Reports the video's first failure to the UI thread and ignores any later one.
    pub(crate) fn fail(self: &Arc<Self>, fault: Fault) {
        if self.failed.swap(true, Ordering::AcqRel) {
            return;
        }
        let feed = self.clone();
        self.poster.post(move |ui| failed(ui, feed, fault));
    }

    // Records that the video's threads have ended and tells the release if the stop came too.
    pub(crate) fn end(&self) {
        self.ended.store(true, Ordering::SeqCst);
        self.finish();
    }

    // Asks the video's threads to stop, wakes them and tells the release if they had ended.
    fn halt(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.wake();
        self.finish();
    }

    // Posts the video's release to the UI thread once both the stop and the end have happened.
    fn finish(&self) {
        let done = self.stop.load(Ordering::SeqCst) && self.ended.load(Ordering::SeqCst);
        if done && !self.told.swap(true, Ordering::AcqRel) {
            let id = self.id;
            self.poster.post(move |ui| tell(ui, id, VideoState::Released));
        }
    }
}

// ------------ The UI Thread's Table ------------
// Every open video with its feed, its surface once the first frame came and its life; every video node of every
// window with its sprite, the video it wants and the one whose frame it still shows; and whether the window is hidden.

enum Origin {
    File(PathBuf),
    Player,
}

struct Entry {
    origin: Origin,
    feed: Arc<Feed>,
    surface: Option<ICompositionSurface>,
    status: Status,
}

impl Entry {
    // Sets whether a file's threads play and tells whether a shown video just resumed, ignoring players.
    fn run(&self, hidden: bool) -> bool {
        let Origin::File(_) = self.origin else {
            return false;
        };
        let runs = self.status.runs(hidden);
        let was = self.feed.playing.swap(runs, Ordering::AcqRel);
        self.feed.wake();
        runs && !was && self.status.life == Life::Showing
    }
}

type Resumed = (VideoId, Arc<Feed>, u64);

struct Sprite {
    visual: SpriteVisual,
    brush: CompositionSurfaceBrush,
    wants: VideoId,
    showing: Option<VideoId>,
    size: (u32, u32),
}

impl Sprite {
    // Shows the video's surface in the sprite and remembers which video it shows.
    fn show(&mut self, video: VideoId, surface: &ICompositionSurface) {
        if self.brush.SetSurface(surface).is_ok() {
            self.showing = Some(video);
        }
    }

    // Takes the surface off the sprite so it shows nothing.
    fn clear(&mut self) {
        let _ = self.brush.SetSurface(None::<&ICompositionSurface>);
        self.showing = None;
    }
}

#[derive(Default)]
struct Videos {
    next: u32,
    entries: HashMap<VideoId, Entry>,
    sprites: HashMap<(u32, NodeId), Sprite>,
    hidden: bool,
}

thread_local! {
    static HOME: RefCell<Videos> = RefCell::new(Videos::default());
}

// Runs a job on the UI thread's video table, or returns nothing while it is borrowed or gone.
fn with<R>(job: impl FnOnce(&mut Videos) -> R) -> Option<R> {
    HOME.try_with(|home| home.try_borrow_mut().ok().map(|mut videos| job(&mut videos))).ok().flatten()
}

// Tells the video's threads the largest size among the nodes that want it.
fn aim(videos: &Videos, video: VideoId) {
    let Some(entry) = videos.entries.get(&video) else {
        return;
    };
    let wanting = videos.sprites.values().filter(|sprite| sprite.wants == video);
    let target = wanting.fold((0, 0), |(w, h), sprite| (w.max(sprite.size.0), h.max(sprite.size.1)));
    entry.feed.target.store(pack(target), Ordering::Release);
}

// Tells whether the feed is still the one the table holds for its video.
fn current(videos: &Videos, feed: &Arc<Feed>) -> bool {
    videos.entries.get(&feed.id).is_some_and(|entry| Arc::ptr_eq(&entry.feed, feed))
}

// ------------ What The Views Call ------------
// A node moving to a new video keeps the old frame until the new one's first, so set the new video before releasing.
// A shown file that resumes and has not shown two new frames 4 s later is stalled, and is opened again under its id.

// Opens a video file and starts its threads at once, returning its id or the empty id on failure.
pub fn open(ui: &mut Ui, path: &Path) -> VideoId {
    ui.on_quit(quit);
    let poster = ui.poster();
    let made = with(|videos| {
        let Videos { next, entries, .. } = videos;
        let id = VideoId(issue(next, |taken| entries.contains_key(&VideoId(taken))));
        let feed = Feed::new(id, poster);
        let origin = Origin::File(path.to_path_buf());
        entries.insert(id, Entry { origin, feed: feed.clone(), surface: None, status: Status::new(true) });
        (id, feed)
    });
    let Some((id, feed)) = made else {
        return VideoId::default();
    };
    start(feed, path.to_path_buf());
    id
}

// Asks for the video to play and watches it for a stall if it resumes.
pub fn play(ui: &mut Ui, video: VideoId) {
    steer(ui, video, true);
}

// Asks for the video to pause.
pub fn pause(ui: &mut Ui, video: VideoId) {
    steer(ui, video, false);
}

// Sets whether the views want the video playing and watches it for a stall if it resumes.
fn steer(ui: &mut Ui, video: VideoId, wanted: bool) {
    let resumed = with(|videos| {
        let hidden = videos.hidden;
        let entry = videos.entries.get_mut(&video)?;
        entry.status.wanted = wanted;
        entry.run(hidden).then(|| (video, entry.feed.clone(), entry.feed.frames()))
    });
    watch(ui, resumed.flatten().into_iter().collect());
}

// Releases the video and stops its threads, clearing only the nodes that still show it.
pub fn release(_ui: &mut Ui, video: VideoId) {
    let removed = with(|videos| {
        let entry = videos.entries.remove(&video)?;
        let shown = videos.sprites.values_mut().filter(|sprite| sprite.wants == video && sprite.showing == Some(video));
        shown.for_each(Sprite::clear);
        Some(entry)
    });
    if let Some(entry) = removed.flatten() {
        entry.feed.halt();
    }
}

// Returns an image source for the frame of the video file at the given time.
pub fn still(_ui: &mut Ui, path: &Path, at_ms: u32) -> Source {
    Source::Frame { path: path.to_path_buf(), at_ms }
}

// Pauses every video while the window is hidden, and resumes the wanted ones when it shows again.
pub fn hidden(ui: &mut Ui, hidden: bool) {
    let resumed = with(|videos| {
        videos.hidden = hidden;
        let resumed = videos.entries.iter().filter_map(|(id, entry)| {
            entry.run(hidden).then(|| (*id, entry.feed.clone(), entry.feed.frames()))
        });
        resumed.collect::<Vec<Resumed>>()
    });
    watch(ui, resumed.unwrap_or_default());
}

// Checks the resumed videos for a stall after 4 s.
fn watch(ui: &mut Ui, resumed: Vec<Resumed>) {
    if !resumed.is_empty() {
        ui.after(STALL_AFTER, move |ui| unstick(ui, resumed));
    }
}

// Opens again under the same id every resumed file that still runs but showed under two new frames.
fn unstick(ui: &mut Ui, resumed: Vec<Resumed>) {
    let poster = ui.poster();
    let starts = with(|videos| {
        let hidden = videos.hidden;
        let mut starts = Vec::new();
        for (id, feed, before) in resumed {
            let Some(entry) = videos.entries.get_mut(&id) else {
                continue;
            };
            let frames = feed.frames().saturating_sub(before);
            if !Arc::ptr_eq(&entry.feed, &feed) || !entry.status.stalled(hidden, frames) {
                continue;
            }
            let Origin::File(path) = &entry.origin else {
                continue;
            };
            entry.status.life = Life::Opening;
            entry.feed = Feed::new(id, poster.clone());
            entry.run(hidden);
            starts.push((feed, entry.feed.clone(), path.clone()));
        }
        starts
    });
    for (stuck, feed, path) in starts.unwrap_or_default() {
        log::warn!("A video showed no new frame {} s after it resumed, so it is opened again", STALL_AFTER.as_secs());
        stuck.halt();
        start(feed, path);
    }
}

// Adds a video that a player feeds and returns its feed, which is never reopened.
pub(crate) fn adopt(ui: &mut Ui) -> Option<Arc<Feed>> {
    ui.on_quit(quit);
    let poster = ui.poster();
    with(|videos| {
        let Videos { next, entries, .. } = videos;
        let id = VideoId(issue(next, |taken| entries.contains_key(&VideoId(taken))));
        let feed = Feed::new(id, poster);
        let status = Status::new(false);
        entries.insert(id, Entry { origin: Origin::Player, feed: feed.clone(), surface: None, status });
        feed
    })
}

// ------------ What The Threads Report ------------
// Jobs posted by a video's threads: its first swap chain attached to every node that wants it, a failure (a lost
// device waits for new devices and reopens once), its release told, and every video stopped when the thread quits.

// Puts the first swap chain on every node that wants the video and tells them its first frame.
fn attach(ui: &mut Ui, feed: Arc<Feed>) {
    let Some(handed) = lock(&feed.pending).take() else {
        return;
    };
    let Some(compositor) = surface::compositor(ui) else {
        feed.asked.store(false, Ordering::Release);
        return;
    };
    let made = compositor.cast::<ICompositorInterop>().and_then(|interop| handed.shown.surface(&interop));
    let surface = match made {
        Ok(surface) => surface,
        Err(error) => return failed(ui, feed, Fault::from(error)),
    };
    let attached = with(|videos| {
        if !current(videos, &feed) {
            return false;
        }
        for sprite in videos.sprites.values_mut().filter(|sprite| sprite.wants == feed.id) {
            sprite.show(feed.id, &surface);
        }
        if let Some(entry) = videos.entries.get_mut(&feed.id) {
            entry.surface = Some(surface);
            entry.status.shown();
        }
        true
    });
    if attached == Some(true) {
        feed.attached.store(true, Ordering::Release);
        let (w, h) = handed.natural;
        tell(ui, feed.id, VideoState::FirstFrame { w, h });
    }
}

// Clears the video from its nodes, tells them it failed, and waits for new devices when it may reopen.
fn failed(ui: &mut Ui, feed: Arc<Feed>, fault: Fault) {
    log::warn!("A video stopped ({:?}): {}", fault.error, fault.why);
    let reopen = with(|videos| {
        if !current(videos, &feed) {
            return None;
        }
        for sprite in videos.sprites.values_mut().filter(|sprite| sprite.wants == feed.id) {
            sprite.clear();
        }
        let entry = videos.entries.get_mut(&feed.id)?;
        entry.surface = None;
        Some(entry.status.failed(fault.error))
    });
    let Some(reopen) = reopen.flatten() else {
        return;
    };
    if reopen {
        devices::on_recovered(ui, recover);
    }
    tell(ui, feed.id, VideoState::Failed(fault.error));
}

// Opens again every video file that was lost with its devices, once new devices are made.
fn recover(ui: &mut Ui) {
    let poster = ui.poster();
    let starts = with(|videos| {
        let hidden = videos.hidden;
        let mut starts = Vec::new();
        for (id, entry) in videos.entries.iter_mut() {
            let Origin::File(path) = &entry.origin else {
                continue;
            };
            if entry.status.recovered() {
                entry.feed = Feed::new(*id, poster.clone());
                entry.run(hidden);
                starts.push((entry.feed.clone(), path.clone()));
            }
        }
        starts
    });
    for (feed, path) in starts.unwrap_or_default() {
        log::info!("A video lost with its devices is opened again");
        start(feed, path);
    }
}

// Tells whether any node in the scene shows the video.
fn holds(scene: &Scene, video: VideoId) -> bool {
    let mut nodes = scene.slots.iter().filter_map(|slot| slot.node.as_ref());
    nodes.any(|node| matches!(&node.content, Content::Video(look) if look.video == video))
}

// Raises the video's state change in every window that shows it.
fn tell(ui: &mut Ui, video: VideoId, state: VideoState) {
    for window in surface::panes(ui) {
        stage::lend(ui, window, |_, scene, _| {
            if holds(scene, video) {
                scene.raise(Event::Video { video, state });
            }
        });
    }
    ui.mark();
}

// Stops every video and empties the table when the UI thread quits.
fn quit(_ui: &mut Ui) {
    let entries = with(|videos| {
        videos.sprites.clear();
        std::mem::take(&mut videos.entries)
    });
    for entry in entries.unwrap_or_default().into_values() {
        entry.feed.halt();
    }
}

// ------------ On The Canvas ------------
// A video on the compositor is a sprite whose surface brush shows the swap chain, fitted around its focus point.
// It is dressed again when its box or video changes, and let go with its node or its whole window.

struct Pane {
    key: u32,
}

static PANES: AtomicU32 = AtomicU32::new(0);

impl Default for Pane {
    // Makes a pane with the next key, so each window's sprites are kept apart.
    fn default() -> Pane {
        Pane { key: PANES.fetch_add(1, Ordering::Relaxed) }
    }
}

impl Drop for Pane {
    // Lets go of this window's sprites and tells their videos their new largest size.
    fn drop(&mut self) {
        let key = self.key;
        with(|videos| {
            let mine = |(pane, _): &(u32, NodeId)| *pane == key;
            let gone: Vec<VideoId> =
                videos.sprites.iter().filter(|(at, _)| mine(at)).map(|(_, sprite)| sprite.wants).collect();
            videos.sprites.retain(|at, _| !mine(at));
            for video in gone {
                aim(videos, video);
            }
        });
    }
}

// Returns the key of the window being composed.
fn pane(c: &mut Compose) -> u32 {
    c.kept::<Pane>().key
}

// Returns the compositor stretch for the image fit.
fn stretch(fit: Fit) -> CompositionStretch {
    match fit {
        Fit::Cover => CompositionStretch::UniformToFill,
        Fit::Contain => CompositionStretch::Uniform,
        Fit::Fill => CompositionStretch::Fill,
    }
}

// Makes the clip that rounds the video's corners, or nothing when they are square or it fails.
fn rounded(compositor: &Compositor, radius: Corners, scale: f32, size: (f32, f32)) -> Option<CompositionClip> {
    let [tl, tr, br, bl] = bends(radius, scale, size)?.map(|bend| Vector2 { X: bend, Y: bend });
    let made = compositor.CreateRectangleClipWithSidesAndRadius(0.0, 0.0, size.0, size.1, tl, tr, br, bl);
    match made.and_then(|clip| clip.cast()) {
        Ok(clip) => Some(clip),
        Err(error) => {
            log::debug!("A video's rounded corners could not be made: {error}");
            None
        }
    }
}

// Makes the sprite for a video node, showing the video's frame at once when it has one.
pub(crate) fn make(c: &mut Compose, id: NodeId, content: &Content) -> Option<Visual> {
    let Content::Video(look) = content else {
        return None;
    };
    let key = (pane(c), id);
    let compositor = c.compositor();
    let visual = compositor.CreateSpriteVisual().ok()?;
    let brush = compositor.CreateSurfaceBrush().ok()?;
    visual.SetBrush(&brush).ok()?;
    let made = visual.cast::<Visual>().ok()?;
    let mut sprite = Sprite { visual, brush, wants: look.video, showing: None, size: (0, 0) };
    with(|videos| {
        if let Some(surface) = videos.entries.get(&look.video).and_then(|entry| entry.surface.as_ref()) {
            sprite.show(look.video, surface);
        }
        videos.sprites.insert(key, sprite);
    });
    Some(made)
}

// Fits the sprite to its box, moves it to a new video and updates the sizes the videos want.
pub(crate) fn dress(c: &mut Compose, id: NodeId, content: &Content, rect: Rect) {
    let Content::Video(look) = content else {
        return;
    };
    let key = (pane(c), id);
    let size = (rect.w.max(0.0), rect.h.max(0.0));
    let clip = rounded(c.compositor(), look.radius, c.scale(), size);
    with(|videos| {
        let Videos { entries, sprites, .. } = &mut *videos;
        let Some(sprite) = sprites.get_mut(&key) else {
            return;
        };
        let before = sprite.wants;
        if before != look.video {
            sprite.wants = look.video;
            if let Some(surface) = entries.get(&look.video).and_then(|entry| entry.surface.as_ref()) {
                sprite.show(look.video, surface);
            }
        }
        sprite.size = (size.0.round() as u32, size.1.round() as u32);
        let _ = sprite.brush.SetStretch(stretch(look.fit));
        let _ = sprite.brush.SetHorizontalAlignmentRatio(look.at.0.clamp(0.0, 1.0));
        let _ = sprite.brush.SetVerticalAlignmentRatio(look.at.1.clamp(0.0, 1.0));
        let _ = sprite.visual.SetSize(Vector2 { X: size.0, Y: size.1 });
        let _ = sprite.visual.SetClip(clip.as_ref());
        aim(videos, before);
        aim(videos, look.video);
    });
}

// Does nothing, since a video node has no style that depends on the scale.
pub(crate) fn restyle(_c: &mut Compose, _id: NodeId, _scale: f32) {}

// Animates nothing and returns false, since a video node has no animated properties.
pub(crate) fn animate(_c: &mut Compose, _id: NodeId, _property: Property, _value: f32, _motion: &Motion) -> bool {
    false
}

// Lets go of a video node's sprite and tells its video its new largest size.
pub(crate) fn discard(c: &mut Compose, id: NodeId) {
    let key = (pane(c), id);
    with(|videos| {
        if let Some(sprite) = videos.sprites.remove(&key) {
            aim(videos, sprite.wants);
        }
    });
}

// ------------ Tests ------------
// The table's rules without a device: the swap chain's size, ids, a video's life and stalls, rounded corners and the
// packed target size.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_swap_chain_covers_its_largest_node_and_never_grows_past_the_video() {
        assert_eq!(chain_size((1920, 1080), (1280, 720)), (1280, 720));
        assert_eq!(chain_size((1920, 1080), (2560, 1440)), (1920, 1080));
        assert_eq!(chain_size((1920, 1080), (1000, 1000)), (1778, 1000));
        assert_eq!(chain_size((1920, 1080), (1920, 400)), (1920, 1080));
        assert_eq!(chain_size((1280, 720), (0, 0)), (1280, 720));
        assert_eq!(chain_size((1280, 720), (640, 0)), (1280, 720));
        assert_eq!(chain_size((1920, 1080), (4, 4)), (MIN_SIDE, MIN_SIDE));
    }

    #[test]
    fn a_minimised_window_keeps_the_swap_chain_at_its_size_instead_of_growing_it_to_the_video() {
        assert_eq!(next_size(Some((1280, 720)), (3840, 2160), (0, 0)), (1280, 720));
        assert_eq!(next_size(Some((1280, 720)), (3840, 2160), (1600, 0)), (1280, 720));
        assert_eq!(next_size(Some((1280, 720)), (3840, 2160), (1600, 900)), (1600, 900));
        assert_eq!(next_size(None, (1920, 1080), (0, 0)), (1920, 1080));
        assert_eq!(next_size(None, (1920, 1080), (1280, 720)), (1280, 720));
    }

    #[test]
    fn ids_skip_zero_and_ids_in_use() {
        let mut next = 0;
        assert_eq!(issue(&mut next, |_| false), 1);
        assert_eq!(issue(&mut next, |id| id == 2 || id == 3), 4);
        let mut next = u32::MAX - 1;
        assert_eq!(issue(&mut next, |_| false), u32::MAX);
        assert_eq!(issue(&mut next, |id| id == 1), 2);
    }

    #[test]
    fn a_video_runs_only_while_wanted_and_shown_and_reopens_once_after_a_loss() {
        let mut status = Status::new(true);
        assert!(!status.runs(false));
        status.wanted = true;
        assert!(status.runs(false) && !status.runs(true));
        status.shown();
        assert_eq!(status.life, Life::Showing);
        assert!(status.failed(VideoError::DeviceLost));
        assert_eq!(status.life, Life::Lost);
        assert!(!status.runs(false));
        assert!(status.recovered() && !status.recovered());
        assert!(status.runs(false));
        status.shown();
        assert!(!status.failed(VideoError::DeviceLost));
        assert_eq!(status.life, Life::Failed(VideoError::DeviceLost));
        assert!(!status.recovered() && !status.runs(false));
        let mut file = Status::new(true);
        assert!(!file.failed(VideoError::Hdr));
        assert_eq!(file.life, Life::Failed(VideoError::Hdr));
        let mut player = Status::new(false);
        assert!(!player.failed(VideoError::DeviceLost));
        assert_eq!(player.life, Life::Failed(VideoError::DeviceLost));
    }

    #[test]
    fn a_shown_video_that_moves_under_two_frames_after_resuming_is_stalled() {
        let mut status = Status::new(true);
        status.wanted = true;
        assert!(!status.stalled(false, 0));
        status.shown();
        assert!(status.stalled(false, 0) && status.stalled(false, 1));
        assert!(!status.stalled(false, MOVING) && !status.stalled(false, 500));
        assert!(!status.stalled(true, 0));
        status.wanted = false;
        assert!(!status.stalled(false, 0));
        status.wanted = true;
        status.failed(VideoError::CannotPlay);
        assert!(!status.stalled(false, 0));
    }

    #[test]
    fn corners_follow_the_scale_and_stop_at_half_the_box() {
        assert_eq!(bends(Corners::all(0.0), 1.5, (100.0, 50.0)), None);
        assert_eq!(bends(Corners::all(10.0), 1.5, (100.0, 50.0)), Some([15.0; 4]));
        let mixed = Corners { tl: 12.0, tr: 0.0, br: 40.0, bl: 4.0 };
        assert_eq!(bends(mixed, 1.0, (100.0, 50.0)), Some([12.0, 0.0, 25.0, 4.0]));
        assert_eq!(bends(Corners::all(10.0), 1.0, (0.0, 0.0)), Some([0.0; 4]));
    }

    #[test]
    fn the_wanted_size_survives_its_packing() {
        for size in [(0, 0), (1920, 1080), (u32::MAX, 7)] {
            assert_eq!(unpack(pack(size)), size);
        }
    }
}
