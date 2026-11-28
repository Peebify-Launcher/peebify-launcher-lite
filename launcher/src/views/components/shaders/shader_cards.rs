// ------------ Shader Cards ------------
// The pieces the Shaders page shares: the group boxes, the text sizes, the status colours, game icons, the live
// progress fill, link buttons and the selectable rows of the navigator.

use std::time::Duration;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::image::{ImageLook, Source};
use peebify_ui::look::{
    Align, Border, BoxLook, Clip, Content, Corners, Dim, Direction, Display, Edges, Fill, Position,
};
use peebify_ui::look::{Sides, Style};
use peebify_ui::motion::{reduced, Timed};
use peebify_ui::runs::{Run, Trim};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::Color;

use crate::views::app::Cx;
use crate::views::components::ui::panels::{pulse, Shimmer};
use crate::views::components::ui::tooltip::IconLook;
use crate::views::components::ui::{flow, label, lit, plain_text, plant_icon, plate, pressable, Icon, Ink};
use crate::views::data::games::GameId;
use crate::views::lib::custom_media::{icon_fallback, icon_src_for};
use crate::views::lib::i18n::Arg;
use crate::views::lib::icons::ALERT_TRIANGLE;
use crate::views::lib::motion::{css, css_curve, fade, EASE_OUT, EASE_OUT_SOFT, SOLID_FADE_MS};
use crate::views::lib::shaders::{fmt_count, ShaderTone};
use crate::views::lib::shaders_charts::LibraryBucket;
use crate::views::store::session_ui_store::ShadersView;
use crate::views::theme::{self, pill, white, ACCENT_A, AMBER_300, BLUE_300, DANGER_SOFT, EMERALD_300, JOB_ICON};
use crate::views::theme::{RADIUS_KEY, RADIUS_UI, RED, RED_300, WARNING};

pub const EMERALD: Color = Color { r: 110, g: 231, b: 183, a: 1.0 };
pub const BLUE: Color = Color { r: 147, g: 197, b: 253, a: 1.0 };

const FILL_MS: u32 = 300;
const DIM_MS: u32 = 200;
const SLIVER: f32 = 1.5;
const RISE_MS: u32 = 260;
const RISE_STEP_MS: u64 = 50;

// ------------ Going Somewhere ------------
// A view asks the page to switch views, and the Options view to bring one of its groups up.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionsGroup {
    Compiling,
    Speed,
    Cache,
    Sharing,
}

impl OptionsGroup {
    pub const ALL: [OptionsGroup; 4] =
        [OptionsGroup::Compiling, OptionsGroup::Speed, OptionsGroup::Cache, OptionsGroup::Sharing];

    // Gives the group's name as the Options anchors and headings use it.
    pub fn as_str(self) -> &'static str {
        match self {
            OptionsGroup::Compiling => "compiling",
            OptionsGroup::Speed => "speed",
            OptionsGroup::Cache => "cache",
            OptionsGroup::Sharing => "sharing",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Go {
    pub view: ShadersView,
    pub section: Option<OptionsGroup>,
}

impl Go {
    // Builds a request to open the Options view at the given group.
    pub fn to(section: OptionsGroup) -> Go {
        Go { view: ShadersView::Options, section: Some(section) }
    }
}

// ------------ Words And Colours ------------
// Text in the page's sizes (the big hero number, the 17 px stat, the 11.5 px micro line), the colours each status
// tone and library bucket is drawn in, and a node shown or left out of layout.

// Builds a text look in the page's sans font at the given size, weight and colour.
pub fn words(text: &str, size: f32, weight: u16, color: Color) -> TextLook {
    label(text, theme::sans(size, weight), color)
}

// Builds a single text line that ends in an ellipsis when it runs out of room.
pub fn line(text: &str, size: f32, weight: u16, color: Color) -> Content {
    let mut look = words(text, size, weight, color);
    look.trim = Trim::Ellipsis;
    Content::Text(look)
}

// Builds a wrapping paragraph with snug line spacing.
pub fn para(text: &str, size: f32, color: Color) -> Content {
    let mut look = words(text, size, 400, color);
    (look.wrap, look.line_height) = (Some(100_000.0), theme::LEADING_SNUG);
    Content::Text(look)
}

// Builds wrapping text with the normal line spacing.
pub fn prose(text: &str, size: f32, color: Color) -> Content {
    let mut look = words(text, size, 400, color);
    look.wrap = Some(100_000.0);
    Content::Text(look)
}

// Turns on tabular figures for a text look and gives it back as content.
pub fn tabular(mut look: TextLook) -> Content {
    look.tabular = true;
    Content::Text(look)
}

// Builds the small 11.5 px line with tabular figures that ends in an ellipsis.
pub fn micro(text: &str, color: Color) -> Content {
    let mut look = words(text, 11.5, 500, color);
    (look.line_height, look.tabular, look.trim) = (LineHeight::Times(1.3), true, Trim::Ellipsis);
    Content::Text(look)
}

// Builds the big 34 px hero number in tabular figures.
pub fn hero(text: &str) -> Content {
    let mut look = words(text, 34.0, 600, white(1.0));
    (look.line_height, look.tracking_em) = (LineHeight::Times(1.0), -0.02);
    tabular(look)
}

// Builds the 17 px stat number in tabular figures.
pub fn stat(text: &str) -> Content {
    let mut look = words(text, 17.0, 600, white(1.0));
    (look.line_height, look.tracking_em) = (LineHeight::Times(1.0), -0.01);
    tabular(look)
}

// Builds an 18 px display heading that ends in an ellipsis.
pub fn heading(text: &str) -> Content {
    let mut look = label(text, theme::display(18.0, 600), white(1.0));
    (look.line_height, look.trim) = (theme::LEADING_TIGHT, Trim::Ellipsis);
    Content::Text(look)
}

// Shows a style or takes it out of layout.
pub fn shown(style: Style, on: bool) -> Style {
    Style { display: if on { Display::Flex } else { Display::None }, ..style }
}

// Gives a flow style allowed to shrink below its content's width.
pub fn grown() -> Style {
    Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() }
}

// Gives a centred row style with the given gap.
pub fn row(gap: f32) -> Style {
    Style { direction: Direction::Row, align: Align::Center, gap: (gap, 0.0), ..flow() }
}

// Returns a column style with the given gap between children.
pub fn column(gap: f32) -> Style {
    Style { direction: Direction::Column, gap: (0.0, gap), ..flow() }
}

// Formats a count the way the Shaders page shows numbers.
pub fn num(n: f64) -> String {
    fmt_count(n)
}

// Builds the game name argument for translated text.
pub fn game_arg(name: &str) -> (&'static str, Arg) {
    ("game", Arg::Text(name.to_string()))
}

// Gives a margin with only the given top space.
pub fn above(px: f32) -> Edges<Dim> {
    Edges { top: Dim::Px(px), ..Edges::all(Dim::Px(0.0)) }
}

// ------------ Planting ------------
// Small builders every Shaders view plants with: hairlines and the room a border takes beside the padding.
// Also the icon button looks, the status dot, the icon tile and the amber warning line with its triangle.

// Adds a node with its content and style in one step.
pub fn put(scene: &mut Scene, parent: NodeId, content: Content, style: Style) -> NodeId {
    let node = scene.add(parent, content);
    scene.set_style(node, style);
    node
}

// Builds a filled box with a faint hairline on the top or bottom, or none.
pub fn rule(top: bool, bottom: bool, fill: Color) -> BoxLook {
    let sides = Sides { top, right: false, bottom, left: false };
    let border = (top || bottom).then_some(Border { width: 1.0, color: white(0.06), sides, dashed: false });
    BoxLook { fill: Fill::Solid(fill), border, ..BoxLook::default() }
}

// Builds a box with a faint hairline on its left side only.
pub fn rule_left() -> BoxLook {
    let sides = Sides { top: false, right: false, bottom: false, left: true };
    BoxLook { border: Some(Border { width: 1.0, color: white(0.06), sides, dashed: false }), ..BoxLook::default() }
}

// Adds the pixel a top or bottom hairline takes to the padding.
pub fn ruled(padding: Edges<f32>, top: bool, bottom: bool) -> Edges<f32> {
    let room = |on: bool| if on { 1.0 } else { 0.0 };
    Edges { top: padding.top + room(top), bottom: padding.bottom + room(bottom), ..padding }
}

// Adds the pixel a full border takes to every side of the padding.
pub fn framed(padding: Edges<f32>) -> Edges<f32> {
    Edges { top: padding.top + 1.0, right: padding.right + 1.0, bottom: padding.bottom + 1.0, left: padding.left + 1.0 }
}

// Gives the plain 28 px icon button look that brightens under the pointer.
pub fn icon_look() -> IconLook {
    let ink = Ink { rest: white(0.7), hover: white(1.0) };
    IconLook {
        side: 28.0,
        radius: theme::RADIUS_TILE,
        fill: white(0.0),
        hover_fill: white(0.1),
        ink,
        ..IconLook::default()
    }
}

// Gives the quiet icon button look that turns red under the pointer.
pub fn quiet_look() -> IconLook {
    let ink = Ink { rest: white(0.45), hover: DANGER_SOFT };
    IconLook { hover_fill: Color { a: 0.15, ..RED }, ink, ..icon_look() }
}

// Builds a still icon of the given shape and size.
pub fn glyph(shape: &'static [&'static str], size: f32) -> Option<Icon> {
    Some(Icon { shape, size, spin: false })
}

// Plants a round 7 px status dot in the given colour.
pub fn status_dot(scene: &mut Scene, parent: NodeId, color: Color) -> NodeId {
    let style = Style { size: (Dim::Px(7.0), Dim::Px(7.0)), shrink: 0.0, ..flow() };
    put(scene, parent, Content::Box(plate(color, None, 3.5)), style)
}

// Starts the dot's pulse, or stops it and leaves it fully shown.
pub fn set_pulse(scene: &mut Scene, node: NodeId, on: bool) {
    if on {
        pulse(scene, node);
    } else {
        scene.stop(node, Property::Opacity);
        scene.set(node, Property::Opacity, 1.0);
    }
}

// Plants an icon centred on a rounded tile of the given side, corner and fill.
pub fn icon_tile(scene: &mut Scene, parent: NodeId, (side, radius, fill): (f32, f32, Color), icon: Icon) -> NodeId {
    let style = Style {
        size: (Dim::Px(side), Dim::Px(side)),
        align: Align::Center,
        justify: Align::Center,
        shrink: 0.0,
        ..flow()
    };
    let tile = put(scene, parent, Content::Box(plate(fill, None, radius)), style);
    plant_icon(scene, tile, icon, white(0.7));
    tile
}

// Plants a warning triangle beside an empty text node and gives back both.
pub fn warning_line(scene: &mut Scene, parent: NodeId, size: f32, color: Color) -> (NodeId, NodeId) {
    let node = put(scene, parent, Content::Group, Style { align: Align::Start, gap: (8.0, 0.0), ..grown() });
    let icon = plant_icon(scene, node, Icon { shape: ALERT_TRIANGLE, size, spin: false }, color);
    let style = Style { margin: above(1.0), size: (Dim::Px(size), Dim::Px(size)), shrink: 0.0, ..flow() };
    scene.set_style(icon, style);
    let text = put(scene, node, plain_text(), Style { grow: 1.0, ..grown() });
    (node, text)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToneInk {
    pub dot: Color,
    pub text: Color,
    pub color: Color,
}

// Gives the dot, text and fill colours a status tone is drawn in.
pub fn tone(tone: ShaderTone) -> ToneInk {
    let inked = |ink: Color, color: Color| ToneInk { dot: ink, text: ink, color };
    match tone {
        ShaderTone::Good => inked(EMERALD_300, EMERALD),
        ShaderTone::Warn => inked(AMBER_300, WARNING),
        ShaderTone::Info => inked(BLUE_300, BLUE),
        ShaderTone::Busy => ToneInk { dot: ACCENT_A, text: white(1.0), color: ACCENT_A },
        ShaderTone::Idle => ToneInk { dot: white(0.35), text: white(0.55), color: white(0.35) },
        ShaderTone::Bad => inked(RED_300, DANGER_SOFT),
    }
}

// Gives the colour a library bucket is drawn in.
pub fn bucket_color(bucket: LibraryBucket) -> Color {
    match bucket {
        LibraryBucket::Current => EMERALD,
        LibraryBucket::Pending => WARNING,
        LibraryBucket::Attention => BLUE,
        LibraryBucket::Off => white(0.35),
    }
}

// ------------ Group Boxes ------------
// A pane is the faint rounded box every block sits in, its border taking 1 px of room; it dims to half while
// pre-compiling is off. A swatch is a little colour square.

// Plants the faint rounded box a block sits in, named for screen readers.
pub fn pane(scene: &mut Scene, parent: NodeId, name: &str) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(white(0.05), Some((white(0.08), false)), RADIUS_UI)));
    scene.set_style(node, Style { direction: Direction::Column, padding: framed(Edges::all(0.0)), ..grown() });
    scene.set_access(node, Access::new(Role::Region, name));
    node
}

// Fades a pane to half while pre-compiling is off and back to full when on.
pub fn dim_pane(scene: &mut Scene, node: NodeId, master: bool) {
    scene.animate(node, &[(Property::Opacity, if master { 1.0 } else { 0.5 })], css(DIM_MS));
}

// Plants a small 8 px colour square.
pub fn swatch(scene: &mut Scene, parent: NodeId, color: Color) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(color, None, 2.0)));
    scene.set_style(node, Style { size: (Dim::Px(8.0), Dim::Px(8.0)), shrink: 0.0, ..flow() });
    node
}

// ------------ Rise ------------
// The staggered entrance of the Options' blocks: each fades in and rises 8 px, 50 ms after the one before it. Under
// reduced motion the blocks are simply there.

// Plants a block that fades in and rises after its place in the stagger, or at once under reduced motion.
pub fn rise(scene: &mut Scene, parent: NodeId, index: usize) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { direction: Direction::Column, ..grown() });
    if reduced() {
        return node;
    }
    let delay = Duration::from_millis(RISE_STEP_MS * index as u64);
    scene.set(node, Property::Opacity, 0.0);
    scene.set(node, Property::OffsetY, 8.0);
    scene.animate_after(node, &[(Property::Opacity, 1.0)], fade(SOLID_FADE_MS), delay);
    scene.animate_after(node, &[(Property::OffsetY, 0.0)], Timed { curve: EASE_OUT_SOFT, ms: RISE_MS }, delay);
    node
}

// ------------ Card Link ------------
// A white text button that underlines under the pointer.

pub struct CardLink {
    pub node: NodeId,
    text: String,
    hovered: bool,
}

// Builds the link's white text, underlined while hovered.
fn link_look(text: &str, hovered: bool) -> TextLook {
    let mut look = words(text, 12.5, 500, white(1.0));
    if hovered {
        look.runs = vec![Run { range: 0..text.len(), underline: true, ink_underline: true, ..Run::default() }];
    }
    look
}

impl CardLink {
    // Plants a pressable white text link.
    pub fn plant(cx: &mut Cx, parent: NodeId, text: &str) -> CardLink {
        let Some(scene) = cx.scene() else {
            return CardLink { node: parent, text: text.to_string(), hovered: false };
        };
        let node = scene.add(parent, Content::Text(link_look(text, false)));
        scene.set_style(node, Style { align_self: Some(Align::Center), shrink: 0.0, ..flow() });
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_access(node, Access::new(Role::Button, text));
        CardLink { node, text: text.to_string(), hovered: false }
    }

    // Changes the link's text when it differs.
    pub fn set(&mut self, cx: &mut Cx, text: &str) {
        if text == self.text {
            return;
        }
        self.text = text.to_string();
        if let Some(scene) = cx.scene() {
            scene.set_content(self.node, Content::Text(link_look(text, self.hovered)));
            scene.set_access(self.node, Access::new(Role::Button, text));
        }
    }

    // Underlines the link under the pointer and tells when it was pressed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                let look = link_look(&self.text, self.hovered);
                cx.scene()?.set_content(self.node, Content::Text(look));
            }
            return None;
        }
        crate::views::components::ui::activated(cx, self.node, event).then_some(())
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Picked Rows ------------
// The navigator's rows: clear at rest, white 5 % under the pointer, and while picked white 10 % inside a 1 px white
// 20 % ring, all on 7 px corners.

// Gives a navigator row's rest and hover looks, the same ringed look when picked.
pub fn picked_looks(picked: bool) -> (BoxLook, BoxLook) {
    if picked {
        let look = plate(white(0.1), Some((white(0.2), false)), RADIUS_KEY);
        (look.clone(), look)
    } else {
        (plate(white(0.0), None, RADIUS_KEY), plate(white(0.05), None, RADIUS_KEY))
    }
}

// Draws a navigator row as picked or not.
pub fn pick_row(scene: &mut Scene, node: NodeId, picked: bool) {
    let (rest, hover) = picked_looks(picked);
    scene.set_content(node, Content::Box(rest.clone()));
    scene.set_states(node, lit(&rest, hover, None));
}

// ------------ Game Icon ------------
// A game's icon (its custom one when set) with a faint ring, rounder as it grows, swapped for the stock icon when the
// custom one fails to load, and dimmed when asked.

// Gives the icon's corner radius, rounder for larger icons.
pub fn icon_radius(size: f32) -> f32 {
    if size >= 40.0 {
        12.0
    } else if size >= 36.0 {
        10.0
    } else if size >= 32.0 {
        9.0
    } else {
        8.0
    }
}

pub struct GameIcon {
    pub node: NodeId,
    image: Option<NodeId>,
    id: String,
    size: f32,
    pictured: Option<Source>,
    failed: Option<Source>,
}

impl GameIcon {
    // Plants a game's icon in its ringed tile, dimmed when asked.
    pub fn plant(cx: &mut Cx, parent: NodeId, id: &str, size: f32, dim: bool) -> GameIcon {
        let mut icon = GameIcon { node: parent, image: None, id: id.to_string(), size, pictured: None, failed: None };
        let wanted = icon.wanted(cx);
        let Some(scene) = cx.scene() else {
            return icon;
        };
        let radius = Corners::all(icon_radius(size));
        let ring = BoxLook { fill: Fill::None, radius, shadows: JOB_ICON.to_vec(), ..BoxLook::default() };
        icon.node = scene.add(parent, Content::Box(ring));
        let side = (Dim::Px(size), Dim::Px(size));
        scene.set_style(icon.node, Style { size: side, shrink: 0.0, ..flow() });
        scene.set_clip(icon.node, Clip::Rounded(radius));
        scene.set_input(icon.node, Input { hit: Hit::None, ..Input::default() });
        icon.picture(scene, wanted);
        scene.set(icon.node, Property::Opacity, if dim { 0.55 } else { 1.0 });
        icon
    }

    // Gives the icon source to show, the stock icon when the custom one failed.
    fn wanted(&self, cx: &mut Cx) -> Option<Source> {
        let id = self.id.parse::<GameId>().ok()?;
        let source = icon_src_for(id, &cx.stores.customization.game_icons);
        match source {
            Some(source) if Some(&source) == self.failed.as_ref() => icon_fallback(id),
            other => other,
        }
    }

    // Swaps the shown picture when the wanted source changed, removing the old one.
    fn picture(&mut self, scene: &mut Scene, wanted: Option<Source>) {
        if wanted == self.pictured && (self.image.is_some() || wanted.is_none()) {
            return;
        }
        if let Some(old) = self.image.take() {
            scene.remove(old);
        }
        self.image = wanted.clone().map(|source| {
            let look = ImageLook { radius: Corners::all(icon_radius(self.size)), ..ImageLook::of(source) };
            let image = scene.add(self.node, Content::Image(look));
            let fill = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
            scene.set_style(image, fill);
            scene.set_input(image, Input { hit: Hit::None, ..Input::default() });
            image
        });
        self.pictured = wanted;
    }

    // Points the icon at another game or dim state and updates its picture.
    pub fn set(&mut self, cx: &mut Cx, id: &str, dim: bool) {
        if id != self.id {
            self.id = id.to_string();
            self.failed = None;
        }
        let wanted = self.wanted(cx);
        if let Some(scene) = cx.scene() {
            self.picture(scene, wanted);
            scene.set(self.node, Property::Opacity, if dim { 0.55 } else { 1.0 });
        }
    }

    // Falls back to the stock icon when the custom picture fails to load.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Event::Image { node, ok: false } = event else {
            return false;
        };
        if Some(*node) != self.image {
            return false;
        }
        self.failed = self.pictured.clone();
        let wanted = self.wanted(cx);
        if let Some(scene) = cx.scene() {
            self.picture(scene, wanted);
        }
        true
    }
}

// ------------ Live Fill ------------
// The fill inside a progress track: once started it always shows a sliver, its width eases over 300 ms, it takes the
// accent gradient unless a colour is given, and it carries the moving sheen while its job works.

// Gives the fill width as a percent, at least a sliver once started and never past full.
pub fn live_width(value: f64) -> f32 {
    if value.is_nan() || value <= 0.0 {
        0.0
    } else {
        (value as f32).clamp(SLIVER, 100.0)
    }
}

// Plants a rounded progress track of the given height and watches its width.
pub fn track(scene: &mut Scene, parent: NodeId, height: f32) -> NodeId {
    let radius = pill(height);
    let node = scene.add(parent, Content::Box(BoxLook { radius, ..theme::progress_track() }));
    scene.set_style(node, Style { size: (Dim::Auto, Dim::Px(height)), shrink: 0.0, ..flow() });
    scene.set_clip(node, Clip::Rounded(radius));
    scene.watch_size(node, true);
    node
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FillProps {
    pub value: f64,
    pub shimmer: bool,
    pub color: Option<Color>,
}

pub struct LiveFill {
    track: NodeId,
    fill: NodeId,
    shimmer: Option<Shimmer>,
    props: FillProps,
    width: Option<f32>,
}

// Builds the fill's look, the accent gradient unless a colour is given.
fn fill_look(color: Option<Color>, height: f32) -> BoxLook {
    let fill = color.map_or_else(theme::progress_fill, Fill::Solid);
    BoxLook { fill, radius: pill(height), ..BoxLook::default() }
}

impl LiveFill {
    // Plants the progress fill inside a track, with its sheen when the job works.
    pub fn plant(cx: &mut Cx, track: NodeId, height: f32, props: FillProps) -> LiveFill {
        let mut live = LiveFill { track, fill: track, shimmer: None, props, width: None };
        if let Some(scene) = cx.scene() {
            live.fill = scene.add(track, Content::Box(fill_look(props.color, height)));
            scene.set_input(live.fill, Input { hit: Hit::None, ..Input::default() });
            scene.set_clip(live.fill, Clip::Rounded(pill(height)));
            scene.set_style(live.fill, fill_style(props.value));
        }
        live.sheen(cx);
        live
    }

    // Adds or removes the moving sheen to match whether the job is working.
    fn sheen(&mut self, cx: &mut Cx) {
        match (self.props.shimmer && self.props.value > 0.0, self.shimmer.take()) {
            (true, Some(kept)) => self.shimmer = Some(kept),
            (true, None) => self.shimmer = Some(Shimmer::plant(cx, self.fill)),
            (false, Some(gone)) => gone.remove(cx),
            (false, None) => {}
        }
    }

    // Eases the fill to a new value over 300 ms and recolours it when needed.
    pub fn set(&mut self, cx: &mut Cx, height: f32, props: FillProps) {
        if props == self.props {
            return;
        }
        let now = cx.now;
        let (from, to) = (live_width(self.props.value), live_width(props.value));
        let recoloured = props.color != self.props.color;
        self.props = props;
        if let Some(scene) = cx.scene() {
            if recoloured {
                scene.set_content(self.fill, Content::Box(fill_look(props.color, height)));
            }
            scene.set_style(self.fill, fill_style(props.value));
            if let Some(track) = self.width.filter(|_| from != to) {
                let moving = scene.value(self.fill, Property::EdgeRight, now);
                scene.set(self.fill, Property::EdgeRight, (from - to) / 100.0 * track + moving);
                scene.animate(self.fill, &[(Property::EdgeRight, 0.0)], css_curve(EASE_OUT, FILL_MS));
            }
        }
        self.sheen(cx);
    }

    // Records the track's width and passes events to the sheen.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Sized { node, rect } = event {
            if *node == self.track {
                self.width = Some(rect.w);
                return true;
            }
        }
        self.shimmer.as_mut().is_some_and(|shimmer| shimmer.event(cx, event))
    }
}

// Gives the fill's absolute style at the value's width.
fn fill_style(value: f64) -> Style {
    let inset = Edges { top: Dim::Px(0.0), right: Dim::Auto, bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
    Style { position: Position::Absolute, inset, size: (Dim::Pct(live_width(value)), Dim::Auto), ..Style::default() }
}

// ------------ Tests ------------
// The live fill's sliver and cap, the icon corners by size, the tone and bucket colours, the picked row's looks, and
// the group names the Options anchors and their headings use.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_started_fill_shows_a_sliver_and_never_passes_full() {
        assert_eq!(live_width(0.0), 0.0);
        assert_eq!(live_width(-3.0), 0.0);
        assert_eq!(live_width(f64::NAN), 0.0);
        assert_eq!(live_width(0.4), 1.5);
        assert_eq!(live_width(42.0), 42.0);
        assert_eq!(live_width(180.0), 100.0);
    }

    #[test]
    fn icons_round_more_as_they_grow() {
        assert_eq!(
            [icon_radius(56.0), icon_radius(40.0), icon_radius(36.0), icon_radius(32.0)],
            [12.0, 12.0, 10.0, 9.0]
        );
        assert_eq!(icon_radius(24.0), 8.0);
    }

    #[test]
    fn tones_and_buckets_take_the_design_colours() {
        assert_eq!(tone(ShaderTone::Good), ToneInk { dot: EMERALD_300, text: EMERALD_300, color: EMERALD });
        assert_eq!(tone(ShaderTone::Warn), ToneInk { dot: AMBER_300, text: AMBER_300, color: WARNING });
        assert_eq!(tone(ShaderTone::Info), ToneInk { dot: BLUE_300, text: BLUE_300, color: BLUE });
        assert_eq!(tone(ShaderTone::Bad), ToneInk { dot: RED_300, text: RED_300, color: DANGER_SOFT });
        assert_eq!(tone(ShaderTone::Busy), ToneInk { dot: ACCENT_A, text: white(1.0), color: ACCENT_A });
        assert_eq!(tone(ShaderTone::Idle).dot, white(0.35));
        assert_eq!(bucket_color(LibraryBucket::Attention), BLUE);
        assert_eq!(bucket_color(LibraryBucket::Off), white(0.35));
        assert_eq!((EMERALD.r, EMERALD.g, EMERALD.b), (0x6e, 0xe7, 0xb7));
        assert_eq!((BLUE.r, BLUE.g, BLUE.b), (0x93, 0xc5, 0xfd));
    }

    #[test]
    fn a_picked_row_keeps_its_ring_under_the_pointer_and_others_light_up() {
        let (rest, hover) = picked_looks(true);
        assert_eq!(rest, hover);
        assert_eq!(rest.border.map(|line| line.color), Some(white(0.2)));
        let (rest, hover) = picked_looks(false);
        assert_eq!((rest.fill, hover.fill), (Fill::Solid(white(0.0)), Fill::Solid(white(0.05))));
        assert_eq!(rest.radius, Corners::all(7.0));
    }

    #[test]
    fn options_groups_name_their_headings_and_go_targets_the_options_view() {
        let names: Vec<&str> = OptionsGroup::ALL.iter().map(|group| group.as_str()).collect();
        assert_eq!(names, ["compiling", "speed", "cache", "sharing"]);
        assert_eq!(Go::to(OptionsGroup::Cache), Go { view: ShadersView::Options, section: Some(OptionsGroup::Cache) });
    }
}
