// ------------ Formatted Text ------------
// One line of release notes with its Discord formatting drawn: bold, underline, italics, strikethrough, code and
// links, which open in the browser.

use peebify_ui::event::{Access, Cursor, Event, Focus, Input, Role};
use peebify_ui::look::Content;
use peebify_ui::runs::Run;
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::text::{hit_run, Font, LineHeight, TextLook};
use peebify_ui::{input, window, Color};

use super::{activated, flow, label, plain_text, pressable};
use crate::views::app::Cx;
use crate::views::lib::inline_format::{formatted, Formatted, Span};
use crate::views::lib::ipc::open_external;
use crate::views::theme::{self, white};

const ROOM: f32 = 100_000.0;
const BOLD: u16 = 600;

#[derive(Clone, Debug, PartialEq)]
pub struct FormattedProps {
    pub text: String,
    pub font: Font,
    pub color: Color,
    pub line_height: LineHeight,
}

impl Default for FormattedProps {
    // Returns empty white 13 px text at the normal leading.
    fn default() -> FormattedProps {
        FormattedProps {
            text: String::new(),
            font: theme::sans(13.0, 400),
            color: white(1.0),
            line_height: theme::LEADING,
        }
    }
}

// ------------ Spans To Runs ------------
// Each marked span becomes a run over the same bytes, with its weight, colour and decoration.
// Spans carry no nesting order, so code wins a colour, then strikethrough, then a link or bold.

// Turns one marked span into a styled run, picking the colour by the code, strike, link order.
fn run_of(span: &Span) -> Run {
    let color = if span.code {
        Some(white(0.85))
    } else if span.strike {
        Some(white(0.45))
    } else if span.link.is_some() || span.bold {
        Some(white(1.0))
    } else {
        None
    };
    Run {
        range: span.range.clone(),
        weight: span.bold.then_some(BOLD),
        color,
        italic: span.italic,
        underline: span.underline || span.link.is_some(),
        strike: span.strike,
        code: span.code,
        link: span.link,
        ..Run::default()
    }
}

// Builds the text look of a laid-out line with all its runs, wrapping freely.
fn look_of(laid: &Formatted, props: &FormattedProps) -> TextLook {
    let mut look = label(&laid.text, props.font, props.color);
    (look.line_height, look.wrap, look.runs) = (props.line_height, Some(ROOM), laid.spans.iter().map(run_of).collect());
    look
}

// ------------ The Widget ------------
// One wrapping text node. With links it takes the pointer: a click opens the link under it. It is also a focus stop
// read as a link, and Enter or a screen reader's click opens its first link. The event gives the opened address.

pub struct FormattedText {
    pub node: NodeId,
    laid: Formatted,
    props: Option<FormattedProps>,
}

impl FormattedText {
    // Plants the formatted line as one text node.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: FormattedProps) -> FormattedText {
        let Some(scene) = cx.scene() else {
            return FormattedText { node: parent, laid: Formatted::default(), props: None };
        };
        let node = scene.add(parent, plain_text());
        scene.set_style(node, flow());
        let mut text = FormattedText { node, laid: Formatted::default(), props: None };
        text.dress(scene, props);
        text
    }

    // Lays the line out again when its props change.
    pub fn set(&mut self, cx: &mut Cx, props: FormattedProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Opens the link that was clicked, or the first link on Enter, and returns its address.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<String> {
        if self.laid.links.is_empty() {
            return None;
        }
        let link = match event {
            Event::Click { node, .. } if *node == self.node => self.link_under_pointer(cx)?,
            _ if activated(cx, self.node, event) => 0,
            _ => return None,
        };
        let url = self.laid.links.get(link as usize)?.clone();
        open_external(cx, &url);
        Some(url)
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Returns which link lies under the pointer, if any.
    fn link_under_pointer(&self, cx: &mut Cx) -> Option<u32> {
        let props = self.props.as_ref()?;
        let at = input::pointer(cx.ui, cx.window)?;
        let scale = window::scale(cx.ui, cx.window);
        let rect = cx.scene()?.bounds(self.node)?;
        let look = TextLook { wrap: Some(rect.w), ..look_of(&self.laid, props) };
        hit_run(&look, scale, at.0 - rect.x, at.1 - rect.y)
    }

    // Parses the formatting, draws it and makes the line a focusable link when it has links.
    fn dress(&mut self, scene: &mut Scene, props: FormattedProps) {
        let laid = formatted(&props.text);
        scene.set_content(self.node, Content::Text(look_of(&laid, &props)));
        let (input, role) = if laid.links.is_empty() {
            (Input::default(), Role::Label)
        } else {
            (Input { cursor: Cursor::Default, ..pressable(Focus::Stop, false) }, Role::Link)
        };
        scene.set_input(self.node, input);
        scene.set_access(self.node, Access::new(role, &laid.text));
        (self.laid, self.props) = (laid, Some(props));
    }
}

// ------------ Tests ------------
// The spans of a release note line become runs with the web's weights, colours and decorations, a link keeps its id,
// and the look wraps at its container.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_become_runs_with_the_webs_weights_colours_and_decorations() {
        let laid = formatted("Hi **bold [x](https://a.b)** `c` ~~gone~~ __under__ *lean*");
        let runs: Vec<Run> = laid.spans.iter().map(run_of).collect();
        assert_eq!(laid.text, "Hi bold x c gone under lean");
        let at = |text: &str| runs.iter().find(|run| &laid.text[run.range.clone()] == text).cloned().unwrap();
        let bold = at("bold ");
        assert_eq!((bold.weight, bold.color, bold.link, bold.underline), (Some(600), Some(white(1.0)), None, false));
        let link = at("x");
        assert_eq!((link.weight, link.link, link.underline, link.color), (Some(600), Some(0), true, Some(white(1.0))));
        let code = at("c");
        assert_eq!((code.code, code.mono, code.color, code.weight), (true, false, Some(white(0.85)), None));
        let gone = at("gone");
        assert_eq!((gone.strike, gone.color), (true, Some(white(0.45))));
        let under = at("under");
        assert_eq!((under.underline, under.color), (true, None));
        let lean = at("lean");
        assert_eq!((lean.italic, lean.color, lean.weight), (true, None, None));
        assert_eq!(laid.links, ["https://a.b"]);
    }

    #[test]
    fn strikethrough_outranks_bold_and_the_look_wraps_at_its_container() {
        let laid = formatted("~~**both**~~");
        let run = run_of(&laid.spans[0]);
        assert_eq!((run.weight, run.strike, run.color), (Some(600), true, Some(white(0.45))));
        let props = FormattedProps { color: white(0.75), ..FormattedProps::default() };
        let look = look_of(&laid, &props);
        assert_eq!((look.wrap, look.color, look.runs.len(), look.text.as_str()), (Some(ROOM), white(0.75), 1, "both"));
    }
}
