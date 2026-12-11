// ------------ Widgets ------------
// The widget set every screen is built from, and the pieces they all draw with: a label in the active language, a
// Lucide icon, a colour that changes on hover, a plain box, and what counts as pressing a button.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use peebify_ui::event::{
    Access, Action, Cursor, Event, Focus, Hit, Input, Key, LayerId, Phase, Role, States, TrapId, Value, VideoId,
};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{self, Fit, ImageLook, Source};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{
    Align, Border, BoxLook, Clip, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow, Sides,
    Style,
};
use peebify_ui::motion::{reduced, Timed};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::{Run, Trim};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::spring::{Driven, Motion, Spring};
use peebify_ui::stage::Stage;
use peebify_ui::text::{hit_run, Font, LineHeight, TextLook};
use peebify_ui::video::{self, VideoError, VideoLook, VideoState};
use peebify_ui::{focus, input, window, Color, Curve, Rect};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
};

use crate::backend::system::fs_util::ui_may_open;
use crate::views::app::Cx;
use crate::views::assets::{
    self, MediaSrc, X, ALERT_TRIANGLE, EASE_IN, EASE_IN_OUT, EASE_STANDARD, EDGE_LEAD, EDGE_TRAIL, HOVER_MS, LINEAR,
    LOADER_2, PULSE, SEARCH, SPIN, SPRING_FLOW, SPRING_JELLY, SPRING_POUR,
};
use crate::views::data::{base_of, GameId};
use crate::views::dialogs::{InstallModalBody, InstallProps};
use crate::views::ipc::open_external;
use crate::views::menus::{Hint, HintProps, Placement};
use crate::views::store::{self, Changed, Confirm, ConfirmExtra, Modal as StoreModal};
use crate::views::text::{formatted, t, tv, Arg, Formatted, Span};
use crate::views::{
    black, hairline, pill, text, white, InputLook, Recipe, ACCENT_B, BACKDROP, DANGER_SOFT, RADIUS_KEY, RADIUS_SMALL,
    RADIUS_TILE, RADIUS_UI, RED, TEXT_INPUT, Z_MODAL,
};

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
    scene.animate(node, &[(Property::Opacity, ink.opacity(hovered))], assets::css(HOVER_MS));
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
    Content::Text(label("", super::sans(13.0, 400), super::TEXT))
}

// Returns a single-line text look in the active language with the body's line height.
pub fn label(text: &str, font: Font, color: Color) -> TextLook {
    TextLook {
        text: text.to_string(),
        font,
        color,
        wrap: None,
        centered: false,
        line_height: super::LEADING,
        tracking_em: 0.0,
        trim: Trim::None,
        runs: Vec::new(),
        tabular: false,
        upper: false,
        language: Cow::Owned(text::text_language()),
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

// ------------ Formatted Text ------------
// One line of release notes with its Discord formatting drawn: bold, underline, italics, strikethrough, code and
// links, which open in the browser.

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
            font: super::sans(13.0, 400),
            color: white(1.0),
            line_height: super::LEADING,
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

// ------------ Controls ------------
// The small input controls the launcher and the overlay share: buttons and filter chips, the on/off switch, and the
// segmented control with its arrow key rule.

const PRESS: f32 = 0.97;

// ------------ Action Button ------------
// The standard rounded button used across pages, in neutral, danger (red), accent and dashed styles, with an optional
// icon before its label. The overlay uses the smaller compact size, which keeps its size when pressed.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Variant {
    #[default]
    Neutral,
    Danger,
    Accent,
    Dashed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Size {
    #[default]
    Md,
    Sm,
    Compact,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ButtonProps {
    pub label: String,
    pub variant: Variant,
    pub size: Size,
    pub icon: Option<Icon>,
    pub disabled: bool,
    pub aria: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Skin {
    fill: Color,
    border: Color,
    dashed: bool,
    hover_fill: Color,
    hover_border: Color,
    ink: Ink,
    opacity: f32,
}

// Returns the colour with its opacity replaced.
fn tinted(color: Color, a: f32) -> Color {
    Color { a, ..color }
}

// Returns a button's fill, border, ink and opacity for its style, size and disabled state.
fn skin(variant: Variant, size: Size, disabled: bool) -> Skin {
    let compact = size == Size::Compact;
    let plain = |fill: Color, border: Color, hover_fill: Color, hover_border: Color, ink: Color| Skin {
        fill,
        border,
        dashed: false,
        hover_fill,
        hover_border,
        ink: Ink::fixed(ink),
        opacity: 1.0,
    };
    let skin = match (variant, compact) {
        (Variant::Neutral, false) => plain(white(0.05), white(0.15), white(0.12), white(0.25), white(1.0)),
        (Variant::Neutral, true) => plain(white(0.06), white(0.15), white(0.1), white(0.15), white(1.0)),
        (Variant::Danger, false) => {
            plain(tinted(RED, 0.08), tinted(RED, 0.4), tinted(RED, 0.16), tinted(RED, 0.6), DANGER_SOFT)
        }
        (Variant::Danger, true) => {
            plain(tinted(RED, 0.08), tinted(RED, 0.4), tinted(RED, 0.14), tinted(RED, 0.4), DANGER_SOFT)
        }
        (Variant::Accent, _) => plain(
            tinted(ACCENT_B, 0.12),
            tinted(ACCENT_B, 0.45),
            tinted(ACCENT_B, 0.22),
            tinted(ACCENT_B, 0.6),
            white(1.0),
        ),
        (Variant::Dashed, _) => Skin {
            dashed: true,
            ink: Ink { rest: white(0.65), hover: white(1.0) },
            ..plain(white(0.0), white(0.2), white(0.0), white(0.2), white(1.0))
        },
    };
    match (disabled, compact) {
        (false, _) => skin,
        (true, true) => {
            let (fill, border, ink) = (white(0.04), white(0.1), Ink::fixed(white(0.3)));
            Skin { fill, border, hover_fill: fill, hover_border: border, ink, ..skin }
        }
        (true, false) => Skin { opacity: 0.4, ..skin },
    }
}

pub struct ActionButton {
    pub node: NodeId,
    icon: Option<NodeId>,
    label: NodeId,
    props: ButtonProps,
    hovered: bool,
}

impl ActionButton {
    // Plants a button with the given label, style and icon.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: ButtonProps) -> ActionButton {
        let Some(scene) = cx.scene() else {
            return ActionButton { node: parent, icon: None, label: parent, props, hovered: false };
        };
        let node = scene.add(parent, plain_box());
        let label = scene.add(node, Content::Text(label("", super::sans(13.0, 500), white(1.0))));
        let mut button = ActionButton { node, icon: None, label, props: ButtonProps::default(), hovered: false };
        button.dress(scene, props);
        button
    }

    // Restyles the button when its props change.
    pub fn set(&mut self, cx: &mut Cx, props: ButtonProps) {
        if props == self.props {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Follows hover on the button and reports a press while it is enabled.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
            return None;
        }
        (!self.props.disabled && activated(cx, self.node, event)).then_some(())
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Applies the skin, size, input and spoken name, replanting the icon when it changed.
    fn dress(&mut self, scene: &mut Scene, props: ButtonProps) {
        let skin = skin(props.variant, props.size, props.disabled);
        let compact = props.size == Size::Compact;
        let radius = if compact { RADIUS_TILE } else { RADIUS_UI };
        let rest = plate(skin.fill, Some((skin.border, skin.dashed)), radius);
        let hover = plate(skin.hover_fill, Some((skin.hover_border, skin.dashed)), radius);
        let press_scale = (!compact).then_some(PRESS);
        let bare = props.label.is_empty() && props.icon.is_some();
        let (padding, height) = match props.size {
            Size::Md if bare => (pad(11.0, 10.0), Dim::Auto),
            Size::Md => (pad(17.0, 10.0), Dim::Auto),
            Size::Sm => (pad(15.0, 1.0), Dim::Px(34.0)),
            Size::Compact => (pad(13.0, 8.0), Dim::Auto),
        };
        let stacked = compact && props.icon.is_some();
        let style = Style {
            direction: if stacked { Direction::Column } else { Direction::Row },
            align: if stacked { Align::Start } else { Align::Center },
            justify: Align::Center,
            gap: (if compact || bare { 0.0 } else { 8.0 }, 0.0),
            padding,
            size: (Dim::Auto, height),
            shrink: if compact { 0.0 } else { 1.0 },
            ..flow()
        };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_style(self.node, style);
        scene.set_style(self.label, if stacked { Style { align_self: Some(Align::Center), ..flow() } } else { Style::default() });
        let mut input = pressable(Focus::Stop, props.disabled);
        if props.disabled && !compact {
            (input.disabled, input.inert) = (false, true);
        }
        scene.set_input(self.node, input);
        scene.set_states(self.node, lit(&rest, hover, press_scale));
        scene.set_access(self.node, Access::new(Role::Button, &name_of(&props.aria, &props.label)));
        scene.set(self.node, Property::Opacity, skin.opacity);
        if props.icon != self.props.icon {
            if let Some(old) = self.icon.take() {
                scene.remove(old);
            }
            self.icon = props.icon.map(|icon| {
                let node = plant_icon(scene, self.node, icon, skin.ink.drawn(self.hovered));
                scene.reorder(node, 0);
                node
            });
        }
        self.props = props;
        self.shade(scene);
    }

    // Draws the label and icon in the ink for the current hover state.
    fn shade(&self, scene: &mut Scene) {
        let props = &self.props;
        let skin = skin(props.variant, props.size, props.disabled);
        let font = if props.size == Size::Compact { super::sans(12.0, 500) } else { super::sans(13.0, 500) };
        let color = skin.ink.drawn(self.hovered);
        scene.set_content(self.label, Content::Text(label(&props.label, font, color)));
        if let (Some(icon), Some(shape)) = (self.icon, props.icon) {
            scene.set_content(icon, Content::Path(glyph(shape.shape, color)));
            ink_to(scene, icon, skin.ink, self.hovered);
        }
        ink_to(scene, self.label, skin.ink, self.hovered);
    }
}

// ------------ Chip ------------
// A filter chip that stays pressed while its filter is on, with an optional tooltip below it.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChipProps {
    pub label: String,
    pub active: bool,
    pub disabled: bool,
    pub tip: Option<String>,
    pub compact: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ChipSkin {
    fill: Color,
    hover_fill: Color,
    border: Color,
    ink: Ink,
    opacity: f32,
}

// Returns a chip's fill, border, ink and opacity for its on, compact and disabled states.
fn chip_skin(active: bool, compact: bool, disabled: bool) -> ChipSkin {
    let skin = match (compact, active) {
        (false, true) => ChipSkin {
            fill: white(0.1),
            hover_fill: white(0.1),
            border: white(0.16),
            ink: Ink::fixed(white(1.0)),
            opacity: 1.0,
        },
        (false, false) => ChipSkin {
            fill: white(0.0),
            hover_fill: white(0.05),
            border: white(0.08),
            ink: Ink { rest: white(0.55), hover: white(1.0) },
            opacity: 1.0,
        },
        (true, true) => ChipSkin {
            fill: white(0.1),
            hover_fill: white(0.1),
            border: white(0.22),
            ink: Ink::fixed(white(1.0)),
            opacity: 1.0,
        },
        (true, false) => ChipSkin {
            fill: white(0.04),
            hover_fill: white(0.04),
            border: white(0.1),
            ink: Ink { rest: white(0.6), hover: white(0.85) },
            opacity: 1.0,
        },
    };
    ChipSkin { opacity: if compact && disabled { 0.3 } else { skin.opacity }, ..skin }
}

pub struct Chip {
    hint: Hint,
    button: NodeId,
    label: NodeId,
    props: ChipProps,
    hovered: bool,
}

impl Chip {
    // Plants a chip inside its tooltip with the given label.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: ChipProps) -> Chip {
        let tip = HintProps { tip: props.tip.clone(), placement: Placement::Bottom, wrap: None };
        let mut hint = Hint::plant(cx, parent, tip);
        let Some(scene) = cx.scene() else {
            return Chip { hint, button: parent, label: parent, props, hovered: false };
        };
        let button = scene.add(hint.node, plain_box());
        let label = scene.add(button, Content::Text(label("", super::sans(12.5, 500), white(1.0))));
        hint.focus_with(button);
        let mut chip = Chip { hint, button, label, props: ChipProps::default(), hovered: false };
        chip.dress(scene, props);
        chip
    }

    // Returns the chip's outer node, its tooltip holder.
    pub fn node(&self) -> NodeId {
        self.hint.node
    }

    // Updates the chip's tooltip and look when its props change.
    pub fn set(&mut self, cx: &mut Cx, props: ChipProps) {
        if props == self.props {
            return;
        }
        self.hint.set(cx, HintProps { tip: props.tip.clone(), placement: Placement::Bottom, wrap: None });
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Tracks hover and reports a press, never while the chip is disabled.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if self.hint.event(cx, event) {
            return None;
        }
        if let Event::Hover { node, on } = event {
            if *node == self.button {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
            return None;
        }
        (!self.props.disabled && activated(cx, self.button, event)).then_some(())
    }

    // Removes the chip together with its tooltip.
    pub fn remove(self, cx: &mut Cx) {
        self.hint.remove(cx);
    }

    // Applies the chip's box, input and pressed state for screen readers.
    fn dress(&mut self, scene: &mut Scene, props: ChipProps) {
        let skin = chip_skin(props.active, props.compact, props.disabled);
        let radius = if props.compact { RADIUS_TILE } else { RADIUS_UI };
        let rest = plate(skin.fill, Some((skin.border, false)), radius);
        let hover = plate(skin.hover_fill, Some((skin.border, false)), radius);
        let style = Style { align: Align::Center, padding: pad(13.0, 8.0), ..flow() };
        let mut input = pressable(Focus::Stop, props.disabled);
        (input.disabled, input.inert) = (false, props.disabled);
        if props.disabled && !props.compact {
            input.cursor = Cursor::Default;
        }
        let access = Access { checked: Some(props.active), ..Access::new(Role::Button, &props.label) };
        scene.set_content(self.button, Content::Box(rest.clone()));
        scene.set_style(self.button, style);
        scene.set_input(self.button, input);
        scene.set_states(self.button, lit(&rest, hover, None));
        scene.set_access(self.button, access);
        scene.set(self.button, Property::Opacity, skin.opacity);
        self.props = props;
        self.shade(scene);
    }

    // Draws the chip's label in the ink for the current hover state.
    fn shade(&self, scene: &mut Scene) {
        let skin = chip_skin(self.props.active, self.props.compact, self.props.disabled);
        let font = if self.props.compact { super::sans(12.0, 500) } else { super::sans(12.5, 500) };
        let look = label(&self.props.label, font, skin.ink.drawn(self.hovered));
        scene.set_content(self.label, Content::Text(look));
        ink_to(scene, self.label, skin.ink, self.hovered);
    }
}

// ------------ Toggle ------------
// The on/off switch used throughout the launcher. The full-size knob slides like a drop: its two edges move on two
// springs, the leading one ahead, so it stretches on the way and gathers as it lands. The overlay's compact knob jumps.

const KNOB_TRAVEL: f32 = 22.0;
const COMPACT_TRAVEL: f32 = 18.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ToggleProps {
    pub checked: bool,
    pub disabled: bool,
    pub aria: Option<String>,
    pub compact: bool,
}

// Returns where the knob's left and right edges rest when on or off.
fn knob_edges(checked: bool) -> (f32, f32) {
    if checked {
        (KNOB_TRAVEL, 0.0)
    } else {
        (0.0, -KNOB_TRAVEL)
    }
}

// Returns which knob edge leads on the quicker spring for the way it moves.
fn knob_springs(checked: bool) -> [(Property, Spring); 2] {
    let (left, right) = (Property::EdgeLeft, Property::EdgeRight);
    let (lead, trail) = if checked { (right, left) } else { (left, right) };
    [(lead, EDGE_LEAD), (trail, EDGE_TRAIL)]
}

pub struct Toggle {
    pub node: NodeId,
    knob: NodeId,
    props: Option<ToggleProps>,
}

impl Toggle {
    // Plants the switch and its knob.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: ToggleProps) -> Toggle {
        let Some(scene) = cx.scene() else {
            return Toggle { node: parent, knob: parent, props: Some(props) };
        };
        let node = scene.add(parent, plain_box());
        let knob = scene.add(node, plain_box());
        scene.set_input(knob, Input { hit: Hit::None, ..Input::default() });
        let mut toggle = Toggle { node, knob, props: None };
        toggle.dress(scene, props);
        toggle
    }

    // Redraws the switch when its props change.
    pub fn set(&mut self, cx: &mut Cx, props: ToggleProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Returns the flipped value when the switch is pressed, never while disabled.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<bool> {
        let props = self.props.clone()?;
        (!props.disabled && activated(cx, self.node, event)).then_some(!props.checked)
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the track and moves the knob, springing it only when already laid out.
    fn dress(&mut self, scene: &mut Scene, props: ToggleProps) {
        let compact = props.compact;
        let (size, radius) = if compact { ((46.0, 26.0), RADIUS_TILE) } else { ((52.0, 28.0), RADIUS_UI) };
        let border = if compact && props.checked { white(0.3) } else { white(0.15) };
        let hovered = if props.disabled { border } else if compact { white(0.4) } else { white(0.3) };
        let rest = plate(black(0.3), Some((border, false)), radius);
        let hover = plate(black(0.3), Some((hovered, false)), radius);
        let press_scale = (!compact && !props.disabled).then_some(PRESS);
        let style = Style {
            size: (Dim::Px(size.0), Dim::Px(size.1)),
            align: Align::Center,
            padding: Edges::all(4.0),
            shrink: 0.0,
            ..flow()
        };
        let opacity = match (props.disabled, compact) {
            (false, _) => 1.0,
            (true, true) => 0.45,
            (true, false) => 0.5,
        };
        let name = name_of(&props.aria, "");
        let access = Access { checked: Some(props.checked), ..Access::new(Role::Toggle, &name) };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_style(self.node, style);
        scene.set_input(self.node, pressable(Focus::Stop, props.disabled));
        scene.set_states(self.node, lit(&rest, hover, press_scale));
        scene.set_access(self.node, access);
        scene.set(self.node, Property::Opacity, opacity);
        let was = self.props.as_ref().filter(|old| old.compact == compact).map(|old| old.checked);
        if was.is_none() {
            for (property, value) in [(Property::EdgeLeft, 0.0), (Property::EdgeRight, 0.0), (Property::OffsetX, 0.0)] {
                scene.set(self.knob, property, value);
            }
            scene.set(self.knob, Property::Opacity, 1.0);
        }
        if compact {
            let look = plate(white(1.0), None, RADIUS_SMALL);
            scene.set_content(self.knob, Content::Box(look));
            scene.set_style(self.knob, Style { size: (Dim::Px(20.0), Dim::Px(18.0)), shrink: 0.0, ..flow() });
            scene.set(self.knob, Property::OffsetX, if props.checked { COMPACT_TRAVEL } else { 0.0 });
            let opacity = if props.checked { 1.0 } else { 0.28 };
            match was {
                Some(_) => scene.animate(self.knob, &[(Property::Opacity, opacity)], assets::css(HOVER_MS)),
                None => scene.set(self.knob, Property::Opacity, opacity),
            }
        } else {
            let look = if props.checked {
                plate(white(1.0), None, RADIUS_KEY)
            } else {
                plate(white(0.1), Some((white(0.2), false)), RADIUS_KEY)
            };
            let inset = Edges::all(Dim::Px(4.0));
            scene.set_content(self.knob, Content::Box(look));
            scene.set_style(self.knob, Style { position: Position::Absolute, inset, ..Style::default() });
            let (left, right) = knob_edges(props.checked);
            let laid = scene.bounds(self.knob).is_some_and(|rect| rect.w > 0.0);
            match was {
                Some(old) if old != props.checked && laid => {
                    for (property, spring) in knob_springs(props.checked) {
                        let to = if property == Property::EdgeLeft { left } else { right };
                        scene.animate(self.knob, &[(property, to)], spring);
                    }
                }
                Some(_) if laid => {}
                _ => {
                    scene.set(self.knob, Property::EdgeLeft, left);
                    scene.set(self.knob, Property::EdgeRight, right);
                }
            }
        }
        self.props = Some(props);
    }
}

// ------------ Radio Group Keys ------------
// Arrow, Home and End for groups of radio-style buttons like the segmented controls: the arrows wrap around.

// Returns which option the arrow, Home or End key moves to, wrapping at both ends.
pub fn radio_group_key_target(vk: u16, index: usize, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    match vk {
        vk if vk == VK_LEFT || vk == VK_UP => Some((index % count + count - 1) % count),
        vk if vk == VK_RIGHT || vk == VK_DOWN => Some((index + 1) % count),
        vk if vk == VK_HOME => Some(0),
        vk if vk == VK_END => Some(count - 1),
        _ => None,
    }
}

// ------------ Segmented Control ------------
// A row of options with exactly one picked, its highlight sliding on the same two edge springs as the switch.
// Tab enters at the picked option and picks nothing, while the arrows move and pick.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SegmentProps {
    pub options: Vec<(String, String)>,
    pub value: String,
    pub width: Option<f32>,
    pub disabled: bool,
    pub aria: Option<String>,
    pub compact: bool,
}

struct Segment {
    node: NodeId,
    label: NodeId,
    rect: Option<Rect>,
    hovered: bool,
}

pub struct SegmentedControl {
    pub node: NodeId,
    segments: Vec<Segment>,
    highlight: Option<NodeId>,
    width: Option<f32>,
    edges: Option<(f32, f32)>,
    props: SegmentProps,
    inside: bool,
}

// Returns the highlight's left and right edges for an option's place in the group.
fn highlight_edges(option: Rect, group_width: f32) -> (f32, f32) {
    (option.x, option.x + option.w - group_width)
}

// Returns the highlight's edge springs, the edge it moves toward leading.
fn edge_springs(from: (f32, f32), to: (f32, f32)) -> [(Property, f32, Spring); 2] {
    if to.0 > from.0 {
        [(Property::EdgeRight, to.1, EDGE_LEAD), (Property::EdgeLeft, to.0, EDGE_TRAIL)]
    } else {
        [(Property::EdgeLeft, to.0, EDGE_LEAD), (Property::EdgeRight, to.1, EDGE_TRAIL)]
    }
}

// Returns an option's ink, fixed white when picked and brightening on hover otherwise.
fn segment_ink(active: bool) -> Ink {
    if active {
        Ink::fixed(white(1.0))
    } else {
        Ink { rest: white(0.7), hover: white(1.0) }
    }
}

// Widens a fixed width when the labels with their padding and gaps need more.
fn segmented_width(width: f32, labels: &[f32]) -> f32 {
    let gaps = 3.0 * labels.len().saturating_sub(1) as f32;
    let needed: f32 = labels.iter().map(|label| label.ceil() + 28.0).sum::<f32>() + 8.0 + gaps;
    width.max(needed)
}

// Returns the control's width, widened to fit its labels unless compact.
fn fitted_width(cx: &mut Cx, props: &SegmentProps) -> Option<f32> {
    let width = props.width?;
    if props.compact {
        return Some(width);
    }
    let labels: Vec<f32> = props
        .options
        .iter()
        .map(|(_, text)| Stage::of(cx.ui).measure(&label(text, super::sans(13.0, 500), white(1.0)), 1.0).width)
        .collect();
    Some(segmented_width(width, &labels))
}

impl SegmentedControl {
    // Plants the segmented control with an option for each label.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: SegmentProps) -> SegmentedControl {
        let width = fitted_width(cx, &props);
        let empty = |node, props| SegmentedControl {
            node,
            segments: Vec::new(),
            highlight: None,
            width: None,
            edges: None,
            props,
            inside: false,
        };
        let Some(scene) = cx.scene() else {
            return empty(parent, props);
        };
        let node = scene.add(parent, plain_box());
        scene.watch_size(node, true);
        let mut control = empty(node, SegmentProps::default());
        control.dress(scene, props, width);
        control
    }

    // Redraws the control when its props change.
    pub fn set(&mut self, cx: &mut Cx, props: SegmentProps) {
        if props == self.props {
            return;
        }
        let width = fitted_width(cx, &props);
        if let Some(scene) = cx.scene() {
            self.dress(scene, props, width);
        }
    }

    // Tracks sizes, hover, focus and keys, and returns the value of a newly picked option.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<String> {
        match event {
            Event::Sized { node, rect } => {
                if *node == self.node {
                    self.width = Some(rect.w);
                } else if let Some(segment) = self.segments.iter_mut().find(|segment| segment.node == *node) {
                    segment.rect = Some(*rect);
                }
                if let Some(scene) = cx.scene() {
                    self.aim(scene);
                }
                None
            }
            Event::Hover { node, on } => {
                let at = self.segments.iter().position(|segment| segment.node == *node)?;
                self.segments[at].hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene, at);
                }
                None
            }
            Event::Focus { node, keyboard } => {
                let at = node.and_then(|node| self.segments.iter().position(|segment| segment.node == node));
                let was_inside = std::mem::replace(&mut self.inside, at.is_some());
                let at = at.filter(|_| *keyboard && was_inside)?;
                self.pick(at, false)
            }
            Event::Key(key) if key.down && !self.props.disabled => {
                let scene = cx.scene()?;
                let focused = focus::focused(scene)?;
                let at = self.segments.iter().position(|segment| segment.node == focused)?;
                let next = radio_group_key_target(key.vk, at, self.segments.len())?;
                focus::focus(scene, Some(self.segments[next].node), true);
                None
            }
            _ => {
                let at = (0..self.segments.len()).find(|at| activated(cx, self.segments[*at].node, event))?;
                self.pick(at, true)
            }
        }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Returns the node of the picked option, if any.
    pub fn picked(&self) -> Option<NodeId> {
        self.active().and_then(|at| self.segments.get(at)).map(|segment| segment.node)
    }

    // Returns an option's value to pick, or nothing when disabled or already picked unless forced.
    fn pick(&self, at: usize, always: bool) -> Option<String> {
        let (value, _) = self.props.options.get(at)?;
        (!self.props.disabled && (always || *value != self.props.value)).then(|| value.clone())
    }

    // Returns the position of the picked option, if one matches the value.
    fn active(&self) -> Option<usize> {
        self.props.options.iter().position(|(value, _)| *value == self.props.value)
    }

    // Styles the group, rebuilding its options when the list or size changed.
    fn dress(&mut self, scene: &mut Scene, props: SegmentProps, width: Option<f32>) {
        let compact = props.compact;
        let rebuilt = props.options != self.props.options || compact != self.props.compact;
        let radius = if compact { RADIUS_TILE } else { RADIUS_UI };
        let style = Style {
            direction: Direction::Row,
            padding: Edges::all(4.0),
            gap: (if compact { 4.0 } else { 3.0 }, 0.0),
            size: (width.map_or(Dim::Auto, Dim::Px), Dim::Auto),
            min: (if compact { Dim::Px(0.0) } else { Dim::Auto }, Dim::Auto),
            ..flow()
        };
        let cursor = if props.disabled { Cursor::NotAllowed } else { Cursor::Default };
        let input = Input { focus: Focus::Group, cursor, disabled: props.disabled, ..Input::default() };
        scene.set_content(self.node, Content::Box(plate(black(0.3), Some((white(0.15), false)), radius)));
        scene.set_style(self.node, style);
        scene.set_input(self.node, input);
        scene.set_access(self.node, Access::new(Role::RadioGroup, &name_of(&props.aria, "")));
        scene.set(self.node, Property::Opacity, if props.disabled { 0.5 } else { 1.0 });
        if rebuilt {
            for segment in self.segments.drain(..) {
                scene.remove(segment.node);
            }
            if let Some(highlight) = self.highlight.take() {
                scene.remove(highlight);
            }
            self.edges = None;
            for _ in &props.options {
                let node = scene.add(self.node, plain_box());
                let label = scene.add(node, Content::Text(label("", super::sans(13.0, 500), white(1.0))));
                scene.watch_size(node, !compact);
                self.segments.push(Segment { node, label, rect: None, hovered: false });
            }
        }
        self.props = props;
        for at in 0..self.segments.len() {
            self.shade(scene, at);
        }
        self.aim(scene);
    }

    // Draws one option's box, label and spoken state for the compact or full look.
    fn shade(&self, scene: &mut Scene, at: usize) {
        let (Some(segment), Some((_, text))) = (self.segments.get(at), self.props.options.get(at)) else {
            return;
        };
        let props = &self.props;
        let active = self.active() == Some(at);
        let count = self.segments.len();
        let ink = segment_ink(active);
        let (rest, hover, style, font) = if props.compact {
            let fill = if active { white(0.1) } else { white(0.0) };
            let ring = active.then_some((white(0.2), false));
            let hover = if active { fill } else { white(0.06) };
            let style = Style {
                align: Align::Center,
                justify: Align::Center,
                padding: pad(10.0, 7.0),
                grow: 1.0,
                min: (Dim::Px(0.0), Dim::Auto),
                ..flow()
            };
            let font = super::sans(12.0, if active { 600 } else { 500 });
            (plate(fill, ring, RADIUS_SMALL), plate(hover, ring, RADIUS_SMALL), style, font)
        } else {
            let hover = if active || props.disabled { white(0.0) } else { white(0.07) };
            let filled = props.width.is_some();
            let style = Style {
                align: Align::Center,
                justify: Align::Center,
                padding: pad(14.0, 7.0),
                grow: if filled { 1.0 } else { 0.0 },
                basis: if filled { Dim::Pct(0.0) } else { Dim::Auto },
                ..flow()
            };
            (plate(white(0.0), None, RADIUS_KEY), plate(hover, None, RADIUS_KEY), style, super::sans(13.0, 500))
        };
        let mut look = label(text, font, ink.drawn(segment.hovered));
        if props.compact {
            (look.centered, look.trim) = (true, Trim::Ellipsis);
        } else {
            look.line_height = LineHeight::Times(1.0);
        }
        let position = Some((at + 1, count));
        let access = Access { checked: Some(active), position, ..Access::new(Role::Radio, text) };
        scene.set_content(segment.node, Content::Box(rest.clone()));
        scene.set_style(segment.node, style);
        scene.set_input(segment.node, pressable(Focus::Item, props.disabled));
        scene.set_states(segment.node, lit(&rest, hover, None));
        scene.set_access(segment.node, access);
        scene.set_content(segment.label, Content::Text(look));
        scene.set_style(segment.label, Style { min: (Dim::Px(0.0), Dim::Auto), shrink: 1.0, ..flow() });
        ink_to(scene, segment.label, ink, segment.hovered);
    }

    // Slides the highlight under the picked option, or removes it when nothing is picked.
    fn aim(&mut self, scene: &mut Scene) {
        if self.props.compact {
            return;
        }
        let target = self.active().and_then(|at| self.segments.get(at)?.rect).zip(self.width);
        let Some((rect, width)) = target else {
            if let Some(highlight) = self.highlight.take() {
                scene.remove(highlight);
            }
            self.edges = None;
            return;
        };
        let to = highlight_edges(rect, width);
        match (self.highlight, self.edges) {
            (Some(highlight), Some(from)) if from != to => {
                for (property, value, spring) in edge_springs(from, to) {
                    scene.animate(highlight, &[(property, value)], spring);
                }
            }
            (Some(_), _) => {}
            (None, _) => {
                let look = plate(white(0.1), Some((white(0.2), false)), RADIUS_KEY);
                let highlight = scene.insert(self.node, 0, Content::Box(look));
                let inset = Edges { top: Dim::Px(4.0), right: Dim::Px(0.0), bottom: Dim::Px(4.0), left: Dim::Px(0.0) };
                scene.set_style(highlight, Style { position: Position::Absolute, inset, ..Style::default() });
                scene.set_input(highlight, Input { hit: Hit::None, ..Input::default() });
                scene.set(highlight, Property::EdgeLeft, to.0);
                scene.set(highlight, Property::EdgeRight, to.1);
                self.highlight = Some(highlight);
            }
        }
        self.edges = Some(to);
    }
}

// ------------ Slider ------------
// A slider with labelled tick marks and a live value: drag it or use the keyboard, and a dragged value is only saved
// when you let go. The overlay uses the compact one: a thin bar with no knob, value or ticks.

const WIDTH: f32 = 220.0;
const TRACK: f32 = 6.0;
const KNOB: f32 = 16.0;
const BAR: f32 = 4.0;
const BAR_RADIUS: f32 = 2.0;
const REACH: f32 = 8.0;
const GAP: f32 = 8.0;
const PAGE_STEPS: f32 = 5.0;
const LENS_SCALE: f32 = 1.75;
const PRESS_SCALE: f32 = 1.15;
const KNOB_SHADOW: Shadow = Shadow { dx: 0.0, dy: 1.0, blur: 4.0, spread: 0.0, color: black(0.4), inset: false };

// ------------ Values ------------
// A value is clamped to the range and snapped to the step (rounding halves up, as the web's `Math.round`), a pointer
// place picks the value at that share of the track, and the keys step by one or five steps or jump to an end.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SliderProps {
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub value: f32,
    pub unit: String,
    pub ticks: Vec<String>,
    pub disabled: bool,
    pub aria: Option<String>,
    pub compact: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SliderOut {
    Draft(Option<f32>),
    Commit(f32),
}

// Keeps a value inside the slider's range.
fn clamp(props: &SliderProps, value: f32) -> f32 {
    value.max(props.min).min(props.max)
}

// Clamps a value and snaps it to the nearest step, rounding halves up, or only clamps with no step.
fn snap(props: &SliderProps, value: f32) -> f32 {
    let clamped = clamp(props, value);
    if !(props.step > 0.0) {
        return clamped;
    }
    clamp(props, (clamped / props.step + 0.5).floor() * props.step)
}

// Returns the snapped value at the given share of the track.
fn at_share(props: &SliderProps, share: f32) -> f32 {
    snap(props, props.min + share * (props.max - props.min))
}

// Returns how far along the range a value sits as a percentage, or zero for an empty range.
fn percent(props: &SliderProps, shown: f32) -> f32 {
    if props.max == props.min {
        return 0.0;
    }
    (clamp(props, shown) - props.min) / (props.max - props.min) * 100.0
}

// Returns the value an arrow, page, Home or End key moves to, or nothing for any other key.
fn stepped(props: &SliderProps, vk: u16) -> Option<f32> {
    let (value, step) = (props.value, props.step);
    let to = match vk {
        vk if vk == VK_RIGHT || vk == VK_UP => snap(props, value + step),
        vk if vk == VK_LEFT || vk == VK_DOWN => snap(props, value - step),
        vk if vk == VK_PRIOR => snap(props, value + step * PAGE_STEPS),
        vk if vk == VK_NEXT => snap(props, value - step * PAGE_STEPS),
        vk if vk == VK_HOME => props.min,
        vk if vk == VK_END => props.max,
        _ => return None,
    };
    Some(to)
}

// Returns the knob's scale: large as a lens, swollen on a press unless motion is reduced, else normal.
fn knob_scale(lens: bool, pressed: bool, still: bool) -> f32 {
    if lens {
        LENS_SCALE
    } else if pressed && !still {
        PRESS_SCALE
    } else {
        1.0
    }
}

// Turns a value into the shortest number that reads the same, so 0.1 does not show as 0.100000001.
fn shown_number(value: f32) -> f64 {
    value.to_string().parse().unwrap_or(f64::from(value))
}

// ------------ The Widget ------------
// The full slider is a 220 px column: the value above, the track with its fill and knob, and tick labels below.
// While dragged the knob turns into a lens over the track, and a drag ending where it began gives no commit.

struct Knob {
    node: NodeId,
    body: NodeId,
    lens: Option<NodeId>,
}

pub struct Slider {
    pub node: NodeId,
    parts: Vec<NodeId>,
    track: NodeId,
    fill: NodeId,
    value_text: Option<NodeId>,
    ticks: Option<NodeId>,
    knob: Option<Knob>,
    props: Option<SliderProps>,
    draft: Option<f32>,
    pressed: bool,
    lensed: bool,
    scale: f32,
}

impl Slider {
    // Plants the slider in its full or compact form and draws it at the given value.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: SliderProps) -> Slider {
        let Some(scene) = cx.scene() else {
            return Slider { props: Some(props), ..Slider::empty(parent) };
        };
        let node = scene.add(parent, plain_box());
        let mut slider = Slider::empty(node);
        slider.build(scene, props.compact);
        slider.dress(scene, props);
        slider
    }

    // Applies new props, rebuilding the nodes when the form switches between full and compact.
    pub fn set(&mut self, cx: &mut Cx, props: SliderProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        if self.props.as_ref().is_some_and(|old| old.compact != props.compact) {
            self.clear(scene);
            self.build(scene, props.compact);
        }
        self.dress(scene, props);
    }

    // Handles drags, keys and screen reader actions, giving a draft while dragging or a committed value.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<SliderOut> {
        let props = self.props.clone()?;
        let knob = self.knob.as_ref().map(|knob| knob.body);
        match event {
            Event::Drag { node, phase, x, y } if *node == self.track || Some(*node) == knob => match phase {
                Phase::Start if !props.disabled => {
                    let share = self.share(cx, *x)?;
                    self.pressed = self.on_knob(cx, &props, *x, *y);
                    self.draft_to(cx, at_share(&props, share))
                }
                Phase::Move if self.draft.is_some() => {
                    let share = self.share(cx, *x)?;
                    self.draft_to(cx, at_share(&props, share))
                }
                Phase::End | Phase::Cancel => self.finish(cx),
                _ => None,
            },
            Event::Key(key) if key.down && !props.disabled && self.draft.is_none() => {
                let track = self.track;
                let focused = cx.scene().and_then(|scene| focus::focused(scene));
                let to = stepped(&props, key.vk).filter(|_| focused == Some(track))?;
                (to != props.value).then_some(SliderOut::Commit(to))
            }
            Event::Access { node, action } if *node == self.track && !props.disabled => {
                let to = match action {
                    Action::Increment => snap(&props, props.value + props.step),
                    Action::Decrement => snap(&props, props.value - props.step),
                    Action::SetValue(value) => snap(&props, *value as f32),
                    _ => return None,
                };
                (to != props.value).then_some(SliderOut::Commit(to))
            }
            _ => None,
        }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Returns a slider with no parts, every node pointing at the given one.
    fn empty(node: NodeId) -> Slider {
        Slider {
            node,
            parts: Vec::new(),
            track: node,
            fill: node,
            value_text: None,
            ticks: None,
            knob: None,
            props: None,
            draft: None,
            pressed: false,
            lensed: false,
            scale: 1.0,
        }
    }

    // Returns the share of the track under a pointer position, or nothing when the track has no width.
    fn share(&mut self, cx: &mut Cx, x: f32) -> Option<f32> {
        let track = self.track;
        let rect = cx.scene()?.bounds(track).filter(|rect| rect.w > 0.0)?;
        Some((x - rect.x) / rect.w)
    }

    // Tells whether a pointer position lies on the knob.
    fn on_knob(&mut self, cx: &mut Cx, props: &SliderProps, x: f32, y: f32) -> bool {
        let track = self.track;
        if self.knob.is_none() {
            return false;
        }
        let Some(rect) = cx.scene().and_then(|scene| scene.bounds(track)) else {
            return false;
        };
        let centre = (rect.x + percent(props, props.value) / 100.0 * rect.w, rect.y + rect.h / 2.0);
        (x - centre.0).abs() <= KNOB / 2.0 && (y - centre.1).abs() <= KNOB / 2.0
    }

    // Moves the draft to a new value and redraws, giving nothing when it did not change.
    fn draft_to(&mut self, cx: &mut Cx, next: f32) -> Option<SliderOut> {
        if self.draft == Some(next) {
            return None;
        }
        self.draft = Some(next);
        self.redraw(cx);
        Some(SliderOut::Draft(Some(next)))
    }

    // Ends a drag, committing the draft when it differs from the saved value.
    fn finish(&mut self, cx: &mut Cx) -> Option<SliderOut> {
        self.pressed = false;
        let next = self.draft.take();
        self.redraw(cx);
        let value = self.props.as_ref().map(|props| props.value)?;
        Some(if next? != value { SliderOut::Commit(next?) } else { SliderOut::Draft(None) })
    }

    // Redraws the slider from its current props.
    fn redraw(&mut self, cx: &mut Cx) {
        let props = self.props.clone();
        if let (Some(scene), Some(props)) = (cx.scene(), props) {
            self.dress(scene, props);
        }
    }

    // ------------ Building ------------
    // The nodes of each form, planted once; a change of form clears them and plants the other.

    // Plants the nodes of the full or compact form.
    fn build(&mut self, scene: &mut Scene, compact: bool) {
        if compact {
            let bar = scene.add(self.node, Content::Box(plate(white(0.12), None, BAR_RADIUS)));
            scene.set_style(bar, Style { size: (Dim::Auto, Dim::Px(BAR)), ..flow() });
            self.fill = scene.add(bar, Content::Box(plate(white(1.0), None, BAR_RADIUS)));
            self.parts.push(bar);
            return;
        }
        let value_text = scene.add(self.node, Content::Text(label("", super::sans(12.5, 500), white(0.85))));
        let margin = Edges { bottom: Dim::Px(GAP), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(value_text, Style { margin, align_self: Some(Align::End), ..flow() });
        self.track = scene.add(self.node, plain_box());
        self.fill = scene.add(self.track, plain_box());
        let node = scene.add(self.track, Content::Group);
        let body_look =
            BoxLook { shadows: vec![KNOB_SHADOW], ..plate(white(1.0), Some((white(0.3), false)), KNOB / 2.0) };
        let body = scene.add(node, Content::Box(body_look));
        scene.set_style(body, filled());
        scene.set_input(body, Input { hit: Hit::Box, drag: true, ..Input::default() });
        self.parts.extend([value_text, self.track]);
        (self.value_text, self.knob) = (Some(value_text), Some(Knob { node, body, lens: None }));
    }

    // Removes every planted part, keeping only the props, so the other form can be built.
    fn clear(&mut self, scene: &mut Scene) {
        for part in self.parts.drain(..).chain(self.ticks.take()) {
            scene.remove(part);
        }
        let props = self.props.take();
        *self = Slider { props, ..Slider::empty(self.node) };
    }

    // ------------ Dressing ------------
    // The value as drawn (the draft while dragging), the track's input and reading for screen readers, the fill and
    // knob at the value's share, the tick labels, and the knob's lens and scale.

    // Draws the shown value, the track's input and screen reader reading, and the fill at its share.
    fn dress(&mut self, scene: &mut Scene, props: SliderProps) {
        let shown = self.draft.unwrap_or(props.value);
        let pct = percent(&props, shown);
        let text = if props.compact {
            shown_number(shown).to_string()
        } else {
            let vars = [("value", Arg::Number(shown_number(shown))), ("unit", Arg::Text(props.unit.clone()))];
            tv("ui.slider.value", &vars)
        };
        let reading = Value::Number {
            now: shown_number(shown),
            min: shown_number(props.min),
            max: shown_number(props.max),
            step: shown_number(props.step),
        };
        let name = props.aria.clone().unwrap_or_default();
        let access =
            Access { value: Some(reading), description: Some(text.clone()), ..Access::new(Role::Slider, &name) };
        let cursor = if props.compact && props.disabled { Cursor::NotAllowed } else { Cursor::Pointer };
        let focus = if props.disabled { Focus::None } else { Focus::Stop };
        let input = Input { hit: Hit::Box, focus, cursor, disabled: props.disabled, drag: true, ..Input::default() };
        scene.set_input(self.track, input);
        scene.set_access(self.track, access);
        let inset = Edges { top: Dim::Px(0.0), right: Dim::Auto, bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
        let fill = Style { position: Position::Absolute, inset, size: (Dim::Pct(pct), Dim::Auto), ..Style::default() };
        scene.set_style(self.fill, fill);
        if props.compact {
            let margin =
                Edges { top: Dim::Px(-REACH), right: Dim::Px(0.0), bottom: Dim::Px(-REACH), left: Dim::Px(0.0) };
            let padding = Edges { top: REACH, right: 0.0, bottom: REACH, left: 0.0 };
            scene.set_style(self.node, Style { direction: Direction::Column, margin, padding, ..flow() });
            scene.set(self.node, Property::Opacity, if props.disabled { 0.4 } else { 1.0 });
        } else {
            self.dress_full(scene, &props, pct, &text);
        }
        self.props = Some(props);
    }

    // Draws the full form's value text, track, fill, tick labels and knob.
    fn dress_full(&mut self, scene: &mut Scene, props: &SliderProps, pct: f32, text: &str) {
        let column = Style { direction: Direction::Column, size: (Dim::Px(WIDTH), Dim::Auto), shrink: 0.0, ..flow() };
        scene.set_style(self.node, column);
        if let Some(value_text) = self.value_text {
            let look = label(text, super::sans(12.5, 500), white(0.85));
            scene.set_content(value_text, Content::Text(peebify_ui::text::TextLook { tabular: true, ..look }));
        }
        scene.set_content(self.track, Content::Box(BoxLook { radius: pill(TRACK), ..super::progress_track() }));
        scene.set_style(self.track, Style { size: (Dim::Auto, Dim::Px(TRACK)), ..flow() });
        let fill = BoxLook { fill: super::progress_fill(), radius: pill(TRACK), ..BoxLook::default() };
        scene.set_content(self.fill, Content::Box(fill));
        if self.ticks.is_none() || self.props.as_ref().is_none_or(|old| old.ticks != props.ticks) {
            self.dress_ticks(scene, &props.ticks);
        }
        self.dress_knob(scene, pct);
    }

    // Replaces the row of tick labels under the track.
    fn dress_ticks(&mut self, scene: &mut Scene, ticks: &[String]) {
        if let Some(old) = self.ticks.take() {
            scene.remove(old);
        }
        let row = scene.add(self.node, plain_box());
        let margin = Edges { top: Dim::Px(GAP), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(row, Style { direction: Direction::Row, justify: Align::Between, margin, ..flow() });
        for tick in ticks {
            let text = scene.add(row, Content::Text(label(tick, super::sans(11.0, 400), white(0.55))));
            scene.set_style(text, flow());
        }
        self.ticks = Some(row);
    }

    // Places the knob at its share and fades it into a lens while dragging, scaling it on the spring.
    fn dress_knob(&mut self, scene: &mut Scene, pct: f32) {
        let Some(knob) = self.knob.as_mut() else {
            return;
        };
        let half = KNOB / 2.0;
        let inset = Edges { top: Dim::Pct(50.0), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Pct(pct) };
        let margin = Edges { top: Dim::Px(-half), right: Dim::Px(0.0), bottom: Dim::Px(0.0), left: Dim::Px(-half) };
        let size = (Dim::Px(KNOB), Dim::Px(KNOB));
        scene.set_style(knob.node, Style { position: Position::Absolute, inset, margin, size, ..Style::default() });
        let look = GlassLook { radius: Corners::all(half), ..super::glass(Recipe::Lens) };
        match knob.lens {
            None => {
                let lens = scene.add(knob.node, Content::Glass(look));
                scene.set_style(lens, filled());
                scene.set(lens, Property::Opacity, 0.0);
                knob.lens = Some(lens);
                self.lensed = false;
            }
            Some(lens) => scene.set_content(lens, Content::Glass(look)),
        }
        let lens = self.draft.is_some() && knob.lens.is_some();
        if lens != self.lensed {
            let fade = assets::css(HOVER_MS);
            scene.animate(knob.body, &[(Property::Opacity, if lens { 0.0 } else { 1.0 })], fade);
            if let Some(glass) = knob.lens {
                scene.animate(glass, &[(Property::Opacity, if lens { 1.0 } else { 0.0 })], fade);
            }
            self.lensed = lens;
        }
        let scale = knob_scale(lens, self.pressed, reduced());
        if scale != self.scale {
            scene.animate(knob.node, &[(Property::Scale, scale)], SPRING_JELLY);
            self.scale = scale;
        }
    }
}

// Returns a style that fills its parent from edge to edge.
fn filled() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

// ------------ Search Field ------------
// A search box with a magnifier and a clear button. Escape clears what you typed.

const SEARCH_ROOM: f32 = 36.0;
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
    let padding = Edges {
        top: TEXT_INPUT.pad.1 + 1.0,
        right: SEARCH_ROOM + 1.0,
        bottom: TEXT_INPUT.pad.1 + 1.0,
        left: SEARCH_ROOM + 1.0,
    };
    Style { direction: Direction::Row, padding, grow: 1.0, min: (Dim::Px(min_width), Dim::Auto), ..flow() }
}

// Returns the text field's look with the shared input's text, caret and the given placeholder.
fn field_look(props: &SearchProps) -> FieldLook {
    let mut text = label("", super::sans(TEXT_INPUT.size, 400), TEXT_INPUT.text);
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

// ------------ Panels ------------
// The building blocks of settings-style pages, shared with the overlay: the progress bar and its sheen, the setting
// card, the boxes and headings that group them, and the loading pulse and spinner.

const SLIVER: f32 = 1.5;
const WIDTH_MS: u32 = 150;
const COMPACT_RADIUS: f32 = 3.0;
const MEASURE: f32 = 56.0;

// ------------ Progress Bar ------------
// The plain progress bar: once started it always shows a sliver, and its fill grows over 150 ms.
// The overlay's compact bar is plain white on a faint track and jumps instead.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BarSize {
    Sm,
    #[default]
    Md,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProgressProps {
    pub value: f32,
    pub size: BarSize,
    pub aria: Option<String>,
    pub compact: bool,
}

// Returns the fill's shown width in percent, at least a sliver once started unless compact, at most full.
pub fn shown_width(value: f32, compact: bool) -> f32 {
    if value.is_nan() || value <= 0.0 {
        return 0.0;
    }
    value.max(if compact { 0.0 } else { SLIVER }).min(100.0)
}

// Returns where the fill's right edge starts so a width change grows from the old end.
fn reach(from: f32, to: f32, track: f32, moving: f32) -> f32 {
    (from - to) / 100.0 * track + moving
}

pub struct ProgressBar {
    pub node: NodeId,
    fill: NodeId,
    props: ProgressProps,
    track: Option<f32>,
}

impl ProgressBar {
    // Plants the progress bar with its track and fill.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: ProgressProps) -> ProgressBar {
        let Some(scene) = cx.scene() else {
            return ProgressBar { node: parent, fill: parent, props, track: None };
        };
        let node = scene.add(parent, plain_box());
        let fill = scene.add(node, plain_box());
        scene.set_input(fill, Input { hit: Hit::None, ..Input::default() });
        let mut bar = ProgressBar { node, fill, props, track: None };
        bar.dress(scene);
        bar
    }

    // Takes new props and grows the fill from its old width over 150 ms, jumping when compact or restyled.
    pub fn set(&mut self, cx: &mut Cx, props: ProgressProps) {
        if props == self.props {
            return;
        }
        let now = cx.now;
        let Some(scene) = cx.scene() else {
            return;
        };
        let compact = props.compact;
        let (from, to) = (shown_width(self.props.value, compact), shown_width(props.value, compact));
        let restyled = (props.size, props.compact) != (self.props.size, self.props.compact);
        self.props = props;
        self.dress(scene);
        match self.track {
            Some(track) if !compact && !restyled && from != to => {
                let moving = scene.value(self.fill, Property::EdgeRight, now);
                scene.set(self.fill, Property::EdgeRight, reach(from, to, track, moving));
                scene.animate(self.fill, &[(Property::EdgeRight, 0.0)], assets::css_curve(LINEAR, WIDTH_MS));
            }
            _ if restyled => scene.set(self.fill, Property::EdgeRight, 0.0),
            _ => {}
        }
    }

    // Records the track's width when it is laid out, telling whether the event was the bar's.
    pub fn event(&mut self, _cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Sized { node, rect } if *node == self.node => {
                self.track = Some(rect.w);
                true
            }
            _ => false,
        }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the track and fill for the bar's size, value and compact look, with its progress role.
    fn dress(&mut self, scene: &mut Scene) {
        let props = &self.props;
        let height = if props.size == BarSize::Sm { 4.0 } else { 6.0 };
        let radius = if props.compact { COMPACT_RADIUS } else { height / 2.0 };
        let (track, fill) = if props.compact {
            (plate(white(0.08), None, radius), plate(white(0.85), None, radius))
        } else {
            let fill = BoxLook { fill: super::progress_fill(), radius: Corners::all(radius), ..BoxLook::default() };
            (BoxLook { radius: Corners::all(radius), ..super::progress_track() }, fill)
        };
        let value = Value::Number { now: f64::from(props.value.round()), min: 0.0, max: 100.0, step: 1.0 };
        let name = props.aria.clone().unwrap_or_default();
        let inset = Edges { top: Dim::Px(0.0), right: Dim::Auto, bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
        let width = Dim::Pct(shown_width(props.value, props.compact));
        scene.set_content(self.node, Content::Box(track));
        scene.set_style(self.node, Style { size: (Dim::Auto, Dim::Px(height)), ..flow() });
        scene.set_clip(self.node, Clip::Rounded(Corners::all(radius)));
        scene.set_access(self.node, Access { value: Some(value), ..Access::new(Role::ProgressBar, &name) });
        scene.watch_size(self.node, !props.compact);
        scene.set_content(self.fill, Content::Box(fill));
        let style = Style { position: Position::Absolute, inset, size: (width, Dim::Auto), ..Style::default() };
        scene.set_style(self.fill, style);
    }
}

// ------------ Shimmer ------------
// The sheen over a working progress fill sweeps one fill-width past each side every 1.6 s.
// A width change re-aims it at the end of its lap, where the band is out of sight; reduced motion plants none.

// Returns how long until the current sheen lap ends.
fn until_lap_ends(elapsed: Duration, lap: Duration) -> Duration {
    let lap = lap.as_millis().max(1);
    Duration::from_millis((lap - elapsed.as_millis() % lap) as u64)
}

pub struct Shimmer {
    node: Option<NodeId>,
    width: f32,
    began: Option<Instant>,
    wait: Option<u32>,
}

impl Shimmer {
    // Plants the sheen over a progress fill, or nothing under reduced motion.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Shimmer {
        let scene = if reduced() { None } else { cx.scene() };
        let node = scene.map(|scene| {
            let node = scene.add(parent, Content::Box(BoxLook { fill: super::shimmer(), ..BoxLook::default() }));
            let style = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
            scene.set_style(node, style);
            scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
            scene.watch_size(node, true);
            node
        });
        Shimmer { node, width: 0.0, began: None, wait: None }
    }

    // Starts the sweep on first layout and re-aims it at the lap's end when the fill's width changes.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Some(node) = self.node else {
            return false;
        };
        match event {
            Event::Sized { node: sized, rect } if *sized == node => {
                if rect.w != self.width {
                    self.width = rect.w;
                    match self.began {
                        None => self.sweep(cx),
                        Some(began) if self.wait.is_none() => {
                            let lap = Duration::from_millis(u64::from(assets::shimmer(rect.w).timed.ms));
                            let left = until_lap_ends(cx.now.saturating_duration_since(began), lap);
                            self.wait = Some(cx.timer(left));
                        }
                        Some(_) => {}
                    }
                }
                true
            }
            Event::Timer(id) if self.wait == Some(*id) => {
                self.wait = None;
                self.sweep(cx);
                true
            }
            _ => false,
        }
    }

    // Removes the sheen.
    pub fn remove(self, cx: &mut Cx) {
        if let (Some(node), Some(scene)) = (self.node, cx.scene()) {
            scene.remove(node);
        }
    }

    // Starts the sheen's repeating sweep across the current width.
    fn sweep(&mut self, cx: &mut Cx) {
        let (Some(node), now) = (self.node, cx.now) else {
            return;
        };
        let lap = assets::shimmer(self.width);
        if let Some(scene) = cx.scene() {
            scene.repeat(node, lap.property, lap.from, lap.to, lap.timed, lap.alternate);
        }
        self.began = Some(now);
    }
}

// ------------ Setting Card ------------
// One settings row: icon tile, title, badge and description on the left, the control on the right.
// Rows can be dimmed, red for danger or nested under the row above; descriptions stop at 56 figures wide.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CardProps {
    pub title: String,
    pub description: Option<String>,
    pub icon: Option<Icon>,
    pub disabled: bool,
    pub danger: bool,
    pub nested: bool,
    pub compact: bool,
}

pub struct SettingCard {
    pub node: NodeId,
    pub badge: NodeId,
    pub detail: NodeId,
    pub control: NodeId,
    left: NodeId,
    tile: Option<NodeId>,
    column: NodeId,
    title: NodeId,
    description: Option<NodeId>,
    props: Option<CardProps>,
}

// Returns a setting row's padding, indented to line up under the text when nested.
fn card_padding(nested: bool, compact: bool) -> Edges<f32> {
    match (compact, nested) {
        (true, _) => Edges { top: 13.0, right: 16.0, bottom: 13.0, left: 16.0 },
        (false, true) => Edges { top: 16.0, right: 20.0, bottom: 16.0, left: 68.0 },
        (false, false) => Edges { top: 16.0, right: 20.0, bottom: 16.0, left: 20.0 },
    }
}

impl SettingCard {
    // Plants a setting row with its title, badge, detail and control slots.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: CardProps) -> SettingCard {
        let measure = measure_of(cx, props.compact);
        let Some(scene) = cx.scene() else {
            let gone = |slot| SettingCard {
                node: slot,
                badge: slot,
                detail: slot,
                control: slot,
                left: slot,
                tile: None,
                column: slot,
                title: slot,
                description: None,
                props: None,
            };
            return gone(parent);
        };
        let node = scene.add(parent, plain_box());
        let left = scene.add(node, Content::Group);
        let column = scene.add(left, Content::Group);
        let heading = scene.add(column, Content::Group);
        let title = scene.add(heading, plain_text());
        let badge = scene.add(heading, Content::Group);
        let detail = scene.add(column, Content::Group);
        let control = scene.add(node, Content::Group);
        let row = |gap: f32| Style { align: Align::Center, gap: (gap, 0.0), ..flow() };
        scene.set_style(left, Style { min: (Dim::Px(0.0), Dim::Auto), ..row(12.0) });
        let stack = Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() };
        scene.set_style(column, stack);
        scene.set_style(heading, row(8.0));
        scene.set_style(title, flow());
        scene.set_style(badge, row(8.0));
        scene.set_style(detail, Style { direction: Direction::Column, ..flow() });
        scene.set_style(control, Style { shrink: 0.0, ..row(8.0) });
        let mut card = SettingCard {
            node,
            badge,
            detail,
            control,
            left,
            tile: None,
            column,
            title,
            description: None,
            props: None,
        };
        card.dress(scene, props, measure);
        card
    }

    // Dresses the row again when its props changed.
    pub fn set(&mut self, cx: &mut Cx, props: CardProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        let measure = measure_of(cx, props.compact);
        if let Some(scene) = cx.scene() {
            self.dress(scene, props, measure);
        }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the row's fill, title, icon tile and description for its props, dimmed and inert while disabled.
    fn dress(&mut self, scene: &mut Scene, props: CardProps, measure: f32) {
        let fill = if props.nested && !props.compact { black(0.12) } else { white(0.0) };
        let style = Style {
            align: Align::Center,
            justify: Align::Between,
            gap: (16.0, 0.0),
            padding: card_padding(props.nested, props.compact),
            ..flow()
        };
        let access = Access { hidden: props.disabled, ..Access::new(Role::Group, "") };
        scene.set_content(self.node, Content::Box(plate(fill, None, 0.0)));
        scene.set_style(self.node, style);
        scene.set_input(self.node, Input { disabled: props.disabled, ..Input::default() });
        scene.set_access(self.node, access);
        scene.set(self.node, Property::Opacity, if props.disabled { 0.5 } else { 1.0 });
        let tint = if props.danger { DANGER_SOFT } else { white(1.0) };
        let size = if props.compact { 12.5 } else { 14.0 };
        let mut title = label(&props.title, super::sans(size, 500), tint);
        title.wrap = Some(ROOM);
        scene.set_content(self.title, Content::Text(title));
        let tiled = |card: &CardProps| card.icon.filter(|_| !card.nested).map(|icon| (icon, card.danger));
        let wanted = tiled(&props);
        if self.props.as_ref().map(tiled) != Some(wanted) {
            if let Some(tile) = self.tile.take() {
                scene.remove(tile);
            }
            self.tile = wanted.map(|(icon, danger)| {
                let tile = scene.insert(self.left, 0, Content::Box(plate(white(0.05), None, RADIUS_TILE)));
                let (side, middle) = ((Dim::Px(36.0), Dim::Px(36.0)), Align::Center);
                scene.set_style(tile, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
                plant_icon(scene, tile, icon, if danger { DANGER_SOFT } else { white(0.7) });
                tile
            });
        }
        match (&props.description, self.description) {
            (Some(text), at) => {
                let node = at.unwrap_or_else(|| scene.insert(self.column, 1, plain_text()));
                let (size, leading, gap) = if props.compact {
                    (11.5, LineHeight::Times(1.45), 3.0)
                } else {
                    (12.5, super::LEADING_SNUG, 4.0)
                };
                let room = MEASURE * measure;
                let mut look = label(text, super::sans(size, 400), white(0.55));
                (look.line_height, look.wrap, look.break_anywhere) = (leading, Some(room), !props.compact);
                let margin = Edges { top: Dim::Px(gap), ..Edges::all(Dim::Px(0.0)) };
                scene.set_content(node, Content::Text(look));
                scene.set_style(node, Style { margin, max: (Dim::Px(room), Dim::Auto), ..flow() });
                self.description = Some(node);
            }
            (None, Some(node)) => {
                scene.remove(node);
                self.description = None;
            }
            (None, None) => {}
        }
        self.props = Some(props);
    }
}

// Returns the width of one figure in the description font, used to cap its line length.
fn measure_of(cx: &mut Cx, compact: bool) -> f32 {
    let size = if compact { 11.5 } else { 12.5 };
    Stage::of(cx.ui).measure(&label("0", super::sans(size, 400), white(1.0)), 1.0).width.max(1.0)
}

// ------------ Settings Group ------------
// The boxes and headings that group settings together. The overlay uses the compact ones: a slightly squarer, fainter
// box and a smaller heading.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BoxProps {
    pub compact: bool,
}

// Returns the group box look, fainter and squarer when compact.
fn group_look(props: BoxProps) -> BoxLook {
    let fill = if props.compact { white(0.045) } else { white(0.05) };
    let radius = if props.compact { 10.0 } else { RADIUS_UI };
    let border = Some(hairline(white(0.08)));
    BoxLook { fill: Fill::Solid(fill), border, radius: Corners::all(radius), shadows: Vec::new() }
}

pub struct GroupBox {
    pub node: NodeId,
    props: BoxProps,
}

impl GroupBox {
    // Plants a group box that clips its rows to its rounded corners.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: BoxProps) -> GroupBox {
        let Some(scene) = cx.scene() else {
            return GroupBox { node: parent, props };
        };
        let node = scene.add(parent, plain_box());
        scene.set_style(node, Style { direction: Direction::Column, padding: Edges::all(1.0), ..flow() });
        let group = GroupBox { node, props };
        group.dress(scene);
        group
    }

    // Dresses the box again when its props changed.
    pub fn set(&mut self, cx: &mut Cx, props: BoxProps) {
        if props == self.props {
            return;
        }
        self.props = props;
        if let Some(scene) = cx.scene() {
            self.dress(scene);
        }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Sets the box look and its rounded clip.
    fn dress(&self, scene: &mut Scene) {
        let look = group_look(self.props);
        scene.set_clip(self.node, Clip::Rounded(look.radius));
        scene.set_content(self.node, Content::Box(look));
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LabelProps {
    pub label: String,
    pub hint: Option<String>,
    pub compact: bool,
}

pub struct GroupLabel {
    pub node: NodeId,
    text: NodeId,
    hint: Option<NodeId>,
    props: Option<LabelProps>,
}

impl GroupLabel {
    // Plants a group heading.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: LabelProps) -> GroupLabel {
        let Some(scene) = cx.scene() else {
            return GroupLabel { node: parent, text: parent, hint: None, props: None };
        };
        let node = scene.add(parent, Content::Group);
        let text = scene.add(node, plain_text());
        scene.set_style(text, flow());
        let mut heading = GroupLabel { node, text, hint: None, props: None };
        heading.dress(scene, props);
        heading
    }

    // Dresses the heading again when its props changed.
    pub fn set(&mut self, cx: &mut Cx, props: LabelProps) {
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

    // Draws the uppercase heading and its hint, leaving the hint out when compact.
    fn dress(&mut self, scene: &mut Scene, props: LabelProps) {
        let (size, weight, tracking) = if props.compact { (11.0, 400, 0.08) } else { (12.0, 600, 0.07) };
        let mut look = label(&props.label, super::sans(size, weight), white(0.55));
        (look.upper, look.tracking_em) = (true, tracking);
        let style = if props.compact {
            flow()
        } else {
            let margin = Edges { bottom: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
            let padding = Edges { left: 4.0, right: 4.0, ..Edges::all(0.0) };
            Style { align: Align::Center, margin, padding, ..flow() }
        };
        scene.set_style(self.node, style);
        scene.set_content(self.text, Content::Text(look));
        match (props.hint.as_ref().filter(|_| !props.compact), self.hint) {
            (Some(hint), at) => {
                let node = at.unwrap_or_else(|| scene.add(self.node, plain_text()));
                let margin = Edges { left: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_content(node, Content::Text(label(hint, super::sans(12.0, 400), white(0.55))));
                scene.set_style(node, Style { margin, ..flow() });
                self.hint = Some(node);
            }
            (None, Some(node)) => {
                scene.remove(node);
                self.hint = None;
            }
            (None, None) => {}
        }
        self.props = Some(props);
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GroupProps {
    pub label: Option<String>,
    pub hint: Option<String>,
}

pub struct SettingsGroup {
    pub node: NodeId,
    pub body: GroupBox,
    heading: Option<GroupLabel>,
    props: GroupProps,
}

impl SettingsGroup {
    // Plants a settings group with its box and an optional heading.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: GroupProps) -> SettingsGroup {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, ..flow() });
                node
            }
            None => parent,
        };
        let body = GroupBox::plant(cx, node, BoxProps::default());
        let mut group = SettingsGroup { node, body, heading: None, props: GroupProps::default() };
        group.set(cx, props);
        group
    }

    // Adds, updates or removes the group's heading when its props changed.
    pub fn set(&mut self, cx: &mut Cx, props: GroupProps) {
        if props == self.props {
            return;
        }
        self.body.set(cx, BoxProps::default());
        let wanted = props.label.clone().map(|label| LabelProps { label, hint: props.hint.clone(), compact: false });
        match (wanted, self.heading.as_mut()) {
            (Some(wanted), Some(heading)) => heading.set(cx, wanted),
            (Some(wanted), None) => {
                let heading = GroupLabel::plant(cx, self.node, wanted);
                if let Some(scene) = cx.scene() {
                    scene.reorder(heading.node, 0);
                }
                self.heading = Some(heading);
            }
            (None, _) => {
                if let Some(heading) = self.heading.take() {
                    heading.remove(cx);
                }
            }
        }
        self.props = props;
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Loading ------------
// A skeleton pulses between full and half opacity over 2 s, and the spinner is Lucide's loader turning once a second.
// Both rest under reduced motion.

// Makes a node pulse like a loading placeholder, unless motion is reduced.
pub fn pulse(scene: &mut Scene, node: NodeId) {
    if !reduced() {
        scene.repeat(node, PULSE.property, PULSE.from, PULSE.to, PULSE.timed, PULSE.alternate);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SkeletonProps {
    pub size: (Dim, Dim),
    pub radius: f32,
    pub fill: Color,
}

pub struct Skeleton {
    pub node: NodeId,
}

impl Skeleton {
    // Plants a pulsing placeholder box of the given size, radius and fill.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: SkeletonProps) -> Skeleton {
        let Some(scene) = cx.scene() else {
            return Skeleton { node: parent };
        };
        let node = scene.add(parent, Content::Box(plate(props.fill, None, props.radius)));
        scene.set_style(node, Style { size: props.size, shrink: 0.0, ..flow() });
        pulse(scene, node);
        Skeleton { node }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpinnerProps {
    pub size: f32,
    pub color: Color,
}

pub struct Spinner {
    pub node: NodeId,
}

impl Spinner {
    // Plants a spinning loader icon of the given size and colour.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: SpinnerProps) -> Spinner {
        let Some(scene) = cx.scene() else {
            return Spinner { node: parent };
        };
        let icon = Icon { shape: LOADER_2, size: props.size, spin: true };
        Spinner { node: plant_icon(scene, parent, icon, props.color) }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Glass Page ------------
// The common frame for a full page: a title and subtitle at the top, optional controls on the right, and the
// page content scrolling below.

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
        let mut title = label(&props.title, super::display(24.0, 600), white(1.0));
        title.line_height = super::LEADING_TIGHT;
        scene.set_content(self.title, Content::Text(title));
        match (&props.subtitle, self.subtitle) {
            (Some(text), at) => {
                let node = at.unwrap_or_else(|| scene.add(self.heading, plain_text()));
                let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_content(node, Content::Text(label(text, super::sans(14.0, 400), white(0.5))));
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

// ------------ Modals ------------
// The dialog shell (it dims the window, keeps the focus inside, closes on Escape or a press on the dim, grows from its
// opener), the confirm body, the dialog buttons every body shares, and the root showing the modal store's dialog.

const ENTER: Timed = Timed { curve: EASE_STANDARD, ms: 180 };
const EXIT: Timed = Timed { curve: EASE_IN, ms: 140 };
const CONTENT_DELAY_MS: u64 = 80;
const RISE: (f32, f32) = (0.96, 10.0);
const SINK: (f32, f32) = (0.97, 8.0);
const GROW_LEAST: f32 = 0.15;
const GROW_MOST: f32 = 0.6;
const SIDE_ROOM: f32 = 24.0;
const TALLEST: f32 = 88.0;
const LONGEST_MS: u64 = 4000;
const WRAPS: f32 = 100_000.0;
const DIALOG_SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

// ------------ Growing Out Of The Opener ------------
// A dialog starts from the focused opener's centre, scaled by its width over the dialog's, kept between 0.15 and 0.6.
// With no opener it rises in place, and shrinking back lasts as long as the pour spring, at least the fade.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Grow {
    pub x: f32,
    pub y: f32,
    pub scale: f32,
}

// Returns where the dialog grows from and its starting scale, or nothing when it should rise in place.
pub fn grow_from(opener: Option<Rect>, window: (f32, f32), width: f32) -> Option<Grow> {
    let rect = opener.filter(|rect| rect.w > 0.0 && width > 0.0)?;
    let x = rect.x + rect.w / 2.0 - window.0 / 2.0;
    let y = rect.y + rect.h / 2.0 - window.1 / 2.0;
    Some(Grow { x, y, scale: (rect.w / width).clamp(GROW_LEAST, GROW_MOST) })
}

// Returns how many milliseconds the spring takes to settle over the distance, capped at four seconds.
fn settle_ms(spring: Spring, distance: f32) -> u64 {
    let start = peebify_ui::clock::now();
    let mut probe = Driven::new(0.0);
    probe.go(distance, Motion::Spring(spring), start);
    (0..=LONGEST_MS / 10)
        .map(|step| step * 10)
        .find(|ms| probe.settled(start + Duration::from_millis(*ms)))
        .unwrap_or(LONGEST_MS)
}

// Returns how long closing takes: the pour spring back to the opener, at least the fade.
fn exit_ms(from: Option<Grow>) -> u64 {
    let pour = from.map_or(0, |grow| settle_ms(SPRING_POUR, grow.x.abs().max(grow.y.abs())));
    pour.max(u64::from(EXIT.ms))
}

// Returns the dialog's glass look with the interface radius.
fn dialog_look() -> GlassLook {
    GlassLook { radius: Corners::all(RADIUS_UI), ..super::glass(Recipe::Dialog) }
}

// ------------ Modal ------------
// The dialog sits in a modal layer: a dim over the window and a glass panel at most 88 % tall, scrolling past that.
// Closing plays the entry back, returns the focus to the opener and reports Gone once finished.

#[derive(Clone, Debug, PartialEq)]
pub struct ModalProps {
    pub width: f32,
    pub labelled_by: Option<NodeId>,
    pub description: Option<String>,
    pub dismiss_on_backdrop: bool,
    pub grow: bool,
}

impl Default for ModalProps {
    // Returns the default dialog: 430 wide, closing on a press on the dim and growing from its opener.
    fn default() -> ModalProps {
        ModalProps { width: 430.0, labelled_by: None, description: None, dismiss_on_backdrop: true, grow: true }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModalOut {
    Close,
    Gone,
}

pub struct Modal {
    pub body: NodeId,
    layer: LayerId,
    backdrop: NodeId,
    panel: NodeId,
    trap: Option<TrapId>,
    from: Option<Grow>,
    leaving: Option<u32>,
    props: ModalProps,
}

impl Modal {
    // Opens the dialog layer with its dim and glass panel and starts the entry animation.
    pub fn open(cx: &mut Cx, props: ModalProps) -> Option<Modal> {
        let client = window::client(cx.ui, cx.window);
        let look = dialog_look();
        let scene = cx.scene()?;
        let opener = focus::focused(scene).and_then(|node| scene.bounds(node));
        let from =
            if props.grow && !reduced() { grow_from(opener, (client.w, client.h), props.width) } else { None };
        let (layer, group) = layer::open_layer(scene, Z_MODAL, Dismiss { escape: true, ..Dismiss::default() });
        let whole = Edges::all(Dim::Px(0.0));
        let room = Edges { top: 0.0, right: SIDE_ROOM, bottom: 0.0, left: SIDE_ROOM };
        let middle = Align::Center;
        let frame = Style {
            position: Position::Absolute,
            inset: whole,
            align: middle,
            justify: middle,
            padding: room,
            ..Style::default()
        };
        scene.set_style(group, frame);
        let backdrop = scene.add(group, Content::Box(plate(BACKDROP, None, 0.0)));
        scene.set_style(backdrop, Style { position: Position::Absolute, inset: whole, ..Style::default() });
        scene.set_input(backdrop, Input { hit: Hit::Box, ..Input::default() });
        let panel = scene.add(group, Content::Glass(look));
        let inner = scene.add(panel, Content::Group);
        let scroll = scene.add(inner, Content::Scroll(DIALOG_SCROLL));
        let body = scene.add(scroll, Content::Group);
        scene.set_input(panel, Input { hit: Hit::Box, ..Input::default() });
        let shrinking = Style { direction: Direction::Column, shrink: 1.0, min: (Dim::Auto, Dim::Px(0.0)), ..flow() };
        scene.set_style(inner, shrinking.clone());
        scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
        scene.set_style(scroll, shrinking);
        scene.set_style(body, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
        let modal = Modal { body, layer, backdrop, panel, trap: None, from, leaving: None, props: props.clone() };
        modal.dress(scene, &props);
        modal.enter(scene);
        Some(modal)
    }

    // Takes new props and dresses the panel again when they changed.
    pub fn set(&mut self, cx: &mut Cx, props: ModalProps) {
        if props == self.props {
            return;
        }
        let look = dialog_look();
        if let Some(scene) = cx.scene() {
            scene.set_content(self.panel, Content::Glass(look));
            self.dress(scene, &props);
        }
        self.props = props;
    }

    // Keeps Tab inside the dialog and focuses the given control, keeping focus rings when keys were used.
    pub fn trap(&mut self, cx: &mut Cx, first: Option<NodeId>) {
        let Some(scene) = cx.scene() else {
            return;
        };
        let unpointed = focus::keyboard_driven(scene) || !focus::pointer_used(scene);
        let keyboard = focus::focused(scene).map_or(unpointed, |node| scene.state(node).keyboard);
        if self.trap.is_none() && self.leaving.is_none() {
            self.trap = Some(focus::trap(scene, self.panel));
        }
        if let Some(node) = first {
            focus::focus(scene, Some(node), keyboard);
        }
    }

    // Tells whether the dialog is closing.
    pub fn leaving(&self) -> bool {
        self.leaving.is_some()
    }

    // Plays the dialog's exit and starts the timer that reports it gone, once only.
    pub fn close(&mut self, cx: &mut Cx) {
        if self.leaving.is_some() {
            return;
        }
        if let Some(scene) = cx.scene() {
            if let Some(trap) = self.trap.take() {
                focus::untrap(scene, trap);
            }
            layer::set_dismiss(scene, self.layer, Dismiss::default());
            scene.animate(self.backdrop, &[(Property::Opacity, 0.0)], EXIT);
            scene.animate(self.panel, &[(Property::Glass, 0.0)], EXIT);
            scene.animate(self.body, &[(Property::Opacity, 0.0)], EXIT);
            match self.from {
                Some(grow) => {
                    let to = [(Property::OffsetX, grow.x), (Property::OffsetY, grow.y), (Property::Scale, grow.scale)];
                    scene.animate(self.panel, &to, SPRING_POUR);
                }
                None => scene.animate(self.panel, &[(Property::Scale, SINK.0), (Property::OffsetY, SINK.1)], EXIT),
            }
        }
        self.leaving = Some(cx.timer(Duration::from_millis(exit_ms(self.from))));
    }

    // Returns Close on Escape or a press on the dim, and Gone once the exit has finished.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ModalOut> {
        match event {
            Event::Timer(id) if self.leaving == Some(*id) => {
                if let Some(scene) = cx.scene() {
                    layer::close_layer(scene, self.layer);
                }
                Some(ModalOut::Gone)
            }
            _ if self.leaving.is_some() => None,
            Event::Dismiss(layer) if *layer == self.layer => Some(ModalOut::Close),
            Event::Press { node, on: true } if *node == self.backdrop && self.props.dismiss_on_backdrop => {
                Some(ModalOut::Close)
            }
            _ => None,
        }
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

    // Sets the panel's width, height cap and its dialog role and labels.
    fn dress(&self, scene: &mut Scene, props: &ModalProps) {
        let style = Style {
            direction: Direction::Column,
            size: (Dim::Px(props.width), Dim::Auto),
            max: (Dim::Pct(100.0), Dim::Pct(TALLEST)),
            padding: Edges::all(1.0),
            shrink: 1.0,
            ..flow()
        };
        scene.set_style(self.panel, style);
        let access = Access {
            modal: true,
            labelled_by: props.labelled_by,
            description: props.description.clone(),
            ..Access::new(Role::Dialog, "")
        };
        scene.set_access(self.panel, access);
    }

    // Starts the entry: fading in the glass, dim and contents while the panel grows or rises.
    fn enter(&self, scene: &mut Scene) {
        scene.set(self.panel, Property::Glass, 0.0);
        scene.animate(self.panel, &[(Property::Glass, 1.0)], ENTER);
        scene.set(self.backdrop, Property::Opacity, 0.0);
        scene.animate(self.backdrop, &[(Property::Opacity, 1.0)], ENTER);
        scene.set(self.body, Property::Opacity, 0.0);
        let shown = [(Property::Opacity, 1.0)];
        match self.from {
            Some(grow) => {
                scene.set(self.panel, Property::OffsetX, grow.x);
                scene.set(self.panel, Property::OffsetY, grow.y);
                scene.set(self.panel, Property::Scale, grow.scale);
                let home = [(Property::OffsetX, 0.0), (Property::OffsetY, 0.0), (Property::Scale, 1.0)];
                scene.animate(self.panel, &home, SPRING_FLOW);
                scene.animate_after(self.body, &shown, ENTER, Duration::from_millis(CONTENT_DELAY_MS));
            }
            None => {
                scene.set(self.panel, Property::Scale, RISE.0);
                scene.set(self.panel, Property::OffsetY, RISE.1);
                scene.animate(self.panel, &[(Property::Scale, 1.0), (Property::OffsetY, 0.0)], ENTER);
                scene.animate(self.body, &shown, ENTER);
            }
        }
    }
}

// ------------ Dialog Buttons ------------
// The buttons at the bottom of every dialog: the quiet secondary (Cancel), the white primary and the red danger
// one, all pressing in a little and fading to 40 % while off.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    Primary,
    #[default]
    Secondary,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DialogButtonProps {
    pub label: String,
    pub tone: Tone,
    pub icon: Option<Icon>,
    pub disabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct ToneLook {
    fill: Color,
    hover: Color,
    ink: Ink,
    weight: u16,
    pad_x: f32,
}

// Returns the fill, hover, ink, weight and padding of a dialog button tone.
fn tone_look(tone: Tone) -> ToneLook {
    match tone {
        Tone::Secondary => ToneLook {
            fill: white(0.0),
            hover: white(0.08),
            ink: Ink { rest: white(0.7), hover: white(1.0) },
            weight: 500,
            pad_x: 16.0,
        },
        Tone::Primary => {
            ToneLook { fill: white(1.0), hover: white(0.9), ink: Ink::fixed(black(1.0)), weight: 600, pad_x: 18.0 }
        }
    }
}

pub struct DialogButton {
    pub node: NodeId,
    icon: Option<NodeId>,
    label: NodeId,
    props: DialogButtonProps,
    hovered: bool,
}

impl DialogButton {
    // Plants a dialog button with the given props.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: DialogButtonProps) -> DialogButton {
        let Some(scene) = cx.scene() else {
            return DialogButton { node: parent, icon: None, label: parent, props, hovered: false };
        };
        let node = scene.add(parent, plain_box());
        let label = scene.add(node, plain_text());
        let mut button = DialogButton { node, icon: None, label, props: DialogButtonProps::default(), hovered: false };
        button.dress(scene, props);
        button
    }

    // Dresses the button again when its props changed.
    pub fn set(&mut self, cx: &mut Cx, props: DialogButtonProps) {
        if props == self.props {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Follows hover on the button and reports a press while it is enabled.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
            return None;
        }
        (!self.props.disabled && activated(cx, self.node, event)).then_some(())
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the button's box, input, states and icon for its tone, faded to 40 % while off.
    fn dress(&mut self, scene: &mut Scene, props: DialogButtonProps) {
        let look = tone_look(props.tone);
        let rest = plate(look.fill, None, RADIUS_UI);
        let hover = plate(look.hover, None, RADIUS_UI);
        let style = Style {
            direction: Direction::Row,
            align: Align::Center,
            justify: Align::Center,
            gap: (8.0, 0.0),
            padding: Edges { top: 8.0, right: look.pad_x, bottom: 8.0, left: look.pad_x },
            shrink: 0.0,
            ..flow()
        };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_style(self.node, style);
        let input = pressable(Focus::Stop, props.disabled);
        scene.set_input(self.node, Input { disabled: false, inert: props.disabled, ..input });
        scene.set_states(self.node, lit(&rest, hover, Some(PRESS)));
        scene.set_access(self.node, Access::new(Role::Button, &props.label));
        scene.set(self.node, Property::Opacity, if props.disabled { 0.4 } else { 1.0 });
        if props.icon != self.props.icon || props.tone != self.props.tone {
            if let Some(old) = self.icon.take() {
                scene.remove(old);
            }
            self.icon = props.icon.map(|icon| {
                let node = plant_icon(scene, self.node, icon, look.ink.drawn(true));
                scene.reorder(node, 0);
                node
            });
        }
        self.props = props;
        self.shade(scene);
    }

    // Draws the label and icon ink for the hover state.
    fn shade(&self, scene: &mut Scene) {
        let look = tone_look(self.props.tone);
        let text = label(&self.props.label, super::sans(13.0, look.weight), look.ink.drawn(self.hovered));
        scene.set_content(self.label, Content::Text(text));
        ink_to(scene, self.label, look.ink, self.hovered);
        if let Some(icon) = self.icon {
            ink_to(scene, icon, look.ink, self.hovered);
        }
    }
}

// ------------ Confirm Body ------------
// A question with a title, a message, Cancel, maybe a second choice, and the confirm button; with no cancel label it
// is a notice. The confirm button takes the focus, except on a dangerous question, where Cancel does.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfirmProps {
    pub title: String,
    pub message: String,
    pub confirm_label: Option<String>,
    pub cancel_label: Option<Option<String>>,
    pub danger: bool,
    pub list: Vec<String>,
    pub extra_label: Option<String>,
}

impl ConfirmProps {
    // Tells whether the question is a notice, with no cancel button at all.
    fn notice(&self) -> bool {
        self.cancel_label == Some(None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmOut {
    Confirmed,
    Extra,
    Close,
}

pub struct ConfirmBody {
    pub node: NodeId,
    pub title: NodeId,
    head: NodeId,
    warning: Option<NodeId>,
    message: NodeId,
    list: (NodeId, Option<NodeId>),
    buttons: NodeId,
    cancel: Option<DialogButton>,
    extra: Option<DialogButton>,
    confirm: Option<DialogButton>,
    props: ConfirmProps,
}

// Returns the list box style, capped in height and hidden when there is no list.
fn list_style(shown: bool) -> Style {
    let under = Edges { bottom: Dim::Px(20.0), ..Edges::all(Dim::Px(0.0)) };
    let display = if shown { Display::Flex } else { Display::None };
    Style { display, direction: Direction::Column, max: (Dim::Auto, Dim::Px(170.0)), margin: under, ..flow() }
}

// Returns the Cancel button props, or nothing for a notice.
fn cancel_props(props: &ConfirmProps) -> Option<DialogButtonProps> {
    let label = match &props.cancel_label {
        Some(None) => return None,
        Some(Some(label)) => label.clone(),
        None => text::t("common.cancel"),
    };
    Some(DialogButtonProps { label, tone: Tone::Secondary, icon: None, disabled: false })
}

// Returns the second choice's button props, or nothing when the question has none.
fn extra_props(props: &ConfirmProps) -> Option<DialogButtonProps> {
    let label = props.extra_label.clone()?;
    Some(DialogButtonProps { label, tone: Tone::Secondary, icon: None, disabled: false })
}

// Returns the primary confirm button props, labelled Confirm unless another label is given.
fn confirm_props(props: &ConfirmProps) -> DialogButtonProps {
    let label = props.confirm_label.clone().unwrap_or_else(|| text::t("common.confirm"));
    DialogButtonProps { label, tone: Tone::Primary, icon: None, disabled: false }
}

impl ConfirmBody {
    // Plants the confirm body with its heading, message and button row.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: ConfirmProps) -> ConfirmBody {
        let Some(scene) = cx.scene() else {
            let gone = |node| ConfirmBody {
                node,
                title: node,
                head: node,
                warning: None,
                message: node,
                list: (node, None),
                buttons: node,
                cancel: None,
                extra: None,
                confirm: None,
                props: ConfirmProps::default(),
            };
            return gone(parent);
        };
        let node = scene.add(parent, Content::Group);
        let head = scene.add(node, Content::Group);
        let title = scene.add(head, plain_text());
        let message = scene.add(node, plain_text());
        let list = scene.add(node, Content::Box(plate(black(0.3), Some((white(0.08), false)), RADIUS_UI)));
        scene.set_style(list, list_style(false));
        scene.set_clip(list, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
        let buttons = scene.add(node, Content::Group);
        let none = Edges::all(Dim::Px(0.0));
        scene.set_style(node, Style { direction: Direction::Column, padding: Edges::all(22.0), ..flow() });
        let under = |gap: f32| Edges { bottom: Dim::Px(gap), ..none };
        let row =
            Style { direction: Direction::Row, align: Align::Center, gap: (10.0, 0.0), margin: under(8.0), ..flow() };
        scene.set_style(head, row);
        scene.set_style(title, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        scene.set_style(message, Style { margin: under(20.0), ..flow() });
        let end = Style { direction: Direction::Row, justify: Align::End, gap: (10.0, 0.0), ..flow() };
        scene.set_style(buttons, end);
        let mut body = ConfirmBody {
            node,
            title,
            head,
            warning: None,
            message,
            list: (list, None),
            buttons,
            cancel: None,
            extra: None,
            confirm: None,
            props: ConfirmProps::default(),
        };
        body.dress(cx, props);
        body
    }

    // Returns the confirm button to focus first, or nothing on a dangerous question so Cancel takes it.
    pub fn first(&self) -> Option<NodeId> {
        let wanted = !self.props.danger || self.props.notice();
        self.confirm.as_ref().filter(|_| wanted).map(|button| button.node)
    }

    // Returns what closing the dialog means: confirmed for a notice, else closed.
    pub fn dismissed(&self) -> ConfirmOut {
        if self.props.notice() {
            ConfirmOut::Confirmed
        } else {
            ConfirmOut::Close
        }
    }

    // Dresses the body again when its props changed.
    pub fn set(&mut self, cx: &mut Cx, props: ConfirmProps) {
        if props != self.props {
            self.dress(cx, props);
        }
    }

    // Returns Close for Cancel, Extra for the second choice and Confirmed for the confirm button.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ConfirmOut> {
        if self.cancel.as_mut().and_then(|button| button.event(cx, event)).is_some() {
            return Some(ConfirmOut::Close);
        }
        if self.extra.as_mut().and_then(|button| button.event(cx, event)).is_some() {
            return Some(ConfirmOut::Extra);
        }
        self.confirm.as_mut().and_then(|button| button.event(cx, event)).map(|_| ConfirmOut::Confirmed)
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Replaces the list under the message with a scrolling box of its lines, hiding the box when there are none.
    fn fill_list(&mut self, scene: &mut Scene, lines: &[String]) {
        let (frame, old) = self.list;
        if let Some(old) = old {
            scene.remove(old);
        }
        scene.set_style(frame, list_style(!lines.is_empty()));
        let scroll = (!lines.is_empty()).then(|| {
            let scroll = scene.add(frame, Content::Scroll(DIALOG_SCROLL));
            let shrinking = Style { direction: Direction::Column, shrink: 1.0, min: (Dim::Auto, Dim::Px(0.0)), ..flow() };
            scene.set_style(scroll, shrinking);
            let inner = scene.add(scroll, Content::Group);
            let padded = Style { direction: Direction::Column, padding: Edges::all(12.0), shrink: 0.0, ..flow() };
            scene.set_style(inner, padded);
            let mut look = label(&lines.join("\n"), super::tailwind_mono(11.5, 400), white(0.55));
            (look.wrap, look.line_height) = (Some(WRAPS), LineHeight::Times(1.5));
            let text = scene.add(inner, Content::Text(look));
            scene.set_style(text, flow());
            scroll
        });
        self.list = (frame, scroll);
    }

    // Draws the title, message and warning sign and adds or drops the Cancel, second choice and confirm buttons.
    fn dress(&mut self, cx: &mut Cx, props: ConfirmProps) {
        let Some(scene) = cx.scene() else {
            return;
        };
        let mut title = label(&props.title, super::display(16.0, 600), white(1.0));
        title.wrap = Some(WRAPS);
        scene.set_content(self.title, Content::Text(title));
        scene.set_access(self.title, Access::new(Role::Heading(2), &props.title));
        let mut message = label(&props.message, super::sans(13.0, 400), white(0.65));
        (message.wrap, message.line_height) = (Some(WRAPS), LineHeight::Times(1.55));
        scene.set_content(self.message, Content::Text(message));
        if props.list != self.props.list {
            self.fill_list(scene, &props.list);
        }
        match (props.danger, self.warning) {
            (true, None) => {
                let sign = Icon { shape: ALERT_TRIANGLE, size: 18.0, spin: false };
                let node = plant_icon(scene, self.head, sign, white(0.7));
                scene.reorder(node, 0);
                self.warning = Some(node);
            }
            (false, Some(node)) => {
                scene.remove(node);
                self.warning = None;
            }
            _ => {}
        }
        match (cancel_props(&props), self.cancel.as_mut()) {
            (Some(wanted), Some(button)) => button.set(cx, wanted),
            (Some(wanted), None) => {
                let button = DialogButton::plant(cx, self.buttons, wanted);
                if let Some(scene) = cx.scene() {
                    scene.reorder(button.node, 0);
                }
                self.cancel = Some(button);
            }
            (None, _) => {
                if let Some(button) = self.cancel.take() {
                    button.remove(cx);
                }
            }
        }
        match (extra_props(&props), self.extra.as_mut()) {
            (Some(wanted), Some(button)) => button.set(cx, wanted),
            (Some(wanted), None) => {
                let button = DialogButton::plant(cx, self.buttons, wanted);
                let at = usize::from(self.cancel.is_some());
                if let Some(scene) = cx.scene() {
                    scene.reorder(button.node, at);
                }
                self.extra = Some(button);
            }
            (None, _) => {
                if let Some(button) = self.extra.take() {
                    button.remove(cx);
                }
            }
        }
        match self.confirm.as_mut() {
            Some(button) => button.set(cx, confirm_props(&props)),
            None => self.confirm = Some(DialogButton::plant(cx, self.buttons, confirm_props(&props))),
        }
        self.props = props;
    }
}

// ------------ Modal Root ------------
// The one dialog slot showing what the modal store holds; the same dialog for the same thing (an install of any of a
// game's regions) stays and redraws. Anything else closes it and opens the new one, kept drawn until gone.

enum Shown {
    Confirm { body: ConfirmBody, run: store::Run, extra: Option<ConfirmExtra> },
    Install(InstallModalBody),
}

impl Shown {
    // Removes the shown dialog's body from the scene.
    fn remove(self, cx: &mut Cx) {
        match self {
            Shown::Confirm { body, .. } => body.remove(cx),
            Shown::Install(body) => body.remove(cx),
        }
    }
}

const CONFIRM_WIDTH: f32 = 420.0;
const INSTALL_WIDTH: f32 = 780.0;

// Returns the store changes the dialog root redraws for.
pub fn reads() -> Changed {
    Changed::MODAL | Changed::LANGUAGE | Changed::CUSTOMIZATION | Changed::GAMES | Changed::SETTINGS | Changed::NOW
}

// Tells whether the wanted dialog is the one already shown, for the same thing.
fn same(wanted: &StoreModal, shown: &Shown) -> bool {
    match (wanted, shown) {
        (StoreModal::Confirm(confirm), Shown::Confirm { run, .. }) => Rc::ptr_eq(&confirm.on_confirm, run),
        (StoreModal::Install(id), Shown::Install(body)) => base_of(body.game()) == base_of(*id),
        _ => false,
    }
}

// Returns the dialog frame for a store dialog: its width, dim behaviour, growth and description.
fn frame_of(wanted: &StoreModal) -> ModalProps {
    let width = match wanted {
        StoreModal::Install(_) => INSTALL_WIDTH,
        StoreModal::Confirm(_) => CONFIRM_WIDTH,
    };
    let dismiss_on_backdrop = true;
    let grow = !matches!(wanted, StoreModal::Install(_));
    let description = match wanted {
        StoreModal::Confirm(confirm) => Some(confirm.message.clone()),
        _ => None,
    };
    ModalProps { width, labelled_by: None, description, dismiss_on_backdrop, grow }
}

// Returns the confirm body props for a store confirm, with the lines under its message and any second choice.
fn confirm_of(confirm: &Confirm, list: &[String], extra: Option<&ConfirmExtra>) -> ConfirmProps {
    ConfirmProps {
        title: confirm.title.clone(),
        message: confirm.message.clone(),
        confirm_label: confirm.confirm_label.clone(),
        cancel_label: confirm.cancel_label.clone(),
        danger: confirm.danger,
        list: list.to_vec(),
        extra_label: extra.map(|extra| extra.label.clone()),
    }
}

#[derive(Default)]
pub struct ModalRoot {
    open: Option<(Modal, Shown)>,
    leaving: Vec<(Modal, Shown)>,
}

impl ModalRoot {
    // Keeps and redraws the shown dialog when it is the wanted one, else closes it and opens the new one.
    pub fn update(&mut self, cx: &mut Cx) {
        let wanted = cx.stores.modal.modal.clone();
        let kept = match (&wanted, &self.open) {
            (Some(wanted), Some((_, shown))) => same(wanted, shown),
            (None, None) => true,
            _ => false,
        };
        if kept {
            self.refresh(cx, wanted);
            return;
        }
        self.cancel_replaced(cx);
        self.dismiss(cx);
        if let Some(wanted) = wanted {
            self.show(cx, wanted);
        }
    }

    // Handles the open dialog, running a confirmed action and closing it, and tells whether it took the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Some(at) = self.leaving.iter_mut().position(|(modal, _)| modal.event(cx, event) == Some(ModalOut::Gone))
        {
            let (_, shown) = self.leaving.remove(at);
            shown.remove(cx);
            return true;
        }
        let Some((modal, shown)) = self.open.as_mut() else {
            return false;
        };
        let closing = modal.event(cx, event) == Some(ModalOut::Close);
        let closed = match shown {
            Shown::Confirm { body, run, extra } => {
                let out = if closing { Some(body.dismissed()) } else { body.event(cx, event) };
                let then = match out {
                    Some(ConfirmOut::Confirmed) => Some(run.clone()),
                    Some(ConfirmOut::Extra) => extra.as_ref().map(|extra| extra.run.clone()),
                    Some(ConfirmOut::Close) => extra.as_ref().map(|extra| extra.on_cancel.clone()),
                    None => None,
                };
                if let Some(then) = then {
                    cx.after(Duration::ZERO, move |cx, screens| then(cx, screens));
                }
                out.is_some()
            }
            Shown::Install(body) => closing || body.event(cx, event).is_some(),
        };
        if closed {
            store::close(cx.stores);
            self.dismiss(cx);
        }
        closed
    }

    // Returns the open install dialog's body when it is for this game.
    pub fn install(&mut self, id: GameId) -> Option<&mut InstallModalBody> {
        match self.open.as_mut()? {
            (_, Shown::Install(body)) if body.game() == id => Some(body),
            _ => None,
        }
    }

    // Draws the shown install dialog's body again from the store's props, labelling and focusing a swapped body.
    fn refresh(&mut self, cx: &mut Cx, wanted: Option<StoreModal>) {
        let (Some((modal, shown)), Some(wanted)) = (self.open.as_mut(), wanted) else {
            return;
        };
        let props = frame_of(&wanted);
        if let (Shown::Install(body), StoreModal::Install(id)) = (shown, wanted) {
            let swapped = body.game() != id;
            body.set(cx, InstallProps { id });
            if swapped {
                modal.set(cx, ModalProps { labelled_by: Some(body.title), ..props });
                modal.trap(cx, body.region());
            }
        }
    }

    // Opens a dialog for the store's wanted modal, plants its body and traps the focus.
    fn show(&mut self, cx: &mut Cx, wanted: StoreModal) {
        let props = frame_of(&wanted);
        let Some(mut modal) = Modal::open(cx, props.clone()) else {
            return;
        };
        let (title, first, shown) = match wanted {
            StoreModal::Confirm(confirm) => {
                let list = cx.stores.modal.listed.clone();
                let extra = cx.stores.modal.extra.clone();
                let body = ConfirmBody::plant(cx, modal.body, confirm_of(&confirm, &list, extra.as_ref()));
                (body.title, body.first(), Shown::Confirm { body, run: confirm.on_confirm.clone(), extra })
            }
            StoreModal::Install(id) => {
                let body = InstallModalBody::plant(cx, modal.body, InstallProps { id });
                (body.title, None, Shown::Install(body))
            }
        };
        modal.set(cx, ModalProps { labelled_by: Some(title), ..props });
        modal.trap(cx, first);
        self.open = Some((modal, shown));
    }

    // Runs the cancel of an open question with a second choice that another dialog or a close replaces.
    fn cancel_replaced(&mut self, cx: &mut Cx) {
        if let Some((_, Shown::Confirm { extra: Some(extra), .. })) = &self.open {
            let then = extra.on_cancel.clone();
            cx.after(Duration::ZERO, move |cx, screens| then(cx, screens));
        }
    }

    // Starts closing the open dialog and keeps it drawn until it has gone.
    fn dismiss(&mut self, cx: &mut Cx) {
        if let Some((mut modal, shown)) = self.open.take() {
            modal.close(cx);
            self.leaving.push((modal, shown));
        }
    }
}

// ------------ Crossfade Media ------------
// Shows a wallpaper or banner (image, looping video or the game's gradient) and fades to the next one when it changes,
// or, on a game switch, reveals it as a wave from the rail icon you clicked, with a video already moving.

const FADE: Timed = Timed { curve: EASE_IN_OUT, ms: 600 };
const QUICK: Timed = Timed { curve: EASE_IN_OUT, ms: 200 };
const WAVE: Timed = Timed { curve: Curve { x1: 0.3, y1: 0.6, x2: 0.25, y2: 1.0 }, ms: 750 };
const HOLD: Duration = Duration::from_millis(1250);
const GIVE_UP: Duration = Duration::from_secs(4);

// ------------ The Layer Stack ------------
// Layers in drawing order, newest on top; a plain change keeps one ready layer under it, a wave keeps two.
// A change waits for a wave's reveal, or 4 s if it never gets ready; layers under a ready one go 1.25 s later.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wave {
    pub x: f32,
    pub y: f32,
    pub r: f32,
    pub at: u64,
}

#[derive(Clone, Debug, PartialEq)]
struct Layer {
    id: u32,
    src: MediaSrc,
    ready: bool,
    wave: Option<Wave>,
    instant: bool,
    settles: Option<Instant>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Busy {
    id: u32,
    since: Instant,
    until: Option<Instant>,
}

#[derive(Clone, Debug, PartialEq)]
enum Step {
    Same,
    Wait(Duration),
    Push { id: u32, dropped: Vec<u32> },
}

#[derive(Clone, Debug, PartialEq)]
enum Failure {
    Reveal,
    Dropped(MediaSrc),
    Gone,
}

#[derive(Debug, Default)]
struct Stack {
    layers: Vec<Layer>,
    next: u32,
    used_wave: Option<u64>,
    busy: Option<Busy>,
    quick: bool,
}

impl Stack {
    // Pushes a hidden layer for a new source, or tells to wait while a wave still reveals.
    fn change(&mut self, src: &MediaSrc, wave: Option<Wave>, instant: bool, now: Instant) -> Step {
        let next = wave.filter(|wave| !instant && Some(wave.at) != self.used_wave);
        if let (Some(busy), None) = (self.busy, next) {
            let waiting = match busy.until {
                Some(until) => until.checked_duration_since(now).filter(|left| !left.is_zero()),
                None => (busy.since + GIVE_UP).checked_duration_since(now).filter(|left| !left.is_zero()),
            };
            if let Some(left) = waiting {
                return Step::Wait(left);
            }
            self.busy = None;
        }
        if let Some(wave) = next {
            self.used_wave = Some(wave.at);
        }
        if self.layers.last().is_some_and(|top| top.src == *src) {
            return Step::Same;
        }
        self.next = self.next.wrapping_add(1).max(1);
        let id = self.next;
        let keep = if next.is_some() { 2 } else { 1 };
        let ready: Vec<&Layer> = self.layers.iter().filter(|layer| layer.ready).collect();
        let settled = |layer: &&Layer| layer.settles.is_some_and(|at| at <= now);
        let fading = match (self.quick, ready.iter().rposition(settled)) {
            (false, _) => 0,
            (true, Some(at)) => ready.len() - at,
            (true, None) => ready.len(),
        };
        let from = ready.len().saturating_sub(keep.max(fading));
        let kept: Vec<u32> = ready[from..].iter().map(|layer| layer.id).collect();
        let dropped = self.layers.iter().map(|layer| layer.id).filter(|id| !kept.contains(id)).collect();
        self.layers.retain(|layer| kept.contains(&layer.id));
        let wave = next.filter(|_| !self.layers.is_empty());
        self.busy = wave.map(|_| Busy { id, since: now, until: None });
        self.layers.push(Layer { id, src: src.clone(), ready: false, wave, instant, settles: None });
        Step::Push { id, dropped }
    }

    // Returns the layer with the given id, if it is still in the stack.
    fn layer(&self, id: u32) -> Option<&Layer> {
        self.layers.iter().find(|layer| layer.id == id)
    }

    // Marks a layer ready and when its fade or wave ends, telling whether it was not ready yet.
    fn ready(&mut self, id: u32, now: Instant) -> bool {
        let waved = self.layer(id).is_some_and(|layer| layer.wave.is_some());
        let fade = match (waved, self.fades(id)) {
            (true, _) => Duration::from_millis(u64::from(WAVE.ms)),
            (false, true) => self.fade(),
            (false, false) => Duration::ZERO,
        };
        let Some(layer) = self.layers.iter_mut().find(|layer| layer.id == id && !layer.ready) else {
            return false;
        };
        layer.ready = true;
        layer.settles = Some(now + fade);
        if let Some(busy) = self.busy.as_mut().filter(|busy| busy.id == id) {
            busy.until = Some(now + Duration::from_millis(u64::from(WAVE.ms)));
        }
        true
    }

    // Returns how long a fade takes, shorter for a quick stack.
    fn fade(&self) -> Duration {
        let timed = if self.quick { QUICK } else { FADE };
        Duration::from_millis(u64::from(timed.ms))
    }

    // Tells whether a layer fades in, never the very first one or one made while instant.
    fn fades(&self, id: u32) -> bool {
        let first = id == 1 && self.layers.len() == 1;
        self.layer(id).is_some_and(|layer| !layer.instant && !first)
    }

    // Drops every layer under the given one and returns their ids.
    fn prune(&mut self, id: u32) -> Vec<u32> {
        let Some(at) = self.layers.iter().position(|layer| layer.id == id) else {
            return Vec::new();
        };
        self.layers.drain(..at).map(|layer| layer.id).collect()
    }

    // Records a layer's failure, which reveals it, or drops it when the caller takes failures.
    fn fail(&mut self, id: u32, taken: bool) -> Failure {
        let Some(at) = self.layers.iter().position(|layer| layer.id == id) else {
            return Failure::Gone;
        };
        if self.busy.is_some_and(|busy| busy.id == id) {
            self.busy = None;
        }
        if !taken {
            return Failure::Reveal;
        }
        Failure::Dropped(self.layers.remove(at).src)
    }

    // Tells whether the source is not yet the newest layer.
    fn pending(&self, src: &MediaSrc) -> bool {
        self.layers.last().is_none_or(|top| top.src != *src)
    }

    // Returns the source of the newest layer once it is ready.
    fn showing(&self) -> Option<&MediaSrc> {
        self.layers.last().filter(|top| top.ready).map(|top| &top.src)
    }

    // Returns the source of the newest layer, ready or not.
    fn newest(&self) -> Option<&MediaSrc> {
        self.layers.last().map(|top| &top.src)
    }
}

// ------------ The Widget ------------
// One group holds every layer so a mask goes on it; a video layer shows its first frame as a still until it plays.
// Videos play only while playing, one the device lost reopens on the next playing update, and all go with layers.

#[derive(Clone, Debug, PartialEq)]
pub struct CrossfadeProps {
    pub src: MediaSrc,
    pub playing: bool,
    pub instant: bool,
    pub wave: Option<Wave>,
    pub mask: Option<Fill>,
    pub takes_failures: bool,
    pub at: Option<(f32, f32)>,
    pub quick: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MediaOut {
    Ready,
    Failed(MediaSrc),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Due {
    Retry,
    Prune(u32),
    Ready(u32),
    Fail(u32),
}

struct ShownMedia {
    id: u32,
    node: NodeId,
    media: Option<NodeId>,
    still: Option<NodeId>,
    video: Option<(VideoId, PathBuf)>,
    lost: bool,
}

pub struct CrossfadeMedia {
    pub node: NodeId,
    stack: Stack,
    shown: Vec<ShownMedia>,
    timers: Vec<(u32, Due)>,
    props: CrossfadeProps,
}

impl CrossfadeMedia {
    // Plants the group that holds the layers and starts showing the first source.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: CrossfadeProps) -> CrossfadeMedia {
        let mut media = CrossfadeMedia {
            node: parent,
            stack: Stack { quick: props.quick, ..Stack::default() },
            shown: Vec::new(),
            timers: Vec::new(),
            props: props.clone(),
        };
        let Some(scene) = cx.scene() else {
            return media;
        };
        media.node = scene.add(parent, Content::Group);
        scene.set_style(media.node, filled());
        scene.set_input(media.node, Input { hit: Hit::None, ..Input::default() });
        scene.set_clip(media.node, props.mask.clone().map_or(Clip::None, Clip::Mask));
        media.follow(cx);
        media
    }

    // Applies new props, updating the mask, playback and the source shown.
    pub fn set(&mut self, cx: &mut Cx, props: CrossfadeProps) {
        let old = std::mem::replace(&mut self.props, props);
        self.stack.quick = self.props.quick;
        if old.mask != self.props.mask {
            let clip = self.props.mask.clone().map_or(Clip::None, Clip::Mask);
            if let Some(scene) = cx.scene() {
                scene.set_clip(self.node, clip);
            }
        }
        if old.playing != self.props.playing {
            self.steer(cx);
        }
        if self.props.playing {
            self.reopen_lost(cx);
        }
        if old.src != self.props.src {
            self.follow(cx);
        }
    }

    // Handles image, video and timer events, returning Ready or a failure the caller takes.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<MediaOut> {
        match event {
            Event::Image { node, ok } => {
                if let Some(shown) = self.shown.iter().find(|shown| shown.still == Some(*node)) {
                    let id = shown.id;
                    return ok.then(|| self.reveal(cx, id)).flatten();
                }
                let id = self.shown.iter().find(|shown| shown.media == Some(*node))?.id;
                if *ok {
                    self.reveal(cx, id)
                } else {
                    self.fail(cx, id)
                }
            }
            Event::Video { video, state } => {
                let at = self.shown.iter().position(|shown| shown.video.as_ref().is_some_and(|(id, _)| id == video))?;
                let id = self.shown[at].id;
                match state {
                    VideoState::FirstFrame { .. } => {
                        self.shown[at].lost = false;
                        if let (Some(still), Some(scene)) = (self.shown[at].still.take(), cx.scene()) {
                            scene.remove(still);
                        }
                        self.reveal(cx, id)
                    }
                    VideoState::Failed(VideoError::DeviceLost) => {
                        self.shown[at].lost = true;
                        None
                    }
                    VideoState::Failed(_) => self.fail(cx, id),
                    VideoState::Released => None,
                }
            }
            Event::Timer(timer) => {
                let at = self.timers.iter().position(|(kept, _)| kept == timer)?;
                match self.timers.remove(at).1 {
                    Due::Retry => {
                        self.follow(cx);
                        None
                    }
                    Due::Prune(id) => {
                        self.prune(cx, id);
                        None
                    }
                    Due::Ready(id) => self.reveal(cx, id),
                    Due::Fail(id) => self.fail(cx, id),
                }
            }
            _ => None,
        }
    }

    // Returns the source now fully showing, if any.
    pub fn showing(&self) -> Option<&MediaSrc> {
        self.stack.showing()
    }

    // Returns the newest source asked for, even while it still loads.
    pub fn newest(&self) -> Option<&MediaSrc> {
        self.stack.newest()
    }

    // Releases every video and removes the widget.
    pub fn remove(self, cx: &mut Cx) {
        for shown in &self.shown {
            if let Some((video, _)) = &shown.video {
                video::release(cx.ui, *video);
            }
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // ------------ Following The Source ------------

    // Moves the stack to the current source, retrying later when a wave still holds it.
    fn follow(&mut self, cx: &mut Cx) {
        let props = self.props.clone();
        match self.stack.change(&props.src, props.wave, props.instant, cx.now) {
            Step::Same => {}
            Step::Wait(left) => {
                self.timers.retain(|(_, due)| *due != Due::Retry);
                let timer = cx.timer(left);
                self.timers.push((timer, Due::Retry));
            }
            Step::Push { id, dropped } => {
                self.drop_layers(cx, &dropped);
                if self.plant_layer(cx, id, &props) && props.quick {
                    self.reveal(cx, id);
                }
            }
        }
    }

    // Plants a layer's media, telling whether its picture is already decoded and allowed.
    fn plant_layer(&mut self, cx: &mut Cx, id: u32, props: &CrossfadeProps) -> bool {
        let wave = self.stack.layer(id).and_then(|layer| layer.wave);
        let video = match &props.src {
            MediaSrc::Video(path) if ui_may_open(path) => {
                let video = open(cx, path, props.playing);
                (video != VideoId::default()).then(|| (video, path.clone()))
            }
            _ => None,
        };
        let refused = match &props.src {
            MediaSrc::Video(_) => video.is_none(),
            MediaSrc::Image(Source::File(path) | Source::Frame { path, .. }) => !ui_may_open(path),
            _ => false,
        };
        let content = match (&props.src, &video) {
            _ if refused => None,
            (MediaSrc::Image(source), _) => Some(Content::Image(cover(source.clone(), props.at))),
            (MediaSrc::Video(_), Some((video, _))) => Some(Content::Video(covering(*video, props.at))),
            _ => None,
        };
        let still = match (&props.src, &video, wave) {
            (MediaSrc::Video(path), Some(_), None) => {
                Some(cover(Source::Frame { path: path.clone(), at_ms: 0 }, props.at))
            }
            _ => None,
        };
        let scale = window::scale(cx.ui, cx.window);
        let painted = match (&props.src, &content, &still) {
            (MediaSrc::Gradient { .. }, _, _) => true,
            (_, _, Some(still)) => image::ready(still, scale),
            (_, Some(Content::Image(look)), None) => image::ready(look, scale),
            _ => false,
        };
        let at_once = painted && wave.is_none() && !self.stack.fades(id);
        let Some(scene) = cx.scene() else {
            return false;
        };
        let node = scene.add(self.node, Content::Group);
        scene.set_style(node, filled());
        scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
        match wave {
            Some(wave) => scene.set_clip(node, Clip::Circle { x: wave.x, y: wave.y, r: 0.0 }),
            None => scene.set(node, Property::Opacity, if at_once { 1.0 } else { 0.0 }),
        }
        let still = still.map(|still| layer_media(scene, node, Content::Image(still)));
        let media = content.map(|content| layer_media(scene, node, content));
        if let MediaSrc::Gradient { wash, glow } = &props.src {
            for fill in [wash, glow] {
                layer_media(scene, node, Content::Box(BoxLook { fill: fill.clone(), ..BoxLook::default() }));
            }
        }
        self.shown.push(ShownMedia { id, node, media, still, video, lost: false });
        let due = match &props.src {
            _ if refused => Some(Due::Fail(id)),
            MediaSrc::Gradient { .. } => Some(Due::Ready(id)),
            _ => None,
        };
        if let Some(due) = due {
            let timer = cx.timer(Duration::ZERO);
            self.timers.push((timer, due));
        }
        painted && !refused
    }

    // ------------ Ready, Failed And Pruned ------------

    // Fades or waves a ready layer in, schedules pruning what is under it and moves on if needed.
    fn reveal(&mut self, cx: &mut Cx, id: u32) -> Option<MediaOut> {
        if !self.stack.ready(id, cx.now) {
            return None;
        }
        let layer = self.stack.layer(id)?.clone();
        let fades = self.stack.fades(id);
        let node = self.shown.iter().find(|shown| shown.id == id)?.node;
        if let Some(scene) = cx.scene() {
            match layer.wave {
                Some(wave) => scene.animate(node, &[(Property::ClipRadius, wave.r)], WAVE),
                None if fades => {
                    let timed = if self.props.quick { QUICK } else { FADE };
                    scene.animate(node, &[(Property::Opacity, 1.0)], timed);
                }
                None => scene.set(node, Property::Opacity, 1.0),
            }
        }
        let timer = cx.timer(HOLD);
        self.timers.push((timer, Due::Prune(id)));
        if self.stack.pending(&self.props.src) {
            self.follow(cx);
        }
        Some(MediaOut::Ready)
    }

    // Logs a load failure and reveals the layer, or drops it and reports the failed source.
    fn fail(&mut self, cx: &mut Cx, id: u32) -> Option<MediaOut> {
        if let Some(layer) = self.stack.layer(id) {
            log::warn!("[media] failed to load {}", named(&layer.src));
        }
        match self.stack.fail(id, self.props.takes_failures) {
            Failure::Gone => None,
            Failure::Reveal => self.reveal(cx, id),
            Failure::Dropped(src) => {
                self.drop_layers(cx, &[id]);
                Some(MediaOut::Failed(src))
            }
        }
    }

    // Removes the layers under a settled one and lifts its wave clip.
    fn prune(&mut self, cx: &mut Cx, id: u32) {
        let dropped = self.stack.prune(id);
        self.drop_layers(cx, &dropped);
        let node = self.shown.iter().find(|shown| shown.id == id).map(|shown| shown.node);
        if let (Some(node), Some(scene)) = (node, cx.scene()) {
            scene.set_clip(node, Clip::None);
        }
    }

    // Removes the given layers with their timers and releases their videos.
    fn drop_layers(&mut self, cx: &mut Cx, ids: &[u32]) {
        let (gone, kept): (Vec<ShownMedia>, Vec<ShownMedia>) =
            self.shown.drain(..).partition(|shown| ids.contains(&shown.id));
        self.shown = kept;
        self.timers
            .retain(|(_, due)| !matches!(due, Due::Prune(id) | Due::Ready(id) | Due::Fail(id) if ids.contains(id)));
        for shown in gone {
            if let Some(scene) = cx.scene() {
                scene.remove(shown.node);
            }
            if let Some((video, _)) = shown.video {
                video::release(cx.ui, video);
            }
        }
    }

    // ------------ Playing ------------

    // Plays or pauses every video to match the playing prop.
    fn steer(&mut self, cx: &mut Cx) {
        for (video, _) in self.shown.iter().filter_map(|shown| shown.video.as_ref()) {
            if self.props.playing {
                video::play(cx.ui, *video);
            } else {
                video::pause(cx.ui, *video);
            }
        }
    }

    // Opens again every video the graphics device lost and puts it in its layer.
    fn reopen_lost(&mut self, cx: &mut Cx) {
        let playing = self.props.playing;
        for at in 0..self.shown.len() {
            let (true, Some((old, path))) = (self.shown[at].lost, self.shown[at].video.clone()) else {
                continue;
            };
            let video = open(cx, &path, playing);
            if video == VideoId::default() {
                continue;
            }
            let point = self.props.at;
            if let (Some(scene), Some(media)) = (cx.scene(), self.shown[at].media) {
                scene.set_content(media, Content::Video(covering(video, point)));
            }
            video::release(cx.ui, old);
            (self.shown[at].video, self.shown[at].lost) = (Some((video, path)), false);
        }
    }
}

// Opens a video and starts it when it should be playing.
fn open(cx: &mut Cx, path: &Path, playing: bool) -> VideoId {
    let video = video::open(cx.ui, path);
    if playing {
        video::play(cx.ui, video);
    }
    video
}

// Returns an image look that covers the box at the given focus point.
fn cover(source: Source, at: Option<(f32, f32)>) -> ImageLook {
    ImageLook { fit: Fit::Cover, at: at.unwrap_or((0.5, 0.5)), ..ImageLook::of(source) }
}

// Returns a video look that covers the box at the given focus point.
fn covering(video: VideoId, at: Option<(f32, f32)>) -> VideoLook {
    VideoLook { video, fit: Fit::Cover, at: at.unwrap_or((0.5, 0.5)), radius: Corners::default() }
}

// Names a source for the log: its path, key or the gradient.
fn named(src: &MediaSrc) -> String {
    match src {
        MediaSrc::Image(Source::File(path) | Source::Frame { path, .. }) | MediaSrc::Video(path) => {
            path.display().to_string()
        }
        MediaSrc::Image(Source::Embedded { key, .. }) => key.to_string(),
        MediaSrc::Image(Source::Bytes { key, .. }) => format!("downloaded image {key:x}"),
        MediaSrc::Gradient { .. } => "the gradient".to_string(),
    }
}

// Adds media to a layer, filling it and letting presses through.
fn layer_media(scene: &mut Scene, layer: NodeId, content: Content) -> NodeId {
    let node = scene.add(layer, content);
    scene.set_style(node, filled());
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    node
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use peebify_ui::event::Mods;
    use peebify_ui::look::Corners;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;

    use crate::views::white;

    use super::*;

    // ------------ Widgets Tests ------------
    // The hover ink split into one colour and an opacity, the keys that press a button, and the hover look left out
    // when it is the resting one.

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

    // ------------ Formatted Text Tests ------------
    // The spans of a release note line become runs with the web's weights, colours and decorations, a link keeps its
    // id, and the look wraps at its container.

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

    // ------------ Controls Tests ------------
    // The radio keys as controls.test.ts checks them, the button and chip skins, the knob's two edges and which spring
    // leads, and the highlight's edges from an option's place.

    #[test]
    fn arrow_keys_wrap_around_both_ends() {
        assert_eq!(radio_group_key_target(VK_RIGHT, 2, 3), Some(0));
        assert_eq!(radio_group_key_target(VK_DOWN, 0, 3), Some(1));
        assert_eq!(radio_group_key_target(VK_LEFT, 0, 3), Some(2));
        assert_eq!(radio_group_key_target(VK_UP, 2, 3), Some(1));
    }

    #[test]
    fn home_and_end_jump_to_the_ends() {
        assert_eq!(radio_group_key_target(VK_HOME, 2, 3), Some(0));
        assert_eq!(radio_group_key_target(VK_END, 0, 3), Some(2));
    }

    #[test]
    fn other_keys_and_empty_groups_are_ignored() {
        assert_eq!(radio_group_key_target(VK_RETURN, 1, 3), None);
        assert_eq!(radio_group_key_target(VK_RIGHT, 0, 0), None);
        assert_eq!(radio_group_key_target(VK_LEFT, 7, 3), Some(0));
    }

    #[test]
    fn button_skins_follow_controls_tsx() {
        let neutral = skin(Variant::Neutral, Size::Md, false);
        assert_eq!((neutral.fill, neutral.border), (white(0.05), white(0.15)));
        assert_eq!((neutral.hover_fill, neutral.hover_border), (white(0.12), white(0.25)));
        let compact = skin(Variant::Neutral, Size::Compact, false);
        assert_eq!((compact.fill, compact.hover_fill, compact.hover_border), (white(0.06), white(0.1), white(0.15)));
        let danger = skin(Variant::Danger, Size::Sm, false);
        assert_eq!((danger.border.a, danger.hover_fill.a, danger.ink.rest), (0.4, 0.16, DANGER_SOFT));
        assert_eq!(skin(Variant::Danger, Size::Compact, false).hover_border.a, 0.4);
        let accent = skin(Variant::Accent, Size::Md, false);
        assert_eq!((accent.fill, accent.hover_border.a), (tinted(ACCENT_B, 0.12), 0.6));
        let dashed = skin(Variant::Dashed, Size::Md, false);
        assert!(dashed.dashed && dashed.ink == Ink { rest: white(0.65), hover: white(1.0) });
        assert_eq!(skin(Variant::Accent, Size::Md, true).opacity, 0.4);
        let off = skin(Variant::Danger, Size::Compact, true);
        assert_eq!((off.fill, off.border, off.opacity), (white(0.04), white(0.1), 1.0));
        assert_eq!(off.ink, Ink::fixed(white(0.3)));
    }

    #[test]
    fn chip_skins_brighten_the_inactive_label_on_hover() {
        let idle = chip_skin(false, false, false);
        assert_eq!((idle.border, idle.hover_fill, idle.ink.rest), (white(0.08), white(0.05), white(0.55)));
        assert_eq!(chip_skin(true, false, false).border, white(0.16));
        assert_eq!(chip_skin(true, true, false).border, white(0.22));
        assert_eq!(chip_skin(false, true, false).ink, Ink { rest: white(0.6), hover: white(0.85) });
        assert_eq!((chip_skin(false, true, true).opacity, chip_skin(false, false, true).opacity), (0.3, 1.0));
    }

    #[test]
    fn the_knob_moves_both_edges_and_the_leading_one_is_on_the_quicker_spring() {
        assert_eq!((knob_edges(false), knob_edges(true)), ((0.0, -22.0), (22.0, 0.0)));
        for (left, right) in [knob_edges(false), knob_edges(true)] {
            assert_eq!(44.0 + right - left, 22.0);
        }
        assert_eq!(knob_springs(true), [(Property::EdgeRight, EDGE_LEAD), (Property::EdgeLeft, EDGE_TRAIL)]);
        assert_eq!(knob_springs(false), [(Property::EdgeLeft, EDGE_LEAD), (Property::EdgeRight, EDGE_TRAIL)]);
        assert_eq!((52.0 - 4.0 - 26.0, 4.0 + KNOB_TRAVEL), (KNOB_TRAVEL, 25.0 + 1.0));
    }

    #[test]
    fn the_highlight_covers_the_picked_option_and_leads_with_the_edge_it_moves_toward() {
        let option = Rect { x: 64.0, y: 4.0, w: 58.0, h: 27.0 };
        assert_eq!(highlight_edges(option, 190.0), (64.0, -68.0));
        let right = edge_springs((4.0, -128.0), (64.0, -68.0));
        assert_eq!(right, [(Property::EdgeRight, -68.0, EDGE_LEAD), (Property::EdgeLeft, 64.0, EDGE_TRAIL)]);
        let left = edge_springs((64.0, -68.0), (4.0, -128.0));
        assert_eq!(left, [(Property::EdgeLeft, 4.0, EDGE_LEAD), (Property::EdgeRight, -128.0, EDGE_TRAIL)]);
        assert_eq!((segment_ink(true), segment_ink(false).rest), (Ink::fixed(white(1.0)), white(0.7)));
    }

    #[test]
    fn a_fixed_width_control_keeps_its_width_until_its_labels_need_more() {
        assert_eq!(segmented_width(300.0, &[70.2, 64.0, 38.0]), 300.0);
        assert_eq!(segmented_width(300.0, &[30.0, 8.0, 8.0, 15.0, 15.0]), 300.0);
        assert_eq!(segmented_width(200.0, &[70.2, 64.0, 38.0]), 71.0 + 64.0 + 38.0 + 3.0 * 28.0 + 8.0 + 6.0);
        assert_eq!(segmented_width(10.0, &[40.0]), 76.0);
        assert_eq!(segmented_width(10.0, &[]), 10.0);
    }

    // ------------ Slider Tests ------------
    // Clamping and snapping (halves round up, a zero step only clamps), the value under a pointer share, the fill's
    // share of the range, the keys' steps, and the knob's scale for the lens, a press and reduced motion.

    fn range(min: f32, max: f32, step: f32, value: f32) -> SliderProps {
        SliderProps { min, max, step, value, ..SliderProps::default() }
    }

    #[test]
    fn values_clamp_to_the_range_and_snap_to_the_step() {
        let fps = range(30.0, 240.0, 10.0, 60.0);
        assert_eq!(snap(&fps, 64.0), 60.0);
        assert_eq!(snap(&fps, 65.0), 70.0);
        assert_eq!(snap(&fps, 10.0), 30.0);
        assert_eq!(snap(&fps, 999.0), 240.0);
        let odd = range(0.0, 10.0, 4.0, 0.0);
        assert_eq!(snap(&odd, 9.0), 8.0);
        assert_eq!(snap(&odd, 10.0), 10.0);
        let below = range(-10.0, 10.0, 5.0, 0.0);
        assert_eq!(snap(&below, -2.5), 0.0);
        assert_eq!(snap(&below, -7.5), -5.0);
        let free = range(0.0, 1.0, 0.0, 0.5);
        assert_eq!((snap(&free, 0.37), snap(&free, -1.0)), (0.37, 0.0));
    }

    #[test]
    fn a_pointer_share_picks_the_snapped_value_under_it() {
        let quality = range(40.0, 100.0, 1.0, 90.0);
        assert_eq!(at_share(&quality, 0.0), 40.0);
        assert_eq!(at_share(&quality, 0.5), 70.0);
        assert_eq!(at_share(&quality, 1.0), 100.0);
        assert_eq!(at_share(&quality, -0.4), 40.0);
        assert_eq!(at_share(&quality, 1.7), 100.0);
        assert_eq!(at_share(&quality, 0.505), 70.0);
        assert_eq!(at_share(&quality, 0.51), 71.0);
    }

    #[test]
    fn the_fill_covers_the_shown_values_share_of_the_range() {
        let fps = range(30.0, 240.0, 10.0, 135.0);
        assert_eq!(percent(&fps, 135.0), 50.0);
        assert_eq!((percent(&fps, 0.0), percent(&fps, 500.0)), (0.0, 100.0));
        assert_eq!(percent(&range(5.0, 5.0, 1.0, 5.0), 5.0), 0.0);
    }

    #[test]
    fn keys_step_by_one_or_five_steps_and_jump_to_the_ends() {
        let fps = range(30.0, 240.0, 10.0, 60.0);
        assert_eq!(stepped(&fps, VK_RIGHT), Some(70.0));
        assert_eq!(stepped(&fps, VK_UP), Some(70.0));
        assert_eq!(stepped(&fps, VK_LEFT), Some(50.0));
        assert_eq!(stepped(&fps, VK_DOWN), Some(50.0));
        assert_eq!(stepped(&fps, VK_PRIOR), Some(110.0));
        assert_eq!(stepped(&fps, VK_NEXT), Some(30.0));
        assert_eq!(stepped(&fps, VK_HOME), Some(30.0));
        assert_eq!(stepped(&fps, VK_END), Some(240.0));
        assert_eq!(stepped(&fps, VK_RETURN), None);
        assert_eq!(stepped(&range(30.0, 240.0, 10.0, 240.0), VK_RIGHT), Some(240.0));
    }

    #[test]
    fn the_knob_is_a_lens_while_dragged_and_swells_on_a_press_unless_motion_is_reduced() {
        assert_eq!(knob_scale(true, true, false), LENS_SCALE);
        assert_eq!(knob_scale(true, false, true), LENS_SCALE);
        assert_eq!(knob_scale(false, true, false), PRESS_SCALE);
        assert_eq!(knob_scale(false, true, true), 1.0);
        assert_eq!(knob_scale(false, false, false), 1.0);
        assert_eq!((shown_number(0.1), shown_number(144.0)), (0.1, 144.0));
    }

    // ------------ Search Field Tests ------------
    // The frame's hairline turns to the accent on focus, its paddings leave the web's room plus the hairline, and the
    // field keeps the shared input's text and placeholder colours.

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

    // ------------ Panels Tests ------------
    // The sliver rule and its compact exception, where a growing fill's right edge starts, when a re-aimed sheen
    // starts, the card's paddings, and the group box tones.

    #[test]
    fn a_started_bar_shows_at_least_a_sliver_and_never_more_than_full() {
        assert_eq!(shown_width(0.0, false), 0.0);
        assert_eq!(shown_width(-4.0, false), 0.0);
        assert_eq!(shown_width(f32::NAN, false), 0.0);
        assert_eq!(shown_width(0.2, false), 1.5);
        assert_eq!(shown_width(0.2, true), 0.2);
        assert_eq!(shown_width(42.0, false), 42.0);
        assert_eq!(shown_width(140.0, true), 100.0);
    }

    #[test]
    fn a_growing_fill_starts_its_right_edge_where_the_old_fill_ended() {
        assert_eq!(reach(10.0, 60.0, 400.0, 0.0), -200.0);
        assert_eq!(reach(60.0, 10.0, 400.0, 0.0), 200.0);
        assert_eq!(reach(30.0, 60.0, 400.0, -40.0), -160.0);
        assert_eq!(reach(0.0, 1.5, 200.0, 0.0), -3.0);
    }

    #[test]
    fn a_re_aimed_sheen_waits_for_the_end_of_its_lap() {
        let lap = Duration::from_millis(1600);
        assert_eq!(until_lap_ends(Duration::ZERO, lap), lap);
        assert_eq!(until_lap_ends(Duration::from_millis(400), lap), Duration::from_millis(1200));
        assert_eq!(until_lap_ends(Duration::from_millis(3300), lap), Duration::from_millis(1500));
        assert_eq!(until_lap_ends(Duration::from_millis(5), Duration::ZERO), Duration::from_millis(1));
        assert_eq!(assets::shimmer(120.0).timed.ms, 1600);
    }

    #[test]
    fn cards_pad_as_their_kind_and_nested_rows_line_up_under_the_text() {
        assert_eq!(card_padding(false, false), Edges { top: 16.0, right: 20.0, bottom: 16.0, left: 20.0 });
        assert_eq!(card_padding(true, false).left, 20.0 + 36.0 + 12.0);
        assert_eq!(card_padding(true, true), Edges { top: 13.0, right: 16.0, bottom: 13.0, left: 16.0 });
    }

    #[test]
    fn group_boxes_are_faint_and_squarer_when_compact() {
        let plain = group_look(BoxProps::default());
        assert_eq!((plain.fill, plain.radius), (Fill::Solid(white(0.05)), Corners::all(9.0)));
        let compact = group_look(BoxProps { compact: true });
        assert_eq!((compact.fill, compact.radius), (Fill::Solid(white(0.045)), Corners::all(10.0)));
    }

    // ------------ Glass Page Tests ------------
    // The frame scrolls on its own, contained, with the hover bar, and the header keeps its hairline and spacing.

    #[test]
    fn the_header_sits_over_a_bottom_hairline_and_the_page_scrolls_contained() {
        let line = rule().border.map(|line| (line.width, line.color, line.sides.bottom, line.sides.top));
        assert_eq!(line, Some((1.0, white(0.1), true, false)));
        let style = header_style();
        assert_eq!((style.margin.bottom, style.padding.bottom, style.gap), (Dim::Px(28.0), 17.0, (20.0, 20.0)));
        assert!(style.wrap && style.align == Align::End && style.justify == Align::Between);
        assert_eq!((SCROLL.axis, SCROLL.bar, SCROLL.contain), (Axis::Vertical, Bar::Hover(6.0), true));
    }

    // ------------ Modals Tests ------------
    // Where a dialog grows from and how long it takes to shrink back, the dialog button tones, and the confirm body's
    // labels, focus and what closing it means; the size and manners of each dialog the root shows.

    #[test]
    fn a_dialog_grows_from_its_openers_centre_at_a_kept_scale() {
        let opener = Rect { x: 100.0, y: 50.0, w: 120.0, h: 40.0 };
        let grow = grow_from(Some(opener), (1000.0, 700.0), 420.0);
        assert_eq!(grow, Some(Grow { x: -340.0, y: -280.0, scale: 120.0 / 420.0 }));
        let tiny = Rect { w: 10.0, ..opener };
        assert_eq!(grow_from(Some(tiny), (1000.0, 700.0), 420.0).map(|grow| grow.scale), Some(0.15));
        let wide = Rect { w: 400.0, ..opener };
        assert_eq!(grow_from(Some(wide), (1000.0, 700.0), 420.0).map(|grow| grow.scale), Some(0.6));
        assert_eq!(grow_from(Some(Rect { w: 0.0, ..opener }), (1000.0, 700.0), 420.0), None);
        assert_eq!(grow_from(None, (1000.0, 700.0), 420.0), None);
    }

    #[test]
    fn shrinking_back_waits_for_the_pour_spring_and_at_least_the_fade() {
        assert_eq!(exit_ms(None), 140);
        let far = exit_ms(Some(Grow { x: -340.0, y: -280.0, scale: 0.3 }));
        if reduced() {
            assert_eq!(far, 140);
        } else {
            assert!(far > 300 && far < LONGEST_MS, "{far}");
        }
    }

    #[test]
    fn the_dialog_buttons_follow_the_modal_button_styles() {
        let secondary = tone_look(Tone::Secondary);
        assert_eq!(
            (secondary.fill, secondary.hover, secondary.ink.rest, secondary.pad_x),
            (white(0.0), white(0.08), white(0.7), 16.0)
        );
        let primary = tone_look(Tone::Primary);
        assert_eq!(
            (primary.fill, primary.hover, primary.ink, primary.weight),
            (white(1.0), white(0.9), Ink::fixed(black(1.0)), 600)
        );
        assert_eq!(Tone::default(), Tone::Secondary);
        assert_eq!(dialog_look().blur, 20.0);
        assert_eq!(dialog_look().radius, Corners::all(9.0));
    }

    #[test]
    fn a_confirm_without_a_cancel_label_is_a_notice_and_labels_fall_back_to_common() {
        let props =
            ConfirmProps { title: "Remove?".into(), message: "Gone for good.".into(), ..ConfirmProps::default() };
        assert_eq!(cancel_props(&props).map(|button| button.label), Some(text::t("common.cancel")));
        assert_eq!(confirm_props(&props).label, text::t("common.confirm"));
        assert_eq!(confirm_props(&props).tone, Tone::Primary);
        let danger = ConfirmProps { danger: true, confirm_label: Some("Delete".into()), ..props.clone() };
        assert_eq!((confirm_props(&danger).tone, confirm_props(&danger).label.as_str()), (Tone::Primary, "Delete"));
        let notice = ConfirmProps { cancel_label: Some(None), ..props.clone() };
        assert!(notice.notice() && cancel_props(&notice).is_none());
        let named = ConfirmProps { cancel_label: Some(Some("Keep".into())), ..props.clone() };
        assert_eq!(cancel_props(&named).map(|button| button.label), Some("Keep".to_string()));
        assert!(!named.notice());
        assert!(extra_props(&props).is_none());
        let extra = ConfirmProps { extra_label: Some("Keep running in tray".into()), danger: true, ..props };
        let button = extra_props(&extra).expect("a second choice");
        assert_eq!((button.label.as_str(), button.tone), ("Keep running in tray", Tone::Secondary));
        assert!(!extra.notice() && cancel_props(&extra).is_some(), "a second choice keeps Cancel");
    }

    #[test]
    fn a_store_confirm_carries_its_second_choice_into_the_body() {
        let confirm = Confirm {
            title: "Quit?".into(),
            message: "Work runs.".into(),
            confirm_label: Some("Quit anyway".into()),
            cancel_label: None,
            danger: true,
            on_confirm: Rc::new(|_, _| {}),
        };
        assert_eq!(confirm_of(&confirm, &[], None).extra_label, None);
        let nothing: store::Run = Rc::new(|_, _| {});
        let extra = ConfirmExtra { label: "Keep running in tray".into(), run: nothing.clone(), on_cancel: nothing };
        let props = confirm_of(&confirm, &[], Some(&extra));
        assert_eq!((props.extra_label.as_deref(), props.danger), (Some("Keep running in tray"), true));
    }

    #[test]
    fn each_dialog_has_its_width_and_only_install_rises() {
        let frame = |wanted: StoreModal| {
            let props = frame_of(&wanted);
            (props.width, props.grow, props.dismiss_on_backdrop)
        };
        assert_eq!(frame(StoreModal::Install(GameId::Wuwa)), (780.0, false, true));
        assert!(reads().meets(Changed::MODAL) && reads().meets(Changed::NOW));
    }

    // ------------ Crossfade Media Tests ------------
    // How the layer stack shows, keeps, waits for waves, prunes and fails layers, plain and quick. Nothing under a wave
    // goes before its circle has passed the farthest corner.

    fn src(key: &'static str) -> MediaSrc {
        MediaSrc::Image(Source::Embedded { key, bytes: &[] })
    }

    fn wave(at: u64) -> Option<Wave> {
        Some(Wave { x: 30.0, y: 140.0, r: 1600.0, at })
    }

    fn pushed(step: Step) -> (u32, Vec<u32>) {
        match step {
            Step::Push { id, dropped } => (id, dropped),
            other => panic!("expected a push, got {other:?}"),
        }
    }

    fn ids(stack: &Stack) -> Vec<u32> {
        stack.layers.iter().map(|layer| layer.id).collect()
    }

    #[test]
    fn the_first_layer_shows_at_once_and_later_ones_fade_over_one_ready_layer() {
        let (mut stack, now) = (Stack::default(), Instant::now());
        assert_eq!(pushed(stack.change(&src("a"), wave(1), false, now)), (1, vec![]));
        assert_eq!(stack.layer(1).map(|layer| layer.wave), Some(None));
        assert!(!stack.fades(1));
        assert!(stack.ready(1, now) && !stack.ready(1, now));
        assert_eq!(stack.change(&src("a"), None, false, now), Step::Same);
        assert_eq!(pushed(stack.change(&src("b"), None, false, now)), (2, vec![]));
        assert!(stack.fades(2));
        assert_eq!(pushed(stack.change(&src("c"), None, false, now)), (3, vec![2]));
        assert_eq!(ids(&stack), [1, 3]);
        assert_eq!(pushed(stack.change(&src("d"), None, true, now)), (4, vec![3]));
        assert!(!stack.fades(4));
    }

    #[test]
    fn a_wave_keeps_two_ready_layers_and_is_used_once() {
        let (mut stack, now) = (Stack::default(), Instant::now());
        for (id, key) in [(1, "a"), (2, "b")] {
            pushed(stack.change(&src(key), None, false, now));
            stack.ready(id, now);
        }
        assert_eq!(ids(&stack), [1, 2]);
        assert_eq!(pushed(stack.change(&src("c"), wave(7), false, now)), (3, vec![]));
        assert_eq!(stack.layer(3).and_then(|layer| layer.wave), wave(7));
        assert!(stack.ready(3, now));
        let later = now + Duration::from_secs(1);
        assert_eq!(pushed(stack.change(&src("d"), wave(7), false, later)), (4, vec![1, 2]));
        assert_eq!(stack.layer(4).and_then(|layer| layer.wave), None);
        let mut quiet = Stack::default();
        pushed(quiet.change(&src("a"), None, false, now));
        quiet.ready(1, now);
        assert_eq!(pushed(quiet.change(&src("b"), wave(9), true, now)), (2, vec![]));
        assert_eq!((quiet.layer(2).and_then(|layer| layer.wave), quiet.used_wave), (None, None));
    }

    #[test]
    fn a_change_during_a_wave_waits_for_its_reveal_or_gives_up_after_four_seconds() {
        let (mut stack, now) = (Stack::default(), Instant::now());
        pushed(stack.change(&src("a"), None, false, now));
        stack.ready(1, now);
        pushed(stack.change(&src("b"), wave(1), false, now));
        assert_eq!(
            stack.change(&src("c"), None, false, now + Duration::from_secs(1)),
            Step::Wait(Duration::from_secs(3))
        );
        let stuck = now + GIVE_UP;
        assert_eq!(pushed(stack.change(&src("c"), None, false, stuck)), (3, vec![2]));
        let mut waved = Stack::default();
        pushed(waved.change(&src("a"), None, false, now));
        waved.ready(1, now);
        pushed(waved.change(&src("b"), wave(2), false, now));
        waved.ready(2, now);
        let soon = now + Duration::from_millis(500);
        assert_eq!(waved.change(&src("c"), None, false, soon), Step::Wait(Duration::from_millis(250)));
        assert!(waved.pending(&src("c")) && !waved.pending(&src("b")));
        let after = now + Duration::from_millis(750);
        assert_eq!(pushed(waved.change(&src("c"), None, false, after)), (3, vec![1]));
        assert_eq!(pushed(waved.change(&src("d"), wave(3), false, after)), (4, vec![3]));
        assert_eq!(waved.layer(4).and_then(|layer| layer.wave), wave(3));
    }

    #[test]
    fn nothing_under_a_wave_goes_before_its_circle_has_passed_the_farthest_corner() {
        let reveal = Duration::from_millis(u64::from(WAVE.ms));
        assert!(HOLD >= reveal + Duration::from_millis(250) && WAVE.curve.y(1.0) == 1.0);
        let (mut stack, now) = (Stack::default(), Instant::now());
        pushed(stack.change(&src("a"), None, false, now));
        stack.ready(1, now);
        pushed(stack.change(&src("b"), wave(1), false, now));
        let ready = now + Duration::from_millis(40);
        stack.ready(2, ready);
        for ms in [0, 375, 700, 749] {
            let at = ready + Duration::from_millis(ms);
            assert_eq!(stack.change(&src("c"), None, false, at), Step::Wait(reveal - Duration::from_millis(ms)));
            assert_eq!(ids(&stack), [1, 2]);
        }
        assert_eq!(pushed(stack.change(&src("c"), None, false, ready + reveal)), (3, vec![1]));
    }

    #[test]
    fn a_ready_layer_prunes_what_is_under_it_and_failures_reveal_or_drop() {
        let (mut stack, now) = (Stack::default(), Instant::now());
        for (id, key) in [(1, "a"), (2, "b")] {
            pushed(stack.change(&src(key), None, false, now));
            stack.ready(id, now);
        }
        pushed(stack.change(&src("c"), wave(4), false, now));
        assert_eq!(stack.prune(2), vec![1]);
        assert_eq!(stack.prune(2), Vec::<u32>::new());
        assert_eq!(stack.prune(9), Vec::<u32>::new());
        assert_eq!(stack.fail(3, true), Failure::Dropped(src("c")));
        assert!(stack.busy.is_none() && ids(&stack) == [2]);
        assert_eq!(stack.fail(3, true), Failure::Gone);
        pushed(stack.change(&src("d"), None, false, now));
        assert_eq!(stack.fail(4, false), Failure::Reveal);
        assert!(stack.ready(4, now));
        assert_eq!(stack.prune(4), vec![2]);
        assert_eq!(ids(&stack), [4]);
    }

    #[test]
    fn a_quick_stack_keeps_what_still_fades_under_a_new_layer_and_drops_what_never_showed() {
        let (mut stack, now) = (Stack { quick: true, ..Stack::default() }, Instant::now());
        pushed(stack.change(&src("a"), None, false, now));
        stack.ready(1, now);
        pushed(stack.change(&src("b"), None, false, now));
        stack.ready(2, now);
        let mid = now + Duration::from_millis(50);
        assert_eq!(pushed(stack.change(&src("c"), None, false, mid)), (3, vec![]));
        assert_eq!(ids(&stack), [1, 2, 3]);
        stack.ready(3, mid);
        let after = mid + Duration::from_millis(u64::from(QUICK.ms));
        assert_eq!(pushed(stack.change(&src("d"), None, false, after)), (4, vec![1, 2]));
        assert_eq!(stack.showing(), None);
        stack.ready(4, after);
        assert_eq!(stack.showing(), Some(&src("d")));
        pushed(stack.change(&src("e"), None, false, after));
        assert_eq!(pushed(stack.change(&src("f"), None, false, after)), (6, vec![5]));
        assert_eq!(ids(&stack), [3, 4, 6]);
    }
}
