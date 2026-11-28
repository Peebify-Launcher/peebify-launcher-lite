// ------------ Touch ------------
// One finger on a window from Windows' touch pointer messages: a tap clicks, a held tap opens the context menu.
// A slide pans and flings the viewport under it, and a finger on a field or a dragged node acts as the mouse.

use std::time::{Duration, Instant};

use windows::Win32::UI::WindowsAndMessaging::{
    POINTER_MESSAGE_FLAG_CANCELED, WM_POINTERDOWN, WM_POINTERUP, WM_POINTERUPDATE,
};

use super::{down, is_field, left, lost, moved, probe, up, Act, Button, Double, Pointer};
use crate::event::{Event, Mods};
use crate::scene::{NodeId, Scene};
use crate::scroll::{self, Axis};

const SLOP: f32 = 10.0;
const HOLD: Duration = Duration::from_millis(500);
const REACH: f32 = 12.0;
const SAMPLED: Duration = Duration::from_millis(100);
const SAMPLES: usize = 16;
const SHORTEST_SAMPLE: f32 = 8.0;
const SLOWEST: f32 = 0.25;
const REBASE: f32 = 1.0;

// ------------ Contacts ------------
// What a touch pointer message is: the finger's id, where it is in CSS px of the client area, and whether it came
// down, slid, lifted or was taken away (a cancelled message or a lost capture).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Touched {
    Down,
    Slide,
    Lift,
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Contact {
    pub(super) touched: Touched,
    pub(super) id: u32,
    pub(super) x: f32,
    pub(super) y: f32,
}

// Turns a touch pointer message into a contact, treating a cancelled message as a lost finger.
pub(super) fn read(message: u32, wparam: usize, (x, y): (f32, f32)) -> Contact {
    let cancelled = (wparam >> 16) as u32 & POINTER_MESSAGE_FLAG_CANCELED != 0;
    let touched = match message {
        _ if cancelled => Touched::Lost,
        WM_POINTERDOWN => Touched::Down,
        WM_POINTERUPDATE => Touched::Slide,
        WM_POINTERUP => Touched::Lift,
        _ => Touched::Lost,
    };
    Contact { touched, id: (wparam & 0xFFFF) as u32, x, y }
}

// ------------ The Finger ------------
// The one finger followed until it lifts, others left alone. It waits until it slides past the slop or lifts.
// A finger that lands on a gliding viewport only stops it, and a pan is rebased when an end stops the viewport.

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Waiting { caught: bool },
    Mouse,
    Pan { view: NodeId, axis: Axis, origin: f32 },
    Spent,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Finger {
    id: u32,
    start: (f32, f32),
    began: Instant,
    mode: Mode,
    trail: Vec<(Instant, f32, f32)>,
}

impl Finger {
    // Adds a point to the finger's trail, keeping only the most recent samples.
    fn mark(&mut self, now: Instant, (x, y): (f32, f32)) {
        self.trail.push((now, x, y));
        if self.trail.len() > SAMPLES {
            self.trail.remove(0);
        }
    }
}

// Routes a contact to the followed finger, ignoring any other finger while one is down.
pub(super) fn contact(
    pointer: &mut Pointer,
    scene: &mut Scene,
    contact: Contact,
    now: Instant,
    rules: Double,
    mods: Mods,
) -> Vec<Act> {
    let at = (contact.x, contact.y);
    let ours = pointer.finger.as_ref().is_some_and(|finger| finger.id == contact.id);
    match contact.touched {
        Touched::Down if pointer.finger.is_none() => touched(pointer, scene, contact.id, at, now, rules, mods),
        _ if !ours => Vec::new(),
        Touched::Down | Touched::Slide => slid(pointer, scene, at, now),
        Touched::Lift => lifted(pointer, scene, at, now, rules, mods),
        Touched::Lost => taken(pointer, scene),
    }
}

// Starts following a finger, pressing at once as the mouse when it lands on a field or a draggable node.
fn touched(
    pointer: &mut Pointer,
    scene: &mut Scene,
    id: u32,
    at: (f32, f32),
    now: Instant,
    rules: Double,
    mods: Mods,
) -> Vec<Act> {
    let found = probe(scene, at.0, at.1);
    let caught = found.under.is_some_and(|node| scroll::catch(scene, node));
    let mouse = found.target.is_some_and(|node| is_field(scene, node) || scene.input(node).drag);
    let mode = if mouse { Mode::Mouse } else { Mode::Waiting { caught } };
    pointer.finger = Some(Finger { id, start: at, began: now, mode, trail: vec![(now, at.0, at.1)] });
    pointer.changed |= caught;
    if mouse {
        return down(pointer, scene, (Button::Left, at.0, at.1), now, reach(rules), mods);
    }
    Vec::new()
}

// Moves the finger, turning it into a pan once it slides past the slop or moving the mouse in mouse mode.
fn slid(pointer: &mut Pointer, scene: &mut Scene, at: (f32, f32), now: Instant) -> Vec<Act> {
    let Some(mut finger) = pointer.finger.take() else {
        return Vec::new();
    };
    finger.mark(now, at);
    let (dx, dy) = (finger.start.0 - at.0, finger.start.1 - at.1);
    let mut acts = Vec::new();
    match finger.mode {
        Mode::Mouse => acts = moved(pointer, scene, at.0, at.1),
        Mode::Waiting { .. } if dx.hypot(dy) > SLOP => {
            finger.mode = pan(scene, finger.start, dy, dx);
            follow(pointer, scene, &mut finger, at);
        }
        Mode::Pan { .. } => follow(pointer, scene, &mut finger, at),
        _ => {}
    }
    pointer.finger = Some(finger);
    acts
}

// Ends the finger with a click, a right click when held, a fling, or nothing for a caught glide.
fn lifted(
    pointer: &mut Pointer,
    scene: &mut Scene,
    at: (f32, f32),
    now: Instant,
    rules: Double,
    mods: Mods,
) -> Vec<Act> {
    let Some(mut finger) = pointer.finger.take() else {
        return Vec::new();
    };
    finger.mark(now, at);
    match finger.mode {
        Mode::Mouse => {
            let mut acts = up(pointer, scene, Button::Left, at, mods);
            acts.extend(left(pointer, scene));
            acts
        }
        Mode::Waiting { caught: false } => {
            let held = now.saturating_duration_since(finger.began) >= HOLD;
            let button = if held { Button::Right } else { Button::Left };
            let (x, y) = finger.start;
            let mut acts = down(pointer, scene, (button, x, y), now, reach(rules), mods);
            acts.extend(up(pointer, scene, button, (x, y), mods));
            acts.extend(left(pointer, scene));
            acts
        }
        Mode::Pan { view, axis, .. } => {
            follow(pointer, scene, &mut finger, at);
            if let Some(speed) = speed(&finger.trail, axis, now) {
                scroll::fling(scene, view, speed);
                pointer.changed = true;
            }
            Vec::new()
        }
        Mode::Waiting { caught: true } | Mode::Spent => Vec::new(),
    }
}

// Drops the finger when Windows takes it away, cancelling a mouse press that was in progress.
fn taken(pointer: &mut Pointer, scene: &mut Scene) -> Vec<Act> {
    match pointer.finger.take().map(|finger| finger.mode) {
        Some(Mode::Mouse) => {
            let mut acts = lost(pointer, scene);
            acts.extend(left(pointer, scene));
            acts
        }
        _ => Vec::new(),
    }
}

// Widens the double-click reach so taps a few pixels apart still count as a double tap.
fn reach(rules: Double) -> Double {
    Double { time: rules.time, reach: (rules.reach.0.max(REACH), rules.reach.1.max(REACH)) }
}

// ------------ Panning ------------
// A pan goes the way the finger mostly went, or the other way when nothing under it scrolls like that.
// Each slide tells the views the viewport moved, as the wheel does, and the fling uses the last tenth of a second.

// Picks the viewport a slide pans and its axis, or marks the finger spent when nothing under it scrolls.
fn pan(scene: &Scene, start: (f32, f32), dy: f32, dx: f32) -> Mode {
    let Some(under) = probe(scene, start.0, start.1).under else {
        return Mode::Spent;
    };
    let (first, second) = if dy.abs() >= dx.abs() { ((dy, 0.0), (0.0, dx)) } else { ((0.0, dx), (dy, 0.0)) };
    let view = scroll::grab(scene, under, first.0, first.1).or_else(|| scroll::grab(scene, under, second.0, second.1));
    match view.and_then(|view| Some((view, scroll::axis(scene, view)?))) {
        Some((view, axis)) => Mode::Pan { view, axis, origin: scroll::offset(scene, view) },
        None => Mode::Spent,
    }
}

// Returns how far the finger moved from its start along the given axis.
fn along(axis: Axis, start: (f32, f32), at: (f32, f32)) -> f32 {
    match axis {
        Axis::Vertical => start.1 - at.1,
        Axis::Horizontal => start.0 - at.0,
    }
}

// Scrolls the panned viewport to where the finger holds it and raises a wheel event when it moved.
fn follow(pointer: &mut Pointer, scene: &mut Scene, finger: &mut Finger, at: (f32, f32)) {
    let Mode::Pan { view, axis, origin } = finger.mode else {
        return;
    };
    let moved = along(axis, finger.start, at);
    let (was, wanted) = (scroll::offset(scene, view), origin + moved);
    scroll::scroll_to(scene, view, wanted, false);
    let shown = scroll::offset(scene, view);
    if (shown - wanted).abs() > REBASE {
        finger.mode = Mode::Pan { view, axis, origin: shown - moved };
    }
    if shown != was {
        let step = shown - was;
        let (dy, dx) = if axis == Axis::Vertical { (step, 0.0) } else { (0.0, step) };
        scene.raise(Event::Wheel { node: view, dy, dx });
        pointer.changed = true;
    }
}

// Returns the fling speed over the last tenth of a second, or nothing when the finger had stopped.
fn speed(trail: &[(Instant, f32, f32)], axis: Axis, now: Instant) -> Option<f32> {
    let mut recent = trail.iter().filter(|(at, ..)| now.saturating_duration_since(*at) <= SAMPLED);
    let first = recent.next()?;
    let last = recent.next_back()?;
    let ms = last.0.saturating_duration_since(first.0).as_secs_f32() * 1000.0;
    if ms < SHORTEST_SAMPLE {
        return None;
    }
    let speed = along(axis, (first.1, first.2), (last.1, last.2)) / ms;
    (speed.abs() >= SLOWEST).then_some(speed)
}
