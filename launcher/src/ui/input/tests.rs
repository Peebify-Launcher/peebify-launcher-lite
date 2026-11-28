// ------------ Input Tests ------------
// The router's rules with a recording canvas and no window: routed input and the hit-test against a brute-force walk.
// Also the pointer rules for clicks, counts, hover, drags, right clicks and capture, and a quick sweep of hovered rows.

use std::borrow::Cow;

use windows::Win32::UI::Input::Ime::IMN_OPENCANDIDATE;
use windows::Win32::UI::WindowsAndMessaging::{
    WM_IME_COMPOSITION, WM_IME_NOTIFY, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_RBUTTONUP,
};
use windows_numerics::Matrix3x2;

use super::*;
use crate::event::{Input, States};
use crate::field::FieldLook;
use crate::flush::tests::{scene, told, words};
use crate::look::{BoxLook, Fill};
use crate::runs::Trim;
use crate::scroll::{Axis, Bar, ScrollLook};
use crate::text::{Font, LineHeight, TextLook};
use crate::thread::Payload;
use crate::{Color, Curve};

const WHITE: Color = Color { r: 255, g: 255, b: 255, a: 1.0 };
const RULES: Double = Double { time: Duration::from_millis(500), reach: (2.0, 2.0) };
const PLAIN: Mods = Mods { ctrl: false, alt: false, shift: false, win: false };

fn recorded(id: u32, wparam: usize, lparam: isize) -> Message {
    Message { hwnd: 0, id, wparam, lparam, payload: None }
}

fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

fn panel(radius: f32) -> Content {
    Content::Box(BoxLook { fill: Fill::Solid(WHITE), radius: Corners::all(radius), ..BoxLook::default() })
}

fn takes(scene: &mut Scene, node: NodeId) {
    scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
}

fn boxed(scene: &mut Scene, parent: NodeId, rect: Rect, radius: f32) -> NodeId {
    let node = scene.add(parent, panel(radius));
    scene.set_rect(node, rect);
    takes(scene, node);
    node
}

fn field_look() -> FieldLook {
    let text = TextLook {
        text: String::new(),
        font: Font { stack: &["Segoe UI"], size: 13.0, weight: 400 },
        color: WHITE,
        wrap: None,
        centered: false,
        line_height: LineHeight::Times(1.5),
        tracking_em: 0.0,
        trim: Trim::None,
        runs: Vec::new(),
        tabular: false,
        upper: false,
        language: Cow::Borrowed("en-us"),
        break_anywhere: false,
    };
    let soft = Color { a: 0.35, ..WHITE };
    FieldLook {
        text,
        placeholder: String::new(),
        placeholder_color: soft,
        caret: WHITE,
        selection: soft,
        mask: false,
        max_len: None,
        digits: false,
        hidden: false,
    }
}

// ------------ Routing ------------

#[test]
fn a_recorded_message_is_routed_by_its_kind_in_css_px() {
    let tab = routed(&recorded(WM_KEYDOWN, 0x09, 0x000F_0001 | (1 << 30)), 1.5);
    let Some(Routed::Key(key)) = tab else {
        panic!("a key: {tab:?}");
    };
    assert_eq!((key.vk, key.scan, key.down, key.repeat, key.system), (0x09, 0x0F, true, true, false));
    let Some(Routed::Key(alt)) = routed(&recorded(WM_SYSKEYUP, 0x12, 0x0038_0001), 1.0) else {
        panic!("a system key");
    };
    assert!(!alt.down && alt.system && !alt.repeat);
    assert_eq!(routed(&recorded(WM_CHAR, 'é' as usize, 1), 1.0), Some(Routed::Unit(0xE9)));
    assert_eq!(routed(&recorded(WM_CHAR, 0xD83D, 1), 1.0), Some(Routed::Unit(0xD83D)));
    let spot = (90isize << 16) | 300;
    let left = |id| routed(&recorded(id, 1, spot), 1.5);
    assert_eq!(left(WM_LBUTTONDOWN), Some(Routed::Down { button: Button::Left, x: 200.0, y: 60.0 }));
    assert_eq!(left(WM_LBUTTONDBLCLK), Some(Routed::Down { button: Button::Left, x: 200.0, y: 60.0 }));
    assert_eq!(left(WM_LBUTTONUP), Some(Routed::Up { button: Button::Left, x: 200.0, y: 60.0 }));
    assert_eq!(left(WM_RBUTTONUP), Some(Routed::Up { button: Button::Right, x: 200.0, y: 60.0 }));
    assert_eq!(left(WM_MBUTTONDOWN), Some(Routed::Down { button: Button::Middle, x: 200.0, y: 60.0 }));
    assert_eq!(left(WM_MOUSEMOVE), Some(Routed::Move { x: 200.0, y: 60.0 }));
    let off = (-30isize as u16 as isize) | (12 << 16);
    let right = routed(&recorded(WM_RBUTTONDOWN, 2, off), 1.0);
    assert_eq!(right, Some(Routed::Down { button: Button::Right, x: -30.0, y: 12.0 }));
    let down = ((-120i16 as u16 as usize) << 16, (40isize << 16) | 50);
    let wheel = routed(&recorded(WM_MOUSEWHEEL, down.0, down.1), 2.0);
    assert_eq!(wheel, Some(Routed::Wheel { x: 25.0, y: 20.0, dy: 100.0, dx: 0.0 }));
    let side = routed(&recorded(WM_MOUSEHWHEEL, 60 << 16, 0), 1.0);
    assert_eq!(side, Some(Routed::Wheel { x: 0.0, y: 0.0, dy: 0.0, dx: 50.0 }));
    let touchpad = routed(&recorded(WM_MOUSEWHEEL, (-60i16 as u16 as usize) << 16, 0), 1.0);
    assert_eq!(touchpad, Some(Routed::Wheel { x: 0.0, y: 0.0, dy: 50.0, dx: 0.0 }));
    assert_eq!(routed(&recorded(WM_MOUSELEAVE, 0, 0), 1.0), Some(Routed::Leave));
    assert_eq!(routed(&recorded(WM_CAPTURECHANGED, 0, 77), 1.0), Some(Routed::Lost { gaining: 77 }));
    assert_eq!(routed(&recorded(WM_SETFOCUS, 0, 0), 1.0), Some(Routed::Active(true)));
    assert_eq!(routed(&recorded(WM_KILLFOCUS, 0, 0), 1.0), Some(Routed::Active(false)));
    let payload = Payload::Ime { composition: String::new(), result: String::new(), attrs: Vec::new(), cursor: 0 };
    let composed = Message { payload: Some(payload), ..recorded(WM_IME_COMPOSITION, 0, 8) };
    assert_eq!(routed(&composed, 1.0), Some(Routed::Ime));
    assert_eq!(routed(&recorded(WM_IME_NOTIFY, IMN_OPENCANDIDATE as usize, 0), 1.0), Some(Routed::Ime));
    assert_eq!(routed(&recorded(WM_IME_NOTIFY, 1, 0), 1.0), None);
    assert_eq!(routed(&recorded(0x0084, 0, 0), 1.0), None);
}

#[test]
fn surrogate_halves_typed_one_by_one_make_one_character() {
    let mut pointer = Pointer::default();
    assert_eq!(pointer.unit(0xD83D), None);
    assert_eq!(pointer.unit(0xDE00), Some('😀'));
    assert_eq!(pointer.unit(0xDE00), None);
    assert_eq!(pointer.unit(0xD83D), None);
    assert_eq!(pointer.unit(u16::from(b'a')), Some('a'));
    assert_eq!(pointer.unit(0xDE00), None);
}

// ------------ Hit-Testing ------------

struct Built {
    scene: Scene,
    button: NodeId,
    big: NodeId,
    grown: NodeId,
    locked: NodeId,
    content: NodeId,
    rows: Vec<NodeId>,
}

fn built() -> Built {
    let (mut scene, _) = scene();
    let root = scene.root();
    let card = boxed(&mut scene, root, at(20.0, 20.0, 300.0, 200.0), 12.0);
    let button = boxed(&mut scene, card, at(10.0, 10.0, 80.0, 30.0), 6.0);
    let label = scene.add(card, words("Play"));
    scene.set_rect(label, at(100.0, 10.0, 50.0, 20.0));
    let cut = scene.add(card, Content::Group);
    scene.set_rect(cut, at(120.0, 50.0, 100.0, 100.0));
    scene.set_clip(cut, Clip::Rounded(Corners { tl: 30.0, tr: 0.0, br: 20.0, bl: 5.0 }));
    let big = boxed(&mut scene, cut, at(-30.0, -30.0, 200.0, 200.0), 0.0);
    let scaled = scene.add(card, Content::Group);
    scene.set_rect(scaled, at(10.0, 60.0, 60.0, 60.0));
    scene.set_origin(scaled, (0.0, 0.0));
    scene.set(scaled, Property::Scale, 1.5);
    let grown = boxed(&mut scene, scaled, at(0.0, 0.0, 40.0, 40.0), 10.0);
    let turned = boxed(&mut scene, card, at(230.0, 120.0, 40.0, 40.0), 4.0);
    scene.set(turned, Property::Rotation, 30.0);
    let locked = boxed(&mut scene, card, at(10.0, 140.0, 60.0, 40.0), 0.0);
    scene.set_input(locked, Input { hit: Hit::Box, disabled: true, ..Input::default() });
    boxed(&mut scene, locked, at(5.0, 5.0, 20.0, 20.0), 0.0);
    let hidden = scene.add(card, Content::Group);
    scene.set_rect(hidden, at(100.0, 150.0, 100.0, 40.0));
    scene.set_input(hidden, Input { hit: Hit::None, ..Input::default() });
    boxed(&mut scene, hidden, at(0.0, 0.0, 100.0, 40.0), 0.0);
    let look = ScrollLook { axis: Axis::Vertical, bar: Bar::None, fade: 0.0, contain: false };
    let viewport = scene.add(root, Content::Scroll(look));
    scene.set_rect(viewport, at(340.0, 20.0, 200.0, 220.0));
    let content = scene.add(viewport, Content::Group);
    scene.set_laid(content, at(0.0, 0.0, 200.0, 1200.0));
    scene.set(content, Property::OffsetY, -130.0);
    let mut rows = Vec::new();
    for index in 0..30 {
        let row = scene.add(content, panel(8.0));
        scene.set_laid(row, at(0.0, index as f32 * 40.0, 200.0, 36.0));
        takes(&mut scene, row);
        boxed(&mut scene, row, at(120.0, 8.0, 60.0, 20.0), 4.0);
        rows.push(row);
    }
    let round = scene.add(root, Content::Group);
    scene.set_rect(round, at(400.0, 300.0, 100.0, 100.0));
    scene.set_clip(round, Clip::Circle { x: 50.0, y: 50.0, r: 40.0 });
    boxed(&mut scene, round, at(0.0, 0.0, 100.0, 100.0), 0.0);
    Built { scene, button, big, grown, locked, content, rows }
}

fn inverse(world: Matrix3x2, x: f32, y: f32) -> Option<(f32, f32)> {
    let [a, b, c, d] = [world.M11, world.M12, world.M21, world.M22].map(f64::from);
    let det = a * d - b * c;
    if det.abs() < 1e-9 {
        return None;
    }
    let (px, py) = (f64::from(x) - f64::from(world.M31), f64::from(y) - f64::from(world.M32));
    Some((((d * px - c * py) / det) as f32, ((a * py - b * px) / det) as f32))
}

fn round_box(x: f32, y: f32, w: f32, h: f32, corners: Corners) -> bool {
    if !(x >= 0.0 && y >= 0.0 && x < w && y < h) {
        return false;
    }
    let r = match (x < w / 2.0, y < h / 2.0) {
        (true, true) => corners.tl,
        (false, true) => corners.tr,
        (false, false) => corners.br,
        (true, false) => corners.bl,
    }
    .min(w / 2.0)
    .min(h / 2.0);
    let (cx, cy) = (x.clamp(r, w - r), y.clamp(r, h - r));
    (x - cx).powi(2) + (y - cy).powi(2) <= r * r
}

fn own(scene: &Scene, id: NodeId, x: f32, y: f32) -> Option<bool> {
    let (lx, ly) = inverse(scene.world(id), x, y)?;
    let rect = scene.node(id).map(|node| node.laid.unwrap_or(node.rect))?;
    let corners = match scene.content(id) {
        Some(Content::Box(look)) => look.radius,
        _ => Corners::default(),
    };
    let clipped = match scene.clip(id) {
        Clip::Rounded(clip) => round_box(lx, ly, rect.w, rect.h, *clip),
        Clip::Circle { x: cx, y: cy, r } => (lx - cx).powi(2) + (ly - cy).powi(2) <= r * r,
        _ => round_box(lx, ly, rect.w, rect.h, Corners::default()),
    };
    let cuts = !matches!(scene.clip(id), Clip::None) || matches!(scene.content(id), Some(Content::Scroll(_)));
    Some(round_box(lx, ly, rect.w, rect.h, corners) && (!cuts || clipped))
}

fn in_cut(scene: &Scene, id: NodeId, x: f32, y: f32) -> bool {
    let cuts = !matches!(scene.clip(id), Clip::None) || matches!(scene.content(id), Some(Content::Scroll(_)));
    if !cuts {
        return true;
    }
    let Some((lx, ly)) = inverse(scene.world(id), x, y) else {
        return false;
    };
    let rect = scene.node(id).map(|node| node.laid.unwrap_or(node.rect)).unwrap_or_default();
    match scene.clip(id) {
        Clip::Rounded(clip) => round_box(lx, ly, rect.w, rect.h, *clip),
        Clip::Circle { x: cx, y: cy, r } => (lx - cx).powi(2) + (ly - cy).powi(2) <= r * r,
        _ => round_box(lx, ly, rect.w, rect.h, Corners::default()),
    }
}

fn painted(scene: &Scene, id: NodeId, order: &mut Vec<NodeId>) {
    order.push(id);
    for child in scene.children(id) {
        painted(scene, *child, order);
    }
}

fn reference(scene: &Scene, x: f32, y: f32) -> Option<NodeId> {
    let mut order = Vec::new();
    painted(scene, scene.root(), &mut order);
    let mut top = None;
    for id in order.into_iter().filter(|id| scene.input(*id).hit == Hit::Box) {
        let mut open = true;
        let mut above = scene.parent(id);
        while let Some(parent) = above {
            let input = scene.input(parent);
            open &= input.hit != Hit::None && !input.disabled && in_cut(scene, parent, x, y);
            above = scene.parent(parent);
        }
        if open && own(scene, id, x, y) == Some(true) {
            top = Some(id);
        }
    }
    top
}

#[test]
fn the_hit_test_agrees_with_a_brute_force_walk_over_clipped_rounded_scaled_and_scrolled_nodes() {
    let built = built();
    let scene = &built.scene;
    let mut seen = std::collections::HashSet::new();
    let mut probes = 0;
    let mut y = -5.0;
    while y < 430.0 {
        let mut x = -5.0;
        while x < 560.0 {
            let (found, expected) = (hit(scene, x, y), reference(scene, x, y));
            assert_eq!(found, expected, "at {x} {y}");
            seen.extend(found);
            probes += 1;
            x += 2.3;
        }
        y += 2.3;
    }
    assert!(probes > 40_000 && seen.len() == 19, "{probes} probes found {} targets", seen.len());
    assert_eq!(hit(scene, 40.0, 40.0), Some(built.button));
    assert_eq!(hit(scene, 21.0, 21.0), None);
    assert_eq!(hit(scene, 160.0, 90.0), Some(built.big));
    assert_ne!(hit(scene, 141.0, 71.0), Some(built.big));
    assert_ne!(hit(scene, 135.0, 90.0), Some(built.big));
    assert_eq!(hit(scene, 85.0, 135.0), Some(built.grown));
    assert_eq!(hit(scene, 45.0, 175.0), Some(built.locked));
    assert!(!seen.iter().any(|node| scene.parent(*node) == Some(built.locked)));
    let shown = built.rows[3];
    assert_eq!(hit(scene, 350.0, 20.0 - 130.0 + 3.0 * 40.0 + 10.0), Some(shown));
    assert_eq!(hit(scene, 350.0, 20.0 + 2.0), Some(built.rows[3]));
    assert_eq!(hit(scene, 350.0, 15.0), None);
    let band = rows(scene, built.content, 500.0);
    assert_eq!(band, 12..13);
    assert_eq!(rows(scene, built.content, 38.0), 1..1);
    assert_eq!(rows(scene, scene.root(), 0.0), 0..scene.children(scene.root()).len());
}

// ------------ Pointer Rules ------------

fn pair() -> (Scene, NodeId, NodeId) {
    let (mut scene, _) = scene();
    let root = scene.root();
    let a = boxed(&mut scene, root, at(0.0, 0.0, 50.0, 50.0), 0.0);
    let b = boxed(&mut scene, root, at(60.0, 0.0, 50.0, 50.0), 0.0);
    (scene, a, b)
}

fn clicks(scene: &mut Scene) -> Vec<(NodeId, u8)> {
    let counted = |event: Event| match event {
        Event::Click { node, count, .. } => Some((node, count)),
        _ => None,
    };
    scene.raised().into_iter().filter_map(counted).collect()
}

#[test]
fn a_click_is_a_release_on_the_node_pressed_and_presses_show_on_the_chain() {
    let (mut scene, a, b) = pair();
    let mut pointer = Pointer::default();
    let now = Instant::now();
    let acts = down(&mut pointer, &mut scene, (Button::Left, 10.0, 10.0), now, RULES, PLAIN);
    assert!(acts.contains(&Act::Track));
    assert!(scene.state(a).pressed && scene.state(a).hovered);
    let raised = scene.raised();
    assert!(raised.contains(&Event::Press { node: a, on: true }));
    assert!(raised.contains(&Event::Hover { node: a, on: true }));
    up(&mut pointer, &mut scene, Button::Left, (70.0, 10.0), PLAIN);
    assert!(!scene.state(a).pressed && scene.state(b).hovered && !scene.state(a).hovered);
    let raised = scene.raised();
    assert!(raised.contains(&Event::Press { node: a, on: false }));
    assert!(!raised.iter().any(|event| matches!(event, Event::Click { .. })));
    let later = now + Duration::from_secs(2);
    down(&mut pointer, &mut scene, (Button::Left, 10.0, 10.0), later, RULES, PLAIN);
    up(&mut pointer, &mut scene, Button::Left, (12.0, 11.0), PLAIN);
    assert_eq!(clicks(&mut scene), [(a, 1)]);
    up(&mut pointer, &mut scene, Button::Left, (12.0, 11.0), PLAIN);
    assert!(clicks(&mut scene).is_empty());
    down(&mut pointer, &mut scene, (Button::Left, 200.0, 200.0), later + Duration::from_secs(2), RULES, PLAIN);
    up(&mut pointer, &mut scene, Button::Left, (200.0, 200.0), PLAIN);
    assert!(clicks(&mut scene).is_empty() && pointer.hovered.is_empty());
}

#[test]
fn presses_close_in_time_and_place_on_one_node_count_up() {
    let (mut scene, a, b) = pair();
    let mut pointer = Pointer::default();
    let now = Instant::now();
    let press = |pointer: &mut Pointer, scene: &mut Scene, x: f32, after: u64| {
        down(pointer, scene, (Button::Left, x, 10.0), now + Duration::from_millis(after), RULES, PLAIN);
        up(pointer, scene, Button::Left, (x, 10.0), PLAIN);
        clicks(scene)
    };
    assert_eq!(press(&mut pointer, &mut scene, 10.0, 0), [(a, 1)]);
    assert_eq!(press(&mut pointer, &mut scene, 11.0, 200), [(a, 2)]);
    assert_eq!(press(&mut pointer, &mut scene, 12.0, 400), [(a, 3)]);
    assert_eq!(press(&mut pointer, &mut scene, 12.0, 1000), [(a, 1)]);
    assert_eq!(press(&mut pointer, &mut scene, 20.0, 1100), [(a, 1)]);
    assert_eq!(press(&mut pointer, &mut scene, 70.0, 1200), [(b, 1)]);
    assert_eq!(press(&mut pointer, &mut scene, 70.0, 1300), [(b, 2)]);
    down(&mut pointer, &mut scene, (Button::Right, 70.0, 10.0), now + Duration::from_millis(1350), RULES, PLAIN);
    up(&mut pointer, &mut scene, Button::Right, (70.0, 10.0), PLAIN);
    assert!(scene.raised().contains(&Event::Context { node: b, x: 70.0, y: 10.0 }));
    assert_eq!(press(&mut pointer, &mut scene, 70.0, 1400), [(b, 1)]);
}

#[test]
fn hover_and_the_cursor_follow_the_node_under_the_pointer_and_its_box_ancestors() {
    let (mut scene, _) = scene();
    let root = scene.root();
    let row = boxed(&mut scene, root, at(0.0, 0.0, 200.0, 40.0), 0.0);
    let button = boxed(&mut scene, row, at(150.0, 5.0, 30.0, 30.0), 6.0);
    scene.set_input(button, Input { hit: Hit::Box, cursor: Cursor::Pointer, ..Input::default() });
    let icon = scene.add(button, words("x"));
    scene.set_rect(icon, at(5.0, 5.0, 20.0, 20.0));
    let mut pointer = Pointer::default();
    let acts = moved(&mut pointer, &mut scene, 160.0, 20.0);
    assert_eq!(acts, [Act::Track, Act::Cursor(Cursor::Pointer)]);
    assert_eq!(pointer.hovered, [button, row]);
    let raised = scene.raised();
    assert!(raised.contains(&Event::Hover { node: button, on: true }));
    assert!(raised.contains(&Event::Hover { node: row, on: true }));
    let acts = moved(&mut pointer, &mut scene, 20.0, 20.0);
    assert_eq!(acts, [Act::Cursor(Cursor::Default)]);
    assert_eq!(scene.raised(), [Event::Hover { node: button, on: false }]);
    assert!(moved(&mut pointer, &mut scene, 21.0, 20.0).is_empty() && scene.raised().is_empty());
    assert!(left(&mut pointer, &mut scene).is_empty());
    assert_eq!(scene.raised(), [Event::Hover { node: row, on: false }]);
    assert!(!scene.state(row).hovered && pointer.at.is_none() && !pointer.tracking);
    moved(&mut pointer, &mut scene, 160.0, 20.0);
    scene.set_rect(row, at(0.0, 100.0, 200.0, 40.0));
    scene.raised();
    assert_eq!(hover(&mut pointer, &mut scene), [Act::Cursor(Cursor::Default)]);
    assert!(pointer.hovered.is_empty() && scene.raised().len() == 2);
}

#[test]
fn a_drag_node_moves_through_start_move_and_end_and_keeps_its_hover() {
    let (mut scene, a, b) = pair();
    scene.set_input(a, Input { hit: Hit::Box, drag: true, cursor: Cursor::Grab, ..Input::default() });
    let mut pointer = Pointer::default();
    let acts = down(&mut pointer, &mut scene, (Button::Left, 10.0, 10.0), Instant::now(), RULES, PLAIN);
    assert!(acts.contains(&Act::Capture));
    assert!(scene.raised().contains(&Event::Drag { node: a, phase: Phase::Start, x: 10.0, y: 10.0 }));
    moved(&mut pointer, &mut scene, 80.0, 10.0);
    assert_eq!(scene.raised(), [Event::Drag { node: a, phase: Phase::Move, x: 80.0, y: 10.0 }]);
    assert!(scene.state(a).hovered && !scene.state(b).hovered && pointer.cursor == Cursor::Grab);
    let acts = up(&mut pointer, &mut scene, Button::Left, (80.0, 10.0), PLAIN);
    assert!(acts.contains(&Act::Release));
    let raised = scene.raised();
    assert!(raised.contains(&Event::Drag { node: a, phase: Phase::End, x: 80.0, y: 10.0 }));
    assert!(!raised.iter().any(|event| matches!(event, Event::Click { .. })) && scene.state(b).hovered);
    down(&mut pointer, &mut scene, (Button::Left, 10.0, 10.0), Instant::now(), RULES, PLAIN);
    scene.raised();
    lost(&mut pointer, &mut scene);
    let raised = scene.raised();
    assert!(raised.contains(&Event::Drag { node: a, phase: Phase::Cancel, x: 10.0, y: 10.0 }));
    assert!(raised.contains(&Event::Press { node: a, on: false }) && pointer.pressed.is_none());
    let acts = down(&mut pointer, &mut scene, (Button::Right, 10.0, 10.0), Instant::now(), RULES, PLAIN);
    let dragged = scene.raised().iter().any(|event| matches!(event, Event::Drag { .. }));
    assert!(!acts.contains(&Act::Capture) && !dragged);
}

#[test]
fn a_disabled_node_takes_no_press_and_a_views_capture_ends_with_the_next_press() {
    let (mut scene, a, b) = pair();
    scene.set_input(a, Input { hit: Hit::Box, disabled: true, cursor: Cursor::NotAllowed, ..Input::default() });
    let mut pointer = Pointer::default();
    let acts = down(&mut pointer, &mut scene, (Button::Left, 10.0, 10.0), Instant::now(), RULES, PLAIN);
    assert!(acts.contains(&Act::Cursor(Cursor::NotAllowed)) && pointer.pressed.is_none());
    assert!(!scene.state(a).pressed && !scene.state(a).hovered);
    up(&mut pointer, &mut scene, Button::Left, (10.0, 10.0), PLAIN);
    assert!(clicks(&mut scene).is_empty());
    pointer.captured = Some(b);
    moved(&mut pointer, &mut scene, 5.0, 5.0);
    assert!(scene.raised().contains(&Event::Drag { node: b, phase: Phase::Move, x: 5.0, y: 5.0 }));
    let acts = down(&mut pointer, &mut scene, (Button::Left, 7.0, 6.0), Instant::now(), RULES, PLAIN);
    assert!(acts.contains(&Act::Release) && pointer.captured.is_none() && pointer.pressed.is_none());
    assert!(scene.raised().contains(&Event::Drag { node: b, phase: Phase::End, x: 7.0, y: 6.0 }));
}

#[test]
fn a_press_in_a_field_selects_through_the_field_and_a_right_click_opens_its_menu() {
    let (mut scene, _) = scene();
    let root = scene.root();
    let field = scene.add(root, Content::Field(field_look()));
    scene.set_rect(field, at(10.0, 10.0, 200.0, 30.0));
    scene.set_input(field, crate::field::INPUT);
    let mut pointer = Pointer::default();
    let shift = Mods { shift: true, ..PLAIN };
    let acts = down(&mut pointer, &mut scene, (Button::Left, 30.0, 20.0), Instant::now(), RULES, shift);
    let pressed = Act::FieldPress { node: field, x: 30.0, y: 20.0, count: 1, shift: true };
    assert!(acts.ends_with(&[Act::Capture, pressed]), "{acts:?}");
    assert_eq!(moved(&mut pointer, &mut scene, 60.0, 20.0), [Act::FieldDrag { node: field, x: 60.0, y: 20.0 }]);
    let acts = up(&mut pointer, &mut scene, Button::Left, (60.0, 20.0), PLAIN);
    assert!(acts.ends_with(&[Act::FieldLift { node: field }, Act::Release]), "{acts:?}");
    assert_eq!(clicks(&mut scene), [(field, 1)]);
    let acts = down(&mut pointer, &mut scene, (Button::Right, 40.0, 20.0), Instant::now(), RULES, PLAIN);
    assert!(!acts.iter().any(|act| matches!(act, Act::FieldPress { .. })));
    let menu = up(&mut pointer, &mut scene, Button::Right, (40.0, 20.0), PLAIN);
    assert_eq!(menu, [Act::FieldMenu { node: field }]);
    assert!(!scene.raised().iter().any(|event| matches!(event, Event::Context { .. })));
    assert_eq!(cursor_of(&scene, Some(field)), Cursor::Text);
}

fn finger(pointer: &mut Pointer, scene: &mut Scene, touched: touch::Touched, y: f32, at: Instant) -> Vec<Act> {
    touch::contact(pointer, scene, touch::Contact { touched, id: 7, x: 100.0, y }, at, RULES, PLAIN)
}

#[test]
fn a_finger_taps_a_click_holds_a_context_and_slides_a_page_without_clicking() {
    use touch::Touched::{Down, Lift, Slide};
    let (mut scene, _) = scene();
    let root = scene.root();
    let look = ScrollLook { axis: Axis::Vertical, bar: Bar::None, fade: 0.0, contain: false };
    let page = scene.add(root, Content::Scroll(look));
    scene.set_rect(page, at(0.0, 0.0, 400.0, 300.0));
    let column = scene.add(page, Content::Group);
    scene.set_rect(column, at(0.0, 0.0, 400.0, 1200.0));
    let card = boxed(&mut scene, column, at(0.0, 0.0, 400.0, 1200.0), 0.0);
    let mut pointer = Pointer::default();
    let start = Instant::now();
    let after = |after: u64| start + Duration::from_millis(after);
    finger(&mut pointer, &mut scene, Down, 100.0, after(0));
    finger(&mut pointer, &mut scene, Lift, 103.0, after(80));
    assert_eq!(clicks(&mut scene), [(card, 1)]);
    assert!(!scene.state(card).hovered && pointer.finger.is_none());
    finger(&mut pointer, &mut scene, Down, 100.0, after(1000));
    finger(&mut pointer, &mut scene, Lift, 100.0, after(1700));
    assert!(scene.raised().contains(&Event::Context { node: card, x: 100.0, y: 100.0 }));
    finger(&mut pointer, &mut scene, Down, 200.0, after(3000));
    finger(&mut pointer, &mut scene, Slide, 170.0, after(3016));
    assert_eq!(scroll::offset(&scene, page), 30.0);
    finger(&mut pointer, &mut scene, Slide, 140.0, after(3032));
    finger(&mut pointer, &mut scene, Lift, 140.0, after(3300));
    assert_eq!(scroll::offset(&scene, page), 60.0);
    let raised = scene.raised();
    assert!(raised.contains(&Event::Wheel { node: page, dy: 30.0, dx: 0.0 }));
    assert!(!raised.iter().any(|event| matches!(event, Event::Click { .. } | Event::Context { .. })));
}

#[test]
fn the_wheel_reaches_a_page_under_full_window_groups_that_only_hold_children() {
    let (mut scene, _) = scene();
    let root = scene.root();
    let look = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };
    let page = scene.add(root, Content::Scroll(look));
    scene.set_rect(page, at(0.0, 0.0, 400.0, 300.0));
    let column = scene.add(page, Content::Group);
    scene.set_rect(column, at(0.0, 0.0, 400.0, 1200.0));
    let label = scene.add(column, words("Language"));
    scene.set_rect(label, at(10.0, 10.0, 200.0, 20.0));
    let toasts = scene.add(root, Content::Group);
    scene.set_rect(toasts, at(0.0, 0.0, 400.0, 300.0));
    boxed(&mut scene, toasts, at(300.0, 260.0, 90.0, 30.0), 4.0);
    assert!(wheel(&mut scene, 100.0, 20.0, 100.0, 0.0));
    assert_eq!(scroll::offset(&scene, page), 100.0);
    assert!(wheel(&mut scene, 300.0, 150.0, 100.0, 0.0));
    assert_eq!(scroll::offset(&scene, page), 200.0);
    assert!(!wheel(&mut scene, 320.0, 270.0, 100.0, 0.0));
    let veil = scene.add(root, panel(0.0));
    scene.set_rect(veil, at(0.0, 0.0, 400.0, 300.0));
    assert!(!wheel(&mut scene, 100.0, 20.0, 100.0, 0.0));
    assert_eq!(scroll::offset(&scene, page), 200.0);
}

#[derive(Clone, Copy)]
struct Css {
    from: f32,
    to: f32,
    start: Instant,
    ms: f32,
    back: f32,
    factor: f32,
}

impl Css {
    const CURVE: Curve = Curve { x1: 0.4, y1: 0.0, x2: 0.2, y2: 1.0 };

    fn rest(start: Instant) -> Css {
        Css { from: 0.0, to: 0.0, start, ms: 0.0, back: 0.0, factor: 1.0 }
    }

    fn eased(&self, now: Instant) -> f32 {
        let into = now.saturating_duration_since(self.start).as_secs_f32() * 1000.0;
        Css::CURVE.y((into / self.ms.max(f32::MIN_POSITIVE)).min(1.0))
    }

    fn at(&self, now: Instant) -> f32 {
        self.from + (self.to - self.from) * self.eased(now)
    }

    fn go(&mut self, to: f32, now: Instant) {
        let (value, running) = (self.at(now), now < self.start + Duration::from_secs_f32(self.ms / 1000.0));
        *self = if running && to == self.back {
            let factor = (self.eased(now) * self.factor + 1.0 - self.factor).clamp(0.0, 1.0);
            Css { from: value, to, start: now, ms: 150.0 * factor, back: self.to, factor }
        } else {
            Css { from: value, to, start: now, ms: 150.0, back: value, factor: 1.0 }
        };
    }
}

#[test]
fn a_quick_sweep_fades_each_row_from_the_move_that_leaves_it_as_css_transitions_do() {
    if crate::motion::reduced() {
        return;
    }
    let (mut scene, book) = scene();
    let root = scene.root();
    let lit = Content::Box(BoxLook { fill: Fill::Solid(Color { a: 0.05, ..WHITE }), ..BoxLook::default() });
    let rows: Vec<NodeId> = (0..6)
        .map(|row| {
            let node = boxed(&mut scene, root, at(0.0, row as f32 * 33.0, 200.0, 33.0), 7.0);
            scene.set_states(node, States { hover: Some(lit.clone()), press: None, press_scale: None, ms: 150 });
            node
        })
        .collect();
    scene.arrange(1.0);
    let start = Instant::now();
    let mut web = vec![Css::rest(start); rows.len()];
    let mut pointer = Pointer::default();
    let shown = |scene: &Scene, now: Instant| -> Vec<f32> {
        rows.iter().map(|row| scene.node(*row).map_or(0.0, |node| node.hover.at(now))).collect()
    };
    for ms in 0..=400u64 {
        let now = start + Duration::from_millis(ms);
        let row = (ms / 30) as usize;
        if ms % 30 == 0 && row < rows.len() {
            let before = shown(&scene, now);
            moved(&mut pointer, &mut scene, 100.0, row as f32 * 33.0 + 16.0);
            scene.reveal(now);
            web[row].go(1.0, now);
            if row > 0 {
                web[row - 1].go(0.0, now);
                let left = format!("go {} Hover", rows[row - 1].index);
                assert_eq!(told(&book, &left).last(), Some(&format!("{left} {}->0", before[row - 1])), "at {ms} ms");
            }
        }
        let native = shown(&scene, now);
        for (at, (value, css)) in native.iter().zip(&web).enumerate() {
            assert!((value - css.at(now)).abs() < 0.01, "row {at} at {ms} ms: {value} against {}", css.at(now));
        }
        let count = |values: &mut dyn Iterator<Item = f32>| values.filter(|value| *value >= 0.1).count();
        let css = count(&mut web.iter().map(|css| css.at(now)));
        assert!(count(&mut native.into_iter()) <= css, "at {ms} ms");
    }
    assert!(told(&book, "go").iter().all(|call| !call.contains(',')), "{:?}", told(&book, "go"));
}
