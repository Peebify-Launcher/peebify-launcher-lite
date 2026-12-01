// ------------ Mod Browser ------------
// The Browse view inside Mods, also the drawer's mods gallery: GameBanana's feed with its pager, one mod's page
// with its files, and the mod cards, pictures and lightbox.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, LayerId, Role, TrapId};
use peebify_ui::image::{self, Fit, ImageLook, Source};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{Align, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Position, Style};
use peebify_ui::motion::Timed;
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::{focus, scroll, window, Color};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_LEFT, VK_RIGHT};

use crate::views::actions::warm_remote;
use crate::views::app::Cx;
use crate::views::assets::{
    css, X, ARROW_LEFT, CHECK, CHEVRON_LEFT, CHEVRON_RIGHT, DOWNLOAD, EASE_OUT, EXTERNAL_LINK, EYE, HEART, HOVER_MS,
    SHIELD_ALERT,
};
use crate::views::data::{game, GameId};
use crate::views::ipc::{
    cancel_game_banana_install, feed_error_text, game_banana_categories, game_banana_feed, game_banana_mod_profile,
    install_game_banana_mod, install_label, open_external, update_game_banana_mod, FeedPage, FeedQuery,
    GameBananaCategory, GameBananaFile, GameBananaImage, GameBananaMod, GameBananaProfile, GameBananaSort,
    InstallRequest, ModEntry, ModInstall, ModSourceKind,
};
use crate::views::menus::{
    Hint, HintProps, IconButton, IconButtonProps, IconLook, Placement, Select, SelectProps, WRAPPED,
};
use crate::views::mods::ModProgressRow;
use crate::views::store::{self, active_install_for, mod_install_key, Changed, Notice, NotifType};
use crate::views::text::{self, fmt_bytes, fmt_compact, fmt_relative_days, now_ms, t, tv, Arg};
use crate::views::widgets::{
    activated, flow, glyph, ink_to, label, lit, pad, plain_box, plant_icon, plate, pressable, pulse, ActionButton,
    ButtonProps, Icon, Ink, SearchField, SearchOut, SearchProps, Variant,
};
use crate::views::{assets, black, white, ACCENT_B, AMBER_300, RADIUS_TILE, RADIUS_UI, RED_300, Z_MODAL};

// ------------ Browse Mods ------------
// The Browse view inside Mods, also the drawer's mods gallery: GameBanana's feed for one game with its pager,
// and one mod's own page with its files.

// ------------ Browse View ------------
// The Browse view inside Mods, also the drawer's mods gallery. Searches and filters GameBanana for one game, pages
// through its mods, opens a mod's own page and remembers where each game was left.

const ALL_CATEGORIES: &str = "0";
const PER_PAGE_OPTIONS: [&str; 4] = ["16", "24", "32", "50"];
const DEFAULT_PER_PAGE: &str = "16";
const PER_PAGE_SETTING: &str = "modsPerPage";
const SEARCH_WAIT: Duration = Duration::from_millis(400);
const SCROLL_MARGIN: f32 = 40.0;
const CARD_LEAST: f32 = 240.0;
pub const WRAPS: f32 = 100_000.0;
const SORTS: [(GameBananaSort, &str); 6] = [
    (GameBananaSort::Relevance, "mods.browse.sort.relevance"),
    (GameBananaSort::New, "mods.browse.sort.new"),
    (GameBananaSort::Updated, "mods.browse.sort.updated"),
    (GameBananaSort::Likes, "mods.browse.sort.likes"),
    (GameBananaSort::Views, "mods.browse.sort.views"),
    (GameBananaSort::Downloads, "mods.browse.sort.downloads"),
];

// ------------ The Rules ------------
// Relevance is a sort only while searching; the page size falls back to 16; category 0 is all of them; the line
// under the toolbar warns, or says how much of a search Peebify loaded; the pager names the last page when known.

// Returns the sorts the menu offers, with Relevance only while searching.
pub fn sort_choices(searching: bool) -> Vec<(GameBananaSort, &'static str)> {
    SORTS.iter().copied().filter(|(sort, _)| searching || *sort != GameBananaSort::Relevance).collect()
}

// Reads a page size setting, falling back to 16 when it is empty, zero or not a number.
pub fn per_page_of(value: &str) -> u32 {
    value.trim().parse::<u32>().ok().filter(|n| *n > 0).unwrap_or(16)
}

// Reads a category choice as its id, giving none for all categories.
pub fn category_of(value: &str) -> Option<i64> {
    value.parse::<i64>().ok().filter(|id| *id != 0)
}

// Returns the trimmed search text when it differs from the query in use, else nothing.
pub fn settled_query(input: &str, query: &str) -> Option<String> {
    let next = input.trim();
    (next != query).then(|| next.to_string())
}

// Returns the line under the toolbar, a warning when not searching or how much a search loaded.
pub fn summary(query: &str, matches: (f64, f64, bool)) -> String {
    let (shown, total, truncated) = matches;
    let text = |value: &str| Arg::Text(value.to_string());
    match (query.is_empty(), truncated) {
        (true, _) => t("mods.browse.disclaimer"),
        (false, true) => tv(
            "mods.browse.truncated",
            &[("shown", Arg::Number(shown)), ("total", Arg::Number(total)), ("query", text(query))],
        ),
        (false, false) => tv("mods.browse.allMatches", &[("query", text(query))]),
    }
}

// Returns the pager line, naming the last page when there is more than one.
pub fn page_line(page: u32, total_pages: f64) -> String {
    let page = ("page", Arg::Number(f64::from(page)));
    if total_pages > 1.0 {
        tv("mods.browse.pageOf", &[page, ("total", Arg::Number(total_pages))])
    } else {
        tv("mods.browse.page", &[page])
    }
}

// Returns the empty list line, naming the search when there was one.
fn empty_text(query: &str) -> String {
    if query.is_empty() {
        t("mods.browse.noMods")
    } else {
        tv("mods.browse.nothingFound", &[("query", Arg::Text(query.to_string()))])
    }
}

// ------------ Where Each Game Was Left ------------
// The search, sorts, category and page per game, each game's categories once read, and the last page of mods shown
// there, which shows again at once while it is read afresh. The drawer keeps its own, as it ran in its own web page.

#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub input: String,
    pub query: String,
    pub sort: GameBananaSort,
    pub search_sort: GameBananaSort,
    pub category: String,
    pub page: u32,
}

impl Default for Place {
    // Returns a fresh place on page one with all categories, sorted newest first.
    fn default() -> Place {
        Place {
            input: String::new(),
            query: String::new(),
            sort: GameBananaSort::New,
            search_sort: GameBananaSort::Relevance,
            category: ALL_CATEGORIES.to_string(),
            page: 1,
        }
    }
}

impl Place {
    // Returns the sort in use, the search sort while a query is set.
    pub fn active_sort(&self) -> GameBananaSort {
        if self.query.is_empty() {
            self.sort
        } else {
            self.search_sort
        }
    }
}

#[derive(Default)]
struct Remembered {
    places: HashMap<(bool, GameId), Place>,
    categories: HashMap<(bool, GameId), Vec<GameBananaCategory>>,
    shelves: HashMap<(bool, GameId), (Place, String, FeedPage)>,
}

// Returns the remembered page only when it was shown for the same place and page size.
fn shelved<'a>(shelf: Option<&'a (Place, String, FeedPage)>, place: &Place, per_page: &str) -> Option<&'a FeedPage> {
    shelf.filter(|(at, size, _)| at == place && size == per_page).map(|(_, _, page)| page)
}

// ------------ Opening A Mod ------------
// A mod's page starts from what its card knew, or from the id, name and picture another view handed over.

pub struct Seed {
    pub id: i64,
    pub name: String,
    pub thumbnail: Option<String>,
    pub from: Option<GameBananaMod>,
}

// Builds a starting mod profile from a seed, keeping what its card already knew.
pub fn seeded_profile(seed: Seed) -> GameBananaProfile {
    let images = seed.thumbnail.map(|url| GameBananaImage { url: url.clone(), thumb_url: url, hero_url: None });
    let images = images.into_iter().collect();
    let base = GameBananaProfile { id: seed.id, name: seed.name, images, ..GameBananaProfile::default() };
    match seed.from {
        Some(from) => GameBananaProfile {
            profile_url: from.profile_url,
            version: from.version,
            likes: from.likes,
            views: from.views,
            updated_at: from.updated_at,
            submitter: from.submitter,
            category: from.category,
            ..base
        },
        None => base,
    }
}

// ------------ Answers ------------
// Backend replies land in an inbox the view shares with its calls; posting one marks the mods bit, so the view's
// next update takes them.

pub enum Arrival {
    Feed { token: u64, page: Result<FeedPage, String> },
    Categories(Vec<GameBananaCategory>),
    Detail { token: u64, done: Done },
}

#[derive(Clone, Default)]
pub struct Inbox(Rc<RefCell<Vec<Arrival>>>);

impl Inbox {
    // Queues a backend reply for the view and marks the mods bit so the next update takes it.
    pub fn post(&self, cx: &mut Cx, arrival: Arrival) {
        if let Ok(mut held) = self.0.try_borrow_mut() {
            held.push(arrival);
        }
        cx.stores.changed.insert(Changed::MODS);
    }

    // Takes every queued reply, leaving the inbox empty.
    fn take(&self) -> Vec<Arrival> {
        self.0.try_borrow_mut().map(|mut held| std::mem::take(&mut *held)).unwrap_or_default()
    }
}

// ------------ Shared Looks ------------
// One line of text that trims with an ellipsis inside a flex row, an icon beside a number, a top margin, and a
// centred message of a line or two with an optional Retry under it.

// Returns a one-line text look that trims with an ellipsis.
pub fn line(text: &str, size: f32, weight: u16, color: Color) -> TextLook {
    let mut look = label(text, super::sans(size, weight), color);
    look.trim = Trim::Ellipsis;
    look
}

// Returns a flex style that may shrink below its content's width.
pub fn shrinking() -> Style {
    Style { min: (Dim::Px(0.0), Dim::Auto), shrink: 1.0, ..flow() }
}

// Draws an icon beside a number, as on a mod card's likes and views.
pub fn stat(scene: &mut Scene, parent: NodeId, icon: &'static [&'static str], size: f32, text: &str, font: f32) {
    let row = scene.add(parent, Content::Group);
    scene.set_style(row, Style { align: Align::Center, gap: (4.0, 0.0), shrink: 0.0, ..flow() });
    let color = white(1.0);
    plant_icon(scene, row, Icon { shape: icon, size, spin: false }, color);
    let number = scene.add(row, Content::Text(label(text, super::sans(font, 400), color)));
    scene.set_style(number, flow());
}

// Returns margins with only the top set.
pub fn margin_top(top: f32) -> Edges<Dim> {
    Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) }
}

// Draws a centred message of a line or two, with a Retry button under it when asked.
pub fn message(
    cx: &mut Cx,
    slot: NodeId,
    room: f32,
    lines: &[(String, f32, Color)],
    retry: Option<f32>,
) -> Option<(NodeId, Option<ActionButton>)> {
    let scene = cx.scene()?;
    let node = scene.add(slot, Content::Group);
    let padding = Edges { top: room, right: 0.0, bottom: room, left: 0.0 };
    scene.set_style(node, Style { direction: Direction::Column, align: Align::Center, padding, ..flow() });
    for (at, (text, size, color)) in lines.iter().enumerate() {
        let mut look = label(text, super::sans(*size, 400), *color);
        (look.centered, look.wrap) = (true, Some(WRAPS));
        let words = scene.add(node, Content::Text(look));
        scene.set_style(words, Style { margin: margin_top(if at == 0 { 0.0 } else { 4.0 }), ..flow() });
    }
    let Some(top) = retry else {
        return Some((node, None));
    };
    let row = scene.add(node, Content::Group);
    scene.set_style(row, Style { justify: Align::Center, margin: margin_top(top), ..flow() });
    let props = ButtonProps { label: t("common.retry"), ..ButtonProps::default() };
    Some((node, Some(ActionButton::plant(cx, row, props))))
}

// ------------ The View ------------
// The list of mods, or one mod's page in its place. The host can name the scroller it sits in, so a new page or an
// opened mod scrolls the view's top back into sight, and going back from a mod returns the list to where it was.

#[derive(Clone, Debug, PartialEq)]
pub struct BrowseProps {
    pub game: GameId,
    pub initial_mod: Option<(i64, String, Option<String>)>,
    pub compact: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowseOut {
    Took,
    InitialModHandled,
}

#[derive(Default)]
pub struct Feed {
    pub mods: Vec<GameBananaMod>,
    pub total_pages: f64,
    pub has_more: bool,
    pub matches: (f64, f64, bool),
    pub loading: bool,
    pub error: Option<String>,
    behind: bool,
    token: u64,
    shown_page: Option<u32>,
    version: u64,
}

impl Feed {
    // Takes in a fetched page of mods with its page count and match numbers.
    fn show(&mut self, page: FeedPage) {
        self.mods = page.mods;
        self.total_pages = page.total_pages;
        self.has_more = page.has_more;
        self.matches = (page.matches, page.total_matches, page.truncated);
    }

    // Tells whether a fetched page matches what the feed already shows.
    fn same(&self, page: &FeedPage) -> bool {
        self.mods == page.mods
            && self.total_pages == page.total_pages
            && self.has_more == page.has_more
            && self.matches == (page.matches, page.total_matches, page.truncated)
    }

    // Tells whether a fresh page is loading over a list that is not just a remembered one.
    fn busy(&self) -> bool {
        self.loading && !self.behind
    }
}

pub struct State {
    pub game: GameId,
    pub compact: bool,
    pub place: Place,
    pub per_page: String,
    pub categories: Vec<GameBananaCategory>,
    pub feed: Feed,
}

pub struct BrowseMods {
    pub node: NodeId,
    state: State,
    inbox: Inbox,
    pictures: Pictures,
    search_timer: Option<u32>,
    initial_timer: Option<u32>,
    scroller: Option<NodeId>,
    saved_scroll: Option<f32>,
    detail_token: u64,
    list: Option<ListView>,
    detail: Option<ModDetail>,
}

// Reads the mods per page setting, defaulting to 16 when it is unset.
fn per_page_setting(cx: &Cx) -> String {
    let value = cx.stores.settings.value(PER_PAGE_SETTING);
    if value.is_empty() {
        DEFAULT_PER_PAGE.to_string()
    } else {
        value.to_string()
    }
}

impl BrowseMods {
    // Returns the store changes the Browse view redraws on.
    pub fn reads() -> Changed {
        Changed::MODS | Changed::SETTINGS | Changed::LANGUAGE | Changed::NOW
    }

    // Plants the Browse view for a game, restoring where it was left and opening a handed mod if any.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: BrowseProps) -> BrowseMods {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, ..flow() });
                node
            }
            None => parent,
        };
        let key = (props.compact, props.game);
        let remembered = cx.ui.slot::<Remembered>();
        let place = remembered.places.get(&key).cloned().unwrap_or_default();
        let known = remembered.categories.get(&key).cloned();
        let shelf = remembered.shelves.get(&key).cloned();
        let inbox = Inbox::default();
        let per_page = per_page_setting(cx);
        let mut feed = Feed::default();
        if let Some(page) = shelved(shelf.as_ref(), &place, &per_page) {
            feed.show(page.clone());
            (feed.behind, feed.shown_page) = (true, Some(place.page));
        }
        let state = State {
            game: props.game,
            compact: props.compact,
            place,
            per_page,
            categories: known.clone().unwrap_or_default(),
            feed,
        };
        let mut browse = BrowseMods {
            node,
            state,
            inbox,
            pictures: Pictures::default(),
            search_timer: None,
            initial_timer: None,
            scroller: None,
            saved_scroll: None,
            detail_token: 0,
            list: None,
            detail: None,
        };
        if known.is_none() {
            let inbox = browse.inbox.clone();
            game_banana_categories(cx, props.game, move |cx, _, list| inbox.post(cx, Arrival::Categories(list)));
        }
        browse.load(cx);
        match props.initial_mod {
            Some((id, name, thumbnail)) => {
                browse.initial_timer = Some(cx.timer(Duration::ZERO));
                browse.open_seed(cx, Seed { id, name, thumbnail, from: None });
            }
            None => browse.show_list(cx),
        }
        browse
    }

    // Names the scroller the view sits in, so page turns can scroll its top into sight.
    pub fn set_scroller(&mut self, scroller: NodeId) {
        self.scroller = Some(scroller);
    }

    // Takes in replies and page size changes, then redraws, or replants after a language change.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        self.pictures.land();
        for arrival in self.inbox.take() {
            self.arrived(cx, arrival);
        }
        if changed.meets(Changed::SETTINGS) {
            let per_page = per_page_setting(cx);
            if per_page != self.state.per_page {
                self.state.per_page = per_page;
                self.load(cx);
            }
        }
        if changed.meets(Changed::LANGUAGE) {
            self.replant(cx);
        } else {
            self.draw(cx);
        }
        self.pictures.settle();
    }

    // Handles the search wait, scroll restore, the open mod page and the list's controls.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<BrowseOut> {
        match event {
            Event::Timer(id) if self.initial_timer == Some(*id) => {
                self.initial_timer = None;
                return Some(BrowseOut::InitialModHandled);
            }
            Event::Timer(id) if self.search_timer == Some(*id) => {
                self.search_timer = None;
                if let Some(query) = settled_query(&self.state.place.input, &self.state.place.query) {
                    self.state.place.query = query;
                    self.state.place.page = 1;
                    self.load(cx);
                }
                return Some(BrowseOut::Took);
            }
            Event::Sized { node, .. } if self.list.as_ref().is_some_and(|list| list.node == *node) => {
                if let (Some(top), Some(scroller), Some(scene)) = (self.saved_scroll.take(), self.scroller, cx.scene())
                {
                    scroll::scroll_to(scene, scroller, top, false);
                }
                return Some(BrowseOut::Took);
            }
            _ => {}
        }
        if let Some(detail) = self.detail.as_mut() {
            return match detail.event(cx, event, &mut self.pictures)? {
                DetailOut::Back => {
                    self.close_detail(cx);
                    Some(BrowseOut::Took)
                }
                DetailOut::Took => Some(BrowseOut::Took),
            };
        }
        let out = self.list.as_mut()?.event(cx, event, &self.state)?;
        self.chose(cx, out);
        Some(BrowseOut::Took)
    }

    // Removes the list or mod page and the view's node from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        if let Some(list) = self.list.take() {
            list.remove(cx);
        }
        if let Some(detail) = self.detail.take() {
            detail.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // ------------ Loading ------------
    // Every change of page, sort, search, category or page size asks again; only the newest answer is kept. A
    // failed feed empties the list; a new page scrolls the view's top into sight.

    // Saves the current place for this game so the view returns to it next time.
    fn remember(&mut self, cx: &mut Cx) {
        let key = (self.state.compact, self.state.game);
        cx.ui.slot::<Remembered>().places.insert(key, self.state.place.clone());
    }

    // Asks for the feed page for the current place, so only the newest answer will be kept.
    fn load(&mut self, cx: &mut Cx) {
        self.remember(cx);
        let feed = &mut self.state.feed;
        feed.behind &= feed.token == 0;
        feed.token += 1;
        (feed.loading, feed.error) = (true, None);
        let place = &self.state.place;
        let query = FeedQuery {
            page: place.page,
            sort: place.active_sort(),
            query: place.query.clone(),
            category: category_of(&place.category),
            per_page: per_page_of(&self.state.per_page),
        };
        let (inbox, token) = (self.inbox.clone(), feed.token);
        game_banana_feed(cx, self.state.game, query, move |cx, _, page| inbox.post(cx, Arrival::Feed { token, page }));
        self.draw(cx);
    }

    // Routes a reply to the feed, the category list or the open mod page, dropping stale ones.
    fn arrived(&mut self, cx: &mut Cx, arrival: Arrival) {
        match arrival {
            Arrival::Feed { token, page } if token == self.state.feed.token => self.fed(cx, page),
            Arrival::Feed { .. } => {}
            Arrival::Categories(list) => {
                if !list.is_empty() {
                    let key = (self.state.compact, self.state.game);
                    cx.ui.slot::<Remembered>().categories.insert(key, list.clone());
                }
                self.state.categories = list;
            }
            Arrival::Detail { token, done } if token == self.detail_token => {
                if let Some(detail) = self.detail.as_mut() {
                    detail.arrived(done);
                }
            }
            Arrival::Detail { .. } => {}
        }
    }

    // Takes in a feed answer, ignoring one that matches the remembered page and scrolling up on a page turn.
    fn fed(&mut self, cx: &mut Cx, page: Result<FeedPage, String>) {
        let feed = &mut self.state.feed;
        feed.loading = false;
        let behind = std::mem::take(&mut feed.behind);
        if behind && page.as_ref().map_or(true, |page| feed.same(page)) {
            return;
        }
        feed.version += 1;
        match page {
            Err(error) => {
                feed.error = Some(error);
                feed.mods.clear();
            }
            Ok(page) => {
                let key = (self.state.compact, self.state.game);
                let shelf = (self.state.place.clone(), self.state.per_page.clone(), page.clone());
                cx.ui.slot::<Remembered>().shelves.insert(key, shelf);
                feed.show(page);
                let current = self.state.place.page;
                let turned = feed.shown_page.is_some_and(|shown| shown != current);
                feed.shown_page = Some(current);
                if turned {
                    self.reveal_top(cx);
                }
            }
        }
    }

    // Scrolls the view's top back into sight when it sits above the scroller's top.
    fn reveal_top(&mut self, cx: &mut Cx) {
        let (Some(scroller), node) = (self.scroller, self.node) else {
            return;
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        let (Some(top), Some(view)) = (scene.bounds(node), scene.bounds(scroller)) else {
            return;
        };
        if top.y < view.y {
            let offset = scroll::offset(scene, scroller) + top.y - view.y - SCROLL_MARGIN;
            scroll::scroll_to(scene, scroller, offset.max(0.0), false);
        }
    }

    // ------------ Choosing ------------
    // Typing waits 400 ms before it searches; a category, sort or page size starts again at page one.

    // Acts on a list choice, waiting before a search and going back to page one on a new filter.
    fn chose(&mut self, cx: &mut Cx, out: ListOut) {
        if let ListOut::Typed(input) = out {
            self.state.place.input = input;
            self.remember(cx);
            let place = &self.state.place;
            self.search_timer = settled_query(&place.input, &place.query).map(|_| cx.timer(SEARCH_WAIT));
            return;
        }
        let place = &mut self.state.place;
        match out {
            ListOut::Typed(_) | ListOut::Took => return,
            ListOut::Category(value) => (place.category, place.page) = (value, 1),
            ListOut::Sort(value) => {
                let sort = value.parse().unwrap_or_default();
                if place.query.is_empty() {
                    place.sort = sort;
                } else {
                    place.search_sort = sort;
                }
                place.page = 1;
            }
            ListOut::PerPage(value) => {
                store::set(cx, PER_PAGE_SETTING, &value);
                self.state.per_page = value;
                self.state.place.page = 1;
            }
            ListOut::Retry => {}
            ListOut::Previous => place.page = place.page.saturating_sub(1).max(1),
            ListOut::Next => place.page += 1,
            ListOut::Open(at) => {
                let Some(found) = self.state.feed.mods.get(at).cloned() else {
                    return;
                };
                self.saved_scroll = match (self.scroller, cx.scene()) {
                    (Some(scroller), Some(scene)) => Some(scroll::offset(scene, scroller)),
                    _ => None,
                };
                let seed = Seed {
                    id: found.id,
                    name: found.name.clone(),
                    thumbnail: found.thumbnail_url.clone(),
                    from: Some(found),
                };
                return self.open_seed(cx, seed);
            }
        }
        self.load(cx);
    }

    // ------------ Showing ------------
    // Only one of the list and a mod's page is planted at a time; the list's state stays here while a mod is open.

    // Plants the list when it is not already shown.
    fn show_list(&mut self, cx: &mut Cx) {
        if self.list.is_none() {
            self.list = Some(ListView::plant(cx, self.node, &self.state, &mut self.pictures));
        }
    }

    // Replaces the list with a mod's page, starting from the seed, and loads its details.
    fn open_seed(&mut self, cx: &mut Cx, seed: Seed) {
        if let Some(list) = self.list.take() {
            list.remove(cx);
        }
        if let Some(old) = self.detail.take() {
            old.remove(cx);
        }
        self.detail_token += 1;
        let owner = Owner { game: self.state.game, token: self.detail_token, inbox: self.inbox.clone() };
        self.detail = ModDetail::plant(cx, self.node, owner, DetailState::seeded(seed), &mut self.pictures);
        if let Some(detail) = self.detail.as_mut() {
            detail.load(cx, false);
        }
        self.reveal_top(cx);
    }

    // Closes the mod page and shows the list again.
    fn close_detail(&mut self, cx: &mut Cx) {
        if let Some(detail) = self.detail.take() {
            detail.remove(cx);
        }
        self.show_list(cx);
    }

    // Redraws the list or the open mod page from the current state.
    fn draw(&mut self, cx: &mut Cx) {
        if let Some(list) = self.list.as_mut() {
            list.draw(cx, &self.state, &mut self.pictures);
        }
        if let Some(detail) = self.detail.as_mut() {
            detail.update(cx, &mut self.pictures);
        }
    }

    // Plants the list again so its text follows a new language, and refreshes the mod page.
    fn replant(&mut self, cx: &mut Cx) {
        if let Some(list) = self.list.take() {
            list.remove(cx);
            self.show_list(cx);
        }
        if let Some(detail) = self.detail.as_mut() {
            detail.update(cx, &mut self.pictures);
        }
    }
}

// ------------ The List ------------
// The toolbar, the warning or search line and install progress sit above the feed and its pager.
// While a new page loads the old cards stay, dimmed and still, instead of placeholders.

enum ListOut {
    Took,
    Typed(String),
    Category(String),
    Sort(String),
    PerPage(String),
    Retry,
    Open(usize),
    Previous,
    Next,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyKind {
    Failed,
    Waiting,
    Empty,
    Grid,
}

// Tells which body the feed shows, a failure, placeholders, an empty line or the cards.
fn body_kind(feed: &Feed) -> BodyKind {
    match (&feed.error, feed.loading, feed.mods.is_empty()) {
        (Some(_), _, _) => BodyKind::Failed,
        (None, true, true) => BodyKind::Waiting,
        (None, false, true) => BodyKind::Empty,
        (None, _, false) => BodyKind::Grid,
    }
}

struct Body {
    node: NodeId,
    retry: Option<ActionButton>,
    cards: Vec<Card>,
}

impl Body {
    // Removes the body's Retry button, its cards and its node.
    fn remove(self, cx: &mut Cx) {
        if let Some(retry) = self.retry {
            retry.remove(cx);
        }
        for card in self.cards {
            card.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

struct Pager {
    node: NodeId,
    line: NodeId,
    previous: ActionButton,
    next: ActionButton,
}

struct ListView {
    node: NodeId,
    search: SearchField,
    category: Select,
    sort: Select,
    per_page: Select,
    summary: NodeId,
    progress: ModProgressRow,
    body_slot: NodeId,
    body: Option<Body>,
    drawn: Option<(BodyKind, u64, u32)>,
    dimmed: bool,
    pager_slot: NodeId,
    pager: Option<Pager>,
}

// Returns the search field's props, naming the game in the placeholder.
fn search_props(state: &State) -> SearchProps {
    SearchProps {
        value: state.place.input.clone(),
        placeholder: tv("mods.browse.searchPlaceholder", &[("game", Arg::Text(game(state.game).name.to_string()))]),
        aria: t("mods.browse.searchLabel"),
        min_width: 0.0,
    }
}

// Returns the category menu's props, with All categories first.
fn category_props(state: &State) -> SelectProps {
    let all = (ALL_CATEGORIES.to_string(), t("mods.browse.allCategories"));
    let listed = state.categories.iter().map(|c| (c.id.to_string(), c.name.clone()));
    let options = std::iter::once(all).chain(listed).collect();
    SelectProps { value: state.place.category.clone(), options, disabled: false, aria: Some(t("mods.browse.category")) }
}

// Returns the sort menu's props for whether a search is in use.
fn sort_props(state: &State) -> SelectProps {
    let options =
        sort_choices(!state.place.query.is_empty()).into_iter().map(|(sort, key)| (sort.as_str().to_string(), t(key)));
    let value = state.place.active_sort().as_str().to_string();
    SelectProps { value, options: options.collect(), disabled: false, aria: Some(t("common.sort")) }
}

// Returns the page size menu's props.
fn per_page_props(state: &State) -> SelectProps {
    let label = |n: &str| tv("mods.browse.perPage", &[("n", Arg::Text(n.to_string()))]);
    let options = PER_PAGE_OPTIONS.iter().map(|n| (n.to_string(), label(n))).collect();
    SelectProps { value: state.per_page.clone(), options, disabled: false, aria: Some(t("mods.browse.perPageLabel")) }
}

// Returns a pager button's props with its chevron.
fn pager_props(key: &str, icon: &'static [&'static str], disabled: bool) -> ButtonProps {
    let icon = Some(Icon { shape: icon, size: 15.0, spin: false });
    ButtonProps { label: t(key), icon, disabled, ..ButtonProps::default() }
}

// Returns the card grid style, filling columns at least 240 px wide.
fn grid_style() -> Style {
    Style { display: Display::Grid, columns: Columns::Fill { min: CARD_LEAST }, gap: (12.0, 12.0), ..flow() }
}

impl ListView {
    // Plants the list with its toolbar, summary line, progress row, body and pager.
    fn plant(cx: &mut Cx, parent: NodeId, state: &State, pictures: &mut Pictures) -> ListView {
        let (node, toolbar) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, ..flow() });
                scene.watch_size(node, true);
                let toolbar = scene.add(node, Content::Group);
                let margin = Edges { bottom: Dim::Px(16.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(toolbar, Style { align: Align::Center, gap: (8.0, 0.0), margin, ..flow() });
                (node, toolbar)
            }
            None => (parent, parent),
        };
        let search = SearchField::plant(cx, toolbar, search_props(state));
        let category = Select::plant(cx, toolbar, category_props(state));
        let sort = Select::plant(cx, toolbar, sort_props(state));
        let per_page = Select::plant(cx, toolbar, per_page_props(state));
        let summary = cx.scene().map_or(node, |scene| {
            let summary = scene.add(node, Content::Text(label("", super::sans(12.0, 400), white(0.55))));
            let margin = Edges { bottom: Dim::Px(16.0), ..Edges::all(Dim::Px(0.0)) };
            scene.set_style(summary, Style { margin, ..flow() });
            summary
        });
        let progress = ModProgressRow::plant(cx, node, state.game.as_str());
        let (body_slot, pager_slot) = cx.scene().map_or((node, node), |scene| {
            let body = scene.add(node, Content::Group);
            scene.set_style(body, Style { direction: Direction::Column, ..flow() });
            let pager = scene.add(node, Content::Group);
            scene.set_style(pager, Style { direction: Direction::Column, ..flow() });
            (body, pager)
        });
        let mut list = ListView {
            node,
            search,
            category,
            sort,
            per_page,
            summary,
            progress,
            body_slot,
            body: None,
            drawn: None,
            dimmed: false,
            pager_slot,
            pager: None,
        };
        list.draw(cx, state, pictures);
        list
    }

    // Updates the toolbar and summary, replants the body when it changed, and dims it while loading.
    fn draw(&mut self, cx: &mut Cx, state: &State, pictures: &mut Pictures) {
        self.search.set(cx, search_props(state));
        self.category.set(cx, category_props(state));
        self.sort.set(cx, sort_props(state));
        self.per_page.set(cx, per_page_props(state));
        let line = summary(&state.place.query, state.feed.matches);
        let summary = self.summary;
        if let Some(scene) = cx.scene() {
            let mut look = label(&line, super::sans(12.0, 400), white(0.55));
            look.wrap = Some(WRAPS);
            scene.set_content(summary, Content::Text(look));
        }
        self.progress.update(cx, state.game.as_str());
        let kind = body_kind(&state.feed);
        let per_page = if kind == BodyKind::Waiting { per_page_of(&state.per_page) } else { 0 };
        let drawn = (kind, state.feed.version, per_page);
        if self.drawn != Some(drawn) {
            self.drawn = Some(drawn);
            self.plant_body(cx, kind, state, pictures);
        }
        if let Some(body) = self.body.as_mut().filter(|_| kind == BodyKind::Grid) {
            let dimmed = state.feed.busy();
            if let (true, Some(scene)) = (dimmed != self.dimmed, cx.scene()) {
                self.dimmed = dimmed;
                let hit = if dimmed { Hit::None } else { Hit::Children };
                scene.set_input(body.node, Input { hit, ..Input::default() });
                scene.animate(body.node, &[(Property::Opacity, if dimmed { 0.5 } else { 1.0 })], css(HOVER_MS));
            }
            for card in body.cards.iter_mut() {
                card.picture(cx, pictures);
            }
        }
        self.draw_pager(cx, state);
    }

    // Replaces the body with a failure, an empty line, placeholder cards or the mod cards.
    fn plant_body(&mut self, cx: &mut Cx, kind: BodyKind, state: &State, pictures: &mut Pictures) {
        if let Some(body) = self.body.take() {
            body.remove(cx);
        }
        self.dimmed = false;
        let slot = self.body_slot;
        let planted = match kind {
            BodyKind::Failed => {
                let shown = feed_error_text(state.feed.error.as_deref().unwrap_or_default());
                let lines = [(shown.title, 13.5, white(0.7)), (shown.text, 12.5, white(0.45))];
                message(cx, slot, 64.0, &lines, Some(16.0))
            }
            BodyKind::Empty => message(cx, slot, 64.0, &[(empty_text(&state.place.query), 13.0, white(0.45))], None),
            BodyKind::Waiting | BodyKind::Grid => cx.scene().map(|scene| {
                let node = scene.add(slot, Content::Group);
                scene.set_style(node, grid_style());
                (node, None)
            }),
        };
        let Some((node, retry)) = planted else {
            return;
        };
        let mut body = Body { node, retry, cards: Vec::new() };
        match (kind, cx.scene()) {
            (BodyKind::Waiting, Some(scene)) => {
                for _ in 0..per_page_of(&state.per_page) {
                    plant_placeholder(scene, node);
                }
            }
            (BodyKind::Grid, _) => {
                body.cards = state.feed.mods.iter().filter_map(|found| Card::plant(cx, node, found)).collect();
                for card in body.cards.iter_mut() {
                    card.picture(cx, pictures);
                }
            }
            _ => {}
        }
        self.body = Some(body);
    }

    // Shows, updates or removes the pager, hiding it after a failure or on an empty first page.
    fn draw_pager(&mut self, cx: &mut Cx, state: &State) {
        let feed = &state.feed;
        let wanted = feed.error.is_none() && (!feed.mods.is_empty() || state.place.page > 1);
        let back = pager_props("common.previous", CHEVRON_LEFT, state.place.page <= 1 || feed.busy());
        let on = pager_props("common.next", CHEVRON_RIGHT, feed.busy() || !feed.has_more);
        let text = page_line(state.place.page, feed.total_pages);
        match (wanted, self.pager.take()) {
            (true, Some(mut pager)) => {
                pager.previous.set(cx, back);
                pager.next.set(cx, on);
                if let Some(scene) = cx.scene() {
                    scene.set_content(pager.line, Content::Text(label(&text, super::sans(12.5, 400), white(0.45))));
                }
                self.pager = Some(pager);
            }
            (true, None) => {
                let slot = self.pager_slot;
                let Some(scene) = cx.scene() else {
                    return;
                };
                let node = scene.add(slot, Content::Group);
                let style = Style { align: Align::Center, justify: Align::Between, margin: margin_top(20.0), ..flow() };
                scene.set_style(node, style);
                let line = scene.add(node, Content::Text(label(&text, super::sans(12.5, 400), white(0.45))));
                scene.set_style(line, flow());
                let buttons = scene.add(node, Content::Group);
                scene.set_style(buttons, Style { gap: (8.0, 0.0), ..flow() });
                let previous = ActionButton::plant(cx, buttons, back);
                let next = ActionButton::plant(cx, buttons, on);
                self.pager = Some(Pager { node, line, previous, next });
            }
            (false, Some(pager)) => {
                if let Some(scene) = cx.scene() {
                    scene.remove(pager.node);
                }
            }
            (false, None) => {}
        }
    }

    // Turns a toolbar, Retry, card or pager event into the list's choice.
    fn event(&mut self, cx: &mut Cx, event: &Event, state: &State) -> Option<ListOut> {
        match self.search.event(cx, event) {
            Some(SearchOut::Changed(text)) => return Some(ListOut::Typed(text)),
            Some(SearchOut::Cleared) => return Some(ListOut::Typed(String::new())),
            None => {}
        }
        if let Some(value) = self.category.event(cx, event) {
            return Some(ListOut::Category(value));
        }
        if let Some(value) = self.sort.event(cx, event) {
            return Some(ListOut::Sort(value));
        }
        if let Some(value) = self.per_page.event(cx, event) {
            return (value != state.per_page).then_some(ListOut::PerPage(value));
        }
        if self.progress.event(cx, event) {
            return Some(ListOut::Took);
        }
        if let Some(body) = self.body.as_mut() {
            if body.retry.as_mut().and_then(|retry| retry.event(cx, event)).is_some() {
                return Some(ListOut::Retry);
            }
            if let Some(at) = body.cards.iter_mut().position(|card| card.event(cx, event)) {
                return Some(ListOut::Open(at));
            }
        }
        let pager = self.pager.as_mut()?;
        if pager.previous.event(cx, event).is_some() {
            return Some(ListOut::Previous);
        }
        pager.next.event(cx, event).map(|_| ListOut::Next)
    }

    // Removes the list's controls, body and node from the scene.
    fn remove(self, cx: &mut Cx) {
        self.search.remove(cx);
        self.category.remove(cx);
        self.sort.remove(cx);
        self.per_page.remove(cx);
        self.progress.remove(cx);
        if let Some(body) = self.body {
            body.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Mod Detail ------------
// One GameBanana mod's page inside Browse: its name, byline and stats, its pictures with a full-size viewer, its
// description, and its files, each with Install, Update, Cancel or Installed.

const WIDEST: f32 = 980.0;
const INSTALL_PERCENT: f64 = 90.0;
const EMERALD: Color = Color { a: 0.8, ..super::EMERALD_300 };
const BACK: GlyphLook = GlyphLook {
    icon: Icon { shape: ARROW_LEFT, size: 18.0, spin: false },
    pad: 6.0,
    radius: RADIUS_TILE,
    fill: white(0.0),
    hover_fill: white(0.08),
    ink: Ink { rest: white(0.6), hover: white(1.0) },
};

// ------------ What The Page Shows ------------
// The page starts from what the list knew and fills in once the full page arrives.
// A file's button installs it, or updates an older copy of the same file family already installed.

// Returns the byline joining the submitter, category, version and last update that are known.
pub fn subline(profile: &GameBananaProfile, now: f64) -> String {
    let version = profile.version.as_deref().filter(|v| !v.is_empty()).map(|v| format!("v{v}"));
    let when = Some(fmt_relative_days(profile.updated_at, now));
    let parts = [profile.submitter.clone(), profile.category.clone(), version, when];
    parts.into_iter().flatten().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ")
}

// Tells whether the likes and views should show, once non-zero or the page has loaded.
pub fn stats_known(profile: &GameBananaProfile, loading: bool) -> bool {
    profile.likes > 0.0 || profile.views > 0.0 || (!loading && profile.files_error.is_none())
}

// Returns a file's size and version line, empty when neither is known.
pub fn file_meta(file: &GameBananaFile) -> String {
    let size = (file.size_bytes > 0.0).then(|| fmt_bytes(file.size_bytes));
    let version = file.version.as_deref().filter(|v| !v.is_empty()).map(|v| format!("v{v}"));
    [size, version].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstalledCopy {
    pub mod_id: String,
    pub file_id: Option<i64>,
}

// Returns the installed copy of an older file in the same family, which this file would update.
pub fn older_copy(files: &[GameBananaFile], copies: &[InstalledCopy], file: &GameBananaFile) -> Option<InstalledCopy> {
    let (family, added) = (file.family.as_deref()?, file.date_added?);
    copies
        .iter()
        .find(|copy| {
            let old = files.iter().find(|old| Some(old.id) == copy.file_id);
            old.is_some_and(|old| {
                old.id != file.id
                    && old.family.as_deref() == Some(family)
                    && old.date_added.is_some_and(|at| at < added)
            })
        })
        .cloned()
}

// Tells whether an installed copy comes from a file the page no longer lists.
pub fn other_file_installed(files: &[GameBananaFile], copies: &[InstalledCopy]) -> bool {
    copies.iter().filter_map(|copy| copy.file_id).any(|id| !files.iter().any(|file| file.id == id))
}

#[derive(Clone, Debug, PartialEq)]
pub enum ControlKind {
    Installed,
    Installing,
    Cancel { cancelling: bool },
    Install { update: bool, disabled: bool },
}

pub struct Situation {
    pub installed: bool,
    pub mine: bool,
    pub started: bool,
    pub cancelling: bool,
    pub update: bool,
    pub installable: bool,
    pub busy: bool,
}

// Returns which button or status a file's row shows for its install situation.
pub fn control_for(s: &Situation) -> ControlKind {
    match (s.installed, s.mine, s.started) {
        (true, _, _) => ControlKind::Installed,
        (false, true, true) => ControlKind::Installing,
        (false, true, false) => ControlKind::Cancel { cancelling: s.cancelling },
        (false, false, _) => ControlKind::Install { update: s.update, disabled: !s.installable || s.busy },
    }
}

// Returns the installed copies of this mod for the game, empty when another game's mods are loaded.
fn copies_of(cx: &Cx, id: GameId, mod_id: i64) -> Vec<InstalledCopy> {
    let store = &cx.stores.mods;
    if store.loaded_game.as_deref() != Some(id.as_str()) {
        return Vec::new();
    }
    let ours = |entry: &&ModEntry| {
        entry.source.kind == ModSourceKind::Gamebanana && entry.source.gb_mod_id.map(|at| at as i64) == Some(mod_id)
    };
    let copy = |entry: &ModEntry| InstalledCopy {
        mod_id: entry.mod_id.clone(),
        file_id: entry.source.gb_file_id.map(|at| at as i64),
    };
    store.mods.iter().filter(ours).map(copy).collect()
}

// ------------ Kept State ------------
// What the page knows: the mod's page, whether it is still loading, the picked picture and the install outcomes.

#[derive(Default)]
pub struct DetailState {
    pub profile: GameBananaProfile,
    pub loading: bool,
    pub hero: usize,
    pub installed: HashSet<i64>,
    pub install_error: Option<(i64, String)>,
    pub cancelling: bool,
    asked: u64,
    version: u64,
}

impl DetailState {
    // Starts the page state from what the list card knew, marked as loading.
    pub fn seeded(seed: Seed) -> DetailState {
        DetailState { profile: seeded_profile(seed), loading: true, ..DetailState::default() }
    }

    // Returns the picked picture's index, or the first when it is out of range.
    fn hero_at(&self) -> usize {
        (self.hero < self.profile.images.len()).then_some(self.hero).unwrap_or_default()
    }
}

pub enum Done {
    Profile { asked: u64, profile: Option<GameBananaProfile>, retry: bool },
    Installed { file_id: i64, outcome: ModInstall },
    Updated { file_id: i64, old_file: Option<i64>, ok: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetailOut {
    Back,
    Took,
}

// ------------ The Page ------------
// A column at most 980 px wide in the middle: the header, the hero with its thumbnails, the tagline and
// description, then Downloads with the install progress and the files.

pub struct Owner {
    pub game: GameId,
    pub token: u64,
    pub inbox: Inbox,
}

pub struct ModDetail {
    pub node: NodeId,
    owner: Owner,
    state: DetailState,
    back: GlyphButton,
    title: Hint,
    title_text: NodeId,
    subline: NodeId,
    side: NodeId,
    head_drawn: Option<(String, String)>,
    stats: Option<(Option<NodeId>, (bool, u64, u64))>,
    external: Option<IconButton>,
    gallery_slot: NodeId,
    gallery: Option<NodeId>,
    hero: Option<Hero>,
    strip: Option<Strip>,
    texts: NodeId,
    words: Vec<NodeId>,
    texts_drawn: Option<u64>,
    progress: ModProgressRow,
    files_slot: NodeId,
    files: Option<Files>,
    lightbox: Option<Lightbox>,
}

// Tells whether an event should still reach the page while the viewer is open.
fn beneath(event: &Event) -> bool {
    matches!(event, Event::Frame(_) | Event::Focus { .. } | Event::Timer(_) | Event::Image { .. } | Event::Sized { .. })
}

// Returns a plain column style.
fn column() -> Style {
    Style { direction: Direction::Column, ..flow() }
}

// Returns margins with only the given space below.
fn bottom(px: f32) -> Edges<Dim> {
    Edges { bottom: Dim::Px(px), ..Edges::all(Dim::Px(0.0)) }
}

impl ModDetail {
    // Builds the page with its header, gallery, words, install progress and files slots.
    pub fn plant(cx: &mut Cx, at: NodeId, owner: Owner, state: DetailState, pictures: &mut Pictures) -> Option<Self> {
        let game = owner.game;
        let scene = cx.scene()?;
        let node = scene.add(at, Content::Group);
        let size = (Dim::Pct(100.0), Dim::Auto);
        let max = (Dim::Px(WIDEST), Dim::Auto);
        scene.set_style(node, Style { size, max, align_self: Some(Align::Center), ..column() });
        let header = scene.add(node, Content::Group);
        scene.set_style(header, Style { align: Align::Start, gap: (12.0, 0.0), margin: bottom(16.0), ..flow() });
        let back = GlyphButton::plant(scene, header, BACK, &t("mods.browse.backToList"));
        scene.set_style(back.node, Style { margin: margin_top(2.0), ..glyph_style(BACK) });
        let heading = scene.add(header, Content::Group);
        scene.set_style(heading, Style { direction: Direction::Column, grow: 1.0, ..shrinking() });
        let title = Hint::plant(cx, heading, HintProps::default());
        let scene = cx.scene()?;
        scene.set_style(title.node, shrinking());
        let mut name = line("", 18.0, 600, white(1.0));
        name.font = super::display(18.0, 600);
        let title_text = scene.add(title.node, Content::Text(name));
        scene.set_style(title_text, Style { grow: 1.0, ..shrinking() });
        let subline = scene.add(heading, Content::Text(line("", 12.5, 400, white(0.5))));
        scene.set_style(subline, Style { margin: margin_top(2.0), ..shrinking() });
        let side = scene.add(header, Content::Group);
        scene.set_style(side, Style { align: Align::Center, gap: (12.0, 0.0), shrink: 0.0, ..flow() });
        let gallery_slot = scene.add(node, Content::Group);
        scene.set_style(gallery_slot, column());
        let texts = scene.add(node, Content::Group);
        scene.set_style(texts, column());
        let mut heading = label(&t("common.downloads"), super::sans(12.0, 600), white(0.4));
        (heading.upper, heading.tracking_em) = (true, 0.07);
        let downloads = scene.add(node, Content::Text(heading));
        scene.set_style(downloads, Style { margin: bottom(10.0), ..flow() });
        let progress = ModProgressRow::plant(cx, node, game.as_str());
        let scene = cx.scene()?;
        let files_slot = scene.add(node, Content::Group);
        scene.set_style(files_slot, column());
        let mut detail = ModDetail {
            node,
            owner,
            state,
            back,
            title,
            title_text,
            subline,
            side,
            head_drawn: None,
            stats: None,
            external: None,
            gallery_slot,
            gallery: None,
            hero: None,
            strip: None,
            texts,
            words: Vec::new(),
            texts_drawn: None,
            progress,
            files_slot,
            files: None,
            lightbox: None,
        };
        detail.update(cx, pictures);
        Some(detail)
    }

    // Asks for the mod's full page, clearing the old error first when retrying.
    pub fn load(&mut self, cx: &mut Cx, retry: bool) {
        self.state.asked += 1;
        self.state.loading = true;
        if retry {
            self.state.profile.files_error = None;
        }
        let (inbox, token, asked) = (self.owner.inbox.clone(), self.owner.token, self.state.asked);
        game_banana_mod_profile(cx, self.state.profile.id, move |cx, _, profile| {
            inbox.post(cx, Arrival::Detail { token, done: Done::Profile { asked, profile, retry } });
        });
    }

    // Takes the full page or an install outcome, ignoring page answers from an older request.
    pub fn arrived(&mut self, done: Done) {
        let state = &mut self.state;
        match done {
            Done::Profile { asked, .. } if asked != state.asked => {}
            Done::Profile { profile, retry, .. } => {
                state.loading = false;
                state.version += 1;
                match profile {
                    Some(full) => state.profile = full,
                    None => {
                        let key = if retry { "mods.browse.noAnswer" } else { "mods.browse.loadFailed" };
                        state.profile.files_error = Some(t(key));
                    }
                }
            }
            Done::Installed { file_id, outcome } => match outcome {
                ModInstall::Installed { .. } => {
                    state.installed.insert(file_id);
                }
                ModInstall::Failed(text) if !text.is_empty() => state.install_error = Some((file_id, text)),
                ModInstall::Failed(_) | ModInstall::Cancelled => {}
            },
            Done::Updated { file_id, old_file, ok: true } => {
                if let Some(old) = old_file {
                    state.installed.remove(&old);
                }
                state.installed.insert(file_id);
            }
            Done::Updated { .. } => {}
        }
    }

    // Redraws the header, pictures, words, progress, files and the open viewer.
    pub fn update(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        self.draw_header(cx);
        self.draw_gallery(cx, pictures);
        self.draw_texts(cx);
        self.progress.update(cx, self.owner.game.as_str());
        self.draw_files(cx);
        if let Some(props) = self.lightbox.as_ref().and_then(|_| self.viewer_props(cx, pictures, true)) {
            if let Some(lightbox) = self.lightbox.as_mut() {
                lightbox.set(cx, props);
            }
        }
    }

    // Handles the viewer, back, the GameBanana link, pictures, progress and file buttons.
    pub fn event(&mut self, cx: &mut Cx, event: &Event, pictures: &mut Pictures) -> Option<DetailOut> {
        if let Some(lightbox) = self.lightbox.as_mut() {
            let out = lightbox.event(cx, event);
            match out {
                Some(LightboxOut::Close) => lightbox.close(cx),
                Some(LightboxOut::Step(at)) => self.show(cx, at, pictures),
                Some(LightboxOut::Gone) => self.lightbox = None,
                None if !beneath(event) => return None,
                None => {}
            }
            if out.is_some() {
                return Some(DetailOut::Took);
            }
        }
        if self.back.event(cx, event).is_some() {
            return Some(DetailOut::Back);
        }
        if self.title.event(cx, event) {
            return Some(DetailOut::Took);
        }
        if self.external.as_mut().and_then(|button| button.event(cx, event)).is_some() {
            if let Some(url) = self.state.profile.profile_url.clone() {
                open_external(cx, &url);
            }
            return Some(DetailOut::Took);
        }
        if let Some(open) = self.hero.as_mut().and_then(|hero| hero.event(cx, event)) {
            if open {
                self.open_viewer(cx, pictures);
            }
            return Some(DetailOut::Took);
        }
        if let Some(at) = self.strip.as_mut().and_then(|strip| strip.event(cx, event)) {
            self.show(cx, at, pictures);
            return Some(DetailOut::Took);
        }
        if self.progress.event(cx, event) {
            return Some(DetailOut::Took);
        }
        let pressed = self.files.as_mut().and_then(|files| files.event(cx, event))?;
        match pressed {
            Pressed::Retry => {
                self.load(cx, true);
                self.draw_files(cx);
            }
            Pressed::File(file_id) => self.pressed(cx, file_id),
        }
        Some(DetailOut::Took)
    }

    // Takes the page, its viewer and its tooltips out of the scene.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(lightbox) = self.lightbox {
            lightbox.remove(cx);
        }
        self.title.remove(cx);
        if let Some(external) = self.external {
            external.remove(cx);
        }
        if let Some(files) = self.files {
            files.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // ------------ The Header ------------
    // The back arrow, the name (its full text on hover) and byline, the likes and views once known, and the link to
    // the mod on GameBanana.

    // Draws the name, byline, stats and the GameBanana link, redrawing only what changed.
    fn draw_header(&mut self, cx: &mut Cx) {
        let now = text::now(cx.ui);
        let profile = &self.state.profile;
        let head = (profile.name.clone(), subline(profile, now));
        let known = stats_known(profile, self.state.loading);
        let stats = (known, profile.likes.to_bits(), profile.views.to_bits());
        let (likes, views) = (fmt_compact(profile.likes), fmt_compact(profile.views));
        let linked = profile.profile_url.is_some();
        if self.head_drawn.as_ref() != Some(&head) {
            let tip = HintProps { tip: Some(head.0.clone()), placement: Placement::Bottom, wrap: None };
            self.title.set(cx, tip);
            if let Some(scene) = cx.scene() {
                let mut name = line(&head.0, 18.0, 600, white(1.0));
                name.font = super::display(18.0, 600);
                scene.set_content(self.title_text, Content::Text(name));
                scene.set_content(self.subline, Content::Text(line(&head.1, 12.5, 400, white(0.5))));
            }
            self.head_drawn = Some(head);
        }
        let side = self.side;
        if self.stats.as_ref().map(|(_, drawn)| *drawn) != Some(stats) {
            let Some(scene) = cx.scene() else {
                return;
            };
            if let Some((Some(old), _)) = self.stats.take() {
                scene.remove(old);
            }
            let group = known.then(|| {
                let group = scene.insert(side, 0, Content::Group);
                scene.set_style(group, Style { align: Align::Center, gap: (12.0, 0.0), ..flow() });
                scene.set(group, Property::Opacity, 0.45);
                stat(scene, group, HEART, 12.0, &likes, 12.0);
                stat(scene, group, EYE, 12.0, &views, 12.0);
                group
            });
            self.stats = Some((group, stats));
        }
        match (linked, self.external.is_some()) {
            (true, false) => {
                let look = IconLook {
                    side: 28.0,
                    radius: RADIUS_TILE,
                    fill: white(0.0),
                    hover_fill: white(0.08),
                    ink: Ink { rest: white(0.5), hover: white(1.0) },
                    press_scale: None,
                };
                let icon = Some(Icon { shape: EXTERNAL_LINK, size: 16.0, spin: false });
                let props =
                    IconButtonProps { label: t("mods.browse.openOnGameBanana"), icon, look, ..Default::default() };
                self.external = Some(IconButton::plant(cx, side, props));
            }
            (false, true) => {
                if let Some(external) = self.external.take() {
                    external.remove(cx);
                }
            }
            _ => {}
        }
    }

    // ------------ The Pictures ------------
    // The hero shows the picked picture (its small preview first, when GameBanana has one) with an "i of n" chip;
    // a thumbnail strip below picks another. A click on the hero opens the viewer at the same picture.

    // Draws the hero and thumbnail strip for the picked picture, or removes the gallery with no pictures.
    fn draw_gallery(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        let images = self.state.profile.images.clone();
        let Some(scene) = cx.scene() else {
            return;
        };
        if images.is_empty() {
            if let Some(gallery) = self.gallery.take() {
                scene.remove(gallery);
            }
            (self.hero, self.strip) = (None, None);
            return;
        }
        let gallery = *self.gallery.get_or_insert_with(|| {
            let gallery = scene.add(self.gallery_slot, Content::Group);
            scene.set_style(gallery, Style { margin: bottom(16.0), ..column() });
            gallery
        });
        let at = self.state.hero_at();
        let shown = &images[at];
        let preview = shown.hero_url.clone().filter(|preview| *preview != shown.url && !preview.is_empty());
        if self.hero.as_ref().is_none_or(|hero| hero.url != shown.url) {
            if let Some(old) = self.hero.take() {
                scene.remove(old.button);
            }
            self.hero = Some(Hero::plant(scene, gallery, shown.url.clone(), preview));
        }
        if let Some(hero) = self.hero.as_mut() {
            hero.chip(scene, at, images.len());
        }
        let thumbs: Vec<String> = images.iter().map(|image| image.thumb_url.clone()).collect();
        let wanted = images.len() > 1;
        if !wanted || self.strip.as_ref().is_some_and(|strip| strip.urls != thumbs) {
            if let Some(old) = self.strip.take() {
                scene.remove(old.node);
            }
        }
        if wanted && self.strip.is_none() {
            self.strip = Some(Strip::plant(scene, gallery, thumbs));
        }
        if let Some(strip) = self.strip.as_mut() {
            strip.select(scene, at);
        }
        if let Some(hero) = self.hero.as_mut() {
            hero.picture(cx, pictures);
        }
        if let Some(strip) = self.strip.as_mut() {
            strip.pictures(cx, pictures);
        }
    }

    // Shows the picture at the given index in the gallery and in the open viewer.
    fn show(&mut self, cx: &mut Cx, at: usize, pictures: &mut Pictures) {
        self.state.hero = at;
        self.draw_gallery(cx, pictures);
        let viewing = self.lightbox.is_some();
        if let Some(props) = self.viewer_props(cx, pictures, viewing) {
            if let Some(lightbox) = self.lightbox.as_mut() {
                lightbox.set(cx, props);
            }
        }
    }

    // Returns the viewer's settings for the picked picture, also asking for its neighbours.
    fn viewer_props(&self, cx: &mut Cx, pictures: &mut Pictures, viewing: bool) -> Option<LightboxProps> {
        let images = &self.state.profile.images;
        let at = self.state.hero_at();
        let url = images.get(at)?.url.clone();
        let picture = pictures.want(cx, &url);
        for near in [at.checked_sub(1), Some(at + 1)].into_iter().flatten() {
            if let Some(image) = images.get(near) {
                pictures.want(cx, &image.url);
                if viewing {
                    warm_picture(cx, &image.url);
                }
            }
        }
        let (title, index, count) = (self.state.profile.name.clone(), at, images.len());
        Some(LightboxProps { title, url, index, count, picture })
    }

    // Opens the full-size viewer at the picked picture, unless it is already open.
    fn open_viewer(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        if self.lightbox.is_some() {
            return;
        }
        if let Some(props) = self.viewer_props(cx, pictures, true) {
            self.lightbox = Lightbox::open(cx, props);
        }
    }

    // ------------ The Words ------------
    // The tagline and the description as GameBanana wrote them, its line breaks kept.

    // Draws the tagline and description, only when the page's content has changed.
    fn draw_texts(&mut self, cx: &mut Cx) {
        if self.texts_drawn == Some(self.state.version) {
            return;
        }
        self.texts_drawn = Some(self.state.version);
        let (texts, profile) = (self.texts, &self.state.profile);
        let Some(scene) = cx.scene() else {
            return;
        };
        for node in self.words.drain(..) {
            scene.remove(node);
        }
        if let Some(tagline) = profile.tagline.as_deref().filter(|tagline| !tagline.is_empty()) {
            let mut look = label(tagline, super::sans(13.5, 500), white(0.8));
            look.wrap = Some(WRAPS);
            let node = scene.add(texts, Content::Text(look));
            scene.set_style(node, Style { margin: bottom(12.0), ..flow() });
            self.words.push(node);
        }
        if !profile.description.is_empty() {
            let mut look = label(&profile.description, super::sans(13.0, 400), white(0.6));
            (look.wrap, look.line_height) = (Some(WRAPS), LineHeight::Times(1.6));
            let node = scene.add(texts, Content::Text(look));
            scene.set_style(node, Style { margin: bottom(20.0), ..flow() });
            self.words.push(node);
        }
    }

    // ------------ The Files ------------
    // Placeholders while the first answer is out, the failure with Retry, a line when there are no files, or one
    // row per file. Each row's button follows the install state the mods store holds.

    // Rebuilds the files section when its kind changes and updates each row's button and notes.
    fn draw_files(&mut self, cx: &mut Cx) {
        let profile = &self.state.profile;
        let kind = files_kind(profile, self.state.loading);
        let drawn = (kind, self.state.version);
        if self.files.as_ref().map(|files| (files.kind, files.version)) != Some(drawn) {
            if let Some(old) = self.files.take() {
                old.remove(cx);
            }
            self.files = Files::plant(cx, self.files_slot, kind, self.state.version, profile);
        }
        let game_id = self.owner.game.as_str();
        let copies = copies_of(cx, self.owner.game, profile.id);
        let installed_ids: HashSet<i64> = copies.iter().filter_map(|copy| copy.file_id).collect();
        let active = active_install_for(&cx.stores.mods.installing, game_id);
        let started = cx
            .stores
            .mods
            .progress
            .as_ref()
            .is_some_and(|progress| progress.game_id == game_id && progress.percentage >= INSTALL_PERCENT);
        let looks: Vec<RowLook> = profile
            .files
            .iter()
            .map(|file| {
                let older = older_copy(&profile.files, &copies, file).is_some();
                let situation = Situation {
                    installed: self.state.installed.contains(&file.id) || installed_ids.contains(&file.id),
                    mine: active.as_deref() == Some(mod_install_key(game_id, profile.id, file.id).as_str()),
                    started,
                    cancelling: self.state.cancelling,
                    update: older,
                    installable: file.installable,
                    busy: active.is_some(),
                };
                let error =
                    self.state.install_error.as_ref().filter(|(id, _)| *id == file.id).map(|(_, text)| text.clone());
                RowLook { control: control_for(&situation), older: older && file.installable, error }
            })
            .collect();
        let other = other_file_installed(&profile.files, &copies);
        if let Some(files) = self.files.as_mut() {
            files.refresh(cx, other, looks);
        }
    }

    // Cancels the running install of a file, or starts installing or updating it when nothing else runs.
    fn pressed(&mut self, cx: &mut Cx, file_id: i64) {
        let profile = &self.state.profile;
        let Some(file) = profile.files.iter().find(|file| file.id == file_id).cloned() else {
            return;
        };
        let (id, mod_id) = (self.owner.game, profile.id);
        let key = mod_install_key(id.as_str(), mod_id, file.id);
        let active = active_install_for(&cx.stores.mods.installing, id.as_str());
        if active.as_deref() == Some(key.as_str()) {
            self.state.cancelling = true;
            cancel_game_banana_install(cx, id);
            return self.draw_files(cx);
        }
        let copies = copies_of(cx, id, mod_id);
        let older = older_copy(&profile.files, &copies, &file);
        if active.is_some() || !cx.stores.mods.begin_install(&key) {
            return;
        }
        cx.stores.changed.insert(Changed::MODS);
        (self.state.install_error, self.state.cancelling) = (None, false);
        let (inbox, token, name) = (self.owner.inbox.clone(), self.owner.token, profile.name.clone());
        match older {
            Some(copy) => {
                let old_file = copy.file_id;
                update_game_banana_mod(cx, id, &copy.mod_id, Some(file.id), move |cx, _, folder| {
                    finish(cx, id, &key);
                    let ok = folder.is_some();
                    if ok {
                        let vars = [("name", Arg::Text(name)), ("file", Arg::Text(file.file_name.clone()))];
                        let text = tv("mods.browse.updatedText", &vars);
                        notify(cx, Notice::new(NotifType::Success, t("mods.toast.updatedTitle"), text));
                    } else {
                        store::refresh_if_current(cx, id.as_str());
                    }
                    inbox.post(cx, Arrival::Detail { token, done: Done::Updated { file_id, old_file, ok } });
                });
            }
            None => {
                let label = install_label(&name, profile.files.len(), &file.file_name);
                let thumbnail_url = profile.images.first().map(|image| image.thumb_url.clone());
                let request = InstallRequest { mod_id, file_id: file.id, mod_name: label.clone(), thumbnail_url };
                install_game_banana_mod(cx, id, &request, move |cx, _, outcome| {
                    finish(cx, id, &key);
                    if let ModInstall::Installed { already_installed, .. } = &outcome {
                        notify(cx, installed_notice(*already_installed, &label, id));
                    }
                    inbox.post(cx, Arrival::Detail { token, done: Done::Installed { file_id, outcome } });
                });
            }
        }
        self.draw_files(cx);
    }
}

// Marks an install as ended and clears the game's install progress.
fn finish(cx: &mut Cx, id: GameId, key: &str) {
    cx.stores.mods.end_install(key);
    cx.stores.changed.insert(Changed::MODS);
    if cx.stores.mods.progress.as_ref().is_some_and(|progress| progress.game_id == id.as_str()) {
        store::set_progress(cx, None);
    }
}

// Shows a notification now.
fn notify(cx: &mut Cx, notice: Notice) {
    cx.stores.notifications.push(notice, now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// Returns the installed notice, or the already installed one when nothing changed.
fn installed_notice(already: bool, label: &str, id: GameId) -> Notice {
    let vars = [("name", Arg::Text(label.to_string())), ("game", Arg::Text(game(id).name.to_string()))];
    let (kind, title, text) = match already {
        true => (NotifType::Info, "mods.browse.alreadyInstalledTitle", "mods.browse.alreadyInstalledText"),
        false => (NotifType::Success, "mods.toast.installedTitle", "mods.toast.installedText"),
    };
    Notice::new(kind, t(title), tv(text, &vars))
}

// ------------ File Rows ------------
// A row per file: its name (full name on hover), size and version, a two-line description (all of it on hover), a
// virus-scan warning, a note about an older copy, the last install error, and the button on the right.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FilesKind {
    Waiting,
    Failed,
    Empty,
    List,
}

// Returns whether the files section shows placeholders, the failure, the empty line or the list.
fn files_kind(profile: &GameBananaProfile, loading: bool) -> FilesKind {
    match (profile.files.is_empty(), loading, profile.files_error.is_some()) {
        (false, _, _) => FilesKind::List,
        (true, true, _) => FilesKind::Waiting,
        (true, false, true) => FilesKind::Failed,
        (true, false, false) => FilesKind::Empty,
    }
}

#[derive(Clone, Debug, PartialEq)]
struct RowLook {
    control: ControlKind,
    older: bool,
    error: Option<String>,
}

enum Pressed {
    Retry,
    File(i64),
}

enum Control {
    Text(NodeId),
    Button(ActionButton),
}

struct FileRow {
    file_id: i64,
    name: Hint,
    about: Option<Hint>,
    notes: NodeId,
    noted: Vec<NodeId>,
    side: NodeId,
    control: Option<Control>,
    drawn: Option<RowLook>,
}

struct Files {
    kind: FilesKind,
    version: u64,
    node: NodeId,
    retry: Option<ActionButton>,
    older: Option<NodeId>,
    rows: Vec<FileRow>,
}

// Adds a small wrapped note line with an optional icon.
fn note(
    scene: &mut Scene,
    parent: NodeId,
    text: &str,
    color: Color,
    icon: Option<&'static [&'static str]>,
    centered: bool,
) -> NodeId {
    let row = scene.add(parent, Content::Group);
    let align = if centered { Align::Center } else { Align::Start };
    scene.set_style(row, Style { align, gap: (6.0, 0.0), margin: margin_top(6.0), ..shrinking() });
    if let Some(shape) = icon {
        let mark = plant_icon(scene, row, Icon { shape, size: 13.0, spin: false }, color);
        let lift = margin_top(if centered { 0.0 } else { 2.0 });
        let style = Style { size: (Dim::Px(13.0), Dim::Px(13.0)), margin: lift, shrink: 0.0, ..flow() };
        scene.set_style(mark, style);
    }
    let mut look = label(text, super::sans(12.0, 400), color);
    look.wrap = Some(WRAPS);
    let words = scene.add(row, Content::Text(look));
    scene.set_style(words, shrinking());
    row
}

// Returns the button for Install, Update or Cancel, or nothing for a plain status.
fn button_props(kind: &ControlKind) -> Option<ButtonProps> {
    match kind {
        ControlKind::Cancel { cancelling } => Some(ButtonProps {
            label: t(if *cancelling { "common.cancelling" } else { "common.cancel" }),
            icon: Some(Icon { shape: X, size: 15.0, spin: false }),
            disabled: *cancelling,
            ..ButtonProps::default()
        }),
        ControlKind::Install { update, disabled } => Some(ButtonProps {
            label: t(if *update { "common.update" } else { "common.install" }),
            variant: Variant::Accent,
            icon: Some(Icon { shape: DOWNLOAD, size: 15.0, spin: false }),
            disabled: *disabled,
            ..ButtonProps::default()
        }),
        ControlKind::Installed | ControlKind::Installing => None,
    }
}

impl FileRow {
    // Adds a file's row with its name, meta line, description and any virus-scan warning.
    fn plant(cx: &mut Cx, list: NodeId, file: &GameBananaFile) -> Option<FileRow> {
        let scene = cx.scene()?;
        let rest = plate(white(0.04), Some((white(0.08), false)), RADIUS_UI);
        let node = scene.add(list, Content::Box(rest));
        let padding = Edges { top: 13.0, right: 17.0, bottom: 13.0, left: 17.0 };
        let style = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() };
        scene.set_style(node, style);
        let left = scene.add(node, Content::Group);
        scene.set_style(left, Style { direction: Direction::Column, ..shrinking() });
        let tip = HintProps { tip: Some(file.file_name.clone()), placement: Placement::Bottom, wrap: None };
        let name = Hint::plant(cx, left, tip);
        let scene = cx.scene()?;
        scene.set_style(name.node, shrinking());
        let title = scene.add(name.node, Content::Text(line(&file.file_name, 13.5, 500, white(1.0))));
        scene.set_style(title, Style { grow: 1.0, ..shrinking() });
        let meta = file_meta(file);
        if !meta.is_empty() {
            let text = scene.add(left, Content::Text(line(&meta, 12.0, 400, white(0.45))));
            scene.set_style(text, Style { margin: margin_top(2.0), ..shrinking() });
        }
        let about = match file.description.as_deref().filter(|about| !about.is_empty()) {
            Some(about) => {
                let tip = HintProps { tip: Some(about.to_string()), placement: Placement::Bottom, wrap: Some(WRAPPED) };
                let hint = Hint::plant(cx, left, tip);
                let scene = cx.scene()?;
                scene.set_style(hint.node, Style { margin: margin_top(2.0), ..shrinking() });
                let mut look = label(about, super::sans(12.0, 400), white(0.55));
                look.trim = Trim::Lines(2);
                let text = scene.add(hint.node, Content::Text(look));
                scene.set_style(text, Style { grow: 1.0, ..shrinking() });
                Some(hint)
            }
            None => None,
        };
        let scene = cx.scene()?;
        if !file.installable {
            let vars = [("result", Arg::Text(file.av_result.clone()))];
            let amber = Color { a: 0.9, ..AMBER_300 };
            note(scene, left, &tv("mods.browse.virusFlagged", &vars), amber, Some(SHIELD_ALERT), true);
        }
        let notes = scene.add(left, Content::Group);
        scene.set_style(notes, Style { direction: Direction::Column, ..shrinking() });
        let side = scene.add(node, Content::Group);
        scene.set_style(side, Style { align: Align::Center, shrink: 0.0, ..flow() });
        Some(FileRow { file_id: file.id, name, about, notes, noted: Vec::new(), side, control: None, drawn: None })
    }

    // Updates a row's notes and its button or status, keeping what has not changed.
    fn refresh(&mut self, cx: &mut Cx, look: RowLook) {
        let before = self.drawn.replace(look.clone());
        let noted = before.as_ref().is_some_and(|old| old.older == look.older && old.error == look.error);
        if let (false, Some(scene)) = (noted, cx.scene()) {
            for node in self.noted.drain(..) {
                scene.remove(node);
            }
            if look.older {
                self.noted.push(note(scene, self.notes, &t("mods.browse.olderVersion"), white(0.55), None, false));
            }
            if let Some(error) = &look.error {
                let red = Color { a: 0.9, ..RED_300 };
                self.noted.push(note(scene, self.notes, error, red, Some(SHIELD_ALERT), false));
            }
        }
        let props = button_props(&look.control);
        if let (Some(props), Some(Control::Button(button))) = (props.clone(), self.control.as_mut()) {
            return button.set(cx, props);
        }
        if before.as_ref().map(|old| &old.control) == Some(&look.control) && self.control.is_some() {
            return;
        }
        match self.control.take() {
            Some(Control::Button(button)) => button.remove(cx),
            Some(Control::Text(node)) => {
                if let Some(scene) = cx.scene() {
                    scene.remove(node);
                }
            }
            None => {}
        }
        let side = self.side;
        self.control = match props {
            Some(props) => Some(Control::Button(ActionButton::plant(cx, side, props))),
            None => cx.scene().map(|scene| Control::Text(status(scene, side, &look.control))),
        };
    }

    // Returns the file id when the row's button was pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<i64> {
        if self.name.event(cx, event) || self.about.as_mut().is_some_and(|about| about.event(cx, event)) {
            return None;
        }
        match self.control.as_mut() {
            Some(Control::Button(button)) => button.event(cx, event).map(|_| self.file_id),
            _ => None,
        }
    }

    // Removes the row's tooltips.
    fn remove(self, cx: &mut Cx) {
        self.name.remove(cx);
        if let Some(about) = self.about {
            about.remove(cx);
        }
    }
}

// Adds the Installed or Installing status shown in place of a button.
fn status(scene: &mut Scene, side: NodeId, kind: &ControlKind) -> NodeId {
    let row = scene.add(side, Content::Group);
    let padding = Edges { top: 0.0, right: 8.0, bottom: 0.0, left: 8.0 };
    scene.set_style(row, Style { align: Align::Center, gap: (6.0, 0.0), padding, ..flow() });
    let (text, color) = match kind {
        ControlKind::Installed => {
            plant_icon(scene, row, Icon { shape: CHECK, size: 14.0, spin: false }, EMERALD);
            (t("common.installed"), EMERALD)
        }
        _ => (t("common.installing"), white(0.55)),
    };
    let words = scene.add(row, Content::Text(label(&text, super::sans(12.5, 400), color)));
    scene.set_style(words, flow());
    row
}

impl Files {
    // Builds the files section for its kind: placeholders, failure with Retry, empty line or rows.
    fn plant(
        cx: &mut Cx,
        slot: NodeId,
        kind: FilesKind,
        version: u64,
        profile: &GameBananaProfile,
    ) -> Option<Files> {
        let (node, retry) = match kind {
            FilesKind::Failed => {
                let detail = profile.files_error.clone().unwrap_or_default();
                let lines = [(t("mods.browse.filesError"), 13.0, white(0.6)), (detail, 12.0, white(0.4))];
                message(cx, slot, 24.0, &lines, Some(12.0))?
            }
            FilesKind::Empty => message(cx, slot, 24.0, &[(t("mods.browse.noFiles"), 13.0, white(0.45))], None)?,
            FilesKind::Waiting | FilesKind::List => {
                let scene = cx.scene()?;
                let node = scene.add(slot, Content::Group);
                scene.set_style(node, Style { gap: (0.0, 8.0), ..column() });
                (node, None)
            }
        };
        let mut files = Files { kind, version, node, retry, older: None, rows: Vec::new() };
        match (kind, cx.scene()) {
            (FilesKind::Waiting, Some(scene)) => {
                for _ in 0..2 {
                    let bar = scene.add(node, Content::Box(plate(white(0.04), None, RADIUS_UI)));
                    scene.set_style(bar, Style { size: (Dim::Auto, Dim::Px(62.0)), ..flow() });
                    pulse(scene, bar);
                }
            }
            (FilesKind::List, _) => {
                files.rows = profile.files.iter().filter_map(|file| FileRow::plant(cx, node, file)).collect();
            }
            _ => {}
        }
        Some(files)
    }

    // Shows or hides the note about another installed file and refreshes each row.
    fn refresh(&mut self, cx: &mut Cx, other: bool, looks: Vec<RowLook>) {
        if self.kind != FilesKind::List {
            return;
        }
        let node = self.node;
        if let Some(scene) = cx.scene() {
            match (other, self.older) {
                (true, None) => {
                    let mut look = label(&t("mods.browse.olderInstalled"), super::sans(12.0, 400), white(0.55));
                    look.wrap = Some(WRAPS);
                    let older = scene.insert(node, 0, Content::Text(look));
                    scene.set_style(older, flow());
                    self.older = Some(older);
                }
                (false, Some(older)) => {
                    scene.remove(older);
                    self.older = None;
                }
                _ => {}
            }
        }
        for (row, look) in self.rows.iter_mut().zip(looks) {
            row.refresh(cx, look);
        }
    }

    // Reports a press on Retry or on a file's button.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Pressed> {
        if self.retry.as_mut().and_then(|retry| retry.event(cx, event)).is_some() {
            return Some(Pressed::Retry);
        }
        self.rows.iter_mut().find_map(|row| row.event(cx, event)).map(Pressed::File)
    }

    // Takes the files section, its Retry button and its rows out of the scene.
    fn remove(self, cx: &mut Cx) {
        if let Some(retry) = self.retry {
            retry.remove(cx);
        }
        for row in self.rows {
            row.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Mod Cards And Pictures ------------
// A GameBanana mod's pictures: fetching them, the list's mod cards, the mod page's hero with its thumbnail strip,
// and the full-window lightbox that steps through them, closes on Escape and keeps the focus inside while open.

const FADE: Timed = Timed { curve: EASE_OUT, ms: 150 };
const LIGHTBOX_WIDEST: f32 = 0.88;
const TALLEST: f32 = 0.85;
const WAITING: (f32, f32) = (0.7, 0.6);
const EDGE: f32 = 20.0;
const COUNTER_LIFT: f32 = 24.0;
const ROUND_INK: Ink = Ink { rest: white(0.7), hover: white(1.0) };
const THUMB_ASPECT: f32 = 1.6;
const ZOOM: f32 = 1.03;
const ZOOM_MS: u32 = 200;
const PRESS: f32 = 0.99;
const HERO_LEAST: f32 = 200.0;
const HERO_MOST: f32 = 420.0;
const THUMB: (f32, f32) = (86.0, 56.0);
const MOST_FETCHING: usize = 6;
const STRIP: ScrollLook = ScrollLook { axis: Axis::Horizontal, bar: Bar::Hover(6.0), fade: 0.0, contain: false };

// ------------ Fetching ------------
// Each address is fetched once, at most six at a time in the order asked, and a failed one stays failed.
// A fresh arrival is handed out for one update only, after which the shared picture cache has it.

#[derive(Clone, Debug)]
pub enum Picture {
    Waiting,
    Ready(Source),
    Failed,
}

#[derive(Default)]
pub struct Pictures {
    landed: Rc<RefCell<Vec<(String, Option<Source>)>>>,
    waiting: HashSet<String>,
    failed: HashSet<String>,
    fresh: HashMap<String, Source>,
}

impl Pictures {
    // Returns a picture's state, starting its fetch when it is new and fewer than six are in flight.
    pub fn want(&mut self, cx: &mut Cx, url: &str) -> Picture {
        if let Some(source) = self.fresh.get(url) {
            return Picture::Ready(source.clone());
        }
        if self.failed.contains(url) {
            return Picture::Failed;
        }
        if self.waiting.contains(url) {
            return Picture::Waiting;
        }
        if let Some(source) = assets::cached(cx.ui, url) {
            return Picture::Ready(source);
        }
        if self.waiting.len() >= MOST_FETCHING {
            return Picture::Waiting;
        }
        self.waiting.insert(url.to_string());
        let (landed, address) = (self.landed.clone(), url.to_string());
        assets::fetch(cx, url, move |cx, _, source| {
            if let Ok(mut landed) = landed.try_borrow_mut() {
                landed.push((address, source));
            }
            cx.stores.changed.insert(Changed::MODS);
        });
        Picture::Waiting
    }

    // Takes in the pictures that arrived, keeping them for this update and noting failures for good.
    pub fn land(&mut self) {
        let landed = self.landed.try_borrow_mut().map(|mut landed| std::mem::take(&mut *landed)).unwrap_or_default();
        for (url, source) in landed {
            self.waiting.remove(&url);
            match source {
                Some(source) => {
                    self.fresh.insert(url, source);
                }
                None => {
                    self.failed.insert(url);
                }
            }
        }
    }

    // Drops this update's fresh pictures, leaving them to the shared picture cache.
    pub fn settle(&mut self) {
        self.fresh.clear();
    }
}

// Returns a style that covers its parent edge to edge.
fn fill() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

// Adds a line of centred text.
fn words(scene: &mut Scene, parent: NodeId, text: &str, size: f32, color: Color) -> NodeId {
    let mut look = label(text, super::sans(size, 400), color);
    look.centered = true;
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, flow());
    node
}

// ------------ Glyph Button ------------
// A button that is only an icon on a fill that lightens under the pointer, named for screen readers but with no
// tooltip, as the web's plain icon buttons: the lightbox's round ones and the mod page's back arrow.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphLook {
    pub icon: Icon,
    pub pad: f32,
    pub radius: f32,
    pub fill: Color,
    pub hover_fill: Color,
    pub ink: Ink,
}

pub struct GlyphButton {
    pub node: NodeId,
    icon: NodeId,
    look: GlyphLook,
}

// Returns a glyph button's square size with its icon centred.
pub fn glyph_style(look: GlyphLook) -> Style {
    let side = look.icon.size + 2.0 * look.pad;
    Style { size: (Dim::Px(side), Dim::Px(side)), align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() }
}

impl GlyphButton {
    // Plants an icon-only button named for screen readers, with no tooltip.
    pub fn plant(scene: &mut Scene, parent: NodeId, look: GlyphLook, name: &str) -> GlyphButton {
        let rest = plate(look.fill, None, look.radius);
        let hover = plate(look.hover_fill, None, look.radius);
        let node = scene.add(parent, Content::Box(rest.clone()));
        scene.set_style(node, glyph_style(look));
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_states(node, lit(&rest, hover, None));
        scene.set_access(node, Access::new(Role::Button, name));
        let icon = plant_icon(scene, node, look.icon, look.ink.drawn(false));
        ink_to(scene, icon, look.ink, false);
        GlyphButton { node, icon, look }
    }

    // Brightens the icon under the pointer and tells whether the button was pressed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if let Event::Hover { node, on } = event {
            let (icon, look) = (self.icon, self.look);
            if let (true, Some(scene)) = (*node == self.node, cx.scene()) {
                scene.set_content(icon, Content::Path(glyph(look.icon.shape, look.ink.drawn(*on))));
                ink_to(scene, icon, look.ink, *on);
            }
            return None;
        }
        activated(cx, self.node, event).then_some(())
    }
}

// Returns the look of a round lightbox button for an icon.
fn round(icon: &'static [&'static str], size: f32, padding: f32) -> GlyphLook {
    let icon = Icon { shape: icon, size, spin: false };
    let radius = (size + 2.0 * padding) / 2.0;
    GlyphLook { icon, pad: padding, radius, fill: white(0.08), hover_fill: white(0.15), ink: ROUND_INK }
}

// ------------ Card Thumbnail ------------
// A 16:10 frame on a dark fill that pulses while loading and says No preview without a picture.
// A picture decoded before shows at once, a new one fades in.

pub struct CardThumb {
    pub frame: NodeId,
    card: NodeId,
    url: Option<String>,
    waiting: Option<NodeId>,
    image: Option<NodeId>,
    settled: bool,
}

impl CardThumb {
    // Plants a card's 16:10 picture frame, pulsing while it waits or saying No preview without a picture.
    pub fn plant(scene: &mut Scene, parent: NodeId, card: NodeId, url: Option<String>) -> CardThumb {
        let frame = scene.add(parent, Content::Box(plate(black(0.3), None, 0.0)));
        let size = (Dim::Pct(100.0), Dim::Auto);
        let style = Style { size, aspect: Some(THUMB_ASPECT), align: Align::Center, justify: Align::Center, ..flow() };
        scene.set_style(frame, style);
        scene.set_clip(frame, Clip::Rounded(Corners::default()));
        let mut thumb = CardThumb { frame, card, url, waiting: None, image: None, settled: false };
        if thumb.url.is_none() {
            thumb.no_preview(scene);
        } else {
            let waiting = scene.add(frame, Content::Box(plate(white(0.05), None, 0.0)));
            scene.set_style(waiting, fill());
            pulse(scene, waiting);
            thumb.waiting = Some(waiting);
        }
        thumb
    }

    // Shows the card picture once it is ready, at once when already decoded, else hidden until it is.
    pub fn picture(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        let Some(url) = self.url.clone().filter(|_| !self.settled && self.image.is_none()) else {
            return;
        };
        let got = pictures.want(cx, &url);
        let scale = window::scale(cx.ui, cx.window);
        let Some(scene) = cx.scene() else {
            return;
        };
        match got {
            Picture::Waiting => {}
            Picture::Failed => self.no_preview(scene),
            Picture::Ready(source) => {
                let look = ImageLook::of(source);
                let decoded = image::ready(&look, scale);
                let image = scene.add(self.frame, Content::Image(look));
                scene.set_style(image, fill());
                scene.set(image, Property::Opacity, if decoded { 1.0 } else { 0.0 });
                self.image = Some(image);
                if let (true, Some(waiting)) = (decoded, self.waiting.take()) {
                    scene.remove(waiting);
                }
            }
        }
    }

    // Zooms the picture under the pointer and fades it in, or shows No preview, once it decodes.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) {
        let Some(scene) = cx.scene() else {
            return;
        };
        match event {
            Event::Hover { node, on } if *node == self.card => {
                if let Some(image) = self.image {
                    scene.animate(image, &[(Property::Scale, if *on { ZOOM } else { 1.0 })], css(ZOOM_MS));
                }
            }
            Event::Image { node, ok: true } if Some(*node) == self.image => {
                self.settled = true;
                if let Some(waiting) = self.waiting.take() {
                    scene.remove(waiting);
                }
                scene.animate(*node, &[(Property::Opacity, 1.0)], css(ZOOM_MS));
                if scene.state(self.card).hovered {
                    scene.animate(*node, &[(Property::Scale, ZOOM)], css(ZOOM_MS));
                }
            }
            Event::Image { node, ok: false } if Some(*node) == self.image => self.no_preview(scene),
            _ => {}
        }
    }

    // Clears the frame and says No preview.
    fn no_preview(&mut self, scene: &mut Scene) {
        self.settled = true;
        for node in [self.waiting.take(), self.image.take()].into_iter().flatten() {
            scene.remove(node);
        }
        words(scene, self.frame, &t("mods.browse.noPreview"), 12.0, white(0.25));
    }
}

// ------------ Mod Cards ------------
// The name's tooltip box takes clicks on the name, so those open the mod too.
// While the first page loads, pulsing placeholders of the same shape stand in.

pub struct Card {
    node: NodeId,
    thumb: CardThumb,
    name: Hint,
}

impl Card {
    // Plants a mod card with its picture, name, author, likes, views and category.
    pub fn plant(cx: &mut Cx, grid: NodeId, found: &GameBananaMod) -> Option<Card> {
        let scene = cx.scene()?;
        let rest = plate(white(0.04), Some((white(0.08), false)), RADIUS_UI);
        let hover = plate(white(0.07), Some((white(0.2), false)), RADIUS_UI);
        let node = scene.add(grid, Content::Box(rest.clone()));
        scene.set_style(node, Style { direction: Direction::Column, padding: Edges::all(1.0), ..flow() });
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_states(node, lit(&rest, hover, Some(PRESS)));
        scene.set_access(node, Access::new(Role::Button, &found.name));
        let inner = scene.add(node, Content::Group);
        scene.set_style(inner, Style { direction: Direction::Column, ..flow() });
        scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
        let url = found.thumbnail_url.clone().filter(|url| !url.is_empty());
        let thumb = CardThumb::plant(scene, inner, node, url);
        let text = scene.add(inner, Content::Group);
        scene.set_style(text, Style { direction: Direction::Column, padding: Edges::all(12.0), ..shrinking() });
        let tip = HintProps { tip: Some(found.name.clone()), placement: Placement::Bottom, wrap: None };
        let name = Hint::plant(cx, text, tip);
        let author = found.submitter.clone().unwrap_or_else(|| t("mods.browse.unknownAuthor"));
        let scene = cx.scene()?;
        scene.set_style(name.node, shrinking());
        let title = scene.add(name.node, Content::Text(line(&found.name, 13.0, 500, white(1.0))));
        scene.set_style(title, Style { grow: 1.0, ..shrinking() });
        let by = scene.add(text, Content::Text(line(&author, 11.5, 400, white(0.55))));
        scene.set_style(by, Style { margin: margin_top(2.0), ..shrinking() });
        let stats = scene.add(text, Content::Group);
        let style = Style { align: Align::Center, gap: (12.0, 0.0), margin: margin_top(8.0), ..shrinking() };
        scene.set_style(stats, style);
        scene.set(stats, Property::Opacity, 0.55);
        stat(scene, stats, HEART, 11.0, &fmt_compact(found.likes), 11.0);
        stat(scene, stats, EYE, 11.0, &fmt_compact(found.views), 11.0);
        if let Some(category) = found.category.as_deref().filter(|category| !category.is_empty()) {
            let kind = scene.add(stats, Content::Text(line(category, 11.0, 400, white(1.0))));
            scene.set_style(kind, shrinking());
        }
        Some(Card { node, thumb, name })
    }

    // Asks for the card's picture and shows it once ready.
    pub fn picture(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        self.thumb.picture(cx, pictures);
    }

    // Tells whether the card or its name was clicked, so the mod should open.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.thumb.event(cx, event);
        if matches!(event, Event::Click { node, .. } if *node == self.name.node) {
            return true;
        }
        !self.name.event(cx, event) && activated(cx, self.node, event)
    }

    // Removes the card's name tooltip.
    pub fn remove(self, cx: &mut Cx) {
        self.name.remove(cx);
    }
}

// Plants a pulsing placeholder card of the same shape as a mod card.
pub fn plant_placeholder(scene: &mut Scene, grid: NodeId) {
    let card = scene.add(grid, Content::Box(plate(white(0.03), Some((white(0.06), false)), RADIUS_UI)));
    scene.set_style(card, Style { direction: Direction::Column, padding: Edges::all(1.0), ..flow() });
    scene.set_clip(card, Clip::Rounded(Corners::all(RADIUS_UI)));
    let thumb = scene.add(card, Content::Box(plate(white(0.05), None, 0.0)));
    scene.set_style(thumb, Style { size: (Dim::Pct(100.0), Dim::Auto), aspect: Some(THUMB_ASPECT), ..flow() });
    pulse(scene, thumb);
    let text = scene.add(card, Content::Group);
    scene.set_style(text, Style { direction: Direction::Column, padding: Edges::all(12.0), ..flow() });
    for (width, height, top, fill) in [(75.0, 13.0, 0.0, 0.06), (50.0, 11.0, 8.0, 0.05)] {
        let bar = scene.add(text, Content::Box(plate(white(fill), None, 4.0)));
        let size = (Dim::Pct(width), Dim::Px(height));
        scene.set_style(bar, Style { size, margin: margin_top(top), ..flow() });
        pulse(scene, bar);
    }
}
// ------------ Hero ------------
// The hero keeps its picture's shape between 200 and 420 px tall, fitted from the top.
// The small preview shows under the full picture until the full one has loaded.

// Returns the hero's height for its width, following the picture's shape between 200 and 420 px.
pub fn hero_height(width: f32, natural: Option<(u32, u32)>) -> f32 {
    match natural.filter(|(w, h)| *w > 0 && *h > 0) {
        Some((w, h)) => (width * h as f32 / w as f32).min(HERO_MOST).max(HERO_LEAST),
        None => HERO_LEAST,
    }
}

#[derive(Default)]
struct Shot {
    group: Option<NodeId>,
    image: Option<NodeId>,
    loaded: bool,
    failed: bool,
}

pub struct Hero {
    pub button: NodeId,
    pub url: String,
    inner: NodeId,
    waiting: Option<NodeId>,
    unavailable: Option<NodeId>,
    chip: Option<NodeId>,
    preview: Option<String>,
    full: Shot,
    small: Shot,
    width: f32,
}

impl Hero {
    // Plants the hero button at the top of the gallery with a pulse and layers for its pictures.
    pub fn plant(scene: &mut Scene, gallery: NodeId, url: String, preview: Option<String>) -> Hero {
        let button = scene.insert(gallery, 0, Content::Box(plate(black(0.35), None, RADIUS_UI)));
        scene.set_style(button, Style { size: (Dim::Pct(100.0), Dim::Px(HERO_LEAST)), ..flow() });
        scene.set_input(button, Input { cursor: Cursor::ZoomIn, ..pressable(Focus::Stop, false) });
        scene.set_access(button, Access::new(Role::Button, &t("mods.browse.viewFullSize")));
        scene.watch_size(button, true);
        let inner = scene.add(button, Content::Group);
        scene.set_style(inner, Style { align: Align::Center, justify: Align::Center, ..fill() });
        scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_UI)));
        let waiting = scene.add(inner, Content::Box(plate(white(0.04), None, 0.0)));
        scene.set_style(waiting, fill());
        pulse(scene, waiting);
        let mut layer = || {
            let group = scene.add(inner, Content::Group);
            scene.set_style(group, fill());
            Shot { group: Some(group), ..Shot::default() }
        };
        let small = if preview.is_some() { layer() } else { Shot::default() };
        let full = layer();
        let (waiting, width) = (Some(waiting), 0.0);
        Hero { button, url, inner, waiting, unavailable: None, chip: None, preview, full, small, width }
    }

    // Tells whether the small preview should still show, until the full picture loads.
    fn previewing(&self) -> bool {
        self.preview.is_some() && !self.full.loaded && !self.small.failed
    }

    // Draws the i of n chip, or none when there is only one picture.
    pub fn chip(&mut self, scene: &mut Scene, at: usize, count: usize) {
        if let Some(chip) = self.chip.take() {
            scene.remove(chip);
        }
        if count < 2 {
            return;
        }
        let chip = scene.add(self.inner, Content::Box(plate(black(0.6), None, 999.0)));
        let inset = Edges { top: Dim::Auto, right: Dim::Px(12.0), bottom: Dim::Px(12.0), left: Dim::Auto };
        let padding = Edges { top: 4.0, right: 10.0, bottom: 4.0, left: 10.0 };
        scene.set_style(chip, Style { position: Position::Absolute, inset, padding, ..Style::default() });
        let text = counted("mods.imageCounter", None, at, count);
        let text = scene.add(chip, Content::Text(label(&text, super::sans(11.5, 400), white(0.7))));
        scene.set_style(text, flow());
        self.chip = Some(chip);
    }

    // Asks for the full picture and, while it loads, the small preview, then reshapes the hero.
    pub fn picture(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        if self.full.image.is_none() && !self.full.failed {
            let got = pictures.want(cx, &self.url);
            if let Some(scene) = cx.scene() {
                place(scene, &mut self.full, got);
            }
        }
        let wants_small = self.previewing() && self.small.image.is_none() && !self.small.failed;
        if let (true, Some(preview)) = (wants_small, self.preview.clone()) {
            let got = pictures.want(cx, &preview);
            if let Some(scene) = cx.scene() {
                place(scene, &mut self.small, got);
            }
        }
        if let Some(scene) = cx.scene() {
            self.shade(scene);
        }
    }

    // Drops a preview no longer needed, shows Preview unavailable when both fail, and sets the height.
    fn shade(&mut self, scene: &mut Scene) {
        let previewing = self.previewing();
        if let (false, Some(image)) = (previewing, self.small.image) {
            scene.remove(image);
            self.small.image = None;
        }
        let unavailable = self.full.failed && !previewing;
        if unavailable && self.unavailable.is_none() {
            self.unavailable = Some(words(scene, self.inner, &t("mods.previewUnavailable"), 12.5, white(0.35)));
        }
        if self.full.loaded || self.small.loaded || unavailable {
            if let Some(node) = self.waiting.take() {
                scene.remove(node);
            }
        }
        let shown = if self.full.loaded { self.full.image } else { self.small.image.filter(|_| self.small.loaded) };
        let natural = shown.and_then(|image| image::natural_size(scene, image));
        let height = if unavailable { HERO_LEAST } else { hero_height(self.width, natural) };
        scene.set_style(self.button, Style { size: (Dim::Pct(100.0), Dim::Px(height)), ..flow() });
        for shot in [&self.full, &self.small] {
            pin(scene, shot, self.width);
        }
    }

    // Tracks the hero's width and picture loads, telling whether it was pressed to open full size.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<bool> {
        match event {
            Event::Sized { node, rect } if *node == self.button => {
                self.width = rect.w;
                self.shade(cx.scene()?);
                Some(false)
            }
            Event::Image { node, ok } if Some(*node) == self.full.image || Some(*node) == self.small.image => {
                let scene = cx.scene()?;
                let full = Some(*node) == self.full.image;
                let instant = self.small.loaded || !full;
                let shot = if full { &mut self.full } else { &mut self.small };
                match (*ok, instant) {
                    (true, true) => scene.set(*node, Property::Opacity, 1.0),
                    (true, false) => scene.animate(*node, &[(Property::Opacity, 1.0)], css(HOVER_MS)),
                    (false, _) => {
                        scene.remove(*node);
                        shot.image = None;
                    }
                }
                (shot.loaded, shot.failed) = (*ok, !*ok);
                self.shade(scene);
                Some(false)
            }
            _ => activated(cx, self.button, event).then_some(true),
        }
    }
}

// Adds a ready picture to its layer hidden, or marks the shot failed.
fn place(scene: &mut Scene, shot: &mut Shot, got: Picture) {
    match (got, shot.group) {
        (Picture::Ready(source), Some(group)) => {
            let image = scene.add(group, Content::Image(ImageLook { fit: Fit::Contain, ..ImageLook::of(source) }));
            scene.set_style(image, fill());
            scene.set(image, Property::Opacity, 0.0);
            shot.image = Some(image);
        }
        (Picture::Failed, _) => shot.failed = true,
        _ => {}
    }
}

// Pins a loaded picture's layer to the top at its own shape, else fills the hero.
fn pin(scene: &mut Scene, shot: &Shot, width: f32) {
    let Some(group) = shot.group else {
        return;
    };
    let natural = shot.image.filter(|_| shot.loaded).and_then(|image| image::natural_size(scene, image));
    let style = match natural.filter(|(w, h)| *w > 0 && *h > 0 && width > 0.0) {
        Some((w, h)) => {
            let inset = Edges { top: Dim::Px(0.0), right: Dim::Px(0.0), bottom: Dim::Auto, left: Dim::Px(0.0) };
            let size = (Dim::Pct(100.0), Dim::Px((width * h as f32 / w as f32).min(HERO_MOST)));
            Style { position: Position::Absolute, inset, size, ..Style::default() }
        }
        None => fill(),
    };
    scene.set_style(group, style);
}

// ------------ Thumbnail Strip ------------
// A sideways-scrolling row of 86 by 56 thumbnails; the picked one has an accent edge, the rest are dimmed until the
// pointer comes over them.

struct Thumb {
    node: NodeId,
    inner: NodeId,
    url: String,
    done: bool,
    hovered: bool,
}

pub struct Strip {
    pub node: NodeId,
    pub urls: Vec<String>,
    thumbs: Vec<Thumb>,
    picked: Option<usize>,
}

impl Strip {
    // Plants the sideways-scrolling strip of thumbnails for the given pictures.
    pub fn plant(scene: &mut Scene, gallery: NodeId, urls: Vec<String>) -> Strip {
        let node = scene.add(gallery, Content::Scroll(STRIP));
        let margin = Edges { top: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(node, Style { size: (Dim::Pct(100.0), Dim::Px(THUMB.1 + 4.0)), margin, ..flow() });
        let row = scene.add(node, Content::Group);
        let padding = Edges { bottom: 4.0, ..Edges::all(0.0) };
        scene.set_style(row, Style { gap: (8.0, 0.0), padding, shrink: 0.0, ..flow() });
        let thumb = |url: &String| {
            let node = scene.add(row, plain_box());
            let size = (Dim::Px(THUMB.0), Dim::Px(THUMB.1));
            scene.set_style(node, Style { size, padding: Edges::all(1.0), shrink: 0.0, ..flow() });
            scene.set_input(node, pressable(Focus::Stop, false));
            let inner = scene.add(node, Content::Group);
            scene.set_style(inner, Style { grow: 1.0, ..flow() });
            scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_TILE - 1.0)));
            Thumb { node, inner, url: url.clone(), done: false, hovered: false }
        };
        let thumbs = urls.iter().map(thumb).collect();
        Strip { node, urls, thumbs, picked: None }
    }

    // Marks the picked thumbnail with an accent edge and dims the rest.
    pub fn select(&mut self, scene: &mut Scene, at: usize) {
        if self.picked == Some(at) {
            return;
        }
        self.picked = Some(at);
        let count = self.thumbs.len();
        for (index, thumb) in self.thumbs.iter().enumerate() {
            let picked = index == at;
            let edge = if picked { Color { a: 0.7, ..ACCENT_B } } else { white(0.08) };
            scene.set_content(thumb.node, Content::Box(plate(white(0.0), Some((edge, false)), RADIUS_TILE)));
            let name = counted("mods.browse.showImage", None, index, count);
            scene.set_access(thumb.node, Access { checked: Some(picked), ..Access::new(Role::Button, &name) });
            let opacity = if picked || thumb.hovered { 1.0 } else { 0.6 };
            scene.animate(thumb.node, &[(Property::Opacity, opacity)], css(HOVER_MS));
        }
    }

    // Asks for each thumbnail's picture and shows those that are ready.
    pub fn pictures(&mut self, cx: &mut Cx, pictures: &mut Pictures) {
        for thumb in self.thumbs.iter_mut().filter(|thumb| !thumb.done) {
            let got = pictures.want(cx, &thumb.url);
            let Some(scene) = cx.scene() else {
                return;
            };
            match got {
                Picture::Waiting => {}
                Picture::Failed => thumb.done = true,
                Picture::Ready(source) => {
                    let look = ImageLook { thumb: true, ..ImageLook::of(source) };
                    let image = scene.add(thumb.inner, Content::Image(look));
                    scene.set_style(image, fill());
                    thumb.done = true;
                }
            }
        }
    }

    // Lights a thumbnail under the pointer and returns the one that was pressed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<usize> {
        if let Event::Hover { node, on } = event {
            let picked = self.picked;
            let (index, thumb) = self.thumbs.iter_mut().enumerate().find(|(_, thumb)| thumb.node == *node)?;
            thumb.hovered = *on;
            let opacity = if *on || picked == Some(index) { 1.0 } else { 0.6 };
            cx.scene()?.animate(thumb.node, &[(Property::Opacity, opacity)], css(HOVER_MS));
            return None;
        }
        let nodes: Vec<NodeId> = self.thumbs.iter().map(|thumb| thumb.node).collect();
        nodes.into_iter().position(|node| activated(cx, node, event))
    }
}

// ------------ Sizes ------------
// The picture keeps its own size up to 88 % of the window's width and 85 % of its height.
// While it loads or fails, a 70 % by 60 % box stands in, the size neighbours are warmed at.

// Returns the picture's size scaled down to fit the window, never enlarged.
pub fn fitted(natural: (u32, u32), client: (f32, f32)) -> (f32, f32) {
    let (w, h) = (natural.0 as f32, natural.1 as f32);
    if w <= 0.0 || h <= 0.0 {
        return (0.0, 0.0);
    }
    let scale = (client.0 * LIGHTBOX_WIDEST / w).min(client.1 * TALLEST / h).min(1.0);
    (w * scale, h * scale)
}

// Returns the stand-in box size for the window.
fn standing(client: (f32, f32)) -> (f32, f32) {
    (client.0 * WAITING.0, client.1 * WAITING.1)
}

// Decodes a picture ahead at the viewer's stand-in size, so stepping to it is quick.
pub fn warm_picture(cx: &mut Cx, url: &str) {
    let client = window::client(cx.ui, cx.window);
    let area = standing((client.w, client.h));
    warm_remote(cx, url, move |source| vec![(ImageLook { fit: Fit::Contain, ..ImageLook::of(source) }, area)]);
}

// Returns the picture an arrow key steps to, or nothing at either end.
pub fn stepped(vk: u16, index: usize, count: usize) -> Option<usize> {
    match vk {
        vk if vk == VK_LEFT && index > 0 => Some(index - 1),
        vk if vk == VK_RIGHT && index + 1 < count => Some(index + 1),
        _ => None,
    }
}

// Returns a translated line with the picture's number and the total, and the title when given.
fn counted(key: &str, title: Option<&str>, index: usize, count: usize) -> String {
    let mut vars = vec![("index", Arg::Number((index + 1) as f64)), ("total", Arg::Number(count as f64))];
    if let Some(title) = title {
        vars.push(("title", Arg::Text(title.to_string())));
    }
    tv(key, &vars)
}

// Returns an absolutely placed style at the given insets.
fn absolute(inset: Edges<Dim>) -> Style {
    Style { position: Position::Absolute, inset, ..Style::default() }
}

// Returns a fixed-size style that centres its content.
fn sized(size: (f32, f32)) -> Style {
    Style {
        size: (Dim::Px(size.0), Dim::Px(size.1)),
        shrink: 0.0,
        align: Align::Center,
        justify: Align::Center,
        ..flow()
    }
}

// ------------ The Viewer ------------
// One layer at the modal level: the dim, the picture centred on it, the counter chip at the bottom and the close and
// arrow buttons above both. It fades in and out over 150 ms and reports `Gone` once its exit has played.

#[derive(Clone, Debug)]
pub struct LightboxProps {
    pub title: String,
    pub url: String,
    pub index: usize,
    pub count: usize,
    pub picture: Picture,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightboxOut {
    Close,
    Step(usize),
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shown {
    Waiting,
    Loading,
    Shown,
    Failed,
}

pub struct Lightbox {
    layer: LayerId,
    group: NodeId,
    dim: NodeId,
    frame: NodeId,
    image: Option<NodeId>,
    stand_in: Option<NodeId>,
    counter: NodeId,
    chip: Option<NodeId>,
    close: GlyphButton,
    previous: Option<GlyphButton>,
    next: Option<GlyphButton>,
    trap: Option<TrapId>,
    leaving: Option<u32>,
    shown: Shown,
    props: LightboxProps,
    client: (f32, f32),
}

impl Lightbox {
    // Opens the lightbox layer, fading it in and keeping the focus inside.
    pub fn open(cx: &mut Cx, props: LightboxProps) -> Option<Lightbox> {
        let client = window::client(cx.ui, cx.window);
        let client = (client.w, client.h);
        let scene = cx.scene()?;
        let (layer, group) = layer::open_layer(scene, Z_MODAL, Dismiss { escape: true, ..Dismiss::default() });
        let whole = Edges::all(Dim::Px(0.0));
        let middle = Style { align: Align::Center, justify: Align::Center, ..absolute(whole) };
        scene.set_style(group, middle);
        scene.watch_size(group, true);
        let dim = scene.add(group, Content::Box(plate(black(0.88), None, 0.0)));
        scene.set_style(dim, absolute(whole));
        scene.set_input(dim, Input { hit: Hit::Box, ..Input::default() });
        let frame = scene.add(group, plain_box());
        scene.set_input(frame, Input { hit: Hit::None, ..Input::default() });
        let row = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(COUNTER_LIFT), left: Dim::Px(0.0) };
        let counter = scene.add(group, Content::Group);
        scene.set_style(counter, Style { justify: Align::Center, ..absolute(row) });
        scene.set_input(counter, Input { hit: Hit::None, ..Input::default() });
        let look = round(X, 18.0, 10.0);
        let close = GlyphButton::plant(scene, group, look, &t("mods.lightbox.close"));
        let corner = Edges { top: Dim::Px(EDGE), right: Dim::Px(EDGE), bottom: Dim::Auto, left: Dim::Auto };
        scene.set_style(close.node, Style { position: Position::Absolute, inset: corner, ..glyph_style(look) });
        scene.set(group, Property::Opacity, 0.0);
        scene.animate(group, &[(Property::Opacity, 1.0)], FADE);
        let mut lightbox = Lightbox {
            layer,
            group,
            dim,
            frame,
            image: None,
            stand_in: None,
            counter,
            chip: None,
            close,
            previous: None,
            next: None,
            trap: None,
            leaving: None,
            shown: Shown::Waiting,
            props: props.clone(),
            client,
        };
        lightbox.dress(scene, &props, true);
        lightbox.trap = Some(focus::trap(scene, group));
        Some(lightbox)
    }

    // Redraws the viewer when the picture, counter or title changed, ignoring it while closing.
    pub fn set(&mut self, cx: &mut Cx, props: LightboxProps) {
        if self.leaving.is_some() {
            return;
        }
        let moved = props.url != self.props.url;
        let ready = matches!(props.picture, Picture::Ready(_) | Picture::Failed) && self.shown == Shown::Waiting;
        let counted = props.index != self.props.index || props.count != self.props.count;
        if !moved && !ready && !counted && props.title == self.props.title {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, &props, moved);
        }
        self.props = props;
    }

    // Turns clicks, keys, arrows and the close button into the viewer's output, and Gone after its exit.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<LightboxOut> {
        match event {
            Event::Timer(id) if self.leaving == Some(*id) => {
                if let Some(scene) = cx.scene() {
                    layer::close_layer(scene, self.layer);
                }
                return Some(LightboxOut::Gone);
            }
            _ if self.leaving.is_some() => return None,
            Event::Dismiss(layer) if *layer == self.layer => return Some(LightboxOut::Close),
            Event::Click { node, .. } if *node == self.dim => return Some(LightboxOut::Close),
            Event::Key(key) if key.down => {
                return stepped(key.vk, self.props.index, self.props.count).map(LightboxOut::Step);
            }
            Event::Image { node, ok } if Some(*node) == self.image => {
                self.loaded(cx, *ok);
                return None;
            }
            Event::Sized { node, rect } if *node == self.group => {
                self.client = (rect.w, rect.h);
                self.refit(cx);
                return None;
            }
            _ => {}
        }
        if self.close.event(cx, event).is_some() {
            return Some(LightboxOut::Close);
        }
        let index = self.props.index;
        if self.previous.as_mut().and_then(|button| button.event(cx, event)).is_some() {
            return index.checked_sub(1).map(LightboxOut::Step);
        }
        if self.next.as_mut().and_then(|button| button.event(cx, event)).is_some() {
            return Some(LightboxOut::Step(index + 1));
        }
        None
    }

    // Fades the viewer out and frees the focus, reporting Gone once the fade ends.
    pub fn close(&mut self, cx: &mut Cx) {
        if self.leaving.is_some() {
            return;
        }
        if let Some(scene) = cx.scene() {
            if let Some(trap) = self.trap.take() {
                focus::untrap(scene, trap);
            }
            scene.set_input(self.group, Input { hit: Hit::None, ..Input::default() });
            scene.animate(self.group, &[(Property::Opacity, 0.0)], FADE);
        }
        self.leaving = Some(cx.timer(Duration::from_millis(u64::from(FADE.ms))));
    }

    // Releases the focus trap and closes the layer at once, with no exit animation.
    pub fn remove(mut self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            if let Some(trap) = self.trap.take() {
                focus::untrap(scene, trap);
            }
            layer::close_layer(scene, self.layer);
        }
    }

    // ------------ Dressing ------------
    // The arrows show only where there is a picture to step to, the chip only for more than one picture. A new
    // picture starts over in the stand-in box; it is sized to fit once it has decoded, then fades in.

    // Updates the dialog name, the arrows and the counter chip, and starts a new picture when moved.
    fn dress(&mut self, scene: &mut Scene, props: &LightboxProps, moved: bool) {
        let name = counted("mods.lightbox.dialogLabel", None, props.index, props.count);
        scene.set_access(self.group, Access { modal: true, ..Access::new(Role::Dialog, &name) });
        self.arrows(scene, props);
        if let Some(chip) = self.chip.take() {
            scene.remove(chip);
        }
        if props.count > 1 {
            let chip = scene.add(self.counter, Content::Box(plate(black(0.6), None, 999.0)));
            scene.set_style(chip, Style { padding: pad(12.0, 6.0), ..flow() });
            let text = counted("mods.imageCounter", None, props.index, props.count);
            let text = scene.add(chip, Content::Text(label(&text, super::sans(12.5, 400), white(0.7))));
            scene.set_style(text, flow());
            self.chip = Some(chip);
        }
        if moved || self.shown == Shown::Waiting {
            self.picture(scene, props);
        }
    }

    // Adds or removes the arrow buttons so they show only where there is a picture to step to.
    fn arrows(&mut self, scene: &mut Scene, props: &LightboxProps) {
        let wants = (props.index > 0, props.index + 1 < props.count);
        let middle = |left: bool, look: GlyphLook| {
            let side = look.icon.size + 2.0 * look.pad;
            let margin = Edges { top: Dim::Px(-side / 2.0), ..Edges::all(Dim::Px(0.0)) };
            let inset = Edges {
                top: Dim::Pct(50.0),
                right: if left { Dim::Auto } else { Dim::Px(EDGE) },
                bottom: Dim::Auto,
                left: if left { Dim::Px(EDGE) } else { Dim::Auto },
            };
            Style { position: Position::Absolute, inset, margin, ..glyph_style(look) }
        };
        match (wants.0, self.previous.is_some()) {
            (true, false) => {
                let look = round(CHEVRON_LEFT, 20.0, 12.0);
                let button = GlyphButton::plant(scene, self.group, look, &t("mods.lightbox.previous"));
                scene.set_style(button.node, middle(true, look));
                self.previous = Some(button);
            }
            (false, true) => {
                if let Some(button) = self.previous.take() {
                    scene.remove(button.node);
                }
            }
            _ => {}
        }
        match (wants.1, self.next.is_some()) {
            (true, false) => {
                let look = round(CHEVRON_RIGHT, 20.0, 12.0);
                let button = GlyphButton::plant(scene, self.group, look, &t("mods.lightbox.next"));
                scene.set_style(button.node, middle(false, look));
                self.next = Some(button);
            }
            (false, true) => {
                if let Some(button) = self.next.take() {
                    scene.remove(button.node);
                }
            }
            _ => {}
        }
    }

    // Starts a picture over in the stand-in box, or shows Preview unavailable when it failed.
    fn picture(&mut self, scene: &mut Scene, props: &LightboxProps) {
        for node in [self.image.take(), self.stand_in.take()].into_iter().flatten() {
            scene.remove(node);
        }
        let alt = counted("mods.lightbox.alt", Some(&props.title), props.index, props.count);
        scene.set_input(self.frame, Input { hit: Hit::None, ..Input::default() });
        scene.set_content(self.frame, plain_box());
        scene.set_style(self.frame, sized(standing(self.client)));
        scene.set_access(self.frame, Access::new(Role::Image, &alt));
        match &props.picture {
            Picture::Failed => self.failed(scene),
            picture => {
                let stand_in = scene.add(self.frame, Content::Box(plate(white(0.04), None, RADIUS_UI)));
                scene.set_style(stand_in, absolute(Edges::all(Dim::Px(0.0))));
                pulse(scene, stand_in);
                self.stand_in = Some(stand_in);
                self.shown = Shown::Waiting;
                if let Picture::Ready(source) = picture {
                    let look = ImageLook {
                        fit: Fit::Contain,
                        radius: Corners::all(RADIUS_UI),
                        ..ImageLook::of(source.clone())
                    };
                    let image = scene.add(self.frame, Content::Image(look));
                    scene.set_style(image, absolute(Edges::all(Dim::Px(0.0))));
                    scene.set(image, Property::Opacity, 0.0);
                    self.image = Some(image);
                    self.shown = Shown::Loading;
                }
            }
        }
    }

    // Shows Preview unavailable in the stand-in box.
    fn failed(&mut self, scene: &mut Scene) {
        self.shown = Shown::Failed;
        scene.set_input(self.frame, Input { hit: Hit::Box, ..Input::default() });
        scene.set_content(self.frame, Content::Box(plate(white(0.04), None, RADIUS_UI)));
        self.stand_in = Some(words(scene, self.frame, &t("mods.previewUnavailable"), 13.0, white(0.45)));
    }

    // Fades the picture in and fits it once decoded, or shows Preview unavailable when it failed.
    fn loaded(&mut self, cx: &mut Cx, ok: bool) {
        let Some(scene) = cx.scene() else {
            return;
        };
        if let Some(stand_in) = self.stand_in.take() {
            scene.remove(stand_in);
        }
        if !ok {
            if let Some(image) = self.image.take() {
                scene.remove(image);
            }
            return self.failed(scene);
        }
        self.shown = Shown::Shown;
        scene.set_input(self.frame, Input { hit: Hit::Box, ..Input::default() });
        if let Some(image) = self.image {
            scene.animate(image, &[(Property::Opacity, 1.0)], css(HOVER_MS));
        }
        self.refit(cx);
    }

    // Sizes the frame to the picture fitted in the window, or to the stand-in box.
    fn refit(&mut self, cx: &mut Cx) {
        let (frame, client, image) = (self.frame, self.client, self.image);
        let Some(scene) = cx.scene() else {
            return;
        };
        let natural = image.filter(|_| self.shown == Shown::Shown).and_then(|image| image::natural_size(scene, image));
        let size = natural.map_or_else(|| standing(client), |natural| fitted(natural, client));
        scene.set_style(frame, sized(size));
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::views::assets::{X, CHEVRON_LEFT};

    use super::{body_kind, BodyKind, *};

    // ------------ Browse Mods Tests ------------
    // The sorts on offer, the page size and category readings, when typing searches, the toolbar line, the pager line
    // and which body shows for each state of the feed, and the last page shown again while it is read afresh.

    #[test]
    fn relevance_is_offered_only_while_searching() {
        let plain: Vec<_> = sort_choices(false).into_iter().map(|(sort, _)| sort).collect();
        assert_eq!(plain.first(), Some(&GameBananaSort::New));
        assert!(!plain.contains(&GameBananaSort::Relevance) && plain.len() == 5);
        let searching = sort_choices(true);
        assert_eq!(searching[0], (GameBananaSort::Relevance, "mods.browse.sort.relevance"));
        assert_eq!(searching.len(), 6);
        let place = Place { query: "hat".to_string(), ..Place::default() };
        assert_eq!(
            (Place::default().active_sort(), place.active_sort()),
            (GameBananaSort::New, GameBananaSort::Relevance)
        );
    }

    #[test]
    fn the_page_size_falls_back_to_sixteen_and_category_zero_is_all() {
        assert_eq!((per_page_of("24"), per_page_of(""), per_page_of("0"), per_page_of("many")), (24, 16, 16, 16));
        assert_eq!((category_of("0"), category_of("12"), category_of("")), (None, Some(12), None));
        let place = Place::default();
        assert_eq!((place.page, place.category.as_str(), place.search_sort), (1, "0", GameBananaSort::Relevance));
    }

    #[test]
    fn typing_searches_only_once_the_trimmed_text_differs() {
        assert_eq!(settled_query(" hat ", ""), Some("hat".to_string()));
        assert_eq!(settled_query("hat  ", "hat"), None);
        assert_eq!(settled_query("", "hat"), Some(String::new()));
        assert_eq!(settled_query("   ", ""), None);
    }

    #[test]
    fn the_line_warns_until_a_search_then_tells_how_much_loaded() {
        assert_eq!(summary("", (3.0, 9.0, true)), t("mods.browse.disclaimer"));
        let all = tv("mods.browse.allMatches", &[("query", Arg::Text("hat".to_string()))]);
        assert_eq!(summary("hat", (3.0, 3.0, false)), all);
        let some = tv(
            "mods.browse.truncated",
            &[("shown", Arg::Number(3.0)), ("total", Arg::Number(90.0)), ("query", Arg::Text("hat".to_string()))],
        );
        assert_eq!(summary("hat", (3.0, 90.0, true)), some);
        assert_eq!(
            page_line(2, 5.0),
            tv("mods.browse.pageOf", &[("page", Arg::Number(2.0)), ("total", Arg::Number(5.0))])
        );
        assert_eq!(page_line(2, 1.0), tv("mods.browse.page", &[("page", Arg::Number(2.0))]));
        assert_eq!(empty_text(""), t("mods.browse.noMods"));
    }

    #[test]
    fn the_body_follows_the_feed() {
        let mut feed = Feed { loading: true, ..Feed::default() };
        assert_eq!(body_kind(&feed), BodyKind::Waiting);
        feed.loading = false;
        assert_eq!(body_kind(&feed), BodyKind::Empty);
        feed.mods.push(GameBananaMod::default());
        assert_eq!(body_kind(&feed), BodyKind::Grid);
        feed.loading = true;
        assert_eq!(body_kind(&feed), BodyKind::Grid);
        feed.error = Some("HTTP 503".to_string());
        assert_eq!(body_kind(&feed), BodyKind::Failed);
    }

    #[test]
    fn the_last_page_shows_again_only_for_the_same_place_and_size_and_its_refresh_is_quiet() {
        let page = FeedPage { mods: vec![GameBananaMod::default()], total_pages: 3.0, ..FeedPage::default() };
        let shelf = (Place::default(), "24".to_string(), page.clone());
        assert_eq!(shelved(Some(&shelf), &Place::default(), "24"), Some(&page));
        assert_eq!(shelved(Some(&shelf), &Place::default(), "48"), None);
        assert_eq!(shelved(Some(&shelf), &Place { page: 2, ..Place::default() }, "24"), None);
        assert_eq!(shelved(None, &Place::default(), "24"), None);
        let mut feed = Feed { loading: true, behind: true, ..Feed::default() };
        feed.show(page.clone());
        assert!(feed.same(&page) && !feed.busy());
        assert_eq!(body_kind(&feed), BodyKind::Grid);
        assert!(!feed.same(&FeedPage::default()));
        feed.behind = false;
        assert!(feed.busy());
    }

    // ------------ Mod Cards And Pictures Tests ------------
    // The hero's height, the viewer's fit inside the window and its stand-in, the arrows' steps at both ends and the
    // round buttons.

    #[test]
    fn the_hero_keeps_its_pictures_shape_between_200_and_420() {
        assert_eq!(hero_height(900.0, None), 200.0);
        assert_eq!(hero_height(900.0, Some((1600, 900))), 420.0);
        assert_eq!(hero_height(600.0, Some((1600, 900))), 337.5);
        assert_eq!(hero_height(900.0, Some((3000, 300))), 200.0);
        assert_eq!(hero_height(900.0, Some((0, 300))), 200.0);
    }

    #[test]
    fn a_picture_keeps_its_size_until_the_window_is_too_small_then_scales_as_one() {
        assert_eq!(fitted((800, 600), (1600.0, 1000.0)), (800.0, 600.0));
        let (w, h) = fitted((3000, 1000), (1000.0, 800.0));
        assert!((w - 880.0).abs() < 0.01 && (h - 880.0 / 3.0).abs() < 0.01, "{w} {h}");
        let (w, h) = fitted((1000, 3000), (1000.0, 800.0));
        assert!((h - 680.0).abs() < 0.01 && (w - 680.0 / 3.0).abs() < 0.01, "{w} {h}");
        assert_eq!(fitted((0, 10), (1000.0, 800.0)), (0.0, 0.0));
        let (w, h) = standing((1000.0, 800.0));
        assert!((w - 700.0).abs() < 0.01 && (h - 480.0).abs() < 0.01, "{w} {h}");
    }

    #[test]
    fn the_arrows_step_without_wrapping() {
        assert_eq!(stepped(VK_LEFT, 0, 3), None);
        assert_eq!(stepped(VK_LEFT, 2, 3), Some(1));
        assert_eq!(stepped(VK_RIGHT, 1, 3), Some(2));
        assert_eq!(stepped(VK_RIGHT, 2, 3), None);
        assert_eq!(stepped(0x41, 1, 3), None);
    }

    #[test]
    fn the_round_buttons_are_circles_of_their_icon_and_padding() {
        let close = round(X, 18.0, 10.0);
        assert_eq!((close.radius, close.fill, close.hover_fill), (19.0, white(0.08), white(0.15)));
        assert_eq!(round(CHEVRON_LEFT, 20.0, 12.0).radius * 2.0, 44.0);
        assert_eq!(close.ink, ROUND_INK);
        assert_eq!(glyph_style(close).size, (Dim::Px(38.0), Dim::Px(38.0)));
    }
}

#[cfg(test)]
mod browse_detail_tests {
    use crate::views::ipc::GameBananaMod;

    use super::{button_props, FilesKind, *};

    // ------------ Mod Detail Tests ------------
    // The page built from the list's card, the byline, when the stats show, a file's meta line, the older copy and
    // other file rules, each file's button and the files section for each answer.

    fn file(id: i64, family: Option<&str>, added: Option<f64>) -> GameBananaFile {
        GameBananaFile {
            id,
            file_name: format!("f{id}.zip"),
            family: family.map(str::to_string),
            date_added: added,
            installable: true,
            ..GameBananaFile::default()
        }
    }

    fn copy(file_id: i64) -> InstalledCopy {
        InstalledCopy { mod_id: format!("m{file_id}"), file_id: Some(file_id) }
    }

    #[test]
    fn the_page_starts_from_the_card_and_its_thumbnail() {
        let from = GameBananaMod {
            id: 7,
            name: "Hat".to_string(),
            likes: 3.0,
            submitter: Some("Ana".to_string()),
            ..GameBananaMod::default()
        };
        let seed =
            Seed { id: 7, name: "Hat".to_string(), thumbnail: Some("https://t/1.jpg".to_string()), from: Some(from) };
        let profile = seeded_profile(seed);
        assert_eq!((profile.id, profile.likes, profile.submitter.as_deref()), (7, 3.0, Some("Ana")));
        assert_eq!(profile.images.len(), 1);
        assert_eq!((profile.images[0].url.as_str(), profile.images[0].hero_url.as_ref()), ("https://t/1.jpg", None));
        let bare = seeded_profile(Seed { id: 8, name: "Cap".to_string(), thumbnail: None, from: None });
        assert!(bare.images.is_empty() && bare.files.is_empty() && bare.files_error.is_none());
        assert!(DetailState::seeded(Seed { id: 8, name: String::new(), thumbnail: None, from: None }).loading);
    }

    #[test]
    fn the_byline_joins_what_is_known_and_the_stats_wait_for_an_answer() {
        let mut profile = GameBananaProfile {
            submitter: Some("Ana".to_string()),
            category: Some("Skins".to_string()),
            version: Some("1.2".to_string()),
            ..GameBananaProfile::default()
        };
        assert_eq!(subline(&profile, 0.0), "Ana · Skins · v1.2");
        profile.category = None;
        profile.version = Some(String::new());
        assert_eq!(subline(&profile, 0.0), "Ana");
        assert!(!stats_known(&profile, true));
        assert!(stats_known(&profile, false));
        profile.files_error = Some("No answer".to_string());
        assert!(!stats_known(&profile, false));
        profile.views = 2.0;
        assert!(stats_known(&profile, true));
    }

    #[test]
    fn a_files_line_shows_its_version_and_skips_an_unknown_size() {
        let mut shown = file(1, None, None);
        assert_eq!(file_meta(&shown), "");
        shown.version = Some("2".to_string());
        assert_eq!(file_meta(&shown), "v2");
    }

    #[test]
    fn an_older_copy_is_an_earlier_file_of_the_same_family() {
        let files =
            vec![file(1, Some("main"), Some(10.0)), file(2, Some("main"), Some(20.0)), file(3, Some("alt"), Some(5.0))];
        let copies = vec![copy(1)];
        assert_eq!(older_copy(&files, &copies, &files[1]), Some(copies[0].clone()));
        assert_eq!(older_copy(&files, &copies, &files[0]), None);
        assert_eq!(older_copy(&files, &copies, &files[2]), None);
        assert_eq!(older_copy(&files, &[copy(2)], &files[0]), None);
        assert_eq!(older_copy(&files, &copies, &file(4, None, Some(30.0))), None);
        assert!(!other_file_installed(&files, &copies));
        assert!(other_file_installed(&files, &[copy(9)]));
        assert!(!other_file_installed(&files, &[InstalledCopy { mod_id: "m".to_string(), file_id: None }]));
    }

    #[test]
    fn each_file_gets_the_button_its_install_state_asks_for() {
        let base = Situation {
            installed: false,
            mine: false,
            started: false,
            cancelling: false,
            update: false,
            installable: true,
            busy: false,
        };
        assert_eq!(control_for(&base), ControlKind::Install { update: false, disabled: false });
        assert_eq!(control_for(&Situation { installed: true, mine: true, ..base }), ControlKind::Installed);
        let mine = Situation { mine: true, busy: true, ..base };
        assert_eq!(control_for(&mine), ControlKind::Cancel { cancelling: false });
        assert_eq!(control_for(&Situation { started: true, ..mine }), ControlKind::Installing);
        let flagged = Situation { installable: false, update: true, ..base };
        assert_eq!(control_for(&flagged), ControlKind::Install { update: true, disabled: true });
        assert_eq!(
            control_for(&Situation { busy: true, ..base }),
            ControlKind::Install { update: false, disabled: true }
        );
        let cancel = button_props(&ControlKind::Cancel { cancelling: true }).map(|props| (props.label, props.disabled));
        assert_eq!(cancel, Some((t("common.cancelling"), true)));
        assert_eq!(button_props(&ControlKind::Installed), None);
    }

    #[test]
    fn the_files_section_follows_the_answer() {
        let mut profile = GameBananaProfile::default();
        assert_eq!(files_kind(&profile, true), FilesKind::Waiting);
        assert_eq!(files_kind(&profile, false), FilesKind::Empty);
        profile.files_error = Some("No answer".to_string());
        assert_eq!(files_kind(&profile, false), FilesKind::Failed);
        profile.files.push(file(1, None, None));
        assert_eq!(files_kind(&profile, true), FilesKind::List);
    }
}
