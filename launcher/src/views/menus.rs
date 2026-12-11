// ------------ Menus ------------
// Everything that pops out: the shared pop-out look and panel, the pop-out menu and its rows, the tooltip, the
// select dropdown, the Home screen's expand-up button and the colour picker.

use std::time::{Duration, Instant};

use peebify_ui::event::{Access, Action, Cursor, Event, Focus, Hit, Input, Key, LayerId, Phase, Role, States, Value};
use peebify_ui::field::{self, FieldLook, INPUT};
use peebify_ui::glass::GlassLook;
use peebify_ui::layer::{self, Dismiss, Place};
use peebify_ui::layout::on_pixels;
use peebify_ui::look::{
    Align, Border, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow,
    Sides, Style,
};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{self, Axis, Bar, ScrollLook};
use peebify_ui::spring::{Driven, Motion};
use peebify_ui::stage::Stage;
use peebify_ui::text::{Font, TextLook};
use peebify_ui::window::{self, WindowId};
use peebify_ui::{focus, input, Color, Rect};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits, GetPixel, ReleaseDC,
    SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLR_INVALID, DIB_RGB_COLORS, SRCCOPY,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::views::app::Cx;
use crate::views::assets::{
    self, rescaling, Collapse, CHECK, CHEVRON_DOWN, CHEVRON_UP, COLLAPSE, EASE, HOVER_MS, PIPETTE, SPRING_THUMB,
    TOOLTIP_BUD, UNDO_2,
};
use crate::views::text::{self, Arg};
use crate::views::widgets::{
    activated, flow, glyph, ink_to, label, lit, name_of, pad, plain_box, plain_text, plant_icon, plate, pressable, Icon,
    Ink,
};
use crate::views::{
    black, hairline, white, Recipe, ON_ACCENT, RADIUS_KEY, RADIUS_SMALL, RADIUS_TILE, RADIUS_UI, RED_300, RED_500,
    SHADOW_2XL, SHADOW_LG, TOOLTIP, Z_PANEL, Z_TOOLTIP,
};

// ------------ Pop-Outs ------------
// Everything that pops out: the shared pop-out look and panel, the pop-out menu and its rows, the tooltip, the
// select dropdown, and the Home screen's expand-up button.

// ------------ Popover Menu ------------
// The look every pop-out in the launcher shares, the collapse they grow by, the panel they open in, a pop-out menu
// with its keyboard handling, and the menu rows and icon tiles the Home page's lists use too.

pub const MENU_GAP: f32 = 6.0;
const FLIP_MARGIN: f32 = 8.0;

// ------------ Menu Look ------------
// Every dropdown and pop-out is the Home page's Quick settings glass, rounded; a panel adds the large shadow. Rows
// get a soft highlight behind them and an icon tile, red for a dangerous one.

// Returns the rounded Quick settings glass every pop-out uses.
pub fn menu_surface() -> GlassLook {
    GlassLook { radius: Corners::all(RADIUS_UI), ..super::glass(Recipe::Panel) }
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
    scene.animate(highlight, &[(Property::Opacity, if on { 1.0 } else { 0.0 })], assets::css_curve(EASE, HOVER_MS));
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
// A closed body is hidden, so nothing inside it takes Tab. Opening upwards, the body stays still on the bottom edge.

pub struct Fold {
    pub clip: NodeId,
    pub body: NodeId,
    height: Driven,
    full: Option<f32>,
    open: bool,
    moving: bool,
    collapse: Collapse,
    upwards: bool,
}

// Returns the fold's style at the given height, hidden when not shown, its body kept on the bottom edge if upwards.
fn fold_style(height: Dim, shown: bool, upwards: bool) -> Style {
    let display = if shown { Display::Flex } else { Display::None };
    let justify = if upwards { Align::End } else { Align::Start };
    Style { display, direction: Direction::Column, justify, size: (Dim::Auto, height), shrink: 0.0, ..flow() }
}

impl Fold {
    // Plants a closed fold with its clip and body, watching the body's size.
    pub fn plant(scene: &mut Scene, parent: NodeId) -> Fold {
        let clip = scene.add(parent, Content::Group);
        let body = scene.add(clip, Content::Group);
        scene.set_style(clip, fold_style(Dim::Px(0.0), false, false));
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
            upwards: false,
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

    // Makes the fold open upwards, its body staying on the bottom edge while the top edge moves.
    pub fn set_upwards(&mut self, upwards: bool) {
        self.upwards = upwards;
    }

    // Opens or shuts the fold at once, with no motion.
    pub fn set_now(&mut self, cx: &mut Cx, open: bool) {
        self.run(cx, false);
        self.open = open;
        self.height = Driven::new(if open { self.full.unwrap_or(0.0) } else { 0.0 });
        if let Some(scene) = cx.scene() {
            scene.set(self.body, Property::Opacity, if open { 1.0 } else { 0.0 });
            let height = if open { Dim::Auto } else { Dim::Px(0.0) };
            scene.set_style(self.clip, fold_style(height, open, self.upwards));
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
            scene.set_style(self.clip, fold_style(Dim::Px(at), true, self.upwards));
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
            (true, true) => fold_style(Dim::Auto, true, self.upwards),
            (true, false) => fold_style(Dim::Px(0.0), false, self.upwards),
            _ => fold_style(Dim::Px(self.height.at(now).max(0.0)), true, self.upwards),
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
        let mut fold = Fold::plant(scene, pane.inner);
        fold.set_upwards(matches!(props.spot.y, Along::Bottom(_)));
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
        let mut text = label(&item.label, super::sans(look.size, 400), look.ink);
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
            let fade = assets::css(HOVER_MS);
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

// ------------ Tooltip ------------
// The launcher's own hover text. Hint gives anything a tooltip, IconButton is a button with one, and the portal draws
// it in a layer above everything else, kept inside the window. It shows on hover and on keyboard focus, one at a time.

const GAP: f32 = 12.0;
const EDGE: f32 = 8.0;
pub const WRAPPED: f32 = 360.0;
pub const NARROW: f32 = 280.0;
const BUD: f32 = 0.6;

// ------------ Placement ------------
// The bubble goes beside or under the anchor and stays on that side, kept 8 px inside the window, or at the pointer.
// It is placed on the physical pixel grid from its own measured size, and buds from the side facing the anchor.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Placement {
    Right,
    Left,
    #[default]
    Bottom,
    Cursor,
}

// Returns the layer placement for a tooltip placement, with the usual gap from the anchor.
fn place_of(placement: Placement) -> Place {
    match placement {
        Placement::Right => Place::Right(GAP),
        Placement::Left => Place::Left(GAP),
        Placement::Bottom => Place::Below(GAP),
        Placement::Cursor => Place::Cursor,
    }
}

// Places the bubble beside or under the anchor, kept inside the window without flipping sides.
fn fixed(anchor: Rect, size: (f32, f32), window: (f32, f32), placement: Placement) -> Rect {
    let (w, h) = size;
    let middle = (anchor.x + anchor.w / 2.0, anchor.y + anchor.h / 2.0);
    let (x, y) = match placement {
        Placement::Right => (anchor.x + anchor.w + GAP, middle.1 - h / 2.0),
        Placement::Left => (anchor.x - GAP - w, middle.1 - h / 2.0),
        Placement::Bottom | Placement::Cursor => (middle.0 - w / 2.0, anchor.y + anchor.h + GAP),
    };
    let kept = |at: f32, length: f32, limit: f32| at.max(EDGE).min(limit - EDGE - length);
    Rect { x: kept(x, w, window.0), y: kept(y, h, window.1), w, h }
}

// Returns the corner or edge the bubble grows from for where it was placed.
fn origin_of(place: Place) -> (f32, f32) {
    match place {
        Place::Right(_) => (0.0, 0.5),
        Place::Left(_) => (1.0, 0.5),
        Place::Below(_) => (0.5, 0.0),
        Place::Above(_) => (0.5, 1.0),
        Place::Cursor => (0.0, 0.0),
    }
}

// Returns a small box around the pointer for the cursor placement to sit beside.
fn around(point: (f32, f32)) -> Rect {
    Rect { x: point.0 - GAP, y: point.1 - GAP, w: 2.0 * GAP, h: 2.0 * GAP }
}

// Tells whether a point lies inside the box, edges included.
fn contains(rect: Rect, (x, y): (f32, f32)) -> bool {
    x >= rect.x && x <= rect.x + rect.w && y >= rect.y && y <= rect.y + rect.h
}

// Returns the bubble's nearly opaque look with its hairline, corners and shadow.
pub(crate) fn bubble_look() -> BoxLook {
    let border = Some(hairline(white(0.1)));
    BoxLook { fill: Fill::Solid(TOOLTIP), border, radius: Corners::all(RADIUS_KEY), shadows: SHADOW_LG.to_vec() }
}

// Returns the bubble's absolute style at the given position with its padding.
pub(crate) fn bubble_style(x: f32, y: f32) -> Style {
    let inset = Edges { top: Dim::Px(y), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Px(x) };
    Style { position: Position::Absolute, inset, padding: pad(11.0, 7.0), ..Style::default() }
}

// ------------ Tooltip Portal ------------
// The bubble opens hidden in its own layer that never takes the pointer, then is measured, placed and budded in.
// Only one is open at a time across all windows, and none opens while the Interface size changes.

#[derive(Clone, Debug, PartialEq)]
pub struct PortalProps {
    pub tip: String,
    pub placement: Placement,
    pub wrap: Option<f32>,
    pub anchor: Rect,
}

#[derive(Default)]
struct Claim {
    open: Option<(WindowId, LayerId)>,
}

pub struct TooltipPortal {
    window: WindowId,
    layer: LayerId,
    group: NodeId,
    bubble: NodeId,
    text: NodeId,
    props: PortalProps,
    size: Option<(f32, f32)>,
    budded: bool,
}

impl TooltipPortal {
    // Opens a hidden tooltip layer, closing any other open tooltip first, or nothing while rescaling.
    pub fn open(cx: &mut Cx, props: PortalProps) -> Option<TooltipPortal> {
        if let Some((window, layer)) = cx.ui.slot::<Claim>().open.take() {
            if let Some(scene) = Stage::of(cx.ui).scene(window) {
                layer::close_layer(scene, layer);
            }
        }
        if rescaling(cx) {
            return None;
        }
        let (window, client) = (cx.window, window::client(cx.ui, cx.window));
        let scene = cx.scene()?;
        let (layer, group) = layer::open_layer(scene, Z_TOOLTIP, Dismiss { viewport: true, ..Dismiss::default() });
        scene.set_rect(group, client);
        scene.set_input(group, Input { hit: Hit::None, ..Input::default() });
        let bubble = scene.add(group, Content::Box(bubble_look()));
        let text = scene.add(bubble, plain_text());
        scene.set_style(bubble, bubble_style(0.0, 0.0));
        scene.set_style(text, flow());
        scene.set(bubble, Property::Opacity, 0.0);
        scene.watch_size(bubble, true);
        let portal = TooltipPortal { window, layer, group, bubble, text, props, size: None, budded: false };
        portal.write(scene);
        cx.ui.slot::<Claim>().open = Some((window, layer));
        Some(portal)
    }

    // Applies new props, rewriting the text only when the words or wrap changed, and places it again.
    pub fn set(&mut self, cx: &mut Cx, props: PortalProps) {
        if props == self.props {
            return;
        }
        let worded = props.tip != self.props.tip || props.wrap != self.props.wrap;
        self.props = props;
        if let (true, Some(scene)) = (worded, cx.scene()) {
            self.write(scene);
        }
        self.place(cx);
    }

    // Takes the bubble's measured size and places it, telling whether the event was its own.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Event::Sized { node, rect } = event else {
            return false;
        };
        if *node != self.bubble {
            return false;
        }
        if self.size != Some((rect.w, rect.h)) {
            self.size = Some((rect.w, rect.h));
            self.place(cx);
        }
        true
    }

    // Tells whether this tooltip is still the one open, rather than closed by another.
    pub fn alive(&self, cx: &mut Cx) -> bool {
        cx.ui.slot::<Claim>().open == Some((self.window, self.layer))
    }

    // Closes the tooltip's layer and releases its claim as the open tooltip.
    pub fn remove(self, cx: &mut Cx) {
        let claim = &mut cx.ui.slot::<Claim>().open;
        if *claim == Some((self.window, self.layer)) {
            *claim = None;
        }
        if let Some(scene) = Stage::of(cx.ui).scene(self.window) {
            layer::close_layer(scene, self.layer);
        }
    }

    // Writes the tip text and its screen reader reading into the bubble.
    fn write(&self, scene: &mut Scene) {
        let mut look = label(&self.props.tip, super::sans(12.0, 500), white(1.0));
        look.wrap = self.props.wrap;
        scene.set_content(self.text, Content::Text(look));
        scene.set_access(self.bubble, Access::new(Role::Tooltip, &self.props.tip));
    }

    // Places the measured bubble on the pixel grid and buds it in the first time.
    fn place(&mut self, cx: &mut Cx) {
        let Some(size) = self.size else {
            return;
        };
        let client = window::client(cx.ui, cx.window);
        let given = self.props.anchor;
        let anchor = match self.props.placement {
            Placement::Cursor => {
                let middle = (given.x + given.w / 2.0, given.y + given.h / 2.0);
                around(input::pointer(cx.ui, cx.window).unwrap_or(middle))
            }
            _ => given,
        };
        let window = (client.w, client.h);
        let (rect, placed) = match self.props.placement {
            Placement::Cursor => layer::anchor(anchor, size, window, Place::Cursor, EDGE),
            placement => (fixed(anchor, size, window, placement), place_of(placement)),
        };
        let scale = window::scale(cx.ui, cx.window);
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_rect(self.group, client);
        scene.set_style(self.bubble, bubble_style(on_pixels(rect.x, scale), on_pixels(rect.y, scale)));
        if self.budded {
            return;
        }
        self.budded = true;
        scene.set_origin(self.bubble, origin_of(placed));
        scene.set(self.bubble, Property::Scale, BUD);
        let bud = assets::css_curve(TOOLTIP_BUD.curve, TOOLTIP_BUD.ms);
        scene.animate(self.bubble, &[(Property::Opacity, 1.0), (Property::Scale, 1.0)], bud);
    }
}

// ------------ Showing A Tip ------------
// Shared by Hint and IconButton: the tip shows on hover or keyboard focus and hides on leave, press or blur.
// After a scroll or resize it follows the anchor, unless shown by hover and the pointer has left it.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HintProps {
    pub tip: Option<String>,
    pub placement: Placement,
    pub wrap: Option<f32>,
}

struct Shown {
    portal: TooltipPortal,
    by_focus: bool,
}

struct Tip {
    anchor: NodeId,
    focus: NodeId,
    props: HintProps,
    shown: Option<Shown>,
    focused: bool,
}

impl Tip {
    // Returns a hidden tip for the anchor, focused through the anchor itself.
    fn new(anchor: NodeId, props: HintProps) -> Tip {
        Tip { anchor, focus: anchor, props, shown: None, focused: false }
    }

    // Forgets the shown tooltip once another one has closed it.
    fn prune(&mut self, cx: &mut Cx) {
        if self.shown.as_ref().is_some_and(|shown| !shown.portal.alive(cx)) {
            self.shown = None;
        }
    }

    // Shows or hides the tip on hover, press, focus and dismiss, telling whether the event was its own.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.prune(cx);
        match event {
            Event::Hover { node, on } if *node == self.anchor => {
                if *on {
                    self.show(cx, false);
                } else {
                    self.hide(cx);
                }
                true
            }
            Event::Press { node, on: true } if *node == self.anchor => {
                self.hide(cx);
                true
            }
            Event::Focus { node, keyboard } => {
                let ours = *node == Some(self.focus);
                if ours && *keyboard {
                    self.show(cx, true);
                } else if self.focused && !ours {
                    self.hide(cx);
                }
                self.focused = ours;
                false
            }
            Event::Dismiss(layer) if self.shown.as_ref().is_some_and(|shown| shown.portal.layer == *layer) => {
                if rescaling(cx) {
                    self.hide(cx);
                } else {
                    self.follow(cx);
                }
                true
            }
            _ => self.shown.as_mut().is_some_and(|shown| shown.portal.event(cx, event)),
        }
    }

    // Applies new props, refreshing the tip at once when it is showing.
    fn set(&mut self, cx: &mut Cx, props: HintProps) {
        if props == self.props {
            return;
        }
        self.props = props;
        if let Some(by_focus) = self.shown.as_ref().map(|shown| shown.by_focus) {
            self.show(cx, by_focus);
        }
    }

    // Shows the tip at the anchor, or hides it when there is no text to show.
    fn show(&mut self, cx: &mut Cx, by_focus: bool) {
        let Some(tip) = self.props.tip.clone().filter(|tip| !tip.is_empty()) else {
            return self.hide(cx);
        };
        let Some(anchor) = cx.scene().and_then(|scene| scene.exact_bounds(self.anchor)) else {
            return;
        };
        let props = PortalProps { tip, placement: self.props.placement, wrap: self.props.wrap, anchor };
        self.prune(cx);
        match self.shown.as_mut() {
            Some(shown) => {
                shown.by_focus = by_focus;
                shown.portal.set(cx, props);
            }
            None => self.shown = TooltipPortal::open(cx, props).map(|portal| Shown { portal, by_focus }),
        }
    }

    // Closes the tip when it is showing.
    fn hide(&mut self, cx: &mut Cx) {
        if let Some(shown) = self.shown.take() {
            shown.portal.remove(cx);
        }
    }

    // Moves the tip to where the anchor now is, hiding it when shown by hover and the pointer has left.
    fn follow(&mut self, cx: &mut Cx) {
        let Some(anchor) = cx.scene().and_then(|scene| scene.exact_bounds(self.anchor)) else {
            return self.hide(cx);
        };
        let over = input::pointer(cx.ui, cx.window).is_some_and(|point| contains(anchor, point));
        let Some(shown) = self.shown.as_mut() else {
            return;
        };
        if !shown.by_focus && !over {
            return self.hide(cx);
        }
        let props = PortalProps { anchor, ..shown.portal.props.clone() };
        shown.portal.set(cx, props);
    }
}

// ------------ Hint ------------
// Wraps anything in an inline box that takes the pointer and shows a tooltip, below it unless asked otherwise.
// A Hint whose content holds the focus names that node, so keyboard focus there shows the tip too.

pub struct Hint {
    pub node: NodeId,
    tip: Tip,
}

impl Hint {
    // Plants the inline box that shows the tip while the pointer is over it.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: HintProps) -> Hint {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { align: Align::Center, ..flow() });
                scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
                node
            }
            None => parent,
        };
        Hint { node, tip: Tip::new(node, props) }
    }

    // Names the node whose keyboard focus also shows the tip.
    pub fn focus_with(&mut self, node: NodeId) {
        self.tip.focus = node;
    }

    // Applies new tip props.
    pub fn set(&mut self, cx: &mut Cx, props: HintProps) {
        self.tip.set(cx, props);
    }

    // Handles an event for the tip and tells whether it was its own.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.tip.event(cx, event)
    }

    // Shows the tip again when the pointer is still over the hint, after a click that changed the page.
    pub fn rehover(&mut self, cx: &mut Cx) {
        let over = cx.scene().and_then(|scene| scene.exact_bounds(self.tip.anchor));
        if over.zip(input::pointer(cx.ui, cx.window)).is_some_and(|(rect, at)| contains(rect, at)) {
            self.tip.show(cx, false);
        }
    }

    // Hides the tip and removes the icon button from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.tip.hide(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ One Line ------------
// One line of text that ends in an ellipsis when it runs out of room, whose whole words show as a tip only while
// they are cut. The tip can follow another node instead, such as the pressable row the line sits in.

// Returns a one-line text look that ends in an ellipsis when it does not fit.
pub fn one_line(text: &str, font: Font, color: Color) -> TextLook {
    TextLook { trim: Trim::Ellipsis, wrap: None, ..label(text, font, color) }
}

// Tells whether a one-line text node is drawn narrower than its words need, so the ellipsis cuts them.
pub fn is_cut(cx: &mut Cx, node: NodeId, look: &TextLook) -> bool {
    let Some(shown) = cx.scene().and_then(|scene| scene.exact_bounds(node)) else {
        return false;
    };
    let whole = TextLook { trim: Trim::None, wrap: None, ..look.clone() };
    Stage::of(cx.ui).measure(&whole, 1.0).width > shown.w + 0.5
}

pub struct OneLine {
    pub node: NodeId,
    look: TextLook,
    tip: Tip,
}

impl OneLine {
    // Plants the line, which takes the pointer itself so its tip can show.
    pub fn plant(cx: &mut Cx, parent: NodeId, look: TextLook) -> OneLine {
        let Some(scene) = cx.scene() else {
            return OneLine { node: parent, look, tip: Tip::new(parent, HintProps::default()) };
        };
        let node = scene.add(parent, Content::Text(look.clone()));
        scene.set_style(node, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        OneLine { node, look, tip: Tip::new(node, HintProps::default()) }
    }

    // Shows the tip while the pointer is over another node, letting clicks on the line reach that node.
    pub fn tip_over(&mut self, cx: &mut Cx, anchor: NodeId) {
        if let Some(scene) = cx.scene() {
            scene.set_input(self.node, Input { hit: Hit::None, ..Input::default() });
        }
        (self.tip.anchor, self.tip.focus) = (anchor, anchor);
    }

    // Draws new words or a new look, doing nothing when they are unchanged.
    pub fn set(&mut self, cx: &mut Cx, look: TextLook) {
        if look == self.look {
            return;
        }
        if let Some(scene) = cx.scene() {
            scene.set_content(self.node, Content::Text(look.clone()));
        }
        self.look = look;
    }

    // Shows the whole words as a tip on hover while they are cut, telling whether the event was its own.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on: true } = event {
            if *node == self.tip.anchor {
                let tip = is_cut(cx, self.node, &self.look).then(|| self.look.text.clone());
                self.tip.set(cx, HintProps { tip, placement: Placement::Bottom, wrap: Some(WRAPPED) });
            }
        }
        self.tip.event(cx, event)
    }

    // Hides the tip, for a line whose row fades out with it.
    pub fn hide(&mut self, cx: &mut Cx) {
        self.tip.hide(cx);
    }

    // Hides the tip and removes the line from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.tip.hide(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Icon Button ------------
// A button showing an icon, its tooltip the label unless another tip is given, and its screen reader name the label
// unless an aria label is. The caller picks its look: size, corners, fill and ink at rest and on hover, press scale.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IconLook {
    pub side: f32,
    pub radius: f32,
    pub fill: Color,
    pub hover_fill: Color,
    pub ink: Ink,
    pub press_scale: Option<f32>,
}

impl Default for IconLook {
    // Returns the usual icon button look: a 28 px square, clear at rest with a faint hover fill.
    fn default() -> IconLook {
        IconLook {
            side: 28.0,
            radius: RADIUS_SMALL,
            fill: white(0.0),
            hover_fill: white(0.1),
            ink: Ink { rest: white(0.55), hover: white(1.0) },
            press_scale: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct IconButtonProps {
    pub label: String,
    pub tip: Option<String>,
    pub placement: Placement,
    pub wrap: Option<f32>,
    pub aria: Option<String>,
    pub icon: Option<Icon>,
    pub look: IconLook,
    pub disabled: bool,
}

// Returns the button's tip props, using the label when no other tip is given.
fn tip_of(props: &IconButtonProps) -> HintProps {
    let tip = Some(props.tip.clone().unwrap_or_else(|| props.label.clone()));
    HintProps { tip, placement: props.placement, wrap: props.wrap }
}

pub struct IconButton {
    pub node: NodeId,
    icon: Option<NodeId>,
    tip: Tip,
    props: IconButtonProps,
    hovered: bool,
}

impl IconButton {
    // Plants the icon button with its look, icon and tooltip.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: IconButtonProps) -> IconButton {
        let tip = tip_of(&props);
        let empty = |node, props| {
            let tip = Tip::new(node, tip.clone());
            IconButton { node, icon: None, tip, props, hovered: false }
        };
        let Some(scene) = cx.scene() else {
            return empty(parent, props);
        };
        let node = scene.add(parent, plain_box());
        let mut button = empty(node, IconButtonProps::default());
        button.dress(scene, props);
        button
    }

    // Applies new props to the button and its tip, doing nothing when they are unchanged.
    pub fn set(&mut self, cx: &mut Cx, props: IconButtonProps) {
        if props == self.props {
            return;
        }
        self.tip.set(cx, tip_of(&props));
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Handles an event, shading the icon on hover, and tells when the enabled button was pressed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        let took = self.tip.event(cx, event);
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
        }
        if took {
            return None;
        }
        (!self.props.disabled && activated(cx, self.node, event)).then_some(())
    }

    // Hides the tip and removes the icon button from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.tip.hide(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the button's fill, size, input, name and opacity, replacing the icon when it changed.
    fn dress(&mut self, scene: &mut Scene, props: IconButtonProps) {
        let look = props.look;
        let rest = plate(look.fill, None, look.radius);
        let hover = plate(look.hover_fill, None, look.radius);
        let style = Style {
            size: (Dim::Px(look.side), Dim::Px(look.side)),
            align: Align::Center,
            justify: Align::Center,
            shrink: 0.0,
            ..flow()
        };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_style(self.node, style);
        scene.set_input(self.node, pressable(Focus::Stop, props.disabled));
        scene.set_states(self.node, lit(&rest, hover, look.press_scale));
        scene.set_access(self.node, Access::new(Role::Button, &name_of(&props.aria, &props.label)));
        scene.set(self.node, Property::Opacity, if props.disabled { 0.4 } else { 1.0 });
        if props.icon != self.props.icon {
            if let Some(old) = self.icon.take() {
                scene.remove(old);
            }
            self.icon = props.icon.map(|icon| {
                let node = plant_icon(scene, self.node, icon, look.ink.drawn(self.hovered));
                scene.reorder(node, 0);
                node
            });
        }
        self.props = props;
        self.shade(scene);
    }

    // Colours the icon for whether the pointer is over the button.
    fn shade(&self, scene: &mut Scene) {
        let (Some(node), Some(icon)) = (self.icon, self.props.icon) else {
            return;
        };
        let ink = self.props.look.ink;
        scene.set_content(node, Content::Path(glyph(icon.shape, ink.drawn(self.hovered))));
        ink_to(scene, node, ink, self.hovered);
    }
}

// ------------ Select ------------
// The dropdown used instead of a system one, in the same glass as Quick settings. The panel opens right over its
// button and the list grows out of it (upwards when there is no room below), with arrow keys and type-to-jump.

const TYPEAHEAD_MS: u64 = 500;
const ROW_ESTIMATE: f32 = 33.0;
const LIST_MOST: f32 = 320.0;
const LIST_LEAST: f32 = 66.0;
const LIST_PAD: f32 = 12.0;
const WINDOW_MARGIN: f32 = 8.0;
const ROOM_KEPT: f32 = 20.0;
const ROW_INK: Ink = Ink { rest: white(0.85), hover: white(1.0) };
const LIST_SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

// ------------ Where The List Goes ------------
// The panel takes the button's exact place, right edges aligned, and opens downwards when the list fits below.
// It flips up when the list fits above or there is more room there, and never shrinks under 66 px.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ListLayout {
    pub spot: Spot,
    pub flip_up: bool,
    pub row_h: f32,
    pub max_h: f32,
}

// Works out where the list panel sits, whether it flips up, its row height and its tallest height.
pub fn list_layout(button: Rect, window: (f32, f32), count: usize) -> ListLayout {
    let estimated = (count as f32 * ROW_ESTIMATE).min(LIST_MOST) + LIST_PAD;
    let bottom = button.y + button.h;
    let below = window.1 - bottom;
    let fits_below = below >= estimated + WINDOW_MARGIN;
    let fits_above = button.y > estimated + WINDOW_MARGIN;
    let flip_up = !fits_below && (fits_above || button.y > below);
    let available = if flip_up { button.y - WINDOW_MARGIN } else { below - WINDOW_MARGIN };
    let max_h = (available - ROOM_KEPT).min(LIST_MOST).max(LIST_LEAST);
    let x = Across::Right(window.0 - (button.x + button.w));
    let y = if flip_up { Along::Bottom(window.1 - bottom) } else { Along::Top(button.y) };
    ListLayout { spot: Spot { x, y, width: button.w }, flip_up, row_h: button.h - 2.0, max_h }
}

// ------------ Type To Jump ------------
// Letters typed within half a second find the next label they start, and repeating one letter steps through them.
// The search starts at the active row, or the picked one while the list is shut, and wraps.

// Returns the row the typed letters jump to, or nothing when no label starts with them.
pub fn type_ahead(typed: &str, labels: &[&str], from: Option<usize>) -> Option<usize> {
    let first = typed.chars().next()?;
    let cycling = typed.chars().all(|letter| letter == first);
    let needle = if cycling { first.to_string() } else { typed.to_string() };
    let count = labels.len();
    let start = if cycling { from.map_or(0, |at| at + 1) } else { from.unwrap_or(0) };
    (0..count).map(|step| (start + step) % count).find(|at| labels[*at].to_lowercase().starts_with(&needle))
}

// ------------ The Button ------------
// A glass button as wide as the widest option, so it never changes width: every label is laid out unseen beside the
// one shown. It shows the picked label and a chevron, and lights up under the pointer.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SelectProps {
    pub value: String,
    pub options: Vec<(String, String)>,
    pub disabled: bool,
    pub aria: Option<String>,
}

struct Row {
    node: NodeId,
    highlight: NodeId,
    label: NodeId,
    look: TextLook,
    tip: Tip,
}

struct List {
    layer: LayerId,
    glass: NodeId,
    head: NodeId,
    head_highlight: NodeId,
    head_label: NodeId,
    chevron: NodeId,
    fold: Fold,
    scroll: NodeId,
    content: NodeId,
    rows: Vec<Row>,
    client: Rect,
    closing: bool,
}

pub struct Select {
    pub node: NodeId,
    highlight: NodeId,
    sizer: NodeId,
    sizers: Vec<NodeId>,
    shown: NodeId,
    props: SelectProps,
    hot: bool,
    active: usize,
    typed: String,
    timer: Option<u32>,
    list: Option<List>,
}

impl Select {
    // Plants the dropdown button, sized to its widest option, showing the picked label and a chevron.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: SelectProps) -> Select {
        let Some(scene) = cx.scene() else {
            return Select::empty(parent, props);
        };
        let node = scene.add(parent, Content::Glass(menu_surface()));
        let sizer = scene.add(node, Content::Group);
        let shown = scene.add(sizer, plain_text());
        let chevron = plant_icon(scene, node, Icon { shape: CHEVRON_DOWN, size: 15.0, spin: false }, white(0.45));
        let highlight = plant_highlight(scene, node, Edges::all(5.0));
        let style = Style {
            direction: Direction::Row,
            align: Align::Center,
            gap: (8.0, 0.0),
            padding: Edges { top: 9.0, right: 12.0, bottom: 9.0, left: 15.0 },
            ..flow()
        };
        scene.set_style(node, style);
        let padding = Edges { right: 4.0, ..Edges::all(0.0) };
        let column = Direction::Column;
        scene.set_style(sizer, Style { direction: column, padding, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        scene.set_style(shown, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        scene.set_input(chevron, Input { hit: Hit::None, ..Input::default() });
        let mut select = Select { node, highlight, sizer, shown, ..Select::empty(parent, SelectProps::default()) };
        select.dress(scene, props);
        select
    }

    // Returns a select with every node pointing at the given one, used when there is no scene.
    fn empty(node: NodeId, props: SelectProps) -> Select {
        Select {
            node,
            highlight: node,
            sizer: node,
            sizers: Vec::new(),
            shown: node,
            props,
            hot: false,
            active: 0,
            typed: String::new(),
            timer: None,
            list: None,
        }
    }

    // Applies new props, shutting the list when it becomes disabled and rebuilding rows when options change.
    pub fn set(&mut self, cx: &mut Cx, props: SelectProps) {
        if props == self.props {
            return;
        }
        let reworded = props.options != self.props.options || props.value != self.props.value;
        if props.disabled && self.list.is_some() {
            self.drop_list(cx);
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
        if reworded {
            self.relist(cx);
        }
    }

    // Handles an event and returns the newly picked value, if the user picked a different one.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<String> {
        for row in self.list.iter_mut().flat_map(|list| list.rows.iter_mut()) {
            if let Event::Hover { node, on: true } = event {
                if *node == row.node {
                    let tip = is_cut(cx, row.label, &row.look).then(|| row.look.text.clone());
                    let middle = window::client(cx.ui, cx.window).w / 2.0;
                    let right = cx.scene().and_then(|scene| scene.exact_bounds(*node)).is_some_and(|at| at.x > middle);
                    let placement = if right { Placement::Left } else { Placement::Right };
                    row.tip.set(cx, HintProps { tip, placement, wrap: Some(WRAPPED) });
                }
            }
            row.tip.event(cx, event);
        }
        if let Some(list) = self.list.as_mut() {
            let sized = matches!(event, Event::Sized { node, .. } if *node == list.fold.body);
            match list.fold.event(cx, event) {
                Some(false) => {
                    self.drop_list(cx);
                    return None;
                }
                _ if sized => {
                    self.reveal(cx);
                    return None;
                }
                _ => {}
            }
        }
        match event {
            Event::Hover { node, on } => {
                self.hover(cx, *node, *on);
                None
            }
            Event::Click { node, .. } | Event::Access { node, action: Action::Click } => self.clicked(cx, *node),
            Event::Access { node, action: Action::Expand } if *node == self.node => {
                self.open_list(cx);
                None
            }
            Event::Access { node, action: Action::Collapse } if *node == self.node => {
                self.close(cx);
                None
            }
            Event::Key(key) if key.down && self.focused(cx) => self.key(cx, key),
            Event::Char(typed) if self.focused(cx) => {
                self.jump(cx, *typed);
                None
            }
            Event::Timer(id) if self.timer == Some(*id) => {
                (self.typed, self.timer) = (String::new(), None);
                None
            }
            Event::Focus { node, .. } => {
                self.focus_moved(cx, *node);
                None
            }
            Event::Dismiss(layer) => {
                self.dismissed(cx, *layer);
                None
            }
            _ => None,
        }
    }

    // Drops the open list and removes the dropdown from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.drop_list(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Tells whether the list panel is on screen, including while it pours back.
    pub fn list_shown(&self) -> bool {
        self.list.is_some()
    }

    // Returns the index of the option matching the current value, if any.
    fn selected(&self) -> Option<usize> {
        self.props.options.iter().position(|(value, _)| *value == self.props.value)
    }

    // Returns the picked option's label, or the raw value when no option matches it.
    fn label_of(&self) -> String {
        let picked = self.selected().and_then(|at| self.props.options.get(at));
        picked.map_or_else(|| self.props.value.clone(), |(_, text)| text.clone())
    }

    // Tells whether the list is open and not on its way shut.
    fn open(&self) -> bool {
        self.list.as_ref().is_some_and(|list| !list.closing)
    }

    // Tells whether the dropdown button holds the keyboard focus.
    fn focused(&mut self, cx: &mut Cx) -> bool {
        cx.scene().and_then(|scene| focus::focused(scene)) == Some(self.node)
    }

    // Redraws the button from props, rebuilding the hidden width sizers only when the labels change.
    fn dress(&mut self, scene: &mut Scene, props: SelectProps) {
        if props.options.iter().map(|(_, text)| text).ne(self.props.options.iter().map(|(_, text)| text))
            || self.sizers.is_empty() != props.options.is_empty()
        {
            for sizer in self.sizers.drain(..) {
                scene.remove(sizer);
            }
            for (_, text) in &props.options {
                let sizer = scene.insert(self.sizer, 0, Content::Text(label(text, super::sans(13.0, 500), white(1.0))));
                scene.set_style(sizer, Style { size: (Dim::Auto, Dim::Px(0.0)), ..flow() });
                scene.set_input(sizer, Input { hit: Hit::None, ..Input::default() });
                scene.set_access(sizer, Access { hidden: true, ..Access::new(Role::Label, text) });
                scene.set(sizer, Property::Opacity, 0.0);
                self.sizers.push(sizer);
            }
        }
        self.props = props;
        let mut shown = label(&self.label_of(), super::sans(13.0, 500), white(1.0));
        shown.trim = Trim::Ellipsis;
        scene.set_content(self.shown, Content::Text(shown));
        let name = name_of(&self.props.aria, "");
        let access = Access { expanded: Some(self.open()), ..Access::new(Role::Combobox, &name) };
        scene.set_input(self.node, pressable(Focus::Stop, self.props.disabled));
        scene.set_access(self.node, access);
        let opacity = match (self.list.is_some(), self.props.disabled) {
            (true, _) => 0.0,
            (false, true) => 0.5,
            (false, false) => 1.0,
        };
        scene.set(self.node, Property::Opacity, opacity);
        if self.props.disabled {
            self.hot = false;
        }
        self.shade_hot(scene);
    }

    // Lights the button and the copied head row while the pointer is over them.
    fn shade_hot(&self, scene: &mut Scene) {
        light(scene, self.highlight, self.hot && !self.props.disabled);
        if let Some(list) = &self.list {
            light(scene, list.head_highlight, self.hot);
        }
    }

    // ------------ Pointer And Keys ------------
    // Shut, the arrows, Enter and Space open the list. Open, the arrows move without wrapping and Enter picks.
    // Focus leaving shuts the list, and a press inside it that leaves no focus gives the focus back.

    // Tracks the pointer over the button or head, and makes a hovered row the active one.
    fn hover(&mut self, cx: &mut Cx, node: NodeId, on: bool) {
        let head = self.list.as_ref().map(|list| list.head);
        if node == self.node || Some(node) == head {
            self.hot = on;
            if let Some(scene) = cx.scene() {
                self.shade_hot(scene);
            }
            return;
        }
        let row = self.list.as_ref().and_then(|list| list.rows.iter().position(|row| row.node == node));
        if let (true, Some(at)) = (on, row) {
            self.active = at;
            if let Some(scene) = cx.scene() {
                self.shade_rows(scene);
            }
        }
    }

    // Toggles the list from the button, shuts it from the head row, and picks a clicked row.
    fn clicked(&mut self, cx: &mut Cx, node: NodeId) -> Option<String> {
        if node == self.node {
            if self.open() {
                self.close(cx);
            } else {
                self.open_list(cx);
            }
            return None;
        }
        let list = self.list.as_ref()?;
        if node == list.head {
            self.close(cx);
            return None;
        }
        let at = list.rows.iter().position(|row| row.node == node)?;
        self.pick(cx, at)
    }

    // Handles arrow, Home, End, Enter and Space keys, opening the list or moving and picking in it.
    fn key(&mut self, cx: &mut Cx, key: &Key) -> Option<String> {
        if key.mods.ctrl || key.mods.alt {
            return None;
        }
        let space = key.vk == VK_SPACE && self.typed.is_empty();
        if !self.open() {
            if matches!(key.vk, VK_DOWN | VK_UP | VK_RETURN) || space {
                self.open_list(cx);
            }
            return None;
        }
        let last = self.props.options.len().saturating_sub(1);
        let to = match key.vk {
            VK_DOWN => (self.active + 1).min(last),
            VK_UP => self.active.saturating_sub(1),
            VK_HOME => 0,
            VK_END => last,
            VK_RETURN => return self.pick(cx, self.active),
            _ if space => return self.pick(cx, self.active),
            _ => return None,
        };
        self.move_to(cx, to);
        None
    }

    // Adds a typed letter to the type-to-jump search and moves to the matching row, opening the list.
    fn jump(&mut self, cx: &mut Cx, typed: char) {
        if typed.is_control() || self.props.options.is_empty() || (typed == ' ' && self.typed.is_empty()) {
            return;
        }
        self.typed.extend(typed.to_lowercase());
        self.timer = Some(cx.timer(Duration::from_millis(TYPEAHEAD_MS)));
        let from = if self.open() { Some(self.active) } else { self.selected() };
        let labels: Vec<&str> = self.props.options.iter().map(|(_, text)| text.as_str()).collect();
        let Some(at) = type_ahead(&self.typed, &labels, from) else {
            return;
        };
        if !self.open() {
            self.open_list(cx);
        }
        self.move_to(cx, at);
    }

    // Shuts the open list when focus goes elsewhere, or takes focus back when it went nowhere.
    fn focus_moved(&mut self, cx: &mut Cx, node: Option<NodeId>) {
        if !self.open() {
            return;
        }
        match node {
            None => refocus(cx, self.node),
            Some(node) if node != self.node => self.close(cx),
            Some(_) => {}
        }
    }

    // Responds to its layer being dismissed, dropping the list at once on a resize or rescale.
    fn dismissed(&mut self, cx: &mut Cx, layer: LayerId) {
        let Some(list) = self.list.as_ref().filter(|list| list.layer == layer) else {
            return;
        };
        let client = window::client(cx.ui, cx.window);
        let resized = (client.w, client.h) != (list.client.w, list.client.h);
        match dismissal(list.closing, resized || rescaling(cx)) {
            Shut::Now => self.drop_list(cx),
            Shut::Slide => self.close(cx),
            Shut::Stay => {}
        }
    }

    // Picks the row at the index, shuts the list and returns the value only if it changed.
    fn pick(&mut self, cx: &mut Cx, at: usize) -> Option<String> {
        let value = self.props.options.get(at)?.0.clone();
        self.close(cx);
        refocus(cx, self.node);
        (value != self.props.value).then_some(value)
    }

    // Makes the row at the index active and scrolls it into view.
    fn move_to(&mut self, cx: &mut Cx, at: usize) {
        self.active = at;
        if let Some(scene) = cx.scene() {
            self.shade_rows(scene);
        }
        self.reveal(cx);
    }

    // Scrolls the list so the active row is visible.
    fn reveal(&mut self, cx: &mut Cx) {
        let Some((scroll, row)) =
            self.list.as_ref().and_then(|list| Some((list.scroll, list.rows.get(self.active)?.node)))
        else {
            return;
        };
        if let Some(scene) = cx.scene() {
            scroll::into_view(scene, scroll, row);
        }
    }

    // ------------ The List ------------
    // Opening covers the button with a panel holding a copy of its row and the list growing out of it.
    // The panel stays until the list has poured back, and a resize or an Interface size change drops it at once.

    // Opens the list panel over the button with the head row and every option, unless disabled.
    fn open_list(&mut self, cx: &mut Cx) {
        if self.props.disabled {
            return;
        }
        self.active = self.selected().unwrap_or(0);
        if self.list.as_ref().is_some_and(|list| list.closing) {
            return self.reopen(cx);
        }
        if self.list.is_some() {
            return;
        }
        let client = window::client(cx.ui, cx.window);
        let Some(button) = cx.scene().and_then(|scene| scene.exact_bounds(self.node)) else {
            return;
        };
        let layout = list_layout(button, (client.w, client.h), self.props.options.len());
        let Some(pane) = open_pane(cx, layout.spot, menu_panel(), Some(self.node)) else {
            return;
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        let name = name_of(&self.props.aria, "");
        scene.set_access(pane.glass, Access::new(Role::ListBox, &name));
        let mut head = None;
        if !layout.flip_up {
            head = Some(plant_head(scene, pane.inner, layout.row_h));
        }
        let mut fold = Fold::plant(scene, pane.inner);
        fold.set_upwards(layout.flip_up);
        let (head, head_highlight, head_label, chevron) =
            head.unwrap_or_else(|| plant_head(scene, pane.inner, layout.row_h));
        let scroll = scene.add(fold.body, Content::Scroll(LIST_SCROLL));
        let content = scene.add(scroll, Content::Group);
        let full = (Dim::Pct(100.0), Dim::Auto);
        let max = (Dim::Auto, Dim::Px(layout.max_h));
        scene.set_style(scroll, Style { direction: Direction::Column, size: full, max, shrink: 0.0, ..flow() });
        let padding = Edges { top: 6.0, right: 0.0, bottom: 6.0, left: 0.0 };
        scene.set_style(content, Style { direction: Direction::Column, padding, size: full, shrink: 0.0, ..flow() });
        scene.set(chevron, Property::Rotation, 180.0);
        scene.set(self.node, Property::Opacity, 0.0);
        let mut list = List {
            layer: pane.layer,
            glass: pane.glass,
            head,
            head_highlight,
            head_label,
            chevron,
            fold,
            scroll,
            content,
            rows: Vec::new(),
            client,
            closing: false,
        };
        for (value, text) in &self.props.options {
            list.rows.push(plant_row(scene, content, text, *value == self.props.value));
        }
        self.list = Some(list);
        self.relabel(scene);
        self.shade_rows(scene);
        self.shade_hot(scene);
        if let Some(list) = self.list.as_mut() {
            scene.set(list.head_highlight, Property::Opacity, if self.hot { 1.0 } else { 0.0 });
            list.fold.go(cx, true);
        }
    }

    // Turns a list that is pouring back around so it opens again.
    fn reopen(&mut self, cx: &mut Cx) {
        let Some(list) = self.list.as_mut() else {
            return;
        };
        list.closing = false;
        list.fold.go(cx, true);
        if let Some(scene) = cx.scene() {
            scene.set_content(list.glass, Content::Glass(menu_panel()));
            scene.animate(list.chevron, &[(Property::Rotation, 180.0)], SPRING_THUMB);
            self.shade_rows(scene);
        }
    }

    // Starts shutting the list, turning the chevron back, while the panel stays until it has poured in.
    fn close(&mut self, cx: &mut Cx) {
        let Some(list) = self.list.as_mut().filter(|list| !list.closing) else {
            return;
        };
        list.closing = true;
        list.fold.go(cx, false);
        if let Some(scene) = cx.scene() {
            scene.set_content(list.glass, Content::Glass(menu_surface()));
            scene.animate(list.chevron, &[(Property::Rotation, 0.0)], SPRING_THUMB);
            let name = name_of(&self.props.aria, "");
            scene.set_access(self.node, Access { expanded: Some(false), ..Access::new(Role::Combobox, &name) });
        }
    }

    // Removes the list panel at once and shows the button again.
    fn drop_list(&mut self, cx: &mut Cx) {
        let Some(mut list) = self.list.take() else {
            return;
        };
        list.fold.stop(cx);
        for row in &mut list.rows {
            row.tip.hide(cx);
        }
        if let Some(scene) = cx.scene() {
            layer::close_layer(scene, list.layer);
            let props = self.props.clone();
            self.dress(scene, props);
        }
    }

    // Replants the open list's rows after the options or value changed, keeping the active row in range.
    fn relist(&mut self, cx: &mut Cx) {
        let Some(list) = self.list.as_mut() else {
            return;
        };
        for row in &mut list.rows {
            row.tip.hide(cx);
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        for row in list.rows.drain(..) {
            scene.remove(row.node);
        }
        for (value, text) in &self.props.options {
            list.rows.push(plant_row(scene, list.content, text, *value == self.props.value));
        }
        self.active = self.active.min(self.props.options.len().saturating_sub(1));
        self.relabel(scene);
        self.shade_rows(scene);
    }

    // Puts the picked label on the open list's head row.
    fn relabel(&self, scene: &mut Scene) {
        if let Some(list) = &self.list {
            let mut text = label(&self.label_of(), super::sans(13.0, 500), white(1.0));
            text.trim = Trim::Ellipsis;
            scene.set_content(list.head_label, Content::Text(text));
        }
    }

    // Lights the active row and dims the others.
    fn shade_rows(&self, scene: &mut Scene) {
        let Some(list) = &self.list else {
            return;
        };
        for (at, row) in list.rows.iter().enumerate() {
            light(scene, row.highlight, at == self.active);
            ink_to(scene, row.label, ROW_INK, at == self.active);
        }
    }
}

// Plants the head row that copies the button inside the panel, returning its nodes and chevron.
fn plant_head(scene: &mut Scene, parent: NodeId, height: f32) -> (NodeId, NodeId, NodeId, NodeId) {
    let head = scene.add(parent, plain_box());
    let text = scene.add(head, plain_text());
    let chevron = plant_icon(scene, head, Icon { shape: CHEVRON_DOWN, size: 15.0, spin: false }, white(0.45));
    let highlight = plant_highlight(scene, head, Edges::all(4.0));
    let style = Style {
        direction: Direction::Row,
        align: Align::Center,
        gap: (8.0, 0.0),
        padding: Edges { top: 0.0, right: 11.0, bottom: 0.0, left: 14.0 },
        size: (Dim::Auto, Dim::Px(height.max(0.0))),
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(head, style);
    scene.set_input(head, pressable(Focus::None, false));
    scene.set_access(head, Access { hidden: true, ..Access::new(Role::Button, "") });
    scene.set_style(text, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    scene.set_input(chevron, Input { hit: Hit::None, ..Input::default() });
    (head, highlight, text, chevron)
}

// Plants one option row, with a check mark when it is the picked one.
fn plant_row(scene: &mut Scene, parent: NodeId, text: &str, picked: bool) -> Row {
    let node = scene.add(parent, Content::Box(plate(white(0.0), None, 0.0)));
    let look = one_line(text, super::sans(13.0, 400), ROW_INK.drawn(true));
    let label = scene.add(node, Content::Text(look.clone()));
    let style = Style {
        direction: Direction::Row,
        align: Align::Center,
        justify: Align::Between,
        gap: (8.0, 0.0),
        padding: Edges { top: 7.0, right: 11.0, bottom: 7.0, left: 14.0 },
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(node, style);
    scene.set_input(node, pressable(Focus::None, false));
    scene.set_access(node, Access { selected: Some(picked), ..Access::new(Role::Option, text) });
    scene.set_style(label, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    if picked {
        let check = plant_icon(scene, node, Icon { shape: CHECK, size: 14.0, spin: false }, white(1.0));
        scene.set_input(check, Input { hit: Hit::None, ..Input::default() });
    }
    let highlight = plant_highlight(scene, node, Edges { top: 1.0, right: 4.0, bottom: 1.0, left: 4.0 });
    Row { node, highlight, label, look, tip: Tip::new(node, HintProps::default()) }
}

// ------------ Expand Up ------------
// A button on the Home screen that opens a panel upwards from itself, like the playtime pill. Escape closes it and
// gives the focus back to its button; a press outside closes it too.

const SLOT: f32 = 46.0;
const SLACK: f32 = 0.5;
const ROOM: f32 = 32.0;

// ------------ The Slot ------------
// A fixed slot the trigger's height, whose glass block grows upwards so the trigger stays where it is.
// The default trigger is an icon tile, a label and a turning chevron; a custom one is planted into button.

#[derive(Clone, Debug, PartialEq)]
pub enum Trigger {
    Labelled { icon: Icon, label: String },
    Custom { gap: f32, pad: f32 },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExpandProps {
    pub width: Dim,
    pub trigger: Trigger,
}

struct Labelled {
    tile: NodeId,
    icon: NodeId,
    label: NodeId,
    chevron: NodeId,
}

pub struct ExpandUp {
    pub node: NodeId,
    pub button: NodeId,
    block: NodeId,
    parts: Parts,
    rise: Rise,
    highlight: NodeId,
    labelled: Option<Labelled>,
    layer: Option<LayerId>,
    props: ExpandProps,
}

// Tells whether one box lies inside another, allowing half a pixel of slack.
pub fn within(outer: Rect, inner: Rect) -> bool {
    inner.x >= outer.x - SLACK
        && inner.y >= outer.y - SLACK
        && inner.x + inner.w <= outer.x + outer.w + SLACK
        && inner.y + inner.h <= outer.y + outer.h + SLACK
}

impl ExpandUp {
    // Plants the slot, its glass block, the hidden contents and the trigger button.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: ExpandProps) -> ExpandUp {
        let Some(scene) = cx.scene() else {
            let parts = Parts { body: parent, room: parent, shell: parent };
            let (node, button, block, highlight, rise) = (parent, parent, parent, parent, Rise::default());
            return ExpandUp { node, button, block, parts, rise, highlight, labelled: None, layer: None, props };
        };
        let node = scene.add(parent, Content::Group);
        let block = scene.add(node, Content::Glass(menu_panel()));
        let inner = scene.add(block, Content::Group);
        let parts = plant_parts(scene, inner);
        let button = scene.add(inner, plain_box());
        let highlight = plant_highlight(scene, button, Edges::all(4.0));
        let inset = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
        let (column, rim) = (Direction::Column, Edges::all(1.0));
        let pinned = Style { position: Position::Absolute, inset, direction: column, padding: rim, ..Style::default() };
        scene.set_style(block, pinned);
        scene.set_style(inner, Style { direction: column, ..flow() });
        scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
        scene.set_input(button, pressable(Focus::Stop, false));
        let rise = Rise::default();
        let (labelled, layer) = (None, None);
        let mut expand =
            ExpandUp { node, button, block, parts, rise, highlight, labelled, layer, props: props.clone() };
        expand.dress(scene, props, true);
        expand
    }

    // Returns the node the owner plants the panel's contents into.
    pub fn body(&self) -> NodeId {
        self.parts.body
    }

    // Tells whether the panel is open or opening.
    pub fn is_open(&self) -> bool {
        self.rise.open
    }

    // Restyles the slot and trigger when the props change.
    pub fn set(&mut self, cx: &mut Cx, props: ExpandProps) {
        if props == self.props {
            return;
        }
        if let Some(scene) = cx.scene() {
            let rebuilt = std::mem::discriminant(&props.trigger) != std::mem::discriminant(&self.props.trigger);
            self.dress(scene, props, rebuilt);
        }
    }

    // Runs the rise and opens or closes on a press or dismissal, returning the new open state.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<bool> {
        match event {
            Event::Sized { node, rect } if *node == self.parts.body => {
                let writes = self.rise.measured(rect.h, cx.now, scale_of(cx));
                self.apply(cx, writes);
                None
            }
            Event::Frame(now) if self.rise.moving => {
                let writes = self.rise.frame(*now, scale_of(cx));
                self.apply(cx, writes);
                None
            }
            Event::Hover { node, on } if *node == self.button => {
                if let Some(scene) = cx.scene() {
                    light(scene, self.highlight, *on);
                }
                None
            }
            Event::Dismiss(layer) if self.layer == Some(*layer) => {
                let inside = cx.scene().is_some_and(|scene| self.holds_focus(scene));
                self.close(cx);
                if inside {
                    refocus(cx, self.button);
                }
                Some(false)
            }
            _ if activated(cx, self.button, event) => {
                let open = !self.rise.open;
                if open {
                    self.open(cx);
                } else {
                    self.close(cx);
                }
                Some(open)
            }
            _ => None,
        }
    }

    // Starts closing the panel and drops its layer; does nothing when already closed.
    pub fn close(&mut self, cx: &mut Cx) {
        if !self.rise.open {
            return;
        }
        let writes = self.rise.go(false, cx.now, scale_of(cx));
        self.apply(cx, writes);
        if let Some(scene) = cx.scene() {
            if let Some(layer) = self.layer.take() {
                layer::close_layer(scene, layer);
            }
            self.turn(scene, false);
        }
    }

    // Stops the rise, closes its layer and removes the slot at once.
    pub fn remove(mut self, cx: &mut Cx) {
        let writes = self.rise.stop();
        self.apply(cx, writes);
        if let Some(scene) = cx.scene() {
            if let Some(layer) = self.layer.take() {
                layer::close_layer(scene, layer);
            }
            scene.remove(self.node);
        }
    }

    // Starts the rise and opens a layer that closes on Escape or a press outside.
    fn open(&mut self, cx: &mut Cx) {
        let writes = self.rise.go(true, cx.now, scale_of(cx));
        self.apply(cx, writes);
        if let Some(scene) = cx.scene() {
            let (layer, _) =
                layer::open_layer(scene, Z_PANEL, Dismiss { escape: true, outside: true, viewport: false });
            layer::hold_inside(scene, layer, self.node);
            self.layer = Some(layer);
            self.turn(scene, true);
        }
    }

    // Carries out the rise's writes on the scene and the frame clock.
    fn apply(&self, cx: &mut Cx, writes: Vec<Write>) {
        for write in writes {
            if let Write::Frames(on) = write {
                cx.frames(on);
            } else if let Some(scene) = cx.scene() {
                self.parts.write(scene, write);
            }
        }
    }

    // Tells whether the focus is on the trigger or inside the open block.
    fn holds_focus(&self, scene: &Scene) -> bool {
        let Some(focused) = focus::focused(scene) else {
            return false;
        };
        let rects = scene.bounds(self.block).zip(scene.bounds(focused));
        focused == self.button || rects.is_some_and(|(block, node)| within(block, node))
    }

    // Sets the trigger's expanded state and turns its chevron.
    fn turn(&self, scene: &mut Scene, open: bool) {
        scene.set_access(self.button, Access { expanded: Some(open), ..Access::new(Role::Button, &self.name()) });
        if let Some(labelled) = &self.labelled {
            scene.animate(labelled.chevron, &[(Property::Rotation, if open { 180.0 } else { 0.0 })], SPRING_THUMB);
        }
    }

    // Returns the trigger's spoken name, empty for a custom trigger.
    fn name(&self) -> String {
        match &self.props.trigger {
            Trigger::Labelled { label, .. } => label.clone(),
            Trigger::Custom { .. } => String::new(),
        }
    }

    // Sizes the slot and trigger row and replants the labelled trigger when its kind changed.
    fn dress(&mut self, scene: &mut Scene, props: ExpandProps, rebuilt: bool) {
        let (gap, pad) = match &props.trigger {
            Trigger::Labelled { .. } => (10.0, 13.0),
            Trigger::Custom { gap, pad } => (*gap, *pad),
        };
        let slot = Style { size: (props.width, Dim::Px(SLOT)), shrink: 0.0, ..flow() };
        scene.set_style(self.node, slot);
        let row = Style {
            direction: Direction::Row,
            align: Align::Center,
            gap: (gap, 0.0),
            padding: Edges { top: 0.0, right: pad, bottom: 0.0, left: pad },
            size: (Dim::Auto, Dim::Px(SLOT)),
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(self.button, row);
        if rebuilt {
            if let Some(old) = self.labelled.take() {
                for node in [old.tile, old.label, old.chevron] {
                    scene.remove(node);
                }
            }
            if let Trigger::Labelled { icon, .. } = &props.trigger {
                self.labelled = Some(plant_labelled(scene, self.button, *icon));
            }
        }
        if let (Some(labelled), Trigger::Labelled { icon, label: text }) = (&self.labelled, &props.trigger) {
            scene.set_content(labelled.icon, Content::Path(glyph(icon.shape, white(0.7))));
            let mut look = label(text, super::sans(13.0, 500), white(1.0));
            look.trim = Trim::Ellipsis;
            scene.set_content(labelled.label, Content::Text(look));
        }
        self.props = props;
        self.turn(scene, self.rise.open);
    }
}

// Returns the window's display scale.
fn scale_of(cx: &mut Cx) -> f32 {
    window::scale(cx.ui, cx.window)
}

// Plants the default trigger's icon tile, label and chevron.
fn plant_labelled(scene: &mut Scene, button: NodeId, icon: Icon) -> Labelled {
    let tile = scene.add(button, Content::Box(plate(white(0.07), None, RADIUS_TILE)));
    let middle = Align::Center;
    let side = (Dim::Px(28.0), Dim::Px(28.0));
    scene.set_style(tile, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
    let icon = plant_icon(scene, tile, Icon { size: 15.0, ..icon }, white(0.7));
    let label = scene.add(button, plain_text());
    scene.set_style(label, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let chevron = plant_icon(scene, button, Icon { shape: CHEVRON_UP, size: 16.0, spin: false }, white(0.45));
    for node in [tile, chevron] {
        scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    }
    scene.set(chevron, Property::Rotation, 0.0);
    Labelled { tile, icon, label, chevron }
}

// ------------ The Rise ------------
// The contents are laid out once at full height; only an empty shell inside the glass changes height.
// The contents slide by whole pixels so text keeps its sub-pixel phase; the first opening waits for their height.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Write {
    Shown(bool),
    Shell(f32),
    Offset(f32),
    Fade(f32, Motion),
    Frames(bool),
}

pub struct Parts {
    body: NodeId,
    room: NodeId,
    shell: NodeId,
}

pub struct Rise {
    height: Driven,
    full: Option<f32>,
    open: bool,
    moving: bool,
    waiting: bool,
    placed: (f32, f32),
}

// Splits a rise height into the shell height and the whole-pixel offset of the contents.
pub fn rise_at(full: f32, at: f32, scale: f32) -> (f32, f32) {
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let hidden = ((full - at.max(0.0)) * scale).round() / scale;
    ((full - hidden).max(0.0), hidden)
}

// Returns the shell's style at the given height.
fn shell_style(height: f32) -> Style {
    Style { size: (Dim::Auto, Dim::Px(height)), shrink: 0.0, ..flow() }
}

// Returns the style of the room pinned above the trigger, hidden while closed.
fn room_style(shown: bool) -> Style {
    let inset = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(SLOT), left: Dim::Px(0.0) };
    Style {
        display: if shown { Display::Flex } else { Display::None },
        position: Position::Absolute,
        inset,
        direction: Direction::Column,
        padding: Edges { top: ROOM, ..Edges::all(0.0) },
        ..Style::default()
    }
}

// Plants the shell, the room and the watched contents body, hidden at first.
fn plant_parts(scene: &mut Scene, inner: NodeId) -> Parts {
    let shell = scene.add(inner, Content::Group);
    let room = scene.add(inner, Content::Group);
    let body = scene.add(room, Content::Group);
    scene.set_style(shell, shell_style(0.0));
    scene.set_style(room, room_style(false));
    scene.set_clip(room, Clip::Rounded(Corners::default()));
    scene.set_style(body, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
    scene.watch_size(body, true);
    scene.set(body, Property::Opacity, 0.0);
    Parts { body, room, shell }
}

impl Parts {
    // Applies one rise write to the room, shell or contents.
    fn write(&self, scene: &mut Scene, write: Write) {
        match write {
            Write::Shown(shown) => scene.set_style(self.room, room_style(shown)),
            Write::Shell(height) => scene.set_style(self.shell, shell_style(height)),
            Write::Offset(hidden) => scene.set(self.body, Property::OffsetY, hidden),
            Write::Fade(opacity, fade) => scene.animate(self.body, &[(Property::Opacity, opacity)], fade),
            Write::Frames(_) => {}
        }
    }
}

impl Default for Rise {
    // Returns a closed rise that has not measured its contents yet.
    fn default() -> Rise {
        Rise {
            height: Driven::new(0.0),
            full: None,
            open: false,
            moving: false,
            waiting: false,
            placed: (0.0, f32::NAN),
        }
    }
}

impl Rise {
    // Starts opening or closing, waiting for the contents' height if it is not known yet.
    pub fn go(&mut self, open: bool, now: Instant, scale: f32) -> Vec<Write> {
        if open == self.open {
            return Vec::new();
        }
        let resting = !self.moving && !self.waiting;
        self.open = open;
        let mut writes = if open { vec![Write::Shown(true)] } else { Vec::new() };
        let Some(full) = self.full else {
            self.waiting = open;
            if !open {
                writes.push(Write::Shown(false));
            }
            return writes;
        };
        if resting {
            self.height = Driven::new(if open { 0.0 } else { full });
        }
        self.begin(full, now, scale, &mut writes);
        writes
    }

    // Takes the contents' height, starting a waiting opening or following a new height.
    pub fn measured(&mut self, height: f32, now: Instant, scale: f32) -> Vec<Write> {
        let changed = self.full != Some(height);
        self.full = Some(height);
        let mut writes = Vec::new();
        if self.waiting {
            self.waiting = false;
            self.height = Driven::new(0.0);
            self.begin(height, now, scale, &mut writes);
        } else if changed && self.open && self.moving {
            self.height.go(height, Collapse::height(true), now);
        } else if changed && self.open {
            self.place(height, height, scale, &mut writes);
        }
        writes
    }

    // Moves the shell and contents for one frame and stops the frame clock once settled.
    pub fn frame(&mut self, now: Instant, scale: f32) -> Vec<Write> {
        let mut writes = Vec::new();
        let Some(full) = self.full.filter(|_| self.moving) else {
            return writes;
        };
        if !self.height.settled(now) {
            self.place(full, self.height.at(now), scale, &mut writes);
            return writes;
        }
        self.place(full, if self.open { full } else { 0.0 }, scale, &mut writes);
        if !self.open {
            writes.push(Write::Shown(false));
        }
        self.moving = false;
        writes.push(Write::Frames(false));
        writes
    }

    // Halts any rise in progress and stops the frame clock if it ran.
    pub fn stop(&mut self) -> Vec<Write> {
        self.waiting = false;
        if !self.moving {
            return Vec::new();
        }
        self.moving = false;
        vec![Write::Frames(false)]
    }

    // Starts the height spring and the fade, and turns on the frame clock.
    fn begin(&mut self, full: f32, now: Instant, scale: f32, writes: &mut Vec<Write>) {
        let (opacity, fade) = COLLAPSE.go(&mut self.height, self.open, full, now);
        writes.push(Write::Fade(opacity, fade));
        self.place(full, self.height.at(now), scale, writes);
        if !self.moving {
            self.moving = true;
            writes.push(Write::Frames(true));
        }
    }

    // Writes the shell height and offset only when they changed.
    fn place(&mut self, full: f32, at: f32, scale: f32, writes: &mut Vec<Write>) {
        let (shell, hidden) = rise_at(full, at, scale);
        if shell != self.placed.0 {
            writes.push(Write::Shell(shell));
        }
        if hidden != self.placed.1 {
            writes.push(Write::Offset(hidden));
        }
        self.placed = (shell, hidden);
    }
}

// ------------ Color Picker ------------
// The launcher's own colour picker, a small pop-out beside a swatch: a saturation and brightness field, a hue strip,
// a hex box, an eyedropper, a before and after swatch and preset colours. Changes apply live while dragging.

const PANEL_WIDTH: f32 = 256.0;
const HEIGHT_ESTIMATE: f32 = 360.0;
const INNER: f32 = PANEL_WIDTH - 2.0 - 24.0;
const FIELD_H: f32 = 150.0;
const HUE_W: f32 = INNER - 18.0;
const HUE_H: f32 = 12.0;
const RING: f32 = 20.0;
const FALLBACK: &str = "#888888";
const DRAG_SCALE: f32 = 1.2;
const DRAG_MS: u32 = 100;
const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };
const CONSOLAS: &[&str] = &["Consolas", "Cascadia Mono"];
const HEX_FONT: Font = Font { stack: CONSOLAS, size: 12.5, weight: 400 };

// ------------ Colour Maths ------------
// Hex text in the forms the box takes (#rgb, #rrggbb, rgb() and rgba()), hex to and from hue, saturation and value,
// and the ink that reads on a colour: near-black on light colours, white on dark ones.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hsv {
    pub h: f64,
    pub s: f64,
    pub v: f64,
}

// Reads hex, short hex, rgb or rgba text as a lowercase six-digit hex, or nothing if invalid.
pub fn parse_hex(input: &str) -> Option<String> {
    let trimmed = input.trim();
    let raw = trimmed.strip_prefix('#').unwrap_or(trimmed).to_lowercase();
    let hex = raw.chars().all(|letter| letter.is_ascii_hexdigit());
    match raw.len() {
        6 if hex => Some(format!("#{raw}")),
        3 if hex => Some(format!("#{}", raw.chars().flat_map(|letter| [letter, letter]).collect::<String>())),
        _ => rgb_of(trimmed).map(|[r, g, b]| format!("#{r:02x}{g:02x}{b:02x}")),
    }
}

// Reads the three channels of rgb or rgba text, capping each at 255.
fn rgb_of(text: &str) -> Option<[u8; 3]> {
    let mut rest = text.strip_prefix("rgba(").or_else(|| text.strip_prefix("rgb("))?;
    let mut parts = [0u8; 3];
    for (at, part) in parts.iter_mut().enumerate() {
        rest = rest.trim_start();
        let digits = rest.len() - rest.trim_start_matches(|letter: char| letter.is_ascii_digit()).len();
        if digits == 0 {
            return None;
        }
        *part = rest[..digits].parse::<u64>().unwrap_or(u64::MAX).min(255) as u8;
        rest = rest[digits..].trim_start();
        if at < 2 {
            rest = rest.strip_prefix(',')?;
        }
    }
    Some(parts)
}

// Returns a colour's red, green and blue bytes, using grey when the text is not a colour.
pub fn hex_to_rgb(hex: &str) -> [u8; 3] {
    let full = parse_hex(hex).unwrap_or_else(|| FALLBACK.to_string());
    let pair = |at: usize| full.get(at..at + 2).and_then(|text| u8::from_str_radix(text, 16).ok()).unwrap_or(0);
    [pair(1), pair(3), pair(5)]
}

// Converts a hex colour to hue, saturation and value.
pub fn hex_to_hsv(hex: &str) -> Hsv {
    let [r, g, b] = hex_to_rgb(hex).map(|channel| f64::from(channel) / 255.0);
    let most = r.max(g).max(b);
    let spread = most - r.min(g).min(b);
    let mut h = 0.0;
    if spread != 0.0 {
        h = if most == r {
            ((g - b) / spread) % 6.0
        } else if most == g {
            (b - r) / spread + 2.0
        } else {
            (r - g) / spread + 4.0
        };
        h = (h * 60.0 + 360.0) % 360.0;
    }
    Hsv { h, s: if most != 0.0 { spread / most } else { 0.0 }, v: most }
}

// Converts hue, saturation and value back to a six-digit hex colour.
pub fn hsv_to_hex(hsv: Hsv) -> String {
    let channel = |n: f64| {
        let k = (n + hsv.h / 60.0) % 6.0;
        ((hsv.v - hsv.v * hsv.s * k.min(4.0 - k).min(1.0).max(0.0)) * 255.0).round().clamp(0.0, 255.0) as u8
    };
    format!("#{:02x}{:02x}{:02x}", channel(5.0), channel(3.0), channel(1.0))
}

// Returns the ink that reads on a colour: near-black on light ones, white on dark ones.
pub fn ink_for(hex: &str) -> Color {
    let [r, g, b] = hex_to_rgb(hex).map(|channel| {
        let c = f64::from(channel) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    if 0.2126 * r + 0.7152 * g + 0.0722 * b > 0.4 {
        ON_ACCENT
    } else {
        white(1.0)
    }
}

// Returns the opaque colour of a hex text, grey when it is not a colour.
pub fn color_of(hex: &str) -> Color {
    let [r, g, b] = hex_to_rgb(hex);
    Color { r, g, b, a: 1.0 }
}

// Turns a Windows screen pixel, stored blue green red, into a hex colour.
fn colorref_hex(pixel: u32) -> String {
    format!("#{:02x}{:02x}{:02x}", pixel & 0xff, (pixel >> 8) & 0xff, (pixel >> 16) & 0xff)
}

// Reads the screen pixel under the pointer as hex, or nothing when Windows cannot read it.
fn screen_pixel() -> Option<String> {
    let mut at = POINT { x: 0, y: 0 };
    let pixel = unsafe {
        if GetCursorPos(&mut at) == 0 {
            return None;
        }
        let screen = GetDC(std::ptr::null_mut());
        if screen.is_null() {
            return None;
        }
        let pixel = GetPixel(screen, at.x, at.y);
        ReleaseDC(std::ptr::null_mut(), screen);
        pixel
    };
    (pixel != CLR_INVALID).then(|| colorref_hex(pixel))
}

// ------------ Where It Opens ------------
// 256 px wide, its right edge at the swatch's right edge but kept 8 px inside the window, 6 px below the swatch, or
// above it when about 360 px do not fit below and do fit above.

// Places the pop-out under the swatch inside the window, or above it when it fits only there.
pub fn color_spot(anchor: Rect, window: (f32, f32)) -> Spot {
    let bottom = anchor.y + anchor.h;
    let flip_up = bottom + HEIGHT_ESTIMATE + EDGE > window.1 && anchor.y > HEIGHT_ESTIMATE;
    let left = (anchor.x + anchor.w - PANEL_WIDTH).max(EDGE).min(window.0 - PANEL_WIDTH - EDGE);
    let y = if flip_up { Along::Bottom(window.1 - anchor.y + MENU_GAP) } else { Along::Top(bottom + MENU_GAP) };
    Spot { x: Across::Left(left), y, width: PANEL_WIDTH }
}

// ------------ Looks ------------
// The field's two gradients (white to the pure hue across, black up from the bottom) under a faint hairline, the
// rainbow strip, a thumb (a white-rimmed dot in a dark ring with its shadow), and the preset swatches.

// Returns a left to right gradient between two colours.
fn across(from: Color, to: Color) -> Fill {
    Fill::Linear { angle: 90.0, stops: vec![(0.0, from), (1.0, to)] }
}

// Returns the rainbow gradient of the hue strip.
fn rainbow() -> Fill {
    let hues = ["#ff0000", "#ffff00", "#00ff00", "#00ffff", "#0000ff", "#ff00ff", "#ff0000"];
    let stops = hues.iter().enumerate().map(|(at, hex)| (at as f32 / 6.0, color_of(hex))).collect();
    Fill::Linear { angle: 90.0, stops }
}

// Returns the black overlay that darkens the field towards its bottom, with its hairline.
fn shade() -> BoxLook {
    let fill = Fill::Linear { angle: 0.0, stops: vec![(0.0, black(1.0)), (1.0, black(0.0))] };
    let border = Some(Border { width: 1.0, color: white(0.1), sides: Sides::all(), dashed: false });
    BoxLook { fill, border, radius: Corners::all(RADIUS_TILE), shadows: Vec::new() }
}

// Returns a preset swatch, its rim thicker and white when it is the active colour.
fn swatch(color: Color, active: bool) -> BoxLook {
    let ring = if active { (2.0, white(1.0)) } else { (1.0, white(0.15)) };
    let border = Some(Border { width: ring.0, color: ring.1, sides: Sides::all(), dashed: false });
    BoxLook { fill: Fill::Solid(color), border, radius: Corners::all(RADIUS_SMALL), shadows: Vec::new() }
}

// Returns an absolutely placed style with the given inset and size.
fn absolute(inset: Edges<Dim>, size: (Dim, Dim)) -> Style {
    Style { position: Position::Absolute, inset, size, ..Style::default() }
}

// Returns input that lets presses pass through to what is under it.
fn still() -> Input {
    Input { hit: Hit::None, ..Input::default() }
}

struct Thumb {
    ring: NodeId,
    dot: NodeId,
}

// Plants a thumb, a white-rimmed dot in a dark shadowed ring.
fn plant_thumb(scene: &mut Scene, parent: NodeId) -> Thumb {
    let dark = Border { width: 1.0, color: black(0.35), sides: Sides::all(), dashed: false };
    let drop = Shadow { dx: 0.0, dy: 2.0, blur: 8.0, spread: 0.0, color: black(0.45), inset: false };
    let look = BoxLook { fill: Fill::None, border: Some(dark), radius: Corners::all(RING / 2.0), shadows: vec![drop] };
    let ring = scene.add(parent, Content::Box(look));
    let corner = Edges { top: Dim::Px(0.0), left: Dim::Px(0.0), ..Edges::all(Dim::Auto) };
    scene.set_style(ring, absolute(corner, (Dim::Px(RING), Dim::Px(RING))));
    let rim = Border { width: 2.5, color: white(1.0), sides: Sides::all(), dashed: false };
    let dot =
        scene.add(ring, Content::Box(BoxLook { border: Some(rim), radius: Corners::all(9.0), ..BoxLook::default() }));
    scene.set_style(dot, absolute(Edges::all(Dim::Px(1.0)), (Dim::Auto, Dim::Auto)));
    for node in [ring, dot] {
        scene.set_input(node, still());
    }
    Thumb { ring, dot }
}

// Moves a thumb to a point and fills its dot with the given colour.
fn place_thumb(scene: &mut Scene, thumb: &Thumb, at: (f32, f32), fill: Color) {
    scene.set(thumb.ring, Property::OffsetX, at.0 - RING / 2.0);
    scene.set(thumb.ring, Property::OffsetY, at.1 - RING / 2.0);
    let rim = Border { width: 2.5, color: white(1.0), sides: Sides::all(), dashed: false };
    let look = BoxLook { fill: Fill::Solid(fill), border: Some(rim), radius: Corners::all(9.0), shadows: Vec::new() };
    scene.set_content(thumb.dot, Content::Box(look));
}

// Returns where the field thumb sits for a colour's saturation and brightness.
fn field_spot(hsv: Hsv) -> (f32, f32) {
    (hsv.s as f32 * INNER, (1.0 - hsv.v as f32) * FIELD_H)
}

// Returns where the hue thumb sits on the strip for a colour's hue.
fn hue_spot(hsv: Hsv) -> (f32, f32) {
    (hsv.h as f32 / 360.0 * HUE_W, HUE_H / 2.0)
}

// ------------ The Pop-out ------------
// A dialog panel that opens with the focus on the field; the hex box applies its draft on Enter or losing focus.
// Escape stops the eyedropper but keeps the pop-out, otherwise Escape, a press outside or a scroll closes it.

#[derive(Clone, Debug, PartialEq)]
pub struct ColorProps {
    pub anchor: NodeId,
    pub value: String,
    pub presets: Vec<String>,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ColorOut {
    Changed(String),
    Closed,
    Gone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dragging {
    Field,
    Hue,
}

struct Preset {
    node: NodeId,
    hex: String,
    check: Option<NodeId>,
}

pub struct ColorPopover {
    panel: DropPanel,
    props: ColorProps,
    original: String,
    hex: String,
    hsv: Hsv,
    draft: Option<String>,
    field: NodeId,
    field_thumb: Thumb,
    hue: NodeId,
    hue_thumb: Thumb,
    revert_tip: Hint,
    revert: NodeId,
    revert_icon: NodeId,
    current: NodeId,
    hex_box: NodeId,
    hex_field: NodeId,
    dropper_tip: Hint,
    dropper: NodeId,
    dropper_icon: NodeId,
    grid: NodeId,
    presets: Vec<Preset>,
    dragging: Option<Dragging>,
    picking: bool,
    loupe: Option<Loupe>,
    typing: bool,
    revert_hovered: bool,
    dropper_hovered: bool,
}

const DROPPER_INK: Ink = Ink { rest: white(0.7), hover: white(1.0) };

impl ColorPopover {
    // Opens the pop-out beside its swatch with the focus on the field, or nothing without room.
    pub fn open(cx: &mut Cx, props: ColorProps) -> Option<ColorPopover> {
        let client = window::client(cx.ui, cx.window);
        let anchor = cx.scene()?.exact_bounds(props.anchor)?;
        let spot = color_spot(anchor, (client.w, client.h));
        let drop =
            DropProps { role: PanelRole::Dialog, label: Some(props.label.clone()), spot, anchor: Some(props.anchor) };
        let panel = DropPanel::open(cx, drop)?;
        let scene = cx.scene()?;
        let column = scene.add(panel.body(), Content::Group);
        let padding = Edges::all(12.0);
        scene.set_style(column, Style { direction: Direction::Column, padding, gap: (0.0, 12.0), ..flow() });
        let (field, field_thumb) = plant_field(scene, column);
        let (hue, hue_thumb) = plant_hue(scene, column);
        let row = scene.add(column, Content::Group);
        scene.set_style(row, Style { direction: Direction::Row, align: Align::Center, gap: (8.0, 0.0), ..flow() });
        let revert_tip = Hint::plant(cx, row, HintProps::default());
        let scene = cx.scene()?;
        let (revert, revert_icon, current) = plant_swatch(scene, revert_tip.node);
        let (hex_box, hex_field) = plant_hex(scene, row);
        let tip =
            HintProps { tip: Some(text::t("ui.colorPicker.eyedropper")), placement: Placement::Bottom, wrap: None };
        let mut dropper_tip = Hint::plant(cx, row, tip);
        let scene = cx.scene()?;
        let (dropper, dropper_icon) = plant_dropper(scene, dropper_tip.node);
        dropper_tip.focus_with(dropper);
        let grid = plant_presets(scene, column);
        let mut picker = ColorPopover {
            panel,
            original: props.value.clone(),
            hex: props.value.clone(),
            hsv: hex_to_hsv(&props.value),
            props,
            draft: None,
            field,
            field_thumb,
            hue,
            hue_thumb,
            revert_tip,
            revert,
            revert_icon,
            current,
            hex_box,
            hex_field,
            dropper_tip,
            dropper,
            dropper_icon,
            grid,
            presets: Vec::new(),
            dragging: None,
            picking: false,
            loupe: None,
            typing: false,
            revert_hovered: false,
            dropper_hovered: false,
        };
        picker.revert_tip.focus_with(picker.revert);
        picker.lay_presets(scene);
        picker.paint(scene);
        picker.retip(cx);
        refocus(cx, picker.field);
        Some(picker)
    }

    // Follows a new value or preset list from the caller and redraws.
    pub fn set(&mut self, cx: &mut Cx, props: ColorProps) {
        if props == self.props {
            return;
        }
        let presets = props.presets != self.props.presets;
        if props.value != self.hex {
            (self.hex, self.hsv) = (props.value.clone(), hex_to_hsv(&props.value));
        }
        self.props = props;
        if let Some(scene) = cx.scene() {
            if presets {
                self.lay_presets(scene);
            }
            self.paint(scene);
        }
        self.retip(cx);
    }

    // Tells whether the pop-out is fading out.
    pub fn closing(&self) -> bool {
        self.panel.closing()
    }

    // Stops the eyedropper, hides the tooltips and starts closing the pop-out.
    pub fn close(&mut self, cx: &mut Cx) {
        self.stop_picking(cx);
        self.hush(cx);
        self.panel.close(cx);
    }

    // Handles the pop-out's input and returns a colour change, a close or that it has gone.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ColorOut> {
        self.revert_tip.event(cx, event);
        self.dropper_tip.event(cx, event);
        if let Some(out) = self.take(cx, event) {
            return Some(out);
        }
        match self.panel.event(cx, event)? {
            PanelOut::Dismissed => {
                let inside = cx.scene().and_then(|scene| focus::focused(scene)).is_some_and(|node| self.holds(node));
                self.close(cx);
                if inside {
                    refocus(cx, self.props.anchor);
                }
                Some(ColorOut::Closed)
            }
            PanelOut::Gone => Some(ColorOut::Gone),
        }
    }

    // Stops the eyedropper and removes the pop-out at once.
    pub fn remove(mut self, cx: &mut Cx) {
        self.stop_picking(cx);
        self.hush(cx);
        self.panel.remove(cx);
    }

    // Hides both tooltips.
    fn hush(&mut self, cx: &mut Cx) {
        for tip in [&mut self.revert_tip, &mut self.dropper_tip] {
            tip.set(cx, HintProps { tip: None, placement: Placement::Bottom, wrap: None });
        }
    }

    // Routes focus, drags, keys, hex edits, hover and presses to their handlers.
    fn take(&mut self, cx: &mut Cx, event: &Event) -> Option<ColorOut> {
        match event {
            Event::Focus { node, .. } => self.focus_moved(cx, *node),
            Event::Drag { node, phase, x, y } => self.dragged(cx, *node, *phase, (*x, *y)),
            Event::Key(key) if key.down => self.keyed(cx, key),
            Event::Edited { node } if *node == self.hex_field => {
                self.draft = cx.scene().map(|scene| field::value(scene, self.hex_field));
                None
            }
            Event::Submit { node } if *node == self.hex_field => self.commit(cx),
            Event::Hover { node, on } => {
                self.hovered(cx, *node, *on);
                None
            }
            _ => self.pressed(cx, event),
        }
    }

    // Tells whether a node belongs to the pop-out.
    fn holds(&self, node: NodeId) -> bool {
        let own = [self.panel.glass, self.field, self.hue, self.revert, self.hex_field, self.dropper];
        own.contains(&node) || self.presets.iter().any(|preset| preset.node == node)
    }

    // Lights the hex box while it has the focus and applies the typed draft when it loses it.
    fn focus_moved(&mut self, cx: &mut Cx, node: Option<NodeId>) -> Option<ColorOut> {
        let was_typing = std::mem::replace(&mut self.typing, node == Some(self.hex_field));
        if let Some(scene) = cx.scene() {
            let line = if self.typing { white(0.3) } else { white(0.1) };
            scene.set_content(self.hex_box, Content::Box(plate(black(0.3), Some((line, false)), RADIUS_TILE)));
        }
        if was_typing && !self.typing {
            self.commit(cx)
        } else {
            None
        }
    }

    // Moves the colour while the field or strip is dragged, or follows the eyedropper's drag.
    fn dragged(&mut self, cx: &mut Cx, node: NodeId, phase: Phase, at: (f32, f32)) -> Option<ColorOut> {
        if node == self.dropper && self.picking {
            return match phase {
                Phase::End => self.pick_screen(cx),
                Phase::Cancel => {
                    self.stop_picking(cx);
                    None
                }
                Phase::Start | Phase::Move => {
                    self.follow_loupe(cx, Some(at));
                    None
                }
            };
        }
        let which = if node == self.field {
            Dragging::Field
        } else if node == self.hue {
            Dragging::Hue
        } else {
            return None;
        };
        let thumb = if which == Dragging::Field { self.field_thumb.ring } else { self.hue_thumb.ring };
        match phase {
            Phase::Start | Phase::Move => {
                if self.dragging != Some(which) {
                    self.dragging = Some(which);
                    if let Some(scene) = cx.scene() {
                        scene.animate(thumb, &[(Property::Scale, DRAG_SCALE)], assets::css(DRAG_MS));
                    }
                }
                let scene = cx.scene()?;
                let bounds = scene.bounds(node)?;
                let fraction = |at: f32, low: f32, length: f32| ((at - low) / length.max(1.0)).clamp(0.0, 1.0) as f64;
                let (x, y) = (fraction(at.0, bounds.x, bounds.w), fraction(at.1, bounds.y, bounds.h));
                let next = match which {
                    Dragging::Field => Hsv { s: x, v: 1.0 - y, ..self.hsv },
                    Dragging::Hue => Hsv { h: (x * 360.0).min(359.9), ..self.hsv },
                };
                self.apply(scene, next)
            }
            Phase::End | Phase::Cancel => {
                self.dragging = None;
                if let Some(scene) = cx.scene() {
                    scene.animate(thumb, &[(Property::Scale, 1.0)], assets::css(DRAG_MS));
                }
                None
            }
        }
    }

    // Steps the field or hue with the arrows, or stops the eyedropper on Escape.
    fn keyed(&mut self, cx: &mut Cx, key: &Key) -> Option<ColorOut> {
        if self.picking {
            if key.vk == VK_ESCAPE {
                self.stop_picking(cx);
            }
            return None;
        }
        let scene = cx.scene()?;
        let focused = focus::focused(scene)?;
        let shift = key.mods.shift;
        let (dx, dy) = match key.vk {
            VK_LEFT => (-1.0, 0.0),
            VK_RIGHT => (1.0, 0.0),
            VK_UP => (0.0, 1.0),
            VK_DOWN => (0.0, -1.0),
            _ => return None,
        };
        let next = if focused == self.field {
            let step = if shift { 0.1 } else { 0.01 };
            Hsv { s: (self.hsv.s + dx * step).clamp(0.0, 1.0), v: (self.hsv.v + dy * step).clamp(0.0, 1.0), ..self.hsv }
        } else if focused == self.hue {
            let step = if shift { 10.0 } else { 1.0 };
            let turn = if dx != 0.0 { dx } else { dy };
            Hsv { h: (self.hsv.h + turn * step + 360.0) % 360.0, ..self.hsv }
        } else {
            return None;
        };
        self.apply(scene, next)
    }

    // Shows hover on the revert swatch, the eyedropper and the presets.
    fn hovered(&mut self, cx: &mut Cx, node: NodeId, on: bool) {
        let Some(scene) = cx.scene() else {
            return;
        };
        if node == self.revert {
            self.revert_hovered = on;
            self.paint_revert(scene);
        } else if node == self.dropper {
            self.dropper_hovered = on;
            let fade = assets::css(HOVER_MS);
            scene.animate(self.dropper_icon, &[(Property::Opacity, DROPPER_INK.opacity(on))], fade);
        } else if self.presets.iter().any(|preset| preset.node == node) {
            scene.animate(node, &[(Property::Scale, if on { 1.1 } else { 1.0 })], assets::css(HOVER_MS));
        }
    }

    // Handles presses on revert, the eyedropper and the presets.
    fn pressed(&mut self, cx: &mut Cx, event: &Event) -> Option<ColorOut> {
        if self.original != self.hex && activated(cx, self.revert, event) {
            let scene = cx.scene()?;
            return self.apply_hex(scene, self.original.clone());
        }
        if !self.picking && activated(cx, self.dropper, event) {
            self.picking = true;
            input::capture(cx.ui, cx.window, self.dropper);
            let client = window::client(cx.ui, cx.window);
            let at = input::pointer(cx.ui, cx.window);
            let scene = cx.scene()?;
            scene.set_input(self.dropper, Input { cursor: Cursor::Crosshair, ..pressable(Focus::Stop, false) });
            focus::capture_keys(scene, true);
            self.loupe = Some(Loupe::open(scene, client));
            self.follow_loupe(cx, at);
            return None;
        }
        let at = (0..self.presets.len()).find(|at| activated(cx, self.presets[*at].node, event))?;
        let hex = self.presets[at].hex.clone();
        let scene = cx.scene()?;
        self.apply_hex(scene, hex)
    }

    // Stops the eyedropper and applies the screen colour under the pointer.
    fn pick_screen(&mut self, cx: &mut Cx) -> Option<ColorOut> {
        self.stop_picking(cx);
        let hex = screen_pixel().and_then(|hex| parse_hex(&hex))?;
        let scene = cx.scene()?;
        self.apply_hex(scene, hex)
    }

    // Ends the eyedropper, releasing the pointer and keys and closing the loupe; safe to call twice.
    fn stop_picking(&mut self, cx: &mut Cx) {
        if !std::mem::take(&mut self.picking) {
            return;
        }
        input::release(cx.ui, cx.window);
        if let Some(scene) = cx.scene() {
            scene.set_input(self.dropper, pressable(Focus::Stop, false));
            focus::capture_keys(scene, false);
            if let Some(loupe) = self.loupe.take() {
                loupe.close(scene);
            }
        }
    }

    // Moves the loupe next to the pointer.
    fn follow_loupe(&mut self, cx: &mut Cx, at: Option<(f32, f32)>) {
        let client = window::client(cx.ui, cx.window);
        let (Some(loupe), Some(at), Some(scene)) = (self.loupe.as_mut(), at, cx.scene()) else {
            return;
        };
        loupe.follow(scene, at, (client.w, client.h));
    }

    // Applies the typed hex draft, or shows the current colour again when it is not valid.
    fn commit(&mut self, cx: &mut Cx) -> Option<ColorOut> {
        let draft = self.draft.take()?;
        let scene = cx.scene()?;
        match parse_hex(&draft) {
            Some(hex) => self.apply_hex(scene, hex),
            None => {
                self.paint(scene);
                None
            }
        }
    }

    // Takes a new hue, saturation and value, redraws and reports it if it differs from the value.
    fn apply(&mut self, scene: &mut Scene, hsv: Hsv) -> Option<ColorOut> {
        let hex = hsv_to_hex(hsv);
        (self.hex, self.hsv, self.draft) = (hex.clone(), hsv, None);
        self.paint(scene);
        (hex != self.props.value).then_some(ColorOut::Changed(hex))
    }

    // Takes a new hex colour, redraws and reports it if it differs from the value.
    fn apply_hex(&mut self, scene: &mut Scene, hex: String) -> Option<ColorOut> {
        (self.hsv, self.hex, self.draft) = (hex_to_hsv(&hex), hex.clone(), None);
        self.paint(scene);
        (hex != self.props.value).then_some(ColorOut::Changed(hex))
    }

    // ------------ Drawing The State ------------
    // Everything that shows the colour: the field's hue, both thumbs, the before and after halves, the hex text
    // when no draft is being typed, the active preset, and what a screen reader is told about the two sliders.

    // Draws the current colour into the field, thumbs, swatch, hex text, presets and spoken values.
    fn paint(&mut self, scene: &mut Scene) {
        let pure = hsv_to_hex(Hsv { h: self.hsv.h, s: 1.0, v: 1.0 });
        let colour = color_of(&self.hex);
        scene.set_content(
            self.field,
            Content::Box(BoxLook { fill: across(white(1.0), color_of(&pure)), ..field_look() }),
        );
        place_thumb(scene, &self.field_thumb, field_spot(self.hsv), colour);
        place_thumb(scene, &self.hue_thumb, hue_spot(self.hsv), color_of(&pure));
        scene.set_content(self.current, Content::Box(plate(colour, None, 0.0)));
        if self.draft.is_none() {
            field::set_value(scene, self.hex_field, &self.hex.trim_start_matches('#').to_uppercase());
        }
        let label = Arg::Text(self.props.label.clone());
        let saturation = Arg::Number((self.hsv.s * 100.0).round());
        let brightness = Arg::Number((self.hsv.v * 100.0).round());
        let told = text::tv("ui.colorPicker.fieldValue", &[("saturation", saturation), ("brightness", brightness)]);
        let name = text::tv("ui.colorPicker.field", &[("label", label.clone())]);
        scene.set_access(self.field, Access { value: Some(Value::Text(told)), ..Access::new(Role::Slider, &name) });
        let name = text::tv("ui.colorPicker.hue", &[("label", label.clone())]);
        let value = Value::Number { now: self.hsv.h.round(), min: 0.0, max: 360.0, step: 1.0 };
        scene.set_access(self.hue, Access { value: Some(value), ..Access::new(Role::Slider, &name) });
        let name = text::tv("ui.colorPicker.hex", &[("label", label)]);
        scene.set_access(self.hex_field, Access::new(Role::TextInput, &name));
        self.paint_revert(scene);
        for preset in &mut self.presets {
            let active = preset.hex == self.hex;
            scene.set_content(preset.node, Content::Box(swatch(color_of(&preset.hex), active)));
            let name = text::tv("ui.colorPicker.usePreset", &[("color", Arg::Text(preset.hex.to_uppercase()))]);
            scene.set_access(preset.node, Access { checked: Some(active), ..Access::new(Role::Button, &name) });
            match (active, preset.check) {
                (true, None) => preset.check = Some(plant_check(scene, preset.node, ink_for(&preset.hex))),
                (false, Some(check)) => {
                    scene.remove(check);
                    preset.check = None;
                }
                _ => {}
            }
        }
    }

    // Draws the original colour half and shows its undo icon only on hover after a change.
    fn paint_revert(&self, scene: &mut Scene) {
        let changed = self.original != self.hex;
        scene.set_content(self.revert, Content::Box(plate(color_of(&self.original), None, 0.0)));
        let cursor = if changed { Cursor::Pointer } else { Cursor::Default };
        scene.set_input(self.revert, Input { cursor, ..pressable(Focus::Stop, !changed) });
        scene.set_access(self.revert, Access::new(Role::Button, &text::t("ui.colorPicker.revert")));
        scene.set_content(self.revert_icon, Content::Path(glyph(UNDO_2, ink_for(&self.original))));
        let shown = if changed && self.revert_hovered { 0.9 } else { 0.0 };
        scene.animate(self.revert_icon, &[(Property::Opacity, shown)], assets::css(HOVER_MS));
    }

    // Shows the revert tooltip only once the colour has changed.
    fn retip(&mut self, cx: &mut Cx) {
        if self.panel.closing() {
            return;
        }
        let tip = (self.original != self.hex).then(|| text::t("ui.colorPicker.revertHint"));
        self.revert_tip.set(cx, HintProps { tip, placement: Placement::Bottom, wrap: None });
    }

    // Replants the preset swatches from the caller's list.
    fn lay_presets(&mut self, scene: &mut Scene) {
        for preset in self.presets.drain(..) {
            scene.remove(preset.node);
        }
        for hex in &self.props.presets {
            let node = scene.add(self.grid, Content::Box(swatch(color_of(hex), false)));
            let middle = Align::Center;
            scene.set_style(node, Style { aspect: Some(1.0), align: middle, justify: middle, ..flow() });
            scene.set_input(node, pressable(Focus::Stop, false));
            let states = States { hover: None, press: None, press_scale: Some(0.95), ms: HOVER_MS };
            scene.set_states(node, states);
            self.presets.push(Preset { node, hex: hex.clone(), check: None });
        }
    }
}

// Returns the rounded box of the saturation and brightness field.
fn field_look() -> BoxLook {
    BoxLook { radius: Corners::all(RADIUS_TILE), ..BoxLook::default() }
}

// Plants the saturation and brightness field with its shade and thumb.
fn plant_field(scene: &mut Scene, parent: NodeId) -> (NodeId, Thumb) {
    let field = scene.add(parent, Content::Box(field_look()));
    scene.set_style(field, Style { size: (Dim::Auto, Dim::Px(FIELD_H)), ..flow() });
    scene.set_input(
        field,
        Input { hit: Hit::Box, focus: Focus::Stop, cursor: Cursor::Crosshair, drag: true, ..Input::default() },
    );
    focus::set_ring(scene, field, Some(focus::Ring { color: white(0.6), offset: 0.0 }));
    let shaded = scene.add(field, Content::Box(shade()));
    scene.set_style(shaded, absolute(Edges::all(Dim::Px(0.0)), (Dim::Auto, Dim::Auto)));
    scene.set_input(shaded, still());
    let thumb = plant_thumb(scene, field);
    (field, thumb)
}

// Plants the hue strip with its thumb.
fn plant_hue(scene: &mut Scene, parent: NodeId) -> (NodeId, Thumb) {
    let look = BoxLook { fill: rainbow(), radius: super::pill(HUE_H), ..BoxLook::default() };
    let hue = scene.add(parent, Content::Box(look));
    let margin = Edges { top: Dim::Px(0.0), right: Dim::Px(9.0), bottom: Dim::Px(0.0), left: Dim::Px(9.0) };
    scene.set_style(hue, Style { size: (Dim::Auto, Dim::Px(HUE_H)), margin, ..flow() });
    scene.set_input(
        hue,
        Input { hit: Hit::Box, focus: Focus::Stop, cursor: Cursor::Pointer, drag: true, ..Input::default() },
    );
    focus::set_ring(scene, hue, Some(focus::Ring { color: white(0.6), offset: 0.0 }));
    let thumb = plant_thumb(scene, hue);
    (hue, thumb)
}

// Plants the before and after swatch, the before half acting as the revert button.
fn plant_swatch(scene: &mut Scene, hint: NodeId) -> (NodeId, NodeId, NodeId) {
    scene.set_style(hint, Style { align: Align::Center, shrink: 0.0, ..flow() });
    let frame = scene.add(hint, Content::Group);
    let size = (Dim::Px(46.0), Dim::Px(34.0));
    scene.set_style(frame, Style { direction: Direction::Row, size, shrink: 0.0, ..flow() });
    scene.set_clip(frame, Clip::Rounded(Corners::all(RADIUS_TILE)));
    let revert = scene.add(frame, plain_box());
    let middle = Align::Center;
    scene.set_style(revert, Style { grow: 1.0, basis: Dim::Px(0.0), align: middle, justify: middle, ..flow() });
    let icon = plant_icon(scene, revert, Icon { shape: UNDO_2, size: 12.0, spin: false }, white(1.0));
    scene.set_input(icon, still());
    scene.set(icon, Property::Opacity, 0.0);
    let current = scene.add(frame, plain_box());
    scene.set_style(current, Style { grow: 1.0, basis: Dim::Px(0.0), ..flow() });
    scene.set_input(current, still());
    (revert, icon, current)
}

// Plants the hex box with its hash sign and seven-character field.
fn plant_hex(scene: &mut Scene, row: NodeId) -> (NodeId, NodeId) {
    let hex_box = scene.add(row, Content::Box(plate(black(0.3), Some((white(0.1), false)), RADIUS_TILE)));
    let style = Style {
        direction: Direction::Row,
        align: Align::Center,
        gap: (2.0, 0.0),
        padding: Edges { top: 0.0, right: 11.0, bottom: 0.0, left: 11.0 },
        size: (Dim::Auto, Dim::Px(34.0)),
        grow: 1.0,
        min: (Dim::Px(0.0), Dim::Auto),
        ..flow()
    };
    scene.set_style(hex_box, style);
    let hash = scene.add(hex_box, Content::Text(label("#", HEX_FONT, white(0.4))));
    scene.set_style(hash, flow());
    let mut text = label("", HEX_FONT, white(1.0));
    text.upper = true;
    let look = FieldLook {
        text,
        placeholder: String::new(),
        placeholder_color: white(0.3),
        caret: white(1.0),
        selection: SELECTION,
        mask: false,
        max_len: Some(7),
        digits: false,
        hidden: false,
    };
    let field = scene.add(hex_box, Content::Field(look));
    scene.set_style(field, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    scene.set_input(field, INPUT);
    (hex_box, field)
}

// Plants the eyedropper button with its pipette icon.
fn plant_dropper(scene: &mut Scene, hint: NodeId) -> (NodeId, NodeId) {
    scene.set_style(hint, Style { align: Align::Center, shrink: 0.0, ..flow() });
    let rest = plate(white(0.04), Some((white(0.1), false)), RADIUS_TILE);
    let hover = plate(white(0.1), Some((white(0.1), false)), RADIUS_TILE);
    let button = scene.add(hint, Content::Box(rest.clone()));
    let middle = Align::Center;
    let side = (Dim::Px(34.0), Dim::Px(34.0));
    scene.set_style(button, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
    scene.set_input(button, pressable(Focus::Stop, false));
    scene.set_states(button, lit(&rest, hover, Some(0.95)));
    scene.set_access(button, Access::new(Role::Button, &text::t("ui.colorPicker.eyedropper")));
    let icon = plant_icon(scene, button, Icon { shape: PIPETTE, size: 14.0, spin: false }, DROPPER_INK.drawn(false));
    scene.set(icon, Property::Opacity, DROPPER_INK.opacity(false));
    scene.set_input(icon, still());
    (button, icon)
}

// Plants the presets heading and the eight-column grid the swatches go in.
fn plant_presets(scene: &mut Scene, column: NodeId) -> NodeId {
    let section = scene.add(column, Content::Group);
    scene.set_style(section, Style { direction: Direction::Column, gap: (0.0, 7.0), ..flow() });
    let mut heading = label(&text::t("ui.colorPicker.presets"), super::sans(10.5, 500), white(0.45));
    (heading.upper, heading.tracking_em) = (true, 0.6 / 10.5);
    let title = scene.add(section, Content::Text(heading));
    scene.set_style(title, flow());
    let grid = scene.add(section, Content::Group);
    let columns = Columns::Count(8);
    scene.set_style(grid, Style { display: Display::Grid, columns, gap: (6.0, 6.0), ..flow() });
    grid
}

// Plants the check mark on the active preset in the ink that reads on it.
fn plant_check(scene: &mut Scene, swatch: NodeId, ink: Color) -> NodeId {
    let look = PathLook {
        shape: Shape::Icon(CHECK),
        view: (24.0, 24.0),
        stroke: Some((3.0, ink)),
        fill: None,
        round: true,
        fixed_stroke: false,
    };
    let check = scene.add(swatch, Content::Path(look));
    scene.set_style(check, Style { size: (Dim::Px(12.0), Dim::Px(12.0)), shrink: 0.0, ..flow() });
    scene.set_input(check, still());
    check
}

// ------------ Loupe ------------
// The eyedropper's magnifier: the 11 by 11 screen pixels around the pointer, each an 8 px cell in a round frame
// beside the pointer, the middle one outlined. It never takes the pointer and sits clear of the pixels it reads.

const GRID: usize = 11;
const CELL: f32 = 8.0;
const SIDE: f32 = GRID as f32 * CELL;
const AWAY: f32 = 16.0;

// Returns an absolutely placed square style at the given spot and size.
fn loupe_absolute(x: f32, y: f32, size: f32) -> Style {
    let inset = Edges { top: Dim::Px(y), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Px(x) };
    Style { position: Position::Absolute, inset, size: (Dim::Px(size), Dim::Px(size)), ..Style::default() }
}

// Returns a solid border on all sides with the given width and colour.
fn line(width: f32, color: Color) -> Option<Border> {
    Some(Border { width, color, sides: Sides::all(), dashed: false })
}

// Returns the box of one loupe cell filled with a pixel's colour.
fn cell_look(color: Color) -> BoxLook {
    BoxLook { fill: Fill::Solid(color), ..BoxLook::default() }
}

// Places the loupe beside the pointer, clear of the pixels it reads and inside the window.
fn spot(pointer: (f32, f32), window: (f32, f32)) -> Rect {
    let around = Rect { x: pointer.0 - AWAY, y: pointer.1 - AWAY, w: 2.0 * AWAY, h: 2.0 * AWAY };
    layer::anchor(around, (SIDE, SIDE), window, Place::Cursor, EDGE).0
}

// Turns a captured screen pixel into an opaque colour.
fn pixel_color(pixel: u32) -> Color {
    Color { r: (pixel >> 16) as u8, g: (pixel >> 8) as u8, b: pixel as u8, a: 1.0 }
}

// Copies the 11 by 11 screen pixels around the pointer, or nothing when the copy fails.
fn grab() -> Option<Vec<Color>> {
    let side = GRID as i32;
    let mut bits = vec![0u32; GRID * GRID];
    let mut at = POINT { x: 0, y: 0 };
    let read = unsafe {
        if GetCursorPos(&mut at) == 0 {
            return None;
        }
        let screen = GetDC(std::ptr::null_mut());
        if screen.is_null() {
            return None;
        }
        let memory = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, side, side);
        let mut read = 0;
        if !memory.is_null() && !bitmap.is_null() {
            let old = SelectObject(memory, bitmap);
            let copied = BitBlt(memory, 0, 0, side, side, screen, at.x - side / 2, at.y - side / 2, SRCCOPY) != 0;
            SelectObject(memory, old);
            if copied {
                let header = BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: side,
                    biHeight: -side,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..BITMAPINFOHEADER::default()
                };
                let mut info = BITMAPINFO { bmiHeader: header, ..BITMAPINFO::default() };
                let lines = side as u32;
                read = GetDIBits(memory, bitmap, 0, lines, bits.as_mut_ptr().cast(), &mut info, DIB_RGB_COLORS);
            }
        }
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        if !memory.is_null() {
            DeleteDC(memory);
        }
        ReleaseDC(std::ptr::null_mut(), screen);
        read
    };
    (read == side).then(|| bits.into_iter().map(pixel_color).collect())
}

// ------------ The Magnifier ------------
// Opened in its own layer at the tooltip level when picking starts, moved and refilled on every pointer move, and
// closed when picking stops.

pub struct Loupe {
    layer: LayerId,
    frame: NodeId,
    cells: Vec<NodeId>,
}

impl Loupe {
    // Opens the loupe in its own layer at the tooltip level, out of sight until it follows.
    pub fn open(scene: &mut Scene, client: Rect) -> Loupe {
        let (layer, group) = layer::open_layer(scene, Z_TOOLTIP, Dismiss::default());
        scene.set_rect(group, client);
        scene.set_input(group, Input { hit: Hit::None, ..Input::default() });
        let round = Corners::all(SIDE / 2.0);
        let shadows = SHADOW_LG.to_vec();
        let look = BoxLook { fill: Fill::Solid(black(1.0)), radius: round, shadows, ..BoxLook::default() };
        let frame = scene.add(group, Content::Box(look));
        scene.set_style(frame, loupe_absolute(-SIDE - 2.0 * EDGE, -SIDE - 2.0 * EDGE, SIDE));
        scene.set_clip(frame, Clip::Rounded(round));
        let mut cells = Vec::with_capacity(GRID * GRID);
        for at in 0..GRID * GRID {
            let cell = scene.add(frame, Content::Box(cell_look(black(1.0))));
            scene.set_style(cell, loupe_absolute((at % GRID) as f32 * CELL, (at / GRID) as f32 * CELL, CELL));
            cells.push(cell);
        }
        let middle = (GRID / 2) as f32 * CELL;
        let outline = BoxLook { border: line(1.0, white(1.0)), ..BoxLook::default() };
        let mark = scene.add(frame, Content::Box(outline));
        scene.set_style(mark, loupe_absolute(middle, middle, CELL));
        let rim = BoxLook { border: line(2.0, white(0.9)), radius: round, ..BoxLook::default() };
        let rim = scene.add(frame, Content::Box(rim));
        scene.set_style(rim, loupe_absolute(0.0, 0.0, SIDE));
        Loupe { layer, frame, cells }
    }

    // Moves the loupe beside the pointer and refills its cells from the screen.
    pub fn follow(&mut self, scene: &mut Scene, pointer: (f32, f32), window: (f32, f32)) {
        let at = spot(pointer, window);
        scene.set_style(self.frame, loupe_absolute(at.x, at.y, SIDE));
        let Some(pixels) = grab() else {
            return;
        };
        for (cell, color) in self.cells.iter().zip(pixels) {
            scene.set_content(*cell, Content::Box(cell_look(color)));
        }
    }

    // Closes the loupe's layer.
    pub fn close(self, scene: &mut Scene) {
        layer::close_layer(scene, self.layer);
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::views::{hairline, GLASS_BORDER};

    use super::*;

    // ------------ Popover Menu Tests ------------
    // The menu's flip and edges, the pane's insets and dismissal, the arrow rule, and the row and tile looks of
    // PopoverMenu.tsx.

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
        assert_eq!(fold_style(Dim::Px(0.0), false, false).display, Display::None);
        assert_eq!(fold_style(Dim::Auto, true, false).size, (Dim::Auto, Dim::Auto));
        assert_eq!(fold_style(Dim::Px(40.0), true, true).justify, Align::End);
    }

    // ------------ Tooltip Tests ------------
    // Placement sides and bud corners, the window margin, the pointer's box and hit test, the bubble's look, and an
    // icon button's tip falling back to its label.

    #[test]
    fn each_placement_keeps_the_gap_and_buds_from_the_side_facing_the_anchor() {
        assert_eq!(place_of(Placement::Right), Place::Right(12.0));
        assert_eq!(place_of(Placement::Left), Place::Left(12.0));
        assert_eq!(place_of(Placement::Bottom), Place::Below(12.0));
        assert_eq!(place_of(Placement::Cursor), Place::Cursor);
        assert_eq!(origin_of(Place::Right(12.0)), (0.0, 0.5));
        assert_eq!(origin_of(Place::Left(12.0)), (1.0, 0.5));
        assert_eq!(origin_of(Place::Below(12.0)), (0.5, 0.0));
        assert_eq!(origin_of(Place::Above(12.0)), (0.5, 1.0));
        assert_eq!(origin_of(Place::Cursor), (0.0, 0.0));
        assert_eq!(Placement::default(), Placement::Bottom);
    }

    #[test]
    fn the_cursor_placement_sits_a_gap_from_the_pointer_and_flips_near_the_edge() {
        let pointer = around((300.0, 200.0));
        assert_eq!(pointer, Rect { x: 288.0, y: 188.0, w: 24.0, h: 24.0 });
        let (rect, placed) = layer::anchor(pointer, (80.0, 30.0), (1000.0, 700.0), Place::Cursor, EDGE);
        assert_eq!((rect.x, rect.y, placed), (312.0, 212.0, Place::Cursor));
        let near = around((980.0, 690.0));
        let (rect, _) = layer::anchor(near, (80.0, 30.0), (1000.0, 700.0), Place::Cursor, EDGE);
        assert_eq!((rect.x, rect.y), (888.0, 648.0));
    }

    #[test]
    fn the_side_placements_never_flip_and_are_kept_inside_the_window() {
        let window = (1000.0, 700.0);
        let (edge, tip) = (Rect { x: 960.0, y: 300.0, w: 30.0, h: 30.0 }, (120.0, 30.0));
        assert_eq!(fixed(edge, tip, window, Placement::Right), Rect { x: 872.0, y: 300.0, w: 120.0, h: 30.0 });
        let side = Rect { x: 4.0, ..edge };
        assert_eq!(fixed(side, tip, window, Placement::Left).x, 8.0);
        let low = Rect { x: 400.0, y: 680.0, w: 40.0, h: 16.0 };
        assert_eq!(fixed(low, (80.0, 30.0), window, Placement::Bottom), Rect { x: 380.0, y: 662.0, w: 80.0, h: 30.0 });
        let free = Rect { x: 100.0, y: 100.0, w: 40.0, h: 20.0 };
        assert_eq!(fixed(free, (60.0, 30.0), window, Placement::Right), Rect { x: 152.0, y: 95.0, w: 60.0, h: 30.0 });
        assert_eq!(fixed(free, (60.0, 30.0), window, Placement::Left), Rect { x: 28.0, y: 95.0, w: 60.0, h: 30.0 });
        assert_eq!(fixed(free, (60.0, 30.0), window, Placement::Bottom), Rect { x: 90.0, y: 132.0, w: 60.0, h: 30.0 });
    }

    #[test]
    fn the_pointer_counts_as_over_the_anchor_on_its_edges() {
        let anchor = Rect { x: 10.0, y: 20.0, w: 30.0, h: 40.0 };
        assert!(contains(anchor, (10.0, 20.0)) && contains(anchor, (40.0, 60.0)) && contains(anchor, (25.0, 30.0)));
        assert!(!contains(anchor, (9.9, 30.0)) && !contains(anchor, (25.0, 60.1)));
    }

    #[test]
    fn the_bubble_is_the_nearly_opaque_tooltip_with_its_hairline_and_padding() {
        let look = bubble_look();
        assert_eq!((look.fill, look.radius), (Fill::Solid(TOOLTIP), Corners::all(7.0)));
        assert_eq!(look.border.map(|line| (line.width, line.color)), Some((1.0, white(0.1))));
        assert_eq!(look.shadows, SHADOW_LG.to_vec());
        let style = bubble_style(40.0, 50.0);
        assert_eq!((style.inset.left, style.inset.top), (Dim::Px(40.0), Dim::Px(50.0)));
        assert_eq!((style.position, style.inset.right), (Position::Absolute, Dim::Auto));
        assert_eq!((style.padding.left, style.padding.top), (11.0, 7.0));
    }

    #[test]
    fn an_icon_buttons_tip_is_its_label_unless_another_is_given() {
        let props = IconButtonProps { label: "Close".into(), ..IconButtonProps::default() };
        let below = HintProps { tip: Some("Close".into()), placement: Placement::Bottom, wrap: None };
        assert_eq!(tip_of(&props), below);
        let props = IconButtonProps { tip: Some("Close the overlay".into()), placement: Placement::Left, ..props };
        assert_eq!(tip_of(&props).tip.as_deref(), Some("Close the overlay"));
        assert_eq!(tip_of(&props).placement, Placement::Left);
        let look = IconLook::default();
        assert_eq!((look.side, look.radius, look.hover_fill), (28.0, 6.0, white(0.1)));
    }

    // ------------ Select Tests ------------
    // The list's flip, its height limits and the copied row, and type-to-jump as Select.tsx runs it.

    fn button(y: f32) -> Rect {
        Rect { x: 500.0, y, w: 180.0, h: 38.0 }
    }

    #[test]
    fn the_list_opens_over_its_button_and_flips_up_without_room_below() {
        let down = list_layout(button(100.0), (1000.0, 800.0), 4);
        assert_eq!(down.spot, Spot { x: Across::Right(320.0), y: Along::Top(100.0), width: 180.0 });
        assert_eq!((down.flip_up, down.row_h, down.max_h), (false, 36.0, 320.0));
        let up = list_layout(button(700.0), (1000.0, 800.0), 4);
        assert_eq!((up.flip_up, up.spot.y, up.max_h), (true, Along::Bottom(62.0), 320.0));
        let cramped = list_layout(button(100.0), (1000.0, 240.0), 20);
        assert_eq!((cramped.flip_up, cramped.max_h), (false, 74.0));
        let tiny = list_layout(button(30.0), (1000.0, 120.0), 20);
        assert_eq!((tiny.flip_up, tiny.max_h), (false, 66.0));
        let middle = list_layout(button(300.0), (1000.0, 600.0), 20);
        assert!(middle.flip_up);
        assert_eq!(middle.max_h, (300.0f32 - 8.0 - 20.0).min(320.0));
    }

    #[test]
    fn a_letter_jumps_to_the_next_label_it_starts_and_repeating_it_cycles() {
        let labels = ["Apple", "Banana", "Blueberry", "Cherry"];
        assert_eq!(type_ahead("b", &labels, Some(0)), Some(1));
        assert_eq!(type_ahead("b", &labels, Some(1)), Some(2));
        assert_eq!(type_ahead("bb", &labels, Some(2)), Some(1));
        assert_eq!(type_ahead("bl", &labels, Some(1)), Some(2));
        assert_eq!(type_ahead("ba", &labels, Some(2)), Some(1));
        assert_eq!(type_ahead("c", &labels, None), Some(3));
        assert_eq!(type_ahead("a", &labels, None), Some(0));
        assert_eq!(type_ahead("z", &labels, Some(0)), None);
        assert_eq!(type_ahead("", &labels, Some(0)), None);
        assert_eq!(type_ahead("a", &[], None), None);
        assert_eq!(type_ahead("é", &["Été", "école"], Some(0)), Some(1));
    }

    // ------------ Expand Up Tests ------------
    // What counts as focus inside the open block, and the rise: whole-pixel offsets, contents never laid again while
    // the glass moves, nothing written once a frame changes nothing, and the first opening waiting for its measure.

    fn rise() -> Rise {
        Rise::default()
    }

    fn run(rise: &mut Rise, from: Instant, scale: f32) -> Vec<Vec<Write>> {
        let mut frames = Vec::new();
        let mut at = from;
        while rise.moving && frames.len() < 600 {
            at += Duration::from_micros(16_667);
            frames.push(rise.frame(at, scale));
        }
        frames
    }

    fn whole(value: f32, scale: f32) -> bool {
        ((value * scale) - (value * scale).round()).abs() < 1e-3
    }

    #[test]
    fn a_node_is_inside_the_block_when_its_box_is_within_it() {
        let block = Rect { x: 100.0, y: 200.0, w: 240.0, h: 300.0 };
        assert!(within(block, Rect { x: 110.0, y: 210.0, w: 220.0, h: 40.0 }));
        assert!(within(block, block));
        assert!(within(block, Rect { x: 99.6, y: 200.0, w: 240.0, h: 300.4 }));
        assert!(!within(block, Rect { x: 90.0, y: 210.0, w: 40.0, h: 40.0 }));
        assert!(!within(block, Rect { x: 110.0, y: 480.0, w: 40.0, h: 40.0 }));
        assert_eq!(SLOT, 46.0);
    }

    #[test]
    fn the_contents_move_in_whole_pixels_and_meet_the_glass_top() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for full in [187.0, 187.4, 212.75] {
                for step in 0..=60 {
                    let at = full * 1.08 * step as f32 / 60.0;
                    let (shell, hidden) = rise_at(full, at, scale);
                    assert!(whole(hidden, scale), "{full} at {at} x{scale}: {hidden}");
                    assert!(shell >= 0.0);
                    if at > 1.0 {
                        assert!((shell + hidden - full).abs() < 1e-3, "{full} at {at}: {shell} + {hidden}");
                    }
                }
                assert_eq!(rise_at(full, full, scale), (full, 0.0));
            }
        }
        let (over, hidden) = rise_at(200.0, 206.4, 1.0);
        assert_eq!((over, hidden), (206.0, -6.0));
    }

    #[test]
    fn an_opening_never_lays_the_contents_out_again() {
        let (start, scale) = (Instant::now(), 1.25);
        let mut rise = rise();
        assert!(rise.measured(187.4, start, scale).is_empty());
        let opened = rise.go(true, start, scale);
        assert_eq!(opened.first(), Some(&Write::Shown(true)));
        assert!(opened.contains(&Write::Frames(true)));
        let frames = run(&mut rise, start, scale);
        assert!(frames.len() > 10 && !rise.moving, "{} frames", frames.len());
        let writes: Vec<Write> = frames.concat();
        assert!(!writes.iter().any(|write| matches!(write, Write::Shown(_) | Write::Fade(..))), "{writes:?}");
        for write in &writes {
            if let Write::Offset(hidden) = write {
                assert!(whole(*hidden, scale), "{hidden}");
            }
        }
        assert!(writes.iter().any(|write| matches!(write, Write::Offset(hidden) if *hidden < 0.0)));
        assert_eq!(writes.last(), Some(&Write::Frames(false)));
        assert_eq!(rise.placed, (187.4, 0.0));
    }

    #[test]
    fn a_frame_that_changes_nothing_writes_nothing() {
        let (start, scale) = (Instant::now(), 1.0);
        let mut rise = rise();
        rise.measured(200.0, start, scale);
        rise.go(true, start, scale);
        let frames = run(&mut rise, start, scale);
        let mut placed = (0.0f32, 200.0f32);
        for writes in &frames {
            for write in writes {
                match write {
                    Write::Shell(shell) => {
                        assert_ne!(*shell, placed.0);
                        placed.0 = *shell;
                    }
                    Write::Offset(hidden) => {
                        assert_ne!(*hidden, placed.1);
                        placed.1 = *hidden;
                    }
                    _ => {}
                }
            }
        }
        assert!(frames.iter().any(Vec::is_empty));
        assert!(rise.frame(start + Duration::from_secs(5), scale).is_empty());
    }

    #[test]
    fn the_first_opening_waits_for_the_measure_then_closes_back_out_of_sight() {
        let (start, scale) = (Instant::now(), 1.0);
        let mut rise = rise();
        assert_eq!(rise.go(true, start, scale), vec![Write::Shown(true)]);
        assert!(rise.waiting && !rise.moving);
        assert!(rise.frame(start, scale).is_empty());
        let later = start + Duration::from_millis(17);
        let began = rise.measured(150.0, later, scale);
        assert!(began.contains(&Write::Offset(150.0)) && began.contains(&Write::Frames(true)), "{began:?}");
        assert!(began.iter().any(|write| matches!(write, Write::Fade(opacity, _) if *opacity == 1.0)));
        run(&mut rise, later, scale);
        let closed = rise.go(false, start + Duration::from_secs(2), scale);
        assert!(closed.iter().any(|write| matches!(write, Write::Fade(opacity, _) if *opacity == 0.0)));
        let frames = run(&mut rise, start + Duration::from_secs(2), scale).concat();
        assert!(frames.contains(&Write::Shown(false)));
        assert_eq!(rise.placed, (0.0, 150.0));
        assert!(rise.go(true, start + Duration::from_secs(4), scale).contains(&Write::Frames(true)));
    }

    // ------------ Color Picker Tests ------------
    // The hex forms the box takes, hex and hsv both ways, the contrast ink, the screen pixel's byte order, where the
    // pop-out opens, and where the thumbs sit.

    #[test]
    fn the_hex_box_takes_short_long_and_rgb_forms() {
        assert_eq!(parse_hex("#A1B2C3").as_deref(), Some("#a1b2c3"));
        assert_eq!(parse_hex("  a1b2c3 ").as_deref(), Some("#a1b2c3"));
        assert_eq!(parse_hex("#fA0").as_deref(), Some("#ffaa00"));
        assert_eq!(parse_hex("rgb(255, 0, 128)").as_deref(), Some("#ff0080"));
        assert_eq!(parse_hex("rgba( 12 ,34,  56, 0.5)").as_deref(), Some("#0c2238"));
        assert_eq!(parse_hex("rgb(300,0,0)").as_deref(), Some("#ff0000"));
        assert_eq!(parse_hex("rgb(99999999999999999999999,1,2)").as_deref(), Some("#ff0102"));
        for bad in ["", "#12", "#12345", "#ggg", "##123456", "rgb(1,2)", "RGB(1,2,3)", "rgb(a,2,3)", "#1234567"] {
            assert_eq!(parse_hex(bad), None, "{bad:?}");
        }
        assert_eq!(hex_to_rgb("nonsense"), [0x88, 0x88, 0x88]);
        assert_eq!(color_of("#102030"), Color { r: 16, g: 32, b: 48, a: 1.0 });
    }

    #[test]
    fn hex_and_hsv_convert_both_ways() {
        assert_eq!(hex_to_hsv("#ff0000"), Hsv { h: 0.0, s: 1.0, v: 1.0 });
        assert_eq!(hex_to_hsv("#000000"), Hsv { h: 0.0, s: 0.0, v: 0.0 });
        assert_eq!(hex_to_hsv("#ffffff"), Hsv { h: 0.0, s: 0.0, v: 1.0 });
        let magenta = hex_to_hsv("#ff00ff");
        assert!((magenta.h - 300.0).abs() < 1e-9 && magenta.s == 1.0);
        let teal = hex_to_hsv("#008080");
        assert!((teal.h - 180.0).abs() < 1e-9 && (teal.v - 128.0 / 255.0).abs() < 1e-9);
        assert!((hex_to_hsv("#ff8000").h - 30.117647).abs() < 1e-4);
        assert_eq!(hsv_to_hex(Hsv { h: 0.0, s: 1.0, v: 1.0 }), "#ff0000");
        assert_eq!(hsv_to_hex(Hsv { h: 120.0, s: 1.0, v: 1.0 }), "#00ff00");
        assert_eq!(hsv_to_hex(Hsv { h: 240.0, s: 0.5, v: 0.5 }), "#404080");
        assert_eq!(hsv_to_hex(Hsv { h: 359.9, s: 1.0, v: 1.0 }), "#ff0000");
        for hex in ["#3a7bd5", "#ffffff", "#000000", "#ff8000", "#7f00ff", "#123456", "#fedcba"] {
            assert_eq!(hsv_to_hex(hex_to_hsv(hex)), hex);
        }
    }

    #[test]
    fn the_ink_is_dark_on_light_colours_and_white_on_dark_ones() {
        assert_eq!(ink_for("#ffffff"), ON_ACCENT);
        assert_eq!(ink_for("#ffff00"), ON_ACCENT);
        assert_eq!(ink_for("#000000"), white(1.0));
        assert_eq!(ink_for("#3a7bd5"), white(1.0));
        assert_eq!(ink_for("#bcbcbc"), ON_ACCENT);
        assert_eq!(ink_for("#a0a0a0"), white(1.0));
    }

    #[test]
    fn a_screen_pixel_is_blue_green_red_from_the_low_byte_up() {
        assert_eq!(colorref_hex(0x00ff8040), "#4080ff");
        assert_eq!(colorref_hex(0), "#000000");
    }

    #[test]
    fn the_picker_opens_under_the_swatch_kept_inside_and_flips_with_room_above() {
        let swatch = Rect { x: 600.0, y: 100.0, w: 40.0, h: 28.0 };
        let below = color_spot(swatch, (1000.0, 800.0));
        assert_eq!(below, Spot { x: Across::Left(384.0), y: Along::Top(134.0), width: 256.0 });
        let near = Rect { x: 20.0, ..swatch };
        assert_eq!(color_spot(near, (1000.0, 800.0)).x, Across::Left(8.0));
        let low = Rect { y: 600.0, ..swatch };
        assert_eq!(color_spot(low, (1000.0, 800.0)).y, Along::Bottom(206.0));
        let cramped = Rect { y: 300.0, ..swatch };
        assert_eq!(color_spot(cramped, (1000.0, 500.0)).y, Along::Top(334.0));
        assert_eq!(color_spot(swatch, (200.0, 800.0)).x, Across::Left(-64.0));
    }

    #[test]
    fn the_thumbs_sit_on_the_colour_inside_the_field_and_strip() {
        let hsv = Hsv { h: 180.0, s: 0.25, v: 0.75 };
        assert_eq!(field_spot(hsv), (57.5, 37.5));
        assert_eq!(hue_spot(hsv), (106.0, 6.0));
        assert_eq!((INNER, HUE_W), (230.0, 212.0));
        assert_eq!(swatch(white(1.0), true).border.map(|line| line.width), Some(2.0));
        assert_eq!(swatch(white(1.0), false).border.map(|line| (line.width, line.color)), Some((1.0, white(0.15))));
    }

    // ------------ Loupe Tests ------------
    // The loupe sits below and right of the pointer, clear of the pixels it reads, and flips near the window's edge; a
    // screen pixel reads red, green and blue from the high byte down.

    #[test]
    fn the_loupe_sits_clear_of_the_pointer_and_flips_near_the_edge() {
        assert_eq!(SIDE, 88.0);
        assert_eq!(spot((100.0, 100.0), (1000.0, 700.0)), Rect { x: 116.0, y: 116.0, w: 88.0, h: 88.0 });
        assert_eq!(spot((990.0, 690.0), (1000.0, 700.0)), Rect { x: 886.0, y: 586.0, w: 88.0, h: 88.0 });
    }

    #[test]
    fn a_screen_pixel_is_red_green_blue_from_the_high_byte_down() {
        assert_eq!(pixel_color(0x00ff8040), Color { r: 255, g: 128, b: 64, a: 1.0 });
        assert_eq!(pixel_color(0xff000000), Color { r: 0, g: 0, b: 0, a: 1.0 });
    }
}
