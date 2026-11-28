// ------------ Field Tests ------------
// The editor's rules with no window: caret moves, selection, deleting, masking, limits, one committed composition.
// Also a field's value through the scene, and what a field shows, with DirectWrite on the CPU.

use std::borrow::Cow;

use super::*;
use crate::event::Mods;
use crate::flush::tests::scene;
use crate::runs::Trim;
use crate::text::{Font, LineHeight};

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
