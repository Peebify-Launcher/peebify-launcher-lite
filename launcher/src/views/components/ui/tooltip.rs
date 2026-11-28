// ------------ Tooltip ------------
// The launcher's own hover text. Hint gives anything a tooltip, IconButton is a button with one, and the portal draws
// it in a layer above everything else, kept inside the window. It shows on hover and on keyboard focus, one at a time.

use peebify_ui::event::{Access, Event, Focus, Hit, Input, LayerId, Role};
use peebify_ui::layer::{self, Dismiss, Place};
use peebify_ui::layout::on_pixels;
use peebify_ui::look::{Align, BoxLook, Content, Corners, Dim, Edges, Fill, Position, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::stage::Stage;
use peebify_ui::window::{self, WindowId};
use peebify_ui::{input, Color, Rect};

use super::{activated, flow, glyph, ink_to, label, lit, name_of, pad, plain_box, plain_text, plant_icon, plate};
use super::{pressable, Icon, Ink};
use crate::views::app::Cx;
use crate::views::lib::motion::{self, TOOLTIP_BUD};
use crate::views::lib::scale_transition::rescaling;
use crate::views::theme::{self, hairline, white, RADIUS_KEY, RADIUS_SMALL, SHADOW_LG, TOOLTIP, Z_TOOLTIP};

const GAP: f32 = 12.0;
const EDGE: f32 = 8.0;
pub const WRAPPED: f32 = 360.0;
pub const NARROW: f32 = 280.0;
const BUD: f32 = 0.6;

// ------------ Placement ------------
// The bubble goes beside or under the anchor and stays on that side, kept 8 px inside the window, or at the pointer.
// It is placed on the physical pixel grid from its own measured size, and buds from the side facing the anchor.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Placement {
    Right,
    Left,
    #[default]
    Bottom,
    Cursor,
}

// Returns the layer placement for a tooltip placement, with the usual gap from the anchor.
fn place_of(placement: Placement) -> Place {
    match placement {
        Placement::Right => Place::Right(GAP),
        Placement::Left => Place::Left(GAP),
        Placement::Bottom => Place::Below(GAP),
        Placement::Cursor => Place::Cursor,
    }
}

// Places the bubble beside or under the anchor, kept inside the window without flipping sides.
fn fixed(anchor: Rect, size: (f32, f32), window: (f32, f32), placement: Placement) -> Rect {
    let (w, h) = size;
    let middle = (anchor.x + anchor.w / 2.0, anchor.y + anchor.h / 2.0);
    let (x, y) = match placement {
        Placement::Right => (anchor.x + anchor.w + GAP, middle.1 - h / 2.0),
        Placement::Left => (anchor.x - GAP - w, middle.1 - h / 2.0),
        Placement::Bottom | Placement::Cursor => (middle.0 - w / 2.0, anchor.y + anchor.h + GAP),
    };
    let kept = |at: f32, length: f32, limit: f32| at.max(EDGE).min(limit - EDGE - length);
    Rect { x: kept(x, w, window.0), y: kept(y, h, window.1), w, h }
}

// Returns the corner or edge the bubble grows from for where it was placed.
fn origin_of(place: Place) -> (f32, f32) {
    match place {
        Place::Right(_) => (0.0, 0.5),
        Place::Left(_) => (1.0, 0.5),
        Place::Below(_) => (0.5, 0.0),
        Place::Above(_) => (0.5, 1.0),
        Place::Cursor => (0.0, 0.0),
    }
}

// Returns a small box around the pointer for the cursor placement to sit beside.
fn around(point: (f32, f32)) -> Rect {
    Rect { x: point.0 - GAP, y: point.1 - GAP, w: 2.0 * GAP, h: 2.0 * GAP }
}

// Tells whether a point lies inside the box, edges included.
fn contains(rect: Rect, (x, y): (f32, f32)) -> bool {
    x >= rect.x && x <= rect.x + rect.w && y >= rect.y && y <= rect.y + rect.h
}

// Returns the bubble's nearly opaque look with its hairline, corners and shadow.
pub(crate) fn bubble_look() -> BoxLook {
    let border = Some(hairline(white(0.1)));
    BoxLook { fill: Fill::Solid(TOOLTIP), border, radius: Corners::all(RADIUS_KEY), shadows: SHADOW_LG.to_vec() }
}

// Returns the bubble's absolute style at the given position with its padding.
pub(crate) fn bubble_style(x: f32, y: f32) -> Style {
    let inset = Edges { top: Dim::Px(y), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Px(x) };
    Style { position: Position::Absolute, inset, padding: pad(11.0, 7.0), ..Style::default() }
}

// ------------ Tooltip Portal ------------
// The bubble opens hidden in its own layer that never takes the pointer, then is measured, placed and budded in.
// Only one is open at a time across all windows, and none opens while the Interface size changes.

#[derive(Clone, Debug, PartialEq)]
pub struct PortalProps {
    pub tip: String,
    pub placement: Placement,
    pub wrap: Option<f32>,
    pub anchor: Rect,
}

#[derive(Default)]
struct Claim {
    open: Option<(WindowId, LayerId)>,
}

pub struct TooltipPortal {
    window: WindowId,
    layer: LayerId,
    group: NodeId,
    bubble: NodeId,
    text: NodeId,
    props: PortalProps,
    size: Option<(f32, f32)>,
    budded: bool,
}

impl TooltipPortal {
    // Opens a hidden tooltip layer, closing any other open tooltip first, or nothing while rescaling.
    pub fn open(cx: &mut Cx, props: PortalProps) -> Option<TooltipPortal> {
        if let Some((window, layer)) = cx.ui.slot::<Claim>().open.take() {
            if let Some(scene) = Stage::of(cx.ui).scene(window) {
                layer::close_layer(scene, layer);
            }
        }
        if rescaling(cx) {
            return None;
        }
        let (window, client) = (cx.window, window::client(cx.ui, cx.window));
        let scene = cx.scene()?;
        let (layer, group) = layer::open_layer(scene, Z_TOOLTIP, Dismiss { viewport: true, ..Dismiss::default() });
        scene.set_rect(group, client);
        scene.set_input(group, Input { hit: Hit::None, ..Input::default() });
        let bubble = scene.add(group, Content::Box(bubble_look()));
        let text = scene.add(bubble, plain_text());
        scene.set_style(bubble, bubble_style(0.0, 0.0));
        scene.set_style(text, flow());
        scene.set(bubble, Property::Opacity, 0.0);
        scene.watch_size(bubble, true);
        let portal = TooltipPortal { window, layer, group, bubble, text, props, size: None, budded: false };
        portal.write(scene);
        cx.ui.slot::<Claim>().open = Some((window, layer));
        Some(portal)
    }

    // Applies new props, rewriting the text only when the words or wrap changed, and places it again.
    pub fn set(&mut self, cx: &mut Cx, props: PortalProps) {
        if props == self.props {
            return;
        }
        let worded = props.tip != self.props.tip || props.wrap != self.props.wrap;
        self.props = props;
        if let (true, Some(scene)) = (worded, cx.scene()) {
            self.write(scene);
        }
        self.place(cx);
    }

    // Takes the bubble's measured size and places it, telling whether the event was its own.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Event::Sized { node, rect } = event else {
            return false;
        };
        if *node != self.bubble {
            return false;
        }
        if self.size != Some((rect.w, rect.h)) {
            self.size = Some((rect.w, rect.h));
            self.place(cx);
        }
        true
    }

    // Tells whether this tooltip is still the one open, rather than closed by another.
    pub fn alive(&self, cx: &mut Cx) -> bool {
        cx.ui.slot::<Claim>().open == Some((self.window, self.layer))
    }

    // Closes the tooltip's layer and releases its claim as the open tooltip.
    pub fn remove(self, cx: &mut Cx) {
        let claim = &mut cx.ui.slot::<Claim>().open;
        if *claim == Some((self.window, self.layer)) {
            *claim = None;
        }
        if let Some(scene) = Stage::of(cx.ui).scene(self.window) {
            layer::close_layer(scene, self.layer);
        }
    }

    // Writes the tip text and its screen reader reading into the bubble.
    fn write(&self, scene: &mut Scene) {
        let mut look = label(&self.props.tip, theme::sans(12.0, 500), white(1.0));
        look.wrap = self.props.wrap;
        scene.set_content(self.text, Content::Text(look));
        scene.set_access(self.bubble, Access::new(Role::Tooltip, &self.props.tip));
    }

    // Places the measured bubble on the pixel grid and buds it in the first time.
    fn place(&mut self, cx: &mut Cx) {
        let Some(size) = self.size else {
            return;
        };
        let client = window::client(cx.ui, cx.window);
        let given = self.props.anchor;
        let anchor = match self.props.placement {
            Placement::Cursor => {
                let middle = (given.x + given.w / 2.0, given.y + given.h / 2.0);
                around(input::pointer(cx.ui, cx.window).unwrap_or(middle))
            }
            _ => given,
        };
        let window = (client.w, client.h);
        let (rect, placed) = match self.props.placement {
            Placement::Cursor => layer::anchor(anchor, size, window, Place::Cursor, EDGE),
            placement => (fixed(anchor, size, window, placement), place_of(placement)),
        };
        let scale = window::scale(cx.ui, cx.window);
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_rect(self.group, client);
        scene.set_style(self.bubble, bubble_style(on_pixels(rect.x, scale), on_pixels(rect.y, scale)));
        if self.budded {
            return;
        }
        self.budded = true;
        scene.set_origin(self.bubble, origin_of(placed));
        scene.set(self.bubble, Property::Scale, BUD);
        let bud = motion::css_curve(TOOLTIP_BUD.curve, TOOLTIP_BUD.ms);
        scene.animate(self.bubble, &[(Property::Opacity, 1.0), (Property::Scale, 1.0)], bud);
    }
}

// ------------ Showing A Tip ------------
// Shared by Hint and IconButton: the tip shows on hover or keyboard focus and hides on leave, press or blur.
// After a scroll or resize it follows the anchor, unless shown by hover and the pointer has left it.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HintProps {
    pub tip: Option<String>,
    pub placement: Placement,
    pub wrap: Option<f32>,
}

struct Shown {
    portal: TooltipPortal,
    by_focus: bool,
}

struct Tip {
    anchor: NodeId,
    focus: NodeId,
    props: HintProps,
    shown: Option<Shown>,
    focused: bool,
}

impl Tip {
    // Returns a hidden tip for the anchor, focused through the anchor itself.
    fn new(anchor: NodeId, props: HintProps) -> Tip {
        Tip { anchor, focus: anchor, props, shown: None, focused: false }
    }

    // Forgets the shown tooltip once another one has closed it.
    fn prune(&mut self, cx: &mut Cx) {
        if self.shown.as_ref().is_some_and(|shown| !shown.portal.alive(cx)) {
            self.shown = None;
        }
    }

    // Shows or hides the tip on hover, press, focus and dismiss, telling whether the event was its own.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.prune(cx);
        match event {
            Event::Hover { node, on } if *node == self.anchor => {
                if *on {
                    self.show(cx, false);
                } else {
                    self.hide(cx);
                }
                true
            }
            Event::Press { node, on: true } if *node == self.anchor => {
                self.hide(cx);
                true
            }
            Event::Focus { node, keyboard } => {
                let ours = *node == Some(self.focus);
                if ours && *keyboard {
                    self.show(cx, true);
                } else if self.focused && !ours {
                    self.hide(cx);
                }
                self.focused = ours;
                false
            }
            Event::Dismiss(layer) if self.shown.as_ref().is_some_and(|shown| shown.portal.layer == *layer) => {
                if rescaling(cx) {
                    self.hide(cx);
                } else {
                    self.follow(cx);
                }
                true
            }
            _ => self.shown.as_mut().is_some_and(|shown| shown.portal.event(cx, event)),
        }
    }

    // Applies new props, refreshing the tip at once when it is showing.
    fn set(&mut self, cx: &mut Cx, props: HintProps) {
        if props == self.props {
            return;
        }
        self.props = props;
        if let Some(by_focus) = self.shown.as_ref().map(|shown| shown.by_focus) {
            self.show(cx, by_focus);
        }
    }

    // Shows the tip at the anchor, or hides it when there is no text to show.
    fn show(&mut self, cx: &mut Cx, by_focus: bool) {
        let Some(tip) = self.props.tip.clone().filter(|tip| !tip.is_empty()) else {
            return self.hide(cx);
        };
        let Some(anchor) = cx.scene().and_then(|scene| scene.exact_bounds(self.anchor)) else {
            return;
        };
        let props = PortalProps { tip, placement: self.props.placement, wrap: self.props.wrap, anchor };
        self.prune(cx);
        match self.shown.as_mut() {
            Some(shown) => {
                shown.by_focus = by_focus;
                shown.portal.set(cx, props);
            }
            None => self.shown = TooltipPortal::open(cx, props).map(|portal| Shown { portal, by_focus }),
        }
    }

    // Closes the tip when it is showing.
    fn hide(&mut self, cx: &mut Cx) {
        if let Some(shown) = self.shown.take() {
            shown.portal.remove(cx);
        }
    }

    // Moves the tip to where the anchor now is, hiding it when shown by hover and the pointer has left.
    fn follow(&mut self, cx: &mut Cx) {
        let Some(anchor) = cx.scene().and_then(|scene| scene.exact_bounds(self.anchor)) else {
            return self.hide(cx);
        };
        let over = input::pointer(cx.ui, cx.window).is_some_and(|point| contains(anchor, point));
        let Some(shown) = self.shown.as_mut() else {
            return;
        };
        if !shown.by_focus && !over {
            return self.hide(cx);
        }
        let props = PortalProps { anchor, ..shown.portal.props.clone() };
        shown.portal.set(cx, props);
    }
}

// ------------ Hint ------------
// Wraps anything in an inline box that takes the pointer and shows a tooltip, below it unless asked otherwise.
// A Hint whose content holds the focus names that node, so keyboard focus there shows the tip too.

pub struct Hint {
    pub node: NodeId,
    tip: Tip,
}

impl Hint {
    // Plants the inline box that shows the tip while the pointer is over it.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: HintProps) -> Hint {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { align: Align::Center, ..flow() });
                scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
                node
            }
            None => parent,
        };
        Hint { node, tip: Tip::new(node, props) }
    }

    // Names the node whose keyboard focus also shows the tip.
    pub fn focus_with(&mut self, node: NodeId) {
        self.tip.focus = node;
    }

    // Applies new tip props.
    pub fn set(&mut self, cx: &mut Cx, props: HintProps) {
        self.tip.set(cx, props);
    }

    // Handles an event for the tip and tells whether it was its own.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.tip.event(cx, event)
    }

    // Shows the tip again when the pointer is still over the hint, after a click that changed the page.
    pub fn rehover(&mut self, cx: &mut Cx) {
        let over = cx.scene().and_then(|scene| scene.exact_bounds(self.tip.anchor));
        if over.zip(input::pointer(cx.ui, cx.window)).is_some_and(|(rect, at)| contains(rect, at)) {
            self.tip.show(cx, false);
        }
    }

    // Hides the tip and removes the icon button from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.tip.hide(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Icon Button ------------
// A button showing an icon, its tooltip the label unless another tip is given, and its screen reader name the label
// unless an aria label is. The caller picks its look: size, corners, fill and ink at rest and on hover, press scale.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IconLook {
    pub side: f32,
    pub radius: f32,
    pub fill: Color,
    pub hover_fill: Color,
    pub ink: Ink,
    pub press_scale: Option<f32>,
}

impl Default for IconLook {
    // Returns the usual icon button look: a 28 px square, clear at rest with a faint hover fill.
    fn default() -> IconLook {
        IconLook {
            side: 28.0,
            radius: RADIUS_SMALL,
            fill: white(0.0),
            hover_fill: white(0.1),
            ink: Ink { rest: white(0.55), hover: white(1.0) },
            press_scale: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IconButtonProps {
    pub label: String,
    pub tip: Option<String>,
    pub placement: Placement,
    pub wrap: Option<f32>,
    pub aria: Option<String>,
    pub icon: Option<Icon>,
    pub look: IconLook,
    pub disabled: bool,
}

// Returns the button's tip props, using the label when no other tip is given.
fn tip_of(props: &IconButtonProps) -> HintProps {
    let tip = Some(props.tip.clone().unwrap_or_else(|| props.label.clone()));
    HintProps { tip, placement: props.placement, wrap: props.wrap }
}

pub struct IconButton {
    pub node: NodeId,
    icon: Option<NodeId>,
    tip: Tip,
    props: IconButtonProps,
    hovered: bool,
}

impl IconButton {
    // Plants the icon button with its look, icon and tooltip.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: IconButtonProps) -> IconButton {
        let tip = tip_of(&props);
        let empty = |node, props| {
            let tip = Tip::new(node, tip.clone());
            IconButton { node, icon: None, tip, props, hovered: false }
        };
        let Some(scene) = cx.scene() else {
            return empty(parent, props);
        };
        let node = scene.add(parent, plain_box());
        let mut button = empty(node, IconButtonProps::default());
        button.dress(scene, props);
        button
    }

    // Applies new props to the button and its tip, doing nothing when they are unchanged.
    pub fn set(&mut self, cx: &mut Cx, props: IconButtonProps) {
        if props == self.props {
            return;
        }
        self.tip.set(cx, tip_of(&props));
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Handles an event, shading the icon on hover, and tells when the enabled button was pressed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        let took = self.tip.event(cx, event);
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
        }
        if took {
            return None;
        }
        (!self.props.disabled && activated(cx, self.node, event)).then_some(())
    }

    // Hides the tip and removes the icon button from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.tip.hide(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the button's fill, size, input, name and opacity, replacing the icon when it changed.
    fn dress(&mut self, scene: &mut Scene, props: IconButtonProps) {
        let look = props.look;
        let rest = plate(look.fill, None, look.radius);
        let hover = plate(look.hover_fill, None, look.radius);
        let style = Style {
            size: (Dim::Px(look.side), Dim::Px(look.side)),
            align: Align::Center,
            justify: Align::Center,
            shrink: 0.0,
            ..flow()
        };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_style(self.node, style);
        scene.set_input(self.node, pressable(Focus::Stop, props.disabled));
        scene.set_states(self.node, lit(&rest, hover, look.press_scale));
        scene.set_access(self.node, Access::new(Role::Button, &name_of(&props.aria, &props.label)));
        scene.set(self.node, Property::Opacity, if props.disabled { 0.4 } else { 1.0 });
        if props.icon != self.props.icon {
            if let Some(old) = self.icon.take() {
                scene.remove(old);
            }
            self.icon = props.icon.map(|icon| {
                let node = plant_icon(scene, self.node, icon, look.ink.drawn(self.hovered));
                scene.reorder(node, 0);
                node
            });
        }
        self.props = props;
        self.shade(scene);
    }

    // Colours the icon for whether the pointer is over the button.
    fn shade(&self, scene: &mut Scene) {
        let (Some(node), Some(icon)) = (self.icon, self.props.icon) else {
            return;
        };
        let ink = self.props.look.ink;
        scene.set_content(node, Content::Path(glyph(icon.shape, ink.drawn(self.hovered))));
        ink_to(scene, node, ink, self.hovered);
    }
}

// ------------ Tests ------------
// Placement sides and bud corners, the window margin, the pointer's box and hit test, the bubble's look,
// and an icon button's tip falling back to its label.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_placement_keeps_the_gap_and_buds_from_the_side_facing_the_anchor() {
        assert_eq!(place_of(Placement::Right), Place::Right(12.0));
        assert_eq!(place_of(Placement::Left), Place::Left(12.0));
        assert_eq!(place_of(Placement::Bottom), Place::Below(12.0));
        assert_eq!(place_of(Placement::Cursor), Place::Cursor);
        assert_eq!(origin_of(Place::Right(12.0)), (0.0, 0.5));
        assert_eq!(origin_of(Place::Left(12.0)), (1.0, 0.5));
        assert_eq!(origin_of(Place::Below(12.0)), (0.5, 0.0));
        assert_eq!(origin_of(Place::Above(12.0)), (0.5, 1.0));
        assert_eq!(origin_of(Place::Cursor), (0.0, 0.0));
        assert_eq!(Placement::default(), Placement::Bottom);
    }

    #[test]
    fn the_cursor_placement_sits_a_gap_from_the_pointer_and_flips_near_the_edge() {
        let pointer = around((300.0, 200.0));
        assert_eq!(pointer, Rect { x: 288.0, y: 188.0, w: 24.0, h: 24.0 });
        let (rect, placed) = layer::anchor(pointer, (80.0, 30.0), (1000.0, 700.0), Place::Cursor, EDGE);
        assert_eq!((rect.x, rect.y, placed), (312.0, 212.0, Place::Cursor));
        let near = around((980.0, 690.0));
        let (rect, _) = layer::anchor(near, (80.0, 30.0), (1000.0, 700.0), Place::Cursor, EDGE);
        assert_eq!((rect.x, rect.y), (888.0, 648.0));
    }

    #[test]
    fn the_side_placements_never_flip_and_are_kept_inside_the_window() {
        let window = (1000.0, 700.0);
        let (edge, tip) = (Rect { x: 960.0, y: 300.0, w: 30.0, h: 30.0 }, (120.0, 30.0));
        assert_eq!(fixed(edge, tip, window, Placement::Right), Rect { x: 872.0, y: 300.0, w: 120.0, h: 30.0 });
        let side = Rect { x: 4.0, ..edge };
        assert_eq!(fixed(side, tip, window, Placement::Left).x, 8.0);
        let low = Rect { x: 400.0, y: 680.0, w: 40.0, h: 16.0 };
        assert_eq!(fixed(low, (80.0, 30.0), window, Placement::Bottom), Rect { x: 380.0, y: 662.0, w: 80.0, h: 30.0 });
        let free = Rect { x: 100.0, y: 100.0, w: 40.0, h: 20.0 };
        assert_eq!(fixed(free, (60.0, 30.0), window, Placement::Right), Rect { x: 152.0, y: 95.0, w: 60.0, h: 30.0 });
        assert_eq!(fixed(free, (60.0, 30.0), window, Placement::Left), Rect { x: 28.0, y: 95.0, w: 60.0, h: 30.0 });
        assert_eq!(fixed(free, (60.0, 30.0), window, Placement::Bottom), Rect { x: 90.0, y: 132.0, w: 60.0, h: 30.0 });
    }

    #[test]
    fn the_pointer_counts_as_over_the_anchor_on_its_edges() {
        let anchor = Rect { x: 10.0, y: 20.0, w: 30.0, h: 40.0 };
        assert!(contains(anchor, (10.0, 20.0)) && contains(anchor, (40.0, 60.0)) && contains(anchor, (25.0, 30.0)));
        assert!(!contains(anchor, (9.9, 30.0)) && !contains(anchor, (25.0, 60.1)));
    }

    #[test]
    fn the_bubble_is_the_nearly_opaque_tooltip_with_its_hairline_and_padding() {
        let look = bubble_look();
        assert_eq!((look.fill, look.radius), (Fill::Solid(TOOLTIP), Corners::all(7.0)));
        assert_eq!(look.border.map(|line| (line.width, line.color)), Some((1.0, white(0.1))));
        assert_eq!(look.shadows, SHADOW_LG.to_vec());
        let style = bubble_style(40.0, 50.0);
        assert_eq!((style.inset.left, style.inset.top), (Dim::Px(40.0), Dim::Px(50.0)));
        assert_eq!((style.position, style.inset.right), (Position::Absolute, Dim::Auto));
        assert_eq!((style.padding.left, style.padding.top), (11.0, 7.0));
    }

    #[test]
    fn an_icon_buttons_tip_is_its_label_unless_another_is_given() {
        let props = IconButtonProps { label: "Close".into(), ..IconButtonProps::default() };
        let below = HintProps { tip: Some("Close".into()), placement: Placement::Bottom, wrap: None };
        assert_eq!(tip_of(&props), below);
        let props = IconButtonProps { tip: Some("Close the overlay".into()), placement: Placement::Left, ..props };
        assert_eq!(tip_of(&props).tip.as_deref(), Some("Close the overlay"));
        assert_eq!(tip_of(&props).placement, Placement::Left);
        let look = IconLook::default();
        assert_eq!((look.side, look.radius, look.hover_fill), (28.0, 6.0, white(0.1)));
    }
}
