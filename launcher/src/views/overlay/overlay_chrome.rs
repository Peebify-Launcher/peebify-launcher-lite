// ------------ Overlay Chrome ------------
// The overlay's frame around its sections: the veil over the game, the glass bar with the game, the section switch
// and the close button, the glass cards a section fills and their rows, and the crash card.

use peebify_ui::event::{Access, Focus, Hit, Input, Role};
use peebify_ui::image::{Fit, ImageLook};
use peebify_ui::look::{Align, Border, BoxLook, Content, Corners, Dim, Direction, Edges, Fill, Position, Sides, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::stage::Stage;
use peebify_ui::text::TextLook;
use peebify_ui::{window, Color};

use crate::views::app::Cx;
use crate::views::components::layout::toast_layer::ToastLayer;
use crate::views::components::ui::controls::{ActionButton, ButtonProps, SegmentProps, SegmentedControl, Size};
use crate::views::components::ui::tooltip::{IconButton, IconButtonProps, IconLook, Placement};
use crate::views::components::ui::{flow, label, lit, plant_icon, plate, pressable, Icon, Ink};
use crate::views::data::games::{game, GameId};
use crate::views::lib::assets;
use crate::views::lib::format::fmt_hm;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::X;
use crate::views::theme::{self, hairline, white, CLEAR, GLASS_BORDER, GLASS_STRONG, JOB_CARD, RADIUS_CARD, RADIUS_TILE};

const BAR_TOP: f32 = 28.0;
const BAR_GAP: f32 = 20.0;
const SIDE: f32 = 24.0;
const ROW_MOST: f32 = 1120.0;
const ROW_GAP: f32 = 16.0;
const CARD_PAD: f32 = 18.0;
const CARD_GAP: f32 = 14.0;
const CARD_LEAST: f32 = 300.0;
const CARD_SHORTEST: f32 = 160.0;
const HEAD_LEAST: f32 = 36.0;
const LOGO: f32 = 28.0;
const MINUTE_MS: f64 = 60_000.0;
const CRASH_WIDTH: f32 = 420.0;
const CRASH_ROOM: f32 = 0.92;
const ABOVE_CARDS: f32 = 140.0;
const WRAPS: f32 = 100_000.0;
const RULE: Color = white(0.06);
const SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

pub const RELAXED: peebify_ui::text::LineHeight = peebify_ui::text::LineHeight::Times(1.625);
pub const ACTION_PAD: Edges<f32> = Edges { top: 11.0, right: 14.0, bottom: 11.0, left: 12.0 };
pub const FIELD_PAD: Edges<f32> = Edges { top: 11.0, right: 12.0, bottom: 11.0, left: 16.0 };
pub const SWITCH_PAD: Edges<f32> = Edges { top: 14.0, right: 14.0, bottom: 14.0, left: 16.0 };

// ------------ Looks ------------
// The glass every card and the bar wear: the launcher's stronger glass fill with its hairline and the job card's
// shadow, unblurred, since the window cannot see the game behind it. The session line under the game's name.

// Returns the strong glass look, unblurred, that every overlay card and the bar wear.
pub fn card_look() -> BoxLook {
    let border = Some(hairline(GLASS_BORDER));
    BoxLook { fill: Fill::Solid(GLASS_STRONG), border, radius: Corners::all(RADIUS_CARD), shadows: JOB_CARD.to_vec() }
}

// Returns the bar's title and session line for a game, or the overlay title and no-game line.
pub fn session(id: Option<GameId>, started_ms: Option<f64>, now_ms: f64) -> (String, String) {
    let Some(id) = id else {
        return (t("overlay.app.title"), t("overlay.app.noGame"));
    };
    let line = started_ms.map_or_else(String::new, |started| {
        let minutes = ((now_ms - started).max(0.0) / MINUTE_MS).floor();
        tv("overlay.app.thisSession", &[("elapsed", Arg::Text(fmt_hm(minutes)))])
    });
    (game(id).name.to_string(), line)
}

// Returns the width of one digit at the given size, used to measure text widths.
pub fn measure_of(cx: &mut Cx, size: f32) -> f32 {
    Stage::of(cx.ui).measure(&label("0", theme::sans(size, 400), white(1.0)), 1.0).width.max(1.0)
}

// Returns a style that fills its parent from edge to edge.
pub fn filled() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

// Adds a text node that clicks pass through.
pub fn text(scene: &mut Scene, parent: NodeId, look: TextLook) -> NodeId {
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, flow());
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    node
}

// Returns a one-line text look that ends in an ellipsis when it does not fit.
pub fn label_look(words: &str, font: peebify_ui::text::Font, color: Color) -> TextLook {
    let mut look = label(words, font, color);
    look.trim = Trim::Ellipsis;
    look
}

// Returns a text look that wraps with relaxed line spacing.
pub fn wrapped(words: &str, size: f32, color: Color) -> TextLook {
    let mut look = label(words, theme::sans(size, 400), color);
    (look.wrap, look.line_height) = (Some(WRAPS), RELAXED);
    look
}

// Adds a wrapping text node that may shrink below its text's width.
pub fn wrapping(scene: &mut Scene, parent: NodeId, look: TextLook) -> NodeId {
    let node = text(scene, parent, look);
    scene.set_style(node, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    node
}

// ------------ Cards ------------
// A section is a row of glass cards that wraps when the game is narrow. Each card has a head (its title and what sits
// beside it) and a body that scrolls inside the card once the card reaches the room under the bar.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Card {
    pub node: NodeId,
    pub head: NodeId,
    pub scroll: NodeId,
    pub body: NodeId,
    basis: f32,
    grow: f32,
}

// Returns a card's style with its basis and growth, capped at the given height.
fn card_style(basis: f32, grow: f32, most: f32) -> Style {
    Style {
        direction: Direction::Column,
        basis: Dim::Px(basis),
        grow,
        shrink: 1.0,
        min: (Dim::Px(CARD_LEAST), Dim::Auto),
        max: (Dim::Auto, Dim::Px(most.max(CARD_SHORTEST))),
        padding: Edges { top: CARD_PAD, ..Edges::all(0.0) },
        ..flow()
    }
}

impl Card {
    // Plants a glass card with its head and a scrolling body.
    pub fn plant(scene: &mut Scene, parent: NodeId, basis: f32, grow: f32, most: f32) -> Card {
        let node = scene.add(parent, Content::Box(card_look()));
        scene.set_style(node, card_style(basis, grow, most));
        scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        let head = scene.add(node, Content::Group);
        let padding = Edges { top: 0.0, right: CARD_PAD, bottom: 0.0, left: CARD_PAD };
        let least = (Dim::Auto, Dim::Px(HEAD_LEAST));
        let row = Style { align: Align::Center, justify: Align::Between, gap: (12.0, 0.0), padding, min: least, ..flow() };
        scene.set_style(head, Style { shrink: 0.0, ..row });
        let scroll = scene.add(node, Content::Scroll(SCROLL));
        let margin = Edges { top: Dim::Px(CARD_GAP), ..Edges::all(Dim::Px(0.0)) };
        let room = (Dim::Auto, Dim::Px(0.0));
        let fill = Style { direction: Direction::Column, grow: 1.0, shrink: 1.0, min: room, margin, ..flow() };
        scene.set_style(scroll, fill);
        let body = scene.add(scroll, Content::Group);
        let padding = Edges { top: 0.0, right: CARD_PAD, bottom: CARD_PAD, left: CARD_PAD };
        let column = Style { direction: Direction::Column, gap: (0.0, CARD_GAP), padding, shrink: 0.0, ..flow() };
        scene.set_style(body, column);
        Card { node, head, scroll, body, basis, grow }
    }

    // Caps the card at a new height, keeping its basis and growth.
    pub fn fit(&self, scene: &mut Scene, most: f32) {
        scene.set_style(self.node, card_style(self.basis, self.grow, most));
    }
}

// Adds the centred, wrapping row a section's cards sit in.
pub fn row_of_cards(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = scene.add(parent, Content::Group);
    let style = Style {
        wrap: true,
        justify: Align::Center,
        align: Align::Start,
        gap: (ROW_GAP, ROW_GAP),
        size: (Dim::Pct(100.0), Dim::Auto),
        max: (Dim::Px(ROW_MOST), Dim::Auto),
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(node, style);
    node
}

// Adds an empty card title that may shrink with an ellipsis.
pub fn heading(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = text(scene, parent, label_look("", theme::sans(14.0, 500), white(1.0)));
    scene.set_style(node, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    node
}

// Writes a card title and marks it as a level two heading.
pub fn title(scene: &mut Scene, node: NodeId, words: &str) {
    scene.set_content(node, Content::Text(label_look(words, theme::sans(14.0, 500), white(1.0))));
    scene.set_access(node, Access::new(Role::Heading(2), words));
}

// ------------ Rows ------------
// The rows inside a card's group box: a hairline above every row but the first, a title on the left and a control or
// key caps on the right. An action row is a button that lightens on hover, with an icon tile at its left.

// Returns a row's look, with a hairline above every row but the first.
fn row_look(first: bool, fill: Color) -> BoxLook {
    let sides = Sides { top: true, right: false, bottom: false, left: false };
    let border = (!first).then_some(Border { width: 1.0, color: RULE, sides, dashed: false });
    BoxLook { fill: Fill::Solid(fill), border, ..BoxLook::default() }
}

// Adds a card row with its title on the left and its control on the right.
pub fn row(scene: &mut Scene, parent: NodeId, first: bool, padding: Edges<f32>) -> NodeId {
    let node = scene.add(parent, Content::Box(row_look(first, CLEAR)));
    scene.set_style(node, Style { align: Align::Center, justify: Align::Between, gap: (14.0, 0.0), padding, ..flow() });
    node
}

// Resets a row's look, lightening it on hover when it can be pressed.
pub fn ruled(scene: &mut Scene, node: NodeId, first: bool, pressed: bool) {
    scene.set_content(node, Content::Box(row_look(first, CLEAR)));
    if pressed {
        scene.set_states(node, lit(&row_look(first, CLEAR), row_look(first, white(0.05)), None));
    }
}

// Makes a row pressable and gives it its hover look.
pub fn press_row(scene: &mut Scene, node: NodeId, first: bool) {
    scene.set_input(node, pressable(Focus::Stop, false));
    ruled(scene, node, first, true);
}

// Adds a row's title, which takes the room the control leaves.
pub fn row_title(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = text(scene, parent, label("", theme::sans(14.0, 500), white(1.0)));
    scene.set_style(node, Style { grow: 1.0, shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    node
}

// Adds an icon tile to a row and returns the icon node.
pub fn tile(scene: &mut Scene, parent: NodeId, shape: &'static [&'static str], color: Color) -> NodeId {
    let tile = scene.add(parent, Content::Box(plate(white(0.05), None, RADIUS_TILE)));
    let (side, middle) = ((Dim::Px(36.0), Dim::Px(36.0)), Align::Center);
    scene.set_style(tile, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
    scene.set_input(tile, Input { hit: Hit::None, ..Input::default() });
    plant_icon(scene, tile, Icon { shape, size: 16.0, spin: false }, color)
}

// ------------ The Tree ------------
// Back to front: the veil over the whole game, then the bar and the area the section's cards sit in.
// That area scrolls when the cards wrap past the window, and the toasts get a layer of their own above the viewer.

pub struct Tree {
    pub shell: NodeId,
    pub veil: NodeId,
    pub stage: NodeId,
    pub title: NodeId,
    pub line: NodeId,
    pub sections: SegmentedControl,
    pub close: IconButton,
    pub area: NodeId,
    pub body: NodeId,
    pub toasts: ToastLayer,
}

// Returns the bar's close button props with its label and tooltip.
pub fn close_props() -> IconButtonProps {
    let look = IconLook {
        side: 28.0,
        radius: RADIUS_TILE,
        fill: CLEAR,
        hover_fill: white(0.1),
        ink: Ink { rest: white(0.7), hover: white(1.0) },
        press_scale: None,
    };
    IconButtonProps {
        label: t("overlay.app.closeOverlay"),
        tip: Some(t("overlay.app.closeTitle")),
        placement: Placement::Bottom,
        icon: Some(Icon { shape: X, size: 14.0, spin: false }),
        look,
        ..IconButtonProps::default()
    }
}

// Guesses the room the cards get from the window's height before the area is measured.
pub fn room_guess(cx: &mut Cx) -> f32 {
    room_in(window::client(cx.ui, cx.window).h - ABOVE_CARDS)
}

// Returns the room the cards get in an area of the given height.
pub fn room_in(area: f32) -> f32 {
    area - SIDE
}

// Adds a plain group node with the given style.
fn group(scene: &mut Scene, parent: NodeId, style: Style) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, style);
    node
}

impl Tree {
    // Plants the veil, the bar with the game and its controls, the scrolling cards area and the toasts.
    pub fn plant(cx: &mut Cx, root: NodeId, toast_root: NodeId) -> Option<Tree> {
        let scene = cx.scene()?;
        let shell = group(scene, root, filled());
        let veil = scene.add(shell, Content::Box(BoxLook { fill: theme::game_veil(), ..BoxLook::default() }));
        scene.set_style(veil, filled());
        scene.set_input(veil, Input { hit: Hit::Box, ..Input::default() });
        let inset = Edges { top: Dim::Px(BAR_TOP), ..Edges::all(Dim::Px(0.0)) };
        let padding = Edges { top: 0.0, right: SIDE, bottom: 0.0, left: SIDE };
        let column = Style { direction: Direction::Column, align: Align::Center, gap: (0.0, BAR_GAP), padding, ..filled() };
        let stage = group(scene, shell, Style { inset, ..column });
        let bar = scene.add(stage, Content::Box(card_look()));
        let padding = Edges { top: 8.0, right: 10.0, bottom: 8.0, left: 12.0 };
        let most = (Dim::Pct(100.0), Dim::Auto);
        scene.set_style(bar, Style { align: Align::Center, gap: (14.0, 0.0), padding, max: most, shrink: 0.0, ..flow() });
        scene.set_input(bar, Input { hit: Hit::Box, ..Input::default() });
        let logo = assets::source("/icons/app.png").map(|source| ImageLook {
            fit: Fit::Contain,
            radius: Corners::all(RADIUS_TILE),
            ..ImageLook::of(source)
        });
        let logo = scene.add(bar, logo.map_or(Content::Group, Content::Image));
        scene.set_style(logo, Style { size: (Dim::Px(LOGO), Dim::Px(LOGO)), shrink: 0.0, ..flow() });
        let names = Style {
            direction: Direction::Column,
            gap: (0.0, 2.0),
            shrink: 1.0,
            min: (Dim::Px(0.0), Dim::Auto),
            ..flow()
        };
        let names = group(scene, bar, names);
        let title = text(scene, names, label_look("", theme::sans(13.5, 600), white(1.0)));
        let line = text(scene, names, label_look("", theme::sans(11.5, 500), white(0.55)));
        let margin = Edges { left: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
        let switch_at = group(scene, bar, Style { margin, shrink: 0.0, ..flow() });
        let close_at = group(scene, bar, Style { shrink: 0.0, ..flow() });
        let area = scene.add(stage, Content::Scroll(SCROLL));
        let fill = Style { grow: 1.0, min: (Dim::Auto, Dim::Px(0.0)), align_self: Some(Align::Stretch), ..flow() };
        scene.set_style(area, Style { direction: Direction::Column, ..fill });
        scene.watch_size(area, true);
        let padding = Edges { bottom: SIDE, ..Edges::all(0.0) };
        let centred = Style { direction: Direction::Column, align: Align::Center, padding, shrink: 0.0, ..flow() };
        let body = group(scene, area, centred);
        let sections = SegmentedControl::plant(cx, switch_at, SegmentProps::default());
        let close = IconButton::plant(cx, close_at, close_props());
        let toasts = ToastLayer::plant(cx, toast_root, true);
        Some(Tree { shell, veil, stage, title, line, sections, close, area, body, toasts })
    }

    // Removes the section switch and the close button.
    pub fn remove(self, cx: &mut Cx) {
        self.sections.remove(cx);
        self.close.remove(cx);
    }
}

// ------------ The Crash Card ------------
// When a section cannot be built the overlay gives way to one glass card under where the bar was: the error is in
// the log, Reload builds the overlay again and Close (or Escape) closes it.

pub struct Crash {
    pub node: NodeId,
    pub reload: ActionButton,
    pub close: ActionButton,
}

impl Crash {
    // Plants the crash card with its title, body and Reload and Close buttons.
    pub fn plant(cx: &mut Cx, root: NodeId) -> Option<Crash> {
        let width = window::client(cx.ui, cx.window).w * CRASH_ROOM;
        let scene = cx.scene()?;
        let padding = Edges { top: BAR_TOP, ..Edges::all(0.0) };
        let node = group(scene, root, Style { direction: Direction::Column, align: Align::Center, padding, ..filled() });
        let card = scene.add(node, Content::Box(card_look()));
        let style = Style {
            direction: Direction::Column,
            size: (Dim::Px(CRASH_WIDTH), Dim::Auto),
            max: (Dim::Px(width), Dim::Auto),
            gap: (0.0, 16.0),
            padding: Edges::all(22.0),
            ..flow()
        };
        scene.set_style(card, style);
        scene.set_input(card, Input { hit: Hit::Box, ..Input::default() });
        text(scene, card, label(&t("overlay.crash.title"), theme::sans(15.0, 600), white(1.0)));
        text(scene, card, wrapped(&t("overlay.crash.body"), 12.5, white(0.6)));
        let row = group(scene, card, Style { gap: (8.0, 0.0), ..flow() });
        let button = |key: &str| ButtonProps { label: t(key), size: Size::Compact, ..ButtonProps::default() };
        let reload = ActionButton::plant(cx, row, button("overlay.crash.reload"));
        let close = ActionButton::plant(cx, row, button("common.close"));
        Some(Crash { node, reload, close })
    }

    // Removes the crash card and its buttons.
    pub fn remove(self, cx: &mut Cx) {
        self.reload.remove(cx);
        self.close.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Tests ------------
// The bar's two lines for a game and its session, the veil's three stops and the cards' glass.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_names_the_game_and_its_session() {
        assert_eq!(session(None, Some(0.0), 1.0), (t("overlay.app.title"), t("overlay.app.noGame")));
        let name = game(GameId::Wuwa).name.to_string();
        assert_eq!(session(Some(GameId::Wuwa), None, 1.0), (name.clone(), String::new()));
        let started = 1_000_000.0;
        let (_, line) = session(Some(GameId::Wuwa), Some(started), started + 72.5 * MINUTE_MS);
        assert_eq!(line, format!("{} this session", fmt_hm(72.0)));
        let (_, early) = session(Some(GameId::Wuwa), Some(started), started - MINUTE_MS);
        assert_eq!(early, format!("{} this session", fmt_hm(0.0)));
    }

    #[test]
    fn the_veil_darkens_the_top_and_bottom_and_the_cards_wear_the_strong_glass() {
        let Fill::Linear { angle, stops } = theme::game_veil() else {
            panic!("the veil is not a linear gradient");
        };
        assert_eq!(angle, 180.0);
        let shades: Vec<(f32, f32)> = stops.iter().map(|(at, color)| (*at, color.a)).collect();
        assert_eq!(shades, vec![(0.0, 0.4), (0.34, 0.14), (1.0, 0.5)]);
        let look = card_look();
        assert_eq!((look.fill, look.radius), (Fill::Solid(GLASS_STRONG), Corners::all(11.0)));
        assert_eq!((look.border.map(|line| line.color), look.shadows), (Some(GLASS_BORDER), JOB_CARD.to_vec()));
        assert_eq!(row_look(true, CLEAR).border, None);
        assert!(row_look(false, CLEAR).border.is_some_and(|line| line.sides.top && !line.sides.bottom));
    }
}
