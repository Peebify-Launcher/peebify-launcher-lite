// ------------ Video Reader ------------
// The reader route: Media Foundation's source reader decoding on the graphics card, the video processor and a swap
// chain of its own on its own clock, and the video device, waits and scheduling class it shares with the player.

use std::collections::HashMap;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use windows::core::{w, Error, Interface, GUID, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE, HMODULE, PRESENTATION_ERROR_LOST, RECT, WAIT_OBJECT_0,
};
use windows::Win32::Graphics::CompositionSwapchain::{
    IPresentationBuffer, IPresentationFactory, IPresentationManager, IPresentationSurface,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext1, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView,
    ID3D11VideoProcessorOutputView, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE,
    D3D11_SDK_VERSION, D3D11_TEX2D_VPIV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
};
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
    MFSTARTUP_LITE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE,
    MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_YUV_MATRIX,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_D3D_MANAGER, MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_VERSION,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, CreateWaitableTimerExW,
    GetCurrentProcess, SetEvent, SetWaitableTimer, WaitForMultipleObjects, WaitForSingleObject,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, TIMER_ALL_ACCESS,
};
use windows::Win32::System::Variant::VT_I8;
use windows::Win32::System::WinRT::Composition::ICompositorInterop;
use windows::UI::Composition::ICompositionSurface;

use super::{next_size, Feed, VideoError};
use crate::devices::{classify, Health};
use crate::thread::{find_function, lock};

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
// The route's rules without a device: what a file must be, failure codes, the frame clock and the trim a second
// after each loop point.

#[cfg(test)]
mod tests;
