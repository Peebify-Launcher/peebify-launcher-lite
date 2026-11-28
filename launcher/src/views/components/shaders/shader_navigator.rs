// ------------ Shader Navigator ------------
// The Overview's left column: This PC and the compile queue, how many games are up to date, and every game with its
// one status line and its own buttons. Picking a row tells the Overview what the right pane shows.

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role, Value};
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::Color;

use super::shader_actions as actions;
use super::shader_cards::{
    bucket_color, column, game_arg, glyph, grown, icon_look, icon_tile, line, micro, num, pane, pick_row, put, row,
    rule, ruled, set_pulse, shown, stat, status_dot, tone, track, FillProps, GameIcon, LiveFill,
};
use super::shader_charts::{ChartPart, StackBar};
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps, Size, Variant};
use crate::views::components::ui::glyph as glyph_path;
use crate::views::components::ui::tooltip::{Hint, HintProps, IconButton, IconButtonProps, Placement, WRAPPED};
use crate::views::components::ui::{activated, flow, plain_box, plain_text, plant_icon, plate, pressable, Icon};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{CHEVRON_RIGHT, CPU, PLUS, ZAP};
use crate::views::lib::ipc_shaders::{
    ShaderGameStatus, ShaderJob, ShaderJobKind, ShaderPhase, ShaderQueueState, ShaderVendor,
};
use crate::views::lib::shaders::{
    addable_games, can_compile, fmt_secs, mods_note, percent_of, recorder_busy, row_counts, section_games,
    shader_game_name, shader_row_status, ShaderTone,
};
use crate::views::lib::shaders_cache::shares_download;
use crate::views::lib::shaders_charts::{library_counts, LibraryCounts, LIBRARY_BUCKETS};
use crate::views::lib::shaders_queue::{head_progress, queue_entry, queue_head, queue_waiting, ShaderQueueEntry};
use crate::views::store::shader_store::master;
use crate::views::theme::{white, AMBER_300, WARNING};

const LIST: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 18.0, contain: true };

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    ThisPc,
    Queue,
    Game(String),
}

// ------------ A Game's Words ------------
// What a game's status says, from its status, its live job and its place in the queue: the label (its place among
// the waiting games while queued), the short reason, the full story for the tooltip, the dot, and what it can do.

pub struct StatusContext {
    pub master: bool,
    pub before_launch: String,
    pub vendor: Option<ShaderVendor>,
    pub sharing: bool,
    pub driver: String,
}

impl StatusContext {
    // Gathers what every game's status reads: the master switch, launch rule, GPU vendor, sharing and driver.
    pub fn of(cx: &Cx) -> StatusContext {
        let gpu = cx.stores.shaders.overview.as_ref().and_then(|overview| overview.gpu.as_ref());
        StatusContext {
            master: master(&cx.stores.settings.values),
            before_launch: cx.stores.settings.values.get("shaderBeforeLaunch").cloned().unwrap_or_default(),
            vendor: gpu.map(|gpu| gpu.vendor),
            sharing: shares_download(&cx.stores.settings.values),
            driver: gpu
                .map(|gpu| gpu.driver_version.clone())
                .filter(|version| !version.is_empty())
                .unwrap_or_else(|| t("shaders.page.driverUnknown")),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GameWords {
    pub name: String,
    pub label: String,
    pub reason: String,
    pub tip: String,
    pub dot: Color,
    pub pulsing: bool,
    pub working: bool,
    pub percent: f64,
    pub muted: bool,
    pub can_compile: bool,
    pub queued: Option<usize>,
}

// Gives a game's place among the waiting games, counting from one, or nothing when it is not waiting.
pub fn waiting_place(queue: &ShaderQueueState, game_id: &str) -> Option<usize> {
    queue_waiting(queue).iter().position(|item| item.game_id == game_id).map(|at| at + 1)
}

// Works out a game's label, reason, tooltip, dot and meter from its status, job and queue place.
pub fn game_words(
    game: &ShaderGameStatus,
    job: Option<&ShaderJob>,
    entry: Option<ShaderQueueEntry>,
    place: Option<usize>,
    cx: &StatusContext,
) -> GameWords {
    let name = shader_game_name(&game.game_id);
    let live = job.or(game.job.as_ref());
    let status = shader_row_status(game, job, cx.master, entry.as_ref(), &cx.before_launch, cx.vendor, cx.sharing);
    let working = live.is_some_and(|job| {
        matches!(
            job.phase,
            ShaderPhase::Compiling | ShaderPhase::Scanning | ShaderPhase::Finishing | ShaderPhase::Handing
        )
    });
    let queued = entry.filter(|entry| entry.kind == ShaderJobKind::Compile && !entry.running).and(place);
    let count = status.count.unwrap_or(0.0);
    let vars = [
        ("percent", Arg::Number(status.percent.unwrap_or(0.0))),
        ("count", Arg::Number(count)),
        ("n", Arg::Text(num(count))),
    ];
    let label = match queued {
        Some(position) if status.label == "shaders.status.inQueue" => {
            tv("shaders.row.inQueueAt", &[("position", Arg::Number(position as f64))])
        }
        _ => tv(status.label, &vars),
    };
    let mut args = vec![
        ("count", Arg::Number(count)),
        ("n", Arg::Text(num(count))),
        ("total", Arg::Text(num(status.total.unwrap_or(0.0)))),
        ("driver", Arg::Text(cx.driver.clone())),
    ];
    args.extend(status.vars.iter().cloned());
    let reason = status.detail.map(|key| tv(key, &args)).unwrap_or_default();
    let eta = status.eta_secs.filter(|secs| *secs > 0.0).map(fmt_secs).unwrap_or_default();
    let extra: Vec<String> = [
        (working && !eta.is_empty() && !status.stalled)
            .then(|| tv("shaders.queue.left", &[("time", Arg::Text(eta.clone()))])),
        (!working && !eta.is_empty()).then(|| tv("shaders.status.estimate", &[("time", Arg::Text(eta.clone()))])),
        status.workers.zip(status.threads).filter(|(w, n)| *w != 0.0 && *n != 0.0).map(|(workers, threads)| {
            tv("shaders.queue.memoryLimit", &[("n", Arg::Text(num(workers))), ("max", Arg::Text(num(threads)))])
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    let long = status.long.map(|key| tv(key, &args)).unwrap_or_else(|| reason.clone());
    let tip = std::iter::once(label.clone())
        .chain(std::iter::once(long))
        .chain(extra)
        .chain(status.note.map(t))
        .chain(mods_note(game).map(t))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" Â· ");
    let counts = row_counts(game, live);
    let percent = if working { status.percent.unwrap_or(0.0) } else { percent_of(counts.done, counts.total) };
    let dot = if queued.is_some() { WARNING } else { tone(status.tone).dot };
    GameWords {
        name,
        label,
        reason,
        tip,
        dot,
        pulsing: working || recorder_busy(game),
        working,
        percent,
        muted: status.tone == ShaderTone::Idle && !working,
        can_compile: can_compile(game, cx.master),
        queued,
    }
}

// Works out a game's words from the stores' current status, job and queue.
pub fn words_for(cx: &Cx, game: &ShaderGameStatus) -> GameWords {
    let context = StatusContext::of(cx);
    let queue = &cx.stores.shaders.queue;
    let entry = queue_entry(queue, &game.game_id);
    let place = waiting_place(queue, &game.game_id);
    game_words(game, cx.stores.shaders.jobs.get(&game.game_id), entry, place, &context)
}

// ------------ The Two Rows On Top ------------
// This PC with the card's short name, and the queue with what it is doing: the stage and how many wait while a game
// compiles (a pulsing dot, amber and still while held), paused, how many wait, or nothing compiling.

// Shortens a GPU name by dropping the brand and trademark marks.
pub fn short_gpu_name(name: &str) -> String {
    let mut short = name.replace("(R)", "").replace("(TM)", "").replace("(tm)", "");
    for brand in ["NVIDIA ", "AMD ", "Intel "] {
        if let Some(rest) = short.strip_prefix(brand) {
            short = rest.to_string();
        }
    }
    short.split_whitespace().collect::<Vec<_>>().join(" ")
}

// Gives the queue row's line and its dot: pulsing while running, amber while held, none when idle.
pub fn queue_line(
    queue: &ShaderQueueState,
    job: Option<&ShaderJob>,
    game: Option<&ShaderGameStatus>,
) -> (String, Option<bool>) {
    let waiting = queue_waiting(queue).len();
    if let Some(item) = queue_head(queue) {
        let progress = head_progress(item, job, queue.paused, game);
        let text = if waiting > 0 {
            tv(
                "shaders.nav.running",
                &[("stage", Arg::Text(progress.stage.clone())), ("n", Arg::Number(waiting as f64))],
            )
        } else {
            progress.stage
        };
        return (text, Some(progress.held));
    }
    let text = if queue.paused {
        t("shaders.queue.paused")
    } else if waiting > 0 {
        tv("shaders.nav.waiting", &[("count", Arg::Number(waiting as f64))])
    } else {
        t("shaders.overview.idleTitle")
    };
    (text, None)
}

struct NavRow {
    node: NodeId,
    name: NodeId,
    dot: NodeId,
    sub: NodeId,
    chevron: NodeId,
    drawn: Option<(String, String, Option<bool>, bool)>,
}

impl NavRow {
    // Plants one of the two top rows with its icon tile, name, dot, line and chevron.
    fn plant(scene: &mut Scene, parent: NodeId, shape: &'static [&'static str]) -> NavRow {
        let padding = Edges::all(8.0);
        let node = put(scene, parent, plain_box(), Style { padding, ..row(12.0) });
        scene.set_input(node, pressable(Focus::Stop, false));
        pick_row(scene, node, false);
        let tile = icon_tile(scene, node, (36.0, 8.0, white(0.05)), Icon { shape, size: 16.0, spin: false });
        scene.set_input(tile, Input { hit: Hit::None, ..Input::default() });
        let words =
            put(scene, node, Content::Group, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(3.0) });
        let name = put(scene, words, plain_text(), grown());
        let sub_row = put(scene, words, Content::Group, Style { min: (Dim::Px(0.0), Dim::Auto), ..row(6.0) });
        let dot = status_dot(scene, sub_row, white(1.0));
        let sub = put(scene, sub_row, plain_text(), Style { grow: 1.0, ..grown() });
        let chevron = plant_icon(scene, node, Icon { shape: CHEVRON_RIGHT, size: 16.0, spin: false }, white(0.4));
        NavRow { node, name, dot, sub, chevron, drawn: None }
    }

    // Redraws a top row's name, line, dot and picked look only when something changed.
    fn set(&mut self, scene: &mut Scene, name: &str, sub: &str, dot: Option<bool>, picked: bool) {
        let wanted = (name.to_string(), sub.to_string(), dot, picked);
        if self.drawn.as_ref() == Some(&wanted) {
            return;
        }
        let was = self.drawn.as_ref().map(|drawn| drawn.2);
        scene.set_content(self.name, line(name, 13.5, 600, white(1.0)));
        scene.set_content(self.sub, micro(sub, white(0.55)));
        let shade = if dot == Some(true) { AMBER_300 } else { white(1.0) };
        scene.set_content(self.dot, Content::Box(plate(shade, None, 3.5)));
        scene.set_style(
            self.dot,
            shown(Style { size: (Dim::Px(7.0), Dim::Px(7.0)), shrink: 0.0, ..flow() }, dot.is_some()),
        );
        if was != Some(dot) {
            set_pulse(scene, self.dot, dot == Some(false));
        }
        let ink = if picked { white(0.7) } else { white(0.4) };
        scene.set_content(self.chevron, Content::Path(glyph_path(CHEVRON_RIGHT, ink)));
        pick_row(scene, self.node, picked);
        let access = Access { current: picked, description: Some(sub.to_string()), ..Access::new(Role::Button, name) };
        scene.set_access(self.node, access);
        self.drawn = Some(wanted);
    }
}

// ------------ Summary ------------
// How many games are up to date over the four groups as one bar, and Add all ready while games are ready and the
// queue is empty.

// Gives the summary bar's four bucket parts and a label naming the buckets that have games.
pub fn bucket_parts(counts: &LibraryCounts) -> (Vec<ChartPart>, String) {
    let parts = LIBRARY_BUCKETS
        .iter()
        .map(|b| ChartPart { key: b.as_str().to_string(), value: counts.of(*b) as f64, color: bucket_color(*b) })
        .collect();
    let named =
        |bucket| t(&format!("shaders.buckets.{}", crate::views::lib::shaders_charts::LibraryBucket::as_str(bucket)));
    let label = LIBRARY_BUCKETS
        .iter()
        .filter(|b| counts.of(**b) > 0)
        .map(|b| format!("{} {}", counts.of(*b), named(*b)))
        .collect::<Vec<_>>()
        .join(", ");
    (parts, label)
}

// Gives how many games are up to date out of the total.
pub fn up_to_date(counts: &LibraryCounts, total: usize) -> String {
    tv(
        "shaders.overview.ofTotal",
        &[("n", Arg::Text(num(counts.current as f64))), ("total", Arg::Text(num(total as f64)))],
    )
}

// Builds the accent Add all ready button with the ready count.
fn add_ready_props(n: usize) -> ButtonProps {
    let label = tv("shaders.library.addReady", &[("count", Arg::Number(n as f64))]);
    ButtonProps { label, size: Size::Sm, icon: glyph(PLUS, 14.0), variant: Variant::Accent, ..ButtonProps::default() }
}

struct Summary {
    stat: NodeId,
    caption: NodeId,
    slot: NodeId,
    add: ActionButton,
    bar: StackBar,
    shows: bool,
}

impl Summary {
    // Plants the summary with its up to date number, caption, hidden Add all ready button and bar.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<Summary> {
        let scene = cx.scene()?;
        let padding = ruled(Edges { top: 14.0, right: 14.0, bottom: 12.0, left: 14.0 }, true, false);
        let node = put(scene, parent, Content::Box(rule(true, false, white(0.0))), Style { padding, ..column(10.0) });
        let line_style = Style {
            align: Align::Center,
            justify: Align::Between,
            gap: (12.0, 0.0),
            min: (Dim::Auto, Dim::Px(34.0)),
            ..flow()
        };
        let top = put(scene, node, Content::Group, line_style);
        let words = put(scene, top, Content::Group, Style { align: Align::Baseline, gap: (7.0, 0.0), ..grown() });
        let stat = put(scene, words, plain_text(), flow());
        let caption = put(scene, words, plain_text(), grown());
        let slot = put(scene, top, Content::Group, shown(flow(), false));
        let add = ActionButton::plant(cx, slot, add_ready_props(0));
        let bar = StackBar::plant(cx, node);
        Some(Summary { stat, caption, slot, add, bar, shows: false })
    }

    // Updates the summary bar and shows Add all ready only while games are ready and the queue is empty.
    fn update(&mut self, cx: &mut Cx, games: &[ShaderGameStatus], on: bool) {
        let counts = library_counts(games, on);
        let (parts, label) = bucket_parts(&counts);
        self.bar.set(cx, parts, games.len() as f64, &label);
        let queue = &cx.stores.shaders.queue;
        let ready = addable_games(games, queue, on).len();
        self.shows = ready > 0 && queue.items.is_empty();
        self.add.set(cx, add_ready_props(ready));
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.stat, stat(&up_to_date(&counts, games.len())));
        scene.set_content(self.caption, micro(&t("shaders.overview.gamesUpToDate"), white(0.55)));
        scene.set_style(self.slot, shown(flow(), self.shows));
    }

    // Adds every ready game to the queue when Add all ready is pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.shows && self.add.event(cx, event).is_some() {
            actions::add_ready(cx);
            return true;
        }
        false
    }
}

// ------------ A Game Row ------------
// Icon, name and one status line with the full story in its tooltip, and a 3 px meter while it works.
// Stop shows while working, else Add to queue when free, and Compile on every other row, off when it cannot compile.

// Builds a row's compact Compile button, disabled when the game cannot compile.
fn compile_props(name: &str, enabled: bool) -> ButtonProps {
    ButtonProps {
        label: t("shaders.row.compile"),
        size: Size::Compact,
        disabled: !enabled,
        aria: Some(tv("shaders.row.compileFor", &[game_arg(name)])),
        ..ButtonProps::default()
    }
}

// Builds a row's compact Stop button.
fn stop_props(name: &str) -> ButtonProps {
    let aria = Some(tv("shaders.row.stopFor", &[game_arg(name)]));
    ButtonProps { label: t("shaders.row.stop"), size: Size::Compact, aria, ..ButtonProps::default() }
}

// Builds a row's Add to queue icon button with its tooltip.
fn add_props(name: &str) -> IconButtonProps {
    IconButtonProps {
        label: tv("shaders.row.queueFor", &[game_arg(name)]),
        tip: Some(t("shaders.row.addToQueue")),
        icon: glyph(PLUS, 14.0),
        look: icon_look(),
        ..IconButtonProps::default()
    }
}

struct GameRow {
    id: String,
    node: NodeId,
    main: NodeId,
    icon: GameIcon,
    name: NodeId,
    hint: Hint,
    dot: NodeId,
    label: NodeId,
    meter: NodeId,
    fill: LiveFill,
    slots: [NodeId; 3],
    stop: ActionButton,
    add: IconButton,
    compile: ActionButton,
    drawn: Option<(GameWords, bool)>,
}

impl GameRow {
    // Plants a game row with its icon, name, status line, meter and three button slots.
    fn plant(cx: &mut Cx, parent: NodeId, id: &str) -> Option<GameRow> {
        let scene = cx.scene()?;
        let padding = Edges { top: 7.0, right: 8.0, bottom: 7.0, left: 8.0 };
        let node = put(scene, parent, plain_box(), Style { padding, ..row(4.0) });
        scene.set_input(node, pressable(Focus::Stop, false));
        pick_row(scene, node, false);
        let margin = Edges { right: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
        let main =
            put(scene, node, Content::Group, Style { grow: 1.0, margin, min: (Dim::Px(0.0), Dim::Auto), ..row(12.0) });
        let icon = GameIcon::plant(cx, main, id, 36.0, false);
        let scene = cx.scene()?;
        let words =
            put(scene, main, Content::Group, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(4.0) });
        let name = put(scene, words, plain_text(), grown());
        let hint = Hint::plant(cx, words, HintProps { tip: None, placement: Placement::Right, wrap: Some(WRAPPED) });
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { align: Align::Center, gap: (6.0, 0.0), ..grown() });
        scene.set_input(hint.node, Input { hit: Hit::Box, cursor: Cursor::Pointer, ..Input::default() });
        let dot = status_dot(scene, hint.node, white(0.35));
        let label = put(scene, hint.node, plain_text(), Style { grow: 1.0, ..grown() });
        let meter = put(scene, words, Content::Group, shown(column(0.0), false));
        let bar = track(scene, meter, 3.0);
        let fill = LiveFill::plant(cx, bar, 3.0, FillProps::default());
        let scene = cx.scene()?;
        let slots = [(); 3].map(|()| put(scene, node, Content::Group, shown(flow(), false)));
        let name_of = shader_game_name(id);
        let stop = ActionButton::plant(cx, slots[0], stop_props(&name_of));
        let add = IconButton::plant(cx, slots[1], add_props(&name_of));
        let compile = ActionButton::plant(cx, slots[2], compile_props(&name_of, false));
        let id = id.to_string();
        Some(GameRow {
            id,
            node,
            main,
            icon,
            name,
            hint,
            dot,
            label,
            meter,
            fill,
            slots,
            stop,
            add,
            compile,
            drawn: None,
        })
    }

    // Redraws a game row from its words and shows only the buttons that apply right now.
    fn update(&mut self, cx: &mut Cx, words: GameWords, picked: bool) {
        self.icon.set(cx, &self.id.clone(), false);
        let fill = FillProps { value: words.percent, shimmer: false, color: None };
        self.fill.set(cx, 3.0, fill);
        self.hint.set(cx, HintProps { tip: Some(words.tip.clone()), placement: Placement::Right, wrap: Some(WRAPPED) });
        self.stop.set(cx, stop_props(&words.name));
        self.add.set(cx, add_props(&words.name));
        self.compile.set(cx, compile_props(&words.name, words.can_compile));
        let wanted = (words, picked);
        if self.drawn.as_ref() == Some(&wanted) {
            return;
        }
        let was = self.drawn.as_ref().map(|(drawn, _)| drawn.pulsing);
        let (words, picked) = wanted;
        let Some(scene) = cx.scene() else {
            return;
        };
        pick_row(scene, self.node, picked);
        scene.set(self.main, Property::Opacity, if words.muted { 0.6 } else { 1.0 });
        scene.set_content(self.name, line(&words.name, 13.5, 600, white(1.0)));
        scene.set_content(self.dot, Content::Box(plate(words.dot, None, 3.5)));
        if was != Some(words.pulsing) {
            set_pulse(scene, self.dot, words.pulsing);
        }
        scene.set_content(self.label, micro(&words.label, white(0.85)));
        scene.set_style(self.meter, shown(column(0.0), words.working));
        let shows = [words.working, !words.working && words.can_compile && words.queued.is_none(), !words.working];
        for (slot, on) in self.slots.iter().zip(shows) {
            scene.set_style(*slot, shown(flow(), on));
        }
        let value = Value::Text(words.label.clone());
        let access = Access { current: picked, value: Some(value), ..Access::new(Role::Button, &words.name) };
        scene.set_access(self.node, access);
        self.drawn = Some((words, picked));
    }

    // Tells whether a node is the row itself or its status line.
    fn owns(&self, node: NodeId) -> bool {
        node == self.node || node == self.hint.node
    }

    // Handles a row's buttons and tells whether the row was picked, false when a button took it.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<bool> {
        self.icon.event(cx, event);
        self.fill.event(cx, event);
        self.hint.event(cx, event);
        let (working, can) =
            self.drawn.as_ref().map_or((false, false), |(words, _)| (words.working, words.can_compile));
        if working && self.stop.event(cx, event).is_some() {
            actions::remove_from_queue(cx, &self.id);
            return Some(false);
        }
        if !working && self.add.event(cx, event).is_some() {
            actions::add_to_queue(cx, &self.id);
            return Some(false);
        }
        if !working && can && self.compile.event(cx, event).is_some() {
            actions::compile_now(cx, &self.id);
            return Some(false);
        }
        let picked = match event {
            Event::Click { node, .. } => self.owns(*node),
            _ => activated(cx, self.node, event),
        };
        picked.then_some(true)
    }
}

// ------------ The Column ------------
// One group box at most 380 px wide: the two rows, the summary, then the games in today's order (ready games first)
// scrolling on their own.

pub struct Navigator {
    pub node: NodeId,
    pc: NavRow,
    queue: NavRow,
    summary: Option<Summary>,
    list: NodeId,
    rows: Vec<GameRow>,
    picked: Pick,
}

impl Navigator {
    // Plants the navigator with the two top rows, the summary and the scrolling game list.
    pub fn plant(cx: &mut Cx, parent: NodeId, picked: Pick) -> Option<Navigator> {
        let scene = cx.scene()?;
        let node = pane(scene, parent, &t("shaders.nav.label"));
        let min = (Dim::Px(300.0), Dim::Px(0.0));
        let style = Style { direction: Direction::Column, shrink: 1.0, basis: Dim::Px(380.0), min, ..flow() };
        scene.set_style(node, style);
        let top = put(scene, node, Content::Group, Style { padding: Edges::all(6.0), ..column(2.0) });
        let pc = NavRow::plant(scene, top, CPU);
        let queue = NavRow::plant(scene, top, ZAP);
        let summary = Summary::plant(cx, node);
        let scene = cx.scene()?;
        let list = scene.add(node, Content::Scroll(LIST));
        let padding = Edges { top: 0.0, right: 6.0, bottom: 12.0, left: 6.0 };
        let list_style =
            Style { grow: 1.0, basis: Dim::Pct(0.0), min: (Dim::Auto, Dim::Px(0.0)), padding, ..column(2.0) };
        scene.set_style(list, list_style);
        let mut nav = Navigator { node, pc, queue, summary, list, rows: Vec::new(), picked };
        nav.update(cx);
        Some(nav)
    }

    // Marks another row as picked and redraws the column.
    pub fn pick(&mut self, cx: &mut Cx, picked: Pick) {
        self.picked = picked;
        self.update(cx);
    }

    // Redraws the top rows, summary and game rows from the current overview and queue.
    pub fn update(&mut self, cx: &mut Cx) {
        let Some(overview) = cx.stores.shaders.overview.clone() else {
            return;
        };
        let on = master(&cx.stores.settings.values);
        let queue = cx.stores.shaders.queue.clone();
        let head = queue_head(&queue).map(|item| item.game_id.clone());
        let head_job = head.as_ref().and_then(|id| cx.stores.shaders.jobs.get(id));
        let head_game = head.as_ref().and_then(|id| overview.games.iter().find(|game| game.game_id == *id));
        let (queue_text, queue_dot) = queue_line(&queue, head_job, head_game);
        let gpu = overview.gpu.as_ref().map(|gpu| short_gpu_name(&gpu.name)).unwrap_or_default();
        let picked = self.picked.clone();
        if let Some(scene) = cx.scene() {
            self.pc.set(scene, &t("shaders.nav.thisPc"), &gpu, None, picked == Pick::ThisPc);
            self.queue.set(scene, &t("shaders.nav.queue"), &queue_text, queue_dot, picked == Pick::Queue);
        }
        if let Some(summary) = self.summary.as_mut() {
            summary.update(cx, &overview.games, on);
        }
        let sections = section_games(&overview.games, shader_game_name, on);
        let list: Vec<ShaderGameStatus> =
            sections.ready.iter().chain(sections.other.iter()).map(|g| (*g).clone()).collect();
        self.place_rows(cx, &list);
        for (row, game) in self.rows.iter_mut().zip(&list) {
            let words = words_for(cx, game);
            row.update(cx, words, picked == Pick::Game(game.game_id.clone()));
        }
    }

    // Keeps the rows of games still listed, plants new ones and puts them in the list's order.
    fn place_rows(&mut self, cx: &mut Cx, list: &[ShaderGameStatus]) {
        let mut kept: Vec<GameRow> = Vec::new();
        for row in self.rows.drain(..) {
            if list.iter().any(|game| game.game_id == row.id) {
                kept.push(row);
            } else if let Some(scene) = cx.scene() {
                scene.remove(row.node);
            }
        }
        for game in list {
            match kept.iter().position(|row| row.id == game.game_id) {
                Some(at) => self.rows.push(kept.remove(at)),
                None => self.rows.extend(GameRow::plant(cx, self.list, &game.game_id)),
            }
        }
        if let Some(scene) = cx.scene() {
            for (index, row) in self.rows.iter().enumerate() {
                scene.reorder(row.node, index);
            }
        }
    }

    // Tells which row the user picked, or nothing when no row was picked.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Pick> {
        if self.summary.as_mut().is_some_and(|summary| summary.event(cx, event)) {
            return None;
        }
        if activated(cx, self.pc.node, event) {
            return Some(Pick::ThisPc);
        }
        if activated(cx, self.queue.node, event) {
            return Some(Pick::Queue);
        }
        let mut picked = None;
        for row in self.rows.iter_mut() {
            if row.event(cx, event) == Some(true) {
                picked = Some(Pick::Game(row.id.clone()));
            }
        }
        picked
    }
}

// ------------ Tests ------------
// A game's words (its place among the waiting games, Compile on every row, the meter while it works), the card's
// short name, the queue row's line and the summary's numbers.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc_shaders::{ShaderEngine, ShaderQueueItem, ShaderQueueSource, ShaderStatusCode};

    fn context() -> StatusContext {
        StatusContext {
            master: true,
            before_launch: "always".to_string(),
            vendor: Some(ShaderVendor::Nvidia),
            sharing: true,
            driver: "591.44".to_string(),
        }
    }

    fn game() -> ShaderGameStatus {
        ShaderGameStatus {
            game_id: "genshin".to_string(),
            supported: true,
            enabled: true,
            engine: Some(ShaderEngine::Unity),
            api: "dx11".to_string(),
            items: 400.0,
            compiled: 100.0,
            status: ShaderStatusCode::Ready,
            ..ShaderGameStatus::default()
        }
    }

    fn item(id: &str) -> ShaderQueueItem {
        ShaderQueueItem { game_id: id.to_string(), source: ShaderQueueSource::Manual, ..ShaderQueueItem::default() }
    }

    #[test]
    fn a_free_game_can_compile_and_counts_its_pipelines() {
        let words = game_words(&game(), None, None, None, &context());
        assert!(words.can_compile && words.queued.is_none() && !words.working && !words.muted);
        assert_eq!(words.percent, 25.0);
        assert!(words.tip.starts_with(&words.label), "{}", words.tip);
        let off = game_words(&ShaderGameStatus { enabled: false, ..game() }, None, None, None, &context());
        assert!(!off.can_compile && off.muted);
        assert_eq!(off.label, t("shaders.status.off"));
    }

    #[test]
    fn a_queued_game_says_its_place_among_the_waiting_ones() {
        let queue = ShaderQueueState {
            head: Some("zzz".to_string()),
            items: vec![ShaderQueueItem { running: true, ..item("zzz") }, item("hsr"), item("genshin")],
            ..ShaderQueueState::default()
        };
        assert_eq!(waiting_place(&queue, "genshin"), Some(2));
        assert_eq!(waiting_place(&queue, "zzz"), None);
        let entry = queue_entry(&queue, "genshin");
        let words = game_words(&game(), None, entry, waiting_place(&queue, "genshin"), &context());
        assert_eq!(words.queued, Some(2));
        assert_eq!(words.label, tv("shaders.row.inQueueAt", &[("position", Arg::Number(2.0))]));
        assert_eq!(words.dot, WARNING);
    }

    #[test]
    fn a_working_game_pulses_and_fills_its_meter_from_the_job() {
        let job = ShaderJob {
            game_id: "genshin".to_string(),
            phase: ShaderPhase::Compiling,
            done: 10.0,
            total: 40.0,
            ..ShaderJob::default()
        };
        let words = game_words(&game(), Some(&job), None, None, &context());
        assert!(words.working && words.pulsing);
        assert_eq!(words.percent, 25.0);
    }

    #[test]
    fn the_card_loses_its_brand_and_marks() {
        assert_eq!(short_gpu_name("NVIDIA GeForce RTX 4070"), "GeForce RTX 4070");
        assert_eq!(short_gpu_name("AMD Radeon RX 7800 XT"), "Radeon RX 7800 XT");
        assert_eq!(short_gpu_name("Intel(R) Arc(TM) A770 Graphics"), "Arc A770 Graphics");
        assert_eq!(short_gpu_name(""), "");
    }

    #[test]
    fn the_queue_row_says_what_runs_and_how_many_wait() {
        let idle = ShaderQueueState::default();
        assert_eq!(queue_line(&idle, None, None), (t("shaders.overview.idleTitle"), None));
        let paused = ShaderQueueState { paused: true, ..idle.clone() };
        assert_eq!(queue_line(&paused, None, None), (t("shaders.queue.paused"), None));
        let waiting = ShaderQueueState { items: vec![item("hsr")], ..idle.clone() };
        assert_eq!(queue_line(&waiting, None, None).0, tv("shaders.nav.waiting", &[("count", Arg::Number(1.0))]));
        let job = ShaderJob { game_id: "zzz".to_string(), phase: ShaderPhase::Compiling, ..ShaderJob::default() };
        let running = ShaderQueueState {
            head: Some("zzz".to_string()),
            items: vec![ShaderQueueItem { running: true, ..item("zzz") }, item("hsr"), item("nte")],
            ..idle
        };
        let (text, dot) = queue_line(&running, Some(&job), None);
        let stage = Arg::Text(t("shaders.queue.compiling"));
        assert_eq!(text, tv("shaders.nav.running", &[("stage", stage), ("n", Arg::Number(2.0))]));
        assert_eq!(dot, Some(false));
    }

    #[test]
    fn the_summary_counts_the_up_to_date_games_and_names_the_groups_that_have_any() {
        let counts = LibraryCounts { current: 4, pending: 4, attention: 2, off: 1 };
        assert_eq!(
            up_to_date(&counts, 11),
            tv("shaders.overview.ofTotal", &[("n", Arg::Text("4".into())), ("total", Arg::Text("11".into()))])
        );
        let (parts, label) = bucket_parts(&LibraryCounts { current: 2, pending: 0, attention: 1, off: 0 });
        assert_eq!(parts.len(), 4);
        assert_eq!(label, format!("2 {}, 1 {}", t("shaders.buckets.current"), t("shaders.buckets.attention")));
    }
}
