// ------------ Home ------------
// The Home screen for the selected game: the socials tray, the news panel over the start bar, and the corner menus
// on top of the wallpaper, each hidden when the user turned it off.

use std::time::{Duration, Instant};

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{Fit, ImageLook};
use peebify_ui::look::{
    Align, Border, Clip, Content, Corners, Dim, Direction, Edges, Fill, Position, Shadow, Sides, Style,
};
use peebify_ui::motion::{self, Timed};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::scene::{NodeId, Property};
use peebify_ui::spring::{Driven, Motion};
use peebify_ui::window;

use super::bottom_right_actions::BottomRightActions;
use super::news_panel::NewsPanel;
use super::start_bar::StartBar;
use crate::views::app::Cx;
use crate::views::components::ui::popover_menu::menu_surface;
use crate::views::components::ui::{activated, flow, label, lit, plain_box, plate, pressable};
use crate::views::lib::assets;
use crate::views::lib::icons::brand;
use crate::views::lib::ipc::open_external;
use crate::views::lib::ipc_games::Social;
use crate::views::lib::motion::{css, fade, EASE_STANDARD, HOVER_MS};
use crate::views::store::Changed;
use crate::views::theme::{self, white, GLASS_BORDER};

const BLOCK_FADE: u32 = 150;

// ------------ Shared Looks ------------
// Home's panels are the `.glass` of the launcher's menus at their own corners and shadows.

// Returns the menus' glass look with the given corners and shadows, for Home's panels.
pub fn panel_glass(radius: Corners, shadows: Vec<Shadow>) -> GlassLook {
    GlassLook { radius, shadows, ..menu_surface() }
}

// Returns the fade used when a Home part shows or hides, instant when motion is reduced.
fn block_motion() -> Motion {
    if motion::reduced() {
        Motion::Instant
    } else {
        Motion::Timed(fade(BLOCK_FADE))
    }
}

// Returns a style that fills its parent from edge to edge.
fn filled() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

// Tells whether the user turned on the hide setting with this key.
fn hidden(cx: &Cx, key: &str) -> bool {
    cx.stores.settings.value(key) == "true"
}

// Returns the store changes Home and its parts redraw for.
pub fn reads() -> Changed {
    Changed::UI
        | Changed::SETTINGS
        | Changed::CUSTOMIZATION
        | Changed::REMOTE
        | Changed::GAMES
        | Changed::QUEUE
        | Changed::SHADERS
        | Changed::MODAL
        | Changed::PLAYTIME
        | Changed::LIBRARY
        | Changed::MODS
        | Changed::NOW
        | Changed::LANGUAGE
}

// ------------ Blocks ------------
// Each part the user can hide sits in its own wrapper that fades in when shown and out when hidden, and is taken
// away once the fade has run.

enum Part {
    Socials(SocialsTray),
    Actions(BottomRightActions),
    News(NewsPanel),
}

impl Part {
    // Refreshes the part for a store change.
    fn update(&mut self, cx: &mut Cx, changed: Changed) {
        match self {
            Part::Socials(tray) => tray.update(cx),
            Part::Actions(actions) => actions.update(cx),
            Part::News(news) => news.update(cx, changed),
        }
    }

    // Passes an event to the part and tells whether it took it.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match self {
            Part::Socials(tray) => tray.event(cx, event),
            Part::Actions(actions) => actions.event(cx, event),
            Part::News(news) => news.event(cx, event),
        }
    }

    // Removes the part from the window.
    fn remove(self, cx: &mut Cx) {
        match self {
            Part::Socials(tray) => tray.remove(cx),
            Part::Actions(actions) => actions.remove(cx),
            Part::News(news) => news.remove(cx),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Which {
    Socials,
    Actions,
    News,
}

struct Block {
    which: Which,
    wrapper: NodeId,
    part: Part,
}

struct Leaving {
    timer: u32,
    block: Block,
}

// ------------ The Page ------------

pub struct Home {
    node: NodeId,
    slots: [NodeId; 3],
    blocks: Vec<Block>,
    leaving: Vec<Leaving>,
    start: StartBar,
}

impl Home {
    // Builds Home with its slots, start bar and the parts the user has not hidden.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Result<Home, String> {
        let scene = cx.scene().ok_or_else(|| "the main window has no scene".to_string())?;
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, filled());
        scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
        scene.watch_size(node, true);
        let socials = scene.add(node, Content::Group);
        let actions = scene.add(node, Content::Group);
        for slot in [socials, actions] {
            scene.set_style(slot, filled());
            scene.set_input(slot, Input { hit: Hit::Children, ..Input::default() });
        }
        let column = scene.add(node, Content::Group);
        let inset = Edges { top: Dim::Auto, right: Dim::Auto, bottom: Dim::Px(22.0), left: Dim::Px(18.0) };
        let style = Style {
            position: Position::Absolute,
            inset,
            direction: Direction::Column,
            align: Align::Start,
            gap: (0.0, 12.0),
            ..Style::default()
        };
        scene.set_style(column, style);
        let news = scene.add(column, Content::Group);
        scene.set_style(news, Style { direction: Direction::Column, ..flow() });
        let mut start = StartBar::plant(cx, column, hidden(cx, "hidePlaytime"));
        start.follow(cx, news);
        hooks_watch(cx, true);
        let mut home = Home { node, slots: [socials, actions, news], blocks: Vec::new(), leaving: Vec::new(), start };
        home.place_blocks(cx, false);
        Ok(home)
    }

    // Refreshes Home for a store change, showing or hiding parts when settings change.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(reads()) {
            return;
        }
        if changed.meets(Changed::SETTINGS) {
            self.place_blocks(cx, true);
        }
        for block in &mut self.blocks {
            block.part.update(cx, changed);
        }
        let hide_playtime = hidden(cx, "hidePlaytime");
        self.start.update(cx, changed, hide_playtime);
    }

    // Handles Home's events, dropping faded parts and passing new window sizes to the corner menus.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Timer(id) = event {
            if let Some(at) = self.leaving.iter().position(|leaving| leaving.timer == *id) {
                let leaving = self.leaving.remove(at);
                drop_block(cx, leaving.block);
                return true;
            }
        }
        if let Event::Sized { node, .. } = event {
            if *node == self.node {
                let client = window::client(cx.ui, cx.window);
                for block in &mut self.blocks {
                    if let Part::Actions(actions) = &mut block.part {
                        actions.resized(cx, (client.w, client.h));
                    }
                }
                return true;
            }
        }
        let mut took = false;
        for block in &mut self.blocks {
            took |= block.part.event(cx, event);
        }
        took |= self.start.event(cx, event);
        took
    }

    // Removes Home with every part, including ones still fading out.
    pub fn remove(self, cx: &mut Cx) {
        hooks_watch(cx, false);
        for block in self.blocks {
            drop_block(cx, block);
        }
        for leaving in self.leaving {
            drop_block(cx, leaving.block);
        }
        self.start.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Adds the parts that should show and starts taking away the ones the user hid.
    fn place_blocks(&mut self, cx: &mut Cx, animated: bool) {
        let wanted = [
            (Which::Socials, !hidden(cx, "hideSocials")),
            (Which::Actions, !hidden(cx, "hideBottomRightButtons")),
            (Which::News, !hidden(cx, "hideNewsPanel")),
        ];
        for (at, (which, shown)) in wanted.into_iter().enumerate() {
            let present = self.blocks.iter().position(|block| block.which == which);
            match (shown, present) {
                (true, None) => {
                    let block = self.plant_block(cx, which, self.slots[at], animated);
                    self.blocks.push(block);
                }
                (false, Some(index)) => {
                    let block = self.blocks.remove(index);
                    self.leave(cx, block);
                }
                _ => {}
            }
        }
    }

    // Builds a part in its own wrapper, fading it in when asked.
    fn plant_block(&mut self, cx: &mut Cx, which: Which, slot: NodeId, animated: bool) -> Block {
        let wrapper = match cx.scene() {
            Some(scene) => {
                let wrapper = scene.add(slot, Content::Group);
                let style =
                    if which == Which::News { Style { direction: Direction::Column, ..flow() } } else { filled() };
                scene.set_style(wrapper, style);
                scene.set_input(wrapper, Input { hit: Hit::Children, ..Input::default() });
                if animated {
                    scene.set(wrapper, Property::Opacity, 0.0);
                    scene.animate(wrapper, &[(Property::Opacity, 1.0)], block_motion());
                }
                wrapper
            }
            None => slot,
        };
        let part = match which {
            Which::Socials => Part::Socials(SocialsTray::plant(cx, wrapper)),
            Which::Actions => Part::Actions(BottomRightActions::plant(cx, wrapper)),
            Which::News => Part::News(NewsPanel::plant(cx, wrapper)),
        };
        Block { which, wrapper, part }
    }

    // Fades a hidden part out and takes it away once the fade ends, at once with reduced motion.
    fn leave(&mut self, cx: &mut Cx, block: Block) {
        if motion::reduced() {
            return drop_block(cx, block);
        }
        if let Some(scene) = cx.scene() {
            scene.set_input(block.wrapper, Input { hit: Hit::None, ..Input::default() });
            scene.animate(block.wrapper, &[(Property::Opacity, 0.0)], block_motion());
        }
        let timer = cx.timer(Duration::from_millis(u64::from(BLOCK_FADE)));
        self.leaving.push(Leaving { timer, block });
    }
}

// Starts or stops watching the shared clock that keeps Home's times current.
fn hooks_watch(cx: &mut Cx, on: bool) {
    if on {
        crate::views::lib::hooks::watch_now(cx.ui);
    } else {
        crate::views::lib::hooks::unwatch_now(cx.ui);
    }
}

// Removes a part and its wrapper.
fn drop_block(cx: &mut Cx, block: Block) {
    block.part.remove(cx);
    if let Some(scene) = cx.scene() {
        scene.remove(block.wrapper);
    }
}

// ------------ Socials Tray ------------
// The slim strip of the game's social links at the right edge, with brand marks or icons per platform.
// It widens to show the names on hover or keyboard focus, and is not drawn when the game has no known links.

const COLLAPSED: f32 = 56.0;
const EXPANDED: f32 = 186.0;
const ROW: f32 = 44.0;
const ROW_MARGIN: f32 = 2.0;
const PAD_Y: f32 = 7.0;
const RADIUS: f32 = 11.0;
const WIDEN_MS: u32 = 280;
const NAME_MS: u32 = 200;
const ROW_INK: (f32, f32) = (0.9, 1.0);

// Returns the display name for a known social platform, or nothing for one the tray skips.
fn social_label(platform: &str) -> Option<&'static str> {
    match platform {
        "discord" => Some("Discord"),
        "youtube" => Some("YouTube"),
        "x" => Some("X"),
        "lunite" => Some("Lunite"),
        "hoyolab" => Some("HoYoLAB"),
        _ => None,
    }
}

// Returns the image path for platforms drawn with an icon rather than a brand mark.
fn social_icon(platform: &str) -> Option<&'static str> {
    match platform {
        "lunite" => Some("/icons/socials/lunite.webp"),
        "hoyolab" => Some("/icons/socials/accounts.webp"),
        _ => None,
    }
}

// Keeps only the social links whose platform the tray knows, in their order.
pub fn known_socials(socials: &[Social]) -> Vec<Social> {
    socials.iter().filter(|social| social_label(&social.platform).is_some()).cloned().collect()
}

// Returns the tray's height for a number of rows, used to centre it on its own height.
pub fn tray_height(rows: usize) -> f32 {
    rows as f32 * (ROW + 2.0 * ROW_MARGIN) + 2.0 * PAD_Y + 2.0
}

// Returns the tray's glass, rounded and bordered on the left side only.
fn tray_look() -> GlassLook {
    let corners = Corners { tl: RADIUS, tr: 0.0, br: 0.0, bl: RADIUS };
    let sides = Sides { top: true, right: false, bottom: true, left: true };
    let border = Some(Border { width: 1.0, color: GLASS_BORDER, sides, dashed: false });
    GlassLook { border, ..panel_glass(corners, Vec::new()) }
}

// Returns the tray's style at a width, pinned to the right edge a little below the middle.
fn tray_style(width: f32) -> Style {
    let inset = Edges { top: Dim::Pct(45.0), right: Dim::Px(0.0), bottom: Dim::Auto, left: Dim::Auto };
    let padding = Edges { top: PAD_Y + 1.0, right: 0.0, bottom: PAD_Y + 1.0, left: 1.0 };
    Style {
        position: Position::Absolute,
        inset,
        size: (Dim::Px(width), Dim::Auto),
        direction: Direction::Column,
        padding,
        ..Style::default()
    }
}

struct SocialRow {
    node: NodeId,
    ink: Vec<NodeId>,
    name: NodeId,
    url: String,
}

struct Tray {
    node: NodeId,
    rows: Vec<SocialRow>,
    shown: Vec<Social>,
}

pub struct SocialsTray {
    parent: NodeId,
    tray: Option<Tray>,
    width: Driven,
    open: bool,
    focused: bool,
    moving: bool,
}

impl SocialsTray {
    // Builds the socials tray for the selected game, collapsed.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> SocialsTray {
        let mut tray = SocialsTray {
            parent,
            tray: None,
            width: Driven::new(COLLAPSED),
            open: false,
            focused: false,
            moving: false,
        };
        tray.update(cx);
        tray
    }

    // Rebuilds the tray when the game's known socials change, leaving none when there are none.
    pub fn update(&mut self, cx: &mut Cx) {
        let id = cx.stores.ui.active_game;
        let socials = cx.stores.remote.links.get(id.as_str()).map(|links| known_socials(&links.socials));
        let socials = socials.unwrap_or_default();
        if self.tray.as_ref().is_some_and(|tray| tray.shown == socials) {
            return;
        }
        if let (Some(tray), Some(scene)) = (self.tray.take(), cx.scene()) {
            scene.remove(tray.node);
        }
        if !socials.is_empty() {
            self.tray = self.plant_tray(cx, socials);
        }
    }

    // Handles widening on hover and focus, row hover ink and opening a picked link in the browser.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Some(tray) = &self.tray else {
            return false;
        };
        let tray_node = tray.node;
        let row_at = |node: NodeId| tray.rows.iter().position(|row| row.node == node);
        match event {
            Event::Frame(now) if self.moving => {
                self.step(cx, *now);
                true
            }
            Event::Hover { node, on } if *node == tray_node => {
                self.widen(cx, *on);
                true
            }
            Event::Hover { node, on } => {
                let Some(at) = row_at(*node) else {
                    return false;
                };
                let ink = tray.rows[at].ink.clone();
                let opacity = if *on { ROW_INK.1 } else { ROW_INK.0 };
                if let Some(scene) = cx.scene() {
                    for node in ink {
                        scene.animate(node, &[(Property::Opacity, opacity)], css(HOVER_MS));
                    }
                }
                true
            }
            Event::Focus { node, .. } => {
                let inside = node.is_some_and(|node| row_at(node).is_some());
                if inside {
                    self.focused = true;
                    self.widen(cx, true);
                } else if self.focused {
                    self.focused = false;
                    self.widen(cx, false);
                }
                false
            }
            _ => {
                let url = tray.rows.iter().find(|row| activated(cx, row.node, event)).map(|row| row.url.clone());
                match url {
                    Some(url) => {
                        open_external(cx, &url);
                        true
                    }
                    None => false,
                }
            }
        }
    }

    // Stops the tray's frames and removes it from the window.
    pub fn remove(mut self, cx: &mut Cx) {
        self.run(cx, false);
        if let (Some(tray), Some(scene)) = (self.tray.take(), cx.scene()) {
            scene.remove(tray.node);
        }
    }

    // Builds the tray's glass and one row per known social with its mark and hidden name.
    fn plant_tray(&mut self, cx: &mut Cx, socials: Vec<Social>) -> Option<Tray> {
        let now = cx.now;
        let look = tray_look();
        let scene = cx.scene()?;
        let node = scene.add(self.parent, Content::Glass(look));
        scene.set_style(node, tray_style(self.width.at(now)));
        scene.set_clip(node, Clip::Rounded(Corners { tl: RADIUS, tr: 0.0, br: 0.0, bl: RADIUS }));
        scene.set_input(node, Input { hit: Hit::Box, ..Input::default() });
        scene.set(node, Property::OffsetY, -tray_height(socials.len()) / 2.0);
        let mut rows = Vec::new();
        for social in &socials {
            let Some(name) = social_label(&social.platform) else {
                continue;
            };
            let rest = plate(white(0.0), None, 8.0);
            let row = scene.add(node, Content::Box(rest.clone()));
            let margin = Edges {
                top: Dim::Px(ROW_MARGIN),
                right: Dim::Px(6.0),
                bottom: Dim::Px(ROW_MARGIN),
                left: Dim::Px(6.0),
            };
            let padding = Edges { top: 0.0, right: 10.0, bottom: 0.0, left: 10.0 };
            let style =
                Style { size: (Dim::Auto, Dim::Px(ROW)), align: Align::Center, margin, padding, shrink: 0.0, ..flow() };
            scene.set_style(row, style);
            scene.set_input(row, pressable(Focus::Stop, false));
            scene.set_states(row, lit(&rest, plate(white(0.1), None, 8.0), None));
            scene.set_access(row, Access::new(Role::Button, name));
            let ink = scene.add(row, Content::Group);
            scene.set_style(ink, Style { direction: Direction::Row, align: Align::Center, gap: (12.0, 0.0), ..flow() });
            scene.set_input(ink, Input { hit: Hit::None, ..Input::default() });
            let mut tinted = Vec::new();
            let span = scene.add(ink, plain_box());
            let side = (Dim::Px(24.0), Dim::Px(24.0));
            let centred = Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() };
            scene.set_style(span, centred);
            let mark = match (brand(&social.platform), social_icon(&social.platform).and_then(assets::source)) {
                (Some(shape), _) => {
                    let fill = Some(Fill::Solid(white(1.0)));
                    let look = PathLook {
                        shape: Shape::Icon(shape),
                        view: (24.0, 24.0),
                        stroke: None,
                        fill,
                        round: false,
                        fixed_stroke: false,
                    };
                    Some((Content::Path(look), 22.0, true))
                }
                (None, Some(source)) => {
                    Some((Content::Image(ImageLook { fit: Fit::Contain, ..ImageLook::of(source) }), 28.0, false))
                }
                (None, None) => None,
            };
            if let Some((content, size, tint)) = mark {
                let icon = scene.add(span, content);
                scene.set_style(icon, Style { size: (Dim::Px(size), Dim::Px(size)), shrink: 0.0, ..flow() });
                if tint {
                    scene.set(icon, Property::Opacity, ROW_INK.0);
                    tinted.push(icon);
                }
            }
            let tone = scene.add(ink, Content::Group);
            scene.set_style(tone, Style { shrink: 0.0, ..flow() });
            scene.set(tone, Property::Opacity, ROW_INK.0);
            tinted.push(tone);
            let text = scene.add(tone, Content::Text(label(name, theme::sans(13.0, 500), white(1.0))));
            scene.set_style(text, Style { shrink: 0.0, ..flow() });
            scene.set(text, Property::Opacity, if self.open { 1.0 } else { 0.0 });
            rows.push(SocialRow { node: row, ink: tinted, name: text, url: social.url.clone() });
        }
        Some(Tray { node, rows, shown: socials })
    }

    // Starts widening or narrowing the tray and fades the names in or out to match.
    fn widen(&mut self, cx: &mut Cx, open: bool) {
        if open == self.open {
            return;
        }
        self.open = open;
        let now = cx.now;
        let target = if open { EXPANDED } else { COLLAPSED };
        self.width.go(target, Motion::Timed(Timed { curve: EASE_STANDARD, ms: WIDEN_MS }), now);
        if let (Some(tray), Some(scene)) = (&self.tray, cx.scene()) {
            let fade = css(NAME_MS);
            for row in &tray.rows {
                scene.animate(row.name, &[(Property::Opacity, if open { 1.0 } else { 0.0 })], fade);
                scene.set_access(row.name, Access { hidden: !open, ..Access::new(Role::Label, "") });
            }
        }
        self.run(cx, true);
        self.step(cx, now);
    }

    // Sets the tray's width for this frame and stops frames once it has settled.
    fn step(&mut self, cx: &mut Cx, now: Instant) {
        let width = self.width.at(now);
        if let (Some(tray), Some(scene)) = (&self.tray, cx.scene()) {
            scene.set_style(tray.node, tray_style(width));
        }
        if self.width.settled(now) {
            self.run(cx, false);
        }
    }

    // Turns the frame pacer on or off for the fold, only when that changes.
    fn run(&mut self, cx: &mut Cx, on: bool) {
        if self.moving != on {
            self.moving = on;
            cx.frames(on);
        }
    }
}

// ------------ Tests ------------
// Which socials the tray shows, how tall it is (it is centred on its own height), and what the page reads.

#[cfg(test)]
mod tests {
    use super::*;

    fn social(platform: &str) -> Social {
        Social { platform: platform.to_string(), url: format!("https://{platform}.example") }
    }

    #[test]
    fn the_tray_shows_only_the_platforms_it_knows_in_their_order() {
        let shown = known_socials(&[social("x"), social("tiktok"), social("discord"), social("hoyolab")]);
        let platforms: Vec<&str> = shown.iter().map(|social| social.platform.as_str()).collect();
        assert_eq!(platforms, ["x", "discord", "hoyolab"]);
        assert!(brand("discord").is_some() && social_icon("discord").is_none());
        assert!(brand("lunite").is_none() && assets::source("/icons/socials/lunite.webp").is_some());
        assert!(assets::source("/icons/socials/accounts.webp").is_some());
    }

    #[test]
    fn the_tray_is_as_tall_as_its_rows_and_widens_from_56_to_186() {
        assert_eq!(tray_height(1), 64.0);
        assert_eq!(tray_height(3), 160.0);
        assert_eq!((COLLAPSED, EXPANDED, WIDEN_MS), (56.0, 186.0, 280));
        let style = tray_style(56.0);
        assert_eq!((style.inset.top, style.inset.right, style.size.0), (Dim::Pct(45.0), Dim::Px(0.0), Dim::Px(56.0)));
        let look = tray_look();
        assert_eq!(look.radius, Corners { tl: 11.0, tr: 0.0, br: 0.0, bl: 11.0 });
        assert!(look.border.is_some_and(|line| !line.sides.right && line.sides.left));
    }

    #[test]
    fn the_page_reads_language_with_its_stores() {
        let read = reads();
        for bit in [Changed::LANGUAGE, Changed::QUEUE, Changed::SHADERS, Changed::REMOTE, Changed::NOW] {
            assert!(read.meets(bit), "{bit:?}");
        }
        assert!(!read.meets(Changed::DOWNLOADS | Changed::OVERLAY));
    }
}
