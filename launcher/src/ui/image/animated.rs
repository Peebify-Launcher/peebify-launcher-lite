// ------------ Animated Images ------------
// Animated GIF, WebP and PNG decoded frame by frame, played the way browsers play them.
// Every frame is kept when the picture is small enough, otherwise it is streamed a few frames ahead.

use std::collections::VecDeque;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use image_webp::{LoopCount, WebPDecoder};
use png::{BlendOp, DisposeOp, OutputInfo, Transformations};
use windows::Win32::Graphics::Imaging::{
    GUID_WICPixelFormat32bppPBGRA, IWICBitmapDecoder, IWICBitmapSource, IWICImagingFactory, IWICMetadataQueryReader,
    WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
use windows::Win32::System::Variant::{VT_UI1, VT_UI2, VT_UI4, VT_VECTOR};
use windows::core::{Interface, HSTRING};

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

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use image_webp::{ColorType, WebPEncoder};
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    use crate::Rect;
    use crate::decode::Filters;
    use crate::flush::tests::scene;
    use crate::image::film::{held_step, kick, making_room, rest, roll, rolling, seen, Playback, Show, Step};
    use crate::image::{Fit, ImageLook, Source};
    use crate::look::{Content, Display, Style};
    use crate::scene::Property;
    use crate::scroll::{Axis, Bar, ScrollLook};

    use super::*;

    // ------------ Animated Image Tests ------------
    // Timing, looping, pausing and reduced motion; streams that lag, loop and stay bounded; the budgets; crops; partial
    // frames composed; tiny GIF, WebP and APNG files built and decoded for real; surveys; when a node counts as seen.

    const MIB: u64 = 1024 * 1024;
    const RED: [u8; 4] = [0, 0, 255, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [255, 0, 0, 255];
    const CLEAR: [u8; 4] = [0, 0, 0, 0];

    fn want(area: (u32, u32)) -> Want {
        let filters = Filters { gray: false, saturate: 1.0, blur: 0.0, dim: 0.0 };
        Want { area, fit: Fit::Fill, zoom: 1.0, filters, thumb: false }
    }

    fn com() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
    }

    fn pixel(frame: &Pixels, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * frame.w + x) * 4) as usize;
        [frame.data[at], frame.data[at + 1], frame.data[at + 2], frame.data[at + 3]]
    }

    fn held(decoded: &Decoded) -> (Vec<&Pixels>, Vec<u32>, Option<u32>) {
        match decoded.2.as_ref() {
            Some(Reel::Held { frames, delays, plays, .. }) => {
                (std::iter::once(&decoded.0).chain(frames.iter()).collect(), delays.clone(), *plays)
            }
            _ => panic!("a small moving picture keeps every frame"),
        }
    }

    fn decoded(bytes: &[u8], want: &Want) -> Option<Decoded> {
        com();
        let kept: Arc<[u8]> = Arc::from(bytes);
        decode(&mut None, bytes, &|| kept.clone(), want)
    }

    fn rgba(pixels: &[[u8; 4]]) -> Vec<u8> {
        pixels.iter().flatten().copied().collect()
    }

    fn straight(bgra: &[u8]) -> Vec<u8> {
        bgra.chunks_exact(4).flat_map(|pixel| [pixel[2], pixel[1], pixel[0], pixel[3]]).collect()
    }

    // ------------ Building Files ------------

    struct GifFrame {
        at: (u16, u16),
        size: (u16, u16),
        delay: u16,
        disposal: u8,
        pixels: Vec<u8>,
    }

    fn dot(index: u8) -> GifFrame {
        GifFrame { at: (0, 0), size: (1, 1), delay: 3, disposal: 1, pixels: vec![index] }
    }

    fn gif(size: (u16, u16), repeats: Option<u16>, frames: &[GifFrame]) -> Vec<u8> {
        let palette = [[0u8, 0, 0], [255, 0, 0], [0, 255, 0], [0, 0, 255]];
        let mut out = b"GIF89a".to_vec();
        out.extend(size.0.to_le_bytes());
        out.extend(size.1.to_le_bytes());
        out.extend([0xF6, 0, 0]);
        for index in 0..128 {
            out.extend(palette.get(index).copied().unwrap_or([0; 3]));
        }
        if let Some(repeats) = repeats {
            out.extend([0x21, 0xFF, 0x0B]);
            out.extend(b"NETSCAPE2.0");
            out.extend([3, 1]);
            out.extend(repeats.to_le_bytes());
            out.push(0);
        }
        for frame in frames {
            out.extend([0x21, 0xF9, 4, (frame.disposal << 2) | 1]);
            out.extend(frame.delay.to_le_bytes());
            out.extend([0, 0, 0x2C]);
            for value in [frame.at.0, frame.at.1, frame.size.0, frame.size.1] {
                out.extend(value.to_le_bytes());
            }
            out.extend([0, 7]);
            let mut codes = Vec::new();
            for chunk in frame.pixels.chunks(100) {
                codes.push(128);
                codes.extend(chunk);
            }
            codes.push(129);
            for block in codes.chunks(255) {
                out.push(block.len() as u8);
                out.extend(block);
            }
            out.push(0);
        }
        out.push(0x3B);
        out
    }

    fn riff_chunk(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = tag.to_vec();
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn three(value: u32) -> Vec<u8> {
        value.to_le_bytes()[..3].to_vec()
    }

    struct WebPFrame {
        area: (u32, u32, u32, u32),
        rgba: Vec<u8>,
        ms: u32,
        blend: bool,
    }

    fn whole(size: (u32, u32), rgba: Vec<u8>, ms: u32) -> WebPFrame {
        WebPFrame { area: (0, 0, size.0, size.1), rgba, ms, blend: false }
    }

    fn animated_webp(size: (u32, u32), loops: u16, frames: &[WebPFrame]) -> Vec<u8> {
        let mut body = b"WEBP".to_vec();
        let head = [vec![0x12, 0, 0, 0], three(size.0 - 1), three(size.1 - 1)].concat();
        body.extend(riff_chunk(b"VP8X", &head));
        body.extend(riff_chunk(b"ANIM", &[[0, 0, 0, 0].as_slice(), &loops.to_le_bytes()].concat()));
        for frame in frames {
            let (x, y, w, h) = frame.area;
            let mut file = Vec::new();
            WebPEncoder::new(&mut file).encode(&straight(&frame.rgba), w, h, ColorType::Rgba8).unwrap();
            assert_eq!(&file[12..16], b"VP8L");
            let mut payload = [three(x / 2), three(y / 2), three(w - 1), three(h - 1), three(frame.ms)].concat();
            payload.push(if frame.blend { 0 } else { 0x02 });
            payload.extend(&file[12..]);
            body.extend(riff_chunk(b"ANMF", &payload));
        }
        [b"RIFF".to_vec(), (body.len() as u32).to_le_bytes().to_vec(), body].concat()
    }

    struct PngFrame {
        area: (u32, u32, u32, u32),
        rgba: Vec<u8>,
        delay: (u16, u16),
        over: bool,
    }

    fn apng(size: (u32, u32), plays: u32, frames: &[PngFrame]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, size.0, size.1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_animated(frames.len() as u32, plays).unwrap();
        let mut writer = encoder.write_header().unwrap();
        for frame in frames {
            let (x, y, w, h) = frame.area;
            writer.set_frame_dimension(w, h).unwrap();
            writer.set_frame_position(x, y).unwrap();
            writer.set_frame_delay(frame.delay.0, frame.delay.1).unwrap();
            writer.set_blend_op(if frame.over { png::BlendOp::Over } else { png::BlendOp::Source }).unwrap();
            writer.write_image_data(&straight(&frame.rgba)).unwrap();
        }
        writer.finish().unwrap();
        bytes
    }

    fn full(size: (u32, u32), color: [u8; 4], delay: (u16, u16)) -> PngFrame {
        let rgba = rgba(&vec![color; (size.0 * size.1) as usize]);
        PngFrame { area: (0, 0, size.0, size.1), rgba, delay, over: false }
    }

    // ------------ Timing ------------

    fn run(
        play: &mut Playback,
        delays: &[u32],
        plays: Option<u32>,
        at: Instant,
        seen: bool,
        calm: bool,
    ) -> (Option<Show<usize>>, bool) {
        play.next(at, seen, calm, delays[0], |frame, played| held_step(delays, plays, frame, played))
    }

    #[test]
    fn each_frame_shows_for_its_delay_and_a_delay_of_10_ms_or_less_shows_for_100() {
        assert_eq!([delay(0), delay(10), delay(11), delay(20), delay(1500)], [100, 100, 11, 20, 1500]);
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let delays = [100, 50, 200];
        let mut play = Playback::default();
        assert_eq!(run(&mut play, &delays, None, ms(0), true, false), (None, true));
        assert_eq!(run(&mut play, &delays, None, ms(99), true, false), (None, true));
        assert_eq!(run(&mut play, &delays, None, ms(100), true, false), (Some(Show::Frame(1, 1)), true));
        assert_eq!(run(&mut play, &delays, None, ms(149), true, false), (None, true));
        assert_eq!(run(&mut play, &delays, None, ms(150), true, false), (Some(Show::Frame(2, 2)), true));
        assert_eq!(run(&mut play, &delays, None, ms(350), true, false), (Some(Show::First), true));
        assert_eq!(run(&mut play, &delays, None, ms(510), true, false), (Some(Show::Frame(2, 2)), true));
        assert_eq!(run(&mut play, &delays, None, ms(5000), true, false), (Some(Show::First), true));
        assert_eq!(run(&mut play, &delays, None, ms(5099), true, false), (None, true));
        assert_eq!(run(&mut play, &delays, None, ms(5100), true, false), (Some(Show::Frame(1, 1)), true));
    }

    #[test]
    fn a_picture_loops_for_ever_or_for_its_plays_then_holds_its_last_frame() {
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let delays = [100, 100];
        let mut twice = Playback::default();
        assert_eq!(run(&mut twice, &delays, Some(2), ms(0), true, false), (None, true));
        assert_eq!(run(&mut twice, &delays, Some(2), ms(250), true, false), (Some(Show::First), true));
        assert_eq!(run(&mut twice, &delays, Some(2), ms(300), true, false), (Some(Show::Frame(1, 1)), true));
        assert_eq!(run(&mut twice, &delays, Some(2), ms(400), true, false), (None, false));
        assert_eq!(run(&mut twice, &delays, Some(2), ms(9000), true, false), (None, false));
        assert_eq!(gif_plays(Some(b"NETSCAPE2.0"), Some(&[3, 1, 0, 0])), None);
        assert_eq!(gif_plays(Some(b"NETSCAPE2.0"), Some(&[3, 1, 2, 0])), Some(3));
        assert_eq!(gif_plays(Some(b"ANIMEXTS1.0"), Some(&[3, 1, 0, 1, 0])), Some(257));
        assert_eq!(gif_plays(Some(b"XMP DataXMP"), Some(&[3, 1, 0, 0])), Some(1));
        assert_eq!(gif_plays(None, None), Some(1));
    }

    #[test]
    fn the_clock_holds_while_a_picture_is_unseen_and_reduced_motion_shows_its_first_frame() {
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let delays = [100, 100, 100];
        let mut play = Playback::default();
        assert_eq!(run(&mut play, &delays, None, ms(0), true, false), (None, true));
        assert_eq!(run(&mut play, &delays, None, ms(150), true, false), (Some(Show::Frame(1, 1)), true));
        assert_eq!(run(&mut play, &delays, None, ms(160), false, false), (None, false));
        assert_eq!(run(&mut play, &delays, None, ms(5000), false, false), (None, false));
        assert_eq!(run(&mut play, &delays, None, ms(5010), true, false), (None, true));
        assert_eq!(run(&mut play, &delays, None, ms(5049), true, false), (None, true));
        assert_eq!(run(&mut play, &delays, None, ms(5050), true, false), (Some(Show::Frame(2, 2)), true));
        assert_eq!(run(&mut play, &delays, None, ms(5060), true, true), (Some(Show::First), false));
        assert_eq!(run(&mut play, &delays, None, ms(9000), true, true), (None, false));
        assert_eq!(run(&mut play, &delays, None, ms(9010), true, false), (None, true));
        assert_eq!(run(&mut play, &delays, None, ms(9110), true, false), (Some(Show::Frame(1, 1)), true));
    }

    #[test]
    fn a_stream_that_lags_holds_its_frame_and_shows_the_next_as_soon_as_it_is_decoded() {
        let start = Instant::now();
        let ms = |n| start + Duration::from_millis(n);
        let mut queue: VecDeque<Step<&str>> = VecDeque::new();
        let mut play = Playback::default();
        let next = |play: &mut Playback, queue: &mut VecDeque<Step<&'static str>>, at| {
            play.next(ms(at), true, false, 100, |_, _| queue.pop_front().unwrap_or(Step::Waiting))
        };
        assert_eq!(next(&mut play, &mut queue, 0), (None, true));
        assert_eq!(next(&mut play, &mut queue, 140), (None, true));
        queue.push_back(Step::Ready(1, 100, "one"));
        assert_eq!(next(&mut play, &mut queue, 150), (Some(Show::Frame(1, "one")), true));
        queue.extend([Step::Ready(2, 100, "two"), Step::Ready(3, 100, "three"), Step::Ready(4, 100, "four")]);
        assert_eq!(next(&mut play, &mut queue, 420), (Some(Show::Frame(4, "four")), true));
        assert_eq!(next(&mut play, &mut queue, 499), (None, true));
        queue.push_back(Step::Ended);
        assert_eq!(next(&mut play, &mut queue, 500), (None, false));
        assert_eq!(next(&mut play, &mut queue, 900), (None, false));
    }

    // ------------ Budgets ------------

    #[test]
    fn the_overall_budget_lets_older_spare_films_go_and_refuses_what_cannot_fit() {
        let films = [(100 * MIB, true, 5), (50 * MIB, true, 1), (10 * MIB, false, 0)];
        assert_eq!(making_room(&films, 40 * MIB, 160 * MIB), Some(vec![1]));
        assert_eq!(making_room(&films, 0, 160 * MIB), Some(Vec::new()));
        assert_eq!(making_room(&films, 100 * MIB, 160 * MIB), Some(vec![1, 0]));
        assert_eq!(making_room(&films, 151 * MIB, 160 * MIB), None);
        assert_eq!(making_room(&[(150 * MIB, false, 0)], 20 * MIB, 160 * MIB), None);
        assert_eq!(making_room(&[], 160 * MIB, 160 * MIB), Some(Vec::new()));
        assert_eq!(making_room(&[], 160 * MIB + 1, 160 * MIB), None);
        assert_eq!(making_room(&films, 40 * MIB, 80 * MIB), Some(vec![1, 0]), "half the budget on shared memory");
    }

    #[test]
    fn a_streamed_frame_is_only_halved_down_to_the_smallest_size_that_still_covers_its_box() {
        assert_eq!(stream_size((1500, 500), (1323, 441)), (1500, 500));
        assert_eq!(stream_size((1500, 500), (750, 250)), (750, 250));
        assert_eq!(stream_size((2560, 1440), (600, 150)), (640, 360));
        assert_eq!(stream_size((2560, 1440), (641, 150)), (1280, 720));
        assert_eq!(stream_size((2560, 1440), (1281, 320)), (2560, 1440));
        assert_eq!(stream_size((1, 1), (1, 1)), (1, 1));
    }

    #[test]
    fn a_stream_keeps_24_mib_or_at_most_8_and_at_least_2_frames_ahead() {
        assert_eq!(ahead((126, 126)), 8);
        assert_eq!(ahead((1500, 500)), 8);
        assert_eq!(ahead((2550, 638)), 3);
        assert_eq!(ahead((4096, 4096)), 2);
        assert_eq!(frame_bytes((1500, 500)), 3_000_000);
    }

    #[test]
    fn a_long_or_large_moving_picture_streams_and_only_a_huge_one_stays_a_still() {
        let one = |at: u16| GifFrame {
            at: (at % 4, 0),
            size: (1, 1),
            delay: 4,
            disposal: 1,
            pixels: vec![(at % 3) as u8 + 1],
        };
        let long: Vec<GifFrame> = (0..400).map(one).collect();
        let file = gif((64, 16), Some(0), &long);
        let small = decoded(&file, &want((64, 16))).unwrap();
        assert!(matches!(&small.2, Some(Reel::Held { frames, .. }) if frames.len() == 399));
        let first = GifFrame { at: (0, 0), size: (2048, 2048), delay: 5, disposal: 1, pixels: vec![1; 2048 * 2048] };
        let large = gif((2048, 2048), None, &[first, one(1), one(2)]);
        let streamed = decoded(&large, &want((2048, 2048))).unwrap();
        assert_eq!((streamed.0.w, streamed.0.h, streamed.1), (2048, 2048, (2048, 2048)));
        match &streamed.2 {
            Some(Reel::Streamed { first, plays, spec }) => {
                let got = (*first, *plays, spec.frames, spec.to, spec.bytes.len());
                assert_eq!(got, (50, Some(1), 3, (2048, 2048), large.len()));
            }
            _ => panic!("a picture whose frames pass 32 MiB streams"),
        }
        let huge = gif((4097, 4097), None, &[one(0), one(1)]);
        assert!(decoded(&huge, &want((100, 100))).is_none());
        assert!(decoded(&gif((1, 1), None, &[dot(1)]), &want((1, 1))).is_none());
    }

    #[test]
    fn a_cropped_and_zoomed_picture_fits_every_frame_to_the_size_its_box_shows() {
        let frames: Vec<GifFrame> = (0..3)
            .map(|n| GifFrame { pixels: vec![n + 1; 64 * 16], ..dot(0) })
            .map(|f| GifFrame { size: (64, 16), ..f })
            .collect();
        let file = gif((64, 16), Some(0), &frames);
        let cropped = Want { fit: Fit::Cover, zoom: 1.5, ..want((32, 8)) };
        let found = decoded(&file, &cropped).unwrap();
        let (shown, _, _) = held(&found);
        assert!(shown.iter().all(|frame| (frame.w, frame.h) == (48, 12)));
        assert_eq!([pixel(shown[0], 5, 5), pixel(shown[1], 5, 5), pixel(shown[2], 5, 5)], [RED, GREEN, BLUE]);
        let first = GifFrame { size: (2048, 1024), pixels: vec![1; 2048 * 1024], ..dot(0) };
        let big = gif((2048, 1024), None, &[first, dot(2), dot(3), dot(1), dot(2)]);
        let found = decoded(&big, &Want { fit: Fit::Cover, zoom: 2.0, ..want((1700, 425)) }).unwrap();
        assert!(
            matches!(&found.2, Some(Reel::Streamed { spec, .. }) if spec.to == (2048, 1024) && spec.want.zoom == 2.0)
        );
        let far = decoded(&big, &Want { fit: Fit::Cover, zoom: 1.0, ..want((500, 125)) }).unwrap();
        assert!(matches!(&far.2, Some(Reel::Held { .. })));
        let mut many = vec![GifFrame { size: (2048, 1024), pixels: vec![1; 2048 * 1024], ..dot(0) }];
        many.extend((0..20).map(|n| dot(n % 3 + 1)));
        let long = gif((2048, 1024), None, &many);
        let mid = decoded(&long, &Want { fit: Fit::Cover, zoom: 1.0, ..want((1000, 250)) }).unwrap();
        assert!(matches!(&mid.2, Some(Reel::Streamed { spec, .. }) if spec.to == (1024, 512)));
        assert_eq!((mid.0.w, mid.0.h), (1024, 512));
    }

    // ------------ Streams ------------

    fn drain(feed: &Feed, until: usize) -> Vec<(usize, u32, (u32, u32))> {
        let mut got = Vec::new();
        let limit = Instant::now() + Duration::from_secs(20);
        while Instant::now() < limit && got.len() < until {
            match feed.take() {
                Fed::Frame(at, ms, pixels) => got.push((at, ms, (pixels.w, pixels.h))),
                Fed::Waiting => std::thread::sleep(Duration::from_millis(2)),
                Fed::Ended => break,
            }
        }
        got
    }

    #[test]
    fn a_stream_decodes_in_order_stays_a_few_frames_ahead_loops_and_ends_after_its_plays() {
        com();
        let colors: Vec<GifFrame> =
            (0..6u8).map(|n| GifFrame { delay: 2 + u16::from(n), pixels: vec![n % 3 + 1], ..dot(0) }).collect();
        let file = gif((1, 1), Some(1), &colors);
        let spec = Arc::new(Spec {
            kind: Moving::Gif,
            bytes: Arc::from(file.as_slice()),
            natural: (1, 1),
            to: (1, 1),
            want: want((1, 1)),
            frames: 6,
        });
        let feed = Feed::start(spec.clone(), Some(2));
        std::thread::sleep(Duration::from_millis(300));
        let first = drain(&feed, 100);
        assert!(first.len() >= 8);
        let order: Vec<usize> = first.iter().map(|(at, _, _)| *at).collect();
        assert_eq!(order, [1, 2, 3, 4, 5, 0, 1, 2, 3, 4, 5]);
        assert_eq!(first[0].1, 30);
        assert_eq!(first[5].2, (0, 0));
        assert_eq!(first[6].2, (1, 1));
        assert!(matches!(feed.take(), Fed::Ended));
        let bounded = Feed::start(spec, None);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(bounded.queued(), ahead((1, 1)));
        assert!(matches!(bounded.take(), Fed::Frame(1, ..)));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(bounded.queued(), ahead((1, 1)));
        drop(bounded);
    }

    // ------------ Composing ------------

    #[test]
    fn frames_draw_over_or_replace_and_are_cleared_or_put_back_after() {
        let mut board = Board::new((2, 1));
        let whole = Area { x: 0, y: 0, w: 2, h: 1 };
        board.draw(whole, &rgba(&[RED, RED]), true);
        let saved = board.take(whole);
        board.draw(whole, &rgba(&[[0, 64, 0, 128], CLEAR]), true);
        assert_eq!(board.data, rgba(&[[0, 64, 127, 255], RED]));
        board.draw(whole, &rgba(&[[0, 64, 0, 128], CLEAR]), false);
        assert_eq!(board.data, rgba(&[[0, 64, 0, 128], CLEAR]));
        board.undo(whole, Undo::Restore, Some(saved));
        assert_eq!(board.data, rgba(&[RED, RED]));
        board.undo(Area { x: 1, y: 0, w: 5, h: 5 }, Undo::Clear, None);
        assert_eq!(board.data, rgba(&[RED, CLEAR]));
        board.draw(Area { x: 3, y: 0, w: 1, h: 1 }, &rgba(&[GREEN]), false);
        board.undo(whole, Undo::Keep, None);
        assert_eq!(board.data, rgba(&[RED, CLEAR]));
    }

    // ------------ Decoding ------------

    #[test]
    fn the_first_bytes_tell_a_moving_picture_from_a_still() {
        let two = [whole((2, 2), rgba(&[RED; 4]), 50), whole((2, 2), rgba(&[GREEN; 4]), 50)];
        assert_eq!(moving(&animated_webp((2, 2), 0, &two)), Some(Moving::WebP));
        let mut still = Vec::new();
        WebPEncoder::new(&mut still).encode(&rgba(&[RED; 4]), 2, 2, ColorType::Rgba8).unwrap();
        assert_eq!(moving(&still), None);
        assert_eq!(moving(&gif((1, 1), None, &[])), Some(Moving::Gif));
        let frames = [full((2, 2), RED, (1, 20)), full((2, 2), BLUE, (1, 20))];
        assert_eq!(moving(&apng((2, 2), 0, &frames)), Some(Moving::Png));
        let mut plain = Vec::new();
        let mut encoder = png::Encoder::new(&mut plain, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.write_header().unwrap().write_image_data(&RED).unwrap();
        assert_eq!(moving(&plain), None);
        assert_eq!(moving(&plain[..20]), None);
        assert_eq!(moving(b"RIFF\0\0\0\0WEBPVP8X"), None);
        assert_eq!(moving(b"not a picture"), None);
    }

    #[test]
    fn an_animated_gif_decodes_every_frame_with_its_place_delay_and_disposal_through_wic() {
        let file = gif(
            (4, 4),
            Some(0),
            &[
                GifFrame { at: (0, 0), size: (4, 4), delay: 5, disposal: 1, pixels: vec![1; 16] },
                GifFrame { at: (2, 2), size: (2, 2), delay: 0, disposal: 2, pixels: vec![2, 2, 2, 0] },
                GifFrame { at: (0, 0), size: (1, 1), delay: 2, disposal: 0, pixels: vec![3] },
            ],
        );
        let found = decoded(&file, &want((4, 4))).unwrap();
        assert_eq!(found.1, (4, 4));
        let (shown, delays, plays) = held(&found);
        assert_eq!((delays, plays), (vec![50, 100, 20], None));
        assert_eq!([pixel(shown[0], 0, 0), pixel(shown[0], 3, 3)], [RED, RED]);
        assert_eq!([pixel(shown[1], 2, 2), pixel(shown[1], 3, 3), pixel(shown[1], 1, 1)], [GREEN, RED, RED]);
        let last = [pixel(shown[2], 0, 0), pixel(shown[2], 2, 2), pixel(shown[2], 3, 3), pixel(shown[2], 1, 0)];
        assert_eq!(last, [BLUE, CLEAR, CLEAR, RED]);
        let small = decoded(&file, &want((2, 2))).unwrap();
        assert!(held(&small).0.iter().all(|frame| (frame.w, frame.h) == (2, 2)));
        let twice = gif((1, 1), Some(1), &[dot(1), dot(2)]);
        assert_eq!(held(&decoded(&twice, &want((1, 1))).unwrap()).2, Some(2));
    }

    #[test]
    fn an_animated_webp_composes_partial_frames_with_their_blend_and_plays() {
        let size = (4, 2);
        let frames = [
            whole(size, rgba(&[RED; 8]), 40),
            WebPFrame { area: (2, 0, 2, 2), rgba: rgba(&[GREEN; 4]), ms: 5, blend: false },
            WebPFrame { area: (0, 0, 2, 2), rgba: rgba(&[[0, 255, 0, 128]; 4]), ms: 60, blend: true },
        ];
        let found = decoded(&animated_webp(size, 3, &frames), &want(size)).unwrap();
        let (shown, delays, plays) = held(&found);
        assert_eq!((delays, plays, found.1), (vec![40, 100, 60], Some(3), size));
        assert_eq!([pixel(shown[0], 3, 1), pixel(shown[1], 3, 1), pixel(shown[1], 0, 0)], [RED, GREEN, RED]);
        let mixed = pixel(shown[2], 0, 0);
        assert!(mixed.iter().zip([0, 128, 127, 255]).all(|(found, wanted)| found.abs_diff(wanted) <= 2), "{mixed:?}");
        assert_eq!(pixel(shown[2], 3, 0), GREEN);
        let forever =
            animated_webp((2, 2), 0, &[whole((2, 2), rgba(&[RED; 4]), 30), whole((2, 2), rgba(&[GREEN; 4]), 30)]);
        assert_eq!(held(&decoded(&forever, &want((1, 1))).unwrap()).2, None);
    }

    #[test]
    fn an_apng_composes_partial_frames_with_their_delay_blend_and_plays() {
        let size = (4, 2);
        let frames = [
            full(size, RED, (1, 20)),
            PngFrame { area: (2, 0, 2, 2), rgba: rgba(&[GREEN; 4]), delay: (1, 100), over: false },
            PngFrame { area: (0, 1, 1, 1), rgba: rgba(&[[0, 0, 255, 0]]), delay: (3, 10), over: true },
        ];
        let found = decoded(&apng(size, 0, &frames), &want(size)).unwrap();
        let (shown, delays, plays) = held(&found);
        assert_eq!((delays, plays, found.1), (vec![50, 100, 300], None, size));
        assert_eq!(
            [pixel(shown[1], 3, 0), pixel(shown[1], 0, 0), pixel(shown[2], 0, 1), pixel(shown[2], 2, 1)],
            [GREEN, RED, RED, GREEN]
        );
        let counted = apng((1, 1), 4, &[full((1, 1), RED, (1, 10)), full((1, 1), GREEN, (1, 10))]);
        assert_eq!(held(&decoded(&counted, &want((1, 1))).unwrap()).2, Some(4));
    }

    #[test]
    fn a_survey_reads_format_size_and_frames_from_the_headers_alone() {
        let moving_gif = gif((300, 100), Some(0), &[dot(1), dot(2), dot(3)]);
        let found = survey(&moving_gif);
        assert_eq!((found.format, found.size, found.frames, found.still), ("GIF", Some((300, 100)), Some(3), None));
        assert_eq!(found.to_string(), "GIF 300x100, 3 frames, animating");
        let webp =
            animated_webp((2, 2), 0, &[whole((2, 2), rgba(&[RED; 4]), 30), whole((2, 2), rgba(&[GREEN; 4]), 30)]);
        assert_eq!((survey(&webp).format, survey(&webp).frames, survey(&webp).still), ("WebP", Some(2), None));
        let png = apng((2, 2), 0, &[full((2, 2), RED, (1, 20)), full((2, 2), BLUE, (1, 20))]);
        assert_eq!((survey(&png).format, survey(&png).size, survey(&png).frames), ("APNG", Some((2, 2)), Some(2)));
        let still = survey(&gif((5, 4), None, &[dot(1)]));
        assert_eq!(still.to_string(), "GIF 5x4, 1 frame, not animating: it has one frame");
        let mut avif = b"\0\0\0\x1cftypavis\0\0\0\0mif1avis".to_vec();
        avif.extend(b"\0\0\0\x14ispe\0\0\0\0\0\0\x05\xdc\0\0\x01\xf4");
        let found = survey(&avif);
        assert_eq!((found.format, found.size), ("AVIF", Some((1500, 500))));
        assert!(found.still.is_some_and(|why| why.contains("animated AVIF")));
        let jpeg = [0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, 0, 100, 0, 200, 3];
        assert_eq!(survey(&jpeg).size, Some((200, 100)));
        assert_eq!(survey(b"nothing").format, "unknown");
    }

    // ------------ Being Seen ------------

    fn embedded() -> Content {
        Content::Image(ImageLook::of(Source::Embedded { key: "gif", bytes: &[] }))
    }

    #[test]
    fn a_node_is_seen_inside_its_window_and_scroll_boxes_while_nothing_above_hides_it() {
        let (mut scene, _) = scene();
        let view = Rect { x: 0.0, y: 0.0, w: 400.0, h: 300.0 };
        let page = scene.add(scene.root(), Content::Group);
        let picture = scene.add(page, embedded());
        scene.set_rect(page, Rect { x: 0.0, y: 0.0, w: 400.0, h: 300.0 });
        scene.set_rect(picture, Rect { x: 20.0, y: 20.0, w: 84.0, h: 84.0 });
        assert!(seen(&scene, picture, view));
        scene.set_rect(picture, Rect { x: 420.0, y: 20.0, w: 84.0, h: 84.0 });
        assert!(!seen(&scene, picture, view));
        scene.set_rect(picture, Rect { x: 380.0, y: 20.0, w: 84.0, h: 84.0 });
        assert!(seen(&scene, picture, view));
        scene.set(page, Property::Opacity, 0.0);
        assert!(!seen(&scene, picture, view));
        scene.set(page, Property::Opacity, 0.6);
        assert!(seen(&scene, picture, view));
        scene.set_style(page, Style { display: Display::None, ..Style::default() });
        assert!(!seen(&scene, picture, view));
        scene.set_style(page, Style::default());
        let look = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: false };
        let viewport = scene.add(page, Content::Scroll(look));
        let content = scene.add(viewport, Content::Group);
        let inner = scene.add(content, embedded());
        scene.set_rect(viewport, Rect { x: 0.0, y: 0.0, w: 400.0, h: 200.0 });
        scene.set_rect(content, Rect { x: 0.0, y: 0.0, w: 400.0, h: 1000.0 });
        scene.set_rect(inner, Rect { x: 0.0, y: 150.0, w: 84.0, h: 84.0 });
        assert!(seen(&scene, inner, view));
        scene.set_rect(inner, Rect { x: 0.0, y: 600.0, w: 84.0, h: 84.0 });
        assert!(!seen(&scene, inner, view));
        scene.remove(page);
        assert!(!seen(&scene, picture, view));
    }

    #[test]
    fn a_resting_launcher_rolls_nothing_and_waking_it_does_not_roll_without_a_moving_picture() {
        crate::thread::seat::take();
        crate::thread::seat::enter(|ui| {
            rest(ui, true);
            assert!(!rolling());
            rest(ui, false);
            kick(ui);
            assert!(!rolling());
            roll(ui, Instant::now());
            assert!(!rolling());
        });
    }
}
