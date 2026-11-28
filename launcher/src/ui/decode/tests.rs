// ------------ Decoding Tests ------------
// The fit, position, mirror, crop and filter maths, format sniffing, and tiny WebP and PNG images decoded for real.
// Also the reduced size a thumbnail's JPEG is read at, the workers' one coalesced wake-up, and unwanted jobs dropped.

use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

use image_webp::{ColorType, WebPEncoder};

use super::*;

const PNG: [u8; 132] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00,
    0x00, 0x03, 0x00, 0x00, 0x00, 0x02, 0x08, 0x06, 0x00, 0x00, 0x00, 0x9d, 0x74, 0x66, 0x1a, 0x00, 0x00, 0x00,
    0x01, 0x73, 0x52, 0x47, 0x42, 0x00, 0xae, 0xce, 0x1c, 0xe9, 0x00, 0x00, 0x00, 0x04, 0x67, 0x41, 0x4d, 0x41,
    0x00, 0x00, 0xb1, 0x8f, 0x0b, 0xfc, 0x61, 0x05, 0x00, 0x00, 0x00, 0x09, 0x70, 0x48, 0x59, 0x73, 0x00, 0x00,
    0x0e, 0xc3, 0x00, 0x00, 0x0e, 0xc3, 0x01, 0xc7, 0x6f, 0xa8, 0x64, 0x00, 0x00, 0x00, 0x19, 0x49, 0x44, 0x41,
    0x54, 0x18, 0x57, 0x63, 0xf8, 0xcf, 0xc0, 0xf0, 0x1f, 0x0c, 0x19, 0xfe, 0xff, 0x67, 0xf8, 0x0f, 0x01, 0x0d,
    0x0c, 0x40, 0x00, 0x00, 0xb2, 0xe9, 0x0d, 0x74, 0xa5, 0x23, 0xbe, 0xfa, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];
const PLAIN: Filters = Filters { gray: false, saturate: 1.0, blur: 0.0, dim: 0.0 };

fn want(area: (u32, u32), fit: Fit) -> Want {
    Want { area, fit, zoom: 1.0, filters: PLAIN, thumb: false }
}

fn solid(w: u32, h: u32, pixel: [u8; 4]) -> Pixels {
    Pixels { w, h, data: (0..w * h).flat_map(|_| pixel).collect() }
}

fn key(name: &'static str) -> Key {
    Key::of(&ImageLook::of(Source::Embedded { key: name, bytes: &[] }), (4, 4), 1.0).unwrap()
}

fn near(found: (f32, f32), expected: (f32, f32)) -> bool {
    (found.0 - expected.0).abs() < 0.01 && (found.1 - expected.1).abs() < 0.01
}

#[test]
fn an_image_is_decoded_at_its_shown_size_and_never_above_its_own() {
    assert!(near(shown_size((1920, 1080), (300.0, 300.0), Fit::Cover, 1.0), (533.33, 300.0)));
    assert!(near(shown_size((1920, 1080), (300.0, 300.0), Fit::Contain, 1.0), (300.0, 168.75)));
    assert!(near(shown_size((1920, 1080), (300.0, 100.0), Fit::Fill, 1.0), (300.0, 100.0)));
    assert!(near(shown_size((100, 50), (100.0, 50.0), Fit::Cover, 1.5), (150.0, 75.0)));
    assert_eq!(decoded_size((1920, 1080), &want((300, 300), Fit::Cover)), (533, 300));
    assert_eq!(decoded_size((1920, 1080), &want((414, 162), Fit::Contain)), (288, 162));
    assert_eq!(decoded_size((256, 256), &want((1000, 600), Fit::Cover)), (256, 256));
    assert_eq!(decoded_size((640, 360), &want((1280, 200), Fit::Fill)), (640, 200));
    assert_eq!(decoded_size((900, 1600), &Want { zoom: 1.4, ..want((300, 169), Fit::Cover) }), (420, 747));
    assert_eq!(decoded_size((0, 0), &want((10, 10), Fit::Cover)), (1, 1));
}

fn embedded(name: &'static str) -> ImageLook {
    ImageLook::of(Source::Embedded { key: name, bytes: &[] })
}

fn placed(found: Spot, x: f32, y: f32, w: f32, h: f32) {
    assert_eq!((found.x, found.y, found.w, found.h), (x, y, w, h));
}

#[test]
fn cover_contain_and_fill_follow_object_fit_and_object_position() {
    let look = embedded("wall");
    let at = |at| ImageLook { at, ..look.clone() };
    placed(spot((1920, 1080), (300, 300), &look), -117.0, 0.0, 534.0, 300.0);
    placed(spot((1920, 1080), (300, 300), &at((0.0, 0.0))), 0.0, 0.0, 533.0, 300.0);
    placed(spot((1920, 1080), (300, 300), &at((1.0, 0.5))), -233.0, 0.0, 533.0, 300.0);
    let contain = ImageLook { fit: Fit::Contain, ..look.clone() };
    placed(spot((1920, 1080), (300, 300), &contain), 0.0, 66.0, 300.0, 168.0);
    placed(spot((900, 1600), (300, 300), &contain), 66.0, 0.0, 168.0, 300.0);
    placed(spot((64, 64), (40, 20), &ImageLook { fit: Fit::Fill, ..look.clone() }), 0.0, 0.0, 40.0, 20.0);
    assert!(!spot((64, 64), (40, 20), &look).flip);
}

#[test]
fn a_mirror_flips_about_the_box_and_a_crop_moves_by_fractions_then_zooms_about_the_middle() {
    let look = ImageLook { at: (0.0, 0.5), ..embedded("clip") };
    let mirrored = spot((1920, 1080), (300, 300), &ImageLook { mirror: true, ..look.clone() });
    assert!(mirrored.flip);
    placed(mirrored, -233.0, 0.0, 533.0, 300.0);
    let banner = ImageLook { crop: Some((0.1, -0.25, 1.5)), ..embedded("banner") };
    placed(spot((400, 100), (400, 100), &banner), -60.0, -50.0, 600.0, 150.0);
    let still = ImageLook { crop: Some((0.0, 0.0, 1.0)), ..embedded("banner") };
    placed(spot((400, 100), (400, 100), &still), 0.0, 0.0, 400.0, 100.0);
    let tiny = ImageLook { crop: Some((0.0, 0.0, 0.0)), ..embedded("banner") };
    assert_eq!(tiny.zoom(), 0.01);
}

#[test]
fn gray_saturate_and_dim_follow_the_css_filter_matrices_on_premultiplied_pixels() {
    let mut gray = solid(1, 1, [0, 0, 255, 255]);
    filter(&mut gray, &Filters { gray: true, ..PLAIN }, 1.0);
    assert_eq!(gray.data, [54, 54, 54, 255]);
    let mut half = solid(1, 1, [0, 128, 0, 128]);
    filter(&mut half, &Filters { gray: true, saturate: 3.0, ..PLAIN }, 1.0);
    assert_eq!(half.data, [92, 92, 92, 128]);
    let mut rich = solid(1, 1, [40, 80, 200, 255]);
    filter(&mut rich, &Filters { saturate: 1.5, ..PLAIN }, 1.0);
    assert_eq!(rich.data, [9, 69, 249, 255]);
    let mut same = solid(2, 1, [40, 80, 200, 255]);
    filter(&mut same, &PLAIN, 2.0);
    assert_eq!(same, solid(2, 1, [40, 80, 200, 255]));
    let mut dimmed = solid(1, 1, [100, 200, 255, 255]);
    filter(&mut dimmed, &Filters { dim: 0.45, ..PLAIN }, 1.0);
    assert_eq!(dimmed.data, [55, 110, 140, 255]);
    let identity = saturation(1.0);
    for (row, line) in identity.iter().enumerate() {
        for (column, weight) in line.iter().enumerate() {
            assert!((weight - f32::from(u8::from(row == column))).abs() < 1e-6);
        }
    }
}

#[test]
fn a_blur_spreads_a_point_evenly_fades_into_the_edges_and_scales_with_the_decoded_size() {
    assert_eq!(radii(0.0), [0, 0, 0]);
    assert_eq!(radii(6.0), [5, 5, 6]);
    assert_eq!(radii(54.0), [53, 53, 54]);
    let mut point = solid(21, 21, [0, 0, 0, 0]);
    point.data[(10 * 21 + 10) * 4..][..4].copy_from_slice(&[255, 255, 255, 255]);
    filter(&mut point, &Filters { blur: 1.5, ..PLAIN }, 21.0);
    let at = |x: usize, y: usize| point.data[(y * 21 + x) * 4 + 3];
    assert!(at(10, 10) > at(11, 10) && at(11, 10) > at(13, 10));
    assert_eq!((at(9, 10), at(10, 9), at(10, 11)), (at(11, 10), at(11, 10), at(11, 10)));
    assert_eq!(at(0, 0), 0);
    let mut edge = solid(9, 9, [200, 200, 200, 200]);
    filter(&mut edge, &Filters { blur: 1.0, ..PLAIN }, 9.0);
    let alpha = |x: usize, y: usize| edge.data[(y * 9 + x) * 4 + 3];
    assert_eq!((alpha(0, 4), alpha(4, 4), alpha(0, 0)), (133, 200, 89));
    let mut halved = solid(9, 9, [200, 200, 200, 200]);
    filter(&mut halved, &Filters { blur: 2.0, ..PLAIN }, 18.0);
    assert_eq!(halved, edge);
}

#[test]
fn the_first_bytes_name_webp_and_avif_and_leave_the_rest_to_wic() {
    assert_eq!(kind(b"RIFF\x10\0\0\0WEBPVP8L"), Kind::WebP);
    assert_eq!(kind(b"\0\0\0\x1cftypavif\0\0"), Kind::Avif);
    assert_eq!(kind(b"\0\0\0\x1cftypavis\0\0"), Kind::Avif);
    assert_eq!(kind(&PNG), Kind::Other);
    assert_eq!(kind(b"RIFF"), Kind::Other);
    let mut slot = None;
    let avif = b"\0\0\0\x1cftypavif\0\0\0\0";
    let refused = from_bytes(&mut slot, avif, &|| Arc::from(&avif[..]), &want((4, 4), Fit::Cover));
    assert!(refused.unwrap_err().contains("AVIF"));
}

#[test]
fn a_tiny_webp_decodes_in_rust_to_premultiplied_bgra() {
    let rgba = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128];
    let mut bytes = Vec::new();
    WebPEncoder::new(&mut bytes).encode(&rgba, 2, 2, ColorType::Rgba8).unwrap();
    assert_eq!(kind(&bytes), Kind::WebP);
    let pixels = webp(&bytes).unwrap();
    assert_eq!((pixels.w, pixels.h), (2, 2));
    assert_eq!(pixels.data, [0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 128, 128, 128, 128]);
    let opaque = [10, 20, 30, 40, 50, 60];
    let mut bytes = Vec::new();
    WebPEncoder::new(&mut bytes).encode(&opaque, 2, 1, ColorType::Rgb8).unwrap();
    assert_eq!(webp(&bytes).unwrap().data, [30, 20, 10, 255, 60, 50, 40, 255]);
    assert!(webp(b"RIFF\0\0\0\0WEBPjunk").is_err());
}

#[test]
fn a_tiny_png_decodes_through_wic_and_is_fitted_to_its_box() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let mut slot = None;
    let factory = factory(&mut slot).unwrap();
    let (pixels, natural) = wic(&factory, &PNG, &want((30, 20), Fit::Cover)).unwrap();
    assert_eq!(natural, (3, 2));
    assert_eq!((pixels.w, pixels.h), (3, 2));
    let top = [0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255];
    assert_eq!(pixels.data[..12], top);
    assert_eq!(pixels.data[12..16], [255, 255, 255, 255]);
    assert!(pixels.data[16..20].iter().all(|channel| channel.abs_diff(128) <= 1));
    assert_eq!(pixels.data[20..], [0, 0, 0, 0]);
    let (small, _) = wic(&factory, &PNG, &want((1, 1), Fit::Contain)).unwrap();
    assert_eq!((small.w, small.h), (1, 1));
    let shrunk = resized(solid(8, 4, [9, 9, 9, 255]), &want((4, 4), Fit::Contain));
    assert_eq!((shrunk.w, shrunk.h, shrunk.data[..4].to_vec()), (4, 2, vec![9, 9, 9, 255]));
    assert!(wic(&factory, b"not an image at all", &want((4, 4), Fit::Cover)).is_err());
    let embedded = Source::Embedded { key: "png", bytes: &PNG };
    let done =
        decode(&mut slot, Job { key: key("png"), source: embedded, want: want((3, 2), Fit::Fill), idle: false });
    assert_eq!((done.natural, done.pixels.map(|pixels| (pixels.w, pixels.h))), (Some((3, 2)), Some((3, 2))));
    let missing = Source::File(std::env::temp_dir().join("peebify-no-such-image.png"));
    let failed =
        decode(&mut slot, Job { key: key("missing"), source: missing, want: want((3, 2), Fit::Fill), idle: false });
    assert!(failed.pixels.is_none() && failed.natural.is_none());
}

fn instant(_: &mut Option<IWICImagingFactory>, job: Job) -> Done {
    Done { key: job.key, natural: Some((1, 1)), pixels: None, reel: None }
}

fn settled(pool: &Pool, count: usize) {
    let until = Instant::now() + Duration::from_secs(10);
    while lock(&pool.shared.done).len() < count && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(lock(&pool.shared.done).len(), count);
}

#[test]
fn a_burst_of_finished_jobs_wakes_the_ui_thread_once_until_it_takes_them() {
    let woken = Arc::new(AtomicUsize::new(0));
    let counted = woken.clone();
    let wake = move || {
        counted.fetch_add(1, Ordering::SeqCst);
    };
    let mut pool = Pool::with(Box::new(wake), instant);
    let job = |name| {
        let source = Source::Embedded { key: name, bytes: &[] };
        Job { key: key(name), source, want: want((4, 4), Fit::Cover), idle: false }
    };
    for _ in 0..20 {
        pool.submit(job("burst"));
    }
    assert_eq!(pool.workers, WORKERS);
    settled(&pool, 20);
    assert_eq!(woken.load(Ordering::SeqCst), 1);
    assert_eq!(pool.take().len(), 20);
    pool.submit(job("later"));
    settled(&pool, 1);
    assert_eq!(woken.load(Ordering::SeqCst), 2);
    let taken = pool.take();
    assert_eq!((taken.len(), taken[0].key.clone()), (1, key("later")));
    pool.nudge();
    assert_eq!(woken.load(Ordering::SeqCst), 3);
}

#[test]
fn a_job_a_node_waits_for_goes_ahead_of_idle_ones_and_a_wanted_idle_job_moves_up() {
    let job = |name, idle| {
        let source = Source::Embedded { key: name, bytes: &[] };
        Job { key: key(name), source, want: want((4, 4), Fit::Cover), idle }
    };
    let mut jobs = VecDeque::new();
    for (name, idle) in [("warm 1", true), ("shown 1", false), ("warm 2", true), ("shown 2", false)] {
        queue(&mut jobs, job(name, idle));
    }
    let order = |jobs: &VecDeque<Job>| jobs.iter().map(|job| job.key.clone()).collect::<Vec<_>>();
    assert_eq!(order(&jobs), [key("shown 1"), key("shown 2"), key("warm 1"), key("warm 2")]);
    let pool = Pool::with(Box::new(|| {}), instant);
    *lock(&pool.shared.jobs) = jobs;
    pool.hurry(&key("warm 2"));
    pool.hurry(&key("shown 1"));
    let jobs = lock(&pool.shared.jobs);
    assert_eq!(order(&jobs), [key("shown 1"), key("shown 2"), key("warm 2"), key("warm 1")]);
    assert!(!jobs[2].idle && jobs[3].idle);
}

#[test]
fn a_queued_job_no_node_wants_is_dropped_and_the_others_keep_their_order() {
    let job = |name, idle| {
        let source = Source::Embedded { key: name, bytes: &[] };
        Job { key: key(name), source, want: want((4, 4), Fit::Cover), idle }
    };
    let mut jobs = VecDeque::new();
    for (name, idle) in [("a", false), ("b", false), ("warm", true), ("c", false)] {
        queue(&mut jobs, job(name, idle));
    }
    let gone = [key("b"), key("warm"), key("missing")];
    let dropped = dropped(&mut jobs, |job| !job.idle && gone.contains(&job.key));
    assert_eq!(dropped, [key("b")]);
    let kept: Vec<Key> = jobs.iter().map(|job| job.key.clone()).collect();
    assert_eq!(kept, [key("a"), key("c"), key("warm")]);
    assert!(dropped_all(&mut jobs).len() == 3 && jobs.is_empty());
}

fn dropped_all(jobs: &mut VecDeque<Job>) -> Vec<Key> {
    dropped(jobs, |_| true)
}

#[test]
fn a_thumbnails_jpeg_is_read_at_the_smallest_eighth_quarter_or_half_still_twice_its_size() {
    assert!(jpeg(&[0xFF, 0xD8, 0xFF, 0xE0]) && !jpeg(&[0x89, 0x50, 0x4E, 0x47]) && !jpeg(&[0xFF]));
    assert_eq!(reduction((3840, 2160), (320, 180)), 4);
    assert_eq!(reduction((3840, 2160), (240, 135)), 8);
    assert_eq!(reduction((3840, 2160), (960, 540)), 2);
    assert_eq!(reduction((3840, 2160), (1280, 720)), 1);
    assert_eq!(reduction((1000, 100), (200, 40)), 1);
    assert_eq!(reduction((0, 0), (1, 1)), 1);
}
