// ------------ Gallery ------------
// The Gallery page with its capture tiles and the bar for bulk actions on selected captures.

use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;
use peebify_ui::event::{Access, Event, Focus, Hit, Input, Key, Role};
use peebify_ui::glass::GlassLook;
use peebify_ui::look::{Align, Columns, Content, Corners, Dim, Direction, Display, Edges, Style};
use peebify_ui::scene::{NodeId, Property};
use peebify_ui::text::TextLook;
use peebify_ui::{scroll, Color};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use super::filter_bar::{BarFacts, FilterBar, FilterOut};
use super::media::{
    absolute, day_paths, drop_node, fallback, filtered, game_counts, group, put, run_between, text_node,
};
use super::media::{Filters, MediaTile, ScrollWatch, TileFacts, TileOut};
use super::media_viewer::{MediaViewer, ViewerOut};
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps};
use crate::views::components::ui::glass_page::{GlassPage, PageProps};
use crate::views::components::ui::panels::pulse;
use crate::views::components::ui::tooltip::{IconButtonProps, IconLook};
use crate::views::components::ui::{activated, flow, ink_to, label, pad, plain_text, plant_icon, plate, pressable};
use crate::views::components::ui::{Icon, Ink};
use crate::views::data::games::GameId;
use crate::views::data::settings::SettingsCategory;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{IMAGES, REFRESH_CW, SETTINGS, X};
use crate::views::lib::ipc::MediaSlice;
use crate::views::lib::ipc_overlay::{open_capture_folder, MediaItem};
use crate::views::lib::motion::{fade, FADE_MS};
use crate::views::lib::playtime::{fmt_day_heading, group_by_day, today};
use crate::views::store::media_store::{self, KindFilter, MediaStore};
use crate::views::store::ui_store::{self, View};
use crate::views::store::{overlay_store, session_ui_store, Changed};
use crate::views::theme::{self, white, Recipe, DANGER, DANGER_SOFT, RADIUS_TILE, RADIUS_UI};
use selection_bar::{BarOut, SelectionBar};

mod selection_bar;

const PAGE: usize = 96;
const NEAR_MORE: f32 = 500.0;
const CH: f32 = 0.539;
const HEADER_HEIGHT: f32 = 37.0;
const BAR_MS: u32 = 160;
const BAR_DROP: f32 = 16.0;
const SHOT_KEY: &str = "overlayShotHotkey";
const SHOT_DEFAULT: &str = "Alt+S";
const A_KEY: u16 = 0x41;

type Keyed = (KindFilter, Option<String>, bool);

// Returns the store changes that redraw the page's body.
fn dresses_body() -> Changed {
    Changed::MEDIA | Changed::LANGUAGE | Changed::CUSTOMIZATION | Changed::SETTINGS | Changed::OVERLAY
}

// Returns the store changes the Gallery page updates for.
pub fn reads() -> Changed {
    dresses_body() | Changed::UI
}

// ------------ Rules ------------
// Which body the page shows, and when opening it lists the captures: before the first list or after a failure.
// Capture events keep the list fresh otherwise, so entering the page does not read the folder again.

// Tells whether opening the page lists the captures, only before the first list or after a failure.
fn lists_on_entry(media: &MediaStore) -> bool {
    !media.loading && (!media.hydrated || media.error.is_some())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    Loading,
    Nothing,
    Empty { nothing_captured: bool },
    Grid,
}

// Picks loading, nothing, the empty box or the grid for the page's body.
fn shape_of(hydrated: bool, failed: bool, count: usize, nothing_captured: bool) -> Shape {
    match (hydrated, failed, count) {
        (false, _, _) => Shape::Loading,
        (true, true, 0) => Shape::Nothing,
        (true, false, 0) => Shape::Empty { nothing_captured },
        _ => Shape::Grid,
    }
}

// Returns a day's heading, naming today and yesterday and dating older days.
fn day_heading(today: NaiveDate, date: NaiveDate) -> String {
    match (today - date).num_days() {
        0 => t("common.today"),
        1 => t("gallery.yesterday"),
        _ => fmt_day_heading(today, date),
    }
}

// Makes a centred text that wraps at about the given number of characters.
fn wrapped(text: &str, size: f32, color: Color, chars: f32) -> Content {
    let look = label(text, theme::sans(size, 400), color);
    Content::Text(TextLook { wrap: Some(chars * CH * size), centered: true, ..look })
}

// Returns a centred row layout with the same gap both ways.
fn row(gap: f32) -> Style {
    Style { direction: Direction::Row, align: Align::Center, gap: (gap, gap), ..flow() }
}

// Returns the grid layout that fills each row with tiles at least 200 px wide.
fn tile_grid() -> Style {
    Style { display: Display::Grid, columns: Columns::Fill { min: 200.0 }, gap: (12.0, 12.0), ..flow() }
}

// Builds the props of a button with a label and a small icon.
fn labelled(label: String, shape: &'static [&'static str]) -> ButtonProps {
    ButtonProps { label, icon: Some(Icon { shape, size: 14.0, spin: false }), ..ButtonProps::default() }
}

// Makes a text with even-width digits.
fn tabular(text: &str, size: f32, weight: u16, color: Color) -> Content {
    Content::Text(TextLook { tabular: true, ..label(text, theme::sans(size, weight), color) })
}

// Builds the props of the selection bar's Clear button.
fn clear_props() -> IconButtonProps {
    let (ink, fill, hover_fill) = (Ink { rest: white(0.7), hover: white(1.0) }, white(0.0), white(0.1));
    let look = IconLook { side: 28.0, radius: RADIUS_TILE, fill, hover_fill, ink, press_scale: None };
    let (label, icon) = (t("gallery.selection.clear"), Some(Icon { shape: X, size: 14.0, spin: false }));
    IconButtonProps { label, icon, look, ..IconButtonProps::default() }
}

// ------------ Error And Empty ------------
// The red banner with the read error and Retry (spinning while it reads), and the dashed box for no captures: when
// nothing was ever captured it says how to take a screenshot and offers the overlay settings.

struct ErrorBanner {
    node: NodeId,
    text: NodeId,
    retry: ActionButton,
}

impl ErrorBanner {
    // Plants the red error banner with its text and Retry button, or nothing when the window has no scene.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<ErrorBanner> {
        let scene = cx.scene()?;
        let tint = |a: f32| Color { a, ..DANGER };
        let node = scene.insert(parent, 2, Content::Box(plate(tint(0.08), Some((tint(0.3), false)), RADIUS_UI)));
        let margin = Edges { bottom: Dim::Px(16.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(node, Style { padding: pad(17.0, 13.0), margin, shrink: 0.0, ..row(12.0) });
        let text = put(scene, node, plain_text(), Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let retry = ActionButton::plant(cx, node, ButtonProps::default());
        Some(ErrorBanner { node, text, retry })
    }

    // Shows the read error and a Retry button that spins and is off while it reads.
    fn dress(&mut self, cx: &mut Cx, error: &str, loading: bool) {
        let look = TextLook { wrap: Some(10_000.0), ..label(error, theme::sans(12.5, 400), DANGER_SOFT) };
        if let Some(scene) = cx.scene() {
            scene.set_content(self.text, Content::Text(look));
            scene.set_access(self.node, Access::new(Role::Alert, error));
        }
        let icon = Some(Icon { shape: REFRESH_CW, size: 14.0, spin: loading });
        self.retry.set(cx, ButtonProps { label: t("common.retry"), icon, disabled: loading, ..ButtonProps::default() });
    }
}

struct EmptyBox {
    node: NodeId,
    text: NodeId,
    hint: Option<(NodeId, ActionButton)>,
}

impl EmptyBox {
    // Plants the dashed empty box with its picture mark and text line.
    fn plant(cx: &mut Cx, parent: NodeId) -> EmptyBox {
        let Some(scene) = cx.scene() else {
            return EmptyBox { node: parent, text: parent, hint: None };
        };
        let node = scene.add(parent, Content::Box(plate(white(0.04), Some((white(0.15), true)), RADIUS_UI)));
        let column =
            Style { direction: Direction::Column, justify: Align::Center, padding: pad(25.0, 49.0), ..row(12.0) };
        scene.set_style(node, column);
        let mark = plant_icon(scene, node, Icon { shape: IMAGES, size: 22.0, spin: false }, white(1.0));
        scene.set(mark, Property::Opacity, 0.6);
        EmptyBox { node, text: text_node(scene, node), hint: None }
    }

    // Writes the empty box's words, with a how-to hint and settings button when nothing was ever captured.
    fn dress(&mut self, cx: &mut Cx, nothing_captured: bool) {
        let words = if nothing_captured { t("gallery.nothingCaptured") } else { t("gallery.noMatches") };
        if let Some(scene) = cx.scene() {
            scene.set_content(self.text, wrapped(&words, 13.5, white(0.6), 52.0));
        }
        if nothing_captured && self.hint.is_none() {
            if cx.stores.overlay.config.is_none() {
                overlay_store::reload_config(cx);
            }
            if let Some(text) = cx.scene().map(|scene| text_node(scene, self.node)) {
                self.hint = Some((text, ActionButton::plant(cx, self.node, ButtonProps::default())));
            }
        }
        if let Some((text, open)) = self.hint.take_if(|_| !nothing_captured) {
            open.remove(cx);
            drop_node(cx, text);
        }
        let overlay_on = cx.stores.settings.value("overlayEnabled") == "true";
        let hotkeys = cx.stores.overlay.config.as_ref().map(|config| config.hotkeys.as_slice()).unwrap_or_default();
        let shot = hotkeys.iter().find(|hotkey| hotkey.id == SHOT_KEY).map(|hotkey| hotkey.accelerator.clone());
        let key = shot.filter(|key| !key.is_empty()).unwrap_or_else(|| SHOT_DEFAULT.to_string());
        let Some((text, open)) = self.hint.as_mut() else {
            return;
        };
        let asked = if overlay_on { "gallery.hintOverlayOn" } else { "gallery.hintOverlayOff" };
        let words = wrapped(&tv(asked, &[("key", Arg::Text(key))]), 12.5, white(0.45), 52.0);
        if let (text, Some(scene)) = (*text, cx.scene()) {
            scene.set_content(text, words);
        }
        open.set(cx, labelled(t("gallery.openOverlaySettings"), SETTINGS));
    }

    // Opens the overlay settings when its button is pressed and tells whether it took the event.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Some((_, open)) = self.hint.as_mut() else {
            return false;
        };
        if open.event(cx, event).is_none() {
            return false;
        }
        session_ui_store::set_settings_cat(cx.stores, SettingsCategory::Overlay);
        ui_store::set_view(cx, View::Settings);
        true
    }

    // Removes the empty box and its button from the page.
    fn remove(mut self, cx: &mut Cx) {
        if let Some((_, open)) = self.hint.take() {
            open.remove(cx);
        }
        drop_node(cx, self.node);
    }
}

// ------------ Day Group ------------
// One day's captures: the grid, and a blurred glass heading that sticks to the top while tiles scroll under it.
// The heading is planted after the grid so it paints above, and its count covers every filtered capture that day.

// Returns the light panel glass of a day's sticky heading.
fn header_glass() -> Content {
    let look = theme::glass(Recipe::Panel);
    Content::Glass(GlassLook { tint: white(0.04), radius: Corners::all(RADIUS_TILE), ..look })
}

struct Section {
    key: String,
    date: NaiveDate,
    node: NodeId,
    header: NodeId,
    heading: NodeId,
    count: NodeId,
    day: Option<(NodeId, NodeId)>,
    grid: NodeId,
    tiles: Vec<MediaTile>,
}

const DAY_INK: Ink = Ink { rest: white(0.7), hover: white(1.0) };

impl Section {
    // Plants a day's group with its grid and sticky heading, or nothing when the window has no scene.
    fn plant(cx: &mut Cx, parent: NodeId, key: &str, date: NaiveDate) -> Option<Section> {
        let scene = cx.scene()?;
        let node = group(scene, parent, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
        let margin = Edges { top: Dim::Px(HEADER_HEIGHT + 10.0), ..Edges::all(Dim::Px(0.0)) };
        let grid = group(scene, node, Style { margin, ..tile_grid() });
        let header = scene.add(node, header_glass());
        let inset = Edges { top: Dim::Px(0.0), right: Dim::Px(-8.0), bottom: Dim::Auto, left: Dim::Px(-8.0) };
        let style = Style { size: (Dim::Auto, Dim::Px(HEADER_HEIGHT)), padding: Edges::all(8.0), ..absolute(inset) };
        scene.set_style(header, Style { direction: Direction::Row, align: Align::Baseline, gap: (10.0, 0.0), ..style });
        scene.set_input(header, Input { hit: Hit::Box, ..Input::default() });
        let (heading, count) = (text_node(scene, header), text_node(scene, header));
        scroll::set_sticky(scene, header, 0.0);
        let key = key.to_string();
        Some(Section { key, date, node, header, heading, count, day: None, grid, tiles: Vec::new() })
    }

    // Brings the day's tiles in line with its captures, keeping them when only new ones were added at the end.
    fn sync(&mut self, cx: &mut Cx, items: &[&MediaItem], icons: &HashMap<GameId, MediaSlice>) {
        let kept =
            self.tiles.len() <= items.len() && self.tiles.iter().zip(items).all(|(tile, item)| tile.path == item.path);
        if kept && self.tiles.len() == items.len() {
            return;
        }
        if !kept {
            for tile in self.tiles.drain(..) {
                tile.remove(cx);
            }
        }
        for item in &items[self.tiles.len()..] {
            if let Some(tile) = MediaTile::plant(cx, self.grid, item, icons, false) {
                self.tiles.push(tile);
            }
        }
    }

    // Writes the day's heading and count, adding Select day while selecting and removing it otherwise.
    fn dress(&mut self, cx: &mut Cx, count: usize, selecting: bool) {
        let Some(scene) = cx.scene() else {
            return;
        };
        let heading = day_heading(today(), self.date);
        scene.set_content(self.heading, Content::Text(label(&heading, theme::sans(14.0, 500), white(1.0))));
        scene.set_access(self.heading, Access::new(Role::Heading(2), &heading));
        scene.set_content(self.count, tabular(&count.to_string(), 11.5, 500, white(0.55)));
        match (selecting, self.day) {
            (true, None) => {
                let margin = Edges { left: Dim::Px(-4.0), ..Edges::all(Dim::Px(0.0)) };
                let link = group(scene, self.header, Style { margin, ..flow() });
                scene.set_input(link, pressable(Focus::Stop, false));
                let words = text_node(scene, link);
                scene.set(words, Property::Opacity, DAY_INK.opacity(false));
                self.day = Some((link, words));
            }
            (false, Some((link, _))) => {
                scene.remove(link);
                self.day = None;
            }
            _ => {}
        }
        if let Some((link, words)) = self.day {
            let text = t("gallery.selectDay");
            scene.set_content(words, Content::Text(label(&text, theme::sans(12.5, 500), DAY_INK.drawn(false))));
            scene.set_access(link, Access::new(Role::Button, &text));
        }
    }

    // Lights Select day on hover and tells whether it was pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let (Some((link, words)), Event::Hover { node, on }) = (self.day, event) {
            if *node == link {
                if let Some(scene) = cx.scene() {
                    ink_to(scene, words, DAY_INK, *on);
                }
                return false;
            }
        }
        self.day.is_some_and(|(link, _)| activated(cx, link, event))
    }

    // Removes the day's tiles and group from the page.
    fn remove(self, cx: &mut Cx) {
        for tile in self.tiles {
            tile.remove(cx);
        }
        drop_node(cx, self.node);
    }
}

// ------------ The Grid ------------
// Every shown day under each other, 24 px apart with room for the selection bar at the end. Days and tiles that stay
// are kept; a new filter brings a new grid, faded in.

struct Shown<'a> {
    groups: Vec<(String, NaiveDate, Vec<&'a MediaItem>)>,
    days: HashMap<String, Vec<String>>,
    selected: HashSet<String>,
    icons: HashMap<GameId, MediaSlice>,
}

enum Pressed {
    Tile(String, TileOut),
    Day(String),
}

struct Grid {
    node: NodeId,
    key: Keyed,
    sections: Vec<Section>,
}

impl Grid {
    // Plants the column of days, fading it in when it replaces another grid.
    fn plant(cx: &mut Cx, parent: NodeId, key: Keyed, faded: bool) -> Grid {
        let node = cx.scene().map_or(parent, |scene| {
            let padding = Edges { bottom: 96.0, ..Edges::all(0.0) };
            let node =
                group(scene, parent, Style { direction: Direction::Column, gap: (0.0, 24.0), padding, ..flow() });
            if faded {
                scene.set(node, Property::Opacity, 0.0);
                scene.animate(node, &[(Property::Opacity, 1.0)], fade(FADE_MS));
            }
            node
        });
        Grid { node, key, sections: Vec::new() }
    }

    // Brings the days and tiles in line with what is shown, keeping those that stay and shading each tile.
    fn sync(&mut self, cx: &mut Cx, shown: &Shown) {
        let selecting = !shown.selected.is_empty();
        let mut kept = std::mem::take(&mut self.sections);
        for (key, date, items) in &shown.groups {
            let found = kept.iter().position(|section| section.key == *key).map(|at| kept.remove(at));
            let Some(mut section) = found.or_else(|| Section::plant(cx, self.node, key, *date)) else {
                continue;
            };
            section.sync(cx, items, &shown.icons);
            section.dress(cx, shown.days.get(key).map_or(items.len(), Vec::len), selecting);
            for (tile, item) in section.tiles.iter_mut().zip(items) {
                let selected = shown.selected.contains(&item.path);
                let favourite = item.favourite;
                let facts = TileFacts { selecting, selected, favourite, length: item.duration_ms, deleting: None };
                tile.shade(cx, facts, &shown.icons);
            }
            self.sections.push(section);
        }
        for gone in kept {
            gone.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            for (at, section) in self.sections.iter().enumerate() {
                scene.reorder(section.node, at);
            }
        }
    }

    // Tells which day's Select day or which tile part was pressed, if any.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Pressed> {
        let mut pressed = None;
        for section in &mut self.sections {
            if section.event(cx, event) {
                return Some(Pressed::Day(section.key.clone()));
            }
            for tile in &mut section.tiles {
                if let Some(out) = tile.event(cx, event) {
                    pressed = Some(Pressed::Tile(tile.path.clone(), out));
                }
            }
        }
        pressed
    }

    // Walks every tile of every day in the grid.
    fn tiles(&mut self) -> impl Iterator<Item = &mut MediaTile> {
        self.sections.iter_mut().flat_map(|section| section.tiles.iter_mut())
    }

    // Removes every day and the grid itself from the page.
    fn remove(self, cx: &mut Cx) {
        for section in self.sections {
            section.remove(cx);
        }
        drop_node(cx, self.node);
    }
}

// ------------ Gallery Page ------------
// Lists the overlay's captures by day, 96 at a time, adding 96 more once the end comes within 500 px.
// A tick box starts selecting: a press toggles, Shift runs from the last tile, Escape clears, Ctrl+A takes all.

enum Body {
    Nothing,
    Loading(NodeId),
    Empty(EmptyBox),
    Grid(Grid),
}

impl Body {
    // Removes whatever the body currently shows.
    fn remove(self, cx: &mut Cx) {
        match self {
            Body::Empty(empty) => empty.remove(cx),
            Body::Loading(node) => drop_node(cx, node),
            Body::Grid(grid) => grid.remove(cx),
            Body::Nothing => {}
        }
    }
}

pub struct CapturesTab {
    parent: NodeId,
    page: GlassPage,
    filters: FilterBar,
    error: Option<ErrorBanner>,
    body: Body,
    bar: Option<SelectionBar>,
    leaving: Vec<(u32, SelectionBar)>,
    viewer: Option<MediaViewer>,
    viewing: Option<String>,
    viewed: usize,
    limit: usize,
    anchor: Option<String>,
    watch: ScrollWatch,
    visible: Vec<MediaItem>,
    keyed: Keyed,
}

// Returns the page frame's title.
fn page_props() -> PageProps {
    PageProps { title: t("common.gallery"), subtitle: None }
}

// Plants a grid of eight pulsing placeholder tiles shown while the captures load.
fn plant_loading(cx: &mut Cx, parent: NodeId) -> Option<NodeId> {
    let scene = cx.scene()?;
    let grid = put(scene, parent, Content::Group, tile_grid());
    scene.set_access(grid, Access::new(Role::Status, &t("gallery.loadingCaptures")));
    for _ in 0..8 {
        let tile = scene.add(grid, Content::Box(plate(white(0.05), None, RADIUS_UI)));
        scene.set_style(tile, Style { aspect: Some(16.0 / 9.0), ..flow() });
        pulse(scene, tile);
    }
    Some(grid)
}

// Returns the kind, game and favourites filters the page is keyed on.
fn keyed_of(cx: &Cx) -> Keyed {
    let media = &cx.stores.media;
    (media.kind, media.game.clone(), media.favourites)
}

impl CapturesTab {
    // Plants the Gallery page, lists the captures when needed and draws it, failing without a scene.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Result<CapturesTab, String> {
        if cx.scene().is_none() {
            return Err("the window has no scene to draw the gallery in".to_string());
        }
        let page = GlassPage::plant(cx, parent, page_props());
        if let Some(scene) = cx.scene() {
            scene.watch_size(page.node, true);
            scene.watch_size(page.body, true);
        }
        let filters = FilterBar::plant(cx, page.body);
        let keyed = keyed_of(cx);
        let mut tab = CapturesTab {
            parent,
            page,
            filters,
            error: None,
            body: Body::Nothing,
            bar: None,
            leaving: Vec::new(),
            viewer: None,
            viewing: None,
            viewed: 0,
            limit: PAGE,
            anchor: None,
            watch: ScrollWatch::default(),
            visible: Vec::new(),
            keyed,
        };
        if lists_on_entry(&cx.stores.media) {
            media_store::load(cx);
        }
        tab.update(cx, reads());
        Ok(tab)
    }

    // Recomputes the filtered captures and redraws the filters, error, body, selection bar and viewer.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(reads()) {
            return;
        }
        let keyed = keyed_of(cx);
        let media = &cx.stores.media;
        let (hydrated, loading, error) = (media.hydrated, media.loading, media.error.clone());
        let (selected, folder) = (media.selected.clone(), media.folder.clone());
        let filters = Filters { kind: keyed.0, game: keyed.1.as_deref(), favourites: keyed.2 };
        self.visible = filtered(&media.items, filters);
        let active = keyed.1.as_deref().and_then(|id| id.parse::<GameId>().ok());
        let mut games = game_counts(&media.items, keyed.0, keyed.2);
        if let Some(id) = active.filter(|id| !games.iter().any(|(known, _)| known == id)) {
            games.push((id, 0));
        }
        if keyed != self.keyed {
            (self.limit, self.keyed) = (PAGE, keyed.clone());
        }
        self.page.set(cx, page_props());
        let size = self.visible.iter().map(|item| item.size_bytes).sum();
        let icons = cx.stores.customization.game_icons.clone();
        let facts = BarFacts {
            kind: keyed.0,
            favourites: keyed.2,
            game: active,
            games: &games,
            shown: hydrated.then_some((self.visible.len(), size)),
            folder: &folder,
            icons: &icons,
        };
        self.filters.dress(cx, facts);
        self.dress_error(cx, error.as_deref(), loading);
        let nothing_captured = keyed.0 == KindFilter::All && keyed.1.is_none() && !keyed.2;
        let shape = shape_of(hydrated, error.is_some(), self.visible.len(), nothing_captured);
        if changed.meets(dresses_body()) {
            self.dress_body(cx, shape, selected.clone());
        }
        self.dress_bar(cx, &selected);
        self.dress_viewer(cx);
    }

    // Handles viewer, scroll, key, filter, tile and selection bar events and tells whether it took the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Timer(id) = event {
            if let Some(at) = self.leaving.iter().position(|(timer, _)| timer == id) {
                let (_, bar) = self.leaving.remove(at);
                bar.remove(cx);
                return true;
            }
        }
        if let Some(out) = self.viewer.as_mut().and_then(|viewer| viewer.event(cx, event)) {
            self.viewer_out(cx, out);
            return true;
        }
        match event {
            Event::Frame(_) => {
                if self.watch.frame(cx, self.page.node) {
                    self.scan(cx);
                }
            }
            Event::Wheel { .. } | Event::Focus { keyboard: true, .. } => self.watch.wake(cx),
            Event::Sized { node, .. } if *node == self.page.node || *node == self.page.body => self.watch.wake(cx),
            Event::Key(key) if self.keys(cx, key) => return true,
            _ => {}
        }
        let everyone =
            matches!(event, Event::Focus { .. } | Event::Frame(_) | Event::Sized { .. } | Event::Image { .. });
        let mut took = false;
        if let Some(out) = self.filters.event(cx, event) {
            self.filtered(cx, out);
            took = true;
        }
        if (!took || everyone) && self.error.as_mut().is_some_and(|banner| banner.retry.event(cx, event).is_some()) {
            media_store::load(cx);
            took = true;
        }
        if let (true, Body::Empty(empty)) = (!took || everyone, &mut self.body) {
            took |= empty.event(cx, event);
        }
        if !took || everyone {
            let pressed = match &mut self.body {
                Body::Grid(grid) => grid.event(cx, event),
                _ => None,
            };
            if let Some(pressed) = pressed {
                self.pressed(cx, pressed);
                took = true;
            }
        }
        match self.bar.as_mut().filter(|_| !took || everyone).and_then(|bar| bar.event(cx, event)) {
            Some(BarOut::Copy) => {
                let chosen = self.chosen(cx);
                media_store::copy(cx, chosen);
            }
            Some(BarOut::Favourite) => {
                let chosen = self.chosen(cx);
                let on = !self.all_favourite(&chosen);
                media_store::favour(cx, chosen, on);
            }
            Some(BarOut::Clear) => media_store::edit(cx, |media| media.selected.clear()),
            None => return took,
        }
        true
    }

    // Takes the page, its viewer, bars, body and filters off the screen.
    pub fn remove(mut self, cx: &mut Cx) {
        self.watch.stop(cx);
        if let Some(viewer) = self.viewer.take() {
            viewer.remove(cx);
        }
        for bar in self.bar.take().into_iter().chain(self.leaving.drain(..).map(|(_, bar)| bar)) {
            bar.remove(cx);
        }
        std::mem::replace(&mut self.body, Body::Nothing).remove(cx);
        self.filters.remove(cx);
        self.page.remove(cx);
    }

    // Applies a filter change, unpicking a game chip pressed again, or opens the capture folder.
    fn filtered(&mut self, cx: &mut Cx, out: FilterOut) {
        match out {
            FilterOut::Kind(kind) => media_store::edit(cx, |media| media.set_kind(kind)),
            FilterOut::Favourites => media_store::edit(cx, |media| media.set_favourites(!media.favourites)),
            FilterOut::Game(id) => media_store::edit(cx, |media| {
                let picked = (media.game.as_deref() != Some(id.as_str())).then(|| id.as_str().to_string());
                media.set_game(picked);
            }),
            FilterOut::Folder => open_capture_folder(cx),
        }
    }

    // Returns the paths of the shown captures that are selected.
    fn chosen(&self, cx: &Cx) -> Vec<String> {
        let selected = &cx.stores.media.selected;
        self.visible.iter().filter(|item| selected.contains(&item.path)).map(|item| item.path.clone()).collect()
    }

    // Tells whether every chosen capture is already a favourite.
    fn all_favourite(&self, chosen: &[String]) -> bool {
        self.visible.iter().filter(|item| chosen.contains(&item.path)).all(|item| item.favourite)
    }

    // Selects every capture the filters let through.
    fn select_all(&mut self, cx: &mut Cx) {
        let paths: Vec<String> = self.visible.iter().map(|item| item.path.clone()).collect();
        media_store::edit(cx, |media| media.select_many(&paths));
    }

    // Shows, updates or removes the error banner to match the read error.
    fn dress_error(&mut self, cx: &mut Cx, error: Option<&str>, loading: bool) {
        if let Some(banner) = self.error.take_if(|_| error.is_none()) {
            drop_node(cx, banner.node);
        }
        if error.is_some() && self.error.is_none() {
            self.error = ErrorBanner::plant(cx, self.page.body);
        }
        if let (Some(error), Some(banner)) = (error, self.error.as_mut()) {
            banner.dress(cx, error, loading);
        }
    }

    // Plants a new body when its shape or filters change, then fills the empty box or the grid.
    fn dress_body(&mut self, cx: &mut Cx, shape: Shape, selected: HashSet<String>) {
        let fresh = match (&self.body, shape) {
            (Body::Loading(_), Shape::Loading) | (Body::Nothing, Shape::Nothing) => false,
            (Body::Empty(_), Shape::Empty { .. }) => false,
            (Body::Grid(grid), Shape::Grid) => grid.key != self.keyed,
            _ => true,
        };
        if fresh {
            let faded = matches!(self.body, Body::Grid(_));
            std::mem::replace(&mut self.body, Body::Nothing).remove(cx);
            let parent = self.page.body;
            self.body = match shape {
                Shape::Loading => plant_loading(cx, parent).map_or(Body::Nothing, Body::Loading),
                Shape::Nothing => Body::Nothing,
                Shape::Empty { .. } => Body::Empty(EmptyBox::plant(cx, parent)),
                Shape::Grid => Body::Grid(Grid::plant(cx, parent, self.keyed.clone(), faded)),
            };
        }
        match (&mut self.body, shape) {
            (Body::Empty(empty), Shape::Empty { nothing_captured }) => empty.dress(cx, nothing_captured),
            (Body::Grid(grid), _) => {
                let groups = group_by_day(self.visible.iter().take(self.limit), |item| item.taken_at);
                let shown = Shown {
                    groups: groups.into_iter().map(|group| (group.key, group.date, group.items)).collect(),
                    days: day_paths(&self.visible),
                    selected,
                    icons: cx.stores.customization.game_icons.clone(),
                };
                grid.sync(cx, &shown);
                self.watch.wake(cx);
            }
            _ => {}
        }
    }

    // Shows, updates or slides out the selection bar, clearing the selection after a delete went through.
    fn dress_bar(&mut self, cx: &mut Cx, selected: &HashSet<String>) {
        let mut chosen: Vec<String> =
            self.visible.iter().filter(|item| selected.contains(&item.path)).map(|item| item.path.clone()).collect();
        if self.bar.as_mut().and_then(|bar| bar.delete.settled(cx)).is_some_and(|deleted| deleted > 0) {
            media_store::edit(cx, |media| media.selected.clear());
            chosen.clear();
        }
        let all_favourite = self.all_favourite(&chosen);
        match (!chosen.is_empty(), self.bar.take()) {
            (true, Some(mut bar)) => {
                bar.dress(cx, &chosen, all_favourite);
                self.bar = Some(bar);
            }
            (true, None) => self.bar = SelectionBar::plant(cx, self.parent, &chosen, all_favourite),
            (false, Some(mut bar)) => {
                let timer = bar.leave(cx);
                self.leaving.push((timer, bar));
            }
            (false, None) => {}
        }
    }

    // Keeps the open viewer on its capture, or the one now at its place, and closes it when none is left.
    fn dress_viewer(&mut self, cx: &mut Cx) {
        let Some(viewing) = self.viewing.clone() else {
            return;
        };
        let (path, viewed) = fallback(&self.visible, &viewing, self.viewed);
        self.viewed = viewed;
        match path {
            Some(path) => self.show(cx, path),
            None => self.close_viewer(cx),
        }
    }

    // Opens the viewer on a capture or moves the open viewer to it.
    fn show(&mut self, cx: &mut Cx, path: String) {
        if let Some(at) = self.visible.iter().position(|item| item.path == path) {
            self.viewed = at;
        }
        let out = match self.viewer.as_mut() {
            Some(viewer) => viewer.set(cx, &self.visible, &path),
            None => {
                self.viewer = MediaViewer::open(cx, false, &self.visible, &path);
                None
            }
        };
        self.viewing = Some(path);
        if let Some(out) = out {
            self.viewer_out(cx, out);
        }
    }

    // Acts on what the viewer asked for, showing another capture or closing it.
    fn viewer_out(&mut self, cx: &mut Cx, out: ViewerOut) {
        match out {
            ViewerOut::Path(path) => self.show(cx, path),
            ViewerOut::Close | ViewerOut::Delete(_) => self.close_viewer(cx),
        }
    }

    // Closes the viewer and forgets which capture was viewed.
    fn close_viewer(&mut self, cx: &mut Cx) {
        self.viewing = None;
        if let Some(viewer) = self.viewer.take() {
            viewer.remove(cx);
        }
    }

    // Acts on a tile or day press, toggling while selecting and otherwise opening, copying or favouring.
    fn pressed(&mut self, cx: &mut Cx, pressed: Pressed) {
        let selecting = !cx.stores.media.selected.is_empty();
        match pressed {
            Pressed::Tile(path, TileOut::Open(range) | TileOut::Tick(range)) if selecting => {
                self.toggle(cx, path, range)
            }
            Pressed::Tile(path, TileOut::Tick(range)) => self.toggle(cx, path, range),
            Pressed::Tile(path, TileOut::Open(_)) => self.show(cx, path),
            Pressed::Tile(path, TileOut::Copy) => media_store::copy(cx, vec![path]),
            Pressed::Tile(path, TileOut::Favourite) => {
                let on = !self.visible.iter().any(|item| item.path == path && item.favourite);
                media_store::favour(cx, vec![path], on);
            }
            Pressed::Tile(_, TileOut::Delete) => {}
            Pressed::Day(key) => {
                let paths = day_paths(&self.visible).remove(&key).unwrap_or_default();
                media_store::edit(cx, |media| media.select_many(&paths));
            }
        }
    }

    // Toggles a capture's selection, or selects the run from the last one when Shift was held.
    fn toggle(&mut self, cx: &mut Cx, path: String, range: bool) {
        let from = self.anchor.replace(path.clone()).filter(|from| range && *from != path);
        match from.and_then(|from| run_between(&self.visible, &from, &path)) {
            Some(run) => media_store::edit(cx, |media| media.select_many(&run)),
            None => media_store::edit(cx, |media| media.toggle_selected(&path)),
        }
    }

    // Clears the selection on Escape or selects all on Ctrl+A, only while no viewer or dialog is open.
    fn keys(&mut self, cx: &mut Cx, key: &Key) -> bool {
        let idle = self.viewer.is_none() && cx.stores.modal.modal.is_none();
        if !key.down || !idle {
            return false;
        }
        if key.vk == VK_ESCAPE && !cx.stores.media.selected.is_empty() {
            media_store::edit(cx, |media| media.selected.clear());
            return true;
        }
        let select_all = key.vk == A_KEY && key.mods.ctrl && !key.mods.alt && !key.mods.shift;
        if select_all {
            self.select_all(cx);
        }
        select_all
    }

    // Reveals tiles near the viewport and shows 96 more captures when the end of the grid comes near.
    fn scan(&mut self, cx: &mut Cx) {
        let Some(view) = cx.scene().and_then(|scene| scene.bounds(self.page.node)) else {
            return;
        };
        let Body::Grid(grid) = &mut self.body else {
            return;
        };
        for tile in grid.tiles() {
            tile.reveal(cx, view);
        }
        let end = cx.scene().and_then(|scene| scene.bounds(grid.node));
        let near_end = end.is_some_and(|at| at.y + at.h <= view.y + view.h + NEAR_MORE);
        if near_end && self.visible.len() > self.limit {
            self.limit += PAGE;
            self.update(cx, Changed::MEDIA);
        }
    }
}

// ------------ Tests ------------
// Which body the page shows, when opening it lists the captures, and a day's heading.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_the_page_lists_the_captures_only_before_the_first_list_or_after_a_failed_one() {
        let mut media = MediaStore::default();
        assert!(lists_on_entry(&media));
        media.loading = true;
        assert!(!lists_on_entry(&media), "a list is on its way");
        (media.loading, media.hydrated) = (false, true);
        assert!(!lists_on_entry(&media));
        media.error = Some("Could not read the folder.".to_string());
        assert!(lists_on_entry(&media));
    }

    #[test]
    fn the_page_loads_then_shows_the_grid_the_empty_box_or_only_the_error() {
        assert_eq!(shape_of(false, true, 3, true), Shape::Loading);
        assert_eq!(shape_of(true, true, 0, true), Shape::Nothing);
        assert_eq!(shape_of(true, false, 0, false), Shape::Empty { nothing_captured: false });
        assert_eq!(shape_of(true, true, 2, true), Shape::Grid);
    }

    #[test]
    fn the_last_two_days_are_named_and_older_ones_dated() {
        let today = NaiveDate::from_ymd_opt(2026, 11, 16).unwrap();
        assert_eq!(day_heading(today, today), t("common.today"));
        assert_eq!(day_heading(today, today.pred_opt().unwrap()), t("gallery.yesterday"));
        let older = NaiveDate::from_ymd_opt(2026, 11, 14).unwrap();
        assert_eq!(day_heading(today, older), fmt_day_heading(today, older));
    }
}
