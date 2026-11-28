// ------------ Panels ------------
// The building blocks of settings-style pages, shared with the overlay: the progress bar and its sheen, the setting
// card, the boxes and headings that group them, and the loading pulse and spinner.

use std::time::{Duration, Instant};

use peebify_ui::event::{Access, Event, Hit, Input, Role, Value};
use peebify_ui::look::{Align, BoxLook, Clip, Content, Corners, Dim, Direction, Edges, Fill, Position, Style};
use peebify_ui::motion::reduced;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::stage::Stage;
use peebify_ui::text::LineHeight;
use peebify_ui::Color;

use super::{flow, label, plain_box, plain_text, plant_icon, plate, Icon};
use crate::views::app::Cx;
use crate::views::lib::icons::LOADER_2;
use crate::views::lib::motion::{self, LINEAR, PULSE};
use crate::views::theme::{self, black, hairline, white, DANGER_SOFT, RADIUS_TILE, RADIUS_UI};

const SLIVER: f32 = 1.5;
const WIDTH_MS: u32 = 150;
const COMPACT_RADIUS: f32 = 3.0;
const MEASURE: f32 = 56.0;
const ROOM: f32 = 100_000.0;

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
                scene.animate(self.fill, &[(Property::EdgeRight, 0.0)], motion::css_curve(LINEAR, WIDTH_MS));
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
            let fill = BoxLook { fill: theme::progress_fill(), radius: Corners::all(radius), ..BoxLook::default() };
            (BoxLook { radius: Corners::all(radius), ..theme::progress_track() }, fill)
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
            let node = scene.add(parent, Content::Box(BoxLook { fill: theme::shimmer(), ..BoxLook::default() }));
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
                            let lap = Duration::from_millis(u64::from(motion::shimmer(rect.w).timed.ms));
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
        let lap = motion::shimmer(self.width);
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
        let mut title = label(&props.title, theme::sans(size, 500), tint);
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
                    (12.5, theme::LEADING_SNUG, 4.0)
                };
                let room = MEASURE * measure;
                let mut look = label(text, theme::sans(size, 400), white(0.55));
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
    Stage::of(cx.ui).measure(&label("0", theme::sans(size, 400), white(1.0)), 1.0).width.max(1.0)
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
        let mut look = label(&props.label, theme::sans(size, weight), white(0.55));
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
                scene.set_content(node, Content::Text(label(hint, theme::sans(12.0, 400), white(0.55))));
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

// ------------ Tests ------------
// The sliver rule and its compact exception, where a growing fill's right edge starts, when a re-aimed sheen starts,
// the card's paddings, and the group box tones.

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(motion::shimmer(120.0).timed.ms, 1600);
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
}
