// ------------ Install Dialog Side ------------
// The install dialog's left pane: the game's still, icon, name, version, size summary, disk bar and drive line.
// Also the path and space maths and the pieces both panes draw with, quality cards and the details line included.

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role};
use peebify_ui::image::ImageLook;
use peebify_ui::look::{Align, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill};
use peebify_ui::look::{Position, Shadow, Style};
use peebify_ui::runs::{Run, Trim};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::text::{Font, LineHeight, TextLook};
use peebify_ui::Color;

use super::install_modal_body::INVALID_PATH_CHARS;
use crate::views::app::Cx;
use crate::views::components::ui::panels::pulse;
use crate::views::components::ui::tooltip::{Hint, HintProps, WRAPPED};
use crate::views::components::ui::{activated, flow, label, lit, pad, plant_icon, plate, pressable, Icon, Ink};
use crate::views::data::games::{game, is_managed, GameId, ResourceQuality};
use crate::views::lib::assets;
use crate::views::lib::custom_media::icon_fallback;
use crate::views::lib::format::fmt_bytes;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{ALERT_TRIANGLE, EXTERNAL_LINK, HARD_DRIVE};
use crate::views::lib::ipc::{DEFAULT_RESOURCE_QUALITY, RESOURCE_QUALITY_OPTIONS};
use crate::views::lib::ipc_games::InstallPreview;
use crate::views::lib::motion::{css, HOVER_MS};
use crate::views::theme::WARNING;
use crate::views::theme::{self, black, pill, white, ACCENT_A, ACCENT_B, CLEAR, DANGER, DANGER_SOFT, RADIUS_UI};

pub const LINK: Ink = Ink { rest: white(0.75), hover: white(1.0) };
pub const RETRY: Ink = Ink { rest: white(0.6), hover: white(1.0) };

const WIDTH: f32 = 250.0;
const ICON: f32 = 44.0;
const WRAPS: f32 = 100_000.0;
const SEPARATORS: [char; 2] = ['\\', '/'];
const DIM: Color = Color { r: 10, g: 10, b: 14, a: 1.0 };
const UNKNOWN: &str = "\u{2014}";
const VERSION_LINE: f32 = 12.0 * 1.5;
const PACK_CARD: f32 = 18.0 + 12.5 * 1.5 + 11.0 * 1.5;
const STEAM_TALL: f32 = 380.0;
const MANAGED_TALL: f32 = 260.0;
const BETA_TALL: f32 = 76.0;
const QUALITY_TALL: f32 = 226.0;
const VOICE_TALL: f32 = 72.0;
const PACKS_TALL: f32 = 155.0;
const SIDE_LEAST: f32 = 290.0;
const DETAILS_LINE: f32 = 11.5 * 1.5;

// ------------ Space Maths ------------
// What the install takes (its size on disk, else its download), what it needs free while installing, whether the
// drive is short of that, what is left after, and the used and install shares of the drive for the bar.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Space {
    pub install: Option<f64>,
    pub required: Option<f64>,
    pub short: bool,
    pub free_after: Option<f64>,
    pub used_pct: f64,
    pub install_pct: f64,
}

// Works out what the install takes and needs, whether the drive is short, and the bar's shares.
pub fn space(preview: Option<&InstallPreview>, free: f64, total: f64) -> Space {
    let install = preview.and_then(|p| p.install_bytes.or(p.download_bytes));
    let required = preview.and_then(|p| p.required_bytes).or(install);
    let share = |bytes: f64| if total > 0.0 { bytes / total * 100.0 } else { 0.0 };
    Space {
        install,
        required,
        short: required.is_some_and(|needed| free > 0.0 && free < needed),
        free_after: install.filter(|_| free > 0.0).map(|bytes| (free - bytes).max(0.0)),
        used_pct: share(total - free),
        install_pct: install.map_or(0.0, share),
    }
}

// Formats a size, marked approximate when asked, or a dash when it is unknown or zero.
pub fn fmt_size(bytes: Option<f64>, approximate: bool) -> String {
    match bytes.filter(|bytes| *bytes > 0.0) {
        Some(bytes) => format!("{}{}", if approximate { "~" } else { "" }, fmt_bytes(bytes)),
        None => UNKNOWN.to_string(),
    }
}

// Returns the path's drive letter with its colon, or empty when the path has none.
pub fn drive_of(path: &str) -> String {
    let mut chars = path.chars();
    match (chars.next(), chars.next()) {
        (Some(letter), Some(':')) if letter.is_ascii_alphabetic() => format!("{}:", letter.to_ascii_uppercase()),
        _ => String::new(),
    }
}

// Returns the drive's free and total line, or a checking note while the space is unknown.
pub fn drive_text(path: &str, free: f64, total: f64) -> String {
    if free <= 0.0 || total <= 0.0 {
        return t("install.drive.checking");
    }
    let (free, total) = (Arg::Text(fmt_bytes(free)), Arg::Text(fmt_bytes(total)));
    match drive_of(path) {
        drive if drive.is_empty() => tv("install.drive.free", &[("free", free), ("total", total)]),
        drive => tv("install.drive.freeOnDrive", &[("drive", Arg::Text(drive)), ("free", free), ("total", total)]),
    }
}

// Returns the accent gradient the install share is filled with.
fn accent() -> Fill {
    Fill::Linear { angle: 135.0, stops: vec![(0.0, ACCENT_A), (1.0, ACCENT_B)] }
}

// ------------ Path Rules ------------
// The game's folder name without the characters Windows refuses in a path (and no trailing dots or spaces), added to
// a picked folder unless it already ends in it; the parent and leaf of a path; and how deep a path is.

// Returns the game's folder name without the characters Windows refuses or trailing dots and spaces.
pub fn folder_name_for(name: &str) -> String {
    let kept: String = name.chars().filter(|c| !INVALID_PATH_CHARS.contains(c)).collect();
    kept.trim().trim_end_matches(|c: char| c == '.' || c.is_whitespace()).to_string()
}

// Adds the game's folder to a picked folder, unless the pick already ends in it.
pub fn with_game_folder(picked: &str, folder: &str) -> String {
    if folder.is_empty() {
        return picked.to_string();
    }
    let trimmed = picked.trim_end_matches(SEPARATORS);
    let last = trimmed.rsplit(SEPARATORS).next().unwrap_or_default();
    if last.to_lowercase() == folder.to_lowercase() {
        return trimmed.to_string();
    }
    format!("{trimmed}\\{folder}")
}

// Returns the last part of a path, ignoring trailing separators.
pub fn leaf_of(path: &str) -> &str {
    let trimmed = path.trim_end_matches(SEPARATORS);
    trimmed.rfind(SEPARATORS).map_or(trimmed, |cut| &trimmed[cut + 1..])
}

// Returns a path without its last part, keeping the separator before it.
pub fn parent_of(path: &str) -> &str {
    let trimmed = path.trim_end_matches(SEPARATORS);
    &trimmed[..trimmed.len() - leaf_of(trimmed).len()]
}

// Returns the path's length in UTF-16 units, ignoring trailing separators.
pub fn root_length(path: &str) -> usize {
    path.trim_end_matches(SEPARATORS).encode_utf16().count()
}

// Tells whether the path is longer than the game allows, never when there is no limit.
pub fn too_deep(path: &str, max_root_length: f64) -> bool {
    max_root_length > 0.0 && root_length(path) as f64 > max_root_length
}

// ------------ Pieces ------------
// Small parts both panes draw with: text, labelled sections, slots kept out of layout while empty, callouts.
// Buttons drawn as links brighten on hover, and Retry also underlines.

// Adds a text node that may shrink below its content's width.
pub fn words(scene: &mut Scene, parent: NodeId, look: TextLook) -> NodeId {
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    node
}

// Returns a text look that wraps at the given size, weight, colour and line height.
pub fn wrapped(text: &str, size: f32, weight: u16, color: Color, leading: f32) -> TextLook {
    let mut look = label(text, theme::sans(size, weight), color);
    (look.wrap, look.line_height) = (Some(WRAPS), LineHeight::Times(leading));
    look
}

// Returns the small capitals look of a section label.
pub fn section_label(text: &str) -> TextLook {
    let mut look = label(text, theme::sans(11.0, 500), white(0.55));
    (look.upper, look.tracking_em) = (true, 0.6 / 11.0);
    look
}

// Returns a column style with the given gap between children.
pub fn column(gap: f32) -> Style {
    Style { direction: Direction::Column, gap: (0.0, gap), ..flow() }
}

// Returns the faint card box with a hairline that the options sit in.
pub fn card() -> BoxLook {
    plate(white(0.04), Some((white(0.08), false)), RADIUS_UI)
}

// Adds a warning callout with its sign, red when it is a danger.
pub fn callout(scene: &mut Scene, parent: NodeId, text: &str, danger: bool, lift: f32) {
    let (tone, icon) = if danger { (DANGER, DANGER_SOFT) } else { (WARNING, WARNING) };
    let look = plate(Color { a: 0.08, ..tone }, Some((Color { a: 0.3, ..tone }, false)), RADIUS_UI);
    let node = scene.add(parent, Content::Box(look));
    scene.set_style(node, Style { align: Align::Start, gap: (9.0, 0.0), padding: pad(13.0, 11.0), ..flow() });
    let sign = plant_icon(scene, node, Icon { shape: ALERT_TRIANGLE, size: 15.0, spin: false }, icon);
    let top = Edges { top: Dim::Px(lift), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(sign, Style { size: (Dim::Px(15.0), Dim::Px(15.0)), shrink: 0.0, margin: top, ..flow() });
    let text = words(scene, node, wrapped(text, 12.5, 400, white(0.85), 1.5));
    scene.set_style(text, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
}

#[derive(Default)]
pub struct Slot {
    pub node: Option<NodeId>,
    pub inner: Option<NodeId>,
}

impl Slot {
    // Plants an empty slot that stays out of layout until filled.
    pub fn plant(scene: &mut Scene, parent: NodeId) -> Slot {
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { display: Display::None, ..flow() });
        Slot { node: Some(node), inner: None }
    }

    // Replaces the slot's contents with a new inner box of the given style and shows the slot.
    pub fn fill(&mut self, scene: &mut Scene, style: Style) -> Option<NodeId> {
        self.clear(scene);
        let node = self.node?;
        scene.set_style(node, column(0.0));
        let inner = scene.add(node, Content::Group);
        scene.set_style(inner, style);
        self.inner = Some(inner);
        Some(inner)
    }

    // Removes the slot's contents and takes it out of layout again.
    pub fn clear(&mut self, scene: &mut Scene) {
        if let Some(inner) = self.inner.take() {
            scene.remove(inner);
        }
        if let Some(node) = self.node {
            scene.set_style(node, Style { display: Display::None, ..flow() });
        }
    }
}

pub struct LinkButton {
    pub node: NodeId,
    text: NodeId,
    words: String,
    size: f32,
    ink: Ink,
    underline: bool,
    hovered: bool,
    disabled: bool,
}

impl LinkButton {
    // Plants a button drawn as a link, with an optional icon, underlining on hover when it is Retry.
    pub fn plant(scene: &mut Scene, parent: NodeId, icon: Option<Icon>, said: &str, size: f32, ink: Ink) -> LinkButton {
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { align: Align::Center, gap: (5.0, 0.0), shrink: 0.0, ..flow() });
        if let Some(icon) = icon {
            plant_icon(scene, node, icon, white(1.0));
        }
        let text = words(scene, node, label("", theme::sans(size, 400), white(1.0)));
        let underline = ink == RETRY;
        let words = said.to_string();
        let mut link = LinkButton { node, text, words, size, ink, underline, hovered: false, disabled: false };
        link.shade(scene, false);
        link
    }

    // Dims the link and makes it inert while disabled, doing nothing when unchanged.
    pub fn set_disabled(&mut self, scene: &mut Scene, disabled: bool) {
        if disabled != self.disabled {
            self.disabled = disabled;
            self.shade(scene, true);
        }
    }

    // Draws the link's text, input and opacity for its hover and disabled state, eased when asked.
    fn shade(&mut self, scene: &mut Scene, eased: bool) {
        let lined = self.underline && self.hovered;
        let weight = if self.underline { 500 } else { 400 };
        scene.set_content(self.text, Content::Text(link_look(&self.words, theme::sans(self.size, weight), lined)));
        let input = pressable(Focus::Stop, self.disabled);
        scene.set_input(self.node, Input { disabled: false, inert: self.disabled, ..input });
        scene.set_access(self.node, Access::new(Role::Button, &self.words));
        let dim = if self.disabled { 0.5 } else { 1.0 };
        let opacity = self.ink.opacity(self.hovered) * dim;
        if eased {
            scene.animate(self.node, &[(Property::Opacity, opacity)], css(HOVER_MS));
        } else {
            scene.set(self.node, Property::Opacity, opacity);
        }
    }

    // Follows hover on the link and reports a press while it is enabled.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                let scene = cx.scene()?;
                self.shade(scene, true);
            }
            return None;
        }
        (!self.disabled && activated(cx, self.node, event)).then_some(())
    }
}

// Returns the link's text look, underlined when asked.
fn link_look(text: &str, font: Font, underline: bool) -> TextLook {
    let mut look = label(text, font, white(1.0));
    if underline {
        look.runs = vec![Run { range: 0..text.len(), underline: true, ink_underline: true, ..Run::default() }];
    }
    look
}

// Adds a section with its small capitals label and returns the section to fill.
pub fn section(scene: &mut Scene, parent: NodeId, title: &str) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, column(7.0));
    words(scene, node, section_label(title));
    node
}

// Adds a numbered step card, pressable with an external link icon when it opens a page.
fn step_row(scene: &mut Scene, parent: NodeId, step: u8, title: &str, text: &str, link: bool) -> NodeId {
    let rest = card();
    let node = scene.add(parent, Content::Box(rest.clone()));
    scene.set_style(node, Style { align: Align::Center, gap: (12.0, 0.0), padding: pad(13.0, 12.0), ..flow() });
    if link {
        scene.set_input(node, pressable(Focus::Stop, false));
        scene.set_states(node, lit(&rest, plate(white(0.08), Some((white(0.08), false)), RADIUS_UI), Some(0.99)));
        scene.set_access(node, Access::new(Role::Button, title));
    }
    let badge = scene.add(node, Content::Box(BoxLook { radius: pill(24.0), ..plate(white(0.1), None, 0.0) }));
    let square = (Dim::Px(24.0), Dim::Px(24.0));
    scene.set_style(badge, Style { size: square, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() });
    words(scene, badge, label(&step.to_string(), theme::sans(12.0, 600), white(1.0)));
    let lines = scene.add(node, Content::Group);
    let filling = Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() };
    scene.set_style(lines, Style { direction: Direction::Column, ..filling });
    words(scene, lines, label(title, theme::sans(13.0, 500), white(1.0)));
    words(scene, lines, wrapped(text, 12.0, 400, white(0.55), 1.5));
    if link {
        plant_icon(scene, node, Icon { shape: EXTERNAL_LINK, size: 14.0, spin: false }, white(0.55));
    }
    node
}

// Plants the Steam guide text and its two steps, returning the first step when it opens a help page.
pub fn steam_guide(scene: &mut Scene, pane: NodeId, id: GameId) -> Option<NodeId> {
    let shown = game(id);
    let name = [("game", Arg::Text(shown.name.to_string()))];
    let text = shown.beta_note().unwrap_or_else(|| tv("install.steam.body", &name));
    words(scene, pane, wrapped(&text, 13.0, 400, white(0.65), 1.55));
    let steps = scene.add(pane, Content::Group);
    scene.set_style(steps, column(8.0));
    let url = shown.install_help_url.is_some();
    let install = (t("install.steam.stepInstall"), tv("install.steam.stepInstallText", &name));
    let first = step_row(scene, steps, 1, &install.0, &install.1, url);
    step_row(scene, steps, 2, &t("install.locateInstall"), &t("install.steam.stepLocateText"), false);
    url.then_some(first)
}

// Adds a pulsing placeholder in a row as tall as the line it stands for.
pub fn bone_line(scene: &mut Scene, parent: NodeId, bone_size: (f32, f32), line: f32, top: f32) -> NodeId {
    let row = scene.add(parent, Content::Group);
    let margin = Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(row, Style { align: Align::Center, size: (Dim::Auto, Dim::Px(line)), margin, ..flow() });
    bone(scene, row, bone_size.0, bone_size.1, 0.0)
}

// Adds a pulsing rounded placeholder of the given size.
pub fn bone(scene: &mut Scene, parent: NodeId, width: f32, height: f32, top: f32) -> NodeId {
    let look = BoxLook { radius: pill(height), ..plate(white(0.1), None, 0.0) };
    let node = scene.add(parent, Content::Box(look));
    let margin = Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(node, Style { size: (Dim::Px(width), Dim::Px(height)), margin, shrink: 0.0, ..flow() });
    pulse(scene, node);
    node
}

// Adds a thin usage bar track, filled to the given share when one is given.
pub fn usage_bar(scene: &mut Scene, parent: NodeId, fill: Option<(f64, Fill)>) {
    let track = scene.add(parent, Content::Box(BoxLook { radius: pill(4.0), ..plate(white(0.1), None, 0.0) }));
    let margin = Edges { top: Dim::Px(5.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(track, Style { size: (Dim::Auto, Dim::Px(4.0)), margin, ..flow() });
    scene.set_clip(track, Clip::Rounded(pill(4.0)));
    if let Some((share, fill)) = fill {
        let part = scene.add(track, Content::Box(BoxLook { fill, radius: pill(4.0), ..BoxLook::default() }));
        scene.set_style(part, Style { size: (Dim::Pct(share as f32), Dim::Pct(100.0)), ..flow() });
    }
}

// ------------ The Pictures ------------
// What the pane paints, the game's own still across it and its own icon, with the size each is drawn at, so both can
// be decoded before the dialog opens. The still is as tall as the dialog, estimated from the parts the game shows.

// Returns the game's still wallpaper as an image, if it has one.
fn still_look(id: GameId) -> Option<ImageLook> {
    assets::source(game(id).wallpaper_static).map(ImageLook::of)
}

// Returns the game's icon as a rounded image, if it has one.
fn icon_look(id: GameId) -> Option<ImageLook> {
    icon_fallback(id).map(|source| ImageLook { radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) })
}

// Estimates how tall the dialog is for this game from the parts it shows.
pub fn art_height(id: GameId) -> f32 {
    let shown = game(id);
    if !is_managed(id) {
        return STEAM_TALL;
    }
    let parts = [
        (shown.beta_note().is_some(), BETA_TALL),
        (shown.resource_quality_choice, QUALITY_TALL),
        (shown.voice_pack_choice, VOICE_TALL),
        (shown.content_pack_choice, PACKS_TALL),
    ];
    let tall = parts.iter().filter(|(shows, _)| *shows).map(|(_, tall)| tall).sum::<f32>() + MANAGED_TALL;
    tall.max(SIDE_LEAST)
}

// Returns the still and icon the pane paints, each with its drawn size, for decoding early.
pub fn pictures(id: GameId) -> Vec<(ImageLook, (f32, f32))> {
    let still = still_look(id).map(|look| (look, (WIDTH, art_height(id))));
    still.into_iter().chain(icon_look(id).map(|look| (look, (ICON, ICON)))).collect()
}

// ------------ The Pane ------------
// The still covers the pane under a wash that darkens downward, with the identity and the summary at the bottom.
// The summary dims while sizes are fetched again.

#[derive(Clone, Debug, PartialEq)]
pub struct SideProps {
    pub id: GameId,
    pub preview: Option<InstallPreview>,
    pub pending: bool,
    pub refreshing: bool,
    pub path: String,
    pub free: f64,
    pub total: f64,
}

pub struct InstallSide {
    pub node: NodeId,
    version: (NodeId, Option<NodeId>),
    summary: Option<(NodeId, Option<NodeId>)>,
    drawn: Option<SideProps>,
}

// Returns a style that covers its parent edge to edge.
fn cover() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

// Adds the version line's text under the game's name.
fn version_line(scene: &mut Scene, parent: NodeId, text: &str) -> NodeId {
    words(scene, parent, label(text, theme::sans(12.0, 400), white(0.6)))
}

// Returns the wash that darkens the still towards the bottom.
fn wash() -> Fill {
    let at = |a: f32| Color { a, ..DIM };
    Fill::Linear { angle: 180.0, stops: vec![(0.0, at(0.1)), (0.45, at(0.55)), (1.0, at(0.95))] }
}

impl InstallSide {
    // Plants the side pane with its backdrop layers, icon, name, version line and summary.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: SideProps) -> InstallSide {
        let shown = game(props.id);
        let (still, icon_look) = (still_look(props.id), icon_look(props.id));
        let Some(scene) = cx.scene() else {
            return InstallSide { node: parent, version: (parent, None), summary: None, drawn: None };
        };
        let node = scene.add(parent, Content::Group);
        let style = Style {
            direction: Direction::Column,
            justify: Align::End,
            gap: (0.0, 16.0),
            padding: Edges::all(20.0),
            size: (Dim::Px(WIDTH), Dim::Auto),
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(node, style);
        let fallback = &shown.wallpaper_fallback;
        let mut layers = vec![Content::Box(BoxLook { fill: fallback.wash(), ..BoxLook::default() })];
        layers.push(Content::Box(BoxLook { fill: fallback.glow(), ..BoxLook::default() }));
        if let Some(look) = still {
            layers.push(Content::Image(look));
        }
        layers.push(Content::Box(BoxLook { fill: wash(), ..BoxLook::default() }));
        for layer in layers {
            let back = scene.add(node, layer);
            scene.set_style(back, cover());
            scene.set_input(back, Input { hit: Hit::None, ..Input::default() });
        }
        let identity = scene.add(node, Content::Group);
        scene.set_style(identity, Style { direction: Direction::Column, gap: (0.0, 10.0), ..flow() });
        let shadow = Shadow { dx: 0.0, dy: 6.0, blur: 16.0, spread: 0.0, color: black(0.5), inset: false };
        let frame = BoxLook { shadows: vec![shadow], ..plate(CLEAR, None, RADIUS_UI) };
        let holder = scene.add(identity, Content::Box(frame));
        scene.set_style(
            holder,
            Style { size: (Dim::Px(ICON), Dim::Px(ICON)), align_self: Some(Align::Start), ..flow() },
        );
        let icon = match icon_look {
            Some(look) => Content::Image(look),
            None => Content::Box(plate(white(0.06), None, RADIUS_UI)),
        };
        let picture = scene.add(holder, icon);
        scene.set_style(picture, Style { size: (Dim::Pct(100.0), Dim::Pct(100.0)), ..flow() });
        let words = scene.add(identity, Content::Group);
        scene.set_style(words, Style { direction: Direction::Column, ..flow() });
        let mut name = label(shown.name, theme::display(19.0, 600), white(1.0));
        (name.wrap, name.line_height) = (Some(WRAPS), LineHeight::Times(1.2));
        let name = scene.add(words, Content::Text(name));
        scene.set_style(name, flow());
        let version = scene.add(words, Content::Group);
        let below = Edges { top: Dim::Px(3.0), ..Edges::all(Dim::Px(0.0)) };
        let line = (Dim::Auto, Dim::Px(VERSION_LINE));
        scene.set_style(version, Style { align: Align::Center, margin: below, size: line, ..flow() });
        let summary = is_managed(props.id).then(|| {
            let summary = scene.add(node, Content::Group);
            let style =
                Style { direction: Direction::Column, padding: Edges { top: 14.0, ..Edges::all(0.0) }, ..flow() };
            scene.set_style(summary, style);
            summary
        });
        let summary = summary.map(|node| (node, None));
        let mut side = InstallSide { node, version: (version, None), summary, drawn: None };
        side.dress(scene, props);
        side
    }

    // Draws the pane again when its props have changed.
    pub fn set(&mut self, cx: &mut Cx, props: SideProps) {
        if self.drawn.as_ref() == Some(&props) {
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

    // Draws the version line and the summary again, dimming the summary while sizes refresh.
    fn dress(&mut self, scene: &mut Scene, props: SideProps) {
        let was = self.drawn.take();
        let (line, old) = self.version;
        if let Some(old) = old {
            scene.remove(old);
        }
        let version = props.preview.as_ref().and_then(|preview| preview.version.clone());
        let shown = match (is_managed(props.id), version) {
            (false, _) => version_line(scene, line, &t("install.distributedSteam")),
            (true, Some(version)) => {
                let words = tv("install.version", &[("version", Arg::Text(version))]);
                version_line(scene, line, &words)
            }
            (true, None) if props.pending => bone(scene, line, 72.0, 11.0, 0.0),
            (true, None) => version_line(scene, line, &t("install.versionUnavailable")),
        };
        self.version = (line, Some(shown));
        if let Some((summary, old)) = self.summary {
            if let Some(old) = old {
                scene.remove(old);
            }
            self.summary = Some((summary, Some(Self::summary(scene, summary, &props))));
            let dim = if props.refreshing { 0.6 } else { 1.0 };
            match was {
                Some(_) => scene.animate(summary, &[(Property::Opacity, dim)], css(HOVER_MS)),
                None => scene.set(summary, Property::Opacity, dim),
            }
        }
        self.drawn = Some(props);
    }

    // Adds the size summary rows, the drive usage bar and the drive line, with placeholders while pending.
    fn summary(scene: &mut Scene, parent: NodeId, props: &SideProps) -> NodeId {
        let inner = scene.add(parent, Content::Group);
        scene.set_style(inner, Style { direction: Direction::Column, gap: (0.0, 9.0), ..flow() });
        let preview = props.preview.as_ref();
        let room = space(preview, props.free, props.total);
        let approximate = preview.is_some_and(|preview| preview.approximate);
        let sized = |bytes: Option<f64>| preview.map_or_else(|| UNKNOWN.to_string(), |_| fmt_size(bytes, approximate));
        let mut lines = vec![(t("install.summary.download"), sized(preview.and_then(|p| p.download_bytes)))];
        if preview.is_none_or(|preview| preview.install_bytes.is_some()) {
            lines.push((t("install.summary.sizeOnDisk"), sized(preview.and_then(|p| p.install_bytes))));
        }
        let after = room.free_after.map_or_else(|| UNKNOWN.to_string(), fmt_bytes);
        lines.push((t("install.summary.freeAfter"), after));
        for (name, value) in lines {
            let row = scene.add(inner, Content::Group);
            scene.set_style(row, Style { align: Align::Center, justify: Align::Between, ..flow() });
            let mut look = label(&name, theme::sans(12.5, 400), white(0.55));
            look.tabular = true;
            let name = scene.add(row, Content::Text(look));
            scene.set_style(name, flow());
            if props.pending {
                bone(scene, row, 56.0, 11.0, 0.0);
            } else {
                let mut look = label(&value, theme::sans(12.5, 500), white(1.0));
                look.tabular = true;
                let value = scene.add(row, Content::Text(look));
                scene.set_style(value, flow());
            }
        }
        let bar = scene.add(inner, Content::Box(BoxLook { radius: pill(6.0), ..plate(white(0.1), None, 0.0) }));
        scene.set_style(bar, Style { size: (Dim::Auto, Dim::Px(6.0)), ..flow() });
        scene.set_clip(bar, Clip::Rounded(pill(6.0)));
        let used = scene.add(bar, Content::Box(plate(white(0.3), None, 0.0)));
        scene.set_style(used, Style { size: (Dim::Pct(room.used_pct as f32), Dim::Pct(100.0)), ..flow() });
        let taken = scene.add(bar, Content::Box(BoxLook { fill: accent(), ..BoxLook::default() }));
        scene.set_style(taken, Style { size: (Dim::Pct(room.install_pct as f32), Dim::Pct(100.0)), ..flow() });
        let line = scene.add(inner, Content::Group);
        scene.set_style(line, Style { align: Align::Center, gap: (6.0, 0.0), ..flow() });
        let ink = if room.short { WARNING } else { white(0.5) };
        plant_icon(scene, line, Icon { shape: HARD_DRIVE, size: 12.0, spin: false }, ink);
        let mut look = label(&drive_text(&props.path, props.free, props.total), theme::sans(11.5, 400), ink);
        (look.wrap, look.tabular) = (Some(WRAPS), true);
        let words = scene.add(line, Content::Text(look));
        scene.set_style(words, Style { shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        inner
    }
}

// ------------ The Details Line ------------
// The details line is one line high whatever it holds, cut with an ellipsis and told in full by its tooltip.
// So picking packs never makes it wrap and the dialog keeps its size.

#[derive(Clone, Debug, PartialEq)]
pub enum DetailsLook {
    Hidden,
    Pending,
    Line { text: String, failed: bool },
}

pub struct Details {
    row: NodeId,
    pub hint: Hint,
    text: NodeId,
    bone: Option<NodeId>,
    pub retry: Option<LinkButton>,
    drawn: Option<DetailsLook>,
}

impl Details {
    // Plants the details line, hidden, with its tooltip and empty text.
    pub fn plant(cx: &mut Cx, pane: NodeId) -> Option<Details> {
        let row = cx.scene().map(|scene| {
            let row = scene.add(pane, Content::Group);
            scene.set_style(row, details_style(&DetailsLook::Hidden));
            row
        })?;
        let hint = Hint::plant(cx, row, HintProps::default());
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { align: Align::Center, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let text = words(scene, hint.node, details_words(""));
        Some(Details { row, hint, text, bone: None, retry: None, drawn: None })
    }

    // Draws the details line for its look, with a placeholder or Retry, only when it changed.
    pub fn draw(&mut self, cx: &mut Cx, look: DetailsLook) {
        if self.drawn.as_ref() == Some(&look) {
            return;
        }
        let tip = match &look {
            DetailsLook::Line { text, .. } => Some(text.clone()),
            DetailsLook::Hidden | DetailsLook::Pending => None,
        };
        self.hint.set(cx, HintProps { tip: tip.clone(), wrap: Some(WRAPPED), ..HintProps::default() });
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_style(self.row, details_style(&look));
        if let Some(bone) = self.bone.take() {
            scene.remove(bone);
        }
        if let Some(retry) = self.retry.take() {
            scene.remove(retry.node);
        }
        scene.set_content(self.text, Content::Text(details_words(tip.as_deref().unwrap_or_default())));
        match &look {
            DetailsLook::Pending => self.bone = Some(bone(scene, self.hint.node, 180.0, 11.0, 0.0)),
            DetailsLook::Line { failed: true, .. } => {
                self.retry = Some(LinkButton::plant(scene, self.row, None, &t("common.retry"), 11.5, RETRY));
            }
            DetailsLook::Hidden | DetailsLook::Line { .. } => {}
        }
        self.drawn = Some(look);
    }
}

// Returns the details row's one-line style, hidden when there is nothing to show.
fn details_style(look: &DetailsLook) -> Style {
    let display = if *look == DetailsLook::Hidden { Display::None } else { Display::Flex };
    let size = (Dim::Auto, Dim::Px(DETAILS_LINE));
    Style { display, align: Align::Center, gap: (3.2, 0.0), size, ..flow() }
}

// Returns the details text look, cut with an ellipsis.
fn details_words(text: &str) -> TextLook {
    let mut look = label(text, theme::sans(11.5, 400), white(0.55));
    look.trim = Trim::Ellipsis;
    look
}

// ------------ Quality Cards And Content Packs ------------
// The three quality cards with their sizes and drive share (placeholders until the sizes are known), and the content
// pack grid with a switch per pack, or four placeholders while the list loads.

// Returns the description shown on a quality card.
fn quality_description(quality: ResourceQuality) -> String {
    match quality {
        ResourceQuality::Sd => t("install.quality.sd"),
        ResourceQuality::Hd => t("install.quality.hd"),
        ResourceQuality::Uhd => t("install.quality.uhd"),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum PacksLook {
    None,
    List(Vec<(String, String, String)>),
    Loading,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CardLook {
    pub active: bool,
    pub busy: bool,
    pub size: Option<(String, f64, String)>,
    pub sized: bool,
}

pub struct QualityCard {
    pub quality: ResourceQuality,
    pub node: NodeId,
    pub inner: Option<NodeId>,
    pub drawn: Option<CardLook>,
}

// Adds the voice pack header and grid, returning each pack's tag, name and row, or placeholders.
pub fn packs_grid(scene: &mut Scene, inner: NodeId, look: &PacksLook) -> Vec<(String, String, NodeId)> {
    let head = scene.add(inner, Content::Group);
    scene.set_style(head, Style { align: Align::Baseline, justify: Align::Between, ..flow() });
    words(scene, head, section_label(&t("common.voicePacks")));
    words(scene, head, label(&t("install.voice.changeLater"), theme::sans(11.5, 400), white(0.5)));
    let grid = scene.add(inner, Content::Group);
    scene.set_style(grid, Style { display: Display::Grid, columns: Columns::Count(2), gap: (8.0, 8.0), ..flow() });
    let PacksLook::List(packs) = look else {
        for _ in 0..4 {
            let placeholder = scene.add(grid, Content::Box(card()));
            scene.set_style(placeholder, Style { size: (Dim::Auto, Dim::Px(PACK_CARD)), ..flow() });
            pulse(scene, placeholder);
        }
        return Vec::new();
    };
    let mut rows = Vec::new();
    for (tag, name, meta) in packs {
        let row = scene.add(grid, Content::Box(card()));
        let spread = Style { align: Align::Center, justify: Align::Between, gap: (8.0, 0.0), ..flow() };
        scene.set_style(row, Style { padding: pad(13.0, 9.0), ..spread });
        let text = scene.add(row, Content::Group);
        scene.set_style(
            text,
            Style { direction: Direction::Column, shrink: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() },
        );
        let mut title = label(name, theme::sans(12.5, 500), white(1.0));
        title.trim = Trim::Ellipsis;
        words(scene, text, title);
        let mut line = label(meta, theme::sans(11.0, 400), white(0.5));
        (line.trim, line.tabular) = (Trim::Ellipsis, true);
        words(scene, text, line);
        rows.push((tag.clone(), name.clone(), row));
    }
    rows
}

// Draws a quality card for its look, with placeholders until the sizes are known.
pub fn draw_card(scene: &mut Scene, card: &mut QualityCard, look: CardLook) {
    if card.drawn.as_ref() == Some(&look) {
        return;
    }
    let rest = if look.active { plate(white(0.09), Some((ACCENT_A, false)), RADIUS_UI) } else { self::card() };
    let hover = if look.active { rest.clone() } else { plate(white(0.08), Some((white(0.08), false)), RADIUS_UI) };
    scene.set_content(card.node, Content::Box(rest.clone()));
    scene.set_states(card.node, lit(&rest, hover, Some(0.98)));
    let waiting = Input { cursor: Cursor::Wait, ..pressable(Focus::Stop, true) };
    scene.set_input(card.node, if look.busy { waiting } else { pressable(Focus::Stop, false) });
    let option = RESOURCE_QUALITY_OPTIONS.iter().find(|option| option.value == card.quality);
    let name = option.map_or_else(|| card.quality.as_str().to_string(), |option| option.label());
    scene.set_access(card.node, Access { checked: Some(look.active), ..Access::new(Role::Radio, &name) });
    if let Some(old) = card.inner.take() {
        scene.remove(old);
    }
    let inner = scene.add(card.node, Content::Group);
    scene.set_style(inner, column(2.0));
    let head = scene.add(inner, Content::Group);
    scene.set_style(head, Style { align: Align::Center, justify: Align::Between, gap: (6.0, 0.0), ..flow() });
    words(scene, head, label(&name, theme::sans(14.0, 600), white(1.0)));
    if card.quality == DEFAULT_RESOURCE_QUALITY {
        let tag = scene.add(head, Content::Box(BoxLook { radius: pill(17.0), ..plate(white(0.12), None, 0.0) }));
        scene.set_style(tag, Style { padding: pad(7.0, 1.0), shrink: 0.0, ..flow() });
        words(scene, tag, label(&t("install.quality.default"), theme::sans(10.5, 500), white(0.8)));
    }
    let about = words(scene, inner, wrapped(&quality_description(card.quality), 11.5, 400, white(0.55), 1.4));
    scene.set_style(about, Style { min: (Dim::Auto, Dim::Px(34.0)), ..flow() });
    let above = |top: f32| Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) };
    if !look.sized {
        bone_line(scene, inner, (56.0, 15.0), 15.0 * 1.5, 6.0);
        usage_bar(scene, inner, None);
        bone_line(scene, inner, (72.0, 9.0), 11.0 * 1.5, 3.0);
        card.inner = Some(inner);
        card.drawn = Some(look);
        return;
    }
    let unknown = || "\u{2014}".to_string();
    let (size, share, download) = look.size.clone().unwrap_or_else(|| (unknown(), 0.0, unknown()));
    let mut big = label(&size, theme::sans(15.0, 600), white(1.0));
    big.tabular = true;
    let big = words(scene, inner, big);
    scene.set_style(big, Style { margin: above(6.0), ..flow() });
    let fill = if look.active { accent() } else { Fill::Solid(white(0.35)) };
    usage_bar(scene, inner, Some((share, fill)));
    let mut small = label(&download, theme::sans(11.0, 400), white(0.5));
    small.tabular = true;
    let small = words(scene, inner, small);
    scene.set_style(small, Style { margin: above(3.0), ..flow() });
    card.inner = Some(inner);
    card.drawn = Some(look);
}

// ------------ Tests ------------
// Checks the space maths and wording, the pictures warmed at the pane's size, and the placeholder heights.
// Also checks the folder name and path rules and that the details line keeps one line.

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(download: Option<f64>, install: Option<f64>, required: Option<f64>) -> InstallPreview {
        InstallPreview {
            download_bytes: download,
            install_bytes: install,
            required_bytes: required,
            ..InstallPreview::default()
        }
    }

    #[test]
    fn the_install_takes_its_size_on_disk_else_its_download() {
        let both = preview(Some(10.0), Some(30.0), None);
        let room = space(Some(&both), 100.0, 400.0);
        assert_eq!((room.install, room.required, room.free_after), (Some(30.0), Some(30.0), Some(70.0)));
        assert_eq!((room.used_pct, room.install_pct), (75.0, 7.5));
        let download_only = preview(Some(10.0), None, Some(50.0));
        let room = space(Some(&download_only), 40.0, 400.0);
        assert_eq!((room.install, room.required, room.short), (Some(10.0), Some(50.0), true));
        assert_eq!(space(None, 40.0, 400.0), Space { used_pct: 90.0, ..Space::default() });
    }

    #[test]
    fn unknown_free_space_is_never_short_and_leaves_nothing_after() {
        let big = preview(None, Some(500.0), None);
        let room = space(Some(&big), 0.0, 0.0);
        assert!(!room.short);
        assert_eq!((room.free_after, room.used_pct, room.install_pct), (None, 0.0, 0.0));
        assert_eq!(space(Some(&big), 100.0, 1000.0).free_after, Some(0.0));
    }

    #[test]
    fn sizes_and_drives_read_as_the_web_wrote_them() {
        assert_eq!(fmt_size(None, false), UNKNOWN);
        assert_eq!(fmt_size(Some(0.0), true), UNKNOWN);
        assert_eq!(fmt_size(Some(2.5e9), true), format!("~{}", fmt_bytes(2.5e9)));
        assert_eq!(drive_of("d:\\Games\\Wuthering"), "D:");
        assert_eq!(drive_of("\\\\server\\share"), "");
        assert_eq!(drive_of(""), "");
        assert_eq!(drive_text("D:\\Games", 0.0, 10.0), t("install.drive.checking"));
        let free = fmt_bytes(1e9);
        let total = fmt_bytes(5e9);
        let on_drive = drive_text("D:\\Games", 1e9, 5e9);
        assert!(on_drive.starts_with("D:") && on_drive.contains(&free) && on_drive.contains(&total), "{on_drive}");
        assert!(!drive_text("Games", 1e9, 5e9).starts_with("D:"));
    }

    #[test]
    fn the_pictures_warmed_are_the_ones_the_pane_paints_at_its_size() {
        for id in GameId::ALL {
            let warmed = pictures(id);
            let (still, icon) = (still_look(id), icon_look(id));
            assert_eq!(warmed.len(), usize::from(still.is_some()) + usize::from(icon.is_some()), "{id:?}");
            if let Some(look) = still {
                assert!(warmed.contains(&(look, (WIDTH, art_height(id)))), "{id:?}");
            }
            if let Some(look) = icon {
                assert!(warmed.contains(&(look, (ICON, ICON))), "{id:?}");
            }
            assert!(art_height(id) >= SIDE_LEAST);
        }
        assert!(art_height(GameId::Nte) >= MANAGED_TALL + PACKS_TALL);
        assert!(icon_look(GameId::Nte).is_some_and(|look| look.radius == Corners::all(RADIUS_UI)));
    }

    #[test]
    fn placeholders_stand_as_tall_as_the_lines_they_wait_for() {
        assert_eq!(VERSION_LINE, 18.0);
        assert_eq!(PACK_CARD, 9.0 * 2.0 + 18.75 + 16.5);
    }

    #[test]
    fn the_details_line_is_one_line_high_whatever_it_holds() {
        let every = "game files \u{b7} Korean voice \u{b7} Japanese voice \u{b7} English voice \u{b7} Chinese voice";
        let looks = [
            DetailsLook::Pending,
            DetailsLook::Line { text: "game files \u{b7} launcher runtime".to_string(), failed: false },
            DetailsLook::Line { text: format!("{every} \u{b7} launcher runtime"), failed: false },
            DetailsLook::Line { text: "Size details unavailable.".to_string(), failed: true },
        ];
        for look in &looks {
            let style = details_style(look);
            assert_eq!((style.size, style.wrap, style.display), ((Dim::Auto, Dim::Px(DETAILS_LINE)), false, Display::Flex));
        }
        assert_eq!(details_style(&DetailsLook::Hidden).display, Display::None);
        let words = details_words(every);
        assert_eq!((words.wrap, words.trim, words.line_height), (None, Trim::Ellipsis, theme::LEADING));
        assert_eq!(DETAILS_LINE, 11.5 * 1.5);
    }

    #[test]
    fn a_folder_name_drops_what_windows_refuses_and_trailing_dots() {
        assert_eq!(folder_name_for("Wuthering: Waves?"), "Wuthering Waves");
        assert_eq!(folder_name_for("  Zenless Zone Zero. . "), "Zenless Zone Zero");
        assert_eq!(folder_name_for("<>:\"/\\|?*"), "");
        assert_eq!(INVALID_PATH_CHARS.len(), 9);
    }

    #[test]
    fn the_game_folder_is_added_unless_the_pick_already_ends_in_it() {
        assert_eq!(with_game_folder("D:\\Games", "Wuthering Waves"), "D:\\Games\\Wuthering Waves");
        assert_eq!(with_game_folder("D:\\Games\\", "Wuthering Waves"), "D:\\Games\\Wuthering Waves");
        assert_eq!(with_game_folder("D:\\Games\\wuthering waves\\", "Wuthering Waves"), "D:\\Games\\wuthering waves");
        assert_eq!(with_game_folder("D:/Games", ""), "D:/Games");
    }

    #[test]
    fn a_path_splits_into_its_parent_and_leaf_and_has_a_depth() {
        assert_eq!((parent_of("D:\\Games\\Wuwa"), leaf_of("D:\\Games\\Wuwa")), ("D:\\Games\\", "Wuwa"));
        assert_eq!((parent_of("D:/Games/Wuwa/"), leaf_of("D:/Games/Wuwa/")), ("D:/Games/", "Wuwa"));
        assert_eq!((parent_of("Wuwa"), leaf_of("Wuwa")), ("", "Wuwa"));
        assert_eq!(root_length("C:\\Games\\"), 8);
        assert!(too_deep("C:\\Games\\Wuthering Waves", 10.0));
        assert!(!too_deep("C:\\Games", 10.0));
        assert!(!too_deep("C:\\A very long folder name indeed", 0.0));
    }
}
