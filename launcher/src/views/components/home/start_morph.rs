// ------------ Start Morph ------------
// The Start slot's job card: a download, update, repair, clean-up, move or removal, or the shaders compiling before a
// launch. It grows out of the Start button's shape when a job starts and pours back into it when the job ends.

use std::time::{Duration, Instant};

use peebify_ui::event::{Event, Hit, Input, States};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{ImageLook, Source};
use peebify_ui::look::{Align, BoxLook, Clip, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Style};
use peebify_ui::motion::{self, Timed};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::{Driven, Motion};
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::window;
use peebify_ui::{Color, Rect};

use super::home::panel_glass;
use super::job_progress::{staged_progress, BadgeProps, KindBadge, StageBars, StageProps};
use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{IconButton, IconButtonProps, IconLook};
use crate::views::components::ui::{flow, label, plain_text, plate, Icon, Ink};
use crate::views::data::games::{game, game_meta, GameId};
use crate::views::lib::custom_media::{icon_fallback, icon_src_for};
use crate::views::lib::download::{
    can_cancel_job, can_pause_job, current_job, is_job_downloading, is_patching, overall_percent, phase_label,
    request_cancel_job, start_now_pauses, with_kind,
};
use crate::views::lib::format::{fmt_bytes, fmt_eta, fmt_speed};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{CHEVRONS_UP, PAUSE, PLAY, X};
use crate::views::lib::ipc_games::{pause_job, prioritize_download, resume_job, QueueJob};
use crate::views::lib::ipc_shaders::ShaderJob;
use crate::views::lib::motion::{EASE_OUT, HOVER_MS, SPRING_FLOW, SPRING_POUR};
use crate::views::theme::{self, white, JOB_CARD, JOB_ICON, LEADING_TIGHT, RADIUS_TILE, TEXT};
use shader_card::ShaderCard;

mod shader_card;

pub const BUTTON_W: f32 = 200.0;
pub const BUTTON_H: f32 = 46.0;
pub const CARD_W: f32 = 414.0;
const DEFAULT_CARD_H: f32 = 111.0;
const SLACK: f32 = 48.0;
const CLIP_RADIUS: f32 = 12.0;
const CARD_RADIUS: f32 = 11.0;
const ICON: f32 = 40.0;
const FADE_IN: Timed = Timed { curve: EASE_OUT, ms: 180 };
const FADE_OUT: Timed = Timed { curve: EASE_OUT, ms: 200 };
const FADE_OUT_DELAY: Duration = Duration::from_millis(300);
const LINE: LineHeight = LineHeight::Times(1.3);

// ------------ The Morph ------------
// One value drives the slot, the grow from 0 for the Start button to 1 for the card, so the News panel rides its top.
// The clip's slack opens only over the last fifth so the shadow is not cut, and is dropped once the card lands.

// Returns how far the clip reaches past the card, opening only over the last fifth of the grow.
pub fn slack(grow: f32) -> f32 {
    ((grow - 0.8) * 5.0).clamp(0.0, 1.0) * SLACK
}

// Returns the slot's height at a grow, from the button's height up to the card's visible part.
pub fn slot_height(card_h: f32, grow: f32) -> f32 {
    card_h - ((1.0 - grow) * (card_h - BUTTON_H) - slack(grow)).max(0.0)
}

// Returns the card's clip rectangle at a grow, from the button's shape at the bottom left to the card.
pub fn card_clip(width: f32, height: f32, grow: f32) -> Rect {
    let give = slack(grow);
    let top = (1.0 - grow) * (height - BUTTON_H) - give;
    let right = (1.0 - grow) * (width - BUTTON_W) - give;
    Rect { x: -give, y: top, w: width - right + give, h: height + give - top }
}

// Returns the card's rounded clip for a grow.
fn morphed(width: f32, height: f32, grow: f32) -> Clip {
    let rect = card_clip(width, height, grow);
    Clip::Morph { from: (rect, CLIP_RADIUS), to: (rect, CLIP_RADIUS) }
}

// Returns the slot's style at the card's width and the given height.
pub fn slot_style(height: f32) -> Style {
    Style { size: (Dim::Px(CARD_W), Dim::Px(height)), shrink: 0.0, ..flow() }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Wanted {
    Job(QueueJob),
    Shader(ShaderJob),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Job,
    Shader,
}

impl Wanted {
    // Tells whether the wanted card is a job card or a shader card.
    fn key(&self) -> Key {
        match self {
            Wanted::Job(_) => Key::Job,
            Wanted::Shader(_) => Key::Shader,
        }
    }
}

enum Body {
    Job(JobCard),
    Shader(ShaderCard),
}

struct Card {
    node: NodeId,
    key: Key,
    body: Body,
    height: Option<f32>,
    leaving: Option<u32>,
}

pub struct StartMorph {
    slot: NodeId,
    grow: Driven,
    target: f32,
    card_h: f32,
    landed: bool,
    moving: bool,
    cards: Vec<Card>,
    follower: Option<NodeId>,
}

impl StartMorph {
    // Builds the morph already grown when a card is wanted, without animating.
    pub fn plant(cx: &mut Cx, slot: NodeId, wanted: Option<Wanted>, game: GameId) -> StartMorph {
        let target = if wanted.is_some() { 1.0 } else { 0.0 };
        let mut morph = StartMorph {
            slot,
            grow: Driven::new(target),
            target,
            card_h: DEFAULT_CARD_H,
            landed: wanted.is_some(),
            moving: false,
            cards: Vec::new(),
            follower: None,
        };
        if let Some(wanted) = wanted {
            morph.enter(cx, &wanted, game, false);
        }
        morph.apply(cx, cx.now);
        morph
    }

    // Swaps or refreshes the card and springs the slot towards the button or the card.
    pub fn set(&mut self, cx: &mut Cx, wanted: Option<Wanted>, game: GameId) {
        let current = self.cards.iter().position(|card| card.leaving.is_none());
        let key = wanted.as_ref().map(Wanted::key);
        if key != current.map(|at| self.cards[at].key) {
            if let Some(at) = current {
                self.leave(cx, at);
            }
            if let Some(wanted) = &wanted {
                self.enter(cx, wanted, game, true);
            }
        } else if let (Some(at), Some(wanted)) = (current, &wanted) {
            match (&mut self.cards[at].body, wanted) {
                (Body::Job(card), Wanted::Job(job)) => card.set(cx, job, game),
                (Body::Shader(card), Wanted::Shader(job)) => card.set(cx, job, game),
                _ => {}
            }
        }
        let target = if wanted.is_some() { 1.0 } else { 0.0 };
        if target != self.target {
            self.target = target;
            self.landed = false;
            let spring = if wanted.is_some() { SPRING_FLOW } else { SPRING_POUR };
            self.grow.go(target, Motion::Spring(spring), cx.now);
            self.run(cx, true);
        }
        let now = cx.now;
        if self.moving && self.grow.settled(now) {
            self.settle(cx);
        }
        self.apply(cx, now);
    }

    // Sets the node that moves with the card's top edge, such as the News panel.
    pub fn follow(&mut self, cx: &mut Cx, node: NodeId) {
        self.follower = Some(node);
        let now = cx.now;
        self.apply(cx, now);
    }

    // Steps the grow each frame, tracks card heights, drops faded cards and passes events to the card.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut took = false;
        match event {
            Event::Frame(now) if self.moving => {
                if self.grow.settled(*now) {
                    self.settle(cx);
                }
                self.apply(cx, *now);
                took = true;
            }
            Event::Sized { node, rect } => {
                if let Some(card) = self.cards.iter_mut().find(|card| card.node == *node) {
                    card.height = Some(rect.h);
                    if card.leaving.is_none() {
                        self.card_h = rect.h;
                    }
                    let now = cx.now;
                    self.apply(cx, now);
                    return true;
                }
            }
            Event::Timer(id) => {
                if let Some(at) = self.cards.iter().position(|card| card.leaving == Some(*id)) {
                    let card = self.cards.remove(at);
                    drop_card(cx, card);
                    return true;
                }
            }
            _ => {}
        }
        for card in self.cards.iter_mut().filter(|card| card.leaving.is_none()) {
            took |= match &mut card.body {
                Body::Job(body) => body.event(cx, event),
                Body::Shader(body) => body.event(cx, event),
            };
        }
        took
    }

    // Stops the frames and removes every card.
    pub fn remove(mut self, cx: &mut Cx) {
        self.run(cx, false);
        for card in std::mem::take(&mut self.cards) {
            drop_card(cx, card);
        }
    }

    // Builds a new card in the slot's glass, fading it in when animated.
    fn enter(&mut self, cx: &mut Cx, wanted: &Wanted, game: GameId, animated: bool) {
        let look = Content::Glass(card_glass());
        let Some(scene) = cx.scene() else {
            return;
        };
        let node = scene.add(self.slot, look);
        let inset = Edges { top: Dim::Auto, right: Dim::Auto, bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
        let padding = Edges { top: 15.0, right: 16.0, bottom: 15.0, left: 16.0 };
        let style = Style {
            position: Position::Absolute,
            inset,
            size: (Dim::Px(CARD_W), Dim::Auto),
            direction: Direction::Column,
            padding,
            ..Style::default()
        };
        scene.set_style(node, style);
        scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
        scene.watch_size(node, true);
        if animated {
            scene.set(node, Property::Opacity, 0.0);
            scene.animate(node, &[(Property::Opacity, 1.0)], fade(FADE_IN));
        }
        let body = match wanted {
            Wanted::Job(job) => Body::Job(JobCard::plant(cx, node, job, game)),
            Wanted::Shader(job) => Body::Shader(ShaderCard::plant(cx, node, job, game)),
        };
        self.cards.push(Card { node, key: wanted.key(), body, height: None, leaving: None });
    }

    // Fades a card out after a short delay and takes it away later, at once with reduced motion.
    fn leave(&mut self, cx: &mut Cx, at: usize) {
        if motion::reduced() {
            let card = self.cards.remove(at);
            drop_card(cx, card);
            return;
        }
        let node = self.cards[at].node;
        if let Some(scene) = cx.scene() {
            scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
            scene.animate_after(node, &[(Property::Opacity, 0.0)], FADE_OUT, FADE_OUT_DELAY);
        }
        let gone = FADE_OUT_DELAY + Duration::from_millis(u64::from(FADE_OUT.ms));
        self.cards[at].leaving = Some(cx.timer(gone));
    }

    // Ends the motion and notes whether the card has landed.
    fn settle(&mut self, cx: &mut Cx) {
        self.landed = self.target >= 1.0;
        self.run(cx, false);
    }

    // Turns the frame pacer on or off for the fold, only when that changes.
    fn run(&mut self, cx: &mut Cx, on: bool) {
        if self.moving != on {
            self.moving = on;
            cx.frames(on);
        }
    }

    // Lays out the slot at the current grow in whole pixels, offsets the follower and clips the cards.
    fn apply(&self, cx: &mut Cx, now: Instant) {
        let grow = self.grow.at(now);
        let (card_h, landed) = (self.card_h, self.landed);
        let scale = window::scale(cx.ui, cx.window).max(1.0);
        let Some(scene) = cx.scene() else {
            return;
        };
        let height = slot_height(card_h, grow);
        let laid = if self.moving { (height * scale).ceil() / scale } else { height };
        scene.set_style(self.slot, slot_style(laid));
        if let Some(follower) = self.follower {
            scene.set(follower, Property::OffsetY, laid - height);
        }
        for card in &self.cards {
            let clipped = card.leaving.is_some() || !landed;
            let clip = if clipped { morphed(CARD_W, card.height.unwrap_or(card_h), grow) } else { Clip::None };
            scene.set_clip(card.node, clip);
        }
    }
}

// Returns a timed fade, or an instant change with reduced motion.
fn fade(timed: Timed) -> Motion {
    if motion::reduced() {
        Motion::Instant
    } else {
        Motion::Timed(timed)
    }
}

// Returns the card's glass with its corners and shadows.
fn card_glass() -> GlassLook {
    panel_glass(Corners::all(CARD_RADIUS), JOB_CARD.to_vec())
}

// Removes a card's body and its glass.
fn drop_card(cx: &mut Cx, card: Card) {
    match card.body {
        Body::Job(body) => body.remove(cx),
        Body::Shader(body) => body.remove(cx),
    }
    if let Some(scene) = cx.scene() {
        scene.remove(card.node);
    }
}

// ------------ Card Parts ------------
// The game's icon with its ring (the stock one when a custom one fails to load), the name over its line, and the
// texts each card dresses.

struct GameIcon {
    node: NodeId,
    image: NodeId,
    pictured: Option<Source>,
    failed: Option<Source>,
}

// Returns the game icon's image, or a dim tile when there is none.
fn icon_content(source: Option<Source>) -> Content {
    match source {
        Some(source) => Content::Image(ImageLook { radius: Corners::all(10.0), ..ImageLook::of(source) }),
        None => Content::Box(plate(white(0.06), None, 10.0)),
    }
}

// Returns a style that fills its parent from edge to edge.
fn filled() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

impl GameIcon {
    // Builds the game icon with its shadow, ring and image.
    fn plant(scene: &mut Scene, parent: NodeId, source: Option<Source>) -> GameIcon {
        let deep = BoxLook { fill: Fill::None, radius: Corners::all(10.0), shadows: vec![JOB_ICON[1]], border: None };
        let ring = BoxLook { shadows: vec![JOB_ICON[0]], ..deep.clone() };
        let node = scene.add(parent, Content::Box(deep));
        scene.set_style(node, Style { size: (Dim::Px(ICON), Dim::Px(ICON)), shrink: 0.0, ..flow() });
        let rim = scene.add(node, Content::Box(ring));
        scene.set_style(rim, filled());
        scene.set_input(rim, Input { hit: Hit::None, ..Input::default() });
        let image = scene.add(node, icon_content(source.clone()));
        scene.set_style(image, filled());
        GameIcon { node, image, pictured: source, failed: None }
    }

    // Shows the wanted icon, using the stock icon in place of one that failed to load.
    fn set(&mut self, scene: &mut Scene, game: GameId, wanted: Option<Source>) {
        let wanted = match wanted {
            Some(source) if Some(&source) == self.failed.as_ref() => icon_fallback(game),
            other => other,
        };
        if wanted == self.pictured {
            return;
        }
        match (&self.pictured, &wanted) {
            (Some(_), Some(source)) => scene.set_content(self.image, icon_content(Some(source.clone()))),
            _ => {
                scene.remove(self.image);
                self.image = scene.add(self.node, icon_content(wanted.clone()));
                scene.set_style(self.image, filled());
            }
        }
        self.pictured = wanted;
    }

    // Falls back to the stock icon when the shown image fails to load and tells whether it did.
    fn event(&mut self, scene: &mut Scene, game: GameId, event: &Event) -> bool {
        let Event::Image { node, ok: false } = event else {
            return false;
        };
        if *node != self.image {
            return false;
        }
        self.failed = self.pictured.clone();
        let wanted = self.pictured.clone();
        self.set(scene, game, wanted);
        true
    }
}

// Adds an empty text node with the given style.
fn text_node(scene: &mut Scene, parent: NodeId, style: Style) -> NodeId {
    let node = scene.add(parent, plain_text());
    scene.set_style(node, style);
    node
}

// Returns the style for text that keeps its width.
fn fixed() -> Style {
    Style { shrink: 0.0, ..flow() }
}

// Returns the style for text that may shrink to fit.
fn flexible() -> Style {
    Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() }
}

// Shows a text node with its look, or hides it when there is no text.
fn shown(scene: &mut Scene, node: NodeId, text: Option<&str>, style: Style, look: impl FnOnce(&str) -> TextLook) {
    match text {
        Some(text) => {
            scene.set_content(node, Content::Text(look(text)));
            scene.set_style(node, style);
        }
        None => scene.set_style(node, Style { display: Display::None, ..style }),
    }
}

// Returns the game name's look, cut with an ellipsis when too long.
fn name_look(name: &str) -> TextLook {
    let mut look = label(name, theme::sans(13.5, 600), TEXT);
    (look.line_height, look.trim) = (LEADING_TIGHT, Trim::Ellipsis);
    look
}

// Returns the look of a small card line at a weight and colour.
fn line_look(text: &str, weight: u16, color: Color) -> TextLook {
    let mut look = label(text, theme::sans(11.5, weight), color);
    look.line_height = LINE;
    look
}

// Returns the faint look of the dot between card texts.
fn dot_look(text: &str) -> TextLook {
    line_look(text, 400, white(0.2))
}

// Returns the stats line's look with even digits, cut with an ellipsis when asked.
fn stats_look(text: &str, trimmed: bool) -> TextLook {
    let mut look = line_look(text, 400, white(0.5));
    look.tabular = true;
    if trimmed {
        look.trim = Trim::Ellipsis;
    }
    look
}

// Returns the large percent's look with even digits.
fn percent_look(text: &str) -> TextLook {
    let mut look = label(text, theme::sans(17.0, 600), TEXT);
    (look.tracking_em, look.tabular) = (-0.01, true);
    look
}

// Returns the look of the card's small icon buttons.
fn button_look() -> IconLook {
    let ink = Ink { rest: white(0.7), hover: white(1.0) };
    IconLook { side: 28.0, radius: RADIUS_TILE, fill: white(0.0), hover_fill: white(0.1), ink, ..IconLook::default() }
}

// Gives a card button its hover and press fills.
fn press_lit(cx: &mut Cx, button: &IconButton) {
    let look = button_look();
    let Some(scene) = cx.scene() else {
        return;
    };
    let hover = Content::Box(plate(look.hover_fill, None, look.radius));
    let press = Content::Box(plate(white(0.16), None, look.radius));
    scene.set_states(button.node, States { hover: Some(hover), press: Some(press), press_scale: None, ms: HOVER_MS });
}

// Returns the props for a card icon button with its label and icon.
fn job_button(label: String, shape: &'static [&'static str]) -> IconButtonProps {
    IconButtonProps {
        label,
        icon: Some(Icon { shape, size: 14.0, spin: false }),
        look: button_look(),
        ..IconButtonProps::default()
    }
}

// ------------ The Job Card ------------
// The game's icon, name and job kind, what the job is doing with its speed or size, the percent and its buttons.
// The line is muted while the job is parked or queued, and the staged progress sits under it.

#[derive(Clone, Debug, PartialEq)]
pub struct Holder {
    pub name: String,
    pub pauses: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FirstButton {
    StartNow(String),
    Pause(String),
    Resume(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct JobLook {
    pub kind: String,
    pub label: String,
    pub muted: bool,
    pub stats: Option<String>,
    pub percent: Option<String>,
    pub first: Option<FirstButton>,
    pub cancel: bool,
}

// Works out the job card's words, stats, percent and buttons for a job and the job holding the queue.
pub fn job_look(job: &QueueJob, holder: Option<&Holder>) -> JobLook {
    let kind = job.base_kind_or_kind().to_string();
    let effective = with_kind(job, &kind);
    let queued = job.phase == "queued";
    let start_hint = match holder {
        None => t("home.startBar.startNow"),
        Some(holder) if holder.pauses => {
            tv("home.startBar.startNowPauses", &[("game", Arg::Text(holder.name.clone()))])
        }
        Some(_) => t("home.startBar.moveToFront"),
    };
    let label = match holder.filter(|_| job.parked) {
        Some(holder) => tv("home.startBar.waitingFor", &[("game", Arg::Text(holder.name.clone()))]),
        None => phase_label(&effective),
    };
    let mut stats = Vec::new();
    if is_job_downloading(&effective) && job.speed > 0.0 {
        let network = fmt_speed(job.network_speed);
        if !network.is_empty() {
            stats.push(network);
        }
        if job.eta_secs > 0.0 {
            stats.push(tv("home.startBar.timeLeft", &[("time", Arg::Text(fmt_eta(job.eta_secs)))]));
        }
    } else if !queued && job.total > 0.0 && !is_patching(job) {
        stats.push(format!("{} / {}", fmt_bytes(job.downloaded), fmt_bytes(job.total)));
    }
    let first = if queued {
        Some(FirstButton::StartNow(start_hint))
    } else if can_pause_job(&effective) {
        Some(if job.paused { FirstButton::Resume(t("common.resume")) } else { FirstButton::Pause(t("common.pause")) })
    } else {
        None
    };
    JobLook {
        percent: (!queued).then(|| format!("{}%", overall_percent(job, &kind).round())),
        muted: job.parked || queued,
        stats: (!stats.is_empty()).then(|| stats.join(" · ")),
        cancel: can_cancel_job(&effective),
        first,
        label,
        kind,
    }
}

// Returns the other game whose job runs now, and whether starting this one would pause it.
pub fn holder_of(jobs: &[QueueJob], game: GameId) -> Option<Holder> {
    let others: Vec<QueueJob> = jobs.iter().filter(|job| job.game_id != game.as_str()).cloned().collect();
    let current = current_job(&others)?;
    let pauses = start_now_pauses(Some(current), Some(current.base_kind_or_kind()));
    Some(Holder { name: game_meta(Some(&current.game_id)).name, pauses })
}

struct JobCard {
    game: GameId,
    job: QueueJob,
    icon: GameIcon,
    name: NodeId,
    badge: KindBadge,
    label: NodeId,
    dot: NodeId,
    stats: NodeId,
    percent: NodeId,
    buttons: NodeId,
    first: Option<(FirstButton, IconButton)>,
    cancel: Option<IconButton>,
    bars: StageBars,
    look: Option<JobLook>,
}

struct Rows {
    row: NodeId,
    title: NodeId,
    line: NodeId,
}

// Returns a centred row style with the given gap.
fn row_style(gap: f32) -> Style {
    Style { direction: Direction::Row, align: Align::Center, gap: (gap, 0.0), ..flow() }
}

// Builds the job card's main row with its title and status line rows.
fn job_rows(scene: &mut Scene, card: NodeId) -> Rows {
    let row = scene.add(card, Content::Group);
    scene.set_style(row, row_style(12.0));
    let middle = scene.add(row, Content::Group);
    let column = Style { direction: Direction::Column, grow: 1.0, ..flexible() };
    scene.set_style(middle, column);
    let title = scene.add(middle, Content::Group);
    scene.set_style(title, row_style(8.0));
    let line = scene.add(middle, Content::Group);
    let margin = Edges { top: Dim::Px(3.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(line, Style { margin, ..row_style(6.0) });
    Rows { row, title, line }
}

// Returns the progress bars' style with the given space above.
fn bars_style(top: f32) -> Style {
    let margin = Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) };
    Style { direction: Direction::Row, gap: (4.0, 0.0), margin, ..flow() }
}

// Builds the staged progress bars in the card with the space above them.
fn plant_bars(cx: &mut Cx, card: NodeId, props: StageProps, top: f32) -> StageBars {
    let bars = StageBars::plant(cx, card, props);
    if let Some(scene) = cx.scene() {
        scene.set_style(bars.node, bars_style(top));
    }
    bars
}

impl JobCard {
    // Builds the job card with its icon, name, badge, status texts, buttons and bars.
    fn plant(cx: &mut Cx, card: NodeId, job: &QueueJob, game: GameId) -> JobCard {
        let source = icon_src_for(game, &cx.stores.customization.game_icons);
        let planted = cx.scene().map(|scene| {
            let rows = job_rows(scene, card);
            let icon = GameIcon::plant(scene, rows.row, source);
            scene.reorder(icon.node, 0);
            let name = text_node(scene, rows.title, flexible());
            let label = text_node(scene, rows.line, fixed());
            let dot = text_node(scene, rows.line, fixed());
            let stats = text_node(scene, rows.line, flexible());
            let percent = text_node(scene, rows.row, fixed());
            let buttons = scene.add(rows.row, Content::Group);
            scene.set_style(buttons, Style { shrink: 0.0, ..row_style(2.0) });
            (rows.title, icon, [name, label, dot, stats, percent, buttons])
        });
        let (title, icon, [name, label, dot, stats, percent, buttons]) = planted.unwrap_or_else(|| {
            let icon = GameIcon { node: card, image: card, pictured: None, failed: None };
            (card, icon, [card; 6])
        });
        let badge =
            KindBadge::plant(cx, title, BadgeProps { kind: job.base_kind_or_kind().to_string(), compact: true });
        let bars = plant_bars(cx, card, staged_progress(job, job.base_kind_or_kind()), 13.0);
        let mut body = JobCard {
            game,
            job: job.clone(),
            icon,
            name,
            badge,
            label,
            dot,
            stats,
            percent,
            buttons,
            first: None,
            cancel: None,
            bars,
            look: None,
        };
        body.set(cx, job, game);
        body
    }

    // Refreshes the job card for the job, redrawing its texts and buttons only when they changed.
    fn set(&mut self, cx: &mut Cx, job: &QueueJob, game: GameId) {
        let holder = holder_of(&cx.stores.queue.jobs, game);
        let look = job_look(job, holder.as_ref());
        let source = icon_src_for(game, &cx.stores.customization.game_icons);
        self.job = job.clone();
        self.game = game;
        self.badge.set(cx, BadgeProps { kind: look.kind.clone(), compact: true });
        self.bars.set(cx, staged_progress(job, &look.kind));
        if let Some(scene) = cx.scene() {
            self.icon.set(scene, game, source);
            scene.set_content(self.name, Content::Text(name_look(game_name(game))));
        }
        if self.look.as_ref() == Some(&look) {
            return;
        }
        if let Some(scene) = cx.scene() {
            let tone = if look.muted { white(0.45) } else { theme::ACCENT_A };
            scene.set_content(self.label, Content::Text(line_look(&look.label, 500, tone)));
            shown(scene, self.dot, look.stats.as_ref().map(|_| "·"), fixed(), dot_look);
            shown(scene, self.stats, look.stats.as_deref(), flexible(), |text| stats_look(text, true));
            shown(scene, self.percent, look.percent.as_deref(), fixed(), percent_look);
        }
        self.dress_buttons(cx, &look);
        self.look = Some(look);
    }

    // Builds or updates the first button and cancel, rebuilding both when their set changes.
    fn dress_buttons(&mut self, cx: &mut Cx, look: &JobLook) {
        let same_shape = self.first.is_some() == look.first.is_some() && self.cancel.is_some() == look.cancel;
        if !same_shape {
            if let Some((_, button)) = self.first.take() {
                button.remove(cx);
            }
            if let Some(button) = self.cancel.take() {
                button.remove(cx);
            }
        }
        if let Some(wanted) = &look.first {
            let props = first_props(wanted);
            match self.first.as_mut() {
                Some((kept, button)) => {
                    button.set(cx, props);
                    press_lit(cx, button);
                    *kept = wanted.clone();
                }
                None => {
                    let button = IconButton::plant(cx, self.buttons, props);
                    press_lit(cx, &button);
                    self.first = Some((wanted.clone(), button));
                }
            }
        }
        if look.cancel && self.cancel.is_none() {
            let props = job_button(t("common.cancel"), X);
            self.cancel = Some(IconButton::plant(cx, self.buttons, props));
        } else if let Some(button) = self.cancel.as_mut() {
            button.set(cx, job_button(t("common.cancel"), X));
        }
    }

    // Handles icon fallback and the buttons, starting, pausing, resuming or cancelling the job.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Some(scene) = cx.scene() {
            if self.icon.event(scene, self.game, event) {
                return true;
            }
        }
        let mut took = self.bars.event(cx, event);
        let kind = self.job.base_kind_or_kind().to_string();
        let effective = with_kind(&self.job, &kind);
        if let Some((wanted, button)) = self.first.as_mut() {
            if button.event(cx, event).is_some() {
                match wanted {
                    FirstButton::StartNow(_) => prioritize_download(cx, &self.job.id),
                    FirstButton::Pause(_) => pause_job(cx, &effective),
                    FirstButton::Resume(_) => resume_job(cx, &effective),
                }
                took = true;
            }
        }
        if self.cancel.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            request_cancel_job(cx, &effective);
            took = true;
        }
        took
    }

    // Removes the job card's buttons, bars and badge.
    fn remove(self, cx: &mut Cx) {
        if let Some((_, button)) = self.first {
            button.remove(cx);
        }
        if let Some(button) = self.cancel {
            button.remove(cx);
        }
        self.bars.remove(cx);
        self.badge.remove(cx);
    }
}

// Returns the props for the start now, pause or resume button.
fn first_props(first: &FirstButton) -> IconButtonProps {
    match first {
        FirstButton::StartNow(hint) => job_button(hint.clone(), CHEVRONS_UP),
        FirstButton::Pause(hint) => job_button(hint.clone(), PAUSE),
        FirstButton::Resume(hint) => job_button(hint.clone(), PLAY),
    }
}

// Returns the game's display name.
fn game_name(id: GameId) -> &'static str {
    game(id).name
}

// ------------ Tests ------------
// The slack, the slot's height and the card's clip over the grow, and what each card says about its job.

#[cfg(test)]
mod tests;
