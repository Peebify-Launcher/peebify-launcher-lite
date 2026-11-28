// ------------ Flush Tests ------------
// The paint pass through a canvas that only writes down what it is asked and a pen that draws nothing: no
// compositor and no device. The real canvas and the real pen are tried in compose's and the stage's tests.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use windows::core::Error;
use windows::Win32::Foundation::E_FAIL;

use super::*;
use crate::look::{Border, Corners, Fill, Shadow, Sides};
use crate::runs::Trim;
use crate::scene::NodeState;
use crate::spring::Spring;
use crate::text::{Font, LineHeight};
use crate::{Color, Curve};

const EASE: Timed = Timed { curve: Curve { x1: 0.25, y1: 0.1, x2: 0.25, y2: 1.0 }, ms: 160 };
const BLACK: Color = Color { r: 0, g: 0, b: 0, a: 0.8 };
const TOAST_SHADOW: Shadow = Shadow { dx: 0.0, dy: 10.0, blur: 30.0, spread: -10.0, color: BLACK, inset: false };
const THUMB: Motion = Motion::Spring(Spring { stiffness: 500.0, damping: 35.0 });

#[derive(Default)]
pub(crate) struct Book {
    calls: Vec<String>,
    refuse_go: bool,
}

struct Fake(Rc<RefCell<Book>>);

impl Fake {
    fn note(&self, call: String) -> Result<()> {
        self.0.borrow_mut().calls.push(call);
        Ok(())
    }
}

fn index(id: Option<NodeId>) -> Option<u32> {
    id.map(|id| id.index)
}

impl Canvas for Fake {
    fn make(&mut self, node: NodeId, _: &Content, parent: Option<NodeId>, above: Option<NodeId>) -> Result<()> {
        self.note(format!("make {} in {:?} above {:?}", node.index, index(parent), index(above)))
    }

    fn restack(&mut self, node: NodeId, above: Option<NodeId>) -> Result<()> {
        self.note(format!("restack {} above {:?}", node.index, index(above)))
    }

    fn discard(&mut self, node: NodeId) -> Result<()> {
        self.note(format!("discard {}", node.index))
    }

    fn restyle(&mut self, scale: f32) -> Result<()> {
        self.note(format!("restyle {scale}"))
    }

    fn place(&mut self, node: NodeId, x: i32, y: i32) -> Result<()> {
        self.note(format!("place {} {x} {y}", node.index))
    }

    fn shape(&mut self, node: NodeId, size: (i32, i32), origin: (f32, f32)) -> Result<()> {
        self.note(format!("shape {} {}x{} {origin:?}", node.index, size.0, size.1))
    }

    fn dress(&mut self, node: NodeId, _: &Content, area: Px) -> Result<()> {
        self.note(format!("dress {} {}x{}", node.index, area.w, area.h))
    }

    fn light(&mut self, node: NodeId, _: &Content, states: &States) -> Result<()> {
        self.note(format!("light {} {}", node.index, states.ms))
    }

    fn clip(&mut self, node: NodeId, clip: &Clip) -> Result<()> {
        self.note(format!("clip {} {clip:?}", node.index))
    }

    fn put(&mut self, node: NodeId, channel: Channel, value: f32) -> Result<()> {
        self.note(format!("put {} {channel:?} {value}", node.index))
    }

    fn go(&mut self, node: NodeId, channel: Channel, legs: &[Leg], _: Instant) -> Result<()> {
        if self.0.borrow().refuse_go {
            return Err(Error::from(E_FAIL));
        }
        let legs: Vec<String> = legs.iter().map(|leg| format!("{}->{}", leg.from, leg.to)).collect();
        self.note(format!("go {} {channel:?} {}", node.index, legs.join(",")))
    }

    fn still(&mut self, node: NodeId) -> Result<()> {
        self.note(format!("still {}", node.index))
    }

    fn ink(&mut self, node: NodeId, drawn: Option<&Drawn>) -> Result<()> {
        self.note(format!("ink {} {}", node.index, drawn.is_some()))
    }
}

pub(crate) fn scene() -> (Scene, Rc<RefCell<Book>>) {
    let book = Rc::new(RefCell::new(Book::default()));
    (Scene::with(Box::new(Fake(book.clone())), 7), book)
}

pub(crate) fn words(text: &str) -> Content {
    Content::Text(TextLook {
        text: text.to_string(),
        font: Font { stack: &["Segoe UI"], size: 13.0, weight: 400 },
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
    })
}

pub(crate) fn told(book: &Rc<RefCell<Book>>, what: &str) -> Vec<String> {
    book.borrow().calls.iter().filter(|call| call.starts_with(what)).cloned().collect()
}

fn rim(width: f32, color: Color) -> Option<Border> {
    Some(Border { width, color, sides: Sides::all(), dashed: false })
}

fn look(shadow: Option<Shadow>) -> BoxLook {
    let white = Color { r: 255, g: 255, b: 255, a: 0.1 };
    BoxLook {
        fill: Fill::Solid(Color { r: 10, g: 10, b: 14, a: 0.92 }),
        border: rim(1.0, white),
        radius: Corners::all(10.0),
        shadows: shadow.into_iter().collect(),
    }
}

fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

fn moved(scene: &mut Scene, id: NodeId, to: &[(Property, f32)]) {
    scene.ask(id, to, Motion::Timed(EASE), Duration::ZERO, false);
}

fn painted(scene: &mut Scene, generation: Option<u32>, shown: bool) -> Vec<u64> {
    let mut keys = Vec::new();
    scene.paint(generation, shown, &mut |key, _| {
        keys.push(key);
        Ok(None)
    });
    keys
}

fn readout(scene: &mut Scene) -> [NodeId; 7] {
    let toast = scene.add(scene.root(), Content::Group);
    let plate = scene.add(toast, Content::Box(look(Some(TOAST_SHADOW))));
    let saved = scene.add(toast, words("Screenshot saved"));
    let badge = scene.add(scene.root(), Content::Group);
    let frame = scene.add(badge, Content::Box(look(None)));
    let dot = scene.add(badge, Content::Box(BoxLook { radius: Corners::all(3.5), border: None, ..look(None) }));
    let time = scene.add(badge, words("0:07"));
    scene.hide_until_drawn(toast, true);
    scene.hide_until_drawn(badge, true);
    scene.set_rect(toast, at(100.0, 200.0, 300.0, 38.0));
    scene.set_rect(plate, at(0.0, 0.0, 300.0, 38.0));
    [toast, plate, saved, badge, frame, dot, time]
}

#[test]
fn css_px_become_physical_px_rounded_from_absolute_positions_at_every_scale() {
    for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
        let px = |css: f32| (css * scale).round() as i32;
        let left = physical(at(10.4, 4.7, 33.3, 17.55), scale);
        assert_eq!((left.x, left.y), (px(10.4), px(4.7)), "at {scale}");
        assert_eq!((left.x + left.w, left.y + left.h), (px(10.4 + 33.3), px(4.7 + 17.55)), "at {scale}");
        assert_eq!(physical(at(10.4 + 33.3, 4.7, 33.3, 17.55), scale).x, left.x + left.w, "at {scale}");
        let (mut scene, book) = scene();
        let group = scene.add(scene.root(), Content::Group);
        let inner = scene.add(group, Content::Box(look(None)));
        let deep = scene.add(inner, words("deep"));
        scene.set_rect(group, at(10.4, 20.6, 200.0, 50.0));
        scene.set_rect(inner, at(0.4, 0.3, 99.3, 20.3));
        scene.set_laid(deep, at(16.2, 9.1, 60.0, 17.55));
        scene.arrange(scale);
        let (x, y) = ([10.4, 10.4 + 0.4, 10.4 + 0.4 + 16.2].map(px), [20.6, 20.6 + 0.3, 20.6 + 0.3 + 9.1].map(px));
        let expected = [
            "place 0 0 0".to_string(),
            format!("place {} {} {}", group.index, x[0], y[0]),
            format!("place {} {} {}", inner.index, x[1] - x[0], y[1] - y[0]),
            format!("place {} {} {}", deep.index, x[2] - x[1], y[2] - y[1]),
        ];
        assert_eq!(told(&book, "place"), expected, "at {scale}");
        let size = (px(10.4 + 0.4 + 99.3) - x[1], px(20.6 + 0.3 + 20.3) - y[1]);
        assert_eq!(told(&book, "dress"), [format!("dress {} {}x{}", inner.index, size.0, size.1)], "at {scale}");
        let shaped = format!("shape 2 {}x{} (0.5, 0.5)", size.0, size.1);
        assert_eq!(told(&book, &format!("shape {} ", inner.index)), [shaped]);
        let made = [1, 2, 3].map(|node| format!("make {node} in Some({}) above None", node - 1));
        assert_eq!(told(&book, "make")[1..], made);
        assert_eq!(told(&book, "restyle").len(), usize::from(scale != 1.0));
    }
}

#[test]
fn a_node_is_redrawn_when_its_content_generation_or_scale_changed() {
    let (mut scene, book) = scene();
    let label = scene.add(scene.root(), words("0:07"));
    let plain = scene.add(scene.root(), Content::Box(look(None)));
    scene.arrange(1.5);
    let key = scene.key(label.index);
    assert_eq!(key, (7 << 32) | u64::from(label.index));
    assert!(painted(&mut scene, None, true).is_empty());
    assert!(painted(&mut scene, Some(1), false).is_empty());
    assert!(!scene.drawn(label) && scene.drawn(plain));
    assert_eq!(painted(&mut scene, Some(1), true), [key]);
    assert!(scene.drawn(label));
    assert!(painted(&mut scene, Some(1), true).is_empty());
    scene.set_content(label, words("0:07"));
    scene.set_content(label, Content::Group);
    assert!(painted(&mut scene, Some(1), true).is_empty());
    scene.set_content(label, words("0:08"));
    assert!(!scene.drawn(label));
    assert_eq!(painted(&mut scene, Some(1), true), [key]);
    assert_eq!(painted(&mut scene, Some(2), true), [key]);
    scene.arrange(2.0);
    assert!(!scene.drawn(label));
    assert_eq!(painted(&mut scene, Some(2), true), [key]);
    assert!(painted(&mut scene, Some(2), true).is_empty());
    scene.set_content(label, words("0:09"));
    let mut tries = 0;
    let pass = scene.paint(Some(2), true, &mut |_, _| {
        tries += 1;
        Err(Health::Bug)
    });
    assert_eq!((pass, tries), (Pass::default(), 1));
    assert!(!scene.drawn(label));
    assert!(painted(&mut scene, Some(2), true).is_empty());
    scene.set_content(label, words("0:10"));
    let pass = scene.paint(Some(2), true, &mut |_, _| Err(Health::Lost));
    assert_eq!(pass, Pass { drew: false, lost: true });
    assert_eq!(painted(&mut scene, Some(2), true), [key]);
    assert_eq!(told(&book, "ink").len(), 5);
    assert_eq!(told(&book, "restyle"), ["restyle 1.5", "restyle 1.5", "restyle 1.5", "restyle 2"]);
}

#[test]
fn a_group_stays_hidden_until_its_surfaces_are_drawn() {
    let (mut scene, book) = scene();
    let now = Instant::now();
    let [toast, ..] = readout(&mut scene);
    assert_eq!(toast.index, 1);
    let fades = |book: &Rc<RefCell<Book>>| told(book, "put 1 Value(Opacity) ");
    scene.set(toast, Property::Opacity, 0.0);
    scene.set(toast, Property::OffsetY, 6.0);
    moved(&mut scene, toast, &[(Property::Opacity, 1.0), (Property::OffsetY, 0.0)]);
    scene.arrange(1.5);
    assert!(painted(&mut scene, None, true).is_empty());
    assert!(scene.reveal(now).is_empty());
    assert!(!scene.drawn(toast));
    assert_eq!(fades(&book), ["put 1 Value(Opacity) 0"]);
    assert_eq!(scene.value(toast, Property::Opacity, now + Duration::from_secs(1)), 0.0);
    let mut first = true;
    let mut pen = |_: u64, _: Ink| {
        if std::mem::take(&mut first) {
            Ok(None)
        } else {
            Err(Health::Lost)
        }
    };
    assert_eq!(scene.paint(Some(1), true, &mut pen), Pass { drew: true, lost: true });
    assert!(scene.reveal(now).is_empty());
    assert!(!scene.drawn(toast) && told(&book, "go").is_empty());
    assert_eq!(painted(&mut scene, Some(1), true).len(), 2);
    let started = scene.reveal(now);
    assert!(scene.drawn(toast));
    assert_eq!(started, [Later::Tidy(toast, 1, Duration::from_millis(210))]);
    assert_eq!(told(&book, "go"), ["go 1 Value(Opacity) 0->1", "go 1 Value(OffsetY) 6->0"]);
    assert!((scene.value(toast, Property::Opacity, now + Duration::from_millis(80)) - 0.8024).abs() < 0.001);
    assert_eq!(scene.value(toast, Property::OffsetY, now + Duration::from_millis(160)), 0.0);
    assert_eq!(fades(&book).len(), 1);
    assert!(painted(&mut scene, None, true).is_empty());
    assert!(scene.reveal(now).is_empty());
    assert!(!scene.drawn(toast));
    assert_eq!(fades(&book).len(), 2);
    assert_eq!(painted(&mut scene, Some(2), true).len(), 3);
    assert!(scene.reveal(now).is_empty());
    assert_eq!(fades(&book)[2..], ["put 1 Value(Opacity) 1"]);
    scene.set(toast, Property::OffsetY, 2.0);
    scene.arrange(1.5);
    scene.tidy(toast, 1);
    scene.tidy(toast, 1);
    assert_eq!(told(&book, "still"), ["still 1"]);
    assert_eq!(told(&book, "place 1 "), ["place 1 150 300", "place 1 150 300"]);
    assert!(scene.reveal(now).is_empty());
    assert_eq!(told(&book, "put 1 Value(OffsetY)"), ["put 1 Value(OffsetY) 2"]);
    book.borrow_mut().refuse_go = true;
    moved(&mut scene, toast, &[(Property::Opacity, 0.0)]);
    assert!(scene.reveal(now).is_empty());
    assert_eq!(scene.value(toast, Property::Opacity, now), 0.0);
    assert_eq!(fades(&book).last().unwrap(), "put 1 Value(Opacity) 0");
    assert_eq!(told(&book, "still").len(), 2);
    assert!(!scene.sound());
}

#[test]
fn every_property_moves_on_the_canvas_and_a_delayed_leg_rides_with_the_one_before() {
    let (mut scene, book) = scene();
    let now = Instant::now();
    let pill = scene.add(scene.root(), Content::Group);
    scene.arrange(1.0);
    scene.ask(pill, &[(Property::ScaleY, 1.9)], Motion::Timed(EASE), Duration::ZERO, false);
    scene.ask(pill, &[(Property::EdgeLeft, 40.0)], THUMB, Duration::ZERO, false);
    scene.ask(pill, &[(Property::ScaleY, 1.0)], Motion::Timed(EASE), Duration::from_millis(160), false);
    let started = scene.reveal(now);
    let expected = ["go 1 Value(ScaleY) 1->1.9", "go 1 Value(EdgeLeft) 0->40", "go 1 Value(ScaleY) 1->1.9,1.9->1"];
    assert_eq!(told(&book, "go"), expected);
    let [Later::Tidy(node, 1, after)] = started[..] else {
        panic!("one tidy for the whole node: {started:?}");
    };
    assert!(node == pill && after >= Duration::from_millis(370), "{after:?}");
    assert!((scene.value(pill, Property::ScaleY, now + Duration::from_millis(80)) - 1.722).abs() < 0.01);
    assert!((scene.value(pill, Property::ScaleY, now + Duration::from_millis(160)) - 1.9).abs() < 1e-5);
    assert_eq!(scene.value(pill, Property::ScaleY, now + Duration::from_millis(320)), 1.0);
    let edge = scene.value(pill, Property::EdgeLeft, now + Duration::from_millis(60));
    assert!(edge > 10.0 && edge < 40.0, "{edge}");
    scene.ask(pill, &[(Property::OffsetY, 8.0)], THUMB, Duration::ZERO, false);
    assert_eq!(scene.reveal(now).len(), 1);
    assert_eq!(told(&book, "go").last().unwrap(), "go 1 Value(OffsetY) 0->8");
    assert_eq!(scene.value(pill, Property::OffsetY, now + Duration::from_secs(5)), 8.0);
    assert!(told(&book, "put 1 Value(OffsetY)").is_empty() && told(&book, "place 1 ") == ["place 1 0 0"]);
    scene.tidy(pill, 2);
    assert_eq!(told(&book, "still"), ["still 1"]);
    assert!(scene.reveal(now).is_empty());
    assert!(told(&book, "put 1 Value(OffsetY)").is_empty() && told(&book, "put 1 Value(Scale").is_empty());
    scene.repeat(pill, Property::Opacity, 1.0, 0.4, Timed { ms: 1000, ..EASE }, true);
    let started = scene.reveal(now);
    let serial = match started[..] {
        [Later::Tidy(..), Later::Leg(node, serial, after)] if node == pill && after.as_millis() == 1000 => serial,
        _ => panic!("a repeat leg is re-armed when it ends: {started:?}"),
    };
    scene.next_leg(pill, serial);
    assert_eq!(scene.reveal(now + Duration::from_secs(1)).len(), 2);
    assert_eq!(told(&book, "go 1 Value(Opacity)"), ["go 1 Value(Opacity) 1->0.4", "go 1 Value(Opacity) 0.4->1"]);
}

#[test]
fn a_dropped_generation_redraws_every_surface_once_and_makes_no_new_visual() {
    let (mut scene, book) = scene();
    let now = Instant::now();
    let [toast, plate, saved, badge, _, _, time] = readout(&mut scene);
    scene.arrange(1.5);
    assert_eq!(told(&book, "make").len(), 8);
    let inked = [plate, saved, time].map(|id| scene.key(id.index));
    assert_eq!(painted(&mut scene, Some(1), true), inked);
    scene.reveal(now);
    assert!(scene.drawn(scene.root()));
    assert!(painted(&mut scene, None, true).is_empty());
    scene.reveal(now);
    assert!(!scene.drawn(toast) && !scene.drawn(badge));
    scene.arrange(1.5);
    assert_eq!(painted(&mut scene, Some(2), true), inked);
    assert!(painted(&mut scene, Some(2), true).is_empty());
    scene.arrange(1.5);
    scene.reveal(now);
    assert!(scene.drawn(toast) && scene.drawn(badge));
    assert_eq!(told(&book, "make").len(), 8);
    assert!(told(&book, "discard").is_empty());
    assert_eq!(told(&book, "ink").len(), 6);
    assert!(scene.sound());
}

#[test]
fn a_scale_change_lands_every_move_and_redraws_every_text_at_the_new_scale() {
    let (mut scene, book) = scene();
    let now = Instant::now();
    let [toast, plate, saved, _, _, _, time] = readout(&mut scene);
    scene.arrange(1.0);
    let inked = [plate, saved, time].map(|id| scene.key(id.index));
    assert_eq!(painted(&mut scene, Some(1), true), inked);
    moved(&mut scene, toast, &[(Property::Opacity, 0.0), (Property::OffsetY, 6.0)]);
    let started = scene.reveal(now);
    let [Later::Tidy(node, run, _)] = started[..] else {
        panic!("one move started: {started:?}");
    };
    scene.set_rect(toast, at(120.0, 200.0, 300.0, 38.0));
    scene.arrange(1.0);
    assert_eq!(told(&book, "place 1 ").last().unwrap(), "place 1 120 200");
    book.borrow_mut().calls.clear();
    scene.arrange(1.5);
    assert_eq!(scene.value(toast, Property::Opacity, now), 0.0);
    assert_eq!(scene.value(toast, Property::OffsetY, now), 6.0);
    assert_eq!(told(&book, "still"), ["still 1"]);
    assert_eq!(told(&book, "place").len(), 8);
    assert_eq!(told(&book, "place 1 "), ["place 1 180 300"]);
    assert_eq!(told(&book, "dress").len(), 3);
    assert_eq!(told(&book, "shape").len(), 8);
    assert!(!scene.drawn(saved) && !scene.drawn(time));
    assert_eq!(painted(&mut scene, Some(1), true), inked);
    for id in [saved, time] {
        assert_eq!(scene.node(id).unwrap().drawn, Some((1, 1.5)));
    }
    assert!(scene.reveal(now).is_empty());
    assert_eq!(told(&book, "put"), ["put 1 Value(Opacity) 0"]);
    book.borrow_mut().calls.clear();
    scene.tidy(node, run);
    assert!(book.borrow().calls.is_empty());
    scene.rescaled(2.0);
    assert_eq!((scene.scale, told(&book, "restyle").len()), (2.0, 1));
    scene.arrange(2.0);
    assert_eq!((told(&book, "restyle").len(), told(&book, "place 1 ")), (1, vec!["place 1 240 400".to_string()]));
}

#[test]
fn after_a_rescale_no_surface_is_left_at_the_old_scale_when_the_reveal_starts() {
    let (mut scene, book) = scene();
    let [toast, plate, saved, badge, frame, dot, time] = readout(&mut scene);
    scene.arrange(1.0);
    painted(&mut scene, Some(1), true);
    assert!(scene.drawn_at(1.0) && !scene.drawn_at(1.5));
    scene.rescaled(1.5);
    assert!(!scene.drawn_at(1.5) && !scene.drawn_at(1.0));
    book.borrow_mut().calls.clear();
    scene.arrange(1.5);
    assert!(!scene.drawn_at(1.5));
    painted(&mut scene, Some(1), false);
    assert!(!scene.drawn_at(1.5));
    assert_eq!(painted(&mut scene, Some(1), true), [plate, saved, time].map(|id| scene.key(id.index)));
    assert!(scene.drawn_at(1.5));
    for id in [toast, plate, saved, badge, frame, dot, time] {
        let node = scene.node(id).unwrap();
        assert!(node.shaped && node.dressed && node.spot.is_some(), "node {}", id.index);
        assert!(node.drawn.is_none_or(|drawn| drawn == (1, 1.5)), "node {}", id.index);
    }
    assert_eq!(told(&book, "dress 2 "), ["dress 2 450x57"]);
    assert_eq!(told(&book, "dress").len(), 3);
    assert!(scene.drawn(toast) && scene.drawn(badge));
    scene.set_content(saved, words("Screenshot copied"));
    assert!(!scene.drawn_at(1.5));
    scene.arrange(1.5);
    painted(&mut scene, Some(1), true);
    assert!(scene.drawn_at(1.5) && !scene.drawn_at(2.0));
}

#[test]
fn a_shadow_belongs_to_its_box_and_follows_its_rectangle() {
    let toast_look = look(Some(TOAST_SHADOW));
    let (mut scene, book) = scene();
    let [toast, plate, ..] = readout(&mut scene);
    scene.arrange(1.5);
    let key = scene.key(plate.index);
    let mut cast = Vec::new();
    let mut pen = |_: u64, ink: Ink| {
        if let Ink::Shadow(look, size) = ink {
            cast.push((look.shadows.first().copied(), size));
        }
        Ok(None)
    };
    scene.paint(Some(1), true, &mut pen);
    scene.set_rect(toast, at(140.0, 260.0, 300.0, 38.0));
    scene.arrange(1.5);
    scene.paint(Some(1), true, &mut pen);
    scene.set_content(plate, Content::Box(BoxLook { border: rim(1.0, BLACK), ..toast_look }));
    scene.arrange(1.5);
    scene.paint(Some(1), true, &mut pen);
    scene.set_rect(plate, at(0.0, 0.0, 360.0, 38.0));
    scene.arrange(1.5);
    scene.paint(Some(1), true, &mut pen);
    scene.set_content(plate, Content::Box(look(None)));
    scene.arrange(1.5);
    scene.paint(Some(1), true, &mut pen);
    let soft = Shadow { blur: 12.0, ..TOAST_SHADOW };
    scene.set_content(plate, Content::Box(look(Some(soft))));
    scene.arrange(1.5);
    scene.paint(Some(1), true, &mut pen);
    let all = [(TOAST_SHADOW, (450, 57)), (TOAST_SHADOW, (540, 57)), (soft, (540, 57))];
    assert_eq!(cast, all.map(|(shadow, size)| (Some(shadow), size)));
    let dressed = [(450, 57), (450, 57), (540, 57), (540, 57), (540, 57)];
    assert_eq!(told(&book, "dress 2 "), dressed.map(|(w, h)| format!("dress 2 {w}x{h}")));
    assert_eq!(told(&book, "place 2 "), ["place 2 0 0"]);
    scene.remove(plate);
    assert_eq!(scene.forgotten(), [key]);
    scene.arrange(1.5);
    assert_eq!(told(&book, "discard"), ["discard 2"]);
    assert_eq!(told(&book, "make").len(), 8);
    assert!(scene.takes_ink() && !scene.node(toast).unwrap().content.takes_ink());
}

#[test]
fn a_child_is_made_and_restacked_above_the_sibling_before_it_and_clipped_when_asked() {
    let (mut scene, book) = scene();
    let list = scene.add(scene.root(), Content::Group);
    let [a, b] = ["a", "b"].map(|name| scene.add(list, words(name)));
    scene.arrange(1.0);
    let first = scene.insert(list, 0, words("first"));
    let middle = scene.insert(list, 2, words("middle"));
    scene.arrange(1.0);
    let made = told(&book, "make");
    let under = |id: NodeId, above: &str| format!("make {} in Some(1) above {above}", id.index);
    assert_eq!(made[2..4], [under(a, "None"), under(b, "Some(2)")]);
    assert_eq!(made[4..], [under(first, "None"), under(middle, "Some(2)")]);
    scene.reorder(first, 3);
    scene.set_clip(list, Clip::Rounded(Corners::all(9.0)));
    scene.arrange(1.0);
    assert_eq!(scene.children(list), [a, middle, b, first]);
    assert_eq!(told(&book, "restack"), [format!("restack {} above Some({})", first.index, b.index)]);
    assert_eq!(told(&book, "clip 1 Rounded").len(), 1);
    scene.arrange(1.0);
    assert_eq!((told(&book, "restack").len(), told(&book, "clip 1 Rounded").len()), (1, 1));
    scene.set_rect(list, at(0.0, 0.0, 50.0, 50.0));
    scene.arrange(1.0);
    assert_eq!(told(&book, "clip 1 Rounded").len(), 2);
    scene.set_on_top(a, true);
    scene.arrange(1.0);
    assert_eq!(scene.children(list), [a, middle, b, first]);
    assert_eq!(told(&book, "restack")[1], format!("restack {} above Some({})", a.index, first.index));
    scene.set_on_top(a, false);
    scene.arrange(1.0);
    assert_eq!(told(&book, "restack")[2], format!("restack {} above None", a.index));
}

#[test]
fn a_nodes_state_looks_are_lit_and_lerped_toward_its_hover_and_press() {
    let (mut scene, book) = scene();
    let now = Instant::now();
    let button = scene.add(scene.root(), Content::Box(look(None)));
    let lighter = Content::Box(BoxLook { fill: Fill::Solid(Color { r: 40, g: 40, b: 44, a: 0.92 }), ..look(None) });
    scene.set_states(button, States { hover: Some(lighter), press: None, press_scale: Some(0.97), ms: 150 });
    scene.arrange(1.0);
    assert_eq!(told(&book, "light"), ["light 1 150"]);
    assert!(scene.reveal(now).is_empty());
    scene.set_state(button, NodeState { hovered: true, ..NodeState::default() });
    let lit = scene.reveal(now);
    let hover = if motion::reduced() { "put 1 Hover 1" } else { "go 1 Hover 0->1" };
    let moved: Vec<String> = told(&book, "go 1 Hover").into_iter().chain(told(&book, "put 1 Hover")).collect();
    assert_eq!(moved, [hover]);
    assert_eq!(lit.len(), usize::from(!motion::reduced()));
    scene.set_state(button, NodeState { hovered: true, pressed: true, ..NodeState::default() });
    scene.reveal(now);
    assert_eq!(told(&book, "go 1 Press").len() + told(&book, "put 1 Press").len(), 1);
    scene.reveal(now);
    assert_eq!(told(&book, "go 1 Press").len() + told(&book, "put 1 Press").len(), 1);
    scene.set_states(button, States { ms: 0, ..States::default() });
    scene.arrange(1.0);
    scene.set_state(button, NodeState::default());
    scene.reveal(now);
    assert_eq!(told(&book, "put 1 Hover").last().map(String::as_str), Some("put 1 Hover 0"));
    assert_eq!(told(&book, "light").len(), 2);
}
