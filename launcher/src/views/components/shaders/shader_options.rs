// ------------ Shader Options ------------
// The Options view, one centred column of four groups: when to compile, compile speed, the shader cache, and recording
// and sharing. Every row is a title, one line about it and one control.

use peebify_ui::event::{Access, Event, Role};
use peebify_ui::look::{Align, Border, BoxLook, Clip, Content, Corners, Dim, Direction, Edges, Sides, Style};
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::{scroll, Color};

use super::shader_cards::{column, grown, pane, put, rise, ruled, shown, tabular, words, CardLink, OptionsGroup};
use super::shader_option_panels::{self as panels, Which};
use crate::views::app::Cx;
use crate::views::components::ui::controls::{SegmentProps, SegmentedControl, Toggle, ToggleProps};
use crate::views::components::ui::panels::{CardProps, SettingCard};
use crate::views::components::ui::select::{Select, SelectProps};
use crate::views::components::ui::{flow, plain_text};
use crate::views::data::settings_defaults::default_value;
use crate::views::lib::format::fmt_bytes;
use crate::views::lib::hooks;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::ipc_shaders::{sync_shared_shaders, ShaderBackground, ShaderOverview, ShaderVendor};
use crate::views::lib::shaders::{background_mode_of, BACKGROUND_MODES, BEFORE_LAUNCH_MODES};
use crate::views::lib::shaders_cache::{
    cache_size_options, cache_size_value, cloud_line, offers_check_now, record_limit_text, share_upload_key,
    sharing_trouble, RECORD_LIMITS_MB,
};
use crate::views::store::settings_store;
use crate::views::store::shader_store::master;
use crate::views::store::Changed;
use crate::views::theme::{self, white};

const SCROLL_MARGIN: f32 = 16.0;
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
enum Shape {
    Toggle,
    Segments,
    Select,
    Text,
    Hidden,
}

#[derive(Clone, Debug, PartialEq)]
struct Model {
    shape: Shape,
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
        shape: Shape::Toggle,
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
        Opt::BeforeLaunch => Model { shape: Shape::Segments, options: segment_options(opt), ..base },
        Opt::Background => {
            let value = background_mode_of(Some(&base.value)).as_str().to_string();
            Model { shape: Shape::Segments, options: segment_options(opt), value, ..base }
        }
        Opt::Threads | Opt::BackgroundThreads => {
            let max = overview.threads.max;
            let value = thread_value(number_of(cx, opt.key()), max);
            Model { shape: Shape::Select, options: thread_options(max), value, ..base }
        }
        Opt::Memory => {
            let (saved, max) = (number_of(cx, opt.key()), overview.memory.max);
            Model { shape: Shape::Select, options: memory_options(max, saved), value: memory_value(saved, max), ..base }
        }
        Opt::RecordLimit => {
            let saved = number_of(cx, opt.key());
            Model { shape: Shape::Select, options: record_limits(saved), value: saved.to_string(), ..base }
        }
        Opt::CacheSize => cache_model(cx, base, overview),
        Opt::Cleanup => {
            let note = panels::heard(cx, Which::Cleanup);
            let kept = overview.cleanup.as_ref().is_some_and(|cleanup| cleanup.kept);
            let shape = if shows_cleanup(overview) { Shape::Toggle } else { Shape::Hidden };
            let value = note.asked.clone().unwrap_or_else(|| kept.to_string());
            let description = if note.message.is_empty() { base.description.clone() } else { note.message };
            Model { shape, value, description, disabled: note.busy, ..base }
        }
    }
}

// Works out the cache size row from the card's cache, with the last message when applying.
fn cache_model(cx: &mut Cx, base: Model, overview: &ShaderOverview) -> Model {
    let size = |bytes: f64| [("size", Arg::Text(fmt_bytes(bytes)))];
    match cache_shape(overview) {
        CacheShape::Fixed(bytes) => Model {
            shape: Shape::Text,
            value: fmt_bytes(bytes),
            description: t("shaders.options.cacheSize.fixed"),
            ..base
        },
        CacheShape::PerGame(bytes) => Model {
            shape: Shape::Text,
            value: tv("shaders.cache.perGame", &size(bytes)),
            description: t("shaders.options.cacheSize.perGame"),
            ..base
        },
        CacheShape::Choose => {
            let note = panels::heard(cx, Which::Cache);
            let value = note.asked.clone().unwrap_or_else(|| cache_size_value(overview.cache.limit.as_ref()));
            let description = if note.message.is_empty() { base.description.clone() } else { note.message };
            Model {
                shape: Shape::Select,
                options: cache_size_options(&value),
                value,
                description,
                disabled: note.busy,
                ..base
            }
        }
        CacheShape::Hidden => Model { shape: Shape::Hidden, ..base },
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
    shape: Shape,
}

impl Row {
    // Plants an empty, hidden row with its setting card.
    fn plant(cx: &mut Cx, parent: NodeId, opt: Opt) -> Option<Row> {
        let wrap =
            cx.scene().map(|scene| put(scene, parent, Content::Box(rule_top(false)), wrap_style(false, false)))?;
        let card = SettingCard::plant(cx, wrap, CardProps::default());
        Some(Row { opt, wrap, card, control: Control::None, shape: Shape::Hidden })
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
            Shape::Toggle => Control::Toggle(Toggle::plant(cx, parent, ToggleProps::default())),
            Shape::Segments => Control::Segments(SegmentedControl::plant(cx, parent, SegmentProps::default())),
            Shape::Select => Control::Select(Select::plant(cx, parent, SelectProps::default())),
            Shape::Text => {
                cx.scene().map_or(Control::None, |scene| Control::Text(put(scene, parent, plain_text(), flow())))
            }
            Shape::Hidden => Control::None,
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
            scene.set_style(self.wrap, wrap_style(ruled_top, model.shape != Shape::Hidden));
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
        let line = cloud_line(&cloud, hooks::now(cx.ui));
        self.check.set(cx, &t("shaders.cloud.checkNow"));
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_style(self.node, line_style(sharing_trouble(&cloud)));
        let mut look = words(&tv(line.key, &line.vars), 12.5, 400, white(0.6));
        (look.wrap, look.line_height) = (Some(100_000.0), theme::LEADING_SNUG);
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
    scene.set_clip(pane, Clip::Rounded(Corners::all(theme::RADIUS_UI)));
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
        panels::begin(cx);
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
                let visible = model.shape != Shape::Hidden;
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
        let mut took = panels::expire(cx, event);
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
            Opt::CacheSize => panels::apply_cache_size(cx, &value),
            Opt::Cleanup => panels::apply_cleanup(cx, value == "true"),
            _ => settings_store::set(cx, opt.key(), &value),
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

#[cfg(test)]
mod tests;
