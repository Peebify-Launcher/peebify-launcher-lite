// ------------ Runs ------------
// The parts of a text drawn their own way (a weight, a colour, a font, a code chip, a link, a key-cap chip or the
// live timer, a hidden run), how a text that does not fit is trimmed or clamped, and how those parts are painted.

use std::borrow::Cow;
use std::ffi::c_void;
use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::core::{Error, IUnknown, IUnknown_Vtbl, Interface, BOOL, GUID, HRESULT, HSTRING};
use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, S_OK};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{ID2D1DeviceContext, ID2D1SolidColorBrush, D2D1_ROUNDED_RECT};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteFontCollection, IDWriteInlineObject, IDWriteInlineObject_Vtbl, IDWriteTextFormat,
    IDWriteTextLayout, IDWriteTextLayout1, IDWriteTextLayout4, IDWriteTextRenderer, IDWriteTypography,
    DWRITE_BREAK_CONDITION, DWRITE_BREAK_CONDITION_NEUTRAL, DWRITE_CLUSTER_METRICS, DWRITE_FONT_AXIS_TAG_OPTICAL_SIZE,
    DWRITE_FONT_AXIS_TAG_WEIGHT, DWRITE_FONT_AXIS_VALUE, DWRITE_FONT_FEATURE,
    DWRITE_FONT_FEATURE_TAG_CONTEXTUAL_ALTERNATES, DWRITE_FONT_FEATURE_TAG_CONTEXTUAL_LIGATURES,
    DWRITE_FONT_FEATURE_TAG_GLYPH_COMPOSITION_DECOMPOSITION, DWRITE_FONT_FEATURE_TAG_KERNING,
    DWRITE_FONT_FEATURE_TAG_LOCALIZED_FORMS, DWRITE_FONT_FEATURE_TAG_MARK_POSITIONING,
    DWRITE_FONT_FEATURE_TAG_MARK_TO_MARK_POSITIONING, DWRITE_FONT_FEATURE_TAG_REQUIRED_LIGATURES,
    DWRITE_FONT_FEATURE_TAG_STANDARD_LIGATURES, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, DWRITE_FONT_STYLE_ITALIC,
    DWRITE_FONT_WEIGHT, DWRITE_HIT_TEST_METRICS, DWRITE_INLINE_OBJECT_METRICS, DWRITE_LINE_METRICS,
    DWRITE_OVERHANG_METRICS, DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};

use crate::text::{hits, TextLook, OPEN_ROOM};
use crate::Color;

pub(crate) const MONO: &[&str] = &["Cascadia Mono", "Consolas", "monospace"];
pub(crate) const CODE: &[&str] = &["Consolas", "Cascadia Mono", "monospace"];
pub(crate) const VARIABLE: &str = "Segoe UI Variable";
const DISPLAY: &str = "Segoe UI Variable Display";
const WORD_JOINER: u16 = 0x2060;
const TEXT_OPSZ: f32 = 10.5;
const DISPLAY_OPSZ: f32 = 36.0;
const MEDIUM: u16 = 500;
const CODE_SIZE: f32 = 0.9;
const CODE_PAD: (f32, f32) = (4.0, 1.0);
const CODE_FILL: Color = Color { r: 255, g: 255, b: 255, a: 0.08 };
const CHIP_FILL: Color = Color { r: 255, g: 255, b: 255, a: 0.12 };
const CHIP_RADIUS: f32 = 5.0;
const UNDERLINE_GAP: f32 = 2.0;
const LINK_DECORATION: f32 = 0.3;
const LINK_HOVER_DECORATION: f32 = 0.6;
const UNDERLINE_DECORATION: f32 = 0.4;

// ------------ Runs And Trimming ------------
// What a range of a text asks for, in bytes of the look's text, and what a text does when it does not fit its width:
// one line ending in an ellipsis, or at most so many lines with the ellipsis on the last.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Trim {
    #[default]
    None,
    Ellipsis,
    Lines(u8),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Run {
    pub range: Range<usize>,
    pub weight: Option<u16>,
    pub color: Option<Color>,
    pub mono: bool,
    pub italic: bool,
    pub underline: bool,
    pub ink_underline: bool,
    pub strike: bool,
    pub code: bool,
    pub link: Option<u32>,
    pub chip: Option<(f32, f32)>,
    pub hidden: bool,
    pub language: Option<Cow<'static, str>>,
}

// ------------ Shaping ------------
// The string a layout is made of: the look's text upper-cased when asked, without its hidden runs, in UTF-16 units,
// and each run that is left as a range of those units, so runs keep their places whatever the case change does.

pub(crate) struct Shaped {
    pub units: Vec<u16>,
    pub spans: Vec<(Range<u32>, usize)>,
}

// Builds the UTF-16 string a layout is made of, without hidden runs, and maps each run onto it.
pub(crate) fn shape(look: &TextLook) -> Shaped {
    let text = &look.text;
    let hidden: Vec<&Range<usize>> = look.runs.iter().filter(|run| run.hidden).map(|run| &run.range).collect();
    let mut units = Vec::with_capacity(text.len());
    let mut at = vec![0u32; text.len() + 1];
    let mut buffer = [0u16; 2];
    for (start, letter) in text.char_indices() {
        let first = units.len() as u32;
        if let Some(bytes) = at.get_mut(start..start + letter.len_utf8()) {
            bytes.fill(first);
        }
        if hidden.iter().any(|range| range.contains(&start)) {
            continue;
        }
        if letter == '\\' && look.wrap.is_some() {
            units.extend_from_slice(&[WORD_JOINER, u16::from(b'\\'), WORD_JOINER]);
        } else if look.upper {
            for upper in letter.to_uppercase() {
                units.extend_from_slice(upper.encode_utf16(&mut buffer));
            }
        } else {
            units.extend_from_slice(letter.encode_utf16(&mut buffer));
        }
    }
    if let Some(last) = at.last_mut() {
        *last = units.len() as u32;
    }
    let unit = |byte: usize| at.get(byte.min(text.len())).copied().unwrap_or_default();
    let spans = look
        .runs
        .iter()
        .enumerate()
        .filter(|(_, run)| !run.hidden)
        .map(|(index, run)| (unit(run.range.start)..unit(run.range.end.max(run.range.start)), index))
        .filter(|(range, _)| !range.is_empty())
        .collect();
    Shaped { units, spans }
}

// Turns a range of UTF-16 units into the text range DirectWrite takes.
fn span(range: &Range<u32>) -> DWRITE_TEXT_RANGE {
    DWRITE_TEXT_RANGE { startPosition: range.start, length: range.end.saturating_sub(range.start) }
}

// Gives back the HRESULT carried by a Windows error.
fn code(error: Error) -> HRESULT {
    error.code()
}

// ------------ Weights ------------
// Whether a text needs the font's weight axis (a weight 500 on a Segoe UI Variable family, when the axis route is
// chosen), the optical size of its family, and the axis values for one weight.

pub(crate) struct Axis {
    pub fonts: IDWriteFontCollection,
    pub opsz: f32,
}

// Tells whether the text or any plain run asks for weight 500, which needs the weight axis.
pub(crate) fn medium(look: &TextLook) -> bool {
    look.font.weight == MEDIUM
        || look.runs.iter().any(|run| run.weight == Some(MEDIUM) && !run.mono && !run.code && !run.hidden)
}

// Returns the optical size for a font family, larger for the Display family.
pub(crate) fn optical(family: &str) -> f32 {
    if family == DISPLAY {
        DISPLAY_OPSZ
    } else {
        TEXT_OPSZ
    }
}

// Builds the weight and optical size axis values for one weight.
fn axes(weight: u16, opsz: f32) -> [DWRITE_FONT_AXIS_VALUE; 2] {
    [
        DWRITE_FONT_AXIS_VALUE { axisTag: DWRITE_FONT_AXIS_TAG_WEIGHT, value: f32::from(weight) },
        DWRITE_FONT_AXIS_VALUE { axisTag: DWRITE_FONT_AXIS_TAG_OPTICAL_SIZE, value: opsz },
    ]
}

// ------------ Dressing A Layout ------------
// Each run put on the layout: its language, font, size, weight (by classic matching or by the weight axis), style,
// strike, the padding of a code chip and the inline object of a key-cap chip or timer; then trimming and clamping.

pub(crate) struct Faces {
    pub mono: String,
    pub code: String,
    pub code_metrics: (f32, f32),
    pub mono_format: Option<IDWriteTextFormat>,
    pub axis: Option<Axis>,
}

pub(crate) struct Chipped {
    pub range: Range<u32>,
    pub run: usize,
    pub layout: IDWriteTextLayout,
    pub length: u32,
    pub metrics: DWRITE_INLINE_OBJECT_METRICS,
}

pub(crate) struct Dressed {
    pub shaped: Shaped,
    pub chips: Vec<Chipped>,
    pub code: (f32, f32),
    pub scale: f32,
}

pub(crate) struct Base<'a> {
    pub format: &'a IDWriteTextFormat,
    pub metrics: (f32, f32),
}

// Puts every run's language, font, size, weight, style, strike and chip on a layout.
pub(crate) fn dress(
    factory: &IDWriteFactory,
    layout: &IDWriteTextLayout,
    look: &TextLook,
    base: &Base,
    shaped: Shaped,
    faces: &Faces,
    scale: f32,
) -> Result<Dressed, HRESULT> {
    let size = look.font.size * scale;
    let whole = DWRITE_TEXT_RANGE { startPosition: 0, length: shaped.units.len() as u32 };
    if look.tabular {
        unsafe { layout.SetTypography(&tabular(factory)?, whole) }.map_err(code)?;
    }
    let axial = faces.axis.as_ref().and_then(|axis| Some((axis, layout.cast::<IDWriteTextLayout4>().ok()?)));
    if let Some((axis, along)) = &axial {
        unsafe {
            layout.SetFontCollection(&axis.fonts, whole).map_err(code)?;
            layout.SetFontFamilyName(&HSTRING::from(VARIABLE), whole).map_err(code)?;
            along.SetFontAxisValues(&axes(look.font.weight, axis.opsz), whole).map_err(code)?;
        }
    }
    let mut chips = Vec::new();
    for (range, index) in &shaped.spans {
        let Some(run) = look.runs.get(*index) else {
            continue;
        };
        let at = span(range);
        unsafe {
            if let Some(language) = &run.language {
                layout.SetLocaleName(&HSTRING::from(language.as_ref()), at).map_err(code)?;
            }
            if run.code || run.mono {
                let family = if run.code { &faces.code } else { &faces.mono };
                layout.SetFontFamilyName(&HSTRING::from(family.as_str()), at).map_err(code)?;
            }
            if run.code && run.chip.is_none() {
                layout.SetFontSize(size * CODE_SIZE, at).map_err(code)?;
            }
            if let Some(weight) = run.weight {
                layout.SetFontWeight(DWRITE_FONT_WEIGHT(i32::from(weight)), at).map_err(code)?;
                if let Some((axis, along)) = &axial {
                    along.SetFontAxisValues(&axes(weight, axis.opsz), at).map_err(code)?;
                }
            }
            if run.italic {
                layout.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, at).map_err(code)?;
            }
            if run.strike {
                layout.SetStrikethrough(true, at).map_err(code)?;
            }
        }
        if run.chip.is_some() {
            let format = match (&faces.mono_format, run.mono) {
                (Some(mono), true) => mono,
                _ => base.format,
            };
            let inner = Base { format, metrics: base.metrics };
            let made = chip(factory, look, run, &shaped.units, range, &inner, scale)?;
            unsafe { layout.SetInlineObject(&made.0, at) }.map_err(code)?;
            chips.push(Chipped { run: *index, ..made.1 });
        }
    }
    pad_code(layout, look, &shaped, size, scale)?;
    let code_size = size * CODE_SIZE;
    let code = (faces.code_metrics.0 * code_size, faces.code_metrics.1 * code_size);
    Ok(Dressed { shaped, chips, code, scale })
}

// Makes a typography with tabular figures on top of the usual ligature and kerning features.
fn tabular(factory: &IDWriteFactory) -> Result<IDWriteTypography, HRESULT> {
    let typography = unsafe { factory.CreateTypography() }.map_err(code)?;
    let tags = [
        DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
        DWRITE_FONT_FEATURE_TAG_KERNING,
        DWRITE_FONT_FEATURE_TAG_STANDARD_LIGATURES,
        DWRITE_FONT_FEATURE_TAG_REQUIRED_LIGATURES,
        DWRITE_FONT_FEATURE_TAG_CONTEXTUAL_LIGATURES,
        DWRITE_FONT_FEATURE_TAG_CONTEXTUAL_ALTERNATES,
        DWRITE_FONT_FEATURE_TAG_LOCALIZED_FORMS,
        DWRITE_FONT_FEATURE_TAG_GLYPH_COMPOSITION_DECOMPOSITION,
        DWRITE_FONT_FEATURE_TAG_MARK_POSITIONING,
        DWRITE_FONT_FEATURE_TAG_MARK_TO_MARK_POSITIONING,
    ];
    for tag in tags {
        unsafe { typography.AddFontFeature(DWRITE_FONT_FEATURE { nameTag: tag, parameter: 1 }) }.map_err(code)?;
    }
    Ok(typography)
}

// Adds side padding to the first and last letters of each inline code run.
fn pad_code(
    layout: &IDWriteTextLayout,
    look: &TextLook,
    shaped: &Shaped,
    size: f32,
    scale: f32,
) -> Result<(), HRESULT> {
    let coded = shaped
        .spans
        .iter()
        .filter(|(_, index)| look.runs.get(*index).is_some_and(|run| run.code && run.chip.is_none()));
    let (tracking, pad) = (look.tracking_em * size, CODE_PAD.0 * scale);
    let mut spaced: Option<IDWriteTextLayout1> = None;
    for (range, _) in coded {
        let spaced = match &spaced {
            Some(kept) => kept.clone(),
            None => {
                let made: IDWriteTextLayout1 = layout.cast().map_err(code)?;
                spaced = Some(made.clone());
                made
            }
        };
        let first = DWRITE_TEXT_RANGE { startPosition: range.start, length: 1 };
        let last = DWRITE_TEXT_RANGE { startPosition: range.end - 1, length: 1 };
        unsafe {
            if range.len() == 1 {
                spaced.SetCharacterSpacing(pad, tracking + pad, 0.0, first).map_err(code)?;
            } else {
                spaced.SetCharacterSpacing(pad, tracking, 0.0, first).map_err(code)?;
                spaced.SetCharacterSpacing(0.0, tracking + pad, 0.0, last).map_err(code)?;
            }
        }
    }
    Ok(())
}

// Sets the layout to trim by character with an ellipsis sign at its end.
pub(crate) fn ellipsis(
    factory: &IDWriteFactory,
    format: &IDWriteTextFormat,
    layout: &IDWriteTextLayout,
) -> Result<(), HRESULT> {
    let sign = unsafe { factory.CreateEllipsisTrimmingSign(format) }.map_err(code)?;
    let trimming =
        DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
    unsafe { layout.SetTrimming(&trimming, &sign) }.map_err(code)
}

// Counts how many UTF-16 units of the layout fit within a width, by whole clusters.
pub(crate) fn kept_units(layout: &IDWriteTextLayout, limit: f32) -> Result<usize, HRESULT> {
    let mut count = 0u32;
    let _ = unsafe { layout.GetClusterMetrics(None, &mut count) };
    let mut clusters = vec![DWRITE_CLUSTER_METRICS::default(); count as usize];
    unsafe { layout.GetClusterMetrics(Some(&mut clusters), &mut count) }.map_err(code)?;
    let (mut width, mut kept) = (0.0f32, 0usize);
    for cluster in clusters.iter().take(count as usize) {
        if width + cluster.width > limit {
            break;
        }
        width += cluster.width;
        kept += usize::from(cluster.length);
    }
    Ok(kept)
}

// Cuts a layout to a number of lines with an ellipsis, giving back the kept height or none if it fits.
pub(crate) fn clamp(
    factory: &IDWriteFactory,
    format: &IDWriteTextFormat,
    layout: &IDWriteTextLayout,
    lines: u8,
) -> Result<Option<(f32, u32)>, HRESULT> {
    let rows = rows(layout)?;
    if lines == 0 || rows.len() <= usize::from(lines) {
        return Ok(None);
    }
    let height = rows.iter().take(usize::from(lines)).map(|row| row.height).sum();
    ellipsis(factory, format, layout)?;
    Ok(Some((height, u32::from(lines))))
}

// ------------ Chips ------------
// A key-cap chip or the live timer: an inline object the line keeps whole, centred on the text around it.
// Its COM table is written out by hand: one reference count and the five calls DirectWrite makes.

#[repr(C)]
struct Chip {
    table: *const IDWriteInlineObject_Vtbl,
    count: AtomicU32,
    layout: IDWriteTextLayout,
    metrics: DWRITE_INLINE_OBJECT_METRICS,
    inset: (f32, f32),
}

static CHIP: IDWriteInlineObject_Vtbl = IDWriteInlineObject_Vtbl {
    base__: IUnknown_Vtbl { QueryInterface: chip_query, AddRef: chip_add, Release: chip_release },
    Draw: chip_draw,
    GetMetrics: chip_metrics,
    GetOverhangMetrics: chip_overhang,
    GetBreakConditions: chip_breaks,
};

// Wraps a chip's own layout and metrics into a COM inline object with one reference.
fn chip_object(
    layout: IDWriteTextLayout,
    metrics: DWRITE_INLINE_OBJECT_METRICS,
    inset: (f32, f32),
) -> IDWriteInlineObject {
    let made = Box::new(Chip { table: &CHIP, count: AtomicU32::new(1), layout, metrics, inset });
    unsafe { IDWriteInlineObject::from_raw(Box::into_raw(made) as *mut c_void) }
}

// Hands out the chip for the IUnknown and inline object interfaces, refusing any other.
unsafe extern "system" fn chip_query(this: *mut c_void, asked: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let Some(out) = (unsafe { out.as_mut() }) else {
        return E_POINTER;
    };
    let known =
        unsafe { asked.as_ref() }.is_some_and(|asked| *asked == IUnknown::IID || *asked == IDWriteInlineObject::IID);
    if !known {
        *out = std::ptr::null_mut();
        return E_NOINTERFACE;
    }
    unsafe { chip_add(this) };
    *out = this;
    S_OK
}

// Adds one reference to the chip and returns the new count.
unsafe extern "system" fn chip_add(this: *mut c_void) -> u32 {
    match unsafe { (this as *const Chip).as_ref() } {
        Some(chip) => chip.count.fetch_add(1, Ordering::Relaxed) + 1,
        None => 0,
    }
}

// Drops one reference to the chip and frees it when none are left.
unsafe extern "system" fn chip_release(this: *mut c_void) -> u32 {
    let Some(chip) = (unsafe { (this as *const Chip).as_ref() }) else {
        return 0;
    };
    let left = chip.count.fetch_sub(1, Ordering::AcqRel).saturating_sub(1);
    if left == 0 {
        drop(unsafe { Box::from_raw(this as *mut Chip) });
    }
    left
}

// Draws the chip's own layout at its inset inside the box DirectWrite gives it.
unsafe extern "system" fn chip_draw(
    this: *mut c_void,
    context: *const c_void,
    renderer: *mut c_void,
    x: f32,
    y: f32,
    _sideways: BOOL,
    _backwards: BOOL,
    _effect: *mut c_void,
) -> HRESULT {
    let (Some(chip), Some(renderer)) =
        (unsafe { (this as *const Chip).as_ref() }, unsafe { IDWriteTextRenderer::from_raw_borrowed(&renderer) })
    else {
        return E_POINTER;
    };
    unsafe { chip.layout.Draw(Some(context), renderer, x + chip.inset.0, y + chip.inset.1) }.into()
}

// Reports the chip's fixed width, height and baseline to DirectWrite.
unsafe extern "system" fn chip_metrics(this: *mut c_void, out: *mut DWRITE_INLINE_OBJECT_METRICS) -> HRESULT {
    match unsafe { ((this as *const Chip).as_ref(), out.as_mut()) } {
        (Some(chip), Some(out)) => {
            *out = chip.metrics;
            S_OK
        }
        _ => E_POINTER,
    }
}

// Reports that a chip never overhangs its box.
unsafe extern "system" fn chip_overhang(_this: *mut c_void, out: *mut DWRITE_OVERHANG_METRICS) -> HRESULT {
    match unsafe { out.as_mut() } {
        Some(out) => {
            *out = DWRITE_OVERHANG_METRICS::default();
            S_OK
        }
        None => E_POINTER,
    }
}

// Reports neutral line breaks on both sides of a chip.
unsafe extern "system" fn chip_breaks(
    _this: *mut c_void,
    before: *mut DWRITE_BREAK_CONDITION,
    after: *mut DWRITE_BREAK_CONDITION,
) -> HRESULT {
    for side in [before, after] {
        if let Some(side) = unsafe { side.as_mut() } {
            *side = DWRITE_BREAK_CONDITION_NEUTRAL;
        }
    }
    S_OK
}

// Makes the inline object for a key-cap chip or timer, sized by the run and centred on the text baseline.
fn chip(
    factory: &IDWriteFactory,
    look: &TextLook,
    run: &Run,
    units: &[u16],
    range: &Range<u32>,
    base: &Base,
    scale: f32,
) -> Result<(IDWriteInlineObject, Chipped), HRESULT> {
    let (format, around) = (base.format, base.metrics);
    let text = units.get(range.start as usize..range.end as usize).unwrap_or_default();
    let inner = unsafe { factory.CreateTextLayout(text, format, OPEN_ROOM, OPEN_ROOM) }.map_err(code)?;
    let whole = DWRITE_TEXT_RANGE { startPosition: 0, length: text.len() as u32 };
    unsafe {
        inner.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP).map_err(code)?;
        if let Some(weight) = run.weight {
            inner.SetFontWeight(DWRITE_FONT_WEIGHT(i32::from(weight)), whole).map_err(code)?;
        }
        if look.tabular || run.mono {
            inner.SetTypography(&tabular(factory)?, whole).map_err(code)?;
        }
    }
    let mut measured = DWRITE_TEXT_METRICS::default();
    unsafe { inner.GetMetrics(&mut measured) }.map_err(code)?;
    let first = rows(&inner)?.first().map_or(0.0, |row| row.baseline);
    let size = look.font.size * scale;
    let (wide, tall) = run.chip.map_or((0.0, 0.0), |(w, h)| (w * scale, h * scale));
    let baseline = tall / 2.0 + (around.0 - around.1) * size / 2.0;
    let metrics = DWRITE_INLINE_OBJECT_METRICS { width: wide, height: tall, baseline, supportsSideways: BOOL(0) };
    let inset = ((wide - measured.width) / 2.0, baseline - first);
    let object = chip_object(inner.clone(), metrics, inset);
    let placed = Chipped { range: range.clone(), run: 0, layout: inner, length: whole.length, metrics };
    Ok((object, placed))
}

// ------------ Lines And Links ------------
// Where each line of a laid text starts and sits (its top, height, baseline and first unit), and which link run a
// point in the layout is over.

pub(crate) struct Row {
    pub top: f32,
    pub height: f32,
    pub baseline: f32,
    pub start: u32,
    pub length: u32,
}

// Lists the lines of a layout with their top, height, baseline and first unit.
pub(crate) fn rows(layout: &IDWriteTextLayout) -> Result<Vec<Row>, HRESULT> {
    let mut count = 0u32;
    let _ = unsafe { layout.GetLineMetrics(None, &mut count) };
    let mut metrics = vec![DWRITE_LINE_METRICS::default(); count as usize];
    unsafe { layout.GetLineMetrics(Some(&mut metrics), &mut count) }.map_err(code)?;
    metrics.truncate(count as usize);
    let (mut found, mut top, mut start) = (Vec::with_capacity(metrics.len()), 0.0f32, 0u32);
    for line in &metrics {
        found.push(Row { top, height: line.height, baseline: line.baseline, start, length: line.length });
        top += line.height;
        start += line.length;
    }
    Ok(found)
}

// Finds the line at a given top, or the last line that starts above it.
fn row_at(rows: &[Row], top: f32) -> Option<&Row> {
    rows.iter().find(|row| (row.top - top).abs() < 0.5).or_else(|| rows.iter().rev().find(|row| row.top <= top))
}

// Finds the line holding a text position, or the last line when none does.
fn row_of(rows: &[Row], position: u32) -> Option<&Row> {
    rows.iter().find(|row| position >= row.start && position < row.start + row.length).or(rows.last())
}

// Returns the link id of the run under a point in the layout, or none when off the text.
pub(crate) fn link_at(layout: &IDWriteTextLayout, look: &TextLook, shaped: &Shaped, x: f32, y: f32) -> Option<u32> {
    let (mut trailing, mut inside, mut metrics) = (BOOL(0), BOOL(0), DWRITE_HIT_TEST_METRICS::default());
    unsafe { layout.HitTestPoint(x, y, &mut trailing, &mut inside, &mut metrics) }.ok()?;
    if !inside.as_bool() {
        return None;
    }
    let position = metrics.textPosition;
    shaped
        .spans
        .iter()
        .filter(|(range, _)| range.contains(&position))
        .find_map(|(_, index)| look.runs.get(*index).and_then(|run| run.link))
}

// ------------ Painting Runs ------------
// Run colours become brushes on their ranges, chip and code fills go behind the glyphs, underlines over them.
// A link's underline brightens while the pointer is over it.

// Makes a solid Direct2D brush of a colour.
pub(crate) fn brush(context: &ID2D1DeviceContext, color: Color) -> Result<ID2D1SolidColorBrush, HRESULT> {
    let paint = D2D1_COLOR_F {
        r: f32::from(color.r) / 255.0,
        g: f32::from(color.g) / 255.0,
        b: f32::from(color.b) / 255.0,
        a: color.a,
    };
    unsafe { context.CreateSolidColorBrush(&paint, None) }.map_err(code)
}

// Sets each coloured run's brush on the layout and on the chips of that run.
pub(crate) fn ink(
    context: &ID2D1DeviceContext,
    layout: &IDWriteTextLayout,
    look: &TextLook,
    dressed: &Dressed,
) -> Result<(), HRESULT> {
    for (range, index) in &dressed.shaped.spans {
        let Some(color) = look.runs.get(*index).and_then(|run| run.color) else {
            continue;
        };
        let brush = brush(context, color)?;
        unsafe { layout.SetDrawingEffect(&brush, span(range)) }.map_err(code)?;
        for chip in dressed.chips.iter().filter(|chip| chip.run == *index) {
            let whole = DWRITE_TEXT_RANGE { startPosition: 0, length: chip.length };
            unsafe { chip.layout.SetDrawingEffect(&brush, whole) }.map_err(code)?;
        }
    }
    Ok(())
}

// Fills a rounded rectangle in a colour, doing nothing if the brush cannot be made.
fn fill(context: &ID2D1DeviceContext, color: Color, area: D2D_RECT_F, radius: f32) {
    if let Ok(brush) = brush(context, color) {
        let rounded = D2D1_ROUNDED_RECT { rect: area, radiusX: radius, radiusY: radius };
        unsafe { context.FillRoundedRectangle(&rounded, &brush) };
    }
}

// Returns the hit-test boxes of a range of units, or none when the test fails.
fn boxes(layout: &IDWriteTextLayout, range: &Range<u32>) -> Vec<DWRITE_HIT_TEST_METRICS> {
    hits(layout, range.start, range.end - range.start).unwrap_or_default()
}

// Gives the box a chip takes on its line, from its position and its own baseline.
fn chip_box(layout: &IDWriteTextLayout, rows: &[Row], chip: &Chipped) -> Option<D2D_RECT_F> {
    let row = row_of(rows, chip.range.start)?;
    let (mut x, mut y, mut metrics) = (0.0f32, 0.0f32, DWRITE_HIT_TEST_METRICS::default());
    unsafe { layout.HitTestTextPosition(chip.range.start, false, &mut x, &mut y, &mut metrics) }.ok()?;
    let top = row.top + row.baseline - chip.metrics.baseline;
    Some(D2D_RECT_F { left: x, top, right: x + chip.metrics.width, bottom: top + chip.metrics.height })
}

// Draws the fills behind the glyphs: code key-cap chips and the boxes of inline code runs.
pub(crate) fn behind(
    context: &ID2D1DeviceContext,
    layout: &IDWriteTextLayout,
    look: &TextLook,
    dressed: &Dressed,
    origin: (f32, f32),
) {
    let Ok(rows) = rows(layout) else {
        return;
    };
    let (scale, moved) = (dressed.scale, |area: D2D_RECT_F| D2D_RECT_F {
        left: area.left + origin.0,
        top: area.top + origin.1,
        right: area.right + origin.0,
        bottom: area.bottom + origin.1,
    });
    for chip in &dressed.chips {
        let coded = look.runs.get(chip.run).is_some_and(|run| run.code);
        if let (true, Some(area)) = (coded, chip_box(layout, &rows, chip)) {
            fill(context, CHIP_FILL, moved(area), CHIP_RADIUS * scale);
        }
    }
    for (range, index) in &dressed.shaped.spans {
        if !look.runs.get(*index).is_some_and(|run| run.code && run.chip.is_none()) {
            continue;
        }
        for found in boxes(layout, range) {
            let Some(row) = row_at(&rows, found.top) else {
                continue;
            };
            let base = row.top + row.baseline;
            let area = D2D_RECT_F {
                left: found.left,
                top: base - dressed.code.0 - CODE_PAD.1 * scale,
                right: found.left + found.width,
                bottom: base + dressed.code.1 + CODE_PAD.1 * scale,
            };
            fill(context, CODE_FILL, moved(area), CHIP_RADIUS * scale);
        }
    }
}

// Draws underlines below underlined runs, brighter for a link under the pointer.
pub(crate) fn over(
    context: &ID2D1DeviceContext,
    layout: &IDWriteTextLayout,
    (look, hovered): (&TextLook, Option<u32>),
    dressed: &Dressed,
    origin: (f32, f32),
) {
    let Ok(rows) = rows(layout) else {
        return;
    };
    let scale = dressed.scale;
    let thick = scale.round().max(1.0);
    for (range, index) in &dressed.shaped.spans {
        let Some(run) = look.runs.get(*index).filter(|run| run.underline && run.chip.is_none()) else {
            continue;
        };
        let alpha = if run.ink_underline {
            run.color.unwrap_or(look.color).a
        } else if run.link.is_some() && run.link == hovered {
            LINK_HOVER_DECORATION
        } else if run.link.is_some() {
            LINK_DECORATION
        } else {
            UNDERLINE_DECORATION
        };
        let color = Color { a: alpha, ..run.color.unwrap_or(look.color) };
        for found in boxes(layout, range) {
            let Some(row) = row_at(&rows, found.top) else {
                continue;
            };
            let top = (origin.1 + row.top + row.baseline + UNDERLINE_GAP * scale).round();
            let left = origin.0 + found.left;
            let area = D2D_RECT_F { left, top, right: left + found.width, bottom: top + thick };
            fill(context, color, area, 0.0);
        }
    }
}

// ------------ Tests ------------
// Shaping alone, then laid texts with no device: run fonts, sizes, styles, chips, timers and links.
// A counting renderer stands in for Direct2D, here and in the text service's tests.

#[cfg(test)]
pub(crate) mod tests;
