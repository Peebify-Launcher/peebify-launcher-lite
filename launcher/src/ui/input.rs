// ------------ Input ------------
// Pointer, touch and keyboard of a drawing window: each message goes to the top layer, field, focus or scroll first.
// It also holds hit-testing, hover, press and click, capture, the cursor and dropped files.

use std::ops::Range;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetDoubleClickTime, GetKeyState, ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
    VIRTUAL_KEY, VK_APPS, VK_CONTROL, VK_F10, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SendMessageW, HTCLIENT, SM_CXDOUBLECLK, SM_CYDOUBLECLK, WHEEL_DELTA, WM_CAPTURECHANGED, WM_CHAR,
    WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_POINTERCAPTURECHANGED, WM_POINTERDOWN, WM_POINTERUP, WM_POINTERUPDATE,
    WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::event::{Cursor, Event, Focus, Hit, Input, Key, Mods, Phase};
use crate::look::{Clip, Content, Corners};
use crate::scene::{NodeId, NodeState, Property, Scene};
use crate::surface::{self, WindowEvent};
use crate::thread::{Message, Ui};
use crate::window::{self, WindowId};
use crate::{clipboard, drop, field, focus, ime, layer, scroll, stage, text, Rect};

pub(crate) const NOTCH: f32 = 100.0;
const ROW_SEARCH: usize = 8;
const FLAT: f32 = 1e-6;

// ------------ Routing ------------
// What a recorded message is to the views, in CSS px of the client area, and who is asked to take it first.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Button {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Routed {
    Key(Key),
    Unit(u16),
    Wheel { x: f32, y: f32, dy: f32, dx: f32 },
    Move { x: f32, y: f32 },
    Leave,
    Down { button: Button, x: f32, y: f32 },
    Up { button: Button, x: f32, y: f32 },
    Touch(touch::Contact),
    Lost { gaining: isize },
    Active(bool),
    Ime,
}

// Routes a window message to the scene, telling whether it was taken or changed anything.
pub(crate) fn message(ui: &mut Ui, window: WindowId, message: &Message) -> bool {
    let scale = window::scale(ui, window);
    let Some(routed) = routed(message, scale) else {
        return false;
    };
    stage::lend(ui, window, |ui, scene, _| route(ui, window, scene, message, routed)).unwrap_or(false)
}

// Hands a routed message to what takes it, then refocuses input methods and performs the pointer's acts.
fn route(ui: &mut Ui, window: WindowId, scene: &mut Scene, message: &Message, routed: Routed) -> bool {
    let mut pointer = take(ui, window);
    let before = focus::focused(scene);
    let mut acts = Vec::new();
    let taken = match routed {
        Routed::Key(key) => keyed(ui, window, scene, before, &key),
        Routed::Unit(unit) => typed(scene, before, pointer.unit(unit)),
        Routed::Wheel { x, y, dy, dx } => {
            let (dy, dx) = if dx == 0.0 && mods().shift { (0.0, dy) } else { (dy, dx) };
            wheel(scene, x, y, dy, dx)
        }
        Routed::Move { x, y } => {
            acts = moved(&mut pointer, scene, x, y);
            false
        }
        Routed::Leave => {
            acts = left(&mut pointer, scene);
            false
        }
        Routed::Down { button, x, y } => {
            let rules = double(window::scale(ui, window));
            acts = down(&mut pointer, scene, (button, x, y), crate::clock::now(), rules, mods());
            false
        }
        Routed::Up { button, x, y } => {
            acts = up(&mut pointer, scene, button, (x, y), mods());
            false
        }
        Routed::Touch(contact) => {
            let rules = double(window::scale(ui, window));
            acts = touch::contact(&mut pointer, scene, contact, crate::clock::now(), rules, mods());
            false
        }
        Routed::Lost { gaining } => {
            if window::hwnd(ui, window) != Some(gaining) {
                acts = lost(&mut pointer, scene);
            }
            false
        }
        Routed::Active(on) => {
            ime::active(ui, window, scene, before, on);
            true
        }
        Routed::Ime => {
            let node = field::composer(scene).or(before);
            node.is_some_and(|node| field::ime(ui, window, scene, node, message))
        }
    };
    let after = focus::focused(scene);
    if before != after {
        ime::refocus(ui, window, scene, before, after);
    }
    let changed = std::mem::take(&mut pointer.changed) || before != after || !acts.is_empty();
    put(ui, window, pointer);
    perform(ui, window, scene, acts);
    taken || changed
}

// Gives a key to a capture, a field menu, the top layer, the field or focus, else raises it.
fn keyed(ui: &mut Ui, window: WindowId, scene: &mut Scene, focused: Option<NodeId>, key: &Key) -> bool {
    if focus::capturing(scene) {
        scene.raise(Event::Key(*key));
        return true;
    }
    let menu = key.down && (key.vk == VK_APPS.0 || (key.vk == VK_F10.0 && key.mods.shift));
    if let Some(node) = focused.filter(|node| menu && is_field(scene, *node)) {
        clipboard::menu(ui, window, scene, node);
        return true;
    }
    let taken = layer::key(scene, key)
        || focused.is_some_and(|node| field::key(ui, window, scene, node, key))
        || focus::key(scene, key);
    if !taken {
        scene.raise(Event::Key(*key));
    }
    taken
}

// Types a character into the focused field, or raises it for the views when no field takes it.
fn typed(scene: &mut Scene, focused: Option<NodeId>, typed: Option<char>) -> bool {
    let Some(typed) = typed else {
        return false;
    };
    if focused.is_some_and(|node| field::char(scene, node, typed)) {
        return true;
    }
    scene.raise(Event::Char(typed));
    false
}

// Reads a window message as a key, character, wheel, pointer, touch, focus or input-method step in CSS px.
fn routed(message: &Message, scale: f32) -> Option<Routed> {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let (x, y) = (low(message.lparam) as f32 / scale, high(message.lparam) as f32 / scale);
    match message.id {
        WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP => Some(Routed::Key(key(message))),
        WM_CHAR => Some(Routed::Unit(message.wparam as u16)),
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
            let mut point = POINT { x: low(message.lparam), y: high(message.lparam) };
            let _ = unsafe { ScreenToClient(HWND(message.hwnd as _), &mut point) };
            let turned = high(message.wparam as isize) as f32 / WHEEL_DELTA as f32 * NOTCH;
            let (dy, dx) = if message.id == WM_MOUSEWHEEL { (-turned, 0.0) } else { (0.0, turned) };
            Some(Routed::Wheel { x: point.x as f32 / scale, y: point.y as f32 / scale, dy, dx })
        }
        WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_POINTERCAPTURECHANGED => {
            let mut point = POINT { x: low(message.lparam), y: high(message.lparam) };
            let _ = unsafe { ScreenToClient(HWND(message.hwnd as _), &mut point) };
            let at = (point.x as f32 / scale, point.y as f32 / scale);
            Some(Routed::Touch(touch::read(message.id, message.wparam, at)))
        }
        WM_MOUSEMOVE => Some(Routed::Move { x, y }),
        WM_MOUSELEAVE => Some(Routed::Leave),
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => Some(Routed::Down { button: Button::Left, x, y }),
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => Some(Routed::Down { button: Button::Right, x, y }),
        WM_MBUTTONDOWN => Some(Routed::Down { button: Button::Middle, x, y }),
        WM_LBUTTONUP => Some(Routed::Up { button: Button::Left, x, y }),
        WM_RBUTTONUP => Some(Routed::Up { button: Button::Right, x, y }),
        WM_CAPTURECHANGED => Some(Routed::Lost { gaining: message.lparam }),
        WM_SETFOCUS => Some(Routed::Active(true)),
        WM_KILLFOCUS => Some(Routed::Active(false)),
        _ if ime::takes(message) => Some(Routed::Ime),
        _ => None,
    }
}

// Returns which of Ctrl, Alt, Shift and Windows are held right now.
fn mods() -> Mods {
    let held = |key: VIRTUAL_KEY| unsafe { GetKeyState(i32::from(key.0)) } < 0;
    Mods { ctrl: held(VK_CONTROL), alt: held(VK_MENU), shift: held(VK_SHIFT), win: held(VK_LWIN) || held(VK_RWIN) }
}

// Reads a key message as its key, scan code, direction, repeat, system flag and held modifiers.
fn key(message: &Message) -> Key {
    Key {
        vk: message.wparam as u16,
        scan: ((message.lparam >> 16) & 0xFF) as u16,
        down: matches!(message.id, WM_KEYDOWN | WM_SYSKEYDOWN),
        repeat: message.lparam & (1 << 30) != 0,
        system: matches!(message.id, WM_SYSKEYDOWN | WM_SYSKEYUP),
        mods: mods(),
    }
}

// Returns the signed low word of a message parameter.
fn low(value: isize) -> i32 {
    i32::from(value as u16 as i16)
}

// Returns the signed high word of a message parameter.
fn high(value: isize) -> i32 {
    i32::from((value >> 16) as u16 as i16)
}

// Returns the system's double-click time and reach, in CSS px for the window's scale.
fn double(scale: f32) -> Double {
    let time = Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }));
    let (wide, tall) = unsafe { (GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK)) };
    let scale = scale.max(f32::MIN_POSITIVE);
    Double { time, reach: (wide as f32 / 2.0 / scale, tall as f32 / 2.0 / scale) }
}

// ------------ The Pointer ------------
// What a window knows of its pointer between messages, kept per window outside the scene.
// It also keeps half a surrogate pair typed, until the other half arrives.

#[derive(Clone, Copy, Debug, PartialEq)]
struct Press {
    node: NodeId,
    button: Button,
    count: u8,
    field: bool,
    drag: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Down {
    node: Option<NodeId>,
    x: f32,
    y: f32,
    at: Instant,
    count: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Double {
    time: Duration,
    reach: (f32, f32),
}

#[derive(Clone, Debug, PartialEq)]
enum Act {
    Capture,
    Release,
    Track,
    Cursor(Cursor),
    FieldPress { node: NodeId, x: f32, y: f32, count: u8, shift: bool },
    FieldDrag { node: NodeId, x: f32, y: f32 },
    FieldLift { node: NodeId },
    FieldMenu { node: NodeId },
}

#[derive(Default)]
struct Pointer {
    at: Option<(f32, f32)>,
    hovered: Vec<NodeId>,
    held: Vec<NodeId>,
    pressed: Option<Press>,
    last: Option<Down>,
    captured: Option<NodeId>,
    tracking: bool,
    cursor: Cursor,
    high: Option<u16>,
    changed: bool,
    link: Option<(NodeId, u32)>,
    finger: Option<touch::Finger>,
}

#[derive(Default)]
struct Pointers(Vec<(WindowId, Pointer)>);

// Takes the window's pointer state out of the store, or a fresh one.
fn take(ui: &mut Ui, window: WindowId) -> Pointer {
    let pointers = &mut ui.slot::<Pointers>().0;
    match pointers.iter().position(|(kept, _)| *kept == window) {
        Some(at) => pointers.remove(at).1,
        None => Pointer::default(),
    }
}

// Puts the window's pointer state back, dropping the state of windows that are gone.
fn put(ui: &mut Ui, window: WindowId, pointer: Pointer) {
    let open: Vec<WindowId> = ui.slot::<Pointers>().0.iter().map(|(kept, _)| *kept).collect();
    let gone: Vec<WindowId> = open.into_iter().filter(|kept| window::hwnd(ui, *kept).is_none()).collect();
    let pointers = &mut ui.slot::<Pointers>().0;
    pointers.retain(|(kept, _)| !gone.contains(kept));
    pointers.push((window, pointer));
}

impl Pointer {
    // Turns a typed UTF-16 unit into a character, holding a high surrogate until its pair arrives.
    fn unit(&mut self, unit: u16) -> Option<char> {
        match unit {
            0xD800..=0xDBFF => {
                self.high = Some(unit);
                None
            }
            0xDC00..=0xDFFF => char::decode_utf16([self.high.take()?, unit]).next()?.ok(),
            _ => {
                self.high = None;
                char::from_u32(u32::from(unit))
            }
        }
    }

    // Counts presses on the same node within the double-click time and reach, starting over otherwise.
    fn count(&mut self, node: Option<NodeId>, (x, y): (f32, f32), now: Instant, double: Double) -> u8 {
        let again = self.last.filter(|last| {
            last.node == node
                && now.saturating_duration_since(last.at) <= double.time
                && (x - last.x).abs() <= double.reach.0
                && (y - last.y).abs() <= double.reach.1
        });
        let count = again.map_or(1, |last| last.count.saturating_add(1));
        self.last = Some(Down { node, x, y, at: now, count });
        count
    }
}

// ------------ Pointer Rules ------------
// Hover and press follow the node under the pointer and its box ancestors; a click is a release on the pressed node.
// A capture a view asked for takes every move and ends with the next press.

// Moves the pointer: starts leave tracking, sends drags or a field's selection, and updates hover.
fn moved(pointer: &mut Pointer, scene: &mut Scene, x: f32, y: f32) -> Vec<Act> {
    let mut acts = Vec::new();
    pointer.at = Some((x, y));
    if !pointer.tracking {
        pointer.tracking = true;
        acts.push(Act::Track);
    }
    match (pointer.captured, pointer.pressed) {
        (Some(node), _) => scene.raise(Event::Drag { node, phase: Phase::Move, x, y }),
        (None, Some(press)) if press.field => acts.push(Act::FieldDrag { node: press.node, x, y }),
        (None, Some(press)) if press.drag => scene.raise(Event::Drag { node: press.node, phase: Phase::Move, x, y }),
        _ => {}
    }
    acts.extend(over(pointer, scene, x, y));
    acts
}

// Updates hover, link underline and cursor for the point, keeping hover on a held node.
fn over(pointer: &mut Pointer, scene: &mut Scene, x: f32, y: f32) -> Vec<Act> {
    let mut acts = Vec::new();
    if scroll::point(scene, Some((x, y))) {
        pointer.changed = true;
    }
    let held = pointer.captured.or(pointer.pressed.filter(|press| press.drag || press.field).map(|press| press.node));
    let found = probe(scene, x, y);
    let over = held.or(found.target);
    set_hover(pointer, scene, chain(scene, over));
    let aimed = over.or(found.under);
    let link = aimed.and_then(|node| link_under(scene, node, x, y));
    hover_link(pointer, scene, link);
    let cursor = if link.is_some() { Cursor::Pointer } else { cursor_of(scene, aimed) };
    if cursor != pointer.cursor {
        pointer.cursor = cursor;
        acts.push(Act::Cursor(cursor));
    }
    acts
}

// Returns the link run under the point in a text node, if there is one.
fn link_under(scene: &Scene, node: NodeId, x: f32, y: f32) -> Option<(NodeId, u32)> {
    let Some(Content::Text(look)) = scene.content(node) else {
        return None;
    };
    let (lx, ly) = local(scene, node, x, y)?;
    text::hit_run(look, scene.scale, lx, ly).map(|link| (node, link))
}

// Moves the brightened link underline to the link under the pointer, or clears it.
fn hover_link(pointer: &mut Pointer, scene: &mut Scene, link: Option<(NodeId, u32)>) {
    if link == pointer.link {
        return;
    }
    if let Some((old, _)) = pointer.link {
        scene.hover_link(old, None);
    }
    if let Some((node, at)) = link {
        scene.hover_link(node, Some(at));
    }
    pointer.link = link;
}

// Forgets the pointer as it leaves the window, clearing hover, the link and the cursor.
fn left(pointer: &mut Pointer, scene: &mut Scene) -> Vec<Act> {
    (pointer.at, pointer.tracking) = (None, false);
    if scroll::point(scene, None) {
        pointer.changed = true;
    }
    set_hover(pointer, scene, Vec::new());
    hover_link(pointer, scene, None);
    if pointer.cursor == Cursor::Default {
        return Vec::new();
    }
    pointer.cursor = Cursor::Default;
    vec![Act::Cursor(Cursor::Default)]
}

// Presses a button: ends a capture, focuses the owner, marks the press and starts a drag or selection.
fn down(
    pointer: &mut Pointer,
    scene: &mut Scene,
    (button, x, y): (Button, f32, f32),
    now: Instant,
    double: Double,
    mods: Mods,
) -> Vec<Act> {
    let at = (x, y);
    let mut acts = moved(pointer, scene, x, y);
    if let Some(node) = pointer.captured.take() {
        scene.raise(Event::Drag { node, phase: Phase::End, x: at.0, y: at.1 });
        acts.push(Act::Release);
        return acts;
    }
    if pointer.pressed.is_some() {
        return acts;
    }
    layer::pressed_outside(scene, at.0, at.1);
    if button == Button::Middle {
        return acts;
    }
    let target = probe(scene, at.0, at.1).target;
    let count = match button {
        Button::Left => pointer.count(target, at, now, double),
        _ => {
            pointer.last = None;
            1
        }
    };
    if target.is_some_and(|node| scene.input(node).refused()) {
        return acts;
    }
    focus::focus(scene, target.and_then(|node| owner(scene, node)), false);
    let Some(node) = target else {
        return acts;
    };
    let left = button == Button::Left;
    let (field, drag) = (left && is_field(scene, node), left && scene.input(node).drag);
    pointer.pressed = Some(Press { node, button, count, field, drag });
    pointer.changed = true;
    if !left {
        return acts;
    }
    pointer.held = chain(scene, Some(node));
    for held in pointer.held.clone() {
        mark(scene, held, |state| state.pressed = true);
        scene.raise(Event::Press { node: held, on: true });
    }
    if field {
        acts.push(Act::Capture);
        acts.push(Act::FieldPress { node, x, y, count, shift: mods.shift });
    } else if drag {
        scene.raise(Event::Drag { node, phase: Phase::Start, x: at.0, y: at.1 });
        acts.push(Act::Capture);
    }
    acts
}

// Releases a button, ending its drag or selection, and clicks or opens a menu only on the pressed node.
fn up(pointer: &mut Pointer, scene: &mut Scene, button: Button, at: (f32, f32), mods: Mods) -> Vec<Act> {
    let mut acts = moved(pointer, scene, at.0, at.1);
    let Some(press) = pointer.pressed.filter(|press| press.button == button) else {
        return acts;
    };
    pointer.pressed = None;
    pointer.changed = true;
    let target = probe(scene, at.0, at.1).target;
    unpress(pointer, scene);
    if press.field {
        acts.extend([Act::FieldLift { node: press.node }, Act::Release]);
    } else if press.drag {
        scene.raise(Event::Drag { node: press.node, phase: Phase::End, x: at.0, y: at.1 });
        acts.push(Act::Release);
    }
    acts.extend(over(pointer, scene, at.0, at.1));
    if target != Some(press.node) {
        return acts;
    }
    match button {
        Button::Left => scene.raise(Event::Click { node: press.node, count: press.count, mods }),
        Button::Right if is_field(scene, press.node) => acts.push(Act::FieldMenu { node: press.node }),
        Button::Right => scene.raise(Event::Context { node: press.node, x: at.0, y: at.1 }),
        Button::Middle => {}
    }
    acts
}

// Cancels the drag and press when the window loses the pointer capture.
fn lost(pointer: &mut Pointer, scene: &mut Scene) -> Vec<Act> {
    let (x, y) = pointer.at.unwrap_or_default();
    let mut acts = Vec::new();
    if let Some(node) = pointer.captured.take() {
        scene.raise(Event::Drag { node, phase: Phase::Cancel, x, y });
    }
    if let Some(press) = pointer.pressed.take() {
        pointer.changed = true;
        unpress(pointer, scene);
        if press.drag {
            scene.raise(Event::Drag { node: press.node, phase: Phase::Cancel, x, y });
        }
        if press.field {
            acts.push(Act::FieldLift { node: press.node });
        }
    }
    acts
}

// Tests hover again where the pointer is, or does nothing while it is outside.
fn hover(pointer: &mut Pointer, scene: &mut Scene) -> Vec<Act> {
    match pointer.at {
        Some((x, y)) => over(pointer, scene, x, y),
        None => Vec::new(),
    }
}

// Clears the pressed state from every node of the held chain, raising each release.
fn unpress(pointer: &mut Pointer, scene: &mut Scene) {
    for held in std::mem::take(&mut pointer.held) {
        mark(scene, held, |state| state.pressed = false);
        scene.raise(Event::Press { node: held, on: false });
    }
}

// Changes the hovered chain, raising hover off and on only for nodes that changed.
fn set_hover(pointer: &mut Pointer, scene: &mut Scene, hovered: Vec<NodeId>) {
    if hovered == pointer.hovered {
        return;
    }
    for gone in pointer.hovered.iter().filter(|node| !hovered.contains(node)) {
        mark(scene, *gone, |state| state.hovered = false);
        scene.raise(Event::Hover { node: *gone, on: false });
    }
    for came in hovered.iter().filter(|node| !pointer.hovered.contains(node)) {
        mark(scene, *came, |state| state.hovered = true);
        scene.raise(Event::Hover { node: *came, on: true });
    }
    pointer.hovered = hovered;
    pointer.changed = true;
}

// Changes one node's state through the given edit.
fn mark(scene: &mut Scene, node: NodeId, change: impl FnOnce(&mut NodeState)) {
    let mut state = scene.state(node);
    change(&mut state);
    scene.set_state(node, state);
}

// Returns the node and its ancestors that take the pointer as a box and are not disabled.
fn chain(scene: &Scene, from: Option<NodeId>) -> Vec<NodeId> {
    let mut found = Vec::new();
    let mut at = from;
    while let Some(node) = at {
        let input = scene.input(node);
        if input.hit == Hit::Box && !input.disabled {
            found.push(node);
        }
        at = scene.parent(node);
    }
    found
}

// Returns the nearest focusable node at or above a node, skipping disabled ones.
fn owner(scene: &Scene, from: NodeId) -> Option<NodeId> {
    let mut at = Some(from);
    while let Some(node) = at {
        let input = scene.input(node);
        if input.focus != Focus::None && !input.refused() {
            return Some(node);
        }
        at = scene.parent(node);
    }
    None
}

// Returns the first cursor a node or its ancestors ask for, or the default.
fn cursor_of(scene: &Scene, from: Option<NodeId>) -> Cursor {
    let mut at = from;
    while let Some(node) = at {
        let cursor = scene.input(node).cursor;
        if cursor != Cursor::Default {
            return cursor;
        }
        at = scene.parent(node);
    }
    Cursor::Default
}

// Tells whether a node is a text field.
fn is_field(scene: &Scene, node: NodeId) -> bool {
    matches!(scene.content(node), Some(Content::Field(_)))
}

// Tells whether a node is a scroll box.
fn is_scroll(scene: &Scene, node: NodeId) -> bool {
    matches!(scene.content(node), Some(Content::Scroll(_)))
}

// Scrolls the nearest scroll box under the point by the wheel, raising Wheel when it moved.
fn wheel(scene: &mut Scene, x: f32, y: f32, dy: f32, dx: f32) -> bool {
    let mut at = probe(scene, x, y).under;
    while let Some(node) = at.filter(|node| !is_scroll(scene, *node)) {
        at = scene.parent(node);
    }
    let Some(node) = at else {
        return false;
    };
    let taken = scroll::wheel(scene, node, dy, dx);
    if taken {
        scene.raise(Event::Wheel { node, dy, dx });
    }
    taken
}

// ------------ Doing What The Rules Ask ------------
// The acts the rules leave for the window: capture and its release, the leave watch and the cursor as effects,
// and a field's press, drag, release and menu.

// Carries out the pointer acts for the window: capture, release, leave tracking, cursor and field edits.
fn perform(ui: &mut Ui, window: WindowId, scene: &mut Scene, acts: Vec<Act>) {
    let Some(hwnd) = window::hwnd(ui, window) else {
        return;
    };
    for act in acts {
        if crate::probe::driven() && matches!(act, Act::Capture | Act::Release | Act::Track) {
            continue;
        }
        match act {
            Act::Cursor(cursor) if crate::probe::driven() => window::set_cursor(ui, window, cursor),
            Act::Capture => ui.effect(move || unsafe { SetCapture(HWND(hwnd as _)) }, |_, _| {}),
            Act::Release => ui.effect(|| unsafe { ReleaseCapture() }, |_, _| {}),
            Act::Track => {
                let mut asked = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: HWND(hwnd as _),
                    dwHoverTime: 0,
                };
                let _ = unsafe { TrackMouseEvent(&mut asked) };
            }
            Act::Cursor(cursor) => {
                window::set_cursor(ui, window, cursor);
                let asked = LPARAM(HTCLIENT as isize | ((WM_MOUSEMOVE as isize) << 16));
                let from = WPARAM(hwnd as usize);
                let shown = move || unsafe { SendMessageW(HWND(hwnd as _), WM_SETCURSOR, Some(from), Some(asked)) };
                ui.effect(shown, |_, _| {});
            }
            Act::FieldPress { node, x, y, count, shift } => press(ui, window, scene, node, (x, y), count, shift),
            Act::FieldDrag { node, x, y } => drag(scene, node, (x, y)),
            Act::FieldLift { node } => lift(scene, node),
            Act::FieldMenu { node } => clipboard::menu(ui, window, scene, node),
        }
    }
}

// Runs a job on the window's scene later, delivering its raised events and marking a flush when needed.
pub(crate) fn later(ui: &mut Ui, window: WindowId, job: impl FnOnce(&mut Ui, &mut Scene) -> bool) {
    let Some((changed, raised)) = stage::lend(ui, window, |ui, scene, _| (job(ui, scene), scene.raised())) else {
        return;
    };
    let told = !raised.is_empty();
    for event in raised {
        surface::deliver(ui, window, WindowEvent::Input(event));
    }
    if changed || told {
        ui.mark();
    }
}

// ------------ A Field Under The Pointer ------------
// A press while composing first asks the input method to finish and is replayed once it has.

// Presses a field, holding the press until the input method finishes when it is composing.
fn press(ui: &mut Ui, window: WindowId, scene: &mut Scene, node: NodeId, at: (f32, f32), count: u8, shift: bool) {
    let pending = field::Pending { at, count, shift };
    if field::editing(scene, node, |editor| editor.complete()).unwrap_or(false) {
        field::editing(scene, node, |editor| editor.pending = Some(pending));
        ime::finish(ui, window, node);
        return;
    }
    pressed(scene, node, pending);
    field::editing(scene, node, |editor| editor.dragging = count == 1);
}

// Places the caret for a press: moves it, selects the word, or selects all for three presses.
pub(crate) fn pressed(scene: &mut Scene, node: NodeId, pending: field::Pending) {
    let Some(look) = field::look_of(scene, node) else {
        return;
    };
    let at = index_at(scene, node, &look, pending.at);
    field::editing(scene, node, |editor| match pending.count {
        1 => editor.move_to(at, pending.shift),
        2 => editor.select_word(at, look.mask),
        _ => editor.select_all(),
    });
}

// Extends a field's selection to the point while a single-press drag is on.
fn drag(scene: &mut Scene, node: NodeId, at: (f32, f32)) {
    let Some(look) = field::look_of(scene, node) else {
        return;
    };
    if !field::editing(scene, node, |editor| editor.dragging).unwrap_or(false) {
        return;
    }
    let at = index_at(scene, node, &look, at);
    field::editing(scene, node, |editor| {
        if editor.caret != at {
            editor.move_to(at, true);
        }
    });
}

// Ends a field's selection drag.
fn lift(scene: &mut Scene, node: NodeId) {
    field::editing(scene, node, |editor| editor.dragging = false);
}

// Returns the text index under a point in a field, or its caret when the point cannot be mapped.
fn index_at(scene: &Scene, node: NodeId, look: &field::FieldLook, at: (f32, f32)) -> usize {
    let Some((x, _)) = local(scene, node, at.0, at.1) else {
        return field::editing(scene, node, |editor| editor.caret).unwrap_or(0);
    };
    let (scale, width) = (scene.scale, field::extent(scene, node));
    let found = field::editing(scene, node, |editor| {
        let geo = field::geometry(editor, look, width, scale)?;
        let drawn = text::point_at(&geo.layout, x * scale - geo.x, geo.line / 2.0);
        Some(field::unmap(&geo.map, drawn).min(editor.text.len()))
    });
    found.flatten().unwrap_or(0)
}

// ------------ Hit-Testing ------------
// Hit-testing runs top-down in paint order through boxes, corners, clips, transforms and a scroll's laid rows.
// A bare group that only holds children is seen through, so the wheel and cursor start below it.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Found {
    target: Option<NodeId>,
    under: Option<NodeId>,
}

// Returns the topmost node under the point that takes the pointer.
pub fn hit(scene: &Scene, x: f32, y: f32) -> Option<NodeId> {
    probe(scene, x, y).target
}

// Returns the topmost node under the point that draws or takes the pointer, for the wheel and cursor.
pub(crate) fn under(scene: &Scene, x: f32, y: f32) -> Option<NodeId> {
    probe(scene, x, y).under
}

// Hit-tests the whole tree at a point, returning both the target and the node under it.
fn probe(scene: &Scene, x: f32, y: f32) -> Found {
    let mut found = Found::default();
    seek(scene, scene.root(), x, y, &mut found);
    found
}

// Hit-tests a node and its children top-down, telling whether a target was found.
fn seek(scene: &Scene, id: NodeId, x: f32, y: f32, found: &mut Found) -> bool {
    let input = *scene.input(id);
    if input.hit == Hit::None {
        return false;
    }
    let (Some(size), Some((lx, ly))) = (size(scene, id), local(scene, id, x, y)) else {
        return false;
    };
    let inside = within(lx, ly, size) && rounded(lx, ly, size, corners(scene.content(id)));
    if cuts(scene, id) && !in_clip(scene, id, lx, ly, size) {
        return false;
    }
    if !input.refused() {
        let (children, tops) = (scene.children(id), scene.tops(id));
        let band = &children[rows(scene, id, ly)];
        let under = band.iter().filter(|child| !tops.contains(child));
        let order = under.chain(tops.iter().filter(|top| band.contains(top)));
        for child in order.rev() {
            if seek(scene, *child, x, y, found) {
                return true;
            }
        }
    }
    if !inside {
        return false;
    }
    if !see_through(scene, id, &input) {
        found.under = found.under.or(Some(id));
    }
    if input.hit == Hit::Box {
        found.target = Some(id);
        return true;
    }
    false
}

// Tells whether a node is a bare group the pointer passes through.
fn see_through(scene: &Scene, id: NodeId, input: &Input) -> bool {
    input.hit == Hit::Children && input.cursor == Cursor::Default && matches!(scene.content(id), Some(Content::Group))
}

// Returns a node's laid size, or its set size before layout.
fn size(scene: &Scene, id: NodeId) -> Option<(f32, f32)> {
    scene.node(id).map(|node| {
        let rect = node.laid.unwrap_or(node.rect);
        (rect.w, rect.h)
    })
}

// Maps a window point into a node's own space, or none when its transform is flat.
pub(crate) fn local(scene: &Scene, id: NodeId, x: f32, y: f32) -> Option<(f32, f32)> {
    let world = scene.world(id);
    let det = world.M11 * world.M22 - world.M12 * world.M21;
    if !det.is_finite() || det.abs() < FLAT {
        return None;
    }
    let (dx, dy) = (x - world.M31, y - world.M32);
    Some(((dx * world.M22 - dy * world.M21) / det, (dy * world.M11 - dx * world.M12) / det))
}

// Tells whether a point lies inside a box of the size from its origin.
fn within(x: f32, y: f32, (w, h): (f32, f32)) -> bool {
    x >= 0.0 && y >= 0.0 && x < w && y < h
}

// Tells whether a point inside a box also lies inside its rounded corners.
fn rounded(x: f32, y: f32, (w, h): (f32, f32), corners: Corners) -> bool {
    let (left, top) = (x < w / 2.0, y < h / 2.0);
    let radius = match (left, top) {
        (true, true) => corners.tl,
        (false, true) => corners.tr,
        (false, false) => corners.br,
        (true, false) => corners.bl,
    };
    let radius = radius.min(w / 2.0).min(h / 2.0);
    if radius <= 0.0 {
        return true;
    }
    let (cx, cy) = (if left { radius } else { w - radius }, if top { radius } else { h - radius });
    let outside_x = if left { x < cx } else { x > cx };
    let outside_y = if top { y < cy } else { y > cy };
    !(outside_x && outside_y) || (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius
}

// Returns the corner radii of a node's content, square for content without corners.
fn corners(content: Option<&Content>) -> Corners {
    match content {
        Some(Content::Box(look)) => look.radius,
        Some(Content::Glass(look)) => look.radius,
        Some(Content::Image(look)) => look.radius,
        Some(Content::Video(look)) => look.radius,
        _ => Corners::default(),
    }
}

// Returns the resting value of a node's moved property, or none when it is not moved.
fn rest(scene: &Scene, id: NodeId, property: Property) -> Option<f32> {
    let node = scene.node(id)?;
    match property {
        Property::OffsetY => Some(node.lift.rest),
        _ => node.moved.iter().find(|(kept, _)| *kept == property).map(|(_, driven)| driven.rest),
    }
}

// Tells whether a node cuts its children by a shaped clip or as a scroll box.
fn cuts(scene: &Scene, id: NodeId) -> bool {
    matches!(scene.clip(id), Clip::Rounded(_) | Clip::Circle { .. } | Clip::Morph { .. }) || is_scroll(scene, id)
}

// Tells whether a point lies inside a node's clip, following a moving circle or morph at rest.
fn in_clip(scene: &Scene, id: NodeId, x: f32, y: f32, size: (f32, f32)) -> bool {
    match scene.clip(id) {
        Clip::Rounded(corners) => within(x, y, size) && rounded(x, y, size, *corners),
        Clip::Circle { x: cx, y: cy, r } => {
            let r = rest(scene, id, Property::ClipRadius).unwrap_or(*r);
            (x - cx).powi(2) + (y - cy).powi(2) <= r * r
        }
        Clip::Morph { from, to } => {
            let t = rest(scene, id, Property::ClipProgress).unwrap_or(0.0);
            let mix = |a: f32, b: f32| a + (b - a) * t;
            let (a, b) = (from.0, to.0);
            let rect = Rect { x: mix(a.x, b.x), y: mix(a.y, b.y), w: mix(a.w, b.w), h: mix(a.h, b.h) };
            let (lx, ly) = (x - rect.x, y - rect.y);
            within(lx, ly, (rect.w, rect.h)) && rounded(lx, ly, (rect.w, rect.h), Corners::all(mix(from.1, to.1)))
        }
        _ => within(x, y, size),
    }
}

// Returns the children whose laid bands may hold the point, for long scroll lists, or all of them.
fn rows(scene: &Scene, id: NodeId, y: f32) -> Range<usize> {
    let children = scene.children(id);
    let all = 0..children.len();
    let listed = is_scroll(scene, id) || scene.parent(id).is_some_and(|parent| is_scroll(scene, parent));
    if !listed || children.len() < ROW_SEARCH {
        return all;
    }
    let mut bands: Vec<(f32, f32)> = Vec::with_capacity(children.len());
    for child in children {
        let Some((laid, lift)) = scene.node(*child).and_then(|node| Some((node.laid?, node.lift.rest))) else {
            return all;
        };
        let band = (laid.y + lift, laid.y + lift + laid.h);
        if bands.last().is_some_and(|last| band.0 < last.0 || band.1 < last.1) {
            return all;
        }
        bands.push(band);
    }
    let first = bands.partition_point(|band| band.1 <= y);
    let last = bands.partition_point(|band| band.0 <= y);
    first..last.max(first)
}

// ------------ Asking About The Pointer ------------
// What views ask of a window's pointer: holding it for a node, letting it go, where it is, testing it again after
// content moved under it, and whether dropped files are taken.

// Holds the pointer for a node, so it gets every move until the next press.
pub fn capture(ui: &mut Ui, window: WindowId, node: NodeId) {
    let mut pointer = take(ui, window);
    pointer.captured = Some(node);
    put(ui, window, pointer);
    if let Some(hwnd) = window::hwnd(ui, window) {
        ui.effect(move || unsafe { SetCapture(HWND(hwnd as _)) }, |_, _| {});
    }
}

// Lets a view's pointer capture go, if it held one.
pub fn release(ui: &mut Ui, window: WindowId) {
    let mut pointer = take(ui, window);
    let held = pointer.captured.take().is_some();
    put(ui, window, pointer);
    if held {
        ui.effect(|| unsafe { ReleaseCapture() }, |_, _| {});
    }
}

// Returns where the pointer is in the window, or none while it is outside.
pub fn pointer(ui: &mut Ui, window: WindowId) -> Option<(f32, f32)> {
    let pointer = take(ui, window);
    let at = pointer.at;
    put(ui, window, pointer);
    at
}

// Tests hover again after content moved under a still pointer.
pub fn rehover(ui: &mut Ui, window: WindowId) {
    later(ui, window, |ui, scene| {
        let mut pointer = take(ui, window);
        let acts = hover(&mut pointer, scene);
        let changed = std::mem::take(&mut pointer.changed) || !acts.is_empty();
        put(ui, window, pointer);
        perform(ui, window, scene, acts);
        changed
    });
}

// Turns dropping files on the window on or off.
pub fn accept_files(ui: &mut Ui, window: WindowId, on: bool) {
    if on {
        drop::register(ui, window);
    } else {
        drop::revoke(ui, window);
    }
}

mod touch;

// ------------ Tests ------------
// Message routing, the hit-test against a brute-force walk, and the pointer rules for clicks, hover and drags.

#[cfg(test)]
mod tests;
