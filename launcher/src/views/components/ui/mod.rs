// ------------ Widgets ------------
// The widget set every screen is built from, and the pieces they all draw with: a label in the active language, a
// Lucide icon, a colour that changes on hover, a plain box, and what counts as pressing a button.

pub mod color_picker;
pub mod controls;
pub mod crossfade_media;
pub mod expand_up;
pub mod formatted_text;
pub mod glass_page;
pub mod modal;
pub mod panels;
pub mod popover_menu;
pub mod search_field;
pub mod select;
pub mod slider;
pub mod tooltip;

use std::borrow::Cow;

use peebify_ui::event::{Action, Cursor, Event, Focus, Hit, Input, Key, States};
use peebify_ui::focus;
use peebify_ui::look::{Border, BoxLook, Content, Corners, Dim, Edges, Fill, Position, Sides, Style};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::text::{Font, TextLook};
use peebify_ui::Color;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_RETURN, VK_SPACE};

use crate::views::app::Cx;
use crate::views::lib::i18n;
use crate::views::lib::motion::{self, HOVER_MS, SPIN};
use crate::views::theme;

// ------------ Icons And Ink ------------
// An icon is a Lucide path at a size, spinning while busy.
// A hover that changes only alpha fades the node's opacity, since only a hovered node lerps its own look.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Icon {
    pub shape: &'static [&'static str],
    pub size: f32,
    pub spin: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ink {
    pub rest: Color,
    pub hover: Color,
}

impl Ink {
    // Returns ink that stays the same colour on hover.
    pub const fn fixed(color: Color) -> Ink {
        Ink { rest: color, hover: color }
    }

    // Tells whether the hover changes only the alpha, so it can fade opacity instead of swapping colour.
    fn fades(self) -> bool {
        (self.rest.r, self.rest.g, self.rest.b) == (self.hover.r, self.hover.g, self.hover.b)
    }

    // Returns the colour to draw, the fuller one when hover only changes alpha.
    pub fn drawn(self, hovered: bool) -> Color {
        match (self.fades(), hovered) {
            (true, _) => Color { a: self.rest.a.max(self.hover.a), ..self.hover },
            (false, true) => self.hover,
            (false, false) => self.rest,
        }
    }

    // Returns the node opacity that gives the resting or hover alpha, or 1 when the hue changes.
    pub fn opacity(self, hovered: bool) -> f32 {
        let most = self.rest.a.max(self.hover.a);
        if !self.fades() || most <= 0.0 {
            return 1.0;
        }
        (if hovered { self.hover.a } else { self.rest.a }) / most
    }
}

// Returns a Lucide icon path look stroked in the given colour.
pub fn glyph(shape: &'static [&'static str], color: Color) -> PathLook {
    let stroke = Some((2.0, color));
    PathLook { shape: Shape::Icon(shape), view: (24.0, 24.0), stroke, fill: None, round: true, fixed_stroke: false }
}

// Adds an icon node at its size, spinning when the icon is busy.
pub fn plant_icon(scene: &mut Scene, parent: NodeId, icon: Icon, color: Color) -> NodeId {
    let node = scene.add(parent, Content::Path(glyph(icon.shape, color)));
    scene.set_style(node, Style { size: (Dim::Px(icon.size), Dim::Px(icon.size)), shrink: 0.0, ..flow() });
    if icon.spin {
        scene.repeat(node, SPIN.property, SPIN.from, SPIN.to, SPIN.timed, SPIN.alternate);
    }
    node
}

// Fades the node's opacity to the ink's hovered or resting level.
pub fn ink_to(scene: &mut Scene, node: NodeId, ink: Ink, hovered: bool) {
    scene.animate(node, &[(Property::Opacity, ink.opacity(hovered))], motion::css(HOVER_MS));
}

// ------------ Looks ------------
// Basic looks: labels, flow boxes, padding, solid plates, and the hover look a box lerps to over 150 ms.
// A node never changes kind, so one dressed later is planted as an empty box or text of its kind.

// Returns an empty box content for a node dressed later.
pub fn plain_box() -> Content {
    Content::Box(BoxLook::default())
}

// Returns an empty text content for a node dressed later.
pub fn plain_text() -> Content {
    Content::Text(label("", theme::sans(13.0, 400), theme::TEXT))
}

// Returns a single-line text look in the active language with the body's line height.
pub fn label(text: &str, font: Font, color: Color) -> TextLook {
    TextLook {
        text: text.to_string(),
        font,
        color,
        wrap: None,
        centered: false,
        line_height: theme::LEADING,
        tracking_em: 0.0,
        trim: Trim::None,
        runs: Vec::new(),
        tabular: false,
        upper: false,
        language: Cow::Owned(i18n::text_language()),
        break_anywhere: false,
    }
}

// Returns a style placed in the normal flow.
pub fn flow() -> Style {
    Style { position: Position::Relative, ..Style::default() }
}

// Returns padding from its horizontal and vertical amounts.
pub fn pad(x: f32, y: f32) -> Edges<f32> {
    Edges { top: y, right: x, bottom: y, left: x }
}

// Returns a solid rounded box with an optional hairline, dashed when asked.
pub fn plate(fill: Color, border: Option<(Color, bool)>, radius: f32) -> BoxLook {
    let border = border.map(|(color, dashed)| Border { width: 1.0, color, sides: Sides::all(), dashed });
    BoxLook { fill: Fill::Solid(fill), border, radius: Corners::all(radius), shadows: Vec::new() }
}

// Returns the hover states for a box, leaving the hover out when it matches the resting look.
pub fn lit(rest: &BoxLook, hover: BoxLook, press_scale: Option<f32>) -> States {
    let hover = (hover != *rest).then_some(Content::Box(hover));
    States { hover, press: None, press_scale, ms: HOVER_MS }
}

// ------------ Pressing ------------
// A button takes the pointer and a focus stop, with the pointing hand or, while off, the not-allowed one. It is
// pressed by a click, a screen reader's click, Enter going down or Space coming up while it has the focus.

// Returns the input of a button, with the not-allowed cursor while disabled.
pub fn pressable(focus: Focus, disabled: bool) -> Input {
    let cursor = if disabled { Cursor::NotAllowed } else { Cursor::Pointer };
    Input { hit: Hit::Box, focus, cursor, disabled, drag: false, inert: false }
}

// Tells whether the event presses the node: a click, a screen reader click, or a key while focused.
pub fn activated(cx: &mut Cx, node: NodeId, event: &Event) -> bool {
    match event {
        Event::Click { node: clicked, .. } => *clicked == node,
        Event::Access { node: asked, action: Action::Click } => *asked == node,
        Event::Key(key) if presses(key) => cx.scene().and_then(|scene| focus::focused(scene)) == Some(node),
        _ => false,
    }
}

// Tells whether the key presses a button: Enter going down or Space coming up, without Alt or Ctrl.
fn presses(key: &Key) -> bool {
    let plain = !key.mods.alt && !key.mods.ctrl;
    plain && ((key.vk == VK_RETURN && key.down) || (key.vk == VK_SPACE && !key.down))
}

// Returns the accessible name given, else the fallback.
pub fn name_of(aria: &Option<String>, fallback: &str) -> String {
    aria.clone().unwrap_or_else(|| fallback.to_string())
}

// ------------ Tests ------------
// The hover ink split into one colour and an opacity, the keys that press a button, and the hover look left out when
// it is the resting one.

#[cfg(test)]
mod tests {
    use peebify_ui::event::Mods;

    use super::*;
    use crate::views::theme::white;

    #[test]
    fn a_hover_that_only_changes_alpha_fades_and_one_that_changes_hue_swaps() {
        let soft = Ink { rest: white(0.55), hover: white(1.0) };
        assert_eq!((soft.drawn(false), soft.drawn(true)), (white(1.0), white(1.0)));
        assert_eq!((soft.opacity(false), soft.opacity(true)), (0.55, 1.0));
        let red = Ink { rest: white(0.5), hover: Color { r: 252, g: 165, b: 165, a: 1.0 } };
        assert_eq!((red.drawn(false), red.drawn(true)), (white(0.5), red.hover));
        assert_eq!((red.opacity(false), red.opacity(true)), (1.0, 1.0));
        let still = Ink::fixed(white(0.3));
        assert_eq!((still.drawn(true), still.opacity(false)), (white(0.3), 1.0));
        assert_eq!(Ink::fixed(white(0.0)).opacity(true), 1.0);
    }

    #[test]
    fn enter_presses_on_the_way_down_and_space_on_the_way_up() {
        let key = |vk: u16, down: bool, mods: Mods| Key { vk, down, mods, ..Key::default() };
        assert!(presses(&key(VK_RETURN, true, Mods::default())));
        assert!(!presses(&key(VK_RETURN, false, Mods::default())));
        assert!(presses(&key(VK_SPACE, false, Mods::default())));
        assert!(!presses(&key(VK_SPACE, true, Mods::default())));
        assert!(!presses(&key(VK_RETURN, true, Mods { ctrl: true, ..Mods::default() })));
        assert!(!presses(&key(VK_SPACE, false, Mods { alt: true, ..Mods::default() })));
        assert!(!presses(&key(0x41, true, Mods::default())));
    }

    #[test]
    fn a_box_lerps_only_to_a_look_that_differs_from_its_rest() {
        let rest = plate(white(0.05), Some((white(0.15), false)), 9.0);
        assert_eq!(lit(&rest, rest.clone(), Some(0.97)).hover, None);
        let hover = plate(white(0.12), Some((white(0.25), false)), 9.0);
        let states = lit(&rest, hover.clone(), None);
        assert_eq!((states.hover, states.press_scale, states.ms), (Some(Content::Box(hover)), None, 150));
        assert_eq!(rest.border.map(|line| (line.width, line.dashed)), Some((1.0, false)));
        let input = pressable(Focus::Item, true);
        assert_eq!((input.hit, input.cursor, input.disabled), (Hit::Box, Cursor::NotAllowed, true));
        assert_eq!(pressable(Focus::Stop, false).cursor, Cursor::Pointer);
    }
}
