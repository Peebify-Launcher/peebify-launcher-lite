// ------------ Animated Image Tests ------------
// Timing, looping, pausing and reduced motion; streams that lag, loop and stay bounded; the budgets; crops; composing
// partial frames; tiny GIF, WebP and APNG files built here and decoded for real; surveys; when a node counts as seen.

use std::time::{Duration, Instant};

use image_webp::{ColorType, WebPEncoder};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

use super::*;
use crate::decode::Filters;
use crate::flush::tests::scene;
use crate::image::film::{held_step, making_room, rest, roll, rolling, seen, Playback, Show, Step};
use crate::image::{kick, Fit, ImageLook, Source};
use crate::look::{Content, Display, Style};
use crate::scene::Property;
use crate::scroll::{Axis, Bar, ScrollLook};
use crate::Rect;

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
    assert_eq!(making_room(&films, 40 * MIB), Some(vec![1]));
    assert_eq!(making_room(&films, 0), Some(Vec::new()));
    assert_eq!(making_room(&films, 100 * MIB), Some(vec![1, 0]));
    assert_eq!(making_room(&films, 151 * MIB), None);
    assert_eq!(making_room(&[(150 * MIB, false, 0)], 20 * MIB), None);
    assert_eq!(making_room(&[], 160 * MIB), Some(Vec::new()));
    assert_eq!(making_room(&[], 160 * MIB + 1), None);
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
    let one =
        |at: u16| GifFrame { at: (at % 4, 0), size: (1, 1), delay: 4, disposal: 1, pixels: vec![(at % 3) as u8 + 1] };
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
    assert!(matches!(&found.2, Some(Reel::Streamed { spec, .. }) if spec.to == (2048, 1024) && spec.want.zoom == 2.0));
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
    let forever = animated_webp((2, 2), 0, &[whole((2, 2), rgba(&[RED; 4]), 30), whole((2, 2), rgba(&[GREEN; 4]), 30)]);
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
    let webp = animated_webp((2, 2), 0, &[whole((2, 2), rgba(&[RED; 4]), 30), whole((2, 2), rgba(&[GREEN; 4]), 30)]);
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
