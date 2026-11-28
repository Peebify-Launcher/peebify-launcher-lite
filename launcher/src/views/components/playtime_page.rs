// ------------ Playtime Page ------------
// The Playtime tab: the summary rail beside every play session grouped by day (above them when the page is narrow),
// filtered to one game on demand, with earlier sessions paged in from the backend and single sessions removable.

mod sessions;

use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::image::{ImageLook, Source};
use peebify_ui::look::{Align, Content, Corners, Dim, Direction, Display, Edges, Position, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::window;
use peebify_ui::Color;

use sessions::{DayProps, DaySection, RowOut, RowProps};
use super::playtime_rail::{baseline, placeholder, share_of, summary_of, RailOut, RailProps, RailSlot, Summary};
use super::ui::tooltip::HintProps;
use super::ui::{activated, flow, ink_to, label, lit, pad, plain_text, plant_icon, plate, pressable, Icon, Ink};
use crate::views::app::Cx;
use crate::views::data::games::{game, GameId};
use crate::views::lib::custom_media::{icon_fallback, icon_src_for};
use crate::views::lib::format::{fmt_clock_time, fmt_hm, hour12};
use crate::views::lib::hooks;
use crate::views::lib::i18n::{self, t, tv, Arg};
use crate::views::lib::icons::X;
use crate::views::lib::ipc::{delete_playtime_session, get_older_sessions, get_playtime, GameStat, PlaytimeDashboard};
use crate::views::lib::ipc::SessionEntry;
use crate::views::lib::playtime::{end_day_offset, fmt_day_heading, fmt_time_range, group_sessions_by_day, range_cutoff};
use crate::views::lib::playtime::{session_end, today, GameFilter, GameTotal, PlaytimeRange, SessionDay, ShareSlice};
use crate::views::store::{playtime_store, session_ui_store, Changed};
use crate::views::theme::{self, white, PLAYTIME_WIDE, RADIUS_UI};

const GROUPS_COLLAPSED: usize = 6;
const GROUPS_STEP: usize = 8;
const TIME_SIZE: f32 = 12.5;
const SUP_SIZE: f32 = 9.5;
const OUTER: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };
const INNER: ScrollLook = ScrollLook { contain: false, ..OUTER };
const BIN_INK: Ink = Ink { rest: white(0.4), hover: white(1.0) };

// ------------ The Sessions Shown ------------
// The page's memory on the UI thread: older sessions paged in for one playtime epoch, loading and removing.
// A mount number drops replies meant for a page that has gone; a refresh keeps sessions that left the recent list.

#[derive(Clone, Debug, Default, PartialEq)]
struct Older {
    epoch: u32,
    sessions: Vec<SessionEntry>,
    has_more: bool,
    removed: Vec<String>,
}

#[derive(Default)]
struct Kept {
    mount: u64,
    older: Option<Older>,
    loading: bool,
    removing: Vec<String>,
}

// Returns the key that names one session: its game and start time.
fn session_key(session: &SessionEntry) -> String {
    format!("{}:{}", session.game_id, session.start)
}

// Returns the earliest start among the sessions, or infinity when there are none.
fn oldest_start(sessions: &[SessionEntry]) -> f64 {
    sessions.iter().map(|session| session.start).fold(f64::INFINITY, f64::min)
}

// Moves sessions that fell off the recent list on refresh into the older ones of the same epoch.
fn carry(older: &mut Option<Older>, epoch: u32, before: &[SessionEntry], now: &[SessionEntry]) {
    let Some(older) = older.as_mut().filter(|older| older.epoch == epoch) else {
        return;
    };
    let floor = oldest_start(now);
    let have: HashSet<String> = older.sessions.iter().map(session_key).collect();
    let fresh = |s: &&SessionEntry| !s.live && s.start < floor && !have.contains(&session_key(s));
    let carried: Vec<SessionEntry> = before.iter().filter(fresh).cloned().collect();
    if !carried.is_empty() {
        older.sessions = carried.into_iter().chain(older.sessions.drain(..)).collect();
    }
}

// Returns the recent sessions followed by older ones before them, skipping removed and repeated ones.
fn merged(recent: &[SessionEntry], older: Option<&Older>) -> Vec<SessionEntry> {
    let mut out = recent.to_vec();
    if let Some(older) = older {
        let floor = oldest_start(recent);
        let mut seen: HashSet<String> = older.removed.iter().cloned().collect();
        out.extend(older.sessions.iter().filter(|s| s.start < floor && seen.insert(session_key(s))).cloned());
    }
    out
}

// ------------ What The Page Shows ------------
// Everything worked out from the playtime data, the remembered range and game, and the older sessions.
// A picked game with no time falls back to every game, and the result says whether older sessions may still fit.

struct Derived {
    played: Vec<GameTotal>,
    filter: GameFilter,
    summary: Summary,
    share: Vec<ShareSlice>,
    sessions: Vec<SessionEntry>,
    oldest: f64,
    incomplete: bool,
    in_range: usize,
    groups: Vec<SessionDay>,
    range_minutes: f64,
}

// Returns the games with play time, longest first.
fn played_of(dashboard: &PlaytimeDashboard) -> Vec<GameTotal> {
    let total = |stat: &GameStat| {
        let id = stat.id.parse::<GameId>().ok().filter(|_| stat.minutes > 0.0)?;
        let (name, minutes, sessions) = (game(id).name.to_string(), stat.minutes, stat.sessions);
        Some(GameTotal { id, name, minutes, sessions, longest_session_minutes: stat.longest_session_minutes })
    };
    let mut played: Vec<GameTotal> = dashboard.games.iter().filter_map(total).collect();
    played.sort_by(|a, b| b.minutes.total_cmp(&a.minutes));
    played
}

// Returns the stored game filter, or every game when the picked one has no play time.
fn shown_filter(stored: GameFilter, played: &[GameTotal]) -> GameFilter {
    match stored {
        GameFilter::Game(id) if played.iter().any(|total| total.id == id) => stored,
        _ => GameFilter::All,
    }
}

// Tells whether a session's game passes the filter, with every game taking only known games.
fn takes(filter: GameFilter, id: &str) -> bool {
    match filter {
        GameFilter::All => id.parse::<GameId>().is_ok(),
        GameFilter::Game(only) => only.as_str() == id,
    }
}

// Works out everything the page shows from the data, the older sessions, the range and the filter.
fn derive(
    today: NaiveDate,
    data: &PlaytimeDashboard,
    epoch: u32,
    older: Option<&Older>,
    range: PlaytimeRange,
    stored: GameFilter,
) -> Derived {
    let played = played_of(data);
    let filter = shown_filter(stored, &played);
    let summary = summary_of(today, &data.daily, &played, filter);
    let share = share_of(today, &data.daily, &played, range);
    let older = older.filter(|older| older.epoch == epoch && data.sessions_truncated);
    let sessions = merged(&data.recent_sessions, older);
    let oldest = oldest_start(&sessions);
    let has_more = older.map_or(data.sessions_truncated, |older| older.has_more);
    let cutoff = range_cutoff(today, range);
    let incomplete = has_more && oldest.is_finite() && oldest >= cutoff;
    let in_range: Vec<SessionEntry> =
        sessions.iter().filter(|s| s.start >= cutoff && takes(filter, &s.game_id)).cloned().collect();
    let (groups, count) = (group_sessions_by_day(&in_range), in_range.len());
    let range_minutes = in_range.iter().map(|s| s.minutes).sum();
    Derived { played, filter, summary, share, sessions, oldest, incomplete, in_range: count, groups, range_minutes }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum More {
    Earlier,
    Less,
}

// Tells whether the button under the days shows earlier sessions, fewer, or nothing.
fn more_of(groups: usize, shown: usize, incomplete: bool) -> Option<More> {
    if groups > shown || incomplete {
        Some(More::Earlier)
    } else {
        (groups > GROUPS_COLLAPSED).then_some(More::Less)
    }
}

// ------------ Wording ------------
// The line under the title, the empty state's reason, a length under a minute, and the `+N` mark's lift: its
// baseline put on the time's, then raised half its own size, as the web's preflight lifts `sup` (top: -0.5em).

// Returns the line under the title counting the range's sessions and their time.
fn summary_line(range: PlaytimeRange, incomplete: bool, count: usize, minutes: f64) -> String {
    let key = match (range, incomplete) {
        (PlaytimeRange::All, true) => "playtime.summaryLine.latest",
        (PlaytimeRange::All, false) => "playtime.summaryLine.recorded",
        (_, true) => "playtime.summaryLine.latestInRange",
        (_, false) => "playtime.summaryLine.inRange",
    };
    let days = Arg::Number(f64::from(range.days()));
    tv(key, &[("count", Arg::Number(count as f64)), ("time", Arg::Text(fmt_hm(minutes))), ("days", days)])
}

// Returns the empty box's reason for the filter and range.
fn empty_line(filtered: bool, range: PlaytimeRange) -> String {
    match (filtered, range) {
        (true, _) => t("playtime.empty.filtered"),
        (false, PlaytimeRange::All) => t("playtime.empty.all"),
        (false, _) => tv("playtime.empty.range", &[("count", Arg::Number(f64::from(range.days())))]),
    }
}

// Returns a length as hours and minutes, or the under-a-minute words for less than one.
fn session_clock(minutes: f64) -> String {
    if minutes > 0.0 && minutes < 1.0 {
        t("playtime.lessThanMinute")
    } else {
        fmt_hm(minutes)
    }
}

// Returns how far the later-day mark sits above the time's baseline.
fn sup_offset() -> f32 {
    baseline(TIME_SIZE, 1.5) - baseline(SUP_SIZE, 1.5) - SUP_SIZE / 2.0
}

// ------------ Small Pieces ------------
// Nodes in the flow, words in a look, a game icon that falls back to the stock one when its file fails, and a
// hairline button whose label brightens on hover.

// Returns pixel edges from the four sides given.
fn edges(top: f32, right: f32, bottom: f32, left: f32) -> Edges<Dim> {
    Edges { top: Dim::Px(top), right: Dim::Px(right), bottom: Dim::Px(bottom), left: Dim::Px(left) }
}

// Plants an empty text node with the given style.
fn text_in(scene: &mut Scene, parent: NodeId, style: Style) -> NodeId {
    let node = scene.add(parent, plain_text());
    scene.set_style(node, style);
    node
}

// Adds a plain group node with the given style.
fn group(scene: &mut Scene, parent: NodeId, style: Style) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, style);
    node
}

// Returns a column style with the given gap and top margin.
fn column(gap: f32, top: f32) -> Style {
    Style { direction: Direction::Column, gap: (0.0, gap), margin: edges(top, 0.0, 0.0, 0.0), ..flow() }
}

// Returns a single line of text content in the given size, weight and color.
fn words(text: &str, size: f32, weight: u16, color: Color) -> Content {
    Content::Text(label(text, theme::sans(size, weight), color))
}

// Returns wrapping text in the given size, weight and colour, centred when asked.
fn wrapped(text: &str, size: f32, weight: u16, color: Color, centered: bool) -> Content {
    let mut look = label(text, theme::sans(size, weight), color);
    (look.wrap, look.centered) = (Some(100_000.0), centered);
    Content::Text(look)
}

// Returns tooltip props holding the given text.
fn tip(text: String) -> HintProps {
    HintProps { tip: Some(text), ..HintProps::default() }
}

struct Picture {
    node: NodeId,
    radius: f32,
    shown: Option<Source>,
    failed: Option<Source>,
}

// Returns a game picture with rounded corners, or a faint box when there is none.
fn picture_of(source: &Option<Source>, radius: f32) -> Content {
    match source {
        Some(source) => Content::Image(ImageLook { radius: Corners::all(radius), ..ImageLook::of(source.clone()) }),
        None => Content::Box(plate(white(0.06), None, radius)),
    }
}

impl Picture {
    // Plants a square game picture of the given side.
    fn plant(scene: &mut Scene, parent: NodeId, side: f32, radius: f32, source: Option<Source>) -> Picture {
        let node = scene.add(parent, picture_of(&source, radius));
        scene.set_style(node, Style { size: (Dim::Px(side), Dim::Px(side)), shrink: 0.0, ..flow() });
        Picture { node, radius, shown: source, failed: None }
    }

    // Shows the wanted picture, using the stock icon when that one already failed.
    fn show(&mut self, scene: &mut Scene, id: GameId, wanted: Option<Source>) {
        let wanted = if wanted.is_some() && wanted == self.failed { icon_fallback(id) } else { wanted };
        if wanted != self.shown && wanted.is_some() == self.shown.is_some() {
            scene.set_content(self.node, picture_of(&wanted, self.radius));
            self.shown = wanted;
        }
    }

    // Swaps a failed picture for the game's stock icon, telling whether the event was its own.
    fn event(&mut self, scene: &mut Scene, event: &Event, id: GameId) -> bool {
        let failed = matches!(event, Event::Image { node, ok: false } if *node == self.node);
        if failed {
            (self.failed, self.shown) = (self.shown.clone(), None);
            let fallback = icon_fallback(id);
            scene.set_content(self.node, picture_of(&fallback, self.radius));
            self.shown = fallback;
        }
        failed
    }
}

struct Lit {
    node: NodeId,
    text: NodeId,
    ink: Ink,
    hovered: bool,
    shown: String,
}

impl Lit {
    // Plants a hairline button whose fill brightens on hover.
    fn plant(scene: &mut Scene, parent: NodeId, fill: (f32, f32), border: f32, radius: f32, ink: Ink) -> Lit {
        let look = plate(white(fill.0), Some((white(border), false)), radius);
        let node = scene.add(parent, Content::Box(look.clone()));
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_states(node, lit(&look, plate(white(fill.1), Some((white(border), false)), radius), None));
        Lit { node, text: node, ink, hovered: false, shown: String::new() }
    }

    // Plants the button's label at its resting brightness.
    fn label(&mut self, scene: &mut Scene) {
        self.text = text_in(scene, self.node, flow());
        scene.set(self.text, Property::Opacity, self.ink.opacity(false));
    }

    // Writes the button's label when it changed and sets its spoken name.
    fn write(&mut self, scene: &mut Scene, text: &str, size: f32, name: &str) {
        if self.shown != text {
            scene.set_content(self.text, words(text, size, 500, self.ink.drawn(self.hovered)));
            self.shown = text.to_string();
        }
        scene.set_access(self.node, Access::new(Role::Button, name));
    }

    // Brightens the label on hover, telling whether the hover was this button's.
    fn hover(&mut self, scene: &mut Scene, event: &Event) -> bool {
        let Event::Hover { node, on } = event else {
            return false;
        };
        if *node == self.node {
            self.hovered = *on;
            ink_to(scene, self.text, self.ink, *on);
        }
        *node == self.node
    }
}

// ------------ Filter Chip ------------
// The pill beside the title while one game is picked: its icon, its name and a cross. A click shows every game again.

struct FilterChip {
    lit: Lit,
    picture: Picture,
    id: GameId,
}

impl FilterChip {
    // Plants the filter chip with the game's picture, name and cross.
    fn plant(cx: &mut Cx, parent: NodeId, total: &GameTotal, source: Option<Source>) -> Option<FilterChip> {
        let scene = cx.scene()?;
        let padding = Edges { top: 5.0, right: 10.0, bottom: 5.0, left: 6.0 };
        let style = Style { direction: Direction::Row, align: Align::Center, gap: (7.0, 0.0), padding, ..flow() };
        let ink = Ink { rest: white(0.75), hover: white(1.0) };
        let mut lit = Lit::plant(scene, parent, (0.06, 0.11), 0.15, 13.5, ink);
        scene.set_style(lit.node, style);
        let picture = Picture::plant(scene, lit.node, 17.0, 8.5, source);
        lit.label(scene);
        plant_icon(scene, lit.node, Icon { shape: X, size: 12.0, spin: false }, white(0.45));
        let mut chip = FilterChip { lit, picture, id: total.id };
        chip.set(cx, total, None);
        Some(chip)
    }

    // Updates the chip's picture, name and spoken label for the picked game.
    fn set(&mut self, cx: &mut Cx, total: &GameTotal, source: Option<Source>) {
        let Some(scene) = cx.scene() else {
            return;
        };
        if source.is_some() {
            self.picture.show(scene, total.id, source);
        }
        let name = tv("playtime.filter.showingOnly", &[("game", Arg::Text(total.name.clone()))]);
        self.lit.write(scene, &total.name, 12.0, &name);
        self.id = total.id;
    }

    // Returns true for a click that clears the filter, false for an event it only shaded.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<bool> {
        let id = self.id;
        let shaded = |scene: &mut Scene| self.lit.hover(scene, event) || self.picture.event(scene, event, id);
        if cx.scene().is_some_and(shaded) {
            return Some(false);
        }
        activated(cx, self.lit.node, event).then_some(true)
    }
}

// ------------ Following The Props ------------
// Days and rows keep the longest run of leading items whose key still matches (each set again) and plant the rest
// anew, so a refresh, showing more or fewer and a live session's ticking change only what moved.

// Keeps the leading items whose keys still match, sets them again and plants the rest anew.
fn follow<T, P>(
    cx: &mut Cx,
    parent: NodeId,
    items: &mut Vec<T>,
    wanted: Vec<P>,
    same: impl Fn(&T, &P) -> bool,
    plant: impl Fn(&mut Cx, NodeId, P) -> Option<T>,
    set: impl Fn(&mut T, &mut Cx, P),
    remove: impl Fn(T, &mut Cx),
) {
    let kept = items.iter().zip(&wanted).take_while(|(item, props)| same(item, props)).count();
    items.drain(kept..).collect::<Vec<_>>().into_iter().for_each(|gone| remove(gone, cx));
    for (at, props) in wanted.into_iter().enumerate() {
        match items.get_mut(at) {
            Some(item) => set(item, cx, props),
            None => items.extend(plant(cx, parent, props)),
        }
    }
}

// ------------ Loading, Empty And Layout ------------
// The pulsing blocks until playtime data first arrives, the box for a range with no session, and two layouts.
// Wide pages put a 326 px rail beside the sessions, each scrolling alone; narrow ones stack them in one scroll.

// Plants the pulsing blocks shown until the sessions first load.
fn sessions_skeleton(scene: &mut Scene, parent: NodeId) -> NodeId {
    let day = [(190.0, 13.0, 6.5, 0.07, 0.0), (0.0, 44.0, 10.0, 0.05, 10.0), (0.0, 44.0, 10.0, 0.05, 10.0)];
    let node = group(scene, parent, column(26.0, 0.0));
    for _ in 0..3 {
        placeholder(scene, node, &day);
    }
    node
}

// Plants the box shown when the range holds no session, with its reason.
fn empty_state(scene: &mut Scene, parent: NodeId, line: &str) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(white(0.03), Some((white(0.08), false)), RADIUS_UI)));
    let style = Style { direction: Direction::Column, padding: pad(25.0, 49.0), ..flow() };
    scene.set_style(node, style);
    let title = scene.add(node, wrapped(&t("playtime.empty.title"), 13.5, 500, white(0.7), true));
    scene.set_style(title, flow());
    let reason = scene.add(node, wrapped(line, 12.5, 400, white(0.55), true));
    scene.set_style(reason, Style { margin: edges(6.0, 0.0, 0.0, 0.0), ..flow() });
    node
}

// Returns the styles of the body, side, rail box and sessions for the wide or narrow layout.
fn layout(wide: bool) -> [Style; 4] {
    let column = Style { direction: Direction::Column, shrink: 0.0, ..flow() };
    let aside = Style { padding: Edges { top: 32.0, right: 32.0, bottom: 28.0, left: 32.0 }, ..column.clone() };
    let rail = Style { size: (Dim::Pct(100.0), Dim::Auto), ..column.clone() };
    let section = Style { min: (Dim::Px(0.0), Dim::Auto), ..column.clone() };
    if wide {
        let padding = Edges { top: 30.0, right: 36.0, bottom: 36.0, left: 36.0 };
        [
            Style { direction: Direction::Row, size: (Dim::Auto, Dim::Pct(100.0)), ..column },
            Style { size: (Dim::Px(326.0), Dim::Auto), ..aside },
            rail,
            Style { grow: 1.0, shrink: 1.0, basis: Dim::Px(0.0), padding, ..section },
        ]
    } else {
        let padding = Edges { top: 32.0, right: 32.0, bottom: 36.0, left: 32.0 };
        [column, aside, Style { max: (Dim::Px(420.0), Dim::Auto), ..rail }, Style { padding, ..section }]
    }
}

// ------------ The Page ------------
// Plants the frame once, then redraws from the stores on every change it reads.
// Rail picks and range changes go to the session store; showing more, older pages and removals are the page's own.

enum Sessions {
    None,
    Loading(NodeId),
    Empty(NodeId, String),
    Days(Vec<DaySection>),
}

enum Act {
    Pick(GameFilter),
    Range(PlaytimeRange),
    More(More),
    Remove(SessionEntry),
}

pub struct PlaytimePage {
    root: NodeId,
    frame: [NodeId; 4],
    title: NodeId,
    title_row: NodeId,
    line: NodeId,
    list: NodeId,
    rail: RailSlot,
    chip: Option<FilterChip>,
    sessions: Sessions,
    more: (Lit, More),
    wide: Option<bool>,
    mount: u64,
    shown: usize,
    scope: Option<(PlaytimeRange, GameFilter)>,
    recent: Vec<SessionEntry>,
}

// Returns the store changes the page redraws on.
pub fn reads() -> Changed {
    let stores = Changed::PLAYTIME | Changed::SESSION | Changed::CUSTOMIZATION | Changed::SETTINGS;
    stores | Changed::NOW | Changed::LANGUAGE
}

impl PlaytimePage {
    // Plants the page frame, starts watching the clock and live sessions, and draws it.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Result<PlaytimePage, String> {
        let width = window::client(cx.ui, cx.window).w - 60.0;
        let scene = cx.scene().ok_or_else(|| "the window has no scene".to_string())?;
        let filled = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
        let root = group(scene, parent, filled.clone());
        scene.set_input(root, Input { hit: Hit::Children, ..Input::default() });
        scene.watch_size(root, true);
        let outer = scene.add(root, Content::Scroll(OUTER));
        scene.set_style(outer, Style { direction: Direction::Column, ..filled });
        let body = scene.add(outer, Content::Group);
        let aside = scene.add(body, Content::Scroll(INNER));
        let rail_box = scene.add(aside, Content::Group);
        let section = scene.add(body, Content::Scroll(INNER));
        let content = group(scene, section, Style { shrink: 0.0, ..column(0.0, 0.0) });
        let (wrap, gap, margin) = (true, (20.0, 12.0), edges(0.0, 0.0, 24.0, 0.0));
        let row = Style { direction: Direction::Row, wrap, align: Align::End, gap, margin, ..flow() };
        let header = group(scene, content, Style { justify: Align::Between, ..row });
        let head = group(scene, header, Style { min: (Dim::Px(0.0), Dim::Auto), ..column(0.0, 0.0) });
        let row = Style { direction: Direction::Row, wrap, align: Align::Center, gap: (10.0, 10.0), ..flow() };
        let title_row = group(scene, head, row);
        let title = text_in(scene, title_row, flow());
        let line = text_in(scene, head, column(0.0, 6.0));
        let list = group(scene, content, column(26.0, 0.0));
        let ink = Ink { rest: white(0.6), hover: white(1.0) };
        let mut more = Lit::plant(scene, content, (0.03, 0.07), 0.09, RADIUS_UI, ink);
        more.label(scene);
        let kept = cx.ui.slot::<Kept>();
        *kept = Kept { mount: kept.mount + 1, ..Kept::default() };
        let (mount, recent) = (kept.mount, cx.stores.playtime.data.dashboard.recent_sessions.clone());
        let (rail, sessions, frame) = (RailSlot::Empty, Sessions::None, [body, aside, rail_box, section]);
        let (more, chip, wide, shown, scope) = ((more, More::Less), None, None, GROUPS_COLLAPSED, None);
        let mut page = PlaytimePage {
            root, frame, title, title_row, line, list, rail, chip, sessions, more, wide, mount, shown, scope, recent,
        };
        page.fit(cx, width);
        hooks::watch_now(cx.ui);
        playtime_store::watch_live(cx, true);
        page.render(cx);
        Ok(page)
    }

    // Keeps sessions that left the recent list when playtime changes, then redraws.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(reads()) {
            return;
        }
        if changed.meets(Changed::PLAYTIME) {
            let (epoch, recent) = (cx.stores.playtime.epoch, cx.stores.playtime.data.dashboard.recent_sessions.clone());
            carry(&mut cx.ui.slot::<Kept>().older, epoch, &self.recent, &recent);
            self.recent = recent;
        }
        self.render(cx);
    }

    // Handles resizes, rail, chip, button and session events, carrying out what they asked for.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Sized { node, rect } = event {
            if *node == self.root {
                self.fit(cx, rect.w);
                return true;
            }
        }
        let (mut took, mut act) = (false, None);
        match self.rail.event(cx, event) {
            Some(RailOut::Pick(filter)) => act = Some(Act::Pick(filter)),
            Some(RailOut::Range(range)) => act = Some(Act::Range(range)),
            Some(RailOut::Took) => took = true,
            None => {}
        }
        match self.chip.as_mut().and_then(|chip| chip.event(cx, event)) {
            Some(true) => act = act.or(Some(Act::Pick(GameFilter::All))),
            Some(false) => took = true,
            None => {}
        }
        let (more, kind) = (&mut self.more.0, self.more.1);
        if cx.scene().is_some_and(|scene| more.hover(scene, event)) {
            took = true;
        } else if !more.shown.is_empty() && activated(cx, more.node, event) {
            act = act.or(Some(Act::More(kind)));
        }
        if let Sessions::Days(days) = &mut self.sessions {
            for day in days {
                match day.event(cx, event) {
                    Some(RowOut::Took) => took = true,
                    Some(RowOut::Pick(filter)) => act = act.or(Some(Act::Pick(filter))),
                    Some(RowOut::Remove(session)) => act = act.or(Some(Act::Remove(session))),
                    None => {}
                }
            }
        }
        match act {
            Some(Act::Pick(filter)) => session_ui_store::set_playtime_game(cx.stores, filter),
            Some(Act::Range(range)) => session_ui_store::set_playtime_range(cx.stores, range),
            Some(Act::More(More::Earlier)) => self.show_earlier(cx),
            Some(Act::More(More::Less)) => {
                self.shown = GROUPS_COLLAPSED;
                self.render(cx);
            }
            Some(Act::Remove(session)) => self.remove_session(cx, session),
            None => return took,
        }
        true
    }

    // Drops pending replies, stops watching the clock and live sessions and removes the page.
    pub fn remove(mut self, cx: &mut Cx) {
        cx.ui.slot::<Kept>().mount += 1;
        hooks::unwatch_now(cx.ui);
        playtime_store::watch_live(cx, false);
        self.rail.clear(cx);
        self.clear_sessions(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.root);
        }
    }

    // Switches between the wide and narrow layouts when the width crosses the threshold.
    fn fit(&mut self, cx: &mut Cx, width: f32) {
        let wide = width >= PLAYTIME_WIDE;
        if self.wide != Some(wide) {
            self.wide = Some(wide);
            if let Some(scene) = cx.scene() {
                self.frame.into_iter().zip(layout(wide)).for_each(|(node, style)| scene.set_style(node, style));
            }
        }
    }

    // Works out what the page shows from the current stores.
    fn derived(&self, cx: &mut Cx) -> Derived {
        let (range, stored) = (cx.stores.session.playtime_range, cx.stores.session.playtime_game);
        let older = cx.ui.slot::<Kept>().older.clone();
        derive(today(), &cx.stores.playtime.data.dashboard, cx.stores.playtime.epoch, older.as_ref(), range, stored)
    }

    // Redraws the rail, header and sessions, collapsing the days when the range or filter changed.
    fn render(&mut self, cx: &mut Cx) {
        let range = cx.stores.session.playtime_range;
        let derived = self.derived(cx);
        if self.scope.is_some_and(|scope| scope != (range, derived.filter)) {
            self.shown = GROUPS_COLLAPSED;
        }
        self.scope = Some((range, derived.filter));
        let hydrated = cx.stores.playtime.hydrated;
        self.draw_rail(cx, hydrated, &derived, range);
        self.draw_header(cx, hydrated, &derived, range);
        self.draw_sessions(cx, hydrated, &derived, range);
        let more = hydrated.then(|| more_of(derived.groups.len(), self.shown, derived.incomplete)).flatten();
        let text = match (more, cx.ui.slot::<Kept>().loading) {
            (None, _) => String::new(),
            (Some(More::Less), _) => t("playtime.showLess"),
            (Some(More::Earlier), true) => t("playtime.loadingEarlier"),
            (Some(More::Earlier), false) => t("playtime.showEarlier"),
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        let (lit, display) = (&mut self.more.0, if more.is_some() { Display::Flex } else { Display::None });
        let (align, padding, margin) = (Align::Center, pad(0.0, 15.0), edges(22.0, 0.0, 0.0, 0.0));
        scene.set_style(lit.node, Style { display, align, justify: align, padding, margin, ..flow() });
        scene.set_input(lit.node, pressable(Focus::Stop, more.is_none()));
        lit.write(scene, &text, 13.0, &text);
        self.more.1 = more.unwrap_or(More::Less);
    }

    // Shows the rail with its game colours, or its placeholder until the data arrives.
    fn draw_rail(&mut self, cx: &mut Cx, hydrated: bool, derived: &Derived, range: PlaytimeRange) {
        let ids = derived.share.iter().map(|slice| slice.id.as_str().to_string());
        let ids = ids.chain(derived.summary.mini_days.iter().flat_map(|day| day.by_game.keys().cloned()));
        let customization = &cx.stores.customization;
        let colors: HashMap<String, Color> = ids.map(|id| (id.clone(), customization.game_color(&id))).collect();
        let (summary, share, language) = (derived.summary.clone(), derived.share.clone(), i18n::active_language());
        let props = RailProps { summary, share, filter: derived.filter, range, colors, language };
        self.rail.show(cx, self.frame[2], hydrated.then_some(props));
    }

    // Draws the title and line, and shows or removes the filter chip for the picked game.
    fn draw_header(&mut self, cx: &mut Cx, hydrated: bool, derived: &Derived, range: PlaytimeRange) {
        let line = match hydrated {
            true => summary_line(range, derived.incomplete, derived.in_range, derived.range_minutes),
            false => t("playtime.loadingHistory"),
        };
        if let Some(scene) = cx.scene() {
            let mut title = label(&t("playtime.sessionsTitle"), theme::display(24.0, 600), white(1.0));
            title.line_height = theme::LEADING_TIGHT;
            scene.set_content(self.title, Content::Text(title));
            scene.set_content(self.line, wrapped(&line, 13.0, 400, white(0.45), false));
        }
        let picked = derived.played.iter().find(|total| derived.filter == GameFilter::Game(total.id));
        let Some(total) = picked else {
            if let (Some(chip), Some(scene)) = (self.chip.take(), cx.scene()) {
                scene.remove(chip.lit.node);
            }
            return;
        };
        let source = icon_src_for(total.id, &cx.stores.customization.game_icons);
        match self.chip.as_mut() {
            Some(chip) => chip.set(cx, total, source),
            None => self.chip = FilterChip::plant(cx, self.title_row, total, source),
        }
    }

    // Returns the props of each shown day and its session rows.
    fn day_props(&self, cx: &mut Cx, derived: &Derived) -> Vec<DayProps> {
        let fmt = cx.stores.settings.time_format();
        let width = if hour12(fmt) { 156.0 } else { 120.0 };
        let (today, language, removing) = (today(), i18n::active_language(), cx.ui.slot::<Kept>().removing.clone());
        let row = |cx: &mut Cx, at: usize, session: &SessionEntry| {
            let id = session.game_id.parse::<GameId>().ok()?;
            let end = session_end(session);
            let time = match session.live {
                true => tv("playtime.session.toNow", &[("time", Arg::Text(fmt_clock_time(session.start, fmt)))]),
                false => fmt_time_range(session.start, end, fmt),
            };
            let (customization, picked) = (&cx.stores.customization, derived.filter == GameFilter::Game(id));
            Some(RowProps {
                key: format!("{}-{}-{at}-{}", session.game_id, session.start, session.local),
                session: session.clone(),
                game: id,
                picked,
                time,
                later: end_day_offset(session.start, end),
                width,
                color: customization.game_color(id.as_str()),
                icon: icon_src_for(id, &customization.game_icons),
                busy: removing.contains(&session_key(session)),
                language: language.clone(),
            })
        };
        let day = |cx: &mut Cx, group: &SessionDay| DayProps {
            key: group.key.clone(),
            heading: fmt_day_heading(today, group.date),
            count: group.items.len(),
            total: session_clock(group.minutes),
            rows: group.items.iter().enumerate().filter_map(|(at, session)| row(cx, at, session)).collect(),
        };
        derived.groups.iter().take(self.shown).map(|group| day(cx, group)).collect()
    }

    // Shows the loading blocks, the empty box, or the day sections changed only where they moved.
    fn draw_sessions(&mut self, cx: &mut Cx, hydrated: bool, derived: &Derived, range: PlaytimeRange) {
        if !hydrated || derived.groups.is_empty() {
            let line = empty_line(derived.filter != GameFilter::All, range);
            let current = match &self.sessions {
                Sessions::Loading(_) => !hydrated,
                Sessions::Empty(_, shown) => hydrated && *shown == line,
                _ => false,
            };
            if !current {
                self.clear_sessions(cx);
                if let Some(scene) = cx.scene() {
                    self.sessions = match hydrated {
                        true => Sessions::Empty(empty_state(scene, self.list, &line), line),
                        false => Sessions::Loading(sessions_skeleton(scene, self.list)),
                    };
                }
            }
            return;
        }
        let wanted = self.day_props(cx, derived);
        if !matches!(self.sessions, Sessions::Days(_)) {
            self.clear_sessions(cx);
            self.sessions = Sessions::Days(Vec::new());
        }
        if let Sessions::Days(days) = &mut self.sessions {
            let same = |day: &DaySection, wanted: &DayProps| day.props.as_ref().is_some_and(|it| it.key == wanted.key);
            follow(cx, self.list, days, wanted, same, DaySection::plant, DaySection::set, DaySection::remove);
        }
    }

    // Removes whatever the session list shows now.
    fn clear_sessions(&mut self, cx: &mut Cx) {
        match std::mem::replace(&mut self.sessions, Sessions::None) {
            Sessions::Days(days) => days.into_iter().for_each(|day| day.remove(cx)),
            Sessions::Loading(node) | Sessions::Empty(node, _) => {
                cx.scene().into_iter().for_each(|scene| scene.remove(node));
            }
            Sessions::None => {}
        }
    }

    // Shows more days, loading older sessions when the shown ones run out.
    fn show_earlier(&mut self, cx: &mut Cx) {
        let derived = self.derived(cx);
        self.shown += GROUPS_STEP;
        if derived.incomplete && derived.groups.len() <= self.shown {
            self.load_older(cx, &derived);
        }
        self.render(cx);
    }

    // Asks the backend for sessions before the oldest one, once at a time, ignoring stale replies.
    fn load_older(&mut self, cx: &mut Cx, derived: &Derived) {
        if cx.ui.slot::<Kept>().loading || !derived.oldest.is_finite() {
            return;
        }
        let (requested, mount) = (cx.stores.playtime.epoch, self.mount);
        let recent = cx.stores.playtime.data.dashboard.recent_sessions.len();
        let loaded: Vec<SessionEntry> = derived.sessions.iter().skip(recent).cloned().collect();
        cx.ui.slot::<Kept>().loading = true;
        get_older_sessions(cx, derived.oldest, move |cx, _, page| {
            let epoch = cx.stores.playtime.epoch;
            let kept = cx.ui.slot::<Kept>();
            if kept.mount != mount {
                return;
            }
            kept.loading = false;
            if let Some(page) = page.filter(|_| epoch == requested) {
                let removed = kept.older.take().filter(|older| older.epoch == requested).map(|older| older.removed);
                let (sessions, has_more) = (loaded.into_iter().chain(page.sessions).collect(), page.has_more);
                kept.older = Some(Older { epoch: requested, sessions, has_more, removed: removed.unwrap_or_default() });
            }
            cx.stores.changed.insert(Changed::PLAYTIME);
        });
    }

    // Marks the session busy and deletes it, then reloads the playtime data.
    fn remove_session(&mut self, cx: &mut Cx, session: SessionEntry) {
        let (key, mount) = (session_key(&session), self.mount);
        cx.ui.slot::<Kept>().removing.push(key.clone());
        delete_playtime_session(cx, &session.game_id, session.start, move |cx, _, ok| {
            if !ok {
                return settled(cx, mount, &key);
            }
            let kept = cx.ui.slot::<Kept>();
            if let Some(older) = kept.older.as_mut().filter(|_| kept.mount == mount) {
                older.removed.push(key.clone());
            }
            get_playtime(cx, move |cx, _, data| {
                cx.stores.playtime.apply(data, false);
                settled(cx, mount, &key);
            });
        });
        self.render(cx);
    }
}

// Clears a session's busy mark for the current page and asks for a redraw.
fn settled(cx: &mut Cx, mount: u64, key: &str) {
    let kept = cx.ui.slot::<Kept>();
    if kept.mount == mount {
        kept.removing.retain(|removing| removing != key);
    }
    cx.stores.changed.insert(Changed::PLAYTIME);
}

// ------------ Tests ------------
// The page's own rules (the filter's fallback, older sessions, the range, the button under the days, the wording and
// the layouts), in tests.rs beside this file.

#[cfg(test)]
mod tests;
