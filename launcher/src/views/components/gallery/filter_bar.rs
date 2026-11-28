// ------------ Gallery Filter Bar ------------
// The row under the Gallery's header, wrapping when narrow: the kind switch, the Favourites chip, a chip for each game
// with captures, and pushed right how many captures the filters show with their size, and Open folder.

use std::collections::HashMap;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{Align, BoxLook, Content, Corners, Dim, Direction, Edges, Style};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::text::TextLook;

use super::media::{displayed, group, put, star_look, text_node};
use crate::views::app::Cx;
use crate::views::components::ui::controls::{SegmentProps, SegmentedControl};
use crate::views::components::ui::tooltip::{Hint, HintProps, IconButton, IconButtonProps, IconLook};
use crate::views::components::ui::{activated, flow, ink_to, label, lit, plate, pressable, Icon, Ink};
use crate::views::data::games::{game, GameId};
use crate::views::lib::custom_media::{icon_fallback, icon_src_for};
use crate::views::lib::format::fmt_bytes;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::FOLDER_OPEN;
use crate::views::lib::ipc::MediaSlice;
use crate::views::store::media_store::KindFilter;
use crate::views::theme::{self, white, CLEAR, RADIUS_SMALL, RADIUS_TILE, RADIUS_UI};

const KINDS: [(KindFilter, &str, &str); 3] = [
    (KindFilter::All, "all", "gallery.kinds.all"),
    (KindFilter::Screenshot, "screenshot", "common.screenshots"),
    (KindFilter::Clip, "clip", "gallery.kinds.clips"),
];

pub(super) enum FilterOut {
    Kind(KindFilter),
    Favourites,
    Game(GameId),
    Folder,
}

pub(super) struct BarFacts<'a> {
    pub kind: KindFilter,
    pub favourites: bool,
    pub game: Option<GameId>,
    pub games: &'a [(GameId, usize)],
    pub shown: Option<(usize, f64)>,
    pub folder: &'a str,
    pub icons: &'a HashMap<GameId, MediaSlice>,
}

// Returns a centred row layout with the given gaps.
fn row(gap: (f32, f32)) -> Style {
    Style { direction: Direction::Row, align: Align::Center, gap, ..flow() }
}

// ------------ Filter Chip ------------
// A 34 px chip with a picture before its words, pressed in while its filter is on, with an optional tooltip.

// Gives a chip's rest and hover looks, pressed in and unchanged on hover while its filter is on.
fn chip_looks(active: bool) -> (BoxLook, BoxLook) {
    let line = |a: f32| Some((white(a), false));
    if active {
        let look = plate(white(0.12), line(0.3), RADIUS_UI);
        (look.clone(), look)
    } else {
        (plate(white(0.05), line(0.15), RADIUS_UI), plate(white(0.09), line(0.25), RADIUS_UI))
    }
}

// Gives a chip's text ink, full white while its filter is on and brightening on hover otherwise.
fn chip_ink(active: bool) -> Ink {
    if active {
        Ink::fixed(white(1.0))
    } else {
        Ink { rest: white(0.8), hover: white(1.0) }
    }
}

// Returns the look of a game's icon inside its chip.
fn game_look(source: Source) -> ImageLook {
    ImageLook { fit: Fit::Cover, radius: Corners::all(RADIUS_SMALL), ..ImageLook::of(source) }
}

struct FilterChip {
    hint: Hint,
    node: NodeId,
    lead: NodeId,
    words: NodeId,
    hovered: bool,
    said: Option<(String, String, bool)>,
}

impl FilterChip {
    // Plants a 34 px chip inside its tooltip with a picture before its words, or nothing without a scene.
    fn plant(cx: &mut Cx, parent: NodeId, lead: Content, size: f32, left: f32) -> Option<FilterChip> {
        let mut hint = Hint::plant(cx, parent, HintProps::default());
        let scene = cx.scene()?;
        let padding = Edges { top: 0.0, right: 11.0, bottom: 0.0, left };
        let style = Style { size: (Dim::Auto, Dim::Px(34.0)), padding, shrink: 0.0, ..row((7.0, 0.0)) };
        let node = put(scene, hint.node, Content::Box(chip_looks(false).0), style);
        let lead = put(scene, node, lead, Style { size: (Dim::Px(size), Dim::Px(size)), shrink: 0.0, ..flow() });
        scene.set_input(lead, Input { hit: Hit::None, ..Input::default() });
        let words = text_node(scene, node);
        hint.focus_with(node);
        Some(FilterChip { hint, node, lead, words, hovered: false, said: None })
    }

    // Sets the chip's tooltip, words, accessible name and pressed state, skipping unchanged words.
    fn dress(&mut self, cx: &mut Cx, words: &str, aria: &str, tip: Option<String>, active: bool) {
        self.hint.set(cx, HintProps { tip, ..HintProps::default() });
        let said = (words.to_string(), aria.to_string(), active);
        if self.said.as_ref() == Some(&said) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let (rest, hover) = chip_looks(active);
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, hover, None));
        scene.set_input(self.node, pressable(Focus::Stop, false));
        scene.set_access(self.node, Access { checked: Some(active), ..Access::new(Role::Button, aria) });
        self.said = Some(said);
        self.shade(scene);
    }

    // Draws the chip's words and picture in the ink for its state and hover.
    fn shade(&self, scene: &mut Scene) {
        let Some((words, _, active)) = self.said.as_ref() else {
            return;
        };
        let ink = chip_ink(*active);
        let look = TextLook { tabular: true, ..label(words, theme::sans(13.0, 500), ink.drawn(self.hovered)) };
        scene.set_content(self.words, Content::Text(look));
        ink_to(scene, self.words, ink, self.hovered);
        ink_to(scene, self.lead, ink, self.hovered);
    }

    // Tracks hover and tells whether the chip was pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.hint.event(cx, event) {
            return false;
        }
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
            return false;
        }
        activated(cx, self.node, event)
    }

    // Removes the chip together with its tooltip.
    fn remove(self, cx: &mut Cx) {
        self.hint.remove(cx);
    }
}

// ------------ The Bar ------------
// Game chips follow the library: one per game that has captures, in the games' usual order, planted again only when
// the games or their icons change. A game's icon that fails to load falls back to the built-in one.

struct GameChip {
    id: GameId,
    wanted: Option<Source>,
    fell: bool,
    chip: FilterChip,
}

pub(super) struct FilterBar {
    node: NodeId,
    kinds: SegmentedControl,
    favourites: Option<FilterChip>,
    divider: NodeId,
    games: Vec<GameChip>,
    right: NodeId,
    count: NodeId,
    folder: IconButton,
}

// Builds the kind switch's options with the given kind picked.
fn kind_props(kind: KindFilter) -> SegmentProps {
    let options = KINDS.iter().map(|(_, value, key)| (value.to_string(), t(key))).collect();
    let value = KINDS.iter().find(|(known, _, _)| *known == kind).map_or("all", |(_, value, _)| value).to_string();
    SegmentProps { options, value, aria: Some(t("gallery.kind")), ..SegmentProps::default() }
}

// Builds the Open folder button's props, with the folder's path as its tooltip when known.
fn folder_props(folder: &str) -> IconButtonProps {
    let ink = Ink { rest: white(0.7), hover: white(1.0) };
    let look =
        IconLook { side: 34.0, radius: RADIUS_TILE, fill: CLEAR, hover_fill: white(0.1), ink, press_scale: None };
    let icon = Some(Icon { shape: FOLDER_OPEN, size: 16.0, spin: false });
    let tip = (!folder.is_empty()).then(|| folder.to_string());
    IconButtonProps { label: t("gallery.openFolder"), tip, icon, look, ..IconButtonProps::default() }
}

// Returns the style of the divider before the game chips, hidden when there are none.
fn divider_style(shown: bool) -> Style {
    let margin = Edges { left: Dim::Px(4.0), right: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
    displayed(Style { size: (Dim::Px(1.0), Dim::Px(22.0)), margin, shrink: 0.0, ..flow() }, shown)
}

impl FilterBar {
    // Plants the filter bar with its kind switch, Favourites chip, divider, count and Open folder button.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> FilterBar {
        let margin = Edges { bottom: Dim::Px(20.0), ..Edges::all(Dim::Px(0.0)) };
        let node =
            cx.scene().map_or(parent, |scene| group(scene, parent, Style { wrap: true, margin, ..row((10.0, 8.0)) }));
        let kinds = SegmentedControl::plant(cx, node, kind_props(KindFilter::All));
        let star = Content::Path(star_look(false, white(1.0)));
        let favourites = FilterChip::plant(cx, node, star, 14.0, 10.0);
        let (divider, right, count) = match cx.scene() {
            Some(scene) => {
                let divider = put(scene, node, Content::Box(plate(white(0.1), None, 0.0)), divider_style(false));
                let pushed = Edges { left: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
                let right = group(scene, node, Style { margin: pushed, ..row((10.0, 0.0)) });
                (divider, right, text_node(scene, right))
            }
            None => (node, node, node),
        };
        let folder = IconButton::plant(cx, right, folder_props(""));
        FilterBar { node, kinds, favourites, divider, games: Vec::new(), right, count, folder }
    }

    // Updates every filter, game chip, the shown count with its size and the folder button.
    pub fn dress(&mut self, cx: &mut Cx, facts: BarFacts) {
        self.kinds.set(cx, kind_props(facts.kind));
        if let Some(chip) = self.favourites.as_mut() {
            let words = t("gallery.favourites");
            chip.dress(cx, &words, &words, None, facts.favourites);
        }
        self.sync_games(cx, facts.games, facts.icons);
        for ((id, count), shown) in facts.games.iter().zip(self.games.iter_mut()) {
            let name = game(*id).name.to_string();
            let vars = [("game", Arg::Text(name.clone())), ("count", Arg::Number(*count as f64))];
            let (words, aria, active) = (count.to_string(), tv("gallery.gameChip", &vars), facts.game == Some(*id));
            shown.chip.dress(cx, &words, &aria, Some(name), active);
        }
        let words = facts.shown.map_or_else(String::new, |(count, size)| {
            tv("gallery.shown", &[("count", Arg::Number(count as f64)), ("size", Arg::Text(fmt_bytes(size)))])
        });
        if let Some(scene) = cx.scene() {
            let look = TextLook { tabular: true, ..label(&words, theme::sans(11.5, 500), white(0.55)) };
            scene.set_content(self.count, Content::Text(look));
            scene.set_style(self.divider, divider_style(!self.games.is_empty()));
        }
        self.folder.set(cx, folder_props(facts.folder));
    }

    // Plants the game chips again, only when the games or their icons changed.
    fn sync_games(&mut self, cx: &mut Cx, games: &[(GameId, usize)], icons: &HashMap<GameId, MediaSlice>) {
        let wanted: Vec<(GameId, Option<Source>)> =
            games.iter().map(|(id, _)| (*id, icon_src_for(*id, icons))).collect();
        let kept: Vec<(GameId, Option<Source>)> =
            self.games.iter().map(|shown| (shown.id, shown.wanted.clone())).collect();
        if kept == wanted {
            return;
        }
        for shown in self.games.drain(..) {
            shown.chip.remove(cx);
        }
        for (id, source) in wanted {
            let lead = source.clone().map_or(Content::Group, |source| Content::Image(game_look(source)));
            if let Some(chip) = FilterChip::plant(cx, self.node, lead, 20.0, 7.0) {
                self.games.push(GameChip { id, wanted: source, fell: false, chip });
            }
        }
        if let Some(scene) = cx.scene() {
            scene.reorder(self.right, usize::MAX);
        }
    }

    // Tells which filter or the folder button was pressed, swapping a game icon that failed for the stock one.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<FilterOut> {
        if let Some(value) = self.kinds.event(cx, event) {
            return KINDS.iter().find(|(_, known, _)| *known == value).map(|(kind, _, _)| FilterOut::Kind(*kind));
        }
        if self.favourites.as_mut().is_some_and(|chip| chip.event(cx, event)) {
            return Some(FilterOut::Favourites);
        }
        if self.folder.event(cx, event).is_some() {
            return Some(FilterOut::Folder);
        }
        if let Event::Image { node, ok: false } = event {
            for shown in self.games.iter_mut().filter(|shown| shown.chip.lead == *node && !shown.fell) {
                shown.fell = true;
                let fallback = icon_fallback(shown.id).filter(|fallback| shown.wanted.as_ref() != Some(fallback));
                if let (Some(source), Some(scene)) = (fallback, cx.scene()) {
                    scene.set_content(shown.chip.lead, Content::Image(game_look(source)));
                }
            }
            return None;
        }
        let mut picked = None;
        for shown in &mut self.games {
            if shown.chip.event(cx, event) {
                picked = Some(FilterOut::Game(shown.id));
            }
        }
        picked
    }

    // Removes the bar's chips and folder button from the page.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(chip) = self.favourites {
            chip.remove(cx);
        }
        for shown in self.games {
            shown.chip.remove(cx);
        }
        self.folder.remove(cx);
    }
}
