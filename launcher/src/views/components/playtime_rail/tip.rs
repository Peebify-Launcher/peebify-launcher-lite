// ------------ Playtime Chart Tip ------------
// The charts' tooltip: the launcher's bubble at the pointer, its body a column of rows (a day's date and total, then
// each game's coloured dash, time and name, or one slice's game with its share).

use peebify_ui::event::{Access, Event, Hit, Input, LayerId, Role};
use peebify_ui::input;
use peebify_ui::layer::{self, Dismiss, Place};
use peebify_ui::look::{Align, Content, Dim, Direction, Style};
use peebify_ui::runs::Run;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::window;
use peebify_ui::{Color, Rect};

use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{bubble_look, bubble_style};
use crate::views::components::ui::{flow, label, plate};
use crate::views::lib::motion::{self, TOOLTIP_BUD};
use crate::views::lib::scale_transition::rescaling;
use crate::views::theme::{self, white, Z_TOOLTIP};

const GAP: f32 = 12.0;
const EDGE: f32 = 8.0;
const BUD: f32 = 0.6;

// ------------ Tip Rows ------------
// A day's head line, its date dim and its total bold and white, and a game's line: a 10 by 2 px dash in its colour,
// the time in semibold, the name dim and, for a slice, the percent dimmer. Rows sit 3 px apart, a line's parts 7 px.

#[derive(Clone, Debug, PartialEq)]
pub(super) enum TipLine {
    Day { date: String, total: String },
    Game { color: Color, time: String, name: String, pct: Option<String> },
}

impl TipLine {
    // Returns the row as a screen reader hears it.
    fn spoken(&self) -> String {
        match self {
            TipLine::Day { date, total } => format!("{date} · {total}"),
            TipLine::Game { time, name, pct: Some(pct), .. } => format!("{time} {name} {pct}"),
            TipLine::Game { time, name, pct: None, .. } => format!("{time} {name}"),
        }
    }
}

// Returns every row as spoken text, one row per line.
pub(super) fn spoken(lines: &[TipLine]) -> String {
    lines.iter().map(TipLine::spoken).collect::<Vec<_>>().join("\n")
}

// Plants one non-shrinking piece of a tip row in the given weight and colour.
fn words(scene: &mut Scene, parent: NodeId, text: &str, weight: u16, color: Color) {
    let node = scene.add(parent, Content::Text(label(text, theme::sans(12.0, weight), color)));
    scene.set_style(node, Style { shrink: 0.0, ..flow() });
}

// Plants a tip row: a day's date with its bold total, or a game's dash, time, name and percent.
fn plant_line(scene: &mut Scene, parent: NodeId, line: &TipLine) {
    match line {
        TipLine::Day { date, total } => {
            let text = format!("{date} · {total}");
            let mut look = label(&text, theme::sans(12.0, 500), white(0.6));
            let range = text.len() - total.len()..text.len();
            look.runs = vec![Run { range, weight: Some(600), color: Some(white(1.0)), ..Run::default() }];
            let node = scene.add(parent, Content::Text(look));
            scene.set_style(node, flow());
        }
        TipLine::Game { color, time, name, pct } => {
            let row = scene.add(parent, Content::Group);
            scene.set_style(row, Style { direction: Direction::Row, align: Align::Center, gap: (7.0, 0.0), ..flow() });
            let dash = scene.add(row, Content::Box(plate(*color, None, 1.0)));
            scene.set_style(dash, Style { size: (Dim::Px(10.0), Dim::Px(2.0)), shrink: 0.0, ..flow() });
            words(scene, row, time, 600, white(1.0));
            words(scene, row, name, 400, white(0.6));
            if let Some(pct) = pct {
                words(scene, row, pct, 500, white(0.45));
            }
        }
    }
}

// ------------ The Bubble ------------
// A nearly opaque bubble in its own tooltip layer that never takes the pointer, one line per row.
// It opens hidden to be measured, then sits below and right of the pointer, flipping near the edge, and buds in.

// Returns the column style of the bubble's rows.
fn body_style() -> Style {
    Style { direction: Direction::Column, gap: (0.0, 3.0), ..flow() }
}

// Returns the point rounded down to whole pixels.
fn whole((x, y): (f32, f32)) -> (f32, f32) {
    (x.floor(), y.floor())
}

// Returns the small square around the pointer that the bubble keeps clear of.
fn around((x, y): (f32, f32)) -> Rect {
    Rect { x: x - GAP, y: y - GAP, w: 2.0 * GAP, h: 2.0 * GAP }
}

// Tells whether the point lies inside the rectangle, edges included.
pub(super) fn inside(rect: Rect, (x, y): (f32, f32)) -> bool {
    x >= rect.x && x <= rect.x + rect.w && y >= rect.y && y <= rect.y + rect.h
}

struct Bubble {
    layer: LayerId,
    group: NodeId,
    bubble: NodeId,
    body: NodeId,
    size: Option<(f32, f32)>,
    budded: bool,
}

impl Bubble {
    // Opens the hidden bubble in its own tooltip layer and watches its size.
    fn open(scene: &mut Scene, client: Rect) -> Bubble {
        let (layer, group) = layer::open_layer(scene, Z_TOOLTIP, Dismiss { viewport: true, ..Dismiss::default() });
        scene.set_rect(group, client);
        scene.set_input(group, Input { hit: Hit::None, ..Input::default() });
        let bubble = scene.add(group, Content::Box(bubble_look()));
        scene.set_style(bubble, bubble_style(0.0, 0.0));
        let body = scene.add(bubble, Content::Group);
        scene.set_style(body, body_style());
        scene.set(bubble, Property::Opacity, 0.0);
        scene.watch_size(bubble, true);
        Bubble { layer, group, bubble, body, size: None, budded: false }
    }

    // Replaces the bubble's rows and its spoken text.
    fn write(&mut self, scene: &mut Scene, lines: &[TipLine]) {
        scene.remove(self.body);
        self.body = scene.add(self.bubble, Content::Group);
        scene.set_style(self.body, body_style());
        lines.iter().for_each(|line| plant_line(scene, self.body, line));
        scene.set_access(self.bubble, Access::new(Role::Tooltip, &spoken(lines)));
    }
}

// ------------ Cursor Tip ------------
// Opens at the pointer while a bar or slice is hovered and follows it every frame until it leaves.
// It stands apart from the hover hints, and none shows while the Interface size changes.

#[derive(Default)]
pub(super) struct CursorTip {
    open: Option<Bubble>,
    owner: Option<NodeId>,
    lines: Vec<TipLine>,
    at: Option<(f32, f32)>,
    frames: bool,
}

impl CursorTip {
    // Opens or rewrites the tip for the hovered bar or slice and starts following the pointer.
    pub(super) fn show(&mut self, cx: &mut Cx, owner: NodeId, lines: Vec<TipLine>) {
        if rescaling(cx) {
            return self.close(cx);
        }
        let bounds = cx.scene().and_then(|scene| scene.bounds(owner));
        let middle = bounds.map(|rect| (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0));
        (self.owner, self.at) = (Some(owner), input::pointer(cx.ui, cx.window).or(middle).map(whole));
        let client = window::client(cx.ui, cx.window);
        let fresh = self.open.is_none();
        if fresh {
            self.open = cx.scene().map(|scene| Bubble::open(scene, client));
        }
        if let (true, Some(open), Some(scene)) = (fresh || lines != self.lines, self.open.as_mut(), cx.scene()) {
            open.write(scene, &lines);
        }
        self.lines = lines;
        self.place(cx);
        if self.open.is_some() && !self.frames {
            self.frames = true;
            cx.frames(true);
        }
    }

    // Closes the tip only when it belongs to the given bar or slice.
    pub(super) fn hide(&mut self, cx: &mut Cx, owner: NodeId) {
        if self.owner == Some(owner) {
            self.close(cx);
        }
    }

    // Closes the tip's layer and stops following the pointer; safe to call when nothing is open.
    pub(super) fn close(&mut self, cx: &mut Cx) {
        if let (Some(open), Some(scene)) = (self.open.take(), cx.scene()) {
            layer::close_layer(scene, open.layer);
        }
        (self.owner, self.at) = (None, None);
        if std::mem::take(&mut self.frames) {
            cx.frames(false);
        }
    }

    // Follows the pointer each frame, closes on a dismiss away from its bar, and places it once measured.
    pub(super) fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Frame(_) => {
                let at = input::pointer(cx.ui, cx.window).map(whole).filter(|at| Some(*at) != self.at);
                if let (true, Some(point)) = (self.open.is_some(), at) {
                    self.at = Some(point);
                    self.place(cx);
                }
                false
            }
            Event::Dismiss(layer) if self.open.as_ref().is_some_and(|open| open.layer == *layer) => {
                let owner = self.owner.and_then(|owner| cx.scene().and_then(|scene| scene.bounds(owner)));
                let over = owner.zip(input::pointer(cx.ui, cx.window)).is_some_and(|(rect, at)| inside(rect, at));
                if !over || rescaling(cx) {
                    self.close(cx);
                }
                false
            }
            Event::Sized { node, rect } if self.open.as_ref().is_some_and(|open| open.bubble == *node) => {
                let size = Some((rect.w, rect.h));
                let Some(open) = self.open.as_mut().filter(|open| open.size != size) else {
                    return true;
                };
                open.size = size;
                self.place(cx);
                true
            }
            _ => false,
        }
    }

    // Places the measured bubble by the pointer, budding it in from its corner the first time.
    fn place(&mut self, cx: &mut Cx) {
        let client = window::client(cx.ui, cx.window);
        let (Some(open), Some(at)) = (self.open.as_mut(), self.at) else {
            return;
        };
        let (Some(size), Some(scene)) = (open.size, cx.scene()) else {
            return;
        };
        let (rect, _) = layer::anchor(around(at), size, (client.w, client.h), Place::Cursor, EDGE);
        scene.set_rect(open.group, client);
        scene.set_style(open.bubble, bubble_style(rect.x, rect.y));
        if open.budded {
            return;
        }
        open.budded = true;
        scene.set_origin(open.bubble, (0.0, 0.0));
        scene.set(open.bubble, Property::Scale, BUD);
        let bud = motion::css_curve(TOOLTIP_BUD.curve, TOOLTIP_BUD.ms);
        scene.animate(open.bubble, &[(Property::Opacity, 1.0), (Property::Scale, 1.0)], bud);
    }
}
