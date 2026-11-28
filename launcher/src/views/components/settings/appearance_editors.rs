// ------------ Appearance Editors ------------
// The Appearance settings tab's custom sections: the home screen switches beside a preview of the launcher, the
// per-game wallpaper and icon cards with their previews, and the playtime chart colors with a sample chart.

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{Align, BoxLook, Clip, Content, Corners, Dim, Direction, Edges, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::Color;

use super::home_preview::{rail_window, still_of, HomePreview, IconStage, StageTag, ICON_SIDE, ICON_STAGE_MIN};
use super::setting_row::SettingRow;
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps};
use crate::views::components::ui::crossfade_media::{CrossfadeMedia, CrossfadeProps, MediaOut};
use crate::views::components::ui::panels::{BoxProps, GroupBox, GroupLabel, LabelProps};
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement};
use crate::views::components::ui::{activated, flow, ink_to, label, lit, plain_text, plate, pressable};
use crate::views::components::ui::{Icon, Ink};
use crate::views::data::games::{game, GameId};
use crate::views::data::settings::{section, Setting, SettingsCategory};
use crate::views::lib::assets;
use crate::views::lib::custom_media::{icon_src_for, wallpaper_for, MediaSrc};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{FOLDER_OPEN, ROTATE_CCW};
use crate::views::lib::ipc::{select_game_icon_file, select_wallpaper_file, MediaSlice, MediaType};
use crate::views::lib::page_preload::media_look;
use crate::views::store::customization_store::{set_game_icon, set_wallpaper};
use crate::views::store::session_ui_store::set_settings_game;
use crate::views::store::{Changed, Stores};
use crate::views::theme::{self, white, RADIUS_UI};

const HOME_GROUP: &str = "settings.groups.homeScreen";
const CARD_RADIUS: f32 = 11.0;
const CARD_PADDING: f32 = 21.0;
const CARD_GAP: f32 = 16.0;
const WALLPAPER_CARD: (f32, f32) = (3.0, 460.0);
const ICON_CARD: (f32, f32) = (2.0, 320.0);
const STAGE: Color = Color { r: 0x0a, g: 0x0e, b: 0x14, a: 1.0 };

mod game_colors;

pub use game_colors::GameColorsCard;

// ------------ Shared Rules ------------
// The games the sidebar lists (every game while its list is empty) with the picked one added, the Home screen rows,
// and the heading, card and stage every section's cards are built from.

// Returns the games the sidebar lists, or every game while that list is empty.
fn sidebar_games(stores: &Stores) -> Vec<GameId> {
    if stores.library.visible.is_empty() {
        GameId::ALL.to_vec()
    } else {
        stores.library.visible.clone()
    }
}

// Adds the picked game to the list when it is not already there.
fn with_selected(mut games: Vec<GameId>, selected: GameId) -> Vec<GameId> {
    if !games.contains(&selected) {
        games.push(selected);
    }
    games
}

// Returns the Appearance settings that belong to the Home screen group.
fn home_rows() -> Vec<&'static Setting> {
    section(SettingsCategory::Appearance).settings.iter().filter(|row| row.group == Some(HOME_GROUP)).collect()
}

// Adds a card's title and description line and returns both nodes.
fn head_lines(scene: &mut Scene, parent: NodeId) -> (NodeId, NodeId) {
    let block = scene.add(parent, Content::Group);
    scene.set_style(block, Style { direction: Direction::Column, ..flow() });
    let title = scene.add(block, plain_text());
    scene.set_style(title, flow());
    let line = scene.add(block, plain_text());
    let margin = Edges { top: Dim::Px(2.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(line, Style { margin, ..flow() });
    (title, line)
}

// Sets a card's title and wrapping description from their language keys.
fn dress_heading(scene: &mut Scene, (title, line): (NodeId, NodeId), words: (&str, &str)) {
    scene.set_content(title, Content::Text(label(&t(words.0), theme::sans(14.0, 500), white(1.0))));
    let mut look = label(&t(words.1), theme::sans(12.5, 400), white(0.55));
    (look.line_height, look.wrap) = (theme::LEADING_SNUG, Some(100_000.0));
    scene.set_content(line, Content::Text(look));
}

// Adds an artwork card that shares its row by the given grow and basis.
fn card(scene: &mut Scene, parent: NodeId, grow: f32, basis: f32) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(white(0.05), Some((white(0.08), false)), CARD_RADIUS)));
    let style = Style {
        direction: Direction::Column,
        gap: (0.0, 14.0),
        padding: Edges::all(CARD_PADDING),
        grow,
        basis: Dim::Px(basis),
        min: (Dim::Px(0.0), Dim::Auto),
        ..flow()
    };
    scene.set_style(node, style);
    node
}

// Adds the dark rounded stage a card shows its preview in.
fn stage(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(STAGE, Some((white(0.12), false)), RADIUS_UI)));
    scene.set_clip(node, Clip::Rounded(Corners::all(RADIUS_UI)));
    node
}

// Adds a column for a section, or reuses the parent when nothing is drawn.
fn section_node(cx: &mut Cx<'_>, parent: NodeId) -> NodeId {
    match cx.scene() {
        Some(scene) => {
            let node = scene.add(parent, Content::Group);
            scene.set_style(node, Style { direction: Direction::Column, ..flow() });
            node
        }
        None => parent,
    }
}

// ------------ Footer ------------
// The caption under a stage and its two buttons: pick a file, and reset to the default.

struct Footer {
    caption: NodeId,
    pick: ActionButton,
    reset: ActionButton,
}

impl Footer {
    // Adds the caption with its pick file and reset buttons under a stage.
    fn plant(cx: &mut Cx<'_>, parent: NodeId) -> Option<Footer> {
        let scene = cx.scene()?;
        let row = scene.add(parent, Content::Group);
        let wrap = Style { wrap: true, align: Align::Center, justify: Align::Between, gap: (10.0, 10.0), ..flow() };
        scene.set_style(row, wrap);
        let caption = scene.add(row, plain_text());
        scene.set_style(caption, flow());
        let buttons = scene.add(row, Content::Group);
        scene.set_style(buttons, Style { gap: (8.0, 0.0), ..flow() });
        let pick = ActionButton::plant(cx, buttons, ButtonProps::default());
        let reset = ActionButton::plant(cx, buttons, ButtonProps::default());
        Some(Footer { caption, pick, reset })
    }

    // Sets the caption and button labels, with reset only enabled for custom artwork.
    fn dress(&mut self, cx: &mut Cx<'_>, caption: &str, pick: &str, custom: bool) {
        let icon = |shape| Some(Icon { shape, size: 14.0, spin: false });
        self.pick.set(cx, ButtonProps { label: t(pick), icon: icon(FOLDER_OPEN), ..ButtonProps::default() });
        let reset = ButtonProps {
            label: t("common.reset"),
            icon: icon(ROTATE_CCW),
            disabled: !custom,
            ..ButtonProps::default()
        };
        self.reset.set(cx, reset);
        if let Some(scene) = cx.scene() {
            scene.set_content(self.caption, Content::Text(label(caption, theme::sans(11.5, 400), white(0.55))));
        }
    }
}

// ------------ Home Screen ------------
// The preview beside the four switches that hide Home's parts.

pub struct HomeScreenGroup {
    pub node: NodeId,
    heading: GroupLabel,
    group: GroupBox,
    preview: HomePreview,
    rows: Vec<SettingRow>,
}

impl HomeScreenGroup {
    // Tells the page the group follows whatever its preview and setting rows read.
    pub fn reads() -> Changed {
        HomePreview::reads() | SettingRow::reads()
    }

    // Builds the Home screen group with its preview on the left and its switches on the right.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> HomeScreenGroup {
        let node = section_node(cx, parent);
        let heading = GroupLabel::plant(cx, node, LabelProps { label: t(HOME_GROUP), ..LabelProps::default() });
        let group = GroupBox::plant(cx, node, BoxProps::default());
        let (left, right) = match cx.scene() {
            Some(scene) => {
                let row = Style { wrap: true, align: Align::Stretch, padding: Edges::all(1.0), ..flow() };
                scene.set_style(group.node, row);
                let left = scene.add(group.node, Content::Group);
                let column = Style {
                    direction: Direction::Column,
                    gap: (0.0, 10.0),
                    padding: Edges::all(20.0),
                    shrink: 0.0,
                    ..flow()
                };
                scene.set_style(left, column);
                let right = scene.add(group.node, Content::Group);
                let fill = Style {
                    direction: Direction::Column,
                    grow: 1.0,
                    basis: Dim::Px(420.0),
                    min: (Dim::Px(0.0), Dim::Auto),
                    ..flow()
                };
                scene.set_style(right, fill);
                (left, right)
            }
            None => (group.node, group.node),
        };
        let game = cx.stores.session.settings_game;
        let preview = HomePreview::plant(cx, left, game);
        let rows = home_rows().into_iter().map(|row| SettingRow::plant(cx, right, row)).collect();
        HomeScreenGroup { node, heading, group, preview, rows }
    }

    // Refreshes the heading, the preview for the picked game and every switch row.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        self.heading.set(cx, LabelProps { label: t(HOME_GROUP), ..LabelProps::default() });
        self.preview.update(cx, cx.stores.session.settings_game);
        for row in &mut self.rows {
            row.update(cx);
        }
    }

    // Passes the event to the preview and every row, telling whether any took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let mut took = self.preview.event(cx, event);
        for row in &mut self.rows {
            took |= row.event(cx, event);
        }
        took
    }

    // Removes the preview, the group box and the section.
    pub fn remove(self, cx: &mut Cx<'_>) {
        self.preview.remove(cx);
        self.group.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Game Artwork ------------
// The game picker (the sidebar's games as tiles), then the wallpaper card and the icon card for the picked game.

struct PickerTile {
    id: GameId,
    hint: Hint,
    button: NodeId,
    image: NodeId,
    face: Option<NodeId>,
    source: Option<Source>,
    active: Option<bool>,
}

// Returns a game tile's look: ringed when picked, faintly lit on hover, clear otherwise.
fn tile_box(active: bool, hovered: bool) -> BoxLook {
    match (active, hovered) {
        (true, _) => plate(white(0.12), Some((white(0.6), false)), RADIUS_UI),
        (false, true) => plate(white(0.06), Some((white(0.2), false)), RADIUS_UI),
        (false, false) => plate(white(0.0), Some((white(0.0), false)), RADIUS_UI),
    }
}

impl PickerTile {
    // Adds a game tile with its name as a hint below it and an empty icon slot.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, id: GameId) -> Option<PickerTile> {
        let tip = HintProps { tip: Some(game(id).name.to_string()), placement: Placement::Bottom, wrap: None };
        let mut hint = Hint::plant(cx, parent, tip);
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
        let button = scene.add(hint.node, Content::Box(tile_box(false, false)));
        let middle = Align::Center;
        scene.set_style(
            button,
            Style { size: (Dim::Px(42.0), Dim::Px(42.0)), align: middle, justify: middle, ..flow() },
        );
        scene.set_input(button, pressable(Focus::Stop, false));
        let image = scene.add(button, Content::Group);
        scene.set_style(image, Style { size: (Dim::Px(30.0), Dim::Px(30.0)), ..flow() });
        scene.set_input(image, Input { hit: Hit::None, ..Input::default() });
        hint.focus_with(button);
        Some(PickerTile { id, hint, button, image, face: None, source: None, active: None })
    }

    // Swaps the tile's icon when it changes and updates its picked look, dimness and access state.
    fn dress(&mut self, scene: &mut Scene, active: bool, source: Option<Source>) {
        if source != self.source {
            if let Some(face) = self.face.take() {
                scene.remove(face);
            }
            self.face = source.clone().map(|source| {
                let radius = Corners::all(RADIUS_KEY_IMAGE);
                let look = ImageLook { fit: Fit::Cover, radius, ..ImageLook::of(source) };
                let face = scene.add(self.image, Content::Image(look));
                scene.set_style(face, Style { size: (Dim::Px(30.0), Dim::Px(30.0)), shrink: 0.0, ..flow() });
                scene.set_input(face, Input { hit: Hit::None, ..Input::default() });
                face
            });
            self.source = source;
        }
        if self.active == Some(active) {
            return;
        }
        self.active = Some(active);
        let rest = tile_box(active, false);
        let hover = if active { rest.clone() } else { tile_box(false, true) };
        scene.set_content(self.button, Content::Box(rest.clone()));
        scene.set_states(self.button, lit(&rest, hover, None));
        let name = game(self.id).name;
        scene.set_access(self.button, Access { selected: Some(active), ..Access::new(Role::Toggle, name) });
        scene.set(self.button, Property::Opacity, if active { 1.0 } else { 0.6 });
    }
}

const RADIUS_KEY_IMAGE: f32 = 7.0;

struct Picker {
    node: NodeId,
    tiles: Vec<PickerTile>,
}

impl Picker {
    // Adds the horizontally scrolling row the game tiles sit in.
    fn plant(cx: &mut Cx<'_>, parent: NodeId) -> Picker {
        let node = match cx.scene() {
            Some(scene) => {
                let look = ScrollLook { axis: Axis::Horizontal, bar: Bar::Always(8.0), fade: 0.0, contain: false };
                let scroll = scene.add(parent, Content::Scroll(look));
                let margin = Edges { bottom: Dim::Px(12.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(scroll, Style { margin, ..flow() });
                let row = scene.add(scroll, Content::Group);
                scene.set_style(row, Style { gap: (6.0, 0.0), padding: Edges::all(3.0), ..flow() });
                row
            }
            None => parent,
        };
        Picker { node, tiles: Vec::new() }
    }

    // Rebuilds the tiles when the listed games change and marks the picked game with its icon.
    fn update(&mut self, cx: &mut Cx<'_>, selected: GameId) {
        let listed = with_selected(sidebar_games(cx.stores), selected);
        if listed.iter().ne(self.tiles.iter().map(|tile| &tile.id)) {
            for tile in self.tiles.drain(..) {
                tile.hint.remove(cx);
            }
            for id in &listed {
                if let Some(tile) = PickerTile::plant(cx, self.node, *id) {
                    self.tiles.push(tile);
                }
            }
        }
        let sources: Vec<Option<Source>> =
            self.tiles.iter().map(|tile| icon_src_for(tile.id, &cx.stores.customization.game_icons)).collect();
        if let Some(scene) = cx.scene() {
            scene.set_access(self.node, Access::new(Role::Group, &t("settings.appearance.chooseGame")));
            for (tile, source) in self.tiles.iter_mut().zip(sources) {
                tile.dress(scene, tile.id == selected, source);
            }
        }
    }

    // Brightens unpicked tiles on hover and returns the game whose tile was pressed.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> Option<GameId> {
        let mut picked = None;
        for tile in &mut self.tiles {
            tile.hint.event(cx, event);
            if let (Event::Hover { node, on }, Some(false)) = (event, tile.active) {
                if let (true, Some(scene)) = (*node == tile.button, cx.scene()) {
                    ink_to(scene, tile.button, Ink { rest: white(0.6), hover: white(1.0) }, *on);
                }
            }
            if activated(cx, tile.button, event) {
                picked = Some(tile.id);
            }
        }
        picked
    }
}

// Returns the crossfade settings for a stage's media, playing or still.
fn media(src: MediaSrc, playing: bool, takes_failures: bool) -> CrossfadeProps {
    CrossfadeProps { src, playing, instant: false, wave: None, mask: None, takes_failures, at: None, quick: false }
}

struct WallpaperCard {
    heading: (NodeId, NodeId),
    media: CrossfadeMedia,
    tag: StageTag,
    footer: Footer,
}

struct IconCard {
    heading: (NodeId, NodeId),
    stage: IconStage,
    icon: CrossfadeMedia,
    failed: Vec<MediaSrc>,
    footer: Footer,
}

// Returns the game's wallpaper, whether it may play now, and whether it is custom.
fn wallpaper_shown(stores: &Stores, id: GameId) -> (MediaSrc, bool, bool) {
    let animated = stores.settings.value("animatedWallpaper") != "false";
    let slice = stores.customization.wallpaper.get(&id);
    let src = wallpaper_for(id, slice, stores.remote.media.get(&id), animated);
    let running = !stores.games.running.is_empty();
    let playing = !stores.ui.power_save && (stores.ui.focused || !running);
    (src, playing, slice.is_some_and(|slice| slice.kind == MediaType::Custom))
}

// Returns the game's custom icon unless it failed, else its built-in icon, else its gradient.
fn icon_shown(stores: &Stores, id: GameId, failed: &[MediaSrc]) -> MediaSrc {
    let custom = icon_src_for(id, &stores.customization.game_icons).map(MediaSrc::Image);
    let fallback = assets::source(game(id).icon).map(MediaSrc::Image);
    custom.filter(|src| !failed.contains(src)).or(fallback).unwrap_or_else(|| {
        let shown = game(id);
        MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() }
    })
}

// ------------ Artwork Pictures ------------
// The sizes the preload warms: both cards share the column by grow when they fit, else each takes it.
// The icon stage matches the wallpaper height, never under its least; a moving wallpaper warms by its first frame.

// Returns the wallpaper and icon stage sizes for a settings column of the given width.
fn stage_sizes(column: f32) -> ((f32, f32), (f32, f32)) {
    let inner = |width: f32| (width - CARD_PADDING * 2.0).max(0.0);
    let spare = column - WALLPAPER_CARD.1 - ICON_CARD.1 - CARD_GAP;
    if spare < 0.0 {
        let width = inner(column);
        return ((width, width * 9.0 / 16.0), (width, ICON_STAGE_MIN));
    }
    let share = |(grow, basis): (f32, f32)| inner(basis + spare * grow / (WALLPAPER_CARD.0 + ICON_CARD.0));
    let wallpaper = share(WALLPAPER_CARD);
    let tall = wallpaper * 9.0 / 16.0;
    ((wallpaper, tall), (share(ICON_CARD), tall.max(ICON_STAGE_MIN)))
}

// Lists the pictures the artwork cards show for a game with the sizes they are drawn at.
pub fn artwork_pictures(stores: &Stores, id: GameId, column: f32) -> Vec<(ImageLook, (f32, f32))> {
    let (wallpaper, icon_stage) = stage_sizes(column);
    let shown = [
        (wallpaper_shown(stores, id).0, wallpaper),
        (still_of(id, stores), icon_stage),
        (icon_shown(stores, id, &[]), (ICON_SIDE, ICON_SIDE)),
    ];
    shown.into_iter().filter_map(|(src, area)| media_look(&src).map(|look| (look, area))).collect()
}

// Builds the wallpaper card with its heading, widescreen stage, tag and footer.
fn plant_wallpaper(cx: &mut Cx<'_>, row: NodeId) -> Option<WallpaperCard> {
    let id = cx.stores.session.settings_game;
    let (src, playing, _) = wallpaper_shown(cx.stores, id);
    let scene = cx.scene()?;
    let body = card(scene, row, WALLPAPER_CARD.0, WALLPAPER_CARD.1);
    let heading = head_lines(scene, body);
    let stage_node = stage(scene, body);
    scene.set_style(stage_node, Style { aspect: Some(16.0 / 9.0), ..flow() });
    let media_node = CrossfadeMedia::plant(cx, stage_node, media(src, playing, false));
    let tag = StageTag::plant(cx.scene()?, stage_node, false);
    let footer = Footer::plant(cx, body)?;
    Some(WallpaperCard { heading, media: media_node, tag, footer })
}

// Builds the icon card with its heading, icon stage and footer.
fn plant_icon_card(cx: &mut Cx<'_>, row: NodeId) -> Option<IconCard> {
    let id = cx.stores.session.settings_game;
    let (src, still) = (icon_shown(cx.stores, id, &[]), still_of(id, cx.stores));
    let scene = cx.scene()?;
    let body = card(scene, row, ICON_CARD.0, ICON_CARD.1);
    let heading = head_lines(scene, body);
    let stage = IconStage::plant(cx, body, still)?;
    let icon = CrossfadeMedia::plant(cx, stage.holder, media(src, false, true));
    let footer = Footer::plant(cx, body)?;
    Some(IconCard { heading, stage, icon, failed: Vec::new(), footer })
}

pub struct GameArtwork {
    pub node: NodeId,
    heading: GroupLabel,
    picker: Picker,
    cards: Option<(WallpaperCard, IconCard)>,
}

impl GameArtwork {
    // Tells the page which store changes the artwork section follows.
    pub fn reads() -> Changed {
        Changed::SESSION
            | Changed::CUSTOMIZATION
            | Changed::REMOTE
            | Changed::LIBRARY
            | Changed::SETTINGS
            | Changed::GAMES
            | Changed::UI
            | Changed::LANGUAGE
    }

    // Builds the artwork section with its heading, game picker and both cards for the picked game.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameArtwork {
        let node = section_node(cx, parent);
        let heading = GroupLabel::plant(cx, node, LabelProps::default());
        let picker = Picker::plant(cx, node);
        let row = cx.scene().map(|scene| {
            let row = scene.add(node, Content::Group);
            scene.set_style(row, Style { wrap: true, align: Align::Stretch, gap: (CARD_GAP, CARD_GAP), ..flow() });
            row
        });
        let cards = row.and_then(|row| plant_wallpaper(cx, row).zip(plant_icon_card(cx, row)));
        let mut artwork = GameArtwork { node, heading, picker, cards };
        artwork.update(cx, Changed::NONE);
        artwork
    }

    // Refreshes the heading, the picker and both cards for the picked game.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        let id = cx.stores.session.settings_game;
        let words = format!("{} · {}", t("settings.appearance.wallpaperAndIcon"), game(id).name);
        self.heading.set(cx, LabelProps { label: words, ..LabelProps::default() });
        self.picker.update(cx, id);
        self.update_wallpaper(cx, id);
        self.update_icon(cx, id);
    }

    // Shows the game's wallpaper with its caption, heading and custom tag.
    fn update_wallpaper(&mut self, cx: &mut Cx<'_>, id: GameId) {
        let Some((card, _)) = self.cards.as_mut() else {
            return;
        };
        let (src, playing, custom) = wallpaper_shown(cx.stores, id);
        card.media.set(cx, media(src, playing, false));
        let name = [("game", Arg::Text(game(id).name.to_string()))];
        let key =
            if custom { "settings.appearance.customWallpaperFor" } else { "settings.appearance.defaultWallpaperFor" };
        card.footer.dress(cx, &tv(key, &name), "settings.appearance.selectFile", custom);
        if let Some(scene) = cx.scene() {
            let words = ("settings.appearance.wallpaper", "settings.appearance.customWallpaperDescription");
            dress_heading(scene, card.heading, words);
            card.tag.dress(scene, custom);
        }
    }

    // Shows the game's icon on its stage with the rail of nearby games, caption and heading.
    fn update_icon(&mut self, cx: &mut Cx<'_>, id: GameId) {
        let Some((_, card)) = self.cards.as_mut() else {
            return;
        };
        let src = icon_shown(cx.stores, id, &card.failed);
        card.icon.set(cx, media(src, false, true));
        let custom = cx.stores.customization.game_icons.get(&id).is_some_and(|slice| slice.kind == MediaType::Custom);
        let caption = t(if custom { "settings.appearance.customIcon" } else { "settings.appearance.defaultIcon" });
        card.footer.dress(cx, &caption, "settings.appearance.selectIcon", custom);
        let still = still_of(id, cx.stores);
        let listed = with_selected(sidebar_games(cx.stores), id);
        let icons = &cx.stores.customization.game_icons;
        let rail: Vec<(GameId, bool, Option<Source>)> = rail_window(&listed, id)
            .into_iter()
            .map(|shown| (shown, shown == id, icon_src_for(shown, icons)))
            .collect();
        card.stage.dress(cx, still, rail, game(id).name, custom);
        let Some(scene) = cx.scene() else {
            return;
        };
        dress_heading(scene, card.heading, ("settings.appearance.gameIcon", "settings.appearance.gameIconDescription"));
    }

    // Handles picking a game, failed icons, and the pick and reset buttons of both cards.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let id = cx.stores.session.settings_game;
        if let Some(picked) = self.picker.event(cx, event) {
            set_settings_game(cx.stores, picked);
            return true;
        }
        let Some((wallpaper, icon)) = self.cards.as_mut() else {
            return false;
        };
        if wallpaper.media.event(cx, event).is_some() || icon.stage.event(cx, event) {
            return true;
        }
        match icon.icon.event(cx, event) {
            Some(MediaOut::Failed(src)) => {
                icon.failed.push(src);
                self.update_icon(cx, id);
                return true;
            }
            Some(MediaOut::Ready) => return true,
            None => {}
        }
        if wallpaper.footer.pick.event(cx, event).is_some() {
            select_wallpaper_file(cx, move |cx, _, path| {
                if let Some(path) = path {
                    set_wallpaper(cx, id, MediaSlice { kind: MediaType::Custom, path: Some(path) });
                }
            });
            return true;
        }
        if wallpaper.footer.reset.event(cx, event).is_some() {
            set_wallpaper(cx, id, MediaSlice::default());
            return true;
        }
        if icon.footer.pick.event(cx, event).is_some() {
            select_game_icon_file(cx, move |cx, _, path| {
                if let Some(path) = path {
                    set_game_icon(cx, id, MediaSlice { kind: MediaType::Custom, path: Some(path) });
                }
            });
            return true;
        }
        if icon.footer.reset.event(cx, event).is_some() {
            set_game_icon(cx, id, MediaSlice::default());
            return true;
        }
        false
    }

    // Removes both cards' media, the picker hints and the section.
    pub fn remove(self, cx: &mut Cx<'_>) {
        if let Some((wallpaper, icon)) = self.cards {
            wallpaper.media.remove(cx);
            icon.icon.remove(cx);
            icon.stage.remove(cx);
        }
        for tile in self.picker.tiles {
            tile.hint.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Tests ------------
// The sidebar's games with the picked one added, the Home screen rows, and the card stages' sizes the preload warms.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::data::games::GAMES;

    #[test]
    fn the_picked_game_joins_the_sidebars_list_when_it_is_hidden() {
        let mut stores = Stores::default();
        assert_eq!(sidebar_games(&stores).len(), GAMES.len());
        stores.library.visible = vec![GameId::Wuwa];
        assert_eq!(with_selected(sidebar_games(&stores), GameId::Zzz), [GameId::Wuwa, GameId::Zzz]);
        assert_eq!(with_selected(sidebar_games(&stores), GameId::Wuwa), [GameId::Wuwa]);
        assert_eq!(home_rows().len(), 4);
    }

    #[test]
    fn the_card_stages_share_one_line_by_their_grow_or_take_the_column() {
        let ((wide, tall), icon) = stage_sizes(1016.0);
        assert_eq!((wide, tall, icon), (550.0, 309.375, (366.0, 309.375)));
        assert_eq!(stage_sizes(600.0), ((558.0, 313.875), (558.0, ICON_STAGE_MIN)));
        assert_eq!(stage_sizes(796.0), ((418.0, 235.125), (278.0, 235.125)));
        let stores = Stores::default();
        let listed = artwork_pictures(&stores, GameId::Dna, 1016.0);
        let wallpaper = media_look(&wallpaper_shown(&stores, GameId::Dna).0);
        let warmed = listed.iter().any(|(look, at)| Some(look) == wallpaper.as_ref() && *at == (wide, tall));
        assert_eq!(wallpaper.is_some(), warmed);
    }
}
