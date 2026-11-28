// ------------ Composed Canvas ------------
// A scene's nodes as compositor objects: a container per node in sibling order, box shapes, sprites and part visuals.
// Every value, state look and content blur runs on the compositor, and the pen draws text and shadows.

use std::any::{Any, TypeId};
use std::cell::{RefCell, RefMut};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Instant;

use windows::core::{Interface, Result, HRESULT, HSTRING};
use windows::UI::Composition::{
    CompositionEffectBrush, CompositionObject, CompositionPropertySet, CompositionStretch, CompositionSurfaceBrush,
    Compositor, ContainerVisual, ICompositionSurface, LayerVisual, ShapeVisual, SpriteVisual, Visual,
};
use windows_numerics::{Vector2, Vector3};

use crate::devices::{Devices, Generation, Health};
use crate::event::States;
use crate::flush::{Canvas, Channel, Ink, Painted};
use crate::look::{BoxLook, Clip, Content};
use crate::motion::{self, Clock};
use crate::scene::{resting, NodeId, Property};
use crate::spring::{Leg, Motion};
use crate::text::{Drawn, Text};
use crate::{clip, field, glass, image, path, scroll, video, Color, Px, Rect};

mod boxes;

pub(crate) use boxes::{fit, rimmed, shaped, stroke, Rim};
use boxes::{Body, Looks};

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
        Ink::Shadow(look, size) => boxes::shadow(generation, key, look, size, scale),
    })
}

// Draws a box shadow with the current devices and tells how they are on failure.
pub(crate) fn draw_shadow(devices: &mut Devices, key: u64, look: &BoxLook, size: (i32, i32), scale: f32) -> Painted {
    drawn(devices, key, |generation| boxes::shadow(generation, key, look, size, scale))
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

// ------------ Tests ------------
// A real compositor and devices behind never-shown windows check every canvas call and moving value.
// They also check a blurred group, a dressed glass panel, a shadow drawn into a real surface and the box maths.

#[cfg(test)]
mod tests;
