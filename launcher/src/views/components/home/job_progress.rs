// ------------ Job Progress ------------
// The job progress pieces the Start bar and the Downloads page share: the staged progress bar, the shader compile
// bar and the kind badge.

use peebify_ui::event::{Event, Hit, Input};
use std::time::Instant;

use peebify_ui::look::{Align, BoxLook, Clip, Content, Dim, Direction, Edges, Fill, Position, Shadow, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::Color;

use crate::views::app::Cx;
use crate::views::components::ui::panels::Shimmer;
use crate::views::components::ui::{flow, label, pad, plain_box, plain_text, plate};
use crate::views::lib::download::{stage_index_for, stage_label, stage_percent, stages_for};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::ipc_games::QueueJob;
use crate::views::lib::ipc_shaders::{ShaderJob, ShaderPhase};
use crate::views::lib::motion::{self, LINEAR};
use crate::views::theme::{self, black, pill, white, RADIUS_SMALL, RADIUS_TINY};

const TRACK: f32 = 4.0;
const DOT: f32 = 6.0;
const WIDTH_MS: u32 = 300;
const TRACK_SHADOW: Shadow = Shadow { dx: 0.0, dy: 1.0, blur: 1.0, spread: 0.0, color: black(0.3), inset: true };

// ------------ Stages ------------
// A job's steps, each with its share of the bar, how full it is and whether it is done, running or to come.
// Earlier steps are full and later ones empty. The running one shows the percent, or why the job is idle.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Done,
    Current,
    Todo,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stage {
    pub id: &'static str,
    pub label: String,
    pub weight: f64,
    pub fill: f64,
    pub mark: Mark,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StageProps {
    pub stages: Vec<Stage>,
    pub idle: bool,
}

// Returns whether a step is done, running or to come, with its fill for the running percent.
fn marked(index: usize, active: isize, percent: f64) -> (Mark, f64) {
    let index = index as isize;
    if index < active {
        (Mark::Done, 100.0)
    } else if index > active {
        (Mark::Todo, 0.0)
    } else {
        (Mark::Current, percent)
    }
}

// Builds the bar's stages from the steps, giving the running one its own label.
fn staged(
    steps: Vec<(&'static str, String, f64)>,
    active: isize,
    percent: f64,
    idle: bool,
    current: impl Fn(&str) -> String,
) -> StageProps {
    let stages = steps
        .into_iter()
        .enumerate()
        .map(|(index, (id, name, weight))| {
            let (mark, fill) = marked(index, active, percent);
            let label = if mark == Mark::Current { current(&name) } else { name };
            Stage { id, label, weight, fill, mark }
        })
        .collect();
    StageProps { stages, idle }
}

// Returns a step's label with the rounded percent after it.
fn percent_label(stage: &str, percent: f64) -> String {
    let vars = [("stage", Arg::Text(stage.to_string())), ("percent", Arg::Number(percent.round()))];
    tv("downloads.stage.percent", &vars)
}

// Returns the staged bar for a queue job, naming a pause, network wait or game hold on the running step.
pub fn staged_progress(job: &QueueJob, kind: &str) -> StageProps {
    let stages = stages_for(kind);
    let percent = stage_percent(job);
    let idle = job.paused || job.waiting_network || job.held_for_game;
    let steps = stages.iter().map(|stage| (stage.id, stage_label(job, stage), stage.weight)).collect();
    staged(steps, stage_index_for(job, stages), percent, idle, |stage| {
        let named = |key: &str| tv(key, &[("stage", Arg::Text(stage.to_string()))]);
        if job.paused {
            named("downloads.stage.paused")
        } else if job.waiting_network {
            named("downloads.stage.waiting")
        } else if job.held_for_game {
            named("downloads.stage.held")
        } else {
            percent_label(stage, percent)
        }
    })
}

// Returns the two-step shader bar, checking then compiling, shown full while finishing.
pub fn shader_progress(job: &ShaderJob) -> StageProps {
    let finishing = matches!(job.phase, ShaderPhase::Finishing | ShaderPhase::Handing);
    let percent = match (finishing, job.total > 0.0) {
        (true, _) => 100.0,
        (false, true) => (job.done / job.total * 100.0).min(100.0),
        (false, false) => 0.0,
    };
    let steps = vec![
        ("checking", t("home.startBar.shaders.stepChecking"), 1.0),
        ("compiling", t("home.startBar.shaders.stepCompiling"), 4.0),
    ];
    let active = if job.phase == ShaderPhase::Compiling || finishing { 1 } else { 0 };
    staged(steps, active, percent, false, |stage| percent_label(stage, percent))
}

// ------------ Stage Bars ------------
// A row of segments, each as wide as its share and never narrower than its label, with a dot and label under it.
// Layout puts a fill at its new width at once, so its right edge is moved back and eased in. Never restyles node.

// Returns the dot under a step, solid for running, dim for done and an outline for to come.
fn dot_look(mark: Mark) -> BoxLook {
    match mark {
        Mark::Current => plate(white(1.0), None, DOT / 2.0),
        Mark::Done => plate(white(0.45), None, DOT / 2.0),
        Mark::Todo => plate(white(0.0), Some((white(0.25), false)), DOT / 2.0),
    }
}

// Returns a step label's colour for whether it is running, done or to come.
fn label_ink(mark: Mark) -> Color {
    match mark {
        Mark::Current => white(1.0),
        Mark::Done => white(0.45),
        Mark::Todo => white(0.28),
    }
}

// Returns where a growing fill's right edge starts so it looks like it grows from the old width.
fn reach(from: f64, to: f64, track: f32, moving: f32) -> f32 {
    ((from - to) / 100.0) as f32 * track + moving
}

// Tells whether a step gets the sheen, which runs only on a started step of a busy job.
fn sheened(stage: &Stage, idle: bool) -> bool {
    stage.mark == Mark::Current && !idle && stage.fill > 0.0
}

struct Segment {
    node: NodeId,
    track: NodeId,
    fill: NodeId,
    sheen: NodeId,
    dot: NodeId,
    label: NodeId,
    width: Option<f32>,
    shimmer: Option<Shimmer>,
    drawn: Option<Stage>,
}

pub struct StageBars {
    pub node: NodeId,
    segments: Vec<Segment>,
    props: StageProps,
}

impl StageBars {
    // Builds the row of stage segments, or an empty set when there is no scene.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, props: StageProps) -> StageBars {
        let Some(scene) = cx.scene() else {
            return StageBars { node: parent, segments: Vec::new(), props };
        };
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { direction: Direction::Row, gap: (TRACK, 0.0), ..flow() });
        let mut bars = StageBars { node, segments: Vec::new(), props: StageProps::default() };
        bars.set(cx, props);
        bars
    }

    // Shows new stages, rebuilding the segments only when the steps change and moving the sheen along.
    pub fn set(&mut self, cx: &mut Cx<'_>, props: StageProps) {
        if props == self.props {
            return;
        }
        let now = cx.now;
        let ids = |list: &StageProps| list.stages.iter().map(|stage| stage.id).collect::<Vec<_>>();
        if ids(&props) != ids(&self.props) {
            for segment in std::mem::take(&mut self.segments) {
                if let Some(shimmer) = segment.shimmer {
                    shimmer.remove(cx);
                }
                if let Some(scene) = cx.scene() {
                    scene.remove(segment.node);
                }
            }
            if let Some(scene) = cx.scene() {
                self.segments = props.stages.iter().map(|_| plant_segment(scene, self.node)).collect();
            }
        }
        for (segment, stage) in self.segments.iter_mut().zip(&props.stages) {
            let wanted = sheened(stage, props.idle);
            match (wanted, segment.shimmer.take()) {
                (true, None) => segment.shimmer = Some(Shimmer::plant(cx, segment.sheen)),
                (true, kept) => segment.shimmer = kept,
                (false, Some(shimmer)) => shimmer.remove(cx),
                (false, None) => {}
            }
            if let Some(scene) = cx.scene() {
                dress_segment(scene, segment, stage, props.idle, now);
            }
        }
        self.props = props;
    }

    // Records each track's width and passes frames to the sheen, telling whether either took the event.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        for segment in &mut self.segments {
            if let Event::Sized { node, rect } = event {
                if *node == segment.track {
                    segment.width = Some(rect.w);
                    return true;
                }
            }
            if segment.shimmer.as_mut().is_some_and(|shimmer| shimmer.event(cx, event)) {
                return true;
            }
        }
        false
    }

    // Removes the segments' sheens and the row.
    pub fn remove(self, cx: &mut Cx<'_>) {
        for segment in self.segments {
            if let Some(shimmer) = segment.shimmer {
                shimmer.remove(cx);
            }
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// Builds one segment's track, fill, sheen layer, dot and label.
fn plant_segment(scene: &mut Scene, parent: NodeId) -> Segment {
    let node = scene.add(parent, Content::Group);
    let track = scene.add(node, Content::Box(track_look()));
    let fill = scene.add(track, plain_box());
    let sheen = scene.add(fill, Content::Group);
    let row = scene.add(node, Content::Group);
    let dot = scene.add(row, plain_box());
    let label = scene.add(row, plain_text());
    scene.set_style(track, Style { size: (Dim::Auto, Dim::Px(TRACK)), ..flow() });
    scene.watch_size(track, true);
    scene.set_input(fill, Input { hit: Hit::None, ..Input::default() });
    let filled = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
    scene.set_style(sheen, filled);
    scene.set_clip(sheen, Clip::Rounded(pill(TRACK)));
    scene.set_input(sheen, Input { hit: Hit::None, ..Input::default() });
    let margin = Edges { top: Dim::Px(9.0), ..Edges::all(Dim::Px(0.0)) };
    let padding = Edges { right: 10.0, ..Edges::all(0.0) };
    scene.set_style(row, Style { align: Align::Center, gap: (6.0, 0.0), margin, padding, ..flow() });
    scene.set_style(dot, Style { size: (Dim::Px(DOT), Dim::Px(DOT)), shrink: 0.0, ..flow() });
    scene.set_style(label, Style { shrink: 0.0, ..flow() });
    Segment { node, track, fill, sheen, dot, label, width: None, shimmer: None, drawn: None }
}

// Returns the dark rounded track the fill runs in.
fn track_look() -> BoxLook {
    BoxLook { fill: Fill::Solid(black(0.38)), radius: pill(TRACK), shadows: vec![TRACK_SHADOW], border: None }
}

// Draws a segment's share, fill, dot and label, easing the fill from its old width over 300 ms.
fn dress_segment(scene: &mut Scene, segment: &mut Segment, stage: &Stage, idle: bool, now: Instant) {
    let column = Style { direction: Direction::Column, grow: stage.weight as f32, basis: Dim::Pct(0.0), ..flow() };
    scene.set_style(segment.node, column);
    let tone = if idle { white(0.35) } else { white(1.0) };
    scene.set_content(segment.fill, Content::Box(plate(tone, None, TRACK / 2.0)));
    let inset = Edges { top: Dim::Px(0.0), right: Dim::Auto, bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
    let size = (Dim::Pct(stage.fill.clamp(0.0, 100.0) as f32), Dim::Auto);
    scene.set_style(segment.fill, Style { position: Position::Absolute, inset, size, ..Style::default() });
    let from = segment.drawn.as_ref().map(|drawn| drawn.fill);
    match (from, segment.width) {
        (Some(from), Some(track)) if from != stage.fill => {
            let moving = scene.value(segment.fill, Property::EdgeRight, now);
            scene.set(segment.fill, Property::EdgeRight, reach(from, stage.fill, track, moving));
            scene.animate(segment.fill, &[(Property::EdgeRight, 0.0)], motion::css_curve(LINEAR, WIDTH_MS));
        }
        (None, _) => scene.set(segment.fill, Property::EdgeRight, 0.0),
        _ => {}
    }
    scene.set_content(segment.dot, Content::Box(dot_look(stage.mark)));
    let mut text = label(&stage.label, theme::sans(11.5, 400), label_ink(stage.mark));
    text.tabular = true;
    scene.set_content(segment.label, Content::Text(text));
    segment.drawn = Some(stage.clone());
}

// ------------ Kind Badge ------------
// The small label on a download saying what the job is: Install, Update, Repair, Clean up, Move, Remove or Shaders.
// The overlay's compact one is a little smaller.

// Returns the text key for a job kind's badge, with Install for any kind it does not know.
pub fn kind_label_key(kind: &str) -> &'static str {
    match kind {
        "update" => "ui.kindBadge.update",
        "repair" => "ui.kindBadge.repair",
        "cleanup" => "ui.kindBadge.cleanup",
        "move" => "ui.kindBadge.move",
        "uninstall" => "ui.kindBadge.remove",
        "shaders" => "ui.kindBadge.shaders",
        _ => "ui.kindBadge.install",
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BadgeProps {
    pub kind: String,
    pub compact: bool,
}

pub struct KindBadge {
    pub node: NodeId,
    text: NodeId,
    props: Option<BadgeProps>,
}

impl KindBadge {
    // Builds the kind badge, or an empty one when there is no scene.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, props: BadgeProps) -> KindBadge {
        let Some(scene) = cx.scene() else {
            return KindBadge { node: parent, text: parent, props: None };
        };
        let node = scene.add(parent, plain_box());
        let text = scene.add(node, plain_text());
        scene.set_style(text, flow());
        let mut badge = KindBadge { node, text, props: None };
        badge.dress(scene, props);
        badge
    }

    // Shows the badge for new props, doing nothing when they are unchanged.
    pub fn set(&mut self, cx: &mut Cx<'_>, props: BadgeProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Removes the number box from the scene.
    pub fn remove(self, cx: &mut Cx<'_>) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the badge's capsule and uppercase words, smaller when compact.
    fn dress(&mut self, scene: &mut Scene, props: BadgeProps) {
        let (radius, padding, size) =
            if props.compact { (RADIUS_TINY, pad(6.0, 2.0), 9.0) } else { (RADIUS_SMALL, pad(7.0, 3.0), 10.0) };
        scene.set_content(self.node, Content::Box(plate(white(0.1), None, radius)));
        scene.set_style(self.node, Style { align: Align::Center, padding, shrink: 0.0, ..flow() });
        let mut text = label(&t(kind_label_key(&props.kind)), theme::sans(size, 600), white(0.75));
        (text.upper, text.tracking_em) = (true, 0.08);
        scene.set_content(self.text, Content::Text(text));
        self.props = Some(props);
    }
}

// ------------ Tests ------------
// Which steps are full, running or still to come, the running step's label for each idle reason, the shader bar's
// two steps, where a growing fill's right edge starts, and the badge's words.

#[cfg(test)]
mod tests {
    use super::*;

    fn job(kind: &str, phase: &str, percent: f64) -> QueueJob {
        QueueJob { kind: kind.to_string(), phase: phase.to_string(), percent, total: 1024.0, ..QueueJob::default() }
    }

    fn marks(props: &StageProps) -> Vec<(Mark, f64)> {
        props.stages.iter().map(|stage| (stage.mark, stage.fill)).collect()
    }

    #[test]
    fn steps_before_the_running_one_are_full_and_after_it_empty() {
        let props = staged_progress(&job("install", "downloading", 42.0), "install");
        assert_eq!(marks(&props), [(Mark::Done, 100.0), (Mark::Current, 42.0), (Mark::Todo, 0.0)]);
        assert_eq!(props.stages.iter().map(|stage| stage.weight).collect::<Vec<_>>(), [18.0, 58.0, 24.0]);
        assert!(!props.idle);
        let queued = staged_progress(&job("install", "queued", 0.0), "install");
        assert!(queued.stages.iter().all(|stage| stage.mark == Mark::Todo));
        let done = staged_progress(&job("repair", "done", 100.0), "repair");
        assert!(done.stages.iter().all(|stage| stage.mark == Mark::Done && stage.fill == 100.0));
    }

    #[test]
    fn the_running_step_says_why_it_is_idle_or_how_far_it_is() {
        let stage = |change: fn(&mut QueueJob)| {
            let mut queued = job("update", "downloading", 41.6);
            change(&mut queued);
            let props = staged_progress(&queued, "update");
            (props.idle, props.stages[1].label.clone())
        };
        let download = t("common.download");
        let named = |key: &str| tv(key, &[("stage", Arg::Text(download.clone()))]);
        assert_eq!(stage(|_| {}), (false, percent_label(&download, 42.0)));
        assert_eq!(stage(|j| j.paused = true), (true, named("downloads.stage.paused")));
        assert_eq!(stage(|j| j.waiting_network = true), (true, named("downloads.stage.waiting")));
        assert_eq!(stage(|j| j.held_for_game = true), (true, named("downloads.stage.held")));
        let props = staged_progress(&job("update", "downloading", 10.0), "update");
        assert_eq!(props.stages[0].label, t("stages.check"));
        assert_eq!(percent_label("Download", 41.6), "Download · 42%");
    }

    #[test]
    fn the_shader_bar_checks_then_compiles_and_shows_full_while_finishing() {
        let shader =
            |phase: ShaderPhase, done: f64, total: f64| ShaderJob { phase, done, total, ..ShaderJob::default() };
        let checking = shader_progress(&shader(ShaderPhase::Scanning, 3.0, 10.0));
        assert_eq!(marks(&checking), [(Mark::Current, 30.0), (Mark::Todo, 0.0)]);
        assert_eq!(checking.stages.iter().map(|stage| stage.weight).collect::<Vec<_>>(), [1.0, 4.0]);
        let compiling = shader_progress(&shader(ShaderPhase::Compiling, 25.0, 20.0));
        assert_eq!(marks(&compiling), [(Mark::Done, 100.0), (Mark::Current, 100.0)]);
        let empty = shader_progress(&shader(ShaderPhase::Compiling, 4.0, 0.0));
        assert_eq!(empty.stages[1].fill, 0.0);
        for phase in [ShaderPhase::Finishing, ShaderPhase::Handing] {
            let finishing = shader_progress(&shader(phase, 1.0, 10.0));
            assert_eq!(marks(&finishing), [(Mark::Done, 100.0), (Mark::Current, 100.0)]);
        }
        let label = &compiling.stages[1].label;
        assert_eq!(*label, percent_label(&t("home.startBar.shaders.stepCompiling"), 100.0));
    }

    #[test]
    fn the_sheen_runs_only_on_a_started_running_step_of_a_busy_job() {
        let stage = |mark: Mark, fill: f64| Stage { id: "x", label: String::new(), weight: 1.0, fill, mark };
        assert!(sheened(&stage(Mark::Current, 5.0), false));
        assert!(!sheened(&stage(Mark::Current, 5.0), true));
        assert!(!sheened(&stage(Mark::Current, 0.0), false));
        assert!(!sheened(&stage(Mark::Done, 100.0), false));
        assert_eq!((label_ink(Mark::Done), label_ink(Mark::Todo)), (white(0.45), white(0.28)));
        assert_eq!(dot_look(Mark::Todo).border.map(|line| line.color), Some(white(0.25)));
    }

    #[test]
    fn a_growing_fill_starts_its_right_edge_where_the_old_fill_ended() {
        assert_eq!(reach(10.0, 60.0, 400.0, 0.0), -200.0);
        assert_eq!(reach(60.0, 10.0, 400.0, 0.0), 200.0);
        assert_eq!(reach(30.0, 60.0, 400.0, -40.0), -160.0);
    }

    #[test]
    fn the_badge_names_each_kind_and_falls_back_to_install() {
        assert_eq!(kind_label_key("download"), "ui.kindBadge.install");
        assert_eq!(kind_label_key("uninstall"), "ui.kindBadge.remove");
        assert_eq!(kind_label_key("shaders"), "ui.kindBadge.shaders");
        assert_eq!(kind_label_key("anything"), "ui.kindBadge.install");
        assert_eq!(t(kind_label_key("cleanup")), "Clean up");
    }
}
