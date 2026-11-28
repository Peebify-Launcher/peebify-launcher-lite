// ------------ Hotkey Helpers ------------
// Turns a key press into a shortcut like "Ctrl+Shift+P" for the shortcut pickers, rejects what cannot be a global
// shortcut, draws a shortcut's keys, and keeps the overlay's own shortcuts paused while a picker listens.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use peebify_ui::event::{Hit, Input, Key};
use peebify_ui::look::{Align, BoxLook, Content, Dim, Direction, Edges, Fill, Position, Style};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::text::LineHeight;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_CAPITAL, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F24, VK_HOME, VK_INSERT,
    VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_NEXT, VK_NUMLOCK, VK_PRIOR, VK_RCONTROL, VK_RETURN,
    VK_RIGHT, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SCROLL, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};

use super::i18n::t;
use super::ipc_overlay::suspend_overlay_hotkeys;
use crate::views::app::Cx;
use crate::views::components::ui::{flow, label, pad, plain_box, plate};
use crate::views::theme::{self, white, RADIUS_SMALL, RADIUS_TINY};

const KEEP_ALIVE: Duration = Duration::from_secs(8);
const CAP_GAP: f32 = 5.0;

// ------------ Reading A Key ------------
// Modifier and lock keys never make a shortcut on their own.
// Letters and digits go by their place on a US board when the layout types something else, then named keys.

const MODIFIERS: [u16; 14] = [
    VK_CONTROL,
    VK_LCONTROL,
    VK_RCONTROL,
    VK_MENU,
    VK_LMENU,
    VK_RMENU,
    VK_SHIFT,
    VK_LSHIFT,
    VK_RSHIFT,
    VK_LWIN,
    VK_RWIN,
    VK_CAPITAL,
    VK_NUMLOCK,
    VK_SCROLL,
];

const NAMED: [(u16, &str); 14] = [
    (VK_SPACE, "Space"),
    (VK_TAB, "Tab"),
    (VK_INSERT, "Insert"),
    (VK_DELETE, "Delete"),
    (VK_HOME, "Home"),
    (VK_END, "End"),
    (VK_PRIOR, "PageUp"),
    (VK_NEXT, "PageDown"),
    (VK_UP, "ArrowUp"),
    (VK_DOWN, "ArrowDown"),
    (VK_LEFT, "ArrowLeft"),
    (VK_RIGHT, "ArrowRight"),
    (VK_RETURN, "Enter"),
    (VK_BACK, "Backspace"),
];

const LETTER_ROWS: [(u16, &str); 3] = [(0x10, "QWERTYUIOP"), (0x1E, "ASDFGHJKL"), (0x2C, "ZXCVBNM")];
const DIGIT_ROW: (u16, &str) = (0x02, "1234567890");

// Tells whether a key is a modifier or lock key, which never makes a shortcut alone.
fn modifier(key: &Key) -> bool {
    MODIFIERS.contains(&key.vk)
}

// Returns the character at a scan code's place in a keyboard row, or nothing outside the row.
fn at_place(scan: u16, (first, row): (u16, &str)) -> Option<char> {
    row.chars().nth(usize::from(scan.checked_sub(first)?))
}

// Returns the name of a function key from F1 to F24, or nothing for other keys.
fn function_key(vk: u16) -> Option<String> {
    (VK_F1..=VK_F24).contains(&vk).then(|| format!("F{}", vk - VK_F1 + 1))
}

// Returns a key's shortcut name: a letter, function key, letter or digit by place, or a named key.
fn key_name(key: &Key) -> Option<String> {
    if let Some(letter) = u8::try_from(key.vk).ok().filter(u8::is_ascii_uppercase) {
        return Some(char::from(letter).to_string());
    }
    if let Some(name) = function_key(key.vk) {
        return Some(name);
    }
    let placed = LETTER_ROWS.iter().find_map(|row| at_place(key.scan, *row)).or_else(|| at_place(key.scan, DIGIT_ROW));
    if let Some(found) = placed {
        return Some(found.to_string());
    }
    NAMED.iter().find(|(vk, _)| *vk == key.vk).map(|(_, name)| name.to_string())
}

// Returns the shortcut a key press makes, or nothing unless a modifier is held or it is a function key.
pub fn accelerator_of(key: &Key) -> Option<String> {
    if modifier(key) {
        return None;
    }
    let name = key_name(key)?;
    let held = [(key.mods.ctrl, "Ctrl"), (key.mods.alt, "Alt"), (key.mods.shift, "Shift"), (key.mods.win, "Win")];
    let mut parts: Vec<&str> = held.iter().filter(|(on, _)| *on).map(|(_, part)| *part).collect();
    if parts.is_empty() && function_key(key.vk).is_none() {
        return None;
    }
    parts.push(&name);
    Some(parts.join("+"))
}

// Returns the hint for a key press that cannot be a shortcut, quiet for modifier keys alone.
pub fn capture_hint(key: &Key) -> Option<String> {
    if modifier(key) {
        return None;
    }
    let held = key.mods.ctrl || key.mods.alt || key.mods.shift || key.mods.win;
    Some(t(if held { "actions.shortcut.blockedKey" } else { "actions.shortcut.needsModifier" }))
}

// ------------ Writing A Shortcut ------------
// A shortcut split into its keys at every plus sign that is not the last character, so "Ctrl++" is Ctrl and the
// plus key, and the keys joined with spaced plus signs.

// Splits a shortcut into its keys at each plus sign, keeping a final plus as the plus key.
fn accelerator_keys(accelerator: &str) -> Vec<String> {
    let mut keys = Vec::new();
    let mut start = 0;
    let mut chars = accelerator.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c == '+' && chars.peek().is_some() {
            keys.push(&accelerator[start..at]);
            start = at + c.len_utf8();
        }
    }
    keys.push(&accelerator[start..]);
    keys.into_iter().map(str::trim).filter(|key| !key.is_empty()).map(str::to_string).collect()
}

// Returns a shortcut with spaced plus signs between its keys.
pub fn spaced_accelerator(accelerator: &str) -> String {
    accelerator_keys(accelerator).join(" + ")
}

// ------------ Keys ------------
// A shortcut drawn as key caps, each with a thicker bottom edge, 5 px apart as the overlay settings row sets them; the
// overlay's compact form is one small monospaced pill.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeysProps {
    pub accelerator: String,
    pub compact: bool,
}

pub struct Keys {
    pub node: NodeId,
    parts: Vec<NodeId>,
    props: Option<KeysProps>,
}

impl Keys {
    // Places a shortcut's keys under a parent node, waiting to draw until a scene is there.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: KeysProps) -> Keys {
        let Some(scene) = cx.scene() else {
            return Keys { node: parent, parts: Vec::new(), props: Some(props) };
        };
        let node = scene.add(parent, plain_box());
        let mut keys = Keys { node, parts: Vec::new(), props: None };
        keys.dress(scene, props);
        keys
    }

    // Draws the shortcut again only when its text or compact form changed.
    pub fn set(&mut self, cx: &mut Cx, props: KeysProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the shortcut as one small pill when compact, else as a row of key caps.
    fn dress(&mut self, scene: &mut Scene, props: KeysProps) {
        for part in self.parts.drain(..) {
            scene.remove(part);
        }
        if props.compact {
            scene.set_content(self.node, Content::Box(plate(white(0.09), None, RADIUS_TINY)));
            scene.set_style(self.node, Style { padding: pad(7.0, 3.0), shrink: 0.0, ..flow() });
            let mut look = label(&spaced_accelerator(&props.accelerator), theme::mono(10.5, 400), white(0.72));
            (look.tabular, look.line_height) = (true, LineHeight::Times(1.5));
            let text = scene.add(self.node, Content::Text(look));
            scene.set_style(text, flow());
            self.parts.push(text);
        } else {
            scene.set_content(self.node, Content::Box(BoxLook::default()));
            let style = Style { direction: Direction::Row, align: Align::Center, gap: (CAP_GAP, 0.0), ..flow() };
            scene.set_style(self.node, style);
            for key in accelerator_keys(&props.accelerator) {
                self.parts.push(cap(scene, self.node, &key));
            }
        }
        self.props = Some(props);
    }
}

// Draws one key cap with its thicker bottom edge and returns its node.
fn cap(scene: &mut Scene, parent: NodeId, key: &str) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(white(0.08), Some((white(0.2), false)), RADIUS_SMALL)));
    let style = Style {
        size: (Dim::Auto, Dim::Px(24.0)),
        min: (Dim::Px(26.0), Dim::Auto),
        padding: Edges { top: 1.0, right: 8.0, bottom: 2.0, left: 8.0 },
        align: Align::Center,
        justify: Align::Center,
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(node, style);
    let edge = scene.add(node, Content::Box(BoxLook { fill: Fill::Solid(white(0.2)), ..BoxLook::default() }));
    let inset = Edges { top: Dim::Auto, right: Dim::Px(3.0), bottom: Dim::Px(1.0), left: Dim::Px(3.0) };
    scene.set_style(
        edge,
        Style { position: Position::Absolute, inset, size: (Dim::Auto, Dim::Px(1.0)), ..Style::default() },
    );
    scene.set_input(edge, Input { hit: Hit::None, ..Input::default() });
    let mut look = label(key, theme::sans(12.0, 600), white(1.0));
    look.line_height = LineHeight::Times(1.0);
    let text = scene.add(node, Content::Text(look));
    scene.set_style(text, flow());
    node
}

// ------------ Shortcut Capture ------------
// While a picker listens it gets every key of its window, and the overlay's shortcuts stay paused, renewed every 8 s.
// Ending, losing the window focus and removing the picker always resume the overlay's shortcuts.

#[derive(Default)]
pub struct ShortcutCapture {
    capturing: Option<String>,
    serial: Rc<Cell<u32>>,
}

impl ShortcutCapture {
    // Returns the id of the picker that is listening, or nothing when none is.
    pub fn capturing(&self) -> Option<&str> {
        self.capturing.as_deref()
    }

    // Starts a picker listening, taking every key of the window and pausing the overlay's shortcuts.
    pub fn start(&mut self, cx: &mut Cx, id: &str) {
        self.capturing = Some(id.to_string());
        if let Some(scene) = cx.scene() {
            peebify_ui::focus::capture_keys(scene, true);
        }
        suspend_overlay_hotkeys(cx, true);
        let serial = self.bump();
        keep_alive(cx, self.serial.clone(), serial);
    }

    // Stops listening, gives the keys back to the window and resumes the overlay's shortcuts.
    pub fn end(&mut self, cx: &mut Cx) {
        self.capturing = None;
        if let Some(scene) = cx.scene() {
            peebify_ui::focus::capture_keys(scene, false);
        }
        self.bump();
        suspend_overlay_hotkeys(cx, false);
    }

    // Handles a key while listening, ending on Escape or on a usable shortcut, which it returns.
    pub fn key(&mut self, cx: &mut Cx, key: &Key) -> Option<String> {
        if self.capturing.is_none() || !key.down {
            return None;
        }
        if key.vk == VK_ESCAPE {
            self.end(cx);
            return None;
        }
        let accelerator = accelerator_of(key)?;
        self.end(cx);
        Some(accelerator)
    }

    // Stops any listening as the picker goes away, so the overlay's shortcuts always resume.
    pub fn remove(mut self, cx: &mut Cx) {
        self.end(cx);
    }

    // Moves on to a new listening turn so older keep-alive timers stop renewing the pause.
    fn bump(&self) -> u32 {
        let next = self.serial.get().wrapping_add(1);
        self.serial.set(next);
        next
    }
}

// Renews the overlay shortcut pause every 8 seconds for as long as the same listening turn lasts.
fn keep_alive(cx: &mut Cx, serial: Rc<Cell<u32>>, mine: u32) {
    cx.after(KEEP_ALIVE, move |cx, _| {
        if serial.get() == mine {
            suspend_overlay_hotkeys(cx, true);
            keep_alive(cx, serial, mine);
        }
    });
}

// ------------ Tests ------------
// hotkeys.test.ts: function keys alone and other keys with a modifier, the plus key kept as a key, quiet hints for
// modifier and lock keys, the two hints; then letters and digits by their place, named keys and the key split.

#[cfg(test)]
mod tests {
    use peebify_ui::event::Mods;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_F13, VK_F9, VK_NUMPAD1, VK_OEM_3, VK_OEM_COMMA};

    use super::*;

    fn press(vk: u16, scan: u16, mods: Mods) -> Key {
        Key { vk, scan, down: true, mods, ..Key::default() }
    }

    fn bare(vk: u16, scan: u16) -> Key {
        press(vk, scan, Mods::default())
    }

    const CTRL: Mods = Mods { ctrl: true, alt: false, shift: false, win: false };

    #[test]
    fn takes_function_keys_alone_and_other_keys_with_a_modifier() {
        assert_eq!(accelerator_of(&bare(VK_F9, 0x43)).as_deref(), Some("F9"));
        let ctrl_shift = Mods { ctrl: true, shift: true, ..Mods::default() };
        assert_eq!(accelerator_of(&press(u16::from(b'K'), 0x25, ctrl_shift)).as_deref(), Some("Ctrl+Shift+K"));
        assert_eq!(accelerator_of(&bare(u16::from(b'K'), 0x25)), None);
    }

    #[test]
    fn keeps_the_plus_key_as_a_key_of_its_own() {
        assert_eq!(spaced_accelerator("Ctrl+Shift+S"), "Ctrl + Shift + S");
        assert_eq!(spaced_accelerator("Ctrl++"), "Ctrl + +");
    }

    #[test]
    fn stays_quiet_while_a_modifier_or_lock_key_is_held() {
        let held = [
            (VK_CONTROL, 0x1D),
            (VK_MENU, 0x38),
            (VK_RMENU, 0x38),
            (VK_SHIFT, 0x2A),
            (VK_LWIN, 0x5B),
            (VK_CAPITAL, 0x3A),
            (VK_NUMLOCK, 0x45),
            (VK_SCROLL, 0x46),
        ];
        for (vk, scan) in held {
            assert_eq!(accelerator_of(&bare(vk, scan)), None, "{vk:#x}");
            assert_eq!(capture_hint(&bare(vk, scan)), None, "{vk:#x}");
            assert_eq!(capture_hint(&press(vk, scan, CTRL)), None, "{vk:#x}");
        }
    }

    #[test]
    fn asks_for_a_modifier_when_a_bare_key_is_pressed() {
        let hint = capture_hint(&bare(u16::from(b'K'), 0x25));
        assert_eq!(hint.as_deref(), Some("Add Ctrl, Alt or Shift, or use a function key."));
    }

    #[test]
    fn says_the_key_itself_is_unusable_when_a_modifier_was_already_held() {
        let backquote = press(VK_OEM_3, 0x29, CTRL);
        assert_eq!(accelerator_of(&backquote), None);
        assert!(capture_hint(&backquote).is_some_and(|hint| hint.starts_with("That key cannot be used")));
    }

    #[test]
    fn letters_and_digits_go_by_their_place_and_named_keys_by_name() {
        assert_eq!(accelerator_of(&press(VK_OEM_COMMA, 0x32, CTRL)).as_deref(), Some("Ctrl+M"));
        assert_eq!(accelerator_of(&press(u16::from(b'1'), 0x02, CTRL)).as_deref(), Some("Ctrl+1"));
        assert_eq!(accelerator_of(&press(0xDE, 0x0B, CTRL)).as_deref(), Some("Ctrl+0"));
        assert_eq!(accelerator_of(&press(VK_NUMPAD1, 0x4F, CTRL)), None);
        let alt = Mods { alt: true, ..Mods::default() };
        assert_eq!(accelerator_of(&press(VK_NEXT, 0x51, alt)).as_deref(), Some("Alt+PageDown"));
        assert_eq!(accelerator_of(&press(VK_SPACE, 0x39, CTRL)).as_deref(), Some("Ctrl+Space"));
        assert_eq!(accelerator_of(&press(VK_BACK, 0x0E, CTRL)).as_deref(), Some("Ctrl+Backspace"));
        let win = Mods { win: true, shift: true, ..Mods::default() };
        assert_eq!(accelerator_of(&press(VK_F13, 0x64, win)).as_deref(), Some("Shift+Win+F13"));
        assert_eq!(accelerator_of(&bare(VK_F24, 0x76)).as_deref(), Some("F24"));
        assert_eq!(accelerator_of(&bare(VK_RETURN, 0x1C)), None);
    }

    #[test]
    fn a_shortcut_splits_at_every_plus_but_the_last_character() {
        assert_eq!(accelerator_keys("+"), ["+"]);
        assert_eq!(accelerator_keys("++"), ["+"]);
        assert_eq!(accelerator_keys(" Ctrl + Alt + Delete "), ["Ctrl", "Alt", "Delete"]);
        assert!(accelerator_keys("").is_empty());
        assert_eq!(spaced_accelerator("F10"), "F10");
    }
}
