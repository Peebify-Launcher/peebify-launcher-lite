// ------------ The Viewer ------------
// One layer at the modal level: the dim, the picture centred on it, the counter chip at the bottom and the close and
// arrow buttons above both. It fades in and out over 150 ms and reports `Gone` once its exit has played.

use std::time::Duration;

use peebify_ui::event::{Access, Event, Hit, Input, LayerId, Role, TrapId};
use peebify_ui::image::{self, Fit, ImageLook};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{Align, Content, Corners, Dim, Edges, Position, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::{focus, window};

use crate::views::app::Cx;
use crate::views::components::ui::panels::pulse;
use crate::views::components::ui::{flow, label, pad, plain_box, plate};
use crate::views::lib::i18n::t;
use crate::views::lib::icons::{CHEVRON_LEFT, CHEVRON_RIGHT, X};
use crate::views::lib::motion::{css, HOVER_MS};
use crate::views::theme::{self, black, white, RADIUS_UI, Z_MODAL};
use super::{
    absolute, counted, fitted, glyph_style, round, sized, standing, stepped, words, GlyphButton, GlyphLook, Picture,
    COUNTER_LIFT, EDGE, FADE,
};

#[derive(Clone, Debug)]
pub struct LightboxProps {
    pub title: String,
    pub url: String,
    pub index: usize,
    pub count: usize,
    pub picture: Picture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightboxOut {
    Close,
    Step(usize),
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Waiting,
    Loading,
    Shown,
    Failed,
}

pub struct Lightbox {
    layer: LayerId,
    group: NodeId,
    dim: NodeId,
    frame: NodeId,
    image: Option<NodeId>,
    stand_in: Option<NodeId>,
    counter: NodeId,
    chip: Option<NodeId>,
    close: GlyphButton,
    previous: Option<GlyphButton>,
    next: Option<GlyphButton>,
    trap: Option<TrapId>,
    leaving: Option<u32>,
    shown: Shown,
    props: LightboxProps,
    client: (f32, f32),
}

impl Lightbox {
    // Opens the lightbox layer, fading it in and keeping the focus inside.
    pub fn open(cx: &mut Cx, props: LightboxProps) -> Option<Lightbox> {
        let client = window::client(cx.ui, cx.window);
        let client = (client.w, client.h);
        let scene = cx.scene()?;
        let (layer, group) = layer::open_layer(scene, Z_MODAL, Dismiss { escape: true, ..Dismiss::default() });
        let whole = Edges::all(Dim::Px(0.0));
        let middle = Style { align: Align::Center, justify: Align::Center, ..absolute(whole) };
        scene.set_style(group, middle);
        scene.watch_size(group, true);
        let dim = scene.add(group, Content::Box(plate(black(0.88), None, 0.0)));
        scene.set_style(dim, absolute(whole));
        scene.set_input(dim, Input { hit: Hit::Box, ..Input::default() });
        let frame = scene.add(group, plain_box());
        scene.set_input(frame, Input { hit: Hit::None, ..Input::default() });
        let row = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(COUNTER_LIFT), left: Dim::Px(0.0) };
        let counter = scene.add(group, Content::Group);
        scene.set_style(counter, Style { justify: Align::Center, ..absolute(row) });
        scene.set_input(counter, Input { hit: Hit::None, ..Input::default() });
        let look = round(X, 18.0, 10.0);
        let close = GlyphButton::plant(scene, group, look, &t("mods.lightbox.close"));
        let corner = Edges { top: Dim::Px(EDGE), right: Dim::Px(EDGE), bottom: Dim::Auto, left: Dim::Auto };
        scene.set_style(close.node, Style { position: Position::Absolute, inset: corner, ..glyph_style(look) });
        scene.set(group, Property::Opacity, 0.0);
        scene.animate(group, &[(Property::Opacity, 1.0)], FADE);
        let mut lightbox = Lightbox {
            layer,
            group,
            dim,
            frame,
            image: None,
            stand_in: None,
            counter,
            chip: None,
            close,
            previous: None,
            next: None,
            trap: None,
            leaving: None,
            shown: Shown::Waiting,
            props: props.clone(),
            client,
        };
        lightbox.dress(scene, &props, true);
        lightbox.trap = Some(focus::trap(scene, group));
        Some(lightbox)
    }

    // Redraws the viewer when the picture, counter or title changed, ignoring it while closing.
    pub fn set(&mut self, cx: &mut Cx, props: LightboxProps) {
        if self.leaving.is_some() {
            return;
        }
        let moved = props.url != self.props.url;
        let ready = matches!(props.picture, Picture::Ready(_) | Picture::Failed) && self.shown == Shown::Waiting;
        let counted = props.index != self.props.index || props.count != self.props.count;
        if !moved && !ready && !counted && props.title == self.props.title {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, &props, moved);
        }
        self.props = props;
    }

    // Turns clicks, keys, arrows and the close button into the viewer's output, and Gone after its exit.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<LightboxOut> {
        match event {
            Event::Timer(id) if self.leaving == Some(*id) => {
                if let Some(scene) = cx.scene() {
                    layer::close_layer(scene, self.layer);
                }
                return Some(LightboxOut::Gone);
            }
            _ if self.leaving.is_some() => return None,
            Event::Dismiss(layer) if *layer == self.layer => return Some(LightboxOut::Close),
            Event::Click { node, .. } if *node == self.dim => return Some(LightboxOut::Close),
            Event::Key(key) if key.down => {
                return stepped(key.vk, self.props.index, self.props.count).map(LightboxOut::Step);
            }
            Event::Image { node, ok } if Some(*node) == self.image => {
                self.loaded(cx, *ok);
                return None;
            }
            Event::Sized { node, rect } if *node == self.group => {
                self.client = (rect.w, rect.h);
                self.refit(cx);
                return None;
            }
            _ => {}
        }
        if self.close.event(cx, event).is_some() {
            return Some(LightboxOut::Close);
        }
        let index = self.props.index;
        if self.previous.as_mut().and_then(|button| button.event(cx, event)).is_some() {
            return index.checked_sub(1).map(LightboxOut::Step);
        }
        if self.next.as_mut().and_then(|button| button.event(cx, event)).is_some() {
            return Some(LightboxOut::Step(index + 1));
        }
        None
    }

    // Fades the viewer out and frees the focus, reporting Gone once the fade ends.
    pub fn close(&mut self, cx: &mut Cx) {
        if self.leaving.is_some() {
            return;
        }
        if let Some(scene) = cx.scene() {
            if let Some(trap) = self.trap.take() {
                focus::untrap(scene, trap);
            }
            scene.set_input(self.group, Input { hit: Hit::None, ..Input::default() });
            scene.animate(self.group, &[(Property::Opacity, 0.0)], FADE);
        }
        self.leaving = Some(cx.timer(Duration::from_millis(u64::from(FADE.ms))));
    }

    // Releases the focus trap and closes the layer at once, with no exit animation.
    pub fn remove(mut self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            if let Some(trap) = self.trap.take() {
                focus::untrap(scene, trap);
            }
            layer::close_layer(scene, self.layer);
        }
    }

    // ------------ Dressing ------------
    // The arrows show only where there is a picture to step to, the chip only for more than one picture. A new
    // picture starts over in the stand-in box; it is sized to fit once it has decoded, then fades in.

    // Updates the dialog name, the arrows and the counter chip, and starts a new picture when moved.
    fn dress(&mut self, scene: &mut Scene, props: &LightboxProps, moved: bool) {
        let name = counted("mods.lightbox.dialogLabel", None, props.index, props.count);
        scene.set_access(self.group, Access { modal: true, ..Access::new(Role::Dialog, &name) });
        self.arrows(scene, props);
        if let Some(chip) = self.chip.take() {
            scene.remove(chip);
        }
        if props.count > 1 {
            let chip = scene.add(self.counter, Content::Box(plate(black(0.6), None, 999.0)));
            scene.set_style(chip, Style { padding: pad(12.0, 6.0), ..flow() });
            let text = counted("mods.imageCounter", None, props.index, props.count);
            let text = scene.add(chip, Content::Text(label(&text, theme::sans(12.5, 400), white(0.7))));
            scene.set_style(text, flow());
            self.chip = Some(chip);
        }
        if moved || self.shown == Shown::Waiting {
            self.picture(scene, props);
        }
    }

    // Adds or removes the arrow buttons so they show only where there is a picture to step to.
    fn arrows(&mut self, scene: &mut Scene, props: &LightboxProps) {
        let wants = (props.index > 0, props.index + 1 < props.count);
        let middle = |left: bool, look: GlyphLook| {
            let side = look.icon.size + 2.0 * look.pad;
            let margin = Edges { top: Dim::Px(-side / 2.0), ..Edges::all(Dim::Px(0.0)) };
            let inset = Edges {
                top: Dim::Pct(50.0),
                right: if left { Dim::Auto } else { Dim::Px(EDGE) },
                bottom: Dim::Auto,
                left: if left { Dim::Px(EDGE) } else { Dim::Auto },
            };
            Style { position: Position::Absolute, inset, margin, ..glyph_style(look) }
        };
        match (wants.0, self.previous.is_some()) {
            (true, false) => {
                let look = round(CHEVRON_LEFT, 20.0, 12.0);
                let button = GlyphButton::plant(scene, self.group, look, &t("mods.lightbox.previous"));
                scene.set_style(button.node, middle(true, look));
                self.previous = Some(button);
            }
            (false, true) => {
                if let Some(button) = self.previous.take() {
                    scene.remove(button.node);
                }
            }
            _ => {}
        }
        match (wants.1, self.next.is_some()) {
            (true, false) => {
                let look = round(CHEVRON_RIGHT, 20.0, 12.0);
                let button = GlyphButton::plant(scene, self.group, look, &t("mods.lightbox.next"));
                scene.set_style(button.node, middle(false, look));
                self.next = Some(button);
            }
            (false, true) => {
                if let Some(button) = self.next.take() {
                    scene.remove(button.node);
                }
            }
            _ => {}
        }
    }

    // Starts a picture over in the stand-in box, or shows Preview unavailable when it failed.
    fn picture(&mut self, scene: &mut Scene, props: &LightboxProps) {
        for node in [self.image.take(), self.stand_in.take()].into_iter().flatten() {
            scene.remove(node);
        }
        let alt = counted("mods.lightbox.alt", Some(&props.title), props.index, props.count);
        scene.set_input(self.frame, Input { hit: Hit::None, ..Input::default() });
        scene.set_content(self.frame, plain_box());
        scene.set_style(self.frame, sized(standing(self.client)));
        scene.set_access(self.frame, Access::new(Role::Image, &alt));
        match &props.picture {
            Picture::Failed => self.failed(scene),
            picture => {
                let stand_in = scene.add(self.frame, Content::Box(plate(white(0.04), None, RADIUS_UI)));
                scene.set_style(stand_in, absolute(Edges::all(Dim::Px(0.0))));
                pulse(scene, stand_in);
                self.stand_in = Some(stand_in);
                self.shown = Shown::Waiting;
                if let Picture::Ready(source) = picture {
                    let look = ImageLook {
                        fit: Fit::Contain,
                        radius: Corners::all(RADIUS_UI),
                        ..ImageLook::of(source.clone())
                    };
                    let image = scene.add(self.frame, Content::Image(look));
                    scene.set_style(image, absolute(Edges::all(Dim::Px(0.0))));
                    scene.set(image, Property::Opacity, 0.0);
                    self.image = Some(image);
                    self.shown = Shown::Loading;
                }
            }
        }
    }

    // Shows Preview unavailable in the stand-in box.
    fn failed(&mut self, scene: &mut Scene) {
        self.shown = Shown::Failed;
        scene.set_input(self.frame, Input { hit: Hit::Box, ..Input::default() });
        scene.set_content(self.frame, Content::Box(plate(white(0.04), None, RADIUS_UI)));
        self.stand_in = Some(words(scene, self.frame, &t("mods.previewUnavailable"), 13.0, white(0.45)));
    }

    // Fades the picture in and fits it once decoded, or shows Preview unavailable when it failed.
    fn loaded(&mut self, cx: &mut Cx, ok: bool) {
        let Some(scene) = cx.scene() else {
            return;
        };
        if let Some(stand_in) = self.stand_in.take() {
            scene.remove(stand_in);
        }
        if !ok {
            if let Some(image) = self.image.take() {
                scene.remove(image);
            }
            return self.failed(scene);
        }
        self.shown = Shown::Shown;
        scene.set_input(self.frame, Input { hit: Hit::Box, ..Input::default() });
        if let Some(image) = self.image {
            scene.animate(image, &[(Property::Opacity, 1.0)], css(HOVER_MS));
        }
        self.refit(cx);
    }

    // Sizes the frame to the picture fitted in the window, or to the stand-in box.
    fn refit(&mut self, cx: &mut Cx) {
        let (frame, client, image) = (self.frame, self.client, self.image);
        let Some(scene) = cx.scene() else {
            return;
        };
        let natural = image.filter(|_| self.shown == Shown::Shown).and_then(|image| image::natural_size(scene, image));
        let size = natural.map_or_else(|| standing(client), |natural| fitted(natural, client));
        scene.set_style(frame, sized(size));
    }
}
