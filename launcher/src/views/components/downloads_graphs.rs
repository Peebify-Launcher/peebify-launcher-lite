// ------------ Download Speed Graphs ------------
// The two live line graphs on the active download's card, each the last minute with its current and peak speed:
// what comes in over the network and what reaches the disk, each on its own scale since the disk is often faster.

use peebify_ui::event::{Access, Hit, Input, Role};
use peebify_ui::look::{Align, Columns, Content, Dim, Direction, Display, Edges, Fill, Position, Style};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::Color;

use crate::views::app::Cx;
use crate::views::components::ui::{flow, label, pad, plain_box, plain_text, plate};
use crate::views::lib::format::fmt_speed;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::store::downloads_store::{SpeedSamples, SPEED_WINDOW};
use crate::views::theme::{self, black, white, DOWNLOADS_GRAPHS, RADIUS_UI};

const VIEW_W: f32 = 100.0;
const VIEW_H: f32 = 32.0;
const HEADROOM: f64 = 1.15;
const HEIGHT: f32 = 50.0;
const DOT: f32 = 5.0;
const KEY_DOT: f32 = 7.0;
const STROKE: f32 = 2.0;
const AREA_TOP: f32 = 0.32;
const NETWORK: Color = Color { r: 91, g: 192, b: 235, a: 1.0 };
const DISK: Color = Color { r: 163, g: 230, b: 53, a: 1.0 };

// ------------ The Curve ------------
// The graphs show once a job has two samples and any of them moved. Each graph scales to its peak plus 15 % (at
// least 1 B/s), and its samples sit right-aligned in the minute: x in percent of the width, y in the 32-high view.

// Tells whether the graphs show, which needs two samples and some speed above zero.
pub fn shows_graphs(samples: &SpeedSamples) -> bool {
    let moved = |list: &[f64]| list.iter().any(|value| *value > 0.0);
    samples.network.len() > 1 && (moved(&samples.network) || moved(&samples.disk))
}

// Returns two graph columns for a wide window and one when it is under the break.
pub fn columns_for(window_width: f32) -> u16 {
    if window_width < DOWNLOADS_GRAPHS {
        1
    } else {
        2
    }
}

// Returns the highest speed in the samples, or 0 when there are none.
fn peak(samples: &[f64]) -> f64 {
    samples.iter().fold(0.0, |most, value| most.max(*value))
}

// Places the samples right-aligned in the minute, scaled to their peak plus 15 percent headroom.
fn points(samples: &[f64]) -> Vec<(f32, f32)> {
    let scale = peak(samples).max(1.0) * HEADROOM;
    let (window, len) = (SPEED_WINDOW as f64, samples.len() as f64);
    let x = |index: usize| (window - len + index as f64) / (window - 1.0) * f64::from(VIEW_W);
    let y = |value: f64| f64::from(VIEW_H) - value.max(0.0) / scale * f64::from(VIEW_H);
    samples.iter().enumerate().map(|(index, value)| (x(index) as f32, y(*value) as f32)).collect()
}

// Returns where the newest sample's dot sits in percent of the graph, or nothing under two points.
fn end_dot(points: &[(f32, f32)]) -> Option<(f32, f32)> {
    let last = points.last().filter(|_| points.len() > 1)?;
    Some((last.0 / VIEW_W * 100.0, last.1 / VIEW_H * 100.0))
}

// Returns the current speed text and the peak text, with no peak while every sample is zero.
fn speeds(samples: &[f64]) -> (String, Option<String>) {
    let now = fmt_speed(samples.last().copied().unwrap_or(0.0));
    let now = if now.is_empty() { tv("format.kbps", &[("n", Arg::Number(0.0))]) } else { now };
    let most = peak(samples);
    (now, (most > 0.0).then(|| tv("downloads.speed.peak", &[("speed", Arg::Text(fmt_speed(most)))])))
}

// Returns the fill under the line, the graph's colour fading to clear downwards.
fn area(color: Color) -> Fill {
    Fill::Linear { angle: 180.0, stops: vec![(0.0, Color { a: AREA_TOP, ..color }), (1.0, Color { a: 0.0, ..color })] }
}

// Returns the line and its area for the samples, empty with fewer than two.
fn curve(samples: &[f64], color: Color) -> PathLook {
    let points = if samples.len() > 1 { points(samples) } else { Vec::new() };
    PathLook {
        shape: Shape::Line { points, area: Some(area(color)) },
        view: (VIEW_W, VIEW_H),
        stroke: Some((STROKE, color)),
        fill: None,
        round: true,
        fixed_stroke: true,
    }
}

// ------------ One Graph ------------
// A dark card: the coloured key dot and the label on the left, the current speed and the peak on the right, and
// under them the 50 px graph with a dot on its newest sample.

struct Graph {
    current: NodeId,
    peak: NodeId,
    path: NodeId,
    dot: NodeId,
    color: Color,
    drawn: Option<Vec<f64>>,
}

// Plants one graph card with its key dot, label, speed texts and an empty curve.
fn plant_graph(scene: &mut Scene, parent: NodeId, name: &str, color: Color) -> Graph {
    let card = scene.add(parent, Content::Box(plate(black(0.25), Some((white(0.07), false)), RADIUS_UI)));
    scene.set_style(card, Style { direction: Direction::Column, padding: pad(14.0, 10.0), ..flow() });
    let head = scene.add(card, Content::Group);
    let head_style = Style { align: Align::Baseline, justify: Align::Between, gap: (12.0, 12.0), ..flow() };
    scene.set_style(head, head_style);
    let key = scene.add(head, Content::Group);
    scene.set_style(key, Style { align: Align::Center, gap: (7.0, 0.0), ..flow() });
    let swatch = scene.add(key, Content::Box(plate(color, None, KEY_DOT / 2.0)));
    scene.set_style(swatch, Style { size: (Dim::Px(KEY_DOT), Dim::Px(KEY_DOT)), shrink: 0.0, ..flow() });
    let mut word = label(name, theme::sans(10.5, 600), white(0.8));
    (word.upper, word.tracking_em) = (true, 0.09);
    let title = scene.add(key, Content::Text(word));
    scene.set_style(title, flow());
    let speeds = scene.add(head, Content::Group);
    scene.set_style(speeds, Style { align: Align::Baseline, gap: (9.0, 0.0), ..flow() });
    let current = scene.add(speeds, plain_text());
    let peak = scene.add(speeds, plain_text());
    scene.set_style(current, flow());
    let room = scene.add(card, Content::Group);
    let margin = Edges { top: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(room, Style { size: (Dim::Auto, Dim::Px(HEIGHT)), margin, ..flow() });
    let path = scene.add(room, Content::Path(curve(&[], color)));
    let filled = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
    scene.set_style(path, filled);
    scene.set_access(path, Access { hidden: true, ..Access::new(Role::Image, "") });
    let dot = scene.add(room, plain_box());
    for node in [path, dot] {
        scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    }
    Graph { current, peak, path, dot, color, drawn: None }
}

// Returns the style that centres the end dot on its point, or hides it when there is none.
fn dot_style(at: Option<(f32, f32)>) -> Style {
    let Some((x, y)) = at else {
        return Style { display: Display::None, ..Style::default() };
    };
    let inset = Edges { top: Dim::Pct(y), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Pct(x) };
    let margin =
        Edges { top: Dim::Px(-DOT / 2.0), right: Dim::Px(0.0), bottom: Dim::Px(0.0), left: Dim::Px(-DOT / 2.0) };
    Style { position: Position::Absolute, inset, margin, size: (Dim::Px(DOT), Dim::Px(DOT)), ..Style::default() }
}

impl Graph {
    // Redraws the speeds, curve and end dot for new samples, skipping samples it already drew.
    fn dress(&mut self, scene: &mut Scene, samples: &[f64]) {
        if self.drawn.as_deref() == Some(samples) {
            return;
        }
        let (now, most) = speeds(samples);
        let mut current = label(&now, theme::sans(13.0, 600), white(1.0));
        current.tabular = true;
        scene.set_content(self.current, Content::Text(current));
        let mut peak = label(most.as_deref().unwrap_or_default(), theme::sans(11.0, 400), white(0.4));
        peak.tabular = true;
        scene.set_content(self.peak, Content::Text(peak));
        let shown = if most.is_some() { flow() } else { Style { display: Display::None, ..flow() } };
        scene.set_style(self.peak, shown);
        let look = curve(samples, self.color);
        let at = match &look.shape {
            Shape::Line { points, .. } => end_dot(points),
            _ => None,
        };
        scene.set_content(self.path, Content::Path(look));
        scene.set_content(self.dot, Content::Box(plate(self.color, None, DOT / 2.0)));
        scene.set_style(self.dot, dot_style(at));
        self.drawn = Some(samples.to_vec());
    }
}

// ------------ The Pair ------------
// Network then disk, side by side, or stacked when the window is under 760 px.

pub struct SpeedGraphs {
    pub node: NodeId,
    network: Graph,
    disk: Graph,
    columns: u16,
}

// Returns the grid style for the given number of graph columns.
fn grid(columns: u16) -> Style {
    let margin = Edges { top: Dim::Px(16.0), ..Edges::all(Dim::Px(0.0)) };
    Style { display: Display::Grid, columns: Columns::Count(columns), gap: (12.0, 12.0), margin, ..flow() }
}

impl SpeedGraphs {
    // Plants the network and disk graphs under the parent, or returns nothing without a scene.
    pub fn plant(cx: &mut Cx, parent: NodeId, samples: &SpeedSamples, columns: u16) -> Option<SpeedGraphs> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, grid(columns));
        let network = plant_graph(scene, node, &t("downloads.speed.network"), NETWORK);
        let disk = plant_graph(scene, node, &t("downloads.speed.disk"), DISK);
        let mut graphs = SpeedGraphs { node, network, disk, columns };
        graphs.dress(scene, samples);
        Some(graphs)
    }

    // Updates the column count and redraws both graphs for the new samples.
    pub fn set(&mut self, cx: &mut Cx, samples: &SpeedSamples, columns: u16) {
        let Some(scene) = cx.scene() else {
            return;
        };
        if columns != self.columns {
            self.columns = columns;
            scene.set_style(self.node, grid(columns));
        }
        self.dress(scene, samples);
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Redraws the network graph and the disk graph from their samples.
    fn dress(&mut self, scene: &mut Scene, samples: &SpeedSamples) {
        self.network.dress(scene, &samples.network);
        self.disk.dress(scene, &samples.disk);
    }
}

// ------------ Tests ------------
// When the graphs show, the column break, the scale with its headroom, right-aligned samples, the end dot and the
// speed words.

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(network: &[f64], disk: &[f64]) -> SpeedSamples {
        SpeedSamples { network: network.to_vec(), disk: disk.to_vec() }
    }

    #[test]
    fn the_graphs_show_once_two_samples_exist_and_one_moved() {
        assert!(!shows_graphs(&samples(&[5.0], &[5.0])));
        assert!(!shows_graphs(&samples(&[0.0, 0.0], &[0.0, 0.0])));
        assert!(shows_graphs(&samples(&[0.0, 3.0], &[0.0, 0.0])));
        assert!(shows_graphs(&samples(&[0.0, 0.0], &[0.0, 1.0])));
        assert_eq!((columns_for(759.9), columns_for(760.0), columns_for(1400.0)), (1, 2, 2));
    }

    #[test]
    fn samples_sit_right_aligned_and_scale_to_the_peak_with_headroom() {
        let line = points(&[0.0, 50.0, 100.0]);
        let x = |index: f32| (57.0 + index) / 59.0 * 100.0;
        assert_eq!(line.len(), 3);
        for (index, (at, want)) in line.iter().zip([x(0.0), x(1.0), x(2.0)]).enumerate() {
            assert!((at.0 - want).abs() < 1e-4, "{index}: {}", at.0);
        }
        assert!((line[2].0 - 100.0).abs() < 1e-4);
        assert_eq!(line[0].1, 32.0);
        assert!((line[2].1 - (32.0 - 32.0 / 1.15)).abs() < 1e-4);
        assert!((line[1].1 - (32.0 - 16.0 / 1.15)).abs() < 1e-4);
        let full: Vec<f64> = (0..60).map(f64::from).collect();
        assert!(points(&full)[0].0.abs() < 1e-4);
        let quiet = points(&[0.0, 0.5, -3.0]);
        assert!((quiet[1].1 - (32.0 - 0.5 / 1.15 * 32.0)).abs() < 1e-4);
        assert_eq!(quiet[2].1, 32.0);
    }

    #[test]
    fn the_end_dot_marks_the_newest_sample_in_percent() {
        assert_eq!(end_dot(&[(10.0, 16.0)]), None);
        assert_eq!(end_dot(&[]), None);
        assert_eq!(end_dot(&[(10.0, 16.0), (100.0, 8.0)]), Some((100.0, 25.0)));
        assert_eq!(dot_style(None).display, Display::None);
        let style = dot_style(Some((50.0, 25.0)));
        assert_eq!(
            (style.inset.left, style.inset.top, style.margin.left),
            (Dim::Pct(50.0), Dim::Pct(25.0), Dim::Px(-2.5))
        );
        let look = curve(&[1.0], NETWORK);
        assert!(matches!(look.shape, Shape::Line { ref points, .. } if points.is_empty()));
        assert!(look.fixed_stroke && look.round && look.stroke == Some((2.0, NETWORK)));
    }

    #[test]
    fn the_words_give_the_current_speed_and_the_peak_once_there_is_one() {
        let zero = tv("format.kbps", &[("n", Arg::Number(0.0))]);
        assert_eq!(speeds(&[]), (zero.clone(), None));
        assert_eq!(speeds(&[0.0, 0.0]), (zero, None));
        let peak = tv("downloads.speed.peak", &[("speed", Arg::Text(fmt_speed(4_000_000.0)))]);
        assert_eq!(speeds(&[4_000_000.0, 2_000_000.0]), (fmt_speed(2_000_000.0), Some(peak)));
        assert_eq!(
            area(DISK),
            Fill::Linear {
                angle: 180.0,
                stops: vec![(0.0, Color { a: 0.32, ..DISK }), (1.0, Color { a: 0.0, ..DISK })]
            }
        );
    }
}
