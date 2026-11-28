// ------------ Home Preview ------------
// The Appearance tab's previews: the Home screen drawn at the default window size and scaled down as a whole, with
// the Home screen switches applied, and the corner tags and the icon card's scene the Appearance cards draw.

use peebify_ui::event::{Access, Event, Hit, Input, Role};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::Style;
use peebify_ui::look::{Align, BoxLook, Clip, Content, Corners, Dim, Direction, Edges, Fill, Position, Shadow, Sides};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::Color;

use crate::views::app::Cx;
use crate::views::components::layout::sidebar::rail_nav;
use crate::views::components::ui::crossfade_media::{CrossfadeMedia, CrossfadeProps};
use crate::views::components::ui::{flow, label, plant_icon, plate, Icon};
use crate::views::data::games::GameId;
use crate::views::lib::assets;
use crate::views::lib::custom_media::{icon_src_for, wallpaper_for, MediaSrc};
use crate::views::lib::format::fmt_hm;
use crate::views::lib::i18n::t;
use crate::views::lib::icons::{
    BELL, BRAND_DISCORD, BRAND_X, BRAND_YOUTUBE, CHEVRON_UP, CLOCK_4, MINUS, NEWSPAPER, PLAY, SETTINGS, SQUARE, USERS,
    X,
};
use crate::views::lib::ipc::channel_label;
use crate::views::lib::motion::{css, HOVER_MS};
use crate::views::lib::page_preload::media_look;
use crate::views::store::ui_store::View;
use crate::views::store::{Changed, Stores};
use crate::views::theme::{
    self, accent_grad, black, white, Recipe, RADIUS_KEY, RADIUS_SMALL, RADIUS_TILE, RADIUS_UI,
};
use crate::views::theme::{RAIL, SHADOW_2XL, START};

const WIN: (f32, f32) = (1280.0, 720.0);
const PREVIEW_W: f32 = 480.0;
const NEWS_CARD: (f32, f32) = (414.0, 162.0);
const LOGO: f32 = 32.0;
const RAIL_ICON: f32 = 34.0;
const SCALE: f32 = PREVIEW_W / WIN.0;
const SHADE: Color = Color { r: 8, g: 8, b: 12, a: 0.0 };
const STAGE: Color = Color { r: 0x0a, g: 0x0e, b: 0x14, a: 1.0 };
const START_INK: Color = Color { r: 0x11, g: 0x11, b: 0x11, a: 1.0 };
const SOCIALS: [&[&str]; 3] = [BRAND_DISCORD, BRAND_YOUTUBE, BRAND_X];
const TITLE_WIDTHS: [f32; 3] = [72.0, 58.0, 66.0];

// ------------ What It Shows ------------
// A wallpaper that moves shows its still; the four switches hide their parts; the rail shows the page buttons the
// sidebar switches leave and the games it lists (every game while the list is empty).

// Returns the game's wallpaper as a still, using the default picture when the chosen one is a video.
pub fn still_of(id: GameId, stores: &Stores) -> MediaSrc {
    let remote = stores.remote.media.get(&id);
    match wallpaper_for(id, stores.customization.wallpaper.get(&id), remote, false) {
        MediaSrc::Video(_) => wallpaper_for(id, None, remote, false),
        chosen => chosen,
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Look {
    game: GameId,
    still: MediaSrc,
    socials: bool,
    actions: bool,
    news: bool,
    playtime: bool,
    nav: Vec<(View, &'static [&'static str])>,
    games: Vec<(GameId, Option<Source>)>,
    version: Option<(String, String)>,
    minutes: f64,
    words: [String; 5],
}

// Tells whether a Home part is shown, which is when its hide switch is not on.
fn shown(stores: &Stores, key: &str) -> bool {
    stores.settings.value(key) != "true"
}

// Returns the rail's games with their icons, or every game while the sidebar list is empty.
fn rail_games(stores: &Stores) -> Vec<(GameId, Option<Source>)> {
    let visible = if stores.library.visible.is_empty() { GameId::ALL.to_vec() } else { stores.library.visible.clone() };
    visible.into_iter().map(|id| (id, icon_src_for(id, &stores.customization.game_icons))).collect()
}

// Gathers everything the preview draws for the game from the settings, library and playtime.
fn look_of(cx: &Cx<'_>, game: GameId) -> Look {
    let stores: &Stores = cx.stores;
    let games = rail_games(stores);
    let version = shown(stores, "hideSidebarVersion").then(|| {
        let app = &stores.ui.app_version;
        (channel_label(stores.ui.build_type), if app.is_empty() { String::new() } else { format!("v{app}") })
    });
    Look {
        game,
        still: still_of(game, stores),
        socials: shown(stores, "hideSocials"),
        actions: shown(stores, "hideBottomRightButtons"),
        news: shown(stores, "hideNewsPanel"),
        playtime: shown(stores, "hidePlaytime"),
        nav: rail_nav(&stores.settings).into_iter().map(|(view, shape, ..)| (view, shape)).collect(),
        games,
        version,
        minutes: stores.playtime.data.pill.get(game.as_str()).map_or(0.0, |pill| pill.all_time_minutes),
        words: [
            t("home.news.title"),
            t("home.startBar.buttons.launch"),
            t("common.playtime"),
            t("home.communityTools.title"),
            t("home.quickSettings.title"),
        ],
    }
}

// ------------ Pictures ------------
// The preview's pictures with the looks and sizes it draws them at, which the page preload warms: the still at the
// window size it is scaled down from and in the news card's banner, the logo and the rail's game icons.

// Returns the launcher logo as the rail draws it, or nothing when the asset is missing.
fn logo() -> Option<ImageLook> {
    let look = |source| ImageLook { fit: Fit::Contain, radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) };
    assets::source("/icons/app.png").map(look)
}

// Returns the look a rail game icon is drawn with, cover-fitted with rounded corners.
fn game_icon(source: Source) -> ImageLook {
    ImageLook { fit: Fit::Cover, radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) }
}

// Lists the preview's pictures with the sizes it draws them at, for the page preload to warm.
pub fn pictures(stores: &Stores, game: GameId) -> Vec<(ImageLook, (f32, f32))> {
    let still = media_look(&still_of(game, stores));
    let mut pictures: Vec<(ImageLook, (f32, f32))> = still.iter().map(|look| (look.clone(), WIN)).collect();
    if shown(stores, "hideNewsPanel") {
        pictures.extend(still.map(|look| (look, NEWS_CARD)));
    }
    pictures.extend(logo().map(|look| (look, (LOGO, LOGO))));
    let icons = rail_games(stores).into_iter().filter_map(|(_, source)| source);
    pictures.extend(icons.map(|source| (game_icon(source), (RAIL_ICON, RAIL_ICON))));
    pictures
}

// ------------ Drawing Pieces ------------

// Returns an absolutely placed style with the given inset and size.
fn absolute(inset: Edges<Dim>, size: (Dim, Dim)) -> Style {
    Style { position: Position::Absolute, inset, size, ..Style::default() }
}

// Returns a pixel dimension for the value.
fn px(value: f32) -> Dim {
    Dim::Px(value)
}

// Builds the four edges from top, right, bottom and left values.
fn edges(top: Dim, right: Dim, bottom: Dim, left: Dim) -> Edges<Dim> {
    Edges { top, right, bottom, left }
}

// Returns the panel glass scaled down for the preview, with the chosen sides and an optional shadow.
fn glass(radius: Corners, sides: Sides, shadow: bool) -> Content {
    let mut look = theme::glass(Recipe::Panel);
    (look.radius, look.blur) = (radius, look.blur * SCALE);
    if let Some(border) = look.border.as_mut() {
        border.sides = sides;
        (border.width, border.color.a) = (border.width / SCALE, border.color.a * SCALE);
    }
    if shadow {
        look.shadows = vec![SHADOW_2XL];
    }
    Content::Glass(look)
}

// Plants an icon of the given shape, size and colour.
fn icon(scene: &mut Scene, parent: NodeId, shape: &'static [&'static str], size: f32, color: Color) -> NodeId {
    plant_icon(scene, parent, Icon { shape, size, spin: false }, color)
}

// Plants a line of text at the given size, weight and colour.
fn text(scene: &mut Scene, parent: NodeId, words: &str, size: f32, weight: u16, color: Color) -> NodeId {
    let node = scene.add(parent, Content::Text(label(words, theme::sans(size, weight), color)));
    scene.set_style(node, flow());
    node
}

// Plants a square tile of the given fill and corner radius that centres what it holds.
fn tile(scene: &mut Scene, parent: NodeId, side: f32, fill: Color, radius: f32) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(fill, None, radius)));
    let middle = Align::Center;
    scene.set_style(node, Style { size: (px(side), px(side)), align: middle, justify: middle, shrink: 0.0, ..flow() });
    node
}

// Returns a filled icon path in the given colour on a 24 px view box.
fn filled_path(shape: &'static [&'static str], color: Color) -> PathLook {
    PathLook {
        shape: Shape::Icon(shape),
        view: (24.0, 24.0),
        stroke: None,
        fill: Some(Fill::Solid(color)),
        round: true,
        fixed_stroke: false,
    }
}

// Plants a still wallpaper filling its parent, drawing nothing for a video.
pub fn plant_still(scene: &mut Scene, parent: NodeId, still: &MediaSrc, radius: Corners) {
    let fills = |scene: &mut Scene, fill: Fill| {
        let node = scene.add(parent, Content::Box(BoxLook { fill, radius, ..BoxLook::default() }));
        scene.set_style(node, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    };
    match still {
        MediaSrc::Image(source) => {
            let look = ImageLook { fit: Fit::Cover, radius, ..ImageLook::of(source.clone()) };
            let node = scene.add(parent, Content::Image(look));
            scene.set_style(node, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
        }
        MediaSrc::Gradient { wash, glow } => {
            fills(scene, wash.clone());
            fills(scene, glow.clone());
        }
        MediaSrc::Video(_) => {}
    }
}

// ------------ The Preview ------------
// The wallpaper stays and crossfades; everything over it is planted again when what it shows changes. Nothing in it
// takes the pointer or the focus, and screen readers hear one image.

pub struct HomePreview {
    pub node: NodeId,
    wallpaper: CrossfadeMedia,
    chrome: Option<NodeId>,
    stage: NodeId,
    look: Option<Look>,
}

impl HomePreview {
    // Returns the stores whose changes can alter what the preview shows.
    pub fn reads() -> Changed {
        Changed::SETTINGS
            | Changed::CUSTOMIZATION
            | Changed::REMOTE
            | Changed::LIBRARY
            | Changed::UI
            | Changed::PLAYTIME
            | Changed::SESSION
            | Changed::LANGUAGE
    }

    // Plants the scaled-down Home preview with its crossfading wallpaper and the parts over it.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, game: GameId) -> HomePreview {
        let look = look_of(cx, game);
        let (node, stage) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Box(plate(STAGE, Some((white(0.12), false)), RADIUS_UI)));
                let size = (px(PREVIEW_W + 2.0), px(WIN.1 * SCALE + 2.0));
                scene.set_style(node, Style { size, padding: Edges::all(1.0), shrink: 0.0, ..flow() });
                scene.set_clip(node, Clip::Rounded(Corners::all(RADIUS_UI)));
                scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
                scene.set_access(node, Access::new(Role::Image, &t("settings.appearance.homePreviewLabel")));
                let stage = scene.add(node, Content::Group);
                scene.set_style(stage, absolute(edges(px(1.0), Dim::Auto, Dim::Auto, px(1.0)), (px(WIN.0), px(WIN.1))));
                scene.set_origin(stage, (0.0, 0.0));
                scene.set(stage, Property::Scale, SCALE);
                (node, stage)
            }
            None => (parent, parent),
        };
        let props = CrossfadeProps {
            src: look.still.clone(),
            playing: false,
            instant: false,
            wave: None,
            mask: None,
            takes_failures: false,
            at: None,
            quick: false,
        };
        let wallpaper = CrossfadeMedia::plant(cx, stage, props);
        let mut preview = HomePreview { node, wallpaper, chrome: None, stage, look: None };
        preview.update(cx, game);
        preview
    }

    // Crossfades the wallpaper and plants the parts again, doing nothing when the look is unchanged.
    pub fn update(&mut self, cx: &mut Cx<'_>, game: GameId) {
        let look = look_of(cx, game);
        if self.look.as_ref() == Some(&look) {
            return;
        }
        let props = CrossfadeProps {
            src: look.still.clone(),
            playing: false,
            instant: false,
            wave: None,
            mask: None,
            takes_failures: false,
            at: None,
            quick: false,
        };
        self.wallpaper.set(cx, props);
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_access(self.node, Access::new(Role::Image, &t("settings.appearance.homePreviewLabel")));
        if let Some(chrome) = self.chrome.take() {
            scene.remove(chrome);
        }
        self.chrome = Some(chrome(scene, self.stage, &look));
        self.look = Some(look);
    }

    // Passes the event to the wallpaper crossfade and tells whether it took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        self.wallpaper.event(cx, event).is_some()
    }

    // Removes the preview and releases its wallpaper.
    pub fn remove(self, cx: &mut Cx<'_>) {
        self.wallpaper.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// Plants the shade, rail and every Home part the switches leave over the wallpaper.
fn chrome(scene: &mut Scene, stage: NodeId, look: &Look) -> NodeId {
    let root = scene.add(stage, Content::Group);
    scene.set_style(root, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    let stops = vec![(0.0, Color { a: 0.28, ..SHADE }), (0.3, SHADE), (1.0, Color { a: 0.45, ..SHADE })];
    let shade =
        scene.add(root, Content::Box(BoxLook { fill: Fill::Linear { angle: 180.0, stops }, ..BoxLook::default() }));
    scene.set_style(shade, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    let row = scene.add(root, Content::Group);
    scene.set_style(row, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    plant_rail(scene, row, look);
    let main = scene.add(row, Content::Group);
    scene.set_style(main, Style { grow: 1.0, min: (px(0.0), Dim::Auto), ..flow() });
    if look.socials {
        plant_socials(scene, main);
    }
    if look.actions {
        plant_actions(scene, main, look);
    }
    let corner = scene.add(main, Content::Group);
    let place = edges(Dim::Auto, Dim::Auto, px(22.0), px(18.0));
    let column = Style {
        direction: Direction::Column,
        align: Align::Start,
        gap: (0.0, 12.0),
        ..absolute(place, (Dim::Auto, Dim::Auto))
    };
    scene.set_style(corner, column);
    if look.news {
        plant_news(scene, corner, look);
    }
    plant_start(scene, corner, look);
    plant_window_buttons(scene, root);
    root
}

// ------------ The Rail ------------

// Plants the rail with the logo, page buttons, game icons and the version block at its foot.
fn plant_rail(scene: &mut Scene, parent: NodeId, look: &Look) {
    let aside = scene.add(parent, Content::Group);
    scene.set_style(aside, Style { size: (px(60.0), Dim::Auto), direction: Direction::Column, shrink: 0.0, ..flow() });
    let mut rail_glass = theme::glass(Recipe::Rail);
    rail_glass.blur *= SCALE;
    let backdrop = scene.add(aside, Content::Glass(rail_glass));
    scene.set_style(backdrop, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    let inner = scene.add(aside, Content::Group);
    let padding = Edges { top: 13.0, right: 0.0, bottom: 11.0, left: 0.0 };
    let column = Style {
        direction: Direction::Column,
        align: Align::Center,
        grow: 1.0,
        padding,
        min: (Dim::Auto, px(0.0)),
        ..flow()
    };
    scene.set_style(inner, column);
    let logo = scene.add(inner, logo().map_or(Content::Group, Content::Image));
    let below = Edges { bottom: px(14.0), ..Edges::all(px(0.0)) };
    scene.set_style(logo, Style { size: (px(LOGO), px(LOGO)), margin: below, shrink: 0.0, ..flow() });
    let nav = scene.add(inner, Content::Group);
    scene.set_style(
        nav,
        Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 6.0), shrink: 0.0, ..flow() },
    );
    for (view, shape) in &look.nav {
        let active = *view == View::Home;
        let button = tile(scene, nav, 40.0, white(if active { 0.08 } else { 0.0 }), RADIUS_UI);
        if active {
            pill(scene, button, (3.0, 22.0, 9.0), 1.0);
        }
        icon(scene, button, shape, 18.0, white(if active { 1.0 } else { 0.6 }));
    }
    let rule = scene.add(inner, Content::Box(plate(white(0.1), None, 0.0)));
    let above = Edges { top: px(11.0), ..Edges::all(px(0.0)) };
    scene.set_style(rule, Style { size: (px(26.0), px(1.0)), margin: above, shrink: 0.0, ..flow() });
    let rail = ScrollLook { axis: Axis::Vertical, bar: Bar::None, fade: 12.0, contain: true };
    let list_scroll = scene.add(inner, Content::Scroll(rail));
    let (min, align_self) = ((Dim::Auto, px(0.0)), Some(Align::Stretch));
    scene.set_style(list_scroll, Style { grow: 1.0, min, align_self, direction: Direction::Column, ..flow() });
    let list = scene.add(list_scroll, Content::Group);
    let padding = Edges { top: 12.0, right: 0.0, bottom: 12.0, left: 0.0 };
    let rows = Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 6.0), padding, ..flow() };
    scene.set_style(list, rows);
    for (id, source) in &look.games {
        let active = *id == look.game;
        let button = tile(scene, list, 40.0, white(if active { 0.08 } else { 0.0 }), RADIUS_UI);
        if active {
            pill(scene, button, (2.0, 18.0, 11.0), 0.8);
        }
        let image = source.clone().map_or(Content::Group, |source| Content::Image(game_icon(source)));
        let image = scene.add(button, image);
        scene.set_style(image, Style { size: (px(RAIL_ICON), px(RAIL_ICON)), ..flow() });
    }
    if let Some((channel, version)) = &look.version {
        let block = scene.add(inner, Content::Group);
        let auto_top = Edges { top: Dim::Auto, ..Edges::all(px(0.0)) };
        let style = Style {
            direction: Direction::Column,
            align: Align::Center,
            gap: (0.0, 5.0),
            margin: auto_top,
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(block, style);
        let mut upper = label(channel, theme::sans(9.0, 500), white(0.5));
        (upper.upper, upper.tracking_em) = (true, 0.1);
        let node = scene.add(block, Content::Text(upper));
        scene.set_style(node, flow());
        if !version.is_empty() {
            let mut line = label(version, theme::sans(9.0, 400), white(0.5));
            line.tracking_em = 0.06;
            let node = scene.add(block, Content::Text(line));
            scene.set_style(node, flow());
        }
    }
}

// Plants the accent pill that marks the active rail button.
fn pill(scene: &mut Scene, parent: NodeId, (width, height, top): (f32, f32, f32), opacity: f32) {
    let radius = Corners { tl: 0.0, tr: width, br: width, bl: 0.0 };
    let node = scene.add(parent, Content::Box(BoxLook { fill: accent_grad(), radius, ..BoxLook::default() }));
    scene.set_style(node, absolute(edges(px(top), Dim::Auto, Dim::Auto, px(-10.0)), (px(width), px(height))));
    scene.set(node, Property::Opacity, opacity);
}

// ------------ Home's Pieces ------------

// Plants the social links strip on the right edge.
fn plant_socials(scene: &mut Scene, parent: NodeId) {
    let height = SOCIALS.len() as f32 * 48.0 + 16.0;
    let radius = Corners { tl: 11.0, tr: 0.0, br: 0.0, bl: 11.0 };
    let sides = Sides { right: false, ..Sides::all() };
    let strip = scene.add(parent, glass(radius, sides, false));
    let place = edges(Dim::Pct(45.0), px(0.0), Dim::Auto, Dim::Auto);
    let margin = Edges { top: px(-height / 2.0), ..Edges::all(px(0.0)) };
    let style = Style {
        direction: Direction::Column,
        padding: Edges { top: 8.0, bottom: 8.0, ..Edges::all(0.0) },
        margin,
        ..absolute(place, (px(56.0), px(height)))
    };
    scene.set_style(strip, style);
    for mark in SOCIALS {
        let item = scene.add(strip, Content::Group);
        let margin = Edges { top: px(2.0), right: px(6.0), bottom: px(2.0), left: px(6.0) };
        let padding = Edges { left: 10.0, right: 10.0, ..Edges::all(0.0) };
        scene.set_style(
            item,
            Style { size: (Dim::Auto, px(44.0)), align: Align::Center, margin, padding, shrink: 0.0, ..flow() },
        );
        let holder = tile(scene, item, 24.0, white(0.0), 0.0);
        let path = scene.add(holder, Content::Path(filled_path(mark, white(0.9))));
        scene.set_style(path, Style { size: (px(22.0), px(22.0)), ..flow() });
    }
}

// Plants a glass pop-out button of the given width at the bottom of Home.
fn pop(scene: &mut Scene, parent: NodeId, width: f32) -> NodeId {
    let node = scene.add(parent, glass(Corners::all(RADIUS_UI), Sides::all(), true));
    let rise = Edges { top: px(-2.0), ..Edges::all(px(0.0)) };
    let style = Style { size: (px(width), px(48.0)), align: Align::Center, margin: rise, shrink: 0.0, ..flow() };
    scene.set_style(node, style);
    scene.set_clip(node, Clip::Rounded(Corners::all(RADIUS_UI)));
    node
}

// Plants the community tools and quick settings buttons in the bottom right.
fn plant_actions(scene: &mut Scene, parent: NodeId, look: &Look) {
    let row = scene.add(parent, Content::Group);
    let place = edges(Dim::Auto, px(16.0), px(22.0), Dim::Auto);
    scene.set_style(row, Style { align: Align::End, gap: (10.0, 0.0), ..absolute(place, (Dim::Auto, Dim::Auto)) });
    for (shape, words) in [(USERS, &look.words[3]), (SETTINGS, &look.words[4])] {
        let holder = pop(scene, row, 236.0);
        let line = scene.add(holder, Content::Group);
        let padding = Edges { left: 13.0, right: 13.0, ..Edges::all(0.0) };
        scene.set_style(line, Style { align: Align::Center, gap: (10.0, 0.0), padding, grow: 1.0, ..flow() });
        let square = tile(scene, line, 28.0, white(0.07), RADIUS_TILE);
        icon(scene, square, shape, 15.0, white(0.7));
        let mut name = label(words, theme::sans(13.0, 500), white(1.0));
        name.trim = Trim::Ellipsis;
        let node = scene.add(line, Content::Text(name));
        scene.set_style(node, Style { grow: 1.0, min: (px(0.0), Dim::Auto), ..flow() });
        icon(scene, line, CHEVRON_UP, 16.0, white(0.45));
    }
}

// Plants the news card with the still as its banner and placeholder title lines.
fn plant_news(scene: &mut Scene, parent: NodeId, look: &Look) {
    let card = scene.add(parent, glass(Corners::all(11.0), Sides::all(), true));
    scene.set_style(card, Style { size: (px(NEWS_CARD.0), Dim::Auto), direction: Direction::Column, ..flow() });
    scene.set_clip(card, Clip::Rounded(Corners::all(11.0)));
    let banner = scene.add(card, Content::Box(plate(black(0.3), None, 0.0)));
    scene.set_style(banner, Style { size: (Dim::Auto, px(NEWS_CARD.1)), ..flow() });
    plant_still(scene, banner, &look.still, Corners::default());
    let dots = scene.add(banner, Content::Group);
    scene.set_style(dots, absolute(edges(Dim::Auto, px(6.0), px(4.0), Dim::Auto), (Dim::Auto, Dim::Auto)));
    for (index, width) in [14.0, 4.0, 4.0].into_iter().enumerate() {
        let holder = scene.add(dots, Content::Group);
        let padding = Edges { left: 4.0, right: 4.0, ..Edges::all(0.0) };
        scene.set_style(holder, Style { size: (Dim::Auto, px(12.0)), align: Align::Center, padding, ..flow() });
        let dot = scene.add(holder, Content::Box(plate(white(if index == 0 { 1.0 } else { 0.5 }), None, 2.0)));
        scene.set_style(dot, Style { size: (px(width), px(4.0)), ..flow() });
    }
    let head = scene.add(card, Content::Group);
    let padding = Edges { top: 10.0, right: 15.0, bottom: 10.0, left: 15.0 };
    scene.set_style(head, Style { align: Align::Center, gap: (8.0, 0.0), padding, ..flow() });
    icon(scene, head, NEWSPAPER, 14.0, white(0.45));
    text(scene, head, &look.words[0], 12.5, 600, white(0.85));
    let body = scene.add(card, Content::Group);
    let padding = Edges { top: 4.0, right: 9.0, bottom: 10.0, left: 9.0 };
    let style = Style { direction: Direction::Column, padding, min: (Dim::Auto, px(106.0 + 14.0)), ..flow() };
    scene.set_style(body, style);
    for width in TITLE_WIDTHS {
        let line = scene.add(body, Content::Group);
        let padding = Edges { left: 7.0, right: 7.0, ..Edges::all(0.0) };
        let row = Style {
            size: (Dim::Auto, px(33.0)),
            align: Align::Center,
            justify: Align::Between,
            gap: (12.0, 0.0),
            padding,
            ..flow()
        };
        scene.set_style(line, row);
        let title = scene.add(line, Content::Box(plate(white(0.55), None, 3.0)));
        scene.set_style(title, Style { size: (Dim::Pct(width), px(10.0)), ..flow() });
        let date = scene.add(line, Content::Box(plate(white(0.3), None, 3.0)));
        scene.set_style(date, Style { size: (px(34.0), px(8.0)), shrink: 0.0, ..flow() });
    }
}

// Plants the Launch button and, when shown, the playtime pill beside it.
fn plant_start(scene: &mut Scene, parent: NodeId, look: &Look) {
    let row = scene.add(parent, Content::Group);
    scene.set_style(row, Style { align: Align::End, gap: (14.0, 0.0), ..flow() });
    let mut face = plate(white(1.0), None, 12.0);
    face.shadows = vec![START];
    let button = scene.add(row, Content::Box(face));
    let middle = Align::Center;
    scene.set_style(
        button,
        Style { size: (px(200.0), px(46.0)), align: middle, justify: middle, gap: (10.0, 0.0), ..flow() },
    );
    let play =
        scene.add(button, Content::Path(PathLook { stroke: Some((1.5, START_INK)), ..filled_path(PLAY, START_INK) }));
    scene.set_style(play, Style { size: (px(16.0), px(16.0)), ..flow() });
    let mut launch = label(&look.words[1], theme::sans(15.0, 600), START_INK);
    launch.tracking_em = -0.005;
    let node = scene.add(button, Content::Text(launch));
    scene.set_style(node, flow());
    if look.playtime {
        let holder = pop(scene, row, 200.0);
        let line = scene.add(holder, Content::Group);
        let padding = Edges { left: 16.0, right: 16.0, ..Edges::all(0.0) };
        scene.set_style(line, Style { align: Align::Center, gap: (8.0, 0.0), padding, grow: 1.0, ..flow() });
        let clock = icon(scene, line, CLOCK_4, 14.0, white(1.0));
        scene.set(clock, Property::Opacity, 0.75);
        text(scene, line, &look.words[2], 13.0, 500, white(0.7));
        let total = text(scene, line, &fmt_hm(look.minutes), 14.0, 600, white(1.0));
        let auto_left = Edges { left: Dim::Auto, ..Edges::all(px(0.0)) };
        scene.set_style(total, Style { margin: auto_left, ..flow() });
    }
}

// Plants the notification and window buttons strip in the top right.
fn plant_window_buttons(scene: &mut Scene, parent: NodeId) {
    let strip = scene.add(parent, glass(Corners::all(RADIUS_UI), Sides::all(), false));
    let place = edges(px(12.0), px(14.0), Dim::Auto, Dim::Auto);
    let padding = Edges { top: 3.0, right: 7.0, bottom: 3.0, left: 7.0 };
    scene.set_style(strip, Style { align: Align::Center, padding, ..absolute(place, (Dim::Auto, Dim::Auto)) });
    for (shape, size) in [(BELL, 15.0), (MINUS, 15.0), (SQUARE, 14.0), (X, 15.0)] {
        let holder = tile(scene, strip, 30.0, white(0.0), RADIUS_KEY);
        icon(scene, holder, shape, size, white(1.0));
    }
}

// ------------ Card Stages ------------
// The Appearance cards' stages: the Default or Custom tag in a top corner, and the icon card's scene.
// The icon card shows a blurred, dimmed still, a five-game slice of the rail and the big icon with its name.

const RAIL_WINDOW: usize = 5;
const ICON_SHADOW: Shadow = Shadow { dx: 0.0, dy: 10.0, blur: 24.0, spread: -8.0, color: black(0.7), inset: false };
const ICON_RING: Shadow = Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 1.0, color: white(0.12), inset: false };
const BACKDROP_ZOOM: f32 = 1.1;
const BACKDROP_BLUR: f32 = 6.0;
const BACKDROP_DIM: f32 = 0.45;
pub const ICON_STAGE_MIN: f32 = 200.0;
pub const ICON_SIDE: f32 = 84.0;

// Returns up to five games around the picked one, kept inside the list.
pub fn rail_window(games: &[GameId], selected: GameId) -> Vec<GameId> {
    let at = games.iter().position(|id| *id == selected).unwrap_or(0);
    let start = at.saturating_sub(RAIL_WINDOW / 2).min(games.len().saturating_sub(RAIL_WINDOW));
    games.iter().skip(start).take(RAIL_WINDOW).copied().collect()
}

// Returns the pill-shaped panel glass the stage tags sit on.
fn tag_glass() -> Content {
    Content::Glass(GlassLook { radius: theme::pill(22.0), ..theme::glass(Recipe::Panel) })
}

pub struct StageTag {
    text: NodeId,
}

impl StageTag {
    // Plants an empty tag in the stage's top right or top left corner.
    pub fn plant(scene: &mut Scene, parent: NodeId, right: bool) -> StageTag {
        let node = scene.add(parent, tag_glass());
        let (side, away) = (px(10.0), Dim::Auto);
        let inset = if right { edges(side, side, away, away) } else { edges(side, away, away, side) };
        let padding = Edges { top: 5.0, right: 10.0, bottom: 5.0, left: 10.0 };
        scene.set_style(node, Style { padding, ..absolute(inset, (Dim::Auto, Dim::Auto)) });
        let text = scene.add(node, Content::Text(label("", theme::sans(10.0, 600), white(0.85))));
        scene.set_style(text, flow());
        StageTag { text }
    }

    // Sets the tag's text to Custom or Default.
    pub fn dress(&self, scene: &mut Scene, custom: bool) {
        let key = if custom { "settings.appearance.customTag" } else { "settings.appearance.defaultTag" };
        let mut look = label(&t(key), theme::sans(10.0, 600), white(0.85));
        (look.upper, look.tracking_em) = (true, 0.08);
        scene.set_content(self.text, Content::Text(look));
    }
}

struct RailTile {
    id: GameId,
    node: NodeId,
    glow: NodeId,
    image: Option<(NodeId, Option<Source>)>,
    active: Option<bool>,
}

impl RailTile {
    // Plants an empty rail tile with its hidden highlight.
    fn plant(scene: &mut Scene, parent: NodeId, id: GameId) -> RailTile {
        let node = tile(scene, parent, 34.0, white(0.0), RADIUS_TILE);
        let glow = scene.add(node, Content::Box(plate(white(0.08), None, RADIUS_TILE)));
        scene.set_style(glow, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
        RailTile { id, node, glow, image: None, active: None }
    }

    // Fades the tile's highlight to its state and replaces its icon only when the icon changed.
    fn dress(&mut self, scene: &mut Scene, active: bool, source: Option<Source>) {
        if self.active != Some(active) {
            let opacity = if active { 1.0 } else { 0.0 };
            match self.active {
                Some(_) => scene.animate(self.glow, &[(Property::Opacity, opacity)], css(HOVER_MS)),
                None => scene.set(self.glow, Property::Opacity, opacity),
            }
            self.active = Some(active);
        }
        if self.image.as_ref().is_some_and(|(_, shown)| *shown == source) {
            return;
        }
        if let Some((node, _)) = self.image.take() {
            scene.remove(node);
        }
        let image = source.clone().map_or(Content::Group, |source| {
            Content::Image(ImageLook { radius: Corners::all(RADIUS_SMALL), ..ImageLook::of(source) })
        });
        let node = scene.add(self.node, image);
        scene.set_style(node, Style { size: (px(24.0), px(24.0)), ..flow() });
        self.image = Some((node, source));
    }
}

pub struct IconStage {
    pub holder: NodeId,
    backdrop: CrossfadeMedia,
    list: NodeId,
    tiles: Vec<RailTile>,
    name: NodeId,
    tag: StageTag,
}

// Returns the crossfade settings for a still backdrop that never plays.
fn backdrop_props(src: MediaSrc) -> CrossfadeProps {
    CrossfadeProps {
        src,
        playing: false,
        instant: false,
        wave: None,
        mask: None,
        takes_failures: false,
        at: None,
        quick: false,
    }
}

impl IconStage {
    // Plants the icon card's stage, or nothing when there is no scene.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, still: MediaSrc) -> Option<IconStage> {
        let scene = cx.scene()?;
        let stage = scene.add(parent, Content::Box(plate(STAGE, Some((white(0.12), false)), RADIUS_UI)));
        scene.set_style(stage, Style { grow: 1.0, min: (Dim::Auto, px(ICON_STAGE_MIN)), ..flow() });
        scene.set_clip(stage, Clip::Rounded(Corners::all(RADIUS_UI)));
        let veil = scene.add(stage, Content::Group);
        scene.set_style(veil, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
        scene.set(veil, Property::Scale, BACKDROP_ZOOM);
        scene.set(veil, Property::Blur, BACKDROP_BLUR);
        let backdrop = CrossfadeMedia::plant(cx, veil, backdrop_props(still));
        let scene = cx.scene()?;
        let dim = scene.add(veil, Content::Box(plate(black(BACKDROP_DIM), None, 0.0)));
        scene.set_style(dim, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
        let rail = scene.add(stage, Content::Box(plate(RAIL, None, 0.0)));
        let padding = Edges { top: 12.0, bottom: 12.0, ..Edges::all(0.0) };
        let (middle, column) = (Align::Center, Direction::Column);
        let thin = (px(52.0), Dim::Auto);
        scene.set_style(
            rail,
            Style { size: thin, direction: column, align: middle, justify: middle, padding, ..flow() },
        );
        scene.set_clip(rail, Clip::Rounded(Corners::all(0.0)));
        scene.set_access(rail, Access { hidden: true, ..Access::new(Role::Group, "") });
        let list = scene.add(rail, Content::Group);
        scene.set_style(list, Style { direction: Direction::Column, gap: (0.0, 4.0), ..flow() });
        let center = scene.add(stage, Content::Group);
        let gap = (0.0, 10.0);
        let room = Edges::all(16.0);
        scene.set_style(
            center,
            Style { direction: column, align: middle, justify: middle, gap, padding: room, grow: 1.0, ..flow() },
        );
        let mut frame = plate(white(0.0), None, 18.0);
        frame.shadows = vec![ICON_RING, ICON_SHADOW];
        let holder = scene.add(center, Content::Box(frame));
        scene.set_style(holder, Style { size: (px(ICON_SIDE), px(ICON_SIDE)), shrink: 0.0, ..flow() });
        scene.set_clip(holder, Clip::Rounded(Corners::all(18.0)));
        let name = scene.add(center, Content::Text(label("", theme::sans(13.0, 500), white(1.0))));
        scene.set_style(name, flow());
        let tag = StageTag::plant(scene, stage, true);
        Some(IconStage { holder, backdrop, list, tiles: Vec::new(), name, tag })
    }

    // Updates the backdrop, tag, name and rail tiles, keeping tiles for games still shown.
    pub fn dress(
        &mut self,
        cx: &mut Cx<'_>,
        still: MediaSrc,
        rail: Vec<(GameId, bool, Option<Source>)>,
        name: &str,
        custom: bool,
    ) {
        self.backdrop.set(cx, backdrop_props(still));
        let Some(scene) = cx.scene() else {
            return;
        };
        self.tag.dress(scene, custom);
        let mut words = label(name, theme::sans(13.0, 500), white(1.0));
        words.centered = true;
        scene.set_content(self.name, Content::Text(words));
        if rail.iter().map(|shown| shown.0).ne(self.tiles.iter().map(|tile| tile.id)) {
            let (mut kept, gone): (Vec<RailTile>, Vec<RailTile>) =
                self.tiles.drain(..).partition(|tile| rail.iter().any(|shown| shown.0 == tile.id));
            for tile in gone {
                scene.remove(tile.node);
            }
            for (index, (id, ..)) in rail.iter().enumerate() {
                let tile = match kept.iter().position(|tile| tile.id == *id) {
                    Some(at) => kept.remove(at),
                    None => RailTile::plant(scene, self.list, *id),
                };
                scene.reorder(tile.node, index);
                self.tiles.push(tile);
            }
        }
        for (tile, (_, active, source)) in self.tiles.iter_mut().zip(rail) {
            tile.dress(scene, active, source);
        }
    }

    // Passes the event to the backdrop crossfade and tells whether it took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        self.backdrop.event(cx, event).is_some()
    }

    // Releases the backdrop crossfade, leaving the stage nodes to the owner.
    pub fn remove(self, cx: &mut Cx<'_>) {
        self.backdrop.remove(cx);
    }
}

// ------------ Tests ------------
// A moving wallpaper shows its still, the switches and the sidebar's list decide what the preview draws, and its
// pictures are listed at the sizes it draws them.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc::{MediaSlice, MediaType};

    #[test]
    fn a_video_wallpaper_shows_the_still_under_it() {
        let mut stores = Stores::default();
        let video = MediaSlice { kind: MediaType::Custom, path: Some("C:/clips/loop.mp4".into()) };
        stores.customization.wallpaper.insert(GameId::Dna, video);
        assert_eq!(still_of(GameId::Dna, &stores), wallpaper_for(GameId::Dna, None, None, false));
        let picture = MediaSlice { kind: MediaType::Custom, path: Some("C:/pics/mine.png".into()) };
        stores.customization.wallpaper.insert(GameId::Dna, picture.clone());
        assert_eq!(still_of(GameId::Dna, &stores), wallpaper_for(GameId::Dna, Some(&picture), None, false));
    }

    #[test]
    fn the_preview_lists_its_pictures_at_the_sizes_it_draws_them() {
        let mut stores = Stores::default();
        let picture = MediaSlice { kind: MediaType::Custom, path: Some("C:/pics/mine.png".into()) };
        stores.customization.wallpaper.insert(GameId::Dna, picture);
        let still = media_look(&still_of(GameId::Dna, &stores));
        let sized = |pictures: &[(ImageLook, (f32, f32))], area: (f32, f32)| {
            pictures.iter().any(|(look, at)| *at == area && Some(look) == still.as_ref())
        };
        let listed = pictures(&stores, GameId::Dna);
        assert_eq!(still.is_some(), sized(&listed, WIN) && sized(&listed, NEWS_CARD));
        let icons = rail_games(&stores).into_iter().filter(|(_, source)| source.is_some()).count();
        assert_eq!(listed.iter().filter(|(_, at)| *at == (RAIL_ICON, RAIL_ICON)).count(), icons);
        stores.settings.values.insert("hideNewsPanel".into(), "true".into());
        assert!(!sized(&pictures(&stores, GameId::Dna), NEWS_CARD));
    }

    #[test]
    fn the_rail_window_centres_the_game_and_stays_inside_the_list() {
        let games = GameId::ALL.to_vec();
        assert_eq!(rail_window(&games, games[0]), games[..5].to_vec());
        assert_eq!(rail_window(&games, games[6]), games[4..9].to_vec());
        assert_eq!(rail_window(&games, games[15]), games[11..16].to_vec());
        assert_eq!(rail_window(&games[..3], games[1]), games[..3].to_vec());
    }

    #[test]
    fn the_switches_hide_their_parts_and_the_preview_is_a_third_of_the_window() {
        let mut stores = Stores::default();
        assert!(shown(&stores, "hideSocials"));
        stores.settings.values.insert("hideSocials".into(), "true".into());
        assert!(!shown(&stores, "hideSocials"));
        assert_eq!((SCALE, WIN.1 * SCALE), (0.375, 270.0));
    }
}
