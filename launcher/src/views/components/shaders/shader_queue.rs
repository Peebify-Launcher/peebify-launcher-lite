// ------------ Shader Queue ------------
// The right pane while the compile queue is picked: what is compiling now with its stages and speed (or what to do
// while nothing is), any cache warning, and the games up next (drag their grip, or Alt+arrows, to reorder).

use std::time::Duration;

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Live, Phase, Role};
use peebify_ui::look::{Align, Clip, Content, Corners, Dim, Direction, Edges, Style};
use peebify_ui::scene::{NodeId, Property};
use peebify_ui::scroll;
use peebify_ui::{access, focus, Color, Rect};

use super::shader_actions as actions;
use super::shader_cards::{
    column, framed, game_arg, glyph, grown, icon_tile, line, micro, num, pane, para, prose, put, quiet_look, row, rule,
    ruled, shown, warning_line, words, CardLink, GameIcon, Go, OptionsGroup,
};
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps, Size, Variant};
use crate::views::components::ui::tooltip::{Hint, HintProps, IconButton, IconButtonProps, Placement, WRAPPED};
use crate::views::components::ui::{flow, lit, plain_text, plant_icon, plate, Icon};
use crate::views::lib::format::fmt_bytes;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{GRIP_VERTICAL, PLAY, PLUS, X, ZAP};
use crate::views::lib::ipc_shaders::{
    ShaderGameStatus, ShaderJob, ShaderJobKind, ShaderPhase, ShaderQueueItem, ShaderQueueState, ShaderWaitingFor,
};
use crate::views::lib::motion::{css_curve, EASE_OUT_SOFT};
use crate::views::lib::reorder::{aim, crossed, key_target, rest_offset, shift_for, step_of, Held, Phase as Lift};
use crate::views::lib::reorder::{Slot, LIFT_SCALE, SETTLE_MS, SHIFT_MS};
use crate::views::lib::shaders::{addable_games, fmt_secs, shader_game_name};
use crate::views::lib::shaders_cache::{can_raise_limit, queue_cache_warning, with_game_memory, QueueCacheWarning};
use crate::views::lib::shaders_queue::waits_to_start;
use crate::views::lib::shaders_queue::{queue_head, queue_waiting, reordered_ids, waiting_compile_count};
use crate::views::store::shader_store::master;
use crate::views::theme::{white, AMBER_200, AMBER_400, RADIUS_UI};
use now::RunningCard;

mod now;

const DRAG_RELEASE_MS: u64 = 300;
const STAGE_H: f32 = 8.0;

// Builds the game name argument for a game's translated text.
fn named(game_id: &str) -> [(&'static str, Arg); 1] {
    [game_arg(&shader_game_name(game_id))]
}

// Builds the count argument for translated text.
fn count(n: usize) -> [(&'static str, Arg); 1] {
    [("count", Arg::Number(n as f64))]
}

// ------------ Wording ------------
// Why an item waits (the tooltip on a waiting game), the time the waiting games take, the idle line, the cache
// warning's words, and the running compile's three stages.

// Gives the translation key for why a queued item waits.
pub fn wait_reason(waiting: ShaderWaitingFor) -> &'static str {
    match waiting {
        ShaderWaitingFor::Start => "shaders.status.pressStart",
        ShaderWaitingFor::Idle => "shaders.status.scheduledIdle",
        ShaderWaitingFor::Battery => "shaders.queue.waitBattery",
        ShaderWaitingFor::Paused => "shaders.queue.paused",
        ShaderWaitingFor::Game => "shaders.status.waitsForGame",
        ShaderWaitingFor::Disabled => "shaders.status.waitsDisabled",
        ShaderWaitingFor::Busy => "shaders.status.waitsBusy",
        ShaderWaitingFor::NoCard => "shaders.status.waitsNoCard",
        ShaderWaitingFor::Disk => "shaders.queue.pausedDisk",
        ShaderWaitingFor::Turn => "shaders.status.waitsTurn",
    }
}

// Gives a waiting game's tooltip: how many pipelines it has and why it waits.
pub fn wait_note(item: &ShaderQueueItem, game: Option<&ShaderGameStatus>) -> String {
    if item.kind == ShaderJobKind::Scan {
        return t(if item.then_compile { "shaders.queue.waitCheck" } else { "shaders.queue.waitScan" });
    }
    let pending = game.map_or(0.0, |game| game.pending);
    let work = (pending > 0.0)
        .then(|| tv("shaders.queue.pipelines", &[("count", Arg::Number(pending)), ("n", Arg::Text(num(pending)))]));
    let why = match item.waiting_for {
        Some(waiting) => Some(t(wait_reason(waiting))),
        None if work.is_none() => Some(t("shaders.queue.waitCheck")),
        None => None,
    };
    [work, why].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

// Gives an item's time estimate in seconds, from the queue or else the game, or zero.
fn estimate_of(item: &ShaderQueueItem, game: Option<&ShaderGameStatus>) -> f64 {
    item.estimate_secs.or_else(|| game.and_then(|game| game.estimate_secs)).unwrap_or(0.0)
}

// Gives how long the waiting games take together, or an empty string when unknown.
pub fn up_next_time(waiting: &[ShaderQueueItem], games: &[ShaderGameStatus]) -> String {
    let game = |id: &str| games.iter().find(|game| game.game_id == id);
    let secs: f64 = waiting.iter().map(|item| estimate_of(item, game(&item.game_id))).sum();
    if secs > 0.0 {
        tv("shaders.status.estimate", &[("time", Arg::Text(fmt_secs(secs)))])
    } else {
        String::new()
    }
}

// Gives the words of a cache warning with its sizes and games filled in.
pub fn warning_words(warning: &QueueCacheWarning) -> String {
    let size = |bytes: f64| Arg::Text(fmt_bytes(bytes));
    let games: Vec<String> =
        warning.games.iter().map(|g| format!("{} ({})", shader_game_name(&g.game_id), fmt_bytes(g.bytes))).collect();
    let vars = [
        ("size", size(warning.bytes)),
        ("limit", size(warning.limit.unwrap_or(0.0))),
        ("game", Arg::Text(warning.game_id.as_deref().map(shader_game_name).unwrap_or_default())),
        ("count", Arg::Number(warning.games.len() as f64)),
        ("games", Arg::Text(games.join(", "))),
        ("over", size(warning.over.unwrap_or(0.0))),
        ("free", size(warning.limit.unwrap_or(0.0))),
    ];
    tv(&format!("shaders.queue.warning.{}", warning.kind.as_str()), &vars)
}

// Gives the idle card's line: waiting to start, why the next game waits, games ready or all done.
pub fn idle_text(queue: &ShaderQueueState, next: Option<&ShaderQueueItem>, addable: usize) -> String {
    match next {
        Some(_) if waits_to_start(queue) => t("shaders.status.pressStart"),
        Some(next) => next.waiting_for.map(|waiting| t(wait_reason(waiting))).unwrap_or_default(),
        None if addable > 0 => tv("shaders.overview.idleReady", &count(addable)),
        None => t("shaders.overview.idleDone"),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stages {
    pub fills: [f64; 3],
    pub current: usize,
    pub labels: [String; 3],
}

// Gives the three stage fills, which stage is current and their labels for the running compile.
pub fn stages(item: &ShaderQueueItem, job: Option<&ShaderJob>, percent: f64) -> Stages {
    let first = if item.kind == ShaderJobKind::Scan { "shaders.queue.scanning" } else { "shaders.queue.checking" };
    let labels = [t(first), t("shaders.queue.compiling"), t("shaders.queue.saving")];
    let (fills, current) = match job.map(|job| job.phase) {
        Some(ShaderPhase::Compiling) => ([100.0, percent, 0.0], 1),
        Some(ShaderPhase::Finishing) => ([100.0, 100.0, 0.0], 1),
        Some(ShaderPhase::Handing) => ([100.0, 100.0, percent], 2),
        Some(ShaderPhase::Scanning) => ([percent, 0.0, 0.0], 0),
        _ => ([0.0, 0.0, 0.0], 0),
    };
    Stages { fills, current, labels }
}

// ------------ Idle ------------
// Nothing compiling: why (waiting to start, what the next game waits for, games ready, or all done), and the buttons
// that apply: Compile queue, Add all ready, Resume. Each is planted once and shown while it applies.

struct IdleCard {
    pane: NodeId,
    title: NodeId,
    text: NodeId,
    slots: [NodeId; 3],
    start: ActionButton,
    add: ActionButton,
    resume: ActionButton,
    shows: [bool; 3],
}

// Builds a small button with the given label, icon and variant.
fn sized(label: String, icon: Option<Icon>, variant: Variant) -> ButtonProps {
    ButtonProps { label, size: Size::Sm, icon, variant, ..ButtonProps::default() }
}

// Builds the accent Compile queue button with the waiting count.
fn start_props(n: usize) -> ButtonProps {
    sized(tv("shaders.library.compileQueue", &count(n)), glyph(ZAP, 14.0), Variant::Accent)
}

// Builds the Add all ready button with the ready count.
fn add_props(n: usize) -> ButtonProps {
    sized(tv("shaders.library.addReady", &count(n)), glyph(PLUS, 14.0), Variant::Neutral)
}

// Builds the Resume button.
fn resume_props() -> ButtonProps {
    sized(t("shaders.queue.resume"), glyph(PLAY, 14.0), Variant::Neutral)
}

impl IdleCard {
    // Plants the idle card with its tile, title, line and three hidden button slots.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<IdleCard> {
        let scene = cx.scene()?;
        let pane = pane(scene, parent, &t("shaders.overview.now"));
        let padding = framed(Edges::all(20.0));
        let style =
            Style { direction: Direction::Row, wrap: true, align: Align::Center, gap: (16.0, 16.0), padding, ..flow() };
        scene.set_style(pane, style);
        icon_tile(scene, pane, (44.0, 10.0, white(0.06)), Icon { shape: ZAP, size: 18.0, spin: false });
        let words_box = put(scene, pane, Content::Group, Style { grow: 1.0, basis: Dim::Px(280.0), ..column(2.0) });
        let title = put(scene, words_box, plain_text(), flow());
        let text = scene.add(words_box, plain_text());
        let buttons = Style { wrap: true, align: Align::Center, gap: (8.0, 8.0), ..flow() };
        let buttons = put(scene, pane, Content::Group, buttons);
        let slots = [(); 3].map(|()| put(scene, buttons, Content::Group, shown(flow(), false)));
        let start = ActionButton::plant(cx, slots[0], start_props(0));
        let add = ActionButton::plant(cx, slots[1], add_props(0));
        let resume = ActionButton::plant(cx, slots[2], resume_props());
        Some(IdleCard { pane, title, text, slots, start, add, resume, shows: [false; 3] })
    }

    // Updates the idle card's title and line and shows only the buttons that apply.
    fn update(&mut self, cx: &mut Cx, addable: usize, next: Option<&ShaderQueueItem>) {
        let queue = cx.stores.shaders.queue.clone();
        let starts = waits_to_start(&queue);
        self.shows = [starts, !starts && addable > 0 && next.is_none(), queue.paused];
        self.start.set(cx, start_props(waiting_compile_count(&queue)));
        self.add.set(cx, add_props(addable));
        self.resume.set(cx, resume_props());
        let title = t(if queue.paused { "shaders.queue.paused" } else { "shaders.overview.idleTitle" });
        let text = idle_text(&queue, next, addable);
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.title, Content::Text(words(&title, 15.0, 600, white(1.0))));
        scene.set_content(self.text, prose(&text, 12.5, white(0.7)));
        scene.set_style(self.text, shown(grown(), !text.is_empty()));
        for (slot, on) in self.slots.iter().zip(self.shows) {
            scene.set_style(*slot, shown(flow(), on));
        }
    }

    // Starts the queue, adds ready games or resumes when a shown button is pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let [start, add, resume] = self.shows;
        if start && self.start.event(cx, event).is_some() {
            actions::start_queue(cx);
        } else if add && self.add.event(cx, event).is_some() {
            actions::add_ready(cx);
        } else if resume && self.resume.event(cx, event).is_some() {
            actions::pause_queue(cx, false);
        } else {
            return false;
        }
        true
    }
}

enum Head {
    Running(RunningCard),
    Idle(IdleCard),
}

impl Head {
    // Gives the pane node of the running or idle card.
    fn pane(&self) -> NodeId {
        match self {
            Head::Running(head) => head.pane,
            Head::Idle(idle) => idle.pane,
        }
    }

    // Passes an event to the running or idle card.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match self {
            Head::Running(head) => head.event(cx, event),
            Head::Idle(idle) => idle.event(cx, event),
        }
    }
}

// ------------ Rows ------------
// A waiting game: the grip (a press there or anywhere on the row and a 4 px move picks it up; it takes the focus for
// Alt+arrows), its icon, its name (the tooltip says why it waits), its estimate and the quiet X that removes it.

struct WaitingRow {
    id: String,
    node: NodeId,
    grip: Hint,
    icon: GameIcon,
    name_hint: Hint,
    name: NodeId,
    estimate: NodeId,
    remove: IconButton,
    laid: Option<Rect>,
    drawn: Option<(String, String, bool, bool)>,
}

// Gives the input that lets a row be grabbed and dragged.
fn grab() -> Input {
    Input { hit: Hit::Box, cursor: Cursor::Grab, drag: true, ..Input::default() }
}

// Builds the quiet X that takes a waiting game off the queue.
fn remove_props(game_id: &str) -> IconButtonProps {
    IconButtonProps {
        label: tv("shaders.queue.removeFor", &named(game_id)),
        tip: Some(t("shaders.queue.remove")),
        placement: Placement::Left,
        icon: glyph(X, 14.0),
        look: quiet_look(),
        ..IconButtonProps::default()
    }
}

// Gives a waiting row's style, with room for its top hairline unless it is first.
fn row_style(first: bool) -> Style {
    let padding = ruled(Edges { top: 10.0, right: 12.0, bottom: 10.0, left: 8.0 }, !first, false);
    Style { padding, ..row(12.0) }
}

impl WaitingRow {
    // Plants a waiting row with its grip, icon, name, estimate and remove button.
    fn plant(cx: &mut Cx, parent: NodeId, id: &str) -> Option<WaitingRow> {
        let scene = cx.scene()?;
        let node = put(scene, parent, Content::Box(rule(false, false, white(0.0))), row_style(true));
        scene.set_input(node, grab());
        scene.watch_size(node, true);
        let grip_tip = HintProps { tip: Some(t("shaders.queue.drag")), placement: Placement::Right, wrap: None };
        let grip = Hint::plant(cx, node, grip_tip);
        let scene = cx.scene()?;
        let side = (Dim::Px(28.0), Dim::Px(28.0));
        let grip_style = Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() };
        scene.set_style(grip.node, grip_style);
        scene.set_input(grip.node, Input { focus: Focus::Stop, ..grab() });
        plant_icon(scene, grip.node, Icon { shape: GRIP_VERTICAL, size: 14.0, spin: false }, white(0.45));
        let icon = GameIcon::plant(cx, node, id, 32.0, false);
        let name_hint = Hint::plant(cx, node, HintProps { wrap: Some(WRAPPED), ..HintProps::default() });
        let scene = cx.scene()?;
        scene.set_input(name_hint.node, grab());
        scene.set_style(name_hint.node, Style { grow: 1.0, ..grown() });
        let name = put(scene, name_hint.node, plain_text(), Style { grow: 1.0, ..grown() });
        let estimate = put(scene, node, plain_text(), Style { shrink: 0.0, ..flow() });
        let remove = IconButton::plant(cx, node, remove_props(id));
        let id = id.to_string();
        Some(WaitingRow { id, node, grip, icon, name_hint, name, estimate, remove, laid: None, drawn: None })
    }

    // Redraws a waiting row's words, hairline and lit look only when something changed.
    fn update(
        &mut self,
        cx: &mut Cx,
        item: &ShaderQueueItem,
        game: Option<&ShaderGameStatus>,
        first: bool,
        lit_on: bool,
    ) {
        let estimate = fmt_secs(estimate_of(item, game));
        self.icon.set(cx, &item.game_id, false);
        self.remove.set(cx, remove_props(&item.game_id));
        self.name_hint
            .set(cx, HintProps { tip: Some(wait_note(item, game)), wrap: Some(WRAPPED), ..HintProps::default() });
        let name = shader_game_name(&item.game_id);
        let drawn = (name.clone(), estimate, first, lit_on);
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let base = if lit_on { 0.08 } else { 0.0 };
        let rest = rule(!first, false, white(base));
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, rule(!first, false, white(base + 0.035 * (1.0 - base))), None));
        scene.set_style(self.node, row_style(first));
        scene.set_content(self.name, line(&name, 13.5, 600, white(1.0)));
        let shown_estimate = if drawn.1.is_empty() { "–" } else { drawn.1.as_str() };
        scene.set_content(self.estimate, micro(shown_estimate, white(0.55)));
        scene.set_access(self.node, Access::new(Role::ListItem, &name));
        scene.set_access(self.grip.node, Access::new(Role::Button, &tv("shaders.queue.dragFor", &[game_arg(&name)])));
        self.drawn = Some(drawn);
    }

    // Tells whether a node is the row, its grip or its name.
    fn owns(&self, node: NodeId) -> bool {
        node == self.node || node == self.grip.node || node == self.name_hint.node
    }

    // Tells whether a focused node belongs to the row, its remove button included.
    fn holds_focus(&self, node: NodeId) -> bool {
        self.owns(node) || node == self.remove.node
    }
}

// ------------ Up Next ------------
// The heading with the time the waiting games take and Clear queue, over one group box of rows.

struct UpNext {
    wrap: NodeId,
    time: NodeId,
    clear: (Hint, CardLink),
    list: NodeId,
    rows: Vec<WaitingRow>,
}

impl UpNext {
    // Plants Up next with its heading, total time, Clear queue link and the list box.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<UpNext> {
        let scene = cx.scene()?;
        let wrap = put(scene, parent, Content::Group, column(10.0));
        let head_style = Style { align: Align::Center, justify: Align::Between, gap: (12.0, 0.0), ..flow() };
        let head = put(scene, wrap, Content::Group, head_style);
        let left = put(scene, head, Content::Group, Style { align: Align::Baseline, gap: (10.0, 0.0), ..grown() });
        let mut title = words(&t("shaders.overview.upNext"), 12.0, 600, white(0.55));
        (title.upper, title.tracking_em) = (true, 0.06);
        let title_node = put(scene, left, Content::Text(title), flow());
        scene.set_access(title_node, Access::new(Role::Heading(3), &t("shaders.overview.upNext")));
        let time = put(scene, left, plain_text(), grown());
        let tip = HintProps { tip: Some(t("shaders.queue.clearTip")), placement: Placement::Left, wrap: None };
        let mut hint = Hint::plant(cx, head, tip);
        let link = CardLink::plant(cx, hint.node, &t("shaders.queue.clear"));
        hint.focus_with(link.node);
        let scene = cx.scene()?;
        let list = pane(scene, wrap, &t("shaders.overview.upNext"));
        scene.set_clip(list, Clip::Rounded(Corners::all(RADIUS_UI)));
        scene.set_access(list, Access::new(Role::List, &t("shaders.overview.upNext")));
        Some(UpNext { wrap, time, clear: (hint, link), list, rows: Vec::new() })
    }

    // Keeps rows of games still waiting, plants new ones and puts them in the queue's order.
    fn place_rows(&mut self, cx: &mut Cx, waiting: &[ShaderQueueItem]) {
        let mut kept: Vec<WaitingRow> = Vec::new();
        for row in self.rows.drain(..) {
            if waiting.iter().any(|item| item.game_id == row.id) {
                kept.push(row);
            } else if let Some(scene) = cx.scene() {
                scene.remove(row.node);
            }
        }
        for item in waiting {
            match kept.iter().position(|row| row.id == item.game_id) {
                Some(at) => self.rows.push(kept.remove(at)),
                None => self.rows.extend(WaitingRow::plant(cx, self.list, &item.game_id)),
            }
        }
        if let Some(scene) = cx.scene() {
            for (index, row) in self.rows.iter().enumerate() {
                scene.reorder(row.node, index);
            }
        }
    }
}

// ------------ Dragging ------------
// A press that moves 4 px picks a row up, the others step aside, and the drop asks for the new order.
// While a row is held the list shown is the one the drag began with, kept 300 ms after a drop that moved nothing.

struct Drag {
    id: String,
    start: f32,
    list_at: f32,
    moved: bool,
    slots: Vec<Slot>,
    held: Option<Held>,
    settle: Option<u32>,
}

#[derive(Default)]
struct Picking {
    held: Option<Vec<ShaderQueueItem>>,
    drag: Option<Drag>,
    release: Option<u32>,
}

// ------------ The Pane ------------
// The card for now, the cache warning (planted once and shown while there is one) and Up next while games wait.

struct Warning {
    node: NodeId,
    text: NodeId,
    link: CardLink,
}

pub struct QueuePane {
    pub node: NodeId,
    head_wrap: NodeId,
    head: Option<Head>,
    warning: Option<Warning>,
    next: Option<UpNext>,
    picking: Picking,
}

// Gives the cache warning banner's style, left out of layout when there is no warning.
fn warning_style(on: bool) -> Style {
    let padding = framed(Edges { top: 11.0, right: 14.0, bottom: 11.0, left: 14.0 });
    shown(Style { align: Align::Start, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() }, on)
}

impl QueuePane {
    // Plants the queue pane with its head slot and hidden cache warning banner.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> QueuePane {
        let (node, head_wrap, banner) = match cx.scene() {
            Some(scene) => {
                let node = put(scene, parent, Content::Group, column(20.0));
                let head_wrap = put(scene, node, Content::Group, column(0.0));
                let rim = Some((Color { a: 0.22, ..AMBER_400 }, false));
                let look = plate(Color { a: 0.06, ..AMBER_400 }, rim, RADIUS_UI);
                let banner = put(scene, node, Content::Box(look), warning_style(false));
                let (_, text) = warning_line(scene, banner, 15.0, AMBER_200);
                (node, head_wrap, Some((banner, text)))
            }
            None => (parent, parent, None),
        };
        let warning = banner.map(|(node, text)| Warning { node, text, link: CardLink::plant(cx, node, "") });
        let mut pane = QueuePane { node, head_wrap, head: None, warning, next: None, picking: Picking::default() };
        pane.update(cx);
        pane
    }

    // Gives the waiting list to show, the one a drag began with while a row is held.
    fn waiting(&self, queue: &ShaderQueueState) -> Vec<ShaderQueueItem> {
        self.picking.held.clone().unwrap_or_else(|| queue_waiting(queue).into_iter().cloned().collect())
    }

    // Redraws the head card, the cache warning and Up next from the stores.
    pub fn update(&mut self, cx: &mut Cx) {
        let Some(overview) = cx.stores.shaders.overview.clone() else {
            return;
        };
        let queue = cx.stores.shaders.queue.clone();
        let on = master(&cx.stores.settings.values);
        let game = |id: &str| overview.games.iter().find(|game| game.game_id == id);
        let waiting = self.waiting(&queue);
        let ready = addable_games(&overview.games, &queue, on);
        let head = queue_head(&queue).cloned();
        self.place_head(cx, head.as_ref());
        match (self.head.as_mut(), head.as_ref()) {
            (Some(Head::Running(card)), Some(item)) => card.update(cx, item, game(&item.game_id), queue.paused),
            (Some(Head::Idle(card)), _) => card.update(cx, ready.len(), waiting.first()),
            _ => {}
        }
        let vendor = overview.gpu.as_ref().map(|gpu| gpu.vendor);
        let found = queue_cache_warning(&queue, &overview.cache);
        let warning = with_game_memory(found, &queue, vendor, overview.memory.ram_gb);
        self.warn(cx, warning, can_raise_limit(&overview.cache));
        match (!waiting.is_empty(), self.next.is_some()) {
            (true, false) => self.next = UpNext::plant(cx, self.node),
            (false, true) => {
                if let (Some(next), Some(scene)) = (self.next.take(), cx.scene()) {
                    scene.remove(next.wrap);
                }
            }
            _ => {}
        }
        let dragging = self.picking.drag.as_ref().filter(|drag| drag.moved).map(|drag| drag.id.clone());
        let Some(next) = self.next.as_mut() else {
            return;
        };
        next.place_rows(cx, &waiting);
        for (index, (row, item)) in next.rows.iter_mut().zip(&waiting).enumerate() {
            let lit_on = dragging.as_deref() == Some(item.game_id.as_str());
            row.update(cx, item, game(&item.game_id), index == 0, lit_on);
        }
        next.clear.1.set(cx, &t("shaders.queue.clear"));
        let time = up_next_time(&waiting, &overview.games);
        if let Some(scene) = cx.scene() {
            scene.set_content(next.time, micro(&time, white(0.55)));
        }
    }

    // Swaps between the running and idle cards when whether something runs changes.
    fn place_head(&mut self, cx: &mut Cx, head: Option<&ShaderQueueItem>) {
        let fits =
            matches!((self.head.as_ref(), head), (Some(Head::Running(_)), Some(_)) | (Some(Head::Idle(_)), None));
        if fits {
            return;
        }
        if let (Some(gone), Some(scene)) = (self.head.take(), cx.scene()) {
            scene.remove(gone.pane());
        }
        let wrap = self.head_wrap;
        self.head = match head {
            Some(item) => RunningCard::plant(cx, wrap, &item.game_id).map(Head::Running),
            None => IdleCard::plant(cx, wrap).map(Head::Idle),
        };
    }

    // Shows or hides the cache warning and its Raise limit link.
    fn warn(&mut self, cx: &mut Cx, warning: Option<QueueCacheWarning>, raise: bool) {
        let Some(banner) = self.warning.as_mut() else {
            return;
        };
        banner.link.set(cx, &t("shaders.queue.raiseLimit"));
        if let Some(scene) = cx.scene() {
            scene.set_style(banner.node, warning_style(warning.is_some()));
            let link = Style { align_self: Some(Align::Start), shrink: 0.0, ..flow() };
            scene.set_style(banner.link.node, shown(link, raise));
            let words_of = warning.as_ref().map(warning_words).unwrap_or_default();
            scene.set_content(banner.text, para(&words_of, 12.5, AMBER_200));
        }
    }

    // Handles drag timers, the head card, the warning link and Up next, giving where to go.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Go> {
        if let Event::Timer(id) = event {
            if self.picking.drag.as_ref().is_some_and(|drag| drag.settle == Some(*id)) {
                self.land(cx);
                return None;
            }
            if self.picking.release == Some(*id) {
                self.release(cx);
                return None;
            }
        }
        if self.head.as_mut().is_some_and(|head| head.event(cx, event)) {
            return None;
        }
        if let Some(banner) = self.warning.as_mut() {
            if banner.link.event(cx, event).is_some() {
                return Some(Go::to(OptionsGroup::Cache));
            }
        }
        self.next_event(cx, event);
        None
    }

    // Handles Up next's clear, remove, keyboard reorder and drag events.
    fn next_event(&mut self, cx: &mut Cx, event: &Event) {
        let queue = cx.stores.shaders.queue.clone();
        let waiting = self.waiting(&queue);
        let ids: Vec<String> = waiting.iter().map(|item| item.game_id.clone()).collect();
        let Some(next) = self.next.as_mut() else {
            return;
        };
        next.clear.0.event(cx, event);
        if next.clear.1.event(cx, event).is_some() {
            return actions::clear_queue(cx);
        }
        let mut removed = None;
        for row in next.rows.iter_mut() {
            row.grip.event(cx, event);
            row.name_hint.event(cx, event);
            row.icon.event(cx, event);
            if row.remove.event(cx, event).is_some() {
                removed = Some(row.id.clone());
            }
            if let Event::Sized { node, rect } = event {
                if *node == row.node {
                    row.laid = Some(*rect);
                }
            }
        }
        if let Some(id) = removed {
            return actions::remove_from_queue(cx, &id);
        }
        match event {
            Event::Key(key) if self.picking.drag.is_none() => {
                let Some(at) = self.focused_row(cx) else {
                    return;
                };
                let Some(to) = key_target(key, at, ids.len()) else {
                    return;
                };
                actions::order_queue(cx, reordered_ids(&ids, &ids[at], to as isize));
                let vars = [
                    game_arg(&shader_game_name(&ids[at])),
                    ("position", Arg::Number((to + 1) as f64)),
                    ("total", Arg::Number(ids.len() as f64)),
                ];
                access::announce(cx.ui, cx.window, &tv("shaders.queue.moved", &vars), Live::Polite);
            }
            Event::Drag { node, phase, y, .. } => {
                if let Some(at) = next.rows.iter().position(|row| row.owns(*node)) {
                    self.dragged(cx, at, *phase, *y, &waiting);
                }
            }
            _ => {}
        }
    }

    // Gives the index of the waiting row that holds the focus, or nothing.
    fn focused_row(&mut self, cx: &mut Cx) -> Option<usize> {
        let focused = cx.scene().and_then(|scene| focus::focused(scene))?;
        self.next.as_ref()?.rows.iter().position(|row| row.holds_focus(focused))
    }

    // Gives the list's top on screen, or zero when it is not laid out.
    fn list_top(&self, cx: &mut Cx) -> f32 {
        let list = self.next.as_ref().map(|next| next.list);
        list.and_then(|list| cx.scene().and_then(|scene| scene.bounds(list))).map_or(0.0, |rect| rect.y)
    }

    // Starts, moves or drops a drag on the given row, needing at least two waiting games to start.
    fn dragged(&mut self, cx: &mut Cx, at: usize, phase: Phase, y: f32, waiting: &[ShaderQueueItem]) {
        let Some(id) = self.next.as_ref().and_then(|next| next.rows.get(at)).map(|row| row.id.clone()) else {
            return;
        };
        match phase {
            Phase::Start if waiting.len() >= 2 => {
                if self.picking.drag.as_ref().is_some_and(|drag| drag.settle.is_some()) {
                    self.land(cx);
                }
                let list_at = self.list_top(cx);
                self.picking.drag =
                    Some(Drag { id, start: y, list_at, moved: false, slots: Vec::new(), held: None, settle: None });
            }
            Phase::Start => {}
            Phase::Move => self.pulled(cx, y, waiting),
            Phase::End | Phase::Cancel => self.dropped(cx),
        }
    }

    // Picks the row up once it moves 4 px, then moves it with the pointer and steps the others aside.
    fn pulled(&mut self, cx: &mut Cx, y: f32, waiting: &[ShaderQueueItem]) {
        let (Some(next), Some(drag)) =
            (self.next.as_ref(), self.picking.drag.as_mut().filter(|drag| drag.settle.is_none()))
        else {
            return;
        };
        if !drag.moved {
            if !crossed(drag.start, y) {
                return;
            }
            let slot = |row: &WaitingRow| row.laid.map(|laid| Slot { top: laid.y, bottom: laid.y + laid.h });
            let slots: Option<Vec<Slot>> = next.rows.iter().map(slot).collect();
            let Some(slots) = slots.filter(|slots| slots.len() >= 2) else {
                self.picking.drag = None;
                return;
            };
            (drag.slots, drag.moved) = (slots, true);
            self.picking.held = Some(waiting.to_vec());
        }
        let mut list_now = drag.list_at;
        if let Some(scene) = cx.scene() {
            if let Some(scroller) = scroll::nearest(scene, next.list) {
                scroll::edge_scroll(scene, scroller, y);
            }
            list_now = scene.bounds(next.list).map_or(list_now, |rect| rect.y);
        }
        let scrolled = drag.list_at - list_now;
        let Some(from) = next.rows.iter().position(|row| row.id == drag.id) else {
            return;
        };
        let step = step_of(&drag.slots, from);
        let Some((offset, to)) = aim(&drag.slots, from, step, y - drag.start + scrolled) else {
            return;
        };
        let held = Held { from, to, offset, step, phase: Lift::Drag };
        drag.held = Some(held);
        let shift = css_curve(EASE_OUT_SOFT, SHIFT_MS);
        let nodes: Vec<NodeId> = next.rows.iter().map(|row| row.node).collect();
        if let Some(scene) = cx.scene() {
            for (index, node) in nodes.into_iter().enumerate() {
                if index == from {
                    scene.set(node, Property::OffsetY, offset);
                    scene.set(node, Property::Scale, LIFT_SCALE);
                } else {
                    scene.animate(node, &[(Property::OffsetY, shift_for(&held, index))], shift);
                }
            }
        }
        self.update(cx);
    }

    // Settles a moved row into its new place, or ends a drag that never moved.
    fn dropped(&mut self, cx: &mut Cx) {
        let Some(drag) = self.picking.drag.as_mut() else {
            return;
        };
        let Some(held) = drag.held.filter(|_| drag.moved) else {
            self.picking.drag = None;
            return;
        };
        if peebify_ui::motion::reduced() {
            return self.land(cx);
        }
        let rest = rest_offset(&drag.slots, held.from, held.to);
        drag.held = Some(Held { offset: rest, phase: Lift::Settle, ..held });
        let node = self.next.as_ref().and_then(|next| next.rows.get(held.from)).map(|row| row.node);
        if let (Some(node), Some(scene)) = (node, cx.scene()) {
            let settle = css_curve(EASE_OUT_SOFT, SETTLE_MS);
            scene.animate(node, &[(Property::OffsetY, rest), (Property::Scale, 1.0)], settle);
        }
        let timer = cx.timer(Duration::from_millis(u64::from(SETTLE_MS)));
        if let Some(drag) = self.picking.drag.as_mut() {
            drag.settle = Some(timer);
        }
    }

    // Puts every row back in place and sends the new order, or keeps the old list a moment longer.
    fn land(&mut self, cx: &mut Cx) {
        let Some(drag) = self.picking.drag.take() else {
            return;
        };
        let list = self.picking.held.take().unwrap_or_default();
        let nodes: Vec<NodeId> = self.next.iter().flat_map(|next| next.rows.iter().map(|row| row.node)).collect();
        if let Some(scene) = cx.scene() {
            for node in nodes {
                scene.set(node, Property::OffsetY, 0.0);
                scene.set(node, Property::Scale, 1.0);
            }
        }
        match drag.held.filter(|held| held.to != held.from) {
            Some(held) => {
                let ids: Vec<String> = list.into_iter().map(|item| item.game_id).collect();
                actions::order_queue(cx, reordered_ids(&ids, &drag.id, held.to as isize));
            }
            None if !list.is_empty() => {
                self.picking.held = Some(list);
                self.picking.release = Some(cx.timer(Duration::from_millis(DRAG_RELEASE_MS)));
            }
            None => {}
        }
        self.update(cx);
    }

    // Stops showing the held list once the drag is over and redraws.
    fn release(&mut self, cx: &mut Cx) {
        self.picking.release = None;
        if self.picking.drag.as_ref().is_some_and(|drag| drag.moved) {
            return;
        }
        self.picking.held = None;
        self.update(cx);
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

#[cfg(test)]
mod tests;
