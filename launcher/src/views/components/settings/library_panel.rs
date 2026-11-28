// ------------ Library Panel ------------
// The game list on the Games settings tab. Choose which games show in the sidebar, drag to reorder them, and see
// which are installed.

use std::time::Duration;

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Phase, Role};
use peebify_ui::focus;
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{Align, BoxLook, Content, Corners, Dim, Direction, Display, Edges, Shadow, Style};
use peebify_ui::motion::{self, Timed};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll;
use peebify_ui::spring::Motion;
use peebify_ui::{Color, Rect};

use crate::views::app::Cx;
use crate::views::components::layout::sidebar::announce_moved;
use crate::views::components::layout::wallpaper_layer::start_game_switch_wave;
use crate::views::components::ui::panels::{GroupLabel, LabelProps};
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement};
use crate::views::components::ui::{activated, flow, ink_to, label, lit, plain_text, plant_icon, plate, pressable};
use crate::views::components::ui::{Icon, Ink};
use crate::views::data::games::{game, GameId, GAMES};
use crate::views::lib::custom_media::icon_src_for;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{CHECK, CIRCLE_DASHED, EYE_OFF, GRIP_VERTICAL, PLUS};
use crate::views::lib::motion::{css_curve, EASE_OUT_SOFT};
use crate::views::lib::reorder::{
    aim, crossed, key_target, preview_order, rest_offset, shift_for, step_of, Held, Phase as Lift, Slot, KEY_HINT,
    LIFT_SCALE, SETTLE_MS, SHIFT_MS, SWAP_MS,
};
use crate::views::store::library_store::{self, move_to, set_preview};
use crate::views::store::session_ui_store::set_settings_game;
use crate::views::store::ui_store::set_active_game;
use crate::views::store::{Changed, Stores};
use crate::views::theme::{self, black, white, AMBER_300, EMERALD_300, RADIUS_TILE, RADIUS_UI};

const SOURCE: &str = "library-panel";
const INSTALLED: Color = Color { a: 0.8, ..EMERALD_300 };
const UNFINISHED: Color = Color { a: 0.8, ..AMBER_300 };
const HELD_SHADOW: Shadow = Shadow { dx: 0.0, dy: 14.0, blur: 32.0, spread: 0.0, color: black(0.45), inset: false };
const HIDE_INK: Ink = Ink { rest: white(0.55), hover: white(1.0) };
const PRESS_HIDDEN: f32 = 0.99;

// Returns the eased motion the other rows shift with while one is held.
fn shift() -> Motion {
    css_curve(EASE_OUT_SOFT, SHIFT_MS)
}

// Returns the timed glide rows use when their place in the list changes.
fn swap_glide() -> Option<Motion> {
    Some(Motion::Timed(Timed { curve: EASE_OUT_SOFT, ms: SWAP_MS }))
}

// Returns the game name argument the translated strings take.
fn named(name: &str) -> [(&'static str, Arg); 1] {
    [("game", Arg::Text(name.to_string()))]
}

// Returns the look a game icon is drawn with in the list, cover-fitted with rounded corners.
fn icon_look(source: Source) -> ImageLook {
    ImageLook { fit: Fit::Cover, radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) }
}

// Plants a 36 px game icon at the given opacity that ignores the pointer, empty when there is none.
fn plant_image(scene: &mut Scene, parent: NodeId, source: Option<Source>, opacity: f32) -> NodeId {
    let node = scene.add(parent, source.map_or(Content::Group, |source| Content::Image(icon_look(source))));
    scene.set_style(node, Style { size: (Dim::Px(36.0), Dim::Px(36.0)), shrink: 0.0, ..flow() });
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    scene.set(node, Property::Opacity, opacity);
    node
}

// ------------ Install State ------------
// The small line under a game's name: installed in green, an unfinished install in amber, else not installed.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InstallState {
    Installed,
    Unfinished,
    Missing,
}

// Tells whether the game is installed, has an unfinished install or is not installed.
fn install_state(stores: &Stores, id: GameId) -> InstallState {
    if stores.games.installed.contains(&id) {
        InstallState::Installed
    } else if stores.games.pending_installs.contains_key(&id) {
        InstallState::Unfinished
    } else {
        InstallState::Missing
    }
}

// Returns the tone, icon and text key for an install state.
fn state_look(state: InstallState) -> (Color, &'static [&'static str], &'static str) {
    match state {
        InstallState::Installed => (INSTALLED, CHECK, "settings.library.installed"),
        InstallState::Unfinished => (UNFINISHED, CIRCLE_DASHED, "settings.library.installUnfinished"),
        InstallState::Missing => (white(0.55), CIRCLE_DASHED, "settings.library.notInstalled"),
    }
}

struct StateLine {
    node: NodeId,
    icon: NodeId,
    text: NodeId,
    drawn: Option<(InstallState, String)>,
}

impl StateLine {
    // Plants an empty install state line.
    fn plant(scene: &mut Scene, parent: NodeId) -> StateLine {
        let node = scene.add(parent, Content::Group);
        let margin = Edges { top: Dim::Px(1.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(node, Style { align: Align::Center, gap: (4.0, 0.0), margin, ..flow() });
        let icon = scene.add(node, Content::Group);
        let text = scene.add(node, plain_text());
        scene.set_style(text, flow());
        StateLine { node, icon, text, drawn: None }
    }

    // Draws the install state's icon and words, doing nothing when they are already shown.
    fn dress(&mut self, scene: &mut Scene, state: InstallState) {
        let (tone, shape, key) = state_look(state);
        let words = t(key);
        if self.drawn.as_ref() == Some(&(state, words.clone())) {
            return;
        }
        scene.remove(self.icon);
        self.icon = plant_icon(scene, self.node, Icon { shape, size: 11.0, spin: false }, tone);
        scene.reorder(self.icon, 0);
        scene.set_content(self.text, Content::Text(label(&words, theme::sans(11.0, 400), tone)));
        self.drawn = Some((state, words));
    }
}

// ------------ Rows In The Sidebar ------------
// A draggable row with a grip, a button that picks the game, and a hide button that rests on the last game shown.
// Picking another game notes its icon's centre for the game-switch wave, as the rail does.

#[derive(Clone, Debug, PartialEq)]
struct RowLook {
    on: bool,
    held: bool,
    last: bool,
    described: bool,
    name: String,
    tip: String,
    state: InstallState,
}

struct ShownRow {
    id: GameId,
    wrap: NodeId,
    grip: NodeId,
    select: NodeId,
    image: NodeId,
    source: Option<Source>,
    name: NodeId,
    state: StateLine,
    hint: Hint,
    hide: NodeId,
    hide_icon: NodeId,
    laid: Option<Rect>,
    look: Option<RowLook>,
    hide_hovered: bool,
}

// Returns a row's layout style, gliding to new places only when asked.
fn row_style(glide: bool) -> Style {
    let glide = if glide { swap_glide() } else { None };
    Style { align: Align::Center, gap: (10.0, 0.0), padding: Edges::all(10.0), shrink: 0.0, glide, ..flow() }
}

// Returns a row's box for its picked, held and hovered state, with a shadow while held.
fn row_box(on: bool, held: bool, hovered: bool) -> BoxLook {
    let (fill, border) = match (held, on, hovered) {
        (true, _, _) => (white(0.1), white(0.25)),
        (false, true, _) => (white(0.1), white(0.45)),
        (false, false, true) => (white(0.06), white(0.2)),
        (false, false, false) => (white(0.04), white(0.08)),
    };
    let mut look = plate(fill, Some((border, false)), RADIUS_UI);
    if held {
        look.shadows = vec![HELD_SHADOW];
    }
    look
}

impl ShownRow {
    // Plants a sidebar row with its grip, icon, name, install line and hide button.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, id: GameId) -> Option<ShownRow> {
        let source = icon_src_for(id, &cx.stores.customization.game_icons);
        let scene = cx.scene()?;
        let wrap = scene.add(parent, Content::Box(row_box(false, false, false)));
        scene.set_style(wrap, row_style(true));
        scene.set_input(wrap, Input { hit: Hit::Box, cursor: Cursor::Grab, drag: true, ..Input::default() });
        scene.watch_size(wrap, true);
        let grip = plant_icon(scene, wrap, Icon { shape: GRIP_VERTICAL, size: 15.0, spin: false }, white(1.0));
        scene.set_input(grip, Input { hit: Hit::None, ..Input::default() });
        scene.set(grip, Property::Opacity, 0.25);
        let select = scene.add(wrap, Content::Group);
        let min = (Dim::Px(0.0), Dim::Auto);
        scene.set_style(select, Style { align: Align::Center, gap: (10.0, 0.0), grow: 1.0, min, ..flow() });
        let input = Input { drag: true, cursor: Cursor::Grab, ..pressable(Focus::Stop, false) };
        scene.set_input(select, input);
        let image = plant_image(scene, select, source.clone(), 1.0);
        let column = scene.add(select, Content::Group);
        scene.set_style(column, Style { direction: Direction::Column, min, ..flow() });
        scene.set_input(column, Input { hit: Hit::None, ..Input::default() });
        let name = scene.add(column, plain_text());
        scene.set_style(name, Style { min, ..flow() });
        let state = StateLine::plant(scene, column);
        let hint = Hint::plant(cx, wrap, HintProps::default());
        let scene = cx.scene()?;
        let hide = scene.add(hint.node, Content::Box(plate(white(0.0), Some((white(0.1), false)), RADIUS_TILE)));
        scene.set_style(hide, Style { padding: Edges::all(7.0), ..flow() });
        let hide_icon = plant_icon(scene, hide, Icon { shape: EYE_OFF, size: 14.0, spin: false }, white(1.0));
        scene.set_input(hide_icon, Input { hit: Hit::None, ..Input::default() });
        let mut row = ShownRow {
            id,
            wrap,
            grip,
            select,
            image,
            source,
            name,
            state,
            hint,
            hide,
            hide_icon,
            laid: None,
            look: None,
            hide_hovered: false,
        };
        row.hint.focus_with(hide);
        Some(row)
    }

    // Updates the row's icon, box, cursor, words, tooltip and hide button, skipping an unchanged look.
    fn dress(&mut self, cx: &mut Cx<'_>, look: RowLook) {
        let source = icon_src_for(self.id, &cx.stores.customization.game_icons);
        if self.look.as_ref() == Some(&look) && source == self.source {
            return;
        }
        let tip = HintProps { tip: Some(look.tip.clone()), placement: Placement::Bottom, wrap: None };
        self.hint.set(cx, tip);
        let Some(scene) = cx.scene() else {
            return;
        };
        if source != self.source {
            if let Some(source) = source.clone() {
                scene.set_content(self.image, Content::Image(icon_look(source)));
            }
            self.source = source;
        }
        let rest = row_box(look.on, look.held, false);
        let hover = if look.on || look.held { rest.clone() } else { row_box(false, false, true) };
        scene.set_content(self.wrap, Content::Box(rest.clone()));
        scene.set_states(self.wrap, lit(&rest, hover, None));
        let cursor = if look.held { Cursor::Grabbing } else { Cursor::Grab };
        scene.set_input(self.wrap, Input { hit: Hit::Box, cursor, drag: true, ..Input::default() });
        let input = Input { drag: true, cursor, ..pressable(Focus::Stop, false) };
        scene.set_input(self.select, input);
        scene.animate(self.grip, &[(Property::Opacity, if look.held { 0.6 } else { 0.25 })], motion_css());
        let access = Access {
            current: look.on,
            description: look.described.then(|| t(KEY_HINT)),
            ..Access::new(Role::Button, &look.name)
        };
        scene.set_access(self.select, access);
        let mut name = label(&look.name, theme::sans(13.0, 500), white(if look.on { 1.0 } else { 0.8 }));
        name.trim = Trim::Ellipsis;
        scene.set_content(self.name, Content::Text(name));
        self.state.dress(scene, look.state);
        let removing = tv("settings.library.removeFromSidebar", &named(&look.name));
        scene.set_input(self.hide, pressable(Focus::Stop, look.last));
        scene.set_access(self.hide, Access::new(Role::Button, &removing));
        scene.set(self.hide, Property::Opacity, if look.last { 0.4 } else { 1.0 });
        self.look = Some(look);
        self.shade(scene);
    }

    // Draws the hide button's border and icon for its hover, staying at rest on the last game.
    fn shade(&self, scene: &mut Scene) {
        let last = self.look.as_ref().is_some_and(|look| look.last);
        let hovered = self.hide_hovered && !last;
        let border = if hovered { white(0.25) } else { white(0.1) };
        scene.set_content(self.hide, Content::Box(plate(white(0.0), Some((border, false)), RADIUS_TILE)));
        ink_to(scene, self.hide_icon, HIDE_INK, hovered);
    }

    // Removes the row and its tooltip.
    fn remove(self, cx: &mut Cx<'_>) {
        let wrap = self.wrap;
        self.hint.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(wrap);
        }
    }
}

// Returns the hover-length motion the grip fades with.
fn motion_css() -> Motion {
    crate::views::lib::motion::css(crate::views::lib::motion::HOVER_MS)
}

// ------------ Rows Not In The Sidebar ------------
// A hidden game is one button: its dimmed icon, name and install state, and a plus that puts it back.

struct HiddenRow {
    id: GameId,
    node: NodeId,
    image: NodeId,
    source: Option<Source>,
    name: NodeId,
    state: StateLine,
}

impl HiddenRow {
    // Plants a row for a game not in the sidebar, with a dimmed icon and a plus.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, id: GameId) -> Option<HiddenRow> {
        let source = icon_src_for(id, &cx.stores.customization.game_icons);
        let scene = cx.scene()?;
        let rest = plate(white(0.03), Some((white(0.08), false)), RADIUS_UI);
        let hover = plate(white(0.06), Some((white(0.2), false)), RADIUS_UI);
        let node = scene.add(parent, Content::Box(rest.clone()));
        let style = Style { align: Align::Center, gap: (10.0, 0.0), padding: Edges::all(10.0), shrink: 0.0, ..flow() };
        scene.set_style(node, style);
        scene.set_states(node, lit(&rest, hover, Some(PRESS_HIDDEN)));
        scene.set_input(node, pressable(Focus::Stop, false));
        let spacer = scene.add(node, Content::Group);
        scene.set_style(spacer, Style { size: (Dim::Px(15.0), Dim::Auto), shrink: 0.0, ..flow() });
        let image = plant_image(scene, node, source.clone(), 0.55);
        let column = scene.add(node, Content::Group);
        let min = (Dim::Px(0.0), Dim::Auto);
        scene.set_style(column, Style { direction: Direction::Column, grow: 1.0, min, ..flow() });
        scene.set_input(column, Input { hit: Hit::None, ..Input::default() });
        let name = scene.add(column, plain_text());
        scene.set_style(name, Style { min, ..flow() });
        let state = StateLine::plant(scene, column);
        let plus = scene.add(node, Content::Box(plate(white(0.0), Some((white(0.1), false)), RADIUS_TILE)));
        scene.set_style(plus, Style { padding: Edges::all(7.0), shrink: 0.0, ..flow() });
        scene.set_input(plus, Input { hit: Hit::None, ..Input::default() });
        plant_icon(scene, plus, Icon { shape: PLUS, size: 14.0, spin: false }, white(0.5));
        Some(HiddenRow { id, node, image, source, name, state })
    }

    // Updates the hidden row's icon, name and install state.
    fn dress(&mut self, cx: &mut Cx<'_>) {
        let source = icon_src_for(self.id, &cx.stores.customization.game_icons);
        let state = install_state(cx.stores, self.id);
        let Some(scene) = cx.scene() else {
            return;
        };
        if source != self.source {
            if let Some(source) = source.clone() {
                scene.set_content(self.image, Content::Image(icon_look(source)));
            }
            self.source = source;
        }
        let name = game(self.id).name;
        let mut text = label(name, theme::sans(13.0, 500), white(0.7));
        text.trim = Trim::Ellipsis;
        scene.set_content(self.name, Content::Text(text));
        scene.set_access(self.node, Access::new(Role::Button, name));
        self.state.dress(scene, state);
    }
}

// ------------ Dragging ------------
// A press on a row that moves 4 px picks it up; the rest is lib/reorder.rs, as on the rail. The page may scroll under
// a held row, so the pull counts how far the list itself moved.

struct Drag {
    id: GameId,
    start: f32,
    moved: bool,
    slots: Vec<Slot>,
    list_at: f32,
    held: Option<Held>,
    previewed: Option<usize>,
    settle: Option<u32>,
}

// ------------ The Panel ------------

pub struct LibraryPanel {
    pub node: NodeId,
    heading: GroupLabel,
    list: NodeId,
    rows: Vec<ShownRow>,
    hidden_block: NodeId,
    hidden_heading: GroupLabel,
    hidden_list: NodeId,
    hidden: Vec<HiddenRow>,
    drag: Option<Drag>,
    suppress_click: bool,
    reglide: Option<u32>,
}

// Returns the sidebar order, following another list's drag preview but never its own.
fn visible_order(stores: &Stores) -> Vec<GameId> {
    match &stores.library.preview {
        Some(preview) if preview.source != SOURCE => preview.order.clone(),
        _ => stores.library.visible.clone(),
    }
}

// Returns the games not in the sidebar, in table order.
fn hidden_games(visible: &[GameId]) -> Vec<GameId> {
    GameId::ALL.into_iter().filter(|id| !visible.contains(id)).collect()
}

impl LibraryPanel {
    // Returns the stores whose changes redraw the panel.
    pub fn reads() -> Changed {
        Changed::LIBRARY
            | Changed::GAMES
            | Changed::UI
            | Changed::SESSION
            | Changed::CUSTOMIZATION
            | Changed::LANGUAGE
           
    }

    // Plants the panel with its sidebar list and the block of hidden games, then fills them.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> LibraryPanel {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, ..flow() });
                node
            }
            None => parent,
        };
        let heading = GroupLabel::plant(cx, node, LabelProps::default());
        let column = |gap: f32| Style { direction: Direction::Column, gap: (0.0, gap), ..flow() };
        let (list, hidden_block) = match cx.scene() {
            Some(scene) => {
                let list = scene.add(node, Content::Group);
                scene.set_style(list, column(8.0));
                let block = scene.add(node, Content::Group);
                let margin = Edges { top: Dim::Px(24.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(block, Style { margin, ..column(0.0) });
                (list, block)
            }
            None => (node, node),
        };
        let hidden_heading = GroupLabel::plant(cx, hidden_block, LabelProps::default());
        let hidden_list = match cx.scene() {
            Some(scene) => {
                let list = scene.add(hidden_block, Content::Group);
                scene.set_style(list, column(8.0));
                list
            }
            None => hidden_block,
        };
        let mut panel = LibraryPanel {
            node,
            heading,
            list,
            rows: Vec::new(),
            hidden_block,
            hidden_heading,
            hidden_list,
            hidden: Vec::new(),
            drag: None,
            suppress_click: false,
            reglide: None,
        };
        panel.update(cx, Changed::NONE);
        panel
    }

    // Redraws the heading with its count and brings both lists in line with the sidebar order.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        let order = visible_order(cx.stores);
        let vars = [("shown", Arg::Number(order.len() as f64)), ("total", Arg::Number(GAMES.len() as f64))];
        let hint = Some(tv("settings.library.visibleCount", &vars));
        self.heading.set(cx, LabelProps { label: t("settings.library.inSidebar"), hint, compact: false });
        self.sync_rows(cx, &order);
        self.sync_hidden(cx, &order);
    }

    // Removes, adds and reorders the sidebar rows to match the order and dresses each one.
    fn sync_rows(&mut self, cx: &mut Cx<'_>, order: &[GameId]) {
        let gone: Vec<usize> = (0..self.rows.len()).rev().filter(|at| !order.contains(&self.rows[*at].id)).collect();
        for at in gone {
            self.rows.remove(at).remove(cx);
        }
        let before: Vec<GameId> = self.rows.iter().map(|row| row.id).collect();
        for id in order {
            if !self.rows.iter().any(|row| row.id == *id) {
                if let Some(row) = ShownRow::plant(cx, self.list, *id) {
                    self.rows.push(row);
                }
            }
        }
        self.rows.sort_by_key(|row| order.iter().position(|id| *id == row.id));
        let moved = before.iter().ne(order.iter());
        let selected = cx.stores.session.settings_game;
        let held = self.drag.as_ref().filter(|drag| drag.moved).map(|drag| drag.id);
        let (last, described) = (order.len() <= 1, order.len() > 1);
        for (index, row) in self.rows.iter_mut().enumerate() {
            let name = game(row.id).name.to_string();
            let tip = if last {
                t("settings.library.keepOne")
            } else {
                tv("settings.library.removeFromSidebar", &named(&name))
            };
            let state = install_state(cx.stores, row.id);
            let look =
                RowLook { on: row.id == selected, held: held == Some(row.id), last, described, name, tip, state };
            row.dress(cx, look);
            if let (true, Some(scene)) = (moved, cx.scene()) {
                scene.reorder(row.wrap, index);
            }
        }
    }

    // Plants the hidden rows again when the hidden set changes and hides the block when it is empty.
    fn sync_hidden(&mut self, cx: &mut Cx<'_>, order: &[GameId]) {
        let wanted = hidden_games(order);
        if wanted.iter().ne(self.hidden.iter().map(|row| &row.id)) {
            for row in self.hidden.drain(..) {
                if let Some(scene) = cx.scene() {
                    scene.remove(row.node);
                }
            }
            for id in &wanted {
                if let Some(row) = HiddenRow::plant(cx, self.hidden_list, *id) {
                    self.hidden.push(row);
                }
            }
        }
        for row in &mut self.hidden {
            row.dress(cx);
        }
        self.hidden_heading.set(cx, LabelProps { label: t("settings.library.notInSidebar"), ..LabelProps::default() });
        if let Some(scene) = cx.scene() {
            let display = if wanted.is_empty() { Display::None } else { Display::Flex };
            let margin = Edges { top: Dim::Px(24.0), ..Edges::all(Dim::Px(0.0)) };
            let style = Style { display, direction: Direction::Column, margin, ..flow() };
            scene.set_style(self.hidden_block, style);
        }
    }

    // Handles row sizes, drag, keyboard moves, hover, picking, hiding and showing games.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        match event {
            Event::Sized { node, rect } => {
                if let Some(row) = self.rows.iter_mut().find(|row| row.wrap == *node) {
                    row.laid = Some(*rect);
                    return true;
                }
            }
            Event::Timer(id) if self.reglide == Some(*id) => {
                self.reglide = None;
                if let Some(scene) = cx.scene() {
                    for row in &self.rows {
                        scene.set_style(row.wrap, row_style(true));
                    }
                }
                return true;
            }
            Event::Timer(id) if self.drag.as_ref().is_some_and(|drag| drag.settle == Some(*id)) => {
                self.land(cx);
                return true;
            }
            Event::Drag { node, phase, y, .. } => {
                if let Some(at) = self.rows.iter().position(|row| row.wrap == *node || row.select == *node) {
                    self.dragged(cx, at, *phase, *y);
                    return true;
                }
            }
            Event::Key(key) => {
                let focused = cx.scene().and_then(|scene| focus::focused(scene));
                let at = self.rows.iter().position(|row| Some(row.select) == focused);
                if let (Some(at), None) = (at, self.drag.as_ref()) {
                    if let Some(to) = key_target(key, at, self.rows.len()) {
                        self.keyed(cx, at, to);
                        return true;
                    }
                }
            }
            Event::Hover { node, on } => {
                if let Some(row) = self.rows.iter_mut().find(|row| row.hide == *node) {
                    row.hide_hovered = *on;
                    if let Some(scene) = cx.scene() {
                        row.shade(scene);
                    }
                }
            }
            _ => {}
        }
        let mut took = false;
        let mut picked = None;
        let mut hidden = None;
        for row in &mut self.rows {
            took |= row.hint.event(cx, event);
            if activated(cx, row.select, event) {
                picked = Some((row.id, row.image));
            }
            let last = row.look.as_ref().is_some_and(|look| look.last);
            if !last && activated(cx, row.hide, event) {
                hidden = Some(row.id);
            }
        }
        if let Some((id, image)) = picked {
            if std::mem::take(&mut self.suppress_click) && matches!(event, Event::Click { .. }) {
                return true;
            }
            if id != cx.stores.session.settings_game {
                if let Some(rect) = cx.scene().and_then(|scene| scene.bounds(image)) {
                    let now = cx.now;
                    start_game_switch_wave(cx.ui, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, now);
                }
            }
            set_settings_game(cx.stores, id);
            if id != cx.stores.ui.active_game {
                set_active_game(cx, id);
            }
            return true;
        }
        if let Some(id) = hidden {
            library_store::hide(cx, id);
            return true;
        }
        let shown = self.hidden.iter().find(|row| activated(cx, row.node, event)).map(|row| row.id);
        if let Some(id) = shown {
            library_store::show(cx, id);
            return true;
        }
        took
    }

    // Clears a drag preview still in progress and removes the panel.
    pub fn remove(mut self, cx: &mut Cx<'_>) {
        if self.drag.is_some() {
            set_preview(cx, SOURCE, None);
        }
        for row in self.rows.drain(..) {
            row.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Moves the focused row's game to a new place and announces the move.
    fn keyed(&mut self, cx: &mut Cx<'_>, at: usize, to: usize) {
        let id = self.rows[at].id;
        let total = self.rows.len();
        move_to(cx, id, to);
        announce_moved(cx, "settings.library.moved", id, to, total);
    }

    // Returns the list's top on screen, or zero before it is laid out.
    fn list_top(&self, cx: &mut Cx<'_>) -> f32 {
        cx.scene().and_then(|scene| scene.bounds(self.list)).map_or(0.0, |rect| rect.y)
    }

    // Starts, moves or drops a row drag, ignoring a drag when fewer than two rows are shown.
    fn dragged(&mut self, cx: &mut Cx<'_>, at: usize, phase: Phase, y: f32) {
        match phase {
            Phase::Start => {
                if self.rows.len() < 2 {
                    return;
                }
                if self.drag.as_ref().is_some_and(|drag| drag.settle.is_some()) {
                    self.land(cx);
                }
                self.suppress_click = false;
                let list_at = self.list_top(cx);
                let id = self.rows[at].id;
                self.drag = Some(Drag {
                    id,
                    start: y,
                    moved: false,
                    slots: Vec::new(),
                    list_at,
                    held: None,
                    previewed: None,
                    settle: None,
                });
            }
            Phase::Move => self.pulled(cx, y),
            Phase::End | Phase::Cancel => self.dropped(cx),
        }
    }

    // Lifts the row once the pointer moves far enough, then shifts the others and previews the new order.
    fn pulled(&mut self, cx: &mut Cx<'_>, y: f32) {
        let Some(drag) = self.drag.as_mut().filter(|drag| drag.settle.is_none()) else {
            return;
        };
        if !drag.moved {
            if !crossed(drag.start, y) {
                return;
            }
            let slots: Option<Vec<Slot>> = self
                .rows
                .iter()
                .map(|row| row.laid.map(|laid| Slot { top: laid.y, bottom: laid.y + laid.h }))
                .collect();
            let Some(slots) = slots.filter(|slots| slots.len() >= 2) else {
                self.drag = None;
                return;
            };
            drag.slots = slots;
            drag.moved = true;
            self.suppress_click = true;
        }
        let list = self.list;
        if let Some(scene) = cx.scene() {
            if let Some(scroller) = scroll::nearest(scene, list) {
                scroll::edge_scroll(scene, scroller, y);
            }
        }
        let list_now = self.list_top(cx);
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        let Some(from) = self.rows.iter().position(|row| row.id == drag.id) else {
            return;
        };
        let step = step_of(&drag.slots, from);
        let scrolled = drag.list_at - list_now;
        let Some((offset, to)) = aim(&drag.slots, from, step, y - drag.start + scrolled) else {
            return;
        };
        let held = Held { from, to, offset, step, phase: Lift::Drag };
        drag.held = Some(held);
        let changed = drag.previewed != Some(to);
        drag.previewed = Some(to);
        if let Some(scene) = cx.scene() {
            for (index, row) in self.rows.iter().enumerate() {
                if index == from {
                    scene.set(row.wrap, Property::OffsetY, offset);
                    scene.set(row.wrap, Property::Scale, LIFT_SCALE);
                } else {
                    scene.animate(row.wrap, &[(Property::OffsetY, shift_for(&held, index))], shift());
                }
            }
        }
        let ids: Vec<GameId> = self.rows.iter().map(|row| row.id).collect();
        if changed {
            set_preview(cx, SOURCE, preview_order(&ids, from, to));
        }
        self.relook(cx);
    }

    // Lets a held row settle into its new place, or lands it at once with reduced motion.
    fn dropped(&mut self, cx: &mut Cx<'_>) {
        let Some(drag) = self.drag.as_mut() else {
            return;
        };
        let Some(held) = drag.held.filter(|_| drag.moved) else {
            self.drag = None;
            return;
        };
        if motion::reduced() {
            self.land(cx);
            return;
        }
        let rest = rest_offset(&drag.slots, held.from, held.to);
        drag.held = Some(Held { offset: rest, phase: Lift::Settle, ..held });
        let settle = css_curve(EASE_OUT_SOFT, SETTLE_MS);
        if let (Some(row), Some(scene)) = (self.rows.get(held.from), cx.scene()) {
            scene.animate(row.wrap, &[(Property::OffsetY, rest), (Property::Scale, 1.0)], settle);
        }
        let timer = cx.timer(Duration::from_millis(u64::from(SETTLE_MS)));
        if let Some(drag) = self.drag.as_mut() {
            drag.settle = Some(timer);
        }
    }

    // Ends the drag, saving the new order when the row moved, and clears the preview.
    fn land(&mut self, cx: &mut Cx<'_>) {
        let Some(drag) = self.drag.take() else {
            return;
        };
        let held = drag.held.filter(|held| held.to != held.from);
        if let Some(scene) = cx.scene() {
            for row in &self.rows {
                if held.is_some() {
                    scene.set_style(row.wrap, row_style(false));
                }
                scene.set(row.wrap, Property::OffsetY, 0.0);
                scene.set(row.wrap, Property::Scale, 1.0);
            }
        }
        if let Some(held) = held {
            move_to(cx, drag.id, held.to);
            self.reglide = Some(cx.timer(Duration::ZERO));
        }
        set_preview(cx, SOURCE, None);
        self.relook(cx);
    }

    // Dresses the rows again for the current order.
    fn relook(&mut self, cx: &mut Cx<'_>) {
        let order = visible_order(cx.stores);
        self.sync_rows(cx, &order);
    }
}

// ------------ Tests ------------
// The panel follows another list's drag preview but not its own, lists the games the sidebar hides in table order,
// and words each install state.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc::PendingInstall;
    use crate::views::store::library_store::LibraryPreview;

    #[test]
    fn the_list_follows_the_rails_preview_but_never_its_own() {
        let mut stores = Stores::default();
        stores.library.visible = vec![GameId::Wuwa, GameId::Zzz];
        assert_eq!(visible_order(&stores), [GameId::Wuwa, GameId::Zzz]);
        stores.library.preview =
            Some(LibraryPreview { source: "sidebar".into(), order: vec![GameId::Zzz, GameId::Wuwa] });
        assert_eq!(visible_order(&stores), [GameId::Zzz, GameId::Wuwa]);
        stores.library.preview = Some(LibraryPreview { source: SOURCE.into(), order: vec![GameId::Zzz, GameId::Wuwa] });
        assert_eq!(visible_order(&stores), [GameId::Wuwa, GameId::Zzz]);
    }

    #[test]
    fn hidden_games_keep_the_table_order() {
        let hidden = hidden_games(&[GameId::Zzz, GameId::Wuwa]);
        assert_eq!(hidden.len(), GAMES.len() - 2);
        assert!(!hidden.contains(&GameId::Wuwa) && !hidden.contains(&GameId::Zzz));
        assert!(hidden.windows(2).all(|pair| (pair[0] as usize) < (pair[1] as usize)));
        assert!(hidden_games(&GameId::ALL).is_empty());
    }

    #[test]
    fn each_install_state_has_its_tone_and_words() {
        let mut stores = Stores::default();
        assert_eq!(install_state(&stores, GameId::Wuwa), InstallState::Missing);
        let pending = PendingInstall { path: "D:/Games".into(), version_type: "default".into() };
        stores.games.pending_installs.insert(GameId::Wuwa, pending);
        assert_eq!(install_state(&stores, GameId::Wuwa), InstallState::Unfinished);
        stores.games.installed.push(GameId::Wuwa);
        assert_eq!(install_state(&stores, GameId::Wuwa), InstallState::Installed);
        assert_eq!(state_look(InstallState::Installed).2, "settings.library.installed");
        assert_eq!(state_look(InstallState::Unfinished).0, UNFINISHED);
        assert_eq!(state_look(InstallState::Missing).1, CIRCLE_DASHED);
        assert_eq!(row_box(true, true, false).shadows, vec![HELD_SHADOW]);
        assert!(row_box(true, false, true).shadows.is_empty());
    }
}
