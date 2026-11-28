// ------------ Controls ------------
// The small input controls the launcher and the overlay share: buttons and filter chips, the on/off switch, and the
// segmented control with its arrow key rule.

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role};
use peebify_ui::focus;
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Position, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Spring;
use peebify_ui::stage::Stage;
use peebify_ui::text::LineHeight;
use peebify_ui::{Color, Rect};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_RIGHT, VK_UP};

use super::tooltip::{Hint, HintProps, Placement};
use super::{activated, flow, glyph, ink_to, label, lit, name_of, pad, plain_box, plant_icon, plate, pressable};
use super::{Icon, Ink};
use crate::views::app::Cx;
use crate::views::lib::motion::{self, EDGE_LEAD, EDGE_TRAIL, HOVER_MS};
use crate::views::theme::{self, black, white, ACCENT_B, DANGER_SOFT, RED};
use crate::views::theme::{RADIUS_KEY, RADIUS_SMALL, RADIUS_TILE, RADIUS_UI};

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
        let label = scene.add(node, Content::Text(label("", theme::sans(13.0, 500), white(1.0))));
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
        let (padding, height) = match props.size {
            Size::Md => (pad(17.0, 10.0), Dim::Auto),
            Size::Sm => (pad(15.0, 1.0), Dim::Px(34.0)),
            Size::Compact => (pad(13.0, 8.0), Dim::Auto),
        };
        let stacked = compact && props.icon.is_some();
        let style = Style {
            direction: if stacked { Direction::Column } else { Direction::Row },
            align: if stacked { Align::Start } else { Align::Center },
            justify: Align::Center,
            gap: (if compact { 0.0 } else { 8.0 }, 0.0),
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
        let font = if props.size == Size::Compact { theme::sans(12.0, 500) } else { theme::sans(13.0, 500) };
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
        let label = scene.add(button, Content::Text(label("", theme::sans(12.5, 500), white(1.0))));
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
        let font = if self.props.compact { theme::sans(12.0, 500) } else { theme::sans(12.5, 500) };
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
                Some(_) => scene.animate(self.knob, &[(Property::Opacity, opacity)], motion::css(HOVER_MS)),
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
        .map(|(_, text)| Stage::of(cx.ui).measure(&label(text, theme::sans(13.0, 500), white(1.0)), 1.0).width)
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
                let label = scene.add(node, Content::Text(label("", theme::sans(13.0, 500), white(1.0))));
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
            let font = theme::sans(12.0, if active { 600 } else { 500 });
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
            (plate(white(0.0), None, RADIUS_KEY), plate(hover, None, RADIUS_KEY), style, theme::sans(13.0, 500))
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

// ------------ Tests ------------
// The radio keys as controls.test.ts checks them, the button and chip skins, the knob's two edges and which spring
// leads, and the highlight's edges from an option's place.

#[cfg(test)]
mod tests {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;

    use super::*;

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
}
