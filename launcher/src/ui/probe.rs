// ------------ Probe ------------
// What a driver that runs a window by itself reads and does: every node a screen reader would find with its role,
// name and box, a window message handed in as if Windows had sent it, keyboard focus, a scroll, and the root visual.

use std::sync::atomic::{AtomicBool, Ordering};

use windows::UI::Composition::Visual;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{WHEEL_DELTA, WM_MOUSEWHEEL};
use windows::core::Interface;
use windows_numerics::Vector2;

use crate::access::{bounds, covers, text_of};
use crate::event::{Access, Role};
use crate::look::Display;
use crate::scene::{NodeId, Scene};
use crate::surface::{self, WindowEvent};
use crate::thread::{record, Message, Ui};
use crate::window::{self, WindowId};
use crate::{field, focus, scroll, stage, Rect};

// ------------ Reading ------------
// Lists nodes with an Access in reader order, named by themselves, a label, a placeholder or the words inside.
// A box falls back to its contents' or an ancestor's, and nodes under a disabled one are inert.

#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub node: NodeId,
    pub role: Role,
    pub name: String,
    pub rect: Rect,
    pub refused: bool,
    pub inert: bool,
    pub parent: Option<usize>,
}

// Returns every node a screen reader would find in the window, or nothing when the window is gone.
pub fn listing(ui: &mut Ui, window: WindowId) -> Vec<Found> {
    stage::lend(ui, window, |_, scene, _| {
        let mut found = Vec::new();
        visit(scene, scene.root(), false, None, &mut found);
        found
    })
    .unwrap_or_default()
}

// Walks a subtree in reader order, listing accessible nodes and skipping hidden ones.
fn visit(scene: &Scene, id: NodeId, inert: bool, parent: Option<usize>, found: &mut Vec<Found>) {
    let Some(node) = scene.node(id) else {
        return;
    };
    let root = id == scene.root();
    if !root && (node.style.display == Display::None || node.access.as_ref().is_some_and(|access| access.hidden)) {
        return;
    }
    let mut parent = parent;
    if let (false, Some(access)) = (root, node.access.as_ref()) {
        found.push(Found {
            node: id,
            role: access.role,
            name: name_of(scene, id, access),
            rect: rect_of(scene, id),
            refused: node.input.refused(),
            inert,
            parent,
        });
        parent = Some(found.len() - 1);
    }
    let inert = inert || node.input.disabled;
    for child in &node.children {
        visit(scene, *child, inert, parent, found);
    }
}

// Returns a node's accessible name from itself, its label, an empty field's placeholder or its words.
fn name_of(scene: &Scene, id: NodeId, access: &Access) -> String {
    if access.name.is_empty() {
        let label = access.labelled_by.and_then(|label| Some((label, scene.node(label)?.access.clone())));
        if let Some((label, labelled)) = label.filter(|(label, _)| *label != id) {
            let named = match labelled {
                Some(labelled) => name_of(scene, label, &labelled),
                None => words_of(scene, label),
            };
            if !named.is_empty() {
                return named;
            }
        }
        if let Some(crate::look::Content::Field(look)) = scene.node(id).map(|node| &node.content) {
            return clean(&look.placeholder);
        }
    }
    if !access.name.is_empty() || !covers(access.role) {
        return clean(&access.name);
    }
    words_of(scene, id)
}

// Returns the words a node and the visible nodes under it show, joined with single spaces.
fn words_of(scene: &Scene, id: NodeId) -> String {
    let mut said = Vec::new();
    if let Some(text) = scene.node(id).and_then(|node| text_of(&node.content)) {
        said.push(text.trim().to_string());
    }
    if let Some(node) = scene.node(id) {
        for child in &node.children {
            words(scene, *child, &mut said);
        }
    }
    clean(&said.join(" "))
}

// Gathers the words under a node, using a child's own name in place of its contents when it has one.
fn words(scene: &Scene, id: NodeId, said: &mut Vec<String>) {
    let Some(node) = scene.node(id) else {
        return;
    };
    if node.style.display == Display::None || node.access.as_ref().is_some_and(|access| access.hidden) {
        return;
    }
    let named = node.access.as_ref().map(|access| access.name.as_str()).filter(|name| !name.is_empty());
    said.extend(named.or_else(|| text_of(&node.content)).map(|text| text.trim().to_string()));
    if named.is_none() {
        for child in &node.children {
            words(scene, *child, said);
        }
    }
}

// Collapses every run of whitespace into a single space and trims the ends.
fn clean(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// Returns a node's box, else the span of its boxed contents, else its nearest boxed ancestor's.
fn rect_of(scene: &Scene, id: NodeId) -> Rect {
    if let Some(own) = boxed(scene, id) {
        return own;
    }
    let mut spread: Option<(f32, f32, f32, f32)> = None;
    let mut walk = vec![id];
    while let Some(at) = walk.pop() {
        if let Some(found) = boxed(scene, at) {
            let (l, t, r, b) = spread.unwrap_or((f32::MAX, f32::MAX, f32::MIN, f32::MIN));
            spread = Some((l.min(found.x), t.min(found.y), r.max(found.x + found.w), b.max(found.y + found.h)));
            continue;
        }
        walk.extend(scene.node(at).map(|node| node.children.clone()).unwrap_or_default());
    }
    if let Some((l, t, r, b)) = spread {
        return Rect { x: l, y: t, w: r - l, h: b - t };
    }
    std::iter::successors(scene.parent(id), |up| scene.parent(*up)).find_map(|up| boxed(scene, up)).unwrap_or_default()
}

// Returns a node's own box in CSS px, or nothing when it has none.
fn boxed(scene: &Scene, id: NodeId) -> Option<Rect> {
    bounds(scene, id, 1.0).map(|at| Rect {
        x: at.x0 as f32,
        y: at.y0 as f32,
        w: (at.x1 - at.x0) as f32,
        h: (at.y1 - at.y0) as f32,
    })
}

// ------------ Doing ------------
// A message is recorded as the window procedure would, and while driven input asks Windows for no capture or cursor.
// A pose puts every moving value where the kit's clock has it, so a capture shows that instant.

static DRIVEN: AtomicBool = AtomicBool::new(false);

// Marks the process as driven, so input stops asking Windows for capture, leave tracking or cursor.
pub fn drive() {
    DRIVEN.store(true, Ordering::SeqCst);
}

// Tells whether a driver runs the windows.
pub(crate) fn driven() -> bool {
    DRIVEN.load(Ordering::SeqCst)
}

// Hands a window a message as if Windows had sent it.
pub fn send(ui: &mut Ui, window: WindowId, id: u32, wparam: usize, lparam: isize) {
    if let Some(hwnd) = window::hwnd(ui, window) {
        record(Message { hwnd, id, wparam, lparam, payload: None });
    }
}

// Hands a window a mouse wheel message at a point, as if the user had scrolled there.
pub fn wheel(ui: &mut Ui, window: WindowId, x: f32, y: f32, dy: f32) {
    let Some(hwnd) = window::hwnd(ui, window) else {
        return;
    };
    let scale = window::scale(ui, window);
    let mut point = POINT { x: (x * scale).round() as i32, y: (y * scale).round() as i32 };
    let _ = unsafe { ClientToScreen(HWND(hwnd as _), &mut point) };
    let turned = (-dy / crate::input::NOTCH * WHEEL_DELTA as f32).round().clamp(-32768.0, 32767.0) as i16;
    let wparam = (turned as u16 as usize) << 16;
    let lparam = ((point.y as u16 as isize) << 16) | (point.x as u16 as isize);
    record(Message { hwnd, id: WM_MOUSEWHEEL, wparam, lparam, payload: None });
}

// Gives a node keyboard focus as the keyboard would.
pub fn focus_key(ui: &mut Ui, window: WindowId, node: NodeId) {
    changed(ui, window, |scene| focus::focus(scene, Some(node), true));
}

// Selects all the text of a field.
pub fn select_all(ui: &mut Ui, window: WindowId, node: NodeId) {
    changed(ui, window, |scene| field::select_all(scene, node));
}

// Scrolls a viewport, or the nearest one holding the node, to an offset.
pub fn scroll_to(ui: &mut Ui, window: WindowId, node: NodeId, offset: f32) {
    changed(ui, window, |scene| {
        let own = scroll::nearest(scene, node).filter(|_| !scrolls(scene, node)).unwrap_or(node);
        scroll::scroll_to(scene, own, offset.max(0.0), false);
    });
}

// Scrolls the viewport under a point to an offset, falling back to the widest one there that can scroll.
pub fn scroll_at(ui: &mut Ui, window: WindowId, x: f32, y: f32, offset: f32) {
    changed(ui, window, |scene| {
        let hit = crate::input::hit(scene, x, y);
        let nearest = hit.and_then(|node| scroll::nearest(scene, node));
        let own = hit.filter(|node| scrolls(scene, *node)).or(nearest);
        let own = own.filter(|own| can_scroll(scene, *own)).or_else(|| widest_under(scene, x, y));
        if let Some(own) = own {
            scroll::scroll_to(scene, own, offset.max(0.0), false);
        }
    });
}

// Scrolls every viewport holding a node so the node is centred in view.
pub fn reveal(ui: &mut Ui, window: WindowId, node: NodeId) {
    changed(ui, window, |scene| {
        let mut child = node;
        while let Some(own) = scroll::nearest(scene, child) {
            scroll::centre_on(scene, own, child);
            child = own;
        }
    });
}

// Tells whether a viewport has room to scroll.
fn can_scroll(scene: &Scene, id: NodeId) -> bool {
    scroll::room(scene, id) > 0.0
}

// Returns the widest viewport under a point that can scroll.
fn widest_under(scene: &Scene, x: f32, y: f32) -> Option<NodeId> {
    let mut found: Vec<(NodeId, f32)> = Vec::new();
    let mut walk = vec![scene.root()];
    while let Some(at) = walk.pop() {
        walk.extend(scene.children(at).iter().copied());
        let Some(rect) = scrolls(scene, at).then(|| boxed(scene, at)).flatten() else {
            continue;
        };
        if x >= rect.x && x < rect.x + rect.w && y >= rect.y && y < rect.y + rect.h {
            found.push((at, rect.w * rect.h));
        }
    }
    found.sort_by(|a, b| b.1.total_cmp(&a.1));
    found.into_iter().map(|(id, _)| id).find(|id| can_scroll(scene, *id))
}

// Tells whether a node is a scroll viewport.
fn scrolls(scene: &Scene, node: NodeId) -> bool {
    matches!(scene.node(node).map(|node| &node.content), Some(crate::look::Content::Scroll(_)))
}

// Changes a window's scene and hands the views every event the change raised.
fn changed(ui: &mut Ui, window: WindowId, job: impl FnOnce(&mut Scene)) {
    let raised = stage::lend(ui, window, |_, scene, _| {
        job(scene);
        scene.raised()
    });
    for event in raised.unwrap_or_default() {
        surface::deliver(ui, window, WindowEvent::Input(event));
    }
    ui.mark();
}

// Puts every moving value of a window where the kit's clock has it now.
pub fn pose(ui: &mut Ui, window: WindowId) {
    let now = crate::clock::now();
    stage::lend(ui, window, |_, scene, _| scene.pose(now));
}

// Returns the window's root visual sized as asked, or nothing when the window is gone.
pub fn root(ui: &mut Ui, window: WindowId, size: (f32, f32)) -> Option<Visual> {
    let visual: Visual = surface::root(ui, window)?.cast().ok()?;
    visual.SetSize(Vector2 { X: size.0, Y: size.1 }).ok()?;
    Some(visual)
}

// Returns every open window.
pub fn windows(ui: &mut Ui) -> Vec<WindowId> {
    surface::panes(ui)
}
