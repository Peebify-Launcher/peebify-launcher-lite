// ------------ Slider ------------
// A slider with labelled tick marks and a live value: drag it or use the keyboard, and a dragged value is only saved
// when you let go. The overlay uses the compact one: a thin bar with no knob, value or ticks.

use peebify_ui::event::{Access, Action, Cursor, Event, Focus, Hit, Input, Phase, Role, Value};
use peebify_ui::focus;
use peebify_ui::glass::GlassLook;
use peebify_ui::look::{Align, BoxLook, Content, Corners, Dim, Direction, Edges, Position, Shadow, Style};
use peebify_ui::motion::reduced;
use peebify_ui::scene::{NodeId, Property, Scene};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_UP,
};

use super::{flow, label, plain_box, plate};
use crate::views::app::Cx;
use crate::views::lib::i18n::{tv, Arg};
use crate::views::lib::motion::{self, HOVER_MS, SPRING_JELLY};
use crate::views::theme::{self, black, pill, white, Recipe};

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
        let value_text = scene.add(self.node, Content::Text(label("", theme::sans(12.5, 500), white(0.85))));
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
            let look = label(text, theme::sans(12.5, 500), white(0.85));
            scene.set_content(value_text, Content::Text(peebify_ui::text::TextLook { tabular: true, ..look }));
        }
        scene.set_content(self.track, Content::Box(BoxLook { radius: pill(TRACK), ..theme::progress_track() }));
        scene.set_style(self.track, Style { size: (Dim::Auto, Dim::Px(TRACK)), ..flow() });
        let fill = BoxLook { fill: theme::progress_fill(), radius: pill(TRACK), ..BoxLook::default() };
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
            let text = scene.add(row, Content::Text(label(tick, theme::sans(11.0, 400), white(0.55))));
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
        let look = GlassLook { radius: Corners::all(half), ..theme::glass(Recipe::Lens) };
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
            let fade = motion::css(HOVER_MS);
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

// ------------ Tests ------------
// Clamping and snapping (halves round up, a zero step only clamps), the value under a pointer share, the fill's
// share of the range, the keys' steps, and the knob's scale for the lens, a press and reduced motion.

#[cfg(test)]
mod tests {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RETURN;

    use super::*;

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
}
