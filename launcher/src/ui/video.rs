// ------------ Video ------------
// Muted looping video for wallpapers and tiles: a file decoded on the graphics card into a swap chain of its own,
// shown in every node that names it, paused while hidden, opened again if it stalls on resuming, released, and stills.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use windows::UI::Composition::{
    CompositionClip, CompositionStretch, CompositionSurfaceBrush, Compositor, ICompositionSurface, SpriteVisual, Visual,
};
use windows::Win32::Foundation::{
    CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE, HMODULE, PRESENTATION_ERROR_LOST, RECT, WAIT_OBJECT_0,
};
use windows::Win32::Graphics::CompositionSwapchain::{
    IPresentationBuffer, IPresentationFactory, IPresentationManager, IPresentationSurface,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext1, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
    D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709, DXGI_COLOR_SPACE_TYPE,
    DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601, DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
    DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice3, IDXGIFactory2, IDXGISwapChain1, DXGI_PRESENT, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Media::MediaFoundation::{
    IMFDXGIBuffer, IMFDXGIDeviceManager, IMFSample, IMFSourceReader, MFCreateAttributes, MFCreateDXGIDeviceManager,
    MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Video, MFNominalRange_0_255,
    MFRegisterPlatformWithMMCSS, MFShutdown, MFStartup, MFUnregisterPlatformFromMMCSS, MFVideoArea, MFVideoFormat_NV12,
    MFVideoTransFunc_2084, MFVideoTransFunc_HLG, MFVideoTransferMatrix_BT601, MFVideoTransferMatrix_BT709,
    MFSTARTUP_LITE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX, MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED,
    MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR, MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_D3D_MANAGER,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, CreateWaitableTimerExW,
    GetCurrentProcess, SetEvent, SetWaitableTimer, WaitForMultipleObjects, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};
use windows::Win32::System::Variant::VT_I8;
use windows::Win32::System::WinRT::Composition::ICompositorInterop;
use windows::core::{w, Error, Interface, GUID, HRESULT, HSTRING, PCWSTR};
use windows_numerics::Vector2;

use crate::compose::Compose;
use crate::devices::{classify, Health};
use crate::event::{Event, VideoId};
use crate::image::{Fit, Source};
use crate::look::{Content, Corners};
use crate::scene::{NodeId, Property, Scene};
use crate::spring::Motion;
use crate::thread::{find_function, lock, Poster, Ui};
use crate::{devices, stage, surface, Rect};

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

// ------------ Video Reader ------------
// The reader route: Media Foundation's source reader decoding on the graphics card, the video processor and a swap
// chain of its own on its own clock, and the video device, waits and scheduling class it shares with the player.

const AHEAD: usize = 2;
const LATE: Duration = Duration::from_millis(100);
const TRIM_AFTER_LOOP: Duration = Duration::from_secs(1);
const MAX_SIDE: u32 = 4096;
const MAX_AREA: u64 = 4096 * 2160;
const INTERVAL: i64 = 333_333;
const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

// ------------ Rules ------------
// What a file must be to play (no HDR, no frame larger than DCI 4K), what a failure code means, when the next frame
// is due, and the device trim one second after each loop point.

// Tells whether a frame size is no larger than DCI 4K in either side or in area.
pub(crate) fn fits(natural: (u32, u32)) -> bool {
    let (w, h) = natural;
    w > 0 && h > 0 && w <= MAX_SIDE && h <= MAX_SIDE && u64::from(w) * u64::from(h) <= MAX_AREA
}

// Refuses HDR files and frames that are empty or larger than DCI 4K.
fn admit(natural: (u32, u32), transfer: i32) -> Result<(), VideoError> {
    if transfer == MFVideoTransFunc_2084.0 || transfer == MFVideoTransFunc_HLG.0 {
        return Err(VideoError::Hdr);
    }
    if !fits(natural) {
        return Err(VideoError::CannotPlay);
    }
    Ok(())
}

// Returns device lost for a code that means the graphics device is gone, and cannot play otherwise.
pub(crate) fn error_of(code: HRESULT) -> VideoError {
    match classify(code) {
        Health::Lost => VideoError::DeviceLost,
        Health::Fine | Health::Bug => VideoError::CannotPlay,
    }
}

// Returns when the next frame is due, starting again from now when the last one is over 100 ms late.
fn due_at(before: Option<Instant>, step: Duration, now: Instant) -> Instant {
    match before {
        Some(before) if now < before + step + LATE => before + step,
        _ => now,
    }
}

// Returns how long the last frame stays up, its duration after a loop point or else the timestamp gap.
fn step_of(first: bool, time: i64, last: (i64, i64)) -> Duration {
    let ticks = if first { last.1 } else { time - last.0 };
    Duration::from_nanos(100 * ticks.max(0) as u64)
}

#[derive(Default)]
struct LoopTrim {
    at: Option<Instant>,
}

impl LoopTrim {
    // Schedules a device trim one second after the loop point.
    fn looped(&mut self, at: Instant) {
        self.at = Some(at + TRIM_AFTER_LOOP);
    }

    // Tells whether the trim is due now, clearing it so it runs once.
    fn due(&mut self, now: Instant) -> bool {
        let due = self.at.is_some_and(|at| at <= now);
        if due {
            self.at = None;
        }
        due
    }
}

// ------------ Handles And Threads ------------
// An event or a high-resolution timer, a feed's wake and its waits on either, and the "Playback" class of the
// Multimedia Class Scheduler for every thread that reads, shows or plays.

pub(crate) struct Handle(isize);

impl Handle {
    // Makes an auto-reset event, or a dead handle when Windows refuses.
    pub(crate) fn event() -> Handle {
        unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_or(Handle(0), |made| Handle(made.0 as isize))
    }

    // Makes a waitable timer, high resolution when this Windows has it, or a dead handle when it fails.
    pub(crate) fn timer() -> Handle {
        let make = |flags| unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), flags, TIMER_ALL_ACCESS.0) };
        let made = make(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION).or_else(|_| make(0));
        made.map_or(Handle(0), |made| Handle(made.0 as isize))
    }

    // Tells whether the handle was made.
    fn live(&self) -> bool {
        self.0 != 0
    }

    // Returns the handle in the form Windows calls take.
    fn raw(&self) -> HANDLE {
        HANDLE(self.0 as _)
    }
}

impl Drop for Handle {
    // Closes the handle if it was made.
    fn drop(&mut self) {
        if self.live() {
            let _ = unsafe { CloseHandle(self.raw()) };
        }
    }
}

impl Feed {
    // Tells whether the feed's wake event exists, which the video's threads need to wait.
    pub(crate) fn waits(&self) -> bool {
        self.wake.live()
    }

    // Wakes the video's threads from their wait.
    pub(crate) fn wake(&self) {
        if self.wake.live() {
            let _ = unsafe { SetEvent(self.wake.raw()) };
        }
    }

    // Blocks until the feed is woken or the given time passes, or until woken when no time is given.
    pub(crate) fn sleep(&self, timer: &Handle, after: Option<Duration>) {
        let ticks = after.map(|after| -((after.as_nanos() / 100) as i64).max(1));
        let armed = ticks.is_some_and(|ticks| {
            timer.live() && unsafe { SetWaitableTimer(timer.raw(), &ticks, 0, None, None, false) }.is_ok()
        });
        let wake = self.wake.raw();
        unsafe {
            match after {
                Some(_) if armed => WaitForMultipleObjects(&[wake, timer.raw()], false, INFINITE),
                Some(after) => WaitForSingleObject(wake, after.as_millis().max(1) as u32),
                None => WaitForSingleObject(wake, INFINITE),
            };
        }
    }
}

pub(crate) struct Mmcss(isize);

// Puts the calling thread in the Playback scheduling class, or returns nothing when Windows refuses.
pub(crate) fn playback() -> Option<Mmcss> {
    let mut index = 0u32;
    match unsafe { AvSetMmThreadCharacteristicsW(w!("Playback"), &mut index) } {
        Ok(task) => Some(Mmcss(task.0 as isize)),
        Err(error) => {
            log::debug!("A video thread runs without the Playback scheduling class: {error}");
            None
        }
    }
}

impl Drop for Mmcss {
    // Takes the thread out of the Playback scheduling class.
    fn drop(&mut self) {
        let _ = unsafe { AvRevertMmThreadCharacteristics(HANDLE(self.0 as _)) };
    }
}

// ------------ Faults ------------
// Why a video stopped: the code the views get and the text the log keeps.

#[derive(Debug)]
pub(crate) struct Fault {
    pub(crate) error: VideoError,
    pub(crate) why: String,
}

impl Fault {
    // Makes a fault from an error code and the text the log keeps.
    pub(crate) fn new(error: VideoError, why: &str) -> Fault {
        Fault { error, why: why.to_string() }
    }
}

impl From<Error> for Fault {
    // Makes a fault from a Windows error, with device lost when the code means the device is gone.
    fn from(error: Error) -> Fault {
        Fault { error: error_of(error.code()), why: format!("{} ({})", error.message(), error.code()) }
    }
}

// ------------ The Video Device ------------
// One hardware Direct3D 11 video device serves every open video and player, apart from the kit's own device.
// The last user lets it go on its own thread, so the shutdown never runs on the UI thread.

static PLATFORMS: Mutex<usize> = Mutex::new(0);
static DEVICE: Mutex<Weak<Device>> = Mutex::new(Weak::new());

struct Platform;

impl Platform {
    // Starts Media Foundation and puts its work queues in the Playback class for the first user.
    fn start() -> Result<Platform, Fault> {
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }?;
        let mut count = lock(&PLATFORMS);
        if *count == 0 {
            let mut task = 0u32;
            if let Err(error) = unsafe { MFRegisterPlatformWithMMCSS(w!("Playback"), &mut task, 0) } {
                log::warn!("Media Foundation's work queues run without the Playback scheduling class: {error}");
            }
        }
        *count += 1;
        Ok(Platform)
    }
}

impl Drop for Platform {
    // Shuts Media Foundation down for this user and takes the work queues out of Playback after the last.
    fn drop(&mut self) {
        let mut count = lock(&PLATFORMS);
        *count = count.saturating_sub(1);
        if *count == 0 {
            let _ = unsafe { MFUnregisterPlatformFromMMCSS() };
        }
        drop(count);
        let _ = unsafe { MFShutdown() };
    }
}

pub(crate) struct Device {
    d3d: ID3D11Device,
    video: ID3D11VideoDevice,
    context: ID3D11VideoContext1,
    pub(crate) manager: IMFDXGIDeviceManager,
    factory: IDXGIFactory2,
    presentation: Option<IPresentationFactory>,
    _platform: Platform,
}

unsafe impl Send for Device {}
unsafe impl Sync for Device {}

// Returns the shared video device, making a new one when there is none or the old one was removed.
pub(crate) fn device() -> Result<Arc<Device>, Fault> {
    let mut slot = lock(&DEVICE);
    if let Some(device) = slot.upgrade() {
        if unsafe { device.d3d.GetDeviceRemovedReason() }.is_ok() {
            return Ok(device);
        }
    }
    let platform = Platform::start()?;
    let (mut d3d, mut context) = (None, None);
    let flags = D3D11_CREATE_DEVICE_VIDEO_SUPPORT
        | D3D11_CREATE_DEVICE_BGRA_SUPPORT
        | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS;
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            flags,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut d3d),
            None,
            Some(&mut context),
        )
    }?;
    let (Some(d3d), Some(context)) = (d3d, context) else {
        return Err(Fault::new(VideoError::CannotPlay, "no Direct3D device for video"));
    };
    let (mut token, mut manager) = (0u32, None);
    let factory: IDXGIFactory2 = unsafe {
        let _ = d3d.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        d3d.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?
    };
    let Some(manager) = manager else {
        return Err(Fault::new(VideoError::CannotPlay, "no Media Foundation device manager"));
    };
    unsafe { manager.ResetDevice(&d3d, token) }?;
    let (video, context) = (d3d.cast()?, context.cast()?);
    let presentation = presentation_factory(&d3d);
    let device = Arc::new(Device { d3d, video, context, manager, factory, presentation, _platform: platform });
    *slot = Arc::downgrade(&device);
    Ok(device)
}

impl Device {
    // Asks the driver to let go of memory the device no longer needs.
    fn trim(&self) {
        if let Ok(dxgi) = self.d3d.cast::<IDXGIDevice3>() {
            unsafe { dxgi.Trim() };
        }
    }

    // Turns the fault into device lost when the device was removed meanwhile.
    pub(crate) fn blame(&self, fault: Fault) -> Fault {
        match unsafe { self.d3d.GetDeviceRemovedReason() } {
            Ok(()) => fault,
            Err(_) => Fault { error: VideoError::DeviceLost, ..fault },
        }
    }
}

// ------------ Swap Chains ------------
// On Windows 11 frames go to a composition swapchain that no DXGI present touches, so game overlays ignore us.
// Elsewhere a flip-sequential composition swap chain is used, and either is resized in place so its surface stays.

const BUFFERS: usize = 2;
const COMPOSITION_ALL_ACCESS: u32 = 0x3;

type CreateFactory = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT;
type CreateSurfaceHandle = unsafe extern "system" fn(u32, *const c_void, *mut HANDLE) -> HRESULT;

// Returns the composition swapchain factory when this Windows has and supports it, or nothing.
fn presentation_factory(d3d: &ID3D11Device) -> Option<IPresentationFactory> {
    let found = find_function("dcomp.dll", "CreatePresentationFactory")?;
    let create = unsafe { std::mem::transmute::<usize, CreateFactory>(found) };
    let mut made = std::ptr::null_mut();
    unsafe { create(d3d.as_raw(), &IPresentationFactory::IID, &mut made) }.ok().ok()?;
    if made.is_null() {
        return None;
    }
    let factory = unsafe { IPresentationFactory::from_raw(made) };
    (unsafe { factory.IsPresentationSupported() } != 0).then_some(factory)
}

// Makes a composition surface handle, or returns nothing when this Windows lacks the call.
fn surface_handle() -> Option<Handle> {
    let found = find_function("dcomp.dll", "DCompositionCreateSurfaceHandle")?;
    let create = unsafe { std::mem::transmute::<usize, CreateSurfaceHandle>(found) };
    let mut handle = HANDLE::default();
    unsafe { create(COMPOSITION_ALL_ACCESS, std::ptr::null(), &mut handle) }.ok().ok()?;
    Some(Handle(handle.0 as isize)).filter(Handle::live)
}

pub(crate) enum Shown {
    Chain(IDXGISwapChain1),
    Handle(Handle),
}

unsafe impl Send for Shown {}

impl Shown {
    // Makes the compositor surface that shows the swap chain or the surface handle.
    pub(crate) fn surface(&self, interop: &ICompositorInterop) -> windows::core::Result<ICompositionSurface> {
        match self {
            Shown::Chain(chain) => unsafe { interop.CreateCompositionSurfaceForSwapChain(chain) },
            Shown::Handle(handle) => unsafe { interop.CreateCompositionSurfaceForHandle(handle.raw()) },
        }
    }
}

struct Buffer {
    texture: ID3D11Texture2D,
    buffer: IPresentationBuffer,
    available: Handle,
}

struct Composed {
    manager: IPresentationManager,
    surface: IPresentationSurface,
    handle: Handle,
    buffers: Vec<Buffer>,
    current: usize,
}

impl Composed {
    // Makes a composition swapchain on a new surface handle with its buffers at the given size.
    fn new(device: &Device, factory: &IPresentationFactory, size: (u32, u32)) -> Result<Composed, Fault> {
        let Some(handle) = surface_handle() else {
            return Err(Fault::new(VideoError::CannotPlay, "no composition surface handle"));
        };
        let manager = unsafe { factory.CreatePresentationManager() }?;
        let surface = unsafe { manager.CreatePresentationSurface(handle.raw()) }?;
        unsafe {
            surface.SetAlphaMode(DXGI_ALPHA_MODE_IGNORE)?;
            surface.SetColorSpace(DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709)?;
        }
        let mut composed = Composed { manager, surface, handle, buffers: Vec::new(), current: 0 };
        composed.fill(device, size)?;
        Ok(composed)
    }

    // Makes the swapchain's two shared buffers again at the given size and shows the whole of them.
    fn fill(&mut self, device: &Device, size: (u32, u32)) -> Result<(), Fault> {
        self.buffers.clear();
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32,
        };
        for _ in 0..BUFFERS {
            let mut texture = None;
            unsafe { device.d3d.CreateTexture2D(&desc, None, Some(&mut texture)) }?;
            let Some(texture) = texture else {
                return Err(Fault::new(VideoError::CannotPlay, "no presentation buffer"));
            };
            let buffer = unsafe { self.manager.AddBufferFromResource(&texture) }?;
            let available = unsafe { buffer.GetAvailableEvent() }?;
            self.buffers.push(Buffer { texture, buffer, available: Handle(available.0 as isize) });
        }
        let whole = RECT { left: 0, top: 0, right: size.0 as i32, bottom: size.1 as i32 };
        unsafe { self.surface.SetSourceRect(&whole) }?;
        Ok(())
    }

    // Returns a free buffer to draw into, waiting up to 100 ms, or nothing when none comes free.
    fn back(&mut self) -> Option<ID3D11Texture2D> {
        let free = |buffers: &[Buffer]| {
            buffers.iter().position(|buffer| unsafe { buffer.buffer.IsAvailable() }.is_ok_and(|yes| yes != 0))
        };
        let found = free(&self.buffers).or_else(|| {
            let events: Vec<HANDLE> = self.buffers.iter().map(|buffer| buffer.available.raw()).collect();
            let waited = unsafe { WaitForMultipleObjects(&events, false, LATE.as_millis() as u32) };
            let index = waited.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
            (index < events.len()).then_some(index).or_else(|| free(&self.buffers))
        })?;
        self.current = found;
        Some(self.buffers[found].texture.clone())
    }

    // Presents the buffer last drawn, reporting device lost when the presentation manager was lost.
    fn present(&self) -> Result<(), Fault> {
        let Some(buffer) = self.buffers.get(self.current) else {
            return Ok(());
        };
        unsafe { self.surface.SetBuffer(&buffer.buffer) }?;
        match unsafe { self.manager.Present() } {
            Err(error) if error.code() == PRESENTATION_ERROR_LOST => {
                Err(Fault::new(VideoError::DeviceLost, "the presentation manager was lost"))
            }
            done => Ok(done?),
        }
    }
}

enum Way {
    Chain(IDXGISwapChain1),
    Composed(Composed),
}

pub(crate) struct Swap {
    way: Way,
    pub(crate) size: (u32, u32),
}

impl Swap {
    // Makes the video's swap chain, a composition swapchain when it can and a flip-sequential one otherwise.
    pub(crate) fn new(device: &Device, size: (u32, u32)) -> Result<Swap, Fault> {
        if let Some(factory) = device.presentation.as_ref() {
            match Composed::new(device, factory, size) {
                Ok(composed) => return Ok(Swap { way: Way::Composed(composed), size }),
                Err(fault) => log::debug!("A video falls back to a swap chain: {}", fault.why),
            }
        }
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.0,
            Height: size.1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let chain = unsafe { device.factory.CreateSwapChainForComposition(&device.d3d, &desc, None) }?;
        Ok(Swap { way: Way::Chain(chain), size })
    }

    // Resizes the swap chain's buffers in place, so the surface made of it stays.
    pub(crate) fn resize(&mut self, device: &Device, size: (u32, u32)) -> Result<(), Fault> {
        match &mut self.way {
            Way::Chain(chain) => {
                let format = DXGI_FORMAT_B8G8R8A8_UNORM;
                unsafe { chain.ResizeBuffers(2, size.0, size.1, format, DXGI_SWAP_CHAIN_FLAG(0)) }?;
            }
            Way::Composed(composed) => composed.fill(device, size)?,
        }
        self.size = size;
        Ok(())
    }

    // Returns the buffer to draw the next frame into, or nothing when no buffer came free in time.
    pub(crate) fn back(&mut self) -> Result<Option<ID3D11Texture2D>, Fault> {
        match &mut self.way {
            Way::Chain(chain) => Ok(Some(unsafe { chain.GetBuffer::<ID3D11Texture2D>(0) }?)),
            Way::Composed(composed) => Ok(composed.back()),
        }
    }

    // Presents the frame just drawn.
    pub(crate) fn present(&self) -> Result<(), Fault> {
        match &self.way {
            Way::Chain(chain) => Ok(unsafe { chain.Present(0, DXGI_PRESENT(0)) }.ok()?),
            Way::Composed(composed) => composed.present(),
        }
    }

    // Returns what the UI thread makes a surface from, a copy of the handle for a composition swapchain.
    pub(crate) fn shown(&self) -> Option<Shown> {
        match &self.way {
            Way::Chain(chain) => Some(Shown::Chain(chain.clone())),
            Way::Composed(composed) => {
                let process = unsafe { GetCurrentProcess() };
                let (source, mut copy) = (composed.handle.raw(), HANDLE::default());
                let copied =
                    unsafe { DuplicateHandle(process, source, process, &mut copy, 0, false, DUPLICATE_SAME_ACCESS) };
                copied.ok().map(|_| Shown::Handle(Handle(copy.0 as isize)))
            }
        }
    }
}

// ------------ Reading ------------
// The source reader on the video device: the first video stream only, decoded to NV12 on the graphics card, its
// format checked, and read again from the start at the end of the stream.

#[derive(Clone, Copy, PartialEq)]
struct Format {
    crop: RECT,
    colour: DXGI_COLOR_SPACE_TYPE,
    interval: i64,
}

impl Format {
    // Returns the size of the picture inside the crop.
    fn natural(&self) -> (u32, u32) {
        ((self.crop.right - self.crop.left).max(0) as u32, (self.crop.bottom - self.crop.top).max(0) as u32)
    }
}

enum Item {
    Format(Format),
    Frame { sample: IMFSample, time: i64, duration: i64, first: bool },
}

unsafe impl Send for Item {}

// Reads the stream's crop, frame interval and colour space, refusing HDR and oversized files.
fn format(reader: &IMFSourceReader) -> Result<Format, Fault> {
    let kind = unsafe { reader.GetCurrentMediaType(STREAM) }?;
    let size = unsafe { kind.GetUINT64(&MF_MT_FRAME_SIZE) }?;
    let mut area = MFVideoArea::default();
    let length = std::mem::size_of::<MFVideoArea>();
    let blob = unsafe { std::slice::from_raw_parts_mut(&mut area as *mut MFVideoArea as *mut u8, length) };
    let found = unsafe { kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, blob, None) }.is_ok();
    let (left, top) = (i32::from(area.OffsetX.value), i32::from(area.OffsetY.value));
    let crop = match found && area.Area.cx > 0 && area.Area.cy > 0 {
        true => RECT { left, top, right: left + area.Area.cx, bottom: top + area.Area.cy },
        false => RECT { left: 0, top: 0, right: (size >> 32) as i32, bottom: size as u32 as i32 },
    };
    let rate = unsafe { kind.GetUINT64(&MF_MT_FRAME_RATE) }.unwrap_or(0);
    let (above, below) = ((rate >> 32) as i64, i64::from(rate as u32));
    let interval = if above > 0 && below > 0 { 10_000_000 * below / above } else { INTERVAL };
    let number = |key: &GUID| unsafe { kind.GetUINT32(key) }.unwrap_or(0) as i32;
    let (matrix, range) = (number(&MF_MT_YUV_MATRIX), number(&MF_MT_VIDEO_NOMINAL_RANGE));
    let shape = Format { crop, colour: DXGI_COLOR_SPACE_TYPE(0), interval };
    let (w, h) = shape.natural();
    if let Err(error) = admit((w, h), number(&MF_MT_TRANSFER_FUNCTION)) {
        return Err(Fault::new(error, &format!("a {w} x {h} video this route cannot show (HDR or too large)")));
    }
    let bt601 = matrix == MFVideoTransferMatrix_BT601.0 || (matrix != MFVideoTransferMatrix_BT709.0 && h <= 576);
    let colour = match (bt601, range == MFNominalRange_0_255.0) {
        (false, false) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
        (false, true) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709,
        (true, false) => DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601,
        (true, true) => DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601,
    };
    Ok(Format { colour, ..shape })
}

// Moves the reader back to the start of the file.
fn rewind(reader: &IMFSourceReader) -> Result<(), Fault> {
    let zero = PROPVARIANT_0_0 { vt: VT_I8, ..Default::default() };
    let start = PROPVARIANT { Anonymous: PROPVARIANT_0 { Anonymous: ManuallyDrop::new(zero) } };
    unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &start) }?;
    Ok(())
}

// Opens a source reader on the video device that decodes the first video stream to NV12.
fn open_reader(device: &Device, path: &Path) -> Result<IMFSourceReader, Fault> {
    let refused = |error: Error| Fault::new(VideoError::CannotPlay, &format!("the file could not be opened: {error}"));
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let Some(attributes) = attributes else {
            return Err(Fault::new(VideoError::CannotPlay, "no attribute store"));
        };
        attributes.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &device.manager)?;
        let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &attributes).map_err(refused)?;
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(STREAM, true).map_err(refused)?;
        let wanted = MFCreateMediaType()?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        reader.SetCurrentMediaType(STREAM, None, &wanted).map_err(refused)?;
        Ok(reader)
    }
}

// Reads frames and format changes into the channel, looping the file until the feed stops.
fn read(device: &Device, feed: &Feed, path: &Path, frames: &SyncSender<Item>) -> Result<(), Fault> {
    let reader = open_reader(device, path)?;
    if frames.send(Item::Format(format(&reader)?)).is_err() {
        return Ok(());
    }
    let (mut first, mut count) = (true, 0u64);
    while !feed.stopped() {
        let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
        unsafe { reader.ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample)) }?;
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err(Fault::new(VideoError::CannotPlay, "the reader reported a stream error"));
        }
        let changed = flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0;
        if changed && frames.send(Item::Format(format(&reader)?)).is_err() {
            break;
        }
        if let Some(sample) = sample {
            let duration = unsafe { sample.GetSampleDuration() }.unwrap_or(0);
            if frames.send(Item::Frame { sample, time, duration, first }).is_err() {
                break;
            }
            (first, count) = (false, count + 1);
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            if count == 0 {
                return Err(Fault::new(VideoError::CannotPlay, "the video stream has no frames"));
            }
            rewind(&reader)?;
            (first, count) = (true, 0);
        }
    }
    Ok(())
}

// ------------ Showing ------------
// Each frame is shown at its time on a high-resolution timer, the first one even while paused.
// A trim follows a second after each loop point, so the device lets go of memory the loop no longer needs.

struct Convert {
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    targets: HashMap<usize, ID3D11VideoProcessorOutputView>,
    views: HashMap<(usize, u32), ID3D11VideoProcessorInputView>,
}

impl Convert {
    // Makes a video processor that turns the video's frames into BGRA at the given size.
    fn new(device: &Device, size: (u32, u32), format: &Format) -> Result<Convert, Fault> {
        let natural = format.natural();
        let rate = DXGI_RATIONAL { Numerator: 10_000_000, Denominator: format.interval.max(1) as u32 };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: natural.0,
            InputHeight: natural.1,
            OutputFrameRate: rate,
            OutputWidth: size.0,
            OutputHeight: size.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        let context = &device.context;
        unsafe {
            let enumerator = device.video.CreateVideoProcessorEnumerator(&content)?;
            let processor = device.video.CreateVideoProcessor(&enumerator, 0)?;
            context.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&format.crop));
            context.VideoProcessorSetStreamColorSpace1(&processor, 0, format.colour);
            context.VideoProcessorSetOutputColorSpace1(&processor, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            Ok(Convert { enumerator, processor, targets: HashMap::new(), views: HashMap::new() })
        }
    }

    // Returns the output view for a back buffer, made once per buffer and kept.
    fn target(&mut self, device: &Device, back: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorOutputView, Fault> {
        let key = back.as_raw() as usize;
        if let Some(target) = self.targets.get(&key) {
            return Ok(target.clone());
        }
        let view = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut target = None;
        unsafe { device.video.CreateVideoProcessorOutputView(back, &self.enumerator, &view, Some(&mut target)) }?;
        let Some(target) = target else {
            return Err(Fault::new(VideoError::CannotPlay, "no video processor output view"));
        };
        self.targets.insert(key, target.clone());
        Ok(target)
    }

    // Converts a decoded frame into the back buffer, failing when the decoder gave system memory.
    fn blt(&mut self, device: &Device, sample: &IMFSample, back: &ID3D11Texture2D) -> Result<(), Fault> {
        let target = self.target(device, back)?;
        let memory = || Fault::new(VideoError::SystemMemory, "the decoder returned a frame in system memory");
        unsafe {
            let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast().map_err(|_| memory())?;
            let mut texture: Option<ID3D11Texture2D> = None;
            buffer.GetResource(&ID3D11Texture2D::IID, &mut texture as *mut _ as *mut *mut c_void)?;
            let Some(texture) = texture else {
                return Err(memory());
            };
            let slice = buffer.GetSubresourceIndex()?;
            let key = (texture.as_raw() as usize, slice);
            if !self.views.contains_key(&key) {
                let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: slice },
                    },
                };
                let mut view = None;
                device.video.CreateVideoProcessorInputView(&texture, &self.enumerator, &desc, Some(&mut view))?;
                let Some(view) = view else {
                    return Err(Fault::new(VideoError::CannotPlay, "no video processor input view"));
                };
                self.views.insert(key, view);
            }
            let Some(view) = self.views.get(&key) else {
                return Ok(());
            };
            let stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::transmute_copy(view),
                ..Default::default()
            };
            device.context.VideoProcessorBlt(&self.processor, &target, 0, &[stream])?;
        }
        Ok(())
    }
}

struct Output {
    swap: Swap,
    convert: Option<Convert>,
}

impl Output {
    // Makes the swap chain and the converter for a format and size.
    fn new(device: &Device, format: &Format, size: (u32, u32)) -> Result<Output, Fault> {
        let swap = Swap::new(device, size)?;
        let convert = Convert::new(device, size, format)?;
        Ok(Output { swap, convert: Some(convert) })
    }

    // Resizes the swap chain if needed and makes the converter again for a new format or size.
    fn fit(&mut self, device: &Device, format: &Format, size: (u32, u32)) -> Result<(), Fault> {
        self.convert = None;
        if self.swap.size != size {
            self.swap.resize(device, size)?;
        }
        self.convert = Some(Convert::new(device, size, format)?);
        Ok(())
    }

    // Draws and presents one frame and tells whether it was shown, false when no buffer was free.
    fn show(&mut self, device: &Device, sample: &IMFSample) -> Result<bool, Fault> {
        let Some(convert) = self.convert.as_mut() else {
            return Ok(false);
        };
        let Some(back) = self.swap.back()? else {
            return Ok(false);
        };
        convert.blt(device, sample, &back)?;
        self.swap.present()?;
        Ok(true)
    }
}

// Shows each frame at its time while the video plays and hands the first swap chain to the UI thread.
fn show(device: &Device, feed: &Arc<Feed>, frames: Receiver<Item>) -> Result<(), Fault> {
    let timer = Handle::timer();
    let (mut output, mut format, mut changed) = (None::<Output>, None::<Format>, false);
    let (mut due, mut last, mut started) = (None::<Instant>, (0i64, 0i64), false);
    let mut trim = LoopTrim::default();
    for item in frames.iter() {
        let (sample, time, duration, first) = match item {
            Item::Format(next) => {
                changed |= format != Some(next);
                format = Some(next);
                continue;
            }
            Item::Frame { sample, time, duration, first } => (sample, time, duration, first),
        };
        let Some(shape) = format else {
            continue;
        };
        let size = next_size(output.as_ref().map(|made| made.swap.size), shape.natural(), feed.target());
        match output.as_mut() {
            Some(made) if changed || made.swap.size != size => made.fit(device, &shape, size)?,
            Some(_) => {}
            None => output = Some(Output::new(device, &shape, size)?),
        }
        changed = false;
        let Some(output) = output.as_mut() else {
            continue;
        };
        let step = step_of(first, time, last);
        let at = loop {
            if feed.stopped() {
                return Ok(());
            }
            if started && !feed.playing.load(Ordering::Acquire) {
                due = None;
                feed.sleep(&timer, None);
                continue;
            }
            let now = Instant::now();
            let at = due_at(due, step, now);
            if at <= now {
                break at;
            }
            feed.sleep(&timer, Some(at - now));
        };
        if let (true, true, Some(convert)) = (first, started, output.convert.as_mut()) {
            convert.views.clear();
        }
        if output.show(device, &sample)? {
            feed.showed();
        }
        drop(sample);
        if !feed.attached() {
            feed.hand(&output.swap, shape.natural());
        }
        if first {
            trim.looped(at);
        }
        if trim.due(Instant::now()) {
            device.trim();
        }
        (started, due) = (true, Some(at));
        last = (time, if duration > 0 { duration } else { shape.interval });
    }
    Ok(())
}

// ------------ Threads ------------
// A video's two threads: the reading thread owns the session and ends it, the showing thread is joined there, and
// the video device is let go on the reading thread before the feed says it ended.

// Runs a video's reading thread and its showing thread until they stop, then lets the device go and ends.
fn session(feed: Arc<Feed>, path: PathBuf) {
    let _class = playback();
    match device() {
        Ok(device) => {
            let (sender, receiver) = sync_channel(AHEAD);
            let (shown, gear) = (feed.clone(), device.clone());
            let shower = std::thread::Builder::new().name("video-show".to_string()).spawn(move || {
                let _class = playback();
                if let Err(fault) = show(&gear, &shown, receiver) {
                    shown.fail(gear.blame(fault));
                }
            });
            match shower {
                Ok(shower) => {
                    if let Err(fault) = read(&device, &feed, &path, &sender) {
                        feed.fail(device.blame(fault));
                    }
                    drop(sender);
                    let _ = shower.join();
                }
                Err(error) => feed.fail(Fault::new(VideoError::CannotPlay, &format!("no showing thread: {error}"))),
            }
            drop(device);
        }
        Err(fault) => feed.fail(fault),
    }
    feed.end();
}

// Starts a video's reading thread, failing and ending the feed at once when it cannot.
pub(crate) fn start(feed: Arc<Feed>, path: PathBuf) {
    if !feed.waits() {
        feed.fail(Fault::new(VideoError::CannotPlay, "no wake event for the video's threads"));
        feed.end();
        return;
    }
    let worker = feed.clone();
    let spawned = std::thread::Builder::new().name("video-read".to_string()).spawn(move || session(worker, path));
    if let Err(error) = spawned {
        feed.fail(Fault::new(VideoError::CannotPlay, &format!("no reading thread: {error}")));
        feed.end();
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Video Tests ------------
    // The table's rules without a device: the swap chain's size, ids, a video's life and stalls, rounded corners and
    // the packed target size.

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

#[cfg(test)]
mod reader_tests {
    use windows::Win32::Foundation::E_FAIL;
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;
    use windows::Win32::Media::MediaFoundation::MFVideoTransFunc_709;

    use super::*;

    // ------------ Video Reader Tests ------------
    // The route's rules without a device: what a file must be, failure codes, the frame clock and the trim a second
    // after each loop point.

    #[test]
    fn hdr_and_oversized_files_are_refused() {
        assert_eq!(admit((1920, 1080), MFVideoTransFunc_2084.0), Err(VideoError::Hdr));
        assert_eq!(admit((3840, 2160), MFVideoTransFunc_HLG.0), Err(VideoError::Hdr));
        assert_eq!(admit((1920, 1080), MFVideoTransFunc_709.0), Ok(()));
        assert_eq!(admit((1920, 1080), 0), Ok(()));
        assert_eq!(admit((3840, 2160), 0), Ok(()));
        assert_eq!(admit((4096, 2160), 0), Ok(()));
        assert_eq!(admit((4500, 3000), 0), Err(VideoError::CannotPlay));
        assert_eq!(admit((4096, 4096), 0), Err(VideoError::CannotPlay));
        assert_eq!(admit((0, 1080), 0), Err(VideoError::CannotPlay));
        assert!(fits((1, 1)) && !fits((5000, 100)));
    }

    #[test]
    fn a_lost_device_is_told_apart_from_a_file_that_cannot_play() {
        assert_eq!(error_of(DXGI_ERROR_DEVICE_REMOVED), VideoError::DeviceLost);
        assert_eq!(error_of(E_FAIL), VideoError::CannotPlay);
        assert_eq!(Fault::from(Error::from(DXGI_ERROR_DEVICE_REMOVED)).error, VideoError::DeviceLost);
    }

    #[test]
    fn frames_keep_their_times_until_one_is_late() {
        let start = Instant::now();
        let step = Duration::from_millis(33);
        assert_eq!(due_at(None, step, start), start);
        assert_eq!(due_at(Some(start), step, start + Duration::from_millis(10)), start + step);
        assert_eq!(due_at(Some(start), step, start + Duration::from_millis(120)), start + step);
        let late = start + Duration::from_millis(140);
        assert_eq!(due_at(Some(start), step, late), late);
        assert_eq!(step_of(false, 1_000_000, (666_667, 333_333)), Duration::from_nanos(33_333_300));
        assert_eq!(step_of(true, 0, (9_000_000, 333_333)), Duration::from_nanos(33_333_300));
        assert_eq!(step_of(false, 10, (20, 0)), Duration::ZERO);
    }

    #[test]
    fn the_device_trims_once_a_second_after_each_loop_point() {
        let start = Instant::now();
        let mut trim = LoopTrim::default();
        assert!(!trim.due(start + Duration::from_secs(5)));
        trim.looped(start);
        assert!(!trim.due(start + Duration::from_millis(270)));
        assert!(!trim.due(start + Duration::from_millis(999)));
        assert!(trim.due(start + Duration::from_secs(1)));
        assert!(!trim.due(start + Duration::from_secs(2)));
        trim.looped(start + Duration::from_secs(12));
        trim.looped(start + Duration::from_secs(13));
        assert!(!trim.due(start + Duration::from_millis(13_500)));
        assert!(trim.due(start + Duration::from_secs(14)));
    }
}
