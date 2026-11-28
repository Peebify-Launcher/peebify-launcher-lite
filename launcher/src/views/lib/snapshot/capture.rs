// ------------ Snapshot Capture ------------
// The window's root visual captured through Windows Graphics Capture (composition effects, glass and shadows
// included), read back from the graphics card, written as a straight-alpha RGBA PNG, and the scene's log beside it.

use std::cell::RefCell;
use std::path::Path;

use peebify_ui::probe;
use peebify_ui::thread::Ui;
use peebify_ui::window::WindowId;
use serde_json::{json, Value};
use windows::core::Interface;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

// ------------ The Log ------------
// What a scene did, written next to its picture.

pub struct Log {
    pub scene: String,
    pub ok: bool,
    pub failure: Option<String>,
    pub virtual_ms: u64,
    pub real_ms: u64,
}

impl Log {
    // Starts a scene's log, marked as not passed until the driver says otherwise.
    pub fn new(scene: &str) -> Log {
        Log { scene: scene.to_string(), ok: false, failure: None, virtual_ms: 0, real_ms: 0 }
    }

    // Builds the scene's log as JSON with its frame, calls, unmocked channels and events.
    pub fn json(&self, frame: Option<u64>, calls: Vec<Value>, unmocked: Vec<String>, events: Vec<Value>) -> Value {
        json!({
            "scene": self.scene,
            "side": "native",
            "frame": frame,
            "ok": self.ok,
            "failure": self.failure,
            "virtualMs": self.virtual_ms,
            "realMs": self.real_ms,
            "calls": calls,
            "unmocked": unmocked,
            "events": events,
        })
    }
}

// Makes a scene id safe for a file name by replacing slashes.
pub fn safe_id(id: &str) -> String {
    id.replace('/', "__")
}

// Names a scene's picture file, with its frame time and a failed mark when needed.
pub fn file_name(id: &str, frame: Option<u64>, failed: bool) -> String {
    match (frame, failed) {
        (Some(ms), false) => format!("{}__t{ms}.png", safe_id(id)),
        (Some(ms), true) => format!("{}__t{ms}.failed.png", safe_id(id)),
        (None, false) => format!("{}.png", safe_id(id)),
        (None, true) => format!("{}.failed.png", safe_id(id)),
    }
}

// ------------ Taking A Frame ------------
// Begun on the UI thread from the root visual (or, if Windows will not capture a visual, from the window), then
// polled from the driver until one frame arrives; everything stays on the UI thread.

struct Taking {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
}

thread_local! {
    static TAKING: RefCell<Option<Taking>> = const { RefCell::new(None) };
}

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

// Creates a hardware Direct3D 11 device with its context and the matching WinRT device.
fn device() -> Result<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice), String> {
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|e| format!("capture-device: {e}"))?;
    let (device, context): (ID3D11Device, ID3D11DeviceContext) =
        (device.ok_or("capture-device: none")?, context.ok_or("capture-device: no context")?);
    let dxgi: IDXGIDevice = device.cast().map_err(|e| format!("capture-device: {e}"))?;
    let winrt = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .and_then(|inspectable| inspectable.cast::<IDirect3DDevice>())
        .map_err(|e| format!("capture-device: {e}"))?;
    Ok((device, context, winrt))
}

// Gets the capture item for the root visual, or for the window when the visual can't be captured.
fn item(ui: &mut Ui, window: WindowId, size: (i32, i32)) -> Result<GraphicsCaptureItem, String> {
    let wanted = std::env::var("PEEBIFY_SNAPSHOT_CAPTURE").unwrap_or_default();
    if wanted != "window" {
        if let Some(visual) = probe::root(ui, window, (size.0 as f32, size.1 as f32)) {
            match GraphicsCaptureItem::CreateFromVisual(&visual) {
                Ok(item) => return Ok(item),
                Err(error) => log::warn!("[snapshot] the root visual could not be captured: {error}"),
            }
        }
    }
    let hwnd = peebify_ui::window::hwnd(ui, window).ok_or("capture: the window has no handle")?;
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|e| format!("capture: {e}"))?;
    unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(HWND(hwnd as _)) }.map_err(|e| format!("capture: {e}"))
}

// Starts capturing the window, ending any capture already running.
pub fn begin(ui: &mut Ui, window: WindowId, size: (i32, i32)) -> Result<bool, String> {
    end(ui);
    let item = item(ui, window, size)?;
    let (device, context, winrt) = device()?;
    let measured = item.Size().unwrap_or(SizeInt32 { Width: size.0, Height: size.1 });
    let extent = SizeInt32 { Width: measured.Width.max(1), Height: measured.Height.max(1) };
    let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, format, 2, extent)
        .map_err(|e| format!("capture: {e}"))?;
    let session = pool.CreateCaptureSession(&item).map_err(|e| format!("capture: {e}"))?;
    let _ = session.SetIsBorderRequired(false);
    let _ = session.SetIsCursorCaptureEnabled(false);
    session.StartCapture().map_err(|e| format!("capture: {e}"))?;
    TAKING.with(|taking| *taking.borrow_mut() = Some(Taking { device, context, pool, session }));
    Ok(true)
}

// Returns the next captured frame once one arrives and closes the capture, or nothing yet.
pub fn poll(_: &mut Ui) -> Option<Result<Frame, String>> {
    let read = TAKING.with(|taking| {
        let taking = taking.borrow();
        let taking = taking.as_ref()?;
        let frame = taking.pool.TryGetNextFrame().ok()?;
        Some(read_frame(taking, &frame))
    });
    if read.is_some() {
        TAKING.with(|taking| {
            if let Some(done) = taking.borrow_mut().take() {
                let _ = done.session.Close();
                let _ = done.pool.Close();
            }
        });
    }
    read
}

// Closes the running capture, if any, and is safe to call when none runs.
pub fn end(_: &mut Ui) {
    TAKING.with(|taking| {
        if let Some(done) = taking.borrow_mut().take() {
            let _ = done.session.Close();
            let _ = done.pool.Close();
        }
    });
}

// Copies a captured frame back from the graphics card into BGRA bytes cropped to its content.
fn read_frame(taking: &Taking, frame: &windows::Graphics::Capture::Direct3D11CaptureFrame) -> Result<Frame, String> {
    let surface = frame.Surface().map_err(|e| format!("capture-read: {e}"))?;
    let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| format!("capture-read: {e}"))?;
    let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(|e| format!("capture-read: {e}"))?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    let content = frame.ContentSize().unwrap_or(SizeInt32 { Width: desc.Width as i32, Height: desc.Height as i32 });
    let (width, height) =
        ((content.Width.max(0) as u32).min(desc.Width), (content.Height.max(0) as u32).min(desc.Height));
    let staging_desc = D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        BindFlags: 0,
        MiscFlags: 0,
        ..desc
    };
    let mut staging = None;
    unsafe { taking.device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
        .map_err(|e| format!("capture-read: {e}"))?;
    let staging: ID3D11Texture2D = staging.ok_or("capture-read: no staging texture")?;
    unsafe { taking.context.CopyResource(&staging, &texture) };
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { taking.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
        .map_err(|e| format!("capture-read: {e}"))?;
    let row = width as usize * 4;
    let mut bgra = vec![0u8; row * height as usize];
    if !mapped.pData.is_null() {
        for y in 0..height as usize {
            let source = unsafe {
                std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), row)
            };
            bgra[y * row..(y + 1) * row].copy_from_slice(source);
        }
    }
    unsafe { taking.context.Unmap(&staging, 0) };
    Ok(Frame { width, height, bgra })
}

// ------------ Writing ------------
// Premultiplied BGRA turned into straight RGBA, cropped or padded with transparency to exactly the scene's size.

// Writes the frame as a straight-alpha RGBA PNG, cropped or padded to the scene's size.
pub fn write(path: &Path, frame: Frame, size: (i32, i32)) -> Result<(), String> {
    let (w, h) = (size.0.max(1) as u32, size.1.max(1) as u32);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h.min(frame.height) {
        for x in 0..w.min(frame.width) {
            let from = ((y * frame.width + x) * 4) as usize;
            let to = ((y * w + x) * 4) as usize;
            let (b, g, r, a) = (frame.bgra[from], frame.bgra[from + 1], frame.bgra[from + 2], frame.bgra[from + 3]);
            let straight = |c: u8| match a {
                0 => 0,
                255 => c,
                _ => ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8,
            };
            rgba[to..to + 4].copy_from_slice(&[straight(r), straight(g), straight(b), a]);
        }
    }
    save(path, w, h, rgba)
}

// Writes a fully transparent PNG of the scene's size.
pub fn write_empty(path: &Path, size: (i32, i32)) -> Result<(), String> {
    let (w, h) = (size.0.max(1) as u32, size.1.max(1) as u32);
    save(path, w, h, vec![0u8; (w * h * 4) as usize])
}

// Saves RGBA bytes as a PNG file.
fn save(path: &Path, w: u32, h: u32, rgba: Vec<u8>) -> Result<(), String> {
    let image = image::RgbaImage::from_raw(w, h, rgba).ok_or("capture-write: wrong size")?;
    image.save_with_format(path, image::ImageFormat::Png).map_err(|e| format!("capture-write: {e}"))
}
