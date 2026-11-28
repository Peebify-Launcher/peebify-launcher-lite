// ------------ Mod Row Parts ------------
// What the mod lists share: a mod's thumbnail, name and source, the square icon buttons, the titled list sections and
// their empty states, and the profile helpers. The drawer uses the compact look of each.

use std::cmp::Ordering;
use std::collections::HashSet;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{Align, BoxLook, Clip, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::stage::Stage;
use peebify_ui::text::LineHeight;
use peebify_ui::Color;
use windows::core::PCWSTR;
use windows::Win32::Globalization::{CompareStringEx, CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN, SORT_STRINGSORT};

use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps};
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement};
use crate::views::components::ui::{activated, flow, glyph, ink_to, label, lit, pad, plain_box, plain_text};
use crate::views::components::ui::{plant_icon, plate, pressable, Icon, Ink};
use crate::views::lib::format::fmt_bytes;
use crate::views::lib::gamebanana::ModUpdate;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::PUZZLE;
use crate::views::lib::ipc_mods::{ModEntry, ModProfile, ModSourceKind};
use crate::views::lib::motion::{self, HOVER_MS};
use crate::views::lib::remote_image;
use crate::views::store::Changed;
use crate::views::theme::{self, pill, white, ACCENT_B, DANGER_SOFT, RADIUS_SMALL, RADIUS_TILE, RADIUS_UI, RED};

const ROOM: f32 = 100_000.0;
const RELAXED: LineHeight = LineHeight::Times(1.625);

// Returns edges of zero pixels on every side.
fn zero() -> Edges<Dim> {
    Edges::all(Dim::Px(0.0))
}

// Returns a style that fills its parent from edge to edge.
pub fn filled() -> Style {
    Style { position: Position::Absolute, inset: zero(), ..Style::default() }
}

// Returns input that lets the pointer pass through to what lies below.
pub fn inert() -> Input {
    Input { hit: Hit::None, ..Input::default() }
}

// Orders two mod names as Windows sorts strings, putting lowercase first when they tie.
pub fn name_order(a: &str, b: &str) -> Ordering {
    let plain = || a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| b.cmp(a));
    if a.is_empty() || b.is_empty() {
        return plain();
    }
    let (first, second): (Vec<u16>, Vec<u16>) = (a.encode_utf16().collect(), b.encode_utf16().collect());
    let said = unsafe { CompareStringEx(PCWSTR::null(), SORT_STRINGSORT, &first, &second, None, None, None) };
    match said {
        CSTR_LESS_THAN => Ordering::Less,
        CSTR_GREATER_THAN => Ordering::Greater,
        CSTR_EQUAL => b.cmp(a),
        _ => plain(),
    }
}

// Returns the layout of a mod row: centred, with its gaps and padding.
pub fn row_style() -> Style {
    Style { align: Align::Center, gap: (12.0, 0.0), padding: pad(12.0, 9.0), ..flow() }
}

// Tells whether an event is one every part must see, such as focus, frame, resize or dismiss.
pub fn shared(event: &Event) -> bool {
    matches!(event, Event::Focus { .. } | Event::Frame(_) | Event::Sized { .. } | Event::Dismiss(_))
}

// Returns a copy of the mods sorted by name.
pub fn by_name(list: &[ModEntry]) -> Vec<ModEntry> {
    let mut sorted = list.to_vec();
    sorted.sort_by(|a, b| name_order(&a.name, &b.name));
    sorted
}

// Returns the width of the given number of figures at a font size.
pub fn measure(cx: &mut Cx, size: f32, chars: f32) -> f32 {
    let figure = Stage::of(cx.ui).measure(&label("0", theme::sans(size, 400), white(1.0)), 1.0).width;
    figure.max(1.0) * chars
}

// ------------ Thumbnails ------------
// A mod's picture, fetched once per address for every row that shows it, and kept empty while it loads.
// Without a picture it shows the puzzle piece, or faint stripes at the drawer's square size.

// Returns the faint diagonal stripes a square thumbnail shows without a picture.
fn stripes() -> Fill {
    Fill::Stripes { angle: 135.0, a: (5.0, white(0.09)), b: (5.0, white(0.02)) }
}

#[derive(Default)]
struct Thumbs {
    failed: HashSet<String>,
    waiting: HashSet<String>,
}

// Returns the cached picture for an address, or starts one fetch and returns none until it lands.
fn thumb_source(cx: &mut Cx, url: &str) -> Option<Source> {
    if cx.ui.slot::<Thumbs>().failed.contains(url) {
        return None;
    }
    if let Some(found) = remote_image::cached(cx.ui, url) {
        return Some(found);
    }
    if cx.ui.slot::<Thumbs>().waiting.insert(url.to_string()) {
        let address = url.to_string();
        remote_image::fetch(cx, url, move |cx, _, found| {
            let thumbs = cx.ui.slot::<Thumbs>();
            thumbs.waiting.remove(&address);
            if found.is_none() {
                thumbs.failed.insert(address);
            }
            cx.stores.changed.insert(Changed::MODS);
        });
    }
    None
}

pub struct Thumb {
    pub node: NodeId,
    image: Option<NodeId>,
    puzzle: Option<NodeId>,
    source: Option<Source>,
    url: Option<String>,
    dim: bool,
    side: Option<f32>,
}

impl Thumb {
    // Plants a mod's thumbnail at the row size.
    pub fn plant(cx: &mut Cx, parent: NodeId, url: Option<&str>, dim: bool) -> Thumb {
        Thumb::make(cx, parent, url, dim, None)
    }

    // Plants a mod's square thumbnail at the given side.
    pub fn sized(cx: &mut Cx, parent: NodeId, url: Option<&str>, dim: bool, side: f32) -> Thumb {
        Thumb::make(cx, parent, url, dim, Some(side))
    }

    // Plants the thumbnail box in the row or square shape, then shows its picture.
    fn make(cx: &mut Cx, parent: NodeId, url: Option<&str>, dim: bool, side: Option<f32>) -> Thumb {
        let node = match cx.scene() {
            Some(scene) => {
                let (look, size, radius) = match side {
                    Some(side) => (plain_box(), (Dim::Px(side), Dim::Px(side)), RADIUS_TILE),
                    None => (
                        Content::Box(plate(white(0.06), None, RADIUS_SMALL)),
                        (Dim::Px(64.0), Dim::Px(40.0)),
                        RADIUS_SMALL,
                    ),
                };
                let node = scene.add(parent, look);
                let style = Style { size, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() };
                scene.set_style(node, style);
                scene.set_clip(node, Clip::Rounded(Corners::all(radius)));
                node
            }
            None => parent,
        };
        let mut thumb = Thumb { node, image: None, puzzle: None, source: None, url: None, dim, side };
        thumb.set(cx, url, dim);
        thumb
    }

    // Shows the picture, puzzle piece or stripes for the address, greyed and faded when the mod is off.
    pub fn set(&mut self, cx: &mut Cx, url: Option<&str>, dim: bool) {
        let url = url.filter(|url| !url.is_empty()).map(str::to_string);
        let failed = url.as_deref().is_some_and(|url| cx.ui.slot::<Thumbs>().failed.contains(url));
        if url != self.url || failed {
            self.source = None;
        }
        if self.source.is_none() && !failed {
            self.source = url.as_deref().and_then(|url| thumb_source(cx, url));
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let (inset, radius) = if self.side.is_some() { (1.0, RADIUS_TILE - 1.0) } else { (0.0, 0.0) };
        let look = |source: &Source| {
            let plain = ImageLook { fit: Fit::Cover, gray: dim, thumb: true, ..ImageLook::of(source.clone()) };
            Content::Image(ImageLook { radius: Corners::all(radius), ..plain })
        };
        match (&self.source, self.image) {
            (Some(source), None) => {
                let image = scene.add(self.node, look(source));
                let inside =
                    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(inset)), ..Style::default() };
                scene.set_style(image, inside);
                scene.set_input(image, inert());
                self.image = Some(image);
            }
            (Some(source), Some(image)) => scene.set_content(image, look(source)),
            (None, Some(image)) => {
                scene.remove(image);
                self.image = None;
            }
            (None, None) => {}
        }
        let puzzled = url.is_none() || failed;
        if self.side.is_some() {
            let fill = if puzzled { stripes() } else { Fill::None };
            let border = Some((white(0.1), false));
            scene.set_content(self.node, Content::Box(BoxLook { fill, ..plate(white(0.0), border, RADIUS_TILE) }));
        }
        match (puzzled && self.side.is_none(), self.puzzle) {
            (true, None) => {
                let icon = plant_icon(scene, self.node, Icon { shape: PUZZLE, size: 16.0, spin: false }, white(0.35));
                scene.set_input(icon, inert());
                self.puzzle = Some(icon);
            }
            (false, Some(icon)) => {
                scene.remove(icon);
                self.puzzle = None;
            }
            _ => {}
        }
        scene.set(self.node, Property::Opacity, if dim { 0.5 } else { 1.0 });
        (self.url, self.dim) = (url, dim);
    }

    // Marks the address as failed when its picture cannot load, telling whether the event was its own.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Event::Image { node, ok: false } = event else {
            return false;
        };
        if self.image != Some(*node) {
            return false;
        }
        if let Some(url) = self.url.clone() {
            cx.ui.slot::<Thumbs>().failed.insert(url.clone());
            let dim = self.dim;
            self.set(cx, Some(&url), dim);
        }
        true
    }
}

// ------------ Row Body ------------
// The thumbnail, then the name (with its tooltip, faded while the mod is off) beside an optional badge, and the
// source, version and size below it.

// Returns the words for where a mod came from.
pub fn source_label(kind: ModSourceKind) -> String {
    match kind {
        ModSourceKind::Gamebanana => t("mods.row.source.gamebanana"),
        ModSourceKind::Archive => t("mods.row.source.archive"),
        ModSourceKind::Manual => t("mods.row.source.manual"),
    }
}

// Returns a mod's source, version and size joined into one line, skipping the missing ones.
pub fn meta_line(entry: &ModEntry) -> String {
    let version = entry.version.as_deref().filter(|v| !v.is_empty()).map(|v| format!("v{v}"));
    let size = entry.size_bytes.filter(|n| *n > 0.0).map(fmt_bytes);
    let parts = [Some(source_label(entry.source.kind)), version, size];
    parts.into_iter().flatten().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(", ")
}

pub struct RowBody {
    pub thumb: Thumb,
    pub line: NodeId,
    pub hint: Hint,
    name: NodeId,
    meta: NodeId,
    compact: bool,
    shown: Option<(String, bool, String)>,
}

impl RowBody {
    // Plants a mod's row body at the full size.
    pub fn plant(cx: &mut Cx, parent: NodeId, entry: &ModEntry) -> RowBody {
        RowBody::make(cx, parent, entry, false)
    }

    // Plants a mod's row body in the drawer's compact look.
    pub fn compact(cx: &mut Cx, parent: NodeId, entry: &ModEntry) -> RowBody {
        RowBody::make(cx, parent, entry, true)
    }

    // Plants the thumbnail, the name with its tooltip and the meta line below it.
    fn make(cx: &mut Cx, parent: NodeId, entry: &ModEntry, compact: bool) -> RowBody {
        let (url, dim) = (entry.thumbnail_url.as_deref(), !entry.enabled);
        let thumb = if compact { Thumb::sized(cx, parent, url, dim, 36.0) } else { Thumb::plant(cx, parent, url, dim) };
        let (column, line) = match cx.scene() {
            Some(scene) => {
                let column = scene.add(parent, Content::Group);
                let grow = Style { direction: Direction::Column, grow: 1.0, basis: Dim::Px(0.0), ..flow() };
                scene.set_style(column, Style { min: (Dim::Px(0.0), Dim::Auto), ..grow });
                let line = scene.add(column, Content::Group);
                let row = Style { align: Align::Center, gap: (8.0, 0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() };
                scene.set_style(line, row);
                (column, line)
            }
            None => (parent, parent),
        };
        let tip = HintProps { tip: Some(entry.name.clone()), placement: Placement::Bottom, wrap: None };
        let hint = Hint::plant(cx, line, tip);
        let (name, meta) = match cx.scene() {
            Some(scene) => {
                scene.set_style(hint.node, Style { align: Align::Center, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
                let name = scene.add(hint.node, plain_text());
                let meta = scene.add(column, plain_text());
                let shrink = Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() };
                scene.set_style(name, shrink.clone());
                scene.set_style(meta, shrink);
                (name, meta)
            }
            None => (parent, parent),
        };
        let mut body = RowBody { thumb, line, hint, name, meta, compact, shown: None };
        body.set(cx, entry);
        body
    }

    // Updates the thumbnail, name and meta line, redrawing text only when they changed.
    pub fn set(&mut self, cx: &mut Cx, entry: &ModEntry) {
        self.thumb.set(cx, entry.thumbnail_url.as_deref(), !entry.enabled);
        let shown = (entry.name.clone(), entry.enabled, meta_line(entry));
        if self.shown.as_ref() == Some(&shown) {
            return;
        }
        let tip = HintProps { tip: Some(entry.name.clone()), placement: Placement::Bottom, wrap: None };
        self.hint.set(cx, tip);
        if let Some(scene) = cx.scene() {
            let tint = if entry.enabled { white(1.0) } else { white(0.55) };
            let mut name = label(&shown.0, theme::sans(13.0, 500), tint);
            name.trim = Trim::Ellipsis;
            scene.set_content(self.name, Content::Text(name));
            let (size, tint) = if self.compact { (11.0, white(0.4)) } else { (11.5, white(0.55)) };
            let mut meta = label(&shown.2, theme::sans(size, 400), tint);
            meta.trim = Trim::Ellipsis;
            scene.set_content(self.meta, Content::Text(meta));
        }
        self.shown = Some(shown);
    }

    // Passes the event to the name's tooltip and the thumbnail, telling whether either took it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.hint.event(cx, event) | self.thumb.event(cx, event)
    }

    // Removes the chip together with its tooltip.
    pub fn remove(self, cx: &mut Cx) {
        self.hint.remove(cx);
    }
}

// ------------ Square Buttons ------------
// The 30 px icon buttons beside a row and under the profiles: a faint hairline box that brightens on hover, red for a
// dangerous one, faded while off, with an optional tooltip.

#[derive(Clone, Debug, PartialEq)]
pub struct SquareProps {
    pub label: String,
    pub icon: &'static [&'static str],
    pub size: f32,
    pub tip: Option<String>,
    pub disabled: bool,
    pub danger: bool,
    pub expanded: Option<bool>,
}

// Returns the icon colours of a square button, red for a dangerous one.
fn square_ink(danger: bool) -> Ink {
    if danger {
        Ink::fixed(DANGER_SOFT)
    } else {
        Ink { rest: white(0.55), hover: white(0.85) }
    }
}

pub struct SquareButton {
    pub node: NodeId,
    hint: Option<Hint>,
    icon: NodeId,
    props: Option<SquareProps>,
    hovered: bool,
}

impl SquareButton {
    // Plants a square icon button, inside its tooltip when it has one.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: SquareProps) -> SquareButton {
        let mut hint = props.tip.clone().map(|tip| {
            let props = HintProps { tip: Some(tip), placement: Placement::Bottom, wrap: None };
            Hint::plant(cx, parent, props)
        });
        let holder = hint.as_ref().map_or(parent, |hint| hint.node);
        let Some(scene) = cx.scene() else {
            return SquareButton { node: parent, hint, icon: parent, props: None, hovered: false };
        };
        let node = scene.add(holder, plain_box());
        let icon = plant_icon(scene, node, Icon { shape: props.icon, size: props.size, spin: false }, white(1.0));
        scene.set_input(icon, inert());
        if let Some(hint) = hint.as_mut() {
            hint.focus_with(node);
        }
        let mut button = SquareButton { node, hint, icon, props: None, hovered: false };
        button.dress(scene, props);
        button
    }

    // Returns the button's outermost node, which is its tooltip when it has one.
    pub fn root(&self) -> NodeId {
        self.hint.as_ref().map_or(self.node, |hint| hint.node)
    }

    // Updates the button's tooltip and look, doing nothing when the props are unchanged.
    pub fn set(&mut self, cx: &mut Cx, props: SquareProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        if let (Some(hint), Some(tip)) = (self.hint.as_mut(), props.tip.clone()) {
            hint.set(cx, HintProps { tip: Some(tip), placement: Placement::Bottom, wrap: None });
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Tracks hover and reports a press, ignoring presses while the button is off.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if self.hint.as_mut().is_some_and(|hint| hint.event(cx, event)) {
            return None;
        }
        let props = self.props.clone()?;
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene, &props);
                }
            }
            return None;
        }
        (!props.disabled && activated(cx, self.node, event)).then_some(())
    }

    // Removes the button, or its tooltip holding it, from the scene.
    pub fn remove(self, cx: &mut Cx) {
        match self.hint {
            Some(hint) => hint.remove(cx),
            None => {
                if let Some(scene) = cx.scene() {
                    scene.remove(self.node);
                }
            }
        }
    }

    // Draws the button's box, hover state, spoken label and faded look while off.
    fn dress(&mut self, scene: &mut Scene, props: SquareProps) {
        let rest = plate(white(0.04), Some((white(0.08), false)), RADIUS_UI);
        let border = if props.danger { Color { a: 0.4, ..RED } } else { white(0.08) };
        let hover = plate(white(0.1), Some((border, false)), RADIUS_UI);
        let side = (Dim::Px(30.0), Dim::Px(30.0));
        let style = Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() };
        let access = Access { expanded: props.expanded, ..Access::new(Role::Button, &props.label) };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_style(self.node, style);
        let input = pressable(Focus::Stop, props.disabled);
        scene.set_input(self.node, Input { disabled: false, inert: props.disabled, ..input });
        scene.set_states(self.node, lit(&rest, hover, None));
        scene.set_access(self.node, access);
        scene.set(self.node, Property::Opacity, if props.disabled { 0.3 } else { 1.0 });
        self.shade(scene, &props);
        self.props = Some(props);
    }

    // Redraws the button's icon in its rest or hover colour.
    fn shade(&self, scene: &mut Scene, props: &SquareProps) {
        let ink = square_ink(props.danger);
        scene.set_content(self.icon, Content::Path(glyph(props.icon, ink.drawn(self.hovered))));
        ink_to(scene, self.icon, ink, self.hovered);
    }
}

// ------------ List Sections ------------
// A titled section with its count, and the dashed outline it shows as a drop target while a mod is dragged.
// Each outline look is its own layer under the heading, so changing look is a fade between layers.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Rest,
    Armed,
    Over,
}

// Returns the drop target look for whether a drag is on and whether it is over this list.
pub fn tone(armed: bool, over: bool) -> Tone {
    match (armed, over) {
        (false, _) => Tone::Rest,
        (true, false) => Tone::Armed,
        (true, true) => Tone::Over,
    }
}

// Returns the fill and border colours of a drop target look.
fn tone_look(tone: Tone) -> (Color, Color) {
    match tone {
        Tone::Rest => (white(0.0), white(0.0)),
        Tone::Armed => (white(0.0), Color { a: 0.5, ..ACCENT_B }),
        Tone::Over => (Color { a: 0.1, ..ACCENT_B }, ACCENT_B),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SectionProps {
    pub title: String,
    pub count: Option<usize>,
    pub tone: Option<Tone>,
}

pub struct ModSection {
    pub node: NodeId,
    title: NodeId,
    count: NodeId,
    armed: NodeId,
    over: NodeId,
    compact: bool,
    props: Option<SectionProps>,
}

// Plants one hidden outline layer of a drop target look over the section.
fn tone_layer(scene: &mut Scene, parent: NodeId, tone: Tone, radius: f32) -> NodeId {
    let (fill, border) = tone_look(tone);
    let node = scene.add(parent, Content::Box(plate(fill, Some((border, true)), radius)));
    scene.set_style(node, filled());
    scene.set_input(node, inert());
    scene.set(node, Property::Opacity, 0.0);
    node
}

// Returns how visible the armed and over layers are for a drop target look.
fn layers_lit(tone: Option<Tone>) -> (f32, f32) {
    match tone {
        None | Some(Tone::Rest) => (0.0, 0.0),
        Some(Tone::Armed) => (1.0, 0.0),
        Some(Tone::Over) => (1.0, 1.0),
    }
}

// Returns the outline's margin, padding and corner radius for the full or compact section.
fn outline(compact: bool) -> (Edges<Dim>, Edges<f32>, f32) {
    if compact {
        let side = Edges { left: Dim::Px(-8.0), right: Dim::Px(-8.0), ..zero() };
        (side, Edges { top: 5.0, right: 9.0, bottom: 9.0, left: 9.0 }, 12.0)
    } else {
        (Edges::all(Dim::Px(-8.0)), Edges::all(9.0), RADIUS_UI)
    }
}

impl ModSection {
    // Plants a titled list section at the full size.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: SectionProps) -> ModSection {
        ModSection::make(cx, parent, props, false)
    }

    // Plants a titled list section in the drawer's compact look.
    pub fn compact(cx: &mut Cx, parent: NodeId, props: SectionProps) -> ModSection {
        ModSection::make(cx, parent, props, true)
    }

    // Plants the section with its two outline layers and its heading of title and count.
    fn make(cx: &mut Cx, parent: NodeId, props: SectionProps, compact: bool) -> ModSection {
        let Some(scene) = cx.scene() else {
            let (node, title, count, armed, over) = (parent, parent, parent, parent, parent);
            return ModSection { node, title, count, armed, over, compact, props: None };
        };
        let node = scene.add(parent, plain_box());
        let radius = outline(compact).2;
        let armed = tone_layer(scene, node, Tone::Armed, radius);
        let over = tone_layer(scene, node, Tone::Over, radius);
        let heading = scene.add(node, Content::Group);
        let margin = Edges { bottom: Dim::Px(8.0), ..zero() };
        scene.set_style(heading, Style { align: Align::Baseline, gap: (8.0, 0.0), margin, ..flow() });
        let title = scene.add(heading, plain_text());
        let count = scene.add(heading, plain_text());
        scene.set_style(title, flow());
        let mut section = ModSection { node, title, count, armed, over, compact, props: None };
        section.dress(scene, props);
        section
    }

    // Redraws the section, doing nothing when the props are unchanged.
    pub fn set(&mut self, cx: &mut Cx, props: SectionProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the title and count and fades the outline layers to the new look, at once the first time.
    fn dress(&mut self, scene: &mut Scene, props: SectionProps) {
        let column = Style { direction: Direction::Column, ..flow() };
        let (margin, padding, _) = outline(self.compact);
        let style = match props.tone {
            Some(_) => Style { margin, padding, ..column },
            None => column,
        };
        let (armed, over) = layers_lit(props.tone);
        if self.props.is_some() {
            let fade = motion::css(HOVER_MS);
            scene.animate(self.armed, &[(Property::Opacity, armed)], fade);
            scene.animate(self.over, &[(Property::Opacity, over)], fade);
        } else {
            scene.set(self.armed, Property::Opacity, armed);
            scene.set(self.over, Property::Opacity, over);
        }
        scene.set_style(self.node, style);
        scene.set_access(self.node, Access::new(Role::Region, &props.title));
        let (font, figures) = if self.compact {
            (theme::sans(11.0, 400), theme::mono(11.0, 400))
        } else {
            (theme::display(12.5, 500), theme::display(12.5, 500))
        };
        let mut title = label(&props.title, font, white(0.55));
        if self.compact {
            (title.upper, title.tracking_em) = (true, 0.08);
        }
        scene.set_content(self.title, Content::Text(title));
        let shown = props.count.map(|count| count.to_string()).unwrap_or_default();
        let mut count = label(&shown, figures, white(0.3));
        count.tabular = true;
        scene.set_content(self.count, Content::Text(count));
        let display = if props.count.is_some() { Display::Flex } else { Display::None };
        scene.set_style(self.count, Style { display, ..flow() });
        self.props = Some(props);
    }
}

// ------------ Empty States ------------
// The dashed box a section shows when it has nothing to list: an optional faded icon, a centred line (held to 46
// figures where the web held it), and an optional button. The drawer's compact box is smaller and holds only a line.

#[derive(Clone, Debug, PartialEq)]
pub struct EmptyProps {
    pub icon: Option<&'static [&'static str]>,
    pub text: String,
    pub narrow: bool,
    pub button: Option<ButtonProps>,
}

pub struct Empty {
    pub node: NodeId,
    icon: Option<NodeId>,
    text: NodeId,
    button: Option<ActionButton>,
    compact: bool,
    props: Option<EmptyProps>,
}

impl Empty {
    // Plants a section's empty box at the full size.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: EmptyProps) -> Empty {
        Empty::make(cx, parent, props, false)
    }

    // Plants a compact empty box holding only a line.
    pub fn compact(cx: &mut Cx, parent: NodeId, text: String) -> Empty {
        Empty::make(cx, parent, EmptyProps { icon: None, text, narrow: false, button: None }, true)
    }

    // Plants the dashed empty box with its line, then fills it.
    fn make(cx: &mut Cx, parent: NodeId, props: EmptyProps, compact: bool) -> Empty {
        let Some(scene) = cx.scene() else {
            return Empty { node: parent, icon: None, text: parent, button: None, compact, props: None };
        };
        let (radius, padding) = if compact { (10.0, pad(17.0, 21.0)) } else { (RADIUS_UI, pad(25.0, 33.0)) };
        let node = scene.add(parent, Content::Box(plate(white(0.02), Some((white(0.12), true)), radius)));
        let style = Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 12.0), padding, ..flow() };
        scene.set_style(node, style);
        let text = scene.add(node, plain_text());
        let mut empty = Empty { node, icon: None, text, button: None, compact, props: None };
        empty.set(cx, props);
        empty
    }

    // Updates the empty box's line, icon and button, doing nothing when the props are unchanged.
    pub fn set(&mut self, cx: &mut Cx, props: EmptyProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        let room = if props.narrow { measure(cx, 13.0, 46.0) } else { ROOM };
        if let Some(scene) = cx.scene() {
            let size = if self.compact { 12.5 } else { 13.0 };
            let mut look = label(&props.text, theme::sans(size, 400), white(0.5));
            (look.centered, look.wrap) = (true, Some(room));
            if self.compact {
                look.line_height = RELAXED;
            }
            scene.set_content(self.text, Content::Text(look));
            let max = if props.narrow { Dim::Px(room) } else { Dim::Auto };
            scene.set_style(self.text, Style { max: (max, Dim::Auto), ..flow() });
            let had = self.props.as_ref().and_then(|old| old.icon);
            if had != props.icon {
                if let Some(old) = self.icon.take() {
                    scene.remove(old);
                }
                self.icon = props.icon.map(|shape| {
                    let icon = plant_icon(scene, self.node, Icon { shape, size: 20.0, spin: false }, white(0.3));
                    scene.reorder(icon, 0);
                    icon
                });
            }
        }
        match (props.button.clone(), self.button.as_mut()) {
            (Some(wanted), Some(button)) => button.set(cx, wanted),
            (Some(wanted), None) => self.button = Some(ActionButton::plant(cx, self.node, wanted)),
            (None, _) => {
                if let Some(button) = self.button.take() {
                    button.remove(cx);
                }
            }
        }
        self.props = Some(props);
    }

    // Reports a press of the empty box's button, if it has one.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        self.button.as_mut()?.event(cx, event)
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Update Badge ------------
// The small pill beside a mod's name when GameBanana has a newer file, with the version when it is known.

pub struct Badge {
    pub hint: Hint,
    text: NodeId,
    update: Option<ModUpdate>,
}

// Returns the update badge's tooltip, naming the new version when it is known.
fn badge_tip(update: &ModUpdate) -> HintProps {
    let tip = match update.version.as_deref() {
        Some(version) => tv("mods.row.updateVersionTitle", &[("version", Arg::Text(version.to_string()))]),
        None => t("mods.row.updateTitle"),
    };
    HintProps { tip: Some(tip), placement: Placement::Bottom, wrap: None }
}

impl Badge {
    // Plants the update pill beside a mod's name.
    pub fn plant(cx: &mut Cx, parent: NodeId, update: &ModUpdate) -> Badge {
        let hint = Hint::plant(cx, parent, badge_tip(update));
        let text = match cx.scene() {
            Some(scene) => {
                scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
                let tint = |a: f32| Color { a, ..ACCENT_B };
                let plain = plate(tint(0.15), Some((tint(0.5), false)), 0.0);
                let look = BoxLook { radius: pill(10.5 * 1.5 + 4.0), ..plain };
                let chip = scene.add(hint.node, Content::Box(look));
                scene.set_style(chip, Style { padding: pad(9.0, 2.0), ..flow() });
                let text = scene.add(chip, plain_text());
                scene.set_style(text, flow());
                text
            }
            None => parent,
        };
        let mut badge = Badge { hint, text, update: None };
        badge.set(cx, update);
        badge
    }

    // Updates the badge's tooltip and text, doing nothing when the update is unchanged.
    pub fn set(&mut self, cx: &mut Cx, update: &ModUpdate) {
        if self.update.as_ref() == Some(update) {
            return;
        }
        self.hint.set(cx, badge_tip(update));
        let shown = match update.version.as_deref() {
            Some(version) => tv("mods.row.updateBadgeVersion", &[("version", Arg::Text(version.to_string()))]),
            None => t("common.update"),
        };
        if let Some(scene) = cx.scene() {
            scene.set_content(self.text, Content::Text(label(&shown, theme::sans(10.5, 500), white(0.85))));
        }
        self.update = Some(update.clone());
    }
}

// ------------ Profile Helpers ------------
// What the profiles list and the mod lists share: which profile is shown (the picked one, else the active one), the
// mods in it by name, and the editor's commit.

// Returns the picked profile, else the active one, or none when neither exists.
pub fn selected_profile<'a>(
    profiles: &'a [ModProfile],
    selected: Option<&str>,
    active: &str,
) -> Option<&'a ModProfile> {
    let picked = selected.and_then(|id| profiles.iter().find(|p| p.id == id));
    picked.or_else(|| profiles.iter().find(|p| p.id == active))
}

pub struct Members {
    pub in_profile: HashSet<String>,
    pub members: Vec<ModEntry>,
    pub shown: Vec<ModEntry>,
}

// Tells whether a mod's name contains the lowercase search, with an empty search matching all.
pub fn matches(entry: &ModEntry, query: &str) -> bool {
    query.is_empty() || entry.name.to_lowercase().contains(query)
}

// Returns the installed mods in the profile by name, and those the search still shows.
pub fn profile_members(mods: &[ModEntry], profile: Option<&ModProfile>, query: &str) -> Members {
    let in_profile: HashSet<String> = profile.map(|p| p.mod_ids.iter().cloned().collect()).unwrap_or_default();
    let listed: Vec<ModEntry> = mods.iter().filter(|m| in_profile.contains(&m.mod_id)).cloned().collect();
    let members = by_name(&listed);
    let shown = members.iter().filter(|m| matches(m, query)).cloned().collect();
    Members { in_profile, members, shown }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditMode {
    New,
    Rename,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Commit {
    Nothing,
    Create(String),
    Rename { profile_id: String, name: String },
}

// Tells what saving the typed name does: create, rename, or nothing when blank or unchanged.
pub fn commit_of(mode: Option<EditMode>, draft: &str, selected: Option<&ModProfile>) -> Commit {
    let name = draft.trim();
    match (mode, selected) {
        _ if name.is_empty() => Commit::Nothing,
        (Some(EditMode::New), _) => Commit::Create(name.to_string()),
        (Some(EditMode::Rename), Some(profile)) if profile.name != name => {
            Commit::Rename { profile_id: profile.id.clone(), name: name.to_string() }
        }
        _ => Commit::Nothing,
    }
}

// ------------ Tests ------------
// The meta line, name order, the profile shown and its members, the editor's commit, the section tones and the
// compact section outline.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc_mods::ModSource;

    fn entry(id: &str, name: &str) -> ModEntry {
        ModEntry { mod_id: id.to_string(), name: name.to_string(), ..ModEntry::default() }
    }

    fn profile(id: &str, name: &str, mods: &[&str]) -> ModProfile {
        ModProfile {
            id: id.to_string(),
            name: name.to_string(),
            mod_ids: mods.iter().map(|m| m.to_string()).collect(),
            ..ModProfile::default()
        }
    }

    #[test]
    fn the_meta_line_names_the_source_then_version_and_size() {
        let mut mod_entry = entry("a", "Hat");
        mod_entry.source = ModSource { kind: ModSourceKind::Gamebanana, ..ModSource::default() };
        assert_eq!(meta_line(&mod_entry), "GameBanana");
        mod_entry.version = Some("1.2".to_string());
        mod_entry.size_bytes = Some(0.0);
        assert_eq!(meta_line(&mod_entry), "GameBanana, v1.2");
        mod_entry.size_bytes = Some(2048.0);
        assert_eq!(meta_line(&mod_entry), format!("GameBanana, v1.2, {}", fmt_bytes(2048.0)));
        assert_eq!(meta_line(&entry("b", "Coat")), "Imported");
    }

    #[test]
    fn names_sort_without_case_and_lowercase_first_on_a_tie() {
        let sorted = by_name(&[entry("1", "beta"), entry("2", "Alpha"), entry("3", "alpha")]);
        let names: Vec<&str> = sorted.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Alpha", "beta"]);
        let accented = by_name(&[entry("1", "fox"), entry("2", "école"), entry("3", "eagle")]);
        let names: Vec<&str> = accented.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["eagle", "école", "fox"]);
    }

    #[test]
    fn the_shown_profile_is_the_picked_one_else_the_active_one() {
        let profiles = vec![profile("p1", "Main", &[]), profile("p2", "Alt", &[])];
        assert_eq!(selected_profile(&profiles, Some("p2"), "p1").map(|p| p.id.as_str()), Some("p2"));
        assert_eq!(selected_profile(&profiles, Some("gone"), "p1").map(|p| p.id.as_str()), Some("p1"));
        assert_eq!(selected_profile(&profiles, None, "p9"), None);
    }

    #[test]
    fn members_are_the_profiles_installed_mods_by_name_and_the_search_narrows_them() {
        let mods = vec![entry("a", "Zed"), entry("b", "Bow"), entry("c", "Cap")];
        let shown = profile("p", "Main", &["a", "b", "x"]);
        let found = profile_members(&mods, Some(&shown), "");
        assert_eq!(found.members.iter().map(|m| m.mod_id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        assert!(found.in_profile.contains("x"));
        let narrowed = profile_members(&mods, Some(&shown), "ze");
        assert_eq!(narrowed.shown.len(), 1);
        assert!(profile_members(&mods, None, "").members.is_empty());
    }

    #[test]
    fn a_commit_creates_renames_or_does_nothing() {
        let main = profile("p1", "Main", &[]);
        assert_eq!(commit_of(Some(EditMode::New), "  Raid ", None), Commit::Create("Raid".to_string()));
        assert_eq!(commit_of(Some(EditMode::New), "   ", None), Commit::Nothing);
        let renamed = Commit::Rename { profile_id: "p1".to_string(), name: "Raid".to_string() };
        assert_eq!(commit_of(Some(EditMode::Rename), "Raid", Some(&main)), renamed);
        assert_eq!(commit_of(Some(EditMode::Rename), "Main", Some(&main)), Commit::Nothing);
        assert_eq!(commit_of(Some(EditMode::Rename), "Raid", None), Commit::Nothing);
        assert_eq!(commit_of(None, "Raid", Some(&main)), Commit::Nothing);
    }

    #[test]
    fn tones_light_the_target_and_the_compact_outline_keeps_its_side_bleed() {
        assert_eq!((tone(false, true), tone(true, false), tone(true, true)), (Tone::Rest, Tone::Armed, Tone::Over));
        assert_eq!(tone_look(Tone::Armed).1, Color { a: 0.5, ..ACCENT_B });
        assert_eq!(tone_look(Tone::Over).0, Color { a: 0.1, ..ACCENT_B });
        assert_eq!((layers_lit(None), layers_lit(Some(Tone::Rest))), ((0.0, 0.0), (0.0, 0.0)));
        assert_eq!((layers_lit(Some(Tone::Armed)), layers_lit(Some(Tone::Over))), ((1.0, 0.0), (1.0, 1.0)));
        assert_eq!(square_ink(true), Ink::fixed(DANGER_SOFT));
        let (margin, padding, radius) = outline(true);
        assert_eq!(
            (margin.left, margin.top, padding.top, padding.bottom, radius),
            (Dim::Px(-8.0), Dim::Px(0.0), 5.0, 9.0, 12.0)
        );
        assert_eq!(outline(false).2, RADIUS_UI);
        assert!(matches!(stripes(), Fill::Stripes { angle, .. } if angle == 135.0));
    }
}
