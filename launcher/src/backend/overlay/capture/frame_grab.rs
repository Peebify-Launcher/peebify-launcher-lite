// ------------ Window Frame Grab ------------
// Sets up Direct3D and grabs a single frame from the game window, cropped to the visible game area. The recorder
// uses the same device and capture item setup.

use windows::core::Interface;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

use super::{is_supported, FRAME_POOL_DEPTH, FRAME_TIMEOUT_MS};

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
    let client = super::super::client_rect(hwnd.0)?;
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
    if super::super::is_exclusive_fullscreen(hwnd.0) {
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
