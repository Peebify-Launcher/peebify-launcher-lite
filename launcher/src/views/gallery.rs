// ------------ Gallery ------------
// The Gallery page with its capture tiles, filter bar and bulk actions, what it shares with the overlay's
// Captures tab, and the full-size capture viewer with its clip player.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use chrono::NaiveDate;
use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Key, LayerId, PlayerId, Role, TrapId, VideoId};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{self, Fit, ImageLook, Source};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{
    Align, Border, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow,
    Sides, Style,
};
use peebify_ui::path::PathLook;
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Motion;
use peebify_ui::text::{Font, LineHeight, TextLook};
use peebify_ui::thread::Ui;
use peebify_ui::video::{VideoError, VideoLook, VideoState};
use peebify_ui::{focus, frame, player, scroll, video, window, Color, Rect};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DELETE, VK_ESCAPE, VK_LEFT, VK_RIGHT};

use crate::backend::system::fs_util::ui_may_open;
use crate::views::actions::{fmt_day_heading, group_by_day, today};
use crate::views::app::{Cx, Screens};
use crate::views::assets::{
    css, fade, icon_fallback, icon_src_for, tween, X, ARROW_LEFT, CHECK, CHEVRON_LEFT, CHEVRON_RIGHT, COPY, FADE_MS,
    FILM, FOLDER_OPEN, HOVER_MS, IMAGE, IMAGES, LOADER_2, PAUSE, PLAY, REFRESH_CW, SCISSORS, SETTINGS, STAR, TRASH_2,
    VOLUME_2, VOLUME_X,
};
use crate::views::data::{game, game_meta, GameId, SettingsCategory};
use crate::views::ipc::{open_capture_folder, reveal_capture, trim_clip, CaptureDone, MediaItem, MediaKind, MediaSlice};
use crate::views::menus::{Hint, HintProps, IconButton, IconButtonProps, IconLook, Placement};
use crate::views::store::{self, Changed, Confirm, KindFilter, MediaStore, View};
use crate::views::text::{fmt_bytes, fmt_date_time, fmt_duration, t, tv, Arg};
use crate::views::widgets::{
    activated, flow, glyph, ink_to, label, lit, pad, plain_text, plant_icon, plate, pressable, pulse, ActionButton,
    ButtonProps, GlassPage, Icon, Ink, PageProps, SegmentProps, SegmentedControl, Size, Slider, SliderOut, SliderProps,
    Variant,
};
use crate::views::{
    black, layout, sans, white, Recipe, CLEAR, DANGER, DANGER_SOFT, JOB_ICON, ON_ACCENT, RADIUS_KEY, RADIUS_SMALL,
    RADIUS_TILE, RADIUS_UI, RED, SHADOW_2XL, Z_VIEWER,
};

// ------------ Gallery Page ------------
// The Gallery page with its capture tiles, the filter bar and the bulk actions on selected captures, and what
// the gallery and the overlay's Captures tab share: the filter rules, the tiles and the favourite button.

// ------------ Gallery Page ------------
// The Gallery page with its capture tiles and the bar for bulk actions on selected captures.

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
    let look = label(text, super::sans(size, 400), color);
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
    Content::Text(TextLook { tabular: true, ..label(text, super::sans(size, weight), color) })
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
        let look = TextLook { wrap: Some(10_000.0), ..label(error, super::sans(12.5, 400), DANGER_SOFT) };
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
                store::reload_config(cx);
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
        store::set_settings_cat(cx.stores, SettingsCategory::Overlay);
        store::set_view(cx, View::Settings);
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
    let look = super::glass(Recipe::Panel);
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
        scene.set_content(self.heading, Content::Text(label(&heading, super::sans(14.0, 500), white(1.0))));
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
            scene.set_content(words, Content::Text(label(&text, super::sans(12.5, 500), DAY_INK.drawn(false))));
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

// Returns the page frame's title, saying under it when only the newest captures are listed.
fn page_props(truncated: bool) -> PageProps {
    PageProps { title: t("common.gallery"), subtitle: truncated.then(|| t("gallery.truncated")) }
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
        let page = GlassPage::plant(cx, parent, page_props(cx.stores.media.truncated));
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
            store::load(cx);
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
        let (selected, folder, truncated) = (media.selected.clone(), media.folder.clone(), media.truncated);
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
        self.page.set(cx, page_props(truncated));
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
            store::load(cx);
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
                store::copy(cx, chosen);
            }
            Some(BarOut::Favourite) => {
                let chosen = self.chosen(cx);
                let on = !self.all_favourite(&chosen);
                store::favour(cx, chosen, on);
            }
            Some(BarOut::Clear) => store::edit_media(cx, |media| media.selected.clear()),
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
            FilterOut::Kind(kind) => store::edit_media(cx, |media| media.set_kind(kind)),
            FilterOut::Favourites => store::edit_media(cx, |media| media.set_favourites(!media.favourites)),
            FilterOut::Game(id) => store::edit_media(cx, |media| {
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
        store::edit_media(cx, |media| media.select_many(&paths));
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
            store::edit_media(cx, |media| media.selected.clear());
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
            Pressed::Tile(path, TileOut::Copy) => store::copy(cx, vec![path]),
            Pressed::Tile(path, TileOut::Favourite) => {
                let on = !self.visible.iter().any(|item| item.path == path && item.favourite);
                store::favour(cx, vec![path], on);
            }
            Pressed::Tile(_, TileOut::Delete) => {}
            Pressed::Day(key) => {
                let paths = day_paths(&self.visible).remove(&key).unwrap_or_default();
                store::edit_media(cx, |media| media.select_many(&paths));
            }
        }
    }

    // Toggles a capture's selection, or selects the run from the last one when Shift was held.
    fn toggle(&mut self, cx: &mut Cx, path: String, range: bool) {
        let from = self.anchor.replace(path.clone()).filter(|from| range && *from != path);
        match from.and_then(|from| run_between(&self.visible, &from, &path)) {
            Some(run) => store::edit_media(cx, |media| media.select_many(&run)),
            None => store::edit_media(cx, |media| media.toggle_selected(&path)),
        }
    }

    // Clears the selection on Escape or selects all on Ctrl+A, only while no viewer or dialog is open.
    fn keys(&mut self, cx: &mut Cx, key: &Key) -> bool {
        let idle = self.viewer.is_none() && cx.stores.modal.modal.is_none();
        if !key.down || !idle {
            return false;
        }
        if key.vk == VK_ESCAPE && !cx.stores.media.selected.is_empty() {
            store::edit_media(cx, |media| media.selected.clear());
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

// ------------ Selection Bar ------------
// The floating bar at the bottom of the gallery while captures are selected: how many, Copy, Favourite (or
// Unfavourite when every one already is), Delete and Clear. It rises and fades in, and sinks and fades out.

enum BarOut {
    Copy,
    Favourite,
    Clear,
}

struct SelectionBar {
    node: NodeId,
    glass: NodeId,
    count: NodeId,
    copy: ActionButton,
    favourite: ActionButton,
    delete: DeleteButton,
    clear: IconButton,
}

// Returns the shadowed panel glass of the selection bar.
fn bar_glass() -> Content {
    let look = super::glass(Recipe::Panel);
    Content::Glass(GlassLook { radius: Corners::all(RADIUS_UI), shadows: vec![SHADOW_2XL], ..look })
}

// Animates the bar rising and fading in, or sinking and fading out.
fn slide(scene: &mut Scene, node: NodeId, shown: bool) {
    let (opacity, y) = if shown { (1.0, 0.0) } else { (0.0, BAR_DROP) };
    scene.animate(node, &[(Property::Opacity, opacity)], tween(Property::Opacity, BAR_MS));
    scene.animate(node, &[(Property::OffsetY, y)], tween(Property::OffsetY, BAR_MS));
}

// Builds the props of a small selection bar button with a label and icon.
fn small(label: String, shape: &'static [&'static str]) -> ButtonProps {
    ButtonProps { size: Size::Sm, ..labelled(label, shape) }
}

impl SelectionBar {
    // Plants the selection bar with its count, Copy, Favourite, Delete and Clear, and slides it in.
    fn plant(cx: &mut Cx, parent: NodeId, chosen: &[String], all_favourite: bool) -> Option<SelectionBar> {
        let look = bar_glass();
        let scene = cx.scene()?;
        let inset = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(22.0), left: Dim::Px(0.0) };
        let style =
            Style { direction: Direction::Row, justify: Align::Center, padding: pad(24.0, 0.0), ..absolute(inset) };
        let node = group(scene, parent, style);
        let glass = scene.add(node, look);
        let padding = Edges { top: 8.0, right: 8.0, bottom: 8.0, left: 16.0 };
        scene.set_style(glass, Style { wrap: true, padding, max: (Dim::Pct(100.0), Dim::Auto), ..row(6.0) });
        scene.set_input(glass, Input { hit: Hit::Box, ..Input::default() });
        let margin = Edges { right: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
        let count = put(scene, glass, plain_text(), Style { margin, ..flow() });
        scene.set(node, Property::Opacity, 0.0);
        scene.set(node, Property::OffsetY, BAR_DROP);
        slide(scene, node, true);
        let copy = ActionButton::plant(cx, glass, ButtonProps::default());
        let favourite = ActionButton::plant(cx, glass, ButtonProps::default());
        let delete = DeleteButton::plant(cx, glass, chosen.to_vec());
        if let Some(scene) = cx.scene() {
            let margin = Edges { left: Dim::Px(4.0), right: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
            let size = (Dim::Px(1.0), Dim::Px(22.0));
            put(scene, glass, Content::Box(plate(white(0.1), None, 0.0)), Style { size, margin, ..flow() });
        }
        let clear = IconButton::plant(cx, glass, clear_props());
        let mut bar = SelectionBar { node, glass, count, copy, favourite, delete, clear };
        bar.dress(cx, chosen, all_favourite);
        Some(bar)
    }

    // Updates the bar's count, its Favourite or Unfavourite label and the paths Delete acts on.
    fn dress(&mut self, cx: &mut Cx, chosen: &[String], all_favourite: bool) {
        let look = bar_glass();
        let count = tv("gallery.selection.selected", &[("count", Arg::Number(chosen.len() as f64))]);
        if let Some(scene) = cx.scene() {
            scene.set_content(self.glass, look);
            scene.set_content(self.count, tabular(&count, 14.0, 500, white(1.0)));
        }
        self.copy.set(cx, small(t("gallery.copy"), COPY));
        let favourite = if all_favourite { t("gallery.unfavourite") } else { t("gallery.favourite") };
        self.favourite.set(cx, small(favourite, STAR));
        self.delete.set(cx, chosen.to_vec());
        self.clear.set(cx, clear_props());
    }

    // Tells whether Copy, Favourite or Clear was pressed, leaving Delete to handle its own press.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<BarOut> {
        if self.delete.event(cx, event) {
            return None;
        }
        if self.clear.event(cx, event).is_some() {
            return Some(BarOut::Clear);
        }
        if self.copy.event(cx, event).is_some() {
            return Some(BarOut::Copy);
        }
        self.favourite.event(cx, event).map(|()| BarOut::Favourite)
    }

    // Slides the bar out, stops it taking presses and returns the timer that ends its exit.
    fn leave(&mut self, cx: &mut Cx) -> u32 {
        if let Some(scene) = cx.scene() {
            slide(scene, self.node, false);
            scene.set_input(self.node, Input { hit: Hit::None, ..Input::default() });
        }
        cx.timer(Duration::from_millis(u64::from(BAR_MS)))
    }

    // Removes the selection bar and its buttons from the page.
    fn remove(self, cx: &mut Cx) {
        self.delete.remove(cx);
        self.clear.remove(cx);
        drop_node(cx, self.node);
    }
}

// ------------ Gallery Filter Bar ------------
// The row under the Gallery's header, wrapping when narrow: the kind switch, the Favourites chip, a chip for each game
// with captures, and pushed right how many captures the filters show with their size, and Open folder.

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
fn bar_row(gap: (f32, f32)) -> Style {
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
        let style = Style { size: (Dim::Auto, Dim::Px(34.0)), padding, shrink: 0.0, ..bar_row((7.0, 0.0)) };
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
        let look = TextLook { tabular: true, ..label(words, super::sans(13.0, 500), ink.drawn(self.hovered)) };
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
        let node = cx
            .scene()
            .map_or(parent, |scene| group(scene, parent, Style { wrap: true, margin, ..bar_row((10.0, 8.0)) }));
        let kinds = SegmentedControl::plant(cx, node, kind_props(KindFilter::All));
        let star = Content::Path(star_look(false, white(1.0)));
        let favourites = FilterChip::plant(cx, node, star, 14.0, 10.0);
        let (divider, right, count) = match cx.scene() {
            Some(scene) => {
                let divider = put(scene, node, Content::Box(plate(white(0.1), None, 0.0)), divider_style(false));
                let pushed = Edges { left: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
                let right = group(scene, node, Style { margin: pushed, ..bar_row((10.0, 0.0)) });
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
            let look = TextLook { tabular: true, ..label(&words, super::sans(11.5, 500), white(0.55)) };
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

// ------------ Gallery Helpers ------------
// What the gallery and the overlay's Captures tab share: the filter rules, capture tiles and their pictures,
// the favourite button, a watch on a scrolling viewport, a value that clears itself, and the clip player.

const CLIP_STILL_MS: u32 = 500;
const NEAR_TILE: f32 = 200.0;
const FAR_VIEWPORTS: f32 = 2.0;
const ZOOM: f32 = 1.03;
const ZOOM_MS: u32 = 300;
const ZOOM_INSET: f32 = (1.0 - ZOOM) * 50.0;
const QUIET_FRAMES: u8 = 2;
const CHIP: Color = Color { r: 10, g: 10, b: 14, a: 0.72 };
const CHIP_HOVER: Color = Color { r: 40, g: 40, b: 48, a: 0.9 };
const LENGTH_CHIP: Color = Color { r: 10, g: 10, b: 14, a: 0.78 };

// Returns a layout that fills its parent edge to edge.
fn filled() -> Style {
    absolute(Edges::all(Dim::Px(0.0)))
}

// Adds a node with its content and style in one step.
pub(super) fn put(scene: &mut Scene, parent: NodeId, content: Content, style: Style) -> NodeId {
    let node = scene.add(parent, content);
    scene.set_style(node, style);
    node
}

// Adds an empty group with the given style under the parent and returns it.
pub(super) fn group(scene: &mut Scene, parent: NodeId, style: Style) -> NodeId {
    put(scene, parent, Content::Group, style)
}

// Adds an empty text node under the parent and returns it.
pub(super) fn text_node(scene: &mut Scene, parent: NodeId) -> NodeId {
    put(scene, parent, plain_text(), flow())
}

// Removes a node from the page, doing nothing when the window has no scene.
pub(super) fn drop_node(cx: &mut Cx, node: NodeId) {
    if let Some(scene) = cx.scene() {
        scene.remove(node);
    }
}

// Shows or hides a style by switching its display on or off.
pub(super) fn displayed(style: Style, on: bool) -> Style {
    Style { display: if on { Display::Flex } else { Display::None }, ..style }
}

// ------------ Tile Pictures ------------
// A tile shows the backend's thumbnail, else the screenshot or, for a clip, a still from half a second in.
// The page preload warms pictures by these same rules, so keep the two in step.

#[derive(Clone, Debug, PartialEq)]
enum Pick {
    File(PathBuf),
    Still(PathBuf),
}

// Picks the thumbnail, the screenshot or a clip's still for a tile, or nothing it may not open.
fn tile_pick(item: &MediaItem, may_open: impl Fn(&Path) -> bool) -> Option<Pick> {
    if let Some(thumb) = item.thumb_path.as_deref() {
        let thumb = PathBuf::from(thumb);
        return may_open(&thumb).then_some(Pick::File(thumb));
    }
    let path = PathBuf::from(&item.path);
    if !may_open(&path) {
        return None;
    }
    Some(if item.kind == MediaKind::Clip { Pick::Still(path) } else { Pick::File(path) })
}

// Turns a picked picture into an image source, asking for a clip's still half a second in.
fn tile_source(ui: &mut Ui, pick: &Pick) -> Source {
    match pick {
        Pick::File(path) => Source::File(path.clone()),
        Pick::Still(path) => video::still(ui, path, CLIP_STILL_MS),
    }
}

// Returns the picture a capture's tile shows, or nothing when it has none it may open.
pub fn tile_picture(ui: &mut Ui, item: &MediaItem) -> Option<Source> {
    tile_pick(item, ui_may_open).map(|pick| tile_source(ui, &pick))
}

// Returns the cover-fit thumbnail look of a tile's picture.
fn tile_picture_look(source: Source) -> ImageLook {
    ImageLook { fit: Fit::Cover, thumb: true, ..ImageLook::of(source) }
}

// Tells whether a tile lies within the margin of the viewport's top or bottom edge.
pub(super) fn near(tile: Rect, view: Rect, margin: f32) -> bool {
    tile.y + tile.h >= view.y - margin && tile.y <= view.y + view.h + margin
}

// ------------ Tile Art ------------
// A tile's picture layer, planted once the tile nears the viewport or at once when already decoded, and dropped again
// once the tile is more than two viewports away. The hover zoom is a second picture decoded at the zoomed size.

pub struct TileArt {
    pub node: NodeId,
    kind: MediaKind,
    pick: Option<Pick>,
    picture: Option<NodeId>,
    mark: Option<NodeId>,
    zoomed: Option<NodeId>,
}

impl TileArt {
    // Plants a tile's picture layer, showing a decoded picture at once, else a mark for a clip or no picture.
    pub fn plant(cx: &mut Cx, parent: NodeId, item: &MediaItem) -> TileArt {
        let pick = tile_pick(item, ui_may_open);
        let scale = window::scale(cx.ui, cx.window);
        let warm = pick.as_ref().map(|pick| tile_source(cx.ui, pick)).filter(|source| {
            image::ready(&tile_picture_look(source.clone()), scale)
        });
        let mut art = TileArt { node: parent, kind: item.kind, pick, picture: None, mark: None, zoomed: None };
        let Some(scene) = cx.scene() else {
            return art;
        };
        art.node = put(scene, parent, Content::Group, filled());
        scene.set_input(art.node, Input { hit: Hit::None, ..Input::default() });
        match warm {
            Some(source) => art.show(scene, source),
            None if !matches!(art.pick, Some(Pick::File(_))) => art.mark(scene),
            None => {}
        }
        art
    }

    // Shows the given picture in place of the mark.
    fn show(&mut self, scene: &mut Scene, source: Source) {
        if let Some(mark) = self.mark.take() {
            scene.remove(mark);
        }
        let picture = scene.add(self.node, Content::Image(tile_picture_look(source)));
        scene.set_style(picture, filled());
        scene.set_input(picture, Input { hit: Hit::None, ..Input::default() });
        self.picture = Some(picture);
    }

    // Zooms the picture in on hover and back out after, planting the zoom layer the first time.
    fn zoom(&mut self, scene: &mut Scene, lit: bool) {
        let (Some(_), Some(Pick::File(path))) = (self.picture, &self.pick) else {
            return;
        };
        let node = match self.zoomed {
            Some(node) => node,
            None if lit => {
                let look = ImageLook { fit: Fit::Cover, thumb: true, ..ImageLook::of(Source::File(path.clone())) };
                let node = put(scene, self.node, Content::Image(look), absolute(Edges::all(Dim::Pct(ZOOM_INSET))));
                scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
                scene.set(node, Property::Scale, 1.0 / ZOOM);
                self.zoomed = Some(node);
                node
            }
            None => return,
        };
        if lit {
            scene.set(node, Property::Opacity, 1.0);
            scene.animate(node, &[(Property::Scale, 1.0)], css(ZOOM_MS));
        } else {
            scene.animate(node, &[(Property::Scale, 1.0 / ZOOM)], css(ZOOM_MS));
            let after = Duration::from_millis(u64::from(ZOOM_MS));
            scene.animate_after(node, &[(Property::Opacity, 0.0)], Motion::Instant, after);
        }
    }

    // Shows the picture once the tile comes near the viewport, drops it once far away, and tells whether it showed it.
    pub fn reveal(&mut self, cx: &mut Cx, view: Rect) -> bool {
        let Some(pick) = self.pick.clone() else {
            return false;
        };
        let bounds = cx.scene().and_then(|scene| scene.bounds(self.node));
        if self.picture.is_some() {
            if bounds.is_some_and(|tile| !near(tile, view, view.h * FAR_VIEWPORTS)) {
                self.forget(cx);
            }
            return false;
        }
        let close = bounds.is_some_and(|tile| near(tile, view, NEAR_TILE));
        if !close {
            return false;
        }
        let source = tile_source(cx.ui, &pick);
        let Some(scene) = cx.scene() else {
            return false;
        };
        self.show(scene, source);
        true
    }

    // Removes the picture and its zoom layer, so their decoded pixels can be let go until the tile comes back.
    fn forget(&mut self, cx: &mut Cx) {
        let gone = [self.picture.take(), self.zoomed.take()];
        if let Some(scene) = cx.scene() {
            for node in gone.into_iter().flatten() {
                scene.remove(node);
            }
        }
    }

    // Swaps a picture that failed to load for the kind's mark and tells whether it handled the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Event::Image { node, ok: false } = event else {
            return false;
        };
        if self.picture != Some(*node) && self.zoomed != Some(*node) {
            return false;
        }
        self.pick = None;
        let gone = [self.picture.take(), self.zoomed.take()];
        if let Some(scene) = cx.scene() {
            for node in gone.into_iter().flatten() {
                scene.remove(node);
            }
            self.mark(scene);
        }
        true
    }

    // Shows the film or picture mark in the middle of the tile, once.
    fn mark(&mut self, scene: &mut Scene) {
        if self.mark.is_some() {
            return;
        }
        let holder = group(scene, self.node, Style { align: Align::Center, justify: Align::Center, ..filled() });
        scene.set_input(holder, Input { hit: Hit::None, ..Input::default() });
        let shape = if self.kind == MediaKind::Clip { FILM } else { IMAGE };
        plant_icon(scene, holder, Icon { shape, size: 26.0, spin: false }, white(0.25));
        self.mark = Some(holder);
    }
}

// ------------ Capture Rules ------------
// Which captures the filters let through, each game's chip count, each day's paths and the Shift-click run.
// Day paths cover every filtered capture, not just the shown page, so Select day takes the whole day.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Filters<'a> {
    pub kind: KindFilter,
    pub game: Option<&'a str>,
    pub favourites: bool,
}

// Tells whether a capture passes the kind and favourites filters.
fn passes(item: &MediaItem, kind: KindFilter, favourites: bool) -> bool {
    let kind_ok = match kind {
        KindFilter::All => true,
        KindFilter::Screenshot => item.kind == MediaKind::Screenshot,
        KindFilter::Clip => item.kind == MediaKind::Clip,
    };
    kind_ok && (!favourites || item.favourite)
}

// Returns the captures the kind, game and favourites filters let through.
pub(super) fn filtered(items: &[MediaItem], filters: Filters) -> Vec<MediaItem> {
    let game_ok = |item: &MediaItem| filters.game.is_none_or(|game| item.game_id.as_deref() == Some(game));
    items.iter().filter(|item| passes(item, filters.kind, filters.favourites) && game_ok(item)).cloned().collect()
}

// Lists each game with captures in the usual order, with how many pass the kind and favourites filters.
pub(super) fn game_counts(items: &[MediaItem], kind: KindFilter, favourites: bool) -> Vec<(GameId, usize)> {
    let of = |id: GameId| items.iter().filter(move |item| item.game_id.as_deref() == Some(id.as_str()));
    GameId::ALL
        .into_iter()
        .filter(|id| of(*id).next().is_some())
        .map(|id| (id, of(id).filter(|item| passes(item, kind, favourites)).count()))
        .collect()
}

// Maps each day to the paths of all its filtered captures.
pub(super) fn day_paths(visible: &[MediaItem]) -> HashMap<String, Vec<String>> {
    let mut days: HashMap<String, Vec<String>> = HashMap::new();
    for group in group_by_day(visible.iter(), |item| item.taken_at) {
        days.entry(group.key).or_default().extend(group.items.iter().map(|item| item.path.clone()));
    }
    days
}

// Returns the paths between two captures in either order, or nothing when either is missing.
pub(super) fn run_between(visible: &[MediaItem], from: &str, to: &str) -> Option<Vec<String>> {
    let a = visible.iter().position(|item| item.path == from)?;
    let b = visible.iter().position(|item| item.path == to)?;
    Some(visible[a.min(b)..=a.max(b)].iter().map(|item| item.path.clone()).collect())
}

// Returns the capture a viewer should show, its own or the one now at its place, with its index.
pub fn fallback(visible: &[MediaItem], viewing: &str, viewed: usize) -> (Option<String>, usize) {
    if let Some(at) = visible.iter().position(|item| item.path == viewing) {
        return (Some(viewing.to_string()), at);
    }
    let at = viewed.min(visible.len().saturating_sub(1));
    (visible.get(at).map(|item| item.path.clone()), viewed)
}

// Makes a one-line text that ends in an ellipsis when it does not fit.
pub(super) fn one_line(text: &str, font: Font, color: Color) -> Content {
    Content::Text(TextLook { trim: Trim::Ellipsis, ..label(text, font, color) })
}

// Returns an absolutely placed style at the given insets.
pub fn absolute(inset: Edges<Dim>) -> Style {
    Style { position: Position::Absolute, inset, ..Style::default() }
}

// Returns an absolute layout pinned to the given sides, leaving the others automatic.
fn corner(top: Option<f32>, right: Option<f32>, bottom: Option<f32>, left: Option<f32>) -> Style {
    let at = |side: Option<f32>| side.map_or(Dim::Auto, Dim::Px);
    absolute(Edges { top: at(top), right: at(right), bottom: at(bottom), left: at(left) })
}

// ------------ Favourite Button ------------
// An icon button with a star, outlined until the capture is a favourite and filled after, named for what a press
// does.

// Returns the star's look, filled for a favourite and outlined otherwise.
pub(super) fn star_look(filled: bool, color: Color) -> PathLook {
    PathLook { fill: filled.then_some(Fill::Solid(color)), ..glyph(STAR, color) }
}

pub(super) struct FavButton {
    pub button: IconButton,
    star: NodeId,
    look: IconLook,
    on: Option<bool>,
}

impl FavButton {
    // Plants the favourite button with an outlined star of the given size.
    pub fn plant(cx: &mut Cx, parent: NodeId, look: IconLook, size: f32) -> FavButton {
        let button = IconButton::plant(cx, parent, IconButtonProps { look, ..IconButtonProps::default() });
        let star = match cx.scene() {
            Some(scene) => {
                let star = scene.add(button.node, Content::Path(star_look(false, look.ink.drawn(false))));
                scene.set_style(star, Style { size: (Dim::Px(size), Dim::Px(size)), shrink: 0.0, ..flow() });
                scene.set_input(star, Input { hit: Hit::None, ..Input::default() });
                scene.set(star, Property::Opacity, look.ink.opacity(false));
                star
            }
            None => button.node,
        };
        FavButton { button, star, look, on: None }
    }

    // Names the button for what a press does and fills or outlines its star.
    pub fn set(&mut self, cx: &mut Cx, on: bool) {
        let label = if on { t("gallery.removeFavourite") } else { t("gallery.addFavourite") };
        self.button.set(cx, IconButtonProps { label, look: self.look, ..IconButtonProps::default() });
        if self.on == Some(on) {
            return;
        }
        self.on = Some(on);
        if let Some(scene) = cx.scene() {
            scene.set_content(self.star, Content::Path(star_look(on, self.look.ink.drawn(false))));
        }
    }

    // Lights the star on hover and tells whether the button was pressed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let (Event::Hover { node, on }, Some(scene)) = (event, cx.scene()) {
            if *node == self.button.node {
                ink_to(scene, self.star, self.look.ink, *on);
            }
        }
        self.button.event(cx, event).is_some()
    }

    // Removes the favourite button from the page.
    pub fn remove(self, cx: &mut Cx) {
        self.button.remove(cx);
    }
}

// ------------ Capture Tile ------------
// One 16:9 capture with its picture, game icon, clip length and star, plus a tick box and buttons on hover.
// The overlay's has no tick box and adds Delete, red until pressed again. A game folder's has no Favourite or Delete.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileFacts {
    pub selecting: bool,
    pub selected: bool,
    pub favourite: bool,
    pub length: Option<f64>,
    pub deleting: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileOut {
    Open(bool),
    Tick(bool),
    Copy,
    Favourite,
    Delete,
}

pub struct MediaTile {
    pub path: String,
    hint: Hint,
    tile: NodeId,
    name: String,
    game: Option<GameId>,
    art: TileArt,
    icon: Option<(NodeId, Option<Source>)>,
    length: Option<NodeId>,
    star: NodeId,
    ring: NodeId,
    tick: NodeId,
    mark: NodeId,
    acts: NodeId,
    copy: IconButton,
    fav: FavButton,
    delete: Option<IconButton>,
    lit: bool,
    focused: bool,
    facts: Option<TileFacts>,
    told: Option<(String, Option<bool>)>,
}

// Returns the tile's frame look, with a brighter hairline on hover.
fn tile_look(hovered: bool) -> BoxLook {
    plate(white(0.05), Some((white(if hovered { 0.3 } else { 0.1 }), false)), RADIUS_UI)
}

// Returns the white ring drawn around a selected tile.
fn ring_look() -> BoxLook {
    let border = Border { width: 2.0, color: white(1.0), sides: Sides::all(), dashed: false };
    BoxLook { border: Some(border), radius: Corners::all(RADIUS_UI), ..BoxLook::default() }
}

// Gives the tick box's rest and hover looks, solid white once selected.
fn tick_looks(selected: bool) -> (BoxLook, BoxLook) {
    if selected {
        let look = plate(white(1.0), Some((white(1.0), false)), RADIUS_SMALL);
        (look.clone(), look)
    } else {
        let line = Some((white(0.18), false));
        (plate(CHIP, line, RADIUS_SMALL), plate(CHIP_HOVER, line, RADIUS_SMALL))
    }
}

// Returns the look of the tick box's check mark.
fn tick_mark() -> PathLook {
    PathLook { stroke: Some((3.0, ON_ACCENT)), ..glyph(CHECK, ON_ACCENT) }
}

// Returns the look of the game's icon in a tile's corner.
fn icon_look(source: Source) -> ImageLook {
    ImageLook { fit: Fit::Cover, radius: Corners::all(RADIUS_SMALL), ..ImageLook::of(source) }
}

// Returns the ringed, shadowed frame behind a tile's game icon.
fn icon_frame() -> BoxLook {
    let ring = Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 1.0, color: white(0.16), inset: false };
    let drop = Shadow { dx: 0.0, dy: 2.0, blur: 6.0, spread: 0.0, color: black(0.5), inset: false };
    BoxLook { radius: Corners::all(RADIUS_SMALL), shadows: vec![ring, drop], ..BoxLook::default() }
}

// Returns the look of the small buttons on a tile.
fn tile_button_look() -> IconLook {
    IconLook {
        side: 24.0,
        radius: RADIUS_SMALL,
        fill: CLEAR,
        hover_fill: white(0.12),
        ink: Ink::fixed(white(1.0)),
        ..IconLook::default()
    }
}

// Plants the dark chip that holds one of a tile's buttons.
fn chip_holder(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(CHIP, Some((white(0.18), false)), RADIUS_KEY)));
    scene.set_style(node, chip_style());
    node
}

// Returns the layout of the dark chip that holds one of a tile's buttons.
fn chip_style() -> Style {
    let size = (Dim::Px(26.0), Dim::Px(26.0));
    Style { size, padding: Edges::all(1.0), align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() }
}

// Returns the layout of the holder of the viewer's Favourite or Delete, hidden for a capture in a game's folder.
fn owned_style(shown: bool) -> Style {
    displayed(Style { align: Align::Center, shrink: 0.0, ..flow() }, shown)
}

// Builds the props of a tile's Copy button.
fn copy_props() -> IconButtonProps {
    let icon = Some(Icon { shape: COPY, size: 13.0, spin: false });
    IconButtonProps { label: t("gallery.copy"), icon, look: tile_button_look(), ..IconButtonProps::default() }
}

// Builds the props of a tile's Delete button, red and asking to confirm while armed.
fn delete_props(armed: bool) -> IconButtonProps {
    let label = if armed { t("overlay.viewer.deleteConfirm") } else { t("common.delete") };
    let ink = Ink::fixed(if armed { DANGER_SOFT } else { white(1.0) });
    let icon = Some(Icon { shape: TRASH_2, size: 13.0, spin: false });
    IconButtonProps { label, icon, look: IconLook { ink, ..tile_button_look() }, ..IconButtonProps::default() }
}

// Returns the layout of the tick box in the top left corner.
fn tick_style() -> Style {
    let size = (Dim::Px(22.0), Dim::Px(22.0));
    Style { size, align: Align::Center, justify: Align::Center, ..corner(Some(6.0), None, None, Some(6.0)) }
}

// Returns the layout of the button row in the top right corner.
fn acts_style() -> Style {
    Style { direction: Direction::Row, gap: (4.0, 0.0), ..corner(Some(6.0), Some(6.0), None, None) }
}

// Returns the layout of the favourite star in the top right corner.
fn star_style() -> Style {
    Style { size: (Dim::Px(15.0), Dim::Px(15.0)), ..corner(Some(8.0), Some(8.0), None, None) }
}

// Returns the check mark's layout, shown only when on.
fn mark_style(on: bool) -> Style {
    displayed(Style { size: (Dim::Px(13.0), Dim::Px(13.0)), ..flow() }, on)
}

impl MediaTile {
    // Plants a capture tile with its picture, icon, length, star, tick box and buttons, plus Delete if asked.
    pub fn plant(
        cx: &mut Cx,
        parent: NodeId,
        item: &MediaItem,
        icons: &HashMap<GameId, MediaSlice>,
        deletable: bool,
    ) -> Option<Self> {
        let game = item.game_id.as_deref().and_then(|id| id.parse::<GameId>().ok());
        let source = game.and_then(|id| icon_src_for(id, icons));
        let tip = Some(game_meta(item.game_id.as_deref()).name);
        let mut hint = Hint::plant(cx, parent, HintProps { tip, placement: Placement::Cursor, wrap: None });
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { direction: Direction::Column, align: Align::Stretch, ..flow() });
        let tile = scene.add(hint.node, Content::Box(tile_look(false)));
        scene.set_style(tile, Style { padding: Edges::all(1.0), ..flow() });
        scene.set_states(tile, lit(&tile_look(false), tile_look(true), None));
        hint.focus_with(tile);
        let frame = scene.add(tile, Content::Group);
        scene.set_style(frame, Style { size: (Dim::Pct(100.0), Dim::Auto), aspect: Some(16.0 / 9.0), ..flow() });
        let inner = put(scene, tile, Content::Group, absolute(Edges::all(Dim::Px(1.0))));
        scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
        scene.set_input(inner, Input { hit: Hit::None, ..Input::default() });
        let art = TileArt::plant(cx, inner, item);
        let scene = cx.scene()?;
        let icon = game.and(source).map(|source| {
            let style = Style { size: (Dim::Px(20.0), Dim::Px(20.0)), ..corner(None, None, Some(7.0), Some(7.0)) };
            let holder = put(scene, inner, Content::Box(icon_frame()), style);
            let icon = put(scene, holder, Content::Image(icon_look(source.clone())), filled());
            (icon, Some(source))
        });
        let length = (item.kind == MediaKind::Clip).then(|| {
            let place = corner(None, Some(7.0), Some(7.0), None);
            let row = Style { direction: Direction::Row, align: Align::Center, gap: (5.0, 0.0), ..place };
            let chip = put(
                scene,
                inner,
                Content::Box(plate(LENGTH_CHIP, None, RADIUS_SMALL)),
                Style { padding: pad(7.0, 4.0), ..row },
            );
            let play = PathLook { fill: Some(Fill::Solid(white(1.0))), stroke: None, ..glyph(PLAY, white(1.0)) };
            put(scene, chip, Content::Path(play), Style { size: (Dim::Px(9.0), Dim::Px(9.0)), shrink: 0.0, ..flow() });
            text_node(scene, chip)
        });
        let star = put(scene, inner, Content::Path(star_look(true, white(1.0))), displayed(star_style(), false));
        let ring = put(scene, tile, Content::Box(ring_look()), displayed(filled(), false));
        scene.set_input(ring, Input { hit: Hit::None, ..Input::default() });
        let tick = put(scene, tile, Content::Box(tick_looks(false).0), displayed(tick_style(), false));
        let mark = put(scene, tick, Content::Path(tick_mark()), mark_style(false));
        scene.set_input(mark, Input { hit: Hit::None, ..Input::default() });
        let acts = put(scene, tile, Content::Group, displayed(acts_style(), false));
        let (copy_at, fav_at) = (chip_holder(scene, acts), chip_holder(scene, acts));
        scene.set_style(fav_at, displayed(chip_style(), !item.read_only));
        let delete_at = (deletable && !item.read_only).then(|| chip_holder(scene, acts));
        let copy = IconButton::plant(cx, copy_at, copy_props());
        let fav = FavButton::plant(cx, fav_at, tile_button_look(), 13.0);
        let delete = delete_at.map(|at| IconButton::plant(cx, at, delete_props(false)));
        let (path, name) = (item.path.clone(), item.name.clone());
        let (lit, focused, facts, told) = (false, false, None, None);
        Some(MediaTile {
            path,
            hint,
            tile,
            name,
            game,
            art,
            icon,
            length,
            star,
            ring,
            tick,
            mark,
            acts,
            copy,
            fav,
            delete,
            lit,
            focused,
            facts,
            told,
        })
    }

    // Updates the tile's icon, names, selection ring, tick box, length and buttons for the given facts.
    pub fn shade(&mut self, cx: &mut Cx, facts: TileFacts, icons: &HashMap<GameId, MediaSlice>) {
        let wanted = self.game.and_then(|id| icon_src_for(id, icons));
        self.fav.set(cx, facts.favourite);
        if let (Some(delete), Some(armed)) = (self.delete.as_mut(), facts.deleting) {
            delete.set(cx, delete_props(armed));
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        if let (Some((icon, shown)), Some(source)) = (self.icon.as_mut(), wanted.clone()) {
            if *shown != wanted {
                *shown = wanted;
                scene.set_content(*icon, Content::Image(icon_look(source)));
            }
        }
        let words = if facts.selecting { "gallery.tile.select" } else { "gallery.tile.open" };
        let told = (tv(words, &[("name", Arg::Text(self.name.clone()))]), facts.selecting.then_some(facts.selected));
        if self.told.as_ref() != Some(&told) {
            scene.set_access(self.tile, Access { checked: told.1, ..Access::new(Role::Button, &told.0) });
            let select = tv("gallery.tile.select", &[("name", Arg::Text(self.name.clone()))]);
            scene.set_access(
                self.tick,
                Access { checked: Some(facts.selected), ..Access::new(Role::Checkbox, &select) },
            );
            self.told = Some(told);
        }
        if self.facts == Some(facts) {
            return;
        }
        let cursor = if facts.selecting { Cursor::Pointer } else { Cursor::ZoomIn };
        scene.set_input(self.tile, Input { cursor, ..pressable(Focus::Stop, false) });
        scene.set_style(self.ring, displayed(filled(), facts.selected));
        scene.set(self.art.node, Property::Opacity, if facts.selected { 0.7 } else { 1.0 });
        let (rest, hover) = tick_looks(facts.selected);
        scene.set_content(self.tick, Content::Box(rest.clone()));
        scene.set_states(self.tick, lit(&rest, hover, None));
        scene.set_input(self.tick, pressable(Focus::Stop, false));
        scene.set_style(self.mark, mark_style(facts.selected));
        if let Some(length) = self.length {
            let words = fmt_duration(facts.length);
            let look = TextLook { tabular: true, ..label(&words, sans(11.0, 600), white(1.0)) };
            scene.set_content(length, Content::Text(look));
            scene.set_style(length, displayed(flow(), !words.is_empty()));
        }
        self.facts = Some(facts);
        self.light(cx);
    }

    // Returns the chip's outer node, its tooltip holder.
    pub fn node(&self) -> NodeId {
        self.hint.node
    }

    // Shows the tile's picture once it nears the viewport, zooming it if the tile is hovered.
    pub fn reveal(&mut self, cx: &mut Cx, view: Rect) {
        if self.art.reveal(cx, view) && self.lit {
            self.light(cx);
        }
    }

    // Tells which part of the tile was pressed, with whether Shift was held, and tracks hover and focus.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<TileOut> {
        if self.hint.event(cx, event) {
            return None;
        }
        if self.copy.event(cx, event).is_some() {
            return Some(TileOut::Copy);
        }
        if self.fav.event(cx, event) {
            return Some(TileOut::Favourite);
        }
        if self.delete.as_mut().is_some_and(|delete| delete.event(cx, event).is_some()) {
            return Some(TileOut::Delete);
        }
        match event {
            Event::Hover { node, on } if *node == self.tile => {
                self.lit = *on;
                self.light(cx);
                return None;
            }
            Event::Focus { node, .. } => {
                let inside = [self.tile, self.tick, self.copy.node, self.fav.button.node];
                let deleting = self.delete.as_ref().map(|delete| delete.node);
                let focused = node.is_some_and(|node| inside.contains(&node) || deleting == Some(node));
                if focused != self.focused {
                    self.focused = focused;
                    self.light(cx);
                }
                return None;
            }
            Event::Image { node, ok: false } if self.icon.as_ref().is_some_and(|(icon, _)| icon == node) => {
                let fallback = self.game.and_then(icon_fallback);
                if let (Some((icon, shown)), Some(scene)) = (self.icon.as_mut(), cx.scene()) {
                    if *shown != fallback {
                        if let Some(source) = fallback.clone() {
                            scene.set_content(*icon, Content::Image(icon_look(source)));
                        }
                        *shown = fallback;
                    }
                }
                return None;
            }
            _ => {}
        }
        if self.art.event(cx, event) {
            return None;
        }
        let parts: [(NodeId, fn(bool) -> TileOut); 2] = [(self.tick, TileOut::Tick), (self.tile, TileOut::Open)];
        for (node, out) in parts {
            match event {
                Event::Click { node: clicked, mods, .. } if *clicked == node => return Some(out(mods.shift)),
                Event::Key(key) if activated(cx, node, event) => return Some(out(key.mods.shift)),
                _ if activated(cx, node, event) => return Some(out(false)),
                _ => {}
            }
        }
        None
    }

    // Removes the tile, its buttons and its tooltip from the page.
    pub fn remove(self, cx: &mut Cx) {
        self.copy.remove(cx);
        self.fav.remove(cx);
        if let Some(delete) = self.delete {
            delete.remove(cx);
        }
        self.hint.remove(cx);
    }

    // Shows the tick box, buttons or star for the tile's hover, focus and selection, and zooms the picture.
    fn light(&mut self, cx: &mut Cx) {
        let (lit, near) = (self.lit, self.lit || self.focused);
        let facts = self.facts.unwrap_or(TileFacts {
            selecting: false,
            selected: false,
            favourite: false,
            length: None,
            deleting: None,
        });
        let ticks = facts.deleting.is_none() && (facts.selecting || near);
        if let Some(scene) = cx.scene() {
            scene.set_style(self.tick, displayed(tick_style(), ticks));
            scene.set_style(self.acts, displayed(acts_style(), near || facts.deleting == Some(true)));
            scene.set_style(self.star, displayed(star_style(), facts.favourite && !near));
            self.art.zoom(scene, lit);
        }
    }
}

// ------------ Scroll Watch ------------
// Follows a viewport while it may be moving: woken by a wheel, a resize or a new layout, it asks for frames, tells on
// each frame whether the offset moved (always on the first), and lets the frames go once the offset stood still.

#[derive(Default)]
pub struct ScrollWatch {
    on: bool,
    last: Option<f32>,
    quiet: u8,
}

// Tells whether the offset moved since the last frame and counts the still frames.
fn watch_step(last: Option<f32>, offset: f32, quiet: u8) -> (bool, u8) {
    if last == Some(offset) {
        (false, quiet.saturating_add(1))
    } else {
        (true, 0)
    }
}

impl ScrollWatch {
    // Starts asking for frames and treats the next frame as a move.
    pub fn wake(&mut self, cx: &mut Cx) {
        if !self.on {
            self.on = true;
            cx.frames(true);
        }
        (self.last, self.quiet) = (None, 0);
    }

    // Tells whether the viewport moved this frame, letting the frames go once it stood still.
    pub fn frame(&mut self, cx: &mut Cx, viewport: NodeId) -> bool {
        if !self.on {
            return false;
        }
        let offset = cx.scene().map_or(0.0, |scene| scroll::offset(scene, viewport));
        let (moved, quiet) = watch_step(self.last, offset, self.quiet);
        (self.last, self.quiet) = (Some(offset), quiet);
        if quiet >= QUIET_FRAMES {
            self.stop(cx);
        }
        moved
    }

    // Stops asking for frames, safe to call when already stopped.
    pub fn stop(&mut self, cx: &mut Cx) {
        if self.on {
            self.on = false;
            cx.frames(false);
        }
    }
}

// ------------ Auto Clear ------------
// A value that clears itself a while after it was set; setting it again starts the wait over.

pub struct AutoClear<T> {
    value: Option<T>,
    timer: Option<u32>,
}

impl<T> Default for AutoClear<T> {
    // Returns an empty value with no timer running.
    fn default() -> AutoClear<T> {
        AutoClear { value: None, timer: None }
    }
}

impl<T> AutoClear<T> {
    // Sets the value and starts its timer, so setting it again starts the wait over.
    pub fn set(&mut self, cx: &mut Cx, value: Option<T>, after: Duration) {
        self.timer = value.as_ref().map(|_| cx.timer(after));
        self.value = value;
    }

    // Returns the value while it has not cleared.
    pub fn get(&self) -> Option<&T> {
        self.value.as_ref()
    }

    // Clears the value when its own timer fires and tells whether it did.
    pub fn event(&mut self, event: &Event) -> bool {
        match event {
            Event::Timer(id) if self.timer == Some(*id) => {
                (self.value, self.timer) = (None, None);
                true
            }
            _ => false,
        }
    }
}

// ------------ Capture Viewer ------------
// The full-size capture viewer the gallery and the overlay's Captures tab open, with the row of nearby captures
// along its foot, the clip player and the Delete button that asks first.

// ------------ Viewer ------------
// The full-size capture viewer, which the overlay's Captures tab opens too with its own error strip, and the row of
// nearby captures along its foot. Its Delete button that asks first is below.

const MEDIA_PAD: Edges<f32> = Edges { top: 4.0, right: 76.0, bottom: 8.0, left: 76.0 };
const FRAME_RADIUS: f32 = 10.0;
const NOTICE_FOR: Duration = Duration::from_secs(5);
const ARMED_FOR: Duration = Duration::from_secs(3);
const BACKGROUND: Color = Color { r: 7, g: 7, b: 11, a: 1.0 };
const ARROW_FILL: Color = Color { r: 18, g: 18, b: 22, a: 0.7 };
const WARM_AFTER: Duration = Duration::from_millis(250);
const WARMED: [(usize, bool); 3] = [(1, true), (1, false), (2, true)];
const F_KEY: u16 = 0x46;
const C_KEY: u16 = 0x43;

// Returns the store changes the viewer updates for.
pub fn viewer_reads() -> Changed {
    let shown = Changed::MEDIA | Changed::OVERLAY | Changed::UI | Changed::LANGUAGE;
    shown | Changed::SETTINGS | Changed::CUSTOMIZATION
}

// ------------ Rules ------------
// Where the shown capture sits, which neighbours are decoded ahead, and the sizes its frame and picture take.
// Neighbours wrap around, and a picture is never drawn larger than its own size.

#[derive(Clone, Debug, PartialEq)]
struct Place {
    index: usize,
    total: usize,
    item: MediaItem,
    prev: String,
    next: String,
    after_delete: Option<String>,
}

// Finds where a capture sits in the list, with its wrapping neighbours and the one to show after a delete.
fn place_of(items: &[MediaItem], path: &str) -> Option<Place> {
    let index = items.iter().position(|item| item.path == path).unwrap_or(0);
    let item = items.get(index)?.clone();
    let total = items.len();
    let at = |at: usize| items.get(at % total).map_or_else(String::new, |item| item.path.clone());
    let after = items.get(index + 1).or_else(|| index.checked_sub(1).and_then(|before| items.get(before)));
    Some(Place {
        index,
        total,
        item,
        prev: at(index + total - 1),
        next: at(index + 1),
        after_delete: after.map(|item| item.path.clone()),
    })
}

// Fits a picture inside the room, never larger than its own size.
fn fit(natural: (u32, u32), room: (f32, f32)) -> (f32, f32) {
    let (w, h) = (natural.0.max(1) as f32, natural.1.max(1) as f32);
    let k = (room.0.max(0.0) / w).min(room.1.max(0.0) / h).min(1.0);
    (w * k, h * k)
}

// Lists the neighbours to decode ahead, the next two the way the viewer stepped, then the one behind.
fn warm_order(total: usize, index: usize, forward: bool) -> Vec<usize> {
    let mut order = Vec::new();
    if total < 2 {
        return order;
    }
    for (by, ahead) in WARMED {
        let at = if ahead == forward { (index + by) % total } else { (index + total - by % total) % total };
        if at != index && !order.contains(&at) {
            order.push(at);
        }
    }
    order
}

// Returns the frame's size from the picture, else the poster stretched to the room, else the room.
fn frame_size(natural: Option<(u32, u32)>, poster: Option<(u32, u32)>, room: (f32, f32)) -> (f32, f32) {
    match (natural, poster) {
        (Some(natural), _) => fit(natural, room),
        (None, Some((w, h))) => {
            let (w, h) = (w.max(1) as f32, h.max(1) as f32);
            let k = (room.0.max(0.0) / w).min(room.1.max(0.0) / h);
            (w * k, h * k)
        }
        (None, None) => room,
    }
}

// Returns the box a picture is decoded for, its own size when it fits and the room otherwise.
fn picture_box(natural: Option<(u32, u32)>, room: (f32, f32)) -> (f32, f32) {
    match natural {
        Some((w, h)) if w as f32 <= room.0 && h as f32 <= room.1 => (w as f32, h as f32),
        _ => room,
    }
}

// Returns the contain-fit look of the full-size picture.
fn picture_look(path: PathBuf) -> ImageLook {
    ImageLook { fit: Fit::Contain, ..ImageLook::of(Source::File(path)) }
}

// Returns a capture's tile picture as a poster, or nothing when that would be the full file itself.
fn poster_of(ui: &mut Ui, item: &MediaItem) -> Option<ImageLook> {
    let source = tile_picture(ui, item).filter(|source| *source != Source::File(PathBuf::from(&item.path)))?;
    Some(ImageLook { fit: Fit::Cover, ..ImageLook::of(source) })
}

// Builds the line under the game's name from the date, resolution, length and size, joined by dots.
fn details(taken: &str, natural: Option<(u32, u32)>, length: Option<f64>, size: f64) -> String {
    let resolution = natural.map_or_else(String::new, |(w, h)| format!("{w} × {h}"));
    let size = if size > 0.0 { fmt_bytes(size) } else { String::new() };
    let parts = [taken.to_string(), resolution, fmt_duration(length), size];
    parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ")
}

// ------------ Answers ------------
// What a backend reply leaves for the viewer or a Delete button that asked, keyed by the asker's number: a delete
// that started, how many files one deleted, and the error a reveal gave. Each lands with the media bit.

#[derive(Default)]
struct Answers {
    last: u64,
    started: HashSet<u64>,
    deleted: HashMap<u64, usize>,
    failed: HashMap<u64, (String, String)>,
}

// Returns a fresh number that keys a viewer or Delete button's backend replies.
fn ask(cx: &mut Cx) -> u64 {
    let answers = cx.ui.slot::<Answers>();
    answers.last = answers.last.wrapping_add(1).max(1);
    answers.last
}

// Drops every reply kept for the given number.
fn forget(cx: &mut Cx, token: u64) {
    let answers = cx.ui.slot::<Answers>();
    answers.started.remove(&token);
    answers.deleted.remove(&token);
    answers.failed.remove(&token);
}

// Starts deleting the captures and records the start and how many were deleted under the given number.
fn start_delete(cx: &mut Cx, token: u64, paths: Vec<String>) {
    cx.ui.slot::<Answers>().started.insert(token);
    cx.stores.changed.insert(Changed::MEDIA);
    store::remove(cx, paths, move |cx, _, deleted| {
        cx.ui.slot::<Answers>().deleted.insert(token, deleted);
        cx.stores.changed.insert(Changed::MEDIA);
    });
}

// ------------ The Viewer ------------
// A near-black dialog over everything: header actions, the picture or clip, wrapping arrows and the filmstrip.
// The overlay's viewer shows errors in place, takes a Delete pressed twice, and closes along with the overlay.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerOut {
    Path(String),
    Close,
    Delete(String),
}

enum Remover {
    Confirm(DeleteButton),
    Twice(IconButton),
}

enum Media {
    Picture(NodeId),
    Broken(NodeId),
    Clip(ClipPlayer),
}

struct Head {
    back: IconButton,
    icon: Option<(NodeId, NodeId, GameId, Option<Source>)>,
    title: NodeId,
    line: NodeId,
    notice: Option<NodeId>,
    position: NodeId,
    favourite: FavButton,
    copy: IconButton,
    reveal: IconButton,
    remover: Remover,
    owned: [NodeId; 2],
}

struct Warming {
    items: Vec<MediaItem>,
    forward: bool,
    timer: Option<u32>,
}

pub struct MediaViewer {
    overlay: bool,
    layer: LayerId,
    trap: Option<TrapId>,
    root: NodeId,
    header: NodeId,
    head: Head,
    area: NodeId,
    frame: NodeId,
    arrows: Option<[(NodeId, IconButton); 2]>,
    film: Filmstrip,
    media: Option<Media>,
    place: Option<Place>,
    natural: Option<(u32, u32)>,
    duration: Option<u32>,
    room: (f32, f32),
    poster: Option<(NodeId, Option<(u32, u32)>)>,
    warming: Warming,
    notice: AutoClear<(String, String)>,
    failed: AutoClear<String>,
    strip: Option<Strip>,
    armed: AutoClear<String>,
    token: u64,
    shown: bool,
}

// Builds the props of an icon button whose tooltip is its label.
fn tipped(label: String, shape: &'static [&'static str], size: f32, look: IconLook) -> IconButtonProps {
    let icon = Some(Icon { shape, size, spin: false });
    IconButtonProps { label, icon, look, ..IconButtonProps::default() }
}

// Returns the look of the header's icon buttons.
fn header_look() -> IconLook {
    let ink = Ink { rest: white(0.7), hover: white(1.0) };
    IconLook { side: 34.0, radius: RADIUS_TILE, fill: CLEAR, hover_fill: white(0.1), ink, press_scale: None }
}

// Builds the props of a header button with a label and icon.
fn header_props(label: String, shape: &'static [&'static str]) -> IconButtonProps {
    let icon = Some(Icon { shape, size: 16.0, spin: false });
    IconButtonProps { label, icon, look: header_look(), ..IconButtonProps::default() }
}

// Builds the props of the overlay's Delete button, red and asking to confirm while armed.
fn twice_props(armed: bool) -> IconButtonProps {
    let label = if armed { t("overlay.viewer.deleteConfirm") } else { t("common.delete") };
    let look = if armed { IconLook { ink: Ink::fixed(DANGER_SOFT), ..delete_look() } } else { delete_look() };
    IconButtonProps { look, ..header_props(label, TRASH_2) }
}

// Builds the props of the previous or next arrow.
fn arrow_props(left: bool) -> IconButtonProps {
    let look = IconLook { side: 38.0, radius: 19.0, fill: CLEAR, hover_fill: white(0.1), ..header_look() };
    let look = IconLook { ink: Ink::fixed(white(1.0)), ..look };
    let (label, shape) =
        if left { (t("gallery.viewer.previous"), CHEVRON_LEFT) } else { (t("common.next"), CHEVRON_RIGHT) };
    tipped(label, shape, 18.0, look)
}

// Adds a text node that may shrink below its content.
fn text(scene: &mut Scene, parent: NodeId, style: Style) -> NodeId {
    put(scene, parent, plain_text(), Style { min: (Dim::Px(0.0), Dim::Auto), ..style })
}

// Returns a layout with a small gap above, for lines under the title.
fn below() -> Style {
    Style { margin: Edges { top: Dim::Px(3.0), ..Edges::all(Dim::Px(0.0)) }, ..flow() }
}

// Returns the look a game icon is drawn with in the list, cover-fitted with rounded corners.
fn viewer_icon_look(source: Source) -> ImageLook {
    ImageLook { fit: Fit::Cover, radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) }
}

impl MediaViewer {
    // Opens the viewer as a full-window dialog on the given capture and traps the focus in it.
    pub fn open(cx: &mut Cx, overlay: bool, items: &[MediaItem], path: &str) -> Option<MediaViewer> {
        let token = ask(cx);
        let shown = cx.stores.overlay.shown;
        let scene = cx.scene()?;
        let (layer, whole) = layer::open_layer(scene, Z_VIEWER, Dismiss { escape: true, ..Dismiss::default() });
        scene.set_style(whole, filled());
        let root = scene.add(whole, Content::Box(plate(BACKGROUND, None, 0.0)));
        scene.set_style(root, Style { direction: Direction::Column, ..filled() });
        scene.set_input(root, Input { hit: Hit::Box, ..Input::default() });
        let padding = Edges { top: 12.0, right: 20.0, bottom: 12.0, left: 14.0 };
        let row = Style { direction: Direction::Row, align: Align::Center, shrink: 0.0, ..flow() };
        let header = group(scene, root, Style { gap: (12.0, 0.0), padding, ..row.clone() });
        scene.watch_size(header, !overlay);
        let back_at = group(scene, header, Style { shrink: 0.0, ..flow() });
        let column = Style { direction: Direction::Column, grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() };
        let titles = group(scene, header, column);
        let (title, line) = (text(scene, titles, flow()), text(scene, titles, below()));
        let notice = overlay.then(|| text(scene, titles, below()));
        let margin = Edges { right: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
        let position = text(scene, header, Style { margin, shrink: 0.0, ..flow() });
        let actions = group(scene, header, Style { gap: (2.0, 0.0), ..row.clone() });
        let favourite_at = group(scene, actions, owned_style(true));
        let (centre, least) = (Align::Center, (Dim::Px(0.0), Dim::Px(0.0)));
        let fill = Style { align: centre, justify: centre, padding: MEDIA_PAD, grow: 1.0, min: least, ..flow() };
        let area = group(scene, root, fill);
        scene.watch_size(area, true);
        let frame = scene.add(area, Content::Group);
        scene.set_clip(frame, Clip::Rounded(Corners::all(FRAME_RADIUS)));
        scene.set(frame, Property::Opacity, 0.0);
        let film = Filmstrip::plant(scene, root);
        let back = IconButton::plant(cx, back_at, header_props(t("common.back"), ARROW_LEFT));
        let favourite = FavButton::plant(cx, favourite_at, header_look(), 16.0);
        let copy = IconButton::plant(cx, actions, header_props(t("gallery.copy"), COPY));
        let reveal = IconButton::plant(cx, actions, header_props(t("gallery.showInFolder"), FOLDER_OPEN));
        let delete_at = cx.scene().map_or(actions, |scene| group(scene, actions, owned_style(true)));
        let remover = if overlay {
            Remover::Twice(IconButton::plant(cx, delete_at, twice_props(false)))
        } else {
            Remover::Confirm(DeleteButton::in_viewer(cx, delete_at))
        };
        let owned = [favourite_at, delete_at];
        let head = Head { back, icon: None, title, line, notice, position, favourite, copy, reveal, remover, owned };
        let mut viewer = MediaViewer {
            overlay,
            layer,
            trap: None,
            root,
            header,
            head,
            area,
            frame,
            arrows: None,
            film,
            media: None,
            place: None,
            natural: None,
            duration: None,
            room: (0.0, 0.0),
            poster: None,
            warming: Warming { items: Vec::new(), forward: true, timer: None },
            notice: AutoClear::default(),
            failed: AutoClear::default(),
            strip: None,
            armed: AutoClear::default(),
            token,
            shown,
        };
        viewer.set(cx, items, path);
        if let Some(scene) = cx.scene() {
            viewer.trap = Some(focus::trap(scene, root));
        }
        Some(viewer)
    }

    // Shows the given capture or asks to close, moving on after a delete and resting a clip while hidden.
    pub fn set(&mut self, cx: &mut Cx, items: &[MediaItem], path: &str) -> Option<ViewerOut> {
        let shown = cx.stores.overlay.shown;
        let hidden = self.overlay && self.shown && !shown;
        self.shown = shown;
        if hidden {
            return Some(ViewerOut::Close);
        }
        if let Remover::Confirm(delete) = &mut self.head.remover {
            if delete.settled(cx).is_some_and(|deleted| deleted > 0) {
                let next = self.place.as_ref().and_then(|place| place.after_delete.clone());
                return Some(next.map_or(ViewerOut::Close, ViewerOut::Path));
            }
        }
        if let Some(failed) = cx.ui.slot::<Answers>().failed.remove(&self.token) {
            self.notice.set(cx, Some(failed), NOTICE_FOR);
        }
        let Some(place) = place_of(items, path) else {
            return Some(ViewerOut::Close);
        };
        let moved = self.place.as_ref().is_none_or(|kept| kept.item.path != place.item.path);
        if moved {
            let order = warm_order(place.total, place.index, self.warming.forward);
            self.warming.items = order.into_iter().filter_map(|at| items.get(at).cloned()).collect();
        }
        let index = place.index;
        self.place = Some(place);
        if moved {
            self.load(cx);
        }
        self.dress(cx);
        self.film.dress(cx, items, index);
        let resting = if self.overlay { !shown } else { cx.stores.ui.power_save || cx.stores.ui.covered };
        if let Some(Media::Clip(clip)) = self.media.as_mut() {
            clip.rest(cx, resting);
        }
        None
    }

    // Handles sizes, warming, pictures, keys, the clip, filmstrip and buttons, and says what to do next.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ViewerOut> {
        if self.failed.event(event) || self.strip.as_mut().is_some_and(|strip| strip.dismiss.event(cx, event).is_some())
        {
            self.tell(cx, None);
            return None;
        }
        if self.notice.event(event) || self.armed.event(event) {
            self.dress(cx);
            return None;
        }
        match event {
            Event::Dismiss(layer) if *layer == self.layer => return Some(ViewerOut::Close),
            Event::Sized { node, rect } if *node == self.area => {
                let first = self.room == (0.0, 0.0);
                let (wide, tall) = (MEDIA_PAD.left + MEDIA_PAD.right, MEDIA_PAD.top + MEDIA_PAD.bottom);
                self.room = ((rect.w - wide).max(0.0), (rect.h - tall).max(0.0));
                self.refit(cx);
                if first {
                    self.warm(cx);
                } else {
                    self.warming.timer = Some(cx.timer(WARM_AFTER));
                }
                return None;
            }
            Event::Timer(id) if self.warming.timer == Some(*id) => {
                self.warming.timer = None;
                self.warm(cx);
                return None;
            }
            Event::Sized { node, rect } if *node == self.header && !self.overlay => {
                let strip = cx.scene().and_then(|scene| scene.bounds(self.header)).unwrap_or(*rect);
                frame::set_caption(cx.ui, cx.window, &[strip]);
                return None;
            }
            Event::Image { node, ok } => {
                self.pictured(cx, *node, *ok);
            }
            Event::Key(key) if key.down && (key.vk == VK_LEFT || key.vk == VK_RIGHT) && self.keys_step(cx) => {
                return self.step(cx, key.vk == VK_RIGHT);
            }
            Event::Key(key) if key.down && cx.stores.modal.modal.is_none() => {
                if let Some(out) = self.keys(cx, key) {
                    return out;
                }
            }
            _ => {}
        }
        if let Some(path) = self.film.event(cx, event) {
            return self.jump(cx, path);
        }
        if let Some(Media::Clip(clip)) = self.media.as_mut() {
            match clip.event(cx, event) {
                Some(ClipOut::Shown { w, h }) => {
                    self.natural = Some((w, h));
                    self.refit(cx);
                    self.show(cx);
                    self.drop_poster(cx);
                    self.dress(cx);
                }
                Some(ClipOut::Timed(ms)) => {
                    self.duration = Some(ms);
                    self.dress(cx);
                }
                Some(ClipOut::CannotPlay) => self.tell(cx, Some(t("gallery.viewer.cannotPlay"))),
                None => {}
            }
        }
        if self.head.back.event(cx, event).is_some() {
            return Some(ViewerOut::Close);
        }
        let mut stepped = None;
        for ((_, button), forward) in self.arrows.iter_mut().flatten().zip([false, true]) {
            if button.event(cx, event).is_some() {
                stepped = Some(forward);
            }
        }
        if let Some(forward) = stepped {
            return self.step(cx, forward);
        }
        if self.head.favourite.event(cx, event) {
            self.favour(cx);
            return None;
        }
        if self.head.copy.event(cx, event).is_some() {
            self.copy(cx);
            return None;
        }
        if self.head.reveal.event(cx, event).is_some() {
            self.reveal(cx);
            return None;
        }
        self.remover_event(cx, event)
    }

    // Closes the clip, frees the focus and caption, drops the replies and closes the viewer's layer.
    pub fn remove(mut self, cx: &mut Cx) {
        if let Some(Media::Clip(clip)) = self.media.take() {
            clip.close(cx);
        }
        if let Some(scene) = cx.scene() {
            if let Some(trap) = self.trap.take() {
                focus::untrap(scene, trap);
            }
        }
        if !self.overlay {
            layout::set_caption(cx, false);
        }
        forget(cx, self.token);
        let head = self.head;
        match head.remover {
            Remover::Confirm(delete) => delete.remove(cx),
            Remover::Twice(button) => button.remove(cx),
        }
        for button in [head.back, head.copy, head.reveal] {
            button.remove(cx);
        }
        head.favourite.remove(cx);
        for (_, button) in self.arrows.take().into_iter().flatten() {
            button.remove(cx);
        }
        if let Some(strip) = self.strip.take() {
            strip.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            layer::close_layer(scene, self.layer);
        }
    }

    // Shows or clears the error strip for a failed delete.
    pub fn tell(&mut self, cx: &mut Cx, failed: Option<String>) {
        self.failed.set(cx, failed, NOTICE_FOR);
        match (self.failed.get().cloned(), self.strip.take()) {
            (Some(words), kept) => {
                self.strip = kept.or_else(|| Strip::plant(cx));
                if let Some(strip) = self.strip.as_mut() {
                    strip.dress(cx, &words);
                }
            }
            (None, Some(strip)) => strip.remove(cx),
            (None, None) => {}
        }
    }

    // ------------ Acting ------------
    // Stepping and jumping to another capture, the keys, and what the header's buttons do to the shown capture.

    // Tells whether arrow keys step, which is while no dialog is open and the clip's controls lack focus.
    fn keys_step(&self, cx: &mut Cx) -> bool {
        let clip = match &self.media {
            Some(Media::Clip(clip)) => Some(clip),
            _ => None,
        };
        let focused = cx.scene().and_then(|scene| focus::focused(scene));
        let on_bars = focused.is_some_and(|node| clip.is_some_and(|clip| clip.holds(node)));
        cx.stores.modal.modal.is_none() && !on_bars
    }

    // Handles Delete, F and Ctrl+C, returning nothing when the key is not one of them.
    fn keys(&mut self, cx: &mut Cx, key: &Key) -> Option<Option<ViewerOut>> {
        let (plain, ctrl) = (!key.mods.ctrl && !key.mods.alt && !key.mods.shift, key.mods.ctrl && !key.mods.alt);
        if key.vk == VK_DELETE && plain {
            if self.place.as_ref().is_some_and(|place| place.item.read_only) {
                return Some(None);
            }
            return Some(match &mut self.head.remover {
                Remover::Confirm(delete) => {
                    delete.ask(cx);
                    None
                }
                Remover::Twice(_) => self.press_twice(cx),
            });
        }
        if key.vk == F_KEY && plain {
            self.favour(cx);
            return Some(None);
        }
        if key.vk == C_KEY && ctrl && !key.mods.shift {
            self.copy(cx);
            return Some(None);
        }
        None
    }

    // Steps to the previous or next capture and remembers the direction for warming.
    fn step(&mut self, cx: &mut Cx, forward: bool) -> Option<ViewerOut> {
        let place = self.place.as_ref()?;
        let to = if forward { place.next.clone() } else { place.prev.clone() };
        self.warming.forward = forward;
        self.jump(cx, to)
    }

    // Clears the notices and asks to show the given capture, unless the path is empty.
    fn jump(&mut self, cx: &mut Cx, to: String) -> Option<ViewerOut> {
        self.notice.set(cx, None, NOTICE_FOR);
        self.tell(cx, None);
        (!to.is_empty()).then_some(ViewerOut::Path(to))
    }

    // Returns the path of the shown capture, if any.
    fn shown_path(&self) -> Option<String> {
        self.place.as_ref().map(|place| place.item.path.clone())
    }

    // Marks the shown capture as a favourite or unmarks it.
    fn favour(&mut self, cx: &mut Cx) {
        let Some(place) = self.place.as_ref().filter(|place| !place.item.read_only) else {
            return;
        };
        let (path, on) = (place.item.path.clone(), !place.item.favourite);
        store::favour(cx, vec![path], on);
    }

    // Copies the shown capture to the clipboard.
    fn copy(&mut self, cx: &mut Cx) {
        if let Some(path) = self.shown_path() {
            store::copy(cx, vec![path]);
        }
    }

    // Shows the shown capture in its folder and keeps the error when that fails.
    fn reveal(&mut self, cx: &mut Cx) {
        let Some(path) = self.shown_path() else {
            return;
        };
        self.notice.set(cx, None, NOTICE_FOR);
        self.dress(cx);
        let (token, quiet, at) = (self.token, self.overlay, path.clone());
        reveal_capture(cx, &path, quiet, move |cx: &mut Cx, _: &mut Screens, done: CaptureDone| {
            if !done.ok {
                let text = done.error.unwrap_or_else(|| t("overlay.viewer.revealFailed"));
                cx.ui.slot::<Answers>().failed.insert(token, (at, text));
                cx.stores.changed.insert(Changed::MEDIA);
            }
        });
    }

    // Arms Delete on the first press and asks to delete the capture on a second press while armed.
    fn press_twice(&mut self, cx: &mut Cx) -> Option<ViewerOut> {
        let path = self.shown_path()?;
        let confirmed = self.armed.get() == Some(&path);
        let armed = (!confirmed).then(|| path.clone());
        self.armed.set(cx, armed, ARMED_FOR);
        self.dress(cx);
        confirmed.then_some(ViewerOut::Delete(path))
    }

    // Passes the event to the Delete button, asking to delete when the overlay's one is pressed twice.
    fn remover_event(&mut self, cx: &mut Cx, event: &Event) -> Option<ViewerOut> {
        let pressed = match &mut self.head.remover {
            Remover::Confirm(delete) => {
                delete.event(cx, event);
                return None;
            }
            Remover::Twice(button) => button.event(cx, event).is_some(),
        };
        if pressed {
            self.press_twice(cx)
        } else {
            None
        }
    }

    // ------------ The Shown Capture ------------
    // A new capture replaces the old one, showing at once when decoded, else over its tile picture as a poster.
    // A picture larger than the room keeps the room's box and is clipped, so it is decoded only once.

    // Lets go of the old capture and plants the new picture or clip, with a poster when it is not decoded yet.
    fn load(&mut self, cx: &mut Cx) {
        match self.media.take() {
            Some(Media::Clip(clip)) => clip.close(cx),
            Some(Media::Picture(node) | Media::Broken(node)) => drop_node(cx, node),
            None => {}
        }
        self.drop_poster(cx);
        (self.natural, self.duration) = (None, None);
        if let Some(scene) = cx.scene() {
            scene.set(self.frame, Property::Opacity, 0.0);
        }
        let Some(item) = self.place.as_ref().map(|place| place.item.clone()) else {
            return;
        };
        let path = PathBuf::from(&item.path);
        if !ui_may_open(&path) {
            return self.refit(cx);
        }
        let scale = window::scale(cx.ui, cx.window);
        let look = picture_look(path.clone());
        if item.kind == MediaKind::Screenshot {
            self.natural = image::natural(&look, scale);
        }
        if self.natural.is_none() {
            self.plant_poster(cx, &item, scale);
        }
        self.media = match item.kind {
            MediaKind::Clip => {
                Some(Media::Clip(ClipPlayer::open(cx, self.frame, &path, &item.name, !item.read_only)))
            }
            MediaKind::Screenshot => cx.scene().map(|scene| {
                let node = scene.add(self.frame, Content::Image(look));
                scene.set_access(node, Access::new(Role::Image, &item.name));
                Media::Picture(node)
            }),
        };
        self.refit(cx);
        if self.natural.is_some() || self.poster.is_some() {
            self.show(cx);
        }
        self.warm(cx);
    }

    // Plants the tile picture as a poster under the capture, only when it is already decoded.
    fn plant_poster(&mut self, cx: &mut Cx, item: &MediaItem, scale: f32) {
        let Some(look) = poster_of(cx.ui, item).filter(|look| image::ready(look, scale)) else {
            return;
        };
        let size = image::natural(&look, scale);
        let Some(scene) = cx.scene() else {
            return;
        };
        let node = put(scene, self.frame, Content::Image(look), filled());
        scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
        self.poster = Some((node, size));
    }

    // Removes the poster, if any.
    fn drop_poster(&mut self, cx: &mut Cx) {
        if let Some((node, _)) = self.poster.take() {
            drop_node(cx, node);
        }
    }

    // Decodes the neighbours' posters and pictures ahead for the box they will take.
    fn warm(&mut self, cx: &mut Cx) {
        let room = self.room;
        if room.0 < 1.0 || room.1 < 1.0 {
            return;
        }
        let scale = window::scale(cx.ui, cx.window);
        for item in &self.warming.items {
            let path = PathBuf::from(&item.path);
            if !ui_may_open(&path) {
                continue;
            }
            if let Some(poster) = poster_of(cx.ui, item).filter(|look| !image::ready(look, scale)) {
                image::warm(cx.ui, cx.window, &poster, room);
            }
            if item.kind == MediaKind::Screenshot {
                let look = picture_look(path);
                image::warm(cx.ui, cx.window, &look, picture_box(image::natural(&look, scale), room));
            }
        }
    }

    // Handles a loaded or failed header icon, poster or picture, showing the frame or the broken mark.
    fn pictured(&mut self, cx: &mut Cx, node: NodeId, ok: bool) {
        if let Some((_, icon, id, source)) = self.head.icon.as_mut() {
            if *icon == node && !ok && *source != icon_fallback(*id) {
                *source = icon_fallback(*id);
                let look = source.clone().map(viewer_icon_look);
                if let (Some(look), Some(scene)) = (look, cx.scene()) {
                    scene.set_content(node, Content::Image(look));
                }
                return;
            }
        }
        if self.poster.is_some_and(|(poster, _)| poster == node) {
            if !ok {
                self.drop_poster(cx);
            }
            return;
        }
        if !matches!(self.media, Some(Media::Picture(picture)) if picture == node) {
            return;
        }
        if !ok {
            self.drop_poster(cx);
            self.broken(cx, node);
            self.refit(cx);
            return self.show(cx);
        }
        if self.natural.is_none() {
            self.natural = cx.scene().and_then(|scene| image::natural_size(scene, node));
            self.refit(cx);
            self.dress(cx);
        }
        self.show(cx);
        self.drop_poster(cx);
    }

    // Replaces a picture that cannot be read with the broken picture mark and its name.
    fn broken(&mut self, cx: &mut Cx, picture: NodeId) {
        let Some(name) = self.place.as_ref().map(|place| place.item.name.clone()) else {
            return;
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.remove(picture);
        let centred = Style { direction: Direction::Row, align: Align::Center, justify: Align::Center, ..filled() };
        let holder = group(scene, self.frame, Style { gap: (4.0, 0.0), padding: Edges::all(8.0), ..centred });
        scene.set_access(holder, Access::new(Role::Image, &name));
        plant_icon(scene, holder, Icon { shape: IMAGE, size: 16.0, spin: false }, white(0.45));
        let words = scene.add(holder, one_line(&name, super::sans(12.5, 400), white(0.45)));
        scene.set_style(words, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        self.media = Some(Media::Broken(holder));
    }

    // Shows the frame.
    fn show(&mut self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.set(self.frame, Property::Opacity, 1.0);
        }
    }

    // Sizes the frame inside the room and places the picture in its decoded box, centred.
    fn refit(&mut self, cx: &mut Cx) {
        let room = self.room;
        let poster = self.poster.and_then(|(_, size)| size);
        let (w, h) = frame_size(self.natural, poster, room);
        let picture = match &self.media {
            Some(Media::Picture(node)) => Some(*node),
            _ => None,
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        let size = (Dim::Px(w), Dim::Px(h));
        scene.set_style(self.frame, Style { size, shrink: 0.0, ..flow() });
        if let Some(node) = picture {
            let (bw, bh) = picture_box(self.natural, room);
            let inset = Edges { top: Dim::Px((h - bh) / 2.0), left: Dim::Px((w - bw) / 2.0), ..Edges::all(Dim::Auto) };
            let style = Style { size: (Dim::Px(bw), Dim::Px(bh)), ..absolute(inset) };
            scene.set_style(node, style);
        }
    }

    // ------------ Dressing ------------
    // The header's words, icon and buttons, and the arrows when there is more than one capture, each redrawn only
    // when it changed.

    // Writes the header's words, notice and buttons, and brings the icon and arrows up to date.
    fn dress(&mut self, cx: &mut Cx) {
        let Some(place) = self.place.clone() else {
            return;
        };
        let item = &place.item;
        let name = game_meta(item.game_id.as_deref()).name;
        let taken = fmt_date_time(item.taken_at, cx.stores.settings.time_format());
        let length =
            if item.kind == MediaKind::Clip { self.duration.map(f64::from).or(item.duration_ms) } else { None };
        let line = details(&taken, self.natural, length, item.size_bytes);
        let vars = [("index", Arg::Number((place.index + 1) as f64)), ("total", Arg::Number(place.total as f64))];
        let position = tv("gallery.viewer.position", &vars);
        let armed = self.armed.get() == Some(&item.path);
        let failed = self.notice.get().filter(|(at, _)| *at == item.path).map(|(_, text)| text.clone());
        let notice = failed.or_else(|| armed.then(|| t("overlay.viewer.deleteConfirm")));
        if let Some(scene) = cx.scene() {
            scene.set_access(self.root, Access { modal: true, ..Access::new(Role::Dialog, &item.name) });
            for at in self.head.owned {
                scene.set_style(at, owned_style(!item.read_only));
            }
            scene.set_content(self.head.title, one_line(&name, super::sans(13.5, 600), white(1.0)));
            let look =
                TextLook { tabular: true, trim: Trim::Ellipsis, ..label(&line, super::sans(11.5, 500), white(0.55)) };
            scene.set_content(self.head.line, Content::Text(look));
            scene.set_content(self.head.position, tabular(&position, 11.5, 500, white(0.55)));
            if let Some(node) = self.head.notice {
                let display = if notice.is_some() { Display::Flex } else { Display::None };
                let text = notice.unwrap_or_default();
                scene.set_content(node, one_line(&text, super::sans(11.0, 400), DANGER_SOFT));
                scene.set_style(node, Style { display, min: (Dim::Px(0.0), Dim::Auto), ..below() });
                scene.set_access(node, Access::new(Role::Alert, &text));
            }
        }
        self.head.back.set(cx, header_props(t("common.back"), ARROW_LEFT));
        self.head.favourite.set(cx, item.favourite);
        self.head.copy.set(cx, header_props(t("gallery.copy"), COPY));
        self.head.reveal.set(cx, header_props(t("gallery.showInFolder"), FOLDER_OPEN));
        match &mut self.head.remover {
            Remover::Confirm(delete) => delete.set(cx, vec![item.path.clone()]),
            Remover::Twice(button) => button.set(cx, twice_props(armed)),
        }
        self.dress_icon(cx, item.game_id.as_deref().and_then(|id| id.parse::<GameId>().ok()));
        self.dress_arrows(cx, place.total > 1);
    }

    // Shows the game's icon in the header, planting it again only when the game or icon changed.
    fn dress_icon(&mut self, cx: &mut Cx, game: Option<GameId>) {
        let source = game.and_then(|id| icon_src_for(id, &cx.stores.customization.game_icons));
        let kept = self.head.icon.as_ref().map(|(_, _, id, _)| *id);
        if kept == game && self.head.icon.as_ref().is_some_and(|(_, _, _, shown)| *shown == source) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        if let Some((holder, ..)) = self.head.icon.take() {
            scene.remove(holder);
        }
        let (Some(id), Some(shown)) = (game, source) else {
            return;
        };
        let look = BoxLook { radius: Corners::all(RADIUS_UI), shadows: JOB_ICON.to_vec(), ..BoxLook::default() };
        let holder = scene.insert(self.header, 1, Content::Box(look));
        scene.set_style(holder, Style { size: (Dim::Px(32.0), Dim::Px(32.0)), shrink: 0.0, ..flow() });
        let icon = put(scene, holder, Content::Image(viewer_icon_look(shown.clone())), filled());
        self.head.icon = Some((holder, icon, id, Some(shown)));
    }

    // Adds the arrows when there is more than one capture and removes them otherwise.
    fn dress_arrows(&mut self, cx: &mut Cx, wanted: bool) {
        match (wanted, self.arrows.is_some()) {
            (true, false) => {
                let mut holders = [self.area, self.area];
                if let Some(scene) = cx.scene() {
                    for (at, left) in holders.iter_mut().zip([true, false]) {
                        *at = arrow_holder(scene, self.area, left);
                    }
                }
                let left = IconButton::plant(cx, holders[0], arrow_props(true));
                let right = IconButton::plant(cx, holders[1], arrow_props(false));
                self.arrows = Some([(holders[0], left), (holders[1], right)]);
            }
            (false, true) => {
                for (holder, button) in self.arrows.take().into_iter().flatten() {
                    button.remove(cx);
                    drop_node(cx, holder);
                }
            }
            (true, true) => {
                for ((_, button), left) in self.arrows.iter_mut().flatten().zip([true, false]) {
                    button.set(cx, arrow_props(left));
                }
            }
            (false, false) => {}
        }
    }
}

// Plants the round holder of an arrow, centred on the left or right edge.
fn arrow_holder(scene: &mut Scene, area: NodeId, left: bool) -> NodeId {
    let node = scene.add(area, Content::Box(plate(ARROW_FILL, Some((white(0.15), false)), 20.0)));
    let side = Dim::Px(18.0);
    let inset = Edges {
        top: Dim::Pct(50.0),
        left: if left { side } else { Dim::Auto },
        right: if left { Dim::Auto } else { side },
        bottom: Dim::Auto,
    };
    let margin = Edges { top: Dim::Px(-20.0), ..Edges::all(Dim::Px(0.0)) };
    let size = (Dim::Px(40.0), Dim::Px(40.0));
    scene.set_style(node, Style { size, margin, padding: Edges::all(1.0), ..absolute(inset) });
    node
}

// ------------ Error Strip ------------
// A delete that failed in the overlay's viewer shows at the bottom middle of the window, above the viewer, for five
// seconds or until it is dismissed.

const STRIP_Z: i32 = 130;
const STRIP_FILL: Color = Color { r: 26, g: 13, b: 16, a: 0.95 };
const STRIP_SHADOW: Shadow =
    Shadow { dx: 0.0, dy: 10.0, blur: 30.0, spread: -10.0, color: Color { r: 0, g: 0, b: 0, a: 0.8 }, inset: false };

struct Strip {
    layer: LayerId,
    words: NodeId,
    dismiss: IconButton,
    said: String,
}

// Builds the props of the strip's Dismiss button.
fn dismiss_props() -> IconButtonProps {
    let ink = Ink { rest: Color { a: 0.7, ..DANGER_SOFT }, hover: DANGER_SOFT };
    let look = IconLook {
        side: 26.0,
        radius: RADIUS_SMALL,
        fill: white(0.0),
        hover_fill: white(0.08),
        ink,
        press_scale: None,
    };
    tipped(t("common.dismiss"), X, 14.0, look)
}

impl Strip {
    // Opens the strip on its own layer at the bottom middle of the window, or nothing without a scene.
    fn plant(cx: &mut Cx) -> Option<Strip> {
        let scene = cx.scene()?;
        let (layer, root) = layer::open_layer(scene, STRIP_Z, Dismiss::default());
        let bottom = Edges { bottom: 24.0, ..Edges::all(0.0) };
        let column = Style { direction: Direction::Column, justify: Align::End, align: Align::Center, ..filled() };
        scene.set_style(root, Style { padding: bottom, ..column });
        scene.set_input(root, Input { hit: Hit::Children, ..Input::default() });
        let look =
            BoxLook { shadows: vec![STRIP_SHADOW], ..plate(STRIP_FILL, Some((Color { a: 0.4, ..RED }, false)), 10.0) };
        let node = scene.add(root, Content::Box(look));
        let padding = Edges { top: 12.0, right: 16.0, bottom: 12.0, left: 16.0 };
        let max = (Dim::Px(560.0), Dim::Auto);
        scene.set_style(node, Style { align: Align::Start, gap: (12.0, 0.0), padding, max, ..flow() });
        scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        let words = text(scene, node, Style { grow: 1.0, shrink: 1.0, ..flow() });
        let dismiss = IconButton::plant(cx, node, dismiss_props());
        Some(Strip { layer, words, dismiss, said: String::new() })
    }

    // Shows the error's words in the strip, skipping them when unchanged.
    fn dress(&mut self, cx: &mut Cx, words: &str) {
        self.dismiss.set(cx, dismiss_props());
        if words == self.said {
            return;
        }
        if let Some(scene) = cx.scene() {
            let look = TextLook {
                wrap: Some(100_000.0),
                line_height: LineHeight::Times(1.625),
                ..label(words, super::sans(12.5, 400), DANGER_SOFT)
            };
            scene.set_content(self.words, Content::Text(look));
            scene.set_access(self.words, Access::new(Role::Alert, words));
        }
        self.said = words.to_string();
    }

    // Removes the Dismiss button and closes the strip's layer.
    fn remove(self, cx: &mut Cx) {
        self.dismiss.remove(cx);
        if let Some(scene) = cx.scene() {
            layer::close_layer(scene, self.layer);
        }
    }
}

// ------------ Filmstrip ------------
// The row of nearby captures along the viewer's foot: as many as fit, up to nine, in the viewer's order with the shown
// one in the middle where it can be, ringed and at full strength. Pressing one shows it.

const WIDTH: f32 = 86.0;
const HEIGHT: f32 = 48.0;
const GAP: f32 = 6.0;
const SIDES: f32 = 16.0;
const MOST: usize = 9;
const DIM: f32 = 0.55;
const HOVERED: f32 = 0.9;

// Returns how many frames fit in the given width, at least one and at most nine.
fn fits(width: f32) -> usize {
    (((width - 2.0 * SIDES + GAP) / (WIDTH + GAP)).floor().max(1.0) as usize).min(MOST)
}

// Returns the range of captures to show with the given one in the middle where it can be.
fn window(total: usize, index: usize, room: usize) -> Range<usize> {
    let count = room.min(total);
    let start = index.saturating_sub(count / 2).min(total - count);
    start..start + count
}

// Returns a frame's look, ringed in white for the shown capture.
fn frame_look(current: bool) -> BoxLook {
    let ring = Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 2.0, color: white(1.0), inset: false };
    BoxLook { shadows: if current { vec![ring] } else { Vec::new() }, ..plate(white(0.05), None, RADIUS_KEY) }
}

// Returns the strip's row layout, hidden when there is nothing to show.
fn strip_style(shown: bool) -> Style {
    let padding = Edges { top: 10.0, right: SIDES, bottom: 14.0, left: SIDES };
    let style = Style { direction: Direction::Row, justify: Align::Center, gap: (GAP, 0.0), padding, ..flow() };
    displayed(Style { shrink: 0.0, ..style }, shown)
}

struct Frame {
    path: String,
    name: String,
    node: NodeId,
    hovered: bool,
}

struct Filmstrip {
    pub node: NodeId,
    frames: Vec<Frame>,
    items: Vec<MediaItem>,
    index: usize,
    width: f32,
    current: Option<String>,
}

impl Filmstrip {
    // Plants the empty filmstrip and watches its width.
    pub fn plant(scene: &mut Scene, parent: NodeId) -> Filmstrip {
        let node = put(scene, parent, Content::Group, strip_style(false));
        scene.watch_size(node, true);
        scene.set_access(node, Access::new(Role::Group, ""));
        Filmstrip { node, frames: Vec::new(), items: Vec::new(), index: 0, width: 0.0, current: None }
    }

    // Sets the captures and the shown one, then lays out the frames.
    pub fn dress(&mut self, cx: &mut Cx, items: &[MediaItem], index: usize) {
        self.items = items.to_vec();
        self.index = index;
        self.lay(cx);
    }

    // Lays out again on a width change, lights frames on hover and returns the pressed capture's path.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<String> {
        match event {
            Event::Sized { node, rect } if *node == self.node => {
                if fits(rect.w) != fits(self.width) {
                    self.width = rect.w;
                    self.lay(cx);
                }
                self.width = rect.w;
                None
            }
            Event::Hover { node, on } => {
                let at = self.frames.iter().position(|frame| frame.node == *node)?;
                self.frames[at].hovered = *on;
                let strength = self.strength(&self.frames[at]);
                if let Some(scene) = cx.scene() {
                    scene.animate(*node, &[(Property::Opacity, strength)], css(HOVER_MS));
                }
                None
            }
            _ => {
                let nodes: Vec<(NodeId, String)> =
                    self.frames.iter().map(|frame| (frame.node, frame.path.clone())).collect();
                nodes.into_iter().find(|(node, _)| activated(cx, *node, event)).map(|(_, path)| path)
            }
        }
    }

    // Returns a frame's opacity, full for the shown capture and brighter on hover.
    fn strength(&self, frame: &Frame) -> f32 {
        match (self.current.as_deref() == Some(frame.path.as_str()), frame.hovered) {
            (true, _) => 1.0,
            (false, true) => HOVERED,
            (false, false) => DIM,
        }
    }

    // Plants the frames again when the window of captures changed, then rings and names the shown one.
    fn lay(&mut self, cx: &mut Cx) {
        let total = self.items.len();
        let room = if self.width > 0.0 { fits(self.width) } else { MOST };
        let range = if total > 1 { window(total, self.index.min(total - 1), room) } else { 0..0 };
        let wanted: Vec<MediaItem> = self.items[range].to_vec();
        let current = self.items.get(self.index).map(|item| item.path.clone());
        let same = |item: &MediaItem, frame: &Frame| item.path == frame.path;
        let kept =
            wanted.len() == self.frames.len() && wanted.iter().zip(&self.frames).all(|(item, frame)| same(item, frame));
        if !kept {
            let gone: Vec<NodeId> = self.frames.drain(..).map(|frame| frame.node).collect();
            let sources: Vec<_> = wanted.iter().map(|item| tile_picture(cx.ui, item)).collect();
            let Some(scene) = cx.scene() else {
                return;
            };
            for node in gone {
                scene.remove(node);
            }
            scene.set_style(self.node, strip_style(!wanted.is_empty()));
            let size = (Dim::Px(WIDTH), Dim::Px(HEIGHT));
            for (item, source) in wanted.iter().zip(sources) {
                let node =
                    put(scene, self.node, Content::Box(frame_look(false)), Style { size, shrink: 0.0, ..flow() });
                scene.set_input(node, pressable(Focus::Stop, false));
                if let Some(source) = source {
                    let inner = put(scene, node, Content::Group, filled());
                    scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_KEY)));
                    scene.set_input(inner, Input { hit: Hit::None, ..Input::default() });
                    let look = ImageLook { fit: Fit::Cover, thumb: true, ..ImageLook::of(source) };
                    put(scene, inner, Content::Image(look), filled());
                }
                let (path, name) = (item.path.clone(), item.name.clone());
                self.frames.push(Frame { path, name, node, hovered: false });
            }
            self.current = None;
        }
        if self.current == current {
            return;
        }
        self.current = current;
        let looks: Vec<(NodeId, bool, f32, String)> = self
            .frames
            .iter()
            .map(|frame| {
                let on = self.current.as_deref() == Some(frame.path.as_str());
                (
                    frame.node,
                    on,
                    self.strength(frame),
                    tv("gallery.tile.open", &[("name", Arg::Text(frame.name.clone()))]),
                )
            })
            .collect();
        if let Some(scene) = cx.scene() {
            for (node, on, strength, name) in looks {
                scene.set_content(node, Content::Box(frame_look(on)));
                scene.set(node, Property::Opacity, strength);
                scene.set_access(node, Access { current: on, ..Access::new(Role::Button, &name) });
            }
        }
    }
}

// ------------ Viewer Buttons ------------
// The Delete button for one capture or many, which asks first: a small red button in the selection bar, an icon
// button in the viewer's header that turns red on hover.

// Returns the look of the viewer's Delete button, which turns red on hover.
fn delete_look() -> IconLook {
    let ink = Ink { rest: white(0.45), hover: DANGER_SOFT };
    IconLook {
        side: 34.0,
        radius: RADIUS_TILE,
        fill: CLEAR,
        hover_fill: Color { a: 0.15, ..RED },
        ink,
        press_scale: None,
    }
}

// ------------ Delete Capture Button ------------
// It asks first; once confirmed it spins while the files go to the Recycle Bin, and tells its owner how many went.

enum Face {
    Action(ActionButton),
    Icon(IconButton),
}

pub(super) struct DeleteButton {
    face: Face,
    paths: Vec<String>,
    token: u64,
    pending: bool,
}

impl DeleteButton {
    // Plants the small red Delete button of the selection bar for the given captures.
    pub fn plant(cx: &mut Cx, parent: NodeId, paths: Vec<String>) -> DeleteButton {
        let button = ActionButton::plant(cx, parent, ButtonProps::default());
        DeleteButton::wear(cx, Face::Action(button), paths)
    }

    // Plants the viewer header's Delete icon button, with no captures yet.
    fn in_viewer(cx: &mut Cx, parent: NodeId) -> DeleteButton {
        let button =
            IconButton::plant(cx, parent, IconButtonProps { look: delete_look(), ..IconButtonProps::default() });
        DeleteButton::wear(cx, Face::Icon(button), Vec::new())
    }

    // Gives a planted face its own reply number and draws it.
    fn wear(cx: &mut Cx, face: Face, paths: Vec<String>) -> DeleteButton {
        let token = ask(cx);
        let mut delete = DeleteButton { face, paths, token, pending: false };
        delete.dress(cx);
        delete
    }

    // Sets the captures the button deletes and redraws it.
    pub fn set(&mut self, cx: &mut Cx, paths: Vec<String>) {
        self.paths = paths;
        self.dress(cx);
    }

    // Asks to delete when the button is pressed and tells whether it was.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let pressed = match &mut self.face {
            Face::Action(button) => button.event(cx, event).is_some(),
            Face::Icon(button) => button.event(cx, event).is_some(),
        };
        if pressed {
            self.ask(cx);
        }
        pressed
    }

    // Opens the confirm dialog that deletes the captures, unless there are none or a delete is running.
    pub fn ask(&mut self, cx: &mut Cx) {
        let count = self.paths.len();
        if count == 0 || self.pending {
            return;
        }
        let (token, paths) = (self.token, self.paths.clone());
        let message = if count == 1 { t("gallery.delete.messageOne") } else { t("gallery.delete.messageMany") };
        let confirm = Confirm {
            title: tv("gallery.delete.title", &[("count", Arg::Number(count as f64))]),
            message,
            confirm_label: Some(t("common.delete")),
            cancel_label: None,
            danger: true,
            on_confirm: Rc::new(move |cx, _| start_delete(cx, token, paths.clone())),
        };
        store::open_confirm(cx.stores, confirm);
    }

    // Picks up the delete's start and end, spinning meanwhile, and returns how many files went once done.
    pub fn settled(&mut self, cx: &mut Cx) -> Option<usize> {
        let answers = cx.ui.slot::<Answers>();
        let started = answers.started.remove(&self.token);
        let deleted = answers.deleted.remove(&self.token);
        if started {
            self.pending = true;
        }
        if deleted.is_some() {
            self.pending = false;
        }
        if started || deleted.is_some() {
            self.dress(cx);
        }
        deleted
    }

    // Drops the button's replies and removes it from the page.
    pub fn remove(self, cx: &mut Cx) {
        forget(cx, self.token);
        match self.face {
            Face::Action(button) => button.remove(cx),
            Face::Icon(button) => button.remove(cx),
        }
    }

    // Draws the button, spinning and off while a delete runs and off when there is nothing to delete.
    fn dress(&mut self, cx: &mut Cx) {
        let (shape, spin) = if self.pending { (LOADER_2, true) } else { (TRASH_2, false) };
        let (disabled, label) = (self.pending || self.paths.is_empty(), t("common.delete"));
        match &mut self.face {
            Face::Action(button) => {
                let icon = Some(Icon { shape, size: 14.0, spin });
                let (variant, size) = (Variant::Danger, Size::Sm);
                button.set(cx, ButtonProps { label, variant, size, icon, disabled, ..ButtonProps::default() });
            }
            Face::Icon(button) => {
                let icon = Some(Icon { shape, size: 16.0, spin });
                button.set(
                    cx,
                    IconButtonProps { label, icon, disabled, look: delete_look(), ..IconButtonProps::default() },
                );
            }
        }
    }
}

// ------------ Clip Player ------------
// The capture viewer's clip player: the playing clip with sound under its own bar of controls.

const VOLUME_WIDTH: f32 = 72.0;
const SEEK_STEP_MS: u32 = 5000;
const MIN_CUT_MS: u32 = 500;
const BAR_IDLE_MS: u64 = 2500;
const BAR_FADE_MS: u32 = 300;

// ------------ The Clip Player ------------
// Plays at once at full volume; the bar fades a while after the pointer leaves a playing clip and returns on focus.
// It asks for frames only while playing, and a clip whose graphics device was lost reopens at the same place.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipOut {
    Shown { w: u32, h: u32 },
    Timed(u32),
    CannotPlay,
}

// Formats a time as minutes and seconds, adding hours when there are any.
fn clock(ms: u32) -> String {
    let total = (f64::from(ms) / 1000.0).floor() as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

// Tells whether a clip with a known length has reached its end.
fn ended(position: u32, duration: u32) -> bool {
    duration > 0 && position >= duration
}

pub struct ClipPlayer {
    pub node: NodeId,
    stage: NodeId,
    path: PathBuf,
    player: Option<PlayerId>,
    video: VideoId,
    bar: NodeId,
    play: IconButton,
    time: NodeId,
    scrub: Slider,
    mute: IconButton,
    volume: Slider,
    cut: Option<IconButton>,
    cut_from: Option<u32>,
    level: f32,
    muted: bool,
    pointed: bool,
    within: bool,
    bar_shown: bool,
    hide_timer: Option<u32>,
    wanted: bool,
    resting: bool,
    lost: bool,
    ticking: bool,
    position: u32,
    duration: u32,
    draft: Option<u32>,
    shown: String,
}

// Builds the play or pause button's props for whether the clip plays.
fn play_props(playing: bool) -> IconButtonProps {
    let (label, shape) = if playing { (t("common.pause"), PAUSE) } else { (t("gallery.viewer.play"), PLAY) };
    let look = IconLook {
        side: 30.0,
        radius: RADIUS_KEY,
        fill: white(0.0),
        hover_fill: white(0.12),
        ink: Ink { rest: white(0.9), hover: white(1.0) },
        press_scale: None,
    };
    let icon = Some(Icon { shape, size: 16.0, spin: false });
    IconButtonProps { label, icon, look, ..IconButtonProps::default() }
}

// Builds the mute or unmute button's props for whether the clip is silent.
fn mute_props(silent: bool) -> IconButtonProps {
    let (key, shape) = if silent { ("gallery.viewer.unmute", VOLUME_X) } else { ("gallery.viewer.mute", VOLUME_2) };
    let label = t(key);
    let look = IconLook {
        side: 24.0,
        radius: RADIUS_KEY,
        fill: white(0.0),
        hover_fill: white(0.12),
        ink: Ink { rest: white(0.7), hover: white(1.0) },
        press_scale: None,
    };
    let icon = Some(Icon { shape, size: 15.0, spin: false });
    IconButtonProps { label, icon, look, ..IconButtonProps::default() }
}

// Builds the cut button's props: it marks where the cut starts, then where it ends.
fn cut_props(started: bool) -> IconButtonProps {
    let label = t(if started { "gallery.viewer.cutEnd" } else { "gallery.viewer.cutStart" });
    let ink = Ink { rest: white(if started { 1.0 } else { 0.7 }), hover: white(1.0) };
    let look = IconLook {
        side: 24.0,
        radius: RADIUS_KEY,
        fill: white(if started { 0.16 } else { 0.0 }),
        hover_fill: white(0.12),
        ink,
        press_scale: None,
    };
    let icon = Some(Icon { shape: SCISSORS, size: 15.0, spin: false });
    IconButtonProps { label, icon, look, ..IconButtonProps::default() }
}

// Returns the dark fade behind the control bar.
fn bar_look() -> BoxLook {
    let fill = Fill::Linear { angle: 0.0, stops: vec![(0.0, black(0.6)), (1.0, CLEAR)] };
    BoxLook { fill, ..BoxLook::default() }
}

// Plants a column that holds a slider, fixed width when given and growing otherwise.
fn holder(scene: &mut Scene, parent: NodeId, width: Option<f32>) -> NodeId {
    let node = scene.add(parent, Content::Group);
    let size = (width.map_or(Dim::Auto, Dim::Px), Dim::Auto);
    let grow = if width.is_some() { 0.0 } else { 1.0 };
    let style =
        Style { direction: Direction::Column, size, grow, shrink: 0.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() };
    scene.set_style(node, style);
    node
}

impl ClipPlayer {
    // Opens the clip and starts it playing at full volume under its control bar, with a cut button when it may be cut.
    pub fn open(cx: &mut Cx, parent: NodeId, path: &Path, name: &str, cuttable: bool) -> ClipPlayer {
        let player = player::open(cx.ui, path);
        let video = player::video(cx.ui, player).unwrap_or_default();
        player::volume(cx.ui, player, 1.0);
        player::play(cx.ui, player);
        let (stage, node, bar, controls, time, scrub_at, sound_at, volume_at, cut_at) = match cx.scene() {
            Some(scene) => {
                let stage = put(scene, parent, Content::Group, filled());
                scene.set_input(stage, Input { hit: Hit::Box, ..Input::default() });
                let look = VideoLook { video, fit: Fit::Contain, at: (0.5, 0.5), radius: Corners::all(FRAME_RADIUS) };
                let node = scene.add(stage, Content::Video(look));
                scene.set_style(node, filled());
                scene.set_input(node, Input { hit: Hit::Box, focus: Focus::Stop, ..Input::default() });
                scene.set_access(node, Access::new(Role::Image, name));
                let bar = scene.add(stage, Content::Box(bar_look()));
                let inset = Edges { top: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
                let style = Style {
                    position: Position::Absolute,
                    inset,
                    direction: Direction::Row,
                    align: Align::Center,
                    gap: (10.0, 0.0),
                    padding: Edges { top: 18.0, right: 14.0, bottom: 10.0, left: 10.0 },
                    ..Style::default()
                };
                scene.set_style(bar, style);
                let controls = put(scene, bar, Content::Group, Style { shrink: 0.0, ..flow() });
                let time = put(scene, bar, plain_text(), Style { shrink: 0.0, ..flow() });
                let scrub_at = holder(scene, bar, None);
                let sound_at = put(scene, bar, Content::Group, Style { shrink: 0.0, ..flow() });
                let volume_at = holder(scene, bar, Some(VOLUME_WIDTH));
                let cut_at = put(scene, bar, Content::Group, Style { shrink: 0.0, ..flow() });
                (stage, node, bar, controls, time, scrub_at, sound_at, volume_at, cut_at)
            }
            None => (parent, parent, parent, parent, parent, parent, parent, parent, parent),
        };
        let play = IconButton::plant(cx, controls, play_props(true));
        let scrub = Slider::plant(cx, scrub_at, SliderProps { compact: true, ..SliderProps::default() });
        let mute = IconButton::plant(cx, sound_at, mute_props(false));
        let volume = Slider::plant(cx, volume_at, SliderProps { compact: true, ..SliderProps::default() });
        let cut = cuttable.then(|| IconButton::plant(cx, cut_at, cut_props(false)));
        let mut clip = ClipPlayer {
            node,
            stage,
            path: path.to_path_buf(),
            player: Some(player),
            video,
            bar,
            play,
            time,
            scrub,
            mute,
            volume,
            cut,
            cut_from: None,
            level: 1.0,
            muted: false,
            pointed: false,
            within: false,
            bar_shown: true,
            hide_timer: None,
            wanted: true,
            resting: false,
            lost: false,
            ticking: false,
            position: 0,
            duration: 0,
            draft: None,
            shown: String::new(),
        };
        clip.sync(cx);
        clip
    }

    // Tells whether the given node is the clip or one of its controls.
    pub fn holds(&self, focused: NodeId) -> bool {
        [self.node, self.play.node, self.scrub.node, self.mute.node, self.volume.node].contains(&focused)
            || self.cut.as_ref().is_some_and(|cut| cut.node == focused)
    }

    // Pauses the clip while the window rests and picks up again after, reopening it if its device was lost.
    pub fn rest(&mut self, cx: &mut Cx, resting: bool) {
        if resting == self.resting {
            return;
        }
        self.resting = resting;
        match (self.player, resting) {
            (Some(player), true) => player::pause(cx.ui, player),
            (Some(player), false) if self.wanted => player::play(cx.ui, player),
            (None, false) => self.reopen(cx),
            _ => {}
        }
        self.sync(cx);
    }

    // Handles playback, the bar, arrow seeks and controls, reporting the first frame and the clip's length.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ClipOut> {
        match event {
            Event::Video { video, state } if *video == self.video && self.player.is_some() => {
                return self.told(cx, *state);
            }
            Event::Frame(_) if self.ticking => return self.tick(cx),
            Event::Hover { node, on } if *node == self.stage => {
                self.pointed = *on;
                self.reveal(cx);
                return None;
            }
            Event::Timer(id) if self.hide_timer == Some(*id) => {
                self.hide_timer = None;
                if !self.keeps_bar() {
                    self.fade_bar(cx, false);
                }
                return None;
            }
            Event::Focus { node, .. } => {
                self.within = (*node).is_some_and(|node| self.holds(node));
                self.reveal(cx);
            }
            Event::Key(key) if key.down && (key.vk == VK_LEFT || key.vk == VK_RIGHT) && self.nudges(cx) => {
                self.nudge(cx, key.vk == VK_RIGHT);
                return None;
            }
            _ if activated(cx, self.node, event) => {
                self.toggle(cx);
                return None;
            }
            _ => {}
        }
        if self.play.event(cx, event).is_some() {
            self.toggle(cx);
            return None;
        }
        if self.mute.event(cx, event).is_some() {
            if self.level <= 0.0 {
                (self.level, self.muted) = (1.0, false);
            } else {
                self.muted = !self.muted;
            }
            self.loudness(cx);
            self.sync(cx);
            return None;
        }
        match self.scrub.event(cx, event) {
            Some(SliderOut::Draft(draft)) => {
                self.draft = draft.map(|ms| ms.max(0.0) as u32);
                self.sync(cx);
            }
            Some(SliderOut::Commit(ms)) => self.seek(cx, ms.max(0.0) as u32),
            None => {}
        }
        if let Some(SliderOut::Draft(Some(level)) | SliderOut::Commit(level)) = self.volume.event(cx, event) {
            (self.level, self.muted) = (level, false);
            self.loudness(cx);
            self.sync(cx);
        }
        if self.cut.as_mut().is_some_and(|cut| cut.event(cx, event).is_some()) {
            self.mark_cut(cx);
        }
        None
    }

    // Stops the frames, closes the player and removes the clip from the page.
    pub fn close(mut self, cx: &mut Cx) {
        self.frames(cx, false);
        if let Some(player) = self.player.take() {
            player::close(cx.ui, player);
        }
        self.play.remove(cx);
        self.mute.remove(cx);
        if let Some(cut) = self.cut.take() {
            cut.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.stage);
        }
    }

    // Marks the cut's start at the playback position, or its end, then saves the part between as a new clip.
    fn mark_cut(&mut self, cx: &mut Cx) {
        let at = self.position;
        let Some(from) = self.cut_from.take() else {
            self.cut_from = Some(at);
            if let Some(cut) = self.cut.as_mut() {
                cut.set(cx, cut_props(true));
            }
            return;
        };
        if let Some(cut) = self.cut.as_mut() {
            cut.set(cx, cut_props(false));
        }
        let (start, end) = (from.min(at), from.max(at));
        if end.saturating_sub(start) < MIN_CUT_MS {
            return;
        }
        let path = self.path.to_string_lossy().to_string();
        trim_clip(cx, &path, start, end, |cx, _, done| {
            if done.ok {
                let notice = store::Notice::new(store::NotifType::Success, t("gallery.viewer.cutSaved"), String::new());
                cx.stores.notifications.toast(notice, crate::views::text::now_ms());
            }
        });
    }

    // Returns the volume the clip plays at, zero while muted.
    fn audible(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.level
        }
    }

    // Applies the current volume to the player.
    fn loudness(&mut self, cx: &mut Cx) {
        if let Some(player) = self.player {
            player::volume(cx.ui, player, self.audible());
        }
    }

    // Tells whether the arrow keys should seek, which is while the focus is on the clip but not on a slider.
    fn nudges(&self, cx: &mut Cx) -> bool {
        let focused = cx.scene().and_then(|scene| focus::focused(scene));
        let sliding = focused.is_some_and(|node| node == self.scrub.node || node == self.volume.node);
        !sliding && focused.is_some_and(|node| self.holds(node))
    }

    // Seeks five seconds forward or back, staying within the clip's length.
    fn nudge(&mut self, cx: &mut Cx, forward: bool) {
        if self.duration == 0 {
            return;
        }
        let at = if forward {
            self.position.saturating_add(SEEK_STEP_MS).min(self.duration)
        } else {
            self.position.saturating_sub(SEEK_STEP_MS)
        };
        self.seek(cx, at);
    }

    // Tells whether the bar must stay, which is while paused, pointed at or focused.
    fn keeps_bar(&self) -> bool {
        !self.wanted || self.pointed || self.within
    }

    // Shows the bar while it must stay, else starts the timer that fades it out.
    fn reveal(&mut self, cx: &mut Cx) {
        if self.keeps_bar() {
            self.hide_timer = None;
            self.fade_bar(cx, true);
        } else if self.bar_shown && self.hide_timer.is_none() {
            self.hide_timer = Some(cx.timer(Duration::from_millis(BAR_IDLE_MS)));
        }
    }

    // Fades the bar in or out, doing nothing when it already is.
    fn fade_bar(&mut self, cx: &mut Cx, shown: bool) {
        if shown == self.bar_shown {
            return;
        }
        self.bar_shown = shown;
        if let Some(scene) = cx.scene() {
            scene.animate(self.bar, &[(Property::Opacity, if shown { 1.0 } else { 0.0 })], css(BAR_FADE_MS));
        }
    }

    // Reports the clip's size on its first frame, and closes it when its graphics device was lost.
    fn told(&mut self, cx: &mut Cx, state: VideoState) -> Option<ClipOut> {
        match state {
            VideoState::FirstFrame { w, h } => {
                self.read(cx);
                self.sync(cx);
                Some(ClipOut::Shown { w, h })
            }
            VideoState::Failed(VideoError::DeviceLost) => {
                if let Some(player) = self.player.take() {
                    player::close(cx.ui, player);
                }
                self.lost = true;
                self.sync(cx);
                None
            }
            VideoState::Failed(VideoError::CannotPlay) => Some(ClipOut::CannotPlay),
            VideoState::Failed(_) | VideoState::Released => None,
        }
    }

    // Reads the playback position each frame, stops at the end and reports the length once it is known.
    fn tick(&mut self, cx: &mut Cx) -> Option<ClipOut> {
        let (before, wanted) = (self.duration, self.wanted);
        self.read(cx);
        if ended(self.position, self.duration) {
            self.wanted = false;
        }
        match self.duration != before || self.wanted != wanted {
            true => self.sync(cx),
            false => self.follow(cx),
        }
        (self.duration != before && self.duration > 0).then_some(ClipOut::Timed(self.duration))
    }

    // Reads the player's position and length.
    fn read(&mut self, cx: &mut Cx) {
        if let Some(player) = self.player {
            self.position = player::position_ms(cx.ui, player);
            self.duration = player::duration_ms(cx.ui, player);
        }
    }

    // Pauses or plays the clip, reopening a lost one and starting over from the end.
    fn toggle(&mut self, cx: &mut Cx) {
        if self.wanted {
            self.wanted = false;
            if let Some(player) = self.player {
                player::pause(cx.ui, player);
            }
        } else {
            self.wanted = true;
            if self.player.is_none() {
                self.reopen(cx);
            }
            if let Some(player) = self.player {
                if ended(self.position, self.duration) {
                    self.position = 0;
                    player::seek(cx.ui, player, 0);
                }
                if !self.resting {
                    player::play(cx.ui, player);
                }
            }
        }
        self.sync(cx);
    }

    // Moves the clip to the given time and drops any drag in progress.
    fn seek(&mut self, cx: &mut Cx, ms: u32) {
        self.draft = None;
        self.position = ms;
        if let Some(player) = self.player {
            player::seek(cx.ui, player, ms);
        }
        self.sync(cx);
    }

    // Opens a clip again after its device was lost, at the same place and volume, doing nothing otherwise.
    fn reopen(&mut self, cx: &mut Cx) {
        if !self.lost {
            return;
        }
        self.lost = false;
        let player = player::open(cx.ui, &self.path);
        self.video = player::video(cx.ui, player).unwrap_or_default();
        player::volume(cx.ui, player, self.audible());
        if self.position > 0 {
            player::seek(cx.ui, player, self.position);
        }
        if self.wanted && !self.resting {
            player::play(cx.ui, player);
        }
        self.player = Some(player);
        let look =
            VideoLook { video: self.video, fit: Fit::Contain, at: (0.5, 0.5), radius: Corners::all(FRAME_RADIUS) };
        if let Some(scene) = cx.scene() {
            scene.set_content(self.node, Content::Video(look));
        }
    }

    // Starts or stops asking for frames, doing nothing when already so.
    fn frames(&mut self, cx: &mut Cx, on: bool) {
        if on != self.ticking {
            self.ticking = on;
            cx.frames(on);
        }
    }

    // Asks for frames only while playing and brings every control up to date.
    fn sync(&mut self, cx: &mut Cx) {
        let ticking = self.wanted && !self.resting && self.player.is_some();
        self.frames(cx, ticking);
        self.play.set(cx, play_props(self.wanted));
        self.follow(cx);
        self.mute.set(cx, mute_props(self.audible() <= 0.0));
        let volume = SliderProps {
            min: 0.0,
            max: 1.0,
            step: 0.01,
            value: self.audible(),
            aria: Some(t("gallery.viewer.volume")),
            compact: true,
            ..SliderProps::default()
        };
        self.volume.set(cx, volume);
    }

    // Updates the time text and the seek bar for the current or dragged position.
    fn follow(&mut self, cx: &mut Cx) {
        let at = self.draft.unwrap_or(self.position);
        let text = format!("{} / {}", clock(at), clock(self.duration));
        if text != self.shown {
            let look = label(&text, sans(11.5, 500), white(0.85));
            if let Some(scene) = cx.scene() {
                scene.set_content(self.time, Content::Text(TextLook { tabular: true, ..look }));
            }
            self.shown = text;
        }
        let scrub = SliderProps {
            min: 0.0,
            max: self.duration.max(1) as f32,
            step: 1.0,
            value: self.position.min(self.duration.max(1)) as f32,
            disabled: self.duration == 0,
            aria: Some(t("gallery.viewer.seek")),
            compact: true,
            ..SliderProps::default()
        };
        self.scrub.set(cx, scrub);
        self.reveal(cx);
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Gallery Tests ------------
    // Which body the page shows, when opening it lists the captures, and a day's heading.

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

    // ------------ Gallery Helpers Tests ------------
    // The filters, game chips, day paths, the Shift-click run, the viewer's fallback, tile pictures and nearness, the
    // scroll watch letting go, and a value cleared on its own timer.

    fn item(path: &str, kind: MediaKind, game: Option<&str>, taken_at: f64) -> MediaItem {
        let (path, name, game_id) = (path.to_string(), path.to_string(), game.map(str::to_string));
        let (favourite, duration_ms) = (path.starts_with('a'), None);
        let (thumb_path, read_only) = (None, false);
        let size_bytes = 0.0;
        MediaItem { path, kind, game_id, name, size_bytes, taken_at, thumb_path, favourite, duration_ms, read_only }
    }

    fn library() -> Vec<MediaItem> {
        let day = 86_400_000.0;
        vec![
            item("a.png", MediaKind::Screenshot, Some("wuwa"), 3.0 * day + 1000.0),
            item("b.mp4", MediaKind::Clip, Some("wuwa"), 3.0 * day),
            item("c.png", MediaKind::Screenshot, Some("zzz"), 2.0 * day),
            item("d.mp4", MediaKind::Clip, None, 2.0 * day - 1000.0),
        ]
    }

    #[test]
    fn the_filters_pick_by_kind_game_and_favourite() {
        let paths = |kind, game, favourites| {
            let filters = Filters { kind, game, favourites };
            filtered(&library(), filters).into_iter().map(|item| item.path).collect::<Vec<_>>()
        };
        assert_eq!(paths(KindFilter::All, None, false).len(), 4);
        assert_eq!(paths(KindFilter::Clip, None, false), ["b.mp4", "d.mp4"]);
        assert_eq!(paths(KindFilter::Screenshot, Some("wuwa"), false), ["a.png"]);
        assert_eq!(paths(KindFilter::All, Some("zzz"), false), ["c.png"]);
        assert!(paths(KindFilter::Clip, Some("zzz"), false).is_empty());
        assert_eq!(paths(KindFilter::All, None, true), ["a.png"]);
        assert!(paths(KindFilter::Clip, None, true).is_empty());
    }

    #[test]
    fn a_chip_stands_for_each_game_with_captures_and_counts_what_the_filters_let_through() {
        let all = library();
        assert_eq!(game_counts(&all, KindFilter::All, false), [(GameId::Wuwa, 2), (GameId::Zzz, 1)]);
        assert_eq!(game_counts(&all, KindFilter::Clip, false), [(GameId::Wuwa, 1), (GameId::Zzz, 0)]);
        assert_eq!(game_counts(&all, KindFilter::All, true), [(GameId::Wuwa, 1), (GameId::Zzz, 0)]);
        assert!(game_counts(&[], KindFilter::All, false).is_empty());
    }

    #[test]
    fn a_days_paths_cover_every_filtered_capture_and_a_run_goes_either_way() {
        let all = library();
        let days = day_paths(&all);
        assert_eq!(days.values().map(Vec::len).sum::<usize>(), 4);
        assert!(days.values().all(|paths| !paths.is_empty()));
        assert_eq!(run_between(&all, "c.png", "a.png").unwrap(), ["a.png", "b.mp4", "c.png"]);
        assert_eq!(run_between(&all, "b.mp4", "d.mp4").unwrap(), ["b.mp4", "c.png", "d.mp4"]);
        assert!(run_between(&all, "gone.png", "a.png").is_none());
    }

    #[test]
    fn the_viewer_falls_back_to_the_capture_now_at_its_place_or_closes() {
        let all = library();
        assert_eq!(fallback(&all, "c.png", 0), (Some("c.png".to_string()), 2));
        assert_eq!(fallback(&all, "gone.png", 1), (Some("b.mp4".to_string()), 1));
        assert_eq!(fallback(&all, "gone.png", 9), (Some("d.mp4".to_string()), 9));
        assert_eq!(fallback(&[], "gone.png", 2), (None, 2));
    }

    #[test]
    fn a_tile_takes_the_thumbnail_then_the_file_and_a_clip_its_still() {
        let (open, shut) = (|_: &Path| true, |_: &Path| false);
        let clip = item("C:/Shots/a.mp4", MediaKind::Clip, None, 0.0);
        let thumbed = MediaItem { thumb_path: Some("C:/t.jpg".to_string()), ..clip.clone() };
        assert_eq!(tile_pick(&thumbed, open), Some(Pick::File(PathBuf::from("C:/t.jpg"))));
        assert_eq!(tile_pick(&thumbed, shut), None);
        assert_eq!(tile_pick(&clip, open), Some(Pick::Still(PathBuf::from("C:/Shots/a.mp4"))));
        let shot = MediaItem { kind: MediaKind::Screenshot, ..clip.clone() };
        assert_eq!(tile_pick(&shot, open), Some(Pick::File(PathBuf::from("C:/Shots/a.mp4"))));
        assert_eq!(tile_pick(&shot, shut), None);
        assert_eq!(tile_pick(&clip, |path: &Path| path.ends_with("t.jpg")), None);
    }

    #[test]
    fn a_tile_is_near_within_the_margin_of_either_edge() {
        let view = Rect { x: 0.0, y: 100.0, w: 800.0, h: 500.0 };
        let tile = |y: f32| Rect { x: 0.0, y, w: 200.0, h: 112.0 };
        assert!(near(tile(300.0), view, 200.0) && near(tile(800.0), view, 200.0));
        assert!(!near(tile(800.5), view, 200.0));
        assert!(near(tile(-212.0), view, 200.0) && !near(tile(-213.0), view, 200.0));
        assert!(!near(tile(700.0), view, 0.0));
    }

    #[test]
    fn the_watch_tells_a_move_and_lets_go_once_still() {
        assert_eq!(watch_step(None, 0.0, 0), (true, 0));
        assert_eq!(watch_step(Some(0.0), 40.0, 1), (true, 0));
        assert_eq!(watch_step(Some(40.0), 40.0, 0), (false, 1));
        assert_eq!(watch_step(Some(40.0), 40.0, 1), (false, QUIET_FRAMES));
        assert_eq!(watch_step(Some(1.0), 1.0, u8::MAX), (false, u8::MAX));
    }

    #[test]
    fn a_value_clears_only_on_its_own_timer() {
        let mut notice = AutoClear { value: Some("Locked."), timer: Some(7) };
        assert!(!notice.event(&Event::Timer(6)) && notice.get() == Some(&"Locked."));
        assert!(notice.event(&Event::Timer(7)) && notice.get().is_none());
        assert!(!notice.event(&Event::Timer(7)) && AutoClear::<u8>::default().get().is_none());
    }

    // ------------ Clip Player Tests ------------
    // The clock reads minutes and hours, and a clip has ended once it reaches its length.

    #[test]
    fn the_clock_reads_minutes_and_hours_and_a_clip_ends_at_its_length() {
        assert_eq!([clock(0), clock(59_999), clock(83_250), clock(3_725_000)], ["0:00", "0:59", "1:23", "1:02:05"]);
        assert!(ended(60_000, 60_000) && ended(60_001, 60_000));
        assert!(!ended(59_999, 60_000) && !ended(0, 0));
    }
}

#[cfg(test)]
mod media_viewer_tests {
    use super::*;

    // ------------ Capture Viewer Tests ------------
    // The neighbours and the capture shown after a delete, the ones warmed ahead, the picture's fitted size and box,
    // the frame a poster gives it, the line under the game's name and the filmstrip's window.

    fn item(path: &str) -> MediaItem {
        MediaItem {
            path: path.to_string(),
            kind: MediaKind::Screenshot,
            game_id: Some("wuwa".to_string()),
            name: path.to_string(),
            size_bytes: 0.0,
            taken_at: 0.0,
            thumb_path: None,
            favourite: false,
            duration_ms: None,
            read_only: false,
        }
    }

    #[test]
    fn neighbours_wrap_and_a_delete_shows_the_next_or_the_one_before() {
        let items: Vec<MediaItem> = ["a", "b", "c"].iter().map(|path| item(path)).collect();
        let first = place_of(&items, "a").unwrap();
        assert_eq!((first.index, first.prev.as_str(), first.next.as_str()), (0, "c", "b"));
        assert_eq!(first.after_delete.as_deref(), Some("b"));
        let last = place_of(&items, "c").unwrap();
        assert_eq!((last.next.as_str(), last.after_delete.as_deref()), ("a", Some("b")));
        let gone = place_of(&items, "zzz").unwrap();
        assert_eq!(gone.index, 0);
        let alone = place_of(&items[..1], "a").unwrap();
        assert_eq!((alone.prev.as_str(), alone.next.as_str(), alone.after_delete), ("a", "a", None));
        assert!(place_of(&[], "a").is_none());
    }

    #[test]
    fn the_picture_shrinks_into_its_room_but_never_grows() {
        assert_eq!(fit((1920, 1080), (960.0, 1000.0)), (960.0, 540.0));
        assert_eq!(fit((1080, 1920), (960.0, 960.0)), (540.0, 960.0));
        assert_eq!(fit((640, 360), (960.0, 960.0)), (640.0, 360.0));
        assert_eq!(fit((640, 360), (0.0, 0.0)), (0.0, 0.0));
        assert_eq!(fit((0, 0), (10.0, 10.0)), (1.0, 1.0));
    }

    #[test]
    fn the_line_leaves_out_what_is_unknown_and_gives_clips_their_length() {
        assert_eq!(details("Today 21:04", None, None, 0.0), "Today 21:04");
        let shot = details("Today 21:04", Some((2560, 1440)), None, 4_100_000.0);
        assert_eq!(shot, format!("Today 21:04 · 2560 × 1440 · {}", fmt_bytes(4_100_000.0)));
        let clip = details("Today 19:40", Some((1920, 1080)), Some(42_000.0), 0.0);
        assert_eq!(clip, "Today 19:40 · 1920 × 1080 · 0:42");
    }

    #[test]
    fn the_filmstrip_holds_what_fits_with_the_shown_one_in_the_middle_where_it_can_be() {
        assert_eq!((fits(0.0), fits(300.0), fits(1280.0)), (1, 2, 9));
        assert_eq!(window(248, 0, 9), 0..9);
        assert_eq!(window(248, 20, 9), 16..25);
        assert_eq!(window(248, 247, 9), 239..248);
        assert_eq!(window(3, 1, 9), 0..3);
        assert_eq!(window(10, 5, 4), 3..7);
    }

    #[test]
    fn the_neighbours_ahead_are_warmed_first_then_the_one_behind() {
        assert_eq!(warm_order(10, 4, true), [5, 3, 6]);
        assert_eq!(warm_order(10, 4, false), [3, 5, 2]);
        assert_eq!(warm_order(10, 0, false), [9, 1, 8]);
        assert_eq!(warm_order(10, 9, true), [0, 8, 1]);
        assert_eq!(warm_order(3, 0, true), [1, 2]);
        assert_eq!(warm_order(2, 1, true), [0]);
        assert!(warm_order(1, 0, true).is_empty() && warm_order(0, 0, true).is_empty());
    }

    #[test]
    fn a_poster_shapes_the_frame_until_the_picture_is_known_and_the_box_is_the_rooms() {
        let room = (960.0, 960.0);
        assert_eq!(frame_size(None, Some((320, 180)), room), (960.0, 540.0));
        assert_eq!(frame_size(Some((640, 360)), Some((320, 180)), room), (640.0, 360.0));
        assert_eq!(frame_size(None, None, room), room);
        assert_eq!(picture_box(Some((640, 360)), room), (640.0, 360.0));
        assert_eq!(picture_box(Some((1920, 1080)), room), room);
        assert_eq!(picture_box(None, room), room);
    }
}
