// ------------ Color Picker ------------
// The launcher's own colour picker, a small pop-out beside a swatch: a saturation and brightness field, a hue strip,
// a hex box, an eyedropper, a before and after swatch and preset colours. Changes apply live while dragging.

mod loupe;

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Key, Phase, Role, States, Value};
use peebify_ui::field::{self, FieldLook, INPUT};
use peebify_ui::look::{Align, Border, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill};
use peebify_ui::look::{Position, Shadow, Sides, Style};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::text::Font;
use peebify_ui::{focus, input, window, Color, Rect};
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC, CLR_INVALID};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RIGHT, VK_UP};
use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

use loupe::Loupe;
use super::popover_menu::{refocus, Across, Along, DropPanel, DropProps, PanelOut, PanelRole, Spot, MENU_GAP};
use super::tooltip::{Hint, HintProps, Placement};
use super::{activated, flow, glyph, label, lit, plain_box, plant_icon, plate, pressable, Icon, Ink};
use crate::views::app::Cx;
use crate::views::lib::i18n::{self, Arg};
use crate::views::lib::icons::{CHECK, PIPETTE, UNDO_2};
use crate::views::lib::motion::{self, HOVER_MS};
use crate::views::theme::{self, black, white, ON_ACCENT, RADIUS_SMALL, RADIUS_TILE};

const PANEL_WIDTH: f32 = 256.0;
const HEIGHT_ESTIMATE: f32 = 360.0;
const EDGE: f32 = 8.0;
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
            HintProps { tip: Some(i18n::t("ui.colorPicker.eyedropper")), placement: Placement::Bottom, wrap: None };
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
                        scene.animate(thumb, &[(Property::Scale, DRAG_SCALE)], motion::css(DRAG_MS));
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
                    scene.animate(thumb, &[(Property::Scale, 1.0)], motion::css(DRAG_MS));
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
            let fade = motion::css(HOVER_MS);
            scene.animate(self.dropper_icon, &[(Property::Opacity, DROPPER_INK.opacity(on))], fade);
        } else if self.presets.iter().any(|preset| preset.node == node) {
            scene.animate(node, &[(Property::Scale, if on { 1.1 } else { 1.0 })], motion::css(HOVER_MS));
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
        let told = i18n::tv("ui.colorPicker.fieldValue", &[("saturation", saturation), ("brightness", brightness)]);
        let name = i18n::tv("ui.colorPicker.field", &[("label", label.clone())]);
        scene.set_access(self.field, Access { value: Some(Value::Text(told)), ..Access::new(Role::Slider, &name) });
        let name = i18n::tv("ui.colorPicker.hue", &[("label", label.clone())]);
        let value = Value::Number { now: self.hsv.h.round(), min: 0.0, max: 360.0, step: 1.0 };
        scene.set_access(self.hue, Access { value: Some(value), ..Access::new(Role::Slider, &name) });
        let name = i18n::tv("ui.colorPicker.hex", &[("label", label)]);
        scene.set_access(self.hex_field, Access::new(Role::TextInput, &name));
        self.paint_revert(scene);
        for preset in &mut self.presets {
            let active = preset.hex == self.hex;
            scene.set_content(preset.node, Content::Box(swatch(color_of(&preset.hex), active)));
            let name = i18n::tv("ui.colorPicker.usePreset", &[("color", Arg::Text(preset.hex.to_uppercase()))]);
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
        scene.set_access(self.revert, Access::new(Role::Button, &i18n::t("ui.colorPicker.revert")));
        scene.set_content(self.revert_icon, Content::Path(glyph(UNDO_2, ink_for(&self.original))));
        let shown = if changed && self.revert_hovered { 0.9 } else { 0.0 };
        scene.animate(self.revert_icon, &[(Property::Opacity, shown)], motion::css(HOVER_MS));
    }

    // Shows the revert tooltip only once the colour has changed.
    fn retip(&mut self, cx: &mut Cx) {
        if self.panel.closing() {
            return;
        }
        let tip = (self.original != self.hex).then(|| i18n::t("ui.colorPicker.revertHint"));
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
    let look = BoxLook { fill: rainbow(), radius: theme::pill(HUE_H), ..BoxLook::default() };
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
    scene.set_access(button, Access::new(Role::Button, &i18n::t("ui.colorPicker.eyedropper")));
    let icon = plant_icon(scene, button, Icon { shape: PIPETTE, size: 14.0, spin: false }, DROPPER_INK.drawn(false));
    scene.set(icon, Property::Opacity, DROPPER_INK.opacity(false));
    scene.set_input(icon, still());
    (button, icon)
}

// Plants the presets heading and the eight-column grid the swatches go in.
fn plant_presets(scene: &mut Scene, column: NodeId) -> NodeId {
    let section = scene.add(column, Content::Group);
    scene.set_style(section, Style { direction: Direction::Column, gap: (0.0, 7.0), ..flow() });
    let mut heading = label(&i18n::t("ui.colorPicker.presets"), theme::sans(10.5, 500), white(0.45));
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

// ------------ Tests ------------
// The hex forms the box takes, hex and hsv both ways, the contrast ink, the screen pixel's byte order, where the
// pop-out opens, and where the thumbs sit.

#[cfg(test)]
mod tests {
    use super::*;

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
}
