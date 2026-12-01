// ------------ Paths ------------
// Vector shapes: icons and SVG path data stroked or filled at physical size, and the lines and areas of charts.

use std::cell::RefMut;
use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use windows::UI::Composition::{
    CompositionDrawingSurface, CompositionStretch, CompositionSurfaceBrush, ICompositionSurface, SpriteVisual, Visual,
};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN,
    D2D1_FILL_MODE_WINDING, D2D1_GRADIENT_STOP, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Brush, ID2D1DeviceContext, ID2D1Factory, ID2D1PathGeometry, ID2D1StrokeStyle, D2D1_ANTIALIAS_MODE_ALIASED,
    D2D1_BUFFER_PRECISION_8BPC_UNORM, D2D1_CAP_STYLE_FLAT, D2D1_CAP_STYLE_ROUND,
    D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED, D2D1_COLOR_SPACE_SRGB, D2D1_DASH_STYLE_SOLID, D2D1_EXTEND_MODE_CLAMP,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_LINE_JOIN_MITER_OR_BEVEL, D2D1_LINE_JOIN_ROUND,
    D2D1_STROKE_STYLE_PROPERTIES,
};
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::core::{Interface, Result};
use windows_numerics::{Matrix3x2, Vector2, Vector3};

use crate::compose::Compose;
use crate::devices::{Devices, Generation, Health};
use crate::look::{Content, Fill};
use crate::scene::{NodeId, Property};
use crate::spring::Motion;
use crate::{Color, Rect};

const MITER_LIMIT: f32 = 4.0;
const MADE: u64 = crate::devices::HANDED_KEY;

#[derive(Clone, Debug, PartialEq)]
pub struct PathLook {
    pub shape: Shape,
    pub view: (f32, f32),
    pub stroke: Option<(f32, Color)>,
    pub fill: Option<Fill>,
    pub round: bool,
    pub fixed_stroke: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Icon(&'static [&'static str]),
    Data(String),
    Line { points: Vec<(f32, f32)>, area: Option<Fill> },
}

// ------------ Path Data ------------
// SVG path data read into absolute moves, lines, cubic curves and closes: every command in both forms, implicit
// repeats, the compact number and flag forms, quadratics raised to cubics, and reading stopped at the first error.

type P = (f32, f32);

#[derive(Clone, Copy, Debug, PartialEq)]
enum Segment {
    Move(P),
    Line(P),
    Cubic(P, P, P),
    Close,
}

struct Reader<'a> {
    text: &'a [u8],
    at: usize,
}

impl Reader<'_> {
    // Skips the white space and commas between path data tokens.
    fn skip(&mut self) {
        while matches!(self.text.get(self.at), Some(b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b',')) {
            self.at += 1;
        }
    }

    // Tells whether only white space is left in the path data.
    fn ended(&mut self) -> bool {
        self.skip();
        self.at >= self.text.len()
    }

    // Reads a command letter, or nothing when the next token is not a letter.
    fn letter(&mut self) -> Option<u8> {
        self.skip();
        let found = *self.text.get(self.at)?;
        if !found.is_ascii_alphabetic() {
            return None;
        }
        self.at += 1;
        Some(found)
    }

    // Reads a run of digits and tells whether there was at least one.
    fn digits(&mut self) -> bool {
        let from = self.at;
        while self.text.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        self.at > from
    }

    // Reads a number in any SVG form, compact and with exponents, or nothing when none is there.
    fn number(&mut self) -> Option<f32> {
        self.skip();
        let from = self.at;
        if matches!(self.text.get(self.at), Some(b'+' | b'-')) {
            self.at += 1;
        }
        let whole = self.digits();
        let part = self.text.get(self.at) == Some(&b'.') && {
            self.at += 1;
            self.digits()
        };
        if !whole && !part {
            self.at = from;
            return None;
        }
        if matches!(self.text.get(self.at), Some(b'e' | b'E')) {
            let mark = self.at;
            self.at += 1;
            if matches!(self.text.get(self.at), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if !self.digits() {
                self.at = mark;
            }
        }
        std::str::from_utf8(&self.text[from..self.at]).ok()?.parse().ok()
    }

    // Reads an x and y pair of numbers.
    fn pair(&mut self) -> Option<P> {
        Some((self.number()?, self.number()?))
    }

    // Reads an arc flag written as a single 0 or 1, even when packed against the next number.
    fn flag(&mut self) -> Option<bool> {
        self.skip();
        let found = match self.text.get(self.at)? {
            b'0' => false,
            b'1' => true,
            _ => return None,
        };
        self.at += 1;
        Some(found)
    }
}

#[derive(Clone, Copy, Default)]
enum Reflect {
    #[default]
    None,
    Cubic(P),
    Quad(P),
}

#[derive(Default)]
struct Pen {
    out: Vec<Segment>,
    at: P,
    start: P,
    open: bool,
    reflect: Reflect,
}

// Returns a control point reflected about the current point, as smooth curves need.
fn mirrored(about: P, point: P) -> P {
    (2.0 * about.0 - point.0, 2.0 * about.1 - point.1)
}

// Returns the command an implicit repeat stands for, so extra pairs after a move are lines.
fn repeated(command: u8) -> u8 {
    match command {
        b'M' => b'L',
        b'm' => b'l',
        other => other,
    }
}

impl Pen {
    // Opens a figure at the current point when none is open, as drawing after a close needs.
    fn begin(&mut self) {
        if !self.open {
            self.out.push(Segment::Move(self.at));
            self.open = true;
        }
    }

    // Adds a straight line to a point.
    fn line(&mut self, to: P) {
        self.begin();
        self.out.push(Segment::Line(to));
        (self.at, self.reflect) = (to, Reflect::None);
    }

    // Adds a cubic curve and remembers its second control point for a smooth curve after it.
    fn cubic(&mut self, one: P, two: P, to: P) {
        self.begin();
        self.out.push(Segment::Cubic(one, two, to));
        (self.at, self.reflect) = (to, Reflect::Cubic(two));
    }

    // Adds a quadratic curve raised to a cubic and remembers its control point for a smooth one after it.
    fn quad(&mut self, control: P, to: P) {
        let from = self.at;
        let raise = |end: P| (end.0 + 2.0 / 3.0 * (control.0 - end.0), end.1 + 2.0 / 3.0 * (control.1 - end.1));
        self.cubic(raise(from), raise(to), to);
        self.reflect = Reflect::Quad(control);
    }

    // Reads one command's numbers and adds its segments, telling whether the data was well formed.
    fn step(&mut self, reader: &mut Reader, command: u8) -> bool {
        let origin = if command.is_ascii_lowercase() { self.at } else { (0.0, 0.0) };
        let point = |reader: &mut Reader| reader.pair().map(|(x, y)| (origin.0 + x, origin.1 + y));
        match command.to_ascii_uppercase() {
            b'M' => {
                let Some(to) = point(reader) else {
                    return false;
                };
                self.out.push(Segment::Move(to));
                (self.at, self.start, self.open, self.reflect) = (to, to, true, Reflect::None);
            }
            b'L' => match point(reader) {
                Some(to) => self.line(to),
                None => return false,
            },
            b'H' => match reader.number() {
                Some(x) => self.line((origin.0 + x, self.at.1)),
                None => return false,
            },
            b'V' => match reader.number() {
                Some(y) => self.line((self.at.0, origin.1 + y)),
                None => return false,
            },
            b'C' => {
                let (Some(one), Some(two), Some(to)) = (point(reader), point(reader), point(reader)) else {
                    return false;
                };
                self.cubic(one, two, to);
            }
            b'S' => {
                let (Some(two), Some(to)) = (point(reader), point(reader)) else {
                    return false;
                };
                let one = match self.reflect {
                    Reflect::Cubic(last) => mirrored(self.at, last),
                    _ => self.at,
                };
                self.cubic(one, two, to);
            }
            b'Q' => {
                let (Some(control), Some(to)) = (point(reader), point(reader)) else {
                    return false;
                };
                self.quad(control, to);
            }
            b'T' => {
                let Some(to) = point(reader) else {
                    return false;
                };
                let control = match self.reflect {
                    Reflect::Quad(last) => mirrored(self.at, last),
                    _ => self.at,
                };
                self.quad(control, to);
            }
            b'A' => {
                let radii = reader.pair();
                let turn = reader.number();
                let (large, sweep) = (reader.flag(), reader.flag());
                let (Some(radii), Some(turn), Some(large), Some(sweep), Some(to)) =
                    (radii, turn, large, sweep, point(reader))
                else {
                    return false;
                };
                let from = self.at;
                if from != to {
                    self.begin();
                    self.out.extend(arc(from, radii, turn, large, sweep, to));
                }
                (self.at, self.reflect) = (to, Reflect::None);
            }
            b'Z' => {
                if self.open {
                    self.out.push(Segment::Close);
                }
                (self.at, self.open, self.reflect) = (self.start, false, Reflect::None);
            }
            _ => return false,
        }
        true
    }
}

// Reads SVG path data into absolute segments, stopping at the first error with what was read so far.
fn parse(data: &str) -> Vec<Segment> {
    let mut reader = Reader { text: data.as_bytes(), at: 0 };
    let mut pen = Pen::default();
    let mut last: Option<u8> = None;
    let mut first = true;
    while !reader.ended() {
        let command = match (reader.letter(), last) {
            (Some(letter), _) => letter,
            (None, Some(b'Z' | b'z')) | (None, None) => break,
            (None, Some(previous)) => repeated(previous),
        };
        if first && !matches!(command, b'M' | b'm') {
            break;
        }
        if !pen.step(&mut reader, command) {
            break;
        }
        (first, last) = (false, Some(command));
    }
    pen.out
}

// ------------ Arcs ------------
// An elliptical arc from its endpoint form to its centre form (radii grown when too small), then cut into cubic
// curves of at most a quarter turn each, the last one ending exactly on the arc's end.

// Returns the signed angle from one vector to another.
fn turned(u: (f64, f64), v: (f64, f64)) -> f64 {
    (u.0 * v.1 - u.1 * v.0).atan2(u.0 * v.0 + u.1 * v.1)
}

// Turns an elliptical arc into cubic curves of at most a quarter turn, growing radii that are too small.
fn arc(from: P, radii: P, turn: f32, large: bool, sweep: bool, to: P) -> Vec<Segment> {
    let (mut rx, mut ry) = (f64::from(radii.0).abs(), f64::from(radii.1).abs());
    if rx == 0.0 || ry == 0.0 {
        return vec![Segment::Line(to)];
    }
    let (sin, cos) = f64::from(turn).to_radians().sin_cos();
    let (x0, y0, x1, y1) = (f64::from(from.0), f64::from(from.1), f64::from(to.0), f64::from(to.1));
    let (hx, hy) = ((x0 - x1) / 2.0, (y0 - y1) / 2.0);
    let (xp, yp) = (cos * hx + sin * hy, -sin * hx + cos * hy);
    let grow = (xp * xp) / (rx * rx) + (yp * yp) / (ry * ry);
    if grow > 1.0 {
        (rx, ry) = (rx * grow.sqrt(), ry * grow.sqrt());
    }
    let (rx2, ry2, xp2, yp2) = (rx * rx, ry * ry, xp * xp, yp * yp);
    let below = rx2 * yp2 + ry2 * xp2;
    let ratio = if below > 0.0 { ((rx2 * ry2 - below) / below).max(0.0).sqrt() } else { 0.0 };
    let sign = if large == sweep { -1.0 } else { 1.0 };
    let (cxp, cyp) = (sign * ratio * rx * yp / ry, -sign * ratio * ry * xp / rx);
    let (cx, cy) = (cos * cxp - sin * cyp + (x0 + x1) / 2.0, sin * cxp + cos * cyp + (y0 + y1) / 2.0);
    let start = turned((1.0, 0.0), ((xp - cxp) / rx, (yp - cyp) / ry));
    let mut span = turned(((xp - cxp) / rx, (yp - cyp) / ry), ((-xp - cxp) / rx, (-yp - cyp) / ry));
    if !sweep && span > 0.0 {
        span -= std::f64::consts::TAU;
    } else if sweep && span < 0.0 {
        span += std::f64::consts::TAU;
    }
    let count = (span.abs() / std::f64::consts::FRAC_PI_2 - 1e-9).ceil().max(1.0) as usize;
    let step = span / count as f64;
    let k = 4.0 / 3.0 * (step / 4.0).tan();
    let on = |t: f64| {
        let (s, c) = t.sin_cos();
        (cx + rx * c * cos - ry * s * sin, cy + rx * c * sin + ry * s * cos)
    };
    let along = |t: f64| {
        let (s, c) = t.sin_cos();
        (-rx * s * cos - ry * c * sin, -rx * s * sin + ry * c * cos)
    };
    let small = |p: (f64, f64)| (p.0 as f32, p.1 as f32);
    (0..count)
        .map(|index| {
            let (a, b) = (start + step * index as f64, start + step * (index + 1) as f64);
            let (pa, pb, da, db) = (on(a), on(b), along(a), along(b));
            let one = (pa.0 + k * da.0, pa.1 + k * da.1);
            let two = (pb.0 - k * db.0, pb.1 - k * db.1);
            let end = if index + 1 == count { to } else { small(pb) };
            Segment::Cubic(small(one), small(two), end)
        })
        .collect()
}

// ------------ Placing ------------
// The view box onto the node's physical box: stretched for charts (their stroke stays CSS px times the scale),
// fitted and centred otherwise (the stroke grows with the view, as Lucide's does), inside a margin the stroke needs.

#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    sx: f32,
    sy: f32,
    dx: f32,
    dy: f32,
    stroke: f32,
    pad: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    shape: u64,
    place: [u32; 4],
}

// Works out how the view box maps onto the node's physical box and the margin the stroke needs.
fn place(look: &PathLook, size: (i32, i32), scale: f32) -> Place {
    let wide = if look.view.0 > 0.0 { look.view.0 } else { 1.0 };
    let tall = if look.view.1 > 0.0 { look.view.1 } else { 1.0 };
    let (w, h) = (size.0.max(0) as f32, size.1.max(0) as f32);
    let width = look.stroke.map_or(0.0, |(width, _)| width.max(0.0));
    let (sx, sy, stroke) = match look.fixed_stroke {
        true => (w / wide, h / tall, width * scale),
        false => {
            let fit = (w / wide).min(h / tall);
            (fit, fit, width * fit)
        }
    };
    let reach = if look.round { 0.5 } else { MITER_LIMIT / 2.0 };
    let pad = (stroke * reach).ceil() as i32 + 1;
    let (dx, dy) = (pad as f32 + (w - wide * sx) / 2.0, pad as f32 + (h - tall * sy) / 2.0);
    Place { sx, sy, dx, dy, stroke, pad }
}

impl Place {
    // Maps a view box point to the drawing surface.
    fn at(&self, point: P) -> Vector2 {
        Vector2 { X: self.dx + point.0 * self.sx, Y: self.dy + point.1 * self.sy }
    }

    // Returns the scale and offset as bits for the geometry cache key.
    fn bits(&self) -> [u32; 4] {
        [self.sx.to_bits(), self.sy.to_bits(), self.dx.to_bits(), self.dy.to_bits()]
    }
}

// Returns a hash of the shape and its view box, used to find what was already read.
fn shape_key(shape: &Shape, view: (f32, f32)) -> u64 {
    let mut hasher = DefaultHasher::new();
    match shape {
        Shape::Icon(parts) => (0u8, parts).hash(&mut hasher),
        Shape::Data(data) => (1u8, data).hash(&mut hasher),
        Shape::Line { points, area } => {
            (2u8, area.is_some(), points.len()).hash(&mut hasher);
            for (x, y) in points {
                (x.to_bits(), y.to_bits()).hash(&mut hasher);
            }
        }
    }
    (view.0.to_bits(), view.1.to_bits()).hash(&mut hasher);
    hasher.finish()
}

// Returns the geometry cache key for a look at a placing.
fn key(look: &PathLook, place: &Place) -> Key {
    Key { shape: shape_key(&look.shape, look.view), place: place.bits() }
}

// Returns the start and end points of a linear gradient at an angle across a shape's bounds.
fn ends(bounds: D2D_RECT_F, angle: f32) -> (Vector2, Vector2) {
    let (sin, cos) = angle.to_radians().sin_cos();
    let (w, h) = (bounds.right - bounds.left, bounds.bottom - bounds.top);
    let half = (w * sin.abs() + h * cos.abs()) / 2.0;
    let (cx, cy) = ((bounds.left + bounds.right) / 2.0, (bounds.top + bounds.bottom) / 2.0);
    (Vector2 { X: cx - sin * half, Y: cy + cos * half }, Vector2 { X: cx + sin * half, Y: cy - cos * half })
}

// ------------ Shapes ------------
// What a shape is once read: one figure list per path element (an icon has several), and for a chart line the
// area under it down to the view's floor. Read once per shape and kept while a node shows it.

struct Parsed {
    shape: Shape,
    view: (f32, f32),
    elements: Vec<Vec<Segment>>,
    area: Option<Vec<Segment>>,
}

impl Parsed {
    // Reads a shape into its figure lists, and for a chart line the area under it down to the view's floor.
    fn of(shape: &Shape, view: (f32, f32)) -> Parsed {
        let (elements, area) = match shape {
            Shape::Icon(parts) => (parts.iter().map(|data| parse(data)).collect(), None),
            Shape::Data(data) => (vec![parse(data)], None),
            Shape::Line { points, area } => match (points.first(), points.last()) {
                (Some(&first), Some(&last)) if points.len() > 1 => {
                    let mut line = vec![Segment::Move(first)];
                    line.extend(points[1..].iter().map(|point| Segment::Line(*point)));
                    let under = area.as_ref().map(|_| {
                        let floor = [(last.0, view.1), (first.0, view.1)].map(Segment::Line);
                        line.iter().copied().chain(floor).chain([Segment::Close]).collect()
                    });
                    (vec![line], under)
                }
                _ => (Vec::new(), None),
            },
        };
        Parsed { shape: shape.clone(), view, elements, area }
    }
}

// Builds a Direct2D geometry from segments placed onto the surface.
fn geometry(factory: &ID2D1Factory, segments: &[Segment], place: &Place) -> Result<ID2D1PathGeometry> {
    unsafe {
        let made = factory.CreatePathGeometry()?;
        let sink = made.Open()?;
        sink.SetFillMode(D2D1_FILL_MODE_WINDING);
        let mut open = false;
        for segment in segments {
            match *segment {
                Segment::Move(to) => {
                    if open {
                        sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    }
                    sink.BeginFigure(place.at(to), D2D1_FIGURE_BEGIN_FILLED);
                    open = true;
                }
                Segment::Line(to) if open => sink.AddLine(place.at(to)),
                Segment::Cubic(one, two, to) if open => {
                    let curve =
                        D2D1_BEZIER_SEGMENT { point1: place.at(one), point2: place.at(two), point3: place.at(to) };
                    sink.AddBezier(&curve);
                }
                Segment::Close if open => {
                    sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                    open = false;
                }
                Segment::Line(_) | Segment::Cubic(..) | Segment::Close => {}
            }
        }
        if open {
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
        }
        sink.Close()?;
        Ok(made)
    }
}

// ------------ Kept Per Window ------------
// What this file keeps in a canvas: each path node's sprite, look and surface, the shapes read, and the geometry
// built per shape and placing. A shape or geometry no node holds any more is let go.

struct Built {
    parsed: Rc<Parsed>,
    key: Key,
    factory: usize,
    elements: Vec<ID2D1PathGeometry>,
    area: Option<ID2D1PathGeometry>,
}

impl Built {
    // Tells whether built geometry still matches the look, placing and factory.
    fn fits(&self, key: Key, factory: usize, look: &PathLook) -> bool {
        self.key == key && self.factory == factory && self.parsed.shape == look.shape && self.parsed.view == look.view
    }
}

struct Plate {
    surface: CompositionDrawingSurface,
    generation: u32,
    size: (i32, i32),
}

struct Mark {
    id: NodeId,
    sprite: SpriteVisual,
    brush: CompositionSurfaceBrush,
    look: Option<PathLook>,
    size: (i32, i32),
    scale: f32,
    plate: Option<Plate>,
    built: Option<Rc<Built>>,
}

#[derive(Default)]
struct Paths {
    marks: HashMap<u32, Mark>,
    parsed: HashMap<u64, Rc<Parsed>>,
    built: HashMap<Key, Rc<Built>>,
    complained: bool,
}

impl Paths {
    // Returns the read shape for a look, reading it only once while it is kept.
    fn read(&mut self, look: &PathLook) -> Rc<Parsed> {
        let key = shape_key(&look.shape, look.view);
        if let Some(found) = self.parsed.get(&key).filter(|found| found.shape == look.shape && found.view == look.view)
        {
            return found.clone();
        }
        let made = Rc::new(Parsed::of(&look.shape, look.view));
        self.parsed.insert(key, made.clone());
        made
    }

    // Returns the geometry for a shape at a placing, building it only when no match is kept.
    fn build(&mut self, parsed: Rc<Parsed>, key: Key, place: &Place, factory: &ID2D1Factory) -> Result<Rc<Built>> {
        let raw = factory.as_raw() as usize;
        let kept = self.built.get(&key).filter(|built| Rc::ptr_eq(&built.parsed, &parsed) && built.factory == raw);
        if let Some(found) = kept {
            return Ok(found.clone());
        }
        let elements = parsed.elements.iter().map(|segments| geometry(factory, segments, place)).collect::<Result<_>>();
        let area = parsed.area.as_ref().map(|segments| geometry(factory, segments, place)).transpose()?;
        let made = Rc::new(Built { parsed, key, factory: raw, elements: elements?, area });
        self.built.insert(key, made.clone());
        Ok(made)
    }

    // Lets go of read shapes and geometry that no node holds any more.
    fn prune(&mut self) {
        self.built.retain(|_, built| Rc::strong_count(built) > 1);
        self.parsed.retain(|_, parsed| Rc::strong_count(parsed) > 1);
    }

    // Draws a path node again, logging the first failure as an error and later ones quietly.
    fn redraw(&mut self, devices: Option<RefMut<'_, Devices>>, id: NodeId) {
        let Some(mut mark) = self.marks.remove(&id.index) else {
            return;
        };
        if mark.id == id {
            if let Some(mut devices) = devices {
                let drawn = match devices.current() {
                    Some(generation) => self.draw(generation, &mut mark),
                    None => mark.empty(),
                };
                if let Err(error) = drawn {
                    if devices.failed(error.code()) != Health::Lost {
                        match std::mem::replace(&mut self.complained, true) {
                            false => {
                                log::error!("A path of a native window could not be drawn: {error}")
                            }
                            true => log::debug!("A path of a native window could not be drawn again: {error}"),
                        }
                    }
                }
            }
        }
        self.marks.insert(id.index, mark);
        self.prune();
    }

    // Draws a path node onto its surface, making a new surface when the size or device changed.
    fn draw(&mut self, generation: &mut Generation, mark: &mut Mark) -> Result<()> {
        let Some(look) = mark.look.clone() else {
            return Ok(());
        };
        if mark.size.0 <= 0 || mark.size.1 <= 0 {
            return mark.empty();
        }
        let place = place(&look, mark.size, mark.scale);
        let size = (mark.size.0 + 2 * place.pad, mark.size.1 + 2 * place.pad);
        let number = generation.number();
        let stale = mark.plate.as_ref().is_none_or(|plate| plate.generation != number || plate.size != size);
        if stale {
            let surface = generation.surface(MADE, size.0, size.1);
            generation.forget(MADE);
            let surface = surface?;
            mark.brush.SetSurface(&surface)?;
            mark.sprite.SetOffset(Vector3 { X: -place.pad as f32, Y: -place.pad as f32, Z: 0.0 })?;
            mark.sprite.SetSize(Vector2 { X: size.0 as f32, Y: size.1 as f32 })?;
            mark.plate = Some(Plate { surface, generation: number, size });
        }
        let Some(plate) = &mark.plate else {
            return Ok(());
        };
        let interop: ICompositionDrawingSurfaceInterop = plate.surface.cast()?;
        let mut offset = POINT::default();
        let context: ID2D1DeviceContext = unsafe { interop.BeginDraw(None, &mut offset) }?;
        let painted = self.paint(&context, offset, mark, &look, &place, size);
        let ended = unsafe { interop.EndDraw() };
        painted.and(ended)
    }

    // Clears the surface area and inks the path inside a clip.
    fn paint(
        &mut self,
        context: &ID2D1DeviceContext,
        offset: POINT,
        mark: &mut Mark,
        look: &PathLook,
        place: &Place,
        size: (i32, i32),
    ) -> Result<()> {
        let whole = D2D_RECT_F { left: 0.0, top: 0.0, right: size.0 as f32, bottom: size.1 as f32 };
        unsafe {
            context.SetDpi(96.0, 96.0);
            context.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
            context.PushAxisAlignedClip(&whole, D2D1_ANTIALIAS_MODE_ALIASED);
            context.Clear(Some(&D2D1_COLOR_F::default()));
        }
        let inked = self.ink(context, mark, look, place);
        unsafe { context.PopAxisAlignedClip() };
        inked
    }

    // Fills and strokes the path's figures, filling a chart line's area first.
    fn ink(&mut self, context: &ID2D1DeviceContext, mark: &mut Mark, look: &PathLook, place: &Place) -> Result<()> {
        let factory = unsafe { context.GetFactory() }?;
        let (key, raw) = (key(look, place), factory.as_raw() as usize);
        let built = match mark.built.clone().filter(|built| built.fits(key, raw, look)) {
            Some(built) => built,
            None => {
                let parsed = self.read(look);
                self.build(parsed, key, place, &factory)?
            }
        };
        mark.built = Some(built.clone());
        if let (Some(area), Shape::Line { area: Some(fill), .. }) = (&built.area, &look.shape) {
            fill_with(context, area, fill)?;
        }
        let stroke = match look.stroke {
            Some((_, color)) if place.stroke > 0.0 => Some((color, strokes(&factory, look.round)?)),
            _ => None,
        };
        for element in &built.elements {
            if let Some(fill) = &look.fill {
                fill_with(context, element, fill)?;
            }
            if let Some((color, style)) = &stroke {
                let brush = unsafe { context.CreateSolidColorBrush(&rgba(*color), None) }?;
                unsafe { context.DrawGeometry(element, &brush, place.stroke, style) };
            }
        }
        Ok(())
    }
}

impl Mark {
    // Drops the node's surface so nothing is shown.
    fn empty(&mut self) -> Result<()> {
        self.plate = None;
        self.brush.SetSurface(None::<&ICompositionSurface>)
    }
}

// Turns a colour into Direct2D's colour with channels from 0 to 1.
fn rgba(color: Color) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: f32::from(color.r) / 255.0,
        g: f32::from(color.g) / 255.0,
        b: f32::from(color.b) / 255.0,
        a: color.a.clamp(0.0, 1.0),
    }
}

// Makes the stroke style, with round caps and joins or flat caps and mitred joins.
fn strokes(factory: &ID2D1Factory, round: bool) -> Result<ID2D1StrokeStyle> {
    let cap = if round { D2D1_CAP_STYLE_ROUND } else { D2D1_CAP_STYLE_FLAT };
    let style = D2D1_STROKE_STYLE_PROPERTIES {
        startCap: cap,
        endCap: cap,
        dashCap: cap,
        lineJoin: if round { D2D1_LINE_JOIN_ROUND } else { D2D1_LINE_JOIN_MITER_OR_BEVEL },
        miterLimit: MITER_LIMIT,
        dashStyle: D2D1_DASH_STYLE_SOLID,
        dashOffset: 0.0,
    };
    unsafe { factory.CreateStrokeStyle(&style, None) }
}

// Fills a geometry with a solid colour or linear gradient, leaving other fills undrawn.
fn fill_with(context: &ID2D1DeviceContext, shape: &ID2D1PathGeometry, fill: &Fill) -> Result<()> {
    let brush: ID2D1Brush = match fill {
        Fill::Solid(color) => unsafe { context.CreateSolidColorBrush(&rgba(*color), None) }?.cast()?,
        Fill::Linear { angle, stops } if !stops.is_empty() => {
            let (start, end) = ends(unsafe { shape.GetBounds(None) }?, *angle);
            let stops: Vec<D2D1_GRADIENT_STOP> =
                stops.iter().map(|(at, color)| D2D1_GRADIENT_STOP { position: *at, color: rgba(*color) }).collect();
            let made = unsafe {
                let collection = context.CreateGradientStopCollection(
                    &stops,
                    D2D1_COLOR_SPACE_SRGB,
                    D2D1_COLOR_SPACE_SRGB,
                    D2D1_BUFFER_PRECISION_8BPC_UNORM,
                    D2D1_EXTEND_MODE_CLAMP,
                    D2D1_COLOR_INTERPOLATION_MODE_PREMULTIPLIED,
                )?;
                let line = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES { startPoint: start, endPoint: end };
                context.CreateLinearGradientBrush(&line, None, &collection)?
            };
            made.cast()?
        }
        Fill::None | Fill::Linear { .. } | Fill::Radial { .. } | Fill::Stripes { .. } => return Ok(()),
    };
    unsafe { context.FillGeometry(shape, &brush, None) };
    Ok(())
}

// ------------ On The Canvas ------------
// What a path is on the compositor: a sprite over its own surface, drawn again for a new look or size (a recolour
// reuses the geometry), restyled for new devices at once and for a new scale by the dress that follows it.

// Makes the sprite and surface brush for a path node, or nothing for other content.
pub(crate) fn make(c: &mut Compose, id: NodeId, content: &Content) -> Option<Visual> {
    let Content::Path(_) = content else {
        return None;
    };
    let made = (|| -> Result<(SpriteVisual, CompositionSurfaceBrush, Visual)> {
        let sprite = c.compositor().CreateSpriteVisual()?;
        let brush = c.compositor().CreateSurfaceBrush()?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        sprite.SetBrush(&brush)?;
        let visual = sprite.cast()?;
        Ok((sprite, brush, visual))
    })();
    let (sprite, brush, visual) = match made {
        Ok(made) => made,
        Err(error) => {
            log::error!("A path of a native window could not be made: {error}");
            return None;
        }
    };
    let mark = Mark { id, sprite, brush, look: None, size: (0, 0), scale: 0.0, plate: None, built: None };
    c.kept::<Paths>().marks.insert(id.index, mark);
    Some(visual)
}

// Draws a path node again when its look, size or scale changed.
pub(crate) fn dress(c: &mut Compose, id: NodeId, content: &Content, rect: Rect) {
    let Content::Path(look) = content else {
        return;
    };
    let scale = c.scale();
    let mut paths = std::mem::take(c.kept::<Paths>());
    if let Some(mark) = paths.marks.get_mut(&id.index).filter(|mark| mark.id == id) {
        let size = (rect.w.round() as i32, rect.h.round() as i32);
        if mark.look.as_ref() != Some(look) || mark.size != size || mark.scale != scale {
            (mark.look, mark.size, mark.scale) = (Some(look.clone()), size, scale);
            paths.redraw(c.devices(), id);
        }
    }
    *c.kept::<Paths>() = paths;
}

// Draws a path node again after a device change, when its scale is current.
pub(crate) fn restyle(c: &mut Compose, id: NodeId, scale: f32) {
    let mut paths = std::mem::take(c.kept::<Paths>());
    if paths.marks.get(&id.index).is_some_and(|mark| mark.id == id && mark.scale == scale) {
        paths.redraw(c.devices(), id);
    }
    *c.kept::<Paths>() = paths;
}

// Animates nothing and returns false, since a video node has no animated properties.
pub(crate) fn animate(_c: &mut Compose, _id: NodeId, _property: Property, _value: f32, _motion: &Motion) -> bool {
    false
}

// Forgets a removed path node and lets go of what it held.
pub(crate) fn discard(c: &mut Compose, id: NodeId) {
    let paths = c.kept::<Paths>();
    if paths.marks.get(&id.index).is_some_and(|mark| mark.id == id) {
        paths.marks.remove(&id.index);
    }
    paths.prune();
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use Segment::{Close, Cubic, Line, Move};
    use windows::Win32::Graphics::Direct2D::{D2D1CreateFactory, D2D1_FACTORY_TYPE_SINGLE_THREADED};

    use super::*;

    // ------------ Path Tests ------------
    // The path data reader, arcs as curves, the view placed in physical px, the cache key, the gradient line, and
    // geometry built by a real Direct2D factory.

    const WHITE: Color = Color { r: 255, g: 255, b: 255, a: 1.0 };

    fn near(a: P, b: P) -> bool {
        (a.0 - b.0).abs() < 1e-3 && (a.1 - b.1).abs() < 1e-3
    }

    fn end(segment: &Segment) -> P {
        match *segment {
            Move(to) | Line(to) | Cubic(_, _, to) => to,
            Close => (f32::NAN, f32::NAN),
        }
    }

    fn icon() -> PathLook {
        let shape = Shape::Icon(&["M18 6 6 18", "m6 6 12 12"]);
        let stroke = Some((2.0, WHITE));
        PathLook { shape, view: (24.0, 24.0), stroke, fill: None, round: true, fixed_stroke: false }
    }

    fn chart(points: Vec<P>) -> PathLook {
        let area = Some(Fill::Linear { angle: 180.0, stops: vec![(0.0, WHITE), (1.0, Color { a: 0.0, ..WHITE })] });
        PathLook { shape: Shape::Line { points, area }, view: (100.0, 32.0), fixed_stroke: true, ..icon() }
    }

    #[test]
    fn every_absolute_command_is_read() {
        let read = parse("M1 2 L3 4 H5 V6 C1 1 2 2 3 3 S5 5 6 6 Q7 7 8 8 T10 10 Z");
        let raise = |from: P, q: P| (from.0 + 2.0 / 3.0 * (q.0 - from.0), from.1 + 2.0 / 3.0 * (q.1 - from.1));
        let expected = [
            Move((1.0, 2.0)),
            Line((3.0, 4.0)),
            Line((5.0, 4.0)),
            Line((5.0, 6.0)),
            Cubic((1.0, 1.0), (2.0, 2.0), (3.0, 3.0)),
            Cubic((4.0, 4.0), (5.0, 5.0), (6.0, 6.0)),
            Cubic(raise((6.0, 6.0), (7.0, 7.0)), raise((8.0, 8.0), (7.0, 7.0)), (8.0, 8.0)),
            Cubic(raise((8.0, 8.0), (9.0, 9.0)), raise((10.0, 10.0), (9.0, 9.0)), (10.0, 10.0)),
            Close,
        ];
        assert_eq!(read, expected);
    }

    #[test]
    fn relative_commands_match_their_absolute_forms() {
        let pairs = [
            ("m6 6 l12 12", "M6 6 L18 18"),
            ("M2 3 h4 v5", "M2 3 H6 V8"),
            ("M1 1 c1 0 2 1 3 3", "M1 1 C2 1 3 2 4 4"),
            ("M1 1 c1 0 2 1 3 3 s2 2 4 0", "M1 1 C2 1 3 2 4 4 S6 6 8 4"),
            ("M1 1 q2 2 4 0 t4 0", "M1 1 Q3 3 5 1 T9 1"),
            ("M10 0 a5 5 0 0 1 -10 0", "M10 0 A5 5 0 0 1 0 0"),
            ("M10 10 l5 0 z m1 1 l1 0", "M10 10 L15 10 Z M11 11 L12 11"),
        ];
        for (relative, absolute) in pairs {
            let (a, b) = (parse(relative), parse(absolute));
            assert_eq!(a.len(), b.len(), "{relative}");
            for (x, y) in a.iter().zip(&b) {
                assert!(x == y || near(end(x), end(y)), "{relative}: {x:?} against {y:?}");
            }
        }
    }

    #[test]
    fn implicit_repeats_continue_the_last_command() {
        assert_eq!(parse("M0 0 1 1 2 0"), parse("M0 0 L1 1 L2 0"));
        assert_eq!(parse("m1 1 2 2 1 0"), parse("M1 1 L3 3 L4 3"));
        assert_eq!(parse("M0 0 h1 2 v3 4"), parse("M0 0 H1 H3 V3 V7"));
        assert_eq!(parse("M0 0 C1 1 2 2 3 3 4 4 5 5 6 6"), parse("M0 0 C1 1 2 2 3 3 C4 4 5 5 6 6"));
        assert_eq!(parse("M0 0 l1 0 1 0"), parse("M0 0 L1 0 L2 0"));
    }

    #[test]
    fn compact_number_and_flag_forms_are_read() {
        assert_eq!(parse("M1.5.5L-.5-1e1"), [Move((1.5, 0.5)), Line((-0.5, -10.0))]);
        assert_eq!(parse("M10-5,3,4"), [Move((10.0, -5.0)), Line((3.0, 4.0))]);
        assert_eq!(parse("M+1 2E1l.5.5"), [Move((1.0, 20.0)), Line((1.5, 20.5))]);
        assert_eq!(parse(" \n M 1 , 2 \t L 3 4 "), [Move((1.0, 2.0)), Line((3.0, 4.0))]);
        assert_eq!(parse("M0 0a5 5 0 0010 0"), parse("M0 0 a5 5 0 0 0 10 0"));
        assert_eq!(parse("M1 1a.077.077 0 01-.0076-.1277"), parse("M1 1 a0.077 0.077 0 0 1 -0.0076 -0.1277"));
    }

    #[test]
    fn reading_stops_at_the_first_error() {
        assert_eq!(parse("M0 0 L10"), [Move((0.0, 0.0))]);
        assert!(parse("L1 1 M0 0").is_empty());
        assert_eq!(parse("M0 0 Z 5 5"), [Move((0.0, 0.0)), Close]);
        assert_eq!(parse("M0 0 X1 1 L2 2"), [Move((0.0, 0.0))]);
        assert_eq!(parse("M0 0 A5 5 0 2 1 10 0"), [Move((0.0, 0.0))]);
        assert!(parse("").is_empty());
    }

    #[test]
    fn a_command_after_a_close_starts_again_where_the_figure_began() {
        let read = parse("M10 10 l5 0 z l0 5");
        assert_eq!(read, [Move((10.0, 10.0)), Line((15.0, 10.0)), Close, Move((10.0, 10.0)), Line((10.0, 15.0))]);
    }

    #[test]
    fn smooth_curves_mirror_the_previous_control_point() {
        let read = parse("M0 0 C0 10 10 10 10 0 S20 -10 20 0");
        assert_eq!(read[2], Cubic((10.0, -10.0), (20.0, -10.0), (20.0, 0.0)));
        let read = parse("M0 0 L5 5 S20 -10 20 0");
        assert_eq!(read[2], Cubic((5.0, 5.0), (20.0, -10.0), (20.0, 0.0)));
        let read = parse("M0 0 Q5 10 10 0 T20 0");
        let Cubic(one, two, to) = read[2] else { panic!("a quadratic is a cubic") };
        assert!(near(one, (10.0 + 10.0 / 3.0, -20.0 / 3.0)) && near(two, (20.0 - 10.0 / 3.0, -20.0 / 3.0)));
        assert_eq!(to, (20.0, 0.0));
    }

    #[test]
    fn arcs_become_quarter_turn_cubics_on_the_ellipse() {
        let over = parse("M0 0 A5 5 0 0 1 10 0");
        assert_eq!(over.len(), 3);
        assert!(near(end(&over[1]), (5.0, -5.0)) && end(&over[2]) == (10.0, 0.0));
        let under = parse("M0 0 A5 5 0 0 0 10 0");
        assert!(near(end(&under[1]), (5.0, 5.0)));
        assert_eq!(parse("M0 0 A1 1 0 0 1 10 0").len(), 3);
        assert!(near(end(&parse("M0 0 A1 1 0 0 1 10 0")[1]), (5.0, -5.0)));
        assert_eq!(parse("M0 0 A0 5 0 0 1 10 0"), [Move((0.0, 0.0)), Line((10.0, 0.0))]);
        assert_eq!(parse("M3 3 A5 5 0 0 1 3 3 L4 4"), [Move((3.0, 3.0)), Line((4.0, 4.0))]);
        assert_eq!(parse("M0 0 A10 10 0 0 1 10 0").len(), 2);
        assert_eq!(parse("M0 0 A10 10 0 1 1 10 0").len(), 5);
        let circle = parse("M7 12 a5 5 0 1 0 10 0 a5 5 0 1 0 -10 0");
        assert_eq!(circle.len(), 5);
        let mut from = (7.0, 12.0);
        for segment in &circle[1..] {
            let Cubic(one, two, to) = *segment else { panic!("an arc is cubics") };
            let mid = |a: f32, b: f32, c: f32, d: f32| 0.125 * a + 0.375 * b + 0.375 * c + 0.125 * d;
            let half = (mid(from.0, one.0, two.0, to.0), mid(from.1, one.1, two.1, to.1));
            let radius = ((half.0 - 12.0).powi(2) + (half.1 - 12.0).powi(2)).sqrt();
            assert!((radius - 5.0).abs() < 0.01, "{radius}");
            from = to;
        }
        let rotated = parse("M0 0 A10 5 90 0 1 0 20");
        assert!(near(end(&rotated[rotated.len() - 1]), (0.0, 20.0)));
        assert!(near(end(&rotated[1]), (5.0, 10.0)) || near(end(&rotated[1]), (-5.0, 10.0)));
    }

    #[test]
    fn a_brand_mark_is_read_to_its_end() {
        let discord = "M20.317 4.3698a19.7913 19.7913 0 00-4.8851-1.5152.0741.0741 0 00-.0785.0371c-.211.3753-.4447\
        .8648-.6083 1.2495-1.8447-.2762-3.68-.2762-5.4868 0zM8.02 15.3312c-1.1825 0-2.1569-1.0857-2.1569-2.419 0\
        -1.3332.9555-2.4189 2.157-2.4189 1.2108 0 2.1757 1.0952 2.1568 2.419 0 1.3332-.9555 2.4189-2.1569 2.4189z";
        let read = parse(discord);
        assert_eq!(read.iter().filter(|segment| **segment == Close).count(), 2);
        assert!(near(end(&read[read.len() - 2]), (8.02, 15.3312)));
    }

    #[test]
    fn an_icon_is_fitted_and_its_stroke_grows_with_it() {
        let small = place(&icon(), (15, 15), 1.0);
        assert_eq!((small.sx, small.sy, small.stroke), (0.625, 0.625, 1.25));
        assert_eq!(small.pad, 2);
        assert_eq!(small.at((24.0, 24.0)), Vector2 { X: 17.0, Y: 17.0 });
        let sharp = place(&icon(), (30, 30), 2.0);
        assert_eq!((sharp.sx, sharp.stroke, sharp.pad), (1.25, 2.5, 3));
        let wide = place(&icon(), (30, 20), 1.0);
        let fit = 20.0 / 24.0;
        assert_eq!((wide.sx, wide.sy), (fit, fit));
        assert!(near((wide.dx, wide.dy), (wide.pad as f32 + 5.0, wide.pad as f32)));
        let square = place(&PathLook { round: false, ..icon() }, (24, 24), 1.0);
        assert_eq!((square.stroke, square.pad), (2.0, 5));
        let bare = place(&PathLook { stroke: None, ..icon() }, (24, 24), 1.0);
        assert_eq!((bare.stroke, bare.pad), (0.0, 1));
    }

    #[test]
    fn a_fixed_stroke_stretches_the_view_and_keeps_css_px_times_the_scale() {
        let line = chart(vec![(0.0, 32.0), (100.0, 0.0)]);
        let placed = place(&line, (300, 50), 1.5);
        assert_eq!((placed.sx, placed.sy, placed.stroke, placed.pad), (3.0, 50.0 / 32.0, 3.0, 3));
        assert_eq!(placed.at((0.0, 0.0)), Vector2 { X: 3.0, Y: 3.0 });
        assert_eq!(placed.at((100.0, 32.0)), Vector2 { X: 303.0, Y: 53.0 });
        let wider = place(&line, (600, 50), 1.5);
        assert_eq!((wider.sx, wider.stroke), (6.0, 3.0));
        let flat = place(&PathLook { view: (0.0, 0.0), ..line }, (10, 10), 1.0);
        assert_eq!((flat.sx, flat.sy), (10.0, 10.0));
    }

    #[test]
    fn the_cache_key_follows_the_shape_and_the_placing_but_not_the_colours() {
        let look = icon();
        let at = place(&look, (15, 15), 1.0);
        let red = PathLook { stroke: Some((2.0, Color { r: 255, g: 0, b: 0, a: 0.5 })), ..look.clone() };
        assert_eq!(key(&look, &at), key(&red, &place(&red, (15, 15), 1.0)));
        let filled = PathLook { fill: Some(Fill::Solid(WHITE)), ..look.clone() };
        assert_eq!(key(&look, &at), key(&filled, &at));
        assert_ne!(key(&look, &at), key(&look, &place(&look, (30, 30), 2.0)));
        let other = PathLook { shape: Shape::Icon(&["M18 6 6 18"]), ..look.clone() };
        assert_ne!(key(&look, &at), key(&other, &at));
        let data = PathLook { shape: Shape::Data("M18 6 6 18m6 6 12 12".to_string()), ..look.clone() };
        assert_ne!(key(&look, &at), key(&data, &at));
        let line = chart(vec![(0.0, 1.0), (1.0, 2.0)]);
        let spot = place(&line, (100, 32), 1.0);
        assert_ne!(key(&line, &spot), key(&chart(vec![(0.0, 1.0), (1.0, 3.0)]), &spot));
        let bare = PathLook { shape: Shape::Line { points: vec![(0.0, 1.0), (1.0, 2.0)], area: None }, ..line.clone() };
        assert_ne!(key(&line, &spot), key(&bare, &spot));
        assert_ne!(key(&line, &spot), key(&PathLook { view: (100.0, 40.0), ..line.clone() }, &spot));
    }

    #[test]
    fn a_chart_line_has_an_area_down_to_the_floor() {
        let parsed = Parsed::of(&chart(vec![(0.0, 10.0), (50.0, 0.0), (100.0, 20.0)]).shape, (100.0, 32.0));
        assert_eq!(parsed.elements, [vec![Move((0.0, 10.0)), Line((50.0, 0.0)), Line((100.0, 20.0))]]);
        let area = parsed.area.unwrap_or_default();
        assert_eq!(area[3..], [Line((100.0, 32.0)), Line((0.0, 32.0)), Close]);
        let lone = Parsed::of(&chart(vec![(0.0, 10.0)]).shape, (100.0, 32.0));
        assert!(lone.elements.is_empty() && lone.area.is_none());
        let icon = Parsed::of(&icon().shape, (24.0, 24.0));
        assert_eq!(icon.elements.len(), 2);
    }

    #[test]
    fn a_gradient_runs_along_its_css_angle_over_the_bounds() {
        let bounds = D2D_RECT_F { left: 10.0, top: 0.0, right: 110.0, bottom: 50.0 };
        let (from, to) = ends(bounds, 180.0);
        assert!(near((from.X, from.Y), (60.0, 0.0)) && near((to.X, to.Y), (60.0, 50.0)));
        let (from, to) = ends(bounds, 90.0);
        assert!(near((from.X, from.Y), (10.0, 25.0)) && near((to.X, to.Y), (110.0, 25.0)));
        let (from, to) = ends(bounds, 0.0);
        assert!(near((from.X, from.Y), (60.0, 50.0)) && near((to.X, to.Y), (60.0, 0.0)));
    }

    #[test]
    fn geometry_is_built_in_physical_px_and_filled_by_the_nonzero_rule() {
        let factory: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }.unwrap();
        let look = PathLook { fill: Some(Fill::Solid(WHITE)), ..icon() };
        let placed = place(&look, (48, 48), 1.0);
        let square = geometry(&factory, &parse("M0 0H24V24H0Z"), &placed).unwrap();
        let bounds = unsafe { square.GetBounds(None) }.unwrap();
        let pad = placed.pad as f32;
        assert_eq!((bounds.left, bounds.top, bounds.right, bounds.bottom), (pad, pad, pad + 48.0, pad + 48.0));
        let centre = Vector2 { X: pad + 24.0, Y: pad + 24.0 };
        let inside = |data: &str| {
            let made = geometry(&factory, &parse(data), &placed).unwrap();
            unsafe { made.FillContainsPoint(centre, None, 0.25) }.unwrap().as_bool()
        };
        assert!(inside("M0 0H24V24H0Z M6 6H18V18H6Z"));
        assert!(!inside("M0 0H24V24H0Z M6 6V18H18V6Z"));
        let open = geometry(&factory, &parse("M0 0 L24 24 M24 0"), &placed).unwrap();
        let stroked = unsafe { open.GetWidenedBounds(placed.stroke, None, None, 0.25) }.unwrap();
        assert!(stroked.left < pad && stroked.right > pad + 48.0);
    }
}
