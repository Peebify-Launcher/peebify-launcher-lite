// ------------ On The Canvas ------------
// A field on the compositor is its drawn text and a caret sprite blinking at the system's caret rate.
// It keeps what it was last handed, so a resize, a new scale or new devices draw it again.

use std::collections::HashMap;

use windows::core::{Interface, Result as Tried, HSTRING};
use windows::Foundation::TimeSpan;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, D2D1_ANTIALIAS_MODE_ALIASED, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::System::WinRT::Composition::ICompositionDrawingSurfaceInterop;
use windows::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime;
use windows::UI::Composition::{
    AnimationIterationBehavior, CompositionColorBrush, CompositionDrawingSurface, CompositionStretch,
    CompositionSurfaceBrush, Compositor, ContainerVisual, ICompositionSurface, SpriteVisual, Visual,
};
use windows_numerics::{Matrix3x2, Vector2, Vector3};

use crate::compose::Compose;
use crate::look::Content;
use crate::scene::{NodeId, Property};
use crate::spring::Motion;
use crate::{Color, Rect};
use super::{handed, FieldLook, Shown, BLINK_FOREVER, SURFACE_KEY};

struct Drawn {
    id: NodeId,
    sprite: SpriteVisual,
    brush: CompositionSurfaceBrush,
    caret: SpriteVisual,
    tint: CompositionColorBrush,
    surface: Option<(u32, (i32, i32), CompositionDrawingSurface)>,
    size: (i32, i32),
    look: Option<FieldLook>,
    shown: Shown,
    blinking: Option<u32>,
}

#[derive(Default)]
struct Fields(HashMap<u32, Drawn>);

// Makes a field's container with its text sprite and a hidden caret sprite.
fn made(compositor: &Compositor, id: NodeId) -> Tried<(ContainerVisual, Drawn)> {
    let root = compositor.CreateContainerVisual()?;
    let sprite = compositor.CreateSpriteVisual()?;
    let brush = compositor.CreateSurfaceBrush()?;
    brush.SetStretch(CompositionStretch::None)?;
    brush.SetHorizontalAlignmentRatio(0.0)?;
    brush.SetVerticalAlignmentRatio(0.0)?;
    sprite.SetBrush(&brush)?;
    let caret = compositor.CreateSpriteVisual()?;
    let tint = compositor.CreateColorBrush()?;
    caret.SetBrush(&tint)?;
    caret.SetOpacity(0.0)?;
    root.Children()?.InsertAtTop(&sprite)?;
    root.Children()?.InsertAtTop(&caret)?;
    let drawn = Drawn {
        id,
        sprite,
        brush,
        caret,
        tint,
        surface: None,
        size: (0, 0),
        look: None,
        shown: Shown::default(),
        blinking: None,
    };
    Ok((root, drawn))
}

// Makes a field's visuals on the compositor and keeps them by its node.
pub(crate) fn make(c: &mut Compose, id: NodeId, content: &Content) -> Option<Visual> {
    let compositor = c.compositor().clone();
    let (root, mut drawn) = match made(&compositor, id) {
        Ok(made) => made,
        Err(error) => {
            log::error!("A field's visuals could not be made: {error}");
            return None;
        }
    };
    if let Content::Field(look) = content {
        drawn.look = Some(look.clone());
    }
    c.kept::<Fields>().0.insert(id.index, drawn);
    root.cast().ok()
}

// Takes the field's new look, size and handed drawing, then paints it.
pub(crate) fn dress(c: &mut Compose, id: NodeId, content: &Content, rect: Rect) {
    let handed = handed(id);
    let Some(drawn) = c.kept::<Fields>().0.get_mut(&id.index).filter(|drawn| drawn.id == id) else {
        return;
    };
    if let Content::Field(look) = content {
        drawn.look = Some(look.clone());
    }
    drawn.size = (rect.w as i32, rect.h as i32);
    if let Some(shown) = handed {
        drawn.shown = shown;
    }
    paint(c, id);
}

// Paints the field again at a new scale.
pub(crate) fn restyle(c: &mut Compose, id: NodeId, _scale: f32) {
    paint(c, id);
}

// Animates nothing and returns false, since a video node has no animated properties.
pub(crate) fn animate(_c: &mut Compose, _id: NodeId, _property: Property, _value: f32, _motion: &Motion) -> bool {
    false
}

// Drops a field's visuals when its node goes.
pub(crate) fn discard(c: &mut Compose, id: NodeId) {
    let fields = &mut c.kept::<Fields>().0;
    if fields.get(&id.index).is_some_and(|drawn| drawn.id == id) {
        fields.remove(&id.index);
    }
}

// Draws the field's surface and places its caret.
fn paint(c: &mut Compose, id: NodeId) {
    let compositor = c.compositor().clone();
    let Some(mut drawn) = c.kept::<Fields>().0.remove(&id.index) else {
        return;
    };
    if let Some(mut devices) = c.devices() {
        if let Err(error) = draw(&mut devices, &mut drawn) {
            let _ = devices.failed(error.code());
        }
    }
    if let Err(error) = place_caret(&compositor, &mut drawn) {
        log::debug!("A field's caret could not be placed: {error}");
    }
    c.kept::<Fields>().0.insert(id.index, drawn);
}

// Draws a field into its own surface, made again for new devices or a new size.
fn draw(devices: &mut crate::devices::Devices, drawn: &mut Drawn) -> Tried<()> {
    let Some(generation) = devices.current() else {
        drawn.surface = None;
        return drawn.brush.SetSurface(None::<&ICompositionSurface>);
    };
    let (number, size) = (generation.number(), (drawn.size.0.max(1), drawn.size.1.max(1)));
    let surface = match &drawn.surface {
        Some((kept, at, surface)) if *kept == number && *at == size => surface.clone(),
        _ => {
            let made = generation.surface(SURFACE_KEY, size.0, size.1).map_err(windows::core::Error::from);
            generation.forget(SURFACE_KEY);
            let made = made?;
            drawn.brush.SetSurface(&made)?;
            drawn.surface = Some((number, size, made.clone()));
            made
        }
    };
    drawn.sprite.SetSize(Vector2 { X: size.0 as f32, Y: size.1 as f32 })?;
    let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
    let mut offset = POINT::default();
    let context: ID2D1DeviceContext = unsafe { interop.BeginDraw(None, &mut offset) }?;
    let painted = fill(&context, drawn, offset, size);
    let ended = unsafe { interop.EndDraw() };
    painted.and(ended)
}

// Turns a colour into a Direct2D colour.
fn color(color: Color) -> D2D1_COLOR_F {
    let channel = |value: u8| f32::from(value) / 255.0;
    D2D1_COLOR_F { r: channel(color.r), g: channel(color.g), b: channel(color.b), a: color.a }
}

// Returns a rectangle as a Direct2D rectangle.
fn area(found: &Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: found.x, top: found.y, right: found.x + found.w, bottom: found.y + found.h }
}

// Draws the selection, the text or placeholder and the clause lines into the field's surface.
fn fill(context: &ID2D1DeviceContext, drawn: &Drawn, offset: POINT, size: (i32, i32)) -> Tried<()> {
    let whole = D2D_RECT_F { left: 0.0, top: 0.0, right: size.0 as f32, bottom: size.1 as f32 };
    unsafe {
        context.SetDpi(96.0, 96.0);
        context.SetTransform(&Matrix3x2::translation(offset.x as f32, offset.y as f32));
        context.PushAxisAlignedClip(&whole, D2D1_ANTIALIAS_MODE_ALIASED);
        context.Clear(Some(&D2D1_COLOR_F::default()));
        context.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
    }
    crate::text::tune(context);
    let drawing = (|| -> Tried<()> {
        let (Some(look), Some(layout)) = (&drawn.look, &drawn.shown.layout) else {
            return Ok(());
        };
        let shown = &drawn.shown;
        if !shown.selection.is_empty() {
            let brush = unsafe { context.CreateSolidColorBrush(&color(look.selection), None) }?;
            for band in &shown.selection {
                unsafe { context.FillRectangle(&area(band), &brush) };
            }
        }
        let ink = if shown.placeholder { look.placeholder_color } else { look.text.color };
        let brush = unsafe { context.CreateSolidColorBrush(&color(ink), None) }?;
        let at = Vector2 { X: shown.x, Y: shown.top };
        unsafe { context.DrawTextLayout(at, layout, &brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT) };
        for line in &shown.lines {
            unsafe { context.FillRectangle(&area(line), &brush) };
        }
        Ok(())
    })();
    unsafe { context.PopAxisAlignedClip() };
    drawing
}

// Places the caret sprite and starts its blink, hiding it when there is no caret to show.
fn place_caret(compositor: &Compositor, drawn: &mut Drawn) -> Tried<()> {
    let shown = !crate::probe::driven() && drawn.look.as_ref().is_some_and(|look| !look.hidden);
    let Some(caret) = drawn.shown.caret.filter(|_| shown) else {
        drawn.blinking = None;
        drawn.caret.StopAnimation(&HSTRING::from("Opacity"))?;
        return drawn.caret.SetOpacity(0.0);
    };
    if let Some(look) = &drawn.look {
        let tint = windows::UI::Color {
            A: (look.caret.a.clamp(0.0, 1.0) * 255.0).round() as u8,
            R: look.caret.r,
            G: look.caret.g,
            B: look.caret.b,
        };
        drawn.tint.SetColor(tint)?;
    }
    drawn.caret.SetOffset(Vector3 { X: caret.x, Y: caret.y, Z: 0.0 })?;
    drawn.caret.SetSize(Vector2 { X: caret.w, Y: caret.h })?;
    if drawn.blinking == Some(drawn.shown.blink) {
        return Ok(());
    }
    drawn.blinking = Some(drawn.shown.blink);
    drawn.caret.StopAnimation(&HSTRING::from("Opacity"))?;
    drawn.caret.SetOpacity(1.0)?;
    let period = unsafe { GetCaretBlinkTime() };
    if period == 0 || period == BLINK_FOREVER {
        return Ok(());
    }
    let blink = compositor.CreateScalarKeyFrameAnimation()?;
    let step = compositor.CreateStepEasingFunction()?;
    blink.InsertKeyFrame(0.0, 1.0)?;
    blink.InsertKeyFrameWithEasingFunction(0.5, 0.0, &step)?;
    blink.InsertKeyFrameWithEasingFunction(1.0, 1.0, &step)?;
    blink.SetDuration(TimeSpan { Duration: i64::from(period) * 2 * 10_000 })?;
    blink.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
    drawn.caret.StartAnimation(&HSTRING::from("Opacity"), &blink)
}
