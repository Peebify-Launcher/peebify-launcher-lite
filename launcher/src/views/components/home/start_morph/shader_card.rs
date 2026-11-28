// ------------ The Shader Card ------------
// The same frame for the compile that runs before a launch: the percent while compiling, Play now (which skips the
// rest until the game closes), the step it is on with its count and time left, and the two-step bar.

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role, States};
use peebify_ui::look::{Align, Content, Dim, Edges, Fill, Style};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::scene::{NodeId, Property};

use super::super::job_progress::{shader_progress, BadgeProps, KindBadge, StageBars};
use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{Hint, HintProps};
use crate::views::components::ui::{activated, flow, ink_to, label, plate, pressable, Ink};
use crate::views::data::games::GameId;
use crate::views::lib::custom_media::icon_src_for;
use crate::views::lib::format::{fmt_eta, fmt_number};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::PLAY;
use crate::views::lib::ipc_shaders::{skip_shaders, ShaderJob, ShaderPhase};
use crate::views::lib::motion::HOVER_MS;
use crate::views::theme::{self, white, RADIUS_TILE};
use super::{
    dot_look, fixed, flexible, game_name, line_look, name_look, percent_look, plant_bars, row_style, shown, stats_look,
    text_node, GameIcon,
};

#[derive(Clone, Debug, PartialEq)]
pub struct ShaderLook {
    pub percent: Option<String>,
    pub stage: String,
    pub stats: Option<String>,
}

// Works out the shader card's percent, step and count with time left for a compile.
pub fn shader_look(job: &ShaderJob) -> ShaderLook {
    let compiling = job.phase == ShaderPhase::Compiling;
    let percent = if job.total > 0.0 { (job.done / job.total * 100.0).min(100.0) } else { 0.0 };
    let mut stats = Vec::new();
    if compiling && job.total > 0.0 {
        let counts =
            [("done", Arg::Text(fmt_number(job.done, 0, 0))), ("total", Arg::Text(fmt_number(job.total, 0, 0)))];
        stats.push(tv("home.startBar.shaders.count", &counts));
        if job.eta > 0.0 {
            stats.push(tv("home.startBar.timeLeft", &[("time", Arg::Text(fmt_eta(job.eta)))]));
        }
    }
    let stage = match job.phase {
        ShaderPhase::Handing => tv("home.startBar.shaders.handing", &[("percent", Arg::Number(percent.round()))]),
        ShaderPhase::Finishing => t("home.startBar.shaders.finishing"),
        ShaderPhase::Compiling => t("home.startBar.shaders.compiling"),
        _ => t("home.startBar.shaders.checking"),
    };
    ShaderLook {
        percent: compiling.then(|| format!("{}%", percent.round())),
        stage,
        stats: (!stats.is_empty()).then(|| stats.join(" · ")),
    }
}

struct LaunchNow {
    hint: Hint,
    button: NodeId,
    ink: NodeId,
    hovered: bool,
}

const LAUNCH_INK: Ink = Ink { rest: white(0.8), hover: white(1.0) };

impl LaunchNow {
    // Builds the Play now button with its tip.
    fn plant(cx: &mut Cx, parent: NodeId) -> LaunchNow {
        let tip = HintProps { tip: Some(t("home.startBar.shaders.launchNowTip")), ..HintProps::default() };
        let mut hint = Hint::plant(cx, parent, tip);
        let Some(scene) = cx.scene() else {
            return LaunchNow { button: hint.node, ink: hint.node, hint, hovered: false };
        };
        scene.set_style(hint.node, Style { align: Align::Center, shrink: 0.0, ..flow() });
        let rest = plate(white(0.0), None, RADIUS_TILE);
        let button = scene.add(hint.node, Content::Box(rest));
        let padding = Edges { top: 0.0, right: 10.0, bottom: 0.0, left: 10.0 };
        let style = Style { size: (Dim::Auto, Dim::Px(28.0)), align: Align::Center, padding, ..flow() };
        scene.set_style(button, style);
        scene.set_input(button, pressable(Focus::Stop, false));
        let hover = Content::Box(plate(white(0.1), None, RADIUS_TILE));
        let press = Content::Box(plate(white(0.16), None, RADIUS_TILE));
        scene.set_states(button, States { hover: Some(hover), press: Some(press), press_scale: None, ms: HOVER_MS });
        let words = t("home.startBar.shaders.launchNow");
        scene.set_access(button, Access::new(Role::Button, &words));
        let ink = scene.add(button, Content::Group);
        scene.set_style(ink, row_style(6.0));
        scene.set_input(ink, Input { hit: Hit::None, ..Input::default() });
        let play = PathLook {
            shape: Shape::Icon(PLAY),
            view: (24.0, 24.0),
            stroke: Some((1.5, white(1.0))),
            fill: Some(Fill::Solid(white(1.0))),
            round: true,
            fixed_stroke: false,
        };
        let icon = scene.add(ink, Content::Path(play));
        scene.set_style(icon, Style { size: (Dim::Px(12.0), Dim::Px(12.0)), shrink: 0.0, ..flow() });
        let text = scene.add(ink, Content::Text(label(&words, theme::sans(12.0, 500), white(1.0))));
        scene.set_style(text, Style { shrink: 0.0, ..flow() });
        scene.set(ink, Property::Opacity, LAUNCH_INK.opacity(false));
        hint.focus_with(button);
        LaunchNow { hint, button, ink, hovered: false }
    }

    // Lights the button on hover and returns a value when it is pressed, not when its tip took the click.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        let tipped = self.hint.event(cx, event);
        if let Event::Hover { node, on } = event {
            if *node == self.button {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    ink_to(scene, self.ink, LAUNCH_INK, self.hovered);
                }
            }
        }
        let clicked = matches!(event, Event::Click { node, .. } if *node == self.hint.node);
        if (activated(cx, self.button, event) || clicked) && !tipped {
            return Some(());
        }
        None
    }

    // Removes the chip together with its tooltip.
    fn remove(self, cx: &mut Cx) {
        self.hint.remove(cx);
    }
}

pub(super) struct ShaderCard {
    game: GameId,
    icon: GameIcon,
    name: NodeId,
    badge: KindBadge,
    percent: NodeId,
    launch: LaunchNow,
    stage: NodeId,
    dot: NodeId,
    stats: NodeId,
    bars: StageBars,
    look: Option<ShaderLook>,
}

impl ShaderCard {
    // Builds the shader card with its icon, name, badge, percent, Play now, step line and bars.
    pub(super) fn plant(cx: &mut Cx, card: NodeId, job: &ShaderJob, game: GameId) -> ShaderCard {
        let source = icon_src_for(game, &cx.stores.customization.game_icons);
        let planted = cx.scene().map(|scene| {
            let row = scene.add(card, Content::Group);
            scene.set_style(row, row_style(12.0));
            let icon = GameIcon::plant(scene, row, source);
            let title = scene.add(row, Content::Group);
            scene.set_style(title, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..row_style(8.0) });
            let name = text_node(scene, title, flexible());
            let percent = text_node(scene, row, fixed());
            let line = scene.add(card, Content::Group);
            let margin = Edges { top: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
            scene.set_style(line, Style { margin, ..row_style(6.0) });
            let stage = text_node(scene, line, fixed());
            let dot = text_node(scene, line, fixed());
            let stats = text_node(scene, line, fixed());
            (icon, [row, title, name, percent, stage, dot, stats])
        });
        let (icon, [row, title, name, percent, stage, dot, stats]) =
            planted.unwrap_or_else(|| (GameIcon { node: card, image: card, pictured: None, failed: None }, [card; 7]));
        let badge = KindBadge::plant(cx, title, BadgeProps { kind: "shaders".to_string(), compact: true });
        let launch = LaunchNow::plant(cx, row);
        let bars = plant_bars(cx, card, shader_progress(job), 10.0);
        let mut body = ShaderCard { game, icon, name, badge, percent, launch, stage, dot, stats, bars, look: None };
        body.set(cx, job, game);
        body
    }

    // Refreshes the shader card for the compile, redrawing its texts only when they changed.
    pub(super) fn set(&mut self, cx: &mut Cx, job: &ShaderJob, game: GameId) {
        let look = shader_look(job);
        let source = icon_src_for(game, &cx.stores.customization.game_icons);
        self.game = game;
        self.bars.set(cx, shader_progress(job));
        self.badge.set(cx, BadgeProps { kind: "shaders".to_string(), compact: true });
        let Some(scene) = cx.scene() else {
            return;
        };
        self.icon.set(scene, game, source);
        scene.set_content(self.name, Content::Text(name_look(game_name(game))));
        if self.look.as_ref() == Some(&look) {
            return;
        }
        scene.set_content(self.stage, Content::Text(line_look(&look.stage, 500, theme::ACCENT_A)));
        shown(scene, self.dot, look.stats.as_ref().map(|_| "·"), fixed(), dot_look);
        shown(scene, self.stats, look.stats.as_deref(), fixed(), |text| stats_look(text, false));
        shown(scene, self.percent, look.percent.as_deref(), fixed(), percent_look);
        self.look = Some(look);
    }

    // Handles icon fallback and Play now, which skips the rest of the compile until the game closes.
    pub(super) fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Some(scene) = cx.scene() {
            if self.icon.event(scene, self.game, event) {
                return true;
            }
        }
        let mut took = self.bars.event(cx, event);
        if self.launch.event(cx, event).is_some() {
            skip_shaders(cx, self.game.as_str(), |_, _, _| {});
            took = true;
        }
        took
    }

    // Removes the shader card's Play now button, bars and badge.
    pub(super) fn remove(self, cx: &mut Cx) {
        self.launch.remove(cx);
        self.bars.remove(cx);
        self.badge.remove(cx);
    }
}
