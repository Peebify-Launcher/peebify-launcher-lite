// ------------ Mod Cards And Pictures ------------
// A GameBanana mod's pictures: fetching them, the list's mod cards, the mod page's hero with its thumbnail strip,
// and the full-window lightbox that steps through them, closes on Escape and keeps the focus inside while open.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use peebify_ui::event::{Access, Cursor, Event, Focus, Input, Role};
use peebify_ui::image::{self, Fit, ImageLook, Source};
use peebify_ui::look::{Align, Clip, Content, Corners, Dim, Direction, Edges, Position, Style};
use peebify_ui::motion::Timed;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::{window, Color};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};

use super::browse_mods::{line, margin_top, shrinking, stat};
use crate::views::app::Cx;
use crate::views::components::ui::panels::pulse;
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement};
use crate::views::components::ui::{activated, flow, glyph, ink_to, label, lit, plain_box, plant_icon, plate};
use crate::views::components::ui::{pressable, Icon, Ink};
use crate::views::lib::format::fmt_compact;
use crate::views::lib::gamebanana::GameBananaMod;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{EYE, HEART};
use crate::views::lib::motion::{css, EASE_OUT, HOVER_MS};
use crate::views::lib::page_preload::warm_remote;
use crate::views::lib::remote_image;
use crate::views::store::Changed;
use crate::views::theme::{self, black, white, ACCENT_B, RADIUS_TILE, RADIUS_UI};

mod viewer;
pub use viewer::{Lightbox, LightboxOut, LightboxProps};

const FADE: Timed = Timed { curve: EASE_OUT, ms: 150 };
const WIDEST: f32 = 0.88;
const TALLEST: f32 = 0.85;
const WAITING: (f32, f32) = (0.7, 0.6);
const EDGE: f32 = 20.0;
const COUNTER_LIFT: f32 = 24.0;
const ROUND_INK: Ink = Ink { rest: white(0.7), hover: white(1.0) };
const THUMB_ASPECT: f32 = 1.6;
const ZOOM: f32 = 1.03;
const ZOOM_MS: u32 = 200;
const PRESS: f32 = 0.99;
const HERO_LEAST: f32 = 200.0;
const HERO_MOST: f32 = 420.0;
const THUMB: (f32, f32) = (86.0, 56.0);
const MOST_FETCHING: usize = 6;
const STRIP: ScrollLook = ScrollLook { axis: Axis::Horizontal, bar: Bar::Hover(6.0), fade: 0.0, contain: false };

// ------------ Fetching ------------
// Each address is fetched once, at most six at a time in the order asked, and a failed one stays failed.
// A fresh arrival is handed out for one update only, after which the shared picture cache has it.

#[derive(Clone, Debug)]
pub enum Picture {
    Waiting,
    Ready(Source),
    Failed,
}

#[derive(Default)]
pub struct Pictures {
    landed: Rc<RefCell<Vec<(String, Option<Source>)>>>,
    waiting: HashSet<String>,
    failed: HashSet<String>,
    fresh: HashMap<String, Source>,
}

impl Pictures {
    // Returns a picture's state, starting its fetch when it is new and fewer than six are in flight.
    pub fn want(&mut self, cx: &mut Cx, url: &str) -> Picture {
        if let Some(source) = self.fresh.get(url) {
            return Picture::Ready(source.clone());
        }
        if self.failed.contains(url) {
            return Picture::Failed;
        }
        if self.waiting.contains(url) {
            return Picture::Waiting;
        }
        if let Some(source) = remote_image::cached(cx.ui, url) {
            return Picture::Ready(source);
        }
        if self.waiting.len() >= MOST_FETCHING {
            return Picture::Waiting;
        }
        self.waiting.insert(url.to_string());
        let (landed, address) = (self.landed.clone(), url.to_string());
        remote_image::fetch(cx, url, move |cx, _, source| {
            if let Ok(mut landed) = landed.try_borrow_mut() {
                landed.push((address, source));
            }
            cx.stores.changed.insert(Changed::MODS);
        });
        Picture::Waiting
    }

    // Takes in the pictures that arrived, keeping them for this update and noting failures for good.
    pub fn land(&mut self) {
        let landed = self.landed.try_borrow_mut().map(|mut landed| std::mem::take(&mut *landed)).unwrap_or_default();
        for (url, source) in landed {
            self.waiting.remove(&url);
            match source {
                Some(source) => {
                    self.fresh.insert(url, source);
                }
                None => {
                    self.failed.insert(url);
                }
            }
        }
    }

    // Drops this update's fresh pictures, leaving them to the shared picture cache.
    pub fn settle(&mut self) {
        self.fresh.clear();
    }
}

// Returns a style that covers its parent edge to edge.
fn fill() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

// Adds a line of centred text.
fn words(scene: &mut Scene, parent: NodeId, text: &str, size: f32, color: Color) -> NodeId {
    let mut look = label(text, theme::sans(size, 400), color);
    look.centered = true;
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, flow());
    node
}

// ------------ Glyph Button ------------
// A button that is only an icon on a fill that lightens under the pointer, named for screen readers but with no
// tooltip, as the web's plain icon buttons: the lightbox's round ones and the mod page's back arrow.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphLook {
    pub icon: Icon,
    pub pad: f32,
    pub radius: f32,
    pub fill: Color,
    pub hover_fill: Color,
    pub ink: Ink,
}

pub struct GlyphButton {
    pub node: NodeId,
    icon: NodeId,
    look: GlyphLook,
}

// Returns a glyph button's square size with its icon centred.
pub fn glyph_style(look: GlyphLook) -> Style {
    let side = look.icon.size + 2.0 * look.pad;
    Style { size: (Dim::Px(side), Dim::Px(side)), align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() }
}

impl GlyphButton {
    // Plants an icon-only button named for screen readers, with no tooltip.
    pub fn plant(scene: &mut Scene, parent: NodeId, look: GlyphLook, name: &str) -> GlyphButton {
        let rest = plate(look.fill, None, look.radius);
        let hover = plate(look.hover_fill, None, look.radius);
        let node = scene.add(parent, Content::Box(rest.clone()));
        scene.set_style(node, glyph_style(look));
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_states(node, lit(&rest, hover, None));
        scene.set_access(node, Access::new(Role::Button, name));
        let icon = plant_icon(scene, node, look.icon, look.ink.drawn(false));
        ink_to(scene, icon, look.ink, false);
        GlyphButton { node, icon, look }
    }

    // Brightens the icon under the pointer and tells whether the button was pressed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if let Event::Hover { node, on } = event {
            let (icon, look) = (self.icon, self.look);
            if let (true, Some(scene)) = (*node == self.node, cx.scene()) {
                scene.set_content(icon, Content::Path(glyph(look.icon.shape, look.ink.drawn(*on))));
                ink_to(scene, icon, look.ink, *on);
            }
            return None;
        }
        activated(cx, self.node, event).then_some(())
    }
}

// Returns the look of a round lightbox button for an icon.
fn round(icon: &'static [&'static str], size: f32, padding: f32) -> GlyphLook {
    let icon = Icon { shape: icon, size, spin: false };
    let radius = (size + 2.0 * padding) / 2.0;
    GlyphLook { icon, pad: padding, radius, fill: white(0.08), hover_fill: white(0.15), ink: ROUND_INK }
}

// ------------ Card Thumbnail ------------
// A 16:10 frame on a dark fill that pulses while loading and says No preview without a picture.
// A picture decoded before shows at once, a new one fades in.

pub struct CardThumb {
    pub frame: NodeId,
    card: NodeId,
    url: Option<String>,
    waiting: Option<NodeId>,
    image: Option<NodeId>,
    settled: bool,
}

impl CardThumb {
    // Plants a card's 16:10 picture frame, pulsing while it waits or saying No preview without a picture.
    pub fn plant(scene: &mut Scene, parent: NodeId, card: NodeId, url: Option<String>) -> CardThumb {
        let frame = scene.add(parent, Content::Box(plate(black(0.3), None, 0.0)));
        let size = (Dim::Pct(100.0), Dim::Auto);
        let style = Style { size, aspect: Some(THUMB_ASPECT), align: Align::Center, justify: Align::Center, ..flow() };
        scene.set_style(frame, style);
        scene.set_clip(frame, Clip::Rounded(Corners::default()));
        let mut thumb = CardThumb { frame, card, url, waiting: None, image: None, settled: false };
        if thumb.url.is_none() {
            thumb.no_preview(scene);
        } else {
            let waiting = scene.add(frame, Content::Box(plate(white(0.05), None, 0.0)));
            scene.set_style(waiting, fill());
            pulse(scene, waiting);
            thumb.waiting = Some(waiting);
        }
        thumb
    }

    // Shows the card picture once it is ready, at once when already decoded, else hidden until it is.
    pub fn picture(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        let Some(url) = self.url.clone().filter(|_| !self.settled && self.image.is_none()) else {
            return;
        };
        let got = pictures.want(cx, &url);
        let scale = window::scale(cx.ui, cx.window);
        let Some(scene) = cx.scene() else {
            return;
        };
        match got {
            Picture::Waiting => {}
            Picture::Failed => self.no_preview(scene),
            Picture::Ready(source) => {
                let look = ImageLook::of(source);
                let decoded = image::ready(&look, scale);
                let image = scene.add(self.frame, Content::Image(look));
                scene.set_style(image, fill());
                scene.set(image, Property::Opacity, if decoded { 1.0 } else { 0.0 });
                self.image = Some(image);
                if let (true, Some(waiting)) = (decoded, self.waiting.take()) {
                    scene.remove(waiting);
                }
            }
        }
    }

    // Zooms the picture under the pointer and fades it in, or shows No preview, once it decodes.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) {
        let Some(scene) = cx.scene() else {
            return;
        };
        match event {
            Event::Hover { node, on } if *node == self.card => {
                if let Some(image) = self.image {
                    scene.animate(image, &[(Property::Scale, if *on { ZOOM } else { 1.0 })], css(ZOOM_MS));
                }
            }
            Event::Image { node, ok: true } if Some(*node) == self.image => {
                self.settled = true;
                if let Some(waiting) = self.waiting.take() {
                    scene.remove(waiting);
                }
                scene.animate(*node, &[(Property::Opacity, 1.0)], css(ZOOM_MS));
                if scene.state(self.card).hovered {
                    scene.animate(*node, &[(Property::Scale, ZOOM)], css(ZOOM_MS));
                }
            }
            Event::Image { node, ok: false } if Some(*node) == self.image => self.no_preview(scene),
            _ => {}
        }
    }

    // Clears the frame and says No preview.
    fn no_preview(&mut self, scene: &mut Scene) {
        self.settled = true;
        for node in [self.waiting.take(), self.image.take()].into_iter().flatten() {
            scene.remove(node);
        }
        words(scene, self.frame, &t("mods.browse.noPreview"), 12.0, white(0.25));
    }
}

// ------------ Mod Cards ------------
// The name's tooltip box takes clicks on the name, so those open the mod too.
// While the first page loads, pulsing placeholders of the same shape stand in.

pub struct Card {
    node: NodeId,
    thumb: CardThumb,
    name: Hint,
}

impl Card {
    // Plants a mod card with its picture, name, author, likes, views and category.
    pub fn plant(cx: &mut Cx, grid: NodeId, found: &GameBananaMod) -> Option<Card> {
        let scene = cx.scene()?;
        let rest = plate(white(0.04), Some((white(0.08), false)), RADIUS_UI);
        let hover = plate(white(0.07), Some((white(0.2), false)), RADIUS_UI);
        let node = scene.add(grid, Content::Box(rest.clone()));
        scene.set_style(node, Style { direction: Direction::Column, padding: Edges::all(1.0), ..flow() });
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_states(node, lit(&rest, hover, Some(PRESS)));
        scene.set_access(node, Access::new(Role::Button, &found.name));
        let inner = scene.add(node, Content::Group);
        scene.set_style(inner, Style { direction: Direction::Column, ..flow() });
        scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
        let url = found.thumbnail_url.clone().filter(|url| !url.is_empty());
        let thumb = CardThumb::plant(scene, inner, node, url);
        let text = scene.add(inner, Content::Group);
        scene.set_style(text, Style { direction: Direction::Column, padding: Edges::all(12.0), ..shrinking() });
        let tip = HintProps { tip: Some(found.name.clone()), placement: Placement::Bottom, wrap: None };
        let name = Hint::plant(cx, text, tip);
        let author = found.submitter.clone().unwrap_or_else(|| t("mods.browse.unknownAuthor"));
        let scene = cx.scene()?;
        scene.set_style(name.node, shrinking());
        let title = scene.add(name.node, Content::Text(line(&found.name, 13.0, 500, white(1.0))));
        scene.set_style(title, Style { grow: 1.0, ..shrinking() });
        let by = scene.add(text, Content::Text(line(&author, 11.5, 400, white(0.55))));
        scene.set_style(by, Style { margin: margin_top(2.0), ..shrinking() });
        let stats = scene.add(text, Content::Group);
        let style = Style { align: Align::Center, gap: (12.0, 0.0), margin: margin_top(8.0), ..shrinking() };
        scene.set_style(stats, style);
        scene.set(stats, Property::Opacity, 0.55);
        stat(scene, stats, HEART, 11.0, &fmt_compact(found.likes), 11.0);
        stat(scene, stats, EYE, 11.0, &fmt_compact(found.views), 11.0);
        if let Some(category) = found.category.as_deref().filter(|category| !category.is_empty()) {
            let kind = scene.add(stats, Content::Text(line(category, 11.0, 400, white(1.0))));
            scene.set_style(kind, shrinking());
        }
        Some(Card { node, thumb, name })
    }

    // Asks for the card's picture and shows it once ready.
    pub fn picture(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        self.thumb.picture(cx, pictures);
    }

    // Tells whether the card or its name was clicked, so the mod should open.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.thumb.event(cx, event);
        if matches!(event, Event::Click { node, .. } if *node == self.name.node) {
            return true;
        }
        !self.name.event(cx, event) && activated(cx, self.node, event)
    }

    // Removes the card's name tooltip.
    pub fn remove(self, cx: &mut Cx) {
        self.name.remove(cx);
    }
}

// Plants a pulsing placeholder card of the same shape as a mod card.
pub fn plant_placeholder(scene: &mut Scene, grid: NodeId) {
    let card = scene.add(grid, Content::Box(plate(white(0.03), Some((white(0.06), false)), RADIUS_UI)));
    scene.set_style(card, Style { direction: Direction::Column, padding: Edges::all(1.0), ..flow() });
    scene.set_clip(card, Clip::Rounded(Corners::all(RADIUS_UI)));
    let thumb = scene.add(card, Content::Box(plate(white(0.05), None, 0.0)));
    scene.set_style(thumb, Style { size: (Dim::Pct(100.0), Dim::Auto), aspect: Some(THUMB_ASPECT), ..flow() });
    pulse(scene, thumb);
    let text = scene.add(card, Content::Group);
    scene.set_style(text, Style { direction: Direction::Column, padding: Edges::all(12.0), ..flow() });
    for (width, height, top, fill) in [(75.0, 13.0, 0.0, 0.06), (50.0, 11.0, 8.0, 0.05)] {
        let bar = scene.add(text, Content::Box(plate(white(fill), None, 4.0)));
        let size = (Dim::Pct(width), Dim::Px(height));
        scene.set_style(bar, Style { size, margin: margin_top(top), ..flow() });
        pulse(scene, bar);
    }
}
// ------------ Hero ------------
// The hero keeps its picture's shape between 200 and 420 px tall, fitted from the top.
// The small preview shows under the full picture until the full one has loaded.

// Returns the hero's height for its width, following the picture's shape between 200 and 420 px.
pub fn hero_height(width: f32, natural: Option<(u32, u32)>) -> f32 {
    match natural.filter(|(w, h)| *w > 0 && *h > 0) {
        Some((w, h)) => (width * h as f32 / w as f32).min(HERO_MOST).max(HERO_LEAST),
        None => HERO_LEAST,
    }
}

#[derive(Default)]
struct Shot {
    group: Option<NodeId>,
    image: Option<NodeId>,
    loaded: bool,
    failed: bool,
}

pub struct Hero {
    pub button: NodeId,
    pub url: String,
    inner: NodeId,
    waiting: Option<NodeId>,
    unavailable: Option<NodeId>,
    chip: Option<NodeId>,
    preview: Option<String>,
    full: Shot,
    small: Shot,
    width: f32,
}

impl Hero {
    // Plants the hero button at the top of the gallery with a pulse and layers for its pictures.
    pub fn plant(scene: &mut Scene, gallery: NodeId, url: String, preview: Option<String>) -> Hero {
        let button = scene.insert(gallery, 0, Content::Box(plate(black(0.35), None, RADIUS_UI)));
        scene.set_style(button, Style { size: (Dim::Pct(100.0), Dim::Px(HERO_LEAST)), ..flow() });
        scene.set_input(button, Input { cursor: Cursor::ZoomIn, ..pressable(Focus::Stop, false) });
        scene.set_access(button, Access::new(Role::Button, &t("mods.browse.viewFullSize")));
        scene.watch_size(button, true);
        let inner = scene.add(button, Content::Group);
        scene.set_style(inner, Style { align: Align::Center, justify: Align::Center, ..fill() });
        scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_UI)));
        let waiting = scene.add(inner, Content::Box(plate(white(0.04), None, 0.0)));
        scene.set_style(waiting, fill());
        pulse(scene, waiting);
        let mut layer = || {
            let group = scene.add(inner, Content::Group);
            scene.set_style(group, fill());
            Shot { group: Some(group), ..Shot::default() }
        };
        let small = if preview.is_some() { layer() } else { Shot::default() };
        let full = layer();
        let (waiting, width) = (Some(waiting), 0.0);
        Hero { button, url, inner, waiting, unavailable: None, chip: None, preview, full, small, width }
    }

    // Tells whether the small preview should still show, until the full picture loads.
    fn previewing(&self) -> bool {
        self.preview.is_some() && !self.full.loaded && !self.small.failed
    }

    // Draws the i of n chip, or none when there is only one picture.
    pub fn chip(&mut self, scene: &mut Scene, at: usize, count: usize) {
        if let Some(chip) = self.chip.take() {
            scene.remove(chip);
        }
        if count < 2 {
            return;
        }
        let chip = scene.add(self.inner, Content::Box(plate(black(0.6), None, 999.0)));
        let inset = Edges { top: Dim::Auto, right: Dim::Px(12.0), bottom: Dim::Px(12.0), left: Dim::Auto };
        let padding = Edges { top: 4.0, right: 10.0, bottom: 4.0, left: 10.0 };
        scene.set_style(chip, Style { position: Position::Absolute, inset, padding, ..Style::default() });
        let text = counted("mods.imageCounter", None, at, count);
        let text = scene.add(chip, Content::Text(label(&text, theme::sans(11.5, 400), white(0.7))));
        scene.set_style(text, flow());
        self.chip = Some(chip);
    }

    // Asks for the full picture and, while it loads, the small preview, then reshapes the hero.
    pub fn picture(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        if self.full.image.is_none() && !self.full.failed {
            let got = pictures.want(cx, &self.url);
            if let Some(scene) = cx.scene() {
                place(scene, &mut self.full, got);
            }
        }
        let wants_small = self.previewing() && self.small.image.is_none() && !self.small.failed;
        if let (true, Some(preview)) = (wants_small, self.preview.clone()) {
            let got = pictures.want(cx, &preview);
            if let Some(scene) = cx.scene() {
                place(scene, &mut self.small, got);
            }
        }
        if let Some(scene) = cx.scene() {
            self.shade(scene);
        }
    }

    // Drops a preview no longer needed, shows Preview unavailable when both fail, and sets the height.
    fn shade(&mut self, scene: &mut Scene) {
        let previewing = self.previewing();
        if let (false, Some(image)) = (previewing, self.small.image) {
            scene.remove(image);
            self.small.image = None;
        }
        let unavailable = self.full.failed && !previewing;
        if unavailable && self.unavailable.is_none() {
            self.unavailable = Some(words(scene, self.inner, &t("mods.previewUnavailable"), 12.5, white(0.35)));
        }
        if self.full.loaded || self.small.loaded || unavailable {
            if let Some(node) = self.waiting.take() {
                scene.remove(node);
            }
        }
        let shown = if self.full.loaded { self.full.image } else { self.small.image.filter(|_| self.small.loaded) };
        let natural = shown.and_then(|image| image::natural_size(scene, image));
        let height = if unavailable { HERO_LEAST } else { hero_height(self.width, natural) };
        scene.set_style(self.button, Style { size: (Dim::Pct(100.0), Dim::Px(height)), ..flow() });
        for shot in [&self.full, &self.small] {
            pin(scene, shot, self.width);
        }
    }

    // Tracks the hero's width and picture loads, telling whether it was pressed to open full size.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<bool> {
        match event {
            Event::Sized { node, rect } if *node == self.button => {
                self.width = rect.w;
                self.shade(cx.scene()?);
                Some(false)
            }
            Event::Image { node, ok } if Some(*node) == self.full.image || Some(*node) == self.small.image => {
                let scene = cx.scene()?;
                let full = Some(*node) == self.full.image;
                let instant = self.small.loaded || !full;
                let shot = if full { &mut self.full } else { &mut self.small };
                match (*ok, instant) {
                    (true, true) => scene.set(*node, Property::Opacity, 1.0),
                    (true, false) => scene.animate(*node, &[(Property::Opacity, 1.0)], css(HOVER_MS)),
                    (false, _) => {
                        scene.remove(*node);
                        shot.image = None;
                    }
                }
                (shot.loaded, shot.failed) = (*ok, !*ok);
                self.shade(scene);
                Some(false)
            }
            _ => activated(cx, self.button, event).then_some(true),
        }
    }
}

// Adds a ready picture to its layer hidden, or marks the shot failed.
fn place(scene: &mut Scene, shot: &mut Shot, got: Picture) {
    match (got, shot.group) {
        (Picture::Ready(source), Some(group)) => {
            let image = scene.add(group, Content::Image(ImageLook { fit: Fit::Contain, ..ImageLook::of(source) }));
            scene.set_style(image, fill());
            scene.set(image, Property::Opacity, 0.0);
            shot.image = Some(image);
        }
        (Picture::Failed, _) => shot.failed = true,
        _ => {}
    }
}

// Pins a loaded picture's layer to the top at its own shape, else fills the hero.
fn pin(scene: &mut Scene, shot: &Shot, width: f32) {
    let Some(group) = shot.group else {
        return;
    };
    let natural = shot.image.filter(|_| shot.loaded).and_then(|image| image::natural_size(scene, image));
    let style = match natural.filter(|(w, h)| *w > 0 && *h > 0 && width > 0.0) {
        Some((w, h)) => {
            let inset = Edges { top: Dim::Px(0.0), right: Dim::Px(0.0), bottom: Dim::Auto, left: Dim::Px(0.0) };
            let size = (Dim::Pct(100.0), Dim::Px((width * h as f32 / w as f32).min(HERO_MOST)));
            Style { position: Position::Absolute, inset, size, ..Style::default() }
        }
        None => fill(),
    };
    scene.set_style(group, style);
}

// ------------ Thumbnail Strip ------------
// A sideways-scrolling row of 86 by 56 thumbnails; the picked one has an accent edge, the rest are dimmed until the
// pointer comes over them.

struct Thumb {
    node: NodeId,
    inner: NodeId,
    url: String,
    done: bool,
    hovered: bool,
}

pub struct Strip {
    pub node: NodeId,
    pub urls: Vec<String>,
    thumbs: Vec<Thumb>,
    picked: Option<usize>,
}

impl Strip {
    // Plants the sideways-scrolling strip of thumbnails for the given pictures.
    pub fn plant(scene: &mut Scene, gallery: NodeId, urls: Vec<String>) -> Strip {
        let node = scene.add(gallery, Content::Scroll(STRIP));
        let margin = Edges { top: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(node, Style { size: (Dim::Pct(100.0), Dim::Px(THUMB.1 + 4.0)), margin, ..flow() });
        let row = scene.add(node, Content::Group);
        let padding = Edges { bottom: 4.0, ..Edges::all(0.0) };
        scene.set_style(row, Style { gap: (8.0, 0.0), padding, shrink: 0.0, ..flow() });
        let thumb = |url: &String| {
            let node = scene.add(row, plain_box());
            let size = (Dim::Px(THUMB.0), Dim::Px(THUMB.1));
            scene.set_style(node, Style { size, padding: Edges::all(1.0), shrink: 0.0, ..flow() });
            scene.set_input(node, pressable(Focus::Stop, false));
            let inner = scene.add(node, Content::Group);
            scene.set_style(inner, Style { grow: 1.0, ..flow() });
            scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_TILE - 1.0)));
            Thumb { node, inner, url: url.clone(), done: false, hovered: false }
        };
        let thumbs = urls.iter().map(thumb).collect();
        Strip { node, urls, thumbs, picked: None }
    }

    // Marks the picked thumbnail with an accent edge and dims the rest.
    pub fn select(&mut self, scene: &mut Scene, at: usize) {
        if self.picked == Some(at) {
            return;
        }
        self.picked = Some(at);
        let count = self.thumbs.len();
        for (index, thumb) in self.thumbs.iter().enumerate() {
            let picked = index == at;
            let edge = if picked { Color { a: 0.7, ..ACCENT_B } } else { white(0.08) };
            scene.set_content(thumb.node, Content::Box(plate(white(0.0), Some((edge, false)), RADIUS_TILE)));
            let name = counted("mods.browse.showImage", None, index, count);
            scene.set_access(thumb.node, Access { checked: Some(picked), ..Access::new(Role::Button, &name) });
            let opacity = if picked || thumb.hovered { 1.0 } else { 0.6 };
            scene.animate(thumb.node, &[(Property::Opacity, opacity)], css(HOVER_MS));
        }
    }

    // Asks for each thumbnail's picture and shows those that are ready.
    pub fn pictures(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        for thumb in self.thumbs.iter_mut().filter(|thumb| !thumb.done) {
            let got = pictures.want(cx, &thumb.url);
            let Some(scene) = cx.scene() else {
                return;
            };
            match got {
                Picture::Waiting => {}
                Picture::Failed => thumb.done = true,
                Picture::Ready(source) => {
                    let look = ImageLook { thumb: true, ..ImageLook::of(source) };
                    let image = scene.add(thumb.inner, Content::Image(look));
                    scene.set_style(image, fill());
                    thumb.done = true;
                }
            }
        }
    }

    // Lights a thumbnail under the pointer and returns the one that was pressed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<usize> {
        if let Event::Hover { node, on } = event {
            let picked = self.picked;
            let (index, thumb) = self.thumbs.iter_mut().enumerate().find(|(_, thumb)| thumb.node == *node)?;
            thumb.hovered = *on;
            let opacity = if *on || picked == Some(index) { 1.0 } else { 0.6 };
            cx.scene()?.animate(thumb.node, &[(Property::Opacity, opacity)], css(HOVER_MS));
            return None;
        }
        let nodes: Vec<NodeId> = self.thumbs.iter().map(|thumb| thumb.node).collect();
        nodes.into_iter().position(|node| activated(cx, node, event))
    }
}

// ------------ Sizes ------------
// The picture keeps its own size up to 88 % of the window's width and 85 % of its height.
// While it loads or fails, a 70 % by 60 % box stands in, the size neighbours are warmed at.

// Returns the picture's size scaled down to fit the window, never enlarged.
pub fn fitted(natural: (u32, u32), client: (f32, f32)) -> (f32, f32) {
    let (w, h) = (natural.0 as f32, natural.1 as f32);
    if w <= 0.0 || h <= 0.0 {
        return (0.0, 0.0);
    }
    let scale = (client.0 * WIDEST / w).min(client.1 * TALLEST / h).min(1.0);
    (w * scale, h * scale)
}

// Returns the stand-in box size for the window.
fn standing(client: (f32, f32)) -> (f32, f32) {
    (client.0 * WAITING.0, client.1 * WAITING.1)
}

// Decodes a picture ahead at the viewer's stand-in size, so stepping to it is quick.
pub fn warm_picture(cx: &mut Cx, url: &str) {
    let client = window::client(cx.ui, cx.window);
    let area = standing((client.w, client.h));
    warm_remote(cx, url, move |source| vec![(ImageLook { fit: Fit::Contain, ..ImageLook::of(source) }, area)]);
}

// Returns the picture an arrow key steps to, or nothing at either end.
pub fn stepped(vk: u16, index: usize, count: usize) -> Option<usize> {
    match vk {
        vk if vk == VK_LEFT && index > 0 => Some(index - 1),
        vk if vk == VK_RIGHT && index + 1 < count => Some(index + 1),
        _ => None,
    }
}

// Returns a translated line with the picture's number and the total, and the title when given.
fn counted(key: &str, title: Option<&str>, index: usize, count: usize) -> String {
    let mut vars = vec![("index", Arg::Number((index + 1) as f64)), ("total", Arg::Number(count as f64))];
    if let Some(title) = title {
        vars.push(("title", Arg::Text(title.to_string())));
    }
    tv(key, &vars)
}

// Returns an absolutely placed style at the given insets.
fn absolute(inset: Edges<Dim>) -> Style {
    Style { position: Position::Absolute, inset, ..Style::default() }
}

// Returns a fixed-size style that centres its content.
fn sized(size: (f32, f32)) -> Style {
    Style {
        size: (Dim::Px(size.0), Dim::Px(size.1)),
        shrink: 0.0,
        align: Align::Center,
        justify: Align::Center,
        ..flow()
    }
}

// ------------ Tests ------------
// The hero's height, the viewer's fit inside the window and its stand-in, the arrows' steps at both ends and the
// round buttons.

#[cfg(test)]
mod tests;
