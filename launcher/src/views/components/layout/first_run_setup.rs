// ------------ First Run Setup ------------
// The "Which games do you play?" screen shown the first time the launcher opens. Games already installed are
// pre-ticked, and the ones picked become the sidebar. Can be changed later in Settings under Games.

use std::time::Duration;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{
    Align, BoxLook, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Style,
};
use peebify_ui::path::PathLook;
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::{window, Color};

use super::window_controls::{self, WindowControls};
use crate::views::app::Cx;
use crate::views::components::dialogs::game_picker_grid::tile_border;
use crate::views::components::ui::{activated, flow, glyph, label, lit, pad, plate, pressable};
use crate::views::data::games::{game, GameId};
use crate::views::lib::assets;
use crate::views::lib::custom_media::{icon_fallback, icon_src_for};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::CHECK;
use crate::views::lib::motion::{css, fade, HOVER_MS};
use crate::views::store::{library_store, Changed};
use crate::views::theme::{self, accent_grad, black, pill, white, Recipe, ACCENT_A, ACCENT_B, CLEAR, LG, ON_ACCENT};
use crate::views::theme::{RADIUS_UI, XL};

const STATUS_MS: u32 = 120;
const WRAPS: f32 = 100_000.0;
const BODY_SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };
const INSTALLED: Color = Color { r: 94, g: 233, b: 181, a: 0.8 };
const APP_ICON: &str = "/icons/app.png";

// Returns the store changes the setup screen redraws for.
pub fn reads() -> Changed {
    Changed::GAMES | Changed::CUSTOMIZATION | window_controls::reads()
}

// Returns how many game tiles fit in a row at this window width, from two to four.
fn columns_for(width: f32) -> u16 {
    if width >= XL {
        4
    } else if width >= LG {
        3
    } else {
        2
    }
}

// Adds a text node that may shrink below its natural width.
fn text(scene: &mut Scene, parent: NodeId, look: TextLook) -> NodeId {
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    node
}

// Returns the step title's wrapped display text, larger on wide windows.
fn title_look(words: &str, xl: bool) -> Content {
    let mut look = label(words, theme::display(if xl { 34.0 } else { 28.0 }, 600), white(1.0));
    (look.wrap, look.tracking_em) = (Some(WRAPS), -0.02);
    Content::Text(look)
}

// Returns the step blurb's wrapped muted text, larger on wide windows.
fn blurb_look(words: &str, xl: bool) -> Content {
    let mut look = label(words, theme::sans(if xl { 14.0 } else { 13.0 }, 400), white(0.5));
    (look.wrap, look.line_height) = (Some(WRAPS), LineHeight::Times(1.55));
    Content::Text(look)
}

// Returns the status line for how many games are picked, and whether any are.
fn status_words(picked: usize) -> (String, bool) {
    if picked > 0 {
        (tv("setup.status.picked", &[("count", Arg::Number(picked as f64))]), true)
    } else {
        (t("setup.status.nothingPicked"), false)
    }
}

// ------------ The Game Tiles ------------
// A tile per game, two to four to a row by the window's width: its icon (dimmed while off, the stock one if a custom
// one fails), its name and whether it is installed. A picked tile takes the accent tint.

struct GameTile {
    id: GameId,
    node: NodeId,
    icon: NodeId,
    pictured: Option<Source>,
    failed: Option<Source>,
    name: NodeId,
    installed: NodeId,
    drawn: Option<(bool, bool)>,
}

// Returns the rounded icon image, or a plain box when there is no picture.
fn icon_content(source: Option<Source>) -> Content {
    match source {
        Some(source) => Content::Image(ImageLook { radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) }),
        None => Content::Box(plate(white(0.06), None, RADIUS_UI)),
    }
}

// Returns the fixed size style of a game tile's icon.
fn icon_style() -> Style {
    Style { size: (Dim::Px(38.0), Dim::Px(38.0)), shrink: 0.0, ..flow() }
}

// Returns the faint accent gradient a picked tile takes.
fn accent_tint() -> Fill {
    Fill::Linear {
        angle: 135.0,
        stops: vec![(0.0, Color { a: 0.13, ..ACCENT_A }), (1.0, Color { a: 0.13, ..ACCENT_B })],
    }
}

impl GameTile {
    // Adds a game tile with its icon, name line and installed tag.
    fn plant(scene: &mut Scene, grid: NodeId, id: GameId, source: Option<Source>) -> GameTile {
        let node = scene.add(grid, Content::Box(tile_border(false).0));
        let style = Style { align: Align::Center, gap: (10.0, 0.0), padding: Edges::all(12.0), ..flow() };
        scene.set_style(node, Style { min: (Dim::Px(0.0), Dim::Auto), ..style });
        scene.set_input(node, pressable(Focus::Stop, false));
        let icon = scene.add(node, icon_content(source.clone()));
        scene.set_style(icon, icon_style());
        let lines = scene.add(node, Content::Group);
        scene.set_style(lines, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let name = text(scene, lines, label("", theme::sans(12.5, 500), white(1.0)));
        let installed = text(scene, lines, label(&t("setup.games.installed"), theme::sans(11.0, 400), INSTALLED));
        GameTile { id, node, icon, pictured: source, failed: None, name, installed, drawn: None }
    }

    // Shows the wanted icon, falling back to the stock one when that custom icon failed.
    fn picture(&mut self, scene: &mut Scene, wanted: Option<Source>) {
        let wanted = match wanted {
            Some(source) if Some(&source) == self.failed.as_ref() => icon_fallback(self.id),
            other => other,
        };
        if wanted == self.pictured {
            return;
        }
        match (&self.pictured, &wanted) {
            (Some(_), Some(source)) => scene.set_content(self.icon, icon_content(Some(source.clone()))),
            _ => {
                scene.remove(self.icon);
                self.icon = scene.insert(self.node, 0, icon_content(wanted.clone()));
                scene.set_style(self.icon, icon_style());
                let on = self.drawn.is_some_and(|(on, _)| on);
                scene.set(self.icon, Property::Opacity, if on { 1.0 } else { 0.7 });
            }
        }
        self.pictured = wanted;
    }

    // Draws the tile as picked or not and shows the installed tag, skipping when unchanged.
    fn draw(&mut self, scene: &mut Scene, on: bool, installed: bool) {
        if self.drawn == Some((on, installed)) {
            return;
        }
        let (rest, hover) = if on {
            let look = BoxLook { fill: accent_tint(), ..tile_border(true).0 };
            (look.clone(), look)
        } else {
            tile_border(false)
        };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, hover, Some(0.98)));
        let shown = game(self.id).name;
        scene.set_access(self.node, Access { checked: Some(on), ..Access::new(Role::Button, shown) });
        let mut name = label(shown, theme::sans(12.5, 500), if on { white(1.0) } else { white(0.75) });
        name.trim = Trim::Ellipsis;
        scene.set_content(self.name, Content::Text(name));
        let display = if installed { Display::Flex } else { Display::None };
        scene.set_style(self.installed, Style { display, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let opacity = if on { 1.0 } else { 0.7 };
        match self.drawn {
            Some(_) => scene.animate(self.icon, &[(Property::Opacity, opacity)], css(HOVER_MS)),
            None => scene.set(self.icon, Property::Opacity, opacity),
        }
        self.drawn = Some((on, installed));
    }
}

// ------------ The Finish Button ------------
// The accent primary with its check, dimmed a touch while hovered.

struct FinishButton {
    node: NodeId,
    label: NodeId,
    hovered: bool,
}

impl FinishButton {
    // Plants the accent Finish button with its label and check icon.
    fn plant(scene: &mut Scene, parent: NodeId) -> FinishButton {
        let node = scene.add(parent, Content::Box(BoxLook::default()));
        let style = Style { align: Align::Center, gap: (8.0, 0.0), padding: pad(18.0, 9.0), shrink: 0.0, ..flow() };
        scene.set_style(node, style);
        let look = BoxLook { fill: accent_grad(), ..plate(CLEAR, None, RADIUS_UI) };
        scene.set_content(node, Content::Box(look.clone()));
        scene.set_states(node, lit(&look, look.clone(), Some(0.97)));
        scene.set_input(node, pressable(Focus::Stop, false));
        let label = text(scene, node, label("", theme::sans(13.0, 600), ON_ACCENT));
        let look = PathLook { stroke: Some((2.6, ON_ACCENT)), ..glyph(CHECK, ON_ACCENT) };
        let icon = scene.add(node, Content::Path(look));
        scene.set_style(icon, Style { size: (Dim::Px(15.0), Dim::Px(15.0)), shrink: 0.0, ..flow() });
        let mut button = FinishButton { node, label, hovered: false };
        button.words(scene);
        button
    }

    // Writes the Finish button's label in the current language.
    fn words(&mut self, scene: &mut Scene) {
        let words = t("setup.action.finish");
        scene.set_access(self.node, Access::new(Role::Button, &words));
        scene.set_content(self.label, Content::Text(label(&words, theme::sans(13.0, 600), ON_ACCENT)));
    }

    // Fades the Finish button on hover and tells whether it was pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                let opacity = if self.hovered { 0.9 } else { 1.0 };
                if let Some(scene) = cx.scene() {
                    scene.animate(self.node, &[(Property::Opacity, opacity)], css(HOVER_MS));
                }
            }
            return false;
        }
        activated(cx, self.node, event)
    }
}

// ------------ The Screen ------------
// Over the blurred, darkened wallpaper: the brand and the status line on the left; the title, the blurb, the games
// grid and the finish button on the right. The window controls sit on top, without the bell.

struct Panel {
    title: NodeId,
    blurb: NodeId,
    content: NodeId,
    tiles: Vec<GameTile>,
}

pub struct FirstRunSetup {
    pub node: NodeId,
    glow: NodeId,
    aside: NodeId,
    status: NodeId,
    status_key: Option<bool>,
    status_swap: Option<(u32, String)>,
    right: NodeId,
    stage: NodeId,
    panel: Option<Panel>,
    finish: FinishButton,
    controls: WindowControls,
    picked: Vec<GameId>,
    touched: bool,
    size: (f32, f32),
}

impl FirstRunSetup {
    // Builds the whole setup screen with installed games ticked, or nothing when there is no scene.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<FirstRunSetup> {
        let client = window::client(cx.ui, cx.window);
        let look = theme::glass(Recipe::Setup);
        let scene = cx.scene()?;
        let whole = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
        let node = scene.add(parent, Content::Glass(look));
        scene.set_style(node, whole.clone());
        scene.watch_size(node, true);
        let glow = scene.add(node, Content::Box(BoxLook::default()));
        let shade = vec![(0.0, black(0.45)), (0.46, black(0.05)), (1.0, black(0.42))];
        let shade = scene.add(
            node,
            Content::Box(BoxLook { fill: Fill::Linear { angle: 118.0, stops: shade }, ..BoxLook::default() }),
        );
        for layer in [glow, shade] {
            scene.set_style(layer, whole.clone());
            scene.set_input(layer, Input { hit: Hit::None, ..Input::default() });
        }
        let row = scene.add(node, Content::Group);
        scene.set_style(row, Style { direction: Direction::Row, ..whole });
        let aside = scene.add(row, Content::Box(plate(black(0.25), None, 0.0)));
        let brand = scene.add(aside, Content::Group);
        scene.set_style(brand, Style { align: Align::Center, gap: (10.0, 0.0), shrink: 0.0, ..flow() });
        let mark = match assets::source(APP_ICON) {
            Some(source) => Content::Image(ImageLook {
                fit: Fit::Contain,
                radius: Corners::all(RADIUS_UI),
                ..ImageLook::of(source)
            }),
            None => Content::Box(plate(white(0.06), None, RADIUS_UI)),
        };
        let mark = scene.add(brand, mark);
        scene.set_style(mark, Style { size: (Dim::Px(34.0), Dim::Px(34.0)), shrink: 0.0, ..flow() });
        let mut name = label("Peebify", theme::sans(15.0, 600), white(1.0));
        name.tracking_em = -0.01;
        text(scene, brand, name);
        let badge = scene.add(
            brand,
            Content::Box(BoxLook { radius: pill(21.0), ..plate(white(0.05), Some((white(0.1), false)), 0.0) }),
        );
        let pushed = Edges { left: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(badge, Style { padding: pad(10.0, 4.0), margin: pushed, shrink: 0.0, ..flow() });
        let mut words = label(&t("setup.badge"), theme::sans(10.5, 500), white(0.45));
        (words.upper, words.tracking_em) = (true, 0.08);
        text(scene, badge, words);
        let foot = scene.add(aside, Content::Group);
        let pushed = Edges { top: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(
            foot,
            Style {
                direction: Direction::Column,
                margin: pushed,
                padding: Edges { top: 24.0, ..Edges::all(0.0) },
                ..flow()
            },
        );
        let status = text(scene, foot, Self::status_look(""));
        let right = scene.add(row, Content::Group);
        let stage = scene.add(right, Content::Group);
        let filling = Style { direction: Direction::Column, grow: 1.0, min: (Dim::Auto, Dim::Px(0.0)), ..flow() };
        scene.set_style(stage, filling);
        let footer = scene.add(right, Content::Group);
        let ends = Style { align: Align::Center, justify: Align::End, gap: (16.0, 0.0), shrink: 0.0, ..flow() };
        scene.set_style(footer, Style { padding: Edges { top: 20.0, ..Edges::all(0.0) }, ..ends });
        let finish = FinishButton::plant(scene, footer);
        let controls = WindowControls::plant(cx, node, false);
        let mut setup = FirstRunSetup {
            node,
            glow,
            aside,
            status,
            status_key: None,
            status_swap: None,
            right,
            stage,
            panel: None,
            finish,
            controls,
            picked: Vec::new(),
            touched: false,
            size: (client.w, client.h),
        };
        setup.pick_installed(cx);
        setup.plant_panel(cx);
        setup.restyle(cx);
        setup.refresh(cx, false);
        Some(setup)
    }

    // Redraws the setup screen, ticking newly installed games and following the language.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if changed.meets(window_controls::reads()) {
            self.controls.update(cx);
        }
        if changed.meets(Changed::GAMES) {
            self.pick_installed(cx);
        }
        if changed.meets(Changed::LANGUAGE) {
            self.replant(cx);
        }
        self.refresh(cx, true);
    }

    // Handles the status fade, resizes, the window controls, Finish and the game tiles.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Timer(id) if self.status_swap.as_ref().is_some_and(|(timer, _)| timer == id) => {
                if let (Some((_, words)), Some(scene)) = (self.status_swap.take(), cx.scene()) {
                    scene.set_content(self.status, Content::Text(Self::status_look(&words)));
                    scene.animate(self.status, &[(Property::Opacity, 1.0)], fade(STATUS_MS));
                }
                return true;
            }
            Event::Sized { node, rect } if *node == self.node => {
                self.size = (rect.w, rect.h);
                self.restyle(cx);
                return true;
            }
            _ => {}
        }
        if self.controls.event(cx, event) {
            return true;
        }
        if self.finish.event(cx, event) {
            library_store::finish_setup(cx, &self.picked);
            return true;
        }
        self.tile_event(cx, event)
    }

    // Removes the setup screen and its window controls from the scene.
    pub fn remove(self, cx: &mut Cx) {
        self.controls.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // ------------ Acting ------------

    // Ticks or unticks a pressed game tile, or shows its fallback when its icon fails to load.
    fn tile_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Some(panel) = self.panel.as_mut() else {
            return false;
        };
        if let Event::Image { node, ok: false } = event {
            let Some(tile) = panel.tiles.iter_mut().find(|tile| tile.icon == *node) else {
                return false;
            };
            tile.failed = tile.pictured.clone();
            let wanted = tile.pictured.clone();
            if let Some(scene) = cx.scene() {
                tile.picture(scene, wanted);
            }
            return true;
        }
        let Some(id) = panel.tiles.iter().find(|tile| activated(cx, tile.node, event)).map(|tile| tile.id) else {
            return false;
        };
        self.touched = true;
        match self.picked.iter().position(|picked| *picked == id) {
            Some(at) => {
                self.picked.remove(at);
            }
            None => self.picked.push(id),
        }
        self.refresh(cx, true);
        true
    }

    // Ticks the installed games, unless the user has already changed the picks.
    fn pick_installed(&mut self, cx: &mut Cx) {
        if !self.touched {
            let installed = &cx.stores.games.installed;
            self.picked = GameId::ALL.into_iter().filter(|id| installed.contains(id)).collect();
        }
    }

    // ------------ Drawing ------------

    // Redraws the status line and every game tile's icon, tick and installed mark.
    fn refresh(&mut self, cx: &mut Cx, eased: bool) {
        self.draw_status(cx, eased);
        let installed = cx.stores.games.installed.clone();
        let icons: Vec<Option<Source>> =
            GameId::ALL.iter().map(|id| icon_src_for(*id, &cx.stores.customization.game_icons)).collect();
        let (Some(panel), Some(scene)) = (self.panel.as_mut(), cx.scene()) else {
            return;
        };
        for (tile, source) in panel.tiles.iter_mut().zip(icons) {
            tile.picture(scene, source);
            tile.draw(scene, self.picked.contains(&tile.id), installed.contains(&tile.id));
        }
    }

    // Plants the title, blurb and scrolling grid of game tiles.
    fn plant_panel(&mut self, cx: &mut Cx) {
        let xl = self.size.0 >= XL;
        let columns = columns_for(self.size.0);
        let icons: Vec<Option<Source>> =
            GameId::ALL.iter().map(|id| icon_src_for(*id, &cx.stores.customization.game_icons)).collect();
        let Some(scene) = cx.scene() else {
            return;
        };
        let (title_words, blurb_words) = (t("setup.title.games"), t("setup.blurb.games"));
        let node = scene.add(self.stage, Content::Group);
        scene.set_style(
            node,
            Style { direction: Direction::Column, grow: 1.0, min: (Dim::Auto, Dim::Px(0.0)), ..flow() },
        );
        let title = scene.add(node, title_look(&title_words, xl));
        scene.set_style(title, Style { shrink: 0.0, ..flow() });
        scene.set_access(title, Access::new(Role::Heading(1), &title_words));
        scene.set_access(self.node, Access { modal: true, labelled_by: Some(title), ..Access::new(Role::Dialog, "") });
        let blurb = scene.add(node, blurb_look(&blurb_words, xl));
        let below = Edges { top: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(blurb, Style { margin: below, max: (Dim::Px(620.0), Dim::Auto), shrink: 0.0, ..flow() });
        let scroll = scene.add(node, Content::Scroll(BODY_SCROLL));
        let around = Edges { top: Dim::Px(28.0), bottom: Dim::Px(28.0), ..Edges::all(Dim::Px(0.0)) };
        let filling = Style { direction: Direction::Column, grow: 1.0, min: (Dim::Auto, Dim::Px(0.0)), ..flow() };
        scene.set_style(scroll, Style { margin: around, padding: Edges { right: 4.0, ..Edges::all(0.0) }, ..filling });
        let content = scene.add(scroll, Content::Group);
        scene.set_style(content, Self::grid(columns));
        let tiles = GameId::ALL.iter().zip(icons).map(|(id, source)| GameTile::plant(scene, content, *id, source));
        let tiles = tiles.collect();
        self.panel = Some(Panel { title, blurb, content, tiles });
    }

    // Returns the grid style for the given number of tile columns.
    fn grid(columns: u16) -> Style {
        Style { display: Display::Grid, columns: Columns::Count(columns), gap: (8.0, 8.0), shrink: 0.0, ..flow() }
    }

    // Writes the title, blurb, installed marks and Finish label again in the new language.
    fn replant(&mut self, cx: &mut Cx) {
        let xl = self.size.0 >= XL;
        let (title_words, blurb_words) = (t("setup.title.games"), t("setup.blurb.games"));
        if let (Some(panel), Some(scene)) = (self.panel.as_mut(), cx.scene()) {
            scene.set_content(panel.title, title_look(&title_words, xl));
            scene.set_access(panel.title, Access::new(Role::Heading(1), &title_words));
            scene.set_content(panel.blurb, blurb_look(&blurb_words, xl));
            let installed = t("setup.games.installed");
            for tile in &panel.tiles {
                scene.set_content(
                    tile.installed,
                    Content::Text(label(&installed, theme::sans(11.0, 400), INSTALLED)),
                );
            }
            self.finish.words(scene);
        }
        self.status_key = None;
    }

    // Returns the look of the status line text.
    fn status_look(words: &str) -> TextLook {
        let mut look = label(words, theme::sans(12.0, 400), white(0.35));
        look.wrap = Some(WRAPS);
        look
    }

    // Updates the status line, fading between texts when the picked state changes.
    fn draw_status(&mut self, cx: &mut Cx, eased: bool) {
        let (words, key) = status_words(self.picked.len());
        if self.status_key == Some(key) {
            match self.status_swap.as_mut() {
                Some((_, pending)) => *pending = words,
                None => {
                    if let Some(scene) = cx.scene() {
                        scene.set_content(self.status, Content::Text(Self::status_look(&words)));
                    }
                }
            }
            return;
        }
        let first = self.status_key.is_none() || !eased;
        self.status_key = Some(key);
        if first {
            if let Some(scene) = cx.scene() {
                scene.set_content(self.status, Content::Text(Self::status_look(&words)));
            }
            return;
        }
        if let Some(scene) = cx.scene() {
            scene.animate(self.status, &[(Property::Opacity, 0.0)], fade(STATUS_MS));
        }
        let timer = cx.timer(Duration::from_millis(u64::from(STATUS_MS)));
        self.status_swap = Some((timer, words));
    }

    // Sizes the side column, glow, padding and games grid to the current window size.
    fn restyle(&mut self, cx: &mut Cx) {
        let (width, height) = self.size;
        let xl = width >= XL;
        let Some(scene) = cx.scene() else {
            return;
        };
        let size = (760.0 / width.max(1.0), 520.0 / height.max(1.0));
        let stops = vec![(0.0, Color { a: 0.1, ..ACCENT_B }), (0.68, Color { a: 0.0, ..ACCENT_B })];
        scene.set_content(
            self.glow,
            Content::Box(BoxLook { fill: Fill::Radial { at: (0.16, 0.1), size, stops }, ..BoxLook::default() }),
        );
        let (aside, (x, y)) = if xl { (328.0, (36.0, 40.0)) } else { (264.0, (28.0, 32.0)) };
        let column = Style {
            direction: Direction::Column,
            size: (Dim::Px(aside), Dim::Auto),
            padding: pad(x, y),
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(self.aside, column);
        let (x, y) = if xl { (64.0, 48.0) } else { (36.0, 32.0) };
        let filling = Style { direction: Direction::Column, grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() };
        scene.set_style(self.right, Style { padding: pad(x, y), ..filling });
        if let Some(panel) = self.panel.as_ref() {
            scene.set_content(panel.title, title_look(&t("setup.title.games"), xl));
            scene.set_content(panel.blurb, blurb_look(&t("setup.blurb.games"), xl));
            scene.set_style(panel.content, Self::grid(columns_for(width)));
        }
    }
}

// ------------ Tests ------------
// The games grid's columns by width, the accent tint of a picked tile and the status line.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_games_grid_has_two_columns_then_three_at_lg_and_four_at_xl() {
        assert_eq!(columns_for(900.0), 2);
        assert_eq!(columns_for(LG), 3);
        assert_eq!(columns_for(1279.0), 3);
        assert_eq!(columns_for(XL), 4);
    }

    #[test]
    fn the_screen_redraws_for_the_games_and_the_window_controls() {
        assert!(reads().meets(Changed::GAMES) && reads().meets(Changed::NOTIFICATIONS));
    }

    #[test]
    fn a_picked_tile_takes_the_accent_tint_at_thirteen_percent() {
        let Fill::Linear { angle, stops } = accent_tint() else {
            panic!("the tint is a linear gradient");
        };
        assert_eq!(angle, 135.0);
        assert_eq!(stops.iter().map(|(_, color)| color.a).collect::<Vec<_>>(), [0.13, 0.13]);
    }

    #[test]
    fn the_status_line_counts_the_picked_games() {
        assert_eq!(status_words(0), (t("setup.status.nothingPicked"), false));
        assert_eq!(status_words(2), (tv("setup.status.picked", &[("count", Arg::Number(2.0))]), true));
    }
}
