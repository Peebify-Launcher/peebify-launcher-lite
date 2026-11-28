// ------------ Media Foundation Loader ------------
// Loads Media Foundation by hand so the launcher still starts on Windows setups that
// do not have it. Recording just reports itself as unavailable there.

use super::*;
use std::sync::OnceLock;
use windows::core::{GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::HMODULE as WHMODULE;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

type StartupFn = unsafe extern "system" fn(u32, u32) -> HRESULT;
type ShutdownFn = unsafe extern "system" fn() -> HRESULT;
type CreateAttributesFn =
    unsafe extern "system" fn(*mut *mut core::ffi::c_void, u32) -> HRESULT;
type CreateMediaTypeFn = unsafe extern "system" fn(*mut *mut core::ffi::c_void) -> HRESULT;
type CreateSampleFn = unsafe extern "system" fn(*mut *mut core::ffi::c_void) -> HRESULT;
type CreateMemoryBufferFn =
    unsafe extern "system" fn(u32, *mut *mut core::ffi::c_void) -> HRESULT;
type CreateDxgiManagerFn =
    unsafe extern "system" fn(*mut u32, *mut *mut core::ffi::c_void) -> HRESULT;
type CreateDxgiSurfaceBufferFn = unsafe extern "system" fn(
    *const GUID,
    *mut core::ffi::c_void,
    u32,
    i32,
    *mut *mut core::ffi::c_void,
) -> HRESULT;
type CreateSinkWriterFn = unsafe extern "system" fn(
    PCWSTR,
    *mut core::ffi::c_void,
    *mut core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> HRESULT;
type CreateSourceReaderFn = unsafe extern "system" fn(
    PCWSTR,
    *mut core::ffi::c_void,
    *mut *mut core::ffi::c_void,
) -> HRESULT;

struct Api {
    startup: StartupFn,
    shutdown: ShutdownFn,
    create_attributes: CreateAttributesFn,
    create_media_type: CreateMediaTypeFn,
    create_sample: CreateSampleFn,
    create_memory_buffer: CreateMemoryBufferFn,
    create_dxgi_manager: CreateDxgiManagerFn,
    create_dxgi_surface_buffer: CreateDxgiSurfaceBufferFn,
    create_sink_writer: CreateSinkWriterFn,
    create_source_reader: CreateSourceReaderFn,
}

unsafe impl Send for Api {}
unsafe impl Sync for Api {}

macro_rules! sym {
    ($module:expr, $name:literal, $ty:ty) => {
        std::mem::transmute::<*const core::ffi::c_void, $ty>(proc($module, $name)?)
    };
}

// Loads the Media Foundation libraries once, giving nothing when they are missing.
fn api() -> Option<&'static Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let plat = load("mfplat.dll")?;
        let rw = load("mfreadwrite.dll")?;
        Some(Api {
            startup: sym!(plat, b"MFStartup\0", StartupFn),
            shutdown: sym!(plat, b"MFShutdown\0", ShutdownFn),
            create_attributes: sym!(plat, b"MFCreateAttributes\0", CreateAttributesFn),
            create_media_type: sym!(plat, b"MFCreateMediaType\0", CreateMediaTypeFn),
            create_sample: sym!(plat, b"MFCreateSample\0", CreateSampleFn),
            create_memory_buffer: sym!(plat, b"MFCreateMemoryBuffer\0", CreateMemoryBufferFn),
            create_dxgi_manager: sym!(
                plat,
                b"MFCreateDXGIDeviceManager\0",
                CreateDxgiManagerFn
            ),
            create_dxgi_surface_buffer: sym!(
                plat,
                b"MFCreateDXGISurfaceBuffer\0",
                CreateDxgiSurfaceBufferFn
            ),
            create_sink_writer: sym!(rw, b"MFCreateSinkWriterFromURL\0", CreateSinkWriterFn),
            create_source_reader: sym!(
                rw,
                b"MFCreateSourceReaderFromURL\0",
                CreateSourceReaderFn
            ),
        })
    })
    .as_ref()
}

// Loads a system library by name, or nothing when it is absent.
unsafe fn load(name: &str) -> Option<WHMODULE> {
    let wide = peebify_helpers::common::wide(name);
    LoadLibraryW(PCWSTR(wide.as_ptr()))
        .ok()
        .filter(|m| !m.is_invalid())
}

// Looks up a function in a loaded library, or nothing when it is absent.
unsafe fn proc(module: WHMODULE, name: &[u8]) -> Option<*const core::ffi::c_void> {
    GetProcAddress(module, windows::core::PCSTR(name.as_ptr())).map(|p| p as *const _)
}

// Tells whether Media Foundation could be loaded.
pub fn ready() -> bool {
    api().is_some()
}

// Returns the message shown when Media Foundation is missing.
fn missing() -> String {
    "Recording is not available on this machine because Windows Media Foundation is missing."
        .to_string()
}

// Starts Media Foundation, failing with a clear message when it is missing.
pub unsafe fn start_up() -> Result<(), String> {
    const MF_VERSION: u32 = 0x0002_0070;
    const MFSTARTUP_NOSOCKET: u32 = 1;
    let api = api().ok_or_else(missing)?;
    (api.startup)(MF_VERSION, MFSTARTUP_NOSOCKET)
        .ok()
        .map_err(|e| format!("{e}"))
}

// Shuts Media Foundation down, doing nothing when it was never loaded.
pub unsafe fn shut_down() {
    if let Some(api) = api() {
        let _ = (api.shutdown)();
    }
}

// Calls a Media Foundation creator and wraps the object it returns.
unsafe fn out<T: windows::core::Interface>(
    call: impl FnOnce(&Api, *mut *mut core::ffi::c_void) -> HRESULT,
) -> Result<T, String> {
    let api = api().ok_or_else(missing)?;
    let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
    call(api, &mut raw).ok().map_err(|e| e.to_string())?;
    if raw.is_null() {
        return Err("Media Foundation returned nothing".to_string());
    }
    Ok(T::from_raw(raw))
}

// Creates an attribute store with room for the given count.
pub fn create_attributes(
    count: u32,
) -> Result<windows::Win32::Media::MediaFoundation::IMFAttributes, String> {
    unsafe { out(|api, p| (api.create_attributes)(p, count)) }
}

// Creates an empty media type.
pub fn create_media_type() -> Result<IMFMediaType, String> {
    unsafe { out(|api, p| (api.create_media_type)(p)) }
}

// Creates an empty media sample.
pub fn create_sample() -> Result<IMFSample, String> {
    unsafe { out(|api, p| (api.create_sample)(p)) }
}

// Creates a memory buffer of the given length.
pub fn create_memory_buffer(len: u32) -> Result<IMFMediaBuffer, String> {
    unsafe { out(|api, p| (api.create_memory_buffer)(len, p)) }
}

// Creates the device manager that shares the GPU with the encoder.
pub fn create_dxgi_device_manager(
    token: &mut u32,
    manager: &mut Option<IMFDXGIDeviceManager>,
) -> Result<(), String> {
    *manager = Some(unsafe { out(|api, p| (api.create_dxgi_manager)(token, p))? });
    Ok(())
}

// Wraps a GPU texture in a media buffer for the encoder.
pub fn create_dxgi_surface_buffer(
    iid: &GUID,
    surface: &ID3D11Texture2D,
    subresource: u32,
) -> Result<IMFMediaBuffer, String> {
    let raw = surface.as_raw();
    unsafe { out(|api, p| (api.create_dxgi_surface_buffer)(iid, raw, subresource, 0, p)) }
}

// Creates a sink writer that writes to the given file.
pub fn create_sink_writer(
    path: &[u16],
    attrs: &windows::Win32::Media::MediaFoundation::IMFAttributes,
) -> Result<IMFSinkWriter, String> {
    let attrs_raw = attrs.as_raw();
    unsafe {
        out(|api, p| {
            (api.create_sink_writer)(PCWSTR(path.as_ptr()), std::ptr::null_mut(), attrs_raw, p)
        })
    }
}

// Creates a source reader that reads the given file.
pub fn create_source_reader(path: &[u16], attrs: &IMFAttributes) -> Result<IMFSourceReader, String> {
    let attrs_raw = attrs.as_raw();
    unsafe { out(|api, p| (api.create_source_reader)(PCWSTR(path.as_ptr()), attrs_raw, p)) }
}
