// ------------ Box Drawing ------------
// Draws a box on the compositor: its fill or gradient, its border whole, per side or dashed, and its own corners.
// Its shadows share one surface, outer ones with the box's shape cut out and inset ones inside its padding box.

use std::cell::RefCell;
use std::f32::consts::PI;
use std::ffi::c_void;
use std::mem::ManuallyDrop;

use windows::core::{Error, Interface, Ref, Result, GUID, HRESULT};
use windows::Graphics::{IGeometrySource2D, IGeometrySource2D_Impl};
use windows::Win32::Foundation::{E_NOTIMPL, E_POINTER, POINT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_COLOR_F, D2D1_COMPOSITE_MODE_SOURCE_OVER, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_FILL_MODE_WINDING, D2D_RECT_F, D2D_SIZE_F,
};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1GaussianBlur, ID2D1DeviceContext, ID2D1Factory, ID2D1Geometry, ID2D1Image, ID2D1Layer, ID2D1RenderTarget,
    ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ARC_SEGMENT,
    D2D1_ARC_SIZE_SMALL, D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE, D2D1_FACTORY_OPTIONS, D2D1_FACTORY_TYPE,
    D2D1_FACTORY_TYPE_MULTI_THREADED, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION, D2D1_INTERPOLATION_MODE_LINEAR,
    D2D1_LAYER_OPTIONS1_NONE, D2D1_LAYER_PARAMETERS1, D2D1_PRIMITIVE_BLEND_COPY, D2D1_PRIMITIVE_BLEND_SOURCE_OVER,
    D2D1_PROPERTY_TYPE_FLOAT, D2D1_ROUNDED_RECT, D2D1_SWEEP_DIRECTION_CLOCKWISE,
};
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::Win32::System::WinRT::Graphics::Direct2D::{IGeometrySource2DInterop, IGeometrySource2DInterop_Impl};
use windows::UI::Composition::{
    CompositionBorderMode, CompositionBrush, CompositionColorBrush, CompositionColorGradientStopCollection,
    CompositionGeometry, CompositionGradientExtendMode, CompositionMappingMode, CompositionPath,
    CompositionRoundedRectangleGeometry, CompositionSpriteShape, Compositor, ContainerVisual, ShapeVisual,
};
use windows_core::implement;
use windows_numerics::{Matrix3x2, Vector2};

use super::{both, mix, tint};
use crate::devices::Generation;
use crate::event::States;
use crate::look::{Border, BoxLook, Content, Corners, Fill, Sides};
use crate::text::Drawn;
use crate::thread::find_function;
use crate::{Color, Px};

pub(super) const CLEAR: Color = Color { r: 0, g: 0, b: 0, a: 0.0 };
const SHADOW_REACH: f32 = 3.5;
const SHADOW_MAX_SIGMA: f32 = 250.0;
const HARD: f32 = 0.0005;

// ------------ Corners And Outlines ------------
// Corners shrink together as CSS does when two would overlap, and outlines run clockwise from the top left.
// A border's outline follows only its drawn sides, inset by half the line's width on those sides.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Outline {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub radii: [f32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Step {
    Line(f32, f32),
    Arc(f32, f32, f32),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Figure {
    pub start: (f32, f32),
    pub steps: Vec<Step>,
    pub closed: bool,
}

// Returns a border's width in physical px, floored and never thinner than one pixel.
pub(crate) fn stroke(width: f32, scale: f32) -> f32 {
    (width * scale).floor().max(1.0)
}

// Returns the box's four corner radii in physical px, shrunk to fit its size.
pub(crate) fn fit(radius: &Corners, size: (i32, i32), scale: f32) -> [f32; 4] {
    let radii = [radius.tl, radius.tr, radius.br, radius.bl].map(|corner| (corner * scale).max(0.0));
    fitted(radii, size.0 as f32, size.1 as f32)
}

// Shrinks all four radii by one factor so no two corners on a side overlap, as CSS does.
pub(super) fn fitted(radii: [f32; 4], wide: f32, tall: f32) -> [f32; 4] {
    let [tl, tr, br, bl] = radii;
    let room = [(wide, tl + tr), (wide, bl + br), (tall, tl + bl), (tall, tr + br)];
    let shrink = room.iter().filter(|(_, sum)| *sum > 0.0).map(|(side, sum)| side.max(0.0) / sum).fold(1.0, f32::min);
    radii.map(|corner| corner * shrink)
}

// Tells whether all four corners have the same radius, so one rounded rectangle can draw them.
pub(super) fn even(radii: [f32; 4]) -> bool {
    radii.iter().all(|corner| (corner - radii[0]).abs() < 0.01)
}

// Lists which sides are drawn, clockwise from the top.
fn drawn_sides(sides: Sides) -> [bool; 4] {
    [sides.top, sides.right, sides.bottom, sides.left]
}

impl Outline {
    // Returns the outline of a box of this size at the origin with these corners.
    pub(crate) fn of(wide: f32, tall: f32, radii: [f32; 4]) -> Outline {
        Outline { left: 0.0, top: 0.0, right: wide, bottom: tall, radii }
    }

    // Moves the drawn sides in by half a line's width and shrinks every corner by the same.
    pub(super) fn inset(self, sides: Sides, half: f32) -> Outline {
        let [top, right, bottom, left] = drawn_sides(sides).map(|on| if on { half } else { 0.0 });
        Outline {
            left: self.left + left,
            top: self.top + top,
            right: self.right - right,
            bottom: self.bottom - bottom,
            radii: self.radii.map(|corner| (corner - half).max(0.0)),
        }
    }

    // Returns where a side's straight part begins, just past the corner before it.
    fn starts(&self, side: usize) -> (f32, f32) {
        let [tl, tr, br, bl] = self.radii;
        match side {
            0 => (self.left + tl, self.top),
            1 => (self.right, self.top + tr),
            2 => (self.right - br, self.bottom),
            _ => (self.left, self.bottom - bl),
        }
    }

    // Returns where a side's straight part ends, just before the corner after it.
    fn ends(&self, side: usize) -> (f32, f32) {
        let [tl, tr, br, bl] = self.radii;
        match side {
            0 => (self.right - tr, self.top),
            1 => (self.right, self.bottom - br),
            2 => (self.left + bl, self.bottom),
            _ => (self.left, self.top + tl),
        }
    }

    // Adds a side's line and, when asked to turn and the next corner is rounded, its quarter arc.
    fn walk(&self, steps: &mut Vec<Step>, side: usize, turn: bool) {
        let (x, y) = self.ends(side);
        steps.push(Step::Line(x, y));
        let next = (side + 1) % 4;
        if turn && self.radii[next] > 0.0 {
            let (x, y) = self.starts(next);
            steps.push(Step::Arc(x, y, self.radii[next]));
        }
    }
}

// Traces one closed figure when every side is drawn, else one open figure per run of drawn sides.
pub(crate) fn trace(outline: &Outline, sides: Sides) -> Vec<Figure> {
    let on = drawn_sides(sides);
    if on.iter().all(|drawn| *drawn) {
        let mut steps = Vec::with_capacity(8);
        for side in 0..4 {
            outline.walk(&mut steps, side, true);
        }
        return vec![Figure { start: outline.starts(0), steps, closed: true }];
    }
    let mut figures = Vec::new();
    for first in (0..4).filter(|side| on[*side] && !on[(side + 3) % 4]) {
        let (mut steps, mut side) = (Vec::new(), first);
        while on[side] {
            let next = (side + 1) % 4;
            outline.walk(&mut steps, side, on[next]);
            side = next;
        }
        figures.push(Figure { start: outline.starts(first), steps, closed: false });
    }
    figures
}

// Returns the straight distance between two points.
fn apart(from: (f32, f32), to: (f32, f32)) -> f32 {
    ((to.0 - from.0).powi(2) + (to.1 - from.1).powi(2)).sqrt()
}

// Returns a figure's length along its lines and quarter arcs, including the closing line when closed.
pub(crate) fn length(figure: &Figure) -> f32 {
    let (mut at, mut total) = (figure.start, 0.0);
    for step in &figure.steps {
        let (to, run) = match *step {
            Step::Line(x, y) => ((x, y), apart(at, (x, y))),
            Step::Arc(x, y, radius) => ((x, y), PI * radius / 2.0),
        };
        (at, total) = (to, total + run);
    }
    if figure.closed {
        total += apart(at, figure.start);
    }
    total
}

// ------------ Dashes ------------
// Chromium's dashes: three widths on and two off below a 3 px line, two on and one off from it, with the gap
// stretched or squeezed so whole dashes fit the line; a line shorter than two dashes is drawn solid.

// Returns the dash and gap for a border line, or nothing when the line is too short to dash.
pub(crate) fn dashes(length: f32, thick: f32, closed: bool) -> Option<(f32, f32)> {
    let (dash, gap) = if thick >= 3.0 { (2.0 * thick, thick) } else { (3.0 * thick, 2.0 * thick) };
    if length <= 2.0 * dash {
        return None;
    }
    let room = if closed { length } else { length + gap };
    let fewer = (room / (dash + gap)).floor();
    let gaps = |count: f32| if closed { count } else { count - 1.0 };
    let spread = |count: f32| (length - count * dash) / gaps(count);
    let (wide, narrow) = (spread(fewer), spread(fewer + 1.0));
    let chosen = if narrow <= 0.0 || (wide - gap).abs() < (narrow - gap).abs() { wide } else { narrow };
    Some((dash, chosen))
}

// ------------ Gradients ------------
// CSS gradients as compositor brushes in the box's own px. Stops never go back and are cut to the ends.
// A clear stop takes the colour of the stops beside it, so a fade to transparent never greys.

// Returns the ends of a CSS linear gradient line through the box's centre at the given angle.
pub(crate) fn line(angle: f32, wide: f32, tall: f32) -> ((f32, f32), (f32, f32)) {
    let (sin, cos) = angle.to_radians().sin_cos();
    let reach = (wide * sin).abs() + (tall * cos).abs();
    let (dx, dy) = (sin * reach / 2.0, -cos * reach / 2.0);
    let (cx, cy) = (wide / 2.0, tall / 2.0);
    ((cx - dx, cy - dy), (cx + dx, cy + dy))
}

// Returns two stop positions a hair apart, kept inside the end, for a hard colour change.
fn hard(at: f32) -> (f32, f32) {
    if at + HARD <= 1.0 {
        (at, at + HARD)
    } else {
        (at - HARD, at)
    }
}

type Stops = Vec<(f32, Color)>;

// Returns a repeating gradient line one stripe period long with hard stops between the two colours.
pub(crate) fn stripes(
    angle: f32,
    a: (f32, Color),
    b: (f32, Color),
    wide: f32,
    tall: f32,
    scale: f32,
) -> ((f32, f32), (f32, f32), Stops) {
    let ((x, y), _) = line(angle, wide, tall);
    let (sin, cos) = angle.to_radians().sin_cos();
    let whole = (a.0 + b.0).max(f32::EPSILON);
    let period = (whole * scale).max(1.0);
    let (first, second) = hard((a.0 / whole).clamp(0.0, 1.0));
    let stops = vec![(0.0, a.1), (first, a.1), (second, b.1), (1.0, b.1)];
    ((x, y), (x + sin * period, y - cos * period), stops)
}

// Returns the stops with every position raised to at least the one before it.
fn rising(stops: &[(f32, Color)]) -> Stops {
    let mut risen: Stops = Vec::with_capacity(stops.len());
    for &(at, color) in stops {
        let floor = risen.last().map_or(f32::MIN, |(last, _)| *last);
        risen.push((at.max(floor), color));
    }
    risen
}

// Returns the colour the stops give at a position, or clear when there are no stops.
fn sample(stops: &[(f32, Color)], at: f32) -> Color {
    let (Some(first), Some(last)) = (stops.first(), stops.last()) else {
        return CLEAR;
    };
    if at <= first.0 {
        return first.1;
    }
    for pair in stops.windows(2) {
        let [(from, below), (to, above)] = [pair[0], pair[1]];
        if at <= to {
            let span = to - from;
            return if span > 0.0 { mix(below, above, (at - from) / span) } else { above };
        }
    }
    last.1
}

// Gives each clear stop its neighbours' colour, split in two when they differ, so fades never grey.
fn unveiled(stops: &[(f32, Color)]) -> Stops {
    let clear = |found: Color| Color { a: 0.0, ..found };
    let hue = |color: &Color| (color.r, color.g, color.b);
    let mut shown = Vec::with_capacity(stops.len() + 2);
    for (index, &(at, color)) in stops.iter().enumerate() {
        if color.a > 0.0 {
            shown.push((at, color));
            continue;
        }
        let before = stops[..index].iter().rev().find(|(_, near)| near.a > 0.0).map(|(_, near)| *near);
        let after = stops[index + 1..].iter().find(|(_, near)| near.a > 0.0).map(|(_, near)| *near);
        match (before, after) {
            (Some(below), Some(above)) if hue(&below) != hue(&above) => {
                let (first, second) = hard(at);
                shown.extend([(first, clear(below)), (second, clear(above))]);
            }
            (Some(found), _) | (None, Some(found)) => shown.push((at, clear(found))),
            (None, None) => shown.push((at, color)),
        }
    }
    shown
}

// Returns compositor-ready stops that rise, are cut to the ends and have their clear stops recoloured.
pub(crate) fn ramp(stops: &[(f32, Color)]) -> Stops {
    let risen = rising(stops);
    let (Some(first), Some(last)) = (risen.first(), risen.last()) else {
        return Vec::new();
    };
    let mut cut = Vec::with_capacity(risen.len() + 2);
    if first.0 < 0.0 {
        cut.push((0.0, sample(&risen, 0.0)));
    }
    cut.extend(risen.iter().copied().filter(|(at, _)| (0.0..=1.0).contains(at)));
    if last.0 > 1.0 {
        cut.push((1.0, sample(&risen, 1.0)));
    }
    rising(&unveiled(&cut))
}

// Appends each stop to a compositor gradient's stop collection.
fn stopped(
    compositor: &Compositor,
    into: &CompositionColorGradientStopCollection,
    stops: &[(f32, Color)],
) -> Result<()> {
    for (at, color) in stops {
        into.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(*at, tint(*color))?)?;
    }
    Ok(())
}

// Makes a linear gradient brush in absolute px between two points, wrapping it when asked.
fn linear(
    compositor: &Compositor,
    start: (f32, f32),
    end: (f32, f32),
    stops: &[(f32, Color)],
    wrap: bool,
) -> Result<CompositionBrush> {
    let brush = compositor.CreateLinearGradientBrush()?;
    brush.SetMappingMode(CompositionMappingMode::Absolute)?;
    brush.SetStartPoint(Vector2 { X: start.0, Y: start.1 })?;
    brush.SetEndPoint(Vector2 { X: end.0, Y: end.1 })?;
    if wrap {
        brush.SetExtendMode(CompositionGradientExtendMode::Wrap)?;
    }
    stopped(compositor, &brush.ColorStops()?, stops)?;
    brush.cast()
}

// Makes the gradient brush for a fill, or nothing for no fill or a plain colour.
pub(super) fn painted(
    compositor: &Compositor,
    fill: &Fill,
    wide: f32,
    tall: f32,
    scale: f32,
) -> Result<Option<CompositionBrush>> {
    match fill {
        Fill::None | Fill::Solid(_) => Ok(None),
        Fill::Linear { angle, stops } => {
            let (start, end) = line(*angle, wide, tall);
            linear(compositor, start, end, &ramp(stops), false).map(Some)
        }
        Fill::Stripes { angle, a, b } => {
            let (start, end, stops) = stripes(*angle, *a, *b, wide, tall, scale);
            linear(compositor, start, end, &stops, true).map(Some)
        }
        Fill::Radial { at, size, stops } => {
            let brush = compositor.CreateRadialGradientBrush()?;
            brush.SetMappingMode(CompositionMappingMode::Absolute)?;
            brush.SetEllipseCenter(Vector2 { X: at.0 * wide, Y: at.1 * tall })?;
            brush.SetEllipseRadius(Vector2 { X: (size.0 * wide).max(0.01), Y: (size.1 * tall).max(0.01) })?;
            stopped(compositor, &brush.ColorStops()?, &ramp(stops))?;
            brush.cast().map(Some)
        }
    }
}

// Returns the fill's plain colour, or clear for a gradient or no fill.
pub(super) fn solid(fill: &Fill) -> Color {
    match fill {
        Fill::Solid(color) => *color,
        _ => CLEAR,
    }
}

// ------------ Traced Geometry ------------
// An outline the rounded rectangle cannot draw handed to the compositor as Direct2D path geometry, built with the
// factory the compositor offers or else with one kept here.

thread_local! {
    static FACTORY: RefCell<Option<ID2D1Factory>> = const { RefCell::new(None) };
}

#[implement(IGeometrySource2D, IGeometrySource2DInterop)]
struct Traced {
    figures: Vec<Figure>,
}

impl IGeometrySource2D_Impl for Traced_Impl {}

impl IGeometrySource2DInterop_Impl for Traced_Impl {
    // Builds the traced figures as Direct2D path geometry with the factory kept here.
    fn GetGeometry(&self) -> Result<ID2D1Geometry> {
        built(&factory()?, &self.figures)
    }

    // Builds the traced figures as Direct2D path geometry with the factory the compositor offers.
    fn TryGetGeometryUsingFactory(&self, factory: Ref<ID2D1Factory>) -> Result<ID2D1Geometry> {
        built(factory.ok()?, &self.figures)
    }
}

// Returns this thread's Direct2D factory, made from d2d1.dll on first use and kept.
fn factory() -> Result<ID2D1Factory> {
    if let Some(kept) = FACTORY.with(|kept| kept.try_borrow().ok().and_then(|kept| kept.clone())) {
        return Ok(kept);
    }
    type CreateFactory = unsafe extern "system" fn(
        D2D1_FACTORY_TYPE,
        *const GUID,
        *const D2D1_FACTORY_OPTIONS,
        *mut *mut c_void,
    ) -> HRESULT;
    let found = find_function("d2d1.dll", "D2D1CreateFactory").ok_or_else(|| Error::from_hresult(E_NOTIMPL))?;
    let create = unsafe { std::mem::transmute::<usize, CreateFactory>(found) };
    let (options, mut raw) = (D2D1_FACTORY_OPTIONS::default(), std::ptr::null_mut());
    unsafe { create(D2D1_FACTORY_TYPE_MULTI_THREADED, &ID2D1Factory::IID, &options, &mut raw) }.ok()?;
    if raw.is_null() {
        return Err(Error::from_hresult(E_POINTER));
    }
    let made = unsafe { ID2D1Factory::from_raw(raw) };
    FACTORY.with(|kept| {
        if let Ok(mut kept) = kept.try_borrow_mut() {
            *kept = Some(made.clone());
        }
    });
    Ok(made)
}

// Turns a pair of coordinates into a compositor vector.
fn point((x, y): (f32, f32)) -> Vector2 {
    Vector2 { X: x, Y: y }
}

// Builds Direct2D path geometry from figures, filling closed ones and leaving open ones hollow.
fn built(factory: &ID2D1Factory, figures: &[Figure]) -> Result<ID2D1Geometry> {
    let path = unsafe { factory.CreatePathGeometry() }?;
    let sink = unsafe { path.Open() }?;
    unsafe {
        sink.SetFillMode(D2D1_FILL_MODE_WINDING);
        for figure in figures {
            sink.BeginFigure(
                point(figure.start),
                if figure.closed { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW },
            );
            for step in &figure.steps {
                match *step {
                    Step::Line(x, y) => sink.AddLine(point((x, y))),
                    Step::Arc(x, y, radius) => sink.AddArc(&D2D1_ARC_SEGMENT {
                        point: point((x, y)),
                        size: D2D_SIZE_F { width: radius, height: radius },
                        rotationAngle: 0.0,
                        sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                        arcSize: D2D1_ARC_SIZE_SMALL,
                    }),
                }
            }
            sink.EndFigure(if figure.closed { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
        }
        sink.Close()?;
    }
    path.cast()
}

// Hands traced figures to the compositor as a path geometry.
fn traced(compositor: &Compositor, figures: Vec<Figure>) -> Result<CompositionGeometry> {
    let source: IGeometrySource2D = Traced { figures }.into();
    compositor.CreatePathGeometryWithPath(&CompositionPath::Create(&source)?)?.cast()
}

// ------------ Shapes ------------
// The kept rounded rectangles serve while the corners agree and the border runs all round, else traced paths.
// Dashes are in widths of the line, and a rounded rectangle's start where Skia starts them, atop its left side.

// Returns the box's fill shape, the kept rounded rectangle when the corners agree, else a traced path.
pub(crate) fn shaped(
    compositor: &Compositor,
    whole: &CompositionRoundedRectangleGeometry,
    wide: f32,
    tall: f32,
    radii: [f32; 4],
) -> Result<CompositionGeometry> {
    if !even(radii) {
        return traced(compositor, trace(&Outline::of(wide, tall, radii), Sides::all()));
    }
    whole.SetOffset(Vector2::default())?;
    whole.SetSize(Vector2 { X: wide, Y: tall })?;
    whole.SetCornerRadius(both(radii[0]))?;
    whole.cast()
}

pub(crate) struct Rim<'a> {
    pub inner: &'a CompositionRoundedRectangleGeometry,
    pub size: (f32, f32),
    pub radii: [f32; 4],
    pub border: Option<&'a Border>,
    pub thick: f32,
}

// Sets the border line's shape, width and dashes, with the dashes starting where Skia starts them.
pub(crate) fn rimmed(compositor: &Compositor, shape: &CompositionSpriteShape, rim: Rim) -> Result<()> {
    let ((wide, tall), thick) = (rim.size, rim.thick);
    let sides = rim.border.map_or(Sides::all(), |border| border.sides);
    let outline = Outline::of(wide, tall, rim.radii).inset(sides, thick / 2.0);
    let figures = trace(&outline, sides);
    let rounded = rim.border.is_none() || (even(rim.radii) && sides == Sides::all());
    if rounded {
        rim.inner.SetOffset(both(thick / 2.0))?;
        rim.inner.SetSize(Vector2 { X: (wide - thick).max(0.0), Y: (tall - thick).max(0.0) })?;
        rim.inner.SetCornerRadius(both(outline.radii[0]))?;
        shape.SetGeometry(rim.inner)?;
    } else {
        shape.SetGeometry(&traced(compositor, figures.clone())?)?;
    }
    shape.SetStrokeThickness(thick)?;
    let pattern = shape.StrokeDashArray()?;
    pattern.Clear()?;
    let dashed = rim.border.is_some_and(|border| border.dashed);
    let mut phase = 0.0;
    if let (true, Some(first)) = (dashed, figures.first()) {
        if let Some((dash, gap)) = dashes(length(first), thick, first.closed) {
            pattern.Append(dash / thick)?;
            pattern.Append(gap / thick)?;
            if rounded {
                let r = outline.radii[0];
                phase = PI / 2.0 * r / thick;
            }
        }
    }
    shape.SetStrokeDashOffset(phase)
}

// ------------ The Body ------------
// A box on the compositor: one shape visual holding its fill and its border line, the plain colours the state looks
// lerp, and the two rounded rectangles the edge springs move.

pub(super) struct Body {
    pub(super) visual: ShapeVisual,
    pub(super) whole: CompositionRoundedRectangleGeometry,
    pub(super) inner: CompositionRoundedRectangleGeometry,
    filled: CompositionSpriteShape,
    rim: CompositionSpriteShape,
    pub(super) fill: CompositionColorBrush,
    pub(super) line: CompositionColorBrush,
    pub(super) thick: f32,
    pub(super) colors: (Color, Color),
}

impl Body {
    // Makes the box's shape visual with its fill and border shapes, at the bottom of its home.
    pub(super) fn new(compositor: &Compositor, home: &ContainerVisual) -> Result<Body> {
        let visual = compositor.CreateShapeVisual()?;
        visual.SetBorderMode(CompositionBorderMode::Soft)?;
        let whole = compositor.CreateRoundedRectangleGeometry()?;
        let inner = compositor.CreateRoundedRectangleGeometry()?;
        let (fill, line) = (compositor.CreateColorBrush()?, compositor.CreateColorBrush()?);
        let filled = compositor.CreateSpriteShapeWithGeometry(&whole)?;
        filled.SetFillBrush(&fill)?;
        let rim = compositor.CreateSpriteShapeWithGeometry(&inner)?;
        rim.SetStrokeBrush(&line)?;
        let shapes = visual.Shapes()?;
        shapes.Append(&filled)?;
        shapes.Append(&rim)?;
        home.Children()?.InsertAtBottom(&visual)?;
        Ok(Body { visual, whole, inner, filled, rim, fill, line, thick: 1.0, colors: (CLEAR, CLEAR) })
    }

    // Fits the box's fill, gradient and border line to its look at this size and scale.
    pub(super) fn dress(
        &mut self,
        compositor: &Compositor,
        look: &BoxLook,
        size: (i32, i32),
        scale: f32,
    ) -> Result<()> {
        let (wide, tall) = (size.0 as f32, size.1 as f32);
        let radii = fit(&look.radius, size, scale);
        (self.thick, self.colors.1) = match look.border {
            Some(border) => (stroke(border.width, scale), border.color),
            None => (1.0, CLEAR),
        };
        self.colors.0 = solid(&look.fill);
        self.visual.SetSize(Vector2 { X: wide, Y: tall })?;
        self.filled.SetGeometry(&shaped(compositor, &self.whole, wide, tall, radii)?)?;
        match painted(compositor, &look.fill, wide, tall, scale)? {
            Some(brush) => self.filled.SetFillBrush(&brush)?,
            None => self.filled.SetFillBrush(&self.fill)?,
        }
        let rim =
            Rim { inner: &self.inner, size: (wide, tall), radii, border: look.border.as_ref(), thick: self.thick };
        rimmed(compositor, &self.rim, rim)
    }
}

// ------------ State Looks ------------
// A box's fill and border colours and a text's alpha at rest, hovered and pressed, and the press scale.

pub(super) struct Looks {
    pub(super) fill: [Color; 3],
    pub(super) line: [Color; 3],
    pub(super) ink: [f32; 3],
    pub(super) press: f32,
}

impl Looks {
    // Collects the box's fill, border and text alpha at rest, hovered and pressed, and its press scale.
    pub(super) fn of(content: &Content, states: &States) -> Looks {
        let colors = |content: Option<&Content>| match content {
            Some(Content::Box(look)) => Some((solid(&look.fill), look.border.map_or(CLEAR, |border| border.color))),
            _ => None,
        };
        let alpha = |content: Option<&Content>| match content {
            Some(Content::Text(look)) => Some(look.color.a),
            _ => None,
        };
        let (rest, base) = (colors(Some(content)).unwrap_or((CLEAR, CLEAR)), alpha(Some(content)).unwrap_or(1.0));
        let (hover, press) = (states.hover.as_ref(), states.press.as_ref());
        let ratio = |found: Option<f32>| {
            if base > 0.0 {
                found.unwrap_or(base) / base
            } else {
                1.0
            }
        };
        let (lit, held) = (colors(hover).unwrap_or(rest), colors(press).or(colors(hover)).unwrap_or(rest));
        Looks {
            fill: [rest.0, lit.0, held.0],
            line: [rest.1, lit.1, held.1],
            ink: [1.0, ratio(alpha(hover)), ratio(alpha(press).or(alpha(hover)))],
            press: states.press_scale.unwrap_or(1.0),
        }
    }
}

// ------------ The Shadow Pen ------------
// All of a box's shadows go into one surface laid over its fill, in CSS order with the first on top.
// Outer shadows have the box's own shape cut out, and inset ones show only inside the padding box.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Shadowed {
    pub(super) shape: Outline,
    pub(super) sigma: f32,
    pub(super) color: Color,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Shade {
    pub(super) area: Px,
    pub(super) casts: Vec<Shadowed>,
    pub(super) hole: Outline,
    pub(super) insets: Vec<Shadowed>,
    pub(super) inside: Outline,
}

// Returns the outline shifted so the given point becomes its origin.
fn moved(outline: Outline, x: f32, y: f32) -> Outline {
    let (left, top, right, bottom) = (outline.left - x, outline.top - y, outline.right - x, outline.bottom - y);
    Outline { left, top, right, bottom, ..outline }
}

// Works out the shadow surface's area and each shadow's shape and blur, or nothing without shadows.
pub(super) fn shade(size: (i32, i32), look: &BoxLook, scale: f32) -> Option<Shade> {
    if look.shadows.is_empty() {
        return None;
    }
    let (wide, tall) = (size.0 as f32, size.1 as f32);
    let radii = fit(&look.radius, size, scale);
    let sigma_of = |blur: f32| (blur.max(0.0) * scale / 2.0).min(SHADOW_MAX_SIGMA);
    let mut bounds: Option<(f32, f32, f32, f32)> = None;
    let mut reach = |left: f32, top: f32, right: f32, bottom: f32, sigma: f32| {
        let far = (SHADOW_REACH * sigma).ceil();
        let (l, t, r, b) = bounds.unwrap_or((f32::MAX, f32::MAX, f32::MIN, f32::MIN));
        bounds = Some((l.min(left - far), t.min(top - far), r.max(right + far), b.max(bottom + far)));
    };
    let mut casts = Vec::new();
    for shadow in look.shadows.iter().rev().filter(|shadow| !shadow.inset) {
        let grow = shadow.spread * scale;
        let (left, top) = (shadow.dx * scale - grow, shadow.dy * scale - grow);
        let (right, bottom) = (left + wide + 2.0 * grow, top + tall + 2.0 * grow);
        if right <= left || bottom <= top {
            continue;
        }
        let sigma = sigma_of(shadow.blur);
        reach(left, top, right, bottom, sigma);
        let grown = radii.map(|corner| if corner > 0.0 { (corner + grow).max(0.0) } else { 0.0 });
        let shape = Outline { left, top, right, bottom, radii: fitted(grown, right - left, bottom - top) };
        casts.push(Shadowed { shape, sigma, color: shadow.color });
    }
    let whole = Outline::of(wide, tall, radii);
    let inside = match look.border {
        Some(border) => whole.inset(border.sides, stroke(border.width, scale)),
        None => whole,
    };
    let mut insets = Vec::new();
    for shadow in look.shadows.iter().rev().filter(|shadow| shadow.inset) {
        let (grow, dx, dy) = (shadow.spread * scale, shadow.dx * scale, shadow.dy * scale);
        let sigma = sigma_of(shadow.blur);
        reach(0.0, 0.0, wide, tall, sigma);
        let shape = Outline {
            left: inside.left + dx + grow,
            top: inside.top + dy + grow,
            right: inside.right + dx - grow,
            bottom: inside.bottom + dy - grow,
            radii: inside.radii.map(|corner| (corner - grow).max(0.0)),
        };
        insets.push(Shadowed { shape, sigma, color: shadow.color });
    }
    let area = match bounds {
        Some((left, top, right, bottom)) => {
            let (x, y) = (left.floor() as i32, top.floor() as i32);
            Px { x, y, w: right.ceil() as i32 - x, h: bottom.ceil() as i32 - y }
        }
        None => Px::default(),
    };
    let (x, y) = (area.x as f32, area.y as f32);
    let shift = |shadowed: Shadowed| Shadowed { shape: moved(shadowed.shape, x, y), ..shadowed };
    Some(Shade {
        area,
        casts: casts.into_iter().map(shift).collect(),
        hole: moved(whole, x, y),
        insets: insets.into_iter().map(shift).collect(),
        inside: moved(inside, x, y),
    })
}

// Draws a box's shadows into its surface and says where it sits, or nothing when there is none to draw.
pub(super) fn shadow(
    generation: &mut Generation,
    key: u64,
    look: &BoxLook,
    size: (i32, i32),
    scale: f32,
) -> std::result::Result<Option<Drawn>, HRESULT> {
    let Some(shade) = shade(size, look, scale) else {
        return Ok(None);
    };
    if shade.area.w <= 0 || shade.area.h <= 0 {
        return Ok(None);
    }
    let surface = generation.surface(key, shade.area.w, shade.area.h)?;
    let interop: ICompositionDrawingSurfaceInterop = surface.cast().map_err(|error| error.code())?;
    let mut offset = POINT::default();
    let context: ID2D1DeviceContext = unsafe { interop.BeginDraw(None, &mut offset) }.map_err(|error| error.code())?;
    let filled = cast(&context, &shade, offset).map_err(|error| error.code());
    let ended = unsafe { interop.EndDraw() }.map_err(|error| error.code());
    filled.and(ended)?;
    Ok(Some(Drawn { surface, left: shade.area.x, top: shade.area.y, width: shade.area.w, height: shade.area.h }))
}

// Returns an outline's bounds as a Direct2D rectangle.
fn rect_of(outline: &Outline) -> D2D_RECT_F {
    D2D_RECT_F { left: outline.left, top: outline.top, right: outline.right, bottom: outline.bottom }
}

// Returns an outline as Direct2D geometry, a plain rounded rectangle when the corners agree.
fn geometry(factory: &ID2D1Factory, outline: &Outline) -> Result<ID2D1Geometry> {
    if !even(outline.radii) {
        return built(factory, &trace(outline, Sides::all()));
    }
    let (rect, bend) = (rect_of(outline), outline.radii[0]);
    unsafe { factory.CreateRoundedRectangleGeometry(&D2D1_ROUNDED_RECT { rect, radiusX: bend, radiusY: bend }) }?.cast()
}

// Fills an outline with a brush, doing nothing when it has no area.
fn fill(target: &ID2D1RenderTarget, outline: &Outline, brush: &ID2D1SolidColorBrush) -> Result<()> {
    if outline.right <= outline.left || outline.bottom <= outline.top {
        return Ok(());
    }
    if even(outline.radii) {
        let (rect, bend) = (rect_of(outline), outline.radii[0]);
        unsafe { target.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: bend, radiusY: bend }, brush) };
        return Ok(());
    }
    let geometry = built(&unsafe { target.GetFactory() }?, &trace(outline, Sides::all()))?;
    unsafe { target.FillGeometry(&geometry, brush, None) };
    Ok(())
}

// Turns a colour into a Direct2D colour.
fn ink_of(color: Color) -> D2D1_COLOR_F {
    let channel = |value: u8| f32::from(value) / 255.0;
    D2D1_COLOR_F { r: channel(color.r), g: channel(color.g), b: channel(color.b), a: color.a }
}

// Draws one shadow's shape apart and returns it blurred, an inset one as everything outside its hole.
fn blurred(context: &ID2D1DeviceContext, size: D2D_SIZE_F, one: &Shadowed, inset: bool) -> Result<ID2D1Image> {
    let clear = D2D1_COLOR_F::default();
    unsafe {
        let options = D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE;
        let apart = context.CreateCompatibleRenderTarget(Some(&size), None, None, options)?;
        let brush = apart.CreateSolidColorBrush(&ink_of(one.color), None)?;
        let nothing = apart.CreateSolidColorBrush(&clear, None)?;
        let pen: ID2D1DeviceContext = apart.cast()?;
        apart.BeginDraw();
        let drawn = if inset {
            apart.Clear(Some(&ink_of(one.color)));
            pen.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            let cut = fill(&apart, &one.shape, &nothing);
            pen.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
            cut
        } else {
            apart.Clear(Some(&clear));
            fill(&apart, &one.shape, &brush)
        };
        apart.EndDraw(None, None)?;
        drawn?;
        let blur = context.CreateEffect(&CLSID_D2D1GaussianBlur)?;
        blur.SetInput(0, &apart.GetBitmap()?, true);
        let sigma = one.sigma.to_ne_bytes();
        blur.SetValue(D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32, D2D1_PROPERTY_TYPE_FLOAT, &sigma)?;
        blur.GetOutput()
    }
}

// Draws an image over what the context already holds.
fn laid(context: &ID2D1DeviceContext, image: &ID2D1Image) {
    unsafe { context.DrawImage(image, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER) };
}

// Draws the inset shadows clipped to the padding box.
fn inside(context: &ID2D1DeviceContext, shade: &Shade, whole: D2D_RECT_F, size: D2D_SIZE_F) -> Result<()> {
    let mask = geometry(&unsafe { context.GetFactory() }?, &shade.inside)?;
    let layer = D2D1_LAYER_PARAMETERS1 {
        contentBounds: whole,
        geometricMask: ManuallyDrop::new(Some(mask)),
        maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
        maskTransform: Matrix3x2::identity(),
        opacity: 1.0,
        opacityBrush: ManuallyDrop::new(None),
        layerOptions: D2D1_LAYER_OPTIONS1_NONE,
    };
    unsafe { context.PushLayer(&layer, None::<&ID2D1Layer>) };
    let drawn = shade.insets.iter().try_for_each(|one| {
        let image = blurred(context, size, one, true)?;
        laid(context, &image);
        Ok(())
    });
    unsafe { context.PopLayer() };
    drop(ManuallyDrop::into_inner(layer.geometricMask));
    drawn
}

// Clears the shadow surface, draws the outer shadows with the box cut out, then the inset ones.
pub(super) fn cast(context: &ID2D1DeviceContext, shade: &Shade, offset: POINT) -> Result<()> {
    let (width, height) = (shade.area.w as f32, shade.area.h as f32);
    let whole = D2D_RECT_F { left: 0.0, top: 0.0, right: width, bottom: height };
    let (size, clear) = (D2D_SIZE_F { width, height }, D2D1_COLOR_F::default());
    unsafe {
        context.SetDpi(96.0, 96.0);
        context.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
        context.PushAxisAlignedClip(&whole, D2D1_ANTIALIAS_MODE_ALIASED);
        context.Clear(Some(&clear));
    }
    let drawn = (|| -> Result<()> {
        for one in &shade.casts {
            laid(context, &blurred(context, size, one, false)?);
        }
        if !shade.casts.is_empty() {
            let nothing = unsafe { context.CreateSolidColorBrush(&clear, None) }?;
            unsafe { context.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY) };
            let cut = fill(context, &shade.hole, &nothing);
            unsafe { context.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER) };
            cut?;
        }
        if shade.insets.is_empty() {
            return Ok(());
        }
        inside(context, shade, whole, size)
    })();
    unsafe { context.PopAxisAlignedClip() };
    drawn
}
