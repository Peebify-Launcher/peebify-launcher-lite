// ------------ Images ------------
// Image nodes: their sources, fit and filters, uploads on the UI thread, the budgeted cache and the idle trim.
// The compositor side is below; animated frames and their playback live in the animated and film modules.

pub(crate) mod animated;
pub(crate) mod film;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use windows::UI::Composition::{
    CompositionDrawingSurface, CompositionMaskBrush, CompositionObject, CompositionStretch, CompositionSurfaceBrush,
    Compositor, ContainerVisual, ICompositionSurface, SpriteVisual, Visual,
};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_OPTIONS_NONE,
    D2D1_BITMAP_PROPERTIES1, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_ROUNDED_RECT,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::core::{Interface, Result, HRESULT, HSTRING};
use windows_numerics::{Matrix3x2, Vector2, Vector3};

use crate::compose::Compose;
use crate::decode::{self, Done, Filters, Job, Pixels, Pool, Want};
use crate::devices::{self, Generation, Health};
use crate::event::Event;
pub use crate::image::animated::{survey, Survey};
pub use crate::image::film::rest;
use crate::image::film::{Film, Frame, Roll};
use crate::look::{Content, Corners};
use crate::motion::{Clock, Timed};
use crate::scene::{NodeId, Property, Scene};
use crate::spring::Motion;
use crate::stage::{self, Stage};
use crate::thread::{Delay, Poster, Ui};
use crate::window::{self, WindowId};
use crate::{Curve, Rect};

const LARGE_AREA: u64 = 512 * 512;
const THUMBNAILS: u64 = 64 * 1024 * 1024;
const STILLS: u64 = 128 * 1024 * 1024;
const FEWEST_STILLS: usize = 2;
const FAILURES: usize = 256;
const SCENES: usize = 16;
const TRIES: u8 = 3;
const TRIM_AFTER: Duration = Duration::from_secs(1);
const FADE: Curve = Curve { x1: 0.42, y1: 0.0, x2: 0.58, y2: 1.0 };

// ------------ The Look ------------
// What a page asks of an image in CSS px: source, object-fit and position, corners, mirror, crop and filters.
// A thumbnail's JPEG may be decoded at a reduced size on its way to the same pixels.

#[derive(Clone, Debug, PartialEq)]
pub struct ImageLook {
    pub source: Source,
    pub fit: Fit,
    pub radius: Corners,
    pub at: (f32, f32),
    pub mirror: bool,
    pub crop: Option<(f32, f32, f32)>,
    pub gray: bool,
    pub blur: f32,
    pub saturate: f32,
    pub dim: f32,
    pub fade_ms: u32,
    pub thumb: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    File(PathBuf),
    Bytes { key: u64, bytes: Arc<[u8]> },
    Embedded { key: &'static str, bytes: &'static [u8] },
    Frame { path: PathBuf, at_ms: u32 },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Fit {
    #[default]
    Cover,
    Contain,
    Fill,
}

impl ImageLook {
    // Returns a plain look for the source: cover fit, centred, no corners, crop, filters or fade.
    pub fn of(source: Source) -> ImageLook {
        ImageLook {
            source,
            fit: Fit::Cover,
            radius: Corners::default(),
            at: (0.5, 0.5),
            mirror: false,
            crop: None,
            gray: false,
            blur: 0.0,
            saturate: 1.0,
            dim: 0.0,
            fade_ms: 0,
            thumb: false,
        }
    }

    // Returns the account crop's zoom, one when there is no crop, and never below 0.01.
    pub(crate) fn zoom(&self) -> f32 {
        self.crop.map_or(1.0, |crop| crop.2).max(0.01)
    }
}

// ------------ Cache Keys ------------
// One decoded picture per source, physical box size, fit, zoom, filters and thumbnail mark. A file is known by its
// path, bytes by the key their owner gives, an embedded file by its name and a video still by its path and time.

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Origin {
    File(PathBuf),
    Bytes(u64),
    Embedded(&'static str),
    Frame(PathBuf, u32),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    origin: Origin,
    area: (u32, u32),
    fit: Fit,
    zoom: u32,
    gray: bool,
    saturate: u32,
    blur: u32,
    dim: u32,
    thumb: bool,
}

// Returns a float's bits with negative zero folded into zero, so equal values key alike.
fn bits(value: f32) -> u32 {
    (value + 0.0).to_bits()
}

impl Origin {
    // Returns what identifies a source in the cache: its path, owner key, embedded name or video still.
    fn of(source: &Source) -> Origin {
        match source {
            Source::File(path) => Origin::File(path.clone()),
            Source::Bytes { key, .. } => Origin::Bytes(*key),
            Source::Embedded { key, .. } => Origin::Embedded(key),
            Source::Frame { path, at_ms } => Origin::Frame(path.clone(), *at_ms),
        }
    }
}

impl Key {
    // Returns the cache key for a look at a physical box size, or none when the box is empty.
    pub(crate) fn of(look: &ImageLook, area: (i32, i32), scale: f32) -> Option<Key> {
        if area.0 <= 0 || area.1 <= 0 {
            return None;
        }
        let saturate = if look.gray { 1.0 } else { look.saturate.max(0.0) };
        Some(Key {
            origin: Origin::of(&look.source),
            area: (area.0 as u32, area.1 as u32),
            fit: look.fit,
            zoom: bits(look.zoom()),
            gray: look.gray,
            saturate: bits(saturate),
            blur: bits(look.blur.max(0.0) * scale),
            dim: bits(look.dim.clamp(0.0, 1.0)),
            thumb: look.thumb,
        })
    }

    // Tells whether two keys are the same source with the same filters, whatever their sizes.
    fn kin(&self, other: &Key) -> bool {
        let filters = |key: &Key| (key.gray, key.saturate, key.blur, key.dim);
        self.origin == other.origin && filters(self) == filters(other)
    }

    // Returns what the decode workers must produce for this key: size, fit, zoom, filters and thumbnail mark.
    fn want(&self) -> Want {
        let filters = Filters {
            gray: self.gray,
            saturate: f32::from_bits(self.saturate),
            blur: f32::from_bits(self.blur),
            dim: f32::from_bits(self.dim),
        };
        Want { area: self.area, fit: self.fit, zoom: f32::from_bits(self.zoom), filters, thumb: self.thumb }
    }
}

// ------------ The Cache ------------
// Pictures no node shows stay within 64 MiB of thumbnails and 128 MiB of large stills, half that on shared memory.
// The two newest stills are always kept, and recent failures too, so a broken file is not decoded again.

struct Picture {
    surface: CompositionDrawingSurface,
    size: (u32, u32),
    made: u32,
    slot: Option<u64>,
    film: Option<Rc<Film>>,
}

enum Held {
    Waiting,
    Ready(Picture),
    Failed,
}

struct Entry {
    held: Held,
    natural: Option<(u32, u32)>,
    users: u32,
    used: u64,
    batch: u64,
    idle: bool,
}

enum Found {
    Ready { surface: CompositionDrawingSurface, made: u32, natural: (u32, u32), film: Option<Rc<Film>> },
    Waiting,
    Failed,
    Missing,
}

struct Showing {
    key: Key,
    made: u32,
    natural: (u32, u32),
    film: Option<Rc<Film>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Spare {
    bytes: u64,
    large: bool,
    failed: bool,
    used: u64,
}

// Returns the spare entries to drop, newest kept first, within the thumbnail, still and failure budgets cut by share.
fn evictions(spares: &[Spare], share: u64) -> Vec<usize> {
    let (thumbnails, still_cap) = (THUMBNAILS / share.max(1), STILLS / share.max(1));
    let mut order: Vec<usize> = (0..spares.len()).collect();
    order.sort_by(|a, b| spares[*b].used.cmp(&spares[*a].used));
    let (mut bytes, mut stills, mut failures, mut full) = (0u64, 0usize, 0usize, false);
    let (mut still_bytes, mut stills_full) = (0u64, false);
    let mut doomed = Vec::new();
    for at in order {
        let spare = spares[at];
        let kept = if spare.failed {
            failures += 1;
            failures <= FAILURES
        } else if spare.large {
            stills += 1;
            stills_full |= stills > FEWEST_STILLS && still_bytes + spare.bytes > still_cap;
            if !stills_full {
                still_bytes += spare.bytes;
            }
            !stills_full
        } else {
            full |= bytes + spare.bytes > thumbnails;
            if !full {
                bytes += spare.bytes;
            }
            !full
        };
        if !kept {
            doomed.push(at);
        }
    }
    doomed.sort_unstable();
    doomed
}

// Tells whether a picture is large, at least 512 by 512 pixels in area.
fn large(size: (u32, u32)) -> bool {
    u64::from(size.0) * u64::from(size.1) >= LARGE_AREA
}

impl Entry {
    // Returns a fresh entry waiting for its decode, held by no node.
    fn waiting() -> Entry {
        Entry { held: Held::Waiting, natural: None, users: 0, used: 0, batch: 0, idle: false }
    }

    // Returns what an entry no node holds costs the cache, or none while it is held or still waiting.
    fn spare(&self) -> Option<Spare> {
        if self.users > 0 {
            return None;
        }
        let used = self.used;
        match &self.held {
            Held::Waiting => None,
            Held::Failed => Some(Spare { bytes: 0, large: false, failed: true, used }),
            Held::Ready(picture) => {
                let (w, h) = (u64::from(picture.size.0), u64::from(picture.size.1));
                let film = picture.film.as_ref().map_or(0, |film| film.bytes);
                Some(Spare { bytes: (w * h * 4 + film) * 5 / 4, large: large(picture.size), failed: false, used })
            }
        }
    }
}

// ------------ Per Thread And Per Scene ------------
// The UI thread keeps the decode workers, the cache, decodes waiting for devices and per-scene node state.
// Busy means a decode a node waits for still runs; warming means an idle warm decode still does.

#[derive(Default)]
struct Seen {
    natural: HashMap<NodeId, (u32, u32)>,
    told: HashMap<NodeId, (Origin, bool)>,
    wanted: Vec<Key>,
    batch: u64,
    at: u64,
    rested: u64,
}

#[derive(Default)]
struct Images {
    pool: Option<Pool>,
    entries: HashMap<Key, Entry>,
    scenes: HashMap<u32, Seen>,
    waiting: Vec<(Done, u8)>,
    generation: Option<u32>,
    tick: u64,
    batch: u64,
    slots: u64,
    nudged: bool,
    waited: bool,
    held: bool,
    loosened: bool,
    parked: Vec<Job>,
}

thread_local! {
    static IMAGES: RefCell<Images> = RefCell::new(Images::default());
}

// Runs a job on the thread's images, returning none when they are busy or gone.
fn with<R>(job: impl FnOnce(&mut Images) -> R) -> Option<R> {
    IMAGES.try_with(|images| images.try_borrow_mut().ok().map(|mut images| job(&mut images))).ok().flatten()
}

impl Images {
    // Returns the next use stamp, which orders entries by how recently they were used.
    fn stamp(&mut self) -> u64 {
        self.tick += 1;
        self.tick
    }

    // Finds a key's picture, treating one made on older devices as missing.
    fn find(&self, key: &Key, generation: Option<u32>) -> Found {
        let Some(entry) = self.entries.get(key) else {
            return Found::Missing;
        };
        match &entry.held {
            Held::Waiting => Found::Waiting,
            Held::Failed => Found::Failed,
            Held::Ready(picture) if generation.is_none_or(|now| now == picture.made) => Found::Ready {
                surface: picture.surface.clone(),
                made: picture.made,
                natural: entry.natural.unwrap_or(picture.size),
                film: picture.film.clone(),
            },
            Held::Ready(_) => Found::Missing,
        }
    }

    // Returns the decoded kin that best stands in for a key, preferring the smallest one that covers it.
    fn stand_in(&self, key: &Key, generation: Option<u32>) -> Option<(Showing, CompositionDrawingSurface)> {
        let want = key.want();
        let ready = self.entries.iter().filter(|(other, _)| other.kin(key));
        let ready = ready.filter_map(|(other, entry)| match &entry.held {
            Held::Ready(picture) if generation.is_none_or(|now| now == picture.made) => Some((other, entry, picture)),
            _ => None,
        });
        let fit = |entry: &Entry, picture: &Picture| {
            let wanted = decode::decoded_size(entry.natural.unwrap_or(picture.size), &want);
            let pixels = i64::from(picture.size.0) * i64::from(picture.size.1);
            let covers = picture.size.0 >= wanted.0 && picture.size.1 >= wanted.1;
            (covers, if covers { -pixels } else { pixels })
        };
        let (other, entry, picture) = ready.max_by_key(|(_, entry, picture)| fit(entry, picture))?;
        let natural = entry.natural.unwrap_or(picture.size);
        let film = picture.film.clone();
        Some((Showing { key: other.clone(), made: picture.made, natural, film }, picture.surface.clone()))
    }

    // Marks a ready picture as just used, or starts an idle warm decode when it is missing.
    fn touch(&mut self, key: &Key, source: &Source) {
        match self.find(key, self.generation) {
            Found::Missing => self.request(key, source, true),
            Found::Ready { .. } => {
                let tick = self.stamp();
                if let Some(entry) = self.entries.get_mut(key) {
                    entry.used = tick;
                }
            }
            Found::Waiting | Found::Failed => {}
        }
    }

    // Asks for a decode a node is waiting for, ahead of any idle warm decodes.
    fn ask(&mut self, key: &Key, source: &Source) {
        self.request(key, source, false);
    }

    // Queues a decode once, hurrying a waiting idle one when a node now needs it and never retrying a failure.
    fn request(&mut self, key: &Key, source: &Source, idle: bool) {
        let Images { pool: Some(pool), entries, parked, generation, .. } = self else {
            return;
        };
        match entries.get_mut(key) {
            Some(entry @ Entry { held: Held::Waiting, .. }) => {
                if entry.idle && !idle {
                    entry.idle = false;
                    match parked.iter().position(|job| job.key == *key) {
                        Some(at) => pool.submit(Job { idle: false, ..parked.remove(at) }),
                        None => pool.hurry(key),
                    }
                }
                return;
            }
            Some(Entry { held: Held::Failed, .. }) => return,
            Some(entry) => (entry.held, entry.idle) = (Held::Waiting, idle),
            None => {
                entries.insert(key.clone(), Entry { idle, ..Entry::waiting() });
            }
        }
        let job = Job { key: key.clone(), source: source.clone(), want: key.want(), idle };
        match idle && generation.is_none() {
            true => parked.push(job),
            false => pool.submit(job),
        }
    }

    // Counts one more node showing the picture and marks it used.
    fn hold(&mut self, key: &Key) {
        let tick = self.stamp();
        if let Some(entry) = self.entries.get_mut(key) {
            (entry.users, entry.used) = (entry.users + 1, tick);
        }
    }

    // Counts one node fewer showing the picture and flags the cache for an eviction check.
    fn release(&mut self, key: &Key) {
        let tick = self.stamp();
        if let Some(entry) = self.entries.get_mut(key) {
            (entry.users, entry.used) = (entry.users.saturating_sub(1), tick);
        }
        self.loosened = true;
    }

    // Stores a finished decode, or a failure when no picture came, and flags the cache for an eviction check.
    fn arrived(&mut self, key: Key, natural: Option<(u32, u32)>, picture: Option<Picture>) {
        self.batch += 1;
        let (batch, tick) = (self.batch, self.stamp());
        let entry = self.entries.entry(key).or_insert_with(Entry::waiting);
        entry.held = picture.map_or(Held::Failed, Held::Ready);
        entry.natural = natural.or(entry.natural);
        (entry.batch, entry.used) = (batch, tick);
        self.loosened = true;
    }

    // Drops the entries over budget, returning their device slots and whether anything was freed.
    fn evict(&mut self) -> (Vec<u64>, bool) {
        let spare: Vec<(Key, Spare)> =
            self.entries.iter().filter_map(|(key, entry)| Some((key.clone(), entry.spare()?))).collect();
        let spares: Vec<Spare> = spare.iter().map(|(_, spare)| *spare).collect();
        let (mut slots, mut freed) = (Vec::new(), false);
        for at in evictions(&spares, devices::budget_share()) {
            if let Some(Entry { held: Held::Ready(picture), .. }) = self.entries.remove(&spare[at].0) {
                slots.extend(picture.slot);
                freed = true;
            }
        }
        (slots, freed)
    }

    // Drops ready pictures no node holds that were made on other devices, telling whether any went.
    fn purge(&mut self, generation: Option<u32>) -> bool {
        let before = self.entries.len();
        self.entries.retain(|_, entry| match &entry.held {
            Held::Ready(picture) => entry.users > 0 || Some(picture.made) == generation,
            _ => true,
        });
        before != self.entries.len()
    }

    // Wakes the decode workers once, so a decode waiting for devices is looked at again.
    fn nudge(&mut self) {
        if let (false, Some(pool)) = (self.nudged, &self.pool) {
            self.nudged = true;
            pool.nudge();
        }
    }
}

// Tells whether a decode a node is waiting for is still running or waiting for devices.
pub fn busy() -> bool {
    let waiting = |images: &mut Images| {
        let shown = |entry: &Entry| matches!(entry.held, Held::Waiting) && !entry.idle;
        !images.waiting.is_empty() || images.entries.values().any(shown)
    };
    with(waiting).unwrap_or(false)
}

// Tells whether a warm decode started ahead of any node is still running.
pub fn warming() -> bool {
    let warm =
        |images: &mut Images| images.entries.values().any(|entry| matches!(entry.held, Held::Waiting) && entry.idle);
    with(warm).unwrap_or(false)
}

// Returns the natural size an image node last reported, or none before its decode.
pub fn natural_size(scene: &Scene, id: NodeId) -> Option<(u32, u32)> {
    with(|images| images.scenes.get(&scene.serial).and_then(|seen| seen.natural.get(&id).copied())).flatten()
}

// ------------ Warming ------------
// Warming decodes a page's pictures ahead, so a node can show a decoded kin on its very first frame.
// Warm decodes are idle jobs that wait for the graphics devices, so they never slow the first paint.

// Decodes a picture ahead at the size a page will show it, starting the decode workers if needed.
pub fn warm(ui: &mut Ui, window: WindowId, look: &ImageLook, area: (f32, f32)) {
    let scale = window::scale(ui, window);
    let physical = ((area.0 * scale).round() as i32, (area.1 * scale).round() as i32);
    let Some(key) = Key::of(look, physical, scale) else {
        return;
    };
    let poster = ui.poster();
    with(|images| {
        images.pool.get_or_insert_with(|| Pool::new(waker(poster)));
        images.touch(&key, &look.source);
    });
}

// Tells whether any decoded kin of the look is kept, so a view can show the picture at once.
pub fn ready(look: &ImageLook, scale: f32) -> bool {
    let Some(key) = Key::of(look, (1, 1), scale) else {
        return false;
    };
    with(|images| kin_ready(&images.entries, &key, images.generation)).unwrap_or(false)
}

// Tells whether a decoded kin of the look stands on the devices that exist right now.
pub fn ready_now(look: &ImageLook, scale: f32) -> bool {
    let Some(key) = Key::of(look, (1, 1), scale) else {
        return false;
    };
    with(|images| images.generation.is_some() && kin_ready(&images.entries, &key, images.generation)).unwrap_or(false)
}

// Returns the natural size of a decoded kin of the look, so a view can size its box early.
pub fn natural(look: &ImageLook, scale: f32) -> Option<(u32, u32)> {
    let key = Key::of(look, (1, 1), scale)?;
    with(|images| kin_natural(&images.entries, &key, images.generation)).flatten()
}

// Returns the natural size of the first ready kin of a key on the given devices.
fn kin_natural(entries: &HashMap<Key, Entry>, key: &Key, generation: Option<u32>) -> Option<(u32, u32)> {
    entries.iter().find_map(|(other, entry)| match &entry.held {
        Held::Ready(picture) if other.kin(key) && generation.is_none_or(|now| now == picture.made) => entry.natural,
        _ => None,
    })
}

// Tells whether any kin of a key is ready on the given devices.
fn kin_ready(entries: &HashMap<Key, Entry>, key: &Key, generation: Option<u32>) -> bool {
    entries.iter().any(|(other, entry)| match &entry.held {
        Held::Ready(picture) => other.kin(key) && generation.is_none_or(|now| now == picture.made),
        _ => false,
    })
}

// ------------ Trimming ------------
// The devices are fully trimmed one second after the last call: after uploads, an eviction or a page change.
// Resting drops every picture no node shows; letting the devices go drops the rest and pending decodes.

#[derive(Default)]
struct Trimming(Option<Delay>);

// Schedules a full trim of the graphics devices one second from now, replacing any earlier one.
pub fn trim_soon(ui: &mut Ui) {
    if let Some(delay) = ui.slot::<Trimming>().0.take() {
        ui.cancel(delay);
    }
    let delay = ui.after(TRIM_AFTER, |ui| {
        ui.slot::<Trimming>().0 = None;
        devices::trim(ui);
    });
    ui.slot::<Trimming>().0 = Some(delay);
}

// Drops every picture no node shows, forgets their device slots and schedules a trim.
pub fn drop_spares(ui: &mut Ui) {
    let slots = with(|images| {
        let spare = |entry: &Entry| entry.users == 0 && matches!(entry.held, Held::Ready(_));
        let gone: Vec<Key> =
            images.entries.iter().filter(|(_, entry)| spare(entry)).map(|(key, _)| key.clone()).collect();
        let mut slots = Vec::new();
        for key in gone {
            if let Some(Entry { held: Held::Ready(picture), .. }) = images.entries.remove(&key) {
                slots.extend(picture.slot);
            }
        }
        slots
    });
    let shared = stage::devices(ui);
    if let Some(current) = shared.try_borrow_mut().ok().as_mut().and_then(|devices| devices.current()) {
        slots.into_iter().flatten().for_each(|slot| current.forget(slot));
    }
    trim_soon(ui);
}

// Drops queued and warm decodes and every picture no node holds, as the devices are let go.
pub(crate) fn let_go(_ui: &mut Ui) {
    with(|images| {
        let dropped = images.pool.as_ref().map(|pool| pool.drop_queued(|_| true)).unwrap_or_default();
        for key in dropped {
            if images.entries.get(&key).is_some_and(|entry| matches!(entry.held, Held::Waiting)) {
                images.entries.remove(&key);
            }
        }
        images.parked.clear();
        images.entries.retain(|_, entry| !(entry.users == 0 && matches!(entry.held, Held::Waiting) && entry.idle));
        images.generation = None;
        images.purge(None);
    });
}

// ------------ Resizing ------------
// While the window's edge is dragged, a node that already shows a kin keeps it and asks for nothing; once the drag
// ends, or after 150 ms without a new size, every image node is dressed again and asks for its own size.

const QUIET: Duration = Duration::from_millis(150);

thread_local! {
    static SIZING: Cell<bool> = const { Cell::new(false) };
    static PENDING: Cell<bool> = const { Cell::new(false) };
    static RESTED: Cell<u64> = const { Cell::new(0) };
}

#[derive(Default)]
struct Quiet(Option<Delay>);

// Tells whether the window edge is being dragged, noting that a node held back its own size.
pub(crate) fn deferring() -> bool {
    let sizing = SIZING.with(Cell::get);
    if sizing {
        PENDING.with(|pending| pending.set(true));
    }
    sizing
}

// Ends the drag hold and marks the window, so every image node is dressed again at its own size.
fn rested(ui: &mut Ui) {
    PENDING.with(|pending| pending.set(false));
    SIZING.with(|sizing| sizing.set(false));
    RESTED.with(|rested| rested.set(rested.get().wrapping_add(1)));
    ui.mark();
}

// Starts or ends the edge-drag hold, redressing image nodes at once when it ends with one held back.
pub(crate) fn sizing(ui: &mut Ui, on: bool) {
    SIZING.with(|sizing| sizing.set(on));
    if let Some(delay) = ui.slot::<Quiet>().0.take() {
        ui.cancel(delay);
    }
    if !on && PENDING.with(Cell::get) {
        rested(ui);
    }
}

// Ends the edge-drag hold after 150 ms without a new size, when a node is held back.
pub(crate) fn wait_for_quiet(ui: &mut Ui) {
    if !SIZING.with(Cell::get) || !PENDING.with(Cell::get) {
        return;
    }
    if let Some(delay) = ui.slot::<Quiet>().0.take() {
        ui.cancel(delay);
    }
    let delay = ui.after(QUIET, |ui| {
        ui.slot::<Quiet>().0 = None;
        rested(ui);
    });
    ui.slot::<Quiet>().0 = Some(delay);
}

// ------------ The Upload Step ------------
// Run by the flush before each window paints: finished decodes become surfaces and the cache is kept in budget.
// A debug snapshot can hold decodes back, so its picture shows only what had arrived by its frame.

// Holds finished decodes back or lets them through, for a debug build's snapshot.
#[cfg(debug_assertions)]
pub fn hold_arrivals(held: bool) {
    with(|images| images.held = held);
}

// Returns the number of the current graphics devices, or none when there are none.
fn generation(ui: &mut Ui) -> Option<u32> {
    let shared = stage::devices(ui);
    let mut devices = shared.try_borrow_mut().ok()?;
    let number = devices.current().map(|current| current.number());
    number
}

// Returns a waker that marks the UI thread for a flush when a decode finishes.
fn waker(poster: Poster) -> Box<dyn Fn() + Send + Sync> {
    Box::new(move || poster.post(|ui| ui.mark()))
}

// Notes new devices after a recovery and drops pictures made on the old ones.
fn reopen(ui: &mut Ui) {
    let generation = generation(ui);
    let purged = with(|images| {
        images.generation = generation;
        images.purge(generation)
    });
    if purged == Some(true) {
        trim_soon(ui);
    }
}

// Takes finished decodes into surfaces, keeps the cache in budget and refreshes the scene's image nodes.
pub(crate) fn upload(ui: &mut Ui, scene: &mut Scene) {
    devices::on_recovered(ui, reopen);
    let generation = generation(ui);
    let poster = ui.poster();
    let taken = with(|images| {
        images.nudged = false;
        let pool = images.pool.get_or_insert_with(|| Pool::new(waker(poster)));
        let mut done: Vec<(Done, u8)> = std::mem::take(&mut images.waiting);
        if !images.held {
            done.extend(pool.take().into_iter().map(|done| (done, 0)));
        }
        done.retain(|(done, _)| images.entries.contains_key(&done.key));
        let purged = images.generation != generation && images.purge(generation);
        images.generation = generation;
        if let (Some(_), Some(pool)) = (generation, images.pool.as_mut()) {
            std::mem::take(&mut images.parked).into_iter().for_each(|job| pool.submit(job));
        }
        let busy = images.entries.values().any(|entry| matches!(entry.held, Held::Waiting));
        (done, busy, purged)
    });
    let Some((done, busy, purged)) = taken else {
        return;
    };
    let resting = stage::devices(ui).try_borrow().is_ok_and(|devices| devices.resting());
    if generation.is_none() && !resting && (busy || !done.is_empty()) {
        ui.slot::<Stage>().prepare_devices();
    }
    let uploaded = arrive(ui, generation, done);
    let shared = stage::devices(ui);
    let freed = match with(|images| std::mem::take(&mut images.loosened).then(|| images.evict())).flatten() {
        Some((slots, freed)) => {
            if let Some(current) = shared.try_borrow_mut().ok().as_mut().and_then(|devices| devices.current()) {
                slots.into_iter().for_each(|slot| current.forget(slot));
            }
            freed
        }
        None => false,
    };
    if uploaded || freed || purged {
        trim_soon(ui);
    }
    look_over(scene);
}

// Uploads finished decodes, keeping those without devices for a retry, and tells if any arrived.
fn arrive(ui: &mut Ui, generation: Option<u32>, done: Vec<(Done, u8)>) -> bool {
    let (mut uploaded, mut back) = (false, Vec::new());
    for (done, tries) in done {
        let Some(made) = generation else {
            back.push((done, tries));
            continue;
        };
        let picture = match &done.pixels {
            Some(pixels) => picture(ui, made, pixels).map(Some),
            None => Ok(None),
        };
        let picture = picture.map(|picture| {
            picture.map(|picture| Picture { film: done.reel.as_ref().and_then(|reel| film::film(ui, reel)), ..picture })
        });
        match picture {
            Err(Health::Lost) if tries + 1 < TRIES => back.push((done, tries + 1)),
            Err(_) => {
                with(|images| images.arrived(done.key, done.natural, None));
            }
            Ok(picture) => {
                uploaded |= picture.is_some();
                with(|images| images.arrived(done.key, done.natural, picture));
            }
        }
    }
    with(|images| {
        let first = !back.is_empty() && !images.waited;
        images.waited = !back.is_empty();
        images.waiting.extend(back);
        if first {
            images.nudge();
        }
    });
    uploaded
}

// Makes a drawing surface of a decoded picture, by the Direct3D path when it is large.
fn picture(ui: &mut Ui, made: u32, pixels: &Pixels) -> std::result::Result<Picture, Health> {
    let size = (pixels.w, pixels.h);
    if large(size) {
        let surface = devices::upload_large(ui, pixels.w, pixels.h, &pixels.data).ok_or(Health::Lost)?;
        return Ok(Picture { surface, size, made, slot: None, film: None });
    }
    let slot = with(|images| {
        images.slots += 1;
        devices::picture_key(images.slots)
    })
    .ok_or(Health::Bug)?;
    let shared = stage::devices(ui);
    let Ok(mut devices) = shared.try_borrow_mut() else {
        return Err(Health::Bug);
    };
    let Some(current) = devices.current() else {
        return Err(Health::Lost);
    };
    match drawn(current, slot, pixels) {
        Ok(surface) => Ok(Picture { surface, size, made, slot: Some(slot), film: None }),
        Err(code) => {
            let health = devices.failed(code);
            if health != Health::Lost {
                log::error!("A picture of {} x {} could not be drawn: {code}", pixels.w, pixels.h);
            }
            Err(health)
        }
    }
}

type Drawn = std::result::Result<CompositionDrawingSurface, HRESULT>;

// Draws the pixels into a new drawing surface in the device slot, returning the failure code if any.
fn drawn(current: &mut Generation, slot: u64, pixels: &Pixels) -> Drawn {
    let surface = current.surface(slot, pixels.w as i32, pixels.h as i32)?;
    let interop: ICompositionDrawingSurfaceInterop = surface.cast().map_err(|error| error.code())?;
    let mut offset = POINT::default();
    let context: ID2D1DeviceContext = unsafe { interop.BeginDraw(None, &mut offset) }.map_err(|error| error.code())?;
    let put = put(&context, pixels, offset).map_err(|error| error.code());
    let ended = unsafe { interop.EndDraw() }.map_err(|error| error.code());
    put.and(ended)?;
    Ok(surface)
}

// Copies the pixels as a bitmap into the drawing context at its offset, clearing the area first.
fn put(context: &ID2D1DeviceContext, pixels: &Pixels, offset: POINT) -> Result<()> {
    let properties = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
        colorContext: ManuallyDrop::new(None),
    };
    let (x, y) = (offset.x as f32, offset.y as f32);
    let area = D2D_RECT_F { left: x, top: y, right: x + pixels.w as f32, bottom: y + pixels.h as f32 };
    let size = D2D_SIZE_U { width: pixels.w, height: pixels.h };
    unsafe {
        context.SetDpi(96.0, 96.0);
        context.SetTransform(&Matrix3x2::identity());
        let data = Some(pixels.data.as_ptr() as *const c_void);
        let bitmap = context.CreateBitmap(size, data, pixels.w * 4, &properties)?;
        context.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_ALIASED);
        context.Clear(Some(&D2D1_COLOR_F::default()));
        context.DrawBitmap(&bitmap, Some(&area), 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
        context.PopAxisAlignedClip();
    }
    Ok(())
}

// Drops queued decodes for sizes no node shows any more and no node holds.
fn drop_unwanted(images: &mut Images, gone: &[Key]) {
    let Images { pool: Some(pool), entries, .. } = images else {
        return;
    };
    let unused = |key: &Key| entries.get(key).is_some_and(|entry| entry.users == 0);
    let dropped = pool.drop_queued(|job| !job.idle && gone.contains(&job.key) && unused(&job.key));
    for key in dropped {
        if entries.get(&key).is_some_and(|entry| matches!(entry.held, Held::Waiting)) {
            entries.remove(&key);
        }
    }
}

// Updates each image node's natural size and dressing, raises new image events and drops unwanted decodes.
fn look_over(scene: &mut Scene) {
    let (serial, scale, rested) = (scene.serial, scene.scale, RESTED.with(Cell::get));
    let raised = with(|images| {
        let tick = images.stamp();
        let Images { entries, scenes, batch, .. } = images;
        let seen = scenes.entry(serial).or_default();
        let (mut natural, mut told, mut raised, mut wanted) = (HashMap::new(), HashMap::new(), Vec::new(), Vec::new());
        let redress = seen.rested != rested;
        for (index, slot) in scene.slots.iter_mut().enumerate() {
            let Some(node) = slot.node.as_mut() else {
                continue;
            };
            let Content::Image(look) = &node.content else {
                continue;
            };
            let id = NodeId { index: index as u32, generation: slot.generation };
            let (before, size) = (seen.told.remove(&id), seen.natural.remove(&id));
            let key = Key::of(look, node.size, scale);
            let entry = key.as_ref().and_then(|key| entries.get(key));
            wanted.extend(key);
            if let Some(size) = entry.and_then(|entry| entry.natural).or(size) {
                natural.insert(id, size);
            }
            let outcome = entry.and_then(|entry| match entry.held {
                Held::Ready(_) => Some(true),
                Held::Failed => Some(false),
                Held::Waiting => None,
            });
            if redress || entry.is_some_and(|entry| entry.batch > seen.batch) {
                node.dressed = false;
            }
            let now = outcome.map(|ok| (Origin::of(&look.source), ok));
            match (now, before) {
                (Some(now), before) if before.as_ref() != Some(&now) => {
                    raised.push(Event::Image { node: id, ok: now.1 });
                    told.insert(id, now);
                }
                (_, Some(before)) => {
                    told.insert(id, before);
                }
                _ => {}
            }
        }
        (seen.natural, seen.told, seen.batch, seen.at, seen.rested) = (natural, told, *batch, tick, rested);
        let before = std::mem::replace(&mut seen.wanted, wanted);
        let unwanted = |key: &Key| scenes.values().all(|seen| !seen.wanted.contains(key));
        let gone: Vec<Key> = before.into_iter().filter(unwanted).collect();
        while scenes.len() > SCENES {
            let Some(oldest) = scenes.iter().min_by_key(|(_, seen)| seen.at).map(|(serial, _)| *serial) else {
                break;
            };
            scenes.remove(&oldest);
        }
        if !gone.is_empty() {
            drop_unwanted(images, &gone);
        }
        raised
    });
    for event in raised.unwrap_or_default() {
        scene.raise(event);
    }
}

// ------------ Image Canvas ------------
// What an image node is on the compositor: its clipped frame, the sprite its picture is fitted into, the rounded mask,
// the first fade-in, a decoded kin standing in, and an animated picture's frames swapped onto the same brush.

// ------------ The Sprite ------------
// A clipped frame holds a sprite placed by fit, position, crop and mirror; rounded corners are a drawn mask.
// A decoded kin stands in while a node's own size decodes, and animated frames swap onto the same brush.

struct Sprite {
    frame: ContainerVisual,
    visual: SpriteVisual,
    brush: CompositionSurfaceBrush,
    masked: CompositionMaskBrush,
    mask: CompositionSurfaceBrush,
    mask_key: u64,
    mask_drawn: Option<(u32, Corner)>,
    rounded: bool,
    look: Option<ImageLook>,
    area: (i32, i32),
    shown: Option<Showing>,
    fade: Option<(Clock, Instant)>,
    roll: Option<Roll>,
}

#[derive(Default)]
struct Shown {
    sprites: HashMap<NodeId, Sprite>,
    fading: Vec<NodeId>,
}

// Returns the number of the current graphics devices, or none when there are none.
fn current(c: &Compose) -> Option<u32> {
    let mut devices = c.devices()?;
    let number = devices.current().map(|current| current.number());
    number
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Corner {
    size: (i32, i32),
    frame: Rect,
    bend: f32,
}

// Draws the white rounded mask for a sprite's corners onto a surface in its device slot.
fn cornered(generation: &mut Generation, key: u64, corner: &Corner) -> Drawn {
    let surface = generation.surface(key, corner.size.0, corner.size.1)?;
    let interop: ICompositionDrawingSurfaceInterop = surface.cast().map_err(|error| error.code())?;
    let mut offset = POINT::default();
    let context: ID2D1DeviceContext = unsafe { interop.BeginDraw(None, &mut offset) }.map_err(|error| error.code())?;
    let (x, y) = (offset.x as f32, offset.y as f32);
    let painted = (|| -> Result<()> {
        unsafe {
            context.SetDpi(96.0, 96.0);
            context.SetTransform(&Matrix3x2::identity());
            context.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            let (w, h) = (corner.size.0 as f32, corner.size.1 as f32);
            let area = D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h };
            context.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_ALIASED);
            context.Clear(Some(&D2D1_COLOR_F::default()));
            let white = context.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?;
            let Rect { x: left, y: top, w: wide, h: tall } = corner.frame;
            let rect = D2D_RECT_F { left: x + left, top: y + top, right: x + left + wide, bottom: y + top + tall };
            context
                .FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: corner.bend, radiusY: corner.bend }, &white);
            context.PopAxisAlignedClip();
        }
        Ok(())
    })()
    .map_err(|error| error.code());
    let ended = unsafe { interop.EndDraw() }.map_err(|error| error.code());
    painted.and(ended)?;
    Ok(surface)
}

impl Sprite {
    // Builds a node's clipped frame, sprite, brushes and mask slot, showing nothing yet.
    fn new(compositor: &Compositor) -> Result<Sprite> {
        let frame = compositor.CreateContainerVisual()?;
        frame.SetClip(&compositor.CreateInsetClip()?)?;
        let mask = compositor.CreateSurfaceBrush()?;
        mask.SetStretch(CompositionStretch::Fill)?;
        let visual = compositor.CreateSpriteVisual()?;
        let brush = compositor.CreateSurfaceBrush()?;
        brush.SetStretch(CompositionStretch::Fill)?;
        let masked = compositor.CreateMaskBrush()?;
        masked.SetSource(&brush)?;
        masked.SetMask(&mask)?;
        visual.SetBrush(&brush)?;
        frame.Children()?.InsertAtTop(&visual)?;
        let mask_key = with(|images| {
            images.slots += 1;
            devices::picture_key(images.slots)
        })
        .unwrap_or_default();
        Ok(Sprite {
            frame,
            visual,
            brush,
            masked,
            mask,
            mask_key,
            mask_drawn: None,
            rounded: false,
            look: None,
            area: (0, 0),
            shown: None,
            fade: None,
            roll: None,
        })
    }

    // Shows the node's picture or a decoded kin, asks for its decode, and places it, telling if a fade began.
    fn fit(&mut self, compositor: &Compositor, scale: f32, now: Option<u32>) -> Result<bool> {
        let Some(look) = self.look.clone() else {
            return Ok(false);
        };
        let (wide, tall) = (self.area.0.max(0) as f32, self.area.1.max(0) as f32);
        self.frame.SetSize(Vector2 { X: wide, Y: tall })?;
        let mut faded = false;
        if let Some(key) = Key::of(&look, self.area, scale) {
            let waiting = match with(|images| images.find(&key, now)) {
                Some(Found::Ready { surface, made, natural, film }) => {
                    faded = self.show(compositor, Showing { key: key.clone(), made, natural, film }, &surface)?;
                    false
                }
                Some(Found::Missing | Found::Waiting) => {
                    let kin = self.shown.as_ref().is_some_and(|shown| shown.key.kin(&key));
                    if !(kin && deferring()) {
                        with(|images| images.ask(&key, &look.source));
                    }
                    true
                }
                Some(Found::Failed) | None => false,
            };
            if waiting && self.shown.as_ref().is_none_or(|shown| !shown.key.kin(&key)) {
                if let Some((showing, surface)) = with(|images| images.stand_in(&key, now)).flatten() {
                    faded = self.show(compositor, showing, &surface)?;
                }
            }
        }
        self.place(&look)?;
        Ok(faded)
    }

    // Puts a picture on the brush, moving the cache hold to it, and fades in only the node's first picture.
    fn show(&mut self, compositor: &Compositor, showing: Showing, surface: &CompositionDrawingSurface) -> Result<bool> {
        let fade_ms = self.look.as_ref().map_or(0, |look| look.fade_ms);
        let before = self.shown.as_ref().map(|shown| shown.key.clone());
        if before.as_ref() != Some(&showing.key) {
            let fresh = before.as_ref().is_none_or(|old| old.origin != showing.key.origin);
            with(|images| {
                if let Some(old) = &before {
                    images.release(old);
                }
                images.hold(&showing.key);
                if fresh {
                    images.nudge();
                }
            });
        }
        let same = self.shown.as_ref().is_some_and(|shown| shown.key == showing.key && shown.made == showing.made);
        let rolling = same && matches!((&self.roll, &showing.film), (Some(roll), Some(film)) if roll.plays(film));
        if !rolling {
            self.brush.SetSurface(surface)?;
            self.roll = showing.film.clone().map(|film| Roll::new(film, surface.clone()));
        }
        self.shown = Some(showing);
        if before.is_some() || fade_ms == 0 {
            return Ok(false);
        }
        self.fade_in(compositor, fade_ms)?;
        Ok(true)
    }

    // Places and sizes the sprite for the picture's fit, position and crop, mirrored when asked.
    fn place(&self, look: &ImageLook) -> Result<()> {
        let Some(shown) = &self.shown else {
            return Ok(());
        };
        let spot = decode::spot(shown.natural, self.area, look);
        self.visual.SetOffset(Vector3 { X: spot.x, Y: spot.y, Z: 0.0 })?;
        self.visual.SetSize(Vector2 { X: spot.w, Y: spot.h })?;
        self.visual.SetCenterPoint(Vector3 { X: spot.w / 2.0, Y: spot.h / 2.0, Z: 0.0 })?;
        let across = if spot.flip { -1.0 } else { 1.0 };
        self.visual.SetScale(Vector3 { X: across, Y: 1.0, Z: 1.0 })
    }

    // Returns the mask a sprite's rounded corners need, or none when it has no corner radius.
    fn corner(&self, scale: f32) -> Option<Corner> {
        let (look, shown) = (self.look.as_ref()?, self.shown.as_ref()?);
        let (wide, tall) = (self.area.0.max(0) as f32, self.area.1.max(0) as f32);
        let bend = (look.radius.tl * scale).min(wide / 2.0).min(tall / 2.0).max(0.0);
        if bend <= 0.0 {
            return None;
        }
        let spot = decode::spot(shown.natural, self.area, look);
        let from = if spot.flip { wide - spot.x - spot.w } else { spot.x };
        let size = (spot.w.ceil().max(1.0) as i32, spot.h.ceil().max(1.0) as i32);
        Some(Corner { size, frame: Rect { x: -from, y: -spot.y, w: wide, h: tall }, bend })
    }

    // Starts the sprite's opacity fade-in on the spring clock and notes when it ends.
    fn fade_in(&mut self, compositor: &Compositor, ms: u32) -> Result<()> {
        let values = compositor.CreatePropertySet()?;
        let clock = Clock::start(compositor, Timed { curve: FADE, ms }, Duration::ZERO, Duration::ZERO)?;
        clock.scalar(&values, "Fade", 0.0, 1.0)?;
        let bound = compositor.CreateExpressionAnimationWithExpression(&HSTRING::from("p.Fade"))?;
        bound.SetReferenceParameter(&HSTRING::from("p"), &values)?;
        self.visual.cast::<CompositionObject>()?.StartAnimation(&HSTRING::from("Opacity"), &bound)?;
        self.fade = Some((clock, crate::clock::now() + Duration::from_millis(u64::from(ms))));
        Ok(())
    }

    // Ends the fade once its time is up, telling whether the sprite is now still.
    fn settle(&mut self, now: Instant) -> bool {
        match &self.fade {
            Some((_, ends)) if now < *ends => false,
            _ => {
                self.still();
                true
            }
        }
    }

    // Stops a running fade and sets the sprite fully opaque.
    fn still(&mut self) {
        if self.fade.take().is_none() {
            return;
        }
        if let Ok(object) = self.visual.cast::<CompositionObject>() {
            let _ = object.StopAnimation(&HSTRING::from("Opacity"));
        }
        let _ = self.visual.SetOpacity(1.0);
    }

    // Lets the sprite's picture and roll go and releases its hold in the cache.
    fn forget(&mut self) {
        self.still();
        self.roll = None;
        if let Some(showing) = self.shown.take() {
            with(|images| images.release(&showing.key));
        }
    }
}

impl Shown {
    // Drops finished fades from the list of sprites still fading.
    fn settle(&mut self, now: Instant) {
        let sprites = &mut self.sprites;
        self.fading.retain(|id| sprites.get_mut(id).is_some_and(|sprite| !sprite.settle(now)));
    }
}

impl Drop for Shown {
    // Releases every sprite's picture from the cache when the canvas goes.
    fn drop(&mut self) {
        for sprite in self.sprites.values_mut() {
            sprite.forget();
        }
    }
}

// ------------ Rolling ------------
// The nodes whose picture moves, and one pacer frame for them: a seen node shows the frame its clock is on, any other
// holds the frame it is on, and under reduced motion every one goes back to its first.

// Returns the nodes whose picture moves.
pub(crate) fn reels(c: &mut Compose) -> Vec<NodeId> {
    c.kept::<Shown>().sprites.iter().filter(|(_, sprite)| sprite.roll.is_some()).map(|(id, _)| *id).collect()
}

// Shows a frame surface on the sprite's brush, logging when that fails.
fn put_frame(sprite: &Sprite, surface: &CompositionDrawingSurface) {
    if let Err(error) = sprite.brush.SetSurface(surface) {
        log::debug!("An animated image's frame could not be shown: {error}");
    }
}

// Steps every moving node one pacer frame, uploading streamed frames, and tells whether any still moves.
pub(crate) fn roll_nodes(c: &mut Compose, now: Instant, seen: &[NodeId], calm: bool) -> bool {
    let mut more = false;
    let mut fills = Vec::new();
    for (id, sprite) in c.kept::<Shown>().sprites.iter_mut() {
        let Some(roll) = sprite.roll.as_mut() else {
            continue;
        };
        let (frame, going) = roll.next(now, seen.contains(id), calm);
        more |= going;
        if let Some(due) = roll.due().filter(|_| going) {
            film::due_at(due);
        }
        match frame {
            Some(Frame::Surface(surface)) => put_frame(sprite, &surface),
            Some(Frame::Pixels(pixels)) => fills.push((*id, roll.back(), pixels)),
            None => {}
        }
    }
    for (id, back, pixels) in fills {
        let filled = c.devices().and_then(|mut devices| {
            let current = devices.current()?;
            Some(current.refill(back.as_ref(), pixels.w, pixels.h, &pixels.data))
        });
        let Some(sprite) = c.kept::<Shown>().sprites.get_mut(&id) else {
            continue;
        };
        match filled {
            Some(Ok(surface)) => {
                put_frame(sprite, &surface);
                if let Some(roll) = sprite.roll.as_mut() {
                    roll.filled(surface);
                }
            }
            Some(Err(code)) => {
                log::debug!("An animated image's frame could not be uploaded: {code}")
            }
            None => {}
        }
    }
    more
}

// ------------ The Part ------------
// What the composed canvas calls for an image node: making, dressing, restyling and letting it go.

// Makes an image node's visuals and keeps them, replacing any earlier sprite for the node.
pub(crate) fn make(c: &mut Compose, id: NodeId, content: &Content) -> Option<Visual> {
    if !matches!(content, Content::Image(_)) {
        return None;
    }
    let sprite = match Sprite::new(c.compositor()) {
        Ok(sprite) => sprite,
        Err(error) => {
            log::error!("An image's visuals could not be made: {error}");
            return None;
        }
    };
    let visual = sprite.frame.cast::<Visual>().ok();
    if let Some(mut old) = c.kept::<Shown>().sprites.insert(id, sprite) {
        old.forget();
    }
    visual
}

// Dresses an image node for its look and box: its picture, fade and rounded mask.
pub(crate) fn dress(c: &mut Compose, id: NodeId, content: &Content, rect: Rect) {
    let Content::Image(look) = content else {
        return;
    };
    let (scale, now, compositor) = (c.scale(), current(c), c.compositor().clone());
    let shown = c.kept::<Shown>();
    shown.settle(crate::clock::now());
    let Some(sprite) = shown.sprites.get_mut(&id) else {
        return;
    };
    (sprite.look, sprite.area) = (Some(look.clone()), (rect.w.round() as i32, rect.h.round() as i32));
    match sprite.fit(&compositor, scale, now) {
        Ok(true) => shown.fading.push(id),
        Ok(false) => {}
        Err(error) => log::debug!("An image could not be dressed: {error}"),
    }
    let (wanted, key) = (sprite.corner(scale), sprite.mask_key);
    let stale = match (&wanted, &sprite.mask_drawn) {
        (Some(want), Some((made, drawn))) => now != Some(*made) || drawn != want,
        (Some(_), None) => true,
        (None, _) => false,
    };
    let drawn = match (wanted, stale) {
        (Some(want), true) => c.devices().and_then(|mut devices| {
            let generation = devices.current()?;
            let made = generation.number();
            cornered(generation, key, &want).ok().map(|surface| (made, want, surface))
        }),
        _ => None,
    };
    let Some(sprite) = c.kept::<Shown>().sprites.get_mut(&id) else {
        return;
    };
    if let Some((made, want, surface)) = drawn {
        if sprite.mask.SetSurface(&surface).is_ok() {
            sprite.mask_drawn = Some((made, want));
        }
    }
    let rounded = wanted.is_some() && sprite.mask_drawn.is_some();
    if sprite.rounded != rounded {
        sprite.rounded = rounded;
        let set = if rounded { sprite.visual.SetBrush(&sprite.masked) } else { sprite.visual.SetBrush(&sprite.brush) };
        if let Err(error) = set {
            log::debug!("An image's corners could not be set: {error}");
        }
    }
}

// Asks again for pictures on new devices, or lets every picture go when the devices are gone.
pub(crate) fn restyle(c: &mut Compose, id: NodeId, scale: f32) {
    let now = current(c);
    let shown = c.kept::<Shown>();
    shown.settle(crate::clock::now());
    let Some(sprite) = shown.sprites.get_mut(&id) else {
        return;
    };
    let Some(now) = now else {
        sprite.forget();
        sprite.mask_drawn = None;
        if sprite.rounded {
            sprite.rounded = false;
            let _ = sprite.visual.SetBrush(&sprite.brush);
        }
        let _ = sprite.mask.SetSurface(None::<&ICompositionSurface>);
        let _ = sprite.brush.SetSurface(None::<&ICompositionSurface>);
        return;
    };
    match (&sprite.shown, &sprite.look) {
        (Some(showing), Some(look)) if showing.made != now => {
            with(|images| images.ask(&showing.key, &look.source));
        }
        (None, Some(look)) => {
            let Some(key) = Key::of(look, sprite.area, scale) else {
                return;
            };
            with(|images| {
                if matches!(images.find(&key, Some(now)), Found::Missing) {
                    images.ask(&key, &look.source);
                }
            });
        }
        _ => {}
    }
}

// Animates nothing and returns false, since a video node has no animated properties.
pub(crate) fn animate(_c: &mut Compose, _id: NodeId, _property: Property, _value: f32, _motion: &Motion) -> bool {
    false
}

// Lets an image node's sprite go and forgets its mask on the current devices.
pub(crate) fn discard(c: &mut Compose, id: NodeId) {
    let shown = c.kept::<Shown>();
    let key = shown.sprites.remove(&id).map(|mut sprite| {
        sprite.forget();
        sprite.mask_key
    });
    shown.fading.retain(|kept| *kept != id);
    shown.settle(crate::clock::now());
    if let (Some(key), Some(mut devices)) = (key, c.devices()) {
        if let Some(generation) = devices.current() {
            generation.forget(key);
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::flush::tests::scene;
    use crate::thread::seat;
    use crate::thread::seat::TimerCall;

    use super::*;

    // ------------ Image Tests ------------
    // A key for every source, the budget's evictions, the cache's rules, stand-ins and warming, the upload step's
    // events and natural sizes over the flush's recording canvas, and the coalesced trim.

    fn embedded(name: &'static str) -> ImageLook {
        ImageLook::of(Source::Embedded { key: name, bytes: &[] })
    }

    #[test]
    fn every_source_has_its_own_key_and_filters_are_part_of_it() {
        let file = |path: &str| ImageLook::of(Source::File(PathBuf::from(path)));
        let bytes = |key| ImageLook::of(Source::Bytes { key, bytes: Arc::from(&b"abc"[..]) });
        let frame = |at_ms| ImageLook::of(Source::Frame { path: PathBuf::from("clip.mp4"), at_ms });
        let key = |look: &ImageLook| Key::of(look, (120, 80), 1.5).unwrap();
        assert_eq!(key(&file("a.png")), key(&file("a.png")));
        assert_ne!(key(&file("a.png")), key(&file("b.png")));
        assert_eq!(key(&bytes(7)), key(&ImageLook::of(Source::Bytes { key: 7, bytes: Arc::from(&b"other"[..]) })));
        assert_ne!(key(&bytes(7)), key(&bytes(8)));
        assert_ne!(key(&embedded("a")), key(&embedded("b")));
        assert_ne!(key(&frame(0)), key(&frame(1000)));
        assert_ne!(key(&frame(0)), key(&file("clip.mp4")));
        assert_eq!(key(&frame(250)).origin, Origin::Frame(PathBuf::from("clip.mp4"), 250));
        let plain = embedded("a");
        assert_ne!(key(&plain), Key::of(&plain, (121, 80), 1.5).unwrap());
        assert_ne!(key(&plain), key(&ImageLook { fit: Fit::Contain, ..plain.clone() }));
        assert_eq!(key(&plain), key(&ImageLook { at: (0.0, 1.0), mirror: true, fade_ms: 200, ..plain.clone() }));
        let gray = ImageLook { gray: true, ..plain.clone() };
        assert_eq!(key(&gray), key(&ImageLook { saturate: 3.0, ..gray.clone() }));
        assert_ne!(key(&gray), key(&plain));
        let blurred = ImageLook { blur: 36.0, saturate: 1.5, ..plain.clone() };
        assert_ne!(Key::of(&blurred, (120, 80), 1.0), Key::of(&blurred, (120, 80), 1.5));
        assert_eq!(key(&blurred).want().filters, Filters { gray: false, saturate: 1.5, blur: 54.0, dim: 0.0 });
        let dimmed = ImageLook { dim: 0.45, crop: Some((0.0, 0.0, 1.4)), ..plain.clone() };
        assert_eq!((key(&dimmed).want().filters.dim, key(&dimmed).want().zoom), (0.45, 1.4));
        assert_eq!(key(&ImageLook { blur: -0.0, ..plain.clone() }), key(&plain));
        assert!(Key::of(&plain, (0, 80), 1.0).is_none() && Key::of(&plain, (80, -1), 1.0).is_none());
    }

    fn thumb(bytes: u64, used: u64) -> Spare {
        Spare { bytes, large: false, failed: false, used }
    }

    #[test]
    fn spare_pictures_keep_the_newest_64_mib_of_thumbnails_128_mib_of_stills_and_the_newest_failures() {
        let mib = 1024 * 1024;
        let spares = [thumb(20 * mib, 5), thumb(20 * mib, 9), thumb(20 * mib, 1), thumb(8 * mib, 7), thumb(mib, 0)];
        assert_eq!(evictions(&spares, 1), [2, 4]);
        assert!(evictions(&[thumb(THUMBNAILS, 3)], 1).is_empty());
        assert_eq!(evictions(&[thumb(THUMBNAILS + 1, 3)], 1), [0]);
        assert_eq!(evictions(&[thumb(THUMBNAILS / 2 + 1, 3)], 2), [0], "a card sharing system memory keeps half");
        assert!(evictions(&[thumb(THUMBNAILS / 2, 3)], 2).is_empty());
        let still = |bytes: u64, used| Spare { bytes: bytes * mib, large: true, failed: false, used };
        assert_eq!(evictions(&[still(50, 1), still(50, 4), thumb(40 * mib, 2), still(50, 3)], 1), [0]);
        assert!(evictions(&[still(20, 1), still(20, 2), still(20, 3), still(20, 4)], 1).is_empty());
        assert_eq!(evictions(&[still(200, 1), still(200, 2), still(10, 0)], 1), [2]);
        let failed = |used| Spare { bytes: 0, large: false, failed: true, used };
        let many: Vec<Spare> = (0..FAILURES as u64 + 2).map(failed).collect();
        assert_eq!(evictions(&many, 1), [0, 1]);
        assert!(evictions(&[], 1).is_empty());
        assert!(large((512, 512)) && large((1280, 720)) && !large((511, 512)) && !large((414, 162)));
    }

    #[test]
    fn kin_share_a_source_and_filters_at_any_size_or_fit() {
        let plain = embedded("art");
        let key = |look: &ImageLook, area| Key::of(look, area, 1.0).unwrap();
        assert!(key(&plain, (40, 40)).kin(&key(&ImageLook { fit: Fit::Contain, ..plain.clone() }, (300, 90))));
        assert!(!key(&plain, (40, 40)).kin(&key(&embedded("other"), (40, 40))));
        assert!(!key(&plain, (40, 40)).kin(&key(&ImageLook { gray: true, ..plain.clone() }, (40, 40))));
        let mut images = Images::default();
        images.arrived(key(&plain, (40, 40)), Some((256, 256)), None);
        assert!(images.stand_in(&key(&plain, (80, 80)), None).is_none());
        assert!(!kin_ready(&images.entries, &key(&plain, (80, 80)), None));
        assert!(!ready(&embedded("never decoded"), 1.0));
        assert!(!ready_now(&embedded("never decoded"), 1.0));
    }

    #[test]
    fn the_cache_counts_its_users_and_never_decodes_a_failure_twice() {
        let mut images = Images::default();
        let look = embedded("broken");
        let key = Key::of(&look, (40, 40), 1.0).unwrap();
        assert!(matches!(images.find(&key, Some(1)), Found::Missing));
        images.ask(&key, &look.source);
        assert!(images.entries.is_empty());
        images.pool = Some(Pool::new(Box::new(|| {})));
        images.ask(&key, &look.source);
        assert!(matches!(images.find(&key, Some(1)), Found::Waiting));
        images.arrived(key.clone(), Some((640, 360)), None);
        assert!(matches!(images.find(&key, None), Found::Failed));
        images.ask(&key, &look.source);
        assert!(matches!(images.find(&key, Some(1)), Found::Failed));
        images.hold(&key);
        images.hold(&key);
        images.release(&key);
        assert_eq!(images.entries[&key].users, 1);
        assert!(images.entries[&key].spare().is_none());
        images.release(&key);
        images.release(&key);
        assert_eq!(images.entries[&key].users, 0);
        assert!(images.entries[&key].spare().is_some_and(|spare| spare.failed));
        assert!(!images.purge(Some(2)));
        assert_eq!(images.evict(), (Vec::new(), false));
        assert_eq!(images.entries.len(), 1);
        images.nudge();
        images.nudge();
        assert!(images.nudged);
    }

    #[test]
    fn the_upload_step_raises_each_outcome_once_and_reports_the_natural_size() {
        let (mut scene, _) = scene();
        let look = embedded("icon");
        let icon = scene.add(scene.root(), Content::Image(look.clone()));
        let other = scene.add(scene.root(), Content::Image(embedded("other")));
        for id in [icon, other] {
            let node = crate::scene::found(&mut scene.slots, id).unwrap();
            (node.size, node.dressed) = ((44, 44), true);
        }
        with(|images| images.arrived(Key::of(&look, (44, 44), 1.0).unwrap(), Some((256, 256)), None));
        look_over(&mut scene);
        assert_eq!(scene.raised(), [Event::Image { node: icon, ok: false }]);
        assert_eq!(natural_size(&scene, icon), Some((256, 256)));
        assert_eq!(natural_size(&scene, other), None);
        assert!(!scene.node(icon).unwrap().dressed && scene.node(other).unwrap().dressed);
        crate::scene::found(&mut scene.slots, icon).unwrap().dressed = true;
        look_over(&mut scene);
        assert!(scene.raised().is_empty() && scene.node(icon).unwrap().dressed);
        crate::scene::found(&mut scene.slots, icon).unwrap().size = (88, 88);
        look_over(&mut scene);
        assert!(scene.raised().is_empty());
        assert_eq!(natural_size(&scene, icon), Some((256, 256)));
        scene.remove(icon);
        look_over(&mut scene);
        assert_eq!(natural_size(&scene, icon), None);
    }

    #[test]
    fn a_trim_waits_one_second_after_the_last_call() {
        let calls = seat::take();
        seat::enter(|ui| {
            trim_soon(ui);
            trim_soon(ui);
        });
        let set = calls.borrow().clone();
        let [TimerCall::Set(first, 1000), TimerCall::Kill(killed), TimerCall::Set(second, 1000)] = set[..] else {
            panic!("a second call moves the one trim: {set:?}");
        };
        assert_eq!(killed, first);
        seat::timer_arrives(second);
        assert!(seat::enter(|ui| ui.slot::<Trimming>().0.is_none()));
    }
}
