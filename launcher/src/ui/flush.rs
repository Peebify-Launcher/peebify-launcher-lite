// ------------ Flush ------------
// A turn's flush for each window's scene: layout, rows, uploads, the paint pass, answers, accessibility and events.
// Also each paced frame. A paint that leaves an animated picture on screen wakes the pacer for its frames.

use std::time::{Duration, Instant};

use windows::core::Result;

use crate::devices::Health;
use crate::event::{Event, States};
use crate::look::{BoxLook, Clip, Content};
use crate::motion::{self, Timed};
use crate::scene::{resting, Asked, Dirty, Node, NodeId, Property, Scene, Slot};
use crate::spring::{Driven, Leg, Motion};
use crate::surface::{self, WindowEvent};
use crate::text::{Drawn, TextLook};
use crate::thread::Ui;
use crate::window::{self, WindowId};
use crate::{access, field, frame, image, input, layout, scroll, stage, Curve, Px, Rect};

const LIGHTS: Curve = Curve { x1: 0.4, y1: 0.0, x2: 0.2, y2: 1.0 };

// ------------ The Order ------------
// Each window's scale is taken first so layout measures at it, and each step borrows its scene from the stage.
// A hidden window keeps its holes, pointer and screen-reader tree until shown. Raised events go in one job.

// Runs each window's flush: layout and uploads, the paint pass, then answers, accessibility and events.
pub(crate) fn steps(ui: &mut Ui, windows: &[(WindowId, (f32, f32), f32, bool)], paint: impl FnOnce(&mut Ui)) {
    for &(window, size, scale, shown) in windows {
        let laid = stage::lend(ui, window, |ui, scene, text| {
            scene.rescaled(scale);
            let laid = layout::run(scene, size, text);
            scroll::realise(scene);
            image::upload(ui, scene);
            laid
        });
        if laid == Some(true) && shown {
            input::rehover(ui, window);
        }
    }
    paint(ui);
    image::film::kick(ui);
    image::wait_for_quiet(ui);
    let mut raised: Vec<(WindowId, Event)> = Vec::new();
    for &(window, _, _, shown) in windows {
        let left = stage::lend(ui, window, |ui, scene, _| {
            let holes = shown.then(|| frame::holes(scene, window)).flatten();
            let boxes = field::char_boxes(scene);
            if shown {
                access::sync(ui, window, scene);
            }
            (holes, boxes, scene.raised())
        });
        if let Some((holes, boxes, events)) = left {
            if let Some(holes) = holes {
                window::set_holes(ui, window, holes);
            }
            window::set_char_boxes(ui, window, boxes);
            raised.extend(events.into_iter().map(|event| (window, event)));
        }
    }
    if !raised.is_empty() {
        ui.poster().post(move |ui| {
            for (window, event) in raised {
                surface::deliver(ui, window, WindowEvent::Input(event));
            }
            ui.mark();
        });
    }
}

// Ticks each window's scrolling and gives its views a frame event.
pub(crate) fn frame(ui: &mut Ui, now: Instant, windows: &[WindowId]) {
    for window in windows {
        scrolled(ui, now, *window);
        surface::deliver(ui, *window, WindowEvent::Frame(now));
    }
}

// Ticks a window's smooth scroll, marking the turn and rehovering when it moved.
pub(crate) fn scrolled(ui: &mut Ui, now: Instant, window: WindowId) {
    if stage::lend(ui, window, |_, scene, _| scroll::tick(scene, now)) == Some(true) {
        ui.mark();
        input::rehover(ui, window);
    }
}

// ------------ Pixels ------------
// CSS px to physical px, always rounded from absolute positions so edges never drift apart.

// Turns a CSS px rect into physical px, rounding from absolute edges so neighbours never drift.
fn physical(rect: Rect, scale: f32) -> Px {
    let (left, top) = ((rect.x * scale).round() as i32, (rect.y * scale).round() as i32);
    Px {
        x: left,
        y: top,
        w: ((rect.x + rect.w) * scale).round() as i32 - left,
        h: ((rect.y + rect.h) * scale).round() as i32 - top,
    }
}

// ------------ The Canvas ------------
// The seam between a scene and the compositor, so the arena's rules are tested with no compositor.
// Places and sizes are physical px from the parent's corner, and a channel is a property or a state look weight.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Channel {
    Value(Property),
    Hover,
    Press,
}

pub(crate) trait Canvas {
    // Makes a node's visual under its parent, above the given sibling.
    fn make(&mut self, node: NodeId, content: &Content, parent: Option<NodeId>, above: Option<NodeId>) -> Result<()>;
    // Moves a node's visual to sit above the given sibling.
    fn restack(&mut self, node: NodeId, above: Option<NodeId>) -> Result<()>;
    // Drops a node's visual.
    fn discard(&mut self, node: NodeId) -> Result<()>;
    // Redraws whatever depends on the scale after it changes.
    fn restyle(&mut self, scale: f32) -> Result<()>;
    // Places a node's visual in physical px from its parent's corner.
    fn place(&mut self, node: NodeId, x: i32, y: i32) -> Result<()>;
    // Sizes a node's visual and sets the origin it scales and turns about.
    fn shape(&mut self, node: NodeId, size: (i32, i32), origin: (f32, f32)) -> Result<()>;
    // Applies a node's content look at its size.
    fn dress(&mut self, node: NodeId, content: &Content, area: Px) -> Result<()>;
    // Gives a node its hover and press state looks.
    fn light(&mut self, node: NodeId, content: &Content, states: &States) -> Result<()>;
    // Sets a node's clip.
    fn clip(&mut self, node: NodeId, clip: &Clip) -> Result<()>;
    // Sets a channel to a value at once.
    fn put(&mut self, node: NodeId, channel: Channel, value: f32) -> Result<()>;
    // Moves a channel through the given legs, starting now.
    fn go(&mut self, node: NodeId, channel: Channel, legs: &[Leg], now: Instant) -> Result<()>;
    // Stops every animation on a node, leaving its values where they are.
    fn still(&mut self, node: NodeId) -> Result<()>;
    // Shows a drawn surface on a node, or empties the node when given none.
    fn ink(&mut self, node: NodeId, drawn: Option<&Drawn>) -> Result<()>;
    // Poses every moving value at this instant, doing nothing unless the canvas needs it.
    fn pose(&mut self, _now: Instant) -> Result<()> {
        Ok(())
    }
    // Returns the nodes showing an animated picture, none unless the canvas has them.
    fn reels(&mut self) -> Vec<NodeId> {
        Vec::new()
    }
    // Moves each seen reel to its current frame and tells whether any still moves, false by default.
    fn roll(&mut self, _now: Instant, _seen: &[NodeId], _calm: bool) -> bool {
        false
    }
}

// Logs a canvas failure, as an error the first time and quietly after, and tells whether it worked.
fn tried(complained: &mut bool, what: &str, result: Result<()>) -> bool {
    let Err(error) = result else {
        return true;
    };
    if *complained {
        log::debug!("A node's visuals could not be {what}: {error}");
    } else {
        *complained = true;
        log::error!("A node's visuals could not be {what}: {error}");
    }
    false
}

// Tells whether a content takes a dress step, which groups and text do not.
fn dressed(content: &Content) -> bool {
    !matches!(content, Content::Group | Content::Text(_))
}

// ------------ Moving Values ------------
// Requests begin on the canvas property by property, and the state looks' weights lerp as CSS transitions.
// A light turned back part-way fades from where it is in that share of its time.

pub(crate) enum Ink<'a> {
    Text(&'a TextLook, Option<u32>, (f32, f32)),
    Shadow(&'a BoxLook, (i32, i32)),
}

pub(crate) type Painted = std::result::Result<Option<Drawn>, Health>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Pass {
    pub drew: bool,
    pub lost: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Later {
    Tidy(NodeId, u32, Duration),
    Leg(NodeId, u32, Duration),
}

// Returns the value last handed to the canvas for a property, or its resting value.
fn handed(node: &Node, property: Property) -> f32 {
    node.handed.iter().find(|(kept, _)| *kept == property).map_or(resting(property), |(_, value)| *value)
}

// Records the value handed to the canvas for a property.
fn hand(node: &mut Node, property: Property, value: f32) {
    match node.handed.iter_mut().find(|(kept, _)| *kept == property) {
        Some(kept) => kept.1 = value,
        None => node.handed.push((property, value)),
    }
}

// Lists every driven value of a node, the fixed ones and the moved ones.
fn channels(node: &Node) -> impl Iterator<Item = &Driven> {
    [&node.opacity, &node.lift, &node.hover, &node.press].into_iter().chain(node.moved.iter().map(|(_, driven)| driven))
}

// Returns how long until the node's last leg ends, or nothing when none moves.
fn ends(node: &Node, now: Instant) -> Option<Duration> {
    channels(node).filter_map(|driven| driven.legs.last()).map(|leg| leg.tidy(now)).max()
}

// Puts a value at rest, or sets it moving through its live legs.
fn shift(canvas: &mut dyn Canvas, id: NodeId, channel: Channel, driven: &Driven, now: Instant) -> Result<()> {
    let live = driven.live(now);
    match live.is_empty() {
        true => canvas.put(id, channel, driven.rest),
        false => canvas.go(id, channel, &live, now),
    }
}

// Stops all of a node's motion, sets its resting opacity and starts a new run.
fn rest(canvas: &mut dyn Canvas, complained: &mut bool, id: NodeId, node: &mut Node) {
    for driven in [&mut node.opacity, &mut node.lift, &mut node.hover, &mut node.press] {
        driven.legs.clear();
    }
    for (_, driven) in &mut node.moved {
        driven.legs.clear();
    }
    node.run = node.run.wrapping_add(1);
    tried(complained, "stilled", canvas.still(id));
    let opacity = if node.veiled { 0.0 } else { node.opacity.rest };
    node.faded = Some(opacity);
    tried(complained, "faded", canvas.put(id, Channel::Value(Property::Opacity), opacity));
}

// Starts a request's moves on the canvas, bringing the node to rest if any could not begin.
fn begin(canvas: &mut dyn Canvas, complained: &mut bool, id: NodeId, node: &mut Node, asked: &Asked, now: Instant) {
    let mut sound = true;
    for &(property, to) in &asked.to {
        let driven = node.driven(property);
        driven.go_at(to, asked.motion, now + asked.delay);
        let moving = driven.legs.iter().any(|leg| !leg.done(now));
        let shifted = shift(canvas, id, Channel::Value(property), driven, now);
        sound &= tried(complained, "set in motion", shifted);
        match property {
            Property::Opacity => node.faded = (!moving).then_some(to),
            _ => hand(node, property, to),
        }
    }
    if !sound {
        rest(canvas, complained, id, node);
    }
}

// Moves the hover and press weights toward the node's state as transitions, telling whether any began.
fn light(canvas: &mut dyn Canvas, complained: &mut bool, id: NodeId, node: &mut Node, now: Instant) -> bool {
    let Some(ms) = node.states.as_ref().map(|states| states.ms) else {
        return false;
    };
    let wanted = [(Channel::Hover, node.state.hovered), (Channel::Press, node.state.pressed)];
    let mut lit = false;
    for (channel, on) in wanted {
        let driven = if channel == Channel::Hover { &mut node.hover } else { &mut node.press };
        let to = if on { 1.0 } else { 0.0 };
        if driven.rest == to {
            continue;
        }
        let timed = Motion::Transition(Timed { curve: LIGHTS, ms });
        let motion = if ms == 0 || motion::reduced() { Motion::Instant } else { timed };
        driven.go_at(to, motion, now);
        tried(complained, "lit", shift(canvas, id, channel, driven, now));
        lit = true;
    }
    lit
}

// ------------ The Paint Pass ------------
// Visuals are made, ordered, dropped, placed, sized, dressed and clipped, then drawn by the one redraw rule.
// Groups show once their surfaces are drawn, and a driver can pose moving values at the kit's clock.

impl Scene {
    // Tells whether any node in the scene draws into a surface.
    pub(crate) fn takes_ink(&self) -> bool {
        self.slots.iter().any(|slot| slot.node.as_ref().is_some_and(|node| node.content.takes_ink()))
    }

    // Hands over the surface keys of nodes that stopped drawing.
    pub(crate) fn forgotten(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.forgotten)
    }

    // Returns the surface keys of every node now showing a drawn surface.
    pub(crate) fn kept(&self) -> Vec<u64> {
        let inked = |(index, slot): (usize, &Slot)| slot.node.as_ref().filter(|node| node.inked).map(|_| index as u32);
        self.slots.iter().enumerate().filter_map(inked).map(|index| self.key(index)).collect()
    }

    // Tells whether every node is placed, sized, dressed and drawn for this scale and generation.
    pub(crate) fn drawn_at(&self, scale: f32) -> bool {
        let current = self.generation.map(|number| (number, scale));
        let fresh = |node: &Node| {
            let inked = match &node.content {
                Content::Text(_) => true,
                Content::Box(look) => look.shaded(),
                _ => false,
            };
            let drawn = !inked || (current.is_some() && node.drawn == current && !node.spoiled);
            drawn && node.shaped && node.dressed && node.spot.is_some()
        };
        self.scale == scale && self.slots.iter().filter_map(|slot| slot.node.as_ref()).all(fresh)
    }

    // Takes a new scale, marking every node to be placed and dressed again.
    pub(crate) fn rescaled(&mut self, scale: f32) {
        if scale != self.scale {
            self.scale = scale;
            self.rescale();
            tried(&mut self.complained, "restyled", self.canvas.restyle(scale));
        }
    }

    // Makes, orders, places, sizes, dresses and clips every node's visual, walking the tree in paint order.
    pub(crate) fn arrange(&mut self, scale: f32) {
        self.rescaled(scale);
        for id in std::mem::take(&mut self.discarded) {
            tried(&mut self.complained, "dropped", self.canvas.discard(id));
        }
        let mut walk = vec![(self.root(), None, None, (0.0f32, 0.0f32), (0i32, 0i32))];
        while let Some((id, parent, above, origin, from)) = walk.pop() {
            let Some(node) = crate::scene::found(&mut self.slots, id) else {
                continue;
            };
            let canvas = self.canvas.as_mut();
            let complained = &mut self.complained;
            if !node.made {
                (node.made, node.restack) = (true, false);
                tried(complained, "made", canvas.make(id, &node.content, parent, above));
            } else if node.restack {
                node.restack = false;
                tried(complained, "ordered", canvas.restack(id, above));
            }
            let own = node.laid.unwrap_or(node.rect);
            let rect = Rect { x: origin.0 + own.x, y: origin.1 + own.y, ..own };
            let px = physical(rect, scale);
            let spot = (px.x - from.0, px.y - from.1);
            if node.spot != Some(spot) {
                node.spot = Some(spot);
                tried(complained, "placed", canvas.place(id, spot.0, spot.1));
            }
            let size = (px.w.max(0), px.h.max(0));
            let resized = node.size != size;
            if resized || !node.shaped {
                node.shaped = true;
                tried(complained, "sized", canvas.shape(id, size, node.origin));
            }
            if resized && matches!(&node.content, Content::Box(look) if look.shaded()) {
                node.drawn = None;
            }
            if dressed(&node.content) && (resized || !node.dressed) {
                tried(complained, "styled", canvas.dress(id, &node.content, Px { w: size.0, h: size.1, ..px }));
            }
            if let (Some(states), false) = (&node.states, node.dressed) {
                tried(complained, "lit", canvas.light(id, &node.content, states));
            }
            node.dressed = true;
            if node.dirty.contains(Dirty::CLIP) || (resized && node.clip != Clip::None) {
                node.dirty = node.dirty.without(Dirty::CLIP);
                tried(complained, "clipped", canvas.clip(id, &node.clip));
            }
            node.size = size;
            let tops = &node.on_top;
            let under = node.children.iter().filter(|child| !tops.contains(child));
            let order = under.chain(tops.iter().filter(|top| node.children.contains(top)));
            let mut before = None;
            let mut children = Vec::with_capacity(node.children.len());
            for child in order {
                children.push((*child, Some(id), before, (rect.x, rect.y), (px.x, px.y)));
                before = Some(*child);
            }
            walk.extend(children.into_iter().rev());
        }
    }

    // Marks every node to be placed and dressed again and stops its motion on the canvas.
    fn rescale(&mut self) {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            let id = NodeId { index: index as u32, generation: slot.generation };
            let Some(node) = slot.node.as_mut() else {
                continue;
            };
            (node.spot, node.shaped, node.dressed) = (None, false, false);
            if channels(node).all(|driven| driven.legs.is_empty()) {
                continue;
            }
            if !node.opacity.legs.is_empty() {
                node.faded = None;
            }
            for driven in [&mut node.opacity, &mut node.lift, &mut node.hover, &mut node.press] {
                driven.legs.clear();
            }
            for (_, driven) in &mut node.moved {
                driven.legs.clear();
            }
            node.run = node.run.wrapping_add(1);
            tried(&mut self.complained, "stilled", self.canvas.still(id));
        }
    }

    // Draws each node surface not yet drawn for this generation and scale, stopping at a device loss.
    pub(crate) fn paint(
        &mut self,
        generation: Option<u32>,
        shown: bool,
        draw: &mut dyn FnMut(u64, Ink) -> Painted,
    ) -> Pass {
        let renewed = self.generation != generation;
        self.generation = generation;
        let (scale, serial) = (self.scale, self.serial);
        if renewed {
            tried(&mut self.complained, "restyled", self.canvas.restyle(scale));
        }
        let mut pass = Pass::default();
        for (index, slot) in self.slots.iter_mut().enumerate() {
            let id = NodeId { index: index as u32, generation: slot.generation };
            let Some(node) = slot.node.as_mut() else {
                continue;
            };
            let key = crate::devices::node_key(serial, index as u32);
            let ink = match &node.content {
                Content::Box(look) if look.shaded() => Some(Ink::Shadow(look, node.size)),
                Content::Text(look) => {
                    let frac = node.exact.map_or((0.0, 0.0), |exact| (exact.x * scale, exact.y * scale));
                    Some(Ink::Text(look, node.hover_link, frac))
                }
                _ => None,
            };
            if node.inked && (renewed || ink.is_none()) {
                node.inked = false;
                tried(&mut self.complained, "emptied", self.canvas.ink(id, None));
                if ink.is_none() {
                    self.forgotten.push(key);
                }
            }
            if renewed {
                node.drawn = None;
            }
            let (Some(number), Some(ink)) = (generation, ink) else {
                continue;
            };
            if !shown || pass.lost || node.drawn == Some((number, scale)) {
                continue;
            }
            match draw(key, ink) {
                Ok(drawn) => {
                    (node.inked, node.spoiled, pass.drew) = (drawn.is_some(), false, true);
                    tried(&mut self.complained, "drawn", self.canvas.ink(id, drawn.as_ref()));
                }
                Err(Health::Lost) => {
                    pass.lost = true;
                    continue;
                }
                Err(_) => node.spoiled = true,
            }
            node.drawn = Some((number, scale));
        }
        pass
    }

    // Shows groups whose surfaces are ready, begins waiting moves and lights, and settles finished values.
    pub(crate) fn reveal(&mut self, now: Instant) -> Vec<Later> {
        let open: Vec<bool> = (0..self.slots.len() as u32)
            .map(|index| self.at(index).is_none_or(|node| !node.hide) || self.ready(index))
            .collect();
        let mut later = Vec::new();
        for ((index, slot), open) in self.slots.iter_mut().enumerate().zip(open) {
            let Some(node) = slot.node.as_mut() else {
                continue;
            };
            let (id, canvas) = (NodeId { index: index as u32, generation: slot.generation }, self.canvas.as_mut());
            let complained = &mut self.complained;
            if !open {
                if !node.veiled || node.faded != Some(0.0) {
                    node.veiled = true;
                    node.opacity.legs.clear();
                    node.faded = Some(0.0);
                    tried(complained, "hidden", canvas.put(id, Channel::Value(Property::Opacity), 0.0));
                }
                continue;
            }
            node.veiled = false;
            let mut legs = Vec::new();
            let asked = std::mem::take(&mut node.asked);
            for asked in &asked {
                begin(canvas, complained, id, node, asked, now);
                if let (Some(serial), Motion::Timed(timed)) = (asked.repeat, asked.motion) {
                    legs.push(Later::Leg(id, serial, Duration::from_millis(u64::from(timed.ms))));
                }
            }
            let lit = light(canvas, complained, id, node, now);
            if !asked.is_empty() || lit {
                if let Some(after) = ends(node, now) {
                    node.run = node.run.wrapping_add(1);
                    later.push(Later::Tidy(id, node.run, after));
                }
            }
            later.extend(legs);
            if node.opacity.legs.is_empty() && node.faded != Some(node.opacity.rest) {
                node.faded = Some(node.opacity.rest);
                tried(complained, "faded", canvas.put(id, Channel::Value(Property::Opacity), node.opacity.rest));
            }
            let moved = node.moved.iter().map(|(property, driven)| (*property, driven));
            let still = std::iter::once((Property::OffsetY, &node.lift)).chain(moved);
            let settled: Vec<(Property, f32)> = still
                .filter(|(property, driven)| driven.legs.is_empty() && handed(node, *property) != driven.rest)
                .map(|(property, driven)| (property, driven.rest))
                .collect();
            for (property, value) in settled {
                hand(node, property, value);
                tried(complained, "settled", canvas.put(id, Channel::Value(property), value));
            }
        }
        later
    }

    // Brings a node to rest when its run is still the one the tidy was set for.
    pub(crate) fn tidy(&mut self, id: NodeId, run: u32) {
        let Some(node) = crate::scene::found(&mut self.slots, id) else {
            return;
        };
        if node.run == run {
            rest(self.canvas.as_mut(), &mut self.complained, id, node);
        }
    }

    // Puts every moving value where the kit's clock says it is now.
    pub(crate) fn pose(&mut self, now: Instant) {
        let (canvas, complained) = (self.canvas.as_mut(), &mut self.complained);
        for (index, slot) in self.slots.iter().enumerate() {
            let Some(node) = slot.node.as_ref().filter(|node| !node.veiled) else {
                continue;
            };
            let id = NodeId { index: index as u32, generation: slot.generation };
            let fixed = [
                (Channel::Value(Property::Opacity), &node.opacity),
                (Channel::Value(Property::OffsetY), &node.lift),
                (Channel::Hover, &node.hover),
                (Channel::Press, &node.press),
            ];
            let moved = node.moved.iter().map(|(property, driven)| (Channel::Value(*property), driven));
            let mut posed = false;
            for (channel, driven) in fixed.into_iter().chain(moved) {
                if !driven.legs.is_empty() {
                    posed = true;
                    tried(complained, "posed", canvas.put(id, channel, driven.at(now)));
                }
            }
            if posed {
                tried(complained, "posed", canvas.still(id));
            }
        }
        tried(complained, "posed", canvas.pose(now));
    }
}

// ------------ Tests ------------

#[cfg(test)]
pub(crate) mod tests {
    use std::borrow::Cow;
    use std::cell::RefCell;
    use std::rc::Rc;

    use windows::Win32::Foundation::E_FAIL;
    use windows::core::Error;

    use crate::look::{Border, Corners, Fill, Shadow, Sides};
    use crate::runs::Trim;
    use crate::scene::NodeState;
    use crate::spring::Spring;
    use crate::text::{Font, LineHeight};
    use crate::{Color, Curve};

    use super::*;

    // ------------ Flush Tests ------------
    // The paint pass through a canvas that only writes down what it is asked and a pen that draws nothing: no
    // compositor and no device. The real canvas and the real pen are tried in compose's and the stage's tests.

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
}
