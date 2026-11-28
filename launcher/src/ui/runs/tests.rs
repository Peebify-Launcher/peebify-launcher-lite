// ------------ Runs Tests ------------
// Shaping on its own, then laid texts with no device: fonts, sizes, styles, languages, chips, timers and links.
// A counting renderer stands in for Direct2D, here and in the text service's tests.

use std::cell::Cell;

use windows::Win32::Graphics::DirectWrite::{
    IDWritePixelSnapping, IDWritePixelSnapping_Vtbl, IDWriteTextRenderer_Vtbl, DWRITE_FONT_STYLE, DWRITE_GLYPH_RUN,
    DWRITE_GLYPH_RUN_DESCRIPTION, DWRITE_MATRIX, DWRITE_MEASURING_MODE, DWRITE_STRIKETHROUGH, DWRITE_UNDERLINE,
};

use super::*;
use crate::text::{hit_run, layout, Font, LineHeight};

#[repr(C)]
pub(crate) struct Counter {
    table: *const IDWriteTextRenderer_Vtbl,
    pub glyphs: Cell<u32>,
    pub inline: Cell<u32>,
}

static COUNTER: IDWriteTextRenderer_Vtbl = IDWriteTextRenderer_Vtbl {
    base__: IDWritePixelSnapping_Vtbl {
        base__: IUnknown_Vtbl { QueryInterface: query, AddRef: kept, Release: kept },
        IsPixelSnappingDisabled: snapping,
        GetCurrentTransform: transform,
        GetPixelsPerDip: per_dip,
    },
    DrawGlyphRun: glyph_run,
    DrawUnderline: underline,
    DrawStrikethrough: strikethrough,
    DrawInlineObject: inline_object,
};

impl Counter {
    pub(crate) fn new() -> Counter {
        Counter { table: &COUNTER, glyphs: Cell::new(0), inline: Cell::new(0) }
    }

    fn with(&self, draw: impl FnOnce(&IDWriteTextRenderer)) {
        let raw = self as *const Counter as *mut c_void;
        draw(unsafe { IDWriteTextRenderer::from_raw_borrowed(&raw) }.unwrap());
    }

    pub(crate) fn draw(&self, layout: &IDWriteTextLayout) {
        self.with(|renderer| unsafe { layout.Draw(None, renderer, 0.0, 0.0) }.unwrap());
    }

    fn draw_object(&self, object: &IDWriteInlineObject) {
        self.with(|renderer| unsafe { object.Draw(None, renderer, 0.0, 0.0, false, false, None) }.unwrap());
    }
}

fn counter<'a>(this: *mut c_void) -> &'a Counter {
    unsafe { &*(this as *const Counter) }
}

unsafe extern "system" fn query(this: *mut c_void, asked: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let asked = unsafe { *asked };
    let known = [IUnknown::IID, IDWritePixelSnapping::IID, IDWriteTextRenderer::IID].contains(&asked);
    unsafe { *out = if known { this } else { std::ptr::null_mut() } };
    if known {
        S_OK
    } else {
        E_NOINTERFACE
    }
}

unsafe extern "system" fn kept(_this: *mut c_void) -> u32 {
    1
}

unsafe extern "system" fn snapping(_this: *mut c_void, _context: *const c_void, out: *mut BOOL) -> HRESULT {
    unsafe { *out = BOOL(0) };
    S_OK
}

unsafe extern "system" fn transform(
    _this: *mut c_void,
    _context: *const c_void,
    out: *mut DWRITE_MATRIX,
) -> HRESULT {
    unsafe { *out = DWRITE_MATRIX { m11: 1.0, m12: 0.0, m21: 0.0, m22: 1.0, dx: 0.0, dy: 0.0 } };
    S_OK
}

unsafe extern "system" fn per_dip(_this: *mut c_void, _context: *const c_void, out: *mut f32) -> HRESULT {
    unsafe { *out = 1.0 };
    S_OK
}

unsafe extern "system" fn glyph_run(
    this: *mut c_void,
    _context: *const c_void,
    _x: f32,
    _y: f32,
    _mode: DWRITE_MEASURING_MODE,
    _run: *const DWRITE_GLYPH_RUN,
    _description: *const DWRITE_GLYPH_RUN_DESCRIPTION,
    _effect: *mut c_void,
) -> HRESULT {
    let counted = counter(this);
    counted.glyphs.set(counted.glyphs.get() + 1);
    S_OK
}

unsafe extern "system" fn underline(
    _this: *mut c_void,
    _context: *const c_void,
    _x: f32,
    _y: f32,
    _line: *const DWRITE_UNDERLINE,
    _effect: *mut c_void,
) -> HRESULT {
    S_OK
}

unsafe extern "system" fn strikethrough(
    _this: *mut c_void,
    _context: *const c_void,
    _x: f32,
    _y: f32,
    _line: *const DWRITE_STRIKETHROUGH,
    _effect: *mut c_void,
) -> HRESULT {
    S_OK
}

unsafe extern "system" fn inline_object(
    this: *mut c_void,
    _context: *const c_void,
    _x: f32,
    _y: f32,
    _object: *mut c_void,
    _sideways: BOOL,
    _backwards: BOOL,
    _effect: *mut c_void,
) -> HRESULT {
    let counted = counter(this);
    counted.inline.set(counted.inline.get() + 1);
    S_OK
}

fn look(text: &str, runs: Vec<Run>, upper: bool) -> TextLook {
    TextLook {
        text: text.to_string(),
        font: Font { stack: &["Segoe UI"], size: 13.0, weight: 400 },
        color: Color { r: 255, g: 255, b: 255, a: 1.0 },
        wrap: None,
        centered: false,
        line_height: LineHeight::Times(1.5),
        tracking_em: 0.0,
        trim: Trim::None,
        runs,
        tabular: false,
        upper,
        language: Cow::Borrowed("en-us"),
        break_anywhere: false,
    }
}

fn drawn(shaped: &Shaped, range: &Range<u32>) -> String {
    String::from_utf16_lossy(&shaped.units[range.start as usize..range.end as usize])
}

#[test]
fn runs_keep_their_ranges_after_upper_casing_changes_the_length() {
    let text = "stra\u{df}e fu\u{df}ball \u{fb01}x";
    let ball = text.find("fu\u{df}ball").unwrap();
    let fix = text.find('\u{fb01}').unwrap();
    let runs = vec![
        Run { range: ball..ball + "fu\u{df}ball".len(), weight: Some(600), ..Run::default() },
        Run { range: fix..text.len(), link: Some(3), ..Run::default() },
    ];
    let shaped = shape(&look(text, runs.clone(), true));
    assert_eq!(String::from_utf16_lossy(&shaped.units), "STRASSE FUSSBALL FIX");
    assert_eq!(shaped.spans.len(), 2);
    assert_eq!(drawn(&shaped, &shaped.spans[0].0), "FUSSBALL");
    assert_eq!(drawn(&shaped, &shaped.spans[1].0), "FIX");
    assert_eq!(shaped.spans[1].1, 1);
    let plain = shape(&look(text, runs, false));
    assert_eq!(drawn(&plain, &plain.spans[0].0), "fu\u{df}ball");
    assert_eq!(plain.units.len(), text.chars().count());
}

#[test]
fn hidden_runs_take_no_units_and_runs_after_them_move_back() {
    let text = "Restore from Backup 3";
    let hidden = "Restore".len().."Restore from Backup 3".len();
    let runs = vec![
        Run { range: hidden.clone(), hidden: true, ..Run::default() },
        Run { range: 0.."Restore".len(), color: Some(Color { r: 252, g: 211, b: 77, a: 1.0 }), ..Run::default() },
        Run { range: 9..9, ..Run::default() },
        Run { range: 20..21, mono: true, ..Run::default() },
    ];
    let shaped = shape(&look(text, runs, false));
    assert_eq!(String::from_utf16_lossy(&shaped.units), "Restore");
    assert_eq!(shaped.spans.iter().map(|(range, index)| (range.clone(), *index)).collect::<Vec<_>>(), [(0..7, 1)]);
    let emoji = shape(&look("a\u{1F600}b", vec![Run { range: 1..5, ..Run::default() }], false));
    assert_eq!(emoji.spans[0].0, 1..3);
    let past = shape(&look("ab", vec![Run { range: 1..40, ..Run::default() }], false));
    assert_eq!(past.spans[0].0, 1..2);
}

#[test]
fn the_weight_axis_is_asked_only_for_a_medium_weight_outside_mono_and_code() {
    let mut text = look("Play", Vec::new(), false);
    assert!(!medium(&text));
    text.runs.push(Run { range: 0..2, weight: Some(500), mono: true, ..Run::default() });
    assert!(!medium(&text));
    text.runs.push(Run { range: 2..4, weight: Some(500), ..Run::default() });
    assert!(medium(&text));
    text.runs.clear();
    text.font.weight = 500;
    assert!(medium(&text));
    assert_eq!((optical("Segoe UI Variable Display"), optical("Segoe UI Variable Text")), (36.0, 10.5));
    let [weight, size] = axes(500, 10.5);
    assert_eq!((weight.axisTag, weight.value, size.value), (DWRITE_FONT_AXIS_TAG_WEIGHT, 500.0, 10.5));
}

fn family_at(laid: &IDWriteTextLayout, position: u32) -> String {
    let mut length = 0u32;
    unsafe { laid.GetFontFamilyNameLength(position, &mut length, None) }.unwrap();
    let mut name = vec![0u16; length as usize + 1];
    unsafe { laid.GetFontFamilyName(position, &mut name, None) }.unwrap();
    String::from_utf16_lossy(&name[..length as usize])
}

#[test]
fn runs_put_their_font_size_style_and_language_on_their_own_ranges() {
    let runs = vec![
        Run { range: 4..8, code: true, ..Run::default() },
        Run { range: 9..13, mono: true, ..Run::default() },
        Run { range: 14..16, italic: true, strike: true, ..Run::default() },
        Run { range: 17..21, language: Some(Cow::Borrowed("ja-jp")), ..Run::default() },
    ];
    let mut text = look("Run code mono it 2024", runs, false);
    text.tabular = true;
    let laid = layout(&text, 1.0, 600.0).unwrap();
    assert_eq!(family_at(&laid, 5), "Consolas");
    assert!(["Cascadia Mono", "Consolas"].contains(&family_at(&laid, 10).as_str()));
    assert_eq!(family_at(&laid, 1), "Segoe UI");
    let (mut size, mut style) = (0.0f32, DWRITE_FONT_STYLE::default());
    unsafe { laid.GetFontSize(5, &mut size, None) }.unwrap();
    assert!((size - 13.0 * CODE_SIZE).abs() < 0.001);
    unsafe { laid.GetFontStyle(15, &mut style, None) }.unwrap();
    assert_eq!(style, DWRITE_FONT_STYLE_ITALIC);
    let mut struck = BOOL(0);
    unsafe { laid.GetStrikethrough(14, &mut struck, None) }.unwrap();
    assert!(struck.as_bool());
    let mut locale = [0u16; 16];
    unsafe { laid.GetLocaleName(18, &mut locale, None) }.unwrap();
    assert!(String::from_utf16_lossy(&locale).starts_with("ja-jp\0"));
    let mut typography = None;
    unsafe { laid.GetTypography(0, &mut typography, None) }.unwrap();
    assert_eq!(typography.map(|found| unsafe { found.GetFontFeatureCount() }), Some(10));
    let code_box = hits(&laid, 4, 4).unwrap();
    assert!(code_box[0].width > 2.0 * CODE_PAD.0 + 20.0, "{:?}", code_box[0]);
}

#[test]
fn a_key_cap_chip_and_the_timer_keep_their_own_size_and_draw_their_own_characters() {
    let timer = "Stop recording \u{b7} 0:12";
    let at = timer.find("0:12").unwrap();
    let cases = [("Press R to reload", 6..7, (26.0, 20.0), true), (timer, at..at + 4, (34.0, 18.0), false)];
    for (words, range, chip, key) in cases {
        let run = Run { range: range.clone(), chip: Some(chip), code: key, mono: key, ..Run::default() };
        let text = look(words, vec![run], false);
        let start = words[..range.start].encode_utf16().count() as u32;
        let laid = layout(&text, 1.5, 600.0).unwrap();
        let found = hits(&laid, start, range.len() as u32).unwrap();
        assert_eq!(found.len(), 1, "{words}");
        assert!((found[0].width - chip.0 * 1.5).abs() < 0.01, "{words}: {:?}", found[0]);
        assert!(!found[0].isText.as_bool());
        let mut object = None;
        unsafe { laid.GetInlineObject(start, &mut object, None) }.unwrap();
        let object = object.unwrap();
        let metrics = unsafe { object.GetMetrics() }.unwrap();
        assert_eq!((metrics.width, metrics.height), (chip.0 * 1.5, chip.1 * 1.5));
        assert!(metrics.baseline > metrics.height / 2.0 && metrics.baseline < metrics.height);
        let counted = Counter::new();
        counted.draw_object(&object);
        assert!(counted.glyphs.get() >= 1, "{words}");
        let whole = Counter::new();
        whole.draw(&laid);
        assert_eq!(whole.inline.get(), 1, "{words}");
        let plain = look(words, Vec::new(), false);
        let natural = hits(&layout(&plain, 1.5, 600.0).unwrap(), start, range.len() as u32).unwrap()[0].width;
        let measured = crate::text::Text::default().measure(&text, 1.5);
        let bare = crate::text::Text::default().measure(&plain, 1.5);
        assert_eq!(measured.lines, 1);
        let expected = bare.width - natural / 1.5 + chip.0;
        assert!((measured.width - expected).abs() < 0.5, "{measured:?} {bare:?} {natural}");
    }
}

#[test]
fn a_link_run_answers_a_point_over_it_and_nothing_else_does() {
    let link = Run { range: 9..14, link: Some(7), underline: true, ..Run::default() };
    let text = look("Read the notes now", vec![link], false);
    let laid = layout(&text, 1.25, 600.0).unwrap();
    let x_of = |index: u32| {
        let (mut x, mut y, mut metrics) = (0.0f32, 0.0f32, DWRITE_HIT_TEST_METRICS::default());
        unsafe { laid.HitTestTextPosition(index, false, &mut x, &mut y, &mut metrics) }.unwrap();
        x / 1.25
    };
    assert_eq!(hit_run(&text, 1.25, x_of(11) + 1.0, 9.0), Some(7));
    assert_eq!(hit_run(&text, 1.25, x_of(9) + 1.0, 9.0), Some(7));
    assert_eq!(hit_run(&text, 1.25, x_of(1), 9.0), None);
    assert_eq!(hit_run(&text, 1.25, x_of(16), 9.0), None);
    assert_eq!(hit_run(&text, 1.25, x_of(11), 60.0), None);
    assert_eq!(hit_run(&look("Read the notes now", Vec::new(), false), 1.25, x_of(11), 9.0), None);
}
