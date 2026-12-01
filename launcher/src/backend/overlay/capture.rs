// ------------ Screenshot Capture ------------
// Takes screenshots of the game window (Windows only, through Windows Graphics Capture), saves them into a per-game folder and keeps small thumbnails for the gallery.
// It also lists, shows, copies and deletes captures for the gallery and the overlay; clips from the recorder show up in the same list.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::Shell::{IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem};
use windows::core::{Interface, Ref, HRESULT, PCWSTR};
use windows_sys::Win32::Foundation::GlobalFree;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};

use crate::backend::system::fs_util;
use crate::backend::system::host::{self, App};
use crate::backend::{arg_str, err_response, ok_response, ok_with};

const FRAME_POOL_DEPTH: i32 = 3;

const FRAME_TIMEOUT_MS: u64 = 1500;

// Tells whether this Windows can capture a window, answering no when it cannot ask.
pub fn is_supported() -> bool {
    windows::Graphics::Capture::GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

// ------------ Saving Screenshots ------------
// Writes the frame out as PNG or JPEG. The overlay hotkey calls this, and a press is skipped while the last one is still being saved.

// Saves the image to a partial file first and only then puts it in place.
fn encode(image: &image::RgbImage, path: &Path, format: &str, quality: u8) -> Result<(), String> {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".partial");
    let partial = path.with_file_name(name);
    let written = encode_to(image, &partial, format, quality)
        .and_then(|()| crate::backend::system::fs_util::finalize_replace(&partial, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    written
}

// Encodes the image as JPEG at the given quality or as a fast PNG into the file.
fn encode_to(image: &image::RgbImage, path: &Path, format: &str, quality: u8) -> Result<(), String> {
    let (width, height) = image.dimensions();
    let file = std::fs::File::create(path).map_err(|e| {
        save_error(
            "Could not save the screenshot",
            path.parent().unwrap_or(path),
            &e,
        )
    })?;
    let mut writer = std::io::BufWriter::new(file);

    match format {
        "jpeg" => {
            let mut encoder =
                image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, quality);
            encoder
                .encode_image(image)
                .map_err(|e| format!("Could not save the screenshot: {e}"))?;
        }
        _ => {
            let encoder = image::codecs::png::PngEncoder::new_with_quality(
                &mut writer,
                image::codecs::png::CompressionType::Fast,
                image::codecs::png::FilterType::Up,
            );
            use image::ImageEncoder;
            encoder
                .write_image(image, width, height, image::ExtendedColorType::Rgb8)
                .map_err(|e| format!("Could not save the screenshot: {e}"))?;
        }
    }
    writer
        .into_inner()
        .map_err(|e| crate::backend::system::fs_util::fmt_io("Could not save the screenshot", e.error()))?;
    Ok(())
}

static SHOOTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// Takes a screenshot, skipping the press while one is still saving, and announces a failure.
pub(in crate::backend) async fn take_screenshot(app: &App, args: &[Value]) -> Result<Value, String> {
    if SHOOTING.swap(true, std::sync::atomic::Ordering::AcqRel) {
        log::debug!("capture: a screenshot is already being saved, so this press was skipped");
        return Ok(ok_with(json!({ "skipped": true })));
    }
    let outcome = take_screenshot_inner(app, args).await;
    SHOOTING.store(false, std::sync::atomic::Ordering::Release);
    let failed = match &outcome {
        Ok(value) if value.get("success") == Some(&Value::Bool(false)) => Some(
            value
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("The screenshot failed."),
        ),
        Err(e) => Some(e.as_str()),
        _ => None,
    };
    if let Some(error) = failed {
        let _ = app.emit("overlay-capture-failed", json!({ "error": error }));
    }
    outcome
}

// Captures the game window and saves it with its thumbnail into the game's capture folder.
async fn take_screenshot_inner(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(raw_hwnd) = super::windows::game_hwnd().map(|h| h as i64) else {
        return Ok(err_response("No game is running."));
    };

    let state = app.backend();
    let game_id = arg_str(args, 0)
        .filter(|id| crate::backend::library::game_profiles::is_known_game_id(id))
        .map(str::to_string)
        .unwrap_or_else(|| state.overlay.capture_game_id());
    let format = state
        .config
        .get("behavior.overlayShotFormat")
        .as_str()
        .unwrap_or("png")
        .to_string();
    let quality = state
        .config
        .get("behavior.overlayShotQuality")
        .as_str()
        .and_then(|s| s.parse::<u8>().ok())
        .unwrap_or(90)
        .clamp(40, 100);

    let root = super::capture_dir(app);
    let directory = root.join(game_folder(&game_id));
    if let Err(e) = std::fs::create_dir_all(&directory) {
        return Ok(err_response(save_error(
            "Could not create the captures folder",
            &directory,
            &e,
        )));
    }

    let extension = if format == "jpeg" { "jpg" } else { "png" };
    let path: PathBuf = capture_path(&directory, &game_id, extension);

    let thumb = screenshot_thumb(&root, &path);
    let outcome = host::spawn_blocking({
        let path = path.clone();
        move || -> Result<(), String> {
            let _ = unsafe {
                windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_MULTITHREADED,
                )
            };
            let frame = capture_window(HWND(raw_hwnd as *mut core::ffi::c_void))?;
            let image = frame_to_rgb(frame)?;
            encode(&image, &path, &format, quality)?;
            if let Err(e) = write_thumbnail(&image, &thumb) {
                log::debug!("capture: no screenshot thumbnail: {e}");
            }
            Ok(())
        }
    })
    .await
    .map_err(|e| format!("the screenshot task failed: {e}"))?;

    match outcome {
        Ok(()) => {
            log::info!("capture: saved {}", path.display());
            let payload = json!({ "path": path.to_string_lossy(), "gameId": game_id });
            let _ = app.emit("overlay-capture", payload.clone());
            Ok(ok_with(payload))
        }
        Err(e) => {
            log::warn!("capture: {e}");
            Ok(err_response(e))
        }
    }
}

// ------------ Copying Captures ------------
// Puts captures on the Windows clipboard as files, which Explorer and chat apps paste. A lone screenshot also goes on
// as a picture, and as its own PNG bytes when it is a PNG, for apps that paste images.

const CF_DIB: u32 = 8;
const CF_HDROP: u32 = 15;
const DROP_HEADER: u32 = 20;
const OPEN_TRIES: usize = 10;
const OPEN_PAUSE: Duration = Duration::from_millis(20);

// ------------ The Formats ------------
// The file list is a DROPFILES header and the wide paths, each ending in a zero, with one more zero after the last.
// The picture is a bottom-up 24-bit DIB, each row padded to four bytes.

// Builds the clipboard file list Explorer pastes from the given paths.
fn drop_list(names: &[String]) -> Vec<u8> {
    let mut out = DROP_HEADER.to_le_bytes().to_vec();
    for field in [0i32, 0, 0, 1] {
        out.extend(field.to_le_bytes());
    }
    for unit in names.iter().flat_map(|name| name.encode_utf16().chain([0])).chain([0]) {
        out.extend(unit.to_le_bytes());
    }
    out
}

// Encodes the image as a bottom-up 24-bit DIB with rows padded to four bytes.
fn dib(image: &image::RgbImage) -> Vec<u8> {
    let (width, height) = image.dimensions();
    let row = width as usize * 3;
    let stride = (row + 3) & !3;
    let mut out = Vec::with_capacity(40 + stride * height as usize);
    out.extend(40u32.to_le_bytes());
    out.extend((width as i32).to_le_bytes());
    out.extend((height as i32).to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(24u16.to_le_bytes());
    out.extend(0u32.to_le_bytes());
    out.extend(((stride * height as usize) as u32).to_le_bytes());
    out.extend([0u8; 16]);
    for line in image.as_raw().chunks_exact(row.max(1)).rev() {
        for pixel in line.chunks_exact(3) {
            out.extend([pixel[2], pixel[1], pixel[0]]);
        }
        out.resize(out.len() + stride - row, 0);
    }
    out
}

// Returns the id Windows gives a named clipboard format, or zero when it refuses.
fn registered(name: &str) -> u32 {
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
}

// Reads a screenshot as a DIB picture, adding its own bytes too when it is a PNG.
fn picture(path: &Path) -> Result<Vec<(u32, Vec<u8>)>, String> {
    let bytes = std::fs::read(path).map_err(|e| fs_util::fmt_io("Could not read the screenshot", &e))?;
    let image = image::load_from_memory(&bytes).map_err(|e| format!("Could not read the screenshot: {e}"))?;
    let mut formats = vec![(CF_DIB, dib(&image.to_rgb8()))];
    let png = registered("PNG");
    if png != 0 && bytes.starts_with(b"\x89PNG") {
        formats.push((png, bytes));
    }
    Ok(formats)
}

// ------------ The Clipboard ------------
// The clipboard is opened with a few short retries while another app holds it, emptied, and given every format; a
// block Windows does not take is freed again.

// Hands one format's bytes to the open clipboard, freeing the block if Windows refuses it.
fn give(format: u32, bytes: &[u8]) -> bool {
    let global = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1)) };
    if global.is_null() {
        return false;
    }
    let held = unsafe { GlobalLock(global) } as *mut u8;
    if held.is_null() {
        unsafe { GlobalFree(global) };
        return false;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), held, bytes.len());
        GlobalUnlock(global);
    }
    let given = !unsafe { SetClipboardData(format, global) }.is_null();
    if !given {
        unsafe { GlobalFree(global) };
    }
    given
}

// Opens the clipboard with a few short retries, empties it and puts every format on it.
fn hand_over(formats: &[(u32, Vec<u8>)]) -> Result<(), String> {
    let opened = (0..OPEN_TRIES).any(|attempt| {
        if attempt > 0 {
            std::thread::sleep(OPEN_PAUSE);
        }
        unsafe { OpenClipboard(std::ptr::null_mut()) != 0 }
    });
    if !opened {
        return Err("Another app is using the clipboard. Try again in a moment.".to_string());
    }
    let placed = unsafe { EmptyClipboard() != 0 } && formats.iter().all(|(format, bytes)| give(*format, bytes));
    unsafe { CloseClipboard() };
    placed.then_some(()).ok_or_else(|| "Windows would not take the copy.".to_string())
}

// Puts the files on the clipboard, adding the picture when it is a single screenshot.
fn place(files: &[PathBuf]) -> Result<(), String> {
    let names: Vec<String> = files.iter().map(|path| fs_util::plain_path(path)).collect();
    let mut formats = vec![(CF_HDROP, drop_list(&names))];
    if let [one] = files {
        if capture_kind(one) == Some("screenshot") {
            match picture(one) {
                Ok(picture) => formats.extend(picture),
                Err(e) => log::debug!("capture: copied {} as a file only: {e}", one.display()),
            }
        }
    }
    hand_over(&formats)
}

// Copies the given captures to the clipboard, refusing paths outside the captures folder.
pub(in crate::backend) async fn copy_captures(app: &App, args: &[Value]) -> Result<Value, String> {
    let given: Vec<&str> =
        args.first().and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
    if given.is_empty() {
        return Ok(err_response("No file was given."));
    }
    let mut files = Vec::with_capacity(given.len());
    for raw in given {
        match inside_capture_dir(app, raw) {
            Some(Located::Present(path)) => files.push(path),
            Some(Located::Missing(_)) => return Ok(missing_response(app, raw)),
            None => return Ok(err_response("That file is not in the captures folder.")),
        }
    }
    let placed = host::spawn_blocking(move || place(&files)).await.map_err(|e| format!("the copy task failed: {e}"))?;
    Ok(placed.map_or_else(err_response, |()| ok_response()))
}

// ------------ Window Frame Grab ------------
// Sets up Direct3D and grabs a single frame from the game window, cropped to the visible game area. The recorder
// uses the same device and capture item setup.

pub(in crate::backend::overlay) struct Device {
    pub(in crate::backend::overlay) device: ID3D11Device,
    pub(in crate::backend::overlay) context: ID3D11DeviceContext,
    pub(in crate::backend::overlay) winrt: windows::Graphics::DirectX::Direct3D11::IDirect3DDevice,
}

// Creates a hardware Direct3D device and its WinRT wrapper for capturing frames.
pub(in crate::backend::overlay) fn create_device(flags: D3D11_CREATE_DEVICE_FLAG) -> Result<Device, String> {
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;

    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|e| format!("could not create a Direct3D device: {e}"))?;

    let device = device.ok_or("Direct3D returned no device")?;
    let context = context.ok_or("Direct3D returned no context")?;

    let dxgi: IDXGIDevice = device
        .cast()
        .map_err(|e| format!("could not get the DXGI device: {e}"))?;
    let winrt = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .map_err(|e| format!("could not wrap the Direct3D device: {e}"))?
        .cast()
        .map_err(|e| format!("could not cast the Direct3D device: {e}"))?;

    Ok(Device {
        device,
        context,
        winrt,
    })
}

// Makes the capture item for a window and returns its size, refusing a window with no size.
pub(in crate::backend::overlay) fn window_item(
    hwnd: HWND,
    recording: bool,
) -> Result<(GraphicsCaptureItem, SizeInt32), String> {
    let (done, what) = if recording { ("recorded", "record") } else { ("captured", "capture") };
    let interop: IGraphicsCaptureItemInterop =
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| format!("Windows would not provide the capture factory. {e}"))?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }
        .map_err(|e| format!("That window cannot be {done}. {e}"))?;
    let size = item
        .Size()
        .map_err(|e| format!("could not read the window size: {e}"))?;
    if size.Width <= 0 || size.Height <= 0 {
        return Err(format!("The window has no size to {what}."));
    }
    Ok((item, size))
}

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::backend::overlay) struct Region {
    pub(in crate::backend::overlay) x: u32,
    pub(in crate::backend::overlay) y: u32,
    pub(in crate::backend::overlay) width: u32,
    pub(in crate::backend::overlay) height: u32,
}

// Finds where the client area sits inside the captured frame, or nothing when DWM cannot say.
pub(in crate::backend::overlay) fn client_region(hwnd: HWND) -> Option<Region> {
    use windows_sys::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
    let client = super::windows::client_rect(hwnd.0)?;
    let mut bounds = windows_sys::Win32::Foundation::RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let code = unsafe {
        DwmGetWindowAttribute(
            hwnd.0,
            DWMWA_EXTENDED_FRAME_BOUNDS as u32,
            (&mut bounds as *mut windows_sys::Win32::Foundation::RECT).cast(),
            std::mem::size_of::<windows_sys::Win32::Foundation::RECT>() as u32,
        )
    };
    if code < 0 {
        return None;
    }
    Some(Region {
        x: u32::try_from(client.x.checked_sub(bounds.left)?).ok()?,
        y: u32::try_from(client.y.checked_sub(bounds.top)?).ok()?,
        width: u32::try_from(client.width).ok()?,
        height: u32::try_from(client.height).ok()?,
    })
}

// Clips the wanted region to the frame, falling back to the whole frame when it falls outside.
pub(in crate::backend::overlay) fn visible_region(wanted: Option<Region>, width: u32, height: u32) -> Region {
    let full = Region {
        x: 0,
        y: 0,
        width,
        height,
    };
    let Some(wanted) = wanted else {
        return full;
    };
    if wanted.x >= width || wanted.y >= height {
        return full;
    }
    let region = Region {
        x: wanted.x,
        y: wanted.y,
        width: wanted.width.min(width - wanted.x),
        height: wanted.height.min(height - wanted.y),
    };
    if region.width == 0 || region.height == 0 {
        full
    } else {
        region
    }
}

// Grabs one frame of the game window cropped to its client area, refusing exclusive fullscreen.
pub fn capture_window(hwnd: HWND) -> Result<Frame, String> {
    if !is_supported() {
        return Err("This version of Windows cannot capture a window.".to_string());
    }
    if super::windows::is_exclusive_fullscreen(hwnd.0) {
        return Err(
            "The game is in exclusive fullscreen, which Windows cannot capture. Switch it to Borderless or Windowed."
                .to_string(),
        );
    }

    let device = create_device(D3D11_CREATE_DEVICE_BGRA_SUPPORT)?;
    let (item, size) = window_item(hwnd, false)?;

    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &device.winrt,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        FRAME_POOL_DEPTH,
        size,
    )
    .map_err(|e| format!("could not create the capture pool: {e}"))?;

    let session = pool
        .CreateCaptureSession(&item)
        .map_err(|e| format!("could not start capturing: {e}"))?;
    let _ = session.SetIsBorderRequired(false);
    let _ = session.SetIsCursorCaptureEnabled(false);
    let region = client_region(hwnd);
    session
        .StartCapture()
        .map_err(|e| format!("could not start capturing: {e}"))?;

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(FRAME_TIMEOUT_MS);
    let frame = loop {
        if let Ok(frame) = pool.TryGetNextFrame() {
            break Some(frame);
        }
        if std::time::Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(std::time::Duration::from_millis(8));
    };

    let result = match frame {
        Some(frame) => read_frame(&device, &frame, region),
        None => {
            Err("The game did not draw a frame in time. It may be paused or minimised.".to_string())
        }
    };

    let _ = session.Close();
    let _ = pool.Close();
    result
}

// Reaches the texture behind a captured frame and reads it back with its content size.
fn read_frame(
    device: &Device,
    frame: &windows::Graphics::Capture::Direct3D11CaptureFrame,
    wanted: Option<Region>,
) -> Result<Frame, String> {
    let surface = frame
        .Surface()
        .map_err(|e| format!("the frame had no surface: {e}"))?;
    let access: IDirect3DDxgiInterfaceAccess = surface
        .cast()
        .map_err(|e| format!("could not reach the frame's texture: {e}"))?;
    let texture: ID3D11Texture2D = unsafe { access.GetInterface() }
        .map_err(|e| format!("could not reach the frame's texture: {e}"))?;
    let content = frame
        .ContentSize()
        .ok()
        .and_then(|size| Some((u32::try_from(size.Width).ok()?, u32::try_from(size.Height).ok()?)));
    read_texture(&device.device, &device.context, &texture, wanted, content)
}

// Copies a GPU texture back to memory and returns the visible region's BGRA pixels.
pub(in crate::backend::overlay) fn read_texture(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    wanted: Option<Region>,
    content: Option<(u32, u32)>,
) -> Result<Frame, String> {
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        BindFlags: 0,
        MiscFlags: 0,
        ..desc
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
        .map_err(|e| format!("could not allocate a readback texture: {e}"))?;
    let staging = staging.ok_or("Direct3D returned no readback texture")?;

    unsafe { context.CopyResource(&staging, texture) };

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
        .map_err(|e| format!("could not read the captured frame: {e}"))?;
    if mapped.pData.is_null() {
        unsafe { context.Unmap(&staging, 0) };
        return Err("Direct3D mapped no frame data".to_string());
    }

    let (content_width, content_height) = content
        .filter(|(w, h)| *w > 0 && *h > 0)
        .unwrap_or((desc.Width, desc.Height));
    let region = visible_region(
        wanted,
        content_width.min(desc.Width),
        content_height.min(desc.Height),
    );
    let width = region.width;
    let height = region.height;
    let row_bytes = (width * 4) as usize;
    let column_offset = (region.x * 4) as usize;
    let mut bgra = vec![0u8; row_bytes * height as usize];

    for row in 0..height as usize {
        let source = unsafe {
            std::slice::from_raw_parts(
                (mapped.pData as *const u8)
                    .add((region.y as usize + row) * mapped.RowPitch as usize + column_offset),
                row_bytes,
            )
        };
        bgra[row * row_bytes..(row + 1) * row_bytes].copy_from_slice(source);
    }

    unsafe { context.Unmap(&staging, 0) };

    Ok(Frame {
        width,
        height,
        bgra,
    })
}

// Turns BGRA pixels into RGB in place, reusing the same buffer.
fn bgra_into_rgb(mut pixels: Vec<u8>) -> Vec<u8> {
    let count = pixels.len() / 4;
    for i in 0..count {
        let (b, g, r) = (pixels[i * 4], pixels[i * 4 + 1], pixels[i * 4 + 2]);
        pixels[i * 3] = r;
        pixels[i * 3 + 1] = g;
        pixels[i * 3 + 2] = b;
    }
    pixels.truncate(count * 3);
    pixels
}

// Turns a captured frame into an RGB image ready to encode.
pub(in crate::backend::overlay) fn frame_to_rgb(frame: Frame) -> Result<image::RgbImage, String> {
    let Frame {
        width,
        height,
        bgra,
    } = frame;
    image::RgbImage::from_raw(width, height, bgra_into_rgb(bgra))
        .ok_or_else(|| "the captured frame was the wrong size".to_string())
}

// ------------ Capture Files And Gallery ------------
// How capture files are named and where they live, their preview images, the gallery's list newest first with its
// notes, and deleting a capture through the Recycle Bin.

// ------------ Names and Thumbnails ------------
// How capture files are named and where they live, plus the small preview images, including the background pass that fills in missing ones.

// Builds a capture file name from the game's prefix and the local date and time.
pub fn timestamped_name(game_id: &str, extension: &str) -> String {
    let now = chrono::Local::now().format("%Y-%m-%d %H-%M-%S");
    format!("{} {now}.{extension}", name_prefix(game_id))
}

// Gives the name prefix for a game, a safe slug for unknown ids or the default game id.
fn name_prefix(game_id: &str) -> String {
    if crate::backend::library::game_profiles::is_known_game_id(game_id) {
        return game_id.to_string();
    }
    let slug = crate::backend::system::fs_util::sanitize_folder_name(game_id).replace(' ', "_");
    if slug.is_empty() {
        crate::backend::library::game_profiles::DEFAULT_GAME_ID.to_string()
    } else {
        slug
    }
}

// Returns a free path in the folder for a new capture of the game.
pub(in crate::backend::overlay) fn capture_path(directory: &Path, game_id: &str, extension: &str) -> PathBuf {
    unique_path(directory, &timestamped_name(game_id, extension))
}

// Returns the path for the file name, adding a number in brackets when the name is taken.
pub(in crate::backend::overlay) fn unique_path(dir: &Path, file_name: &str) -> PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (file_name.to_string(), String::new()),
    };
    for n in 2..10_000 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem} ({}){ext}", chrono::Utc::now().timestamp()))
}

// Reads the moment a capture was taken from its file name, or nothing for other names.
fn taken_at_from_name(name: &str) -> Option<i64> {
    use chrono::TimeZone;
    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    let (_, rest) = stem.split_once(' ')?;
    let stamp = rest.get(..19)?;
    let naive = chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H-%M-%S").ok()?;
    let local = chrono::Local.from_local_datetime(&naive);
    local
        .single()
        .or_else(|| local.earliest())
        .map(|t| t.timestamp_millis())
}

// Tells whether a file is a screenshot or a clip by its extension, or nothing otherwise.
fn capture_kind(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" => "screenshot",
        "mp4" | "mkv" | "webm" => "clip",
        _ => return None,
    })
}

pub(in crate::backend::overlay) const THUMB_DIR: &str = ".thumbs";

// Returns the thumbnail path of a clip, named from the clip's file stem.
pub(in crate::backend::overlay) fn thumb_path(root: &Path, capture: &Path) -> PathBuf {
    let stem = capture
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    root.join(THUMB_DIR).join(format!("pending-{stem}.jpg"))
}

// Returns the thumbnail path of a screenshot, named from its full file name.
fn screenshot_thumb(root: &Path, capture: &Path) -> PathBuf {
    let name = capture
        .file_name()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    root.join(THUMB_DIR).join(format!("shot-{name}.jpg"))
}

// Returns the thumbnail path that fits the capture's kind, or nothing for other files.
fn capture_thumb(root: &Path, capture: &Path) -> Option<PathBuf> {
    match capture_kind(capture)? {
        "clip" => Some(thumb_path(root, capture)),
        _ => Some(screenshot_thumb(root, capture)),
    }
}

const THUMB_WIDTH: u32 = 320;
const THUMB_QUALITY: u8 = 80;

// Marks the folder hidden in Explorer, leaving it alone when it already is.
fn hide_dir(dir: &Path) {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, INVALID_FILE_ATTRIBUTES,
    };
    let wide = crate::backend::system::process::wide_path(dir);
    let attrs = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attrs == INVALID_FILE_ATTRIBUTES || attrs & FILE_ATTRIBUTE_HIDDEN != 0 {
        return;
    }
    if unsafe { SetFileAttributesW(wide.as_ptr(), attrs | FILE_ATTRIBUTE_HIDDEN) } == 0 {
        log::debug!("capture: could not hide {}", dir.display());
    }
}

// Scales a size down to the thumbnail width, keeping small images as they are.
fn thumb_size(width: u32, height: u32) -> (u32, u32) {
    if width <= THUMB_WIDTH {
        return (width, height);
    }
    let scaled = (height as u64 * THUMB_WIDTH as u64 / width as u64).max(1) as u32;
    (THUMB_WIDTH, scaled)
}

// Writes a small JPEG thumbnail of the image, replacing the old one only once it is whole.
pub(in crate::backend::overlay) fn write_thumbnail(image: &image::RgbImage, dest: &Path) -> Result<(), String> {
    let (width, height) = image.dimensions();
    let (thumb_width, thumb_height) = thumb_size(width, height);
    let scaled;
    let small = if thumb_width < width {
        scaled = image::imageops::thumbnail(image, thumb_width, thumb_height);
        &scaled
    } else {
        image
    };
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| crate::backend::system::fs_util::fmt_io("Could not create the thumbnail folder", &e))?;
        hide_dir(parent);
    }
    let tmp = PathBuf::from(format!("{}.tmp", dest.display()));
    let written = (|| {
        let file = std::fs::File::create(&tmp)
            .map_err(|e| crate::backend::system::fs_util::fmt_io("Could not write the thumbnail", &e))?;
        let mut writer = std::io::BufWriter::new(file);
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, THUMB_QUALITY)
            .encode_image(small)
            .map_err(|e| format!("Could not encode the thumbnail: {e}"))?;
        writer
            .into_inner()
            .map_err(|e| crate::backend::system::fs_util::fmt_io("Could not write the thumbnail", e.error()))?;
        crate::backend::system::fs_util::finalize_replace(&tmp, dest)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

const BACKFILL_BATCH: usize = 200;
const BACKFILL_PAUSE: std::time::Duration = std::time::Duration::from_millis(150);

static BACKFILLING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

static BACKFILL_FAILED: parking_lot::Mutex<Option<std::collections::HashSet<PathBuf>>> =
    parking_lot::Mutex::new(None);

// Tells whether a thumbnail can be made for the capture and has not failed before.
fn can_backfill(capture: &Path) -> bool {
    let decodable = capture
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "mp4"));
    decodable
        && !BACKFILL_FAILED
            .lock()
            .as_ref()
            .is_some_and(|failed| failed.contains(capture))
}

// Returns where a missing thumbnail should be made, or nothing when none is needed.
fn backfill_target(root: &Path, capture: &Path, has_thumb: bool) -> Option<PathBuf> {
    (!has_thumb && can_backfill(capture))
        .then(|| capture_thumb(root, capture))
        .flatten()
}

// Makes one missing thumbnail from a screenshot or a clip's frame, doing nothing if it exists.
fn backfill_one(capture: &Path, thumb: &Path) -> Result<(), String> {
    if thumb.is_file() || !capture.is_file() {
        return Ok(());
    }
    if capture_kind(capture) == Some("clip") {
        let frame = super::recorder::clip_frame(capture)?;
        return write_thumbnail(&frame_to_rgb(frame)?, thumb);
    }
    let decoded = image::ImageReader::open(capture)
        .map_err(|e| e.to_string())?
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .decode()
        .map_err(|e| e.to_string())?;
    let (width, height) = thumb_size(decoded.width(), decoded.height());
    let small = if width < decoded.width() {
        decoded.thumbnail_exact(width, height)
    } else {
        decoded
    };
    write_thumbnail(&small.to_rgb8(), thumb)
}

// Tells whether the overlay is recording a clip right now.
fn recording(app: &App) -> bool {
    app.try_backend()
        .is_some_and(|state| state.overlay.active_recording_path().is_some())
}

// Makes missing thumbnails on a low-priority thread, one pass at a time, skipping clips while recording.
fn backfill_thumbs(app: App, missing: Vec<(PathBuf, PathBuf)>) {
    use std::sync::atomic::Ordering;
    if missing.is_empty() || BACKFILLING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("capture-thumbs".into())
        .spawn(move || {
            use windows_sys::Win32::System::Threading::{
                GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
            };
            unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
            let mut made = 0usize;
            for (capture, thumb) in missing.into_iter().take(BACKFILL_BATCH) {
                if capture_kind(&capture) == Some("clip") && recording(&app) {
                    continue;
                }
                match backfill_one(&capture, &thumb) {
                    Ok(()) => made += 1,
                    Err(e) => {
                        log::debug!("capture: no thumbnail for {}: {e}", capture.display());
                        BACKFILL_FAILED
                            .lock()
                            .get_or_insert_with(Default::default)
                            .insert(capture);
                    }
                }
                std::thread::sleep(BACKFILL_PAUSE);
            }
            log::debug!("capture: made {made} capture thumbnail(s)");
            BACKFILLING.store(false, Ordering::Release);
        });
    if let Err(e) = spawned {
        log::warn!("capture: could not start making thumbnails: {e}");
        BACKFILLING.store(false, Ordering::Release);
    }
}

// Returns the folder name for a game's captures, its display name when known.
pub(in crate::backend) fn game_folder(game_id: &str) -> String {
    if crate::backend::library::game_profiles::is_known_game_id(game_id) {
        let pretty = crate::backend::system::fs_util::sanitize_folder_name(
            crate::backend::library::game_profiles::display_name(
                crate::backend::library::game_profiles::profile(game_id),
            ),
        );
        if !pretty.is_empty() {
            return pretty;
        }
    }
    let slug = crate::backend::system::fs_util::sanitize_folder_name(game_id);
    if slug.is_empty() {
        crate::backend::library::game_profiles::DEFAULT_GAME_ID.to_string()
    } else {
        slug
    }
}

// Reads the game id from a capture's file name, when it starts with a known one.
fn game_id_of(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let slug = name.split(' ').next()?;
    crate::backend::library::game_profiles::is_known_game_id(slug).then(|| slug.to_string())
}

// Builds the message shown when Windows blocks saving to the capture folder.
pub(in crate::backend::overlay) fn blocked_message(folder: &Path) -> String {
    format!(
        "Windows would not let Peebify save to {}. If Controlled folder access is on, allow Peebify Launcher there, or choose another capture folder in Settings.",
        folder.display()
    )
}

// Builds a save error, naming Controlled folder access when Windows denied access.
pub(in crate::backend::overlay) fn save_error(context: &str, folder: &Path, e: &std::io::Error) -> String {
    if crate::backend::system::fs_util::is_access_denied(e) {
        blocked_message(folder)
    } else {
        crate::backend::system::fs_util::fmt_io(context, e)
    }
}

// ------------ Capture Gallery ------------
// Lists everything in the captures folder newest first with its notes (favourite, clip length), finds a capture again
// safely when you show, copy or delete it, and opens a game's screenshot folder.

// Adds every non-empty screenshot and clip in one folder to the list.
fn collect_captures(
    dir: &Path,
    out: &mut Vec<(std::time::SystemTime, PathBuf, u64, bool)>,
) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(kind) = capture_kind(&path) else {
            continue;
        };
        let clip = kind == "clip";
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || meta.len() == 0 {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        out.push((modified, path, meta.len(), clip));
    }
}

// Gathers captures from the root folder and its game folders, skipping hidden dot folders.
fn walk_captures(root: &Path) -> Vec<(std::time::SystemTime, PathBuf, u64, bool)> {
    let mut entries: Vec<(std::time::SystemTime, PathBuf, u64, bool)> = Vec::new();
    collect_captures(root, &mut entries);
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        collect_captures(&entry.path(), &mut entries);
    }
    entries
}

// Returns when a capture was taken, from its name or else its modified time.
fn taken_at_ms(path: &Path, modified: std::time::SystemTime) -> i64 {
    path.file_name()
        .and_then(|name| name.to_str())
        .and_then(taken_at_from_name)
        .unwrap_or_else(|| chrono::DateTime::<chrono::Utc>::from(modified).timestamp_millis())
}

// Sorts captures by when they were taken, newest first, and keeps at most the given number.
fn newest_first(
    entries: Vec<(std::time::SystemTime, PathBuf, u64, bool)>,
    max: usize,
) -> Vec<(i64, PathBuf, u64, bool)> {
    let mut dated: Vec<(i64, PathBuf, u64, bool)> = entries
        .into_iter()
        .map(|(modified, path, size, clip)| (taken_at_ms(&path, modified), path, size, clip))
        .collect();
    dated.sort_by_key(|(taken, _, _, _)| std::cmp::Reverse(*taken));
    dated.truncate(max);
    dated
}

// Lists captures newest first with thumbnails and notes, and starts making missing thumbnails.
pub(in crate::backend) async fn list_captures(app: &App) -> Result<Value, String> {
    const MAX: usize = 5000;
    let directory = super::capture_dir(app);

    let root = directory.clone();
    let app = app.clone();
    let captures = host::spawn_blocking(move || {
        let listed = newest_first(walk_captures(&root), MAX);
        let thumbs: std::collections::HashSet<std::ffi::OsString> =
            std::fs::read_dir(root.join(THUMB_DIR))
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.file_name())
                .collect();
        let keys: Vec<Option<String>> = listed
            .iter()
            .map(|(_, path, _, _)| key(&root, path))
            .collect();
        let clips: Vec<(&str, &Path)> = listed
            .iter()
            .zip(&keys)
            .filter(|((_, _, _, clip), _)| *clip)
            .filter_map(|((_, path, _, _), key)| Some((key.as_deref()?, path.as_path())))
            .collect();
        let notes = Notes::listed(&root, &clips, listed.len() < MAX);
        let mut missing = Vec::new();
        let captures = listed
            .iter()
            .zip(&keys)
            .map(|((taken, path, size, clip), key)| {
                let wanted = capture_thumb(&root, path);
                let has_thumb = wanted
                    .as_deref()
                    .and_then(Path::file_name)
                    .is_some_and(|name| thumbs.contains(name));
                let thumb = wanted.filter(|_| has_thumb);
                if let Some(dest) = backfill_target(&root, path, has_thumb) {
                    missing.push((path.clone(), dest));
                }
                json!({
                    "path": path.to_string_lossy(),
                    "name": path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                    "sizeBytes": size,
                    "kind": if *clip { "clip" } else { "screenshot" },
                    "takenAt": chrono::DateTime::<chrono::Utc>::from_timestamp_millis(*taken)
                        .map(|t| t.to_rfc3339()),
                    "gameId": game_id_of(path),
                    "thumbPath": thumb.map(|t| t.to_string_lossy().to_string()),
                    "favourite": key.as_deref().is_some_and(|key| notes.favourite(key)),
                    "durationMs": key.as_deref().and_then(|key| notes.length(key)),
                })
            })
            .collect::<Vec<Value>>();
        backfill_thumbs(app, missing);
        captures
    })
    .await
    .map_err(|e| format!("the capture listing failed: {e}"))?;

    Ok(ok_with(json!({
        "captures": captures,
        "folder": directory.to_string_lossy(),
    })))
}

#[derive(Debug, PartialEq, Eq)]
enum Located {
    Present(PathBuf),
    Missing(PathBuf),
}

// Finds a given path inside the captures folder, or nothing when it points elsewhere.
fn inside_capture_dir(app: &App, raw: &str) -> Option<Located> {
    let configured = super::capture_dir(app);
    if !lexically_local_to(&configured, raw) {
        return None;
    }
    let directory = configured.canonicalize().ok()?;
    locate_capture(&directory, Path::new(raw))
}

// Tells whether a network path stays under the configured captures folder before touching it.
fn lexically_local_to(configured: &Path, raw: &str) -> bool {
    let norm = |text: &str| text.replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let raw = norm(raw);
    if !raw.starts_with(r"\\") {
        return true;
    }
    let dir = norm(&configured.to_string_lossy());
    !dir.is_empty() && raw.starts_with(&format!("{dir}\\"))
}

// Resolves a capture path under the root, telling a present file from one already gone.
fn locate_capture(root: &Path, raw: &Path) -> Option<Located> {
    use std::path::Component;
    if !raw.is_absolute()
        || capture_kind(raw).is_none()
        || raw
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return None;
    }
    match raw.canonicalize() {
        Ok(path) => (path.starts_with(root) && capture_kind(&path).is_some())
            .then_some(Located::Present(path)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let mut tail = Vec::new();
            let mut base = raw;
            let resolved = loop {
                tail.push(base.file_name()?);
                base = base.parent()?;
                if let Ok(dir) = base.canonicalize() {
                    break dir;
                }
            };
            let path = tail.iter().rev().fold(resolved, |path, part| path.join(part));
            path.starts_with(root).then_some(Located::Missing(path))
        }
        Err(_) => None,
    }
}

const MISSING_MSG: &str = "That capture no longer exists. It may have been moved or deleted.";

// Announces that a capture is gone so the gallery and overlay drop it.
fn emit_deleted(app: &App, raw: &str) {
    let _ = app.emit("overlay-capture-deleted", json!({ "path": raw }));
}

// Announces a vanished capture and returns the missing error for it.
fn missing_response(app: &App, raw: &str) -> Value {
    emit_deleted(app, raw);
    let mut response = err_response(MISSING_MSG);
    response["code"] = json!("missing");
    response
}

// Sends a capture to the Recycle Bin with its thumbnail and notes, never deleting it for good.
pub(in crate::backend) async fn delete_capture(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(raw) = arg_str(args, 0) else {
        return Ok(err_response("No file was given."));
    };
    let root = super::capture_dir(app);
    let path = match inside_capture_dir(app, raw) {
        Some(Located::Present(path)) => path,
        Some(Located::Missing(path)) => {
            if let Some(thumb) = capture_thumb(&root, &path) {
                let _ = std::fs::remove_file(thumb);
            }
            forget(&root, Path::new(raw));
            log::info!("capture: {} was already gone", path.display());
            emit_deleted(app, raw);
            return Ok(crate::backend::ok_response());
        }
        None => return Ok(err_response("That file is not in the captures folder.")),
    };
    let thumb = capture_thumb(&root, &path);
    let target = path.clone();
    let stopped = || RecycleError::Io(std::io::Error::other("the delete task stopped"));
    let recycled = host::spawn_blocking(move || {
        std::thread::spawn(move || recycle_file(&target))
            .join()
            .unwrap_or_else(|_| Err(stopped()))
    })
    .await
    .unwrap_or_else(|_| Err(stopped()));
    match recycled {
        Ok(()) => {
            if let Some(thumb) = thumb {
                let _ = std::fs::remove_file(thumb);
            }
            forget(&root, Path::new(raw));
            log::info!("capture: moved {} to the Recycle Bin", path.display());
            emit_deleted(app, raw);
            Ok(crate::backend::ok_response())
        }
        Err(RecycleError::NotRecyclable) => {
            log::warn!(
                "capture: kept {}, it cannot go to the Recycle Bin",
                path.display()
            );
            let mut response = err_response(NOT_RECYCLABLE_MSG);
            response["code"] = json!("not-recyclable");
            Ok(response)
        }
        Err(RecycleError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(thumb) = thumb {
                let _ = std::fs::remove_file(thumb);
            }
            forget(&root, Path::new(raw));
            emit_deleted(app, raw);
            Ok(crate::backend::ok_response())
        }
        Err(RecycleError::Io(e)) => Ok(err_response(crate::backend::system::fs_util::fmt_io(
            "Could not delete that capture",
            &e,
        ))),
    }
}

// Opens the game's capture folder, or the captures root when the game has none yet.
pub(in crate::backend) async fn open_screenshot_folder(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let game_id = arg_str(args, 0)
        .filter(|id| crate::backend::library::game_profiles::is_known_game_id(id))
        .map(str::to_string)
        .unwrap_or_else(|| crate::backend::active_game_id(app));
    let root = super::capture_dir(app);
    let per_game = root.join(game_folder(&game_id));
    let dir = if per_game.is_dir() { per_game } else { root };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        return Ok(err_response(format!("Could not open that folder: {e}")));
    }
    crate::backend::system::fs_util::dialog::open_folder(&dir)?;
    Ok(crate::backend::ok_response())
}

// ------------ Recycle Bin Delete ------------
// Deleting a capture sends it to the Recycle Bin through the Windows shell, and refuses to delete it for good if the bin cannot take it.
const NOT_RECYCLABLE_MSG: &str = "This capture can't go to the Recycle Bin (it may be too large for it, or this drive has none), so it was not deleted.";

enum RecycleError {
    NotRecyclable,
    Io(std::io::Error),
}

#[windows_core::implement(IFileOperationProgressSink)]
struct RecycleOnly {
    refused: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

macro_rules! accept_all {
    ($($name:ident($($arg:ident: $ty:ty),*);)*) => {
        $(fn $name(&self, $($arg: $ty),*) -> windows::core::Result<()> {
            Ok(())
        })*
    };
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for RecycleOnly_Impl {
    accept_all! {
        StartOperations();
        FinishOperations(_hr: HRESULT);
        PreRenameItem(_flags: u32, _item: Ref<'_, IShellItem>, _new_name: &PCWSTR);
        PostRenameItem(_flags: u32, _item: Ref<'_, IShellItem>, _new_name: &PCWSTR, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        PreMoveItem(_flags: u32, _item: Ref<'_, IShellItem>, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR);
        PostMoveItem(_flags: u32, _item: Ref<'_, IShellItem>, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        PreCopyItem(_flags: u32, _item: Ref<'_, IShellItem>, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR);
        PostCopyItem(_flags: u32, _item: Ref<'_, IShellItem>, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        PostDeleteItem(_flags: u32, _item: Ref<'_, IShellItem>, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        PreNewItem(_flags: u32, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR);
        PostNewItem(_flags: u32, _folder: Ref<'_, IShellItem>, _new_name: &PCWSTR, _template: &PCWSTR, _attributes: u32, _hr: HRESULT, _created: Ref<'_, IShellItem>);
        UpdateProgress(_total: u32, _done: u32);
        ResetTimer();
        PauseTimer();
        ResumeTimer();
    }
    // Stops the delete when the shell would remove the file for good instead of recycling it.
    fn PreDeleteItem(&self, flags: u32, _item: Ref<'_, IShellItem>) -> windows::core::Result<()> {
        use windows::Win32::UI::Shell::TSF_DELETE_RECYCLE_IF_POSSIBLE;
        if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
            self.refused.store(true, std::sync::atomic::Ordering::Relaxed);
            return Err(windows::Win32::Foundation::E_ABORT.into());
        }
        Ok(())
    }
}

// Turns a shell error into an IO error, keeping the Windows error code when it has one.
fn shell_io_error(e: windows::core::Error) -> std::io::Error {
    let code = e.code().0 as u32;
    if code & 0xFFFF_0000 == 0x8007_0000 {
        return std::io::Error::from_raw_os_error((code & 0xFFFF) as i32);
    }
    std::io::Error::other(e)
}

// Moves a file to the Recycle Bin, refusing anything that is not a file.
fn recycle_file(path: &Path) -> Result<(), RecycleError> {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => {
            return Err(RecycleError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "That path is not a file.",
            )))
        }
        Err(e) => return Err(RecycleError::Io(e)),
    }
    let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    if let Err(e) = init.ok() {
        return Err(RecycleError::Io(shell_io_error(e)));
    }
    let result = recycle_with_shell(path);
    unsafe { CoUninitialize() };
    result
}

// Asks the Windows shell to recycle the file and reports when the bin refused it.
fn recycle_with_shell(path: &Path) -> Result<(), RecycleError> {
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
    use windows::Win32::UI::Shell::{
        FileOperation, IFileOperation, SHCreateItemFromParsingName, FOFX_EARLYFAILURE, FOFX_RECYCLEONDELETE,
        FOF_ALLOWUNDO, FOF_NO_UI,
    };
    let io = |e: windows::core::Error| RecycleError::Io(shell_io_error(e));
    let wide = peebify_helpers::common::wide(&crate::backend::system::fs_util::plain_path(path));
    let refused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    unsafe {
        let item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).map_err(io)?;
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(io)?;
        op.SetOperationFlags(FOF_ALLOWUNDO | FOF_NO_UI | FOFX_RECYCLEONDELETE | FOFX_EARLYFAILURE)
            .map_err(io)?;
        let sink: IFileOperationProgressSink = RecycleOnly {
            refused: refused.clone(),
        }
        .into();
        op.DeleteItem(&item, &sink).map_err(io)?;
        let performed = op.PerformOperations();
        if refused.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(RecycleError::NotRecyclable);
        }
        performed.map_err(io)?;
        if op
            .GetAnyOperationsAborted()
            .is_ok_and(|aborted| aborted.as_bool())
        {
            return Err(RecycleError::Io(std::io::Error::other(
                "The Recycle Bin move was cancelled",
            )));
        }
    }
    Ok(())
}

// Shows a capture selected in Explorer, or reports it missing when it is gone.
pub(in crate::backend) async fn reveal_capture(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(raw) = arg_str(args, 0) else {
        return Ok(err_response("No file was given."));
    };
    let path = match inside_capture_dir(app, raw) {
        Some(Located::Present(path)) => path,
        Some(Located::Missing(_)) => return Ok(missing_response(app, raw)),
        None => return Ok(err_response("That file is not in the captures folder.")),
    };
    use std::os::windows::process::CommandExt;
    let argument = format!("/select,\"{}\"", crate::backend::system::fs_util::plain_path(&path));
    match std::process::Command::new("explorer.exe")
        .raw_arg(argument)
        .spawn()
    {
        Ok(_) => Ok(crate::backend::ok_response()),
        Err(e) => Ok(err_response(crate::backend::system::fs_util::fmt_io(
            "Could not show that file",
            &e,
        ))),
    }
}

// Reports whether screenshots and recording work here and where captures are saved.
pub(in crate::backend) async fn capture_status(app: &App) -> Result<Value, String> {
    Ok(ok_with(json!({
        "supported": is_supported(),
        "recordingSupported": super::recorder::recording_supported(),
        "folder": super::capture_dir(app).to_string_lossy(),
    })))
}

// ------------ Capture Notes ------------
// What the gallery keeps about its captures beside their thumbnails: which are favourites and how long each clip runs,
// keyed by the path under the captures folder so both move with it. Deleting a capture forgets it.

const FAVOURITES: &str = "favourites.json";
const LENGTHS: &str = "lengths.json";
const MEASURED_PER_LISTING: usize = 64;
const BOX_STEPS: usize = 64;

static WRITING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// ------------ Keys And Files ------------
// A capture's key is its path under the captures folder, parts joined by backslashes; a path outside it has none.
// Each note file is plain JSON in the hidden thumbnail folder, read as empty when missing or unreadable.

// Returns the capture's key, its path under the captures folder, or nothing for a path outside it.
fn key(root: &Path, path: &Path) -> Option<String> {
    let under = path.strip_prefix(root).ok()?;
    let parts = under
        .components()
        .map(|part| match part {
            Component::Normal(name) => Some(name.to_string_lossy().to_string()),
            _ => None,
        })
        .collect::<Option<Vec<String>>>()?;
    (!parts.is_empty()).then(|| parts.join("\\"))
}

// Reads a note file from the thumbnail folder, giving null when it is missing or unreadable.
fn read_note(root: &Path, name: &str) -> Value {
    let bytes = std::fs::read(root.join(THUMB_DIR).join(name)).unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

// Saves a note file atomically into the thumbnail folder and keeps that folder hidden.
fn write_note(root: &Path, name: &str, value: &Value) -> Result<(), String> {
    let folder = root.join(THUMB_DIR);
    let bytes = serde_json::to_vec(value).map_err(|e| format!("Could not save the capture notes: {e}"))?;
    fs_util::write_atomic(&folder.join(name), &bytes)?;
    hide_dir(&folder);
    Ok(())
}

// Reads the set of favourite capture keys, empty when there is none.
fn read_favourites(root: &Path) -> BTreeSet<String> {
    match read_note(root, FAVOURITES) {
        Value::Array(list) => list.iter().filter_map(Value::as_str).map(str::to_string).collect(),
        _ => BTreeSet::new(),
    }
}

// Reads each clip's saved length in milliseconds by key, empty when there is none.
fn read_lengths(root: &Path) -> BTreeMap<String, u64> {
    match read_note(root, LENGTHS) {
        Value::Object(map) => map.iter().filter_map(|(key, ms)| Some((key.clone(), ms.as_u64()?))).collect(),
        _ => BTreeMap::new(),
    }
}

// ------------ The Notes Of A Listing ------------
// A listing drops favourites whose file is gone and, when whole, lengths of clips no longer listed.
// It measures at most 64 new clips each time, and one it cannot measure is noted as 0 and never retried.

#[derive(Debug, Default)]
struct Notes {
    favourites: BTreeSet<String>,
    lengths: BTreeMap<String, u64>,
}

impl Notes {
    // Loads the notes for a listing, prunes stale ones, measures new clips and saves what changed.
    fn listed(root: &Path, clips: &[(&str, &Path)], whole: bool) -> Notes {
        let _held = WRITING.lock();
        let mut notes = Notes { favourites: read_favourites(root), lengths: read_lengths(root) };
        let (favourites, lengths) = (notes.favourites.len(), notes.lengths.clone());
        if root.is_dir() {
            notes.favourites.retain(|key| root.join(key).is_file());
        }
        if whole {
            notes.lengths.retain(|key, _| clips.iter().any(|(listed, _)| *listed == key.as_str()));
        }
        let unmeasured = clips.iter().filter(|(key, _)| !lengths.contains_key(*key));
        for (key, path) in unmeasured.take(MEASURED_PER_LISTING) {
            notes.lengths.insert(key.to_string(), clip_length(path).unwrap_or(0));
        }
        let saved = [
            (notes.favourites.len() != favourites).then(|| write_note(root, FAVOURITES, &json!(notes.favourites))),
            (notes.lengths != lengths).then(|| write_note(root, LENGTHS, &json!(notes.lengths))),
        ];
        for failed in saved.into_iter().flatten().filter_map(Result::err) {
            log::warn!("capture: {failed}");
        }
        notes
    }

    // Tells whether the capture with this key is a favourite.
    fn favourite(&self, key: &str) -> bool {
        self.favourites.contains(key)
    }

    // Returns the clip's length in milliseconds, or nothing when it is unknown or unmeasurable.
    fn length(&self, key: &str) -> Option<u64> {
        self.lengths.get(key).copied().filter(|ms| *ms > 0)
    }
}

// ------------ Favourites ------------
// Marking or unmarking captures as favourites, by the paths the listing gave, and forgetting a deleted capture.

// Adds or removes the keys from the favourites, writing only when something changed.
fn mark(root: &Path, keys: &[String], on: bool) -> Result<(), String> {
    let _held = WRITING.lock();
    let mut favourites = read_favourites(root);
    let before = favourites.clone();
    for key in keys {
        if on {
            favourites.insert(key.clone());
        } else {
            favourites.remove(key);
        }
    }
    if favourites == before {
        return Ok(());
    }
    write_note(root, FAVOURITES, &json!(favourites))
}

// Marks or unmarks the given captures as favourites, ignoring paths outside the captures folder.
pub(in crate::backend) async fn set_favourite(app: &App, args: &[Value]) -> Result<Value, String> {
    let root = crate::backend::overlay::capture_dir(app);
    let given = args.first().and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
    let keys: Vec<String> = given
        .filter(|path| capture_kind(Path::new(path)).is_some())
        .filter_map(|path| key(&root, Path::new(path)))
        .collect();
    if keys.is_empty() {
        return Ok(err_response("Those captures are not in the captures folder."));
    }
    let on = args.get(1).and_then(Value::as_bool).unwrap_or(true);
    let marked = host::spawn_blocking(move || mark(&root, &keys, on))
        .await
        .map_err(|e| format!("the favourite task failed: {e}"))?;
    Ok(marked.map_or_else(err_response, |()| ok_response()))
}

// Forgets a deleted capture's favourite mark and clip length.
fn forget(root: &Path, path: &Path) {
    let Some(key) = key(root, path) else {
        return;
    };
    let _held = WRITING.lock();
    let mut favourites = read_favourites(root);
    let mut lengths = read_lengths(root);
    let saved = [
        favourites.remove(&key).then(|| write_note(root, FAVOURITES, &json!(favourites))),
        lengths.remove(&key).is_some().then(|| write_note(root, LENGTHS, &json!(lengths))),
    ];
    for failed in saved.into_iter().flatten().filter_map(Result::err) {
        log::warn!("capture: {failed}");
    }
}

// ------------ Clip Lengths ------------
// A clip's length is read from its MP4 movie header: the top-level boxes are walked to `moov`, then its children to
// `mvhd`, whose duration over its timescale gives the milliseconds (in either header version).

// Finds the MP4 box of the given kind between two offsets and returns where its body starts and ends.
fn find_box(file: &mut std::fs::File, mut at: u64, end: u64, kind: &[u8; 4]) -> Option<(u64, u64)> {
    for _ in 0..BOX_STEPS {
        if at.checked_add(8)? > end {
            return None;
        }
        file.seek(SeekFrom::Start(at)).ok()?;
        let mut head = [0u8; 8];
        file.read_exact(&mut head).ok()?;
        let (size, header) = match u32::from_be_bytes([head[0], head[1], head[2], head[3]]) {
            0 => (end - at, 8),
            1 => {
                let mut large = [0u8; 8];
                file.read_exact(&mut large).ok()?;
                (u64::from_be_bytes(large), 16)
            }
            size => (u64::from(size), 8),
        };
        if size < header {
            return None;
        }
        if &head[4..] == kind {
            return Some((at + header, at.saturating_add(size).min(end)));
        }
        at = at.checked_add(size)?;
    }
    None
}

// Reads the duration in milliseconds from a movie header in either version, or nothing on a zero scale.
fn movie_length(header: &[u8]) -> Option<u64> {
    let word = |at: usize| header.get(at..at + 4).and_then(|bytes| bytes.try_into().ok()).map(u32::from_be_bytes);
    let (scale, duration) = match header.first()? {
        1 => {
            let long = header.get(24..32).and_then(|bytes| bytes.try_into().ok()).map(u64::from_be_bytes)?;
            (word(20)?, long)
        }
        _ => (word(12)?, u64::from(word(16)?)),
    };
    (scale > 0).then(|| duration.saturating_mul(1000) / u64::from(scale))
}

// Reads a clip's length in milliseconds from its MP4 movie header, or nothing when it has none.
fn clip_length(path: &Path) -> Option<u64> {
    let mut file = std::fs::File::open(path).ok()?;
    let end = file.metadata().ok()?.len();
    let (moov, moov_end) = find_box(&mut file, 0, end, b"moov")?;
    let (mvhd, mvhd_end) = find_box(&mut file, moov, moov_end, b"mvhd")?;
    file.seek(SeekFrom::Start(mvhd)).ok()?;
    let mut header = vec![0u8; (mvhd_end - mvhd).min(32) as usize];
    file.read_exact(&mut header).ok()?;
    movie_length(&header)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Copying Captures Tests ------------
    // The file list's header and double ending, and a picture's rows bottom-up in BGR and padded. The real clipboard is
    // the user's, so no test touches it.

    #[test]
    fn the_file_list_is_wide_and_ends_twice() {
        let list = drop_list(&[r"C:\a.png".to_string(), "b".to_string()]);
        assert_eq!(&list[..4], &20u32.to_le_bytes());
        assert_eq!(&list[16..20], &1i32.to_le_bytes());
        let units: Vec<u16> = list[20..].chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
        let want: Vec<u16> = r"C:\a.png".encode_utf16().chain([0]).chain("b".encode_utf16()).chain([0, 0]).collect();
        assert_eq!(units, want);
    }

    #[test]
    fn a_picture_is_bottom_up_bgr_with_padded_rows() {
        let mut image = image::RgbImage::new(1, 2);
        image.put_pixel(0, 0, image::Rgb([1, 2, 3]));
        image.put_pixel(0, 1, image::Rgb([4, 5, 6]));
        let out = dib(&image);
        assert_eq!(&out[..4], &40u32.to_le_bytes());
        assert_eq!((&out[4..8], &out[8..12]), (&1i32.to_le_bytes()[..], &2i32.to_le_bytes()[..]));
        assert_eq!(&out[14..16], &24u16.to_le_bytes());
        assert_eq!(&out[40..], &[6, 5, 4, 0, 3, 2, 1, 0]);
    }

    // ------------ Capture Notes Tests ------------
    // Keys under the folder, the movie header in both versions and inside a written clip, and favourites and lengths
    // saved, pruned and forgotten.

    fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn header_v0(scale: u32, duration: u32) -> Vec<u8> {
        let mut body = vec![0u8; 12];
        body.extend(scale.to_be_bytes());
        body.extend(duration.to_be_bytes());
        body.resize(100, 0);
        body
    }

    fn temp() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-notes-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("Game")).unwrap();
        dir
    }

    #[test]
    fn a_key_is_the_path_under_the_folder_and_nothing_outside_it() {
        let root = Path::new(r"C:\caps");
        assert_eq!(key(root, Path::new(r"C:\caps\Wuthering Waves\a.png")).as_deref(), Some(r"Wuthering Waves\a.png"));
        assert_eq!(key(root, Path::new(r"C:\caps/b.mp4")).as_deref(), Some("b.mp4"));
        assert_eq!(key(root, Path::new(r"C:\other\a.png")), None);
        assert_eq!(key(root, Path::new(r"C:\caps\..\a.png")), None);
        assert_eq!(key(root, root), None);
    }

    #[test]
    fn the_movie_header_gives_milliseconds_in_either_version() {
        assert_eq!(movie_length(&header_v0(1000, 42_500)), Some(42_500));
        assert_eq!(movie_length(&header_v0(90_000, 90_000 * 78)), Some(78_000));
        assert_eq!(movie_length(&header_v0(0, 10)), None);
        let mut long = vec![1u8, 0, 0, 0];
        long.extend([0u8; 16]);
        long.extend(600u32.to_be_bytes());
        long.extend((600u64 * 27).to_be_bytes());
        assert_eq!(movie_length(&long), Some(27_000));
        assert_eq!(movie_length(&[0u8; 8]), None);
    }

    #[test]
    fn a_clip_is_measured_past_its_media_data() {
        let dir = temp();
        let clip = dir.join("Game").join("a.mp4");
        let mut bytes = boxed(b"ftyp", b"isom");
        bytes.extend(boxed(b"mdat", &[7u8; 4096]));
        bytes.extend(boxed(b"moov", &boxed(b"mvhd", &header_v0(1000, 61_000))));
        std::fs::write(&clip, bytes).unwrap();
        let bare = dir.join("Game").join("b.mp4");
        std::fs::write(&bare, boxed(b"mdat", b"no movie")).unwrap();
        let (measured, missing) = (clip_length(&clip), clip_length(&bare));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((measured, missing), (Some(61_000), None));
    }

    #[test]
    fn favourites_and_lengths_are_saved_pruned_and_forgotten() {
        let dir = temp();
        let (shot, clip) = (dir.join("Game").join("a.png"), dir.join("Game").join("b.mp4"));
        std::fs::write(&shot, b"x").unwrap();
        std::fs::write(&clip, b"x").unwrap();
        let (shot_key, clip_key) = (key(&dir, &shot).unwrap(), key(&dir, &clip).unwrap());
        mark(&dir, &[shot_key.clone(), clip_key.clone(), r"Game\gone.png".to_string()], true).unwrap();
        let listed = Notes::listed(&dir, &[(clip_key.as_str(), clip.as_path())], true);
        let (kept, measured) = (listed.favourite(&shot_key) && listed.favourite(&clip_key), listed.lengths.clone());
        let pruned = !listed.favourite(r"Game\gone.png");
        mark(&dir, &[clip_key.clone()], false).unwrap();
        forget(&dir, &shot);
        let after = Notes::listed(&dir, &[], true);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(kept && pruned);
        assert_eq!(measured, BTreeMap::from([(clip_key.clone(), 0)]));
        assert!(after.favourites.is_empty() && after.lengths.is_empty());
        assert_eq!(listed.length(&clip_key), None);
    }
}

#[cfg(test)]
mod capture_tests {
    use super::{
        backfill_target, capture_thumb, game_id_of, lexically_local_to, locate_capture, name_prefix, newest_first,
        taken_at_from_name, taken_at_ms, thumb_size, walk_captures, THUMB_WIDTH, *,
    };

    // ------------ Capture Tests ------------
    // Covers capture names, thumbnails, sorting and what counts as a missing capture.

    #[test]
    fn share_paths_are_refused_unless_the_capture_folder_is_on_that_share() {
        let local = Path::new(r"C:\Users\me\Pictures\Peebify");
        assert!(lexically_local_to(local, r"C:\Users\me\Pictures\Peebify\a.png"));
        assert!(!lexically_local_to(local, r"\\attacker\share\Peebify\a.png"));
        assert!(!lexically_local_to(local, r"//attacker/share/a.png"));
        let share = Path::new(r"\\nas\captures");
        assert!(lexically_local_to(share, r"\\NAS\captures\wuwa\a.png"));
        assert!(!lexically_local_to(share, r"\\nas\capturesX\a.png"));
        assert!(!lexically_local_to(share, r"\\other\captures\a.png"));
    }

    fn region(x: u32, y: u32, width: u32, height: u32) -> Region {
        Region {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn visible_region_crops_to_the_client_area() {
        assert_eq!(
            visible_region(Some(region(8, 31, 1280, 720)), 1296, 759),
            region(8, 31, 1280, 720)
        );
    }

    #[test]
    fn visible_region_clamps_to_the_frame() {
        assert_eq!(
            visible_region(Some(region(8, 31, 1920, 1080)), 1296, 759),
            region(8, 31, 1288, 728)
        );
    }

    #[test]
    fn visible_region_falls_back_to_the_whole_frame() {
        assert_eq!(visible_region(None, 1920, 1080), region(0, 0, 1920, 1080));
        assert_eq!(
            visible_region(Some(region(2000, 0, 100, 100)), 1920, 1080),
            region(0, 0, 1920, 1080)
        );
        assert_eq!(
            visible_region(Some(region(0, 0, 0, 1080)), 1920, 1080),
            region(0, 0, 1920, 1080)
        );
    }

    #[test]
    fn name_prefix_never_leaves_the_folder() {
        assert_eq!(name_prefix("wuwa"), "wuwa");
        assert_eq!(name_prefix(r"..\..\x"), ".._.._x");
        assert_eq!(name_prefix(r"C:\Windows\evil"), "C__Windows_evil");
        assert_eq!(name_prefix(""), crate::backend::library::game_profiles::DEFAULT_GAME_ID);
        assert!(!name_prefix("my game").contains(' '));
    }

    #[test]
    fn capture_paths_never_overwrite_and_still_parse() {
        let dir = std::env::temp_dir().join(format!("peebify-capture-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = capture_path(&dir, "wuwa", "png");
        std::fs::write(&first, b"x").unwrap();
        let second = capture_path(&dir, "wuwa", "png");
        std::fs::write(&second, b"x").unwrap();
        let third = capture_path(&dir, "wuwa", "png");
        let _ = std::fs::remove_dir_all(&dir);
        assert_ne!(first, second);
        assert_ne!(second, third);
        assert_ne!(first, third);
        for path in [&first, &second, &third] {
            let name = path.file_name().unwrap().to_str().unwrap();
            assert!(taken_at_from_name(name).is_some(), "{}", path.display());
            assert_eq!(game_id_of(path).as_deref(), Some("wuwa"));
        }
    }

    #[test]
    fn taken_at_parses_the_capture_filename_as_local_time() {
        use chrono::TimeZone;
        let expected = chrono::Local
            .with_ymd_and_hms(2026, 9, 17, 14, 3, 22)
            .single()
            .unwrap()
            .timestamp_millis();
        assert_eq!(taken_at_from_name("wuwa 2026-09-17 14-03-22.png"), Some(expected));
        assert_eq!(taken_at_from_name("wuwa 2026-09-17 14-03-22.mp4"), Some(expected));
        assert_eq!(taken_at_from_name("wuwa 2026-09-17 14-03-22 (2).png"), Some(expected));
        assert_eq!(taken_at_from_name("holiday.png"), None);
        assert_eq!(taken_at_from_name("wuwa notadate.png"), None);
    }

    #[test]
    fn clip_thumbnails_sit_in_the_hidden_folder_by_stem() {
        let root = Path::new(r"C:\caps");
        assert_eq!(
            thumb_path(root, Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.mp4")),
            root.join(THUMB_DIR).join("pending-wuwa 2026-01-01 10-00-00.jpg")
        );
    }

    #[test]
    fn screenshots_never_share_a_clip_thumbnail() {
        let root = Path::new(r"C:\caps");
        let clip = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.mp4");
        let shot = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.png");
        let jpeg = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.jpg");
        assert_eq!(capture_thumb(root, clip), Some(thumb_path(root, clip)));
        let shot_thumb = capture_thumb(root, shot).unwrap();
        assert_eq!(
            shot_thumb,
            root.join(THUMB_DIR).join("shot-wuwa 2026-01-01 10-00-00.png.jpg")
        );
        assert_ne!(Some(shot_thumb.clone()), capture_thumb(root, clip));
        assert_ne!(Some(shot_thumb), capture_thumb(root, jpeg));
        assert_eq!(capture_thumb(root, Path::new(r"C:\caps\notes.txt")), None);
    }

    #[test]
    fn the_backfill_picks_up_captures_without_a_thumbnail() {
        let root = Path::new(r"C:\caps");
        let clip = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.mp4");
        let shot = Path::new(r"C:\caps\Wuthering Waves\wuwa 2026-01-01 10-00-00.png");
        assert_eq!(backfill_target(root, clip, false), Some(thumb_path(root, clip)));
        assert_eq!(backfill_target(root, clip, true), None);
        assert_eq!(backfill_target(root, shot, false), Some(screenshot_thumb(root, shot)));
        assert_eq!(backfill_target(root, shot, true), None);
        assert_eq!(backfill_target(root, Path::new(r"C:\caps\a.webp"), false), None);
        assert_eq!(backfill_target(root, Path::new(r"C:\caps\notes.txt"), false), None);
    }

    #[test]
    fn a_frame_with_too_few_pixels_is_refused() {
        let short = Frame {
            width: 2,
            height: 2,
            bgra: vec![0; 8],
        };
        assert!(frame_to_rgb(short).is_err());
    }

    #[test]
    fn thumbnails_shrink_to_the_tile_width_and_keep_the_shape() {
        assert_eq!(thumb_size(3840, 2160), (THUMB_WIDTH, 180));
        assert_eq!(thumb_size(200, 100), (200, 100));
        assert_eq!(thumb_size(100_000, 1), (THUMB_WIDTH, 1));

        let dir = std::env::temp_dir().join(format!("peebify-thumb-{}", uuid::Uuid::new_v4()));
        let dest = dir.join(THUMB_DIR).join("shot-a.png.jpg");
        let image = image::RgbImage::from_pixel(640, 360, image::Rgb([200, 10, 10]));
        write_thumbnail(&image, &dest).unwrap();
        let written = image::open(&dest).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!((written.width(), written.height()), (THUMB_WIDTH, 180));
    }

    #[test]
    fn captures_removed_outside_peebify_are_missing_not_outside() {
        let base = std::env::temp_dir().join(format!("peebify-locate-{}", uuid::Uuid::new_v4()));
        let root = base.join("caps");
        std::fs::create_dir_all(root.join("Game")).unwrap();
        std::fs::create_dir_all(base.join("elsewhere")).unwrap();
        let present = root.join("Game").join("a.png");
        std::fs::write(&present, b"x").unwrap();
        let canonical_root = root.canonicalize().unwrap();
        let canonical_present = present.canonicalize().unwrap();

        let here = locate_capture(&canonical_root, &present);
        let gone = locate_capture(&canonical_root, &root.join("Game").join("b.png"));
        let gone_folder = locate_capture(&canonical_root, &root.join("Old").join("c.mp4"));
        let outside = locate_capture(&canonical_root, &base.join("elsewhere").join("d.png"));
        let escaping = locate_capture(
            &canonical_root,
            &root.join("Game").join("..").join("..").join("elsewhere").join("e.png"),
        );
        let not_capture = locate_capture(&canonical_root, &root.join("Game").join("notes.txt"));
        let _ = std::fs::remove_dir_all(&base);

        assert_eq!(here, Some(Located::Present(canonical_present)));
        assert!(matches!(gone, Some(Located::Missing(p)) if p.ends_with(r"Game\b.png")));
        assert!(matches!(gone_folder, Some(Located::Missing(p)) if p.ends_with(r"Old\c.mp4")));
        assert_eq!(outside, None);
        assert_eq!(escaping, None);
        assert_eq!(not_capture, None);
    }

    #[test]
    fn access_denied_saves_explain_the_blocked_folder() {
        let folder = Path::new(r"C:\Users\me\Videos\Peebify\Wuthering Waves");
        let denied = std::io::Error::from_raw_os_error(5);
        let message = save_error("Could not create the captures folder", folder, &denied);
        assert!(message.contains(r"C:\Users\me\Videos\Peebify\Wuthering Waves"));
        assert!(message.contains("Controlled folder access"));

        let full = std::io::Error::from_raw_os_error(112);
        let other = save_error("Could not create the captures folder", folder, &full);
        assert!(other.starts_with("Could not create the captures folder"));
        assert!(!other.contains("Controlled folder access"));
    }

    #[test]
    fn listing_sorts_by_the_name_stamp_before_the_modified_time() {
        let restored = std::time::SystemTime::now();
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        let named = PathBuf::from(r"C:\caps\wuwa 2026-01-01 10-00-00.png");
        let newer_name = PathBuf::from(r"C:\caps\wuwa 2026-02-01 10-00-00.png");
        let unnamed = PathBuf::from(r"C:\caps\holiday.png");
        let listed = newest_first(
            vec![
                (restored, named.clone(), 1, false),
                (old, unnamed.clone(), 1, false),
                (old, newer_name.clone(), 1, false),
            ],
            2,
        );
        let order: Vec<&PathBuf> = listed.iter().map(|(_, path, _, _)| path).collect();
        assert_eq!(order, vec![&newer_name, &named]);
        assert_eq!(
            listed[1].0,
            taken_at_from_name("wuwa 2026-01-01 10-00-00.png").unwrap()
        );
        assert_eq!(taken_at_ms(&unnamed, old), 1_000_000);
    }

    #[test]
    fn walking_uses_the_capture_extension_table() {
        let dir = std::env::temp_dir().join(format!("peebify-walk-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("Game")).unwrap();
        for name in ["a.webp", "b.webm", "c.png", "d.txt"] {
            std::fs::write(dir.join("Game").join(name), b"x").unwrap();
        }
        let mut found: Vec<(String, bool)> = walk_captures(&dir)
            .into_iter()
            .map(|(_, path, _, clip)| {
                (path.file_name().unwrap().to_string_lossy().to_string(), clip)
            })
            .collect();
        let _ = std::fs::remove_dir_all(&dir);
        found.sort();
        assert_eq!(
            found,
            vec![
                ("a.webp".to_string(), false),
                ("b.webm".to_string(), true),
                ("c.png".to_string(), false),
            ]
        );
    }
}
