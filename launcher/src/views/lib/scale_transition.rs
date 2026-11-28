// ------------ Scale Transition ------------
// What the window shows while the Interface size changes: the frozen frame scaled with the window (drawn ahead at a
// growing zoom), then the new zoom; a maximised window swaps under a veil that lifts once everything is drawn.

use std::time::{Duration, Instant};

use peebify_ui::event::{Event, Hit, Input, LayerId};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{BoxLook, Content, Dim, Edges, Fill, Position, Style};
use peebify_ui::motion::Timed;
use peebify_ui::scene::{NodeId, Property};
use peebify_ui::window::WindowId;
use peebify_ui::{window, Curve};

use super::motion::{EASE_OUT, EASE_SCALE};
use crate::views::app::Cx;
use crate::views::theme::VEIL;

const SAFETY: Duration = Duration::from_millis(1500);
const FOCUS_BLUR: f32 = 0.6;
const FOCUS: Timed = Timed { curve: EASE_OUT, ms: 180 };
const DARKEN: Timed = Timed { curve: Curve { x1: 0.42, y1: 0.0, x2: 1.0, y2: 1.0 }, ms: 100 };
const LIGHTEN: Timed = Timed { curve: EASE_OUT, ms: 180 };
const VEIL_Z: i32 = i32::MAX;
const POLL: Duration = Duration::from_millis(16);
const START_POLLS: u32 = 6;
const LIGHTEN_POLLS: u32 = 15;
const BRACED: Duration = Duration::from_millis(600);

// ------------ Phases ------------
// The backend's steps: freeze the layout, scale the frozen frame over the window's own resize, swap zoom.
// Then the veil goes dark and light again for a maximised window.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Pin,
    Start { ratio: f32, zoom: f32, ms: u32 },
    Zoom { zoom: f32, focus: bool },
    Darken,
    Lighten,
}

// Gives the frame's style, fixed at the frozen size from the top-left, or filling the window when free.
pub fn frame_style(pinned: Option<(f32, f32)>) -> Style {
    match pinned {
        Some((w, h)) => Style {
            position: Position::Absolute,
            inset: Edges { top: Dim::Px(0.0), left: Dim::Px(0.0), ..Edges::all(Dim::Auto) },
            size: (Dim::Px(w), Dim::Px(h)),
            ..Style::default()
        },
        None => Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() },
    }
}

// Returns the scaling animation timing for the given duration.
fn scaling(ms: u32) -> Timed {
    Timed { curve: EASE_SCALE, ms }
}

// ------------ Drawn At The Larger Size ------------
// A growing zoom is laid out and drawn at the new zoom at once, under a scale that runs back to one.
// So nothing is left to swap or blur. A shrinking zoom keeps the old, larger drawing until the swap.

// Gives the zoom ratio when the zoom grows enough to be drawn ahead, or nothing when it shrinks.
pub fn early(from: f32, to: f32) -> Option<f32> {
    let ratio = to / from;
    (ratio.is_finite() && ratio > 1.001).then_some(ratio)
}

// Returns the start and end scale of the scaling for a zoom drawn ahead or one that keeps the old drawing.
pub fn legs(early: Option<f32>, ratio: f32) -> (f32, f32) {
    match early {
        Some(early) => (1.0 / early, 1.0),
        None => (1.0, ratio),
    }
}

// Returns how much of the scaling time is left after the polls spent waiting for surfaces.
fn left(ms: u32, polls: u32) -> u32 {
    ms.saturating_sub(polls * POLL.as_millis() as u32)
}

// Tells whether the swap should blur in, only for a frozen frame whose zoom was not drawn ahead.
fn focus_in(focus: bool, pinned: bool, early: Option<f32>) -> bool {
    focus && pinned && early.is_none()
}

// ------------ Pop-outs Held Back ------------
// While the size is saved, frozen or veiled, pop-outs close and none opens, as they would outgrow the frozen frame.
// A save the backend never acts on lets go after a short while.

#[derive(Default)]
struct Rescaling {
    window: Option<WindowId>,
    until: Option<Instant>,
}

// Tells whether pop-outs are held back for the asked window and the hold has not yet run out.
fn holding<W: PartialEq>(held: Option<W>, until: Option<Instant>, asked: W, now: Instant) -> bool {
    held == Some(asked) && until.is_none_or(|until| now < until)
}

// Tells whether this window is rescaling now, so pop-outs must stay closed.
pub fn rescaling(cx: &mut Cx) -> bool {
    let (window, now) = (cx.window, cx.now);
    let held = cx.ui.slot::<Rescaling>();
    holding(held.window, held.until, window, now)
}

// Holds pop-outs back for a short while after an Interface size is saved.
pub fn brace(cx: &mut Cx) {
    let until = cx.now + BRACED;
    hold_back(cx, Some(until));
}

// Holds pop-outs back in this window until the given time, or until let go, and closes open ones.
fn hold_back(cx: &mut Cx, until: Option<Instant>) {
    *cx.ui.slot::<Rescaling>() = Rescaling { window: Some(cx.window), until };
    if let Some(scene) = cx.scene() {
        layer::viewport_moved(scene, None);
    }
}

// Lets pop-outs open again in this window, leaving a hold on another window alone.
fn let_go(cx: &mut Cx) {
    let window = cx.window;
    let held = cx.ui.slot::<Rescaling>();
    if held.window == Some(window) {
        *held = Rescaling::default();
    }
}

// ------------ The Transition ------------
// Holds the frozen frame and the layers frozen with it, the safety timer for a swap that never comes,
// the wait for every surface to be drawn at the window's scale, and the veil with its closing timer.

#[derive(Clone, Copy, Debug, PartialEq)]
enum Waiting {
    Start { ratio: f32, ms: u32 },
    Lighten,
}

impl Waiting {
    // Returns how many polls the step may wait for its surfaces before it goes anyway.
    fn polls(self) -> u32 {
        match self {
            Waiting::Start { .. } => START_POLLS,
            Waiting::Lighten => LIGHTEN_POLLS,
        }
    }
}

#[derive(Default)]
pub struct ScaleTransition {
    pinned: bool,
    held: Vec<NodeId>,
    early: Option<f32>,
    safety: Option<u32>,
    waiting: Option<(Waiting, u32, u32)>,
    veil: Option<(LayerId, NodeId)>,
    lifting: Option<u32>,
}

impl ScaleTransition {
    // Creates the transition with the layers that freeze along with the frame.
    pub fn holding(held: Vec<NodeId>) -> ScaleTransition {
        ScaleTransition { held, ..ScaleTransition::default() }
    }

    // Acts on one backend step of the size change: freeze, scale, swap zoom, darken or lighten.
    pub fn phase(&mut self, cx: &mut Cx, frame: NodeId, phase: Phase) {
        match phase {
            Phase::Pin => self.pin(cx, frame),
            Phase::Start { ratio, zoom, ms } => {
                self.pin(cx, frame);
                self.draw_ahead(cx, zoom);
                self.safety = Some(cx.timer(Duration::from_millis(u64::from(ms)) + SAFETY));
                self.when_drawn(cx, Waiting::Start { ratio, ms });
            }
            Phase::Zoom { zoom, focus } => {
                self.waiting = None;
                window::set_zoom(cx.ui, cx.window, zoom);
                let blurred = focus_in(focus, self.pinned, self.early);
                self.unpin(cx, frame);
                if let (true, Some(scene)) = (blurred, cx.scene()) {
                    scene.set(frame, Property::Blur, FOCUS_BLUR);
                    scene.animate(frame, &[(Property::Blur, 0.0)], FOCUS);
                }
            }
            Phase::Darken => self.darken(cx),
            Phase::Lighten => self.when_drawn(cx, Waiting::Lighten),
        }
    }

    // Handles the transition's timers and tells whether the event was one of them.
    pub fn event(&mut self, cx: &mut Cx, frame: NodeId, event: &Event) -> bool {
        let Event::Timer(id) = event else {
            return false;
        };
        if self.safety == Some(*id) {
            log::warn!("[scale] the zoom change was not seen; released the layout by timer");
            self.waiting = None;
            self.unpin(cx, frame);
            return true;
        }
        if let Some((what, _, polls)) = self.waiting.filter(|(_, timer, _)| timer == id) {
            let polls = polls + 1;
            if polls >= what.polls() || window::sharp(cx.ui, cx.window) {
                self.waiting = None;
                self.go(cx, what, polls);
            } else {
                self.waiting = Some((what, cx.timer(POLL), polls));
            }
            return true;
        }
        if self.lifting == Some(*id) {
            self.lifting = None;
            if let (Some((layer, _)), Some(scene)) = (self.veil.take(), cx.scene()) {
                layer::close_layer(scene, layer);
            }
            let_go(cx);
            return true;
        }
        false
    }

    // Runs the step at once when every surface is drawn at the window's scale, otherwise polls for it.
    fn when_drawn(&mut self, cx: &mut Cx, what: Waiting) {
        if window::sharp(cx.ui, cx.window) {
            self.waiting = None;
            self.go(cx, what, 0);
        } else {
            self.waiting = Some((what, cx.timer(POLL), 0));
        }
    }

    // Starts the frame's scaling or the veil's fade out, once the surfaces are drawn.
    fn go(&mut self, cx: &mut Cx, what: Waiting, polls: u32) {
        match what {
            Waiting::Start { ratio, ms } => {
                let early = self.early;
                let Some(scene) = cx.scene() else {
                    return;
                };
                let root = scene.root();
                let (from, to) = legs(early, ratio);
                scene.set_origin(root, (0.0, 0.0));
                scene.set(root, Property::Scale, from);
                scene.animate(root, &[(Property::Scale, to)], scaling(left(ms, polls)));
            }
            Waiting::Lighten => {
                let Some((_, veil)) = self.veil else {
                    return;
                };
                if let Some(scene) = cx.scene() {
                    scene.animate(veil, &[(Property::Opacity, 0.0)], LIGHTEN);
                }
                self.lifting = Some(cx.timer(Duration::from_millis(u64::from(LIGHTEN.ms))));
            }
        }
    }

    // Freezes the frame and its held layers at the window's current size and holds pop-outs back.
    fn pin(&mut self, cx: &mut Cx, frame: NodeId) {
        if self.pinned {
            return;
        }
        hold_back(cx, None);
        let client = window::client(cx.ui, cx.window);
        if let Some(scene) = cx.scene() {
            for node in std::iter::once(frame).chain(self.held.iter().copied()) {
                scene.set_style(node, frame_style(Some((client.w, client.h))));
            }
            self.pinned = true;
        }
    }

    // Switches to a growing zoom early under a scale that keeps the frame looking as it was.
    fn draw_ahead(&mut self, cx: &mut Cx, zoom: f32) {
        if self.early.is_some() || !self.pinned {
            return;
        }
        let Some(ratio) = early(window::zoom(cx.ui, cx.window), zoom) else {
            return;
        };
        window::set_zoom(cx.ui, cx.window, zoom);
        if let Some(scene) = cx.scene() {
            let root = scene.root();
            scene.set_origin(root, (0.0, 0.0));
            scene.set(root, Property::Scale, 1.0 / ratio);
        }
        self.early = Some(ratio);
    }

    // Lets the frame fill the window again at scale one and releases pop-outs unless the veil is up.
    fn unpin(&mut self, cx: &mut Cx, frame: NodeId) {
        (self.safety, self.early) = (None, None);
        if let Some(scene) = cx.scene() {
            let root = scene.root();
            scene.set(root, Property::Scale, 1.0);
            for node in std::iter::once(frame).chain(self.held.iter().copied()) {
                scene.set_style(node, frame_style(None));
            }
        }
        self.pinned = false;
        if self.veil.is_none() {
            let_go(cx);
        }
    }

    // Opens the veil layer if needed and fades it to dark, holding pop-outs back.
    fn darken(&mut self, cx: &mut Cx) {
        (self.lifting, self.waiting) = (None, None);
        hold_back(cx, None);
        let Some(scene) = cx.scene() else {
            return;
        };
        let veil = match self.veil {
            Some((_, veil)) => veil,
            None => {
                let (layer, group) = layer::open_layer(scene, VEIL_Z, Dismiss::default());
                scene.set_style(group, frame_style(None));
                scene.set_input(group, Input { hit: Hit::None, ..Input::default() });
                let veil = scene.add(group, Content::Box(BoxLook { fill: Fill::Solid(VEIL), ..BoxLook::default() }));
                scene.set_style(veil, frame_style(None));
                scene.set(veil, Property::Opacity, 0.0);
                self.veil = Some((layer, veil));
                veil
            }
        };
        scene.animate(veil, &[(Property::Opacity, 1.0)], DARKEN);
    }
}

// ------------ Tests ------------
// The frame freezes from the top-left and lets go, a growing zoom is drawn ahead with no focus-in blur,
// and a shrinking one scales the old drawing down on the expected timings.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pinned_frame_keeps_its_old_size_and_a_free_one_fills_the_window() {
        let pinned = frame_style(Some((1280.0, 720.0)));
        assert_eq!(
            (pinned.size, pinned.inset.top, pinned.inset.right),
            ((Dim::Px(1280.0), Dim::Px(720.0)), Dim::Px(0.0), Dim::Auto)
        );
        let free = frame_style(None);
        assert_eq!((free.size, free.inset), ((Dim::Auto, Dim::Auto), Edges::all(Dim::Px(0.0))));
        assert_eq!(free.position, Position::Absolute);
    }

    #[test]
    fn a_growing_zoom_is_drawn_ahead_and_a_shrinking_one_keeps_the_old_drawing() {
        assert_eq!(early(1.0, 1.25), Some(1.25));
        assert_eq!(early(1.25, 1.0), None);
        assert_eq!(early(1.0, 1.0), None);
        assert_eq!(early(0.0, 1.0), None);
        assert_eq!(legs(early(1.0, 1.25), 1.25), (0.8, 1.0));
        assert_eq!(legs(early(1.0, 2.0), 2.0), (0.5, 1.0));
        assert_eq!(legs(early(1.25, 1.0), 0.8), (1.0, 0.8));
        assert!(!focus_in(true, true, early(1.0, 1.25)));
        assert!(focus_in(true, true, early(1.25, 1.0)));
        assert!(!focus_in(false, true, None) && !focus_in(true, false, None));
    }

    #[test]
    fn a_start_held_for_its_surfaces_still_ends_on_time() {
        assert_eq!(left(240, 0), 240);
        assert_eq!(left(240, 3), 192);
        assert_eq!(left(240, START_POLLS), 144);
        assert_eq!(left(240, 20), 0);
        assert_eq!(Waiting::Lighten.polls() * POLL.as_millis() as u32, 240);
    }

    #[test]
    fn pop_outs_are_held_back_only_in_the_window_rescaling_and_a_pick_lets_go_on_its_own() {
        let now = Instant::now();
        assert!(holding(Some(1), None, 1, now));
        assert!(!holding(Some(1), None, 2, now));
        assert!(!holding(None::<u32>, None, 1, now));
        assert!(holding(Some(1), Some(now + BRACED), 1, now));
        assert!(!holding(Some(1), Some(now + BRACED), 1, now + BRACED));
        assert!(BRACED > Duration::from_millis(100) && BRACED < SAFETY);
    }

    #[test]
    fn the_timings_follow_scale_transition_ts() {
        assert_eq!((scaling(240).ms, scaling(240).curve), (240, EASE_SCALE));
        assert_eq!((FOCUS.ms, FOCUS_BLUR, DARKEN.ms, LIGHTEN.ms), (180, 0.6, 100, 180));
        assert_eq!(SAFETY, Duration::from_millis(1500));
    }
}
