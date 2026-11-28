// ------------ Popover Menu ------------
// The look every pop-out in the launcher shares, the collapse they grow by, the panel they open in, a pop-out menu
// with its keyboard handling, and the menu rows and icon tiles the Home page's lists use too.

use std::time::Instant;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, LayerId, Role};
use peebify_ui::glass::GlassLook;
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{Align, Clip, Content, Corners, Dim, Direction, Display, Edges, Position, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Driven;
use peebify_ui::{focus, window, Color, Rect};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_END, VK_HOME, VK_UP};

use super::{activated, flow, label, plain_box, plain_text, plant_icon, plate, pressable, Icon, Ink};
use crate::views::app::Cx;
use crate::views::lib::motion::{self, Collapse, COLLAPSE, EASE, HOVER_MS};
use crate::views::lib::scale_transition::rescaling;
use crate::views::theme::{self, white, Recipe, RED_300, RED_500};
use crate::views::theme::{RADIUS_KEY, RADIUS_TILE, RADIUS_UI, SHADOW_2XL, Z_TOOLTIP};

pub const MENU_GAP: f32 = 6.0;
const FLIP_MARGIN: f32 = 8.0;

// ------------ Menu Look ------------
// Every dropdown and pop-out is the Home page's Quick settings glass, rounded; a panel adds the large shadow. Rows
// get a soft highlight behind them and an icon tile, red for a dangerous one.

// Returns the rounded Quick settings glass every pop-out uses.
pub fn menu_surface() -> GlassLook {
    GlassLook { radius: Corners::all(RADIUS_UI), ..theme::glass(Recipe::Panel) }
}

// Returns the pop-out glass with the large shadow a panel adds.
pub fn menu_panel() -> GlassLook {
    GlassLook { shadows: vec![SHADOW_2XL], ..menu_surface() }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowLook {
    pub ink: Color,
    pub padding: Edges<f32>,
    pub gap: f32,
    pub size: f32,
}

// Returns a menu row's ink, padding, gap and text size, red for a dangerous one.
pub fn menu_row(danger: bool) -> RowLook {
    let ink = if danger { RED_300 } else { white(0.85) };
    RowLook { ink, padding: Edges { top: 7.0, right: 12.0, bottom: 7.0, left: 12.0 }, gap: 10.0, size: 13.0 }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TileLook {
    pub fill: Ink,
    pub ink: Ink,
    pub side: f32,
    pub radius: f32,
}

// Returns a menu row's icon tile fill and ink, red for a dangerous one.
pub fn menu_icon(danger: bool) -> TileLook {
    let (fill, ink) = if danger {
        (Ink::fixed(Color { a: 0.12, ..RED_500 }), Ink::fixed(Color { a: 0.9, ..RED_300 }))
    } else {
        (Ink { rest: white(0.06), hover: white(0.09) }, Ink { rest: white(0.65), hover: white(0.9) })
    };
    TileLook { fill, ink, side: 28.0, radius: RADIUS_TILE }
}

// Adds the row's hidden soft highlight behind its contents, inset from its edges.
pub fn plant_highlight(scene: &mut Scene, parent: NodeId, inset: Edges<f32>) -> NodeId {
    let node = scene.insert(parent, 0, Content::Box(plate(white(0.05), None, RADIUS_KEY)));
    let inset = Edges {
        top: Dim::Px(inset.top),
        right: Dim::Px(inset.right),
        bottom: Dim::Px(inset.bottom),
        left: Dim::Px(inset.left),
    };
    scene.set_style(node, Style { position: Position::Absolute, inset, ..Style::default() });
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    scene.set(node, Property::Opacity, 0.0);
    node
}

// Fades the row highlight in or out.
pub fn light(scene: &mut Scene, highlight: NodeId, on: bool) {
    scene.animate(highlight, &[(Property::Opacity, if on { 1.0 } else { 0.0 })], motion::css_curve(EASE, HOVER_MS));
}

// Tells whether the focused node got its focus from the keyboard.
pub fn keyed(scene: &Scene) -> bool {
    focus::focused(scene).is_some_and(|node| scene.state(node).keyboard)
}

// Moves the focus to the node, keeping keyboard focus rings when the keyboard was in use.
pub fn refocus(cx: &mut Cx, node: NodeId) {
    if let Some(scene) = cx.scene() {
        let keyboard = keyed(scene);
        focus::focus(scene, Some(node), keyboard);
    }
}

// ------------ Collapse ------------
// A body that grows to its own height on the flow spring and pours back on the pour spring, fading as it goes.
// A closed body is hidden, so nothing inside it takes Tab.

pub struct Fold {
    pub clip: NodeId,
    pub body: NodeId,
    height: Driven,
    full: Option<f32>,
    open: bool,
    moving: bool,
    collapse: Collapse,
}

// Returns the fold's style at the given height, hidden when not shown.
fn fold_style(height: Dim, shown: bool) -> Style {
    let display = if shown { Display::Flex } else { Display::None };
    Style { display, direction: Direction::Column, size: (Dim::Auto, height), shrink: 0.0, ..flow() }
}

impl Fold {
    // Plants a closed fold with its clip and body, watching the body's size.
    pub fn plant(scene: &mut Scene, parent: NodeId) -> Fold {
        let clip = scene.add(parent, Content::Group);
        let body = scene.add(clip, Content::Group);
        scene.set_style(clip, fold_style(Dim::Px(0.0), false));
        scene.set_clip(clip, Clip::Rounded(Corners::default()));
        scene.set_style(body, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
        scene.watch_size(body, true);
        scene.set(body, Property::Opacity, 0.0);
        Fold { clip, body, ..Fold::empty(body) }
    }

    // Returns a closed fold for a node that is not in a scene.
    pub fn empty(node: NodeId) -> Fold {
        Fold {
            clip: node,
            body: node,
            height: Driven::new(0.0),
            full: None,
            open: false,
            moving: false,
            collapse: COLLAPSE,
        }
    }

    // Tells whether the fold is open or opening.
    pub fn is_open(&self) -> bool {
        self.open
    }

    // Sets the springs and fades the fold opens and closes with.
    pub fn set_collapse(&mut self, collapse: Collapse) {
        self.collapse = collapse;
    }

    // Opens or shuts the fold at once, with no motion.
    pub fn set_now(&mut self, cx: &mut Cx, open: bool) {
        self.run(cx, false);
        self.open = open;
        self.height = Driven::new(if open { self.full.unwrap_or(0.0) } else { 0.0 });
        if let Some(scene) = cx.scene() {
            scene.set(self.body, Property::Opacity, if open { 1.0 } else { 0.0 });
            let style = if open { fold_style(Dim::Auto, true) } else { fold_style(Dim::Px(0.0), false) };
            scene.set_style(self.clip, style);
        }
    }

    // Starts opening or shutting the fold from where it is, doing nothing when already headed there.
    pub fn go(&mut self, cx: &mut Cx, open: bool) {
        if open == self.open {
            return;
        }
        let now = cx.now;
        if !self.moving {
            self.height = Driven::new(if self.open { self.full.unwrap_or(0.0) } else { 0.0 });
        }
        self.open = open;
        let (opacity, fade) = self.collapse.go(&mut self.height, open, self.full.unwrap_or(0.0), now);
        let at = self.height.at(now).max(0.0);
        if let Some(scene) = cx.scene() {
            scene.animate(self.body, &[(Property::Opacity, opacity)], fade);
            scene.set_style(self.clip, fold_style(Dim::Px(at), true));
        }
        self.run(cx, true);
    }

    // Follows the body's size and steps the fold each frame, returning whether it settled open or shut.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<bool> {
        match event {
            Event::Sized { node, rect } if *node == self.body => {
                self.full = Some(rect.h);
                if self.open && self.moving {
                    self.height.go(rect.h, Collapse::height(true), cx.now);
                }
                None
            }
            Event::Frame(now) if self.moving => self.step(cx, *now),
            _ => None,
        }
    }

    // Stops the fold's frame stepping.
    pub fn stop(&mut self, cx: &mut Cx) {
        self.run(cx, false);
    }

    // Sets the fold's height for this frame and returns whether it settled open or shut.
    fn step(&mut self, cx: &mut Cx, now: Instant) -> Option<bool> {
        let settled = self.height.settled(now) && (!self.open || self.full.is_some());
        let style = match (settled, self.open) {
            (true, true) => fold_style(Dim::Auto, true),
            (true, false) => fold_style(Dim::Px(0.0), false),
            _ => fold_style(Dim::Px(self.height.at(now).max(0.0)), true),
        };
        if let Some(scene) = cx.scene() {
            scene.set_style(self.clip, style);
        }
        if !settled {
            return None;
        }
        if !self.open {
            self.full = None;
        }
        self.run(cx, false);
        Some(self.open)
    }

    // Turns the frame pacer on or off for the fold, only when that changes.
    fn run(&mut self, cx: &mut Cx, on: bool) {
        if self.moving != on {
            self.moving = on;
            cx.frames(on);
        }
    }
}

// ------------ Pane ------------
// A pop-out's layer sits above dialogs, pinned to two window edges so it grows away from them.
// A dismissal while the window or Interface size changes takes it away at once, and none opens meanwhile.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shut {
    Now,
    Slide,
    Stay,
}

// Returns how a pane leaves when dismissed: at once, sliding back, or staying when already closing.
pub fn dismissal(closing: bool, at_once: bool) -> Shut {
    match (at_once, closing) {
        (true, _) => Shut::Now,
        (false, false) => Shut::Slide,
        (false, true) => Shut::Stay,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Across {
    Left(f32),
    Right(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Along {
    Top(f32),
    Bottom(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub x: Across,
    pub y: Along,
    pub width: f32,
}

// Returns the pane's absolute style pinned to its two edges at its width.
pub fn spot_style(spot: Spot) -> Style {
    let mut inset = Edges::all(Dim::Auto);
    match spot.x {
        Across::Left(at) => inset.left = Dim::Px(at),
        Across::Right(at) => inset.right = Dim::Px(at),
    }
    match spot.y {
        Along::Top(at) => inset.top = Dim::Px(at),
        Along::Bottom(at) => inset.bottom = Dim::Px(at),
    }
    let size = (Dim::Px(spot.width), Dim::Auto);
    Style { position: Position::Absolute, inset, size, direction: Direction::Column, ..Style::default() }
}

pub struct Pane {
    pub layer: LayerId,
    pub group: NodeId,
    pub glass: NodeId,
    pub inner: NodeId,
}

// Opens a pop-out layer with its glass at the given spot, or nothing while the size is changing.
pub fn open_pane(cx: &mut Cx, spot: Spot, look: GlassLook, anchor: Option<NodeId>) -> Option<Pane> {
    if rescaling(cx) {
        return None;
    }
    let scene = cx.scene()?;
    let dismiss = Dismiss { escape: true, outside: true, viewport: true };
    let (layer, group) = layer::open_layer(scene, Z_TOOLTIP, dismiss);
    scene.set_style(group, spot_style(spot));
    let glass = scene.add(group, Content::Glass(look));
    let inner = scene.add(glass, Content::Group);
    scene.set_style(glass, Style { direction: Direction::Column, padding: Edges::all(1.0), ..flow() });
    scene.set_input(glass, Input { hit: Hit::Box, ..Input::default() });
    scene.set_style(inner, Style { direction: Direction::Column, ..flow() });
    scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
    if let Some(anchor) = anchor {
        layer::hold_inside(scene, layer, anchor);
    }
    Some(Pane { layer, group, glass, inner })
}

// Returns where a menu opens under its button, flipping above when it would not fit below.
pub fn menu_spot(anchor: Rect, window: (f32, f32), width: f32, estimated: f32) -> Spot {
    let x = Across::Right(window.0 - (anchor.x + anchor.w));
    let bottom = anchor.y + anchor.h;
    let y = if bottom + estimated + FLIP_MARGIN > window.1 {
        Along::Bottom(window.1 - anchor.y + MENU_GAP)
    } else {
        Along::Top(bottom + MENU_GAP)
    };
    Spot { x, y, width }
}

// ------------ Drop Panel ------------
// The panel a pop-out opens in, on top of everything. It grows out of the edge facing its button and pours back in
// before it goes; its height moves, never its opacity, since fading a blurred pane snaps its blur at the end.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelRole {
    Menu,
    Dialog,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropProps {
    pub role: PanelRole,
    pub label: Option<String>,
    pub spot: Spot,
    pub anchor: Option<NodeId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelOut {
    Dismissed,
    Gone,
}

pub struct DropPanel {
    pub layer: LayerId,
    pub glass: NodeId,
    fold: Fold,
    closing: bool,
}

impl DropPanel {
    // Opens a drop panel at its spot with its role and starts growing it open.
    pub fn open(cx: &mut Cx, props: DropProps) -> Option<DropPanel> {
        let pane = open_pane(cx, props.spot, menu_panel(), props.anchor)?;
        let scene = cx.scene()?;
        let fold = Fold::plant(scene, pane.inner);
        let role = if props.role == PanelRole::Menu { Role::Menu } else { Role::Dialog };
        scene.set_access(pane.glass, Access::new(role, props.label.as_deref().unwrap_or_default()));
        let mut panel = DropPanel { layer: pane.layer, glass: pane.glass, fold, closing: false };
        panel.fold.go(cx, true);
        Some(panel)
    }

    // Returns the panel's body node to plant contents into.
    pub fn body(&self) -> NodeId {
        self.fold.body
    }

    // Tells whether the panel is closing.
    pub fn closing(&self) -> bool {
        self.closing
    }

    // Starts pouring the panel back, once only.
    pub fn close(&mut self, cx: &mut Cx) {
        if !self.closing {
            self.closing = true;
            self.fold.go(cx, false);
        }
    }

    // Returns Dismissed when the panel is asked to close, and Gone once it has poured back.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<PanelOut> {
        if let Event::Dismiss(layer) = event {
            if *layer != self.layer {
                return None;
            }
            return match dismissal(self.closing, rescaling(cx)) {
                Shut::Now => {
                    if let Some(scene) = cx.scene() {
                        scene.set(self.glass, Property::Opacity, 0.0);
                        scene.set_input(self.glass, Input { hit: Hit::None, ..Input::default() });
                    }
                    (!self.closing).then_some(PanelOut::Dismissed)
                }
                Shut::Slide => Some(PanelOut::Dismissed),
                Shut::Stay => None,
            };
        }
        if self.fold.event(cx, event) != Some(false) {
            return None;
        }
        if let Some(scene) = cx.scene() {
            layer::close_layer(scene, self.layer);
        }
        Some(PanelOut::Gone)
    }

    // Stops the panel's motion and closes its layer at once.
    pub fn remove(mut self, cx: &mut Cx) {
        self.fold.stop(cx);
        if let Some(scene) = cx.scene() {
            layer::close_layer(scene, self.layer);
        }
    }
}

// ------------ Menu Rows ------------
// A row of a menu or of a Home list: an optional icon tile, then its label, truncated. The highlight and the tile
// brighten on hover. In a pop-out menu a row is an item the arrow keys move between; in a list it is a Tab stop.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuItem {
    pub label: String,
    pub icon: Option<Icon>,
    pub danger: bool,
    pub disabled: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowIn {
    Menu,
    List,
}

struct Tile {
    node: NodeId,
    fill: NodeId,
    icon: NodeId,
    look: TileLook,
}

pub struct MenuRow {
    pub node: NodeId,
    highlight: NodeId,
    tile: Option<Tile>,
    text: NodeId,
    within: RowIn,
    item: MenuItem,
    hovered: bool,
}

impl MenuRow {
    // Plants a menu or list row with its label and highlight.
    pub fn plant(cx: &mut Cx, parent: NodeId, item: MenuItem, within: RowIn) -> MenuRow {
        let Some(scene) = cx.scene() else {
            return MenuRow { node: parent, highlight: parent, tile: None, text: parent, within, item, hovered: false };
        };
        let node = scene.add(parent, plain_box());
        let text = scene.add(node, plain_text());
        let highlight = plant_highlight(scene, node, Edges { top: 1.0, right: 4.0, bottom: 1.0, left: 4.0 });
        let mut row = MenuRow { node, highlight, tile: None, text, within, item: MenuItem::default(), hovered: false };
        row.dress(scene, item);
        row
    }

    // Dresses the row again when its item changed.
    pub fn set(&mut self, cx: &mut Cx, item: MenuItem) {
        if item == self.item {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, item);
        }
    }

    // Tells whether the row can be picked.
    pub fn enabled(&self) -> bool {
        !self.item.disabled
    }

    // Follows hover on the row and reports a press while it is enabled.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if let Event::Hover { node, on } = event {
            if *node == self.node && !self.item.disabled {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
            return None;
        }
        (!self.item.disabled && activated(cx, self.node, event)).then_some(())
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the row's label, role, focus kind and icon tile for its item.
    fn dress(&mut self, scene: &mut Scene, item: MenuItem) {
        let look = menu_row(item.danger);
        let style = Style {
            direction: Direction::Row,
            align: Align::Center,
            gap: (look.gap, 0.0),
            padding: look.padding,
            shrink: 0.0,
            ..flow()
        };
        let (role, focus) = match self.within {
            RowIn::Menu => (Role::MenuItem, Focus::Item),
            RowIn::List => (Role::Button, Focus::Stop),
        };
        scene.set_style(self.node, style);
        scene.set_input(self.node, pressable(focus, item.disabled));
        scene.set_access(self.node, Access::new(role, &item.label));
        let mut text = label(&item.label, theme::sans(look.size, 400), look.ink);
        text.trim = Trim::Ellipsis;
        scene.set_content(self.text, Content::Text(text));
        let grow = Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() };
        scene.set_style(self.text, grow);
        let tiled = item.icon.map(|icon| (icon, item.danger));
        if self.item.icon.map(|icon| (icon, self.item.danger)) != tiled {
            if let Some(tile) = self.tile.take() {
                scene.remove(tile.node);
            }
            self.tile = tiled.map(|(icon, danger)| plant_tile(scene, self.node, icon, menu_icon(danger)));
        }
        if item.disabled {
            self.hovered = false;
        }
        self.item = item;
        self.shade(scene);
    }

    // Fades the highlight and the tile's fill and icon for the hover state.
    fn shade(&self, scene: &mut Scene) {
        light(scene, self.highlight, self.hovered);
        if let Some(tile) = &self.tile {
            let fade = motion::css(HOVER_MS);
            scene.animate(tile.fill, &[(Property::Opacity, tile.look.fill.opacity(self.hovered))], fade);
            scene.animate(tile.icon, &[(Property::Opacity, tile.look.ink.opacity(self.hovered))], fade);
        }
    }
}

// Adds the row's icon tile after the highlight, with its fill and icon at resting opacity.
fn plant_tile(scene: &mut Scene, row: NodeId, icon: Icon, look: TileLook) -> Tile {
    let node = scene.insert(row, 1, Content::Group);
    let middle = Align::Center;
    let side = (Dim::Px(look.side), Dim::Px(look.side));
    scene.set_style(node, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
    let fill = scene.add(node, Content::Box(plate(look.fill.drawn(true), None, look.radius)));
    let inset = Edges::all(Dim::Px(0.0));
    scene.set_style(fill, Style { position: Position::Absolute, inset, ..Style::default() });
    scene.set(fill, Property::Opacity, look.fill.opacity(false));
    let icon = plant_icon(scene, node, icon, look.ink.drawn(true));
    scene.set(icon, Property::Opacity, look.ink.opacity(false));
    Tile { node, fill, icon, look }
}

// ------------ Menu ------------
// A small menu under its button, right edges aligned, flipping above when there is no room below.
// Picking, Tab, Escape or focus leaving closes it and gives the focus back to its button.

#[derive(Clone, Debug, PartialEq)]
pub struct MenuProps {
    pub anchor: NodeId,
    pub width: f32,
    pub estimated_height: f32,
    pub items: Vec<MenuItem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuOut {
    Picked(usize),
    Closed,
    Gone,
}

pub struct PopoverMenu {
    panel: DropPanel,
    list: NodeId,
    rows: Vec<MenuRow>,
    props: MenuProps,
}

impl PopoverMenu {
    // Opens the menu under its anchor, plants its rows and focuses the first enabled one.
    pub fn open(cx: &mut Cx, props: MenuProps) -> Option<PopoverMenu> {
        let client = window::client(cx.ui, cx.window);
        let anchor = cx.scene()?.exact_bounds(props.anchor)?;
        let spot = menu_spot(anchor, (client.w, client.h), props.width, props.estimated_height);
        let drop = DropProps { role: PanelRole::Menu, label: None, spot, anchor: Some(props.anchor) };
        let panel = DropPanel::open(cx, drop)?;
        let scene = cx.scene()?;
        let list = scene.add(panel.body(), Content::Group);
        let padding = Edges { top: 6.0, right: 0.0, bottom: 6.0, left: 0.0 };
        scene.set_style(list, Style { direction: Direction::Column, padding, ..flow() });
        let mut menu = PopoverMenu { panel, list, rows: Vec::new(), props: props.clone() };
        menu.fill(cx, props.items);
        let first = menu.rows.iter().find(|row| row.enabled()).map(|row| row.node);
        if let Some(first) = first {
            refocus(cx, first);
        }
        Some(menu)
    }

    // Takes new items, planting the rows again when their count changed.
    pub fn set(&mut self, cx: &mut Cx, props: MenuProps) {
        if props == self.props {
            return;
        }
        if props.items.len() != self.rows.len() {
            for row in self.rows.drain(..) {
                row.remove(cx);
            }
        }
        self.fill(cx, props.items.clone());
        self.props = props;
    }

    // Starts closing the menu.
    pub fn close(&mut self, cx: &mut Cx) {
        self.panel.close(cx);
    }

    // Handles focus leaving, arrow keys, picks and dismissal, returning what happened to the menu.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<MenuOut> {
        if let Event::Focus { node: Some(node), .. } = event {
            if !self.panel.closing() && *node != self.props.anchor && !self.holds(*node) {
                self.shut(cx, true);
                return Some(MenuOut::Closed);
            }
        }
        if let Event::Key(key) = event {
            if key.down && self.arrow(cx, key.vk) {
                return None;
            }
        }
        let picked = (0..self.rows.len()).find(|at| self.rows[*at].event(cx, event).is_some());
        if let Some(at) = picked.filter(|_| !self.panel.closing()) {
            self.shut(cx, true);
            return Some(MenuOut::Picked(at));
        }
        match self.panel.event(cx, event)? {
            PanelOut::Dismissed => {
                let inside = cx.scene().and_then(|scene| focus::focused(scene)).is_some_and(|node| self.holds(node));
                self.shut(cx, inside);
                Some(MenuOut::Closed)
            }
            PanelOut::Gone => Some(MenuOut::Gone),
        }
    }

    // Removes the menu at once.
    pub fn remove(self, cx: &mut Cx) {
        self.panel.remove(cx);
    }

    // Updates existing rows with the items and plants rows for any new ones.
    fn fill(&mut self, cx: &mut Cx, items: Vec<MenuItem>) {
        for (at, item) in items.into_iter().enumerate() {
            match self.rows.get_mut(at) {
                Some(row) => row.set(cx, item),
                None => {
                    let row = MenuRow::plant(cx, self.list, item, RowIn::Menu);
                    self.rows.push(row);
                }
            }
        }
    }

    // Moves the focus among enabled rows for an arrow, Home or End key, telling whether it was one.
    fn arrow(&mut self, cx: &mut Cx, vk: u16) -> bool {
        let key = match vk {
            VK_DOWN => MenuKey::Down,
            VK_UP => MenuKey::Up,
            VK_HOME => MenuKey::Home,
            VK_END => MenuKey::End,
            _ => return false,
        };
        let Some(scene) = cx.scene() else {
            return false;
        };
        let Some(focused) = focus::focused(scene).filter(|node| self.holds(*node)) else {
            return false;
        };
        let items: Vec<NodeId> = self.rows.iter().filter(|row| row.enabled()).map(|row| row.node).collect();
        let current = items.iter().position(|node| *node == focused);
        if let Some(target) = menu_target(key, current, items.len()) {
            focus::focus(scene, Some(items[target]), true);
        }
        true
    }

    // Tells whether the node is part of the menu.
    fn holds(&self, node: NodeId) -> bool {
        node == self.panel.glass || node == self.list || self.rows.iter().any(|row| row.node == node)
    }

    // Closes the menu, giving the focus back to its button when asked.
    fn shut(&mut self, cx: &mut Cx, give_back: bool) {
        self.panel.close(cx);
        if give_back {
            refocus(cx, self.props.anchor);
        }
    }
}

// ------------ Arrow Keys ------------
// Where Down, Up, Home and End move the focus among a menu's enabled items: the arrows wrap, and with none of them
// focused Down goes to the first and Up to the last. The items are not a focus group, so Tab leaves the menu.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuKey {
    Down,
    Up,
    Home,
    End,
}

// Returns the item the key moves to, wrapping, and starting from the ends with nothing focused.
pub fn menu_target(key: MenuKey, current: Option<usize>, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let current = current.filter(|at| *at < count);
    Some(match (key, current) {
        (MenuKey::Home, _) => 0,
        (MenuKey::End, _) => count - 1,
        (MenuKey::Down, None) => 0,
        (MenuKey::Down, Some(at)) => (at + 1) % count,
        (MenuKey::Up, None) => count - 1,
        (MenuKey::Up, Some(at)) => (at + count - 1) % count,
    })
}

// ------------ Tests ------------
// The menu's flip and edges, the pane's insets and dismissal, the arrow rule, and the row and tile looks of
// PopoverMenu.tsx.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::theme::{hairline, GLASS_BORDER};

    fn rect(x: f32, y: f32, w: f32, h: f32) -> Rect {
        Rect { x, y, w, h }
    }

    #[test]
    fn the_menu_opens_under_its_button_and_flips_above_when_it_would_not_fit() {
        let button = rect(600.0, 100.0, 32.0, 32.0);
        let below = menu_spot(button, (1000.0, 700.0), 220.0, 138.0);
        assert_eq!(below, Spot { x: Across::Right(368.0), y: Along::Top(138.0), width: 220.0 });
        let low = rect(600.0, 600.0, 32.0, 32.0);
        let above = menu_spot(low, (1000.0, 700.0), 220.0, 138.0);
        assert_eq!(above.y, Along::Bottom(106.0));
        let edge = rect(600.0, 550.0, 32.0, 32.0);
        assert_eq!(menu_spot(edge, (1000.0, 728.0), 220.0, 138.0).y, Along::Top(588.0));
        assert_eq!(menu_spot(edge, (1000.0, 727.0), 220.0, 138.0).y, Along::Bottom(183.0));
    }

    #[test]
    fn a_pane_pins_the_edges_it_grows_away_from() {
        let style = spot_style(Spot { x: Across::Right(20.0), y: Along::Bottom(30.0), width: 256.0 });
        assert_eq!((style.inset.right, style.inset.bottom), (Dim::Px(20.0), Dim::Px(30.0)));
        assert_eq!((style.inset.left, style.inset.top), (Dim::Auto, Dim::Auto));
        assert_eq!(
            (style.position, style.size, style.direction),
            (Position::Absolute, (Dim::Px(256.0), Dim::Auto), Direction::Column)
        );
        let style = spot_style(Spot { x: Across::Left(8.0), y: Along::Top(40.0), width: 100.0 });
        assert_eq!((style.inset.left, style.inset.top, style.inset.right), (Dim::Px(8.0), Dim::Px(40.0), Dim::Auto));
    }

    #[test]
    fn a_pane_goes_at_once_when_the_window_box_moves_even_while_it_pours_back() {
        assert_eq!(dismissal(false, true), Shut::Now);
        assert_eq!(dismissal(true, true), Shut::Now);
        assert_eq!(dismissal(false, false), Shut::Slide);
        assert_eq!(dismissal(true, false), Shut::Stay);
    }

    #[test]
    fn the_arrows_wrap_and_start_from_the_ends_when_nothing_is_focused() {
        assert_eq!(menu_target(MenuKey::Down, Some(2), 3), Some(0));
        assert_eq!(menu_target(MenuKey::Up, Some(0), 3), Some(2));
        assert_eq!(menu_target(MenuKey::Down, Some(0), 3), Some(1));
        assert_eq!(menu_target(MenuKey::Down, None, 3), Some(0));
        assert_eq!(menu_target(MenuKey::Up, None, 3), Some(2));
        assert_eq!(menu_target(MenuKey::Home, Some(2), 3), Some(0));
        assert_eq!(menu_target(MenuKey::End, None, 3), Some(2));
        assert_eq!(menu_target(MenuKey::Up, Some(9), 3), Some(2));
        assert_eq!(menu_target(MenuKey::Down, None, 0), None);
    }

    #[test]
    fn rows_and_tiles_follow_menu_row_and_menu_icon() {
        let row = menu_row(false);
        assert_eq!((row.ink, row.gap, row.size), (white(0.85), 10.0, 13.0));
        assert_eq!((row.padding.left, row.padding.top), (12.0, 7.0));
        assert_eq!(menu_row(true).ink, RED_300);
        let tile = menu_icon(false);
        assert_eq!((tile.side, tile.radius, tile.fill.rest, tile.fill.hover), (28.0, 8.0, white(0.06), white(0.09)));
        assert_eq!((tile.ink.rest, tile.ink.hover), (white(0.65), white(0.9)));
        let danger = menu_icon(true);
        assert_eq!((danger.fill.rest, danger.ink.rest), (Color { a: 0.12, ..RED_500 }, Color { a: 0.9, ..RED_300 }));
        assert_eq!(danger.fill.opacity(true), 1.0);
    }

    #[test]
    fn a_panel_is_the_rounded_menu_glass_with_the_large_shadow() {
        let surface = menu_surface();
        assert_eq!((surface.radius, surface.blur, surface.shadows.len()), (Corners::all(9.0), 20.0, 0));
        assert_eq!(surface.border, Some(hairline(GLASS_BORDER)));
        assert_eq!(menu_panel().shadows, vec![SHADOW_2XL]);
        assert_eq!(menu_panel().blur, 20.0);
        assert_eq!(fold_style(Dim::Px(0.0), false).display, Display::None);
        assert_eq!(fold_style(Dim::Auto, true).size, (Dim::Auto, Dim::Auto));
    }
}
