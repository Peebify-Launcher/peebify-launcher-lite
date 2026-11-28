// ------------ Downloads Rows ------------
// The rows of the Downloads page's lists: a running job's card, a queued job, a game with an update waiting and a
// finished job.

use peebify_ui::event::Event;
use peebify_ui::image::Source;
use peebify_ui::look::{Align, BoxLook, Content, Dim, Direction, Display, Fill, Style};
use peebify_ui::runs::{Run, Trim};
use peebify_ui::scene::{NodeId, Scene};

use super::{across, above, button_props, cancel_props, card_label, card_stats, detail_of, game_name, gone, kept, line};
use super::{named, outcome_mark, outcome_text, percent_text, place, pressed, pressing, put, row_frame, row_style};
use super::{shrinking, status, tile, words_style, GameIcon, Row, SmallButton, ICON_LOOK};
use crate::views::app::Cx;
use crate::views::components::downloads_graphs::SpeedGraphs;
use crate::views::components::home::job_progress::{staged_progress, BadgeProps, KindBadge, StageBars};
use crate::views::components::ui::tooltip::{Hint, HintProps, IconButton, WRAPPED};
use crate::views::components::ui::{flow, label, pad, plain_text, plant_icon, plate, Icon};
use crate::views::data::games::GameId;
use crate::views::lib::download::{can_pause_job, request_cancel_job, retry_job, with_kind};
use crate::views::lib::i18n::t;
use crate::views::lib::icons::{CHEVRONS_UP, DOWNLOAD, FAST_FORWARD, PAUSE, PLAY, ROTATE_CCW};
use crate::views::lib::ipc_games::{
    download_enqueue, keep_going_while_playing, pause_job, prioritize_download, resume_job, QueueJob,
};
use crate::views::store::downloads_store::{HistoryEntry, HistoryPhase, SpeedSamples};
use crate::views::theme::{self, hairline, white, CLEAR, JOB_CARD, JOB_ICON, RADIUS_SMALL, RADIUS_TILE, RADIUS_UI};


// ------------ Job Card ------------
// A running job with its numbers, percent, buttons, staged bar and the speed graphs once there is data.
// The icon's soft drop sits on a frame under the box that draws its ring.

#[derive(Clone, Debug, PartialEq)]
pub(super) struct CardProps {
    pub(super) job: QueueJob,
    pub(super) kind: String,
    pub(super) waiting_for: Option<String>,
    pub(super) icon: Option<Source>,
    pub(super) samples: Option<SpeedSamples>,
    pub(super) columns: u16,
}

pub(super) struct JobCard {
    node: NodeId,
    icon: GameIcon,
    words: [NodeId; 5],
    tools: NodeId,
    buttons: [Option<IconButton>; 3],
    badge: KindBadge,
    bars: StageBars,
    graphs: Option<SpeedGraphs>,
    props: Option<CardProps>,
}

impl JobCard {
    // Writes the card's name, status, numbers, percent, badge and bars, and places its buttons in order.
    fn write(&mut self, cx: &mut Cx, props: &CardProps) {
        let (job, kind) = (&props.job, props.kind.as_str());
        let stats = card_stats(job);
        if let Some(scene) = cx.scene() {
            let [name, phase, dot, numbers, percent] = self.words;
            scene.set_content(name, line(&game_name(&job.game_id), 14.5, 600, white(1.0)));
            let tone = if job.parked { white(0.55) } else { white(1.0) };
            scene.set_content(phase, status(&card_label(job, props.waiting_for.as_deref()), 500, tone, false));
            let display = if stats.is_empty() { Display::None } else { Display::Flex };
            scene.set_content(dot, status("·", 400, white(0.2), false));
            scene.set_style(dot, kept(Style { display, ..flow() }));
            scene.set_content(numbers, status(&stats, 400, white(0.5), true));
            scene.set_style(numbers, shrinking(Style { display, ..flow() }));
            let mut look = label(&percent_text(job, kind), theme::sans(20.0, 600), white(1.0));
            (look.tracking_em, look.tabular) = (-0.01, true);
            scene.set_content(percent, Content::Text(look));
        }
        self.badge.set(cx, BadgeProps { kind: kind.to_string(), compact: false });
        self.bars.set(cx, staged_progress(job, kind));
        let effective = with_kind(job, kind);
        let (pause, icon) = if job.paused { ("downloads.job.resume", PLAY) } else { ("downloads.job.pause", PAUSE) };
        let wanted = [
            (job.held_for_game && !job.paused)
                .then(|| button_props(t("downloads.job.downloadAnyway"), FAST_FORWARD, ICON_LOOK)),
            can_pause_job(&effective).then(|| button_props(t(pause), icon, ICON_LOOK)),
            cancel_props(job, kind),
        ];
        let mut planted = false;
        for (slot, props) in self.buttons.iter_mut().zip(wanted) {
            planted |= place(cx, self.tools, slot, props);
        }
        if let (true, Some(scene)) = (planted, cx.scene()) {
            self.buttons.iter().flatten().for_each(|button| scene.reorder(button.node, usize::MAX));
        }
    }
}

impl Row for JobCard {
    type Props = CardProps;

    // Returns the padded column layout of a job card.
    fn style() -> Style {
        Style { direction: Direction::Column, padding: pad(19.0, 17.0), ..flow() }
    }

    // Plants a job card with its icon, words, buttons, kind badge and stage bars.
    fn plant(cx: &mut Cx, parent: NodeId, props: CardProps) -> Option<JobCard> {
        let scene = cx.scene()?;
        let look = BoxLook { border: Some(hairline(white(0.08))), shadows: JOB_CARD.to_vec(), ..tile(RADIUS_UI) };
        let node = put(scene, parent, Content::Box(BoxLook { fill: Fill::Solid(white(0.05)), ..look }), Self::style());
        let head = put(scene, node, Content::Group, across(14.0));
        let side = (Dim::Px(44.0), Dim::Px(44.0));
        let drop = BoxLook { shadows: vec![JOB_ICON[1]], ..tile(11.0) };
        let frame = put(scene, head, Content::Box(drop), kept(Style { size: side, ..flow() }));
        let ring = BoxLook { shadows: vec![JOB_ICON[0]], ..tile(11.0) };
        let icon = GameIcon::plant(scene, frame, 44.0, ring, &props.job.game_id, props.icon.clone());
        let column = put(scene, head, Content::Group, words_style(0.0));
        let title = put(scene, column, Content::Group, across(9.0));
        let name = put(scene, title, plain_text(), shrinking(flow()));
        let status = put(scene, column, Content::Group, Style { margin: above(3.0), ..across(6.0) });
        let phase = put(scene, status, plain_text(), kept(flow()));
        let [dot, numbers] = [(); 2].map(|_| scene.add(status, plain_text()));
        let tools = put(scene, head, Content::Group, kept(across(10.0)));
        let percent = put(scene, tools, plain_text(), flow());
        let badge = KindBadge::plant(cx, title, BadgeProps { kind: props.kind.clone(), compact: false });
        let bars = StageBars::plant(cx, node, staged_progress(&props.job, &props.kind));
        if let Some(scene) = cx.scene() {
            scene.set_style(
                bars.node,
                Style { direction: Direction::Row, gap: (4.0, 0.0), margin: above(14.0), ..flow() },
            );
        }
        let (words, buttons) = ([name, phase, dot, numbers, percent], Default::default());
        let mut card = JobCard { node, icon, words, tools, buttons, badge, bars, graphs: None, props: None };
        card.set(cx, props);
        Some(card)
    }

    // Returns the history row's outer node.
    fn node(&self) -> NodeId {
        self.node
    }

    // Updates the card for new props, rewriting it only when the job changed and adding or dropping graphs.
    fn set(&mut self, cx: &mut Cx, props: CardProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.icon.set(scene, props.icon.clone());
        }
        let job = |props: &CardProps| (props.job.clone(), props.kind.clone(), props.waiting_for.clone());
        if self.props.as_ref().map(job) != Some(job(&props)) {
            self.write(cx, &props);
        }
        match (props.samples.as_ref(), self.graphs.take()) {
            (Some(samples), Some(mut graphs)) => {
                graphs.set(cx, samples, props.columns);
                self.graphs = Some(graphs);
            }
            (Some(samples), None) => self.graphs = SpeedGraphs::plant(cx, self.node, samples, props.columns),
            (None, Some(graphs)) => graphs.remove(cx),
            (None, None) => {}
        }
        self.props = Some(props);
    }

    // Runs download anyway, pause, resume or cancel for the pressed button and tells whether it took it.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.icon.event(cx, event) || self.bars.event(cx, event) {
            return true;
        }
        let Some(props) = self.props.as_ref() else {
            return false;
        };
        let (paused, effective) = (props.job.paused, with_kind(&props.job, &props.kind));
        match self.buttons.iter_mut().position(|slot| pressed(slot, cx, event)) {
            Some(0) => keep_going_while_playing(cx, &effective),
            Some(1) if paused => resume_job(cx, &effective),
            Some(1) => pause_job(cx, &effective),
            Some(_) => request_cancel_job(cx, &effective),
            None => return false,
        }
        true
    }

    // Removes the card and its buttons from the page.
    fn remove(self, cx: &mut Cx) {
        gone(cx, self.node, self.buttons.into_iter().flatten(), None);
    }
}

// ------------ Queued Row ------------
// A job waiting its turn: its place in line, icon, name and kind, why it waits, start now (or move to front) and
// cancel.

#[derive(Clone, Debug, PartialEq)]
pub(super) struct QueuedProps {
    pub(super) job: QueueJob,
    pub(super) kind: String,
    pub(super) position: usize,
    pub(super) note: String,
    pub(super) start_hint: String,
    pub(super) icon: Option<Source>,
}

pub(super) struct QueuedRow {
    node: NodeId,
    icon: GameIcon,
    words: [NodeId; 3],
    badge: KindBadge,
    front: IconButton,
    cancel: Option<IconButton>,
    props: Option<QueuedProps>,
}

impl Row for QueuedRow {
    type Props = QueuedProps;

    // Returns the row layout of a waiting update.
    fn style() -> Style {
        row_style(11.0)
    }

    // Plants a queued row with its place in line, icon, name, note, kind badge and start-now button.
    fn plant(cx: &mut Cx, parent: NodeId, props: QueuedProps) -> Option<QueuedRow> {
        let scene = cx.scene()?;
        let node = row_frame(scene, parent, 0.07, Self::style());
        let spot = plate(CLEAR, Some((white(0.12), false)), RADIUS_SMALL);
        let size = (Dim::Px(20.0), Dim::Px(20.0));
        let spot = put(scene, node, Content::Box(spot), kept(Style { size, justify: Align::Center, ..across(0.0) }));
        let place = put(scene, spot, plain_text(), flow());
        let icon = GameIcon::plant(scene, node, 30.0, tile(RADIUS_TILE), &props.job.game_id, props.icon.clone());
        let column = put(scene, node, Content::Group, words_style(0.0));
        let title = put(scene, column, Content::Group, across(8.0));
        let name = put(scene, title, plain_text(), shrinking(flow()));
        let note = put(scene, column, plain_text(), words_style(2.0));
        let badge = KindBadge::plant(cx, title, BadgeProps { kind: props.kind.clone(), compact: false });
        let front = IconButton::plant(cx, node, button_props(props.start_hint.clone(), CHEVRONS_UP, ICON_LOOK));
        pressing(cx, &front, ICON_LOOK);
        let mut row = QueuedRow { node, icon, words: [place, name, note], badge, front, cancel: None, props: None };
        row.set(cx, props);
        Some(row)
    }

    // Returns the history row's outer node.
    fn node(&self) -> NodeId {
        self.node
    }

    // Redraws the queued row's place, name, note and buttons, adding cancel only when the job allows it.
    fn set(&mut self, cx: &mut Cx, props: QueuedProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        if let Some(scene) = cx.scene() {
            let [place, name, note] = self.words;
            self.icon.set(scene, props.icon.clone());
            let mut spot = label(&props.position.to_string(), theme::sans(11.0, 600), white(0.45));
            spot.tabular = true;
            scene.set_content(place, Content::Text(spot));
            scene.set_content(name, line(&game_name(&props.job.game_id), 13.0, 500, white(1.0)));
            scene.set_content(note, line(&props.note, 11.5, 400, white(0.55)));
        }
        self.badge.set(cx, BadgeProps { kind: props.kind.clone(), compact: false });
        self.front.set(cx, button_props(props.start_hint.clone(), CHEVRONS_UP, ICON_LOOK));
        pressing(cx, &self.front, ICON_LOOK);
        place(cx, self.node, &mut self.cancel, cancel_props(&props.job, &props.kind));
        self.props = Some(props);
    }

    // Moves the job to the front or cancels it for the pressed button and tells whether it took the event.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.icon.event(cx, event) {
            return true;
        }
        let Some(props) = self.props.as_ref() else {
            return false;
        };
        let (id, effective) = (props.job.id.clone(), with_kind(&props.job, &props.kind));
        if self.front.event(cx, event).is_some() {
            prioritize_download(cx, &id);
        } else if pressed(&mut self.cancel, cx, event) {
            request_cancel_job(cx, &effective);
        } else {
            return false;
        }
        true
    }

    // Removes the queued row and its buttons from the page.
    fn remove(self, cx: &mut Cx) {
        gone(cx, self.node, std::iter::once(self.front).chain(self.cancel), None);
    }
}

// ------------ Update Row ------------
// A game with an update and no job: its icon and name, ready or close the game first, and an Update button that is
// off while the game runs.

#[derive(Clone, Debug, PartialEq)]
pub(super) struct UpdateProps {
    pub(super) game: GameId,
    pub(super) running: bool,
    pub(super) icon: Option<Source>,
}

pub(super) struct UpdateRow {
    node: NodeId,
    icon: GameIcon,
    words: [NodeId; 2],
    button: SmallButton,
    props: Option<UpdateProps>,
}

impl Row for UpdateRow {
    type Props = UpdateProps;

    // Returns the row layout of a waiting update.
    fn style() -> Style {
        row_style(11.0)
    }

    // Plants an update row with the game's icon, name, note and Update button.
    fn plant(cx: &mut Cx, parent: NodeId, props: UpdateProps) -> Option<UpdateRow> {
        let scene = cx.scene()?;
        let node = row_frame(scene, parent, 0.07, Self::style());
        let icon = GameIcon::plant(scene, node, 30.0, tile(RADIUS_TILE), props.game.as_str(), props.icon.clone());
        let column = put(scene, node, Content::Group, words_style(0.0));
        let words =
            [put(scene, column, plain_text(), shrinking(flow())), put(scene, column, plain_text(), words_style(2.0))];
        let button = SmallButton::plant(scene, node, DOWNLOAD);
        let mut row = UpdateRow { node, icon, words, button, props: None };
        row.set(cx, props);
        Some(row)
    }

    // Returns the history row's outer node.
    fn node(&self) -> NodeId {
        self.node
    }

    // Writes the update row's words, turning the Update button off while the game runs.
    fn set(&mut self, cx: &mut Cx, props: UpdateProps) {
        let Some(scene) = cx.scene().filter(|_| self.props.as_ref() != Some(&props)) else {
            return;
        };
        let name = game_name(props.game.as_str());
        let note = if props.running { t("downloads.updates.closeGame") } else { t("downloads.updates.ready") };
        self.icon.set(scene, props.icon.clone());
        scene.set_content(self.words[0], line(&name, 13.0, 500, white(1.0)));
        scene.set_content(self.words[1], line(&note, 11.5, 400, white(0.55)));
        let aria = named("downloads.updates.updateGame", &name);
        self.button.set(scene, &t("common.update"), &aria, props.running);
        self.props = Some(props);
    }

    // Queues the game's update when Update is pressed and tells whether it took the event.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.icon.event(cx, event) {
            return true;
        }
        let Some(game) = self.props.as_ref().map(|props| props.game).filter(|_| self.button.pressed(cx, event)) else {
            return false;
        };
        download_enqueue(cx, game, None);
        true
    }

    // Removes the update row from the page.
    fn remove(self, cx: &mut Cx) {
        gone(cx, self.node, None, None);
    }
}

// ------------ History Row ------------
// A finished job: icon, "<game> · <outcome>", the error or the message under it with the whole text as a tooltip,
// how long ago, the outcome mark, and Retry, off while the game has another job.

#[derive(Clone, Debug, PartialEq)]
pub(super) struct HistoryProps {
    pub(super) entry: HistoryEntry,
    pub(super) active: bool,
    pub(super) retry: bool,
    pub(super) when: String,
    pub(super) icon: Option<Source>,
}

struct Offer {
    hint: Hint,
    button: SmallButton,
}

pub(super) struct HistoryRow {
    node: NodeId,
    icon: GameIcon,
    detail: Option<Hint>,
    when: NodeId,
    offer: Option<Offer>,
    props: Option<HistoryProps>,
}

// Builds the history line with the game's name in bold and the outcome dimmed after it.
fn history_line(entry: &HistoryEntry) -> Content {
    let name = game_name(&entry.game_id);
    let text = format!("{name} · {}", outcome_text(entry));
    let mut look = label(&text, theme::sans(12.5, 400), white(1.0));
    look.trim = Trim::Ellipsis;
    look.runs = vec![
        Run { range: 0..name.len(), weight: Some(500), ..Run::default() },
        Run { range: name.len()..text.len(), color: Some(white(0.55)), ..Run::default() },
    ];
    Content::Text(look)
}

// Plants a finished job's outcome mark with its icon and word.
fn plant_mark(scene: &mut Scene, parent: NodeId, phase: HistoryPhase) {
    let (shape, color, key) = outcome_mark(phase);
    let size = (Dim::Px(74.0), Dim::Auto);
    let mark = put(scene, parent, Content::Group, kept(Style { size, justify: Align::End, ..across(6.0) }));
    plant_icon(scene, mark, Icon { shape, size: 13.0, spin: false }, color);
    put(scene, mark, Content::Text(label(&t(key), theme::sans(11.5, 400), color)), flow());
}

// Plants the Retry button inside its tooltip, or nothing when the window has no scene.
fn plant_offer(cx: &mut Cx, parent: NodeId) -> Option<Offer> {
    let mut hint = Hint::plant(cx, parent, HintProps::default());
    let scene = cx.scene()?;
    scene.set_style(hint.node, kept(flow()));
    let button = SmallButton::plant(scene, hint.node, ROTATE_CCW);
    hint.focus_with(button.node);
    Some(Offer { hint, button })
}

impl HistoryRow {
    // Adds or drops Retry as asked and sets its tooltip, turning it off while the game has another job.
    fn offer(&mut self, cx: &mut Cx, props: &HistoryProps) {
        if self.offer.is_some() != props.retry {
            if let Some(offer) = self.offer.take() {
                offer.hint.remove(cx);
            }
            let node = self.node;
            self.offer = props.retry.then(|| plant_offer(cx, node)).flatten();
        }
        let Some(offer) = self.offer.as_mut() else {
            return;
        };
        let tip = if props.active { t("downloads.history.activeJob") } else { t("downloads.history.retryHint") };
        offer.hint.set(cx, HintProps { tip: Some(tip), ..HintProps::default() });
        let words = t("common.retry");
        if let Some(scene) = cx.scene() {
            offer.button.set(scene, &words, &words, props.active);
        }
    }
}

impl Row for HistoryRow {
    type Props = HistoryProps;

    // Returns the row layout of a finished job.
    fn style() -> Style {
        row_style(10.0)
    }

    // Plants a history row with its icon, line, time, outcome mark and detail line with a tooltip.
    fn plant(cx: &mut Cx, parent: NodeId, props: HistoryProps) -> Option<HistoryRow> {
        let scene = cx.scene()?;
        let (node, entry) = (row_frame(scene, parent, 0.06, Self::style()), &props.entry);
        let icon = GameIcon::plant(scene, node, 28.0, tile(RADIUS_TILE), &entry.game_id, props.icon.clone());
        let column = put(scene, node, Content::Group, words_style(0.0));
        put(scene, column, history_line(entry), shrinking(flow()));
        let when = put(scene, node, plain_text(), kept(flow()));
        plant_mark(scene, node, entry.phase);
        let detail = detail_of(entry).and_then(|(text, color)| {
            let hint =
                Hint::plant(cx, column, HintProps { tip: Some(text.clone()), wrap: Some(WRAPPED), ..HintProps::default() });
            let scene = cx.scene()?;
            scene.set_style(hint.node, words_style(2.0));
            put(scene, hint.node, line(&text, 11.5, 400, color), shrinking(Style { grow: 1.0, ..flow() }));
            Some(hint)
        });
        let mut row = HistoryRow { node, icon, detail, when, offer: None, props: None };
        row.set(cx, props);
        Some(row)
    }

    // Returns the history row's outer node.
    fn node(&self) -> NodeId {
        self.node
    }

    // Updates the history row's icon, how long ago and Retry offer when the props change.
    fn set(&mut self, cx: &mut Cx, props: HistoryProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.icon.set(scene, props.icon.clone());
            scene.set_content(self.when, Content::Text(label(&props.when, theme::sans(11.5, 400), white(0.55))));
        }
        self.offer(cx, &props);
        self.props = Some(props);
    }

    // Retries the job when Retry is pressed and passes other events to its icon and tooltips.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.icon.event(cx, event) || self.detail.as_mut().is_some_and(|hint| hint.event(cx, event)) {
            return true;
        }
        let (Some(offer), Some(props)) = (self.offer.as_mut(), self.props.as_ref()) else {
            return false;
        };
        if offer.hint.event(cx, event) {
            return true;
        }
        if !offer.button.pressed(cx, event) {
            return false;
        }
        let (game, kind) = (props.entry.game_id.clone(), props.entry.kind.clone());
        retry_job(cx, &game, &kind);
        true
    }

    // Removes the history row and its tooltips from the page.
    fn remove(self, cx: &mut Cx) {
        gone(cx, self.node, None, self.detail.into_iter().chain(self.offer.map(|offer| offer.hint)));
    }
}
