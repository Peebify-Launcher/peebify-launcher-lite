// ------------ Compose Tests ------------
// A real compositor and real devices behind windows that are never shown, for every call the canvas takes, and the
// box maths on the CPU: gradient lines and stops, stripes, dashes, borders on some sides and corners one by one.

use std::borrow::Cow;
use std::f32::consts::PI;
use std::mem::ManuallyDrop;
use std::time::Duration;

use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_SIZE_U};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_MAP_OPTIONS_READ,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;

use super::boxes::{
    cast, dashes, even, fitted, length, line, ramp, shade, stripes, trace, Figure, Outline, Shade, Shadowed, Step,
    CLEAR,
};
use super::*;
use crate::devices::Notice;
use crate::flush::Later;
use crate::glass::GlassLook;
use crate::look::{Border, Corners, Fill, Shadow, Sides};
use crate::motion::Timed;
use crate::runs::Trim;
use crate::scene::NodeState;
use crate::spring::Spring;
use crate::stage::{self, Stage};
use crate::text::{Font, LineHeight, TextLook};
use crate::thread::seat;
use crate::{surface, Curve};

const EASE: Timed = Timed { curve: Curve { x1: 0.25, y1: 0.1, x2: 0.25, y2: 1.0 }, ms: 160 };
const THUMB: Spring = Spring { stiffness: 500.0, damping: 35.0 };

fn title(tag: &str) -> String {
    format!("peebify-ui-test-{}-{tag}", std::process::id())
}

fn words(text: &str) -> TextLook {
    TextLook {
        text: text.to_string(),
        font: Font { stack: &["Segoe UI Variable Text", "Segoe UI"], size: 13.0, weight: 400 },
        color: Color { r: 255, g: 255, b: 255, a: 0.9 },
        wrap: None,
        centered: true,
        line_height: LineHeight::Times(1.35),
        tracking_em: 0.0,
        trim: Trim::None,
        runs: Vec::new(),
        tabular: false,
        upper: false,
        language: Cow::Borrowed("en-us"),
        break_anywhere: false,
    }
}

fn plate(shadowed: bool) -> BoxLook {
    let black = Color { r: 0, g: 0, b: 0, a: 0.8 };
    let shadow = Shadow { dx: 0.0, dy: 10.0, blur: 30.0, spread: -10.0, color: black, inset: false };
    let white = Color { r: 255, g: 255, b: 255, a: 0.1 };
    BoxLook {
        fill: Fill::Solid(Color { r: 10, g: 10, b: 14, a: 0.92 }),
        border: Some(Border { width: 1.0, color: white, sides: Sides::all(), dashed: false }),
        radius: Corners::all(10.0),
        shadows: shadowed.then_some(shadow).into_iter().collect(),
    }
}

fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

fn top(host: &ContainerVisual) -> ContainerVisual {
    host.Children().unwrap().into_iter().next().unwrap().cast().unwrap()
}

fn widths(host: &ContainerVisual) -> Vec<f32> {
    top(host).Children().unwrap().into_iter().map(|visual| visual.Size().unwrap().X).collect()
}

#[test]
fn a_real_compositor_takes_every_call_a_scene_makes() {
    let running = seat::started();
    seat::ask(&running, |ui| {
        let rect = Px { x: 0, y: 0, w: 64, h: 64 };
        let window = surface::open_overlay(ui, &title("canvas"), rect, |_, _, _| {}).unwrap();
        let host = surface::root(ui, window).unwrap();
        let compositor = host.Compositor().unwrap();
        let (set, brush) = (compositor.CreatePropertySet().unwrap(), compositor.CreateColorBrush().unwrap());
        for (index, name) in ["Hover", "Press"].into_iter().enumerate() {
            set.InsertScalar(&HSTRING::from(name), 0.5).unwrap();
            carry(&set, "Fill", index, plate(false).border.unwrap().color).unwrap();
        }
        carry(&set, "Fill", 2, CLEAR).unwrap();
        express(&compositor, &set, &brush, "Color", &mixed("Fill")).unwrap();
        let scene = Stage::of(ui).scene(window).unwrap();
        let now = Instant::now();
        let toast = scene.add(scene.root(), Content::Group);
        let panel = scene.add(toast, Content::Box(plate(true)));
        let label = scene.add(toast, Content::Text(words("Screenshot saved")));
        let small = BoxLook { radius: Corners::all(3.5), border: None, ..plate(false) };
        let dot = scene.add(scene.root(), Content::Box(small));
        scene.set_rect(toast, at(100.0, 200.0, 300.0, 38.0));
        scene.set_rect(panel, at(0.0, 0.0, 300.0, 38.0));
        scene.set_rect(label, at(17.0, 10.0, 266.0, 17.55));
        scene.set_rect(dot, at(500.0, 300.0, 7.0, 7.0));
        scene.set(toast, Property::OffsetY, 6.0);
        scene.animate(toast, &[(Property::Opacity, 0.0), (Property::OffsetY, 0.0)], EASE);
        scene.arrange(1.5);
        scene.paint(None, true, &mut |_, _| Ok(None));
        assert_eq!(scene.reveal(now).len(), 1);
        assert_eq!((host.Children().unwrap().Count().unwrap(), widths(&host)), (1, vec![450.0, 11.0]));
        let first = scene.insert(scene.root(), 0, Content::Group);
        scene.set_rect(first, at(0.0, 0.0, 20.0, 20.0));
        scene.set_origin(dot, (0.0, 1.0));
        scene.animate(dot, &[(Property::Scale, 1.2), (Property::Rotation, 45.0), (Property::OffsetX, 4.0)], THUMB);
        scene.animate(dot, &[(Property::EdgeLeft, 2.0), (Property::EdgeRight, -2.0)], THUMB);
        scene.animate(dot, &[(Property::ScaleY, 1.9)], Timed { ms: 147, ..EASE });
        scene.animate_after(dot, &[(Property::ScaleY, 1.0)], Timed { ms: 273, ..EASE }, Duration::from_millis(147));
        scene.animate(dot, &[(Property::Glass, 0.5), (Property::ClipProgress, 1.0)], EASE);
        let lighter = BoxLook { fill: Fill::Solid(Color { r: 40, g: 40, b: 44, a: 0.92 }), ..plate(true) };
        let states = States { hover: Some(Content::Box(lighter)), press: None, press_scale: Some(0.97), ms: 150 };
        scene.set_states(panel, states);
        scene.set_state(panel, NodeState { hovered: true, pressed: true, ..NodeState::default() });
        scene.set_clip(toast, Clip::Rounded(Corners::all(9.0)));
        scene.set_clip(dot, Clip::Mask(Fill::None));
        scene.arrange(1.5);
        let started = scene.reveal(now);
        assert!(started.len() >= 2, "{started:?}");
        assert_eq!(widths(&host), [30.0, 450.0, 11.0]);
        scene.reorder(first, 2);
        scene.arrange(1.5);
        assert_eq!(widths(&host), [450.0, 11.0, 30.0]);
        for later in started {
            if let Later::Tidy(node, run, _) = later {
                scene.tidy(node, run);
            }
        }
        scene.set(dot, Property::Scale, 1.0);
        scene.stop(dot, Property::Rotation);
        scene.reveal(now);
        scene.arrange(1.25);
        scene.set_content(panel, Content::Box(plate(false)));
        scene.set_content(label, Content::Text(TextLook { wrap: Some(200.0), ..words("Recording saved") }));
        scene.hide_until_drawn(toast, true);
        scene.arrange(1.25);
        scene.paint(None, true, &mut |_, _| Ok(None));
        scene.reveal(now);
        scene.remove(toast);
        scene.arrange(1.25);
        assert_eq!(widths(&host), [9.0, 25.0]);
        assert!(scene.sound());
        surface::close(ui, window);
        assert!(Stage::of(ui).scene(window).is_none());
    });
    assert!(running.stop(Duration::from_secs(10)));
}

#[test]
fn a_drawn_shadow_shows_below_its_box_and_is_cut_out_under_it() {
    let running = seat::started();
    let (alphas, corners) = seat::ask(&running, |ui| {
        let rect = Px { x: 0, y: 0, w: 64, h: 64 };
        let window = surface::open_overlay(ui, &title("shadow"), rect, |_, _, _| {}).unwrap();
        let compositor = surface::compositor(ui);
        let notice = Notice { poster: ui.poster(), removed: |_, _| {} };
        let shared = stage::devices(ui);
        let mut devices = shared.borrow_mut();
        let start = Instant::now();
        for round in 0..5 {
            devices.update(true, start + Duration::from_secs(10 * round), compositor.as_ref(), &notice);
            if devices.current().is_some() {
                break;
            }
        }
        let lent = devices.current().unwrap().surface(crate::devices::HANDED_KEY, 8, 8).unwrap();
        let interop: ICompositionDrawingSurfaceInterop = lent.cast().unwrap();
        let mut offset = POINT::default();
        let borrowed: ID2D1DeviceContext = unsafe { interop.BeginDraw(None, &mut offset) }.unwrap();
        let device = unsafe { borrowed.GetDevice() }.unwrap();
        unsafe { interop.EndDraw() }.unwrap();
        let free = TextLook { wrap: Some(100_000.0), centered: false, ..words("Language") };
        let inked =
            Text::default().draw(devices.current().unwrap(), 7, &free, None, 1.5, (0.0, 0.0)).map(|drawn| drawn.width);
        assert!(inked.is_ok_and(|width| width > 40 && width < 120), "{inked:?}");
        devices.current().unwrap().forget(7);
        let toast = shade((450, 57), &plate(true), 1.5).unwrap();
        let shape = Outline { left: 79.0, top: 79.0, right: 499.0, bottom: 106.0, radii: [0.0; 4] };
        let expected = (
            Px { x: -64, y: -49, w: 578, h: 185 },
            vec![Shadowed { shape, sigma: 22.5, color: Color { r: 0, g: 0, b: 0, a: 0.8 } }],
            Outline { left: 64.0, top: 49.0, right: 514.0, bottom: 106.0, radii: [15.0; 4] },
        );
        assert_eq!((toast.area, toast.casts.clone(), toast.hole), expected);
        assert!(toast.insets.is_empty());
        assert_eq!(shade((450, 57), &plate(false), 1.5), None);
        assert_eq!(shade((30, 30), &plate(true), 1.5).unwrap().area, Px::default());
        let thin = (stroke(1.0, 1.75), stroke(0.5, 1.0), stroke(1.0, 2.5), fit(&Corners::all(3.5), (7, 7), 2.0));
        assert_eq!(thin, (1.0, 1.0, 2.0, [3.5; 4]));
        let dark = Color { r: 0, g: 0, b: 0, a: 1.0 };
        let wide = Shadow { dx: 0.0, dy: 0.0, blur: 2.0, spread: 4.0, color: dark, inset: false };
        let tab = BoxLook { radius: Corners { tl: 10.0, ..Corners::default() }, shadows: vec![wide], ..plate(false) };
        let tabbed = shade((60, 30), &tab, 1.5).unwrap();
        assert_eq!(tabbed.area, Px { x: -12, y: -12, w: 84, h: 54 });
        let context = unsafe { device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }.unwrap();
        let spots = [(289, 91), (71, 56), (289, 109), (289, 136), (65, 105), (2, 2)];
        let alphas = read(&context, &toast, &spots);
        let corners = read(&context, &tabbed, &[(42, 27), (71, 13), (13, 13)]);
        devices.release();
        drop(devices);
        surface::close(ui, window);
        (alphas, corners)
    });
    let [under, under_corner, below, further, round_corner, far] = alphas[..] else {
        panic!("{alphas:?}");
    };
    assert_eq!((under, under_corner), (0, 0), "{alphas:?}");
    assert!((69..=75).contains(&below) && (15..=20).contains(&further), "{alphas:?}");
    assert!(round_corner > 5 && far < 3, "{alphas:?}");
    assert!(corners[0] == 0 && corners[1] == 0 && corners[2] > 50, "{corners:?}");
    assert!(running.stop(Duration::from_secs(10)));
}

fn read(context: &ID2D1DeviceContext, shade: &Shade, spots: &[(usize, usize)]) -> Vec<u8> {
    let bitmap = |options| D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: options,
        colorContext: ManuallyDrop::new(None),
    };
    let size = D2D_SIZE_U { width: shade.area.w as u32, height: shade.area.h as u32 };
    unsafe {
        let target = context.CreateBitmap(size, None, 0, &bitmap(D2D1_BITMAP_OPTIONS_TARGET)).unwrap();
        context.SetTarget(&target);
        context.BeginDraw();
        cast(context, shade, POINT::default()).unwrap();
        context.EndDraw(None, None).unwrap();
        let options = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
        let read = context.CreateBitmap(size, None, 0, &bitmap(options)).unwrap();
        read.CopyFromBitmap(None, &target, None).unwrap();
        let mapped = read.Map(D2D1_MAP_OPTIONS_READ).unwrap();
        let found = spots.iter().map(|(x, y)| *mapped.bits.add(y * mapped.pitch as usize + x * 4 + 3)).collect();
        read.Unmap().unwrap();
        found
    }
}

#[test]
fn every_channel_names_its_value_and_the_targets_that_read_it() {
    for (at, property) in PROPERTIES.iter().enumerate() {
        assert_eq!(slot(Channel::Value(*property)), at);
        assert_eq!(NAMES[at], format!("{property:?}"));
    }
    assert_eq!((slot(Channel::Hover), slot(Channel::Press)), (13, 14));
    assert_eq!(targets(Channel::Value(Property::OffsetX)), OFFSET);
    assert_eq!(targets(Channel::Value(Property::Glass)), GLASS);
    assert_eq!(targets(Channel::Value(Property::Blur)), BLUR);
    assert_eq!(targets(Channel::Value(Property::ClipRadius)), 0);
    assert_eq!(targets(Channel::Press), COLORS | SCALE);
    let grey = Color { r: 100, g: 100, b: 100, a: 0.5 };
    assert_eq!(mix(CLEAR, grey, 0.5), Color { r: 100, g: 100, b: 100, a: 0.25 });
    let white = Color { r: 255, g: 255, b: 255, a: 1.0 };
    assert_eq!(mix(grey, white, 0.5), Color { r: 203, g: 203, b: 203, a: 0.75 });
    assert_eq!((mix(grey, white, 0.0), mix(grey, white, 1.0), mix(CLEAR, CLEAR, 0.5)), (grey, white, CLEAR));
    let text = mixed("Fill");
    assert!(text.starts_with("ColorRGB(Lerp(Lerp(p.Fill0A, p.Fill1A, p.Hover), p.Fill2A, p.Press) * 255, "));
    assert!(text.contains("Lerp(Lerp(p.Fill0R, p.Fill1R, p.Hover), p.Fill2R, p.Press) / Max("));
    let states = States { hover: Some(Content::Text(TextLook { color: grey, ..words("x") })), ..States::default() };
    let text = Looks::of(&Content::Text(TextLook { color: Color { a: 1.0, ..grey }, ..words("x") }), &states);
    assert_eq!((text.ink, text.press), ([1.0, 0.5, 0.5], 1.0));
    let lit = BoxLook { fill: Fill::Solid(grey), ..plate(false) };
    let pressed = States { hover: Some(Content::Box(lit)), press_scale: Some(0.97), ..States::default() };
    let boxed = Looks::of(&Content::Box(plate(false)), &pressed);
    assert_eq!((boxed.fill[1], boxed.fill[2], boxed.press), (grey, grey, 0.97));
    assert_eq!(boxed.fill[0], Color { r: 10, g: 10, b: 14, a: 0.92 });
}

fn close(found: (f32, f32), wanted: (f32, f32)) -> bool {
    (found.0 - wanted.0).abs() < 1e-3 && (found.1 - wanted.1).abs() < 1e-3
}

fn kids(visual: &ContainerVisual) -> i32 {
    visual.Children().unwrap().Count().unwrap()
}

#[test]
fn glass_gradients_dashes_and_a_blurred_group_take_a_real_compositor() {
    let running = seat::started();
    seat::ask(&running, |ui| {
        let rect = Px { x: 0, y: 0, w: 64, h: 64 };
        let window = surface::open_overlay(ui, &title("glass"), rect, |_, _, _| {}).unwrap();
        let host = surface::root(ui, window).unwrap();
        let scene = Stage::of(ui).scene(window).unwrap();
        let now = Instant::now();
        let white = Color { r: 255, g: 255, b: 255, a: 0.1 };
        let black = Color { r: 0, g: 0, b: 0, a: 0.25 };
        let dashed = Border { width: 1.0, color: white, sides: Sides::all(), dashed: true };
        let under = Sides { top: false, right: false, bottom: true, left: false };
        let lifted = Shadow { dx: 0.0, dy: 25.0, blur: 50.0, spread: -12.0, color: black, inset: false };
        let dialog = GlassLook {
            blur: 20.0,
            saturate: 1.8,
            brightness: 1.0,
            tint: Color { r: 18, g: 18, b: 22, a: 0.6 },
            border: Some(dashed),
            radius: Corners { tl: 12.0, tr: 12.0, br: 0.0, bl: 0.0 },
            shadows: vec![lifted],
        };
        let lens = GlassLook { blur: 0.5, brightness: 1.25, border: None, shadows: Vec::new(), ..dialog.clone() };
        let fade = Fill::Linear { angle: 90.0, stops: vec![(0.0, white), (1.0, CLEAR)] };
        let bar = BoxLook {
            fill: fade,
            border: Some(Border { sides: under, dashed: false, ..dashed }),
            radius: Corners { tl: 9.0, tr: 0.0, br: 9.0, bl: 0.0 },
            shadows: vec![lifted],
        };
        let banded = Fill::Stripes { angle: 135.0, a: (5.0, white), b: (5.0, black) };
        let ring = vec![(0.38, CLEAR), (0.52, black), (0.68, CLEAR)];
        let round = Fill::Radial { at: (0.5, 0.5), size: (0.7071, 0.7071), stops: ring };
        let group = scene.add(scene.root(), Content::Group);
        let pane = scene.add(group, Content::Glass(dialog.clone()));
        let knob = scene.add(group, Content::Glass(lens));
        let edged = scene.add(group, Content::Box(bar));
        let band = scene.add(group, Content::Box(BoxLook { fill: banded, border: Some(dashed), ..plate(false) }));
        let ripple = scene.add(group, Content::Box(BoxLook { fill: round, border: None, ..plate(false) }));
        scene.set_rect(group, at(0.0, 0.0, 400.0, 300.0));
        for (id, x) in [(pane, 0.0), (knob, 100.0), (edged, 200.0), (band, 300.0)] {
            scene.set_rect(id, at(x, 0.0, 90.0, 60.0));
        }
        scene.set_rect(ripple, at(0.0, 100.0, 80.0, 80.0));
        scene.arrange(1.5);
        scene.paint(None, true, &mut |_, _| Ok(None));
        scene.reveal(now);
        let held: ContainerVisual = top(&host).Children().unwrap().into_iter().next().unwrap().cast().unwrap();
        assert_eq!(kids(&held), 5);
        let inside = |at: usize| {
            let node: ContainerVisual = held.Children().unwrap().into_iter().nth(at).unwrap().cast().unwrap();
            let made: ContainerVisual = top(&node);
            let clipped: ContainerVisual = made.Children().unwrap().into_iter().nth(1).unwrap().cast().unwrap();
            (kids(&made), kids(&clipped))
        };
        assert_eq!((inside(0), inside(1)), ((2, 3), (2, 3)));
        scene.animate(group, &[(Property::Blur, 0.6)], EASE);
        scene.animate(pane, &[(Property::Glass, 0.0)], EASE);
        scene.arrange(1.5);
        let started = scene.reveal(now);
        let wrapped = held.Children().unwrap().into_iter().next().unwrap();
        assert_eq!(kids(&held), 1);
        assert_eq!(kids(&wrapped.cast::<LayerVisual>().unwrap().cast().unwrap()), 5);
        for later in started {
            if let Later::Tidy(node, run, _) = later {
                scene.tidy(node, run);
            }
        }
        assert_eq!(kids(&held), 1);
        scene.arrange(1.25);
        scene.set(group, Property::Blur, 0.0);
        scene.set_content(pane, Content::Glass(GlassLook { blur: 0.0, ..dialog }));
        scene.arrange(1.25);
        scene.reveal(now);
        assert_eq!(kids(&held), 5);
        assert_eq!((inside(0), inside(1)), ((2, 2), (2, 3)));
        scene.remove(group);
        scene.arrange(1.25);
        assert!(scene.sound());
        surface::close(ui, window);
    });
    assert!(running.stop(Duration::from_secs(10)));
}

#[test]
fn a_css_angle_runs_the_gradient_line_through_the_centre_to_the_far_corners() {
    let (down, across) = (line(180.0, 300.0, 38.0), line(90.0, 300.0, 38.0));
    assert!(close(down.0, (150.0, 0.0)) && close(down.1, (150.0, 38.0)), "{down:?}");
    assert!(close(across.0, (0.0, 19.0)) && close(across.1, (300.0, 19.0)), "{across:?}");
    let (up, corner) = (line(0.0, 40.0, 20.0), line(45.0, 100.0, 100.0));
    assert!(close(up.0, (20.0, 20.0)) && close(up.1, (20.0, 0.0)), "{up:?}");
    assert!(close(corner.0, (0.0, 100.0)) && close(corner.1, (100.0, 0.0)), "{corner:?}");
    let slant = line(135.0, 100.0, 50.0);
    assert!(close(slant.0, (12.5, -12.5)) && close(slant.1, (87.5, 62.5)), "{slant:?}");
}

#[test]
fn stops_never_go_back_are_cut_to_the_ends_and_clear_stops_keep_their_neighbours_colour() {
    let (white, red, blue) = (
        Color { r: 255, g: 255, b: 255, a: 1.0 },
        Color { r: 255, g: 0, b: 0, a: 1.0 },
        Color { r: 0, g: 0, b: 255, a: 1.0 },
    );
    let black = Color { r: 0, g: 0, b: 0, a: 1.0 };
    let mask = [(0.0, CLEAR), (0.38, Color { a: 0.55, ..black }), (0.7, black)];
    assert_eq!(ramp(&mask), mask.to_vec());
    assert_eq!(ramp(&[(0.0, white), (1.0, CLEAR)]), [(0.0, white), (1.0, Color { a: 0.0, ..white })]);
    let split = ramp(&[(0.0, red), (0.5, CLEAR), (1.0, blue)]);
    let (clear_red, clear_blue) = (Color { a: 0.0, ..red }, Color { a: 0.0, ..blue });
    assert_eq!(split, [(0.0, red), (0.5, clear_red), (0.5 + 0.0005, clear_blue), (1.0, blue)]);
    assert_eq!(ramp(&[(0.5, red), (0.2, blue)]), [(0.5, red), (0.5, blue)]);
    let grey = Color { r: 128, g: 128, b: 128, a: 1.0 };
    assert_eq!(ramp(&[(-0.5, black), (0.5, white)]), [(0.0, grey), (0.5, white)]);
    assert_eq!(ramp(&[(0.0, black), (2.0, white)]), [(0.0, black), (1.0, grey)]);
    assert!(ramp(&[]).is_empty());
}

#[test]
fn stripes_repeat_two_hard_bands_along_their_angle() {
    let (a, b) = (Color { r: 255, g: 255, b: 255, a: 0.09 }, Color { r: 255, g: 255, b: 255, a: 0.02 });
    let (start, end, stops) = stripes(135.0, (5.0, a), (5.0, b), 100.0, 100.0, 1.5);
    let step = 15.0 * std::f32::consts::FRAC_1_SQRT_2;
    assert!(close(start, (0.0, 0.0)) && close(end, (step, step)), "{start:?} {end:?}");
    assert_eq!(stops, [(0.0, a), (0.5, a), (0.5 + 0.0005, b), (1.0, b)]);
    let (_, _, uneven) = stripes(90.0, (3.0, a), (1.0, b), 40.0, 10.0, 1.0);
    assert_eq!(uneven[1..3], [(0.75, a), (0.75 + 0.0005, b)]);
}

#[test]
fn dashes_fit_whole_along_the_line_as_chromium_draws_them() {
    assert_eq!(dashes(100.0, 1.0, true), Some((3.0, 2.0)));
    let (dash, gap) = dashes(103.0, 1.0, true).unwrap();
    assert_eq!(dash, 3.0);
    assert!((gap - 40.0 / 21.0).abs() < 1e-4, "{gap}");
    assert_eq!(dashes(30.0, 1.0, false), Some((3.0, 2.4)));
    assert_eq!(dashes(90.0, 3.0, true), Some((6.0, 3.0)));
    assert_eq!(dashes(5.0, 1.0, true), None);
}

#[test]
fn a_border_on_some_sides_runs_only_along_them_and_turns_only_between_them() {
    let under = Sides { top: false, right: false, bottom: true, left: false };
    let bottom = trace(&Outline::of(100.0, 40.0, [0.0; 4]).inset(under, 0.5), under);
    assert_eq!(bottom, [Figure { start: (100.0, 39.5), steps: vec![Step::Line(0.0, 39.5)], closed: false }]);
    assert_eq!(length(&bottom[0]), 100.0);
    let corner = Sides { top: true, right: true, bottom: false, left: false };
    let turned = trace(&Outline::of(100.0, 40.0, [0.0, 8.0, 0.0, 0.0]), corner);
    let steps = vec![Step::Line(92.0, 0.0), Step::Arc(100.0, 8.0, 8.0), Step::Line(100.0, 40.0)];
    assert_eq!(turned, [Figure { start: (0.0, 0.0), steps, closed: false }]);
    assert!((length(&turned[0]) - (92.0 + 4.0 * PI + 32.0)).abs() < 1e-3);
    let sides = Sides { top: false, right: true, bottom: false, left: true };
    let apart = trace(&Outline::of(10.0, 20.0, [0.0; 4]), sides);
    assert_eq!(apart.len(), 2);
    assert!(apart.iter().all(|figure| !figure.closed && figure.steps.len() == 1));
    let whole = trace(&Outline::of(100.0, 40.0, [9.0; 4]), Sides::all());
    assert_eq!((whole.len(), whole[0].closed, whole[0].start, whole[0].steps.len()), (1, true, (9.0, 0.0), 8));
    assert!((length(&whole[0]) - (2.0 * 82.0 + 2.0 * 22.0 + 18.0 * PI)).abs() < 1e-3);
}

#[test]
fn corners_are_kept_one_by_one_and_shrunk_together_when_they_would_meet() {
    let top = fit(&Corners { tl: 12.0, tr: 12.0, br: 0.0, bl: 0.0 }, (100, 20), 1.5);
    assert_eq!((top, even(top)), ([18.0, 18.0, 0.0, 0.0], false));
    let tall = fit(&Corners { tl: 30.0, tr: 10.0, br: 0.0, bl: 30.0 }, (100, 40), 1.0);
    assert!(tall.iter().zip([20.0, 20.0 / 3.0, 0.0, 20.0]).all(|(found, wanted)| (found - wanted).abs() < 1e-4));
    assert_eq!(fit(&Corners::all(9.0), (10, 10), 2.0), [5.0; 4]);
    assert_eq!(fitted([4.0; 4], 0.0, 10.0), [0.0; 4]);
    let lifted = Shadow { dx: 0.0, dy: 4.0, blur: 0.0, spread: 2.0, color: CLEAR, inset: false };
    let tab = BoxLook { radius: Corners { tl: 10.0, ..Corners::default() }, shadows: vec![lifted], ..plate(false) };
    let cast = shade((60, 30), &tab, 1.5).unwrap();
    assert_eq!((cast.hole.radii, cast.casts[0].shape.radii), ([15.0, 0.0, 0.0, 0.0], [18.0, 0.0, 0.0, 0.0]));
    let grown = cast.casts[0].shape;
    assert_eq!((grown.right - grown.left, cast.hole.right - cast.hole.left), (66.0, 60.0));
}

#[test]
fn shadows_are_cast_last_first_and_an_inset_one_lies_inside_the_padding_box() {
    let dark = Color { r: 0, g: 0, b: 0, a: 0.5 };
    let lip = Shadow { dx: 0.0, dy: 1.0, blur: 0.0, spread: 0.0, color: dark, inset: true };
    let near = Shadow { dx: 0.0, dy: 2.0, blur: 4.0, spread: 0.0, color: dark, inset: false };
    let far = Shadow { dy: 8.0, blur: 16.0, ..near };
    let card = BoxLook { shadows: vec![lip, near, far], ..plate(false) };
    let shaded = shade((100, 40), &card, 1.0).unwrap();
    let (x, y) = (shaded.area.x as f32, shaded.area.y as f32);
    assert_eq!(shaded.casts.iter().map(|one| one.sigma).collect::<Vec<_>>(), [8.0, 2.0]);
    assert_eq!((shaded.area.x, shaded.area.y), (-28, -20));
    let inside = shaded.inside;
    assert_eq!((inside.left + x, inside.top + y, inside.right + x, inside.bottom + y), (1.0, 1.0, 99.0, 39.0));
    assert_eq!(inside.radii, [9.0; 4]);
    let hole = shaded.insets[0].shape;
    assert_eq!((hole.left + x, hole.top + y, hole.right + x, hole.bottom + y), (1.0, 2.0, 99.0, 40.0));
    assert!(shade((100, 40), &BoxLook { shadows: vec![lip], ..plate(false) }, 1.0).unwrap().casts.is_empty());
}
