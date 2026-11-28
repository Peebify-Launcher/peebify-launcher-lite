// ------------ Shaders Tab ------------
// The Shaders tab in Settings. Keeps the shader status fresh while it is open; its header holds the switcher for the
// two views (Overview with the navigator and its pane, Options).

use std::time::Duration;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::look::{Align, Border, BoxLook, Clip, Content, Dim, Direction, Edges, Position, Sides, Style};
use peebify_ui::motion::reduced;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{Axis, Bar, ScrollLook};
use peebify_ui::spring::Motion;
use peebify_ui::Rect;

use super::shader_actions::{refresh, Fetch};
use super::shader_cards::{column, framed, put, ruled, words, Go, OptionsGroup};
use super::shader_navigator::Pick;
use super::shader_options::ShaderOptions;
use super::shader_overview::ShaderOverviewView;
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps};
use crate::views::components::ui::panels::pulse;
use crate::views::components::ui::{activated, flow, ink_to, label, plain_box, plain_text, plant_icon, plate};
use crate::views::components::ui::{pressable, Icon, Ink};
use crate::views::lib::hooks;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{ALERT_TRIANGLE, CPU, REFRESH_CW};
use crate::views::lib::ipc_shaders::{ShaderGpu, ShaderPhase, ShaderRecorderPhase, ShaderVendor};
use crate::views::lib::motion::{self, fade, SOLID_FADE_MS, SPRING_THUMB};
use crate::views::lib::shaders::recorder_starting;
use crate::views::store::session_ui_store::{set_shaders_view, ShadersView};
use crate::views::store::shader_store::ShaderStore;
use crate::views::store::Changed;
use crate::views::theme::{self, black, white, DANGER_SOFT, RADIUS_KEY, RADIUS_UI};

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
            let mut look = label(&name, theme::sans(13.0, 500), ink.drawn(tab.hovered));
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
        let radius = theme::pill(4.0);
        let track = put(
            scene,
            node,
            Content::Box(BoxLook { radius, ..theme::progress_track() }),
            Style { size: (Dim::Auto, Dim::Px(4.0)), shrink: 0.0, ..flow() },
        );
        scene.set_clip(track, Clip::Rounded(radius));
        scene.set_access(track, Access::new(Role::ProgressBar, &t("common.loading")));
        scene.watch_size(track, !reduced());
        let fill =
            scene.add(track, Content::Box(BoxLook { fill: theme::progress_fill(), radius, ..BoxLook::default() }));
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
        let sweep = motion::shader_load(rect.w);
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
        (text.centered, text.wrap, text.line_height) = (true, Some(48.0 * 7.0), theme::LEADING_SNUG);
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
        hooks::watch_now(cx.ui);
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
        hooks::unwatch_now(cx.ui);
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

// ------------ Tests ------------
// How often the page reads the overview, the key that notices a job changing phase, and which cards can compile.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc_shaders::{
        ShaderGameStatus, ShaderJob, ShaderJobKind, ShaderOverview, ShaderQueueItem, ShaderRecorder,
    };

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
}
