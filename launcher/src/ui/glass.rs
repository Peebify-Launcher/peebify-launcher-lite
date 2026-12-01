// ------------ Glass ------------
// Blurred, tinted panels over what lies behind them, and the content blur of a group.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Foundation::{IPropertyValue, PropertyValue};
use windows::Graphics::Effects::{
    IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectSource_Impl, IGraphicsEffect_Impl,
};
use windows::UI::Composition::{
    CompositionColorBrush, CompositionEffectBrush, CompositionEffectFactory, CompositionEffectSourceParameter,
    CompositionPropertySet, CompositionRoundedRectangleGeometry, CompositionSpriteShape, CompositionStretch,
    CompositionSurfaceBrush, Compositor, ContainerVisual, ICompositionSurface, ShapeVisual, SpriteVisual, Visual,
};
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_BORDER_MODE_HARD, D2D1_COLORMATRIX_ALPHA_MODE_PREMULTIPLIED};
use windows::Win32::Graphics::Direct2D::{
    CLSID_D2D1ColorMatrix, CLSID_D2D1GaussianBlur, CLSID_D2D1Saturation, D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED,
    D2D1_GAUSSIANBLUR_PROP_BORDER_MODE, D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION, D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION,
    D2D1_SATURATION_PROP_SATURATION,
};
use windows::Win32::System::WinRT::Graphics::Direct2D::{
    IGraphicsEffectD2D1Interop, IGraphicsEffectD2D1Interop_Impl, GRAPHICS_EFFECT_PROPERTY_MAPPING,
    GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT,
};
use windows::core::{Error, IInspectable, Interface, Result, GUID, HSTRING, PCWSTR};
use windows_collections::IIterable;
use windows_core::implement;
use windows_numerics::{Vector2, Vector3};

use crate::compose::{self, Compose, Rim};
use crate::look::{Border, BoxLook, Content, Corners, Shadow};
use crate::scene::{NodeId, Property};
use crate::spring::Motion;
use crate::text::Drawn;
use crate::{devices, Color, Rect};

pub(crate) const BLUR_AMOUNT: &str = "Blur.BlurAmount";
const SATURATION: &str = "Saturate.Saturation";
const SOURCE: &str = "Source";
const LIT: &str = "Clamp(p.Glass, 0, 1)";
const CLEAR: Color = Color { r: 0, g: 0, b: 0, a: 0.0 };

static KEYS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq)]
pub struct GlassLook {
    pub blur: f32,
    pub saturate: f32,
    pub brightness: f32,
    pub tint: Color,
    pub border: Option<Border>,
    pub radius: Corners,
    pub shadows: Vec<Shadow>,
}

// ------------ The Glass Rule ------------
// One glass value from 0 to 1 fades a panel's tint, border and shadow and grows its blur and saturation.
// Saturation is always followed by the brightness matrix, which clamps colour to alpha as CSS does.

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Lit {
    pub alpha: f32,
    pub blur: f32,
    pub saturate: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Graph {
    Blur,
    Bright(u32),
}

// Returns the alpha, blur and saturation a look has at a glass value, clamped from 0 to 1.
pub(crate) fn lit(look: &GlassLook, glass: f32, scale: f32) -> Lit {
    let glass = glass.clamp(0.0, 1.0);
    Lit { alpha: glass, blur: look.blur.max(0.0) * scale * glass, saturate: 1.0 + (look.saturate - 1.0) * glass }
}

// Returns the compositor expressions for blur and saturation driven by the tied glass value.
pub(crate) fn spoken(look: &GlassLook, scale: f32) -> (String, String) {
    let blur = format!("{} * {LIT}", compose::number(look.blur.max(0.0) * scale));
    let saturate = format!("1 + {} * {LIT}", compose::number(look.saturate - 1.0));
    (blur, saturate)
}

// Returns the effect graph a look needs, or none when it has no blur and so no backdrop.
pub(crate) fn graph(look: &GlassLook) -> Option<Graph> {
    if look.blur <= 0.0 {
        None
    } else if look.brightness != 1.0 || look.saturate != 1.0 {
        Some(Graph::Bright(look.brightness.to_bits()))
    } else {
        Some(Graph::Blur)
    }
}

// ------------ Effect Descriptions ------------
// The Direct2D effects the compositor compiles, described by COM objects of our own.
// The saturation is the CSS saturate matrix on gamma-encoded values, good for amounts up to 2.

#[derive(Clone, Copy, Debug, PartialEq)]
enum Prop {
    Float(f32),
    Count(u32),
    Flag(bool),
    Matrix([f32; 20]),
}

#[implement(IGraphicsEffect, IGraphicsEffectSource, IGraphicsEffectD2D1Interop)]
struct Effect {
    name: Mutex<HSTRING>,
    clsid: GUID,
    props: Vec<Prop>,
    named: &'static [(&'static str, u32)],
    source: IGraphicsEffectSource,
}

const BLUR_NAMES: &[(&str, u32)] = &[
    ("BlurAmount", D2D1_GAUSSIANBLUR_PROP_STANDARD_DEVIATION.0 as u32),
    ("Optimization", D2D1_GAUSSIANBLUR_PROP_OPTIMIZATION.0 as u32),
    ("BorderMode", D2D1_GAUSSIANBLUR_PROP_BORDER_MODE.0 as u32),
];
const SATURATE_NAMES: &[(&str, u32)] = &[("Saturation", D2D1_SATURATION_PROP_SATURATION.0 as u32)];

// Builds one effect description over a source with its Direct2D id, properties and names.
fn effect(
    name: &str,
    clsid: GUID,
    props: Vec<Prop>,
    named: &'static [(&'static str, u32)],
    source: IGraphicsEffectSource,
) -> IGraphicsEffect {
    Effect { name: Mutex::new(HSTRING::from(name)), clsid, props, named, source }.into()
}

// Describes a balanced Gaussian blur with hard borders over the source, starting at no blur.
fn blurred(source: IGraphicsEffectSource) -> IGraphicsEffect {
    let optimized = D2D1_GAUSSIANBLUR_OPTIMIZATION_BALANCED.0 as u32;
    let props = vec![Prop::Float(0.0), Prop::Count(optimized), Prop::Count(D2D1_BORDER_MODE_HARD.0 as u32)];
    effect("Blur", CLSID_D2D1GaussianBlur, props, BLUR_NAMES, source)
}

// Describes a saturation effect over the source, starting at no change.
fn saturated(source: IGraphicsEffectSource) -> IGraphicsEffect {
    effect("Saturate", CLSID_D2D1Saturation, vec![Prop::Float(1.0)], SATURATE_NAMES, source)
}

// Returns the colour matrix that scales red, green and blue by the amount and keeps alpha.
pub(crate) fn brightness(by: f32) -> [f32; 20] {
    let mut matrix = [0.0; 20];
    for (at, value) in [(0, by), (5, by), (10, by), (15, 1.0)] {
        matrix[at] = value;
    }
    matrix
}

// Describes the premultiplied brightness colour matrix over the source, clamping its output.
fn brightened(source: IGraphicsEffectSource, by: f32) -> IGraphicsEffect {
    let alpha = D2D1_COLORMATRIX_ALPHA_MODE_PREMULTIPLIED.0 as u32;
    let props = vec![Prop::Matrix(brightness(by)), Prop::Count(alpha), Prop::Flag(true)];
    effect("Bright", CLSID_D2D1ColorMatrix, props, &[], source)
}

impl IGraphicsEffectSource_Impl for Effect_Impl {}

impl IGraphicsEffect_Impl for Effect_Impl {
    // Returns the name the compositor knows this effect by.
    fn Name(&self) -> Result<HSTRING> {
        Ok(self.name.lock().map(|name| name.clone()).unwrap_or_default())
    }

    // Renames the effect as the compositor asks.
    fn SetName(&self, name: &HSTRING) -> Result<()> {
        if let Ok(mut kept) = self.name.lock() {
            *kept = name.clone();
        }
        Ok(())
    }
}

impl IGraphicsEffectD2D1Interop_Impl for Effect_Impl {
    // Returns the Direct2D effect id this description stands for.
    fn GetEffectId(&self) -> Result<GUID> {
        Ok(self.clsid)
    }

    // Maps an animatable property name to its Direct2D index, failing for names it does not know.
    fn GetNamedPropertyMapping(
        &self,
        name: &PCWSTR,
        index: *mut u32,
        mapping: *mut GRAPHICS_EFFECT_PROPERTY_MAPPING,
    ) -> Result<()> {
        let wanted = unsafe { name.to_string() }.unwrap_or_default();
        let found = self.named.iter().find(|(known, _)| known.eq_ignore_ascii_case(&wanted));
        match found {
            Some((_, at)) if !index.is_null() && !mapping.is_null() => {
                unsafe {
                    *index = *at;
                    *mapping = GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT;
                }
                Ok(())
            }
            _ => Err(Error::from_hresult(E_INVALIDARG)),
        }
    }

    // Returns how many properties the effect description carries.
    fn GetPropertyCount(&self) -> Result<u32> {
        Ok(self.props.len() as u32)
    }

    // Returns one property boxed as the value type Direct2D expects, failing past the last.
    fn GetProperty(&self, index: u32) -> Result<IPropertyValue> {
        let prop = self.props.get(index as usize).ok_or_else(|| Error::from_hresult(E_INVALIDARG))?;
        let boxed: IInspectable = match *prop {
            Prop::Float(value) => PropertyValue::CreateSingle(value)?,
            Prop::Count(value) => PropertyValue::CreateUInt32(value)?,
            Prop::Flag(value) => PropertyValue::CreateBoolean(value)?,
            Prop::Matrix(values) => PropertyValue::CreateSingleArray(&values)?,
        };
        boxed.cast()
    }

    // Returns the effect's one source, failing for any other index.
    fn GetSource(&self, index: u32) -> Result<IGraphicsEffectSource> {
        match index {
            0 => Ok(self.source.clone()),
            _ => Err(Error::from_hresult(E_INVALIDARG)),
        }
    }

    // Returns one, since every effect here takes a single source.
    fn GetSourceCount(&self) -> Result<u32> {
        Ok(1)
    }
}

// ------------ Effect Factories ------------
// One factory per graph for the process's compositor, made on first use and made again for a new compositor.

struct Factories {
    compositor: Compositor,
    made: HashMap<Graph, CompositionEffectFactory>,
}

thread_local! {
    static FACTORIES: RefCell<Option<Factories>> = const { RefCell::new(None) };
}

// Returns the effect factory for a graph, made once per compositor and reused after.
fn factory(compositor: &Compositor, graph: Graph) -> Result<CompositionEffectFactory> {
    let kept = FACTORIES.with(|kept| {
        let kept = kept.try_borrow().ok()?;
        kept.as_ref().filter(|kept| kept.compositor == *compositor)?.made.get(&graph).cloned()
    });
    if let Some(kept) = kept {
        return Ok(kept);
    }
    let source: IGraphicsEffectSource = CompositionEffectSourceParameter::Create(&HSTRING::from(SOURCE))?.cast()?;
    let blur = blurred(source);
    let (top, names) = match graph {
        Graph::Blur => (blur, vec![BLUR_AMOUNT]),
        Graph::Bright(bits) => {
            (brightened(saturated(blur.cast()?).cast()?, f32::from_bits(bits)), vec![BLUR_AMOUNT, SATURATION])
        }
    };
    let names: IIterable<HSTRING> = names.into_iter().map(HSTRING::from).collect::<Vec<_>>().into();
    let made = compositor.CreateEffectFactoryWithProperties(&top, &names)?;
    FACTORIES.with(|kept| {
        let Ok(mut kept) = kept.try_borrow_mut() else {
            return;
        };
        if kept.as_ref().is_none_or(|kept| kept.compositor != *compositor) {
            *kept = Some(Factories { compositor: compositor.clone(), made: HashMap::new() });
        }
        if let Some(kept) = kept.as_mut() {
            kept.made.insert(graph, made.clone());
        }
    });
    Ok(made)
}

// Makes a blur brush for a group's content blur from the shared blur factory.
pub(crate) fn blurring(compositor: &Compositor) -> Result<CompositionEffectBrush> {
    factory(compositor, Graph::Blur)?.CreateBrush()
}

// ------------ Panels ------------
// A panel's shadow sits outside its rounded clip, and its backdrop, tint and border line inside it.
// Its glass value is either still or tied to the values its node moves.

struct Backdrop {
    sprite: SpriteVisual,
    brush: CompositionEffectBrush,
    graph: Graph,
}

struct Pane {
    id: NodeId,
    key: u64,
    root: ContainerVisual,
    clipped: ContainerVisual,
    shadow: SpriteVisual,
    cast: CompositionSurfaceBrush,
    backdrop: Option<Backdrop>,
    tint: SpriteVisual,
    color: CompositionColorBrush,
    rim: ShapeVisual,
    whole: CompositionRoundedRectangleGeometry,
    inner: CompositionRoundedRectangleGeometry,
    line: CompositionSpriteShape,
    edge: CompositionColorBrush,
    look: Option<GlassLook>,
    size: (i32, i32),
    glass: f32,
    tied: Option<CompositionPropertySet>,
}

#[derive(Default)]
struct Panes(HashMap<u32, Pane>);

impl Panes {
    // Returns the panel kept for a node, only when it still belongs to that same node.
    fn get(&mut self, id: NodeId) -> Option<&mut Pane> {
        self.0.get_mut(&id.index).filter(|pane| pane.id == id)
    }
}

impl Pane {
    // Builds a panel's visuals: shadow under a rounded clip holding the tint and border, with no backdrop yet.
    fn new(compositor: &Compositor, id: NodeId) -> Result<Pane> {
        let (root, clipped) = (compositor.CreateContainerVisual()?, compositor.CreateContainerVisual()?);
        let (shadow, cast) = (compositor.CreateSpriteVisual()?, compositor.CreateSurfaceBrush()?);
        cast.SetStretch(CompositionStretch::None)?;
        cast.SetHorizontalAlignmentRatio(0.0)?;
        cast.SetVerticalAlignmentRatio(0.0)?;
        shadow.SetBrush(&cast)?;
        let (tint, color) = (compositor.CreateSpriteVisual()?, compositor.CreateColorBrush()?);
        tint.SetBrush(&color)?;
        let rim = compositor.CreateShapeVisual()?;
        let (whole, inner) =
            (compositor.CreateRoundedRectangleGeometry()?, compositor.CreateRoundedRectangleGeometry()?);
        let (line, edge) = (compositor.CreateSpriteShapeWithGeometry(&inner)?, compositor.CreateColorBrush()?);
        line.SetStrokeBrush(&edge)?;
        rim.Shapes()?.Append(&line)?;
        let inside = clipped.Children()?;
        inside.InsertAtTop(&tint)?;
        inside.InsertAtTop(&rim)?;
        let children = root.Children()?;
        children.InsertAtTop(&shadow)?;
        children.InsertAtTop(&clipped)?;
        let key = devices::pane_key(KEYS.fetch_add(1, Ordering::Relaxed));
        Ok(Pane {
            id,
            key,
            root,
            clipped,
            shadow,
            cast,
            backdrop: None,
            tint,
            color,
            rim,
            whole,
            inner,
            line,
            edge,
            look: None,
            size: (0, 0),
            glass: 1.0,
            tied: None,
        })
    }

    // Sizes and colours the panel for a look and box, reshaping its clip, border and backdrop.
    fn dress(&mut self, compositor: &Compositor, look: &GlassLook, size: (i32, i32), scale: f32) -> Result<()> {
        let (wide, tall) = (size.0 as f32, size.1 as f32);
        let area = Vector2 { X: wide, Y: tall };
        let radii = compose::fit(&look.radius, size, scale);
        self.root.SetSize(area)?;
        self.clipped.SetSize(area)?;
        self.tint.SetSize(area)?;
        self.rim.SetSize(area)?;
        let outline = compose::shaped(compositor, &self.whole, wide, tall, radii)?;
        self.clipped.SetClip(&compositor.CreateGeometricClipWithGeometry(&outline)?)?;
        self.color.SetColor(compose::tint(look.tint))?;
        self.edge.SetColor(compose::tint(look.border.map_or(CLEAR, |border| border.color)))?;
        let thick = look.border.map_or(1.0, |border| compose::stroke(border.width, scale));
        let rim = Rim { inner: &self.inner, size: (wide, tall), radii, border: look.border.as_ref(), thick };
        compose::rimmed(compositor, &self.line, rim)?;
        self.behind(compositor, look, area)?;
        (self.look, self.size) = (Some(look.clone()), size);
        Ok(())
    }

    // Swaps the backdrop when the look needs another graph, or drops it when there is no blur, and sizes it.
    fn behind(&mut self, compositor: &Compositor, look: &GlassLook, area: Vector2) -> Result<()> {
        let wanted = graph(look);
        if self.backdrop.as_ref().map(|backdrop| backdrop.graph) != wanted {
            if let Some(gone) = self.backdrop.take() {
                self.clipped.Children()?.Remove(&gone.sprite)?;
            }
            if let Some(graph) = wanted {
                let brush = factory(compositor, graph)?.CreateBrush()?;
                brush.SetSourceParameter(&HSTRING::from(SOURCE), &compositor.CreateBackdropBrush()?)?;
                let sprite = compositor.CreateSpriteVisual()?;
                sprite.SetBrush(&brush)?;
                self.clipped.Children()?.InsertAtBottom(&sprite)?;
                self.backdrop = Some(Backdrop { sprite, brush, graph });
            }
        }
        match &self.backdrop {
            Some(backdrop) => backdrop.sprite.SetSize(area),
            None => Ok(()),
        }
    }

    // Puts the drawn shadow surface outside the panel at its offset, or clears it when none was drawn.
    fn shade(&self, drawn: Option<&Drawn>) -> Result<()> {
        let Some(drawn) = drawn else {
            return self.cast.SetSurface(None::<&ICompositionSurface>);
        };
        self.cast.SetSurface(&drawn.surface)?;
        self.shadow.SetOffset(Vector3 { X: drawn.left as f32, Y: drawn.top as f32, Z: 0.0 })?;
        self.shadow.SetSize(Vector2 { X: drawn.width as f32, Y: drawn.height as f32 })
    }

    // Applies the glass value to opacity, blur and saturation, as expressions when tied or as fixed values.
    fn settle(&self, compositor: &Compositor, scale: f32) -> Result<()> {
        let Some(look) = &self.look else {
            return Ok(());
        };
        let faded: [Visual; 3] = [self.tint.cast()?, self.rim.cast()?, self.shadow.cast()?];
        let saturates = self.backdrop.as_ref().is_some_and(|backdrop| backdrop.graph != Graph::Blur);
        if let Some(set) = &self.tied {
            for visual in &faded {
                compose::express(compositor, set, visual, "Opacity", LIT)?;
            }
            let Some(backdrop) = &self.backdrop else {
                return Ok(());
            };
            let (blur, saturate) = spoken(look, scale);
            compose::express(compositor, set, &backdrop.brush, BLUR_AMOUNT, &blur)?;
            if saturates {
                compose::express(compositor, set, &backdrop.brush, SATURATION, &saturate)?;
            }
            return Ok(());
        }
        let now = lit(look, self.glass, scale);
        for visual in &faded {
            compose::halt(visual, "Opacity");
            visual.SetOpacity(now.alpha)?;
        }
        let Some(backdrop) = &self.backdrop else {
            return Ok(());
        };
        compose::halt(&backdrop.brush, BLUR_AMOUNT);
        compose::halt(&backdrop.brush, SATURATION);
        let values = backdrop.brush.Properties()?;
        values.InsertScalar(&HSTRING::from(BLUR_AMOUNT), now.blur)?;
        if saturates {
            values.InsertScalar(&HSTRING::from(SATURATION), now.saturate)?;
        }
        Ok(())
    }
}

// Logs an error saying what could not be done to a glass panel, when the step failed.
fn complain(what: &str, result: Result<()>) {
    if let Err(error) = result {
        log::error!("A glass panel could not be {what}: {error}");
    }
}

// Draws the panel's outer shadows and dresses it for its look and size, then applies its glass value.
fn dressed(c: &mut Compose, id: NodeId, look: &GlassLook, size: (i32, i32)) -> Result<()> {
    let (compositor, scale) = (c.compositor().clone(), c.scale());
    let Some(key) = c.kept::<Panes>().get(id).map(|pane| pane.key) else {
        return Ok(());
    };
    let shadows = look.shadows.iter().filter(|shadow| !shadow.inset).copied().collect();
    let boxed = BoxLook { radius: look.radius, shadows, ..BoxLook::default() };
    let drawn = c.devices().and_then(|mut devices| compose::draw_shadow(&mut devices, key, &boxed, size, scale).ok());
    let Some(pane) = c.kept::<Panes>().get(id) else {
        return Ok(());
    };
    pane.dress(&compositor, look, size, scale)?;
    pane.shade(drawn.flatten().as_ref())?;
    pane.settle(&compositor, scale)
}

// Sets the panel's still glass value, untying it from any moving values.
pub(crate) fn show(c: &mut Compose, id: NodeId, glass: f32) {
    let (compositor, scale) = (c.compositor().clone(), c.scale());
    if let Some(pane) = c.kept::<Panes>().get(id) {
        (pane.glass, pane.tied) = (glass, None);
        complain("faded", pane.settle(&compositor, scale));
    }
}

// Ties the panel's glass value to a property set its node moves on the compositor.
pub(crate) fn tie(c: &mut Compose, id: NodeId, values: &CompositionPropertySet) {
    let (compositor, scale) = (c.compositor().clone(), c.scale());
    if let Some(pane) = c.kept::<Panes>().get(id) {
        pane.tied = Some(values.clone());
        complain("set in motion", pane.settle(&compositor, scale));
    }
}

// ------------ On The Canvas ------------
// What a glass panel is on the compositor: its visual made, dressed for its box, restyled for a new scale or new
// devices, a value it takes itself, and its objects let go. The composed canvas calls these; this file owns them.

// Makes a glass panel's visual and keeps it, logging and returning none when that fails.
pub(crate) fn make(c: &mut Compose, id: NodeId, _content: &Content) -> Option<Visual> {
    match Pane::new(c.compositor(), id) {
        Ok(pane) => {
            let visual = pane.root.cast().ok();
            c.kept::<Panes>().0.insert(id.index, pane);
            visual
        }
        Err(error) => {
            log::error!("A glass panel could not be made: {error}");
            None
        }
    }
}

// Dresses the panel for its glass look and the laid box.
pub(crate) fn dress(c: &mut Compose, id: NodeId, content: &Content, rect: Rect) {
    if let Content::Glass(look) = content {
        complain("dressed", dressed(c, id, look, (rect.w as i32, rect.h as i32)));
    }
}

// Dresses the panel again with its last look and size, for a new scale or new devices.
pub(crate) fn restyle(c: &mut Compose, id: NodeId, _scale: f32) {
    let Some((look, size)) = c.kept::<Panes>().get(id).and_then(|pane| Some((pane.look.clone()?, pane.size))) else {
        return;
    };
    complain("restyled", dressed(c, id, &look, size));
}

// Animates nothing and returns false, since a video node has no animated properties.
pub(crate) fn animate(_c: &mut Compose, _id: NodeId, _property: Property, _value: f32, _motion: &Motion) -> bool {
    false
}

// Lets the panel go and forgets its shadow drawing on the current devices.
pub(crate) fn discard(c: &mut Compose, id: NodeId) {
    let Some(pane) = c.kept::<Panes>().0.remove(&id.index) else {
        return;
    };
    if let Some(generation) = c.devices().as_mut().and_then(|devices| devices.current()) {
        generation.forget(pane.key);
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Glass Tests ------------
    // The glass rule, its compositor expressions, the effect descriptions and one pixel on a software device.

    fn look(blur: f32, saturate: f32, brightness: f32) -> GlassLook {
        GlassLook {
            blur,
            saturate,
            brightness,
            tint: Color { r: 18, g: 18, b: 22, a: 0.6 },
            border: None,
            radius: Corners::all(9.0),
            shadows: Vec::new(),
        }
    }

    #[test]
    fn one_glass_value_fades_tint_border_shadow_blur_and_saturation_together() {
        let panel = look(20.0, 1.8, 1.0);
        assert_eq!(lit(&panel, 1.0, 1.5), Lit { alpha: 1.0, blur: 30.0, saturate: 1.8 });
        assert_eq!(lit(&panel, 0.0, 1.5), Lit { alpha: 0.0, blur: 0.0, saturate: 1.0 });
        let half = lit(&panel, 0.5, 1.0);
        assert_eq!((half.alpha, half.blur), (0.5, 10.0));
        assert!((half.saturate - 1.4).abs() < 1e-6);
        assert_eq!(lit(&panel, 1.4, 1.0), lit(&panel, 1.0, 1.0));
        assert_eq!(lit(&panel, -0.2, 1.0), lit(&panel, 0.0, 1.0));
        let (blur, saturate) = spoken(&panel, 1.5);
        assert_eq!(blur, "(30.000000) * Clamp(p.Glass, 0, 1)");
        assert_eq!(saturate, "1 + (0.800000) * Clamp(p.Glass, 0, 1)");
    }

    #[test]
    fn a_look_asks_only_for_the_effects_it_shows() {
        assert_eq!(graph(&look(0.0, 1.8, 1.0)), None);
        assert_eq!(graph(&look(10.0, 1.0, 1.0)), Some(Graph::Blur));
        assert_eq!(graph(&look(20.0, 1.8, 1.0)), Some(Graph::Bright(1.0f32.to_bits())));
        assert_eq!(graph(&look(0.5, 1.8, 1.25)), Some(Graph::Bright(1.25f32.to_bits())));
        let matrix = brightness(1.25);
        assert_eq!((matrix[0], matrix[5], matrix[10], matrix[15]), (1.25, 1.25, 1.25, 1.0));
        assert_eq!(matrix.iter().filter(|value| **value != 0.0).count(), 4);
    }

    #[test]
    fn an_effect_tells_the_compositor_its_kind_values_and_names() {
        let source: IGraphicsEffectSource =
            CompositionEffectSourceParameter::Create(&HSTRING::from(SOURCE)).unwrap().cast().unwrap();
        let blur = blurred(source);
        assert_eq!(blur.Name().unwrap(), "Blur");
        let interop: IGraphicsEffectD2D1Interop = blur.cast().unwrap();
        let (mut index, mut mapping) = (9, GRAPHICS_EFFECT_PROPERTY_MAPPING(-1));
        let name: Vec<u16> = "blurAmount".encode_utf16().chain([0]).collect();
        unsafe {
            assert_eq!(interop.GetEffectId().unwrap(), CLSID_D2D1GaussianBlur);
            assert_eq!((interop.GetPropertyCount().unwrap(), interop.GetSourceCount().unwrap()), (3, 1));
            interop.GetNamedPropertyMapping(PCWSTR(name.as_ptr()), &mut index, &mut mapping).unwrap();
            assert_eq!((index, mapping), (0, GRAPHICS_EFFECT_PROPERTY_MAPPING_DIRECT));
            let border = interop.GetProperty(2).unwrap();
            assert_eq!(border.GetUInt32().unwrap(), D2D1_BORDER_MODE_HARD.0 as u32);
            assert!(interop.GetProperty(3).is_err() && interop.GetSource(1).is_err());
        }
        let bright: IGraphicsEffectD2D1Interop =
            brightened(saturated(blur.cast().unwrap()).cast().unwrap(), 1.25).cast().unwrap();
        let matrix: IPropertyValue = unsafe { bright.GetProperty(0) }.unwrap();
        let mut values = windows_core::Array::<f32>::new();
        matrix.GetSingleArray(&mut values).unwrap();
        assert_eq!(&values[..], &brightness(1.25)[..]);
    }

    fn through(effects: &[(GUID, Vec<Prop>)], pixel: [u8; 4]) -> [u8; 4] {
        use windows::Win32::Graphics::Direct2D::Common::{
            D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COMPOSITE_MODE_SOURCE_COPY, D2D1_PIXEL_FORMAT, D2D_SIZE_U,
        };
        use windows::Win32::Graphics::Direct2D::*;
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
        use windows::Win32::Graphics::Direct3D11::{
            D3D11CreateDevice, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
        };
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
        use windows::Win32::Graphics::Dxgi::IDXGIDevice;
        type Create = unsafe extern "system" fn(
            D2D1_FACTORY_TYPE,
            *const GUID,
            *const D2D1_FACTORY_OPTIONS,
            *mut *mut std::ffi::c_void,
        ) -> windows::core::HRESULT;
        let found = crate::thread::find_function("d2d1.dll", "D2D1CreateFactory").unwrap();
        let create = unsafe { std::mem::transmute::<usize, Create>(found) };
        let (options, mut raw) = (D2D1_FACTORY_OPTIONS::default(), std::ptr::null_mut());
        unsafe { create(D2D1_FACTORY_TYPE_SINGLE_THREADED, &ID2D1Factory1::IID, &options, &mut raw) }.ok().unwrap();
        let factory = unsafe { ID2D1Factory1::from_raw(raw) };
        let (mut d3d, flags, version) = (None, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION);
        let warp = D3D_DRIVER_TYPE_WARP;
        let none = Default::default();
        unsafe { D3D11CreateDevice(None, warp, none, flags, None, version, Some(&mut d3d), None, None) }.unwrap();
        let dxgi: IDXGIDevice = d3d.unwrap().cast().unwrap();
        let device = unsafe { factory.CreateDevice(&dxgi) }.unwrap();
        let context = unsafe { device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }.unwrap();
        let format = D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED };
        let made = |options| D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: format,
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: options,
            colorContext: std::mem::ManuallyDrop::new(None),
        };
        let premultiplied = |channel: u8| ((u32::from(channel) * u32::from(pixel[3]) + 127) / 255) as u8;
        let stored = [premultiplied(pixel[2]), premultiplied(pixel[1]), premultiplied(pixel[0]), pixel[3]];
        let size = D2D_SIZE_U { width: 1, height: 1 };
        unsafe {
            let plain = made(D2D1_BITMAP_OPTIONS_NONE);
            let source = context.CreateBitmap(size, Some(stored.as_ptr() as _), 4, &plain).unwrap();
            let drawn = D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
            let target = context.CreateBitmap(size, None, 0, &made(drawn)).unwrap();
            let read = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
            let copy = context.CreateBitmap(size, None, 0, &made(read)).unwrap();
            let mut last: Option<ID2D1Effect> = None;
            for (clsid, props) in effects {
                let made = context.CreateEffect(clsid).unwrap();
                match &last {
                    Some(before) => made.SetInput(0, &before.GetOutput().unwrap(), true),
                    None => made.SetInput(0, &source, true),
                }
                for (index, prop) in props.iter().enumerate() {
                    let (kind, bytes): (D2D1_PROPERTY_TYPE, Vec<u8>) = match prop {
                        Prop::Float(value) => (D2D1_PROPERTY_TYPE_FLOAT, value.to_le_bytes().to_vec()),
                        Prop::Count(value) => (D2D1_PROPERTY_TYPE_ENUM, value.to_le_bytes().to_vec()),
                        Prop::Flag(value) => (D2D1_PROPERTY_TYPE_BOOL, u32::from(*value).to_le_bytes().to_vec()),
                        Prop::Matrix(values) => {
                            let bytes = values.iter().flat_map(|value| value.to_le_bytes()).collect();
                            (D2D1_PROPERTY_TYPE_MATRIX_5X4, bytes)
                        }
                    };
                    made.SetValue(index as u32, kind, &bytes).unwrap();
                }
                last = Some(made);
            }
            context.SetTarget(&target);
            context.BeginDraw();
            context.Clear(None);
            let output = last.unwrap().GetOutput().unwrap();
            let nearest = D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR;
            context.DrawImage(&output, None, None, nearest, D2D1_COMPOSITE_MODE_SOURCE_COPY);
            context.EndDraw(None, None).unwrap();
            copy.CopyFromBitmap(None, &target, None).unwrap();
            let mapped = copy.Map(D2D1_MAP_OPTIONS_READ).unwrap();
            let bits = std::slice::from_raw_parts(mapped.bits, 4);
            let pixel = [bits[2], bits[1], bits[0], bits[3]];
            copy.Unmap().unwrap();
            pixel
        }
    }

    #[test]
    fn the_saturation_is_the_css_matrix_and_the_matrix_after_it_keeps_colour_within_alpha() {
        let saturate = |amount: f32| (CLSID_D2D1Saturation, vec![Prop::Float(amount)]);
        let clamp = (CLSID_D2D1ColorMatrix, vec![Prop::Matrix(brightness(1.0)), Prop::Count(1), Prop::Flag(true)]);
        assert_eq!(through(&[saturate(1.0)], [200, 80, 40, 255]), [200, 80, 40, 255]);
        assert_eq!(through(&[saturate(1.8)], [200, 80, 40, 255]), [255, 62, 0, 255]);
        assert_eq!(through(&[saturate(1.8)], [40, 120, 220, 255]), [0, 128, 255, 255]);
        assert_eq!(through(&[saturate(0.5)], [200, 80, 40, 255]), [151, 91, 71, 255]);
        assert_eq!(through(&[saturate(1.8)], [200, 80, 40, 128]), [139, 31, 0, 128]);
        assert_eq!(through(&[saturate(1.8), clamp.clone()], [200, 80, 40, 128]), [128, 31, 0, 128]);
        assert_eq!(through(&[saturate(1.8), clamp], [200, 80, 40, 255]), [255, 62, 0, 255]);
    }
}
