// ------------ Image Canvas ------------
// What an image node is on the compositor: its clipped frame, the sprite its picture is fitted into, the rounded mask,
// the first fade-in, a decoded kin standing in, and an animated picture's frames swapped onto the same brush.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use windows::core::{Interface, Result, HSTRING};
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_ROUNDED_RECT,
};
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::UI::Composition::{
    CompositionDrawingSurface, CompositionMaskBrush, CompositionObject, CompositionStretch, CompositionSurfaceBrush,
    Compositor, ContainerVisual, ICompositionSurface, SpriteVisual, Visual,
};
use windows_numerics::{Matrix3x2, Vector2, Vector3};

use super::film::{Frame, Roll};
use super::{with, Drawn, Found, ImageLook, Key, Showing, FADE};
use crate::compose::Compose;
use crate::decode;
use crate::devices::{self, Generation};
use crate::look::Content;
use crate::motion::{Clock, Timed};
use crate::scene::{NodeId, Property};
use crate::spring::Motion;
use crate::Rect;

// ------------ The Sprite ------------
// A clipped frame holds a sprite placed by fit, position, crop and mirror; rounded corners are a drawn mask.
// A decoded kin stands in while a node's own size decodes, and animated frames swap onto the same brush.

struct Sprite {
    frame: ContainerVisual,
    visual: SpriteVisual,
    brush: CompositionSurfaceBrush,
    masked: CompositionMaskBrush,
    mask: CompositionSurfaceBrush,
    mask_key: u64,
    mask_drawn: Option<(u32, Corner)>,
    rounded: bool,
    look: Option<ImageLook>,
    area: (i32, i32),
    shown: Option<Showing>,
    fade: Option<(Clock, Instant)>,
    roll: Option<Roll>,
}

#[derive(Default)]
struct Shown {
    sprites: HashMap<NodeId, Sprite>,
    fading: Vec<NodeId>,
}

// Returns the number of the current graphics devices, or none when there are none.
fn current(c: &Compose) -> Option<u32> {
    let mut devices = c.devices()?;
    let number = devices.current().map(|current| current.number());
    number
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Corner {
    size: (i32, i32),
    frame: Rect,
    bend: f32,
}

// Draws the white rounded mask for a sprite's corners onto a surface in its device slot.
fn cornered(generation: &mut Generation, key: u64, corner: &Corner) -> Drawn {
    let surface = generation.surface(key, corner.size.0, corner.size.1)?;
    let interop: ICompositionDrawingSurfaceInterop = surface.cast().map_err(|error| error.code())?;
    let mut offset = POINT::default();
    let context: ID2D1DeviceContext = unsafe { interop.BeginDraw(None, &mut offset) }.map_err(|error| error.code())?;
    let (x, y) = (offset.x as f32, offset.y as f32);
    let painted = (|| -> Result<()> {
        unsafe {
            context.SetDpi(96.0, 96.0);
            context.SetTransform(&Matrix3x2::identity());
            context.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            let (w, h) = (corner.size.0 as f32, corner.size.1 as f32);
            let area = D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h };
            context.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_ALIASED);
            context.Clear(Some(&D2D1_COLOR_F::default()));
            let white = context.CreateSolidColorBrush(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }, None)?;
            let Rect { x: left, y: top, w: wide, h: tall } = corner.frame;
            let rect = D2D_RECT_F { left: x + left, top: y + top, right: x + left + wide, bottom: y + top + tall };
            context
                .FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect, radiusX: corner.bend, radiusY: corner.bend }, &white);
            context.PopAxisAlignedClip();
        }
        Ok(())
    })()
    .map_err(|error| error.code());
    let ended = unsafe { interop.EndDraw() }.map_err(|error| error.code());
    painted.and(ended)?;
    Ok(surface)
}

impl Sprite {
    // Builds a node's clipped frame, sprite, brushes and mask slot, showing nothing yet.
    fn new(compositor: &Compositor) -> Result<Sprite> {
        let frame = compositor.CreateContainerVisual()?;
        frame.SetClip(&compositor.CreateInsetClip()?)?;
        let mask = compositor.CreateSurfaceBrush()?;
        mask.SetStretch(CompositionStretch::Fill)?;
        let visual = compositor.CreateSpriteVisual()?;
        let brush = compositor.CreateSurfaceBrush()?;
        brush.SetStretch(CompositionStretch::Fill)?;
        let masked = compositor.CreateMaskBrush()?;
        masked.SetSource(&brush)?;
        masked.SetMask(&mask)?;
        visual.SetBrush(&brush)?;
        frame.Children()?.InsertAtTop(&visual)?;
        let mask_key = with(|images| {
            images.slots += 1;
            devices::picture_key(images.slots)
        })
        .unwrap_or_default();
        Ok(Sprite {
            frame,
            visual,
            brush,
            masked,
            mask,
            mask_key,
            mask_drawn: None,
            rounded: false,
            look: None,
            area: (0, 0),
            shown: None,
            fade: None,
            roll: None,
        })
    }

    // Shows the node's picture or a decoded kin, asks for its decode, and places it, telling if a fade began.
    fn fit(&mut self, compositor: &Compositor, scale: f32, now: Option<u32>) -> Result<bool> {
        let Some(look) = self.look.clone() else {
            return Ok(false);
        };
        let (wide, tall) = (self.area.0.max(0) as f32, self.area.1.max(0) as f32);
        self.frame.SetSize(Vector2 { X: wide, Y: tall })?;
        let mut faded = false;
        if let Some(key) = Key::of(&look, self.area, scale) {
            let waiting = match with(|images| images.find(&key, now)) {
                Some(Found::Ready { surface, made, natural, film }) => {
                    faded = self.show(compositor, Showing { key: key.clone(), made, natural, film }, &surface)?;
                    false
                }
                Some(Found::Missing | Found::Waiting) => {
                    let kin = self.shown.as_ref().is_some_and(|shown| shown.key.kin(&key));
                    if !(kin && super::deferring()) {
                        with(|images| images.ask(&key, &look.source));
                    }
                    true
                }
                Some(Found::Failed) | None => false,
            };
            if waiting && self.shown.as_ref().is_none_or(|shown| !shown.key.kin(&key)) {
                if let Some((showing, surface)) = with(|images| images.stand_in(&key, now)).flatten() {
                    faded = self.show(compositor, showing, &surface)?;
                }
            }
        }
        self.place(&look)?;
        Ok(faded)
    }

    // Puts a picture on the brush, moving the cache hold to it, and fades in only the node's first picture.
    fn show(&mut self, compositor: &Compositor, showing: Showing, surface: &CompositionDrawingSurface) -> Result<bool> {
        let fade_ms = self.look.as_ref().map_or(0, |look| look.fade_ms);
        let before = self.shown.as_ref().map(|shown| shown.key.clone());
        if before.as_ref() != Some(&showing.key) {
            let fresh = before.as_ref().is_none_or(|old| old.origin != showing.key.origin);
            with(|images| {
                if let Some(old) = &before {
                    images.release(old);
                }
                images.hold(&showing.key);
                if fresh {
                    images.nudge();
                }
            });
        }
        let same = self.shown.as_ref().is_some_and(|shown| shown.key == showing.key && shown.made == showing.made);
        let rolling = same && matches!((&self.roll, &showing.film), (Some(roll), Some(film)) if roll.plays(film));
        if !rolling {
            self.brush.SetSurface(surface)?;
            self.roll = showing.film.clone().map(|film| Roll::new(film, surface.clone()));
        }
        self.shown = Some(showing);
        if before.is_some() || fade_ms == 0 {
            return Ok(false);
        }
        self.fade_in(compositor, fade_ms)?;
        Ok(true)
    }

    // Places and sizes the sprite for the picture's fit, position and crop, mirrored when asked.
    fn place(&self, look: &ImageLook) -> Result<()> {
        let Some(shown) = &self.shown else {
            return Ok(());
        };
        let spot = decode::spot(shown.natural, self.area, look);
        self.visual.SetOffset(Vector3 { X: spot.x, Y: spot.y, Z: 0.0 })?;
        self.visual.SetSize(Vector2 { X: spot.w, Y: spot.h })?;
        self.visual.SetCenterPoint(Vector3 { X: spot.w / 2.0, Y: spot.h / 2.0, Z: 0.0 })?;
        let across = if spot.flip { -1.0 } else { 1.0 };
        self.visual.SetScale(Vector3 { X: across, Y: 1.0, Z: 1.0 })
    }

    // Returns the mask a sprite's rounded corners need, or none when it has no corner radius.
    fn corner(&self, scale: f32) -> Option<Corner> {
        let (look, shown) = (self.look.as_ref()?, self.shown.as_ref()?);
        let (wide, tall) = (self.area.0.max(0) as f32, self.area.1.max(0) as f32);
        let bend = (look.radius.tl * scale).min(wide / 2.0).min(tall / 2.0).max(0.0);
        if bend <= 0.0 {
            return None;
        }
        let spot = decode::spot(shown.natural, self.area, look);
        let from = if spot.flip { wide - spot.x - spot.w } else { spot.x };
        let size = (spot.w.ceil().max(1.0) as i32, spot.h.ceil().max(1.0) as i32);
        Some(Corner { size, frame: Rect { x: -from, y: -spot.y, w: wide, h: tall }, bend })
    }

    // Starts the sprite's opacity fade-in on the spring clock and notes when it ends.
    fn fade_in(&mut self, compositor: &Compositor, ms: u32) -> Result<()> {
        let values = compositor.CreatePropertySet()?;
        let clock = Clock::start(compositor, Timed { curve: FADE, ms }, Duration::ZERO, Duration::ZERO)?;
        clock.scalar(&values, "Fade", 0.0, 1.0)?;
        let bound = compositor.CreateExpressionAnimationWithExpression(&HSTRING::from("p.Fade"))?;
        bound.SetReferenceParameter(&HSTRING::from("p"), &values)?;
        self.visual.cast::<CompositionObject>()?.StartAnimation(&HSTRING::from("Opacity"), &bound)?;
        self.fade = Some((clock, crate::clock::now() + Duration::from_millis(u64::from(ms))));
        Ok(())
    }

    // Ends the fade once its time is up, telling whether the sprite is now still.
    fn settle(&mut self, now: Instant) -> bool {
        match &self.fade {
            Some((_, ends)) if now < *ends => false,
            _ => {
                self.still();
                true
            }
        }
    }

    // Stops a running fade and sets the sprite fully opaque.
    fn still(&mut self) {
        if self.fade.take().is_none() {
            return;
        }
        if let Ok(object) = self.visual.cast::<CompositionObject>() {
            let _ = object.StopAnimation(&HSTRING::from("Opacity"));
        }
        let _ = self.visual.SetOpacity(1.0);
    }

    // Lets the sprite's picture and roll go and releases its hold in the cache.
    fn forget(&mut self) {
        self.still();
        self.roll = None;
        if let Some(showing) = self.shown.take() {
            with(|images| images.release(&showing.key));
        }
    }
}

impl Shown {
    // Drops finished fades from the list of sprites still fading.
    fn settle(&mut self, now: Instant) {
        let sprites = &mut self.sprites;
        self.fading.retain(|id| sprites.get_mut(id).is_some_and(|sprite| !sprite.settle(now)));
    }
}

impl Drop for Shown {
    // Releases every sprite's picture from the cache when the canvas goes.
    fn drop(&mut self) {
        for sprite in self.sprites.values_mut() {
            sprite.forget();
        }
    }
}

// ------------ Rolling ------------
// The nodes whose picture moves, and one pacer frame for them: a seen node shows the frame its clock is on, any other
// holds the frame it is on, and under reduced motion every one goes back to its first.

// Returns the nodes whose picture moves.
pub(crate) fn reels(c: &mut Compose) -> Vec<NodeId> {
    c.kept::<Shown>().sprites.iter().filter(|(_, sprite)| sprite.roll.is_some()).map(|(id, _)| *id).collect()
}

// Shows a frame surface on the sprite's brush, logging when that fails.
fn put_frame(sprite: &Sprite, surface: &CompositionDrawingSurface) {
    if let Err(error) = sprite.brush.SetSurface(surface) {
        log::debug!("An animated image's frame could not be shown: {error}");
    }
}

// Steps every moving node one pacer frame, uploading streamed frames, and tells whether any still moves.
pub(crate) fn roll(c: &mut Compose, now: Instant, seen: &[NodeId], calm: bool) -> bool {
    let mut more = false;
    let mut fills = Vec::new();
    for (id, sprite) in c.kept::<Shown>().sprites.iter_mut() {
        let Some(roll) = sprite.roll.as_mut() else {
            continue;
        };
        let (frame, going) = roll.next(now, seen.contains(id), calm);
        more |= going;
        if let Some(due) = roll.due().filter(|_| going) {
            super::film::due_at(due);
        }
        match frame {
            Some(Frame::Surface(surface)) => put_frame(sprite, &surface),
            Some(Frame::Pixels(pixels)) => fills.push((*id, roll.back(), pixels)),
            None => {}
        }
    }
    for (id, back, pixels) in fills {
        let filled = c.devices().and_then(|mut devices| {
            let current = devices.current()?;
            Some(current.refill(back.as_ref(), pixels.w, pixels.h, &pixels.data))
        });
        let Some(sprite) = c.kept::<Shown>().sprites.get_mut(&id) else {
            continue;
        };
        match filled {
            Some(Ok(surface)) => {
                put_frame(sprite, &surface);
                if let Some(roll) = sprite.roll.as_mut() {
                    roll.filled(surface);
                }
            }
            Some(Err(code)) => {
                log::debug!("An animated image's frame could not be uploaded: {code}")
            }
            None => {}
        }
    }
    more
}

// ------------ The Part ------------
// What the composed canvas calls for an image node: making, dressing, restyling and letting it go.

// Makes an image node's visuals and keeps them, replacing any earlier sprite for the node.
pub(crate) fn make(c: &mut Compose, id: NodeId, content: &Content) -> Option<Visual> {
    if !matches!(content, Content::Image(_)) {
        return None;
    }
    let sprite = match Sprite::new(c.compositor()) {
        Ok(sprite) => sprite,
        Err(error) => {
            log::error!("An image's visuals could not be made: {error}");
            return None;
        }
    };
    let visual = sprite.frame.cast::<Visual>().ok();
    if let Some(mut old) = c.kept::<Shown>().sprites.insert(id, sprite) {
        old.forget();
    }
    visual
}

// Dresses an image node for its look and box: its picture, fade and rounded mask.
pub(crate) fn dress(c: &mut Compose, id: NodeId, content: &Content, rect: Rect) {
    let Content::Image(look) = content else {
        return;
    };
    let (scale, now, compositor) = (c.scale(), current(c), c.compositor().clone());
    let shown = c.kept::<Shown>();
    shown.settle(crate::clock::now());
    let Some(sprite) = shown.sprites.get_mut(&id) else {
        return;
    };
    (sprite.look, sprite.area) = (Some(look.clone()), (rect.w.round() as i32, rect.h.round() as i32));
    match sprite.fit(&compositor, scale, now) {
        Ok(true) => shown.fading.push(id),
        Ok(false) => {}
        Err(error) => log::debug!("An image could not be dressed: {error}"),
    }
    let (wanted, key) = (sprite.corner(scale), sprite.mask_key);
    let stale = match (&wanted, &sprite.mask_drawn) {
        (Some(want), Some((made, drawn))) => now != Some(*made) || drawn != want,
        (Some(_), None) => true,
        (None, _) => false,
    };
    let drawn = match (wanted, stale) {
        (Some(want), true) => c.devices().and_then(|mut devices| {
            let generation = devices.current()?;
            let made = generation.number();
            cornered(generation, key, &want).ok().map(|surface| (made, want, surface))
        }),
        _ => None,
    };
    let Some(sprite) = c.kept::<Shown>().sprites.get_mut(&id) else {
        return;
    };
    if let Some((made, want, surface)) = drawn {
        if sprite.mask.SetSurface(&surface).is_ok() {
            sprite.mask_drawn = Some((made, want));
        }
    }
    let rounded = wanted.is_some() && sprite.mask_drawn.is_some();
    if sprite.rounded != rounded {
        sprite.rounded = rounded;
        let set = if rounded { sprite.visual.SetBrush(&sprite.masked) } else { sprite.visual.SetBrush(&sprite.brush) };
        if let Err(error) = set {
            log::debug!("An image's corners could not be set: {error}");
        }
    }
}

// Asks again for pictures on new devices, or lets every picture go when the devices are gone.
pub(crate) fn restyle(c: &mut Compose, id: NodeId, scale: f32) {
    let now = current(c);
    let shown = c.kept::<Shown>();
    shown.settle(crate::clock::now());
    let Some(sprite) = shown.sprites.get_mut(&id) else {
        return;
    };
    let Some(now) = now else {
        sprite.forget();
        sprite.mask_drawn = None;
        if sprite.rounded {
            sprite.rounded = false;
            let _ = sprite.visual.SetBrush(&sprite.brush);
        }
        let _ = sprite.mask.SetSurface(None::<&ICompositionSurface>);
        let _ = sprite.brush.SetSurface(None::<&ICompositionSurface>);
        return;
    };
    match (&sprite.shown, &sprite.look) {
        (Some(showing), Some(look)) if showing.made != now => {
            with(|images| images.ask(&showing.key, &look.source));
        }
        (None, Some(look)) => {
            let Some(key) = Key::of(look, sprite.area, scale) else {
                return;
            };
            with(|images| {
                if matches!(images.find(&key, Some(now)), Found::Missing) {
                    images.ask(&key, &look.source);
                }
            });
        }
        _ => {}
    }
}

// Animates nothing and returns false, since a video node has no animated properties.
pub(crate) fn animate(_c: &mut Compose, _id: NodeId, _property: Property, _value: f32, _motion: &Motion) -> bool {
    false
}

// Lets an image node's sprite go and forgets its mask on the current devices.
pub(crate) fn discard(c: &mut Compose, id: NodeId) {
    let shown = c.kept::<Shown>();
    let key = shown.sprites.remove(&id).map(|mut sprite| {
        sprite.forget();
        sprite.mask_key
    });
    shown.fading.retain(|kept| *kept != id);
    shown.settle(crate::clock::now());
    if let (Some(key), Some(mut devices)) = (key, c.devices()) {
        if let Some(generation) = devices.current() {
            generation.forget(key);
        }
    }
}
