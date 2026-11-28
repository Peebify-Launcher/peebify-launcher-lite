// ------------ Scene Tests ------------
// The arena's rules through the flush's recording canvas: ids, order, marks, requests, repeats, matrix and events.
// Only a change asks for a flush. What the flush hands the canvas is tried in the flush's tests.

use super::*;
use crate::event::Role;
use crate::flush::tests::{scene, words};
use crate::look::{Corners, Position};
use crate::spring::Spring;
use crate::Curve;

const EASE: Timed = Timed { curve: Curve { x1: 0.25, y1: 0.1, x2: 0.25, y2: 1.0 }, ms: 160 };
const THUMB: Motion = Motion::Spring(Spring { stiffness: 500.0, damping: 35.0 });

fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect { x, y, w, h }
}

fn waiting(scene: &Scene, id: NodeId) -> Vec<(Vec<(Property, f32)>, Duration, Option<u32>)> {
    scene.node(id).unwrap().asked.iter().map(|asked| (asked.to.clone(), asked.delay, asked.repeat)).collect()
}

#[test]
fn a_stale_node_id_is_refused_after_its_slot_is_reused() {
    let (mut scene, _) = scene();
    let now = Instant::now();
    let first = scene.add(scene.root(), Content::Group);
    let inner = scene.add(first, words("inner"));
    scene.remove(first);
    assert!(scene.node(first).is_none() && scene.node(inner).is_none());
    let second = scene.add(scene.root(), Content::Group);
    let third = scene.add(second, words("third"));
    assert_eq!((second.index, third.index), (inner.index, first.index));
    assert_ne!(second, inner);
    assert_eq!(scene.slots.len(), 3);
    scene.set(inner, Property::Opacity, 0.25);
    scene.set_rect(inner, at(5.0, 5.0, 5.0, 5.0));
    scene.set_content(first, words("stale"));
    scene.hide_until_drawn(inner, true);
    scene.animate(inner, &[(Property::Opacity, 0.0)], EASE);
    scene.set_style(inner, Style { position: Position::Relative, ..Style::default() });
    scene.reorder(inner, 0);
    scene.remove(inner);
    scene.remove(first);
    let kept = scene.node(second).unwrap();
    assert_eq!((kept.opacity.rest, kept.rect, kept.hide), (1.0, Rect::default(), false));
    assert!(kept.asked.is_empty() && scene.node(third).unwrap().content == words("third"));
    assert_eq!(scene.value(second, Property::Opacity, now), 1.0);
    assert_eq!(scene.value(inner, Property::Opacity, now), 0.0);
    assert_eq!((scene.style(inner), scene.input(inner), scene.clip(inner)), (&PLAIN, &NO_INPUT, &Clip::None));
    assert!(scene.children(inner).is_empty() && scene.parent(inner).is_none() && scene.laid(inner).is_none());
    let orphan = scene.add(first, Content::Group);
    assert_eq!(orphan, REFUSED);
    let empty = scene.add(second, Content::Group);
    assert!(!scene.drawn(first) && !scene.drawn(orphan) && scene.drawn(empty));
    assert_eq!(scene.add(orphan, Content::Group), REFUSED);
    assert_eq!(scene.slots.len(), 4);
    scene.remove(scene.root());
    assert!(scene.node(scene.root()).is_some() && scene.node(third).is_some());
}

#[test]
fn insert_and_reorder_place_a_child_among_its_siblings_and_mark_the_parent() {
    let (mut scene, _) = scene();
    let list = scene.add(scene.root(), Content::Group);
    let [a, b, c] = ["a", "b", "c"].map(|name| scene.add(list, words(name)));
    let first = scene.insert(list, 0, words("first"));
    let late = scene.insert(list, 99, words("late"));
    assert_eq!(scene.children(list), [first, a, b, c, late]);
    scene.clear_dirty(list, Dirty::ALL);
    scene.reorder(c, 1);
    assert_eq!(scene.children(list), [first, c, a, b, late]);
    assert!(scene.dirty(list).contains(Dirty::LAYOUT | Dirty::PAINT | Dirty::ACCESS));
    scene.reorder(first, 40);
    assert_eq!(scene.children(list), [c, a, b, late, first]);
    assert_eq!((scene.parent(b), scene.parent(list)), (Some(list), Some(scene.root())));
    assert_eq!(scene.parent(scene.root()), None);
    scene.clear_dirty(list, Dirty::ALL);
    scene.remove(a);
    assert_eq!(scene.children(list), [c, b, late, first]);
    assert_eq!(scene.dirty(list), Dirty::LAYOUT | Dirty::ACCESS);
    assert_eq!(scene.dirty(b), Dirty::ALL);
}

#[test]
fn every_setter_marks_what_it_changed() {
    let (mut scene, _) = scene();
    let node = scene.add(scene.root(), Content::Group);
    let hovered = NodeState { hovered: true, ..NodeState::default() };
    let cases: [(&dyn Fn(&mut Scene), Dirty); 11] = [
        (&|scene| scene.set_rect(node, at(1.0, 2.0, 3.0, 4.0)), Dirty::LAYOUT | Dirty::PAINT),
        (&|scene| scene.set_style(node, Style::default()), Dirty::LAYOUT),
        (&|scene| scene.set_input(node, Input { hit: Hit::Box, ..Input::default() }), Dirty::PAINT | Dirty::ACCESS),
        (&|scene| scene.set_states(node, States { press_scale: Some(0.97), ..States::default() }), Dirty::PAINT),
        (&|scene| scene.set_clip(node, Clip::Rounded(Corners::all(9.0))), Dirty::CLIP),
        (&|scene| scene.set_origin(node, (0.0, 0.5)), Dirty::PAINT),
        (&|scene| scene.set_access(node, Access::new(Role::Button, "Play")), Dirty::ACCESS),
        (&|scene| scene.set_state(node, hovered), Dirty::PAINT | Dirty::ACCESS),
        (&|scene| scene.watch_size(node, true), Dirty::LAYOUT),
        (&|scene| scene.set_laid(node, at(10.0, 20.0, 30.0, 40.0)), Dirty::PAINT),
        (&|scene| scene.set(node, Property::Scale, 0.97), Dirty::PAINT),
    ];
    for (set, marks) in cases {
        scene.clear_dirty(node, Dirty::ALL);
        set(&mut scene);
        assert_eq!(scene.dirty(node), marks);
    }
    assert_eq!(scene.laid(node), Some(at(10.0, 20.0, 30.0, 40.0)));
    assert_eq!((scene.origin(node), scene.watched(node), scene.input(node).hit), ((0.0, 0.5), true, Hit::Box));
    assert_eq!(scene.access(node).map(|access| access.name.as_str()), Some("Play"));
    assert_eq!(scene.states(node).and_then(|states| states.press_scale), Some(0.97));
    assert_eq!(scene.clip(node), &Clip::Rounded(Corners::all(9.0)));
    scene.set_input(node, Input { disabled: true, cursor: Cursor::NotAllowed, ..Input::default() });
    let state = scene.state(node);
    assert!(state.hovered && state.disabled && !state.pressed);
    scene.set_rect(node, at(0.0, 0.0, 5.0, 5.0));
    assert_eq!(scene.laid(node), None);
    assert_eq!(scene.value(node, Property::Scale, Instant::now()), 0.97);
    assert_eq!(scene.value(node, Property::ScaleX, Instant::now()), 1.0);
}

#[test]
fn a_later_request_takes_a_property_from_an_earlier_one_and_reduced_motion_lands_moves_at_once() {
    let (mut scene, _) = scene();
    let pill = scene.add(scene.root(), Content::Group);
    let stretch = Motion::Timed(Timed { ms: 147, ..EASE });
    scene.ask(pill, &[(Property::OffsetY, 40.0)], THUMB, Duration::ZERO, false);
    scene.ask(pill, &[(Property::ScaleY, 1.9)], stretch, Duration::ZERO, false);
    scene.ask(pill, &[(Property::ScaleY, 1.0)], stretch, Duration::from_millis(147), false);
    let delay = Duration::from_millis(147);
    let expected = vec![
        (vec![(Property::OffsetY, 40.0)], Duration::ZERO, None),
        (vec![(Property::ScaleY, 1.9)], Duration::ZERO, None),
        (vec![(Property::ScaleY, 1.0)], delay, None),
    ];
    assert_eq!(waiting(&scene, pill), expected);
    scene.ask(pill, &[(Property::ScaleY, 1.2), (Property::OffsetY, 8.0)], stretch, Duration::ZERO, false);
    let both = vec![(Property::ScaleY, 1.2), (Property::OffsetY, 8.0)];
    assert_eq!(waiting(&scene, pill), [(both, Duration::ZERO, None)]);
    scene.set(pill, Property::ScaleY, 1.0);
    assert_eq!(waiting(&scene, pill), [(vec![(Property::OffsetY, 8.0)], Duration::ZERO, None)]);
    let fade = Motion::Timed(EASE);
    let to = [(Property::Opacity, 0.0), (Property::OffsetY, 6.0), (Property::Glass, 0.0), (Property::Blur, 4.0)];
    scene.ask(pill, &to, fade, Duration::ZERO, true);
    let kept = vec![(Property::Opacity, 0.0), (Property::Glass, 0.0), (Property::Blur, 4.0)];
    assert_eq!(waiting(&scene, pill), [(kept, Duration::ZERO, None)]);
    assert_eq!(scene.value(pill, Property::OffsetY, Instant::now()), 6.0);
    scene.ask(pill, &[(Property::Opacity, 1.0), (Property::EdgeLeft, 30.0)], THUMB, delay, true);
    assert_eq!(scene.value(pill, Property::Opacity, Instant::now()), 1.0);
    assert_eq!(scene.value(pill, Property::EdgeLeft, Instant::now()), 30.0);
    scene.ask(pill, &[(Property::Rotation, 90.0)], Motion::Instant, delay, true);
    assert_eq!(waiting(&scene, pill).last(), Some(&(vec![(Property::Rotation, 90.0)], delay, None)));
    scene.stop(pill, Property::Rotation);
    assert_eq!(waiting(&scene, pill).len(), 1);
}

#[test]
fn a_repeat_asks_one_leg_at_a_time_and_parks_while_paused() {
    let (mut scene, _) = scene();
    let dot = scene.add(scene.root(), Content::Group);
    let (property, timed, alternate) = (Property::Opacity, EASE, true);
    let pulse = Repeat { property, from: 1.0, to: 0.3, timed, alternate, serial: 0, begun: false, parked: false };
    scene.start_repeat(dot, pulse, false);
    let serial = scene.legs;
    assert_eq!(waiting(&scene, dot), [(vec![(Property::Opacity, 0.3)], Duration::ZERO, Some(serial))]);
    found(&mut scene.slots, dot).unwrap().asked.clear();
    scene.next_leg(dot, serial + 7);
    assert!(waiting(&scene, dot).is_empty());
    scene.next_leg(dot, serial);
    assert_eq!(waiting(&scene, dot), [(vec![(Property::Opacity, 1.0)], Duration::ZERO, Some(serial))]);
    found(&mut scene.slots, dot).unwrap().asked.clear();
    scene.pause_repeats(true);
    scene.next_leg(dot, serial);
    assert!(waiting(&scene, dot).is_empty() && scene.node(dot).unwrap().repeats[0].parked);
    scene.pause_repeats(false);
    assert_eq!(waiting(&scene, dot), [(vec![(Property::Opacity, 0.3)], Duration::ZERO, Some(serial))]);
    let shimmer = Repeat { property: Property::OffsetX, from: -100.0, to: 100.0, alternate: false, ..pulse };
    scene.start_repeat(dot, shimmer, false);
    let sweep = scene.legs;
    found(&mut scene.slots, dot).unwrap().asked.clear();
    scene.set(dot, Property::OffsetX, 100.0);
    scene.next_leg(dot, sweep);
    assert_eq!(scene.node(dot).unwrap().rest(Property::OffsetX), -100.0);
    assert_eq!(waiting(&scene, dot), [(vec![(Property::OffsetX, 100.0)], Duration::ZERO, Some(sweep))]);
    scene.stop(dot, Property::OffsetX);
    assert!(waiting(&scene, dot).is_empty() && scene.node(dot).unwrap().repeats.len() == 1);
    scene.pause_repeats(true);
    scene.start_repeat(dot, Repeat { property: Property::ScaleY, from: 0.35, to: 1.0, ..pulse }, false);
    assert!(waiting(&scene, dot).is_empty());
    scene.pause_repeats(false);
    assert_eq!(waiting(&scene, dot), [(vec![(Property::ScaleY, 1.0)], Duration::ZERO, Some(scene.legs))]);
    found(&mut scene.slots, dot).unwrap().asked.clear();
    scene.start_repeat(dot, Repeat { property: Property::Rotation, from: 0.0, to: 360.0, ..pulse }, true);
    scene.start_repeat(dot, Repeat { timed: Timed { ms: 0, ..EASE }, ..pulse }, false);
    assert!(waiting(&scene, dot).is_empty());
    assert_eq!(scene.node(dot).unwrap().repeats.len(), 1);
    let calm = scene.add(scene.root(), Content::Group);
    scene.start_repeat(calm, pulse, true);
    let rested = scene.node(calm).unwrap();
    assert!(waiting(&scene, calm).is_empty() && rested.repeats.is_empty() && rested.rest(Property::Opacity) == 1.0);
}

#[test]
fn the_world_matrix_follows_parents_offsets_scale_and_rotation_about_the_origin() {
    let (mut scene, _) = scene();
    let frame = scene.add(scene.root(), Content::Group);
    let card = scene.add(frame, Content::Group);
    scene.set_rect(frame, at(5.0, 5.0, 300.0, 200.0));
    scene.set_rect(card, at(10.0, 20.0, 100.0, 40.0));
    let point = |matrix: Matrix3x2, x: f32, y: f32| {
        (matrix.M31 + x * matrix.M11 + y * matrix.M21, matrix.M32 + x * matrix.M12 + y * matrix.M22)
    };
    assert_eq!(point(scene.world(card), 0.0, 0.0), (15.0, 25.0));
    scene.set(card, Property::Scale, 2.0);
    scene.set(frame, Property::OffsetX, 3.0);
    assert_eq!(point(scene.world(card), 0.0, 0.0), (-32.0, 5.0));
    assert_eq!(point(scene.world(card), 50.0, 20.0), (68.0, 45.0));
    scene.set(card, Property::Scale, 1.0);
    scene.set(card, Property::Rotation, 90.0);
    scene.set_origin(card, (0.0, 0.0));
    let (x, y) = point(scene.world(card), 10.0, 0.0);
    assert!((x - 18.0).abs() < 1e-4 && (y - 35.0).abs() < 1e-4, "{x} {y}");
    scene.set_laid(card, at(0.0, 0.0, 100.0, 40.0));
    scene.set(card, Property::Rotation, 0.0);
    assert_eq!(point(scene.world(card), 1.0, 1.0), (9.0, 6.0));
    let gone = scene.add(scene.root(), Content::Group);
    scene.remove(gone);
    assert_eq!(scene.world(gone), Matrix3x2::identity());
}

#[test]
fn bounds_are_where_a_node_shows_in_the_window_from_its_laid_or_own_rectangle() {
    let (mut scene, _) = scene();
    let page = scene.add(scene.root(), Content::Group);
    let button = scene.add(page, Content::Group);
    scene.set_rect(page, at(40.0, 30.0, 400.0, 300.0));
    scene.set_laid(button, at(12.0, 8.0, 52.0, 28.0));
    assert_eq!(scene.laid(button), Some(at(12.0, 8.0, 52.0, 28.0)));
    assert_eq!(scene.bounds(button), Some(at(52.0, 38.0, 52.0, 28.0)));
    scene.set(page, Property::OffsetY, -20.0);
    assert_eq!(scene.bounds(button), Some(at(52.0, 18.0, 52.0, 28.0)));
    scene.set(button, Property::Scale, 0.5);
    assert_eq!(scene.bounds(button), Some(at(65.0, 25.0, 26.0, 14.0)));
    scene.set(button, Property::Scale, 1.0);
    scene.set_origin(button, (0.0, 0.0));
    scene.set(button, Property::Rotation, 90.0);
    let turned = scene.bounds(button).unwrap();
    let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
    assert!(near(turned.x, 24.0) && near(turned.y, 18.0) && near(turned.w, 28.0) && near(turned.h, 52.0));
    assert_eq!(scene.laid(page), None);
    assert_eq!(scene.bounds(page), Some(at(40.0, 10.0, 400.0, 300.0)));
    scene.remove(page);
    assert_eq!((scene.bounds(button), scene.laid(button)), (None, None));
}

#[test]
fn events_raised_inside_a_flush_wait_until_they_are_taken() {
    let (mut scene, _) = scene();
    let list = scene.add(scene.root(), Content::Group);
    scene.raise(Event::Rows { node: list, first: 0, last: 12 });
    scene.raise(Event::Sized { node: list, rect: at(0.0, 0.0, 40.0, 30.0) });
    let raised = scene.raised();
    assert_eq!(raised.len(), 2);
    assert_eq!(raised[0], Event::Rows { node: list, first: 0, last: 12 });
    assert!(scene.raised().is_empty());
}

#[test]
fn reading_a_scene_asks_for_no_flush_and_every_change_does() {
    let (mut scene, _) = scene();
    let node = scene.add(scene.root(), Content::Group);
    let text = scene.add(node, words("Play"));
    scene.settled();
    let _ = (scene.bounds(node), scene.value(node, Property::Opacity, Instant::now()), scene.drawn(text));
    let _ = (scene.state(node), scene.laid(node), scene.origin(node), scene.dirty(node), scene.children(node));
    assert!(!scene.touched());
    let before = scene.changes();
    let changes: [&dyn Fn(&mut Scene); 15] = [
        &|scene| scene.set_rect(node, at(1.0, 2.0, 3.0, 4.0)),
        &|scene| scene.set_content(text, words("Stop")),
        &|scene| scene.set_style(node, Style { position: Position::Relative, ..Style::default() }),
        &|scene| scene.set_input(node, Input { hit: Hit::Box, ..Input::default() }),
        &|scene| scene.set_clip(node, Clip::Rounded(Corners::all(4.0))),
        &|scene| scene.set_origin(node, (0.0, 0.0)),
        &|scene| scene.set(node, Property::Opacity, 0.5),
        &|scene| scene.animate(node, &[(Property::Opacity, 1.0)], EASE),
        &|scene| scene.hide_until_drawn(node, true),
        &|scene| scene.reorder(text, 0),
        &|scene| scene.pause_repeats(false),
        &|scene| scene.relayout(),
        &|scene| scene.raise(Event::Rows { node, first: 0, last: 1 }),
        &|scene| {
            scene.add(node, Content::Group);
        },
        &|scene| scene.remove(text),
    ];
    for change in changes {
        scene.settled();
        change(&mut scene);
        assert!(scene.touched());
    }
    assert!(scene.changes() > before);
    scene.settled();
    scene.set_content(node, words("refused"));
    scene.set_rect(text, at(0.0, 0.0, 1.0, 1.0));
    assert!(!scene.touched());
}
