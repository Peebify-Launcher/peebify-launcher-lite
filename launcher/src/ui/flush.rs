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
    image::kick(ui);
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
// The paint pass through a canvas that only writes down what it is asked and a pen that draws nothing: no
// compositor and no device. The real canvas and the real pen are tried in compose's and the stage's tests.

#[cfg(test)]
pub(crate) mod tests;
