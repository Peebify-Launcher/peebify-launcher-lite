// ------------ Fields ------------
// Text fields: their look, the editor behind each one, the value views read and set, typing and selection, what a
// field shows, the character boxes the input method asks for, and the field on the compositor.

use std::cell::RefCell;
use std::collections::HashMap;

use windows::Foundation::TimeSpan;
use windows::UI::Composition::{
    AnimationIterationBehavior, CompositionColorBrush, CompositionDrawingSurface, CompositionStretch,
    CompositionSurfaceBrush, Compositor, ContainerVisual, ICompositionSurface, SpriteVisual, Visual,
};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextLayout, DWRITE_CLUSTER_METRICS, DWRITE_LINE_METRICS, DWRITE_TEXT_METRICS,
};
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F1, VK_F24, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_PROCESSKEY,
    VK_RETURN, VK_RIGHT, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime;
use windows::core::{Interface, Result as Tried, HSTRING};
use windows_numerics::{Matrix3x2, Vector2, Vector3};

use crate::compose::Compose;
use crate::event::{Cursor, Event, Focus, Hit, Input, Key};
use crate::ime::{self, Composition};
use crate::look::Content;
use crate::scene::{NodeId, Property, Scene};
use crate::spring::Motion;
use crate::text::{self, TextLook};
use crate::thread::{Message, Ui};
use crate::window::{self, WindowId};
use crate::{clipboard, focus, Color, Px, Rect};

const BULLET: u16 = 0x2022;
const SURFACE_KEY: u64 = crate::devices::HANDED_KEY;
const BLINK_FOREVER: u32 = u32::MAX;
const WORD_GAP: [u16; 4] = [0x09, 0x20, 0xA0, 0x3000];
const OPEN: f32 = 1.0e5;

// ------------ The Look ------------
// What a field asks for: its text look, placeholder, caret and selection colours, masking and typing limits.
// A hidden field takes typing but draws nothing, as the one-time-code cells draw themselves.

#[derive(Clone, Debug, PartialEq)]
pub struct FieldLook {
    pub text: TextLook,
    pub placeholder: String,
    pub placeholder_color: Color,
    pub caret: Color,
    pub selection: Color,
    pub mask: bool,
    pub max_len: Option<usize>,
    pub digits: bool,
    pub hidden: bool,
}

pub const INPUT: Input =
    Input { hit: Hit::Box, focus: Focus::Stop, cursor: Cursor::Text, disabled: false, drag: false, inert: false };

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rules {
    pub mask: bool,
    pub digits: bool,
    pub max_len: Option<usize>,
}

impl FieldLook {
    // Returns the field's typing rules: masking, digits only and the length limit.
    pub(crate) fn rules(&self) -> Rules {
        Rules { mask: self.mask, digits: self.digits, max_len: self.max_len }
    }
}

// ------------ The Editor ------------
// One field's value as UTF-16 units, the anchor and caret of its selection, its composition, its scroll in physical
// px and what its last drawing was made from. Every rule here is plain data, so the tests need no window.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Pending {
    pub at: (f32, f32),
    pub count: u8,
    pub shift: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Editor {
    pub text: Vec<u16>,
    pub anchor: usize,
    pub caret: usize,
    pub comp: Option<Composition>,
    pub completing: bool,
    pub settled: bool,
    pub pending: Option<Pending>,
    pub dragging: bool,
    pub scroll: f32,
    pub focused: bool,
    pub blink: u32,
    pub dirty: bool,
    pub seen: (i32, u32),
}

// Tells whether a unit is a space that separates words.
fn gap(unit: u16) -> bool {
    WORD_GAP.contains(&unit)
}

// Returns a unit's word class, so a word is a run of units of one class.
fn kind(unit: u16) -> u8 {
    match unit {
        unit if gap(unit) => 0,
        0x3040..=0x309F => 2,
        0x30A0..=0x30FF => 3,
        0x3400..=0x9FFF => 4,
        0xD800..=0xDFFF => 5,
        0x30..=0x39 | 0x41..=0x5A | 0x61..=0x7A | 0x5F | 0x80..=0x2FFF => 1,
        _ => 6,
    }
}

// Returns the unit offsets between code points, from zero to the end.
pub(crate) fn points(text: &[u16]) -> Vec<usize> {
    let mut stops = vec![0];
    let mut at = 0;
    for found in char::decode_utf16(text.iter().copied()) {
        at += found.map_or(1, char::len_utf16);
        stops.push(at);
    }
    stops
}

// Drops line breaks and, for a digits-only field, everything but digits, folding full-width ones.
pub(crate) fn cleaned(units: &[u16], rules: Rules) -> Vec<u16> {
    let kept = units.iter().copied().filter(|unit| *unit != 0x0D && *unit != 0x0A);
    if !rules.digits {
        return kept.collect();
    }
    kept.filter_map(|unit| match unit {
        0x30..=0x39 => Some(unit),
        0xFF10..=0xFF19 => Some(unit - 0xFF10 + 0x30),
        _ => None,
    })
    .collect()
}

impl Editor {
    // Returns the selection's start and end in order.
    pub(crate) fn selection(&self) -> (usize, usize) {
        (self.anchor.min(self.caret), self.anchor.max(self.caret))
    }

    // Returns the selected units.
    pub(crate) fn selected(&self) -> &[u16] {
        let (from, to) = self.selection();
        &self.text[from.min(self.text.len())..to.min(self.text.len())]
    }

    // Returns the value with the composition spliced in at its start.
    pub(crate) fn shown(&self) -> Vec<u16> {
        let Some(comp) = &self.comp else {
            return self.text.clone();
        };
        let at = comp.start.min(self.text.len());
        let mut shown = self.text[..at].to_vec();
        shown.extend_from_slice(&comp.text);
        shown.extend_from_slice(&self.text[at..]);
        shown
    }

    // Returns the caret in the shown text, inside the composition while composing.
    pub(crate) fn shown_caret(&self) -> usize {
        match &self.comp {
            Some(comp) => comp.start + comp.cursor.min(comp.text.len()),
            None => self.caret,
        }
    }

    // Restarts the caret blink and marks the field to be drawn again.
    pub(crate) fn touch(&mut self) {
        self.blink = self.blink.wrapping_add(1);
        self.dirty = true;
    }

    // Removes the selected text and tells whether there was any.
    pub(crate) fn cut_selection(&mut self) -> bool {
        let (from, to) = self.selection();
        let to = to.min(self.text.len());
        if from >= to {
            return false;
        }
        self.text.drain(from..to);
        (self.caret, self.anchor) = (from, from);
        true
    }

    // Replaces the selection with cleaned text cut to the length limit, telling whether anything changed.
    pub(crate) fn insert(&mut self, units: &[u16], rules: Rules) -> bool {
        let units = cleaned(units, rules);
        let cut = self.cut_selection();
        let room = rules.max_len.map_or(usize::MAX, |limit| limit.saturating_sub(self.text.len()));
        let mut take = units.len().min(room);
        if take > 0 && take < units.len() && (0xD800..=0xDBFF).contains(&units[take - 1]) {
            take -= 1;
        }
        let at = self.caret.min(self.text.len());
        self.text.splice(at..at, units[..take].iter().copied());
        (self.caret, self.anchor) = (at + take, at + take);
        self.settled = false;
        self.touch();
        cut || take > 0
    }

    // Moves the caret, keeping the anchor when the selection is being extended.
    pub(crate) fn move_to(&mut self, at: usize, extend: bool) {
        self.caret = at.min(self.text.len());
        if !extend {
            self.anchor = self.caret;
        }
        self.touch();
    }

    // Selects the editor's whole value.
    pub(crate) fn select_all(&mut self) {
        (self.anchor, self.caret) = (0, self.text.len());
        self.touch();
    }

    // Returns the stop just before a position, or the start.
    fn before(&self, stops: &[usize], at: usize) -> usize {
        stops.iter().rev().copied().find(|stop| *stop < at).unwrap_or(0)
    }

    // Returns the stop just after a position, or the end.
    fn after(&self, stops: &[usize], at: usize) -> usize {
        stops.iter().copied().find(|stop| *stop > at).unwrap_or(self.text.len()).min(self.text.len())
    }

    // Returns where the word before a position starts, or the start in a masked field.
    fn word_before(&self, mut at: usize, mask: bool) -> usize {
        if mask {
            return 0;
        }
        while at > 0 && gap(self.text[at - 1]) {
            at -= 1;
        }
        if let Some(found) = at.checked_sub(1).map(|last| kind(self.text[last])) {
            while at > 0 && kind(self.text[at - 1]) == found {
                at -= 1;
            }
        }
        at
    }

    // Returns where the next word ends past its gap, or the end in a masked field.
    fn word_after(&self, mut at: usize, mask: bool) -> usize {
        let length = self.text.len();
        if mask {
            return length;
        }
        if let Some(found) = self.text.get(at).map(|unit| kind(*unit)).filter(|found| *found != 0) {
            while at < length && kind(self.text[at]) == found {
                at += 1;
            }
        }
        while at < length && gap(self.text[at]) {
            at += 1;
        }
        at
    }

    // Moves the caret one cluster or word left, or to the selection's start when collapsing it.
    pub(crate) fn left(&mut self, stops: &[usize], extend: bool, word: bool, mask: bool) {
        let to = if word {
            self.word_before(self.caret, mask)
        } else if !extend && self.anchor != self.caret {
            self.selection().0
        } else {
            self.before(stops, self.caret)
        };
        self.move_to(to, extend);
    }

    // Moves the caret one cluster or word right, or to the selection's end when collapsing it.
    pub(crate) fn right(&mut self, stops: &[usize], extend: bool, word: bool, mask: bool) {
        let to = if word {
            self.word_after(self.caret, mask)
        } else if !extend && self.anchor != self.caret {
            self.selection().1
        } else {
            self.after(stops, self.caret)
        };
        self.move_to(to, extend);
    }

    // Deletes the selection or the cluster or word before the caret, telling whether anything went.
    pub(crate) fn backspace(&mut self, stops: &[usize], word: bool, mask: bool) -> bool {
        if self.cut_selection() {
            self.touch();
            return true;
        }
        if self.caret == 0 {
            return false;
        }
        let from = if word { self.word_before(self.caret, mask) } else { self.before(stops, self.caret) };
        self.text.drain(from..self.caret);
        (self.caret, self.anchor) = (from, from);
        self.touch();
        true
    }

    // Deletes the selection or the cluster or word after the caret, telling whether anything went.
    pub(crate) fn delete(&mut self, stops: &[usize], word: bool, mask: bool) -> bool {
        if self.cut_selection() {
            self.touch();
            return true;
        }
        if self.caret >= self.text.len() {
            return false;
        }
        let to = if word { self.word_after(self.caret, mask) } else { self.after(stops, self.caret) };
        self.text.drain(self.caret..to);
        self.touch();
        true
    }

    // Selects the word at a position, or everything in a masked field.
    pub(crate) fn select_word(&mut self, at: usize, mask: bool) {
        if mask {
            return self.select_all();
        }
        let at = at.min(self.text.len());
        let found = match (self.text.get(at), at.checked_sub(1).and_then(|last| self.text.get(last))) {
            (Some(unit), _) => kind(*unit),
            (None, Some(unit)) => kind(*unit),
            (None, None) => 0,
        };
        let (mut from, mut to) = (at, at);
        while from > 0 && kind(self.text[from - 1]) == found {
            from -= 1;
        }
        while to < self.text.len() && kind(self.text[to]) == found {
            to += 1;
        }
        (self.anchor, self.caret) = (from, to);
        self.touch();
    }
}

// ------------ What Is Shown ------------
// The text a field shows (the value with its composition, bullets when masked, upper case when its look asks) and
// where each shown unit falls in it, so the caret, selection and clauses map onto the drawn text.

// Returns the text a field draws, bulleted or upper-cased as asked, with where each unit falls.
pub(crate) fn display(shown: &[u16], look: &FieldLook) -> (Vec<u16>, Vec<usize>) {
    let mut drawn = Vec::with_capacity(shown.len());
    let mut map = Vec::with_capacity(shown.len() + 1);
    let mut buffer = [0u16; 2];
    for found in char::decode_utf16(shown.iter().copied()) {
        let (one, units) = match found {
            Ok(one) => (one, one.len_utf16()),
            Err(_) => (char::REPLACEMENT_CHARACTER, 1),
        };
        map.extend(std::iter::repeat_n(drawn.len(), units));
        if look.mask {
            drawn.push(BULLET);
            continue;
        }
        let mut upper = one.to_uppercase();
        let raised = match (look.text.upper, upper.next(), upper.next()) {
            (true, Some(raised), None) if raised.len_utf16() == one.len_utf16() => raised,
            _ => one,
        };
        drawn.extend_from_slice(raised.encode_utf16(&mut buffer));
    }
    map.push(drawn.len());
    (drawn, map)
}

// Returns the shown unit a drawn position falls at.
pub(crate) fn unmap(map: &[usize], at: usize) -> usize {
    map.iter().position(|drawn| *drawn >= at).unwrap_or(map.len().saturating_sub(1))
}

// ------------ The Editors ------------
// Every field's editor, kept on the UI thread by its scene's serial and its node, made the first time anything asks
// for it and dropped when its node is gone. Windows that lost the keyboard are listed so their carets rest.

#[derive(Default)]
struct Editors {
    open: HashMap<(u32, NodeId), Editor>,
    quiet: Vec<u32>,
}

thread_local! {
    static EDITORS: RefCell<Editors> = RefCell::new(Editors::default());
    static HANDOFF: RefCell<Option<(NodeId, Shown)>> = const { RefCell::new(None) };
}

// Runs a job on the thread's editors, or nothing when they are busy or gone.
fn editors<R>(job: impl FnOnce(&mut Editors) -> R) -> Option<R> {
    EDITORS.try_with(|kept| kept.try_borrow_mut().ok().map(|mut kept| job(&mut kept))).ok().flatten()
}

// Marks a window's fields as without the keyboard or not, so their carets rest, and redraws them.
pub(crate) fn quiet(serial: u32, quiet: bool) {
    editors(|kept| {
        kept.quiet.retain(|kept| *kept != serial);
        if quiet {
            kept.quiet.push(serial);
        }
        for (_, editor) in kept.open.iter_mut().filter(|((owner, _), _)| *owner == serial) {
            editor.dirty = true;
        }
    });
}

// Drops every editor of a scene that has gone.
pub(crate) fn forget(serial: u32) {
    editors(|kept| {
        kept.quiet.retain(|kept| *kept != serial);
        kept.open.retain(|(owner, _), _| *owner != serial);
    });
}

// Returns a new empty editor marked to be drawn.
fn fresh() -> Editor {
    Editor { dirty: true, ..Editor::default() }
}

// Runs a job on a field's editor, making the editor the first time.
pub(crate) fn editing<R>(scene: &Scene, node: NodeId, job: impl FnOnce(&mut Editor) -> R) -> Option<R> {
    editors(|kept| job(kept.open.entry((scene.serial, node)).or_insert_with(fresh)))
}

// Returns the field in this scene that is composing, if any.
pub(crate) fn composer(scene: &Scene) -> Option<NodeId> {
    let serial = scene.serial;
    let found = editors(|kept| {
        let mut open = kept.open.iter();
        open.find(|((owner, _), editor)| *owner == serial && editor.comp.is_some()).map(|((_, id), _)| *id)
    });
    found.flatten()
}

// Returns a node's field look, or nothing when it is not a field.
pub(crate) fn look_of(scene: &Scene, node: NodeId) -> Option<FieldLook> {
    match scene.content(node) {
        Some(Content::Field(look)) => Some(look.clone()),
        _ => None,
    }
}

// Runs an editing job on a field and raises an edited event when the job changed the value.
pub(crate) fn edit(scene: &mut Scene, node: NodeId, job: impl FnOnce(&mut Editor) -> bool) -> bool {
    let Some(changed) = editing(scene, node, job) else {
        return false;
    };
    if changed {
        scene.raise(Event::Edited { node });
    }
    true
}

// Returns a field's value, or an empty string when it has none.
pub fn value(scene: &Scene, id: NodeId) -> String {
    editing(scene, id, |editor| String::from_utf16_lossy(&editor.text)).unwrap_or_default()
}

// Sets a field's value with the caret at the end and any composition ended, unless it is unchanged.
pub fn set_value(scene: &mut Scene, id: NodeId, value: &str) {
    scene.touch();
    if look_of(scene, id).is_none() {
        return;
    }
    let units: Vec<u16> = value.encode_utf16().collect();
    editing(scene, id, |editor| {
        if editor.text != units {
            editor.text = units;
            (editor.caret, editor.anchor, editor.comp, editor.completing) = (0, 0, None, false);
            let end = editor.text.len();
            editor.move_to(end, false);
        }
    });
}

// Selects a field's whole value.
pub fn select_all(scene: &mut Scene, id: NodeId) {
    scene.touch();
    if look_of(scene, id).is_some() {
        editing(scene, id, Editor::select_all);
    }
}

// Tells whether the input method is composing in a field.
pub fn composing(scene: &Scene, id: NodeId) -> bool {
    editing(scene, id, |editor| editor.comp.is_some()).unwrap_or(false)
}

// ------------ Typing ------------
// A focused field takes the editing keys and typed characters. While it composes, the input method has every key.
// Tab, Escape, the vertical and page keys and the function keys go on to focus moves and the views.

// Hands a key to a focused field along with its window's handle for the clipboard.
pub(crate) fn key(ui: &mut Ui, window: WindowId, scene: &mut Scene, node: NodeId, key: &Key) -> bool {
    let hwnd = window::hwnd(ui, window);
    keyed(scene, node, key, hwnd)
}

// Tells whether a key goes past the field to focus moves and the views.
fn left_alone(key: &Key) -> bool {
    let vk = key.vk;
    key.system
        || [VK_TAB.0, VK_ESCAPE.0, VK_UP.0, VK_DOWN.0, VK_PRIOR.0, VK_NEXT.0].contains(&vk)
        || (VK_F1.0..=VK_F24.0).contains(&vk)
}

// Applies an editing key to a field and tells whether the field took the key.
pub(crate) fn keyed(scene: &mut Scene, node: NodeId, key: &Key, hwnd: Option<isize>) -> bool {
    let Some(look) = look_of(scene, node) else {
        return false;
    };
    if left_alone(key) {
        return false;
    }
    if !key.down || key.vk == VK_PROCESSKEY.0 || composing(scene, node) {
        return true;
    }
    let (rules, mods) = (look.rules(), key.mods);
    let stops = stops(scene, node, &look);
    let (shift, ctrl) = (mods.shift, mods.ctrl && !mods.alt);
    if key.vk == VK_RETURN.0 {
        scene.raise(Event::Submit { node });
        return true;
    }
    if ctrl && key.vk == u16::from(b'A') {
        return edit(scene, node, |editor| {
            editor.select_all();
            false
        });
    }
    if clipboard::keys(scene, node, key, hwnd, rules) {
        return true;
    }
    edit(scene, node, |editor| {
        match key.vk {
            vk if vk == VK_LEFT.0 => editor.left(&stops, shift, ctrl, rules.mask),
            vk if vk == VK_RIGHT.0 => editor.right(&stops, shift, ctrl, rules.mask),
            vk if vk == VK_HOME.0 => editor.move_to(0, shift),
            vk if vk == VK_END.0 => editor.move_to(editor.text.len(), shift),
            vk if vk == VK_BACK.0 => return editor.backspace(&stops, ctrl, rules.mask),
            vk if vk == VK_DELETE.0 => return editor.delete(&stops, ctrl, rules.mask),
            _ => {}
        }
        false
    })
}

// Inserts a typed character into a field, swallowing control characters and typing while composing.
pub(crate) fn char(scene: &mut Scene, node: NodeId, typed: char) -> bool {
    let Some(look) = look_of(scene, node) else {
        return false;
    };
    if composing(scene, node) || typed < ' ' || typed == '\u{7f}' {
        return true;
    }
    let mut buffer = [0u16; 2];
    let units = typed.encode_utf16(&mut buffer).to_vec();
    edit(scene, node, |editor| editor.insert(&units, look.rules()))
}

// Returns the caret stops of a field's value, clusters as laid out or code points when masked.
fn stops(scene: &Scene, node: NodeId, look: &FieldLook) -> Vec<usize> {
    let text = editing(scene, node, |editor| editor.text.clone()).unwrap_or_default();
    if look.mask {
        return points(&text);
    }
    let laid = text::layout(&single(look, String::from_utf16_lossy(&text)), scene.scale, OPEN);
    laid.map_or_else(|| points(&text), |laid| clusters(&laid))
}

// Returns the unit offsets between a layout's clusters.
fn clusters(layout: &IDWriteTextLayout) -> Vec<usize> {
    let mut count = 0u32;
    let _ = unsafe { layout.GetClusterMetrics(None, &mut count) };
    let mut metrics = vec![DWRITE_CLUSTER_METRICS::default(); count as usize];
    if count > 0 && unsafe { layout.GetClusterMetrics(Some(&mut metrics), &mut count) }.is_err() {
        return Vec::new();
    }
    let mut stops = vec![0];
    for cluster in metrics.iter().take(count as usize) {
        let next = stops.last().copied().unwrap_or(0) + usize::from(cluster.length);
        stops.push(next);
    }
    stops
}

// Hands an input method message to the field's composition.
pub(crate) fn ime(ui: &mut Ui, window: WindowId, scene: &mut Scene, node: NodeId, message: &Message) -> bool {
    ime::apply(ui, window, scene, node, message)
}

// ------------ Geometry ------------
// One laid shown text at the field's scale, its left edge after centring and scrolling, all in physical px.
// Scrolling keeps the caret in view, and while composing the clause being converted too.

pub(crate) struct Geo {
    pub layout: IDWriteTextLayout,
    pub map: Vec<usize>,
    pub x: f32,
    pub top: f32,
    pub line: f32,
    pub baseline: f32,
    pub size: (f32, f32),
}

// Returns the field's text look as one plain unwrapped line of the given text.
fn single(look: &FieldLook, text: String) -> TextLook {
    let mut laid = look.text.clone();
    laid.text = text;
    (laid.wrap, laid.centered, laid.trim, laid.upper) = (None, false, crate::runs::Trim::None, false);
    laid.runs.clear();
    laid
}

// Returns a field's laid size in physical px.
pub(crate) fn extent(scene: &Scene, node: NodeId) -> (f32, f32) {
    let rect = scene.node(node).map(|found| found.laid.unwrap_or(found.rect)).unwrap_or_default();
    ((rect.w * scene.scale).round(), (rect.h * scene.scale).round())
}

// Returns the caret width in physical px, at least one.
pub(crate) fn caret_width(scale: f32) -> f32 {
    scale.round().max(1.0)
}

// Lays a field's shown text and scrolls it to keep the caret and the converted clause in view.
pub(crate) fn geometry(editor: &mut Editor, look: &FieldLook, size: (f32, f32), scale: f32) -> Option<Geo> {
    let (drawn, map) = display(&editor.shown(), look);
    let layout = text::layout(&single(look, String::from_utf16_lossy(&drawn)), scale, OPEN)?;
    let mut metrics = DWRITE_TEXT_METRICS::default();
    unsafe { layout.GetMetrics(&mut metrics) }.ok()?;
    let mut lines = [DWRITE_LINE_METRICS::default(); 1];
    let mut count = 0u32;
    let _ = unsafe { layout.GetLineMetrics(Some(&mut lines), &mut count) };
    let line = text::caret_at(&layout, 0).h.max(1.0);
    let full = metrics.widthIncludingTrailingWhitespace;
    let room = (size.0 - caret_width(scale)).max(0.0);
    let x_of = |at: usize| text::caret_at(&layout, map.get(at).copied().unwrap_or(drawn.len())).x;
    let origin = if look.text.centered && full <= room { ((size.0 - full) / 2.0).round() } else { 0.0 };
    if origin > 0.0 {
        editor.scroll = 0.0;
    } else {
        if let Some(comp) = &editor.comp {
            let end = x_of(comp.start + comp.kept().end);
            if end - editor.scroll > room {
                editor.scroll = end - room;
            }
        }
        let caret = x_of(editor.shown_caret());
        if caret - editor.scroll > room {
            editor.scroll = caret - room;
        }
        if caret - editor.scroll < 0.0 {
            editor.scroll = caret;
        }
        editor.scroll = editor.scroll.clamp(0.0, (full - room).max(0.0)).round();
    }
    let boxed = match look.text.line_height {
        text::LineHeight::Times(times) => times * look.text.font.size * scale,
        text::LineHeight::Normal => line,
    };
    let top = ((size.1 - boxed) / 2.0).floor() + ((boxed - line) / 2.0).floor();
    let baseline = if count > 0 { lines[0].baseline } else { line * 0.8 };
    Some(Geo { layout, map, x: origin - editor.scroll, top, line, baseline, size })
}

// ------------ The Drawing And The Character Boxes ------------
// A field's drawing is made on the scene's side from its editor and handed to the canvas once per change.
// The input method gets the focused field's composed character boxes, or its caret, in the window's CSS px.

#[derive(Clone, Default)]
pub(crate) struct Shown {
    pub layout: Option<IDWriteTextLayout>,
    pub placeholder: bool,
    pub x: f32,
    pub top: f32,
    pub selection: Vec<Rect>,
    pub lines: Vec<Rect>,
    pub caret: Option<Rect>,
    pub blink: u32,
}

// Works out what a field's surface shows: text or placeholder, selection, clause lines and caret.
pub(crate) fn show(editor: &mut Editor, look: &FieldLook, size: (f32, f32), scale: f32) -> Shown {
    if look.hidden {
        return Shown { blink: editor.blink, ..Shown::default() };
    }
    let Some(geo) = geometry(editor, look, size, scale) else {
        return Shown::default();
    };
    let map = |at: usize| geo.map.get(at).copied().unwrap_or(geo.map.len().saturating_sub(1));
    let band = |found: &Rect| Rect { x: (geo.x + found.x).round(), y: geo.top, w: found.w.round(), h: geo.line };
    let empty = editor.shown().is_empty();
    let mut shown = Shown { x: geo.x, top: geo.top, blink: editor.blink, ..Shown::default() };
    shown.layout = Some(geo.layout.clone());
    if empty && !look.placeholder.is_empty() {
        let hint = text::layout(&single(look, look.placeholder.clone()), scale, OPEN);
        let mut wide = DWRITE_TEXT_METRICS::default();
        if let Some(hint) = hint.filter(|hint| unsafe { hint.GetMetrics(&mut wide) }.is_ok()) {
            let centred = look.text.centered && wide.widthIncludingTrailingWhitespace <= geo.size.0;
            let x = if centred { ((geo.size.0 - wide.widthIncludingTrailingWhitespace) / 2.0).round() } else { 0.0 };
            (shown.layout, shown.placeholder, shown.x) = (Some(hint), true, x);
        }
    }
    let (from, to) = editor.selection();
    if editor.focused && editor.comp.is_none() && from != to {
        shown.selection = text::range_boxes(&geo.layout, map(from)..map(to)).iter().map(band).collect();
    }
    if let Some(comp) = &editor.comp {
        shown.lines = ime::lines(comp, &geo, scale);
    }
    if editor.focused && (editor.comp.is_some() || from == to) {
        let at = text::caret_at(&geo.layout, map(editor.shown_caret())).x;
        let w = caret_width(scale);
        let x = (geo.x + at).round().clamp(0.0, (geo.size.0 - w).max(0.0));
        shown.caret = Some(Rect { x, y: geo.top, w, h: geo.line });
    }
    shown
}

// Maps a box in a field's physical px into the window's CSS px.
pub(crate) fn into_window(scene: &Scene, node: NodeId, found: Rect, scale: f32) -> Rect {
    let world: Matrix3x2 = scene.world(node);
    let (x, y) = (found.x / scale, found.y / scale);
    Rect {
        x: world.M31 + x * world.M11 + y * world.M21,
        y: world.M32 + x * world.M12 + y * world.M22,
        w: found.w / scale * world.M11.abs(),
        h: found.h / scale * world.M22.abs(),
    }
}

// Updates focus and redraws changed fields, then returns the focused field's character boxes.
pub(crate) fn char_boxes(scene: &mut Scene) -> Vec<Rect> {
    let (serial, scale, focused) = (scene.serial, scene.scale, focus::focused(scene));
    let fields: Vec<(NodeId, FieldLook)> = (0..scene.slots.len() as u32)
        .filter_map(|index| {
            let generation = scene.slots.get(index as usize)?.generation;
            let id = NodeId { index, generation };
            Some((id, look_of(scene, id)?))
        })
        .collect();
    let sizes: Vec<(f32, f32)> = fields.iter().map(|(id, _)| extent(scene, *id)).collect();
    let mut handed = Vec::new();
    let mut edited = Vec::new();
    let mut boxes = Vec::new();
    editors(|kept| {
        let quiet = kept.quiet.contains(&serial);
        kept.open.retain(|(owner, id), _| *owner != serial || fields.iter().any(|(field, _)| field == id));
        for ((id, look), size) in fields.iter().zip(&sizes) {
            let editor = kept.open.entry((serial, *id)).or_insert_with(fresh);
            let now = focused == Some(*id) && !quiet;
            if now != editor.focused {
                editor.focused = now;
                editor.touch();
                editor.completing |= !now && editor.comp.is_some();
                if editor.settle(look.rules()) {
                    edited.push(*id);
                }
            }
            let seen = (size.0 as i32, scale.to_bits());
            if std::mem::replace(&mut editor.seen, seen) != seen {
                editor.dirty = true;
            }
            if std::mem::take(&mut editor.dirty) {
                handed.push((*id, Content::Field(look.clone()), *size, show(editor, look, *size, scale)));
            }
        }
        boxes = fields
            .iter()
            .zip(&sizes)
            .filter(|((id, _), _)| focused == Some(*id) && !quiet)
            .filter_map(|((id, look), size)| {
                let editor = kept.open.get_mut(&(serial, *id))?;
                Some((*id, ime::spots(editor, look, *size, scale)))
            })
            .collect::<Vec<_>>();
    });
    for node in edited {
        scene.raise(Event::Edited { node });
    }
    for (id, content, size, shown) in handed {
        hand(Some((id, shown)));
        let area = Px { x: 0, y: 0, w: size.0 as i32, h: size.1 as i32 };
        if let Err(error) = scene.canvas.dress(id, &content, area) {
            log::debug!("A field could not be drawn: {error}");
        }
        hand(None);
    }
    let mut placed = Vec::new();
    for (id, spots) in boxes {
        placed.extend(spots.into_iter().map(|spot| into_window(scene, id, spot, scale)));
    }
    placed
}

// Puts what a field shows in the handoff slot for the canvas, or clears the slot.
fn hand(shown: Option<(NodeId, Shown)>) {
    let _ = HANDOFF.try_with(|slot| {
        if let Ok(mut slot) = slot.try_borrow_mut() {
            *slot = shown;
        }
    });
}

// Takes what was handed for this field, if anything.
fn handed(id: NodeId) -> Option<Shown> {
    let taken = HANDOFF.try_with(|slot| slot.try_borrow_mut().ok()?.take_if(|(node, _)| *node == id));
    taken.ok().flatten().map(|(_, shown)| shown)
}

// ------------ On The Canvas ------------
// A field on the compositor is its drawn text and a caret sprite blinking at the system's caret rate.
// It keeps what it was last handed, so a resize, a new scale or new devices draw it again.

struct Drawn {
    id: NodeId,
    sprite: SpriteVisual,
    brush: CompositionSurfaceBrush,
    caret: SpriteVisual,
    tint: CompositionColorBrush,
    surface: Option<(u32, (i32, i32), CompositionDrawingSurface)>,
    size: (i32, i32),
    look: Option<FieldLook>,
    shown: Shown,
    blinking: Option<u32>,
}

#[derive(Default)]
struct Fields(HashMap<u32, Drawn>);

// Makes a field's container with its text sprite and a hidden caret sprite.
fn made(compositor: &Compositor, id: NodeId) -> Tried<(ContainerVisual, Drawn)> {
    let root = compositor.CreateContainerVisual()?;
    let sprite = compositor.CreateSpriteVisual()?;
    let brush = compositor.CreateSurfaceBrush()?;
    brush.SetStretch(CompositionStretch::None)?;
    brush.SetHorizontalAlignmentRatio(0.0)?;
    brush.SetVerticalAlignmentRatio(0.0)?;
    sprite.SetBrush(&brush)?;
    let caret = compositor.CreateSpriteVisual()?;
    let tint = compositor.CreateColorBrush()?;
    caret.SetBrush(&tint)?;
    caret.SetOpacity(0.0)?;
    root.Children()?.InsertAtTop(&sprite)?;
    root.Children()?.InsertAtTop(&caret)?;
    let drawn = Drawn {
        id,
        sprite,
        brush,
        caret,
        tint,
        surface: None,
        size: (0, 0),
        look: None,
        shown: Shown::default(),
        blinking: None,
    };
    Ok((root, drawn))
}

// Makes a field's visuals on the compositor and keeps them by its node.
pub(crate) fn make(c: &mut Compose, id: NodeId, content: &Content) -> Option<Visual> {
    let compositor = c.compositor().clone();
    let (root, mut drawn) = match made(&compositor, id) {
        Ok(made) => made,
        Err(error) => {
            log::error!("A field's visuals could not be made: {error}");
            return None;
        }
    };
    if let Content::Field(look) = content {
        drawn.look = Some(look.clone());
    }
    c.kept::<Fields>().0.insert(id.index, drawn);
    root.cast().ok()
}

// Takes the field's new look, size and handed drawing, then paints it.
pub(crate) fn dress(c: &mut Compose, id: NodeId, content: &Content, rect: Rect) {
    let handed = handed(id);
    let Some(drawn) = c.kept::<Fields>().0.get_mut(&id.index).filter(|drawn| drawn.id == id) else {
        return;
    };
    if let Content::Field(look) = content {
        drawn.look = Some(look.clone());
    }
    drawn.size = (rect.w as i32, rect.h as i32);
    if let Some(shown) = handed {
        drawn.shown = shown;
    }
    paint(c, id);
}

// Paints the field again at a new scale.
pub(crate) fn restyle(c: &mut Compose, id: NodeId, _scale: f32) {
    paint(c, id);
}

// Animates nothing and returns false, since a video node has no animated properties.
pub(crate) fn animate(_c: &mut Compose, _id: NodeId, _property: Property, _value: f32, _motion: &Motion) -> bool {
    false
}

// Drops a field's visuals when its node goes.
pub(crate) fn discard(c: &mut Compose, id: NodeId) {
    let fields = &mut c.kept::<Fields>().0;
    if fields.get(&id.index).is_some_and(|drawn| drawn.id == id) {
        fields.remove(&id.index);
    }
}

// Draws the field's surface and places its caret.
fn paint(c: &mut Compose, id: NodeId) {
    let compositor = c.compositor().clone();
    let Some(mut drawn) = c.kept::<Fields>().0.remove(&id.index) else {
        return;
    };
    if let Some(mut devices) = c.devices() {
        if let Err(error) = draw(&mut devices, &mut drawn) {
            let _ = devices.failed(error.code());
        }
    }
    if let Err(error) = place_caret(&compositor, &mut drawn) {
        log::debug!("A field's caret could not be placed: {error}");
    }
    c.kept::<Fields>().0.insert(id.index, drawn);
}

// Draws a field into its own surface, made again for new devices or a new size.
fn draw(devices: &mut crate::devices::Devices, drawn: &mut Drawn) -> Tried<()> {
    let Some(generation) = devices.current() else {
        drawn.surface = None;
        return drawn.brush.SetSurface(None::<&ICompositionSurface>);
    };
    let (number, size) = (generation.number(), (drawn.size.0.max(1), drawn.size.1.max(1)));
    let surface = match &drawn.surface {
        Some((kept, at, surface)) if *kept == number && *at == size => surface.clone(),
        _ => {
            let made = generation.surface(SURFACE_KEY, size.0, size.1).map_err(windows::core::Error::from);
            generation.forget(SURFACE_KEY);
            let made = made?;
            drawn.brush.SetSurface(&made)?;
            drawn.surface = Some((number, size, made.clone()));
            made
        }
    };
    drawn.sprite.SetSize(Vector2 { X: size.0 as f32, Y: size.1 as f32 })?;
    let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
    let mut offset = POINT::default();
    let context: ID2D1DeviceContext = unsafe { interop.BeginDraw(None, &mut offset) }?;
    let painted = fill(&context, drawn, offset, size);
    let ended = unsafe { interop.EndDraw() };
    painted.and(ended)
}

// Turns a colour into a Direct2D colour.
fn color(color: Color) -> D2D1_COLOR_F {
    let channel = |value: u8| f32::from(value) / 255.0;
    D2D1_COLOR_F { r: channel(color.r), g: channel(color.g), b: channel(color.b), a: color.a }
}

// Returns a rectangle as a Direct2D rectangle.
fn area(found: &Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: found.x, top: found.y, right: found.x + found.w, bottom: found.y + found.h }
}

// Draws the selection, the text or placeholder and the clause lines into the field's surface.
fn fill(context: &ID2D1DeviceContext, drawn: &Drawn, offset: POINT, size: (i32, i32)) -> Tried<()> {
    let whole = D2D_RECT_F { left: 0.0, top: 0.0, right: size.0 as f32, bottom: size.1 as f32 };
    unsafe {
        context.SetDpi(96.0, 96.0);
        context.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
        context.PushAxisAlignedClip(&whole, D2D1_ANTIALIAS_MODE_ALIASED);
        context.Clear(Some(&D2D1_COLOR_F::default()));
        context.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
    }
    crate::text::tune(context);
    let drawing = (|| -> Tried<()> {
        let (Some(look), Some(layout)) = (&drawn.look, &drawn.shown.layout) else {
            return Ok(());
        };
        let shown = &drawn.shown;
        if !shown.selection.is_empty() {
            let brush = unsafe { context.CreateSolidColorBrush(&color(look.selection), None) }?;
            for band in &shown.selection {
                unsafe { context.FillRectangle(&area(band), &brush) };
            }
        }
        let ink = if shown.placeholder { look.placeholder_color } else { look.text.color };
        let brush = unsafe { context.CreateSolidColorBrush(&color(ink), None) }?;
        let at = Vector2 { X: shown.x, Y: shown.top };
        unsafe { context.DrawTextLayout(at, layout, &brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT) };
        for line in &shown.lines {
            unsafe { context.FillRectangle(&area(line), &brush) };
        }
        Ok(())
    })();
    unsafe { context.PopAxisAlignedClip() };
    drawing
}

// Places the caret sprite and starts its blink, hiding it when there is no caret to show.
fn place_caret(compositor: &Compositor, drawn: &mut Drawn) -> Tried<()> {
    let shown = !crate::probe::driven() && drawn.look.as_ref().is_some_and(|look| !look.hidden);
    let Some(caret) = drawn.shown.caret.filter(|_| shown) else {
        drawn.blinking = None;
        drawn.caret.StopAnimation(&HSTRING::from("Opacity"))?;
        return drawn.caret.SetOpacity(0.0);
    };
    if let Some(look) = &drawn.look {
        let tint = windows::UI::Color {
            A: (look.caret.a.clamp(0.0, 1.0) * 255.0).round() as u8,
            R: look.caret.r,
            G: look.caret.g,
            B: look.caret.b,
        };
        drawn.tint.SetColor(tint)?;
    }
    drawn.caret.SetOffset(Vector3 { X: caret.x, Y: caret.y, Z: 0.0 })?;
    drawn.caret.SetSize(Vector2 { X: caret.w, Y: caret.h })?;
    if drawn.blinking == Some(drawn.shown.blink) {
        return Ok(());
    }
    drawn.blinking = Some(drawn.shown.blink);
    drawn.caret.StopAnimation(&HSTRING::from("Opacity"))?;
    drawn.caret.SetOpacity(1.0)?;
    let period = unsafe { GetCaretBlinkTime() };
    if period == 0 || period == BLINK_FOREVER {
        return Ok(());
    }
    let blink = compositor.CreateScalarKeyFrameAnimation()?;
    let step = compositor.CreateStepEasingFunction()?;
    blink.InsertKeyFrame(0.0, 1.0)?;
    blink.InsertKeyFrameWithEasingFunction(0.5, 0.0, &step)?;
    blink.InsertKeyFrameWithEasingFunction(1.0, 1.0, &step)?;
    blink.SetDuration(TimeSpan { Duration: i64::from(period) * 2 * 10_000 })?;
    blink.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
    drawn.caret.StartAnimation(&HSTRING::from("Opacity"), &blink)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use crate::event::Mods;
    use crate::flush::tests::scene;
    use crate::runs::Trim;
    use crate::text::{Font, LineHeight};

    use super::*;

    // ------------ Field Tests ------------
    // The editor's rules with no window: caret moves, selection, deleting, masking, limits, one committed composition.
    // Also a field's value through the scene, and what a field shows, with DirectWrite on the CPU.

    const WHITE: Color = Color { r: 255, g: 255, b: 255, a: 1.0 };
    const FREE: Rules = Rules { mask: false, digits: false, max_len: None };

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    fn typed(text: &str) -> Editor {
        let text = units(text);
        let end = text.len();
        Editor { text, caret: end, anchor: end, ..Editor::default() }
    }

    fn look() -> FieldLook {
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
            placeholder: "Search games".to_string(),
            placeholder_color: soft,
            caret: WHITE,
            selection: soft,
            mask: false,
            max_len: None,
            digits: false,
            hidden: false,
        }
    }

    fn key(vk: u16, mods: Mods) -> Key {
        Key { vk, scan: 0, down: true, repeat: false, system: false, mods }
    }

    // ------------ The Editor ------------

    #[test]
    fn the_caret_steps_over_whole_clusters_and_words_and_collapses_a_selection() {
        let text = "ae\u{301} 😀👍🏽 go";
        let laid = text::layout(&single(&look(), text.to_string()), 1.0, OPEN).expect("laid");
        let stops = clusters(&laid);
        assert_eq!(stops, [0, 1, 3, 4, 6, 10, 11, 12, 13]);
        assert_eq!(points(&units(text)), [0, 1, 2, 3, 4, 6, 8, 10, 11, 12, 13]);
        let mut editor = typed(text);
        editor.left(&stops, false, false, false);
        assert_eq!(editor.caret, 12);
        editor.move_to(10, false);
        editor.left(&stops, false, false, false);
        assert_eq!((editor.caret, editor.anchor), (6, 6));
        editor.left(&stops, true, false, false);
        assert_eq!(editor.selection(), (4, 6));
        editor.right(&stops, false, false, false);
        assert_eq!((editor.caret, editor.anchor), (6, 6));
        editor.move_to(0, false);
        editor.right(&stops, false, true, false);
        assert_eq!(editor.caret, 4);
        editor.right(&stops, true, true, false);
        assert_eq!(editor.selection(), (4, 11));
        editor.move_to(13, false);
        editor.left(&stops, false, true, false);
        assert_eq!(editor.caret, 11);
        editor.left(&stops, false, true, true);
        assert_eq!(editor.caret, 0);
        editor.right(&stops, true, true, true);
        assert_eq!(editor.selection(), (0, 13));
        editor.select_all();
        assert_eq!(editor.selected(), units(text));
    }

    #[test]
    fn deleting_takes_a_cluster_a_word_or_the_selection() {
        let text = "say e\u{301}cho now";
        let stops = [0, 1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 12, 13];
        let mut editor = typed(text);
        editor.move_to(6, false);
        assert!(editor.backspace(&stops, false, false));
        assert_eq!(String::from_utf16_lossy(&editor.text), "say cho now");
        assert!(editor.backspace(&stops, true, false));
        assert_eq!((String::from_utf16_lossy(&editor.text), editor.caret), ("cho now".to_string(), 0));
        assert!(!editor.backspace(&stops, false, false));
        assert!(editor.delete(&stops, true, false));
        assert_eq!(String::from_utf16_lossy(&editor.text), "now");
        editor.move_to(1, false);
        editor.move_to(3, true);
        assert!(editor.delete(&stops, false, false));
        assert_eq!((String::from_utf16_lossy(&editor.text), editor.caret), ("n".to_string(), 1));
        assert!(!editor.delete(&stops, false, false));
        let mut words = typed("one two  three");
        words.select_word(5, false);
        assert_eq!(words.selection(), (4, 7));
        words.select_word(8, false);
        assert_eq!(words.selection(), (7, 9));
        words.select_word(14, false);
        assert_eq!(words.selection(), (9, 14));
        words.select_word(2, true);
        assert_eq!(words.selection(), (0, 14));
    }

    #[test]
    fn typing_and_pasting_keep_to_the_length_and_digit_limits() {
        let mut code = typed("12");
        let digits = Rules { digits: true, max_len: Some(6), ..FREE };
        assert!(!code.insert(&units("a"), digits));
        assert!(code.insert(&units("3x４\r\n5"), digits));
        assert_eq!(String::from_utf16_lossy(&code.text), "12345");
        assert!(code.insert(&units("6789"), digits));
        assert_eq!((String::from_utf16_lossy(&code.text), code.caret), ("123456".to_string(), 6));
        assert!(!code.insert(&units("7"), digits));
        code.move_to(0, false);
        code.move_to(2, true);
        assert!(code.insert(&units("99"), digits));
        assert_eq!(String::from_utf16_lossy(&code.text), "993456");
        let mut short = typed("ab");
        assert!(short.insert(&units("c😀"), Rules { max_len: Some(4), ..FREE }));
        assert_eq!(String::from_utf16_lossy(&short.text), "abc");
        assert!(short.insert(&units("x\ny"), FREE));
        assert_eq!(String::from_utf16_lossy(&short.text), "abcxy");
    }

    #[test]
    fn a_masked_field_shows_one_bullet_per_character_and_maps_the_caret_onto_them() {
        let masked = FieldLook { mask: true, ..look() };
        let (drawn, map) = display(&units("a😀b"), &masked);
        assert_eq!(drawn, [BULLET; 3]);
        assert_eq!(map, [0, 1, 1, 2, 3]);
        assert_eq!((unmap(&map, 2), unmap(&map, 3), unmap(&map, 9)), (3, 4, 4));
        let (plain, same) = display(&units("a😀b"), &look());
        assert_eq!((plain, same), (units("a😀b"), vec![0, 1, 1, 3, 4]));
        let upper = FieldLook { text: TextLook { upper: true, ..look().text }, ..look() };
        assert_eq!(display(&units("ff00aa ß"), &upper).0, units("FF00AA ß"));
    }

    // ------------ Composition ------------

    fn japanese(editor: &mut Editor) {
        editor.comp_begin();
        editor.comp_update(units("にほんご"), vec![0; 4], 4);
    }

    #[test]
    fn a_composition_replaces_the_selection_and_its_result_goes_in_once() {
        let mut editor = typed("say hi");
        editor.move_to(4, false);
        editor.move_to(6, true);
        assert!(editor.comp_begin());
        let start = editor.comp.as_ref().map(|comp| comp.start);
        assert_eq!((String::from_utf16_lossy(&editor.text), start), ("say ".into(), Some(4)));
        editor.comp_update(units("にほん"), vec![0; 3], 3);
        assert_eq!(String::from_utf16_lossy(&editor.shown()), "say にほん");
        assert_eq!(editor.shown_caret(), 7);
        assert!(editor.comp_result(&units("日本"), FREE));
        assert!(!editor.comp_end(FREE));
        assert_eq!((String::from_utf16_lossy(&editor.text), editor.caret), ("say 日本".into(), 6));
        let mut cancelled = typed("x");
        japanese(&mut cancelled);
        cancelled.comp_update(Vec::new(), Vec::new(), 0);
        assert!(!cancelled.comp_end(FREE));
        assert_eq!(cancelled.text, units("x"));
        let mut dropped = typed("x");
        japanese(&mut dropped);
        assert!(!dropped.comp_end(FREE));
        assert_eq!((dropped.text.clone(), dropped.comp.is_none()), (units("x"), true));
    }

    #[test]
    fn a_finish_asked_for_commits_once_whether_the_result_the_end_or_nothing_comes_back() {
        let mut result_then_end = typed("");
        japanese(&mut result_then_end);
        assert!(result_then_end.complete());
        assert!(result_then_end.comp_result(&units("日本語"), FREE));
        assert!(!result_then_end.comp_end(FREE));
        assert!(!result_then_end.settle(FREE));
        assert_eq!(result_then_end.text, units("日本語"));
        let mut end_only = typed("");
        japanese(&mut end_only);
        end_only.complete();
        assert!(end_only.comp_end(FREE));
        assert!(!end_only.comp_result(&units("にほんご"), FREE));
        assert_eq!(end_only.text, units("にほんご"));
        assert!(end_only.comp_result(&units("!"), FREE));
        assert_eq!(end_only.text, units("にほんご!"));
        let mut silent = typed("");
        japanese(&mut silent);
        silent.complete();
        assert!(silent.settle(FREE));
        assert!(!silent.comp_result(&units("にほんご"), FREE));
        assert!(!silent.comp_end(FREE));
        assert_eq!(silent.text, units("にほんご"));
        let mut idle = typed("ok");
        assert!(!idle.complete() && !idle.settle(FREE));
        let mut limited = typed("1");
        japanese(&mut limited);
        limited.complete();
        assert!(!limited.comp_end(Rules { digits: true, ..FREE }));
        assert_eq!(limited.text, units("1"));
    }

    // ------------ Through The Scene ------------

    #[test]
    fn a_fields_value_is_read_set_typed_into_and_submitted_through_the_scene() {
        let (mut scene, _) = scene();
        let root = scene.root();
        let field = scene.add(root, Content::Field(look()));
        scene.set_rect(field, Rect { x: 0.0, y: 0.0, w: 200.0, h: 30.0 });
        let label = scene.add(root, Content::Group);
        assert_eq!(value(&scene, field), "");
        set_value(&mut scene, label, "ignored");
        assert_eq!(value(&scene, label), "");
        set_value(&mut scene, field, "Wuthering");
        assert_eq!(value(&scene, field), "Wuthering");
        assert!(scene.raised().is_empty());
        assert!(char(&mut scene, field, '!'));
        assert!(char(&mut scene, field, '\u{8}'));
        assert!(!char(&mut scene, label, 'x'));
        assert_eq!(value(&scene, field), "Wuthering!");
        assert_eq!(scene.raised(), [Event::Edited { node: field }]);
        let ctrl = Mods { ctrl: true, ..Mods::default() };
        assert!(keyed(&mut scene, field, &key(u16::from(b'A'), ctrl), None));
        assert!(keyed(&mut scene, field, &key(VK_BACK.0, Mods::default()), None));
        assert_eq!(value(&scene, field), "");
        assert!(keyed(&mut scene, field, &key(VK_RETURN.0, Mods::default()), None));
        assert_eq!(scene.raised(), [Event::Edited { node: field }, Event::Submit { node: field }]);
        assert!(!keyed(&mut scene, field, &key(VK_TAB.0, Mods::default()), None));
        assert!(!keyed(&mut scene, field, &key(VK_ESCAPE.0, Mods::default()), None));
        assert!(keyed(&mut scene, field, &key(u16::from(b'C'), ctrl), None));
        assert!(keyed(&mut scene, field, &Key { down: false, ..key(u16::from(b'Q'), Mods::default()) }, None));
        set_value(&mut scene, field, "abc");
        select_all(&mut scene, field);
        assert_eq!(editing(&scene, field, |editor| editor.selection()), Some((0, 3)));
        editing(&scene, field, japanese);
        assert!(composing(&scene, field) && composer(&scene) == Some(field));
        assert!(keyed(&mut scene, field, &key(VK_LEFT.0, Mods::default()), None));
        assert!(char(&mut scene, field, 'z'));
        assert_eq!(value(&scene, field), "");
    }

    #[test]
    fn the_flush_step_draws_changed_fields_drops_gone_ones_and_commits_a_composition_that_lost_focus() {
        let (mut scene, _) = scene();
        let root = scene.root();
        let field = scene.add(root, Content::Field(look()));
        scene.set_rect(field, Rect { x: 0.0, y: 0.0, w: 200.0, h: 30.0 });
        assert!(char_boxes(&mut scene).is_empty());
        let drawn = editing(&scene, field, |editor| (editor.dirty, editor.seen));
        assert_eq!(drawn, Some((false, (200, 1.0f32.to_bits()))));
        editing(&scene, field, |editor| {
            japanese(editor);
            editor.focused = true;
        });
        char_boxes(&mut scene);
        assert_eq!(value(&scene, field), "にほんご");
        assert_eq!(scene.raised(), [Event::Edited { node: field }]);
        scene.remove(field);
        char_boxes(&mut scene);
        let left = editors(|kept| kept.open.keys().any(|(_, id)| *id == field));
        assert_eq!(left, Some(false));
    }

    // ------------ What Is Shown ------------

    #[test]
    fn a_field_shows_its_placeholder_caret_selection_and_scroll() {
        let size = (200.0, 30.0);
        let mut empty = Editor { focused: true, ..Editor::default() };
        let shown = show(&mut empty, &look(), size, 1.0);
        assert!(shown.placeholder && shown.layout.is_some() && shown.selection.is_empty());
        let caret = shown.caret.expect("a caret");
        assert_eq!((caret.x, caret.w), (0.0, 1.0));
        assert!(caret.h > 15.0 && caret.y >= 0.0 && caret.y + caret.h <= 30.0, "{caret:?}");
        let centred = FieldLook { text: TextLook { centered: true, ..look().text }, ..look() };
        assert_eq!(show(&mut empty, &centred, size, 1.5).caret.map(|caret| caret.x), Some(100.0));
        let mut words = typed("Search games");
        words.focused = true;
        words.move_to(0, false);
        words.move_to(6, true);
        let shown = show(&mut words, &look(), size, 1.0);
        assert!(!shown.placeholder && shown.caret.is_none() && shown.selection.len() == 1);
        assert!(shown.selection[0].x == 0.0 && shown.selection[0].w > 20.0);
        words.focused = false;
        assert!(show(&mut words, &look(), size, 1.0).selection.is_empty());
        let mut long = typed(&"wide ".repeat(30));
        long.focused = true;
        let shown = show(&mut long, &look(), size, 1.0);
        let caret = shown.caret.expect("a caret");
        assert!(long.scroll > 100.0 && caret.x <= 199.0 && caret.x > 150.0, "{} {caret:?}", long.scroll);
        long.move_to(0, false);
        show(&mut long, &look(), size, 1.0);
        assert_eq!(long.scroll, 0.0);
        let hidden = FieldLook { hidden: true, ..look() };
        let nothing = show(&mut long, &hidden, size, 1.0);
        assert!(nothing.layout.is_none() && nothing.caret.is_none());
        let mut composing = typed("a");
        composing.focused = true;
        composing.comp_begin();
        composing.comp_update(units("今日は"), vec![2, 1, 2], 1);
        let shown = show(&mut composing, &look(), size, 2.0);
        let heights: Vec<f32> = shown.lines.iter().map(|line| line.h).collect();
        assert_eq!(heights, [2.0, 4.0, 2.0]);
        assert!(shown.caret.is_some());
    }
}
