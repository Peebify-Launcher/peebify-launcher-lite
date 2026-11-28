// ------------ Playtime Rail ------------
// The Playtime page's summary rail: the big total and the month's change, four stat rows, the day-by-day bars of the
// last two weeks with the streak, the share of play with its list of games, and the range switch.

mod tip;

use std::collections::HashMap;

use chrono::{Local, NaiveDate, TimeZone};
use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::look::{Align, Clip, Content, Corners, Dim, Direction, Display, Edges, Position, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::text::LineHeight;
use peebify_ui::Color;

use tip::{CursorTip, TipLine};
use super::ui::controls::{SegmentProps, SegmentedControl};
use super::ui::panels::pulse;
use super::ui::{activated, flow, glyph, ink_to, label, pad, plain_text, plant_icon, plate, pressable, Icon, Ink};
use crate::views::app::Cx;
use crate::views::data::games::game_meta;
use crate::views::lib::format::{fmt_date, fmt_hm, fmt_number, DateParts};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{CHEVRON_DOWN, CHEVRON_UP, FLAME};
use crate::views::lib::ipc::DailyMap;
use crate::views::lib::motion::{self, HOVER_MS};
use crate::views::lib::playtime::{build_mini_days, compute_streaks, fmt_day_tip, fmt_hours_short, pct_change};
use crate::views::lib::playtime::{range_total, totals_by_game, GameFilter, GameTotal, MiniDay, PlaytimeRange};
use crate::views::lib::playtime::{ShareSlice, Streaks, MINI_DAYS};
use crate::views::theme::{self, pill, white, AMBER_400, EMERALD_400, RADIUS_TILE, ROSE_400};

const BAR_AREA: f32 = 92.0;
const SEG_MIN: f32 = 3.0;
const SEG_GAP: f32 = 1.0;
const SHARE_HEIGHT: f32 = 9.0;
const WRAPS: f32 = 100_000.0;
const ASCENT: f32 = 1.079;
const DESCENT: f32 = 0.251;
const RANGES: [PlaytimeRange; 3] = [PlaytimeRange::Week, PlaytimeRange::Month, PlaytimeRange::All];
const NAME_INK: Ink = Ink { rest: white(0.7), hover: white(1.0) };

// ------------ Props ------------
// What the page hands the rail: totals, the range's share, the filter, the range, game colours and the language.
// The language is part of the props so a language change redraws the words.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub all_time: f64,
    pub sessions: f64,
    pub week: f64,
    pub month: f64,
    pub prev_month: f64,
    pub avg_session: f64,
    pub longest_session: f64,
    pub mini_days: Vec<MiniDay>,
    pub streaks: Streaks,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RailProps {
    pub summary: Summary,
    pub share: Vec<ShareSlice>,
    pub filter: GameFilter,
    pub range: PlaytimeRange,
    pub colors: HashMap<String, Color>,
    pub language: String,
}

impl RailProps {
    // Returns a game's chart colour, or a mid grey when it has none.
    fn color(&self, id: &str) -> Color {
        self.colors.get(id).copied().unwrap_or(white(0.5))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RailOut {
    Took,
    Pick(GameFilter),
    Range(PlaytimeRange),
}

// Returns the filter a slice click gives: its game, or every game when it was already picked.
fn toggled(filter: GameFilter, slice: &ShareSlice) -> GameFilter {
    if filter == GameFilter::Game(slice.id) {
        GameFilter::All
    } else {
        GameFilter::Game(slice.id)
    }
}

// Returns the switch value for a range.
fn range_value(range: PlaytimeRange) -> &'static str {
    match range {
        PlaytimeRange::Week => "Week",
        PlaytimeRange::Month => "Month",
        PlaytimeRange::All => "All",
    }
}

// Returns the range for a switch value, or none for an unknown one.
fn range_of(value: &str) -> Option<PlaytimeRange> {
    RANGES.into_iter().find(|range| range_value(*range) == value)
}

// ------------ The Numbers ------------
// The rail's figures for the filtered games (all-time minutes and sessions, this week and the last two 30-day spans,
// average and longest session, the bars and the streaks), and each played game's share of the range, largest first.

// Works out the rail's figures, bars and streaks for the filtered games.
pub fn summary_of(today: NaiveDate, daily: &DailyMap, played: &[GameTotal], filter: GameFilter) -> Summary {
    let chosen: Vec<&GameTotal> =
        played.iter().filter(|total| filter == GameFilter::All || filter == GameFilter::Game(total.id)).collect();
    let all_time: f64 = chosen.iter().map(|total| total.minutes).sum();
    let sessions: f64 = chosen.iter().map(|total| total.sessions).sum();
    Summary {
        all_time,
        sessions,
        week: range_total(today, daily, 7, filter, 0),
        month: range_total(today, daily, 30, filter, 0),
        prev_month: range_total(today, daily, 30, filter, 30),
        avg_session: if sessions > 0.0 { all_time / sessions } else { 0.0 },
        longest_session: chosen.iter().map(|total| total.longest_session_minutes).fold(0.0, f64::max),
        mini_days: build_mini_days(today, daily, MINI_DAYS, filter),
        streaks: compute_streaks(today, daily, filter),
    }
}

// Returns each played game's share of the range, largest first, leaving out games with no time in it.
pub fn share_of(today: NaiveDate, daily: &DailyMap, played: &[GameTotal], range: PlaytimeRange) -> Vec<ShareSlice> {
    let slice = |total: &GameTotal, minutes: f64| ShareSlice { id: total.id, name: total.name.clone(), minutes };
    if range.days() == 0 {
        return played.iter().map(|total| slice(total, total.minutes)).collect();
    }
    let by_game = totals_by_game(today, daily, range.days());
    let minutes = |total: &GameTotal| by_game.get(total.id.as_str()).copied().unwrap_or(0.0);
    let mut share: Vec<ShareSlice> =
        played.iter().map(|total| slice(total, minutes(total))).filter(|slice| slice.minutes > 0.0).collect();
    share.sort_by(|a, b| b.minutes.total_cmp(&a.minutes));
    share
}

// ------------ Text Lines ------------
// Where a line's baseline sits below its top, so texts of two sizes line up on their baselines.
// Uses Segoe UI's ascent and descent rounded to whole px with the half-leading floored, as the kit lays out a line.

// Returns how far below its top a line's baseline sits for the font size and line height.
pub fn baseline(size: f32, leading: f32) -> f32 {
    let (ascent, descent) = ((ASCENT * size).round(), (DESCENT * size).round());
    ((size * leading - ascent - descent) / 2.0).floor() + ascent
}

// Returns edges with only the given top margin.
fn spaced(top: f32) -> Edges<Dim> {
    Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) }
}

// Returns a small spaced capital heading for a rail section.
fn rail_label(text: &str) -> Content {
    let mut look = label(text, theme::display(11.0, 600), white(0.55));
    (look.upper, look.tracking_em, look.wrap) = (true, 0.14, Some(WRAPS));
    Content::Text(look)
}

// Plants an empty text node with the given style.
fn text_in(scene: &mut Scene, parent: NodeId, style: Style) -> NodeId {
    let node = scene.add(parent, plain_text());
    scene.set_style(node, style);
    node
}

// Plants a row group with the given alignment, gap and top margin.
fn row(scene: &mut Scene, parent: NodeId, align: Align, gap: f32, top: f32) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { direction: Direction::Row, align, gap: (gap, 0.0), margin: spaced(top), ..flow() });
    node
}

// Returns the time of local noon on the date in milliseconds.
fn day_ms(date: NaiveDate) -> f64 {
    let noon = date.and_hms_opt(12, 0, 0).and_then(|at| Local.from_local_datetime(&at).earliest());
    noon.map_or(f64::NAN, |at| at.timestamp_millis() as f64)
}

// Sets or eases a node's opacity.
fn fade(scene: &mut Scene, node: NodeId, opacity: f32, animated: bool) {
    match animated {
        true => scene.animate(node, &[(Property::Opacity, opacity)], motion::css(HOVER_MS)),
        false => scene.set(node, Property::Opacity, opacity),
    }
}

// ------------ Chart Wording ------------
// A day's bar as a screen reader hears it and as its tooltip shows it, a slice's share as each tells it, and a bar's
// height: its share of the busiest day, at least 5 px and room for every segment's 3 px and 1 px gap.

// Returns a day's games with their minutes, largest first and by id on a tie.
fn ranked(day: &MiniDay) -> Vec<(String, f64)> {
    let mut rows: Vec<(String, f64)> = day.by_game.iter().map(|(id, min)| (id.clone(), *min)).collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    rows
}

// Returns a day's games that were played, largest first.
fn played_rows(day: &MiniDay) -> Vec<(String, f64)> {
    ranked(day).into_iter().filter(|(_, min)| *min > 0.0).collect()
}

// Returns a game's display name for its id.
fn name_of(id: &str) -> String {
    game_meta(Some(id)).name
}

// Returns what a screen reader hears for a day's bar: its date, total and games.
fn day_label(day: &MiniDay) -> String {
    let date = || ("date", Arg::Text(fmt_day_tip(day.date)));
    if day.minutes <= 0.0 {
        return tv("playtime.charts.dayNoPlaytime", &[date()]);
    }
    let time = || ("time", Arg::Text(fmt_hm(day.minutes)));
    match played_rows(day).as_slice() {
        [] => tv("playtime.charts.dayTotal", &[date(), time()]),
        [(id, _)] => tv("playtime.charts.daySingleGame", &[date(), time(), ("game", Arg::Text(name_of(id)))]),
        rows => {
            let each = |(id, min): &(String, f64)| {
                tv("playtime.charts.gameTime", &[("game", Arg::Text(name_of(id))), ("time", Arg::Text(fmt_hm(*min)))])
            };
            let games = rows.iter().map(each).collect::<Vec<_>>().join(", ");
            tv("playtime.charts.dayManyGames", &[date(), time(), ("games", Arg::Text(games))])
        }
    }
}

// Returns a tooltip row for one game with its colour, time and optional percent.
fn tip_line(id: &str, minutes: f64, color: Color, pct: Option<String>) -> TipLine {
    TipLine::Game { color, time: fmt_hm(minutes), name: name_of(id), pct }
}

// Returns a day's tooltip rows: its date and total, then each game.
fn day_tip(day: &MiniDay, props: &RailProps) -> Vec<TipLine> {
    let total = if day.minutes > 0.0 { fmt_hm(day.minutes) } else { t("playtime.charts.noPlaytime") };
    let head = TipLine::Day { date: fmt_day_tip(day.date), total };
    let rows = ranked(day).into_iter().map(|(id, min)| tip_line(&id, min, props.color(&id), None));
    std::iter::once(head).chain(rows).collect()
}

// Returns a slice's percent of the total, or zero when there is no time at all.
fn share_pct(slice: &ShareSlice, sum: f64) -> f64 {
    if sum <= 0.0 {
        0.0
    } else {
        slice.minutes / sum * 100.0
    }
}

// Returns what a screen reader hears for a slice: its game and rounded share.
fn slice_label(slice: &ShareSlice, pct: f64) -> String {
    tv("playtime.charts.share", &[("game", Arg::Text(slice.name.clone())), ("pct", Arg::Number(pct.round()))])
}

// Returns a slice's tooltip row with its time and rounded percent.
fn slice_tip(slice: &ShareSlice, pct: f64, color: Color) -> Vec<TipLine> {
    vec![tip_line(slice.id.as_str(), slice.minutes, color, Some(format!("{}%", pct.round())))]
}

// Returns a bar's height scaled to the busiest day, with room for every segment.
fn bar_height(day: &MiniDay, max: f64) -> f32 {
    let stack = played_rows(day).len() as f32;
    let needed = stack * SEG_MIN + (stack - 1.0).max(0.0) * SEG_GAP;
    let scaled = (day.minutes / max.max(1.0)) as f32 * BAR_AREA;
    needed.max(5.0).max(scaled).min(BAR_AREA).round()
}

// ------------ Mini Bars ------------
// One column per day, each a stacked bar of its games' minutes (largest at the bottom) or a thin line on a day with
// none; hovering a day dims the others to .45 and shows its times. Under them the first day's date and "Today".

#[derive(Clone, Debug, PartialEq)]
struct BarLook {
    height: f32,
    stack: Vec<(Color, f64)>,
}

struct Bar {
    node: NodeId,
    inner: Option<NodeId>,
    look: Option<BarLook>,
}

struct MiniBars {
    node: NodeId,
    bars: Vec<Bar>,
    first: NodeId,
    today: NodeId,
    tips: Vec<Vec<TipLine>>,
    hover: Option<usize>,
    tip: CursorTip,
}

impl MiniBars {
    // Plants the bar row and the axis under it with the first date and today.
    fn plant(scene: &mut Scene, parent: NodeId) -> MiniBars {
        let node = scene.add(parent, Content::Group);
        let (align, justify, size) = (Align::End, Align::Between, (Dim::Auto, Dim::Px(BAR_AREA)));
        let row = Style { direction: Direction::Row, align, justify, gap: (4.0, 0.0), size, ..flow() };
        scene.set_style(node, Style { margin: spaced(14.0), ..row });
        let axis = scene.add(parent, Content::Group);
        let row = Style { direction: Direction::Row, align: Align::Center, justify, margin: spaced(9.0), ..flow() };
        scene.set_style(axis, row);
        let (first, today) = (text_in(scene, axis, flow()), text_in(scene, axis, flow()));
        MiniBars { node, bars: Vec::new(), first, today, tips: Vec::new(), hover: None, tip: CursorTip::default() }
    }

    // Redraws the bars that changed, the axis dates and each day's tooltip rows.
    fn dress(&mut self, scene: &mut Scene, props: &RailProps) {
        let days = &props.summary.mini_days;
        let name = tv("playtime.charts.lastDays", &[("count", Arg::Number(days.len() as f64))]);
        scene.set_access(self.node, Access::new(Role::Group, &name));
        if days.len() != self.bars.len() {
            for bar in self.bars.drain(..) {
                scene.remove(bar.node);
            }
            for _ in days {
                let node = scene.add(self.node, Content::Group);
                let (size, min) = ((Dim::Auto, Dim::Pct(100.0)), (Dim::Px(0.0), Dim::Auto));
                let max = (Dim::Px(30.0), Dim::Auto);
                let style = Style { direction: Direction::Row, align: Align::End, size, min, max, ..flow() };
                scene.set_style(node, Style { grow: 1.0, basis: Dim::Px(0.0), ..style });
                scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
                self.bars.push(Bar { node, inner: None, look: None });
            }
            self.hover = None;
        }
        let max = days.iter().map(|day| day.minutes).fold(1.0, f64::max);
        for (bar, day) in self.bars.iter_mut().zip(days) {
            scene.set_access(bar.node, Access::new(Role::Image, &day_label(day)));
            let stack = played_rows(day).into_iter().map(|(id, min)| (props.color(&id), min)).collect();
            let look = BarLook { height: bar_height(day, max), stack };
            if bar.look.as_ref() != Some(&look) {
                if let Some(old) = bar.inner.take() {
                    scene.remove(old);
                }
                bar.inner = Some(plant_bar(scene, bar.node, &look));
                bar.look = Some(look);
            }
        }
        let parts = DateParts { day: true, month: true, ..DateParts::default() };
        let first = days.first().map_or(String::new(), |day| fmt_date(day_ms(day.date), parts));
        scene.set_content(self.first, Content::Text(label(&first, theme::sans(11.0, 400), white(0.55))));
        scene.set_content(self.today, Content::Text(label(&t("common.today"), theme::sans(11.0, 400), white(0.55))));
        self.tips = days.iter().map(|day| day_tip(day, props)).collect();
        self.shade(scene, false);
    }

    // Dims every bar but the hovered one.
    fn shade(&self, scene: &mut Scene, animated: bool) {
        for (at, bar) in self.bars.iter().enumerate() {
            let stacked = bar.look.as_ref().is_some_and(|look| !look.stack.is_empty());
            let Some(inner) = bar.inner.filter(|_| stacked) else {
                continue;
            };
            let opacity = if self.hover.is_some_and(|hover| hover != at) { 0.45 } else { 1.0 };
            fade(scene, inner, opacity, animated);
        }
    }

    // Shows a hovered day's tooltip and dims the other bars, telling whether the event was its own.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let took = self.tip.event(cx, event);
        let Event::Hover { node, on } = event else {
            return took;
        };
        let Some(at) = self.bars.iter().position(|bar| bar.node == *node) else {
            return took;
        };
        match self.tips.get(at).filter(|_| *on).cloned() {
            Some(tip) => {
                self.hover = Some(at);
                self.tip.show(cx, *node, tip);
            }
            None => {
                self.hover = self.hover.filter(|hover| *hover != at);
                self.tip.hide(cx, *node);
            }
        }
        if let Some(scene) = cx.scene() {
            self.shade(scene, true);
        }
        true
    }
}

// Plants a day's stacked bar with its largest game at the bottom, or a thin line for a day with none.
fn plant_bar(scene: &mut Scene, parent: NodeId, look: &BarLook) -> NodeId {
    if look.stack.is_empty() {
        let line = scene.add(parent, Content::Box(plate(white(0.09), None, 1.0)));
        scene.set_style(line, Style { size: (Dim::Pct(100.0), Dim::Px(2.0)), ..flow() });
        return line;
    }
    let stack = scene.add(parent, Content::Group);
    let size = (Dim::Pct(100.0), Dim::Px(look.height));
    scene.set_style(stack, Style { direction: Direction::Column, gap: (0.0, SEG_GAP), size, ..flow() });
    scene.set_clip(stack, Clip::Rounded(Corners::all(3.0)));
    for (color, minutes) in look.stack.iter().rev() {
        let segment = scene.add(stack, Content::Box(plate(*color, None, 0.0)));
        let (size, min, basis) = ((Dim::Pct(100.0), Dim::Auto), (Dim::Auto, Dim::Px(SEG_MIN)), Dim::Px(0.0));
        scene.set_style(segment, Style { grow: *minutes as f32, shrink: 1.0, basis, size, min, ..flow() });
    }
    stack
}

// ------------ Share Of Play ------------
// A rounded bar split by each game's share of the range, then one row per game; both toggle the filter.
// They are planted again only when the share or a colour moves; a new pick eases the dimming and light instead.

struct Slice {
    node: NodeId,
    slice: ShareSlice,
    pct: f64,
    color: Color,
}

struct ShareRow {
    node: NodeId,
    light: NodeId,
    name: NodeId,
    slice: ShareSlice,
}

struct Share {
    bar: NodeId,
    list: NodeId,
    slices: Vec<Slice>,
    rows: Vec<ShareRow>,
    nothing: Option<NodeId>,
    drawn: Option<(Vec<ShareSlice>, Vec<Color>)>,
    filter: GameFilter,
    tip: CursorTip,
}

// Returns how lit a share row is when picked or hovered.
fn row_light(active: bool, hovered: bool) -> f32 {
    if active || hovered {
        0.05
    } else {
        0.0
    }
}

impl Share {
    // Plants the empty share bar and the list of games under it.
    fn plant(scene: &mut Scene, parent: NodeId) -> Share {
        let bar = scene.add(parent, Content::Box(plate(white(0.07), None, SHARE_HEIGHT / 2.0)));
        let size = (Dim::Pct(100.0), Dim::Px(SHARE_HEIGHT));
        scene.set_style(bar, Style { direction: Direction::Row, size, margin: spaced(14.0), ..flow() });
        scene.set_clip(bar, Clip::Rounded(pill(SHARE_HEIGHT)));
        let list = scene.add(parent, Content::Group);
        scene.set_style(list, Style { direction: Direction::Column, margin: spaced(14.0), ..flow() });
        let (slices, rows, nothing, drawn, filter) = (Vec::new(), Vec::new(), None, None, GameFilter::All);
        Share { bar, list, slices, rows, nothing, drawn, filter, tip: CursorTip::default() }
    }

    // Plants the slices and rows again when the share or colours moved, else only eases a new pick.
    fn dress(&mut self, cx: &mut Cx, props: &RailProps) {
        let colors: Vec<Color> = props.share.iter().map(|slice| props.color(slice.id.as_str())).collect();
        let drawn = (props.share.clone(), colors.clone());
        if self.drawn.as_ref() == Some(&drawn) {
            if self.filter != props.filter {
                self.filter = props.filter;
                if let Some(scene) = cx.scene() {
                    self.shade(scene, true);
                }
            }
            return;
        }
        self.tip.close(cx);
        let Some(scene) = cx.scene() else {
            return;
        };
        let gone = self.slices.drain(..).map(|slice| slice.node).chain(self.rows.drain(..).map(|row| row.node));
        for node in gone.chain(self.nothing.take()).collect::<Vec<_>>() {
            scene.remove(node);
        }
        let sum: f64 = props.share.iter().map(|slice| slice.minutes).sum();
        for (slice, color) in props.share.iter().zip(colors) {
            if sum > 0.0 {
                let pct = share_pct(slice, sum);
                let node = scene.add(self.bar, Content::Box(plate(color, None, 0.0)));
                let size = (Dim::Pct(pct as f32), Dim::Pct(100.0));
                scene.set_style(node, Style { size, min: (Dim::Px(3.0), Dim::Auto), ..flow() });
                scene.set_input(node, pressable(Focus::Stop, false));
                self.slices.push(Slice { node, slice: slice.clone(), pct, color });
            }
            self.rows.push(plant_share_row(scene, self.list, slice, color));
        }
        if props.share.is_empty() {
            let mut look = label(&t("playtime.summary.nothingInRange"), theme::sans(12.5, 400), white(0.55));
            look.wrap = Some(WRAPS);
            let node = scene.add(self.list, Content::Text(look));
            let margin = Edges { top: Dim::Px(8.0), bottom: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
            scene.set_style(node, Style { margin, ..flow() });
            self.nothing = Some(node);
        }
        self.filter = props.filter;
        self.shade(scene, false);
        self.drawn = Some(drawn);
    }

    // Dims slices of other games while one is picked and lights the picked row and its name.
    fn shade(&self, scene: &mut Scene, animated: bool) {
        let picked = |slice: &ShareSlice| self.filter == GameFilter::Game(slice.id);
        for slice in &self.slices {
            let active = picked(&slice.slice);
            let access = Access::new(Role::Button, &slice_label(&slice.slice, slice.pct));
            scene.set_access(slice.node, Access { checked: Some(active), ..access });
            let dim = self.filter != GameFilter::All && !active;
            fade(scene, slice.node, if dim { 0.3 } else { 1.0 }, animated);
        }
        for row in &self.rows {
            let active = picked(&row.slice);
            let words = format!("{} {}", row.slice.name, fmt_hours_short(row.slice.minutes));
            scene.set_access(row.node, Access { checked: Some(active), ..Access::new(Role::Button, &words) });
            let light = row_light(active, scene.state(row.node).hovered);
            fade(scene, row.light, light, animated);
            match animated {
                true => ink_to(scene, row.name, NAME_INK, active),
                false => scene.set(row.name, Property::Opacity, NAME_INK.opacity(active)),
            }
        }
    }

    // Lights hovered rows, shows a slice's tooltip and reports a slice or row click as a filter pick.
    fn event(&mut self, cx: &mut Cx, event: &Event, filter: GameFilter) -> Option<RailOut> {
        let took = self.tip.event(cx, event);
        if let Event::Hover { node, on } = event {
            if let Some(row) = self.rows.iter().find(|row| row.node == *node) {
                let light = row_light(self.filter == GameFilter::Game(row.slice.id), *on);
                if let Some(scene) = cx.scene() {
                    fade(scene, row.light, light, true);
                }
                return Some(RailOut::Took);
            }
            let slice = self.slices.iter().find(|slice| slice.node == *node)?;
            match on {
                true => {
                    let tip = slice_tip(&slice.slice, slice.pct, slice.color);
                    self.tip.show(cx, *node, tip);
                }
                false => self.tip.hide(cx, *node),
            }
            return Some(RailOut::Took);
        }
        let slices = self.slices.iter().map(|slice| (slice.node, &slice.slice));
        let mut targets = slices.chain(self.rows.iter().map(|row| (row.node, &row.slice)));
        match targets.find(|(node, _)| activated(cx, *node, event)) {
            Some((_, slice)) => Some(RailOut::Pick(toggled(filter, slice))),
            None => took.then_some(RailOut::Took),
        }
    }
}

// Plants a share row with its light layer, colour dot, name and rounded hours.
fn plant_share_row(scene: &mut Scene, parent: NodeId, slice: &ShareSlice, color: Color) -> ShareRow {
    let node = scene.add(parent, Content::Box(plate(white(0.0), None, RADIUS_TILE)));
    let margin = Edges { right: Dim::Px(-8.0), left: Dim::Px(-8.0), ..Edges::all(Dim::Px(0.0)) };
    let style = Style { direction: Direction::Row, align: Align::Center, gap: (10.0, 0.0), margin, ..flow() };
    scene.set_style(node, Style { padding: pad(8.0, 7.0), ..style });
    scene.set_input(node, pressable(Focus::Stop, false));
    let light = scene.add(node, Content::Box(plate(white(1.0), None, RADIUS_TILE)));
    scene.set_style(light, Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() });
    let dot = scene.add(node, Content::Box(plate(color, None, 3.5)));
    scene.set_style(dot, Style { size: (Dim::Px(7.0), Dim::Px(7.0)), shrink: 0.0, ..flow() });
    let mut name = label(&slice.name, theme::sans(13.0, 400), NAME_INK.drawn(false));
    name.trim = Trim::Ellipsis;
    let name = scene.add(node, Content::Text(name));
    scene.set_style(name, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let hours = fmt_hours_short(slice.minutes);
    let time = scene.add(node, Content::Text(label(&hours, theme::sans(12.5, 500), white(0.45))));
    scene.set_style(time, Style { shrink: 0.0, ..flow() });
    ShareRow { node, light, name, slice: slice.clone() }
}

// ------------ The Rail ------------
// The rail's column in the web's order, between 20 px hairlines. Texts are rewritten on every change, the bars change
// one day at a time, and the range switch keeps its node so its highlight slides.

struct Header {
    title: NodeId,
    big: NodeId,
    unit: NodeId,
    delta: NodeId,
    chip: NodeId,
    arrow: Option<NodeId>,
    pct: NodeId,
    versus: NodeId,
}

pub struct SummaryRail {
    pub node: NodeId,
    header: Header,
    stats: Vec<(NodeId, NodeId)>,
    days_title: NodeId,
    bars: MiniBars,
    flame: NodeId,
    streak: NodeId,
    best: NodeId,
    share_title: NodeId,
    share: Share,
    range: SegmentedControl,
    props: Option<RailProps>,
}

// Plants a hairline between two rail sections.
fn divider(scene: &mut Scene, parent: NodeId) {
    let line = scene.add(parent, Content::Box(plate(white(0.08), None, 0.0)));
    let margin = Edges { top: Dim::Px(20.0), bottom: Dim::Px(20.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(line, Style { size: (Dim::Auto, Dim::Px(1.0)), margin, shrink: 0.0, ..flow() });
}

// Plants the rail's title, big number with its unit lined up on the baseline, and the month's change.
fn plant_header(scene: &mut Scene, parent: NodeId) -> Header {
    let title = text_in(scene, parent, flow());
    let (big_gap, unit_gap) = (56.0 - baseline(56.0, 1.0), 17.0 * 1.5 - baseline(17.0, 1.5));
    let number = scene.add(parent, Content::Group);
    let (padding, margin) = (Edges { bottom: unit_gap - big_gap, ..Edges::all(0.0) }, spaced(10.0));
    let style = Style { direction: Direction::Row, align: Align::End, gap: (10.0, 0.0), padding, margin, ..flow() };
    scene.set_style(number, style);
    let big = text_in(scene, number, Style { shrink: 0.0, ..flow() });
    let unit = text_in(scene, number, flow());
    scene.set(unit, Property::OffsetY, unit_gap - big_gap);
    let delta = scene.add(parent, Content::Group);
    let chip = row(scene, delta, Align::Center, 2.0, 0.0);
    let (pct, versus) = (text_in(scene, chip, flow()), text_in(scene, delta, flow()));
    Header { title, big, unit, delta, chip, arrow: None, pct, versus }
}

// Plants the four stat rows, each a name and a value.
fn plant_stats(scene: &mut Scene, parent: NodeId) -> Vec<(NodeId, NodeId)> {
    let column = scene.add(parent, Content::Group);
    scene.set_style(column, Style { direction: Direction::Column, ..flow() });
    let style = Style { direction: Direction::Row, align: Align::Center, justify: Align::Between, ..flow() };
    let style = Style { gap: (12.0, 0.0), padding: pad(0.0, 9.0), ..style };
    let mut stat = || {
        let line = scene.add(column, Content::Group);
        scene.set_style(line, style.clone());
        let name = text_in(scene, line, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        (name, text_in(scene, line, Style { shrink: 0.0, ..flow() }))
    };
    (0..4).map(|_| stat()).collect()
}

// Returns the big number and its unit: whole hours, or minutes when under an hour.
fn big_number(all_time: f64) -> (f64, String) {
    let hours = (all_time / 60.0).floor();
    if hours >= 1.0 {
        (hours, tv("playtime.summary.hours", &[("count", Arg::Number(hours))]))
    } else {
        let minutes = all_time.round();
        (minutes, tv("playtime.summary.minutes", &[("count", Arg::Number(minutes))]))
    }
}

// Sets a node's text in the given size, weight and colour.
fn text(scene: &mut Scene, node: NodeId, words: &str, size: f32, weight: u16, color: Color) {
    scene.set_content(node, Content::Text(label(words, theme::sans(size, weight), color)));
}

impl SummaryRail {
    // Plants the whole rail column with its hairlines and range switch, then fills it.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: RailProps) -> Option<SummaryRail> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { direction: Direction::Column, ..flow() });
        let header = plant_header(scene, node);
        divider(scene, node);
        let stats = plant_stats(scene, node);
        divider(scene, node);
        let days_title = text_in(scene, node, flow());
        let bars = MiniBars::plant(scene, node);
        let streak_row = row(scene, node, Align::Center, 7.0, 14.0);
        let flame = plant_icon(scene, streak_row, Icon { shape: FLAME, size: 13.0, spin: false }, white(0.3));
        let words = row(scene, streak_row, Align::Start, 0.0, 0.0);
        let (streak, best) = (text_in(scene, words, flow()), text_in(scene, words, flow()));
        divider(scene, node);
        let share_title = text_in(scene, node, flow());
        let share = Share::plant(scene, node);
        divider(scene, node);
        let fit = row(scene, node, Align::Start, 0.0, 0.0);
        let range = SegmentedControl::plant(cx, fit, SegmentProps::default());
        let mut rail = SummaryRail {
            node, header, stats, days_title, bars, flame, streak, best, share_title, share, range, props: None,
        };
        rail.set(cx, props);
        Some(rail)
    }

    // Redraws the rail's range switch, share, texts and bars, doing nothing when the props are unchanged.
    pub fn set(&mut self, cx: &mut Cx, props: RailProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        let options = RANGES.iter().map(|range| (range_value(*range).to_string(), range.label())).collect();
        let (value, aria) = (range_value(props.range).to_string(), Some(t("playtime.rangeAria")));
        self.range.set(cx, SegmentProps { options, value, aria, ..SegmentProps::default() });
        self.share.dress(cx, &props);
        if let Some(scene) = cx.scene() {
            self.write(scene, &props);
            self.bars.dress(scene, &props);
        }
        self.props = Some(props);
    }

    // Reports a range pick, a filter pick or that the bars or share took the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RailOut> {
        let filter = self.props.as_ref().map_or(GameFilter::All, |props| props.filter);
        if let Some(value) = self.range.event(cx, event) {
            return range_of(&value).map(RailOut::Range);
        }
        let bars = self.bars.event(cx, event);
        match self.share.event(cx, event, filter) {
            Some(out) => Some(out),
            None => bars.then_some(RailOut::Took),
        }
    }

    // Closes both chart tooltips and removes the rail from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.bars.tip.close(cx);
        self.share.tip.close(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Writes every text of the rail: title, big number, change, stats, streak and headings.
    fn write(&mut self, scene: &mut Scene, props: &RailProps) {
        let (summary, header) = (&props.summary, &mut self.header);
        let title = match props.filter {
            GameFilter::All => t("common.allTime"),
            GameFilter::Game(id) => name_of(id.as_str()),
        };
        scene.set_content(header.title, rail_label(&title));
        let (big, unit) = big_number(summary.all_time);
        let mut number = label(&fmt_number(big, 0, 0), theme::display(56.0, 700), white(1.0));
        (number.line_height, number.tracking_em) = (LineHeight::Times(1.0), -0.02);
        scene.set_content(header.big, Content::Text(number));
        text(scene, header.unit, &unit, 17.0, 500, white(0.45));
        let delta = pct_change(summary.month, summary.prev_month);
        let display = if delta.is_some() { Display::Flex } else { Display::None };
        let style = Style { direction: Direction::Row, align: Align::Center, gap: (6.0, 0.0), ..flow() };
        scene.set_style(header.delta, Style { display, margin: spaced(14.0), ..style });
        if let Some(delta) = delta {
            let (ink, shape) = if delta > 0.0 { (EMERALD_400, CHEVRON_UP) } else { (ROSE_400, CHEVRON_DOWN) };
            if let Some(old) = header.arrow.take() {
                scene.remove(old);
            }
            let arrow = plant_icon(scene, header.chip, Icon { shape, size: 14.0, spin: false }, ink);
            scene.reorder(arrow, 0);
            header.arrow = Some(arrow);
            text(scene, header.pct, &format!("{}%", fmt_number(delta.abs().min(999.0), 0, 0)), 12.5, 600, ink);
            text(scene, header.versus, &t("playtime.summary.vsLastMonth"), 12.5, 400, white(0.55));
        }
        let stats = [
            (t("common.thisWeek"), fmt_hm(summary.week)),
            (t("playtime.summary.averageSession"), fmt_hm(summary.avg_session)),
            (t("playtime.summary.longestSession"), fmt_hm(summary.longest_session)),
            (t("playtime.summary.sessionsLogged"), fmt_number(summary.sessions, 0, 0)),
        ];
        for ((name_node, value_node), (name, value)) in self.stats.iter().zip(stats) {
            let mut name = label(&name, theme::sans(13.0, 400), white(0.45));
            name.trim = Trim::Ellipsis;
            scene.set_content(*name_node, Content::Text(name));
            text(scene, *value_node, &value, 13.0, 600, white(0.9));
        }
        let count = Arg::Number(summary.mini_days.len() as f64);
        scene.set_content(self.days_title, rail_label(&tv("playtime.summary.lastDays", &[("count", count)])));
        let Streaks { current, longest } = summary.streaks;
        scene.set_content(self.flame, Content::Path(glyph(FLAME, if current > 0 { AMBER_400 } else { white(0.3) })));
        let streak = tv("playtime.summary.streak", &[("count", Arg::Number(f64::from(current)))]);
        text(scene, self.streak, &streak, 12.0, 400, white(0.65));
        let best = tv("playtime.summary.best", &[("count", Arg::Number(f64::from(longest)))]);
        let best = if longest > 0 { format!(" {best}") } else { String::new() };
        text(scene, self.best, &best, 12.0, 400, white(0.55));
        scene.set_content(self.share_title, rail_label(&t("playtime.summary.shareOfPlay")));
    }
}

// ------------ The Rail's Place ------------
// What the rail's spot on the page shows: pulsing blocks shaped like the rail until the playtime data first
// arrives, then the rail. `placeholder` plants such a pulsing column of blocks (width 0 is the full width).

pub enum RailSlot {
    Empty,
    Loading(NodeId),
    Shown(SummaryRail),
}

// Plants a pulsing column of blocks, where a width of zero fills the row.
pub fn placeholder(scene: &mut Scene, parent: NodeId, blocks: &[(f32, f32, f32, f32, f32)]) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { direction: Direction::Column, ..flow() });
    scene.set_access(node, Access { hidden: true, ..Access::new(Role::Group, "") });
    for (width, height, radius, fill, top) in blocks {
        let block = scene.add(node, Content::Box(plate(white(*fill), None, *radius)));
        let width = if *width > 0.0 { Dim::Px(*width) } else { Dim::Auto };
        let size = (width, Dim::Px(*height));
        scene.set_style(block, Style { size, margin: spaced(*top), shrink: 0.0, ..flow() });
    }
    pulse(scene, node);
    node
}

impl RailSlot {
    // Shows the rail when props are given, else the pulsing placeholder shaped like it.
    pub fn show(&mut self, cx: &mut Cx, parent: NodeId, props: Option<RailProps>) {
        match (props, &mut *self) {
            (Some(props), RailSlot::Shown(rail)) => rail.set(cx, props),
            (Some(props), _) => {
                self.clear(cx);
                if let Some(rail) = SummaryRail::plant(cx, parent, props) {
                    *self = RailSlot::Shown(rail);
                }
            }
            (None, RailSlot::Loading(_)) => {}
            (None, _) => {
                self.clear(cx);
                let line = |top: f32| (0.0, 14.0, 7.0, 0.06, top);
                let mut blocks = vec![(70.0, 12.0, 6.0, 0.07, 0.0), (180.0, 46.0, 10.0, 0.07, 14.0), line(26.0)];
                blocks.extend([line(14.0), line(14.0), line(14.0), (0.0, 92.0, 9.0, 0.06, 30.0)]);
                blocks.extend([(0.0, 9.0, 4.5, 0.07, 30.0), line(18.0)]);
                blocks.extend([line(13.0), line(13.0), line(13.0), line(13.0)]);
                if let Some(scene) = cx.scene() {
                    *self = RailSlot::Loading(placeholder(scene, parent, &blocks));
                }
            }
        }
    }

    // Passes the event to the rail when it is shown.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RailOut> {
        match self {
            RailSlot::Shown(rail) => rail.event(cx, event),
            _ => None,
        }
    }

    // Removes whatever the rail's spot shows, leaving it empty.
    pub fn clear(&mut self, cx: &mut Cx) {
        match std::mem::replace(self, RailSlot::Empty) {
            RailSlot::Shown(rail) => rail.remove(cx),
            RailSlot::Loading(node) => cx.scene().into_iter().for_each(|scene| scene.remove(node)),
            RailSlot::Empty => {}
        }
    }
}

// ------------ Tests ------------
// The rail's figures and share, bar heights, the day and slice wording, the filter toggle and the range values.
// Also the big number's unit and the baseline that lines up two text sizes.

#[cfg(test)]
mod tests {
    use peebify_ui::Rect;

    use super::tip::{inside, spoken};
    use super::*;
    use crate::views::data::games::{game, GameId};

    fn day(by_game: &[(&str, f64)]) -> MiniDay {
        let by_game: HashMap<String, f64> = by_game.iter().map(|(id, min)| (id.to_string(), *min)).collect();
        let (minutes, date) = (by_game.values().sum(), NaiveDate::from_ymd_opt(2026, 3, 15).unwrap());
        MiniDay { key: "2026-03-15".into(), date, minutes, by_game }
    }

    fn played() -> Vec<GameTotal> {
        let total = |id: GameId, minutes: f64| {
            let name = game(id).name.to_string();
            GameTotal { id, name, minutes, sessions: 2.0, longest_session_minutes: minutes / 2.0 }
        };
        vec![total(GameId::Wuwa, 90.0), total(GameId::Zzz, 30.0)]
    }

    #[test]
    fn the_figures_cover_the_filtered_games_and_the_share_keeps_games_played_in_the_range() {
        let today = NaiveDate::from_ymd_opt(2026, 3, 15).unwrap();
        let summary = summary_of(today, &DailyMap::new(), &played(), GameFilter::All);
        assert_eq!((summary.all_time, summary.sessions, summary.avg_session), (120.0, 4.0, 30.0));
        assert_eq!((summary.longest_session, summary.mini_days.len()), (45.0, MINI_DAYS as usize));
        assert_eq!(summary_of(today, &DailyMap::new(), &played(), GameFilter::Game(GameId::Zzz)).all_time, 30.0);
        assert_eq!(share_of(today, &DailyMap::new(), &played(), PlaytimeRange::All).len(), 2);
        let daily = DailyMap::from([("2026-03-15".to_string(), HashMap::from([("zzz".to_string(), 12.0)]))]);
        let share = share_of(today, &daily, &played(), PlaytimeRange::Week);
        assert_eq!(share, vec![ShareSlice { id: GameId::Zzz, name: game(GameId::Zzz).name.into(), minutes: 12.0 }]);
    }

    #[test]
    fn a_bar_scales_to_the_busiest_day_and_keeps_room_for_its_segments() {
        assert_eq!(bar_height(&day(&[("wuwa", 120.0)]), 120.0), 92.0);
        assert_eq!(bar_height(&day(&[("wuwa", 60.0)]), 120.0), 46.0);
        assert_eq!(bar_height(&day(&[("wuwa", 1.0)]), 600.0), 5.0);
        assert_eq!(bar_height(&day(&[("wuwa", 1.0), ("zzz", 1.0), ("hsr", 1.0)]), 600.0), 11.0);
        assert_eq!((bar_height(&day(&[]), 0.0), bar_height(&day(&[("wuwa", 900.0)]), 600.0)), (5.0, 92.0));
    }

    #[test]
    fn a_days_games_are_ranked_largest_first_and_empty_ones_left_out_of_the_bar() {
        let busy = day(&[("zzz", 10.0), ("wuwa", 30.0), ("hsr", 0.0)]);
        let rows: Vec<String> = played_rows(&busy).into_iter().map(|(id, _)| id).collect();
        assert_eq!(rows, ["wuwa", "zzz"]);
        let lines = day_tip(&busy, &RailProps::default());
        assert_eq!((ranked(&busy).len(), lines.len(), spoken(&lines).lines().count()), (3, 4, 4));
        assert!(matches!(&lines[1], TipLine::Game { color, pct: None, .. } if *color == white(0.5)));
    }

    #[test]
    fn a_slice_toggles_its_game_and_shows_its_share() {
        let slice = ShareSlice { id: GameId::Wuwa, name: "Wuthering Waves".into(), minutes: 30.0 };
        assert_eq!(toggled(GameFilter::All, &slice), GameFilter::Game(GameId::Wuwa));
        assert_eq!(toggled(GameFilter::Game(GameId::Wuwa), &slice), GameFilter::All);
        assert_eq!(toggled(GameFilter::Game(GameId::Zzz), &slice), GameFilter::Game(GameId::Wuwa));
        assert_eq!((share_pct(&slice, 120.0), share_pct(&slice, 0.0)), (25.0, 0.0));
        let lines = slice_tip(&slice, 25.4, white(1.0));
        assert!(matches!(lines.as_slice(), [TipLine::Game { pct: Some(pct), .. }] if pct == "25%"));
        assert_eq!((row_light(true, false), row_light(false, true), row_light(false, false)), (0.05, 0.05, 0.0));
    }

    #[test]
    fn the_range_switch_carries_the_web_values_and_the_big_number_its_unit() {
        for range in RANGES {
            assert_eq!(range_of(range_value(range)), Some(range));
        }
        assert_eq!((range_value(PlaytimeRange::Month), range_of("Year")), ("Month", None));
        assert_eq!((big_number(150.0).0, big_number(59.6).0, big_number(12.4).0), (2.0, 60.0, 12.0));
    }

    #[test]
    fn baselines_line_up_two_sizes_of_text() {
        assert_eq!((baseline(56.0, 1.0), baseline(17.0, 1.5)), (51.0, 19.0));
        assert_eq!((baseline(12.5, 1.5), baseline(9.5, 1.5)), (14.0, 11.0));
        let lift = 17.0 * 1.5 - baseline(17.0, 1.5) - (56.0 - baseline(56.0, 1.0));
        assert_eq!(lift, 1.5);
        let rect = Rect { x: 10.0, y: 10.0, w: 20.0, h: 5.0 };
        assert!(inside(rect, (10.0, 15.0)) && inside(rect, (30.0, 10.0)) && !inside(rect, (31.0, 12.0)));
    }
}
