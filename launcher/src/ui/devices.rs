// ------------ Graphics Devices ------------
// One generation of graphics devices: how it is made, the signals that say it was lost, the rules that hold, retry,
// trim and release it, and what the part files ask of it: a trim now, word of a recovery and a large upload.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Foundation::Size;
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::UI::Composition::{CompositionDrawingSurface, CompositionGraphicsDevice, Compositor};
use windows::Win32::Foundation::{
    CloseHandle, D2DERR_RECREATE_TARGET, E_INVALIDARG, E_NOTIMPL, E_POINTER, E_UNEXPECTED, HANDLE, HMODULE,
    INVALID_HANDLE_VALUE, POINT, SIZE, S_OK,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Device, ID2D1Factory1, D2D1_FACTORY_OPTIONS, D2D1_FACTORY_TYPE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11Device4, ID3D11Texture2D, D3D11_BOX, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIDevice3, DXGI_ERROR_DEVICE_HUNG, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_ERROR_DRIVER_INTERNAL_ERROR,
};
use windows::Win32::System::Threading::{
    CreateEventW, RegisterWaitForSingleObject, UnregisterWaitEx, INFINITE, WT_EXECUTEONLYONCE,
};
use windows::Win32::System::WinRT::Composition::{ICompositionDrawingSurfaceInterop, ICompositorInterop};
use windows::core::{Interface, GUID, HRESULT, PCWSTR};

use crate::stage;
use crate::thread::{find_function, Poster, Ui};

const LOSS_CODES: [HRESULT; 5] = [
    DXGI_ERROR_DEVICE_REMOVED,
    DXGI_ERROR_DEVICE_HUNG,
    DXGI_ERROR_DEVICE_RESET,
    DXGI_ERROR_DRIVER_INTERNAL_ERROR,
    D2DERR_RECREATE_TARGET,
];
const STORM_WINDOW: Duration = Duration::from_secs(60);
const STORM_LOSSES: usize = 3;
const WARP_AFTER: u32 = 3;
const TRIM_AFTER: Duration = Duration::from_secs(1);

type Wake = Box<dyn Fn() + Send + Sync>;

// ------------ Rules ------------
// What a failure code means, how long a storm of losses holds the next generation back, and the waits between
// failed creations.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Health {
    Fine,
    Lost,
    Bug,
}

// Tells whether a failure code is fine, a lost device or a bug in the call.
pub(crate) fn classify(code: HRESULT) -> Health {
    if code.is_ok() {
        Health::Fine
    } else if LOSS_CODES.contains(&code) {
        Health::Lost
    } else {
        Health::Bug
    }
}

// Returns when the next generation may be made after three losses within a minute, or nothing.
pub(crate) fn hold_until(losses: &[Instant], now: Instant) -> Option<Instant> {
    let mut recent: Vec<Instant> = losses.iter().copied().filter(|at| now.duration_since(*at) < STORM_WINDOW).collect();
    if recent.len() < STORM_LOSSES {
        return None;
    }
    recent.sort();
    Some(recent[recent.len() - STORM_LOSSES] + STORM_WINDOW)
}

// Returns how long to wait after this many failed creations, growing to five seconds.
pub(crate) fn retry_after(failures: u32) -> Duration {
    match failures {
        0 | 1 => Duration::from_millis(250),
        2 => Duration::from_secs(1),
        3 => Duration::from_secs(3),
        _ => Duration::from_secs(5),
    }
}

// ------------ Picture Budgets ------------
// On WARP, an integrated card or one with under 2 GiB of its own memory, pictures live in system memory, so the
// thumbnail, still and film budgets are halved there.

const OWN_MEMORY: usize = 2 * 1024 * 1024 * 1024;
static SHARED_MEMORY: AtomicBool = AtomicBool::new(false);

// Returns how many parts the picture budgets are cut into: two while pictures live in system memory, else one.
pub(crate) fn budget_share() -> u64 {
    if SHARED_MEMORY.load(Ordering::Relaxed) {
        2
    } else {
        1
    }
}

// Tells whether a device keeps its pictures in system memory, leaving a card whose memory can't be read as dedicated.
fn shares_memory(warp: bool, dxgi: &IDXGIDevice) -> bool {
    let own = unsafe { dxgi.GetAdapter() }.and_then(|adapter| unsafe { adapter.GetDesc() });
    warp || own.is_ok_and(|desc| desc.DedicatedVideoMemory < OWN_MEMORY)
}

// ------------ Surface Keys ------------
// Each drawer names its surfaces from its own key range, so two drawers never share one surface.
// Scene nodes sit below bit 62, pictures and glass shadows in quarters above it, the last key for handing over.

const KEY_RANGE: u64 = 1 << 62;
const PICTURE_KEYS: u64 = 2 << 62;
const PANE_KEYS: u64 = 3 << 62;
pub(crate) const HANDED_KEY: u64 = u64::MAX;

// Returns the surface key for a scene node's slot, kept below bit 62.
pub(crate) fn node_key(serial: u32, index: u32) -> u64 {
    ((u64::from(serial) << 32) | u64::from(index)) % KEY_RANGE
}

// Returns a surface key in the pictures' range.
pub(crate) fn picture_key(count: u64) -> u64 {
    PICTURE_KEYS | (count % KEY_RANGE)
}

// Returns a surface key in the glass shadows' range, never the handover key.
pub(crate) fn pane_key(count: u64) -> u64 {
    PANE_KEYS | (count % (KEY_RANGE - 1))
}

// ------------ The Generation ------------
// One generation owns its Direct3D, Direct2D and compositor graphics devices, its removal watch and its surfaces.
// Surfaces are kept by the key their drawer gives, and a still upload makes a new one or refills the one given.

struct Gpu {
    d3d: ID3D11Device,
    d2d: ID2D1Device,
    graphics: CompositionGraphicsDevice,
}

struct Watch {
    event: isize,
    wait: isize,
    cookie: u32,
    wake: usize,
}

struct Made {
    gpu: Option<Gpu>,
    watch: Option<Watch>,
}

pub(crate) struct Generation {
    number: u32,
    compositor: Option<Compositor>,
    made: Made,
    surfaces: HashMap<u64, (CompositionDrawingSurface, (i32, i32))>,
}

impl Generation {
    // Returns this generation's number.
    pub(crate) fn number(&self) -> u32 {
        self.number
    }

    // Returns the drawing surface kept for a key, resized to fit, or makes one for it.
    pub(crate) fn surface(&mut self, key: u64, width: i32, height: i32) -> Result<CompositionDrawingSurface, HRESULT> {
        let size = (width.max(1), height.max(1));
        if let Some((surface, kept)) = self.surfaces.get_mut(&key) {
            if *kept != size {
                let interop: ICompositionDrawingSurfaceInterop = surface.cast().map_err(|error| error.code())?;
                unsafe { interop.Resize(SIZE { cx: size.0, cy: size.1 }) }.map_err(|error| error.code())?;
                *kept = size;
            }
            return Ok(surface.clone());
        }
        let Some(gpu) = &self.made.gpu else {
            return Err(E_UNEXPECTED);
        };
        let surface = gpu
            .graphics
            .CreateDrawingSurface(
                Size { Width: size.0 as f32, Height: size.1 as f32 },
                DirectXPixelFormat::B8G8R8A8UIntNormalized,
                DirectXAlphaMode::Premultiplied,
            )
            .map_err(|error| error.code())?;
        self.surfaces.insert(key, (surface.clone(), size));
        Ok(surface)
    }

    // Drops the surface kept for a key.
    pub(crate) fn forget(&mut self, key: u64) {
        self.surfaces.remove(&key);
    }

    // Copies a still's pixels into a new drawing surface.
    fn upload(&self, width: u32, height: u32, bytes: &[u8]) -> Result<CompositionDrawingSurface, HRESULT> {
        self.refill(None, width, height, bytes)
    }

    // Copies BGRA pixels into the given surface when it is the right size, else into a new one.
    pub(crate) fn refill(
        &self,
        into: Option<&CompositionDrawingSurface>,
        width: u32,
        height: u32,
        bytes: &[u8],
    ) -> Result<CompositionDrawingSurface, HRESULT> {
        let pitch = width.checked_mul(4).ok_or(E_INVALIDARG)?;
        let need = (pitch as usize).checked_mul(height as usize).ok_or(E_INVALIDARG)?;
        if width == 0 || height == 0 || bytes.len() < need {
            return Err(E_INVALIDARG);
        }
        let Some(gpu) = &self.made.gpu else {
            return Err(E_UNEXPECTED);
        };
        let size = Size { Width: width as f32, Height: height as f32 };
        let kept = into.filter(|surface| surface.Size().is_ok_and(|own| own == size)).cloned();
        let surface = match kept {
            Some(surface) => surface,
            None => gpu
                .graphics
                .CreateDrawingSurface(size, DirectXPixelFormat::B8G8R8A8UIntNormalized, DirectXAlphaMode::Premultiplied)
                .map_err(|error| error.code())?,
        };
        let interop: ICompositionDrawingSurfaceInterop = surface.cast().map_err(|error| error.code())?;
        let context = unsafe { gpu.d3d.GetImmediateContext() }.map_err(|error| error.code())?;
        let mut offset = POINT::default();
        let texture: ID3D11Texture2D = unsafe { interop.BeginDraw(None, &mut offset) }.map_err(|error| error.code())?;
        let (left, top) = (offset.x.max(0) as u32, offset.y.max(0) as u32);
        let area = D3D11_BOX { left, top, front: 0, right: left + width, bottom: top + height, back: 1 };
        unsafe { context.UpdateSubresource(&texture, 0, Some(&area), bytes.as_ptr() as *const c_void, pitch, 0) };
        unsafe { interop.EndDraw() }.map_err(|error| error.code())?;
        Ok(surface)
    }
}

// ------------ The Windows Calls ------------
// The seam every graphics call goes through, and the real side of it: creation with the kept Direct2D factory, the
// removal watch, the trims, and the three calls that end a watch.

trait Calls {
    // Makes a generation's devices and removal watch, on the hardware or on WARP.
    fn create(&mut self, warp: bool, compositor: Option<&Compositor>, wake: Wake) -> Result<Made, HRESULT>;
    // Returns why the device was removed, or success while it still stands.
    fn removed_reason(&self, made: &Made) -> HRESULT;
    // Trims the devices' caches and pools.
    fn trim(&self, made: &Made) -> Result<(), HRESULT>;
    // Unregisters the device's removal event.
    fn unregister_device(&self, made: &Made, cookie: u32);
    // Ends the removal watch's wait and tells whether it ended.
    fn unregister_wait(&self, watch: &Watch) -> bool;
    // Closes the removal event and tells whether it closed.
    fn close_event(&self, event: isize) -> bool;
}

#[derive(Default)]
struct Direct {
    factory: Option<ID2D1Factory1>,
}

impl Direct {
    // Returns the kept single-threaded Direct2D factory, made from d2d1.dll on first use.
    fn factory(&mut self) -> Result<ID2D1Factory1, HRESULT> {
        if let Some(factory) = &self.factory {
            return Ok(factory.clone());
        }
        type CreateFactory = unsafe extern "system" fn(
            D2D1_FACTORY_TYPE,
            *const GUID,
            *const D2D1_FACTORY_OPTIONS,
            *mut *mut c_void,
        ) -> HRESULT;
        let Some(found) = find_function("d2d1.dll", "D2D1CreateFactory") else {
            return Err(E_NOTIMPL);
        };
        let create = unsafe { std::mem::transmute::<usize, CreateFactory>(found) };
        let options = D2D1_FACTORY_OPTIONS::default();
        let mut raw = std::ptr::null_mut();
        let result = unsafe { create(D2D1_FACTORY_TYPE_SINGLE_THREADED, &ID2D1Factory1::IID, &options, &mut raw) };
        if result.is_err() {
            return Err(result);
        }
        if raw.is_null() {
            return Err(E_POINTER);
        }
        let factory = unsafe { ID2D1Factory1::from_raw(raw) };
        self.factory = Some(factory.clone());
        Ok(factory)
    }
}

// Makes a Direct3D 11 device with BGRA support, on the hardware or on WARP.
fn device(warp: bool) -> Result<ID3D11Device, HRESULT> {
    let driver = if warp { D3D_DRIVER_TYPE_WARP } else { D3D_DRIVER_TYPE_HARDWARE };
    let mut made = None;
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut made),
            None,
            None,
        )
    }
    .map_err(|error| error.code())?;
    made.ok_or(E_POINTER)
}

// Registers a device removal event and a wait that calls wake, or nothing when any step fails.
fn watch(d3d: &ID3D11Device, wake: Wake) -> Option<Watch> {
    let device = d3d.cast::<ID3D11Device4>().ok()?;
    let event = match unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
        Ok(event) => event,
        Err(error) => {
            log::warn!("The graphics devices' removal event could not be made: {error}");
            return None;
        }
    };
    let cookie = match unsafe { device.RegisterDeviceRemovedEvent(event) } {
        Ok(cookie) => cookie,
        Err(error) => {
            log::warn!("The graphics devices' removal event could not be registered: {error}");
            let _ = unsafe { CloseHandle(event) };
            return None;
        }
    };
    let context = Box::into_raw(Box::new(wake));
    let mut wait = HANDLE::default();
    let registered = unsafe {
        RegisterWaitForSingleObject(
            &mut wait,
            event,
            Some(removal_arrived),
            Some(context as *const c_void),
            INFINITE,
            WT_EXECUTEONLYONCE,
        )
    };
    if let Err(error) = registered {
        log::warn!("The graphics devices' removal event could not be watched: {error}");
        unsafe { device.UnregisterDeviceRemoved(cookie) };
        let _ = unsafe { CloseHandle(event) };
        drop(unsafe { Box::from_raw(context) });
        return None;
    }
    Some(Watch { event: event.0 as isize, wait: wait.0 as isize, cookie, wake: context as usize })
}

// Runs the wake when Windows signals that the device was removed.
unsafe extern "system" fn removal_arrived(context: *mut c_void, _timed_out: bool) {
    if let Some(wake) = unsafe { (context as *const Wake).as_ref() } {
        wake();
    }
}

impl Calls for Direct {
    // Makes the Direct3D, Direct2D and compositor graphics devices, then their removal watch.
    fn create(&mut self, warp: bool, compositor: Option<&Compositor>, wake: Wake) -> Result<Made, HRESULT> {
        let Some(compositor) = compositor else {
            return Err(E_UNEXPECTED);
        };
        let factory = self.factory()?;
        let d3d = device(warp)?;
        let dxgi: IDXGIDevice = d3d.cast().map_err(|error| error.code())?;
        SHARED_MEMORY.store(shares_memory(warp, &dxgi), Ordering::Relaxed);
        let d2d =unsafe { factory.CreateDevice(&dxgi) }.map_err(|error| error.code())?;
        let interop: ICompositorInterop = compositor.cast().map_err(|error| error.code())?;
        let graphics = unsafe { interop.CreateGraphicsDevice(&d2d) }.map_err(|error| error.code())?;
        let watch = watch(&d3d, wake);
        Ok(Made { gpu: Some(Gpu { d3d, d2d, graphics }), watch })
    }

    // Asks Direct3D why the device was removed, giving success while it stands or when there is none.
    fn removed_reason(&self, made: &Made) -> HRESULT {
        match &made.gpu {
            Some(gpu) => match unsafe { gpu.d3d.GetDeviceRemovedReason() } {
                Ok(()) => S_OK,
                Err(error) => error.code(),
            },
            None => S_OK,
        }
    }

    // Trims the compositor's pool, flushes Direct3D, clears Direct2D's caches, then trims DXGI.
    fn trim(&self, made: &Made) -> Result<(), HRESULT> {
        let Some(gpu) = &made.gpu else {
            return Ok(());
        };
        let graphics = gpu.graphics.Trim().map_err(|error| error.code());
        if let Ok(context) = unsafe { gpu.d3d.GetImmediateContext() } {
            unsafe {
                context.ClearState();
                context.Flush();
            }
        }
        unsafe { gpu.d2d.ClearResources(0) };
        let dxgi = gpu.d3d.cast::<IDXGIDevice3>().map(|dxgi| unsafe { dxgi.Trim() }).map_err(|error| error.code());
        graphics.and(dxgi)
    }

    // Unregisters the device's removal event, when the device supports it.
    fn unregister_device(&self, made: &Made, cookie: u32) {
        if let Some(device) = made.gpu.as_ref().and_then(|gpu| gpu.d3d.cast::<ID3D11Device4>().ok()) {
            unsafe { device.UnregisterDeviceRemoved(cookie) };
        }
    }

    // Ends the removal wait, waiting out a running callback, then frees its wake.
    fn unregister_wait(&self, watch: &Watch) -> bool {
        if unsafe { UnregisterWaitEx(HANDLE(watch.wait as _), Some(INVALID_HANDLE_VALUE)) }.is_err() {
            return false;
        }
        if watch.wake != 0 {
            drop(unsafe { Box::from_raw(watch.wake as *mut Wake) });
        }
        true
    }

    // Closes the removal event handle and tells whether that worked.
    fn close_event(&self, event: isize) -> bool {
        unsafe { CloseHandle(HANDLE(event as _)) }.is_ok()
    }
}

// ------------ The Devices ------------
// One generation at a time, made when pixels are needed and the rules allow it.
// It is dropped on a loss, a new compositor or a rest, kept while minimised or hidden, and trimmed after drawing.

#[derive(Clone)]
pub(crate) struct Notice {
    pub poster: Poster,
    pub removed: fn(&mut Ui, u32),
}

pub struct Devices {
    calls: Box<dyn Calls>,
    current: Option<Generation>,
    numbered: u32,
    need: bool,
    lost: Option<String>,
    reason: String,
    losses: Vec<Instant>,
    failures: u32,
    retry_at: Option<Instant>,
    held_until: Option<Instant>,
    quiet_since: Option<Instant>,
    hold: Option<Duration>,
    trim_at: Option<Instant>,
    lost_one: bool,
    recovered: bool,
    resting: bool,
    released: bool,
    hooks: Vec<fn(&mut Ui)>,
    let_go: Vec<fn(&mut Ui)>,
}

impl Default for Devices {
    // Makes the devices with the real Windows calls and no generation yet.
    fn default() -> Self {
        Self::with(Box::new(Direct::default()))
    }
}

impl Devices {
    // Makes the devices around a given set of calls, with no generation yet.
    fn with(calls: Box<dyn Calls>) -> Self {
        Self {
            calls,
            current: None,
            numbered: 0,
            need: false,
            lost: None,
            reason: "first use".to_string(),
            losses: Vec::new(),
            failures: 0,
            retry_at: None,
            held_until: None,
            quiet_since: None,
            hold: None,
            trim_at: None,
            lost_one: false,
            recovered: false,
            resting: false,
            released: false,
            hooks: Vec::new(),
            let_go: Vec::new(),
        }
    }

    // Returns the standing generation, if there is one.
    pub(crate) fn current(&mut self) -> Option<&mut Generation> {
        self.current.as_mut()
    }

    // Sets how long the devices stay while no window needs them, instead of staying until a rest.
    pub(crate) fn set_hold(&mut self, quiet: Duration) {
        self.hold = Some(quiet);
    }

    // Marks the current generation lost when its number is the one Windows removed.
    pub(crate) fn removed(&mut self, number: u32) {
        if self.current.as_ref().is_some_and(|generation| generation.number == number) {
            self.lost.get_or_insert_with(|| "Windows removed the device".to_string());
        }
    }

    // Classifies a failure and marks the current generation lost when the code says so.
    pub(crate) fn failed(&mut self, code: HRESULT) -> Health {
        let health = classify(code);
        if health == Health::Lost && self.current.is_some() {
            self.lost.get_or_insert_with(|| format!("a draw failed with {code}"));
        }
        health
    }

    // Schedules a trim one second after the latest drawing.
    pub(crate) fn drew(&mut self, now: Instant) {
        if self.current.is_some() {
            self.trim_at = Some(now + TRIM_AFTER);
        }
    }

    // Drops the current generation now, so a new one is made when needed again.
    pub(crate) fn release(&mut self) {
        if self.current.is_some() {
            self.drop_current();
            self.reason = "needed again".to_string();
        }
    }

    // Runs this turn's rules: losses, a new compositor, the quiet release, the trim and making new devices.
    pub(crate) fn update(&mut self, need: bool, now: Instant, compositor: Option<&Compositor>, notice: &Notice) {
        self.need = need;
        self.losses.retain(|at| now.duration_since(*at) < STORM_WINDOW);
        if need {
            if let Some(generation) = &self.current {
                let reason = self.calls.removed_reason(&generation.made);
                if classify(reason) == Health::Lost {
                    self.lost.get_or_insert_with(|| format!("the device reports {reason}"));
                }
            }
        }
        if let Some(reason) = self.lost.take() {
            if self.current.is_some() {
                self.losses.push(now);
                self.drop_current();
                self.reason = reason;
                self.lost_one = true;
            }
        }
        if self.current.as_ref().is_some_and(|generation| generation.compositor.as_ref() != compositor) {
            self.drop_current();
            self.reason = "a new compositor".to_string();
        }
        if need {
            self.quiet_since = None;
        } else {
            let since = *self.quiet_since.get_or_insert(now);
            let held = self.hold.is_some_and(|hold| now >= since + hold);
            if self.current.is_some() && (self.resting || held) {
                self.drop_current();
                (self.reason, self.released) = ("needed again".to_string(), true);
            }
        }
        if self.trim_at.is_some_and(|at| now >= at) {
            self.trim_now();
        }
        if need && self.current.is_none() {
            self.make(now, compositor, notice);
        }
    }

    // Returns the next moment the rules need a turn, or nothing when none is due.
    pub(crate) fn wake_at(&self) -> Option<Instant> {
        let release = match (&self.current, self.quiet_since) {
            (Some(_), Some(since)) if !self.need && self.resting => Some(since),
            (Some(_), Some(since)) if !self.need => self.hold.map(|hold| since + hold),
            _ => None,
        };
        let waiting = if self.need && self.current.is_none() { [self.retry_at, self.held_until] } else { [None, None] };
        waiting.into_iter().chain([release, self.trim_at]).flatten().min()
    }

    // Makes a new generation unless a loss storm or retry wait holds it back, using WARP after three failures.
    fn make(&mut self, now: Instant, compositor: Option<&Compositor>, notice: &Notice) {
        if let Some(until) = hold_until(&self.losses, now) {
            if self.held_until != Some(until) {
                log::warn!(
                    "Graphics devices were lost three times within a minute; the next ones wait for that minute"
                );
            }
            self.held_until = Some(until);
            return;
        }
        self.held_until = None;
        if self.retry_at.is_some_and(|at| now < at) {
            return;
        }
        let number = self.numbered.wrapping_add(1).max(1);
        let warp = self.failures >= WARP_AFTER;
        let (poster, removed) = (notice.poster.clone(), notice.removed);
        let wake: Wake = Box::new(move || poster.post(move |ui| removed(ui, number)));
        let started = Instant::now();
        match self.calls.create(warp, compositor, wake) {
            Ok(made) => {
                let ms = started.elapsed().as_millis();
                let on = if warp { "WARP" } else { "the hardware" };
                log::info!("Graphics devices {number} made in {ms} ms on {on} ({})", self.reason);
                self.numbered = number;
                self.failures = 0;
                self.recovered |= std::mem::take(&mut self.lost_one);
                self.retry_at = None;
                self.current =
                    Some(Generation { number, compositor: compositor.cloned(), made, surfaces: HashMap::new() });
            }
            Err(code) => {
                self.failures = self.failures.saturating_add(1);
                let wait = retry_after(self.failures);
                self.retry_at = Some(now + wait);
                if self.failures == 1 {
                    log::error!("Graphics devices could not be made ({code}); trying again in {} ms", wait.as_millis());
                } else {
                    log::debug!("Graphics devices could not be made again ({code}), attempt {}", self.failures);
                }
            }
        }
    }

    // Trims the current generation now and clears any scheduled trim.
    pub(crate) fn trim_now(&mut self) {
        self.trim_at = None;
        if let Some(generation) = &self.current {
            if let Err(code) = self.calls.trim(&generation.made) {
                log::warn!("Graphics devices {} could not be trimmed: {code}", generation.number);
            }
        }
    }

    // Returns the recovery hooks once after new devices stand following a loss, else none.
    pub(crate) fn recovered(&mut self) -> Vec<fn(&mut Ui)> {
        match std::mem::take(&mut self.recovered) {
            true => self.hooks.clone(),
            false => Vec::new(),
        }
    }

    // Returns the release hooks once after the devices were let go, else nothing.
    pub(crate) fn let_go(&mut self) -> Option<Vec<fn(&mut Ui)>> {
        std::mem::take(&mut self.released).then(|| self.let_go.clone())
    }

    // Lets the devices go as soon as no shown window needs them.
    pub(crate) fn rest(&mut self) {
        self.resting = true;
    }

    // Ends a rest, so the devices stay again while no window needs them.
    pub(crate) fn seen(&mut self) {
        self.resting = false;
    }

    // Tells whether the devices rest until a shown window needs them.
    pub(crate) fn resting(&self) -> bool {
        self.resting
    }

    // Drops the current generation with its surfaces and ends its removal watch.
    fn drop_current(&mut self) {
        let Some(mut generation) = self.current.take() else {
            return;
        };
        self.trim_at = None;
        generation.surfaces.clear();
        if let Some(watch) = &generation.made.watch {
            self.calls.unregister_device(&generation.made, watch.cookie);
            if !self.calls.unregister_wait(watch) {
                log::warn!("The removal watch of graphics devices {} could not be ended", generation.number);
            }
            if !self.calls.close_event(watch.event) {
                log::warn!("The removal event of graphics devices {} could not be closed", generation.number);
            }
        }
    }
}

// ------------ What The Part Files Ask ------------
// What the rest of the launcher asks of the devices: a trim now, a rest, the wish for them, and large uploads.
// Hooks registered here run once the devices are let go, or once new ones stand after a loss.

// Trims the devices now, unless they are busy.
pub fn trim(ui: &mut Ui) {
    if let Ok(mut devices) = stage::devices(ui).try_borrow_mut() {
        devices.trim_now();
    }
}

// Lets the devices go as soon as no shown window needs them, and marks the turn.
pub fn rest(ui: &mut Ui) {
    if let Ok(mut devices) = stage::devices(ui).try_borrow_mut() {
        devices.rest();
    }
    ui.mark();
}

// Ends a rest and gets the devices ready before a window shows again.
pub fn wanted(ui: &mut Ui) {
    if let Ok(mut devices) = stage::devices(ui).try_borrow_mut() {
        devices.seen();
    }
    stage::Stage::of(ui).prepare_devices();
}

// Adds a hook to run once the devices are let go, ignoring one already added.
pub fn on_released(ui: &mut Ui, hook: fn(&mut Ui)) {
    if let Ok(mut devices) = stage::devices(ui).try_borrow_mut() {
        if !devices.let_go.iter().any(|kept| *kept as usize == hook as usize) {
            devices.let_go.push(hook);
        }
    }
}

// Adds a hook to run once new devices stand after a loss, ignoring one already added.
pub fn on_recovered(ui: &mut Ui, hook: fn(&mut Ui)) {
    if let Ok(mut devices) = stage::devices(ui).try_borrow_mut() {
        if !devices.hooks.iter().any(|kept| *kept as usize == hook as usize) {
            devices.hooks.push(hook);
        }
    }
}

// Copies a large still into a new surface on the current devices, or nothing without them.
pub fn upload_large(ui: &mut Ui, width: u32, height: u32, bytes: &[u8]) -> Option<CompositionDrawingSurface> {
    let shared = stage::devices(ui);
    let mut devices = shared.try_borrow_mut().ok()?;
    let uploaded = devices.current()?.upload(width, height, bytes);
    match uploaded {
        Ok(surface) => Some(surface),
        Err(code) => {
            if devices.failed(code) != Health::Lost {
                log::error!("A still of {width} x {height} could not be uploaded: {code}");
            }
            None
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_OUTOFMEMORY};
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_INVALID_CALL;

    use crate::thread::seat;

    use super::*;

    // ------------ Graphics Devices Tests ------------
    // The surface key ranges, the rules and the devices' life through a fake seam that fails what a test asks and
    // writes down every call, so nothing here needs a graphics card.

    #[derive(Default)]
    struct Book {
        attempts: Vec<bool>,
        fail_create: VecDeque<HRESULT>,
        next_check: Option<HRESULT>,
        broken: bool,
        calls: Vec<String>,
        wakes: Vec<Wake>,
        serial: isize,
    }

    struct Fake(Rc<RefCell<Book>>);

    impl Calls for Fake {
        fn create(&mut self, warp: bool, _: Option<&Compositor>, wake: Wake) -> Result<Made, HRESULT> {
            let mut book = self.0.borrow_mut();
            book.attempts.push(warp);
            if let Some(code) = book.fail_create.pop_front() {
                return Err(code);
            }
            book.serial += 1;
            book.wakes.push(wake);
            let serial = book.serial;
            Ok(Made { gpu: None, watch: Some(Watch { event: serial, wait: serial, cookie: serial as u32, wake: 0 }) })
        }

        fn removed_reason(&self, _: &Made) -> HRESULT {
            self.0.borrow_mut().next_check.take().unwrap_or(S_OK)
        }

        fn trim(&self, _: &Made) -> Result<(), HRESULT> {
            let mut book = self.0.borrow_mut();
            book.calls.push("trim".to_string());
            if book.broken {
                Err(E_FAIL)
            } else {
                Ok(())
            }
        }

        fn unregister_device(&self, _: &Made, cookie: u32) {
            self.0.borrow_mut().calls.push(format!("unregister device {cookie}"));
        }

        fn unregister_wait(&self, watch: &Watch) -> bool {
            let mut book = self.0.borrow_mut();
            book.calls.push(format!("unregister wait {}", watch.wait));
            !book.broken
        }

        fn close_event(&self, event: isize) -> bool {
            let mut book = self.0.borrow_mut();
            book.calls.push(format!("close event {event}"));
            !book.broken
        }
    }

    #[derive(Default)]
    struct Heard(Vec<u32>);

    fn heard(ui: &mut Ui, number: u32) {
        ui.slot::<Heard>().0.push(number);
    }

    fn fake() -> (Devices, Rc<RefCell<Book>>, Notice) {
        let book = Rc::new(RefCell::new(Book::default()));
        seat::take();
        let notice = Notice { poster: seat::enter(|ui| ui.poster()), removed: heard };
        (Devices::with(Box::new(Fake(book.clone()))), book, notice)
    }

    fn number(devices: &mut Devices) -> Option<u32> {
        devices.current().map(|generation| generation.number())
    }

    fn ms(at: Instant, ms: u64) -> Instant {
        at + Duration::from_millis(ms)
    }

    struct Lines;

    thread_local! {
        static LOGGED: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    impl log::Log for Lines {
        fn enabled(&self, _: &log::Metadata) -> bool {
            true
        }

        fn log(&self, record: &log::Record) {
            LOGGED.with(|logged| logged.borrow_mut().push(record.args().to_string()));
        }

        fn flush(&self) {}
    }

    static LINES: Lines = Lines;

    fn listen() {
        let _ = log::set_logger(&LINES);
        log::set_max_level(log::LevelFilter::Trace);
        LOGGED.with(|logged| logged.borrow_mut().clear());
    }

    fn logged() -> Vec<String> {
        LOGGED.with(|logged| logged.borrow().clone())
    }

    #[test]
    fn pictures_glass_shadows_nodes_and_handed_surfaces_never_share_a_key() {
        use std::collections::HashSet;
        let mut seen = HashSet::new();
        for count in 0..64u64 {
            assert!(seen.insert(picture_key(count)), "picture {count}");
            assert!(seen.insert(pane_key(count)), "pane {count}");
        }
        for (serial, index) in [(0, 0), (1, 1), (7, 9), (u32::MAX, u32::MAX), (1 << 30, 3)] {
            assert!(seen.insert(node_key(serial, index)), "node {serial} {index}");
        }
        assert!(!seen.contains(&HANDED_KEY));
        assert_ne!(pane_key(KEY_RANGE - 2), HANDED_KEY);
        assert_ne!(pane_key(KEY_RANGE - 1), HANDED_KEY);
        assert!(node_key(u32::MAX, u32::MAX) < PICTURE_KEYS);
        assert_eq!(node_key(7, 9), (7 << 32) | 9);
    }

    #[test]
    fn the_five_loss_codes_mean_lost_and_others_mean_a_bug() {
        for code in LOSS_CODES {
            assert_eq!(classify(code), Health::Lost, "{code}");
        }
        assert_eq!(classify(S_OK), Health::Fine);
        for code in [E_FAIL, E_INVALIDARG, E_OUTOFMEMORY, E_NOTIMPL, DXGI_ERROR_INVALID_CALL] {
            assert_eq!(classify(code), Health::Bug, "{code}");
        }
    }

    #[test]
    fn many_failed_draws_in_one_turn_rebuild_the_devices_once() {
        let (mut devices, book, notice) = fake();
        let start = Instant::now();
        devices.update(true, start, None, &notice);
        assert_eq!(number(&mut devices), Some(1));
        for _ in 0..5 {
            assert_eq!(devices.failed(DXGI_ERROR_DEVICE_REMOVED), Health::Lost);
        }
        assert_eq!(devices.failed(E_INVALIDARG), Health::Bug);
        devices.update(true, ms(start, 16), None, &notice);
        assert_eq!(number(&mut devices), Some(2));
        devices.update(true, ms(start, 32), None, &notice);
        assert_eq!(number(&mut devices), Some(2));
        assert_eq!(book.borrow().attempts.len(), 2);
        book.borrow_mut().next_check = Some(DXGI_ERROR_DEVICE_HUNG);
        devices.update(true, ms(start, 48), None, &notice);
        assert_eq!(number(&mut devices), Some(3));
        assert_eq!(book.borrow().attempts.len(), 3);
    }

    #[test]
    fn three_losses_in_a_minute_hold_the_rebuild_until_the_minute_passes() {
        let (mut devices, book, notice) = fake();
        let start = Instant::now();
        devices.update(true, start, None, &notice);
        for (at, expected) in [(1_000, Some(2)), (10_000, Some(3)), (20_000, None)] {
            devices.failed(DXGI_ERROR_DEVICE_RESET);
            devices.update(true, ms(start, at), None, &notice);
            assert_eq!(number(&mut devices), expected);
        }
        assert_eq!(devices.wake_at(), Some(ms(start, 61_000)));
        devices.update(true, ms(start, 60_999), None, &notice);
        assert_eq!(number(&mut devices), None);
        devices.update(true, ms(start, 61_000), None, &notice);
        assert_eq!(number(&mut devices), Some(4));
        assert_eq!(book.borrow().attempts.len(), 4);
        let losses = [start, ms(start, 5_000), ms(start, 30_000), ms(start, 50_000)];
        assert_eq!(hold_until(&losses[..2], ms(start, 50_000)), None);
        assert_eq!(hold_until(&losses, ms(start, 55_000)), Some(ms(start, 65_000)));
        assert_eq!(hold_until(&losses, ms(start, 65_000)), None);
    }

    #[test]
    fn a_failed_creation_retries_after_250_ms_1_s_3_s_then_5_s() {
        assert_eq!(
            (1..=6).map(retry_after).collect::<Vec<_>>(),
            [250, 1_000, 3_000, 5_000, 5_000, 5_000].map(Duration::from_millis)
        );
        let (mut devices, book, notice) = fake();
        book.borrow_mut().fail_create = VecDeque::from([E_FAIL; 5]);
        let start = Instant::now();
        let mut at = 0;
        for wait in [250, 1_000, 3_000, 5_000, 5_000] {
            devices.update(true, ms(start, at), None, &notice);
            assert_eq!(devices.wake_at(), Some(ms(start, at + wait)));
            devices.update(true, ms(start, at + wait - 1), None, &notice);
            at += wait;
        }
        devices.update(true, ms(start, at), None, &notice);
        assert_eq!(number(&mut devices), Some(1));
        assert_eq!(book.borrow().attempts, vec![false, false, false, true, true, true]);
        assert_eq!(devices.wake_at(), None);
    }

    #[test]
    fn devices_are_released_after_the_quiet_period() {
        let (mut devices, book, notice) = fake();
        let start = Instant::now();
        devices.set_hold(Duration::from_secs(30));
        devices.update(true, start, None, &notice);
        devices.drew(start);
        assert_eq!(devices.wake_at(), Some(ms(start, 1_000)));
        devices.update(true, ms(start, 1_000), None, &notice);
        assert_eq!(book.borrow().calls, vec!["trim"]);
        devices.update(false, ms(start, 2_000), None, &notice);
        assert_eq!(devices.wake_at(), Some(ms(start, 32_000)));
        devices.update(false, ms(start, 31_999), None, &notice);
        assert_eq!(number(&mut devices), Some(1));
        devices.update(false, ms(start, 32_000), None, &notice);
        assert_eq!(number(&mut devices), None);
        assert_eq!(book.borrow().calls.len(), 4);
        assert_eq!(devices.wake_at(), None);
        devices.update(true, ms(start, 40_000), None, &notice);
        assert_eq!(number(&mut devices), Some(2));
    }

    #[test]
    fn devices_stay_while_the_window_is_away_and_go_only_on_a_rest() {
        let (mut devices, _, notice) = fake();
        let start = Instant::now();
        devices.update(true, start, None, &notice);
        devices.update(false, ms(start, 1_000), None, &notice);
        devices.update(false, ms(start, 3_600_000), None, &notice);
        assert_eq!(number(&mut devices), Some(1));
        assert_eq!(devices.wake_at(), None);
        devices.rest();
        devices.update(false, ms(start, 3_600_001), None, &notice);
        assert_eq!(number(&mut devices), None);
    }

    #[test]
    fn nothing_is_rebuilt_while_nothing_needs_pixels() {
        let (mut devices, book, notice) = fake();
        let start = Instant::now();
        devices.update(true, start, None, &notice);
        devices.failed(DXGI_ERROR_DEVICE_REMOVED);
        devices.update(false, ms(start, 100), None, &notice);
        assert_eq!(number(&mut devices), None);
        devices.update(false, ms(start, 60_000), None, &notice);
        assert_eq!(book.borrow().attempts.len(), 1);
        assert_eq!(devices.wake_at(), None);
        devices.update(true, ms(start, 61_000), None, &notice);
        assert_eq!(number(&mut devices), Some(2));
    }

    #[test]
    fn a_removal_notice_from_an_old_generation_is_ignored() {
        let (mut devices, book, notice) = fake();
        let start = Instant::now();
        devices.update(true, start, None, &notice);
        devices.failed(D2DERR_RECREATE_TARGET);
        devices.update(true, ms(start, 10), None, &notice);
        assert_eq!(number(&mut devices), Some(2));
        (book.borrow().wakes[0])();
        seat::enter(|_| {});
        let first = seat::enter(|ui| std::mem::take(&mut ui.slot::<Heard>().0));
        assert_eq!(first, vec![1]);
        for number in first {
            devices.removed(number);
        }
        devices.update(true, ms(start, 20), None, &notice);
        assert_eq!(number(&mut devices), Some(2));
        (book.borrow().wakes[1])();
        seat::enter(|_| {});
        let second = seat::enter(|ui| std::mem::take(&mut ui.slot::<Heard>().0));
        assert_eq!(second, vec![2]);
        for number in second {
            devices.removed(number);
        }
        devices.update(true, ms(start, 30), None, &notice);
        assert_eq!(number(&mut devices), Some(3));
    }

    #[test]
    fn the_recovery_hooks_hear_once_of_new_devices_after_a_loss_and_never_of_a_plain_release() {
        let (mut devices, _, notice) = fake();
        devices.hooks.push(heard_none);
        let start = Instant::now();
        devices.update(true, start, None, &notice);
        assert!(devices.recovered().is_empty());
        devices.release();
        devices.update(true, ms(start, 10), None, &notice);
        assert!(devices.recovered().is_empty());
        devices.failed(DXGI_ERROR_DEVICE_REMOVED);
        devices.update(true, ms(start, 20), None, &notice);
        assert_eq!(devices.recovered().len(), 1);
        assert!(devices.recovered().is_empty());
        devices.trim_now();
    }

    fn heard_none(_: &mut Ui) {}

    #[test]
    fn a_dropped_generation_unregisters_from_the_device_then_the_wait_then_closes_the_event() {
        let (mut devices, book, notice) = fake();
        devices.update(true, Instant::now(), None, &notice);
        devices.release();
        assert_eq!(number(&mut devices), None);
        assert_eq!(book.borrow().calls, vec!["unregister device 1", "unregister wait 1", "close event 1"]);
    }

    #[test]
    fn a_failing_windows_call_is_logged_not_unwrapped() {
        listen();
        let (mut devices, book, notice) = fake();
        {
            let mut book = book.borrow_mut();
            book.broken = true;
            book.fail_create = VecDeque::from([E_OUTOFMEMORY]);
        }
        let start = Instant::now();
        devices.update(true, start, None, &notice);
        assert_eq!(number(&mut devices), None);
        devices.update(true, ms(start, 250), None, &notice);
        assert_eq!(number(&mut devices), Some(1));
        assert_eq!(devices.failed(E_INVALIDARG), Health::Bug);
        devices.drew(ms(start, 250));
        devices.update(true, ms(start, 1_250), None, &notice);
        assert_eq!(number(&mut devices), Some(1));
        devices.release();
        assert_eq!(number(&mut devices), None);
        let lines = logged();
        for expected in ["could not be made", "could not be trimmed", "could not be ended", "could not be closed"] {
            assert!(lines.iter().any(|line| line.contains(expected)), "{expected} in {lines:?}");
        }
        devices.update(true, ms(start, 2_000), None, &notice);
        assert_eq!(number(&mut devices), Some(2));
    }
}
