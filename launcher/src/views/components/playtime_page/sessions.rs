// ------------ Playtime Sessions ------------
// The session list of the Playtime page: a day's section with its rows, and a local session's remove button.

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role};
use peebify_ui::image::Source;
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::Color;

use super::{column, edges, follow, group, session_clock, sup_offset, text_in, tip, words, Picture};
use super::{BIN_INK, SUP_SIZE, TIME_SIZE};
use crate::views::app::Cx;
use crate::views::components::ui::tooltip::{Hint, HintProps};
use crate::views::components::ui::{activated, flow, ink_to, label, lit, pad, plant_icon, plate, pressable, Icon};
use crate::views::data::games::{game, GameId};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::TRASH_2;
use crate::views::lib::ipc::SessionEntry;
use crate::views::lib::motion::{self, HOVER_MS};
use crate::views::lib::playtime::GameFilter;
use crate::views::theme::{self, black, white, RADIUS_KEY, RADIUS_UI};

// ------------ Remove Button ------------
// The bin at the end of a local session's row. It shows while the row is hovered or it has keyboard focus; a first
// click arms it into a white "Remove" pill, a second removes the session. Leaving it or moving focus away disarms it.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemoveOut {
    Took,
    Confirm,
}

struct RemoveButton {
    hint: Hint,
    button: NodeId,
    inner: Option<NodeId>,
    armed: bool,
    busy: bool,
    focused: bool,
    keyboard: bool,
    hovered: bool,
    revealed: Option<bool>,
}

impl RemoveButton {
    // Plants the hidden bin button with its tooltip at the end of a local session's row.
    fn plant(cx: &mut Cx, parent: NodeId, busy: bool) -> Option<RemoveButton> {
        let mut hint = Hint::plant(cx, parent, HintProps::default());
        let scene = cx.scene()?;
        let margin = edges(0.0, 6.0, 0.0, 0.0);
        scene.set_style(hint.node, Style { align: Align::Center, margin, shrink: 0.0, ..flow() });
        let button = scene.add(hint.node, Content::Box(plate(white(0.0), None, RADIUS_KEY)));
        hint.focus_with(button);
        let (armed, focused, keyboard, hovered, revealed) = (false, false, false, false, None);
        let mut remove = RemoveButton { hint, button, inner: None, armed, busy, focused, keyboard, hovered, revealed };
        remove.dress(cx, false);
        Some(remove)
    }

    // Marks the button busy or free while its session is removed, disarming it once free.
    fn set_busy(&mut self, cx: &mut Cx, busy: bool, row_hovered: bool) {
        if busy != self.busy {
            (self.busy, self.armed) = (busy, self.armed && busy);
            self.dress(cx, row_hovered);
        }
    }

    // Draws the button as the bin icon or the armed white pill, disabled while busy.
    fn dress(&mut self, cx: &mut Cx, row_hovered: bool) {
        let label_text = if self.armed { t("playtime.session.removeConfirm") } else { t("playtime.session.remove") };
        self.hint.set(cx, tip(label_text.clone()));
        let Some(scene) = cx.scene() else {
            return;
        };
        if let Some(old) = self.inner.take() {
            scene.remove(old);
        }
        let (rest, hover, size, padding) = match self.armed {
            true => (white(1.0), white(1.0), (Dim::Auto, Dim::Px(28.0)), pad(9.0, 0.0)),
            false => (white(0.0), white(0.1), (Dim::Px(28.0), Dim::Px(28.0)), pad(0.0, 0.0)),
        };
        let (rest, hover) = (plate(rest, None, RADIUS_KEY), plate(hover, None, RADIUS_KEY));
        scene.set_content(self.button, Content::Box(rest.clone()));
        let (align, justify) = (Align::Center, Align::Center);
        scene.set_style(self.button, Style { size, padding, align, justify, shrink: 0.0, ..flow() });
        scene.set_states(self.button, lit(&rest, hover, None));
        let pressing = pressable(Focus::Stop, self.busy);
        let cursor = if self.busy { Cursor::Default } else { pressing.cursor };
        scene.set_input(self.button, Input { cursor, ..pressing });
        scene.set_access(self.button, Access::new(Role::Button, &label_text));
        let inner = if self.armed {
            scene.add(self.button, words(&t("common.remove"), 12.0, 600, black(1.0)))
        } else {
            let bin = Icon { shape: TRASH_2, size: 14.0, spin: false };
            let icon = plant_icon(scene, self.button, bin, BIN_INK.drawn(false));
            scene.set(icon, Property::Opacity, BIN_INK.opacity(self.hovered));
            icon
        };
        scene.set_style(inner, Style { shrink: 0.0, ..flow() });
        self.inner = Some(inner);
        self.reveal(scene, row_hovered);
    }

    // Fades the button in while the row is hovered, it is armed or it has keyboard focus.
    fn reveal(&mut self, scene: &mut Scene, row_hovered: bool) {
        let shown = row_hovered || self.armed || (self.focused && self.keyboard);
        let opacity = if shown { 1.0 } else { 0.0 };
        match self.revealed {
            Some(was) if was == shown => return,
            Some(_) => scene.animate(self.hint.node, &[(Property::Opacity, opacity)], motion::css(HOVER_MS)),
            None => scene.set(self.hint.node, Property::Opacity, opacity),
        }
        self.revealed = Some(shown);
    }

    // Turns an armed button back into the bin, unless its session is being removed.
    fn disarm(&mut self, cx: &mut Cx, row_hovered: bool) {
        if self.armed && !self.busy {
            self.armed = false;
            self.dress(cx, row_hovered);
        }
    }

    // Arms the button on a first press and confirms on a second, disarming when focus or the pointer leaves.
    fn event(&mut self, cx: &mut Cx, event: &Event, row_hovered: bool) -> Option<RemoveOut> {
        if let Event::Focus { node, keyboard } = event {
            let (was, ours) = (self.focused, *node == Some(self.button));
            (self.focused, self.keyboard) = (ours, ours && *keyboard);
            if was && !ours {
                self.disarm(cx, row_hovered);
            }
            if let Some(scene) = cx.scene() {
                self.reveal(scene, row_hovered);
            }
        }
        if self.hint.event(cx, event) {
            return Some(RemoveOut::Took);
        }
        if let Event::Hover { node, on } = event {
            if *node != self.button {
                return None;
            }
            self.hovered = *on;
            if !*on {
                self.disarm(cx, row_hovered);
            }
            if let (Some(icon), false, Some(scene)) = (self.inner, self.armed, cx.scene()) {
                ink_to(scene, icon, BIN_INK, *on);
            }
            return Some(RemoveOut::Took);
        }
        if self.busy || !(activated(cx, self.button, event) || activated(cx, self.hint.node, event)) {
            return None;
        }
        if self.armed {
            return Some(RemoveOut::Confirm);
        }
        self.armed = true;
        self.dress(cx, row_hovered);
        Some(RemoveOut::Took)
    }
}

// ------------ Session Row ------------
// One session: its time range with a later-day mark, the game's dot, icon and name, and its length.
// A click picks or clears its game as the filter; non-local sessions keep the remove button's room empty.

#[derive(Clone, Debug, PartialEq)]
pub(super) struct RowProps {
    pub(super) key: String,
    pub(super) session: SessionEntry,
    pub(super) game: GameId,
    pub(super) picked: bool,
    pub(super) time: String,
    pub(super) later: i64,
    pub(super) width: f32,
    pub(super) color: Color,
    pub(super) icon: Option<Source>,
    pub(super) busy: bool,
    pub(super) language: String,
}

pub(super) enum RowOut {
    Took,
    Pick(GameFilter),
    Remove(SessionEntry),
}

struct SessionRow {
    node: NodeId,
    button: NodeId,
    nodes: [NodeId; 6],
    picture: Picture,
    remove: Option<RemoveButton>,
    hovered: bool,
    props: RowProps,
}

impl SessionRow {
    // Plants a session row with its time, dot, picture, name, length and remove button or empty room.
    fn plant(cx: &mut Cx, parent: NodeId, props: RowProps) -> Option<SessionRow> {
        let scene = cx.scene()?;
        let rest = plate(white(0.0), None, 10.0);
        let node = scene.add(parent, Content::Box(rest.clone()));
        let margin = edges(0.0, -10.0, 0.0, -10.0);
        scene.set_style(node, Style { direction: Direction::Row, align: Align::Center, margin, ..flow() });
        scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        scene.set_states(node, lit(&rest, plate(white(0.05), None, 10.0), None));
        let fill = Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() };
        let min = Style { shrink: 0.0, ..flow() };
        let button = scene.add(node, Content::Box(plate(white(0.0), None, 10.0)));
        let padding = Edges { top: 5.0, right: 8.0, bottom: 5.0, left: 10.0 };
        let row = Style { direction: Direction::Row, align: Align::Center, gap: (14.0, 0.0), padding, ..fill.clone() };
        scene.set_style(button, row);
        scene.set_input(button, pressable(Focus::Stop, false));
        let time_box = group(scene, button, min.clone());
        let time = text_in(scene, time_box, min.clone());
        let sup = text_in(scene, time_box, Style { margin: edges(0.0, 0.0, 0.0, 2.0), ..min.clone() });
        scene.set(sup, Property::OffsetY, sup_offset());
        let dot = scene.add(button, Content::Box(plate(props.color, None, 3.5)));
        scene.set_style(dot, Style { size: (Dim::Px(7.0), Dim::Px(7.0)), ..min.clone() });
        let picture = Picture::plant(scene, button, 34.0, RADIUS_UI, props.icon.clone());
        let (name, length) = (text_in(scene, button, fill), text_in(scene, button, min.clone()));
        let remove = match props.session.local {
            true => RemoveButton::plant(cx, node, props.busy),
            false => {
                let (size, margin) = ((Dim::Px(28.0), Dim::Auto), edges(0.0, 6.0, 0.0, 0.0));
                group(scene, node, Style { size, margin, ..min });
                None
            }
        };
        let nodes = [time_box, time, sup, dot, name, length];
        let mut row = SessionRow { node, button, nodes, picture, remove, hovered: false, props: props.clone() };
        row.dress(cx, props);
        Some(row)
    }

    // Redraws the row only when its props changed.
    fn set(&mut self, cx: &mut Cx, props: RowProps) {
        if self.props != props {
            self.dress(cx, props);
        }
    }

    // Draws the row's time, later-day mark, game, length and spoken label.
    fn dress(&mut self, cx: &mut Cx, props: RowProps) {
        let shown = game(props.game).name;
        if let Some(remove) = self.remove.as_mut() {
            remove.set_busy(cx, props.busy, self.hovered);
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let [time_box, time, sup, dot, name, length] = self.nodes;
        let (size, align) = ((Dim::Px(props.width), Dim::Auto), Align::Start);
        scene.set_style(time_box, Style { direction: Direction::Row, size, shrink: 0.0, align, ..flow() });
        let mut look = label(&props.time, theme::sans(TIME_SIZE, 400), white(0.45));
        look.tabular = true;
        scene.set_content(time, Content::Text(look));
        let later = if props.session.live || props.later <= 0 { String::new() } else { format!("+{}", props.later) };
        scene.set_content(sup, words(&later, SUP_SIZE, 400, white(0.55)));
        scene.set_content(dot, Content::Box(plate(props.color, None, 3.5)));
        self.picture.show(scene, props.game, props.icon.clone());
        let mut look = label(shown, theme::sans(13.5, 500), white(0.9));
        look.trim = Trim::Ellipsis;
        scene.set_content(name, Content::Text(look));
        let clock = session_clock(props.session.minutes);
        scene.set_content(length, words(&clock, 13.5, 600, white(1.0)));
        let spoken = format!("{}{later} {shown} {clock}", props.time);
        scene.set_access(self.button, Access { checked: Some(props.picked), ..Access::new(Role::Button, &spoken) });
        self.props = props;
    }

    // Tracks hover, reports a confirmed removal, and picks or clears the row's game as the filter.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RowOut> {
        let mut took = matches!(event, Event::Hover { node, .. } if *node == self.node);
        if let (Event::Hover { on, .. }, true) = (event, took) {
            self.hovered = *on;
            if let (Some(remove), Some(scene)) = (self.remove.as_mut(), cx.scene()) {
                remove.reveal(scene, *on);
            }
        }
        let hovered = self.hovered;
        match self.remove.as_mut().and_then(|remove| remove.event(cx, event, hovered)) {
            Some(RemoveOut::Confirm) => return Some(RowOut::Remove(self.props.session.clone())),
            Some(RemoveOut::Took) => took = true,
            None => {}
        }
        let id = self.props.game;
        if cx.scene().is_some_and(|scene| self.picture.event(scene, event, id)) {
            return Some(RowOut::Took);
        }
        if activated(cx, self.button, event) {
            return Some(RowOut::Pick(if self.props.picked { GameFilter::All } else { GameFilter::Game(id) }));
        }
        took.then_some(RowOut::Took)
    }

    // Removes the row and its remove button's tooltip from the scene.
    fn remove(self, cx: &mut Cx) {
        if let Some(remove) = self.remove {
            remove.hint.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Day Section ------------
// A day's heading, a hairline, its session count and its total (a hint says it counts sessions started that day),
// then its rows.

#[derive(Clone, Debug, PartialEq)]
pub(super) struct DayProps {
    pub(super) key: String,
    pub(super) heading: String,
    pub(super) count: usize,
    pub(super) total: String,
    pub(super) rows: Vec<RowProps>,
}

pub(super) struct DaySection {
    node: NodeId,
    nodes: [NodeId; 4],
    hint: Hint,
    rows: Vec<SessionRow>,
    pub(super) props: Option<DayProps>,
}

impl DaySection {
    // Plants a day section with its heading, hairline, count, total and rows.
    pub(super) fn plant(cx: &mut Cx, parent: NodeId, props: DayProps) -> Option<DaySection> {
        let scene = cx.scene()?;
        let node = group(scene, parent, column(0.0, 0.0));
        let row = Style { direction: Direction::Row, align: Align::Center, gap: (14.0, 0.0), ..flow() };
        let head = group(scene, node, Style { margin: edges(0.0, 0.0, 4.0, 0.0), ..row });
        let heading = text_in(scene, head, Style { shrink: 0.0, ..flow() });
        let rule = scene.add(head, Content::Box(plate(white(0.08), None, 0.0)));
        let (size, min) = ((Dim::Auto, Dim::Px(1.0)), (Dim::Px(16.0), Dim::Auto));
        scene.set_style(rule, Style { size, min, grow: 1.0, ..flow() });
        let count = text_in(scene, head, Style { shrink: 0.0, ..flow() });
        let hint = Hint::plant(cx, head, tip(t("playtime.day.startedThisDay")));
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { align: Align::Center, shrink: 0.0, ..flow() });
        let total = text_in(scene, hint.node, flow());
        let list = group(scene, node, column(0.0, 0.0));
        let mut day = DaySection { node, nodes: [heading, count, total, list], hint, rows: Vec::new(), props: None };
        day.set(cx, props);
        Some(day)
    }

    // Redraws the day's heading, count and total and follows its rows, when the props changed.
    pub(super) fn set(&mut self, cx: &mut Cx, props: DayProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        self.hint.set(cx, tip(t("playtime.day.startedThisDay")));
        let [heading, count, total, list] = self.nodes;
        if let Some(scene) = cx.scene() {
            scene.set_content(heading, Content::Text(label(&props.heading, theme::display(13.5, 600), white(0.85))));
            let sessions = tv("playtime.day.sessions", &[("count", Arg::Number(props.count as f64))]);
            scene.set_content(count, words(&sessions, 11.5, 400, white(0.55)));
            scene.set_content(total, words(&props.total, 12.5, 500, white(0.55)));
        }
        let same = |row: &SessionRow, wanted: &RowProps| row.props.key == wanted.key;
        let rows = props.rows.clone();
        follow(cx, list, &mut self.rows, rows, same, SessionRow::plant, SessionRow::set, SessionRow::remove);
        self.props = Some(props);
    }

    // Passes the event to the day's hint and rows, returning the first row's real answer.
    pub(super) fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RowOut> {
        let mut took = self.hint.event(cx, event);
        for row in &mut self.rows {
            match row.event(cx, event) {
                Some(RowOut::Took) => took = true,
                Some(out) => return Some(out),
                None => {}
            }
        }
        took.then_some(RowOut::Took)
    }

    // Removes the day's rows, its hint and the section from the scene.
    pub(super) fn remove(self, cx: &mut Cx) {
        self.rows.into_iter().for_each(|row| row.remove(cx));
        self.hint.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}
