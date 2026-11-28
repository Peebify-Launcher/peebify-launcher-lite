// ------------ Downloads Page ------------
// The Downloads tab: the jobs running now with their progress and speed graphs, the queue behind them, games with an
// update waiting, and the finished jobs. Pause, resume, cancel, start now, update and retry all live here.

mod rows;

use std::time::Duration;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role, States};
use peebify_ui::image::{ImageLook, Source};
use peebify_ui::look::{Align, BoxLook, Content, Corners, Dim, Direction, Edges, Style};
use peebify_ui::motion::Timed;
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Motion;
use peebify_ui::text::LineHeight;
use peebify_ui::{window, Color, Curve};

use rows::{CardProps, HistoryProps, HistoryRow, JobCard, QueuedProps, QueuedRow, UpdateProps, UpdateRow};
use super::downloads_graphs::{columns_for, shows_graphs};
use super::ui::glass_page::{GlassPage, PageProps};
use super::ui::tooltip::{Hint, IconButton, IconButtonProps, IconLook};
use super::ui::{activated, flow, ink_to, label, lit, pad, plain_text, plant_icon, plate, pressable, Icon, Ink};
use crate::views::app::Cx;
use crate::views::data::games::{game_meta, GameId};
use crate::views::lib::custom_media::{icon_fallback, icon_src_for};
use crate::views::lib::download::{
    can_cancel_job, can_retry_kind, current_job, is_active_job, is_patching, overall_percent, phase_label,
    start_now_pauses, with_kind,
};
use crate::views::lib::format::{fmt_bytes, fmt_eta, fmt_rel_time, fmt_speed};
use crate::views::lib::hooks;
use crate::views::lib::i18n::{has, t, tv, Arg};
use crate::views::lib::icons::{CHECK_CIRCLE_2, MINUS_CIRCLE, PACKAGE_OPEN, X, X_CIRCLE};
use crate::views::lib::ipc_games::QueueJob;
use crate::views::lib::motion::{list_in, list_out, Change};
use crate::views::store::downloads_store::{clear_history, HistoryEntry, HistoryPhase};
use crate::views::store::notifications_store::{notif_icon_colors, NotifType};
use crate::views::store::{Changed, Stores};
use crate::views::theme::{self, white, DANGER, DANGER_SOFT, RADIUS_UI};

const LAYOUT: Timed = Timed { curve: Curve { x1: 0.4, y1: 0.0, x2: 0.1, y2: 1.0 }, ms: 450 };
const ICON_INK: Ink = Ink { rest: white(0.7), hover: white(1.0) };
const ICON_LOOK: IconLook = IconLook {
    side: 32.0,
    radius: RADIUS_UI,
    fill: white(0.0),
    hover_fill: white(0.1),
    ink: ICON_INK,
    press_scale: None,
};
const CANCEL_INK: Ink = Ink { rest: white(0.55), hover: DANGER_SOFT };
const CANCEL_TINT: Color = Color { a: 0.0, ..DANGER };
const CANCEL_LOOK: IconLook =
    IconLook { fill: CANCEL_TINT, hover_fill: Color { a: 0.15, ..DANGER }, ink: CANCEL_INK, ..ICON_LOOK };
const ICON_PRESS: Color = white(0.16);
const CANCEL_PRESS: Color = Color { a: 0.25, ..DANGER };
const CLEAR_INK: Ink = Ink { rest: white(0.55), hover: white(0.8) };

// ------------ What The Page Shows ------------
// Every word and flag the page draws, worked out from the stores before anything is planted: the queue's start
// hint and wait note, a card's status line, a finished job's outcome and whether it offers a retry.

// Returns the display name of the game with the given id.
fn game_name(id: &str) -> String {
    game_meta(Some(id)).name
}

// Translates a key that takes the game's name as its only value.
fn named(key: &str, game: &str) -> String {
    tv(key, &[("game", Arg::Text(game.to_string()))])
}

// Translates a plural key with the count and, when given, the game's name.
fn counted(key: &str, count: usize, game: Option<&str>) -> String {
    let mut vars = vec![("count", Arg::Number(count as f64))];
    vars.extend(game.map(|game| ("game", Arg::Text(game.to_string()))));
    tv(key, &vars)
}

struct QueueWords {
    start_hint: String,
    wait_note: String,
    count: String,
}

// Works out the queue's start-now hint, the first job's wait note and the heading's count.
fn queue_words(running: &[QueueJob], queued: usize) -> QueueWords {
    let holder = current_job(running);
    let holder_name = holder.map(|job| game_name(&job.game_id));
    let start_hint = match holder {
        Some(job) if !job.paused && start_now_pauses(Some(job), Some(job.base_kind_or_kind())) => {
            named("downloads.queue.startNowPauses", holder_name.as_deref().unwrap_or_default())
        }
        Some(job) if !job.paused => t("downloads.queue.moveToFront"),
        _ => t("downloads.queue.startNow"),
    };
    let moving: Vec<&QueueJob> = running.iter().filter(|job| !job.paused).collect();
    let blocked_by = (moving.len() == 1).then(|| game_name(&moving[0].game_id));
    let paused_holder = holder_name.filter(|_| moving.is_empty() && holder.is_some_and(|job| job.paused));
    let wait_note = match (moving.is_empty(), &blocked_by, &paused_holder) {
        (true, _, Some(game)) => named("downloads.queue.holderPaused", game),
        (true, _, None) => t("downloads.queue.waitingToStart"),
        (false, Some(game), _) => named("downloads.queue.startsAfter", game),
        (false, None, _) => t("downloads.queue.startsAfterAny"),
    };
    let count = match (&blocked_by, &paused_holder) {
        (Some(game), _) => counted("downloads.queue.countAfter", queued, Some(game)),
        (None, Some(game)) => counted("downloads.queue.countAfterPaused", queued, Some(game)),
        (None, None) => counted("downloads.queue.count", queued, None),
    };
    QueueWords { start_hint, wait_note, count }
}

// Builds a running card's numbers line of sizes, speed, time left and resume notes, joined by dots.
fn card_stats(job: &QueueJob) -> String {
    let (patching, eta) = (is_patching(job), fmt_eta(job.eta_secs));
    let idle = job.paused || job.waiting_network || job.held_for_game || patching;
    let sizes = [("done", Arg::Text(fmt_bytes(job.downloaded))), ("total", Arg::Text(fmt_bytes(job.total)))];
    let speed = if job.network_speed != 0.0 { job.network_speed } else { job.disk_speed };
    let parts = [
        (job.total > 0.0 && !patching).then(|| tv("downloads.job.progress", &sizes)),
        (!idle).then(|| fmt_speed(speed)),
        (!idle && !eta.is_empty()).then(|| tv("downloads.job.timeLeft", &[("eta", Arg::Text(eta.clone()))])),
        (job.waiting_network && !job.paused).then(|| t("downloads.job.resumesAutomatically")),
        (job.held_for_game && !job.paused).then(|| t("downloads.job.resumesAfterGame")),
    ];
    parts.into_iter().flatten().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ")
}

// Returns a card's status line, naming the game it waits for when the job is parked.
fn card_label(job: &QueueJob, waiting_for: Option<&str>) -> String {
    match waiting_for {
        Some(game) if job.parked => named("downloads.job.waitingFor", game),
        _ => phase_label(job),
    }
}

// Returns the job's overall progress as a rounded percent.
fn percent_text(job: &QueueJob, kind: &str) -> String {
    format!("{}%", overall_percent(job, kind).round())
}

// Returns a finished job's outcome words, preferring a phrase made for its kind when one exists.
fn outcome_text(entry: &HistoryEntry) -> String {
    let key = format!("downloads.outcome.{}.{}", format!("{:?}", entry.phase).to_lowercase(), entry.kind);
    if has(&key) {
        return t(&key);
    }
    let kind = [("kind", Arg::Text(entry.kind.clone()))];
    match entry.phase {
        HistoryPhase::Done => t("downloads.outcome.finished"),
        HistoryPhase::Cancelled => tv("downloads.outcome.otherCancelled", &kind),
        HistoryPhase::Error => tv("downloads.outcome.otherFailed", &kind),
    }
}

// Gives the icon, color and label key of the mark a finished job shows.
fn outcome_mark(phase: HistoryPhase) -> (&'static [&'static str], Color, &'static str) {
    match phase {
        HistoryPhase::Done => (CHECK_CIRCLE_2, notif_icon_colors(NotifType::Success).fg, "common.done"),
        HistoryPhase::Cancelled => (MINUS_CIRCLE, white(0.45), "downloads.history.stopped"),
        HistoryPhase::Error => (X_CIRCLE, notif_icon_colors(NotifType::Error).fg, "common.failed"),
    }
}

// Tells whether a finished job failed in a way that can be retried.
fn offer_retry(entry: &HistoryEntry) -> bool {
    entry.phase == HistoryPhase::Error && can_retry_kind(&entry.kind)
}

// Returns the line under a finished job, its error in red or its message and freed space, or nothing.
fn detail_of(entry: &HistoryEntry) -> Option<(String, Color)> {
    let text = |value: &Option<String>| value.clone().filter(|text| !text.is_empty());
    let freed = (entry.freed_bytes > 0.0)
        .then(|| tv("downloads.history.freed", &[("size", Arg::Text(fmt_bytes(entry.freed_bytes)))]));
    match entry.phase {
        HistoryPhase::Error => text(&entry.error).map(|text| (text, Color { a: 0.85, ..DANGER_SOFT })),
        HistoryPhase::Done => {
            let parts: Vec<String> = [text(&entry.message), freed].into_iter().flatten().collect();
            (!parts.is_empty()).then(|| (parts.join(" · "), white(0.55)))
        }
        HistoryPhase::Cancelled => None,
    }
}

// Lists the games with an update waiting that have no active job.
fn pending_updates(updates: &[GameId], active: &[QueueJob]) -> Vec<GameId> {
    updates.iter().filter(|id| !active.iter().any(|job| job.game_id == id.as_str())).copied().collect()
}

struct Model {
    hydrated: bool,
    active: bool,
    cards: Vec<(String, CardProps)>,
    queued: Vec<(String, QueuedProps)>,
    queue_count: String,
    updates: Vec<(String, UpdateProps)>,
    history: Vec<(String, HistoryProps)>,
}

impl Model {
    // Works out every card, queued row, update row and history row the page shows from the stores.
    fn of(stores: &Stores, now: f64, columns: u16) -> Model {
        let (games, icons) = (&stores.games, &stores.customization.game_icons);
        let icon = |game: &str| game.parse::<GameId>().ok().and_then(|id| icon_src_for(id, icons));
        let active: Vec<QueueJob> = stores.queue.jobs.iter().filter(|job| is_active_job(job)).cloned().collect();
        let (running, queued): (Vec<QueueJob>, Vec<QueueJob>) =
            active.iter().cloned().partition(|job| job.phase != "queued");
        let words = queue_words(&running, queued.len());
        let holder = current_job(&running).map(|job| game_name(&job.game_id));
        let cards = running.iter().map(|job| {
            let samples = stores.downloads.by_job.get(&job.id).filter(|samples| shows_graphs(samples)).cloned();
            let (kind, waiting_for) = (job.base_kind_or_kind().to_string(), holder.clone().filter(|_| job.parked));
            let props = CardProps { job: job.clone(), kind, waiting_for, icon: icon(&job.game_id), samples, columns };
            (job.id.clone(), props)
        });
        let queued_rows = queued.iter().enumerate().map(|(index, job)| {
            let note = if index == 0 { words.wait_note.clone() } else { t("downloads.queue.waitingToStart") };
            let (kind, start_hint, position) =
                (job.base_kind_or_kind().to_string(), words.start_hint.clone(), index + 1);
            let props = QueuedProps { job: job.clone(), kind, position, note, start_hint, icon: icon(&job.game_id) };
            (job.id.clone(), props)
        });
        let pending = if stores.queue.hydrated { pending_updates(&games.updates, &active) } else { Vec::new() };
        let updates = pending.iter().map(|id| {
            let props = UpdateProps { game: *id, running: games.running.contains(id), icon: icon(id.as_str()) };
            (id.as_str().to_string(), props)
        });
        let history = stores.downloads.history.iter().map(|entry| {
            let props = HistoryProps {
                entry: entry.clone(),
                active: active.iter().any(|job| job.game_id == entry.game_id),
                retry: offer_retry(entry),
                when: fmt_rel_time(entry.finished_at, now),
                icon: icon(&entry.game_id),
            };
            (entry.key.clone(), props)
        });
        Model {
            hydrated: stores.queue.hydrated,
            active: !active.is_empty(),
            cards: cards.collect(),
            queued: queued_rows.collect(),
            queue_count: words.count,
            updates: updates.collect(),
            history: history.collect(),
        }
    }
}

// ------------ Shared Pieces ------------
// Small builders and looks shared by every row, plus a game icon that swaps to the stock one when it fails.
// Icon buttons come and go with their props and fill brighter while held down.

// Adds a node with its content and style in one step.
fn put(scene: &mut Scene, parent: NodeId, content: Content, style: Style) -> NodeId {
    let node = scene.add(parent, content);
    scene.set_style(node, style);
    node
}

// Returns a centred row layout with the given gap between children.
fn across(gap: f32) -> Style {
    Style { align: Align::Center, gap: (gap, 0.0), ..flow() }
}

// Returns edges with only a top margin of the given size.
fn above(top: f32) -> Edges<Dim> {
    Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) }
}

// Lets a style shrink below its content so long text can be cut off.
fn shrinking(style: Style) -> Style {
    Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..style }
}

// Keeps a style from shrinking when its row runs out of room.
fn kept(style: Style) -> Style {
    Style { shrink: 0.0, ..style }
}

// Makes a one-line text that ends in an ellipsis when it does not fit.
fn line(text: &str, size: f32, weight: u16, color: Color) -> Content {
    let mut look = label(text, theme::sans(size, weight), color);
    look.trim = Trim::Ellipsis;
    Content::Text(look)
}

// Makes a small one-line status text, optionally with even-width digits.
fn status(text: &str, weight: u16, color: Color, tabular: bool) -> Content {
    let mut look = label(text, theme::sans(12.0, weight), color);
    (look.trim, look.tabular, look.line_height) = (Trim::Ellipsis, tabular, LineHeight::Times(1.3));
    Content::Text(look)
}

// Returns the growing, shrinkable column that holds a row's words.
fn words_style(top: f32) -> Style {
    shrinking(Style { direction: Direction::Column, grow: 1.0, margin: above(top), ..flow() })
}

// Plants a row's faint glass box with a hairline edge of the given strength.
fn row_frame(scene: &mut Scene, parent: NodeId, edge: f32, style: Style) -> NodeId {
    put(scene, parent, Content::Box(plate(white(0.03), Some((white(edge), false)), RADIUS_UI)), style)
}

// Returns the padded row layout with the given top and bottom padding.
fn row_style(y: f32) -> Style {
    Style { padding: Edges { top: y + 1.0, right: 17.0, bottom: y + 1.0, left: 17.0 }, ..across(12.0) }
}

struct GameIcon {
    holder: NodeId,
    image: Option<NodeId>,
    game: Option<GameId>,
    radius: f32,
    shown: Option<Source>,
    failed: Option<Source>,
}

impl GameIcon {
    // Plants a game's icon holder of the given size and shows the icon in it.
    fn plant(
        scene: &mut Scene,
        parent: NodeId,
        side: f32,
        look: BoxLook,
        game: &str,
        icon: Option<Source>,
    ) -> GameIcon {
        let radius = look.radius.tl;
        let holder =
            put(scene, parent, Content::Box(look), kept(Style { size: (Dim::Px(side), Dim::Px(side)), ..flow() }));
        let mut made = GameIcon { holder, image: None, game: game.parse().ok(), radius, shown: None, failed: None };
        made.set(scene, icon);
        made
    }

    // Shows the wanted icon, using the stock icon instead when that one already failed to load.
    fn set(&mut self, scene: &mut Scene, wanted: Option<Source>) {
        let wanted = match wanted {
            Some(source) if Some(&source) == self.failed.as_ref() => self.game.and_then(icon_fallback),
            other => other,
        };
        if wanted == self.shown {
            return;
        }
        let radius = Corners::all(self.radius);
        let look = wanted.clone().map(|source| Content::Image(ImageLook { radius, ..ImageLook::of(source) }));
        match (self.image.take(), look) {
            (Some(image), Some(look)) => {
                scene.set_content(image, look);
                self.image = Some(image);
            }
            (None, Some(look)) => {
                self.image =
                    Some(put(scene, self.holder, look, Style { size: (Dim::Pct(100.0), Dim::Pct(100.0)), ..flow() }));
            }
            (Some(image), None) => scene.remove(image),
            (None, None) => {}
        }
        self.shown = wanted;
    }

    // Swaps a picture that failed to load for the game's stock icon and tells whether it handled the event.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Event::Image { node, ok: false } = event else {
            return false;
        };
        if self.image != Some(*node) {
            return false;
        }
        self.failed = self.shown.clone();
        let wanted = self.shown.clone();
        if let Some(scene) = cx.scene() {
            self.set(scene, wanted);
        }
        true
    }
}

// Returns a plain box look with the given corner radius.
fn tile(radius: f32) -> BoxLook {
    BoxLook { radius: Corners::all(radius), ..BoxLook::default() }
}

struct SmallButton {
    node: NodeId,
    text: NodeId,
    drawn: Option<(String, String, bool)>,
}

impl SmallButton {
    // Plants a small bordered button with the given icon and an empty label.
    fn plant(scene: &mut Scene, parent: NodeId, shape: &'static [&'static str]) -> SmallButton {
        let look = |fill: f32| plate(white(fill), Some((white(0.1), false)), RADIUS_UI);
        let node = put(scene, parent, Content::Box(look(0.05)), kept(Style { padding: pad(11.0, 7.0), ..across(6.0) }));
        scene.set_states(node, lit(&look(0.05), look(0.1), None));
        plant_icon(scene, node, Icon { shape, size: 12.0, spin: false }, white(1.0));
        let text = put(scene, node, plain_text(), flow());
        SmallButton { node, text, drawn: None }
    }

    // Sets the button's words, accessible name and whether it is off, skipping unchanged values.
    fn set(&mut self, scene: &mut Scene, words: &str, name: &str, disabled: bool) {
        let drawn = (words.to_string(), name.to_string(), disabled);
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        scene.set_content(self.text, Content::Text(label(words, theme::sans(11.5, 500), white(1.0))));
        let input = pressable(Focus::Stop, disabled);
        scene.set_input(self.node, Input { disabled: false, inert: disabled, ..input });
        scene.set_access(self.node, Access::new(Role::Button, name));
        scene.set(self.node, Property::Opacity, if disabled { 0.4 } else { 1.0 });
        self.drawn = Some(drawn);
    }

    // Tells whether the button was pressed while it was on.
    fn pressed(&self, cx: &mut Cx, event: &Event) -> bool {
        self.drawn.as_ref().is_some_and(|(_, _, disabled)| !disabled) && activated(cx, self.node, event)
    }
}

// Builds the props of a row's icon button with the given label, icon and look.
fn button_props(label: String, shape: &'static [&'static str], look: IconLook) -> IconButtonProps {
    IconButtonProps { label, icon: Some(Icon { shape, size: 15.0, spin: false }), look, ..IconButtonProps::default() }
}

// Gives an icon button its brighter fill while held down, red for the cancel look.
fn pressing(cx: &mut Cx, button: &IconButton, look: IconLook) {
    let fill = if look == CANCEL_LOOK { CANCEL_PRESS } else { ICON_PRESS };
    let rest = plate(look.fill, None, look.radius);
    let press = Some(Content::Box(plate(fill, None, look.radius)));
    let states = States { press, ..lit(&rest, plate(look.hover_fill, None, look.radius), look.press_scale) };
    if let Some(scene) = cx.scene().filter(|scene| scene.states(button.node) != Some(&states)) {
        scene.set_states(button.node, states);
    }
}

// Plants, updates or removes the icon button in a slot, returning true only when it was newly planted.
fn place(cx: &mut Cx, parent: NodeId, slot: &mut Option<IconButton>, wanted: Option<IconButtonProps>) -> bool {
    match (slot.take(), wanted) {
        (Some(mut button), Some(props)) => {
            let look = props.look;
            button.set(cx, props);
            pressing(cx, &button, look);
            *slot = Some(button);
        }
        (None, Some(props)) => {
            let look = props.look;
            let button = IconButton::plant(cx, parent, props);
            pressing(cx, &button, look);
            *slot = Some(button);
            return true;
        }
        (Some(button), None) => button.remove(cx),
        (None, None) => {}
    }
    false
}

// Tells whether the icon button in the slot, if any, was pressed.
fn pressed(slot: &mut Option<IconButton>, cx: &mut Cx, event: &Event) -> bool {
    slot.as_mut().and_then(|button| button.event(cx, event)).is_some()
}

// Returns the cancel button's props when the job can be cancelled, else nothing.
fn cancel_props(job: &QueueJob, kind: &str) -> Option<IconButtonProps> {
    can_cancel_job(&with_kind(job, kind)).then(|| button_props(t("common.cancel"), X, CANCEL_LOOK))
}

// Removes a row's buttons and tooltips, then takes its node off the page.
fn gone(
    cx: &mut Cx,
    node: NodeId,
    buttons: impl IntoIterator<Item = IconButton>,
    hints: impl IntoIterator<Item = Hint>,
) {
    buttons.into_iter().for_each(|button| button.remove(cx));
    hints.into_iter().for_each(|hint| hint.remove(cx));
    if let Some(scene) = cx.scene() {
        scene.remove(node);
    }
}

// ------------ Lists ------------
// A keyed list of rows: rows that stay are redrawn, new ones planted and gone ones removed.
// On screen, new rows rise in, gone ones fade out and the rest glide to their places, otherwise they move at once.

trait Row: Sized {
    type Props;
    // Returns the style every row of this kind is laid out with, so a glide can be added to it.
    fn style() -> Style;
    // Plants a row with the given props, or nothing when the window has no scene.
    fn plant(cx: &mut Cx, parent: NodeId, props: Self::Props) -> Option<Self>;
    // Returns the row's outer node.
    fn node(&self) -> NodeId;
    // Redraws the row for new props, doing nothing when they have not changed.
    fn set(&mut self, cx: &mut Cx, props: Self::Props);
    // Handles the row's presses and failed pictures and tells whether it took the event.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool;
    // Takes the row and everything it planted off the page.
    fn remove(self, cx: &mut Cx);
}

// Plays a list motion on a node from its starting values to its targets.
fn play(scene: &mut Scene, node: NodeId, change: Change) {
    for (property, value) in change.from {
        scene.set(node, *property, *value);
    }
    for (property, value, timed) in change.to {
        scene.animate(node, &[(*property, *value)], *timed);
    }
}

// Tells whether the rows that stay keep their order with new ones only added at the end.
fn keeps_order(old: &[&str], wanted: &[&str]) -> bool {
    let kept: Vec<&&str> = old.iter().filter(|key| wanted.contains(key)).collect();
    let placed: Vec<&&str> = wanted.iter().filter(|key| old.contains(key)).collect();
    kept == placed && wanted.iter().skip(kept.len()).all(|key| !old.contains(key))
}

struct List<R: Row> {
    node: NodeId,
    rows: Vec<(String, R)>,
    leaving: Vec<(u32, R)>,
    gliding: bool,
}

impl<R: Row> List<R> {
    // Brings the rows in line with the wanted keys, planting, redrawing, removing and reordering as needed.
    fn sync(&mut self, cx: &mut Cx, wanted: Vec<(String, R::Props)>, animate: bool) {
        let old: Vec<String> = self.rows.iter().map(|(key, _)| key.clone()).collect();
        let keys: Vec<&str> = wanted.iter().map(|(key, _)| key.as_str()).collect();
        let moved = old.iter().map(String::as_str).ne(keys.iter().copied());
        let in_order = keeps_order(&old.iter().map(String::as_str).collect::<Vec<_>>(), &keys);
        let mut kept = Vec::new();
        for (key, row) in std::mem::take(&mut self.rows) {
            if keys.contains(&key.as_str()) {
                kept.push((key, row));
            } else {
                self.leave(cx, row, animate);
            }
        }
        for (key, props) in wanted {
            if let Some(at) = kept.iter().position(|(kept, _)| *kept == key) {
                let (key, mut row) = kept.remove(at);
                row.set(cx, props);
                self.rows.push((key, row));
            } else if let Some(row) = R::plant(cx, self.node, props) {
                if let (true, Some(scene)) = (animate, cx.scene()) {
                    play(scene, row.node(), list_in());
                }
                self.rows.push((key, row));
            }
        }
        if let (false, Some(scene)) = (in_order, cx.scene()) {
            self.rows.iter().for_each(|(_, row)| scene.reorder(row.node(), usize::MAX));
        }
        self.glide(cx, moved && animate);
    }

    // Turns the glide to new places on or off for every row, doing nothing when it is already off.
    fn glide(&mut self, cx: &mut Cx, on: bool) {
        if !on && !self.gliding {
            return;
        }
        self.gliding = on;
        let (Some(scene), glide) = (cx.scene(), on.then_some(Motion::Timed(LAYOUT))) else {
            return;
        };
        self.rows.iter().for_each(|(_, row)| scene.set_style(row.node(), Style { glide, ..R::style() }));
    }

    // Removes a gone row, or fades it out and keeps it until its timer ends when animating.
    fn leave(&mut self, cx: &mut Cx, row: R, animate: bool) {
        if !animate {
            return row.remove(cx);
        }
        let gone = list_out();
        if let Some(scene) = cx.scene() {
            scene.set_input(row.node(), Input { hit: Hit::None, ..Input::default() });
            play(scene, row.node(), gone);
        }
        let ms = gone.to.iter().map(|(_, _, timed)| u64::from(timed.ms)).max().unwrap_or(0);
        let timer = cx.timer(Duration::from_millis(ms));
        self.leaving.push((timer, row));
    }

    // Removes every row at once, including those still fading out.
    fn clear(&mut self, cx: &mut Cx) {
        let rows = std::mem::take(&mut self.rows).into_iter().map(|(_, row)| row);
        rows.chain(std::mem::take(&mut self.leaving).into_iter().map(|(_, row)| row)).for_each(|row| row.remove(cx));
        self.gliding = false;
    }

    // Finishes a faded row when its timer fires, else hands the event to rows until one takes it.
    fn event(&mut self, cx: &mut Cx, event: &Event, everyone: bool) -> bool {
        if let Some(at) = self.leaving.iter().position(|(timer, _)| matches!(event, Event::Timer(id) if id == timer)) {
            let (_, row) = self.leaving.remove(at);
            row.remove(cx);
            self.glide(cx, true);
            return true;
        }
        let mut took = false;
        for (_, row) in &mut self.rows {
            took |= row.event(cx, event);
            if took && !everyone {
                break;
            }
        }
        took
    }
}


// ------------ Sections ------------
// A block on the page: the running cards, or a titled block 32 px down with a count or Clear in its heading.
// It is taken off the page while hidden, and when it comes back its first rows show without rising in.

struct Head {
    title: NodeId,
    right: NodeId,
    clear: Option<NodeId>,
    words: Option<(String, String)>,
}

struct Section<R: Row> {
    slot: NodeId,
    titled: Option<bool>,
    gap: f32,
    shown: Option<(NodeId, Option<Head>, List<R>)>,
}

impl Head {
    // Plants a section heading with its title and either a count or a Clear button on the right.
    fn plant(scene: &mut Scene, parent: NodeId, clearable: bool) -> Head {
        let style =
            Style { justify: Align::Between, margin: Edges { bottom: Dim::Px(10.0), ..above(0.0) }, ..across(12.0) };
        let head = put(scene, parent, Content::Group, style);
        let title = put(scene, head, plain_text(), flow());
        let clear = clearable.then(|| {
            let rest = plate(white(0.0), None, RADIUS_UI);
            let button =
                put(scene, head, Content::Box(rest.clone()), kept(Style { padding: pad(9.0, 4.0), ..across(0.0) }));
            scene.set_input(button, pressable(Focus::Stop, false));
            scene.set_states(button, lit(&rest, plate(white(0.06), None, RADIUS_UI), None));
            button
        });
        let right = put(scene, clear.unwrap_or(head), plain_text(), kept(flow()));
        if clear.is_some() {
            scene.set(right, Property::Opacity, CLEAR_INK.opacity(false));
        }
        Head { title, right, clear, words: None }
    }

    // Writes the heading's title and right-hand words, skipping them when unchanged.
    fn write(&mut self, scene: &mut Scene, words: (String, String)) {
        if self.words.as_ref() == Some(&words) {
            return;
        }
        let mut heading = label(&words.0, theme::display(11.0, 600), white(0.55));
        (heading.upper, heading.tracking_em) = (true, 0.09);
        scene.set_content(self.title, Content::Text(heading));
        scene.set_access(self.title, Access::new(Role::Heading(2), &words.0));
        let (weight, color) = if self.clear.is_some() { (500, CLEAR_INK.drawn(false)) } else { (400, white(0.55)) };
        scene.set_content(self.right, Content::Text(label(&words.1, theme::sans(11.5, weight), color)));
        if let Some(clear) = self.clear {
            scene.set_access(clear, Access::new(Role::Button, &words.1));
        }
        self.words = Some(words);
    }
}

impl<R: Row> Section<R> {
    // Makes a section that is not on the page yet, with its heading kind and row gap.
    fn new(slot: NodeId, titled: Option<bool>, gap: f32) -> Section<R> {
        Section { slot, titled, gap, shown: None }
    }

    // Shows the section with its heading and rows, planting it when it comes back, or hides it.
    fn sync(
        &mut self,
        cx: &mut Cx,
        mounted: bool,
        words: (String, String),
        rows: Vec<(String, R::Props)>,
        animate: bool,
    ) {
        if !mounted {
            return self.hide(cx);
        }
        let fresh = self.shown.is_none();
        if let (true, Some(scene)) = (fresh, cx.scene()) {
            let margin = above(if self.titled.is_some() { 32.0 } else { 0.0 });
            let node = put(scene, self.slot, Content::Group, Style { direction: Direction::Column, margin, ..flow() });
            let head = self.titled.map(|clearable| Head::plant(scene, node, clearable));
            let column = Style { direction: Direction::Column, gap: (0.0, self.gap), ..flow() };
            let list = List {
                node: put(scene, node, Content::Group, column),
                rows: Vec::new(),
                leaving: Vec::new(),
                gliding: false,
            };
            self.shown = Some((node, head, list));
        }
        let Some((_, head, list)) = self.shown.as_mut() else {
            return;
        };
        if let (Some(head), Some(scene)) = (head.as_mut(), cx.scene()) {
            head.write(scene, words);
        }
        list.sync(cx, rows, animate && !fresh);
    }

    // Removes the section and all its rows from the page, safe to call when already hidden.
    fn hide(&mut self, cx: &mut Cx) {
        if let Some((node, _, mut list)) = self.shown.take() {
            list.clear(cx);
            if let Some(scene) = cx.scene() {
                scene.remove(node);
            }
        }
    }

    // Lights the Clear button on hover and tells whether it was pressed.
    fn cleared(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let head = self.shown.as_ref().and_then(|(_, head, _)| head.as_ref());
        let Some((clear, right)) = head.and_then(|head| head.clear.map(|clear| (clear, head.right))) else {
            return false;
        };
        if let (Event::Hover { node, on }, Some(scene)) = (event, cx.scene()) {
            if *node == clear {
                ink_to(scene, right, CLEAR_INK, *on);
            }
        }
        activated(cx, clear, event)
    }

    // Hands the event to the section's rows and tells whether one took it.
    fn event(&mut self, cx: &mut Cx, event: &Event, everyone: bool) -> bool {
        self.shown.as_mut().is_some_and(|(_, _, list)| list.event(cx, event, everyone))
    }
}

// ------------ The Page ------------
// The frame's title and subtitle, then four slots in order: the running jobs (or the empty note once the queue is
// known and holds nothing), the queue, the updates and the history. A language or glass change draws it all again.

pub struct DownloadsPage {
    page: GlassPage,
    top: NodeId,
    empty: Option<NodeId>,
    running: Section<JobCard>,
    queue: Section<QueuedRow>,
    updates: Section<UpdateRow>,
    history: Section<HistoryRow>,
    columns: u16,
}

// Returns the store changes the Downloads page redraws for.
pub fn reads() -> Changed {
    let stores = Changed::QUEUE | Changed::DOWNLOADS | Changed::GAMES | Changed::CUSTOMIZATION;
    stores | Changed::NOW | Changed::LANGUAGE
}

// Returns the page frame's title and subtitle.
fn page_props() -> PageProps {
    PageProps { title: t("common.downloads"), subtitle: Some(t("downloads.page.subtitle")) }
}

// Plants the dashed note that says nothing is downloading.
fn plant_empty(scene: &mut Scene, parent: NodeId) -> NodeId {
    let look = plate(white(0.04), Some((white(0.15), true)), RADIUS_UI);
    let style = Style { justify: Align::Center, padding: pad(25.0, 41.0), ..across(12.0) };
    let node = put(scene, parent, Content::Box(look), style);
    let icon = plant_icon(scene, node, Icon { shape: PACKAGE_OPEN, size: 18.0, spin: false }, white(0.55));
    scene.set(icon, Property::Opacity, 0.7);
    put(
        scene,
        node,
        Content::Text(label(&t("downloads.page.empty"), theme::sans(14.0, 400), white(0.55))),
        shrinking(flow()),
    );
    node
}

impl DownloadsPage {
    // Plants the Downloads page with its four sections and draws it, failing when the window has no scene.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Result<DownloadsPage, String> {
        if cx.scene().is_none() {
            return Err("the window has no scene to plant the Downloads page in".to_string());
        }
        let page = GlassPage::plant(cx, parent, page_props());
        let scene = cx.scene().ok_or_else(|| "the window's scene went away while planting".to_string())?;
        scene.watch_size(page.node, true);
        let [top, queue, updates, history] =
            [(); 4].map(|_| put(scene, page.body, Content::Group, Style { direction: Direction::Column, ..flow() }));
        hooks::watch_now(cx.ui);
        let columns = columns_for(window::client(cx.ui, cx.window).w);
        let mut downloads = DownloadsPage {
            page,
            top,
            empty: None,
            running: Section::new(top, None, 12.0),
            queue: Section::new(queue, Some(false), 8.0),
            updates: Section::new(updates, Some(false), 8.0),
            history: Section::new(history, Some(true), 8.0),
            columns,
        };
        downloads.draw(cx, false);
        Ok(downloads)
    }

    // Redraws the page for store changes, starting over without animation when the language changes.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if changed.meets(Changed::LANGUAGE) {
            self.page.set(cx, page_props());
            self.clear(cx);
            self.draw(cx, false);
        } else if changed.meets(reads()) {
            self.draw(cx, true);
        }
    }

    // Handles resizes, Clear history and row events, letting focus and frame events reach every section.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if matches!(event, Event::Sized { node, .. } if *node == self.page.node) {
            let columns = columns_for(window::client(cx.ui, cx.window).w);
            if columns != self.columns {
                self.columns = columns;
                self.draw(cx, true);
            }
            return true;
        }
        if self.history.cleared(cx, event) {
            clear_history(cx);
            return true;
        }
        let everyone = matches!(event, Event::Focus { .. } | Event::Frame(_));
        let mut took = self.running.event(cx, event, everyone);
        if !took || everyone {
            took |= self.queue.event(cx, event, everyone);
        }
        if !took || everyone {
            took |= self.updates.event(cx, event, everyone);
        }
        if !took || everyone {
            took |= self.history.event(cx, event, everyone);
        }
        took
    }

    // Takes the page off the screen and stops watching the clock.
    pub fn remove(mut self, cx: &mut Cx) {
        self.clear(cx);
        hooks::unwatch_now(cx.ui);
        self.page.remove(cx);
    }

    // Works out the model and brings the empty note and all four sections up to date.
    fn draw(&mut self, cx: &mut Cx, animate: bool) {
        let now = hooks::now(cx.ui);
        let model = Model::of(cx.stores, now, self.columns);
        let empty = model.hydrated && !model.active;
        match (empty, self.empty.take(), cx.scene()) {
            (true, None, Some(scene)) => self.empty = Some(plant_empty(scene, self.top)),
            (false, Some(node), Some(scene)) => scene.remove(node),
            (_, kept, _) => self.empty = kept,
        }
        let none = (String::new(), String::new());
        self.running.sync(cx, model.hydrated && model.active, none, model.cards, animate);
        let (queued, updated, finished) =
            (!model.queued.is_empty(), !model.updates.is_empty(), !model.history.is_empty());
        let words = (t("downloads.queue.title"), model.queue_count);
        self.queue.sync(cx, queued, words, model.queued, animate);
        let words = (t("downloads.updates.title"), counted("downloads.updates.count", model.updates.len(), None));
        self.updates.sync(cx, updated, words, model.updates, false);
        let words = (t("downloads.history.title"), t("downloads.history.clear"));
        self.history.sync(cx, finished, words, model.history, animate);
    }

    // Removes the empty note and hides every section.
    fn clear(&mut self, cx: &mut Cx) {
        if let (Some(node), Some(scene)) = (self.empty.take(), cx.scene()) {
            scene.remove(node);
        }
        self.running.hide(cx);
        self.queue.hide(cx);
        self.updates.hide(cx);
        self.history.hide(cx);
    }
}

// ------------ Tests ------------
// The page's own rules (the queue's words, a card's status, outcomes, the offers and the model), in tests.rs beside
// this file.

#[cfg(test)]
mod tests;
