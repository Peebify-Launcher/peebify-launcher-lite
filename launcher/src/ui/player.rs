// ------------ Player ------------
// Video with sound for the clip viewer: Media Foundation's media engine on a thread of its own, its frames moved into
// a swap chain shown under a video id; played, paused, sought, its volume, where it is, how long it runs, and closed.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows::Win32::Foundation::{RECT, S_OK};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFMediaEngine, IMFMediaEngineClassFactory, IMFMediaEngineEx, IMFMediaEngineNotify,
    IMFMediaEngineNotify_Impl, MFCreateAttributes, MFVideoNormalizedRect, MFARGB, MF_MEDIA_ENGINE_CALLBACK,
    MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_EVENT, MF_MEDIA_ENGINE_EVENT_ENDED, MF_MEDIA_ENGINE_EVENT_ERROR,
    MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA, MF_MEDIA_ENGINE_EVENT_SEEKED,
    MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::core::{Interface, BSTR};
use windows_core::implement;

use crate::event::{PlayerId, VideoId};
use crate::thread::{lock, Ui};
use crate::video::{
    self, chain_size, device, error_of, fits, issue, next_size, playback, Device, Fault, Feed, Handle, Swap, VideoError,
};

const TICK: Duration = Duration::from_micros(16_667);
const FRESH: u32 = 60;
const HEARD: [MF_MEDIA_ENGINE_EVENT; 5] = [
    MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA,
    MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY,
    MF_MEDIA_ENGINE_EVENT_SEEKED,
    MF_MEDIA_ENGINE_EVENT_ENDED,
    MF_MEDIA_ENGINE_EVENT_ERROR,
];

// ------------ Rules ------------
// The engine's seconds as whole milliseconds (an unknown or endless length is zero), a position kept inside the
// clip, the volume the engine takes, and a file's path as the URL the engine opens.

// Turns the engine's seconds into whole milliseconds, giving zero for an unknown or endless length.
fn ms_of(seconds: f64) -> u32 {
    match seconds.is_finite() && seconds > 0.0 {
        true => (seconds * 1000.0).round().min(f64::from(u32::MAX)) as u32,
        false => 0,
    }
}

// Keeps a position inside the clip once its length is known.
fn within(ms: u32, duration: u32) -> u32 {
    if duration > 0 {
        ms.min(duration)
    } else {
        ms
    }
}

// Turns milliseconds into the engine's seconds.
fn seconds_of(ms: u32) -> f64 {
    f64::from(ms) / 1000.0
}

// Returns the volume the engine takes, clamped from silence to full, or nothing when it is not a number.
fn loudness(volume: f32) -> Option<f64> {
    volume.is_finite().then(|| f64::from(volume.clamp(0.0, 1.0)))
}

// Turns a full file path, long or network form included, into the file URL the engine opens.
fn url(full: &str) -> String {
    let (lead, rest) = if let Some(rest) = full.strip_prefix(r"\\?\UNC\") {
        ("file://", rest)
    } else if let Some(rest) = full.strip_prefix(r"\\?\") {
        ("file:///", rest)
    } else if let Some(rest) = full.strip_prefix(r"\\") {
        ("file://", rest)
    } else {
        ("file:///", full)
    };
    format!("{lead}{}", rest.replace('%', "%25").replace('#', "%23").replace('\\', "/"))
}

// ------------ Steering ------------
// What the player thread does next: whether the views want it playing, whether the engine knows the clip yet,
// whether it reached the end, and how many more ticks look for a frame after a seek or a resize while paused.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Steer {
    wanted: bool,
    ready: bool,
    ended: bool,
    fresh: u32,
}

impl Steer {
    // Tells whether the thread should tick for frames: while playing, or briefly after a seek or resize.
    fn ticking(&self) -> bool {
        self.ready && ((self.wanted && !self.ended) || self.fresh > 0)
    }

    // Returns how long the thread waits before the next tick, or nothing to wait for an order alone.
    fn wait(&self) -> Option<Duration> {
        self.ticking().then_some(TICK)
    }

    // Marks the clip as wanted playing and no longer at its end.
    fn play(&mut self) {
        (self.wanted, self.ended) = (true, false);
    }

    // Marks the clip as wanted paused.
    fn pause(&mut self) {
        self.wanted = false;
    }

    // Asks for a few more ticks so a paused clip still shows its new frame.
    fn refresh(&mut self) {
        self.fresh = FRESH;
    }

    // Clears the end after a seek and asks for ticks to show the frame sought to.
    fn sought(&mut self) {
        self.ended = false;
        self.refresh();
    }

    // Marks the clip as ended and no longer wanted playing.
    fn end(&mut self) {
        (self.wanted, self.ended) = (false, true);
    }

    // Counts down the extra ticks, stopping them once a paused clip has shown its frame.
    fn ticked(&mut self, shown: bool) {
        self.fresh = if shown && !self.wanted { 0 } else { self.fresh.saturating_sub(1) };
    }
}

// ------------ The Inbox ------------
// What reaches the player thread: the views' orders and the engine's events in one queue, woken through the feed's
// event, and the position and length the views read without waiting.

enum Order {
    Play,
    Pause,
    Seek(u32),
    Volume(f64),
    Heard(MF_MEDIA_ENGINE_EVENT),
}

struct Inbox {
    orders: Mutex<VecDeque<Order>>,
    feed: Arc<Feed>,
}

impl Inbox {
    // Queues an order for the player thread and wakes it.
    fn push(&self, order: Order) {
        lock(&self.orders).push_back(order);
        self.feed.wake();
    }

    // Takes every queued order at once.
    fn take(&self) -> VecDeque<Order> {
        std::mem::take(&mut *lock(&self.orders))
    }
}

#[derive(Default)]
struct Times {
    position: AtomicU32,
    duration: AtomicU32,
}

#[implement(IMFMediaEngineNotify)]
struct Notify {
    inbox: Arc<Inbox>,
}

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    // Passes the engine events the player listens for into the inbox as orders.
    fn EventNotify(&self, event: u32, _param1: usize, _param2: u32) -> windows_core::Result<()> {
        let event = MF_MEDIA_ENGINE_EVENT(event as i32);
        if HEARD.contains(&event) {
            self.inbox.push(Order::Heard(event));
        }
        Ok(())
    }
}

// ------------ The Engine ------------
// The media engine in frame-server mode on the video device, with sound, living on its own thread.
// It ticks on its own high-resolution timer, never the compositor's clock, and shuts down on its own thread.

struct Engine {
    engine: IMFMediaEngine,
    swap: Option<Swap>,
    natural: (u32, u32),
    device: Arc<Device>,
}

impl Drop for Engine {
    // Shuts the media engine down.
    fn drop(&mut self) {
        let _ = unsafe { self.engine.Shutdown() };
    }
}

impl Engine {
    // Opens the media engine on the video device with sound and sets the clip as its source, paused.
    fn open(path: &Path, inbox: &Arc<Inbox>) -> Result<Engine, Fault> {
        let device = device()?;
        let notify: IMFMediaEngineNotify = Notify { inbox: inbox.clone() }.into();
        let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let source = BSTR::from(url(&full.to_string_lossy()));
        unsafe {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 3)?;
            let Some(attributes) = attributes else {
                return Err(Fault::new(VideoError::CannotPlay, "no attribute store"));
            };
            attributes.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &device.manager)?;
            attributes.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &notify)?;
            attributes.SetUINT32(&MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32)?;
            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let engine = factory.CreateInstance(0, &attributes)?;
            engine.SetAutoPlay(false)?;
            engine.SetLoop(false)?;
            if let Ok(timed) = engine.cast::<IMFMediaEngineEx>() {
                let _ = timed.EnableTimeUpdateTimer(false);
            }
            engine.SetSource(&source)?;
            Ok(Engine { engine, swap: None, natural: (0, 0), device })
        }
    }

    // Carries out one order or engine event, returning the engine's fault when it reported an error.
    fn obey(&mut self, order: Order, steer: &mut Steer, feed: &Feed, times: &Times) -> Result<(), Fault> {
        match order {
            Order::Play => {
                steer.play();
                if steer.ready {
                    unsafe { self.engine.Play() }?;
                }
            }
            Order::Pause => {
                steer.pause();
                unsafe { self.engine.Pause() }?;
            }
            Order::Seek(ms) => {
                let ms = within(ms, times.duration.load(Ordering::Acquire));
                unsafe { self.engine.SetCurrentTime(seconds_of(ms)) }?;
                steer.sought();
            }
            Order::Volume(level) => unsafe { self.engine.SetVolume(level) }?,
            Order::Heard(MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA) => {
                self.ready(feed, times)?;
                steer.ready = true;
                steer.refresh();
                if steer.wanted {
                    unsafe { self.engine.Play() }?;
                }
            }
            Order::Heard(MF_MEDIA_ENGINE_EVENT_ERROR) => return Err(self.error()),
            Order::Heard(MF_MEDIA_ENGINE_EVENT_ENDED) => {
                steer.end();
                times.position.store(times.duration.load(Ordering::Acquire), Ordering::Release);
            }
            Order::Heard(_) => steer.refresh(),
        }
        Ok(())
    }

    // Takes the clip's size and length once known and makes its swap chain, failing for clips it cannot show.
    fn ready(&mut self, feed: &Feed, times: &Times) -> Result<(), Fault> {
        let (mut w, mut h) = (0u32, 0u32);
        unsafe { self.engine.GetNativeVideoSize(Some(&mut w), Some(&mut h)) }?;
        if !unsafe { self.engine.HasVideo() }.as_bool() || !fits((w, h)) {
            return Err(Fault::new(VideoError::CannotPlay, &format!("a {w} x {h} clip the player cannot show")));
        }
        self.natural = (w, h);
        times.duration.store(ms_of(unsafe { self.engine.GetDuration() }), Ordering::Release);
        self.swap = Some(Swap::new(&self.device, chain_size(self.natural, feed.target()))?);
        Ok(())
    }

    // Resizes the swap chain to the size the views want, asking for a fresh frame when it changed.
    fn refit(&mut self, feed: &Feed, steer: &mut Steer) -> Result<(), Fault> {
        let Some(swap) = self.swap.as_mut() else {
            return Ok(());
        };
        let size = next_size(Some(swap.size), self.natural, feed.target());
        if swap.size != size {
            swap.resize(&self.device, size)?;
            steer.refresh();
        }
        Ok(())
    }

    // Moves the engine's new frame, if one is due, into the swap chain and hands it to the views.
    fn frame(&mut self, feed: &Arc<Feed>, steer: &mut Steer) -> Result<(), Fault> {
        let Some(swap) = self.swap.as_mut() else {
            return Ok(());
        };
        let mut time = 0i64;
        let tick = Interface::vtable(&self.engine).OnVideoStreamTick;
        let shown = unsafe { tick(Interface::as_raw(&self.engine), &mut time) } == S_OK;
        if shown {
            let whole = MFVideoNormalizedRect { left: 0.0, top: 0.0, right: 1.0, bottom: 1.0 };
            let target = RECT { left: 0, top: 0, right: swap.size.0 as i32, bottom: swap.size.1 as i32 };
            let black = MFARGB { rgbAlpha: 255, ..Default::default() };
            if let Some(back) = swap.back()? {
                unsafe { self.engine.TransferVideoFrame(&back, Some(&whole), &target, Some(&black)) }?;
                drop(back);
                swap.present()?;
                feed.hand(swap, self.natural);
            }
        }
        steer.ticked(shown);
        Ok(())
    }

    // Returns the engine's error as a fault, with the extended code when the engine gives one.
    fn error(&self) -> Fault {
        let found = unsafe { self.engine.GetError() };
        let Ok(error) = found else {
            return Fault::new(VideoError::CannotPlay, "the media engine failed without saying why");
        };
        let code = unsafe { error.GetErrorCode() };
        match unsafe { error.GetExtendedErrorCode() } {
            Err(extended) => {
                Fault { error: error_of(extended.code()), why: format!("media engine error {code}: {extended}") }
            }
            Ok(()) => Fault::new(VideoError::CannotPlay, &format!("media engine error {code}")),
        }
    }
}

// Opens a clip and plays it until stopped, blaming the device for a fault when that was the cause.
fn play_file(path: &Path, inbox: &Arc<Inbox>, times: &Times) -> Result<(), Fault> {
    let mut engine = Engine::open(path, inbox)?;
    drive(&mut engine, inbox, times).map_err(|fault| engine.device.blame(fault))
}

// Runs the player loop, carrying out orders, ticking frames and storing the position until stopped.
fn drive(engine: &mut Engine, inbox: &Arc<Inbox>, times: &Times) -> Result<(), Fault> {
    let timer = Handle::timer();
    let mut steer = Steer::default();
    loop {
        inbox.feed.sleep(&timer, steer.wait());
        if inbox.feed.stopped() {
            return Ok(());
        }
        for order in inbox.take() {
            engine.obey(order, &mut steer, &inbox.feed, times)?;
        }
        if !steer.ready {
            continue;
        }
        engine.refit(&inbox.feed, &mut steer)?;
        if steer.ticking() {
            engine.frame(&inbox.feed, &mut steer)?;
        }
        if !steer.ended {
            let now = ms_of(unsafe { engine.engine.GetCurrentTime() });
            times.position.store(now, Ordering::Release);
        }
    }
}

// Runs a player thread from start to end, reporting a fault to the feed and ending it when done.
fn run(path: PathBuf, inbox: Arc<Inbox>, times: Arc<Times>) {
    let _class = playback();
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    if let Err(fault) = play_file(&path, &inbox, &times) {
        inbox.feed.fail(fault);
    }
    if com {
        unsafe { CoUninitialize() };
    }
    inbox.feed.end();
}

// ------------ What The Views Call ------------
// Opening a clip (its thread starts at once; its frames show under the video id `video` gives, with that video's
// events), the orders, the position and length read at once, and closing it, which ends its thread.

struct Live {
    inbox: Arc<Inbox>,
    times: Arc<Times>,
}

#[derive(Default)]
struct Players {
    next: u32,
    open: HashMap<PlayerId, Live>,
}

// Opens a clip on its own player thread and returns its id, reporting failure through video events.
pub fn open(ui: &mut Ui, path: &Path) -> PlayerId {
    ui.on_quit(quit);
    let Some(feed) = video::adopt(ui) else {
        return PlayerId::default();
    };
    let inbox = Arc::new(Inbox { orders: Mutex::new(VecDeque::new()), feed });
    let times = Arc::new(Times::default());
    let Players { next, open } = ui.slot::<Players>();
    let id = PlayerId(issue(next, |taken| open.contains_key(&PlayerId(taken))));
    open.insert(id, Live { inbox: inbox.clone(), times: times.clone() });
    let (worker, path) = (inbox.clone(), path.to_path_buf());
    let spawned = match inbox.feed.waits() {
        true => std::thread::Builder::new().name("video-player".to_string()).spawn(move || run(path, worker, times)),
        false => Err(std::io::Error::other("no wake event")),
    };
    if let Err(error) = spawned {
        inbox.feed.fail(Fault::new(VideoError::CannotPlay, &format!("no player thread: {error}")));
        inbox.feed.end();
    }
    id
}

// Returns the video id the player's frames show under, or nothing when it is closed.
pub fn video(ui: &mut Ui, player: PlayerId) -> Option<VideoId> {
    ui.slot::<Players>().open.get(&player).map(|live| live.inbox.feed.id)
}

// Sends an order to an open player, doing nothing when it is closed.
fn order(ui: &mut Ui, player: PlayerId, order: Order) {
    if let Some(live) = ui.slot::<Players>().open.get(&player) {
        live.inbox.push(order);
    }
}

// Starts or resumes playing the clip.
pub fn play(ui: &mut Ui, player: PlayerId) {
    order(ui, player, Order::Play);
}

// Pauses the clip.
pub fn pause(ui: &mut Ui, player: PlayerId) {
    order(ui, player, Order::Pause);
}

// Seeks the clip to a position kept inside it, which reads back at once before the engine catches up.
pub fn seek(ui: &mut Ui, player: PlayerId, ms: u32) {
    if let Some(live) = ui.slot::<Players>().open.get(&player) {
        let at = within(ms, live.times.duration.load(Ordering::Acquire));
        live.times.position.store(at, Ordering::Release);
        live.inbox.push(Order::Seek(at));
    }
}

// Sets the clip's volume, ignoring a value that is not a number.
pub fn volume(ui: &mut Ui, player: PlayerId, volume: f32) {
    if let Some(level) = loudness(volume) {
        order(ui, player, Order::Volume(level));
    }
}

// Returns where the clip is in milliseconds without waiting, or zero when it is closed.
pub fn position_ms(ui: &mut Ui, player: PlayerId) -> u32 {
    ui.slot::<Players>().open.get(&player).map_or(0, |live| live.times.position.load(Ordering::Acquire))
}

// Returns the clip's length in milliseconds, or zero while unknown or once closed.
pub fn duration_ms(ui: &mut Ui, player: PlayerId) -> u32 {
    ui.slot::<Players>().open.get(&player).map_or(0, |live| live.times.duration.load(Ordering::Acquire))
}

// Closes a player and its video, which ends its thread.
pub fn close(ui: &mut Ui, player: PlayerId) {
    if let Some(live) = ui.slot::<Players>().open.remove(&player) {
        video::release(ui, live.inbox.feed.id);
    }
}

// Closes every open player when the UI thread quits.
fn quit(ui: &mut Ui) {
    let open = std::mem::take(&mut ui.slot::<Players>().open);
    for live in open.into_values() {
        video::release(ui, live.inbox.feed.id);
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Player Tests ------------
    // The player's rules without an engine: seconds and milliseconds, a position kept inside the clip, the volume, the
    // URL of a path, and what the thread does after each order.

    #[test]
    fn engine_seconds_become_whole_milliseconds_and_unknown_lengths_zero() {
        assert_eq!(ms_of(12.3456), 12_346);
        assert_eq!(ms_of(0.0004), 0);
        assert_eq!(ms_of(0.0005), 1);
        assert_eq!(ms_of(-1.0), 0);
        assert_eq!(ms_of(f64::NAN), 0);
        assert_eq!(ms_of(f64::INFINITY), 0);
        assert_eq!(ms_of(1.0e12), u32::MAX);
        assert_eq!(seconds_of(1_500), 1.5);
        assert_eq!(seconds_of(ms_of(83.25)), 83.25);
    }

    #[test]
    fn a_position_stays_inside_the_clip_once_its_length_is_known() {
        assert_eq!(within(90_000, 60_000), 60_000);
        assert_eq!(within(30_000, 60_000), 30_000);
        assert_eq!(within(90_000, 0), 90_000);
    }

    #[test]
    fn the_volume_is_kept_between_silence_and_full() {
        assert_eq!(loudness(0.5), Some(0.5));
        assert_eq!(loudness(1.7), Some(1.0));
        assert_eq!(loudness(-0.2), Some(0.0));
        assert_eq!(loudness(f32::NAN), None);
    }

    #[test]
    fn paths_become_file_urls() {
        assert_eq!(url(r"\\?\C:\Clips\Wuthering Waves\a.mp4"), "file:///C:/Clips/Wuthering Waves/a.mp4");
        assert_eq!(url(r"C:\Clips\100% #1.mp4"), "file:///C:/Clips/100%25 %231.mp4");
        assert_eq!(url(r"\\?\UNC\nas\clips\a.mp4"), "file://nas/clips/a.mp4");
        assert_eq!(url(r"\\nas\clips\a.mp4"), "file://nas/clips/a.mp4");
    }

    #[test]
    fn the_thread_ticks_while_playing_and_briefly_after_a_seek_while_paused() {
        let mut steer = Steer::default();
        steer.play();
        assert!(!steer.ticking() && steer.wait().is_none());
        steer.ready = true;
        assert_eq!(steer.wait(), Some(TICK));
        steer.pause();
        assert!(!steer.ticking());
        steer.sought();
        assert!(steer.ticking());
        steer.ticked(false);
        assert_eq!(steer.fresh, FRESH - 1);
        steer.ticked(true);
        assert!(!steer.ticking());
        steer.refresh();
        for _ in 0..FRESH {
            steer.ticked(false);
        }
        assert!(!steer.ticking());
        steer.play();
        steer.end();
        assert!(!steer.wanted && steer.ended && !steer.ticking());
        steer.sought();
        assert!(!steer.ended && steer.ticking());
        steer.play();
        steer.ticked(true);
        assert!(steer.ticking());
    }
}
