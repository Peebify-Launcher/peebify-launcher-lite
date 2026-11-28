// ------------ Animated Images ------------
// Animated GIF, WebP and PNG decoded frame by frame, played the way browsers play them.
// Every frame is kept when the picture is small enough, otherwise it is streamed a few frames ahead.

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use image_webp::{LoopCount, WebPDecoder};
use png::{BlendOp, DisposeOp, OutputInfo, Transformations};
use windows::core::{Interface, HSTRING};
use windows::Win32::Graphics::Imaging::{
    GUID_WICPixelFormat32bppPBGRA, IWICBitmapDecoder, IWICBitmapSource, IWICImagingFactory, IWICMetadataQueryReader,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use windows::Win32::System::Variant::{VT_UI1, VT_UI2, VT_UI4, VT_VECTOR};

use crate::decode::{self, decoded_size, shown_size, Decoded, Pixels, Want};
use crate::thread::lock;

const HELD_BYTES: u64 = 32 * 1024 * 1024;
const LARGEST_AREA: u64 = 16 * 1024 * 1024;
const AHEAD_BYTES: u64 = 24 * 1024 * 1024;
const AHEAD: (usize, usize) = (2, 8);
const SHORTEST_DELAY: u32 = 10;
const STANDARD_DELAY: u32 = 100;

type Outcome<T> = std::result::Result<T, String>;

// ------------ What Moves ------------
// The first bytes tell a moving picture from a still: a GIF, a WebP with the animation flag, or a PNG with acTL.
// GIF goes through WIC, WebP through the Rust decoder and APNG through the png crate.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Moving {
    Gif,
    WebP,
    Png,
}

impl Moving {
    // Returns the format name used in log lines, with PNG called APNG.
    fn name(self) -> &'static str {
        match self {
            Moving::Gif => "GIF",
            Moving::WebP => "WebP",
            Moving::Png => "APNG",
        }
    }
}

// Tells which moving format the bytes are from their header, or none for a still picture.
pub(crate) fn moving(bytes: &[u8]) -> Option<Moving> {
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(Moving::Gif);
    }
    if bytes.len() > 20 && &bytes[..4] == b"RIFF" && &bytes[8..16] == b"WEBPVP8X" {
        return (bytes[20] & 0x02 != 0).then_some(Moving::WebP);
    }
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut at = 8usize;
    while let Some(head) = bytes.get(at..at + 8) {
        let length = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        match &head[4..] {
            b"acTL" => return Some(Moving::Png),
            b"IDAT" | b"IEND" => return None,
            _ => at = at.checked_add(length)?.checked_add(12)?,
        }
    }
    None
}

// ------------ Survey ------------
// What a picture is, read from its headers alone (no pixels decoded), for the log line a view writes about a picture
// that matters, such as the account's: its format, size, frame count, and whether it plays and, if not, why.

#[derive(Clone, Debug, PartialEq)]
pub struct Survey {
    pub format: &'static str,
    pub size: Option<(u32, u32)>,
    pub frames: Option<usize>,
    pub still: Option<&'static str>,
}

impl std::fmt::Display for Survey {
    // Formats the survey as one log phrase: format, size, frame count and why it does not animate.
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.format)?;
        if let Some((w, h)) = self.size {
            write!(f, " {w}x{h}")?;
        }
        if let Some(frames) = self.frames {
            write!(f, ", {frames} frame{}", if frames == 1 { "" } else { "s" })?;
        }
        match self.still {
            None => write!(f, ", animating"),
            Some(why) => write!(f, ", not animating: {why}"),
        }
    }
}

// Reads a big-endian 32-bit number at an offset, or none past the end.
fn be(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

// Reads a little-endian 16-bit number at an offset, or none past the end.
fn le16(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?)))
}

// Counts a GIF's frames by walking its blocks, stopping at the trailer or anything unknown.
fn gif_frames(bytes: &[u8]) -> Option<usize> {
    let skip_blocks = |mut at: usize| -> Option<usize> {
        loop {
            let size = *bytes.get(at)? as usize;
            at += 1 + size;
            if size == 0 {
                return Some(at);
            }
        }
    };
    let packed = *bytes.get(10)?;
    let mut at = 13 + if packed & 0x80 != 0 { 3 << ((packed & 7) + 1) } else { 0 };
    let mut frames = 0;
    loop {
        match *bytes.get(at)? {
            0x21 => at = skip_blocks(at + 2)?,
            0x2C => {
                frames += 1;
                let local = *bytes.get(at + 9)?;
                at += 10 + if local & 0x80 != 0 { 3 << ((local & 7) + 1) } else { 0 };
                at = skip_blocks(at + 1)?;
            }
            0x3B => return Some(frames),
            _ => return Some(frames),
        }
    }
}

// Returns a PNG's size and its frame count from acTL, or one frame when it has none.
fn png_survey(bytes: &[u8]) -> (Option<(u32, u32)>, Option<usize>) {
    let size = be(bytes, 16).zip(be(bytes, 20));
    let mut at = 8usize;
    while let (Some(length), Some(kind)) = (be(bytes, at), bytes.get(at + 4..at + 8)) {
        match kind {
            b"acTL" => return (size, be(bytes, at + 8).map(|frames| frames as usize)),
            b"IDAT" | b"IEND" => break,
            _ => {}
        }
        at = match at.checked_add(length as usize + 12) {
            Some(next) => next,
            None => break,
        };
    }
    (size, Some(1))
}

// Returns a JPEG's size from its first start-of-frame marker, or none when it is not found.
fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut at = 2usize;
    while *bytes.get(at)? == 0xFF {
        let marker = *bytes.get(at + 1)?;
        let length = u32::from(u16::from_be_bytes(bytes.get(at + 2..at + 4)?.try_into().ok()?)) as usize;
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let h = u16::from_be_bytes(bytes.get(at + 5..at + 7)?.try_into().ok()?);
            let w = u16::from_be_bytes(bytes.get(at + 7..at + 9)?.try_into().ok()?);
            return Some((u32::from(w), u32::from(h)));
        }
        at += 2 + length;
    }
    None
}

// Returns an AVIF's size from its ispe box, or none when it is not found.
fn avif_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let at = bytes.windows(4).position(|window| window == b"ispe")?;
    be(bytes, at + 8).zip(be(bytes, at + 12))
}

// Describes a picture from its headers alone: format, size, frames and why it would not animate.
pub fn survey(bytes: &[u8]) -> Survey {
    let still = |frames: Option<usize>| frames.is_none_or(|frames| frames < 2).then_some("it has one frame");
    let head = bytes.get(..12).unwrap_or(bytes);
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let frames = gif_frames(bytes);
        return Survey { format: "GIF", size: le16(bytes, 6).zip(le16(bytes, 8)), frames, still: still(frames) };
    }
    if head.len() == 12 && &head[..4] == b"RIFF" && &head[8..] == b"WEBP" {
        return match WebPDecoder::new(Cursor::new(bytes)) {
            Ok(decoder) => {
                let frames = Some(if decoder.is_animated() { decoder.num_frames() as usize } else { 1 });
                Survey { format: "WebP", size: Some(decoder.dimensions()), frames, still: still(frames) }
            }
            Err(_) => Survey { format: "WebP", size: None, frames: None, still: Some("its header could not be read") },
        };
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let (size, frames) = png_survey(bytes);
        let format = if frames.unwrap_or(1) > 1 { "APNG" } else { "PNG" };
        return Survey { format, size, frames, still: still(frames) };
    }
    if head.len() == 12 && &head[4..8] == b"ftyp" && matches!(&head[8..], b"avif" | b"avis") {
        let animated = &head[8..] == b"avis";
        let why = match animated {
            true => {
                "animated AVIF is not played; its first frame shows through Windows' AV1 and HEIF codecs if installed"
            }
            false => "a still AVIF, shown through Windows' AV1 and HEIF codecs if installed",
        };
        return Survey { format: "AVIF", size: avif_size(bytes), frames: None, still: Some(why) };
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        return Survey { format: "JPEG", size: jpeg_size(bytes), frames: Some(1), still: Some("a still format") };
    }
    if bytes.starts_with(b"BM") {
        let side =
            |at| bytes.get(at..at + 4).map(|raw| i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]).unsigned_abs());
        return Survey { format: "BMP", size: side(18).zip(side(22)), frames: Some(1), still: Some("a still format") };
    }
    Survey { format: "unknown", size: None, frames: None, still: Some("not a picture format the launcher reads") }
}

// ------------ Reels ------------
// All frames are kept when they fit in 32 MiB at the shown size; otherwise the file's shared bytes are streamed.
// A streamed frame is only ever halved, never resampled, and the compositor scales it the rest of the way.

pub(crate) struct Spec {
    pub(crate) kind: Moving,
    pub(crate) bytes: Arc<[u8]>,
    pub(crate) natural: (u32, u32),
    pub(crate) to: (u32, u32),
    pub(crate) want: Want,
    pub(crate) frames: usize,
}

pub(crate) enum Reel {
    Held { frames: Vec<Pixels>, delays: Vec<u32>, plays: Option<u32>, spec: Arc<Spec> },
    Streamed { first: u32, plays: Option<u32>, spec: Arc<Spec> },
}

impl std::fmt::Debug for Reel {
    // Formats a reel as held or streamed with its frame count.
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Reel::Held { frames, .. } => write!(f, "Reel::Held({} frames)", frames.len() + 1),
            Reel::Streamed { spec, .. } => write!(f, "Reel::Streamed({} frames)", spec.frames),
        }
    }
}

impl Reel {
    // Returns a held reel's frames after the first, or nothing for a streamed one.
    pub(crate) fn frames_mut(&mut self) -> &mut [Pixels] {
        match self {
            Reel::Held { frames, .. } => frames,
            Reel::Streamed { .. } => &mut [],
        }
    }
}

// Returns the size a streamed frame is kept at: the smallest halving that still covers the shown box.
pub(crate) fn stream_size(natural: (u32, u32), shown: (u32, u32)) -> (u32, u32) {
    let mut size = natural;
    while size.0 / 2 >= shown.0 && size.1 / 2 >= shown.1 && size.0 >= 2 && size.1 >= 2 {
        size = (size.0 / 2, size.1 / 2);
    }
    size
}

// Returns how many bytes one BGRA frame of the size takes.
pub(crate) fn frame_bytes(size: (u32, u32)) -> u64 {
    u64::from(size.0) * u64::from(size.1) * 4
}

// Decodes a moving picture's first frame and reel, or none for a still or a failure, which is logged.
pub(crate) fn decode(
    slot: &mut Option<IWICImagingFactory>,
    bytes: &[u8],
    keep: &dyn Fn() -> Arc<[u8]>,
    want: &Want,
) -> Option<Decoded> {
    let kind = moving(bytes)?;
    match reeled(slot, kind, keep(), want) {
        Ok(found) => found,
        Err(why) => {
            log::warn!("An animated {} shows its first frame only: it could not be decoded: {why}", kind.name());
            None
        }
    }
}

// Opens the sequence and keeps every frame or sets it up to stream, leaving huge pictures as stills.
fn reeled(
    slot: &mut Option<IWICImagingFactory>,
    kind: Moving,
    bytes: Arc<[u8]>,
    want: &Want,
) -> Outcome<Option<Decoded>> {
    let mut sequence = Sequence::open(slot, kind, bytes.clone())?;
    let (natural, count, plays) = (sequence.natural, sequence.count, sequence.plays);
    if count < 2 {
        return Ok(None);
    }
    if u64::from(natural.0) * u64::from(natural.1) > LARGEST_AREA {
        log::warn!(
            "An animated {} of {} x {} shows its first frame only: it is over 16 megapixels",
            kind.name(),
            natural.0,
            natural.1
        );
        return Ok(None);
    }
    let shown = decoded_size(natural, want);
    let held = frame_bytes(shown) * count as u64 <= HELD_BYTES;
    let to = if held { shown } else { stream_size(natural, shown) };
    let mut frames = Vec::new();
    let mut delays = Vec::new();
    while let Some((canvas, ms)) = sequence.next()? {
        frames.push(decode::resized_to(canvas, to));
        delays.push(delay(ms));
        if !held {
            break;
        }
    }
    if held && delays.len() < 2 {
        return Ok(None);
    }
    let spec = Arc::new(Spec { kind, bytes, natural, to, want: *want, frames: count });
    let mut frames = frames.into_iter();
    let first = frames.next().ok_or("it has no frame")?;
    let way = if held { "from memory" } else { "streamed" };
    let (name, (w, h)) = (kind.name(), natural);
    log::info!("An animated {name} of {w} x {h} ({count} frames) plays {way} at {} x {}", to.0, to.1);
    let reel = match held {
        true => Reel::Held { frames: frames.collect(), delays, plays, spec },
        false => Reel::Streamed { first: delays[0], plays, spec },
    };
    Ok(Some((first, natural, Some(reel))))
}

// ------------ Composing Frames ------------
// Frames are drawn on the picture's own premultiplied canvas, then undone as the file says before the next.
// Clearing goes to transparent, as browsers clear, not to the background colour.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Area {
    pub(crate) x: u32,
    pub(crate) y: u32,
    pub(crate) w: u32,
    pub(crate) h: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Undo {
    Keep,
    Clear,
    Restore,
}

type Undone = (Area, Undo, Option<Vec<u8>>);

pub(crate) struct Board {
    pub(crate) w: u32,
    pub(crate) h: u32,
    pub(crate) data: Vec<u8>,
}

impl Board {
    // Returns a clear canvas of the size.
    pub(crate) fn new(size: (u32, u32)) -> Board {
        Board { w: size.0, h: size.1, data: vec![0; size.0 as usize * size.1 as usize * 4] }
    }

    // Returns how much of an area lies on the canvas, or nothing when it falls off.
    fn inside(&self, area: Area) -> (usize, usize) {
        let across = if area.x < self.w { area.w.min(self.w - area.x) } else { 0 };
        let down = if area.y < self.h { area.h.min(self.h - area.y) } else { 0 };
        match across == 0 || down == 0 {
            true => (0, 0),
            false => (across as usize, down as usize),
        }
    }

    // Returns the byte offset on the canvas where a row of the area starts.
    fn row(&self, area: Area, row: usize) -> usize {
        ((area.y as usize + row) * self.w as usize + area.x as usize) * 4
    }

    // Clears an area of the canvas to transparent.
    fn clear(&mut self, area: Area) {
        let (across, down) = self.inside(area);
        for row in 0..down {
            let at = self.row(area, row);
            self.data[at..at + across * 4].fill(0);
        }
    }

    // Returns a copy of the canvas pixels under an area, row by row.
    pub(crate) fn take(&self, area: Area) -> Vec<u8> {
        let (across, down) = self.inside(area);
        (0..down).flat_map(|row| self.data[self.row(area, row)..][..across * 4].to_vec()).collect()
    }

    // Writes saved pixels back into an area of the canvas.
    fn put(&mut self, area: Area, saved: &[u8]) {
        let (across, down) = self.inside(area);
        for (row, line) in saved.chunks_exact((across * 4).max(1)).take(down).enumerate() {
            let at = self.row(area, row);
            self.data[at..at + line.len()].copy_from_slice(line);
        }
    }

    // Undoes a frame's area as its disposal says: left, cleared, or put back from the saved copy.
    pub(crate) fn undo(&mut self, area: Area, undo: Undo, saved: Option<Vec<u8>>) {
        match (undo, saved) {
            (Undo::Clear, _) => self.clear(area),
            (Undo::Restore, Some(saved)) => self.put(area, &saved),
            _ => {}
        }
    }

    // Draws premultiplied pixels into an area, blending over what is there or replacing it.
    pub(crate) fn draw(&mut self, area: Area, source: &[u8], over: bool) {
        let (across, down) = self.inside(area);
        for row in 0..down {
            let at = self.row(area, row);
            let from = row * area.w as usize * 4;
            let Some(line) = source.get(from..from + across * 4) else {
                return;
            };
            for (target, pixel) in self.data[at..at + across * 4].chunks_exact_mut(4).zip(line.chunks_exact(4)) {
                let alpha = u32::from(pixel[3]);
                if !over || alpha == 255 {
                    target.copy_from_slice(pixel);
                } else if alpha > 0 {
                    for (kept, new) in target.iter_mut().zip(pixel) {
                        *kept = (u32::from(*new) + (u32::from(*kept) * (255 - alpha) + 127) / 255).min(255) as u8;
                    }
                }
            }
        }
    }

    // Returns a copy of the whole canvas as one frame.
    fn shot(&self) -> Pixels {
        Pixels { w: self.w, h: self.h, data: self.data.clone() }
    }

    // Undoes the last frame, draws the next one saving what a restore needs, and returns the canvas.
    fn step(&mut self, last: &mut Option<Undone>, area: Area, undo: Undo, pixels: &[u8], over: bool) -> Pixels {
        if let Some((gone, undo, saved)) = last.take() {
            self.undo(gone, undo, saved);
        }
        let saved = (undo == Undo::Restore).then(|| self.take(area));
        self.draw(area, pixels, over);
        *last = Some((area, undo, saved));
        self.shot()
    }
}

// ------------ Sequences ------------
// Opening a sequence again starts it over, which is how a stream loops.
// A GIF's loop count repeats after the first play, as Chromium counts it; WebP and APNG count the plays.

pub(crate) struct Sequence {
    pub(crate) natural: (u32, u32),
    pub(crate) count: usize,
    pub(crate) plays: Option<u32>,
    at: usize,
    inner: Inner,
}

enum Inner {
    Gif(Gif),
    WebP(WebP),
    Png(Box<Png>),
}

struct Gif {
    decoder: IWICBitmapDecoder,
    factory: IWICImagingFactory,
    board: Board,
    last: Option<Undone>,
    _bytes: Arc<[u8]>,
}

struct WebP {
    decoder: WebPDecoder<Cursor<Arc<[u8]>>>,
    buffer: Vec<u8>,
    alpha: bool,
}

struct Png {
    reader: png::Reader<Cursor<Arc<[u8]>>>,
    buffer: Vec<u8>,
    board: Board,
    last: Option<Undone>,
}

// Reads a named metadata value from a WIC reader, or none when it is missing.
fn found(reader: Option<&IWICMetadataQueryReader>, name: &str) -> Option<PROPVARIANT> {
    let mut value = PROPVARIANT::default();
    unsafe { reader?.GetMetadataByName(&HSTRING::from(name), &mut value) }.ok()?;
    Some(value)
}

// Reads a named metadata value as an unsigned number, or none when it is another type.
fn number(reader: Option<&IWICMetadataQueryReader>, name: &str) -> Option<u32> {
    let value = found(reader, name)?;
    let inner = unsafe { &value.Anonymous.Anonymous };
    match inner.vt {
        VT_UI1 => Some(u32::from(unsafe { inner.Anonymous.bVal })),
        VT_UI2 => Some(u32::from(unsafe { inner.Anonymous.uiVal })),
        VT_UI4 => Some(unsafe { inner.Anonymous.ulVal }),
        _ => None,
    }
}

// Reads a named metadata value as a byte list, or none when it is another type.
fn blob(reader: Option<&IWICMetadataQueryReader>, name: &str) -> Option<Vec<u8>> {
    let value = found(reader, name)?;
    let inner = unsafe { &value.Anonymous.Anonymous };
    if inner.vt.0 != VT_VECTOR.0 | VT_UI1.0 {
        return None;
    }
    let list = unsafe { inner.Anonymous.caub };
    if list.pElems.is_null() {
        return None;
    }
    Some(unsafe { std::slice::from_raw_parts(list.pElems, list.cElems as usize) }.to_vec())
}

// Returns how many times a GIF plays from its NETSCAPE block, none for for ever and once without one.
pub(crate) fn gif_plays(application: Option<&[u8]>, data: Option<&[u8]>) -> Option<u32> {
    match (application, data) {
        (Some(b"NETSCAPE2.0" | b"ANIMEXTS1.0"), Some([size, 1, low, high, ..])) if *size >= 3 => {
            let repeats = u32::from(u16::from_le_bytes([*low, *high]));
            (repeats > 0).then_some(repeats + 1)
        }
        _ => Some(1),
    }
}

// Turns decoded PNG rows of any colour type into premultiplied BGRA pixels.
fn premultiplied_rows(buffer: &[u8], out: &OutputInfo) -> Vec<u8> {
    let samples = out.color_type.samples().max(1);
    let (wide, tall) = (out.width as usize, out.height as usize);
    let mut rgba = Vec::with_capacity(wide * tall * 4);
    for line in buffer.chunks(out.line_size.max(1)).take(tall) {
        for pixel in line.chunks_exact(samples).take(wide) {
            rgba.extend_from_slice(&match *pixel {
                [gray] => [gray, gray, gray, 255],
                [gray, alpha] => [gray, gray, gray, alpha],
                [r, g, b] => [r, g, b, 255],
                [r, g, b, a, ..] => [r, g, b, a],
                [] => [0; 4],
            });
        }
    }
    decode::premultiplied(rgba)
}

impl Sequence {
    // Opens a moving picture of the given format over its bytes, ready at its first frame.
    pub(crate) fn open(slot: &mut Option<IWICImagingFactory>, kind: Moving, bytes: Arc<[u8]>) -> Outcome<Sequence> {
        match kind {
            Moving::Gif => Sequence::gif(slot, bytes).map_err(|error| error.to_string()),
            Moving::WebP => Sequence::webp(bytes),
            Moving::Png => Sequence::png(bytes),
        }
    }

    // Opens a GIF through WIC with its screen size, frame count and play count.
    fn gif(slot: &mut Option<IWICImagingFactory>, bytes: Arc<[u8]>) -> windows::core::Result<Sequence> {
        let factory = decode::factory(slot)?;
        let decoder = unsafe {
            let stream = factory.CreateStream()?;
            stream.InitializeFromMemory(&bytes)?;
            factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?
        };
        let count = unsafe { decoder.GetFrameCount() }? as usize;
        let screen = unsafe { decoder.GetMetadataQueryReader() }.ok();
        let natural =
            match (number(screen.as_ref(), "/logscrdesc/Width"), number(screen.as_ref(), "/logscrdesc/Height")) {
                (Some(w), Some(h)) if w > 0 && h > 0 => (w, h),
                _ => decode::size_of(&unsafe { decoder.GetFrame(0) }?.cast::<IWICBitmapSource>()?)?,
            };
        let (application, data) = (blob(screen.as_ref(), "/appext/Application"), blob(screen.as_ref(), "/appext/Data"));
        let plays = gif_plays(application.as_deref(), data.as_deref());
        let gif = Gif { decoder, factory, board: Board::new(natural), last: None, _bytes: bytes };
        Ok(Sequence { natural, count, plays, at: 0, inner: Inner::Gif(gif) })
    }

    // Opens an animated WebP with its size, frame count and play count.
    fn webp(bytes: Arc<[u8]>) -> Outcome<Sequence> {
        let text = |error: image_webp::DecodingError| error.to_string();
        let decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(text)?;
        let (natural, alpha) = (decoder.dimensions(), decoder.has_alpha());
        let count = if decoder.is_animated() { decoder.num_frames() as usize } else { 1 };
        let plays = match decoder.loop_count() {
            LoopCount::Forever => None,
            LoopCount::Times(times) => Some(u32::from(times.get())),
        };
        let buffer = vec![0; decoder.output_buffer_size().ok_or("the WebP's size overflows")?];
        let webp = WebP { decoder, buffer, alpha };
        Ok(Sequence { natural, count, plays, at: 0, inner: Inner::WebP(webp) })
    }

    // Opens an APNG with its play count, skipping a default image that is not a frame.
    fn png(bytes: Arc<[u8]>) -> Outcome<Sequence> {
        let text = |error: png::DecodingError| error.to_string();
        let mut decoder = png::Decoder::new(Cursor::new(bytes));
        decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16 | Transformations::ALPHA);
        let mut reader = decoder.read_info().map_err(text)?;
        let info = reader.info();
        let (natural, hidden) = ((info.width, info.height), info.frame_control.is_none());
        let control = info.animation_control.ok_or("the PNG has no animation control")?;
        let plays = (control.num_plays > 0).then_some(control.num_plays);
        let mut buffer = vec![0; reader.output_buffer_size().ok_or("the PNG's size overflows")?];
        if hidden {
            reader.next_frame(&mut buffer).map_err(text)?;
        }
        let png = Png { reader, buffer, board: Board::new(natural), last: None };
        Ok(Sequence { natural, count: control.num_frames as usize, plays, at: 0, inner: Inner::Png(Box::new(png)) })
    }

    // Returns the next whole-canvas frame and its delay, or none after the last frame.
    pub(crate) fn next(&mut self) -> Outcome<Option<(Pixels, u32)>> {
        if self.at >= self.count {
            return Ok(None);
        }
        let index = self.at;
        self.at += 1;
        let natural = self.natural;
        let frame = match &mut self.inner {
            Inner::Gif(gif) => gif.frame(index).map_err(|error| error.to_string())?,
            Inner::WebP(webp) => {
                let ms = webp.decoder.read_frame(&mut webp.buffer).map_err(|error| error.to_string())?;
                let data = match webp.alpha {
                    true => decode::premultiplied(webp.buffer.clone()),
                    false => decode::opaque(&webp.buffer),
                };
                (Pixels { w: natural.0, h: natural.1, data }, ms)
            }
            Inner::Png(png) => png.frame(index)?,
        };
        Ok(Some(frame))
    }
}

impl Gif {
    // Composes a GIF frame onto the canvas by its place and disposal, returning it with its delay.
    fn frame(&mut self, index: usize) -> windows::core::Result<(Pixels, u32)> {
        let frame = unsafe { self.decoder.GetFrame(index as u32) }?;
        let about = unsafe { frame.GetMetadataQueryReader() }.ok();
        let field = |name| number(about.as_ref(), name).unwrap_or(0);
        let source: IWICBitmapSource = frame.cast()?;
        let size = decode::size_of(&source)?;
        let area = Area { x: field("/imgdesc/Left"), y: field("/imgdesc/Top"), w: size.0, h: size.1 };
        let undo = match field("/grctlext/Disposal") {
            2 => Undo::Clear,
            3 => Undo::Restore,
            _ => Undo::Keep,
        };
        let pixels = decode::copied(&decode::converted(&self.factory, &source, &GUID_WICPixelFormat32bppPBGRA)?, size)?;
        let shot = self.board.step(&mut self.last, area, undo, &pixels.data, true);
        Ok((shot, field("/grctlext/Delay") * 10))
    }
}

impl Png {
    // Composes an APNG frame onto the canvas by its place, blend and disposal, returning it with its delay.
    fn frame(&mut self, index: usize) -> Outcome<(Pixels, u32)> {
        let out = self.reader.next_frame(&mut self.buffer).map_err(|error| error.to_string())?;
        let frame = self.reader.info().frame_control.ok_or("an APNG frame has no frame control")?;
        let area = Area { x: frame.x_offset, y: frame.y_offset, w: out.width, h: out.height };
        let undo = match frame.dispose_op {
            DisposeOp::None => Undo::Keep,
            DisposeOp::Previous if index > 0 => Undo::Restore,
            _ => Undo::Clear,
        };
        let pixels = premultiplied_rows(&self.buffer, &out);
        let shot = self.board.step(&mut self.last, area, undo, &pixels, frame.blend_op == BlendOp::Over);
        let over = if frame.delay_den == 0 { 100 } else { u32::from(frame.delay_den) };
        Ok((shot, u32::from(frame.delay_num) * 1000 / over))
    }
}

// ------------ Streams ------------
// A stream decodes on its own thread at most 24 MiB or 8 frames ahead, and waits while its queue is full.
// A later play's first frame is queued empty, since the node shows the picture's own surface for it.

pub(crate) enum Fed {
    Frame(usize, u32, Pixels),
    Waiting,
    Ended,
}

#[derive(Default)]
struct Queue {
    frames: VecDeque<(usize, u32, Pixels)>,
    ended: bool,
}

#[derive(Default)]
struct Lane {
    queue: Mutex<Queue>,
    changed: Condvar,
    stop: AtomicBool,
}

pub(crate) struct Feed {
    lane: Arc<Lane>,
}

// Returns how many frames a stream may queue ahead: 24 MiB worth, between 2 and 8.
pub(crate) fn ahead(to: (u32, u32)) -> usize {
    ((AHEAD_BYTES / frame_bytes(to).max(1)) as usize).clamp(AHEAD.0, AHEAD.1)
}

impl Feed {
    // Starts a stream's decode thread at below-normal priority, marking it ended if it cannot start.
    pub(crate) fn start(spec: Arc<Spec>, plays: Option<u32>) -> Feed {
        let lane = Arc::new(Lane::default());
        let shared = lane.clone();
        let started = std::thread::Builder::new().name("image-stream".to_string()).spawn(move || {
            let initialised = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            feed(&shared, &spec, plays);
            lock(&shared.queue).ended = true;
            if initialised {
                unsafe { CoUninitialize() };
            }
        });
        if let Err(error) = started {
            log::error!("An animated picture's stream could not be started: {error}");
            lock(&lane.queue).ended = true;
        }
        Feed { lane }
    }

    #[cfg(test)]
    pub(crate) fn queued(&self) -> usize {
        lock(&self.lane.queue).frames.len()
    }

    // Takes the next queued frame, or tells that the stream is waiting or has ended.
    pub(crate) fn take(&self) -> Fed {
        let mut queue = lock(&self.lane.queue);
        let fed = match queue.frames.pop_front() {
            Some((at, ms, pixels)) => Fed::Frame(at, ms, pixels),
            None if queue.ended => Fed::Ended,
            None => Fed::Waiting,
        };
        self.lane.changed.notify_all();
        fed
    }
}

impl Drop for Feed {
    // Tells the stream's thread to stop and wakes it if it is waiting.
    fn drop(&mut self) {
        self.lane.stop.store(true, Ordering::SeqCst);
        self.lane.changed.notify_all();
    }
}

// Decodes, fits and filters frames into the queue ahead, looping until the last play or a stop.
fn feed(lane: &Lane, spec: &Spec, plays: Option<u32>) {
    let (mut slot, room, mut played) = (None, ahead(spec.to), 0u32);
    let area = (spec.want.area.0 as f32, spec.want.area.1 as f32);
    let shown = shown_size(spec.natural, area, spec.want.fit, spec.want.zoom).0;
    loop {
        let mut sequence = match Sequence::open(&mut slot, spec.kind, spec.bytes.clone()) {
            Ok(sequence) => sequence,
            Err(why) => {
                log::warn!("An animated {}'s stream stopped: it could not be opened: {why}", spec.kind.name());
                return;
            }
        };
        let mut at = 0usize;
        loop {
            if lane.stop.load(Ordering::SeqCst) {
                return;
            }
            let (canvas, ms) = match sequence.next() {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(why) => {
                    log::warn!("An animated {}'s stream stopped at frame {at}: {why}", spec.kind.name());
                    return;
                }
            };
            let index = at;
            at += 1;
            if index == 0 && played == 0 {
                continue;
            }
            let frame = match index {
                0 => Pixels { w: 0, h: 0, data: Vec::new() },
                _ => {
                    let mut frame = decode::resized_to(canvas, spec.to);
                    decode::filter(&mut frame, &spec.want.filters, shown);
                    frame
                }
            };
            let mut queue = lock(&lane.queue);
            while queue.frames.len() >= room && !lane.stop.load(Ordering::SeqCst) {
                queue = lane.changed.wait(queue).unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            queue.frames.push_back((index, delay(ms), frame));
        }
        played += 1;
        if at < 2 || plays.is_some_and(|plays| played >= plays) {
            return;
        }
    }
}

// ------------ Timing ------------
// A frame shows for its delay, except that a delay of 10 ms or less shows for 100 ms, as browsers play such files.

// Returns a frame's delay, showing 10 ms or less for 100 ms as browsers do.
pub(crate) fn delay(ms: u32) -> u32 {
    if ms <= SHORTEST_DELAY {
        STANDARD_DELAY
    } else {
        ms
    }
}

#[cfg(test)]
mod tests;
