// ------------ Composed Canvas ------------
// A scene's nodes as compositor objects: a container per node in sibling order, box shapes, sprites and part visuals.
// Every value, state look and content blur runs on the compositor, and the pen draws text and shadows.

use std::any::{Any, TypeId};
use std::cell::{RefCell, RefMut};
use std::collections::HashMap;
use std::f32::consts::PI;
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::rc::Rc;
use std::time::Instant;

use windows::Graphics::{IGeometrySource2D, IGeometrySource2D_Impl};
use windows::UI::Composition::{
    CompositionBorderMode, CompositionBrush, CompositionColorBrush, CompositionColorGradientStopCollection,
    CompositionEffectBrush, CompositionGeometry, CompositionGradientExtendMode, CompositionMappingMode,
    CompositionObject, CompositionPath, CompositionPropertySet, CompositionRoundedRectangleGeometry,
    CompositionSpriteShape, CompositionStretch, CompositionSurfaceBrush, Compositor, ContainerVisual,
    ICompositionSurface, LayerVisual, ShapeVisual, SpriteVisual, Visual,
};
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
use windows::core::{Error, Interface, Ref, Result, GUID, HRESULT, HSTRING};
use windows_core::implement;
use windows_numerics::{Matrix3x2, Vector2, Vector3};

use crate::devices::{Devices, Generation, Health};
use crate::event::States;
use crate::flush::{Canvas, Channel, Ink, Painted};
use crate::look::{Border, BoxLook, Clip, Content, Corners, Fill, Sides};
use crate::motion::{self, Clock};
use crate::scene::{resting, NodeId, Property};
use crate::spring::{Leg, Motion};
use crate::text::{Drawn, Text};
use crate::thread::find_function;
use crate::{clip, field, glass, image, path, scroll, video, Color, Px, Rect};

const CHANNELS: usize = 15;
const NAMES: [&str; CHANNELS] = [
    "Opacity",
    "OffsetX",
    "OffsetY",
    "Scale",
    "ScaleX",
    "ScaleY",
    "Rotation",
    "EdgeLeft",
    "EdgeRight",
    "ClipProgress",
    "ClipRadius",
    "Glass",
    "Blur",
    "Hover",
    "Press",
];
const OPACITY: u8 = 1;
const OFFSET: u8 = 2;
const SCALE: u8 = 4;
const ROTATION: u8 = 8;
const EDGES: u8 = 16;
const COLORS: u8 = 32;
const GLASS: u8 = 64;
const BLUR: u8 = 128;
const EVERY: u8 = 255;

// ------------ The Part Files ------------
// What a node of each drawn kind hands to its own file: making its visual, dressing it for its box, restyling it for
// a new scale or new devices, taking a change of a value itself, and letting it go.

#[derive(Clone, Copy)]
struct Parts {
    make: fn(&mut Compose, NodeId, &Content) -> Option<Visual>,
    dress: fn(&mut Compose, NodeId, &Content, Rect),
    restyle: fn(&mut Compose, NodeId, f32),
    animate: fn(&mut Compose, NodeId, Property, f32, &Motion) -> bool,
    discard: fn(&mut Compose, NodeId),
}

macro_rules! parts {
    ($file:ident) => {
        Parts {
            make: $file::make,
            dress: $file::dress,
            restyle: $file::restyle,
            animate: $file::animate,
            discard: $file::discard,
        }
    };
}

// Returns the part file calls for a node's drawn kind, or none for groups, boxes and texts.
fn parts_of(content: &Content) -> Option<Parts> {
    match content {
        Content::Image(_) => Some(parts!(image)),
        Content::Path(_) => Some(parts!(path)),
        Content::Glass(_) => Some(parts!(glass)),
        Content::Video(_) => Some(parts!(video)),
        Content::Field(_) => Some(parts!(field)),
        Content::Scroll(_) => Some(parts!(scroll)),
        Content::Mirror(_) => Some(Parts {
            make: clip::mirror_make,
            dress: clip::mirror_dress,
            restyle: clip::mirror_restyle,
            animate: clip::mirror_animate,
            discard: clip::mirror_discard,
        }),
        Content::Group | Content::Box(_) | Content::Text(_) => None,
    }
}

// ------------ The Canvas ------------
// One per composition window: the compositor, the window's root, the devices every window shares, its scene's serial,
// the scale, the layers by slot and a typed store where each part file keeps what it made.

pub struct Compose {
    compositor: Compositor,
    host: ContainerVisual,
    devices: Rc<RefCell<Devices>>,
    serial: u32,
    scale: f32,
    layers: HashMap<u32, Layer>,
    kept: HashMap<TypeId, Box<dyn Any>>,
}

impl Compose {
    // Creates a canvas for a window's root at scale one with no layers yet.
    pub(crate) fn new(
        compositor: Compositor,
        host: ContainerVisual,
        devices: Rc<RefCell<Devices>>,
        serial: u32,
    ) -> Compose {
        Compose { compositor, host, devices, serial, scale: 1.0, layers: HashMap::new(), kept: HashMap::new() }
    }

    // Returns a node's container on the compositor, or none when the node is gone.
    pub fn visual(&self, id: NodeId) -> Option<ContainerVisual> {
        self.layers.get(&id.index).filter(|layer| layer.id == id).map(|layer| layer.root.clone())
    }

    // Returns the compositor the canvas draws with.
    pub fn compositor(&self) -> &Compositor {
        &self.compositor
    }

    // Borrows the shared devices, or none while another window holds them.
    pub fn devices(&self) -> Option<RefMut<'_, Devices>> {
        self.devices.try_borrow_mut().ok()
    }

    // Returns the scale from layout px to physical px.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    // Returns the serial of the scene this canvas shows.
    pub(crate) fn serial(&self) -> u32 {
        self.serial
    }

    // Returns a part file's own store of a type, creating it on first use.
    pub fn kept<T: Default + 'static>(&mut self) -> &mut T {
        let kept = self.kept.entry(TypeId::of::<T>()).or_insert_with(|| Box::new(T::default()));
        match kept.downcast_mut::<T>() {
            Some(value) => value,
            None => unreachable!("a store holds the type it is keyed by"),
        }
    }

    // Passes a moving value to the clip or the node's part file and tells whether one of them took it.
    fn offered(&mut self, id: NodeId, property: Property, value: f32, motion: &Motion) -> bool {
        match property {
            Property::ClipProgress | Property::ClipRadius => {
                clip::animate(self, id, property, value, motion);
                true
            }
            Property::Glass | Property::Blur => false,
            _ => match self.layers.get(&id.index).and_then(|layer| layer.parts) {
                Some(parts) => (parts.animate)(self, id, property, value, motion),
                None => false,
            },
        }
    }

    // Inserts a node's container above its sibling, or else just above its parent's own visual.
    fn stack(
        &self,
        home: &ContainerVisual,
        root: &ContainerVisual,
        parent: Option<NodeId>,
        above: Option<NodeId>,
    ) -> Result<()> {
        let siblings = home.Children()?;
        if let Some(sibling) = above.and_then(|above| self.layers.get(&above.index)) {
            return siblings.InsertAbove(root, &sibling.root);
        }
        match parent.and_then(|parent| self.layers.get(&parent.index)).and_then(Layer::floor) {
            Some(floor) => siblings.InsertAbove(root, &floor),
            None => siblings.InsertAtBottom(root),
        }
    }

    // Sends glass and blur changes to the glass panel and the content blur, tied to the motor when it moves.
    fn routed(&mut self, node: NodeId, targets: u8, tied: bool) -> Result<()> {
        if targets & (GLASS | BLUR) == 0 {
            return Ok(());
        }
        let Some(layer) = self.layers.get(&node.index) else {
            return Ok(());
        };
        let set = layer.motor.as_ref().filter(|_| tied).map(|motor| motor.values.clone());
        let lit = layer.value(Property::Glass);
        if targets & GLASS != 0 {
            match &set {
                Some(set) => glass::tie(self, node, set),
                None => glass::show(self, node, lit),
            }
        }
        if targets & BLUR != 0 {
            self.blur(node, set.as_ref())?;
        }
        Ok(())
    }

    // Blurs a group's content through a lens, tied to the motor or set at once, lifting the lens at zero.
    fn blur(&mut self, node: NodeId, tied: Option<&CompositionPropertySet>) -> Result<()> {
        let (compositor, scale) = (self.compositor.clone(), self.scale);
        let Some(layer) = self.layers.get_mut(&node.index) else {
            return Ok(());
        };
        let value = layer.value(Property::Blur);
        if tied.is_none() && value <= 0.0 {
            return match layer.lens.take() {
                Some(lens) => lens.lift(&layer.root),
                None => Ok(()),
            };
        }
        if layer.lens.is_none() {
            layer.lens = Some(Lens::wrap(&compositor, &layer.root, layer.size)?);
        }
        let Some(lens) = &layer.lens else {
            return Ok(());
        };
        match tied {
            Some(set) => {
                let text = format!("Max(p.Blur, 0) * {}", number(scale));
                express(&compositor, set, &lens.brush, glass::BLUR_AMOUNT, &text)
            }
            None => {
                halt(&lens.brush, glass::BLUR_AMOUNT);
                lens.brush.Properties()?.InsertScalar(&HSTRING::from(glass::BLUR_AMOUNT), value * scale)
            }
        }
    }
}

// ------------ Layers ------------
// What one node is on the compositor: its container and visuals, place and size, every channel's rest value.
// It also holds its state looks, the lens while its content is blurred, and the motor while anything moves.

struct Layer {
    id: NodeId,
    root: ContainerVisual,
    visual: Visual,
    body: Option<Body>,
    ink: Option<Inked>,
    parts: Option<Parts>,
    made: Option<Visual>,
    lens: Option<Lens>,
    spot: (i32, i32),
    size: (i32, i32),
    origin: (f32, f32),
    values: [f32; CHANNELS],
    looks: Option<Looks>,
    motor: Option<Motor>,
    clipped: bool,
}

struct Inked {
    sprite: SpriteVisual,
    brush: CompositionSurfaceBrush,
}

struct Lens {
    visual: LayerVisual,
    home: ContainerVisual,
    brush: CompositionEffectBrush,
}

struct Motor {
    values: CompositionPropertySet,
    bound: u8,
    clocks: Vec<(usize, Clock)>,
}

// Returns the slot of a channel in a layer's values.
fn slot(channel: Channel) -> usize {
    match channel {
        Channel::Value(property) => property as usize,
        Channel::Hover => 13,
        Channel::Press => 14,
    }
}

// Returns which parts of a layer a channel moves.
fn targets(channel: Channel) -> u8 {
    match channel {
        Channel::Value(Property::Opacity) => OPACITY,
        Channel::Value(Property::OffsetX | Property::OffsetY) => OFFSET,
        Channel::Value(Property::Scale | Property::ScaleX | Property::ScaleY) => SCALE,
        Channel::Value(Property::Rotation) => ROTATION,
        Channel::Value(Property::EdgeLeft | Property::EdgeRight) => EDGES,
        Channel::Value(Property::Glass) => GLASS,
        Channel::Value(Property::Blur) => BLUR,
        Channel::Value(_) => 0,
        Channel::Hover => COLORS,
        Channel::Press => COLORS | SCALE,
    }
}

// Converts a colour to the compositor's colour type.
pub(crate) fn tint(color: Color) -> windows::UI::Color {
    windows::UI::Color { A: (color.a.clamp(0.0, 1.0) * 255.0).round() as u8, R: color.r, G: color.g, B: color.b }
}

// Mixes two colours part way with premultiplied alpha, so a fade to clear keeps its colour.
fn mix(from: Color, to: Color, at: f32) -> Color {
    if at <= 0.0 {
        return from;
    }
    if at >= 1.0 {
        return to;
    }
    let alpha = lerp(from.a, to.a, at);
    let channel = |a: u8, b: u8| {
        let carried = lerp(f32::from(a) * from.a, f32::from(b) * to.a, at);
        let straight = if alpha > 0.0 { carried / alpha } else { lerp(f32::from(a), f32::from(b), at) };
        straight.round().clamp(0.0, 255.0) as u8
    };
    Color { r: channel(from.r, to.r), g: channel(from.g, to.g), b: channel(from.b, to.b), a: alpha }
}

// Returns the expression that mixes a colour's rest, hover and press looks with premultiplied alpha.
fn mixed(name: &str) -> String {
    let lerped =
        |part: &str| format!("Lerp(Lerp(p.{name}0{part}, p.{name}1{part}, p.Hover), p.{name}2{part}, p.Press)");
    let alpha = lerped("A");
    let straight = |part: &str| format!("{} / Max({alpha}, 0.000001)", lerped(part));
    format!("ColorRGB({alpha} * 255, {}, {}, {})", straight("R"), straight("G"), straight("B"))
}

// Stores one state look's colour in the motor's values as premultiplied parts.
fn carry(set: &CompositionPropertySet, name: &str, index: usize, color: Color) -> Result<()> {
    let tinted = tint(color);
    let alpha = f32::from(tinted.A) / 255.0;
    let carried = |channel: u8| f32::from(channel) * alpha;
    let parts = [("A", alpha), ("R", carried(tinted.R)), ("G", carried(tinted.G)), ("B", carried(tinted.B))];
    for (part, value) in parts {
        set.InsertScalar(&HSTRING::from(format!("{name}{index}{part}")), value)?;
    }
    Ok(())
}

// Returns the value part way from one number to another.
fn lerp(from: f32, to: f32, at: f32) -> f32 {
    from + (to - from) * at
}

// Formats a number for a compositor expression, in brackets so a negative stays one term.
pub(crate) fn number(value: f32) -> String {
    format!("({value:.6})")
}

// Returns a vector with the same value on both axes.
fn both(value: f32) -> Vector2 {
    Vector2 { X: value, Y: value }
}

// Starts an expression animation that reads a property set as p.
pub(crate) fn express(
    compositor: &Compositor,
    set: &CompositionPropertySet,
    on: &impl Interface,
    name: &str,
    text: &str,
) -> Result<()> {
    let made = compositor.CreateExpressionAnimationWithExpression(&HSTRING::from(text))?;
    made.SetReferenceParameter(&HSTRING::from("p"), set)?;
    on.cast::<CompositionObject>()?.StartAnimation(&HSTRING::from(name), &made)
}

// Stops an animation on an object's property, ignoring any failure.
pub(crate) fn halt(on: &impl Interface, name: &str) {
    if let Ok(object) = on.cast::<CompositionObject>() {
        let _ = object.StopAnimation(&HSTRING::from(name));
    }
}

// Moves every child of one container into another, keeping their order.
fn moved(from: &ContainerVisual, to: &ContainerVisual) -> Result<()> {
    let children: Vec<Visual> = from.Children()?.into_iter().collect();
    from.Children()?.RemoveAll()?;
    let into = to.Children()?;
    for child in &children {
        into.InsertAtTop(child)?;
    }
    Ok(())
}

impl Lens {
    // Moves a group's content into a blurring layer visual inside its container.
    fn wrap(compositor: &Compositor, root: &ContainerVisual, size: (i32, i32)) -> Result<Lens> {
        let visual = compositor.CreateLayerVisual()?;
        let brush = glass::blurring(compositor)?;
        visual.SetEffect(&brush)?;
        visual.SetSize(Vector2 { X: size.0 as f32, Y: size.1 as f32 })?;
        let home: ContainerVisual = visual.cast()?;
        moved(root, &home)?;
        root.Children()?.InsertAtTop(&visual)?;
        Ok(Lens { visual, home, brush })
    }

    // Takes the blurring layer away and moves the content back into the container.
    fn lift(self, root: &ContainerVisual) -> Result<()> {
        root.Children()?.Remove(&self.visual)?;
        moved(&self.home, root)
    }
}

impl Inked {
    // Creates the sprite that shows drawn text, above the box shapes when there are any.
    fn new(compositor: &Compositor, home: &ContainerVisual, over: Option<&ShapeVisual>) -> Result<Inked> {
        let sprite = compositor.CreateSpriteVisual()?;
        let brush = compositor.CreateSurfaceBrush()?;
        brush.SetStretch(CompositionStretch::None)?;
        brush.SetHorizontalAlignmentRatio(0.0)?;
        brush.SetVerticalAlignmentRatio(0.0)?;
        sprite.SetBrush(&brush)?;
        match over {
            Some(body) => home.Children()?.InsertAbove(&sprite, body)?,
            None => home.Children()?.InsertAtBottom(&sprite)?,
        }
        Ok(Inked { sprite, brush })
    }
}

impl Layer {
    // Returns the visual a child's container goes just above, or none when the node has only its container.
    fn floor(&self) -> Option<Visual> {
        match (&self.body, &self.made, &self.ink) {
            (Some(_), _, Some(ink)) => ink.sprite.cast().ok(),
            (Some(body), ..) => body.visual.cast().ok(),
            (None, Some(made), _) => Some(made.clone()),
            (None, None, Some(ink)) => ink.sprite.cast().ok(),
            (None, None, None) => None,
        }
    }

    // Returns where the node's children go, inside the lens while the content is blurred.
    fn home(&self) -> ContainerVisual {
        self.lens.as_ref().map_or_else(|| self.root.clone(), |lens| lens.home.clone())
    }

    // Returns the rest value of a property.
    fn value(&self, property: Property) -> f32 {
        self.values[property as usize]
    }

    // Returns the scale the node takes when fully pressed, one when it has no state looks.
    fn press(&self) -> f32 {
        self.looks.as_ref().map_or(1.0, |looks| looks.press)
    }

    // Sets the chosen parts of the layer straight from its rest values.
    fn apply(&self, targets: u8, scale: f32) -> Result<()> {
        let [hover, press] = [self.values[13], self.values[14]];
        if targets & OPACITY != 0 {
            self.visual.SetOpacity(self.value(Property::Opacity))?;
        }
        if targets & OFFSET != 0 {
            let (x, y) = (self.value(Property::OffsetX) * scale, self.value(Property::OffsetY) * scale);
            let (x, y) = (self.spot.0 as f32 + x.round(), self.spot.1 as f32 + y.round());
            self.visual.SetOffset(Vector3 { X: x, Y: y, Z: 0.0 })?;
        }
        if targets & SCALE != 0 {
            let (whole, held) = (self.value(Property::Scale), lerp(1.0, self.press(), press));
            let (wide, tall) = (self.value(Property::ScaleX), self.value(Property::ScaleY));
            let (wide, tall) = (whole * wide * held, whole * tall * held);
            self.visual.SetScale(Vector3 { X: wide, Y: tall, Z: 1.0 })?;
        }
        if targets & ROTATION != 0 {
            self.visual.SetRotationAngleInDegrees(self.value(Property::Rotation))?;
        }
        if let (true, Some(body)) = (targets & EDGES != 0, &self.body) {
            let (wide, tall) = (self.size.0 as f32, self.size.1 as f32);
            let (left, right) = (self.value(Property::EdgeLeft), self.value(Property::EdgeRight));
            let (left, right) = ((left * scale).round(), (right * scale).round());
            let half = body.thick / 2.0;
            body.whole.SetOffset(Vector2 { X: left, Y: 0.0 })?;
            body.whole.SetSize(Vector2 { X: (wide + right - left).max(0.0), Y: tall })?;
            body.inner.SetOffset(Vector2 { X: half + left, Y: half })?;
            let inner = Vector2 { X: (wide - body.thick + right - left).max(0.0), Y: (tall - body.thick).max(0.0) };
            body.inner.SetSize(inner)?;
        }
        if targets & COLORS != 0 {
            let shade = |three: [Color; 3]| mix(mix(three[0], three[1], hover), three[2], press);
            if let Some(body) = &self.body {
                let (fill, line) = match &self.looks {
                    Some(looks) => (shade(looks.fill), shade(looks.line)),
                    None => body.colors,
                };
                body.fill.SetColor(tint(fill))?;
                body.line.SetColor(tint(line))?;
            }
            if let (Some(ink), Some(looks)) = (&self.ink, &self.looks) {
                ink.sprite.SetOpacity(lerp(lerp(1.0, looks.ink[1], hover), looks.ink[2], press))?;
            }
        }
        Ok(())
    }

    // Ties the chosen parts of the layer to the motor's moving values with expressions.
    fn bind(&self, compositor: &Compositor, targets: u8, scale: f32) -> Result<()> {
        let Some(motor) = &self.motor else {
            return Ok(());
        };
        let (set, s) = (&motor.values, number(scale));
        if targets & OPACITY != 0 {
            express(compositor, set, &self.visual, "Opacity", "p.Opacity")?;
        }
        if targets & OFFSET != 0 {
            let (x, y) = (number(self.spot.0 as f32), number(self.spot.1 as f32));
            let text = format!("Vector3({x} + p.OffsetX * {s}, {y} + p.OffsetY * {s}, 0)");
            express(compositor, set, &self.visual, "Offset", &text)?;
        }
        if targets & SCALE != 0 {
            let held = format!("(1 + {} * p.Press)", number(self.press() - 1.0));
            let text = format!("Vector3(p.Scale * p.ScaleX * {held}, p.Scale * p.ScaleY * {held}, 1)");
            express(compositor, set, &self.visual, "Scale", &text)?;
        }
        if targets & ROTATION != 0 {
            express(compositor, set, &self.visual, "RotationAngleInDegrees", "p.Rotation")?;
        }
        if let (true, Some(body)) = (targets & EDGES != 0, &self.body) {
            let (wide, tall, thick) = (self.size.0 as f32, self.size.1 as f32, body.thick);
            let (half, spread) = (number(thick / 2.0), format!("(p.EdgeRight - p.EdgeLeft) * {s}"));
            let whole = format!("Vector2(Max({} + {spread}, 0), {})", number(wide), number(tall));
            let (narrow, short) = (number(wide - thick), number((tall - thick).max(0.0)));
            let inner = format!("Vector2(Max({narrow} + {spread}, 0), {short})");
            express(compositor, set, &body.whole, "Offset", &format!("Vector2(p.EdgeLeft * {s}, 0)"))?;
            express(compositor, set, &body.whole, "Size", &whole)?;
            express(compositor, set, &body.inner, "Offset", &format!("Vector2({half} + p.EdgeLeft * {s}, {half})"))?;
            express(compositor, set, &body.inner, "Size", &inner)?;
        }
        if let (true, Some(looks)) = (targets & COLORS != 0, &self.looks) {
            if let Some(body) = &self.body {
                for (index, (fill, line)) in looks.fill.iter().zip(&looks.line).enumerate() {
                    carry(set, "Fill", index, *fill)?;
                    carry(set, "Line", index, *line)?;
                }
                express(compositor, set, &body.fill, "Color", &mixed("Fill"))?;
                express(compositor, set, &body.line, "Color", &mixed("Line"))?;
            }
            if let Some(ink) = &self.ink {
                let (lit, held) = (number(looks.ink[1]), number(looks.ink[2]));
                let text = format!("Lerp(Lerp(1, {lit}, p.Hover), {held}, p.Press)");
                express(compositor, set, &ink.sprite, "Opacity", &text)?;
            }
        }
        Ok(())
    }

    // Stops the expressions that tie the chosen parts of the layer to the motor.
    fn unbind(&self, targets: u8) {
        if targets & OPACITY != 0 {
            halt(&self.visual, "Opacity");
        }
        if targets & OFFSET != 0 {
            halt(&self.visual, "Offset");
        }
        if targets & SCALE != 0 {
            halt(&self.visual, "Scale");
        }
        if targets & ROTATION != 0 {
            halt(&self.visual, "RotationAngleInDegrees");
        }
        if let (true, Some(body)) = (targets & EDGES != 0, &self.body) {
            for name in ["Offset", "Size"] {
                halt(&body.whole, name);
                halt(&body.inner, name);
            }
        }
        if targets & COLORS != 0 {
            if let Some(body) = &self.body {
                halt(&body.fill, "Color");
                halt(&body.line, "Color");
            }
            if let Some(ink) = &self.ink {
                halt(&ink.sprite, "Opacity");
            }
        }
    }

    // Rebinds the chosen parts tied to the motor and sets the rest straight from their values.
    fn renew(&self, compositor: &Compositor, targets: u8, scale: f32) -> Result<()> {
        let bound = self.motor.as_ref().map_or(0, |motor| motor.bound) & targets;
        self.bind(compositor, bound, scale)?;
        self.apply(targets & !bound, scale)
    }
}

impl Motor {
    // Creates a motor whose property set starts at the layer's current values.
    fn new(compositor: &Compositor, values: &[f32; CHANNELS]) -> Result<Motor> {
        let set = compositor.CreatePropertySet()?;
        for (name, value) in NAMES.iter().zip(values) {
            set.InsertScalar(&HSTRING::from(*name), *value)?;
        }
        Ok(Motor { values: set, bound: 0, clocks: Vec::new() })
    }

    // Stops a channel's animations and sets it to a value.
    fn halt(&mut self, at: usize, value: f32) -> Result<()> {
        for name in [NAMES[at].to_string(), format!("{}A", NAMES[at]), format!("{}B", NAMES[at])] {
            let _ = self.values.StopAnimation(&HSTRING::from(name));
        }
        self.clocks.retain(|(kept, _)| *kept != at);
        self.values.InsertScalar(&HSTRING::from(NAMES[at]), value)
    }

    // Runs a channel's legs on the compositor, adding two overlapping legs together.
    fn drive(&mut self, compositor: &Compositor, at: usize, legs: &[Leg], now: Instant) -> Result<()> {
        let (name, mut clocks) = (NAMES[at], Vec::new());
        match legs {
            [one] => clocks.extend(motion::drive(compositor, &self.values, name, one, now)?),
            [first, .., last] => {
                let (lead, tail) = (format!("{name}A"), format!("{name}B"));
                clocks.extend(motion::drive(compositor, &self.values, &lead, first, now)?);
                clocks.extend(motion::drive(compositor, &self.values, &tail, last, now)?);
                let text = format!("p.{lead} + p.{tail} - {}", number(last.from));
                express(compositor, &self.values, &self.values, name, &text)?;
            }
            [] => {}
        }
        self.clocks.retain(|(kept, _)| *kept != at);
        self.clocks.extend(clocks.into_iter().map(|clock| (at, clock)));
        Ok(())
    }
}

impl Canvas for Compose {
    // Creates a node's container with its box, text sprite or part visual and stacks it in place.
    fn make(&mut self, node: NodeId, content: &Content, parent: Option<NodeId>, above: Option<NodeId>) -> Result<()> {
        let root = self.compositor.CreateContainerVisual()?;
        let mut values = [0.0; CHANNELS];
        for (at, value) in values.iter_mut().enumerate().take(13) {
            *value = resting(PROPERTIES[at]);
        }
        let mut layer = Layer {
            id: node,
            visual: root.cast()?,
            root,
            body: None,
            ink: None,
            parts: parts_of(content),
            made: None,
            lens: None,
            spot: (0, 0),
            size: (0, 0),
            origin: (0.5, 0.5),
            values,
            looks: None,
            motor: None,
            clipped: false,
        };
        match content {
            Content::Box(_) => layer.body = Some(Body::new(&self.compositor, &layer.root)?),
            Content::Text(_) => layer.ink = Some(Inked::new(&self.compositor, &layer.root, None)?),
            _ => {}
        }
        let home = match parent {
            Some(parent) => self.layers.get(&parent.index).map(Layer::home),
            None => Some(self.host.clone()),
        };
        if let Some(home) = home {
            self.stack(&home, &layer.root, parent, above)?;
        }
        let parts = layer.parts;
        self.layers.insert(node.index, layer);
        let Some(made) = parts.and_then(|parts| (parts.make)(self, node, content)) else {
            return Ok(());
        };
        let Some(layer) = self.layers.get_mut(&node.index) else {
            return Ok(());
        };
        layer.home().Children()?.InsertAtBottom(&made)?;
        layer.made = Some(made);
        Ok(())
    }

    // Moves a node's container above a different sibling.
    fn restack(&mut self, node: NodeId, above: Option<NodeId>) -> Result<()> {
        let Some(root) = self.layers.get(&node.index).map(|layer| layer.root.clone()) else {
            return Ok(());
        };
        let Ok(home) = root.Parent() else {
            return Ok(());
        };
        home.Children()?.Remove(&root)?;
        let parent = self.layers.values().find(|layer| layer.home() == home).map(|layer| layer.id);
        self.stack(&home, &root, parent, above)
    }

    // Removes a node's container along with its clip, part visual and moving values.
    fn discard(&mut self, node: NodeId) -> Result<()> {
        clip::discard(self, node);
        if let Some(parts) = self.layers.get(&node.index).and_then(|layer| layer.parts) {
            (parts.discard)(self, node);
        }
        let Some(layer) = self.layers.remove(&node.index) else {
            return Ok(());
        };
        if let Some(motor) = &layer.motor {
            layer.unbind(motor.bound);
        }
        match layer.root.Parent() {
            Ok(home) => home.Children()?.Remove(&layer.root),
            Err(_) => Ok(()),
        }
    }

    // Sets a new scale and restyles every part visual and content blur for it.
    fn restyle(&mut self, scale: f32) -> Result<()> {
        self.scale = scale;
        let styled: Vec<(NodeId, Parts)> =
            self.layers.values().filter_map(|layer| layer.parts.map(|parts| (layer.id, parts))).collect();
        for (id, parts) in styled {
            (parts.restyle)(self, id, scale);
        }
        let lensed: Vec<(NodeId, bool)> = self
            .layers
            .values()
            .filter(|layer| layer.lens.is_some())
            .map(|layer| (layer.id, layer.motor.as_ref().is_some_and(|motor| motor.bound & BLUR != 0)))
            .collect();
        for (id, tied) in lensed {
            self.routed(id, BLUR, tied)?;
        }
        Ok(())
    }

    // Moves a node's container to a spot in physical px.
    fn place(&mut self, node: NodeId, x: i32, y: i32) -> Result<()> {
        let Some(layer) = self.layers.get_mut(&node.index) else {
            return Ok(());
        };
        layer.spot = (x, y);
        layer.renew(&self.compositor, OFFSET, self.scale)
    }

    // Sets a node's size and the origin it scales and rotates around.
    fn shape(&mut self, node: NodeId, size: (i32, i32), origin: (f32, f32)) -> Result<()> {
        let Some(layer) = self.layers.get_mut(&node.index) else {
            return Ok(());
        };
        (layer.size, layer.origin) = (size, origin);
        let (wide, tall) = (size.0 as f32, size.1 as f32);
        if let Some(lens) = &layer.lens {
            lens.visual.SetSize(Vector2 { X: wide, Y: tall })?;
        }
        layer.visual.SetSize(Vector2 { X: wide, Y: tall })?;
        layer.visual.SetCenterPoint(Vector3 { X: origin.0 * wide, Y: origin.1 * tall, Z: 0.0 })
    }

    // Dresses a node for its box, handing part kinds to their own file.
    fn dress(&mut self, node: NodeId, content: &Content, area: Px) -> Result<()> {
        let scale = self.scale;
        let Some(layer) = self.layers.get_mut(&node.index) else {
            return Ok(());
        };
        if let Some(parts) = layer.parts {
            let rect = Rect { x: area.x as f32, y: area.y as f32, w: area.w as f32, h: area.h as f32 };
            (parts.dress)(self, node, content, rect);
            return Ok(());
        }
        if let (Content::Box(look), Some(body)) = (content, &mut layer.body) {
            body.dress(&self.compositor, look, layer.size, scale)?;
        }
        layer.renew(&self.compositor, EDGES | COLORS, scale)
    }

    // Sets a node's hover and press looks and shows its current state.
    fn light(&mut self, node: NodeId, content: &Content, states: &States) -> Result<()> {
        let Some(layer) = self.layers.get_mut(&node.index) else {
            return Ok(());
        };
        layer.looks = Some(Looks::of(content, states));
        layer.renew(&self.compositor, COLORS | SCALE, self.scale)
    }

    // Sets a node's clip or mask, skipping a clear on a node that never had one.
    fn clip(&mut self, node: NodeId, shape: &Clip) -> Result<()> {
        let Some(clipped) = self.layers.get(&node.index).map(|layer| layer.clipped) else {
            return Ok(());
        };
        match shape {
            Clip::None if !clipped => {}
            Clip::Mask(fill) => clip::mask(self, node, fill),
            other => clip::apply(self, node, other),
        }
        if let Some(layer) = self.layers.get_mut(&node.index) {
            layer.clipped = *shape != Clip::None;
        }
        Ok(())
    }

    // Sets a channel at once, stopping any animation it had.
    fn put(&mut self, node: NodeId, channel: Channel, value: f32) -> Result<()> {
        if let Channel::Value(property) = channel {
            if self.offered(node, property, value, &Motion::Instant) {
                return Ok(());
            }
        }
        let Some(layer) = self.layers.get_mut(&node.index) else {
            return Ok(());
        };
        let at = slot(channel);
        layer.values[at] = value;
        if let Some(motor) = &mut layer.motor {
            motor.halt(at, value)?;
        }
        let loose = targets(channel) & !layer.motor.as_ref().map_or(0, |motor| motor.bound);
        layer.apply(loose, self.scale)?;
        self.routed(node, loose, false)
    }

    // Runs a channel's legs on the compositor, creating the node's motor when needed.
    fn go(&mut self, node: NodeId, channel: Channel, legs: &[Leg], now: Instant) -> Result<()> {
        let Some(last) = legs.last() else {
            return Ok(());
        };
        if let Channel::Value(property) = channel {
            if self.offered(node, property, last.to, &last.motion) {
                return Ok(());
            }
        }
        let Some(layer) = self.layers.get_mut(&node.index) else {
            return Ok(());
        };
        let at = slot(channel);
        layer.values[at] = last.to;
        if layer.motor.is_none() {
            layer.motor = Some(Motor::new(&self.compositor, &layer.values)?);
        }
        let Some(motor) = &mut layer.motor else {
            return Ok(());
        };
        motor.drive(&self.compositor, at, legs, now)?;
        let fresh = targets(channel) & !motor.bound;
        motor.bound |= fresh;
        layer.bind(&self.compositor, fresh, self.scale)?;
        self.routed(node, fresh, true)
    }

    // Drops a node's motor and sets every part straight from its rest values.
    fn still(&mut self, node: NodeId) -> Result<()> {
        let Some(layer) = self.layers.get_mut(&node.index) else {
            return Ok(());
        };
        if let Some(motor) = layer.motor.take() {
            layer.unbind(motor.bound);
        }
        layer.apply(EVERY, self.scale)?;
        self.routed(node, GLASS | BLUR, false)
    }

    // Freezes every moving clip where it stands at an instant.
    fn pose(&mut self, now: Instant) -> Result<()> {
        clip::pose(self, now);
        Ok(())
    }

    // Returns the nodes that show animated images.
    fn reels(&mut self) -> Vec<NodeId> {
        image::reels(self)
    }

    // Advances the animated images to an instant and tells whether any still need frames.
    fn roll(&mut self, now: Instant, seen: &[NodeId], calm: bool) -> bool {
        image::roll_nodes(self, now, seen, calm)
    }

    // Shows a node's drawn text or shadow on its sprite, or clears it when nothing is drawn.
    fn ink(&mut self, node: NodeId, drawn: Option<&Drawn>) -> Result<()> {
        let Some(layer) = self.layers.get_mut(&node.index) else {
            return Ok(());
        };
        let Some(drawn) = drawn else {
            return match &layer.ink {
                Some(ink) => ink.brush.SetSurface(None::<&ICompositionSurface>),
                None => Ok(()),
            };
        };
        if layer.ink.is_none() {
            let over = layer.body.as_ref().map(|body| &body.visual);
            layer.ink = Some(Inked::new(&self.compositor, &layer.home(), over)?);
        }
        let Some(ink) = &layer.ink else {
            return Ok(());
        };
        ink.brush.SetSurface(&drawn.surface)?;
        ink.sprite.SetOffset(Vector3 { X: drawn.left as f32, Y: drawn.top as f32, Z: 0.0 })?;
        ink.sprite.SetSize(Vector2 { X: drawn.width as f32, Y: drawn.height as f32 })
    }
}

const PROPERTIES: [Property; 13] = [
    Property::Opacity,
    Property::OffsetX,
    Property::OffsetY,
    Property::Scale,
    Property::ScaleX,
    Property::ScaleY,
    Property::Rotation,
    Property::EdgeLeft,
    Property::EdgeRight,
    Property::ClipProgress,
    Property::ClipRadius,
    Property::Glass,
    Property::Blur,
];

// ------------ The Pen ------------
// What draws a node's surface with the current devices: a text through the text service and a box's shadow by the
// box pen; a glass panel's shadow is drawn by the same pen. A failure is logged and tells how the devices are.

// Draws a text or a box shadow with the current devices and tells how they are on failure.
pub(crate) fn draw(devices: &mut Devices, text: &mut Text, key: u64, ink: Ink, scale: f32) -> Painted {
    drawn(devices, key, |generation| match ink {
        Ink::Text(look, hovered, frac) => text.draw(generation, key, look, hovered, scale, frac).map(Some),
        Ink::Shadow(look, size) => shadow(generation, key, look, size, scale),
    })
}

// Draws a box shadow with the current devices and tells how they are on failure.
pub(crate) fn draw_shadow(devices: &mut Devices, key: u64, look: &BoxLook, size: (i32, i32), scale: f32) -> Painted {
    drawn(devices, key, |generation| shadow(generation, key, look, size, scale))
}

// Runs a pen with the current devices, logging failures unless the devices were lost.
fn drawn(
    devices: &mut Devices,
    key: u64,
    pen: impl FnOnce(&mut Generation) -> std::result::Result<Option<Drawn>, HRESULT>,
) -> Painted {
    let Some(generation) = devices.current() else {
        return Err(Health::Bug);
    };
    pen(generation).map_err(|code| {
        let health = devices.failed(code);
        if health != Health::Lost {
            log::error!("Node {} of a native window could not be drawn: {code}", key as u32);
        }
        health
    })
}

// ------------ Box Drawing ------------
// Draws a box on the compositor: its fill or gradient, its border whole, per side or dashed, and its own corners.
// Its shadows share one surface, outer ones with the box's shape cut out and inset ones inside its padding box.

const CLEAR: Color = Color { r: 0, g: 0, b: 0, a: 0.0 };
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
fn fitted(radii: [f32; 4], wide: f32, tall: f32) -> [f32; 4] {
    let [tl, tr, br, bl] = radii;
    let room = [(wide, tl + tr), (wide, bl + br), (tall, tl + bl), (tall, tr + br)];
    let shrink = room.iter().filter(|(_, sum)| *sum > 0.0).map(|(side, sum)| side.max(0.0) / sum).fold(1.0, f32::min);
    radii.map(|corner| corner * shrink)
}

// Tells whether all four corners have the same radius, so one rounded rectangle can draw them.
fn even(radii: [f32; 4]) -> bool {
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
    fn inset(self, sides: Sides, half: f32) -> Outline {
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
fn painted(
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
fn solid(fill: &Fill) -> Color {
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

struct Body {
    visual: ShapeVisual,
    whole: CompositionRoundedRectangleGeometry,
    inner: CompositionRoundedRectangleGeometry,
    filled: CompositionSpriteShape,
    rim: CompositionSpriteShape,
    fill: CompositionColorBrush,
    line: CompositionColorBrush,
    thick: f32,
    colors: (Color, Color),
}

impl Body {
    // Makes the box's shape visual with its fill and border shapes, at the bottom of its home.
    fn new(compositor: &Compositor, home: &ContainerVisual) -> Result<Body> {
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
    fn dress(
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

struct Looks {
    fill: [Color; 3],
    line: [Color; 3],
    ink: [f32; 3],
    press: f32,
}

impl Looks {
    // Collects the box's fill, border and text alpha at rest, hovered and pressed, and its press scale.
    fn of(content: &Content, states: &States) -> Looks {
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
struct Shadowed {
    shape: Outline,
    sigma: f32,
    color: Color,
}

#[derive(Clone, Debug, PartialEq)]
struct Shade {
    area: Px,
    casts: Vec<Shadowed>,
    hole: Outline,
    insets: Vec<Shadowed>,
    inside: Outline,
}

// Returns the outline shifted so the given point becomes its origin.
fn outline_moved(outline: Outline, x: f32, y: f32) -> Outline {
    let (left, top, right, bottom) = (outline.left - x, outline.top - y, outline.right - x, outline.bottom - y);
    Outline { left, top, right, bottom, ..outline }
}

// Works out the shadow surface's area and each shadow's shape and blur, or nothing without shadows.
fn shade(size: (i32, i32), look: &BoxLook, scale: f32) -> Option<Shade> {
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
    let shift = |shadowed: Shadowed| Shadowed { shape: outline_moved(shadowed.shape, x, y), ..shadowed };
    Some(Shade {
        area,
        casts: casts.into_iter().map(shift).collect(),
        hole: outline_moved(whole, x, y),
        insets: insets.into_iter().map(shift).collect(),
        inside: outline_moved(inside, x, y),
    })
}

// Draws a box's shadows into its surface and says where it sits, or nothing when there is none to draw.
fn shadow(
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
fn cast(context: &ID2D1DeviceContext, shade: &Shade, offset: POINT) -> Result<()> {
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

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::f32::consts::PI;
    use std::mem::ManuallyDrop;
    use std::time::Duration;

    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Direct2D::Common::{D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_SIZE_U};
    use windows::Win32::Graphics::Direct2D::{
        ID2D1DeviceContext, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_CPU_READ, D2D1_BITMAP_OPTIONS_TARGET,
        D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_MAP_OPTIONS_READ,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;

    use crate::devices::Notice;
    use crate::flush::Later;
    use crate::glass::GlassLook;
    use crate::look::{Border, Corners, Fill, Shadow, Sides};
    use crate::motion::Timed;
    use crate::runs::Trim;
    use crate::scene::NodeState;
    use crate::spring::Spring;
    use crate::stage::{self, Stage};
    use crate::text::{Font, LineHeight, TextLook};
    use crate::thread::seat;
    use crate::{surface, Curve};

    use super::{
        cast, dashes, even, fitted, length, line, ramp, shade, stripes, trace, Figure, Outline, Shade, Shadowed, Step,
        CLEAR, *,
    };

    // ------------ Compose Tests ------------
    // A real compositor and real devices behind windows that are never shown, for every call the canvas takes, and the
    // box maths on the CPU: gradient lines and stops, stripes, dashes, borders on some sides and corners one by one.

    const EASE: Timed = Timed { curve: Curve { x1: 0.25, y1: 0.1, x2: 0.25, y2: 1.0 }, ms: 160 };
    const THUMB: Spring = Spring { stiffness: 500.0, damping: 35.0 };

    fn title(tag: &str) -> String {
        format!("peebify-ui-test-{}-{tag}", std::process::id())
    }

    fn words(text: &str) -> TextLook {
        TextLook {
            text: text.to_string(),
            font: Font { stack: &["Segoe UI Variable Text", "Segoe UI"], size: 13.0, weight: 400 },
            color: Color { r: 255, g: 255, b: 255, a: 0.9 },
            wrap: None,
            centered: true,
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

    fn plate(shadowed: bool) -> BoxLook {
        let black = Color { r: 0, g: 0, b: 0, a: 0.8 };
        let shadow = Shadow { dx: 0.0, dy: 10.0, blur: 30.0, spread: -10.0, color: black, inset: false };
        let white = Color { r: 255, g: 255, b: 255, a: 0.1 };
        BoxLook {
            fill: Fill::Solid(Color { r: 10, g: 10, b: 14, a: 0.92 }),
            border: Some(Border { width: 1.0, color: white, sides: Sides::all(), dashed: false }),
            radius: Corners::all(10.0),
            shadows: shadowed.then_some(shadow).into_iter().collect(),
        }
    }

    fn at(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    fn top(host: &ContainerVisual) -> ContainerVisual {
        host.Children().unwrap().into_iter().next().unwrap().cast().unwrap()
    }

    fn widths(host: &ContainerVisual) -> Vec<f32> {
        top(host).Children().unwrap().into_iter().map(|visual| visual.Size().unwrap().X).collect()
    }

    #[test]
    fn a_real_compositor_takes_every_call_a_scene_makes() {
        let running = seat::started();
        seat::ask(&running, |ui| {
            let rect = Px { x: 0, y: 0, w: 64, h: 64 };
            let window = surface::open_overlay(ui, &title("canvas"), rect, |_, _, _| {}).unwrap();
            let host = surface::root(ui, window).unwrap();
            let compositor = host.Compositor().unwrap();
            let (set, brush) = (compositor.CreatePropertySet().unwrap(), compositor.CreateColorBrush().unwrap());
            for (index, name) in ["Hover", "Press"].into_iter().enumerate() {
                set.InsertScalar(&HSTRING::from(name), 0.5).unwrap();
                carry(&set, "Fill", index, plate(false).border.unwrap().color).unwrap();
            }
            carry(&set, "Fill", 2, CLEAR).unwrap();
            express(&compositor, &set, &brush, "Color", &mixed("Fill")).unwrap();
            let scene = Stage::of(ui).scene(window).unwrap();
            let now = Instant::now();
            let toast = scene.add(scene.root(), Content::Group);
            let panel = scene.add(toast, Content::Box(plate(true)));
            let label = scene.add(toast, Content::Text(words("Screenshot saved")));
            let small = BoxLook { radius: Corners::all(3.5), border: None, ..plate(false) };
            let dot = scene.add(scene.root(), Content::Box(small));
            scene.set_rect(toast, at(100.0, 200.0, 300.0, 38.0));
            scene.set_rect(panel, at(0.0, 0.0, 300.0, 38.0));
            scene.set_rect(label, at(17.0, 10.0, 266.0, 17.55));
            scene.set_rect(dot, at(500.0, 300.0, 7.0, 7.0));
            scene.set(toast, Property::OffsetY, 6.0);
            scene.animate(toast, &[(Property::Opacity, 0.0), (Property::OffsetY, 0.0)], EASE);
            scene.arrange(1.5);
            scene.paint(None, true, &mut |_, _| Ok(None));
            assert_eq!(scene.reveal(now).len(), 1);
            assert_eq!((host.Children().unwrap().Count().unwrap(), widths(&host)), (1, vec![450.0, 11.0]));
            let first = scene.insert(scene.root(), 0, Content::Group);
            scene.set_rect(first, at(0.0, 0.0, 20.0, 20.0));
            scene.set_origin(dot, (0.0, 1.0));
            scene.animate(dot, &[(Property::Scale, 1.2), (Property::Rotation, 45.0), (Property::OffsetX, 4.0)], THUMB);
            scene.animate(dot, &[(Property::EdgeLeft, 2.0), (Property::EdgeRight, -2.0)], THUMB);
            scene.animate(dot, &[(Property::ScaleY, 1.9)], Timed { ms: 147, ..EASE });
            scene.animate_after(dot, &[(Property::ScaleY, 1.0)], Timed { ms: 273, ..EASE }, Duration::from_millis(147));
            scene.animate(dot, &[(Property::Glass, 0.5), (Property::ClipProgress, 1.0)], EASE);
            let lighter = BoxLook { fill: Fill::Solid(Color { r: 40, g: 40, b: 44, a: 0.92 }), ..plate(true) };
            let states = States { hover: Some(Content::Box(lighter)), press: None, press_scale: Some(0.97), ms: 150 };
            scene.set_states(panel, states);
            scene.set_state(panel, NodeState { hovered: true, pressed: true, ..NodeState::default() });
            scene.set_clip(toast, Clip::Rounded(Corners::all(9.0)));
            scene.set_clip(dot, Clip::Mask(Fill::None));
            scene.arrange(1.5);
            let started = scene.reveal(now);
            assert!(started.len() >= 2, "{started:?}");
            assert_eq!(widths(&host), [30.0, 450.0, 11.0]);
            scene.reorder(first, 2);
            scene.arrange(1.5);
            assert_eq!(widths(&host), [450.0, 11.0, 30.0]);
            for later in started {
                if let Later::Tidy(node, run, _) = later {
                    scene.tidy(node, run);
                }
            }
            scene.set(dot, Property::Scale, 1.0);
            scene.stop(dot, Property::Rotation);
            scene.reveal(now);
            scene.arrange(1.25);
            scene.set_content(panel, Content::Box(plate(false)));
            scene.set_content(label, Content::Text(TextLook { wrap: Some(200.0), ..words("Recording saved") }));
            scene.hide_until_drawn(toast, true);
            scene.arrange(1.25);
            scene.paint(None, true, &mut |_, _| Ok(None));
            scene.reveal(now);
            scene.remove(toast);
            scene.arrange(1.25);
            assert_eq!(widths(&host), [9.0, 25.0]);
            assert!(scene.sound());
            surface::close(ui, window);
            assert!(Stage::of(ui).scene(window).is_none());
        });
        assert!(running.stop(Duration::from_secs(10)));
    }

    #[test]
    fn a_drawn_shadow_shows_below_its_box_and_is_cut_out_under_it() {
        let running = seat::started();
        let (alphas, corners) = seat::ask(&running, |ui| {
            let rect = Px { x: 0, y: 0, w: 64, h: 64 };
            let window = surface::open_overlay(ui, &title("shadow"), rect, |_, _, _| {}).unwrap();
            let compositor = surface::compositor(ui);
            let notice = Notice { poster: ui.poster(), removed: |_, _| {} };
            let shared = stage::devices(ui);
            let mut devices = shared.borrow_mut();
            let start = Instant::now();
            for round in 0..5 {
                devices.update(true, start + Duration::from_secs(10 * round), compositor.as_ref(), &notice);
                if devices.current().is_some() {
                    break;
                }
            }
            let lent = devices.current().unwrap().surface(crate::devices::HANDED_KEY, 8, 8).unwrap();
            let interop: ICompositionDrawingSurfaceInterop = lent.cast().unwrap();
            let mut offset = POINT::default();
            let borrowed: ID2D1DeviceContext = unsafe { interop.BeginDraw(None, &mut offset) }.unwrap();
            let device = unsafe { borrowed.GetDevice() }.unwrap();
            unsafe { interop.EndDraw() }.unwrap();
            let free = TextLook { wrap: Some(100_000.0), centered: false, ..words("Language") };
            let inked = Text::default()
                .draw(devices.current().unwrap(), 7, &free, None, 1.5, (0.0, 0.0))
                .map(|drawn| drawn.width);
            assert!(inked.is_ok_and(|width| width > 40 && width < 120), "{inked:?}");
            devices.current().unwrap().forget(7);
            let toast = shade((450, 57), &plate(true), 1.5).unwrap();
            let shape = Outline { left: 79.0, top: 79.0, right: 499.0, bottom: 106.0, radii: [0.0; 4] };
            let expected = (
                Px { x: -64, y: -49, w: 578, h: 185 },
                vec![Shadowed { shape, sigma: 22.5, color: Color { r: 0, g: 0, b: 0, a: 0.8 } }],
                Outline { left: 64.0, top: 49.0, right: 514.0, bottom: 106.0, radii: [15.0; 4] },
            );
            assert_eq!((toast.area, toast.casts.clone(), toast.hole), expected);
            assert!(toast.insets.is_empty());
            assert_eq!(shade((450, 57), &plate(false), 1.5), None);
            assert_eq!(shade((30, 30), &plate(true), 1.5).unwrap().area, Px::default());
            let thin = (stroke(1.0, 1.75), stroke(0.5, 1.0), stroke(1.0, 2.5), fit(&Corners::all(3.5), (7, 7), 2.0));
            assert_eq!(thin, (1.0, 1.0, 2.0, [3.5; 4]));
            let dark = Color { r: 0, g: 0, b: 0, a: 1.0 };
            let wide = Shadow { dx: 0.0, dy: 0.0, blur: 2.0, spread: 4.0, color: dark, inset: false };
            let tab =
                BoxLook { radius: Corners { tl: 10.0, ..Corners::default() }, shadows: vec![wide], ..plate(false) };
            let tabbed = shade((60, 30), &tab, 1.5).unwrap();
            assert_eq!(tabbed.area, Px { x: -12, y: -12, w: 84, h: 54 });
            let context = unsafe { device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }.unwrap();
            let spots = [(289, 91), (71, 56), (289, 109), (289, 136), (65, 105), (2, 2)];
            let alphas = read(&context, &toast, &spots);
            let corners = read(&context, &tabbed, &[(42, 27), (71, 13), (13, 13)]);
            devices.release();
            drop(devices);
            surface::close(ui, window);
            (alphas, corners)
        });
        let [under, under_corner, below, further, round_corner, far] = alphas[..] else {
            panic!("{alphas:?}");
        };
        assert_eq!((under, under_corner), (0, 0), "{alphas:?}");
        assert!((69..=75).contains(&below) && (15..=20).contains(&further), "{alphas:?}");
        assert!(round_corner > 5 && far < 3, "{alphas:?}");
        assert!(corners[0] == 0 && corners[1] == 0 && corners[2] > 50, "{corners:?}");
        assert!(running.stop(Duration::from_secs(10)));
    }

    fn read(context: &ID2D1DeviceContext, shade: &Shade, spots: &[(usize, usize)]) -> Vec<u8> {
        let bitmap = |options| D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: options,
            colorContext: ManuallyDrop::new(None),
        };
        let size = D2D_SIZE_U { width: shade.area.w as u32, height: shade.area.h as u32 };
        unsafe {
            let target = context.CreateBitmap(size, None, 0, &bitmap(D2D1_BITMAP_OPTIONS_TARGET)).unwrap();
            context.SetTarget(&target);
            context.BeginDraw();
            cast(context, shade, POINT::default()).unwrap();
            context.EndDraw(None, None).unwrap();
            let options = D2D1_BITMAP_OPTIONS_CPU_READ | D2D1_BITMAP_OPTIONS_CANNOT_DRAW;
            let read = context.CreateBitmap(size, None, 0, &bitmap(options)).unwrap();
            read.CopyFromBitmap(None, &target, None).unwrap();
            let mapped = read.Map(D2D1_MAP_OPTIONS_READ).unwrap();
            let found = spots.iter().map(|(x, y)| *mapped.bits.add(y * mapped.pitch as usize + x * 4 + 3)).collect();
            read.Unmap().unwrap();
            found
        }
    }

    #[test]
    fn every_channel_names_its_value_and_the_targets_that_read_it() {
        for (at, property) in PROPERTIES.iter().enumerate() {
            assert_eq!(slot(Channel::Value(*property)), at);
            assert_eq!(NAMES[at], format!("{property:?}"));
        }
        assert_eq!((slot(Channel::Hover), slot(Channel::Press)), (13, 14));
        assert_eq!(targets(Channel::Value(Property::OffsetX)), OFFSET);
        assert_eq!(targets(Channel::Value(Property::Glass)), GLASS);
        assert_eq!(targets(Channel::Value(Property::Blur)), BLUR);
        assert_eq!(targets(Channel::Value(Property::ClipRadius)), 0);
        assert_eq!(targets(Channel::Press), COLORS | SCALE);
        let grey = Color { r: 100, g: 100, b: 100, a: 0.5 };
        assert_eq!(mix(CLEAR, grey, 0.5), Color { r: 100, g: 100, b: 100, a: 0.25 });
        let white = Color { r: 255, g: 255, b: 255, a: 1.0 };
        assert_eq!(mix(grey, white, 0.5), Color { r: 203, g: 203, b: 203, a: 0.75 });
        assert_eq!((mix(grey, white, 0.0), mix(grey, white, 1.0), mix(CLEAR, CLEAR, 0.5)), (grey, white, CLEAR));
        let text = mixed("Fill");
        assert!(text.starts_with("ColorRGB(Lerp(Lerp(p.Fill0A, p.Fill1A, p.Hover), p.Fill2A, p.Press) * 255, "));
        assert!(text.contains("Lerp(Lerp(p.Fill0R, p.Fill1R, p.Hover), p.Fill2R, p.Press) / Max("));
        let states = States { hover: Some(Content::Text(TextLook { color: grey, ..words("x") })), ..States::default() };
        let text = Looks::of(&Content::Text(TextLook { color: Color { a: 1.0, ..grey }, ..words("x") }), &states);
        assert_eq!((text.ink, text.press), ([1.0, 0.5, 0.5], 1.0));
        let lit = BoxLook { fill: Fill::Solid(grey), ..plate(false) };
        let pressed = States { hover: Some(Content::Box(lit)), press_scale: Some(0.97), ..States::default() };
        let boxed = Looks::of(&Content::Box(plate(false)), &pressed);
        assert_eq!((boxed.fill[1], boxed.fill[2], boxed.press), (grey, grey, 0.97));
        assert_eq!(boxed.fill[0], Color { r: 10, g: 10, b: 14, a: 0.92 });
    }

    fn close(found: (f32, f32), wanted: (f32, f32)) -> bool {
        (found.0 - wanted.0).abs() < 1e-3 && (found.1 - wanted.1).abs() < 1e-3
    }

    fn kids(visual: &ContainerVisual) -> i32 {
        visual.Children().unwrap().Count().unwrap()
    }

    #[test]
    fn glass_gradients_dashes_and_a_blurred_group_take_a_real_compositor() {
        let running = seat::started();
        seat::ask(&running, |ui| {
            let rect = Px { x: 0, y: 0, w: 64, h: 64 };
            let window = surface::open_overlay(ui, &title("glass"), rect, |_, _, _| {}).unwrap();
            let host = surface::root(ui, window).unwrap();
            let scene = Stage::of(ui).scene(window).unwrap();
            let now = Instant::now();
            let white = Color { r: 255, g: 255, b: 255, a: 0.1 };
            let black = Color { r: 0, g: 0, b: 0, a: 0.25 };
            let dashed = Border { width: 1.0, color: white, sides: Sides::all(), dashed: true };
            let under = Sides { top: false, right: false, bottom: true, left: false };
            let lifted = Shadow { dx: 0.0, dy: 25.0, blur: 50.0, spread: -12.0, color: black, inset: false };
            let dialog = GlassLook {
                blur: 20.0,
                saturate: 1.8,
                brightness: 1.0,
                tint: Color { r: 18, g: 18, b: 22, a: 0.6 },
                border: Some(dashed),
                radius: Corners { tl: 12.0, tr: 12.0, br: 0.0, bl: 0.0 },
                shadows: vec![lifted],
            };
            let lens = GlassLook { blur: 0.5, brightness: 1.25, border: None, shadows: Vec::new(), ..dialog.clone() };
            let fade = Fill::Linear { angle: 90.0, stops: vec![(0.0, white), (1.0, CLEAR)] };
            let bar = BoxLook {
                fill: fade,
                border: Some(Border { sides: under, dashed: false, ..dashed }),
                radius: Corners { tl: 9.0, tr: 0.0, br: 9.0, bl: 0.0 },
                shadows: vec![lifted],
            };
            let banded = Fill::Stripes { angle: 135.0, a: (5.0, white), b: (5.0, black) };
            let ring = vec![(0.38, CLEAR), (0.52, black), (0.68, CLEAR)];
            let round = Fill::Radial { at: (0.5, 0.5), size: (0.7071, 0.7071), stops: ring };
            let group = scene.add(scene.root(), Content::Group);
            let pane = scene.add(group, Content::Glass(dialog.clone()));
            let knob = scene.add(group, Content::Glass(lens));
            let edged = scene.add(group, Content::Box(bar));
            let band = scene.add(group, Content::Box(BoxLook { fill: banded, border: Some(dashed), ..plate(false) }));
            let ripple = scene.add(group, Content::Box(BoxLook { fill: round, border: None, ..plate(false) }));
            scene.set_rect(group, at(0.0, 0.0, 400.0, 300.0));
            for (id, x) in [(pane, 0.0), (knob, 100.0), (edged, 200.0), (band, 300.0)] {
                scene.set_rect(id, at(x, 0.0, 90.0, 60.0));
            }
            scene.set_rect(ripple, at(0.0, 100.0, 80.0, 80.0));
            scene.arrange(1.5);
            scene.paint(None, true, &mut |_, _| Ok(None));
            scene.reveal(now);
            let held: ContainerVisual = top(&host).Children().unwrap().into_iter().next().unwrap().cast().unwrap();
            assert_eq!(kids(&held), 5);
            let inside = |at: usize| {
                let node: ContainerVisual = held.Children().unwrap().into_iter().nth(at).unwrap().cast().unwrap();
                let made: ContainerVisual = top(&node);
                let clipped: ContainerVisual = made.Children().unwrap().into_iter().nth(1).unwrap().cast().unwrap();
                (kids(&made), kids(&clipped))
            };
            assert_eq!((inside(0), inside(1)), ((2, 3), (2, 3)));
            scene.animate(group, &[(Property::Blur, 0.6)], EASE);
            scene.animate(pane, &[(Property::Glass, 0.0)], EASE);
            scene.arrange(1.5);
            let started = scene.reveal(now);
            let wrapped = held.Children().unwrap().into_iter().next().unwrap();
            assert_eq!(kids(&held), 1);
            assert_eq!(kids(&wrapped.cast::<LayerVisual>().unwrap().cast().unwrap()), 5);
            for later in started {
                if let Later::Tidy(node, run, _) = later {
                    scene.tidy(node, run);
                }
            }
            assert_eq!(kids(&held), 1);
            scene.arrange(1.25);
            scene.set(group, Property::Blur, 0.0);
            scene.set_content(pane, Content::Glass(GlassLook { blur: 0.0, ..dialog }));
            scene.arrange(1.25);
            scene.reveal(now);
            assert_eq!(kids(&held), 5);
            assert_eq!((inside(0), inside(1)), ((2, 2), (2, 3)));
            scene.remove(group);
            scene.arrange(1.25);
            assert!(scene.sound());
            surface::close(ui, window);
        });
        assert!(running.stop(Duration::from_secs(10)));
    }

    #[test]
    fn a_css_angle_runs_the_gradient_line_through_the_centre_to_the_far_corners() {
        let (down, across) = (line(180.0, 300.0, 38.0), line(90.0, 300.0, 38.0));
        assert!(close(down.0, (150.0, 0.0)) && close(down.1, (150.0, 38.0)), "{down:?}");
        assert!(close(across.0, (0.0, 19.0)) && close(across.1, (300.0, 19.0)), "{across:?}");
        let (up, corner) = (line(0.0, 40.0, 20.0), line(45.0, 100.0, 100.0));
        assert!(close(up.0, (20.0, 20.0)) && close(up.1, (20.0, 0.0)), "{up:?}");
        assert!(close(corner.0, (0.0, 100.0)) && close(corner.1, (100.0, 0.0)), "{corner:?}");
        let slant = line(135.0, 100.0, 50.0);
        assert!(close(slant.0, (12.5, -12.5)) && close(slant.1, (87.5, 62.5)), "{slant:?}");
    }

    #[test]
    fn stops_never_go_back_are_cut_to_the_ends_and_clear_stops_keep_their_neighbours_colour() {
        let (white, red, blue) = (
            Color { r: 255, g: 255, b: 255, a: 1.0 },
            Color { r: 255, g: 0, b: 0, a: 1.0 },
            Color { r: 0, g: 0, b: 255, a: 1.0 },
        );
        let black = Color { r: 0, g: 0, b: 0, a: 1.0 };
        let mask = [(0.0, CLEAR), (0.38, Color { a: 0.55, ..black }), (0.7, black)];
        assert_eq!(ramp(&mask), mask.to_vec());
        assert_eq!(ramp(&[(0.0, white), (1.0, CLEAR)]), [(0.0, white), (1.0, Color { a: 0.0, ..white })]);
        let split = ramp(&[(0.0, red), (0.5, CLEAR), (1.0, blue)]);
        let (clear_red, clear_blue) = (Color { a: 0.0, ..red }, Color { a: 0.0, ..blue });
        assert_eq!(split, [(0.0, red), (0.5, clear_red), (0.5 + 0.0005, clear_blue), (1.0, blue)]);
        assert_eq!(ramp(&[(0.5, red), (0.2, blue)]), [(0.5, red), (0.5, blue)]);
        let grey = Color { r: 128, g: 128, b: 128, a: 1.0 };
        assert_eq!(ramp(&[(-0.5, black), (0.5, white)]), [(0.0, grey), (0.5, white)]);
        assert_eq!(ramp(&[(0.0, black), (2.0, white)]), [(0.0, black), (1.0, grey)]);
        assert!(ramp(&[]).is_empty());
    }

    #[test]
    fn stripes_repeat_two_hard_bands_along_their_angle() {
        let (a, b) = (Color { r: 255, g: 255, b: 255, a: 0.09 }, Color { r: 255, g: 255, b: 255, a: 0.02 });
        let (start, end, stops) = stripes(135.0, (5.0, a), (5.0, b), 100.0, 100.0, 1.5);
        let step = 15.0 * std::f32::consts::FRAC_1_SQRT_2;
        assert!(close(start, (0.0, 0.0)) && close(end, (step, step)), "{start:?} {end:?}");
        assert_eq!(stops, [(0.0, a), (0.5, a), (0.5 + 0.0005, b), (1.0, b)]);
        let (_, _, uneven) = stripes(90.0, (3.0, a), (1.0, b), 40.0, 10.0, 1.0);
        assert_eq!(uneven[1..3], [(0.75, a), (0.75 + 0.0005, b)]);
    }

    #[test]
    fn dashes_fit_whole_along_the_line_as_chromium_draws_them() {
        assert_eq!(dashes(100.0, 1.0, true), Some((3.0, 2.0)));
        let (dash, gap) = dashes(103.0, 1.0, true).unwrap();
        assert_eq!(dash, 3.0);
        assert!((gap - 40.0 / 21.0).abs() < 1e-4, "{gap}");
        assert_eq!(dashes(30.0, 1.0, false), Some((3.0, 2.4)));
        assert_eq!(dashes(90.0, 3.0, true), Some((6.0, 3.0)));
        assert_eq!(dashes(5.0, 1.0, true), None);
    }

    #[test]
    fn a_border_on_some_sides_runs_only_along_them_and_turns_only_between_them() {
        let under = Sides { top: false, right: false, bottom: true, left: false };
        let bottom = trace(&Outline::of(100.0, 40.0, [0.0; 4]).inset(under, 0.5), under);
        assert_eq!(bottom, [Figure { start: (100.0, 39.5), steps: vec![Step::Line(0.0, 39.5)], closed: false }]);
        assert_eq!(length(&bottom[0]), 100.0);
        let corner = Sides { top: true, right: true, bottom: false, left: false };
        let turned = trace(&Outline::of(100.0, 40.0, [0.0, 8.0, 0.0, 0.0]), corner);
        let steps = vec![Step::Line(92.0, 0.0), Step::Arc(100.0, 8.0, 8.0), Step::Line(100.0, 40.0)];
        assert_eq!(turned, [Figure { start: (0.0, 0.0), steps, closed: false }]);
        assert!((length(&turned[0]) - (92.0 + 4.0 * PI + 32.0)).abs() < 1e-3);
        let sides = Sides { top: false, right: true, bottom: false, left: true };
        let apart = trace(&Outline::of(10.0, 20.0, [0.0; 4]), sides);
        assert_eq!(apart.len(), 2);
        assert!(apart.iter().all(|figure| !figure.closed && figure.steps.len() == 1));
        let whole = trace(&Outline::of(100.0, 40.0, [9.0; 4]), Sides::all());
        assert_eq!((whole.len(), whole[0].closed, whole[0].start, whole[0].steps.len()), (1, true, (9.0, 0.0), 8));
        assert!((length(&whole[0]) - (2.0 * 82.0 + 2.0 * 22.0 + 18.0 * PI)).abs() < 1e-3);
    }

    #[test]
    fn corners_are_kept_one_by_one_and_shrunk_together_when_they_would_meet() {
        let top = fit(&Corners { tl: 12.0, tr: 12.0, br: 0.0, bl: 0.0 }, (100, 20), 1.5);
        assert_eq!((top, even(top)), ([18.0, 18.0, 0.0, 0.0], false));
        let tall = fit(&Corners { tl: 30.0, tr: 10.0, br: 0.0, bl: 30.0 }, (100, 40), 1.0);
        assert!(tall.iter().zip([20.0, 20.0 / 3.0, 0.0, 20.0]).all(|(found, wanted)| (found - wanted).abs() < 1e-4));
        assert_eq!(fit(&Corners::all(9.0), (10, 10), 2.0), [5.0; 4]);
        assert_eq!(fitted([4.0; 4], 0.0, 10.0), [0.0; 4]);
        let lifted = Shadow { dx: 0.0, dy: 4.0, blur: 0.0, spread: 2.0, color: CLEAR, inset: false };
        let tab = BoxLook { radius: Corners { tl: 10.0, ..Corners::default() }, shadows: vec![lifted], ..plate(false) };
        let cast = shade((60, 30), &tab, 1.5).unwrap();
        assert_eq!((cast.hole.radii, cast.casts[0].shape.radii), ([15.0, 0.0, 0.0, 0.0], [18.0, 0.0, 0.0, 0.0]));
        let grown = cast.casts[0].shape;
        assert_eq!((grown.right - grown.left, cast.hole.right - cast.hole.left), (66.0, 60.0));
    }

    #[test]
    fn shadows_are_cast_last_first_and_an_inset_one_lies_inside_the_padding_box() {
        let dark = Color { r: 0, g: 0, b: 0, a: 0.5 };
        let lip = Shadow { dx: 0.0, dy: 1.0, blur: 0.0, spread: 0.0, color: dark, inset: true };
        let near = Shadow { dx: 0.0, dy: 2.0, blur: 4.0, spread: 0.0, color: dark, inset: false };
        let far = Shadow { dy: 8.0, blur: 16.0, ..near };
        let card = BoxLook { shadows: vec![lip, near, far], ..plate(false) };
        let shaded = shade((100, 40), &card, 1.0).unwrap();
        let (x, y) = (shaded.area.x as f32, shaded.area.y as f32);
        assert_eq!(shaded.casts.iter().map(|one| one.sigma).collect::<Vec<_>>(), [8.0, 2.0]);
        assert_eq!((shaded.area.x, shaded.area.y), (-28, -20));
        let inside = shaded.inside;
        assert_eq!((inside.left + x, inside.top + y, inside.right + x, inside.bottom + y), (1.0, 1.0, 99.0, 39.0));
        assert_eq!(inside.radii, [9.0; 4]);
        let hole = shaded.insets[0].shape;
        assert_eq!((hole.left + x, hole.top + y, hole.right + x, hole.bottom + y), (1.0, 2.0, 99.0, 40.0));
        assert!(shade((100, 40), &BoxLook { shadows: vec![lip], ..plate(false) }, 1.0).unwrap().casts.is_empty());
    }
}
