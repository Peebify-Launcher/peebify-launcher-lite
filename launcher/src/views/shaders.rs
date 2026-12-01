// ------------ Shaders ------------
// The Shaders tab in Settings: the navigator with This PC, the queue and the games, the pane for each, the charts and options.

use std::rc::Rc;
use std::time::Duration;

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Live, Phase, Role, Value};
use peebify_ui::image::{ImageLook, Source};
use peebify_ui::look::{
    Align, Border, BoxLook, Clip, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow, Sides,
    Style,
};
use peebify_ui::motion::{reduced, Timed};
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::{Run, Trim};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{self, Axis, Bar, ScrollLook};
use peebify_ui::spring::Motion;
use peebify_ui::text::{LineHeight, TextLook};
use peebify_ui::{access, focus, Color, Rect};
use serde_json::json;

use crate::views::app::Cx;
use crate::views::assets::{
    self, aim, crossed, css, css_curve, fade, icon_fallback, icon_src_for, key_target, rest_offset, shift_for, step_of,
    DragPhase as Lift, Held, Slot, X, ALERT_TRIANGLE, CHEVRON_RIGHT, CPU, EASE_OUT, EASE_OUT_SOFT, FLASK_CONICAL,
    GRIP_VERTICAL, LIFT_SCALE, PAUSE, PLAY, PLUS, REFRESH_CW, SETTLE_MS, SHIFT_MS, SOLID_FADE_MS, SPRING_THUMB, ZAP,
};
use crate::views::data::{default_value, GameId};
use crate::views::ipc::{
    add_ready_shaders, add_to_shader_queue, clear_shader_queue, clear_shaders, compile_shaders, delete_shader_recording,
    get_shader_overview, order_shader_queue, pause_shader_queue, remove_from_shader_queue, set_config_value,
    set_shader_cache_limit, set_shader_cleanup, start_shader_queue, sync_shared_shaders, ShaderBackground,
    ShaderFinishedItem, ShaderGameStatus, ShaderGpu, ShaderJob, ShaderJobKind, ShaderOutcome, ShaderOverview,
    ShaderPhase, ShaderQueueItem, ShaderQueueState, ShaderRecorderPhase, ShaderVendor, ShaderWaitingFor,
};
use crate::views::menus::{
    Hint, HintProps, IconButton, IconButtonProps, IconLook, Placement, Select, SelectProps, WRAPPED,
};
use crate::views::shader_data::{
    addable_games, background_mode_of, cache_limit_bytes, cache_limit_matches, cache_note_key, cache_size_options,
    cache_size_request, cache_size_value, cache_slices, cache_warning, can_compile, can_raise_limit, cloud_line,
    driver_bytes, finished_note, fmt_count, fmt_percent, fmt_secs, head_progress, library_counts, limit_text, mods_note,
    offers_check_now, ordered_queue, per_game_text, percent_of, queue_cache_warning, queue_entry, queue_head,
    queue_waiting, record_consent_key, record_limit_reached, record_limit_text, recorder_busy, recorder_starting,
    reordered_ids, row_counts, section_games, shader_game_name, shader_row_status, share_upload_key, shares_download,
    sharing_trouble, shows_recording_card, waiting_compile_count, waits_to_start, with_game_memory, CacheWarning,
    LibraryBucket, LibraryCounts, QueueCacheWarning, ShaderQueueEntry, ShaderTone, BACKGROUND_MODES,
    BEFORE_LAUNCH_MODES, LIBRARY_BUCKETS, RATE_SAMPLES, RECORD_LIMITS_MB,
};
use crate::views::store::{master, open_confirm, set_shaders_view, Changed, Confirm, ShaderStore, ShadersView};
use crate::views::text::{fmt_bytes, fmt_rel_time, now_ms, t, tv, Arg};
use crate::views::widgets::{
    activated, flow, glyph as glyph_path, ink_to, label, lit, plain_box, plain_text, plant_icon, plate, pressable,
    pulse, ActionButton, ButtonProps, CardProps, Icon, Ink, SegmentProps, SegmentedControl, SettingCard, Shimmer, Size,
    Toggle, ToggleProps, Variant,
};
use crate::views::{
    black, pill, store, text, white, ACCENT_A, AMBER_200, AMBER_300, AMBER_400, BLUE_300, DANGER_SOFT, EMERALD_300,
    JOB_ICON, RADIUS_KEY, RADIUS_UI, RED, RED_300, WARNING,
};

// ------------ Shaders Tab ------------
// The Shaders tab in Settings. Keeps the shader status fresh while it is open; its header holds the switcher for the
// two views (Overview with the navigator and its pane, Options).

const BUSY_POLL_MS: u64 = 5000;
const RECORDING_POLL_MS: u64 = 15_000;
const IDLE_POLL_MS: u64 = 30_000;
const EVENT_REFRESH_MS: u64 = 250;
const VIEWS: [ShadersView; 2] = [ShadersView::Overview, ShadersView::Options];
const OPTIONS_SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

// Returns the store changes the Shaders tab redraws on.
pub fn reads() -> Changed {
    Changed::SHADERS
        | Changed::SESSION
        | Changed::SETTINGS
        | Changed::GAMES
        | Changed::CUSTOMIZATION
        | Changed::LANGUAGE
        | Changed::NOW
}

// ------------ Keeping Fresh ------------
// How often the overview is read: every 5 s while something compiles, scans or the recorder starts, every 15 s while
// a recorder runs, else every 30 s. A queue event or a job changing phase reads it again 250 ms later.

// Returns how often to read the overview, shorter while work or a recorder runs.
pub fn poll_ms(store: &ShaderStore) -> u64 {
    let working = store.jobs.values().any(|job| matches!(job.phase, ShaderPhase::Compiling | ShaderPhase::Scanning));
    let running = store.queue.items.iter().any(|item| item.running);
    let games = store.overview.as_ref().map_or(&[][..], |overview| &overview.games[..]);
    if working || running || games.iter().any(recorder_starting) {
        BUSY_POLL_MS
    } else if games.iter().any(|game| game.recorder.as_ref().is_some_and(|r| r.phase != ShaderRecorderPhase::Failed)) {
        RECORDING_POLL_MS
    } else {
        IDLE_POLL_MS
    }
}

// Builds a sorted key of every job and its phase, so a phase change can be noticed.
pub fn live_key(store: &ShaderStore) -> String {
    let mut jobs: Vec<String> =
        store.jobs.values().map(|job| format!("{}:{}", job.game_id, job.phase.as_str())).collect();
    jobs.sort();
    jobs.join(",")
}

// Tells whether the graphics card is from a vendor that can compile shaders.
pub fn usable(gpu: Option<&ShaderGpu>) -> bool {
    gpu.is_some_and(|gpu| matches!(gpu.vendor, ShaderVendor::Nvidia | ShaderVendor::Amd | ShaderVendor::Intel))
}

// Words the card line with the GPU name and its driver, or unknown driver when empty.
fn gpu_words(name: &str, driver: &str) -> String {
    let version = if driver.is_empty() { t("shaders.page.driverUnknown") } else { driver.to_string() };
    tv("shaders.page.gpu", &[("gpu", Arg::Text(name.to_string())), ("version", Arg::Text(version))])
}

// ------------ View Nav ------------
// The pill switcher at the right of the header. The pill slides to the view you pick on the thumb spring (it jumps
// under reduced motion), measured from where layout put each tab; arrows, Home and End move along it and pick.

struct Tab {
    node: NodeId,
    text: NodeId,
    rect: Option<Rect>,
    hovered: bool,
}

struct ViewNav {
    node: NodeId,
    tabs: Vec<Tab>,
    pill: Option<NodeId>,
    width: Option<f32>,
    edges: Option<(f32, f32)>,
    active: ShadersView,
}

const TAB_INK: Ink = Ink { rest: white(0.7), hover: white(1.0) };

impl ViewNav {
    // Plants the pill switcher with a tab for each view, the given one picked.
    fn plant(scene: &mut Scene, parent: NodeId, active: ShadersView) -> ViewNav {
        let node = scene.add(parent, Content::Box(plate(black(0.3), Some((white(0.15), false)), RADIUS_UI)));
        let style = Style {
            direction: Direction::Row,
            gap: (3.0, 0.0),
            padding: framed(Edges::all(3.0)),
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(node, style);
        scene.set_input(node, Input { focus: Focus::Group, ..Input::default() });
        scene.watch_size(node, true);
        let mut tabs = Vec::new();
        for _ in VIEWS {
            let tab = scene.add(node, plain_box());
            let padding = Edges { top: 7.0, right: 14.0, bottom: 7.0, left: 14.0 };
            scene.set_style(tab, Style { align: Align::Center, padding, ..flow() });
            scene.set_input(tab, pressable(Focus::Item, false));
            scene.watch_size(tab, true);
            let text = put(scene, tab, plain_text(), flow());
            scene.set_input(text, Input { hit: Hit::None, ..Input::default() });
            tabs.push(Tab { node: tab, text, rect: None, hovered: false });
        }
        let mut nav = ViewNav { node, tabs, pill: None, width: None, edges: None, active };
        nav.dress(scene);
        nav
    }

    // Writes each tab's label, colour and selected state, then moves the pill.
    fn dress(&mut self, scene: &mut Scene) {
        scene.set_access(self.node, Access::new(Role::TabList, &t("shaders.views.label")));
        for (tab, view) in self.tabs.iter().zip(VIEWS) {
            let on = view == self.active;
            let ink = if on { Ink::fixed(white(1.0)) } else { TAB_INK };
            let name = t(&format!("shaders.views.{}", view_name(view)));
            let mut look = label(&name, super::sans(13.0, 500), ink.drawn(tab.hovered));
            look.line_height = peebify_ui::text::LineHeight::Times(1.0);
            scene.set_content(tab.text, Content::Text(look));
            ink_to(scene, tab.text, ink, tab.hovered);
            scene.set_access(tab.node, Access { selected: Some(on), ..Access::new(Role::Tab, &name) });
        }
        self.aim(scene);
    }

    // Marks another view as picked and redraws the switcher.
    fn set(&mut self, scene: &mut Scene, active: ShadersView) {
        self.active = active;
        self.dress(scene);
    }

    // Slides the pill under the picked tab, planting it the first time layout is known.
    fn aim(&mut self, scene: &mut Scene) {
        let at = VIEWS.iter().position(|view| *view == self.active).unwrap_or(0);
        let (Some(rect), Some(width)) = (self.tabs.get(at).and_then(|tab| tab.rect), self.width) else {
            return;
        };
        let to = (rect.x, rect.x + rect.w - width);
        match (self.pill, self.edges) {
            (Some(pill), Some(from)) if from != to => {
                let spring = if reduced() { Motion::Instant } else { Motion::Spring(SPRING_THUMB) };
                scene.animate(pill, &[(Property::EdgeLeft, to.0), (Property::EdgeRight, to.1)], spring);
            }
            (Some(_), _) => {}
            (None, _) => {
                let look = plate(white(0.1), Some((white(0.2), false)), RADIUS_KEY);
                let pill = scene.insert(self.node, 0, Content::Box(look));
                let inset = Edges { top: Dim::Px(4.0), right: Dim::Px(0.0), bottom: Dim::Px(4.0), left: Dim::Px(0.0) };
                scene.set_style(pill, Style { position: Position::Absolute, inset, ..Style::default() });
                scene.set_input(pill, Input { hit: Hit::None, ..Input::default() });
                scene.set(pill, Property::EdgeLeft, to.0);
                scene.set(pill, Property::EdgeRight, to.1);
                self.pill = Some(pill);
            }
        }
        self.edges = Some(to);
    }

    // Tracks tab sizes and hover, and returns the view picked by a press or keyboard focus.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ShadersView> {
        match event {
            Event::Sized { node, rect } => {
                if *node == self.node {
                    self.width = Some(rect.w);
                } else if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.node == *node) {
                    tab.rect = Some(*rect);
                } else {
                    return None;
                }
                let scene = cx.scene()?;
                self.aim(scene);
                None
            }
            Event::Hover { node, on } => {
                let tab = self.tabs.iter_mut().find(|tab| tab.node == *node)?;
                tab.hovered = *on;
                let scene = cx.scene()?;
                self.dress(scene);
                None
            }
            Event::Focus { node: Some(node), keyboard: true } => {
                let at = self.tabs.iter().position(|tab| tab.node == *node)?;
                (VIEWS[at] != self.active).then_some(VIEWS[at])
            }
            _ => {
                let at = (0..self.tabs.len()).find(|at| activated(cx, self.tabs[*at].node, event))?;
                Some(VIEWS[at])
            }
        }
    }
}

// Returns the key name of a view used in its text keys.
fn view_name(view: ShadersView) -> &'static str {
    match view {
        ShadersView::Overview => "overview",
        ShadersView::Options => "options",
    }
}

// ------------ Header ------------
// The view switcher on the right over a hairline, only while the card can compile; Settings' heading and tab
// strip name the tab, so there is no title of its own.

struct Header {
    node: NodeId,
    nav: Option<ViewNav>,
}

// Returns the hairline drawn under the header.
fn rule_below() -> BoxLook {
    let sides = Sides { top: false, right: false, bottom: true, left: false };
    BoxLook { border: Some(Border { width: 1.0, color: white(0.1), sides, dashed: false }), ..BoxLook::default() }
}

// Returns the header layout, with room for the hairline only while the switcher shows.
fn header_style(shown: bool) -> Style {
    let padding = if shown { ruled(Edges { bottom: 16.0, ..Edges::all(0.0) }, false, true) } else { Edges::all(0.0) };
    Style { wrap: true, align: Align::Center, justify: Align::End, gap: (24.0, 12.0), padding, shrink: 0.0, ..flow() }
}

impl Header {
    // Plants the empty header, without a switcher until a usable card is known.
    fn plant(scene: &mut Scene, parent: NodeId) -> Header {
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, header_style(false));
        Header { node, nav: None }
    }

    // Shows or removes the view switcher depending on whether the card can compile.
    fn update(&mut self, cx: &mut Cx) {
        let gpu = cx.stores.shaders.overview.as_ref().and_then(|overview| overview.gpu.clone());
        let usable = usable(gpu.as_ref());
        let view = cx.stores.session.shaders_view;
        let Some(scene) = cx.scene() else {
            return;
        };
        match (usable, self.nav.as_mut()) {
            (true, Some(nav)) => nav.set(scene, view),
            (true, None) => {
                self.nav = Some(ViewNav::plant(scene, self.node, view));
                scene.set_content(self.node, Content::Box(rule_below()));
                scene.set_style(self.node, header_style(true));
            }
            (false, Some(_)) => {
                if let Some(nav) = self.nav.take() {
                    scene.remove(nav.node);
                }
                scene.set_content(self.node, Content::Group);
                scene.set_style(self.node, header_style(false));
            }
            (false, None) => {}
        }
    }

    // Returns where to go when the switcher picks a view.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Go> {
        let view = self.nav.as_mut()?.event(cx, event)?;
        Some(Go { view, section: None })
    }
}

// ------------ States ------------
// Loading: an indeterminate 4 px bar (a 35 % fill sweeping across, still under reduced motion) above two pulsing
// blocks the shape of the Overview. Load failed: a dashed card with Retry. No usable card: a card naming it.

struct Loading {
    node: NodeId,
    track: NodeId,
    fill: NodeId,
}

impl Loading {
    // Plants the loading bar and the two pulsing blocks shaped like the Overview.
    fn plant(scene: &mut Scene, parent: NodeId) -> Loading {
        let node =
            put(scene, parent, Content::Group, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Px(0.0)), ..column(16.0) });
        let radius = super::pill(4.0);
        let track = put(
            scene,
            node,
            Content::Box(BoxLook { radius, ..super::progress_track() }),
            Style { size: (Dim::Auto, Dim::Px(4.0)), shrink: 0.0, ..flow() },
        );
        scene.set_clip(track, Clip::Rounded(radius));
        scene.set_access(track, Access::new(Role::ProgressBar, &t("common.loading")));
        scene.watch_size(track, !reduced());
        let fill =
            scene.add(track, Content::Box(BoxLook { fill: super::progress_fill(), radius, ..BoxLook::default() }));
        let inset = Edges { top: Dim::Px(0.0), right: Dim::Auto, bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
        let style =
            Style { position: Position::Absolute, inset, size: (Dim::Pct(35.0), Dim::Auto), ..Style::default() };
        scene.set_style(fill, style);
        let blocks =
            put(scene, node, Content::Group, Style { gap: (20.0, 0.0), grow: 1.0, align: Align::Stretch, ..flow() });
        for (grow, basis) in [(0.0, 380.0), (1.0, 0.0)] {
            let block = scene.add(blocks, Content::Box(plate(white(0.06), None, RADIUS_UI)));
            let min = (Dim::Px(if grow == 0.0 { 300.0 } else { 0.0 }), Dim::Px(240.0));
            scene.set_style(block, Style { grow, shrink: 1.0, basis: Dim::Px(basis), min, ..flow() });
            pulse(scene, block);
        }
        Loading { node, track, fill }
    }

    // Writes the loading bar's spoken name again in the current language.
    fn update(&self, scene: &mut Scene) {
        scene.set_access(self.track, Access::new(Role::ProgressBar, &t("common.loading")));
    }

    // Starts the bar's sweep once its width is known and tells whether it took the event.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Event::Sized { node, rect } = event else {
            return false;
        };
        if *node != self.track {
            return false;
        }
        let sweep = assets::shader_load(rect.w);
        if let Some(scene) = cx.scene() {
            scene.repeat(self.fill, sweep.property, sweep.from, sweep.to, sweep.timed, sweep.alternate);
        }
        true
    }
}

// Plants a centred card with the given look for the load failed and no card states.
fn state_card(scene: &mut Scene, parent: NodeId, look: BoxLook) -> NodeId {
    let node = scene.add(parent, Content::Box(look));
    let padding = framed(Edges { top: 48.0, right: 24.0, bottom: 48.0, left: 24.0 });
    let style =
        Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 16.0), padding, shrink: 0.0, ..flow() };
    scene.set_style(node, style);
    node
}

// Returns the Retry button with its refresh icon.
fn retry_props() -> ButtonProps {
    ButtonProps {
        label: t("shaders.page.retry"),
        icon: Some(Icon { shape: REFRESH_CW, size: 14.0, spin: false }),
        ..ButtonProps::default()
    }
}

struct LoadFailed {
    node: NodeId,
    text: NodeId,
    retry: ActionButton,
}

impl LoadFailed {
    // Plants the load failed card with its alert icon, message and Retry button.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<LoadFailed> {
        let scene = cx.scene()?;
        let node = state_card(scene, parent, plate(white(0.04), Some((white(0.15), true)), RADIUS_UI));
        plant_icon(scene, node, Icon { shape: ALERT_TRIANGLE, size: 22.0, spin: false }, DANGER_SOFT);
        let text = put(scene, node, plain_text(), flow());
        let retry = ActionButton::plant(cx, node, retry_props());
        let mut failed = LoadFailed { node, text, retry };
        failed.update(cx);
        Some(failed)
    }

    // Writes the failure message and Retry label again in the current language.
    fn update(&mut self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            let mut text = words(&t("shaders.page.loadFailed"), 14.0, 400, white(0.8));
            text.centered = true;
            scene.set_content(self.text, Content::Text(text));
        }
        self.retry.set(cx, retry_props());
    }
}

struct NoGpu {
    node: NodeId,
    title: NodeId,
    text: NodeId,
    chip: Option<NodeId>,
    chip_text: Option<NodeId>,
}

impl NoGpu {
    // Plants the card that says no usable graphics card was found.
    fn plant(scene: &mut Scene, parent: NodeId, gpu: Option<&ShaderGpu>) -> NoGpu {
        let node = state_card(scene, parent, plate(white(0.05), Some((white(0.08), false)), RADIUS_UI));
        let tile = scene.add(node, Content::Box(plate(white(0.06), Some((white(0.1), false)), 14.0)));
        let side = (Dim::Px(52.0), Dim::Px(52.0));
        scene.set_style(tile, Style { size: side, align: Align::Center, justify: Align::Center, ..flow() });
        plant_icon(scene, tile, Icon { shape: CPU, size: 22.0, spin: false }, white(0.7));
        let words_box = put(
            scene,
            node,
            Content::Group,
            Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 6.0), ..flow() },
        );
        let title = put(scene, words_box, plain_text(), flow());
        let measure = Style { size: (Dim::Px(48.0 * 7.0), Dim::Auto), max: (Dim::Pct(100.0), Dim::Auto), ..flow() };
        let text = put(scene, words_box, plain_text(), measure);
        let mut card = NoGpu { node, title, text, chip: None, chip_text: None };
        card.update(scene, gpu);
        card
    }

    // Writes the card's texts and shows a chip naming the GPU and driver when one is known.
    fn update(&mut self, scene: &mut Scene, gpu: Option<&ShaderGpu>) {
        scene.set_access(self.node, Access::new(Role::Region, &t("shaders.page.noGpu")));
        scene.set_content(self.title, Content::Text(words(&t("shaders.page.noGpu"), 15.0, 600, white(1.0))));
        let mut text = words(&t("shaders.page.noGpuText"), 12.5, 400, white(0.55));
        (text.centered, text.wrap, text.line_height) = (true, Some(48.0 * 7.0), super::LEADING_SNUG);
        scene.set_content(self.text, Content::Text(text));
        let named = gpu.filter(|gpu| !gpu.name.is_empty());
        match (named, self.chip) {
            (Some(_), None) => {
                let chip = scene.add(self.node, Content::Box(plate(white(0.05), Some((white(0.1), false)), 15.0)));
                let padding = Edges { top: 0.0, right: 13.0, bottom: 0.0, left: 13.0 };
                let size = (Dim::Auto, Dim::Px(30.0));
                scene.set_style(chip, Style { align: Align::Center, size, padding, ..flow() });
                self.chip_text = Some(put(scene, chip, plain_text(), flow()));
                self.chip = Some(chip);
            }
            (None, Some(chip)) => {
                scene.remove(chip);
                (self.chip, self.chip_text) = (None, None);
            }
            _ => {}
        }
        if let (Some(gpu), Some(chip_text)) = (named, self.chip_text) {
            let name = gpu_words(&gpu.name, &gpu.driver_version);
            scene.set_content(chip_text, Content::Text(words(&name, 12.5, 400, white(0.8))));
        }
    }
}

// ------------ Body ------------
// One of the states or the picked view; switching views fades the old one out, then the new one in. The Options view
// scrolls inside the page and brings an asked group up once it is in.

enum Part {
    Overview(ShaderOverviewView),
    Options(ShaderOptions),
}

enum Body {
    Loading(Loading),
    Failed(LoadFailed),
    NoGpu(NoGpu),
    Content { panel: NodeId, view: ShadersView, part: Part },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Loading,
    Failed,
    NoGpu,
    Content(ShadersView),
}

// Returns which state or view the body should show from the store and the last fetch.
fn kind_of(cx: &mut Cx) -> Kind {
    let failed = cx.ui.slot::<Fetch>().failed;
    match cx.stores.shaders.overview.as_ref() {
        None if failed => Kind::Failed,
        None => Kind::Loading,
        Some(overview) if !usable(overview.gpu.as_ref()) => Kind::NoGpu,
        Some(_) => Kind::Content(cx.stores.session.shaders_view),
    }
}

// Returns the layout of the body that fills the space under the header.
fn body_style() -> Style {
    let margin = Edges { top: Dim::Px(20.0), ..Edges::all(Dim::Px(0.0)) };
    Style {
        direction: Direction::Column,
        grow: 1.0,
        basis: Dim::Pct(0.0),
        margin,
        min: (Dim::Px(0.0), Dim::Px(0.0)),
        ..flow()
    }
}

// ------------ The Tab ------------
// Fills the space under Settings' tab strip, 24 px from its top and bottom and 40 px from the sides. What the
// Overview had picked is kept while the Options view is open; a link from elsewhere may ask for one game.

pub struct ShadersTab {
    pub node: NodeId,
    header: Option<Header>,
    body: NodeId,
    content: Option<Body>,
    poll: u64,
    poll_timer: Option<u32>,
    event_timer: Option<u32>,
    seen: (u64, String),
    leaving: Option<(Body, u32)>,
    landing: Option<OptionsGroup>,
    picked: Option<Pick>,
}

impl ShadersTab {
    // Returns the store changes the Shaders tab redraws on.
    pub fn reads() -> Changed {
        reads()
    }

    // Plants the tab, its header and body, starts the first read and the polling timer.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Result<ShadersTab, String> {
        let fetch = cx.ui.slot::<Fetch>();
        fetch.failed = false;
        let seen = (cx.stores.shaders.queue_rev, live_key(&cx.stores.shaders));
        let poll = poll_ms(&cx.stores.shaders);
        let picked = cx.stores.session.shaders_game.take().map(Pick::Game);
        let scene = cx.scene().ok_or_else(|| "the shaders tab has no window to draw in".to_string())?;
        let node = scene.add(parent, Content::Group);
        let padding = Edges { top: 24.0, right: 40.0, bottom: 24.0, left: 40.0 };
        let style = Style {
            position: Position::Absolute,
            inset: Edges::all(Dim::Px(0.0)),
            direction: Direction::Column,
            padding,
            ..Style::default()
        };
        scene.set_style(node, style);
        let header = Header::plant(scene, node);
        let body = put(scene, node, Content::Group, body_style());
        let mut page = ShadersTab {
            node,
            header: Some(header),
            body,
            content: None,
            poll,
            poll_timer: None,
            event_timer: None,
            seen,
            leaving: None,
            landing: None,
            picked,
        };
        if let Some(header) = page.header.as_mut() {
            header.update(cx);
        }
        page.sync(cx);
        text::watch_now(cx.ui);
        refresh(cx, false, |_, _| {});
        page.poll_timer = Some(cx.timer(Duration::from_millis(poll)));
        Ok(page)
    }

    // Refreshes the header and body, and reschedules reads when the poll rate or jobs change.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(reads()) {
            return;
        }
        if let Some(header) = self.header.as_mut() {
            header.update(cx);
        }
        self.sync(cx);
        match self.content.as_mut() {
            Some(Body::Content { part: Part::Overview(view), .. }) => view.update(cx, changed),
            Some(Body::Content { part: Part::Options(view), .. }) => view.update(cx, changed),
            Some(Body::Loading(loading)) => {
                if let Some(scene) = cx.scene() {
                    loading.update(scene);
                }
            }
            Some(Body::Failed(failed)) => failed.update(cx),
            Some(Body::NoGpu(card)) => {
                let gpu = cx.stores.shaders.overview.as_ref().and_then(|overview| overview.gpu.clone());
                if let Some(scene) = cx.scene() {
                    card.update(scene, gpu.as_ref());
                }
            }
            None => {}
        }
        let poll = poll_ms(&cx.stores.shaders);
        if poll != self.poll {
            self.poll = poll;
            refresh(cx, false, |_, _| {});
            self.poll_timer = Some(cx.timer(Duration::from_millis(poll)));
        }
        let seen = (cx.stores.shaders.queue_rev, live_key(&cx.stores.shaders));
        if seen != self.seen {
            self.seen = seen;
            self.event_timer = Some(cx.timer(Duration::from_millis(EVENT_REFRESH_MS)));
        }
    }

    // Swaps the body to the wanted state, fading between views and leaving it during a fade.
    fn sync(&mut self, cx: &mut Cx) {
        if self.leaving.is_some() {
            return;
        }
        let wanted = kind_of(cx);
        let current = match self.content.as_ref() {
            Some(Body::Loading(_)) => Some(Kind::Loading),
            Some(Body::Failed(_)) => Some(Kind::Failed),
            Some(Body::NoGpu(_)) => Some(Kind::NoGpu),
            Some(Body::Content { view, .. }) => Some(Kind::Content(*view)),
            None => None,
        };
        if current == Some(wanted) {
            return;
        }
        let switched = matches!((current, wanted), (Some(Kind::Content(_)), Kind::Content(_)));
        if let Some(old) = self.content.take() {
            if switched {
                self.leave(cx, old);
                return;
            }
            self.drop_body(cx, old);
        }
        self.content = self.plant_body(cx, wanted, false);
    }

    // Fades the old view out and keeps it until its fade timer ends.
    fn leave(&mut self, cx: &mut Cx, old: Body) {
        if let Body::Content { part: Part::Overview(view), .. } = &old {
            self.picked = Some(view.picked());
        }
        if let (Body::Content { panel, .. }, Some(scene)) = (&old, cx.scene()) {
            scene.set_input(*panel, Input { hit: Hit::None, ..Input::default() });
            scene.animate(*panel, &[(Property::Opacity, 0.0)], fade(SOLID_FADE_MS));
        }
        let timer = cx.timer(Duration::from_millis(u64::from(SOLID_FADE_MS)));
        self.leaving = Some((old, timer));
    }

    // Drops the faded view, plants the wanted one and scrolls to any group asked meanwhile.
    fn arrive(&mut self, cx: &mut Cx) {
        if let Some((old, _)) = self.leaving.take() {
            self.drop_body(cx, old);
        }
        let wanted = kind_of(cx);
        self.content = self.plant_body(cx, wanted, matches!(wanted, Kind::Content(_)));
        if let Some(section) = self.landing.take() {
            self.jump(cx, section);
        }
    }

    // Scrolls the Options view to the given group when it is the one showing.
    fn jump(&mut self, cx: &mut Cx, section: OptionsGroup) {
        if let Some(Body::Content { panel, part: Part::Options(options), .. }) = self.content.as_mut() {
            options.jump(cx, section, Some(*panel));
        }
    }

    // Plants the body for the wanted state, fading a view in when it replaces another.
    fn plant_body(&mut self, cx: &mut Cx, wanted: Kind, switched: bool) -> Option<Body> {
        let parent = self.body;
        match wanted {
            Kind::Loading => cx.scene().map(|scene| Body::Loading(Loading::plant(scene, parent))),
            Kind::Failed => LoadFailed::plant(cx, parent).map(Body::Failed),
            Kind::NoGpu => {
                let gpu = cx.stores.shaders.overview.as_ref().and_then(|overview| overview.gpu.clone());
                cx.scene().map(|scene| Body::NoGpu(NoGpu::plant(scene, parent, gpu.as_ref())))
            }
            Kind::Content(view) => {
                let scene = cx.scene()?;
                let name = t(&format!("shaders.views.{}", view_name(view)));
                let panel = match view {
                    ShadersView::Overview => {
                        put(scene, parent, Content::Group, Style { direction: Direction::Column, ..panel_style() })
                    }
                    ShadersView::Options => {
                        let panel = scene.add(parent, Content::Scroll(OPTIONS_SCROLL));
                        let padding = Edges { bottom: 16.0, ..Edges::all(0.0) };
                        scene.set_style(panel, Style { direction: Direction::Column, padding, ..panel_style() });
                        panel
                    }
                };
                scene.set_access(panel, Access::new(Role::TabPanel, &name));
                if switched {
                    scene.set(panel, Property::Opacity, 0.0);
                    scene.animate(panel, &[(Property::Opacity, 1.0)], fade(SOLID_FADE_MS));
                }
                let part = match view {
                    ShadersView::Overview => Part::Overview(ShaderOverviewView::plant(cx, panel, self.picked.clone())),
                    ShadersView::Options => Part::Options(ShaderOptions::plant(cx, panel)),
                };
                Some(Body::Content { panel, view, part })
            }
        }
    }

    // Removes a body from the scene, keeping what the Overview had picked.
    fn drop_body(&mut self, cx: &mut Cx, body: Body) {
        let node = match body {
            Body::Loading(loading) => loading.node,
            Body::Failed(failed) => failed.node,
            Body::NoGpu(card) => card.node,
            Body::Content { panel, part, .. } => {
                match part {
                    Part::Overview(view) => {
                        self.picked = Some(view.picked());
                        view.remove(cx);
                    }
                    Part::Options(view) => view.remove(cx),
                }
                panel
            }
        };
        if let Some(scene) = cx.scene() {
            scene.remove(node);
        }
    }

    // Handles the poll and fade timers and the header and body events, telling if any took it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Timer(id) if self.poll_timer == Some(*id) => {
                if !cx.stores.ui.power_save {
                    refresh(cx, false, |_, _| {});
                }
                self.poll_timer = Some(cx.timer(Duration::from_millis(self.poll)));
                return true;
            }
            Event::Timer(id) if self.event_timer == Some(*id) => {
                self.event_timer = None;
                refresh(cx, false, |_, _| {});
                return true;
            }
            Event::Timer(id) if self.leaving.as_ref().is_some_and(|(_, timer)| timer == id) => {
                self.arrive(cx);
                return true;
            }
            _ => {}
        }
        let mut took = false;
        if let Some(go) = self.header.as_mut().and_then(|header| header.event(cx, event)) {
            self.go(cx, go);
            took = true;
        }
        let go = match self.content.as_mut() {
            Some(Body::Loading(loading)) => {
                took |= loading.event(cx, event);
                None
            }
            Some(Body::Failed(failed)) => {
                if failed.retry.event(cx, event).is_some() {
                    refresh(cx, false, |_, _| {});
                    took = true;
                }
                None
            }
            Some(Body::Content { part: Part::Overview(view), .. }) => view.event(cx, event),
            Some(Body::Content { part: Part::Options(view), .. }) => {
                took |= view.event(cx, event);
                None
            }
            _ => None,
        };
        if let Some(go) = go {
            self.go(cx, go);
            took = true;
        }
        took
    }

    // Switches to the asked view and scrolls to its group now or once the fade ends.
    fn go(&mut self, cx: &mut Cx, go: Go) {
        set_shaders_view(cx.stores, go.view);
        if let Some(header) = self.header.as_mut() {
            header.update(cx);
        }
        self.sync(cx);
        match go.section {
            Some(section) if self.leaving.is_some() => self.landing = Some(section),
            Some(section) => self.jump(cx, section),
            None => self.landing = None,
        }
    }

    // Stops watching the clock and removes the tab with every body it holds.
    pub fn remove(mut self, cx: &mut Cx) {
        text::unwatch_now(cx.ui);
        if let Some(body) = self.content.take() {
            self.drop_body(cx, body);
        }
        if let Some((body, _)) = self.leaving.take() {
            self.drop_body(cx, body);
        }
        if let (Some(header), Some(scene)) = (self.header.take(), cx.scene()) {
            scene.remove(header.node);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// Returns the layout of a view panel that fills the body.
fn panel_style() -> Style {
    Style { grow: 1.0, basis: Dim::Pct(0.0), min: (Dim::Px(0.0), Dim::Px(0.0)), ..flow() }
}

// ------------ Shader Overview ------------
// The first Shaders view: the navigator on the left and one pane on the right for whatever is picked there (This PC,
// the compile queue or a game). Each side scrolls on its own, and both dim to half while pre-compiling is off.

const PANE_SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

// ------------ What Is Picked ------------
// The queue while anything compiles or waits, else This PC; a picked game that is gone falls back the same way.

// Picks the queue while anything compiles or waits, else This PC.
pub fn default_pick(queue: &ShaderQueueState) -> Pick {
    if queue.items.is_empty() {
        Pick::ThisPc
    } else {
        Pick::Queue
    }
}

// Keeps the picked row, falling back to the default pick when nothing is picked or the game is gone.
pub fn settled_pick(picked: Option<Pick>, games: &[ShaderGameStatus], queue: &ShaderQueueState) -> Pick {
    match picked {
        Some(Pick::Game(id)) if games.iter().any(|game| game.game_id == id) => Pick::Game(id),
        Some(Pick::Game(_)) | None => default_pick(queue),
        Some(other) => other,
    }
}

enum Right {
    Pc(PcPane),
    Queue(QueuePane),
    Game(GamePane),
}

impl Right {
    // Plants the right pane for what is picked: This PC, the queue or a game.
    fn plant(cx: &mut Cx, parent: NodeId, picked: &Pick) -> Option<Right> {
        match picked {
            Pick::ThisPc => PcPane::plant(cx, parent).map(Right::Pc),
            Pick::Queue => Some(Right::Queue(QueuePane::plant(cx, parent))),
            Pick::Game(id) => GamePane::plant(cx, parent, id).map(Right::Game),
        }
    }

    // Gives the root node of the shown right pane.
    fn node(&self) -> NodeId {
        match self {
            Right::Pc(pane) => pane.node,
            Right::Queue(pane) => pane.node,
            Right::Game(pane) => pane.node,
        }
    }

    // Redraws the shown right pane from the stores.
    fn update(&mut self, cx: &mut Cx) {
        match self {
            Right::Pc(pane) => pane.update(cx),
            Right::Queue(pane) => pane.update(cx),
            Right::Game(pane) => pane.update(cx),
        }
    }

    // Passes an event to the shown pane and gives back where it asks the page to go.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Go> {
        match self {
            Right::Pc(pane) => pane.event(cx, event),
            Right::Queue(pane) => pane.event(cx, event),
            Right::Game(pane) => {
                pane.event(cx, event);
                None
            }
        }
    }

    // Removes the shown right pane from the scene.
    fn remove(self, cx: &mut Cx) {
        match self {
            Right::Pc(pane) => pane.remove(cx),
            Right::Queue(pane) => pane.remove(cx),
            Right::Game(pane) => pane.remove(cx),
        }
    }
}

// ------------ The View ------------
// Two columns 20 px apart filling the page's height: the navigator (380 px, at least 300) and the picked pane.

pub struct ShaderOverviewView {
    node: NodeId,
    nav: Option<Navigator>,
    right: NodeId,
    pane: Option<Right>,
    picked: Pick,
    master: bool,
}

impl ShaderOverviewView {
    // Plants the navigator and the scrolling right pane, both at half opacity while pre-compiling is off.
    pub fn plant(cx: &mut Cx, parent: NodeId, picked: Option<Pick>) -> ShaderOverviewView {
        let on = master(&cx.stores.settings.values);
        let games = cx.stores.shaders.overview.as_ref().map(|overview| overview.games.clone()).unwrap_or_default();
        let picked = settled_pick(picked, &games, &cx.stores.shaders.queue);
        let mut view = ShaderOverviewView {
            node: parent,
            nav: None,
            right: parent,
            pane: None,
            picked: picked.clone(),
            master: on,
        };
        let Some(scene) = cx.scene() else {
            return view;
        };
        let style = Style { align: Align::Stretch, gap: (20.0, 0.0), grow: 1.0, basis: Dim::Pct(0.0), ..flow() };
        view.node = put(scene, parent, Content::Group, Style { min: (Dim::Px(0.0), Dim::Px(0.0)), ..style });
        let node = view.node;
        view.nav = Navigator::plant(cx, node, picked.clone());
        if let Some(scene) = cx.scene() {
            view.right = scene.add(node, Content::Scroll(PANE_SCROLL));
            let style = Style {
                direction: Direction::Column,
                grow: 1.0,
                shrink: 1.0,
                basis: Dim::Px(0.0),
                min: (Dim::Px(0.0), Dim::Px(0.0)),
                padding: Edges::all(2.0),
                ..flow()
            };
            scene.set_style(view.right, style);
            if !on {
                for node in [view.right].into_iter().chain(view.nav.as_ref().map(|nav| nav.node)) {
                    scene.set(node, Property::Opacity, 0.5);
                }
            }
        }
        let right = view.right;
        view.pane = Right::plant(cx, right, &picked);
        view
    }

    // Returns what the navigator has picked.
    pub fn picked(&self) -> Pick {
        self.picked.clone()
    }

    // Redraws both sides, swapping panes when the pick falls back and dimming them when the switch flips.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(reads()) {
            return;
        }
        let games = cx.stores.shaders.overview.as_ref().map(|overview| overview.games.clone()).unwrap_or_default();
        let settled = settled_pick(Some(self.picked.clone()), &games, &cx.stores.shaders.queue);
        if settled != self.picked {
            self.show(cx, settled);
        }
        if let Some(nav) = self.nav.as_mut() {
            nav.update(cx);
        }
        if let Some(pane) = self.pane.as_mut() {
            pane.update(cx);
        }
        let on = master(&cx.stores.settings.values);
        if on != self.master {
            self.master = on;
            let nodes = [self.right].into_iter().chain(self.nav.as_ref().map(|nav| nav.node));
            if let Some(scene) = cx.scene() {
                for node in nodes {
                    dim_pane(scene, node, on);
                }
            }
        }
    }

    // Swaps in the pane for a new pick, scrolled to the top and fading in.
    fn show(&mut self, cx: &mut Cx, picked: Pick) {
        self.picked = picked.clone();
        if let Some(old) = self.pane.take() {
            old.remove(cx);
        }
        let right = self.right;
        self.pane = Right::plant(cx, right, &picked);
        let node = self.pane.as_ref().map(Right::node);
        if let Some(scene) = cx.scene() {
            scroll::scroll_to(scene, right, 0.0, false);
            if let Some(node) = node {
                scene.set(node, Property::Opacity, 0.0);
                scene.animate(node, &[(Property::Opacity, 1.0)], fade(SOLID_FADE_MS));
            }
        }
        if let Some(nav) = self.nav.as_mut() {
            nav.pick(cx, picked);
        }
    }

    // Shows the pane for a row picked in the navigator, else passes the event to the pane.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Go> {
        if let Some(picked) = self.nav.as_mut().and_then(|nav| nav.event(cx, event)) {
            if picked != self.picked {
                self.show(cx, picked);
            }
            return None;
        }
        self.pane.as_mut().and_then(|pane| pane.event(cx, event))
    }

    // Removes the right pane and the whole view from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        if let Some(pane) = self.pane.take() {
            pane.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Shader Navigator ------------
// The Overview's left column: This PC and the compile queue, how many games are up to date, and every game with its
// one status line and its own buttons. Picking a row tells the Overview what the right pane shows.

const LIST: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 18.0, contain: true };

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    ThisPc,
    Queue,
    Game(String),
}

// ------------ A Game's Words ------------
// What a game's status says, from its status, its live job and its place in the queue: the label (its place among
// the waiting games while queued), the short reason, the full story for the tooltip, the dot, and what it can do.

pub struct StatusContext {
    pub master: bool,
    pub before_launch: String,
    pub vendor: Option<ShaderVendor>,
    pub sharing: bool,
    pub driver: String,
}

impl StatusContext {
    // Gathers what every game's status reads: the master switch, launch rule, GPU vendor, sharing and driver.
    pub fn of(cx: &Cx) -> StatusContext {
        let gpu = cx.stores.shaders.overview.as_ref().and_then(|overview| overview.gpu.as_ref());
        StatusContext {
            master: master(&cx.stores.settings.values),
            before_launch: cx.stores.settings.values.get("shaderBeforeLaunch").cloned().unwrap_or_default(),
            vendor: gpu.map(|gpu| gpu.vendor),
            sharing: shares_download(&cx.stores.settings.values),
            driver: gpu
                .map(|gpu| gpu.driver_version.clone())
                .filter(|version| !version.is_empty())
                .unwrap_or_else(|| t("shaders.page.driverUnknown")),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GameWords {
    pub name: String,
    pub label: String,
    pub reason: String,
    pub tip: String,
    pub dot: Color,
    pub pulsing: bool,
    pub working: bool,
    pub percent: f64,
    pub muted: bool,
    pub can_compile: bool,
    pub queued: Option<usize>,
}

// Gives a game's place among the waiting games, counting from one, or nothing when it is not waiting.
pub fn waiting_place(queue: &ShaderQueueState, game_id: &str) -> Option<usize> {
    queue_waiting(queue).iter().position(|item| item.game_id == game_id).map(|at| at + 1)
}

// Works out a game's label, reason, tooltip, dot and meter from its status, job and queue place.
pub fn game_words(
    game: &ShaderGameStatus,
    job: Option<&ShaderJob>,
    entry: Option<ShaderQueueEntry>,
    place: Option<usize>,
    cx: &StatusContext,
) -> GameWords {
    let name = shader_game_name(&game.game_id);
    let live = job.or(game.job.as_ref());
    let status = shader_row_status(game, job, cx.master, entry.as_ref(), &cx.before_launch, cx.vendor, cx.sharing);
    let working = live.is_some_and(|job| {
        matches!(
            job.phase,
            ShaderPhase::Compiling | ShaderPhase::Scanning | ShaderPhase::Finishing | ShaderPhase::Handing
        )
    });
    let queued = entry.filter(|entry| entry.kind == ShaderJobKind::Compile && !entry.running).and(place);
    let count = status.count.unwrap_or(0.0);
    let vars = [
        ("percent", Arg::Number(status.percent.unwrap_or(0.0))),
        ("count", Arg::Number(count)),
        ("n", Arg::Text(num(count))),
    ];
    let label = match queued {
        Some(position) if status.label == "shaders.status.inQueue" => {
            tv("shaders.row.inQueueAt", &[("position", Arg::Number(position as f64))])
        }
        _ => tv(status.label, &vars),
    };
    let mut args = vec![
        ("count", Arg::Number(count)),
        ("n", Arg::Text(num(count))),
        ("total", Arg::Text(num(status.total.unwrap_or(0.0)))),
        ("driver", Arg::Text(cx.driver.clone())),
    ];
    args.extend(status.vars.iter().cloned());
    let reason = status.detail.map(|key| tv(key, &args)).unwrap_or_default();
    let eta = status.eta_secs.filter(|secs| *secs > 0.0).map(fmt_secs).unwrap_or_default();
    let extra: Vec<String> = [
        (working && !eta.is_empty() && !status.stalled)
            .then(|| tv("shaders.queue.left", &[("time", Arg::Text(eta.clone()))])),
        (!working && !eta.is_empty()).then(|| tv("shaders.status.estimate", &[("time", Arg::Text(eta.clone()))])),
        status.workers.zip(status.threads).filter(|(w, n)| *w != 0.0 && *n != 0.0).map(|(workers, threads)| {
            tv("shaders.queue.memoryLimit", &[("n", Arg::Text(num(workers))), ("max", Arg::Text(num(threads)))])
        }),
    ]
    .into_iter()
    .flatten()
    .collect();
    let long = status.long.map(|key| tv(key, &args)).unwrap_or_else(|| reason.clone());
    let tip = std::iter::once(label.clone())
        .chain(std::iter::once(long))
        .chain(extra)
        .chain(status.note.map(t))
        .chain(mods_note(game).map(t))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" Â· ");
    let counts = row_counts(game, live);
    let percent = if working { status.percent.unwrap_or(0.0) } else { percent_of(counts.done, counts.total) };
    let dot = if queued.is_some() { WARNING } else { tone(status.tone).dot };
    GameWords {
        name,
        label,
        reason,
        tip,
        dot,
        pulsing: working || recorder_busy(game),
        working,
        percent,
        muted: status.tone == ShaderTone::Idle && !working,
        can_compile: can_compile(game, cx.master),
        queued,
    }
}

// Works out a game's words from the stores' current status, job and queue.
pub fn words_for(cx: &Cx, game: &ShaderGameStatus) -> GameWords {
    let context = StatusContext::of(cx);
    let queue = &cx.stores.shaders.queue;
    let entry = queue_entry(queue, &game.game_id);
    let place = waiting_place(queue, &game.game_id);
    game_words(game, cx.stores.shaders.jobs.get(&game.game_id), entry, place, &context)
}

// ------------ The Two Rows On Top ------------
// This PC with the card's short name, and the queue with what it is doing: the stage and how many wait while a game
// compiles (a pulsing dot, amber and still while held), paused, how many wait, or nothing compiling.

// Shortens a GPU name by dropping the brand and trademark marks.
pub fn short_gpu_name(name: &str) -> String {
    let mut short = name.replace("(R)", "").replace("(TM)", "").replace("(tm)", "");
    for brand in ["NVIDIA ", "AMD ", "Intel "] {
        if let Some(rest) = short.strip_prefix(brand) {
            short = rest.to_string();
        }
    }
    short.split_whitespace().collect::<Vec<_>>().join(" ")
}

// Gives the queue row's line and its dot: pulsing while running, amber while held, none when idle.
pub fn queue_line(
    queue: &ShaderQueueState,
    job: Option<&ShaderJob>,
    game: Option<&ShaderGameStatus>,
) -> (String, Option<bool>) {
    let waiting = queue_waiting(queue).len();
    if let Some(item) = queue_head(queue) {
        let progress = head_progress(item, job, queue.paused, game);
        let text = if waiting > 0 {
            tv(
                "shaders.nav.running",
                &[("stage", Arg::Text(progress.stage.clone())), ("n", Arg::Number(waiting as f64))],
            )
        } else {
            progress.stage
        };
        return (text, Some(progress.held));
    }
    let text = if queue.paused {
        t("shaders.queue.paused")
    } else if waiting > 0 {
        tv("shaders.nav.waiting", &[("count", Arg::Number(waiting as f64))])
    } else {
        t("shaders.overview.idleTitle")
    };
    (text, None)
}

struct NavRow {
    node: NodeId,
    name: NodeId,
    dot: NodeId,
    sub: NodeId,
    chevron: NodeId,
    drawn: Option<(String, String, Option<bool>, bool)>,
}

impl NavRow {
    // Plants one of the two top rows with its icon tile, name, dot, line and chevron.
    fn plant(scene: &mut Scene, parent: NodeId, shape: &'static [&'static str]) -> NavRow {
        let padding = Edges::all(8.0);
        let node = put(scene, parent, plain_box(), Style { padding, ..row(12.0) });
        scene.set_input(node, pressable(Focus::Stop, false));
        pick_row(scene, node, false);
        let tile = icon_tile(scene, node, (36.0, 8.0, white(0.05)), Icon { shape, size: 16.0, spin: false });
        scene.set_input(tile, Input { hit: Hit::None, ..Input::default() });
        let words =
            put(scene, node, Content::Group, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(3.0) });
        let name = put(scene, words, plain_text(), grown());
        let sub_row = put(scene, words, Content::Group, Style { min: (Dim::Px(0.0), Dim::Auto), ..row(6.0) });
        let dot = status_dot(scene, sub_row, white(1.0));
        let sub = put(scene, sub_row, plain_text(), Style { grow: 1.0, ..grown() });
        let chevron = plant_icon(scene, node, Icon { shape: CHEVRON_RIGHT, size: 16.0, spin: false }, white(0.4));
        NavRow { node, name, dot, sub, chevron, drawn: None }
    }

    // Redraws a top row's name, line, dot and picked look only when something changed.
    fn set(&mut self, scene: &mut Scene, name: &str, sub: &str, dot: Option<bool>, picked: bool) {
        let wanted = (name.to_string(), sub.to_string(), dot, picked);
        if self.drawn.as_ref() == Some(&wanted) {
            return;
        }
        let was = self.drawn.as_ref().map(|drawn| drawn.2);
        scene.set_content(self.name, line(name, 13.5, 600, white(1.0)));
        scene.set_content(self.sub, micro(sub, white(0.55)));
        let shade = if dot == Some(true) { AMBER_300 } else { white(1.0) };
        scene.set_content(self.dot, Content::Box(plate(shade, None, 3.5)));
        scene.set_style(
            self.dot,
            shown(Style { size: (Dim::Px(7.0), Dim::Px(7.0)), shrink: 0.0, ..flow() }, dot.is_some()),
        );
        if was != Some(dot) {
            set_pulse(scene, self.dot, dot == Some(false));
        }
        let ink = if picked { white(0.7) } else { white(0.4) };
        scene.set_content(self.chevron, Content::Path(glyph_path(CHEVRON_RIGHT, ink)));
        pick_row(scene, self.node, picked);
        let access = Access { current: picked, description: Some(sub.to_string()), ..Access::new(Role::Button, name) };
        scene.set_access(self.node, access);
        self.drawn = Some(wanted);
    }
}

// ------------ Summary ------------
// How many games are up to date over the four groups as one bar, and Add all ready while games are ready and the
// queue is empty.

// Gives the summary bar's four bucket parts and a label naming the buckets that have games.
pub fn bucket_parts(counts: &LibraryCounts) -> (Vec<ChartPart>, String) {
    let parts = LIBRARY_BUCKETS
        .iter()
        .map(|b| ChartPart { key: b.as_str().to_string(), value: counts.of(*b) as f64, color: bucket_color(*b) })
        .collect();
    let named =
        |bucket| t(&format!("shaders.buckets.{}", crate::views::shader_data::LibraryBucket::as_str(bucket)));
    let label = LIBRARY_BUCKETS
        .iter()
        .filter(|b| counts.of(**b) > 0)
        .map(|b| format!("{} {}", counts.of(*b), named(*b)))
        .collect::<Vec<_>>()
        .join(", ");
    (parts, label)
}

// Gives how many games are up to date out of the total.
pub fn up_to_date(counts: &LibraryCounts, total: usize) -> String {
    tv(
        "shaders.overview.ofTotal",
        &[("n", Arg::Text(num(counts.current as f64))), ("total", Arg::Text(num(total as f64)))],
    )
}

// Builds the accent Add all ready button with the ready count.
fn add_ready_props(n: usize) -> ButtonProps {
    let label = tv("shaders.library.addReady", &[("count", Arg::Number(n as f64))]);
    ButtonProps { label, size: Size::Sm, icon: glyph(PLUS, 14.0), variant: Variant::Accent, ..ButtonProps::default() }
}

struct Summary {
    stat: NodeId,
    caption: NodeId,
    slot: NodeId,
    add: ActionButton,
    bar: StackBar,
    shows: bool,
}

impl Summary {
    // Plants the summary with its up to date number, caption, hidden Add all ready button and bar.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<Summary> {
        let scene = cx.scene()?;
        let padding = ruled(Edges { top: 14.0, right: 14.0, bottom: 12.0, left: 14.0 }, true, false);
        let node = put(scene, parent, Content::Box(rule(true, false, white(0.0))), Style { padding, ..column(10.0) });
        let line_style = Style {
            align: Align::Center,
            justify: Align::Between,
            gap: (12.0, 0.0),
            min: (Dim::Auto, Dim::Px(34.0)),
            ..flow()
        };
        let top = put(scene, node, Content::Group, line_style);
        let words = put(scene, top, Content::Group, Style { align: Align::Baseline, gap: (7.0, 0.0), ..grown() });
        let stat = put(scene, words, plain_text(), flow());
        let caption = put(scene, words, plain_text(), grown());
        let slot = put(scene, top, Content::Group, shown(flow(), false));
        let add = ActionButton::plant(cx, slot, add_ready_props(0));
        let bar = StackBar::plant(cx, node);
        Some(Summary { stat, caption, slot, add, bar, shows: false })
    }

    // Updates the summary bar and shows Add all ready only while games are ready and the queue is empty.
    fn update(&mut self, cx: &mut Cx, games: &[ShaderGameStatus], on: bool) {
        let counts = library_counts(games, on);
        let (parts, label) = bucket_parts(&counts);
        self.bar.set(cx, parts, games.len() as f64, &label);
        let queue = &cx.stores.shaders.queue;
        let ready = addable_games(games, queue, on).len();
        self.shows = ready > 0 && queue.items.is_empty();
        self.add.set(cx, add_ready_props(ready));
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.stat, stat(&up_to_date(&counts, games.len())));
        scene.set_content(self.caption, micro(&t("shaders.overview.gamesUpToDate"), white(0.55)));
        scene.set_style(self.slot, shown(flow(), self.shows));
    }

    // Adds every ready game to the queue when Add all ready is pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.shows && self.add.event(cx, event).is_some() {
            add_ready(cx);
            return true;
        }
        false
    }
}

// ------------ A Game Row ------------
// Icon, name and one status line with the full story in its tooltip, and a 3 px meter while it works.
// Stop shows while working, else Add to queue when free, and Compile on every other row, off when it cannot compile.

// Builds a row's compact Compile button, disabled when the game cannot compile.
fn compile_props(name: &str, enabled: bool) -> ButtonProps {
    ButtonProps {
        label: t("shaders.row.compile"),
        size: Size::Compact,
        disabled: !enabled,
        aria: Some(tv("shaders.row.compileFor", &[game_arg(name)])),
        ..ButtonProps::default()
    }
}

// Builds a row's compact Stop button.
fn stop_props(name: &str) -> ButtonProps {
    let aria = Some(tv("shaders.row.stopFor", &[game_arg(name)]));
    ButtonProps { label: t("shaders.row.stop"), size: Size::Compact, aria, ..ButtonProps::default() }
}

// Builds a row's Add to queue icon button with its tooltip.
fn add_props(name: &str) -> IconButtonProps {
    IconButtonProps {
        label: tv("shaders.row.queueFor", &[game_arg(name)]),
        tip: Some(t("shaders.row.addToQueue")),
        icon: glyph(PLUS, 14.0),
        look: icon_look(),
        ..IconButtonProps::default()
    }
}

struct GameRow {
    id: String,
    node: NodeId,
    main: NodeId,
    icon: GameIcon,
    name: NodeId,
    hint: Hint,
    dot: NodeId,
    label: NodeId,
    meter: NodeId,
    fill: LiveFill,
    slots: [NodeId; 3],
    stop: ActionButton,
    add: IconButton,
    compile: ActionButton,
    drawn: Option<(GameWords, bool)>,
}

impl GameRow {
    // Plants a game row with its icon, name, status line, meter and three button slots.
    fn plant(cx: &mut Cx, parent: NodeId, id: &str) -> Option<GameRow> {
        let scene = cx.scene()?;
        let padding = Edges { top: 7.0, right: 8.0, bottom: 7.0, left: 8.0 };
        let node = put(scene, parent, plain_box(), Style { padding, ..row(4.0) });
        scene.set_input(node, pressable(Focus::Stop, false));
        pick_row(scene, node, false);
        let margin = Edges { right: Dim::Px(6.0), ..Edges::all(Dim::Px(0.0)) };
        let main =
            put(scene, node, Content::Group, Style { grow: 1.0, margin, min: (Dim::Px(0.0), Dim::Auto), ..row(12.0) });
        let icon = GameIcon::plant(cx, main, id, 36.0, false);
        let scene = cx.scene()?;
        let words =
            put(scene, main, Content::Group, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(4.0) });
        let name = put(scene, words, plain_text(), grown());
        let hint = Hint::plant(cx, words, HintProps { tip: None, placement: Placement::Right, wrap: Some(WRAPPED) });
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { align: Align::Center, gap: (6.0, 0.0), ..grown() });
        scene.set_input(hint.node, Input { hit: Hit::Box, cursor: Cursor::Pointer, ..Input::default() });
        let dot = status_dot(scene, hint.node, white(0.35));
        let label = put(scene, hint.node, plain_text(), Style { grow: 1.0, ..grown() });
        let meter = put(scene, words, Content::Group, shown(column(0.0), false));
        let bar = track(scene, meter, 3.0);
        let fill = LiveFill::plant(cx, bar, 3.0, FillProps::default());
        let scene = cx.scene()?;
        let slots = [(); 3].map(|()| put(scene, node, Content::Group, shown(flow(), false)));
        let name_of = shader_game_name(id);
        let stop = ActionButton::plant(cx, slots[0], stop_props(&name_of));
        let add = IconButton::plant(cx, slots[1], add_props(&name_of));
        let compile = ActionButton::plant(cx, slots[2], compile_props(&name_of, false));
        let id = id.to_string();
        Some(GameRow {
            id,
            node,
            main,
            icon,
            name,
            hint,
            dot,
            label,
            meter,
            fill,
            slots,
            stop,
            add,
            compile,
            drawn: None,
        })
    }

    // Redraws a game row from its words and shows only the buttons that apply right now.
    fn update(&mut self, cx: &mut Cx, words: GameWords, picked: bool) {
        self.icon.set(cx, &self.id.clone(), false);
        let fill = FillProps { value: words.percent, shimmer: false, color: None };
        self.fill.set(cx, 3.0, fill);
        self.hint.set(cx, HintProps { tip: Some(words.tip.clone()), placement: Placement::Right, wrap: Some(WRAPPED) });
        self.stop.set(cx, stop_props(&words.name));
        self.add.set(cx, add_props(&words.name));
        self.compile.set(cx, compile_props(&words.name, words.can_compile));
        let wanted = (words, picked);
        if self.drawn.as_ref() == Some(&wanted) {
            return;
        }
        let was = self.drawn.as_ref().map(|(drawn, _)| drawn.pulsing);
        let (words, picked) = wanted;
        let Some(scene) = cx.scene() else {
            return;
        };
        pick_row(scene, self.node, picked);
        scene.set(self.main, Property::Opacity, if words.muted { 0.6 } else { 1.0 });
        scene.set_content(self.name, line(&words.name, 13.5, 600, white(1.0)));
        scene.set_content(self.dot, Content::Box(plate(words.dot, None, 3.5)));
        if was != Some(words.pulsing) {
            set_pulse(scene, self.dot, words.pulsing);
        }
        scene.set_content(self.label, micro(&words.label, white(0.85)));
        scene.set_style(self.meter, shown(column(0.0), words.working));
        let shows = [words.working, !words.working && words.can_compile && words.queued.is_none(), !words.working];
        for (slot, on) in self.slots.iter().zip(shows) {
            scene.set_style(*slot, shown(flow(), on));
        }
        let value = Value::Text(words.label.clone());
        let access = Access { current: picked, value: Some(value), ..Access::new(Role::Button, &words.name) };
        scene.set_access(self.node, access);
        self.drawn = Some((words, picked));
    }

    // Tells whether a node is the row itself or its status line.
    fn owns(&self, node: NodeId) -> bool {
        node == self.node || node == self.hint.node
    }

    // Handles a row's buttons and tells whether the row was picked, false when a button took it.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<bool> {
        self.icon.event(cx, event);
        self.fill.event(cx, event);
        self.hint.event(cx, event);
        let (working, can) =
            self.drawn.as_ref().map_or((false, false), |(words, _)| (words.working, words.can_compile));
        if working && self.stop.event(cx, event).is_some() {
            remove_from_queue(cx, &self.id);
            return Some(false);
        }
        if !working && self.add.event(cx, event).is_some() {
            add_to_queue(cx, &self.id);
            return Some(false);
        }
        if !working && can && self.compile.event(cx, event).is_some() {
            compile_now(cx, &self.id);
            return Some(false);
        }
        let picked = match event {
            Event::Click { node, .. } => self.owns(*node),
            _ => activated(cx, self.node, event),
        };
        picked.then_some(true)
    }
}

// ------------ The Column ------------
// One group box at most 380 px wide: the two rows, the summary, then the games in today's order (ready games first)
// scrolling on their own.

pub struct Navigator {
    pub node: NodeId,
    pc: NavRow,
    queue: NavRow,
    summary: Option<Summary>,
    list: NodeId,
    rows: Vec<GameRow>,
    picked: Pick,
}

impl Navigator {
    // Plants the navigator with the two top rows, the summary and the scrolling game list.
    pub fn plant(cx: &mut Cx, parent: NodeId, picked: Pick) -> Option<Navigator> {
        let scene = cx.scene()?;
        let node = pane(scene, parent, &t("shaders.nav.label"));
        let min = (Dim::Px(300.0), Dim::Px(0.0));
        let style = Style { direction: Direction::Column, shrink: 1.0, basis: Dim::Px(380.0), min, ..flow() };
        scene.set_style(node, style);
        let top = put(scene, node, Content::Group, Style { padding: Edges::all(6.0), ..column(2.0) });
        let pc = NavRow::plant(scene, top, CPU);
        let queue = NavRow::plant(scene, top, ZAP);
        let summary = Summary::plant(cx, node);
        let scene = cx.scene()?;
        let list = scene.add(node, Content::Scroll(LIST));
        let padding = Edges { top: 0.0, right: 6.0, bottom: 12.0, left: 6.0 };
        let list_style =
            Style { grow: 1.0, basis: Dim::Pct(0.0), min: (Dim::Auto, Dim::Px(0.0)), padding, ..column(2.0) };
        scene.set_style(list, list_style);
        let mut nav = Navigator { node, pc, queue, summary, list, rows: Vec::new(), picked };
        nav.update(cx);
        Some(nav)
    }

    // Marks another row as picked and redraws the column.
    pub fn pick(&mut self, cx: &mut Cx, picked: Pick) {
        self.picked = picked;
        self.update(cx);
    }

    // Redraws the top rows, summary and game rows from the current overview and queue.
    pub fn update(&mut self, cx: &mut Cx) {
        let Some(overview) = cx.stores.shaders.overview.clone() else {
            return;
        };
        let on = master(&cx.stores.settings.values);
        let queue = cx.stores.shaders.queue.clone();
        let head = queue_head(&queue).map(|item| item.game_id.clone());
        let head_job = head.as_ref().and_then(|id| cx.stores.shaders.jobs.get(id));
        let head_game = head.as_ref().and_then(|id| overview.games.iter().find(|game| game.game_id == *id));
        let (queue_text, queue_dot) = queue_line(&queue, head_job, head_game);
        let gpu = overview.gpu.as_ref().map(|gpu| short_gpu_name(&gpu.name)).unwrap_or_default();
        let picked = self.picked.clone();
        if let Some(scene) = cx.scene() {
            self.pc.set(scene, &t("shaders.nav.thisPc"), &gpu, None, picked == Pick::ThisPc);
            self.queue.set(scene, &t("shaders.nav.queue"), &queue_text, queue_dot, picked == Pick::Queue);
        }
        if let Some(summary) = self.summary.as_mut() {
            summary.update(cx, &overview.games, on);
        }
        let sections = section_games(&overview.games, shader_game_name, on);
        let list: Vec<ShaderGameStatus> =
            sections.ready.iter().chain(sections.other.iter()).map(|g| (*g).clone()).collect();
        self.place_rows(cx, &list);
        for (row, game) in self.rows.iter_mut().zip(&list) {
            let words = words_for(cx, game);
            row.update(cx, words, picked == Pick::Game(game.game_id.clone()));
        }
    }

    // Keeps the rows of games still listed, plants new ones and puts them in the list's order.
    fn place_rows(&mut self, cx: &mut Cx, list: &[ShaderGameStatus]) {
        let mut kept: Vec<GameRow> = Vec::new();
        for row in self.rows.drain(..) {
            if list.iter().any(|game| game.game_id == row.id) {
                kept.push(row);
            } else if let Some(scene) = cx.scene() {
                scene.remove(row.node);
            }
        }
        for game in list {
            match kept.iter().position(|row| row.id == game.game_id) {
                Some(at) => self.rows.push(kept.remove(at)),
                None => self.rows.extend(GameRow::plant(cx, self.list, &game.game_id)),
            }
        }
        if let Some(scene) = cx.scene() {
            for (index, row) in self.rows.iter().enumerate() {
                scene.reorder(row.node, index);
            }
        }
    }

    // Tells which row the user picked, or nothing when no row was picked.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Pick> {
        if self.summary.as_mut().is_some_and(|summary| summary.event(cx, event)) {
            return None;
        }
        if activated(cx, self.pc.node, event) {
            return Some(Pick::ThisPc);
        }
        if activated(cx, self.queue.node, event) {
            return Some(Pick::Queue);
        }
        let mut picked = None;
        for row in self.rows.iter_mut() {
            if row.event(cx, event) == Some(true) {
                picked = Some(Pick::Game(row.id.clone()));
            }
        }
        picked
    }
}

// ------------ Shader Cards ------------
// The pieces the Shaders page shares: the group boxes, the text sizes, the status colours, game icons, the live
// progress fill, link buttons and the selectable rows of the navigator.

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
    label(text, super::sans(size, weight), color)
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
    (look.wrap, look.line_height) = (Some(100_000.0), super::LEADING_SNUG);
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
    let mut look = label(text, super::display(18.0, 600), white(1.0));
    (look.line_height, look.trim) = (super::LEADING_TIGHT, Trim::Ellipsis);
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
        radius: super::RADIUS_TILE,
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
        crate::views::widgets::activated(cx, self.node, event).then_some(())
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
    let node = scene.add(parent, Content::Box(BoxLook { radius, ..super::progress_track() }));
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
    let fill = color.map_or_else(super::progress_fill, Fill::Solid);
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

// ------------ Shader Actions ------------
// Everything the Shaders page asks the backend to do, with confirm dialogs for recording, clearing and deleting.
// Settings and clearing refresh the overview after, queue changes wait for the queue event, a reorder shows at once.

// ------------ The Overview Read ------------
// Each read is numbered; only the newest one may set the overview or say the page failed to load, and either change
// marks the shaders bit so the views redraw.

#[derive(Default)]
pub struct Fetch {
    latest: u64,
    pub failed: bool,
}

// Reads the shader overview and stores it only when this is still the newest read, then calls back.
pub fn refresh(cx: &mut Cx, fresh: bool, then: impl FnOnce(&mut Cx, Option<&ShaderOverview>) + 'static) {
    let fetch = cx.ui.slot::<Fetch>();
    fetch.latest += 1;
    let request = fetch.latest;
    let requested_at = now_ms();
    get_shader_overview(cx, fresh, move |cx, _, next| {
        let fetch = cx.ui.slot::<Fetch>();
        if fetch.latest == request {
            let failed = next.is_none();
            if fetch.failed != failed {
                fetch.failed = failed;
                cx.stores.changed.insert(Changed::SHADERS);
            }
            if let Some(overview) = next.clone() {
                if cx.stores.shaders.set_overview(overview, requested_at) {
                    cx.stores.changed.insert(Changed::SHADERS);
                }
            }
        }
        then(cx, next.as_ref());
    });
}

// Reads the shader overview again without forcing a fresh scan.
fn then_refresh(cx: &mut Cx) {
    refresh(cx, false, |_, _| {});
}

// ------------ Compiling ------------

// Asks the backend to compile one game's shaders right away.
pub fn compile_now(cx: &mut Cx, game_id: &str) {
    compile_shaders(cx, vec![game_id.to_string()], |_, _, _| {});
}

// Adds one game to the shader compile queue.
pub fn add_to_queue(cx: &mut Cx, game_id: &str) {
    add_to_shader_queue(cx, vec![game_id.to_string()], |_, _, _| {});
}

// Adds every game whose shaders are ready to compile to the queue.
pub fn add_ready(cx: &mut Cx) {
    add_ready_shaders(cx, |_, _, _| {});
}

// ------------ A Game's Own Settings ------------

// Saves one of a game's own shader settings and reads the overview again.
fn set_game(cx: &mut Cx, game_id: &str, key: &str, value: serde_json::Value) {
    set_config_value(cx, &format!("games.{game_id}.{key}"), value, |cx, _, _| then_refresh(cx));
}

// Turns shader pre-compilation on or off for a game.
pub fn set_enabled(cx: &mut Cx, game_id: &str, on: bool) {
    set_game(cx, game_id, "shaderPrecompile", json!(on));
}

// Gives the game name argument the confirm dialogs use.
fn game_var(game_id: &str) -> [(&'static str, Arg); 1] {
    [("game", Arg::Text(shader_game_name(game_id)))]
}

// Turns recording off at once, or asks the user to confirm before turning it on.
pub fn set_record(cx: &mut Cx, game_id: &str, on: bool) {
    let id = game_id.to_string();
    if !on {
        return set_game(cx, &id, "shaderRecord", json!(false));
    }
    let vendor = cx.stores.shaders.overview.as_ref().and_then(|overview| overview.gpu.as_ref()).map(|gpu| gpu.vendor);
    let message = record_consent_key(&cx.stores.settings.values, vendor);
    let confirm = Confirm {
        title: tv("shaders.record.confirmTitle", &game_var(game_id)),
        message: tv(message, &game_var(game_id)),
        confirm_label: Some(t("shaders.record.confirm")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(move |cx, _| set_game(cx, &id, "shaderRecord", json!(true))),
    };
    open_confirm(cx.stores, confirm);
}

// Asks the user to confirm, then clears a game's compiled shaders and reads the overview again.
pub fn clear(cx: &mut Cx, game_id: &str) {
    let id = game_id.to_string();
    let confirm = Confirm {
        title: tv("shaders.row.clearConfirmTitle", &game_var(game_id)),
        message: tv("shaders.row.clearConfirmMessage", &game_var(game_id)),
        confirm_label: Some(t("shaders.row.clear")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(move |cx, _| clear_shaders(cx, &id, |cx, _, _| then_refresh(cx))),
    };
    open_confirm(cx.stores, confirm);
}

// Asks the user to confirm, then deletes a game's shader recording and reads the overview again.
pub fn delete_recording(cx: &mut Cx, game_id: &str) {
    let id = game_id.to_string();
    let confirm = Confirm {
        title: tv("shaders.record.deleteConfirmTitle", &game_var(game_id)),
        message: tv("shaders.record.deleteConfirmMessage", &game_var(game_id)),
        confirm_label: Some(t("shaders.record.delete")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(move |cx, _| delete_shader_recording(cx, &id, |cx, _, _| then_refresh(cx))),
    };
    open_confirm(cx.stores, confirm);
}

// ------------ The Queue ------------

// Asks the backend to start the compile queue.
pub fn start_queue(cx: &mut Cx) {
    start_shader_queue(cx, |_, _, _| {});
}

// Pauses or resumes the compile queue.
pub fn pause_queue(cx: &mut Cx, paused: bool) {
    pause_shader_queue(cx, paused, |_, _, _| {});
}

// Empties the whole compile queue.
pub fn clear_queue(cx: &mut Cx) {
    clear_shader_queue(cx, None, |_, _, _| {});
}

// Takes one game out of the compile queue.
pub fn remove_from_queue(cx: &mut Cx, game_id: &str) {
    remove_from_shader_queue(cx, game_id, |_, _, _| {});
}

// Shows the queue in its new order right away and sends the order to the backend.
pub fn order_queue(cx: &mut Cx, game_ids: Vec<String>) {
    let ordered = ordered_queue(&cx.stores.shaders.queue, &game_ids);
    if cx.stores.shaders.set_queue(ordered) {
        cx.stores.changed.insert(Changed::SHADERS);
    }
    order_shader_queue(cx, game_ids, |_, _, _| {});
}

// ------------ Shader Panes ------------
// The Overview's right pane for whatever the navigator picked: a game, This PC or the compile queue, and the two
// chart shapes they draw.

// ------------ Shader Game ------------
// The right pane while a game is picked: its name and status with Add to queue and Compile now (Stop while it
// works), how much is compiled, how long it takes and its cache, its two switches, and when it last compiled with Clear.

// ------------ Words ------------
// The tiles' numbers, the recording switch's short line, and the footer: when it last compiled, or how the last
// compile ended when it failed or was stopped.

#[derive(Clone, Debug, PartialEq)]
pub struct StatWords {
    pub percent: f64,
    pub shown: String,
    pub counts: String,
    pub takes: String,
    pub cache: String,
}

// Gives the tiles' words: percent compiled, pipeline counts, time it takes and cache size, or dashes.
pub fn stat_words(game: &ShaderGameStatus, job: Option<&ShaderJob>) -> StatWords {
    let counts = row_counts(game, job.or(game.job.as_ref()));
    let percent = percent_of(counts.done, counts.total);
    let (shown, counted) = if counts.total > 0.0 {
        let vars = [
            ("count", Arg::Number(counts.total)),
            ("done", Arg::Text(num(counts.done))),
            ("n", Arg::Text(num(counts.total))),
        ];
        (format!("{}%", percent.floor()), tv("shaders.game.pipelines", &vars))
    } else {
        ("–".to_string(), t("shaders.games.nothingToCompile"))
    };
    let takes = game.estimate_secs.filter(|secs| *secs > 0.0).map(fmt_secs).unwrap_or_else(|| "–".to_string());
    let bytes = driver_bytes(game);
    let cache = if bytes > 0.0 { fmt_bytes(bytes) } else { "–".to_string() };
    StatWords { percent, shown, counts: counted, takes, cache }
}

// Builds the count arguments for a translated count line.
fn counted(n: f64) -> [(&'static str, Arg); 2] {
    [("count", Arg::Number(n)), ("n", Arg::Text(num(n)))]
}

// Gives the recording switch's line from the recorder's state, a block, the size limit or what is saved.
pub fn record_line(game: &ShaderGameStatus, name: &str, limit_mb: f64) -> String {
    let named = [game_arg(name)];
    match game.recorder.as_ref().map(|recorder| (recorder, recorder.phase)) {
        Some((recorder, ShaderRecorderPhase::Recording)) => {
            return tv("shaders.record.live", &counted(recorder.new_shaders))
        }
        Some((
            _,
            phase @ (ShaderRecorderPhase::Waiting | ShaderRecorderPhase::Attaching | ShaderRecorderPhase::Attached),
        )) => {
            return tv(&format!("shaders.record.phase.{}", phase.as_str()), &named);
        }
        Some((_, ShaderRecorderPhase::Full)) => return t("shaders.record.paused"),
        Some((recorder, ShaderRecorderPhase::Failed)) if recorder.hooked => return t("shaders.record.failedRecording"),
        Some((_, ShaderRecorderPhase::Failed)) => return tv("shaders.record.failedAttach", &named),
        _ => {}
    }
    if let Some(block) = game.record_block {
        return tv(&format!("shaders.record.block.{}", block.as_str()), &named);
    }
    if !game.record_enabled {
        return tv("shaders.record.off", &named);
    }
    if game.recorder_missed {
        return tv("shaders.record.failedAttach", &named);
    }
    if record_limit_reached(game, limit_mb) {
        return tv("shaders.record.full", &[("size", Arg::Text(record_limit_text(limit_mb)))]);
    }
    if game.recorded > 0.0 {
        tv("shaders.record.saved", &counted(game.recorded))
    } else {
        tv("shaders.record.onEmpty", &named)
    }
}

// Tells how the game's newest finished compile ended, only when it failed or was stopped.
pub fn last_ending(finished: &[ShaderFinishedItem], game_id: &str) -> Option<String> {
    let latest = finished.iter().filter(|item| item.game_id == game_id).fold(
        None,
        |latest: Option<&ShaderFinishedItem>, item| match latest {
            Some(latest) if item.at_ms <= latest.at_ms => Some(latest),
            _ => Some(item),
        },
    )?;
    matches!(latest.outcome, ShaderOutcome::Failed | ShaderOutcome::Stopped).then(|| {
        let note = finished_note(latest);
        tv(note.key, &note.vars)
    })
}

// Gives the footer line and whether it warns: a failed or stopped ending, or when it last compiled.
pub fn foot_words(game: &ShaderGameStatus, finished: &[ShaderFinishedItem], now: f64) -> (String, bool) {
    if let Some(ending) = last_ending(finished, &game.game_id) {
        return (ending, true);
    }
    let at = game.last_compile.as_ref().and_then(|last| last.at_ms).or(game.last_compile_ms).filter(|at| *at > 0.0);
    match at {
        Some(at) => (tv("shaders.game.lastCompiled", &[("time", Arg::Text(fmt_rel_time(at, now)))]), false),
        None => (t("shaders.compile.never"), false),
    }
}

// ------------ Header ------------
// The 56 px icon, the name and status line, and Add to queue or its place, Compile now, or Stop while it works.
// Each button is planted once and only shown while it applies, so it keeps its focus while its words change.

// Builds the Add to queue button for the named game.
fn pane_add_props(name: &str) -> ButtonProps {
    let aria = Some(tv("shaders.row.queueFor", &[game_arg(name)]));
    ButtonProps { label: t("shaders.row.addToQueue"), icon: glyph(PLUS, 14.0), aria, ..ButtonProps::default() }
}

// Builds the accent Compile now button, disabled when the game cannot compile.
fn pane_compile_props(name: &str, enabled: bool) -> ButtonProps {
    ButtonProps {
        label: t("shaders.row.compileNow"),
        variant: Variant::Accent,
        icon: glyph(ZAP, 14.0),
        disabled: !enabled,
        aria: Some(tv("shaders.row.compileFor", &[game_arg(name)])),
        ..ButtonProps::default()
    }
}

// Builds the Stop button for the named game.
fn pane_stop_props(name: &str) -> ButtonProps {
    let aria = Some(tv("shaders.row.stopFor", &[game_arg(name)]));
    ButtonProps { label: t("shaders.row.stop"), aria, ..ButtonProps::default() }
}

struct PaneHeader {
    icon: GameIcon,
    name: NodeId,
    dot: NodeId,
    label: NodeId,
    sep: NodeId,
    reason: NodeId,
    slots: [NodeId; 4],
    queued: NodeId,
    add: ActionButton,
    compile: ActionButton,
    stop: ActionButton,
    pulsing: Option<bool>,
}

impl PaneHeader {
    // Plants the header's icon, name, status line and all four button slots.
    fn plant(cx: &mut Cx, parent: NodeId, id: &str) -> Option<PaneHeader> {
        let scene = cx.scene()?;
        let node =
            put(scene, parent, Content::Group, Style { wrap: true, align: Align::Center, gap: (16.0, 12.0), ..flow() });
        let icon = GameIcon::plant(cx, node, id, 56.0, false);
        let scene = cx.scene()?;
        let info =
            Style { grow: 1.0, shrink: 1.0, basis: Dim::Px(200.0), min: (Dim::Px(0.0), Dim::Auto), ..column(5.0) };
        let info = put(scene, node, Content::Group, info);
        let name = put(scene, info, plain_text(), grown());
        let status = put(scene, info, Content::Group, Style { min: (Dim::Px(0.0), Dim::Auto), ..row(7.0) });
        let dot = status_dot(scene, status, white(0.35));
        let label = put(scene, status, plain_text(), Style { shrink: 0.0, ..flow() });
        let sep = put(scene, status, Content::Text(words("·", 12.5, 400, white(0.2))), Style { shrink: 0.0, ..flow() });
        let reason = put(scene, status, plain_text(), Style { grow: 1.0, ..grown() });
        let buttons = put(scene, node, Content::Group, Style { shrink: 0.0, ..row(8.0) });
        let slots = [(); 4].map(|()| put(scene, buttons, Content::Group, shown(flow(), false)));
        let queued = put(scene, slots[0], plain_text(), flow());
        let name_of = crate::views::shader_data::shader_game_name(id);
        let add = ActionButton::plant(cx, slots[1], pane_add_props(&name_of));
        let compile = ActionButton::plant(cx, slots[2], pane_compile_props(&name_of, false));
        let stop = ActionButton::plant(cx, slots[3], pane_stop_props(&name_of));
        Some(PaneHeader { icon, name, dot, label, sep, reason, slots, queued, add, compile, stop, pulsing: None })
    }

    // Updates the header's words and dot, and shows only the buttons that apply right now.
    fn update(&mut self, cx: &mut Cx, id: &str, words_of: &GameWords) {
        self.icon.set(cx, id, false);
        self.add.set(cx, pane_add_props(&words_of.name));
        self.compile.set(cx, pane_compile_props(&words_of.name, words_of.can_compile));
        self.stop.set(cx, pane_stop_props(&words_of.name));
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.name, heading(&words_of.name));
        scene.set_access(self.name, Access::new(Role::Heading(2), &words_of.name));
        scene.set_content(self.dot, Content::Box(plate(words_of.dot, None, 3.5)));
        if self.pulsing != Some(words_of.pulsing) {
            set_pulse(scene, self.dot, words_of.pulsing);
            self.pulsing = Some(words_of.pulsing);
        }
        scene.set_content(self.label, Content::Text(words(&words_of.label, 12.5, 500, white(1.0))));
        let mut reason = words(&words_of.reason, 12.5, 400, white(0.7));
        reason.trim = peebify_ui::runs::Trim::Ellipsis;
        scene.set_content(self.reason, Content::Text(reason));
        let told = !words_of.reason.is_empty();
        scene.set_style(self.sep, shown(Style { shrink: 0.0, ..flow() }, told));
        scene.set_style(self.reason, shown(Style { grow: 1.0, ..grown() }, told));
        let position = words_of.queued.unwrap_or(0) as f64;
        let queued_words = tv("shaders.row.inQueueAt", &[("position", Arg::Number(position))]);
        scene.set_content(self.queued, Content::Text(words(&queued_words, 12.5, 400, white(0.7))));
        let working = words_of.working;
        let shows = [
            words_of.queued.is_some() && !working,
            words_of.queued.is_none() && words_of.can_compile && !working,
            !working,
            working,
        ];
        for (slot, on) in self.slots.iter().zip(shows) {
            scene.set_style(*slot, shown(flow(), on));
        }
    }

    // Queues, compiles or stops the game when its button is pressed, telling whether one was.
    fn event(&mut self, cx: &mut Cx, event: &Event, id: &str) -> bool {
        self.icon.event(cx, event);
        if self.add.event(cx, event).is_some() {
            add_to_queue(cx, id);
        } else if self.compile.event(cx, event).is_some() {
            compile_now(cx, id);
        } else if self.stop.event(cx, event).is_some() {
            remove_from_queue(cx, id);
        } else {
            return false;
        }
        true
    }
}

// ------------ Tiles ------------
// One group box with three tiles: Compiled (the big percent, the pipelines and an 8 px meter), Takes and Cache.

struct Tiles {
    percent: NodeId,
    counts: NodeId,
    bar: NodeId,
    fill: LiveFill,
    takes: NodeId,
    cache_hint: Hint,
    cache: NodeId,
    labels: [NodeId; 3],
}

// Plants one stat tile, ruled on its left unless it is the first.
fn tile(scene: &mut Scene, parent: NodeId, grow: f32, first: bool) -> NodeId {
    let padding = Edges { top: 18.0, right: 20.0, bottom: 18.0, left: if first { 20.0 } else { 21.0 } };
    let style =
        Style { grow, shrink: 1.0, basis: Dim::Px(0.0), padding, min: (Dim::Px(0.0), Dim::Auto), ..column(12.0) };
    let look = if first { Content::Group } else { Content::Box(rule_left()) };
    put(scene, parent, look, style)
}

impl Tiles {
    // Plants the Compiled, Takes and Cache tiles with the meter and the cache tooltip.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<Tiles> {
        let scene = cx.scene()?;
        let group = pane(scene, parent, &t("shaders.game.compiled"));
        scene.set_style(group, Style { direction: Direction::Row, padding: Edges::all(1.0), ..grown() });
        let first = tile(scene, group, 1.5, true);
        let label_one = put(scene, first, plain_text(), grown());
        let line =
            put(scene, first, Content::Group, Style { wrap: true, align: Align::Baseline, gap: (10.0, 4.0), ..flow() });
        let percent = put(scene, line, plain_text(), flow());
        let counts = put(scene, line, plain_text(), grown());
        let bar = track(scene, first, 8.0);
        let fill = LiveFill::plant(cx, bar, 8.0, FillProps::default());
        let scene = cx.scene()?;
        let second = tile(scene, group, 1.0, false);
        let label_two = put(scene, second, plain_text(), grown());
        let takes = put(scene, second, plain_text(), flow());
        let third = tile(scene, group, 1.0, false);
        let label_three = put(scene, third, plain_text(), grown());
        let cache_hint = Hint::plant(cx, third, HintProps::default());
        let scene = cx.scene()?;
        scene.set_style(cache_hint.node, Style { align: Align::Start, ..flow() });
        let cache = put(scene, cache_hint.node, plain_text(), flow());
        let labels = [label_one, label_two, label_three];
        Some(Tiles { percent, counts, bar, fill, takes, cache_hint, cache, labels })
    }

    // Updates the tiles' numbers, the meter and the Windows cache part in the tooltip.
    fn update(&mut self, cx: &mut Cx, game: &ShaderGameStatus, stats: &StatWords, working: bool, name: &str) {
        self.fill.set(cx, 8.0, FillProps { value: stats.percent, shimmer: working, color: None });
        let tip = game
            .windows_cache_bytes
            .filter(|bytes| *bytes != 0.0)
            .map(|bytes| tv("shaders.overview.windowsPart", &[("size", Arg::Text(fmt_bytes(bytes)))]));
        self.cache_hint.set(cx, HintProps { tip, ..HintProps::default() });
        let Some(scene) = cx.scene() else {
            return;
        };
        for (node, key) in self.labels.iter().zip(["shaders.game.compiled", "shaders.game.takes", "shaders.game.cache"])
        {
            scene.set_content(*node, micro(&t(key), white(0.55)));
        }
        scene.set_content(self.percent, hero(&stats.shown));
        scene.set_content(self.counts, micro(&stats.counts, white(0.55)));
        let value = Value::Number { now: stats.percent.round(), min: 0.0, max: 100.0, step: 1.0 };
        let bar_name = tv("shaders.row.progress", &[game_arg(name)]);
        scene.set_access(self.bar, Access { value: Some(value), ..Access::new(Role::ProgressBar, &bar_name) });
        scene.set_content(self.takes, hero(&stats.takes));
        scene.set_content(self.cache, hero(&stats.cache));
    }

    // Passes events to the meter's fill and the cache tooltip.
    fn event(&mut self, cx: &mut Cx, event: &Event) {
        self.fill.event(cx, event);
        self.cache_hint.event(cx, event);
    }
}

// ------------ Switches ------------
// One group box: pre-compile this game, and record its shaders while you play, only for games that can be recorded.
// Turning recording on asks first, a blocked game says why in its tooltip, and an old recording can be deleted.

struct Switch {
    node: NodeId,
    title: NodeId,
    text: NodeId,
    hint: Hint,
    toggle: Toggle,
}

impl Switch {
    // Plants a switch row with its title, text and a toggle inside a tooltip.
    fn plant(cx: &mut Cx, parent: NodeId, ruled_top: bool) -> Option<Switch> {
        let scene = cx.scene()?;
        let padding = ruled(Edges { top: 16.0, right: 20.0, bottom: 16.0, left: 20.0 }, ruled_top, false);
        let style = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() };
        let node = put(scene, parent, Content::Box(rule(ruled_top, false, white(0.0))), style);
        let left = put(scene, node, Content::Group, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(4.0) });
        let title = put(scene, left, plain_text(), grown());
        let text = put(scene, left, plain_text(), Style { max: (Dim::Px(56.0 * 7.0), Dim::Auto), ..grown() });
        let mut hint = Hint::plant(cx, node, HintProps::default());
        let toggle = Toggle::plant(cx, hint.node, ToggleProps::default());
        hint.focus_with(toggle.node);
        Some(Switch { node, title, text, hint, toggle })
    }

    // Sets the switch's title, text, toggle state and tooltip.
    fn set(&mut self, cx: &mut Cx, title: &str, text: &str, props: ToggleProps, tip: Option<String>) {
        self.toggle.set(cx, props);
        self.hint.set(cx, HintProps { tip, placement: Placement::Left, wrap: None });
        if let Some(scene) = cx.scene() {
            scene.set_content(self.title, Content::Text(words(title, 14.0, 500, white(1.0))));
            scene.set_content(self.text, para(text, 12.5, white(0.55)));
        }
    }
}

// ------------ The Pane ------------
// The header, the tiles, the switches, and the footer line with Clear and its confirm dialog; under it, when nothing went
// wrong, a quiet line says the game keeps a shader cache of its own that Clear leaves alone.

pub struct GamePane {
    pub node: NodeId,
    pub game_id: String,
    header: PaneHeader,
    tiles: Tiles,
    enable: Switch,
    record: Switch,
    delete: CardLink,
    foot: NodeId,
    own: NodeId,
    clear: (Hint, ActionButton),
}

// Tells whether a recording is left on disk to delete while recording is off.
pub fn offers_delete(game: &ShaderGameStatus) -> bool {
    !game.record_enabled && game.recording_bytes > 0.0
}

// Builds the compact red Clear button for the named game.
fn clear_props(name: &str) -> ButtonProps {
    ButtonProps {
        label: t("shaders.row.clear"),
        size: crate::views::widgets::Size::Compact,
        variant: Variant::Danger,
        aria: Some(tv("shaders.row.clearFor", &[game_arg(name)])),
        ..ButtonProps::default()
    }
}

impl GamePane {
    // Plants the game pane with its header, tiles, switches, footer and Clear button.
    pub fn plant(cx: &mut Cx, parent: NodeId, game_id: &str) -> Option<GamePane> {
        let scene = cx.scene()?;
        let node = put(scene, parent, Content::Group, column(20.0));
        let header = PaneHeader::plant(cx, node, game_id)?;
        let tiles = Tiles::plant(cx, node)?;
        let scene = cx.scene()?;
        let switches = pane(scene, node, &t("shaders.game.precompile"));
        let enable = Switch::plant(cx, switches, false)?;
        let record = Switch::plant(cx, switches, true)?;
        let delete = CardLink::plant(cx, record.node, &t("shaders.record.delete"));
        let scene = cx.scene()?;
        scene.reorder(delete.node, 1);
        let style = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), ..flow() };
        let bottom = put(scene, node, Content::Group, style);
        let notes = Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(4.0) };
        let notes = put(scene, bottom, Content::Group, notes);
        let foot = put(scene, notes, plain_text(), grown());
        let own = put(scene, notes, plain_text(), shown(grown(), false));
        let tip = HintProps { tip: Some(t("shaders.row.clearTip")), placement: Placement::Left, wrap: None };
        let mut hint = Hint::plant(cx, bottom, tip);
        let button =
            ActionButton::plant(cx, hint.node, clear_props(&crate::views::shader_data::shader_game_name(game_id)));
        hint.focus_with(button.node);
        let mut pane = GamePane {
            node,
            game_id: game_id.to_string(),
            header,
            tiles,
            enable,
            record,
            delete,
            foot,
            own,
            clear: (hint, button),
        };
        pane.update(cx);
        Some(pane)
    }

    // Redraws the pane from the game's current status, doing nothing when the game is gone.
    pub fn update(&mut self, cx: &mut Cx) {
        let id = self.game_id.clone();
        let Some(game) =
            cx.stores.shaders.overview.as_ref().and_then(|o| o.games.iter().find(|g| g.game_id == id)).cloned()
        else {
            return;
        };
        let words_of = words_for(cx, &game);
        let stats = stat_words(&game, cx.stores.shaders.jobs.get(&id));
        let limit =
            cx.stores.settings.values.get("shaderRecordLimit").and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        let now = text::now(cx.ui);
        let (foot, warned) = foot_words(&game, &cx.stores.shaders.queue.finished, now);
        self.header.update(cx, &id, &words_of);
        self.tiles.update(cx, &game, &stats, words_of.working, &words_of.name);
        let enable = ToggleProps {
            checked: game.enabled,
            disabled: false,
            aria: Some(t("shaders.game.precompile")),
            compact: false,
        };
        self.enable.set(cx, &t("shaders.game.precompile"), &t("shaders.game.precompileText"), enable, None);
        let record = ToggleProps {
            checked: game.record_enabled,
            disabled: game.record_block.is_some(),
            aria: Some(tv("shaders.record.tip", &[game_arg(&words_of.name)])),
            compact: false,
        };
        let block = game
            .record_block
            .map(|block| tv(&format!("shaders.record.block.{}", block.as_str()), &[game_arg(&words_of.name)]));
        let line = record_line(&game, &words_of.name, limit);
        self.record.set(cx, &t("shaders.game.record"), &line, record, block);
        self.clear.1.set(cx, clear_props(&words_of.name));
        let recordable = shows_recording_card(&game);
        let Some(scene) = cx.scene() else {
            return;
        };
        let record_style = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), ..flow() };
        let padding = ruled(Edges { top: 16.0, right: 20.0, bottom: 16.0, left: 20.0 }, true, false);
        scene.set_style(self.record.node, shown(Style { padding, ..record_style }, recordable));
        scene.set_style(self.delete.node, shown(Style { shrink: 0.0, ..flow() }, offers_delete(&game)));
        let color: Color = if warned { WARNING } else { white(0.55) };
        let mut look = words(&foot, 11.5, 500, color);
        (look.wrap, look.line_height) = (Some(100_000.0), crate::views::LEADING_SNUG);
        scene.set_content(self.foot, Content::Text(look));
        let own = tv("shaders.game.ownCache", &[game_arg(&words_of.name)]);
        scene.set_content(self.own, para(&own, 11.5, white(0.55)));
        scene.set_style(self.own, shown(grown(), game.own_cache && !warned));
    }

    // Handles the pane's buttons and switches, telling whether one of them took the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let id = self.game_id.clone();
        if self.header.event(cx, event, &id) {
            return true;
        }
        self.tiles.event(cx, event);
        self.enable.hint.event(cx, event);
        self.record.hint.event(cx, event);
        if let Some(on) = self.enable.toggle.event(cx, event) {
            set_enabled(cx, &id, on);
            return true;
        }
        if let Some(on) = self.record.toggle.event(cx, event) {
            set_record(cx, &id, on);
            return true;
        }
        if self.delete.event(cx, event).is_some() {
            delete_recording(cx, &id);
            return true;
        }
        self.clear.0.event(cx, event);
        if self.clear.1.event(cx, event).is_some() {
            clear(cx, &id);
            return true;
        }
        false
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Shader PC ------------
// The right pane while This PC is picked: the graphics card and its driver, how many games are up to date with the
// four groups, and how full the driver's shader cache is with its three biggest games.

const CACHE_GAMES_SHOWN: usize = 3;

// ------------ The Cache's Numbers ------------
// What the cache card shows: the size used (a fixed cap's own use), what it is against, the three biggest games and
// the rest as one part, any warning and the note when the size can't be read or changed.

#[derive(Clone, Debug, PartialEq)]
pub struct CacheModel {
    pub shown: f64,
    pub aside: String,
    pub parts: Vec<(ChartPart, String)>,
    pub max: f64,
    pub warning: Option<String>,
    pub note: Option<String>,
}

// Works out the cache card's size, what it is against, its three biggest games, warning and note.
pub fn cache_model(overview: &ShaderOverview, color_of: impl Fn(&str) -> Color) -> CacheModel {
    let cache = &overview.cache;
    let limit_bytes = cache_limit_bytes(cache);
    let fixed = cache.fixed_cap_bytes.is_some();
    let shown = if fixed { cache.cap_used_bytes.unwrap_or(0.0) } else { cache.used_bytes };
    let bar_limit = if fixed { None } else { limit_bytes };
    let slices = cache_slices(&overview.games, cache.used_bytes);
    let sliced: f64 = slices.iter().map(|slice| slice.bytes).sum();
    let max = bar_limit.unwrap_or(0.0).max(cache.used_bytes).max(sliced);
    let named: Vec<_> = slices.iter().filter(|slice| slice.game_id.is_some()).take(CACHE_GAMES_SHOWN).collect();
    let rest = sliced - named.iter().map(|slice| slice.bytes).sum::<f64>();
    let mut parts: Vec<(ChartPart, String)> = named
        .iter()
        .map(|slice| {
            let id = slice.game_id.clone().unwrap_or_default();
            let part = ChartPart { key: id.clone(), value: slice.bytes, color: color_of(&id) };
            (part, shader_game_name(&id))
        })
        .collect();
    if rest > 0.0 {
        let part = ChartPart { key: "other".to_string(), value: rest, color: white(0.35) };
        parts.push((part, t("shaders.overview.otherApps")));
    }
    let aside = match limit_bytes {
        Some(bytes) => tv("shaders.overview.ofLimit", &[("size", Arg::Text(fmt_bytes(bytes)))]),
        None => [per_game_text(cache), limit_text(cache.limit.as_ref())]
            .into_iter()
            .find(|text| !text.is_empty())
            .unwrap_or_else(|| t("shaders.overview.used")),
    };
    let warning = match (&cache.link_missing, cache_warning(cache)) {
        (Some(dir), _) => Some(tv("shaders.cache.linkMissing", &[("dir", Arg::Text(dir.clone()))])),
        (None, Some(CacheWarning::Default)) => Some(t("shaders.cache.warnDefault")),
        (None, Some(CacheWarning::Full)) => Some(t("shaders.cache.warnFull")),
        (None, Some(CacheWarning::FixedFull)) => Some(t("shaders.cache.warnFixedFull")),
        (None, None) => None,
    };
    let bare = cache.limit.is_none() && !truthy_flag(cache.fixed_cap_bytes) && !truthy_flag(cache.game_cap_bytes);
    let note = (warning.is_none() && bare).then(|| t(cache_note_key(cache)));
    CacheModel { shown, aside, parts, max, warning, note }
}

// Tells whether a number is set, not zero and not NaN.
fn truthy_flag(n: Option<f64>) -> bool {
    n.is_some_and(|n| n != 0.0 && !n.is_nan())
}

// ------------ Legend ------------
// A swatch, a name and a number on one line under a bar.

struct Legend {
    node: NodeId,
    mark: NodeId,
    name: NodeId,
    value: NodeId,
}

// Plants one legend line with its swatch, name and number.
fn plant_legend(scene: &mut Scene, parent: NodeId) -> Legend {
    let node = put(scene, parent, Content::Group, row(8.0));
    let mark = swatch(scene, node, white(0.0));
    let name = put(scene, node, plain_text(), Style { grow: 1.0, ..grown() });
    let value = put(scene, node, plain_text(), Style { shrink: 0.0, ..flow() });
    Legend { node, mark, name, value }
}

// Sets a legend line's swatch colour, name and number.
fn set_legend(scene: &mut Scene, legend: &Legend, color: Color, name: &str, value: &str) {
    scene.set_content(legend.mark, Content::Box(plate(color, None, 2.0)));
    scene.set_content(legend.name, micro(name, white(0.7)));
    scene.set_content(legend.value, micro(value, white(1.0)));
}

// Adds or removes legend lines until there are exactly as many as asked.
fn fit_legend(scene: &mut Scene, parent: NodeId, rows: &mut Vec<Legend>, count: usize) {
    while rows.len() > count {
        if let Some(gone) = rows.pop() {
            scene.remove(gone.node);
        }
    }
    while rows.len() < count {
        rows.push(plant_legend(scene, parent));
    }
}

// Plants one of the two cards that sit side by side and wrap when narrow.
fn card(scene: &mut Scene, parent: NodeId, name: &str) -> NodeId {
    let node = pane(scene, parent, name);
    let style = Style { grow: 1.0, shrink: 1.0, basis: Dim::Px(280.0), padding: framed(Edges::all(20.0)), ..grown() };
    scene.set_style(node, Style { direction: Direction::Column, gap: (0.0, 16.0), ..style });
    node
}

// ------------ The Pane ------------
// The card's tile, full name and driver (with the Intel chip on Intel), then the two cards side by side, wrapping
// when narrow.

pub struct PcPane {
    pub node: NodeId,
    name: NodeId,
    driver: NodeId,
    intel: (Hint, NodeId),
    intel_text: NodeId,
    games_title: NodeId,
    games_hero: NodeId,
    games_bar: StackBar,
    games_legend: NodeId,
    games_rows: Vec<Legend>,
    cache_title: NodeId,
    change: CardLink,
    cache_hero: NodeId,
    cache_aside: NodeId,
    cache_empty: NodeId,
    cache_bar: StackBar,
    cache_legend: NodeId,
    cache_rows: Vec<Legend>,
    warning: (NodeId, NodeId),
    note: NodeId,
    can_change: bool,
}

impl PcPane {
    // Plants the This PC pane with the card's heading and driver, the games card and the cache card.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<PcPane> {
        let scene = cx.scene()?;
        let node = put(scene, parent, Content::Group, column(20.0));
        let head = put(scene, node, Content::Group, row(16.0));
        icon_tile(scene, head, (56.0, 12.0, white(0.05)), Icon { shape: CPU, size: 24.0, spin: false });
        let info = put(scene, head, Content::Group, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(5.0) });
        let name = put(scene, info, plain_text(), grown());
        let line =
            put(scene, info, Content::Group, Style { wrap: true, align: Align::Center, gap: (12.0, 4.0), ..flow() });
        let driver = put(scene, line, plain_text(), flow());
        let slot = put(scene, line, Content::Group, shown(flow(), false));
        let tip =
            HintProps { tip: Some(t("shaders.page.intelTip")), placement: Placement::Bottom, wrap: Some(WRAPPED) };
        let hint = Hint::plant(cx, slot, tip);
        let scene = cx.scene()?;
        scene.set_style(hint.node, row(6.0));
        plant_icon(scene, hint.node, Icon { shape: FLASK_CONICAL, size: 14.0, spin: false }, AMBER_200);
        let intel_text = put(scene, hint.node, plain_text(), flow());
        let cards =
            put(scene, node, Content::Group, Style { wrap: true, align: Align::Stretch, gap: (20.0, 20.0), ..flow() });
        let games = card(scene, cards, &t("shaders.pc.upToDate"));
        let games_title = put(scene, games, plain_text(), grown());
        let games_hero = put(scene, games, plain_text(), flow());
        let games_bar = StackBar::plant(cx, games);
        let scene = cx.scene()?;
        let games_legend = put(scene, games, Content::Group, column(9.0));
        let cache = card(scene, cards, &t("shaders.pc.cache"));
        let top = put(scene, cache, Content::Group, Style { justify: Align::Between, gap: (12.0, 0.0), ..row(12.0) });
        let cache_title = put(scene, top, plain_text(), grown());
        let change = CardLink::plant(cx, top, &t("shaders.cache.change"));
        let scene = cx.scene()?;
        let headline =
            put(scene, cache, Content::Group, Style { wrap: true, align: Align::Baseline, gap: (8.0, 4.0), ..flow() });
        let cache_hero = put(scene, headline, plain_text(), flow());
        let cache_aside = put(scene, headline, plain_text(), grown());
        let cache_empty = put(scene, cache, plain_text(), grown());
        let cache_bar = StackBar::plant(cx, cache);
        let scene = cx.scene()?;
        let cache_legend = put(scene, cache, Content::Group, column(9.0));
        let warning = warning_line(scene, cache, 14.0, AMBER_300);
        let note = put(scene, cache, plain_text(), grown());
        let mut pane = PcPane {
            node,
            name,
            driver,
            intel: (hint, slot),
            intel_text,
            games_title,
            games_hero,
            games_bar,
            games_legend,
            games_rows: Vec::new(),
            cache_title,
            change,
            cache_hero,
            cache_aside,
            cache_empty,
            cache_bar,
            cache_legend,
            cache_rows: Vec::new(),
            warning,
            note,
            can_change: false,
        };
        pane.update(cx);
        Some(pane)
    }

    // Redraws the card's name, driver, Intel chip, both bars, their legends, the warning and the note.
    pub fn update(&mut self, cx: &mut Cx) {
        let Some(overview) = cx.stores.shaders.overview.clone() else {
            return;
        };
        let on = master(&cx.stores.settings.values);
        let counts = library_counts(&overview.games, on);
        let (parts, label) = bucket_parts(&counts);
        self.games_bar.set(cx, parts.clone(), overview.games.len() as f64, &label);
        let customization = &cx.stores.customization;
        let model = cache_model(&overview, |id| customization.game_color(id));
        let cache_label =
            model.parts.iter().map(|(part, name)| format!("{name} {}", fmt_bytes(part.value))).collect::<Vec<_>>();
        let cache_parts: Vec<ChartPart> = model.parts.iter().map(|(part, _)| part.clone()).collect();
        self.cache_bar.set(cx, cache_parts, model.max, &cache_label.join(", "));
        self.change.set(cx, &t("shaders.cache.change"));
        self.can_change = overview.cache.can_change;
        let gpu = overview.gpu.clone().unwrap_or_default();
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.name, heading(&gpu.name));
        scene.set_access(self.name, Access::new(Role::Heading(2), &gpu.name));
        let version =
            if gpu.driver_version.is_empty() { t("shaders.page.driverUnknown") } else { gpu.driver_version.clone() };
        let driver = tv("shaders.pc.driver", &[("version", Arg::Text(version))]);
        let mut look = words(&driver, 12.5, 400, white(0.7));
        look.tabular = true;
        scene.set_content(self.driver, Content::Text(look));
        scene.set_content(self.intel_text, Content::Text(words(&t("shaders.page.intel"), 12.5, 400, AMBER_200)));
        scene.set_style(self.intel.1, shown(flow(), gpu.vendor == ShaderVendor::Intel));
        scene.set_content(self.games_title, micro(&t("shaders.pc.upToDate"), white(0.55)));
        scene.set_content(self.games_hero, hero(&up_to_date(&counts, overview.games.len())));
        fit_legend(scene, self.games_legend, &mut self.games_rows, LIBRARY_BUCKETS.len());
        for ((legend, bucket), part) in self.games_rows.iter().zip(LIBRARY_BUCKETS).zip(&parts) {
            let name = t(&format!("shaders.buckets.{}", bucket.as_str()));
            set_legend(scene, legend, part.color, &name, &counts.of(*bucket).to_string());
        }
        scene.set_content(self.cache_title, micro(&t("shaders.pc.cache"), white(0.55)));
        scene.set_style(self.change.node, shown(Style { shrink: 0.0, ..flow() }, self.can_change));
        scene.set_content(self.cache_hero, hero(&fmt_bytes(model.shown)));
        scene.set_content(self.cache_aside, micro(&model.aside, white(0.55)));
        let charted = !model.parts.is_empty();
        scene.set_content(self.cache_empty, para(&t("shaders.overview.byGameEmpty"), 12.5, white(0.55)));
        scene.set_style(self.cache_empty, shown(grown(), !charted));
        scene.set_style(
            self.cache_bar.node,
            shown(Style { size: (Dim::Auto, Dim::Px(8.0)), shrink: 0.0, ..flow() }, charted),
        );
        fit_legend(scene, self.cache_legend, &mut self.cache_rows, model.parts.len());
        for (legend, (part, name)) in self.cache_rows.iter().zip(&model.parts) {
            set_legend(scene, legend, part.color, name, &fmt_bytes(part.value));
        }
        let warned = model.warning.clone().unwrap_or_default();
        scene.set_content(self.warning.1, para(&warned, 12.5, AMBER_300));
        scene.set_style(
            self.warning.0,
            shown(Style { align: Align::Start, gap: (8.0, 0.0), ..grown() }, model.warning.is_some()),
        );
        scene.set_content(self.note, para(&model.note.clone().unwrap_or_default(), 12.5, white(0.55)));
        scene.set_style(self.note, shown(grown(), model.note.is_some()));
    }

    // Opens the cache group of the Options when Change is pressed and the limit can be changed.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Go> {
        self.intel.0.event(cx, event);
        if self.can_change && self.change.event(cx, event).is_some() {
            return Some(Go::to(OptionsGroup::Cache));
        }
        None
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Shader Queue ------------
// The right pane while the compile queue is picked: what is compiling now with its stages and speed (or what to do
// while nothing is), any cache warning, and the games up next (drag their grip, or Alt+arrows, to reorder).

const DRAG_RELEASE_MS: u64 = 300;
const STAGE_H: f32 = 8.0;

// Builds the game name argument for a game's translated text.
fn named(game_id: &str) -> [(&'static str, Arg); 1] {
    [game_arg(&shader_game_name(game_id))]
}

// Builds the count argument for translated text.
fn count(n: usize) -> [(&'static str, Arg); 1] {
    [("count", Arg::Number(n as f64))]
}

// ------------ Wording ------------
// Why an item waits (the tooltip on a waiting game), the time the waiting games take, the idle line, the cache
// warning's words, and the running compile's three stages.

// Gives the translation key for why a queued item waits.
pub fn wait_reason(waiting: ShaderWaitingFor) -> &'static str {
    match waiting {
        ShaderWaitingFor::Start => "shaders.status.pressStart",
        ShaderWaitingFor::Idle => "shaders.status.scheduledIdle",
        ShaderWaitingFor::Battery => "shaders.queue.waitBattery",
        ShaderWaitingFor::Paused => "shaders.queue.paused",
        ShaderWaitingFor::Game => "shaders.status.waitsForGame",
        ShaderWaitingFor::Disabled => "shaders.status.waitsDisabled",
        ShaderWaitingFor::Busy => "shaders.status.waitsBusy",
        ShaderWaitingFor::NoCard => "shaders.status.waitsNoCard",
        ShaderWaitingFor::Disk => "shaders.queue.pausedDisk",
        ShaderWaitingFor::Turn => "shaders.status.waitsTurn",
    }
}

// Gives a waiting game's tooltip: how many pipelines it has and why it waits.
pub fn wait_note(item: &ShaderQueueItem, game: Option<&ShaderGameStatus>) -> String {
    if item.kind == ShaderJobKind::Scan {
        return t(if item.then_compile { "shaders.queue.waitCheck" } else { "shaders.queue.waitScan" });
    }
    let pending = game.map_or(0.0, |game| game.pending);
    let work = (pending > 0.0)
        .then(|| tv("shaders.queue.pipelines", &[("count", Arg::Number(pending)), ("n", Arg::Text(num(pending)))]));
    let why = match item.waiting_for {
        Some(waiting) => Some(t(wait_reason(waiting))),
        None if work.is_none() => Some(t("shaders.queue.waitCheck")),
        None => None,
    };
    [work, why].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

// Gives an item's time estimate in seconds, from the queue or else the game, or zero.
fn estimate_of(item: &ShaderQueueItem, game: Option<&ShaderGameStatus>) -> f64 {
    item.estimate_secs.or_else(|| game.and_then(|game| game.estimate_secs)).unwrap_or(0.0)
}

// Gives how long the waiting games take together, or an empty string when unknown.
pub fn up_next_time(waiting: &[ShaderQueueItem], games: &[ShaderGameStatus]) -> String {
    let game = |id: &str| games.iter().find(|game| game.game_id == id);
    let secs: f64 = waiting.iter().map(|item| estimate_of(item, game(&item.game_id))).sum();
    if secs > 0.0 {
        tv("shaders.status.estimate", &[("time", Arg::Text(fmt_secs(secs)))])
    } else {
        String::new()
    }
}

// Gives the words of a cache warning with its sizes and games filled in.
pub fn warning_words(warning: &QueueCacheWarning) -> String {
    let size = |bytes: f64| Arg::Text(fmt_bytes(bytes));
    let games: Vec<String> =
        warning.games.iter().map(|g| format!("{} ({})", shader_game_name(&g.game_id), fmt_bytes(g.bytes))).collect();
    let vars = [
        ("size", size(warning.bytes)),
        ("limit", size(warning.limit.unwrap_or(0.0))),
        ("game", Arg::Text(warning.game_id.as_deref().map(shader_game_name).unwrap_or_default())),
        ("count", Arg::Number(warning.games.len() as f64)),
        ("games", Arg::Text(games.join(", "))),
        ("over", size(warning.over.unwrap_or(0.0))),
        ("free", size(warning.limit.unwrap_or(0.0))),
    ];
    tv(&format!("shaders.queue.warning.{}", warning.kind.as_str()), &vars)
}

// Gives the idle card's line: waiting to start, why the next game waits, games ready or all done.
pub fn idle_text(queue: &ShaderQueueState, next: Option<&ShaderQueueItem>, addable: usize) -> String {
    match next {
        Some(_) if waits_to_start(queue) => t("shaders.status.pressStart"),
        Some(next) => next.waiting_for.map(|waiting| t(wait_reason(waiting))).unwrap_or_default(),
        None if addable > 0 => tv("shaders.overview.idleReady", &count(addable)),
        None => t("shaders.overview.idleDone"),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stages {
    pub fills: [f64; 3],
    pub current: usize,
    pub labels: [String; 3],
}

// Gives the three stage fills, which stage is current and their labels for the running compile.
pub fn stages(item: &ShaderQueueItem, job: Option<&ShaderJob>, percent: f64) -> Stages {
    let first = if item.kind == ShaderJobKind::Scan { "shaders.queue.scanning" } else { "shaders.queue.checking" };
    let labels = [t(first), t("shaders.queue.compiling"), t("shaders.queue.saving")];
    let (fills, current) = match job.map(|job| job.phase) {
        Some(ShaderPhase::Compiling) => ([100.0, percent, 0.0], 1),
        Some(ShaderPhase::Finishing) => ([100.0, 100.0, 0.0], 1),
        Some(ShaderPhase::Handing) => ([100.0, 100.0, percent], 2),
        Some(ShaderPhase::Scanning) => ([percent, 0.0, 0.0], 0),
        _ => ([0.0, 0.0, 0.0], 0),
    };
    Stages { fills, current, labels }
}

// ------------ Idle ------------
// Nothing compiling: why (waiting to start, what the next game waits for, games ready, or all done), and the buttons
// that apply: Compile queue, Add all ready, Resume. Each is planted once and shown while it applies.

struct IdleCard {
    pane: NodeId,
    title: NodeId,
    text: NodeId,
    slots: [NodeId; 3],
    start: ActionButton,
    add: ActionButton,
    resume: ActionButton,
    shows: [bool; 3],
}

// Builds a small button with the given label, icon and variant.
fn sized(label: String, icon: Option<Icon>, variant: Variant) -> ButtonProps {
    ButtonProps { label, size: Size::Sm, icon, variant, ..ButtonProps::default() }
}

// Builds the accent Compile queue button with the waiting count.
fn start_props(n: usize) -> ButtonProps {
    sized(tv("shaders.library.compileQueue", &count(n)), glyph(ZAP, 14.0), Variant::Accent)
}

// Builds the Add all ready button with the ready count.
fn queue_add_props(n: usize) -> ButtonProps {
    sized(tv("shaders.library.addReady", &count(n)), glyph(PLUS, 14.0), Variant::Neutral)
}

// Builds the Resume button.
fn resume_props() -> ButtonProps {
    sized(t("shaders.queue.resume"), glyph(PLAY, 14.0), Variant::Neutral)
}

impl IdleCard {
    // Plants the idle card with its tile, title, line and three hidden button slots.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<IdleCard> {
        let scene = cx.scene()?;
        let pane = pane(scene, parent, &t("shaders.overview.now"));
        let padding = framed(Edges::all(20.0));
        let style =
            Style { direction: Direction::Row, wrap: true, align: Align::Center, gap: (16.0, 16.0), padding, ..flow() };
        scene.set_style(pane, style);
        icon_tile(scene, pane, (44.0, 10.0, white(0.06)), Icon { shape: ZAP, size: 18.0, spin: false });
        let words_box = put(scene, pane, Content::Group, Style { grow: 1.0, basis: Dim::Px(280.0), ..column(2.0) });
        let title = put(scene, words_box, plain_text(), flow());
        let text = scene.add(words_box, plain_text());
        let buttons = Style { wrap: true, align: Align::Center, gap: (8.0, 8.0), ..flow() };
        let buttons = put(scene, pane, Content::Group, buttons);
        let slots = [(); 3].map(|()| put(scene, buttons, Content::Group, shown(flow(), false)));
        let start = ActionButton::plant(cx, slots[0], start_props(0));
        let add = ActionButton::plant(cx, slots[1], queue_add_props(0));
        let resume = ActionButton::plant(cx, slots[2], resume_props());
        Some(IdleCard { pane, title, text, slots, start, add, resume, shows: [false; 3] })
    }

    // Updates the idle card's title and line and shows only the buttons that apply.
    fn update(&mut self, cx: &mut Cx, addable: usize, next: Option<&ShaderQueueItem>) {
        let queue = cx.stores.shaders.queue.clone();
        let starts = waits_to_start(&queue);
        self.shows = [starts, !starts && addable > 0 && next.is_none(), queue.paused];
        self.start.set(cx, start_props(waiting_compile_count(&queue)));
        self.add.set(cx, queue_add_props(addable));
        self.resume.set(cx, resume_props());
        let title = t(if queue.paused { "shaders.queue.paused" } else { "shaders.overview.idleTitle" });
        let text = idle_text(&queue, next, addable);
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.title, Content::Text(words(&title, 15.0, 600, white(1.0))));
        scene.set_content(self.text, prose(&text, 12.5, white(0.7)));
        scene.set_style(self.text, shown(grown(), !text.is_empty()));
        for (slot, on) in self.slots.iter().zip(self.shows) {
            scene.set_style(*slot, shown(flow(), on));
        }
    }

    // Starts the queue, adds ready games or resumes when a shown button is pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let [start, add, resume] = self.shows;
        if start && self.start.event(cx, event).is_some() {
            start_queue(cx);
        } else if add && self.add.event(cx, event).is_some() {
            add_ready(cx);
        } else if resume && self.resume.event(cx, event).is_some() {
            pause_queue(cx, false);
        } else {
            return false;
        }
        true
    }
}

enum Head {
    Running(RunningCard),
    Idle(IdleCard),
}

impl Head {
    // Gives the pane node of the running or idle card.
    fn pane(&self) -> NodeId {
        match self {
            Head::Running(head) => head.pane,
            Head::Idle(idle) => idle.pane,
        }
    }

    // Passes an event to the running or idle card.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match self {
            Head::Running(head) => head.event(cx, event),
            Head::Idle(idle) => idle.event(cx, event),
        }
    }
}

// ------------ Rows ------------
// A waiting game: the grip (a press there or anywhere on the row and a 4 px move picks it up; it takes the focus for
// Alt+arrows), its icon, its name (the tooltip says why it waits), its estimate and the quiet X that removes it.

struct WaitingRow {
    id: String,
    node: NodeId,
    grip: Hint,
    icon: GameIcon,
    name_hint: Hint,
    name: NodeId,
    estimate: NodeId,
    remove: IconButton,
    laid: Option<Rect>,
    drawn: Option<(String, String, bool, bool)>,
}

// Gives the input that lets a row be grabbed and dragged.
fn grab() -> Input {
    Input { hit: Hit::Box, cursor: Cursor::Grab, drag: true, ..Input::default() }
}

// Builds the quiet X that takes a waiting game off the queue.
fn remove_props(game_id: &str) -> IconButtonProps {
    IconButtonProps {
        label: tv("shaders.queue.removeFor", &named(game_id)),
        tip: Some(t("shaders.queue.remove")),
        placement: Placement::Left,
        icon: glyph(X, 14.0),
        look: quiet_look(),
        ..IconButtonProps::default()
    }
}

// Gives a waiting row's style, with room for its top hairline unless it is first.
fn row_style(first: bool) -> Style {
    let padding = ruled(Edges { top: 10.0, right: 12.0, bottom: 10.0, left: 8.0 }, !first, false);
    Style { padding, ..row(12.0) }
}

impl WaitingRow {
    // Plants a waiting row with its grip, icon, name, estimate and remove button.
    fn plant(cx: &mut Cx, parent: NodeId, id: &str) -> Option<WaitingRow> {
        let scene = cx.scene()?;
        let node = put(scene, parent, Content::Box(rule(false, false, white(0.0))), row_style(true));
        scene.set_input(node, grab());
        scene.watch_size(node, true);
        let grip_tip = HintProps { tip: Some(t("shaders.queue.drag")), placement: Placement::Right, wrap: None };
        let grip = Hint::plant(cx, node, grip_tip);
        let scene = cx.scene()?;
        let side = (Dim::Px(28.0), Dim::Px(28.0));
        let grip_style = Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() };
        scene.set_style(grip.node, grip_style);
        scene.set_input(grip.node, Input { focus: Focus::Stop, ..grab() });
        plant_icon(scene, grip.node, Icon { shape: GRIP_VERTICAL, size: 14.0, spin: false }, white(0.45));
        let icon = GameIcon::plant(cx, node, id, 32.0, false);
        let name_hint = Hint::plant(cx, node, HintProps { wrap: Some(WRAPPED), ..HintProps::default() });
        let scene = cx.scene()?;
        scene.set_input(name_hint.node, grab());
        scene.set_style(name_hint.node, Style { grow: 1.0, ..grown() });
        let name = put(scene, name_hint.node, plain_text(), Style { grow: 1.0, ..grown() });
        let estimate = put(scene, node, plain_text(), Style { shrink: 0.0, ..flow() });
        let remove = IconButton::plant(cx, node, remove_props(id));
        let id = id.to_string();
        Some(WaitingRow { id, node, grip, icon, name_hint, name, estimate, remove, laid: None, drawn: None })
    }

    // Redraws a waiting row's words, hairline and lit look only when something changed.
    fn update(
        &mut self,
        cx: &mut Cx,
        item: &ShaderQueueItem,
        game: Option<&ShaderGameStatus>,
        first: bool,
        lit_on: bool,
    ) {
        let estimate = fmt_secs(estimate_of(item, game));
        self.icon.set(cx, &item.game_id, false);
        self.remove.set(cx, remove_props(&item.game_id));
        self.name_hint
            .set(cx, HintProps { tip: Some(wait_note(item, game)), wrap: Some(WRAPPED), ..HintProps::default() });
        let name = shader_game_name(&item.game_id);
        let drawn = (name.clone(), estimate, first, lit_on);
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let base = if lit_on { 0.08 } else { 0.0 };
        let rest = rule(!first, false, white(base));
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, rule(!first, false, white(base + 0.035 * (1.0 - base))), None));
        scene.set_style(self.node, row_style(first));
        scene.set_content(self.name, line(&name, 13.5, 600, white(1.0)));
        let shown_estimate = if drawn.1.is_empty() { "–" } else { drawn.1.as_str() };
        scene.set_content(self.estimate, micro(shown_estimate, white(0.55)));
        scene.set_access(self.node, Access::new(Role::ListItem, &name));
        scene.set_access(self.grip.node, Access::new(Role::Button, &tv("shaders.queue.dragFor", &[game_arg(&name)])));
        self.drawn = Some(drawn);
    }

    // Tells whether a node is the row, its grip or its name.
    fn owns(&self, node: NodeId) -> bool {
        node == self.node || node == self.grip.node || node == self.name_hint.node
    }

    // Tells whether a focused node belongs to the row, its remove button included.
    fn holds_focus(&self, node: NodeId) -> bool {
        self.owns(node) || node == self.remove.node
    }
}

// ------------ Up Next ------------
// The heading with the time the waiting games take and Clear queue, over one group box of rows.

struct UpNext {
    wrap: NodeId,
    time: NodeId,
    clear: (Hint, CardLink),
    list: NodeId,
    rows: Vec<WaitingRow>,
}

impl UpNext {
    // Plants Up next with its heading, total time, Clear queue link and the list box.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<UpNext> {
        let scene = cx.scene()?;
        let wrap = put(scene, parent, Content::Group, column(10.0));
        let head_style = Style { align: Align::Center, justify: Align::Between, gap: (12.0, 0.0), ..flow() };
        let head = put(scene, wrap, Content::Group, head_style);
        let left = put(scene, head, Content::Group, Style { align: Align::Baseline, gap: (10.0, 0.0), ..grown() });
        let mut title = words(&t("shaders.overview.upNext"), 12.0, 600, white(0.55));
        (title.upper, title.tracking_em) = (true, 0.06);
        let title_node = put(scene, left, Content::Text(title), flow());
        scene.set_access(title_node, Access::new(Role::Heading(3), &t("shaders.overview.upNext")));
        let time = put(scene, left, plain_text(), grown());
        let tip = HintProps { tip: Some(t("shaders.queue.clearTip")), placement: Placement::Left, wrap: None };
        let mut hint = Hint::plant(cx, head, tip);
        let link = CardLink::plant(cx, hint.node, &t("shaders.queue.clear"));
        hint.focus_with(link.node);
        let scene = cx.scene()?;
        let list = pane(scene, wrap, &t("shaders.overview.upNext"));
        scene.set_clip(list, Clip::Rounded(Corners::all(RADIUS_UI)));
        scene.set_access(list, Access::new(Role::List, &t("shaders.overview.upNext")));
        Some(UpNext { wrap, time, clear: (hint, link), list, rows: Vec::new() })
    }

    // Keeps rows of games still waiting, plants new ones and puts them in the queue's order.
    fn place_rows(&mut self, cx: &mut Cx, waiting: &[ShaderQueueItem]) {
        let mut kept: Vec<WaitingRow> = Vec::new();
        for row in self.rows.drain(..) {
            if waiting.iter().any(|item| item.game_id == row.id) {
                kept.push(row);
            } else if let Some(scene) = cx.scene() {
                scene.remove(row.node);
            }
        }
        for item in waiting {
            match kept.iter().position(|row| row.id == item.game_id) {
                Some(at) => self.rows.push(kept.remove(at)),
                None => self.rows.extend(WaitingRow::plant(cx, self.list, &item.game_id)),
            }
        }
        if let Some(scene) = cx.scene() {
            for (index, row) in self.rows.iter().enumerate() {
                scene.reorder(row.node, index);
            }
        }
    }
}

// ------------ Dragging ------------
// A press that moves 4 px picks a row up, the others step aside, and the drop asks for the new order.
// While a row is held the list shown is the one the drag began with, kept 300 ms after a drop that moved nothing.

struct Drag {
    id: String,
    start: f32,
    list_at: f32,
    moved: bool,
    slots: Vec<Slot>,
    held: Option<Held>,
    settle: Option<u32>,
}

#[derive(Default)]
struct Picking {
    held: Option<Vec<ShaderQueueItem>>,
    drag: Option<Drag>,
    release: Option<u32>,
}

// ------------ The Pane ------------
// The card for now, the cache warning (planted once and shown while there is one) and Up next while games wait.

struct Warning {
    node: NodeId,
    text: NodeId,
    link: CardLink,
}

pub struct QueuePane {
    pub node: NodeId,
    head_wrap: NodeId,
    head: Option<Head>,
    warning: Option<Warning>,
    next: Option<UpNext>,
    picking: Picking,
}

// Gives the cache warning banner's style, left out of layout when there is no warning.
fn warning_style(on: bool) -> Style {
    let padding = framed(Edges { top: 11.0, right: 14.0, bottom: 11.0, left: 14.0 });
    shown(Style { align: Align::Start, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() }, on)
}

impl QueuePane {
    // Plants the queue pane with its head slot and hidden cache warning banner.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> QueuePane {
        let (node, head_wrap, banner) = match cx.scene() {
            Some(scene) => {
                let node = put(scene, parent, Content::Group, column(20.0));
                let head_wrap = put(scene, node, Content::Group, column(0.0));
                let rim = Some((Color { a: 0.22, ..AMBER_400 }, false));
                let look = plate(Color { a: 0.06, ..AMBER_400 }, rim, RADIUS_UI);
                let banner = put(scene, node, Content::Box(look), warning_style(false));
                let (_, text) = warning_line(scene, banner, 15.0, AMBER_200);
                (node, head_wrap, Some((banner, text)))
            }
            None => (parent, parent, None),
        };
        let warning = banner.map(|(node, text)| Warning { node, text, link: CardLink::plant(cx, node, "") });
        let mut pane = QueuePane { node, head_wrap, head: None, warning, next: None, picking: Picking::default() };
        pane.update(cx);
        pane
    }

    // Gives the waiting list to show, the one a drag began with while a row is held.
    fn waiting(&self, queue: &ShaderQueueState) -> Vec<ShaderQueueItem> {
        self.picking.held.clone().unwrap_or_else(|| queue_waiting(queue).into_iter().cloned().collect())
    }

    // Redraws the head card, the cache warning and Up next from the stores.
    pub fn update(&mut self, cx: &mut Cx) {
        let Some(overview) = cx.stores.shaders.overview.clone() else {
            return;
        };
        let queue = cx.stores.shaders.queue.clone();
        let on = master(&cx.stores.settings.values);
        let game = |id: &str| overview.games.iter().find(|game| game.game_id == id);
        let waiting = self.waiting(&queue);
        let ready = addable_games(&overview.games, &queue, on);
        let head = queue_head(&queue).cloned();
        self.place_head(cx, head.as_ref());
        match (self.head.as_mut(), head.as_ref()) {
            (Some(Head::Running(card)), Some(item)) => card.update(cx, item, game(&item.game_id), queue.paused),
            (Some(Head::Idle(card)), _) => card.update(cx, ready.len(), waiting.first()),
            _ => {}
        }
        let vendor = overview.gpu.as_ref().map(|gpu| gpu.vendor);
        let found = queue_cache_warning(&queue, &overview.cache);
        let warning = with_game_memory(found, &queue, vendor, overview.memory.ram_gb);
        self.warn(cx, warning, can_raise_limit(&overview.cache));
        match (!waiting.is_empty(), self.next.is_some()) {
            (true, false) => self.next = UpNext::plant(cx, self.node),
            (false, true) => {
                if let (Some(next), Some(scene)) = (self.next.take(), cx.scene()) {
                    scene.remove(next.wrap);
                }
            }
            _ => {}
        }
        let dragging = self.picking.drag.as_ref().filter(|drag| drag.moved).map(|drag| drag.id.clone());
        let Some(next) = self.next.as_mut() else {
            return;
        };
        next.place_rows(cx, &waiting);
        for (index, (row, item)) in next.rows.iter_mut().zip(&waiting).enumerate() {
            let lit_on = dragging.as_deref() == Some(item.game_id.as_str());
            row.update(cx, item, game(&item.game_id), index == 0, lit_on);
        }
        next.clear.1.set(cx, &t("shaders.queue.clear"));
        let time = up_next_time(&waiting, &overview.games);
        if let Some(scene) = cx.scene() {
            scene.set_content(next.time, micro(&time, white(0.55)));
        }
    }

    // Swaps between the running and idle cards when whether something runs changes.
    fn place_head(&mut self, cx: &mut Cx, head: Option<&ShaderQueueItem>) {
        let fits =
            matches!((self.head.as_ref(), head), (Some(Head::Running(_)), Some(_)) | (Some(Head::Idle(_)), None));
        if fits {
            return;
        }
        if let (Some(gone), Some(scene)) = (self.head.take(), cx.scene()) {
            scene.remove(gone.pane());
        }
        let wrap = self.head_wrap;
        self.head = match head {
            Some(item) => RunningCard::plant(cx, wrap, &item.game_id).map(Head::Running),
            None => IdleCard::plant(cx, wrap).map(Head::Idle),
        };
    }

    // Shows or hides the cache warning and its Raise limit link.
    fn warn(&mut self, cx: &mut Cx, warning: Option<QueueCacheWarning>, raise: bool) {
        let Some(banner) = self.warning.as_mut() else {
            return;
        };
        banner.link.set(cx, &t("shaders.queue.raiseLimit"));
        if let Some(scene) = cx.scene() {
            scene.set_style(banner.node, warning_style(warning.is_some()));
            let link = Style { align_self: Some(Align::Start), shrink: 0.0, ..flow() };
            scene.set_style(banner.link.node, shown(link, raise));
            let words_of = warning.as_ref().map(warning_words).unwrap_or_default();
            scene.set_content(banner.text, para(&words_of, 12.5, AMBER_200));
        }
    }

    // Handles drag timers, the head card, the warning link and Up next, giving where to go.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Go> {
        if let Event::Timer(id) = event {
            if self.picking.drag.as_ref().is_some_and(|drag| drag.settle == Some(*id)) {
                self.land(cx);
                return None;
            }
            if self.picking.release == Some(*id) {
                self.release(cx);
                return None;
            }
        }
        if self.head.as_mut().is_some_and(|head| head.event(cx, event)) {
            return None;
        }
        if let Some(banner) = self.warning.as_mut() {
            if banner.link.event(cx, event).is_some() {
                return Some(Go::to(OptionsGroup::Cache));
            }
        }
        self.next_event(cx, event);
        None
    }

    // Handles Up next's clear, remove, keyboard reorder and drag events.
    fn next_event(&mut self, cx: &mut Cx, event: &Event) {
        let queue = cx.stores.shaders.queue.clone();
        let waiting = self.waiting(&queue);
        let ids: Vec<String> = waiting.iter().map(|item| item.game_id.clone()).collect();
        let Some(next) = self.next.as_mut() else {
            return;
        };
        next.clear.0.event(cx, event);
        if next.clear.1.event(cx, event).is_some() {
            return clear_queue(cx);
        }
        let mut removed = None;
        for row in next.rows.iter_mut() {
            row.grip.event(cx, event);
            row.name_hint.event(cx, event);
            row.icon.event(cx, event);
            if row.remove.event(cx, event).is_some() {
                removed = Some(row.id.clone());
            }
            if let Event::Sized { node, rect } = event {
                if *node == row.node {
                    row.laid = Some(*rect);
                }
            }
        }
        if let Some(id) = removed {
            return remove_from_queue(cx, &id);
        }
        match event {
            Event::Key(key) if self.picking.drag.is_none() => {
                let Some(at) = self.focused_row(cx) else {
                    return;
                };
                let Some(to) = key_target(key, at, ids.len()) else {
                    return;
                };
                order_queue(cx, reordered_ids(&ids, &ids[at], to as isize));
                let vars = [
                    game_arg(&shader_game_name(&ids[at])),
                    ("position", Arg::Number((to + 1) as f64)),
                    ("total", Arg::Number(ids.len() as f64)),
                ];
                access::announce(cx.ui, cx.window, &tv("shaders.queue.moved", &vars), Live::Polite);
            }
            Event::Drag { node, phase, y, .. } => {
                if let Some(at) = next.rows.iter().position(|row| row.owns(*node)) {
                    self.dragged(cx, at, *phase, *y, &waiting);
                }
            }
            _ => {}
        }
    }

    // Gives the index of the waiting row that holds the focus, or nothing.
    fn focused_row(&mut self, cx: &mut Cx) -> Option<usize> {
        let focused = cx.scene().and_then(|scene| focus::focused(scene))?;
        self.next.as_ref()?.rows.iter().position(|row| row.holds_focus(focused))
    }

    // Gives the list's top on screen, or zero when it is not laid out.
    fn list_top(&self, cx: &mut Cx) -> f32 {
        let list = self.next.as_ref().map(|next| next.list);
        list.and_then(|list| cx.scene().and_then(|scene| scene.bounds(list))).map_or(0.0, |rect| rect.y)
    }

    // Starts, moves or drops a drag on the given row, needing at least two waiting games to start.
    fn dragged(&mut self, cx: &mut Cx, at: usize, phase: Phase, y: f32, waiting: &[ShaderQueueItem]) {
        let Some(id) = self.next.as_ref().and_then(|next| next.rows.get(at)).map(|row| row.id.clone()) else {
            return;
        };
        match phase {
            Phase::Start if waiting.len() >= 2 => {
                if self.picking.drag.as_ref().is_some_and(|drag| drag.settle.is_some()) {
                    self.land(cx);
                }
                let list_at = self.list_top(cx);
                self.picking.drag =
                    Some(Drag { id, start: y, list_at, moved: false, slots: Vec::new(), held: None, settle: None });
            }
            Phase::Start => {}
            Phase::Move => self.pulled(cx, y, waiting),
            Phase::End | Phase::Cancel => self.dropped(cx),
        }
    }

    // Picks the row up once it moves 4 px, then moves it with the pointer and steps the others aside.
    fn pulled(&mut self, cx: &mut Cx, y: f32, waiting: &[ShaderQueueItem]) {
        let (Some(next), Some(drag)) =
            (self.next.as_ref(), self.picking.drag.as_mut().filter(|drag| drag.settle.is_none()))
        else {
            return;
        };
        if !drag.moved {
            if !crossed(drag.start, y) {
                return;
            }
            let slot = |row: &WaitingRow| row.laid.map(|laid| Slot { top: laid.y, bottom: laid.y + laid.h });
            let slots: Option<Vec<Slot>> = next.rows.iter().map(slot).collect();
            let Some(slots) = slots.filter(|slots| slots.len() >= 2) else {
                self.picking.drag = None;
                return;
            };
            (drag.slots, drag.moved) = (slots, true);
            self.picking.held = Some(waiting.to_vec());
        }
        let mut list_now = drag.list_at;
        if let Some(scene) = cx.scene() {
            if let Some(scroller) = scroll::nearest(scene, next.list) {
                scroll::edge_scroll(scene, scroller, y);
            }
            list_now = scene.bounds(next.list).map_or(list_now, |rect| rect.y);
        }
        let scrolled = drag.list_at - list_now;
        let Some(from) = next.rows.iter().position(|row| row.id == drag.id) else {
            return;
        };
        let step = step_of(&drag.slots, from);
        let Some((offset, to)) = aim(&drag.slots, from, step, y - drag.start + scrolled) else {
            return;
        };
        let held = Held { from, to, offset, step, phase: Lift::Drag };
        drag.held = Some(held);
        let shift = css_curve(EASE_OUT_SOFT, SHIFT_MS);
        let nodes: Vec<NodeId> = next.rows.iter().map(|row| row.node).collect();
        if let Some(scene) = cx.scene() {
            for (index, node) in nodes.into_iter().enumerate() {
                if index == from {
                    scene.set(node, Property::OffsetY, offset);
                    scene.set(node, Property::Scale, LIFT_SCALE);
                } else {
                    scene.animate(node, &[(Property::OffsetY, shift_for(&held, index))], shift);
                }
            }
        }
        self.update(cx);
    }

    // Settles a moved row into its new place, or ends a drag that never moved.
    fn dropped(&mut self, cx: &mut Cx) {
        let Some(drag) = self.picking.drag.as_mut() else {
            return;
        };
        let Some(held) = drag.held.filter(|_| drag.moved) else {
            self.picking.drag = None;
            return;
        };
        if peebify_ui::motion::reduced() {
            return self.land(cx);
        }
        let rest = rest_offset(&drag.slots, held.from, held.to);
        drag.held = Some(Held { offset: rest, phase: Lift::Settle, ..held });
        let node = self.next.as_ref().and_then(|next| next.rows.get(held.from)).map(|row| row.node);
        if let (Some(node), Some(scene)) = (node, cx.scene()) {
            let settle = css_curve(EASE_OUT_SOFT, SETTLE_MS);
            scene.animate(node, &[(Property::OffsetY, rest), (Property::Scale, 1.0)], settle);
        }
        let timer = cx.timer(Duration::from_millis(u64::from(SETTLE_MS)));
        if let Some(drag) = self.picking.drag.as_mut() {
            drag.settle = Some(timer);
        }
    }

    // Puts every row back in place and sends the new order, or keeps the old list a moment longer.
    fn land(&mut self, cx: &mut Cx) {
        let Some(drag) = self.picking.drag.take() else {
            return;
        };
        let list = self.picking.held.take().unwrap_or_default();
        let nodes: Vec<NodeId> = self.next.iter().flat_map(|next| next.rows.iter().map(|row| row.node)).collect();
        if let Some(scene) = cx.scene() {
            for node in nodes {
                scene.set(node, Property::OffsetY, 0.0);
                scene.set(node, Property::Scale, 1.0);
            }
        }
        match drag.held.filter(|held| held.to != held.from) {
            Some(held) => {
                let ids: Vec<String> = list.into_iter().map(|item| item.game_id).collect();
                order_queue(cx, reordered_ids(&ids, &drag.id, held.to as isize));
            }
            None if !list.is_empty() => {
                self.picking.held = Some(list);
                self.picking.release = Some(cx.timer(Duration::from_millis(DRAG_RELEASE_MS)));
            }
            None => {}
        }
        self.update(cx);
    }

    // Stops showing the held list once the drag is over and redraws.
    fn release(&mut self, cx: &mut Cx) {
        self.picking.release = None;
        if self.picking.drag.as_ref().is_some_and(|drag| drag.moved) {
            return;
        }
        self.picking.held = None;
        self.update(cx);
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Now ------------
// The running compile with its stage, name, big percent and time left, Pause or Resume and a quiet X to stop it.
// The percent's tooltip holds the counts, what was refused or skipped and any memory limit.

struct StageBar {
    fills: Vec<LiveFill>,
    labels: Vec<NodeId>,
}

struct RunningCard {
    pane: NodeId,
    game_id: String,
    icon: GameIcon,
    dot: NodeId,
    stage: NodeId,
    name: NodeId,
    percent_hint: Hint,
    percent: NodeId,
    left: NodeId,
    pause: IconButton,
    stop: IconButton,
    stages: StageBar,
    graph: Option<RateGraph>,
    held: Option<bool>,
}

// Builds the Pause button, or Resume while the queue is paused.
fn pause_props(paused: bool) -> IconButtonProps {
    let (key, shape) = if paused { ("shaders.queue.resume", PLAY) } else { ("shaders.queue.pause", PAUSE) };
    IconButtonProps { label: t(key), icon: glyph(shape, 14.0), look: icon_look(), ..IconButtonProps::default() }
}

// Builds the quiet X that stops the running game and takes it off the queue.
fn now_stop_props(game_id: &str) -> IconButtonProps {
    IconButtonProps {
        label: tv("shaders.row.stopFor", &named(game_id)),
        tip: Some(t("shaders.queue.stopRemove")),
        placement: Placement::Left,
        icon: glyph(X, 14.0),
        look: quiet_look(),
        ..IconButtonProps::default()
    }
}

impl RunningCard {
    // Plants the running card with its header, numbers, buttons, three stage bars and speed graph.
    fn plant(cx: &mut Cx, parent: NodeId, game_id: &str) -> Option<RunningCard> {
        let scene = cx.scene()?;
        let pane = pane(scene, parent, &t("shaders.overview.now"));
        scene.set_style(pane, Style { padding: framed(Edges::all(20.0)), ..column(18.0) });
        let top = put(scene, pane, Content::Group, row(16.0));
        let icon = GameIcon::plant(cx, top, game_id, 56.0, false);
        let scene = cx.scene()?;
        let info = put(scene, top, Content::Group, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..column(5.0) });
        let stage_row = put(scene, info, Content::Group, Style { min: (Dim::Px(0.0), Dim::Auto), ..row(6.0) });
        let dot = status_dot(scene, stage_row, white(1.0));
        let stage = put(scene, stage_row, plain_text(), Style { grow: 1.0, ..grown() });
        let name = put(scene, info, plain_text(), grown());
        let numbers = Style { direction: Direction::Column, align: Align::End, gap: (0.0, 6.0), shrink: 0.0, ..flow() };
        let numbers = put(scene, top, Content::Group, numbers);
        let percent_hint = Hint::plant(cx, numbers, HintProps { wrap: Some(WRAPPED), ..HintProps::default() });
        let scene = cx.scene()?;
        let percent = put(scene, percent_hint.node, plain_text(), flow());
        let left = put(scene, numbers, plain_text(), flow());
        let buttons = put(scene, top, Content::Group, Style { shrink: 0.0, ..row(2.0) });
        let pause = IconButton::plant(cx, buttons, pause_props(false));
        let stop = IconButton::plant(cx, buttons, now_stop_props(game_id));
        let scene = cx.scene()?;
        let block = put(scene, pane, Content::Group, column(8.0));
        let bars = put(scene, block, Content::Group, row(3.0));
        let names = put(scene, block, Content::Group, row(3.0));
        let mut fills = Vec::new();
        let mut labels = Vec::new();
        for _ in 0..3 {
            let Some(scene) = cx.scene() else {
                break;
            };
            let slot = put(scene, bars, Content::Group, Style { grow: 1.0, basis: Dim::Px(0.0), ..column(0.0) });
            let bar = track(scene, slot, STAGE_H);
            let style = Style { grow: 1.0, basis: Dim::Px(0.0), ..grown() };
            labels.push(put(scene, names, plain_text(), style));
            fills.push(LiveFill::plant(cx, bar, STAGE_H, FillProps::default()));
        }
        let graph = RateGraph::plant(cx, pane);
        let stages = StageBar { fills, labels };
        let game_id = game_id.to_string();
        Some(RunningCard {
            pane,
            game_id,
            icon,
            dot,
            stage,
            name,
            percent_hint,
            percent,
            left,
            pause,
            stop,
            stages,
            graph,
            held: None,
        })
    }

    // Redraws the running card from the job's progress, its stages and its speed samples.
    fn update(
        &mut self,
        cx: &mut Cx,
        item: &ShaderQueueItem,
        game: Option<&ShaderGameStatus>,
        paused: bool,
    ) {
        let job = cx.stores.shaders.jobs.get(&item.game_id).cloned();
        let rates = cx.stores.shaders.rates.get(&item.game_id).map(|rates| rates.values.clone()).unwrap_or_default();
        let name = shader_game_name(&item.game_id);
        let progress = head_progress(item, job.as_ref(), paused, game);
        let left = match (progress.stalled, progress.left.is_empty()) {
            (true, _) => String::new(),
            (false, true) if progress.held => String::new(),
            (false, true) => fmt_secs(estimate_of(item, game)),
            (false, false) => progress.left.clone(),
        };
        let staged = stages(item, job.as_ref(), progress.percent);
        self.game_id.clone_from(&item.game_id);
        self.icon.set(cx, &item.game_id, false);
        self.pause.set(cx, pause_props(paused));
        self.stop.set(cx, now_stop_props(&item.game_id));
        let tip = [progress.text.clone(), progress.threads.clone()].into_iter().filter(|part| !part.is_empty());
        let tip = Some(tip.collect::<Vec<_>>().join(" · "));
        self.percent_hint.set(cx, HintProps { tip, wrap: Some(WRAPPED), ..HintProps::default() });
        for (at, fill) in self.stages.fills.iter_mut().enumerate() {
            let props =
                FillProps { value: staged.fills[at], shimmer: at == staged.current && !progress.held, color: None };
            fill.set(cx, STAGE_H, props);
        }
        if let Some(graph) = self.graph.as_mut() {
            graph.set(cx, &rates, &tv("shaders.overview.rateChartFor", &[game_arg(&name)]));
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let ink = if progress.held { AMBER_300 } else { white(1.0) };
        scene.set_content(self.dot, Content::Box(plate(ink, None, 3.5)));
        scene.set_content(self.stage, micro(&progress.stage, ink));
        scene.set_content(self.name, heading(&name));
        let shown_percent = if progress.counted { fmt_percent(progress.percent) } else { "–".to_string() };
        scene.set_content(self.percent, hero(&shown_percent));
        let left_words = tv("shaders.queue.left", &[("time", Arg::Text(left.clone()))]);
        scene.set_content(self.left, micro(&left_words, white(0.55)));
        scene.set_style(self.left, shown(flow(), !left.is_empty()));
        let value = match progress.counted {
            true => Value::Number { now: progress.percent.round(), min: 0.0, max: 100.0, step: 1.0 },
            false => Value::Text(progress.stage.clone()),
        };
        let bar_name = tv("shaders.row.progress", &[game_arg(&name)]);
        scene.set_access(self.percent, Access { value: Some(value), ..Access::new(Role::ProgressBar, &bar_name) });
        for (at, label) in self.stages.labels.iter().enumerate() {
            let ink = match at.cmp(&staged.current) {
                std::cmp::Ordering::Less => white(0.6),
                std::cmp::Ordering::Equal => white(1.0),
                std::cmp::Ordering::Greater => white(0.45),
            };
            scene.set_content(*label, micro(&staged.labels[at], ink));
        }
        if self.held != Some(progress.held) {
            set_pulse(scene, self.dot, !progress.held);
            self.held = Some(progress.held);
        }
    }

    // Pauses or resumes the queue, or stops the running game, telling whether the card took the event.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut took = self.icon.event(cx, event) | self.percent_hint.event(cx, event);
        for fill in self.stages.fills.iter_mut() {
            took |= fill.event(cx, event);
        }
        if took {
            return true;
        }
        if self.pause.event(cx, event).is_some() {
            let paused = cx.stores.shaders.queue.paused;
            pause_queue(cx, !paused);
        } else if self.stop.event(cx, event).is_some() {
            let id = self.game_id.clone();
            remove_from_queue(cx, &id);
        } else {
            return false;
        }
        true
    }
}

// ------------ Shader Charts ------------
// The two chart shapes on the Shaders page: an 8 px stacked bar against a total or a limit, and the compile speed as
// a 72 px line graph, its area a faint white wash, a ringed dot on its newest point and the speed under it.

const VIEW_H: f32 = 32.0;
const GRAPH_H: f32 = 72.0;
const BAR_H: f32 = 8.0;
const GROW_MS: u32 = 1000;
const SEGMENT_GAP: f32 = 2.0;

// ------------ Stacked Bar ------------
// The parts side by side in one well, as wide together as their total is of `max`, each at least 3 px, 2 px apart;
// the well's round ends clip them. It grows in from the left when it first shows.

#[derive(Clone, Debug, PartialEq)]
pub struct ChartPart {
    pub key: String,
    pub value: f64,
    pub color: Color,
}

// Gives the bar's width as the percent its parts' total is of the maximum, zero when there is none.
pub fn stack_width(parts: &[ChartPart], max: f64) -> f32 {
    let total: f64 = parts.iter().map(|part| part.value.max(0.0)).sum();
    if max <= 0.0 {
        return 0.0;
    }
    let share = total / max * 100.0;
    (if share.is_finite() { share } else { 0.0 }).clamp(0.0, 100.0) as f32
}

pub struct StackBar {
    pub node: NodeId,
    inner: NodeId,
    segments: Vec<NodeId>,
    drawn: Option<(Vec<ChartPart>, f64, String)>,
}

impl StackBar {
    // Plants an empty stacked bar in its rounded well, growing in from the left unless motion is reduced.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> StackBar {
        let Some(scene) = cx.scene() else {
            return StackBar { node: parent, inner: parent, segments: Vec::new(), drawn: None };
        };
        let radius = pill(BAR_H);
        let node = scene.add(parent, Content::Box(BoxLook { radius, ..super::progress_track() }));
        scene.set_style(node, Style { size: (Dim::Auto, Dim::Px(BAR_H)), shrink: 0.0, ..flow() });
        scene.set_clip(node, Clip::Rounded(radius));
        let inner = scene.add(node, Content::Group);
        scene.set_input(inner, Input { hit: Hit::None, ..Input::default() });
        scene.set_origin(inner, (0.0, 0.5));
        if !reduced() {
            scene.set(inner, Property::ScaleX, 0.0);
            scene.animate(inner, &[(Property::ScaleX, 1.0)], Timed { curve: EASE_OUT_SOFT, ms: GROW_MS });
        }
        StackBar { node, inner, segments: Vec::new(), drawn: None }
    }

    // Draws the bar's parts against the maximum with its screen reader label.
    pub fn set(&mut self, cx: &mut Cx, parts: Vec<ChartPart>, max: f64, label: &str) {
        if let Some(scene) = cx.scene() {
            self.draw(scene, parts, max, label);
        }
    }

    // Redraws the bar's segments only when the parts, maximum or label changed, skipping empty parts.
    fn draw(&mut self, scene: &mut Scene, parts: Vec<ChartPart>, max: f64, label: &str) {
        let wanted = (parts, max, label.to_string());
        if self.drawn.as_ref() == Some(&wanted) {
            return;
        }
        let (parts, max, label) = wanted;
        let width = stack_width(&parts, max);
        let style =
            Style { direction: Direction::Row, gap: (SEGMENT_GAP, 0.0), size: (Dim::Pct(width), Dim::Auto), ..flow() };
        scene.set_style(self.inner, style);
        scene.set_access(self.node, Access::new(Role::Image, &label));
        let shown_parts: Vec<&ChartPart> = parts.iter().filter(|part| part.value > 0.0).collect();
        while self.segments.len() > shown_parts.len() {
            if let Some(gone) = self.segments.pop() {
                scene.remove(gone);
            }
        }
        while self.segments.len() < shown_parts.len() {
            let segment = scene.add(self.inner, Content::Box(BoxLook::default()));
            self.segments.push(segment);
        }
        for (segment, part) in self.segments.iter().zip(&shown_parts) {
            scene.set_content(*segment, Content::Box(BoxLook { fill: Fill::Solid(part.color), ..BoxLook::default() }));
            let style = Style {
                grow: part.value as f32,
                shrink: 1.0,
                basis: Dim::Px(0.0),
                min: (Dim::Px(3.0), Dim::Auto),
                ..flow()
            };
            scene.set_style(*segment, style);
        }
        self.drawn = Some((parts, max, label));
    }
}

// ------------ Rate Graph ------------
// The compile speed of the running game: up to thirty samples spread so the newest sits at the right edge, scaled
// to 1.15 times the peak. Under two samples it only says it is measuring.

#[derive(Clone, Debug, PartialEq)]
pub struct RatePlot {
    pub points: Vec<(f32, f32)>,
    pub peak: f64,
    pub current: f64,
    pub end: (f32, f32),
}

// Turns the last thirty speed samples into graph points with the newest at the right edge.
pub fn rate_plot(values: &[f64]) -> RatePlot {
    let samples = &values[values.len().saturating_sub(RATE_SAMPLES)..];
    let peak = samples.iter().fold(0.0f64, |a, b| a.max(*b));
    let current = samples.last().copied().unwrap_or(0.0);
    let scale = peak.max(1.0) * 1.15;
    let span = (RATE_SAMPLES - 1) as f32;
    let x = |i: usize| (RATE_SAMPLES - samples.len() + i) as f32 / span * 100.0;
    let y = |v: f64| VIEW_H - (v.max(0.0) / scale) as f32 * VIEW_H;
    let points: Vec<(f32, f32)> = samples.iter().enumerate().map(|(i, v)| (x(i), y(*v))).collect();
    let end = points.last().copied().unwrap_or((0.0, VIEW_H));
    RatePlot { points, peak, current, end }
}

// Gives the current speed under the graph, or the measuring note under two samples.
pub fn rate_caption(plot: &RatePlot) -> String {
    if plot.points.len() > 1 {
        tv("shaders.queue.ratePerSecond", &[("rate", Arg::Text(num(plot.current.round())))])
    } else {
        t("shaders.overview.rateWaiting")
    }
}

// Builds the line graph's look with its faint white area under the line.
fn chart_look(points: Vec<(f32, f32)>) -> PathLook {
    PathLook {
        shape: Shape::Line { points, area: Some(Fill::Solid(white(0.07))) },
        view: (100.0, VIEW_H),
        stroke: Some((1.5, white(1.0))),
        fill: None,
        round: true,
        fixed_stroke: true,
    }
}

// Places the ringed dot centred on the graph's newest point.
fn dot_style(end: (f32, f32)) -> Style {
    let inset =
        Edges { top: Dim::Pct(end.1 / VIEW_H * 100.0), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Pct(end.0) };
    let margin = Edges { top: Dim::Px(-3.5), right: Dim::Px(0.0), bottom: Dim::Px(0.0), left: Dim::Px(-3.5) };
    Style { position: Position::Absolute, inset, margin, size: (Dim::Px(7.0), Dim::Px(7.0)), ..Style::default() }
}

// Gives a style that covers its parent exactly.
fn fill_all() -> Style {
    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() }
}

pub struct RateGraph {
    pub node: NodeId,
    path: NodeId,
    dot: NodeId,
    caption: NodeId,
    drawn: Option<(Vec<f64>, String, String)>,
}

impl RateGraph {
    // Plants the speed graph with its line, hidden end dot and caption.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Option<RateGraph> {
        let scene = cx.scene()?;
        let style = Style { size: (Dim::Auto, Dim::Px(GRAPH_H)), shrink: 0.0, ..flow() };
        let node = put(scene, parent, Content::Group, style);
        scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
        let path = put(scene, node, Content::Path(chart_look(Vec::new())), fill_all());
        let ring = Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 3.0, color: white(0.18), inset: false };
        let look = BoxLook { shadows: vec![ring], ..plate(white(1.0), None, 3.5) };
        let dot = put(scene, node, Content::Box(look), shown(dot_style((100.0, VIEW_H)), false));
        let inset = Edges { top: Dim::Auto, right: Dim::Auto, bottom: Dim::Px(4.0), left: Dim::Px(0.0) };
        let caption = put(scene, node, plain_text(), Style { position: Position::Absolute, inset, ..Style::default() });
        Some(RateGraph { node, path, dot, caption, drawn: None })
    }

    // Redraws the graph and caption from the samples when they or the label changed.
    pub fn set(&mut self, cx: &mut Cx, values: &[f64], label: &str) {
        let plot = rate_plot(values);
        let caption = rate_caption(&plot);
        let drawn = (values.to_vec(), caption, label.to_string());
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let drawing = plot.points.len() > 1;
        scene.set_content(self.path, Content::Path(chart_look(if drawing { plot.points.clone() } else { Vec::new() })));
        scene.set_style(self.path, shown(fill_all(), drawing));
        let named = format!("{label}, {}", drawn.1);
        scene.set_access(self.node, Access::new(Role::Image, &named));
        scene.set_style(self.dot, shown(dot_style(plot.end), drawing));
        scene.set_content(self.caption, micro(&drawn.1, white(0.55)));
        self.drawn = Some(drawn);
    }
}

// ------------ Shader Options ------------
// The Options view, one centred column of four groups: when to compile, compile speed, the shader cache, and recording
// and sharing. Every row is a title, one line about it and one control.

const SCROLL_MARGIN: f32 = 16.0;
const SAID_FOR: Duration = Duration::from_secs(6);
const MEMORY_STEPS_GB: [f64; 16] =
    [2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0, 24.0, 32.0, 48.0, 64.0, 96.0, 128.0, 192.0, 256.0, 384.0];

// ------------ The Rows ------------
// Each option, the setting it saves (the cache size and the cleanup switch go through the backend instead), its words,
// and whether it rests while pre-compiling is off.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Opt {
    Precompile,
    BeforeLaunch,
    Background,
    RayTracing,
    Threads,
    BackgroundThreads,
    Memory,
    CacheSize,
    Cleanup,
    ShareDownload,
    ShareUpload,
    RecordLimit,
}

const GROUPS: [(OptionsGroup, &[Opt]); 4] = [
    (OptionsGroup::Compiling, &[Opt::Precompile, Opt::BeforeLaunch, Opt::Background, Opt::RayTracing]),
    (OptionsGroup::Speed, &[Opt::Threads, Opt::BackgroundThreads, Opt::Memory]),
    (OptionsGroup::Cache, &[Opt::CacheSize, Opt::Cleanup]),
    (OptionsGroup::Sharing, &[Opt::ShareDownload, Opt::ShareUpload, Opt::RecordLimit]),
];

impl Opt {
    // Gives the setting an option saves, empty for the two rows the backend handles.
    fn key(self) -> &'static str {
        match self {
            Opt::Precompile => "shaderPrecompile",
            Opt::BeforeLaunch => "shaderBeforeLaunch",
            Opt::Background => "shaderBackground",
            Opt::RayTracing => "shaderRayTracing",
            Opt::Threads => "shaderThreads",
            Opt::BackgroundThreads => "shaderBackgroundThreads",
            Opt::Memory => "shaderCompileMemory",
            Opt::CacheSize | Opt::Cleanup => "",
            Opt::ShareDownload => "shaderShareDownload",
            Opt::ShareUpload => "shaderShareUpload",
            Opt::RecordLimit => "shaderRecordLimit",
        }
    }

    // Gives the translation keys of an option's title and description.
    fn words(self) -> (&'static str, &'static str) {
        match self {
            Opt::Precompile => ("shaders.options.precompile.title", "shaders.options.precompile.description"),
            Opt::BeforeLaunch => ("shaders.options.beforeLaunch.title", "shaders.options.beforeLaunch.description"),
            Opt::Background => ("shaders.options.background.title", "shaders.options.background.description"),
            Opt::RayTracing => ("shaders.options.rayTracing.title", "shaders.options.rayTracing.description"),
            Opt::Threads => ("shaders.options.threads.title", "shaders.options.threads.description"),
            Opt::BackgroundThreads => {
                ("shaders.options.backgroundThreads.title", "shaders.options.backgroundThreads.description")
            }
            Opt::Memory => ("shaders.options.memory.title", "shaders.options.memory.description"),
            Opt::CacheSize => ("shaders.options.cacheSize.title", "shaders.options.cacheSize.description"),
            Opt::Cleanup => ("shaders.options.cleanup.title", "shaders.options.cleanup.description"),
            Opt::ShareDownload => ("shaders.options.shareDownload.title", "shaders.options.shareDownload.description"),
            Opt::ShareUpload => ("shaders.options.shareUpload.title", "shaders.options.shareUpload.description"),
            Opt::RecordLimit => ("shaders.options.recordLimit.title", "shaders.options.recordLimit.description"),
        }
    }

    // Tells whether an option is greyed out while pre-compiling is off.
    fn rests_while_off(self) -> bool {
        matches!(self, Opt::BeforeLaunch | Opt::Background | Opt::RayTracing | Opt::ShareDownload | Opt::ShareUpload)
    }
}

// ------------ Choices ------------
// Threads: Automatic, then 1 up to this PC's count. Memory: Automatic, then whole gigabytes from 2 up to what this
// PC allows, a saved size kept among them. The recording limits, a saved odd one first.

// Lists the thread choices: Automatic, then 1 up to this PC's thread count.
pub fn thread_options(max: f64) -> Vec<(String, String)> {
    let of = |n: u32| tv("shaders.options.of", &[("count", Arg::Number(f64::from(n))), ("max", Arg::Number(max))]);
    let most = max.max(0.0) as u32;
    let counts = (1..=most).map(|n| (n.to_string(), of(n)));
    std::iter::once(("0".to_string(), t("shaders.options.automatic"))).chain(counts).collect()
}

// Gives the thread choice for a saved count, Automatic when none is saved, capped at the maximum.
pub fn thread_value(saved: f64, max: f64) -> String {
    if saved.is_nan() || saved <= 0.0 {
        return "0".to_string();
    }
    (saved.min(max.max(1.0)).round() as u32).to_string()
}

// Lists the memory choices: Automatic, then whole gigabytes up to this PC's limit, keeping a saved size.
pub fn memory_options(max: f64, saved: f64) -> Vec<(String, String)> {
    let top = max.floor();
    let mut steps: Vec<f64> = MEMORY_STEPS_GB.iter().copied().filter(|gb| *gb <= top).collect();
    for gb in [top, saved] {
        if (2.0..=top).contains(&gb) && gb.fract() == 0.0 && !steps.contains(&gb) {
            steps.push(gb);
        }
    }
    steps.sort_by(f64::total_cmp);
    let sized =
        steps.into_iter().map(|gb| (gb.to_string(), tv("shaders.options.memory.value", &[("gb", Arg::Number(gb))])));
    std::iter::once(("0".to_string(), t("shaders.options.automatic"))).chain(sized).collect()
}

// Gives the memory choice for a saved size, Automatic when none is saved, kept between 2 GB and the limit.
pub fn memory_value(saved: f64, max: f64) -> String {
    if saved.is_nan() || saved <= 0.0 {
        return "0".to_string();
    }
    saved.min(max.floor()).max(2.0).round().to_string()
}

// Lists the recording size limits, putting an odd saved limit first.
fn record_limits(saved: f64) -> Vec<(String, String)> {
    let mut limits = RECORD_LIMITS_MB.to_vec();
    if !limits.contains(&saved) {
        limits.insert(0, saved);
    }
    let named = |mb: f64| if mb == 0.0 { t("shaders.options.recordLimit.unlimited") } else { record_limit_text(mb) };
    limits.into_iter().map(|mb| (mb.to_string(), named(mb))).collect()
}

// ------------ The Cache Rows ------------
// NVIDIA's limit is picked from a list, AMD's fixed and Intel's per game sizes are only shown, else no row.
// The cleanup switch is for NVIDIA only, where Windows keeps a cache that Storage Sense can empty.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CacheShape {
    Choose,
    Fixed(f64),
    PerGame(f64),
    Hidden,
}

// Keeps a number only when it is set, nonzero and not NaN, and gives nothing otherwise.
fn truthy(n: Option<f64>) -> Option<f64> {
    n.filter(|n| *n != 0.0 && !n.is_nan())
}

// Tells how the cache size row shows: a choice, a fixed size, a per game size, or hidden.
pub fn cache_shape(overview: &ShaderOverview) -> CacheShape {
    let cache = &overview.cache;
    if let Some(bytes) = truthy(cache.fixed_cap_bytes) {
        CacheShape::Fixed(bytes)
    } else if let Some(bytes) = truthy(cache.game_cap_bytes) {
        CacheShape::PerGame(bytes)
    } else if cache.can_change {
        CacheShape::Choose
    } else {
        CacheShape::Hidden
    }
}

// Tells whether the disk cleanup switch shows, only on NVIDIA when Windows has the cache.
pub fn shows_cleanup(overview: &ShaderOverview) -> bool {
    let nvidia = overview.gpu.as_ref().is_some_and(|gpu| gpu.vendor == ShaderVendor::Nvidia);
    nvidia && overview.cleanup.as_ref().is_some_and(|cleanup| cleanup.present)
}

// ------------ What A Row Shows ------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OptionShape {
    Toggle,
    Segments,
    Select,
    Text,
    Hidden,
}

#[derive(Clone, Debug, PartialEq)]
struct Model {
    shape: OptionShape,
    title: String,
    description: String,
    rests: bool,
    disabled: bool,
    value: String,
    options: Vec<(String, String)>,
}

// Gives a setting's saved value, or its default when it was never saved.
fn value_of(cx: &Cx, id: &str) -> String {
    let saved = cx.stores.settings.values.get(id).cloned();
    saved.or_else(|| default_value(id).map(str::to_string)).unwrap_or_default()
}

// Gives a setting's value as a finite number, or zero.
fn number_of(cx: &Cx, id: &str) -> f64 {
    value_of(cx, id).trim().parse::<f64>().ok().filter(|n| n.is_finite()).unwrap_or(0.0)
}

// Lists the segment choices for the before launch or background option.
fn segment_options(opt: Opt) -> Vec<(String, String)> {
    match opt {
        Opt::BeforeLaunch => BEFORE_LAUNCH_MODES
            .iter()
            .map(|value| (value.to_string(), t(&format!("settings.items.shaderBeforeLaunch.options.{value}"))))
            .collect(),
        _ => {
            let option =
                |value: ShaderBackground| t(&format!("settings.items.shaderBackground.options.{}", value.as_str()));
            BACKGROUND_MODES.iter().map(|value| (value.as_str().to_string(), option(*value))).collect()
        }
    }
}

// Works out what an option's row shows: its control, words, value, choices and whether it rests.
fn model(cx: &mut Cx, opt: Opt, overview: &ShaderOverview) -> Model {
    let (title, description) = opt.words();
    let on = master(&cx.stores.settings.values);
    let rests = opt.rests_while_off() && !on;
    let base = Model {
        shape: OptionShape::Toggle,
        title: t(title),
        description: t(description),
        rests,
        disabled: rests,
        value: value_of(cx, opt.key()),
        options: Vec::new(),
    };
    let toggle = |checked: bool| Model { value: checked.to_string(), ..base.clone() };
    match opt {
        Opt::Precompile => toggle(on),
        Opt::RayTracing | Opt::ShareDownload => toggle(base.value != "false"),
        Opt::ShareUpload => {
            let vendor = overview.gpu.as_ref().map(|gpu| gpu.vendor);
            Model { description: t(share_upload_key(vendor)), ..toggle(base.value != "false") }
        }
        Opt::BeforeLaunch => Model { shape: OptionShape::Segments, options: segment_options(opt), ..base },
        Opt::Background => {
            let value = background_mode_of(Some(&base.value)).as_str().to_string();
            Model { shape: OptionShape::Segments, options: segment_options(opt), value, ..base }
        }
        Opt::Threads | Opt::BackgroundThreads => {
            let max = overview.threads.max;
            let value = thread_value(number_of(cx, opt.key()), max);
            Model { shape: OptionShape::Select, options: thread_options(max), value, ..base }
        }
        Opt::Memory => {
            let (saved, max) = (number_of(cx, opt.key()), overview.memory.max);
            Model {
                shape: OptionShape::Select,
                options: memory_options(max, saved),
                value: memory_value(saved, max),
                ..base
            }
        }
        Opt::RecordLimit => {
            let saved = number_of(cx, opt.key());
            Model { shape: OptionShape::Select, options: record_limits(saved), value: saved.to_string(), ..base }
        }
        Opt::CacheSize => options_cache_model(cx, base, overview),
        Opt::Cleanup => {
            let note = heard(cx, Which::Cleanup);
            let kept = overview.cleanup.as_ref().is_some_and(|cleanup| cleanup.kept);
            let shape = if shows_cleanup(overview) { OptionShape::Toggle } else { OptionShape::Hidden };
            let value = note.asked.clone().unwrap_or_else(|| kept.to_string());
            let description = if note.message.is_empty() { base.description.clone() } else { note.message };
            Model { shape, value, description, disabled: note.busy, ..base }
        }
    }
}

// Works out the cache size row from the card's cache, with the last message when applying.
fn options_cache_model(cx: &mut Cx, base: Model, overview: &ShaderOverview) -> Model {
    let size = |bytes: f64| [("size", Arg::Text(fmt_bytes(bytes)))];
    match cache_shape(overview) {
        CacheShape::Fixed(bytes) => Model {
            shape: OptionShape::Text,
            value: fmt_bytes(bytes),
            description: t("shaders.options.cacheSize.fixed"),
            ..base
        },
        CacheShape::PerGame(bytes) => Model {
            shape: OptionShape::Text,
            value: tv("shaders.cache.perGame", &size(bytes)),
            description: t("shaders.options.cacheSize.perGame"),
            ..base
        },
        CacheShape::Choose => {
            let note = heard(cx, Which::Cache);
            let value = note.asked.clone().unwrap_or_else(|| cache_size_value(overview.cache.limit.as_ref()));
            let description = if note.message.is_empty() { base.description.clone() } else { note.message };
            Model {
                shape: OptionShape::Select,
                options: cache_size_options(&value),
                value,
                description,
                disabled: note.busy,
                ..base
            }
        }
        CacheShape::Hidden => Model { shape: OptionShape::Hidden, ..base },
    }
}

// ------------ One Row ------------
// A setting card in a wrap that carries the hairline above it; the control is planted again when its shape changes,
// and a hidden row leaves layout.

enum Control {
    None,
    Toggle(Toggle),
    Segments(SegmentedControl),
    Select(Select),
    Text(NodeId),
}

// Builds a box with a faint top hairline, or a plain one.
fn rule_top(on: bool) -> BoxLook {
    let sides = Sides { top: true, right: false, bottom: false, left: false };
    let border = on.then_some(Border { width: 1.0, color: white(0.06), sides, dashed: false });
    BoxLook { border, ..BoxLook::default() }
}

// Gives a row wrap's style with room for its top hairline, left out of layout when hidden.
fn wrap_style(ruled_top: bool, visible: bool) -> Style {
    shown(Style { padding: ruled(Edges::all(0.0), ruled_top, false), ..column(0.0) }, visible)
}

struct Row {
    opt: Opt,
    wrap: NodeId,
    card: SettingCard,
    control: Control,
    shape: OptionShape,
}

impl Row {
    // Plants an empty, hidden row with its setting card.
    fn plant(cx: &mut Cx, parent: NodeId, opt: Opt) -> Option<Row> {
        let wrap =
            cx.scene().map(|scene| put(scene, parent, Content::Box(rule_top(false)), wrap_style(false, false)))?;
        let card = SettingCard::plant(cx, wrap, CardProps::default());
        Some(Row { opt, wrap, card, control: Control::None, shape: OptionShape::Hidden })
    }

    // Removes the row's old control and plants the one its new shape needs.
    fn replant(&mut self, cx: &mut Cx, model: &Model) {
        match std::mem::replace(&mut self.control, Control::None) {
            Control::Select(select) => select.remove(cx),
            Control::Toggle(toggle) => toggle.remove(cx),
            Control::Segments(control) => {
                if let Some(scene) = cx.scene() {
                    scene.remove(control.node);
                }
            }
            Control::Text(node) => {
                if let Some(scene) = cx.scene() {
                    scene.remove(node);
                }
            }
            Control::None => {}
        }
        let parent = self.card.control;
        self.control = match model.shape {
            OptionShape::Toggle => Control::Toggle(Toggle::plant(cx, parent, ToggleProps::default())),
            OptionShape::Segments => Control::Segments(SegmentedControl::plant(cx, parent, SegmentProps::default())),
            OptionShape::Select => Control::Select(Select::plant(cx, parent, SelectProps::default())),
            OptionShape::Text => {
                cx.scene().map_or(Control::None, |scene| Control::Text(put(scene, parent, plain_text(), flow())))
            }
            OptionShape::Hidden => Control::None,
        };
        self.shape = model.shape;
    }

    // Updates the row's control, card words and hairline, planting a new control when the shape changed.
    fn update(&mut self, cx: &mut Cx, model: &Model, ruled_top: bool) {
        if model.shape != self.shape {
            self.replant(cx, model);
        }
        let aria = Some(model.title.clone());
        match &mut self.control {
            Control::Toggle(toggle) => {
                let props =
                    ToggleProps { checked: model.value == "true", disabled: model.disabled, aria, compact: false };
                toggle.set(cx, props);
            }
            Control::Segments(control) => {
                let props = SegmentProps {
                    options: model.options.clone(),
                    value: model.value.clone(),
                    disabled: model.disabled,
                    aria,
                    ..SegmentProps::default()
                };
                control.set(cx, props);
            }
            Control::Select(select) => {
                let props = SelectProps {
                    value: model.value.clone(),
                    options: model.options.clone(),
                    disabled: model.disabled,
                    aria,
                };
                select.set(cx, props);
            }
            Control::Text(node) => {
                if let Some(scene) = cx.scene() {
                    scene.set_content(*node, tabular(words(&model.value, 13.0, 500, white(0.85))));
                }
            }
            Control::None => {}
        }
        let props = CardProps {
            title: model.title.clone(),
            description: Some(model.description.clone()),
            disabled: model.rests,
            ..CardProps::default()
        };
        self.card.set(cx, props);
        if let Some(scene) = cx.scene() {
            scene.set_content(self.wrap, Content::Box(rule_top(ruled_top)));
            scene.set_style(self.wrap, wrap_style(ruled_top, model.shape != OptionShape::Hidden));
        }
    }

    // Gives the value the user picked in the row's control, or nothing.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<String> {
        match &mut self.control {
            Control::Toggle(toggle) => toggle.event(cx, event).map(|on| on.to_string()),
            Control::Segments(control) => control.event(cx, event),
            Control::Select(select) => select.event(cx, event),
            Control::Text(_) | Control::None => None,
        }
    }

    // Removes the row's dropdown so its open list does not linger.
    fn remove(self, cx: &mut Cx) {
        if let Control::Select(select) = self.control {
            select.remove(cx);
        }
    }
}

// ------------ The Sharing Line ------------
// Under the sharing group, only while peebify.net sharing is in trouble: what is wrong, and Check now where a check
// can help.

struct SharingLine {
    node: NodeId,
    text: NodeId,
    check: CardLink,
}

// Gives the sharing line's style, left out of layout when sharing is fine.
fn line_style(on: bool) -> Style {
    let margin = Edges { top: Dim::Px(10.0), ..Edges::all(Dim::Px(0.0)) };
    let padding = Edges { left: 4.0, right: 4.0, ..Edges::all(0.0) };
    shown(Style { wrap: true, gap: (12.0, 4.0), margin, padding, ..flow() }, on)
}

impl SharingLine {
    // Plants the hidden sharing line with its text and Check now link.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<SharingLine> {
        let scene = cx.scene()?;
        let node = put(scene, parent, Content::Group, line_style(false));
        let text = put(scene, node, plain_text(), grown());
        let check = CardLink::plant(cx, node, &t("shaders.cloud.checkNow"));
        Some(SharingLine { node, text, check })
    }

    // Shows what is wrong with sharing and Check now where a check can help, or hides the line.
    fn update(&mut self, cx: &mut Cx, overview: &ShaderOverview) {
        let cloud = cx.stores.shaders.cloud.clone().unwrap_or_else(|| overview.cloud.clone());
        let line = cloud_line(&cloud, text::now(cx.ui));
        self.check.set(cx, &t("shaders.cloud.checkNow"));
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_style(self.node, line_style(sharing_trouble(&cloud)));
        let mut look = words(&tv(line.key, &line.vars), 12.5, 400, white(0.6));
        (look.wrap, look.line_height) = (Some(100_000.0), super::LEADING_SNUG);
        scene.set_content(self.text, Content::Text(look));
        let link = Style { shrink: 0.0, ..flow() };
        scene.set_style(self.check.node, shown(link, offers_check_now(&cloud)));
    }

    // Asks the backend to sync shared shaders when Check now is pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.check.event(cx, event).is_none() {
            return false;
        }
        sync_shared_shaders(cx, |_, _, _| {});
        true
    }
}

// ------------ Groups ------------
// Each group is a heading over a divided pane, an anchor the other views can bring up; a group with no row to show
// leaves layout.

struct Group {
    section: OptionsGroup,
    node: NodeId,
    heading: NodeId,
    rows: Vec<Row>,
}

// Plants a group's rising block with its heading and clipped pane, watching its size.
fn plant_group(scene: &mut Scene, parent: NodeId, index: usize) -> (NodeId, NodeId, NodeId) {
    let node = rise(scene, parent, index);
    scene.watch_size(node, true);
    let heading = scene.add(node, plain_text());
    let margin = Edges { top: Dim::Px(0.0), right: Dim::Px(4.0), bottom: Dim::Px(10.0), left: Dim::Px(4.0) };
    scene.set_style(heading, Style { margin, ..flow() });
    let pane = pane(scene, node, "");
    scene.set_clip(pane, Clip::Rounded(Corners::all(super::RADIUS_UI)));
    (node, heading, pane)
}

// Builds a group heading in small uppercase letters.
fn heading_look(text: &str, color: Color) -> Content {
    let mut look = words(text, 12.0, 600, color);
    (look.upper, look.tracking_em) = (true, 0.07);
    Content::Text(look)
}

// ------------ The View ------------
// The groups in one column at most 720 px wide, 28 px apart. Bringing a group up waits until layout has placed it,
// then scrolls the page so the group sits 16 px under its top.

pub struct ShaderOptions {
    node: NodeId,
    groups: Vec<Group>,
    sharing: Option<SharingLine>,
    jump: Option<(OptionsGroup, NodeId)>,
}

impl ShaderOptions {
    // Plants the Options column with its four groups and rows and starts a new note generation.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> ShaderOptions {
        begin(cx);
        let mut options = ShaderOptions { node: parent, groups: Vec::new(), sharing: None, jump: None };
        let Some(scene) = cx.scene() else {
            return options;
        };
        options.node = scene.add(parent, Content::Group);
        let style = Style {
            max: (Dim::Px(720.0), Dim::Auto),
            size: (Dim::Pct(100.0), Dim::Auto),
            align_self: Some(Align::Center),
            ..column(28.0)
        };
        scene.set_style(options.node, Style { direction: Direction::Column, ..style });
        for (index, (section, opts)) in GROUPS.into_iter().enumerate() {
            let Some((node, heading, pane)) = cx.scene().map(|scene| plant_group(scene, options.node, index)) else {
                continue;
            };
            let rows = opts.iter().filter_map(|opt| Row::plant(cx, pane, *opt)).collect();
            if section == OptionsGroup::Sharing {
                options.sharing = SharingLine::plant(cx, node);
            }
            options.groups.push(Group { section, node, heading, rows });
        }
        options.update(cx, Changed::SHADERS);
        options
    }

    // Redraws every row and group from the overview, hiding groups that have nothing to show.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(Changed::SHADERS | Changed::SETTINGS | Changed::LANGUAGE) {
            return;
        }
        let Some(overview) = cx.stores.shaders.overview.clone() else {
            return;
        };
        for group in self.groups.iter_mut() {
            let mut first = true;
            for row in group.rows.iter_mut() {
                let model = model(cx, row.opt, &overview);
                let visible = model.shape != OptionShape::Hidden;
                row.update(cx, &model, visible && !first);
                first &= !visible;
            }
            let name = t(&format!("shaders.options.groups.{}", group.section.as_str()));
            if let Some(scene) = cx.scene() {
                scene.set_content(group.heading, heading_look(&name, white(0.7)));
                scene.set_access(
                    group.node,
                    Access { labelled_by: Some(group.heading), ..Access::new(Role::Region, &name) },
                );
                let style = Style { direction: Direction::Column, ..grown() };
                scene.set_style(group.node, shown(style, !first));
            }
        }
        if let Some(line) = self.sharing.as_mut() {
            line.update(cx, &overview);
        }
    }

    // Asks to bring a group up in the given scroll view once layout has placed it.
    pub fn jump(&mut self, cx: &mut Cx, section: OptionsGroup, viewport: Option<NodeId>) {
        let Some(viewport) = viewport else {
            return;
        };
        self.jump = Some((section, viewport));
        self.scroll(cx);
    }

    // Scrolls the view so the asked group sits 16 px under its top, once both are placed.
    fn scroll(&mut self, cx: &mut Cx) {
        let Some((section, viewport)) = self.jump else {
            return;
        };
        let Some(node) = self.groups.iter().find(|group| group.section == section).map(|group| group.node) else {
            return;
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        let (Some(anchor), Some(frame)) = (scene.bounds(node), scene.bounds(viewport)) else {
            return;
        };
        let offset = scroll::offset(scene, viewport) + anchor.y - frame.y - SCROLL_MARGIN;
        scroll::scroll_to(scene, viewport, offset.max(0.0), true);
        self.jump = None;
    }

    // Handles the rows and saves a picked value, sending the cache size and cleanup to the backend.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Sized { node, .. } = event {
            if self.jump.is_some_and(|(section, _)| self.groups.iter().any(|g| g.section == section && g.node == *node))
            {
                self.scroll(cx);
            }
        }
        let mut took = expire(cx, event);
        if let Some(line) = self.sharing.as_mut() {
            took |= line.event(cx, event);
        }
        let mut picked = None;
        for row in self.groups.iter_mut().flat_map(|group| group.rows.iter_mut()) {
            if let Some(value) = row.event(cx, event) {
                picked = Some((row.opt, value));
            }
        }
        let Some((opt, value)) = picked else {
            return took;
        };
        match opt {
            Opt::CacheSize => apply_cache_size(cx, &value),
            Opt::Cleanup => apply_cleanup(cx, value == "true"),
            _ => store::set(cx, opt.key(), &value),
        }
        true
    }

    // Removes the Options view and its rows' dropdowns from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        for group in self.groups.drain(..) {
            for row in group.rows {
                row.remove(cx);
            }
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ What Each Row Last Said ------------
// Each row's last message, kept beside the views because the backend answers after the turn that asked.
// Opening the Options starts a new generation so old answers are dropped, and a finished message clears itself.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Which {
    Cache,
    Cleanup,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Note {
    pub message: String,
    pub busy: bool,
    pub asked: Option<String>,
    generation: u64,
    timer: Option<u32>,
}

#[derive(Default)]
struct Notes {
    cache: Note,
    cleanup: Note,
}

// Gives the note kept for the cache row or the cleanup row.
fn note_of(notes: &mut Notes, which: Which) -> &mut Note {
    match which {
        Which::Cache => &mut notes.cache,
        Which::Cleanup => &mut notes.cleanup,
    }
}

// Starts a new generation for both rows, clearing their messages so late answers are ignored.
fn begin(cx: &mut Cx) {
    for which in [Which::Cache, Which::Cleanup] {
        let note = note_of(cx.ui.slot::<Notes>(), which);
        *note = Note { generation: note.generation + 1, ..Note::default() };
    }
}

// Returns a copy of what the given row last said.
fn heard(cx: &mut Cx, which: Which) -> Note {
    note_of(cx.ui.slot::<Notes>(), which).clone()
}

// Gives the row's current generation.
fn generation(cx: &mut Cx, which: Which) -> u64 {
    note_of(cx.ui.slot::<Notes>(), which).generation
}

// Sets the row's message when the generation still matches, timing out a finished one.
fn say(cx: &mut Cx, which: Which, generation: u64, message: String, asked: Option<String>) {
    if self::generation(cx, which) != generation {
        return;
    }
    let busy = asked.is_some();
    let timer = (!busy && !message.is_empty()).then(|| cx.timer(SAID_FOR));
    let note = note_of(cx.ui.slot::<Notes>(), which);
    (note.message, note.busy, note.asked, note.timer) = (message, busy, asked, timer);
    cx.stores.changed.insert(Changed::SHADERS);
}

// Clears a finished message whose timer fired, telling whether any was cleared.
fn expire(cx: &mut Cx, event: &Event) -> bool {
    let Event::Timer(id) = event else {
        return false;
    };
    let notes = cx.ui.slot::<Notes>();
    let mut cleared = false;
    for note in [&mut notes.cache, &mut notes.cleanup] {
        if note.timer == Some(*id) && !note.busy {
            (note.message, note.timer) = (String::new(), None);
            cleared = true;
        }
    }
    if cleared {
        cx.stores.changed.insert(Changed::SHADERS);
    }
    cleared
}

// ------------ Cache Size ------------
// The size picked goes to the driver through the elevated GPU tool, then the limit is read back to tell whether it
// took. Picking what the driver already has asks nothing.

// Sends the picked cache size to the driver and reads it back to tell whether it took.
fn apply_cache_size(cx: &mut Cx, value: &str) {
    let Some((mode, gigabytes)) = cache_size_request(value) else {
        return;
    };
    let size = gigabytes.unwrap_or(0.0);
    let limit = cx.stores.shaders.overview.as_ref().and_then(|overview| overview.cache.limit.clone());
    if cache_limit_matches(limit.as_ref(), mode, size) {
        return;
    }
    let generation = generation(cx, Which::Cache);
    say(cx, Which::Cache, generation, t("shaders.cache.waiting"), Some(value.to_string()));
    set_shader_cache_limit(cx, mode, gigabytes, move |cx, _, started| {
        if let Err(error) = started {
            return say(cx, Which::Cache, generation, error, None);
        }
        refresh(cx, true, move |cx, next| {
            let took = next.is_some_and(|next| cache_limit_matches(next.cache.limit.as_ref(), mode, size));
            let key = if took { "shaders.cache.saved" } else { "shaders.cache.notSaved" };
            say(cx, Which::Cache, generation, t(key), None);
        });
    });
}

// ------------ Windows Cleanup ------------
// On keeps compiled shaders out of Storage Sense's reach, off lets it clear them again.

// Asks the backend to keep compiled shaders from disk cleanup or allow it, then says it saved.
fn apply_cleanup(cx: &mut Cx, keep: bool) {
    let generation = generation(cx, Which::Cleanup);
    say(cx, Which::Cleanup, generation, t("shaders.cache.waiting"), Some(keep.to_string()));
    set_shader_cleanup(cx, keep, move |cx, _, done| match done {
        Ok(_) => refresh(cx, true, move |cx, _| say(cx, Which::Cleanup, generation, t("shaders.cleanup.saved"), None)),
        Err(error) => say(cx, Which::Cleanup, generation, error, None),
    });
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::views::ipc::{
        ShaderCache, ShaderCleanup, ShaderEngine, ShaderGameStatus, ShaderGpu, ShaderJob, ShaderJobKind, ShaderOverview,
        ShaderQueueItem, ShaderQueueSource, ShaderRecorder, ShaderStatusCode,
    };

    use super::*;

    // ------------ Shaders Tab Tests ------------
    // How often the page reads the overview, the key that notices a job changing phase, and which cards can compile.

    fn job(id: &str, phase: ShaderPhase) -> ShaderJob {
        ShaderJob { game_id: id.to_string(), kind: ShaderJobKind::Compile, phase, ..ShaderJob::default() }
    }

    fn recording(phase: ShaderRecorderPhase) -> ShaderStore {
        let recorder = Some(ShaderRecorder { phase, ..ShaderRecorder::default() });
        let game = ShaderGameStatus { game_id: "genshin".to_string(), recorder, ..ShaderGameStatus::default() };
        ShaderStore {
            overview: Some(ShaderOverview { games: vec![game], ..ShaderOverview::default() }),
            ..ShaderStore::default()
        }
    }

    #[test]
    fn the_page_reads_often_while_work_runs_and_seldom_when_idle() {
        let mut store = ShaderStore::default();
        assert_eq!(poll_ms(&store), IDLE_POLL_MS);
        store.jobs.insert("genshin".to_string(), job("genshin", ShaderPhase::Compiling));
        assert_eq!(poll_ms(&store), BUSY_POLL_MS);
        store.jobs.insert("genshin".to_string(), job("genshin", ShaderPhase::Finishing));
        assert_eq!(poll_ms(&store), IDLE_POLL_MS);
        store.queue.items.push(ShaderQueueItem { running: true, ..ShaderQueueItem::default() });
        assert_eq!(poll_ms(&store), BUSY_POLL_MS);
        assert_eq!(poll_ms(&recording(ShaderRecorderPhase::Attaching)), BUSY_POLL_MS);
        assert_eq!(poll_ms(&recording(ShaderRecorderPhase::Recording)), RECORDING_POLL_MS);
        assert_eq!(poll_ms(&recording(ShaderRecorderPhase::Failed)), IDLE_POLL_MS);
    }

    #[test]
    fn the_live_key_names_each_job_and_its_phase_in_a_steady_order() {
        let mut store = ShaderStore::default();
        assert_eq!(live_key(&store), "");
        store.jobs.insert("zzz".to_string(), job("zzz", ShaderPhase::Scanning));
        store.jobs.insert("genshin".to_string(), job("genshin", ShaderPhase::Compiling));
        assert_eq!(live_key(&store), "genshin:compiling,zzz:scanning");
    }

    #[test]
    fn only_the_three_vendors_can_compile_and_the_card_line_names_the_driver() {
        let gpu = |vendor| ShaderGpu { vendor, ..ShaderGpu::default() };
        assert!(usable(Some(&gpu(ShaderVendor::Nvidia))) && usable(Some(&gpu(ShaderVendor::Amd))));
        assert!(usable(Some(&gpu(ShaderVendor::Intel))));
        assert!(!usable(Some(&gpu(ShaderVendor::Other))) && !usable(None));
        assert_eq!(view_name(ShadersView::Options), "options");
        let unknown = gpu_words("RTX", "");
        assert!(unknown.contains(&t("shaders.page.driverUnknown")), "{unknown}");
    }

    // ------------ Shader Overview Tests ------------
    // What is picked when the page opens and when a picked game goes away.

    #[test]
    fn the_queue_is_picked_while_anything_waits_and_this_pc_otherwise() {
        let empty = ShaderQueueState::default();
        let busy = ShaderQueueState { items: vec![ShaderQueueItem::default()], ..ShaderQueueState::default() };
        assert_eq!(default_pick(&empty), Pick::ThisPc);
        assert_eq!(default_pick(&busy), Pick::Queue);
        let games = [ShaderGameStatus { game_id: "zzz".to_string(), ..ShaderGameStatus::default() }];
        assert_eq!(settled_pick(Some(Pick::Game("zzz".into())), &games, &busy), Pick::Game("zzz".into()));
        assert_eq!(settled_pick(Some(Pick::Game("hsr".into())), &games, &busy), Pick::Queue);
        assert_eq!(settled_pick(Some(Pick::ThisPc), &games, &busy), Pick::ThisPc);
        assert_eq!(settled_pick(None, &games, &empty), Pick::ThisPc);
    }

    // ------------ Shader Navigator Tests ------------
    // A game's words (its place among the waiting games, Compile on every row, the meter while it works), the card's
    // short name, the queue row's line and the summary's numbers.

    fn context() -> StatusContext {
        StatusContext {
            master: true,
            before_launch: "always".to_string(),
            vendor: Some(ShaderVendor::Nvidia),
            sharing: true,
            driver: "591.44".to_string(),
        }
    }

    fn game() -> ShaderGameStatus {
        ShaderGameStatus {
            game_id: "genshin".to_string(),
            supported: true,
            enabled: true,
            engine: Some(ShaderEngine::Unity),
            api: "dx11".to_string(),
            items: 400.0,
            compiled: 100.0,
            status: ShaderStatusCode::Ready,
            ..ShaderGameStatus::default()
        }
    }

    fn item(id: &str) -> ShaderQueueItem {
        ShaderQueueItem { game_id: id.to_string(), source: ShaderQueueSource::Manual, ..ShaderQueueItem::default() }
    }

    #[test]
    fn a_free_game_can_compile_and_counts_its_pipelines() {
        let words = game_words(&game(), None, None, None, &context());
        assert!(words.can_compile && words.queued.is_none() && !words.working && !words.muted);
        assert_eq!(words.percent, 25.0);
        assert!(words.tip.starts_with(&words.label), "{}", words.tip);
        let off = game_words(&ShaderGameStatus { enabled: false, ..game() }, None, None, None, &context());
        assert!(!off.can_compile && off.muted);
        assert_eq!(off.label, t("shaders.status.off"));
    }

    #[test]
    fn a_queued_game_says_its_place_among_the_waiting_ones() {
        let queue = ShaderQueueState {
            head: Some("zzz".to_string()),
            items: vec![ShaderQueueItem { running: true, ..item("zzz") }, item("hsr"), item("genshin")],
            ..ShaderQueueState::default()
        };
        assert_eq!(waiting_place(&queue, "genshin"), Some(2));
        assert_eq!(waiting_place(&queue, "zzz"), None);
        let entry = queue_entry(&queue, "genshin");
        let words = game_words(&game(), None, entry, waiting_place(&queue, "genshin"), &context());
        assert_eq!(words.queued, Some(2));
        assert_eq!(words.label, tv("shaders.row.inQueueAt", &[("position", Arg::Number(2.0))]));
        assert_eq!(words.dot, WARNING);
    }

    #[test]
    fn a_working_game_pulses_and_fills_its_meter_from_the_job() {
        let job = ShaderJob {
            game_id: "genshin".to_string(),
            phase: ShaderPhase::Compiling,
            done: 10.0,
            total: 40.0,
            ..ShaderJob::default()
        };
        let words = game_words(&game(), Some(&job), None, None, &context());
        assert!(words.working && words.pulsing);
        assert_eq!(words.percent, 25.0);
    }

    #[test]
    fn the_card_loses_its_brand_and_marks() {
        assert_eq!(short_gpu_name("NVIDIA GeForce RTX 4070"), "GeForce RTX 4070");
        assert_eq!(short_gpu_name("AMD Radeon RX 7800 XT"), "Radeon RX 7800 XT");
        assert_eq!(short_gpu_name("Intel(R) Arc(TM) A770 Graphics"), "Arc A770 Graphics");
        assert_eq!(short_gpu_name(""), "");
    }

    #[test]
    fn the_queue_row_says_what_runs_and_how_many_wait() {
        let idle = ShaderQueueState::default();
        assert_eq!(queue_line(&idle, None, None), (t("shaders.overview.idleTitle"), None));
        let paused = ShaderQueueState { paused: true, ..idle.clone() };
        assert_eq!(queue_line(&paused, None, None), (t("shaders.queue.paused"), None));
        let waiting = ShaderQueueState { items: vec![item("hsr")], ..idle.clone() };
        assert_eq!(queue_line(&waiting, None, None).0, tv("shaders.nav.waiting", &[("count", Arg::Number(1.0))]));
        let job = ShaderJob { game_id: "zzz".to_string(), phase: ShaderPhase::Compiling, ..ShaderJob::default() };
        let running = ShaderQueueState {
            head: Some("zzz".to_string()),
            items: vec![ShaderQueueItem { running: true, ..item("zzz") }, item("hsr"), item("nte")],
            ..idle
        };
        let (text, dot) = queue_line(&running, Some(&job), None);
        let stage = Arg::Text(t("shaders.queue.compiling"));
        assert_eq!(text, tv("shaders.nav.running", &[("stage", stage), ("n", Arg::Number(2.0))]));
        assert_eq!(dot, Some(false));
    }

    #[test]
    fn the_summary_counts_the_up_to_date_games_and_names_the_groups_that_have_any() {
        let counts = LibraryCounts { current: 4, pending: 4, attention: 2, off: 1 };
        assert_eq!(
            up_to_date(&counts, 11),
            tv("shaders.overview.ofTotal", &[("n", Arg::Text("4".into())), ("total", Arg::Text("11".into()))])
        );
        let (parts, label) = bucket_parts(&LibraryCounts { current: 2, pending: 0, attention: 1, off: 0 });
        assert_eq!(parts.len(), 4);
        assert_eq!(label, format!("2 {}, 1 {}", t("shaders.buckets.current"), t("shaders.buckets.attention")));
    }

    // ------------ Shader Cards Tests ------------
    // The live fill's sliver and cap, the icon corners by size, the tone and bucket colours, the picked row's looks,
    // and the group names the Options anchors and their headings use.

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

    // ------------ Shader Options Tests ------------
    // The thread and memory choices, and which cache rows each card and driver gets.

    fn values(options: &[(String, String)]) -> Vec<&str> {
        options.iter().map(|(value, _)| value.as_str()).collect()
    }

    #[test]
    fn threads_offer_automatic_then_each_count_and_a_saved_count_past_this_pc_reads_as_its_most() {
        let options = thread_options(4.0);
        assert_eq!(values(&options), ["0", "1", "2", "3", "4"]);
        assert_eq!(options[0].1, t("shaders.options.automatic"));
        let of = tv("shaders.options.of", &[("count", Arg::Number(3.0)), ("max", Arg::Number(4.0))]);
        assert_eq!(options[3].1, of);
        assert_eq!(
            (thread_value(0.0, 16.0), thread_value(6.0, 16.0), thread_value(40.0, 16.0)),
            ("0".into(), "6".into(), "16".into())
        );
        assert_eq!(values(&thread_options(0.0)), ["0"]);
    }

    #[test]
    fn memory_offers_whole_gigabytes_from_2_up_to_what_this_pc_allows_keeping_a_saved_size() {
        assert_eq!(values(&memory_options(13.6, 0.0)), ["0", "2", "3", "4", "6", "8", "12", "13"]);
        assert_eq!(values(&memory_options(13.6, 5.0)), ["0", "2", "3", "4", "5", "6", "8", "12", "13"]);
        assert_eq!(
            values(&memory_options(16.0, 40.0)),
            ["0", "2", "3", "4", "6", "8", "12", "16"],
            "past the most isn't offered"
        );
        assert_eq!(
            (memory_value(0.0, 16.0), memory_value(40.0, 16.0), memory_value(8.0, 16.0)),
            ("0".into(), "16".into(), "8".into())
        );
    }

    #[test]
    fn the_cache_group_holds_what_the_card_and_driver_offer() {
        let nvidia = Some(ShaderGpu { vendor: ShaderVendor::Nvidia, ..ShaderGpu::default() });
        let mut overview = ShaderOverview { gpu: nvidia, ..ShaderOverview::default() };
        assert_eq!(cache_shape(&overview), CacheShape::Hidden, "a limit it can neither change nor read");
        assert!(!shows_cleanup(&overview));
        overview.cache = ShaderCache { can_change: true, ..ShaderCache::default() };
        overview.cleanup = Some(ShaderCleanup { present: true, ..ShaderCleanup::default() });
        assert_eq!(cache_shape(&overview), CacheShape::Choose);
        assert!(shows_cleanup(&overview));
        overview.cache.game_cap_bytes = Some(1024.0);
        assert_eq!(cache_shape(&overview), CacheShape::PerGame(1024.0));
        overview.cache.fixed_cap_bytes = Some(2048.0);
        assert_eq!(cache_shape(&overview), CacheShape::Fixed(2048.0));
        overview.gpu = Some(ShaderGpu { vendor: ShaderVendor::Amd, ..ShaderGpu::default() });
        assert!(!shows_cleanup(&overview), "Windows' cleanup only matters for NVIDIA's cache");
    }

    #[test]
    fn every_group_names_its_rows_once_and_only_the_rows_that_follow_pre_compiling_rest() {
        let all: Vec<Opt> = GROUPS.iter().flat_map(|(_, opts)| opts.iter().copied()).collect();
        assert_eq!(all.len(), 12);
        let resting: Vec<Opt> = all.iter().copied().filter(|opt| opt.rests_while_off()).collect();
        assert_eq!(
            resting,
            [Opt::BeforeLaunch, Opt::Background, Opt::RayTracing, Opt::ShareDownload, Opt::ShareUpload]
        );
        for opt in all {
            let (title, description) = opt.words();
            assert_ne!(t(title), title, "{opt:?}");
            assert_ne!(t(description), description, "{opt:?}");
        }
    }
}

#[cfg(test)]
mod panes_tests {
    use crate::views::ipc::{ShaderLastCompile, ShaderPhase, ShaderRecordBlock, ShaderRecorder};

    use super::*;

    // ------------ Shader Game Tests ------------
    // The tiles' numbers, the recording switch's line for each recorder state, and the footer's last compile or ending.

    fn game() -> ShaderGameStatus {
        ShaderGameStatus { game_id: "genshin".to_string(), ..ShaderGameStatus::default() }
    }

    #[test]
    fn the_tiles_show_the_percent_compiled_the_time_and_the_cache() {
        let ready = ShaderGameStatus {
            items: 400.0,
            compiled: 100.0,
            estimate_secs: Some(360.0),
            cache_bytes: Some(2e9),
            ..game()
        };
        let stats = stat_words(&ready, None);
        assert_eq!((stats.percent, stats.shown.as_str()), (25.0, "25%"));
        let vars = [("count", Arg::Number(400.0)), ("done", Arg::Text(num(100.0))), ("n", Arg::Text(num(400.0)))];
        assert_eq!(stats.counts, tv("shaders.game.pipelines", &vars));
        assert_eq!((stats.takes, stats.cache), (fmt_secs(360.0), fmt_bytes(2e9)));
        let job = ShaderJob { phase: ShaderPhase::Compiling, done: 30.0, total: 60.0, ..ShaderJob::default() };
        assert_eq!(stat_words(&ready, Some(&job)).percent, 50.0);
        let empty = stat_words(&game(), None);
        assert_eq!((empty.shown.as_str(), empty.takes.as_str(), empty.cache.as_str()), ("–", "–", "–"));
        assert_eq!(empty.counts, t("shaders.games.nothingToCompile"));
    }

    #[test]
    fn the_recording_line_says_what_the_recorder_is_doing() {
        let name = "Genshin Impact";
        assert_eq!(record_line(&game(), name, 0.0), tv("shaders.record.off", &[game_arg(name)]));
        let recorder = |phase| Some(ShaderRecorder { phase, new_shaders: 4.0, ..ShaderRecorder::default() });
        let live = ShaderGameStatus { recorder: recorder(ShaderRecorderPhase::Recording), ..game() };
        assert_eq!(record_line(&live, name, 0.0), tv("shaders.record.live", &counted(4.0)));
        let attaching = ShaderGameStatus { recorder: recorder(ShaderRecorderPhase::Attaching), ..game() };
        assert_eq!(record_line(&attaching, name, 0.0), tv("shaders.record.phase.attaching", &[game_arg(name)]));
        let full = ShaderGameStatus { recorder: recorder(ShaderRecorderPhase::Full), ..game() };
        assert_eq!(record_line(&full, name, 0.0), t("shaders.record.paused"));
        let failed = ShaderGameStatus { recorder: recorder(ShaderRecorderPhase::Failed), ..game() };
        assert_eq!(record_line(&failed, name, 0.0), tv("shaders.record.failedAttach", &[game_arg(name)]));
        let blocked = ShaderGameStatus { record_block: Some(ShaderRecordBlock::Gpu), ..game() };
        assert_eq!(record_line(&blocked, name, 0.0), tv("shaders.record.block.gpu", &[game_arg(name)]));
        let on = ShaderGameStatus { record_enabled: true, recorded: 12.0, ..game() };
        assert_eq!(record_line(&on, name, 0.0), tv("shaders.record.saved", &counted(12.0)));
        let fresh = ShaderGameStatus { record_enabled: true, ..game() };
        assert_eq!(record_line(&fresh, name, 0.0), tv("shaders.record.onEmpty", &[game_arg(name)]));
        let missed = ShaderGameStatus { recorder_missed: true, recorded: 12.0, ..fresh.clone() };
        assert_eq!(record_line(&missed, name, 0.0), tv("shaders.record.failedAttach", &[game_arg(name)]));
        let off = ShaderGameStatus { record_enabled: false, ..missed };
        assert_eq!(record_line(&off, name, 0.0), tv("shaders.record.off", &[game_arg(name)]));
    }

    #[test]
    fn a_recording_can_be_deleted_only_once_recording_is_off_and_one_is_on_disk() {
        assert!(offers_delete(&ShaderGameStatus { recording_bytes: 9.0, ..game() }));
        assert!(!offers_delete(&ShaderGameStatus { recording_bytes: 9.0, record_enabled: true, ..game() }));
        assert!(!offers_delete(&game()));
    }

    #[test]
    fn the_footer_says_when_it_last_compiled_or_how_the_last_compile_ended() {
        let now = 10_000_000.0;
        assert_eq!(foot_words(&game(), &[], now), (t("shaders.compile.never"), false));
        let last = ShaderLastCompile { at_ms: Some(now - 7_200_000.0), ..ShaderLastCompile::default() };
        let done = ShaderGameStatus { last_compile: Some(last), ..game() };
        let when = tv("shaders.game.lastCompiled", &[("time", Arg::Text(fmt_rel_time(now - 7_200_000.0, now)))]);
        assert_eq!(foot_words(&done, &[], now), (when.clone(), false));
        let item = |outcome, at_ms| ShaderFinishedItem {
            game_id: "genshin".into(),
            outcome,
            at_ms,
            ..ShaderFinishedItem::default()
        };
        let stopped = [item(ShaderOutcome::Done, 1.0), item(ShaderOutcome::Stopped, 2.0)];
        assert_eq!(foot_words(&done, &stopped, now), (t("shaders.finished.stopped"), true));
        let fine = [item(ShaderOutcome::Failed, 1.0), item(ShaderOutcome::Done, 2.0)];
        assert_eq!(foot_words(&done, &fine, now), (when, false));
    }

    // ------------ Shader Charts Tests ------------
    // The bar's width against its maximum, and the speed graph's points, scale, peak, newest dot and caption.

    fn part(value: f64) -> ChartPart {
        ChartPart { key: String::new(), value, color: white(1.0) }
    }

    #[test]
    fn the_bar_is_as_wide_as_its_total_is_of_the_maximum() {
        assert_eq!(stack_width(&[part(2.0), part(3.0)], 10.0), 50.0);
        assert_eq!(stack_width(&[part(-4.0), part(3.0)], 10.0), 30.0);
        assert_eq!(stack_width(&[part(30.0)], 10.0), 100.0);
        assert_eq!(stack_width(&[part(3.0)], 0.0), 0.0);
        assert_eq!(stack_width(&[part(f64::INFINITY)], 10.0), 0.0);
    }

    #[test]
    fn the_newest_sample_sits_at_the_right_edge_under_the_scaled_peak() {
        let plot = rate_plot(&[10.0, 20.0]);
        assert_eq!(plot.peak, 20.0);
        assert_eq!(plot.current, 20.0);
        let span = (RATE_SAMPLES - 1) as f32;
        assert_eq!(plot.points[1].0, 100.0);
        assert!((plot.points[0].0 - (RATE_SAMPLES - 2) as f32 / span * 100.0).abs() < 1e-4);
        let top = VIEW_H - (20.0 / 23.0) as f32 * VIEW_H;
        assert!((plot.points[1].1 - top).abs() < 1e-4);
        assert_eq!(plot.end, plot.points[1]);
        assert_eq!(rate_caption(&plot), tv("shaders.queue.ratePerSecond", &[("rate", Arg::Text(num(20.0)))]));
        assert_eq!(rate_caption(&rate_plot(&[12.0])), t("shaders.overview.rateWaiting"));
    }

    #[test]
    fn only_the_last_thirty_samples_count_and_an_empty_graph_rests_on_the_floor() {
        let many: Vec<f64> = (0..40).map(f64::from).collect();
        let plot = rate_plot(&many);
        assert_eq!(plot.points.len(), RATE_SAMPLES);
        assert_eq!((plot.peak, plot.current, plot.points[0].0), (39.0, 39.0, 0.0));
        let empty = rate_plot(&[]);
        assert_eq!((empty.points.len(), empty.peak, empty.end), (0, 0.0, (0.0, VIEW_H)));
        let low = rate_plot(&[0.5, -2.0]);
        assert_eq!(low.points[1].1, VIEW_H);
        let half = f64::from(VIEW_H) - 0.5 / 1.15 * f64::from(VIEW_H);
        assert!((f64::from(low.points[0].1) - half).abs() < 1e-3);
    }
}

#[cfg(test)]
mod pc_tests {
    use crate::views::ipc::{ShaderCache, ShaderCacheLimit, ShaderGameStatus};

    use super::*;

    // ------------ Shader PC Tests ------------
    // The cache card's parts, aside, warnings and note.

    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    fn game(id: &str, bytes: f64) -> ShaderGameStatus {
        ShaderGameStatus { game_id: id.to_string(), cache_bytes: Some(bytes), ..ShaderGameStatus::default() }
    }

    #[test]
    fn the_cache_card_names_the_three_biggest_games_and_the_rest_as_other() {
        let games = vec![game("genshin", 5.0), game("zzz", 4.0), game("wuwa", 3.0), game("hsr", 2.0), game("bd2", 1.0)];
        let cache = ShaderCache { used_bytes: 20.0, ..ShaderCache::default() };
        let overview = ShaderOverview { games, cache, ..ShaderOverview::default() };
        let model = cache_model(&overview, |_| white(1.0));
        let keys: Vec<&str> = model.parts.iter().map(|(part, _)| part.key.as_str()).collect();
        assert_eq!(keys, ["genshin", "zzz", "wuwa", "other"]);
        assert_eq!(model.parts[3].0.value, 8.0);
        assert_eq!((model.max, model.shown), (20.0, 20.0));
        assert_eq!(model.note, Some(t("shaders.cache.cantChange")));
        assert!(model.warning.is_none());
    }

    #[test]
    fn a_limit_sets_the_aside_and_the_warning() {
        let limit = ShaderCacheLimit { raw: 4096.0, is_default: false, bytes: Some(4.0 * GIB), off: false };
        let cache =
            ShaderCache { used_bytes: 3.5 * GIB, limit: Some(limit), free_bytes: Some(GIB), ..ShaderCache::default() };
        let overview = ShaderOverview { games: vec![game("genshin", GIB)], cache, ..ShaderOverview::default() };
        let model = cache_model(&overview, |_| white(1.0));
        assert_eq!(model.aside, tv("shaders.overview.ofLimit", &[("size", Arg::Text(fmt_bytes(4.0 * GIB)))]));
        assert_eq!(model.warning, Some(t("shaders.cache.warnFull")));
        assert_eq!((model.note, model.max), (None, 4.0 * GIB));
        let missing = ShaderCache { link_missing: Some("D:\\Cache".to_string()), ..overview.cache.clone() };
        let model = cache_model(&ShaderOverview { cache: missing, ..overview }, |_| white(1.0));
        assert_eq!(
            model.warning,
            Some(tv("shaders.cache.linkMissing", &[("dir", Arg::Text("D:\\Cache".to_string()))]))
        );
    }

    #[test]
    fn a_fixed_cap_shows_its_own_use() {
        let cache = ShaderCache {
            used_bytes: 10.0 * GIB,
            fixed_cap_bytes: Some(4.0 * GIB),
            cap_used_bytes: Some(3.9 * GIB),
            ..ShaderCache::default()
        };
        let overview = ShaderOverview { cache, ..ShaderOverview::default() };
        let model = cache_model(&overview, |_| white(1.0));
        assert_eq!(model.shown, 3.9 * GIB);
        assert_eq!(model.warning, Some(t("shaders.cache.warnFixedFull")));
        assert_eq!(model.parts.len(), 1);
    }
}

#[cfg(test)]
mod queue_tests {
    use crate::views::ipc::ShaderQueueSource;
    use crate::views::shader_data::QueueWarningKind;

    use super::*;

    // ------------ Shader Queue Tests ------------
    // Why a game waits and the note under it, the time the waiting games take, the idle line, the cache warning's key,
    // and which of the three stages a running compile is in.

    fn item(id: &str) -> ShaderQueueItem {
        ShaderQueueItem { game_id: id.to_string(), ..ShaderQueueItem::default() }
    }

    #[test]
    fn a_waiting_scan_says_what_it_will_do_and_a_compile_says_how_much() {
        let scan = ShaderQueueItem { kind: ShaderJobKind::Scan, ..item("genshin") };
        assert_eq!(wait_note(&scan, None), t("shaders.queue.waitScan"));
        let check = ShaderQueueItem { then_compile: true, ..scan };
        assert_eq!(wait_note(&check, None), t("shaders.queue.waitCheck"));
        assert_eq!(wait_note(&item("genshin"), None), t("shaders.queue.waitCheck"));
        let game = ShaderGameStatus { pending: 1200.0, ..ShaderGameStatus::default() };
        let pipelines = tv("shaders.queue.pipelines", &[("count", Arg::Number(1200.0)), ("n", Arg::Text(num(1200.0)))]);
        assert_eq!(wait_note(&item("genshin"), Some(&game)), pipelines);
        let idle = ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Idle), ..item("genshin") };
        assert_eq!(wait_note(&idle, Some(&game)), format!("{pipelines} · {}", t("shaders.status.scheduledIdle")));
        assert_eq!(wait_reason(ShaderWaitingFor::Paused), "shaders.queue.paused");
        assert_eq!(wait_reason(ShaderWaitingFor::NoCard), "shaders.status.waitsNoCard");
    }

    #[test]
    fn the_waiting_games_add_up_their_time_from_the_item_or_the_game() {
        let planned = ShaderQueueItem { estimate_secs: Some(120.0), ..item("genshin") };
        let game =
            ShaderGameStatus { game_id: "zzz".to_string(), estimate_secs: Some(60.0), ..ShaderGameStatus::default() };
        let time = up_next_time(&[planned, item("zzz")], &[game]);
        assert_eq!(time, tv("shaders.status.estimate", &[("time", Arg::Text(fmt_secs(180.0)))]));
        assert_eq!(up_next_time(&[item("hsr")], &[]), "");
    }

    #[test]
    fn the_idle_card_says_press_start_what_the_next_waits_for_or_what_is_ready() {
        let waiting = ShaderQueueItem { source: ShaderQueueSource::Manual, ..item("genshin") };
        let queue = ShaderQueueState { items: vec![waiting.clone()], ..ShaderQueueState::default() };
        assert_eq!(idle_text(&queue, Some(&waiting), 0), t("shaders.status.pressStart"));
        let started = ShaderQueueState { started: true, ..queue };
        let busy = ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Busy), ..waiting };
        assert_eq!(idle_text(&started, Some(&busy), 0), t("shaders.status.waitsBusy"));
        let empty = ShaderQueueState::default();
        assert_eq!(idle_text(&empty, None, 2), tv("shaders.overview.idleReady", &count(2)));
        assert_eq!(idle_text(&empty, None, 0), t("shaders.overview.idleDone"));
    }

    #[test]
    fn the_cache_warning_is_worded_from_its_kind() {
        let warning = QueueCacheWarning {
            kind: QueueWarningKind::TooBig,
            bytes: 2048.0,
            limit: Some(1024.0),
            game_id: Some("genshin".to_string()),
            over: None,
            games: Vec::new(),
        };
        let words_of = warning_words(&warning);
        assert!(!words_of.starts_with("shaders.queue.warning."), "{words_of}");
        assert!(words_of.contains(&shader_game_name("genshin")), "{words_of}");
    }

    #[test]
    fn a_running_compile_fills_the_stages_before_its_own() {
        let job = |phase| ShaderJob { phase, ..ShaderJob::default() };
        let compile = item("genshin");
        let checking = stages(&compile, Some(&job(ShaderPhase::Scanning)), 40.0);
        assert_eq!((checking.fills, checking.current), ([40.0, 0.0, 0.0], 0));
        assert_eq!(checking.labels[0], t("shaders.queue.checking"));
        let compiling = stages(&compile, Some(&job(ShaderPhase::Compiling)), 46.0);
        assert_eq!((compiling.fills, compiling.current), ([100.0, 46.0, 0.0], 1));
        let handing = stages(&compile, Some(&job(ShaderPhase::Handing)), 20.0);
        assert_eq!((handing.fills, handing.current), ([100.0, 100.0, 20.0], 2));
        assert_eq!(handing.labels[2], t("shaders.queue.saving"));
        let scan = ShaderQueueItem { kind: ShaderJobKind::Scan, ..item("genshin") };
        let starting = stages(&scan, None, 0.0);
        assert_eq!((starting.fills, starting.current), ([0.0, 0.0, 0.0], 0));
        assert_eq!(starting.labels[0], t("shaders.queue.scanning"));
    }
}
