// ------------ Scrolling ------------
// Scroll viewports: the eased wheel on the frame pacer, a finger's pan and fling, the bar, fading edges, rows
// realised near the viewport, sticky children and the auto-scroll near an edge while something is dragged.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Instant;

use windows::UI::Composition::{CompositionColorBrush, CompositionRoundedRectangleGeometry, ShapeVisual, Visual};
use windows::core::Result;
use windows_numerics::{Vector2, Vector3};

use crate::compose::Compose;
use crate::event::Event;
use crate::look::{Content, Dim, Fill};
use crate::scene::{NodeId, Property, Scene};
use crate::spring::Motion;
use crate::{clip, focus, input, motion, pacer, Color, Rect};

const EASE_MS: f32 = 70.0;
const FLING_MS: f32 = 325.0;
const FASTEST_FLING: f32 = 8.0;
const SNAP: f32 = 0.5;
const OVERSCAN: f32 = 200.0;
const EDGE_ZONE: f32 = 46.0;
const EDGE_STEP: f32 = 12.0;
const SHORTEST_THUMB: f32 = 18.0;
const ALWAYS_INSET: f32 = 2.0;
const THUMB: Color = Color { r: 255, g: 255, b: 255, a: 0.16 };
const THUMB_LIT: Color = Color { r: 255, g: 255, b: 255, a: 0.28 };
const OPAQUE: Color = Color { r: 0, g: 0, b: 0, a: 1.0 };
const CLEAR: Color = Color { r: 0, g: 0, b: 0, a: 0.0 };

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollLook {
    pub axis: Axis,
    pub bar: Bar,
    pub fade: f32,
    pub contain: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Axis {
    #[default]
    Vertical,
    Horizontal,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Bar {
    Hover(f32),
    Always(f32),
    None,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rows {
    pub count: usize,
    pub height: f32,
    pub gap: f32,
}

impl Rows {
    // Returns the distance from one row's start to the next.
    fn step(&self) -> f32 {
        self.height + self.gap
    }

    // Returns the length all rows take, without a gap after the last.
    fn extent(&self) -> f32 {
        if self.count == 0 {
            0.0
        } else {
            self.count as f32 * self.step() - self.gap
        }
    }
}

// ------------ The Rules ------------
// The plain maths of a viewport in CSS px along its axis: limits, easing, row windows, the thumb and edge steps.
// A row window is half-open, and only a hover bar's thumb brightens under the pointer.

// Returns how far a viewport can scroll over its content, never below zero.
fn limit(viewport: f32, extent: f32) -> f32 {
    (extent.floor() - viewport.floor()).max(0.0)
}

// Tells whether content is longer than its viewport by at least a rounded pixel.
pub(crate) fn spills(viewport: f32, extent: f32) -> bool {
    extent.round() > viewport.round()
}

// Moves an offset one eased step toward its target, landing on it once less than half a pixel away.
fn ease(offset: f32, target: f32, ms: f32, glide: f32) -> f32 {
    let next = offset + (target - offset) * (1.0 - (-ms.max(0.0) / glide.max(1.0)).exp());
    if (target - next).abs() < SNAP {
        target
    } else {
        next
    }
}

// Returns the half-open range of rows near the viewport, widened to keep the focused row in.
fn window(rows: Rows, offset: f32, viewport: f32, focused: Option<usize>) -> (usize, usize) {
    if rows.count == 0 {
        return (0, 0);
    }
    let step = rows.step();
    let (top, bottom) = ((offset - OVERSCAN).max(0.0), offset + viewport + OVERSCAN);
    let (mut first, mut last) = if step > 0.0 {
        let first = ((top - rows.height) / step).floor() + 1.0;
        (first.max(0.0) as usize, (bottom / step).ceil().max(0.0) as usize)
    } else {
        (0, rows.count)
    };
    (first, last) = (first.min(rows.count), last.min(rows.count));
    if let Some(row) = focused.filter(|row| *row < rows.count) {
        (first, last) = (first.min(row), last.max(row + 1));
    }
    (first, last.max(first))
}

// Returns the start and end of the bar's thumb, both zero when the bar is hidden or nothing scrolls.
fn thumb(viewport: f32, extent: f32, offset: f32, bar: Bar, hovered: bool) -> (f32, f32) {
    let shown = match bar {
        Bar::Hover(_) => hovered,
        Bar::Always(_) => true,
        Bar::None => false,
    };
    let room = limit(viewport, extent);
    if !shown || room <= 0.0 || viewport <= 0.0 {
        return (0.0, 0.0);
    }
    let length = (viewport * viewport / extent).max(SHORTEST_THUMB).min(viewport);
    let start = (viewport - length) * (offset / room).clamp(0.0, 1.0);
    (start, start + length)
}

// Tells whether a point lies on a hover bar's thumb, always false for other bars.
fn on_thumb(look: &ScrollLook, size: (f32, f32), edges: (f32, f32), (x, y): (f32, f32)) -> bool {
    let Bar::Hover(thick) = look.bar else {
        return false;
    };
    let ((along, across), side) = match look.axis {
        Axis::Vertical => ((y, x), size.0),
        Axis::Horizontal => ((x, y), size.1),
    };
    edges.1 > edges.0 && along >= edges.0 && along < edges.1 && across >= side - thick && across < side
}

// Returns how far a sticky child shifts to stay at its top, kept inside its parent's end.
fn stuck(offset: f32, top: f32, at: f32, length: f32, end: f32) -> f32 {
    (offset + top - at).clamp(0.0, (end - length - at).max(0.0))
}

// Returns the nearest offset that shows a child, leaving the offset alone when it already shows.
fn shown_at(offset: f32, viewport: f32, at: f32, length: f32) -> f32 {
    if at < offset || length > viewport {
        at
    } else if at + length > offset + viewport {
        at + length - viewport
    } else {
        offset
    }
}

// Returns where a fling lands from the finger's speed, capped at the fastest fling.
fn flung(offset: f32, speed: f32) -> f32 {
    offset + speed.clamp(-FASTEST_FLING, FASTEST_FLING) * FLING_MS
}

// Returns the auto-scroll step for a pointer near either edge, zero away from them.
fn edge(start: f32, end: f32, pointer: f32) -> f32 {
    if pointer < start + EDGE_ZONE {
        -EDGE_STEP
    } else if pointer > end - EDGE_ZONE {
        EDGE_STEP
    } else {
        0.0
    }
}

// Returns the gradient mask that fades a viewport's ends, or none when it has no fade.
fn faded(look: &ScrollLook, length: f32) -> Option<Fill> {
    if look.fade <= 0.0 || length <= 0.0 {
        return None;
    }
    let edge = (look.fade / length).min(0.5);
    let angle = if look.axis == Axis::Vertical { 180.0 } else { 90.0 };
    Some(Fill::Linear { angle, stops: vec![(0.0, CLEAR), (edge, OPAQUE), (1.0 - edge, OPAQUE), (1.0, CLEAR)] })
}

// ------------ The Book ------------
// What scrolling keeps per viewport of each scene, keyed by the scene's serial since the arena holds only nodes.
// A scene with a viewport still easing counts as moving, and the pacer frames its window.

#[derive(Clone, Copy, Debug)]
struct View {
    id: NodeId,
    offset: f32,
    target: f32,
    stepped: Instant,
    rows: Option<Rows>,
    raised: Option<(usize, usize)>,
    edges: (f32, f32),
    hovered: bool,
    lit: bool,
    glide: f32,
}

#[derive(Clone, Copy, Debug)]
struct Sticky {
    child: NodeId,
    top: f32,
}

#[derive(Default)]
struct Book {
    views: Vec<View>,
    stickies: Vec<Sticky>,
    pointer: Option<(f32, f32)>,
}

thread_local! {
    static BOOKS: RefCell<HashMap<u32, Book>> = RefCell::new(HashMap::new());
}

impl View {
    // Makes the book's entry for a viewport, at rest at the top with the wheel's quick ease.
    fn new(id: NodeId) -> View {
        let stepped = crate::clock::now();
        let edges = (0.0, 0.0);
        let (rows, raised, hovered, lit, glide) = (None, None, false, false, EASE_MS);
        View { id, offset: 0.0, target: 0.0, stepped, rows, raised, edges, hovered, lit, glide }
    }

    // Tells whether the viewport is still on its way to its target.
    fn moving(&self) -> bool {
        self.offset != self.target
    }
}

// Runs a job on the scene's book, making an empty book when it has none.
fn read<R>(scene: &Scene, job: impl FnOnce(&mut Book) -> R) -> R {
    BOOKS.with(|books| job(books.borrow_mut().entry(scene.serial).or_default()))
}

// Returns the book's entry for a viewport, or a fresh one when it has none.
fn view(scene: &Scene, id: NodeId) -> View {
    read(scene, |book| book.views.iter().find(|view| view.id == id).copied()).unwrap_or_else(|| View::new(id))
}

// Returns the length a viewport's rows take, zero when it has no rows.
pub(crate) fn listed(scene: &Scene, id: NodeId) -> f32 {
    let rows = read(scene, |book| book.views.iter().find(|view| view.id == id).and_then(|view| view.rows));
    rows.map_or(0.0, |rows| rows.extent())
}

// Stores a viewport's entry in the scene's book, replacing the old one.
fn keep(scene: &Scene, view: View) {
    read(scene, |book| match book.views.iter_mut().find(|kept| kept.id == view.id) {
        Some(kept) => *kept = view,
        None => book.views.push(view),
    });
}

// Lists the serials of scenes with a viewport still easing.
pub(crate) fn moving() -> Vec<u32> {
    BOOKS.with(|books| {
        books
            .borrow()
            .iter()
            .filter(|(_, book)| book.views.iter().any(View::moving))
            .map(|(serial, _)| *serial)
            .collect()
    })
}

// Drops the books of scenes that are no longer open.
pub(crate) fn retain(live: &[u32]) {
    BOOKS.with(|books| books.borrow_mut().retain(|serial, _| live.contains(serial)));
}

// ------------ Measuring ------------
// A viewport's size and its content's extent along its axis, from where layout (or the view) put them: the content
// is the viewport's first child, and the extent runs to its far edge plus the viewport's own end padding.

#[derive(Clone, Copy, Debug)]
struct Measure {
    viewport: f32,
    extent: f32,
    across: f32,
    content: Option<NodeId>,
}

// Returns the box layout gave a node, or its set rectangle.
fn rect(scene: &Scene, id: NodeId) -> Option<Rect> {
    scene.node(id).map(|node| node.laid.unwrap_or(node.rect))
}

// Returns a node's scroll look, none when it is not a viewport.
fn look(scene: &Scene, id: NodeId) -> Option<ScrollLook> {
    match scene.content(id) {
        Some(Content::Scroll(look)) => Some(*look),
        _ => None,
    }
}

// Returns a box's start and length along an axis.
fn along(axis: Axis, rect: Rect) -> (f32, f32) {
    match axis {
        Axis::Vertical => (rect.y, rect.h),
        Axis::Horizontal => (rect.x, rect.w),
    }
}

// Measures a viewport's size and its content's extent, counting rows and end padding.
fn measure(scene: &Scene, id: NodeId, look: &ScrollLook, rows: Option<Rows>) -> Measure {
    let frame = rect(scene, id).unwrap_or_default();
    let padding = scene.style(id).padding;
    let content = scene.children(id).first().copied();
    let inner = content.and_then(|content| rect(scene, content)).unwrap_or_default();
    let listed = rows.map_or(0.0, |rows| rows.extent());
    let (at, length) = along(look.axis, inner);
    let (viewport, end, across) = match look.axis {
        Axis::Vertical => (frame.h, padding.bottom, inner.w),
        Axis::Horizontal => (frame.w, padding.right, inner.h),
    };
    Measure { viewport, extent: at + length.max(listed) + end, across, content }
}

// Returns the offset property that moves content along an axis.
fn offset_of(axis: Axis) -> Property {
    match axis {
        Axis::Vertical => Property::OffsetY,
        Axis::Horizontal => Property::OffsetX,
    }
}

// Tells whether a node is the ancestor itself or somewhere inside it.
fn within(scene: &Scene, node: NodeId, ancestor: NodeId) -> bool {
    let mut at = Some(node);
    while let Some(id) = at {
        if id == ancestor {
            return true;
        }
        at = scene.parent(id);
    }
    false
}

// Returns where a node starts inside a viewport along an axis, adding up each box on the way.
fn place_in(scene: &Scene, scroll: NodeId, node: NodeId, axis: Axis) -> Option<f32> {
    let mut sum = 0.0;
    let mut at = node;
    while at != scroll {
        sum += along(axis, rect(scene, at)?).0;
        at = scene.parent(at)?;
    }
    Some(sum)
}

// Returns the closest viewport above a node, if any.
pub fn nearest(scene: &Scene, node: NodeId) -> Option<NodeId> {
    let mut at = scene.parent(node);
    while let Some(id) = at {
        if look(scene, id).is_some() {
            return Some(id);
        }
        at = scene.parent(id);
    }
    None
}

// ------------ Showing ------------
// A viewport's offset handed to the scene: content moved, sticky children shifted and the thumb edges set.
// The edges are set again when the pointer crosses the thumb, so the canvas reads its colour anew.

// Sets a property only when its current value differs.
fn settle(scene: &mut Scene, id: NodeId, property: Property, value: f32) {
    if scene.value(id, property, crate::clock::now()) != value {
        scene.set(id, property, value);
    }
}

// Puts a viewport's offset on the scene: content, sticky children and thumb edges, each only if changed.
fn show(scene: &mut Scene, look: &ScrollLook, view: &mut View, measure: &Measure) {
    let property = offset_of(look.axis);
    if let Some(content) = measure.content {
        settle(scene, content, property, -view.offset);
    }
    let stickies = read(scene, |book| book.stickies.clone());
    for sticky in stickies {
        if nearest(scene, sticky.child) != Some(view.id) {
            continue;
        }
        let (Some(at), Some(own), Some(parent)) =
            (place_in(scene, view.id, sticky.child, look.axis), rect(scene, sticky.child), scene.parent(sticky.child))
        else {
            continue;
        };
        let end = match (place_in(scene, view.id, parent, look.axis), rect(scene, parent)) {
            (Some(from), Some(home)) if parent != view.id => from + along(look.axis, home).1,
            _ => measure.extent,
        };
        let shift = stuck(view.offset, sticky.top, at, along(look.axis, own).1, end);
        settle(scene, sticky.child, property, shift);
    }
    let edges = thumb(measure.viewport, measure.extent, view.offset, look.bar, view.hovered);
    let size = rect(scene, view.id).map_or((0.0, 0.0), |frame| (frame.w, frame.h));
    let pointer = read(scene, |book| book.pointer).and_then(|(x, y)| input::local(scene, view.id, x, y));
    let lit = pointer.is_some_and(|at| on_thumb(look, size, edges, at));
    if edges != view.edges || lit != view.lit {
        (view.edges, view.lit) = (edges, lit);
        scene.set(view.id, Property::EdgeLeft, edges.0);
        scene.set(view.id, Property::EdgeRight, edges.1);
    }
}

// Sets a viewport's target, easing toward it on the pacer or jumping there at once.
fn aim(scene: &mut Scene, look: &ScrollLook, view: &mut View, target: f32, smooth: bool, measure: &Measure) {
    let was = view.moving();
    view.target = target;
    if !view.moving() {
        return;
    }
    if smooth && pacer::wake() {
        if !was {
            view.stepped = crate::clock::now();
        }
        return;
    }
    view.offset = target;
    show(scene, look, view, measure);
}

// Aims a viewport at a target the caller works out, clamped and landed on a whole physical pixel.
fn steer(scene: &mut Scene, id: NodeId, smooth: bool, to: impl FnOnce(&View, &Measure) -> f32) {
    let Some(look) = look(scene, id) else {
        return;
    };
    let mut view = view(scene, id);
    let measure = measure(scene, id, &look, view.rows);
    let max = limit(measure.viewport, measure.extent);
    let target = to(&view, &measure).clamp(0.0, max);
    let target = ((target * scene.scale).floor() / scene.scale).min(max);
    view.glide = EASE_MS;
    aim(scene, &look, &mut view, target, smooth, &measure);
    keep(scene, view);
}

// ------------ The Views' Calls ------------
// Offsets are CSS px from the start of the viewport's padding box and land on whole physical px.
// A centred child is placed from its unrounded box.

// Scrolls a viewport to an offset, smoothly only when asked and motion is not reduced.
pub fn scroll_to(scene: &mut Scene, id: NodeId, offset: f32, smooth: bool) {
    scene.touch();
    steer(scene, id, smooth && !motion::reduced(), |_, _| offset);
}

// Returns a viewport's current offset, zero when it never scrolled.
pub fn offset(scene: &Scene, id: NodeId) -> f32 {
    read(scene, |book| book.views.iter().find(|view| view.id == id).map_or(0.0, |view| view.offset))
}

// Scrolls a viewport just enough to show a child, at once.
pub fn into_view(scene: &mut Scene, id: NodeId, child: NodeId) {
    scene.touch();
    let Some(axis) = look(scene, id).map(|look| look.axis) else {
        return;
    };
    let (Some(at), Some(own)) = (place_in(scene, id, child, axis), rect(scene, child)) else {
        return;
    };
    steer(scene, id, false, |view, measure| shown_at(view.offset, measure.viewport, at, along(axis, own).1));
}

// Returns how far a viewport can scroll, zero for a node that is not one.
pub fn room(scene: &Scene, id: NodeId) -> f32 {
    let Some(look) = look(scene, id) else {
        return 0.0;
    };
    let measure = measure(scene, id, &look, view(scene, id).rows);
    limit(measure.viewport, measure.extent)
}

// Scrolls a viewport at once so a child sits in its middle, from the child's unrounded box.
pub fn centre_on(scene: &mut Scene, id: NodeId, child: NodeId) {
    scene.touch();
    let Some(axis) = look(scene, id).map(|look| look.axis) else {
        return;
    };
    let (Some(at), Some(own)) = (place_in(scene, id, child, axis), rect(scene, child)) else {
        return;
    };
    let remainder =
        |node: NodeId| scene.node(node).and_then(|node| node.exact).map_or(0.0, |exact| along(axis, exact).0);
    let at = at + remainder(child) - remainder(id);
    let length = scene.node(child).and_then(|node| node.exact).map_or(along(axis, own).1, |exact| along(axis, exact).1);
    steer(scene, id, false, |_, measure| (at - (measure.viewport - length) / 2.0).max(0.0).round());
}

// Gives a viewport its rows and sizes its content to hold them all.
pub fn set_rows(scene: &mut Scene, id: NodeId, rows: Rows) {
    scene.touch();
    let Some(look) = look(scene, id) else {
        return;
    };
    let mut view = view(scene, id);
    (view.rows, view.raised) = (Some(rows), None);
    keep(scene, view);
    let Some(content) = scene.children(id).first().copied() else {
        return;
    };
    let mut style = scene.style(content).clone();
    let size = Dim::Px(rows.extent());
    match look.axis {
        Axis::Vertical => style.size.1 = size,
        Axis::Horizontal => style.size.0 = size,
    }
    if *scene.style(content) != style {
        scene.set_style(content, style);
    }
}

// Returns the box of one row inside a viewport's content, empty when it has no rows.
pub fn row_rect(scene: &Scene, id: NodeId, index: usize) -> Rect {
    let Some(look) = look(scene, id) else {
        return Rect::default();
    };
    let view = view(scene, id);
    let Some(rows) = view.rows else {
        return Rect::default();
    };
    let (at, across) = (index as f32 * rows.step(), measure(scene, id, &look, Some(rows)).across);
    match look.axis {
        Axis::Vertical => Rect { x: 0.0, y: at, w: across, h: rows.height },
        Axis::Horizontal => Rect { x: at, y: 0.0, w: rows.height, h: across },
    }
}

// Keeps a child stuck at a distance from its viewport's top while its parent shows.
pub fn set_sticky(scene: &mut Scene, child: NodeId, top: f32) {
    scene.touch();
    read(scene, |book| {
        book.stickies.retain(|sticky| sticky.child != child);
        book.stickies.push(Sticky { child, top });
    });
    let Some(id) = nearest(scene, child) else {
        return;
    };
    let Some(look) = look(scene, id) else {
        return;
    };
    let mut view = view(scene, id);
    let measure = measure(scene, id, &look, view.rows);
    show(scene, &look, &mut view, &measure);
    keep(scene, view);
}

// Scrolls a viewport one step when a dragged pointer is near its start or end.
pub fn edge_scroll(scene: &mut Scene, id: NodeId, y: f32) {
    scene.touch();
    let (Some(axis), Some(frame)) = (look(scene, id).map(|look| look.axis), rect(scene, id)) else {
        return;
    };
    let world = scene.world(id);
    let (start, end) = match axis {
        Axis::Vertical => (world.M32, world.M32 + frame.h * world.M22),
        Axis::Horizontal => (world.M31, world.M31 + frame.w * world.M11),
    };
    let step = edge(start, end, y);
    if step != 0.0 {
        steer(scene, id, false, |view, _| view.offset + step);
    }
}

// ------------ The Kit's Calls ------------
// A wheel goes up to the nearest viewport that can still move that way, stopping at one that contains overscroll.
// A viewport is hovered while the topmost node under the pointer is inside it, gaps included, not a layer above.

// Hands a wheel turn up from a node to the first viewport that moves, telling whether one took it.
pub(crate) fn wheel(scene: &mut Scene, node: NodeId, dy: f32, dx: f32) -> bool {
    let mut at = Some(node);
    while let Some(id) = at {
        if let Some(look) = look(scene, id) {
            let amount = if look.axis == Axis::Vertical { dy } else { dx };
            if amount != 0.0 && push(scene, id, &look, amount) {
                return true;
            }
            if look.contain {
                return true;
            }
        }
        at = scene.parent(id);
    }
    false
}

// Eases a viewport's target by a wheel amount, telling whether it moved.
fn push(scene: &mut Scene, id: NodeId, look: &ScrollLook, amount: f32) -> bool {
    let mut view = view(scene, id);
    let measure = measure(scene, id, look, view.rows);
    let target = (view.target + amount).clamp(0.0, limit(measure.viewport, measure.extent));
    let moved = target != view.target;
    if moved {
        view.glide = EASE_MS;
        aim(scene, look, &mut view, target, true, &measure);
        keep(scene, view);
    }
    moved
}

// ------------ A Finger ------------
// A pan takes the nearest viewport that can move the way the finger first went and holds it to the finger.
// The lift flings it on a long ease, never under reduced motion, and a finger put down stops a glide.

// Returns the viewport a finger's first move should pan, or none when nothing can move.
pub(crate) fn grab(scene: &Scene, node: NodeId, dy: f32, dx: f32) -> Option<NodeId> {
    let mut at = Some(node);
    while let Some(id) = at {
        if let Some(look) = look(scene, id) {
            let amount = if look.axis == Axis::Vertical { dy } else { dx };
            let view = view(scene, id);
            let room = limit_of(scene, id, &look, view.rows);
            if amount != 0.0 && (view.offset + amount).clamp(0.0, room) != view.offset {
                return Some(id);
            }
            if look.contain {
                return None;
            }
        }
        at = scene.parent(id);
    }
    None
}

// Returns a viewport's axis, none for a node that is not one.
pub(crate) fn axis(scene: &Scene, id: NodeId) -> Option<Axis> {
    look(scene, id).map(|look| look.axis)
}

// Flings a viewport on at a finger's speed over a long ease, doing nothing under reduced motion.
pub(crate) fn fling(scene: &mut Scene, id: NodeId, speed: f32) {
    if motion::reduced() || !speed.is_finite() || speed == 0.0 {
        return;
    }
    steer(scene, id, true, |view, _| flung(view.offset, speed));
    read(scene, |book| {
        if let Some(view) = book.views.iter_mut().find(|view| view.id == id) {
            view.glide = FLING_MS;
        }
    });
}

// Stops every gliding viewport from a node up where it is, telling whether one was stopped.
pub(crate) fn catch(scene: &mut Scene, node: NodeId) -> bool {
    let mut at = Some(node);
    let mut caught = false;
    while let Some(id) = at {
        let mut view = view(scene, id);
        if look(scene, id).is_some() && view.moving() {
            view.target = view.offset;
            keep(scene, view);
            caught = true;
        }
        at = scene.parent(id);
    }
    caught
}

// Returns how far a viewport can scroll with the given rows.
fn limit_of(scene: &Scene, id: NodeId, look: &ScrollLook, rows: Option<Rows>) -> f32 {
    let measure = measure(scene, id, look, rows);
    limit(measure.viewport, measure.extent)
}

// Returns the index of the row that holds the focused node, if focus is in the content.
fn focused_row(scene: &Scene, content: NodeId, rows: Rows, axis: Axis) -> Option<usize> {
    let mut at = focus::focused(scene)?;
    while scene.parent(at)? != content {
        at = scene.parent(at)?;
    }
    let step = rows.step();
    if step <= 0.0 {
        return None;
    }
    Some((along(axis, rect(scene, at)?).0 / step).round().max(0.0) as usize)
}

// Returns the topmost node under the pointer the book last saw.
fn under_pointer(scene: &Scene) -> Option<NodeId> {
    read(scene, |book| book.pointer).and_then(|(x, y)| input::under(scene, x, y))
}

// Brings every viewport in line after layout, clamping, following hover and raising new row windows.
pub(crate) fn realise(scene: &mut Scene) {
    let mut scrolls = Vec::new();
    for (index, slot) in scene.slots.iter().enumerate() {
        let Some(node) = slot.node.as_ref() else {
            continue;
        };
        let id = NodeId { index: index as u32, generation: slot.generation };
        if let Content::Scroll(look) = &node.content {
            scrolls.push((id, *look));
        }
    }
    let under = under_pointer(scene);
    let live: Vec<NodeId> = scrolls.iter().map(|(id, _)| *id).collect();
    let gone: Vec<NodeId> = read(scene, |book| book.stickies.iter().map(|sticky| sticky.child).collect());
    let gone: Vec<NodeId> = gone.into_iter().filter(|child| scene.node(*child).is_none()).collect();
    read(scene, |book| {
        book.views.retain(|view| live.contains(&view.id));
        book.stickies.retain(|sticky| !gone.contains(&sticky.child));
    });
    for (id, look) in scrolls {
        let mut view = view(scene, id);
        let measure = measure(scene, id, &look, view.rows);
        let room = limit(measure.viewport, measure.extent);
        (view.offset, view.target) = (view.offset.clamp(0.0, room), view.target.clamp(0.0, room));
        view.hovered = under.is_some_and(|node| within(scene, node, id));
        show(scene, &look, &mut view, &measure);
        if let (Some(rows), Some(content)) = (view.rows, measure.content) {
            let focused = focused_row(scene, content, rows, look.axis);
            let (first, last) = window(rows, view.offset, measure.viewport, focused);
            if view.raised != Some((first, last)) {
                view.raised = Some((first, last));
                scene.raise(Event::Rows { node: id, first, last });
            }
        }
        keep(scene, view);
    }
}

// Records where the pointer is and tells whether any viewport's hover or thumb changed.
pub(crate) fn point(scene: &mut Scene, at: Option<(f32, f32)>) -> bool {
    read(scene, |book| book.pointer = at);
    let views: Vec<View> = read(scene, |book| book.views.clone());
    let under = under_pointer(scene);
    let mut changed = false;
    for mut view in views {
        let Some(look) = look(scene, view.id) else {
            continue;
        };
        let (was, measure) = ((view.lit, view.hovered), measure(scene, view.id, &look, view.rows));
        view.hovered = under.is_some_and(|node| within(scene, node, view.id));
        show(scene, &look, &mut view, &measure);
        changed |= (view.lit, view.hovered) != was;
        keep(scene, view);
    }
    changed
}

// Steps every easing viewport of a scene one frame, telling whether any moved.
pub(crate) fn tick(scene: &mut Scene, now: Instant) -> bool {
    let easing: Vec<View> = read(scene, |book| book.views.iter().filter(|view| view.moving()).copied().collect());
    let mut moved = false;
    for mut view in easing {
        let Some(look) = look(scene, view.id) else {
            read(scene, |book| book.views.retain(|kept| kept.id != view.id));
            continue;
        };
        let ms = now.saturating_duration_since(view.stepped).as_secs_f32() * 1000.0;
        (view.offset, view.stepped) = (ease(view.offset, view.target, ms, view.glide), now);
        let measure = measure(scene, view.id, &look, view.rows);
        show(scene, &look, &mut view, &measure);
        keep(scene, view);
        moved = true;
    }
    moved
}

// ------------ On The Canvas ------------
// A scroll viewport on the compositor: clipped to its box through clip.rs, fading at its ends when asked.
// Its thumb is a rounded shape above the content, coloured by whether the pointer is on it.

#[derive(Default)]
struct Thumbs {
    nodes: HashMap<u32, Thumb>,
}

struct Thumb {
    id: NodeId,
    look: ScrollLook,
    size: (f32, f32),
    edges: (f32, f32),
    pill: Option<Pill>,
}

struct Pill {
    visual: ShapeVisual,
    shape: CompositionRoundedRectangleGeometry,
    fill: CompositionColorBrush,
}

// Tells whether the pointer is on a viewport's thumb, false while the books are busy.
fn lit_in(serial: u32, id: NodeId) -> bool {
    BOOKS.with(|books| {
        let Ok(books) = books.try_borrow() else {
            return false;
        };
        books.get(&serial).and_then(|book| book.views.iter().find(|view| view.id == id)).is_some_and(|view| view.lit)
    })
}

// Returns where the thumb sits in physical pixels, an empty box when it has no length, none without a bar.
fn spot(look: &ScrollLook, size: (f32, f32), edges: (f32, f32), scale: f32) -> Option<Rect> {
    let (thick, inset) = match look.bar {
        Bar::Hover(thick) => (thick, 0.0),
        Bar::Always(thick) => (thick, ALWAYS_INSET),
        Bar::None => return None,
    };
    let (thick, inset) = ((thick * scale).round(), (inset * scale).round());
    let (from, to) = ((edges.0 * scale).round(), (edges.1 * scale).round());
    let (length, wide) = (to - from - 2.0 * inset, thick - 2.0 * inset);
    if length <= 0.0 || wide <= 0.0 {
        return Some(Rect::default());
    }
    Some(match look.axis {
        Axis::Vertical => Rect { x: size.0 - thick + inset, y: from + inset, w: wide, h: length },
        Axis::Horizontal => Rect { x: from + inset, y: size.1 - thick + inset, w: length, h: wide },
    })
}

impl Pill {
    // Makes the thumb's rounded shape on top of the viewport's visual, none when it has no visual.
    fn new(c: &Compose, id: NodeId) -> Result<Option<Pill>> {
        let Some(root) = c.visual(id) else {
            return Ok(None);
        };
        let compositor = c.compositor();
        let visual = compositor.CreateShapeVisual()?;
        let shape = compositor.CreateRoundedRectangleGeometry()?;
        let sprite = compositor.CreateSpriteShapeWithGeometry(&shape)?;
        let fill = compositor.CreateColorBrushWithColor(clip::tint(THUMB))?;
        sprite.SetFillBrush(&fill)?;
        visual.Shapes()?.Append(&sprite)?;
        root.Children()?.InsertAtTop(&visual)?;
        Ok(Some(Pill { visual, shape, fill }))
    }

    // Places and colours the thumb, hiding it when it has no size.
    fn place(&self, spot: Rect, lit: bool) -> Result<()> {
        self.fill.SetColor(clip::tint(if lit { THUMB_LIT } else { THUMB }))?;
        let shown = spot.w > 0.0 && spot.h > 0.0;
        self.visual.SetIsVisible(shown)?;
        self.visual.SetOffset(Vector3 { X: spot.x, Y: spot.y, Z: 0.0 })?;
        self.visual.SetSize(Vector2 { X: spot.w, Y: spot.h })?;
        self.shape.SetSize(Vector2 { X: spot.w, Y: spot.h })?;
        let bend = spot.w.min(spot.h) / 2.0;
        self.shape.SetCornerRadius(Vector2 { X: bend, Y: bend })
    }

    // Takes the thumb's shape off its parent visual.
    fn remove(&self) {
        if let Ok(home) = self.visual.Parent() {
            if let Ok(children) = home.Children() {
                let _ = children.Remove(&self.visual);
            }
        }
    }
}

// Draws a viewport's thumb again from its kept look, size and edges, adding or removing its shape.
fn redraw(c: &mut Compose, id: NodeId) {
    let Some(mut thumb) = c.kept::<Thumbs>().nodes.remove(&id.index).filter(|thumb| thumb.id == id) else {
        return;
    };
    let drawn = (|| -> Result<()> {
        if thumb.look.bar == Bar::None {
            if let Some(pill) = thumb.pill.take() {
                pill.remove();
            }
        } else if thumb.pill.is_none() {
            thumb.pill = Pill::new(c, id)?;
        }
        match (&thumb.pill, spot(&thumb.look, thumb.size, thumb.edges, c.scale())) {
            (Some(pill), Some(spot)) => pill.place(spot, lit_in(c.serial(), id)),
            _ => Ok(()),
        }
    })();
    if let Err(error) = drawn {
        log::debug!("A scroll bar could not be drawn: {error}");
    }
    c.kept::<Thumbs>().nodes.insert(id.index, thumb);
}

// Sets up a scroll viewport's clip and thumb, leaving the node's visual as it is.
pub(crate) fn make(c: &mut Compose, id: NodeId, content: &Content) -> Option<Visual> {
    let Content::Scroll(look) = content else {
        return None;
    };
    clip::frame(c, id, None);
    let thumb = Thumb { id, look: *look, size: (0.0, 0.0), edges: (0.0, 0.0), pill: None };
    c.kept::<Thumbs>().nodes.insert(id.index, thumb);
    redraw(c, id);
    None
}

// Fits a viewport's clip, end fade and thumb to its new box.
pub(crate) fn dress(c: &mut Compose, id: NodeId, content: &Content, rect: Rect) {
    let Content::Scroll(look) = content else {
        return;
    };
    let physical = if look.axis == Axis::Vertical { rect.h } else { rect.w };
    clip::frame(c, id, faded(look, physical / c.scale().max(f32::MIN_POSITIVE)));
    if let Some(thumb) = c.kept::<Thumbs>().nodes.get_mut(&id.index).filter(|thumb| thumb.id == id) {
        (thumb.look, thumb.size) = (*look, (rect.w, rect.h));
    }
    redraw(c, id);
}

// Draws a viewport's thumb again for a new scale or new devices.
pub(crate) fn restyle(c: &mut Compose, id: NodeId, _scale: f32) {
    redraw(c, id);
}

// Takes the thumb edge values for a viewport itself, telling the canvas it handled them.
pub(crate) fn animate(c: &mut Compose, id: NodeId, property: Property, value: f32, _motion: &Motion) -> bool {
    if !matches!(property, Property::EdgeLeft | Property::EdgeRight) {
        return false;
    }
    if let Some(thumb) = c.kept::<Thumbs>().nodes.get_mut(&id.index).filter(|thumb| thumb.id == id) {
        match property {
            Property::EdgeLeft => thumb.edges.0 = value,
            _ => thumb.edges.1 = value,
        }
    }
    redraw(c, id);
    true
}

// Lets go of a viewport's thumb and clip.
pub(crate) fn discard(c: &mut Compose, id: NodeId) {
    if let Some(pill) = c.kept::<Thumbs>().nodes.remove(&id.index).and_then(|thumb| thumb.pill) {
        pill.remove();
    }
    clip::discard(c, id);
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::event::{Hit, Input};
    use crate::flush::tests::{scene, words};
    use crate::look::{BoxLook, Edges};

    use super::*;

    // ------------ Scroll Tests ------------
    // The rules alone, then viewports in a scene: the eased wheel handed up the tree, clamping, rows, the focused row,
    // sticky children, the edge auto-scroll, the thumb edges the canvas is handed and the thumb under the pointer.

    const LIST: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: false };

    fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    fn list(scene: &mut Scene, look: ScrollLook, tall: f32) -> (NodeId, NodeId) {
        let scroll = scene.add(scene.root(), Content::Scroll(look));
        let content = scene.add(scroll, Content::Group);
        scene.set_rect(scroll, at(0.0, 0.0, 200.0, 300.0));
        scene.set_rect(content, at(0.0, 0.0, 200.0, tall));
        (scroll, content)
    }

    fn lifted(scene: &Scene, id: NodeId) -> f32 {
        scene.value(id, Property::OffsetY, Instant::now())
    }

    #[test]
    fn a_step_eases_toward_the_target_and_snaps_under_half_a_pixel() {
        assert!(near(ease(0.0, 100.0, 70.0, EASE_MS), 100.0 * (1.0 - (-1.0f32).exp())));
        assert!(near(ease(0.0, 100.0, 16.0, EASE_MS), 100.0 * (1.0 - (-16.0f32 / 70.0).exp())));
        assert!(near(ease(300.0, 200.0, 35.0, EASE_MS), 300.0 - 100.0 * (1.0 - (-0.5f32).exp())));
        assert!(near(ease(0.0, 100.0, FLING_MS, FLING_MS), 100.0 * (1.0 - (-1.0f32).exp())));
        assert_eq!(ease(99.6, 100.0, 1.0, EASE_MS), 100.0);
        assert_eq!(ease(0.0, 100.0, 5000.0, EASE_MS), 100.0);
        assert_eq!(ease(40.0, 100.0, -5.0, EASE_MS), 40.0);
        let mut offset = 0.0;
        let mut frames = 0;
        while offset != 100.0 && frames < 200 {
            offset = ease(offset, 100.0, 1000.0 / 165.0, EASE_MS);
            frames += 1;
        }
        assert!(offset == 100.0 && frames > 40 && frames < 80, "{frames}");
        assert_eq!((flung(100.0, 2.0), flung(100.0, -50.0)), (750.0, 100.0 - FASTEST_FLING * FLING_MS));
        assert_eq!((limit(300.0, 1000.0), limit(300.0, 120.0), limit(300.0, 300.4)), (700.0, 0.0, 0.0));
    }

    #[test]
    fn a_row_window_holds_the_viewport_and_two_hundred_px_each_way_and_the_focused_row() {
        let rows = Rows { count: 300, height: 40.0, gap: 6.0 };
        assert_eq!(rows.extent(), 300.0 * 46.0 - 6.0);
        assert_eq!(window(rows, 0.0, 300.0, None), (0, 11));
        assert_eq!(window(rows, 1000.0, 300.0, None), (17, 33));
        assert_eq!(window(rows, 1000.0, 300.0, Some(2)), (2, 33));
        assert_eq!(window(rows, 1000.0, 300.0, Some(90)), (17, 91));
        assert_eq!(window(rows, 1000.0, 300.0, Some(900)), (17, 33));
        assert_eq!(window(rows, 13_500.0, 300.0, None), (289, 300));
        assert_eq!(window(Rows { count: 0, ..rows }, 0.0, 300.0, Some(0)), (0, 0));
        assert_eq!(window(Rows { count: 5, height: 0.0, gap: 0.0 }, 0.0, 300.0, None), (0, 5));
    }

    #[test]
    fn the_thumb_follows_the_offset_and_shows_on_hover_or_always() {
        assert_eq!(thumb(300.0, 1200.0, 0.0, Bar::Hover(6.0), false), (0.0, 0.0));
        assert_eq!(thumb(300.0, 1200.0, 0.0, Bar::Hover(6.0), true), (0.0, 75.0));
        assert_eq!(thumb(300.0, 1200.0, 900.0, Bar::Hover(6.0), true), (225.0, 300.0));
        assert_eq!(thumb(300.0, 1200.0, 450.0, Bar::Always(9.0), false), (112.5, 187.5));
        assert_eq!(thumb(300.0, 300_000.0, 0.0, Bar::Always(9.0), false), (0.0, SHORTEST_THUMB));
        assert_eq!(thumb(300.0, 290.0, 0.0, Bar::Always(9.0), true), (0.0, 0.0));
        assert_eq!(thumb(300.0, 1200.0, 0.0, Bar::None, true), (0.0, 0.0));
        let hover = ScrollLook { bar: Bar::Hover(6.0), ..LIST };
        assert_eq!(spot(&hover, (300.0, 450.0), (0.0, 75.0), 1.5), Some(at(291.0, 0.0, 9.0, 113.0)));
        let always = ScrollLook { bar: Bar::Always(9.0), ..LIST };
        assert_eq!(spot(&always, (200.0, 300.0), (10.0, 85.0), 1.0), Some(at(193.0, 12.0, 5.0, 71.0)));
        assert_eq!(spot(&always, (200.0, 300.0), (0.0, 0.0), 1.0), Some(Rect::default()));
        let side = ScrollLook { axis: Axis::Horizontal, ..hover };
        assert_eq!(spot(&side, (400.0, 60.0), (20.0, 120.0), 1.0), Some(at(20.0, 54.0, 100.0, 6.0)));
        assert_eq!(spot(&ScrollLook { bar: Bar::None, ..LIST }, (1.0, 1.0), (0.0, 1.0), 1.0), None);
    }

    #[test]
    fn only_a_hover_bar_thumb_under_the_point_is_lit() {
        let hover = ScrollLook { bar: Bar::Hover(6.0), ..LIST };
        assert!(on_thumb(&hover, (200.0, 300.0), (10.0, 85.0), (196.0, 40.0)));
        assert!(!on_thumb(&hover, (200.0, 300.0), (10.0, 85.0), (193.0, 40.0)));
        assert!(!on_thumb(&hover, (200.0, 300.0), (10.0, 85.0), (196.0, 90.0)));
        assert!(!on_thumb(&hover, (200.0, 300.0), (0.0, 0.0), (196.0, 0.0)));
        let side = ScrollLook { axis: Axis::Horizontal, ..hover };
        assert!(on_thumb(&side, (400.0, 60.0), (20.0, 120.0), (50.0, 57.0)));
        let always = ScrollLook { bar: Bar::Always(9.0), ..LIST };
        assert!(!on_thumb(&always, (200.0, 300.0), (10.0, 85.0), (196.0, 40.0)));
    }

    #[test]
    fn sticky_nearest_edge_and_fade_follow_css() {
        assert_eq!(stuck(0.0, 0.0, 100.0, 30.0, 600.0), 0.0);
        assert_eq!(stuck(150.0, 0.0, 100.0, 30.0, 600.0), 50.0);
        assert_eq!(stuck(150.0, 8.0, 100.0, 30.0, 600.0), 58.0);
        assert_eq!(stuck(900.0, 0.0, 100.0, 30.0, 600.0), 470.0);
        assert_eq!(shown_at(100.0, 300.0, 50.0, 40.0), 50.0);
        assert_eq!(shown_at(100.0, 300.0, 380.0, 40.0), 120.0);
        assert_eq!(shown_at(100.0, 300.0, 200.0, 40.0), 100.0);
        assert_eq!(shown_at(100.0, 300.0, 600.0, 500.0), 600.0);
        assert_eq!(
            (edge(100.0, 500.0, 120.0), edge(100.0, 500.0, 470.0), edge(100.0, 500.0, 300.0)),
            (-12.0, 12.0, 0.0)
        );
        assert_eq!(
            (edge(100.0, 500.0, 40.0), edge(100.0, 500.0, 145.9), edge(100.0, 500.0, 454.1)),
            (-12.0, -12.0, 12.0)
        );
        let rail = ScrollLook { fade: 12.0, ..LIST };
        let Some(Fill::Linear { angle, stops }) = faded(&rail, 600.0) else {
            panic!("the rail fades at its ends");
        };
        let places: Vec<f32> = stops.iter().map(|(at, _)| *at).collect();
        assert_eq!((angle, places), (180.0, vec![0.0, 0.02, 0.98, 1.0]));
        assert_eq!((stops[0].1.a, stops[1].1.a, stops[3].1.a), (0.0, 1.0, 0.0));
        let Some(Fill::Linear { stops, .. }) = faded(&rail, 10.0) else {
            panic!("a short rail still fades");
        };
        assert_eq!((stops[1].0, stops[2].0), (0.5, 0.5));
        assert!(faded(&LIST, 600.0).is_none() && faded(&rail, 0.0).is_none());
    }

    #[test]
    fn the_wheel_eases_the_content_on_the_pacer_and_settles_at_its_clamped_target() {
        crate::pacer::tests::awake();
        let (mut scene, _) = scene();
        let (scroll, content) = list(&mut scene, LIST, 1000.0);
        let row = scene.add(content, words("row"));
        scene.set_rect(row, at(0.0, 40.0, 200.0, 20.0));
        realise(&mut scene);
        assert!(moving().is_empty());
        assert!(wheel(&mut scene, row, 100.0, 0.0));
        assert_eq!((offset(&scene, scroll), moving()), (0.0, vec![7]));
        let start = view(&scene, scroll).stepped;
        assert!(tick(&mut scene, start + Duration::from_millis(16)));
        let first = 100.0 * (1.0 - (-16.0f32 / 70.0).exp());
        assert!(near(offset(&scene, scroll), first), "{}", offset(&scene, scroll));
        assert!(near(lifted(&scene, content), -first));
        assert!(wheel(&mut scene, content, 900.0, 0.0));
        assert_eq!(view(&scene, scroll).target, 700.0);
        assert!(tick(&mut scene, start + Duration::from_secs(2)));
        assert_eq!((offset(&scene, scroll), lifted(&scene, content)), (700.0, -700.0));
        assert!(moving().is_empty() && !tick(&mut scene, start + Duration::from_secs(3)));
        assert!(!wheel(&mut scene, row, 100.0, 0.0));
        assert!(wheel(&mut scene, row, -50.0, 0.0));
        scene.set_rect(content, at(0.0, 0.0, 200.0, 500.0));
        realise(&mut scene);
        assert_eq!((offset(&scene, scroll), view(&scene, scroll).target), (200.0, 200.0));
        assert_eq!(lifted(&scene, content), -200.0);
        assert!(!wheel(&mut scene, row, 0.0, 40.0));
        assert!(wheel(&mut scene, row, -100.0, 0.0));
        assert_eq!(moving(), vec![7]);
        scene.remove(scroll);
        assert!(!tick(&mut scene, start + Duration::from_secs(4)) && moving().is_empty());
    }

    #[test]
    fn a_wheel_with_no_frame_line_lands_at_once_and_the_wheel_chains_or_is_contained() {
        let (mut scene, _) = scene();
        let (outer, page) = list(&mut scene, LIST, 2000.0);
        let inner = scene.add(page, Content::Scroll(LIST));
        let rows = scene.add(inner, Content::Group);
        scene.set_rect(inner, at(0.0, 100.0, 200.0, 100.0));
        scene.set_rect(rows, at(0.0, 0.0, 200.0, 150.0));
        assert!(wheel(&mut scene, rows, 100.0, 0.0));
        assert_eq!((offset(&scene, inner), offset(&scene, outer)), (50.0, 0.0));
        assert!(moving().is_empty());
        assert!(wheel(&mut scene, rows, 100.0, 0.0));
        assert_eq!((offset(&scene, inner), offset(&scene, outer)), (50.0, 100.0));
        scene.set_content(inner, Content::Scroll(ScrollLook { contain: true, ..LIST }));
        assert!(wheel(&mut scene, rows, 100.0, 0.0));
        assert_eq!(offset(&scene, outer), 100.0);
        let root = scene.root();
        assert!(!wheel(&mut scene, root, 100.0, 0.0));
        scroll_to(&mut scene, outer, 5000.0, false);
        assert_eq!(offset(&scene, outer), 1700.0);
        scroll_to(&mut scene, outer, -20.0, true);
        assert_eq!(offset(&scene, outer), 0.0);
    }

    #[test]
    fn rows_are_raised_once_each_time_their_window_changes_and_a_child_is_scrolled_into_view() {
        let (mut scene, _) = scene();
        let (scroll, content) = list(&mut scene, LIST, 0.0);
        set_rows(&mut scene, scroll, Rows { count: 300, height: 40.0, gap: 6.0 });
        assert_eq!(scene.style(content).size.1, Dim::Px(300.0 * 46.0 - 6.0));
        scene.set_rect(content, at(0.0, 0.0, 200.0, 300.0 * 46.0 - 6.0));
        realise(&mut scene);
        realise(&mut scene);
        assert_eq!(scene.raised(), [Event::Rows { node: scroll, first: 0, last: 11 }]);
        scroll_to(&mut scene, scroll, 1000.0, false);
        realise(&mut scene);
        assert_eq!(scene.raised(), [Event::Rows { node: scroll, first: 17, last: 33 }]);
        assert_eq!(row_rect(&scene, scroll, 20), at(0.0, 920.0, 200.0, 40.0));
        assert_eq!(row_rect(&scene, content, 20), Rect::default());
        let row = scene.add(content, words("row 25"));
        scene.set_rect(row, row_rect(&scene, scroll, 25));
        into_view(&mut scene, scroll, row);
        assert_eq!(offset(&scene, scroll), 1000.0);
        let far = scene.add(content, words("row 60"));
        scene.set_rect(far, row_rect(&scene, scroll, 60));
        into_view(&mut scene, scroll, far);
        assert_eq!(offset(&scene, scroll), 60.0 * 46.0 + 40.0 - 300.0);
        realise(&mut scene);
        assert_eq!(scene.raised(), [Event::Rows { node: scroll, first: 50, last: 66 }]);
        realise(&mut scene);
        assert!(scene.raised().is_empty());
    }

    #[test]
    fn a_hover_bar_shows_while_the_pointer_is_over_its_viewport_even_between_rows() {
        let (mut scene, _) = scene();
        let (scroll, content) = list(&mut scene, LIST, 1200.0);
        let row = scene.add(content, Content::Box(BoxLook::default()));
        scene.set_rect(row, at(0.0, 0.0, 200.0, 40.0));
        scene.set_input(row, Input { hit: Hit::Box, ..Input::default() });
        realise(&mut scene);
        let shown = |scene: &Scene| scene.value(scroll, Property::EdgeRight, Instant::now()) > 0.0;
        assert!(point(&mut scene, Some((100.0, 20.0))) && shown(&scene));
        point(&mut scene, Some((100.0, 150.0)));
        realise(&mut scene);
        assert!(shown(&scene), "a gap between rows is still over the viewport");
        assert!(point(&mut scene, Some((250.0, 150.0))) && !shown(&scene));
        point(&mut scene, Some((100.0, 150.0)));
        let veil = scene.add(scene.root(), Content::Box(BoxLook::default()));
        scene.set_rect(veil, at(0.0, 0.0, 400.0, 400.0));
        realise(&mut scene);
        assert!(!shown(&scene), "a layer over the viewport takes the hover");
    }

    #[test]
    fn a_sticky_child_stays_at_its_top_within_its_parent_and_the_thumb_shows_while_hovered() {
        let (mut scene, _) = scene();
        let (scroll, content) = list(&mut scene, LIST, 1200.0);
        let section = scene.add(content, Content::Group);
        let header = scene.add(section, words("Today"));
        scene.set_rect(section, at(0.0, 100.0, 200.0, 400.0));
        scene.set_rect(header, at(0.0, 0.0, 200.0, 30.0));
        set_sticky(&mut scene, header, 0.0);
        scroll_to(&mut scene, scroll, 250.0, false);
        assert_eq!(lifted(&scene, header), 150.0);
        scroll_to(&mut scene, scroll, 600.0, false);
        assert_eq!(lifted(&scene, header), 370.0);
        scroll_to(&mut scene, scroll, 40.0, false);
        assert_eq!(lifted(&scene, header), 0.0);
        point(&mut scene, Some((100.0, 50.0)));
        realise(&mut scene);
        let value = |property| scene.value(scroll, property, Instant::now());
        assert_eq!((value(Property::EdgeLeft), value(Property::EdgeRight)), (10.0, 85.0));
        assert!(point(&mut scene, Some((197.0, 50.0))) && view(&scene, scroll).lit);
        assert!(!point(&mut scene, Some((197.0, 50.0))) && point(&mut scene, Some((100.0, 50.0))));
        assert!(!view(&scene, scroll).lit && point(&mut scene, None));
        scene.arrange(1.0);
        assert!(scene.reveal(Instant::now()).is_empty() && scene.sound());
        realise(&mut scene);
        assert_eq!(scene.value(scroll, Property::EdgeRight, Instant::now()), 0.0);
        scene.remove(section);
        realise(&mut scene);
        assert!(read(&scene, |book| book.stickies.is_empty()));
    }

    #[test]
    fn a_drag_near_an_edge_scrolls_twelve_px_a_move_from_the_viewports_place_in_the_window() {
        let (mut scene, _) = scene();
        let (scroll, _) = list(&mut scene, ScrollLook { bar: Bar::None, ..LIST }, 1000.0);
        scene.set_rect(scroll, at(0.0, 80.0, 60.0, 400.0));
        scene.set_style(
            scroll,
            crate::look::Style { padding: Edges { bottom: 12.0, ..Edges::all(12.0) }, ..Default::default() },
        );
        edge_scroll(&mut scene, scroll, 470.0);
        edge_scroll(&mut scene, scroll, 470.0);
        assert_eq!(offset(&scene, scroll), 24.0);
        edge_scroll(&mut scene, scroll, 300.0);
        edge_scroll(&mut scene, scroll, 100.0);
        assert_eq!(offset(&scene, scroll), 12.0);
        scroll_to(&mut scene, scroll, 900.0, false);
        assert_eq!(offset(&scene, scroll), 612.0);
        edge_scroll(&mut scene, scroll, 479.0);
        assert_eq!(offset(&scene, scroll), 612.0);
    }
}
