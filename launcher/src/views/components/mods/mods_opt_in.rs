// ------------ Mods Opt-In ------------
// What the Mods tab shows while mod support is off: what mods add, the games they work with, and the risk right
// beside the button that turns them on.

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role, States};
use peebify_ui::image::{ImageLook, Source};
use peebify_ui::look::{Align, BoxLook, Columns, Content, Corners, Dim, Direction, Display, Style};
use peebify_ui::motion::reduced;
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Motion;
use peebify_ui::stage::Stage;
use peebify_ui::text::{Font, LineHeight, TextLook};
use peebify_ui::Color;

use super::fps_unlock_section::FpsUnlockSection;
use crate::views::app::Cx;
use crate::views::components::ui::{activated, flow, label, pad, plain_text, plant_icon, plate, pressable, Icon};
use crate::views::data::games::{game, GameId};
use crate::views::lib::custom_media::{icon_fallback, icon_src_for};
use crate::views::lib::i18n::t;
use crate::views::lib::icons::{ALERT_TRIANGLE, LAYERS, SEARCH};
use crate::views::lib::motion::{HOVER_MS, SPRING_START};
use crate::views::store::mods_store::MOD_RISK_WARNING;
use crate::views::theme::{self, white, RADIUS_SMALL, RADIUS_TILE, RADIUS_UI, START, START_PRESSED, START_RAISED};

const FEATURES: [(&[&str], &str, &str); 2] = [
    (LAYERS, "mods.page.off.library", "mods.page.off.libraryText"),
    (SEARCH, "mods.page.off.browse", "mods.page.off.browseText"),
];
const BUTTON_INK: Color = Color { r: 17, g: 17, b: 17, a: 1.0 };
const BUTTON_RADIUS: f32 = 12.0;
const BUTTON_PRESS: f32 = 0.975;
const BODY_MEASURE: f32 = 50.0;
const RISK_MEASURE: f32 = 62.0;

// ------------ Words ------------
// Each line of text the panel draws, kept by its key so a language change redraws it in place.

#[derive(Clone, Copy)]
struct Words {
    key: &'static str,
    font: Font,
    color: Color,
    leading: LineHeight,
    upper: bool,
    measure: Option<f32>,
}

// Returns a line of text for the key in the given font, colour and line height.
const fn words(key: &'static str, font: Font, color: Color, leading: LineHeight) -> Words {
    Words { key, font, color, leading, upper: false, measure: None }
}

// Returns a small spaced capital line, as used for the badge and the games heading.
fn eyebrow(key: &'static str, color: Color) -> Words {
    Words { upper: true, ..words(key, theme::sans(10.0, 600), color, LineHeight::Times(1.0)) }
}

// Builds the text look of a line in the current language, wrapped at its measure when it has one.
fn look_of(words: Words, ch: f32) -> TextLook {
    let mut look = label(&t(words.key), words.font, words.color);
    look.line_height = words.leading;
    look.wrap = Some(words.measure.map_or(100_000.0, |count| count * ch));
    if words.upper {
        (look.upper, look.tracking_em) = (true, 0.08);
    }
    look
}

// Returns the width of one figure in the font, never less than a pixel.
fn ch_of(cx: &mut Cx, font: Font) -> f32 {
    Stage::of(cx.ui).measure(&label("0", font, white(1.0)), 1.0).width.max(1.0)
}

// ------------ Game Tiles ------------
// One tile per mod-capable game: its icon (the stock one when a custom icon fails), its name cut short to fit, and
// the loader it uses.

#[derive(Clone, Debug, PartialEq)]
pub struct OptInGame {
    pub id: GameId,
    pub variant: String,
}

struct Tile {
    node: NodeId,
    id: GameId,
    icon: NodeId,
    source: Option<Source>,
}

// Returns a game tile's icon picture, or a faint box when there is none.
fn icon_content(source: Option<&Source>) -> Content {
    match source {
        Some(source) => {
            Content::Image(ImageLook { radius: Corners::all(RADIUS_TILE), ..ImageLook::of(source.clone()) })
        }
        None => Content::Box(plate(white(0.06), None, RADIUS_TILE)),
    }
}

// Plants one game tile with its icon, its shortened name and its loader.
fn plant_tile(scene: &mut Scene, parent: NodeId, game_row: &OptInGame, source: Option<Source>) -> Tile {
    let node = scene.add(parent, Content::Box(plate(white(0.05), Some((white(0.08), false)), RADIUS_UI)));
    let min = (Dim::Px(0.0), Dim::Auto);
    let row = Style { align: Align::Center, gap: (10.0, 0.0), padding: pad(13.0, 11.0), min, ..flow() };
    scene.set_style(node, row);
    let icon = scene.add(node, icon_content(source.as_ref()));
    scene.set_style(icon, Style { size: (Dim::Px(30.0), Dim::Px(30.0)), shrink: 0.0, ..flow() });
    let words = scene.add(node, Content::Group);
    scene.set_style(words, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let name = scene.add(words, plain_text());
    let mut name_look = label(game(game_row.id).name, theme::sans(13.0, 500), white(1.0));
    (name_look.trim, name_look.line_height) = (Trim::Ellipsis, LineHeight::Times(18.0 / 13.0));
    scene.set_content(name, Content::Text(name_look));
    scene.set_style(name, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let variant = scene.add(words, plain_text());
    let mut variant_look = label(&game_row.variant, theme::sans(11.5, 500), white(0.55));
    (variant_look.upper, variant_look.line_height) = (true, LineHeight::Times(1.3));
    scene.set_content(variant, Content::Text(variant_look));
    scene.set_style(variant, flow());
    Tile { node, id: game_row.id, icon, source }
}

// ------------ The Panel ------------
// Two faint panels in a column, then the frame rate unlock for a game that has one.
// The first pitches mods beside the Works with tiles, and the second holds the warning and the turn-on button.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptInOut {
    TurnOn,
    Took,
}

pub struct ModsOptIn {
    pub node: NodeId,
    texts: Vec<(NodeId, Words)>,
    side: NodeId,
    grid: NodeId,
    tiles: Vec<Tile>,
    games: Vec<OptInGame>,
    button: NodeId,
    button_text: NodeId,
    fps: Option<FpsUnlockSection>,
}

// Plants one of the faint wrapping panels with its gap, padding and alignment.
fn panel(scene: &mut Scene, parent: NodeId, gap: (f32, f32), padding: (f32, f32), align: Align) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(white(0.05), Some((white(0.08), false)), RADIUS_UI)));
    let padding = pad(padding.0, padding.1);
    scene.set_style(node, Style { direction: Direction::Row, wrap: true, align, gap, padding, ..flow() });
    node
}

// Plants a column group with the given gap.
fn stack(scene: &mut Scene, parent: NodeId, gap: f32) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { direction: Direction::Column, gap: (0.0, gap), ..flow() });
    node
}

// Plants a fixed square box that centres what it holds.
fn square(scene: &mut Scene, parent: NodeId, side: f32, fill: Color, radius: f32) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(fill, None, radius)));
    let (size, middle) = ((Dim::Px(side), Dim::Px(side)), Align::Center);
    scene.set_style(node, Style { size, align: middle, justify: middle, shrink: 0.0, ..flow() });
    node
}

// Returns the turn-on button's white box, with the raised shadow when hovered.
fn button_look(raised: bool) -> BoxLook {
    let shadows = if raised { START_RAISED.to_vec() } else { vec![START] };
    BoxLook { shadows, ..plate(white(1.0), None, BUTTON_RADIUS) }
}

// Returns the turn-on button's hover and press looks, with its slight shrink when pressed.
fn button_states() -> States {
    let press = BoxLook { shadows: vec![START_PRESSED], ..button_look(false) };
    let hover = Some(Content::Box(button_look(true)));
    States { hover, press: Some(Content::Box(press)), press_scale: Some(BUTTON_PRESS), ms: HOVER_MS }
}

// Returns a shrinking column style with the given grow, basis and gap.
fn flex(grow: f32, basis: f32, gap: f32) -> Style {
    let min = (Dim::Px(0.0), Dim::Auto);
    Style { direction: Direction::Column, grow, shrink: 1.0, basis: Dim::Px(basis), min, gap: (0.0, gap), ..flow() }
}

// Returns the figure widths of the pitch and the risk text fonts.
fn measures(cx: &mut Cx) -> (f32, f32) {
    (ch_of(cx, theme::sans(14.0, 400)), ch_of(cx, theme::sans(13.0, 400)))
}

impl ModsOptIn {
    // Plants both panels, the button and the frame rate unlock for the shown game.
    pub fn plant(cx: &mut Cx, parent: NodeId, games: Vec<OptInGame>, shown: GameId) -> ModsOptIn {
        let (body_ch, risk_ch) = measures(cx);
        let Some(scene) = cx.scene() else {
            let (texts, tiles, games, fps) = (Vec::new(), Vec::new(), Vec::new(), None);
            let (node, side, grid, button, button_text) = (parent, parent, parent, parent, parent);
            return ModsOptIn { node, texts, side, grid, tiles, games, button, button_text, fps };
        };
        let face = stack(scene, parent, 0.0);
        let node = stack(scene, face, 18.0);
        let mut texts = Vec::new();
        let mut text = |scene: &mut Scene, parent: NodeId, words: Words, style: Style| {
            let node = scene.add(parent, plain_text());
            scene.set_style(node, style);
            texts.push((node, words));
        };
        let first = panel(scene, node, (44.0, 28.0), (33.0, 31.0), Align::Stretch);
        let lead = scene.add(first, Content::Group);
        scene.set_style(lead, flex(1.25, 400.0, 22.0));
        let top = stack(scene, lead, 10.0);
        let badge = scene.add(top, Content::Box(plate(white(0.1), None, RADIUS_SMALL)));
        scene.set_style(badge, Style { align_self: Some(Align::Start), padding: pad(8.0, 4.0), ..flow() });
        text(scene, badge, eyebrow("mods.page.off.badge", white(0.75)), flow());
        let heading = words("mods.page.off.title", theme::display(22.0, 600), white(1.0), theme::LEADING_TIGHT);
        text(scene, top, heading, flow());
        let pitch = Words {
            measure: Some(BODY_MEASURE),
            ..words("mods.page.off.body", theme::sans(14.0, 400), white(0.8), LineHeight::Times(1.5))
        };
        text(scene, top, pitch, Style { max: (Dim::Px(BODY_MEASURE * body_ch), Dim::Auto), ..flow() });
        let features = stack(scene, lead, 16.0);
        for (shape, title, body) in FEATURES {
            let row = scene.add(features, Content::Group);
            scene.set_style(row, Style { align: Align::Start, gap: (14.0, 0.0), ..flow() });
            let tile = square(scene, row, 36.0, white(0.05), RADIUS_TILE);
            plant_icon(scene, tile, Icon { shape, size: 16.0, spin: false }, white(0.7));
            let lines = stack(scene, row, 2.0);
            let name = words(title, theme::sans(14.0, 500), white(1.0), LineHeight::Times(20.0 / 14.0));
            text(scene, lines, name, flow());
            text(scene, lines, words(body, theme::sans(12.5, 400), white(0.55), theme::LEADING_SNUG), flow());
        }
        let side = scene.add(first, Content::Group);
        scene.set_style(side, flex(1.0, 320.0, 12.0));
        text(scene, side, eyebrow("mods.page.off.worksWith", white(0.55)), flow());
        let grid = scene.add(side, Content::Group);
        let columns = Columns::Count(2);
        scene.set_style(grid, Style { display: Display::Grid, columns, gap: (8.0, 8.0), ..flow() });
        let second = panel(scene, node, (32.0, 20.0), (33.0, 25.0), Align::Center);
        let warning = scene.add(second, Content::Group);
        let (min, basis) = ((Dim::Px(0.0), Dim::Auto), Dim::Px(420.0));
        scene.set_style(warning, Style { align: Align::Start, gap: (16.0, 0.0), grow: 999.0, basis, min, ..flow() });
        let tile = square(scene, warning, 36.0, white(0.05), RADIUS_TILE);
        plant_icon(scene, tile, Icon { shape: ALERT_TRIANGLE, size: 16.0, spin: false }, white(0.7));
        let lines = stack(scene, warning, 5.0);
        let risk =
            words("mods.page.off.riskTitle", theme::display(15.0, 600), white(1.0), LineHeight::Times(20.0 / 15.0));
        text(scene, lines, risk, flow());
        let risk_text = Words {
            measure: Some(RISK_MEASURE),
            ..words(MOD_RISK_WARNING, theme::sans(13.0, 400), white(0.8), LineHeight::Times(1.5))
        };
        text(scene, lines, risk_text, Style { max: (Dim::Px(RISK_MEASURE * risk_ch), Dim::Auto), ..flow() });
        let button = scene.add(second, Content::Box(button_look(false)));
        let size = (Dim::Px(220.0), Dim::Px(46.0));
        scene.set_style(button, Style { size, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() });
        scene.set_input(button, pressable(Focus::Stop, false));
        scene.set_states(button, button_states());
        let button_text = scene.add(button, plain_text());
        scene.set_style(button_text, flow());
        scene.set_input(button_text, Input { hit: Hit::None, ..Input::default() });
        let (tiles, kept) = (Vec::new(), Vec::new());
        let mut opt_in =
            ModsOptIn { node: face, texts, side, grid, tiles, games: kept, button, button_text, fps: None };
        opt_in.relabel(scene, body_ch, risk_ch);
        opt_in.set(cx, games, shown, false);
        opt_in
    }

    // Updates the game tiles and the frame rate unlock, redrawing every line first when asked to relabel.
    pub fn set(&mut self, cx: &mut Cx, games: Vec<OptInGame>, shown: GameId, relabel: bool) {
        if relabel {
            let (body_ch, risk_ch) = measures(cx);
            if let Some(scene) = cx.scene() {
                self.relabel(scene, body_ch, risk_ch);
            }
        }
        let icons = &cx.stores.customization.game_icons;
        let wanted: Vec<Option<Source>> = games.iter().map(|row| icon_src_for(row.id, icons)).collect();
        if let Some(scene) = cx.scene() {
            self.set_tiles(scene, games, wanted);
        }
        FpsUnlockSection::place(cx, self.node, &mut self.fps, shown);
    }

    // Lifts the button on hover, swaps a failed custom icon for the stock one and reports a press.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<OptInOut> {
        if self.fps.as_mut().is_some_and(|section| section.event(cx, event)) {
            return Some(OptInOut::Took);
        }
        match event {
            Event::Hover { node, on } if *node == self.button => {
                let lift = if *on { -1.0 } else { 0.0 };
                let motion = if reduced() { Motion::Instant } else { Motion::Spring(SPRING_START) };
                if let Some(scene) = cx.scene() {
                    scene.animate(self.button, &[(Property::OffsetY, lift)], motion);
                }
                None
            }
            Event::Image { node, ok: false } => {
                let tile = self.tiles.iter_mut().find(|tile| tile.icon == *node)?;
                let fallback = icon_fallback(tile.id).filter(|stock| Some(stock) != tile.source.as_ref());
                if let (Some(stock), Some(scene)) = (fallback, cx.scene()) {
                    scene.set_content(tile.icon, icon_content(Some(&stock)));
                    tile.source = Some(stock);
                }
                Some(OptInOut::Took)
            }
            _ => activated(cx, self.button, event).then_some(OptInOut::TurnOn),
        }
    }

    // Removes the frame rate unlock and the whole panel from the scene.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(section) = self.fps {
            section.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Replants the tiles when the games change, else only swaps icons that changed.
    fn set_tiles(&mut self, scene: &mut Scene, games: Vec<OptInGame>, wanted: Vec<Option<Source>>) {
        if games == self.games {
            for (tile, source) in self.tiles.iter_mut().zip(wanted) {
                if source != tile.source {
                    tile.source = source;
                    scene.set_content(tile.icon, icon_content(tile.source.as_ref()));
                }
            }
            return;
        }
        for tile in self.tiles.drain(..) {
            scene.remove(tile.node);
        }
        let display = if games.is_empty() { Display::None } else { Display::Flex };
        scene.set_style(self.side, Style { display, ..flex(1.0, 320.0, 12.0) });
        for (row, source) in games.iter().zip(wanted) {
            self.tiles.push(plant_tile(scene, self.grid, row, source));
        }
        self.games = games;
    }

    // Redraws every line and the button's label and spoken risk in the current language.
    fn relabel(&self, scene: &mut Scene, body_ch: f32, risk_ch: f32) {
        for (node, words) in &self.texts {
            let ch = if words.measure == Some(RISK_MEASURE) { risk_ch } else { body_ch };
            scene.set_content(*node, Content::Text(look_of(*words, ch)));
        }
        let turn_on = t("mods.page.off.turnOn");
        let mut text = label(&turn_on, theme::sans(15.0, 600), BUTTON_INK);
        text.tracking_em = -0.005;
        scene.set_content(self.button_text, Content::Text(text));
        let description = Some(t(MOD_RISK_WARNING));
        scene.set_access(self.button, Access { description, ..Access::new(Role::Button, &turn_on) });
    }
}

// ------------ Tests ------------
// The button lifts its shadow on hover and drops it while pressed, the eyebrow lines are small capitals, and the pitch stops at its measure.

#[cfg(test)]
mod tests {
    use peebify_ui::look::Fill;

    use super::*;

    #[test]
    fn the_button_raises_its_shadow_on_hover_dips_it_when_pressed_and_keeps_its_corners() {
        assert_eq!(button_look(false).shadows, vec![START]);
        assert_eq!(button_look(true).shadows, START_RAISED.to_vec());
        assert_eq!(button_look(true).radius, Corners::all(BUTTON_RADIUS));
        assert_eq!(button_look(false).fill, Fill::Solid(white(1.0)));
        let states = button_states();
        assert_eq!(states.hover, Some(Content::Box(button_look(true))));
        let pressed = BoxLook { shadows: vec![START_PRESSED], ..button_look(false) };
        assert_eq!((states.press, states.press_scale), (Some(Content::Box(pressed)), Some(BUTTON_PRESS)));
    }

    #[test]
    fn eyebrows_are_small_spaced_capitals_and_the_pitch_wraps_at_its_measure() {
        let badge = look_of(eyebrow("mods.page.off.badge", white(0.75)), 7.0);
        assert!(badge.upper && badge.tracking_em == 0.08 && badge.font.size == 10.0);
        let pitch = Words {
            measure: Some(BODY_MEASURE),
            ..words("mods.page.off.body", theme::sans(14.0, 400), white(0.8), LineHeight::Times(1.5))
        };
        assert_eq!(look_of(pitch, 8.0).wrap, Some(400.0));
        assert_eq!(FEATURES.len(), 2);
    }
}
