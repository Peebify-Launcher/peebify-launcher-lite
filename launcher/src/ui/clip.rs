// ------------ Clips ------------
// A group's clip on the compositor: rounded and morph geometry moved by their progress, a circle drawn as a mask moved
// by its radius, and the mask of a fill over a whole group.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use windows::UI::Composition::{
    CompositionBrush, CompositionClip, CompositionMappingMode, CompositionMaskBrush, CompositionObject,
    CompositionPropertySet, CompositionStretch, CompositionVisualSurface, Compositor, ContainerVisual, SpriteVisual,
    Visual,
};
use windows::core::{Interface, Result, HSTRING};
use windows_numerics::Vector2;

use crate::compose::Compose;
use crate::look::{Clip, Content, Corners, Fill};
use crate::motion::{self, Clock};
use crate::scene::{NodeId, Property};
use crate::spring::{Driven, Leg, Motion};
use crate::{Color, Rect};

const PROGRESS: &str = "ClipProgress";
const RADIUS: &str = "ClipRadius";
const MIRRORED: [&str; 6] = ["Offset", "Size", "Opacity", "Scale", "CenterPoint", "RotationAngleInDegrees"];

static COMPLAINED: AtomicBool = AtomicBool::new(false);

// ------------ The Shapes ------------
// Each clip's geometry in physical px, with corners fitted as CSS fits them.
// A clip rounded on one side only is pushed out past its square side, so those corners fall outside the box.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Round {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
}

// Scales corner radii down together so no side is shorter than its two corners, as CSS does.
fn fit(corners: Corners, w: f32, h: f32) -> Corners {
    let Corners { tl, tr, br, bl } = corners;
    let (tl, tr, br, bl) = (tl.max(0.0), tr.max(0.0), br.max(0.0), bl.max(0.0));
    let sides = [(w, tl + tr), (w, bl + br), (h, tl + bl), (h, tr + br)];
    let share = sides.iter().filter(|(_, sum)| *sum > 0.0).map(|(side, sum)| side.max(0.0) / sum).fold(1.0, f32::min);
    Corners { tl: tl * share, tr: tr * share, br: br * share, bl: bl * share }
}

// Returns the rounded rectangle for some corners, pushed past the square side when one side is round.
fn round(corners: Corners, w: f32, h: f32) -> Round {
    let Corners { tl, tr, br, bl } = fit(corners, w, h);
    let whole = Round { x: 0.0, y: 0.0, w, h, r: tl };
    if tl == tr && tr == br && br == bl {
        whole
    } else if tl == tr && br == 0.0 && bl == 0.0 {
        Round { h: h + tl, ..whole }
    } else if bl == br && tl == 0.0 && tr == 0.0 {
        Round { y: -bl, h: h + bl, r: bl, ..whole }
    } else if tl == bl && tr == 0.0 && br == 0.0 {
        Round { w: w + tl, ..whole }
    } else if tr == br && tl == 0.0 && bl == 0.0 {
        Round { x: -tr, w: w + tr, r: tr, ..whole }
    } else {
        Round { r: tl.max(tr).max(br).max(bl), ..whole }
    }
}

// Returns the value part way from one number to another.
fn mix(from: f32, to: f32, at: f32) -> f32 {
    from + (to - from) * at
}

// Returns the rounded rectangle part way through a morph, in physical px.
fn morph(from: (Rect, f32), to: (Rect, f32), at: f32, scale: f32) -> Round {
    let ((a, ra), (b, rb)) = (from, to);
    let (w, h) = (mix(a.w, b.w, at).max(0.0) * scale, mix(a.h, b.h, at).max(0.0) * scale);
    let r = (mix(ra, rb, at) * scale).min(w / 2.0).min(h / 2.0).max(0.0);
    Round { x: mix(a.x, b.x, at) * scale, y: mix(a.y, b.y, at) * scale, w, h, r }
}

// Formats a number for a compositor expression, in brackets so a negative stays one term.
fn number(value: f32) -> String {
    format!("({value:.6})")
}

// Returns the expression text for a value moving with the clip's progress.
fn moved(from: f32, to: f32, scale: f32) -> String {
    format!("{} + {} * c.{PROGRESS}", number(from * scale), number((to - from) * scale))
}

// Returns the offset, size and corner expressions that move a morph with its progress.
fn morph_texts(from: (Rect, f32), to: (Rect, f32), scale: f32) -> [String; 3] {
    let ((a, ra), (b, rb)) = (from, to);
    let (w, h) = (format!("Max({}, 0)", moved(a.w, b.w, scale)), format!("Max({}, 0)", moved(a.h, b.h, scale)));
    let r = format!("Max(Min({}, Min({w}, {h}) / 2), 0)", moved(ra, rb, scale));
    [
        format!("Vector2({}, {})", moved(a.x, b.x, scale), moved(a.y, b.y, scale)),
        format!("Vector2({w}, {h})"),
        format!("Vector2({r}, {r})"),
    ]
}

// ------------ The Mask ------------
// A fill's alpha over a whole group, with stops that never run backwards, as in CSS.
// A circle is a radial mask, not a geometry, since a circle clip is cut to its bounding box under the window clip.

const RIM: f32 = 0.9995;

// Returns the circle mask's gradient radius, widened so the opaque part ends at the circle's edge.
fn reach(r: f32, scale: f32) -> f32 {
    (r.max(0.0) * scale / RIM).max(0.01)
}

// Returns the expression that keeps the mask radius following the animated circle radius.
fn reach_text(scale: f32) -> String {
    let r = format!("Max(c.{RADIUS} * {} / {}, 0.01)", number(scale), number(RIM));
    format!("Vector2({r}, {r})")
}

// Returns the start and end points of the CSS gradient line for an angle over a box.
fn line(angle: f32, w: f32, h: f32) -> (Vector2, Vector2) {
    let (sin, cos) = angle.to_radians().sin_cos();
    let half = (w * sin.abs() + h * cos.abs()) / 2.0;
    let (x, y) = (w / 2.0, h / 2.0);
    (Vector2 { X: x - sin * half, Y: y + cos * half }, Vector2 { X: x + sin * half, Y: y - cos * half })
}

// Clamps gradient stops into range and stops any from running backwards.
fn ordered(stops: &[(f32, Color)]) -> Vec<(f32, Color)> {
    let mut last = 0.0f32;
    stops
        .iter()
        .map(|(at, color)| {
            last = last.max(at.clamp(0.0, 1.0));
            (last, *color)
        })
        .collect()
}

// Converts a colour to the compositor's colour type.
pub(crate) fn tint(color: Color) -> windows::UI::Color {
    windows::UI::Color { A: (color.a.clamp(0.0, 1.0) * 255.0).round() as u8, R: color.r, G: color.g, B: color.b }
}

// Builds a brush for a solid or linear fill, or none for fills a mask cannot use.
fn gradient(compositor: &Compositor, fill: &Fill, size: Vector2) -> Result<Option<CompositionBrush>> {
    match fill {
        Fill::Solid(color) => Ok(Some(compositor.CreateColorBrushWithColor(tint(*color))?.cast()?)),
        Fill::Linear { angle, stops } => {
            let brush = compositor.CreateLinearGradientBrush()?;
            brush.SetMappingMode(CompositionMappingMode::Absolute)?;
            let (start, end) = line(*angle, size.X, size.Y);
            brush.SetStartPoint(start)?;
            brush.SetEndPoint(end)?;
            let list = brush.ColorStops()?;
            for (at, color) in ordered(stops) {
                list.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(at, tint(color))?)?;
            }
            Ok(Some(brush.cast()?))
        }
        Fill::None | Fill::Radial { .. } | Fill::Stripes { .. } => Ok(None),
    }
}

// Builds the radial mask brush of a circle whose radius follows the animated value.
fn disc(
    compositor: &Compositor,
    at: (f32, f32),
    r: f32,
    scale: f32,
    set: &CompositionObject,
) -> Result<CompositionBrush> {
    let brush = compositor.CreateRadialGradientBrush()?;
    brush.SetMappingMode(CompositionMappingMode::Absolute)?;
    brush.SetEllipseCenter(Vector2 { X: at.0 * scale, Y: at.1 * scale })?;
    let wide = reach(r, scale);
    brush.SetEllipseRadius(Vector2 { X: wide, Y: wide })?;
    let list = brush.ColorStops()?;
    for (offset, a) in [(0.0, 1.0), (RIM, 1.0), (1.0, 0.0)] {
        let color = tint(Color { r: 255, g: 255, b: 255, a });
        list.Append(&compositor.CreateColorGradientStopWithOffsetAndColor(offset, color)?)?;
    }
    bind(compositor, &brush, "EllipseRadius", &reach_text(scale), "c", set)?;
    brush.cast()
}

// ------------ Moving Values ------------
// The progress of a morph and the radius of a circle, as the clip last took them. A circle that is new or moved
// starts from its own radius; a change of either value retargets from where it is, carrying a spring's velocity.

#[derive(Clone, Debug, Default, PartialEq)]
struct Values {
    progress: Driven,
    radius: Driven,
}

impl Values {
    // Restarts the radius from a circle's own value when the circle is new or changed.
    fn reshape(&mut self, old: &Clip, new: &Clip) -> bool {
        match new {
            Clip::Circle { r, .. } if old != new => {
                self.radius = Driven::new(*r);
                true
            }
            _ => false,
        }
    }

    // Retargets the progress or radius and returns the leg still to run, if any.
    fn go(&mut self, property: Property, to: f32, motion: Motion, now: Instant) -> Option<Leg> {
        let driven = if property == Property::ClipRadius { &mut self.radius } else { &mut self.progress };
        driven.go_at(to, motion, now);
        driven.legs.last().filter(|leg| !leg.done(now)).copied()
    }

    // Returns where the progress or radius stands at an instant.
    fn at(&self, property: Property, now: Instant) -> f32 {
        if property == Property::ClipRadius {
            self.radius.at(now)
        } else {
            self.progress.at(now)
        }
    }
}

// ------------ The Store ------------
// Per node: the shape, the mask fill or scroll fade, the moving values with their clocks, and the masked sprite.
// A masked group's container is hidden and drawn through a visual surface into a sprite that mirrors it just below.

#[derive(Default)]
struct Clips {
    nodes: HashMap<u32, Clipped>,
}

struct Clipped {
    id: NodeId,
    shape: Clip,
    fill: Option<Fill>,
    fade: Option<Fill>,
    viewport: bool,
    values: Values,
    set: Option<CompositionPropertySet>,
    clocks: Vec<(Property, Clock, Instant)>,
    masked: Option<Masked>,
}

struct Masked {
    sprite: SpriteVisual,
    brush: CompositionMaskBrush,
    _surface: CompositionVisualSurface,
}

impl Clipped {
    // Creates an empty store entry with no clip, mask or moving values.
    fn new(id: NodeId) -> Clipped {
        Clipped {
            id,
            shape: Clip::None,
            fill: None,
            fade: None,
            viewport: false,
            values: Values { progress: Driven::new(0.0), radius: Driven::new(0.0) },
            set: None,
            clocks: Vec::new(),
            masked: None,
        }
    }
}

// Logs a failed clip call, as an error only the first time.
fn noted(what: &str, result: Result<()>) {
    let Err(error) = result else {
        return;
    };
    if COMPLAINED.swap(true, Ordering::Relaxed) {
        log::debug!("A clip could not be {what}: {error}");
    } else {
        log::error!("A clip could not be {what}: {error}");
    }
}

// Starts an expression animation that ties a property to another object.
fn bind(
    compositor: &Compositor,
    on: &impl Interface,
    name: &str,
    text: &str,
    key: &str,
    to: &CompositionObject,
) -> Result<()> {
    let made = compositor.CreateExpressionAnimationWithExpression(&HSTRING::from(text))?;
    made.SetReferenceParameter(&HSTRING::from(key), to)?;
    on.cast::<CompositionObject>()?.StartAnimation(&HSTRING::from(name), &made)
}

impl Masked {
    // Creates a masked sprite that draws the container through a visual surface just below it.
    fn new(compositor: &Compositor, root: &ContainerVisual) -> Result<Masked> {
        let source: CompositionObject = root.cast()?;
        let surface = compositor.CreateVisualSurface()?;
        surface.SetSourceVisual(root)?;
        surface.SetSourceSize(root.Size()?)?;
        bind(compositor, &surface, "SourceSize", "r.Size", "r", &source)?;
        let drawn = compositor.CreateSurfaceBrushWithSurface(&surface)?;
        drawn.SetStretch(CompositionStretch::None)?;
        drawn.SetHorizontalAlignmentRatio(0.0)?;
        drawn.SetVerticalAlignmentRatio(0.0)?;
        let brush = compositor.CreateMaskBrush()?;
        brush.SetSource(&drawn)?;
        let sprite = compositor.CreateSpriteVisual()?;
        sprite.SetBrush(&brush)?;
        for name in MIRRORED {
            bind(compositor, &sprite, name, &format!("r.{name}"), "r", &source)?;
        }
        if let Ok(home) = root.Parent() {
            home.Children()?.InsertBelow(&sprite, root)?;
        }
        Ok(Masked { sprite, brush, _surface: surface })
    }

    // Takes the masked sprite off its parent.
    fn remove(&self) {
        if let Ok(home) = self.sprite.Parent() {
            if let Ok(children) = home.Children() {
                let _ = children.Remove(&self.sprite);
            }
        }
    }
}

// Takes a node's store entry out, starting a fresh one when it is missing or stale.
fn take(c: &mut Compose, id: NodeId) -> Clipped {
    sweep(c);
    match c.kept::<Clips>().nodes.remove(&id.index) {
        Some(kept) if kept.id == id => kept,
        Some(stale) => {
            drop_one(&stale);
            Clipped::new(id)
        }
        None => Clipped::new(id),
    }
}

// Puts a node's store entry back.
fn give(c: &mut Compose, clipped: Clipped) {
    c.kept::<Clips>().nodes.insert(clipped.id.index, clipped);
}

// Removes an entry's masked sprite, if it has one.
fn drop_one(clipped: &Clipped) {
    if let Some(masked) = &clipped.masked {
        masked.remove();
    }
}

// Drops entries of nodes that are gone and settles values whose animations have ended.
fn sweep(c: &mut Compose) {
    let now = crate::clock::now();
    let known: Vec<(u32, NodeId)> = c.kept::<Clips>().nodes.iter().map(|(index, kept)| (*index, kept.id)).collect();
    let gone: Vec<u32> = known.into_iter().filter(|(_, id)| c.visual(*id).is_none()).map(|(index, _)| index).collect();
    let clips = c.kept::<Clips>();
    for index in gone {
        if let Some(stale) = clips.nodes.remove(&index) {
            drop_one(&stale);
        }
    }
    for clipped in clips.nodes.values_mut() {
        let (ended, running): (Vec<_>, Vec<_>) =
            std::mem::take(&mut clipped.clocks).into_iter().partition(|(_, _, ends)| *ends <= now);
        clipped.clocks = running;
        if let Some(set) = &clipped.set {
            for (property, _, _) in ended {
                let name = HSTRING::from(if property == Property::ClipRadius { RADIUS } else { PROGRESS });
                let _ = set.StopAnimation(&name);
                noted("settled", set.InsertScalar(&name, clipped.values.at(property, now)));
            }
        }
    }
}

// ------------ Applying ------------
// Everything a node's clip needs, made again from what the store holds: the mask sprite made, kept or dropped, the
// container hidden while it is masked, and the geometric clip on whichever visual shows the node.

// Returns the entry's property set of moving values, creating it on first use.
fn values(compositor: &Compositor, clipped: &mut Clipped, now: Instant) -> Result<CompositionPropertySet> {
    if let Some(set) = &clipped.set {
        return Ok(set.clone());
    }
    let set = compositor.CreatePropertySet()?;
    set.InsertScalar(&HSTRING::from(PROGRESS), clipped.values.at(Property::ClipProgress, now))?;
    set.InsertScalar(&HSTRING::from(RADIUS), clipped.values.at(Property::ClipRadius, now))?;
    clipped.set = Some(set.clone());
    Ok(set)
}

// Builds the geometric clip for the node's shape, an inset clip for a bare viewport, or none.
fn shaped(c: &Compose, clipped: &mut Clipped, size: Vector2, now: Instant) -> Result<Option<CompositionClip>> {
    let (compositor, scale) = (c.compositor(), c.scale());
    let geometry = |round: Round| -> Result<_> {
        let made = compositor.CreateRoundedRectangleGeometry()?;
        made.SetOffset(Vector2 { X: round.x, Y: round.y })?;
        made.SetSize(Vector2 { X: round.w, Y: round.h })?;
        made.SetCornerRadius(Vector2 { X: round.r, Y: round.r })?;
        Ok(made)
    };
    let made: CompositionClip = match clipped.shape.clone() {
        Clip::Rounded(corners) => {
            let scaled = Corners {
                tl: corners.tl * scale,
                tr: corners.tr * scale,
                br: corners.br * scale,
                bl: corners.bl * scale,
            };
            let made = geometry(round(scaled, size.X, size.Y))?;
            compositor.CreateGeometricClipWithGeometry(&made)?.cast()?
        }
        Clip::Morph { from, to } => {
            let set: CompositionObject = values(compositor, clipped, now)?.cast()?;
            let made = geometry(morph(from, to, clipped.values.at(Property::ClipProgress, now), scale))?;
            for (name, text) in ["Offset", "Size", "CornerRadius"].into_iter().zip(morph_texts(from, to, scale)) {
                bind(compositor, &made, name, &text, "c", &set)?;
            }
            compositor.CreateGeometricClipWithGeometry(&made)?.cast()?
        }
        Clip::None | Clip::Mask(_) if clipped.viewport && clipped.masked.is_none() => {
            compositor.CreateInsetClip()?.cast()?
        }
        Clip::None | Clip::Mask(_) | Clip::Circle { .. } => return Ok(None),
    };
    Ok(Some(made))
}

// Makes the node's mask and clip again from the store, hiding the container while it is masked.
fn refresh(c: &Compose, clipped: &mut Clipped) -> Result<()> {
    let Some(root) = c.visual(clipped.id) else {
        return Ok(());
    };
    let (compositor, now) = (c.compositor(), crate::clock::now());
    let size = root.Size()?;
    let circle = match clipped.shape {
        Clip::Circle { x, y, .. } => Some((x, y)),
        _ => None,
    };
    let brush = match (circle, clipped.fill.as_ref().or(clipped.fade.as_ref())) {
        (Some(at), _) => {
            let set: CompositionObject = values(compositor, clipped, now)?.cast()?;
            Some(disc(compositor, at, clipped.values.at(Property::ClipRadius, now), c.scale(), &set)?)
        }
        (None, Some(fill)) => gradient(compositor, fill, size)?,
        (None, None) => None,
    };
    match brush {
        Some(brush) => {
            let masked = match clipped.masked.take() {
                Some(masked) => masked,
                None => Masked::new(compositor, &root)?,
            };
            masked.brush.SetMask(&brush)?;
            clipped.masked = Some(masked);
            root.SetClip(None::<&CompositionClip>)?;
            root.SetIsVisible(false)?;
        }
        None => {
            if let Some(masked) = clipped.masked.take() {
                masked.remove();
            }
            root.SetIsVisible(true)?;
        }
    }
    let shows: Visual = match &clipped.masked {
        Some(masked) => masked.sprite.cast()?,
        None => root.cast()?,
    };
    let clip = shaped(c, clipped, size, now)?;
    shows.SetClip(clip.as_ref())
}

// ------------ The Canvas's Calls ------------
// What the composed canvas routes here (a geometric clip, a mask, and the progress and radius values), what the
// scroll file asks (a viewport clip with its fading edges), a node let go, and moving values posed at a given instant.

// Sets a node's clip, routing a mask to the mask call and resetting a changed circle's radius.
pub(crate) fn apply(c: &mut Compose, id: NodeId, clip: &Clip) {
    if let Clip::Mask(fill) = clip {
        return mask(c, id, fill);
    }
    let mut clipped = take(c, id);
    if clipped.values.reshape(&clipped.shape, clip) {
        if let (Some(set), Clip::Circle { r, .. }) = (&clipped.set, clip) {
            let _ = set.StopAnimation(&HSTRING::from(RADIUS));
            noted("reset", set.InsertScalar(&HSTRING::from(RADIUS), *r));
        }
        clipped.clocks.retain(|(property, _, _)| *property != Property::ClipRadius);
    }
    (clipped.shape, clipped.fill) = (clip.clone(), None);
    noted("applied", refresh(c, &mut clipped));
    give(c, clipped);
}

// Sets a fill's alpha as a mask over a whole group, or removes it.
pub(crate) fn mask(c: &mut Compose, id: NodeId, fill: &Fill) {
    let mut clipped = take(c, id);
    (clipped.shape, clipped.fill) = (Clip::None, (*fill != Fill::None).then(|| fill.clone()));
    noted("masked", refresh(c, &mut clipped));
    give(c, clipped);
}

// Marks a node as a scroll viewport with an optional fading edge.
pub(crate) fn frame(c: &mut Compose, id: NodeId, fade: Option<Fill>) {
    let mut clipped = take(c, id);
    (clipped.viewport, clipped.fade) = (true, fade);
    noted("framed", refresh(c, &mut clipped));
    give(c, clipped);
}

// Forgets a node's clip and removes its masked sprite.
pub(crate) fn discard(c: &mut Compose, id: NodeId) {
    let clipped = take(c, id);
    drop_one(&clipped);
}

// Freezes every moving clip value where it stands at an instant and redraws it still.
pub(crate) fn pose(c: &mut Compose, now: Instant) {
    let moving: Vec<NodeId> =
        c.kept::<Clips>().nodes.values().filter(|clipped| clipped.set.is_some()).map(|clipped| clipped.id).collect();
    for id in moving {
        let mut clipped = take(c, id);
        clipped.values.radius = Driven::new(clipped.values.radius.at(now));
        clipped.values.progress = Driven::new(clipped.values.progress.at(now));
        clipped.clocks.clear();
        if let Some(set) = clipped.set.take() {
            for name in [RADIUS, PROGRESS] {
                let _ = set.StopAnimation(&HSTRING::from(name));
            }
        }
        noted("posed", refresh(c, &mut clipped));
        give(c, clipped);
    }
}

// Moves a clip's progress or radius, returning false for any other property.
pub(crate) fn animate(c: &mut Compose, id: NodeId, property: Property, value: f32, motion: &Motion) -> bool {
    if !matches!(property, Property::ClipProgress | Property::ClipRadius) {
        return false;
    }
    let mut clipped = take(c, id);
    let now = crate::clock::now();
    let leg = clipped.values.go(property, value, *motion, now);
    let name = if property == Property::ClipRadius { RADIUS } else { PROGRESS };
    clipped.clocks.retain(|(kept, _, _)| *kept != property);
    let driven = values(c.compositor(), &mut clipped, now).and_then(|set| match leg {
        Some(leg) => {
            if let Some(clock) = motion::drive(c.compositor(), &set, name, &leg, now)? {
                clipped.clocks.push((property, clock, leg.ends));
            }
            Ok(())
        }
        None => {
            let _ = set.StopAnimation(&HSTRING::from(name));
            set.InsertScalar(&HSTRING::from(name), value)
        }
    });
    noted("moved", driven);
    give(c, clipped);
    true
}

// ------------ Mirrors ------------
// A node that shows another node's drawing live, through a visual surface of the source's own container from its
// top-left corner at one to one, on a sprite that fills the node.

#[derive(Default)]
struct Mirrors {
    nodes: HashMap<u32, (NodeId, SpriteVisual, CompositionVisualSurface)>,
}

// Creates a sprite that shows another node's drawing live, or none when the node is not a mirror.
pub(crate) fn mirror_make(c: &mut Compose, id: NodeId, content: &Content) -> Option<Visual> {
    let Content::Mirror(source) = content else {
        return None;
    };
    let root = c.visual(*source)?;
    let compositor = c.compositor().clone();
    let made = (|| -> Result<(SpriteVisual, CompositionVisualSurface, Visual)> {
        let surface = compositor.CreateVisualSurface()?;
        surface.SetSourceVisual(&root)?;
        surface.SetSourceSize(root.Size()?)?;
        bind(&compositor, &surface, "SourceSize", "r.Size", "r", &root.cast()?)?;
        let brush = compositor.CreateSurfaceBrushWithSurface(&surface)?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        let sprite = compositor.CreateSpriteVisual()?;
        sprite.SetBrush(&brush)?;
        sprite.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })?;
        let visual = sprite.cast()?;
        Ok((sprite, surface, visual))
    })();
    match made {
        Ok((sprite, surface, visual)) => {
            c.kept::<Mirrors>().nodes.insert(id.index, (id, sprite, surface));
            Some(visual)
        }
        Err(error) => {
            noted("mirrored", Err(error));
            None
        }
    }
}

// Does nothing, as a mirror fills its node and needs no dressing.
pub(crate) fn mirror_dress(_c: &mut Compose, _id: NodeId, _content: &Content, _rect: Rect) {}

// Does nothing, as a mirror draws its source at one to one and needs no restyling.
pub(crate) fn mirror_restyle(_c: &mut Compose, _id: NodeId, _scale: f32) {}

// Moves nothing and returns false, as a mirror has no values of its own.
pub(crate) fn mirror_animate(
    _c: &mut Compose,
    _id: NodeId,
    _property: Property,
    _value: f32,
    _motion: &Motion,
) -> bool {
    false
}

// Forgets a node's mirror sprite and surface.
pub(crate) fn mirror_discard(c: &mut Compose, id: NodeId) {
    let mirrors = c.kept::<Mirrors>();
    if mirrors.nodes.get(&id.index).is_some_and(|(kept, _, _)| *kept == id) {
        mirrors.nodes.remove(&id.index);
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::Curve;
    use crate::motion::Timed;
    use crate::spring::Spring;

    use super::*;

    // ------------ Clips Tests ------------
    // The shapes' maths with no compositor: CSS corner fitting, one-sided rounding, the morph at its progress, the
    // circle's mask at its radius, the gradient line of each angle, and how the moving values reset and retarget.

    const WAVE: Timed = Timed { curve: Curve { x1: 0.3, y1: 0.6, x2: 0.25, y2: 1.0 }, ms: 750 };
    const BLACK: Color = Color { r: 0, g: 0, b: 0, a: 1.0 };

    fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn corners_are_fitted_as_css_fits_them_and_one_rounded_side_pushes_past_the_box() {
        assert_eq!(fit(Corners::all(9.0), 100.0, 40.0), Corners::all(9.0));
        assert_eq!(fit(Corners::all(30.0), 100.0, 40.0), Corners::all(20.0));
        let lopsided = fit(Corners { tl: 60.0, tr: 60.0, br: 0.0, bl: 0.0 }, 100.0, 300.0);
        assert_eq!(lopsided, Corners { tl: 50.0, tr: 50.0, br: 0.0, bl: 0.0 });
        assert_eq!(fit(Corners { tl: -3.0, ..Corners::all(4.0) }, 10.0, 10.0).tl, 0.0);
        assert_eq!(round(Corners::all(9.0), 100.0, 40.0), Round { x: 0.0, y: 0.0, w: 100.0, h: 40.0, r: 9.0 });
        let top = Corners { tl: 12.0, tr: 12.0, br: 0.0, bl: 0.0 };
        assert_eq!(round(top, 100.0, 40.0), Round { x: 0.0, y: 0.0, w: 100.0, h: 52.0, r: 12.0 });
        let bottom = Corners { tl: 0.0, tr: 0.0, br: 8.0, bl: 8.0 };
        assert_eq!(round(bottom, 100.0, 40.0), Round { x: 0.0, y: -8.0, w: 100.0, h: 48.0, r: 8.0 });
        let left = Corners { tl: 6.0, tr: 0.0, br: 0.0, bl: 6.0 };
        assert_eq!(round(left, 100.0, 40.0), Round { x: 0.0, y: 0.0, w: 106.0, h: 40.0, r: 6.0 });
        let right = Corners { tl: 0.0, tr: 6.0, br: 6.0, bl: 0.0 };
        assert_eq!(round(right, 100.0, 40.0), Round { x: -6.0, y: 0.0, w: 106.0, h: 40.0, r: 6.0 });
        let mixed = Corners { tl: 2.0, tr: 9.0, br: 4.0, bl: 0.0 };
        assert_eq!(round(mixed, 100.0, 40.0).r, 9.0);
    }

    #[test]
    fn a_morph_moves_its_rectangle_and_radius_with_its_progress() {
        let button = (at(0.0, 74.0, 200.0, 46.0), 12.0);
        let card = (at(0.0, 0.0, 414.0, 120.0), 12.0);
        assert_eq!(morph(button, card, 0.0, 1.0), Round { x: 0.0, y: 74.0, w: 200.0, h: 46.0, r: 12.0 });
        assert_eq!(morph(button, card, 1.0, 1.5), Round { x: 0.0, y: 0.0, w: 621.0, h: 180.0, r: 18.0 });
        let half = morph(button, card, 0.5, 1.0);
        assert!(near(half.y, 37.0) && near(half.w, 307.0) && near(half.h, 83.0) && near(half.r, 12.0), "{half:?}");
        let pour = (at(40.0, 30.0, 920.0, 540.0), 12.0);
        let window = (at(0.0, 0.0, 1000.0, 600.0), 9.0);
        let poured = morph(pour, window, 0.25, 2.0);
        assert!(near(poured.x, 60.0) && near(poured.w, 1880.0) && near(poured.r, 22.5), "{poured:?}");
        let tiny = morph((at(0.0, 0.0, 4.0, 4.0), 12.0), (at(0.0, 0.0, -8.0, 4.0), 12.0), 0.75, 1.0);
        assert_eq!((tiny.w, tiny.r), (0.0, 0.0));
        let [offset, size, radius] = morph_texts(button, card, 2.0);
        assert_eq!(
            offset,
            "Vector2((0.000000) + (0.000000) * c.ClipProgress, (148.000000) + (-148.000000) * c.ClipProgress)"
        );
        assert!(size.starts_with("Vector2(Max((400.000000) + (428.000000) * c.ClipProgress, 0)"), "{size}");
        assert!(radius.contains("(24.000000) + (0.000000) * c.ClipProgress"), "{radius}");
    }

    #[test]
    fn a_circles_mask_is_opaque_out_to_its_radius_in_device_px_and_gone_just_past_it() {
        let r = "Max(c.ClipRadius * (1.500000) / (0.999500), 0.01)";
        assert_eq!(reach_text(1.5), format!("Vector2({r}, {r})"));
        assert_eq!(reach(-4.0, 1.25), 0.01);
        for scale in [1.0f32, 1.25, 1.5, 1.75] {
            for radius in [1.0f32, 120.0, 1325.7, 2900.0] {
                let (opaque, gone) = (reach(radius, scale) * RIM, reach(radius, scale));
                assert!((opaque - radius * scale).abs() < 1e-3 * radius * scale, "{scale} {radius} {opaque}");
                assert!(gone - opaque <= (radius * scale * 0.0006).max(0.01), "{scale} {radius} {gone}");
            }
        }
    }

    #[test]
    fn a_new_circle_starts_from_its_own_radius_and_a_wave_runs_from_there() {
        let mut values = Values::default();
        let start = Instant::now();
        let wave = Clip::Circle { x: 30.0, y: 140.0, r: 0.0 };
        assert!(values.reshape(&Clip::None, &wave));
        assert!(!values.reshape(&wave, &wave));
        let leg = values.go(Property::ClipRadius, 1600.0, Motion::Timed(WAVE), start).unwrap();
        assert_eq!((leg.from, leg.to, leg.ends), (0.0, 1600.0, start + Duration::from_millis(750)));
        let midway = values.at(Property::ClipRadius, start + Duration::from_millis(375));
        assert!(near(midway, 1600.0 * WAVE.curve.y(0.5)), "{midway}");
        assert_eq!(values.at(Property::ClipRadius, start + Duration::from_secs(1)), 1600.0);
        let moved = Clip::Circle { x: 30.0, y: 196.0, r: 0.0 };
        assert!(values.reshape(&wave, &moved));
        assert_eq!(values.at(Property::ClipRadius, start + Duration::from_millis(375)), 0.0);
        assert!(values.go(Property::ClipRadius, 50.0, Motion::Instant, start).is_none());
        assert_eq!(values.at(Property::ClipRadius, start), 50.0);
        assert!(!values.reshape(&moved, &Clip::Rounded(Corners::all(9.0))));
        assert_eq!(values.at(Property::ClipRadius, start), 50.0);
    }

    #[test]
    fn the_progress_retargets_from_where_it_is_and_carries_a_springs_velocity() {
        let flow = Motion::Spring(Spring { stiffness: 260.0, damping: 24.0 });
        let mut values = Values::default();
        let start = Instant::now();
        let out = values.go(Property::ClipProgress, 1.0, flow, start).unwrap();
        assert_eq!((out.from, out.to, out.v0), (0.0, 1.0, 0.0));
        let caught = start + Duration::from_millis(120);
        let there = values.at(Property::ClipProgress, caught);
        assert!(there > 0.3 && there < 1.2, "{there}");
        let back = values.go(Property::ClipProgress, 0.0, flow, caught).unwrap();
        assert!(near(back.from, there) && back.v0 > 0.0, "{back:?}");
        assert_eq!(values.at(Property::ClipProgress, back.ends), 0.0);
        assert_eq!(values.at(Property::ClipRadius, caught), 0.0);
    }

    #[test]
    fn a_gradient_lies_along_the_css_gradient_line_and_its_stops_never_run_back() {
        let (start, end) = line(180.0, 200.0, 300.0);
        assert!(near(start.X, 100.0) && near(start.Y, 0.0) && near(end.X, 100.0) && near(end.Y, 300.0));
        let (start, end) = line(90.0, 200.0, 300.0);
        assert!(near(start.X, 0.0) && near(start.Y, 150.0) && near(end.X, 200.0) && near(end.Y, 150.0));
        let (start, end) = line(0.0, 200.0, 300.0);
        assert!(near(start.Y, 300.0) && near(end.Y, 0.0));
        let (start, end) = line(45.0, 100.0, 100.0);
        let half = 100.0 * std::f32::consts::FRAC_1_SQRT_2;
        assert!(near(end.X - start.X, 2.0 * half * std::f32::consts::FRAC_1_SQRT_2), "{start:?} {end:?}");
        assert!(near(start.Y - end.Y, end.X - start.X));
        let clear = Color { a: 0.0, ..BLACK };
        let art = [(0.0, clear), (0.38, Color { a: 0.55, ..BLACK }), (0.7, BLACK)];
        assert_eq!(ordered(&art), art);
        let tangled = [(0.0, clear), (0.6, BLACK), (0.4, BLACK), (1.4, clear)];
        let kept: Vec<f32> = ordered(&tangled).into_iter().map(|(at, _)| at).collect();
        assert_eq!(kept, [0.0, 0.6, 0.6, 1.0]);
        assert_eq!(tint(Color { r: 1, g: 2, b: 3, a: 0.55 }), windows::UI::Color { A: 140, R: 1, G: 2, B: 3 });
    }
}
