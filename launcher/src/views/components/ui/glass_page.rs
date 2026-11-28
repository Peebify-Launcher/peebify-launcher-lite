// ------------ Glass Page ------------
// The common frame for a full page: a title and subtitle at the top, optional controls on the right, and the
// page content scrolling below.

use peebify_ui::look::{Align, Border, BoxLook, Content, Dim, Direction, Edges, Position, Sides, Style};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};

use super::{flow, label, plain_text};
use crate::views::app::Cx;
use crate::views::theme::{self, white};

const SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageProps {
    pub title: String,
    pub subtitle: Option<String>,
}

// ------------ The Frame ------------
// The page fills its parent and scrolls, its column starting with the heading and header_right over a hairline.
// A page plants its own sections into body after the header.

pub struct GlassPage {
    pub node: NodeId,
    pub body: NodeId,
    pub header_right: NodeId,
    heading: NodeId,
    title: NodeId,
    subtitle: Option<NodeId>,
    props: Option<PageProps>,
}

impl GlassPage {
    // Plants the scrolling page frame with its header, heading and right-hand slot.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: PageProps) -> GlassPage {
        let Some(scene) = cx.scene() else {
            let gone = GlassPage {
                node: parent,
                body: parent,
                header_right: parent,
                heading: parent,
                title: parent,
                subtitle: None,
                props: None,
            };
            return gone;
        };
        let node = scene.add(parent, Content::Scroll(SCROLL));
        let body = scene.add(node, Content::Group);
        let header = scene.add(body, Content::Box(rule()));
        let heading = scene.add(header, Content::Group);
        let title = scene.add(heading, plain_text());
        let header_right = scene.add(header, Content::Group);
        let padding = Edges { top: 32.0, right: 40.0, bottom: 32.0, left: 40.0 };
        let (inset, direction) = (Edges::all(Dim::Px(0.0)), Direction::Column);
        let frame = Style { position: Position::Absolute, inset, padding, direction, ..Style::default() };
        scene.set_style(node, frame);
        scene.set_style(body, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
        scene.set_style(header, header_style());
        scene.set_style(heading, Style { direction: Direction::Column, ..flow() });
        scene.set_style(title, flow());
        scene.set_style(header_right, Style { align: Align::Center, ..flow() });
        let mut page = GlassPage { node, body, header_right, heading, title, subtitle: None, props: None };
        page.dress(scene, props);
        page
    }

    // Redraws the title and subtitle when the props change.
    pub fn set(&mut self, cx: &mut Cx, props: PageProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Writes the title and adds, updates or removes the subtitle line.
    fn dress(&mut self, scene: &mut Scene, props: PageProps) {
        let mut title = label(&props.title, theme::display(24.0, 600), white(1.0));
        title.line_height = theme::LEADING_TIGHT;
        scene.set_content(self.title, Content::Text(title));
        match (&props.subtitle, self.subtitle) {
            (Some(text), at) => {
                let node = at.unwrap_or_else(|| scene.add(self.heading, plain_text()));
                let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_content(node, Content::Text(label(text, theme::sans(14.0, 400), white(0.5))));
                scene.set_style(node, Style { margin, ..flow() });
                self.subtitle = Some(node);
            }
            (None, Some(node)) => {
                scene.remove(node);
                self.subtitle = None;
            }
            (None, None) => {}
        }
        self.props = Some(props);
    }
}

// Returns the hairline drawn under the header.
fn rule() -> BoxLook {
    let sides = Sides { top: false, right: false, bottom: true, left: false };
    BoxLook { border: Some(Border { width: 1.0, color: white(0.1), sides, dashed: false }), ..BoxLook::default() }
}

// Returns the header layout, its two sides wrapping under each other when narrow.
fn header_style() -> Style {
    let margin = Edges { bottom: Dim::Px(28.0), ..Edges::all(Dim::Px(0.0)) };
    let padding = Edges { bottom: 17.0, ..Edges::all(0.0) };
    let (align, justify) = (Align::End, Align::Between);
    Style { direction: Direction::Row, wrap: true, align, justify, gap: (20.0, 20.0), margin, padding, ..flow() }
}

// ------------ Tests ------------
// The frame scrolls on its own, contained, with the hover bar, and the header keeps its hairline and spacing.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_sits_over_a_bottom_hairline_and_the_page_scrolls_contained() {
        let line = rule().border.map(|line| (line.width, line.color, line.sides.bottom, line.sides.top));
        assert_eq!(line, Some((1.0, white(0.1), true, false)));
        let style = header_style();
        assert_eq!((style.margin.bottom, style.padding.bottom, style.gap), (Dim::Px(28.0), 17.0, (20.0, 20.0)));
        assert!(style.wrap && style.align == Align::End && style.justify == Align::Between);
        assert_eq!((SCROLL.axis, SCROLL.bar, SCROLL.contain), (Axis::Vertical, Bar::Hover(6.0), true));
    }
}
