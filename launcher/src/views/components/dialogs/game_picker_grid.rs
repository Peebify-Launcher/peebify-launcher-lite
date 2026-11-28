// ------------ Game Picker Grid ------------
// The row of game tiles at the top of the Mods tab. Click one to switch to that game, with a small status line
// under each. Its tile border style is also reused by the first run setup.

use std::collections::HashMap;

use peebify_ui::event::{Access, Event, Focus, Input, Role};
use peebify_ui::image::{ImageLook, Source};
use peebify_ui::look::{Align, BoxLook, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::text::LineHeight;
use peebify_ui::Color;

use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{Hint, HintProps};
use crate::views::components::ui::{activated, flow, label, lit, plain_text, plate, pressable};
use crate::views::data::games::{game, GameId};
use crate::views::lib::custom_media::{icon_fallback, icon_src_for};
use crate::views::lib::motion::{self, HOVER_MS};
use crate::views::store::ui_store;
use crate::views::theme::{self, white, ACCENT_B, CLEAR, RADIUS_UI};

const MAX_PER_ROW: usize = 6;
const GAP: f32 = 8.0;
const PRESS: f32 = 0.97;
const ICON: f32 = 38.0;
const ON_FILL: Color = white(0.07);
const RESTING_ICON: f32 = 0.8;
const TONE_ON: Color = Color { a: 0.8, ..theme::EMERALD_300 };
const TONE_OFF: Color = white(0.55);

// ------------ Tile Border ------------
// The picked tile has an accent hairline and leaves its fill to the caller; the others have a faint hairline and
// fill that brighten on hover. Each is the resting look and the hover look.

// Returns a tile's resting and hover looks, with an accent hairline when it is picked.
pub fn tile_border(active: bool) -> (BoxLook, BoxLook) {
    if active {
        let on = plate(CLEAR, Some((Color { a: 0.55, ..ACCENT_B }, false)), RADIUS_UI);
        return (on.clone(), on);
    }
    let rest = plate(white(0.03), Some((white(0.08), false)), RADIUS_UI);
    (rest, plate(white(0.06), Some((white(0.2), false)), RADIUS_UI))
}

// Returns a tile's resting and hover looks, filling the picked one.
fn tile_looks(active: bool) -> (BoxLook, BoxLook) {
    let (mut rest, mut hover) = tile_border(active);
    if active {
        (rest.fill, hover.fill) = (Fill::Solid(ON_FILL), Fill::Solid(ON_FILL));
    }
    (rest, hover)
}

// Returns how many columns spread the tiles most evenly, at most six.
fn columns_for(count: usize) -> u16 {
    let rows = count.div_ceil(MAX_PER_ROW).max(1);
    count.div_ceil(rows).clamp(1, MAX_PER_ROW) as u16
}

// ------------ Props ------------
// The games to show (every game when none are given) and the status line under each, green when it is on.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    On,
    #[default]
    Off,
}

impl Tone {
    // Returns the status line colour, green when on and soft white when off.
    fn color(self) -> Color {
        match self {
            Tone::On => TONE_ON,
            Tone::Off => TONE_OFF,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Subtitle {
    pub text: String,
    pub tone: Tone,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GamePickerProps {
    pub ids: Option<Vec<GameId>>,
    pub subtitle_for: HashMap<GameId, Subtitle>,
}

impl GamePickerProps {
    // Returns the games to show, every game when none were given.
    fn games(&self) -> Vec<GameId> {
        self.ids.clone().unwrap_or_else(|| GameId::ALL.to_vec())
    }
}

// Returns the game's short name, or its full name when it has none.
fn short_name(id: GameId) -> &'static str {
    let shown = game(id);
    if shown.short.is_empty() {
        shown.name
    } else {
        shown.short
    }
}

// ------------ A Tile ------------
// One game: its icon, dimmed unless picked and swapped for the stock one when it fails to load, its short name and
// its status line, inside a Hint that shows the full name on hover and on keyboard focus.

#[derive(Clone, Debug, PartialEq)]
struct Drawn {
    on: bool,
    subtitle: Subtitle,
}

struct Tile {
    id: GameId,
    hint: Hint,
    node: NodeId,
    icon: NodeId,
    pictured: Option<Source>,
    failed: Option<Source>,
    name: NodeId,
    status: NodeId,
    drawn: Option<Drawn>,
}

// Returns the rounded icon image, or a plain box when there is no picture.
fn icon_content(source: Option<Source>) -> Content {
    match source {
        Some(source) => Content::Image(ImageLook { radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) }),
        None => Content::Box(plate(white(0.06), None, RADIUS_UI)),
    }
}

// Returns the fixed square size of a tile icon.
fn icon_style() -> Style {
    Style { size: (Dim::Px(ICON), Dim::Px(ICON)), shrink: 0.0, ..flow() }
}

impl Tile {
    // Plants a game tile with its icon, name and status line inside a full name tooltip.
    fn plant(cx: &mut Cx, parent: NodeId, id: GameId, source: Option<Source>) -> Option<Tile> {
        let tip = HintProps { tip: Some(game(id).name.to_string()), ..HintProps::default() };
        let mut hint = Hint::plant(cx, parent, tip);
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let node = scene.add(hint.node, Content::Box(tile_looks(false).0));
        let style = Style {
            direction: Direction::Row,
            align: Align::Center,
            gap: (10.0, 0.0),
            padding: Edges::all(11.0),
            grow: 1.0,
            min: (Dim::Px(0.0), Dim::Auto),
            ..flow()
        };
        scene.set_style(node, style);
        scene.set_input(node, pressable(Focus::Stop, false));
        hint.focus_with(node);
        let icon = scene.add(node, icon_content(source.clone()));
        scene.set_style(icon, icon_style());
        let words = scene.add(node, Content::Group);
        scene.set_style(words, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let name = scene.add(words, plain_text());
        let status = scene.add(words, plain_text());
        for line in [name, status] {
            scene.set_style(line, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        }
        Some(Tile { id, hint, node, icon, pictured: source, failed: None, name, status, drawn: None })
    }

    // Swaps the tile icon, using the stock icon when the wanted one failed to load.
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
                let on = self.drawn.as_ref().is_none_or(|drawn| drawn.on);
                scene.set(self.icon, Property::Opacity, if on { 1.0 } else { RESTING_ICON });
            }
        }
        self.pictured = wanted;
    }

    // Draws the tile as picked or not with its status line, skipping when nothing changed.
    fn shade(&mut self, scene: &mut Scene, on: bool, subtitle: Subtitle) {
        let drawn = Drawn { on, subtitle };
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let first = self.drawn.is_none();
        let (rest, hover) = tile_looks(on);
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, hover, Some(PRESS)));
        let access = Access { checked: Some(on), ..Access::new(Role::Button, game(self.id).name) };
        scene.set_access(self.node, access);
        let opacity = if on { 1.0 } else { RESTING_ICON };
        if first {
            scene.set(self.icon, Property::Opacity, opacity);
        } else {
            scene.animate(self.icon, &[(Property::Opacity, opacity)], motion::css(HOVER_MS));
        }
        let mut name = label(short_name(self.id), theme::sans(13.0, 500), if on { white(1.0) } else { white(0.75) });
        name.trim = Trim::Ellipsis;
        let mut status = label(&drawn.subtitle.text, theme::sans(11.0, 400), drawn.subtitle.tone.color());
        (status.trim, status.line_height) = (Trim::Ellipsis, LineHeight::Times(1.4));
        scene.set_content(self.name, Content::Text(name));
        scene.set_content(self.status, Content::Text(status));
        self.drawn = Some(drawn);
    }
}

// ------------ The Grid ------------
// Equal columns, at most six to a row, spread so the rows are as even as they can be.
// It reads the active game and custom icons on every set, so its owner calls set when those stores change.

pub struct GamePickerGrid {
    pub node: NodeId,
    tiles: Vec<Tile>,
    props: GamePickerProps,
}

impl GamePickerGrid {
    // Plants the grid and its tiles.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: GamePickerProps) -> GamePickerGrid {
        let Some(scene) = cx.scene() else {
            return GamePickerGrid { node: parent, tiles: Vec::new(), props };
        };
        let node = scene.add(parent, Content::Group);
        scene.set_input(node, Input::default());
        let mut grid = GamePickerGrid { node, tiles: Vec::new(), props: GamePickerProps::default() };
        grid.dress(cx, props);
        grid
    }

    // Updates the grid with new props and rereads the active game and icons.
    pub fn set(&mut self, cx: &mut Cx, props: GamePickerProps) {
        self.dress(cx, props);
    }

    // Switches the active game when another tile is picked and returns it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<GameId> {
        for tile in &mut self.tiles {
            if tile.hint.event(cx, event) {
                return None;
            }
        }
        if let Event::Image { node, ok: false } = event {
            let tile = self.tiles.iter_mut().find(|tile| tile.icon == *node)?;
            tile.failed = tile.pictured.clone();
            let wanted = tile.pictured.clone();
            let scene = cx.scene()?;
            tile.picture(scene, wanted);
            return None;
        }
        let id = self.tiles.iter().find(|tile| activated(cx, tile.node, event)).map(|tile| tile.id)?;
        if id == cx.stores.ui.active_game {
            return None;
        }
        ui_store::set_active_game(cx, id);
        self.shade(cx);
        Some(id)
    }

    // Removes the grid with every tile's tooltip.
    pub fn remove(self, cx: &mut Cx) {
        for tile in self.tiles {
            tile.hint.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Rebuilds the tiles when the games change, then redraws them.
    fn dress(&mut self, cx: &mut Cx, props: GamePickerProps) {
        let games = props.games();
        if games != self.props.games() || self.tiles.is_empty() {
            for tile in self.tiles.drain(..) {
                tile.hint.remove(cx);
            }
            let style = Style {
                display: Display::Grid,
                columns: Columns::Count(columns_for(games.len())),
                gap: (GAP, GAP),
                margin: Edges { bottom: Dim::Px(16.0), ..Edges::all(Dim::Px(0.0)) },
                ..flow()
            };
            if let Some(scene) = cx.scene() {
                scene.set_style(self.node, style);
            }
            for id in &games {
                let source = icon_src_for(*id, &cx.stores.customization.game_icons);
                if let Some(tile) = Tile::plant(cx, self.node, *id, source) {
                    self.tiles.push(tile);
                }
            }
        }
        self.props = props;
        self.shade(cx);
    }

    // Redraws every tile's icon, picked state and status line.
    fn shade(&mut self, cx: &mut Cx) {
        let active = cx.stores.ui.active_game;
        let wanted: Vec<Option<Source>> =
            self.tiles.iter().map(|tile| icon_src_for(tile.id, &cx.stores.customization.game_icons)).collect();
        let Some(scene) = cx.scene() else {
            return;
        };
        for (tile, source) in self.tiles.iter_mut().zip(wanted) {
            tile.picture(scene, source);
            let subtitle = self.props.subtitle_for.get(&tile.id).cloned().unwrap_or_default();
            tile.shade(scene, tile.id == active, subtitle);
        }
    }
}

// ------------ Tests ------------
// The column count GamePickerGrid.tsx works out, the tile borders shared with first run, the status tones and the
// name each tile shows.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_hold_at_most_six_tiles_and_split_as_evenly_as_they_can() {
        let cases = [(0, 1), (1, 1), (3, 3), (6, 6), (7, 4), (8, 4), (12, 6), (13, 5), (16, 6), (18, 6), (19, 5)];
        for (count, columns) in cases {
            assert_eq!(columns_for(count), columns, "{count} games");
        }
    }

    #[test]
    fn the_picked_tile_has_the_accent_hairline_and_the_others_brighten_on_hover() {
        let line = |look: &BoxLook| look.border.map(|border| (border.color, border.width));
        let (on, on_hover) = tile_border(true);
        assert_eq!(line(&on), Some((Color { r: 212, g: 212, b: 216, a: 0.55 }, 1.0)));
        assert_eq!((on.fill.clone(), on_hover), (Fill::Solid(CLEAR), on.clone()));
        let (off, off_hover) = tile_border(false);
        assert_eq!((off.fill.clone(), line(&off)), (Fill::Solid(white(0.03)), Some((white(0.08), 1.0))));
        assert_eq!((off_hover.fill.clone(), line(&off_hover)), (Fill::Solid(white(0.06)), Some((white(0.2), 1.0))));
        assert_eq!(off_hover.radius, Corners::all(9.0));
        let (picked, picked_hover) = tile_looks(true);
        assert_eq!((picked.fill, picked_hover.fill), (Fill::Solid(white(0.07)), Fill::Solid(white(0.07))));
        assert_eq!(tile_looks(false), tile_border(false));
    }

    #[test]
    fn a_status_line_is_green_when_on_and_soft_white_otherwise() {
        assert_eq!(Tone::On.color(), Color { r: 94, g: 233, b: 181, a: 0.8 });
        assert_eq!(Tone::Off.color(), white(0.55));
        assert_eq!(Subtitle::default().tone, Tone::Off);
    }

    #[test]
    fn every_game_shows_unless_some_are_given_and_tiles_use_the_short_name() {
        assert_eq!(GamePickerProps::default().games(), GameId::ALL.to_vec());
        let some = GamePickerProps { ids: Some(vec![GameId::Zzz, GameId::Wuwa]), ..GamePickerProps::default() };
        assert_eq!(some.games(), vec![GameId::Zzz, GameId::Wuwa]);
        assert_eq!(short_name(GameId::Wuwa), "WW");
        for id in GameId::ALL {
            assert!(!short_name(id).is_empty());
        }
    }
}
