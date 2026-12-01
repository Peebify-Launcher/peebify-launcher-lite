// ------------ Playtime ------------
// The Playtime page and the summary rail beside its sessions.

use std::collections::{HashMap, HashSet};

use chrono::{Local, NaiveDate, TimeZone};
use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, LayerId, Role};
use peebify_ui::image::{ImageLook, Source};
use peebify_ui::layer::{self, Dismiss, Place};
use peebify_ui::look::{Align, Clip, Content, Corners, Dim, Direction, Display, Edges, Position, Style};
use peebify_ui::runs::{Run, Trim};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::text::LineHeight;
use peebify_ui::{input, window, Color, Rect};

use crate::views::actions::{
    build_mini_days, compute_streaks, end_day_offset, fmt_day_heading, fmt_day_tip, fmt_hours_short, fmt_time_range,
    group_sessions_by_day, pct_change, range_cutoff, range_total, session_end, today, totals_by_game, GameFilter,
    GameTotal, MiniDay, PlaytimeRange, SessionDay, ShareSlice, Streaks, MINI_DAYS,
};
use crate::views::app::Cx;
use crate::views::assets::{
    self, icon_fallback, icon_src_for, rescaling, X, CHEVRON_DOWN, CHEVRON_UP, FLAME, HOVER_MS, TOOLTIP_BUD, TRASH_2,
};
use crate::views::data::{game, game_meta, GameId};
use crate::views::ipc::{
    delete_playtime_session, get_older_sessions, get_playtime, DailyMap, GameStat, PlaytimeDashboard, SessionEntry,
};
use crate::views::menus::{bubble_look, bubble_style, Hint, HintProps};
use crate::views::store::Changed;
use crate::views::text::{self, fmt_clock_time, fmt_date, fmt_hm, fmt_number, hour12, t, tv, Arg, DateParts};
use crate::views::widgets::{
    activated, flow, glyph, ink_to, label, lit, pad, plain_text, plant_icon, plate, pressable, pulse, Icon, Ink,
    SegmentProps, SegmentedControl,
};
use crate::views::{
    black, pill, store, white, AMBER_400, EMERALD_400, PLAYTIME_WIDE, RADIUS_KEY, RADIUS_TILE, RADIUS_UI, ROSE_400,
    Z_TOOLTIP,
};

// ------------ Playtime Page ------------
// The Playtime tab: the summary rail beside every play session grouped by day (above them when the page is narrow),
// filtered to one game on demand, with earlier sessions paged in from the backend and single sessions removable.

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
    Content::Text(label(text, super::sans(size, weight), color))
}

// Returns wrapping text in the given size, weight and colour, centred when asked.
fn wrapped(text: &str, size: f32, weight: u16, color: Color, centered: bool) -> Content {
    let mut look = label(text, super::sans(size, weight), color);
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
        text::watch_now(cx.ui);
        store::watch_live(cx, true);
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
            Some(Act::Pick(filter)) => store::set_playtime_game(cx.stores, filter),
            Some(Act::Range(range)) => store::set_playtime_range(cx.stores, range),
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
        text::unwatch_now(cx.ui);
        store::watch_live(cx, false);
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
        let (summary, share, language) = (derived.summary.clone(), derived.share.clone(), text::active_language());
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
            let mut title = label(&t("playtime.sessionsTitle"), super::display(24.0, 600), white(1.0));
            title.line_height = super::LEADING_TIGHT;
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
        let (today, language, removing) = (today(), text::active_language(), cx.ui.slot::<Kept>().removing.clone());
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

// ------------ Playtime Sessions ------------
// The session list of the Playtime page: a day's section with its rows, and a local session's remove button.

// ------------ Remove Button ------------
// The bin at the end of a local session's row. It shows while the row is hovered or it has keyboard focus; a first
// click arms it into a white "Remove" pill, a second removes the session. Leaving it or moving focus away disarms it.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoveOut {
    Took,
    Confirm,
}

struct RemoveButton {
    hint: Hint,
    button: NodeId,
    inner: Option<NodeId>,
    armed: bool,
    busy: bool,
    focused: bool,
    keyboard: bool,
    hovered: bool,
    revealed: Option<bool>,
}

impl RemoveButton {
    // Plants the hidden bin button with its tooltip at the end of a local session's row.
    fn plant(cx: &mut Cx, parent: NodeId, busy: bool) -> Option<RemoveButton> {
        let mut hint = Hint::plant(cx, parent, HintProps::default());
        let scene = cx.scene()?;
        let margin = edges(0.0, 6.0, 0.0, 0.0);
        scene.set_style(hint.node, Style { align: Align::Center, margin, shrink: 0.0, ..flow() });
        let button = scene.add(hint.node, Content::Box(plate(white(0.0), None, RADIUS_KEY)));
        hint.focus_with(button);
        let (armed, focused, keyboard, hovered, revealed) = (false, false, false, false, None);
        let mut remove = RemoveButton { hint, button, inner: None, armed, busy, focused, keyboard, hovered, revealed };
        remove.dress(cx, false);
        Some(remove)
    }

    // Marks the button busy or free while its session is removed, disarming it once free.
    fn set_busy(&mut self, cx: &mut Cx, busy: bool, row_hovered: bool) {
        if busy != self.busy {
            (self.busy, self.armed) = (busy, self.armed && busy);
            self.dress(cx, row_hovered);
        }
    }

    // Draws the button as the bin icon or the armed white pill, disabled while busy.
    fn dress(&mut self, cx: &mut Cx, row_hovered: bool) {
        let label_text = if self.armed { t("playtime.session.removeConfirm") } else { t("playtime.session.remove") };
        self.hint.set(cx, tip(label_text.clone()));
        let Some(scene) = cx.scene() else {
            return;
        };
        if let Some(old) = self.inner.take() {
            scene.remove(old);
        }
        let (rest, hover, size, padding) = match self.armed {
            true => (white(1.0), white(1.0), (Dim::Auto, Dim::Px(28.0)), pad(9.0, 0.0)),
            false => (white(0.0), white(0.1), (Dim::Px(28.0), Dim::Px(28.0)), pad(0.0, 0.0)),
        };
        let (rest, hover) = (plate(rest, None, RADIUS_KEY), plate(hover, None, RADIUS_KEY));
        scene.set_content(self.button, Content::Box(rest.clone()));
        let (align, justify) = (Align::Center, Align::Center);
        scene.set_style(self.button, Style { size, padding, align, justify, shrink: 0.0, ..flow() });
        scene.set_states(self.button, lit(&rest, hover, None));
        let pressing = pressable(Focus::Stop, self.busy);
        let cursor = if self.busy { Cursor::Default } else { pressing.cursor };
        scene.set_input(self.button, Input { cursor, ..pressing });
        scene.set_access(self.button, Access::new(Role::Button, &label_text));
        let inner = if self.armed {
            scene.add(self.button, words(&t("common.remove"), 12.0, 600, black(1.0)))
        } else {
            let bin = Icon { shape: TRASH_2, size: 14.0, spin: false };
            let icon = plant_icon(scene, self.button, bin, BIN_INK.drawn(false));
            scene.set(icon, Property::Opacity, BIN_INK.opacity(self.hovered));
            icon
        };
        scene.set_style(inner, Style { shrink: 0.0, ..flow() });
        self.inner = Some(inner);
        self.reveal(scene, row_hovered);
    }

    // Fades the button in while the row is hovered, it is armed or it has keyboard focus.
    fn reveal(&mut self, scene: &mut Scene, row_hovered: bool) {
        let shown = row_hovered || self.armed || (self.focused && self.keyboard);
        let opacity = if shown { 1.0 } else { 0.0 };
        match self.revealed {
            Some(was) if was == shown => return,
            Some(_) => scene.animate(self.hint.node, &[(Property::Opacity, opacity)], assets::css(HOVER_MS)),
            None => scene.set(self.hint.node, Property::Opacity, opacity),
        }
        self.revealed = Some(shown);
    }

    // Turns an armed button back into the bin, unless its session is being removed.
    fn disarm(&mut self, cx: &mut Cx, row_hovered: bool) {
        if self.armed && !self.busy {
            self.armed = false;
            self.dress(cx, row_hovered);
        }
    }

    // Arms the button on a first press and confirms on a second, disarming when focus or the pointer leaves.
    fn event(&mut self, cx: &mut Cx, event: &Event, row_hovered: bool) -> Option<RemoveOut> {
        if let Event::Focus { node, keyboard } = event {
            let (was, ours) = (self.focused, *node == Some(self.button));
            (self.focused, self.keyboard) = (ours, ours && *keyboard);
            if was && !ours {
                self.disarm(cx, row_hovered);
            }
            if let Some(scene) = cx.scene() {
                self.reveal(scene, row_hovered);
            }
        }
        if self.hint.event(cx, event) {
            return Some(RemoveOut::Took);
        }
        if let Event::Hover { node, on } = event {
            if *node != self.button {
                return None;
            }
            self.hovered = *on;
            if !*on {
                self.disarm(cx, row_hovered);
            }
            if let (Some(icon), false, Some(scene)) = (self.inner, self.armed, cx.scene()) {
                ink_to(scene, icon, BIN_INK, *on);
            }
            return Some(RemoveOut::Took);
        }
        if self.busy || !(activated(cx, self.button, event) || activated(cx, self.hint.node, event)) {
            return None;
        }
        if self.armed {
            return Some(RemoveOut::Confirm);
        }
        self.armed = true;
        self.dress(cx, row_hovered);
        Some(RemoveOut::Took)
    }
}

// ------------ Session Row ------------
// One session: its time range with a later-day mark, the game's dot, icon and name, and its length.
// A click picks or clears its game as the filter; non-local sessions keep the remove button's room empty.

#[derive(Clone, Debug, PartialEq)]
struct RowProps {
    key: String,
    session: SessionEntry,
    game: GameId,
    picked: bool,
    time: String,
    later: i64,
    width: f32,
    color: Color,
    icon: Option<Source>,
    busy: bool,
    language: String,
}

enum RowOut {
    Took,
    Pick(GameFilter),
    Remove(SessionEntry),
}

struct SessionRow {
    node: NodeId,
    button: NodeId,
    nodes: [NodeId; 6],
    picture: Picture,
    remove: Option<RemoveButton>,
    hovered: bool,
    props: RowProps,
}

impl SessionRow {
    // Plants a session row with its time, dot, picture, name, length and remove button or empty room.
    fn plant(cx: &mut Cx, parent: NodeId, props: RowProps) -> Option<SessionRow> {
        let scene = cx.scene()?;
        let rest = plate(white(0.0), None, 10.0);
        let node = scene.add(parent, Content::Box(rest.clone()));
        let margin = edges(0.0, -10.0, 0.0, -10.0);
        scene.set_style(node, Style { direction: Direction::Row, align: Align::Center, margin, ..flow() });
        scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        scene.set_states(node, lit(&rest, plate(white(0.05), None, 10.0), None));
        let fill = Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() };
        let min = Style { shrink: 0.0, ..flow() };
        let button = scene.add(node, Content::Box(plate(white(0.0), None, 10.0)));
        let padding = Edges { top: 5.0, right: 8.0, bottom: 5.0, left: 10.0 };
        let row = Style { direction: Direction::Row, align: Align::Center, gap: (14.0, 0.0), padding, ..fill.clone() };
        scene.set_style(button, row);
        scene.set_input(button, pressable(Focus::Stop, false));
        let time_box = group(scene, button, min.clone());
        let time = text_in(scene, time_box, min.clone());
        let sup = text_in(scene, time_box, Style { margin: edges(0.0, 0.0, 0.0, 2.0), ..min.clone() });
        scene.set(sup, Property::OffsetY, sup_offset());
        let dot = scene.add(button, Content::Box(plate(props.color, None, 3.5)));
        scene.set_style(dot, Style { size: (Dim::Px(7.0), Dim::Px(7.0)), ..min.clone() });
        let picture = Picture::plant(scene, button, 34.0, RADIUS_UI, props.icon.clone());
        let (name, length) = (text_in(scene, button, fill), text_in(scene, button, min.clone()));
        let remove = match props.session.local {
            true => RemoveButton::plant(cx, node, props.busy),
            false => {
                let (size, margin) = ((Dim::Px(28.0), Dim::Auto), edges(0.0, 6.0, 0.0, 0.0));
                group(scene, node, Style { size, margin, ..min });
                None
            }
        };
        let nodes = [time_box, time, sup, dot, name, length];
        let mut row = SessionRow { node, button, nodes, picture, remove, hovered: false, props: props.clone() };
        row.dress(cx, props);
        Some(row)
    }

    // Redraws the row only when its props changed.
    fn set(&mut self, cx: &mut Cx, props: RowProps) {
        if self.props != props {
            self.dress(cx, props);
        }
    }

    // Draws the row's time, later-day mark, game, length and spoken label.
    fn dress(&mut self, cx: &mut Cx, props: RowProps) {
        let shown = game(props.game).name;
        if let Some(remove) = self.remove.as_mut() {
            remove.set_busy(cx, props.busy, self.hovered);
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let [time_box, time, sup, dot, name, length] = self.nodes;
        let (size, align) = ((Dim::Px(props.width), Dim::Auto), Align::Start);
        scene.set_style(time_box, Style { direction: Direction::Row, size, shrink: 0.0, align, ..flow() });
        let mut look = label(&props.time, super::sans(TIME_SIZE, 400), white(0.45));
        look.tabular = true;
        scene.set_content(time, Content::Text(look));
        let later = if props.session.live || props.later <= 0 { String::new() } else { format!("+{}", props.later) };
        scene.set_content(sup, words(&later, SUP_SIZE, 400, white(0.55)));
        scene.set_content(dot, Content::Box(plate(props.color, None, 3.5)));
        self.picture.show(scene, props.game, props.icon.clone());
        let mut look = label(shown, super::sans(13.5, 500), white(0.9));
        look.trim = Trim::Ellipsis;
        scene.set_content(name, Content::Text(look));
        let clock = session_clock(props.session.minutes);
        scene.set_content(length, words(&clock, 13.5, 600, white(1.0)));
        let spoken = format!("{}{later} {shown} {clock}", props.time);
        scene.set_access(self.button, Access { checked: Some(props.picked), ..Access::new(Role::Button, &spoken) });
        self.props = props;
    }

    // Tracks hover, reports a confirmed removal, and picks or clears the row's game as the filter.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RowOut> {
        let mut took = matches!(event, Event::Hover { node, .. } if *node == self.node);
        if let (Event::Hover { on, .. }, true) = (event, took) {
            self.hovered = *on;
            if let (Some(remove), Some(scene)) = (self.remove.as_mut(), cx.scene()) {
                remove.reveal(scene, *on);
            }
        }
        let hovered = self.hovered;
        match self.remove.as_mut().and_then(|remove| remove.event(cx, event, hovered)) {
            Some(RemoveOut::Confirm) => return Some(RowOut::Remove(self.props.session.clone())),
            Some(RemoveOut::Took) => took = true,
            None => {}
        }
        let id = self.props.game;
        if cx.scene().is_some_and(|scene| self.picture.event(scene, event, id)) {
            return Some(RowOut::Took);
        }
        if activated(cx, self.button, event) {
            return Some(RowOut::Pick(if self.props.picked { GameFilter::All } else { GameFilter::Game(id) }));
        }
        took.then_some(RowOut::Took)
    }

    // Removes the row and its remove button's tooltip from the scene.
    fn remove(self, cx: &mut Cx) {
        if let Some(remove) = self.remove {
            remove.hint.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Day Section ------------
// A day's heading, a hairline, its session count and its total (a hint says it counts sessions started that day),
// then its rows.

#[derive(Clone, Debug, PartialEq)]
struct DayProps {
    key: String,
    heading: String,
    count: usize,
    total: String,
    rows: Vec<RowProps>,
}

struct DaySection {
    node: NodeId,
    nodes: [NodeId; 4],
    hint: Hint,
    rows: Vec<SessionRow>,
    props: Option<DayProps>,
}

impl DaySection {
    // Plants a day section with its heading, hairline, count, total and rows.
    fn plant(cx: &mut Cx, parent: NodeId, props: DayProps) -> Option<DaySection> {
        let scene = cx.scene()?;
        let node = group(scene, parent, column(0.0, 0.0));
        let row = Style { direction: Direction::Row, align: Align::Center, gap: (14.0, 0.0), ..flow() };
        let head = group(scene, node, Style { margin: edges(0.0, 0.0, 4.0, 0.0), ..row });
        let heading = text_in(scene, head, Style { shrink: 0.0, ..flow() });
        let rule = scene.add(head, Content::Box(plate(white(0.08), None, 0.0)));
        let (size, min) = ((Dim::Auto, Dim::Px(1.0)), (Dim::Px(16.0), Dim::Auto));
        scene.set_style(rule, Style { size, min, grow: 1.0, ..flow() });
        let count = text_in(scene, head, Style { shrink: 0.0, ..flow() });
        let hint = Hint::plant(cx, head, tip(t("playtime.day.startedThisDay")));
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { align: Align::Center, shrink: 0.0, ..flow() });
        let total = text_in(scene, hint.node, flow());
        let list = group(scene, node, column(0.0, 0.0));
        let mut day = DaySection { node, nodes: [heading, count, total, list], hint, rows: Vec::new(), props: None };
        day.set(cx, props);
        Some(day)
    }

    // Redraws the day's heading, count and total and follows its rows, when the props changed.
    fn set(&mut self, cx: &mut Cx, props: DayProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        self.hint.set(cx, tip(t("playtime.day.startedThisDay")));
        let [heading, count, total, list] = self.nodes;
        if let Some(scene) = cx.scene() {
            scene.set_content(heading, Content::Text(label(&props.heading, super::display(13.5, 600), white(0.85))));
            let sessions = tv("playtime.day.sessions", &[("count", Arg::Number(props.count as f64))]);
            scene.set_content(count, words(&sessions, 11.5, 400, white(0.55)));
            scene.set_content(total, words(&props.total, 12.5, 500, white(0.55)));
        }
        let same = |row: &SessionRow, wanted: &RowProps| row.props.key == wanted.key;
        let rows = props.rows.clone();
        follow(cx, list, &mut self.rows, rows, same, SessionRow::plant, SessionRow::set, SessionRow::remove);
        self.props = Some(props);
    }

    // Passes the event to the day's hint and rows, returning the first row's real answer.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RowOut> {
        let mut took = self.hint.event(cx, event);
        for row in &mut self.rows {
            match row.event(cx, event) {
                Some(RowOut::Took) => took = true,
                Some(out) => return Some(out),
                None => {}
            }
        }
        took.then_some(RowOut::Took)
    }

    // Removes the day's rows, its hint and the section from the scene.
    fn remove(self, cx: &mut Cx) {
        self.rows.into_iter().for_each(|row| row.remove(cx));
        self.hint.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Playtime Rail ------------
// The Playtime page's summary rail: the big total and the month's change, four stat rows, the day-by-day bars of the
// last two weeks with the streak, the share of play with its list of games, and the range switch.

const BAR_AREA: f32 = 92.0;
const SEG_MIN: f32 = 3.0;
const SEG_GAP: f32 = 1.0;
const SHARE_HEIGHT: f32 = 9.0;
const WRAPS: f32 = 100_000.0;
const ASCENT: f32 = 1.079;
const DESCENT: f32 = 0.251;
const RANGES: [PlaytimeRange; 3] = [PlaytimeRange::Week, PlaytimeRange::Month, PlaytimeRange::All];
const NAME_INK: Ink = Ink { rest: white(0.7), hover: white(1.0) };

// ------------ Props ------------
// What the page hands the rail: totals, the range's share, the filter, the range, game colours and the language.
// The language is part of the props so a language change redraws the words.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub all_time: f64,
    pub sessions: f64,
    pub week: f64,
    pub month: f64,
    pub prev_month: f64,
    pub avg_session: f64,
    pub longest_session: f64,
    pub mini_days: Vec<MiniDay>,
    pub streaks: Streaks,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RailProps {
    pub summary: Summary,
    pub share: Vec<ShareSlice>,
    pub filter: GameFilter,
    pub range: PlaytimeRange,
    pub colors: HashMap<String, Color>,
    pub language: String,
}

impl RailProps {
    // Returns a game's chart colour, or a mid grey when it has none.
    fn color(&self, id: &str) -> Color {
        self.colors.get(id).copied().unwrap_or(white(0.5))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RailOut {
    Took,
    Pick(GameFilter),
    Range(PlaytimeRange),
}

// Returns the filter a slice click gives: its game, or every game when it was already picked.
fn toggled(filter: GameFilter, slice: &ShareSlice) -> GameFilter {
    if filter == GameFilter::Game(slice.id) {
        GameFilter::All
    } else {
        GameFilter::Game(slice.id)
    }
}

// Returns the switch value for a range.
fn range_value(range: PlaytimeRange) -> &'static str {
    match range {
        PlaytimeRange::Week => "Week",
        PlaytimeRange::Month => "Month",
        PlaytimeRange::All => "All",
    }
}

// Returns the range for a switch value, or none for an unknown one.
fn range_of(value: &str) -> Option<PlaytimeRange> {
    RANGES.into_iter().find(|range| range_value(*range) == value)
}

// ------------ The Numbers ------------
// The rail's figures for the filtered games (all-time minutes and sessions, this week and the last two 30-day spans,
// average and longest session, the bars and the streaks), and each played game's share of the range, largest first.

// Works out the rail's figures, bars and streaks for the filtered games.
pub fn summary_of(today: NaiveDate, daily: &DailyMap, played: &[GameTotal], filter: GameFilter) -> Summary {
    let chosen: Vec<&GameTotal> =
        played.iter().filter(|total| filter == GameFilter::All || filter == GameFilter::Game(total.id)).collect();
    let all_time: f64 = chosen.iter().map(|total| total.minutes).sum();
    let sessions: f64 = chosen.iter().map(|total| total.sessions).sum();
    Summary {
        all_time,
        sessions,
        week: range_total(today, daily, 7, filter, 0),
        month: range_total(today, daily, 30, filter, 0),
        prev_month: range_total(today, daily, 30, filter, 30),
        avg_session: if sessions > 0.0 { all_time / sessions } else { 0.0 },
        longest_session: chosen.iter().map(|total| total.longest_session_minutes).fold(0.0, f64::max),
        mini_days: build_mini_days(today, daily, MINI_DAYS, filter),
        streaks: compute_streaks(today, daily, filter),
    }
}

// Returns each played game's share of the range, largest first, leaving out games with no time in it.
pub fn share_of(today: NaiveDate, daily: &DailyMap, played: &[GameTotal], range: PlaytimeRange) -> Vec<ShareSlice> {
    let slice = |total: &GameTotal, minutes: f64| ShareSlice { id: total.id, name: total.name.clone(), minutes };
    if range.days() == 0 {
        return played.iter().map(|total| slice(total, total.minutes)).collect();
    }
    let by_game = totals_by_game(today, daily, range.days());
    let minutes = |total: &GameTotal| by_game.get(total.id.as_str()).copied().unwrap_or(0.0);
    let mut share: Vec<ShareSlice> =
        played.iter().map(|total| slice(total, minutes(total))).filter(|slice| slice.minutes > 0.0).collect();
    share.sort_by(|a, b| b.minutes.total_cmp(&a.minutes));
    share
}

// ------------ Text Lines ------------
// Where a line's baseline sits below its top, so texts of two sizes line up on their baselines.
// Uses Segoe UI's ascent and descent rounded to whole px with the half-leading floored, as the kit lays out a line.

// Returns how far below its top a line's baseline sits for the font size and line height.
pub fn baseline(size: f32, leading: f32) -> f32 {
    let (ascent, descent) = ((ASCENT * size).round(), (DESCENT * size).round());
    ((size * leading - ascent - descent) / 2.0).floor() + ascent
}

// Returns edges with only the given top margin.
fn spaced(top: f32) -> Edges<Dim> {
    Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) }
}

// Returns a small spaced capital heading for a rail section.
fn rail_label(text: &str) -> Content {
    let mut look = label(text, super::display(11.0, 600), white(0.55));
    (look.upper, look.tracking_em, look.wrap) = (true, 0.14, Some(WRAPS));
    Content::Text(look)
}

// Plants a row group with the given alignment, gap and top margin.
fn row(scene: &mut Scene, parent: NodeId, align: Align, gap: f32, top: f32) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { direction: Direction::Row, align, gap: (gap, 0.0), margin: spaced(top), ..flow() });
    node
}

// Returns the time of local noon on the date in milliseconds.
fn day_ms(date: NaiveDate) -> f64 {
    let noon = date.and_hms_opt(12, 0, 0).and_then(|at| Local.from_local_datetime(&at).earliest());
    noon.map_or(f64::NAN, |at| at.timestamp_millis() as f64)
}

// Sets or eases a node's opacity.
fn fade(scene: &mut Scene, node: NodeId, opacity: f32, animated: bool) {
    match animated {
        true => scene.animate(node, &[(Property::Opacity, opacity)], assets::css(HOVER_MS)),
        false => scene.set(node, Property::Opacity, opacity),
    }
}

// ------------ Chart Wording ------------
// A day's bar as a screen reader hears it and as its tooltip shows it, a slice's share as each tells it, and a bar's
// height: its share of the busiest day, at least 5 px and room for every segment's 3 px and 1 px gap.

// Returns a day's games with their minutes, largest first and by id on a tie.
fn ranked(day: &MiniDay) -> Vec<(String, f64)> {
    let mut rows: Vec<(String, f64)> = day.by_game.iter().map(|(id, min)| (id.clone(), *min)).collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows
}

// Returns a day's games that were played, largest first.
fn played_rows(day: &MiniDay) -> Vec<(String, f64)> {
    ranked(day).into_iter().filter(|(_, min)| *min > 0.0).collect()
}

// Returns a game's display name for its id.
fn name_of(id: &str) -> String {
    game_meta(Some(id)).name
}

// Returns what a screen reader hears for a day's bar: its date, total and games.
fn day_label(day: &MiniDay) -> String {
    let date = || ("date", Arg::Text(fmt_day_tip(day.date)));
    if day.minutes <= 0.0 {
        return tv("playtime.charts.dayNoPlaytime", &[date()]);
    }
    let time = || ("time", Arg::Text(fmt_hm(day.minutes)));
    match played_rows(day).as_slice() {
        [] => tv("playtime.charts.dayTotal", &[date(), time()]),
        [(id, _)] => tv("playtime.charts.daySingleGame", &[date(), time(), ("game", Arg::Text(name_of(id)))]),
        rows => {
            let each = |(id, min): &(String, f64)| {
                tv("playtime.charts.gameTime", &[("game", Arg::Text(name_of(id))), ("time", Arg::Text(fmt_hm(*min)))])
            };
            let games = rows.iter().map(each).collect::<Vec<_>>().join(", ");
            tv("playtime.charts.dayManyGames", &[date(), time(), ("games", Arg::Text(games))])
        }
    }
}

// Returns a tooltip row for one game with its colour, time and optional percent.
fn tip_line(id: &str, minutes: f64, color: Color, pct: Option<String>) -> TipLine {
    TipLine::Game { color, time: fmt_hm(minutes), name: name_of(id), pct }
}

// Returns a day's tooltip rows: its date and total, then each game.
fn day_tip(day: &MiniDay, props: &RailProps) -> Vec<TipLine> {
    let total = if day.minutes > 0.0 { fmt_hm(day.minutes) } else { t("playtime.charts.noPlaytime") };
    let head = TipLine::Day { date: fmt_day_tip(day.date), total };
    let rows = ranked(day).into_iter().map(|(id, min)| tip_line(&id, min, props.color(&id), None));
    std::iter::once(head).chain(rows).collect()
}

// Returns a slice's percent of the total, or zero when there is no time at all.
fn share_pct(slice: &ShareSlice, sum: f64) -> f64 {
    if sum <= 0.0 {
        0.0
    } else {
        slice.minutes / sum * 100.0
    }
}

// Returns what a screen reader hears for a slice: its game and rounded share.
fn slice_label(slice: &ShareSlice, pct: f64) -> String {
    tv("playtime.charts.share", &[("game", Arg::Text(slice.name.clone())), ("pct", Arg::Number(pct.round()))])
}

// Returns a slice's tooltip row with its time and rounded percent.
fn slice_tip(slice: &ShareSlice, pct: f64, color: Color) -> Vec<TipLine> {
    vec![tip_line(slice.id.as_str(), slice.minutes, color, Some(format!("{}%", pct.round())))]
}

// Returns a bar's height scaled to the busiest day, with room for every segment.
fn bar_height(day: &MiniDay, max: f64) -> f32 {
    let stack = played_rows(day).len() as f32;
    let needed = stack * SEG_MIN + (stack - 1.0).max(0.0) * SEG_GAP;
    let scaled = (day.minutes / max.max(1.0)) as f32 * BAR_AREA;
    needed.max(5.0).max(scaled).min(BAR_AREA).round()
}

// ------------ Mini Bars ------------
// One column per day, each a stacked bar of its games' minutes (largest at the bottom) or a thin line on a day with
// none; hovering a day dims the others to .45 and shows its times. Under them the first day's date and "Today".

#[derive(Clone, Debug, PartialEq)]
struct BarLook {
    height: f32,
    stack: Vec<(Color, f64)>,
}

struct DayBar {
    node: NodeId,
    inner: Option<NodeId>,
    look: Option<BarLook>,
}

struct MiniBars {
    node: NodeId,
    bars: Vec<DayBar>,
    first: NodeId,
    today: NodeId,
    tips: Vec<Vec<TipLine>>,
    hover: Option<usize>,
    tip: CursorTip,
}

impl MiniBars {
    // Plants the bar row and the axis under it with the first date and today.
    fn plant(scene: &mut Scene, parent: NodeId) -> MiniBars {
        let node = scene.add(parent, Content::Group);
        let (align, justify, size) = (Align::End, Align::Between, (Dim::Auto, Dim::Px(BAR_AREA)));
        let row = Style { direction: Direction::Row, align, justify, gap: (4.0, 0.0), size, ..flow() };
        scene.set_style(node, Style { margin: spaced(14.0), ..row });
        let axis = scene.add(parent, Content::Group);
        let row = Style { direction: Direction::Row, align: Align::Center, justify, margin: spaced(9.0), ..flow() };
        scene.set_style(axis, row);
        let (first, today) = (text_in(scene, axis, flow()), text_in(scene, axis, flow()));
        MiniBars { node, bars: Vec::new(), first, today, tips: Vec::new(), hover: None, tip: CursorTip::default() }
    }

    // Redraws the bars that changed, the axis dates and each day's tooltip rows.
    fn dress(&mut self, scene: &mut Scene, props: &RailProps) {
        let days = &props.summary.mini_days;
        let name = tv("playtime.charts.lastDays", &[("count", Arg::Number(days.len() as f64))]);
        scene.set_access(self.node, Access::new(Role::Group, &name));
        if days.len() != self.bars.len() {
            for bar in self.bars.drain(..) {
                scene.remove(bar.node);
            }
            for _ in days {
                let node = scene.add(self.node, Content::Group);
                let (size, min) = ((Dim::Auto, Dim::Pct(100.0)), (Dim::Px(0.0), Dim::Auto));
                let max = (Dim::Px(30.0), Dim::Auto);
                let style = Style { direction: Direction::Row, align: Align::End, size, min, max, ..flow() };
                scene.set_style(node, Style { grow: 1.0, basis: Dim::Px(0.0), ..style });
                scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
                self.bars.push(DayBar { node, inner: None, look: None });
            }
            self.hover = None;
        }
        let max = days.iter().map(|day| day.minutes).fold(1.0, f64::max);
        for (bar, day) in self.bars.iter_mut().zip(days) {
            scene.set_access(bar.node, Access::new(Role::Image, &day_label(day)));
            let stack = played_rows(day).into_iter().map(|(id, min)| (props.color(&id), min)).collect();
            let look = BarLook { height: bar_height(day, max), stack };
            if bar.look.as_ref() != Some(&look) {
                if let Some(old) = bar.inner.take() {
                    scene.remove(old);
                }
                bar.inner = Some(plant_bar(scene, bar.node, &look));
                bar.look = Some(look);
            }
        }
        let parts = DateParts { day: true, month: true, ..DateParts::default() };
        let first = days.first().map_or(String::new(), |day| fmt_date(day_ms(day.date), parts));
        scene.set_content(self.first, Content::Text(label(&first, super::sans(11.0, 400), white(0.55))));
        scene.set_content(self.today, Content::Text(label(&t("common.today"), super::sans(11.0, 400), white(0.55))));
        self.tips = days.iter().map(|day| day_tip(day, props)).collect();
        self.shade(scene, false);
    }

    // Dims every bar but the hovered one.
    fn shade(&self, scene: &mut Scene, animated: bool) {
        for (at, bar) in self.bars.iter().enumerate() {
            let stacked = bar.look.as_ref().is_some_and(|look| !look.stack.is_empty());
            let Some(inner) = bar.inner.filter(|_| stacked) else {
                continue;
            };
            let opacity = if self.hover.is_some_and(|hover| hover != at) { 0.45 } else { 1.0 };
            fade(scene, inner, opacity, animated);
        }
    }

    // Shows a hovered day's tooltip and dims the other bars, telling whether the event was its own.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let took = self.tip.event(cx, event);
        let Event::Hover { node, on } = event else {
            return took;
        };
        let Some(at) = self.bars.iter().position(|bar| bar.node == *node) else {
            return took;
        };
        match self.tips.get(at).filter(|_| *on).cloned() {
            Some(tip) => {
                self.hover = Some(at);
                self.tip.show(cx, *node, tip);
            }
            None => {
                self.hover = self.hover.filter(|hover| *hover != at);
                self.tip.hide(cx, *node);
            }
        }
        if let Some(scene) = cx.scene() {
            self.shade(scene, true);
        }
        true
    }
}

// Plants a day's stacked bar with its largest game at the bottom, or a thin line for a day with none.
fn plant_bar(scene: &mut Scene, parent: NodeId, look: &BarLook) -> NodeId {
    if look.stack.is_empty() {
        let line = scene.add(parent, Content::Box(plate(white(0.09), None, 1.0)));
        scene.set_style(line, Style { size: (Dim::Pct(100.0), Dim::Px(2.0)), ..flow() });
        return line;
    }
    let stack = scene.add(parent, Content::Group);
    let size = (Dim::Pct(100.0), Dim::Px(look.height));
    scene.set_style(stack, Style { direction: Direction::Column, gap: (0.0, SEG_GAP), size, ..flow() });
    scene.set_clip(stack, Clip::Rounded(Corners::all(3.0)));
    for (color, minutes) in look.stack.iter().rev() {
        let segment = scene.add(stack, Content::Box(plate(*color, None, 0.0)));
        let (size, min, basis) = ((Dim::Pct(100.0), Dim::Auto), (Dim::Auto, Dim::Px(SEG_MIN)), Dim::Px(0.0));
        scene.set_style(segment, Style { grow: *minutes as f32, shrink: 1.0, basis, size, min, ..flow() });
    }
    stack
}

// ------------ Share Of Play ------------
// A rounded bar split by each game's share of the range, then one row per game; both toggle the filter.
// They are planted again only when the share or a colour moves; a new pick eases the dimming and light instead.

struct Slice {
    node: NodeId,
    slice: ShareSlice,
    pct: f64,
    color: Color,
}

struct ShareRow {
    node: NodeId,
    light: NodeId,
    name: NodeId,
    slice: ShareSlice,
}

struct Share {
    bar: NodeId,
    list: NodeId,
    slices: Vec<Slice>,
    rows: Vec<ShareRow>,
    nothing: Option<NodeId>,
    drawn: Option<(Vec<ShareSlice>, Vec<Color>)>,
    filter: GameFilter,
    tip: CursorTip,
}

// Returns how lit a share row is when picked or hovered.
fn row_light(active: bool, hovered: bool) -> f32 {
    if active || hovered {
        0.05
    } else {
        0.0
    }
}

impl Share {
    // Plants the empty share bar and the list of games under it.
    fn plant(scene: &mut Scene, parent: NodeId) -> Share {
        let bar = scene.add(parent, Content::Box(plate(white(0.07), None, SHARE_HEIGHT / 2.0)));
        let size = (Dim::Pct(100.0), Dim::Px(SHARE_HEIGHT));
        scene.set_style(bar, Style { direction: Direction::Row, size, margin: spaced(14.0), ..flow() });
        scene.set_clip(bar, Clip::Rounded(pill(SHARE_HEIGHT)));
        let list = scene.add(parent, Content::Group);
        scene.set_style(list, Style { direction: Direction::Column, margin: spaced(14.0), ..flow() });
        let (slices, rows, nothing, drawn, filter) = (Vec::new(), Vec::new(), None, None, GameFilter::All);
        Share { bar, list, slices, rows, nothing, drawn, filter, tip: CursorTip::default() }
    }

    // Plants the slices and rows again when the share or colours moved, else only eases a new pick.
    fn dress(&mut self, cx: &mut Cx, props: &RailProps) {
        let colors: Vec<Color> = props.share.iter().map(|slice| props.color(slice.id.as_str())).collect();
        let drawn = (props.share.clone(), colors.clone());
        if self.drawn.as_ref() == Some(&drawn) {
            if self.filter != props.filter {
                self.filter = props.filter;
                if let Some(scene) = cx.scene() {
                    self.shade(scene, true);
                }
            }
            return;
        }
        self.tip.close(cx);
        let Some(scene) = cx.scene() else {
            return;
        };
        let gone = self.slices.drain(..).map(|slice| slice.node).chain(self.rows.drain(..).map(|row| row.node));
        for node in gone.chain(self.nothing.take()).collect::<Vec<_>>() {
            scene.remove(node);
        }
        let sum: f64 = props.share.iter().map(|slice| slice.minutes).sum();
        for (slice, color) in props.share.iter().zip(colors) {
            if sum > 0.0 {
                let pct = share_pct(slice, sum);
                let node = scene.add(self.bar, Content::Box(plate(color, None, 0.0)));
                let size = (Dim::Pct(pct as f32), Dim::Pct(100.0));
                scene.set_style(node, Style { size, min: (Dim::Px(3.0), Dim::Auto), ..flow() });
                scene.set_input(node, pressable(Focus::Stop, false));
                self.slices.push(Slice { node, slice: slice.clone(), pct, color });
            }
            self.rows.push(plant_share_row(scene, self.list, slice, color));
        }
        if props.share.is_empty() {
            let mut look = label(&t("playtime.summary.nothingInRange"), super::sans(12.5, 400), white(0.55));
            look.wrap = Some(WRAPS);
            let node = scene.add(self.list, Content::Text(look));
            let margin = Edges { top: Dim::Px(8.0), bottom: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
            scene.set_style(node, Style { margin, ..flow() });
            self.nothing = Some(node);
        }
        self.filter = props.filter;
        self.shade(scene, false);
        self.drawn = Some(drawn);
    }

    // Dims slices of other games while one is picked and lights the picked row and its name.
    fn shade(&self, scene: &mut Scene, animated: bool) {
        let picked = |slice: &ShareSlice| self.filter == GameFilter::Game(slice.id);
        for slice in &self.slices {
            let active = picked(&slice.slice);
            let access = Access::new(Role::Button, &slice_label(&slice.slice, slice.pct));
            scene.set_access(slice.node, Access { checked: Some(active), ..access });
            let dim = self.filter != GameFilter::All && !active;
            fade(scene, slice.node, if dim { 0.3 } else { 1.0 }, animated);
        }
        for row in &self.rows {
            let active = picked(&row.slice);
            let words = format!("{} {}", row.slice.name, fmt_hours_short(row.slice.minutes));
            scene.set_access(row.node, Access { checked: Some(active), ..Access::new(Role::Button, &words) });
            let light = row_light(active, scene.state(row.node).hovered);
            fade(scene, row.light, light, animated);
            match animated {
                true => ink_to(scene, row.name, NAME_INK, active),
                false => scene.set(row.name, Property::Opacity, NAME_INK.opacity(active)),
            }
        }
    }

    // Lights hovered rows, shows a slice's tooltip and reports a slice or row click as a filter pick.
    fn event(&mut self, cx: &mut Cx, event: &Event, filter: GameFilter) -> Option<RailOut> {
        let took = self.tip.event(cx, event);
        if let Event::Hover { node, on } = event {
            if let Some(row) = self.rows.iter().find(|row| row.node == *node) {
                let light = row_light(self.filter == GameFilter::Game(row.slice.id), *on);
                if let Some(scene) = cx.scene() {
                    fade(scene, row.light, light, true);
                }
                return Some(RailOut::Took);
            }
            let slice = self.slices.iter().find(|slice| slice.node == *node)?;
            match on {
                true => {
                    let tip = slice_tip(&slice.slice, slice.pct, slice.color);
                    self.tip.show(cx, *node, tip);
                }
                false => self.tip.hide(cx, *node),
            }
            return Some(RailOut::Took);
        }
        let slices = self.slices.iter().map(|slice| (slice.node, &slice.slice));
        let mut targets = slices.chain(self.rows.iter().map(|row| (row.node, &row.slice)));
        match targets.find(|(node, _)| activated(cx, *node, event)) {
            Some((_, slice)) => Some(RailOut::Pick(toggled(filter, slice))),
            None => took.then_some(RailOut::Took),
        }
    }
}

// Plants a share row with its light layer, colour dot, name and rounded hours.
fn plant_share_row(scene: &mut Scene, parent: NodeId, slice: &ShareSlice, color: Color) -> ShareRow {
    let node = scene.add(parent, Content::Box(plate(white(0.0), None, RADIUS_TILE)));
    let margin = Edges { right: Dim::Px(-8.0), left: Dim::Px(-8.0), ..Edges::all(Dim::Px(0.0)) };
    let style = Style { direction: Direction::Row, align: Align::Center, gap: (10.0, 0.0), margin, ..flow() };
    scene.set_style(node, Style { padding: pad(8.0, 7.0), ..style });
    scene.set_input(node, pressable(Focus::Stop, false));
    let light = scene.add(node, Content::Box(plate(white(1.0), None, RADIUS_TILE)));
    scene.set_style(light, Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() });
    let dot = scene.add(node, Content::Box(plate(color, None, 3.5)));
    scene.set_style(dot, Style { size: (Dim::Px(7.0), Dim::Px(7.0)), shrink: 0.0, ..flow() });
    let mut name = label(&slice.name, super::sans(13.0, 400), NAME_INK.drawn(false));
    name.trim = Trim::Ellipsis;
    let name = scene.add(node, Content::Text(name));
    scene.set_style(name, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let hours = fmt_hours_short(slice.minutes);
    let time = scene.add(node, Content::Text(label(&hours, super::sans(12.5, 500), white(0.45))));
    scene.set_style(time, Style { shrink: 0.0, ..flow() });
    ShareRow { node, light, name, slice: slice.clone() }
}

// ------------ The Rail ------------
// The rail's column in the web's order, between 20 px hairlines. Texts are rewritten on every change, the bars change
// one day at a time, and the range switch keeps its node so its highlight slides.

struct Header {
    title: NodeId,
    big: NodeId,
    unit: NodeId,
    delta: NodeId,
    chip: NodeId,
    arrow: Option<NodeId>,
    pct: NodeId,
    versus: NodeId,
}

pub struct SummaryRail {
    pub node: NodeId,
    header: Header,
    stats: Vec<(NodeId, NodeId)>,
    days_title: NodeId,
    bars: MiniBars,
    flame: NodeId,
    streak: NodeId,
    best: NodeId,
    share_title: NodeId,
    share: Share,
    range: SegmentedControl,
    props: Option<RailProps>,
}

// Plants a hairline between two rail sections.
fn divider(scene: &mut Scene, parent: NodeId) {
    let line = scene.add(parent, Content::Box(plate(white(0.08), None, 0.0)));
    let margin = Edges { top: Dim::Px(20.0), bottom: Dim::Px(20.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(line, Style { size: (Dim::Auto, Dim::Px(1.0)), margin, shrink: 0.0, ..flow() });
}

// Plants the rail's title, big number with its unit lined up on the baseline, and the month's change.
fn plant_header(scene: &mut Scene, parent: NodeId) -> Header {
    let title = text_in(scene, parent, flow());
    let (big_gap, unit_gap) = (56.0 - baseline(56.0, 1.0), 17.0 * 1.5 - baseline(17.0, 1.5));
    let number = scene.add(parent, Content::Group);
    let (padding, margin) = (Edges { bottom: unit_gap - big_gap, ..Edges::all(0.0) }, spaced(10.0));
    let style = Style { direction: Direction::Row, align: Align::End, gap: (10.0, 0.0), padding, margin, ..flow() };
    scene.set_style(number, style);
    let big = text_in(scene, number, Style { shrink: 0.0, ..flow() });
    let unit = text_in(scene, number, flow());
    scene.set(unit, Property::OffsetY, unit_gap - big_gap);
    let delta = scene.add(parent, Content::Group);
    let chip = row(scene, delta, Align::Center, 2.0, 0.0);
    let (pct, versus) = (text_in(scene, chip, flow()), text_in(scene, delta, flow()));
    Header { title, big, unit, delta, chip, arrow: None, pct, versus }
}

// Plants the four stat rows, each a name and a value.
fn plant_stats(scene: &mut Scene, parent: NodeId) -> Vec<(NodeId, NodeId)> {
    let column = scene.add(parent, Content::Group);
    scene.set_style(column, Style { direction: Direction::Column, ..flow() });
    let style = Style { direction: Direction::Row, align: Align::Center, justify: Align::Between, ..flow() };
    let style = Style { gap: (12.0, 0.0), padding: pad(0.0, 9.0), ..style };
    let mut stat = || {
        let line = scene.add(column, Content::Group);
        scene.set_style(line, style.clone());
        let name = text_in(scene, line, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        (name, text_in(scene, line, Style { shrink: 0.0, ..flow() }))
    };
    (0..4).map(|_| stat()).collect()
}

// Returns the big number and its unit: whole hours, or minutes when under an hour.
fn big_number(all_time: f64) -> (f64, String) {
    let hours = (all_time / 60.0).floor();
    if hours >= 1.0 {
        (hours, tv("playtime.summary.hours", &[("count", Arg::Number(hours))]))
    } else {
        let minutes = all_time.round();
        (minutes, tv("playtime.summary.minutes", &[("count", Arg::Number(minutes))]))
    }
}

// Sets a node's text in the given size, weight and colour.
fn text(scene: &mut Scene, node: NodeId, words: &str, size: f32, weight: u16, color: Color) {
    scene.set_content(node, Content::Text(label(words, super::sans(size, weight), color)));
}

impl SummaryRail {
    // Plants the whole rail column with its hairlines and range switch, then fills it.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: RailProps) -> Option<SummaryRail> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { direction: Direction::Column, ..flow() });
        let header = plant_header(scene, node);
        divider(scene, node);
        let stats = plant_stats(scene, node);
        divider(scene, node);
        let days_title = text_in(scene, node, flow());
        let bars = MiniBars::plant(scene, node);
        let streak_row = row(scene, node, Align::Center, 7.0, 14.0);
        let flame = plant_icon(scene, streak_row, Icon { shape: FLAME, size: 13.0, spin: false }, white(0.3));
        let words = row(scene, streak_row, Align::Start, 0.0, 0.0);
        let (streak, best) = (text_in(scene, words, flow()), text_in(scene, words, flow()));
        divider(scene, node);
        let share_title = text_in(scene, node, flow());
        let share = Share::plant(scene, node);
        divider(scene, node);
        let fit = row(scene, node, Align::Start, 0.0, 0.0);
        let range = SegmentedControl::plant(cx, fit, SegmentProps::default());
        let mut rail = SummaryRail {
            node, header, stats, days_title, bars, flame, streak, best, share_title, share, range, props: None,
        };
        rail.set(cx, props);
        Some(rail)
    }

    // Redraws the rail's range switch, share, texts and bars, doing nothing when the props are unchanged.
    pub fn set(&mut self, cx: &mut Cx, props: RailProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        let options = RANGES.iter().map(|range| (range_value(*range).to_string(), range.label())).collect();
        let (value, aria) = (range_value(props.range).to_string(), Some(t("playtime.rangeAria")));
        self.range.set(cx, SegmentProps { options, value, aria, ..SegmentProps::default() });
        self.share.dress(cx, &props);
        if let Some(scene) = cx.scene() {
            self.write(scene, &props);
            self.bars.dress(scene, &props);
        }
        self.props = Some(props);
    }

    // Reports a range pick, a filter pick or that the bars or share took the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RailOut> {
        let filter = self.props.as_ref().map_or(GameFilter::All, |props| props.filter);
        if let Some(value) = self.range.event(cx, event) {
            return range_of(&value).map(RailOut::Range);
        }
        let bars = self.bars.event(cx, event);
        match self.share.event(cx, event, filter) {
            Some(out) => Some(out),
            None => bars.then_some(RailOut::Took),
        }
    }

    // Closes both chart tooltips and removes the rail from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.bars.tip.close(cx);
        self.share.tip.close(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Writes every text of the rail: title, big number, change, stats, streak and headings.
    fn write(&mut self, scene: &mut Scene, props: &RailProps) {
        let (summary, header) = (&props.summary, &mut self.header);
        let title = match props.filter {
            GameFilter::All => t("common.allTime"),
            GameFilter::Game(id) => name_of(id.as_str()),
        };
        scene.set_content(header.title, rail_label(&title));
        let (big, unit) = big_number(summary.all_time);
        let mut number = label(&fmt_number(big, 0, 0), super::display(56.0, 700), white(1.0));
        (number.line_height, number.tracking_em) = (LineHeight::Times(1.0), -0.02);
        scene.set_content(header.big, Content::Text(number));
        text(scene, header.unit, &unit, 17.0, 500, white(0.45));
        let delta = pct_change(summary.month, summary.prev_month);
        let display = if delta.is_some() { Display::Flex } else { Display::None };
        let style = Style { direction: Direction::Row, align: Align::Center, gap: (6.0, 0.0), ..flow() };
        scene.set_style(header.delta, Style { display, margin: spaced(14.0), ..style });
        if let Some(delta) = delta {
            let (ink, shape) = if delta > 0.0 { (EMERALD_400, CHEVRON_UP) } else { (ROSE_400, CHEVRON_DOWN) };
            if let Some(old) = header.arrow.take() {
                scene.remove(old);
            }
            let arrow = plant_icon(scene, header.chip, Icon { shape, size: 14.0, spin: false }, ink);
            scene.reorder(arrow, 0);
            header.arrow = Some(arrow);
            text(scene, header.pct, &format!("{}%", fmt_number(delta.abs().min(999.0), 0, 0)), 12.5, 600, ink);
            text(scene, header.versus, &t("playtime.summary.vsLastMonth"), 12.5, 400, white(0.55));
        }
        let stats = [
            (t("common.thisWeek"), fmt_hm(summary.week)),
            (t("playtime.summary.averageSession"), fmt_hm(summary.avg_session)),
            (t("playtime.summary.longestSession"), fmt_hm(summary.longest_session)),
            (t("playtime.summary.sessionsLogged"), fmt_number(summary.sessions, 0, 0)),
        ];
        for ((name_node, value_node), (name, value)) in self.stats.iter().zip(stats) {
            let mut name = label(&name, super::sans(13.0, 400), white(0.45));
            name.trim = Trim::Ellipsis;
            scene.set_content(*name_node, Content::Text(name));
            text(scene, *value_node, &value, 13.0, 600, white(0.9));
        }
        let count = Arg::Number(summary.mini_days.len() as f64);
        scene.set_content(self.days_title, rail_label(&tv("playtime.summary.lastDays", &[("count", count)])));
        let Streaks { current, longest } = summary.streaks;
        scene.set_content(self.flame, Content::Path(glyph(FLAME, if current > 0 { AMBER_400 } else { white(0.3) })));
        let streak = tv("playtime.summary.streak", &[("count", Arg::Number(f64::from(current)))]);
        text(scene, self.streak, &streak, 12.0, 400, white(0.65));
        let best = tv("playtime.summary.best", &[("count", Arg::Number(f64::from(longest)))]);
        let best = if longest > 0 { format!(" {best}") } else { String::new() };
        text(scene, self.best, &best, 12.0, 400, white(0.55));
        scene.set_content(self.share_title, rail_label(&t("playtime.summary.shareOfPlay")));
    }
}

// ------------ The Rail's Place ------------
// What the rail's spot on the page shows: pulsing blocks shaped like the rail until the playtime data first
// arrives, then the rail. `placeholder` plants such a pulsing column of blocks (width 0 is the full width).

pub enum RailSlot {
    Empty,
    Loading(NodeId),
    Shown(SummaryRail),
}

// Plants a pulsing column of blocks, where a width of zero fills the row.
pub fn placeholder(scene: &mut Scene, parent: NodeId, blocks: &[(f32, f32, f32, f32, f32)]) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { direction: Direction::Column, ..flow() });
    scene.set_access(node, Access { hidden: true, ..Access::new(Role::Group, "") });
    for (width, height, radius, fill, top) in blocks {
        let block = scene.add(node, Content::Box(plate(white(*fill), None, *radius)));
        let width = if *width > 0.0 { Dim::Px(*width) } else { Dim::Auto };
        let size = (width, Dim::Px(*height));
        scene.set_style(block, Style { size, margin: spaced(*top), shrink: 0.0, ..flow() });
    }
    pulse(scene, node);
    node
}

impl RailSlot {
    // Shows the rail when props are given, else the pulsing placeholder shaped like it.
    pub fn show(&mut self, cx: &mut Cx, parent: NodeId, props: Option<RailProps>) {
        match (props, &mut *self) {
            (Some(props), RailSlot::Shown(rail)) => rail.set(cx, props),
            (Some(props), _) => {
                self.clear(cx);
                if let Some(rail) = SummaryRail::plant(cx, parent, props) {
                    *self = RailSlot::Shown(rail);
                }
            }
            (None, RailSlot::Loading(_)) => {}
            (None, _) => {
                self.clear(cx);
                let line = |top: f32| (0.0, 14.0, 7.0, 0.06, top);
                let mut blocks = vec![(70.0, 12.0, 6.0, 0.07, 0.0), (180.0, 46.0, 10.0, 0.07, 14.0), line(26.0)];
                blocks.extend([line(14.0), line(14.0), line(14.0), (0.0, 92.0, 9.0, 0.06, 30.0)]);
                blocks.extend([(0.0, 9.0, 4.5, 0.07, 30.0), line(18.0)]);
                blocks.extend([line(13.0), line(13.0), line(13.0), line(13.0)]);
                if let Some(scene) = cx.scene() {
                    *self = RailSlot::Loading(placeholder(scene, parent, &blocks));
                }
            }
        }
    }

    // Passes the event to the rail when it is shown.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RailOut> {
        match self {
            RailSlot::Shown(rail) => rail.event(cx, event),
            _ => None,
        }
    }

    // Removes whatever the rail's spot shows, leaving it empty.
    pub fn clear(&mut self, cx: &mut Cx) {
        match std::mem::replace(self, RailSlot::Empty) {
            RailSlot::Shown(rail) => rail.remove(cx),
            RailSlot::Loading(node) => cx.scene().into_iter().for_each(|scene| scene.remove(node)),
            RailSlot::Empty => {}
        }
    }
}

// ------------ Playtime Chart Tip ------------
// The charts' tooltip: the launcher's bubble at the pointer, its body a column of rows (a day's date and total, then
// each game's coloured dash, time and name, or one slice's game with its share).

const GAP: f32 = 12.0;
const EDGE: f32 = 8.0;
const BUD: f32 = 0.6;

// ------------ Tip Rows ------------
// A day's head line, its date dim and its total bold and white, and a game's line: a 10 by 2 px dash in its colour,
// the time in semibold, the name dim and, for a slice, the percent dimmer. Rows sit 3 px apart, a line's parts 7 px.

#[derive(Clone, Debug, PartialEq)]
enum TipLine {
    Day { date: String, total: String },
    Game { color: Color, time: String, name: String, pct: Option<String> },
}

impl TipLine {
    // Returns the row as a screen reader hears it.
    fn spoken(&self) -> String {
        match self {
            TipLine::Day { date, total } => format!("{date} · {total}"),
            TipLine::Game { time, name, pct: Some(pct), .. } => format!("{time} {name} {pct}"),
            TipLine::Game { time, name, pct: None, .. } => format!("{time} {name}"),
        }
    }
}

// Returns every row as spoken text, one row per line.
fn spoken(lines: &[TipLine]) -> String {
    lines.iter().map(TipLine::spoken).collect::<Vec<_>>().join("\n")
}

// Plants one non-shrinking piece of a tip row in the given weight and colour.
fn tip_words(scene: &mut Scene, parent: NodeId, text: &str, weight: u16, color: Color) {
    let node = scene.add(parent, Content::Text(label(text, super::sans(12.0, weight), color)));
    scene.set_style(node, Style { shrink: 0.0, ..flow() });
}

// Plants a tip row: a day's date with its bold total, or a game's dash, time, name and percent.
fn plant_line(scene: &mut Scene, parent: NodeId, line: &TipLine) {
    match line {
        TipLine::Day { date, total } => {
            let text = format!("{date} · {total}");
            let mut look = label(&text, super::sans(12.0, 500), white(0.6));
            let range = text.len() - total.len()..text.len();
            look.runs = vec![Run { range, weight: Some(600), color: Some(white(1.0)), ..Run::default() }];
            let node = scene.add(parent, Content::Text(look));
            scene.set_style(node, flow());
        }
        TipLine::Game { color, time, name, pct } => {
            let row = scene.add(parent, Content::Group);
            scene.set_style(row, Style { direction: Direction::Row, align: Align::Center, gap: (7.0, 0.0), ..flow() });
            let dash = scene.add(row, Content::Box(plate(*color, None, 1.0)));
            scene.set_style(dash, Style { size: (Dim::Px(10.0), Dim::Px(2.0)), shrink: 0.0, ..flow() });
            tip_words(scene, row, time, 600, white(1.0));
            tip_words(scene, row, name, 400, white(0.6));
            if let Some(pct) = pct {
                tip_words(scene, row, pct, 500, white(0.45));
            }
        }
    }
}

// ------------ The Bubble ------------
// A nearly opaque bubble in its own tooltip layer that never takes the pointer, one line per row.
// It opens hidden to be measured, then sits below and right of the pointer, flipping near the edge, and buds in.

// Returns the column style of the bubble's rows.
fn body_style() -> Style {
    Style { direction: Direction::Column, gap: (0.0, 3.0), ..flow() }
}

// Returns the point rounded down to whole pixels.
fn whole((x, y): (f32, f32)) -> (f32, f32) {
    (x.floor(), y.floor())
}

// Returns the small square around the pointer that the bubble keeps clear of.
fn around((x, y): (f32, f32)) -> Rect {
    Rect { x: x - GAP, y: y - GAP, w: 2.0 * GAP, h: 2.0 * GAP }
}

// Tells whether the point lies inside the rectangle, edges included.
fn inside(rect: Rect, (x, y): (f32, f32)) -> bool {
    x >= rect.x && x <= rect.x + rect.w && y >= rect.y && y <= rect.y + rect.h
}

struct Bubble {
    layer: LayerId,
    group: NodeId,
    bubble: NodeId,
    body: NodeId,
    size: Option<(f32, f32)>,
    budded: bool,
}

impl Bubble {
    // Opens the hidden bubble in its own tooltip layer and watches its size.
    fn open(scene: &mut Scene, client: Rect) -> Bubble {
        let (layer, group) = layer::open_layer(scene, Z_TOOLTIP, Dismiss { viewport: true, ..Dismiss::default() });
        scene.set_rect(group, client);
        scene.set_input(group, Input { hit: Hit::None, ..Input::default() });
        let bubble = scene.add(group, Content::Box(bubble_look()));
        scene.set_style(bubble, bubble_style(0.0, 0.0));
        let body = scene.add(bubble, Content::Group);
        scene.set_style(body, body_style());
        scene.set(bubble, Property::Opacity, 0.0);
        scene.watch_size(bubble, true);
        Bubble { layer, group, bubble, body, size: None, budded: false }
    }

    // Replaces the bubble's rows and its spoken text.
    fn write(&mut self, scene: &mut Scene, lines: &[TipLine]) {
        scene.remove(self.body);
        self.body = scene.add(self.bubble, Content::Group);
        scene.set_style(self.body, body_style());
        lines.iter().for_each(|line| plant_line(scene, self.body, line));
        scene.set_access(self.bubble, Access::new(Role::Tooltip, &spoken(lines)));
    }
}

// ------------ Cursor Tip ------------
// Opens at the pointer while a bar or slice is hovered and follows it every frame until it leaves.
// It stands apart from the hover hints, and none shows while the Interface size changes.

#[derive(Default)]
struct CursorTip {
    open: Option<Bubble>,
    owner: Option<NodeId>,
    lines: Vec<TipLine>,
    at: Option<(f32, f32)>,
    frames: bool,
}

impl CursorTip {
    // Opens or rewrites the tip for the hovered bar or slice and starts following the pointer.
    fn show(&mut self, cx: &mut Cx, owner: NodeId, lines: Vec<TipLine>) {
        if rescaling(cx) {
            return self.close(cx);
        }
        let bounds = cx.scene().and_then(|scene| scene.bounds(owner));
        let middle = bounds.map(|rect| (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0));
        (self.owner, self.at) = (Some(owner), input::pointer(cx.ui, cx.window).or(middle).map(whole));
        let client = window::client(cx.ui, cx.window);
        let fresh = self.open.is_none();
        if fresh {
            self.open = cx.scene().map(|scene| Bubble::open(scene, client));
        }
        if let (true, Some(open), Some(scene)) = (fresh || lines != self.lines, self.open.as_mut(), cx.scene()) {
            open.write(scene, &lines);
        }
        self.lines = lines;
        self.place(cx);
        if self.open.is_some() && !self.frames {
            self.frames = true;
            cx.frames(true);
        }
    }

    // Closes the tip only when it belongs to the given bar or slice.
    fn hide(&mut self, cx: &mut Cx, owner: NodeId) {
        if self.owner == Some(owner) {
            self.close(cx);
        }
    }

    // Closes the tip's layer and stops following the pointer; safe to call when nothing is open.
    fn close(&mut self, cx: &mut Cx) {
        if let (Some(open), Some(scene)) = (self.open.take(), cx.scene()) {
            layer::close_layer(scene, open.layer);
        }
        (self.owner, self.at) = (None, None);
        if std::mem::take(&mut self.frames) {
            cx.frames(false);
        }
    }

    // Follows the pointer each frame, closes on a dismiss away from its bar, and places it once measured.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Frame(_) => {
                let at = input::pointer(cx.ui, cx.window).map(whole).filter(|at| Some(*at) != self.at);
                if let (true, Some(point)) = (self.open.is_some(), at) {
                    self.at = Some(point);
                    self.place(cx);
                }
                false
            }
            Event::Dismiss(layer) if self.open.as_ref().is_some_and(|open| open.layer == *layer) => {
                let owner = self.owner.and_then(|owner| cx.scene().and_then(|scene| scene.bounds(owner)));
                let over = owner.zip(input::pointer(cx.ui, cx.window)).is_some_and(|(rect, at)| inside(rect, at));
                if !over || rescaling(cx) {
                    self.close(cx);
                }
                false
            }
            Event::Sized { node, rect } if self.open.as_ref().is_some_and(|open| open.bubble == *node) => {
                let size = Some((rect.w, rect.h));
                let Some(open) = self.open.as_mut().filter(|open| open.size != size) else {
                    return true;
                };
                open.size = size;
                self.place(cx);
                true
            }
            _ => false,
        }
    }

    // Places the measured bubble by the pointer, budding it in from its corner the first time.
    fn place(&mut self, cx: &mut Cx) {
        let client = window::client(cx.ui, cx.window);
        let (Some(open), Some(at)) = (self.open.as_mut(), self.at) else {
            return;
        };
        let (Some(size), Some(scene)) = (open.size, cx.scene()) else {
            return;
        };
        let (rect, _) = layer::anchor(around(at), size, (client.w, client.h), Place::Cursor, EDGE);
        scene.set_rect(open.group, client);
        scene.set_style(open.bubble, bubble_style(rect.x, rect.y));
        if open.budded {
            return;
        }
        open.budded = true;
        scene.set_origin(open.bubble, (0.0, 0.0));
        scene.set(open.bubble, Property::Scale, BUD);
        let bud = assets::css_curve(TOOLTIP_BUD.curve, TOOLTIP_BUD.ms);
        scene.animate(open.bubble, &[(Property::Opacity, 1.0), (Property::Scale, 1.0)], bud);
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use peebify_ui::Rect;

    use crate::views::data::{game, GameId};

    use super::{inside, spoken, *};

    // ------------ Playtime Rail Tests ------------
    // The rail's figures and share, bar heights, the day and slice wording, the filter toggle and the range values.
    // Also the big number's unit and the baseline that lines up two text sizes.

    fn day(by_game: &[(&str, f64)]) -> MiniDay {
        let by_game: HashMap<String, f64> = by_game.iter().map(|(id, min)| (id.to_string(), *min)).collect();
        let (minutes, date) = (by_game.values().sum(), NaiveDate::from_ymd_opt(2026, 3, 15).unwrap());
        MiniDay { key: "2026-03-15".into(), date, minutes, by_game }
    }

    fn played() -> Vec<GameTotal> {
        let total = |id: GameId, minutes: f64| {
            let name = game(id).name.to_string();
            GameTotal { id, name, minutes, sessions: 2.0, longest_session_minutes: minutes / 2.0 }
        };
        vec![total(GameId::Wuwa, 90.0), total(GameId::Zzz, 30.0)]
    }

    #[test]
    fn the_figures_cover_the_filtered_games_and_the_share_keeps_games_played_in_the_range() {
        let today = NaiveDate::from_ymd_opt(2026, 3, 15).unwrap();
        let summary = summary_of(today, &DailyMap::new(), &played(), GameFilter::All);
        assert_eq!((summary.all_time, summary.sessions, summary.avg_session), (120.0, 4.0, 30.0));
        assert_eq!((summary.longest_session, summary.mini_days.len()), (45.0, MINI_DAYS as usize));
        assert_eq!(summary_of(today, &DailyMap::new(), &played(), GameFilter::Game(GameId::Zzz)).all_time, 30.0);
        assert_eq!(share_of(today, &DailyMap::new(), &played(), PlaytimeRange::All).len(), 2);
        let daily = DailyMap::from([("2026-03-15".to_string(), HashMap::from([("zzz".to_string(), 12.0)]))]);
        let share = share_of(today, &daily, &played(), PlaytimeRange::Week);
        assert_eq!(share, vec![ShareSlice { id: GameId::Zzz, name: game(GameId::Zzz).name.into(), minutes: 12.0 }]);
    }

    #[test]
    fn a_bar_scales_to_the_busiest_day_and_keeps_room_for_its_segments() {
        assert_eq!(bar_height(&day(&[("wuwa", 120.0)]), 120.0), 92.0);
        assert_eq!(bar_height(&day(&[("wuwa", 60.0)]), 120.0), 46.0);
        assert_eq!(bar_height(&day(&[("wuwa", 1.0)]), 600.0), 5.0);
        assert_eq!(bar_height(&day(&[("wuwa", 1.0), ("zzz", 1.0), ("hsr", 1.0)]), 600.0), 11.0);
        assert_eq!((bar_height(&day(&[]), 0.0), bar_height(&day(&[("wuwa", 900.0)]), 600.0)), (5.0, 92.0));
    }

    #[test]
    fn a_days_games_are_ranked_largest_first_and_empty_ones_left_out_of_the_bar() {
        let busy = day(&[("zzz", 10.0), ("wuwa", 30.0), ("hsr", 0.0)]);
        let rows: Vec<String> = played_rows(&busy).into_iter().map(|(id, _)| id).collect();
        assert_eq!(rows, ["wuwa", "zzz"]);
        let lines = day_tip(&busy, &RailProps::default());
        assert_eq!((ranked(&busy).len(), lines.len(), spoken(&lines).lines().count()), (3, 4, 4));
        assert!(matches!(&lines[1], TipLine::Game { color, pct: None, .. } if *color == white(0.5)));
    }

    #[test]
    fn a_slice_toggles_its_game_and_shows_its_share() {
        let slice = ShareSlice { id: GameId::Wuwa, name: "Wuthering Waves".into(), minutes: 30.0 };
        assert_eq!(toggled(GameFilter::All, &slice), GameFilter::Game(GameId::Wuwa));
        assert_eq!(toggled(GameFilter::Game(GameId::Wuwa), &slice), GameFilter::All);
        assert_eq!(toggled(GameFilter::Game(GameId::Zzz), &slice), GameFilter::Game(GameId::Wuwa));
        assert_eq!((share_pct(&slice, 120.0), share_pct(&slice, 0.0)), (25.0, 0.0));
        let lines = slice_tip(&slice, 25.4, white(1.0));
        assert!(matches!(lines.as_slice(), [TipLine::Game { pct: Some(pct), .. }] if pct == "25%"));
        assert_eq!((row_light(true, false), row_light(false, true), row_light(false, false)), (0.05, 0.05, 0.0));
    }

    #[test]
    fn the_range_switch_carries_the_web_values_and_the_big_number_its_unit() {
        for range in RANGES {
            assert_eq!(range_of(range_value(range)), Some(range));
        }
        assert_eq!((range_value(PlaytimeRange::Month), range_of("Year")), ("Month", None));
        assert_eq!((big_number(150.0).0, big_number(59.6).0, big_number(12.4).0), (2.0, 60.0, 12.0));
    }

    #[test]
    fn baselines_line_up_two_sizes_of_text() {
        assert_eq!((baseline(56.0, 1.0), baseline(17.0, 1.5)), (51.0, 19.0));
        assert_eq!((baseline(12.5, 1.5), baseline(9.5, 1.5)), (14.0, 11.0));
        let lift = 17.0 * 1.5 - baseline(17.0, 1.5) - (56.0 - baseline(56.0, 1.0));
        assert_eq!(lift, 1.5);
        let rect = Rect { x: 10.0, y: 10.0, w: 20.0, h: 5.0 };
        assert!(inside(rect, (10.0, 15.0)) && inside(rect, (30.0, 10.0)) && !inside(rect, (31.0, 12.0)));
    }
}

#[cfg(test)]
mod page_tests {
    use chrono::{Local, TimeZone};

    use crate::views::ipc::DailyMap;

    use super::*;

    // ------------ Playtime Page Tests ------------
    // The filter's fallback to every game, older sessions kept across a refresh and merged without repeats, and ranges.
    // Also the button under the days, the wording, the two layouts and the superscript's lift.

    fn at(day: u32, hour: u32) -> f64 {
        Local.with_ymd_and_hms(2026, 3, day, hour, 0, 0).earliest().unwrap().timestamp_millis() as f64
    }

    fn session(id: &str, start: f64, minutes: f64) -> SessionEntry {
        SessionEntry { game_id: id.into(), start, minutes, local: true, end: None, live: false }
    }

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 3, 15).unwrap()
    }

    fn dashboard() -> PlaytimeDashboard {
        let stat = |id: &str, minutes: f64| GameStat { id: id.into(), minutes, sessions: 2.0, ..GameStat::default() };
        PlaytimeDashboard {
            games: vec![stat("zzz", 30.0), stat("wuwa", 90.0), stat("someday", 50.0), stat("hsr", 0.0)],
            daily: DailyMap::new(),
            recent_sessions: vec![session("wuwa", at(15, 10), 60.0), session("zzz", at(14, 20), 30.0)],
            sessions_truncated: false,
        }
    }

    #[test]
    fn only_known_games_with_time_are_played_and_a_picked_game_without_time_falls_back() {
        let played = played_of(&dashboard());
        assert_eq!(played.iter().map(|total| total.id).collect::<Vec<_>>(), [GameId::Wuwa, GameId::Zzz]);
        assert_eq!(shown_filter(GameFilter::Game(GameId::Zzz), &played), GameFilter::Game(GameId::Zzz));
        assert_eq!(shown_filter(GameFilter::Game(GameId::Hsr), &played), GameFilter::All);
        assert!(takes(GameFilter::All, "wuwa") && !takes(GameFilter::All, "someday"));
        assert!(!takes(GameFilter::Game(GameId::Zzz), "wuwa"));
    }

    #[test]
    fn a_refresh_keeps_the_sessions_that_fell_off_the_recent_list() {
        let before = vec![session("wuwa", at(15, 10), 60.0), session("zzz", at(14, 20), 30.0)];
        let now = vec![session("hsr", at(15, 12), 5.0), session("wuwa", at(15, 10), 60.0)];
        let mut older = Some(Older { epoch: 2, sessions: vec![session("zzz", at(10, 9), 5.0)], ..Older::default() });
        carry(&mut older, 2, &before, &now);
        let starts: Vec<f64> = older.unwrap().sessions.iter().map(|s| s.start).collect();
        assert_eq!(starts, [at(14, 20), at(10, 9)]);
        let mut stale = Some(Older { epoch: 1, ..Older::default() });
        carry(&mut stale, 2, &before, &now);
        assert!(stale.unwrap().sessions.is_empty());
    }

    #[test]
    fn older_sessions_join_below_the_recent_ones_once_each_and_never_when_removed() {
        let recent = vec![session("wuwa", at(15, 10), 60.0), session("zzz", at(12, 10), 30.0)];
        let (gone, hsr) = (session("wuwa", at(10, 8), 20.0), session("hsr", at(11, 8), 20.0));
        let sessions = vec![session("zzz", at(12, 10), 30.0), hsr.clone(), hsr, gone.clone()];
        let older = Older { epoch: 1, sessions, has_more: true, removed: vec![session_key(&gone)] };
        let starts: Vec<f64> = merged(&recent, Some(&older)).iter().map(|s| s.start).collect();
        assert_eq!(starts, [at(15, 10), at(12, 10), at(11, 8)]);
        assert_eq!((merged(&recent, None).len(), oldest_start(&[])), (2, f64::INFINITY));
        assert_eq!(session_key(&session("wuwa", 1_700_000_000_000.0, 1.0)), "wuwa:1700000000000");
    }

    #[test]
    fn a_cut_history_whose_oldest_session_is_inside_the_range_may_have_more_in_it() {
        let data = PlaytimeDashboard { sessions_truncated: true, ..dashboard() };
        let derived = derive(today(), &data, 0, None, PlaytimeRange::Week, GameFilter::All);
        assert!(derived.incomplete);
        assert_eq!((derived.in_range, derived.groups.len(), derived.range_minutes), (2, 2, 90.0));
        let older = Older { epoch: 0, sessions: vec![session("zzz", at(1, 9), 5.0)], ..Older::default() };
        let derived = derive(today(), &data, 0, Some(&older), PlaytimeRange::Week, GameFilter::All);
        assert!(!derived.incomplete);
        assert_eq!((derived.sessions.len(), derived.in_range), (3, 2));
        let picked = derive(today(), &data, 0, None, PlaytimeRange::All, GameFilter::Game(GameId::Zzz));
        assert_eq!((picked.filter, picked.in_range), (GameFilter::Game(GameId::Zzz), 1));
    }

    #[test]
    fn the_button_under_the_days_shows_earlier_then_less() {
        let earlier = Some(More::Earlier);
        assert_eq!((more_of(10, 6, false), more_of(3, 6, true), more_of(0, 6, true)), (earlier, earlier, earlier));
        assert_eq!(
            (more_of(10, 14, false), more_of(6, 6, false), more_of(0, 6, false)),
            (Some(More::Less), None, None)
        );
    }

    #[test]
    fn the_wording_follows_the_range_and_the_cut() {
        assert!(summary_line(PlaytimeRange::Week, false, 2, 90.0).contains("last 7 days"));
        assert!(summary_line(PlaytimeRange::Month, true, 1, 5.0).starts_with("Latest 1 session"));
        assert!(summary_line(PlaytimeRange::All, false, 3, 61.0).ends_with("recorded"));
        assert!(!summary_line(PlaytimeRange::All, true, 3, 61.0).contains("days"));
        assert_eq!(empty_line(true, PlaytimeRange::Week), t("playtime.empty.filtered"));
        assert_eq!(empty_line(false, PlaytimeRange::All), t("playtime.empty.all"));
        assert!(empty_line(false, PlaytimeRange::Month).contains("30 days"));
        assert_eq!((session_clock(0.4), session_clock(0.0)), (t("playtime.lessThanMinute"), fmt_hm(0.0)));
    }

    #[test]
    fn a_wide_page_puts_the_rail_beside_the_sessions_and_a_narrow_one_stacks_them() {
        let [body, aside, rail, section] = layout(true);
        assert_eq!((body.direction, body.size.1, aside.size.0), (Direction::Row, Dim::Pct(100.0), Dim::Px(326.0)));
        assert_eq!((aside.padding.bottom, rail.max.0, section.grow, section.padding.top), (28.0, Dim::Auto, 1.0, 30.0));
        let [body, aside, rail, section] = layout(false);
        assert_eq!((body.direction, aside.size.0, rail.max.0), (Direction::Column, Dim::Auto, Dim::Px(420.0)));
        assert_eq!((section.padding.left, section.padding.top, section.shrink), (32.0, 32.0, 0.0));
        assert_eq!(sup_offset(), -1.75);
    }
}
