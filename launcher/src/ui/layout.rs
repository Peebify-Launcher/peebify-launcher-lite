// ------------ Layout ------------
// Flex and grid layout of a window's nodes with taffy, behind the kit's own style types: text as a measured leaf,
// positions rounded in physical px, and the size of watched nodes raised after each run.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use taffy::{
    AlignContent, AlignItems, AvailableSpace, Dimension, FlexDirection, FlexWrap, GridPlacement, GridTemplateComponent,
    GridTemplateRepetition, Layout, LengthPercentage, LengthPercentageAuto, Line, MaxTrackSizingFunction as Most,
    MinMax, MinTrackSizingFunction as Least, Overflow, Point, RepetitionCount, Size, TaffyTree, TrackSizingFunction,
};

use crate::event::Event;
use crate::look::{Align, Columns, Content, Dim, Direction, Display, Edges, Position, Style, PLAIN};
use crate::motion;
use crate::runs::Trim;
use crate::scene::{found, Dirty, NodeId, Property, Scene};
use crate::scroll::{Axis, Bar, ScrollLook};
use crate::spring::Motion;
use crate::text::{LineHeight, Measured, Text, TextLook};
use crate::Rect;

const KEPT_WIDTHS: usize = 8;
const SLACK: f32 = 0.01;
const STALE_RUNS: u64 = 4;
const GUTTER_PASSES: usize = 3;
const FIELD_LEADING: f32 = 1.5;

type Ruler<'a> = dyn FnMut(&TextLook, f32) -> Measured + 'a;

// ------------ The Run ------------
// The first step of every flush: marked nodes are copied into the taffy tree and the roots holding them laid again.
// What moved is written back as laid rectangles in physical px, watched sizes raised and glides asked for.

// Lays out the scene's marked nodes with the text service as ruler and tells whether anything was laid.
pub(crate) fn run(scene: &mut Scene, size: (f32, f32), text: &mut Text) -> bool {
    lay(scene, size, motion::reduced(), &mut |look, scale| text.measure(look, scale))
}

// Lays out the scene through its record with the given ruler, returning false when the records are busy.
fn lay(scene: &mut Scene, size: (f32, f32), reduced: bool, ruler: &mut Ruler<'_>) -> bool {
    RECORDS
        .try_with(|records| {
            let Ok(mut records) = records.try_borrow_mut() else {
                return false;
            };
            let size = (clean(size.0).max(0.0), clean(size.1).max(0.0));
            records.record(scene.serial).is_some_and(|record| record.run(scene, size, reduced, ruler))
        })
        .unwrap_or(false)
}

// ------------ The Pixel Grid ------------
// A box's laid size comes from its two edges rounded apart, so at a fractional scale it depends on where it sits.
// A box centred from its own laid size must sit on the pixel grid, or size and place feed each other for ever.

// Snaps a CSS px position onto the physical pixel grid, leaving it alone when the scale is unusable.
pub fn on_pixels(at: f32, scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 && at.is_finite() {
        (at * scale).round() / scale
    } else {
        at
    }
}

// ------------ Per-Scene Records ------------
// Per scene on the UI thread: the taffy tree, an entry per node in layout, the roots in tree order and the scale.
// A record no flush asked for in a while belongs to a closed window and is dropped.

#[derive(Default)]
struct Records {
    runs: u64,
    kept: Vec<Record>,
}

thread_local! {
    static RECORDS: RefCell<Records> = RefCell::new(Records::default());
}

struct Record {
    serial: u32,
    used: u64,
    scale: f32,
    tree: TaffyTree<NodeId>,
    entries: HashMap<NodeId, Entry>,
    roots: Vec<Root>,
}

#[derive(Clone, Copy)]
struct Root {
    id: NodeId,
    area: Option<(f32, f32)>,
    origin: (f32, f32),
}

struct Entry {
    twin: taffy::NodeId,
    kids: Vec<NodeId>,
    placed: Option<Placed>,
    watched: bool,
    veiled: Option<f32>,
    words: Option<Words>,
    bar: Option<(Axis, f32)>,
    reserved: bool,
}

#[derive(Clone, Copy, PartialEq)]
struct Placed {
    local: (f32, f32),
    corner: (f32, f32),
    size: (f32, f32),
    laid: Rect,
}

struct Step {
    id: NodeId,
    corner: (f32, f32),
    base: (f32, f32),
}

struct Turn<'a> {
    touched: &'a HashSet<NodeId>,
    rescaled: bool,
    reduced: bool,
}

impl Records {
    // Returns the scene's record, making one if needed and dropping records no flush has asked for lately.
    fn record(&mut self, serial: u32) -> Option<&mut Record> {
        self.runs += 1;
        let (runs, span) = (self.runs, STALE_RUNS * (self.kept.len() as u64 + 1));
        self.kept.retain(|record| record.serial == serial || runs - record.used <= span);
        if self.kept.iter().all(|record| record.serial != serial) {
            self.kept.push(Record::new(serial));
        }
        let record = self.kept.iter_mut().find(|record| record.serial == serial)?;
        record.used = runs;
        Some(record)
    }
}

// Returns the value, or zero when it is not a finite number.
fn clean(value: f32) -> f32 {
    Some(value).filter(|value| value.is_finite()).unwrap_or(0.0)
}

// Returns every node of the scene whose layout was marked.
fn marked(scene: &Scene) -> Vec<NodeId> {
    let marked = |(index, slot): (usize, &crate::scene::Slot)| {
        let node = slot.node.as_ref()?;
        node.dirty.contains(Dirty::LAYOUT).then_some(NodeId { index: index as u32, generation: slot.generation })
    };
    scene.slots.iter().enumerate().filter_map(marked).collect()
}

// Returns how many ancestors a node has.
fn depth(scene: &Scene, id: NodeId) -> usize {
    std::iter::successors(scene.parent(id), |parent| scene.parent(*parent)).count()
}

// Returns the area a layout root is laid against: its parent's rectangle, or else the window.
fn area(scene: &Scene, id: NodeId, size: (f32, f32)) -> (f32, f32) {
    match scene.parent(id) {
        Some(parent) if parent != scene.root() => {
            scene.node(parent).map_or(size, |node| (clean(node.rect.w).max(0.0), clean(node.rect.h).max(0.0)))
        }
        _ => size,
    }
}

// Returns a node's absolute origin by adding up the rectangles of all its ancestors.
fn origin(scene: &Scene, id: NodeId) -> (f32, f32) {
    let own = |parent| scene.node(parent).map_or(Rect::default(), |node| node.laid.unwrap_or(node.rect));
    let chain = std::iter::successors(scene.parent(id), |parent| scene.parent(*parent));
    chain.map(own).fold((0.0, 0.0), |(x, y), rect| (x + rect.x, y + rect.y))
}

// ------------ Syncing The Twins ------------
// A node takes part once its style is not plain, and a plain text does too when its parent takes part, as CSS text.
// A node that leaves layout gets its own rectangle, its own wrap and its opacity back.

impl Record {
    // Makes an empty record for a scene with a taffy tree that does no rounding of its own.
    fn new(serial: u32) -> Record {
        let mut tree = TaffyTree::new();
        tree.disable_rounding();
        Record { serial, used: 0, scale: 0.0, tree, entries: HashMap::new(), roots: Vec::new() }
    }

    // Syncs marked nodes into the tree, lays the roots that need it, and tells whether any were laid.
    fn run(&mut self, scene: &mut Scene, size: (f32, f32), reduced: bool, ruler: &mut Ruler<'_>) -> bool {
        let scale = if scene.scale.is_finite() && scene.scale > 0.0 { scene.scale } else { 1.0 };
        let rescaled = self.scale != scale;
        if rescaled {
            self.rescale(scale);
        }
        let dirty = marked(scene);
        if !dirty.is_empty() {
            self.prune(scene);
        }
        let (mut flipped, mut adopting) = (false, dirty.clone());
        for &id in &dirty {
            if self.restyle(scene, id) {
                flipped = true;
                adopting.extend(scene.parent(id));
            }
        }
        for &id in &adopting {
            self.adopt(scene, id);
        }
        if flipped {
            self.find_roots(scene);
        }
        let mut touched = self.touched(scene, &adopting);
        let mut laid = false;
        for at in 0..self.roots.len() {
            let root = self.roots[at];
            let (area, origin) = (area(scene, root.id, size), origin(scene, root.id));
            let stale = rescaled || root.area != Some(area) || touched.contains(&root.id);
            if stale {
                self.compute(root.id, area, ruler);
                let mut took = HashSet::new();
                for _ in 0..GUTTER_PASSES {
                    let flipped = self.gutters(scene, root.id, &mut took);
                    if flipped.is_empty() {
                        break;
                    }
                    touched.extend(self.touched(scene, &flipped));
                    self.compute(root.id, area, ruler);
                }
            }
            if stale || origin != root.origin {
                let turn = Turn { touched: &touched, rescaled, reduced };
                self.place(scene, root.id, origin, &turn, ruler);
                laid = true;
            }
            self.roots[at] = Root { area: Some(area), origin, ..root };
        }
        for id in dirty {
            scene.clear_dirty(id, Dirty::LAYOUT);
        }
        laid
    }

    // Switches the record to a new scale, forgetting every text measure so texts are measured again.
    fn rescale(&mut self, scale: f32) {
        self.scale = scale;
        for entry in self.entries.values_mut() {
            if let Some(words) = entry.words.as_mut() {
                words.forget();
                let _ = self.tree.mark_dirty(entry.twin);
            }
        }
    }

    // Drops the entries and roots of nodes that are gone from the scene.
    fn prune(&mut self, scene: &Scene) {
        let gone: Vec<NodeId> = self.entries.keys().filter(|id| scene.node(**id).is_none()).copied().collect();
        for id in gone {
            if let Some(entry) = self.entries.remove(&id) {
                let _ = self.tree.remove(entry.twin);
            }
        }
        let entries = &self.entries;
        self.roots.retain(|root| entries.contains_key(&root.id));
    }

    // Copies a node's style and text into its twin, and tells whether the node joined or left layout.
    fn restyle(&mut self, scene: &mut Scene, id: NodeId) -> bool {
        let Some(node) = scene.node(id) else {
            return false;
        };
        let inline = node.style == PLAIN && matches!(node.content, Content::Text(_)) && in_flow(scene, id);
        if node.style == PLAIN && !inline {
            return self.leave(scene, id);
        }
        let inline_style = Style { position: Position::Relative, ..PLAIN.clone() };
        let mut shape = twin(if inline { &inline_style } else { &node.style }, &node.content);
        let look = if let Content::Text(look) = &node.content { Some(look) } else { None };
        let bar = bar_of(&node.content);
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.bar = bar;
            entry.reserved &= bar.is_some();
            reserve(&mut shape, bar, entry.reserved);
            let _ = self.tree.set_style(entry.twin, shape);
            if let (Some(words), Some(look)) = (entry.words.as_mut(), look) {
                if !words.holds(look) {
                    *words = Words::new(look.clone());
                }
            }
            return false;
        }
        let made = if look.is_some() { self.tree.new_leaf_with_context(shape, id) } else { self.tree.new_leaf(shape) };
        let Ok(twin) = made else {
            return false;
        };
        let words = look.map(|look| Words::new(look.clone()));
        let entry =
            Entry { twin, kids: Vec::new(), placed: None, watched: false, veiled: None, words, bar, reserved: false };
        self.entries.insert(id, entry);
        true
    }

    // Takes a node out of layout, giving back its opacity, wrap and rectangle, and tells if it was in.
    fn leave(&mut self, scene: &mut Scene, id: NodeId) -> bool {
        let Some(entry) = self.entries.remove(&id) else {
            return false;
        };
        let _ = self.tree.remove(entry.twin);
        if let Some(kept) = entry.veiled {
            scene.set(id, Property::Opacity, kept);
        }
        if let Some(words) = &entry.words {
            rewrap(scene, id, words.own.wrap);
        }
        unlay(scene, id);
        self.roots.retain(|root| root.id != id);
        true
    }

    // Sets a twin's children to the node's children that take part in layout, when they changed.
    fn adopt(&mut self, scene: &Scene, id: NodeId) {
        let entries = &self.entries;
        let Some(entry) = entries.get(&id) else {
            return;
        };
        let kids: Vec<NodeId> = scene.children(id).iter().filter(|kid| entries.contains_key(kid)).copied().collect();
        if kids == entry.kids {
            return;
        }
        let twins: Vec<taffy::NodeId> = kids.iter().filter_map(|kid| entries.get(kid)).map(|kid| kid.twin).collect();
        let _ = self.tree.set_children(entry.twin, &twins);
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.kids = kids;
        }
    }

    // Finds the layout roots again, ordered by depth, keeping what was known about roots that stay.
    fn find_roots(&mut self, scene: &Scene) {
        let entries = &self.entries;
        let outside = |id: &&NodeId| scene.parent(**id).is_none_or(|parent| !entries.contains_key(&parent));
        let mut found: Vec<(usize, NodeId)> =
            entries.keys().filter(outside).map(|id| (depth(scene, *id), *id)).collect();
        found.sort_by_key(|(depth, id)| (*depth, id.index));
        let kept = std::mem::take(&mut self.roots);
        let root = |id: NodeId| Root { id, area: None, origin: (0.0, 0.0) };
        self.roots = found
            .into_iter()
            .map(|(_, id)| kept.iter().find(|known| known.id == id).copied().unwrap_or(root(id)))
            .collect();
    }

    // Returns the given nodes and their ancestors in layout, so the roots above them are laid again.
    fn touched(&self, scene: &Scene, from: &[NodeId]) -> HashSet<NodeId> {
        let mut touched = HashSet::new();
        for &id in from {
            for node in std::iter::successors(Some(id), |node| scene.parent(*node)) {
                if !self.entries.contains_key(&node) || !touched.insert(node) {
                    break;
                }
            }
        }
        touched
    }
}

// Clears a node's laid rectangle so it is drawn from its own rectangle again.
fn unlay(scene: &mut Scene, id: NodeId) {
    if let Some(node) = found(&mut scene.slots, id).filter(|node| node.laid.is_some()) {
        (node.laid, node.dirty) = (None, node.dirty | Dirty::PAINT);
        scene.touch();
    }
}

// Writes a wrap width into a text node's look and marks it for repaint when it changed.
fn rewrap(scene: &mut Scene, id: NodeId, wrap: Option<f32>) {
    let Some(node) = found(&mut scene.slots, id) else {
        return;
    };
    if let Content::Text(look) = &mut node.content {
        if look.wrap != wrap {
            look.wrap = wrap;
            node.drawn = None;
            node.dirty |= Dirty::PAINT;
            scene.touch();
        }
    }
}

// ------------ Placing ------------
// A root is laid against the window, or the rectangle of the outside node that holds it.
// Corners are rounded in physical px from absolute positions so the flush's own rounding lands on the same pixels.

impl Record {
    // Computes the layout under a root against its area, measuring text leaves through the ruler.
    fn compute(&mut self, id: NodeId, area: (f32, f32), ruler: &mut Ruler<'_>) {
        let Record { tree, entries, scale, .. } = self;
        let Some(twin) = entries.get(&id).map(|entry| entry.twin) else {
            return;
        };
        let space = Size { width: AvailableSpace::Definite(area.0), height: AvailableSpace::Definite(area.1) };
        let scale = *scale;
        let _ = tree.compute_layout_with_measure(twin, space, |inputs, _, context, style| {
            let mut words = context.and_then(|id| entries.get_mut(&*id)).and_then(|entry| entry.words.as_mut());
            let mut out = taffy::compute_leaf_layout(
                inputs,
                style,
                |_, _| 0.0,
                |known, available| match words.as_mut() {
                    Some(words) => words.fit(known, available, scale, &mut *ruler),
                    None => Size::ZERO,
                },
            );
            if let Some(words) = words {
                out.baselines.first = Some(words.natural(scale, &mut *ruler).baseline);
            }
            out
        });
    }

    // Walks a laid root and writes each node's place back to the scene, hiding nodes that are not displayed.
    fn place(&mut self, scene: &mut Scene, root: NodeId, origin: (f32, f32), turn: &Turn, ruler: &mut Ruler<'_>) {
        let mut walk = vec![Step { id: root, corner: origin, base: origin }];
        while let Some(step) = walk.pop() {
            let Some(twin) = self.entries.get(&step.id).map(|entry| entry.twin) else {
                continue;
            };
            let Ok(layout) = self.tree.layout(twin).copied() else {
                continue;
            };
            if scene.style(step.id).display == Display::None {
                self.conceal(scene, step.id);
                continue;
            }
            walk.extend(self.settle(scene, &step, &layout, turn, ruler));
        }
    }

    // Writes one node's laid rectangle, size event, wrap and glide, and returns the children to walk.
    fn settle(
        &mut self,
        scene: &mut Scene,
        step: &Step,
        layout: &Layout,
        turn: &Turn,
        ruler: &mut Ruler<'_>,
    ) -> Vec<Step> {
        let (scale, id) = (self.scale, step.id);
        let corner = (step.corner.0 + layout.location.x, step.corner.1 + layout.location.y);
        let size = (layout.size.width, layout.size.height);
        let snap = |v: f32| (v + 1e-3).round();
        let (left, top) = (snap(corner.0 * scale), snap(corner.1 * scale));
        let (right, bottom) = (snap((corner.0 + size.0) * scale), snap((corner.1 + size.1) * scale));
        let base = (left / scale, top / scale);
        scene.set_exact(id, Rect { x: corner.0 - base.0, y: corner.1 - base.1, w: size.0, h: size.1 });
        let (x, y) = (base.0 - step.base.0, base.1 - step.base.1);
        let laid = Rect { x, y, w: (right - left) / scale, h: (bottom - top) / scale };
        let placed = Placed { local: (layout.location.x, layout.location.y), corner, size, laid };
        let (watched, glide) = (scene.watched(id), scene.style(id).glide);
        let Some(entry) = self.entries.get_mut(&id) else {
            return Vec::new();
        };
        if let Some(kept) = entry.veiled.take() {
            scene.set(id, Property::Opacity, kept);
        }
        let before = entry.placed.replace(placed);
        let resized = before.map(|before| before.laid) != Some(laid);
        if resized {
            scene.set_laid(id, laid);
        }
        if watched && (resized || !entry.watched) {
            scene.raise(Event::Sized { node: id, rect: laid });
        }
        entry.watched = watched;
        if let Some(words) = entry.words.as_mut() {
            let wrap = words.wanted(size.0 - layout.padding.left - layout.padding.right, scale, ruler);
            if words.left != wrap {
                words.left = wrap;
                rewrap(scene, id, wrap);
            }
        }
        if let (Some(motion), Some(before), false) = (glide, before, turn.rescaled) {
            let shift = (before.local.0 - placed.local.0, before.local.1 - placed.local.1);
            glide_from(scene, id, shift, motion, turn.reduced);
        }
        if !(turn.rescaled || turn.touched.contains(&id) || before != Some(placed)) {
            return Vec::new();
        }
        entry.kids.iter().rev().map(|&kid| Step { id: kid, corner, base }).collect()
    }

    // Hides a node that is not displayed by fading it to zero and clears the laid rectangles under it.
    fn conceal(&mut self, scene: &mut Scene, id: NodeId) {
        if let Some(entry) = self.entries.get_mut(&id) {
            if entry.veiled.is_none() {
                entry.veiled = Some(scene.node(id).map_or(1.0, |node| node.opacity.rest));
                scene.set(id, Property::Opacity, 0.0);
            }
        }
        let mut walk = vec![id];
        while let Some(at) = walk.pop() {
            let Some(entry) = self.entries.get_mut(&at) else {
                continue;
            };
            if entry.placed.take().is_some() {
                unlay(scene, at);
            }
            walk.extend(entry.kids.iter().copied());
        }
    }
}

// ------------ Scrollbar Gutters ------------
// A viewport with a bar keeps a gutter free while its content overflows, as a classic CSS scrollbar does.
// When that changes the root is laid again, so the content wraps to the room it really has.

impl Record {
    // Flips the bar gutter of each viewport under a root whose overflow changed, and returns them.
    fn gutters(&mut self, scene: &Scene, root: NodeId, took: &mut HashSet<NodeId>) -> Vec<NodeId> {
        let mut flipped = Vec::new();
        let mut walk = vec![root];
        while let Some(id) = walk.pop() {
            let Some(entry) = self.entries.get(&id) else {
                continue;
            };
            walk.extend(entry.kids.iter().copied());
            let Some((axis, _)) = entry.bar else {
                continue;
            };
            let content = entry.kids.first().and_then(|kid| self.entries.get(kid));
            let (Ok(frame), Some(Ok(inner))) =
                (self.tree.layout(entry.twin), content.map(|content| self.tree.layout(content.twin)))
            else {
                continue;
            };
            let listed = crate::scroll::listed(scene, id);
            let (viewport, extent) = match axis {
                Axis::Vertical => {
                    (frame.size.height, inner.location.y + inner.size.height.max(listed) + frame.padding.bottom)
                }
                Axis::Horizontal => {
                    (frame.size.width, inner.location.x + inner.size.width.max(listed) + frame.padding.right)
                }
            };
            let spills = crate::scroll::spills(viewport, extent);
            if spills != entry.reserved && (spills || !took.contains(&id)) {
                flipped.push(id);
            }
        }
        for &id in &flipped {
            let Some(entry) = self.entries.get_mut(&id) else {
                continue;
            };
            entry.reserved = !entry.reserved;
            if entry.reserved {
                took.insert(id);
            }
            let Ok(mut shape) = self.tree.style(entry.twin).cloned() else {
                continue;
            };
            reserve(&mut shape, entry.bar, entry.reserved);
            let _ = self.tree.set_style(entry.twin, shape);
        }
        flipped
    }
}

// Returns the axis and thickness of a scroll viewport's bar, or nothing when it has none.
fn bar_of(content: &Content) -> Option<(Axis, f32)> {
    match content {
        Content::Scroll(ScrollLook { axis, bar: Bar::Hover(thick) | Bar::Always(thick), .. }) => {
            Some((*axis, clean(*thick).max(0.0)))
        }
        _ => None,
    }
}

// Sets a viewport twin's overflow and scrollbar width so the gutter is kept only while reserved.
fn reserve(shape: &mut taffy::Style, bar: Option<(Axis, f32)>, reserved: bool) {
    let Some((axis, thick)) = bar else {
        return;
    };
    shape.overflow = Point { x: Overflow::Hidden, y: Overflow::Hidden };
    shape.scrollbar_width = 0.0;
    if !reserved {
        return;
    }
    shape.scrollbar_width = thick;
    match axis {
        Axis::Vertical => shape.overflow.y = Overflow::Scroll,
        Axis::Horizontal => shape.overflow.x = Overflow::Scroll,
    }
}

// ------------ Text As A Measured Leaf ------------
// A text twin is measured from the view's own look, cached by width, at the record's scale.
// The room layout gives is written into the look's wrap, since text draws from its look alone.

struct Words {
    own: TextLook,
    left: Option<f32>,
    natural: Option<Measured>,
    widths: Vec<(u32, Measured)>,
}

impl Words {
    // Makes the text measure for a look, starting from the look's own wrap.
    fn new(own: TextLook) -> Words {
        Words { left: own.wrap, own, natural: None, widths: Vec::new() }
    }

    // Tells whether a look is the one this measure holds, apart from the wrap layout wrote into it.
    fn holds(&self, look: &TextLook) -> bool {
        look.wrap == self.left && *look == TextLook { wrap: self.left, ..self.own.clone() }
    }

    // Forgets every cached measure of the text.
    fn forget(&mut self) {
        self.natural = None;
        self.widths.clear();
    }

    // Tells whether the text may wrap onto more lines when given less room.
    fn wraps(&self) -> bool {
        self.own.wrap.is_some() || matches!(self.own.trim, Trim::Lines(_))
    }

    // Returns the text's natural measure, measuring it once and keeping it.
    fn natural(&mut self, scale: f32, ruler: &mut Ruler<'_>) -> Measured {
        *self.natural.get_or_insert_with(|| ruler(&self.own, scale))
    }

    // Returns the text's measure at a width, from the cache when it was measured there before.
    fn at(&mut self, width: f32, scale: f32, ruler: &mut Ruler<'_>) -> Measured {
        let natural = self.natural(scale, ruler);
        if !self.wraps() || width >= natural.width - SLACK {
            return natural;
        }
        let key = width.to_bits();
        if let Some((_, kept)) = self.widths.iter().find(|(at, _)| *at == key) {
            return *kept;
        }
        let measured = ruler(&TextLook { wrap: Some(width.max(0.0)), ..self.own.clone() }, scale);
        if self.widths.len() >= KEPT_WIDTHS {
            self.widths.remove(0);
        }
        self.widths.push((key, measured));
        measured
    }

    // Returns the size taffy should give the text leaf for the known sizes and available space.
    fn fit(
        &mut self,
        known: Size<Option<f32>>,
        available: Size<AvailableSpace>,
        scale: f32,
        ruler: &mut Ruler<'_>,
    ) -> Size<f32> {
        let natural = self.natural(scale, ruler);
        let least = if self.wraps() { natural.min_width.min(natural.width) } else { natural.width };
        let width = match (known.width, available.width) {
            (Some(width), _) => width,
            (None, AvailableSpace::MinContent) => least,
            (None, AvailableSpace::MaxContent) => natural.width,
            (None, AvailableSpace::Definite(room)) => natural.width.min(room.max(least)),
        };
        let height = known.height.unwrap_or_else(|| self.at(width, scale, ruler).height);
        Size { width, height }
    }

    // Returns the wrap width the text should be drawn at for the room layout gave it.
    fn wanted(&mut self, width: f32, scale: f32, ruler: &mut Ruler<'_>) -> Option<f32> {
        let natural = self.natural(scale, ruler);
        let shrinks = self.wraps() || self.own.trim == Trim::Ellipsis;
        let narrower = shrinks && width < natural.width - SLACK;
        let room = natural.lines <= 1 || self.own.wrap.is_none_or(|wrap| width <= wrap);
        let wider = self.own.centered && width > natural.width + SLACK && room;
        let fitted = self.own.centered && self.own.wrap.is_some_and(|wrap| width < wrap - SLACK);
        (narrower || wider || fitted).then_some(width.max(0.0)).or(self.own.wrap)
    }
}

// ------------ Glide ------------
// A node with a glide that layout moved is shown where it was and moves to its new place: its offsets jump by the
// distance it moved and then go back to where the view wants them on the glide's motion. Reduced motion lands it.

// Shows a moved node where it was and glides its offsets back to their aim, unless motion is reduced.
fn glide_from(scene: &mut Scene, id: NodeId, shift: (f32, f32), glide: Motion, reduced: bool) {
    if motion::calmed(Property::OffsetX, glide, reduced) == Motion::Instant {
        return;
    }
    let now = crate::clock::now();
    let mut to = Vec::new();
    for (property, by) in [(Property::OffsetX, shift.0), (Property::OffsetY, shift.1)] {
        if by == 0.0 {
            continue;
        }
        let (aim, from) = (aim(scene, id, property), scene.value(id, property, now) + by);
        scene.set(id, property, from);
        to.push((property, aim));
    }
    if !to.is_empty() {
        scene.ask(id, &to, glide, Duration::ZERO, reduced);
    }
}

// Returns where an offset property is heading: its last asked value, or its resting value.
fn aim(scene: &Scene, id: NodeId, property: Property) -> f32 {
    let Some(node) = scene.node(id) else {
        return 0.0;
    };
    let asked = |asked: &crate::scene::Asked| asked.to.iter().find(|(kept, _)| *kept == property).map(|(_, to)| *to);
    let rest = match property {
        Property::OffsetY => node.lift.rest,
        other => node.moved.iter().find(|(kept, _)| *kept == other).map_or(0.0, |(_, driven)| driven.rest),
    };
    node.asked.iter().rev().find_map(asked).unwrap_or(rest)
}

// ------------ Styles In Taffy's Terms ------------
// Every node in layout is positioned, so an absolute node is always placed in its own parent.
// Percentages are CSS percentages, and a scroll viewport or trimmed text may shrink below its content.

// Tells whether a node's parent takes part in layout.
fn in_flow(scene: &Scene, id: NodeId) -> bool {
    scene.parent(id).is_some_and(|parent| *scene.style(parent) != PLAIN)
}

// Turns the kit's style and content into taffy's style for the node's twin.
fn twin(style: &Style, content: &Content) -> taffy::Style {
    let hidden =
        matches!(content, Content::Scroll(_)) || matches!(content, Content::Text(look) if look.trim != Trim::None);
    let overflow = if hidden { Overflow::Hidden } else { Overflow::Visible };
    let span = if style.span > 1 { GridPlacement::Span(style.span) } else { GridPlacement::Auto };
    let least = match content {
        Content::Field(look) if style.size.1 == Dim::Auto && style.min.1 == Dim::Auto => {
            let times = if let LineHeight::Times(times) = look.text.line_height { times } else { FIELD_LEADING };
            LengthPercentageAuto::length(clean(look.text.font.size * times).max(0.0))
        }
        _ => spaced(style.min.1),
    };
    taffy::Style {
        display: match style.display {
            Display::Flex => taffy::Display::Flex,
            Display::Grid => taffy::Display::Grid,
            Display::None => taffy::Display::None,
        },
        position: match style.position {
            Position::Relative => taffy::Position::Relative,
            Position::Absolute => taffy::Position::Absolute,
        },
        overflow: Point { x: overflow, y: overflow },
        inset: edges(style.inset, spaced),
        size: Size { width: sized(style.size.0), height: sized(style.size.1) },
        min_size: Size { width: spaced(style.min.0), height: least },
        max_size: Size { width: spaced(style.max.0), height: spaced(style.max.1) },
        aspect_ratio: style.aspect.filter(|ratio| ratio.is_finite() && *ratio > 0.0),
        margin: edges(style.margin, spaced),
        padding: edges(style.padding, |px| LengthPercentage::length(clean(px).max(0.0))),
        flex_direction: match style.direction {
            Direction::Row => FlexDirection::Row,
            Direction::Column => FlexDirection::Column,
        },
        flex_wrap: if style.wrap { FlexWrap::Wrap } else { FlexWrap::NoWrap },
        gap: Size {
            width: LengthPercentage::length(clean(style.gap.0).max(0.0)),
            height: LengthPercentage::length(clean(style.gap.1).max(0.0)),
        },
        align_items: items(style.align),
        align_content: lines(style.align),
        align_self: style.align_self.map(items),
        justify_content: spread(style.justify),
        flex_grow: clean(style.grow).max(0.0),
        flex_shrink: clean(style.shrink).max(0.0),
        flex_basis: sized(style.basis),
        grid_template_columns: tracks(&style.columns),
        grid_column: Line { start: span, end: GridPlacement::Auto },
        ..taffy::Style::DEFAULT
    }
}

// Maps each of four edges through a function into taffy's rectangle.
fn edges<T: Copy, U>(edges: Edges<T>, each: impl Fn(T) -> U) -> taffy::Rect<U> {
    taffy::Rect { left: each(edges.left), right: each(edges.right), top: each(edges.top), bottom: each(edges.bottom) }
}

// Turns a dimension into taffy's length, percent or auto for margins, insets and limits.
fn spaced(dim: Dim) -> LengthPercentageAuto {
    match dim {
        Dim::Auto => LengthPercentageAuto::auto(),
        Dim::Px(px) => LengthPercentageAuto::length(clean(px)),
        Dim::Pct(pct) => LengthPercentageAuto::percent(clean(pct) / 100.0),
    }
}

// Turns a dimension into taffy's size, never negative.
fn sized(dim: Dim) -> Dimension {
    match dim {
        Dim::Auto => Dimension::auto(),
        Dim::Px(px) => Dimension::length(clean(px).max(0.0)),
        Dim::Pct(pct) => Dimension::percent(clean(pct).max(0.0) / 100.0),
    }
}

// Turns a dimension into a fixed grid track, or an auto one.
fn track(dim: Dim) -> TrackSizingFunction {
    let part = |value: f32| clean(value).max(0.0);
    match dim {
        Dim::Auto => MinMax { min: Least::auto(), max: Most::auto() },
        Dim::Px(px) => MinMax { min: Least::length(part(px)), max: Most::length(part(px)) },
        Dim::Pct(pct) => MinMax { min: Least::percent(part(pct) / 100.0), max: Most::percent(part(pct) / 100.0) },
    }
}

// Turns the column setting into taffy's grid template, with counted or auto-fill columns sharing the room.
fn tracks(columns: &Columns) -> Vec<GridTemplateComponent<String>> {
    let repeat = |count: RepetitionCount, least: f32| {
        let tracks = vec![MinMax { min: Least::length(least), max: Most::fr(1.0) }];
        vec![GridTemplateComponent::Repeat(GridTemplateRepetition { count, tracks, line_names: Vec::new() })]
    };
    match columns {
        Columns::None => Vec::new(),
        Columns::Count(count) => repeat(RepetitionCount::Count((*count).max(1)), 0.0),
        Columns::Fill { min } => repeat(RepetitionCount::AutoFill, clean(*min).max(1.0)),
        Columns::Fixed(dims) => dims.iter().map(|dim| GridTemplateComponent::Single(track(*dim))).collect(),
    }
}

// Turns an alignment into taffy's cross-axis item alignment, with spacing values falling back to start.
fn items(align: Align) -> AlignItems {
    match align {
        Align::Center => AlignItems::CENTER,
        Align::End => AlignItems::END,
        Align::Stretch => AlignItems::STRETCH,
        Align::Baseline => AlignItems::BASELINE,
        Align::Start | Align::Between | Align::Around | Align::Evenly => AlignItems::START,
    }
}

// Turns an alignment into taffy's alignment of wrapped lines.
fn lines(align: Align) -> AlignContent {
    match align {
        Align::Between => AlignContent::SPACE_BETWEEN,
        Align::Around => AlignContent::SPACE_AROUND,
        Align::Evenly => AlignContent::SPACE_EVENLY,
        Align::Start => AlignContent::START,
        _ => AlignContent::NORMAL,
    }
}

// Turns a justify setting into taffy's main-axis content alignment.
fn spread(justify: Align) -> AlignContent {
    match justify {
        Align::Center => AlignContent::CENTER,
        Align::End => AlignContent::END,
        Align::Stretch => AlignContent::STRETCH,
        Align::Between => AlignContent::SPACE_BETWEEN,
        Align::Around => AlignContent::SPACE_AROUND,
        Align::Evenly => AlignContent::SPACE_EVENLY,
        Align::Start | Align::Baseline => AlignContent::NORMAL,
    }
}

// ------------ Tests ------------
// Layout through the recording canvas and a ruler of 8 px per character and 20 px per line.
// Covers flex and grid, fractional rounding, marked subtrees, raised sizes, wraps, glides, hidden nodes and records.

#[cfg(test)]
mod tests;
