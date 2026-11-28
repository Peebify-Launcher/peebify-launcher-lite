// ------------ The List ------------
// The toolbar, the warning or search line and install progress sit above the feed and its pager.
// While a new page loads the old cards stay, dimmed and still, instead of placeholders.

use peebify_ui::event::{Event, Hit, Input};
use peebify_ui::look::{Align, Columns, Content, Dim, Direction, Display, Edges, Style};
use peebify_ui::scene::{NodeId, Property};

use super::super::lightbox::{plant_placeholder, Card, Pictures};
use super::super::mod_progress_row::ModProgressRow;
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps};
use crate::views::components::ui::search_field::{SearchField, SearchOut, SearchProps};
use crate::views::components::ui::select::{Select, SelectProps};
use crate::views::components::ui::{flow, label, Icon};
use crate::views::data::games::game;
use crate::views::lib::gamebanana::feed_error_text;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{CHEVRON_LEFT, CHEVRON_RIGHT};
use crate::views::lib::motion::{css, HOVER_MS};
use crate::views::theme::{self, white};
use super::{
    empty_text, margin_top, message, page_line, per_page_of, sort_choices, summary, Feed, State, ALL_CATEGORIES,
    CARD_LEAST, PER_PAGE_OPTIONS, WRAPS,
};

pub(super) enum ListOut {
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
pub(super) enum BodyKind {
    Failed,
    Waiting,
    Empty,
    Grid,
}

// Tells which body the feed shows, a failure, placeholders, an empty line or the cards.
pub(super) fn body_kind(feed: &Feed) -> BodyKind {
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
    pub(super) fn remove(self, cx: &mut Cx) {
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

pub(super) struct ListView {
    pub(super) node: NodeId,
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
    pub(super) fn plant(cx: &mut Cx, parent: NodeId, state: &State, pictures: &mut Pictures) -> ListView {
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
            let summary = scene.add(node, Content::Text(label("", theme::sans(12.0, 400), white(0.55))));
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
    pub(super) fn draw(&mut self, cx: &mut Cx, state: &State, pictures: &mut Pictures) {
        self.search.set(cx, search_props(state));
        self.category.set(cx, category_props(state));
        self.sort.set(cx, sort_props(state));
        self.per_page.set(cx, per_page_props(state));
        let line = summary(&state.place.query, state.feed.matches);
        let summary = self.summary;
        if let Some(scene) = cx.scene() {
            let mut look = label(&line, theme::sans(12.0, 400), white(0.55));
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
                    scene.set_content(pager.line, Content::Text(label(&text, theme::sans(12.5, 400), white(0.45))));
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
                let line = scene.add(node, Content::Text(label(&text, theme::sans(12.5, 400), white(0.45))));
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
    pub(super) fn event(&mut self, cx: &mut Cx, event: &Event, state: &State) -> Option<ListOut> {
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
    pub(super) fn remove(self, cx: &mut Cx) {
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
