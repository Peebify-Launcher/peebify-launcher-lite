// ------------ Text ------------
// DirectWrite text: font stacks, the format cache, measuring, drawing into a surface, and the geometry of a laid text
// that a field reads its caret and selection from.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::ops::Range;
use std::sync::atomic::{AtomicU8, Ordering};

use windows::UI::Composition::CompositionDrawingSurface;
use windows::Win32::Foundation::{DWRITE_E_NOFONT, E_NOTIMPL, E_POINTER, POINT};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteFactory1, IDWriteFactory6, IDWriteFontCollection, IDWriteRenderingParams, IDWriteTextFormat,
    IDWriteTextLayout, IDWriteTextLayout1, DWRITE_FACTORY_TYPE, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_FAMILY_MODEL_TYPOGRAPHIC, DWRITE_FONT_METRICS, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT, DWRITE_HIT_TEST_METRICS, DWRITE_LINE_METRICS, DWRITE_LINE_SPACING_METHOD_UNIFORM,
    DWRITE_PIXEL_GEOMETRY_FLAT, DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_WORD_WRAPPING_EMERGENCY_BREAK, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WHOLE_WORD,
};
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::core::{Interface, BOOL, GUID, HRESULT, HSTRING};
use windows_numerics::{Matrix3x2, Vector2};

use crate::devices::Generation;
use crate::runs::{self, Axis, Base, Dressed, Faces, Run, Trim, CODE, MONO, VARIABLE};
use crate::thread::find_function;
use crate::{Color, Rect};

const FALLBACK_FAMILY: &str = "Segoe UI";
const CODE_METRICS: (f32, f32) = (0.8, 0.25);
pub(crate) const OPEN_ROOM: f32 = 1.0e6;
const ROOM_SLACK: f32 = 1.0 / 64.0;
const SPILL_SLACK: f32 = 0.5;
const ELLIPSIS: &str = "\u{2026}";
const KEPT_LAYOUTS: usize = 32;
const TEXT_GAMMA: (f32, f32, f32) = (2.2, 0.5, 1.0);

// ------------ Looks ------------
// What a text node asks for, in CSS px: the string, its font, colour, wrap width, alignment, line height, letter
// spacing, trimming, runs, figures, case and language, and what measuring it gives back.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Font {
    pub stack: &'static [&'static str],
    pub size: f32,
    pub weight: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LineHeight {
    Normal,
    Times(f32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextLook {
    pub text: String,
    pub font: Font,
    pub color: Color,
    pub wrap: Option<f32>,
    pub centered: bool,
    pub line_height: LineHeight,
    pub tracking_em: f32,
    pub trim: Trim,
    pub runs: Vec<Run>,
    pub tabular: bool,
    pub upper: bool,
    pub language: Cow<'static, str>,
    pub break_anywhere: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WeightRoute {
    #[default]
    Classic,
    Axis,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Measured {
    pub width: f32,
    pub height: f32,
    pub lines: u32,
    pub min_width: f32,
    pub overhang: f32,
    pub baseline: f32,
}

pub(crate) struct Drawn {
    pub surface: CompositionDrawingSurface,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
}

// ------------ Weights And Links ------------
// Which route draws weight 500 (classic matching or the font's weight axis), chosen once for the process before the
// first text is drawn, and which link run a point in a text's box is over, in CSS px from the box's corner.

static ROUTE: AtomicU8 = AtomicU8::new(0);

// Chooses for the whole process whether weight 500 is drawn by classic matching or the weight axis.
pub fn set_weight_route(route: WeightRoute) {
    ROUTE.store(u8::from(route == WeightRoute::Axis), Ordering::Relaxed);
}

// Returns the weight route chosen for the process, classic unless the axis was set.
fn weight_route() -> WeightRoute {
    if ROUTE.load(Ordering::Relaxed) == 1 {
        WeightRoute::Axis
    } else {
        WeightRoute::Classic
    }
}

// Returns the link run under a point in a text's box, none when the text has no links.
pub fn hit_run(look: &TextLook, scale: f32, x: f32, y: f32) -> Option<u32> {
    if !look.runs.iter().any(|run| run.link.is_some()) {
        return None;
    }
    let scale = usable(scale);
    let found = GEOMETRY.try_with(|kept| {
        let mut kept = kept.try_borrow_mut().ok()?;
        if kept.is_none() {
            *kept = Writer::open().ok();
        }
        let laid = kept.as_mut()?.lay(look, scale).ok()?;
        if look.centered {
            unsafe { laid.layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER) }.ok()?;
        }
        runs::link_at(&laid.layout, look, &laid.dressed.shaped, x * scale, y * scale)
    });
    found.ok().flatten()
}

// ------------ The Text Service ------------
// The one DirectWrite factory, made on first use and kept through every device loss: measuring a look, and drawing
// it into a surface of the generation it is handed.

#[derive(Default)]
pub(crate) struct Text {
    writer: Option<Writer>,
    opened: bool,
    complained: bool,
}

impl Text {
    // Measures a look at a scale, giving an empty size when DirectWrite is unavailable or fails.
    pub(crate) fn measure(&mut self, look: &TextLook, scale: f32) -> Measured {
        let measured = match self.writer() {
            Some(writer) => writer.measure(look, usable(scale)),
            None => return Measured::default(),
        };
        measured.unwrap_or_else(|code| {
            if !self.complained {
                self.complained = true;
                log::error!("Text could not be measured: {code}");
            }
            Measured::default()
        })
    }

    // Lays out a look and draws it into its surface of the given device generation.
    pub(crate) fn draw(
        &mut self,
        generation: &mut Generation,
        key: u64,
        look: &TextLook,
        hovered: Option<u32>,
        scale: f32,
        frac: (f32, f32),
    ) -> Result<Drawn, HRESULT> {
        let Some(writer) = self.writer() else {
            return Err(E_NOTIMPL);
        };
        let plan = writer.plan(look, usable(scale))?;
        let frac = (frac.0.clamp(-0.5, 0.5), frac.1.clamp(-0.5, 0.5));
        let width = (plan.ink_w + frac.0.max(0.0)).ceil() as i32 + plan.pad.left + plan.pad.right;
        let height = (plan.box_h + frac.1.max(0.0)).ceil() as i32 + plan.pad.top + plan.pad.bottom;
        let surface = generation.surface(key, width, height)?;
        paint(&surface, &plan, (look, hovered), (width, height), frac)?;
        Ok(Drawn { surface, left: -plan.pad.left, top: -plan.pad.top, width, height })
    }

    // Starts DirectWrite on first use and returns it, none if it could not start.
    fn writer(&mut self) -> Option<&mut Writer> {
        if !self.opened {
            self.opened = true;
            match Writer::open() {
                Ok(writer) => self.writer = Some(writer),
                Err(code) => {
                    log::error!("DirectWrite could not be started ({code}); native text is off")
                }
            }
        }
        self.writer.as_mut()
    }
}

// Returns the scale when it is a positive number, otherwise one.
fn usable(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

// ------------ Rendering Params ------------
// Grayscale glyphs blended and weighted as Chromium's Skia draws them on Windows: a gamma-corrected blend, some extra
// contrast, natural symmetric outlines. Made once from the first factory; labels and fields both draw with them.

thread_local! {
    static PARAMS: RefCell<Option<Option<IDWriteRenderingParams>>> = const { RefCell::new(None) };
}

// Makes the grayscale rendering params with the gamma and contrast text is drawn with.
fn made_params(factory: &IDWriteFactory) -> Option<IDWriteRenderingParams> {
    let one = factory.cast::<IDWriteFactory1>().ok()?;
    let (gamma, contrast, grayscale) = TEXT_GAMMA;
    let made = unsafe {
        one.CreateCustomRenderingParams(
            gamma,
            contrast,
            grayscale,
            0.0,
            DWRITE_PIXEL_GEOMETRY_FLAT,
            DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC,
        )
    };
    made.ok()?.cast().ok()
}

// Puts the shared text rendering params on a device context, if they were made.
pub(crate) fn tune(context: &ID2D1DeviceContext) {
    let params = PARAMS.with(|kept| kept.borrow().clone().flatten());
    if let Some(params) = params {
        unsafe { context.SetTextRenderingParams(&params) };
    }
}

// ------------ Font Stacks And Formats ------------
// The first family of a stack that Windows has, as Chromium picks it, one cached format per family, physical size,
// weight and language, with the font's ascent and descent for the line box, and the faces a text's runs ask for.

struct Writer {
    factory: IDWriteFactory,
    fonts: IDWriteFontCollection,
    typographic: Option<Option<IDWriteFontCollection>>,
    families: Vec<(&'static [&'static str], String)>,
    formats: HashMap<Key, Format>,
    laid: Vec<(TextLook, u32, Laid)>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    family: String,
    size: u32,
    weight: u16,
    language: Cow<'static, str>,
}

#[derive(Clone)]
struct Format {
    format: IDWriteTextFormat,
    ascent: f32,
    descent: f32,
}

// Maps a generic family name such as monospace to the Windows font it stands for.
fn generic(name: &str) -> &str {
    match name {
        "system-ui" => "Segoe UI",
        "sans-serif" => "Arial",
        "monospace" => "Consolas",
        other => other,
    }
}

impl Writer {
    // Makes the shared DirectWrite factory and reads the system font collection.
    fn open() -> Result<Writer, HRESULT> {
        type CreateFactory = unsafe extern "system" fn(DWRITE_FACTORY_TYPE, *const GUID, *mut *mut c_void) -> HRESULT;
        let Some(found) = find_function("dwrite.dll", "DWriteCreateFactory") else {
            return Err(E_NOTIMPL);
        };
        let create = unsafe { std::mem::transmute::<usize, CreateFactory>(found) };
        let mut raw = std::ptr::null_mut();
        let result = unsafe { create(DWRITE_FACTORY_TYPE_SHARED, &IDWriteFactory::IID, &mut raw) };
        if result.is_err() {
            return Err(result);
        }
        if raw.is_null() {
            return Err(E_POINTER);
        }
        let factory = unsafe { IDWriteFactory::from_raw(raw) };
        PARAMS.with(|kept| {
            if kept.borrow().is_none() {
                *kept.borrow_mut() = Some(made_params(&factory));
            }
        });
        let mut fonts = None;
        unsafe { factory.GetSystemFontCollection(&mut fonts, false) }.map_err(|error| error.code())?;
        let fonts = fonts.ok_or(E_POINTER)?;
        let (families, formats, laid) = (Vec::new(), HashMap::new(), Vec::new());
        Ok(Writer { factory, fonts, typographic: None, families, formats, laid })
    }

    // Returns a family's index in the system fonts, none when Windows does not have it.
    fn index(&self, name: &str) -> Option<u32> {
        let (mut index, mut exists) = (0u32, BOOL(0));
        let found = unsafe { self.fonts.FindFamilyName(&HSTRING::from(name), &mut index, &mut exists) };
        (found.is_ok() && exists.as_bool()).then_some(index)
    }

    // Returns the first family of a stack that Windows has, cached, falling back to Segoe UI.
    fn family(&mut self, stack: &'static [&'static str]) -> String {
        if let Some((_, family)) = self.families.iter().find(|(known, _)| *known == stack) {
            return family.clone();
        }
        let family =
            stack.iter().map(|name| generic(name)).find(|name| self.index(name).is_some()).unwrap_or(FALLBACK_FAMILY);
        let family = family.to_string();
        self.families.push((stack, family.clone()));
        family
    }

    // Returns the cached text format for a font, size, weight and language, with its ascent and descent.
    fn format(&mut self, font: &Font, scale: f32, language: &Cow<'static, str>) -> Result<Format, HRESULT> {
        let size = font.size * scale;
        let (family, language) = (self.family(font.stack), language.clone());
        let key = Key { family, size: size.to_bits(), weight: font.weight, language };
        if let Some(format) = self.formats.get(&key) {
            return Ok(format.clone());
        }
        let weight = DWRITE_FONT_WEIGHT(i32::from(font.weight));
        let format = unsafe {
            self.factory.CreateTextFormat(
                &HSTRING::from(key.family.as_str()),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                &HSTRING::from(key.language.as_ref()),
            )
        }
        .map_err(|error| error.code())?;
        let (ascent, descent) = self.metrics(&key.family, weight)?;
        let made = Format { format, ascent, descent };
        self.formats.insert(key, made.clone());
        Ok(made)
    }

    // Reads a family's ascent and descent as shares of its em.
    fn metrics(&self, family: &str, weight: DWRITE_FONT_WEIGHT) -> Result<(f32, f32), HRESULT> {
        let index = self.index(family).ok_or(DWRITE_E_NOFONT)?;
        let font = unsafe { self.fonts.GetFontFamily(index) }
            .and_then(|family| unsafe {
                family.GetFirstMatchingFont(weight, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL)
            })
            .map_err(|error| error.code())?;
        let mut metrics = DWRITE_FONT_METRICS::default();
        unsafe { font.GetMetrics(&mut metrics) };
        let em = f32::from(metrics.designUnitsPerEm.max(1));
        Ok((f32::from(metrics.ascent) / em, f32::from(metrics.descent) / em))
    }

    // Returns the typographic system font collection that exposes weight axes, none on older Windows.
    fn typographic(&mut self) -> Option<IDWriteFontCollection> {
        if self.typographic.is_none() {
            let six = self.factory.cast::<IDWriteFactory6>().ok();
            let model = DWRITE_FONT_FAMILY_MODEL_TYPOGRAPHIC;
            let fonts = six.and_then(|six| unsafe { six.GetSystemFontCollection(false, model) }.ok());
            self.typographic = Some(fonts.and_then(|fonts| fonts.cast::<IDWriteFontCollection>().ok()));
        }
        self.typographic.clone().flatten()
    }

    // Works out the mono and code families, code metrics and weight axis a look's runs need.
    fn faces(&mut self, look: &TextLook, scale: f32) -> Result<Faces, HRESULT> {
        let (mono, code) = (self.family(MONO), self.family(CODE));
        let coded = look.runs.iter().any(|run| run.code && run.chip.is_none());
        let code_metrics =
            if coded { self.metrics(&code, DWRITE_FONT_WEIGHT(400)).unwrap_or(CODE_METRICS) } else { CODE_METRICS };
        let mono_format = if look.runs.iter().any(|run| run.mono && run.chip.is_some()) {
            Some(self.format(&Font { stack: MONO, ..look.font }, scale, &look.language)?.format)
        } else {
            None
        };
        let family = self.family(look.font.stack);
        let axis = if weight_route() == WeightRoute::Axis && family.starts_with(VARIABLE) && runs::medium(look) {
            self.typographic().map(|fonts| Axis { fonts, opsz: runs::optical(&family) })
        } else {
            None
        };
        Ok(Faces { mono, code, code_metrics, mono_format, axis })
    }
}

// ------------ Measuring ------------
// One layout per look and scale: whole-word wrapping, a line box with half-leading, runs, trimming or clamping.
// A text that may break anywhere breaks after a hyphen first, and the newest 32 measured layouts wait to be drawn.

struct Laid {
    layout: IDWriteTextLayout,
    metrics: DWRITE_TEXT_METRICS,
    box_w: f32,
    box_h: f32,
    lines: u32,
    clamped: bool,
    dressed: Dressed,
    baseline: f32,
}

impl Writer {
    // Lays out a look at a scale with wrapping, line spacing, runs and trimming, and gives its box.
    fn lay(&mut self, look: &TextLook, scale: f32) -> Result<Laid, HRESULT> {
        let hyphened;
        let look = if look.break_anywhere && look.runs.is_empty() && look.text.contains('-') {
            hyphened = TextLook { text: after_hyphens(&look.text), ..look.clone() };
            &hyphened
        } else {
            look
        };
        let format = self.format(&look.font, scale, &look.language)?;
        let faces = self.faces(look, scale)?;
        let size = look.font.size * scale;
        let shaped = runs::shape(look);
        let room = look.wrap.map_or(OPEN_ROOM, |wrap| (wrap * scale).max(1.0) + ROOM_SLACK);
        let layout = unsafe { self.factory.CreateTextLayout(&shaped.units, &format.format, room, OPEN_ROOM) }
            .map_err(|error| error.code())?;
        let ellipsis = look.trim == Trim::Ellipsis && look.wrap.is_some();
        let wrapping = match (look.wrap.is_some() && !ellipsis, look.break_anywhere) {
            (true, true) => DWRITE_WORD_WRAPPING_EMERGENCY_BREAK,
            (true, false) => DWRITE_WORD_WRAPPING_WHOLE_WORD,
            (false, _) => DWRITE_WORD_WRAPPING_NO_WRAP,
        };
        unsafe { layout.SetWordWrapping(wrapping) }.map_err(|error| error.code())?;
        let (ascent, descent) = ((format.ascent * size).round(), (format.descent * size).round());
        let (line, baseline) = match look.line_height {
            LineHeight::Times(times) => (times * size, ((times * size - ascent - descent) / 2.0).floor() + ascent),
            LineHeight::Normal => (ascent + descent, ascent),
        };
        unsafe { layout.SetLineSpacing(DWRITE_LINE_SPACING_METHOD_UNIFORM, line, baseline) }
            .map_err(|error| error.code())?;
        if look.tracking_em != 0.0 {
            let spaced: IDWriteTextLayout1 = layout.cast().map_err(|error| error.code())?;
            let range = DWRITE_TEXT_RANGE { startPosition: 0, length: shaped.units.len() as u32 };
            unsafe { spaced.SetCharacterSpacing(0.0, look.tracking_em * size, 0.0, range) }
                .map_err(|error| error.code())?;
        }
        let base = Base { format: &format.format, metrics: (format.ascent, format.descent) };
        let dressed = runs::dress(&self.factory, &layout, look, &base, shaped, &faces, scale)?;
        if ellipsis && look.runs.is_empty() {
            if let Some(cut) = self.cut(look, &layout, &dressed.shaped.units, room, scale)? {
                let mut laid = self.lay(&cut, scale)?;
                unsafe { laid.layout.SetMaxWidth(room) }.map_err(|error| error.code())?;
                laid.box_w = room;
                return Ok(laid);
            }
        }
        if ellipsis {
            runs::ellipsis(&self.factory, &format.format, &layout)?;
        }
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe { layout.GetMetrics(&mut metrics) }.map_err(|error| error.code())?;
        let box_w = if look.wrap.is_some() { room } else { metrics.width.max(1.0) };
        unsafe { layout.SetMaxWidth(box_w) }.map_err(|error| error.code())?;
        let clamped = match look.trim {
            Trim::Lines(lines) => runs::clamp(&self.factory, &format.format, &layout, lines)?,
            Trim::None | Trim::Ellipsis => None,
        };
        let (box_h, lines) = clamped.unwrap_or((metrics.height, metrics.lineCount));
        unsafe { layout.SetMaxHeight(box_h.max(1.0)) }.map_err(|error| error.code())?;
        Ok(Laid { layout, metrics, box_w, box_h, lines, clamped: clamped.is_some(), dressed, baseline })
    }

    // Returns a shortened look ending in an ellipsis that fits the room, none when the text already fits.
    fn cut(
        &mut self,
        look: &TextLook,
        layout: &IDWriteTextLayout,
        units: &[u16],
        room: f32,
        scale: f32,
    ) -> Result<Option<TextLook>, HRESULT> {
        let mut whole = DWRITE_TEXT_METRICS::default();
        unsafe { layout.GetMetrics(&mut whole) }.map_err(|error| error.code())?;
        if whole.width <= room {
            return Ok(None);
        }
        let plain = TextLook { wrap: None, trim: Trim::None, ..look.clone() };
        let sign = self.lay(&TextLook { text: ELLIPSIS.into(), ..plain.clone() }, scale)?.metrics.width;
        let kept = runs::kept_units(layout, room - sign)?.min(units.len());
        let prefix = String::from_utf16_lossy(&units[..kept]);
        Ok(Some(TextLook { text: format!("{prefix}{ELLIPSIS}"), ..plain }))
    }

    // Measures a look's size, lines, narrowest width and overhang, and keeps the layout for drawing.
    fn measure(&mut self, look: &TextLook, scale: f32) -> Result<Measured, HRESULT> {
        let laid = self.lay(look, scale)?;
        let trimmed = look.trim == Trim::Ellipsis;
        let min_width =
            if trimmed { 0.0 } else { unsafe { laid.layout.DetermineMinWidth() }.map_err(|error| error.code())? };
        let overhang = unsafe { laid.layout.GetOverhangMetrics() }.map_err(|error| error.code())?;
        let width = if trimmed { laid.metrics.width.min(laid.box_w) } else { laid.metrics.width };
        let width = (width / scale * 64.0).round() / 64.0 * scale;
        let measured = Measured {
            width: width / scale,
            height: laid.box_h / scale,
            lines: laid.lines,
            min_width: min_width / scale,
            overhang: overhang.right.max(0.0) / scale,
            baseline: laid.baseline / scale,
        };
        self.keep(look, scale, laid);
        Ok(measured)
    }

    // Keeps a measured layout for drawing, dropping the oldest once 32 are kept.
    fn keep(&mut self, look: &TextLook, scale: f32, laid: Laid) {
        self.laid.retain(|(kept, at, _)| !(*at == scale.to_bits() && kept == look));
        if self.laid.len() >= KEPT_LAYOUTS {
            self.laid.remove(0);
        }
        self.laid.push((look.clone(), scale.to_bits(), laid));
    }

    // Takes the kept layout for a look and scale, or lays it out afresh.
    fn kept(&mut self, look: &TextLook, scale: f32) -> Result<Laid, HRESULT> {
        match self.laid.iter().position(|(kept, at, _)| *at == scale.to_bits() && kept == look) {
            Some(at) => Ok(self.laid.remove(at).2),
            None => self.lay(look, scale),
        }
    }
}

// Adds a break opportunity after each hyphen that comes before a letter or digit.
fn after_hyphens(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut chars = text.chars().peekable();
    while let Some(char) = chars.next() {
        out.push(char);
        if char == '-' && chars.peek().is_some_and(|next| next.is_alphanumeric()) {
            out.push('\u{200B}');
        }
    }
    out
}

// ------------ Placing Lines ------------
// Centred lines are placed by DirectWrite until one is wider than its box, then drawn one band at a time.
// Too-wide lines start at the left edge and spill right, and an uncentred text is drawn only as wide as its words.

struct Line {
    top: f32,
    bottom: f32,
    width: f32,
}

struct Band {
    top: f32,
    bottom: f32,
    x: f32,
}

struct Pad {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

struct Plan {
    layout: IDWriteTextLayout,
    ink_w: f32,
    box_h: f32,
    pad: Pad,
    bands: Vec<Band>,
    dressed: Dressed,
}

// Lists each line's top, bottom and width without its trailing spaces.
fn lines(layout: &IDWriteTextLayout) -> Result<Vec<Line>, HRESULT> {
    let mut count = 0u32;
    let _ = unsafe { layout.GetLineMetrics(None, &mut count) };
    let mut metrics = vec![DWRITE_LINE_METRICS::default(); count as usize];
    unsafe { layout.GetLineMetrics(Some(&mut metrics), &mut count) }.map_err(|error| error.code())?;
    metrics.truncate(count as usize);
    let (mut found, mut start, mut top) = (Vec::with_capacity(metrics.len()), 0u32, 0.0f32);
    for line in &metrics {
        let shown = line.length.saturating_sub(line.trailingWhitespaceLength);
        let width = if shown == 0 { 0.0 } else { span(layout, start, shown)? };
        found.push(Line { top, bottom: top + line.height, width });
        start += line.length;
        top += line.height;
    }
    Ok(found)
}

// Returns the hit-test boxes of a range of text units.
pub(crate) fn hits(
    layout: &IDWriteTextLayout,
    start: u32,
    length: u32,
) -> Result<Vec<DWRITE_HIT_TEST_METRICS>, HRESULT> {
    let mut count = 0u32;
    let mut found = vec![DWRITE_HIT_TEST_METRICS::default(); 4];
    if unsafe { layout.HitTestTextRange(start, length, 0.0, 0.0, Some(&mut found), &mut count) }.is_err() {
        found = vec![DWRITE_HIT_TEST_METRICS::default(); count as usize];
        unsafe { layout.HitTestTextRange(start, length, 0.0, 0.0, Some(&mut found), &mut count) }
            .map_err(|error| error.code())?;
    }
    found.truncate(count as usize);
    Ok(found)
}

// Returns the width a range of text units covers, zero when it has no boxes.
fn span(layout: &IDWriteTextLayout, start: u32, length: u32) -> Result<f32, HRESULT> {
    let found = hits(layout, start, length)?;
    if found.is_empty() {
        return Ok(0.0);
    }
    let left = found.iter().map(|metrics| metrics.left).fold(f32::INFINITY, f32::min);
    let right = found.iter().map(|metrics| metrics.left + metrics.width).fold(f32::NEG_INFINITY, f32::max);
    Ok(right - left)
}

impl Writer {
    // Works out the bands, ink width and padding a laid text is drawn with.
    fn plan(&mut self, look: &TextLook, scale: f32) -> Result<Plan, HRESULT> {
        let laid = self.kept(look, scale)?;
        let mut lines = lines(&laid.layout)?;
        lines.truncate(laid.lines as usize);
        let spills = |line: &Line| line.width > laid.box_w + SPILL_SLACK;
        let bands = if look.centered && lines.iter().any(spills) {
            let last = lines.len().saturating_sub(1);
            lines
                .iter()
                .enumerate()
                .map(|(at, line)| Band {
                    top: if at == 0 { -OPEN_ROOM } else { line.top },
                    bottom: if at == last { OPEN_ROOM } else { line.bottom },
                    x: if spills(line) { 0.0 } else { (laid.box_w - line.width) / 2.0 },
                })
                .collect()
        } else {
            if look.centered {
                unsafe { laid.layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER) }.map_err(|error| error.code())?;
            }
            vec![Band { top: -OPEN_ROOM, bottom: OPEN_ROOM, x: 0.0 }]
        };
        let over = unsafe { laid.layout.GetOverhangMetrics() }.map_err(|error| error.code())?;
        let pad = |side: f32| side.max(0.0).ceil() as i32 + 1;
        let bottom = if laid.clamped { over.bottom.min(look.font.size * scale) } else { over.bottom };
        let inked = laid.metrics.width.max(laid.metrics.widthIncludingTrailingWhitespace);
        let ink_w = if look.centered { laid.box_w } else { laid.box_w.min(inked.max(1.0)) };
        Ok(Plan {
            pad: Pad {
                left: pad(over.left),
                top: pad(over.top),
                right: pad(over.right + laid.box_w - ink_w),
                bottom: pad(bottom),
            },
            ink_w,
            box_h: laid.box_h,
            layout: laid.layout,
            bands,
            dressed: laid.dressed,
        })
    }
}

// ------------ Drawing ------------
// One surface per text, drawn at 96 DPI so one unit is one physical pixel, in grayscale with colour fonts.
// The layout sits at the node's unrounded corner, so each baseline snaps to the pixel grid the same way.

// Draws a planned text into a drawing surface between its begin and end draw calls.
fn paint(
    surface: &CompositionDrawingSurface,
    plan: &Plan,
    (look, hovered): (&TextLook, Option<u32>),
    (width, height): (i32, i32),
    frac: (f32, f32),
) -> Result<(), HRESULT> {
    let interop: ICompositionDrawingSurfaceInterop = surface.cast().map_err(|error| error.code())?;
    let mut offset = POINT::default();
    let context: ID2D1DeviceContext = unsafe { interop.BeginDraw(None, &mut offset) }.map_err(|error| error.code())?;
    let filled = fill(&context, plan, (look, hovered), offset, (width as f32, height as f32), frac);
    let ended = unsafe { interop.EndDraw() }.map_err(|error| error.code());
    filled.and(ended)
}

// Builds a Direct2D rectangle from its four edges.
fn area(left: f32, top: f32, right: f32, bottom: f32) -> D2D_RECT_F {
    D2D_RECT_F { left, top, right, bottom }
}

// Clears the surface area and draws each band's chip fills, glyphs and underlines.
fn fill(
    context: &ID2D1DeviceContext,
    plan: &Plan,
    (look, hovered): (&TextLook, Option<u32>),
    offset: POINT,
    (width, height): (f32, f32),
    frac: (f32, f32),
) -> Result<(), HRESULT> {
    let brush = runs::brush(context, look.color)?;
    runs::ink(context, &plan.layout, look, &plan.dressed)?;
    let (left, top) = (plan.pad.left as f32 + frac.0, plan.pad.top as f32 + frac.1);
    let banded = plan.bands.len() > 1;
    unsafe {
        context.SetDpi(96.0, 96.0);
        context.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
        context.PushAxisAlignedClip(&area(0.0, 0.0, width, height), D2D1_ANTIALIAS_MODE_ALIASED);
        context.Clear(Some(&D2D1_COLOR_F::default()));
        context.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        tune(context);
        for band in &plan.bands {
            if banded {
                let clip = area(0.0, (top + band.top).max(0.0), width, (top + band.bottom).min(height));
                context.PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
            }
            let origin = Vector2 { X: left + band.x, Y: top };
            runs::behind(context, &plan.layout, look, &plan.dressed, (origin.X, origin.Y));
            context.DrawTextLayout(origin, &plan.layout, &brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
            runs::over(context, &plan.layout, (look, hovered), &plan.dressed, (origin.X, origin.Y));
            if banded {
                context.PopAxisAlignedClip();
            }
        }
        context.PopAxisAlignedClip();
    }
    Ok(())
}

// ------------ Text Geometry ------------
// One laid text a field keeps between flushes, at the field's scale and box width, and where the caret, a point, a
// character and a range fall in it. Positions are UTF-16 units of the text; rectangles are the layout's physical px.

thread_local! {
    static GEOMETRY: RefCell<Option<Writer>> = const { RefCell::new(None) };
}

// Lays out a field's text at a scale and box width, none if DirectWrite is unavailable.
pub fn layout(look: &TextLook, scale: f32, width: f32) -> Option<IDWriteTextLayout> {
    let laid = GEOMETRY.try_with(|kept| {
        let mut kept = kept.try_borrow_mut().ok()?;
        if kept.is_none() {
            *kept = Writer::open().ok();
        }
        kept.as_mut()?.lay(look, usable(scale)).ok()
    });
    let laid = laid.ok().flatten()?;
    unsafe { laid.layout.SetMaxWidth((width * usable(scale)).max(1.0)) }.ok()?;
    Some(laid.layout)
}

// Returns the one-pixel caret box before a text position.
pub fn caret_at(layout: &IDWriteTextLayout, index: usize) -> Rect {
    let found = position(layout, index);
    Rect { x: found.0, y: found.1.top, w: 1.0, h: found.1.height }
}

// Returns the text position nearest a point, after the character when the point is on its trailing half.
pub fn point_at(layout: &IDWriteTextLayout, x: f32, y: f32) -> usize {
    let (mut trailing, mut inside, mut metrics) = (BOOL(0), BOOL(0), DWRITE_HIT_TEST_METRICS::default());
    if unsafe { layout.HitTestPoint(x, y, &mut trailing, &mut inside, &mut metrics) }.is_err() {
        return 0;
    }
    let after = if trailing.as_bool() { metrics.length } else { 0 };
    (metrics.textPosition + after) as usize
}

// Returns the box of the character at a text position.
pub fn char_box(layout: &IDWriteTextLayout, index: usize) -> Rect {
    let (_, metrics) = position(layout, index);
    Rect { x: metrics.left, y: metrics.top, w: metrics.width, h: metrics.height }
}

// Returns the boxes a range of the text covers, one per line piece.
pub fn range_boxes(layout: &IDWriteTextLayout, range: Range<usize>) -> Vec<Rect> {
    let length = range.end.saturating_sub(range.start) as u32;
    let found = hits(layout, range.start as u32, length).unwrap_or_default();
    found.iter().map(|metrics| Rect { x: metrics.left, y: metrics.top, w: metrics.width, h: metrics.height }).collect()
}

// Returns where a text position sits and its hit-test box, zero when the test fails.
fn position(layout: &IDWriteTextLayout, index: usize) -> (f32, DWRITE_HIT_TEST_METRICS) {
    let (mut x, mut y, mut metrics) = (0.0f32, 0.0f32, DWRITE_HIT_TEST_METRICS::default());
    match unsafe { layout.HitTestTextPosition(index as u32, false, &mut x, &mut y, &mut metrics) } {
        Ok(()) => (x, metrics),
        Err(_) => (0.0, DWRITE_HIT_TEST_METRICS::default()),
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::DirectWrite::{
        IDWriteTextLayout4, DWRITE_FONT_AXIS_TAG_OPTICAL_SIZE, DWRITE_FONT_AXIS_TAG_WEIGHT, DWRITE_FONT_AXIS_VALUE,
    };

    use super::*;

    // ------------ Text Tests ------------
    // DirectWrite on the CPU, no device: the format cache, wrapping and spilling as the HUD's pre-wrap text does, a
    // free text's surface as wide as its words, kept spaces, newlines, the toast line per hud.css, a field's geometry.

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
}
