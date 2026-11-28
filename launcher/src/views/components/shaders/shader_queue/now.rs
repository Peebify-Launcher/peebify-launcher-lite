// ------------ Now ------------
// The running compile with its stage, name, big percent and time left, Pause or Resume and a quiet X to stop it.
// The percent's tooltip holds the counts, what was refused or skipped and any memory limit.

use peebify_ui::event::{Access, Event, Role, Value};
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Style};
use peebify_ui::scene::NodeId;

use super::super::shader_actions as actions;
use super::super::shader_cards::{
    column, framed, game_arg, glyph, grown, heading, hero, icon_look, micro, pane, put, quiet_look, row, set_pulse,
    shown, status_dot, track, FillProps, GameIcon, LiveFill,
};
use super::super::shader_charts::RateGraph;
use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{Hint, HintProps, IconButton, IconButtonProps, Placement, WRAPPED};
use crate::views::components::ui::{flow, plain_text, plate};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{PAUSE, PLAY, X};
use crate::views::lib::ipc_shaders::{ShaderGameStatus, ShaderQueueItem};
use crate::views::lib::shaders::{fmt_percent, fmt_secs, shader_game_name};
use crate::views::lib::shaders_queue::head_progress;
use crate::views::theme::{white, AMBER_300};
use super::{estimate_of, named, stages, STAGE_H};

struct StageBar {
    fills: Vec<LiveFill>,
    labels: Vec<NodeId>,
}

pub(super) struct RunningCard {
    pub(super) pane: NodeId,
    game_id: String,
    icon: GameIcon,
    dot: NodeId,
    stage: NodeId,
    name: NodeId,
    percent_hint: Hint,
    percent: NodeId,
    left: NodeId,
    pause: IconButton,
    stop: IconButton,
    stages: StageBar,
    graph: Option<RateGraph>,
    held: Option<bool>,
}

// Builds the Pause button, or Resume while the queue is paused.
fn pause_props(paused: bool) -> IconButtonProps {
    let (key, shape) = if paused { ("shaders.queue.resume", PLAY) } else { ("shaders.queue.pause", PAUSE) };
    IconButtonProps { label: t(key), icon: glyph(shape, 14.0), look: icon_look(), ..IconButtonProps::default() }
}

// Builds the quiet X that stops the running game and takes it off the queue.
fn stop_props(game_id: &str) -> IconButtonProps {
    IconButtonProps {
        label: tv("shaders.row.stopFor", &named(game_id)),
        tip: Some(t("shaders.queue.stopRemove")),
        placement: Placement::Left,
        icon: glyph(X, 14.0),
        look: quiet_look(),
        ..IconButtonProps::default()
    }
}

impl RunningCard {
    // Plants the running card with its header, numbers, buttons, three stage bars and speed graph.
    pub(super) fn plant(cx: &mut Cx, parent: NodeId, game_id: &str) -> Option<RunningCard> {
        let scene = cx.scene()?;
        let pane = pane(scene, parent, &t("shaders.overview.now"));
        scene.set_style(pane, Style { padding: framed(Edges::all(20.0)), ..column(18.0) });
        let top = put(scene, pane, Content::Group, row(16.0));
        let icon = GameIcon::plant(cx, top, game_id, 56.0, false);
        let scene = cx.scene()?;
        let info = put(scene, top, Content::Group, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(5.0) });
        let stage_row = put(scene, info, Content::Group, Style { min: (Dim::Px(0.0), Dim::Auto), ..row(6.0) });
        let dot = status_dot(scene, stage_row, white(1.0));
        let stage = put(scene, stage_row, plain_text(), Style { grow: 1.0, ..grown() });
        let name = put(scene, info, plain_text(), grown());
        let numbers = Style { direction: Direction::Column, align: Align::End, gap: (0.0, 6.0), shrink: 0.0, ..flow() };
        let numbers = put(scene, top, Content::Group, numbers);
        let percent_hint = Hint::plant(cx, numbers, HintProps { wrap: Some(WRAPPED), ..HintProps::default() });
        let scene = cx.scene()?;
        let percent = put(scene, percent_hint.node, plain_text(), flow());
        let left = put(scene, numbers, plain_text(), flow());
        let buttons = put(scene, top, Content::Group, Style { shrink: 0.0, ..row(2.0) });
        let pause = IconButton::plant(cx, buttons, pause_props(false));
        let stop = IconButton::plant(cx, buttons, stop_props(game_id));
        let scene = cx.scene()?;
        let block = put(scene, pane, Content::Group, column(8.0));
        let bars = put(scene, block, Content::Group, row(3.0));
        let names = put(scene, block, Content::Group, row(3.0));
        let mut fills = Vec::new();
        let mut labels = Vec::new();
        for _ in 0..3 {
            let Some(scene) = cx.scene() else {
                break;
            };
            let slot = put(scene, bars, Content::Group, Style { grow: 1.0, basis: Dim::Px(0.0), ..column(0.0) });
            let bar = track(scene, slot, STAGE_H);
            let style = Style { grow: 1.0, basis: Dim::Px(0.0), ..grown() };
            labels.push(put(scene, names, plain_text(), style));
            fills.push(LiveFill::plant(cx, bar, STAGE_H, FillProps::default()));
        }
        let graph = RateGraph::plant(cx, pane);
        let stages = StageBar { fills, labels };
        let game_id = game_id.to_string();
        Some(RunningCard {
            pane,
            game_id,
            icon,
            dot,
            stage,
            name,
            percent_hint,
            percent,
            left,
            pause,
            stop,
            stages,
            graph,
            held: None,
        })
    }

    // Redraws the running card from the job's progress, its stages and its speed samples.
    pub(super) fn update(
        &mut self,
        cx: &mut Cx,
        item: &ShaderQueueItem,
        game: Option<&ShaderGameStatus>,
        paused: bool,
    ) {
        let job = cx.stores.shaders.jobs.get(&item.game_id).cloned();
        let rates = cx.stores.shaders.rates.get(&item.game_id).map(|rates| rates.values.clone()).unwrap_or_default();
        let name = shader_game_name(&item.game_id);
        let progress = head_progress(item, job.as_ref(), paused, game);
        let left = match (progress.stalled, progress.left.is_empty()) {
            (true, _) => String::new(),
            (false, true) if progress.held => String::new(),
            (false, true) => fmt_secs(estimate_of(item, game)),
            (false, false) => progress.left.clone(),
        };
        let staged = stages(item, job.as_ref(), progress.percent);
        self.game_id.clone_from(&item.game_id);
        self.icon.set(cx, &item.game_id, false);
        self.pause.set(cx, pause_props(paused));
        self.stop.set(cx, stop_props(&item.game_id));
        let tip = [progress.text.clone(), progress.threads.clone()].into_iter().filter(|part| !part.is_empty());
        let tip = Some(tip.collect::<Vec<_>>().join(" · "));
        self.percent_hint.set(cx, HintProps { tip, wrap: Some(WRAPPED), ..HintProps::default() });
        for (at, fill) in self.stages.fills.iter_mut().enumerate() {
            let props =
                FillProps { value: staged.fills[at], shimmer: at == staged.current && !progress.held, color: None };
            fill.set(cx, STAGE_H, props);
        }
        if let Some(graph) = self.graph.as_mut() {
            graph.set(cx, &rates, &tv("shaders.overview.rateChartFor", &[game_arg(&name)]));
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let ink = if progress.held { AMBER_300 } else { white(1.0) };
        scene.set_content(self.dot, Content::Box(plate(ink, None, 3.5)));
        scene.set_content(self.stage, micro(&progress.stage, ink));
        scene.set_content(self.name, heading(&name));
        let shown_percent = if progress.counted { fmt_percent(progress.percent) } else { "–".to_string() };
        scene.set_content(self.percent, hero(&shown_percent));
        let left_words = tv("shaders.queue.left", &[("time", Arg::Text(left.clone()))]);
        scene.set_content(self.left, micro(&left_words, white(0.55)));
        scene.set_style(self.left, shown(flow(), !left.is_empty()));
        let value = match progress.counted {
            true => Value::Number { now: progress.percent.round(), min: 0.0, max: 100.0, step: 1.0 },
            false => Value::Text(progress.stage.clone()),
        };
        let bar_name = tv("shaders.row.progress", &[game_arg(&name)]);
        scene.set_access(self.percent, Access { value: Some(value), ..Access::new(Role::ProgressBar, &bar_name) });
        for (at, label) in self.stages.labels.iter().enumerate() {
            let ink = match at.cmp(&staged.current) {
                std::cmp::Ordering::Less => white(0.6),
                std::cmp::Ordering::Equal => white(1.0),
                std::cmp::Ordering::Greater => white(0.45),
            };
            scene.set_content(*label, micro(&staged.labels[at], ink));
        }
        if self.held != Some(progress.held) {
            set_pulse(scene, self.dot, !progress.held);
            self.held = Some(progress.held);
        }
    }

    // Pauses or resumes the queue, or stops the running game, telling whether the card took the event.
    pub(super) fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut took = self.icon.event(cx, event) | self.percent_hint.event(cx, event);
        for fill in self.stages.fills.iter_mut() {
            took |= fill.event(cx, event);
        }
        if took {
            return true;
        }
        if self.pause.event(cx, event).is_some() {
            let paused = cx.stores.shaders.queue.paused;
            actions::pause_queue(cx, !paused);
        } else if self.stop.event(cx, event).is_some() {
            let id = self.game_id.clone();
            actions::remove_from_queue(cx, &id);
        } else {
            return false;
        }
        true
    }
}
