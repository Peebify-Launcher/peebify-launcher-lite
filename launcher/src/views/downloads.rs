// ------------ Downloads ------------
// The Downloads page and the live speed graphs on its active download card.

use std::time::Duration;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role, States};
use peebify_ui::image::{ImageLook, Source};
use peebify_ui::look::{
    Align, BoxLook, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Style,
};
use peebify_ui::motion::Timed;
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::{Run, Trim};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Motion;
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::{window, Color, Curve};

use crate::views::actions::{
    can_cancel_job, can_pause_job, can_retry_kind, current_job, is_active_job, is_patching, overall_percent,
    phase_label, request_cancel_job, retry_job, start_now_pauses, with_kind,
};
use crate::views::app::Cx;
use crate::views::assets::{
    icon_fallback, icon_src_for, list_in, list_out, Change, X, CHECK_CIRCLE_2, CHEVRONS_UP, DOWNLOAD, FAST_FORWARD,
    MINUS_CIRCLE, PACKAGE_OPEN, PAUSE, PLAY, ROTATE_CCW, X_CIRCLE,
};
use crate::views::data::{game_meta, GameId};
use crate::views::home::{staged_progress, BadgeProps, KindBadge, StageBars};
use crate::views::ipc::{
    download_enqueue, keep_going_while_playing, pause_job, prioritize_download, resume_job, QueueJob,
};
use crate::views::menus::{one_line, Hint, HintProps, IconButton, IconButtonProps, IconLook, OneLine, WRAPPED};
use crate::views::store::{
    clear_history, notif_icon_colors, Changed, HistoryEntry, HistoryPhase, NotifType, SpeedSamples, Stores,
    SPEED_WINDOW,
};
use crate::views::text::{fmt_bytes, fmt_eta, fmt_rel_time, fmt_speed, has, t, tv, Arg};
use crate::views::widgets::{
    activated, flow, ink_to, label, lit, pad, plain_box, plain_text, plant_icon, plate, pressable, GlassPage, Icon, Ink,
    PageProps,
};
use crate::views::{
    black, hairline, text, white, CLEAR, DANGER, DANGER_SOFT, DOWNLOADS_GRAPHS, JOB_CARD, JOB_ICON, RADIUS_SMALL,
    RADIUS_TILE, RADIUS_UI,
};

// ------------ Downloads Page ------------
// The Downloads tab: the jobs running now with their progress and speed graphs, the queue behind them, games with an
// update waiting, and the finished jobs. Pause, resume, cancel, start now, update and retry all live here.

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
const NETWORK_IDLE_BYTES: f64 = 1024.0;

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
    let waiting = job.paused || job.waiting_network || job.held_for_game;
    let idle = waiting || patching;
    let sizes = [("done", Arg::Text(fmt_bytes(job.downloaded))), ("total", Arg::Text(fmt_bytes(job.total)))];
    let network_idle = job.network_speed < NETWORK_IDLE_BYTES;
    let speed = if network_idle { job.disk_speed } else { job.network_speed };
    let resumes =
        if job.network_parked { "downloads.job.parkedOffline" } else { "downloads.job.resumesAutomatically" };
    let parts = [
        (job.total > 0.0 && !patching).then(|| tv("downloads.job.progress", &sizes)),
        (!waiting && (!patching || network_idle)).then(|| fmt_speed(speed)),
        (!idle && !eta.is_empty()).then(|| tv("downloads.job.timeLeft", &[("eta", Arg::Text(eta.clone()))])),
        (job.waiting_network && !job.paused).then(|| t(resumes)),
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
    Content::Text(line_look(text, size, weight, color))
}

// Returns the look of a one-line text that ends in an ellipsis when it does not fit.
fn line_look(text: &str, size: f32, weight: u16, color: Color) -> TextLook {
    one_line(text, super::sans(size, weight), color)
}

// Makes a small one-line status text, optionally with even-width digits.
fn status(text: &str, weight: u16, color: Color, tabular: bool) -> Content {
    Content::Text(status_look(text, weight, color, tabular))
}

// Returns the look of a small one-line status text, optionally with even-width digits.
fn status_look(text: &str, weight: u16, color: Color, tabular: bool) -> TextLook {
    let look = one_line(text, super::sans(12.0, weight), color);
    TextLook { tabular, line_height: LineHeight::Times(1.3), ..look }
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
        scene.set_content(self.text, Content::Text(label(words, super::sans(11.5, 500), white(1.0))));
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
        let mut heading = label(&words.0, super::display(11.0, 600), white(0.55));
        (heading.upper, heading.tracking_em) = (true, 0.09);
        scene.set_content(self.title, Content::Text(heading));
        scene.set_access(self.title, Access::new(Role::Heading(2), &words.0));
        let (weight, color) = if self.clear.is_some() { (500, CLEAR_INK.drawn(false)) } else { (400, white(0.55)) };
        scene.set_content(self.right, Content::Text(label(&words.1, super::sans(11.5, weight), color)));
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
        Content::Text(label(&t("downloads.page.empty"), super::sans(14.0, 400), white(0.55))),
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
        text::watch_now(cx.ui);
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
        text::unwatch_now(cx.ui);
        self.page.remove(cx);
    }

    // Works out the model and brings the empty note and all four sections up to date.
    fn draw(&mut self, cx: &mut Cx, animate: bool) {
        let now = text::now(cx.ui);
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

// ------------ Downloads Rows ------------
// The rows of the Downloads page's lists: a running job's card, a queued job, a game with an update waiting and a
// finished job.

// ------------ Job Card ------------
// A running job with its numbers, percent, buttons, staged bar and the speed graphs once there is data.
// The icon's soft drop sits on a frame under the box that draws its ring.

#[derive(Clone, Debug, PartialEq)]
struct CardProps {
    job: QueueJob,
    kind: String,
    waiting_for: Option<String>,
    icon: Option<Source>,
    samples: Option<SpeedSamples>,
    columns: u16,
}

struct JobCard {
    node: NodeId,
    icon: GameIcon,
    lines: [OneLine; 3],
    words: [NodeId; 2],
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
        let tone = if job.parked { white(0.55) } else { white(1.0) };
        let [name, phase, numbers] = &mut self.lines;
        name.set(cx, line_look(&game_name(&job.game_id), 14.5, 600, white(1.0)));
        phase.set(cx, status_look(&card_label(job, props.waiting_for.as_deref()), 500, tone, false));
        numbers.set(cx, status_look(&stats, 400, white(0.5), true));
        let numbers = numbers.node;
        if let Some(scene) = cx.scene() {
            let [dot, percent] = self.words;
            let display = if stats.is_empty() { Display::None } else { Display::Flex };
            scene.set_content(dot, status("·", 400, white(0.2), false));
            scene.set_style(dot, kept(Style { display, ..flow() }));
            scene.set_style(numbers, shrinking(Style { display, ..flow() }));
            let mut look = label(&percent_text(job, kind), super::sans(20.0, 600), white(1.0));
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
        let status = put(scene, column, Content::Group, Style { margin: above(3.0), ..across(6.0) });
        let tools = put(scene, head, Content::Group, kept(across(10.0)));
        let percent = put(scene, tools, plain_text(), flow());
        let name = OneLine::plant(cx, title, line_look("", 14.5, 600, white(1.0)));
        let phase = OneLine::plant(cx, status, status_look("", 500, white(1.0), false));
        let dot = cx.scene().map_or(status, |scene| scene.add(status, plain_text()));
        let numbers = OneLine::plant(cx, status, status_look("", 400, white(0.5), true));
        let badge = KindBadge::plant(cx, title, BadgeProps { kind: props.kind.clone(), compact: false });
        let bars = StageBars::plant(cx, node, staged_progress(&props.job, &props.kind));
        if let Some(scene) = cx.scene() {
            scene.set_style(
                bars.node,
                Style { direction: Direction::Row, gap: (4.0, 0.0), margin: above(14.0), ..flow() },
            );
        }
        let (lines, words, buttons) = ([name, phase, numbers], [dot, percent], Default::default());
        let mut card = JobCard { node, icon, lines, words, tools, buttons, badge, bars, graphs: None, props: None };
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
        if self.lines.iter_mut().fold(false, |took, line| line.event(cx, event) || took) {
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

    // Hides the cut words' tips and removes the card and its buttons from the page.
    fn remove(mut self, cx: &mut Cx) {
        self.lines.iter_mut().for_each(|line| line.hide(cx));
        gone(cx, self.node, self.buttons.into_iter().flatten(), None);
    }
}

// ------------ Queued Row ------------
// A job waiting its turn: its place in line, icon, name and kind, why it waits, start now (or move to front) and
// cancel.

#[derive(Clone, Debug, PartialEq)]
struct QueuedProps {
    job: QueueJob,
    kind: String,
    position: usize,
    note: String,
    start_hint: String,
    icon: Option<Source>,
}

struct QueuedRow {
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
            let mut spot = label(&props.position.to_string(), super::sans(11.0, 600), white(0.45));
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
struct UpdateProps {
    game: GameId,
    running: bool,
    icon: Option<Source>,
}

struct UpdateRow {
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
struct HistoryProps {
    entry: HistoryEntry,
    active: bool,
    retry: bool,
    when: String,
    icon: Option<Source>,
}

struct Offer {
    hint: Hint,
    button: SmallButton,
}

struct HistoryRow {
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
    let mut look = label(&text, super::sans(12.5, 400), white(1.0));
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
    put(scene, mark, Content::Text(label(&t(key), super::sans(11.5, 400), color)), flow());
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
            scene.set_content(self.when, Content::Text(label(&props.when, super::sans(11.5, 400), white(0.55))));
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

// ------------ Download Speed Graphs ------------
// The two live line graphs on the active download's card, each the last minute with its current and peak speed:
// what comes in over the network and what reaches the disk, each on its own scale since the disk is often faster.

const VIEW_W: f32 = 100.0;
const VIEW_H: f32 = 32.0;
const HEADROOM: f64 = 1.15;
const HEIGHT: f32 = 50.0;
const DOT: f32 = 5.0;
const KEY_DOT: f32 = 7.0;
const STROKE: f32 = 2.0;
const AREA_TOP: f32 = 0.32;
const NETWORK: Color = Color { r: 91, g: 192, b: 235, a: 1.0 };
const DISK: Color = Color { r: 163, g: 230, b: 53, a: 1.0 };

// ------------ The Curve ------------
// The graphs show once a job has two samples and any of them moved. Each graph scales to its peak plus 15 % (at
// least 1 B/s), and its samples sit right-aligned in the minute: x in percent of the width, y in the 32-high view.

// Tells whether the graphs show, which needs two samples and some speed above zero.
pub fn shows_graphs(samples: &SpeedSamples) -> bool {
    let moved = |list: &[f64]| list.iter().any(|value| *value > 0.0);
    samples.network.len() > 1 && (moved(&samples.network) || moved(&samples.disk))
}

// Returns two graph columns for a wide window and one when it is under the break.
pub fn columns_for(window_width: f32) -> u16 {
    if window_width < DOWNLOADS_GRAPHS {
        1
    } else {
        2
    }
}

// Returns the highest speed in the samples, or 0 when there are none.
fn peak(samples: &[f64]) -> f64 {
    samples.iter().fold(0.0, |most, value| most.max(*value))
}

// Places the samples right-aligned in the minute, scaled to their peak plus 15 percent headroom.
fn points(samples: &[f64]) -> Vec<(f32, f32)> {
    let scale = peak(samples).max(1.0) * HEADROOM;
    let (window, len) = (SPEED_WINDOW as f64, samples.len() as f64);
    let x = |index: usize| (window - len + index as f64) / (window - 1.0) * f64::from(VIEW_W);
    let y = |value: f64| f64::from(VIEW_H) - value.max(0.0) / scale * f64::from(VIEW_H);
    samples.iter().enumerate().map(|(index, value)| (x(index) as f32, y(*value) as f32)).collect()
}

// Returns where the newest sample's dot sits in percent of the graph, or nothing under two points.
fn end_dot(points: &[(f32, f32)]) -> Option<(f32, f32)> {
    let last = points.last().filter(|_| points.len() > 1)?;
    Some((last.0 / VIEW_W * 100.0, last.1 / VIEW_H * 100.0))
}

// Returns the current speed text and the peak text, with no peak while every sample is zero.
fn speeds(samples: &[f64]) -> (String, Option<String>) {
    let now = fmt_speed(samples.last().copied().unwrap_or(0.0));
    let now = if now.is_empty() { tv("format.kbps", &[("n", Arg::Number(0.0))]) } else { now };
    let most = peak(samples);
    (now, (most > 0.0).then(|| tv("downloads.speed.peak", &[("speed", Arg::Text(fmt_speed(most)))])))
}

// Returns the fill under the line, the graph's colour fading to clear downwards.
fn area(color: Color) -> Fill {
    Fill::Linear { angle: 180.0, stops: vec![(0.0, Color { a: AREA_TOP, ..color }), (1.0, Color { a: 0.0, ..color })] }
}

// Returns the line and its area for the samples, empty with fewer than two.
fn curve(samples: &[f64], color: Color) -> PathLook {
    let points = if samples.len() > 1 { points(samples) } else { Vec::new() };
    PathLook {
        shape: Shape::Line { points, area: Some(area(color)) },
        view: (VIEW_W, VIEW_H),
        stroke: Some((STROKE, color)),
        fill: None,
        round: true,
        fixed_stroke: true,
    }
}

// ------------ One Graph ------------
// A dark card: the coloured key dot and the label on the left, the current speed and the peak on the right, and
// under them the 50 px graph with a dot on its newest sample.

struct Graph {
    current: NodeId,
    peak: NodeId,
    path: NodeId,
    dot: NodeId,
    color: Color,
    drawn: Option<Vec<f64>>,
}

// Plants one graph card with its key dot, label, speed texts and an empty curve.
fn plant_graph(scene: &mut Scene, parent: NodeId, name: &str, color: Color) -> Graph {
    let card = scene.add(parent, Content::Box(plate(black(0.25), Some((white(0.07), false)), RADIUS_UI)));
    scene.set_style(card, Style { direction: Direction::Column, padding: pad(14.0, 10.0), ..flow() });
    let head = scene.add(card, Content::Group);
    let head_style = Style { align: Align::Baseline, justify: Align::Between, gap: (12.0, 12.0), ..flow() };
    scene.set_style(head, head_style);
    let key = scene.add(head, Content::Group);
    scene.set_style(key, Style { align: Align::Center, gap: (7.0, 0.0), ..flow() });
    let swatch = scene.add(key, Content::Box(plate(color, None, KEY_DOT / 2.0)));
    scene.set_style(swatch, Style { size: (Dim::Px(KEY_DOT), Dim::Px(KEY_DOT)), shrink: 0.0, ..flow() });
    let mut word = label(name, super::sans(10.5, 600), white(0.8));
    (word.upper, word.tracking_em) = (true, 0.09);
    let title = scene.add(key, Content::Text(word));
    scene.set_style(title, flow());
    let speeds = scene.add(head, Content::Group);
    scene.set_style(speeds, Style { align: Align::Baseline, gap: (9.0, 0.0), ..flow() });
    let current = scene.add(speeds, plain_text());
    let peak = scene.add(speeds, plain_text());
    scene.set_style(current, flow());
    let room = scene.add(card, Content::Group);
    let margin = Edges { top: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(room, Style { size: (Dim::Auto, Dim::Px(HEIGHT)), margin, ..flow() });
    let path = scene.add(room, Content::Path(curve(&[], color)));
    let filled = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
    scene.set_style(path, filled);
    scene.set_access(path, Access { hidden: true, ..Access::new(Role::Image, "") });
    let dot = scene.add(room, plain_box());
    for node in [path, dot] {
        scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    }
    Graph { current, peak, path, dot, color, drawn: None }
}

// Returns the style that centres the end dot on its point, or hides it when there is none.
fn dot_style(at: Option<(f32, f32)>) -> Style {
    let Some((x, y)) = at else {
        return Style { display: Display::None, ..Style::default() };
    };
    let inset = Edges { top: Dim::Pct(y), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Pct(x) };
    let margin =
        Edges { top: Dim::Px(-DOT / 2.0), right: Dim::Px(0.0), bottom: Dim::Px(0.0), left: Dim::Px(-DOT / 2.0) };
    Style { position: Position::Absolute, inset, margin, size: (Dim::Px(DOT), Dim::Px(DOT)), ..Style::default() }
}

impl Graph {
    // Redraws the speeds, curve and end dot for new samples, skipping samples it already drew.
    fn dress(&mut self, scene: &mut Scene, samples: &[f64]) {
        if self.drawn.as_deref() == Some(samples) {
            return;
        }
        let (now, most) = speeds(samples);
        let mut current = label(&now, super::sans(13.0, 600), white(1.0));
        current.tabular = true;
        scene.set_content(self.current, Content::Text(current));
        let mut peak = label(most.as_deref().unwrap_or_default(), super::sans(11.0, 400), white(0.4));
        peak.tabular = true;
        scene.set_content(self.peak, Content::Text(peak));
        let shown = if most.is_some() { flow() } else { Style { display: Display::None, ..flow() } };
        scene.set_style(self.peak, shown);
        let look = curve(samples, self.color);
        let at = match &look.shape {
            Shape::Line { points, .. } => end_dot(points),
            _ => None,
        };
        scene.set_content(self.path, Content::Path(look));
        scene.set_content(self.dot, Content::Box(plate(self.color, None, DOT / 2.0)));
        scene.set_style(self.dot, dot_style(at));
        self.drawn = Some(samples.to_vec());
    }
}

// ------------ The Pair ------------
// Network then disk, side by side, or stacked when the window is under 760 px.

pub struct SpeedGraphs {
    pub node: NodeId,
    network: Graph,
    disk: Graph,
    columns: u16,
}

// Returns the grid style for the given number of graph columns.
fn grid(columns: u16) -> Style {
    let margin = Edges { top: Dim::Px(16.0), ..Edges::all(Dim::Px(0.0)) };
    Style { display: Display::Grid, columns: Columns::Count(columns), gap: (12.0, 12.0), margin, ..flow() }
}

impl SpeedGraphs {
    // Plants the network and disk graphs under the parent, or returns nothing without a scene.
    pub fn plant(cx: &mut Cx, parent: NodeId, samples: &SpeedSamples, columns: u16) -> Option<SpeedGraphs> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, grid(columns));
        let network = plant_graph(scene, node, &t("downloads.speed.network"), NETWORK);
        let disk = plant_graph(scene, node, &t("downloads.speed.disk"), DISK);
        let mut graphs = SpeedGraphs { node, network, disk, columns };
        graphs.dress(scene, samples);
        Some(graphs)
    }

    // Updates the column count and redraws both graphs for the new samples.
    pub fn set(&mut self, cx: &mut Cx, samples: &SpeedSamples, columns: u16) {
        let Some(scene) = cx.scene() else {
            return;
        };
        if columns != self.columns {
            self.columns = columns;
            scene.set_style(self.node, grid(columns));
        }
        self.dress(scene, samples);
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Redraws the network graph and the disk graph from their samples.
    fn dress(&mut self, scene: &mut Scene, samples: &SpeedSamples) {
        self.network.dress(scene, &samples.network);
        self.disk.dress(scene, &samples.disk);
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Download Speed Graphs Tests ------------
    // When the graphs show, the column break, the scale with its headroom, right-aligned samples, the end dot and the
    // speed words.

    fn samples(network: &[f64], disk: &[f64]) -> SpeedSamples {
        SpeedSamples { network: network.to_vec(), disk: disk.to_vec() }
    }

    #[test]
    fn the_graphs_show_once_two_samples_exist_and_one_moved() {
        assert!(!shows_graphs(&samples(&[5.0], &[5.0])));
        assert!(!shows_graphs(&samples(&[0.0, 0.0], &[0.0, 0.0])));
        assert!(shows_graphs(&samples(&[0.0, 3.0], &[0.0, 0.0])));
        assert!(shows_graphs(&samples(&[0.0, 0.0], &[0.0, 1.0])));
        assert_eq!((columns_for(759.9), columns_for(760.0), columns_for(1400.0)), (1, 2, 2));
    }

    #[test]
    fn samples_sit_right_aligned_and_scale_to_the_peak_with_headroom() {
        let line = points(&[0.0, 50.0, 100.0]);
        let x = |index: f32| (57.0 + index) / 59.0 * 100.0;
        assert_eq!(line.len(), 3);
        for (index, (at, want)) in line.iter().zip([x(0.0), x(1.0), x(2.0)]).enumerate() {
            assert!((at.0 - want).abs() < 1e-4, "{index}: {}", at.0);
        }
        assert!((line[2].0 - 100.0).abs() < 1e-4);
        assert_eq!(line[0].1, 32.0);
        assert!((line[2].1 - (32.0 - 32.0 / 1.15)).abs() < 1e-4);
        assert!((line[1].1 - (32.0 - 16.0 / 1.15)).abs() < 1e-4);
        let full: Vec<f64> = (0..60).map(f64::from).collect();
        assert!(points(&full)[0].0.abs() < 1e-4);
        let quiet = points(&[0.0, 0.5, -3.0]);
        assert!((quiet[1].1 - (32.0 - 0.5 / 1.15 * 32.0)).abs() < 1e-4);
        assert_eq!(quiet[2].1, 32.0);
    }

    #[test]
    fn the_end_dot_marks_the_newest_sample_in_percent() {
        assert_eq!(end_dot(&[(10.0, 16.0)]), None);
        assert_eq!(end_dot(&[]), None);
        assert_eq!(end_dot(&[(10.0, 16.0), (100.0, 8.0)]), Some((100.0, 25.0)));
        assert_eq!(dot_style(None).display, Display::None);
        let style = dot_style(Some((50.0, 25.0)));
        assert_eq!(
            (style.inset.left, style.inset.top, style.margin.left),
            (Dim::Pct(50.0), Dim::Pct(25.0), Dim::Px(-2.5))
        );
        let look = curve(&[1.0], NETWORK);
        assert!(matches!(look.shape, Shape::Line { ref points, .. } if points.is_empty()));
        assert!(look.fixed_stroke && look.round && look.stroke == Some((2.0, NETWORK)));
    }

    #[test]
    fn the_words_give_the_current_speed_and_the_peak_once_there_is_one() {
        let zero = tv("format.kbps", &[("n", Arg::Number(0.0))]);
        assert_eq!(speeds(&[]), (zero.clone(), None));
        assert_eq!(speeds(&[0.0, 0.0]), (zero, None));
        let peak = tv("downloads.speed.peak", &[("speed", Arg::Text(fmt_speed(4_000_000.0)))]);
        assert_eq!(speeds(&[4_000_000.0, 2_000_000.0]), (fmt_speed(2_000_000.0), Some(peak)));
        assert_eq!(
            area(DISK),
            Fill::Linear {
                angle: 180.0,
                stops: vec![(0.0, Color { a: 0.32, ..DISK }), (1.0, Color { a: 0.0, ..DISK })]
            }
        );
    }
}

#[cfg(test)]
mod page_tests {
    use crate::views::store::SpeedSamples;

    use super::*;

    // ------------ Downloads Page Tests ------------
    // The queue's hint, note and count for each holder, a card's status words, outcomes and the retry offer, updates
    // already downloading left out, the list's order check, and the model the page draws from the stores.

    fn job(id: &str, game: &str, phase: &str, change: impl FnOnce(&mut QueueJob)) -> QueueJob {
        let (id, game_id, kind, phase) = (id.to_string(), game.to_string(), "update".to_string(), phase.to_string());
        let mut job = QueueJob { id, game_id, kind, phase, ..QueueJob::default() };
        change(&mut job);
        job
    }

    fn entry(phase: HistoryPhase, kind: &str, error: Option<&str>) -> HistoryEntry {
        let (key, game_id, error) = (format!("{kind}-1"), "zzz".to_string(), error.map(str::to_string));
        let kind = kind.to_string();
        HistoryEntry { key, game_id, kind, phase, error, message: None, finished_at: 0.0, freed_bytes: 0.0 }
    }

    #[test]
    fn the_queue_names_the_job_it_waits_behind() {
        let hsr = game_name("hsr");
        let words = queue_words(&[job("a", "hsr", "downloading", |_| {})], 2);
        assert_eq!(words.start_hint, named("downloads.queue.startNowPauses", &hsr));
        assert_eq!(words.wait_note, named("downloads.queue.startsAfter", &hsr));
        assert_eq!(words.count, counted("downloads.queue.countAfter", 2, Some(&hsr)));
        let words = queue_words(&[job("a", "hsr", "downloading", |j| j.paused = true)], 1);
        assert_eq!(words.start_hint, t("downloads.queue.startNow"));
        assert_eq!(words.wait_note, named("downloads.queue.holderPaused", &hsr));
        assert_eq!(words.count, counted("downloads.queue.countAfterPaused", 1, Some(&hsr)));
        let two = [job("a", "hsr", "extracting", |_| {}), job("b", "zzz", "downloading", |_| {})];
        let words = queue_words(&two, 3);
        assert_eq!(words.start_hint, t("downloads.queue.moveToFront"));
        assert_eq!(words.wait_note, t("downloads.queue.startsAfterAny"));
        assert_eq!(words.count, counted("downloads.queue.count", 3, None));
        let words = queue_words(&[], 1);
        assert_eq!(words.start_hint, t("downloads.queue.startNow"));
        assert_eq!(words.wait_note, t("downloads.queue.waitingToStart"));
        assert_eq!(counted("downloads.queue.count", 2, None), "2 waiting");
    }

    #[test]
    fn a_card_says_how_far_how_fast_and_why_it_waits() {
        let busy = job("a", "hsr", "downloading", |j| {
            (j.total, j.downloaded, j.network_speed, j.disk_speed, j.eta_secs) = (2e9, 5e8, 4e6, 9e6, 90.0);
        });
        let sizes = [("done", Arg::Text(fmt_bytes(5e8))), ("total", Arg::Text(fmt_bytes(2e9)))];
        let progress = tv("downloads.job.progress", &sizes);
        let left = tv("downloads.job.timeLeft", &[("eta", Arg::Text(fmt_eta(90.0)))]);
        assert_eq!(card_stats(&busy), format!("{progress} · {} · {left}", fmt_speed(4e6)));
        let disk = QueueJob { network_speed: 0.0, eta_secs: 0.0, total: 0.0, ..busy.clone() };
        assert_eq!(card_stats(&disk), fmt_speed(9e6));
        let waiting = QueueJob { waiting_network: true, ..busy.clone() };
        assert_eq!(card_stats(&waiting), format!("{progress} · {}", t("downloads.job.resumesAutomatically")));
        let parked_offline = QueueJob { network_parked: true, ..waiting.clone() };
        assert_eq!(card_stats(&parked_offline), format!("{progress} · {}", t("downloads.job.parkedOffline")));
        let held = QueueJob { held_for_game: true, ..busy.clone() };
        assert_eq!(card_stats(&held), format!("{progress} · {}", t("downloads.job.resumesAfterGame")));
        assert_eq!(card_stats(&QueueJob { held_for_game: true, paused: true, ..busy.clone() }), progress);
        let parked = QueueJob { parked: true, ..busy.clone() };
        assert_eq!(card_label(&parked, Some("Genshin")), named("downloads.job.waitingFor", "Genshin"));
        assert_eq!(card_label(&parked, None), phase_label(&parked));
        assert_eq!(card_label(&busy, Some("Genshin")), phase_label(&busy));
        let patching = QueueJob { phase: "patching".to_string(), network_speed: 0.0, eta_secs: 0.0, ..busy.clone() };
        assert_eq!(card_stats(&patching), fmt_speed(9e6));
        assert_eq!(card_stats(&QueueJob { disk_speed: 0.0, ..patching.clone() }), "");
        assert_eq!(card_stats(&QueueJob { network_speed: 4e6, ..patching.clone() }), "");
        let half = job("a", "hsr", "downloading", |j| (j.total, j.percent) = (10.0, 50.0));
        assert_eq!(percent_text(&half, "update"), "47%");
    }

    #[test]
    fn a_finished_job_names_its_outcome_and_offers_a_retry() {
        assert_eq!(outcome_text(&entry(HistoryPhase::Done, "install", None)), "installed");
        assert_eq!(outcome_text(&entry(HistoryPhase::Error, "uninstall", None)), "removal failed");
        assert_eq!(outcome_text(&entry(HistoryPhase::Done, "shaders", None)), t("downloads.outcome.finished"));
        let odd = [("kind", Arg::Text("shaders".to_string()))];
        let cancelled = outcome_text(&entry(HistoryPhase::Cancelled, "shaders", None));
        assert_eq!(cancelled, tv("downloads.outcome.otherCancelled", &odd));
        assert_eq!(
            outcome_text(&entry(HistoryPhase::Error, "shaders", None)),
            tv("downloads.outcome.otherFailed", &odd)
        );
        assert_eq!(outcome_text(&entry(HistoryPhase::Done, "cleanup", None)), "cleaned up");
        let failed = entry(HistoryPhase::Error, "cleanup", Some("Game path not set."));
        assert!(offer_retry(&failed) && offer_retry(&entry(HistoryPhase::Error, "repair", None)));
        assert!(!offer_retry(&entry(HistoryPhase::Error, "move", None)));
        assert!(!offer_retry(&entry(HistoryPhase::Cancelled, "install", None)));
        assert_eq!(detail_of(&failed), Some(("Game path not set.".to_string(), Color { a: 0.85, ..DANGER_SOFT })));
        assert_eq!(detail_of(&entry(HistoryPhase::Error, "install", Some(""))), None);
        let done = HistoryEntry { message: Some("Patched".to_string()), ..entry(HistoryPhase::Done, "update", None) };
        assert_eq!(detail_of(&done), Some(("Patched".to_string(), white(0.55))));
        let freed = format!("Freed {} of old files", fmt_bytes(4e9));
        let cleaned = HistoryEntry { freed_bytes: 4e9, ..done.clone() };
        assert_eq!(detail_of(&cleaned), Some((format!("Patched · {freed}"), white(0.55))));
        let quiet = HistoryEntry { freed_bytes: 4e9, ..entry(HistoryPhase::Done, "update", None) };
        assert_eq!(detail_of(&quiet), Some((freed, white(0.55))));
        assert_eq!(outcome_mark(HistoryPhase::Cancelled).2, "downloads.history.stopped");
        assert_eq!(outcome_mark(HistoryPhase::Done).1, Color { r: 0x6e, g: 0xe7, b: 0xb7, a: 1.0 });
        assert_eq!(outcome_mark(HistoryPhase::Error).1, DANGER_SOFT);
    }

    #[test]
    fn a_row_keeps_its_place_unless_the_order_changed() {
        assert!(keeps_order(&["a", "b"], &["a", "b", "c"]));
        assert!(keeps_order(&["a", "b", "c"], &["a", "c"]));
        assert!(keeps_order(&[], &["a", "b"]));
        assert!(!keeps_order(&["a", "b"], &["b", "a"]));
        assert!(!keeps_order(&["a", "b"], &["c", "a", "b"]));
        assert!(!keeps_order(&["a", "b"], &["a", "c", "b"]));
    }

    #[test]
    fn the_model_follows_the_queue_the_samples_and_the_history() {
        let mut stores = Stores::default();
        assert!(!Model::of(&stores, 0.0, 2).hydrated);
        stores.queue.hydrated = true;
        (stores.games.updates, stores.games.running) = (vec![GameId::Hsr, GameId::Zzz], vec![GameId::Zzz]);
        let model = Model::of(&stores, 0.0, 2);
        assert_eq!((model.active, model.updates.len()), (false, 2));
        assert!(model.updates[1].1.running && !model.updates[0].1.running);
        stores.queue.jobs = vec![
            job("a", "hsr", "downloading", |j| j.base_kind = Some("install".to_string())),
            job("b", "wuwa", "downloading", |j| j.parked = true),
            job("c", "genshin", "queued", |_| {}),
            job("d", "zzz", "queued", |_| {}),
            job("e", "zzz", "done", |_| {}),
        ];
        let moving = SpeedSamples { network: vec![0.0, 5.0], disk: vec![0.0, 1.0] };
        stores.downloads.by_job.insert("a".to_string(), moving.clone());
        stores.downloads.by_job.insert("b".to_string(), SpeedSamples { network: vec![0.0; 2], disk: vec![0.0; 2] });
        let model = Model::of(&stores, 0.0, 1);
        assert!(model.active && model.cards.iter().map(|(key, _)| key.as_str()).eq(["a", "b"]));
        let (first, second) = (&model.cards[0].1, &model.cards[1].1);
        assert_eq!((first.kind.as_str(), first.samples.as_ref(), first.columns), ("install", Some(&moving), 1));
        assert_eq!((first.waiting_for.clone(), second.samples.clone()), (None, None));
        assert_eq!(second.waiting_for, Some(game_name("hsr")));
        let notes: Vec<(usize, String)> =
            model.queued.iter().map(|(_, row)| (row.position, row.note.clone())).collect();
        assert_eq!(notes, [(1, t("downloads.queue.startsAfterAny")), (2, t("downloads.queue.waitingToStart"))]);
        assert_eq!(model.queue_count, counted("downloads.queue.count", 2, None));
        assert!(model.updates.is_empty());
        (stores.games.installed, stores.games.updates) = (vec![GameId::Zzz], vec![GameId::Hsr]);
        let failed = entry(HistoryPhase::Error, "cleanup", Some("Lost the connection to the download server."));
        stores.downloads.history = vec![failed];
        let model = Model::of(&stores, 120_000.0, 2);
        let row = &model.history[0].1;
        assert_eq!((row.active, row.retry), (true, true));
        assert_eq!(row.when, fmt_rel_time(0.0, 120_000.0));
        assert_eq!(pending_updates(&[GameId::Hsr, GameId::Nte], &stores.queue.jobs), [GameId::Nte]);
    }
}
