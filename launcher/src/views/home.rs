// ------------ Home ------------
// The Home screen for the selected game: the socials tray, the news panel, the two corner menus, and the start
// bar with its playtime pill and the job card it morphs into.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Days, Local, NaiveDate, NaiveDateTime, TimeZone};
use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Live, Role, States};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{
    Align, Border, BoxLook, Clip, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow, Sides,
    Style,
};
use peebify_ui::motion::{self, Timed};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::spring::{Driven, Motion};
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::{window, Color, Rect};

use crate::views::actions::{
    add_to_steam, apply_quality, build_mini_days, can_cancel_job, can_pause_job, current_job, fmt_day_tip,
    is_active_job, is_job_downloading, is_patching, job_active_blocker, load_mods_force_dx11, load_quality, load_steam,
    mods_force_dx11, overall_percent, phase_label, quality_label, quality_state, range_total, request_cancel_job,
    set_quality, stage_index_for, stage_label, stage_percent, stages_for, start_now_pauses, today, warm_install,
    warm_remote, with_kind, GameActions, GameFilter,
};
use crate::views::app::Cx;
use crate::views::assets::{
    brand, css, css_curve, fade, icon_fallback, icon_src_for, MediaSrc, X, ACTIVITY_BAR, BOOK_OPEN, CHECK_CIRCLE_2,
    CHEVRONS_UP, CLOCK_4, CPU, DOWNLOAD, EASE_BUD, EASE_OUT, EASE_STANDARD, EXTERNAL_LINK, FADE_MS, FOLDER_INPUT,
    FOLDER_OPEN, FOLDER_SEARCH, GAMEPAD_2, GLOBE, HAMMER, HOVER_MS, IMAGES, LAYERS, LINEAR, LINE_CHART, LOADER_2, MAP,
    NEWSPAPER, PAUSE, PLAY, REFRESH_CW, SETTINGS, SHARE_2, SPRING_FLOW, SPRING_POUR, SPRING_START, TRASH_2, USERS,
    WRENCH, ZAP,
};
use crate::views::data::{game, game_meta, supports_quick_repair, GameId, GraphicsApi, ResourceQuality, GRAPHICS_APIS};
use crate::views::ipc::{
    download_enqueue, get_custom_launcher, get_news_data, get_saved_news_data, launch_game, open_external,
    open_game_folder, open_screenshot_folder, pause_job, predownload_enqueue, prioritize_download, resume_install,
    resume_job, skip_shaders, GameUpdateVersions, NewsData, NewsEntry, NewsList, PendingInstall, PreDownload, QueueJob,
    ShaderJob, ShaderPhase, Social, RESOURCE_QUALITY_OPTIONS,
};
use crate::views::layout::game_switch_wave;
use crate::views::menus::{
    light, menu_icon, menu_panel, menu_row, menu_surface, plant_highlight, ExpandProps, ExpandUp, Hint, HintProps,
    IconButton, IconButtonProps, IconLook, Placement, TileLook, Trigger,
};
use crate::views::store::Changed;
use crate::views::text::{
    fmt_bytes, fmt_date, fmt_date_time, fmt_eta, fmt_hm, fmt_number, fmt_speed, t, tv, Arg, DateParts,
};
use crate::views::widgets::{
    activated, flow, glyph, ink_to, label, lit, pad, plain_box, plain_text, plant_icon, plate, pressable, pulse,
    CrossfadeMedia, CrossfadeProps, Icon, Ink, Shimmer, Wave,
};
use crate::views::{
    assets, black, pill, ripple, slosh, store, text, white, GLASS_BORDER, HOME_MENUS, JOB_CARD, JOB_ICON, LEADING_TIGHT,
    RADIUS_SMALL, RADIUS_TILE, RADIUS_TINY, RADIUS_UI, SHADOW_2XL, START, START_PRESSED, START_RAISED, TEXT,
};

// ------------ Home Screen ------------
// The Home screen for the selected game: the socials tray, the news panel over the start bar (below), and
// the two corner menus that open upwards, Community tools and Quick settings.

// ------------ Home Page ------------
// The Home screen for the selected game: the socials tray, the news panel over the start bar, and the corner menus
// on top of the wallpaper, each hidden when the user turned it off.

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
        crate::views::text::watch_now(cx.ui);
    } else {
        crate::views::text::unwatch_now(cx.ui);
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
            let text = scene.add(tone, Content::Text(label(name, super::sans(13.0, 500), white(1.0))));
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

// ------------ News Panel ------------
// The news card at the bottom left of Home: the game's banner slideshow over its latest notices and news, fetched
// from the game's own feed and refreshed every ten minutes, with last time's copy shown while the first fetch runs.

const WIDTH: f32 = 414.0;
const BANNER: f32 = 162.0;
const FEED: f32 = 132.0;
const NEWS_ROW: f32 = 33.0;
const DATE_AHEAD_DAYS: u64 = 2;
const REFRESH: Duration = Duration::from_secs(10 * 60);
const SLIDE: Duration = Duration::from_secs(10);
const PRELOAD_GAP: Duration = Duration::from_millis(400);
const DOT_ON: f32 = 14.0;
const DOT_OFF: f32 = 4.0;
const SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: false };

// ------------ News Dates ------------
// Feed dates come as `MM-DD` or `YYYY-MM-DD` (any of - / . between). A date without a year is this year's unless that
// lands more than two days ahead, then last year's. Days past a month's end roll over, as JavaScript's Date does.

// Builds a date from its parts, letting days past the month's end roll into the next month.
fn rolled(year: i32, month: u32, day: u32) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(year, month, 1)?.checked_add_days(Days::new(u64::from(day.saturating_sub(1))))
}

// Reads a part of a date as a number when it has the allowed count of digits only.
fn digits(part: &str, least: usize, most: usize) -> Option<u32> {
    let fits = (least..=most).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit());
    fits.then(|| part.parse().ok()).flatten()
}

// Reads a feed date with or without a year, guessing the year from today, or nothing when unreadable.
pub fn parse_news_date(time: &str, today: NaiveDate) -> Option<(i32, u32, u32)> {
    let parts: Vec<&str> = time.trim().split(['-', '/', '.']).collect();
    let (year, month, day) = match parts.as_slice() {
        [year, month, day] => (Some(digits(year, 4, 4)? as i32), digits(month, 1, 2)?, digits(day, 1, 2)?),
        [month, day] => (None, digits(month, 1, 2)?, digits(day, 1, 2)?),
        _ => return None,
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let year = year.unwrap_or_else(|| {
        let ahead = today.checked_add_days(Days::new(DATE_AHEAD_DAYS)).unwrap_or(today);
        let this = today.year();
        if rolled(this, month, day).is_some_and(|at| at > ahead) {
            this - 1
        } else if rolled(this + 1, month, day).is_some_and(|at| at <= ahead) {
            this + 1
        } else {
            this
        }
    });
    Some((year, month, day))
}

// Returns a sortable number for a feed date, with minus one for dates it cannot read.
pub fn date_rank(time: &str, today: NaiveDate) -> i64 {
    parse_news_date(time, today).map_or(-1, |(y, m, d)| i64::from(y) * 10000 + i64::from(m) * 100 + i64::from(d))
}

// Formats a feed date for the row, showing the year only when it is not this year.
fn fmt_news_date(time: &str, today: NaiveDate) -> String {
    let Some((year, month, day)) = parse_news_date(time, today) else {
        return time.to_string();
    };
    let midnight = rolled(year, month, day).and_then(|date| date.and_hms_opt(0, 0, 0));
    let stamp = midnight.and_then(|at| Local.from_local_datetime(&at).earliest());
    match stamp {
        Some(stamp) => {
            let parts = DateParts { weekday: false, day: true, month: true, year: year != today.year() };
            fmt_date(stamp.timestamp_millis() as f64, parts)
        }
        None => time.to_string(),
    }
}

// Returns the key that tells two feed entries are the same item.
fn entry_key(entry: &NewsEntry) -> String {
    format!("{}|{}", entry.jump_url, entry.content)
}

// Merges the game's notices and news without repeats, newest first, keeping order for equal dates.
pub fn feed_items(data: &NewsData, today: NaiveDate) -> Vec<NewsEntry> {
    let contents = |list: Option<&NewsList>| list.map(|list| list.contents.clone()).unwrap_or_default();
    let guidance = data.guidance.as_ref();
    let notices = contents(guidance.and_then(|guidance| guidance.notice.as_ref()));
    let seen: HashSet<String> = notices.iter().map(entry_key).collect();
    let news = contents(guidance.and_then(|guidance| guidance.news.as_ref()));
    let news = news.into_iter().filter(|entry| !seen.contains(&entry_key(entry)));
    let mut ranked: Vec<(i64, NewsEntry)> =
        notices.into_iter().chain(news).map(|entry| (date_rank(&entry.time, today), entry)).collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0));
    ranked.into_iter().map(|(_, entry)| entry).collect()
}

// ------------ The Feed's Memory ------------
// Each game's news once read, the replies waiting for the panel, the banners that failed, and the background read
// of the other rail games' news (one at a time, 400 ms apart) that also fetches their first banner.

struct Arrival {
    serial: u64,
    game: GameId,
    saved: bool,
    data: Option<NewsData>,
}

#[derive(Default)]
struct Feed {
    cache: HashMap<GameId, NewsData>,
    inbox: Vec<Arrival>,
    serial: u64,
    preloading: bool,
    failed_banners: HashSet<String>,
}

// Returns the shared news memory kept across panels.
fn feed<'a>(cx: &'a mut Cx<'_>) -> &'a mut Feed {
    cx.ui.slot::<Feed>()
}

// Queues a fetched reply for the panel and asks for a redraw.
fn deliver(cx: &mut Cx, arrival: Arrival) {
    feed(cx).inbox.push(arrival);
    cx.stores.changed.insert(Changed::REMOTE);
}

// Fetches a game's first banner ahead of time so it shows at once when picked.
fn warm_banner(cx: &mut Cx, data: &NewsData) {
    if let Some(url) = data.slideshow.first().and_then(|slide| slide.url.clone()).filter(|url| !url.is_empty()) {
        warm_remote(cx, &url, |source| vec![(ImageLook::of(source), (WIDTH, BANNER))]);
    }
}

// Starts reading the other rail games' news in the background, unless that is already running.
fn preload(cx: &mut Cx, ids: Vec<GameId>) {
    if std::mem::replace(&mut feed(cx).preloading, true) {
        return;
    }
    preload_next(cx, ids, 0);
}

// Reads the next rail game's news not yet cached, then waits 400 ms before the one after.
fn preload_next(cx: &mut Cx, ids: Vec<GameId>, from: usize) {
    let next = (from..ids.len()).find(|at| !feed(cx).cache.contains_key(&ids[*at]));
    let Some(at) = next else {
        feed(cx).preloading = false;
        return;
    };
    let id = ids[at];
    get_news_data(cx, id, move |cx, _, data| {
        if let Some(data) = data {
            warm_banner(cx, &data);
            feed(cx).cache.insert(id, data);
        }
        cx.after(PRELOAD_GAP, move |cx, _| preload_next(cx, ids, at + 1));
    });
}

// ------------ The Panel ------------

#[derive(Clone, Debug, PartialEq, Eq)]
enum NewsWanted {
    Remote(String),
    Still(GameId),
}

#[derive(Clone, Debug, PartialEq)]
enum Shown {
    Loading,
    Failed,
    Empty,
    Items(Vec<NewsEntry>),
}

struct Dot {
    button: NodeId,
    pill: NodeId,
    width: f32,
    on: bool,
}

struct Row {
    node: NodeId,
    url: String,
}

pub struct NewsPanel {
    node: NodeId,
    banner: NodeId,
    art: NodeId,
    media: Option<CrossfadeMedia>,
    jump: NodeId,
    dots_row: NodeId,
    dots: Vec<Dot>,
    heading: NodeId,
    scroll: NodeId,
    content: Option<NodeId>,
    rows: Vec<Row>,
    retry: Option<NodeId>,
    drawn: Option<(GameId, Shown, String)>,
    game: Option<GameId>,
    data: NewsData,
    loading: bool,
    failed: bool,
    had_cache: bool,
    slide: usize,
    hovered: bool,
    focused: bool,
    suspended: bool,
    online: bool,
    serial: u64,
    last_fetch: Instant,
    refresh: Option<u32>,
    slide_timer: Option<u32>,
    slide_key: Option<(bool, bool, bool, usize, GameId)>,
    preload_key: Option<(bool, bool, Vec<GameId>, GameId)>,
    wanted: Option<NewsWanted>,
    wave: Option<Wave>,
    fetching: Option<String>,
}

// Returns the panel's glass with its rounded corners and large shadow.
fn glass() -> Content {
    Content::Glass(panel_glass(Corners::all(RADIUS), vec![SHADOW_2XL]))
}

impl NewsPanel {
    // Builds the news panel for the selected game and starts its ten minute refresh unless power saving.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> NewsPanel {
        let now = cx.now;
        let nodes = cx.scene().map(|scene| plant_frame(scene, parent));
        let [node, banner, art, jump, dots_row, heading, scroll] = nodes.unwrap_or([parent; 7]);
        let mut panel = NewsPanel {
            node,
            banner,
            art,
            media: None,
            jump,
            dots_row,
            dots: Vec::new(),
            heading,
            scroll,
            content: None,
            rows: Vec::new(),
            retry: None,
            drawn: None,
            game: None,
            data: NewsData::default(),
            loading: true,
            failed: false,
            had_cache: false,
            slide: 0,
            hovered: false,
            focused: false,
            suspended: cx.stores.ui.power_save,
            online: cx.stores.ui.online,
            serial: 0,
            last_fetch: now,
            refresh: None,
            slide_timer: None,
            slide_key: None,
            preload_key: None,
            wanted: None,
            wave: None,
            fetching: None,
        };
        panel.update(cx, Changed::UI);
        if !panel.suspended {
            panel.refresh = Some(cx.timer(REFRESH));
        }
        panel
    }

    // Refreshes the panel for the selected game, fetching on a game change or when back online.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        let id = cx.stores.ui.active_game;
        if self.game != Some(id) {
            self.fetch(cx, id);
        }
        self.drain(cx, id);
        let online = cx.stores.ui.online;
        if online && !self.online {
            self.fetch(cx, id);
        }
        self.online = online;
        let suspended = cx.stores.ui.power_save;
        if suspended != self.suspended {
            self.suspended = suspended;
            if suspended {
                self.refresh = None;
            } else {
                self.refresh_if_stale(cx, id);
                self.refresh = Some(cx.timer(REFRESH));
            }
        }
        self.preload(cx, id);
        self.draw(cx, id, changed.meets(Changed::LANGUAGE));
    }

    // Handles refresh and slide timers, banner hover and focus, and opening banners, rows and retry.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let id = cx.stores.ui.active_game;
        if let Some(media) = self.media.as_mut() {
            if media.event(cx, event).is_some() {
                return true;
            }
        }
        match event {
            Event::Timer(timer) if self.refresh == Some(*timer) => {
                self.refresh_if_stale(cx, id);
                self.refresh = Some(cx.timer(REFRESH));
                self.draw(cx, id, false);
                return true;
            }
            Event::Timer(timer) if self.slide_timer == Some(*timer) => {
                self.slide_timer = None;
                self.slide_key = None;
                let count = self.data.slideshow.len().max(1);
                self.slide = (self.slide + 1) % count;
                self.draw(cx, id, false);
                return true;
            }
            Event::Hover { node, on } if *node == self.banner => {
                self.hovered = *on;
                self.draw(cx, id, false);
                return true;
            }
            Event::Focus { node, .. } => {
                let inside =
                    node.is_some_and(|node| node == self.jump || self.dots.iter().any(|dot| dot.button == node));
                if inside != self.focused {
                    self.focused = inside;
                    self.draw(cx, id, false);
                }
                return false;
            }
            _ => {}
        }
        if activated(cx, self.jump, event) {
            if let Some(url) = self.banner_slide().map(|slide| slide.1).filter(|url| !url.is_empty()) {
                open_external(cx, &url);
            }
            return true;
        }
        if let Some(at) = self.dots.iter().position(|dot| activated(cx, dot.button, event)) {
            self.slide = at;
            self.draw(cx, id, false);
            return true;
        }
        if self.retry.is_some_and(|retry| activated(cx, retry, event)) {
            self.fetch(cx, id);
            self.draw(cx, id, false);
            return true;
        }
        if let Some(url) = self.rows.iter().find(|row| activated(cx, row.node, event)).map(|row| row.url.clone()) {
            open_external(cx, &url);
            return true;
        }
        false
    }

    // Removes the banner media and the panel.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(media) = self.media {
            media.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // ------------ Fetching ------------

    // Fetches the game's news, showing the cached or saved copy while the live fetch runs.
    fn fetch(&mut self, cx: &mut Cx, id: GameId) {
        let cached = feed(cx).cache.get(&id).cloned();
        if self.game != Some(id) {
            self.game = Some(id);
            self.data = cached.clone().unwrap_or_default();
            self.slide = 0;
        }
        feed(cx).serial += 1;
        self.serial = feed(cx).serial;
        self.had_cache = cached.is_some();
        self.loading = cached.is_none();
        self.failed = false;
        self.last_fetch = cx.now;
        let serial = self.serial;
        if cached.is_none() {
            get_saved_news_data(cx, id, move |cx, _, saved| {
                if saved.is_some() && !feed(cx).cache.contains_key(&id) {
                    deliver(cx, Arrival { serial, game: id, saved: true, data: saved });
                }
            });
        }
        get_news_data(cx, id, move |cx, _, data| {
            if let Some(data) = &data {
                feed(cx).cache.insert(id, data.clone());
            }
            deliver(cx, Arrival { serial, game: id, saved: false, data });
        });
    }

    // Takes the replies meant for this fetch and game, marking a failure only when nothing was cached.
    fn drain(&mut self, cx: &mut Cx, id: GameId) {
        let arrivals = std::mem::take(&mut feed(cx).inbox);
        for arrival in arrivals.into_iter().filter(|arrival| arrival.serial == self.serial && arrival.game == id) {
            match (arrival.saved, arrival.data) {
                (true, Some(saved)) => {
                    self.data = saved;
                    self.loading = false;
                }
                (true, None) => {}
                (false, Some(data)) => {
                    if self.slide >= data.slideshow.len() {
                        self.slide = 0;
                    }
                    self.data = data;
                    self.loading = false;
                }
                (false, None) => {
                    self.failed = !self.had_cache;
                    self.loading = false;
                }
            }
        }
    }

    // Fetches again when the last fetch is ten minutes or more old.
    fn refresh_if_stale(&mut self, cx: &mut Cx, id: GameId) {
        if cx.now.saturating_duration_since(self.last_fetch) >= REFRESH {
            self.fetch(cx, id);
        }
    }

    // Starts the background read of the other rail games once loaded, unless power saving.
    fn preload(&mut self, cx: &mut Cx, id: GameId) {
        let rail: Vec<GameId> = cx.stores.library.visible.iter().copied().filter(|game| *game != id).collect();
        let key = (self.loading, self.suspended, rail.clone(), id);
        if self.preload_key.as_ref() == Some(&key) {
            return;
        }
        self.preload_key = Some(key);
        if !self.loading && !self.suspended {
            preload(cx, rail);
        }
    }

    // ------------ Drawing ------------

    // Returns the current slide's image and link, falling back to the first slide.
    fn banner_slide(&self) -> Option<(Option<String>, String)> {
        let slides = &self.data.slideshow;
        let slide = slides.get(self.slide).or_else(|| slides.first())?;
        Some((slide.url.clone().filter(|url| !url.is_empty()), slide.jump_url.clone()))
    }

    // Draws the banner, dots, heading and feed, rebuilding the feed only when what it shows changed.
    fn draw(&mut self, cx: &mut Cx, id: GameId, relabel: bool) {
        self.draw_banner(cx, id);
        self.draw_dots(cx);
        self.arm_slides(cx, id);
        let title = t("home.news.title");
        if let Some(scene) = cx.scene() {
            scene.set_content(self.heading, Content::Text(label(&title, super::sans(12.5, 600), white(0.85))));
            scene.set_access(self.heading, Access::new(Role::Heading(3), &title));
        }
        let shown = if self.loading {
            Shown::Loading
        } else {
            let items = feed_items(&self.data, today());
            match (items.is_empty(), self.failed) {
                (true, true) => Shown::Failed,
                (true, false) => Shown::Empty,
                (false, _) => Shown::Items(items),
            }
        };
        let key = (id, shown.clone(), title);
        if relabel || self.drawn.as_ref() != Some(&key) {
            let refade = self.drawn.as_ref().is_none_or(|(game, was, _)| {
                *game != id || std::mem::discriminant(was) != std::mem::discriminant(&shown)
            });
            self.draw_content(cx, &shown, refade);
            self.drawn = Some(key);
        }
    }

    // Shows the current slide or the game's still, making the banner a button only when it has a link.
    fn draw_banner(&mut self, cx: &mut Cx, id: GameId) {
        let slide = self.banner_slide();
        let wanted = match slide.as_ref().and_then(|(url, _)| url.clone()) {
            Some(url) => NewsWanted::Remote(url),
            None => NewsWanted::Still(id),
        };
        if self.wanted.as_ref() != Some(&wanted) {
            self.wanted = Some(wanted.clone());
            self.wave = self.capture_wave(cx);
        }
        let jump = slide.as_ref().map(|(_, jump)| jump.clone()).filter(|jump| !jump.is_empty());
        let (count, at) = (self.data.slideshow.len(), self.slide.min(self.data.slideshow.len().saturating_sub(1)) + 1);
        let numbers = [("n", Arg::Number(at as f64)), ("total", Arg::Number(count as f64))];
        if let Some(scene) = cx.scene() {
            match &jump {
                Some(_) => {
                    scene.set_input(self.jump, pressable(Focus::Stop, false));
                    scene.set_access(self.jump, Access::new(Role::Button, &tv("home.news.openBanner", &numbers)));
                    scene.set_access(self.art, Access { hidden: true, ..Access::new(Role::Group, "") });
                }
                None => {
                    scene.set_input(self.jump, Input { hit: Hit::None, ..Input::default() });
                    scene.set_access(self.jump, Access { hidden: true, ..Access::new(Role::Group, "") });
                    let labelled = slide.is_some();
                    let name = if labelled { tv("home.news.banner", &numbers) } else { String::new() };
                    scene.set_access(self.art, Access { hidden: !labelled, ..Access::new(Role::Image, &name) });
                }
            }
        }
        let Some(src) = self.resolve(cx, &wanted) else {
            return;
        };
        let (wave, at) = (self.wave, None);
        let props = CrossfadeProps {
            src,
            playing: true,
            instant: false,
            wave,
            mask: None,
            takes_failures: false,
            at,
            quick: false,
        };
        match self.media.as_mut() {
            Some(media) => media.set(cx, props),
            None => self.media = Some(CrossfadeMedia::plant(cx, self.art, props)),
        }
    }

    // Returns the game switch wave reaching the banner, or nothing with reduced motion.
    fn capture_wave(&self, cx: &mut Cx) -> Option<Wave> {
        if motion::reduced() {
            return None;
        }
        let own = cx.scene().and_then(|scene| scene.bounds(self.banner))?;
        let client = window::client(cx.ui, cx.window);
        game_switch_wave(cx.ui, cx.now, own, (client.w, client.h))
    }

    // Returns the banner media to show, starting a fetch when the remote image is not cached yet.
    fn resolve(&mut self, cx: &mut Cx, wanted: &NewsWanted) -> Option<MediaSrc> {
        let still = |id: GameId| {
            let shown = game(id);
            assets::source(shown.wallpaper_static).map_or_else(
                || MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() },
                MediaSrc::Image,
            )
        };
        let url = match wanted {
            NewsWanted::Still(id) => return Some(still(*id)),
            NewsWanted::Remote(url) => url.clone(),
        };
        if feed(cx).failed_banners.contains(&url) {
            return Some(MediaSrc::Gradient { wash: Fill::None, glow: Fill::None });
        }
        if let Some(source) = assets::cached(cx.ui, &url) {
            return Some(MediaSrc::Image(source));
        }
        if self.fetching.as_deref() != Some(url.as_str()) {
            self.fetching = Some(url.clone());
            let asked = url.clone();
            assets::fetch(cx, &url, move |cx, _, source| {
                if source.is_none() {
                    feed(cx).failed_banners.insert(asked);
                }
                cx.stores.changed.insert(Changed::REMOTE);
            });
        }
        None
    }

    // Draws one dot per slide when there are two or more, widening the current one.
    fn draw_dots(&mut self, cx: &mut Cx) {
        let count = self.data.slideshow.len();
        let wanted = if count > 1 { count } else { 0 };
        let Some(scene) = cx.scene() else {
            return;
        };
        if wanted != self.dots.len() {
            for dot in self.dots.drain(..) {
                scene.remove(dot.button);
            }
            for index in 0..wanted {
                self.dots.push(plant_dot(scene, self.dots_row, index == self.slide));
            }
        }
        for (index, dot) in self.dots.iter_mut().enumerate() {
            let on = index == self.slide;
            let width = if on { DOT_ON } else { DOT_OFF };
            let numbered = tv("home.news.showBanner", &[("n", Arg::Number((index + 1) as f64))]);
            scene.set_access(dot.button, Access { current: on, ..Access::new(Role::Button, &numbered) });
            if dot.on != on {
                scene.animate(dot.pill, &[(Property::Opacity, dot_opacity(on))], css(HOVER_MS));
                dot.on = on;
            }
            if dot.width != width {
                scene.set_style(dot.pill, dot_style(width));
                scene.set(dot.pill, Property::EdgeRight, dot.width - width);
                scene.animate(dot.pill, &[(Property::EdgeRight, 0.0)], css(HOVER_MS));
                dot.width = width;
            }
        }
    }

    // Starts the slide timer unless hovered, focused, power saving or there is one slide.
    fn arm_slides(&mut self, cx: &mut Cx, id: GameId) {
        let count = self.data.slideshow.len();
        let key = (self.hovered, self.focused, self.suspended, count, id);
        if self.slide_key == Some(key) {
            return;
        }
        self.slide_key = Some(key);
        let paused = self.hovered || self.focused || self.suspended || count <= 1;
        self.slide_timer = (!paused).then(|| cx.timer(SLIDE));
    }

    // Replaces the feed with the loading, failed, empty or items view, fading it in on a new kind.
    fn draw_content(&mut self, cx: &mut Cx, shown: &Shown, refade: bool) {
        self.rows.clear();
        self.retry = None;
        let Some(scene) = cx.scene() else {
            return;
        };
        let column = Style { direction: Direction::Column, shrink: 0.0, ..flow() };
        let content = match self.content.take() {
            Some(old) if !refade => {
                scene.remove(old);
                scene.add(self.scroll, Content::Group)
            }
            old => {
                if let Some(old) = old {
                    scene.remove(old);
                }
                let content = scene.add(self.scroll, Content::Group);
                scene.set(content, Property::Opacity, 0.0);
                scene.animate(content, &[(Property::Opacity, 1.0)], fade(FADE_MS));
                content
            }
        };
        scene.set_style(content, column);
        self.content = Some(content);
        let fresh = content;
        match shown {
            Shown::Loading => plant_loading(scene, fresh),
            Shown::Failed => self.retry = Some(plant_failed(scene, fresh)),
            Shown::Empty => {
                let padding = Edges { top: 16.0, right: 7.0, bottom: 16.0, left: 7.0 };
                scene.set_style(fresh, Style { direction: Direction::Column, padding, shrink: 0.0, ..flow() });
                plant_note(scene, fresh, &t("home.news.empty"));
            }
            Shown::Items(items) => {
                let day = today();
                for item in items {
                    self.rows.extend(plant_row(scene, fresh, item, &fmt_news_date(&item.time, day)));
                }
            }
        }
    }
}

// ------------ Planting ------------

// Builds the panel's frame and returns its banner, art, link, dots, heading and scroll nodes.
fn plant_frame(scene: &mut Scene, parent: NodeId) -> [NodeId; 7] {
    let node = scene.add(parent, glass());
    let style =
        Style { size: (Dim::Px(WIDTH), Dim::Auto), direction: Direction::Column, padding: Edges::all(1.0), ..flow() };
    scene.set_style(node, style);
    let inner = scene.add(node, Content::Group);
    scene.set_style(inner, Style { direction: Direction::Column, ..flow() });
    scene.set_clip(inner, Clip::Rounded(Corners::all(RADIUS - 1.0)));
    let banner = scene.add(inner, Content::Box(plate(black(0.3), None, 0.0)));
    scene.set_style(banner, Style { size: (Dim::Auto, Dim::Px(BANNER)), shrink: 0.0, ..flow() });
    scene.set_clip(banner, Clip::Rounded(Corners::default()));
    scene.set_input(banner, Input { hit: Hit::Box, ..Input::default() });
    let art = scene.add(banner, Content::Group);
    scene.set_style(art, filled());
    scene.set_input(art, Input { hit: Hit::None, ..Input::default() });
    let jump = scene.add(banner, plain_box());
    scene.set_style(jump, filled());
    scene.set_input(jump, Input { hit: Hit::None, ..Input::default() });
    let dots_row = scene.add(banner, Content::Group);
    let inset = Edges { top: Dim::Auto, right: Dim::Px(6.0), bottom: Dim::Px(4.0), left: Dim::Auto };
    scene.set_style(
        dots_row,
        Style { position: Position::Absolute, inset, direction: Direction::Row, ..Style::default() },
    );
    let head = scene.add(inner, Content::Group);
    let padding = Edges { top: 10.0, right: 15.0, bottom: 10.0, left: 15.0 };
    scene
        .set_style(head, Style { direction: Direction::Row, align: Align::Center, gap: (8.0, 0.0), padding, ..flow() });
    let icon = scene.add(head, Content::Path(glyph(NEWSPAPER, white(0.45))));
    scene.set_style(icon, Style { size: (Dim::Px(14.0), Dim::Px(14.0)), shrink: 0.0, ..flow() });
    let heading = scene.add(head, plain_text());
    scene.set_style(heading, flow());
    let area = scene.add(inner, Content::Group);
    let padding = Edges { top: 4.0, right: 9.0, bottom: 10.0, left: 9.0 };
    scene.set_style(area, Style { direction: Direction::Column, padding, ..flow() });
    let scroll = scene.add(area, Content::Scroll(SCROLL));
    scene.set_style(scroll, Style { size: (Dim::Auto, Dim::Px(FEED)), direction: Direction::Column, ..flow() });
    [node, banner, art, jump, dots_row, heading, scroll]
}

// Returns a slide dot's opacity, full for the current slide.
fn dot_opacity(on: bool) -> f32 {
    if on {
        1.0
    } else {
        0.5
    }
}

// Returns a slide dot's style at a width.
fn dot_style(width: f32) -> Style {
    Style { size: (Dim::Px(width), Dim::Px(4.0)), shrink: 0.0, ..flow() }
}

// Builds one slide dot button with its pill.
fn plant_dot(scene: &mut Scene, row: NodeId, on: bool) -> Dot {
    let button = scene.add(row, plain_box());
    let padding = Edges { top: 0.0, right: 4.0, bottom: 0.0, left: 4.0 };
    scene.set_style(button, Style { size: (Dim::Auto, Dim::Px(12.0)), align: Align::Center, padding, ..flow() });
    scene.set_input(button, pressable(Focus::Stop, false));
    let pill = scene.add(button, Content::Box(plate(white(1.0), None, 2.0)));
    let width = if on { DOT_ON } else { DOT_OFF };
    scene.set_style(pill, dot_style(width));
    scene.set_input(pill, Input { hit: Hit::None, ..Input::default() });
    scene.set(pill, Property::Opacity, dot_opacity(on));
    Dot { button, pill, width, on }
}

// Draws three pulsing placeholder bars while the news loads.
fn plant_loading(scene: &mut Scene, parent: NodeId) {
    let padding = Edges { top: 10.0, right: 7.0, bottom: 10.0, left: 7.0 };
    scene.set_style(parent, Style { direction: Direction::Column, padding, gap: (0.0, 10.0), shrink: 0.0, ..flow() });
    scene.set_access(parent, Access { live: Live::Polite, ..Access::new(Role::Status, &t("home.news.loading")) });
    for width in [88.0, 74.0, 60.0] {
        let bar = scene.add(parent, Content::Box(plate(white(0.07), None, 4.0)));
        scene.set_style(bar, Style { size: (Dim::Pct(width), Dim::Px(13.0)), shrink: 0.0, ..flow() });
    }
    pulse(scene, parent);
}

// Returns the centred, wrapped look of a note in the feed.
fn note_look(text: &str) -> TextLook {
    let mut look = label(text, super::sans(12.0, 400), white(0.4));
    (look.centered, look.wrap) = (true, Some(WIDTH));
    look
}

// Adds a centred note to the feed.
fn plant_note(scene: &mut Scene, parent: NodeId, text: &str) -> NodeId {
    let node = scene.add(parent, Content::Text(note_look(text)));
    scene.set_style(node, Style { align_self: Some(Align::Stretch), ..flow() });
    node
}

// Draws the failed note with a Retry button and returns the button.
fn plant_failed(scene: &mut Scene, parent: NodeId) -> NodeId {
    let padding = Edges { top: 12.0, right: 7.0, bottom: 12.0, left: 7.0 };
    let style =
        Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 8.0), padding, shrink: 0.0, ..flow() };
    scene.set_style(parent, style);
    plant_note(scene, parent, &t("home.news.failed"));
    let rest = BoxLook { border: Some(super::hairline(white(0.12))), ..plate(white(0.0), None, 6.0) };
    let button = scene.add(parent, Content::Box(rest.clone()));
    let padding = Edges { top: 4.0, right: 11.0, bottom: 4.0, left: 11.0 };
    scene.set_style(button, Style { padding, shrink: 0.0, ..flow() });
    scene.set_input(button, pressable(Focus::Stop, false));
    let hover = BoxLook { fill: Fill::Solid(white(0.08)), ..rest.clone() };
    scene.set_states(button, lit(&rest, hover, None));
    let words = t("common.retry");
    scene.set_access(button, Access::new(Role::Button, &words));
    let text = scene.add(button, Content::Text(label(&words, super::sans(11.5, 500), white(0.75))));
    scene.set_style(text, flow());
    button
}

// Builds a feed row with its text and date, pressable only when the entry has a link.
fn plant_row(scene: &mut Scene, parent: NodeId, item: &NewsEntry, date: &str) -> Option<Row> {
    let rest = plate(white(0.0), None, 7.0);
    let linked = !item.jump_url.is_empty();
    let node = scene.add(parent, if linked { Content::Box(rest.clone()) } else { Content::Group });
    let padding = Edges { top: 0.0, right: 7.0, bottom: 0.0, left: 7.0 };
    let style = Style {
        direction: Direction::Row,
        align: Align::Center,
        justify: Align::Between,
        gap: (12.0, 0.0),
        size: (Dim::Auto, Dim::Px(NEWS_ROW)),
        padding,
        shrink: 0.0,
        ..flow()
    };
    scene.set_style(node, style);
    let mut words = label(&item.content, super::sans(12.5, 500), TEXT);
    (words.trim, words.line_height) = (Trim::Ellipsis, LineHeight::Times(1.3));
    let text = scene.add(node, Content::Text(words));
    scene.set_style(text, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let when = scene.add(node, Content::Text(label(date, super::sans(10.5, 400), white(0.42))));
    scene.set_style(when, Style { shrink: 0.0, ..flow() });
    if !linked {
        return None;
    }
    scene.set_input(node, pressable(Focus::Stop, false));
    scene.set_states(node, lit(&rest, plate(white(0.05), None, 7.0), None));
    scene.set_access(node, Access::new(Role::Button, &item.content));
    Some(Row { node, url: item.jump_url.clone() })
}

// ------------ Bottom Right Actions ------------
// The Home screen's two corner menus that open upwards: Community tools (the game's wiki, maps and other links) and
// Quick settings (updates, repair, folders, Steam, locate, move, uninstall, DirectX and download quality).

const NARROW: f32 = 200.0;
const WIDE: f32 = 236.0;
const MENU_TOP_ROOM: f32 = 124.0;
const MENU_SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

// Returns the corner menus' width, wider once the window reaches the Home menus breakpoint.
pub fn menu_width(window_width: f32) -> f32 {
    if window_width >= HOME_MENUS {
        WIDE
    } else {
        NARROW
    }
}

// ------------ Community Tools ------------
// A tool's label loses the game's name or short name in front (and the separator after it); "Official" becomes the
// official site's words. Its icon comes from words in its name.

// Picks a community tool's icon from words in its name, with a plain link icon as the fallback.
pub fn tool_icon(name: &str) -> &'static [&'static str] {
    let lower = name.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    if has(&["official", "homepage", "site"]) {
        GLOBE
    } else if has(&["news", "notice", "blog"]) {
        NEWSPAPER
    } else if has(&["track"]) {
        LINE_CHART
    } else if has(&["map"]) {
        MAP
    } else if has(&["build", "guide", "tier"]) {
        HAMMER
    } else if has(&["wiki", "database"]) {
        BOOK_OPEN
    } else if has(&["network", "hub", "community"]) {
        SHARE_2
    } else {
        EXTERNAL_LINK
    }
}

// Returns the text after a prefix matched without regard to case, or nothing when it does not match.
fn strip_prefix_folded<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    (!prefix.is_empty() && head.to_lowercase() == prefix.to_lowercase()).then(|| &text[prefix.len()..])
}

// Shortens a tool's label by dropping the game's name in front, and turns Official into the site words.
pub fn tool_label(raw: &str, name: &str, short: &str, official: &str) -> String {
    let mut label = raw.trim().to_string();
    for prefix in [name, short] {
        let Some(rest) = strip_prefix_folded(&label, prefix) else {
            continue;
        };
        let stripped = rest.trim_start_matches(|c: char| c.is_whitespace() || ":·–—-".contains(c)).trim();
        if !stripped.is_empty() {
            label = stripped.to_string();
            break;
        }
    }
    if label.eq_ignore_ascii_case("official") {
        label = official.to_string();
    }
    label
}

// ------------ Menu Rows ------------
// A row of either menu: an icon tile, its label (and a reason under it when one is given), and for a link a small
// arrow shown on hover. A disabled row is dimmed and takes no hover.

#[derive(Clone, Debug, PartialEq)]
struct RowItem {
    icon: &'static [&'static str],
    label: String,
    hint: Option<String>,
    disabled: bool,
}

// Returns the icon tile's look for a row, dimmed when the row is disabled.
fn tile_look(item: &RowItem) -> TileLook {
    if item.disabled {
        TileLook { fill: Ink::fixed(white(0.04)), ink: Ink::fixed(white(0.25)), ..menu_icon(false) }
    } else {
        menu_icon(false)
    }
}

// Returns the label colour for a row, faded when the row is disabled.
fn row_ink(item: &RowItem) -> Color {
    if item.disabled {
        white(0.3)
    } else {
        menu_row(false).ink
    }
}

// Returns a row's layout, taking no room when the row is not offered for the game.
fn menu_row_style(shown: bool) -> Style {
    let look = menu_row(false);
    let display = if shown { Display::Flex } else { Display::None };
    let (gap, padding) = ((look.gap, 0.0), look.padding);
    Style { display, direction: Direction::Row, align: Align::Center, gap, padding, shrink: 0.0, ..flow() }
}

struct ActionRow {
    node: NodeId,
    highlight: NodeId,
    fill: NodeId,
    icon: NodeId,
    text: NodeId,
    hint: NodeId,
    arrow: Option<NodeId>,
    item: Option<RowItem>,
    hovered: bool,
}

impl ActionRow {
    // Builds an empty menu row with its tile, label, reason line and, for a link, the hover arrow.
    fn plant(scene: &mut Scene, parent: NodeId, link: bool) -> ActionRow {
        let node = scene.add(parent, plain_box());
        scene.set_style(node, menu_row_style(true));
        let highlight = plant_highlight(scene, node, Edges { top: 1.0, right: 4.0, bottom: 1.0, left: 4.0 });
        let tile = scene.add(node, Content::Group);
        let side = (Dim::Px(28.0), Dim::Px(28.0));
        scene
            .set_style(tile, Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() });
        let fill = scene.add(tile, Content::Box(plate(white(0.06), None, RADIUS_TILE)));
        let inset = Edges::all(Dim::Px(0.0));
        scene.set_style(fill, Style { position: Position::Absolute, inset, ..Style::default() });
        let icon = scene.add(tile, Content::Path(glyph(EXTERNAL_LINK, white(0.65))));
        scene.set_style(icon, Style { size: (Dim::Px(14.0), Dim::Px(14.0)), shrink: 0.0, ..flow() });
        let words = scene.add(node, Content::Group);
        let column = Style {
            direction: Direction::Column,
            min: (Dim::Px(0.0), Dim::Auto),
            grow: if link { 1.0 } else { 0.0 },
            ..flow()
        };
        scene.set_style(words, column);
        let text = scene.add(words, plain_text());
        scene.set_style(text, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let hint = scene.add(words, plain_text());
        let arrow = link.then(|| {
            let arrow = scene.add(node, Content::Path(glyph(EXTERNAL_LINK, white(0.85))));
            scene.set_style(arrow, Style { size: (Dim::Px(12.0), Dim::Px(12.0)), shrink: 0.0, ..flow() });
            scene.set(arrow, Property::Opacity, 0.0);
            arrow
        });
        for still in [tile, words] {
            scene.set_input(still, Input { hit: Hit::None, ..Input::default() });
        }
        ActionRow { node, highlight, fill, icon, text, hint, arrow, item: None, hovered: false }
    }

    // Shows an item in the row, doing nothing when it already shows the same item.
    fn set(&mut self, scene: &mut Scene, item: RowItem) {
        if self.item.as_ref() == Some(&item) {
            return;
        }
        let tile = tile_look(&item);
        scene.set_input(self.node, pressable(Focus::Stop, item.disabled));
        scene
            .set_access(self.node, Access { description: item.hint.clone(), ..Access::new(Role::Button, &item.label) });
        scene.set_content(self.fill, Content::Box(plate(tile.fill.drawn(true), None, tile.radius)));
        scene.set_content(self.icon, Content::Path(glyph(item.icon, tile.ink.drawn(true))));
        let mut text = label(&item.label, super::sans(menu_row(false).size, 400), row_ink(&item));
        text.trim = Trim::Ellipsis;
        scene.set_content(self.text, Content::Text(text));
        let hint_style = match &item.hint {
            Some(hint) => {
                let mut look = label(hint, super::sans(11.0, 400), white(0.35));
                (look.wrap, look.line_height) = (Some(WIDE), super::LEADING_SNUG);
                scene.set_content(self.hint, Content::Text(look));
                flow()
            }
            None => Style { display: Display::None, ..flow() },
        };
        scene.set_style(self.hint, hint_style);
        if item.disabled {
            self.hovered = false;
        }
        self.item = Some(item);
        self.shade(scene);
    }

    // Fades the row's highlight, tile and arrow to match its hover, never lighting a disabled row.
    fn shade(&self, scene: &mut Scene) {
        let Some(item) = &self.item else {
            return;
        };
        let lit = self.hovered && !item.disabled;
        light(scene, self.highlight, lit);
        let tile = tile_look(item);
        let fade = css(HOVER_MS);
        scene.animate(self.fill, &[(Property::Opacity, tile.fill.opacity(lit))], fade);
        scene.animate(self.icon, &[(Property::Opacity, tile.ink.opacity(lit))], fade);
        if let Some(arrow) = self.arrow {
            scene.animate(arrow, &[(Property::Opacity, if lit { 0.5 } else { 0.0 })], fade);
        }
    }

    // Tracks hover on the row and tells whether an enabled row was activated.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
            return false;
        }
        let enabled = self.item.as_ref().is_some_and(|item| !item.disabled);
        enabled && activated(cx, self.node, event)
    }
}

// ------------ Pill Switch ------------
// A small capsule of choices (DX11 / DX12, SD / HD / UHD); the chosen one is lit. Dimmed and inert when locked.

struct PillSwitch {
    options: Vec<(String, NodeId, NodeId)>,
    disabled: bool,
}

const OPTION_INK: Ink = Ink { rest: white(0.45), hover: white(0.8) };

// Returns the input for a pill option, pressable or inert with a plain cursor when locked.
fn option_input(disabled: bool) -> Input {
    if disabled {
        Input { hit: Hit::Box, focus: Focus::None, cursor: Cursor::Default, disabled: true, drag: false, inert: false }
    } else {
        pressable(Focus::Stop, false)
    }
}

impl PillSwitch {
    // Builds the capsule of choices with the current value lit, dimmed and inert when locked.
    fn plant(
        scene: &mut Scene,
        parent: NodeId,
        options: &[(String, String)],
        value: &str,
        disabled: bool,
    ) -> PillSwitch {
        let capsule = BoxLook { border: Some(super::hairline(white(0.09))), ..plate(black(0.3), None, 7.0) };
        let node = scene.add(parent, Content::Box(capsule));
        let style = Style {
            direction: Direction::Row,
            align: Align::Center,
            gap: (2.0, 0.0),
            padding: Edges::all(2.0),
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(node, style);
        scene.set(node, Property::Opacity, if disabled { 0.45 } else { 1.0 });
        let options = options
            .iter()
            .map(|(id, words)| {
                let on = id == value;
                let fill = if on { white(0.14) } else { white(0.0) };
                let button = scene.add(node, Content::Box(plate(fill, None, 5.0)));
                let padding = Edges { top: 3.0, right: 6.0, bottom: 3.0, left: 6.0 };
                scene.set_style(button, Style { padding, shrink: 0.0, ..flow() });
                scene.set_input(button, option_input(disabled));
                scene.set_access(button, Access { checked: Some(on), ..Access::new(Role::Button, words) });
                let color = match (on, disabled) {
                    (true, _) => white(1.0),
                    (false, true) => white(0.3),
                    (false, false) => OPTION_INK.drawn(false),
                };
                let mut look = label(words, super::sans(10.0, 600), color);
                (look.line_height, look.tracking_em) = (LineHeight::Times(1.0), 0.01);
                let text = scene.add(button, Content::Text(look));
                scene.set_style(text, flow());
                scene.set_input(text, Input { hit: Hit::None, ..Input::default() });
                if !on && !disabled {
                    scene.set(text, Property::Opacity, OPTION_INK.opacity(false));
                }
                (id.clone(), button, text)
            })
            .collect();
        PillSwitch { options, disabled }
    }

    // Lights options on hover and returns the option picked, or nothing while the switch is locked.
    fn event(&mut self, cx: &mut Cx, event: &Event, value: &str) -> Option<String> {
        if let Event::Hover { node, on } = event {
            let text = self.options.iter().find(|(id, button, _)| button == node && id != value).map(|option| option.2);
            if let (Some(text), Some(scene)) = (text.filter(|_| !self.disabled), cx.scene()) {
                ink_to(scene, text, OPTION_INK, *on);
            }
            return None;
        }
        if self.disabled {
            return None;
        }
        self.options.iter().find(|(_, button, _)| activated(cx, *button, event)).map(|(id, _, _)| id.clone())
    }
}

// ------------ DirectX And Quality ------------
// The DirectX and Quality rows under the quick actions, shown only for games that offer the choice.
// DirectX locks before install, while mods need DX11 or with a custom launcher. Quality locks for a Steam copy too.

#[derive(Clone, Debug, PartialEq)]
struct ApiLook {
    value: String,
    locked: bool,
    tip: Option<String>,
    note: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
struct QualityLook {
    value: String,
    locked: bool,
    tip: Option<String>,
    line: Option<String>,
    apply: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
struct Extras {
    api: Option<ApiLook>,
    quality: Option<QualityLook>,
}

struct GameRow {
    hint: Hint,
    pills: PillSwitch,
    apply: Option<NodeId>,
}

// Draws a game row's icon tile, dimmed when the row is locked.
fn tile(scene: &mut Scene, parent: NodeId, shape: &'static [&'static str], locked: bool) {
    let (fill, ink) = if locked { (white(0.04), white(0.25)) } else { (white(0.06), white(0.65)) };
    let node = scene.add(parent, Content::Box(plate(fill, None, RADIUS_TILE)));
    let side = (Dim::Px(28.0), Dim::Px(28.0));
    scene.set_style(node, Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() });
    let icon = scene.add(node, Content::Path(glyph(shape, ink)));
    scene.set_style(icon, Style { size: (Dim::Px(14.0), Dim::Px(14.0)), shrink: 0.0, ..flow() });
}

// Adds a small wrapped note line to a game row at the given strength.
fn note(scene: &mut Scene, parent: NodeId, text: &str, alpha: f32, grow: bool) {
    let mut look = label(text, super::sans(11.0, 400), white(alpha));
    (look.wrap, look.line_height) = (Some(WIDE), super::LEADING_SNUG);
    let node = scene.add(parent, Content::Text(look));
    scene.set_style(node, Style { grow: if grow { 1.0 } else { 0.0 }, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
}

// Builds a game row's tooltip holder and padded block, returning nothing when there is no scene.
fn row_frame(cx: &mut Cx, parent: NodeId, tip: Option<String>) -> Option<(Hint, NodeId)> {
    let hint = Hint::plant(cx, parent, HintProps { tip, placement: Placement::Left, wrap: None });
    let scene = cx.scene()?;
    scene.set_style(hint.node, Style { direction: Direction::Column, align: Align::Stretch, shrink: 0.0, ..flow() });
    let block = scene.add(hint.node, Content::Group);
    let padding = Edges { top: 7.0, right: 12.0, bottom: 7.0, left: 12.0 };
    scene.set_style(block, Style { direction: Direction::Column, padding, ..flow() });
    Some((hint, block))
}

// Adds the row that holds a game row's tile, name and pills.
fn top_row(scene: &mut Scene, block: NodeId) -> NodeId {
    let row = scene.add(block, Content::Group);
    scene.set_style(row, Style { direction: Direction::Row, align: Align::Center, gap: (10.0, 0.0), ..flow() });
    row
}

// Returns a game row's name colour, faded when the row is locked.
fn row_text(locked: bool) -> Color {
    if locked {
        white(0.3)
    } else {
        white(0.85)
    }
}

// Builds the DirectX row with its DX11 and DX12 pills and the note shown with a custom launcher.
fn plant_api_row(cx: &mut Cx, parent: NodeId, look: &ApiLook) -> Option<GameRow> {
    let (hint, block) = row_frame(cx, parent, look.tip.clone())?;
    let scene = cx.scene()?;
    let row = top_row(scene, block);
    tile(scene, row, CPU, look.locked);
    let words = scene.add(row, Content::Group);
    scene.set_style(words, Style { direction: Direction::Column, grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let mut name = label("DirectX", super::sans(13.0, 400), row_text(look.locked));
    name.trim = Trim::Ellipsis;
    let text = scene.add(words, Content::Text(name));
    scene.set_style(text, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    if let Some(text) = &look.note {
        note(scene, words, text, 0.35, false);
    }
    let options: Vec<(String, String)> =
        GRAPHICS_APIS.iter().map(|(api, words)| (api.as_str().to_string(), words.to_string())).collect();
    let pills = PillSwitch::plant(scene, row, &options, &look.value, look.locked);
    Some(GameRow { hint, pills, apply: None })
}

// The line under the Quality row is as tall as its Apply button, and stays blank while it has nothing to say.
const QUALITY_LINE: f32 = 21.0;

// Builds the Quality row with its pills and the line under it, with an Apply button when needed.
fn plant_quality_row(cx: &mut Cx, parent: NodeId, look: &QualityLook) -> Option<GameRow> {
    let (hint, block) = row_frame(cx, parent, look.tip.clone())?;
    let scene = cx.scene()?;
    let row = top_row(scene, block);
    tile(scene, row, LAYERS, look.locked);
    let mut name = label(&t("home.quickSettings.quality"), super::sans(13.0, 400), row_text(look.locked));
    name.trim = Trim::Ellipsis;
    let text = scene.add(row, Content::Text(name));
    scene.set_style(text, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let options: Vec<(String, String)> =
        RESOURCE_QUALITY_OPTIONS.iter().map(|option| (option.value.as_str().to_string(), option.label())).collect();
    let pills = PillSwitch::plant(scene, row, &options, &look.value, look.locked);
    let mut apply = None;
    let under = scene.add(block, Content::Group);
    let margin = Edges { top: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
    let padding = Edges { left: 38.0, ..Edges::all(0.0) };
    let min = (Dim::Auto, Dim::Px(QUALITY_LINE));
    scene.set_style(
        under,
        Style { direction: Direction::Row, align: Align::Center, gap: (8.0, 0.0), margin, padding, min, ..flow() },
    );
    note(scene, under, look.line.as_deref().unwrap_or("\u{a0}"), 0.45, true);
    if let Some(blocked) = look.apply {
        let rest = plate(white(0.12), None, 6.0);
        let button = scene.add(under, Content::Box(rest.clone()));
        let padding = Edges { top: 5.0, right: 9.0, bottom: 5.0, left: 9.0 };
        scene.set_style(button, Style { padding, shrink: 0.0, ..flow() });
        scene.set_input(button, Input { disabled: false, inert: blocked, ..option_input(blocked) });
        scene.set_states(button, lit(&rest, plate(white(0.2), None, 6.0), None));
        scene.set(button, Property::Opacity, if blocked { 0.4 } else { 1.0 });
        let words = t("home.quickSettings.apply");
        scene.set_access(button, Access::new(Role::Button, &words));
        let mut look = label(&words, super::sans(11.0, 600), white(1.0));
        look.line_height = LineHeight::Times(1.0);
        let text = scene.add(button, Content::Text(look));
        scene.set_style(text, flow());
        apply = Some(button).filter(|_| !blocked);
    }
    Some(GameRow { hint, pills, apply })
}

// ------------ Quick Settings ------------
// The actions for the selected game, each disabled with its reason when it cannot run: repairs need a managed install
// and no job, a Steam copy cannot be moved, and uninstalling waits for the game.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickKind {
    CheckUpdates,
    QuickRepair,
    FullRepair,
    GameFolder,
    Screenshots,
    AddToSteam,
    Locate,
    Move,
    Uninstall,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuickItem {
    pub kind: QuickKind,
    pub label: String,
    pub hint: Option<String>,
    pub disabled: bool,
}

// Lists the quick actions the game offers, each disabled with its reason when it cannot run now.
pub fn quick_items(actions: &GameActions) -> Vec<QuickItem> {
    let GameActions { id, managed, installed, partial, running, job_active, steam_copy, .. } = *actions;
    let blocker = actions.uninstall_blocker.clone();
    let item = |kind, label: String, disabled: bool| QuickItem { kind, label, hint: None, disabled };
    let quick_hint = match (installed && managed, supports_quick_repair(id), job_active) {
        (true, false, _) => Some(t("home.quickSettings.onlyFullRepair")),
        (true, true, true) => Some(job_active_blocker()),
        _ => None,
    };
    vec![
        item(QuickKind::CheckUpdates, t("home.quickSettings.checkUpdates"), !installed || !managed),
        QuickItem {
            hint: quick_hint,
            ..item(
                QuickKind::QuickRepair,
                t("home.quickSettings.quickRepair"),
                !installed || !managed || !supports_quick_repair(id) || job_active,
            )
        },
        QuickItem {
            hint: (installed && managed && job_active).then(job_active_blocker),
            ..item(QuickKind::FullRepair, t("home.quickSettings.fullRepair"), !installed || !managed || job_active)
        },
        item(QuickKind::GameFolder, t("home.quickSettings.gameFolder"), !installed),
        item(QuickKind::Screenshots, t("common.screenshots"), false),
        item(QuickKind::AddToSteam, t("home.quickSettings.addToSteam"), !installed || steam_copy),
        item(QuickKind::Locate, t("home.quickSettings.locateInstall"), false),
        QuickItem {
            hint: if installed && !steam_copy { blocker.clone() } else { None },
            ..item(QuickKind::Move, t("home.quickSettings.moveGame"), !installed || steam_copy || running || job_active)
        },
        QuickItem {
            hint: if installed || partial { blocker.clone() } else { None },
            ..item(
                QuickKind::Uninstall,
                if partial { t("home.quickSettings.discardDownload") } else { t("home.quickSettings.uninstallGame") },
                (!installed && !partial) || blocker.is_some(),
            )
        },
    ]
}

// Returns the icon for a quick action.
fn quick_icon(kind: QuickKind) -> &'static [&'static str] {
    match kind {
        QuickKind::CheckUpdates => REFRESH_CW,
        QuickKind::QuickRepair => ZAP,
        QuickKind::FullRepair => WRENCH,
        QuickKind::GameFolder => FOLDER_OPEN,
        QuickKind::Screenshots => IMAGES,
        QuickKind::AddToSteam => GAMEPAD_2,
        QuickKind::Locate => FOLDER_SEARCH,
        QuickKind::Move => FOLDER_INPUT,
        QuickKind::Uninstall => TRASH_2,
    }
}

// Runs the picked quick action for the game, asking first for full repair, move and uninstall.
fn run_quick(cx: &mut Cx, kind: QuickKind, id: GameId) {
    let actions = GameActions::of(cx, id);
    match kind {
        QuickKind::CheckUpdates => actions.check_updates(cx),
        QuickKind::QuickRepair => actions.quick_repair(cx),
        QuickKind::FullRepair => actions.confirm_full_repair(cx),
        QuickKind::GameFolder => open_game_folder(cx, id),
        QuickKind::Screenshots => open_screenshot_folder(cx, id),
        QuickKind::AddToSteam => add_to_steam(cx, id),
        QuickKind::Locate => actions.locate(cx),
        QuickKind::Move => actions.confirm_move(cx),
        QuickKind::Uninstall => actions.confirm_uninstall(cx),
    }
}

#[derive(Default)]
struct CustomLaunchers(HashMap<GameId, bool>);

// Works out what the DirectX and Quality rows show and lock for the game, if it offers them.
fn extras_of(cx: &mut Cx, id: GameId, actions: &GameActions) -> Extras {
    let shown = game(id);
    let custom = cx.ui.slot::<CustomLaunchers>().0.get(&id).copied().unwrap_or(false);
    let force = mods_force_dx11(cx.ui, id);
    let api = shown.graphics_api_choice.then(|| {
        let chosen = cx.stores.customization.graphics_api.get(&id).copied().unwrap_or(shown.graphics_api_default);
        let value = if force { GraphicsApi::Dx11 } else { chosen };
        ApiLook {
            value: value.as_str().to_string(),
            locked: !actions.installed || force || custom,
            tip: (force && !custom).then(|| t("home.quickSettings.modsNeedDx11")),
            note: custom.then(|| t("home.quickSettings.notUsedWithCustomLauncher")),
        }
    });
    let quality = shown.resource_quality_choice.then(|| {
        let state = quality_state(cx, id, actions.installed, false, None);
        let locked = custom || state.steam_locked;
        let named = quality_label(state.quality);
        let line = if custom {
            t("home.quickSettings.notUsedWithCustomLauncher")
        } else if state.steam_locked {
            tv("home.quickSettings.qualitySteam", &[("quality", Arg::Text(named.clone()))])
        } else {
            let vars = [("installed", Arg::Text(state.installed_label.clone())), ("quality", Arg::Text(named.clone()))];
            tv("home.quickSettings.qualityPending", &vars)
        };
        QualityLook {
            value: state.quality.as_str().to_string(),
            locked,
            tip: (!custom && !state.pending && !actions.installed).then(|| t("home.quickSettings.qualityHint")),
            line: (locked || state.pending).then_some(line),
            apply: (state.pending && !custom).then_some(actions.job_active || actions.running),
        }
    });
    Extras { api, quality }
}

struct Quick {
    expand: ExpandUp,
    scroll: NodeId,
    rows: Vec<(QuickKind, ActionRow)>,
    extras: NodeId,
    api: Option<GameRow>,
    quality: Option<GameRow>,
    drawn: Option<Extras>,
    loaded: Option<(GameId, bool, bool)>,
    game: Option<GameId>,
}

// Returns the quick menu's scroll style, capped so the menu never grows past the window top.
fn scroll_style(window_height: f32) -> Style {
    let most = (window_height - MENU_TOP_ROOM).max(0.0);
    let padding = Edges { top: 6.0, right: 0.0, bottom: 6.0, left: 0.0 };
    Style { direction: Direction::Column, max: (Dim::Auto, Dim::Px(most)), padding, shrink: 0.0, ..flow() }
}

// Returns the props for a menu trigger with an icon and words at the given width.
fn labelled(icon: &'static [&'static str], words: String, width: f32) -> ExpandProps {
    ExpandProps {
        width: Dim::Px(width),
        trigger: Trigger::Labelled { icon: Icon { shape: icon, size: 15.0, spin: false }, label: words },
    }
}

impl Quick {
    // Builds the Quick settings menu with its scroll list, its action rows and room for the game rows.
    fn plant(cx: &mut Cx, parent: NodeId, window: (f32, f32)) -> Quick {
        let props = labelled(SETTINGS, t("home.quickSettings.title"), menu_width(window.0));
        let expand = ExpandUp::plant(cx, parent, props);
        let body = expand.body();
        let mut quick = Quick {
            expand,
            scroll: body,
            rows: Vec::new(),
            extras: body,
            api: None,
            quality: None,
            drawn: None,
            loaded: None,
            game: None,
        };
        if let Some(scene) = cx.scene() {
            quick.scroll = scene.add(body, Content::Scroll(MENU_SCROLL));
            scene.set_style(quick.scroll, scroll_style(window.1));
            let list = scene.add(quick.scroll, Content::Group);
            scene.set_style(list, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
            let kinds = [
                QuickKind::CheckUpdates,
                QuickKind::QuickRepair,
                QuickKind::FullRepair,
                QuickKind::GameFolder,
                QuickKind::Screenshots,
                QuickKind::AddToSteam,
                QuickKind::Locate,
                QuickKind::Move,
                QuickKind::Uninstall,
            ];
            for kind in kinds {
                quick.rows.push((kind, ActionRow::plant(scene, list, false)));
            }
            quick.extras = scene.add(list, Content::Group);
            scene.set_style(quick.extras, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
        }
        quick
    }

    // Refreshes the rows for the selected game, loading its Steam, mods and quality state on a change.
    fn update(&mut self, cx: &mut Cx, window: (f32, f32)) {
        let id = cx.stores.ui.active_game;
        self.expand.set(cx, labelled(SETTINGS, t("home.quickSettings.title"), menu_width(window.0)));
        let actions = GameActions::of(cx, id);
        if self.game != Some(id) {
            self.game = Some(id);
            load_steam(cx, id);
            load_mods_force_dx11(cx, id);
            store::load_regions(cx);
            get_custom_launcher(cx, id, move |cx, _, path| {
                cx.ui.slot::<CustomLaunchers>().0.insert(id, !path.is_empty());
                cx.stores.changed.insert(Changed::GAMES);
            });
        }
        let loaded = (id, actions.installed, actions.job_active);
        if self.loaded != Some(loaded) {
            self.loaded = Some(loaded);
            load_quality(cx, id, false);
        }
        let items = quick_items(&actions);
        if let Some(scene) = cx.scene() {
            scene.set_style(self.scroll, scroll_style(window.1));
            for (kind, row) in self.rows.iter_mut() {
                let item = items.iter().find(|item| item.kind == *kind).cloned();
                scene.set_style(row.node, menu_row_style(item.is_some()));
                if let Some(item) = item {
                    let (icon, disabled) = (quick_icon(item.kind), item.disabled);
                    row.set(scene, RowItem { icon, label: item.label, hint: item.hint, disabled });
                }
            }
        }
        let extras = extras_of(cx, id, &actions);
        if self.drawn.as_ref() != Some(&extras) {
            self.draw_extras(cx, &extras);
            self.drawn = Some(extras);
        }
    }

    // Rebuilds the DirectX and Quality rows from scratch for the new state.
    fn draw_extras(&mut self, cx: &mut Cx, extras: &Extras) {
        for row in [self.api.take(), self.quality.take()].into_iter().flatten() {
            row.hint.remove(cx);
        }
        if cx.scene().is_none() {
            return;
        }
        if let Some(look) = &extras.api {
            self.api = plant_api_row(cx, self.extras, look);
        }
        if let Some(look) = &extras.quality {
            self.quality = plant_quality_row(cx, self.extras, look);
        }
    }

    // Handles the menu's events, running a picked action or applying a DirectX or quality choice.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut took = self.expand.event(cx, event).is_some();
        let id = cx.stores.ui.active_game;
        let picked = self.rows.iter_mut().find_map(|(kind, row)| row.event(cx, event).then_some(*kind));
        if let Some(kind) = picked {
            self.expand.close(cx);
            run_quick(cx, kind, id);
            return true;
        }
        let drawn = self.drawn.clone();
        if let (Some(row), Some(look)) = (self.api.as_mut(), drawn.as_ref().and_then(|extras| extras.api.as_ref())) {
            took |= row.hint.event(cx, event);
            if let Some(value) = row.pills.event(cx, event, &look.value) {
                let api = GRAPHICS_APIS.iter().map(|(api, _)| *api).find(|api| api.as_str() == value);
                if let Some(api) = api {
                    store::set_graphics_api(cx, id, api);
                }
                return true;
            }
        }
        if let (Some(row), Some(look)) =
            (self.quality.as_mut(), drawn.as_ref().and_then(|extras| extras.quality.as_ref()))
        {
            took |= row.hint.event(cx, event);
            if let Some(value) = row.pills.event(cx, event, &look.value) {
                if let Ok(quality) = value.parse() {
                    set_quality(cx, id, quality, false);
                }
                return true;
            }
            if row.apply.is_some_and(|apply| activated(cx, apply, event)) {
                apply_quality(cx, id, false);
                return true;
            }
        }
        took
    }

    // Removes the game rows' tooltips and the Quick settings menu.
    fn remove(self, cx: &mut Cx) {
        for row in [self.api, self.quality].into_iter().flatten() {
            row.hint.remove(cx);
        }
        self.expand.remove(cx);
    }
}

// ------------ The Corner ------------
// The pair of menus at the bottom right, 200 px wide each, 236 px once the window is at least 1000 px wide.

struct Community {
    expand: ExpandUp,
    list: NodeId,
    rows: Vec<(String, ActionRow)>,
    drawn: Option<Vec<(String, String)>>,
}

impl Community {
    // Builds the Community tools menu with an empty list.
    fn plant(cx: &mut Cx, parent: NodeId, window: (f32, f32)) -> Community {
        let props = labelled(USERS, t("home.communityTools.title"), menu_width(window.0));
        let expand = ExpandUp::plant(cx, parent, props);
        let body = expand.body();
        let list = cx.scene().map_or(body, |scene| {
            let list = scene.add(body, Content::Group);
            let padding = Edges { top: 6.0, right: 0.0, bottom: 6.0, left: 0.0 };
            scene.set_style(list, Style { direction: Direction::Column, padding, shrink: 0.0, ..flow() });
            list
        });
        Community { expand, list, rows: Vec::new(), drawn: None }
    }

    // Rebuilds the tool rows from the game's community links, skipping the work when nothing changed.
    fn update(&mut self, cx: &mut Cx, window: (f32, f32)) {
        self.expand.set(cx, labelled(USERS, t("home.communityTools.title"), menu_width(window.0)));
        let id = cx.stores.ui.active_game;
        let shown = game(id);
        let official = t("home.communityTools.officialSite");
        let tools: Vec<(String, String)> = cx
            .stores
            .remote
            .links
            .get(id.as_str())
            .map(|links| links.community_tools.iter().map(|tool| (tool.name.clone(), tool.url.clone())).collect())
            .unwrap_or_default();
        let drawn: Vec<(String, String)> = tools
            .iter()
            .map(|(name, url)| (tool_label(name, shown.name, shown.short, &official), url.clone()))
            .collect();
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        for (_, row) in self.rows.drain(..) {
            scene.remove(row.node);
        }
        for ((name, url), (words, _)) in tools.iter().zip(&drawn) {
            let mut row = ActionRow::plant(scene, self.list, true);
            let item = RowItem { icon: tool_icon(name), label: words.clone(), hint: None, disabled: false };
            row.set(scene, item);
            self.rows.push((url.clone(), row));
        }
        self.drawn = Some(drawn);
    }

    // Handles the menu's events and opens a picked tool's link in the browser.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let took = self.expand.event(cx, event).is_some();
        let picked = self.rows.iter_mut().find_map(|(url, row)| row.event(cx, event).then(|| url.clone()));
        if let Some(url) = picked {
            self.expand.close(cx);
            open_external(cx, &url);
            return true;
        }
        took
    }
}

pub struct BottomRightActions {
    node: NodeId,
    community: Community,
    quick: Quick,
    window: (f32, f32),
}

impl BottomRightActions {
    // Builds the pair of corner menus at the bottom right of Home, sized to the current window.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> BottomRightActions {
        let client = window::client(cx.ui, cx.window);
        let window = (client.w, client.h);
        let node = cx.scene().map_or(parent, |scene| {
            let node = scene.add(parent, Content::Group);
            let inset = Edges { top: Dim::Auto, right: Dim::Px(16.0), bottom: Dim::Px(22.0), left: Dim::Auto };
            let style = Style {
                position: Position::Absolute,
                inset,
                direction: Direction::Row,
                align: Align::End,
                gap: (10.0, 0.0),
                ..Style::default()
            };
            scene.set_style(node, style);
            scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
            node
        });
        let community = Community::plant(cx, node, window);
        let quick = Quick::plant(cx, node, window);
        let mut actions = BottomRightActions { node, community, quick, window };
        actions.update(cx);
        actions
    }

    // Refreshes both menus for the selected game.
    pub fn update(&mut self, cx: &mut Cx) {
        let window = self.window;
        self.community.update(cx, window);
        self.quick.update(cx, window);
    }

    // Refreshes the menus for a new window size, ignoring a zero width and an unchanged size.
    pub fn resized(&mut self, cx: &mut Cx, window: (f32, f32)) {
        if window != self.window && window.0 > 0.0 {
            self.window = window;
            self.update(cx);
        }
    }

    // Passes an event to both menus and tells whether either took it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let community = self.community.event(cx, event);
        let quick = self.quick.event(cx, event);
        community || quick
    }

    // Removes both menus and their corner holder.
    pub fn remove(self, cx: &mut Cx) {
        self.community.expand.remove(cx);
        self.quick.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Start Bar ------------
// Home's Start button and playtime pill, the job card it morphs into while a download, upkeep job or pre-launch
// compile runs, and the job progress pieces the Downloads page shares.

// ------------ Start Button ------------
// The Start button and the playtime pill beside it, in the slot that turns into the job card while a download, an
// upkeep job or a pre-launch shader compile runs for the selected game.

const INK: Color = Color { r: 17, g: 17, b: 17, a: 1.0 };
const BUTTON_RADIUS: f32 = 12.0;
const GAP: f32 = 14.0;
const RIPPLE: f32 = 240.0;
const BAR_DELAY_MS: u64 = 180;
const ICON_IN: Timed = Timed { curve: EASE_BUD, ms: 280 };
const ICON_OUT: Timed = Timed { curve: EASE_BUD, ms: 220 };
const LABEL_IN: Timed = Timed { curve: EASE_BUD, ms: 240 };
const LABEL_OUT: Timed = Timed { curve: EASE_BUD, ms: 180 };
const RIPPLE_GROW: Timed = Timed { curve: EASE_BUD, ms: 700 };
const PRESS: Timed = Timed { curve: EASE_OUT, ms: 70 };
const SHADOW_MS: u32 = 200;
const IDLE_IN: u32 = 200;
const IDLE_IN_DELAY: Duration = Duration::from_millis(120);
const IDLE_OUT: u32 = 160;

// ------------ The Button's State ------------
// What the button reads and does: install, resume an unfinished install or a quality switch, update, launch, and
// while a launch is under way or the game runs, a state with no action.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonState {
    Install,
    Resume,
    Update,
    Launch,
    Starting,
    SteamWait,
    Running,
}

impl ButtonState {
    // Returns the words the button shows in this state.
    fn label(self) -> String {
        match self {
            ButtonState::Install => t("common.install"),
            ButtonState::Resume => t("common.resume"),
            ButtonState::Update => t("common.update"),
            ButtonState::Launch => t("home.startBar.buttons.launch"),
            ButtonState::Starting => t("home.startBar.buttons.starting"),
            ButtonState::SteamWait => t("home.startBar.buttons.waitingForSteam"),
            ButtonState::Running => t("home.startBar.buttons.running"),
        }
    }

    // Tells whether a launch is under way, starting or waiting for Steam.
    fn busy(self) -> bool {
        matches!(self, ButtonState::Starting | ButtonState::SteamWait)
    }

    // Tells whether the button can be pressed, which is neither while launching nor while running.
    fn idle(self) -> bool {
        !self.busy() && self != ButtonState::Running
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Press {
    Install,
    Enqueue,
    Launch,
    ResumeInstall(PendingInstall),
    Nothing,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    pub installed: bool,
    pub pending: Option<PendingInstall>,
    pub update: bool,
    pub switch_to: Option<ResourceQuality>,
    pub starting: bool,
    pub steam_wait: bool,
    pub running: bool,
    pub predownload: Option<PreDownload>,
}

// Picks the button's state and what a press does, with launching and running overriding the rest.
pub fn button_state(facts: &Facts) -> (ButtonState, Press) {
    let mut chosen = match (&facts.installed, &facts.pending) {
        (true, _) if facts.update => (ButtonState::Update, Press::Enqueue),
        (true, _) if facts.switch_to.is_some() => (ButtonState::Resume, Press::Enqueue),
        (true, _) => (ButtonState::Launch, Press::Launch),
        (false, Some(pending)) => (ButtonState::Resume, Press::ResumeInstall(pending.clone())),
        (false, None) => (ButtonState::Install, Press::Install),
    };
    if facts.starting {
        let state = if facts.steam_wait { ButtonState::SteamWait } else { ButtonState::Starting };
        chosen = (state, Press::Nothing);
    }
    if facts.running {
        chosen = (ButtonState::Running, Press::Nothing);
    }
    chosen
}

// Tells whether a version is plain dotted numbers with at least two parts.
fn plain_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() >= 2 && parts.iter().all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

// Returns the update tip naming the versions, or nothing when they are not plain or already match.
pub fn update_version_hint(versions: Option<&GameUpdateVersions>) -> Option<String> {
    let latest = versions?.latest_version.as_deref()?.trim();
    if latest.is_empty() || !plain_version(latest) {
        return None;
    }
    let current = versions?.current_version.as_deref().map(str::trim).unwrap_or_default();
    if current.is_empty() {
        return Some(tv("home.startBar.updateTo", &[("version", Arg::Text(latest.to_string()))]));
    }
    if !plain_version(current) || current == latest {
        return None;
    }
    let vars = [("current", Arg::Text(current.to_string())), ("latest", Arg::Text(latest.to_string()))];
    Some(tv("home.startBar.updateFromTo", &vars))
}

// Gathers the game's install, update, quality switch and launch facts from the stores.
fn facts_of(cx: &Cx, id: GameId) -> Facts {
    let games = &cx.stores.games;
    let chosen = cx.stores.customization.resource_quality.get(&id).copied();
    let switch_to = games.quality_switches.get(&id).copied().filter(|to| chosen.is_none_or(|chosen| chosen == *to));
    Facts {
        installed: games.installed.contains(&id),
        pending: games.pending_installs.get(&id).cloned(),
        update: games.updates.contains(&id),
        switch_to,
        starting: games.launching.contains(&id),
        steam_wait: games.launching_via_steam.contains(&id),
        running: games.running.contains(&id),
        predownload: games.update_versions.get(&id).and_then(|versions| versions.predownload.clone()),
    }
}

// Returns the button's tip, the update versions or the quality a resume finishes switching to.
fn tip_of(cx: &Cx, id: GameId, state: ButtonState, facts: &Facts) -> Option<String> {
    match (state, facts.switch_to) {
        (ButtonState::Update, _) => update_version_hint(cx.stores.games.update_versions.get(&id)),
        (ButtonState::Resume, Some(quality)) if facts.installed => {
            Some(tv("home.startBar.finishSwitch", &[("quality", Arg::Text(quality_label(quality)))]))
        }
        _ => None,
    }
}

// Returns the pre-download the row shows beside Launch, still on offer or already done.
fn chip_offer(state: ButtonState, facts: &Facts) -> Option<&PreDownload> {
    facts.predownload.as_ref().filter(|_| state == ButtonState::Launch)
}

// Returns the job card wanted for the game, an active job first, else a pre-launch shader compile.
fn wanted_card(cx: &Cx, id: GameId) -> Option<Wanted> {
    let job = cx.stores.queue.jobs.iter().find(|job| job.game_id == id.as_str() && is_active_job(job));
    if let Some(job) = job {
        return Some(Wanted::Job(job.clone()));
    }
    let shader = cx.stores.shaders.jobs.get(id.as_str()).filter(|job| job.prelaunch);
    shader.map(|job| Wanted::Shader(job.clone()))
}

// Launches the game, marking it as starting and as waiting for Steam when Steam takes over.
pub(crate) fn launch(cx: &mut Cx, id: GameId) {
    store::set_launching(cx.stores, id, true, false);
    launch_game(cx, id, move |cx, _, launched| {
        let games = &cx.stores.games;
        if !launched.accepted || games.running.contains(&id) {
            store::set_launching(cx.stores, id, false, false);
        } else if launched.via_steam && games.launching.contains(&id) {
            store::set_launching(cx.stores, id, true, true);
        }
    });
}

// Runs what a press of the button does, opening the install dialog or starting the job or game.
fn run_press(cx: &mut Cx, id: GameId, press: &Press) {
    match press {
        Press::Install => store::open_install(cx, id),
        Press::Enqueue => download_enqueue(cx, id, None),
        Press::Launch => launch(cx, id),
        Press::ResumeInstall(pending) => resume_install(cx, id, pending),
        Press::Nothing => {}
    }
}

// ------------ The Button's Lift ------------
// While it can be pressed the button rises a pixel under the pointer on the start spring, with a deeper shadow, and
// sinks a little while held; it stays raised while a dialog it opened sits under the pointer.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lift {
    Rest,
    Raised,
    Pressed,
}

// Returns how far the button lifts, raised on hover or while its dialog is held, sunk while pressed.
pub fn lift_of(idle: bool, hovered: bool, pressed: bool, held: bool) -> Lift {
    match (idle, hovered, pressed, held) {
        (false, ..) => Lift::Rest,
        (true, true, true, _) => Lift::Pressed,
        (true, true, false, _) | (true, false, _, true) => Lift::Raised,
        _ => Lift::Rest,
    }
}

// Returns the button's white plate with the shadow for its lift.
fn button_look(lift: Lift) -> BoxLook {
    let shadows = match lift {
        Lift::Rest => Vec::new(),
        Lift::Raised => vec![START_RAISED[0]],
        Lift::Pressed => vec![START_PRESSED],
    };
    BoxLook { shadows, ..plate(white(1.0), None, BUTTON_RADIUS) }
}

// Returns the soft shadow layer under the button.
fn under_look() -> BoxLook {
    BoxLook { fill: Fill::None, radius: Corners::all(BUTTON_RADIUS), shadows: vec![START], border: None }
}

// Moves the button and its shadow layer to a lift, springing up and pressing in quickly.
fn apply_lift(scene: &mut Scene, button: NodeId, under: NodeId, lift: Lift) {
    scene.set_content(button, Content::Box(button_look(lift)));
    for node in [button, under] {
        match lift {
            Lift::Rest => scene.animate(node, &[(Property::OffsetY, 0.0), (Property::Scale, 1.0)], SPRING_START),
            Lift::Raised => scene.animate(node, &[(Property::OffsetY, -1.0), (Property::Scale, 1.0)], SPRING_START),
            Lift::Pressed => scene.animate(node, &[(Property::OffsetY, 0.0), (Property::Scale, 0.975)], PRESS),
        }
    }
    let (shown, ms) = if lift == Lift::Pressed { (0.0, PRESS.ms) } else { (1.0, SHADOW_MS) };
    scene.animate(under, &[(Property::Opacity, shown)], css(ms));
}

// ------------ The Button's Face ------------
// The icon and label for one state. A new face comes in while the old one leaves and is then taken away.
// Running shows three moving bars and one ripple, and Starting a slow sheen across the button.

struct Face {
    node: NodeId,
    icon: NodeId,
    label: NodeId,
    ripple: Option<NodeId>,
    words: String,
    leaving: Option<u32>,
}

// Returns a dark icon path at a stroke width, filled when asked.
fn path(shape: &'static [&'static str], stroke: f32, filled: bool) -> Content {
    let fill = filled.then_some(Fill::Solid(INK));
    Content::Path(PathLook {
        shape: Shape::Icon(shape),
        view: (24.0, 24.0),
        stroke: Some((stroke, INK)),
        fill,
        round: true,
        fixed_stroke: false,
    })
}

// Draws the state's mark, the three moving bars for Running or a spinner, play or download icon.
fn plant_mark(cx: &mut Cx, slot: NodeId, state: ButtonState) {
    let reduced = motion::reduced();
    let Some(scene) = cx.scene() else {
        return;
    };
    let sized = Style { size: (Dim::Px(16.0), Dim::Px(16.0)), shrink: 0.0, ..flow() };
    let icon = match state {
        ButtonState::Running => {
            let row = scene.add(slot, Content::Group);
            let (gap, middle) = ((2.5, 0.0), Align::Center);
            scene.set_style(
                row,
                Style { direction: Direction::Row, align: middle, justify: middle, gap, ..sized.clone() },
            );
            let bars: Vec<NodeId> = (0..3)
                .map(|_| {
                    let bar = scene.add(row, Content::Box(plate(INK, None, 2.0)));
                    scene.set_style(bar, Style { size: (Dim::Px(2.5), Dim::Px(14.0)), shrink: 0.0, ..flow() });
                    bar
                })
                .collect();
            if reduced {
                return;
            }
            for (index, bar) in bars.into_iter().enumerate() {
                cx.after(Duration::from_millis(BAR_DELAY_MS * index as u64), move |cx, _| {
                    if let Some(scene) = cx.scene() {
                        let wave = ACTIVITY_BAR;
                        scene.repeat(bar, wave.property, wave.from, wave.to, wave.timed, wave.alternate);
                    }
                });
            }
            return;
        }
        ButtonState::Starting | ButtonState::SteamWait => {
            plant_icon(scene, slot, Icon { shape: LOADER_2, size: 16.0, spin: !reduced }, INK)
        }
        ButtonState::Launch => scene.add(slot, path(PLAY, 1.5, true)),
        _ => scene.add(slot, path(DOWNLOAD, 2.4, false)),
    };
    scene.set_style(icon, sized);
}

// Returns the face's label look for the given words.
fn face_look(words: &str) -> Content {
    let mut look = label(words, super::sans(15.0, 600), INK);
    look.tracking_em = -0.005;
    Content::Text(look)
}

// Builds a face for a state, growing its icon and raising its label in when animated.
fn plant_face(cx: &mut Cx, button: NodeId, state: ButtonState, animated: bool) -> Option<Face> {
    let words = state.label();
    let scene = cx.scene()?;
    let node = scene.add(button, Content::Group);
    let style = Style {
        position: Position::Absolute,
        inset: Edges::all(Dim::Px(0.0)),
        direction: Direction::Row,
        align: Align::Center,
        justify: Align::Center,
        gap: (10.0, 0.0),
        ..Style::default()
    };
    scene.set_style(node, style);
    scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
    let icon = scene.add(node, Content::Group);
    let side = (Dim::Px(16.0), Dim::Px(16.0));
    scene.set_style(icon, Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() });
    let text = scene.add(node, face_look(&words));
    scene.set_style(text, Style { shrink: 0.0, ..flow() });
    if animated {
        scene.set(icon, Property::Opacity, 0.0);
        scene.set(icon, Property::Scale, 0.55);
        scene.animate(icon, &[(Property::Opacity, 1.0), (Property::Scale, 1.0)], ICON_IN);
        scene.set(text, Property::Opacity, 0.0);
        scene.set(text, Property::OffsetY, 6.0);
        scene.animate(text, &[(Property::Opacity, 1.0), (Property::OffsetY, 0.0)], LABEL_IN);
    }
    let ripple = (animated && state == ButtonState::Running && !motion::reduced()).then(|| {
        let look = BoxLook { fill: ripple(), radius: pill(RIPPLE), ..BoxLook::default() };
        let node = scene.add(node, Content::Box(look));
        let inset = Edges {
            top: Dim::Px(BUTTON_H / 2.0 - RIPPLE / 2.0),
            right: Dim::Auto,
            bottom: Dim::Auto,
            left: Dim::Px(BUTTON_W / 2.0 - RIPPLE / 2.0),
        };
        let size = (Dim::Px(RIPPLE), Dim::Px(RIPPLE));
        scene.set_style(node, Style { position: Position::Absolute, inset, size, ..Style::default() });
        scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
        scene.set(node, Property::Scale, 0.15);
        scene.animate(node, &[(Property::Scale, 1.0), (Property::Opacity, 0.0)], RIPPLE_GROW);
        node
    });
    plant_mark(cx, icon, state);
    Some(Face { node, icon, label: text, ripple, words, leaving: None })
}

// Fades a face's icon, label and ripple out and sets the timer that takes it away.
fn retire_face(cx: &mut Cx, face: &mut Face) {
    if let Some(scene) = cx.scene() {
        scene.animate(face.icon, &[(Property::Opacity, 0.0), (Property::Scale, 0.55)], ICON_OUT);
        scene.animate(face.label, &[(Property::Opacity, 0.0), (Property::OffsetY, -6.0)], LABEL_OUT);
        if let Some(ripple) = face.ripple {
            scene.animate(ripple, &[(Property::Opacity, 0.0)], fade(100));
        }
    }
    face.leaving = Some(cx.timer(Duration::from_millis(u64::from(ICON_OUT.ms))));
}

// ------------ Playtime Pill ------------
// Beside the Start button: the time played in total. It opens upwards to today, this week, this month, all time, the
// average session and when the game was last played (full date and time on hover), then a bar per day of the last week.

const WEEK_DAYS: u32 = 7;
const BAR_AREA: f32 = 26.0;
const BAR_MIN: f32 = 3.0;
const BAR_GAP: f32 = 5.0;

// Reads the last played stamp, with or without a time zone, as milliseconds.
fn last_played_ms(raw: Option<&str>) -> Option<f64> {
    let raw = raw?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(stamp) = DateTime::parse_from_rfc3339(raw) {
        return Some(stamp.timestamp_millis() as f64);
    }
    let local = NaiveDateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S%.f").ok()?;
    Local.from_local_datetime(&local).earliest().map(|stamp| stamp.timestamp_millis() as f64)
}

// Returns the local calendar day for a time in milliseconds.
fn local_day(ms: f64) -> Option<chrono::NaiveDate> {
    ms.is_finite().then(|| Local.timestamp_millis_opt(ms as i64).single()).flatten().map(|at| at.date_naive())
}

// Says when the game was last played, in minutes, hours, yesterday or a date.
fn fmt_last_played(ts: Option<f64>, now_ms: f64) -> String {
    let Some(ts) = ts else {
        return t("format.never");
    };
    let mins = ((now_ms - ts) / 60000.0).floor();
    if mins < 1.0 {
        return t("format.justNowCapital");
    }
    if mins < 60.0 {
        return tv("format.minutesAgo", &[("n", Arg::Number(mins))]);
    }
    let (Some(today), Some(day)) = (local_day(now_ms), local_day(ts)) else {
        return String::new();
    };
    match (today - day).num_days() {
        ..=0 => tv("format.hoursAgo", &[("n", Arg::Number((mins / 60.0).floor()))]),
        1 => t("home.playtimeTracker.yesterday"),
        _ => fmt_date(ts, DateParts { weekday: false, day: true, month: true, year: day.year() != today.year() }),
    }
}

#[derive(Clone, Debug, PartialEq)]
struct PillLook {
    title: String,
    total: String,
    heading: String,
    rows: Vec<(String, String, Option<String>)>,
    color: Color,
    bars: Vec<(f32, String)>,
}

// Returns a day bar's height for its minutes against the week's busiest day, or nothing for a day with none.
fn bar_height(minutes: f64, max: f64) -> f32 {
    if minutes <= 0.0 {
        return 0.0;
    }
    ((minutes / max.max(1.0)) as f32 * BAR_AREA).max(BAR_MIN).min(BAR_AREA).round()
}

// Works out the pill's total, its rows for today, week, month, all time, average and last played, and the week's bars.
fn pill_look(cx: &mut Cx, id: GameId) -> PillLook {
    let now = text::now(cx.ui);
    let time_format = cx.stores.settings.time_format();
    let color = cx.stores.customization.game_color(id.as_str());
    let data = &cx.stores.playtime.data;
    let day = today();
    let range = |days: u32| range_total(day, &data.dashboard.daily, days, GameFilter::Game(id), 0);
    let stats = data.pill.get(id.as_str());
    let all_time = stats.map_or(0.0, |stats| stats.all_time_minutes);
    let sessions = stats.map_or(0.0, |stats| stats.sessions);
    let last = last_played_ms(stats.and_then(|stats| stats.last_played.as_deref()));
    let average = if sessions > 0.0 { all_time / sessions } else { 0.0 };
    let rows = vec![
        (t("common.today"), fmt_hm(range(1)), None),
        (t("common.thisWeek"), fmt_hm(range(7)), None),
        (t("home.playtimeTracker.thisMonth"), fmt_hm(range(30)), None),
        (t("common.allTime"), fmt_hm(all_time), None),
        (t("home.playtimeTracker.avgSession"), fmt_hm(average), None),
        (
            t("home.playtimeTracker.lastPlayed"),
            fmt_last_played(last, now),
            last.map(|ts| fmt_date_time(ts, time_format)),
        ),
    ];
    let week = build_mini_days(day, &data.dashboard.daily, WEEK_DAYS, GameFilter::Game(id));
    let max = week.iter().map(|day| day.minutes).fold(1.0, f64::max);
    let bars = week
        .iter()
        .map(|day| {
            let date = Arg::Text(fmt_day_tip(day.date));
            let tip = if day.minutes > 0.0 {
                tv("playtime.charts.dayTotal", &[("date", date), ("time", Arg::Text(fmt_hm(day.minutes)))])
            } else {
                tv("playtime.charts.dayNoPlaytime", &[("date", date)])
            };
            (bar_height(day.minutes, max), tip)
        })
        .collect();
    PillLook {
        title: t("common.playtime"),
        total: fmt_hm(all_time),
        heading: t("common.playtime"),
        rows,
        color,
        bars,
    }
}

struct PillRow {
    label: NodeId,
    hint: Hint,
    value: NodeId,
}

struct PillBar {
    hint: Hint,
    fill: NodeId,
}

struct PlaytimePill {
    expand: ExpandUp,
    title: NodeId,
    total: NodeId,
    heading: NodeId,
    rows: Vec<PillRow>,
    bars: Vec<PillBar>,
    look: Option<PillLook>,
}

// Returns the pill's fixed width and custom trigger props.
fn pill_props() -> ExpandProps {
    ExpandProps { width: Dim::Px(200.0), trigger: Trigger::Custom { gap: 8.0, pad: 16.0 } }
}

// Plants the row of one bar per day of the last week, each in a hint that names its day and time.
fn plant_bars(cx: &mut Cx, panel: NodeId) -> Vec<PillBar> {
    let Some(row) = cx.scene().map(|scene| {
        let row = scene.add(panel, Content::Group);
        let margin = Edges { top: Dim::Px(12.0), ..Edges::all(Dim::Px(0.0)) };
        let size = (Dim::Auto, Dim::Px(BAR_AREA));
        let style = Style { direction: Direction::Row, align: Align::End, gap: (BAR_GAP, 0.0), size, margin, ..flow() };
        scene.set_style(row, style);
        let name = tv("playtime.charts.lastDays", &[("count", Arg::Number(f64::from(WEEK_DAYS)))]);
        scene.set_access(row, Access::new(Role::Group, &name));
        row
    }) else {
        return Vec::new();
    };
    let mut bars = Vec::new();
    for _ in 0..WEEK_DAYS {
        let hint = Hint::plant(cx, row, HintProps { tip: None, placement: Placement::Bottom, wrap: None });
        let Some(fill) = cx.scene().map(|scene| {
            let (size, min) = ((Dim::Auto, Dim::Pct(100.0)), (Dim::Px(0.0), Dim::Auto));
            let column = Style { direction: Direction::Column, align: Align::Stretch, justify: Align::End, ..flow() };
            scene.set_style(hint.node, Style { grow: 1.0, basis: Dim::Px(0.0), size, min, ..column });
            let fill = scene.add(hint.node, Content::Box(plate(white(0.09), None, 0.0)));
            scene.set_style(fill, Style { size: (Dim::Pct(100.0), Dim::Px(2.0)), ..flow() });
            scene.set_clip(fill, Clip::Rounded(Corners::all(3.0)));
            scene.set_input(fill, Input { hit: Hit::None, ..Input::default() });
            fill
        }) else {
            hint.remove(cx);
            continue;
        };
        bars.push(PillBar { hint, fill });
    }
    bars
}

impl PlaytimePill {
    // Builds the playtime pill with its clock, total, six stat rows and the week's bars, and starts live playtime.
    fn plant(cx: &mut Cx, parent: NodeId, id: GameId) -> PlaytimePill {
        store::watch_live(cx, true);
        let expand = ExpandUp::plant(cx, parent, pill_props());
        let (button, body) = (expand.button, expand.body());
        let nodes = cx.scene().map(|scene| {
            let still = Input { hit: Hit::None, ..Input::default() };
            let icon = scene.add(button, Content::Path(glyph(CLOCK_4, white(1.0))));
            scene.set_style(icon, Style { size: (Dim::Px(14.0), Dim::Px(14.0)), shrink: 0.0, ..flow() });
            scene.set(icon, Property::Opacity, 0.75);
            let title = scene.add(button, plain_text());
            scene.set_style(title, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
            let total = scene.add(button, plain_text());
            scene.set_style(total, Style { shrink: 0.0, ..flow() });
            for node in [icon, title, total] {
                scene.set_input(node, still);
            }
            let panel = scene.add(body, Content::Group);
            let padding = Edges { top: 12.0, right: 16.0, bottom: 12.0, left: 16.0 };
            scene.set_style(panel, Style { direction: Direction::Column, padding, shrink: 0.0, ..flow() });
            let heading = scene.add(panel, plain_text());
            let margin = Edges { bottom: Dim::Px(9.0), ..Edges::all(Dim::Px(0.0)) };
            scene.set_style(heading, Style { margin, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
            let list = scene.add(panel, Content::Group);
            scene.set_style(list, Style { direction: Direction::Column, gap: (0.0, 9.0), ..flow() });
            (title, total, heading, list, panel)
        });
        let (title, total, heading, list, panel) = nodes.unwrap_or((button, button, button, button, button));
        let mut rows = Vec::new();
        for at in 0..6 {
            let planted = cx.scene().map(|scene| {
                let row = scene.add(list, plain_box());
                let padding = Edges { top: if at == 3 { 9.0 } else { 0.0 }, ..Edges::all(0.0) };
                let style = Style {
                    direction: Direction::Row,
                    align: Align::Center,
                    justify: Align::Between,
                    padding,
                    ..flow()
                };
                scene.set_style(row, style);
                let label = scene.add(row, plain_text());
                scene.set_style(label, Style { shrink: 0.0, ..flow() });
                (row, label)
            });
            let Some((row, label)) = planted else {
                continue;
            };
            let hint = Hint::plant(cx, row, HintProps { tip: None, placement: Placement::Left, wrap: None });
            let value = cx.scene().map_or(hint.node, |scene| {
                let value = scene.add(hint.node, plain_text());
                scene.set_style(value, Style { shrink: 0.0, ..flow() });
                value
            });
            rows.push(PillRow { label, hint, value });
        }
        let bars = plant_bars(cx, panel);
        let mut pill = PlaytimePill { expand, title, total, heading, rows, bars, look: None };
        pill.update(cx, id);
        pill
    }

    // Redraws the pill's words, tips and bars when its numbers change.
    fn update(&mut self, cx: &mut Cx, id: GameId) {
        self.expand.set(cx, pill_props());
        let look = pill_look(cx, id);
        if self.look.as_ref() == Some(&look) {
            return;
        }
        for (row, (_, _, tip)) in self.rows.iter_mut().zip(&look.rows) {
            row.hint.set(cx, HintProps { tip: tip.clone(), placement: Placement::Left, wrap: None });
        }
        for (bar, (_, tip)) in self.bars.iter_mut().zip(&look.bars) {
            bar.hint.set(cx, HintProps { tip: Some(tip.clone()), placement: Placement::Bottom, wrap: None });
        }
        if let Some(scene) = cx.scene() {
            scene.set_content(self.title, Content::Text(label(&look.title, super::sans(13.0, 500), white(0.7))));
            scene.set_content(self.total, Content::Text(label(&look.total, super::sans(14.0, 600), TEXT)));
            let mut heading = label(&look.heading, super::sans(10.0, 500), white(0.4));
            (heading.upper, heading.tracking_em, heading.trim) = (true, 0.1, Trim::Ellipsis);
            scene.set_content(self.heading, Content::Text(heading));
            for (row, (name, value, _)) in self.rows.iter().zip(&look.rows) {
                scene.set_content(row.label, Content::Text(label(name, super::sans(12.0, 400), white(0.55))));
                scene.set_content(row.value, Content::Text(label(value, super::sans(13.0, 600), TEXT)));
            }
            for (bar, (height, _)) in self.bars.iter().zip(&look.bars) {
                let (fill, height) = if *height > 0.0 { (look.color, *height) } else { (white(0.09), 2.0) };
                scene.set_content(bar.fill, Content::Box(plate(fill, None, 0.0)));
                scene.set_style(bar.fill, Style { size: (Dim::Pct(100.0), Dim::Px(height)), ..flow() });
            }
        }
        self.look = Some(look);
    }

    // Passes an event to the pill, its row tips and its bar tips, and tells whether one took it.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut took = self.expand.event(cx, event).is_some();
        for row in &mut self.rows {
            took |= row.hint.event(cx, event);
        }
        for bar in &mut self.bars {
            took |= bar.hint.event(cx, event);
        }
        took
    }

    // Stops live playtime and removes the pill with its row and bar tips.
    fn remove(self, cx: &mut Cx) {
        store::watch_live(cx, false);
        for row in self.rows {
            row.hint.remove(cx);
        }
        for bar in self.bars {
            bar.hint.remove(cx);
        }
        self.expand.remove(cx);
    }
}

// ------------ Pre-download Chip ------------
// Beside the Start button: a glass chip in the playtime pill's look that queues the next version's pre-download.
// Once that is done it stays, marked with a check and the version, and no longer presses.

const SLOT: f32 = 46.0;

struct PredownloadChip {
    hint: Hint,
    button: NodeId,
    highlight: NodeId,
    icon: NodeId,
    title: NodeId,
    size: NodeId,
    shown: Option<PreDownload>,
}

// Returns the chip's tip: the version it fetches, or that the version is on disk for its release.
fn chip_tip(offer: &PreDownload) -> HintProps {
    let key = if offer.done { "home.startBar.predownloaded" } else { "home.startBar.predownloadTip" };
    let tip = tv(key, &[("version", Arg::Text(offer.version.clone()))]);
    HintProps { tip: Some(tip), placement: Placement::Right, wrap: None }
}

// Returns the chip's icon, label key and value: a download mark and the size, or a check and the version once done.
fn chip_face(offer: &PreDownload) -> (&'static [&'static str], &'static str, String) {
    match offer.done {
        true => (CHECK_CIRCLE_2, "home.startBar.predownloadDone", offer.version.clone()),
        false => (DOWNLOAD, "home.startBar.predownload", offer.bytes.map(fmt_bytes).unwrap_or_default()),
    }
}

impl PredownloadChip {
    // Plants the chip at the given place in the row with its download mark, label and size.
    fn plant(cx: &mut Cx, parent: NodeId, at: usize, offer: &PreDownload) -> PredownloadChip {
        let mut hint = Hint::plant(cx, parent, chip_tip(offer));
        let nodes = cx.scene().map(|scene| {
            scene.reorder(hint.node, at);
            let glass = scene.add(hint.node, Content::Glass(menu_panel()));
            let rim = Edges::all(1.0);
            scene.set_style(glass, Style { size: (Dim::Auto, Dim::Px(SLOT)), padding: rim, shrink: 0.0, ..flow() });
            let button = scene.add(glass, plain_box());
            let row = Style {
                direction: Direction::Row,
                align: Align::Center,
                gap: (8.0, 0.0),
                padding: Edges { top: 0.0, right: 16.0, bottom: 0.0, left: 16.0 },
                size: (Dim::Auto, Dim::Px(SLOT - 2.0)),
                shrink: 0.0,
                ..flow()
            };
            scene.set_style(button, row);
            scene.set_clip(button, Clip::Rounded(Corners::all(RADIUS_UI - 1.0)));
            scene.set_input(button, pressable(Focus::Stop, false));
            let highlight = plant_highlight(scene, button, Edges::all(4.0));
            let icon = scene.add(button, Content::Path(glyph(DOWNLOAD, white(1.0))));
            scene.set_style(icon, Style { size: (Dim::Px(14.0), Dim::Px(14.0)), shrink: 0.0, ..flow() });
            scene.set(icon, Property::Opacity, 0.75);
            let title = scene.add(button, plain_text());
            let size = scene.add(button, plain_text());
            for node in [title, size] {
                scene.set_style(node, Style { shrink: 0.0, ..flow() });
            }
            for node in [icon, title, size] {
                scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
            }
            (button, highlight, icon, title, size)
        });
        let fallback = (hint.node, hint.node, hint.node, hint.node, hint.node);
        let (button, highlight, icon, title, size) = nodes.unwrap_or(fallback);
        hint.focus_with(button);
        let mut chip = PredownloadChip { hint, button, highlight, icon, title, size, shown: None };
        chip.update(cx, offer);
        chip
    }

    // Redraws the chip's mark, words and tip when the offer changes, dimming its highlight once it is done.
    fn update(&mut self, cx: &mut Cx, offer: &PreDownload) {
        if self.shown.as_ref() == Some(offer) {
            return;
        }
        self.hint.set(cx, chip_tip(offer));
        let (shape, key, value) = chip_face(offer);
        let name = t(key);
        if let Some(scene) = cx.scene() {
            scene.set_content(self.icon, Content::Path(glyph(shape, white(1.0))));
            scene.set_content(self.title, Content::Text(label(&name, super::sans(13.0, 500), white(0.7))));
            scene.set_content(self.size, Content::Text(label(&value, super::sans(14.0, 600), TEXT)));
            let role = if offer.done { Role::Label } else { Role::Button };
            scene.set_access(self.button, Access::new(role, &format!("{name} {value}")));
            if offer.done {
                light(scene, self.highlight, false);
            }
        }
        self.shown = Some(offer.clone());
    }

    // Tells whether the chip still offers the pre-download, so it lights and presses.
    fn offers(&self) -> bool {
        self.shown.as_ref().is_some_and(|offer| !offer.done)
    }

    // Lights the chip under the pointer and queues the pre-download on a press, telling whether it took the event.
    fn event(&mut self, cx: &mut Cx, id: GameId, event: &Event) -> bool {
        let mut took = self.hint.event(cx, event);
        if let Event::Hover { node, on } = event {
            if *node == self.button {
                let lit = *on && self.offers();
                if let Some(scene) = cx.scene() {
                    light(scene, self.highlight, lit);
                }
                took = true;
            }
        }
        if self.offers() && activated(cx, self.button, event) {
            predownload_enqueue(cx, id);
            took = true;
        }
        took
    }

    // Removes the chip and its tip.
    fn remove(self, cx: &mut Cx) {
        self.hint.remove(cx);
    }
}

// Shows, refreshes or removes the row's chip for the offer, planting it right after the Start button.
fn sync_chip(cx: &mut Cx, chip: &mut Option<PredownloadChip>, row: NodeId, offer: Option<&PreDownload>) {
    match (offer, chip.as_mut()) {
        (Some(offer), Some(shown)) => shown.update(cx, offer),
        (Some(offer), None) => *chip = Some(PredownloadChip::plant(cx, row, 1, offer)),
        (None, Some(_)) => {
            if let Some(gone) = chip.take() {
                gone.remove(cx);
            }
        }
        (None, None) => {}
    }
}

// Passes an event to the row's chip, if it has one, and tells whether it took it.
fn chip_event(cx: &mut Cx, chip: &mut Option<PredownloadChip>, id: GameId, event: &Event) -> bool {
    chip.as_mut().is_some_and(|chip| chip.event(cx, id, event))
}

// Removes the row's chip, if it has one.
fn drop_chip(cx: &mut Cx, chip: Option<PredownloadChip>) {
    if let Some(chip) = chip {
        chip.remove(cx);
    }
}

// ------------ The Idle Row ------------
// The Start button, in a Hint for its update or quality-switch tip, and the playtime pill beside it. Hovering or
// focusing an Install button starts loading the install dialog's data.

struct Idle {
    node: NodeId,
    hint: Hint,
    button: NodeId,
    under: NodeId,
    slosh: Option<NodeId>,
    clipped: bool,
    faces: Vec<Face>,
    state: ButtonState,
    press: Press,
    lift: Lift,
    hovered: bool,
    pressed: bool,
    pill: Option<PlaytimePill>,
    chip: Option<PredownloadChip>,
}

// Returns the button's input, pressable while idle and disabled with a plain cursor otherwise.
fn button_input(idle: bool) -> Input {
    if idle {
        pressable(Focus::Stop, false)
    } else {
        Input { hit: Hit::Box, focus: Focus::None, cursor: Cursor::Default, disabled: true, drag: false, inert: false }
    }
}

impl Idle {
    // Builds the idle row with the Start button, its tip and the playtime pill unless hidden.
    fn plant(cx: &mut Cx, slot: NodeId, id: GameId, hide_playtime: bool, animated: bool) -> Option<Idle> {
        let facts = facts_of(cx, id);
        let (state, press) = button_state(&facts);
        let tip = tip_of(cx, id, state, &facts);
        let scene = cx.scene()?;
        let node = scene.insert(slot, 0, Content::Group);
        let inset = Edges { top: Dim::Auto, right: Dim::Auto, bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
        let style = Style {
            position: Position::Absolute,
            inset,
            direction: Direction::Row,
            align: Align::End,
            gap: (GAP, 0.0),
            ..Style::default()
        };
        scene.set_style(node, style);
        scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
        if animated {
            scene.set(node, Property::Opacity, 0.0);
            scene.animate_after(node, &[(Property::Opacity, 1.0)], fade(IDLE_IN), IDLE_IN_DELAY);
        }
        let mut hint = Hint::plant(cx, node, HintProps { tip, placement: Placement::Right, wrap: None });
        let scene = cx.scene()?;
        let under = scene.add(hint.node, Content::Box(under_look()));
        let filled = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
        scene.set_style(under, filled);
        scene.set_input(under, Input { hit: Hit::None, ..Input::default() });
        let button = scene.add(hint.node, Content::Box(button_look(Lift::Rest)));
        scene.set_style(button, Style { size: (Dim::Px(BUTTON_W), Dim::Px(BUTTON_H)), shrink: 0.0, ..flow() });
        scene.watch_size(button, true);
        scene.set_on_top(hint.node, true);
        hint.focus_with(button);
        let mut idle = Idle {
            node,
            hint,
            button,
            under,
            slosh: None,
            clipped: false,
            faces: Vec::new(),
            state,
            press,
            lift: Lift::Rest,
            hovered: false,
            pressed: false,
            pill: None,
            chip: None,
        };
        if let Some(face) = plant_face(cx, button, state, false) {
            idle.faces.push(face);
        }
        idle.dress(cx, state, true);
        idle.set_pill(cx, id, hide_playtime);
        sync_chip(cx, &mut idle.chip, idle.node, chip_offer(state, &facts));
        Some(idle)
    }

    // Refreshes the button's tip, press and face for the game, swapping faces when the state changes.
    fn update(&mut self, cx: &mut Cx, id: GameId, hide_playtime: bool, held: bool) {
        let facts = facts_of(cx, id);
        let (state, press) = button_state(&facts);
        let tip = tip_of(cx, id, state, &facts);
        self.hint.set(cx, HintProps { tip, placement: Placement::Right, wrap: None });
        self.press = press;
        if state != self.state {
            for face in self.faces.iter_mut().filter(|face| face.leaving.is_none()) {
                retire_face(cx, face);
            }
            if let Some(face) = plant_face(cx, self.button, state, true) {
                self.faces.push(face);
            }
            self.dress(cx, state, false);
        } else if let Some(face) = self.faces.iter_mut().rev().find(|face| face.leaving.is_none()) {
            let words = state.label();
            if words != face.words {
                if let Some(scene) = cx.scene() {
                    scene.set_content(face.label, face_look(&words));
                }
                face.words = words;
            }
        }
        self.set_pill(cx, id, hide_playtime);
        sync_chip(cx, &mut self.chip, self.node, chip_offer(state, &facts));
        self.relift(cx, held);
    }

    // Sets the button's state, input and sheen, adding the sheen only while a launch is under way.
    fn dress(&mut self, cx: &mut Cx, state: ButtonState, first: bool) {
        self.state = state;
        let wants_slosh = state.busy() && !motion::reduced();
        let words = state.label();
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_input(self.button, button_input(state.idle()));
        scene.set_access(self.button, Access::new(Role::Button, &words));
        match (wants_slosh, self.slosh) {
            (true, None) => {
                let node = scene.add(self.button, Content::Box(BoxLook { fill: slosh(), ..BoxLook::default() }));
                let inset = Edges { top: Dim::Px(0.0), right: Dim::Auto, bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
                let style = Style {
                    position: Position::Absolute,
                    inset,
                    size: (Dim::Pct(250.0), Dim::Auto),
                    ..Style::default()
                };
                scene.set_style(node, style);
                scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
                let wave = crate::views::assets::slosh(BUTTON_W);
                scene.repeat(node, wave.property, wave.from, wave.to, wave.timed, wave.alternate);
                self.slosh = Some(node);
            }
            (false, Some(node)) => {
                scene.remove(node);
                self.slosh = None;
            }
            (true, Some(node)) => scene.reorder(node, usize::MAX),
            (false, None) => {}
        }
        if first {
            apply_lift(scene, self.button, self.under, Lift::Rest);
        }
        self.reclip(cx);
    }

    // Clips the button to its corners only while a sheen or ripple needs it.
    fn reclip(&mut self, cx: &mut Cx) {
        let wanted = self.slosh.is_some() || self.faces.iter().any(|face| face.ripple.is_some());
        if wanted == self.clipped {
            return;
        }
        self.clipped = wanted;
        if let Some(scene) = cx.scene() {
            let clip = if wanted { Clip::Rounded(Corners::all(BUTTON_RADIUS)) } else { Clip::None };
            scene.set_clip(self.button, clip);
        }
    }

    // Applies the lift for the current hover, press and held state when it changed.
    fn relift(&mut self, cx: &mut Cx, held: bool) {
        let lift = lift_of(self.state.idle(), self.hovered, self.pressed, held);
        if lift == self.lift {
            return;
        }
        self.lift = lift;
        if let Some(scene) = cx.scene() {
            apply_lift(scene, self.button, self.under, lift);
        }
    }

    // Adds, refreshes or removes the playtime pill to match the hide setting.
    fn set_pill(&mut self, cx: &mut Cx, id: GameId, hide_playtime: bool) {
        match (hide_playtime, self.pill.as_mut()) {
            (true, Some(_)) => {
                if let Some(pill) = self.pill.take() {
                    pill.remove(cx);
                }
            }
            (false, Some(pill)) => pill.update(cx, id),
            (false, None) => self.pill = Some(PlaytimePill::plant(cx, self.node, id)),
            (true, None) => {}
        }
    }

    // Handles face timers, hover, press and focus, and runs a press, warming the install dialog on hover.
    fn event(&mut self, cx: &mut Cx, id: GameId, held: bool, event: &Event) -> bool {
        if let Event::Timer(timer) = event {
            if let Some(at) = self.faces.iter().position(|face| face.leaving == Some(*timer)) {
                let face = self.faces.remove(at);
                if let Some(scene) = cx.scene() {
                    scene.remove(face.node);
                }
                self.reclip(cx);
                return true;
            }
        }
        let tipped = self.hint.event(cx, event);
        let mut took = tipped;
        match event {
            Event::Hover { node, on } if *node == self.hint.node => {
                self.hovered = *on;
                if *on && self.state == ButtonState::Install {
                    warm_install(cx, id);
                }
                self.relift(cx, held);
                took = true;
            }
            Event::Press { node, on } if *node == self.button => {
                self.pressed = *on;
                self.relift(cx, held);
                took = true;
            }
            Event::Focus { node: Some(node), .. } if *node == self.button && self.state == ButtonState::Install => {
                warm_install(cx, id);
            }
            _ => {}
        }
        let clicked = matches!(event, Event::Click { node, .. } if *node == self.hint.node);
        if (activated(cx, self.button, event) || clicked) && self.state.idle() {
            let press = self.press.clone();
            run_press(cx, id, &press);
            took = true;
        }
        if let Some(pill) = self.pill.as_mut() {
            took |= pill.event(cx, event);
        }
        took |= chip_event(cx, &mut self.chip, id, event);
        took
    }

    // Fades the idle row out, makes it ignore the pointer and returns the timer for its removal.
    fn leave(&mut self, cx: &mut Cx) -> u32 {
        if let Some(scene) = cx.scene() {
            scene.set_input(self.node, Input { hit: Hit::None, ..Input::default() });
            scene.animate(self.node, &[(Property::Opacity, 0.0)], fade(IDLE_OUT));
        }
        cx.timer(Duration::from_millis(u64::from(IDLE_OUT)))
    }

    // Removes the row's tip, its playtime pill and the row.
    fn remove(self, cx: &mut Cx) {
        self.hint.remove(cx);
        if let Some(pill) = self.pill {
            pill.remove(cx);
        }
        drop_chip(cx, self.chip);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ The Slot ------------
// The idle row and the job card share one slot. A job for the selected game (or its pre-launch compile) replaces the
// row with the card; when it ends the row fades back in under the card as it pours away.

pub struct StartBar {
    pub node: NodeId,
    morph: StartMorph,
    idle: Option<Idle>,
    leaving: Vec<(u32, Idle)>,
    warmed: Option<GameId>,
    held: bool,
}

impl StartBar {
    // Builds the start bar with the job card or the idle row, whichever the selected game needs.
    pub fn plant(cx: &mut Cx, parent: NodeId, hide_playtime: bool) -> StartBar {
        let id = cx.stores.ui.active_game;
        let node = cx.scene().map_or(parent, |scene| {
            let node = scene.add(parent, Content::Group);
            scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
            node
        });
        let wanted = wanted_card(cx, id);
        let carded = wanted.is_some();
        let morph = StartMorph::plant(cx, node, wanted, id);
        let idle = if carded { None } else { Idle::plant(cx, node, id, hide_playtime, false) };
        let mut bar = StartBar { node, morph, idle, leaving: Vec::new(), warmed: None, held: false };
        bar.warm(cx, id);
        bar
    }

    // Makes the job card move the given node with its top edge as it grows and shrinks.
    pub fn follow(&mut self, cx: &mut Cx, node: NodeId) {
        self.morph.follow(cx, node);
    }

    // Swaps between the idle row and the job card, keeping the button raised while its dialog is open.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed, hide_playtime: bool) {
        let id = cx.stores.ui.active_game;
        let wanted = wanted_card(cx, id);
        let carded = wanted.is_some();
        self.morph.set(cx, wanted, id);
        if changed.meets(Changed::MODAL) {
            let open = cx.stores.modal.modal.is_some();
            let hovered = self.idle.as_ref().is_some_and(|idle| idle.hovered);
            self.held = open && (self.held || hovered);
        }
        match (carded, self.idle.take()) {
            (true, Some(mut idle)) => {
                let timer = idle.leave(cx);
                self.leaving.push((timer, idle));
            }
            (false, None) => self.idle = Idle::plant(cx, self.node, id, hide_playtime, true),
            (false, Some(mut idle)) => {
                idle.update(cx, id, hide_playtime, self.held);
                self.idle = Some(idle);
            }
            (true, None) => {}
        }
        self.warm(cx, id);
    }

    // Takes away rows that faded out and passes events to the card and the idle row.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Timer(timer) = event {
            if let Some(at) = self.leaving.iter().position(|(kept, _)| kept == timer) {
                let (_, idle) = self.leaving.remove(at);
                idle.remove(cx);
                return true;
            }
        }
        let id = cx.stores.ui.active_game;
        let mut took = self.morph.event(cx, event);
        let held = self.held;
        if let Some(idle) = self.idle.as_mut() {
            took |= idle.event(cx, id, held, event);
        }
        took
    }

    // Removes the card, the idle row, any rows still fading and the bar.
    pub fn remove(self, cx: &mut Cx) {
        self.morph.remove(cx);
        if let Some(idle) = self.idle {
            idle.remove(cx);
        }
        for (_, idle) in self.leaving {
            idle.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Starts loading the install dialog's data once for a game that is not installed.
    fn warm(&mut self, cx: &mut Cx, id: GameId) {
        let facts = facts_of(cx, id);
        let needs_install = !facts.installed && facts.pending.is_none();
        if !needs_install {
            self.warmed = None;
        } else if self.warmed != Some(id) {
            self.warmed = Some(id);
            warm_install(cx, id);
        }
    }
}

// ------------ Start Morph ------------
// The Start slot's job card: a download, update, repair, clean-up, move or removal, or the shaders compiling before a
// launch. It grows out of the Start button's shape when a job starts and pours back into it when the job ends.

pub const BUTTON_W: f32 = 200.0;
pub const BUTTON_H: f32 = 46.0;
pub const CARD_W: f32 = 414.0;
const DEFAULT_CARD_H: f32 = 111.0;
const SLACK: f32 = 48.0;
const CLIP_RADIUS: f32 = 12.0;
const CARD_RADIUS: f32 = 11.0;
const ICON: f32 = 40.0;
const FADE_IN: Timed = Timed { curve: EASE_OUT, ms: 180 };
const FADE_OUT: Timed = Timed { curve: EASE_OUT, ms: 200 };
const FADE_OUT_DELAY: Duration = Duration::from_millis(300);
const LINE: LineHeight = LineHeight::Times(1.3);

// ------------ The Morph ------------
// One value drives the slot, the grow from 0 for the Start button to 1 for the card, so the News panel rides its top.
// The clip's slack opens only over the last fifth so the shadow is not cut, and is dropped once the card lands.

// Returns how far the clip reaches past the card, opening only over the last fifth of the grow.
pub fn slack(grow: f32) -> f32 {
    ((grow - 0.8) * 5.0).clamp(0.0, 1.0) * SLACK
}

// Returns the slot's height at a grow, from the button's height up to the card's visible part.
pub fn slot_height(card_h: f32, grow: f32) -> f32 {
    card_h - ((1.0 - grow) * (card_h - BUTTON_H) - slack(grow)).max(0.0)
}

// Returns the card's clip rectangle at a grow, from the button's shape at the bottom left to the card.
pub fn card_clip(width: f32, height: f32, grow: f32) -> Rect {
    let give = slack(grow);
    let top = (1.0 - grow) * (height - BUTTON_H) - give;
    let right = (1.0 - grow) * (width - BUTTON_W) - give;
    Rect { x: -give, y: top, w: width - right + give, h: height + give - top }
}

// Returns the card's rounded clip for a grow.
fn morphed(width: f32, height: f32, grow: f32) -> Clip {
    let rect = card_clip(width, height, grow);
    Clip::Morph { from: (rect, CLIP_RADIUS), to: (rect, CLIP_RADIUS) }
}

// Returns the slot's style at the card's width and the given height.
pub fn slot_style(height: f32) -> Style {
    Style { size: (Dim::Px(CARD_W), Dim::Px(height)), shrink: 0.0, ..flow() }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Wanted {
    Job(QueueJob),
    Shader(ShaderJob),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Job,
    Shader,
}

impl Wanted {
    // Tells whether the wanted card is a job card or a shader card.
    fn key(&self) -> Key {
        match self {
            Wanted::Job(_) => Key::Job,
            Wanted::Shader(_) => Key::Shader,
        }
    }
}

enum Body {
    Job(JobCard),
    Shader(ShaderCard),
}

struct Card {
    node: NodeId,
    key: Key,
    body: Body,
    height: Option<f32>,
    leaving: Option<u32>,
}

pub struct StartMorph {
    slot: NodeId,
    grow: Driven,
    target: f32,
    card_h: f32,
    landed: bool,
    moving: bool,
    cards: Vec<Card>,
    follower: Option<NodeId>,
}

impl StartMorph {
    // Builds the morph already grown when a card is wanted, without animating.
    pub fn plant(cx: &mut Cx, slot: NodeId, wanted: Option<Wanted>, game: GameId) -> StartMorph {
        let target = if wanted.is_some() { 1.0 } else { 0.0 };
        let mut morph = StartMorph {
            slot,
            grow: Driven::new(target),
            target,
            card_h: DEFAULT_CARD_H,
            landed: wanted.is_some(),
            moving: false,
            cards: Vec::new(),
            follower: None,
        };
        if let Some(wanted) = wanted {
            morph.enter(cx, &wanted, game, false);
        }
        morph.apply(cx, cx.now);
        morph
    }

    // Swaps or refreshes the card and springs the slot towards the button or the card.
    pub fn set(&mut self, cx: &mut Cx, wanted: Option<Wanted>, game: GameId) {
        let current = self.cards.iter().position(|card| card.leaving.is_none());
        let key = wanted.as_ref().map(Wanted::key);
        if key != current.map(|at| self.cards[at].key) {
            if let Some(at) = current {
                self.leave(cx, at);
            }
            if let Some(wanted) = &wanted {
                self.enter(cx, wanted, game, true);
            }
        } else if let (Some(at), Some(wanted)) = (current, &wanted) {
            match (&mut self.cards[at].body, wanted) {
                (Body::Job(card), Wanted::Job(job)) => card.set(cx, job, game),
                (Body::Shader(card), Wanted::Shader(job)) => card.set(cx, job, game),
                _ => {}
            }
        }
        let target = if wanted.is_some() { 1.0 } else { 0.0 };
        if target != self.target {
            self.target = target;
            self.landed = false;
            let spring = if wanted.is_some() { SPRING_FLOW } else { SPRING_POUR };
            self.grow.go(target, Motion::Spring(spring), cx.now);
            self.run(cx, true);
        }
        let now = cx.now;
        if self.moving && self.grow.settled(now) {
            self.settle(cx);
        }
        self.apply(cx, now);
    }

    // Sets the node that moves with the card's top edge, such as the News panel.
    pub fn follow(&mut self, cx: &mut Cx, node: NodeId) {
        self.follower = Some(node);
        let now = cx.now;
        self.apply(cx, now);
    }

    // Steps the grow each frame, tracks card heights, drops faded cards and passes events to the card.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut took = false;
        match event {
            Event::Frame(now) if self.moving => {
                if self.grow.settled(*now) {
                    self.settle(cx);
                }
                self.apply(cx, *now);
                took = true;
            }
            Event::Sized { node, rect } => {
                if let Some(card) = self.cards.iter_mut().find(|card| card.node == *node) {
                    card.height = Some(rect.h);
                    if card.leaving.is_none() {
                        self.card_h = rect.h;
                    }
                    let now = cx.now;
                    self.apply(cx, now);
                    return true;
                }
            }
            Event::Timer(id) => {
                if let Some(at) = self.cards.iter().position(|card| card.leaving == Some(*id)) {
                    let card = self.cards.remove(at);
                    drop_card(cx, card);
                    return true;
                }
            }
            _ => {}
        }
        for card in self.cards.iter_mut().filter(|card| card.leaving.is_none()) {
            took |= match &mut card.body {
                Body::Job(body) => body.event(cx, event),
                Body::Shader(body) => body.event(cx, event),
            };
        }
        took
    }

    // Stops the frames and removes every card.
    pub fn remove(mut self, cx: &mut Cx) {
        self.run(cx, false);
        for card in std::mem::take(&mut self.cards) {
            drop_card(cx, card);
        }
    }

    // Builds a new card in the slot's glass, fading it in when animated.
    fn enter(&mut self, cx: &mut Cx, wanted: &Wanted, game: GameId, animated: bool) {
        let look = Content::Glass(card_glass());
        let Some(scene) = cx.scene() else {
            return;
        };
        let node = scene.add(self.slot, look);
        let inset = Edges { top: Dim::Auto, right: Dim::Auto, bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
        let padding = Edges { top: 15.0, right: 16.0, bottom: 15.0, left: 16.0 };
        let style = Style {
            position: Position::Absolute,
            inset,
            size: (Dim::Px(CARD_W), Dim::Auto),
            direction: Direction::Column,
            padding,
            ..Style::default()
        };
        scene.set_style(node, style);
        scene.set_input(node, Input { hit: Hit::Children, ..Input::default() });
        scene.watch_size(node, true);
        if animated {
            scene.set(node, Property::Opacity, 0.0);
            scene.animate(node, &[(Property::Opacity, 1.0)], morph_fade(FADE_IN));
        }
        let body = match wanted {
            Wanted::Job(job) => Body::Job(JobCard::plant(cx, node, job, game)),
            Wanted::Shader(job) => Body::Shader(ShaderCard::plant(cx, node, job, game)),
        };
        self.cards.push(Card { node, key: wanted.key(), body, height: None, leaving: None });
    }

    // Fades a card out after a short delay and takes it away later, at once with reduced motion.
    fn leave(&mut self, cx: &mut Cx, at: usize) {
        if motion::reduced() {
            let card = self.cards.remove(at);
            drop_card(cx, card);
            return;
        }
        let node = self.cards[at].node;
        if let Some(scene) = cx.scene() {
            scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
            scene.animate_after(node, &[(Property::Opacity, 0.0)], FADE_OUT, FADE_OUT_DELAY);
        }
        let gone = FADE_OUT_DELAY + Duration::from_millis(u64::from(FADE_OUT.ms));
        self.cards[at].leaving = Some(cx.timer(gone));
    }

    // Ends the motion and notes whether the card has landed.
    fn settle(&mut self, cx: &mut Cx) {
        self.landed = self.target >= 1.0;
        self.run(cx, false);
    }

    // Turns the frame pacer on or off for the fold, only when that changes.
    fn run(&mut self, cx: &mut Cx, on: bool) {
        if self.moving != on {
            self.moving = on;
            cx.frames(on);
        }
    }

    // Lays out the slot at the current grow in whole pixels, offsets the follower and clips the cards.
    fn apply(&self, cx: &mut Cx, now: Instant) {
        let grow = self.grow.at(now);
        let (card_h, landed) = (self.card_h, self.landed);
        let scale = window::scale(cx.ui, cx.window).max(1.0);
        let Some(scene) = cx.scene() else {
            return;
        };
        let height = slot_height(card_h, grow);
        let laid = if self.moving { (height * scale).ceil() / scale } else { height };
        scene.set_style(self.slot, slot_style(laid));
        if let Some(follower) = self.follower {
            scene.set(follower, Property::OffsetY, laid - height);
        }
        for card in &self.cards {
            let clipped = card.leaving.is_some() || !landed;
            let clip = if clipped { morphed(CARD_W, card.height.unwrap_or(card_h), grow) } else { Clip::None };
            scene.set_clip(card.node, clip);
        }
    }
}

// Returns a timed fade, or an instant change with reduced motion.
fn morph_fade(timed: Timed) -> Motion {
    if motion::reduced() {
        Motion::Instant
    } else {
        Motion::Timed(timed)
    }
}

// Returns the card's glass with its corners and shadows.
fn card_glass() -> GlassLook {
    panel_glass(Corners::all(CARD_RADIUS), JOB_CARD.to_vec())
}

// Removes a card's body and its glass.
fn drop_card(cx: &mut Cx, card: Card) {
    match card.body {
        Body::Job(body) => body.remove(cx),
        Body::Shader(body) => body.remove(cx),
    }
    if let Some(scene) = cx.scene() {
        scene.remove(card.node);
    }
}

// ------------ Card Parts ------------
// The game's icon with its ring (the stock one when a custom one fails to load), the name over its line, and the
// texts each card dresses.

struct GameIcon {
    node: NodeId,
    image: NodeId,
    pictured: Option<Source>,
    failed: Option<Source>,
}

// Returns the game icon's image, or a dim tile when there is none.
fn icon_content(source: Option<Source>) -> Content {
    match source {
        Some(source) => Content::Image(ImageLook { radius: Corners::all(10.0), ..ImageLook::of(source) }),
        None => Content::Box(plate(white(0.06), None, 10.0)),
    }
}

impl GameIcon {
    // Builds the game icon with its shadow, ring and image.
    fn plant(scene: &mut Scene, parent: NodeId, source: Option<Source>) -> GameIcon {
        let deep = BoxLook { fill: Fill::None, radius: Corners::all(10.0), shadows: vec![JOB_ICON[1]], border: None };
        let ring = BoxLook { shadows: vec![JOB_ICON[0]], ..deep.clone() };
        let node = scene.add(parent, Content::Box(deep));
        scene.set_style(node, Style { size: (Dim::Px(ICON), Dim::Px(ICON)), shrink: 0.0, ..flow() });
        let rim = scene.add(node, Content::Box(ring));
        scene.set_style(rim, filled());
        scene.set_input(rim, Input { hit: Hit::None, ..Input::default() });
        let image = scene.add(node, icon_content(source.clone()));
        scene.set_style(image, filled());
        GameIcon { node, image, pictured: source, failed: None }
    }

    // Shows the wanted icon, using the stock icon in place of one that failed to load.
    fn set(&mut self, scene: &mut Scene, game: GameId, wanted: Option<Source>) {
        let wanted = match wanted {
            Some(source) if Some(&source) == self.failed.as_ref() => icon_fallback(game),
            other => other,
        };
        if wanted == self.pictured {
            return;
        }
        match (&self.pictured, &wanted) {
            (Some(_), Some(source)) => scene.set_content(self.image, icon_content(Some(source.clone()))),
            _ => {
                scene.remove(self.image);
                self.image = scene.add(self.node, icon_content(wanted.clone()));
                scene.set_style(self.image, filled());
            }
        }
        self.pictured = wanted;
    }

    // Falls back to the stock icon when the shown image fails to load and tells whether it did.
    fn event(&mut self, scene: &mut Scene, game: GameId, event: &Event) -> bool {
        let Event::Image { node, ok: false } = event else {
            return false;
        };
        if *node != self.image {
            return false;
        }
        self.failed = self.pictured.clone();
        let wanted = self.pictured.clone();
        self.set(scene, game, wanted);
        true
    }
}

// Adds an empty text node with the given style.
fn text_node(scene: &mut Scene, parent: NodeId, style: Style) -> NodeId {
    let node = scene.add(parent, plain_text());
    scene.set_style(node, style);
    node
}

// Returns the style for text that keeps its width.
fn fixed() -> Style {
    Style { shrink: 0.0, ..flow() }
}

// Returns the style for text that may shrink to fit.
fn flexible() -> Style {
    Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() }
}

// Shows a text node with its look, or hides it when there is no text.
fn shown(scene: &mut Scene, node: NodeId, text: Option<&str>, style: Style, look: impl FnOnce(&str) -> TextLook) {
    match text {
        Some(text) => {
            scene.set_content(node, Content::Text(look(text)));
            scene.set_style(node, style);
        }
        None => scene.set_style(node, Style { display: Display::None, ..style }),
    }
}

// Returns the game name's look, cut with an ellipsis when too long.
fn name_look(name: &str) -> TextLook {
    let mut look = label(name, super::sans(13.5, 600), TEXT);
    (look.line_height, look.trim) = (LEADING_TIGHT, Trim::Ellipsis);
    look
}

// Returns the look of a small card line at a weight and colour.
fn line_look(text: &str, weight: u16, color: Color) -> TextLook {
    let mut look = label(text, super::sans(11.5, weight), color);
    look.line_height = LINE;
    look
}

// Returns the faint look of the dot between card texts.
fn morph_dot_look(text: &str) -> TextLook {
    line_look(text, 400, white(0.2))
}

// Returns the stats line's look with even digits, cut with an ellipsis when asked.
fn stats_look(text: &str, trimmed: bool) -> TextLook {
    let mut look = line_look(text, 400, white(0.5));
    look.tabular = true;
    if trimmed {
        look.trim = Trim::Ellipsis;
    }
    look
}

// Returns the large percent's look with even digits.
fn percent_look(text: &str) -> TextLook {
    let mut look = label(text, super::sans(17.0, 600), TEXT);
    (look.tracking_em, look.tabular) = (-0.01, true);
    look
}

// Returns the look of the card's small icon buttons.
fn morph_button_look() -> IconLook {
    let ink = Ink { rest: white(0.7), hover: white(1.0) };
    IconLook { side: 28.0, radius: RADIUS_TILE, fill: white(0.0), hover_fill: white(0.1), ink, ..IconLook::default() }
}

// Gives a card button its hover and press fills.
fn press_lit(cx: &mut Cx, button: &IconButton) {
    let look = morph_button_look();
    let Some(scene) = cx.scene() else {
        return;
    };
    let hover = Content::Box(plate(look.hover_fill, None, look.radius));
    let press = Content::Box(plate(white(0.16), None, look.radius));
    scene.set_states(button.node, States { hover: Some(hover), press: Some(press), press_scale: None, ms: HOVER_MS });
}

// Returns the props for a card icon button with its label and icon.
fn job_button(label: String, shape: &'static [&'static str]) -> IconButtonProps {
    IconButtonProps {
        label,
        icon: Some(Icon { shape, size: 14.0, spin: false }),
        look: morph_button_look(),
        ..IconButtonProps::default()
    }
}

// ------------ The Job Card ------------
// The game's icon, name and job kind, what the job is doing with its speed or size, the percent and its buttons.
// The line is muted while the job is parked or queued, and the staged progress sits under it.

#[derive(Clone, Debug, PartialEq)]
pub struct Holder {
    pub name: String,
    pub pauses: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FirstButton {
    StartNow(String),
    Pause(String),
    Resume(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct JobLook {
    pub kind: String,
    pub label: String,
    pub muted: bool,
    pub stats: Option<String>,
    pub percent: Option<String>,
    pub first: Option<FirstButton>,
    pub cancel: bool,
}

// Works out the job card's words, stats, percent and buttons for a job and the job holding the queue.
pub fn job_look(job: &QueueJob, holder: Option<&Holder>) -> JobLook {
    let kind = job.base_kind_or_kind().to_string();
    let effective = with_kind(job, &kind);
    let queued = job.phase == "queued";
    let start_hint = match holder {
        None => t("home.startBar.startNow"),
        Some(holder) if holder.pauses => {
            tv("home.startBar.startNowPauses", &[("game", Arg::Text(holder.name.clone()))])
        }
        Some(_) => t("home.startBar.moveToFront"),
    };
    let label = match holder.filter(|_| job.parked) {
        Some(holder) => tv("home.startBar.waitingFor", &[("game", Arg::Text(holder.name.clone()))]),
        None => phase_label(&effective),
    };
    let mut stats = Vec::new();
    if is_job_downloading(&effective) && job.speed > 0.0 {
        let network = fmt_speed(job.network_speed);
        if !network.is_empty() {
            stats.push(network);
        }
        if job.eta_secs > 0.0 {
            stats.push(tv("home.startBar.timeLeft", &[("time", Arg::Text(fmt_eta(job.eta_secs)))]));
        }
    } else if !queued && job.total > 0.0 && !is_patching(job) {
        stats.push(format!("{} / {}", fmt_bytes(job.downloaded), fmt_bytes(job.total)));
    }
    let first = if queued {
        Some(FirstButton::StartNow(start_hint))
    } else if can_pause_job(&effective) {
        Some(if job.paused { FirstButton::Resume(t("common.resume")) } else { FirstButton::Pause(t("common.pause")) })
    } else {
        None
    };
    JobLook {
        percent: (!queued).then(|| format!("{}%", overall_percent(job, &kind).round())),
        muted: job.parked || queued,
        stats: (!stats.is_empty()).then(|| stats.join(" · ")),
        cancel: can_cancel_job(&effective),
        first,
        label,
        kind,
    }
}

// Returns the other game whose job runs now, and whether starting this one would pause it.
pub fn holder_of(jobs: &[QueueJob], game: GameId) -> Option<Holder> {
    let others: Vec<QueueJob> = jobs.iter().filter(|job| job.game_id != game.as_str()).cloned().collect();
    let current = current_job(&others)?;
    let pauses = start_now_pauses(Some(current), Some(current.base_kind_or_kind()));
    Some(Holder { name: game_meta(Some(&current.game_id)).name, pauses })
}

struct JobCard {
    game: GameId,
    job: QueueJob,
    icon: GameIcon,
    name: NodeId,
    badge: KindBadge,
    label: NodeId,
    dot: NodeId,
    stats: NodeId,
    percent: NodeId,
    buttons: NodeId,
    first: Option<(FirstButton, IconButton)>,
    cancel: Option<IconButton>,
    bars: StageBars,
    look: Option<JobLook>,
}

struct Rows {
    row: NodeId,
    title: NodeId,
    line: NodeId,
}

// Returns a centred row style with the given gap.
fn row_style(gap: f32) -> Style {
    Style { direction: Direction::Row, align: Align::Center, gap: (gap, 0.0), ..flow() }
}

// Builds the job card's main row with its title and status line rows.
fn job_rows(scene: &mut Scene, card: NodeId) -> Rows {
    let row = scene.add(card, Content::Group);
    scene.set_style(row, row_style(12.0));
    let middle = scene.add(row, Content::Group);
    let column = Style { direction: Direction::Column, grow: 1.0, ..flexible() };
    scene.set_style(middle, column);
    let title = scene.add(middle, Content::Group);
    scene.set_style(title, row_style(8.0));
    let line = scene.add(middle, Content::Group);
    let margin = Edges { top: Dim::Px(3.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(line, Style { margin, ..row_style(6.0) });
    Rows { row, title, line }
}

// Returns the progress bars' style with the given space above.
fn bars_style(top: f32) -> Style {
    let margin = Edges { top: Dim::Px(top), ..Edges::all(Dim::Px(0.0)) };
    Style { direction: Direction::Row, gap: (4.0, 0.0), margin, ..flow() }
}

// Builds the staged progress bars in the card with the space above them.
fn plant_morph_bars(cx: &mut Cx, card: NodeId, props: StageProps, top: f32) -> StageBars {
    let bars = StageBars::plant(cx, card, props);
    if let Some(scene) = cx.scene() {
        scene.set_style(bars.node, bars_style(top));
    }
    bars
}

impl JobCard {
    // Builds the job card with its icon, name, badge, status texts, buttons and bars.
    fn plant(cx: &mut Cx, card: NodeId, job: &QueueJob, game: GameId) -> JobCard {
        let source = icon_src_for(game, &cx.stores.customization.game_icons);
        let planted = cx.scene().map(|scene| {
            let rows = job_rows(scene, card);
            let icon = GameIcon::plant(scene, rows.row, source);
            scene.reorder(icon.node, 0);
            let name = text_node(scene, rows.title, flexible());
            let label = text_node(scene, rows.line, fixed());
            let dot = text_node(scene, rows.line, fixed());
            let stats = text_node(scene, rows.line, flexible());
            let percent = text_node(scene, rows.row, fixed());
            let buttons = scene.add(rows.row, Content::Group);
            scene.set_style(buttons, Style { shrink: 0.0, ..row_style(2.0) });
            (rows.title, icon, [name, label, dot, stats, percent, buttons])
        });
        let (title, icon, [name, label, dot, stats, percent, buttons]) = planted.unwrap_or_else(|| {
            let icon = GameIcon { node: card, image: card, pictured: None, failed: None };
            (card, icon, [card; 6])
        });
        let badge =
            KindBadge::plant(cx, title, BadgeProps { kind: job.base_kind_or_kind().to_string(), compact: true });
        let bars = plant_morph_bars(cx, card, staged_progress(job, job.base_kind_or_kind()), 13.0);
        let mut body = JobCard {
            game,
            job: job.clone(),
            icon,
            name,
            badge,
            label,
            dot,
            stats,
            percent,
            buttons,
            first: None,
            cancel: None,
            bars,
            look: None,
        };
        body.set(cx, job, game);
        body
    }

    // Refreshes the job card for the job, redrawing its texts and buttons only when they changed.
    fn set(&mut self, cx: &mut Cx, job: &QueueJob, game: GameId) {
        let holder = holder_of(&cx.stores.queue.jobs, game);
        let look = job_look(job, holder.as_ref());
        let source = icon_src_for(game, &cx.stores.customization.game_icons);
        self.job = job.clone();
        self.game = game;
        self.badge.set(cx, BadgeProps { kind: look.kind.clone(), compact: true });
        self.bars.set(cx, staged_progress(job, &look.kind));
        if let Some(scene) = cx.scene() {
            self.icon.set(scene, game, source);
            scene.set_content(self.name, Content::Text(name_look(game_name(game))));
        }
        if self.look.as_ref() == Some(&look) {
            return;
        }
        if let Some(scene) = cx.scene() {
            let tone = if look.muted { white(0.45) } else { super::ACCENT_A };
            scene.set_content(self.label, Content::Text(line_look(&look.label, 500, tone)));
            shown(scene, self.dot, look.stats.as_ref().map(|_| "·"), fixed(), morph_dot_look);
            shown(scene, self.stats, look.stats.as_deref(), flexible(), |text| stats_look(text, true));
            shown(scene, self.percent, look.percent.as_deref(), fixed(), percent_look);
        }
        self.dress_buttons(cx, &look);
        self.look = Some(look);
    }

    // Builds or updates the first button and cancel, rebuilding both when their set changes.
    fn dress_buttons(&mut self, cx: &mut Cx, look: &JobLook) {
        let same_shape = self.first.is_some() == look.first.is_some() && self.cancel.is_some() == look.cancel;
        if !same_shape {
            if let Some((_, button)) = self.first.take() {
                button.remove(cx);
            }
            if let Some(button) = self.cancel.take() {
                button.remove(cx);
            }
        }
        if let Some(wanted) = &look.first {
            let props = first_props(wanted);
            match self.first.as_mut() {
                Some((kept, button)) => {
                    button.set(cx, props);
                    press_lit(cx, button);
                    *kept = wanted.clone();
                }
                None => {
                    let button = IconButton::plant(cx, self.buttons, props);
                    press_lit(cx, &button);
                    self.first = Some((wanted.clone(), button));
                }
            }
        }
        if look.cancel && self.cancel.is_none() {
            let props = job_button(t("common.cancel"), X);
            self.cancel = Some(IconButton::plant(cx, self.buttons, props));
        } else if let Some(button) = self.cancel.as_mut() {
            button.set(cx, job_button(t("common.cancel"), X));
        }
    }

    // Handles icon fallback and the buttons, starting, pausing, resuming or cancelling the job.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Some(scene) = cx.scene() {
            if self.icon.event(scene, self.game, event) {
                return true;
            }
        }
        let mut took = self.bars.event(cx, event);
        let kind = self.job.base_kind_or_kind().to_string();
        let effective = with_kind(&self.job, &kind);
        if let Some((wanted, button)) = self.first.as_mut() {
            if button.event(cx, event).is_some() {
                match wanted {
                    FirstButton::StartNow(_) => prioritize_download(cx, &self.job.id),
                    FirstButton::Pause(_) => pause_job(cx, &effective),
                    FirstButton::Resume(_) => resume_job(cx, &effective),
                }
                took = true;
            }
        }
        if self.cancel.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            request_cancel_job(cx, &effective);
            took = true;
        }
        took
    }

    // Removes the job card's buttons, bars and badge.
    fn remove(self, cx: &mut Cx) {
        if let Some((_, button)) = self.first {
            button.remove(cx);
        }
        if let Some(button) = self.cancel {
            button.remove(cx);
        }
        self.bars.remove(cx);
        self.badge.remove(cx);
    }
}

// Returns the props for the start now, pause or resume button.
fn first_props(first: &FirstButton) -> IconButtonProps {
    match first {
        FirstButton::StartNow(hint) => job_button(hint.clone(), CHEVRONS_UP),
        FirstButton::Pause(hint) => job_button(hint.clone(), PAUSE),
        FirstButton::Resume(hint) => job_button(hint.clone(), PLAY),
    }
}

// Returns the game's display name.
fn game_name(id: GameId) -> &'static str {
    game(id).name
}

// ------------ The Shader Card ------------
// The same frame for the compile that runs before a launch: the percent while compiling, Play now (which skips the
// rest until the game closes), the step it is on with its count and time left, and the two-step bar.

#[derive(Clone, Debug, PartialEq)]
pub struct ShaderLook {
    pub percent: Option<String>,
    pub stage: String,
    pub stats: Option<String>,
}

// Works out the shader card's percent, step and count with time left for a compile.
pub fn shader_look(job: &ShaderJob) -> ShaderLook {
    let compiling = job.phase == ShaderPhase::Compiling;
    let percent = if job.total > 0.0 { (job.done / job.total * 100.0).min(100.0) } else { 0.0 };
    let mut stats = Vec::new();
    if compiling && job.total > 0.0 {
        let counts =
            [("done", Arg::Text(fmt_number(job.done, 0, 0))), ("total", Arg::Text(fmt_number(job.total, 0, 0)))];
        stats.push(tv("home.startBar.shaders.count", &counts));
        if job.eta > 0.0 {
            stats.push(tv("home.startBar.timeLeft", &[("time", Arg::Text(fmt_eta(job.eta)))]));
        }
    }
    let stage = match job.phase {
        ShaderPhase::Handing => tv("home.startBar.shaders.handing", &[("percent", Arg::Number(percent.round()))]),
        ShaderPhase::Finishing => t("home.startBar.shaders.finishing"),
        ShaderPhase::Compiling => t("home.startBar.shaders.compiling"),
        _ => t("home.startBar.shaders.checking"),
    };
    ShaderLook {
        percent: compiling.then(|| format!("{}%", percent.round())),
        stage,
        stats: (!stats.is_empty()).then(|| stats.join(" · ")),
    }
}

struct LaunchNow {
    hint: Hint,
    button: NodeId,
    ink: NodeId,
    hovered: bool,
}

const LAUNCH_INK: Ink = Ink { rest: white(0.8), hover: white(1.0) };

impl LaunchNow {
    // Builds the Play now button with its tip.
    fn plant(cx: &mut Cx, parent: NodeId) -> LaunchNow {
        let tip = HintProps { tip: Some(t("home.startBar.shaders.launchNowTip")), ..HintProps::default() };
        let mut hint = Hint::plant(cx, parent, tip);
        let Some(scene) = cx.scene() else {
            return LaunchNow { button: hint.node, ink: hint.node, hint, hovered: false };
        };
        scene.set_style(hint.node, Style { align: Align::Center, shrink: 0.0, ..flow() });
        let rest = plate(white(0.0), None, RADIUS_TILE);
        let button = scene.add(hint.node, Content::Box(rest));
        let padding = Edges { top: 0.0, right: 10.0, bottom: 0.0, left: 10.0 };
        let style = Style { size: (Dim::Auto, Dim::Px(28.0)), align: Align::Center, padding, ..flow() };
        scene.set_style(button, style);
        scene.set_input(button, pressable(Focus::Stop, false));
        let hover = Content::Box(plate(white(0.1), None, RADIUS_TILE));
        let press = Content::Box(plate(white(0.16), None, RADIUS_TILE));
        scene.set_states(button, States { hover: Some(hover), press: Some(press), press_scale: None, ms: HOVER_MS });
        let words = t("home.startBar.shaders.launchNow");
        scene.set_access(button, Access::new(Role::Button, &words));
        let ink = scene.add(button, Content::Group);
        scene.set_style(ink, row_style(6.0));
        scene.set_input(ink, Input { hit: Hit::None, ..Input::default() });
        let play = PathLook {
            shape: Shape::Icon(PLAY),
            view: (24.0, 24.0),
            stroke: Some((1.5, white(1.0))),
            fill: Some(Fill::Solid(white(1.0))),
            round: true,
            fixed_stroke: false,
        };
        let icon = scene.add(ink, Content::Path(play));
        scene.set_style(icon, Style { size: (Dim::Px(12.0), Dim::Px(12.0)), shrink: 0.0, ..flow() });
        let text = scene.add(ink, Content::Text(label(&words, super::sans(12.0, 500), white(1.0))));
        scene.set_style(text, Style { shrink: 0.0, ..flow() });
        scene.set(ink, Property::Opacity, LAUNCH_INK.opacity(false));
        hint.focus_with(button);
        LaunchNow { hint, button, ink, hovered: false }
    }

    // Lights the button on hover and returns a value when it is pressed, not when its tip took the click.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        let tipped = self.hint.event(cx, event);
        if let Event::Hover { node, on } = event {
            if *node == self.button {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    ink_to(scene, self.ink, LAUNCH_INK, self.hovered);
                }
            }
        }
        let clicked = matches!(event, Event::Click { node, .. } if *node == self.hint.node);
        if (activated(cx, self.button, event) || clicked) && !tipped {
            return Some(());
        }
        None
    }

    // Removes the chip together with its tooltip.
    fn remove(self, cx: &mut Cx) {
        self.hint.remove(cx);
    }
}

struct ShaderCard {
    game: GameId,
    icon: GameIcon,
    name: NodeId,
    badge: KindBadge,
    percent: NodeId,
    launch: LaunchNow,
    stage: NodeId,
    dot: NodeId,
    stats: NodeId,
    bars: StageBars,
    look: Option<ShaderLook>,
}

impl ShaderCard {
    // Builds the shader card with its icon, name, badge, percent, Play now, step line and bars.
    fn plant(cx: &mut Cx, card: NodeId, job: &ShaderJob, game: GameId) -> ShaderCard {
        let source = icon_src_for(game, &cx.stores.customization.game_icons);
        let planted = cx.scene().map(|scene| {
            let row = scene.add(card, Content::Group);
            scene.set_style(row, row_style(12.0));
            let icon = GameIcon::plant(scene, row, source);
            let title = scene.add(row, Content::Group);
            scene.set_style(title, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..row_style(8.0) });
            let name = text_node(scene, title, flexible());
            let percent = text_node(scene, row, fixed());
            let line = scene.add(card, Content::Group);
            let margin = Edges { top: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
            scene.set_style(line, Style { margin, ..row_style(6.0) });
            let stage = text_node(scene, line, fixed());
            let dot = text_node(scene, line, fixed());
            let stats = text_node(scene, line, fixed());
            (icon, [row, title, name, percent, stage, dot, stats])
        });
        let (icon, [row, title, name, percent, stage, dot, stats]) =
            planted.unwrap_or_else(|| (GameIcon { node: card, image: card, pictured: None, failed: None }, [card; 7]));
        let badge = KindBadge::plant(cx, title, BadgeProps { kind: "shaders".to_string(), compact: true });
        let launch = LaunchNow::plant(cx, row);
        let bars = plant_morph_bars(cx, card, shader_progress(job), 10.0);
        let mut body = ShaderCard { game, icon, name, badge, percent, launch, stage, dot, stats, bars, look: None };
        body.set(cx, job, game);
        body
    }

    // Refreshes the shader card for the compile, redrawing its texts only when they changed.
    fn set(&mut self, cx: &mut Cx, job: &ShaderJob, game: GameId) {
        let look = shader_look(job);
        let source = icon_src_for(game, &cx.stores.customization.game_icons);
        self.game = game;
        self.bars.set(cx, shader_progress(job));
        self.badge.set(cx, BadgeProps { kind: "shaders".to_string(), compact: true });
        let Some(scene) = cx.scene() else {
            return;
        };
        self.icon.set(scene, game, source);
        scene.set_content(self.name, Content::Text(name_look(game_name(game))));
        if self.look.as_ref() == Some(&look) {
            return;
        }
        scene.set_content(self.stage, Content::Text(line_look(&look.stage, 500, super::ACCENT_A)));
        shown(scene, self.dot, look.stats.as_ref().map(|_| "·"), fixed(), morph_dot_look);
        shown(scene, self.stats, look.stats.as_deref(), fixed(), |text| stats_look(text, false));
        shown(scene, self.percent, look.percent.as_deref(), fixed(), percent_look);
        self.look = Some(look);
    }

    // Handles icon fallback and Play now, which skips the rest of the compile until the game closes.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Some(scene) = cx.scene() {
            if self.icon.event(scene, self.game, event) {
                return true;
            }
        }
        let mut took = self.bars.event(cx, event);
        if self.launch.event(cx, event).is_some() {
            skip_shaders(cx, self.game.as_str(), |_, _, _| {});
            took = true;
        }
        took
    }

    // Removes the shader card's Play now button, bars and badge.
    fn remove(self, cx: &mut Cx) {
        self.launch.remove(cx);
        self.bars.remove(cx);
        self.badge.remove(cx);
    }
}

// ------------ Job Progress ------------
// The job progress pieces the Start bar and the Downloads page share: the staged progress bar, the shader compile
// bar and the kind badge.

const TRACK: f32 = 4.0;
const DOT: f32 = 6.0;
const WIDTH_MS: u32 = 300;
const TRACK_SHADOW: Shadow = Shadow { dx: 0.0, dy: 1.0, blur: 1.0, spread: 0.0, color: black(0.3), inset: true };

// ------------ Stages ------------
// A job's steps, each with its share of the bar, how full it is and whether it is done, running or to come.
// Earlier steps are full and later ones empty. The running one shows the percent, or why the job is idle.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Done,
    Current,
    Todo,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stage {
    pub id: &'static str,
    pub label: String,
    pub weight: f64,
    pub fill: f64,
    pub mark: Mark,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StageProps {
    pub stages: Vec<Stage>,
    pub idle: bool,
}

// Returns whether a step is done, running or to come, with its fill for the running percent.
fn marked(index: usize, active: isize, percent: f64) -> (Mark, f64) {
    let index = index as isize;
    if index < active {
        (Mark::Done, 100.0)
    } else if index > active {
        (Mark::Todo, 0.0)
    } else {
        (Mark::Current, percent)
    }
}

// Builds the bar's stages from the steps, giving the running one its own label.
fn staged(
    steps: Vec<(&'static str, String, f64)>,
    active: isize,
    percent: f64,
    idle: bool,
    current: impl Fn(&str) -> String,
) -> StageProps {
    let stages = steps
        .into_iter()
        .enumerate()
        .map(|(index, (id, name, weight))| {
            let (mark, fill) = marked(index, active, percent);
            let label = if mark == Mark::Current { current(&name) } else { name };
            Stage { id, label, weight, fill, mark }
        })
        .collect();
    StageProps { stages, idle }
}

// Returns a step's label with the rounded percent after it.
fn percent_label(stage: &str, percent: f64) -> String {
    let vars = [("stage", Arg::Text(stage.to_string())), ("percent", Arg::Number(percent.round()))];
    tv("downloads.stage.percent", &vars)
}

// Returns the staged bar for a queue job, naming a pause, network wait or game hold on the running step.
pub fn staged_progress(job: &QueueJob, kind: &str) -> StageProps {
    let stages = stages_for(kind);
    let percent = stage_percent(job);
    let idle = job.paused || job.waiting_network || job.held_for_game;
    let steps = stages.iter().map(|stage| (stage.id, stage_label(job, stage), stage.weight)).collect();
    staged(steps, stage_index_for(job, stages), percent, idle, |stage| {
        let named = |key: &str| tv(key, &[("stage", Arg::Text(stage.to_string()))]);
        if job.paused {
            named("downloads.stage.paused")
        } else if job.waiting_network {
            named("downloads.stage.waiting")
        } else if job.held_for_game {
            named("downloads.stage.held")
        } else {
            percent_label(stage, percent)
        }
    })
}

// Returns the two-step shader bar, checking then compiling, shown full while finishing.
pub fn shader_progress(job: &ShaderJob) -> StageProps {
    let finishing = matches!(job.phase, ShaderPhase::Finishing | ShaderPhase::Handing);
    let percent = match (finishing, job.total > 0.0) {
        (true, _) => 100.0,
        (false, true) => (job.done / job.total * 100.0).min(100.0),
        (false, false) => 0.0,
    };
    let steps = vec![
        ("checking", t("home.startBar.shaders.stepChecking"), 1.0),
        ("compiling", t("home.startBar.shaders.stepCompiling"), 4.0),
    ];
    let active = if job.phase == ShaderPhase::Compiling || finishing { 1 } else { 0 };
    staged(steps, active, percent, false, |stage| percent_label(stage, percent))
}

// ------------ Stage Bars ------------
// A row of segments, each as wide as its share and never narrower than its label, with a dot and label under it.
// Layout puts a fill at its new width at once, so its right edge is moved back and eased in. Never restyles node.

// Returns the dot under a step, solid for running, dim for done and an outline for to come.
fn dot_look(mark: Mark) -> BoxLook {
    match mark {
        Mark::Current => plate(white(1.0), None, DOT / 2.0),
        Mark::Done => plate(white(0.45), None, DOT / 2.0),
        Mark::Todo => plate(white(0.0), Some((white(0.25), false)), DOT / 2.0),
    }
}

// Returns a step label's colour for whether it is running, done or to come.
fn label_ink(mark: Mark) -> Color {
    match mark {
        Mark::Current => white(1.0),
        Mark::Done => white(0.45),
        Mark::Todo => white(0.28),
    }
}

// Returns where a growing fill's right edge starts so it looks like it grows from the old width.
fn reach(from: f64, to: f64, track: f32, moving: f32) -> f32 {
    ((from - to) / 100.0) as f32 * track + moving
}

// Tells whether a step gets the sheen, which runs only on a started step of a busy job.
fn sheened(stage: &Stage, idle: bool) -> bool {
    stage.mark == Mark::Current && !idle && stage.fill > 0.0
}

struct Segment {
    node: NodeId,
    track: NodeId,
    fill: NodeId,
    sheen: NodeId,
    dot: NodeId,
    label: NodeId,
    width: Option<f32>,
    shimmer: Option<Shimmer>,
    drawn: Option<Stage>,
}

pub struct StageBars {
    pub node: NodeId,
    segments: Vec<Segment>,
    props: StageProps,
}

impl StageBars {
    // Builds the row of stage segments, or an empty set when there is no scene.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, props: StageProps) -> StageBars {
        let Some(scene) = cx.scene() else {
            return StageBars { node: parent, segments: Vec::new(), props };
        };
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { direction: Direction::Row, gap: (TRACK, 0.0), ..flow() });
        let mut bars = StageBars { node, segments: Vec::new(), props: StageProps::default() };
        bars.set(cx, props);
        bars
    }

    // Shows new stages, rebuilding the segments only when the steps change and moving the sheen along.
    pub fn set(&mut self, cx: &mut Cx<'_>, props: StageProps) {
        if props == self.props {
            return;
        }
        let now = cx.now;
        let ids = |list: &StageProps| list.stages.iter().map(|stage| stage.id).collect::<Vec<_>>();
        if ids(&props) != ids(&self.props) {
            for segment in std::mem::take(&mut self.segments) {
                if let Some(shimmer) = segment.shimmer {
                    shimmer.remove(cx);
                }
                if let Some(scene) = cx.scene() {
                    scene.remove(segment.node);
                }
            }
            if let Some(scene) = cx.scene() {
                self.segments = props.stages.iter().map(|_| plant_segment(scene, self.node)).collect();
            }
        }
        for (segment, stage) in self.segments.iter_mut().zip(&props.stages) {
            let wanted = sheened(stage, props.idle);
            match (wanted, segment.shimmer.take()) {
                (true, None) => segment.shimmer = Some(Shimmer::plant(cx, segment.sheen)),
                (true, kept) => segment.shimmer = kept,
                (false, Some(shimmer)) => shimmer.remove(cx),
                (false, None) => {}
            }
            if let Some(scene) = cx.scene() {
                dress_segment(scene, segment, stage, props.idle, now);
            }
        }
        self.props = props;
    }

    // Records each track's width and passes frames to the sheen, telling whether either took the event.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        for segment in &mut self.segments {
            if let Event::Sized { node, rect } = event {
                if *node == segment.track {
                    segment.width = Some(rect.w);
                    return true;
                }
            }
            if segment.shimmer.as_mut().is_some_and(|shimmer| shimmer.event(cx, event)) {
                return true;
            }
        }
        false
    }

    // Removes the segments' sheens and the row.
    pub fn remove(self, cx: &mut Cx<'_>) {
        for segment in self.segments {
            if let Some(shimmer) = segment.shimmer {
                shimmer.remove(cx);
            }
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// Builds one segment's track, fill, sheen layer, dot and label.
fn plant_segment(scene: &mut Scene, parent: NodeId) -> Segment {
    let node = scene.add(parent, Content::Group);
    let track = scene.add(node, Content::Box(track_look()));
    let fill = scene.add(track, plain_box());
    let sheen = scene.add(fill, Content::Group);
    let row = scene.add(node, Content::Group);
    let dot = scene.add(row, plain_box());
    let label = scene.add(row, plain_text());
    scene.set_style(track, Style { size: (Dim::Auto, Dim::Px(TRACK)), ..flow() });
    scene.watch_size(track, true);
    scene.set_input(fill, Input { hit: Hit::None, ..Input::default() });
    let filled = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
    scene.set_style(sheen, filled);
    scene.set_clip(sheen, Clip::Rounded(pill(TRACK)));
    scene.set_input(sheen, Input { hit: Hit::None, ..Input::default() });
    let margin = Edges { top: Dim::Px(9.0), ..Edges::all(Dim::Px(0.0)) };
    let padding = Edges { right: 10.0, ..Edges::all(0.0) };
    scene.set_style(row, Style { align: Align::Center, gap: (6.0, 0.0), margin, padding, ..flow() });
    scene.set_style(dot, Style { size: (Dim::Px(DOT), Dim::Px(DOT)), shrink: 0.0, ..flow() });
    scene.set_style(label, Style { shrink: 0.0, ..flow() });
    Segment { node, track, fill, sheen, dot, label, width: None, shimmer: None, drawn: None }
}

// Returns the dark rounded track the fill runs in.
fn track_look() -> BoxLook {
    BoxLook { fill: Fill::Solid(black(0.38)), radius: pill(TRACK), shadows: vec![TRACK_SHADOW], border: None }
}

// Draws a segment's share, fill, dot and label, easing the fill from its old width over 300 ms.
fn dress_segment(scene: &mut Scene, segment: &mut Segment, stage: &Stage, idle: bool, now: Instant) {
    let column = Style { direction: Direction::Column, grow: stage.weight as f32, basis: Dim::Pct(0.0), ..flow() };
    scene.set_style(segment.node, column);
    let tone = if idle { white(0.35) } else { white(1.0) };
    scene.set_content(segment.fill, Content::Box(plate(tone, None, TRACK / 2.0)));
    let inset = Edges { top: Dim::Px(0.0), right: Dim::Auto, bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
    let size = (Dim::Pct(stage.fill.clamp(0.0, 100.0) as f32), Dim::Auto);
    scene.set_style(segment.fill, Style { position: Position::Absolute, inset, size, ..Style::default() });
    let from = segment.drawn.as_ref().map(|drawn| drawn.fill);
    match (from, segment.width) {
        (Some(from), Some(track)) if from != stage.fill => {
            let moving = scene.value(segment.fill, Property::EdgeRight, now);
            scene.set(segment.fill, Property::EdgeRight, reach(from, stage.fill, track, moving));
            scene.animate(segment.fill, &[(Property::EdgeRight, 0.0)], css_curve(LINEAR, WIDTH_MS));
        }
        (None, _) => scene.set(segment.fill, Property::EdgeRight, 0.0),
        _ => {}
    }
    scene.set_content(segment.dot, Content::Box(dot_look(stage.mark)));
    let mut text = label(&stage.label, super::sans(11.5, 400), label_ink(stage.mark));
    text.tabular = true;
    scene.set_content(segment.label, Content::Text(text));
    segment.drawn = Some(stage.clone());
}

// ------------ Kind Badge ------------
// The small label on a download saying what the job is: Install, Update, Repair, Clean up, Move, Remove or Shaders.
// The overlay's compact one is a little smaller.

// Returns the text key for a job kind's badge, with Install for any kind it does not know.
pub fn kind_label_key(kind: &str) -> &'static str {
    match kind {
        "update" => "ui.kindBadge.update",
        "predownload" => "ui.kindBadge.predownload",
        "repair" => "ui.kindBadge.repair",
        "cleanup" => "ui.kindBadge.cleanup",
        "move" => "ui.kindBadge.move",
        "uninstall" => "ui.kindBadge.remove",
        "shaders" => "ui.kindBadge.shaders",
        _ => "ui.kindBadge.install",
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BadgeProps {
    pub kind: String,
    pub compact: bool,
}

pub struct KindBadge {
    pub node: NodeId,
    text: NodeId,
    props: Option<BadgeProps>,
}

impl KindBadge {
    // Builds the kind badge, or an empty one when there is no scene.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, props: BadgeProps) -> KindBadge {
        let Some(scene) = cx.scene() else {
            return KindBadge { node: parent, text: parent, props: None };
        };
        let node = scene.add(parent, plain_box());
        let text = scene.add(node, plain_text());
        scene.set_style(text, flow());
        let mut badge = KindBadge { node, text, props: None };
        badge.dress(scene, props);
        badge
    }

    // Shows the badge for new props, doing nothing when they are unchanged.
    pub fn set(&mut self, cx: &mut Cx<'_>, props: BadgeProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Removes the number box from the scene.
    pub fn remove(self, cx: &mut Cx<'_>) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the badge's capsule and uppercase words, smaller when compact.
    fn dress(&mut self, scene: &mut Scene, props: BadgeProps) {
        let (radius, padding, size) =
            if props.compact { (RADIUS_TINY, pad(6.0, 2.0), 9.0) } else { (RADIUS_SMALL, pad(7.0, 3.0), 10.0) };
        scene.set_content(self.node, Content::Box(plate(white(0.1), None, radius)));
        scene.set_style(self.node, Style { align: Align::Center, padding, shrink: 0.0, ..flow() });
        let mut text = label(&t(kind_label_key(&props.kind)), super::sans(size, 600), white(0.75));
        (text.upper, text.tracking_em) = (true, 0.08);
        scene.set_content(self.text, Content::Text(text));
        self.props = Some(props);
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::views::ipc::{NewsGuidance, NewsList};

    use super::*;

    // ------------ Home Tests ------------
    // Which socials the tray shows, how tall it is (it is centred on its own height), and what the page reads.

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

    // ------------ News Panel Tests ------------
    // Feed dates with and without a year, their ranks, and the feed's merge of notices and news.

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn entry(content: &str, time: &str, url: &str) -> NewsEntry {
        NewsEntry { content: content.into(), time: time.into(), jump_url: url.into() }
    }

    #[test]
    fn a_date_without_a_year_is_this_years_unless_it_is_more_than_two_days_ahead() {
        let today = day(2026, 1, 3);
        assert_eq!(parse_news_date("12-30", today), Some((2025, 12, 30)));
        assert_eq!(parse_news_date("01-05", today), Some((2026, 1, 5)));
        assert_eq!(parse_news_date("1/6", today), Some((2025, 1, 6)));
        assert_eq!(parse_news_date(" 2024.02.29 ", today), Some((2024, 2, 29)));
        assert_eq!(parse_news_date("13-01", today), None);
        assert_eq!(parse_news_date("02-32", today), None);
        assert_eq!(parse_news_date("26-01-01", today), None);
        assert_eq!(parse_news_date("soon", today), None);
        assert_eq!(parse_news_date("", today), None);
    }

    #[test]
    fn days_past_a_months_end_roll_over_and_ranks_order_dates() {
        assert_eq!(rolled(2026, 2, 30), Some(day(2026, 3, 2)));
        let today = day(2026, 6, 1);
        assert_eq!(date_rank("2026-05-31", today), 20260531);
        assert_eq!(date_rank("05-31", today), 20260531);
        assert_eq!(date_rank("whenever", today), -1);
        assert!(date_rank("06-01", today) > date_rank("2026-05-31", today));
        assert_eq!(fmt_news_date("whenever", today), "whenever");
        assert!(!fmt_news_date("05-31", today).is_empty());
    }

    #[test]
    fn notices_and_news_merge_without_repeats_newest_first() {
        let notice = entry("Maintenance", "05-30", "https://a");
        let both = entry("Patch notes", "05-31", "https://b");
        let data = NewsData {
            guidance: Some(NewsGuidance {
                notice: Some(NewsList { contents: vec![notice.clone(), both.clone()] }),
                news: Some(NewsList {
                    contents: vec![both.clone(), entry("Event", "06-01", ""), entry("Undated", "", "")],
                }),
            }),
            slideshow: Vec::new(),
        };
        let items = feed_items(&data, day(2026, 6, 1));
        let names: Vec<&str> = items.iter().map(|item| item.content.as_str()).collect();
        assert_eq!(names, ["Event", "Patch notes", "Maintenance", "Undated"]);
        assert!(feed_items(&NewsData::default(), day(2026, 6, 1)).is_empty());
    }

    #[test]
    fn same_dated_items_keep_their_order() {
        let data = NewsData {
            guidance: Some(NewsGuidance {
                notice: Some(NewsList { contents: vec![entry("A", "05-30", "1"), entry("B", "05-30", "2")] }),
                news: None,
            }),
            slideshow: Vec::new(),
        };
        let names: Vec<String> = feed_items(&data, day(2026, 6, 1)).into_iter().map(|item| item.content).collect();
        assert_eq!(names, ["A", "B"]);
    }

    // ------------ Job Progress Tests ------------
    // Which steps are full, running or still to come, the running step's label for each idle reason, the shader bar's
    // two steps, where a growing fill's right edge starts, and the badge's words.

    fn job(kind: &str, phase: &str, percent: f64) -> QueueJob {
        QueueJob { kind: kind.to_string(), phase: phase.to_string(), percent, total: 1024.0, ..QueueJob::default() }
    }

    fn marks(props: &StageProps) -> Vec<(Mark, f64)> {
        props.stages.iter().map(|stage| (stage.mark, stage.fill)).collect()
    }

    #[test]
    fn steps_before_the_running_one_are_full_and_after_it_empty() {
        let props = staged_progress(&job("install", "downloading", 42.0), "install");
        assert_eq!(marks(&props), [(Mark::Done, 100.0), (Mark::Current, 42.0), (Mark::Todo, 0.0)]);
        assert_eq!(props.stages.iter().map(|stage| stage.weight).collect::<Vec<_>>(), [18.0, 58.0, 24.0]);
        assert!(!props.idle);
        let queued = staged_progress(&job("install", "queued", 0.0), "install");
        assert!(queued.stages.iter().all(|stage| stage.mark == Mark::Todo));
        let done = staged_progress(&job("repair", "done", 100.0), "repair");
        assert!(done.stages.iter().all(|stage| stage.mark == Mark::Done && stage.fill == 100.0));
    }

    #[test]
    fn the_running_step_says_why_it_is_idle_or_how_far_it_is() {
        let stage = |change: fn(&mut QueueJob)| {
            let mut queued = job("update", "downloading", 41.6);
            change(&mut queued);
            let props = staged_progress(&queued, "update");
            (props.idle, props.stages[1].label.clone())
        };
        let download = t("common.download");
        let named = |key: &str| tv(key, &[("stage", Arg::Text(download.clone()))]);
        assert_eq!(stage(|_| {}), (false, percent_label(&download, 42.0)));
        assert_eq!(stage(|j| j.paused = true), (true, named("downloads.stage.paused")));
        assert_eq!(stage(|j| j.waiting_network = true), (true, named("downloads.stage.waiting")));
        assert_eq!(stage(|j| j.held_for_game = true), (true, named("downloads.stage.held")));
        let props = staged_progress(&job("update", "downloading", 10.0), "update");
        assert_eq!(props.stages[0].label, t("stages.check"));
        assert_eq!(percent_label("Download", 41.6), "Download · 42%");
    }

    #[test]
    fn the_shader_bar_checks_then_compiles_and_shows_full_while_finishing() {
        let shader =
            |phase: ShaderPhase, done: f64, total: f64| ShaderJob { phase, done, total, ..ShaderJob::default() };
        let checking = shader_progress(&shader(ShaderPhase::Scanning, 3.0, 10.0));
        assert_eq!(marks(&checking), [(Mark::Current, 30.0), (Mark::Todo, 0.0)]);
        assert_eq!(checking.stages.iter().map(|stage| stage.weight).collect::<Vec<_>>(), [1.0, 4.0]);
        let compiling = shader_progress(&shader(ShaderPhase::Compiling, 25.0, 20.0));
        assert_eq!(marks(&compiling), [(Mark::Done, 100.0), (Mark::Current, 100.0)]);
        let empty = shader_progress(&shader(ShaderPhase::Compiling, 4.0, 0.0));
        assert_eq!(empty.stages[1].fill, 0.0);
        for phase in [ShaderPhase::Finishing, ShaderPhase::Handing] {
            let finishing = shader_progress(&shader(phase, 1.0, 10.0));
            assert_eq!(marks(&finishing), [(Mark::Done, 100.0), (Mark::Current, 100.0)]);
        }
        let label = &compiling.stages[1].label;
        assert_eq!(*label, percent_label(&t("home.startBar.shaders.stepCompiling"), 100.0));
    }

    #[test]
    fn the_sheen_runs_only_on_a_started_running_step_of_a_busy_job() {
        let stage = |mark: Mark, fill: f64| Stage { id: "x", label: String::new(), weight: 1.0, fill, mark };
        assert!(sheened(&stage(Mark::Current, 5.0), false));
        assert!(!sheened(&stage(Mark::Current, 5.0), true));
        assert!(!sheened(&stage(Mark::Current, 0.0), false));
        assert!(!sheened(&stage(Mark::Done, 100.0), false));
        assert_eq!((label_ink(Mark::Done), label_ink(Mark::Todo)), (white(0.45), white(0.28)));
        assert_eq!(dot_look(Mark::Todo).border.map(|line| line.color), Some(white(0.25)));
    }

    #[test]
    fn a_growing_fill_starts_its_right_edge_where_the_old_fill_ended() {
        assert_eq!(reach(10.0, 60.0, 400.0, 0.0), -200.0);
        assert_eq!(reach(60.0, 10.0, 400.0, 0.0), 200.0);
        assert_eq!(reach(30.0, 60.0, 400.0, -40.0), -160.0);
    }

    #[test]
    fn the_badge_names_each_kind_and_falls_back_to_install() {
        assert_eq!(kind_label_key("download"), "ui.kindBadge.install");
        assert_eq!(kind_label_key("uninstall"), "ui.kindBadge.remove");
        assert_eq!(kind_label_key("shaders"), "ui.kindBadge.shaders");
        assert_eq!(kind_label_key("anything"), "ui.kindBadge.install");
        assert_eq!(t(kind_label_key("cleanup")), "Clean up");
    }
}

#[cfg(test)]
mod bottom_right_actions_tests {
    use super::*;

    // ------------ Bottom Right Actions Tests ------------
    // The menus' width breakpoint, the tools' labels and icons, and which quick actions are open for each game state.

    #[test]
    fn the_menus_widen_at_1000_px() {
        assert_eq!(menu_width(999.0), 200.0);
        assert_eq!(menu_width(1000.0), 236.0);
        assert_eq!(scroll_style(700.0).max.1, Dim::Px(576.0));
    }

    #[test]
    fn a_tool_loses_the_games_name_and_official_becomes_the_site() {
        let official = "Official Site";
        assert_eq!(tool_label("Wuthering Waves Map", "Wuthering Waves", "WuWa", official), "Map");
        assert_eq!(tool_label("wuwa: Tier list", "Wuthering Waves", "WuWa", official), "Tier list");
        assert_eq!(tool_label("WuWa — Tracker", "Wuthering Waves", "WuWa", official), "Tracker");
        assert_eq!(tool_label("Wuthering Waves Official", "Wuthering Waves", "WuWa", official), official);
        assert_eq!(tool_label("WuWa", "Wuthering Waves", "WuWa", official), "WuWa");
        assert_eq!(tool_label("  Prydwen  ", "Wuthering Waves", "WuWa", official), "Prydwen");
    }

    #[test]
    fn a_tool_icon_follows_the_words_in_its_name() {
        assert_eq!(tool_icon("Official Homepage"), GLOBE);
        assert_eq!(tool_icon("Patch Blog"), NEWSPAPER);
        assert_eq!(tool_icon("Convene Tracker"), LINE_CHART);
        assert_eq!(tool_icon("Interactive Map"), MAP);
        assert_eq!(tool_icon("Tier List"), HAMMER);
        assert_eq!(tool_icon("Fandom Wiki"), BOOK_OPEN);
        assert_eq!(tool_icon("Community Hub"), SHARE_2);
        assert_eq!(tool_icon("Prydwen"), EXTERNAL_LINK);
    }

    fn actions(change: impl FnOnce(&mut GameActions)) -> GameActions {
        let mut actions = GameActions {
            id: GameId::Wuwa,
            game: game(GameId::Wuwa),
            managed: true,
            installed: false,
            partial: false,
            running: false,
            job_active: false,
            steam: None,
            steam_copy: false,
            uninstall_blocker: None,
        };
        change(&mut actions);
        actions
    }

    #[test]
    fn a_missing_game_can_only_be_located_or_have_its_screenshots_opened() {
        let items = quick_items(&actions(|_| {}));
        let open: Vec<QuickKind> = items.iter().filter(|item| !item.disabled).map(|item| item.kind).collect();
        assert_eq!(open, [QuickKind::Screenshots, QuickKind::Locate]);
        assert!(items.last().is_some_and(|item| item.label == t("home.quickSettings.uninstallGame")));
        let partial = quick_items(&actions(|actions| actions.partial = true));
        assert!(partial
            .last()
            .is_some_and(|item| !item.disabled && item.label == t("home.quickSettings.discardDownload")));
    }

    #[test]
    fn a_running_job_blocks_repairs_moving_and_uninstalling_with_its_reason() {
        let busy = actions(|actions| {
            (actions.installed, actions.job_active) = (true, true);
            actions.uninstall_blocker = Some(job_active_blocker());
        });
        let items = quick_items(&busy);
        let find = |kind| items.iter().find(|item| item.kind == kind).cloned();
        assert!(
            find(QuickKind::FullRepair).is_some_and(|item| item.disabled && item.hint == Some(job_active_blocker()))
        );
        assert!(find(QuickKind::Move).is_some_and(|item| item.disabled));
        assert!(find(QuickKind::Uninstall).is_some_and(|item| item.disabled && item.hint.is_some()));
        assert!(find(QuickKind::CheckUpdates).is_some_and(|item| !item.disabled));
    }

    #[test]
    fn a_regional_entry_offers_the_same_actions_as_its_main_game() {
        let kinds = |id: GameId| -> Vec<QuickKind> {
            let shown = actions(|actions| (actions.id, actions.game) = (id, game(id)));
            quick_items(&shown).into_iter().map(|item| item.kind).collect()
        };
        assert_eq!(kinds(GameId::Hi3Jp), kinds(GameId::Hi3));
        assert_eq!(kinds(GameId::Hi3).len(), 9);
    }
}

#[cfg(test)]
mod start_bar_tests {
    use chrono::{Local, TimeZone};

    use super::*;

    // ------------ Start Bar Tests ------------
    // The button's state for each game situation, the update tip, the lift, and the last-played wording.

    fn pending() -> PendingInstall {
        PendingInstall { path: "D:/Games".into(), version_type: "default".into() }
    }

    #[test]
    fn the_button_installs_resumes_updates_or_launches() {
        assert_eq!(button_state(&Facts::default()), (ButtonState::Install, Press::Install));
        let unfinished = Facts { pending: Some(pending()), ..Facts::default() };
        assert_eq!(button_state(&unfinished), (ButtonState::Resume, Press::ResumeInstall(pending())));
        let installed = Facts { installed: true, ..Facts::default() };
        assert_eq!(button_state(&installed), (ButtonState::Launch, Press::Launch));
        let update = Facts { update: true, switch_to: Some(ResourceQuality::Hd), ..installed.clone() };
        assert_eq!(button_state(&update), (ButtonState::Update, Press::Enqueue));
        let switching = Facts { switch_to: Some(ResourceQuality::Uhd), ..installed.clone() };
        assert_eq!(button_state(&switching), (ButtonState::Resume, Press::Enqueue));
    }

    #[test]
    fn a_launch_under_way_or_a_running_game_has_no_action() {
        let installed = Facts { installed: true, ..Facts::default() };
        let starting = Facts { starting: true, ..installed.clone() };
        assert_eq!(button_state(&starting), (ButtonState::Starting, Press::Nothing));
        let steam = Facts { steam_wait: true, ..starting.clone() };
        assert_eq!(button_state(&steam), (ButtonState::SteamWait, Press::Nothing));
        let running = Facts { running: true, ..steam };
        assert_eq!(button_state(&running), (ButtonState::Running, Press::Nothing));
        assert!(ButtonState::SteamWait.busy() && !ButtonState::Running.busy());
        assert_eq!(ButtonState::SteamWait.label(), t("home.startBar.buttons.waitingForSteam"));
    }

    #[test]
    fn the_update_tip_names_plain_versions_only() {
        let versions = |current: Option<&str>, latest: Option<&str>| GameUpdateVersions {
            current_version: current.map(str::to_string),
            latest_version: latest.map(str::to_string),
            predownload: None,
        };
        assert_eq!(update_version_hint(Some(&versions(None, Some("1.3")))).as_deref(), Some("Update to 1.3"));
        let from = update_version_hint(Some(&versions(Some(" 1.2 "), Some("1.3.0"))));
        assert_eq!(from.as_deref(), Some("Update from 1.2 to 1.3.0"));
        assert_eq!(update_version_hint(Some(&versions(Some("1.3"), Some("1.3")))), None);
        assert_eq!(update_version_hint(Some(&versions(Some("beta"), Some("1.3")))), None);
        assert_eq!(update_version_hint(Some(&versions(None, Some("1")))), None);
        assert_eq!(update_version_hint(Some(&versions(None, Some("1.a")))), None);
        assert_eq!(update_version_hint(None), None);
        assert!(plain_version("10.20.3") && !plain_version("1..2") && !plain_version(""));
    }

    #[test]
    fn a_done_pre_download_stays_beside_launch_with_its_version() {
        let offer = PreDownload { version: "2.5.0".to_string(), bytes: Some(1024.0), done: false };
        let facts = Facts { installed: true, predownload: Some(offer.clone()), ..Facts::default() };
        assert_eq!(chip_offer(ButtonState::Launch, &facts), Some(&offer));
        assert_eq!(chip_face(&offer).1, "home.startBar.predownload");
        let done = PreDownload { done: true, ..offer };
        let facts = Facts { predownload: Some(done.clone()), ..facts };
        assert_eq!(chip_offer(ButtonState::Launch, &facts), Some(&done), "a finished one still shows");
        assert_eq!(chip_offer(ButtonState::Running, &facts), None);
        let (shape, key, value) = chip_face(&done);
        assert_eq!((shape, key, value.as_str()), (CHECK_CIRCLE_2, "home.startBar.predownloadDone", "2.5.0"));
        let tip = chip_tip(&done).tip.unwrap_or_default();
        assert_eq!(tip, "2.5.0 is on disk and installs quickly on its release day");
    }

    #[test]
    fn the_button_rises_under_the_pointer_and_sinks_while_held() {
        assert_eq!(lift_of(true, false, false, false), Lift::Rest);
        assert_eq!(lift_of(true, true, false, false), Lift::Raised);
        assert_eq!(lift_of(true, true, true, false), Lift::Pressed);
        assert_eq!(lift_of(true, false, false, true), Lift::Raised);
        assert_eq!(lift_of(false, true, true, true), Lift::Rest);
        assert_eq!([button_look(Lift::Raised).shadows, under_look().shadows].concat(), START_RAISED.to_vec());
        assert_eq!(button_look(Lift::Pressed).shadows, vec![START_PRESSED]);
        assert!(button_look(Lift::Rest).shadows.is_empty());
        assert_eq!(button_look(Lift::Rest).radius, Corners::all(12.0));
    }

    #[test]
    fn last_played_counts_minutes_then_hours_then_days() {
        let now = Local.with_ymd_and_hms(2026, 3, 10, 18, 0, 0).single().map_or(0.0, |at| at.timestamp_millis() as f64);
        let ago = |minutes: f64| Some(now - minutes * 60000.0);
        assert_eq!(fmt_last_played(None, now), t("format.never"));
        assert_eq!(fmt_last_played(ago(0.5), now), t("format.justNowCapital"));
        assert_eq!(fmt_last_played(ago(5.0), now), tv("format.minutesAgo", &[("n", Arg::Number(5.0))]));
        assert_eq!(fmt_last_played(ago(180.0), now), tv("format.hoursAgo", &[("n", Arg::Number(3.0))]));
        assert_eq!(fmt_last_played(ago(20.0 * 60.0), now), t("home.playtimeTracker.yesterday"));
        assert!(!fmt_last_played(ago(4.0 * 24.0 * 60.0), now).is_empty());
    }

    #[test]
    fn last_played_reads_stamps_with_and_without_a_zone() {
        assert_eq!(last_played_ms(Some("1970-01-01T00:00:01Z")), Some(1000.0));
        assert_eq!(last_played_ms(Some("1970-01-01T00:00:01.500+00:00")), Some(1500.0));
        assert!(last_played_ms(Some("2026-03-10T08:00:00")).is_some());
        assert_eq!(last_played_ms(Some("")), None);
        assert_eq!(last_played_ms(Some("yesterday")), None);
        assert_eq!(last_played_ms(None), None);
    }

    #[test]
    fn a_bar_grows_with_its_day_and_an_empty_day_has_none() {
        assert_eq!(bar_height(0.0, 120.0), 0.0);
        assert_eq!(bar_height(120.0, 120.0), BAR_AREA);
        assert_eq!(bar_height(1.0, 600.0), BAR_MIN);
        assert_eq!(bar_height(60.0, 120.0), (BAR_AREA / 2.0).round());
    }
}

#[cfg(test)]
mod start_morph_tests {
    use crate::views::ipc::ShaderPhase;

    use super::{shader_look, *};

    // ------------ Start Morph Tests ------------
    // The slack, the slot's height and the card's clip over the grow, and what each card says about its job.

    fn job(kind: &str, phase: &str) -> QueueJob {
        QueueJob {
            id: "j1".into(),
            game_id: "wuwa".into(),
            kind: kind.into(),
            phase: phase.into(),
            ..QueueJob::default()
        }
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn the_slack_opens_only_over_the_last_fifth() {
        assert_eq!(slack(0.0), 0.0);
        assert_eq!(slack(0.8), 0.0);
        assert!(near(slack(0.9), 24.0));
        assert!(near(slack(1.0), 48.0));
        assert_eq!(slack(1.1), 48.0);
    }

    #[test]
    fn the_slot_is_the_buttons_height_at_rest_and_the_cards_once_grown() {
        assert_eq!(slot_height(120.0, 0.0), 46.0);
        assert_eq!(slot_height(120.0, 1.0), 120.0);
        assert!(near(slot_height(120.0, 0.5), 83.0));
        assert_eq!(slot_height(120.0, 1.05), 120.0);
        assert_eq!(slot_height(DEFAULT_CARD_H, 0.0), BUTTON_H);
    }

    #[test]
    fn the_clip_starts_as_the_button_and_ends_past_the_card() {
        let start = card_clip(414.0, 120.0, 0.0);
        assert_eq!(start, Rect { x: 0.0, y: 74.0, w: 200.0, h: 46.0 });
        let end = card_clip(414.0, 120.0, 1.0);
        assert!(near(end.x, -48.0) && near(end.y, -48.0) && near(end.w, 510.0) && near(end.h, 216.0), "{end:?}");
        let half = card_clip(414.0, 120.0, 0.5);
        assert_eq!((half.x, half.y, half.w, half.h), (0.0, 37.0, 307.0, 83.0));
        assert_eq!(morphed(414.0, 120.0, 0.0), Clip::Morph { from: (start, 12.0), to: (start, 12.0) });
    }

    #[test]
    fn a_downloading_job_shows_speed_time_left_and_pause() {
        let mut downloading = job("install", "downloading");
        (downloading.speed, downloading.network_speed, downloading.eta_secs) = (5e6, 5e6, 90.0);
        let look = job_look(&downloading, None);
        assert_eq!(look.first, Some(FirstButton::Pause(t("common.pause"))));
        assert!(look.cancel && !look.muted && look.percent.is_some());
        let stats = look.stats.unwrap_or_default();
        assert!(stats.contains(" · ") && stats.ends_with("left"), "{stats}");
    }

    #[test]
    fn a_queued_job_is_muted_has_no_percent_and_offers_start_now() {
        let look = job_look(&job("update", "queued"), None);
        assert_eq!(look.first, Some(FirstButton::StartNow(t("home.startBar.startNow"))));
        assert!(look.muted && look.percent.is_none() && look.stats.is_none());
        let holder = Holder { name: "Zenless Zone Zero".into(), pauses: true };
        let look = job_look(&job("update", "queued"), Some(&holder));
        assert_eq!(look.first, Some(FirstButton::StartNow("Start now, pauses Zenless Zone Zero".into())));
        let moving = Holder { pauses: false, ..holder.clone() };
        let look = job_look(&job("update", "queued"), Some(&moving));
        assert_eq!(look.first, Some(FirstButton::StartNow(t("home.startBar.moveToFront"))));
        let mut parked = job("update", "downloading");
        parked.parked = true;
        assert_eq!(job_look(&parked, Some(&holder)).label, "Waiting for Zenless Zone Zero");
    }

    #[test]
    fn a_job_that_is_not_downloading_counts_its_bytes() {
        let mut paused = job("update", "downloading");
        (paused.paused, paused.downloaded, paused.total) = (true, 1e9, 4e9);
        let look = job_look(&paused, None);
        assert_eq!(look.first, Some(FirstButton::Resume(t("common.resume"))));
        assert_eq!(look.stats, Some(format!("{} / {}", fmt_bytes(1e9), fmt_bytes(4e9))));
        let moving = job("move", "moving");
        assert!(!job_look(&moving, None).cancel && job_look(&moving, None).first.is_none());
    }

    #[test]
    fn the_holder_is_another_games_running_job() {
        let mut other = job("install", "downloading");
        other.game_id = "zzz".into();
        let jobs = vec![job("install", "queued"), other];
        let holder = holder_of(&jobs, GameId::Wuwa);
        assert_eq!(holder, Some(Holder { name: game(GameId::Zzz).name.to_string(), pauses: true }));
        assert_eq!(holder_of(&jobs[..1], GameId::Wuwa), None);
    }

    #[test]
    fn the_shader_card_says_which_step_it_is_on() {
        let shader = |phase, done, total| ShaderJob { phase, done, total, eta: 30.0, ..ShaderJob::default() };
        let compiling = shader_look(&shader(ShaderPhase::Compiling, 25.0, 100.0));
        assert_eq!(compiling.percent.as_deref(), Some("25%"));
        assert_eq!(compiling.stage, t("home.startBar.shaders.compiling"));
        assert!(compiling.stats.is_some_and(|stats| stats.starts_with("25 / 100 · ")));
        let checking = shader_look(&shader(ShaderPhase::Scanning, 0.0, 0.0));
        assert_eq!((checking.percent, checking.stats), (None, None));
        assert_eq!(checking.stage, t("home.startBar.shaders.checking"));
        let handing = shader_look(&shader(ShaderPhase::Handing, 50.0, 100.0));
        assert!(handing.stage.ends_with("· 50%"), "{}", handing.stage);
        assert_eq!(shader_look(&shader(ShaderPhase::Finishing, 1.0, 1.0)).stage, t("home.startBar.shaders.finishing"));
    }
}
