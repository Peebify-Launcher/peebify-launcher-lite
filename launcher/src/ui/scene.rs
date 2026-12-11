// ------------ Scene ------------
// The node arena of one composition window: ids and slots, adding, inserting, ordering and removing nodes, what a
// node holds, its motion requests, repeats and values, and the reads the flush and the part files make of it.

use std::cell::Cell;
use std::ops::{BitOr, BitOrAssign};
use std::time::{Duration, Instant};

use windows_numerics::Matrix3x2;

use crate::Rect;
use crate::event::{Access, Cursor, Event, Focus, Hit, Input, States};
use crate::flush::Canvas;
use crate::look::{BoxLook, Clip, Content, Style, PLAIN};
use crate::motion::{self, Timed};
use crate::spring::{Driven, Motion};

const NO_INPUT: Input = Input {
    hit: Hit::Children,
    focus: Focus::None,
    cursor: Cursor::Default,
    disabled: false,
    drag: false,
    inert: false,
};
static NO_CLIP: Clip = Clip::None;
const CENTRE: (f32, f32) = (0.5, 0.5);

// ------------ Ids, Properties And Marks ------------
// A node's id names a slot and the slot's generation, so an id kept after its node is gone is refused. A node's
// marks say what changed since the flush's steps last looked: its layout, paint, clip or accessibility.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct NodeId {
    pub(crate) index: u32,
    pub(crate) generation: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Property {
    Opacity,
    OffsetX,
    OffsetY,
    Scale,
    ScaleX,
    ScaleY,
    Rotation,
    EdgeLeft,
    EdgeRight,
    ClipProgress,
    ClipRadius,
    Glass,
    Blur,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dirty(u8);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NodeState {
    pub hovered: bool,
    pub pressed: bool,
    pub focused: bool,
    pub keyboard: bool,
    pub disabled: bool,
}

impl Dirty {
    pub const LAYOUT: Dirty = Dirty(1);
    pub const PAINT: Dirty = Dirty(2);
    pub const CLIP: Dirty = Dirty(4);
    pub const ACCESS: Dirty = Dirty(8);
    pub const ALL: Dirty = Dirty(15);

    // Tells whether every mark in the other set is also in this one.
    pub fn contains(self, other: Dirty) -> bool {
        self.0 & other.0 == other.0
    }

    // Returns these marks with the other set's marks taken out.
    pub(crate) fn without(self, other: Dirty) -> Dirty {
        Dirty(self.0 & !other.0)
    }
}

impl BitOr for Dirty {
    type Output = Dirty;

    // Combines two sets of marks into one.
    fn bitor(self, other: Dirty) -> Dirty {
        Dirty(self.0 | other.0)
    }
}

impl BitOrAssign for Dirty {
    // Adds the other set's marks to this one.
    fn bitor_assign(&mut self, other: Dirty) {
        self.0 |= other.0;
    }
}

// Returns the value a property rests at, one for opacity, scales and glass and zero otherwise.
pub(crate) fn resting(property: Property) -> f32 {
    match property {
        Property::Opacity | Property::Scale | Property::ScaleX | Property::ScaleY | Property::Glass => 1.0,
        _ => 0.0,
    }
}

// ------------ Nodes ------------
// What one node keeps: never pixels or a device object, only what it is, where it sits, how it takes input, how it
// moves, and what was last handed to the canvas with the generation and scale its surface was drawn at.

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Asked {
    pub to: Vec<(Property, f32)>,
    pub motion: Motion,
    pub delay: Duration,
    pub repeat: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Repeat {
    pub property: Property,
    pub from: f32,
    pub to: f32,
    pub timed: Timed,
    pub alternate: bool,
    pub serial: u32,
    pub begun: bool,
    pub parked: bool,
}

#[derive(Default)]
pub(crate) struct Node {
    pub parent: Option<u32>,
    pub children: Vec<NodeId>,
    pub content: Content,
    pub rect: Rect,
    pub laid: Option<Rect>,
    pub exact: Option<Rect>,
    pub style: Style,
    pub input: Input,
    pub states: Option<States>,
    pub clip: Clip,
    pub origin: (f32, f32),
    pub access: Option<Access>,
    pub state: NodeState,
    pub watched: bool,
    pub dirty: Dirty,
    pub opacity: Driven,
    pub lift: Driven,
    pub moved: Vec<(Property, Driven)>,
    pub hover: Driven,
    pub press: Driven,
    pub handed: Vec<(Property, f32)>,
    pub asked: Vec<Asked>,
    pub repeats: Vec<Repeat>,
    pub run: u32,
    pub hide: bool,
    pub veiled: bool,
    pub made: bool,
    pub spot: Option<(i32, i32)>,
    pub size: (i32, i32),
    pub shaped: bool,
    pub restack: bool,
    pub on_top: Vec<NodeId>,
    pub dressed: bool,
    pub faded: Option<f32>,
    pub drawn: Option<(u32, f32)>,
    pub spoiled: bool,
    pub inked: bool,
    pub hover_link: Option<u32>,
}

pub(crate) struct Slot {
    pub generation: u32,
    pub node: Option<Node>,
}

impl Node {
    // Makes a node under a parent, fully opaque, centred origin and marked for every step.
    fn new(parent: Option<u32>, content: Content) -> Node {
        let opacity = Driven::new(1.0);
        Node { parent, content, opacity, origin: CENTRE, dirty: Dirty::ALL, ..Node::default() }
    }

    // Returns the driven value of a property, adding one at its resting value if it has none yet.
    pub(crate) fn driven(&mut self, property: Property) -> &mut Driven {
        match property {
            Property::Opacity => &mut self.opacity,
            Property::OffsetY => &mut self.lift,
            other => {
                let at = match self.moved.iter().position(|(kept, _)| *kept == other) {
                    Some(at) => at,
                    None => {
                        self.moved.push((other, Driven::new(resting(other))));
                        self.moved.len() - 1
                    }
                };
                &mut self.moved[at].1
            }
        }
    }

    // Returns the driven value of a property if the node has one, without adding it.
    fn reading(&self, property: Property) -> Option<&Driven> {
        match property {
            Property::Opacity => Some(&self.opacity),
            Property::OffsetY => Some(&self.lift),
            other => self.moved.iter().find(|(kept, _)| *kept == other).map(|(_, driven)| driven),
        }
    }

    // Returns where a property comes to rest, its resting value when it was never driven.
    fn rest(&self, property: Property) -> f32 {
        self.reading(property).map_or(resting(property), |driven| driven.rest)
    }

    // Returns where a property ends once its waiting moves land, its resting value when none waits.
    pub(crate) fn bound(&self, property: Property) -> f32 {
        let waiting = self.asked.iter().filter_map(|asked| {
            asked.to.iter().find(|(kept, _)| *kept == property).map(|(_, value)| (asked.delay, *value))
        });
        waiting.max_by_key(|(delay, _)| *delay).map_or_else(|| self.rest(property), |(_, value)| value)
    }

    // Sets a property at once, dropping any kept fade or spot, and marks the node for paint.
    fn put(&mut self, property: Property, value: f32) {
        *self.driven(property) = Driven::new(value);
        match property {
            Property::Opacity => self.faded = None,
            Property::OffsetY => self.spot = None,
            _ => {}
        }
        self.dirty |= Dirty::PAINT;
    }

    // Drops every waiting move of a property from the node's requests.
    fn forget(&mut self, property: Property) {
        for asked in &mut self.asked {
            asked.to.retain(|(waiting, _)| *waiting != property);
        }
        self.asked.retain(|asked| !asked.to.is_empty());
    }

    // Takes a move request, landing at once what reduced motion or no delay allows and queueing the rest.
    fn ask(&mut self, asked: Asked, reduced: bool) {
        let mut kept = Vec::with_capacity(asked.to.len());
        for (property, value) in asked.to {
            let calm = motion::calmed(property, asked.motion, reduced);
            let now = calm == Motion::Instant && (asked.delay.is_zero() || asked.motion != Motion::Instant);
            for waiting in &mut self.asked {
                if now || waiting.delay >= asked.delay {
                    waiting.to.retain(|(other, _)| *other != property);
                }
            }
            if now {
                self.put(property, value);
            } else {
                kept.push((property, value));
            }
        }
        self.asked.retain(|waiting| !waiting.to.is_empty());
        self.dirty |= Dirty::PAINT;
        if !kept.is_empty() {
            self.asked.push(Asked { to: kept, ..asked });
        }
    }

    // Asks for one leg of a repeat toward its end value.
    fn arm(&mut self, serial: u32) {
        let Some(repeat) = self.repeats.iter_mut().find(|repeat| repeat.serial == serial) else {
            return;
        };
        repeat.begun = true;
        let (to, motion) = (vec![(repeat.property, repeat.to)], Motion::Timed(repeat.timed));
        self.ask(Asked { to, motion, delay: Duration::ZERO, repeat: Some(serial) }, false);
    }

    // Starts a repeat's next leg, swapping ends when it alternates or jumping back to its start.
    fn turn(&mut self, serial: u32) {
        let Some(repeat) = self.repeats.iter_mut().find(|repeat| repeat.serial == serial) else {
            return;
        };
        if !repeat.begun {
            return self.arm(serial);
        }
        if repeat.alternate {
            std::mem::swap(&mut repeat.from, &mut repeat.to);
        } else {
            let (property, from) = (repeat.property, repeat.from);
            self.put(property, from);
        }
        self.arm(serial);
    }
}

// Finds a live node for an id, refusing an id whose slot has moved on to a newer generation.
pub(crate) fn found(slots: &mut [Slot], id: NodeId) -> Option<&mut Node> {
    slots.get_mut(id.index as usize).filter(|slot| slot.generation == id.generation)?.node.as_mut()
}

// ------------ The Arena ------------
// The nodes of one window in a vector of slots, the canvas the flush's steps hand them to, the events raised inside a
// flush that wait to be delivered, and whether anything was changed since the last flush, which asks for the next.

pub struct Scene {
    pub(crate) canvas: Box<dyn Canvas>,
    pub(crate) slots: Vec<Slot>,
    pub(crate) free: Vec<u32>,
    pub(crate) serial: u32,
    pub(crate) scale: f32,
    pub(crate) generation: Option<u32>,
    pub(crate) discarded: Vec<NodeId>,
    pub(crate) forgotten: Vec<u64>,
    pub(crate) complained: bool,
    raised: Vec<Event>,
    paused: bool,
    legs: u32,
    touched: Cell<bool>,
    changes: Cell<u64>,
}

const REFUSED: NodeId = NodeId { index: u32::MAX, generation: 0 };

impl Scene {
    // Makes a scene with only its root group, drawing through the given canvas.
    pub(crate) fn with(canvas: Box<dyn Canvas>, serial: u32) -> Scene {
        Scene {
            canvas,
            slots: vec![Slot { generation: 0, node: Some(Node::new(None, Content::Group)) }],
            free: Vec::new(),
            serial,
            scale: 1.0,
            generation: None,
            discarded: Vec::new(),
            forgotten: Vec::new(),
            complained: false,
            raised: Vec::new(),
            paused: false,
            legs: 0,
            touched: Cell::new(true),
            changes: Cell::new(0),
        }
    }

    // Returns the node in a slot, whatever its generation.
    pub(crate) fn at(&self, index: u32) -> Option<&Node> {
        self.slots.get(index as usize)?.node.as_ref()
    }

    // Returns the node an id names, or none when the id is stale.
    pub(crate) fn node(&self, id: NodeId) -> Option<&Node> {
        self.slots.get(id.index as usize).filter(|slot| slot.generation == id.generation)?.node.as_ref()
    }

    // Returns the device key of a slot in this scene.
    pub(crate) fn key(&self, index: u32) -> u64 {
        crate::devices::node_key(self.serial, index)
    }

    // Changes a live node, adds the given marks and records that the scene changed.
    fn mark(&mut self, id: NodeId, dirty: Dirty, change: impl FnOnce(&mut Node)) {
        if let Some(node) = found(&mut self.slots, id) {
            change(node);
            node.dirty |= dirty;
            self.touch();
        }
    }

    // Records a change so the scene asks for the next flush.
    pub(crate) fn touch(&self) {
        self.touched.set(true);
        self.changes.set(self.changes.get().wrapping_add(1));
    }

    // Returns how many changes the scene has seen, as a counter that wraps.
    pub(crate) fn changes(&self) -> u64 {
        self.changes.get()
    }

    // Tells whether the scene changed since the last flush settled it.
    pub(crate) fn touched(&self) -> bool {
        self.touched.get()
    }

    // Clears the changed flag once the flush has looked at the scene.
    pub(crate) fn settled(&self) {
        self.touched.set(false);
    }

    // Returns the id of the scene's root node.
    pub fn root(&self) -> NodeId {
        NodeId { index: 0, generation: 0 }
    }

    // Adds a node as the last child of a parent.
    pub fn add(&mut self, parent: NodeId, content: Content) -> NodeId {
        self.insert(parent, usize::MAX, content)
    }

    // Adds a node at a place among a parent's children, giving a refused id if the parent is gone.
    pub fn insert(&mut self, parent: NodeId, index: usize, content: Content) -> NodeId {
        if self.node(parent).is_none() {
            return REFUSED;
        }
        let at = self.free.pop().unwrap_or(self.slots.len() as u32);
        if at as usize == self.slots.len() {
            self.slots.push(Slot { generation: 0, node: None });
        }
        let Some(slot) = self.slots.get_mut(at as usize) else {
            return REFUSED;
        };
        slot.node = Some(Node::new(Some(parent.index), content));
        let id = NodeId { index: at, generation: slot.generation };
        self.mark(parent, Dirty::LAYOUT | Dirty::ACCESS, |parent| {
            let index = index.min(parent.children.len());
            parent.children.insert(index, id);
        });
        id
    }

    // Moves a node to a new place among its parent's children.
    pub fn reorder(&mut self, id: NodeId, index: usize) {
        let Some(parent) = self.parent(id) else {
            return;
        };
        self.mark(id, Dirty::PAINT, |node| node.restack = true);
        self.mark(parent, Dirty::LAYOUT | Dirty::PAINT | Dirty::ACCESS, |parent| {
            parent.children.retain(|child| *child != id);
            let index = index.min(parent.children.len());
            parent.children.insert(index, id);
        });
    }

    // Keeps a node drawn above its siblings or puts it back in order, doing nothing if unchanged.
    pub fn set_on_top(&mut self, id: NodeId, on: bool) {
        let Some(parent) = self.parent(id) else {
            return;
        };
        if self.node(parent).is_some_and(|parent| parent.on_top.contains(&id) == on) {
            return;
        }
        self.mark(id, Dirty::PAINT, |node| node.restack = true);
        self.mark(parent, Dirty::PAINT, |parent| {
            parent.on_top.retain(|child| *child != id);
            if on {
                parent.on_top.push(id);
            }
        });
    }

    // Records which link of a text is under the pointer, so the text is drawn again when it changes.
    pub(crate) fn hover_link(&mut self, id: NodeId, link: Option<u32>) {
        self.mark(id, Dirty::PAINT, |node| {
            if node.hover_link != link {
                (node.hover_link, node.drawn) = (link, None);
            }
        });
    }

    // Returns the children of a node that are kept on top.
    pub(crate) fn tops(&self, id: NodeId) -> &[NodeId] {
        self.node(id).map_or(&[], |node| &node.on_top)
    }

    // Removes a node and all below it, freeing their slots and noting visuals and pictures to drop.
    pub fn remove(&mut self, id: NodeId) {
        let Some(parent) = self.parent(id) else {
            return;
        };
        self.touch();
        self.mark(parent, Dirty::LAYOUT | Dirty::ACCESS, |parent| {
            parent.children.retain(|child| *child != id);
            parent.on_top.retain(|child| *child != id);
        });
        let mut doomed = vec![id.index];
        while let Some(index) = doomed.pop() {
            let key = self.key(index);
            let Some(slot) = self.slots.get_mut(index as usize) else {
                continue;
            };
            let Some(node) = slot.node.take() else {
                continue;
            };
            let gone = NodeId { index, generation: slot.generation };
            slot.generation = slot.generation.wrapping_add(1);
            self.free.push(index);
            if node.made {
                self.discarded.push(gone);
            }
            if node.content.takes_ink() {
                self.forgotten.push(key);
            }
            doomed.extend(node.children.iter().map(|child| child.index));
        }
    }

    // Queues an event to be delivered after the flush and asks for one.
    pub(crate) fn raise(&mut self, event: Event) {
        self.raised.push(event);
        self.touch();
    }

    // Takes every event raised since the last call.
    pub(crate) fn raised(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.raised)
    }

    #[cfg(test)]
    pub(crate) fn sound(&self) -> bool {
        !self.complained
    }
}

// ------------ Setting A Node ------------
// Each setter changes one part of a node and marks what the flush's steps must look at again. A rectangle set here
// places a node outside layout; layout's own result is the laid rectangle.

impl Scene {
    // Places a node at a rectangle outside layout, dropping its laid one.
    pub fn set_rect(&mut self, id: NodeId, rect: Rect) {
        self.mark(id, Dirty::LAYOUT | Dirty::PAINT, |node| (node.rect, node.laid) = (rect, None));
    }

    // Swaps a node's content of the same kind, keeping its drawn shadow when that did not change.
    pub fn set_content(&mut self, id: NodeId, content: Content) {
        let Some(node) = found(&mut self.slots, id) else {
            return;
        };
        if node.content == content || std::mem::discriminant(&node.content) != std::mem::discriminant(&content) {
            return;
        }
        let same_shadow = match (&node.content, &content) {
            (Content::Box(old), Content::Box(new)) => {
                let inset = new.shadows.iter().any(|shadow| shadow.inset);
                let rim = |look: &BoxLook| look.border.filter(|_| inset).map(|border| (border.width, border.sides));
                old.shadows == new.shadows && (!new.shaded() || (old.radius == new.radius && rim(old) == rim(new)))
            }
            _ => false,
        };
        if !same_shadow {
            node.drawn = None;
        }
        node.dressed = false;
        node.content = content;
        node.dirty |= Dirty::LAYOUT | Dirty::PAINT | Dirty::ACCESS;
        self.touch();
    }

    // Sets a node's layout style, also marking its children when it starts or stops being plain.
    pub fn set_style(&mut self, id: NodeId, style: Style) {
        let crossed = self.node(id).is_some_and(|node| (node.style == PLAIN) != (style == PLAIN));
        self.mark(id, Dirty::LAYOUT, |node| node.style = style);
        if crossed {
            for child in self.children(id).to_vec() {
                self.mark(child, Dirty::LAYOUT, |_| {});
            }
        }
    }

    // Sets how a node takes pointer and keyboard input.
    pub fn set_input(&mut self, id: NodeId, input: Input) {
        self.mark(id, Dirty::PAINT | Dirty::ACCESS, |node| node.input = input);
    }

    // Sets the looks a node takes when hovered, pressed or focused.
    pub fn set_states(&mut self, id: NodeId, states: States) {
        self.mark(id, Dirty::PAINT, |node| (node.states, node.dressed) = (Some(states), false));
    }

    // Sets how a node clips what it holds.
    pub fn set_clip(&mut self, id: NodeId, clip: Clip) {
        self.mark(id, Dirty::CLIP, |node| node.clip = clip);
    }

    // Sets the point a node scales and turns around, as shares of its size.
    pub fn set_origin(&mut self, id: NodeId, origin: (f32, f32)) {
        self.mark(id, Dirty::PAINT, |node| (node.origin, node.shaped) = (origin, false));
    }

    // Sets what a node tells screen readers.
    pub fn set_access(&mut self, id: NodeId, access: Access) {
        self.mark(id, Dirty::ACCESS, |node| node.access = Some(access));
    }

    // Sets whether a node is hovered, pressed, focused or disabled.
    pub(crate) fn set_state(&mut self, id: NodeId, state: NodeState) {
        self.mark(id, Dirty::PAINT | Dirty::ACCESS, |node| node.state = state);
    }

    // Stores the rectangle layout gave a node.
    pub(crate) fn set_laid(&mut self, id: NodeId, rect: Rect) {
        self.mark(id, Dirty::PAINT, |node| node.laid = Some(rect));
    }

    // Stores a node's unrounded rectangle, drawing a text again when its place moves by a fraction.
    pub(crate) fn set_exact(&mut self, id: NodeId, rect: Rect) {
        let Some(node) = found(&mut self.slots, id) else {
            return;
        };
        let quantized = |at: Rect| ((at.x * 64.0).round(), (at.y * 64.0).round());
        let moved = node.exact.map(quantized) != Some(quantized(rect)) && matches!(node.content, Content::Text(_));
        if moved {
            node.drawn = None;
            node.dirty |= Dirty::PAINT;
        }
        node.exact = Some(rect);
        if moved {
            self.touch();
        }
    }

    // Turns on or off reporting a node's size changes to its view.
    pub fn watch_size(&mut self, id: NodeId, on: bool) {
        self.mark(id, Dirty::LAYOUT, |node| node.watched = on);
    }

    // Keeps a node hidden until its picture has been drawn, or stops doing so.
    pub fn hide_until_drawn(&mut self, id: NodeId, on: bool) {
        self.mark(id, Dirty::PAINT, |node| node.hide = on);
    }

    // Takes the given marks off a node once a flush step has handled them.
    pub(crate) fn clear_dirty(&mut self, id: NodeId, dirty: Dirty) {
        if let Some(node) = found(&mut self.slots, id) {
            node.dirty = node.dirty.without(dirty);
        }
    }

    // Marks every node for layout again.
    pub(crate) fn relayout(&mut self) {
        for node in self.slots.iter_mut().filter_map(|slot| slot.node.as_mut()) {
            node.dirty |= Dirty::LAYOUT;
        }
        self.touch();
    }
}

// ------------ Motion Requests ------------
// A value set at once, a move asked for now or after a delay, a repeat whose legs the stage re-arms, and a stop.
// Under reduced motion the request's moves that would not run land at once. Moves start when their node shows.

impl Scene {
    // Sets a property at once, cancelling any move of it that waits.
    pub fn set(&mut self, id: NodeId, property: Property, value: f32) {
        self.mark(id, Dirty::PAINT, |node| {
            node.forget(property);
            node.put(property, value);
        });
    }

    // Asks a node to move properties to values with a motion, starting now.
    pub fn animate(&mut self, id: NodeId, to: &[(Property, f32)], motion: impl Into<Motion>) {
        self.ask(id, to, motion.into(), Duration::ZERO, motion::reduced());
    }

    // Asks a node to move properties to values with a motion, after a delay.
    pub fn animate_after(&mut self, id: NodeId, to: &[(Property, f32)], motion: impl Into<Motion>, delay: Duration) {
        self.ask(id, to, motion.into(), delay, motion::reduced());
    }

    // Hands a move request to a node, honouring the given reduced-motion choice.
    pub(crate) fn ask(&mut self, id: NodeId, to: &[(Property, f32)], motion: Motion, delay: Duration, reduced: bool) {
        self.mark(id, Dirty::PAINT, |node| node.ask(Asked { to: to.to_vec(), motion, delay, repeat: None }, reduced));
    }

    // Starts a property moving between two values over and over on a timed curve.
    pub fn repeat(&mut self, id: NodeId, property: Property, from: f32, to: f32, timed: Timed, alternate: bool) {
        let repeat = Repeat { property, from, to, timed, alternate, serial: 0, begun: false, parked: false };
        self.start_repeat(id, repeat, motion::reduced());
    }

    // Replaces a property's repeat, starting at its first value and not running under reduced motion.
    pub(crate) fn start_repeat(&mut self, id: NodeId, repeat: Repeat, reduced: bool) {
        self.legs = self.legs.wrapping_add(1);
        let (serial, paused) = (self.legs, self.paused);
        self.mark(id, Dirty::PAINT, |node| {
            node.repeats.retain(|kept| kept.property != repeat.property);
            node.forget(repeat.property);
            node.put(repeat.property, repeat.from);
            if reduced || repeat.timed.ms == 0 {
                return;
            }
            node.repeats.push(Repeat { serial, parked: paused, ..repeat });
            if !paused {
                node.arm(serial);
            }
        });
    }

    // Runs a repeat's next leg, or parks it while repeats are paused.
    pub(crate) fn next_leg(&mut self, id: NodeId, serial: u32) {
        let paused = self.paused;
        self.mark(id, Dirty::PAINT, |node| {
            let Some(repeat) = node.repeats.iter_mut().find(|repeat| repeat.serial == serial) else {
                return;
            };
            if paused {
                repeat.parked = true;
            } else {
                node.turn(serial);
            }
        });
    }

    // Pauses every repeat of the scene, or resumes the parked ones.
    pub fn pause_repeats(&mut self, paused: bool) {
        self.paused = paused;
        self.touch();
        if paused {
            return;
        }
        for node in self.slots.iter_mut().filter_map(|slot| slot.node.as_mut()) {
            let parked: Vec<u32> =
                node.repeats.iter_mut().filter(|repeat| repeat.parked).map(|repeat| repeat.serial).collect();
            for serial in parked {
                if let Some(repeat) = node.repeats.iter_mut().find(|repeat| repeat.serial == serial) {
                    repeat.parked = false;
                }
                node.turn(serial);
            }
        }
    }

    // Stops a property's repeat and waiting moves, settling it at the value it was heading for.
    pub fn stop(&mut self, id: NodeId, property: Property) {
        self.mark(id, Dirty::PAINT, |node| {
            node.repeats.retain(|repeat| repeat.property != property);
            node.forget(property);
            let rest = node.rest(property);
            node.put(property, rest);
        });
    }
}

// ------------ Reading A Node ------------
// What the views read back (values, state, where layout put a node) and what the flush's steps and the part files
// read: the tree, each part of a node, its place in the window and its marks.

impl Scene {
    // Returns a property's value at a moment, zero for a node that is gone.
    pub fn value(&self, id: NodeId, property: Property, now: Instant) -> f32 {
        self.node(id).map_or(0.0, |node| node.reading(property).map_or(resting(property), |driven| driven.at(now)))
    }

    // Tells whether a node and all below it have their pictures drawn for the current devices.
    pub fn drawn(&self, id: NodeId) -> bool {
        self.node(id).is_some() && self.ready(id.index)
    }

    // Tells whether a slot and its children have current pictures, counting an empty slot as ready.
    pub(crate) fn ready(&self, index: u32) -> bool {
        let Some(node) = self.at(index) else {
            return true;
        };
        let current = node.drawn.is_some() && node.drawn == self.generation.map(|number| (number, self.scale));
        let own = !node.content.takes_ink() || (current && !node.spoiled);
        own && node.children.iter().all(|child| self.ready(child.index))
    }

    // Returns a node's interaction state with its disabled flag taken from its input.
    pub fn state(&self, id: NodeId) -> NodeState {
        self.node(id).map_or(NodeState::default(), |node| NodeState { disabled: node.input.disabled, ..node.state })
    }

    // Returns the rectangle layout gave a node, if any.
    pub fn laid(&self, id: NodeId) -> Option<Rect> {
        self.node(id)?.laid
    }

    // Returns the box a node covers in the window, after every transform above it.
    pub fn bounds(&self, id: NodeId) -> Option<Rect> {
        let node = self.node(id)?;
        let size = node.laid.unwrap_or(node.rect);
        let world = self.world(id);
        let corners = [(0.0, 0.0), (size.w, 0.0), (0.0, size.h), (size.w, size.h)]
            .map(|(x, y)| (world.M31 + x * world.M11 + y * world.M21, world.M32 + x * world.M12 + y * world.M22));
        let (left, right) = corners.iter().fold((f32::MAX, f32::MIN), |(lo, hi), (x, _)| (lo.min(*x), hi.max(*x)));
        let (top, bottom) = corners.iter().fold((f32::MAX, f32::MIN), |(lo, hi), (_, y)| (lo.min(*y), hi.max(*y)));
        Some(Rect { x: left, y: top, w: right - left, h: bottom - top })
    }

    // Returns a node's window box with its unrounded offset and size when it has them.
    pub fn exact_bounds(&self, id: NodeId) -> Option<Rect> {
        let bounds = self.bounds(id)?;
        Some(match self.node(id)?.exact {
            Some(exact) => Rect { x: bounds.x + exact.x, y: bounds.y + exact.y, w: exact.w, h: exact.h },
            None => bounds,
        })
    }

    // Returns a node's children, none when the node is gone.
    pub(crate) fn children(&self, id: NodeId) -> &[NodeId] {
        self.node(id).map_or(&[], |node| &node.children)
    }

    // Returns the id of a node's parent, none for the root or a stale id.
    pub(crate) fn parent(&self, id: NodeId) -> Option<NodeId> {
        let parent = self.node(id)?.parent?;
        Some(NodeId { index: parent, generation: self.slots.get(parent as usize)?.generation })
    }

    // Returns what a node holds.
    pub(crate) fn content(&self, id: NodeId) -> Option<&Content> {
        self.node(id).map(|node| &node.content)
    }

    // Returns a node's layout style, the plain one when the node is gone.
    pub(crate) fn style(&self, id: NodeId) -> &Style {
        self.node(id).map_or(&PLAIN, |node| &node.style)
    }

    // Returns how a node takes input, no input at all when the node is gone.
    pub(crate) fn input(&self, id: NodeId) -> &Input {
        self.node(id).map_or(&NO_INPUT, |node| &node.input)
    }

    // Returns how a node clips, no clip when the node is gone.
    pub(crate) fn clip(&self, id: NodeId) -> &Clip {
        self.node(id).map_or(&NO_CLIP, |node| &node.clip)
    }

    // Returns a node's hover, press and focus looks, if it has them.
    pub fn states(&self, id: NodeId) -> Option<&States> {
        self.node(id)?.states.as_ref()
    }

    // Returns what a node tells screen readers, if anything.
    pub(crate) fn access(&self, id: NodeId) -> Option<&Access> {
        self.node(id)?.access.as_ref()
    }

    // Returns a node's transform origin, the centre when the node is gone.
    pub fn origin(&self, id: NodeId) -> (f32, f32) {
        self.node(id).map_or(CENTRE, |node| node.origin)
    }

    // Tells whether a node's size changes are reported to its view.
    pub(crate) fn watched(&self, id: NodeId) -> bool {
        self.node(id).is_some_and(|node| node.watched)
    }

    // Returns a node's current marks, none when the node is gone.
    pub fn dirty(&self, id: NodeId) -> Dirty {
        self.node(id).map_or(Dirty::default(), |node| node.dirty)
    }

    // Returns the matrix placing a node in the window, its own transform times each ancestor's.
    pub(crate) fn world(&self, id: NodeId) -> Matrix3x2 {
        let mut world = Matrix3x2::identity();
        let mut at = self.node(id);
        while let Some(node) = at {
            world = world * local(node);
            at = node.parent.and_then(|parent| self.at(parent));
        }
        world
    }
}

// Returns a node's own transform from its box, origin, resting scale, turn and offsets.
fn local(node: &Node) -> Matrix3x2 {
    let rect = node.laid.unwrap_or(node.rect);
    let scale = node.rest(Property::Scale);
    let (wide, tall) = (scale * node.rest(Property::ScaleX), scale * node.rest(Property::ScaleY));
    let (sin, cos) = node.rest(Property::Rotation).to_radians().sin_cos();
    let (x, y) = (node.origin.0 * rect.w, node.origin.1 * rect.h);
    let turned = Matrix3x2 { M11: cos * wide, M12: sin * wide, M21: -sin * tall, M22: cos * tall, M31: 0.0, M32: 0.0 };
    let (left, top) = (x + rect.x + node.rest(Property::OffsetX), y + rect.y + node.rest(Property::OffsetY));
    Matrix3x2::translation(-x, -y) * turned * Matrix3x2::translation(left, top)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::Curve;
    use crate::event::Role;
    use crate::flush::tests::{scene, words};
    use crate::look::{Corners, Position};
    use crate::spring::Spring;

    use super::*;

    // ------------ Scene Tests ------------
    // The arena's rules through the flush's recording canvas: ids, order, marks, requests, repeats, matrix and events.
    // Only a change asks for a flush. What the flush hands the canvas is tried in the flush's tests.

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
}
