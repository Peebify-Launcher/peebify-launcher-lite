// ------------ Gallery Helpers ------------
// What the gallery and the overlay's Captures tab share: the filter rules, capture tiles and their pictures,
// the favourite button, a watch on a scrolling viewport, a value that clears itself, and the clip player.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role};
use peebify_ui::image::{self, Fit, ImageLook, Source};
use peebify_ui::look::{
    Align, BoxLook, Clip, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow,
};
use peebify_ui::look::{Border, Sides, Style};
use peebify_ui::path::PathLook;
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Motion;
use peebify_ui::text::{Font, TextLook};
use peebify_ui::thread::Ui;
use peebify_ui::video;
use peebify_ui::{scroll, window, Color, Rect};

use crate::backend::system::fs_util::ui_may_open;
use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{Hint, HintProps, IconButton, IconButtonProps, IconLook, Placement};
use crate::views::components::ui::{activated, flow, glyph, ink_to, label, lit, pad, plain_text, plant_icon, plate};
use crate::views::components::ui::{pressable, Icon, Ink};
use crate::views::data::games::{game_meta, GameId};
use crate::views::lib::custom_media::{icon_fallback, icon_src_for};
use crate::views::lib::format::fmt_duration;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{CHECK, COPY, FILM, IMAGE, PLAY, STAR, TRASH_2};
use crate::views::lib::ipc::MediaSlice;
use crate::views::lib::ipc_overlay::{MediaItem, MediaKind};
use crate::views::lib::motion::css;
use crate::views::lib::playtime::group_by_day;
use crate::views::store::media_store::KindFilter;
use crate::views::theme::{black, sans, white, CLEAR, DANGER_SOFT, ON_ACCENT, RADIUS_KEY, RADIUS_SMALL, RADIUS_UI};

mod clip_player;

pub(super) use clip_player::{ClipOut, ClipPlayer};

const CLIP_STILL_MS: u32 = 500;
const NEAR_TILE: f32 = 200.0;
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
// A tile's picture layer, planted once the tile nears the viewport or at once when already decoded, then kept.
// The hover zoom is a second picture decoded at the zoomed size, so a finished zoom draws it one to one.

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

    // Shows the picture once the tile comes near the viewport and tells whether it did.
    pub fn reveal(&mut self, cx: &mut Cx, view: Rect) -> bool {
        if self.picture.is_some() {
            return false;
        }
        let Some(pick) = self.pick.clone() else {
            return false;
        };
        let close =
            cx.scene().and_then(|scene| scene.bounds(self.node)).is_some_and(|tile| near(tile, view, NEAR_TILE));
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
// The overlay's tile has no tick box and adds Delete, which turns red while it waits for a second press.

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
    let size = (Dim::Px(26.0), Dim::Px(26.0));
    let style = Style { size, padding: Edges::all(1.0), align: Align::Center, justify: Align::Center, ..flow() };
    scene.set_style(node, Style { shrink: 0.0, ..style });
    node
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
        let delete_at = deletable.then(|| chip_holder(scene, acts));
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

// ------------ Tests ------------
// The filters, game chips, day paths, the Shift-click run, the viewer's fallback, tile pictures and nearness,
// the scroll watch letting go, and a value cleared on its own timer.

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str, kind: MediaKind, game: Option<&str>, taken_at: f64) -> MediaItem {
        let (path, name, game_id) = (path.to_string(), path.to_string(), game.map(str::to_string));
        let (favourite, duration_ms) = (path.starts_with('a'), None);
        MediaItem { path, kind, game_id, name, size_bytes: 0.0, taken_at, thumb_path: None, favourite, duration_ms }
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
}
