// ------------ Input Methods ------------
// Input methods in a field: their messages read as composition steps, the clauses drawn under the composed text,
// and the calls that tell the input method where the caret is, ask it to finish, or turn it off.

use std::ops::Range;
use std::time::Duration;

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Input::Ime::{
    ImmAssociateContextEx, ImmGetContext, ImmNotifyIME, ImmReleaseContext, ImmSetCandidateWindow,
    ImmSetCompositionWindow, ATTR_TARGET_CONVERTED, ATTR_TARGET_NOTCONVERTED, CANDIDATEFORM, CFS_CANDIDATEPOS,
    CFS_EXCLUDE, CFS_POINT, COMPOSITIONFORM, CPS_COMPLETE, GCS_COMPSTR, GCS_RESULTSTR, HIMC, IACE_DEFAULT,
    IMN_CHANGECANDIDATE, IMN_OPENCANDIDATE, NI_COMPOSITIONSTR,
};
use windows::Win32::UI::WindowsAndMessaging::{
    WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_NOTIFY, WM_IME_STARTCOMPOSITION,
};

use crate::field::{self, Editor, FieldLook, Geo, Rules};
use crate::scene::{NodeId, Scene};
use crate::thread::{Message, Payload, Ui};
use crate::window::{self, WindowId};
use crate::{input, text, Rect};

// ------------ What A Message Means ------------
// Each input-method message as the steps a field takes, read from the copy made while the message lived: a result
// before the composition that follows it, and a composition message with no flags as the composition emptied.

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Step {
    Start,
    Update { text: Vec<u16>, attrs: Vec<u8>, cursor: usize },
    Result(Vec<u16>),
    End,
    Place,
}

// Tells whether a message belongs to the input method: composition messages and candidate notices.
pub(crate) fn takes(message: &Message) -> bool {
    match message.id {
        WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION | WM_IME_ENDCOMPOSITION => true,
        WM_IME_NOTIFY => matches!(message.wparam as u32, IMN_OPENCANDIDATE | IMN_CHANGECANDIDATE),
        _ => false,
    }
}

// Reads an input-method message as field steps, a result before the composition that follows it.
pub(crate) fn steps(message: &Message) -> Vec<Step> {
    match message.id {
        WM_IME_STARTCOMPOSITION => vec![Step::Start],
        WM_IME_ENDCOMPOSITION => vec![Step::End],
        WM_IME_NOTIFY if takes(message) => vec![Step::Place],
        WM_IME_COMPOSITION => {
            let Some(Payload::Ime { composition, result, attrs, cursor }) = &message.payload else {
                return Vec::new();
            };
            let flags = message.lparam as u32;
            let mut found = Vec::new();
            if flags & GCS_RESULTSTR.0 != 0 {
                found.push(Step::Result(result.encode_utf16().collect()));
            }
            if flags & GCS_COMPSTR.0 != 0 || flags == 0 {
                let text: Vec<u16> = if flags == 0 { Vec::new() } else { composition.encode_utf16().collect() };
                let attrs = if flags == 0 { Vec::new() } else { attrs.clone() };
                let cursor = usize::try_from(*cursor).unwrap_or(0).min(text.len());
                found.push(Step::Update { text, attrs, cursor });
            }
            found
        }
        _ => Vec::new(),
    }
}

// ------------ A Composition ------------
// The text being composed, where in the field it starts, its attributes and the input method's cursor, all in
// UTF-16 units. A clause is a run of one attribute; the clause being converted is drawn with the thick line.

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Composition {
    pub start: usize,
    pub text: Vec<u16>,
    pub attrs: Vec<u8>,
    pub cursor: usize,
}

impl Composition {
    // Returns the composition's runs of one attribute, marking the clause being converted.
    pub(crate) fn clauses(&self) -> Vec<(Range<usize>, bool)> {
        let mut found: Vec<(Range<usize>, bool)> = Vec::new();
        let mut from = 0;
        for at in 1..=self.text.len() {
            let kind = self.attrs.get(from).copied();
            if at < self.text.len() && self.attrs.get(at).copied() == kind {
                continue;
            }
            let target = kind.is_some_and(|kind| {
                u32::from(kind) == ATTR_TARGET_CONVERTED || u32::from(kind) == ATTR_TARGET_NOTCONVERTED
            });
            found.push((from..at, target));
            from = at;
        }
        found
    }

    // Returns the range to keep in view: the clause being converted, or the input method's cursor.
    pub(crate) fn kept(&self) -> Range<usize> {
        let target = self.clauses().into_iter().find(|(_, target)| *target).map(|(range, _)| range);
        target.unwrap_or(self.cursor..self.cursor)
    }
}

// ------------ Telling The Input Method ------------
// The caret rectangle, in the window's client px, places both the composition and the candidate list.
// Input methods are turned off for a window while a masked field has the keyboard.

// Returns the window's input context, or none when it has none.
fn context(hwnd: isize) -> Option<(HWND, HIMC)> {
    let window = HWND(hwnd as _);
    let context = unsafe { ImmGetContext(window) };
    (!context.is_invalid()).then_some((window, context))
}

// Tells the input method where the caret is, placing candidates below it without covering it.
pub(crate) fn place(hwnd: isize, caret: RECT) {
    let Some((window, context)) = context(hwnd) else {
        return;
    };
    let (top, below) = (POINT { x: caret.left, y: caret.top }, POINT { x: caret.left, y: caret.bottom });
    let at = COMPOSITIONFORM { dwStyle: CFS_POINT, ptCurrentPos: top, rcArea: RECT::default() };
    let candidates = CANDIDATEFORM { dwStyle: CFS_CANDIDATEPOS, ptCurrentPos: below, ..CANDIDATEFORM::default() };
    let clear = CANDIDATEFORM { dwIndex: 0, dwStyle: CFS_EXCLUDE, ptCurrentPos: below, rcArea: caret };
    unsafe {
        let _ = ImmSetCompositionWindow(context, &at);
        let _ = ImmSetCandidateWindow(context, &candidates);
        let _ = ImmSetCandidateWindow(context, &clear);
        let _ = ImmReleaseContext(window, context);
    }
}

// Asks the input method to finish its composition, telling whether it accepted the request.
pub(crate) fn complete(hwnd: isize) -> bool {
    let Some((window, context)) = context(hwnd) else {
        return false;
    };
    let asked = unsafe { ImmNotifyIME(context, NI_COMPOSITIONSTR, CPS_COMPLETE, 0) }.as_bool();
    let _ = unsafe { ImmReleaseContext(window, context) };
    asked
}

// Turns the input method on or off for a window.
pub(crate) fn allow(hwnd: isize, on: bool) {
    let flags = if on { IACE_DEFAULT } else { 0 };
    let _ = unsafe { ImmAssociateContextEx(HWND(hwnd as _), HIMC::default(), flags) };
}

// ------------ Composition Rules ------------
// After a field asks the input method to finish, the result or end message commits the composition.
// If neither comes, the field commits what it shows and ignores a late result, so nothing goes in twice.

impl Editor {
    // Starts a composition at the caret, cutting the selection first, and tells whether text changed.
    pub(crate) fn comp_begin(&mut self) -> bool {
        let cut = self.comp.is_none() && self.cut_selection();
        if self.comp.is_none() {
            self.comp = Some(Composition { start: self.caret, ..Composition::default() });
        }
        (self.completing, self.settled) = (false, false);
        self.touch();
        cut
    }

    // Replaces the composed text, attributes and cursor, starting a composition if none was open.
    pub(crate) fn comp_update(&mut self, text: Vec<u16>, attrs: Vec<u8>, cursor: usize) -> bool {
        let cut = self.comp.is_none() && self.comp_begin();
        if let Some(comp) = &mut self.comp {
            (comp.cursor, comp.text, comp.attrs) = (cursor.min(text.len()), text, attrs);
        }
        self.touch();
        cut
    }

    // Inserts a composition's result once at its start, ignoring a late one the field already committed.
    pub(crate) fn comp_result(&mut self, units: &[u16], rules: Rules) -> bool {
        if self.comp.is_none() && std::mem::take(&mut self.settled) {
            return false;
        }
        let at = self.comp.as_ref().map_or(self.caret, |comp| comp.start).min(self.text.len());
        (self.caret, self.anchor) = (at, at);
        let changed = self.insert(units, rules);
        let caret = self.caret;
        if let Some(comp) = &mut self.comp {
            (comp.start, comp.cursor) = (caret, 0);
            comp.text.clear();
            comp.attrs.clear();
        }
        changed
    }

    // Marks that the field asked the input method to finish, telling whether a composition is open.
    pub(crate) fn complete(&mut self) -> bool {
        self.completing = self.comp.is_some();
        self.completing
    }

    // Ends the composition, committing its shown text only when a finish was asked for.
    pub(crate) fn comp_end(&mut self, rules: Rules) -> bool {
        let Some(comp) = self.comp.take() else {
            self.completing = false;
            return false;
        };
        let held = std::mem::take(&mut self.completing) && !comp.text.is_empty();
        let at = comp.start.min(self.text.len());
        (self.caret, self.anchor) = (at, at);
        let changed = held && self.insert(&comp.text, rules);
        self.settled = held;
        self.touch();
        changed
    }

    // Commits what the field shows when a finish was asked for and the input method sent nothing.
    pub(crate) fn settle(&mut self, rules: Rules) -> bool {
        if !self.completing {
            return false;
        }
        self.comp_end(rules)
    }
}

// ------------ Input Methods In A Field ------------
// The finish is asked for when a field loses the keyboard or is pressed while composing.
// The caret, composition and candidate places are told to the input method after every step.

// Applies an input-method message to a field, replays a held press, and tells the caret place after.
pub(crate) fn apply(ui: &mut Ui, window: WindowId, scene: &mut Scene, node: NodeId, message: &Message) -> bool {
    let Some(look) = field::look_of(scene, node) else {
        return false;
    };
    let rules = look.rules();
    for step in steps(message) {
        let ended = step == Step::End;
        let pending = field::editing(scene, node, |editor| editor.pending.take_if(|_| ended)).flatten();
        field::edit(scene, node, |editor| match step {
            Step::Start => editor.comp_begin(),
            Step::Update { text, attrs, cursor } => editor.comp_update(text, attrs, cursor),
            Step::Result(units) => editor.comp_result(&units, rules),
            Step::End => editor.comp_end(rules),
            Step::Place => false,
        });
        if let Some(pending) = pending {
            input::pressed(scene, node, pending);
        }
    }
    if let Some(hwnd) = window::hwnd(ui, window) {
        if let Some(caret) = caret_rect(scene, node, &look) {
            place(hwnd, caret);
        }
    }
    true
}

// Quiets the field when the window loses activation, asking the input method to finish a composition.
pub(crate) fn active(ui: &mut Ui, window: WindowId, scene: &mut Scene, focused: Option<NodeId>, on: bool) {
    field::quiet(scene.serial, !on);
    if let Some(node) = focused.filter(|node| !on && field::look_of(scene, *node).is_some()) {
        if field::editing(scene, node, Editor::complete).unwrap_or(false) {
            finish(ui, window, node);
        }
    }
}

// Finishes the composition of the field losing focus and turns input methods off for a masked field.
pub(crate) fn refocus(ui: &mut Ui, window: WindowId, scene: &mut Scene, from: Option<NodeId>, to: Option<NodeId>) {
    if let Some(node) = from.filter(|node| field::look_of(scene, *node).is_some()) {
        if field::editing(scene, node, Editor::complete).unwrap_or(false) {
            finish(ui, window, node);
        }
    }
    let masked = |node: Option<NodeId>| node.and_then(|node| field::look_of(scene, node)).is_some_and(|look| look.mask);
    if masked(from) || masked(to) {
        if let Some(hwnd) = window::hwnd(ui, window) {
            allow(hwnd, !masked(to));
        }
    }
}

// Asks the input method to finish, then commits the field's own text if nothing came back.
pub(crate) fn finish(ui: &mut Ui, window: WindowId, node: NodeId) {
    if let Some(hwnd) = window::hwnd(ui, window) {
        complete(hwnd);
    }
    ui.after(Duration::ZERO, move |ui| {
        input::later(ui, window, move |_, scene| {
            let Some(look) = field::look_of(scene, node) else {
                return false;
            };
            let pending = field::editing(scene, node, |editor| editor.pending.take()).flatten();
            field::edit(scene, node, |editor| editor.settle(look.rules()));
            if let Some(pending) = pending {
                input::pressed(scene, node, pending);
            }
            true
        });
    });
}

// Returns the field's caret as a rectangle in the window's physical client px.
fn caret_rect(scene: &Scene, node: NodeId, look: &FieldLook) -> Option<RECT> {
    let (scale, size) = (scene.scale, field::extent(scene, node));
    let caret = field::editing(scene, node, |editor| {
        let geo = field::geometry(editor, look, size, scale)?;
        let at = text::caret_at(&geo.layout, geo.map.get(editor.shown_caret()).copied().unwrap_or(0)).x;
        Some(Rect { x: geo.x + at, y: geo.top, w: field::caret_width(scale), h: geo.line })
    })??;
    let placed = field::into_window(scene, node, caret, scale);
    let px = |value: f32| (value * scale).round() as i32;
    let (right, bottom) = (px(placed.x + placed.w), px(placed.y + placed.h));
    Some(RECT { left: px(placed.x), top: px(placed.y), right, bottom })
}

// Returns the underlines for each clause of a composition, thick for the one being converted.
pub(crate) fn lines(comp: &Composition, geo: &Geo, scale: f32) -> Vec<Rect> {
    let map = |at: usize| geo.map.get(at).copied().unwrap_or(geo.map.len().saturating_sub(1));
    let thin = scale.floor().max(1.0);
    let (inset, y) = (scale.round(), (geo.top + geo.baseline + (2.0 * scale).round()).round());
    let mut found = Vec::new();
    for (range, target) in comp.clauses() {
        let thick = if target { thin * 2.0 } else { thin };
        for band in text::range_boxes(&geo.layout, map(comp.start + range.start)..map(comp.start + range.end)) {
            let left = (geo.x + band.x).round() + inset;
            let w = ((geo.x + band.x + band.w).round() - inset - left).max(0.0);
            found.push(Rect { x: left, y, w, h: thick });
        }
    }
    found
}

// Returns the boxes of the composed characters, or of the caret when nothing is composed.
pub(crate) fn spots(editor: &mut Editor, look: &FieldLook, size: (f32, f32), scale: f32) -> Vec<Rect> {
    let Some(geo) = field::geometry(editor, look, size, scale) else {
        return Vec::new();
    };
    let place = |at: usize, wide: bool| {
        let drawn = geo.map.get(at).copied().unwrap_or(0);
        let found = text::char_box(&geo.layout, drawn);
        let x = geo.x + text::caret_at(&geo.layout, drawn).x;
        Rect { x, y: geo.top, w: if wide { found.w } else { field::caret_width(scale) }, h: geo.line }
    };
    match &editor.comp {
        Some(comp) if !comp.text.is_empty() => (0..comp.text.len()).map(|at| place(comp.start + at, true)).collect(),
        _ => vec![place(editor.shown_caret(), false)],
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Input Methods Tests ------------
    // The steps read from copied messages, and the clauses and kept range of a composition.

    fn composed(lparam: isize, composition: &str, result: &str, attrs: &[u8], cursor: i32) -> Message {
        let payload = Payload::Ime {
            composition: composition.to_string(),
            result: result.to_string(),
            attrs: attrs.to_vec(),
            cursor,
        };
        Message { hwnd: 1, id: WM_IME_COMPOSITION, wparam: 0, lparam, payload: Some(payload) }
    }

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn a_composition_message_is_read_as_its_result_then_its_composition() {
        let both = (GCS_RESULTSTR.0 | GCS_COMPSTR.0) as isize;
        let read = steps(&composed(both, "ご", "日本", &[0], 9));
        let update = Step::Update { text: units("ご"), attrs: vec![0], cursor: 1 };
        assert_eq!(read, [Step::Result(units("日本")), update]);
        let only = steps(&composed(GCS_COMPSTR.0 as isize, "にほん", "stale", &[0, 0, 0], 2));
        assert_eq!(only, [Step::Update { text: units("にほん"), attrs: vec![0; 3], cursor: 2 }]);
        let emptied = steps(&composed(0, "にほん", "", &[0, 0, 0], 3));
        assert_eq!(emptied, [Step::Update { text: Vec::new(), attrs: Vec::new(), cursor: 0 }]);
        let bare = Message { payload: None, ..composed(both, "", "", &[], 0) };
        assert!(steps(&bare).is_empty());
        let start = Message { id: WM_IME_STARTCOMPOSITION, payload: None, ..bare.clone() };
        let end = Message { id: WM_IME_ENDCOMPOSITION, ..start.clone() };
        assert_eq!((steps(&start), steps(&end)), (vec![Step::Start], vec![Step::End]));
        let open = Message { id: WM_IME_NOTIFY, wparam: IMN_OPENCANDIDATE as usize, ..start.clone() };
        let other = Message { id: WM_IME_NOTIFY, wparam: 1, ..start.clone() };
        assert_eq!(steps(&open), [Step::Place]);
        assert!(steps(&other).is_empty() && !takes(&other) && takes(&open) && takes(&start));
    }

    #[test]
    fn clauses_are_runs_of_one_attribute_and_the_converted_one_is_kept_in_view() {
        let typed = Composition { start: 4, text: units("abc"), attrs: vec![0; 3], cursor: 3 };
        assert_eq!(typed.clauses(), [(0..3, false)]);
        assert_eq!(typed.kept(), 3..3);
        let three = Composition { start: 0, text: units("今日は良い"), attrs: vec![2, 2, 1, 2, 2], cursor: 2 };
        assert_eq!(three.clauses(), [(0..2, false), (2..3, true), (3..5, false)]);
        assert_eq!(three.kept(), 2..3);
        let unmarked = Composition { start: 0, text: units("ab"), attrs: Vec::new(), cursor: 0 };
        assert_eq!(unmarked.clauses(), [(0..2, false)]);
        assert!(Composition::default().clauses().is_empty());
    }
}
