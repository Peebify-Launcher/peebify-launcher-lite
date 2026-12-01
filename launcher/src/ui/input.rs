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
    GetSystemMetrics, SendMessageW, HTCLIENT, POINTER_MESSAGE_FLAG_CANCELED, SM_CXDOUBLECLK, SM_CYDOUBLECLK,
    WHEEL_DELTA, WM_CAPTURECHANGED, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_POINTERCAPTURECHANGED, WM_POINTERDOWN,
    WM_POINTERUP, WM_POINTERUPDATE, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETFOCUS,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::event::{Cursor, Event, Focus, Hit, Input, Key, Mods, Phase};
use crate::look::{Clip, Content, Corners};
use crate::scene::{NodeId, NodeState, Property, Scene};
use crate::scroll::{self, Axis};
use crate::surface::{self, WindowEvent};
use crate::thread::{Message, Ui};
use crate::window::{self, WindowId};
use crate::{clipboard, drop, field, focus, ime, layer, stage, text, Rect};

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
    Touch(Contact),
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
            acts = touch_contact(&mut pointer, scene, contact, crate::clock::now(), rules, mods());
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
            Some(Routed::Touch(read(message.id, message.wparam, at)))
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
    finger: Option<Finger>,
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

// ------------ Touch ------------
// One finger on a window from Windows' touch pointer messages: a tap clicks, a held tap opens the context menu.
// A slide pans and flings the viewport under it, and a finger on a field or a dragged node acts as the mouse.

const SLOP: f32 = 10.0;
const HOLD: Duration = Duration::from_millis(500);
const REACH: f32 = 12.0;
const SAMPLED: Duration = Duration::from_millis(100);
const SAMPLES: usize = 16;
const SHORTEST_SAMPLE: f32 = 8.0;
const SLOWEST: f32 = 0.25;
const REBASE: f32 = 1.0;

// ------------ Contacts ------------
// What a touch pointer message is: the finger's id, where it is in CSS px of the client area, and whether it came
// down, slid, lifted or was taken away (a cancelled message or a lost capture).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Touched {
    Down,
    Slide,
    Lift,
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Contact {
    touched: Touched,
    id: u32,
    x: f32,
    y: f32,
}

// Turns a touch pointer message into a contact, treating a cancelled message as a lost finger.
fn read(message: u32, wparam: usize, (x, y): (f32, f32)) -> Contact {
    let cancelled = (wparam >> 16) as u32 & POINTER_MESSAGE_FLAG_CANCELED != 0;
    let touched = match message {
        _ if cancelled => Touched::Lost,
        WM_POINTERDOWN => Touched::Down,
        WM_POINTERUPDATE => Touched::Slide,
        WM_POINTERUP => Touched::Lift,
        _ => Touched::Lost,
    };
    Contact { touched, id: (wparam & 0xFFFF) as u32, x, y }
}

// ------------ The Finger ------------
// The one finger followed until it lifts, others left alone. It waits until it slides past the slop or lifts.
// A finger that lands on a gliding viewport only stops it, and a pan is rebased when an end stops the viewport.

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Waiting { caught: bool },
    Mouse,
    Pan { view: NodeId, axis: Axis, origin: f32 },
    Spent,
}

#[derive(Clone, Debug, PartialEq)]
struct Finger {
    id: u32,
    start: (f32, f32),
    began: Instant,
    mode: Mode,
    trail: Vec<(Instant, f32, f32)>,
}

impl Finger {
    // Adds a point to the finger's trail, keeping only the most recent samples.
    fn mark(&mut self, now: Instant, (x, y): (f32, f32)) {
        self.trail.push((now, x, y));
        if self.trail.len() > SAMPLES {
            self.trail.remove(0);
        }
    }
}

// Routes a contact to the followed finger, ignoring any other finger while one is down.
fn touch_contact(
    pointer: &mut Pointer,
    scene: &mut Scene,
    contact: Contact,
    now: Instant,
    rules: Double,
    mods: Mods,
) -> Vec<Act> {
    let at = (contact.x, contact.y);
    let ours = pointer.finger.as_ref().is_some_and(|finger| finger.id == contact.id);
    match contact.touched {
        Touched::Down if pointer.finger.is_none() => touched(pointer, scene, contact.id, at, now, rules, mods),
        _ if !ours => Vec::new(),
        Touched::Down | Touched::Slide => slid(pointer, scene, at, now),
        Touched::Lift => lifted(pointer, scene, at, now, rules, mods),
        Touched::Lost => taken(pointer, scene),
    }
}

// Starts following a finger, pressing at once as the mouse when it lands on a field or a draggable node.
fn touched(
    pointer: &mut Pointer,
    scene: &mut Scene,
    id: u32,
    at: (f32, f32),
    now: Instant,
    rules: Double,
    mods: Mods,
) -> Vec<Act> {
    let found = probe(scene, at.0, at.1);
    let caught = found.under.is_some_and(|node| scroll::catch(scene, node));
    let mouse = found.target.is_some_and(|node| is_field(scene, node) || scene.input(node).drag);
    let mode = if mouse { Mode::Mouse } else { Mode::Waiting { caught } };
    pointer.finger = Some(Finger { id, start: at, began: now, mode, trail: vec![(now, at.0, at.1)] });
    pointer.changed |= caught;
    if mouse {
        return down(pointer, scene, (Button::Left, at.0, at.1), now, reach(rules), mods);
    }
    Vec::new()
}

// Moves the finger, turning it into a pan once it slides past the slop or moving the mouse in mouse mode.
fn slid(pointer: &mut Pointer, scene: &mut Scene, at: (f32, f32), now: Instant) -> Vec<Act> {
    let Some(mut finger) = pointer.finger.take() else {
        return Vec::new();
    };
    finger.mark(now, at);
    let (dx, dy) = (finger.start.0 - at.0, finger.start.1 - at.1);
    let mut acts = Vec::new();
    match finger.mode {
        Mode::Mouse => acts = moved(pointer, scene, at.0, at.1),
        Mode::Waiting { .. } if dx.hypot(dy) > SLOP => {
            finger.mode = pan(scene, finger.start, dy, dx);
            follow(pointer, scene, &mut finger, at);
        }
        Mode::Pan { .. } => follow(pointer, scene, &mut finger, at),
        _ => {}
    }
    pointer.finger = Some(finger);
    acts
}

// Ends the finger with a click, a right click when held, a fling, or nothing for a caught glide.
fn lifted(
    pointer: &mut Pointer,
    scene: &mut Scene,
    at: (f32, f32),
    now: Instant,
    rules: Double,
    mods: Mods,
) -> Vec<Act> {
    let Some(mut finger) = pointer.finger.take() else {
        return Vec::new();
    };
    finger.mark(now, at);
    match finger.mode {
        Mode::Mouse => {
            let mut acts = up(pointer, scene, Button::Left, at, mods);
            acts.extend(left(pointer, scene));
            acts
        }
        Mode::Waiting { caught: false } => {
            let held = now.saturating_duration_since(finger.began) >= HOLD;
            let button = if held { Button::Right } else { Button::Left };
            let (x, y) = finger.start;
            let mut acts = down(pointer, scene, (button, x, y), now, reach(rules), mods);
            acts.extend(up(pointer, scene, button, (x, y), mods));
            acts.extend(left(pointer, scene));
            acts
        }
        Mode::Pan { view, axis, .. } => {
            follow(pointer, scene, &mut finger, at);
            if let Some(speed) = speed(&finger.trail, axis, now) {
                scroll::fling(scene, view, speed);
                pointer.changed = true;
            }
            Vec::new()
        }
        Mode::Waiting { caught: true } | Mode::Spent => Vec::new(),
    }
}

// Drops the finger when Windows takes it away, cancelling a mouse press that was in progress.
fn taken(pointer: &mut Pointer, scene: &mut Scene) -> Vec<Act> {
    match pointer.finger.take().map(|finger| finger.mode) {
        Some(Mode::Mouse) => {
            let mut acts = lost(pointer, scene);
            acts.extend(left(pointer, scene));
            acts
        }
        _ => Vec::new(),
    }
}

// Widens the double-click reach so taps a few pixels apart still count as a double tap.
fn reach(rules: Double) -> Double {
    Double { time: rules.time, reach: (rules.reach.0.max(REACH), rules.reach.1.max(REACH)) }
}

// ------------ Panning ------------
// A pan goes the way the finger mostly went, or the other way when nothing under it scrolls like that.
// Each slide tells the views the viewport moved, as the wheel does, and the fling uses the last tenth of a second.

// Picks the viewport a slide pans and its axis, or marks the finger spent when nothing under it scrolls.
fn pan(scene: &Scene, start: (f32, f32), dy: f32, dx: f32) -> Mode {
    let Some(under) = probe(scene, start.0, start.1).under else {
        return Mode::Spent;
    };
    let (first, second) = if dy.abs() >= dx.abs() { ((dy, 0.0), (0.0, dx)) } else { ((0.0, dx), (dy, 0.0)) };
    let view = scroll::grab(scene, under, first.0, first.1).or_else(|| scroll::grab(scene, under, second.0, second.1));
    match view.and_then(|view| Some((view, scroll::axis(scene, view)?))) {
        Some((view, axis)) => Mode::Pan { view, axis, origin: scroll::offset(scene, view) },
        None => Mode::Spent,
    }
}

// Returns how far the finger moved from its start along the given axis.
fn along(axis: Axis, start: (f32, f32), at: (f32, f32)) -> f32 {
    match axis {
        Axis::Vertical => start.1 - at.1,
        Axis::Horizontal => start.0 - at.0,
    }
}

// Scrolls the panned viewport to where the finger holds it and raises a wheel event when it moved.
fn follow(pointer: &mut Pointer, scene: &mut Scene, finger: &mut Finger, at: (f32, f32)) {
    let Mode::Pan { view, axis, origin } = finger.mode else {
        return;
    };
    let moved = along(axis, finger.start, at);
    let (was, wanted) = (scroll::offset(scene, view), origin + moved);
    scroll::scroll_to(scene, view, wanted, false);
    let shown = scroll::offset(scene, view);
    if (shown - wanted).abs() > REBASE {
        finger.mode = Mode::Pan { view, axis, origin: shown - moved };
    }
    if shown != was {
        let step = shown - was;
        let (dy, dx) = if axis == Axis::Vertical { (step, 0.0) } else { (0.0, step) };
        scene.raise(Event::Wheel { node: view, dy, dx });
        pointer.changed = true;
    }
}

// Returns the fling speed over the last tenth of a second, or nothing when the finger had stopped.
fn speed(trail: &[(Instant, f32, f32)], axis: Axis, now: Instant) -> Option<f32> {
    let mut recent = trail.iter().filter(|(at, ..)| now.saturating_duration_since(*at) <= SAMPLED);
    let first = recent.next()?;
    let last = recent.next_back()?;
    let ms = last.0.saturating_duration_since(first.0).as_secs_f32() * 1000.0;
    if ms < SHORTEST_SAMPLE {
        return None;
    }
    let speed = along(axis, (first.1, first.2), (last.1, last.2)) / ms;
    (speed.abs() >= SLOWEST).then_some(speed)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use windows::Win32::UI::Input::Ime::IMN_OPENCANDIDATE;
    use windows::Win32::UI::WindowsAndMessaging::{
        WM_IME_COMPOSITION, WM_IME_NOTIFY, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_RBUTTONUP,
    };
    use windows_numerics::Matrix3x2;

    use crate::event::{Input, States};
    use crate::field::FieldLook;
    use crate::flush::tests::{scene, told, words};
    use crate::look::{BoxLook, Fill};
    use crate::runs::Trim;
    use crate::scroll::{Axis, Bar, ScrollLook};
    use crate::text::{Font, LineHeight, TextLook};
    use crate::thread::Payload;
    use crate::{Color, Curve};

    use super::*;

    // ------------ Input Tests ------------
    // The router's rules with a recording canvas and no window: routed input, the hit-test against a brute-force walk,
    // the pointer rules for clicks, counts, hover, drags, right clicks and capture, and a quick sweep of hovered rows.

    const WHITE: Color = Color { r: 255, g: 255, b: 255, a: 1.0 };
    const RULES: Double = Double { time: Duration::from_millis(500), reach: (2.0, 2.0) };
    const PLAIN: Mods = Mods { ctrl: false, alt: false, shift: false, win: false };

    fn recorded(id: u32, wparam: usize, lparam: isize) -> Message {
        Message { hwnd: 0, id, wparam, lparam, payload: None }
    }

    fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    fn panel(radius: f32) -> Content {
        Content::Box(BoxLook { fill: Fill::Solid(WHITE), radius: Corners::all(radius), ..BoxLook::default() })
    }

    fn takes(scene: &mut Scene, node: NodeId) {
        scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
    }

    fn boxed(scene: &mut Scene, parent: NodeId, rect: Rect, radius: f32) -> NodeId {
        let node = scene.add(parent, panel(radius));
        scene.set_rect(node, rect);
        takes(scene, node);
        node
    }

    fn field_look() -> FieldLook {
        let text = TextLook {
            text: String::new(),
            font: Font { stack: &["Segoe UI"], size: 13.0, weight: 400 },
            color: WHITE,
            wrap: None,
            centered: false,
            line_height: LineHeight::Times(1.5),
            tracking_em: 0.0,
            trim: Trim::None,
            runs: Vec::new(),
            tabular: false,
            upper: false,
            language: Cow::Borrowed("en-us"),
            break_anywhere: false,
        };
        let soft = Color { a: 0.35, ..WHITE };
        FieldLook {
            text,
            placeholder: String::new(),
            placeholder_color: soft,
            caret: WHITE,
            selection: soft,
            mask: false,
            max_len: None,
            digits: false,
            hidden: false,
        }
    }

    // ------------ Routing ------------

    #[test]
    fn a_recorded_message_is_routed_by_its_kind_in_css_px() {
        let tab = routed(&recorded(WM_KEYDOWN, 0x09, 0x000F_0001 | (1 << 30)), 1.5);
        let Some(Routed::Key(key)) = tab else {
            panic!("a key: {tab:?}");
        };
        assert_eq!((key.vk, key.scan, key.down, key.repeat, key.system), (0x09, 0x0F, true, true, false));
        let Some(Routed::Key(alt)) = routed(&recorded(WM_SYSKEYUP, 0x12, 0x0038_0001), 1.0) else {
            panic!("a system key");
        };
        assert!(!alt.down && alt.system && !alt.repeat);
        assert_eq!(routed(&recorded(WM_CHAR, 'é' as usize, 1), 1.0), Some(Routed::Unit(0xE9)));
        assert_eq!(routed(&recorded(WM_CHAR, 0xD83D, 1), 1.0), Some(Routed::Unit(0xD83D)));
        let spot = (90isize << 16) | 300;
        let left = |id| routed(&recorded(id, 1, spot), 1.5);
        assert_eq!(left(WM_LBUTTONDOWN), Some(Routed::Down { button: Button::Left, x: 200.0, y: 60.0 }));
        assert_eq!(left(WM_LBUTTONDBLCLK), Some(Routed::Down { button: Button::Left, x: 200.0, y: 60.0 }));
        assert_eq!(left(WM_LBUTTONUP), Some(Routed::Up { button: Button::Left, x: 200.0, y: 60.0 }));
        assert_eq!(left(WM_RBUTTONUP), Some(Routed::Up { button: Button::Right, x: 200.0, y: 60.0 }));
        assert_eq!(left(WM_MBUTTONDOWN), Some(Routed::Down { button: Button::Middle, x: 200.0, y: 60.0 }));
        assert_eq!(left(WM_MOUSEMOVE), Some(Routed::Move { x: 200.0, y: 60.0 }));
        let off = (-30isize as u16 as isize) | (12 << 16);
        let right = routed(&recorded(WM_RBUTTONDOWN, 2, off), 1.0);
        assert_eq!(right, Some(Routed::Down { button: Button::Right, x: -30.0, y: 12.0 }));
        let down = ((-120i16 as u16 as usize) << 16, (40isize << 16) | 50);
        let wheel = routed(&recorded(WM_MOUSEWHEEL, down.0, down.1), 2.0);
        assert_eq!(wheel, Some(Routed::Wheel { x: 25.0, y: 20.0, dy: 100.0, dx: 0.0 }));
        let side = routed(&recorded(WM_MOUSEHWHEEL, 60 << 16, 0), 1.0);
        assert_eq!(side, Some(Routed::Wheel { x: 0.0, y: 0.0, dy: 0.0, dx: 50.0 }));
        let touchpad = routed(&recorded(WM_MOUSEWHEEL, (-60i16 as u16 as usize) << 16, 0), 1.0);
        assert_eq!(touchpad, Some(Routed::Wheel { x: 0.0, y: 0.0, dy: 50.0, dx: 0.0 }));
        assert_eq!(routed(&recorded(WM_MOUSELEAVE, 0, 0), 1.0), Some(Routed::Leave));
        assert_eq!(routed(&recorded(WM_CAPTURECHANGED, 0, 77), 1.0), Some(Routed::Lost { gaining: 77 }));
        assert_eq!(routed(&recorded(WM_SETFOCUS, 0, 0), 1.0), Some(Routed::Active(true)));
        assert_eq!(routed(&recorded(WM_KILLFOCUS, 0, 0), 1.0), Some(Routed::Active(false)));
        let payload = Payload::Ime { composition: String::new(), result: String::new(), attrs: Vec::new(), cursor: 0 };
        let composed = Message { payload: Some(payload), ..recorded(WM_IME_COMPOSITION, 0, 8) };
        assert_eq!(routed(&composed, 1.0), Some(Routed::Ime));
        assert_eq!(routed(&recorded(WM_IME_NOTIFY, IMN_OPENCANDIDATE as usize, 0), 1.0), Some(Routed::Ime));
        assert_eq!(routed(&recorded(WM_IME_NOTIFY, 1, 0), 1.0), None);
        assert_eq!(routed(&recorded(0x0084, 0, 0), 1.0), None);
    }

    #[test]
    fn surrogate_halves_typed_one_by_one_make_one_character() {
        let mut pointer = Pointer::default();
        assert_eq!(pointer.unit(0xD83D), None);
        assert_eq!(pointer.unit(0xDE00), Some('😀'));
        assert_eq!(pointer.unit(0xDE00), None);
        assert_eq!(pointer.unit(0xD83D), None);
        assert_eq!(pointer.unit(u16::from(b'a')), Some('a'));
        assert_eq!(pointer.unit(0xDE00), None);
    }

    // ------------ Hit-Testing ------------

    struct Built {
        scene: Scene,
        button: NodeId,
        big: NodeId,
        grown: NodeId,
        locked: NodeId,
        content: NodeId,
        rows: Vec<NodeId>,
    }

    fn built() -> Built {
        let (mut scene, _) = scene();
        let root = scene.root();
        let card = boxed(&mut scene, root, at(20.0, 20.0, 300.0, 200.0), 12.0);
        let button = boxed(&mut scene, card, at(10.0, 10.0, 80.0, 30.0), 6.0);
        let label = scene.add(card, words("Play"));
        scene.set_rect(label, at(100.0, 10.0, 50.0, 20.0));
        let cut = scene.add(card, Content::Group);
        scene.set_rect(cut, at(120.0, 50.0, 100.0, 100.0));
        scene.set_clip(cut, Clip::Rounded(Corners { tl: 30.0, tr: 0.0, br: 20.0, bl: 5.0 }));
        let big = boxed(&mut scene, cut, at(-30.0, -30.0, 200.0, 200.0), 0.0);
        let scaled = scene.add(card, Content::Group);
        scene.set_rect(scaled, at(10.0, 60.0, 60.0, 60.0));
        scene.set_origin(scaled, (0.0, 0.0));
        scene.set(scaled, Property::Scale, 1.5);
        let grown = boxed(&mut scene, scaled, at(0.0, 0.0, 40.0, 40.0), 10.0);
        let turned = boxed(&mut scene, card, at(230.0, 120.0, 40.0, 40.0), 4.0);
        scene.set(turned, Property::Rotation, 30.0);
        let locked = boxed(&mut scene, card, at(10.0, 140.0, 60.0, 40.0), 0.0);
        scene.set_input(locked, Input { hit: Hit::Box, disabled: true, ..Input::default() });
        boxed(&mut scene, locked, at(5.0, 5.0, 20.0, 20.0), 0.0);
        let hidden = scene.add(card, Content::Group);
        scene.set_rect(hidden, at(100.0, 150.0, 100.0, 40.0));
        scene.set_input(hidden, Input { hit: Hit::None, ..Input::default() });
        boxed(&mut scene, hidden, at(0.0, 0.0, 100.0, 40.0), 0.0);
        let look = ScrollLook { axis: Axis::Vertical, bar: Bar::None, fade: 0.0, contain: false };
        let viewport = scene.add(root, Content::Scroll(look));
        scene.set_rect(viewport, at(340.0, 20.0, 200.0, 220.0));
        let content = scene.add(viewport, Content::Group);
        scene.set_laid(content, at(0.0, 0.0, 200.0, 1200.0));
        scene.set(content, Property::OffsetY, -130.0);
        let mut rows = Vec::new();
        for index in 0..30 {
            let row = scene.add(content, panel(8.0));
            scene.set_laid(row, at(0.0, index as f32 * 40.0, 200.0, 36.0));
            takes(&mut scene, row);
            boxed(&mut scene, row, at(120.0, 8.0, 60.0, 20.0), 4.0);
            rows.push(row);
        }
        let round = scene.add(root, Content::Group);
        scene.set_rect(round, at(400.0, 300.0, 100.0, 100.0));
        scene.set_clip(round, Clip::Circle { x: 50.0, y: 50.0, r: 40.0 });
        boxed(&mut scene, round, at(0.0, 0.0, 100.0, 100.0), 0.0);
        Built { scene, button, big, grown, locked, content, rows }
    }

    fn inverse(world: Matrix3x2, x: f32, y: f32) -> Option<(f32, f32)> {
        let [a, b, c, d] = [world.M11, world.M12, world.M21, world.M22].map(f64::from);
        let det = a * d - b * c;
        if det.abs() < 1e-9 {
            return None;
        }
        let (px, py) = (f64::from(x) - f64::from(world.M31), f64::from(y) - f64::from(world.M32));
        Some((((d * px - c * py) / det) as f32, ((a * py - b * px) / det) as f32))
    }

    fn round_box(x: f32, y: f32, w: f32, h: f32, corners: Corners) -> bool {
        if !(x >= 0.0 && y >= 0.0 && x < w && y < h) {
            return false;
        }
        let r = match (x < w / 2.0, y < h / 2.0) {
            (true, true) => corners.tl,
            (false, true) => corners.tr,
            (false, false) => corners.br,
            (true, false) => corners.bl,
        }
        .min(w / 2.0)
        .min(h / 2.0);
        let (cx, cy) = (x.clamp(r, w - r), y.clamp(r, h - r));
        (x - cx).powi(2) + (y - cy).powi(2) <= r * r
    }

    fn own(scene: &Scene, id: NodeId, x: f32, y: f32) -> Option<bool> {
        let (lx, ly) = inverse(scene.world(id), x, y)?;
        let rect = scene.node(id).map(|node| node.laid.unwrap_or(node.rect))?;
        let corners = match scene.content(id) {
            Some(Content::Box(look)) => look.radius,
            _ => Corners::default(),
        };
        let clipped = match scene.clip(id) {
            Clip::Rounded(clip) => round_box(lx, ly, rect.w, rect.h, *clip),
            Clip::Circle { x: cx, y: cy, r } => (lx - cx).powi(2) + (ly - cy).powi(2) <= r * r,
            _ => round_box(lx, ly, rect.w, rect.h, Corners::default()),
        };
        let cuts = !matches!(scene.clip(id), Clip::None) || matches!(scene.content(id), Some(Content::Scroll(_)));
        Some(round_box(lx, ly, rect.w, rect.h, corners) && (!cuts || clipped))
    }

    fn in_cut(scene: &Scene, id: NodeId, x: f32, y: f32) -> bool {
        let cuts = !matches!(scene.clip(id), Clip::None) || matches!(scene.content(id), Some(Content::Scroll(_)));
        if !cuts {
            return true;
        }
        let Some((lx, ly)) = inverse(scene.world(id), x, y) else {
            return false;
        };
        let rect = scene.node(id).map(|node| node.laid.unwrap_or(node.rect)).unwrap_or_default();
        match scene.clip(id) {
            Clip::Rounded(clip) => round_box(lx, ly, rect.w, rect.h, *clip),
            Clip::Circle { x: cx, y: cy, r } => (lx - cx).powi(2) + (ly - cy).powi(2) <= r * r,
            _ => round_box(lx, ly, rect.w, rect.h, Corners::default()),
        }
    }

    fn painted(scene: &Scene, id: NodeId, order: &mut Vec<NodeId>) {
        order.push(id);
        for child in scene.children(id) {
            painted(scene, *child, order);
        }
    }

    fn reference(scene: &Scene, x: f32, y: f32) -> Option<NodeId> {
        let mut order = Vec::new();
        painted(scene, scene.root(), &mut order);
        let mut top = None;
        for id in order.into_iter().filter(|id| scene.input(*id).hit == Hit::Box) {
            let mut open = true;
            let mut above = scene.parent(id);
            while let Some(parent) = above {
                let input = scene.input(parent);
                open &= input.hit != Hit::None && !input.disabled && in_cut(scene, parent, x, y);
                above = scene.parent(parent);
            }
            if open && own(scene, id, x, y) == Some(true) {
                top = Some(id);
            }
        }
        top
    }

    #[test]
    fn the_hit_test_agrees_with_a_brute_force_walk_over_clipped_rounded_scaled_and_scrolled_nodes() {
        let built = built();
        let scene = &built.scene;
        let mut seen = std::collections::HashSet::new();
        let mut probes = 0;
        let mut y = -5.0;
        while y < 430.0 {
            let mut x = -5.0;
            while x < 560.0 {
                let (found, expected) = (hit(scene, x, y), reference(scene, x, y));
                assert_eq!(found, expected, "at {x} {y}");
                seen.extend(found);
                probes += 1;
                x += 2.3;
            }
            y += 2.3;
        }
        assert!(probes > 40_000 && seen.len() == 19, "{probes} probes found {} targets", seen.len());
        assert_eq!(hit(scene, 40.0, 40.0), Some(built.button));
        assert_eq!(hit(scene, 21.0, 21.0), None);
        assert_eq!(hit(scene, 160.0, 90.0), Some(built.big));
        assert_ne!(hit(scene, 141.0, 71.0), Some(built.big));
        assert_ne!(hit(scene, 135.0, 90.0), Some(built.big));
        assert_eq!(hit(scene, 85.0, 135.0), Some(built.grown));
        assert_eq!(hit(scene, 45.0, 175.0), Some(built.locked));
        assert!(!seen.iter().any(|node| scene.parent(*node) == Some(built.locked)));
        let shown = built.rows[3];
        assert_eq!(hit(scene, 350.0, 20.0 - 130.0 + 3.0 * 40.0 + 10.0), Some(shown));
        assert_eq!(hit(scene, 350.0, 20.0 + 2.0), Some(built.rows[3]));
        assert_eq!(hit(scene, 350.0, 15.0), None);
        let band = rows(scene, built.content, 500.0);
        assert_eq!(band, 12..13);
        assert_eq!(rows(scene, built.content, 38.0), 1..1);
        assert_eq!(rows(scene, scene.root(), 0.0), 0..scene.children(scene.root()).len());
    }

    // ------------ Pointer Rules ------------

    fn pair() -> (Scene, NodeId, NodeId) {
        let (mut scene, _) = scene();
        let root = scene.root();
        let a = boxed(&mut scene, root, at(0.0, 0.0, 50.0, 50.0), 0.0);
        let b = boxed(&mut scene, root, at(60.0, 0.0, 50.0, 50.0), 0.0);
        (scene, a, b)
    }

    fn clicks(scene: &mut Scene) -> Vec<(NodeId, u8)> {
        let counted = |event: Event| match event {
            Event::Click { node, count, .. } => Some((node, count)),
            _ => None,
        };
        scene.raised().into_iter().filter_map(counted).collect()
    }

    #[test]
    fn a_click_is_a_release_on_the_node_pressed_and_presses_show_on_the_chain() {
        let (mut scene, a, b) = pair();
        let mut pointer = Pointer::default();
        let now = Instant::now();
        let acts = down(&mut pointer, &mut scene, (Button::Left, 10.0, 10.0), now, RULES, PLAIN);
        assert!(acts.contains(&Act::Track));
        assert!(scene.state(a).pressed && scene.state(a).hovered);
        let raised = scene.raised();
        assert!(raised.contains(&Event::Press { node: a, on: true }));
        assert!(raised.contains(&Event::Hover { node: a, on: true }));
        up(&mut pointer, &mut scene, Button::Left, (70.0, 10.0), PLAIN);
        assert!(!scene.state(a).pressed && scene.state(b).hovered && !scene.state(a).hovered);
        let raised = scene.raised();
        assert!(raised.contains(&Event::Press { node: a, on: false }));
        assert!(!raised.iter().any(|event| matches!(event, Event::Click { .. })));
        let later = now + Duration::from_secs(2);
        down(&mut pointer, &mut scene, (Button::Left, 10.0, 10.0), later, RULES, PLAIN);
        up(&mut pointer, &mut scene, Button::Left, (12.0, 11.0), PLAIN);
        assert_eq!(clicks(&mut scene), [(a, 1)]);
        up(&mut pointer, &mut scene, Button::Left, (12.0, 11.0), PLAIN);
        assert!(clicks(&mut scene).is_empty());
        down(&mut pointer, &mut scene, (Button::Left, 200.0, 200.0), later + Duration::from_secs(2), RULES, PLAIN);
        up(&mut pointer, &mut scene, Button::Left, (200.0, 200.0), PLAIN);
        assert!(clicks(&mut scene).is_empty() && pointer.hovered.is_empty());
    }

    #[test]
    fn presses_close_in_time_and_place_on_one_node_count_up() {
        let (mut scene, a, b) = pair();
        let mut pointer = Pointer::default();
        let now = Instant::now();
        let press = |pointer: &mut Pointer, scene: &mut Scene, x: f32, after: u64| {
            down(pointer, scene, (Button::Left, x, 10.0), now + Duration::from_millis(after), RULES, PLAIN);
            up(pointer, scene, Button::Left, (x, 10.0), PLAIN);
            clicks(scene)
        };
        assert_eq!(press(&mut pointer, &mut scene, 10.0, 0), [(a, 1)]);
        assert_eq!(press(&mut pointer, &mut scene, 11.0, 200), [(a, 2)]);
        assert_eq!(press(&mut pointer, &mut scene, 12.0, 400), [(a, 3)]);
        assert_eq!(press(&mut pointer, &mut scene, 12.0, 1000), [(a, 1)]);
        assert_eq!(press(&mut pointer, &mut scene, 20.0, 1100), [(a, 1)]);
        assert_eq!(press(&mut pointer, &mut scene, 70.0, 1200), [(b, 1)]);
        assert_eq!(press(&mut pointer, &mut scene, 70.0, 1300), [(b, 2)]);
        down(&mut pointer, &mut scene, (Button::Right, 70.0, 10.0), now + Duration::from_millis(1350), RULES, PLAIN);
        up(&mut pointer, &mut scene, Button::Right, (70.0, 10.0), PLAIN);
        assert!(scene.raised().contains(&Event::Context { node: b, x: 70.0, y: 10.0 }));
        assert_eq!(press(&mut pointer, &mut scene, 70.0, 1400), [(b, 1)]);
    }

    #[test]
    fn hover_and_the_cursor_follow_the_node_under_the_pointer_and_its_box_ancestors() {
        let (mut scene, _) = scene();
        let root = scene.root();
        let row = boxed(&mut scene, root, at(0.0, 0.0, 200.0, 40.0), 0.0);
        let button = boxed(&mut scene, row, at(150.0, 5.0, 30.0, 30.0), 6.0);
        scene.set_input(button, Input { hit: Hit::Box, cursor: Cursor::Pointer, ..Input::default() });
        let icon = scene.add(button, words("x"));
        scene.set_rect(icon, at(5.0, 5.0, 20.0, 20.0));
        let mut pointer = Pointer::default();
        let acts = moved(&mut pointer, &mut scene, 160.0, 20.0);
        assert_eq!(acts, [Act::Track, Act::Cursor(Cursor::Pointer)]);
        assert_eq!(pointer.hovered, [button, row]);
        let raised = scene.raised();
        assert!(raised.contains(&Event::Hover { node: button, on: true }));
        assert!(raised.contains(&Event::Hover { node: row, on: true }));
        let acts = moved(&mut pointer, &mut scene, 20.0, 20.0);
        assert_eq!(acts, [Act::Cursor(Cursor::Default)]);
        assert_eq!(scene.raised(), [Event::Hover { node: button, on: false }]);
        assert!(moved(&mut pointer, &mut scene, 21.0, 20.0).is_empty() && scene.raised().is_empty());
        assert!(left(&mut pointer, &mut scene).is_empty());
        assert_eq!(scene.raised(), [Event::Hover { node: row, on: false }]);
        assert!(!scene.state(row).hovered && pointer.at.is_none() && !pointer.tracking);
        moved(&mut pointer, &mut scene, 160.0, 20.0);
        scene.set_rect(row, at(0.0, 100.0, 200.0, 40.0));
        scene.raised();
        assert_eq!(hover(&mut pointer, &mut scene), [Act::Cursor(Cursor::Default)]);
        assert!(pointer.hovered.is_empty() && scene.raised().len() == 2);
    }

    #[test]
    fn a_drag_node_moves_through_start_move_and_end_and_keeps_its_hover() {
        let (mut scene, a, b) = pair();
        scene.set_input(a, Input { hit: Hit::Box, drag: true, cursor: Cursor::Grab, ..Input::default() });
        let mut pointer = Pointer::default();
        let acts = down(&mut pointer, &mut scene, (Button::Left, 10.0, 10.0), Instant::now(), RULES, PLAIN);
        assert!(acts.contains(&Act::Capture));
        assert!(scene.raised().contains(&Event::Drag { node: a, phase: Phase::Start, x: 10.0, y: 10.0 }));
        moved(&mut pointer, &mut scene, 80.0, 10.0);
        assert_eq!(scene.raised(), [Event::Drag { node: a, phase: Phase::Move, x: 80.0, y: 10.0 }]);
        assert!(scene.state(a).hovered && !scene.state(b).hovered && pointer.cursor == Cursor::Grab);
        let acts = up(&mut pointer, &mut scene, Button::Left, (80.0, 10.0), PLAIN);
        assert!(acts.contains(&Act::Release));
        let raised = scene.raised();
        assert!(raised.contains(&Event::Drag { node: a, phase: Phase::End, x: 80.0, y: 10.0 }));
        assert!(!raised.iter().any(|event| matches!(event, Event::Click { .. })) && scene.state(b).hovered);
        down(&mut pointer, &mut scene, (Button::Left, 10.0, 10.0), Instant::now(), RULES, PLAIN);
        scene.raised();
        lost(&mut pointer, &mut scene);
        let raised = scene.raised();
        assert!(raised.contains(&Event::Drag { node: a, phase: Phase::Cancel, x: 10.0, y: 10.0 }));
        assert!(raised.contains(&Event::Press { node: a, on: false }) && pointer.pressed.is_none());
        let acts = down(&mut pointer, &mut scene, (Button::Right, 10.0, 10.0), Instant::now(), RULES, PLAIN);
        let dragged = scene.raised().iter().any(|event| matches!(event, Event::Drag { .. }));
        assert!(!acts.contains(&Act::Capture) && !dragged);
    }

    #[test]
    fn a_disabled_node_takes_no_press_and_a_views_capture_ends_with_the_next_press() {
        let (mut scene, a, b) = pair();
        scene.set_input(a, Input { hit: Hit::Box, disabled: true, cursor: Cursor::NotAllowed, ..Input::default() });
        let mut pointer = Pointer::default();
        let acts = down(&mut pointer, &mut scene, (Button::Left, 10.0, 10.0), Instant::now(), RULES, PLAIN);
        assert!(acts.contains(&Act::Cursor(Cursor::NotAllowed)) && pointer.pressed.is_none());
        assert!(!scene.state(a).pressed && !scene.state(a).hovered);
        up(&mut pointer, &mut scene, Button::Left, (10.0, 10.0), PLAIN);
        assert!(clicks(&mut scene).is_empty());
        pointer.captured = Some(b);
        moved(&mut pointer, &mut scene, 5.0, 5.0);
        assert!(scene.raised().contains(&Event::Drag { node: b, phase: Phase::Move, x: 5.0, y: 5.0 }));
        let acts = down(&mut pointer, &mut scene, (Button::Left, 7.0, 6.0), Instant::now(), RULES, PLAIN);
        assert!(acts.contains(&Act::Release) && pointer.captured.is_none() && pointer.pressed.is_none());
        assert!(scene.raised().contains(&Event::Drag { node: b, phase: Phase::End, x: 7.0, y: 6.0 }));
    }

    #[test]
    fn a_press_in_a_field_selects_through_the_field_and_a_right_click_opens_its_menu() {
        let (mut scene, _) = scene();
        let root = scene.root();
        let field = scene.add(root, Content::Field(field_look()));
        scene.set_rect(field, at(10.0, 10.0, 200.0, 30.0));
        scene.set_input(field, crate::field::INPUT);
        let mut pointer = Pointer::default();
        let shift = Mods { shift: true, ..PLAIN };
        let acts = down(&mut pointer, &mut scene, (Button::Left, 30.0, 20.0), Instant::now(), RULES, shift);
        let pressed = Act::FieldPress { node: field, x: 30.0, y: 20.0, count: 1, shift: true };
        assert!(acts.ends_with(&[Act::Capture, pressed]), "{acts:?}");
        assert_eq!(moved(&mut pointer, &mut scene, 60.0, 20.0), [Act::FieldDrag { node: field, x: 60.0, y: 20.0 }]);
        let acts = up(&mut pointer, &mut scene, Button::Left, (60.0, 20.0), PLAIN);
        assert!(acts.ends_with(&[Act::FieldLift { node: field }, Act::Release]), "{acts:?}");
        assert_eq!(clicks(&mut scene), [(field, 1)]);
        let acts = down(&mut pointer, &mut scene, (Button::Right, 40.0, 20.0), Instant::now(), RULES, PLAIN);
        assert!(!acts.iter().any(|act| matches!(act, Act::FieldPress { .. })));
        let menu = up(&mut pointer, &mut scene, Button::Right, (40.0, 20.0), PLAIN);
        assert_eq!(menu, [Act::FieldMenu { node: field }]);
        assert!(!scene.raised().iter().any(|event| matches!(event, Event::Context { .. })));
        assert_eq!(cursor_of(&scene, Some(field)), Cursor::Text);
    }

    fn finger(pointer: &mut Pointer, scene: &mut Scene, touched: super::Touched, y: f32, at: Instant) -> Vec<Act> {
        super::touch_contact(pointer, scene, super::Contact { touched, id: 7, x: 100.0, y }, at, RULES, PLAIN)
    }

    #[test]
    fn a_finger_taps_a_click_holds_a_context_and_slides_a_page_without_clicking() {
        use super::Touched::{Down, Lift, Slide};
        let (mut scene, _) = scene();
        let root = scene.root();
        let look = ScrollLook { axis: Axis::Vertical, bar: Bar::None, fade: 0.0, contain: false };
        let page = scene.add(root, Content::Scroll(look));
        scene.set_rect(page, at(0.0, 0.0, 400.0, 300.0));
        let column = scene.add(page, Content::Group);
        scene.set_rect(column, at(0.0, 0.0, 400.0, 1200.0));
        let card = boxed(&mut scene, column, at(0.0, 0.0, 400.0, 1200.0), 0.0);
        let mut pointer = Pointer::default();
        let start = Instant::now();
        let after = |after: u64| start + Duration::from_millis(after);
        finger(&mut pointer, &mut scene, Down, 100.0, after(0));
        finger(&mut pointer, &mut scene, Lift, 103.0, after(80));
        assert_eq!(clicks(&mut scene), [(card, 1)]);
        assert!(!scene.state(card).hovered && pointer.finger.is_none());
        finger(&mut pointer, &mut scene, Down, 100.0, after(1000));
        finger(&mut pointer, &mut scene, Lift, 100.0, after(1700));
        assert!(scene.raised().contains(&Event::Context { node: card, x: 100.0, y: 100.0 }));
        finger(&mut pointer, &mut scene, Down, 200.0, after(3000));
        finger(&mut pointer, &mut scene, Slide, 170.0, after(3016));
        assert_eq!(scroll::offset(&scene, page), 30.0);
        finger(&mut pointer, &mut scene, Slide, 140.0, after(3032));
        finger(&mut pointer, &mut scene, Lift, 140.0, after(3300));
        assert_eq!(scroll::offset(&scene, page), 60.0);
        let raised = scene.raised();
        assert!(raised.contains(&Event::Wheel { node: page, dy: 30.0, dx: 0.0 }));
        assert!(!raised.iter().any(|event| matches!(event, Event::Click { .. } | Event::Context { .. })));
    }

    #[test]
    fn the_wheel_reaches_a_page_under_full_window_groups_that_only_hold_children() {
        let (mut scene, _) = scene();
        let root = scene.root();
        let look = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };
        let page = scene.add(root, Content::Scroll(look));
        scene.set_rect(page, at(0.0, 0.0, 400.0, 300.0));
        let column = scene.add(page, Content::Group);
        scene.set_rect(column, at(0.0, 0.0, 400.0, 1200.0));
        let label = scene.add(column, words("Language"));
        scene.set_rect(label, at(10.0, 10.0, 200.0, 20.0));
        let toasts = scene.add(root, Content::Group);
        scene.set_rect(toasts, at(0.0, 0.0, 400.0, 300.0));
        boxed(&mut scene, toasts, at(300.0, 260.0, 90.0, 30.0), 4.0);
        assert!(wheel(&mut scene, 100.0, 20.0, 100.0, 0.0));
        assert_eq!(scroll::offset(&scene, page), 100.0);
        assert!(wheel(&mut scene, 300.0, 150.0, 100.0, 0.0));
        assert_eq!(scroll::offset(&scene, page), 200.0);
        assert!(!wheel(&mut scene, 320.0, 270.0, 100.0, 0.0));
        let veil = scene.add(root, panel(0.0));
        scene.set_rect(veil, at(0.0, 0.0, 400.0, 300.0));
        assert!(!wheel(&mut scene, 100.0, 20.0, 100.0, 0.0));
        assert_eq!(scroll::offset(&scene, page), 200.0);
    }

    #[derive(Clone, Copy)]
    struct Css {
        from: f32,
        to: f32,
        start: Instant,
        ms: f32,
        back: f32,
        factor: f32,
    }

    impl Css {
        const CURVE: Curve = Curve { x1: 0.4, y1: 0.0, x2: 0.2, y2: 1.0 };

        fn rest(start: Instant) -> Css {
            Css { from: 0.0, to: 0.0, start, ms: 0.0, back: 0.0, factor: 1.0 }
        }

        fn eased(&self, now: Instant) -> f32 {
            let into = now.saturating_duration_since(self.start).as_secs_f32() * 1000.0;
            Css::CURVE.y((into / self.ms.max(f32::MIN_POSITIVE)).min(1.0))
        }

        fn at(&self, now: Instant) -> f32 {
            self.from + (self.to - self.from) * self.eased(now)
        }

        fn go(&mut self, to: f32, now: Instant) {
            let (value, running) = (self.at(now), now < self.start + Duration::from_secs_f32(self.ms / 1000.0));
            *self = if running && to == self.back {
                let factor = (self.eased(now) * self.factor + 1.0 - self.factor).clamp(0.0, 1.0);
                Css { from: value, to, start: now, ms: 150.0 * factor, back: self.to, factor }
            } else {
                Css { from: value, to, start: now, ms: 150.0, back: value, factor: 1.0 }
            };
        }
    }

    #[test]
    fn a_quick_sweep_fades_each_row_from_the_move_that_leaves_it_as_css_transitions_do() {
        if crate::motion::reduced() {
            return;
        }
        let (mut scene, book) = scene();
        let root = scene.root();
        let lit = Content::Box(BoxLook { fill: Fill::Solid(Color { a: 0.05, ..WHITE }), ..BoxLook::default() });
        let rows: Vec<NodeId> = (0..6)
            .map(|row| {
                let node = boxed(&mut scene, root, at(0.0, row as f32 * 33.0, 200.0, 33.0), 7.0);
                scene.set_states(node, States { hover: Some(lit.clone()), press: None, press_scale: None, ms: 150 });
                node
            })
            .collect();
        scene.arrange(1.0);
        let start = Instant::now();
        let mut web = vec![Css::rest(start); rows.len()];
        let mut pointer = Pointer::default();
        let shown = |scene: &Scene, now: Instant| -> Vec<f32> {
            rows.iter().map(|row| scene.node(*row).map_or(0.0, |node| node.hover.at(now))).collect()
        };
        for ms in 0..=400u64 {
            let now = start + Duration::from_millis(ms);
            let row = (ms / 30) as usize;
            if ms % 30 == 0 && row < rows.len() {
                let before = shown(&scene, now);
                moved(&mut pointer, &mut scene, 100.0, row as f32 * 33.0 + 16.0);
                scene.reveal(now);
                web[row].go(1.0, now);
                if row > 0 {
                    web[row - 1].go(0.0, now);
                    let left = format!("go {} Hover", rows[row - 1].index);
                    assert_eq!(
                        told(&book, &left).last(),
                        Some(&format!("{left} {}->0", before[row - 1])),
                        "at {ms} ms"
                    );
                }
            }
            let native = shown(&scene, now);
            for (at, (value, css)) in native.iter().zip(&web).enumerate() {
                assert!((value - css.at(now)).abs() < 0.01, "row {at} at {ms} ms: {value} against {}", css.at(now));
            }
            let count = |values: &mut dyn Iterator<Item = f32>| values.filter(|value| *value >= 0.1).count();
            let css = count(&mut web.iter().map(|css| css.at(now)));
            assert!(count(&mut native.into_iter()) <= css, "at {ms} ms");
        }
        assert!(told(&book, "go").iter().all(|call| !call.contains(',')), "{:?}", told(&book, "go"));
    }
}
