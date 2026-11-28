// ------------ Text Tests ------------
// DirectWrite on the CPU, no device: the format cache, wrapping and spilling as the web HUD's pre-wrap text does,
// a free text's surface as wide as its words, kept spaces and newlines, the toast's line box against the numbers of hud.css, and a field's geometry.

use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextLayout4, DWRITE_FONT_AXIS_TAG_OPTICAL_SIZE, DWRITE_FONT_AXIS_TAG_WEIGHT, DWRITE_FONT_AXIS_VALUE,
};

use super::*;

const SANS: &[&str] = &["Segoe UI Variable Text", "Segoe UI", "system-ui", "sans-serif"];
const TOAST_LINE: f32 = 13.0 * 1.35;
const TOAST_FRAME: f32 = 2.0 * 9.0 + 2.0 * 1.0;
const SCALES: [f32; 4] = [1.0, 1.25, 1.5, 2.0];

fn look(text: &str, wrap: Option<f32>, centered: bool) -> TextLook {
    TextLook {
        text: text.to_string(),
        font: Font { stack: SANS, size: 13.0, weight: 400 },
        color: Color { r: 255, g: 255, b: 255, a: 0.9 },
        wrap,
        centered,
        line_height: LineHeight::Times(1.35),
        tracking_em: 0.0,
        trim: Trim::None,
        runs: Vec::new(),
        tabular: false,
        upper: false,
        language: Cow::Borrowed("en-us"),
        break_anywhere: false,
    }
}

fn path() -> String {
    let mut name = "WutheringWaves20261112".repeat(6);
    name.truncate(116);
    let name = format!("{name}.mp4");
    assert_eq!(name.len(), 120);
    name
}

fn writer(text: &mut Text) -> &mut Writer {
    text.writer().expect("DirectWrite started")
}

#[test]
fn one_css_size_at_two_scales_is_two_formats() {
    let mut text = Text::default();
    let toast = look("Screenshot saved", None, true);
    let at_one = text.measure(&toast, 1.0);
    let at_half = text.measure(&toast, 1.5);
    text.measure(&toast, 1.0);
    assert_eq!(writer(&mut text).formats.len(), 2);
    assert!(at_one.width > 0.0 && (at_one.width - at_half.width).abs() < 2.0, "{at_one:?} {at_half:?}");
    let mut half_size = toast.clone();
    half_size.font.size = 6.5;
    text.measure(&half_size, 2.0);
    assert_eq!(writer(&mut text).formats.len(), 2);
    let mut japanese = toast.clone();
    japanese.language = Cow::Owned("ja-jp".to_string());
    text.measure(&japanese, 1.0);
    assert_eq!(writer(&mut text).formats.len(), 3);
    japanese.language = Cow::Borrowed("ja-jp");
    text.measure(&japanese, 1.0);
    assert_eq!(writer(&mut text).formats.len(), 3);
    assert_eq!(hit_run(&toast, 1.0, 4.0, 4.0), None);
}

#[test]
fn a_long_unbroken_word_is_kept_whole_and_its_overhang_is_measured() {
    let mut text = Text::default();
    for scale in SCALES {
        let measured = text.measure(&look(&path(), Some(300.0), true), scale);
        assert_eq!(measured.lines, 1, "at {scale}");
        assert!(measured.min_width > 300.0, "at {scale}: {measured:?}");
        assert!((measured.width - measured.min_width).abs() < 1.0, "at {scale}: {measured:?}");
        let spill = measured.width - 300.0;
        assert!(measured.overhang >= spill - 0.5 && measured.overhang <= spill + 2.0, "at {scale}: {measured:?}");
    }
}

#[test]
fn a_line_wider_than_its_box_starts_at_the_left_edge_and_spills_to_the_right() {
    let mut text = Text::default();
    let message = format!("Saved {}", path());
    let plan = writer(&mut text).plan(&look(&message, Some(300.0), true), 1.5).expect("planned");
    let lines = lines(&plan.layout).expect("lines");
    assert_eq!(lines.len(), 2);
    assert_eq!(plan.bands.len(), 2);
    assert!(lines[0].width < plan.ink_w && lines[1].width > plan.ink_w);
    assert!((plan.bands[0].x - (plan.ink_w - lines[0].width) / 2.0).abs() < 0.01);
    assert_eq!(plan.bands[1].x, 0.0);
    let spill = lines[1].width - plan.ink_w;
    assert!(plan.pad.right as f32 >= spill, "pad {} for a spill of {spill}", plan.pad.right);
    assert!(plan.pad.left <= 3);
    let fits = writer(&mut text).plan(&look("Screenshot saved", Some(300.0), true), 1.5).expect("planned");
    assert_eq!(fits.bands.len(), 1);
    assert_eq!(fits.bands[0].x, 0.0);
}

#[test]
fn a_text_left_free_to_wrap_in_a_huge_room_is_drawn_only_as_wide_as_its_words() {
    let mut text = Text::default();
    for scale in SCALES {
        let open = text.measure(&look("Language", None, false), scale);
        let plan = writer(&mut text).plan(&look("Language", Some(100_000.0), false), scale).expect("planned");
        let width = plan.ink_w.ceil() as i32 + plan.pad.left + plan.pad.right;
        let room = writer(&mut text).lay(&look("Language", Some(100_000.0), false), scale).expect("laid").box_w;
        assert!(room > 100_000.0, "at {scale}");
        assert!((width as f32) < open.width * scale + 8.0, "at {scale}: {width} for {open:?}");
        assert!((width as f32) >= open.width * scale, "at {scale}: {width} for {open:?}");
        let centered = writer(&mut text).plan(&look("Language", Some(300.0), true), scale).expect("planned");
        assert!((centered.ink_w - (300.0 * scale + ROOM_SLACK)).abs() < 0.01, "at {scale}");
    }
}

#[test]
fn newlines_and_runs_of_spaces_are_kept() {
    let mut text = Text::default();
    let single = text.measure(&look("a b", None, false), 1.0);
    let triple = text.measure(&look("a   b", None, false), 1.0);
    assert!(triple.width > single.width + 4.0, "{single:?} {triple:?}");
    let bare = text.measure(&look("a", None, false), 1.0);
    let leading = text.measure(&look("   a", None, false), 1.0);
    assert!(leading.width > bare.width + 4.0, "{bare:?} {leading:?}");
    let two = text.measure(&look("Recording started\nMicrophone not found", Some(400.0), true), 1.0);
    assert_eq!(two.lines, 2);
    let blank = text.measure(&look("first\n\nthird", Some(400.0), true), 1.0);
    assert_eq!(blank.lines, 3);
    assert!((blank.height - 3.0 * TOAST_LINE).abs() < 0.01, "{blank:?}");
}

#[test]
fn a_text_box_matches_the_web_page_within_one_pixel() {
    let mut text = Text::default();
    for scale in SCALES {
        let open = text.measure(&look("Screenshot saved", None, true), scale);
        let fitted = text.measure(&look("Screenshot saved", Some(open.width), true), scale);
        assert_eq!(fitted.lines, 1, "at {scale}");
        let one = (fitted.height + TOAST_FRAME) * scale;
        assert!((one - (TOAST_LINE + TOAST_FRAME) * scale).abs() <= 1.0, "at {scale}: {one}");
        let two = text.measure(&look("Recording started\nMicrophone not found", Some(400.0), true), scale);
        let two = (two.height + TOAST_FRAME) * scale;
        assert!((two - (2.0 * TOAST_LINE + TOAST_FRAME) * scale).abs() <= 1.0, "at {scale}: {two}");
    }
}

#[test]
fn a_fields_geometry_finds_its_caret_points_characters_and_ranges() {
    let laid = layout(&look("Search games", None, false), 1.5, 300.0).expect("laid");
    let (start, end) = (caret_at(&laid, 0), caret_at(&laid, 12));
    assert_eq!((start.x, start.w), (0.0, 1.0));
    assert!(end.x > 100.0 && start.h > 20.0 && start.h <= TOAST_LINE * 1.5, "{start:?} {end:?}");
    let sixth = char_box(&laid, 6);
    assert!(sixth.w > 0.0 && sixth.x > start.x && sixth.x + sixth.w <= end.x + 0.5, "{sixth:?}");
    assert_eq!(point_at(&laid, -5.0, 5.0), 0);
    assert_eq!(point_at(&laid, end.x + 50.0, 5.0), 12);
    assert_eq!(point_at(&laid, sixth.x + sixth.w * 0.25, 5.0), 6);
    assert_eq!(point_at(&laid, sixth.x + sixth.w * 0.75, 5.0), 7);
    let selected = range_boxes(&laid, 2..8);
    assert_eq!(selected.len(), 1);
    assert!((selected[0].x - caret_at(&laid, 2).x).abs() < 0.01 && selected[0].w > sixth.w);
    assert!(range_boxes(&laid, 4..4).is_empty() || range_boxes(&laid, 4..4)[0].w == 0.0);
    let two = layout(&look("first line\nsecond", Some(300.0), false), 1.0, 300.0).expect("laid");
    assert_eq!(range_boxes(&two, 0..17).len(), 2);
    assert!(caret_at(&two, 12).y > caret_at(&two, 2).y);
    let pair = layout(&look("a\u{1F600}b", None, false), 1.0, 100.0).expect("laid");
    assert!(caret_at(&pair, 3).x > caret_at(&pair, 1).x);
}

fn long() -> String {
    "Update caches are verified for every installed game ".repeat(3)
}

fn trimmed(wrap: f32, trim: Trim) -> TextLook {
    TextLook { trim, ..look(&long(), Some(wrap), false) }
}

#[test]
fn a_trimmed_text_keeps_one_line_and_a_clamped_text_its_lines_and_both_draw_the_ellipsis() {
    let mut text = Text::default();
    let natural = text.measure(&look(&long(), None, false), 1.5);
    let cut = text.measure(&trimmed(120.0, Trim::Ellipsis), 1.5);
    assert_eq!(cut.lines, 1);
    assert!(cut.width <= 120.5 && cut.width > 90.0 && natural.width > 300.0, "{cut:?} {natural:?}");
    assert_eq!(cut.min_width, 0.0);
    assert!((cut.height - TOAST_LINE).abs() < 0.01, "{cut:?}");
    let open = text.measure(&look(&long(), Some(160.0), false), 1.5);
    let two = text.measure(&trimmed(160.0, Trim::Lines(2)), 1.5);
    assert!(open.lines > 2, "{open:?}");
    assert_eq!(two.lines, 2);
    assert!((two.height - 2.0 * TOAST_LINE).abs() < 0.01, "{two:?}");
    assert_eq!(text.measure(&trimmed(160.0, Trim::Lines(40)), 1.5).lines, open.lines);
    assert_eq!(text.measure(&trimmed(160.0, Trim::Lines(0)), 1.5).lines, open.lines);
    let plan = writer(&mut text).plan(&trimmed(160.0, Trim::Lines(2)), 1.5).expect("planned");
    assert!((plan.box_h - 2.0 * TOAST_LINE * 1.5).abs() < 0.01 && plan.bands.len() == 1);
    assert!(plan.pad.bottom as f32 <= 13.0 * 1.5 + 1.0, "{}", plan.pad.bottom);
    let cases =
        [(trimmed(120.0, Trim::Ellipsis), 0), (trimmed(160.0, Trim::Lines(2)), 1), (trimmed(160.0, Trim::None), 0)];
    for (case, signs) in cases {
        let laid = writer(&mut text).lay(&case, 1.5).expect("laid");
        let counted = crate::runs::tests::Counter::new();
        counted.draw(&laid.layout);
        assert_eq!(counted.inline.get(), signs, "{:?}", case.trim);
        assert!(counted.glyphs.get() >= 1);
        let signed = laid.dressed.shaped.units.last() == Some(&0x2026);
        assert_eq!(signed, case.trim == Trim::Ellipsis, "{:?}", case.trim);
    }
}

fn axes_at(look: &TextLook) -> Vec<(u32, f32)> {
    let laid = layout(look, 1.0, 400.0).expect("laid");
    let along: IDWriteTextLayout4 = laid.cast().expect("layout 4");
    let count = unsafe { along.GetFontAxisValueCount(0) } as usize;
    let mut values = vec![DWRITE_FONT_AXIS_VALUE::default(); count];
    unsafe { along.GetFontAxisValues(0, &mut values, None) }.expect("axes");
    values.iter().map(|value| (value.axisTag.0, value.value)).collect()
}

#[test]
fn the_weight_route_puts_medium_weight_on_the_font_axis_only_when_chosen() {
    let regular = look("Library", None, false);
    let medium = TextLook { font: Font { weight: 500, ..regular.font }, ..regular.clone() };
    let display_font = Font { stack: &["Segoe UI Variable Display", "Segoe UI"], ..medium.font };
    let display = TextLook { font: display_font, ..medium.clone() };
    let mut mixed = look("Library and Mods", None, false);
    mixed.runs.push(Run { range: 0..7, weight: Some(500), ..Run::default() });
    let variable = writer(&mut Text::default()).family(SANS).starts_with(VARIABLE);
    set_weight_route(WeightRoute::Axis);
    let (along, shown, run) = (axes_at(&medium), axes_at(&display), axes_at(&mixed));
    let regular = axes_at(&regular);
    set_weight_route(WeightRoute::Classic);
    let classic = axes_at(&medium);
    let (wght, opsz) = (DWRITE_FONT_AXIS_TAG_WEIGHT.0, DWRITE_FONT_AXIS_TAG_OPTICAL_SIZE.0);
    if variable {
        assert_eq!(along, [(wght, 500.0), (opsz, 10.5)]);
        assert_eq!(shown, [(wght, 500.0), (opsz, 36.0)]);
        assert_eq!(run, [(wght, 500.0), (opsz, 10.5)]);
    } else {
        assert!(along.is_empty() && shown.is_empty() && run.is_empty());
    }
    assert!(regular.is_empty() && classic.is_empty(), "{regular:?} {classic:?}");
    assert_eq!(weight_route(), WeightRoute::Classic);
}
