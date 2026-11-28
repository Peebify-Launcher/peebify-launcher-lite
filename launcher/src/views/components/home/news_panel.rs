// ------------ News Panel ------------
// The news card at the bottom left of Home: the game's banner slideshow over its latest notices and news, fetched
// from the game's own feed and refreshed every ten minutes, with last time's copy shown while the first fetch runs.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::{Datelike, Days, Local, NaiveDate, TimeZone};
use peebify_ui::event::{Access, Event, Focus, Hit, Input, Live, Role};
use peebify_ui::image::ImageLook;
use peebify_ui::look::{Align, BoxLook, Clip, Content, Corners, Dim, Direction, Edges, Fill, Position, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::{motion, window};

use super::home::panel_glass;
use crate::views::app::Cx;
use crate::views::components::layout::wallpaper_layer::game_switch_wave;
use crate::views::components::ui::crossfade_media::{CrossfadeMedia, CrossfadeProps, Wave};
use crate::views::components::ui::panels::pulse;
use crate::views::components::ui::{activated, flow, glyph, label, lit, plain_box, plain_text, plate, pressable};
use crate::views::data::games::{game, GameId};
use crate::views::lib::assets;
use crate::views::lib::custom_media::MediaSrc;
use crate::views::lib::format::{fmt_date, DateParts};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::NEWSPAPER;
use crate::views::lib::ipc::open_external;
use crate::views::lib::ipc_games::{get_news_data, get_saved_news_data, NewsData, NewsEntry, NewsList};
use crate::views::lib::motion::{css, fade, FADE_MS, HOVER_MS};
use crate::views::lib::page_preload::warm_remote;
use crate::views::lib::playtime::today;
use crate::views::lib::remote_image;
use crate::views::store::Changed;
use crate::views::theme::{self, black, white, SHADOW_2XL, TEXT};

const WIDTH: f32 = 414.0;
const BANNER: f32 = 162.0;
const FEED: f32 = 132.0;
const ROW: f32 = 33.0;
const RADIUS: f32 = 11.0;
const DATE_AHEAD_DAYS: u64 = 2;
const REFRESH: Duration = Duration::from_secs(10 * 60);
const SLIDE: Duration = Duration::from_secs(10);
const PRELOAD_GAP: Duration = Duration::from_millis(400);
const DOT_ON: f32 = 14.0;
const DOT_OFF: f32 = 4.0;
const SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: false };

// ------------ News Dates ------------
// Feed dates come as `MM-DD` or `YYYY-MM-DD` (any of - / . between). A date without a year is this year's unless that
// lands more than two days ahead, then last year's. Days past a month's end roll over, as JavaScript's Date does.

// Builds a date from its parts, letting days past the month's end roll into the next month.
fn rolled(year: i32, month: u32, day: u32) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(year, month, 1)?.checked_add_days(Days::new(u64::from(day.saturating_sub(1))))
}

// Reads a part of a date as a number when it has the allowed count of digits only.
fn digits(part: &str, least: usize, most: usize) -> Option<u32> {
    let fits = (least..=most).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit());
    fits.then(|| part.parse().ok()).flatten()
}

// Reads a feed date with or without a year, guessing the year from today, or nothing when unreadable.
pub fn parse_news_date(time: &str, today: NaiveDate) -> Option<(i32, u32, u32)> {
    let parts: Vec<&str> = time.trim().split(['-', '/', '.']).collect();
    let (year, month, day) = match parts.as_slice() {
        [year, month, day] => (Some(digits(year, 4, 4)? as i32), digits(month, 1, 2)?, digits(day, 1, 2)?),
        [month, day] => (None, digits(month, 1, 2)?, digits(day, 1, 2)?),
        _ => return None,
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let year = year.unwrap_or_else(|| {
        let ahead = today.checked_add_days(Days::new(DATE_AHEAD_DAYS)).unwrap_or(today);
        let this = today.year();
        if rolled(this, month, day).is_some_and(|at| at > ahead) {
            this - 1
        } else if rolled(this + 1, month, day).is_some_and(|at| at <= ahead) {
            this + 1
        } else {
            this
        }
    });
    Some((year, month, day))
}

// Returns a sortable number for a feed date, with minus one for dates it cannot read.
pub fn date_rank(time: &str, today: NaiveDate) -> i64 {
    parse_news_date(time, today).map_or(-1, |(y, m, d)| i64::from(y) * 10000 + i64::from(m) * 100 + i64::from(d))
}

// Formats a feed date for the row, showing the year only when it is not this year.
fn fmt_news_date(time: &str, today: NaiveDate) -> String {
    let Some((year, month, day)) = parse_news_date(time, today) else {
        return time.to_string();
    };
    let midnight = rolled(year, month, day).and_then(|date| date.and_hms_opt(0, 0, 0));
    let stamp = midnight.and_then(|at| Local.from_local_datetime(&at).earliest());
    match stamp {
        Some(stamp) => {
            let parts = DateParts { weekday: false, day: true, month: true, year: year != today.year() };
            fmt_date(stamp.timestamp_millis() as f64, parts)
        }
        None => time.to_string(),
    }
}

// Returns the key that tells two feed entries are the same item.
fn entry_key(entry: &NewsEntry) -> String {
    format!("{}|{}", entry.jump_url, entry.content)
}

// Merges the game's notices and news without repeats, newest first, keeping order for equal dates.
pub fn feed_items(data: &NewsData, today: NaiveDate) -> Vec<NewsEntry> {
    let contents = |list: Option<&NewsList>| list.map(|list| list.contents.clone()).unwrap_or_default();
    let guidance = data.guidance.as_ref();
    let notices = contents(guidance.and_then(|guidance| guidance.notice.as_ref()));
    let seen: HashSet<String> = notices.iter().map(entry_key).collect();
    let news = contents(guidance.and_then(|guidance| guidance.news.as_ref()));
    let news = news.into_iter().filter(|entry| !seen.contains(&entry_key(entry)));
    let mut ranked: Vec<(i64, NewsEntry)> =
        notices.into_iter().chain(news).map(|entry| (date_rank(&entry.time, today), entry)).collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0));
    ranked.into_iter().map(|(_, entry)| entry).collect()
}

// ------------ The Feed's Memory ------------
// Each game's news once read, the replies waiting for the panel, the banners that failed, and the background read
// of the other rail games' news (one at a time, 400 ms apart) that also fetches their first banner.

struct Arrival {
    serial: u64,
    game: GameId,
    saved: bool,
    data: Option<NewsData>,
}

#[derive(Default)]
struct Feed {
    cache: HashMap<GameId, NewsData>,
    inbox: Vec<Arrival>,
    serial: u64,
    preloading: bool,
    failed_banners: HashSet<String>,
}

// Returns the shared news memory kept across panels.
fn feed<'a>(cx: &'a mut Cx<'_>) -> &'a mut Feed {
    cx.ui.slot::<Feed>()
}

// Queues a fetched reply for the panel and asks for a redraw.
fn deliver(cx: &mut Cx, arrival: Arrival) {
    feed(cx).inbox.push(arrival);
    cx.stores.changed.insert(Changed::REMOTE);
}

// Fetches a game's first banner ahead of time so it shows at once when picked.
fn warm_banner(cx: &mut Cx, data: &NewsData) {
    if let Some(url) = data.slideshow.first().and_then(|slide| slide.url.clone()).filter(|url| !url.is_empty()) {
        warm_remote(cx, &url, |source| vec![(ImageLook::of(source), (WIDTH, BANNER))]);
    }
}

// Starts reading the other rail games' news in the background, unless that is already running.
fn preload(cx: &mut Cx, ids: Vec<GameId>) {
    if std::mem::replace(&mut feed(cx).preloading, true) {
        return;
    }
    preload_next(cx, ids, 0);
}

// Reads the next rail game's news not yet cached, then waits 400 ms before the one after.
fn preload_next(cx: &mut Cx, ids: Vec<GameId>, from: usize) {
    let next = (from..ids.len()).find(|at| !feed(cx).cache.contains_key(&ids[*at]));
    let Some(at) = next else {
        feed(cx).preloading = false;
        return;
    };
    let id = ids[at];
    get_news_data(cx, id, move |cx, _, data| {
        if let Some(data) = data {
            warm_banner(cx, &data);
            feed(cx).cache.insert(id, data);
        }
        cx.after(PRELOAD_GAP, move |cx, _| preload_next(cx, ids, at + 1));
    });
}

// ------------ The Panel ------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum Wanted {
    Remote(String),
    Still(GameId),
}

#[derive(Clone, Debug, PartialEq)]
enum Shown {
    Loading,
    Failed,
    Empty,
    Items(Vec<NewsEntry>),
}

struct Dot {
    button: NodeId,
    pill: NodeId,
    width: f32,
    on: bool,
}

struct Row {
    node: NodeId,
    url: String,
}

pub struct NewsPanel {
    node: NodeId,
    banner: NodeId,
    art: NodeId,
    media: Option<CrossfadeMedia>,
    jump: NodeId,
    dots_row: NodeId,
    dots: Vec<Dot>,
    heading: NodeId,
    scroll: NodeId,
    content: Option<NodeId>,
    rows: Vec<Row>,
    retry: Option<NodeId>,
    drawn: Option<(GameId, Shown, String)>,
    game: Option<GameId>,
    data: NewsData,
    loading: bool,
    failed: bool,
    had_cache: bool,
    slide: usize,
    hovered: bool,
    focused: bool,
    suspended: bool,
    online: bool,
    serial: u64,
    last_fetch: Instant,
    refresh: Option<u32>,
    slide_timer: Option<u32>,
    slide_key: Option<(bool, bool, bool, usize, GameId)>,
    preload_key: Option<(bool, bool, Vec<GameId>, GameId)>,
    wanted: Option<Wanted>,
    wave: Option<Wave>,
    fetching: Option<String>,
}

// Returns a style that fills its parent from edge to edge.
fn filled() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

// Returns the panel's glass with its rounded corners and large shadow.
fn glass() -> Content {
    Content::Glass(panel_glass(Corners::all(RADIUS), vec![SHADOW_2XL]))
}

impl NewsPanel {
    // Builds the news panel for the selected game and starts its ten minute refresh unless power saving.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> NewsPanel {
        let now = cx.now;
        let nodes = cx.scene().map(|scene| plant_frame(scene, parent));
        let [node, banner, art, jump, dots_row, heading, scroll] = nodes.unwrap_or([parent; 7]);
        let mut panel = NewsPanel {
            node,
            banner,
            art,
            media: None,
            jump,
            dots_row,
            dots: Vec::new(),
            heading,
            scroll,
            content: None,
            rows: Vec::new(),
            retry: None,
            drawn: None,
            game: None,
            data: NewsData::default(),
            loading: true,
            failed: false,
            had_cache: false,
            slide: 0,
            hovered: false,
            focused: false,
            suspended: cx.stores.ui.power_save,
            online: cx.stores.ui.online,
            serial: 0,
            last_fetch: now,
            refresh: None,
            slide_timer: None,
            slide_key: None,
            preload_key: None,
            wanted: None,
            wave: None,
            fetching: None,
        };
        panel.update(cx, Changed::UI);
        if !panel.suspended {
            panel.refresh = Some(cx.timer(REFRESH));
        }
        panel
    }

    // Refreshes the panel for the selected game, fetching on a game change or when back online.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        let id = cx.stores.ui.active_game;
        if self.game != Some(id) {
            self.fetch(cx, id);
        }
        self.drain(cx, id);
        let online = cx.stores.ui.online;
        if online && !self.online {
            self.fetch(cx, id);
        }
        self.online = online;
        let suspended = cx.stores.ui.power_save;
        if suspended != self.suspended {
            self.suspended = suspended;
            if suspended {
                self.refresh = None;
            } else {
                self.refresh_if_stale(cx, id);
                self.refresh = Some(cx.timer(REFRESH));
            }
        }
        self.preload(cx, id);
        self.draw(cx, id, changed.meets(Changed::LANGUAGE));
    }

    // Handles refresh and slide timers, banner hover and focus, and opening banners, rows and retry.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let id = cx.stores.ui.active_game;
        if let Some(media) = self.media.as_mut() {
            if media.event(cx, event).is_some() {
                return true;
            }
        }
        match event {
            Event::Timer(timer) if self.refresh == Some(*timer) => {
                self.refresh_if_stale(cx, id);
                self.refresh = Some(cx.timer(REFRESH));
                self.draw(cx, id, false);
                return true;
            }
            Event::Timer(timer) if self.slide_timer == Some(*timer) => {
                self.slide_timer = None;
                self.slide_key = None;
                let count = self.data.slideshow.len().max(1);
                self.slide = (self.slide + 1) % count;
                self.draw(cx, id, false);
                return true;
            }
            Event::Hover { node, on } if *node == self.banner => {
                self.hovered = *on;
                self.draw(cx, id, false);
                return true;
            }
            Event::Focus { node, .. } => {
                let inside =
                    node.is_some_and(|node| node == self.jump || self.dots.iter().any(|dot| dot.button == node));
                if inside != self.focused {
                    self.focused = inside;
                    self.draw(cx, id, false);
                }
                return false;
            }
            _ => {}
        }
        if activated(cx, self.jump, event) {
            if let Some(url) = self.banner_slide().map(|slide| slide.1).filter(|url| !url.is_empty()) {
                open_external(cx, &url);
            }
            return true;
        }
        if let Some(at) = self.dots.iter().position(|dot| activated(cx, dot.button, event)) {
            self.slide = at;
            self.draw(cx, id, false);
            return true;
        }
        if self.retry.is_some_and(|retry| activated(cx, retry, event)) {
            self.fetch(cx, id);
            self.draw(cx, id, false);
            return true;
        }
        if let Some(url) = self.rows.iter().find(|row| activated(cx, row.node, event)).map(|row| row.url.clone()) {
            open_external(cx, &url);
            return true;
        }
        false
    }

    // Removes the banner media and the panel.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(media) = self.media {
            media.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // ------------ Fetching ------------

    // Fetches the game's news, showing the cached or saved copy while the live fetch runs.
    fn fetch(&mut self, cx: &mut Cx, id: GameId) {
        let cached = feed(cx).cache.get(&id).cloned();
        if self.game != Some(id) {
            self.game = Some(id);
            self.data = cached.clone().unwrap_or_default();
            self.slide = 0;
        }
        feed(cx).serial += 1;
        self.serial = feed(cx).serial;
        self.had_cache = cached.is_some();
        self.loading = cached.is_none();
        self.failed = false;
        self.last_fetch = cx.now;
        let serial = self.serial;
        if cached.is_none() {
            get_saved_news_data(cx, id, move |cx, _, saved| {
                if saved.is_some() && !feed(cx).cache.contains_key(&id) {
                    deliver(cx, Arrival { serial, game: id, saved: true, data: saved });
                }
            });
        }
        get_news_data(cx, id, move |cx, _, data| {
            if let Some(data) = &data {
                feed(cx).cache.insert(id, data.clone());
            }
            deliver(cx, Arrival { serial, game: id, saved: false, data });
        });
    }

    // Takes the replies meant for this fetch and game, marking a failure only when nothing was cached.
    fn drain(&mut self, cx: &mut Cx, id: GameId) {
        let arrivals = std::mem::take(&mut feed(cx).inbox);
        for arrival in arrivals.into_iter().filter(|arrival| arrival.serial == self.serial && arrival.game == id) {
            match (arrival.saved, arrival.data) {
                (true, Some(saved)) => {
                    self.data = saved;
                    self.loading = false;
                }
                (true, None) => {}
                (false, Some(data)) => {
                    if self.slide >= data.slideshow.len() {
                        self.slide = 0;
                    }
                    self.data = data;
                    self.loading = false;
                }
                (false, None) => {
                    self.failed = !self.had_cache;
                    self.loading = false;
                }
            }
        }
    }

    // Fetches again when the last fetch is ten minutes or more old.
    fn refresh_if_stale(&mut self, cx: &mut Cx, id: GameId) {
        if cx.now.saturating_duration_since(self.last_fetch) >= REFRESH {
            self.fetch(cx, id);
        }
    }

    // Starts the background read of the other rail games once loaded, unless power saving.
    fn preload(&mut self, cx: &mut Cx, id: GameId) {
        let rail: Vec<GameId> = cx.stores.library.visible.iter().copied().filter(|game| *game != id).collect();
        let key = (self.loading, self.suspended, rail.clone(), id);
        if self.preload_key.as_ref() == Some(&key) {
            return;
        }
        self.preload_key = Some(key);
        if !self.loading && !self.suspended {
            preload(cx, rail);
        }
    }

    // ------------ Drawing ------------

    // Returns the current slide's image and link, falling back to the first slide.
    fn banner_slide(&self) -> Option<(Option<String>, String)> {
        let slides = &self.data.slideshow;
        let slide = slides.get(self.slide).or_else(|| slides.first())?;
        Some((slide.url.clone().filter(|url| !url.is_empty()), slide.jump_url.clone()))
    }

    // Draws the banner, dots, heading and feed, rebuilding the feed only when what it shows changed.
    fn draw(&mut self, cx: &mut Cx, id: GameId, relabel: bool) {
        self.draw_banner(cx, id);
        self.draw_dots(cx);
        self.arm_slides(cx, id);
        let title = t("home.news.title");
        if let Some(scene) = cx.scene() {
            scene.set_content(self.heading, Content::Text(label(&title, theme::sans(12.5, 600), white(0.85))));
            scene.set_access(self.heading, Access::new(Role::Heading(3), &title));
        }
        let shown = if self.loading {
            Shown::Loading
        } else {
            let items = feed_items(&self.data, today());
            match (items.is_empty(), self.failed) {
                (true, true) => Shown::Failed,
                (true, false) => Shown::Empty,
                (false, _) => Shown::Items(items),
            }
        };
        let key = (id, shown.clone(), title);
        if relabel || self.drawn.as_ref() != Some(&key) {
            let refade = self.drawn.as_ref().is_none_or(|(game, was, _)| {
                *game != id || std::mem::discriminant(was) != std::mem::discriminant(&shown)
            });
            self.draw_content(cx, &shown, refade);
            self.drawn = Some(key);
        }
    }

    // Shows the current slide or the game's still, making the banner a button only when it has a link.
    fn draw_banner(&mut self, cx: &mut Cx, id: GameId) {
        let slide = self.banner_slide();
        let wanted = match slide.as_ref().and_then(|(url, _)| url.clone()) {
            Some(url) => Wanted::Remote(url),
            None => Wanted::Still(id),
        };
        if self.wanted.as_ref() != Some(&wanted) {
            self.wanted = Some(wanted.clone());
            self.wave = self.capture_wave(cx);
        }
        let jump = slide.as_ref().map(|(_, jump)| jump.clone()).filter(|jump| !jump.is_empty());
        let (count, at) = (self.data.slideshow.len(), self.slide.min(self.data.slideshow.len().saturating_sub(1)) + 1);
        let numbers = [("n", Arg::Number(at as f64)), ("total", Arg::Number(count as f64))];
        if let Some(scene) = cx.scene() {
            match &jump {
                Some(_) => {
                    scene.set_input(self.jump, pressable(Focus::Stop, false));
                    scene.set_access(self.jump, Access::new(Role::Button, &tv("home.news.openBanner", &numbers)));
                    scene.set_access(self.art, Access { hidden: true, ..Access::new(Role::Group, "") });
                }
                None => {
                    scene.set_input(self.jump, Input { hit: Hit::None, ..Input::default() });
                    scene.set_access(self.jump, Access { hidden: true, ..Access::new(Role::Group, "") });
                    let labelled = slide.is_some();
                    let name = if labelled { tv("home.news.banner", &numbers) } else { String::new() };
                    scene.set_access(self.art, Access { hidden: !labelled, ..Access::new(Role::Image, &name) });
                }
            }
        }
        let Some(src) = self.resolve(cx, &wanted) else {
            return;
        };
        let (wave, at) = (self.wave, None);
        let props = CrossfadeProps {
            src,
            playing: true,
            instant: false,
            wave,
            mask: None,
            takes_failures: false,
            at,
            quick: false,
        };
        match self.media.as_mut() {
            Some(media) => media.set(cx, props),
            None => self.media = Some(CrossfadeMedia::plant(cx, self.art, props)),
        }
    }

    // Returns the game switch wave reaching the banner, or nothing with reduced motion.
    fn capture_wave(&self, cx: &mut Cx) -> Option<Wave> {
        if motion::reduced() {
            return None;
        }
        let origin = cx.scene().and_then(|scene| scene.bounds(self.banner))?;
        let client = window::client(cx.ui, cx.window);
        game_switch_wave(cx.ui, cx.now, (origin.x, origin.y), (client.w, client.h))
    }

    // Returns the banner media to show, starting a fetch when the remote image is not cached yet.
    fn resolve(&mut self, cx: &mut Cx, wanted: &Wanted) -> Option<MediaSrc> {
        let still = |id: GameId| {
            let shown = game(id);
            assets::source(shown.wallpaper_static).map_or_else(
                || MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() },
                MediaSrc::Image,
            )
        };
        let url = match wanted {
            Wanted::Still(id) => return Some(still(*id)),
            Wanted::Remote(url) => url.clone(),
        };
        if feed(cx).failed_banners.contains(&url) {
            return Some(MediaSrc::Gradient { wash: Fill::None, glow: Fill::None });
        }
        if let Some(source) = remote_image::cached(cx.ui, &url) {
            return Some(MediaSrc::Image(source));
        }
        if self.fetching.as_deref() != Some(url.as_str()) {
            self.fetching = Some(url.clone());
            let asked = url.clone();
            remote_image::fetch(cx, &url, move |cx, _, source| {
                if source.is_none() {
                    feed(cx).failed_banners.insert(asked);
                }
                cx.stores.changed.insert(Changed::REMOTE);
            });
        }
        None
    }

    // Draws one dot per slide when there are two or more, widening the current one.
    fn draw_dots(&mut self, cx: &mut Cx) {
        let count = self.data.slideshow.len();
        let wanted = if count > 1 { count } else { 0 };
        let Some(scene) = cx.scene() else {
            return;
        };
        if wanted != self.dots.len() {
            for dot in self.dots.drain(..) {
                scene.remove(dot.button);
            }
            for index in 0..wanted {
                self.dots.push(plant_dot(scene, self.dots_row, index == self.slide));
            }
        }
        for (index, dot) in self.dots.iter_mut().enumerate() {
            let on = index == self.slide;
            let width = if on { DOT_ON } else { DOT_OFF };
            let numbered = tv("home.news.showBanner", &[("n", Arg::Number((index + 1) as f64))]);
            scene.set_access(dot.button, Access { current: on, ..Access::new(Role::Button, &numbered) });
            if dot.on != on {
                scene.animate(dot.pill, &[(Property::Opacity, dot_opacity(on))], css(HOVER_MS));
                dot.on = on;
            }
            if dot.width != width {
                scene.set_style(dot.pill, dot_style(width));
                scene.set(dot.pill, Property::EdgeRight, dot.width - width);
                scene.animate(dot.pill, &[(Property::EdgeRight, 0.0)], css(HOVER_MS));
                dot.width = width;
            }
        }
    }

    // Starts the slide timer unless hovered, focused, power saving or there is one slide.
    fn arm_slides(&mut self, cx: &mut Cx, id: GameId) {
        let count = self.data.slideshow.len();
        let key = (self.hovered, self.focused, self.suspended, count, id);
        if self.slide_key == Some(key) {
            return;
        }
        self.slide_key = Some(key);
        let paused = self.hovered || self.focused || self.suspended || count <= 1;
        self.slide_timer = (!paused).then(|| cx.timer(SLIDE));
    }

    // Replaces the feed with the loading, failed, empty or items view, fading it in on a new kind.
    fn draw_content(&mut self, cx: &mut Cx, shown: &Shown, refade: bool) {
        self.rows.clear();
        self.retry = None;
        let Some(scene) = cx.scene() else {
            return;
        };
        let column = Style { direction: Direction::Column, shrink: 0.0, ..flow() };
        let content = match self.content.take() {
            Some(old) if !refade => {
                scene.remove(old);
                scene.add(self.scroll, Content::Group)
            }
            old => {
                if let Some(old) = old {
                    scene.remove(old);
                }
                let content = scene.add(self.scroll, Content::Group);
                scene.set(content, Property::Opacity, 0.0);
                scene.animate(content, &[(Property::Opacity, 1.0)], fade(FADE_MS));
                content
            }
        };
        scene.set_style(content, column);
        self.content = Some(content);
        let fresh = content;
        match shown {
            Shown::Loading => plant_loading(scene, fresh),
            Shown::Failed => self.retry = Some(plant_failed(scene, fresh)),
            Shown::Empty => {
                let padding = Edges { top: 16.0, right: 7.0, bottom: 16.0, left: 7.0 };
                scene.set_style(fresh, Style { direction: Direction::Column, padding, shrink: 0.0, ..flow() });
                plant_note(scene, fresh, &t("home.news.empty"));
            }
            Shown::Items(items) => {
                let day = today();
                for item in items {
                    self.rows.extend(plant_row(scene, fresh, item, &fmt_news_date(&item.time, day)));
                }
            }
        }
    }
}

// ------------ Planting ------------

// Builds the panel's frame and returns its banner, art, link, dots, heading and scroll nodes.
fn plant_frame(scene: &mut Scene, parent: NodeId) -> [NodeId; 7] {
    let node = scene.add(parent, glass());
    let style =
        Style { size: (Dim::Px(WIDTH), Dim::Auto), direction: Direction::Column, padding: Edges::all(1.0), ..flow() };
    scene.set_style(node, style);
    let inner = scene.add(node, Content::Group);
    scene.set_style(inner, Style { direction: Direction::Column, ..flow() });
    scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS - 1.0)));
    let banner = scene.add(inner, Content::Box(plate(black(0.3), None, 0.0)));
    scene.set_style(banner, Style { size: (Dim::Auto, Dim::Px(BANNER)), shrink: 0.0, ..flow() });
    scene.set_clip(banner, Clip::Rounded(Corners::default()));
    scene.set_input(banner, Input { hit: Hit::Box, ..Input::default() });
    let art = scene.add(banner, Content::Group);
    scene.set_style(art, filled());
    scene.set_input(art, Input { hit: Hit::None, ..Input::default() });
    let jump = scene.add(banner, plain_box());
    scene.set_style(jump, filled());
    scene.set_input(jump, Input { hit: Hit::None, ..Input::default() });
    let dots_row = scene.add(banner, Content::Group);
    let inset = Edges { top: Dim::Auto, right: Dim::Px(6.0), bottom: Dim::Px(4.0), left: Dim::Auto };
    scene.set_style(
        dots_row,
        Style { position: Position::Absolute, inset, direction: Direction::Row, ..Style::default() },
    );
    let head = scene.add(inner, Content::Group);
    let padding = Edges { top: 10.0, right: 15.0, bottom: 10.0, left: 15.0 };
    scene
        .set_style(head, Style { direction: Direction::Row, align: Align::Center, gap: (8.0, 0.0), padding, ..flow() });
    let icon = scene.add(head, Content::Path(glyph(NEWSPAPER, white(0.45))));
    scene.set_style(icon, Style { size: (Dim::Px(14.0), Dim::Px(14.0)), shrink: 0.0, ..flow() });
    let heading = scene.add(head, plain_text());
    scene.set_style(heading, flow());
    let area = scene.add(inner, Content::Group);
    let padding = Edges { top: 4.0, right: 9.0, bottom: 10.0, left: 9.0 };
    scene.set_style(area, Style { direction: Direction::Column, padding, ..flow() });
    let scroll = scene.add(area, Content::Scroll(SCROLL));
    scene.set_style(scroll, Style { size: (Dim::Auto, Dim::Px(FEED)), direction: Direction::Column, ..flow() });
    [node, banner, art, jump, dots_row, heading, scroll]
}

// Returns a slide dot's opacity, full for the current slide.
fn dot_opacity(on: bool) -> f32 {
    if on {
        1.0
    } else {
        0.5
    }
}

// Returns a slide dot's style at a width.
fn dot_style(width: f32) -> Style {
    Style { size: (Dim::Px(width), Dim::Px(4.0)), shrink: 0.0, ..flow() }
}

// Builds one slide dot button with its pill.
fn plant_dot(scene: &mut Scene, row: NodeId, on: bool) -> Dot {
    let button = scene.add(row, plain_box());
    let padding = Edges { top: 0.0, right: 4.0, bottom: 0.0, left: 4.0 };
    scene.set_style(button, Style { size: (Dim::Auto, Dim::Px(12.0)), align: Align::Center, padding, ..flow() });
    scene.set_input(button, pressable(Focus::Stop, false));
    let pill = scene.add(button, Content::Box(plate(white(1.0), None, 2.0)));
    let width = if on { DOT_ON } else { DOT_OFF };
    scene.set_style(pill, dot_style(width));
    scene.set_input(pill, Input { hit: Hit::None, ..Input::default() });
    scene.set(pill, Property::Opacity, dot_opacity(on));
    Dot { button, pill, width, on }
}

// Draws three pulsing placeholder bars while the news loads.
fn plant_loading(scene: &mut Scene, parent: NodeId) {
    let padding = Edges { top: 10.0, right: 7.0, bottom: 10.0, left: 7.0 };
    scene.set_style(parent, Style { direction: Direction::Column, padding, gap: (0.0, 10.0), shrink: 0.0, ..flow() });
    scene.set_access(parent, Access { live: Live::Polite, ..Access::new(Role::Status, &t("home.news.loading")) });
    for width in [88.0, 74.0, 60.0] {
        let bar = scene.add(parent, Content::Box(plate(white(0.07), None, 4.0)));
        scene.set_style(bar, Style { size: (Dim::Pct(width), Dim::Px(13.0)), shrink: 0.0, ..flow() });
    }
    pulse(scene, parent);
}

// Returns the centred, wrapped look of a note in the feed.
fn note_look(text: &str) -> TextLook {
    let mut look = label(text, theme::sans(12.0, 400), white(0.4));
    (look.centered, look.wrap) = (true, Some(WIDTH));
    look
}

// Adds a centred note to the feed.
fn plant_note(scene: &mut Scene, parent: NodeId, text: &str) -> NodeId {
    let node = scene.add(parent, Content::Text(note_look(text)));
    scene.set_style(node, Style { align_self: Some(Align::Stretch), ..flow() });
    node
}

// Draws the failed note with a Retry button and returns the button.
fn plant_failed(scene: &mut Scene, parent: NodeId) -> NodeId {
    let padding = Edges { top: 12.0, right: 7.0, bottom: 12.0, left: 7.0 };
    let style =
        Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 8.0), padding, shrink: 0.0, ..flow() };
    scene.set_style(parent, style);
    plant_note(scene, parent, &t("home.news.failed"));
    let rest = BoxLook { border: Some(theme::hairline(white(0.12))), ..plate(white(0.0), None, 6.0) };
    let button = scene.add(parent, Content::Box(rest.clone()));
    let padding = Edges { top: 4.0, right: 11.0, bottom: 4.0, left: 11.0 };
    scene.set_style(button, Style { padding, shrink: 0.0, ..flow() });
    scene.set_input(button, pressable(Focus::Stop, false));
    let hover = BoxLook { fill: Fill::Solid(white(0.08)), ..rest.clone() };
    scene.set_states(button, lit(&rest, hover, None));
    let words = t("common.retry");
    scene.set_access(button, Access::new(Role::Button, &words));
    let text = scene.add(button, Content::Text(label(&words, theme::sans(11.5, 500), white(0.75))));
    scene.set_style(text, flow());
    button
}

// Builds a feed row with its text and date, pressable only when the entry has a link.
fn plant_row(scene: &mut Scene, parent: NodeId, item: &NewsEntry, date: &str) -> Option<Row> {
    let rest = plate(white(0.0), None, 7.0);
    let linked = !item.jump_url.is_empty();
    let node = scene.add(parent, if linked { Content::Box(rest.clone()) } else { Content::Group });
    let padding = Edges { top: 0.0, right: 7.0, bottom: 0.0, left: 7.0 };
    let style = Style {
        direction: Direction::Row,
        align: Align::Center,
        justify: Align::Between,
        gap: (12.0, 0.0),
        size: (Dim::Auto, Dim::Px(ROW)),
        padding,
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(node, style);
    let mut words = label(&item.content, theme::sans(12.5, 500), TEXT);
    (words.trim, words.line_height) = (Trim::Ellipsis, LineHeight::Times(1.3));
    let text = scene.add(node, Content::Text(words));
    scene.set_style(text, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let when = scene.add(node, Content::Text(label(date, theme::sans(10.5, 400), white(0.42))));
    scene.set_style(when, Style { shrink: 0.0, ..flow() });
    if !linked {
        return None;
    }
    scene.set_input(node, pressable(Focus::Stop, false));
    scene.set_states(node, lit(&rest, plate(white(0.05), None, 7.0), None));
    scene.set_access(node, Access::new(Role::Button, &item.content));
    Some(Row { node, url: item.jump_url.clone() })
}

// ------------ Tests ------------
// Feed dates with and without a year, their ranks, and the feed's merge of notices and news.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc_games::{NewsGuidance, NewsList};

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn entry(content: &str, time: &str, url: &str) -> NewsEntry {
        NewsEntry { content: content.into(), time: time.into(), jump_url: url.into() }
    }

    #[test]
    fn a_date_without_a_year_is_this_years_unless_it_is_more_than_two_days_ahead() {
        let today = day(2026, 1, 3);
        assert_eq!(parse_news_date("12-30", today), Some((2025, 12, 30)));
        assert_eq!(parse_news_date("01-05", today), Some((2026, 1, 5)));
        assert_eq!(parse_news_date("1/6", today), Some((2025, 1, 6)));
        assert_eq!(parse_news_date(" 2024.02.29 ", today), Some((2024, 2, 29)));
        assert_eq!(parse_news_date("13-01", today), None);
        assert_eq!(parse_news_date("02-32", today), None);
        assert_eq!(parse_news_date("26-01-01", today), None);
        assert_eq!(parse_news_date("soon", today), None);
        assert_eq!(parse_news_date("", today), None);
    }

    #[test]
    fn days_past_a_months_end_roll_over_and_ranks_order_dates() {
        assert_eq!(rolled(2026, 2, 30), Some(day(2026, 3, 2)));
        let today = day(2026, 6, 1);
        assert_eq!(date_rank("2026-05-31", today), 20260531);
        assert_eq!(date_rank("05-31", today), 20260531);
        assert_eq!(date_rank("whenever", today), -1);
        assert!(date_rank("06-01", today) > date_rank("2026-05-31", today));
        assert_eq!(fmt_news_date("whenever", today), "whenever");
        assert!(!fmt_news_date("05-31", today).is_empty());
    }

    #[test]
    fn notices_and_news_merge_without_repeats_newest_first() {
        let notice = entry("Maintenance", "05-30", "https://a");
        let both = entry("Patch notes", "05-31", "https://b");
        let data = NewsData {
            guidance: Some(NewsGuidance {
                notice: Some(NewsList { contents: vec![notice.clone(), both.clone()] }),
                news: Some(NewsList {
                    contents: vec![both.clone(), entry("Event", "06-01", ""), entry("Undated", "", "")],
                }),
            }),
            slideshow: Vec::new(),
        };
        let items = feed_items(&data, day(2026, 6, 1));
        let names: Vec<&str> = items.iter().map(|item| item.content.as_str()).collect();
        assert_eq!(names, ["Event", "Patch notes", "Maintenance", "Undated"]);
        assert!(feed_items(&NewsData::default(), day(2026, 6, 1)).is_empty());
    }

    #[test]
    fn same_dated_items_keep_their_order() {
        let data = NewsData {
            guidance: Some(NewsGuidance {
                notice: Some(NewsList { contents: vec![entry("A", "05-30", "1"), entry("B", "05-30", "2")] }),
                news: None,
            }),
            slideshow: Vec::new(),
        };
        let names: Vec<String> = feed_items(&data, day(2026, 6, 1)).into_iter().map(|item| item.content).collect();
        assert_eq!(names, ["A", "B"]);
    }
}
