// ------------ Settings Page ------------
// The Settings tab with its tab strip, the chosen tab fading in underneath, the setting groups drawn from the settings
// table, the slots the other settings screens fill, and the game banner at the top of the Games tab.

mod game_banner;

use std::time::Duration;

use peebify_ui::event::{Access, Event, Focus, Hit, Input, Role};
use peebify_ui::look::{Align, Border, BoxLook, Content, Dim, Direction, Edges, Position, Sides, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{self, Axis, Bar, ScrollLook};
use peebify_ui::{focus, window, Rect};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_HOME, VK_LEFT, VK_RIGHT};

pub use game_banner::{banner_look, banner_shade, game_sources, sources, GameBanner};

use super::about_credits;
use super::appearance_editors::{GameArtwork, GameColorsCard, HomeScreenGroup};
use super::game_maintenance::GameMaintenance;
use super::game_storage::{self, GameStorage};
use super::launcher_tab::LauncherTab;
use super::library_panel::LibraryPanel;
use super::overlay_panel::OverlayPanel;
use super::setting_row::SettingRow;
use crate::views::app::Cx;
use crate::views::components::shaders::shaders_tab::ShadersTab;
use crate::views::components::ui::panels::{GroupProps, SettingsGroup};
use crate::views::components::ui::{activated, flow, ink_to, label, plain_box, plain_text, plant_icon, plate};
use crate::views::components::ui::{pressable, Icon, Ink};
use crate::views::data::settings::{self, Setting, SettingsCategory, SETTINGS_SECTIONS};
use crate::views::lib::i18n::t;
use crate::views::lib::icons;
use crate::views::lib::motion::{fade, FADE_MS, SPRING_THUMB};
use crate::views::lib::page_preload::warm_appearance;
use crate::views::store::{session_ui_store, Changed};
use crate::views::theme::{self, white, SETTINGS_LIBRARY};

const HOME_GROUP: &str = "settings.groups.homeScreen";
const SIDEBAR_GROUP: &str = "settings.groups.sidebar";
const SIDEBAR_HINT: &str = "settings.appearance.sidebarHint";
const CONTENT_MAX: f32 = 1260.0;
const SECTION_GAP: f32 = 28.0;
const ENTER_LAG_MS: u64 = 30;
const LIBRARY_WIDE: f32 = 292.0;
const LIBRARY_NARROW: f32 = 240.0;
const SCROLL: ScrollLook = ScrollLook { axis: Axis::Vertical, bar: Bar::Hover(6.0), fade: 0.0, contain: true };
const TAB_INK: Ink = Ink { rest: white(0.6), hover: white(0.8) };

// Tells whether every part must see the event, which holds for focus moves and frames.
pub fn everyone(event: &Event) -> bool {
    matches!(event, Event::Focus { .. } | Event::Frame(_))
}

// ------------ Slots ------------
// Where the other settings screens go. This page plants a holder for each where the web puts the component, and
// `part_for` plants the screen that fills it.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Overlay,
    HomeScreen,
    Artwork,
    Colors,
    Library,
    Storage,
    Maintenance,
}

pub enum Part {
    Overlay(OverlayPanel),
    HomeScreen(HomeScreenGroup),
    Artwork(GameArtwork),
    Colors(GameColorsCard),
    Library(LibraryPanel),
    Storage(GameStorage),
    Maintenance(GameMaintenance),
}

impl Part {
    // Returns the stores whose changes the part in this slot redraws for.
    fn reads(&self) -> Changed {
        match self {
            Part::Overlay(_) => OverlayPanel::reads(),
            Part::HomeScreen(_) => HomeScreenGroup::reads(),
            Part::Artwork(_) => GameArtwork::reads(),
            Part::Colors(_) => GameColorsCard::reads(),
            Part::Library(_) => LibraryPanel::reads(),
            Part::Storage(_) => GameStorage::reads(),
            Part::Maintenance(_) => GameMaintenance::reads(),
        }
    }

    // Passes the change to the part, skipping it when none of its stores changed.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(self.reads()) {
            return;
        }
        match self {
            Part::Overlay(part) => part.update(cx, changed),
            Part::HomeScreen(part) => part.update(cx, changed),
            Part::Artwork(part) => part.update(cx, changed),
            Part::Colors(part) => part.update(cx, changed),
            Part::Library(part) => part.update(cx, changed),
            Part::Storage(part) => part.update(cx, changed),
            Part::Maintenance(part) => part.update(cx, changed),
        }
    }

    // Passes the event to the part and tells whether it took it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match self {
            Part::Overlay(part) => part.event(cx, event),
            Part::HomeScreen(part) => part.event(cx, event),
            Part::Artwork(part) => part.event(cx, event),
            Part::Colors(part) => part.event(cx, event),
            Part::Library(part) => part.event(cx, event),
            Part::Storage(part) => part.event(cx, event),
            Part::Maintenance(part) => part.event(cx, event),
        }
    }

    // Removes the part from the scene.
    pub fn remove(self, cx: &mut Cx) {
        match self {
            Part::Overlay(part) => part.remove(cx),
            Part::HomeScreen(part) => part.remove(cx),
            Part::Artwork(part) => part.remove(cx),
            Part::Colors(part) => part.remove(cx),
            Part::Library(part) => part.remove(cx),
            Part::Storage(part) => part.remove(cx),
            Part::Maintenance(part) => part.remove(cx),
        }
    }
}

// Plants the settings screen that fills the slot.
fn part_for(cx: &mut Cx, slot: Slot, parent: NodeId) -> Part {
    match slot {
        Slot::Overlay => Part::Overlay(OverlayPanel::plant(cx, parent)),
        Slot::HomeScreen => Part::HomeScreen(HomeScreenGroup::plant(cx, parent)),
        Slot::Artwork => Part::Artwork(GameArtwork::plant(cx, parent)),
        Slot::Colors => Part::Colors(GameColorsCard::plant(cx, parent)),
        Slot::Library => Part::Library(LibraryPanel::plant(cx, parent)),
        Slot::Storage => Part::Storage(GameStorage::plant(cx, parent)),
        Slot::Maintenance => Part::Maintenance(GameMaintenance::plant(cx, parent)),
    }
}

// Returns a column style with the given gap between children.
fn stack(gap: f32) -> Style {
    Style { direction: Direction::Column, gap: (0.0, gap), ..flow() }
}

// Plants a holder column in the parent and the slot's screen inside it.
fn hold(cx: &mut Cx, parent: NodeId, slot: Slot) -> Part {
    let node = cx.scene().map_or(parent, |scene| {
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, stack(SECTION_GAP));
        node
    });
    part_for(cx, slot, node)
}

// ------------ Setting Groups ------------
// A tab's settings in table order, one box per run of rows sharing a group, its heading the group's name.

// Splits a tab's settings into runs of rows that share a group, in table order.
pub fn grouped(settings: &'static [Setting]) -> Vec<(Option<&'static str>, Vec<&'static Setting>)> {
    let mut out: Vec<(Option<&'static str>, Vec<&'static Setting>)> = Vec::new();
    for setting in settings {
        match out.last_mut() {
            Some((name, items)) if *name == setting.group => items.push(setting),
            _ => out.push((setting.group, vec![setting])),
        }
    }
    out
}

struct Group {
    name: Option<&'static str>,
    hint: Option<&'static str>,
    view: SettingsGroup,
    rows: Vec<SettingRow>,
}

// Returns the group box's translated heading and hint.
fn group_props(group: &Group) -> GroupProps {
    GroupProps { label: group.name.map(t), hint: group.hint.map(t) }
}

pub struct Groups {
    groups: Vec<Group>,
}

impl Groups {
    // Plants a box for each included group of the settings table with its rows.
    pub fn plant(
        cx: &mut Cx,
        parent: NodeId,
        settings: &'static [Setting],
        include: impl Fn(Option<&str>) -> bool,
        hint: Option<&'static str>,
    ) -> Groups {
        let mut groups = Vec::new();
        for (name, items) in grouped(settings).into_iter().filter(|(name, _)| include(*name)) {
            let mut group = Group {
                name,
                hint,
                view: SettingsGroup::plant(cx, parent, GroupProps::default()),
                rows: Vec::new(),
            };
            group.view.set(cx, group_props(&group));
            let body = group.view.body.node;
            for setting in items {
                group.rows.push(SettingRow::plant(cx, body, setting));
            }
            groups.push(group);
        }
        Groups { groups }
    }

    // Redraws each group's heading when the language changes and its rows when settings change.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        for group in &mut self.groups {
            if changed.meets(Changed::LANGUAGE) {
                let props = group_props(group);
                group.view.set(cx, props);
            }
            if changed.meets(SettingRow::reads()) {
                for row in &mut group.rows {
                    row.update(cx);
                }
            }
        }
    }

    // Hands an event to every row in turn and tells whether one took it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let all = everyone(event);
        let mut took = false;
        for row in self.groups.iter_mut().flat_map(|group| group.rows.iter_mut()) {
            took |= row.event(cx, event);
            if took && !all {
                return true;
            }
        }
        took
    }

    // Removes every row and group box from the scene.
    pub fn remove(self, cx: &mut Cx) {
        for group in self.groups {
            for row in group.rows {
                row.remove(cx);
            }
            group.view.remove(cx);
        }
    }
}

// ------------ Tab Strip ------------
// The row of tabs at the top of Settings, from the settings table, with an underline that slides on the thumb spring.
// The underline lands without moving the first time, and the arrows, Home and End pick tabs as they move.

// Returns an absolutely placed style with the given inset and size.
fn absolute(inset: Edges<Dim>, size: (Dim, Dim)) -> Style {
    Style { position: Position::Absolute, inset, size, ..Style::default() }
}

// Returns the tab an arrow, Home or End key moves to, wrapping at the ends.
pub fn tab_key_target(vk: u16, index: usize, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    match vk {
        vk if vk == VK_RIGHT => Some(if index >= last { 0 } else { index + 1 }),
        vk if vk == VK_LEFT => Some(if index == 0 || index > last { last } else { index - 1 }),
        vk if vk == VK_HOME => Some(0),
        vk if vk == VK_END => Some(last),
        _ => None,
    }
}

// Returns the settings sections that have a tab, in table order.
pub fn tabs() -> Vec<(SettingsCategory, settings::Tab)> {
    SETTINGS_SECTIONS.iter().filter_map(|section| section.tab.map(|tab| (section.category, tab))).collect()
}

struct TabButton {
    cat: SettingsCategory,
    label_key: &'static str,
    node: NodeId,
    icon: Option<(&'static [&'static str], NodeId)>,
    text: NodeId,
    rect: Option<Rect>,
    hovered: bool,
}

struct TabStrip {
    node: NodeId,
    tabs: Vec<TabButton>,
    underline: Option<NodeId>,
    width: Option<f32>,
    edges: Option<(f32, f32)>,
    active: SettingsCategory,
}

// Returns the underline's left and right insets under a tab.
fn underline_edges(tab: Rect, strip: f32) -> (f32, f32) {
    (tab.x, tab.x + tab.w - strip)
}

impl TabStrip {
    // Plants the tab strip with a button for each tab and shades them.
    fn plant(scene: &mut Scene, parent: NodeId, active: SettingsCategory) -> TabStrip {
        let sides = Sides { top: false, right: false, bottom: true, left: false };
        let rule = BoxLook {
            border: Some(Border { width: 1.0, color: white(0.08), sides, dashed: false }),
            ..BoxLook::default()
        };
        let node = scene.add(parent, Content::Box(rule));
        let padding = Edges { bottom: 1.0, ..Edges::all(0.0) };
        scene.set_style(node, Style { align: Align::Center, gap: (4.0, 0.0), padding, ..flow() });
        scene.set_input(node, Input { focus: Focus::Group, ..Input::default() });
        scene.set_access(node, Access::new(Role::TabList, ""));
        scene.watch_size(node, true);
        let mut buttons = Vec::new();
        for (cat, tab) in tabs() {
            let button = scene.add(node, plain_box());
            let padding = Edges { top: 9.0, right: 14.0, bottom: 11.0, left: 14.0 };
            scene.set_style(button, Style { align: Align::Center, gap: (7.0, 0.0), padding, shrink: 0.0, ..flow() });
            scene.set_input(button, pressable(Focus::Item, false));
            scene.watch_size(button, true);
            let icon = icons::lucide(tab.icon).map(|shape| {
                let icon = plant_icon(scene, button, Icon { shape, size: 16.0, spin: false }, white(1.0));
                (shape, icon)
            });
            let text = scene.add(button, plain_text());
            scene.set_style(text, flow());
            buttons.push(TabButton { cat, label_key: tab.label, node: button, icon, text, rect: None, hovered: false });
        }
        let strip = TabStrip { node, tabs: buttons, underline: None, width: None, edges: None, active };
        for at in 0..strip.tabs.len() {
            strip.shade(scene, at);
        }
        strip
    }

    // Draws a tab's words, icon and accessible state for whether it is picked or hovered.
    fn shade(&self, scene: &mut Scene, at: usize) {
        let Some(tab) = self.tabs.get(at) else {
            return;
        };
        let on = tab.cat == self.active;
        let ink = if on { Ink::fixed(white(1.0)) } else { TAB_INK };
        let color = ink.drawn(tab.hovered);
        let words = t(tab.label_key);
        let font = theme::sans(13.0, if on { 600 } else { 500 });
        scene.set_content(tab.text, Content::Text(label(&words, font, color)));
        if let Some((shape, icon)) = tab.icon {
            scene.set_content(icon, Content::Path(crate::views::components::ui::glyph(shape, color)));
        }
        let position = Some((at + 1, self.tabs.len()));
        scene.set_access(tab.node, Access { selected: Some(on), position, ..Access::new(Role::Tab, &words) });
        ink_to(scene, tab.node, ink, tab.hovered);
    }

    // Marks the tab as picked, shades every tab and moves the underline.
    fn pick(&mut self, scene: &mut Scene, cat: SettingsCategory) {
        if cat == self.active {
            return;
        }
        self.active = cat;
        for at in 0..self.tabs.len() {
            self.shade(scene, at);
        }
        self.aim(scene);
    }

    // Slides the underline under the picked tab, planting it in place the first time.
    fn aim(&mut self, scene: &mut Scene) {
        let target = self.tabs.iter().find(|tab| tab.cat == self.active).and_then(|tab| tab.rect).zip(self.width);
        let Some((rect, width)) = target else {
            if let Some(underline) = self.underline.take() {
                scene.remove(underline);
            }
            self.edges = None;
            return;
        };
        let to = underline_edges(rect, width);
        match (self.underline, self.edges) {
            (Some(underline), Some(from)) if from != to => {
                scene.animate(underline, &[(Property::EdgeLeft, to.0), (Property::EdgeRight, to.1)], SPRING_THUMB);
            }
            (Some(_), _) => {}
            (None, _) => {
                let underline = scene.add(self.node, Content::Box(plate(white(1.0), None, 0.0)));
                let inset = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(0.0), left: Dim::Px(0.0) };
                scene.set_style(underline, absolute(inset, (Dim::Auto, Dim::Px(2.0))));
                scene.set_input(underline, Input { hit: Hit::None, ..Input::default() });
                scene.set(underline, Property::EdgeLeft, to.0);
                scene.set(underline, Property::EdgeRight, to.1);
                self.underline = Some(underline);
            }
        }
        self.edges = Some(to);
    }

    // Tracks tab sizes and hover and returns the tab picked by click, keyboard focus or arrow keys.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> (bool, Option<SettingsCategory>) {
        match event {
            Event::Sized { node, rect } => {
                if *node == self.node {
                    self.width = Some(rect.w);
                } else if let Some(tab) = self.tabs.iter_mut().find(|tab| tab.node == *node) {
                    tab.rect = Some(*rect);
                } else {
                    return (false, None);
                }
                if let Some(scene) = cx.scene() {
                    self.aim(scene);
                }
                (true, None)
            }
            Event::Hover { node, on } => {
                let Some(at) = self.tabs.iter().position(|tab| tab.node == *node) else {
                    return (false, None);
                };
                self.tabs[at].hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene, at);
                }
                (true, None)
            }
            Event::Focus { node: Some(node), keyboard: true } => {
                (false, self.tabs.iter().find(|tab| tab.node == *node && tab.cat != self.active).map(|tab| tab.cat))
            }
            Event::Key(key) if key.down => {
                let Some(scene) = cx.scene() else {
                    return (false, None);
                };
                let focused = focus::focused(scene);
                let Some(at) = self.tabs.iter().position(|tab| Some(tab.node) == focused) else {
                    return (false, None);
                };
                let Some(next) = tab_key_target(key.vk, at, self.tabs.len()) else {
                    return (false, None);
                };
                focus::focus(scene, Some(self.tabs[next].node), true);
                (true, Some(self.tabs[next].cat))
            }
            _ => match self.tabs.iter().find(|tab| activated(cx, tab.node, event)) {
                Some(tab) => (true, Some(tab.cat)),
                None => (false, None),
            },
        }
    }

    // Redraws every tab's words, for a language change.
    fn relabel(&self, scene: &mut Scene) {
        for at in 0..self.tabs.len() {
            self.shade(scene, at);
        }
    }

    // Returns the tab button for the category.
    fn tab_of(&self, cat: SettingsCategory) -> Option<NodeId> {
        self.tabs.iter().find(|tab| tab.cat == cat).map(|tab| tab.node)
    }
}

// ------------ Tab Panels ------------
// Each tab is centred up to 1,260 px, and Overlay, Launcher, Appearance and Games add their own pieces.
// Shaders fills the whole area under the strip instead of scrolling, since its options scroll on their own.

struct Panel {
    cat: SettingsCategory,
    node: NodeId,
    groups: Vec<Groups>,
    parts: Vec<Part>,
    banner: Option<GameBanner>,
    library: Option<NodeId>,
    launcher: Option<LauncherTab>,
    shaders: Option<ShadersTab>,
}

// Returns the library column's width, narrower when the window is at 1,100 px or below.
pub fn library_width(window: f32) -> f32 {
    if window <= SETTINGS_LIBRARY {
        LIBRARY_NARROW
    } else {
        LIBRARY_WIDE
    }
}

impl Panel {
    // Plants what the tab shows in its centred column, or the Shaders tab over the whole area.
    fn plant(cx: &mut Cx, (parent, area): (NodeId, NodeId), cat: SettingsCategory, width: f32) -> Panel {
        if cat == SettingsCategory::Shaders {
            return Panel::plant_shaders(cx, area);
        }
        let section = settings::section(cat);
        let (node, column) = cx.scene().map_or((parent, parent), |scene| {
            let node = scene.add(parent, Content::Group);
            scene.set_style(node, Style { direction: Direction::Column, align: Align::Center, shrink: 0.0, ..flow() });
            let inner = scene.add(node, Content::Group);
            let style = Style {
                padding: Edges { bottom: 16.0, ..Edges::all(0.0) },
                size: (Dim::Pct(100.0), Dim::Auto),
                max: (Dim::Px(CONTENT_MAX), Dim::Auto),
                ..stack(SECTION_GAP)
            };
            scene.set_style(inner, style);
            (node, inner)
        });
        let mut panel = Panel {
            cat,
            node,
            groups: Vec::new(),
            parts: Vec::new(),
            banner: None,
            library: None,
            launcher: None,
            shaders: None,
        };
        let all = |_: Option<&str>| true;
        match cat {
            SettingsCategory::Overlay => panel.parts.push(hold(cx, column, Slot::Overlay)),
            SettingsCategory::Launcher => panel.launcher = LauncherTab::plant(cx, column, section.settings, width),
            SettingsCategory::Appearance => {
                panel.parts.push(hold(cx, column, Slot::HomeScreen));
                let sidebar = |name: Option<&str>| name == Some(SIDEBAR_GROUP);
                panel.groups.push(Groups::plant(cx, column, section.settings, sidebar, Some(SIDEBAR_HINT)));
                panel.parts.push(hold(cx, column, Slot::Artwork));
                panel.parts.push(hold(cx, column, Slot::Colors));
                let rest = |name: Option<&str>| name != Some(HOME_GROUP) && name != Some(SIDEBAR_GROUP);
                panel.groups.push(Groups::plant(cx, column, section.settings, rest, None));
            }
            SettingsCategory::Games => panel.plant_games(cx, column, width),
            SettingsCategory::General | SettingsCategory::Shaders | SettingsCategory::Mods => {
                panel.groups.push(Groups::plant(cx, column, section.settings, all, None));
            }
        }
        panel
    }

    // Plants the Shaders tab over the whole area, logging and showing nothing when it fails.
    fn plant_shaders(cx: &mut Cx, area: NodeId) -> Panel {
        let node = cx.scene().map_or(area, |scene| {
            let node = scene.add(area, Content::Group);
            let filled = Edges::all(Dim::Px(0.0));
            scene.set_style(node, Style { position: Position::Absolute, inset: filled, ..Style::default() });
            node
        });
        let shaders = match ShadersTab::plant(cx, node) {
            Ok(tab) => Some(tab),
            Err(error) => {
                log::warn!("The Shaders tab could not be shown: {error}");
                None
            }
        };
        let cat = SettingsCategory::Shaders;
        let (groups, parts, banner, library, launcher) = (Vec::new(), Vec::new(), None, None, None);
        Panel { cat, node, groups, parts, banner, library, launcher, shaders }
    }

    // Plants the Games tab's banner over the library column and the storage and maintenance column.
    fn plant_games(&mut self, cx: &mut Cx, column: NodeId, width: f32) {
        self.banner = GameBanner::plant(cx, column);
        let Some(scene) = cx.scene() else {
            return;
        };
        let row = scene.add(column, Content::Group);
        scene.set_style(row, Style { align: Align::Start, gap: (SECTION_GAP, 0.0), ..flow() });
        let left = scene.add(row, Content::Group);
        let right = scene.add(row, Content::Group);
        let min = (Dim::Px(0.0), Dim::Auto);
        scene.set_style(right, Style { grow: 1.0, basis: Dim::Pct(0.0), min, ..stack(SECTION_GAP) });
        self.library = Some(left);
        self.fit(cx, width);
        self.parts.push(hold(cx, left, Slot::Library));
        self.parts.push(hold(cx, right, Slot::Storage));
        self.parts.push(hold(cx, right, Slot::Maintenance));
    }

    // Sizes the library column and the launcher credits to the window width.
    fn fit(&mut self, cx: &mut Cx, width: f32) {
        if let (Some(left), Some(scene)) = (self.library, cx.scene()) {
            let side = Dim::Px(library_width(width));
            scene.set_style(left, Style { size: (side, Dim::Auto), shrink: 0.0, ..stack(0.0) });
        }
        if let Some(launcher) = self.launcher.as_mut() {
            launcher.fit(cx, width);
        }
    }

    // Lets the tab's groups, parts, banner, Launcher tab and Shaders tab redraw what the turn changed.
    fn update(&mut self, cx: &mut Cx, changed: Changed) {
        for groups in &mut self.groups {
            groups.update(cx, changed);
        }
        for part in &mut self.parts {
            part.update(cx, changed);
        }
        if let (true, Some(banner)) = (changed.meets(GameBanner::reads()), self.banner.as_mut()) {
            banner.update(cx, changed);
        }
        if let Some(launcher) = self.launcher.as_mut() {
            launcher.update(cx, changed);
        }
        if let Some(shaders) = self.shaders.as_mut() {
            shaders.update(cx, changed);
        }
    }

    // Hands an event to the tab's banner, groups, parts and tabs in turn, and tells whether one took it.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let all = everyone(event);
        let mut took = self.banner.as_mut().is_some_and(|banner| banner.event(cx, event));
        for groups in &mut self.groups {
            if took && !all {
                return true;
            }
            took |= groups.event(cx, event);
        }
        for part in &mut self.parts {
            if took && !all {
                return true;
            }
            took |= part.event(cx, event);
        }
        if !took || all {
            took |= self.launcher.as_mut().is_some_and(|launcher| launcher.event(cx, event));
        }
        if !took || all {
            took |= self.shaders.as_mut().is_some_and(|shaders| shaders.event(cx, event));
        }
        took
    }

    // Removes everything the tab planted from the scene.
    fn remove(self, cx: &mut Cx) {
        for groups in self.groups {
            groups.remove(cx);
        }
        for part in self.parts {
            part.remove(cx);
        }
        if let Some(banner) = self.banner {
            banner.remove(cx);
        }
        if let Some(launcher) = self.launcher {
            launcher.remove(cx);
        }
        if let Some(shaders) = self.shaders {
            shaders.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Page ------------
// The heading and tab strip over the scrolling panel, with the Shaders tab laid over that area.
// A new tab fades the old panel out over 120 ms before the new one fades in, and the first panel shows at once.

pub struct SettingsPage {
    pub node: NodeId,
    title: NodeId,
    strip: TabStrip,
    area: NodeId,
    scroll: NodeId,
    panel: Option<Panel>,
    leaving: Option<(u32, Panel)>,
    width: f32,
}

impl SettingsPage {
    // Returns the store changes the Settings page redraws for.
    pub fn reads() -> Changed {
        Changed::SETTINGS
            | Changed::SESSION
            | Changed::CUSTOMIZATION
            | Changed::LANGUAGE
            | Changed::MODS
            | Changed::REMOTE
            | Changed::UI
            | Changed::NOW
            | Changed::SHADERS
            | Changed::GAMES
    }

    // Plants the settings page with its heading, tab strip and the picked tab, warming its pictures first.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Result<SettingsPage, String> {
        let first = cx.stores.session.settings_game;
        let mut ids = vec![first];
        ids.extend(cx.stores.games.installed.iter().copied().filter(|id| *id != first));
        game_storage::preload(cx, &ids);
        about_credits::warm(cx);
        warm_appearance(cx);
        let active = cx.stores.session.settings_cat;
        let width = window::client(cx.ui, cx.window).w;
        let scene = cx.scene().ok_or_else(|| "the settings page has no window to draw in".to_string())?;
        let node = scene.add(parent, Content::Group);
        let filled = Edges::all(Dim::Px(0.0));
        scene.set_style(
            node,
            Style { position: Position::Absolute, inset: filled, direction: Direction::Column, ..Style::default() },
        );
        scene.watch_size(node, true);
        let top = scene.add(node, Content::Group);
        let padding = Edges { top: 24.0, right: 40.0, bottom: 0.0, left: 40.0 };
        scene.set_style(top, Style { direction: Direction::Column, padding, shrink: 0.0, ..flow() });
        let title = scene.add(top, plain_text());
        let margin = Edges { bottom: Dim::Px(16.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(title, Style { margin, ..flow() });
        let strip = TabStrip::plant(scene, top, active);
        let min = (Dim::Auto, Dim::Px(0.0));
        let area = scene.add(node, Content::Group);
        scene.set_style(area, Style { direction: Direction::Column, grow: 1.0, basis: Dim::Pct(0.0), min, ..flow() });
        let scroll = scene.add(area, Content::Scroll(SCROLL));
        let padding = Edges { top: 24.0, right: 40.0, bottom: 40.0, left: 40.0 };
        scene.set_style(
            scroll,
            Style { direction: Direction::Column, padding, grow: 1.0, basis: Dim::Pct(0.0), min, ..flow() },
        );
        let panel = Panel::plant(cx, (scroll, area), active, width);
        let mut page = SettingsPage { node, title, strip, area, scroll, panel: Some(panel), leaving: None, width };
        page.dress(cx);
        Ok(page)
    }

    // Relabels on a language change, picks the current tab and starts the switch when it changed.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if changed.meets(Changed::LANGUAGE) {
            self.dress(cx);
        }
        let cat = cx.stores.session.settings_cat;
        if let Some(scene) = cx.scene() {
            self.strip.pick(scene, cat);
        }
        if self.panel.as_ref().is_some_and(|panel| panel.cat != cat) {
            self.leave(cx);
        }
        if let Some(panel) = self.panel.as_mut() {
            panel.update(cx, changed);
        }
    }

    // Handles the switch timer, resizes and tab picks, then passes the event to the panel.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        match event {
            Event::Timer(id) if self.leaving.as_ref().is_some_and(|(timer, _)| timer == id) => {
                self.arrive(cx);
                return true;
            }
            Event::Sized { node, .. } if *node == self.node => {
                self.width = window::client(cx.ui, cx.window).w;
                let width = self.width;
                if let Some(panel) = self.panel.as_mut() {
                    panel.fit(cx, width);
                }
                return true;
            }
            _ => {}
        }
        let all = everyone(event);
        let (took, picked) = self.strip.event(cx, event);
        if let Some(cat) = picked {
            session_ui_store::set_settings_cat(cx.stores, cat);
        }
        if took && !all {
            return true;
        }
        took | self.panel.as_mut().is_some_and(|panel| panel.event(cx, event))
    }

    // Removes the shown panel, any leaving panel and the page.
    pub fn remove(mut self, cx: &mut Cx) {
        if let Some(panel) = self.panel.take() {
            panel.remove(cx);
        }
        if let Some((_, panel)) = self.leaving.take() {
            panel.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Draws the heading, relabels the tabs and names the panel after its tab.
    fn dress(&mut self, cx: &mut Cx) {
        let tab = self.panel.as_ref().and_then(|panel| self.strip.tab_of(panel.cat));
        let Some(scene) = cx.scene() else {
            return;
        };
        let mut title = label(&t("common.settings"), theme::display(24.0, 600), white(1.0));
        title.line_height = theme::LEADING_TIGHT;
        scene.set_content(self.title, Content::Text(title));
        self.strip.relabel(scene);
        scene.set_access(self.scroll, Access { labelled_by: tab, ..Access::new(Role::TabPanel, "") });
    }

    // Scrolls to the top and fades the old panel out, then sets a timer for the new one.
    fn leave(&mut self, cx: &mut Cx) {
        let Some(old) = self.panel.take() else {
            return;
        };
        let ms = FADE_MS;
        if let Some(scene) = cx.scene() {
            scroll::scroll_to(scene, self.scroll, 0.0, false);
            scene.set_input(old.node, Input { hit: Hit::None, ..Input::default() });
            scene.animate(old.node, &[(Property::Opacity, 0.0)], fade(ms));
        }
        let timer = cx.timer(Duration::from_millis(u64::from(ms) + ENTER_LAG_MS));
        self.leaving = Some((timer, old));
    }

    // Removes the old panel and fades in the one for the current tab.
    fn arrive(&mut self, cx: &mut Cx) {
        if let Some((_, old)) = self.leaving.take() {
            old.remove(cx);
        }
        let cat = cx.stores.session.settings_cat;
        let panel = Panel::plant(cx, (self.scroll, self.area), cat, self.width);
        if let Some(scene) = cx.scene() {
            scene.set(panel.node, Property::Opacity, 0.0);
            scene.animate(panel.node, &[(Property::Opacity, 1.0)], fade(FADE_MS));
        }
        self.panel = Some(panel);
        self.dress(cx);
    }

}

#[cfg(test)]
mod tests;
