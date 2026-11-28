// ------------ Decoding ------------
// Decodes images on worker threads: PNG and JPEG through WIC, WebP in Rust, video stills via Media Foundation.
// Each picture and every frame of an animated one is fitted and filtered, and one message wakes the UI thread.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use image_webp::WebPDecoder;
use windows::core::{Error, Interface, Result, GUID, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory2, GUID_WICPixelFormat32bppPBGRA, IWICBitmapSource, IWICBitmapSourceTransform,
    IWICImagingFactory, IWICPixelFormatInfo, WICBitmapDitherTypeNone, WICBitmapPaletteTypeMedianCut,
    WICBitmapTransformRotate0, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Media::MediaFoundation::{
    IMF2DBuffer, IMFAttributes, IMFMediaType, IMFSample, IMFSourceReader, MFMediaType_Video, MFVideoArea,
    MFVideoFormat_RGB32, MFSTARTUP_LITE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_SOURCE_READERF_ENDOFSTREAM, MF_SOURCE_READERF_ERROR,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_VIDEO_STREAM,
    MF_VERSION,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};

use crate::image::animated::{self, Reel};
use crate::image::{Fit, ImageLook, Key, Source};
use crate::thread::{find_function, lock};

const WORKERS: usize = 4;
const LARGEST_FILE: u64 = 64 * 1024 * 1024;
pub(crate) const LARGEST_AREA: u64 = 64 * 1024 * 1024;
const SAMPLES_READ: usize = 600;
const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];
const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

type Outcome<T> = std::result::Result<T, String>;
type Wake = Box<dyn Fn() + Send + Sync>;
type Run = fn(&mut Option<IWICImagingFactory>, Job) -> Done;
pub(crate) type Decoded = (Pixels, (u32, u32), Option<Reel>);

// ------------ What A Worker Is Asked ------------
// A job names its cache key, its source and its box in physical px: size, fit, crop zoom and CSS filters.
// A finished job hands back premultiplied BGRA and the natural size, with an animated picture's other frames.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Filters {
    pub gray: bool,
    pub saturate: f32,
    pub blur: f32,
    pub dim: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Want {
    pub area: (u32, u32),
    pub fit: Fit,
    pub zoom: f32,
    pub filters: Filters,
    pub thumb: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct Job {
    pub key: Key,
    pub source: Source,
    pub want: Want,
    pub idle: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Pixels {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

#[derive(Debug)]
pub(crate) struct Done {
    pub key: Key,
    pub natural: Option<(u32, u32)>,
    pub pixels: Option<Pixels>,
    pub reel: Option<Reel>,
}

// ------------ Fitting ------------
// The shown size follows CSS object-fit, then the crop's zoom, and the decoded size never exceeds the image.
// It sits by object-position, then the account crop about the box's middle, then the mirror, rounded to px.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Spot {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub flip: bool,
}

// Returns where an image sits in its box and its shown size in physical px, after the crop and mirror.
pub(crate) fn spot(natural: (u32, u32), area: (i32, i32), look: &ImageLook) -> Spot {
    let (wide, tall) = (area.0.max(0) as f32, area.1.max(0) as f32);
    let (mut w, mut h) = shown_size(natural, (wide, tall), look.fit, 1.0);
    let (mut x, mut y) = ((wide - w) * look.at.0, (tall - h) * look.at.1);
    if let Some((across, down, _)) = look.crop {
        let (zoom, middle) = (look.zoom(), (wide / 2.0, tall / 2.0));
        x = middle.0 + (x - middle.0) * zoom + across * wide;
        y = middle.1 + (y - middle.1) * zoom + down * tall;
        (w, h) = (w * zoom, h * zoom);
    }
    if look.mirror {
        x = wide - (x + w);
    }
    let (left, top) = (x.round(), y.round());
    Spot { x: left, y: top, w: (x + w).round() - left, h: (y + h).round() - top, flip: look.mirror }
}

// Returns the size an image shows at in its area under its object-fit, times the zoom.
pub(crate) fn shown_size(natural: (u32, u32), area: (f32, f32), fit: Fit, zoom: f32) -> (f32, f32) {
    let (wide, tall) = (natural.0.max(1) as f32, natural.1.max(1) as f32);
    let (across, down) = (area.0 / wide, area.1 / tall);
    let (x, y) = match fit {
        Fit::Cover => (across.max(down), across.max(down)),
        Fit::Contain => (across.min(down), across.min(down)),
        Fit::Fill => (across, down),
    };
    (wide * x * zoom, tall * y * zoom)
}

// Returns the size to decode at, the shown size but never larger than the image itself.
pub(crate) fn decoded_size(natural: (u32, u32), want: &Want) -> (u32, u32) {
    let area = (want.area.0 as f32, want.area.1 as f32);
    let (wide, tall) = shown_size(natural, area, want.fit, want.zoom);
    let side = |shown: f32, own: u32| (shown.min(own as f32).round() as u32).clamp(1, own.max(1));
    (side(wide, natural.0), side(tall, natural.1))
}

// ------------ Filters ------------
// CSS grayscale, saturate and brightness as one colour matrix, and blur as three box passes that read transparent
// past the edges, all on premultiplied pixels. Every use on the pages is static, so nothing here animates.

// Returns the CSS saturate colour matrix for an amount, never below zero.
pub(crate) fn saturation(amount: f32) -> [[f32; 3]; 3] {
    let s = amount.max(0.0);
    [
        [0.213 + 0.787 * s, 0.715 - 0.715 * s, 0.072 - 0.072 * s],
        [0.213 - 0.213 * s, 0.715 + 0.285 * s, 0.072 - 0.072 * s],
        [0.213 - 0.213 * s, 0.715 - 0.715 * s, 0.072 + 0.928 * s],
    ]
}

// Returns one colour matrix for grayscale, saturate and dimming, or nothing when none applies.
fn matrix(filters: &Filters) -> Option<[[f32; 3]; 3]> {
    let bright = (1.0 - filters.dim).clamp(0.0, 1.0);
    let rows = match (filters.gray, filters.saturate != 1.0) {
        (true, _) => [LUMA; 3],
        (false, true) => saturation(filters.saturate),
        (false, false) if bright != 1.0 => saturation(1.0),
        (false, false) => return None,
    };
    Some(rows.map(|row| row.map(|weight| weight * bright)))
}

// Applies a colour matrix to premultiplied BGRA pixels, keeping each channel within its alpha.
fn tint(data: &mut [u8], rows: [[f32; 3]; 3]) {
    for pixel in data.chunks_exact_mut(4) {
        let alpha = f32::from(pixel[3]);
        let (r, g, b) = (f32::from(pixel[2]), f32::from(pixel[1]), f32::from(pixel[0]));
        let out = |row: [f32; 3]| (row[0] * r + row[1] * g + row[2] * b).round().clamp(0.0, alpha) as u8;
        (pixel[2], pixel[1], pixel[0]) = (out(rows[0]), out(rows[1]), out(rows[2]));
    }
}

// Returns the three box blur radii that approximate a Gaussian of this sigma, zeros below half a pixel.
pub(crate) fn radii(sigma: f32) -> [usize; 3] {
    if sigma < 0.5 {
        return [0; 3];
    }
    let passes = 3.0f32;
    let ideal = (12.0 * sigma * sigma / passes + 1.0).sqrt();
    let mut low = ideal.floor() as i64;
    if low % 2 == 0 {
        low -= 1;
    }
    let low = low.max(1);
    let lower = low as f32;
    let small = ((12.0 * sigma * sigma - passes * lower * lower - 4.0 * passes * lower - 3.0 * passes)
        / (-4.0 * lower - 4.0))
        .round();
    [0.0f32, 1.0, 2.0].map(|pass| {
        let size = if pass < small { low } else { low + 2 };
        ((size - 1) / 2) as usize
    })
}

// Runs one box blur pass along a row or column, reading transparent past the edges.
fn smear(data: &mut [u8], start: usize, step: usize, length: usize, radius: usize, line: &mut Vec<[u32; 4]>) {
    line.clear();
    for at in 0..length {
        let i = (start + at * step) * 4;
        line.push([data[i], data[i + 1], data[i + 2], data[i + 3]].map(u32::from));
    }
    let width = (2 * radius + 1) as u32;
    let mut sum = [0u32; 4];
    for pixel in line.iter().take(radius + 1) {
        for (total, value) in sum.iter_mut().zip(pixel) {
            *total += value;
        }
    }
    for at in 0..length {
        let i = (start + at * step) * 4;
        for (channel, total) in sum.iter().enumerate() {
            data[i + channel] = ((total + width / 2) / width).min(255) as u8;
        }
        if let Some(entering) = line.get(at + radius + 1) {
            for (total, value) in sum.iter_mut().zip(entering) {
                *total += value;
            }
        }
        if at >= radius {
            for (total, value) in sum.iter_mut().zip(&line[at - radius]) {
                *total -= value;
            }
        }
    }
}

// Blurs pixels with three box passes over every row and then every column.
fn blur(pixels: &mut Pixels, sigma: f32) {
    let (wide, tall) = (pixels.w as usize, pixels.h as usize);
    let mut line = Vec::with_capacity(wide.max(tall));
    for radius in radii(sigma).into_iter().filter(|radius| *radius > 0) {
        for row in 0..tall {
            smear(&mut pixels.data, row * wide, 1, wide, radius, &mut line);
        }
        for column in 0..wide {
            smear(&mut pixels.data, column, wide, tall, radius, &mut line);
        }
    }
}

// Applies the colour filters and the blur, scaling the blur from shown px to decoded px.
pub(crate) fn filter(pixels: &mut Pixels, filters: &Filters, shown_width: f32) {
    if let Some(rows) = matrix(filters) {
        tint(&mut pixels.data, rows);
    }
    if filters.blur > 0.0 && shown_width > 0.0 {
        blur(pixels, filters.blur * pixels.w as f32 / shown_width);
    }
}

// ------------ Formats ------------
// WebP is decoded in Rust, since Windows' own WebP codec is an optional Store package.
// Everything else goes to WIC, AVIF only where Windows' AV1 Video and HEIF Image extensions are installed.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    WebP,
    Avif,
    Other,
}

// Tells from the first bytes whether a file is WebP, AVIF or something else.
pub(crate) fn kind(bytes: &[u8]) -> Kind {
    match bytes.get(..12) {
        Some(head) if &head[..4] == b"RIFF" && &head[8..] == b"WEBP" => Kind::WebP,
        Some(head) if &head[4..8] == b"ftyp" && matches!(&head[8..], b"avif" | b"avis") => Kind::Avif,
        _ => Kind::Other,
    }
}

// Turns RGBA pixels into premultiplied BGRA in place.
pub(crate) fn premultiplied(mut rgba: Vec<u8>) -> Vec<u8> {
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        let times = |channel: u8| ((u32::from(channel) * alpha + 127) / 255) as u8;
        (pixel[0], pixel[1], pixel[2]) = (times(pixel[2]), times(pixel[1]), times(pixel[0]));
    }
    rgba
}

// Turns RGB pixels into opaque BGRA.
pub(crate) fn opaque(rgb: &[u8]) -> Vec<u8> {
    rgb.chunks_exact(3).flat_map(|pixel| [pixel[2], pixel[1], pixel[0], 255]).collect()
}

// Decodes a WebP into premultiplied BGRA, refusing one larger than the area limit.
pub(crate) fn webp(bytes: &[u8]) -> Outcome<Pixels> {
    let mut decoder = WebPDecoder::new(std::io::Cursor::new(bytes)).map_err(|error| error.to_string())?;
    let (w, h) = decoder.dimensions();
    if u64::from(w) * u64::from(h) > LARGEST_AREA {
        return Err(format!("a WebP of {w} x {h} is too large"));
    }
    let alpha = decoder.has_alpha();
    let size = decoder.output_buffer_size().ok_or("the WebP's size overflows")?;
    let mut buffer = vec![0; size];
    decoder.read_image(&mut buffer).map_err(|error| error.to_string())?;
    let data = if alpha { premultiplied(buffer) } else { opaque(&buffer) };
    Ok(Pixels { w, h, data })
}

// ------------ WIC ------------
// PNG and JPEG from memory to premultiplied BGRA at full size, then fitted to the decoded size as any other pixels.

// Returns the worker's WIC factory, made on first use and kept in its slot.
pub(crate) fn factory(slot: &mut Option<IWICImagingFactory>) -> Result<IWICImagingFactory> {
    if let Some(made) = slot {
        return Ok(made.clone());
    }
    let made: IWICImagingFactory = unsafe { CoCreateInstance(&CLSID_WICImagingFactory2, None, CLSCTX_INPROC_SERVER) }?;
    *slot = Some(made.clone());
    Ok(made)
}

// Returns a WIC bitmap's width and height.
pub(crate) fn size_of(source: &IWICBitmapSource) -> Result<(u32, u32)> {
    let (mut w, mut h) = (0, 0);
    unsafe { source.GetSize(&mut w, &mut h) }?;
    Ok((w, h))
}

// Wraps a WIC bitmap in a converter to the given pixel format.
pub(crate) fn converted(
    factory: &IWICImagingFactory,
    source: &IWICBitmapSource,
    format: &GUID,
) -> Result<IWICBitmapSource> {
    unsafe {
        let converter = factory.CreateFormatConverter()?;
        converter.Initialize(source, format, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeMedianCut)?;
        converter.cast()
    }
}

// Copies a WIC bitmap's pixels out as BGRA of the given size.
pub(crate) fn copied(source: &IWICBitmapSource, size: (u32, u32)) -> Result<Pixels> {
    let mut data = vec![0u8; size.0 as usize * size.1 as usize * 4];
    unsafe { source.CopyPixels(std::ptr::null(), size.0 * 4, &mut data) }?;
    Ok(Pixels { w: size.0, h: size.1, data })
}

// Decodes the first frame through WIC and fits it, reading a thumbnail's JPEG reduced when it can.
pub(crate) fn wic(factory: &IWICImagingFactory, bytes: &[u8], want: &Want) -> Result<(Pixels, (u32, u32))> {
    let frame: IWICBitmapSource = unsafe {
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?;
        decoder.GetFrame(0)?.cast()?
    };
    let own = size_of(&frame)?;
    if u64::from(own.0) * u64::from(own.1) > LARGEST_AREA {
        return Err(Error::from(E_INVALIDARG));
    }
    if want.thumb && jpeg(bytes) {
        if let Some(pixels) = scaled(factory, &frame, own, want) {
            return Ok((pixels, own));
        }
    }
    let full = copied(&converted(factory, &frame, &GUID_WICPixelFormat32bppPBGRA)?, own)?;
    Ok((resized(full, want), own))
}

// ------------ Thumbnails ------------
// A thumbnail's JPEG is decoded by WIC at the largest of 1/8, 1/4 and 1/2 of its size that is still twice the size
// it is decoded at, then fitted as any other pixels; any step that fails falls back to the whole picture.

// Tells whether the bytes start the way a JPEG does.
pub(crate) fn jpeg(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8, 0xFF])
}

// Returns the largest of 8, 4 and 2 that still leaves twice the target size, else 1.
pub(crate) fn reduction(own: (u32, u32), target: (u32, u32)) -> u32 {
    let fits = |by: u32| own.0 / by >= target.0.saturating_mul(2) && own.1 / by >= target.1.saturating_mul(2);
    [8, 4, 2].into_iter().find(|by| fits(*by)).unwrap_or(1)
}

// Decodes a JPEG at a reduced size through WIC's own scaling, or nothing so the caller reads it whole.
fn scaled(factory: &IWICImagingFactory, frame: &IWICBitmapSource, own: (u32, u32), want: &Want) -> Option<Pixels> {
    let target = decoded_size(own, want);
    let by = reduction(own, target);
    if by == 1 {
        return None;
    }
    let transform: IWICBitmapSourceTransform = frame.cast().ok()?;
    let (mut w, mut h) = (own.0.div_ceil(by), own.1.div_ceil(by));
    unsafe { transform.GetClosestSize(&mut w, &mut h) }.ok()?;
    if w < target.0 || h < target.1 || w >= own.0 || h >= own.1 {
        return None;
    }
    let mut format = GUID_WICPixelFormat32bppPBGRA;
    unsafe { transform.GetClosestPixelFormat(&mut format) }.ok()?;
    let info: IWICPixelFormatInfo = unsafe { factory.CreateComponentInfo(&format) }.ok()?.cast().ok()?;
    let bits = unsafe { info.GetBitsPerPixel() }.ok()?;
    let stride = (w * bits).div_ceil(32) * 4;
    let mut data = vec![0u8; stride as usize * h as usize];
    let rotate = WICBitmapTransformRotate0;
    unsafe { transform.CopyPixels(std::ptr::null(), w, h, &format, rotate, stride, &mut data) }.ok()?;
    let bitmap = unsafe { factory.CreateBitmapFromMemory(w, h, &format, stride, &data) }.ok()?;
    let pixels = copied(&converted(factory, &bitmap.cast().ok()?, &GUID_WICPixelFormat32bppPBGRA).ok()?, (w, h)).ok()?;
    Some(resized_to(pixels, target))
}

// ------------ Resizing ------------
// Premultiplied pixels fitted to the decoded size as Skia's medium filter does: 2x2 box halvings while the next half
// still covers the target, then one bilinear sample (each target pixel's centre mapped in, two taps per axis).

// Resamples pixels to a size with one bilinear tap pair per axis.
fn bilinear(source: &Pixels, to: (u32, u32)) -> Pixels {
    let (sw, sh) = (source.w as usize, source.h as usize);
    let (tw, th) = (to.0 as usize, to.1 as usize);
    let taps = |dst: usize, own: usize, out: usize| {
        let at = ((dst as f32 + 0.5) * own as f32 / out as f32 - 0.5).clamp(0.0, (own - 1) as f32);
        let low = at.floor() as usize;
        (low, (low + 1).min(own - 1), at - low as f32)
    };
    let columns: Vec<_> = (0..tw).map(|x| taps(x, sw, tw)).collect();
    let mut data = vec![0u8; tw * th * 4];
    for y in 0..th {
        let (top, bottom, fy) = taps(y, sh, th);
        for (x, &(left, right, fx)) in columns.iter().enumerate() {
            for channel in 0..4 {
                let at = |row: usize, column: usize| f32::from(source.data[(row * sw + column) * 4 + channel]);
                let upper = at(top, left) + (at(top, right) - at(top, left)) * fx;
                let lower = at(bottom, left) + (at(bottom, right) - at(bottom, left)) * fx;
                data[(y * tw + x) * 4 + channel] = (upper + (lower - upper) * fy).round() as u8;
            }
        }
    }
    Pixels { w: to.0, h: to.1, data }
}

// Fits pixels to the size the request decodes at.
pub(crate) fn resized(pixels: Pixels, want: &Want) -> Pixels {
    let to = decoded_size((pixels.w, pixels.h), want);
    resized_to(pixels, to)
}

// Fits pixels to a size by halving while that still covers it, then one bilinear pass.
pub(crate) fn resized_to(pixels: Pixels, to: (u32, u32)) -> Pixels {
    if to == (pixels.w, pixels.h) || pixels.w == 0 || pixels.h == 0 || to.0 == 0 || to.1 == 0 {
        return pixels;
    }
    let mut pixels = pixels;
    while pixels.w / 2 >= to.0 && pixels.h / 2 >= to.1 && pixels.w >= 2 && pixels.h >= 2 {
        pixels = halved(&pixels);
    }
    if (pixels.w, pixels.h) == to {
        return pixels;
    }
    bilinear(&pixels, to)
}

// Halves pixels both ways by averaging each 2x2 block.
fn halved(source: &Pixels) -> Pixels {
    let (w, h) = (source.w as usize / 2, source.h as usize / 2);
    let row = source.w as usize * 4;
    let mut data = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            for channel in 0..4 {
                let at = |dy: usize, dx: usize| u32::from(source.data[(2 * y + dy) * row + (2 * x + dx) * 4 + channel]);
                data[(y * w + x) * 4 + channel] = ((at(0, 0) + at(0, 1) + at(1, 0) + at(1, 1) + 2) / 4) as u8;
            }
        }
    }
    Pixels { w: w as u32, h: h as u32, data }
}

// ------------ Video Stills ------------
// One frame of a video file through a Media Foundation source reader that converts to RGB32, seeked to the asked
// time. The platform's functions are found at run time, so a Windows without Media Foundation loses stills only.

type Startup = unsafe extern "system" fn(u32, u32) -> HRESULT;
type CreateAttributes = unsafe extern "system" fn(*mut *mut c_void, u32) -> HRESULT;
type CreateMediaType = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type CreateReader = unsafe extern "system" fn(PCWSTR, *mut c_void, *mut *mut c_void) -> HRESULT;

struct Media {
    attributes: CreateAttributes,
    media_type: CreateMediaType,
    reader: CreateReader,
}

// Returns the Media Foundation functions, started once, or nothing where the platform lacks them.
fn media() -> Option<&'static Media> {
    static MEDIA: OnceLock<Option<Media>> = OnceLock::new();
    MEDIA
        .get_or_init(|| {
            let startup = find_function("mfplat.dll", "MFStartup")?;
            let attributes = find_function("mfplat.dll", "MFCreateAttributes")?;
            let media_type = find_function("mfplat.dll", "MFCreateMediaType")?;
            let reader = find_function("mfreadwrite.dll", "MFCreateSourceReaderFromURL")?;
            let started = unsafe { std::mem::transmute::<usize, Startup>(startup)(MF_VERSION, MFSTARTUP_LITE) };
            if let Err(error) = started.ok() {
                log::warn!("Media Foundation could not be started for video stills: {error}");
                return None;
            }
            Some(Media {
                attributes: unsafe { std::mem::transmute::<usize, CreateAttributes>(attributes) },
                media_type: unsafe { std::mem::transmute::<usize, CreateMediaType>(media_type) },
                reader: unsafe { std::mem::transmute::<usize, CreateReader>(reader) },
            })
        })
        .as_ref()
}

// Calls a creator function and wraps the raw pointer it fills as a COM interface.
fn made<T: Interface>(call: impl FnOnce(*mut *mut c_void) -> HRESULT) -> Result<T> {
    let mut raw = std::ptr::null_mut();
    call(&mut raw).ok()?;
    if raw.is_null() {
        return Err(Error::from(E_POINTER));
    }
    Ok(unsafe { T::from_raw(raw) })
}

// Opens a video file in a source reader that converts its first video stream to RGB32.
fn opened(media: &Media, path: &Path) -> Result<IMFSourceReader> {
    let attributes: IMFAttributes = made(|raw| unsafe { (media.attributes)(raw, 1) })?;
    unsafe { attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1) }?;
    let name = HSTRING::from(path.as_os_str());
    let url = PCWSTR(name.as_ptr());
    let reader: IMFSourceReader = made(|raw| unsafe { (media.reader)(url, attributes.as_raw(), raw) })?;
    let wanted: IMFMediaType = made(|raw| unsafe { (media.media_type)(raw) })?;
    unsafe {
        reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        reader.SetStreamSelection(VIDEO, true)?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(VIDEO, None, &wanted)?;
    }
    Ok(reader)
}

// Seeks to a time and returns the first frame at or after it, or the last one before the end.
fn sample_at(reader: &IMFSourceReader, at_ms: u32) -> Result<IMFSample> {
    let target = i64::from(at_ms) * 10_000;
    if target > 0 {
        unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(target)) }?;
    }
    let mut kept = None;
    for _ in 0..SAMPLES_READ {
        let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
        unsafe { reader.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut time), Some(&mut sample)) }?;
        if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
            return Err(Error::from(E_FAIL));
        }
        if let Some(sample) = sample {
            kept = Some(sample);
            if time >= target {
                break;
            }
        }
        if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
            break;
        }
    }
    kept.ok_or_else(|| Error::from(E_FAIL))
}

// Returns the frame's display aperture, or the whole frame when none is given or it does not fit.
fn aperture(kind: &IMFMediaType, frame: (u32, u32)) -> (u32, u32, u32, u32) {
    let mut area = MFVideoArea::default();
    let blob = unsafe {
        std::slice::from_raw_parts_mut(&mut area as *mut MFVideoArea as *mut u8, std::mem::size_of::<MFVideoArea>())
    };
    let whole = (0, 0, frame.0, frame.1);
    if unsafe { kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, blob, None) }.is_err() {
        return whole;
    }
    let (x, y) = (area.OffsetX.value.max(0) as u32, area.OffsetY.value.max(0) as u32);
    let (w, h) = (area.Area.cx.max(0) as u32, area.Area.cy.max(0) as u32);
    match w > 0 && h > 0 && x + w <= frame.0 && y + h <= frame.1 {
        true => (x, y, w, h),
        false => whole,
    }
}

// Copies the cropped part of a locked frame out as opaque BGRA.
fn rows(start: *const u8, pitch: isize, crop: (u32, u32, u32, u32)) -> Pixels {
    let (x, y, w, h) = crop;
    let mut data = Vec::with_capacity(w as usize * h as usize * 4);
    for row in y..y + h {
        let line = unsafe { start.offset(row as isize * pitch + x as isize * 4) };
        let line = unsafe { std::slice::from_raw_parts(line, w as usize * 4) };
        data.extend(line.chunks_exact(4).flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255]));
    }
    Pixels { w, h, data }
}

// Copies a video sample out as opaque BGRA cropped to its aperture, minding a bottom-up stride.
fn picture(sample: &IMFSample, kind: &IMFMediaType) -> Result<Pixels> {
    let size = unsafe { kind.GetUINT64(&MF_MT_FRAME_SIZE) }?;
    let frame = ((size >> 32) as u32, size as u32);
    if frame.0 == 0 || frame.1 == 0 {
        return Err(Error::from(E_INVALIDARG));
    }
    let crop = aperture(kind, frame);
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }?;
    if let Ok(flat) = buffer.cast::<IMF2DBuffer>() {
        let (mut start, mut pitch) = (std::ptr::null_mut(), 0i32);
        unsafe { flat.Lock2D(&mut start, &mut pitch) }?;
        let pixels = match start.is_null() || pitch.unsigned_abs() < frame.0 * 4 {
            true => Err(Error::from(E_POINTER)),
            false => Ok(rows(start, pitch as isize, crop)),
        };
        let _ = unsafe { flat.Unlock2D() };
        return pixels;
    }
    let stride = unsafe { kind.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.map_or(frame.0 as i32 * 4, |stride| stride as i32);
    let (mut start, mut length) = (std::ptr::null_mut(), 0u32);
    unsafe { buffer.Lock(&mut start, None, Some(&mut length)) }?;
    let need = stride.unsigned_abs() as usize * frame.1 as usize;
    let pixels = match start.is_null() || (length as usize) < need || stride.unsigned_abs() < frame.0 * 4 {
        true => Err(Error::from(E_POINTER)),
        false => {
            let first = match stride < 0 {
                true => unsafe { start.add((frame.1 as usize - 1) * stride.unsigned_abs() as usize) },
                false => start,
            };
            Ok(rows(first, stride as isize, crop))
        }
    };
    let _ = unsafe { buffer.Unlock() };
    pixels
}

// Returns one frame of a video at the given time, failing where Media Foundation is missing.
pub(crate) fn still(path: &Path, at_ms: u32) -> Result<Pixels> {
    let media = media().ok_or_else(|| Error::from(E_NOTIMPL))?;
    let reader = opened(media, path)?;
    let sample = sample_at(&reader, at_ms)?;
    let kind = unsafe { reader.GetCurrentMediaType(VIDEO) }?;
    picture(&sample, &kind)
}

// ------------ One Job ------------
// The bytes or frame a source names, decoded and fitted (every frame when the picture moves), then filtered. A
// failure is logged with what failed and hands back no pixels, so the node raises its image event as failed.

// Reads a file's bytes, refusing one larger than an image may be.
fn read(path: &Path) -> Outcome<Vec<u8>> {
    let size = std::fs::metadata(path).map_err(|error| error.to_string())?.len();
    if size > LARGEST_FILE {
        return Err(format!("the file is {size} bytes, more than an image may be"));
    }
    std::fs::read(path).map_err(|error| error.to_string())
}

// Decodes bytes as an animated picture when they move, else as a still fitted to the request.
fn from_bytes(
    slot: &mut Option<IWICImagingFactory>,
    bytes: &[u8],
    keep: &dyn Fn() -> Arc<[u8]>,
    want: &Want,
) -> Outcome<Decoded> {
    let text = |error: Error| error.to_string();
    if let Some(moving) = animated::decode(slot, bytes, keep, want) {
        return Ok(moving);
    }
    let still = match kind(bytes) {
        Kind::WebP => {
            let pixels = webp(bytes)?;
            let natural = (pixels.w, pixels.h);
            Ok((resized(pixels, want), natural))
        }
        Kind::Avif => wic(&factory(slot).map_err(text)?, bytes, want).map_err(|error| {
            format!(
                "AVIF is read through Windows' AV1 Video and HEIF Image extensions, which could not read it: {error}"
            )
        }),
        Kind::Other => wic(&factory(slot).map_err(text)?, bytes, want).map_err(text),
    };
    still.map(|(pixels, natural)| (pixels, natural, None))
}

// Decodes whatever the source names: a file, bytes in memory, embedded bytes or a video frame.
fn decoded(slot: &mut Option<IWICImagingFactory>, source: &Source, want: &Want) -> Outcome<Decoded> {
    match source {
        Source::File(path) => {
            let read = read(path)?;
            from_bytes(slot, &read, &|| Arc::from(read.as_slice()), want)
        }
        Source::Bytes { bytes, .. } => from_bytes(slot, bytes, &|| bytes.clone(), want),
        Source::Embedded { bytes, .. } => from_bytes(slot, bytes, &|| Arc::from(*bytes), want),
        Source::Frame { path, at_ms } => {
            let frame = still(path, *at_ms).map_err(|error| error.to_string())?;
            let natural = (frame.w, frame.h);
            Ok((resized(frame, want), natural, None))
        }
    }
}

// Returns a short name for a source to put in the log.
fn named(source: &Source) -> String {
    match source {
        Source::File(path) => path.display().to_string(),
        Source::Bytes { key, .. } => format!("bytes {key:016x}"),
        Source::Embedded { key, .. } => (*key).to_string(),
        Source::Frame { path, at_ms } => format!("{} at {at_ms} ms", path.display()),
    }
}

// Runs one job, decoding, fitting and filtering every frame, or logs why and hands back no pixels.
fn decode(slot: &mut Option<IWICImagingFactory>, job: Job) -> Done {
    match decoded(slot, &job.source, &job.want) {
        Ok((mut pixels, natural, mut reel)) => {
            let area = (job.want.area.0 as f32, job.want.area.1 as f32);
            let shown = shown_size(natural, area, job.want.fit, job.want.zoom);
            filter(&mut pixels, &job.want.filters, shown.0);
            for frame in reel.iter_mut().flat_map(|reel| reel.frames_mut().iter_mut()) {
                filter(frame, &job.want.filters, shown.0);
            }
            Done { key: job.key, natural: Some(natural), pixels: Some(pixels), reel }
        }
        Err(why) => {
            log::warn!("An image could not be decoded ({}): {why}", named(&job.source));
            Done { key: job.key, natural: None, pixels: None, reel: None }
        }
    }
}

// ------------ The Workers ------------
// Four below-normal threads in the COM multithreaded apartment. A job a node waits for goes ahead of idle ones.
// Only the first job finished since the UI thread last took them wakes it, so a burst costs one message.

struct Shared {
    jobs: Mutex<VecDeque<Job>>,
    arrived: Condvar,
    done: Mutex<Vec<Done>>,
    posted: AtomicBool,
    stop: AtomicBool,
    wake: Wake,
    run: Run,
}

pub(crate) struct Pool {
    shared: Arc<Shared>,
    workers: usize,
}

impl Pool {
    // Makes a pool of decoding workers that calls wake when jobs finish, with no thread started yet.
    pub(crate) fn new(wake: Wake) -> Pool {
        Pool::with(wake, decode)
    }

    // Makes the pool around a given job runner, with no thread started yet.
    fn with(wake: Wake, run: Run) -> Pool {
        let shared = Shared {
            jobs: Mutex::new(VecDeque::new()),
            arrived: Condvar::new(),
            done: Mutex::new(Vec::new()),
            posted: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            wake,
            run,
        };
        Pool { shared: Arc::new(shared), workers: 0 }
    }

    // Queues a job and starts another worker while there are fewer than four.
    pub(crate) fn submit(&mut self, job: Job) {
        queue(&mut lock(&self.shared.jobs), job);
        self.shared.arrived.notify_one();
        if self.workers >= WORKERS {
            return;
        }
        let shared = self.shared.clone();
        match std::thread::Builder::new().name("image-decode".to_string()).spawn(move || work(&shared)) {
            Ok(_) => self.workers += 1,
            Err(error) => log::error!("An image decoding thread could not be started: {error}"),
        }
    }

    // Moves a queued idle job for this key ahead of the other idle ones.
    pub(crate) fn hurry(&self, key: &Key) {
        let mut jobs = lock(&self.shared.jobs);
        if let Some(at) = jobs.iter().position(|job| job.idle && job.key == *key) {
            if let Some(job) = jobs.remove(at) {
                queue(&mut jobs, Job { idle: false, ..job });
            }
        }
    }

    // Drops queued jobs no one wants any more and returns their keys.
    pub(crate) fn drop_queued(&self, gone: impl Fn(&Job) -> bool) -> Vec<Key> {
        dropped(&mut lock(&self.shared.jobs), gone)
    }

    // Hands over every finished job and lets the next one wake the UI thread again.
    pub(crate) fn take(&self) -> Vec<Done> {
        self.shared.posted.store(false, Ordering::SeqCst);
        std::mem::take(&mut *lock(&self.shared.done))
    }

    // Calls the wake as if a job had just finished.
    pub(crate) fn nudge(&self) {
        (self.shared.wake)();
    }
}

// Removes the matching jobs from a queue and returns their keys.
pub(crate) fn dropped(jobs: &mut VecDeque<Job>, gone: impl Fn(&Job) -> bool) -> Vec<Key> {
    let mut keys = Vec::new();
    jobs.retain(|job| {
        let drop = gone(job);
        if drop {
            keys.push(job.key.clone());
        }
        !drop
    });
    keys
}

// Puts an idle job at the back and any other ahead of the first idle one.
fn queue(jobs: &mut VecDeque<Job>, job: Job) {
    let at = if job.idle { jobs.len() } else { jobs.iter().position(|queued| queued.idle).unwrap_or(jobs.len()) };
    jobs.insert(at, job);
}

impl Drop for Pool {
    // Tells the workers to stop, each once its current job is done.
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.arrived.notify_all();
    }
}

// Waits for the next job and returns it, or nothing once the pool is stopping.
fn next(shared: &Shared) -> Option<Job> {
    let mut jobs = lock(&shared.jobs);
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return None;
        }
        if let Some(job) = jobs.pop_front() {
            return Some(job);
        }
        jobs = shared.arrived.wait(jobs).unwrap_or_else(std::sync::PoisonError::into_inner);
    }
}

// Runs one worker at below-normal priority, waking the UI only for the first job since the last take.
fn work(shared: &Shared) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
    let mut slot = None;
    while let Some(job) = next(shared) {
        let done = (shared.run)(&mut slot, job);
        lock(&shared.done).push(done);
        if !shared.posted.swap(true, Ordering::SeqCst) {
            (shared.wake)();
        }
    }
}

// ------------ Tests ------------
// Covers the fit, position, crop and filter maths, format sniffing, and tiny WebP and PNG images decoded for real.
// Also the reduced size a thumbnail's JPEG is read at, the one coalesced wake-up, and unwanted jobs dropped.

#[cfg(test)]
mod tests;
