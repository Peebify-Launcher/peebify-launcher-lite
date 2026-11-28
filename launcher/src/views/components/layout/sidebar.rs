// ------------ Sidebar ------------
// The slim rail on the left: the page buttons, the user's games (dragged or Alt+arrowed to reorder, with marks for
// updates and active downloads), the version, and the two pills that slide to the active page and game.

use std::time::{Duration, Instant};

use peebify_ui::access;
use peebify_ui::event::{Event, Hit, Input, Live, Phase};
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{Align, BoxLook, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{self, Axis, Bar, ScrollLook};
use peebify_ui::spring::Motion;
use peebify_ui::{focus, motion, Color, Rect};

use super::wallpaper_layer::start_game_switch_wave;
use crate::views::app::Cx;
use crate::views::components::ui::{flow, label, plant_icon, plate, Icon};
use crate::views::data::games::{game, GameId};
use crate::views::lib::assets;
use crate::views::lib::custom_media::{icon_fallback, icon_src_for};
use crate::views::lib::download::is_active_job;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{DOWNLOAD, HOME, IMAGES, LINE_CHART, PUZZLE, SETTINGS};
use crate::views::lib::ipc::channel_label;
use crate::views::lib::motion::{
    css_curve, EASE_OUT_SOFT, RAIL_STRETCH_DOWN, RAIL_STRETCH_SCALE, RAIL_STRETCH_UP, SPRING_THUMB,
};
use crate::views::lib::reorder::{
    aim, crossed, key_target, preview_order, rest_offset, shift_for, step_of, Held, Phase as Lift, Slot, LIFT_SCALE,
    SETTLE_MS, SHIFT_MS, SWAP_MS,
};
use crate::views::store::library_store::{move_to, set_preview};
use crate::views::store::settings_store::SettingsStore;
use crate::views::store::ui_store::{set_active_game, set_view, View};
use crate::views::store::Changed;
use crate::views::theme::{self, accent_grad, black, white, Recipe, RADIUS_UI};
use rail_button::{ButtonLook, RailButton};

mod rail_button;

const SOURCE: &str = "sidebar";
const RAIL_WIDTH: f32 = 60.0;
const BUTTON: f32 = 40.0;
pub(crate) const ICON: f32 = 34.0;
const LIST: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::None, fade: 12.0, contain: true };
const PRESS: f32 = 0.94;
const RETIP: Duration = Duration::from_millis(350);
const NAV_PILL: (f32, f32, f32) = (3.0, 22.0, 9.0);
const GAME_PILL: (f32, f32, f32) = (2.0, 18.0, 11.0);
const DOT_RING: Color = Color { r: 14, g: 14, b: 18, a: 1.0 };

pub type RailNav = (View, &'static [&'static str], &'static str, Option<&'static str>);

const NAV: [RailNav; 6] = [
    (View::Home, HOME, "layout.sidebar.home", None),
    (View::Playtime, LINE_CHART, "common.playtime", Some("hideSidebarPlaytime")),
    (View::Gallery, IMAGES, "common.gallery", Some("hideSidebarGallery")),
    (View::Downloads, DOWNLOAD, "common.downloads", Some("hideSidebarDownloads")),
    (View::Mods, PUZZLE, "common.mods", Some("hideSidebarMods")),
    (View::Settings, SETTINGS, "common.settings", None),
];

// ------------ Shared With Settings ------------
// The rail's glass, its page buttons left after the hide switches, and the words a keyboard move announces; the
// Appearance preview and the Settings library list use them too.

// Returns the rail's glass backdrop.
pub fn rail_backdrop() -> Content {
    Content::Glass(theme::glass(Recipe::Rail))
}

// Returns the page buttons left on the rail after the hide switches in settings.
pub fn rail_nav(settings: &SettingsStore) -> Vec<RailNav> {
    NAV.iter().filter(|(_, _, _, hide)| hide.is_none_or(|key| settings.value(key) != "true")).copied().collect()
}

// Announces a game's new place in the list to screen readers.
pub fn announce_moved(cx: &mut Cx, key: &str, id: GameId, to: usize, total: usize) {
    let words = tv(
        key,
        &[
            ("game", Arg::Text(game(id).name.to_string())),
            ("position", Arg::Number((to + 1) as f64)),
            ("total", Arg::Number(total as f64)),
        ],
    );
    access::announce(cx.ui, cx.window, &words, Live::Polite);
}

// Returns the store changes that make the sidebar redraw.
pub fn reads() -> Changed {
    Changed::UI
        | Changed::SETTINGS
        | Changed::GAMES
        | Changed::QUEUE
        | Changed::CUSTOMIZATION
        | Changed::LIBRARY
        | Changed::LANGUAGE
       
}

// Returns a game's spoken name, adding whether it is playing and has an update.
fn game_label(name: &str, running: bool, update: bool) -> String {
    let named = [("game", Arg::Text(name.to_string()))];
    match (running, update) {
        (true, true) => tv("layout.sidebar.gamePlayingUpdate", &named),
        (true, false) => tv("layout.sidebar.gamePlaying", &named),
        (false, true) => tv("layout.sidebar.gameUpdate", &named),
        (false, false) => name.to_string(),
    }
}

// Returns the eased motion the other rows shift with while one is held.
fn shift() -> Motion {
    css_curve(EASE_OUT_SOFT, SHIFT_MS)
}

// Returns the glide a game row uses when the list order changes.
fn swap_glide() -> Option<Motion> {
    Some(Motion::Timed(peebify_ui::motion::Timed { curve: EASE_OUT_SOFT, ms: SWAP_MS }))
}

// ------------ Game Rows ------------
// A game's row holds its button and the held shadow behind it. A running game wears no mark here: Home's buttons and
// job cards show what a game is doing.

struct GameRow {
    id: GameId,
    wrap: NodeId,
    button: RailButton,
    shadow: NodeId,
    source: Option<Source>,
    laid: Option<Rect>,
}

// Returns the look a game icon is drawn with in the list, cover-fitted with rounded corners.
fn icon_look(source: Source) -> ImageLook {
    ImageLook { fit: Fit::Cover, radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) }
}

// Centres a square of the given side inside its parent.
fn square(scene: &mut Scene, node: NodeId, side: f32) {
    let inset = Edges { top: Dim::Pct(50.0), left: Dim::Pct(50.0), ..Edges::all(Dim::Auto) };
    let half = -side / 2.0;
    let margin = Edges { top: Dim::Px(half), left: Dim::Px(half), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(
        node,
        Style { position: Position::Absolute, inset, margin, size: (Dim::Px(side), Dim::Px(side)), ..Style::default() },
    );
}

// Returns a clear rounded box that casts only the given shadow.
fn ringed(color: Color, blur: f32, spread: f32) -> BoxLook {
    let shadow = Shadow { dx: 0.0, dy: 0.0, blur, spread, color, inset: false };
    BoxLook { fill: Fill::Solid(black(0.0)), border: None, radius: Corners::all(RADIUS_UI), shadows: vec![shadow] }
}

impl GameRow {
    // Adds a game's row with its icon button and the hidden shadow shown while held.
    pub(super) fn plant(cx: &mut Cx, parent: NodeId, id: GameId, source: Option<Source>) -> GameRow {
        let wrap = cx.scene().map_or(parent, |scene| {
            let wrap = scene.add(parent, Content::Group);
            scene.set_style(wrap, Style { shrink: 0.0, glide: swap_glide(), ..flow() });
            scene.watch_size(wrap, true);
            wrap
        });
        let mut shadow = wrap;
        let shown = source.clone();
        let button = RailButton::plant(cx, wrap, true, |scene, node| {
            let held = scene.add(node, Content::Box(ringed(black(0.5), 16.0, 0.0)));
            square(scene, held, ICON);
            scene.set(held, Property::OffsetY, 8.0);
            scene.set(held, Property::Opacity, 0.0);
            shadow = held;
            let image = scene.add(node, shown.map_or(Content::Group, |source| Content::Image(icon_look(source))));
            scene.set_style(image, Style { size: (Dim::Px(ICON), Dim::Px(ICON)), ..flow() });
            image
        });
        GameRow { id, wrap, button, shadow, source, laid: None }
    }
}

// ------------ Version ------------
// The channel and version under the games, left out of layout when hidden, and the version line only once it is known.

// Returns the version block's style, out of the layout when hidden.
fn version_block_style(shown: bool) -> Style {
    Style {
        display: if shown { Display::Flex } else { Display::None },
        direction: Direction::Column,
        align: Align::Center,
        gap: (0.0, 5.0),
        margin: Edges { top: Dim::Auto, ..Edges::all(Dim::Px(0.0)) },
        shrink: 0.0,
        ..flow()
    }
}

// Returns the version line's style, out of the layout until the version is known.
fn version_line_style(shown: bool) -> Style {
    Style { display: if shown { Display::Flex } else { Display::None }, ..flow() }
}

// ------------ Pills ------------
// The active page's and game's markers on the rail's left edge, springing to their button on the thumb spring (the game
// pill stretching); the first placement stays put, and a new owner fades the pill in over a fading ghost of the old.

struct Pill {
    node: NodeId,
    bar: NodeId,
    ghost: NodeId,
    rest: f32,
    at: Option<(usize, f32)>,
}

// Places a pill at the rail's left edge, hidden and ignoring presses.
fn place_pill(scene: &mut Scene, node: NodeId, (width, height): (f32, f32), left: f32) {
    let inset = Edges { top: Dim::Px(0.0), left: Dim::Px(left), ..Edges::all(Dim::Auto) };
    scene.set_style(
        node,
        Style { position: Position::Absolute, inset, size: (Dim::Px(width), Dim::Px(height)), ..Style::default() },
    );
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    scene.set(node, Property::Opacity, 0.0);
}

// Adds a pill and its ghost, with an inner bar that stretches for the game pill.
fn plant_pill(scene: &mut Scene, parent: NodeId, (width, height, _): (f32, f32, f32), left: f32, game: bool) -> Pill {
    let radius = Corners { tl: 0.0, tr: width, br: width, bl: 0.0 };
    let look = BoxLook { fill: accent_grad(), radius, ..BoxLook::default() };
    let node = scene.add(parent, if game { Content::Group } else { Content::Box(look.clone()) });
    place_pill(scene, node, (width, height), left);
    let ghost = scene.add(parent, Content::Box(look.clone()));
    place_pill(scene, ghost, (width, height), left);
    let bar = if game {
        let bar = scene.add(node, Content::Box(look));
        scene.set_style(
            bar,
            Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() },
        );
        bar
    } else {
        node
    };
    Pill { node, bar, ghost, rest: if game { 0.8 } else { 1.0 }, at: None }
}

impl Pill {
    // Springs the pill to its target, placing it at once the first time and hiding it when there is none.
    fn aim(&mut self, scene: &mut Scene, target: Option<(usize, f32)>, stretch: bool, now: Instant) {
        let Some((who, y)) = target else {
            if self.at.take().is_some() {
                scene.set(self.node, Property::Opacity, 0.0);
                scene.set(self.ghost, Property::Opacity, 0.0);
            }
            return;
        };
        match self.at {
            None => {
                scene.set(self.node, Property::OffsetY, y);
                scene.set(self.node, Property::Opacity, self.rest);
            }
            Some((was, from)) if was != who || (from - y).abs() > 0.25 => {
                if was != who {
                    self.cross(scene, now);
                }
                scene.animate(self.node, &[(Property::OffsetY, y)], SPRING_THUMB);
                if stretch && !motion::reduced() {
                    scene.animate(self.bar, &[(Property::ScaleY, RAIL_STRETCH_SCALE)], RAIL_STRETCH_UP);
                    let later = Duration::from_millis(u64::from(RAIL_STRETCH_UP.ms));
                    scene.animate_after(self.bar, &[(Property::ScaleY, 1.0)], RAIL_STRETCH_DOWN, later);
                }
            }
            Some(_) => {}
        }
        self.at = Some((who, y));
    }

    // Fades a ghost out where the pill was and fades the pill in for its new owner.
    fn cross(&self, scene: &mut Scene, now: Instant) {
        let left = scene.value(self.node, Property::OffsetY, now);
        let shown = scene.value(self.node, Property::Opacity, now);
        scene.set(self.ghost, Property::OffsetY, left);
        scene.set(self.ghost, Property::Opacity, shown);
        scene.animate(self.ghost, &[(Property::Opacity, 0.0)], SPRING_THUMB);
        scene.set(self.node, Property::Opacity, 0.0);
        scene.animate(self.node, &[(Property::Opacity, self.rest)], SPRING_THUMB);
    }
}

// ------------ Dragging ------------
// A press on a game that moves 4 px picks it up; the rest is lib/reorder.rs.

struct Drag {
    id: GameId,
    start: f32,
    moved: bool,
    slots: Vec<Slot>,
    scroll_at: f32,
    held: Option<Held>,
    previewed: Option<usize>,
    settle: Option<u32>,
}

// ------------ The Rail ------------

pub struct Sidebar {
    pub node: NodeId,
    nav_column: NodeId,
    nav: Vec<(View, RailButton, Option<Rect>)>,
    nav_pill: Pill,
    list_scroll: NodeId,
    list: NodeId,
    games: Vec<GameRow>,
    game_pill: Pill,
    version: (NodeId, NodeId, NodeId),
    drag: Option<Drag>,
    suppress_click: bool,
    reglide: Option<u32>,
    retip: Option<(u32, View)>,
}

impl Sidebar {
    // Builds the rail with its logo, page buttons, game list, version and pills.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<Sidebar> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Group);
        let aside = Style {
            size: (Dim::Px(RAIL_WIDTH), Dim::Auto),
            align_self: Some(Align::Stretch),
            direction: Direction::Column,
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(node, aside);
        let backdrop = scene.add(node, rail_backdrop());
        scene.set_style(
            backdrop,
            Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() },
        );
        let inner = scene.add(node, Content::Group);
        let column = Style {
            direction: Direction::Column,
            align: Align::Center,
            grow: 1.0,
            min: (Dim::Auto, Dim::Px(0.0)),
            padding: Edges { top: 13.0, right: 0.0, bottom: 11.0, left: 0.0 },
            ..flow()
        };
        scene.set_style(inner, column);
        let logo = assets::source("/icons/app.png").map(|source| ImageLook {
            fit: Fit::Contain,
            radius: Corners::all(RADIUS_UI),
            ..ImageLook::of(source)
        });
        let logo = scene.add(inner, logo.map_or(Content::Group, Content::Image));
        let below = |gap: f32| Edges { bottom: Dim::Px(gap), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(
            logo,
            Style { size: (Dim::Px(32.0), Dim::Px(32.0)), margin: below(14.0), shrink: 0.0, ..flow() },
        );
        let nav_column = scene.add(inner, Content::Group);
        scene.set_style(
            nav_column,
            Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 6.0), shrink: 0.0, ..flow() },
        );
        let nav_pill = plant_pill(scene, nav_column, NAV_PILL, -10.0, false);
        let rule = scene.add(inner, Content::Box(plate(white(0.1), None, 0.0)));
        let above = Edges { top: Dim::Px(11.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(rule, Style { size: (Dim::Px(26.0), Dim::Px(1.0)), margin: above, shrink: 0.0, ..flow() });
        let list_scroll = scene.add(inner, Content::Scroll(LIST));
        let fills = Style {
            grow: 1.0,
            size: (Dim::Px(40.0), Dim::Auto),
            min: (Dim::Auto, Dim::Px(0.0)),
            align_self: Some(Align::Center),
            direction: Direction::Column,
            ..flow()
        };
        scene.set_style(list_scroll, fills);
        let list = scene.add(list_scroll, Content::Group);
        let rows = Style {
            direction: Direction::Column,
            align: Align::Center,
            gap: (0.0, 6.0),
            padding: Edges { top: 12.0, right: 0.0, bottom: 12.0, left: 0.0 },
            ..flow()
        };
        scene.set_style(list, rows);
        let game_pill = plant_pill(scene, list, GAME_PILL, -10.0, true);
        let block = scene.add(inner, Content::Group);
        scene.set_style(block, version_block_style(false));
        let channel = scene.add(block, Content::Text(label("", theme::sans(9.0, 500), white(0.5))));
        scene.set_style(channel, flow());
        let version = scene.add(block, Content::Text(label("", theme::sans(9.0, 400), white(0.5))));
        scene.set_style(version, version_line_style(false));
        let mut sidebar = Sidebar {
            node,
            nav_column,
            nav: Vec::new(),
            nav_pill,
            list_scroll,
            list,
            games: Vec::new(),
            game_pill,
            version: (block, channel, version),
            drag: None,
            suppress_click: false,
            reglide: None,
            retip: None,
        };
        sidebar.update(cx);
        Some(sidebar)
    }

    // Returns the games to show, using another view's reorder preview when there is one.
    fn visible(cx: &Cx) -> Vec<GameId> {
        let library = &cx.stores.library;
        match &library.preview {
            Some(preview) if preview.source != SOURCE => preview.order.clone(),
            _ => library.visible.clone(),
        }
    }

    // Brings the page buttons, games, version and pills up to date.
    pub fn update(&mut self, cx: &mut Cx) {
        self.update_nav(cx);
        self.update_games(cx);
        self.update_version(cx);
        self.aim_pills(cx);
    }

    // Rebuilds the page buttons when the hidden set changes and marks the active page and download count.
    fn update_nav(&mut self, cx: &mut Cx) {
        let wanted = rail_nav(&cx.stores.settings);
        if wanted.iter().map(|(view, ..)| *view).ne(self.nav.iter().map(|(view, ..)| *view)) {
            for (_, button, _) in std::mem::take(&mut self.nav) {
                button.remove(cx);
            }
            for (view, shape, _, _) in &wanted {
                let icon = Icon { shape, size: 18.0, spin: false };
                let button = RailButton::plant(cx, self.nav_column, false, |scene, node| {
                    plant_icon(scene, node, icon, white(1.0))
                });
                if let Some(scene) = cx.scene() {
                    scene.watch_size(button.hint.node, true);
                }
                self.nav.push((*view, button, None));
            }
            self.nav_pill.at = None;
        }
        let active_view = cx.stores.ui.active_view;
        let active_jobs = cx.stores.queue.jobs.iter().filter(|job| is_active_job(job)).count();
        for ((view, _, key, _), (_, button, _)) in wanted.iter().zip(self.nav.iter_mut()) {
            let label = t(key);
            let badge = if *view == View::Downloads { active_jobs } else { 0 };
            let spoken = if badge > 0 {
                tv(
                    "layout.sidebar.activeBadge",
                    &[("label", Arg::Text(label.clone())), ("count", Arg::Number(badge as f64))],
                )
            } else {
                label.clone()
            };
            let look = ButtonLook { label, spoken, active: active_view == *view, badge, dot: false, described: false };
            button.dress(cx, &look);
        }
    }

    // Adds, removes and orders game rows to match the list, refreshing their names, marks and icons.
    fn update_games(&mut self, cx: &mut Cx) {
        let order = Self::visible(cx);
        let gone: Vec<usize> = (0..self.games.len()).rev().filter(|at| !order.contains(&self.games[*at].id)).collect();
        for at in gone {
            let row = self.games.remove(at);
            let wrap = row.wrap;
            row.button.remove(cx);
            if let Some(scene) = cx.scene() {
                scene.remove(wrap);
            }
        }
        let before: Vec<GameId> = self.games.iter().map(|row| row.id).collect();
        for id in &order {
            if !self.games.iter().any(|row| row.id == *id) {
                let source = icon_src_for(*id, &cx.stores.customization.game_icons).or_else(|| icon_fallback(*id));
                let row = GameRow::plant(cx, self.list, *id, source);
                self.games.push(row);
            }
        }
        self.games.sort_by_key(|row| order.iter().position(|id| *id == row.id));
        let moved = before != order;
        let (active, count) = (cx.stores.ui.active_game, order.len());
        for (index, row) in self.games.iter_mut().enumerate() {
            let running = cx.stores.games.running.contains(&row.id);
            let update = cx.stores.games.updates.contains(&row.id);
            let source = icon_src_for(row.id, &cx.stores.customization.game_icons).or_else(|| icon_fallback(row.id));
            let label = game_label(game(row.id).name, running, update);
            let look = ButtonLook {
                label: label.clone(),
                spoken: label,
                active: row.id == active,
                badge: 0,
                dot: update,
                described: count > 1,
            };
            row.button.dress(cx, &look);
            if let Some(scene) = cx.scene() {
                if moved {
                    scene.reorder(row.wrap, index + 2);
                }
                if source != row.source {
                    if let Some(source) = source.clone() {
                        scene.set_content(row.button.mark, Content::Image(icon_look(source)));
                    }
                    row.source = source;
                }
            }
        }
    }

    // Shows or hides the channel and version under the games.
    fn update_version(&mut self, cx: &mut Cx) {
        let shown = cx.stores.settings.value("hideSidebarVersion") != "true";
        let channel = channel_label(cx.stores.ui.build_type);
        let version = cx.stores.ui.app_version.clone();
        let Some(scene) = cx.scene() else {
            return;
        };
        let (block, channel_node, version_node) = self.version;
        scene.set_style(block, version_block_style(shown));
        scene.set_style(version_node, version_line_style(!version.is_empty()));
        let mut channel_look = label(&channel, theme::sans(9.0, 500), white(0.5));
        (channel_look.upper, channel_look.tracking_em) = (true, 0.1);
        scene.set_content(channel_node, Content::Text(channel_look));
        let text = if version.is_empty() { String::new() } else { format!("v{version}") };
        let mut version_look = label(&text, theme::sans(9.0, 400), white(0.5));
        version_look.tracking_em = 0.06;
        scene.set_content(version_node, Content::Text(version_look));
    }

    // Aims both pills at the active page and game, following a held game while dragged.
    fn aim_pills(&mut self, cx: &mut Cx) {
        let nav_y = self
            .nav
            .iter()
            .find(|(_, button, _)| button.active)
            .and_then(|(view, _, laid)| (*laid).map(|laid| (*view as usize, laid.y + NAV_PILL.2)));
        let held = self.drag.as_ref().and_then(|drag| drag.held.map(|held| (drag.id, held.offset)));
        let active = cx.stores.ui.active_game;
        let game_y = self.games.iter().find(|row| row.id == active).and_then(|row| {
            let pulled = held.filter(|(id, _)| *id == row.id).map_or(0.0, |(_, offset)| offset);
            row.laid.map(|laid| (row.id as usize, laid.y + GAME_PILL.2 + pulled))
        });
        let now = cx.now;
        if let Some(scene) = cx.scene() {
            self.nav_pill.aim(scene, nav_y, false, now);
            self.game_pill.aim(scene, game_y, true, now);
        }
    }

    // Handles sizes, timers, drags, Alt+arrow moves and presses on page and game buttons.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Sized { node, rect } => {
                if self.sized(cx, *node, *rect) {
                    return true;
                }
            }
            Event::Timer(id) if self.reglide == Some(*id) => {
                self.reglide = None;
                if let Some(scene) = cx.scene() {
                    for row in &self.games {
                        scene.set_style(row.wrap, Style { shrink: 0.0, glide: swap_glide(), ..flow() });
                    }
                }
                return true;
            }
            Event::Timer(id) if self.retip.is_some_and(|(timer, _)| timer == *id) => {
                let view = self.retip.take().map(|(_, view)| view);
                if let Some((_, button, _)) = self.nav.iter_mut().find(|(at, _, _)| Some(*at) == view) {
                    button.hint.rehover(cx);
                }
                return true;
            }
            Event::Timer(id) if self.drag.as_ref().is_some_and(|drag| drag.settle == Some(*id)) => {
                self.land(cx);
                return true;
            }
            Event::Drag { node, phase, y, .. } => {
                if let Some(at) = self.games.iter().position(|row| row.button.node == *node) {
                    self.dragged(cx, at, *phase, *y);
                    return true;
                }
            }
            Event::Key(key) => {
                let focused = cx.scene().and_then(|scene| focus::focused(scene));
                let at = self.games.iter().position(|row| Some(row.button.node) == focused);
                if let (Some(at), None) = (at, self.drag.as_ref()) {
                    if let Some(to) = key_target(key, at, self.games.len()) {
                        self.keyed(cx, at, to);
                        return true;
                    }
                }
            }
            _ => {}
        }
        let mut took = false;
        let mut picked_view = None;
        for (view, button, _) in &mut self.nav {
            if button.event(cx, event).is_some() {
                picked_view = Some(*view);
            }
        }
        if let Some(view) = picked_view {
            let changed = cx.stores.ui.active_view != view;
            set_view(cx, view);
            if changed {
                self.retip = Some((cx.timer(RETIP), view));
            }
            took = true;
        }
        let mut picked_game = None;
        for row in &mut self.games {
            if row.button.event(cx, event).is_some() {
                picked_game = Some((row.id, row.button.node));
            }
        }
        if let Some((id, node)) = picked_game {
            if std::mem::take(&mut self.suppress_click) && matches!(event, Event::Click { .. }) {
                return true;
            }
            if id != cx.stores.ui.active_game {
                if let Some(rect) = cx.scene().and_then(|scene| scene.bounds(node)) {
                    let now = cx.now;
                    start_game_switch_wave(cx.ui, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, now);
                }
            }
            set_active_game(cx, id);
            set_view(cx, View::Home);
            took = true;
        }
        took
    }

    // Records where a page button or game row was laid out and re-aims the pills.
    fn sized(&mut self, cx: &mut Cx, node: NodeId, rect: Rect) -> bool {
        let mut took = false;
        for (_, button, laid) in &mut self.nav {
            if button.hint.node == node {
                *laid = Some(rect);
                took = true;
            }
        }
        for row in &mut self.games {
            if row.wrap == node {
                row.laid = Some(rect);
                took = true;
            }
        }
        if took {
            self.aim_pills(cx);
        }
        took
    }

    // Moves a game by keyboard, announces its new place and scrolls it into view.
    fn keyed(&mut self, cx: &mut Cx, at: usize, to: usize) {
        let id = self.games[at].id;
        let total = self.games.len();
        move_to(cx, id, to);
        announce_moved(cx, "layout.sidebar.moved", id, to, total);
        let wrap = self.games[at].wrap;
        if let Some(scene) = cx.scene() {
            scroll::into_view(scene, self.list_scroll, wrap);
        }
    }

    // Starts, moves or ends a game drag, ignored when fewer than two games show.
    fn dragged(&mut self, cx: &mut Cx, at: usize, phase: Phase, y: f32) {
        match phase {
            Phase::Start => {
                if self.games.len() < 2 {
                    return;
                }
                if self.drag.as_ref().is_some_and(|drag| drag.settle.is_some()) {
                    self.land(cx);
                }
                self.suppress_click = false;
                let scroll_at = cx.scene().map_or(0.0, |scene| scroll::offset(scene, self.list_scroll));
                let id = self.games[at].id;
                self.drag = Some(Drag {
                    id,
                    start: y,
                    moved: false,
                    slots: Vec::new(),
                    scroll_at,
                    held: None,
                    previewed: None,
                    settle: None,
                });
            }
            Phase::Move => self.pulled(cx, y),
            Phase::End | Phase::Cancel => self.dropped(cx),
        }
    }

    // Lifts the game once moved far enough, then follows the pointer and previews the new order.
    fn pulled(&mut self, cx: &mut Cx, y: f32) {
        let Some(drag) = self.drag.as_mut().filter(|drag| drag.settle.is_none()) else {
            return;
        };
        if !drag.moved {
            if !crossed(drag.start, y) {
                return;
            }
            let slots: Option<Vec<Slot>> = self
                .games
                .iter()
                .map(|row| row.laid.map(|laid| Slot { top: laid.y, bottom: laid.y + laid.h }))
                .collect();
            let Some(slots) = slots.filter(|slots| slots.len() >= 2) else {
                self.drag = None;
                return;
            };
            drag.slots = slots;
            drag.moved = true;
            self.suppress_click = true;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        scroll::edge_scroll(scene, self.list_scroll, y);
        let Some(from) = self.games.iter().position(|row| row.id == drag.id) else {
            return;
        };
        let step = step_of(&drag.slots, from);
        let scrolled = scroll::offset(scene, self.list_scroll) - drag.scroll_at;
        let Some((offset, to)) = aim(&drag.slots, from, step, y - drag.start + scrolled) else {
            return;
        };
        let held = Held { from, to, offset, step, phase: Lift::Drag };
        drag.held = Some(held);
        for (index, row) in self.games.iter().enumerate() {
            if index == from {
                scene.set(row.wrap, Property::OffsetY, offset);
                scene.set(row.wrap, Property::Scale, LIFT_SCALE);
                scene.set_on_top(row.wrap, true);
                scene.animate(row.shadow, &[(Property::Opacity, 1.0)], shift());
            } else {
                scene.animate(row.wrap, &[(Property::OffsetY, shift_for(&held, index))], shift());
            }
        }
        let changed = drag.previewed != Some(to);
        drag.previewed = Some(to);
        let ids: Vec<GameId> = self.games.iter().map(|row| row.id).collect();
        if changed {
            set_preview(cx, SOURCE, preview_order(&ids, from, to));
        }
        self.aim_pills(cx);
    }

    // Settles a dropped game into its new slot before landing it, or lands at once when motion is reduced.
    fn dropped(&mut self, cx: &mut Cx) {
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        let Some(held) = drag.held.filter(|_| drag.moved) else {
            self.drag = None;
            return;
        };
        if motion::reduced() {
            self.land(cx);
            return;
        }
        let rest = rest_offset(&drag.slots, held.from, held.to);
        drag.held = Some(Held { offset: rest, phase: Lift::Settle, ..held });
        let settle = css_curve(EASE_OUT_SOFT, SETTLE_MS);
        if let (Some(row), Some(scene)) = (self.games.get(held.from), cx.scene()) {
            scene.animate(row.wrap, &[(Property::OffsetY, rest), (Property::Scale, 1.0)], settle);
        }
        let timer = cx.timer(Duration::from_millis(u64::from(SETTLE_MS)));
        if let Some(drag) = self.drag.as_mut() {
            drag.settle = Some(timer);
        }
        self.aim_pills(cx);
    }

    // Ends a drag, saving the new order when the game moved and clearing the preview.
    fn land(&mut self, cx: &mut Cx) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        let held = drag.held.filter(|held| held.to != held.from);
        if let Some(scene) = cx.scene() {
            for row in &self.games {
                if held.is_some() {
                    scene.set_style(row.wrap, Style { shrink: 0.0, ..flow() });
                }
                scene.set(row.wrap, Property::OffsetY, 0.0);
                scene.set(row.wrap, Property::Scale, 1.0);
                scene.set_on_top(row.wrap, false);
                scene.animate(row.shadow, &[(Property::Opacity, 0.0)], shift());
            }
        }
        if let Some(held) = held {
            move_to(cx, drag.id, held.to);
            self.reglide = Some(cx.timer(Duration::ZERO));
        }
        set_preview(cx, SOURCE, None);
        self.aim_pills(cx);
    }

    // Takes the rail and its button tooltips out of the scene.
    pub fn remove(self, cx: &mut Cx) {
        for (_, button, _) in self.nav {
            button.remove(cx);
        }
        for row in self.games {
            row.button.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Tests ------------
// A game's spoken name says whether it runs and has an update, as Sidebar.tsx builds it.

#[cfg(test)]
mod tests;
