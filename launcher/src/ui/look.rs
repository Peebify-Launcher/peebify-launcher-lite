// ------------ Looks ------------
// What a node is and how it looks: its content kind, the box's fill, border, corners and shadows, and a group's clip.
// Also the layout style a node asks of its parent, all in logical px.

use crate::field::FieldLook;
use crate::glass::GlassLook;
use crate::image::ImageLook;
use crate::path::PathLook;
use crate::scene::NodeId;
use crate::scroll::ScrollLook;
use crate::spring::Motion;
use crate::text::TextLook;
use crate::video::VideoLook;
use crate::{Color, Rect};

// ------------ Content ------------
// A node's kind and its look. A node never changes kind: a new kind is a new node.

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Content {
    #[default]
    Group,
    Box(BoxLook),
    Text(TextLook),
    Image(ImageLook),
    Path(PathLook),
    Glass(GlassLook),
    Video(VideoLook),
    Field(FieldLook),
    Scroll(ScrollLook),
    Mirror(NodeId),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BoxLook {
    pub fill: Fill,
    pub border: Option<Border>,
    pub radius: Corners,
    pub shadows: Vec<Shadow>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Fill {
    #[default]
    None,
    Solid(Color),
    Linear {
        angle: f32,
        stops: Vec<(f32, Color)>,
    },
    Radial {
        at: (f32, f32),
        size: (f32, f32),
        stops: Vec<(f32, Color)>,
    },
    Stripes {
        angle: f32,
        a: (f32, Color),
        b: (f32, Color),
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Border {
    pub width: f32,
    pub color: Color,
    pub sides: Sides,
    pub dashed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sides {
    pub top: bool,
    pub right: bool,
    pub bottom: bool,
    pub left: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Corners {
    pub tl: f32,
    pub tr: f32,
    pub br: f32,
    pub bl: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shadow {
    pub dx: f32,
    pub dy: f32,
    pub blur: f32,
    pub spread: f32,
    pub color: Color,
    pub inset: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Clip {
    #[default]
    None,
    Rounded(Corners),
    Circle {
        x: f32,
        y: f32,
        r: f32,
    },
    Morph {
        from: (Rect, f32),
        to: (Rect, f32),
    },
    Mask(Fill),
}

impl Sides {
    // Returns a border side set with all four sides on.
    pub const fn all() -> Sides {
        Sides { top: true, right: true, bottom: true, left: true }
    }
}

impl Corners {
    // Returns corners that all share the same radius.
    pub const fn all(radius: f32) -> Corners {
        Corners { tl: radius, tr: radius, br: radius, bl: radius }
    }
}

impl BoxLook {
    // Tells whether the box has any shadow, inset or outer.
    pub(crate) fn shaded(&self) -> bool {
        !self.shadows.is_empty()
    }
}

impl Content {
    // Tells whether the content is drawn as ink: text, paths, shadowed boxes and glass with an outer shadow.
    pub(crate) fn takes_ink(&self) -> bool {
        match self {
            Content::Box(look) => look.shaded(),
            Content::Glass(look) => look.shadows.iter().any(|shadow| !shadow.inset),
            Content::Text(_) | Content::Path(_) => true,
            _ => false,
        }
    }
}

// ------------ Layout Style ------------
// What a node asks of the layout, in CSS px. The default style is a node outside layout, placed by its own
// rectangle as `Scene::set_rect` gives it, with the CSS defaults for everything a parent's layout would read.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Dim {
    #[default]
    Auto,
    Px(f32),
    Pct(f32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges<T> {
    pub top: T,
    pub right: T,
    pub bottom: T,
    pub left: T,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Display {
    #[default]
    Flex,
    Grid,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    Relative,
    Absolute,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    Row,
    Column,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
    Stretch,
    Between,
    Around,
    Evenly,
    Baseline,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Columns {
    #[default]
    None,
    Count(u16),
    Fill {
        min: f32,
    },
    Fixed(Vec<Dim>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub display: Display,
    pub position: Position,
    pub inset: Edges<Dim>,
    pub size: (Dim, Dim),
    pub min: (Dim, Dim),
    pub max: (Dim, Dim),
    pub aspect: Option<f32>,
    pub margin: Edges<Dim>,
    pub padding: Edges<f32>,
    pub direction: Direction,
    pub wrap: bool,
    pub gap: (f32, f32),
    pub align: Align,
    pub justify: Align,
    pub align_self: Option<Align>,
    pub grow: f32,
    pub shrink: f32,
    pub basis: Dim,
    pub columns: Columns,
    pub span: u16,
    pub glide: Option<Motion>,
}

impl<T: Copy> Edges<T> {
    // Returns edges that all share the same value.
    pub const fn all(value: T) -> Edges<T> {
        Edges { top: value, right: value, bottom: value, left: value }
    }
}

pub(crate) static PLAIN: Style = Style {
    display: Display::Flex,
    position: Position::Absolute,
    inset: Edges::all(Dim::Auto),
    size: (Dim::Auto, Dim::Auto),
    min: (Dim::Auto, Dim::Auto),
    max: (Dim::Auto, Dim::Auto),
    aspect: None,
    margin: Edges::all(Dim::Px(0.0)),
    padding: Edges::all(0.0),
    direction: Direction::Row,
    wrap: false,
    gap: (0.0, 0.0),
    align: Align::Stretch,
    justify: Align::Start,
    align_self: None,
    grow: 0.0,
    shrink: 1.0,
    basis: Dim::Auto,
    columns: Columns::None,
    span: 1,
    glide: None,
};

impl Default for Style {
    // Returns the plain style, which leaves a node outside layout and placed by its own rectangle.
    fn default() -> Style {
        PLAIN.clone()
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Looks Tests ------------
    // The defaults a page leans on: a plain style is outside layout, and the corner and side helpers fill every corner.

    #[test]
    fn a_plain_style_places_a_node_by_its_own_rectangle() {
        let plain = Style::default();
        assert_eq!((plain.position, plain.display), (Position::Absolute, Display::Flex));
        assert_eq!((plain.inset, plain.size), (Edges::all(Dim::Auto), (Dim::Auto, Dim::Auto)));
        assert_eq!((plain.grow, plain.shrink, plain.span, plain.direction), (0.0, 1.0, 1, Direction::Row));
        assert_eq!(
            (plain.align, plain.justify, plain.margin),
            (Align::Stretch, Align::Start, Edges::all(Dim::Px(0.0)))
        );
        assert_eq!(plain, PLAIN);
    }

    #[test]
    fn a_box_with_any_shadow_outer_or_inset_is_drawn_as_ink() {
        let black = Color { r: 0, g: 0, b: 0, a: 0.4 };
        let inner = Shadow { dx: 0.0, dy: 1.0, blur: 2.0, spread: 0.0, color: black, inset: true };
        let outer = Shadow { inset: false, dy: 8.0, ..inner };
        let inset_only = BoxLook { shadows: vec![inner], ..BoxLook::default() };
        assert!(Content::Box(inset_only.clone()).takes_ink() && inset_only.shaded());
        let both = BoxLook { shadows: vec![inner, outer], radius: Corners::all(9.0), ..BoxLook::default() };
        assert!(both.shaded() && !BoxLook::default().shaded());
        assert_eq!(both.radius, Corners { tl: 9.0, tr: 9.0, br: 9.0, bl: 9.0 });
        assert!(Content::Box(both).takes_ink() && !Content::Group.takes_ink());
        assert_eq!(Sides::all(), Sides { top: true, right: true, bottom: true, left: true });
    }
}
