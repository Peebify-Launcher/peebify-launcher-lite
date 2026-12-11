// ------------ Shaders ------------
// The Shaders tab in Settings: the header with the card and sharing, the Overview with the queue, the games table and
// the two cards, the charts, and the Options.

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
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use crate::views::app::Cx;
use crate::views::assets::{
    self, aim, crossed, css, css_curve, fade, icon_fallback, icon_src_for, key_target, rest_offset, shift_for, step_of,
    DragPhase as Lift, Held, Slot, ALERT_TRIANGLE, ARROW_UP_TO_LINE, CHEVRON_DOWN, CPU, EASE_OUT, EASE_OUT_SOFT,
    FLASK_CONICAL, GRIP_VERTICAL, LIFT_SCALE, PAUSE, PLAY, PLUS, REFRESH_CW, SETTLE_MS, SHIFT_MS, SOLID_FADE_MS,
    SPRING_THUMB, X, ZAP,
};
use crate::views::data::{default_value, GameId};
use crate::views::ipc::{
    add_ready_shaders, add_to_shader_queue, clear_shader_queue, clear_shaders, compile_shaders,
    delete_shader_recording, get_shader_overview, order_shader_queue, pause_shader_queue, remove_from_shader_queue,
    set_config_value, set_shader_cache_limit, set_shader_cleanup, start_shader_queue, sync_shared_shaders, CloudState,
    ShaderBackground, ShaderCacheVerdict, ShaderCoverage, ShaderEngine, ShaderFinishedItem, ShaderFinishedScan,
    ShaderGameStatus, ShaderGpu, ShaderJob, ShaderJobKind, ShaderLastCompile, ShaderOutcome, ShaderOverview,
    ShaderPhase, ShaderQueueItem, ShaderQueueState, ShaderReason, ShaderRecorderPhase, ShaderTraversalBlock,
    ShaderVendor, ShaderWaitingFor, ShaderWhy,
};
use crate::views::menus::{
    Fold, Hint, HintProps, IconButton, IconButtonProps, IconLook, Placement, Select, SelectProps, WRAPPED,
};
use crate::views::shader_data::{
    addable_games, api_label, background_mode_of, cache_limit_bytes, cache_limit_matches, cache_note_key,
    cache_size_options, cache_size_request, cache_size_value, cache_slices, cache_warning, can_compile,
    can_raise_limit, cloud_line, driver_bytes, finished_note, fmt_count, fmt_percent, fmt_secs, head_progress,
    library_bucket, library_counts, limit_text, mods_note, next_selection, offers_check_now, ordered_queue,
    partial_note, per_game_text, percent_of, pipeline_totals, queue_cache_warning, queue_entry, queue_head,
    queue_waiting, record_consent_key, record_limit_reached, record_limit_text, recorder_busy, recorder_starting,
    reordered_ids, row_counts, scan_note, section_games, shader_game_name, shader_row_status, shader_sources,
    share_upload_key, shares_download, shows_recording_card, shows_traversal_card, unplanned_in_queue,
    waiting_compile_count, waits_to_start, windows_bytes, with_game_memory, CacheWarning, LibraryBucket, LibraryCounts,
    PipelineTotals, QueueCacheWarning, Selection, ShaderQueueEntry, ShaderTone, BACKGROUND_MODES, BEFORE_LAUNCH_MODES,
    LIBRARY_BUCKETS, RATE_SAMPLES, RECORD_LIMITS_MB,
};
use crate::views::store::{master, open_confirm, set_shaders_view, Changed, Confirm, ShaderStore, ShadersView};
use crate::views::text::{fmt_bytes, fmt_rel_time, now_ms, t, tv, Arg};
use crate::views::widgets::{
    activated, flow, ink_to, label, lit, plain_box, plain_text, plant_icon, plate, pressable, pulse, ActionButton,
    BoxProps, ButtonProps, CardProps, GroupBox, Icon, Ink, SegmentProps, SegmentedControl, SettingCard, Shimmer, Size,
    Toggle, ToggleProps, Variant,
};
use crate::views::{
    black, pill, store, text, white, ACCENT_A, AMBER_200, AMBER_300, AMBER_400, BLUE_300, DANGER_SOFT, EMERALD_300,
    JOB_ICON, RADIUS_KEY, RADIUS_UI, RED_300, WARNING,
};

// ------------ Shaders Tab ------------
// The Shaders tab in Settings. Keeps the shader status fresh while it is open; its header holds the card, sharing, the
// switcher for the two views (Overview with the queue, games and cache, Options) and the switch for pre-compiling.

const BUSY_POLL_MS: u64 = 5000;
const RECORDING_POLL_MS: u64 = 15_000;
const IDLE_POLL_MS: u64 = 30_000;
const EVENT_REFRESH_MS: u64 = 250;
const VIEWS: [ShadersView; 2] = [ShadersView::Overview, ShadersView::Options];
const PANEL_SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };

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
// On the left the graphics card and its driver, the Intel chip on Intel and how sharing stands with its links; on the
// right the view switcher, a hairline and the switch for pre-compiling. All of it only while the card can compile.

struct HeaderParts {
    left: NodeId,
    right: NodeId,
    gpu: NodeId,
    intel: (Hint, NodeId),
    intel_text: NodeId,
    cloud: NodeId,
    cloud_dot: NodeId,
    cloud_text: NodeId,
    check: CardLink,
    settings: CardLink,
    nav: ViewNav,
    switch_label: NodeId,
    switch_hint: Hint,
    switch: Toggle,
    pulsing: Option<bool>,
}

struct Header {
    node: NodeId,
    parts: Option<HeaderParts>,
}

// Returns the hairline drawn under the header.
fn rule_below() -> BoxLook {
    let sides = Sides { top: false, right: false, bottom: true, left: false };
    BoxLook { border: Some(Border { width: 1.0, color: white(0.1), sides, dashed: false }), ..BoxLook::default() }
}

// Returns the header layout, with room for the hairline only while its parts show.
fn header_style(shown: bool) -> Style {
    let padding = if shown { ruled(Edges { bottom: 18.0, ..Edges::all(0.0) }, false, true) } else { Edges::all(0.0) };
    let gap = (16.0, 12.0);
    Style { wrap: true, align: Align::Center, justify: Align::Between, gap, padding, shrink: 0.0, ..flow() }
}

// Gives the sharing line's style, left out of layout while there is no sharing status.
fn cloud_style(on: bool) -> Style {
    shown(Style { wrap: true, align: Align::Center, gap: (12.0, 4.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() }, on)
}

impl HeaderParts {
    // Plants the card line, the Intel chip, the sharing line, the view switcher and the pre-compiling switch.
    fn plant(cx: &mut Cx, parent: NodeId, view: ShadersView) -> Option<HeaderParts> {
        let scene = cx.scene()?;
        let left = Style { wrap: true, align: Align::Center, gap: (14.0, 8.0), grow: 1.0, shrink: 1.0, ..grown() };
        let left = put(scene, parent, Content::Group, left);
        let card = put(scene, left, Content::Group, Style { min: (Dim::Px(0.0), Dim::Auto), ..row(7.0) });
        plant_icon(scene, card, Icon { shape: CPU, size: 14.0, spin: false }, white(0.8));
        let gpu = put(scene, card, plain_text(), grown());
        let slot = put(scene, left, Content::Group, shown(flow(), false));
        let tip =
            HintProps { tip: Some(t("shaders.page.intelTip")), placement: Placement::Bottom, wrap: Some(WRAPPED) };
        let hint = Hint::plant(cx, slot, tip);
        let scene = cx.scene()?;
        scene.set_style(hint.node, row(7.0));
        plant_icon(scene, hint.node, Icon { shape: FLASK_CONICAL, size: 14.0, spin: false }, AMBER_200);
        let intel_text = put(scene, hint.node, plain_text(), flow());
        let cloud = put(scene, left, Content::Group, cloud_style(false));
        let status = put(scene, cloud, Content::Group, Style { min: (Dim::Px(0.0), Dim::Auto), ..row(8.0) });
        let cloud_dot = status_dot(scene, status, white(0.35));
        let cloud_text = put(scene, status, plain_text(), grown());
        let check = CardLink::plant(cx, cloud, &t("shaders.cloud.checkNow"));
        let settings = CardLink::plant(cx, cloud, &t("shaders.cloud.openSettings"));
        let scene = cx.scene()?;
        let right =
            put(scene, parent, Content::Group, Style { wrap: true, align: Align::Center, gap: (14.0, 8.0), ..flow() });
        let nav = ViewNav::plant(scene, right, view);
        let line = Style { size: (Dim::Px(1.0), Dim::Px(24.0)), shrink: 0.0, ..flow() };
        put(scene, right, Content::Box(plate(white(0.1), None, 0.0)), line);
        let group = put(scene, right, Content::Group, Style { shrink: 0.0, ..row(10.0) });
        let switch_label = put(scene, group, plain_text(), flow());
        let tip = HintProps { tip: None, placement: Placement::Left, wrap: Some(WRAPPED) };
        let mut switch_hint = Hint::plant(cx, group, tip);
        let switch = Toggle::plant(cx, switch_hint.node, ToggleProps::default());
        switch_hint.focus_with(switch.node);
        Some(HeaderParts {
            left,
            right,
            gpu,
            intel: (hint, slot),
            intel_text,
            cloud,
            cloud_dot,
            cloud_text,
            check,
            settings,
            nav,
            switch_label,
            switch_hint,
            switch,
            pulsing: None,
        })
    }

    // Writes the card line, the Intel chip, the sharing line, the picked view and the switch from the stores.
    fn update(&mut self, cx: &mut Cx) {
        let overview = cx.stores.shaders.overview.clone();
        let gpu = overview.as_ref().and_then(|overview| overview.gpu.clone()).unwrap_or_default();
        let cloud = cx.stores.shaders.cloud.clone().or_else(|| overview.map(|overview| overview.cloud));
        let said = cloud.as_ref().map(|cloud| cloud_line(cloud, text::now(cx.ui)));
        let on = master(&cx.stores.settings.values);
        let view = cx.stores.session.shaders_view;
        let title = t("shaders.options.precompile.title");
        self.check.set(cx, &t("shaders.cloud.checkNow"));
        self.settings.set(cx, &t("shaders.cloud.openSettings"));
        self.switch.set(cx, ToggleProps { checked: on, aria: Some(title.clone()), ..ToggleProps::default() });
        let tip = Some(t("shaders.options.precompile.description"));
        self.switch_hint.set(cx, HintProps { tip, placement: Placement::Left, wrap: Some(WRAPPED) });
        let Some(scene) = cx.scene() else {
            return;
        };
        self.nav.set(scene, view);
        let card = gpu_words(&gpu.name, &gpu.driver_version);
        scene.set_content(self.gpu, line(&card, 12.5, 400, white(0.8)));
        scene.set_content(self.intel_text, Content::Text(words(&t("shaders.page.intel"), 12.5, 400, AMBER_200)));
        scene.set_style(self.intel.1, shown(flow(), gpu.vendor == ShaderVendor::Intel));
        scene.set_content(self.switch_label, Content::Text(words(&title, 13.0, 500, white(0.8))));
        scene.set_style(self.cloud, cloud_style(said.is_some()));
        let (Some(cloud), Some(said)) = (cloud, said) else {
            return;
        };
        let ink = tone(said.tone);
        scene.set_content(self.cloud_dot, Content::Box(plate(ink.dot, None, 3.5)));
        let busy = said.tone == ShaderTone::Busy;
        if self.pulsing != Some(busy) {
            set_pulse(scene, self.cloud_dot, busy);
            self.pulsing = Some(busy);
        }
        scene.set_content(self.cloud_text, para(&tv(said.key, &said.vars), 12.5, white(0.7)));
        let link = Style { align_self: Some(Align::Center), shrink: 0.0, ..flow() };
        scene.set_style(self.check.node, shown(link.clone(), offers_check_now(&cloud)));
        scene.set_style(self.settings.node, shown(link, cloud.state == CloudState::Off));
    }

    // Saves the switch, checks sharing, opens the sharing options or picks a view, telling whether it took the event.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> (bool, Option<Go>) {
        self.intel.0.event(cx, event);
        self.switch_hint.event(cx, event);
        if let Some(on) = self.switch.event(cx, event) {
            store::set(cx, "shaderPrecompile", &on.to_string());
            return (true, None);
        }
        if self.check.event(cx, event).is_some() {
            sync_shared_shaders(cx, |_, _, _| {});
            return (true, None);
        }
        if self.settings.event(cx, event).is_some() {
            return (true, Some(Go::to(OptionsGroup::Sharing)));
        }
        let view = self.nav.event(cx, event);
        (view.is_some(), view.map(|view| Go { view, section: None }))
    }
}

impl Header {
    // Plants the empty header, without its parts until a usable card is known.
    fn plant(scene: &mut Scene, parent: NodeId) -> Header {
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, header_style(false));
        Header { node, parts: None }
    }

    // Shows, updates or removes the header's parts depending on whether the card can compile.
    fn update(&mut self, cx: &mut Cx) {
        let gpu = cx.stores.shaders.overview.as_ref().and_then(|overview| overview.gpu.clone());
        let usable = usable(gpu.as_ref());
        match (usable, self.parts.is_some()) {
            (true, false) => {
                let view = cx.stores.session.shaders_view;
                self.parts = HeaderParts::plant(cx, self.node, view);
                if let Some(scene) = cx.scene() {
                    scene.set_content(self.node, Content::Box(rule_below()));
                    scene.set_style(self.node, header_style(true));
                }
            }
            (false, true) => {
                let gone = self.parts.take();
                if let Some(scene) = cx.scene() {
                    for node in gone.iter().flat_map(|parts| [parts.left, parts.right]) {
                        scene.remove(node);
                    }
                    scene.set_content(self.node, Content::Group);
                    scene.set_style(self.node, header_style(false));
                }
            }
            _ => {}
        }
        if let Some(parts) = self.parts.as_mut() {
            parts.update(cx);
        }
    }

    // Passes an event to the header's parts, telling whether they took it and where to go.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> (bool, Option<Go>) {
        self.parts.as_mut().map_or((false, None), |parts| parts.event(cx, event))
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
// Fills the space under Settings' tab strip, 24 px from its top and bottom and 40 px from the sides. The game whose
// details are open is kept while the Options view is open; a link from elsewhere may ask to show one game.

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
    open: Option<String>,
    reveal: Option<String>,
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
        let reveal = cx.stores.session.shaders_game.take();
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
            open: None,
            reveal,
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
        if let Some(id) = cx.stores.session.shaders_game.take() {
            self.reveal = Some(id);
        }
        self.sync(cx);
        if let Some(Body::Content { part: Part::Overview(view), .. }) = self.content.as_mut() {
            if let Some(id) = self.reveal.take() {
                view.reveal(cx, id);
            }
        }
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
            self.open = view.open();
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
                let panel = scene.add(parent, Content::Scroll(PANEL_SCROLL));
                let padding = Edges { bottom: 16.0, ..Edges::all(0.0) };
                scene.set_style(panel, Style { direction: Direction::Column, padding, ..panel_style() });
                scene.set_access(panel, Access::new(Role::TabPanel, &name));
                if switched {
                    scene.set(panel, Property::Opacity, 0.0);
                    scene.animate(panel, &[(Property::Opacity, 1.0)], fade(SOLID_FADE_MS));
                }
                let part = match view {
                    ShadersView::Overview => {
                        let open = self.open.clone();
                        Part::Overview(ShaderOverviewView::plant(cx, panel, open, self.reveal.take()))
                    }
                    ShadersView::Options => Part::Options(ShaderOptions::plant(cx, panel)),
                };
                Some(Body::Content { panel, view, part })
            }
        }
    }

    // Removes a body from the scene, keeping which game's details the Overview had open.
    fn drop_body(&mut self, cx: &mut Cx, body: Body) {
        let node = match body {
            Body::Loading(loading) => loading.node,
            Body::Failed(failed) => failed.node,
            Body::NoGpu(card) => card.node,
            Body::Content { panel, part, .. } => {
                match part {
                    Part::Overview(view) => {
                        self.open = view.open();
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
        let (mut took, go) = self.header.as_mut().map_or((false, None), |header| header.event(cx, event));
        if let Some(go) = go {
            self.go(cx, go);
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
            Some(Body::Content { part: Part::Overview(view), .. }) => {
                let (took_it, go) = view.event(cx, event);
                took |= took_it;
                go
            }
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
// The first Shaders view, scrolling as one: on the left what compiles now, any cache warning and what is up next above
// the games table; on the right the Games card, which also filters the table, and the driver's shader cache.

// ------------ What A Part Asks ------------
// A part of the Overview asks the page to open the Options at a group, or the table to show one group of games or all.

enum Ask {
    Took,
    Go(Go),
    Filter(Option<LibraryBucket>),
}

// ------------ The View ------------
// Two columns 16 px apart that wrap when narrow, the wide one from 560 px and the narrow one from 340 px. Every pane in
// them dims to half while pre-compiling is off.

pub struct ShaderOverviewView {
    node: NodeId,
    queue: Option<QueueSection>,
    games: Option<GamesPane>,
    library: Option<LibraryCard>,
    cache: Option<CacheCard>,
    filter: Option<LibraryBucket>,
    master: bool,
}

// Gives one of the Overview's two columns, growing from the given width.
fn side_style(grow: f32, basis: f32) -> Style {
    Style { grow, shrink: 1.0, basis: Dim::Px(basis), min: (Dim::Px(0.0), Dim::Auto), ..column(16.0) }
}

impl ShaderOverviewView {
    // Plants both columns with the queue, the games table and the two cards, an asked game's details open.
    pub fn plant(cx: &mut Cx, viewport: NodeId, open: Option<String>, reveal: Option<String>) -> ShaderOverviewView {
        let on = master(&cx.stores.settings.values);
        let mut view = ShaderOverviewView {
            node: viewport,
            queue: None,
            games: None,
            library: None,
            cache: None,
            filter: None,
            master: on,
        };
        let Some(scene) = cx.scene() else {
            return view;
        };
        let columns = Style { wrap: true, align: Align::Start, gap: (16.0, 16.0), ..grown() };
        view.node = put(scene, viewport, Content::Group, columns);
        let left = put(scene, view.node, Content::Group, side_style(999.0, 560.0));
        let right = put(scene, view.node, Content::Group, side_style(1.0, 340.0));
        view.queue = QueueSection::plant(cx, left);
        let Some(scene) = cx.scene() else {
            return view;
        };
        let (table, games, cache) = (rise(scene, left, 2), rise(scene, right, 1), rise(scene, right, 2));
        view.games = GamesPane::plant(cx, table, viewport, open, reveal);
        view.library = LibraryCard::plant(cx, games);
        view.cache = CacheCard::plant(cx, cache);
        view.update(cx, Changed::SHADERS);
        view
    }

    // Gives the game whose details are open, kept while the Options view shows.
    pub fn open(&self) -> Option<String> {
        self.games.as_ref().and_then(|games| games.open.clone())
    }

    // Shows every game again and opens one game's details, bringing it into view.
    pub fn reveal(&mut self, cx: &mut Cx, game_id: String) {
        self.filter = None;
        if let Some(games) = self.games.as_mut() {
            games.reveal = Some(game_id.clone());
            games.open = Some(game_id);
        }
        self.update(cx, Changed::SHADERS);
    }

    // Redraws every part, and dims or lights the panes when the switch flips.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(reads()) {
            return;
        }
        let Some(overview) = cx.stores.shaders.overview.clone() else {
            return;
        };
        if let Some(queue) = self.queue.as_mut() {
            queue.update(cx, &overview);
        }
        if let Some(games) = self.games.as_mut() {
            games.update(cx, &overview, self.filter);
        }
        if let Some(card) = self.library.as_mut() {
            card.update(cx, &overview.games, self.filter);
        }
        if let Some(card) = self.cache.as_mut() {
            card.update(cx, &overview);
        }
        let on = master(&cx.stores.settings.values);
        if on != self.master {
            self.master = on;
            let panes = self.panes();
            if let Some(scene) = cx.scene() {
                for node in panes {
                    dim_pane(scene, node, on);
                }
            }
        }
    }

    // Lists every pane the view shows, the ones that dim while pre-compiling is off.
    fn panes(&self) -> Vec<NodeId> {
        let mut panes = self.queue.as_ref().map(QueueSection::panes).unwrap_or_default();
        panes.extend(self.games.as_ref().map(|games| games.node));
        panes.extend(self.library.as_ref().map(|card| card.node));
        panes.extend(self.cache.as_ref().map(|card| card.node));
        panes
    }

    // Passes an event to every part, filters the table when asked, telling whether one took it and where to go.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> (bool, Option<Go>) {
        let asks = [
            self.queue.as_mut().and_then(|part| part.event(cx, event)),
            self.games.as_mut().and_then(|part| part.event(cx, event)),
            self.library.as_mut().and_then(|part| part.event(cx, event)),
            self.cache.as_mut().and_then(|part| part.event(cx, event)),
        ];
        let (mut took, mut go) = (false, None);
        for ask in asks.into_iter().flatten() {
            took = true;
            match ask {
                Ask::Took => {}
                Ask::Go(to) => go = Some(to),
                Ask::Filter(filter) => {
                    self.filter = filter;
                    self.update(cx, Changed::SHADERS);
                }
            }
        }
        (took, go)
    }

    // Removes the view, stopping any details still folding.
    pub fn remove(mut self, cx: &mut Cx) {
        if let Some(games) = self.games.take() {
            games.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ A Game's Words ------------
// What a game's status says from its status, live job and queue place: the label (its place while queued), the short
// reason and note, the full story for the tooltip, the dot, and what it can do.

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
    pub detail: String,
    pub note: String,
    pub tip: String,
    pub tone: ShaderTone,
    pub dot: Color,
    pub pulsing: bool,
    pub working: bool,
    pub percent: f64,
    pub can_compile: bool,
    pub queued: Option<usize>,
}

// Gives a game's place among the waiting games, counting from one, or nothing when it is not waiting.
pub fn waiting_place(queue: &ShaderQueueState, game_id: &str) -> Option<usize> {
    queue_waiting(queue).iter().position(|item| item.game_id == game_id).map(|at| at + 1)
}

// Works out a game's label, reason, note, tooltip, dot and meter from its status, job and queue place.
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
    let why = status.detail.map(|key| tv(key, &args)).unwrap_or_default();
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
    let long = status.long.map(|key| tv(key, &args)).unwrap_or_else(|| why.clone());
    let note = status.note.map(t).unwrap_or_default();
    let joined = |parts: Vec<String>| parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ");
    let mut told = vec![label.clone(), long];
    told.extend(extra.iter().cloned());
    told.extend([note.clone()].into_iter().chain(mods_note(game).map(t)));
    let tip = joined(told);
    let detail = joined(std::iter::once(why).chain(extra).collect());
    let percent = if working { status.percent.unwrap_or(0.0) } else { percent_of_counts(game, live) };
    let dot = if queued.is_some() { WARNING } else { tone(status.tone).dot };
    GameWords {
        name,
        label,
        detail,
        note,
        tip,
        tone: status.tone,
        dot,
        pulsing: working || recorder_busy(game),
        working,
        percent,
        can_compile: can_compile(game, cx.master),
        queued,
    }
}

// Gives how much of a game is compiled as a percent of what its card can build.
fn percent_of_counts(game: &ShaderGameStatus, job: Option<&ShaderJob>) -> f64 {
    let counts = row_counts(game, job);
    percent_of(counts.done, counts.total)
}

// Works out a game's words from the stores' current status, job and queue.
pub fn words_for(cx: &Cx, game: &ShaderGameStatus) -> GameWords {
    let context = StatusContext::of(cx);
    let queue = &cx.stores.shaders.queue;
    let entry = queue_entry(queue, &game.game_id);
    let place = waiting_place(queue, &game.game_id);
    game_words(game, cx.stores.shaders.jobs.get(&game.game_id), entry, place, &context)
}

// ------------ A Game's Facts ------------
// The words the table and the details show: the engine and API, where the shaders came from, the notes, the last or
// first compile and what the last scan of the files found.

const MANY_REFUSED: f64 = 10.0;

// Builds the count arguments for a translated count line.
fn counted(n: f64) -> [(&'static str, Arg); 2] {
    [("count", Arg::Number(n)), ("n", Arg::Text(num(n)))]
}

// Words a game's engine and graphics API for the line under its name.
pub fn engine_line(game: &ShaderGameStatus) -> String {
    let engine = game.engine.map(|engine| t(&format!("shaders.engine.{}", engine.as_str())));
    engine.into_iter().chain(api_label(&game.api).map(str::to_string)).collect::<Vec<_>>().join(" · ")
}

// Words where a game's shaders came from and what they take on disk, with the length of the leading total.
pub fn sources_text(game: &ShaderGameStatus) -> Option<(String, usize)> {
    let sources = shader_sources(game);
    if sources.total <= 0.0 {
        return None;
    }
    let total = num(sources.total);
    let vars = [
        ("files", Arg::Text(num(sources.files))),
        ("recorded", Arg::Text(num(sources.recorded))),
        ("shared", Arg::Text(num(sources.shared))),
    ];
    let disk = game.recording_bytes + game.shared_bytes + game.library_bytes;
    let on_disk = (disk > 0.0).then(|| tv("shaders.games.onDisk", &[("size", Arg::Text(fmt_bytes(disk)))]));
    let parts = [Some(total.clone()), Some(tv("shaders.games.sourcesLine", &vars)), on_disk];
    Some((parts.into_iter().flatten().collect::<Vec<_>>().join(" · "), total.len()))
}

// Tells whether a game compiles only from recordings, its own or those shared on peebify.net.
pub fn compiles_from_shared(game: &ShaderGameStatus) -> bool {
    (game.supported || game.reason == Some(ShaderReason::NeedsRecording))
        && matches!(game.coverage, ShaderCoverage::Recording | ShaderCoverage::None)
}

// Words what a game that compiles from shared recordings has to work with, or nothing for other games.
pub fn shared_note(game: &ShaderGameStatus, name: &str, sharing: bool) -> Option<String> {
    if !compiles_from_shared(game) {
        return None;
    }
    if !sharing {
        return Some(tv("shaders.games.sharedOff", &[game_arg(name)]));
    }
    let dx12 = game.api == "dx12";
    let n = if dx12 { game.shared_pipelines } else { game.shared };
    if n <= 0.0 {
        return Some(tv("shaders.games.sharedWaiting", &[game_arg(name)]));
    }
    let key = if dx12 { "shaders.games.sharedPipelines" } else { "shaders.games.sharedShaders" };
    let [count, n] = counted(n);
    Some(tv(key, &[count, n, game_arg(name)]))
}

// Words the note that Task Manager shows Peebify's compiler while a game compiles, or nothing.
pub fn compiler_note(job: Option<&ShaderJob>) -> Option<String> {
    let running = |job: &&ShaderJob| matches!(job.phase, ShaderPhase::Compiling | ShaderPhase::Finishing);
    let job = job.filter(|job| job.kind == ShaderJobKind::Compile).filter(running)?;
    let exe = Some(job.exe_name.clone()).filter(|exe| !exe.is_empty())?;
    Some(tv("shaders.games.taskManagerNote", &[("exe", Arg::Text(exe))]))
}

// Words a game's notes: shared recordings, crashing pipelines, mods, shaders kept aside and the compiler's name.
pub fn game_notes(game: &ShaderGameStatus, name: &str, sharing: bool, job: Option<&ShaderJob>) -> Vec<String> {
    let kept = game.kept.as_ref().map(|kept| {
        let vars = [("size", Arg::Text(fmt_bytes(kept.bytes))), ("outside", Arg::Text(fmt_bytes(kept.outside)))];
        tv("shaders.games.keptNote", &vars)
    });
    [
        shared_note(game, name, sharing),
        (game.crashed > 0.0).then(|| tv("shaders.games.crashedNote", &counted(game.crashed))),
        mods_note(game).map(t),
        kept,
        compiler_note(job),
    ]
    .into_iter()
    .flatten()
    .collect()
}

// Words when, how long, with which driver and with which graphics API a compile ran.
pub fn compile_meta(last: &ShaderLastCompile, now: f64) -> String {
    let api = last.api.as_deref().filter(|api| !api.is_empty());
    [
        last.at_ms.filter(|at| *at > 0.0).map(|at| fmt_rel_time(at, now)),
        last.secs
            .filter(|secs| *secs > 0.0)
            .map(|secs| tv("shaders.compile.took", &[("time", Arg::Text(fmt_secs(secs)))])),
        last.driver_version
            .clone()
            .filter(|version| !version.is_empty())
            .map(|version| tv("shaders.compile.driver", &[("version", Arg::Text(version))])),
        api.map(|api| api_label(api).map_or_else(|| api.to_string(), str::to_string)),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
}

// Words what a game's last compile did, or before its first one what it will take.
pub fn compile_lines(game: &ShaderGameStatus, idle: bool) -> Vec<String> {
    let Some(last) = game.last_compile.as_ref() else {
        let first = if game.compiled > 0.0 { "shaders.status.whyLong.unfinished" } else { "shaders.compile.never" };
        let time = game.estimate_secs.filter(|secs| *secs > 0.0).map(fmt_secs);
        let size = game.cache_estimate.filter(|bytes| *bytes > 0.0).map(fmt_bytes);
        return [
            Some(t(first)),
            time.map(|time| tv("shaders.compile.estimate", &[("time", Arg::Text(time))])),
            size.map(|size| tv("shaders.compile.cacheEstimate", &[("size", Arg::Text(size))])),
            idle.then(|| t("shaders.compile.background")),
        ]
        .into_iter()
        .flatten()
        .collect();
    };
    let mut lines = Vec::new();
    if let Some(counts) = last.counts.as_ref() {
        if counts.refused + counts.crashed + counts.hung == 0.0 {
            lines.push(t("shaders.compile.nothingFailed"));
        } else if counts.refused > 0.0 {
            let many = counts.refused * MANY_REFUSED > counts.items;
            let key = if many { "shaders.compile.refusedMany" } else { "shaders.compile.refusedFew" };
            lines.push(tv(key, &counted(counts.refused)));
        }
        let skipped = [
            ("shaders.compile.unbuilt", counts.unbuilt),
            ("shaders.compile.crashed", counts.crashed),
            ("shaders.compile.hung", counts.hung),
        ];
        lines.extend(skipped.into_iter().filter(|(_, n)| *n > 0.0).map(|(key, n)| tv(key, &counted(n))));
    }
    if let Some(percent) = game.coverage_percent {
        lines.push(tv("shaders.compile.coverage", &[("percent", Arg::Number(percent))]));
    }
    if game.left_out > 0.0 {
        lines.push(tv("shaders.compile.leftOut", &counted(game.left_out)));
        if game.record_enabled {
            lines.push(t("shaders.compile.leftOutRecording"));
        }
    }
    if let Some(bytes) = last.cache_bytes.filter(|bytes| *bytes > 0.0) {
        lines.push(tv("shaders.compile.cache", &[("size", Arg::Text(fmt_bytes(bytes)))]));
    }
    if game.last_compile_ms.is_some() {
        lines.push(t("shaders.compile.gamePrepares"));
    }
    lines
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

// Tells whether a game's files can be scanned for shaders, which only Unity games on DirectX 11 can.
pub fn scans_files(game: &ShaderGameStatus) -> bool {
    game.engine == Some(ShaderEngine::Unity) && game.api == "dx11"
}

// Words what the last scan of a game's files found, or that none ran yet.
pub fn files_line(game: &ShaderGameStatus) -> String {
    let Some(scan) = game.scan.as_ref() else {
        return t("shaders.scan.never");
    };
    let found = ShaderFinishedScan {
        files: scan.files,
        with_shaders: scan.files_with_shaders,
        blobs: scan.blobs,
        unreadable: scan.unreadable,
    };
    let note = scan_note(&found);
    let any = scan.blobs > 0.0;
    [
        Some(tv(note.key, &note.vars)),
        (any && scan.unreadable > 0.0).then(|| tv("shaders.scan.unreadable", &counted(scan.unreadable))),
        (any && game.coverage == ShaderCoverage::Partial).then(|| t(partial_note(game).scan)),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ")
}

// Returns the wording key for why recording is blocked, naming Vulkan when the card can't compile it yet.
fn record_block_key(game: &ShaderGameStatus) -> Option<String> {
    Some(match game.record_block?.as_str() {
        "gpu" if game.api == "vulkan" => "shaders.record.block.gpuVulkan".to_string(),
        name => format!("shaders.record.block.{name}"),
    })
}

// Gives the recording row's line from the recorder's state, a block, a lost opt-in, the size limit or what is saved.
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
    if let Some(key) = record_block_key(game) {
        return tv(&key, &named);
    }
    if !game.record_enabled && game.record_again {
        return tv("shaders.record.again", &named);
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

// Gives the wording key for why the traversal fix is blocked, or none when it isn't.
fn traversal_block_key(game: &ShaderGameStatus) -> Option<&'static str> {
    Some(match game.traversal_block? {
        ShaderTraversalBlock::NotDx12 => "shaders.traversal.block.notDx12",
        ShaderTraversalBlock::Gpu => "shaders.traversal.block.gpu",
        ShaderTraversalBlock::Blocked => "shaders.traversal.block.blocked",
        ShaderTraversalBlock::Protected => "shaders.traversal.block.protected",
    })
}

// Gives the traversal fix row's line: a block, off, off while mods are on, or how its last session went.
pub fn traversal_line(game: &ShaderGameStatus, name: &str) -> String {
    let named = [game_arg(name)];
    if let Some(key) = traversal_block_key(game) {
        return tv(key, &named);
    }
    if !game.traversal_enabled {
        return tv("shaders.traversal.off", &named);
    }
    if game.mods_active {
        return t("shaders.traversal.modded");
    }
    match game.traversal_run {
        None => tv("shaders.traversal.onEmpty", &named),
        Some(run) if run.active => tv("shaders.traversal.placed", &counted(run.placed)),
        Some(_) => t("shaders.traversal.inactive"),
    }
}

// Tells whether a recording is left on disk to delete while recording is off.
pub fn offers_delete(game: &ShaderGameStatus) -> bool {
    !game.record_enabled && game.recording_bytes > 0.0
}

// ------------ Games Table ------------
// Every game, those ready to compile first, filtered by the Games card: how much is compiled, its cache, its status and
// its buttons, with the column names once the table is 900 px wide. One game's details open under it at a time.

const WIDE_TABLE: f32 = 900.0;
const CHEVRON_MS: u32 = 200;

#[derive(Default)]
struct Spinning(bool);

#[derive(Clone, Debug, Default)]
struct Facts {
    sharing: bool,
    limit_mb: f64,
    idle: bool,
    raise: bool,
    clears: bool,
    now: f64,
    finished: Vec<ShaderFinishedItem>,
}

impl Facts {
    // Gathers what every open game's details read: sharing, the recording limit, the background mode and the cache.
    fn of(cx: &mut Cx) -> Facts {
        let now = text::now(cx.ui);
        let background = value_of(cx, "shaderBackground");
        let values = &cx.stores.settings.values;
        let overview = cx.stores.shaders.overview.as_ref();
        Facts {
            sharing: shares_download(values),
            limit_mb: values.get("shaderRecordLimit").and_then(|value| value.parse::<f64>().ok()).unwrap_or(0.0),
            idle: background_mode_of(Some(&background)) == ShaderBackground::Idle,
            raise: overview.is_some_and(|overview| can_raise_limit(&overview.cache)),
            clears: overview.and_then(|overview| overview.cleanup.as_ref()).is_some_and(|cleanup| cleanup.clears),
            now,
            finished: cx.stores.shaders.queue.finished.clone(),
        }
    }
}

// Gives the toolbar's Refresh button, its arrows turning while a fresh read runs.
fn refresh_props(spin: bool) -> IconButtonProps {
    let look = IconLook {
        side: 34.0,
        radius: RADIUS_UI,
        fill: white(0.05),
        hover_fill: white(0.12),
        ink: Ink { rest: white(0.8), hover: white(1.0) },
        ..icon_look()
    };
    let icon = Some(Icon { shape: REFRESH_CW, size: 14.0, spin });
    IconButtonProps { label: t("shaders.page.refresh"), icon, look, ..IconButtonProps::default() }
}

// Gives a fixed-width table cell.
fn cell(width: f32) -> Style {
    Style { size: (Dim::Px(width), Dim::Auto), shrink: 0.0, ..flow() }
}

pub struct GamesPane {
    pub node: NodeId,
    viewport: NodeId,
    shown_text: NodeId,
    show_all: CardLink,
    refresh: IconButton,
    columns: NodeId,
    names: [NodeId; 4],
    list: NodeId,
    empty: NodeId,
    empty_text: NodeId,
    rows: Vec<GameRow>,
    open: Option<String>,
    reveal: Option<String>,
    wide: bool,
    filtered: bool,
}

impl GamesPane {
    // Plants the table's pane with its toolbar, column names, list and empty line.
    fn plant(
        cx: &mut Cx,
        parent: NodeId,
        viewport: NodeId,
        open: Option<String>,
        reveal: Option<String>,
    ) -> Option<GamesPane> {
        let on = master(&cx.stores.settings.values);
        let spin = cx.ui.slot::<Spinning>().0;
        let scene = cx.scene()?;
        let node = held_pane(scene, parent, &t("shaders.views.games"), on);
        scene.set_clip(node, Clip::Rounded(Corners::all(RADIUS_UI)));
        scene.watch_size(node, true);
        let padding = Edges { top: 12.0, right: 16.0, bottom: 12.0, left: 16.0 };
        let bar = put(
            scene,
            node,
            Content::Group,
            Style { wrap: true, align: Align::Center, gap: (10.0, 8.0), padding, ..flow() },
        );
        let shown_text = put(scene, bar, plain_text(), shown(flow(), false));
        let show_all = CardLink::plant(cx, bar, &t("shaders.games.showAll"));
        let scene = cx.scene()?;
        put(scene, bar, Content::Group, Style { grow: 1.0, ..flow() });
        let refresh = IconButton::plant(cx, bar, refresh_props(spin));
        let scene = cx.scene()?;
        let padding = ruled(Edges { top: 10.0, right: 16.0, bottom: 10.0, left: 16.0 }, true, false);
        let columns =
            put(scene, node, Content::Box(rule(true, false, white(0.0))), shown(Style { padding, ..row(18.0) }, false));
        scene.set_access(columns, Access { hidden: true, ..Access::new(Role::Group, "") });
        let name_cell = Style {
            grow: 1.0,
            shrink: 1.0,
            basis: Dim::Px(200.0),
            padding: Edges { left: 48.0, ..Edges::all(0.0) },
            ..grown()
        };
        let cells = [name_cell, cell(150.0), Style { justify: Align::End, ..cell(64.0) }, cell(220.0), cell(200.0)];
        let cells = cells.map(|style| put(scene, columns, Content::Group, style));
        let names = [0, 1, 2, 3].map(|at| put(scene, cells[at], plain_text(), flow()));
        let list = put(scene, node, Content::Box(rule(true, false, white(0.0))), list_style(false));
        let empty = put(scene, node, Content::Box(rule(true, false, white(0.0))), empty_style(false));
        let empty_text = put(scene, empty, plain_text(), grown());
        let open = reveal.clone().or(open);
        Some(GamesPane {
            node,
            viewport,
            shown_text,
            show_all,
            refresh,
            columns,
            names,
            list,
            empty,
            empty_text,
            rows: Vec::new(),
            open,
            reveal,
            wide: false,
            filtered: false,
        })
    }

    // Redraws the toolbar, the column names and every row in today's order for the picked group of games.
    fn update(&mut self, cx: &mut Cx, overview: &ShaderOverview, filter: Option<LibraryBucket>) {
        let on = master(&cx.stores.settings.values);
        let picked: Vec<ShaderGameStatus> = overview
            .games
            .iter()
            .filter(|game| filter.is_none_or(|bucket| library_bucket(game, on) == bucket))
            .cloned()
            .collect();
        let sections = section_games(&picked, shader_game_name, on);
        let list: Vec<ShaderGameStatus> =
            sections.ready.iter().chain(sections.other.iter()).map(|game| (*game).clone()).collect();
        if self.open.as_ref().is_some_and(|id| !list.iter().any(|game| game.game_id == *id)) {
            self.open = None;
        }
        if self.reveal.as_ref().is_some_and(|id| !list.iter().any(|game| game.game_id == *id)) {
            self.reveal = None;
        }
        self.place_rows(cx, &list);
        let facts = Facts::of(cx);
        let count = self.rows.len();
        for (index, (row, game)) in self.rows.iter_mut().zip(&list).enumerate() {
            let words = words_for(cx, game);
            row.update(cx, game, words, index + 1 == count, &facts);
            let open = self.open.as_deref() == Some(row.id.as_str());
            if open != row.open {
                row.open(cx, open, false, &facts);
            }
        }
        if let Some(id) = self.reveal.clone() {
            let node = self.rows.iter().find(|row| row.id == id).map(|row| row.node);
            if let (Some(node), Some(scene)) = (node, cx.scene()) {
                scene.watch_size(node, true);
            }
        }
        self.filtered = filter.is_some();
        let spin = cx.ui.slot::<Spinning>().0;
        self.refresh.set(cx, refresh_props(spin));
        self.show_all.set(cx, &t("shaders.games.showAll"));
        let total = overview.games.len();
        let Some(scene) = cx.scene() else {
            return;
        };
        let shown_words = tv(
            "shaders.library.shown",
            &[("shown", Arg::Number(list.len() as f64)), ("total", Arg::Number(total as f64))],
        );
        scene.set_content(self.shown_text, Content::Text(tabular_look(&shown_words, 12.0, white(0.7))));
        scene.set_style(self.shown_text, shown(flow(), self.filtered));
        let link = Style { align_self: Some(Align::Center), shrink: 0.0, ..flow() };
        scene.set_style(self.show_all.node, shown(link, self.filtered));
        let keys = ["shaders.table.game", "shaders.table.pipelines", "shaders.table.cache", "shaders.table.status"];
        for (node, key) in self.names.iter().zip(keys) {
            scene.set_content(*node, Content::Text(words(&t(key), 11.5, 500, white(0.55))));
        }
        let padding = ruled(Edges { top: 10.0, right: 16.0, bottom: 10.0, left: 16.0 }, true, false);
        let listed = !list.is_empty();
        scene.set_style(self.columns, shown(Style { padding, ..row(18.0) }, listed && self.wide));
        scene.set_style(self.list, list_style(listed));
        scene.set_style(self.empty, empty_style(!listed));
        let none = if total == 0 { "shaders.games.none" } else { "shaders.games.noneInFilter" };
        let mut look = words(&t(none), 13.5, 400, white(0.7));
        look.centered = true;
        scene.set_content(self.empty_text, Content::Text(look));
    }

    // Keeps the rows of games still listed, plants new ones and puts them in the list's order.
    fn place_rows(&mut self, cx: &mut Cx, list: &[ShaderGameStatus]) {
        let mut kept: Vec<GameRow> = Vec::new();
        for row in self.rows.drain(..) {
            if list.iter().any(|game| game.game_id == row.id) {
                kept.push(row);
            } else {
                row.remove(cx);
            }
        }
        for game in list {
            match kept.iter().position(|row| row.id == game.game_id) {
                Some(at) => self.rows.push(kept.remove(at)),
                None => self.rows.extend(GameRow::plant(cx, self.list, &game.game_id, self.wide)),
            }
        }
        if let Some(scene) = cx.scene() {
            for (index, row) in self.rows.iter().enumerate() {
                scene.reorder(row.node, index);
            }
        }
    }

    // Lays the table out again when it crosses 900 px, showing the column names only when wide.
    fn sized(&mut self, cx: &mut Cx, width: f32) {
        let wide = width >= WIDE_TABLE;
        if wide == self.wide {
            return;
        }
        self.wide = wide;
        let listed = !self.rows.is_empty();
        let Some(scene) = cx.scene() else {
            return;
        };
        for row in self.rows.iter_mut() {
            row.lay(scene, wide);
        }
        let padding = ruled(Edges { top: 10.0, right: 16.0, bottom: 10.0, left: 16.0 }, true, false);
        scene.set_style(self.columns, shown(Style { padding, ..row(18.0) }, listed && wide));
    }

    // Opens a game's details, closing the one that was open, or closes them when they were already open.
    fn toggle(&mut self, cx: &mut Cx, id: &str) {
        let opening = self.open.as_deref() != Some(id);
        let facts = Facts::of(cx);
        for row in self.rows.iter_mut() {
            let open = opening && row.id == id;
            if open != row.open {
                row.open(cx, open, true, &facts);
            }
        }
        self.open = opening.then(|| id.to_string());
    }

    // Scrolls the page so the asked game's row sits 16 px under its top.
    fn bring_up(&mut self, cx: &mut Cx, node: NodeId) {
        let viewport = self.viewport;
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.watch_size(node, false);
        let (Some(anchor), Some(frame)) = (scene.bounds(node), scene.bounds(viewport)) else {
            return;
        };
        let offset = scroll::offset(scene, viewport) + anchor.y - frame.y - SCROLL_MARGIN;
        scroll::scroll_to(scene, viewport, offset.max(0.0), true);
    }

    // Handles the toolbar, the rows and their details, giving back what the table asks the view.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Ask> {
        if let Event::Sized { node, rect } = event {
            if *node == self.node {
                self.sized(cx, rect.w);
            }
            let revealed = self.reveal.as_ref().and_then(|id| self.rows.iter().find(|row| row.id == *id));
            if let Some(row) = revealed.filter(|row| row.node == *node).map(|row| row.node) {
                self.reveal = None;
                self.bring_up(cx, row);
            }
        }
        if self.filtered && self.show_all.event(cx, event).is_some() {
            return Some(Ask::Filter(None));
        }
        if self.refresh.event(cx, event).is_some() {
            cx.ui.slot::<Spinning>().0 = true;
            self.refresh.set(cx, refresh_props(true));
            refresh(cx, true, |cx, _| {
                cx.ui.slot::<Spinning>().0 = false;
                cx.stores.changed.insert(Changed::SHADERS);
            });
            return None;
        }
        let mut toggled = None;
        let mut ask = None;
        for row in self.rows.iter_mut() {
            match row.event(cx, event) {
                Some(RowAsk::Toggle) => toggled = Some(row.id.clone()),
                Some(RowAsk::Go(go)) => ask = Some(Ask::Go(go)),
                None => {}
            }
        }
        if let Some(id) = toggled {
            self.toggle(cx, &id);
        }
        ask
    }

    // Removes the table, stopping any details still folding.
    fn remove(self, cx: &mut Cx) {
        for row in self.rows {
            row.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// Gives the list's style, with room for its top hairline, left out of layout while empty.
fn list_style(on: bool) -> Style {
    shown(Style { padding: ruled(Edges::all(0.0), true, false), ..column(0.0) }, on)
}

// Gives the empty line's style, shown only while no game is listed.
fn empty_style(on: bool) -> Style {
    let padding = ruled(Edges { top: 40.0, right: 20.0, bottom: 40.0, left: 20.0 }, true, false);
    shown(Style { direction: Direction::Column, align: Align::Center, padding, ..flow() }, on)
}

// Builds a small text look in tabular figures.
fn tabular_look(text: &str, size: f32, color: Color) -> TextLook {
    let mut look = words(text, size, 400, color);
    look.tabular = true;
    look
}

// ------------ A Game Row ------------
// Icon, name and engine; pipelines with a 5 px meter; the cache, Windows' part in its tooltip; the status, its story
// in its tooltip; Stop while working, else its queue place or Add and Compile now; the chevron opening its details.

enum RowAsk {
    Toggle,
    Go(Go),
}

// Builds a row's accent Compile now button, disabled when the game cannot compile.
fn compile_props(name: &str, enabled: bool) -> ButtonProps {
    ButtonProps {
        label: t("shaders.row.compileNow"),
        variant: Variant::Accent,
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
        icon: glyph(PLUS, 15.0),
        look: icon_look(),
        ..IconButtonProps::default()
    }
}

// Builds the chevron that shows or hides a game's details.
fn chevron_props(name: &str, open: bool) -> IconButtonProps {
    let key = if open { "shaders.row.hideFor" } else { "shaders.row.detailsFor" };
    IconButtonProps {
        label: tv(key, &[game_arg(name)]),
        tip: Some(t("shaders.row.details")),
        placement: Placement::Left,
        icon: glyph(CHEVRON_DOWN, 16.0),
        look: icon_look(),
        ..IconButtonProps::default()
    }
}

#[derive(Clone, Debug, PartialEq)]
struct RowLook {
    words: GameWords,
    sub: String,
    counts: String,
    percent: String,
    cache: String,
    detail: String,
    last: bool,
}

struct GameRow {
    id: String,
    node: NodeId,
    main: NodeId,
    name_cell: NodeId,
    icon: GameIcon,
    name: NodeId,
    sub: NodeId,
    pipes: NodeId,
    counts: NodeId,
    percent: NodeId,
    meter: NodeId,
    fill: LiveFill,
    cache: Hint,
    cache_text: NodeId,
    status: Hint,
    dot: NodeId,
    label: NodeId,
    detail: NodeId,
    note: NodeId,
    buttons: NodeId,
    slots: [NodeId; 4],
    stop: ActionButton,
    queued: NodeId,
    add: IconButton,
    compile: ActionButton,
    chevron: IconButton,
    fold: Fold,
    details: Option<Details>,
    game: ShaderGameStatus,
    drawn: Option<RowLook>,
    pulsing: Option<bool>,
    open: bool,
    wide: bool,
}

// Gives a status line's style, indented past the dot.
fn indented(on: bool) -> Style {
    shown(Style { padding: Edges { left: 14.0, ..Edges::all(0.0) }, ..grown() }, on)
}

impl GameRow {
    // Plants a game's row with its cells, its buttons and its closed details.
    fn plant(cx: &mut Cx, parent: NodeId, id: &str, wide: bool) -> Option<GameRow> {
        let name_of = shader_game_name(id);
        let scene = cx.scene()?;
        let node = put(scene, parent, Content::Box(rule(false, false, white(0.0))), column(0.0));
        let main = put(scene, node, plain_box(), flow());
        scene.set_input(main, Input { hit: Hit::Box, ..Input::default() });
        let rest = plate(white(0.0), None, 0.0);
        scene.set_states(main, lit(&rest, plate(white(0.035), None, 0.0), None));
        let name_cell = put(scene, main, Content::Group, row(12.0));
        let icon = GameIcon::plant(cx, name_cell, id, 36.0, false);
        let scene = cx.scene()?;
        let named = put(scene, name_cell, Content::Group, Style { grow: 1.0, ..column_min(1.0) });
        let name = put(scene, named, plain_text(), grown());
        let sub = put(scene, named, plain_text(), grown());
        let pipes = put(scene, main, Content::Group, column(6.0));
        let top = put(scene, pipes, Content::Group, Style { justify: Align::Between, ..row(8.0) });
        let counts = put(scene, top, plain_text(), Style { grow: 1.0, ..grown() });
        let percent = put(scene, top, plain_text(), Style { shrink: 0.0, ..flow() });
        let meter = track(scene, pipes, 5.0);
        let fill = LiveFill::plant(cx, meter, 5.0, FillProps::default());
        let cache = Hint::plant(cx, main, HintProps::default());
        let scene = cx.scene()?;
        let cache_text = put(scene, cache.node, plain_text(), flow());
        let status = Hint::plant(cx, main, HintProps { wrap: Some(WRAPPED), ..HintProps::default() });
        let scene = cx.scene()?;
        let head = put(scene, status.node, Content::Group, Style { min: (Dim::Px(0.0), Dim::Auto), ..row(7.0) });
        let dot = status_dot(scene, head, white(0.35));
        let label = put(scene, head, plain_text(), Style { grow: 1.0, ..grown() });
        let detail = put(scene, status.node, plain_text(), indented(true));
        let note = put(scene, status.node, plain_text(), indented(false));
        let buttons = put(scene, main, Content::Group, row(6.0));
        let slots = [(); 4].map(|()| put(scene, buttons, Content::Group, shown(flow(), false)));
        let stop = ActionButton::plant(cx, slots[0], stop_props(&name_of));
        let scene = cx.scene()?;
        let padding = Edges { left: 6.0, right: 6.0, ..Edges::all(0.0) };
        let queued = put(scene, slots[1], plain_text(), Style { padding, ..flow() });
        let add = IconButton::plant(cx, slots[2], add_props(&name_of));
        let compile = ActionButton::plant(cx, slots[3], compile_props(&name_of, false));
        let chevron = IconButton::plant(cx, buttons, chevron_props(&name_of, false));
        let scene = cx.scene()?;
        scene.set_origin(chevron.node, (0.5, 0.5));
        let fold = Fold::plant(scene, node);
        let mut row = GameRow {
            id: id.to_string(),
            node,
            main,
            name_cell,
            icon,
            name,
            sub,
            pipes,
            counts,
            percent,
            meter,
            fill,
            cache,
            cache_text,
            status,
            dot,
            label,
            detail,
            note,
            buttons,
            slots,
            stop,
            queued,
            add,
            compile,
            chevron,
            fold,
            details: None,
            game: ShaderGameStatus::default(),
            drawn: None,
            pulsing: None,
            open: false,
            wide,
        };
        row.lay(scene, wide);
        Some(row)
    }

    // Lays the row out for a wide table with fixed columns, or a narrow one that wraps.
    fn lay(&mut self, scene: &mut Scene, wide: bool) {
        self.wide = wide;
        let padding = Edges { top: 12.0, right: 16.0, bottom: 12.0, left: 16.0 };
        let gap = (if wide { 18.0 } else { 14.0 }, 12.0);
        scene.set_style(self.main, Style { wrap: !wide, align: Align::Center, gap, padding, ..flow() });
        let basis = Dim::Px(if wide { 200.0 } else { 120.0 });
        scene.set_style(self.name_cell, Style { grow: 1.0, shrink: 1.0, basis, ..row_min(12.0) });
        scene.set_style(
            self.pipes,
            Style { direction: Direction::Column, gap: (0.0, 6.0), ..cell(if wide { 150.0 } else { 130.0 }) },
        );
        scene.set_style(self.cache.node, Style { justify: Align::End, ..cell(64.0) });
        let status = if wide {
            Style { direction: Direction::Column, gap: (0.0, 2.0), ..cell(220.0) }
        } else {
            Style { grow: 1.0, shrink: 1.0, basis: Dim::Px(160.0), ..column_min(2.0) }
        };
        scene.set_style(self.status.node, status);
        let buttons = if wide { cell(200.0) } else { Style { grow: 1.0, ..flow() } };
        scene.set_style(self.buttons, Style { align: Align::Center, justify: Align::End, gap: (6.0, 0.0), ..buttons });
        if let Some(details) = self.details.as_ref() {
            details.lay(scene, wide);
        }
    }

    // Redraws the row from the game's status and words, and its details when they are open.
    fn update(&mut self, cx: &mut Cx, game: &ShaderGameStatus, words: GameWords, last: bool, facts: &Facts) {
        let live = cx.stores.shaders.jobs.get(&game.game_id).or(game.job.as_ref()).cloned();
        let counts = row_counts(game, live.as_ref());
        self.game = game.clone();
        self.icon.set(cx, &self.id.clone(), false);
        let color = match words.tone {
            ShaderTone::Busy => None,
            ShaderTone::Idle => Some(white(0.35)),
            other => Some(tone(other).color),
        };
        self.fill.set(cx, 5.0, FillProps { value: words.percent, shimmer: words.working, color });
        let windows = game.windows_cache_bytes.filter(|bytes| *bytes != 0.0);
        let tip = windows.map(|bytes| tv("shaders.overview.windowsPart", &[("size", Arg::Text(fmt_bytes(bytes)))]));
        self.cache.set(cx, HintProps { tip, ..HintProps::default() });
        self.status.set(cx, HintProps { tip: Some(words.tip.clone()), wrap: Some(WRAPPED), ..HintProps::default() });
        self.stop.set(cx, stop_props(&words.name));
        self.add.set(cx, add_props(&words.name));
        self.compile.set(cx, compile_props(&words.name, words.can_compile));
        self.chevron.set(cx, chevron_props(&words.name, self.open));
        if let Some(details) = self.details.as_mut() {
            details.update(cx, game, &words.name, live.as_ref(), facts);
        }
        let when =
            game.last_compile_ms.filter(|_| words.tone == ShaderTone::Good).map(|at| fmt_rel_time(at, facts.now));
        let detail = [words.detail.clone()].into_iter().chain(when).filter(|part| !part.is_empty()).collect::<Vec<_>>();
        let bytes = driver_bytes(game);
        let look = RowLook {
            sub: engine_line(game),
            counts: if counts.total > 0.0 {
                format!("{} / {}", num(counts.done), num(counts.total))
            } else {
                t("shaders.games.nothingToCompile")
            },
            percent: if counts.total > 0.0 { format!("{}%", words.percent.floor()) } else { String::new() },
            cache: if bytes > 0.0 { fmt_bytes(bytes) } else { "–".to_string() },
            detail: detail.join(" · "),
            last,
            words,
        };
        if self.drawn.as_ref() == Some(&look) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        self.draw(scene, &look);
        self.drawn = Some(look);
    }

    // Writes the row's words, colours, meter name and buttons from its look.
    fn draw(&mut self, scene: &mut Scene, look: &RowLook) {
        let words_of = &look.words;
        scene.set_content(self.node, Content::Box(rule(false, !look.last, white(0.0))));
        scene.set_style(self.node, Style { padding: ruled(Edges::all(0.0), false, !look.last), ..column(0.0) });
        scene.set_content(self.name, line(&words_of.name, 13.5, 600, white(1.0)));
        scene.set_content(self.sub, line(&look.sub, 12.0, 400, white(0.7)));
        scene.set_style(self.sub, shown(grown(), !look.sub.is_empty()));
        scene.set_content(self.counts, tabular_line(&look.counts, 12.0, white(0.8)));
        scene.set_content(self.percent, Content::Text(tabular_look(&look.percent, 12.0, white(0.8))));
        let value = Value::Number { now: words_of.percent.round(), min: 0.0, max: 100.0, step: 1.0 };
        let named = tv("shaders.row.progress", &[game_arg(&words_of.name)]);
        let counted = !look.percent.is_empty();
        let access = Access { value: counted.then_some(value), ..Access::new(Role::ProgressBar, &named) };
        scene.set_access(self.meter, access);
        scene.set_content(self.cache_text, Content::Text(tabular_look(&look.cache, 13.0, white(0.8))));
        scene.set_content(self.dot, Content::Box(plate(words_of.dot, None, 3.5)));
        if self.pulsing != Some(words_of.pulsing) {
            set_pulse(scene, self.dot, words_of.pulsing);
            self.pulsing = Some(words_of.pulsing);
        }
        let ink = if words_of.tone == ShaderTone::Busy { white(1.0) } else { tone(words_of.tone).text };
        scene.set_content(self.label, line(&words_of.label, 13.0, 500, ink));
        scene.set_content(self.detail, line(&look.detail, 12.0, 400, white(0.7)));
        scene.set_style(self.detail, indented(!look.detail.is_empty()));
        scene.set_content(self.note, line(&words_of.note, 12.0, 400, white(0.7)));
        scene.set_style(self.note, indented(!words_of.note.is_empty()));
        let position = words_of.queued.unwrap_or(0) as f64;
        let queued = tv("shaders.row.inQueueAt", &[("position", Arg::Number(position))]);
        scene.set_content(self.queued, Content::Text(tabular_look(&queued, 12.5, white(0.7))));
        let (working, queued) = (words_of.working, words_of.queued.is_some());
        let shows = [
            working,
            !working && queued,
            !working && !queued && words_of.can_compile,
            !working && (queued || words_of.can_compile),
        ];
        for (slot, on) in self.slots.iter().zip(shows) {
            scene.set_style(*slot, shown(flow(), on));
        }
    }

    // Opens or shuts the row's details, planting them when they open and turning the chevron.
    fn open(&mut self, cx: &mut Cx, open: bool, moving: bool, facts: &Facts) {
        self.open = open;
        if open && self.details.is_none() {
            let wide = self.wide;
            self.details = Details::plant(cx, self.fold.body, &self.id, wide);
            let live = cx.stores.shaders.jobs.get(&self.id).or(self.game.job.as_ref()).cloned();
            let (game, name) = (self.game.clone(), shader_game_name(&self.id));
            if let Some(details) = self.details.as_mut() {
                details.update(cx, &game, &name, live.as_ref(), facts);
            }
        }
        if moving {
            self.fold.go(cx, open);
        } else {
            self.fold.set_now(cx, open);
        }
        let name = shader_game_name(&self.id);
        let props = chevron_props(&name, open);
        let label = props.label.clone();
        self.chevron.set(cx, props);
        let Some(scene) = cx.scene() else {
            return;
        };
        let turn = if open { 180.0 } else { 0.0 };
        if moving && !reduced() {
            scene.animate(self.chevron.node, &[(Property::Rotation, turn)], css(CHEVRON_MS));
        } else {
            scene.set(self.chevron.node, Property::Rotation, turn);
        }
        scene.set_access(self.chevron.node, Access { expanded: Some(open), ..Access::new(Role::Button, &label) });
        if !open && !moving {
            self.drop_details(cx);
        }
    }

    // Removes the details once they are shut.
    fn drop_details(&mut self, cx: &mut Cx) {
        if let Some(details) = self.details.take() {
            details.remove(cx);
        }
    }

    // Handles the row's buttons, fill, tooltips and details, giving back what the row asks the table.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RowAsk> {
        self.icon.event(cx, event);
        self.fill.event(cx, event);
        self.cache.event(cx, event);
        self.status.event(cx, event);
        if self.fold.event(cx, event) == Some(false) {
            self.drop_details(cx);
        }
        let (working, queued, can) = self.drawn.as_ref().map_or((false, false, false), |look| {
            (look.words.working, look.words.queued.is_some(), look.words.can_compile)
        });
        if working && self.stop.event(cx, event).is_some() {
            remove_from_queue(cx, &self.id);
            return None;
        }
        if !working && !queued && can && self.add.event(cx, event).is_some() {
            add_to_queue(cx, &self.id);
            return None;
        }
        if !working && can && self.compile.event(cx, event).is_some() {
            compile_now(cx, &self.id);
            return None;
        }
        if self.chevron.event(cx, event).is_some() {
            return Some(RowAsk::Toggle);
        }
        let id = self.id.clone();
        self.details.as_mut()?.event(cx, event, &id).map(RowAsk::Go)
    }

    // Stops the details folding and removes the row.
    fn remove(mut self, cx: &mut Cx) {
        self.fold.stop(cx);
        self.drop_details(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// Builds a single line in tabular figures that ends in an ellipsis.
fn tabular_line(text: &str, size: f32, color: Color) -> Content {
    let mut look = tabular_look(text, size, color);
    look.trim = Trim::Ellipsis;
    Content::Text(look)
}

// ------------ Details ------------
// Under an open game, on a darker ground: what Peebify knows (its shaders, notes, last or first compile, file scan)
// beside its own two switches, then what Clear does with the button. Only facts with something to say show.

struct Fact {
    node: NodeId,
    label: NodeId,
    value: NodeId,
}

struct LinkLine {
    node: NodeId,
    text: NodeId,
    link: CardLink,
}

struct Details {
    node: NodeId,
    known: NodeId,
    settings: NodeId,
    shaders: (Fact, NodeId),
    notes: Fact,
    lines_box: NodeId,
    lines: Vec<NodeId>,
    over: LinkLine,
    cleaned: LinkLine,
    compile: Fact,
    meta: NodeId,
    ending: NodeId,
    told: NodeId,
    files: (Fact, NodeId),
    enable: SettingCard,
    enable_toggle: Toggle,
    record_wrap: NodeId,
    record: SettingCard,
    record_hint: Hint,
    record_toggle: Toggle,
    traversal_wrap: NodeId,
    traversal: SettingCard,
    traversal_hint: Hint,
    traversal_toggle: Toggle,
    delete_slot: NodeId,
    delete: (Hint, ActionButton),
    clear_text: NodeId,
    clear: (Hint, ActionButton),
    raise: bool,
    cleans: bool,
}

// Plants one fact: its name in a 112 px column and its lines beside it.
fn plant_fact(scene: &mut Scene, parent: NodeId) -> Fact {
    let node = put(scene, parent, Content::Group, Style { align: Align::Start, gap: (16.0, 0.0), ..grown() });
    let label = put(scene, node, plain_text(), cell(112.0));
    let value = put(scene, node, Content::Group, Style { grow: 1.0, ..column_min(6.0) });
    Fact { node, label, value }
}

// Plants a fact's line of words with a link after it.
fn plant_link_line(cx: &mut Cx, parent: NodeId) -> Option<LinkLine> {
    let scene = cx.scene()?;
    let style = Style { wrap: true, align: Align::Center, gap: (12.0, 4.0), ..grown() };
    let node = put(scene, parent, Content::Group, shown(style, false));
    let text = put(scene, node, plain_text(), grown());
    let link = CardLink::plant(cx, node, "");
    Some(LinkLine { node, text, link })
}

// Builds the fact's 12.5 px wrapping words.
fn fact_words(text: &str, color: Color) -> Content {
    let mut look = words(text, 12.5, 400, color);
    (look.wrap, look.line_height, look.tabular) = (Some(100_000.0), LineHeight::Times(1.4), true);
    Content::Text(look)
}

// Builds a section heading inside the details.
fn section_heading(text: &str) -> Content {
    Content::Text(words(text, 12.0, 600, white(0.7)))
}

// Builds the compact red Clear button for the named game.
fn clear_props(name: &str) -> ButtonProps {
    ButtonProps {
        label: t("shaders.row.clear"),
        size: Size::Compact,
        variant: Variant::Danger,
        aria: Some(tv("shaders.row.clearFor", &[game_arg(name)])),
        ..ButtonProps::default()
    }
}

// Builds the compact Delete button for a game's saved recording.
fn delete_props(name: &str) -> ButtonProps {
    let aria = Some(tv("shaders.record.deleteFor", &[game_arg(name)]));
    ButtonProps { label: t("shaders.record.delete"), size: Size::Compact, aria, ..ButtonProps::default() }
}

// Gives the details' padding, further in on a wide table so they line up past the icon.
fn details_padding(wide: bool) -> Edges<f32> {
    ruled(Edges { top: 16.0, right: 16.0, bottom: 16.0, left: if wide { 64.0 } else { 16.0 } }, true, false)
}

impl Details {
    // Plants the details: the facts and the game's switches side by side, then Clear with its description.
    fn plant(cx: &mut Cx, parent: NodeId, game_id: &str, wide: bool) -> Option<Details> {
        let name = shader_game_name(game_id);
        let scene = cx.scene()?;
        let look = BoxLook { fill: Fill::Solid(black(0.16)), ..rule(true, false, white(0.0)) };
        let node = put(scene, parent, Content::Box(look), Style { padding: details_padding(wide), ..column(16.0) });
        scene.set_access(node, Access::new(Role::Region, &tv("shaders.row.detailsRegion", &[game_arg(&name)])));
        let halves =
            put(scene, node, Content::Group, Style { wrap: true, align: Align::Start, gap: (28.0, 20.0), ..grown() });
        let half = Style { grow: 1.0, shrink: 1.0, basis: Dim::Px(320.0), ..column_min(10.0) };
        let left = put(scene, halves, Content::Group, half.clone());
        let known = put(scene, left, plain_text(), flow());
        let facts = put(scene, left, Content::Group, column_min(12.0));
        let shaders = plant_fact(scene, facts);
        let shaders_text = put(scene, shaders.value, plain_text(), grown());
        let notes = plant_fact(scene, facts);
        let lines_box = put(scene, notes.value, Content::Group, column_min(6.0));
        let over = plant_link_line(cx, notes.value)?;
        let cleaned = plant_link_line(cx, notes.value)?;
        let scene = cx.scene()?;
        let compile = plant_fact(scene, facts);
        let meta = put(scene, compile.value, plain_text(), grown());
        let ending = put(scene, compile.value, plain_text(), grown());
        let told = put(scene, compile.value, plain_text(), grown());
        let files = plant_fact(scene, facts);
        let files_text = put(scene, files.value, plain_text(), grown());
        let right = put(scene, halves, Content::Group, half);
        let settings = put(scene, right, plain_text(), flow());
        let group = GroupBox::plant(cx, right, BoxProps { compact: true });
        let enable_wrap =
            cx.scene().map(|scene| put(scene, group.node, Content::Box(rule_top(false)), wrap_style(false, true)))?;
        let mut enable = SettingCard::plant(cx, enable_wrap, CardProps { compact: true, ..CardProps::default() });
        let enable_toggle = Toggle::plant(cx, enable.control, ToggleProps { compact: true, ..ToggleProps::default() });
        let record_wrap =
            cx.scene().map(|scene| put(scene, group.node, Content::Box(rule_top(true)), wrap_style(true, false)))?;
        let record = SettingCard::plant(cx, record_wrap, CardProps { compact: true, ..CardProps::default() });
        let tip = HintProps { tip: None, placement: Placement::Left, wrap: Some(WRAPPED) };
        let mut record_hint = Hint::plant(cx, record.control, tip);
        let record_toggle =
            Toggle::plant(cx, record_hint.node, ToggleProps { compact: true, ..ToggleProps::default() });
        record_hint.focus_with(record_toggle.node);
        let scene = cx.scene()?;
        let delete_slot =
            put(scene, record.detail, Content::Group, shown(Style { margin: above(8.0), ..flow() }, false));
        let tip = HintProps { tip: Some(t("shaders.record.deleteTip")), ..HintProps::default() };
        let mut delete_hint = Hint::plant(cx, delete_slot, tip);
        let delete_button = ActionButton::plant(cx, delete_hint.node, delete_props(&name));
        delete_hint.focus_with(delete_button.node);
        let traversal_wrap =
            cx.scene().map(|scene| put(scene, group.node, Content::Box(rule_top(true)), wrap_style(true, false)))?;
        let traversal = SettingCard::plant(cx, traversal_wrap, CardProps { compact: true, ..CardProps::default() });
        let tip = HintProps { tip: None, placement: Placement::Left, wrap: Some(WRAPPED) };
        let mut traversal_hint = Hint::plant(cx, traversal.control, tip);
        let traversal_toggle =
            Toggle::plant(cx, traversal_hint.node, ToggleProps { compact: true, ..ToggleProps::default() });
        traversal_hint.focus_with(traversal_toggle.node);
        let scene = cx.scene()?;
        let padding = ruled(Edges { top: 14.0, ..Edges::all(0.0) }, true, false);
        let bottom = Style { wrap: true, align: Align::Center, gap: (14.0, 10.0), padding, ..grown() };
        let bottom = put(scene, node, Content::Box(rule(true, false, white(0.0))), bottom);
        let clear_text =
            put(scene, bottom, plain_text(), Style { grow: 1.0, shrink: 1.0, basis: Dim::Px(320.0), ..grown() });
        let tip = HintProps { tip: Some(t("shaders.row.clearTip")), placement: Placement::Left, wrap: None };
        let mut clear_hint = Hint::plant(cx, bottom, tip);
        let clear_button = ActionButton::plant(cx, clear_hint.node, clear_props(&name));
        clear_hint.focus_with(clear_button.node);
        enable.set(cx, CardProps { compact: true, ..CardProps::default() });
        Some(Details {
            node,
            known,
            settings,
            shaders: (shaders, shaders_text),
            notes,
            lines_box,
            lines: Vec::new(),
            over,
            cleaned,
            compile,
            meta,
            ending,
            told,
            files: (files, files_text),
            enable,
            enable_toggle,
            record_wrap,
            record,
            record_hint,
            record_toggle,
            traversal_wrap,
            traversal,
            traversal_hint,
            traversal_toggle,
            delete_slot,
            delete: (delete_hint, delete_button),
            clear_text,
            clear: (clear_hint, clear_button),
            raise: false,
            cleans: false,
        })
    }

    // Moves the details further in on a wide table.
    fn lay(&self, scene: &mut Scene, wide: bool) {
        scene.set_style(self.node, Style { padding: details_padding(wide), ..column(16.0) });
    }

    // Redraws every fact, the game's switches and Clear from the game's status.
    fn update(&mut self, cx: &mut Cx, game: &ShaderGameStatus, name: &str, job: Option<&ShaderJob>, facts: &Facts) {
        let named = [game_arg(name)];
        let enable_title = tv("shaders.row.enableTitle", &named);
        let enable = CardProps {
            title: enable_title.clone(),
            description: Some(t("shaders.row.enableDescription")),
            compact: true,
            ..CardProps::default()
        };
        self.enable.set(cx, enable);
        let props = ToggleProps { checked: game.enabled, disabled: false, aria: Some(enable_title), compact: true };
        self.enable_toggle.set(cx, props);
        let size = (game.recording_bytes > 0.0)
            .then(|| tv("shaders.games.onDisk", &[("size", Arg::Text(fmt_bytes(game.recording_bytes)))]));
        let said = [Some(record_line(game, name, facts.limit_mb)), size].into_iter().flatten().collect::<Vec<_>>();
        let record = CardProps {
            title: t("shaders.row.recordingTitle"),
            description: Some(said.join(" ")),
            compact: true,
            ..CardProps::default()
        };
        self.record.set(cx, record);
        let block = record_block_key(game).map(|key| tv(&key, &named));
        self.record_hint.set(cx, HintProps { tip: block, placement: Placement::Left, wrap: Some(WRAPPED) });
        let props = ToggleProps {
            checked: game.record_enabled,
            disabled: game.record_block.is_some(),
            aria: Some(tv("shaders.record.tip", &named)),
            compact: true,
        };
        self.record_toggle.set(cx, props);
        let traversal = CardProps {
            title: t("shaders.traversal.title"),
            description: Some(traversal_line(game, name)),
            compact: true,
            ..CardProps::default()
        };
        self.traversal.set(cx, traversal);
        let block = traversal_block_key(game).map(|key| tv(key, &named));
        self.traversal_hint.set(cx, HintProps { tip: block, placement: Placement::Left, wrap: Some(WRAPPED) });
        let props = ToggleProps {
            checked: game.traversal_enabled,
            disabled: game.traversal_block.is_some(),
            aria: Some(tv("shaders.traversal.tip", &named)),
            compact: true,
        };
        self.traversal_toggle.set(cx, props);
        self.delete.1.set(cx, delete_props(name));
        self.clear.1.set(cx, clear_props(name));
        self.raise = facts.raise;
        let over = game.cache_verdict == Some(ShaderCacheVerdict::OverLimit);
        let gone = matches!(game.cache_verdict, Some(ShaderCacheVerdict::Gone | ShaderCacheVerdict::PartGone));
        self.cleans = facts.clears && gone;
        self.over.link.set(cx, &t("shaders.queue.raiseLimit"));
        self.cleaned.link.set(cx, &t("shaders.cleanup.keep"));
        let notes = game_notes(game, name, facts.sharing, job);
        let ending = last_ending(&facts.finished, &game.game_id);
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_content(self.known, section_heading(&t("shaders.details.known")));
        scene.set_content(self.settings, section_heading(&t("shaders.details.settings")));
        let fact_style = Style { align: Align::Start, gap: (16.0, 0.0), ..grown() };
        let labels = [
            (&self.shaders.0, "shaders.details.shaders"),
            (&self.notes, "shaders.details.notes"),
            (&self.files.0, "shaders.details.files"),
        ];
        for (fact, key) in labels {
            scene.set_content(fact.label, fact_words(&t(key), white(0.7)));
        }
        let last = game.last_compile.as_ref();
        let title = if last.is_some() { "shaders.compile.lastTitle" } else { "shaders.compile.firstTitle" };
        scene.set_content(self.compile.label, fact_words(&t(title), white(0.7)));
        let sources = sources_text(game);
        scene.set_style(self.shaders.0.node, shown(fact_style.clone(), sources.is_some()));
        if let Some((text, bold)) = sources {
            let Content::Text(mut look) = fact_words(&text, white(0.8)) else {
                return;
            };
            look.runs = vec![Run { range: 0..bold, weight: Some(500), color: Some(white(1.0)), ..Run::default() }];
            scene.set_content(self.shaders.1, Content::Text(look));
        }
        fit_lines(scene, self.lines_box, &mut self.lines, notes.len());
        for (node, note) in self.lines.iter().zip(&notes) {
            scene.set_content(*node, fact_words(note, white(0.8)));
        }
        let over_text =
            if game.why == Some(ShaderWhy::TooBig) { String::new() } else { t("shaders.games.overLimitNote") };
        scene.set_content(self.over.text, fact_words(&over_text, white(0.8)));
        scene.set_style(self.over.text, shown(grown(), !over_text.is_empty()));
        let line_style = Style { wrap: true, align: Align::Center, gap: (12.0, 4.0), ..grown() };
        scene.set_style(self.over.node, shown(line_style.clone(), over && (facts.raise || !over_text.is_empty())));
        let link = Style { align_self: Some(Align::Center), shrink: 0.0, ..flow() };
        scene.set_style(self.over.link.node, shown(link.clone(), facts.raise));
        scene.set_content(self.cleaned.text, fact_words(&t("shaders.games.cleanedNote"), white(0.8)));
        scene.set_style(self.cleaned.node, shown(line_style, self.cleans));
        let noted = !notes.is_empty() || over || self.cleans;
        scene.set_style(self.notes.node, shown(fact_style.clone(), noted));
        scene.set_style(self.compile.node, shown(fact_style.clone(), game.supported));
        let meta = last.map(|last| compile_meta(last, facts.now)).unwrap_or_default();
        scene.set_content(self.meta, fact_words(&meta, white(1.0)));
        scene.set_style(self.meta, shown(grown(), !meta.is_empty()));
        let ending = ending.unwrap_or_default();
        scene.set_content(self.ending, fact_words(&ending, AMBER_200));
        scene.set_style(self.ending, shown(grown(), !ending.is_empty()));
        let told = compile_lines(game, facts.idle).join(" ");
        scene.set_content(self.told, fact_words(&told, white(0.8)));
        scene.set_style(self.told, shown(grown(), !told.is_empty()));
        scene.set_style(self.files.0.node, shown(fact_style, scans_files(game)));
        scene.set_content(self.files.1, fact_words(&files_line(game), white(0.8)));
        scene.set_style(self.record_wrap, wrap_style(true, shows_recording_card(game)));
        scene.set_style(self.traversal_wrap, wrap_style(true, shows_traversal_card(game)));
        scene.set_style(self.delete_slot, shown(Style { margin: above(8.0), ..flow() }, offers_delete(game)));
        let mut clear = words(&t("shaders.row.clearDescription"), 12.0, 400, white(0.7));
        (clear.wrap, clear.line_height) = (Some(100_000.0), super::LEADING_SNUG);
        scene.set_content(self.clear_text, Content::Text(clear));
    }

    // Handles the switches, Delete, Clear and the notes' links, giving back where the page should go.
    fn event(&mut self, cx: &mut Cx, event: &Event, game_id: &str) -> Option<Go> {
        self.record_hint.event(cx, event);
        self.traversal_hint.event(cx, event);
        self.delete.0.event(cx, event);
        self.clear.0.event(cx, event);
        if let Some(on) = self.enable_toggle.event(cx, event) {
            set_enabled(cx, game_id, on);
        } else if let Some(on) = self.record_toggle.event(cx, event) {
            set_record(cx, game_id, on);
        } else if let Some(on) = self.traversal_toggle.event(cx, event) {
            set_traversal(cx, game_id, on);
        } else if self.delete.1.event(cx, event).is_some() {
            delete_recording(cx, game_id);
        } else if self.clear.1.event(cx, event).is_some() {
            clear(cx, game_id);
        } else if self.cleans && self.cleaned.link.event(cx, event).is_some() {
            keep_cleanup(cx);
        } else if self.raise && self.over.link.event(cx, event).is_some() {
            return Some(Go::to(OptionsGroup::Cache));
        }
        None
    }

    // Takes the details off the screen, hiding any tooltip they show.
    fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// Adds or removes plain lines until there are exactly as many as asked.
fn fit_lines(scene: &mut Scene, parent: NodeId, lines: &mut Vec<NodeId>, count: usize) {
    while lines.len() > count {
        if let Some(gone) = lines.pop() {
            scene.remove(gone);
        }
    }
    while lines.len() < count {
        lines.push(put(scene, parent, plain_text(), grown()));
    }
    scene.set_style(parent, shown(column_min(6.0), count > 0));
}

// ------------ Shader Queue ------------
// The top of the Overview's left column: what compiles now (or what to do while nothing does), any cache warning, and
// the games up next (drag, Alt+arrows or Move to top to reorder, Ctrl or Shift-click to pick several).

const DRAG_RELEASE_MS: u64 = 300;

// Builds the game name argument for a game's translated text.
fn named(game_id: &str) -> [(&'static str, Arg); 1] {
    [game_arg(&shader_game_name(game_id))]
}

// Builds the count argument for translated text.
fn count(n: usize) -> [(&'static str, Arg); 1] {
    [("count", Arg::Number(n as f64))]
}

// ------------ Wording ------------
// Why an item waits, the summary of the waiting games, the idle line and the cache warning's words.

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

// Gives a waiting game's note: how many pipelines it has and why it waits.
pub fn wait_note(item: &ShaderQueueItem, game: Option<&ShaderGameStatus>) -> String {
    if item.kind == ShaderJobKind::Scan {
        return t(if item.then_compile { "shaders.queue.waitCheck" } else { "shaders.queue.waitScan" });
    }
    let pending = game.map_or(0.0, |game| game.pending);
    let work = (pending > 0.0).then(|| tv("shaders.queue.pipelines", &counted(pending)));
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

// Sums up the waiting games: how many, how long together, plans still to make and a queue not started.
pub fn up_next_summary(
    waiting: &[ShaderQueueItem],
    games: &[ShaderGameStatus],
    running: bool,
    started: bool,
) -> String {
    let game = |id: &str| games.iter().find(|game| game.game_id == id);
    let secs: f64 = waiting.iter().map(|item| estimate_of(item, game(&item.game_id))).sum();
    [
        Some(tv("shaders.queue.games", &count(waiting.len()))),
        (secs > 0.0).then(|| tv("shaders.queue.total", &[("time", Arg::Text(fmt_secs(secs)))])),
        unplanned_in_queue(waiting).then(|| t("shaders.queue.plusPlans")),
        (!running && !started).then(|| t("shaders.queue.notStarted")),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ")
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

// Words the line above Up next's footer: the one ready game by name, or how many are ready.
pub fn ready_words(ready: &[&ShaderGameStatus]) -> String {
    match ready {
        [one] => tv("shaders.queue.readyOne", &named(&one.game_id)),
        _ => tv("shaders.overview.idleReady", &count(ready.len())),
    }
}

// ------------ Idle ------------
// Nothing compiling: why (waiting to start, what the next game waits for, games ready, or all done), and the buttons
// that apply: Pause or Resume while started or paused, then Compile queue or Add all ready.

struct IdleCard {
    pane: NodeId,
    title: NodeId,
    text: NodeId,
    slots: [NodeId; 3],
    pause: ActionButton,
    start: ActionButton,
    add: ActionButton,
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

// Builds the Pause button, or Resume while the queue is paused, in the given size.
fn pause_props(paused: bool, size: Size) -> ButtonProps {
    let (key, shape) = if paused { ("shaders.queue.resume", PLAY) } else { ("shaders.queue.pause", PAUSE) };
    let icon = glyph(shape, if size == Size::Sm { 14.0 } else { 13.0 });
    ButtonProps { label: t(key), size, icon, ..ButtonProps::default() }
}

// Gives the style of the Now and idle cards' panes.
fn now_style(gap: f32) -> Style {
    let padding = framed(Edges { top: 20.0, right: 24.0, bottom: 20.0, left: 24.0 });
    Style { padding, ..column(gap) }
}

impl IdleCard {
    // Plants the idle card with its tile, title, line and three hidden button slots.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<IdleCard> {
        let on = master(&cx.stores.settings.values);
        let scene = cx.scene()?;
        let pane = held_pane(scene, parent, &t("shaders.overview.now"), on);
        let style =
            Style { direction: Direction::Row, wrap: true, align: Align::Center, gap: (16.0, 16.0), ..now_style(0.0) };
        scene.set_style(pane, style);
        icon_tile(scene, pane, (44.0, 10.0, white(0.06)), Icon { shape: ZAP, size: 18.0, spin: false });
        let words_box = Style { grow: 1.0, shrink: 1.0, basis: Dim::Px(280.0), ..column_min(2.0) };
        let words_box = put(scene, pane, Content::Group, words_box);
        let title = put(scene, words_box, plain_text(), flow());
        let text = put(scene, words_box, plain_text(), grown());
        let buttons = Style { wrap: true, align: Align::Center, gap: (8.0, 8.0), ..flow() };
        let buttons = put(scene, pane, Content::Group, buttons);
        let slots = [(); 3].map(|()| put(scene, buttons, Content::Group, shown(flow(), false)));
        let pause = ActionButton::plant(cx, slots[0], pause_props(false, Size::Sm));
        let start = ActionButton::plant(cx, slots[1], start_props(0));
        let add = ActionButton::plant(cx, slots[2], queue_add_props(0));
        Some(IdleCard { pane, title, text, slots, pause, start, add, shows: [false; 3] })
    }

    // Updates the idle card's title and line and shows only the buttons that apply.
    fn update(&mut self, cx: &mut Cx, addable: usize, next: Option<&ShaderQueueItem>) {
        let queue = cx.stores.shaders.queue.clone();
        let starts = waits_to_start(&queue);
        self.shows = [queue.started || queue.paused, starts, !starts && addable > 0 && next.is_none()];
        self.pause.set(cx, pause_props(queue.paused, Size::Sm));
        self.start.set(cx, start_props(waiting_compile_count(&queue)));
        self.add.set(cx, queue_add_props(addable));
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

    // Pauses or resumes, starts the queue or adds ready games when a shown button is pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let [pause, start, add] = self.shows;
        if pause && self.pause.event(cx, event).is_some() {
            let paused = cx.stores.shaders.queue.paused;
            pause_queue(cx, !paused);
        } else if start && self.start.event(cx, event).is_some() {
            start_queue(cx);
        } else if add && self.add.event(cx, event).is_some() {
            add_ready(cx);
        } else {
            return false;
        }
        true
    }
}

// ------------ Now ------------
// The running compile: its icon, stage, name and counts with any memory limit, the big percent and time left, Pause or
// Resume and the X that stops and removes it, the 6 px bar and the speed graph.

struct NowCard {
    pane: NodeId,
    game_id: String,
    icon: GameIcon,
    dot: NodeId,
    stage: NodeId,
    name: NodeId,
    text: NodeId,
    threads: Hint,
    threads_text: NodeId,
    percent: NodeId,
    left: NodeId,
    pause: ActionButton,
    stop: IconButton,
    bar: NodeId,
    fill: LiveFill,
    graph: Option<RateGraph>,
    held: Option<bool>,
}

// Builds the X that stops the running game and takes it off the queue.
fn now_stop_props(game_id: &str) -> IconButtonProps {
    IconButtonProps {
        label: tv("shaders.queue.removeFor", &named(game_id)),
        tip: Some(t("shaders.queue.stopRemove")),
        placement: Placement::Left,
        icon: glyph(X, 16.0),
        look: icon_look(),
        ..IconButtonProps::default()
    }
}

impl NowCard {
    // Plants the Now card with its top line, numbers, buttons, bar and speed graph.
    fn plant(cx: &mut Cx, parent: NodeId, game_id: &str) -> Option<NowCard> {
        let on = master(&cx.stores.settings.values);
        let scene = cx.scene()?;
        let pane = held_pane(scene, parent, &t("shaders.overview.now"), on);
        scene.set_style(pane, now_style(16.0));
        let top =
            put(scene, pane, Content::Group, Style { wrap: true, align: Align::Center, gap: (16.0, 12.0), ..grown() });
        let icon = GameIcon::plant(cx, top, game_id, 44.0, false);
        let scene = cx.scene()?;
        let info =
            Style { grow: 1.0, shrink: 1.0, basis: Dim::Px(280.0), min: (Dim::Px(220.0), Dim::Auto), ..column(0.0) };
        let info = put(scene, top, Content::Group, info);
        let stage_row = put(scene, info, Content::Group, row_min(8.0));
        let dot = status_dot(scene, stage_row, ACCENT_A);
        let stage = put(scene, stage_row, plain_text(), Style { grow: 1.0, ..grown() });
        let name = put(scene, info, plain_text(), Style { margin: above(3.0), ..grown() });
        let line_box = Style { wrap: true, align: Align::Baseline, margin: above(2.0), ..grown() };
        let line_box = put(scene, info, Content::Group, line_box);
        let text = put(scene, line_box, plain_text(), Style { shrink: 1.0, ..grown() });
        let threads = Hint::plant(cx, line_box, HintProps { wrap: Some(WRAPPED), ..HintProps::default() });
        let scene = cx.scene()?;
        scene.set_style(threads.node, shown(flow(), false));
        let threads_text = put(scene, threads.node, plain_text(), flow());
        let numbers = Style { direction: Direction::Column, align: Align::End, gap: (0.0, 4.0), shrink: 0.0, ..flow() };
        let numbers = put(scene, top, Content::Group, numbers);
        let percent = put(scene, numbers, plain_text(), flow());
        let left = put(scene, numbers, plain_text(), flow());
        let buttons = put(scene, top, Content::Group, Style { shrink: 0.0, ..row(8.0) });
        let pause = ActionButton::plant(cx, buttons, pause_props(false, Size::Compact));
        let stop = IconButton::plant(cx, buttons, now_stop_props(game_id));
        let scene = cx.scene()?;
        let bar = track(scene, pane, 6.0);
        let fill = LiveFill::plant(cx, bar, 6.0, FillProps::default());
        let graph = RateGraph::plant(cx, pane);
        Some(NowCard {
            pane,
            game_id: game_id.to_string(),
            icon,
            dot,
            stage,
            name,
            text,
            threads,
            threads_text,
            percent,
            left,
            pause,
            stop,
            bar,
            fill,
            graph,
            held: None,
        })
    }

    // Redraws the Now card from the job's progress and its speed samples.
    fn update(&mut self, cx: &mut Cx, item: &ShaderQueueItem, game: Option<&ShaderGameStatus>, paused: bool) {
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
        self.game_id.clone_from(&item.game_id);
        self.icon.set(cx, &item.game_id, false);
        self.pause.set(cx, pause_props(paused, Size::Compact));
        self.stop.set(cx, now_stop_props(&item.game_id));
        let tip = Some(progress.threads_tip.clone()).filter(|tip| !tip.is_empty());
        self.threads.set(cx, HintProps { tip, wrap: Some(WRAPPED), ..HintProps::default() });
        self.fill.set(cx, 6.0, FillProps { value: progress.percent, shimmer: !progress.held, color: None });
        if let Some(graph) = self.graph.as_mut() {
            graph.set(cx, &rates, &tv("shaders.overview.rateChartFor", &[game_arg(&name)]));
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let ink = if progress.held { AMBER_300 } else { ACCENT_A };
        scene.set_content(self.dot, Content::Box(plate(ink, None, 3.5)));
        scene.set_content(self.stage, line(&progress.stage, 11.5, 500, ink));
        scene.set_content(self.name, line(&name, 15.0, 600, white(1.0)));
        scene.set_content(self.text, Content::Text(tabular_look(&progress.text, 12.5, white(0.7))));
        let threads = format!("\u{a0}· {}", progress.threads);
        scene.set_content(self.threads_text, Content::Text(tabular_look(&threads, 12.5, white(0.45))));
        scene.set_style(self.threads.node, shown(flow(), !progress.threads.is_empty()));
        let shown_percent = if progress.counted { fmt_percent(progress.percent) } else { "–".to_string() };
        scene.set_content(self.percent, headline(&shown_percent));
        let left_words = tv("shaders.queue.left", &[("time", Arg::Text(left.clone()))]);
        scene.set_content(self.left, Content::Text(tabular_look(&left_words, 11.5, white(0.7))));
        scene.set_style(self.left, shown(flow(), !left.is_empty()));
        let value = match progress.counted {
            true => Value::Number { now: progress.percent.round(), min: 0.0, max: 100.0, step: 1.0 },
            false => Value::Text(progress.stage.clone()),
        };
        let bar_name = tv("shaders.row.progress", &[game_arg(&name)]);
        scene.set_access(self.bar, Access { value: Some(value), ..Access::new(Role::ProgressBar, &bar_name) });
        if self.held != Some(progress.held) {
            set_pulse(scene, self.dot, !progress.held);
            self.held = Some(progress.held);
        }
    }

    // Pauses or resumes the queue, or stops the running game, telling whether the card took the event.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let took = self.icon.event(cx, event) | self.threads.event(cx, event) | self.fill.event(cx, event);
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

enum Head {
    Running(NowCard),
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
// Alt+arrows), its number, icon, name and the two lines of why it waits, its estimate, Move to top and Remove.

struct WaitingRow {
    id: String,
    node: NodeId,
    grip: Hint,
    number: NodeId,
    icon: GameIcon,
    name: NodeId,
    note_hint: Hint,
    note: NodeId,
    estimate: NodeId,
    top: IconButton,
    remove: IconButton,
    laid: Option<Rect>,
    drawn: Option<(String, String, usize, bool)>,
}

// Gives the input that lets a row be grabbed and dragged.
fn grab() -> Input {
    Input { hit: Hit::Box, cursor: Cursor::Grab, drag: true, ..Input::default() }
}

// Builds the button that moves a waiting game to the front, off for the first one.
fn top_props(game_id: &str, first: bool) -> IconButtonProps {
    IconButtonProps {
        label: tv("shaders.queue.topFor", &named(game_id)),
        tip: Some(t("shaders.queue.top")),
        icon: glyph(ARROW_UP_TO_LINE, 15.0),
        look: icon_look(),
        disabled: first,
        ..IconButtonProps::default()
    }
}

// Builds the X that takes a waiting game off the queue.
fn remove_props(game_id: &str) -> IconButtonProps {
    IconButtonProps {
        label: tv("shaders.queue.removeFor", &named(game_id)),
        tip: Some(t("shaders.queue.remove")),
        placement: Placement::Left,
        icon: glyph(X, 15.0),
        look: icon_look(),
        ..IconButtonProps::default()
    }
}

// Gives a waiting row's style, with room for its bottom hairline.
fn waiting_style() -> Style {
    let padding = ruled(Edges { top: 10.0, right: 14.0, bottom: 10.0, left: 12.0 }, false, true);
    Style { wrap: true, align: Align::Center, gap: (14.0, 8.0), padding, min: (Dim::Px(0.0), Dim::Px(58.0)), ..flow() }
}

impl WaitingRow {
    // Plants a waiting row with its grip, number, icon, name and note, estimate and two buttons.
    fn plant(cx: &mut Cx, parent: NodeId, id: &str) -> Option<WaitingRow> {
        let scene = cx.scene()?;
        let node = put(scene, parent, Content::Box(rule(false, true, white(0.0))), waiting_style());
        scene.set_input(node, grab());
        scene.watch_size(node, true);
        let grip_tip = HintProps { tip: Some(t("shaders.queue.drag")), placement: Placement::Right, wrap: None };
        let grip = Hint::plant(cx, node, grip_tip);
        let scene = cx.scene()?;
        let side = (Dim::Px(16.0), Dim::Px(28.0));
        let grip_style = Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() };
        scene.set_style(grip.node, grip_style);
        scene.set_input(grip.node, Input { focus: Focus::Stop, ..grab() });
        plant_icon(scene, grip.node, Icon { shape: GRIP_VERTICAL, size: 16.0, spin: false }, white(0.35));
        let badge = Style {
            size: (Dim::Px(22.0), Dim::Px(22.0)),
            align: Align::Center,
            justify: Align::Center,
            shrink: 0.0,
            ..flow()
        };
        let badge = put(scene, node, Content::Box(plate(white(0.08), None, 6.0)), badge);
        let number = put(scene, badge, plain_text(), flow());
        let icon = GameIcon::plant(cx, node, id, 32.0, false);
        let scene = cx.scene()?;
        let words_box = Style { grow: 1.0, shrink: 1.0, basis: Dim::Px(200.0), ..column_min(0.0) };
        let words_box = put(scene, node, Content::Group, words_box);
        let name = put(scene, words_box, plain_text(), grown());
        let note_hint = Hint::plant(cx, words_box, HintProps { wrap: Some(WRAPPED), ..HintProps::default() });
        let scene = cx.scene()?;
        scene.set_input(note_hint.node, grab());
        scene.set_style(note_hint.node, grown());
        let note = put(scene, note_hint.node, plain_text(), Style { grow: 1.0, ..grown() });
        let estimate = put(scene, node, Content::Group, Style { justify: Align::End, ..cell(64.0) });
        let estimate = put(scene, estimate, plain_text(), flow());
        let buttons = put(scene, node, Content::Group, Style { shrink: 0.0, ..row(2.0) });
        let top = IconButton::plant(cx, buttons, top_props(id, true));
        let remove = IconButton::plant(cx, buttons, remove_props(id));
        let id = id.to_string();
        Some(WaitingRow {
            id,
            node,
            grip,
            number,
            icon,
            name,
            note_hint,
            note,
            estimate,
            top,
            remove,
            laid: None,
            drawn: None,
        })
    }

    // Redraws a waiting row's words, number and lit look only when something changed.
    fn update(
        &mut self,
        cx: &mut Cx,
        item: &ShaderQueueItem,
        game: Option<&ShaderGameStatus>,
        (number, first): (usize, bool),
        lit_on: bool,
    ) {
        let estimate = fmt_secs(estimate_of(item, game));
        let note = wait_note(item, game);
        self.icon.set(cx, &item.game_id, false);
        self.top.set(cx, top_props(&item.game_id, first));
        self.remove.set(cx, remove_props(&item.game_id));
        self.note_hint.set(cx, HintProps { tip: Some(note.clone()), wrap: Some(WRAPPED), ..HintProps::default() });
        let name = shader_game_name(&item.game_id);
        let drawn = (name.clone(), format!("{estimate}\n{note}"), number, lit_on);
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let base = if lit_on { 0.08 } else { 0.0 };
        let rest = rule(false, true, white(base));
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, rule(false, true, white(base + 0.035 * (1.0 - base))), None));
        let mut badge = words(&number.to_string(), 11.5, 600, white(0.8));
        badge.tabular = true;
        scene.set_content(self.number, Content::Text(badge));
        scene.set_content(self.name, line(&name, 13.5, 600, white(1.0)));
        let mut look = words(&note, 12.0, 400, white(0.7));
        (look.wrap, look.line_height, look.trim) = (Some(100_000.0), super::LEADING_SNUG, Trim::Lines(2));
        scene.set_content(self.note, Content::Text(look));
        let shown_estimate = if estimate.is_empty() { "–" } else { estimate.as_str() };
        scene.set_content(self.estimate, Content::Text(tabular_look(shown_estimate, 13.0, white(0.8))));
        let access = Access { selected: Some(lit_on), ..Access::new(Role::ListItem, &name) };
        scene.set_access(self.node, access);
        scene.set_access(self.grip.node, Access::new(Role::Button, &tv("shaders.queue.dragFor", &[game_arg(&name)])));
        self.drawn = Some(drawn);
    }

    // Tells whether a node is the row, its grip or its note.
    fn owns(&self, node: NodeId) -> bool {
        node == self.node || node == self.grip.node || node == self.note_hint.node
    }

    // Tells whether a focused node belongs to the row, its buttons included.
    fn holds_focus(&self, node: NodeId) -> bool {
        self.owns(node) || node == self.top.node || node == self.remove.node
    }
}

// ------------ Up Next ------------
// The pane with its title, the summary of the waiting games, Remove selected and Clear, the hint about dragging and
// picking, the rows, and a footer to add the games that are ready.

struct UpNext {
    pane: NodeId,
    head: PaneHead,
    remove_selected: CardLink,
    clear: (Hint, CardLink),
    hint: NodeId,
    list: NodeId,
    rows: Vec<WaitingRow>,
    footer: NodeId,
    ready: NodeId,
    add: ActionButton,
}

// Gives Up next's footer style, shown while games are ready to add.
fn footer_style(on: bool) -> Style {
    let padding = Edges { top: 11.0, right: 14.0, bottom: 11.0, left: 14.0 };
    shown(Style { wrap: true, align: Align::Center, gap: (12.0, 8.0), padding, ..grown() }, on)
}

impl UpNext {
    // Plants Up next with its head, hint line, list and footer.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<UpNext> {
        let on = master(&cx.stores.settings.values);
        let scene = cx.scene()?;
        let pane = held_pane(scene, parent, &t("shaders.overview.upNext"), on);
        scene.set_clip(pane, Clip::Rounded(Corners::all(RADIUS_UI)));
        let top = Edges { top: 16.0, right: 20.0, bottom: 12.0, left: 20.0 };
        let top = put(scene, pane, Content::Group, Style { padding: top, ..column_min(4.0) });
        let (row_node, head) = plant_head(scene, top, Edges::all(0.0));
        let remove_selected = CardLink::plant(cx, row_node, "");
        let tip = HintProps { tip: Some(t("shaders.queue.clearTip")), placement: Placement::Left, wrap: None };
        let mut hint = Hint::plant(cx, row_node, tip);
        let link = CardLink::plant(cx, hint.node, &t("shaders.queue.clear"));
        hint.focus_with(link.node);
        let scene = cx.scene()?;
        let hint_line = put(scene, top, plain_text(), shown(grown(), false));
        let list = put(scene, pane, Content::Box(rule(true, false, white(0.0))), list_style(true));
        scene.set_access(list, Access::new(Role::List, &t("shaders.overview.upNext")));
        let footer = put(scene, pane, Content::Box(plate(black(0.12), None, 0.0)), footer_style(false));
        let tile = Style {
            size: (Dim::Px(32.0), Dim::Px(32.0)),
            align: Align::Center,
            justify: Align::Center,
            shrink: 0.0,
            ..flow()
        };
        let tile = put(scene, footer, Content::Box(plate(white(0.0), Some((white(0.25), true)), 9.0)), tile);
        plant_icon(scene, tile, Icon { shape: PLUS, size: 14.0, spin: false }, white(0.55));
        let ready = put(scene, footer, plain_text(), Style { grow: 1.0, shrink: 1.0, ..grown() });
        let add_props =
            ButtonProps { label: t("shaders.row.addToQueue"), size: Size::Compact, ..ButtonProps::default() };
        let add = ActionButton::plant(cx, footer, add_props);
        Some(UpNext {
            pane,
            head,
            remove_selected,
            clear: (hint, link),
            hint: hint_line,
            list,
            rows: Vec::new(),
            footer,
            ready,
            add,
        })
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

// ------------ The Section ------------
// The card for now, the cache warning (planted once and shown while there is one) and Up next while games wait, or
// while one compiles and others are ready to add.

struct Warning {
    node: NodeId,
    text: NodeId,
    link: CardLink,
}

struct QueueSection {
    head_wrap: NodeId,
    head: Option<Head>,
    warning: Option<Warning>,
    next_wrap: NodeId,
    next: Option<UpNext>,
    picking: Picking,
    selection: Selection,
}

// Gives the cache warning banner's style, left out of layout when there is no warning.
fn warning_style(on: bool) -> Style {
    let padding = framed(Edges { top: 12.0, right: 16.0, bottom: 12.0, left: 16.0 });
    shown(Style { align: Align::Start, justify: Align::Between, gap: (16.0, 0.0), padding, ..grown() }, on)
}

impl QueueSection {
    // Plants the head slot, the hidden cache warning banner and the slot for Up next.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<QueueSection> {
        let scene = cx.scene()?;
        let head_wrap = rise(scene, parent, 0);
        let rim = Some((Color { a: 0.25, ..AMBER_400 }, false));
        let look = plate(Color { a: 0.06, ..AMBER_400 }, rim, RADIUS_UI);
        let banner = put(scene, parent, Content::Box(look), warning_style(false));
        let (_, text) = warning_line(scene, banner, 15.0, AMBER_200);
        let next_wrap = rise(scene, parent, 1);
        scene.set_style(next_wrap, shown(Style { direction: Direction::Column, ..grown() }, false));
        let link = CardLink::plant(cx, banner, &t("shaders.queue.raiseLimit"));
        Some(QueueSection {
            head_wrap,
            head: None,
            warning: Some(Warning { node: banner, text, link }),
            next_wrap,
            next: None,
            picking: Picking::default(),
            selection: Selection::default(),
        })
    }

    // Lists the panes the section shows, the ones that dim while pre-compiling is off.
    fn panes(&self) -> Vec<NodeId> {
        self.head.iter().map(Head::pane).chain(self.next.iter().map(|next| next.pane)).collect()
    }

    // Gives the waiting list to show, the one a drag began with while a row is held.
    fn waiting(&self, queue: &ShaderQueueState) -> Vec<ShaderQueueItem> {
        self.picking.held.clone().unwrap_or_else(|| queue_waiting(queue).into_iter().cloned().collect())
    }

    // Redraws the head card, the cache warning and Up next from the stores.
    fn update(&mut self, cx: &mut Cx, overview: &ShaderOverview) {
        let queue = cx.stores.shaders.queue.clone();
        let on = master(&cx.stores.settings.values);
        let game = |id: &str| overview.games.iter().find(|game| game.game_id == id);
        let waiting = self.waiting(&queue);
        let ids: Vec<String> = waiting.iter().map(|item| item.game_id.clone()).collect();
        self.selection.selected.retain(|id| ids.contains(id));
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
        let shows = !waiting.is_empty() || (head.is_some() && !ready.is_empty());
        match (shows, self.next.is_some()) {
            (true, false) => self.next = UpNext::plant(cx, self.next_wrap),
            (false, true) => {
                if let (Some(next), Some(scene)) = (self.next.take(), cx.scene()) {
                    scene.remove(next.pane);
                }
            }
            _ => {}
        }
        if let Some(scene) = cx.scene() {
            scene.set_style(self.next_wrap, shown(Style { direction: Direction::Column, ..grown() }, shows));
        }
        let dragging = self.picking.drag.as_ref().filter(|drag| drag.moved).map(|drag| drag.id.clone());
        let offset = usize::from(head.is_some());
        let chosen = self.selection.selected.clone();
        let Some(next) = self.next.as_mut() else {
            return;
        };
        next.place_rows(cx, &waiting);
        for (index, (row, item)) in next.rows.iter_mut().zip(&waiting).enumerate() {
            let lit_on = dragging.as_deref() == Some(item.game_id.as_str()) || chosen.contains(&item.game_id);
            row.update(cx, item, game(&item.game_id), (index + 1 + offset, index == 0), lit_on);
        }
        let summary = if waiting.is_empty() {
            String::new()
        } else {
            up_next_summary(&waiting, &overview.games, head.is_some(), queue.started)
        };
        let picked = tv("shaders.queue.removeSelected", &count(chosen.len()));
        next.remove_selected.set(cx, &picked);
        next.clear.1.set(cx, &t("shaders.queue.clear"));
        let ready_line = ready_words(&ready);
        let Some(scene) = cx.scene() else {
            return;
        };
        set_head(scene, &next.head, &t("shaders.overview.upNext"), &summary);
        let link = Style { shrink: 0.0, ..flow() };
        scene.set_style(next.remove_selected.node, shown(link.clone(), !chosen.is_empty()));
        scene.set_style(next.clear.0.node, shown(link, !waiting.is_empty()));
        scene.set_content(next.hint, Content::Text(words(&t("shaders.queue.dragSelect"), 12.0, 400, white(0.55))));
        scene.set_style(next.hint, shown(grown(), waiting.len() > 1));
        scene.set_style(next.list, list_style(!waiting.is_empty()));
        scene.set_content(next.ready, line(&ready_line, 13.0, 400, white(0.8)));
        scene.set_style(next.footer, footer_style(!ready.is_empty()));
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
            Some(item) => NowCard::plant(cx, wrap, &item.game_id).map(Head::Running),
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

    // Redraws the section from the stores' current overview.
    fn redraw(&mut self, cx: &mut Cx) {
        if let Some(overview) = cx.stores.shaders.overview.clone() {
            self.update(cx, &overview);
        }
    }

    // Handles drag timers, the head card, the warning link, picking and Up next, giving back what it asks the view.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Ask> {
        if let Event::Timer(id) = event {
            if self.picking.drag.as_ref().is_some_and(|drag| drag.settle == Some(*id)) {
                self.land(cx);
                return Some(Ask::Took);
            }
            if self.picking.release == Some(*id) {
                self.release(cx);
                return Some(Ask::Took);
            }
        }
        if self.head.as_mut().is_some_and(|head| head.event(cx, event)) {
            return Some(Ask::Took);
        }
        if let Some(banner) = self.warning.as_mut() {
            if banner.link.event(cx, event).is_some() {
                return Some(Ask::Go(Go::to(OptionsGroup::Cache)));
            }
        }
        if let Event::Key(key) = event {
            let modal = cx.stores.modal.modal.is_some();
            if key.vk == VK_ESCAPE && key.down && !modal && !self.selection.selected.is_empty() {
                self.selection = Selection::default();
                self.redraw(cx);
                return Some(Ask::Took);
            }
        }
        self.next_event(cx, event).then_some(Ask::Took)
    }

    // Handles Up next's links, buttons, picking, keyboard reorder and drag events, telling whether it took one.
    fn next_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let queue = cx.stores.shaders.queue.clone();
        let waiting = self.waiting(&queue);
        let ids: Vec<String> = waiting.iter().map(|item| item.game_id.clone()).collect();
        let chosen = self.selection.selected.clone();
        let Some(next) = self.next.as_mut() else {
            return false;
        };
        next.clear.0.event(cx, event);
        if !waiting.is_empty() && next.clear.1.event(cx, event).is_some() {
            clear_queue(cx);
            return true;
        }
        if !chosen.is_empty() && next.remove_selected.event(cx, event).is_some() {
            remove_picked(cx, chosen);
            self.selection = Selection::default();
            self.redraw(cx);
            return true;
        }
        if next.add.event(cx, event).is_some() {
            add_ready(cx);
            return true;
        }
        let mut asked = None;
        for row in next.rows.iter_mut() {
            row.grip.event(cx, event);
            row.note_hint.event(cx, event);
            row.icon.event(cx, event);
            if row.top.event(cx, event).is_some() {
                asked = Some((row.id.clone(), Some(0)));
            } else if row.remove.event(cx, event).is_some() {
                asked = Some((row.id.clone(), None));
            }
            if let Event::Sized { node, rect } = event {
                if *node == row.node {
                    row.laid = Some(*rect);
                }
            }
        }
        match asked {
            Some((id, Some(to))) => {
                order_queue(cx, reordered_ids(&ids, &id, to));
                return true;
            }
            Some((id, None)) => {
                remove_from_queue(cx, &id);
                return true;
            }
            None => {}
        }
        match event {
            Event::Click { node, mods, .. } => {
                let Some(id) = next.rows.iter().find(|row| row.owns(*node)).map(|row| row.id.clone()) else {
                    return false;
                };
                if !mods.ctrl && !mods.shift && chosen.is_empty() {
                    return false;
                }
                let now = Selection { selected: chosen, anchor: self.selection.anchor.clone() };
                self.selection = next_selection(&ids, &now, &id, mods.ctrl, mods.shift);
                self.redraw(cx);
                true
            }
            Event::Key(key) if self.picking.drag.is_none() => {
                let Some(at) = self.focused_row(cx) else {
                    return false;
                };
                let Some(to) = key_target(key, at, ids.len()) else {
                    return false;
                };
                order_queue(cx, reordered_ids(&ids, &ids[at], to as isize));
                let offset = usize::from(queue_head(&queue).is_some());
                let vars = [
                    game_arg(&shader_game_name(&ids[at])),
                    ("position", Arg::Number((to + 1 + offset) as f64)),
                    ("total", Arg::Number((ids.len() + offset) as f64)),
                ];
                access::announce(cx.ui, cx.window, &tv("shaders.queue.moved", &vars), Live::Polite);
                true
            }
            Event::Drag { node, phase, y, .. } => {
                let Some(at) = next.rows.iter().position(|row| row.owns(*node)) else {
                    return false;
                };
                self.dragged(cx, at, *phase, *y, &waiting);
                true
            }
            _ => false,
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
        self.redraw(cx);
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
        if reduced() {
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
        self.redraw(cx);
    }

    // Stops showing the held list once the drag is over and redraws.
    fn release(&mut self, cx: &mut Cx) {
        self.picking.release = None;
        if self.picking.drag.as_ref().is_some_and(|drag| drag.moved) {
            return;
        }
        self.picking.held = None;
        self.redraw(cx);
    }
}

// ------------ Pane Heads ------------
// A pane's 14 px title with an optional line beside it and room after it for its links, and the 22 px headline number
// with its words.

struct PaneHead {
    title: NodeId,
    aside: NodeId,
}

// Plants a pane's head row: its title, the line beside it and a spacer pushing what follows to the right.
fn plant_head(scene: &mut Scene, parent: NodeId, padding: Edges<f32>) -> (NodeId, PaneHead) {
    let style = Style { wrap: true, align: Align::Baseline, gap: (12.0, 4.0), padding, ..grown() };
    let node = put(scene, parent, Content::Group, style);
    let title = put(scene, node, plain_text(), flow());
    let aside = put(scene, node, plain_text(), shown(grown(), false));
    put(scene, node, Content::Group, Style { grow: 1.0, ..flow() });
    (node, PaneHead { title, aside })
}

// Writes a pane head's title and the line beside it, hiding the line when empty.
fn set_head(scene: &mut Scene, head: &PaneHead, title: &str, aside: &str) {
    scene.set_content(head.title, Content::Text(words(title, 14.0, 600, white(1.0))));
    scene.set_access(head.title, Access::new(Role::Heading(3), title));
    scene.set_content(head.aside, Content::Text(tabular_look(aside, 12.5, white(0.7))));
    scene.set_style(head.aside, shown(grown(), !aside.is_empty()));
}

// Plants the big headline number with the words beside it.
fn plant_headline(scene: &mut Scene, parent: NodeId) -> (NodeId, NodeId) {
    let style = Style { wrap: true, align: Align::Baseline, gap: (8.0, 4.0), ..grown() };
    let node = put(scene, parent, Content::Group, style);
    (put(scene, node, plain_text(), flow()), put(scene, node, plain_text(), grown()))
}

// Builds the 22 px headline number in tabular figures.
pub fn headline(text: &str) -> Content {
    let mut look = words(text, 22.0, 600, white(1.0));
    (look.line_height, look.tracking_em) = (LineHeight::Times(1.0), -0.01);
    tabular(look)
}

// Builds a card's foot line under its hairline.
fn foot_style(on: bool) -> Style {
    shown(Style { padding: ruled(Edges { top: 12.0, ..Edges::all(0.0) }, true, false), ..grown() }, on)
}

// Gives a side card's padding and spacing inside its pane.
fn card_style() -> Style {
    Style { padding: framed(Edges { top: 16.0, right: 20.0, bottom: 18.0, left: 20.0 }), ..column(14.0) }
}

// ------------ Games Card ------------
// How many games are up to date as a headline and a bar over the four groups, each group a button that filters the
// table, and how many pipelines are compiled and still to go.

// Gives the bar's four bucket parts and a label naming the buckets that have games or are picked.
pub fn bucket_parts(counts: &LibraryCounts, filter: Option<LibraryBucket>) -> (Vec<ChartPart>, String) {
    let parts = LIBRARY_BUCKETS
        .iter()
        .map(|b| ChartPart { key: b.as_str().to_string(), value: counts.of(*b) as f64, color: bucket_color(*b) })
        .collect();
    let label = LIBRARY_BUCKETS
        .iter()
        .filter(|b| counts.of(**b) > 0 || filter == Some(**b))
        .map(|b| format!("{} {}", counts.of(*b), t(&format!("shaders.buckets.{}", b.as_str()))))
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

// Words the pipelines compiled and still to go over every game that can compile.
pub fn pipelines_foot(totals: PipelineTotals) -> String {
    let compiled = (totals.compiled > 0.0).then(|| tv("shaders.overview.pipelinesCompiled", &counted(totals.compiled)));
    let left = if totals.pending > 0.0 {
        Some(tv("shaders.overview.toGo", &[("n", Arg::Text(num(totals.pending)))]))
    } else {
        (totals.compiled > 0.0).then(|| t("shaders.overview.allCompiled"))
    };
    [compiled, left].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

struct BucketButton {
    bucket: LibraryBucket,
    node: NodeId,
    mark: NodeId,
    name: NodeId,
    count: NodeId,
}

// Gives a bucket button's rest and hover looks, lit while its group filters the table.
fn bucket_looks(on: bool) -> (BoxLook, BoxLook) {
    let rest = plate(white(if on { 0.09 } else { 0.0 }), None, 7.0);
    let hover = plate(white(if on { 0.09 } else { 0.05 }), None, 7.0);
    (rest, hover)
}

// Gives a bucket button's style, left out of layout while its group is empty and not picked.
fn bucket_style(on: bool) -> Style {
    let padding = Edges { top: 7.0, right: 8.0, bottom: 7.0, left: 8.0 };
    shown(Style { padding, ..row_min(10.0) }, on)
}

struct LibraryCard {
    node: NodeId,
    head: PaneHead,
    show_all: CardLink,
    value: NodeId,
    aside: NodeId,
    bar: StackBar,
    buttons: Vec<BucketButton>,
    foot: (NodeId, NodeId),
    filter: Option<LibraryBucket>,
}

impl LibraryCard {
    // Plants the Games card with its head, headline, bar, the four group buttons and the foot.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<LibraryCard> {
        let on = master(&cx.stores.settings.values);
        let scene = cx.scene()?;
        let node = held_pane(scene, parent, &t("shaders.views.games"), on);
        scene.set_style(node, card_style());
        let (top, head) = plant_head(scene, node, Edges::all(0.0));
        let show_all = CardLink::plant(cx, top, &t("shaders.games.showAll"));
        let scene = cx.scene()?;
        let (value, aside) = plant_headline(scene, node);
        let bar = StackBar::plant(cx, node);
        let scene = cx.scene()?;
        let margin = Edges { left: Dim::Px(-8.0), right: Dim::Px(-8.0), ..Edges::all(Dim::Px(0.0)) };
        let group = put(scene, node, Content::Group, Style { margin, ..column_min(0.0) });
        scene.set_access(group, Access::new(Role::Group, &t("shaders.games.filter")));
        let buttons = LIBRARY_BUCKETS
            .iter()
            .map(|bucket| {
                let node = put(scene, group, Content::Box(bucket_looks(false).0), bucket_style(false));
                scene.set_input(node, pressable(Focus::Stop, false));
                let mark = swatch(scene, node, bucket_color(*bucket));
                let name = put(scene, node, plain_text(), Style { grow: 1.0, ..grown() });
                let count = put(scene, node, plain_text(), Style { shrink: 0.0, ..flow() });
                BucketButton { bucket: *bucket, node, mark, name, count }
            })
            .collect();
        let foot_node = put(scene, node, Content::Box(rule(true, false, white(0.0))), foot_style(false));
        let foot = (foot_node, put(scene, foot_node, plain_text(), grown()));
        Some(LibraryCard { node, head, show_all, value, aside, bar, buttons, foot, filter: None })
    }

    // Redraws the headline, the bar, the group buttons with the picked one lit, and the pipeline foot.
    fn update(&mut self, cx: &mut Cx, games: &[ShaderGameStatus], filter: Option<LibraryBucket>) {
        let on = master(&cx.stores.settings.values);
        let counts = library_counts(games, on);
        let (parts, label) = bucket_parts(&counts, filter);
        self.bar.set(cx, parts, games.len() as f64, &label);
        self.show_all.set(cx, &t("shaders.games.showAll"));
        self.filter = filter;
        let foot = pipelines_foot(pipeline_totals(games, on));
        let Some(scene) = cx.scene() else {
            return;
        };
        set_head(scene, &self.head, &t("shaders.views.games"), "");
        scene.set_style(self.show_all.node, shown(Style { shrink: 0.0, ..flow() }, filter.is_some()));
        scene.set_content(self.value, headline(&up_to_date(&counts, games.len())));
        scene
            .set_content(self.aside, Content::Text(words(&t("shaders.overview.upToDateLower"), 13.0, 400, white(0.7))));
        for button in &self.buttons {
            let picked = filter == Some(button.bucket);
            let n = counts.of(button.bucket);
            let (rest, hover) = bucket_looks(picked);
            scene.set_content(button.node, Content::Box(rest.clone()));
            scene.set_states(button.node, lit(&rest, hover, None));
            scene.set_style(button.node, bucket_style(n > 0 || picked));
            scene.set_content(button.mark, Content::Box(plate(bucket_color(button.bucket), None, 3.0)));
            let name = t(&format!("shaders.buckets.{}", button.bucket.as_str()));
            scene.set_content(button.name, line(&name, 13.0, 400, white(if picked { 1.0 } else { 0.8 })));
            let mut count = words(&num(n as f64), 13.0, 500, white(1.0));
            count.tabular = true;
            scene.set_content(button.count, Content::Text(count));
            let access = Access { checked: Some(picked), ..Access::new(Role::Toggle, &format!("{name} {n}")) };
            scene.set_access(button.node, access);
        }
        scene.set_style(self.foot.0, foot_style(!foot.is_empty()));
        scene.set_content(self.foot.1, Content::Text(tabular_look(&foot, 12.5, white(0.7))));
    }

    // Filters the table to a group when its button is pressed, or shows every game again.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Ask> {
        if self.filter.is_some() && self.show_all.event(cx, event).is_some() {
            return Some(Ask::Filter(None));
        }
        let pressed = self.buttons.iter().find(|button| activated(cx, button.node, event))?;
        let bucket = pressed.bucket;
        Some(Ask::Filter((self.filter != Some(bucket)).then_some(bucket)))
    }
}

// ------------ Driver Cache Card ------------
// How full the driver's shader cache is: the headline against its limit, a bar of the four biggest games and the rest,
// its scale, the legend, any warning or note, and a foot with every folder, Windows' own part and the free space.

const CACHE_GAMES_SHOWN: usize = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct CacheModel {
    pub shown: f64,
    pub aside: String,
    pub parts: Vec<(ChartPart, String)>,
    pub max: f64,
    pub tick: String,
    pub warning: Option<String>,
    pub note: Option<String>,
    pub foot: String,
}

// Works out the cache card's size, what it is against, its four biggest games, scale, warning, note and foot.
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
        let part = ChartPart { key: "other".to_string(), value: rest, color: white(0.28) };
        parts.push((part, t("shaders.overview.otherApps")));
    }
    let aside = match limit_bytes {
        Some(bytes) => tv("shaders.overview.ofLimit", &[("size", Arg::Text(fmt_bytes(bytes)))]),
        None => [per_game_text(cache), limit_text(cache.limit.as_ref())]
            .into_iter()
            .find(|text| !text.is_empty())
            .unwrap_or_else(|| t("shaders.overview.used")),
    };
    let tick = match bar_limit.filter(|limit| *limit >= max) {
        Some(limit) => tv("shaders.overview.limitTick", &[("size", Arg::Text(fmt_bytes(limit)))]),
        None => fmt_bytes(max),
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
    let size = |key: &str, bytes: f64| tv(key, &[("size", Arg::Text(fmt_bytes(bytes)))]);
    let windows = windows_bytes(&overview.games);
    let foot = [
        (fixed && cache.used_bytes > shown).then(|| size("shaders.overview.allFolders", cache.used_bytes)),
        (windows > 0.0).then(|| size("shaders.overview.windowsPart", windows)),
        cache.free_bytes.map(|free| size("shaders.overview.freePart", free)),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" · ");
    CacheModel { shown, aside, parts, max, tick, warning, note, foot }
}

// Tells whether a number is set, not zero and not NaN.
fn truthy_flag(n: Option<f64>) -> bool {
    n.is_some_and(|n| n != 0.0 && !n.is_nan())
}

struct Legend {
    node: NodeId,
    mark: NodeId,
    name: NodeId,
    value: NodeId,
}

// Plants one legend line with its swatch, name and size.
fn plant_legend(scene: &mut Scene, parent: NodeId) -> Legend {
    let node = put(scene, parent, Content::Group, row_min(9.0));
    let mark = swatch(scene, node, white(0.0));
    let name = put(scene, node, plain_text(), Style { grow: 1.0, ..grown() });
    let value = put(scene, node, plain_text(), Style { shrink: 0.0, ..flow() });
    Legend { node, mark, name, value }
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

struct CacheCard {
    node: NodeId,
    head: PaneHead,
    change: CardLink,
    value: NodeId,
    aside: NodeId,
    empty: NodeId,
    empty_text: NodeId,
    chart: NodeId,
    bar: StackBar,
    ticks: (NodeId, NodeId),
    legend: NodeId,
    rows: Vec<Legend>,
    warning: (NodeId, NodeId),
    note: NodeId,
    foot: (NodeId, NodeId),
    can_change: bool,
}

// Gives the dashed box shown while no game has a cache yet.
fn empty_cache_style(on: bool) -> Style {
    let padding = framed(Edges { top: 20.0, right: 16.0, bottom: 20.0, left: 16.0 });
    shown(Style { direction: Direction::Column, align: Align::Center, padding, ..grown() }, on)
}

impl CacheCard {
    // Plants the Driver cache card with its head, headline, bar and scale, legend, warning, note and foot.
    fn plant(cx: &mut Cx, parent: NodeId) -> Option<CacheCard> {
        let on = master(&cx.stores.settings.values);
        let scene = cx.scene()?;
        let node = held_pane(scene, parent, &t("shaders.cache.title"), on);
        scene.set_style(node, card_style());
        let (top, head) = plant_head(scene, node, Edges::all(0.0));
        let change = CardLink::plant(cx, top, &t("shaders.cache.change"));
        let scene = cx.scene()?;
        let (value, aside) = plant_headline(scene, node);
        let look = plate(white(0.03), Some((white(0.15), true)), RADIUS_UI);
        let empty = put(scene, node, Content::Box(look), empty_cache_style(false));
        let empty_text = put(scene, empty, plain_text(), grown());
        let chart = put(scene, node, Content::Group, shown(column_min(6.0), false));
        let bar = StackBar::plant(cx, chart);
        let scene = cx.scene()?;
        let scale = put(scene, chart, Content::Group, Style { justify: Align::Between, ..row(8.0) });
        scene.set_access(scale, Access { hidden: true, ..Access::new(Role::Group, "") });
        let ticks = (put(scene, scale, plain_text(), flow()), put(scene, scale, plain_text(), flow()));
        let legend = put(scene, node, Content::Group, shown(column_min(9.0), false));
        let warning = warning_line(scene, node, 14.0, AMBER_300);
        let note = put(scene, node, plain_text(), shown(grown(), false));
        let foot_node = put(scene, node, Content::Box(rule(true, false, white(0.0))), foot_style(false));
        let foot = (foot_node, put(scene, foot_node, plain_text(), grown()));
        Some(CacheCard {
            node,
            head,
            change,
            value,
            aside,
            empty,
            empty_text,
            chart,
            bar,
            ticks,
            legend,
            rows: Vec::new(),
            warning,
            note,
            foot,
            can_change: false,
        })
    }

    // Redraws the card from the cache and the games' shares of it.
    fn update(&mut self, cx: &mut Cx, overview: &ShaderOverview) {
        let customization = &cx.stores.customization;
        let model = cache_model(overview, |id| customization.game_color(id));
        let label = model.parts.iter().map(|(part, name)| format!("{name} {}", fmt_bytes(part.value)));
        let label = label.collect::<Vec<_>>().join(", ");
        let parts: Vec<ChartPart> = model.parts.iter().map(|(part, _)| part.clone()).collect();
        self.bar.set(cx, parts, model.max, &label);
        self.change.set(cx, &t("shaders.cache.change"));
        self.can_change = overview.cache.can_change;
        let Some(scene) = cx.scene() else {
            return;
        };
        set_head(scene, &self.head, &t("shaders.cache.title"), "");
        scene.set_style(self.change.node, shown(Style { shrink: 0.0, ..flow() }, self.can_change));
        scene.set_content(self.value, headline(&fmt_bytes(model.shown)));
        scene.set_content(self.aside, Content::Text(words(&model.aside, 13.0, 400, white(0.7))));
        let charted = !model.parts.is_empty();
        let mut empty = words(&t("shaders.overview.byGameEmpty"), 13.0, 400, white(0.7));
        (empty.wrap, empty.centered) = (Some(100_000.0), true);
        scene.set_content(self.empty_text, Content::Text(empty));
        scene.set_style(self.empty, empty_cache_style(!charted));
        scene.set_style(self.chart, shown(column_min(6.0), charted));
        scene.set_content(self.ticks.0, Content::Text(tabular_look("0", 11.0, white(0.55))));
        scene.set_content(self.ticks.1, Content::Text(tabular_look(&model.tick, 11.0, white(0.55))));
        scene.set_style(self.legend, shown(column_min(9.0), charted));
        fit_legend(scene, self.legend, &mut self.rows, model.parts.len());
        for (legend, (part, name)) in self.rows.iter().zip(&model.parts) {
            scene.set_content(legend.mark, Content::Box(plate(part.color, None, 3.0)));
            scene.set_content(legend.name, line(name, 13.0, 400, white(0.8)));
            let mut size = words(&fmt_bytes(part.value), 13.0, 500, white(1.0));
            size.tabular = true;
            scene.set_content(legend.value, Content::Text(size));
        }
        let warned = model.warning.clone().unwrap_or_default();
        scene.set_content(self.warning.1, para(&warned, 12.5, AMBER_300));
        let warning = Style { align: Align::Start, gap: (8.0, 0.0), ..grown() };
        scene.set_style(self.warning.0, shown(warning, model.warning.is_some()));
        scene.set_content(self.note, para(&model.note.clone().unwrap_or_default(), 12.5, white(0.7)));
        scene.set_style(self.note, shown(grown(), model.note.is_some()));
        scene.set_content(self.foot.1, Content::Text(tabular_look(&model.foot, 12.5, white(0.7))));
        scene.set_style(self.foot.0, foot_style(!model.foot.is_empty()));
    }

    // Opens the cache group of the Options when Change is pressed and the limit can be changed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Ask> {
        if self.can_change && self.change.event(cx, event).is_some() {
            return Some(Ask::Go(Go::to(OptionsGroup::Cache)));
        }
        None
    }
}

// ------------ Shader Cards ------------
// The pieces the Shaders page shares: the group boxes, the text sizes, the status colours, game icons, the live
// progress fill and link buttons.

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
// Text in the page's sizes (the 22 px headline number, the 11.5 px micro line), the colours each status tone and
// library bucket is drawn in, and a node shown or left out of layout.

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

// Adds the pixel a top or bottom hairline takes to the padding.
pub fn ruled(padding: Edges<f32>, top: bool, bottom: bool) -> Edges<f32> {
    let room = |on: bool| if on { 1.0 } else { 0.0 };
    Edges { top: padding.top + room(top), bottom: padding.bottom + room(bottom), ..padding }
}

// Adds the pixel a full border takes to every side of the padding.
pub fn framed(padding: Edges<f32>) -> Edges<f32> {
    Edges { top: padding.top + 1.0, right: padding.right + 1.0, bottom: padding.bottom + 1.0, left: padding.left + 1.0 }
}

// Gives the plain 30 px icon button look that brightens under the pointer.
pub fn icon_look() -> IconLook {
    let ink = Ink { rest: white(0.7), hover: white(1.0) };
    IconLook { side: 30.0, radius: 8.0, fill: white(0.0), hover_fill: white(0.1), ink, ..IconLook::default() }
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

// Plants a pane already dimmed to half when pre-compiling is off.
pub fn held_pane(scene: &mut Scene, parent: NodeId, name: &str, master: bool) -> NodeId {
    let node = pane(scene, parent, name);
    if !master {
        scene.set(node, Property::Opacity, 0.5);
    }
    node
}

// Fades a pane to half while pre-compiling is off and back to full when on.
pub fn dim_pane(scene: &mut Scene, node: NodeId, master: bool) {
    scene.animate(node, &[(Property::Opacity, if master { 1.0 } else { 0.5 })], css(DIM_MS));
}

// Plants a small 9 px colour square.
pub fn swatch(scene: &mut Scene, parent: NodeId, color: Color) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(color, None, 3.0)));
    scene.set_style(node, Style { size: (Dim::Px(9.0), Dim::Px(9.0)), shrink: 0.0, ..flow() });
    node
}

// Gives a column style with the given gap that may shrink below its content's width.
pub fn column_min(gap: f32) -> Style {
    Style { min: (Dim::Px(0.0), Dim::Auto), ..column(gap) }
}

// Gives a centred row style with the given gap that may shrink below its content's width.
pub fn row_min(gap: f32) -> Style {
    Style { min: (Dim::Px(0.0), Dim::Auto), ..row(gap) }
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

// Turns the traversal fix off at once, or asks the user to confirm the ban risk before turning it on.
pub fn set_traversal(cx: &mut Cx, game_id: &str, on: bool) {
    let id = game_id.to_string();
    if !on {
        return set_game(cx, &id, "shaderTraversal", json!(false));
    }
    let confirm = Confirm {
        title: tv("shaders.traversal.confirmTitle", &game_var(game_id)),
        message: tv("shaders.traversal.confirmMessage", &game_var(game_id)),
        confirm_label: Some(t("shaders.traversal.confirm")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(move |cx, _| set_game(cx, &id, "shaderTraversal", json!(true))),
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

// Takes the picked games out of the compile queue.
pub fn remove_picked(cx: &mut Cx, game_ids: Vec<String>) {
    clear_shader_queue(cx, Some(game_ids), |_, _, _| {});
}

// Keeps compiled shaders from now on, so Windows' clean-up leaves them, and reads the overview again.
pub fn keep_cleanup(cx: &mut Cx) {
    set_shader_cleanup(cx, true, |cx, _, done| {
        if done.is_ok() {
            refresh(cx, true, |_, _| {});
        }
    });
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
    (OptionsGroup::Compiling, &[Opt::BeforeLaunch, Opt::Background, Opt::RayTracing]),
    (OptionsGroup::Speed, &[Opt::Threads, Opt::BackgroundThreads, Opt::Memory]),
    (OptionsGroup::Cache, &[Opt::CacheSize, Opt::Cleanup]),
    (OptionsGroup::Sharing, &[Opt::ShareDownload, Opt::ShareUpload, Opt::RecordLimit]),
];

impl Opt {
    // Gives the setting an option saves, empty for the two rows the backend handles.
    fn key(self) -> &'static str {
        match self {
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
    jump: Option<(OptionsGroup, NodeId)>,
}

impl ShaderOptions {
    // Plants the Options column with its four groups and rows and starts a new note generation.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> ShaderOptions {
        begin(cx);
        let mut options = ShaderOptions { node: parent, groups: Vec::new(), jump: None };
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
        let took = expire(cx, event);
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
        ShaderCache, ShaderCacheLimit, ShaderCleanup, ShaderCompileCounts, ShaderGameStatus, ShaderGpu, ShaderJob,
        ShaderJobKind, ShaderKept, ShaderOverview, ShaderQueueItem, ShaderQueueSource, ShaderRecorder, ShaderScan,
        ShaderStatusCode, ShaderTraversalRun,
    };
    use crate::views::shader_data::QueueWarningKind;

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

    // ------------ Games Table Tests ------------
    // A game's status words (its place among the waiting games, Compile now while it can, the meter while it works),
    // the engine line, where its shaders came from and its notes.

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
        assert!(words.can_compile && words.queued.is_none() && !words.working);
        assert_eq!(words.percent, 25.0);
        assert!(words.tip.starts_with(&words.label), "{}", words.tip);
        assert!(!words.tip.contains('Â'), "{}", words.tip);
        let off = game_words(&ShaderGameStatus { enabled: false, ..game() }, None, None, None, &context());
        assert!(!off.can_compile);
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
    fn the_engine_line_names_the_engine_and_the_graphics_api() {
        assert_eq!(engine_line(&game()), format!("{} · DirectX 11", t("shaders.engine.unity")));
        let bare = ShaderGameStatus { engine: None, api: String::new(), ..game() };
        assert_eq!(engine_line(&bare), "");
    }

    #[test]
    fn the_shaders_fact_adds_up_where_they_came_from_and_bolds_the_total() {
        assert_eq!(sources_text(&ShaderGameStatus { shaders: 0.0, ..game() }), None);
        let mixed =
            ShaderGameStatus { shaders: 1000.0, recorded: 200.0, shared: 34.0, recording_bytes: 2048.0, ..game() };
        let (text, bold) = sources_text(&mixed).unwrap_or_default();
        assert_eq!(&text[..bold], num(1234.0));
        assert!(text.contains(&tv("shaders.games.onDisk", &[("size", Arg::Text(fmt_bytes(2048.0)))])), "{text}");
    }

    #[test]
    fn shared_recordings_are_noted_only_for_games_that_compile_from_them() {
        let name = "Wuthering Waves";
        let own = ShaderGameStatus { coverage: ShaderCoverage::Files, ..game() };
        assert_eq!(shared_note(&own, name, true), None);
        let recorded = ShaderGameStatus { api: "dx12".to_string(), coverage: ShaderCoverage::Recording, ..game() };
        assert_eq!(shared_note(&recorded, name, false), Some(tv("shaders.games.sharedOff", &[game_arg(name)])));
        assert_eq!(shared_note(&recorded, name, true), Some(tv("shaders.games.sharedWaiting", &[game_arg(name)])));
        let some = ShaderGameStatus { shared_pipelines: 12.0, ..recorded };
        let [count, n] = counted(12.0);
        assert_eq!(
            shared_note(&some, name, true),
            Some(tv("shaders.games.sharedPipelines", &[count, n, game_arg(name)]))
        );
    }

    #[test]
    fn the_notes_gather_crashes_kept_shaders_and_the_compiler_while_it_runs() {
        let kept = Some(ShaderKept { bytes: 4096.0, outside: 1024.0 });
        let files = || ShaderGameStatus { coverage: ShaderCoverage::Files, ..game() };
        let noisy = ShaderGameStatus { crashed: 3.0, kept, ..files() };
        let running = ShaderJob { exe_name: "peebify-warm.exe".to_string(), ..job("genshin", ShaderPhase::Compiling) };
        let notes = game_notes(&noisy, "Genshin Impact", true, Some(&running));
        assert_eq!(notes.len(), 3, "{notes:?}");
        assert_eq!(notes[0], tv("shaders.games.crashedNote", &counted(3.0)));
        assert!(notes[2].contains("peebify-warm.exe"), "{notes:?}");
        assert!(game_notes(&files(), "Genshin Impact", true, Some(&job("genshin", ShaderPhase::Scanning))).is_empty());
    }

    // ------------ Details Tests ------------
    // The last or first compile, how many failed, the scan of the files, the recording line and Delete.

    #[test]
    fn before_its_first_compile_a_game_says_what_it_will_take() {
        let fresh = ShaderGameStatus { compiled: 0.0, estimate_secs: Some(90.0), cache_estimate: Some(1e9), ..game() };
        let lines = compile_lines(&fresh, true);
        assert_eq!(lines[0], t("shaders.compile.never"));
        assert_eq!(lines[1], tv("shaders.compile.estimate", &[("time", Arg::Text(fmt_secs(90.0)))]));
        assert_eq!(lines[2], tv("shaders.compile.cacheEstimate", &[("size", Arg::Text(fmt_bytes(1e9)))]));
        assert_eq!(lines[3], t("shaders.compile.background"));
        assert_eq!(compile_lines(&game(), false), [t("shaders.status.whyLong.unfinished")]);
    }

    #[test]
    fn a_finished_compile_tells_what_failed_and_how_much_it_covers() {
        let counts =
            ShaderCompileCounts { items: 100.0, created: 70.0, refused: 20.0, crashed: 2.0, ..Default::default() };
        let last = ShaderLastCompile {
            at_ms: Some(1_000.0),
            secs: Some(75.0),
            driver_version: Some("591.44".to_string()),
            api: Some("dx12".to_string()),
            counts: Some(counts),
            ..ShaderLastCompile::default()
        };
        let done = ShaderGameStatus { last_compile: Some(last.clone()), coverage_percent: Some(80.0), ..game() };
        let lines = compile_lines(&done, false);
        assert_eq!(lines[0], tv("shaders.compile.refusedMany", &counted(20.0)));
        assert_eq!(lines[1], tv("shaders.compile.crashed", &counted(2.0)));
        assert_eq!(lines[2], tv("shaders.compile.coverage", &[("percent", Arg::Number(80.0))]));
        let meta = compile_meta(&last, 61_000.0);
        assert!(meta.ends_with("DirectX 12"), "{meta}");
        assert!(meta.contains(&tv("shaders.compile.driver", &[("version", Arg::Text("591.44".into()))])), "{meta}");
        let clean = ShaderCompileCounts { items: 100.0, created: 100.0, ..Default::default() };
        let tidy = ShaderLastCompile { counts: Some(clean), ..ShaderLastCompile::default() };
        let fine = ShaderGameStatus { last_compile: Some(tidy), ..game() };
        assert_eq!(compile_lines(&fine, false), [t("shaders.compile.nothingFailed")]);
    }

    #[test]
    fn only_unity_games_on_directx_11_scan_their_files() {
        assert!(scans_files(&game()));
        assert!(!scans_files(&ShaderGameStatus { api: "dx12".to_string(), ..game() }));
        assert_eq!(files_line(&game()), t("shaders.scan.never"));
        let scan = Some(ShaderScan { files: 10.0, files_with_shaders: 4.0, unreadable: 2.0, blobs: 300.0 });
        let scanned = files_line(&ShaderGameStatus { scan, ..game() });
        assert!(scanned.contains(&tv("shaders.scan.unreadable", &counted(2.0))), "{scanned}");
    }

    #[test]
    fn the_recording_line_says_what_the_recorder_is_doing() {
        let name = "Genshin Impact";
        let game = || ShaderGameStatus { game_id: "genshin".to_string(), ..ShaderGameStatus::default() };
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
        let on = ShaderGameStatus { record_enabled: true, recorded: 12.0, ..game() };
        assert_eq!(record_line(&on, name, 0.0), tv("shaders.record.saved", &counted(12.0)));
        let fresh = ShaderGameStatus { record_enabled: true, ..game() };
        assert_eq!(record_line(&fresh, name, 0.0), tv("shaders.record.onEmpty", &[game_arg(name)]));
        let missed = ShaderGameStatus { recorder_missed: true, recorded: 12.0, ..fresh.clone() };
        assert_eq!(record_line(&missed, name, 0.0), tv("shaders.record.failedAttach", &[game_arg(name)]));
        let off = ShaderGameStatus { record_enabled: false, ..missed };
        assert_eq!(record_line(&off, name, 0.0), tv("shaders.record.off", &[game_arg(name)]));
        let lost = ShaderGameStatus { record_again: true, ..off };
        assert_eq!(record_line(&lost, name, 0.0), tv("shaders.record.again", &[game_arg(name)]));
        let back_on = ShaderGameStatus { record_again: true, ..fresh };
        assert_eq!(record_line(&back_on, name, 0.0), tv("shaders.record.onEmpty", &[game_arg(name)]));
    }

    #[test]
    fn the_traversal_line_says_why_it_is_blocked_or_off_and_what_the_last_session_placed() {
        let name = "Wuthering Waves";
        let named = [game_arg(name)];
        let game = || ShaderGameStatus { game_id: "wuwa".to_string(), ..ShaderGameStatus::default() };
        assert_eq!(traversal_line(&game(), name), tv("shaders.traversal.off", &named));
        let gpu = ShaderGameStatus { traversal_block: Some(ShaderTraversalBlock::Gpu), ..game() };
        assert_eq!(traversal_line(&gpu, name), t("shaders.traversal.block.gpu"));
        let blocked = ShaderGameStatus { traversal_block: Some(ShaderTraversalBlock::Blocked), ..game() };
        assert_eq!(traversal_line(&blocked, name), t("shaders.traversal.block.blocked"));
        let on = ShaderGameStatus { traversal_enabled: true, ..game() };
        assert_eq!(traversal_line(&on, name), tv("shaders.traversal.onEmpty", &named));
        let modded = ShaderGameStatus { mods_active: true, ..on.clone() };
        assert_eq!(traversal_line(&modded, name), t("shaders.traversal.modded"));
        let placed = Some(ShaderTraversalRun { active: true, placed: 1.0 });
        let ran = ShaderGameStatus { traversal_run: placed, ..on.clone() };
        assert_eq!(traversal_line(&ran, name), tv("shaders.traversal.placed", &counted(1.0)));
        assert!(traversal_line(&ran, name).contains('1') && !traversal_line(&ran, name).contains("resources"));
        let idle = ShaderGameStatus { traversal_run: Some(ShaderTraversalRun::default()), ..on.clone() };
        assert_eq!(traversal_line(&idle, name), t("shaders.traversal.inactive"));
        let off = ShaderGameStatus { traversal_enabled: false, ..ran };
        assert_eq!(traversal_line(&off, name), tv("shaders.traversal.off", &named), "a past run says nothing once off");
    }

    #[test]
    fn a_recording_can_be_deleted_only_once_recording_is_off_and_one_is_on_disk() {
        let game = || ShaderGameStatus::default();
        assert!(offers_delete(&ShaderGameStatus { recording_bytes: 9.0, ..game() }));
        assert!(!offers_delete(&ShaderGameStatus { recording_bytes: 9.0, record_enabled: true, ..game() }));
        assert!(!offers_delete(&game()));
    }

    #[test]
    fn the_newest_ending_is_told_only_when_it_failed_or_was_stopped() {
        let item = |outcome, at_ms| ShaderFinishedItem {
            game_id: "genshin".into(),
            outcome,
            at_ms,
            ..ShaderFinishedItem::default()
        };
        let stopped = [item(ShaderOutcome::Done, 1.0), item(ShaderOutcome::Stopped, 2.0)];
        assert_eq!(last_ending(&stopped, "genshin"), Some(t("shaders.finished.stopped")));
        let fine = [item(ShaderOutcome::Failed, 1.0), item(ShaderOutcome::Done, 2.0)];
        assert_eq!(last_ending(&fine, "genshin"), None);
        assert_eq!(last_ending(&stopped, "zzz"), None);
    }

    // ------------ Cards Tests ------------
    // The Games card's bar, headline and foot, and the live fill, icon corners, colours and Options targets.

    #[test]
    fn the_games_card_counts_the_up_to_date_games_and_names_the_groups_that_have_any() {
        let counts = LibraryCounts { current: 4, pending: 4, attention: 2, off: 1 };
        assert_eq!(
            up_to_date(&counts, 11),
            tv("shaders.overview.ofTotal", &[("n", Arg::Text("4".into())), ("total", Arg::Text("11".into()))])
        );
        let few = LibraryCounts { current: 2, pending: 0, attention: 1, off: 0 };
        let (parts, label) = bucket_parts(&few, None);
        assert_eq!(parts.len(), 4);
        assert_eq!(label, format!("2 {}, 1 {}", t("shaders.buckets.current"), t("shaders.buckets.attention")));
        let (_, picked) = bucket_parts(&few, Some(LibraryBucket::Off));
        assert!(picked.ends_with(&format!("0 {}", t("shaders.buckets.off"))), "{picked}");
    }

    #[test]
    fn the_games_foot_says_what_is_compiled_and_what_is_left() {
        assert_eq!(pipelines_foot(PipelineTotals::default()), "");
        let done = PipelineTotals { compiled: 500.0, pending: 0.0 };
        assert!(pipelines_foot(done).ends_with(&t("shaders.overview.allCompiled")));
        let left = PipelineTotals { compiled: 0.0, pending: 40.0 };
        assert_eq!(pipelines_foot(left), tv("shaders.overview.toGo", &[("n", Arg::Text(num(40.0)))]));
    }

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
    fn a_picked_group_stays_lit_under_the_pointer_and_others_light_up() {
        let (rest, hover) = bucket_looks(true);
        assert_eq!(rest, hover);
        let (rest, hover) = bucket_looks(false);
        assert_eq!((rest.fill, hover.fill), (Fill::Solid(white(0.0)), Fill::Solid(white(0.05))));
        assert_eq!(rest.radius, Corners::all(7.0));
    }

    #[test]
    fn options_groups_name_their_headings_and_go_targets_the_options_view() {
        let names: Vec<&str> = OptionsGroup::ALL.iter().map(|group| group.as_str()).collect();
        assert_eq!(names, ["compiling", "speed", "cache", "sharing"]);
        assert_eq!(Go::to(OptionsGroup::Cache), Go { view: ShadersView::Options, section: Some(OptionsGroup::Cache) });
    }

    // ------------ Driver Cache Tests ------------
    // The cache card's parts, aside, scale, warnings, note and foot.

    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

    fn cached(id: &str, bytes: f64) -> ShaderGameStatus {
        ShaderGameStatus { game_id: id.to_string(), cache_bytes: Some(bytes), ..ShaderGameStatus::default() }
    }

    #[test]
    fn the_cache_card_names_the_four_biggest_games_and_the_rest_as_other() {
        let sizes = [("genshin", 5.0), ("zzz", 4.0), ("wuwa", 3.0), ("hsr", 2.0), ("bd2", 1.0)];
        let games = sizes.iter().map(|(id, bytes)| cached(id, *bytes)).collect();
        let cache = ShaderCache { used_bytes: 20.0, ..ShaderCache::default() };
        let overview = ShaderOverview { games, cache, ..ShaderOverview::default() };
        let model = cache_model(&overview, |_| white(1.0));
        let keys: Vec<&str> = model.parts.iter().map(|(part, _)| part.key.as_str()).collect();
        assert_eq!(keys, ["genshin", "zzz", "wuwa", "hsr", "other"]);
        assert_eq!(model.parts[4].0.value, 6.0);
        assert_eq!((model.max, model.shown), (20.0, 20.0));
        assert_eq!(model.tick, fmt_bytes(20.0));
        assert_eq!(model.note, Some(t("shaders.cache.cantChange")));
        assert!(model.warning.is_none() && model.foot.is_empty());
    }

    #[test]
    fn a_limit_sets_the_aside_the_scale_the_warning_and_the_free_space() {
        let limit = ShaderCacheLimit { raw: 4096.0, is_default: false, bytes: Some(4.0 * GIB), off: false };
        let cache =
            ShaderCache { used_bytes: 3.5 * GIB, limit: Some(limit), free_bytes: Some(GIB), ..ShaderCache::default() };
        let overview = ShaderOverview { games: vec![cached("genshin", GIB)], cache, ..ShaderOverview::default() };
        let model = cache_model(&overview, |_| white(1.0));
        assert_eq!(model.aside, tv("shaders.overview.ofLimit", &[("size", Arg::Text(fmt_bytes(4.0 * GIB)))]));
        assert_eq!(model.tick, tv("shaders.overview.limitTick", &[("size", Arg::Text(fmt_bytes(4.0 * GIB)))]));
        assert_eq!(model.warning, Some(t("shaders.cache.warnFull")));
        assert_eq!((model.note, model.max), (None, 4.0 * GIB));
        assert_eq!(model.foot, tv("shaders.overview.freePart", &[("size", Arg::Text(fmt_bytes(GIB)))]));
        let missing = ShaderCache { link_missing: Some("D:\\Cache".to_string()), ..overview.cache.clone() };
        let model = cache_model(&ShaderOverview { cache: missing, ..overview }, |_| white(1.0));
        assert_eq!(
            model.warning,
            Some(tv("shaders.cache.linkMissing", &[("dir", Arg::Text("D:\\Cache".to_string()))]))
        );
    }

    #[test]
    fn a_fixed_cap_shows_its_own_use_and_every_folder_in_the_foot() {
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
        assert_eq!(model.foot, tv("shaders.overview.allFolders", &[("size", Arg::Text(fmt_bytes(10.0 * GIB)))]));
    }

    // ------------ Options Tests ------------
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
        assert_eq!(all.len(), 11);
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

    // ------------ Queue Tests ------------
    // Why a game waits, the summary of the waiting games, the idle line, the footer's words and the cache warning.

    #[test]
    fn a_waiting_scan_says_what_it_will_do_and_a_compile_says_how_much() {
        let scan = ShaderQueueItem { kind: ShaderJobKind::Scan, ..item("genshin") };
        assert_eq!(wait_note(&scan, None), t("shaders.queue.waitScan"));
        let check = ShaderQueueItem { then_compile: true, ..scan };
        assert_eq!(wait_note(&check, None), t("shaders.queue.waitCheck"));
        assert_eq!(wait_note(&item("genshin"), None), t("shaders.queue.waitCheck"));
        let game = ShaderGameStatus { pending: 1200.0, ..ShaderGameStatus::default() };
        let pipelines = tv("shaders.queue.pipelines", &counted(1200.0));
        assert_eq!(wait_note(&item("genshin"), Some(&game)), pipelines);
        let idle = ShaderQueueItem { waiting_for: Some(ShaderWaitingFor::Idle), ..item("genshin") };
        assert_eq!(wait_note(&idle, Some(&game)), format!("{pipelines} · {}", t("shaders.status.scheduledIdle")));
        assert_eq!(wait_reason(ShaderWaitingFor::Paused), "shaders.queue.paused");
        assert_eq!(wait_reason(ShaderWaitingFor::NoCard), "shaders.status.waitsNoCard");
    }

    #[test]
    fn the_summary_counts_the_waiting_games_adds_their_time_and_says_when_nothing_started() {
        let planned = ShaderQueueItem { estimate_secs: Some(120.0), ..item("genshin") };
        let game =
            ShaderGameStatus { game_id: "zzz".to_string(), estimate_secs: Some(60.0), ..ShaderGameStatus::default() };
        let summary = up_next_summary(&[planned.clone(), item("zzz")], &[game], true, true);
        let total = tv("shaders.queue.total", &[("time", Arg::Text(fmt_secs(180.0)))]);
        assert!(summary.starts_with(&tv("shaders.queue.games", &count(2))), "{summary}");
        assert!(summary.contains(&total) && summary.ends_with(&t("shaders.queue.plusPlans")), "{summary}");
        let waits = up_next_summary(&[planned], &[], false, false);
        assert!(waits.ends_with(&t("shaders.queue.notStarted")), "{waits}");
    }

    #[test]
    fn the_idle_card_says_press_start_what_the_next_waits_for_or_what_is_ready() {
        let waiting = item("genshin");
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
    fn the_footer_names_one_ready_game_and_counts_several() {
        let one = ShaderGameStatus { game_id: "genshin".to_string(), ..ShaderGameStatus::default() };
        assert_eq!(ready_words(&[&one]), tv("shaders.queue.readyOne", &named("genshin")));
        assert_eq!(ready_words(&[&one, &one]), tv("shaders.overview.idleReady", &count(2)));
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

    // ------------ Charts Tests ------------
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
