// ------------ Search Field ------------
// A search box with a magnifier and a clear button. Escape clears what you typed.

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::{focus, layer};
use peebify_ui::look::{BoxLook, Content, Dim, Direction, Edges, Position, Style};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::text::LineHeight;
use peebify_ui::Color;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use super::{activated, flow, glyph, ink_to, label, lit, plant_icon, plate, pressable, Icon, Ink};
use crate::views::app::Cx;
use crate::views::lib::i18n::t;
use crate::views::lib::icons::{SEARCH, X};
use crate::views::theme::{self, white, InputLook, RADIUS_SMALL, TEXT_INPUT};

const ROOM: f32 = 36.0;
const MAGNIFIER: Icon = Icon { shape: SEARCH, size: 15.0, spin: false };
const CROSS: Icon = Icon { shape: X, size: 14.0, spin: false };
const MAGNIFIER_INK: Color = white(0.35);
const CLEAR_INK: Ink = Ink { rest: white(0.4), hover: white(1.0) };
const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchProps {
    pub value: String,
    pub placeholder: String,
    pub aria: String,
    pub min_width: f32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchOut {
    Changed(String),
    Cleared,
}

// ------------ The Look ------------
// The shared input look with room for the magnifier on the left and the clear button on the right.
// The kit draws the hairline inside the box, so each padding adds 1 px for it.

// Returns the frame's plate, with the hairline in the accent while the field has the focus.
fn frame(look: InputLook, focused: bool) -> BoxLook {
    plate(look.fill, Some((if focused { look.focused } else { look.border }, false)), look.radius)
}

// Returns the frame's row style, padded for both icons and never narrower than the width asked.
fn frame_style(min_width: f32) -> Style {
    let padding =
        Edges { top: TEXT_INPUT.pad.1 + 1.0, right: ROOM + 1.0, bottom: TEXT_INPUT.pad.1 + 1.0, left: ROOM + 1.0 };
    Style { direction: Direction::Row, padding, grow: 1.0, min: (Dim::Px(min_width), Dim::Auto), ..flow() }
}

// Returns the text field's look with the shared input's text, caret and the given placeholder.
fn field_look(props: &SearchProps) -> FieldLook {
    let mut text = label("", theme::sans(TEXT_INPUT.size, 400), TEXT_INPUT.text);
    text.line_height = LineHeight::Normal;
    FieldLook {
        text,
        placeholder: props.placeholder.clone(),
        placeholder_color: TEXT_INPUT.placeholder,
        caret: TEXT_INPUT.text,
        selection: SELECTION,
        mask: false,
        max_len: None,
        digits: false,
        hidden: false,
    }
}

// Returns an absolute style that centres a square of the given size vertically on one side.
fn centred(side: Edges<Dim>, size: f32) -> Style {
    let margin = Edges { top: Dim::Px(-(size / 2.0)), ..Edges::all(Dim::Px(0.0)) };
    Style {
        position: Position::Absolute,
        inset: side,
        margin,
        size: (Dim::Px(size), Dim::Px(size)),
        ..Style::default()
    }
}

// ------------ The Widget ------------
// A press anywhere on the frame outside the text hands the focus to the field.
// While there is text the field holds Escape, so a dialog or pop-out around it stays open.

pub struct SearchField {
    pub node: NodeId,
    field: NodeId,
    clear: Option<(NodeId, NodeId)>,
    props: SearchProps,
    focused: bool,
    hovered: bool,
}

impl SearchField {
    // Plants the search box with its magnifier and text field, showing the clear button if there is text.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: SearchProps) -> SearchField {
        let Some(scene) = cx.scene() else {
            return SearchField { node: parent, field: parent, clear: None, props, focused: false, hovered: false };
        };
        let node = scene.add(parent, Content::Box(frame(TEXT_INPUT, false)));
        scene.set_input(node, Input { hit: Hit::Box, cursor: Cursor::Text, ..Input::default() });
        let icon = plant_icon(scene, node, MAGNIFIER, MAGNIFIER_INK);
        let side = Edges { top: Dim::Pct(50.0), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Px(12.0) };
        scene.set_style(icon, centred(side, MAGNIFIER.size));
        scene.set_input(icon, Input { hit: Hit::None, ..Input::default() });
        let field = scene.add(node, Content::Field(field_look(&props)));
        scene.set_input(field, field::INPUT);
        scene.set_style(field, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let mut search = SearchField { node, field, clear: None, props, focused: false, hovered: false };
        search.dress(scene);
        search
    }

    // Applies new props, doing nothing when they match the ones already shown.
    pub fn set(&mut self, cx: &mut Cx, props: SearchProps) {
        if props == self.props {
            return;
        }
        self.props = props;
        if let Some(scene) = cx.scene() {
            self.dress(scene);
        }
    }

    // Handles an event and tells the caller when the text changed or was cleared.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<SearchOut> {
        match event {
            Event::Edited { node } if *node == self.field => {
                let scene = cx.scene()?;
                let typed = field::value(scene, self.field);
                self.show_clear(scene, !typed.is_empty());
                (typed != self.props.value).then_some(SearchOut::Changed(typed))
            }
            Event::Focus { node, .. } => {
                let focused = *node == Some(self.field);
                if focused != self.focused {
                    self.focused = focused;
                    let scene = cx.scene()?;
                    scene.set_content(self.node, Content::Box(frame(TEXT_INPUT, focused)));
                }
                None
            }
            Event::Hover { node, on } if self.clear.is_some_and(|(button, _)| button == *node) => {
                self.hovered = *on;
                let (scene, (_, icon)) = (cx.scene()?, self.clear?);
                self.shade_clear(scene, icon);
                None
            }
            Event::Click { node, .. } if *node == self.node => {
                let scene = cx.scene()?;
                focus::focus(scene, Some(self.field), false);
                None
            }
            Event::Key(key) if key.vk == VK_ESCAPE && key.down => {
                let scene = cx.scene()?;
                let typed = focus::focused(scene) == Some(self.field) && !field::value(scene, self.field).is_empty();
                typed.then(|| self.cleared(scene))
            }
            _ => {
                let (button, _) = self.clear?;
                if !activated(cx, button, event) {
                    return None;
                }
                let scene = cx.scene()?;
                Some(self.cleared(scene))
            }
        }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Empties the field, hides the clear button and reports the clear.
    fn cleared(&mut self, scene: &mut Scene) -> SearchOut {
        field::set_value(scene, self.field, "");
        self.show_clear(scene, false);
        SearchOut::Cleared
    }

    // Redraws the box from its props, putting the given value in the field when it differs.
    fn dress(&mut self, scene: &mut Scene) {
        let props = &self.props;
        scene.set_style(self.node, frame_style(props.min_width));
        scene.set_content(self.field, Content::Field(field_look(props)));
        scene.set_access(self.field, Access::new(Role::TextInput, &props.aria));
        if field::value(scene, self.field) != props.value {
            field::set_value(scene, self.field, &props.value);
        }
        let shown = !field::value(scene, self.field).is_empty();
        self.show_clear(scene, shown);
    }

    // Adds or removes the clear button, and makes the field hold Escape only while it shows.
    fn show_clear(&mut self, scene: &mut Scene, shown: bool) {
        layer::hold_escape(scene, self.field, shown);
        match (shown, self.clear) {
            (true, None) => {
                let hover = plate(white(0.08), None, RADIUS_SMALL);
                let rest = BoxLook { radius: hover.radius, ..BoxLook::default() };
                let button = scene.add(self.node, Content::Box(rest.clone()));
                let side = Edges { top: Dim::Pct(50.0), right: Dim::Px(8.0), bottom: Dim::Auto, left: Dim::Auto };
                scene.set_style(button, Style { padding: Edges::all(4.0), ..centred(side, CROSS.size + 8.0) });
                scene.set_input(button, pressable(Focus::Stop, false));
                scene.set_states(button, lit(&rest, hover, None));
                scene.set_access(button, Access::new(Role::Button, &t("ui.searchField.clear")));
                let icon = plant_icon(scene, button, CROSS, CLEAR_INK.drawn(false));
                self.hovered = false;
                self.clear = Some((button, icon));
                self.shade_clear(scene, icon);
            }
            (false, Some((button, _))) => {
                scene.remove(button);
                self.clear = None;
            }
            _ => {}
        }
    }

    // Colours the clear button's cross for whether the pointer is over it.
    fn shade_clear(&self, scene: &mut Scene, icon: NodeId) {
        scene.set_content(icon, Content::Path(glyph(CROSS.shape, CLEAR_INK.drawn(self.hovered))));
        ink_to(scene, icon, CLEAR_INK, self.hovered);
    }
}

// ------------ Tests ------------
// The frame's hairline turns to the accent on focus, its paddings leave the web's room plus the hairline, and the
// field keeps the shared input's text and placeholder colours.

#[cfg(test)]
mod tests {
    use peebify_ui::look::Corners;

    use super::*;

    #[test]
    fn the_frame_leaves_room_for_both_icons_and_lights_its_hairline_on_focus() {
        let border = |focused| frame(TEXT_INPUT, focused).border.map(|line| line.color);
        assert_eq!((border(false), border(true)), (Some(white(0.08)), Some(TEXT_INPUT.focused)));
        assert_eq!(frame(TEXT_INPUT, false).radius, Corners::all(9.0));
        let style = frame_style(200.0);
        assert_eq!((style.padding.left, style.padding.right, style.padding.top), (37.0, 37.0, 10.0));
        assert_eq!((style.min.0, style.grow), (Dim::Px(200.0), 1.0));
        let look = field_look(&SearchProps { placeholder: "Find".to_string(), ..SearchProps::default() });
        assert_eq!(
            (look.text.color, look.placeholder_color, look.placeholder.as_str()),
            (white(0.85), white(0.3), "Find")
        );
        assert_eq!(look.text.line_height, LineHeight::Normal);
        assert_eq!(centred(Edges::all(Dim::Auto), 22.0).margin.top, Dim::Px(-11.0));
        assert_eq!(centred(Edges::all(Dim::Auto), MAGNIFIER.size).margin.top, Dim::Px(-7.5));
    }
}
