// ------------ Path Tests ------------
// The path data reader, arcs as curves, the view placed in physical px, the cache key, the gradient line, and
// geometry built by a real Direct2D factory.

use super::*;
use windows::Win32::Graphics::Direct2D::{D2D1CreateFactory, D2D1_FACTORY_TYPE_SINGLE_THREADED};

use Segment::{Close, Cubic, Line, Move};

const WHITE: Color = Color { r: 255, g: 255, b: 255, a: 1.0 };

fn near(a: P, b: P) -> bool {
    (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3
}

fn end(segment: &Segment) -> P {
    match *segment {
        Move(to) | Line(to) | Cubic(_, _, to) => to,
        Close => (f32::NAN, f32::NAN),
    }
}

fn icon() -> PathLook {
    let shape = Shape::Icon(&["M18 6 6 18", "m6 6 12 12"]);
    let stroke = Some((2.0, WHITE));
    PathLook { shape, view: (24.0, 24.0), stroke, fill: None, round: true, fixed_stroke: false }
}

fn chart(points: Vec<P>) -> PathLook {
    let area = Some(Fill::Linear { angle: 180.0, stops: vec![(0.0, WHITE), (1.0, Color { a: 0.0, ..WHITE })] });
    PathLook { shape: Shape::Line { points, area }, view: (100.0, 32.0), fixed_stroke: true, ..icon() }
}

#[test]
fn every_absolute_command_is_read() {
    let read = parse("M1 2 L3 4 H5 V6 C1 1 2 2 3 3 S5 5 6 6 Q7 7 8 8 T10 10 Z");
    let raise = |from: P, q: P| (from.0 + 2.0 / 3.0 * (q.0 - from.0), from.1 + 2.0 / 3.0 * (q.1 - from.1));
    let expected = [
        Move((1.0, 2.0)),
        Line((3.0, 4.0)),
        Line((5.0, 4.0)),
        Line((5.0, 6.0)),
        Cubic((1.0, 1.0), (2.0, 2.0), (3.0, 3.0)),
        Cubic((4.0, 4.0), (5.0, 5.0), (6.0, 6.0)),
        Cubic(raise((6.0, 6.0), (7.0, 7.0)), raise((8.0, 8.0), (7.0, 7.0)), (8.0, 8.0)),
        Cubic(raise((8.0, 8.0), (9.0, 9.0)), raise((10.0, 10.0), (9.0, 9.0)), (10.0, 10.0)),
        Close,
    ];
    assert_eq!(read, expected);
}

#[test]
fn relative_commands_match_their_absolute_forms() {
    let pairs = [
        ("m6 6 l12 12", "M6 6 L18 18"),
        ("M2 3 h4 v5", "M2 3 H6 V8"),
        ("M1 1 c1 0 2 1 3 3", "M1 1 C2 1 3 2 4 4"),
        ("M1 1 c1 0 2 1 3 3 s2 2 4 0", "M1 1 C2 1 3 2 4 4 S6 6 8 4"),
        ("M1 1 q2 2 4 0 t4 0", "M1 1 Q3 3 5 1 T9 1"),
        ("M10 0 a5 5 0 0 1 -10 0", "M10 0 A5 5 0 0 1 0 0"),
        ("M10 10 l5 0 z m1 1 l1 0", "M10 10 L15 10 Z M11 11 L12 11"),
    ];
    for (relative, absolute) in pairs {
        let (a, b) = (parse(relative), parse(absolute));
        assert_eq!(a.len(), b.len(), "{relative}");
        for (x, y) in a.iter().zip(&b) {
            assert!(x == y || near(end(x), end(y)), "{relative}: {x:?} against {y:?}");
        }
    }
}

#[test]
fn implicit_repeats_continue_the_last_command() {
    assert_eq!(parse("M0 0 1 1 2 0"), parse("M0 0 L1 1 L2 0"));
    assert_eq!(parse("m1 1 2 2 1 0"), parse("M1 1 L3 3 L4 3"));
    assert_eq!(parse("M0 0 h1 2 v3 4"), parse("M0 0 H1 H3 V3 V7"));
    assert_eq!(parse("M0 0 C1 1 2 2 3 3 4 4 5 5 6 6"), parse("M0 0 C1 1 2 2 3 3 C4 4 5 5 6 6"));
    assert_eq!(parse("M0 0 l1 0 1 0"), parse("M0 0 L1 0 L2 0"));
}

#[test]
fn compact_number_and_flag_forms_are_read() {
    assert_eq!(parse("M1.5.5L-.5-1e1"), [Move((1.5, 0.5)), Line((-0.5, -10.0))]);
    assert_eq!(parse("M10-5,3,4"), [Move((10.0, -5.0)), Line((3.0, 4.0))]);
    assert_eq!(parse("M+1 2E1l.5.5"), [Move((1.0, 20.0)), Line((1.5, 20.5))]);
    assert_eq!(parse(" \n M 1 , 2 \t L 3 4 "), [Move((1.0, 2.0)), Line((3.0, 4.0))]);
    assert_eq!(parse("M0 0a5 5 0 0010 0"), parse("M0 0 a5 5 0 0 0 10 0"));
    assert_eq!(parse("M1 1a.077.077 0 01-.0076-.1277"), parse("M1 1 a0.077 0.077 0 0 1 -0.0076 -0.1277"));
}

#[test]
fn reading_stops_at_the_first_error() {
    assert_eq!(parse("M0 0 L10"), [Move((0.0, 0.0))]);
    assert!(parse("L1 1 M0 0").is_empty());
    assert_eq!(parse("M0 0 Z 5 5"), [Move((0.0, 0.0)), Close]);
    assert_eq!(parse("M0 0 X1 1 L2 2"), [Move((0.0, 0.0))]);
    assert_eq!(parse("M0 0 A5 5 0 2 1 10 0"), [Move((0.0, 0.0))]);
    assert!(parse("").is_empty());
}

#[test]
fn a_command_after_a_close_starts_again_where_the_figure_began() {
    let read = parse("M10 10 l5 0 z l0 5");
    assert_eq!(read, [Move((10.0, 10.0)), Line((15.0, 10.0)), Close, Move((10.0, 10.0)), Line((10.0, 15.0))]);
}

#[test]
fn smooth_curves_mirror_the_previous_control_point() {
    let read = parse("M0 0 C0 10 10 10 10 0 S20 -10 20 0");
    assert_eq!(read[2], Cubic((10.0, -10.0), (20.0, -10.0), (20.0, 0.0)));
    let read = parse("M0 0 L5 5 S20 -10 20 0");
    assert_eq!(read[2], Cubic((5.0, 5.0), (20.0, -10.0), (20.0, 0.0)));
    let read = parse("M0 0 Q5 10 10 0 T20 0");
    let Cubic(one, two, to) = read[2] else { panic!("a quadratic is a cubic") };
    assert!(near(one, (10.0 + 10.0 / 3.0, -20.0 / 3.0)) && near(two, (20.0 - 10.0 / 3.0, -20.0 / 3.0)));
    assert_eq!(to, (20.0, 0.0));
}

#[test]
fn arcs_become_quarter_turn_cubics_on_the_ellipse() {
    let over = parse("M0 0 A5 5 0 0 1 10 0");
    assert_eq!(over.len(), 3);
    assert!(near(end(&over[1]), (5.0, -5.0)) && end(&over[2]) == (10.0, 0.0));
    let under = parse("M0 0 A5 5 0 0 0 10 0");
    assert!(near(end(&under[1]), (5.0, 5.0)));
    assert_eq!(parse("M0 0 A1 1 0 0 1 10 0").len(), 3);
    assert!(near(end(&parse("M0 0 A1 1 0 0 1 10 0")[1]), (5.0, -5.0)));
    assert_eq!(parse("M0 0 A0 5 0 0 1 10 0"), [Move((0.0, 0.0)), Line((10.0, 0.0))]);
    assert_eq!(parse("M3 3 A5 5 0 0 1 3 3 L4 4"), [Move((3.0, 3.0)), Line((4.0, 4.0))]);
    assert_eq!(parse("M0 0 A10 10 0 0 1 10 0").len(), 2);
    assert_eq!(parse("M0 0 A10 10 0 1 1 10 0").len(), 5);
    let circle = parse("M7 12 a5 5 0 1 0 10 0 a5 5 0 1 0 -10 0");
    assert_eq!(circle.len(), 5);
    let mut from = (7.0, 12.0);
    for segment in &circle[1..] {
        let Cubic(one, two, to) = *segment else { panic!("an arc is cubics") };
        let mid = |a: f32, b: f32, c: f32, d: f32| 0.125 * a + 0.375 * b + 0.375 * c + 0.125 * d;
        let half = (mid(from.0, one.0, two.0, to.0), mid(from.1, one.1, two.1, to.1));
        let radius = ((half.0 - 12.0).powi(2) + (half.1 - 12.0).powi(2)).sqrt();
        assert!((radius - 5.0).abs() < 0.01, "{radius}");
        from = to;
    }
    let rotated = parse("M0 0 A10 5 90 0 1 0 20");
    assert!(near(end(&rotated[rotated.len() - 1]), (0.0, 20.0)));
    assert!(near(end(&rotated[1]), (5.0, 10.0)) || near(end(&rotated[1]), (-5.0, 10.0)));
}

#[test]
fn a_brand_mark_is_read_to_its_end() {
    let discord = "M20.317 4.3698a19.7913 19.7913 0 00-4.8851-1.5152.0741.0741 0 00-.0785.0371c-.211.3753-.4447\
        .8648-.6083 1.2495-1.8447-.2762-3.68-.2762-5.4868 0zM8.02 15.3312c-1.1825 0-2.1569-1.0857-2.1569-2.419 0\
        -1.3332.9555-2.4189 2.157-2.4189 1.2108 0 2.1757 1.0952 2.1568 2.419 0 1.3332-.9555 2.4189-2.1569 2.4189z";
    let read = parse(discord);
    assert_eq!(read.iter().filter(|segment| **segment == Close).count(), 2);
    assert!(near(end(&read[read.len() - 2]), (8.02, 15.3312)));
}

#[test]
fn an_icon_is_fitted_and_its_stroke_grows_with_it() {
    let small = place(&icon(), (15, 15), 1.0);
    assert_eq!((small.sx, small.sy, small.stroke), (0.625, 0.625, 1.25));
    assert_eq!(small.pad, 2);
    assert_eq!(small.at((24.0, 24.0)), Vector2 { X: 17.0, Y: 17.0 });
    let sharp = place(&icon(), (30, 30), 2.0);
    assert_eq!((sharp.sx, sharp.stroke, sharp.pad), (1.25, 2.5, 3));
    let wide = place(&icon(), (30, 20), 1.0);
    let fit = 20.0 / 24.0;
    assert_eq!((wide.sx, wide.sy), (fit, fit));
    assert!(near((wide.dx, wide.dy), (wide.pad as f32 + 5.0, wide.pad as f32)));
    let square = place(&PathLook { round: false, ..icon() }, (24, 24), 1.0);
    assert_eq!((square.stroke, square.pad), (2.0, 5));
    let bare = place(&PathLook { stroke: None, ..icon() }, (24, 24), 1.0);
    assert_eq!((bare.stroke, bare.pad), (0.0, 1));
}

#[test]
fn a_fixed_stroke_stretches_the_view_and_keeps_css_px_times_the_scale() {
    let line = chart(vec![(0.0, 32.0), (100.0, 0.0)]);
    let placed = place(&line, (300, 50), 1.5);
    assert_eq!((placed.sx, placed.sy, placed.stroke, placed.pad), (3.0, 50.0 / 32.0, 3.0, 3));
    assert_eq!(placed.at((0.0, 0.0)), Vector2 { X: 3.0, Y: 3.0 });
    assert_eq!(placed.at((100.0, 32.0)), Vector2 { X: 303.0, Y: 53.0 });
    let wider = place(&line, (600, 50), 1.5);
    assert_eq!((wider.sx, wider.stroke), (6.0, 3.0));
    let flat = place(&PathLook { view: (0.0, 0.0), ..line }, (10, 10), 1.0);
    assert_eq!((flat.sx, flat.sy), (10.0, 10.0));
}

#[test]
fn the_cache_key_follows_the_shape_and_the_placing_but_not_the_colours() {
    let look = icon();
    let at = place(&look, (15, 15), 1.0);
    let red = PathLook { stroke: Some((2.0, Color { r: 255, g: 0, b: 0, a: 0.5 })), ..look.clone() };
    assert_eq!(key(&look, &at), key(&red, &place(&red, (15, 15), 1.0)));
    let filled = PathLook { fill: Some(Fill::Solid(WHITE)), ..look.clone() };
    assert_eq!(key(&look, &at), key(&filled, &at));
    assert_ne!(key(&look, &at), key(&look, &place(&look, (30, 30), 2.0)));
    let other = PathLook { shape: Shape::Icon(&["M18 6 6 18"]), ..look.clone() };
    assert_ne!(key(&look, &at), key(&other, &at));
    let data = PathLook { shape: Shape::Data("M18 6 6 18m6 6 12 12".to_string()), ..look.clone() };
    assert_ne!(key(&look, &at), key(&data, &at));
    let line = chart(vec![(0.0, 1.0), (1.0, 2.0)]);
    let spot = place(&line, (100, 32), 1.0);
    assert_ne!(key(&line, &spot), key(&chart(vec![(0.0, 1.0), (1.0, 3.0)]), &spot));
    let bare = PathLook { shape: Shape::Line { points: vec![(0.0, 1.0), (1.0, 2.0)], area: None }, ..line.clone() };
    assert_ne!(key(&line, &spot), key(&bare, &spot));
    assert_ne!(key(&line, &spot), key(&PathLook { view: (100.0, 40.0), ..line.clone() }, &spot));
}

#[test]
fn a_chart_line_has_an_area_down_to_the_floor() {
    let parsed = Parsed::of(&chart(vec![(0.0, 10.0), (50.0, 0.0), (100.0, 20.0)]).shape, (100.0, 32.0));
    assert_eq!(parsed.elements, [vec![Move((0.0, 10.0)), Line((50.0, 0.0)), Line((100.0, 20.0))]]);
    let area = parsed.area.unwrap_or_default();
    assert_eq!(area[3..], [Line((100.0, 32.0)), Line((0.0, 32.0)), Close]);
    let lone = Parsed::of(&chart(vec![(0.0, 10.0)]).shape, (100.0, 32.0));
    assert!(lone.elements.is_empty() && lone.area.is_none());
    let icon = Parsed::of(&icon().shape, (24.0, 24.0));
    assert_eq!(icon.elements.len(), 2);
}

#[test]
fn a_gradient_runs_along_its_css_angle_over_the_bounds() {
    let bounds = D2D_RECT_F { left: 10.0, top: 0.0, right: 110.0, bottom: 50.0 };
    let (from, to) = ends(bounds, 180.0);
    assert!(near((from.X, from.Y), (60.0, 0.0)) && near((to.X, to.Y), (60.0, 50.0)));
    let (from, to) = ends(bounds, 90.0);
    assert!(near((from.X, from.Y), (10.0, 25.0)) && near((to.X, to.Y), (110.0, 25.0)));
    let (from, to) = ends(bounds, 0.0);
    assert!(near((from.X, from.Y), (60.0, 50.0)) && near((to.X, to.Y), (60.0, 0.0)));
}

#[test]
fn geometry_is_built_in_physical_px_and_filled_by_the_nonzero_rule() {
    let factory: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.unwrap();
    let look = PathLook { fill: Some(Fill::Solid(WHITE)), ..icon() };
    let placed = place(&look, (48, 48), 1.0);
    let square = geometry(&factory, &parse("M0 0H24V24H0Z"), &placed).unwrap();
    let bounds = unsafe { square.GetBounds(None) }.unwrap();
    let pad = placed.pad as f32;
    assert_eq!((bounds.left, bounds.top, bounds.right, bounds.bottom), (pad, pad, pad + 48.0, pad + 48.0));
    let centre = Vector2 { X: pad + 24.0, Y: pad + 24.0 };
    let inside = |data: &str| {
        let made = geometry(&factory, &parse(data), &placed).unwrap();
        unsafe { made.FillContainsPoint(centre, None, 0.25) }.unwrap().as_bool()
    };
    assert!(inside("M0 0H24V24H0Z M6 6H18V18H6Z"));
    assert!(!inside("M0 0H24V24H0Z M6 6V18H18V6Z"));
    let open = geometry(&factory, &parse("M0 0 L24 24 M24 0"), &placed).unwrap();
    let stroked = unsafe { open.GetWidenedBounds(placed.stroke, None, None, 0.25) }.unwrap();
    assert!(stroked.left < pad && stroked.right > pad + 48.0);
}
