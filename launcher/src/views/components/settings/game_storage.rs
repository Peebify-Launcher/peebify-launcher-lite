// ------------ Game Storage ------------
// The Storage section on the Games settings tab: how much disk the selected game, its mods, its shaders and its
// captures use, and the files in its folder that Peebify didn't install.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role};
use peebify_ui::look::{Align, BoxLook, Clip, Content, Corners, Dim, Direction, Edges, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::text::LineHeight;
use peebify_ui::Color;

use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps};
use crate::views::components::ui::panels::{BoxProps, GroupBox, GroupLabel, LabelProps};
use crate::views::components::ui::{activated, flow, ink_to, label, lit, plain_box, plain_text, plant_icon, plate};
use crate::views::components::ui::{pressable, Icon, Ink};
use crate::views::data::games::{game, GameId};
use crate::views::data::settings::SettingsCategory;
use crate::views::lib::download::is_active_job;
use crate::views::lib::format::fmt_bytes;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{FOLDER_SEARCH, HARD_DRIVE, IMAGES, PACKAGE, REFRESH_CW, ZAP};
use crate::views::lib::ipc_games::{
    get_game_storage, open_game_folder, open_screenshot_folder, GameStorage as Storage,
};
use crate::views::lib::motion::EASE_STANDARD;
use crate::views::store::session_ui_store::{set_settings_cat, show_shaders_game};
use crate::views::store::ui_store::{set_active_game, set_view, View};
use crate::views::store::{Changed, Stores};
use crate::views::theme::{self, white, RADIUS_TILE};

const MODS_TONE: Color = Color { r: 0xc0, g: 0x84, b: 0xfc, a: 1.0 };
const SHADERS_TONE: Color = Color { r: 0x38, g: 0xbd, b: 0xf8, a: 1.0 };
const MEDIA_TONE: Color = Color { r: 0xff, g: 0xa7, b: 0x26, a: 1.0 };
const OTHER_TONE: Color = Color { r: 148, g: 163, b: 184, a: 0.55 };
const FREE_TONE: Color = white(0.07);
const RESCAN_INK: Ink = Ink { rest: white(0.6), hover: white(1.0) };
const BAR: f32 = 8.0;

// ------------ Measuring ------------
// A scan walks the whole install, so one game is measured at a time and the result kept for the session.
// Settings measures every installed game in the background on opening, and a finished scan marks the games bit.

type Next = Box<dyn FnOnce(&mut Cx<'_>)>;

#[derive(Default)]
struct Scans {
    cache: HashMap<GameId, Storage>,
    inflight: HashSet<GameId>,
    waiting: HashMap<GameId, Vec<Next>>,
}

// Measures a game's storage unless a scan is already running, then runs whatever waited on it.
fn scan(cx: &mut Cx<'_>, id: GameId, next: Option<Next>) {
    let scans = cx.ui.slot::<Scans>();
    if let Some(next) = next {
        scans.waiting.entry(id).or_default().push(next);
    }
    if !scans.inflight.insert(id) {
        return;
    }
    cx.stores.changed.insert(Changed::GAMES);
    get_game_storage(cx, id, move |cx, _, storage| {
        let scans = cx.ui.slot::<Scans>();
        scans.inflight.remove(&id);
        if let Some(storage) = storage {
            scans.cache.insert(id, storage);
        }
        let waiting = scans.waiting.remove(&id).unwrap_or_default();
        cx.stores.changed.insert(Changed::GAMES);
        for next in waiting {
            next(cx);
        }
    });
}

// Tells whether a download or other job is running for the game.
fn job_running(stores: &Stores, id: GameId) -> bool {
    stores.queue.jobs.iter().any(|job| job.game_id == id.as_str() && is_active_job(job))
}

// Tells whether a game needs measuring: installed, not yet measured and no job running.
fn needs_scan(cached: bool, job: bool, installed: bool) -> bool {
    !cached && !job && installed
}

// Measures the listed games one after another in the background, skipping those that need no scan.
pub fn preload(cx: &mut Cx<'_>, ids: &[GameId]) {
    let mut rest = ids.to_vec();
    while !rest.is_empty() {
        let id = rest.remove(0);
        let cached = cx.ui.slot::<Scans>().cache.contains_key(&id);
        if needs_scan(cached, job_running(cx.stores, id), cx.stores.games.installed.contains(&id)) {
            scan(cx, id, Some(Box::new(move |cx: &mut Cx<'_>| preload(cx, &rest))));
            return;
        }
    }
}

// ------------ The Numbers ------------
// Game files take the game's playtime color; the rest come from the same palette. The bar spans the drive when its
// size is known (the game's parts, then what else uses the drive, then free space), else the game's parts alone.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Game,
    Mods,
    Shaders,
    Media,
}

const PARTS: [Part; 4] = [Part::Game, Part::Mods, Part::Shaders, Part::Media];

// Returns the name a storage part goes by in the rows and legend.
fn part_label(part: Part) -> String {
    t(match part {
        Part::Game => "settings.storage.gameFiles",
        Part::Mods => "settings.storage.mods",
        Part::Shaders => "settings.storage.shaders",
        Part::Media => "settings.storage.media",
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Totals {
    game: f64,
    mods: f64,
    shaders: f64,
    media: f64,
    total: f64,
    used: f64,
    used_width: f64,
    disk_known: bool,
}

impl Totals {
    // Adds up the game's parts and works out how much of the drive the bar's used part covers.
    fn of(shown: Option<&Storage>) -> Totals {
        let Some(shown) = shown else {
            return Totals::default();
        };
        let mods = shown.mods.as_ref().map_or(0.0, |mods| mods.bytes);
        let shaders = shown.shaders.as_ref().map_or(0.0, |shaders| shaders.bytes + shaders.cache_bytes);
        let (game, media) = (shown.game_bytes, shown.media.bytes);
        let total = game + mods + shaders + media;
        let (drive, free) = (shown.total.unwrap_or(0.0), shown.free.unwrap_or(0.0));
        let disk_known = shown.total.is_some() && shown.free.is_some() && drive > 0.0;
        let used = if disk_known { total.max(drive - free) } else { total };
        let used_width = match (used > 0.0, disk_known) {
            (false, _) => 0.0,
            (true, true) => used / drive * 100.0,
            (true, false) => 100.0,
        };
        Totals { game, mods, shaders, media, total, used, used_width, disk_known }
    }

    // Returns the bytes one part takes.
    fn bytes(&self, part: Part) -> f64 {
        match part {
            Part::Game => self.game,
            Part::Mods => self.mods,
            Part::Shaders => self.shaders,
            Part::Media => self.media,
        }
    }

    // Returns one part's share of the used part in percent, or zero when nothing is used.
    fn share(&self, part: Part) -> f64 {
        if self.used > 0.0 {
            self.bytes(part) / self.used * 100.0
        } else {
            0.0
        }
    }
}

// Returns the translated line for the key with its count filled in.
fn counted(key: &str, count: f64) -> String {
    tv(key, &[("count", Arg::Number(count))])
}

// Returns the game name argument the translated strings take.
fn named(name: &str) -> [(&'static str, Arg); 1] {
    [("game", Arg::Text(name.to_string()))]
}

// Returns how many screenshots and clips the game has, or a blank line before the scan.
fn media_text(shown: Option<&Storage>) -> String {
    let Some(media) = shown.map(|shown| &shown.media) else {
        return " ".to_string();
    };
    if media.screenshots + media.clips == 0.0 {
        return t("settings.storage.noMedia");
    }
    let shots = (media.screenshots > 0.0).then(|| counted("settings.storage.screenshots", media.screenshots));
    let clips = (media.clips > 0.0).then(|| counted("settings.storage.clips", media.clips));
    [shots, clips].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

// Returns how many mods are installed or that mods are unsupported, blank before the scan.
fn mods_text(shown: Option<&Storage>, name: &str) -> String {
    match shown.map(|shown| shown.mods.as_ref()) {
        None => " ".to_string(),
        Some(None) => tv("settings.storage.modsUnsupported", &named(name)),
        Some(Some(mods)) if mods.installed == 0.0 => t("settings.storage.noMods"),
        Some(Some(mods)) => counted("settings.storage.modCount", mods.installed),
    }
}

// Returns how the shader bytes split into saved and compiled, or a blank line without shaders.
fn shaders_text(shown: Option<&Storage>, totals: &Totals) -> String {
    let Some(shaders) = shown.and_then(|shown| shown.shaders.as_ref()) else {
        return " ".to_string();
    };
    if totals.shaders == 0.0 {
        return t("settings.storage.noShaders");
    }
    let key = if shaders.windows_bytes > 0.0 {
        "settings.storage.shadersPartsWindows"
    } else {
        "settings.storage.shadersParts"
    };
    let parts =
        [("saved", Arg::Text(fmt_bytes(shaders.bytes))), ("compiled", Arg::Text(fmt_bytes(shaders.cache_bytes)))];
    tv(key, &parts)
}

// Returns how many files Peebify did not install and their bytes, or nothing when there are none.
fn unknown_files(shown: Option<&Storage>) -> Option<(f64, f64)> {
    let shown = shown?;
    shown.unknown_files.filter(|files| *files > 0.0).map(|files| (files, shown.unknown_bytes.unwrap_or(0.0)))
}

// Returns the row look for the files Peebify did not install, with their count, size and Open.
fn unknown_look((files, bytes): (f64, f64)) -> RowLook {
    let vars = [("count", Arg::Number(files)), ("size", Arg::Text(fmt_bytes(bytes)))];
    RowLook {
        title: t("settings.storage.unknown"),
        description: t("settings.storage.unknownText"),
        mono: false,
        size: Some(tv("settings.storage.unknownSize", &vars)),
        button: open_label(),
    }
}

// Returns the bar's spoken breakdown of every part and the free space, unknown when the drive is.
fn breakdown(totals: &Totals, free: f64) -> String {
    let free = if totals.disk_known { fmt_bytes(free) } else { "?".to_string() };
    let vars = [
        ("game", Arg::Text(fmt_bytes(totals.game))),
        ("mods", Arg::Text(fmt_bytes(totals.mods))),
        ("shaders", Arg::Text(fmt_bytes(totals.shaders))),
        ("media", Arg::Text(fmt_bytes(totals.media))),
        ("free", Arg::Text(free)),
    ];
    tv("settings.storage.breakdown", &vars)
}

// ------------ Rows ------------
// One line of the box: an icon tile, a title over a one-line description (the path in the monospaced face), and on
// the right the size and a button.

#[derive(Clone, Debug, PartialEq)]
struct RowLook {
    title: String,
    description: String,
    mono: bool,
    size: Option<String>,
    button: Option<ButtonProps>,
}

struct Row {
    node: NodeId,
    title: NodeId,
    description: NodeId,
    size: Option<(NodeId, NodeId)>,
    right: NodeId,
    button: Option<ActionButton>,
    look: Option<RowLook>,
}

impl Row {
    // Adds a storage row with its icon tile, title, description and an empty right side.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, icon: &'static [&'static str]) -> Option<Row> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Group);
        let padding = Edges { top: 14.0, right: 20.0, bottom: 14.0, left: 20.0 };
        let line = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() };
        scene.set_style(node, line);
        let left = scene.add(node, Content::Group);
        let min = (Dim::Px(0.0), Dim::Auto);
        scene.set_style(left, Style { align: Align::Center, gap: (12.0, 0.0), min, ..flow() });
        let tile = scene.add(left, Content::Box(plate(white(0.05), None, RADIUS_TILE)));
        let side = (Dim::Px(36.0), Dim::Px(36.0));
        let middle = Align::Center;
        scene.set_style(tile, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
        plant_icon(scene, tile, Icon { shape: icon, size: 16.0, spin: false }, white(0.7));
        let column = scene.add(left, Content::Group);
        scene.set_style(column, Style { direction: Direction::Column, min, ..flow() });
        let title = scene.add(column, plain_text());
        scene.set_style(title, flow());
        let description = scene.add(column, plain_text());
        let margin = Edges { top: Dim::Px(2.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(description, Style { margin, min, ..flow() });
        let right = scene.add(node, Content::Group);
        scene.set_style(right, Style { align: Align::Center, gap: (14.0, 0.0), shrink: 0.0, ..flow() });
        Some(Row { node, title, description, size: None, right, button: None, look: None })
    }

    // Shows the row's texts, size and button, doing nothing when the look is unchanged.
    fn set(&mut self, cx: &mut Cx<'_>, look: RowLook) {
        if self.look.as_ref() == Some(&look) {
            return;
        }
        match (&look.button, self.button.as_mut()) {
            (Some(props), Some(button)) => button.set(cx, props.clone()),
            (Some(props), None) => self.button = Some(ActionButton::plant(cx, self.right, props.clone())),
            (None, _) => {
                if let Some(button) = self.button.take() {
                    button.remove(cx);
                }
            }
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.title, Content::Text(label(&look.title, theme::sans(14.0, 500), white(1.0))));
        let font = if look.mono { theme::tailwind_mono(11.5, 400) } else { theme::sans(12.5, 400) };
        let mut line = label(&look.description, font, white(0.55));
        (line.line_height, line.trim) = (theme::LEADING_SNUG, Trim::Ellipsis);
        scene.set_content(self.description, Content::Text(line));
        match (&look.size, self.size) {
            (Some(size), at) => {
                let (node, words) = at.unwrap_or_else(|| {
                    let node = scene.insert(self.right, 0, Content::Group);
                    let min = (Dim::Px(64.0), Dim::Auto);
                    scene.set_style(node, Style { min, justify: Align::End, shrink: 0.0, ..flow() });
                    let words = scene.add(node, plain_text());
                    scene.set_style(words, flow());
                    (node, words)
                });
                let mut text = label(size, theme::sans(13.0, 500), white(1.0));
                text.tabular = true;
                scene.set_content(words, Content::Text(text));
                self.size = Some((node, words));
            }
            (None, Some((node, _))) => {
                scene.remove(node);
                self.size = None;
            }
            (None, None) => {}
        }
        self.look = Some(look);
    }

    // Tells whether the row's button was pressed.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        self.button.as_mut().is_some_and(|button| button.event(cx, event).is_some())
    }

    // Removes the number box from the scene.
    fn remove(self, cx: &mut Cx<'_>) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// Returns the Open button for a row.
fn open_label() -> Option<ButtonProps> {
    Some(ButtonProps { label: t("common.open"), ..ButtonProps::default() })
}

// Returns the Manage button for a row, enabled or not.
fn manage(disabled: bool) -> Option<ButtonProps> {
    Some(ButtonProps { label: t("settings.storage.manage"), disabled, ..ButtonProps::default() })
}

// ------------ The Bar ------------
// The used part (game pieces with 2 px gaps, at least 4 px each, then the rest of the drive) over the free track.
// A change after the first glides every width, least width and gap over 300 ms, one step per frame.

const GLIDE_MS: f32 = 300.0;

type Sizes = [f32; 13];

// Returns how far through the bar's glide the given moment is, from zero to one and beyond.
fn glided(since: Instant, now: Instant) -> f32 {
    now.saturating_duration_since(since).as_secs_f32() * 1000.0 / GLIDE_MS
}

// Returns the bar's used width and each piece's width, least width and gap for the totals.
fn sizes_of(totals: &Totals) -> Sizes {
    let mut sizes = [0.0; 13];
    sizes[0] = totals.used_width as f32;
    for (at, part) in PARTS.into_iter().enumerate() {
        let shown = totals.bytes(part) > 0.0;
        sizes[1 + at] = totals.share(part) as f32;
        (sizes[5 + at], sizes[9 + at]) = if shown { (4.0, 2.0) } else { (0.0, 0.0) };
    }
    sizes
}

struct Bar {
    track: NodeId,
    used: NodeId,
    pieces: [NodeId; 4],
    other: NodeId,
    legend: NodeId,
    keys: Vec<NodeId>,
    drawn: Option<(Vec<(Color, String, bool)>, Vec<f64>, Color, bool, String)>,
    from: Sizes,
    to: Sizes,
    since: Option<Instant>,
}

impl Bar {
    // Returns the bar's sizes at the given moment of its glide, or its target when not gliding.
    fn at(&self, now: Instant) -> Sizes {
        let Some(since) = self.since else {
            return self.to;
        };
        let eased = EASE_STANDARD.y(glided(since, now));
        std::array::from_fn(|at| self.from[at] + (self.to[at] - self.from[at]) * eased)
    }

    // Applies the used width and each piece's width, least width and gap to the bar.
    fn lay(&self, scene: &mut Scene, sizes: &Sizes) {
        let full = Dim::Pct(100.0);
        scene.set_style(self.used, Style { size: (Dim::Pct(sizes[0]), full), shrink: 0.0, ..flow() });
        for (at, piece) in self.pieces.iter().enumerate() {
            let margin = Edges { right: Dim::Px(sizes[9 + at]), ..Edges::all(Dim::Px(0.0)) };
            let min = (Dim::Px(sizes[5 + at]), Dim::Auto);
            let size = (Dim::Pct(sizes[1 + at]), full);
            scene.set_style(*piece, Style { size, min, margin, shrink: 0.0, ..flow() });
        }
    }

    // Sets the bar's new sizes, at once the first time or with reduced motion, else gliding to them.
    fn glide(&mut self, scene: &mut Scene, sizes: Sizes, now: Instant) {
        if self.drawn.is_none() || peebify_ui::motion::reduced() {
            (self.from, self.to, self.since) = (sizes, sizes, None);
            self.lay(scene, &sizes);
        } else if sizes != self.to {
            (self.from, self.to, self.since) = (self.at(now), sizes, Some(now));
        }
    }

    // Lays the bar out for this frame and tells whether its glide is still running.
    fn step(&mut self, scene: Option<&mut Scene>, now: Instant) -> bool {
        if self.since.is_none_or(|since| glided(since, now) >= 1.0) {
            self.since = None;
        }
        let sizes = self.at(now);
        if let Some(scene) = scene {
            self.lay(scene, &sizes);
        }
        self.since.is_some()
    }

    // Adds the empty bar track, its pieces and the legend row under it.
    fn plant(scene: &mut Scene, parent: NodeId) -> Bar {
        let round = Corners::all(BAR / 2.0);
        let track = scene.add(parent, Content::Box(BoxLook { radius: round, ..plate(FREE_TONE, None, 0.0) }));
        let margin = Edges { top: Dim::Px(14.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(track, Style { size: (Dim::Auto, Dim::Px(BAR)), margin, ..flow() });
        scene.set_clip(track, Clip::Rounded(round));
        let used = scene.add(track, Content::Group);
        scene.set_clip(used, Clip::Rounded(round));
        let pieces = PARTS.map(|_| scene.add(used, plain_box()));
        let other = scene.add(used, Content::Box(BoxLook { radius: round, ..plate(OTHER_TONE, None, 0.0) }));
        let legend = scene.add(parent, Content::Group);
        let margin = Edges { top: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(legend, Style { wrap: true, gap: (18.0, 6.0), margin, ..flow() });
        let flat = [0.0; 13];
        Bar { track, used, pieces, other, legend, keys: Vec::new(), drawn: None, from: flat, to: flat, since: None }
    }

    // Colors the bar's pieces, glides it to the new totals and rebuilds the legend when its keys change.
    fn dress(
        &mut self,
        scene: &mut Scene,
        (tones, totals): ([Color; 4], &Totals),
        keys: Vec<(Color, String, bool)>,
        name: String,
        now: Instant,
    ) {
        let widths: Vec<f64> = PARTS.iter().map(|part| totals.share(*part)).collect();
        let drawn = (keys.clone(), widths.clone(), tones[0], totals.disk_known, name.clone());
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        scene.set_access(self.track, Access::new(Role::Image, &name));
        let round = Corners::all(BAR / 2.0);
        for (piece, tone) in self.pieces.iter().zip(tones) {
            scene.set_content(*piece, Content::Box(BoxLook { radius: round, ..plate(tone, None, 0.0) }));
        }
        self.glide(scene, sizes_of(totals), now);
        let other = if totals.disk_known {
            Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() }
        } else {
            Style { size: (Dim::Px(0.0), Dim::Auto), shrink: 0.0, ..flow() }
        };
        scene.set_style(self.other, other);
        if self.drawn.as_ref().map(|drawn| &drawn.0) != Some(&keys) {
            for key in self.keys.drain(..) {
                scene.remove(key);
            }
            for (tone, text, ringed) in &keys {
                self.keys.push(legend_key(scene, self.legend, *tone, text, *ringed));
            }
        }
        self.drawn = Some(drawn);
    }
}

// Adds a legend key with its small colored square, ringed for free space, and its label.
fn legend_key(scene: &mut Scene, parent: NodeId, tone: Color, text: &str, ringed: bool) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { align: Align::Center, gap: (6.0, 0.0), ..flow() });
    let ring = ringed.then_some((white(0.2), false));
    let square = scene.add(node, Content::Box(plate(tone, ring, 2.0)));
    scene.set_style(square, Style { size: (Dim::Px(8.0), Dim::Px(8.0)), shrink: 0.0, ..flow() });
    let words = scene.add(node, Content::Text(label(text, theme::sans(11.5, 400), white(0.6))));
    scene.set_style(words, flow());
    node
}

// ------------ The Rescan Button ------------
// A link-like button beside the heading whose arrows spin while a scan runs; it rests while one runs or a job does.

struct Rescan {
    node: NodeId,
    ink: NodeId,
    icon: NodeId,
    text: NodeId,
    drawn: Option<(bool, bool, String)>,
    hovered: bool,
}

impl Rescan {
    // Adds the empty rescan button beside the heading.
    fn plant(scene: &mut Scene, parent: NodeId) -> Rescan {
        let node = scene.add(parent, plain_box());
        let margin = Edges { top: Dim::Px(-4.0), bottom: Dim::Px(-4.0), ..Edges::all(Dim::Px(0.0)) };
        let padding = Edges { top: 4.0, right: 8.0, bottom: 4.0, left: 8.0 };
        scene.set_style(node, Style { margin, padding, shrink: 0.0, ..flow() });
        let ink = scene.add(node, Content::Group);
        scene.set_style(ink, Style { align: Align::Center, gap: (6.0, 0.0), ..flow() });
        scene.set_input(ink, Input { hit: Hit::None, ..Input::default() });
        let icon = scene.add(ink, Content::Group);
        let text = scene.add(ink, plain_text());
        scene.set_style(text, flow());
        Rescan { node, ink, icon, text, drawn: None, hovered: false }
    }

    // Draws the rescan button, spinning its arrows while scanning and resting while disabled.
    fn dress(&mut self, scene: &mut Scene, scanning: bool, disabled: bool) {
        let words = t("settings.storage.rescan");
        let drawn = (scanning, disabled, words.clone());
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        if self.drawn.as_ref().map(|drawn| drawn.0) != Some(scanning) {
            scene.remove(self.icon);
            let icon = Icon { shape: REFRESH_CW, size: 13.0, spin: scanning && !peebify_ui::motion::reduced() };
            self.icon = plant_icon(scene, self.ink, icon, white(1.0));
            scene.reorder(self.icon, 0);
        }
        scene.set_content(self.text, Content::Text(label(&words, theme::sans(12.0, 500), white(1.0))));
        let rest = plate(white(0.0), None, RADIUS_TILE);
        let hover = if disabled { rest.clone() } else { plate(white(0.06), None, RADIUS_TILE) };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, hover, None));
        let input = pressable(Focus::Stop, disabled);
        scene.set_input(self.node, Input { cursor: if disabled { Cursor::Default } else { Cursor::Pointer }, ..input });
        scene.set_access(self.node, Access::new(Role::Button, &words));
        self.drawn = Some(drawn);
        self.shade(scene);
    }

    // Brightens the rescan button while hovered unless it is disabled.
    fn shade(&self, scene: &mut Scene) {
        let disabled = self.drawn.as_ref().is_some_and(|drawn| drawn.1);
        ink_to(scene, self.ink, RESCAN_INK, self.hovered && !disabled);
    }
}

// ------------ Section ------------

struct Shown {
    header: NodeId,
    rescan: Rescan,
    group: GroupBox,
    total: NodeId,
    used_by: NodeId,
    free: Option<NodeId>,
    head_row: NodeId,
    bar: Bar,
    files: Row,
    unknown: Option<Row>,
    mods: Row,
    shaders: Option<Row>,
    media: Row,
}

struct Empty {
    heading: GroupLabel,
    group: GroupBox,
    row: Row,
}

enum Body {
    Shown(Box<Shown>),
    Empty(Empty),
    None,
}

pub struct GameStorage {
    pub node: NodeId,
    body: Body,
    tick: u32,
    asked: Option<(GameId, bool, bool, u32)>,
}

// Returns the game picked in Settings.
fn game_of(cx: &Cx<'_>) -> GameId {
    cx.stores.session.settings_game
}

impl GameStorage {
    // Tells the page which store changes the storage section follows.
    pub fn reads() -> Changed {
        Changed::SESSION | Changed::GAMES | Changed::QUEUE | Changed::CUSTOMIZATION | Changed::LANGUAGE
    }

    // Adds the storage section and fills it for the picked game.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameStorage {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, ..flow() });
                node
            }
            None => parent,
        };
        let mut storage = GameStorage { node, body: Body::None, tick: 0, asked: None };
        storage.update(cx, Changed::NONE);
        storage
    }

    // Scans the picked game when needed and shows its storage, or a nothing installed row.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        let id = game_of(cx);
        let installed = cx.stores.games.installed.contains(&id);
        let job = job_running(cx.stores, id);
        let asked = (id, installed, job, self.tick);
        if self.asked != Some(asked) {
            self.asked = Some(asked);
            if installed && !job {
                scan(cx, id, None);
            }
        }
        match (&self.body, installed) {
            (Body::Shown(_), true) | (Body::Empty(_), false) => {}
            _ => {
                self.clear(cx);
                self.body = if installed { self.plant_shown(cx) } else { self.plant_empty(cx) };
            }
        }
        let name = game(id).name;
        let scans = cx.ui.slot::<Scans>();
        let (shown, scanning) = (scans.cache.get(&id).cloned(), scans.inflight.contains(&id) && !job);
        let tone = cx.stores.customization.game_color(id.as_str());
        match &mut self.body {
            Body::Shown(body) => body.dress(cx, name, shown.as_ref(), scanning, job, tone),
            Body::Empty(body) => {
                body.heading.set(cx, LabelProps { label: t("settings.storage.title"), ..LabelProps::default() });
                let description = tv("settings.storage.nothingText", &named(name));
                let look = RowLook {
                    title: t("settings.storage.nothingTitle"),
                    description,
                    mono: false,
                    size: None,
                    button: None,
                };
                body.row.set(cx, look);
            }
            Body::None => {}
        }
    }

    // Steps the bar's glide each frame and handles rescan and each row's button.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let Body::Shown(body) = &mut self.body else {
            return false;
        };
        if let Event::Frame(now) = event {
            if body.bar.since.is_some() && !body.bar.step(cx.scene(), *now) {
                cx.frames(false);
            }
            return false;
        }
        let id = game_of(cx);
        if let Event::Hover { node, on } = event {
            if *node == body.rescan.node {
                body.rescan.hovered = *on;
                if let Some(scene) = cx.scene() {
                    body.rescan.shade(scene);
                }
            }
        }
        let rescan_off = body.rescan.drawn.as_ref().is_none_or(|drawn| drawn.1);
        if !rescan_off && activated(cx, body.rescan.node, event) {
            self.tick = self.tick.wrapping_add(1);
            self.update(cx, Changed::NONE);
            return true;
        }
        if body.files.event(cx, event) || body.unknown.as_mut().is_some_and(|row| row.event(cx, event)) {
            open_game_folder(cx, id);
            return true;
        }
        if body.mods.event(cx, event) {
            if cx.stores.ui.active_game != id {
                set_active_game(cx, id);
            }
            set_view(cx, View::Mods);
            return true;
        }
        if body.shaders.as_mut().is_some_and(|row| row.event(cx, event)) {
            show_shaders_game(cx.stores, id.as_str());
            set_settings_cat(cx.stores, SettingsCategory::Shaders);
            return true;
        }
        if body.media.event(cx, event) {
            open_screenshot_folder(cx, id);
            return true;
        }
        false
    }

    // Removes the section and everything in it.
    pub fn remove(mut self, cx: &mut Cx<'_>) {
        self.clear(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Removes the shown or empty body, stopping frames if the bar was gliding.
    fn clear(&mut self, cx: &mut Cx<'_>) {
        match std::mem::replace(&mut self.body, Body::None) {
            Body::Shown(body) => {
                let header = body.header;
                if body.bar.since.is_some() {
                    cx.frames(false);
                }
                body.group.remove(cx);
                if let Some(scene) = cx.scene() {
                    scene.remove(header);
                }
            }
            Body::Empty(body) => {
                body.heading.remove(cx);
                body.group.remove(cx);
            }
            Body::None => {}
        }
    }

    // Builds the heading, box and single row shown while the game is not installed.
    fn plant_empty(&mut self, cx: &mut Cx<'_>) -> Body {
        let heading = GroupLabel::plant(cx, self.node, LabelProps::default());
        let group = GroupBox::plant(cx, self.node, BoxProps::default());
        match Row::plant(cx, group.node, HARD_DRIVE) {
            Some(row) => Body::Empty(Empty { heading, group, row }),
            None => Body::None,
        }
    }

    // Builds the heading with rescan, the total and bar, and the game files, mods and media rows.
    fn plant_shown(&mut self, cx: &mut Cx<'_>) -> Body {
        let Some(scene) = cx.scene() else {
            return Body::None;
        };
        let header = scene.add(self.node, Content::Group);
        let margin = Edges { bottom: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
        let padding = Edges { left: 4.0, right: 4.0, ..Edges::all(0.0) };
        let head = Style { align: Align::Center, justify: Align::Between, gap: (12.0, 0.0), margin, padding, ..flow() };
        scene.set_style(header, head);
        let mut title = label(&t("settings.storage.title"), theme::sans(12.0, 600), white(0.55));
        (title.upper, title.tracking_em) = (true, 0.07);
        let heading = scene.add(header, Content::Text(title));
        scene.set_style(heading, flow());
        scene.set_access(heading, Access::new(Role::Heading(3), &t("settings.storage.title")));
        let rescan = Rescan::plant(scene, header);
        let group = GroupBox::plant(cx, self.node, BoxProps::default());
        let Some(scene) = cx.scene() else {
            return Body::None;
        };
        let summary = scene.add(group.node, Content::Group);
        let padding = Edges { top: 18.0, right: 20.0, bottom: 16.0, left: 20.0 };
        scene.set_style(summary, Style { direction: Direction::Column, padding, ..flow() });
        let head_row = scene.add(summary, Content::Group);
        let wrap = Style { wrap: true, align: Align::End, justify: Align::Between, gap: (24.0, 8.0), ..flow() };
        scene.set_style(head_row, wrap);
        let left = scene.add(head_row, Content::Group);
        scene.set_style(left, Style { direction: Direction::Column, ..flow() });
        let total = scene.add(left, plain_text());
        scene.set_style(total, flow());
        let used_by = scene.add(left, plain_text());
        let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(used_by, Style { margin, ..flow() });
        let bar = Bar::plant(scene, summary);
        let rows = [HARD_DRIVE, PACKAGE].map(|icon| Row::plant(cx, group.node, icon));
        let media = Row::plant(cx, group.node, IMAGES);
        let ([Some(files), Some(mods)], Some(media)) = (rows, media) else {
            return Body::None;
        };
        let shown = Shown {
            header,
            rescan,
            group,
            total,
            used_by,
            free: None,
            head_row,
            bar,
            files,
            unknown: None,
            mods,
            shaders: None,
            media,
        };
        Body::Shown(Box::new(shown))
    }
}

impl Shown {
    // Fills the section from the scan: rows, total, used by line, free space, bar and legend.
    fn dress(&mut self, cx: &mut Cx<'_>, name: &str, shown: Option<&Storage>, scanning: bool, job: bool, tone: Color) {
        let totals = Totals::of(shown);
        let unknown = unknown_files(shown);
        match (unknown, self.unknown.is_some()) {
            (Some(_), false) => {
                self.unknown = Row::plant(cx, self.group.node, FOLDER_SEARCH);
                if let (Some(row), Some(scene)) = (self.unknown.as_ref(), cx.scene()) {
                    scene.reorder(row.node, 2);
                }
            }
            (None, true) => {
                if let Some(row) = self.unknown.take() {
                    row.remove(cx);
                }
            }
            _ => {}
        }
        let has_shaders = shown.is_some_and(|shown| shown.shaders.is_some());
        match (has_shaders, self.shaders.is_some()) {
            (true, false) => {
                self.shaders = Row::plant(cx, self.group.node, ZAP);
                if let (Some(row), Some(scene)) = (self.shaders.as_ref(), cx.scene()) {
                    scene.reorder(row.node, 3 + usize::from(self.unknown.is_some()));
                }
            }
            (false, true) => {
                if let Some(row) = self.shaders.take() {
                    row.remove(cx);
                }
            }
            _ => {}
        }
        let gap = " ".to_string();
        let path = shown.map(|shown| shown.game_path.clone()).filter(|path| !path.is_empty()).unwrap_or(gap);
        let size = |bytes: f64| shown.map(|_| fmt_bytes(bytes));
        self.files.set(
            cx,
            RowLook {
                title: part_label(Part::Game),
                description: path,
                mono: true,
                size: Some(size(totals.game).unwrap_or_default()),
                button: open_label(),
            },
        );
        if let (Some(row), Some(unknown)) = (self.unknown.as_mut(), unknown) {
            row.set(cx, unknown_look(unknown));
        }
        let mods_size = shown.and_then(|shown| shown.mods.as_ref()).map(|_| fmt_bytes(totals.mods));
        let mods_look = RowLook {
            title: part_label(Part::Mods),
            description: mods_text(shown, name),
            mono: false,
            size: Some(mods_size.unwrap_or_default()),
            button: manage(!shown.is_some_and(|shown| shown.mods.is_some())),
        };
        self.mods.set(cx, mods_look);
        if let Some(row) = self.shaders.as_mut() {
            let look = RowLook {
                title: part_label(Part::Shaders),
                description: shaders_text(shown, &totals),
                mono: false,
                size: Some(fmt_bytes(totals.shaders)),
                button: manage(false),
            };
            row.set(cx, look);
        }
        let media_look = RowLook {
            title: part_label(Part::Media),
            description: media_text(shown),
            mono: false,
            size: Some(size(totals.media).unwrap_or_default()),
            button: open_label(),
        };
        self.media.set(cx, media_look);
        let now = cx.now;
        let Some(scene) = cx.scene() else {
            return;
        };
        self.rescan.dress(scene, scanning, scanning || job);
        let figure = shown.map_or_else(|| " ".to_string(), |_| fmt_bytes(totals.total));
        let mut big = label(&figure, theme::display(26.0, 600), white(1.0));
        (big.line_height, big.tracking_em, big.tabular) = (LineHeight::Times(1.1), -0.01, true);
        scene.set_content(self.total, Content::Text(big));
        let drive = shown.map(|shown| shown.drive.as_str()).filter(|drive| !drive.is_empty());
        let used_by = match drive {
            Some(drive) => tv(
                "settings.storage.usedByOn",
                &[("game", Arg::Text(name.to_string())), ("drive", Arg::Text(drive.to_string()))],
            ),
            None => tv("settings.storage.usedBy", &named(name)),
        };
        let mut line = label(&used_by, theme::sans(12.5, 400), white(0.55));
        line.line_height = theme::LEADING_SNUG;
        scene.set_content(self.used_by, Content::Text(line));
        let free = shown.and_then(|shown| shown.free.zip(shown.total));
        match (free, self.free) {
            (Some((free, total)), at) => {
                let node = at.unwrap_or_else(|| scene.add(self.head_row, plain_text()));
                let vars = [("free", Arg::Text(fmt_bytes(free))), ("total", Arg::Text(fmt_bytes(total)))];
                let mut text = label(&tv("settings.storage.freeOf", &vars), theme::sans(12.5, 400), white(0.7));
                (text.line_height, text.tabular) = (theme::LEADING_SNUG, true);
                scene.set_content(node, Content::Text(text));
                scene.set_style(node, flow());
                self.free = Some(node);
            }
            (None, Some(node)) => {
                scene.remove(node);
                self.free = None;
            }
            (None, None) => {}
        }
        let tones = [tone, MODS_TONE, SHADERS_TONE, MEDIA_TONE];
        let mut keys: Vec<(Color, String, bool)> = PARTS
            .iter()
            .zip(tones)
            .filter(|(part, _)| **part != Part::Shaders || has_shaders)
            .map(|(part, tone)| (tone, part_label(*part), false))
            .collect();
        if totals.disk_known {
            keys.push((OTHER_TONE, t("settings.storage.other"), false));
            keys.push((FREE_TONE, t("settings.storage.free"), true));
        }
        let left = shown.and_then(|shown| shown.free).unwrap_or(0.0);
        let words = breakdown(&totals, left);
        let was = self.bar.since.is_some();
        self.bar.dress(scene, (tones, &totals), keys, words, now);
        scene.set(self.bar.used, Property::Opacity, if shown.is_some() { 1.0 } else { 0.0 });
        let moving = self.bar.since.is_some();
        if moving != was {
            cx.frames(moving);
        }
    }
}

// ------------ Tests ------------
// The totals, bar widths, row lines and preloads, in tests.rs beside this file.

#[cfg(test)]
mod tests;
