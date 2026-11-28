// ------------ Expand Up ------------
// A button on the Home screen that opens a panel upwards from itself, like the playtime pill. Escape closes it and
// gives the focus back to its button; a press outside closes it too.

use std::time::Instant;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, LayerId, Role};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{Align, Clip, Content, Corners, Dim, Direction, Display, Edges, Position, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::{Driven, Motion};
use peebify_ui::{focus, window, Rect};

use super::popover_menu::{light, menu_panel, plant_highlight, refocus};
use super::{activated, flow, glyph, label, plain_box, plain_text, plant_icon, plate, pressable, Icon};
use crate::views::app::Cx;
use crate::views::lib::icons::CHEVRON_UP;
use crate::views::lib::motion::{Collapse, COLLAPSE, SPRING_THUMB};
use crate::views::theme::{self, white, RADIUS_TILE, RADIUS_UI, Z_PANEL};

const SLOT: f32 = 46.0;
const SLACK: f32 = 0.5;
const ROOM: f32 = 32.0;

// ------------ The Slot ------------
// A fixed slot the trigger's height, whose glass block grows upwards so the trigger stays where it is.
// The default trigger is an icon tile, a label and a turning chevron; a custom one is planted into button.

#[derive(Clone, Debug, PartialEq)]
pub enum Trigger {
    Labelled { icon: Icon, label: String },
    Custom { gap: f32, pad: f32 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExpandProps {
    pub width: Dim,
    pub trigger: Trigger,
}

struct Labelled {
    tile: NodeId,
    icon: NodeId,
    label: NodeId,
    chevron: NodeId,
}

pub struct ExpandUp {
    pub node: NodeId,
    pub button: NodeId,
    block: NodeId,
    parts: Parts,
    rise: Rise,
    highlight: NodeId,
    labelled: Option<Labelled>,
    layer: Option<LayerId>,
    props: ExpandProps,
}

// Tells whether one box lies inside another, allowing half a pixel of slack.
pub fn within(outer: Rect, inner: Rect) -> bool {
    inner.x >= outer.x - SLACK
        && inner.y >= outer.y - SLACK
        && inner.x + inner.w <= outer.x + outer.w + SLACK
        && inner.y + inner.h <= outer.y + outer.h + SLACK
}

impl ExpandUp {
    // Plants the slot, its glass block, the hidden contents and the trigger button.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: ExpandProps) -> ExpandUp {
        let Some(scene) = cx.scene() else {
            let parts = Parts { body: parent, room: parent, shell: parent };
            let (node, button, block, highlight, rise) = (parent, parent, parent, parent, Rise::default());
            return ExpandUp { node, button, block, parts, rise, highlight, labelled: None, layer: None, props };
        };
        let node = scene.add(parent, Content::Group);
        let block = scene.add(node, Content::Glass(menu_panel()));
        let inner = scene.add(block, Content::Group);
        let parts = plant_parts(scene, inner);
        let button = scene.add(inner, plain_box());
        let highlight = plant_highlight(scene, button, Edges::all(4.0));
        let inset = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
        let (column, rim) = (Direction::Column, Edges::all(1.0));
        let pinned = Style { position: Position::Absolute, inset, direction: column, padding: rim, ..Style::default() };
        scene.set_style(block, pinned);
        scene.set_style(inner, Style { direction: column, ..flow() });
        scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
        scene.set_input(button, pressable(Focus::Stop, false));
        let rise = Rise::default();
        let (labelled, layer) = (None, None);
        let mut expand =
            ExpandUp { node, button, block, parts, rise, highlight, labelled, layer, props: props.clone() };
        expand.dress(scene, props, true);
        expand
    }

    // Returns the node the owner plants the panel's contents into.
    pub fn body(&self) -> NodeId {
        self.parts.body
    }

    // Tells whether the panel is open or opening.
    pub fn is_open(&self) -> bool {
        self.rise.open
    }

    // Restyles the slot and trigger when the props change.
    pub fn set(&mut self, cx: &mut Cx, props: ExpandProps) {
        if props == self.props {
            return;
        }
        if let Some(scene) = cx.scene() {
            let rebuilt = std::mem::discriminant(&props.trigger) != std::mem::discriminant(&self.props.trigger);
            self.dress(scene, props, rebuilt);
        }
    }

    // Runs the rise and opens or closes on a press or dismissal, returning the new open state.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<bool> {
        match event {
            Event::Sized { node, rect } if *node == self.parts.body => {
                let writes = self.rise.measured(rect.h, cx.now, scale_of(cx));
                self.apply(cx, writes);
                None
            }
            Event::Frame(now) if self.rise.moving => {
                let writes = self.rise.frame(*now, scale_of(cx));
                self.apply(cx, writes);
                None
            }
            Event::Hover { node, on } if *node == self.button => {
                if let Some(scene) = cx.scene() {
                    light(scene, self.highlight, *on);
                }
                None
            }
            Event::Dismiss(layer) if self.layer == Some(*layer) => {
                let inside = cx.scene().is_some_and(|scene| self.holds_focus(scene));
                self.close(cx);
                if inside {
                    refocus(cx, self.button);
                }
                Some(false)
            }
            _ if activated(cx, self.button, event) => {
                let open = !self.rise.open;
                if open {
                    self.open(cx);
                } else {
                    self.close(cx);
                }
                Some(open)
            }
            _ => None,
        }
    }

    // Starts closing the panel and drops its layer; does nothing when already closed.
    pub fn close(&mut self, cx: &mut Cx) {
        if !self.rise.open {
            return;
        }
        let writes = self.rise.go(false, cx.now, scale_of(cx));
        self.apply(cx, writes);
        if let Some(scene) = cx.scene() {
            if let Some(layer) = self.layer.take() {
                layer::close_layer(scene, layer);
            }
            self.turn(scene, false);
        }
    }

    // Stops the rise, closes its layer and removes the slot at once.
    pub fn remove(mut self, cx: &mut Cx) {
        let writes = self.rise.stop();
        self.apply(cx, writes);
        if let Some(scene) = cx.scene() {
            if let Some(layer) = self.layer.take() {
                layer::close_layer(scene, layer);
            }
            scene.remove(self.node);
        }
    }

    // Starts the rise and opens a layer that closes on Escape or a press outside.
    fn open(&mut self, cx: &mut Cx) {
        let writes = self.rise.go(true, cx.now, scale_of(cx));
        self.apply(cx, writes);
        if let Some(scene) = cx.scene() {
            let (layer, _) =
                layer::open_layer(scene, Z_PANEL, Dismiss { escape: true, outside: true, viewport: false });
            layer::hold_inside(scene, layer, self.node);
            self.layer = Some(layer);
            self.turn(scene, true);
        }
    }

    // Carries out the rise's writes on the scene and the frame clock.
    fn apply(&self, cx: &mut Cx, writes: Vec<Write>) {
        for write in writes {
            if let Write::Frames(on) = write {
                cx.frames(on);
            } else if let Some(scene) = cx.scene() {
                self.parts.write(scene, write);
            }
        }
    }

    // Tells whether the focus is on the trigger or inside the open block.
    fn holds_focus(&self, scene: &Scene) -> bool {
        let Some(focused) = focus::focused(scene) else {
            return false;
        };
        let rects = scene.bounds(self.block).zip(scene.bounds(focused));
        focused == self.button || rects.is_some_and(|(block, node)| within(block, node))
    }

    // Sets the trigger's expanded state and turns its chevron.
    fn turn(&self, scene: &mut Scene, open: bool) {
        scene.set_access(self.button, Access { expanded: Some(open), ..Access::new(Role::Button, &self.name()) });
        if let Some(labelled) = &self.labelled {
            scene.animate(labelled.chevron, &[(Property::Rotation, if open { 180.0 } else { 0.0 })], SPRING_THUMB);
        }
    }

    // Returns the trigger's spoken name, empty for a custom trigger.
    fn name(&self) -> String {
        match &self.props.trigger {
            Trigger::Labelled { label, .. } => label.clone(),
            Trigger::Custom { .. } => String::new(),
        }
    }

    // Sizes the slot and trigger row and replants the labelled trigger when its kind changed.
    fn dress(&mut self, scene: &mut Scene, props: ExpandProps, rebuilt: bool) {
        let (gap, pad) = match &props.trigger {
            Trigger::Labelled { .. } => (10.0, 13.0),
            Trigger::Custom { gap, pad } => (*gap, *pad),
        };
        let slot = Style { size: (props.width, Dim::Px(SLOT)), shrink: 0.0, ..flow() };
        scene.set_style(self.node, slot);
        let row = Style {
            direction: Direction::Row,
            align: Align::Center,
            gap: (gap, 0.0),
            padding: Edges { top: 0.0, right: pad, bottom: 0.0, left: pad },
            size: (Dim::Auto, Dim::Px(SLOT)),
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(self.button, row);
        if rebuilt {
            if let Some(old) = self.labelled.take() {
                for node in [old.tile, old.label, old.chevron] {
                    scene.remove(node);
                }
            }
            if let Trigger::Labelled { icon, .. } = &props.trigger {
                self.labelled = Some(plant_labelled(scene, self.button, *icon));
            }
        }
        if let (Some(labelled), Trigger::Labelled { icon, label: text }) = (&self.labelled, &props.trigger) {
            scene.set_content(labelled.icon, Content::Path(glyph(icon.shape, white(0.7))));
            let mut look = label(text, theme::sans(13.0, 500), white(1.0));
            look.trim = Trim::Ellipsis;
            scene.set_content(labelled.label, Content::Text(look));
        }
        self.props = props;
        self.turn(scene, self.rise.open);
    }
}

// Returns the window's display scale.
fn scale_of(cx: &mut Cx) -> f32 {
    window::scale(cx.ui, cx.window)
}

// Plants the default trigger's icon tile, label and chevron.
fn plant_labelled(scene: &mut Scene, button: NodeId, icon: Icon) -> Labelled {
    let tile = scene.add(button, Content::Box(plate(white(0.07), None, RADIUS_TILE)));
    let middle = Align::Center;
    let side = (Dim::Px(28.0), Dim::Px(28.0));
    scene.set_style(tile, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
    let icon = plant_icon(scene, tile, Icon { size: 15.0, ..icon }, white(0.7));
    let label = scene.add(button, plain_text());
    scene.set_style(label, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let chevron = plant_icon(scene, button, Icon { shape: CHEVRON_UP, size: 16.0, spin: false }, white(0.45));
    for node in [tile, chevron] {
        scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    }
    scene.set(chevron, Property::Rotation, 0.0);
    Labelled { tile, icon, label, chevron }
}

// ------------ The Rise ------------
// The contents are laid out once at full height; only an empty shell inside the glass changes height.
// The contents slide by whole pixels so text keeps its sub-pixel phase; the first opening waits for their height.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Write {
    Shown(bool),
    Shell(f32),
    Offset(f32),
    Fade(f32, Motion),
    Frames(bool),
}

pub struct Parts {
    body: NodeId,
    room: NodeId,
    shell: NodeId,
}

pub struct Rise {
    height: Driven,
    full: Option<f32>,
    open: bool,
    moving: bool,
    waiting: bool,
    placed: (f32, f32),
}

// Splits a rise height into the shell height and the whole-pixel offset of the contents.
pub fn rise_at(full: f32, at: f32, scale: f32) -> (f32, f32) {
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let hidden = ((full - at.max(0.0)) * scale).round() / scale;
    ((full - hidden).max(0.0), hidden)
}

// Returns the shell's style at the given height.
fn shell_style(height: f32) -> Style {
    Style { size: (Dim::Auto, Dim::Px(height)), shrink: 0.0, ..flow() }
}

// Returns the style of the room pinned above the trigger, hidden while closed.
fn room_style(shown: bool) -> Style {
    let inset = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(SLOT), left: Dim::Px(0.0) };
    Style {
        display: if shown { Display::Flex } else { Display::None },
        position: Position::Absolute,
        inset,
        direction: Direction::Column,
        padding: Edges { top: ROOM, ..Edges::all(0.0) },
        ..Style::default()
    }
}

// Plants the shell, the room and the watched contents body, hidden at first.
fn plant_parts(scene: &mut Scene, inner: NodeId) -> Parts {
    let shell = scene.add(inner, Content::Group);
    let room = scene.add(inner, Content::Group);
    let body = scene.add(room, Content::Group);
    scene.set_style(shell, shell_style(0.0));
    scene.set_style(room, room_style(false));
    scene.set_clip(room, Clip::Rounded(Corners::default()));
    scene.set_style(body, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
    scene.watch_size(body, true);
    scene.set(body, Property::Opacity, 0.0);
    Parts { body, room, shell }
}

impl Parts {
    // Applies one rise write to the room, shell or contents.
    fn write(&self, scene: &mut Scene, write: Write) {
        match write {
            Write::Shown(shown) => scene.set_style(self.room, room_style(shown)),
            Write::Shell(height) => scene.set_style(self.shell, shell_style(height)),
            Write::Offset(hidden) => scene.set(self.body, Property::OffsetY, hidden),
            Write::Fade(opacity, fade) => scene.animate(self.body, &[(Property::Opacity, opacity)], fade),
            Write::Frames(_) => {}
        }
    }
}

impl Default for Rise {
    // Returns a closed rise that has not measured its contents yet.
    fn default() -> Rise {
        Rise {
            height: Driven::new(0.0),
            full: None,
            open: false,
            moving: false,
            waiting: false,
            placed: (0.0, f32::NAN),
        }
    }
}

impl Rise {
    // Starts opening or closing, waiting for the contents' height if it is not known yet.
    pub fn go(&mut self, open: bool, now: Instant, scale: f32) -> Vec<Write> {
        if open == self.open {
            return Vec::new();
        }
        let resting = !self.moving && !self.waiting;
        self.open = open;
        let mut writes = if open { vec![Write::Shown(true)] } else { Vec::new() };
        let Some(full) = self.full else {
            self.waiting = open;
            if !open {
                writes.push(Write::Shown(false));
            }
            return writes;
        };
        if resting {
            self.height = Driven::new(if open { 0.0 } else { full });
        }
        self.begin(full, now, scale, &mut writes);
        writes
    }

    // Takes the contents' height, starting a waiting opening or following a new height.
    pub fn measured(&mut self, height: f32, now: Instant, scale: f32) -> Vec<Write> {
        let changed = self.full != Some(height);
        self.full = Some(height);
        let mut writes = Vec::new();
        if self.waiting {
            self.waiting = false;
            self.height = Driven::new(0.0);
            self.begin(height, now, scale, &mut writes);
        } else if changed && self.open && self.moving {
            self.height.go(height, Collapse::height(true), now);
        } else if changed && self.open {
            self.place(height, height, scale, &mut writes);
        }
        writes
    }

    // Moves the shell and contents for one frame and stops the frame clock once settled.
    pub fn frame(&mut self, now: Instant, scale: f32) -> Vec<Write> {
        let mut writes = Vec::new();
        let Some(full) = self.full.filter(|_| self.moving) else {
            return writes;
        };
        if !self.height.settled(now) {
            self.place(full, self.height.at(now), scale, &mut writes);
            return writes;
        }
        self.place(full, if self.open { full } else { 0.0 }, scale, &mut writes);
        if !self.open {
            writes.push(Write::Shown(false));
        }
        self.moving = false;
        writes.push(Write::Frames(false));
        writes
    }

    // Halts any rise in progress and stops the frame clock if it ran.
    pub fn stop(&mut self) -> Vec<Write> {
        self.waiting = false;
        if !self.moving {
            return Vec::new();
        }
        self.moving = false;
        vec![Write::Frames(false)]
    }

    // Starts the height spring and the fade, and turns on the frame clock.
    fn begin(&mut self, full: f32, now: Instant, scale: f32, writes: &mut Vec<Write>) {
        let (opacity, fade) = COLLAPSE.go(&mut self.height, self.open, full, now);
        writes.push(Write::Fade(opacity, fade));
        self.place(full, self.height.at(now), scale, writes);
        if !self.moving {
            self.moving = true;
            writes.push(Write::Frames(true));
        }
    }

    // Writes the shell height and offset only when they changed.
    fn place(&mut self, full: f32, at: f32, scale: f32, writes: &mut Vec<Write>) {
        let (shell, hidden) = rise_at(full, at, scale);
        if shell != self.placed.0 {
            writes.push(Write::Shell(shell));
        }
        if hidden != self.placed.1 {
            writes.push(Write::Offset(hidden));
        }
        self.placed = (shell, hidden);
    }
}

// ------------ Tests ------------
// What counts as focus inside the open block, and the rise: whole-pixel offsets, contents never laid again while the
// glass moves, nothing written once a frame changes nothing, and the first opening waiting for its measure.

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn rise() -> Rise {
        Rise::default()
    }

    fn run(rise: &mut Rise, from: Instant, scale: f32) -> Vec<Vec<Write>> {
        let mut frames = Vec::new();
        let mut at = from;
        while rise.moving && frames.len() < 600 {
            at += Duration::from_micros(16_667);
            frames.push(rise.frame(at, scale));
        }
        frames
    }

    fn whole(value: f32, scale: f32) -> bool {
        ((value * scale) - (value * scale).round()).abs() < 1e-3
    }

    #[test]
    fn a_node_is_inside_the_block_when_its_box_is_within_it() {
        let block = Rect { x: 100.0, y: 200.0, w: 240.0, h: 300.0 };
        assert!(within(block, Rect { x: 110.0, y: 210.0, w: 220.0, h: 40.0 }));
        assert!(within(block, block));
        assert!(within(block, Rect { x: 99.6, y: 200.0, w: 240.0, h: 300.4 }));
        assert!(!within(block, Rect { x: 90.0, y: 210.0, w: 40.0, h: 40.0 }));
        assert!(!within(block, Rect { x: 110.0, y: 480.0, w: 40.0, h: 40.0 }));
        assert_eq!(SLOT, 46.0);
    }

    #[test]
    fn the_contents_move_in_whole_pixels_and_meet_the_glass_top() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for full in [187.0, 187.4, 212.75] {
                for step in 0..=60 {
                    let at = full * 1.08 * step as f32 / 60.0;
                    let (shell, hidden) = rise_at(full, at, scale);
                    assert!(whole(hidden, scale), "{full} at {at} x{scale}: {hidden}");
                    assert!(shell >= 0.0);
                    if at > 1.0 {
                        assert!((shell + hidden - full).abs() < 1e-3, "{full} at {at}: {shell} + {hidden}");
                    }
                }
                assert_eq!(rise_at(full, full, scale), (full, 0.0));
            }
        }
        let (over, hidden) = rise_at(200.0, 206.4, 1.0);
        assert_eq!((over, hidden), (206.0, -6.0));
    }

    #[test]
    fn an_opening_never_lays_the_contents_out_again() {
        let (start, scale) = (Instant::now(), 1.25);
        let mut rise = rise();
        assert!(rise.measured(187.4, start, scale).is_empty());
        let opened = rise.go(true, start, scale);
        assert_eq!(opened.first(), Some(&Write::Shown(true)));
        assert!(opened.contains(&Write::Frames(true)));
        let frames = run(&mut rise, start, scale);
        assert!(frames.len() > 10 && !rise.moving, "{} frames", frames.len());
        let writes: Vec<Write> = frames.concat();
        assert!(!writes.iter().any(|write| matches!(write, Write::Shown(_) | Write::Fade(..))), "{writes:?}");
        for write in &writes {
            if let Write::Offset(hidden) = write {
                assert!(whole(*hidden, scale), "{hidden}");
            }
        }
        assert!(writes.iter().any(|write| matches!(write, Write::Offset(hidden) if *hidden < 0.0)));
        assert_eq!(writes.last(), Some(&Write::Frames(false)));
        assert_eq!(rise.placed, (187.4, 0.0));
    }

    #[test]
    fn a_frame_that_changes_nothing_writes_nothing() {
        let (start, scale) = (Instant::now(), 1.0);
        let mut rise = rise();
        rise.measured(200.0, start, scale);
        rise.go(true, start, scale);
        let frames = run(&mut rise, start, scale);
        let mut placed = (0.0f32, 200.0f32);
        for writes in &frames {
            for write in writes {
                match write {
                    Write::Shell(shell) => {
                        assert_ne!(*shell, placed.0);
                        placed.0 = *shell;
                    }
                    Write::Offset(hidden) => {
                        assert_ne!(*hidden, placed.1);
                        placed.1 = *hidden;
                    }
                    _ => {}
                }
            }
        }
        assert!(frames.iter().any(Vec::is_empty));
        assert!(rise.frame(start + Duration::from_secs(5), scale).is_empty());
    }

    #[test]
    fn the_first_opening_waits_for_the_measure_then_closes_back_out_of_sight() {
        let (start, scale) = (Instant::now(), 1.0);
        let mut rise = rise();
        assert_eq!(rise.go(true, start, scale), vec![Write::Shown(true)]);
        assert!(rise.waiting && !rise.moving);
        assert!(rise.frame(start, scale).is_empty());
        let later = start + Duration::from_millis(17);
        let began = rise.measured(150.0, later, scale);
        assert!(began.contains(&Write::Offset(150.0)) && began.contains(&Write::Frames(true)), "{began:?}");
        assert!(began.iter().any(|write| matches!(write, Write::Fade(opacity, _) if *opacity == 1.0)));
        run(&mut rise, later, scale);
        let closed = rise.go(false, start + Duration::from_secs(2), scale);
        assert!(closed.iter().any(|write| matches!(write, Write::Fade(opacity, _) if *opacity == 0.0)));
        let frames = run(&mut rise, start + Duration::from_secs(2), scale).concat();
        assert!(frames.contains(&Write::Shown(false)));
        assert_eq!(rise.placed, (0.0, 150.0));
        assert!(rise.go(true, start + Duration::from_secs(4), scale).contains(&Write::Frames(true)));
    }
}
