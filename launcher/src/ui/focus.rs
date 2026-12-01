// ------------ Focus ------------
// Which node has the keyboard: click and Tab focus, groups with arrow and page keys, and the focus ring.
// Dialog traps hand focus back to their opener, and a shortcut picker can capture every key.

use std::cell::RefCell;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_TAB, VK_UP,
};

use crate::event::{Event, Focus, Hit, Input, Key, TrapId};
use crate::look::{Border, BoxLook, Clip, Content, Corners, Dim, Display, Edges, Fill, Sides, Style};
use crate::scene::{NodeId, NodeState, Scene};
use crate::{scroll, Color, Rect};

const RING_WIDTH: f32 = 2.0;
const RING_COLOR: Color = Color { r: 255, g: 255, b: 255, a: 1.0 };
const RING: Ring = Ring { color: RING_COLOR, offset: 2.0 };
const PAGE_SHARE: f32 = 0.8;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ring {
    pub color: Color,
    pub offset: f32,
}

// ------------ What A Scene Keeps ------------
// Focus state is kept per scene, keyed by its serial, outside the scene itself.
// Ids of removed nodes are dropped each time the state is taken.

struct Trap {
    id: TrapId,
    root: NodeId,
    opener: Option<NodeId>,
}

#[derive(Default)]
struct Held {
    focused: Option<NodeId>,
    keyboard: bool,
    keyed: bool,
    pointed: bool,
    ring: Option<NodeId>,
    current: Vec<(NodeId, NodeId)>,
    traps: Vec<Trap>,
    made: u32,
    capturing: bool,
    rings: Vec<(NodeId, Ring)>,
}

thread_local! {
    static HELD: RefCell<Vec<(u32, Held)>> = const { RefCell::new(Vec::new()) };
}

// Takes the scene's focus state out of the store, pruned of removed nodes, or a fresh one.
fn take(scene: &Scene) -> Held {
    let held = HELD.with(|kept| {
        let mut kept = kept.borrow_mut();
        let at = kept.iter().position(|(serial, _)| *serial == scene.serial);
        at.map(|at| kept.swap_remove(at).1).unwrap_or_default()
    });
    pruned(scene, held)
}

// Puts the scene's focus state back into the store after a change.
fn keep(scene: &Scene, held: Held) {
    HELD.with(|kept| kept.borrow_mut().push((scene.serial, held)));
}

// Drops everything kept for a closed scene, and is safe to call while the thread shuts down.
pub(crate) fn forget(serial: u32) {
    let _ = HELD.try_with(|kept| {
        if let Ok(mut kept) = kept.try_borrow_mut() {
            kept.retain(|(owner, _)| *owner != serial);
        }
    });
}

// Returns the focus state with every reference to a removed node dropped.
fn pruned(scene: &Scene, mut held: Held) -> Held {
    let alive = |id: &NodeId| scene.node(*id).is_some();
    held.focused = held.focused.filter(alive);
    held.ring = held.ring.filter(alive);
    held.keyboard &= held.focused.is_some();
    held.current.retain(|(group, item)| alive(group) && alive(item));
    held.traps.retain(|trap| alive(&trap.root));
    held.rings.retain(|(node, _)| alive(node));
    held
}

// ------------ Giving Focus ------------
// Focus moves to a live node that is not disabled, or to nothing. The node's state says it is focused and whether by
// the keyboard; keyboard focus scrolls it into view and draws the one ring around it. Each change raises `Focus`.

// Moves focus to the node, or clears it, noting whether the keyboard gave it.
pub fn focus(scene: &mut Scene, node: Option<NodeId>, keyboard: bool) {
    scene.touch();
    let mut held = take(scene);
    shift(scene, &mut held, node, keyboard);
    keep(scene, held);
}

// Returns the focused node of the scene, or none when it was removed.
pub fn focused(scene: &Scene) -> Option<NodeId> {
    let focused = HELD.with(|kept| {
        kept.borrow().iter().find(|(serial, _)| *serial == scene.serial).and_then(|(_, held)| held.focused)
    });
    focused.filter(|id| scene.node(*id).is_some())
}

// Turns on or off the capture that sends every key to the focused shortcut picker.
pub fn capture_keys(scene: &Scene, on: bool) {
    scene.touch();
    let mut held = take(scene);
    held.capturing = on;
    keep(scene, held);
}

// Tells whether a shortcut picker is capturing every key in this scene.
pub(crate) fn capturing(scene: &Scene) -> bool {
    HELD.with(|kept| kept.borrow().iter().any(|(serial, held)| *serial == scene.serial && held.capturing))
}

// Tells whether the last thing the user did in this scene was a key.
pub fn keyboard_driven(scene: &Scene) -> bool {
    HELD.with(|kept| kept.borrow().iter().any(|(serial, held)| *serial == scene.serial && held.keyed))
}

// Tells whether the pointer has ever been used in this scene.
pub fn pointer_used(scene: &Scene) -> bool {
    HELD.with(|kept| kept.borrow().iter().any(|(serial, held)| *serial == scene.serial && held.pointed))
}

// Records whether the latest input was a key or the pointer.
pub(crate) fn keyed(scene: &Scene, on: bool) {
    let mut held = take(scene);
    held.keyed = on;
    held.pointed |= !on;
    keep(scene, held);
}

// Moves focus, updating node states, the group's remembered item, the ring and scroll, then raises Focus.
fn shift(scene: &mut Scene, held: &mut Held, node: Option<NodeId>, keyboard: bool) {
    let node = node.filter(|id| scene.node(*id).is_some());
    if node.is_some_and(|id| scene.input(id).refused()) {
        return;
    }
    let keyboard = keyboard && node.is_some();
    held.keyed = keyboard;
    if node == held.focused && keyboard == held.keyboard {
        return;
    }
    if let Some(old) = held.focused {
        let state = NodeState { focused: false, keyboard: false, ..scene.state(old) };
        scene.set_state(old, state);
    }
    if let Some(ring) = held.ring.take() {
        scene.remove(ring);
    }
    (held.focused, held.keyboard) = (node, keyboard);
    if let Some(id) = node {
        scene.set_state(id, NodeState { focused: true, keyboard, ..scene.state(id) });
        if let Some(group) = group_of(scene, id) {
            held.current.retain(|(kept, _)| *kept != group);
            held.current.push((group, id));
        }
        if keyboard {
            if let Some(view) = scroller_of(scene, id) {
                scroll::into_view(scene, view, id);
            }
            let look = held.rings.iter().find(|(kept, _)| *kept == id).map_or(RING, |(_, ring)| *ring);
            held.ring = ring(scene, id, look);
        }
    }
    scene.raise(Event::Focus { node, keyboard });
}

// ------------ The Ring ------------
// The focus-visible outline is a child of the focused node, so it moves, scrolls and scales with it.
// A node that clips its own content should clip an inner group instead, or the ring is clipped too.

// Sets or clears a node's own ring colour and offset, used instead of the white default.
pub fn set_ring(scene: &Scene, node: NodeId, ring: Option<Ring>) {
    scene.touch();
    let mut held = take(scene);
    held.rings.retain(|(kept, _)| *kept != node);
    if let Some(ring) = ring {
        held.rings.push((node, ring));
    }
    keep(scene, held);
}

// Adds the ring box around a focused node with its corners grown to match, skipping fields.
fn ring(scene: &mut Scene, node: NodeId, asked: Ring) -> Option<NodeId> {
    let content = scene.content(node)?;
    if matches!(content, Content::Field(_)) {
        return None;
    }
    let corners = match (content, scene.clip(node)) {
        (Content::Box(look), _) => look.radius,
        (Content::Glass(look), _) => look.radius,
        (Content::Image(look), _) => look.radius,
        (Content::Video(look), _) => look.radius,
        (_, Clip::Rounded(corners)) => *corners,
        _ => Corners::default(),
    };
    let size = scene.node(node).map(|kept| kept.laid.unwrap_or(kept.rect))?;
    let out = asked.offset + RING_WIDTH;
    let grown = |radius: f32| if radius > 0.0 { radius + out } else { 0.0 };
    let border = Border { width: RING_WIDTH, color: asked.color, sides: Sides::all(), dashed: false };
    let look = BoxLook {
        fill: Fill::None,
        border: Some(border),
        radius: Corners { tl: grown(corners.tl), tr: grown(corners.tr), br: grown(corners.br), bl: grown(corners.bl) },
        shadows: Vec::new(),
    };
    let ring = scene.add(node, Content::Box(look));
    scene.set_rect(ring, Rect { x: -out, y: -out, w: size.w + 2.0 * out, h: size.h + 2.0 * out });
    scene.set_style(ring, Style { inset: Edges::all(Dim::Px(-out)), ..Style::default() });
    scene.set_input(ring, Input { hit: Hit::None, ..Input::default() });
    Some(ring)
}

// ------------ The Tree ------------
// Tab stops in depth-first order under a root, skipping what is hidden or disabled; a group is one stop whose items
// are its own, nested groups apart. A group is entered at its remembered item, else its selected one, else its first.

// Lists nodes in tab order under a node, marking which are stops, and skips hidden or disabled ones.
fn walk(scene: &Scene, id: NodeId, order: &mut Vec<(NodeId, bool)>) {
    if scene.style(id).display == Display::None || scene.input(id).refused() {
        return;
    }
    match scene.input(id).focus {
        Focus::Group => return order.push((id, !items(scene, id).is_empty())),
        Focus::Stop => order.push((id, true)),
        Focus::None | Focus::Item => order.push((id, false)),
    }
    for child in scene.children(id) {
        walk(scene, *child, order);
    }
}

// Returns the items a group holds directly, leaving out those of nested groups.
fn items(scene: &Scene, group: NodeId) -> Vec<NodeId> {
    let mut found = Vec::new();
    let mut waiting: Vec<NodeId> = scene.children(group).iter().rev().copied().collect();
    while let Some(id) = waiting.pop() {
        if scene.style(id).display == Display::None || scene.input(id).refused() {
            continue;
        }
        match scene.input(id).focus {
            Focus::Item => found.push(id),
            Focus::Group => {}
            Focus::None | Focus::Stop => waiting.extend(scene.children(id).iter().rev()),
        }
    }
    found
}

// Returns the group an item belongs to, or none when the node is not an item.
fn group_of(scene: &Scene, id: NodeId) -> Option<NodeId> {
    if scene.input(id).focus != Focus::Item {
        return None;
    }
    let mut at = scene.parent(id);
    while let Some(parent) = at {
        if scene.input(parent).focus == Focus::Group {
            return Some(parent);
        }
        at = scene.parent(parent);
    }
    None
}

// Returns the node a stop is entered at: a group's remembered, selected or first item.
fn entry(scene: &Scene, held: &Held, stop: NodeId) -> Option<NodeId> {
    if scene.input(stop).focus != Focus::Group {
        return Some(stop);
    }
    let items = items(scene, stop);
    let remembered = held.current.iter().find(|(group, _)| *group == stop).map(|(_, item)| *item);
    let chosen = |id: &&NodeId| {
        scene.access(**id).is_some_and(|access| access.selected == Some(true) || access.checked == Some(true))
    };
    let remembered = remembered.filter(|item| items.contains(item));
    remembered.or_else(|| items.iter().find(chosen).copied()).or(items.first().copied())
}

// Returns the nearest scroll box above a node, if there is one.
fn scroller_of(scene: &Scene, id: NodeId) -> Option<NodeId> {
    let mut at = scene.parent(id);
    while let Some(parent) = at {
        if matches!(scene.content(parent), Some(Content::Scroll(_))) {
            return Some(parent);
        }
        at = scene.parent(parent);
    }
    None
}

// Tells whether a node is the given root or lies somewhere under it.
pub(crate) fn within(scene: &Scene, id: NodeId, root: NodeId) -> bool {
    let mut at = Some(id);
    while let Some(node) = at {
        if node == root {
            return true;
        }
        at = scene.parent(node);
    }
    false
}

// ------------ Keys ------------
// Tab and Shift+Tab move between the stops of the top trap, or of the whole window, and wrap. Inside a group the
// arrows wrap, Home and End go to its ends, and Page Up and Down move by most of a viewport.

// Handles Tab and the group keys on key down, returning whether focus took the key.
pub(crate) fn key(scene: &mut Scene, key: &Key) -> bool {
    if !key.down {
        return false;
    }
    let mut held = take(scene);
    held.keyed = true;
    let taken = if key.mods.alt || key.mods.ctrl {
        false
    } else if key.vk == VK_TAB.0 {
        tab(scene, &mut held, key.mods.shift)
    } else {
        arrow(scene, &mut held, key.vk)
    };
    keep(scene, held);
    taken
}

// Moves to the next or previous stop of the top trap or the window, wrapping round.
fn tab(scene: &mut Scene, held: &mut Held, back: bool) -> bool {
    let trapped = held.traps.last().map(|trap| trap.root);
    let mut order = Vec::new();
    walk(scene, trapped.unwrap_or(scene.root()), &mut order);
    let count = order.len();
    let from = held.focused.map(|id| group_of(scene, id).unwrap_or(id));
    let at = from.and_then(|from| order.iter().position(|(id, _)| *id == from));
    let next = match at {
        Some(at) => (1..=count)
            .map(|step| if back { (at + count - step) % count } else { (at + step) % count })
            .find(|index| order[*index].1),
        None if back => order.iter().rposition(|(_, stop)| *stop),
        None => order.iter().position(|(_, stop)| *stop),
    };
    let Some(stop) = next.map(|index| order[index].0) else {
        return trapped.is_some();
    };
    let target = entry(scene, held, stop);
    shift(scene, held, target, true);
    true
}

// Moves within the focused item's group for the arrow, Home, End and page keys.
fn arrow(scene: &mut Scene, held: &mut Held, vk: u16) -> bool {
    let Some(focused) = held.focused else {
        return false;
    };
    let Some(group) = group_of(scene, focused) else {
        return false;
    };
    let items = items(scene, group);
    let Some(at) = items.iter().position(|item| *item == focused) else {
        return false;
    };
    let count = items.len();
    let to = match vk {
        vk if vk == VK_LEFT.0 || vk == VK_UP.0 => (at + count - 1) % count,
        vk if vk == VK_RIGHT.0 || vk == VK_DOWN.0 => (at + 1) % count,
        vk if vk == VK_HOME.0 => 0,
        vk if vk == VK_END.0 => count - 1,
        vk if vk == VK_PRIOR.0 => at.saturating_sub(page(scene, group, focused)),
        vk if vk == VK_NEXT.0 => (at + page(scene, group, focused)).min(count - 1),
        _ => return false,
    };
    shift(scene, held, Some(items[to]), true);
    true
}

// Returns how many items a page key moves, most of a viewport and at least one.
fn page(scene: &Scene, group: NodeId, item: NodeId) -> usize {
    let view = scroller_of(scene, item).unwrap_or(group);
    let tall = |id: NodeId| scene.laid(id).map_or(0.0, |rect| rect.h);
    let (view, row) = (tall(view), tall(item));
    if row <= 0.0 || view <= 0.0 {
        return 1;
    }
    ((view / row * PAGE_SHARE).floor() as usize).max(1)
}

// ------------ Traps ------------
// A trap keeps Tab inside its root and moves focus in if it is not there yet, keeping how the last focus came.
// Traps stack: the newest holds Tab. Ending one gives focus back to its opener if that is still there.

// Starts a trap that keeps Tab inside the root and moves focus in if it is outside.
pub fn trap(scene: &mut Scene, root: NodeId) -> TrapId {
    scene.touch();
    let mut held = take(scene);
    held.made = held.made.wrapping_add(1).max(1);
    let id = TrapId(held.made);
    held.traps.push(Trap { id, root, opener: held.focused });
    if !held.focused.is_some_and(|focused| within(scene, focused, root)) {
        let mut order = Vec::new();
        walk(scene, root, &mut order);
        let first = order.iter().find(|(_, stop)| *stop).and_then(|(stop, _)| entry(scene, &held, *stop));
        if first.is_some() {
            let keyboard = held.keyed;
            shift(scene, &mut held, first, keyboard);
        }
    }
    keep(scene, held);
    id
}

// Ends a trap and gives focus back to its opener when that node still exists.
pub fn untrap(scene: &mut Scene, trap: TrapId) {
    scene.touch();
    let mut held = take(scene);
    if let Some(at) = held.traps.iter().position(|kept| kept.id == trap) {
        let ended = held.traps.remove(at);
        if ended.opener.is_some_and(|opener| scene.node(opener).is_some()) {
            let keyboard = held.keyed;
            shift(scene, &mut held, ended.opener, keyboard);
        }
    }
    keep(scene, held);
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::event::{Access, Mods, Role};
    use crate::field::FieldLook;
    use crate::flush::tests::{scene, words};
    use crate::scroll::{Axis, Bar, ScrollLook};

    use super::*;

    // ------------ Focus Tests ------------
    // Over a scene on the flush's recording canvas: the tab order, groups and their arrows, disabled nodes, the ring,
    // traps and their openers, and what each change raises.

    fn fresh() -> Scene {
        let (scene, _) = scene();
        HELD.with(|kept| kept.borrow_mut().retain(|(serial, _)| *serial != scene.serial));
        scene
    }

    fn press(vk: u16, shift: bool) -> Key {
        Key { vk, down: true, mods: Mods { shift, ..Mods::default() }, ..Key::default() }
    }

    fn node(scene: &mut Scene, parent: NodeId, focus: Focus) -> NodeId {
        let id = scene.add(parent, Content::Group);
        scene.set_input(id, Input { focus, ..Input::default() });
        id
    }

    fn tabbed(scene: &mut Scene, back: bool) -> Option<NodeId> {
        assert!(key(scene, &press(VK_TAB.0, back)));
        focused(scene)
    }

    fn ring_of(scene: &Scene) -> Option<NodeId> {
        let ring = HELD.with(|kept| {
            kept.borrow().iter().find(|(serial, _)| *serial == scene.serial).and_then(|(_, held)| held.ring)
        });
        ring.filter(|id| scene.node(*id).is_some())
    }

    #[test]
    fn a_capture_holds_until_it_is_let_go_and_only_in_its_own_scene() {
        let (mut mine, mut other) = (fresh(), fresh());
        (mine.serial, other.serial) = (903, 904);
        capture_keys(&mine, true);
        assert!(capturing(&mine) && !capturing(&other));
        let root = mine.root();
        let stop = node(&mut mine, root, Focus::Stop);
        focus(&mut mine, Some(stop), true);
        assert!(capturing(&mine));
        capture_keys(&mine, false);
        assert!(!capturing(&mine));
        forget(mine.serial);
        forget(other.serial);
    }

    #[test]
    fn a_closed_scene_leaves_nothing_behind_and_the_others_keep_theirs() {
        let (mut gone, mut kept) = (fresh(), fresh());
        (gone.serial, kept.serial) = (901, 902);
        let (gone_root, kept_root) = (gone.root(), kept.root());
        let a = node(&mut gone, gone_root, Focus::Stop);
        let b = node(&mut kept, kept_root, Focus::Stop);
        focus(&mut gone, Some(a), true);
        focus(&mut kept, Some(b), false);
        let held = |serial: u32| HELD.with(|all| all.borrow().iter().any(|(owner, _)| *owner == serial));
        assert!(held(gone.serial) && held(kept.serial));
        forget(gone.serial);
        assert!(!held(gone.serial) && held(kept.serial));
        assert_eq!((focused(&gone), focused(&kept)), (None, Some(b)));
        forget(gone.serial);
        assert_eq!(focused(&kept), Some(b));
    }

    #[test]
    fn tab_walks_the_stops_depth_first_and_wraps_both_ways() {
        let mut scene = fresh();
        let root = scene.root();
        let rail = node(&mut scene, root, Focus::None);
        let [a, b] = [0, 1].map(|_| node(&mut scene, rail, Focus::Stop));
        let card = node(&mut scene, root, Focus::Stop);
        let inner = node(&mut scene, card, Focus::Stop);
        let hidden = node(&mut scene, root, Focus::Stop);
        scene.set_style(hidden, Style { display: Display::None, ..Style::default() });
        let last = node(&mut scene, root, Focus::Stop);
        let walked: Vec<_> = (0..6).map(|_| tabbed(&mut scene, false)).collect();
        assert_eq!(walked, [a, b, card, inner, last, a].map(Some));
        assert_eq!(tabbed(&mut scene, true), Some(last));
        assert_eq!(tabbed(&mut scene, true), Some(inner));
        focus(&mut scene, None, false);
        assert_eq!(tabbed(&mut scene, true), Some(last));
        let up = Key { down: false, ..press(VK_TAB.0, false) };
        assert!(!key(&mut scene, &up));
        let ctrl = Key { mods: Mods { ctrl: true, ..Mods::default() }, ..press(VK_TAB.0, false) };
        assert!(!key(&mut scene, &ctrl) && focused(&scene) == Some(last));
    }

    #[test]
    fn a_group_is_one_stop_entered_at_its_remembered_or_selected_item() {
        let mut scene = fresh();
        let root = scene.root();
        let before = node(&mut scene, root, Focus::Stop);
        let group = node(&mut scene, root, Focus::Group);
        let row = node(&mut scene, group, Focus::None);
        let [one, two, three] = [0, 1, 2].map(|_| node(&mut scene, row, Focus::Item));
        let after = node(&mut scene, root, Focus::Stop);
        let mut picked = Access::new(Role::Radio, "two");
        picked.checked = Some(true);
        scene.set_access(two, picked);
        assert_eq!(tabbed(&mut scene, false), Some(before));
        assert_eq!(tabbed(&mut scene, false), Some(two));
        assert_eq!(tabbed(&mut scene, false), Some(after));
        focus(&mut scene, Some(three), false);
        assert_eq!(tabbed(&mut scene, false), Some(after));
        assert_eq!(tabbed(&mut scene, true), Some(three));
        assert_eq!(tabbed(&mut scene, true), Some(before));
        scene.remove(three);
        assert_eq!(tabbed(&mut scene, false), Some(two));
        let empty = node(&mut scene, root, Focus::Group);
        node(&mut scene, empty, Focus::None);
        assert_eq!(tabbed(&mut scene, false), Some(after));
        assert_eq!(tabbed(&mut scene, false), Some(before));
        focus(&mut scene, Some(two), false);
        assert!(key(&mut scene, &press(VK_HOME.0, false)));
        assert_eq!(focused(&scene), Some(one));
    }

    #[test]
    fn arrows_wrap_inside_a_group_and_home_end_and_page_keys_go_far() {
        let mut scene = fresh();
        let root = scene.root();
        let look = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: false };
        let view = scene.add(root, Content::Scroll(look));
        scene.set_laid(view, Rect { x: 0.0, y: 0.0, w: 200.0, h: 100.0 });
        let group = node(&mut scene, view, Focus::Group);
        let rows: Vec<NodeId> = (0..10).map(|_| node(&mut scene, group, Focus::Item)).collect();
        for (index, row) in rows.iter().enumerate() {
            scene.set_laid(*row, Rect { x: 0.0, y: index as f32 * 20.0, w: 200.0, h: 20.0 });
        }
        let lone = node(&mut scene, root, Focus::Stop);
        focus(&mut scene, Some(rows[0]), true);
        let moved = |scene: &mut Scene, vk: u16| {
            assert!(key(scene, &press(vk, false)));
            focused(scene)
        };
        assert_eq!(moved(&mut scene, VK_UP.0), Some(rows[9]));
        assert_eq!(moved(&mut scene, VK_DOWN.0), Some(rows[0]));
        assert_eq!(moved(&mut scene, VK_LEFT.0), Some(rows[9]));
        assert_eq!(moved(&mut scene, VK_RIGHT.0), Some(rows[0]));
        assert_eq!(moved(&mut scene, VK_END.0), Some(rows[9]));
        assert_eq!(moved(&mut scene, VK_HOME.0), Some(rows[0]));
        assert_eq!(moved(&mut scene, VK_NEXT.0), Some(rows[4]));
        assert_eq!(moved(&mut scene, VK_NEXT.0), Some(rows[8]));
        assert_eq!(moved(&mut scene, VK_NEXT.0), Some(rows[9]));
        assert_eq!(moved(&mut scene, VK_PRIOR.0), Some(rows[5]));
        scene.set_input(rows[6], Input { focus: Focus::Item, disabled: true, ..Input::default() });
        assert_eq!(moved(&mut scene, VK_DOWN.0), Some(rows[7]));
        focus(&mut scene, Some(lone), true);
        assert!(!key(&mut scene, &press(VK_DOWN.0, false)));
        assert!(!key(&mut scene, &press(0x41, false)));
    }

    #[test]
    fn disabled_and_inert_nodes_never_take_focus_and_are_skipped_by_tab() {
        let mut scene = fresh();
        let root = scene.root();
        let [a, off, c] = [0, 1, 2].map(|_| node(&mut scene, root, Focus::Stop));
        scene.set_input(off, Input { focus: Focus::Stop, disabled: true, ..Input::default() });
        let inert = node(&mut scene, root, Focus::Stop);
        scene.set_input(inert, Input { focus: Focus::Stop, inert: true, ..Input::default() });
        let fenced = node(&mut scene, root, Focus::None);
        scene.set_input(fenced, Input { disabled: true, ..Input::default() });
        node(&mut scene, fenced, Focus::Stop);
        assert_eq!(tabbed(&mut scene, false), Some(a));
        assert_eq!(tabbed(&mut scene, false), Some(c));
        assert_eq!(tabbed(&mut scene, false), Some(a));
        focus(&mut scene, Some(off), false);
        assert_eq!(focused(&scene), Some(a));
        focus(&mut scene, Some(inert), false);
        assert!(!scene.state(off).focused && !scene.state(inert).focused && focused(&scene) == Some(a));
    }

    #[test]
    fn the_ring_shows_only_after_keyboard_focus_and_follows_the_corners() {
        let mut scene = fresh();
        let root = scene.root();
        let button = scene.add(root, Content::Box(BoxLook { radius: Corners::all(9.0), ..BoxLook::default() }));
        scene.set_input(button, Input { focus: Focus::Stop, ..Input::default() });
        scene.set_laid(button, Rect { x: 10.0, y: 10.0, w: 100.0, h: 30.0 });
        let square = node(&mut scene, root, Focus::Stop);
        scene.set_rect(square, Rect { x: 0.0, y: 50.0, w: 40.0, h: 40.0 });
        focus(&mut scene, Some(button), false);
        assert_eq!(ring_of(&scene), None);
        assert!(scene.state(button).focused && !scene.state(button).keyboard);
        assert!(scene.children(button).is_empty());
        focus(&mut scene, Some(button), true);
        let ring = ring_of(&scene).unwrap();
        assert_eq!(scene.children(button), [ring]);
        assert!(scene.state(button).keyboard);
        let Some(Content::Box(look)) = scene.content(ring) else { panic!("the ring is a box") };
        assert_eq!(look.radius, Corners::all(13.0));
        assert_eq!(look.border.map(|border| (border.width, border.color)), Some((2.0, RING_COLOR)));
        assert_eq!(scene.node(ring).unwrap().rect, Rect { x: -4.0, y: -4.0, w: 108.0, h: 38.0 });
        assert_eq!(scene.input(ring).hit, Hit::None);
        assert_eq!(tabbed(&mut scene, false), Some(square));
        assert!(scene.node(ring).is_none() && !scene.state(button).focused);
        let moved = ring_of(&scene).unwrap();
        assert_eq!(scene.parent(moved), Some(square));
        let Some(Content::Box(look)) = scene.content(moved) else { panic!("the ring is a box") };
        assert_eq!(look.radius, Corners::default());
        focus(&mut scene, Some(square), false);
        assert!(ring_of(&scene).is_none() && scene.children(square).is_empty());
        let raised: Vec<Event> = scene.raised();
        let told = [(Some(button), false), (Some(button), true), (Some(square), true), (Some(square), false)];
        assert_eq!(raised, told.map(|(node, keyboard)| Event::Focus { node, keyboard }));
        focus(&mut scene, Some(square), false);
        assert!(scene.raised().is_empty());
    }

    #[test]
    fn a_field_draws_no_ring_and_a_removed_node_loses_focus_and_its_ring() {
        let mut scene = fresh();
        let root = scene.root();
        let Content::Text(text) = words("name") else { panic!("words are text") };
        let white = Color { r: 255, g: 255, b: 255, a: 0.35 };
        let look = FieldLook {
            text,
            placeholder: String::new(),
            placeholder_color: white,
            caret: white,
            selection: white,
            mask: false,
            max_len: None,
            digits: false,
            hidden: false,
        };
        let field = scene.add(root, Content::Field(look));
        scene.set_input(field, Input { focus: Focus::Stop, ..Input::default() });
        focus(&mut scene, Some(field), true);
        assert!(ring_of(&scene).is_none() && scene.state(field).keyboard);
        let gone = node(&mut scene, root, Focus::Stop);
        focus(&mut scene, Some(gone), true);
        let ring = ring_of(&scene).unwrap();
        scene.remove(gone);
        assert_eq!(focused(&scene), None);
        assert!(scene.node(ring).is_none() && ring_of(&scene).is_none());
        assert_eq!(tabbed(&mut scene, false), Some(field));
    }

    #[test]
    fn traps_hold_tab_stack_and_give_focus_back_to_their_openers() {
        let mut scene = fresh();
        let root = scene.root();
        let opener = node(&mut scene, root, Focus::Stop);
        let page = node(&mut scene, root, Focus::Stop);
        let dialog = node(&mut scene, root, Focus::None);
        let [ok, cancel] = [0, 1].map(|_| node(&mut scene, dialog, Focus::Stop));
        focus(&mut scene, Some(opener), true);
        let first = trap(&mut scene, dialog);
        assert_ne!(first, TrapId::default());
        assert_eq!(focused(&scene), Some(ok));
        assert!(scene.state(ok).keyboard);
        assert_eq!(tabbed(&mut scene, false), Some(cancel));
        assert_eq!(tabbed(&mut scene, false), Some(ok));
        assert_eq!(tabbed(&mut scene, true), Some(cancel));
        let confirm = node(&mut scene, root, Focus::None);
        let yes = node(&mut scene, confirm, Focus::Stop);
        focus(&mut scene, Some(cancel), false);
        let second = trap(&mut scene, confirm);
        assert_eq!(focused(&scene), Some(yes));
        assert!(!scene.state(yes).keyboard);
        assert_eq!(tabbed(&mut scene, false), Some(yes));
        untrap(&mut scene, second);
        assert_eq!(focused(&scene), Some(cancel));
        assert!(scene.state(cancel).keyboard);
        untrap(&mut scene, first);
        assert_eq!(focused(&scene), Some(opener));
        untrap(&mut scene, first);
        assert_eq!(tabbed(&mut scene, false), Some(page));
        let empty = node(&mut scene, root, Focus::None);
        let lonely = trap(&mut scene, empty);
        assert_eq!(focused(&scene), Some(page));
        assert!(key(&mut scene, &press(VK_TAB.0, false)));
        assert_eq!(focused(&scene), Some(page));
        scene.remove(empty);
        assert_eq!(tabbed(&mut scene, false), Some(ok));
        untrap(&mut scene, lonely);
        focus(&mut scene, Some(page), false);
        let again = trap(&mut scene, dialog);
        assert_eq!(focused(&scene), Some(ok));
        assert!(!scene.state(ok).keyboard);
        scene.remove(page);
        untrap(&mut scene, again);
        assert_eq!(focused(&scene), Some(ok));
    }
}
