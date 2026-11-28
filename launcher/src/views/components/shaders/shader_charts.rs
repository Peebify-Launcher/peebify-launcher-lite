// ------------ Shader Charts ------------
// The two chart shapes on the Shaders page: an 8 px stacked bar against a total or a limit, and the compile speed as
// a 72 px line graph, its area a faint white wash, a ringed dot on its newest point and the speed under it.

use peebify_ui::event::{Access, Hit, Input, Role};
use peebify_ui::look::{BoxLook, Clip, Content, Dim, Direction, Edges, Fill, Position, Shadow, Style};
use peebify_ui::motion::{reduced, Timed};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::Color;

use super::shader_cards::{micro, num, put, shown};
use crate::views::app::Cx;
use crate::views::components::ui::{flow, plain_text, plate};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::motion::EASE_OUT_SOFT;
use crate::views::lib::shaders_charts::RATE_SAMPLES;
use crate::views::theme::{self, pill, white};

const VIEW_H: f32 = 32.0;
const GRAPH_H: f32 = 72.0;
const BAR_H: f32 = 8.0;
const GROW_MS: u32 = 1000;
const SEGMENT_GAP: f32 = 2.0;

// ------------ Stacked Bar ------------
// The parts side by side in one well, as wide together as their total is of `max`, each at least 3 px, 2 px apart;
// the well's round ends clip them. It grows in from the left when it first shows.

#[derive(Clone, Debug, PartialEq)]
pub struct ChartPart {
    pub key: String,
    pub value: f64,
    pub color: Color,
}

// Gives the bar's width as the percent its parts' total is of the maximum, zero when there is none.
pub fn stack_width(parts: &[ChartPart], max: f64) -> f32 {
    let total: f64 = parts.iter().map(|part| part.value.max(0.0)).sum();
    if max <= 0.0 {
        return 0.0;
    }
    let share = total / max * 100.0;
    (if share.is_finite() { share } else { 0.0 }).clamp(0.0, 100.0) as f32
}

pub struct StackBar {
    pub node: NodeId,
    inner: NodeId,
    segments: Vec<NodeId>,
    drawn: Option<(Vec<ChartPart>, f64, String)>,
}

impl StackBar {
    // Plants an empty stacked bar in its rounded well, growing in from the left unless motion is reduced.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> StackBar {
        let Some(scene) = cx.scene() else {
            return StackBar { node: parent, inner: parent, segments: Vec::new(), drawn: None };
        };
        let radius = pill(BAR_H);
        let node = scene.add(parent, Content::Box(BoxLook { radius, ..theme::progress_track() }));
        scene.set_style(node, Style { size: (Dim::Auto, Dim::Px(BAR_H)), shrink: 0.0, ..flow() });
        scene.set_clip(node, Clip::Rounded(radius));
        let inner = scene.add(node, Content::Group);
        scene.set_input(inner, Input { hit: Hit::None, ..Input::default() });
        scene.set_origin(inner, (0.0, 0.5));
        if !reduced() {
            scene.set(inner, Property::ScaleX, 0.0);
            scene.animate(inner, &[(Property::ScaleX, 1.0)], Timed { curve: EASE_OUT_SOFT, ms: GROW_MS });
        }
        StackBar { node, inner, segments: Vec::new(), drawn: None }
    }

    // Draws the bar's parts against the maximum with its screen reader label.
    pub fn set(&mut self, cx: &mut Cx, parts: Vec<ChartPart>, max: f64, label: &str) {
        if let Some(scene) = cx.scene() {
            self.draw(scene, parts, max, label);
        }
    }

    // Redraws the bar's segments only when the parts, maximum or label changed, skipping empty parts.
    fn draw(&mut self, scene: &mut Scene, parts: Vec<ChartPart>, max: f64, label: &str) {
        let wanted = (parts, max, label.to_string());
        if self.drawn.as_ref() == Some(&wanted) {
            return;
        }
        let (parts, max, label) = wanted;
        let width = stack_width(&parts, max);
        let style =
            Style { direction: Direction::Row, gap: (SEGMENT_GAP, 0.0), size: (Dim::Pct(width), Dim::Auto), ..flow() };
        scene.set_style(self.inner, style);
        scene.set_access(self.node, Access::new(Role::Image, &label));
        let shown_parts: Vec<&ChartPart> = parts.iter().filter(|part| part.value > 0.0).collect();
        while self.segments.len() > shown_parts.len() {
            if let Some(gone) = self.segments.pop() {
                scene.remove(gone);
            }
        }
        while self.segments.len() < shown_parts.len() {
            let segment = scene.add(self.inner, Content::Box(BoxLook::default()));
            self.segments.push(segment);
        }
        for (segment, part) in self.segments.iter().zip(&shown_parts) {
            scene.set_content(*segment, Content::Box(BoxLook { fill: Fill::Solid(part.color), ..BoxLook::default() }));
            let style = Style {
                grow: part.value as f32,
                shrink: 1.0,
                basis: Dim::Px(0.0),
                min: (Dim::Px(3.0), Dim::Auto),
                ..flow()
            };
            scene.set_style(*segment, style);
        }
        self.drawn = Some((parts, max, label));
    }
}

// ------------ Rate Graph ------------
// The compile speed of the running game: up to thirty samples spread so the newest sits at the right edge, scaled
// to 1.15 times the peak. Under two samples it only says it is measuring.

#[derive(Clone, Debug, PartialEq)]
pub struct RatePlot {
    pub points: Vec<(f32, f32)>,
    pub peak: f64,
    pub current: f64,
    pub end: (f32, f32),
}

// Turns the last thirty speed samples into graph points with the newest at the right edge.
pub fn rate_plot(values: &[f64]) -> RatePlot {
    let samples = &values[values.len().saturating_sub(RATE_SAMPLES)..];
    let peak = samples.iter().fold(0.0f64, |a, b| a.max(*b));
    let current = samples.last().copied().unwrap_or(0.0);
    let scale = peak.max(1.0) * 1.15;
    let span = (RATE_SAMPLES - 1) as f32;
    let x = |i: usize| (RATE_SAMPLES - samples.len() + i) as f32 / span * 100.0;
    let y = |v: f64| VIEW_H - (v.max(0.0) / scale) as f32 * VIEW_H;
    let points: Vec<(f32, f32)> = samples.iter().enumerate().map(|(i, v)| (x(i), y(*v))).collect();
    let end = points.last().copied().unwrap_or((0.0, VIEW_H));
    RatePlot { points, peak, current, end }
}

// Gives the current speed under the graph, or the measuring note under two samples.
pub fn rate_caption(plot: &RatePlot) -> String {
    if plot.points.len() > 1 {
        tv("shaders.queue.ratePerSecond", &[("rate", Arg::Text(num(plot.current.round())))])
    } else {
        t("shaders.overview.rateWaiting")
    }
}

// Builds the line graph's look with its faint white area under the line.
fn chart_look(points: Vec<(f32, f32)>) -> PathLook {
    PathLook {
        shape: Shape::Line { points, area: Some(Fill::Solid(white(0.07))) },
        view: (100.0, VIEW_H),
        stroke: Some((1.5, white(1.0))),
        fill: None,
        round: true,
        fixed_stroke: true,
    }
}

// Places the ringed dot centred on the graph's newest point.
fn dot_style(end: (f32, f32)) -> Style {
    let inset =
        Edges { top: Dim::Pct(end.1 / VIEW_H * 100.0), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Pct(end.0) };
    let margin = Edges { top: Dim::Px(-3.5), right: Dim::Px(0.0), bottom: Dim::Px(0.0), left: Dim::Px(-3.5) };
    Style { position: Position::Absolute, inset, margin, size: (Dim::Px(7.0), Dim::Px(7.0)), ..Style::default() }
}

// Gives a style that covers its parent exactly.
fn fill_all() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

pub struct RateGraph {
    pub node: NodeId,
    path: NodeId,
    dot: NodeId,
    caption: NodeId,
    drawn: Option<(Vec<f64>, String, String)>,
}

impl RateGraph {
    // Plants the speed graph with its line, hidden end dot and caption.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<RateGraph> {
        let scene = cx.scene()?;
        let style = Style { size: (Dim::Auto, Dim::Px(GRAPH_H)), shrink: 0.0, ..flow() };
        let node = put(scene, parent, Content::Group, style);
        scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
        let path = put(scene, node, Content::Path(chart_look(Vec::new())), fill_all());
        let ring = Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 3.0, color: white(0.18), inset: false };
        let look = BoxLook { shadows: vec![ring], ..plate(white(1.0), None, 3.5) };
        let dot = put(scene, node, Content::Box(look), shown(dot_style((100.0, VIEW_H)), false));
        let inset = Edges { top: Dim::Auto, right: Dim::Auto, bottom: Dim::Px(4.0), left: Dim::Px(0.0) };
        let caption = put(scene, node, plain_text(), Style { position: Position::Absolute, inset, ..Style::default() });
        Some(RateGraph { node, path, dot, caption, drawn: None })
    }

    // Redraws the graph and caption from the samples when they or the label changed.
    pub fn set(&mut self, cx: &mut Cx, values: &[f64], label: &str) {
        let plot = rate_plot(values);
        let caption = rate_caption(&plot);
        let drawn = (values.to_vec(), caption, label.to_string());
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let drawing = plot.points.len() > 1;
        scene.set_content(self.path, Content::Path(chart_look(if drawing { plot.points.clone() } else { Vec::new() })));
        scene.set_style(self.path, shown(fill_all(), drawing));
        let named = format!("{label}, {}", drawn.1);
        scene.set_access(self.node, Access::new(Role::Image, &named));
        scene.set_style(self.dot, shown(dot_style(plot.end), drawing));
        scene.set_content(self.caption, micro(&drawn.1, white(0.55)));
        self.drawn = Some(drawn);
    }
}

// ------------ Tests ------------
// The bar's width against its maximum, and the speed graph's points, scale, peak, newest dot and caption.

#[cfg(test)]
mod tests {
    use super::*;

    fn part(value: f64) -> ChartPart {
        ChartPart { key: String::new(), value, color: white(1.0) }
    }

    #[test]
    fn the_bar_is_as_wide_as_its_total_is_of_the_maximum() {
        assert_eq!(stack_width(&[part(2.0), part(3.0)], 10.0), 50.0);
        assert_eq!(stack_width(&[part(-4.0), part(3.0)], 10.0), 30.0);
        assert_eq!(stack_width(&[part(30.0)], 10.0), 100.0);
        assert_eq!(stack_width(&[part(3.0)], 0.0), 0.0);
        assert_eq!(stack_width(&[part(f64::INFINITY)], 10.0), 0.0);
    }

    #[test]
    fn the_newest_sample_sits_at_the_right_edge_under_the_scaled_peak() {
        let plot = rate_plot(&[10.0, 20.0]);
        assert_eq!(plot.peak, 20.0);
        assert_eq!(plot.current, 20.0);
        let span = (RATE_SAMPLES - 1) as f32;
        assert_eq!(plot.points[1].0, 100.0);
        assert!((plot.points[0].0 - (RATE_SAMPLES - 2) as f32 / span * 100.0).abs() < 1e-4);
        let top = VIEW_H - (20.0 / 23.0) as f32 * VIEW_H;
        assert!((plot.points[1].1 - top).abs() < 1e-4);
        assert_eq!(plot.end, plot.points[1]);
        assert_eq!(rate_caption(&plot), tv("shaders.queue.ratePerSecond", &[("rate", Arg::Text(num(20.0)))]));
        assert_eq!(rate_caption(&rate_plot(&[12.0])), t("shaders.overview.rateWaiting"));
    }

    #[test]
    fn only_the_last_thirty_samples_count_and_an_empty_graph_rests_on_the_floor() {
        let many: Vec<f64> = (0..40).map(f64::from).collect();
        let plot = rate_plot(&many);
        assert_eq!(plot.points.len(), RATE_SAMPLES);
        assert_eq!((plot.peak, plot.current, plot.points[0].0), (39.0, 39.0, 0.0));
        let empty = rate_plot(&[]);
        assert_eq!((empty.points.len(), empty.peak, empty.end), (0, 0.0, (0.0, VIEW_H)));
        let low = rate_plot(&[0.5, -2.0]);
        assert_eq!(low.points[1].1, VIEW_H);
        let half = f64::from(VIEW_H) - 0.5 / 1.15 * f64::from(VIEW_H);
        assert!((f64::from(low.points[0].1) - half).abs() < 1e-3);
    }
}
