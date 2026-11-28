// ------------ Browse Mods ------------
// The Browse view inside Mods, also the drawer's mods gallery. Searches and filters GameBanana for one game, pages
// through its mods, opens a mod's own page and remembers where each game was left.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use peebify_ui::event::Event;
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::scroll;
use peebify_ui::text::TextLook;
use peebify_ui::Color;

use super::browse_mod_detail::{DetailOut, DetailState, Done, ModDetail, Owner};
use super::lightbox::Pictures;
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps};
use crate::views::components::ui::{flow, label, plant_icon, Icon};
use crate::views::data::games::GameId;
use crate::views::lib::gamebanana::{
    game_banana_categories, game_banana_feed, FeedPage, FeedQuery, GameBananaCategory, GameBananaImage, GameBananaMod,
    GameBananaProfile, GameBananaSort,
};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::store::settings_store;
use crate::views::store::Changed;
use crate::views::theme::{self, white};
use list::{ListOut, ListView};

mod list;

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
    let mut look = label(text, theme::sans(size, weight), color);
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
    let number = scene.add(row, Content::Text(label(text, theme::sans(font, 400), color)));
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
        let mut look = label(text, theme::sans(*size, 400), *color);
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
                settings_store::set(cx, PER_PAGE_SETTING, &value);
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

// ------------ Tests ------------
// The sorts on offer, the page size and category readings, when typing searches, the toolbar line, the pager line
// and which body shows for each state of the feed.

#[cfg(test)]
mod tests;
