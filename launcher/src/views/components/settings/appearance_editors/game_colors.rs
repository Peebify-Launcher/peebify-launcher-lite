// ------------ Game Colors ------------
// The Appearance tab's playtime chart colours: a sample week of play in the sidebar games' colours, whose bars fade to
// a new colour, beside one row per game with its colour as text, a swatch for the colour picker and a reset.

use std::collections::HashMap;

use chrono::{Local, TimeZone};
use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::image::{ImageLook, Source};
use peebify_ui::look::{Align, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges};
use peebify_ui::look::{Position, Shadow, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::Color;

use super::{card, dress_heading, head_lines, section_node, sidebar_games, stage};
use crate::views::app::Cx;
use crate::views::components::ui::color_picker::{ColorOut, ColorPopover, ColorProps};
use crate::views::components::ui::panels::{GroupLabel, LabelProps};
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement};
use crate::views::components::ui::{activated, flow, ink_to, label, lit, plain_text, plant_icon, plate, pressable};
use crate::views::components::ui::{Icon, Ink};
use crate::views::data::games::{game, game_color, is_game_color, GameId, GAMES};
use crate::views::lib::custom_media::icon_src_for;
use crate::views::lib::format::{fmt_date, DateParts};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::ROTATE_CCW;
use crate::views::lib::motion::{css, HOVER_MS};
use crate::views::store::customization_store::set_playtime_color;
use crate::views::store::Changed;
use crate::views::theme::{self, black, white, RADIUS_SMALL, RADIUS_TILE, RADIUS_TINY, RADIUS_UI};

const SAMPLE_WEEK_MINUTES: [&[f32]; 7] = [
    &[46.0, 22.0],
    &[30.0, 34.0, 12.0],
    &[40.0, 18.0],
    &[58.0, 18.0],
    &[26.0, 20.0, 16.0],
    &[48.0, 28.0, 10.0],
    &[44.0, 36.0],
];
const EXTRA_PRESETS: [&str; 4] = ["#ffffff", "#f472b6", "#34d399", "#60a5fa"];
const RESET_INK: Ink = Ink { rest: white(0.6), hover: white(1.0) };
const SWATCH_HOVER: f32 = 1.06;
const SWATCH_PRESS: f32 = 0.96;
const BAR_FADE_MS: u32 = 200;

// ------------ Colour Rules ------------
// A game's chart colour as text, the presets the colour picker offers and the weekday names under the sample chart.

// Writes a color as a lower case six digit hex code with its hash.
fn hex(color: Color) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)
}

// Returns the game's chart color as hex, its custom one when valid, else its own.
fn color_text(id: GameId, overrides: &HashMap<GameId, String>) -> String {
    let custom = overrides.get(&id).map(String::as_str);
    match custom.filter(|custom| is_game_color(Some(custom))) {
        Some(custom) => custom.to_string(),
        None => hex(game_color(id.as_str(), None)),
    }
}

// Returns up to sixteen distinct preset colors: every game's own, then a few extras.
fn color_presets() -> Vec<String> {
    let mut presets: Vec<String> = Vec::new();
    for color in GAMES.iter().map(|shown| hex(shown.color)).chain(EXTRA_PRESETS.map(str::to_string)) {
        if !presets.contains(&color) {
            presets.push(color);
        }
    }
    presets.truncate(16);
    presets
}

// Returns the seven weekday names, Monday first, in the user's date format.
fn weekday_labels() -> Vec<String> {
    let parts = DateParts { weekday: true, day: false, month: false, year: false };
    (1..=7)
        .map(|day| {
            let noon = Local.with_ymd_and_hms(2024, 1, day, 12, 0, 0).single();
            noon.map(|at| fmt_date(at.timestamp_millis() as f64, parts)).unwrap_or_default()
        })
        .collect()
}

// ------------ Rows And Chart ------------
// A sample week of play drawn in the sidebar games' colours beside one row per game: its colour as text, a swatch
// that opens the colour picker, and a reset that rests until the colour is custom.

struct ColorRow {
    id: GameId,
    node: NodeId,
    image: NodeId,
    face: Option<NodeId>,
    source: Option<Source>,
    name: NodeId,
    value: NodeId,
    swatch: NodeId,
    hint: Hint,
    reset: NodeId,
    reset_icon: NodeId,
    popover: Option<ColorPopover>,
    drawn: Option<(String, bool, bool)>,
    reset_hovered: bool,
}

// Returns the swatch's look in the given color, ringed while its picker is open.
fn swatch_look(value: &str, open: bool) -> BoxLook {
    let color = crate::views::components::ui::color_picker::color_of(value);
    let border = if open { white(0.7) } else { white(0.15) };
    let mut look = plate(color, Some((border, false)), RADIUS_SMALL);
    if open {
        look.shadows = vec![Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 2.0, color: white(0.25), inset: false }];
    }
    look
}

impl ColorRow {
    // Adds a game's color row with its icon slot, name, hex text, swatch and reset button.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, id: GameId) -> Option<ColorRow> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Box(plate(white(0.0), None, RADIUS_TILE)));
        let padding = Edges { top: 7.0, right: 8.0, bottom: 7.0, left: 8.0 };
        scene.set_style(node, Style { align: Align::Center, gap: (12.0, 0.0), padding, ..flow() });
        let image = scene.add(node, Content::Group);
        scene.set_style(image, Style { size: (Dim::Px(22.0), Dim::Px(22.0)), shrink: 0.0, ..flow() });
        let name = scene.add(node, plain_text());
        scene.set_style(name, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let value = scene.add(node, plain_text());
        scene.set_style(value, Style { shrink: 0.0, ..flow() });
        let swatch = scene.add(node, Content::Box(swatch_look("#888888", false)));
        scene.set_style(swatch, Style { size: (Dim::Px(34.0), Dim::Px(24.0)), shrink: 0.0, ..flow() });
        scene.set_input(swatch, pressable(Focus::Stop, false));
        let mut hint = Hint::plant(cx, node, HintProps { placement: Placement::Left, ..HintProps::default() });
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
        let reset = scene.add(hint.node, Content::Box(plate(white(0.04), Some((white(0.08), false)), RADIUS_SMALL)));
        let (side, middle) = ((Dim::Px(24.0), Dim::Px(24.0)), Align::Center);
        scene.set_style(reset, Style { size: side, align: middle, justify: middle, ..flow() });
        let reset_icon = plant_icon(scene, reset, Icon { shape: ROTATE_CCW, size: 12.0, spin: false }, white(1.0));
        scene.set_input(reset_icon, Input { hit: Hit::None, ..Input::default() });
        hint.focus_with(reset);
        let row = ColorRow {
            id,
            node,
            image,
            face: None,
            source: None,
            name,
            value,
            swatch,
            hint,
            reset,
            reset_icon,
            popover: None,
            drawn: None,
            reset_hovered: false,
        };
        Some(row)
    }

    // Refreshes the row's icon, hex text, swatch and reset, redrawing only what changed.
    fn dress(&mut self, cx: &mut Cx<'_>, value: String, custom: bool) {
        let source = icon_src_for(self.id, &cx.stores.customization.game_icons);
        let open = self.popover.as_ref().is_some_and(|popover| !popover.closing());
        let name = game(self.id).name;
        let named = [("game", Arg::Text(name.to_string()))];
        let tip = custom.then(|| tv("settings.appearance.resetColorTip", &named));
        self.hint.set(cx, HintProps { tip, placement: Placement::Left, wrap: None });
        if let Some(popover) = self.popover.as_mut() {
            let label = tv("settings.appearance.colorFor", &named);
            popover.set(cx, ColorProps { anchor: self.swatch, value: value.clone(), presets: color_presets(), label });
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        if source != self.source {
            if let Some(face) = self.face.take() {
                scene.remove(face);
            }
            self.face = source.clone().map(|source| {
                let look = ImageLook { radius: Corners::all(RADIUS_TINY), ..ImageLook::of(source) };
                let face = scene.add(self.image, Content::Image(look));
                scene.set_style(face, Style { size: (Dim::Px(22.0), Dim::Px(22.0)), shrink: 0.0, ..flow() });
                scene.set_input(face, Input { hit: Hit::None, ..Input::default() });
                face
            });
            self.source = source;
        }
        let drawn = (value.clone(), custom, open);
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let rest = plate(white(if open { 0.04 } else { 0.0 }), None, RADIUS_TILE);
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, plate(white(0.04), None, RADIUS_TILE), None));
        let mut words = label(name, theme::sans(13.0, 400), white(0.8));
        words.trim = Trim::Ellipsis;
        scene.set_content(self.name, Content::Text(words));
        let mut code = label(&value, theme::tailwind_mono(11.5, 400), white(0.55));
        code.upper = true;
        scene.set_content(self.value, Content::Text(code));
        let swatch = swatch_look(&value, open);
        scene.set_content(self.swatch, Content::Box(swatch.clone()));
        scene.set_states(self.swatch, lit(&swatch, swatch.clone(), Some(SWATCH_PRESS / SWATCH_HOVER)));
        let change = tv("settings.appearance.changeColor", &named);
        scene.set_access(self.swatch, Access { expanded: Some(open), ..Access::new(Role::Button, &change) });
        let input = pressable(Focus::Stop, !custom);
        scene.set_input(self.reset, Input { disabled: false, inert: !custom, ..input });
        scene.set_access(self.reset, Access::new(Role::Button, &tv("settings.appearance.resetColor", &named)));
        scene.set(self.reset, Property::Opacity, if custom { 1.0 } else { 0.25 });
        self.drawn = Some(drawn);
        self.shade(scene);
    }

    // Brightens the reset button and its icon while hovered.
    fn shade(&self, scene: &mut Scene) {
        let hovered = self.reset_hovered;
        let fill = if hovered { white(0.1) } else { white(0.04) };
        scene.set_content(self.reset, Content::Box(plate(fill, Some((white(0.08), false)), RADIUS_SMALL)));
        ink_to(scene, self.reset_icon, RESET_INK, hovered);
    }

    // Opens or closes the color picker, saves picked colors, and resets to the game's own color.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        if let Some(popover) = self.popover.as_mut() {
            match popover.event(cx, event) {
                Some(ColorOut::Changed(hex)) => {
                    set_playtime_color(cx, self.id, Some(&hex));
                    return true;
                }
                Some(ColorOut::Closed) => {
                    self.relook(cx);
                    return true;
                }
                Some(ColorOut::Gone) => {
                    self.popover = None;
                    self.relook(cx);
                    return true;
                }
                None => {}
            }
        }
        self.hint.event(cx, event);
        if let (Event::Hover { node, on }, Some(scene)) = (event, cx.scene()) {
            if *node == self.reset {
                self.reset_hovered = *on;
                self.shade(scene);
            }
            if *node == self.swatch {
                scene.animate(self.swatch, &[(Property::Scale, if *on { SWATCH_HOVER } else { 1.0 })], css(HOVER_MS));
            }
        }
        if activated(cx, self.swatch, event) {
            match self.popover.as_mut() {
                Some(popover) if !popover.closing() => popover.close(cx),
                Some(_) => {}
                None => {
                    let value = self.drawn.as_ref().map(|drawn| drawn.0.clone()).unwrap_or_default();
                    let label =
                        tv("settings.appearance.colorFor", &[("game", Arg::Text(game(self.id).name.to_string()))]);
                    let props = ColorProps { anchor: self.swatch, value, presets: color_presets(), label };
                    self.popover = ColorPopover::open(cx, props);
                }
            }
            self.relook(cx);
            return true;
        }
        let custom = self.drawn.as_ref().is_some_and(|drawn| drawn.1);
        if custom && activated(cx, self.reset, event) {
            set_playtime_color(cx, self.id, None);
            return true;
        }
        false
    }

    // Redraws the row with its current color, for when the picker opens or closes.
    fn relook(&mut self, cx: &mut Cx<'_>) {
        if let Some((value, custom, _)) = self.drawn.take() {
            self.dress(cx, value, custom);
        }
    }

    // Removes the row with its picker and hint.
    fn remove(self, cx: &mut Cx<'_>) {
        if let Some(popover) = self.popover {
            popover.remove(cx);
        }
        self.hint.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

pub struct GameColorsCard {
    pub node: NodeId,
    heading: GroupLabel,
    title: (NodeId, NodeId),
    chart: NodeId,
    pieces: Vec<Piece>,
    days: Vec<NodeId>,
    grid: NodeId,
    rows: Vec<ColorRow>,
}

struct Piece {
    slot: usize,
    base: NodeId,
    fresh: NodeId,
    color: Option<Color>,
}

impl Piece {
    // Adds one bar piece of the sample chart at the given height, still uncolored.
    fn plant(scene: &mut Scene, column: NodeId, slot: usize, minutes: f32) -> Piece {
        let base = scene.add(column, Content::Box(plate(white(0.0), None, 3.0)));
        scene.set_style(base, Style { size: (Dim::Auto, Dim::Px(minutes)), shrink: 0.0, ..flow() });
        let fresh = scene.add(base, Content::Box(plate(white(0.0), None, 3.0)));
        let cover = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
        scene.set_style(fresh, cover);
        Piece { slot, base, fresh, color: None }
    }

    // Colors the bar piece, fading the new color in over the old one after the first time.
    fn tint(&mut self, scene: &mut Scene, color: Color) {
        match self.color.replace(color) {
            Some(was) if was == color => {}
            Some(was) => {
                scene.set_content(self.base, Content::Box(plate(was, None, 3.0)));
                scene.set_content(self.fresh, Content::Box(plate(color, None, 3.0)));
                scene.set(self.fresh, Property::Opacity, 0.0);
                scene.animate(self.fresh, &[(Property::Opacity, 1.0)], css(BAR_FADE_MS));
            }
            None => scene.set_content(self.fresh, Content::Box(plate(color, None, 3.0))),
        }
    }
}

// Adds the sample week's stacked bars and the weekday labels under them.
fn plant_week(scene: &mut Scene, chart: NodeId) -> (Vec<Piece>, Vec<NodeId>) {
    let (mut pieces, mut days) = (Vec::new(), Vec::new());
    for parts in sample_week() {
        let column = scene.add(chart, Content::Group);
        let stack = Style {
            direction: Direction::Column,
            justify: Align::End,
            gap: (0.0, 2.0),
            grow: 1.0,
            basis: Dim::Px(0.0),
            ..flow()
        };
        scene.set_style(column, stack);
        for (slot, minutes) in parts.into_iter().rev() {
            pieces.push(Piece::plant(scene, column, slot, minutes));
        }
        let day = scene.add(column, plain_text());
        let inset = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(-18.0), left: Dim::Px(0.0) };
        scene.set_style(day, Style { position: Position::Absolute, inset, ..Style::default() });
        days.push(day);
    }
    (pieces, days)
}

// Returns the sample week's play per day, each piece numbered by its color slot in order.
fn sample_week() -> Vec<Vec<(usize, f32)>> {
    let mut slot = 0;
    SAMPLE_WEEK_MINUTES
        .iter()
        .map(|day| {
            day.iter()
                .map(|minutes| {
                    slot += 1;
                    (slot - 1, *minutes)
                })
                .collect()
        })
        .collect()
}

impl GameColorsCard {
    // Tells the page the card follows customization, library and language changes.
    pub fn reads() -> Changed {
        Changed::CUSTOMIZATION | Changed::LIBRARY | Changed::LANGUAGE
    }

    // Builds the chart colors card with its sample chart beside the grid of game rows.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameColorsCard {
        let node = section_node(cx, parent);
        let heading = GroupLabel::plant(cx, node, LabelProps::default());
        let parts = cx.scene().map(|scene| {
            let body = card(scene, node, 0.0, 0.0);
            let row = Style { direction: Direction::Row, wrap: true, gap: (14.0, 14.0), ..flow() };
            scene.set_style(body, Style { padding: Edges::all(21.0), ..row });
            let left = scene.add(body, Content::Group);
            let left_style = Style {
                direction: Direction::Column,
                gap: (0.0, 10.0),
                grow: 0.0,
                shrink: 1.0,
                basis: Dim::Px(340.0),
                min: (Dim::Px(260.0), Dim::Auto),
                ..flow()
            };
            scene.set_style(left, left_style);
            let title = head_lines(scene, left);
            let chart = stage(scene, left);
            scene.set_content(chart, Content::Box(plate(black(0.3), Some((white(0.12), false)), RADIUS_UI)));
            let padding = Edges { top: 17.0, right: 17.0, bottom: 27.0, left: 17.0 };
            let bars_style =
                Style { size: (Dim::Auto, Dim::Px(170.0)), align: Align::End, gap: (10.0, 0.0), padding, ..flow() };
            scene.set_style(chart, bars_style);
            scene.set_clip(chart, Clip::None);
            let week = plant_week(scene, chart);
            let grid = scene.add(body, Content::Group);
            let grid_style = Style {
                display: Display::Grid,
                columns: Columns::Fill { min: 250.0 },
                gap: (16.0, 2.0),
                align: Align::Start,
                align_self: Some(Align::Start),
                grow: 1.0,
                basis: Dim::Px(360.0),
                min: (Dim::Px(0.0), Dim::Auto),
                ..flow()
            };
            scene.set_style(grid, grid_style);
            (title, chart, grid, week)
        });
        let none = ((node, node), node, node, (Vec::new(), Vec::new()));
        let (title, chart, grid, (pieces, days)) = parts.unwrap_or(none);
        let mut colors = GameColorsCard { node, heading, title, chart, pieces, days, grid, rows: Vec::new() };
        colors.update(cx, Changed::NONE);
        colors
    }

    // Rebuilds rows when the sidebar's games change, then recolors the rows, bars and day names.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        self.heading.set(cx, LabelProps { label: t("settings.appearance.gameColors"), ..LabelProps::default() });
        let listed = sidebar_games(cx.stores);
        let overrides = cx.stores.customization.playtime_color.clone();
        if listed.iter().ne(self.rows.iter().map(|row| &row.id)) {
            for row in self.rows.drain(..) {
                row.remove(cx);
            }
            for id in &listed {
                if let Some(row) = ColorRow::plant(cx, self.grid, *id) {
                    self.rows.push(row);
                }
            }
        }
        for row in &mut self.rows {
            let custom = is_game_color(overrides.get(&row.id).map(String::as_str));
            row.dress(cx, color_text(row.id, &overrides), custom);
        }
        let days = weekday_labels();
        let Some(scene) = cx.scene() else {
            return;
        };
        dress_heading(
            scene,
            self.title,
            ("settings.appearance.chartColors", "settings.appearance.gameColorsDescription"),
        );
        scene.set_access(self.chart, Access::new(Role::Image, &t("settings.appearance.chartPreviewLabel")));
        for piece in &mut self.pieces {
            let id = listed.get(piece.slot % listed.len().max(1)).copied().unwrap_or(GameId::ALL[0]);
            piece.tint(scene, game_color(id.as_str(), overrides.get(&id).map(String::as_str)));
        }
        for (node, day) in self.days.iter().zip(days) {
            let mut words = label(&day, theme::sans(10.0, 400), white(0.45));
            words.centered = true;
            scene.set_content(*node, Content::Text(words));
        }
    }

    // Passes the event to every color row, telling whether one took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        self.rows.iter_mut().any(|row| row.event(cx, event))
    }

    // Removes every color row and the card's section.
    pub fn remove(self, cx: &mut Cx<'_>) {
        for row in self.rows {
            row.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Tests ------------
// Colours as text and the picker's presets, and the sample week's colour slots.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_colour_reads_as_its_hex_and_the_presets_hold_sixteen_distinct_ones() {
        let mut overrides = HashMap::new();
        assert_eq!(color_text(GameId::Wuwa, &overrides), hex(game(GameId::Wuwa).color));
        overrides.insert(GameId::Wuwa, "#abc".to_string());
        assert_eq!(color_text(GameId::Wuwa, &overrides), "#abc");
        overrides.insert(GameId::Wuwa, "nope".to_string());
        assert_eq!(color_text(GameId::Wuwa, &overrides), hex(game(GameId::Wuwa).color));
        let presets = color_presets();
        assert!(presets.len() <= 16 && presets.iter().all(|hex| hex.starts_with('#') && hex.len() == 7));
        let mut unique = presets.clone();
        unique.dedup();
        assert_eq!(unique.len(), presets.len());
    }

    #[test]
    fn the_sample_week_numbers_its_colour_slots_in_order() {
        let week = sample_week();
        assert_eq!(week.len(), 7);
        assert_eq!(week[0], vec![(0, 46.0), (1, 22.0)]);
        assert_eq!(week[1][2], (4, 12.0));
        assert_eq!(week.iter().map(Vec::len).sum::<usize>(), 17);
    }
}
