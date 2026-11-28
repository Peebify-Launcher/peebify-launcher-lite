// ------------ Shader Game ------------
// The right pane while a game is picked: its name and status with Add to queue and Compile now (Stop while it
// works), how much is compiled, how long it takes and its cache, its two switches, and when it last compiled with Clear.

use peebify_ui::event::{Access, Event, Role, Value};
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Style};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::Color;

use super::shader_actions as actions;
use super::shader_cards::{
    column, game_arg, glyph, grown, heading, hero, micro, num, pane, para, put, row, rule, rule_left, ruled, set_pulse,
    shown, status_dot, track, words, CardLink, FillProps, GameIcon, LiveFill,
};
use super::shader_navigator::{words_for, GameWords};
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps, Toggle, ToggleProps, Variant};
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement};
use crate::views::components::ui::{flow, plain_text, plate};
use crate::views::lib::format::{fmt_bytes, fmt_rel_time};
use crate::views::lib::hooks;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{PLUS, ZAP};
use crate::views::lib::ipc_shaders::{
    ShaderFinishedItem, ShaderGameStatus, ShaderJob, ShaderOutcome, ShaderRecorderPhase,
};
use crate::views::lib::shaders::{finished_note, fmt_secs, percent_of, row_counts, shows_recording_card};
use crate::views::lib::shaders_cache::{record_limit_reached, record_limit_text};
use crate::views::lib::shaders_charts::driver_bytes;
use crate::views::theme::{white, WARNING};

// ------------ Words ------------
// The tiles' numbers, the recording switch's short line, and the footer: when it last compiled, or how the last
// compile ended when it failed or was stopped.

#[derive(Clone, Debug, PartialEq)]
pub struct StatWords {
    pub percent: f64,
    pub shown: String,
    pub counts: String,
    pub takes: String,
    pub cache: String,
}

// Gives the tiles' words: percent compiled, pipeline counts, time it takes and cache size, or dashes.
pub fn stat_words(game: &ShaderGameStatus, job: Option<&ShaderJob>) -> StatWords {
    let counts = row_counts(game, job.or(game.job.as_ref()));
    let percent = percent_of(counts.done, counts.total);
    let (shown, counted) = if counts.total > 0.0 {
        let vars = [
            ("count", Arg::Number(counts.total)),
            ("done", Arg::Text(num(counts.done))),
            ("n", Arg::Text(num(counts.total))),
        ];
        (format!("{}%", percent.floor()), tv("shaders.game.pipelines", &vars))
    } else {
        ("–".to_string(), t("shaders.games.nothingToCompile"))
    };
    let takes = game.estimate_secs.filter(|secs| *secs > 0.0).map(fmt_secs).unwrap_or_else(|| "–".to_string());
    let bytes = driver_bytes(game);
    let cache = if bytes > 0.0 { fmt_bytes(bytes) } else { "–".to_string() };
    StatWords { percent, shown, counts: counted, takes, cache }
}

// Builds the count arguments for a translated count line.
fn counted(n: f64) -> [(&'static str, Arg); 2] {
    [("count", Arg::Number(n)), ("n", Arg::Text(num(n)))]
}

// Gives the recording switch's line from the recorder's state, a block, the size limit or what is saved.
pub fn record_line(game: &ShaderGameStatus, name: &str, limit_mb: f64) -> String {
    let named = [game_arg(name)];
    match game.recorder.as_ref().map(|recorder| (recorder, recorder.phase)) {
        Some((recorder, ShaderRecorderPhase::Recording)) => {
            return tv("shaders.record.live", &counted(recorder.new_shaders))
        }
        Some((
            _,
            phase @ (ShaderRecorderPhase::Waiting | ShaderRecorderPhase::Attaching | ShaderRecorderPhase::Attached),
        )) => {
            return tv(&format!("shaders.record.phase.{}", phase.as_str()), &named);
        }
        Some((_, ShaderRecorderPhase::Full)) => return t("shaders.record.paused"),
        Some((recorder, ShaderRecorderPhase::Failed)) if recorder.hooked => return t("shaders.record.failedRecording"),
        Some((_, ShaderRecorderPhase::Failed)) => return tv("shaders.record.failedAttach", &named),
        _ => {}
    }
    if let Some(block) = game.record_block {
        return tv(&format!("shaders.record.block.{}", block.as_str()), &named);
    }
    if !game.record_enabled {
        return tv("shaders.record.off", &named);
    }
    if game.recorder_missed {
        return tv("shaders.record.failedAttach", &named);
    }
    if record_limit_reached(game, limit_mb) {
        return tv("shaders.record.full", &[("size", Arg::Text(record_limit_text(limit_mb)))]);
    }
    if game.recorded > 0.0 {
        tv("shaders.record.saved", &counted(game.recorded))
    } else {
        tv("shaders.record.onEmpty", &named)
    }
}

// Tells how the game's newest finished compile ended, only when it failed or was stopped.
pub fn last_ending(finished: &[ShaderFinishedItem], game_id: &str) -> Option<String> {
    let latest = finished.iter().filter(|item| item.game_id == game_id).fold(
        None,
        |latest: Option<&ShaderFinishedItem>, item| match latest {
            Some(latest) if item.at_ms <= latest.at_ms => Some(latest),
            _ => Some(item),
        },
    )?;
    matches!(latest.outcome, ShaderOutcome::Failed | ShaderOutcome::Stopped).then(|| {
        let note = finished_note(latest);
        tv(note.key, &note.vars)
    })
}

// Gives the footer line and whether it warns: a failed or stopped ending, or when it last compiled.
pub fn foot_words(game: &ShaderGameStatus, finished: &[ShaderFinishedItem], now: f64) -> (String, bool) {
    if let Some(ending) = last_ending(finished, &game.game_id) {
        return (ending, true);
    }
    let at = game.last_compile.as_ref().and_then(|last| last.at_ms).or(game.last_compile_ms).filter(|at| *at > 0.0);
    match at {
        Some(at) => (tv("shaders.game.lastCompiled", &[("time", Arg::Text(fmt_rel_time(at, now)))]), false),
        None => (t("shaders.compile.never"), false),
    }
}

// ------------ Header ------------
// The 56 px icon, the name and status line, and Add to queue or its place, Compile now, or Stop while it works.
// Each button is planted once and only shown while it applies, so it keeps its focus while its words change.

// Builds the Add to queue button for the named game.
fn add_props(name: &str) -> ButtonProps {
    let aria = Some(tv("shaders.row.queueFor", &[game_arg(name)]));
    ButtonProps { label: t("shaders.row.addToQueue"), icon: glyph(PLUS, 14.0), aria, ..ButtonProps::default() }
}

// Builds the accent Compile now button, disabled when the game cannot compile.
fn compile_props(name: &str, enabled: bool) -> ButtonProps {
    ButtonProps {
        label: t("shaders.row.compileNow"),
        variant: Variant::Accent,
        icon: glyph(ZAP, 14.0),
        disabled: !enabled,
        aria: Some(tv("shaders.row.compileFor", &[game_arg(name)])),
        ..ButtonProps::default()
    }
}

// Builds the Stop button for the named game.
fn stop_props(name: &str) -> ButtonProps {
    let aria = Some(tv("shaders.row.stopFor", &[game_arg(name)]));
    ButtonProps { label: t("shaders.row.stop"), aria, ..ButtonProps::default() }
}

struct Header {
    icon: GameIcon,
    name: NodeId,
    dot: NodeId,
    label: NodeId,
    sep: NodeId,
    reason: NodeId,
    slots: [NodeId; 4],
    queued: NodeId,
    add: ActionButton,
    compile: ActionButton,
    stop: ActionButton,
    pulsing: Option<bool>,
}

impl Header {
    // Plants the header's icon, name, status line and all four button slots.
    fn plant(cx: &mut Cx, parent: NodeId, id: &str) -> Option<Header> {
        let scene = cx.scene()?;
        let node =
            put(scene, parent, Content::Group, Style { wrap: true, align: Align::Center, gap: (16.0, 12.0), ..flow() });
        let icon = GameIcon::plant(cx, node, id, 56.0, false);
        let scene = cx.scene()?;
        let info =
            Style { grow: 1.0, shrink: 1.0, basis: Dim::Px(200.0), min: (Dim::Px(0.0), Dim::Auto), ..column(5.0) };
        let info = put(scene, node, Content::Group, info);
        let name = put(scene, info, plain_text(), grown());
        let status = put(scene, info, Content::Group, Style { min: (Dim::Px(0.0), Dim::Auto), ..row(7.0) });
        let dot = status_dot(scene, status, white(0.35));
        let label = put(scene, status, plain_text(), Style { shrink: 0.0, ..flow() });
        let sep = put(scene, status, Content::Text(words("·", 12.5, 400, white(0.2))), Style { shrink: 0.0, ..flow() });
        let reason = put(scene, status, plain_text(), Style { grow: 1.0, ..grown() });
        let buttons = put(scene, node, Content::Group, Style { shrink: 0.0, ..row(8.0) });
        let slots = [(); 4].map(|()| put(scene, buttons, Content::Group, shown(flow(), false)));
        let queued = put(scene, slots[0], plain_text(), flow());
        let name_of = crate::views::lib::shaders::shader_game_name(id);
        let add = ActionButton::plant(cx, slots[1], add_props(&name_of));
        let compile = ActionButton::plant(cx, slots[2], compile_props(&name_of, false));
        let stop = ActionButton::plant(cx, slots[3], stop_props(&name_of));
        Some(Header { icon, name, dot, label, sep, reason, slots, queued, add, compile, stop, pulsing: None })
    }

    // Updates the header's words and dot, and shows only the buttons that apply right now.
    fn update(&mut self, cx: &mut Cx, id: &str, words_of: &GameWords) {
        self.icon.set(cx, id, false);
        self.add.set(cx, add_props(&words_of.name));
        self.compile.set(cx, compile_props(&words_of.name, words_of.can_compile));
        self.stop.set(cx, stop_props(&words_of.name));
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.name, heading(&words_of.name));
        scene.set_access(self.name, Access::new(Role::Heading(2), &words_of.name));
        scene.set_content(self.dot, Content::Box(plate(words_of.dot, None, 3.5)));
        if self.pulsing != Some(words_of.pulsing) {
            set_pulse(scene, self.dot, words_of.pulsing);
            self.pulsing = Some(words_of.pulsing);
        }
        scene.set_content(self.label, Content::Text(words(&words_of.label, 12.5, 500, white(1.0))));
        let mut reason = words(&words_of.reason, 12.5, 400, white(0.7));
        reason.trim = peebify_ui::runs::Trim::Ellipsis;
        scene.set_content(self.reason, Content::Text(reason));
        let told = !words_of.reason.is_empty();
        scene.set_style(self.sep, shown(Style { shrink: 0.0, ..flow() }, told));
        scene.set_style(self.reason, shown(Style { grow: 1.0, ..grown() }, told));
        let position = words_of.queued.unwrap_or(0) as f64;
        let queued_words = tv("shaders.row.inQueueAt", &[("position", Arg::Number(position))]);
        scene.set_content(self.queued, Content::Text(words(&queued_words, 12.5, 400, white(0.7))));
        let working = words_of.working;
        let shows = [
            words_of.queued.is_some() && !working,
            words_of.queued.is_none() && words_of.can_compile && !working,
            !working,
            working,
        ];
        for (slot, on) in self.slots.iter().zip(shows) {
            scene.set_style(*slot, shown(flow(), on));
        }
    }

    // Queues, compiles or stops the game when its button is pressed, telling whether one was.
    fn event(&mut self, cx: &mut Cx, event: &Event, id: &str) -> bool {
        self.icon.event(cx, event);
        if self.add.event(cx, event).is_some() {
            actions::add_to_queue(cx, id);
        } else if self.compile.event(cx, event).is_some() {
            actions::compile_now(cx, id);
        } else if self.stop.event(cx, event).is_some() {
            actions::remove_from_queue(cx, id);
        } else {
            return false;
        }
        true
    }
}

// ------------ Tiles ------------
// One group box with three tiles: Compiled (the big percent, the pipelines and an 8 px meter), Takes and Cache.

struct Tiles {
    percent: NodeId,
    counts: NodeId,
    bar: NodeId,
    fill: LiveFill,
    takes: NodeId,
    cache_hint: Hint,
    cache: NodeId,
    labels: [NodeId; 3],
}

// Plants one stat tile, ruled on its left unless it is the first.
fn tile(scene: &mut Scene, parent: NodeId, grow: f32, first: bool) -> NodeId {
    let padding = Edges { top: 18.0, right: 20.0, bottom: 18.0, left: if first { 20.0 } else { 21.0 } };
    let style =
        Style { grow, shrink: 1.0, basis: Dim::Px(0.0), padding, min: (Dim::Px(0.0), Dim::Auto), ..column(12.0) };
    let look = if first { Content::Group } else { Content::Box(rule_left()) };
    put(scene, parent, look, style)
}

impl Tiles {
    // Plants the Compiled, Takes and Cache tiles with the meter and the cache tooltip.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<Tiles> {
        let scene = cx.scene()?;
        let group = pane(scene, parent, &t("shaders.game.compiled"));
        scene.set_style(group, Style { direction: Direction::Row, padding: Edges::all(1.0), ..grown() });
        let first = tile(scene, group, 1.5, true);
        let label_one = put(scene, first, plain_text(), grown());
        let line =
            put(scene, first, Content::Group, Style { wrap: true, align: Align::Baseline, gap: (10.0, 4.0), ..flow() });
        let percent = put(scene, line, plain_text(), flow());
        let counts = put(scene, line, plain_text(), grown());
        let bar = track(scene, first, 8.0);
        let fill = LiveFill::plant(cx, bar, 8.0, FillProps::default());
        let scene = cx.scene()?;
        let second = tile(scene, group, 1.0, false);
        let label_two = put(scene, second, plain_text(), grown());
        let takes = put(scene, second, plain_text(), flow());
        let third = tile(scene, group, 1.0, false);
        let label_three = put(scene, third, plain_text(), grown());
        let cache_hint = Hint::plant(cx, third, HintProps::default());
        let scene = cx.scene()?;
        scene.set_style(cache_hint.node, Style { align: Align::Start, ..flow() });
        let cache = put(scene, cache_hint.node, plain_text(), flow());
        let labels = [label_one, label_two, label_three];
        Some(Tiles { percent, counts, bar, fill, takes, cache_hint, cache, labels })
    }

    // Updates the tiles' numbers, the meter and the Windows cache part in the tooltip.
    fn update(&mut self, cx: &mut Cx, game: &ShaderGameStatus, stats: &StatWords, working: bool, name: &str) {
        self.fill.set(cx, 8.0, FillProps { value: stats.percent, shimmer: working, color: None });
        let tip = game
            .windows_cache_bytes
            .filter(|bytes| *bytes != 0.0)
            .map(|bytes| tv("shaders.overview.windowsPart", &[("size", Arg::Text(fmt_bytes(bytes)))]));
        self.cache_hint.set(cx, HintProps { tip, ..HintProps::default() });
        let Some(scene) = cx.scene() else {
            return;
        };
        for (node, key) in self.labels.iter().zip(["shaders.game.compiled", "shaders.game.takes", "shaders.game.cache"])
        {
            scene.set_content(*node, micro(&t(key), white(0.55)));
        }
        scene.set_content(self.percent, hero(&stats.shown));
        scene.set_content(self.counts, micro(&stats.counts, white(0.55)));
        let value = Value::Number { now: stats.percent.round(), min: 0.0, max: 100.0, step: 1.0 };
        let bar_name = tv("shaders.row.progress", &[game_arg(name)]);
        scene.set_access(self.bar, Access { value: Some(value), ..Access::new(Role::ProgressBar, &bar_name) });
        scene.set_content(self.takes, hero(&stats.takes));
        scene.set_content(self.cache, hero(&stats.cache));
    }

    // Passes events to the meter's fill and the cache tooltip.
    fn event(&mut self, cx: &mut Cx, event: &Event) {
        self.fill.event(cx, event);
        self.cache_hint.event(cx, event);
    }
}

// ------------ Switches ------------
// One group box: pre-compile this game, and record its shaders while you play, only for games that can be recorded.
// Turning recording on asks first, a blocked game says why in its tooltip, and an old recording can be deleted.

struct Switch {
    node: NodeId,
    title: NodeId,
    text: NodeId,
    hint: Hint,
    toggle: Toggle,
}

impl Switch {
    // Plants a switch row with its title, text and a toggle inside a tooltip.
    fn plant(cx: &mut Cx, parent: NodeId, ruled_top: bool) -> Option<Switch> {
        let scene = cx.scene()?;
        let padding = ruled(Edges { top: 16.0, right: 20.0, bottom: 16.0, left: 20.0 }, ruled_top, false);
        let style = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() };
        let node = put(scene, parent, Content::Box(rule(ruled_top, false, white(0.0))), style);
        let left = put(scene, node, Content::Group, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(4.0) });
        let title = put(scene, left, plain_text(), grown());
        let text = put(scene, left, plain_text(), Style { max: (Dim::Px(56.0 * 7.0), Dim::Auto), ..grown() });
        let mut hint = Hint::plant(cx, node, HintProps::default());
        let toggle = Toggle::plant(cx, hint.node, ToggleProps::default());
        hint.focus_with(toggle.node);
        Some(Switch { node, title, text, hint, toggle })
    }

    // Sets the switch's title, text, toggle state and tooltip.
    fn set(&mut self, cx: &mut Cx, title: &str, text: &str, props: ToggleProps, tip: Option<String>) {
        self.toggle.set(cx, props);
        self.hint.set(cx, HintProps { tip, placement: Placement::Left, wrap: None });
        if let Some(scene) = cx.scene() {
            scene.set_content(self.title, Content::Text(words(title, 14.0, 500, white(1.0))));
            scene.set_content(self.text, para(text, 12.5, white(0.55)));
        }
    }
}

// ------------ The Pane ------------
// The header, the tiles, the switches, and the footer line with Clear and its confirm dialog; under it, when nothing went
// wrong, a quiet line says the game keeps a shader cache of its own that Clear leaves alone.

pub struct GamePane {
    pub node: NodeId,
    pub game_id: String,
    header: Header,
    tiles: Tiles,
    enable: Switch,
    record: Switch,
    delete: CardLink,
    foot: NodeId,
    own: NodeId,
    clear: (Hint, ActionButton),
}

// Tells whether a recording is left on disk to delete while recording is off.
pub fn offers_delete(game: &ShaderGameStatus) -> bool {
    !game.record_enabled && game.recording_bytes > 0.0
}

// Builds the compact red Clear button for the named game.
fn clear_props(name: &str) -> ButtonProps {
    ButtonProps {
        label: t("shaders.row.clear"),
        size: crate::views::components::ui::controls::Size::Compact,
        variant: Variant::Danger,
        aria: Some(tv("shaders.row.clearFor", &[game_arg(name)])),
        ..ButtonProps::default()
    }
}

impl GamePane {
    // Plants the game pane with its header, tiles, switches, footer and Clear button.
    pub fn plant(cx: &mut Cx, parent: NodeId, game_id: &str) -> Option<GamePane> {
        let scene = cx.scene()?;
        let node = put(scene, parent, Content::Group, column(20.0));
        let header = Header::plant(cx, node, game_id)?;
        let tiles = Tiles::plant(cx, node)?;
        let scene = cx.scene()?;
        let switches = pane(scene, node, &t("shaders.game.precompile"));
        let enable = Switch::plant(cx, switches, false)?;
        let record = Switch::plant(cx, switches, true)?;
        let delete = CardLink::plant(cx, record.node, &t("shaders.record.delete"));
        let scene = cx.scene()?;
        scene.reorder(delete.node, 1);
        let style = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), ..flow() };
        let bottom = put(scene, node, Content::Group, style);
        let notes = Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(4.0) };
        let notes = put(scene, bottom, Content::Group, notes);
        let foot = put(scene, notes, plain_text(), grown());
        let own = put(scene, notes, plain_text(), shown(grown(), false));
        let tip = HintProps { tip: Some(t("shaders.row.clearTip")), placement: Placement::Left, wrap: None };
        let mut hint = Hint::plant(cx, bottom, tip);
        let button =
            ActionButton::plant(cx, hint.node, clear_props(&crate::views::lib::shaders::shader_game_name(game_id)));
        hint.focus_with(button.node);
        let mut pane = GamePane {
            node,
            game_id: game_id.to_string(),
            header,
            tiles,
            enable,
            record,
            delete,
            foot,
            own,
            clear: (hint, button),
        };
        pane.update(cx);
        Some(pane)
    }

    // Redraws the pane from the game's current status, doing nothing when the game is gone.
    pub fn update(&mut self, cx: &mut Cx) {
        let id = self.game_id.clone();
        let Some(game) =
            cx.stores.shaders.overview.as_ref().and_then(|o| o.games.iter().find(|g| g.game_id == id)).cloned()
        else {
            return;
        };
        let words_of = words_for(cx, &game);
        let stats = stat_words(&game, cx.stores.shaders.jobs.get(&id));
        let limit =
            cx.stores.settings.values.get("shaderRecordLimit").and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        let now = hooks::now(cx.ui);
        let (foot, warned) = foot_words(&game, &cx.stores.shaders.queue.finished, now);
        self.header.update(cx, &id, &words_of);
        self.tiles.update(cx, &game, &stats, words_of.working, &words_of.name);
        let enable = ToggleProps {
            checked: game.enabled,
            disabled: false,
            aria: Some(t("shaders.game.precompile")),
            compact: false,
        };
        self.enable.set(cx, &t("shaders.game.precompile"), &t("shaders.game.precompileText"), enable, None);
        let record = ToggleProps {
            checked: game.record_enabled,
            disabled: game.record_block.is_some(),
            aria: Some(tv("shaders.record.tip", &[game_arg(&words_of.name)])),
            compact: false,
        };
        let block = game
            .record_block
            .map(|block| tv(&format!("shaders.record.block.{}", block.as_str()), &[game_arg(&words_of.name)]));
        let line = record_line(&game, &words_of.name, limit);
        self.record.set(cx, &t("shaders.game.record"), &line, record, block);
        self.clear.1.set(cx, clear_props(&words_of.name));
        let recordable = shows_recording_card(&game);
        let Some(scene) = cx.scene() else {
            return;
        };
        let record_style = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), ..flow() };
        let padding = ruled(Edges { top: 16.0, right: 20.0, bottom: 16.0, left: 20.0 }, true, false);
        scene.set_style(self.record.node, shown(Style { padding, ..record_style }, recordable));
        scene.set_style(self.delete.node, shown(Style { shrink: 0.0, ..flow() }, offers_delete(&game)));
        let color: Color = if warned { WARNING } else { white(0.55) };
        let mut look = words(&foot, 11.5, 500, color);
        (look.wrap, look.line_height) = (Some(100_000.0), crate::views::theme::LEADING_SNUG);
        scene.set_content(self.foot, Content::Text(look));
        let own = tv("shaders.game.ownCache", &[game_arg(&words_of.name)]);
        scene.set_content(self.own, para(&own, 11.5, white(0.55)));
        scene.set_style(self.own, shown(grown(), game.own_cache && !warned));
    }

    // Handles the pane's buttons and switches, telling whether one of them took the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let id = self.game_id.clone();
        if self.header.event(cx, event, &id) {
            return true;
        }
        self.tiles.event(cx, event);
        self.enable.hint.event(cx, event);
        self.record.hint.event(cx, event);
        if let Some(on) = self.enable.toggle.event(cx, event) {
            actions::set_enabled(cx, &id, on);
            return true;
        }
        if let Some(on) = self.record.toggle.event(cx, event) {
            actions::set_record(cx, &id, on);
            return true;
        }
        if self.delete.event(cx, event).is_some() {
            actions::delete_recording(cx, &id);
            return true;
        }
        self.clear.0.event(cx, event);
        if self.clear.1.event(cx, event).is_some() {
            actions::clear(cx, &id);
            return true;
        }
        false
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Tests ------------
// The tiles' numbers, the recording switch's line for each recorder state, and the footer's last compile or ending.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc_shaders::{ShaderLastCompile, ShaderPhase, ShaderRecordBlock, ShaderRecorder};

    fn game() -> ShaderGameStatus {
        ShaderGameStatus { game_id: "genshin".to_string(), ..ShaderGameStatus::default() }
    }

    #[test]
    fn the_tiles_show_the_percent_compiled_the_time_and_the_cache() {
        let ready = ShaderGameStatus {
            items: 400.0,
            compiled: 100.0,
            estimate_secs: Some(360.0),
            cache_bytes: Some(2e9),
            ..game()
        };
        let stats = stat_words(&ready, None);
        assert_eq!((stats.percent, stats.shown.as_str()), (25.0, "25%"));
        let vars = [("count", Arg::Number(400.0)), ("done", Arg::Text(num(100.0))), ("n", Arg::Text(num(400.0)))];
        assert_eq!(stats.counts, tv("shaders.game.pipelines", &vars));
        assert_eq!((stats.takes, stats.cache), (fmt_secs(360.0), fmt_bytes(2e9)));
        let job = ShaderJob { phase: ShaderPhase::Compiling, done: 30.0, total: 60.0, ..ShaderJob::default() };
        assert_eq!(stat_words(&ready, Some(&job)).percent, 50.0);
        let empty = stat_words(&game(), None);
        assert_eq!((empty.shown.as_str(), empty.takes.as_str(), empty.cache.as_str()), ("–", "–", "–"));
        assert_eq!(empty.counts, t("shaders.games.nothingToCompile"));
    }

    #[test]
    fn the_recording_line_says_what_the_recorder_is_doing() {
        let name = "Genshin Impact";
        assert_eq!(record_line(&game(), name, 0.0), tv("shaders.record.off", &[game_arg(name)]));
        let recorder = |phase| Some(ShaderRecorder { phase, new_shaders: 4.0, ..ShaderRecorder::default() });
        let live = ShaderGameStatus { recorder: recorder(ShaderRecorderPhase::Recording), ..game() };
        assert_eq!(record_line(&live, name, 0.0), tv("shaders.record.live", &counted(4.0)));
        let attaching = ShaderGameStatus { recorder: recorder(ShaderRecorderPhase::Attaching), ..game() };
        assert_eq!(record_line(&attaching, name, 0.0), tv("shaders.record.phase.attaching", &[game_arg(name)]));
        let full = ShaderGameStatus { recorder: recorder(ShaderRecorderPhase::Full), ..game() };
        assert_eq!(record_line(&full, name, 0.0), t("shaders.record.paused"));
        let failed = ShaderGameStatus { recorder: recorder(ShaderRecorderPhase::Failed), ..game() };
        assert_eq!(record_line(&failed, name, 0.0), tv("shaders.record.failedAttach", &[game_arg(name)]));
        let blocked = ShaderGameStatus { record_block: Some(ShaderRecordBlock::Gpu), ..game() };
        assert_eq!(record_line(&blocked, name, 0.0), tv("shaders.record.block.gpu", &[game_arg(name)]));
        let on = ShaderGameStatus { record_enabled: true, recorded: 12.0, ..game() };
        assert_eq!(record_line(&on, name, 0.0), tv("shaders.record.saved", &counted(12.0)));
        let fresh = ShaderGameStatus { record_enabled: true, ..game() };
        assert_eq!(record_line(&fresh, name, 0.0), tv("shaders.record.onEmpty", &[game_arg(name)]));
        let missed = ShaderGameStatus { recorder_missed: true, recorded: 12.0, ..fresh.clone() };
        assert_eq!(record_line(&missed, name, 0.0), tv("shaders.record.failedAttach", &[game_arg(name)]));
        let off = ShaderGameStatus { record_enabled: false, ..missed };
        assert_eq!(record_line(&off, name, 0.0), tv("shaders.record.off", &[game_arg(name)]));
    }

    #[test]
    fn a_recording_can_be_deleted_only_once_recording_is_off_and_one_is_on_disk() {
        assert!(offers_delete(&ShaderGameStatus { recording_bytes: 9.0, ..game() }));
        assert!(!offers_delete(&ShaderGameStatus { recording_bytes: 9.0, record_enabled: true, ..game() }));
        assert!(!offers_delete(&game()));
    }

    #[test]
    fn the_footer_says_when_it_last_compiled_or_how_the_last_compile_ended() {
        let now = 10_000_000.0;
        assert_eq!(foot_words(&game(), &[], now), (t("shaders.compile.never"), false));
        let last = ShaderLastCompile { at_ms: Some(now - 7_200_000.0), ..ShaderLastCompile::default() };
        let done = ShaderGameStatus { last_compile: Some(last), ..game() };
        let when = tv("shaders.game.lastCompiled", &[("time", Arg::Text(fmt_rel_time(now - 7_200_000.0, now)))]);
        assert_eq!(foot_words(&done, &[], now), (when.clone(), false));
        let item = |outcome, at_ms| ShaderFinishedItem {
            game_id: "genshin".into(),
            outcome,
            at_ms,
            ..ShaderFinishedItem::default()
        };
        let stopped = [item(ShaderOutcome::Done, 1.0), item(ShaderOutcome::Stopped, 2.0)];
        assert_eq!(foot_words(&done, &stopped, now), (t("shaders.finished.stopped"), true));
        let fine = [item(ShaderOutcome::Failed, 1.0), item(ShaderOutcome::Done, 2.0)];
        assert_eq!(foot_words(&done, &fine, now), (when, false));
    }
}
