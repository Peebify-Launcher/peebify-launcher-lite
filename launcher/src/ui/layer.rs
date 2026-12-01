// ------------ Layers ------------
// What floats above a window's page (menus, tooltips, dialogs): layers sorted by z, how each is dismissed, and
// where a pop-out goes beside its anchor without leaving the window.

use std::cell::RefCell;

use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use crate::event::{Event, Key, LayerId};
use crate::look::{Content, Display};
use crate::scene::{NodeId, Scene};
use crate::{focus, Rect};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dismiss {
    pub escape: bool,
    pub outside: bool,
    pub viewport: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Place {
    Below(f32),
    Above(f32),
    Left(f32),
    Right(f32),
    Cursor,
}

// ------------ What A Scene Keeps ------------
// Per scene: each open layer with its z, dismissal and the outside nodes that count as inside, like its own button.
// Also the nodes that take Escape first while focused. Removed layers and nodes drop out when the state is taken.

struct Open {
    id: LayerId,
    node: NodeId,
    z: i32,
    dismiss: Dismiss,
    held: Vec<NodeId>,
}

#[derive(Default)]
struct Layers {
    open: Vec<Open>,
    made: u32,
    escapes: Vec<NodeId>,
}

thread_local! {
    static LAYERS: RefCell<Vec<(u32, Layers)>> = const { RefCell::new(Vec::new()) };
}

// Takes the scene's layer state out of the store, dropping layers and nodes that were removed.
fn take(scene: &Scene) -> Layers {
    let mut layers = LAYERS.with(|kept| {
        let mut kept = kept.borrow_mut();
        let at = kept.iter().position(|(serial, _)| *serial == scene.serial);
        at.map(|at| kept.swap_remove(at).1).unwrap_or_default()
    });
    layers.open.retain(|open| scene.node(open.node).is_some());
    layers.escapes.retain(|id| scene.node(*id).is_some());
    for open in &mut layers.open {
        open.held.retain(|id| scene.node(*id).is_some());
    }
    layers
}

// Puts the scene's layer state back into the store after a change.
fn keep(scene: &Scene, layers: Layers) {
    LAYERS.with(|kept| kept.borrow_mut().push((scene.serial, layers)));
}

// Drops the layer state of a closed scene, doing nothing if the store is busy or already gone.
pub(crate) fn forget(serial: u32) {
    let _ = LAYERS.try_with(|kept| {
        if let Ok(mut kept) = kept.try_borrow_mut() {
            kept.retain(|(owner, _)| *owner != serial);
        }
    });
}

// Returns the open layers in the order they are stacked under the root, lowest first.
fn stacked<'a>(scene: &Scene, layers: &'a Layers) -> Vec<&'a Open> {
    let root = scene.root();
    scene.children(root).iter().filter_map(|child| layers.open.iter().find(|open| open.node == *child)).collect()
}

// ------------ Opening And Closing ------------
// A layer is a group under the root, kept among the root's children in z order, with the page's children at z 0.
// A layer opened at a z already used goes above the ones there, and its dismissal may change while it stays open.

// Opens a layer group under the root above any layer at its z, and returns its id and node.
pub fn open_layer(scene: &mut Scene, z: i32, dismiss: Dismiss) -> (LayerId, NodeId) {
    scene.touch();
    let mut layers = take(scene);
    let root = scene.root();
    let z_of = |child: &NodeId| layers.open.iter().find(|open| open.node == *child).map_or(0, |open| open.z);
    let index = scene.children(root).iter().position(|child| z_of(child) > z).unwrap_or(usize::MAX);
    let node = scene.insert(root, index, Content::Group);
    layers.made = layers.made.wrapping_add(1).max(1);
    let id = LayerId(layers.made);
    layers.open.push(Open { id, node, z, dismiss, held: Vec::new() });
    keep(scene, layers);
    (id, node)
}

// Closes a layer and removes its group, doing nothing when it is already closed.
pub fn close_layer(scene: &mut Scene, layer: LayerId) {
    scene.touch();
    let mut layers = take(scene);
    if let Some(at) = layers.open.iter().position(|open| open.id == layer) {
        let closed = layers.open.remove(at);
        scene.remove(closed.node);
    }
    keep(scene, layers);
}

// Makes a node outside the layer count as inside it for outside presses, such as the pop-out's own button.
pub fn hold_inside(scene: &mut Scene, layer: LayerId, node: NodeId) {
    scene.touch();
    let mut layers = take(scene);
    if let Some(open) = layers.open.iter_mut().find(|open| open.id == layer) {
        if !open.held.contains(&node) {
            open.held.push(node);
        }
    }
    keep(scene, layers);
}

// Changes how an open layer is dismissed while it stays open.
pub fn set_dismiss(scene: &mut Scene, layer: LayerId, dismiss: Dismiss) {
    scene.touch();
    let mut layers = take(scene);
    if let Some(open) = layers.open.iter_mut().find(|open| open.id == layer) {
        open.dismiss = dismiss;
    }
    keep(scene, layers);
}

// Sets whether a node takes Escape for itself while it is focused, before any layer sees it.
pub fn hold_escape(scene: &Scene, node: NodeId, on: bool) {
    scene.touch();
    let mut layers = take(scene);
    layers.escapes.retain(|kept| *kept != node);
    if on {
        layers.escapes.push(node);
    }
    keep(scene, layers);
}

// ------------ Dismissal ------------
// Escape goes to the top layer that takes it unless the focused node holds it, and an outside press dismisses one.
// A press still reaches what it lands on, and a scroll dismisses viewport layers except the one holding the scroll.

// Returns the top layer that is dismissed by Escape, or nothing when none takes it.
pub fn escape_top(scene: &Scene) -> Option<LayerId> {
    let layers = take(scene);
    let top = stacked(scene, &layers).into_iter().rev().find(|open| open.dismiss.escape).map(|open| open.id);
    keep(scene, layers);
    top
}

// Raises a dismiss for the top Escape layer on an Escape press, unless the focused node holds Escape.
pub(crate) fn key(scene: &mut Scene, key: &Key) -> bool {
    if !key.down {
        return false;
    }
    focus::keyed(scene, true);
    if key.vk != VK_ESCAPE.0 {
        return false;
    }
    let layers = take(scene);
    let held = focus::focused(scene).is_some_and(|focused| layers.escapes.contains(&focused));
    keep(scene, layers);
    if held {
        return false;
    }
    let Some(top) = escape_top(scene) else {
        return false;
    };
    scene.raise(Event::Dismiss(top));
    true
}

// Raises a dismiss for the top outside layer when a press misses it and every node it holds.
pub(crate) fn pressed_outside(scene: &mut Scene, x: f32, y: f32) -> bool {
    focus::keyed(scene, false);
    let layers = take(scene);
    let top = stacked(scene, &layers).into_iter().rev().find(|open| open.dismiss.outside);
    let missed = top.filter(|open| !std::iter::once(&open.node).chain(&open.held).any(|id| covers(scene, *id, x, y)));
    let missed = missed.map(|open| open.id);
    keep(scene, layers);
    let Some(missed) = missed else {
        return false;
    };
    scene.raise(Event::Dismiss(missed));
    true
}

// Dismisses every viewport layer except the one holding the scrolled node, and tells whether any was.
pub fn viewport_moved(scene: &mut Scene, scrolled: Option<NodeId>) -> bool {
    scene.touch();
    let layers = take(scene);
    let holds = |open: &Open| scrolled.is_some_and(|node| focus::within(scene, node, open.node));
    let moved: Vec<LayerId> = stacked(scene, &layers)
        .into_iter()
        .rev()
        .filter(|open| open.dismiss.viewport && !holds(open))
        .map(|open| open.id)
        .collect();
    keep(scene, layers);
    for id in &moved {
        scene.raise(Event::Dismiss(*id));
    }
    !moved.is_empty()
}

// Tells whether a point falls in the node's transformed box or in any of its displayed children.
fn covers(scene: &Scene, id: NodeId, x: f32, y: f32) -> bool {
    let Some(node) = scene.node(id) else {
        return false;
    };
    if scene.style(id).display == Display::None {
        return false;
    }
    let rect = node.laid.unwrap_or(node.rect);
    if rect.w > 0.0 && rect.h > 0.0 {
        let world = scene.world(id);
        let corners = [(0.0, 0.0), (rect.w, 0.0), (0.0, rect.h), (rect.w, rect.h)]
            .map(|(cx, cy)| (world.M31 + cx * world.M11 + cy * world.M21, world.M32 + cx * world.M12 + cy * world.M22));
        let (left, right) = corners.iter().fold((f32::MAX, f32::MIN), |(lo, hi), (px, _)| (lo.min(*px), hi.max(*px)));
        let (top, bottom) = corners.iter().fold((f32::MAX, f32::MIN), |(lo, hi), (_, py)| (lo.min(*py), hi.max(*py)));
        if x >= left && x < right && y >= top && y < bottom {
            return true;
        }
    }
    scene.children(id).iter().any(|child| covers(scene, *child, x, y))
}

// ------------ Placing Beside An Anchor ------------
// A pop-out goes a gap beside its anchor and flips side when the other side fits or has more room.
// It is then kept edge px inside the window, and the place it ended up at is returned.

// Places a pop-out of the given size beside its anchor inside the window and returns the place used.
pub fn anchor(anchor: Rect, size: (f32, f32), window: (f32, f32), place: Place, edge: f32) -> (Rect, Place) {
    let (w, h) = size;
    let (right, bottom) = (anchor.x + anchor.w, anchor.y + anchor.h);
    let middle_x = anchor.x + (anchor.w - w) / 2.0;
    let middle_y = anchor.y + (anchor.h - h) / 2.0;
    let (x, y, placed) = match place {
        Place::Below(gap) | Place::Above(gap) => {
            let below = matches!(place, Place::Below(_));
            let (y, flipped) = beside(anchor.y, bottom, gap, h, window.1, edge, below);
            (middle_x, y, if below != flipped { Place::Below(gap) } else { Place::Above(gap) })
        }
        Place::Right(gap) | Place::Left(gap) => {
            let rightward = matches!(place, Place::Right(_));
            let (x, flipped) = beside(anchor.x, right, gap, w, window.0, edge, rightward);
            (x, middle_y, if rightward != flipped { Place::Right(gap) } else { Place::Left(gap) })
        }
        Place::Cursor => {
            let (x, _) = beside(anchor.x, right, 0.0, w, window.0, edge, true);
            let (y, _) = beside(anchor.y, bottom, 0.0, h, window.1, edge, true);
            (x, y, Place::Cursor)
        }
    };
    let kept = |at: f32, length: f32, limit: f32| at.min(limit - edge - length).max(edge);
    (Rect { x: kept(x, w, window.0), y: kept(y, h, window.1), w, h }, placed)
}

// Returns where a pop-out starts along one axis beside its anchor and whether it had to flip side.
fn beside(low: f32, high: f32, gap: f32, length: f32, limit: f32, edge: f32, forward: bool) -> (f32, bool) {
    let ahead = limit - edge - high - gap;
    let behind = low - gap - edge;
    let (wanted, other) = if forward { (ahead, behind) } else { (behind, ahead) };
    let flipped = length > wanted && (length <= other || other > wanted);
    let at = if forward != flipped { high + gap } else { low - gap - length };
    (at, flipped)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::flush::tests::{scene, words};
    use crate::look::Style;

    use super::*;

    // ------------ Layers Tests ------------
    // Over a scene on the flush's recording canvas: layers kept in z order under the root, Escape to the top layer that
    // takes it, presses outside, viewport moves, and placement beside an anchor with its flips and edge clamps.

    const ALL: Dismiss = Dismiss { escape: true, outside: true, viewport: true };
    const NONE: Dismiss = Dismiss { escape: false, outside: false, viewport: false };

    fn fresh() -> Scene {
        let (scene, _) = scene();
        LAYERS.with(|kept| kept.borrow_mut().retain(|(serial, _)| *serial != scene.serial));
        scene
    }

    fn escape(down: bool) -> Key {
        Key { vk: VK_ESCAPE.0, down, ..Key::default() }
    }

    fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn layers_sit_under_the_root_sorted_by_z_above_the_page() {
        let mut scene = fresh();
        let root = scene.root();
        let page = scene.add(root, Content::Group);
        let (_, modal) = open_layer(&mut scene, 80, ALL);
        let (_, chrome) = open_layer(&mut scene, 20, NONE);
        let (tip_id, tip) = open_layer(&mut scene, 90, NONE);
        let (_, confirm) = open_layer(&mut scene, 80, ALL);
        let (_, under) = open_layer(&mut scene, -1, NONE);
        assert_eq!(scene.children(root), [under, page, chrome, modal, confirm, tip]);
        assert_eq!(scene.parent(modal), Some(root));
        assert!(matches!(scene.content(tip), Some(Content::Group)));
        close_layer(&mut scene, tip_id);
        assert!(scene.node(tip).is_none());
        assert_eq!(scene.children(root), [under, page, chrome, modal, confirm]);
        close_layer(&mut scene, tip_id);
        scene.remove(chrome);
        let (_, banner) = open_layer(&mut scene, 40, NONE);
        assert_eq!(scene.children(root), [under, page, banner, modal, confirm]);
        assert_ne!(open_layer(&mut scene, 55, NONE).0, LayerId::default());
    }

    #[test]
    fn escape_goes_to_the_top_layer_that_takes_it() {
        let mut scene = fresh();
        assert!(!key(&mut scene, &escape(true)));
        let (panel, _) = open_layer(&mut scene, 60, ALL);
        let (modal, _) = open_layer(&mut scene, 80, ALL);
        open_layer(&mut scene, 90, NONE);
        assert!(!key(&mut scene, &escape(false)));
        assert!(!key(&mut scene, &Key { vk: 0x41, down: true, ..Key::default() }));
        assert!(scene.raised().is_empty());
        assert!(key(&mut scene, &escape(true)));
        assert_eq!(scene.raised(), [Event::Dismiss(modal)]);
        assert_eq!(escape_top(&scene), Some(modal));
        close_layer(&mut scene, modal);
        assert_eq!(escape_top(&scene), Some(panel));
        assert!(key(&mut scene, &escape(true)));
        assert_eq!(scene.raised(), [Event::Dismiss(panel)]);
    }

    #[test]
    fn a_closed_scene_leaves_no_layers_behind_and_the_others_keep_theirs() {
        let (mut gone, mut kept) = (fresh(), fresh());
        (gone.serial, kept.serial) = (901, 902);
        open_layer(&mut gone, 60, ALL);
        let (stays, _) = open_layer(&mut kept, 80, ALL);
        let held = |serial: u32| LAYERS.with(|all| all.borrow().iter().any(|(owner, _)| *owner == serial));
        assert!(held(gone.serial) && held(kept.serial));
        forget(gone.serial);
        assert!(!held(gone.serial) && held(kept.serial));
        assert_eq!((escape_top(&kept), held(gone.serial)), (Some(stays), false));
        forget(gone.serial);
        forget(kept.serial);
        assert!(!held(kept.serial));
    }

    #[test]
    fn a_press_outside_the_top_outside_layer_dismisses_it_but_not_on_what_it_holds() {
        let mut scene = fresh();
        let root = scene.root();
        let button = scene.add(root, words("open"));
        scene.set_rect(button, at(500.0, 20.0, 40.0, 30.0));
        assert!(!pressed_outside(&mut scene, 5.0, 5.0));
        let (lower, _) = open_layer(&mut scene, 60, ALL);
        let (menu, group) = open_layer(&mut scene, 90, Dismiss { outside: true, ..NONE });
        open_layer(&mut scene, 95, NONE);
        let panel = scene.add(group, Content::Group);
        scene.set_rect(panel, at(300.0, 60.0, 200.0, 100.0));
        let item = scene.add(panel, words("item"));
        scene.set_laid(item, at(10.0, 90.0, 180.0, 40.0));
        hold_inside(&mut scene, menu, button);
        hold_inside(&mut scene, menu, button);
        assert!(!pressed_outside(&mut scene, 350.0, 100.0));
        assert!(!pressed_outside(&mut scene, 320.0, 170.0));
        assert!(!pressed_outside(&mut scene, 510.0, 30.0));
        assert!(scene.raised().is_empty());
        assert!(pressed_outside(&mut scene, 100.0, 100.0));
        assert_eq!(scene.raised(), [Event::Dismiss(menu)]);
        scene.set_style(panel, Style { display: Display::None, ..Style::default() });
        assert!(pressed_outside(&mut scene, 350.0, 100.0));
        close_layer(&mut scene, menu);
        assert!(pressed_outside(&mut scene, 350.0, 100.0));
        assert_eq!(scene.raised(), [Event::Dismiss(menu), Event::Dismiss(lower)]);
    }

    #[test]
    fn a_viewport_move_dismisses_viewport_layers_except_the_one_scrolled() {
        let mut scene = fresh();
        let (select, list) = open_layer(&mut scene, 90, ALL);
        let (picker, _) = open_layer(&mut scene, 90, Dismiss { viewport: true, ..NONE });
        open_layer(&mut scene, 80, Dismiss { escape: true, ..NONE });
        let row = scene.add(list, Content::Group);
        assert!(viewport_moved(&mut scene, Some(row)));
        assert_eq!(scene.raised(), [Event::Dismiss(picker)]);
        assert!(viewport_moved(&mut scene, None));
        assert_eq!(scene.raised(), [Event::Dismiss(picker), Event::Dismiss(select)]);
        close_layer(&mut scene, picker);
        close_layer(&mut scene, select);
        assert!(!viewport_moved(&mut scene, None));
    }

    #[test]
    fn a_pop_out_goes_beside_its_anchor_flips_when_it_does_not_fit_and_stays_inside() {
        let placed = |rect: Rect, size: (f32, f32), place: Place| anchor(rect, size, (800.0, 600.0), place, 8.0);
        let button = at(100.0, 100.0, 40.0, 20.0);
        let card = (80.0, 50.0);
        assert_eq!(placed(button, card, Place::Below(6.0)), (at(80.0, 126.0, 80.0, 50.0), Place::Below(6.0)));
        assert_eq!(placed(button, card, Place::Above(6.0)), (at(80.0, 44.0, 80.0, 50.0), Place::Above(6.0)));
        let low = at(100.0, 560.0, 40.0, 20.0);
        assert_eq!(placed(low, card, Place::Below(6.0)), (at(80.0, 504.0, 80.0, 50.0), Place::Above(6.0)));
        let high = at(100.0, 10.0, 40.0, 20.0);
        assert_eq!(placed(high, card, Place::Above(6.0)), (at(80.0, 36.0, 80.0, 50.0), Place::Below(6.0)));
        let tall = placed(at(100.0, 200.0, 40.0, 20.0), (80.0, 380.0), Place::Below(6.0));
        assert_eq!(tall, (at(80.0, 212.0, 80.0, 380.0), Place::Below(6.0)));
        let tip = (120.0, 30.0);
        let edge = at(760.0, 300.0, 30.0, 30.0);
        assert_eq!(placed(edge, tip, Place::Right(12.0)), (at(628.0, 300.0, 120.0, 30.0), Place::Left(12.0)));
        let side = at(4.0, 300.0, 30.0, 30.0);
        assert_eq!(placed(side, tip, Place::Left(12.0)), (at(46.0, 300.0, 120.0, 30.0), Place::Right(12.0)));
        let corner = at(0.0, 0.0, 10.0, 10.0);
        assert_eq!(placed(corner, (80.0, 20.0), Place::Below(12.0)).0, at(8.0, 22.0, 80.0, 20.0));
        let label = (100.0, 40.0);
        let pointer = at(788.0, 588.0, 24.0, 24.0);
        assert_eq!(placed(pointer, label, Place::Cursor), (at(688.0, 548.0, 100.0, 40.0), Place::Cursor));
        let free = at(100.0, 100.0, 24.0, 24.0);
        assert_eq!(placed(free, label, Place::Cursor), (at(124.0, 124.0, 100.0, 40.0), Place::Cursor));
        let huge = placed(button, (900.0, 700.0), Place::Below(6.0));
        assert_eq!((huge.0.x, huge.0.y), (8.0, 8.0));
    }
}
