// ------------ Settings ------------
// The Settings page and its tabs: the setting rows, Appearance and Overlay. The Games and Launcher tabs are in
// settings_games.rs.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use chrono::{Local, TimeZone};
use peebify_ui::event::{Access, Event, Focus, Hit, Input, Key, Role};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::glass::GlassLook;
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::look::{
    Align, Border, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Shadow,
    Sides, Style,
};
use peebify_ui::motion::reduced;
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::scroll::{self, Axis, Bar, ScrollLook};
use peebify_ui::spring::Motion;
use peebify_ui::stage::Stage;
use peebify_ui::{focus, window, Color, Rect};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_RIGHT};

use crate::views::actions::{media_look, warm_appearance};
use crate::views::app::{self, Cx, Screens};
use crate::views::assets::{
    self, css, fade, icon_src_for, list_in, list_out, wallpaper_for, Change, MediaSrc, X, ALERT_TRIANGLE, BELL,
    BRAND_DISCORD, BRAND_X, BRAND_YOUTUBE, CHECK, CHEVRON_DOWN, CHEVRON_UP, CLOCK_4, FADE_MS, FOLDER_OPEN, GAMEPAD_2,
    HOVER_MS, INFO, KEYBOARD, LAYOUT_TWEEN, LOADER_2, MESSAGE_CIRCLE, MIC, MINUS, NEWSPAPER, PLAY, REFRESH_CW,
    ROTATE_CCW, SETTINGS, SPRING_THUMB, SQUARE, USERS, USER_ROUND, VOLUME_2,
};
use crate::views::data::{
    self, game, game_color, is_game_color, section, setting, Choices, GameId, Kind, Setting, SettingOption,
    SettingsCategory, GAMES, SETTINGS_SECTIONS,
};
use crate::views::events::{accelerator_of, capture_hint, Keys, KeysProps, ShortcutCapture};
use crate::views::ipc::{
    audio_track_label, channel_label, choose_capture_folder, discord_clients, get_loader_settings, get_overlay_config,
    hotkey_label, open_capture_folder, open_logs_folder, reset_capture_folder, save_diagnostics, select_game_icon_file,
    select_wallpaper_file, set_loader_setting, set_overlay_hotkey, set_setting, toggled_audio_tracks,
    wipe_launcher_data, DiscordClient, LoaderSetting, LoaderSettingKind, MediaSlice, MediaType, OverlayAudioTrack,
    OverlayConfig,
};
use crate::views::layout::rail_nav;
use crate::views::menus::{
    ColorOut, ColorPopover, ColorProps, Fold, Hint, HintProps, Placement, Select, SelectProps, NARROW,
};
use crate::views::settings_games::{
    CardRow, Control, GameBanner, GameMaintenance, GameRegion, GameStorage, LauncherTab, LibraryPanel, Picked,
};
use crate::views::shaders::ShadersTab;
use crate::views::store::{
    self, set_game_icon, set_playtime_color, set_settings_game, set_wallpaper, Changed, Confirm, Held, Notice,
    NotifType, Stores, View,
};
use crate::views::text::{self, fmt_date, fmt_hm, now_ms, t, tv, Arg, DateParts};
use crate::views::widgets::{
    activated, flow, ink_to, label, lit, plain_box, plain_text, plant_icon, plate, pressable, ActionButton, BoxProps,
    ButtonProps, CardProps, CrossfadeMedia, CrossfadeProps, GroupBox, GroupLabel, GroupProps, Icon, Ink, LabelProps,
    MediaOut, SegmentProps, SegmentedControl, SettingCard, SettingsGroup, Toggle, ToggleProps,
};
use crate::views::{
    accent_grad, black, white, Recipe, ACCENT_B, LEADING_SNUG, RADIUS_KEY, RADIUS_SMALL, RADIUS_TILE, RADIUS_TINY,
    RADIUS_UI, RAIL, SETTINGS_LIBRARY, SHADOW_2XL, START,
};

// ------------ Settings Page ------------
// The settings page and its tabs.

// ------------ Settings Page ------------
// The Settings tab with its tab strip, the chosen tab fading in underneath, the setting groups drawn from the settings
// table, the slots the other settings screens fill, and the game banner at the top of the Games tab.

const DISCORD_ROW: &str = "discordAccount";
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
    Region,
    Storage,
    Maintenance,
}

pub enum Part {
    Overlay(OverlayPanel),
    HomeScreen(HomeScreenGroup),
    Artwork(GameArtwork),
    Colors(GameColorsCard),
    Library(LibraryPanel),
    Region(GameRegion),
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
            Part::Region(_) => GameRegion::reads(),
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
            Part::Region(part) => part.update(cx, changed),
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
            Part::Region(part) => part.event(cx, event),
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
            Part::Region(part) => part.remove(cx),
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
        Slot::Region => Part::Region(GameRegion::plant(cx, parent)),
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
// A tab's settings in table order, one box per run of rows sharing a group, its heading the group's name. The
// Discord account row is drawn here rather than by the generic row.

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

enum Row {
    Plain(SettingRow),
    Discord(DiscordAccountRow),
}

struct Group {
    name: Option<&'static str>,
    hint: Option<&'static str>,
    view: SettingsGroup,
    rows: Vec<Row>,
}

// Returns the group box's translated heading and hint.
fn group_props(group: &Group) -> GroupProps {
    GroupProps { label: group.name.map(t), hint: group.hint.map(t) }
}

pub struct Groups {
    groups: Vec<Group>,
}

impl Groups {
    // Plants a box for each included group with its rows, drawing the Discord account row itself.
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
                let row = if setting.id == DISCORD_ROW {
                    DiscordAccountRow::plant(cx, body, setting).map(Row::Discord)
                } else {
                    Some(Row::Plain(SettingRow::plant(cx, body, setting)))
                };
                group.rows.extend(row);
            }
            groups.push(group);
        }
        Groups { groups }
    }

    // Relabels the groups on a language change and redraws rows whose stores changed.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        for group in &mut self.groups {
            if changed.meets(Changed::LANGUAGE) {
                let props = group_props(group);
                group.view.set(cx, props);
            }
            for row in &mut group.rows {
                match row {
                    Row::Plain(row) if changed.meets(SettingRow::reads()) => row.update(cx),
                    Row::Discord(row) if changed.meets(DiscordAccountRow::reads()) => row.update(cx),
                    _ => {}
                }
            }
        }
    }

    // Offers the event to each row and stops at the first that takes it, unless every row must see it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let all = everyone(event);
        let mut took = false;
        for row in self.groups.iter_mut().flat_map(|group| group.rows.iter_mut()) {
            took |= match row {
                Row::Plain(row) => row.event(cx, event),
                Row::Discord(row) => row.event(cx, event),
            };
            if took && !all {
                return true;
            }
        }
        took
    }

    // Removes every row and group box.
    pub fn remove(self, cx: &mut Cx) {
        for group in self.groups {
            for row in group.rows {
                match row {
                    Row::Plain(row) => row.remove(cx),
                    Row::Discord(row) => row.remove(cx),
                }
            }
            group.view.remove(cx);
        }
    }

    // Returns the Discord account row when one of the groups holds it.
    fn discord(&mut self) -> Option<&mut DiscordAccountRow> {
        self.groups.iter_mut().flat_map(|group| group.rows.iter_mut()).find_map(|row| match row {
            Row::Discord(row) => Some(row),
            Row::Plain(_) => None,
        })
    }
}

// ------------ Tab Strip ------------
// The row of tabs at the top of Settings, from the settings table, with an underline that slides on the thumb spring.
// The underline lands without moving the first time, and the arrows, Home and End pick tabs as they move.

// Returns an absolutely placed style with the given inset and size.
pub(super) fn absolute(inset: Edges<Dim>, size: (Dim, Dim)) -> Style {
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
pub fn tabs() -> Vec<(SettingsCategory, data::Tab)> {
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
            let icon = assets::lucide(tab.icon).map(|shape| {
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
        let font = super::sans(13.0, if on { 600 } else { 500 });
        scene.set_content(tab.text, Content::Text(label(&words, font, color)));
        if let Some((shape, icon)) = tab.icon {
            scene.set_content(icon, Content::Path(crate::views::widgets::glyph(shape, color)));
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
        let section = data::section(cat);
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

    // Plants the Games tab's banner over the library column and the region, storage and maintenance column.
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
        self.parts.push(part_for(cx, Slot::Region, right));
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
        super::settings_games::preload(cx, &ids);
        super::settings_games::warm(cx);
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
            store::set_settings_cat(cx.stores, cat);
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
        let mut title = label(&t("common.settings"), super::display(24.0, 600), white(1.0));
        title.line_height = super::LEADING_TIGHT;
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

    // Returns the panel being shown, if any.
    fn panel(&mut self) -> Option<&mut Panel> {
        self.panel.as_mut()
    }
}

// ------------ Late Answers ------------
// Replies that arrive after a turn find their piece of the page through the window's screens.

// Finds the Discord account row on the open settings page, for replies that arrive later.
pub fn discord_row(screens: &mut Screens) -> Option<&mut DiscordAccountRow> {
    app::settings_page(screens)?.panel()?.groups.iter_mut().find_map(Groups::discord)
}

// ------------ Setting Rows ------------
// One settings row drawn from the settings table, the controls only settings rows use, and the Discord account
// row that picks where Rich Presence shows.

// ------------ Setting Row ------------
// One settings row drawn from the settings table, and the controls only settings rows use: the number field and the
// expander that opens to show more settings.

const NSFW: &str = "showNsfwMods";
const CLEAR_DATA: &str = "clearData";
const DRAFT_DIGITS: usize = 5;
const MEASURE: f32 = 56.0;
const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };
const CHEVRON_INK: Ink = Ink { rest: white(0.5), hover: white(1.0) };
const CHEVRON_MS: u32 = 200;
const FOCUS_LINE: f32 = 0.15 / 0.85;

// ------------ Row Rules ------------
// A row dims while its parent switch is off, its own rule holds, or for the NSFW mods row, while mods are off.
// A row marked to fold hides instead, and a value the list does not hold (from an older version) is still offered.

// Tells whether a switch setting is on, reading the value the other way for inverted ones.
pub fn setting_on(setting: &Setting, value: &str) -> bool {
    match setting.kind {
        Kind::Toggle { invert } => (value == "true") != invert,
        _ => false,
    }
}

// Returns the value to save for a switch turned on or off, flipped for inverted settings.
fn toggle_value(invert: bool, on: bool) -> &'static str {
    if on != invert {
        "true"
    } else {
        "false"
    }
}

// Tells whether the setting's parent switch exists and is not on.
fn parent_off<'a>(setting: &Setting, value_of: &impl Fn(&str) -> Option<&'a str>) -> bool {
    let parent = setting.parent.and_then(|id| data::setting(id).map(|found| (id, found)));
    parent.is_some_and(|(id, found)| matches!(found.kind, Kind::Toggle { .. }) && value_of(id) != Some("true"))
}

// Tells whether a row is dimmed by its parent, its own disable rule or mods being off for the NSFW row.
pub fn row_disabled<'a>(setting: &Setting, value_of: impl Fn(&str) -> Option<&'a str>, mods_enabled: bool) -> bool {
    parent_off(setting, &value_of) || setting.disabled(&value_of) || (setting.id == NSFW && !mods_enabled)
}

// Tells whether a folding row is hidden because its parent switch is off.
fn row_folded<'a>(setting: &Setting, value_of: impl Fn(&str) -> Option<&'a str>) -> bool {
    setting.folds && parent_off(setting, &value_of)
}

// Returns the options as value and translated label pairs.
fn listed(options: &[SettingOption]) -> Vec<(String, String)> {
    options.iter().map(|option| (option.value.to_string(), option.label.text())).collect()
}

// Returns a dropdown's choices, listing the system language first and then every shipped language.
fn choices(options: Choices) -> Vec<(String, String)> {
    match options {
        Choices::List(options) => listed(options),
        Choices::Languages { system } => {
            let shipped = text::languages().into_iter().map(|language| (language.code, language.name));
            listed(&[system]).into_iter().chain(shipped).collect()
        }
    }
}

// Adds the current value to the choices when the list does not hold it, with its unit beside it.
fn options_for(mut list: Vec<(String, String)>, current: &str, unit: Option<&str>) -> Vec<(String, String)> {
    if !current.is_empty() && !list.iter().any(|(value, _)| value == current) {
        let shown = unit.map_or_else(|| current.to_string(), |unit| format!("{current} {unit}"));
        list.push((current.to_string(), shown));
    }
    list
}

// ------------ Clearing Launcher Data ------------
// Clear data asks first, then shows a toast and a spinning button on every row until the backend is done. Only one
// clear runs at a time.

#[derive(Default)]
struct Wiping(bool);

// Tells whether a launcher data clear is running.
fn wiping(cx: &mut Cx<'_>) -> bool {
    cx.ui.slot::<Wiping>().0
}

// Records whether a data clear is running and marks the settings as changed so rows redraw.
fn set_wiping(cx: &mut Cx<'_>, on: bool) {
    cx.ui.slot::<Wiping>().0 = on;
    cx.stores.changed.insert(Changed::SETTINGS);
}

// Starts clearing launcher data with a toast, doing nothing while a clear is already running.
fn clear_launcher_data(cx: &mut Cx<'_>) {
    if wiping(cx) {
        return;
    }
    set_wiping(cx, true);
    let notice = Notice::new(NotifType::Info, t("settings.clearData.toastTitle"), t("settings.clearData.toastText"));
    cx.stores.notifications.toast(notice, now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
    wipe_launcher_data(cx, |cx, _, _| set_wiping(cx, false));
}

// Shows a toast once the diagnostics zip is saved; a failure is already told by the call.
fn tell_diagnostics_saved(cx: &mut Cx<'_>, saved: bool) {
    if !saved {
        return;
    }
    let (title, text) = (t("settings.diagnostics.savedTitle"), t("settings.diagnostics.savedText"));
    cx.stores.notifications.toast(Notice::new(NotifType::Success, title, text), now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// Runs a settings action button, asking for confirmation before clearing launcher data.
fn on_action(cx: &mut Cx<'_>, id: &str) {
    match id {
        "openLogs" => open_logs_folder(cx),
        "saveDiagnostics" => save_diagnostics(cx, |cx, _, saved| tell_diagnostics_saved(cx, saved)),
        CLEAR_DATA if !wiping(cx) => {
            let confirm = Confirm {
                title: t("settings.clearData.confirmTitle"),
                message: t("settings.clearData.confirmMessage"),
                confirm_label: Some(t("settings.items.clearData.button")),
                cancel_label: None,
                danger: true,
                on_confirm: Rc::new(|cx: &mut Cx<'_>, _: &mut Screens| clear_launcher_data(cx)),
            };
            store::open_confirm(cx.stores, confirm);
        }
        _ => {}
    }
}

// ------------ Row ------------
// Draws one setting as a card with its control and saves what is picked through the settings store.
// A new Interface size shows at once but saves only once its dropdown has closed, since saving rescales the window.

enum RowControl {
    Toggle(Toggle),
    Segmented(SegmentedControl),
    Select(Select),
    Number(NumberField),
    Action(ActionButton),
}

struct Drawn {
    card: CardProps,
    value: String,
    disabled: bool,
    busy: bool,
    folded: bool,
}

pub struct SettingRow {
    pub card: SettingCard,
    setting: &'static Setting,
    control: RowControl,
    fold: Option<Fold>,
    held: Option<Held>,
}

impl SettingRow {
    // Returns the stores whose changes redraw a settings row.
    pub fn reads() -> Changed {
        Changed::SETTINGS | Changed::MODS | Changed::LANGUAGE
    }

    // Plants the setting's card with the control for its kind, inside a fold when the row folds.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, setting: &'static Setting) -> SettingRow {
        let drawn = drawn(cx, setting);
        let fold = setting.folds.then(|| match cx.scene() {
            Some(scene) => Fold::plant(scene, parent),
            None => Fold::empty(parent),
        });
        let card = SettingCard::plant(cx, fold.as_ref().map_or(parent, |fold| fold.body), drawn.card.clone());
        let slot = card.control;
        let control = match setting.kind {
            Kind::Toggle { .. } => RowControl::Toggle(Toggle::plant(cx, slot, toggle_props(setting, &drawn))),
            Kind::Segmented { .. } => {
                RowControl::Segmented(SegmentedControl::plant(cx, slot, segment_props(setting, &drawn)))
            }
            Kind::Select { .. } => RowControl::Select(Select::plant(cx, slot, select_props(setting, &drawn))),
            Kind::Number { .. } => RowControl::Number(NumberField::plant(cx, slot, number_props(setting, &drawn))),
            Kind::Action { .. } => RowControl::Action(ActionButton::plant(cx, slot, button_props(setting, &drawn))),
        };
        let mut row = SettingRow { card, setting, control, fold, held: None };
        if let Some(fold) = row.fold.as_mut().filter(|_| !drawn.folded) {
            fold.set_now(cx, true);
        }
        row
    }

    // Redraws the card and control, opens or shuts the fold and saves a held value once its list has closed.
    pub fn update(&mut self, cx: &mut Cx<'_>) {
        let setting = self.setting;
        let drawn = drawn(cx, setting);
        self.card.set(cx, drawn.card.clone());
        match &mut self.control {
            RowControl::Toggle(toggle) => toggle.set(cx, toggle_props(setting, &drawn)),
            RowControl::Segmented(segments) => segments.set(cx, segment_props(setting, &drawn)),
            RowControl::Select(select) => select.set(cx, select_props(setting, &drawn)),
            RowControl::Number(number) => number.set(cx, number_props(setting, &drawn)),
            RowControl::Action(button) => button.set(cx, button_props(setting, &drawn)),
        }
        if let Some(fold) = self.fold.as_mut() {
            fold.go(cx, !drawn.folded);
        }
        self.save_held(cx);
    }

    // Saves what the control picked, holding a rescaling value while its list is still open.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        if let Some(fold) = self.fold.as_mut() {
            fold.event(cx, event);
        }
        let id = self.setting.id;
        let picked = match &mut self.control {
            RowControl::Toggle(toggle) => {
                let invert = matches!(self.setting.kind, Kind::Toggle { invert: true });
                toggle.event(cx, event).map(|on| toggle_value(invert, on).to_string())
            }
            RowControl::Segmented(segments) => segments.event(cx, event),
            RowControl::Select(select) => select.event(cx, event),
            RowControl::Number(number) => number.event(cx, event),
            RowControl::Action(button) => {
                let pressed = button.event(cx, event).is_some();
                if pressed {
                    on_action(cx, id);
                }
                return pressed;
            }
        };
        let Some(value) = picked else {
            self.save_held(cx);
            return false;
        };
        let pouring = self.list_shown();
        if pouring && (self.held.is_some() || store::rescales(cx.stores, id, &value)) {
            self.held = Some(store::hold(cx, id, &value));
        } else {
            store::set(cx, id, &value);
        }
        !matches!(event, Event::Focus { .. })
    }

    // Removes the control, the card and the fold, saving any value still held.
    pub fn remove(self, cx: &mut Cx<'_>) {
        match self.control {
            RowControl::Toggle(toggle) => toggle.remove(cx),
            RowControl::Segmented(segments) => segments.remove(cx),
            RowControl::Select(select) => select.remove(cx),
            RowControl::Number(number) => number.remove(cx),
            RowControl::Action(button) => button.remove(cx),
        }
        if let Some(held) = self.held {
            store::save(cx, held);
        }
        self.card.remove(cx);
        if let Some(mut fold) = self.fold {
            fold.stop(cx);
            if let Some(scene) = cx.scene() {
                scene.remove(fold.clip);
            }
        }
    }

    // Tells whether the row's dropdown list is open.
    fn list_shown(&self) -> bool {
        matches!(&self.control, RowControl::Select(select) if select.list_shown())
    }

    // Saves the held value once the dropdown list has closed.
    fn save_held(&mut self, cx: &mut Cx<'_>) {
        if self.list_shown() {
            return;
        }
        if let Some(held) = self.held.take() {
            store::save(cx, held);
        }
    }
}

// Works out the row's card, current value, dimming, busy and folded state from the stores.
fn drawn(cx: &mut Cx<'_>, setting: &Setting) -> Drawn {
    let busy = setting.id == CLEAR_DATA && wiping(cx);
    let stores: &Stores = cx.stores;
    let values = &stores.settings.values;
    let disabled = row_disabled(setting, |id| values.get(id).map(String::as_str), stores.mods.master_enabled);
    let folded = row_folded(setting, |id| values.get(id).map(String::as_str));
    let card = CardProps {
        title: setting.title.text(),
        description: Some(t(setting.description)),
        icon: assets::lucide(setting.icon).map(|shape| Icon { shape, size: 18.0, spin: false }),
        disabled,
        danger: false,
        nested: setting.indent,
        compact: false,
    };
    Drawn { card, value: stores.settings.value(setting.id).to_string(), disabled, busy, folded }
}

// Returns the switch's settings from the row's value and dimming.
fn toggle_props(setting: &Setting, drawn: &Drawn) -> ToggleProps {
    let checked = setting_on(setting, &drawn.value);
    ToggleProps { checked, disabled: drawn.disabled, aria: Some(drawn.card.title.clone()), compact: false }
}

// Returns the segmented control's settings, keeping a value the options do not hold.
fn segment_props(setting: &Setting, drawn: &Drawn) -> SegmentProps {
    let (options, width) = match setting.kind {
        Kind::Segmented { options, width } => (options_for(listed(options), &drawn.value, None), width),
        _ => (Vec::new(), None),
    };
    let (value, disabled, aria) = (drawn.value.clone(), drawn.disabled, Some(drawn.card.title.clone()));
    SegmentProps { options, value, width, disabled, aria, compact: false }
}

// Returns the dropdown's settings, keeping a value the choices do not hold.
fn select_props(setting: &Setting, drawn: &Drawn) -> SelectProps {
    let options = match setting.kind {
        Kind::Select { options, unit } => options_for(choices(options), &drawn.value, unit),
        _ => Vec::new(),
    };
    SelectProps { value: drawn.value.clone(), options, disabled: drawn.disabled, aria: Some(drawn.card.title.clone()) }
}

// Returns the number field's settings with the setting's range and unit.
fn number_props(setting: &Setting, drawn: &Drawn) -> NumberProps {
    let (min, max, unit) = match setting.kind {
        Kind::Number { min, max, unit } => (min, max, unit.to_string()),
        _ => (0, 0, String::new()),
    };
    let (value, disabled, aria) = (drawn.value.clone(), drawn.disabled, Some(drawn.card.title.clone()));
    NumberProps { value, min, max, unit, zero_label: String::new(), disabled, aria }
}

// Returns the action button's settings, showing a spinner and Clearing while data is being cleared.
fn button_props(setting: &Setting, drawn: &Drawn) -> ButtonProps {
    let button = match setting.kind {
        Kind::Action { button, .. } => button.text(),
        _ => String::new(),
    };
    let label = if drawn.busy { t("settings.clearData.clearing") } else { button };
    let icon = drawn.busy.then_some(Icon { shape: LOADER_2, size: 15.0, spin: !reduced() });
    ButtonProps { label, icon, disabled: drawn.busy, ..ButtonProps::default() }
}

// ------------ Number Field ------------
// A number box with a unit label, applied on leaving it or Enter and clamped to the allowed range.
// Empty means off where the box has a zero label, and 0 or anything not a number shows as an empty box.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NumberProps {
    pub value: String,
    pub min: u32,
    pub max: u32,
    pub unit: String,
    pub zero_label: String,
    pub disabled: bool,
    pub aria: Option<String>,
}

// Returns the value as the box shows it, empty for zero or anything not a whole number.
pub fn shown_number(value: &str) -> String {
    let number = !value.is_empty() && value.chars().all(|c| c.is_ascii_digit());
    if value == "0" || !number {
        String::new()
    } else {
        value.to_string()
    }
}

// Returns what the box shows after leaving it and the value to save, or nothing when unchanged.
pub fn committed(draft: &str, value: &str, min: u32, max: u32, zero_label: &str) -> (String, Option<String>) {
    let typed = draft.parse::<u64>().ok();
    if draft.is_empty() && zero_label.is_empty() {
        return (shown_number(value), None);
    }
    if draft.is_empty() || (!zero_label.is_empty() && typed == Some(0)) {
        return (String::new(), (value != "0").then(|| "0".to_string()));
    }
    let clamped = typed.unwrap_or(0).clamp(u64::from(min), u64::from(max.max(min))).to_string();
    let change = (clamped != value).then(|| clamped.clone());
    (clamped, change)
}

// Returns the number box's dark frame.
fn number_frame() -> BoxLook {
    plate(black(0.3), Some((white(0.15), false)), RADIUS_UI)
}

// Returns the focus ring that fades in over the number box.
fn number_ring() -> BoxLook {
    plate(white(0.0), Some((white(FOCUS_LINE), false)), RADIUS_UI)
}

// Returns the digits-only field look, showing the zero label as its placeholder.
fn number_look(zero_label: &str) -> FieldLook {
    FieldLook {
        text: label("", super::sans(13.0, 500), white(1.0)),
        placeholder: zero_label.to_string(),
        placeholder_color: white(0.45),
        caret: white(1.0),
        selection: SELECTION,
        mask: false,
        max_len: Some(DRAFT_DIGITS),
        digits: true,
        hidden: false,
    }
}

pub struct NumberField {
    pub node: NodeId,
    ring: NodeId,
    field: NodeId,
    unit: NodeId,
    props: NumberProps,
    draft: String,
    focused: bool,
}

impl NumberField {
    // Plants the number box with its focus ring, field and unit label.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, props: NumberProps) -> NumberField {
        let draft = shown_number(&props.value);
        let Some(scene) = cx.scene() else {
            let (node, ring, field, unit) = (parent, parent, parent, parent);
            return NumberField { node, ring, field, unit, props, draft, focused: false };
        };
        let node = scene.add(parent, Content::Box(number_frame()));
        let ring = scene.add(node, Content::Box(number_ring()));
        let filled = Edges::all(Dim::Px(0.0));
        scene.set_style(ring, Style { position: Position::Absolute, inset: filled, ..Style::default() });
        scene.set_input(ring, Input { hit: Hit::None, ..Input::default() });
        scene.set(ring, Property::Opacity, 0.0);
        let field = scene.add(node, Content::Field(number_look(&props.zero_label)));
        let unit = scene.add(node, plain_text());
        let padding = Edges { top: 9.0, right: 12.0, bottom: 9.0, left: 15.0 };
        let row =
            Style { direction: Direction::Row, align: Align::Center, gap: (8.0, 0.0), padding, shrink: 0.0, ..flow() };
        scene.set_style(node, row);
        scene.set_style(field, Style { size: (Dim::Px(76.0), Dim::Auto), shrink: 0.0, ..flow() });
        scene.set_style(unit, Style { shrink: 0.0, ..flow() });
        scene.set_input(unit, Input { hit: Hit::None, ..Input::default() });
        field::set_value(scene, field, &draft);
        let mut number = NumberField { node, ring, field, unit, props: NumberProps::default(), draft, focused: false };
        number.dress(scene, props);
        number
    }

    // Applies new settings, replacing the typed text only when the stored value changed.
    pub fn set(&mut self, cx: &mut Cx<'_>, props: NumberProps) {
        if props == self.props {
            return;
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let external = shown_number(&props.value);
        if external != shown_number(&self.props.value) {
            self.draft = external;
            field::set_value(scene, self.field, &self.draft);
        }
        self.dress(scene, props);
    }

    // Tracks typing and focus, and returns the value to save when the box is left or Enter is pressed.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> Option<String> {
        match event {
            Event::Edited { node } if *node == self.field => {
                let scene = cx.scene()?;
                self.draft = field::value(scene, self.field);
                self.show_unit(scene);
                None
            }
            Event::Submit { node } if *node == self.field => {
                let scene = cx.scene()?;
                self.focused = false;
                self.glow(scene);
                focus::focus(scene, None, false);
                self.commit(scene)
            }
            Event::Focus { node, .. } => {
                let focused = *node == Some(self.field);
                if focused == self.focused {
                    return None;
                }
                self.focused = focused;
                let scene = cx.scene()?;
                self.glow(scene);
                if focused {
                    None
                } else {
                    self.commit(scene)
                }
            }
            _ => None,
        }
    }

    // Removes the number box from the scene.
    pub fn remove(self, cx: &mut Cx<'_>) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Clamps the typed text, shows the result and returns the value to save when it changed.
    fn commit(&mut self, scene: &mut Scene) -> Option<String> {
        let props = &self.props;
        let (draft, change) = committed(&self.draft, &props.value, props.min, props.max, &props.zero_label);
        self.draft = draft;
        field::set_value(scene, self.field, &self.draft);
        self.show_unit(scene);
        change
    }

    // Fades the focus ring in or out to match the focus.
    fn glow(&self, scene: &mut Scene) {
        let shown = if self.focused { 1.0 } else { 0.0 };
        scene.animate(self.ring, &[(Property::Opacity, shown)], assets::css(assets::HOVER_MS));
    }

    // Applies the dimming, field look and accessible name and redraws the unit.
    fn dress(&mut self, scene: &mut Scene, props: NumberProps) {
        scene.set_input(self.node, Input { hit: Hit::Children, disabled: props.disabled, ..Input::default() });
        scene.set(self.node, Property::Opacity, if props.disabled { 0.5 } else { 1.0 });
        scene.set_content(self.field, Content::Field(number_look(&props.zero_label)));
        scene.set_input(self.field, Input { disabled: props.disabled, ..field::INPUT });
        scene.set_access(self.field, Access::new(Role::TextInput, props.aria.as_deref().unwrap_or_default()));
        self.props = props;
        self.show_unit(scene);
    }

    // Shows the unit beside the number, hiding it while the box is empty.
    fn show_unit(&self, scene: &mut Scene) {
        let unit = if self.draft.is_empty() { "" } else { self.props.unit.as_str() };
        scene.set_content(self.unit, Content::Text(label(unit, super::sans(13.0, 500), white(0.45))));
    }
}

// ------------ Settings Expander ------------
// A row that opens to show more settings, with a summary while closed and the full description while open.
// The owner plants into control and body. Given open, the owner holds the state and event reports the ask.

#[derive(Clone, Debug, PartialEq)]
pub struct ExpanderProps {
    pub icon: Icon,
    pub title: String,
    pub summary: Option<String>,
    pub description: Option<String>,
    pub disabled: bool,
    pub open: Option<bool>,
}

// Returns the line under the title, the description while open and the summary while closed.
pub fn expander_line(shown: bool, summary: Option<&str>, description: Option<&str>) -> Option<String> {
    let line = if shown { description.or(summary) } else { summary };
    line.filter(|line| !line.is_empty()).map(str::to_string)
}

struct Head {
    row: NodeId,
    button: NodeId,
    tile: NodeId,
    icon: Option<NodeId>,
    column: NodeId,
    title: NodeId,
    line: Option<NodeId>,
    chevron: NodeId,
}

pub struct SettingsExpander {
    pub node: NodeId,
    pub control: NodeId,
    pub body: NodeId,
    head: Option<Head>,
    fold: Fold,
    props: ExpanderProps,
    own_open: bool,
    shown: bool,
}

impl SettingsExpander {
    // Plants the expander's head, control slot, chevron and folding body, open at once when asked.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, props: ExpanderProps) -> SettingsExpander {
        let measure = measure_of(cx);
        let empty = |node, props| SettingsExpander {
            node,
            control: node,
            body: node,
            head: None,
            fold: Fold::empty(node),
            props,
            own_open: false,
            shown: false,
        };
        let Some(scene) = cx.scene() else {
            return empty(parent, props);
        };
        let node = scene.add(parent, Content::Group);
        let row = scene.add(node, plain_box());
        let button = scene.add(row, Content::Group);
        let tile = scene.add(button, Content::Box(plate(white(0.05), None, RADIUS_TILE)));
        let column = scene.add(button, Content::Group);
        let title = scene.add(column, plain_text());
        let right = scene.add(row, Content::Group);
        let control = scene.add(right, Content::Group);
        let knob = scene.add(right, Content::Group);
        let chevron = plant_icon(scene, knob, Icon { shape: CHEVRON_DOWN, size: 16.0, spin: false }, white(1.0));
        let fold = Fold::plant(scene, node);
        let body = scene.add(fold.body, Content::Box(plate(black(0.14), None, 0.0)));
        scene.set_style(node, Style { direction: Direction::Column, ..flow() });
        let padding = Edges { top: 16.0, right: 20.0, bottom: 16.0, left: 20.0 };
        let head = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() };
        scene.set_style(row, head);
        let rest = BoxLook::default();
        scene.set_states(row, lit(&rest, plate(white(0.04), None, 0.0), None));
        let min = (Dim::Px(0.0), Dim::Auto);
        let line = Style { align: Align::Center, gap: (12.0, 0.0), grow: 1.0, min, ..flow() };
        scene.set_style(button, line);
        let (side, middle) = ((Dim::Px(36.0), Dim::Px(36.0)), Align::Center);
        scene.set_style(tile, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
        scene.set_style(column, Style { direction: Direction::Column, min, ..flow() });
        scene.set_style(title, flow());
        scene.set_style(right, Style { align: Align::Center, gap: (8.0, 0.0), shrink: 0.0, ..flow() });
        scene.set_style(control, Style { align: Align::Center, gap: (8.0, 0.0), ..flow() });
        let square = (Dim::Px(32.0), Dim::Px(32.0));
        scene.set_style(knob, Style { size: square, align: middle, justify: middle, shrink: 0.0, ..flow() });
        scene.set_input(knob, Input { hit: Hit::None, ..Input::default() });
        scene.set(chevron, Property::Rotation, 0.0);
        scene.set(chevron, Property::Opacity, CHEVRON_INK.opacity(false));
        scene.set_style(body, Style { direction: Direction::Column, shrink: 0.0, ..flow() });
        let head = Head { row, button, tile, icon: None, column, title, line: None, chevron };
        let mut expander = SettingsExpander { control, body, head: Some(head), fold, ..empty(node, props.clone()) };
        expander.dress(scene, props, measure);
        let shown = expander.open() && !expander.props.disabled;
        expander.shown = shown;
        if shown {
            expander.fold.set_now(cx, true);
            if let Some(scene) = cx.scene() {
                scene.set(chevron, Property::Rotation, 180.0);
                let props = expander.props.clone();
                expander.dress(scene, props, measure);
            }
        }
        expander
    }

    // Applies new settings and opens or closes the body to match, doing nothing when unchanged.
    pub fn set(&mut self, cx: &mut Cx<'_>, props: ExpanderProps) {
        if props == self.props {
            return;
        }
        let measure = measure_of(cx);
        if let Some(scene) = cx.scene() {
            self.dress(scene, props, measure);
        }
        self.go(cx);
    }

    // Lights the chevron on hover and returns whether a press asked to open or close.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> Option<bool> {
        self.fold.event(cx, event);
        let (row, button, chevron) = self.head.as_ref().map(|head| (head.row, head.button, head.chevron))?;
        if let Event::Hover { node, on } = event {
            if *node == row {
                if let Some(scene) = cx.scene() {
                    ink_to(scene, chevron, CHEVRON_INK, *on);
                }
            }
            return None;
        }
        if self.props.disabled || !(activated(cx, row, event) || activated(cx, button, event)) {
            return None;
        }
        let open = !self.open();
        if self.props.open.is_none() {
            self.own_open = open;
            self.go(cx);
        }
        Some(open)
    }

    // Stops the fold and removes the expander.
    pub fn remove(mut self, cx: &mut Cx<'_>) {
        self.fold.stop(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Tells whether the expander is open, from the owner's state when given.
    fn open(&self) -> bool {
        self.props.open.unwrap_or(self.own_open)
    }

    // Opens or closes the body and turns the chevron, doing nothing when already there.
    fn go(&mut self, cx: &mut Cx<'_>) {
        let shown = self.open() && !self.props.disabled;
        if shown == self.shown {
            return;
        }
        self.shown = shown;
        self.fold.go(cx, shown);
        let measure = measure_of(cx);
        let Some(scene) = cx.scene() else {
            return;
        };
        if let Some(head) = &self.head {
            let turned = if shown { 180.0 } else { 0.0 };
            scene.animate(head.chevron, &[(Property::Rotation, turned)], assets::css(CHEVRON_MS));
        }
        let props = self.props.clone();
        self.dress(scene, props, measure);
    }

    // Draws the head's dimming, icon, title and the summary or wrapped description line.
    fn dress(&mut self, scene: &mut Scene, props: ExpanderProps, measure: f32) {
        let Some(head) = self.head.as_mut() else {
            return;
        };
        let disabled = props.disabled;
        scene.set_input(self.node, Input { disabled, ..Input::default() });
        scene.set_access(self.node, Access { hidden: disabled, ..Access::new(Role::Group, "") });
        scene.set(self.node, Property::Opacity, if disabled { 0.5 } else { 1.0 });
        scene.set_input(head.row, pressable(Focus::None, disabled));
        scene.set_input(head.button, pressable(Focus::Stop, disabled));
        let access = Access { expanded: Some(self.shown), ..Access::new(Role::Button, &props.title) };
        scene.set_access(head.button, access);
        if head.icon.is_none() || self.props.icon != props.icon {
            if let Some(old) = head.icon.take() {
                scene.remove(old);
            }
            let icon = plant_icon(scene, head.tile, props.icon, white(0.7));
            scene.set_input(icon, Input { hit: Hit::None, ..Input::default() });
            head.icon = Some(icon);
        }
        scene.set_content(head.title, Content::Text(label(&props.title, super::sans(14.0, 500), white(1.0))));
        let wanted = expander_line(self.shown, props.summary.as_deref(), props.description.as_deref());
        match (wanted, head.line) {
            (Some(text), at) => {
                let node = at.unwrap_or_else(|| scene.add(head.column, plain_text()));
                let room = MEASURE * measure;
                let mut look = label(&text, super::sans(12.5, 400), white(0.55));
                look.line_height = super::LEADING_SNUG;
                if self.shown {
                    look.wrap = Some(room);
                } else {
                    look.trim = Trim::Ellipsis;
                }
                let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_content(node, Content::Text(look));
                scene.set_style(
                    node,
                    Style { margin, max: (Dim::Px(room), Dim::Auto), min: (Dim::Px(0.0), Dim::Auto), ..flow() },
                );
                head.line = Some(node);
            }
            (None, Some(node)) => {
                scene.remove(node);
                head.line = None;
            }
            (None, None) => {}
        }
        self.props = props;
    }
}

// Returns the width of one digit in body text, used to size line lengths.
fn measure_of(cx: &mut Cx<'_>) -> f32 {
    Stage::of(cx.ui).measure(&label("0", super::sans(12.5, 400), white(1.0)), 1.0).width.max(1.0)
}

// ------------ Discord Account Row ------------
// Which Discord account Rich Presence shows on, picked from the Discord apps running on this PC.

const KEY: &str = "discordAccount";
const AVATAR: f32 = 32.0;
const SCAN_INK: Ink = Ink { rest: white(0.55), hover: white(1.0) };
const LEAVE_MS: u64 = 120;

// ------------ Cards ------------
// One account to pick: its picture (or initial, or an icon), its name and a second line, and a check on the chosen
// one. The chosen card takes the accent outline; the others brighten on hover.

#[derive(Clone, Debug, PartialEq)]
enum Face {
    Icon(&'static [&'static str], Color),
    Picture(String, String),
}

#[derive(Clone, Debug, PartialEq)]
struct DiscordCardProps {
    face: Face,
    title: String,
    subtitle: String,
    active: bool,
}

// Returns the name's first letter in upper case, or an empty string for an empty name.
fn initial(name: &str) -> String {
    name.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default()
}

// Returns the client's tag as its second line, or a signed in note when the tag adds nothing.
pub fn client_subtitle(client: &DiscordClient) -> String {
    if !client.tag.is_empty() && client.tag != client.name {
        format!("@{}", client.tag)
    } else {
        t("discord.signedIn")
    }
}

// Returns an account card's rest and hover looks and title ink, accent outlined when chosen.
fn card_looks(active: bool) -> (BoxLook, BoxLook, Ink) {
    if active {
        let look = plate(white(0.0), Some((Color { a: 0.6, ..ACCENT_B }, false)), RADIUS_UI);
        (look.clone(), look, Ink::fixed(white(1.0)))
    } else {
        let rest = plate(white(0.0), Some((white(0.1), false)), RADIUS_UI);
        let hover = plate(white(0.06), Some((white(0.25), false)), RADIUS_UI);
        (rest, hover, Ink { rest: white(0.7), hover: white(1.0) })
    }
}

#[derive(Default)]
struct Answered(HashSet<String>);

#[derive(Clone, Debug, PartialEq)]
enum DiscordDrawn {
    Icon(&'static [&'static str], Color),
    Letter(String),
    Image(Source),
    Blank,
}

struct Card {
    node: NodeId,
    face: NodeId,
    inner: Option<(DiscordDrawn, NodeId)>,
    title: NodeId,
    subtitle: NodeId,
    check: NodeId,
    props: Option<DiscordCardProps>,
    hovered: bool,
    failed: bool,
    asked: bool,
}

// Returns an account card's style, sliding to its new place when it may glide.
fn card_style(glide: bool) -> Style {
    Style {
        align: Align::Center,
        gap: (10.0, 0.0),
        padding: Edges { top: 10.0, right: 11.0, bottom: 10.0, left: 11.0 },
        min: (Dim::Px(178.0), Dim::Auto),
        max: (Dim::Px(260.0), Dim::Auto),
        glide: glide.then_some(Motion::Timed(LAYOUT_TWEEN)),
        ..flow()
    }
}

// Returns a card style pinned at its last laid out spot, for a card leaving the list.
fn popped(spot: Rect) -> Style {
    let inset = Edges { top: Dim::Px(spot.y), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Px(spot.x) };
    let size = (Dim::Px(spot.w), Dim::Px(spot.h));
    Style { position: Position::Absolute, inset, size, ..card_style(false) }
}

impl Card {
    // Adds an empty account card with its face, title, second line and hidden check.
    fn plant(scene: &mut Scene, parent: NodeId, glide: bool) -> Card {
        let node = scene.add(parent, plain_box());
        let face = scene.add(node, plain_box());
        let words = scene.add(node, Content::Group);
        let title = scene.add(words, plain_text());
        let subtitle = scene.add(words, plain_text());
        let check = plant_icon(scene, node, Icon { shape: CHECK, size: 15.0, spin: false }, white(1.0));
        scene.set_style(node, card_style(glide));
        let side = (Dim::Px(AVATAR), Dim::Px(AVATAR));
        let middle = Align::Center;
        scene.set_style(face, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
        scene.set_clip(face, Clip::Rounded(Corners::all(AVATAR / 2.0)));
        let min = (Dim::Px(0.0), Dim::Auto);
        scene.set_style(words, Style { direction: Direction::Column, grow: 1.0, basis: Dim::Pct(0.0), min, ..flow() });
        scene.set_style(title, Style { min, ..flow() });
        scene.set_style(subtitle, Style { min, ..flow() });
        scene.set(check, Property::Opacity, 0.0);
        Card { node, face, inner: None, title, subtitle, check, props: None, hovered: false, failed: false, asked: false }
    }

    // Picks what the card's face shows, fetching the avatar once and using the initial when it fails.
    fn drawn(&mut self, cx: &mut Cx, face: &Face) -> DiscordDrawn {
        match face {
            Face::Icon(shape, color) => DiscordDrawn::Icon(shape, *color),
            Face::Picture(url, name) if url.is_empty() || self.failed => DiscordDrawn::Letter(initial(name)),
            Face::Picture(url, name) => match assets::cached(cx.ui, url) {
                Some(source) => DiscordDrawn::Image(source),
                None if cx.ui.slot::<Answered>().0.contains(url) => DiscordDrawn::Letter(initial(name)),
                None if self.asked => DiscordDrawn::Blank,
                None => {
                    self.asked = true;
                    let url = url.clone();
                    assets::fetch(cx, &url.clone(), move |cx, screens, _| {
                        cx.ui.slot::<Answered>().0.insert(url);
                        if let Some(row) = discord_row(screens) {
                            row.redraw(cx);
                        }
                    });
                    DiscordDrawn::Blank
                }
            },
        }
    }

    // Fills the card with its face, name, second line and chosen state.
    fn dress(&mut self, cx: &mut Cx, props: DiscordCardProps) {
        let drawn = self.drawn(cx, &props.face);
        let Some(scene) = cx.scene() else {
            return;
        };
        let (rest, hover, ink) = card_looks(props.active);
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_input(self.node, pressable(Focus::Stop, false));
        scene.set_states(self.node, lit(&rest, hover, None));
        scene.set_access(self.node, Access { checked: Some(props.active), ..Access::new(Role::Button, &props.title) });
        self.paint_face(scene, drawn);
        let mut subtitle = label(&props.subtitle, super::sans(11.5, 400), white(0.45));
        subtitle.trim = Trim::Ellipsis;
        scene.set_content(self.subtitle, Content::Text(subtitle));
        let shown = if props.active { 1.0 } else { 0.0 };
        scene.animate(self.check, &[(Property::Opacity, shown)], assets::css(assets::HOVER_MS));
        self.props = Some(props);
        self.shade(scene, ink);
    }

    // Redraws the card's title in its ink for the current hover.
    fn shade(&self, scene: &mut Scene, ink: Ink) {
        let Some(props) = &self.props else {
            return;
        };
        let mut title = label(&props.title, super::sans(13.0, 500), ink.drawn(self.hovered));
        title.trim = Trim::Ellipsis;
        scene.set_content(self.title, Content::Text(title));
        ink_to(scene, self.title, ink, self.hovered);
    }

    // Draws the card's face as an icon, letter, picture or blank disc, only when it changes.
    fn paint_face(&mut self, scene: &mut Scene, drawn: DiscordDrawn) {
        if self.inner.as_ref().is_some_and(|(shown, _)| *shown == drawn) {
            return;
        }
        if let Some((_, old)) = self.inner.take() {
            scene.remove(old);
        }
        let round = AVATAR / 2.0;
        let fill =
            if matches!(drawn, DiscordDrawn::Image(_) | DiscordDrawn::Blank) { white(0.06) } else { white(0.08) };
        scene.set_content(self.face, Content::Box(plate(fill, None, round)));
        let inner = match &drawn {
            DiscordDrawn::Icon(shape, color) => {
                Some(plant_icon(scene, self.face, Icon { shape, size: 15.0, spin: false }, *color))
            }
            DiscordDrawn::Letter(letter) => {
                let node = scene.add(self.face, Content::Text(label(letter, super::sans(13.0, 600), white(0.7))));
                scene.set_style(node, flow());
                Some(node)
            }
            DiscordDrawn::Image(source) => {
                let look = ImageLook { radius: Corners::all(round), ..ImageLook::of(source.clone()) };
                let node = scene.add(self.face, Content::Image(look));
                scene.set_style(node, Style { size: (Dim::Pct(100.0), Dim::Pct(100.0)), ..flow() });
                Some(node)
            }
            DiscordDrawn::Blank => None,
        };
        self.inner = inner.map(|node| (drawn, node));
    }

    // Tells whether the card was picked, or only took a hover or failed picture, or neither.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<bool> {
        match event {
            Event::Hover { node, on } if *node == self.node => {
                self.hovered = *on;
                let ink = card_looks(self.props.as_ref().is_some_and(|props| props.active)).2;
                if let Some(scene) = cx.scene() {
                    self.shade(scene, ink);
                }
                Some(false)
            }
            Event::Image { node, ok: false } if self.inner.as_ref().is_some_and(|(_, inner)| inner == node) => {
                self.failed = true;
                let props = self.props.take()?;
                self.dress(cx, props);
                Some(false)
            }
            _ => activated(cx, self.node, event).then_some(true),
        }
    }
}

// ------------ The Row ------------
// Lists First available, every Discord client found, and the chosen one when it is not running.
// Found clients pop in and out while the rest glide, the last answer is kept, and it dims while Rich Presence is off.

#[derive(Default)]
struct LastSeen(Vec<DiscordClient>);

pub struct DiscordAccountRow {
    pub node: NodeId,
    setting: &'static Setting,
    title: NodeId,
    description: NodeId,
    hint: Hint,
    scan: NodeId,
    scan_icon: Option<(bool, NodeId)>,
    list: NodeId,
    first: Card,
    cards: Vec<(String, Card)>,
    leaving: Vec<(u32, NodeId)>,
    missing: Option<Card>,
    note: NodeId,
    clients: Vec<DiscordClient>,
    scanning: bool,
    disabled: bool,
    scan_hovered: bool,
    dressed: bool,
}

// Plays a list motion on a node from its starting values to its targets.
fn play(scene: &mut Scene, node: NodeId, change: Change) {
    for (property, value) in change.from {
        scene.set(node, *property, *value);
    }
    for (property, value, timed) in change.to {
        scene.animate(node, &[(*property, *value)], *timed);
    }
}

// Tells whether an account is chosen that none of the running clients match.
pub fn chosen_missing(value: &str, clients: &[DiscordClient]) -> bool {
    !value.is_empty() && !clients.iter().any(|client| client.id == value)
}

impl DiscordAccountRow {
    // Returns the stores whose changes redraw a settings row.
    pub fn reads() -> Changed {
        Changed::SETTINGS | Changed::MODS | Changed::LANGUAGE
    }

    // Builds the row with its heading, look again button and cards, scanning at once unless dimmed.
    pub fn plant(cx: &mut Cx, parent: NodeId, setting: &'static Setting) -> Option<DiscordAccountRow> {
        let clients = cx.ui.slot::<LastSeen>().0.clone();
        let tip = HintProps { tip: Some(t("discord.scan")), placement: Placement::Left, wrap: None };
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Box(plate(black(0.12), None, 0.0)));
        let padding = Edges { top: 0.0, right: 20.0, bottom: 16.0, left: 68.0 };
        scene.set_style(node, Style { direction: Direction::Column, padding, ..flow() });
        let head = scene.add(node, Content::Group);
        let padding = Edges { top: 16.0, right: 0.0, bottom: 16.0, left: 0.0 };
        let style = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() };
        scene.set_style(head, style);
        let words = scene.add(head, Content::Group);
        scene.set_style(words, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let title = scene.add(words, plain_text());
        let description = scene.add(words, plain_text());
        scene.set_style(title, flow());
        let mut hint = Hint::plant(cx, head, tip);
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
        let rest = plate(white(0.0), Some((white(0.1), false)), RADIUS_TILE);
        let scan = scene.add(hint.node, Content::Box(rest.clone()));
        scene.set_style(scan, Style { padding: Edges::all(8.0), ..flow() });
        scene.set_states(scan, lit(&rest, plate(white(0.0), Some((white(0.25), false)), RADIUS_TILE), None));
        hint.focus_with(scan);
        let list = scene.add(node, Content::Group);
        scene.set_style(list, Style { wrap: true, gap: (8.0, 8.0), ..flow() });
        let first = Card::plant(scene, list, false);
        let note = scene.add(node, plain_text());
        let mut row = DiscordAccountRow {
            node,
            setting,
            title,
            description,
            hint,
            scan,
            scan_icon: None,
            list,
            first,
            cards: Vec::new(),
            leaving: Vec::new(),
            missing: None,
            note,
            clients,
            scanning: false,
            disabled: false,
            scan_hovered: false,
            dressed: false,
        };
        row.disabled = row.dimmed(cx);
        row.redraw(cx);
        if !row.disabled {
            row.scan(cx, false);
        }
        Some(row)
    }

    // Redraws the row for its dimmed state and scans again when Rich Presence turns back on.
    pub fn update(&mut self, cx: &mut Cx) {
        let disabled = self.dimmed(cx);
        let woke = self.disabled && !disabled;
        self.disabled = disabled;
        self.redraw(cx);
        if woke {
            self.scan(cx, false);
        }
    }

    // Takes the clients a scan found and redraws the cards.
    pub fn found(&mut self, cx: &mut Cx, clients: Vec<DiscordClient>) {
        (self.clients, self.scanning) = (clients, false);
        self.redraw(cx);
    }

    // Handles the look again button, leaving cards' timers and picks, saving the chosen account.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.hint.event(cx, event) {
            return true;
        }
        match event {
            Event::Hover { node, on } if *node == self.scan => {
                self.scan_hovered = *on;
                if let Some((_, icon)) = self.scan_icon {
                    if let Some(scene) = cx.scene() {
                        ink_to(scene, icon, SCAN_INK, *on);
                    }
                }
                return true;
            }
            Event::Timer(id) => {
                if let Some(at) = self.leaving.iter().position(|(timer, _)| timer == id) {
                    let (_, node) = self.leaving.remove(at);
                    if let Some(scene) = cx.scene() {
                        scene.remove(node);
                    }
                    return true;
                }
            }
            _ => {}
        }
        if !self.scanning && activated(cx, self.scan, event) {
            self.scan(cx, true);
            return true;
        }
        let all = everyone(event);
        let mut picked = None;
        let mut took = false;
        match self.first.event(cx, event) {
            Some(true) => picked = Some(String::new()),
            Some(false) => took = true,
            None => {}
        }
        for (id, card) in &mut self.cards {
            match card.event(cx, event) {
                Some(true) => picked = Some(id.clone()),
                Some(false) => took = true,
                None => {}
            }
        }
        if let Some(missing) = self.missing.as_mut() {
            took |= missing.event(cx, event).is_some();
        }
        if let Some(value) = picked {
            store::set(cx, KEY, &value);
            return true;
        }
        took && !all
    }

    // Removes the row and its name tooltip.
    pub fn remove(self, cx: &mut Cx) {
        self.hint.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Tells whether the row is dimmed because Rich Presence or what it depends on is off.
    fn dimmed(&self, cx: &mut Cx) -> bool {
        let stores = &cx.stores;
        let values = &stores.settings.values;
        row_disabled(self.setting, |id| values.get(id).map(String::as_str), stores.mods.master_enabled)
    }

    // Starts looking for running Discord clients and keeps the answer for the next time the row opens.
    fn scan(&mut self, cx: &mut Cx, force: bool) {
        self.scanning = true;
        self.redraw(cx);
        discord_clients(cx, force, |cx, screens, found| {
            cx.ui.slot::<LastSeen>().0 = found.clone();
            if let Some(row) = discord_row(screens) {
                row.found(cx, found);
            }
        });
    }

    // Redraws the whole row: its cards, dimmed state, texts, spinning scan icon and empty note.
    fn redraw(&mut self, cx: &mut Cx) {
        let value = cx.stores.settings.value(KEY).to_string();
        let measure = Stage::of(cx.ui).measure(&label("0", super::sans(12.5, 400), white(1.0)), 1.0).width.max(1.0);
        let first = DiscordCardProps {
            face: Face::Icon(USERS, white(0.7)),
            title: t("discord.firstAvailable"),
            subtitle: t("discord.firstAvailableHint"),
            active: value.is_empty(),
        };
        self.first.dress(cx, first);
        self.sync_cards(cx, &value);
        self.sync_missing(cx, &value);
        self.dressed = true;
        let Some(scene) = cx.scene() else {
            return;
        };
        let disabled = self.disabled;
        scene.set_input(self.node, Input { disabled, ..Input::default() });
        scene.set_access(self.node, Access { hidden: disabled, ..Access::new(Role::Group, "") });
        scene.set(self.node, Property::Opacity, if disabled { 0.5 } else { 1.0 });
        scene.set_content(
            self.title,
            Content::Text(label(&self.setting.title.text(), super::sans(14.0, 500), white(1.0))),
        );
        let mut look = label(&t(self.setting.description), super::sans(12.5, 400), white(0.55));
        (look.line_height, look.wrap) = (LEADING_SNUG, Some(MEASURE * measure));
        scene.set_content(self.description, Content::Text(look));
        let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(self.description, Style { margin, max: (Dim::Px(MEASURE * measure), Dim::Auto), ..flow() });
        let spin = self.scanning && !reduced();
        if self.scan_icon.is_none_or(|(spinning, _)| spinning != spin) {
            if let Some((_, old)) = self.scan_icon.take() {
                scene.remove(old);
            }
            let icon = plant_icon(scene, self.scan, Icon { shape: REFRESH_CW, size: 14.0, spin }, SCAN_INK.drawn(true));
            scene.set_input(icon, Input { hit: Hit::None, ..Input::default() });
            scene.set(icon, Property::Opacity, SCAN_INK.opacity(self.scan_hovered));
            self.scan_icon = Some((spin, icon));
        }
        let name = t("discord.scan");
        let input = pressable(Focus::Stop, self.scanning);
        scene.set_input(self.scan, Input { disabled: false, inert: self.scanning, ..input });
        scene.set_access(self.scan, Access::new(Role::Button, &name));
        scene.set(self.scan, Property::Opacity, if self.scanning { 0.4 } else { 1.0 });
        let quiet = !self.scanning && self.clients.is_empty();
        let mut note = label(&t("discord.noneFound"), super::sans(12.0, 400), white(0.55));
        note.wrap = Some(100_000.0);
        scene.set_content(self.note, Content::Text(note));
        let display = if quiet { Display::Flex } else { Display::None };
        let padding = Edges { top: 12.0, ..Edges::all(0.0) };
        scene.set_style(self.note, Style { display, padding, ..flow() });
        self.restack(cx);
    }

    // Matches the cards to the found clients, fading out the gone ones and popping in the new ones.
    fn sync_cards(&mut self, cx: &mut Cx, value: &str) {
        let wanted: Vec<String> = self.clients.iter().map(|client| client.id.clone()).collect();
        let (kept, gone): (Vec<(String, Card)>, Vec<(String, Card)>) =
            self.cards.drain(..).partition(|(id, _)| wanted.contains(id));
        self.cards = kept;
        for (_, card) in gone {
            let timer = cx.timer(Duration::from_millis(LEAVE_MS));
            if let Some(scene) = cx.scene() {
                if let Some(spot) = scene.laid(card.node) {
                    scene.set_style(card.node, popped(spot));
                }
                scene.set_input(card.node, Input { hit: Hit::None, ..Input::default() });
                play(scene, card.node, list_out());
            }
            self.leaving.push((timer, card.node));
        }
        for client in self.clients.clone() {
            let props = DiscordCardProps {
                face: Face::Picture(client.avatar.clone(), client.name.clone()),
                title: client.name.clone(),
                subtitle: client_subtitle(&client),
                active: value == client.id,
            };
            match self.cards.iter_mut().find(|(id, _)| *id == client.id) {
                Some((_, card)) => card.dress(cx, props),
                None => {
                    let Some(scene) = cx.scene() else {
                        return;
                    };
                    let mut card = Card::plant(scene, self.list, true);
                    if self.dressed {
                        play(scene, card.node, list_in());
                    }
                    card.dress(cx, props);
                    self.cards.push((client.id.clone(), card));
                }
            }
        }
        let order = |id: &String| wanted.iter().position(|wanted| wanted == id).unwrap_or(usize::MAX);
        self.cards.sort_by_key(|(id, _)| order(id));
    }

    // Adds or removes the chosen account card shown while that account is not running.
    fn sync_missing(&mut self, cx: &mut Cx, value: &str) {
        let missing = chosen_missing(value, &self.clients);
        match (missing, self.missing.is_some()) {
            (true, false) => {
                if let Some(scene) = cx.scene() {
                    self.missing = Some(Card::plant(scene, self.list, false));
                }
            }
            (false, true) => {
                if let (Some(card), Some(scene)) = (self.missing.take(), cx.scene()) {
                    scene.remove(card.node);
                }
            }
            _ => {}
        }
        let props = DiscordCardProps {
            face: Face::Icon(USER_ROUND, white(0.45)),
            title: t("discord.chosenAccount"),
            subtitle: t("discord.notRunning"),
            active: true,
        };
        if let Some(card) = self.missing.as_mut() {
            card.dress(cx, props);
        }
    }

    // Puts the cards in order: First available, the found clients, leaving ones, then the missing one.
    fn restack(&mut self, cx: &mut Cx) {
        let Some(scene) = cx.scene() else {
            return;
        };
        let order = std::iter::once(self.first.node)
            .chain(self.cards.iter().map(|(_, card)| card.node))
            .chain(self.leaving.iter().map(|(_, node)| *node))
            .chain(self.missing.as_ref().map(|card| card.node));
        for (at, node) in order.enumerate() {
            scene.reorder(node, at);
        }
    }
}

// ------------ Appearance Editors ------------
// The Appearance settings tab's custom sections: the home screen switches beside a preview of the launcher, the
// per-game wallpaper and icon cards with their previews, and the playtime chart colors with a sample chart.

const CARD_RADIUS: f32 = 11.0;
const CARD_PADDING: f32 = 21.0;
const CARD_GAP: f32 = 16.0;
const WALLPAPER_CARD: (f32, f32) = (3.0, 460.0);
const ICON_CARD: (f32, f32) = (2.0, 320.0);
const STAGE: Color = Color { r: 0x0a, g: 0x0e, b: 0x14, a: 1.0 };

// ------------ Shared Rules ------------
// The games the sidebar lists (every game while its list is empty) with the picked one added, the Home screen rows,
// and the heading, card and stage every section's cards are built from.

// Returns the games the sidebar lists, or every main game while that list is empty.
fn sidebar_games(stores: &Stores) -> Vec<GameId> {
    if stores.library.visible.is_empty() {
        GameId::BASE.to_vec()
    } else {
        stores.library.visible.clone()
    }
}

// Adds the picked game to the list when it is not already there.
fn with_selected(mut games: Vec<GameId>, selected: GameId) -> Vec<GameId> {
    if !games.contains(&selected) {
        games.push(selected);
    }
    games
}

// Returns the Appearance settings that belong to the Home screen group.
fn home_rows() -> Vec<&'static Setting> {
    section(SettingsCategory::Appearance).settings.iter().filter(|row| row.group == Some(HOME_GROUP)).collect()
}

// Adds a card's title and description line and returns both nodes.
fn head_lines(scene: &mut Scene, parent: NodeId) -> (NodeId, NodeId) {
    let block = scene.add(parent, Content::Group);
    scene.set_style(block, Style { direction: Direction::Column, ..flow() });
    let title = scene.add(block, plain_text());
    scene.set_style(title, flow());
    let line = scene.add(block, plain_text());
    let margin = Edges { top: Dim::Px(2.0), ..Edges::all(Dim::Px(0.0)) };
    scene.set_style(line, Style { margin, ..flow() });
    (title, line)
}

// Sets a card's title and wrapping description from their language keys.
fn dress_heading(scene: &mut Scene, (title, line): (NodeId, NodeId), words: (&str, &str)) {
    scene.set_content(title, Content::Text(label(&t(words.0), super::sans(14.0, 500), white(1.0))));
    let mut look = label(&t(words.1), super::sans(12.5, 400), white(0.55));
    (look.line_height, look.wrap) = (super::LEADING_SNUG, Some(100_000.0));
    scene.set_content(line, Content::Text(look));
}

// Adds an artwork card that shares its row by the given grow and basis.
fn card(scene: &mut Scene, parent: NodeId, grow: f32, basis: f32) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(white(0.05), Some((white(0.08), false)), CARD_RADIUS)));
    let style = Style {
        direction: Direction::Column,
        gap: (0.0, 14.0),
        padding: Edges::all(CARD_PADDING),
        grow,
        basis: Dim::Px(basis),
        min: (Dim::Px(0.0), Dim::Auto),
        ..flow()
    };
    scene.set_style(node, style);
    node
}

// Adds the dark rounded stage a card shows its preview in.
fn stage(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(STAGE, Some((white(0.12), false)), RADIUS_UI)));
    scene.set_clip(node, Clip::Rounded(Corners::all(RADIUS_UI)));
    node
}

// Adds a column for a section, or reuses the parent when nothing is drawn.
fn section_node(cx: &mut Cx<'_>, parent: NodeId) -> NodeId {
    match cx.scene() {
        Some(scene) => {
            let node = scene.add(parent, Content::Group);
            scene.set_style(node, Style { direction: Direction::Column, ..flow() });
            node
        }
        None => parent,
    }
}

// ------------ Footer ------------
// The caption under a stage and its two buttons: pick a file, and reset to the default.

struct Footer {
    caption: NodeId,
    pick: ActionButton,
    reset: ActionButton,
}

impl Footer {
    // Adds the caption with its pick file and reset buttons under a stage.
    fn plant(cx: &mut Cx<'_>, parent: NodeId) -> Option<Footer> {
        let scene = cx.scene()?;
        let row = scene.add(parent, Content::Group);
        let wrap = Style { wrap: true, align: Align::Center, justify: Align::Between, gap: (10.0, 10.0), ..flow() };
        scene.set_style(row, wrap);
        let caption = scene.add(row, plain_text());
        scene.set_style(caption, flow());
        let buttons = scene.add(row, Content::Group);
        scene.set_style(buttons, Style { gap: (8.0, 0.0), ..flow() });
        let pick = ActionButton::plant(cx, buttons, ButtonProps::default());
        let reset = ActionButton::plant(cx, buttons, ButtonProps::default());
        Some(Footer { caption, pick, reset })
    }

    // Sets the caption and button labels, with reset only enabled for custom artwork.
    fn dress(&mut self, cx: &mut Cx<'_>, caption: &str, pick: &str, custom: bool) {
        let icon = |shape| Some(Icon { shape, size: 14.0, spin: false });
        self.pick.set(cx, ButtonProps { label: t(pick), icon: icon(FOLDER_OPEN), ..ButtonProps::default() });
        let reset = ButtonProps {
            label: t("common.reset"),
            icon: icon(ROTATE_CCW),
            disabled: !custom,
            ..ButtonProps::default()
        };
        self.reset.set(cx, reset);
        if let Some(scene) = cx.scene() {
            scene.set_content(self.caption, Content::Text(label(caption, super::sans(11.5, 400), white(0.55))));
        }
    }
}

// ------------ Home Screen ------------
// The preview beside the four switches that hide Home's parts.

pub struct HomeScreenGroup {
    pub node: NodeId,
    heading: GroupLabel,
    group: GroupBox,
    preview: HomePreview,
    rows: Vec<SettingRow>,
}

impl HomeScreenGroup {
    // Tells the page the group follows whatever its preview and setting rows read.
    pub fn reads() -> Changed {
        HomePreview::reads() | SettingRow::reads()
    }

    // Builds the Home screen group with its preview on the left and its switches on the right.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> HomeScreenGroup {
        let node = section_node(cx, parent);
        let heading = GroupLabel::plant(cx, node, LabelProps { label: t(HOME_GROUP), ..LabelProps::default() });
        let group = GroupBox::plant(cx, node, BoxProps::default());
        let (left, right) = match cx.scene() {
            Some(scene) => {
                let row = Style { wrap: true, align: Align::Stretch, padding: Edges::all(1.0), ..flow() };
                scene.set_style(group.node, row);
                let left = scene.add(group.node, Content::Group);
                let column = Style {
                    direction: Direction::Column,
                    gap: (0.0, 10.0),
                    padding: Edges::all(20.0),
                    shrink: 0.0,
                    ..flow()
                };
                scene.set_style(left, column);
                let right = scene.add(group.node, Content::Group);
                let fill = Style {
                    direction: Direction::Column,
                    grow: 1.0,
                    basis: Dim::Px(420.0),
                    min: (Dim::Px(0.0), Dim::Auto),
                    ..flow()
                };
                scene.set_style(right, fill);
                (left, right)
            }
            None => (group.node, group.node),
        };
        let game = cx.stores.session.settings_game;
        let preview = HomePreview::plant(cx, left, game);
        let rows = home_rows().into_iter().map(|row| SettingRow::plant(cx, right, row)).collect();
        HomeScreenGroup { node, heading, group, preview, rows }
    }

    // Refreshes the heading, the preview for the picked game and every switch row.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        self.heading.set(cx, LabelProps { label: t(HOME_GROUP), ..LabelProps::default() });
        self.preview.update(cx, cx.stores.session.settings_game);
        for row in &mut self.rows {
            row.update(cx);
        }
    }

    // Passes the event to the preview and every row, telling whether any took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let mut took = self.preview.event(cx, event);
        for row in &mut self.rows {
            took |= row.event(cx, event);
        }
        took
    }

    // Removes the preview, the group box and the section.
    pub fn remove(self, cx: &mut Cx<'_>) {
        self.preview.remove(cx);
        self.group.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Game Artwork ------------
// The game picker (the sidebar's games as tiles), then the wallpaper card and the icon card for the picked game.

struct PickerTile {
    id: GameId,
    hint: Hint,
    button: NodeId,
    image: NodeId,
    face: Option<NodeId>,
    source: Option<Source>,
    active: Option<bool>,
}

// Returns a game tile's look: ringed when picked, faintly lit on hover, clear otherwise.
fn tile_box(active: bool, hovered: bool) -> BoxLook {
    match (active, hovered) {
        (true, _) => plate(white(0.12), Some((white(0.6), false)), RADIUS_UI),
        (false, true) => plate(white(0.06), Some((white(0.2), false)), RADIUS_UI),
        (false, false) => plate(white(0.0), Some((white(0.0), false)), RADIUS_UI),
    }
}

impl PickerTile {
    // Adds a game tile with its name as a hint below it and an empty icon slot.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, id: GameId) -> Option<PickerTile> {
        let tip = HintProps { tip: Some(game(id).name.to_string()), placement: Placement::Bottom, wrap: None };
        let mut hint = Hint::plant(cx, parent, tip);
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
        let button = scene.add(hint.node, Content::Box(tile_box(false, false)));
        let middle = Align::Center;
        scene.set_style(
            button,
            Style { size: (Dim::Px(42.0), Dim::Px(42.0)), align: middle, justify: middle, ..flow() },
        );
        scene.set_input(button, pressable(Focus::Stop, false));
        let image = scene.add(button, Content::Group);
        scene.set_style(image, Style { size: (Dim::Px(30.0), Dim::Px(30.0)), ..flow() });
        scene.set_input(image, Input { hit: Hit::None, ..Input::default() });
        hint.focus_with(button);
        Some(PickerTile { id, hint, button, image, face: None, source: None, active: None })
    }

    // Swaps the tile's icon when it changes and updates its picked look, dimness and access state.
    fn dress(&mut self, scene: &mut Scene, active: bool, source: Option<Source>) {
        if source != self.source {
            if let Some(face) = self.face.take() {
                scene.remove(face);
            }
            self.face = source.clone().map(|source| {
                let radius = Corners::all(RADIUS_KEY_IMAGE);
                let look = ImageLook { fit: Fit::Cover, radius, ..ImageLook::of(source) };
                let face = scene.add(self.image, Content::Image(look));
                scene.set_style(face, Style { size: (Dim::Px(30.0), Dim::Px(30.0)), shrink: 0.0, ..flow() });
                scene.set_input(face, Input { hit: Hit::None, ..Input::default() });
                face
            });
            self.source = source;
        }
        if self.active == Some(active) {
            return;
        }
        self.active = Some(active);
        let rest = tile_box(active, false);
        let hover = if active { rest.clone() } else { tile_box(false, true) };
        scene.set_content(self.button, Content::Box(rest.clone()));
        scene.set_states(self.button, lit(&rest, hover, None));
        let name = game(self.id).name;
        scene.set_access(self.button, Access { selected: Some(active), ..Access::new(Role::Toggle, name) });
        scene.set(self.button, Property::Opacity, if active { 1.0 } else { 0.6 });
    }
}

const RADIUS_KEY_IMAGE: f32 = 7.0;

struct Picker {
    node: NodeId,
    tiles: Vec<PickerTile>,
}

impl Picker {
    // Adds the horizontally scrolling row the game tiles sit in.
    fn plant(cx: &mut Cx<'_>, parent: NodeId) -> Picker {
        let node = match cx.scene() {
            Some(scene) => {
                let look = ScrollLook { axis: Axis::Horizontal, bar: Bar::Always(8.0), fade: 0.0, contain: false };
                let scroll = scene.add(parent, Content::Scroll(look));
                let margin = Edges { bottom: Dim::Px(12.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(scroll, Style { margin, ..flow() });
                let row = scene.add(scroll, Content::Group);
                scene.set_style(row, Style { gap: (6.0, 0.0), padding: Edges::all(3.0), ..flow() });
                row
            }
            None => parent,
        };
        Picker { node, tiles: Vec::new() }
    }

    // Rebuilds the tiles when the listed games change and marks the picked game with its icon.
    fn update(&mut self, cx: &mut Cx<'_>, selected: GameId) {
        let listed = with_selected(sidebar_games(cx.stores), selected);
        if listed.iter().ne(self.tiles.iter().map(|tile| &tile.id)) {
            for tile in self.tiles.drain(..) {
                tile.hint.remove(cx);
            }
            for id in &listed {
                if let Some(tile) = PickerTile::plant(cx, self.node, *id) {
                    self.tiles.push(tile);
                }
            }
        }
        let sources: Vec<Option<Source>> =
            self.tiles.iter().map(|tile| icon_src_for(tile.id, &cx.stores.customization.game_icons)).collect();
        if let Some(scene) = cx.scene() {
            scene.set_access(self.node, Access::new(Role::Group, &t("settings.appearance.chooseGame")));
            for (tile, source) in self.tiles.iter_mut().zip(sources) {
                tile.dress(scene, tile.id == selected, source);
            }
        }
    }

    // Brightens unpicked tiles on hover and returns the game whose tile was pressed.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> Option<GameId> {
        let mut picked = None;
        for tile in &mut self.tiles {
            tile.hint.event(cx, event);
            if let (Event::Hover { node, on }, Some(false)) = (event, tile.active) {
                if let (true, Some(scene)) = (*node == tile.button, cx.scene()) {
                    ink_to(scene, tile.button, Ink { rest: white(0.6), hover: white(1.0) }, *on);
                }
            }
            if activated(cx, tile.button, event) {
                picked = Some(tile.id);
            }
        }
        picked
    }
}

// Returns the crossfade settings for a stage's media, playing or still.
fn media(src: MediaSrc, playing: bool, takes_failures: bool) -> CrossfadeProps {
    CrossfadeProps { src, playing, instant: false, wave: None, mask: None, takes_failures, at: None, quick: false }
}

struct WallpaperCard {
    heading: (NodeId, NodeId),
    media: CrossfadeMedia,
    tag: StageTag,
    footer: Footer,
}

struct IconCard {
    heading: (NodeId, NodeId),
    stage: IconStage,
    icon: CrossfadeMedia,
    failed: Vec<MediaSrc>,
    footer: Footer,
}

// Returns the game's wallpaper, whether it may play now, and whether it is custom.
fn wallpaper_shown(stores: &Stores, id: GameId) -> (MediaSrc, bool, bool) {
    let animated = stores.settings.value("animatedWallpaper") != "false";
    let slice = stores.customization.wallpaper.get(&id);
    let src = wallpaper_for(id, slice, stores.remote.media.get(&id), animated);
    let running = !stores.games.running.is_empty();
    let playing = !stores.ui.power_save && (stores.ui.focused || !running);
    (src, playing, slice.is_some_and(|slice| slice.kind == MediaType::Custom))
}

// Returns the game's custom icon unless it failed, else its built-in icon, else its gradient.
fn icon_shown(stores: &Stores, id: GameId, failed: &[MediaSrc]) -> MediaSrc {
    let custom = icon_src_for(id, &stores.customization.game_icons).map(MediaSrc::Image);
    let fallback = assets::source(game(id).icon).map(MediaSrc::Image);
    custom.filter(|src| !failed.contains(src)).or(fallback).unwrap_or_else(|| {
        let shown = game(id);
        MediaSrc::Gradient { wash: shown.wallpaper_fallback.wash(), glow: shown.wallpaper_fallback.glow() }
    })
}

// ------------ Artwork Pictures ------------
// The sizes the preload warms: both cards share the column by grow when they fit, else each takes it.
// The icon stage matches the wallpaper height, never under its least; a moving wallpaper warms by its first frame.

// Returns the wallpaper and icon stage sizes for a settings column of the given width.
fn stage_sizes(column: f32) -> ((f32, f32), (f32, f32)) {
    let inner = |width: f32| (width - CARD_PADDING * 2.0).max(0.0);
    let spare = column - WALLPAPER_CARD.1 - ICON_CARD.1 - CARD_GAP;
    if spare < 0.0 {
        let width = inner(column);
        return ((width, width * 9.0 / 16.0), (width, ICON_STAGE_MIN));
    }
    let share = |(grow, basis): (f32, f32)| inner(basis + spare * grow / (WALLPAPER_CARD.0 + ICON_CARD.0));
    let wallpaper = share(WALLPAPER_CARD);
    let tall = wallpaper * 9.0 / 16.0;
    ((wallpaper, tall), (share(ICON_CARD), tall.max(ICON_STAGE_MIN)))
}

// Lists the pictures the artwork cards show for a game with the sizes they are drawn at.
pub fn artwork_pictures(stores: &Stores, id: GameId, column: f32) -> Vec<(ImageLook, (f32, f32))> {
    let (wallpaper, icon_stage) = stage_sizes(column);
    let shown = [
        (wallpaper_shown(stores, id).0, wallpaper),
        (still_of(id, stores), icon_stage),
        (icon_shown(stores, id, &[]), (ICON_SIDE, ICON_SIDE)),
    ];
    shown.into_iter().filter_map(|(src, area)| media_look(&src).map(|look| (look, area))).collect()
}

// Builds the wallpaper card with its heading, widescreen stage, tag and footer.
fn plant_wallpaper(cx: &mut Cx<'_>, row: NodeId) -> Option<WallpaperCard> {
    let id = cx.stores.session.settings_game;
    let (src, playing, _) = wallpaper_shown(cx.stores, id);
    let scene = cx.scene()?;
    let body = card(scene, row, WALLPAPER_CARD.0, WALLPAPER_CARD.1);
    let heading = head_lines(scene, body);
    let stage_node = stage(scene, body);
    scene.set_style(stage_node, Style { aspect: Some(16.0 / 9.0), ..flow() });
    let media_node = CrossfadeMedia::plant(cx, stage_node, media(src, playing, false));
    let tag = StageTag::plant(cx.scene()?, stage_node, false);
    let footer = Footer::plant(cx, body)?;
    Some(WallpaperCard { heading, media: media_node, tag, footer })
}

// Builds the icon card with its heading, icon stage and footer.
fn plant_icon_card(cx: &mut Cx<'_>, row: NodeId) -> Option<IconCard> {
    let id = cx.stores.session.settings_game;
    let (src, still) = (icon_shown(cx.stores, id, &[]), still_of(id, cx.stores));
    let scene = cx.scene()?;
    let body = card(scene, row, ICON_CARD.0, ICON_CARD.1);
    let heading = head_lines(scene, body);
    let stage = IconStage::plant(cx, body, still)?;
    let icon = CrossfadeMedia::plant(cx, stage.holder, media(src, false, true));
    let footer = Footer::plant(cx, body)?;
    Some(IconCard { heading, stage, icon, failed: Vec::new(), footer })
}

pub struct GameArtwork {
    pub node: NodeId,
    heading: GroupLabel,
    picker: Picker,
    cards: Option<(WallpaperCard, IconCard)>,
}

impl GameArtwork {
    // Tells the page which store changes the artwork section follows.
    pub fn reads() -> Changed {
        Changed::SESSION
            | Changed::CUSTOMIZATION
            | Changed::REMOTE
            | Changed::LIBRARY
            | Changed::SETTINGS
            | Changed::GAMES
            | Changed::UI
            | Changed::LANGUAGE
    }

    // Builds the artwork section with its heading, game picker and both cards for the picked game.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameArtwork {
        let node = section_node(cx, parent);
        let heading = GroupLabel::plant(cx, node, LabelProps::default());
        let picker = Picker::plant(cx, node);
        let row = cx.scene().map(|scene| {
            let row = scene.add(node, Content::Group);
            scene.set_style(row, Style { wrap: true, align: Align::Stretch, gap: (CARD_GAP, CARD_GAP), ..flow() });
            row
        });
        let cards = row.and_then(|row| plant_wallpaper(cx, row).zip(plant_icon_card(cx, row)));
        let mut artwork = GameArtwork { node, heading, picker, cards };
        artwork.update(cx, Changed::NONE);
        artwork
    }

    // Refreshes the heading, the picker and both cards for the picked game.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        let id = cx.stores.session.settings_game;
        let words = format!("{} · {}", t("settings.appearance.wallpaperAndIcon"), game(id).name);
        self.heading.set(cx, LabelProps { label: words, ..LabelProps::default() });
        self.picker.update(cx, id);
        self.update_wallpaper(cx, id);
        self.update_icon(cx, id);
    }

    // Shows the game's wallpaper with its caption, heading and custom tag.
    fn update_wallpaper(&mut self, cx: &mut Cx<'_>, id: GameId) {
        let Some((card, _)) = self.cards.as_mut() else {
            return;
        };
        let (src, playing, custom) = wallpaper_shown(cx.stores, id);
        card.media.set(cx, media(src, playing, false));
        let name = [("game", Arg::Text(game(id).name.to_string()))];
        let key =
            if custom { "settings.appearance.customWallpaperFor" } else { "settings.appearance.defaultWallpaperFor" };
        card.footer.dress(cx, &tv(key, &name), "settings.appearance.selectFile", custom);
        if let Some(scene) = cx.scene() {
            let words = ("settings.appearance.wallpaper", "settings.appearance.customWallpaperDescription");
            dress_heading(scene, card.heading, words);
            card.tag.dress(scene, custom);
        }
    }

    // Shows the game's icon on its stage with the rail of nearby games, caption and heading.
    fn update_icon(&mut self, cx: &mut Cx<'_>, id: GameId) {
        let Some((_, card)) = self.cards.as_mut() else {
            return;
        };
        let src = icon_shown(cx.stores, id, &card.failed);
        card.icon.set(cx, media(src, false, true));
        let custom = cx.stores.customization.game_icons.get(&id).is_some_and(|slice| slice.kind == MediaType::Custom);
        let caption = t(if custom { "settings.appearance.customIcon" } else { "settings.appearance.defaultIcon" });
        card.footer.dress(cx, &caption, "settings.appearance.selectIcon", custom);
        let still = still_of(id, cx.stores);
        let listed = with_selected(sidebar_games(cx.stores), id);
        let icons = &cx.stores.customization.game_icons;
        let rail: Vec<(GameId, bool, Option<Source>)> = rail_window(&listed, id)
            .into_iter()
            .map(|shown| (shown, shown == id, icon_src_for(shown, icons)))
            .collect();
        card.stage.dress(cx, still, rail, game(id).name, custom);
        let Some(scene) = cx.scene() else {
            return;
        };
        dress_heading(scene, card.heading, ("settings.appearance.gameIcon", "settings.appearance.gameIconDescription"));
    }

    // Handles picking a game, failed icons, and the pick and reset buttons of both cards.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let id = cx.stores.session.settings_game;
        if let Some(picked) = self.picker.event(cx, event) {
            set_settings_game(cx.stores, picked);
            return true;
        }
        let Some((wallpaper, icon)) = self.cards.as_mut() else {
            return false;
        };
        if wallpaper.media.event(cx, event).is_some() || icon.stage.event(cx, event) {
            return true;
        }
        match icon.icon.event(cx, event) {
            Some(MediaOut::Failed(src)) => {
                icon.failed.push(src);
                self.update_icon(cx, id);
                return true;
            }
            Some(MediaOut::Ready) => return true,
            None => {}
        }
        if wallpaper.footer.pick.event(cx, event).is_some() {
            select_wallpaper_file(cx, move |cx, _, path| {
                if let Some(path) = path {
                    set_wallpaper(cx, id, MediaSlice { kind: MediaType::Custom, path: Some(path) });
                }
            });
            return true;
        }
        if wallpaper.footer.reset.event(cx, event).is_some() {
            set_wallpaper(cx, id, MediaSlice::default());
            return true;
        }
        if icon.footer.pick.event(cx, event).is_some() {
            select_game_icon_file(cx, move |cx, _, path| {
                if let Some(path) = path {
                    set_game_icon(cx, id, MediaSlice { kind: MediaType::Custom, path: Some(path) });
                }
            });
            return true;
        }
        if icon.footer.reset.event(cx, event).is_some() {
            set_game_icon(cx, id, MediaSlice::default());
            return true;
        }
        false
    }

    // Removes both cards' media, the picker hints and the section.
    pub fn remove(self, cx: &mut Cx<'_>) {
        if let Some((wallpaper, icon)) = self.cards {
            wallpaper.media.remove(cx);
            icon.icon.remove(cx);
            icon.stage.remove(cx);
        }
        for tile in self.picker.tiles {
            tile.hint.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Game Colors ------------
// The Appearance tab's playtime chart colours: a sample week of play in the sidebar games' colours, whose bars fade to
// a new colour, beside one row per game with its colour as text, a swatch for the colour picker and a reset.

const SAMPLE_WEEK_MINUTES: [&[f32]; 7] = [
    &[46.0, 22.0],
    &[30.0, 34.0, 12.0],
    &[40.0, 18.0],
    &[58.0, 18.0],
    &[26.0, 20.0, 16.0],
    &[48.0, 28.0, 10.0],
    &[44.0, 36.0],
];
const EXTRA_PRESETS: [&str; 4] = ["#ffffff", "#f472b6", "#34d399", "#60a5fa"];
const RESET_INK: Ink = Ink { rest: white(0.6), hover: white(1.0) };
const SWATCH_HOVER: f32 = 1.06;
const SWATCH_PRESS: f32 = 0.96;
const BAR_FADE_MS: u32 = 200;

// ------------ Colour Rules ------------
// A game's chart colour as text, the presets the colour picker offers and the weekday names under the sample chart.

// Writes a color as a lower case six digit hex code with its hash.
fn hex(color: Color) -> String {
    format!("#{:02x}{:02x}{:02x}", color.r, color.g, color.b)
}

// Returns the game's chart color as hex, its custom one when valid, else its own.
fn color_text(id: GameId, overrides: &HashMap<GameId, String>) -> String {
    let custom = overrides.get(&id).map(String::as_str);
    match custom.filter(|custom| is_game_color(Some(custom))) {
        Some(custom) => custom.to_string(),
        None => hex(game_color(id.as_str(), None)),
    }
}

// Returns up to sixteen distinct preset colors: every game's own, then a few extras.
fn color_presets() -> Vec<String> {
    let mut presets: Vec<String> = Vec::new();
    for color in GAMES.iter().map(|shown| hex(shown.color)).chain(EXTRA_PRESETS.map(str::to_string)) {
        if !presets.contains(&color) {
            presets.push(color);
        }
    }
    presets.truncate(16);
    presets
}

// Returns the seven weekday names, Monday first, in the user's date format.
fn weekday_labels() -> Vec<String> {
    let parts = DateParts { weekday: true, day: false, month: false, year: false };
    (1..=7)
        .map(|day| {
            let noon = Local.with_ymd_and_hms(2024, 1, day, 12, 0, 0).single();
            noon.map(|at| fmt_date(at.timestamp_millis() as f64, parts)).unwrap_or_default()
        })
        .collect()
}

// ------------ Rows And Chart ------------
// A sample week of play drawn in the sidebar games' colours beside one row per game: its colour as text, a swatch
// that opens the colour picker, and a reset that rests until the colour is custom.

struct ColorRow {
    id: GameId,
    node: NodeId,
    image: NodeId,
    face: Option<NodeId>,
    source: Option<Source>,
    name: NodeId,
    value: NodeId,
    swatch: NodeId,
    hint: Hint,
    reset: NodeId,
    reset_icon: NodeId,
    popover: Option<ColorPopover>,
    drawn: Option<(String, bool, bool)>,
    reset_hovered: bool,
}

// Returns the swatch's look in the given color, ringed while its picker is open.
fn swatch_look(value: &str, open: bool) -> BoxLook {
    let color = crate::views::menus::color_of(value);
    let border = if open { white(0.7) } else { white(0.15) };
    let mut look = plate(color, Some((border, false)), RADIUS_SMALL);
    if open {
        look.shadows = vec![Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 2.0, color: white(0.25), inset: false }];
    }
    look
}

impl ColorRow {
    // Adds a game's color row with its icon slot, name, hex text, swatch and reset button.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, id: GameId) -> Option<ColorRow> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Box(plate(white(0.0), None, RADIUS_TILE)));
        let padding = Edges { top: 7.0, right: 8.0, bottom: 7.0, left: 8.0 };
        scene.set_style(node, Style { align: Align::Center, gap: (12.0, 0.0), padding, ..flow() });
        let image = scene.add(node, Content::Group);
        scene.set_style(image, Style { size: (Dim::Px(22.0), Dim::Px(22.0)), shrink: 0.0, ..flow() });
        let name = scene.add(node, plain_text());
        scene.set_style(name, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let value = scene.add(node, plain_text());
        scene.set_style(value, Style { shrink: 0.0, ..flow() });
        let swatch = scene.add(node, Content::Box(swatch_look("#888888", false)));
        scene.set_style(swatch, Style { size: (Dim::Px(34.0), Dim::Px(24.0)), shrink: 0.0, ..flow() });
        scene.set_input(swatch, pressable(Focus::Stop, false));
        let mut hint = Hint::plant(cx, node, HintProps { placement: Placement::Left, ..HintProps::default() });
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
        let reset = scene.add(hint.node, Content::Box(plate(white(0.04), Some((white(0.08), false)), RADIUS_SMALL)));
        let (side, middle) = ((Dim::Px(24.0), Dim::Px(24.0)), Align::Center);
        scene.set_style(reset, Style { size: side, align: middle, justify: middle, ..flow() });
        let reset_icon = plant_icon(scene, reset, Icon { shape: ROTATE_CCW, size: 12.0, spin: false }, white(1.0));
        scene.set_input(reset_icon, Input { hit: Hit::None, ..Input::default() });
        hint.focus_with(reset);
        let row = ColorRow {
            id,
            node,
            image,
            face: None,
            source: None,
            name,
            value,
            swatch,
            hint,
            reset,
            reset_icon,
            popover: None,
            drawn: None,
            reset_hovered: false,
        };
        Some(row)
    }

    // Refreshes the row's icon, hex text, swatch and reset, redrawing only what changed.
    fn dress(&mut self, cx: &mut Cx<'_>, value: String, custom: bool) {
        let source = icon_src_for(self.id, &cx.stores.customization.game_icons);
        let open = self.popover.as_ref().is_some_and(|popover| !popover.closing());
        let name = game(self.id).name;
        let named = [("game", Arg::Text(name.to_string()))];
        let tip = custom.then(|| tv("settings.appearance.resetColorTip", &named));
        self.hint.set(cx, HintProps { tip, placement: Placement::Left, wrap: None });
        if let Some(popover) = self.popover.as_mut() {
            let label = tv("settings.appearance.colorFor", &named);
            popover.set(cx, ColorProps { anchor: self.swatch, value: value.clone(), presets: color_presets(), label });
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        if source != self.source {
            if let Some(face) = self.face.take() {
                scene.remove(face);
            }
            self.face = source.clone().map(|source| {
                let look = ImageLook { radius: Corners::all(RADIUS_TINY), ..ImageLook::of(source) };
                let face = scene.add(self.image, Content::Image(look));
                scene.set_style(face, Style { size: (Dim::Px(22.0), Dim::Px(22.0)), shrink: 0.0, ..flow() });
                scene.set_input(face, Input { hit: Hit::None, ..Input::default() });
                face
            });
            self.source = source;
        }
        let drawn = (value.clone(), custom, open);
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let rest = plate(white(if open { 0.04 } else { 0.0 }), None, RADIUS_TILE);
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, plate(white(0.04), None, RADIUS_TILE), None));
        let mut words = label(name, super::sans(13.0, 400), white(0.8));
        words.trim = Trim::Ellipsis;
        scene.set_content(self.name, Content::Text(words));
        let mut code = label(&value, super::tailwind_mono(11.5, 400), white(0.55));
        code.upper = true;
        scene.set_content(self.value, Content::Text(code));
        let swatch = swatch_look(&value, open);
        scene.set_content(self.swatch, Content::Box(swatch.clone()));
        scene.set_states(self.swatch, lit(&swatch, swatch.clone(), Some(SWATCH_PRESS / SWATCH_HOVER)));
        let change = tv("settings.appearance.changeColor", &named);
        scene.set_access(self.swatch, Access { expanded: Some(open), ..Access::new(Role::Button, &change) });
        let input = pressable(Focus::Stop, !custom);
        scene.set_input(self.reset, Input { disabled: false, inert: !custom, ..input });
        scene.set_access(self.reset, Access::new(Role::Button, &tv("settings.appearance.resetColor", &named)));
        scene.set(self.reset, Property::Opacity, if custom { 1.0 } else { 0.25 });
        self.drawn = Some(drawn);
        self.shade(scene);
    }

    // Brightens the reset button and its icon while hovered.
    fn shade(&self, scene: &mut Scene) {
        let hovered = self.reset_hovered;
        let fill = if hovered { white(0.1) } else { white(0.04) };
        scene.set_content(self.reset, Content::Box(plate(fill, Some((white(0.08), false)), RADIUS_SMALL)));
        ink_to(scene, self.reset_icon, RESET_INK, hovered);
    }

    // Opens or closes the color picker, saves picked colors, and resets to the game's own color.
    fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        if let Some(popover) = self.popover.as_mut() {
            match popover.event(cx, event) {
                Some(ColorOut::Changed(hex)) => {
                    set_playtime_color(cx, self.id, Some(&hex));
                    return true;
                }
                Some(ColorOut::Closed) => {
                    self.relook(cx);
                    return true;
                }
                Some(ColorOut::Gone) => {
                    self.popover = None;
                    self.relook(cx);
                    return true;
                }
                None => {}
            }
        }
        self.hint.event(cx, event);
        if let (Event::Hover { node, on }, Some(scene)) = (event, cx.scene()) {
            if *node == self.reset {
                self.reset_hovered = *on;
                self.shade(scene);
            }
            if *node == self.swatch {
                scene.animate(self.swatch, &[(Property::Scale, if *on { SWATCH_HOVER } else { 1.0 })], css(HOVER_MS));
            }
        }
        if activated(cx, self.swatch, event) {
            match self.popover.as_mut() {
                Some(popover) if !popover.closing() => popover.close(cx),
                Some(_) => {}
                None => {
                    let value = self.drawn.as_ref().map(|drawn| drawn.0.clone()).unwrap_or_default();
                    let label =
                        tv("settings.appearance.colorFor", &[("game", Arg::Text(game(self.id).name.to_string()))]);
                    let props = ColorProps { anchor: self.swatch, value, presets: color_presets(), label };
                    self.popover = ColorPopover::open(cx, props);
                }
            }
            self.relook(cx);
            return true;
        }
        let custom = self.drawn.as_ref().is_some_and(|drawn| drawn.1);
        if custom && activated(cx, self.reset, event) {
            set_playtime_color(cx, self.id, None);
            return true;
        }
        false
    }

    // Redraws the row with its current color, for when the picker opens or closes.
    fn relook(&mut self, cx: &mut Cx<'_>) {
        if let Some((value, custom, _)) = self.drawn.take() {
            self.dress(cx, value, custom);
        }
    }

    // Removes the row with its picker and hint.
    fn remove(self, cx: &mut Cx<'_>) {
        if let Some(popover) = self.popover {
            popover.remove(cx);
        }
        self.hint.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

pub struct GameColorsCard {
    pub node: NodeId,
    heading: GroupLabel,
    title: (NodeId, NodeId),
    chart: NodeId,
    pieces: Vec<Piece>,
    days: Vec<NodeId>,
    grid: NodeId,
    rows: Vec<ColorRow>,
}

struct Piece {
    slot: usize,
    base: NodeId,
    fresh: NodeId,
    color: Option<Color>,
}

impl Piece {
    // Adds one bar piece of the sample chart at the given height, still uncolored.
    fn plant(scene: &mut Scene, column: NodeId, slot: usize, minutes: f32) -> Piece {
        let base = scene.add(column, Content::Box(plate(white(0.0), None, 3.0)));
        scene.set_style(base, Style { size: (Dim::Auto, Dim::Px(minutes)), shrink: 0.0, ..flow() });
        let fresh = scene.add(base, Content::Box(plate(white(0.0), None, 3.0)));
        let cover = Style { position: Position::Absolute, inset: Edges::all(Dim::Px(0.0)), ..Style::default() };
        scene.set_style(fresh, cover);
        Piece { slot, base, fresh, color: None }
    }

    // Colors the bar piece, fading the new color in over the old one after the first time.
    fn tint(&mut self, scene: &mut Scene, color: Color) {
        match self.color.replace(color) {
            Some(was) if was == color => {}
            Some(was) => {
                scene.set_content(self.base, Content::Box(plate(was, None, 3.0)));
                scene.set_content(self.fresh, Content::Box(plate(color, None, 3.0)));
                scene.set(self.fresh, Property::Opacity, 0.0);
                scene.animate(self.fresh, &[(Property::Opacity, 1.0)], css(BAR_FADE_MS));
            }
            None => scene.set_content(self.fresh, Content::Box(plate(color, None, 3.0))),
        }
    }
}

// Adds the sample week's stacked bars and the weekday labels under them.
fn plant_week(scene: &mut Scene, chart: NodeId) -> (Vec<Piece>, Vec<NodeId>) {
    let (mut pieces, mut days) = (Vec::new(), Vec::new());
    for parts in sample_week() {
        let column = scene.add(chart, Content::Group);
        let stack = Style {
            direction: Direction::Column,
            justify: Align::End,
            gap: (0.0, 2.0),
            grow: 1.0,
            basis: Dim::Px(0.0),
            ..flow()
        };
        scene.set_style(column, stack);
        for (slot, minutes) in parts.into_iter().rev() {
            pieces.push(Piece::plant(scene, column, slot, minutes));
        }
        let day = scene.add(column, plain_text());
        let inset = Edges { top: Dim::Auto, right: Dim::Px(0.0), bottom: Dim::Px(-18.0), left: Dim::Px(0.0) };
        scene.set_style(day, Style { position: Position::Absolute, inset, ..Style::default() });
        days.push(day);
    }
    (pieces, days)
}

// Returns the sample week's play per day, each piece numbered by its color slot in order.
fn sample_week() -> Vec<Vec<(usize, f32)>> {
    let mut slot = 0;
    SAMPLE_WEEK_MINUTES
        .iter()
        .map(|day| {
            day.iter()
                .map(|minutes| {
                    slot += 1;
                    (slot - 1, *minutes)
                })
                .collect()
        })
        .collect()
}

impl GameColorsCard {
    // Tells the page the card follows customization, library and language changes.
    pub fn reads() -> Changed {
        Changed::CUSTOMIZATION | Changed::LIBRARY | Changed::LANGUAGE
    }

    // Builds the chart colors card with its sample chart beside the grid of game rows.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> GameColorsCard {
        let node = section_node(cx, parent);
        let heading = GroupLabel::plant(cx, node, LabelProps::default());
        let parts = cx.scene().map(|scene| {
            let body = card(scene, node, 0.0, 0.0);
            let row = Style { direction: Direction::Row, wrap: true, gap: (14.0, 14.0), ..flow() };
            scene.set_style(body, Style { padding: Edges::all(21.0), ..row });
            let left = scene.add(body, Content::Group);
            let left_style = Style {
                direction: Direction::Column,
                gap: (0.0, 10.0),
                grow: 0.0,
                shrink: 1.0,
                basis: Dim::Px(340.0),
                min: (Dim::Px(260.0), Dim::Auto),
                ..flow()
            };
            scene.set_style(left, left_style);
            let title = head_lines(scene, left);
            let chart = stage(scene, left);
            scene.set_content(chart, Content::Box(plate(black(0.3), Some((white(0.12), false)), RADIUS_UI)));
            let padding = Edges { top: 17.0, right: 17.0, bottom: 27.0, left: 17.0 };
            let bars_style =
                Style { size: (Dim::Auto, Dim::Px(170.0)), align: Align::End, gap: (10.0, 0.0), padding, ..flow() };
            scene.set_style(chart, bars_style);
            scene.set_clip(chart, Clip::None);
            let week = plant_week(scene, chart);
            let grid = scene.add(body, Content::Group);
            let grid_style = Style {
                display: Display::Grid,
                columns: Columns::Fill { min: 250.0 },
                gap: (16.0, 2.0),
                align: Align::Start,
                align_self: Some(Align::Start),
                grow: 1.0,
                basis: Dim::Px(360.0),
                min: (Dim::Px(0.0), Dim::Auto),
                ..flow()
            };
            scene.set_style(grid, grid_style);
            (title, chart, grid, week)
        });
        let none = ((node, node), node, node, (Vec::new(), Vec::new()));
        let (title, chart, grid, (pieces, days)) = parts.unwrap_or(none);
        let mut colors = GameColorsCard { node, heading, title, chart, pieces, days, grid, rows: Vec::new() };
        colors.update(cx, Changed::NONE);
        colors
    }

    // Rebuilds rows when the sidebar's games change, then recolors the rows, bars and day names.
    pub fn update(&mut self, cx: &mut Cx<'_>, _changed: Changed) {
        self.heading.set(cx, LabelProps { label: t("settings.appearance.gameColors"), ..LabelProps::default() });
        let listed = sidebar_games(cx.stores);
        let overrides = cx.stores.customization.playtime_color.clone();
        if listed.iter().ne(self.rows.iter().map(|row| &row.id)) {
            for row in self.rows.drain(..) {
                row.remove(cx);
            }
            for id in &listed {
                if let Some(row) = ColorRow::plant(cx, self.grid, *id) {
                    self.rows.push(row);
                }
            }
        }
        for row in &mut self.rows {
            let custom = is_game_color(overrides.get(&row.id).map(String::as_str));
            row.dress(cx, color_text(row.id, &overrides), custom);
        }
        let days = weekday_labels();
        let Some(scene) = cx.scene() else {
            return;
        };
        dress_heading(
            scene,
            self.title,
            ("settings.appearance.chartColors", "settings.appearance.gameColorsDescription"),
        );
        scene.set_access(self.chart, Access::new(Role::Image, &t("settings.appearance.chartPreviewLabel")));
        for piece in &mut self.pieces {
            let id = listed.get(piece.slot % listed.len().max(1)).copied().unwrap_or(GameId::ALL[0]);
            piece.tint(scene, game_color(id.as_str(), overrides.get(&id).map(String::as_str)));
        }
        for (node, day) in self.days.iter().zip(days) {
            let mut words = label(&day, super::sans(10.0, 400), white(0.45));
            words.centered = true;
            scene.set_content(*node, Content::Text(words));
        }
    }

    // Passes the event to every color row, telling whether one took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        self.rows.iter_mut().any(|row| row.event(cx, event))
    }

    // Removes every color row and the card's section.
    pub fn remove(self, cx: &mut Cx<'_>) {
        for row in self.rows {
            row.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Home Preview ------------
// The Appearance tab's previews: the Home screen drawn at the default window size and scaled down as a whole, with
// the Home screen switches applied, and the corner tags and the icon card's scene the Appearance cards draw.

const WIN: (f32, f32) = (1280.0, 720.0);
const PREVIEW_W: f32 = 480.0;
const NEWS_CARD: (f32, f32) = (414.0, 162.0);
const LOGO: f32 = 32.0;
const RAIL_ICON: f32 = 34.0;
const SCALE: f32 = PREVIEW_W / WIN.0;
const SHADE: Color = Color { r: 8, g: 8, b: 12, a: 0.0 };
const START_INK: Color = Color { r: 0x11, g: 0x11, b: 0x11, a: 1.0 };
const SOCIALS: [&[&str]; 3] = [BRAND_DISCORD, BRAND_YOUTUBE, BRAND_X];
const TITLE_WIDTHS: [f32; 3] = [72.0, 58.0, 66.0];

// ------------ What It Shows ------------
// A wallpaper that moves shows its still; the four switches hide their parts; the rail shows the page buttons the
// sidebar switches leave and the games it lists (every game while the list is empty).

// Returns the game's wallpaper as a still, using the default picture when the chosen one is a video.
pub fn still_of(id: GameId, stores: &Stores) -> MediaSrc {
    let remote = stores.remote.media.get(&id);
    match wallpaper_for(id, stores.customization.wallpaper.get(&id), remote, false) {
        MediaSrc::Video(_) => wallpaper_for(id, None, remote, false),
        chosen => chosen,
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Look {
    game: GameId,
    still: MediaSrc,
    socials: bool,
    actions: bool,
    news: bool,
    playtime: bool,
    nav: Vec<(View, &'static [&'static str])>,
    games: Vec<(GameId, Option<Source>)>,
    version: Option<(String, String)>,
    minutes: f64,
    words: [String; 5],
}

// Tells whether a Home part is shown, which is when its hide switch is not on.
fn shown(stores: &Stores, key: &str) -> bool {
    stores.settings.value(key) != "true"
}

// Returns the rail's games with their icons, or every main game while the sidebar list is empty.
fn rail_games(stores: &Stores) -> Vec<(GameId, Option<Source>)> {
    let library = &stores.library.visible;
    let visible = if library.is_empty() { GameId::BASE.to_vec() } else { library.clone() };
    visible.into_iter().map(|id| (id, icon_src_for(id, &stores.customization.game_icons))).collect()
}

// Gathers everything the preview draws for the game from the settings, library and playtime.
fn look_of(cx: &Cx<'_>, game: GameId) -> Look {
    let stores: &Stores = cx.stores;
    let games = rail_games(stores);
    let version = shown(stores, "hideSidebarVersion").then(|| {
        let app = &stores.ui.app_version;
        (channel_label(stores.ui.build_type), if app.is_empty() { String::new() } else { format!("v{app}") })
    });
    Look {
        game,
        still: still_of(game, stores),
        socials: shown(stores, "hideSocials"),
        actions: shown(stores, "hideBottomRightButtons"),
        news: shown(stores, "hideNewsPanel"),
        playtime: shown(stores, "hidePlaytime"),
        nav: rail_nav(&stores.settings).into_iter().map(|(view, shape, ..)| (view, shape)).collect(),
        games,
        version,
        minutes: stores.playtime.data.pill.get(game.as_str()).map_or(0.0, |pill| pill.all_time_minutes),
        words: [
            t("home.news.title"),
            t("home.startBar.buttons.launch"),
            t("common.playtime"),
            t("home.communityTools.title"),
            t("home.quickSettings.title"),
        ],
    }
}

// ------------ Pictures ------------
// The preview's pictures with the looks and sizes it draws them at, which the page preload warms: the still at the
// window size it is scaled down from and in the news card's banner, the logo and the rail's game icons.

// Returns the launcher logo as the rail draws it, or nothing when the asset is missing.
fn logo() -> Option<ImageLook> {
    let look = |source| ImageLook { fit: Fit::Contain, radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) };
    assets::source("/icons/app.png").map(look)
}

// Returns the look a rail game icon is drawn with, cover-fitted with rounded corners.
fn game_icon(source: Source) -> ImageLook {
    ImageLook { fit: Fit::Cover, radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) }
}

// Lists the preview's pictures with the sizes it draws them at, for the page preload to warm.
pub fn pictures(stores: &Stores, game: GameId) -> Vec<(ImageLook, (f32, f32))> {
    let still = media_look(&still_of(game, stores));
    let mut pictures: Vec<(ImageLook, (f32, f32))> = still.iter().map(|look| (look.clone(), WIN)).collect();
    if shown(stores, "hideNewsPanel") {
        pictures.extend(still.map(|look| (look, NEWS_CARD)));
    }
    pictures.extend(logo().map(|look| (look, (LOGO, LOGO))));
    let icons = rail_games(stores).into_iter().filter_map(|(_, source)| source);
    pictures.extend(icons.map(|source| (game_icon(source), (RAIL_ICON, RAIL_ICON))));
    pictures
}

// ------------ Drawing Pieces ------------

// Returns a pixel dimension for the value.
fn px(value: f32) -> Dim {
    Dim::Px(value)
}

// Builds the four edges from top, right, bottom and left values.
fn edges(top: Dim, right: Dim, bottom: Dim, left: Dim) -> Edges<Dim> {
    Edges { top, right, bottom, left }
}

// Returns the panel glass scaled down for the preview, with the chosen sides and an optional shadow.
fn glass(radius: Corners, sides: Sides, shadow: bool) -> Content {
    let mut look = super::glass(Recipe::Panel);
    (look.radius, look.blur) = (radius, look.blur * SCALE);
    if let Some(border) = look.border.as_mut() {
        border.sides = sides;
        (border.width, border.color.a) = (border.width / SCALE, border.color.a * SCALE);
    }
    if shadow {
        look.shadows = vec![SHADOW_2XL];
    }
    Content::Glass(look)
}

// Plants an icon of the given shape, size and colour.
fn icon(scene: &mut Scene, parent: NodeId, shape: &'static [&'static str], size: f32, color: Color) -> NodeId {
    plant_icon(scene, parent, Icon { shape, size, spin: false }, color)
}

// Plants a line of text at the given size, weight and colour.
fn text(scene: &mut Scene, parent: NodeId, words: &str, size: f32, weight: u16, color: Color) -> NodeId {
    let node = scene.add(parent, Content::Text(label(words, super::sans(size, weight), color)));
    scene.set_style(node, flow());
    node
}

// Plants a square tile of the given fill and corner radius that centres what it holds.
fn tile(scene: &mut Scene, parent: NodeId, side: f32, fill: Color, radius: f32) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(fill, None, radius)));
    let middle = Align::Center;
    scene.set_style(node, Style { size: (px(side), px(side)), align: middle, justify: middle, shrink: 0.0, ..flow() });
    node
}

// Returns a filled icon path in the given colour on a 24 px view box.
fn filled_path(shape: &'static [&'static str], color: Color) -> PathLook {
    PathLook {
        shape: Shape::Icon(shape),
        view: (24.0, 24.0),
        stroke: None,
        fill: Some(Fill::Solid(color)),
        round: true,
        fixed_stroke: false,
    }
}

// Plants a still wallpaper filling its parent, drawing nothing for a video.
pub fn plant_still(scene: &mut Scene, parent: NodeId, still: &MediaSrc, radius: Corners) {
    let fills = |scene: &mut Scene, fill: Fill| {
        let node = scene.add(parent, Content::Box(BoxLook { fill, radius, ..BoxLook::default() }));
        scene.set_style(node, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    };
    match still {
        MediaSrc::Image(source) => {
            let look = ImageLook { fit: Fit::Cover, radius, ..ImageLook::of(source.clone()) };
            let node = scene.add(parent, Content::Image(look));
            scene.set_style(node, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
        }
        MediaSrc::Gradient { wash, glow } => {
            fills(scene, wash.clone());
            fills(scene, glow.clone());
        }
        MediaSrc::Video(_) => {}
    }
}

// ------------ The Preview ------------
// The wallpaper stays and crossfades; everything over it is planted again when what it shows changes. Nothing in it
// takes the pointer or the focus, and screen readers hear one image.

pub struct HomePreview {
    pub node: NodeId,
    wallpaper: CrossfadeMedia,
    chrome: Option<NodeId>,
    stage: NodeId,
    look: Option<Look>,
}

impl HomePreview {
    // Returns the stores whose changes can alter what the preview shows.
    pub fn reads() -> Changed {
        Changed::SETTINGS
            | Changed::CUSTOMIZATION
            | Changed::REMOTE
            | Changed::LIBRARY
            | Changed::UI
            | Changed::PLAYTIME
            | Changed::SESSION
            | Changed::LANGUAGE
    }

    // Plants the scaled-down Home preview with its crossfading wallpaper and the parts over it.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, game: GameId) -> HomePreview {
        let look = look_of(cx, game);
        let (node, stage) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Box(plate(STAGE, Some((white(0.12), false)), RADIUS_UI)));
                let size = (px(PREVIEW_W + 2.0), px(WIN.1 * SCALE + 2.0));
                scene.set_style(node, Style { size, padding: Edges::all(1.0), shrink: 0.0, ..flow() });
                scene.set_clip(node, Clip::Rounded(Corners::all(RADIUS_UI)));
                scene.set_input(node, Input { hit: Hit::None, ..Input::default() });
                scene.set_access(node, Access::new(Role::Image, &t("settings.appearance.homePreviewLabel")));
                let stage = scene.add(node, Content::Group);
                scene.set_style(stage, absolute(edges(px(1.0), Dim::Auto, Dim::Auto, px(1.0)), (px(WIN.0), px(WIN.1))));
                scene.set_origin(stage, (0.0, 0.0));
                scene.set(stage, Property::Scale, SCALE);
                (node, stage)
            }
            None => (parent, parent),
        };
        let props = CrossfadeProps {
            src: look.still.clone(),
            playing: false,
            instant: false,
            wave: None,
            mask: None,
            takes_failures: false,
            at: None,
            quick: false,
        };
        let wallpaper = CrossfadeMedia::plant(cx, stage, props);
        let mut preview = HomePreview { node, wallpaper, chrome: None, stage, look: None };
        preview.update(cx, game);
        preview
    }

    // Crossfades the wallpaper and plants the parts again, doing nothing when the look is unchanged.
    pub fn update(&mut self, cx: &mut Cx<'_>, game: GameId) {
        let look = look_of(cx, game);
        if self.look.as_ref() == Some(&look) {
            return;
        }
        let props = CrossfadeProps {
            src: look.still.clone(),
            playing: false,
            instant: false,
            wave: None,
            mask: None,
            takes_failures: false,
            at: None,
            quick: false,
        };
        self.wallpaper.set(cx, props);
        let Some(scene) = cx.scene() else {
            return;
        };
        scene.set_access(self.node, Access::new(Role::Image, &t("settings.appearance.homePreviewLabel")));
        if let Some(chrome) = self.chrome.take() {
            scene.remove(chrome);
        }
        self.chrome = Some(chrome(scene, self.stage, &look));
        self.look = Some(look);
    }

    // Passes the event to the wallpaper crossfade and tells whether it took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        self.wallpaper.event(cx, event).is_some()
    }

    // Removes the preview and releases its wallpaper.
    pub fn remove(self, cx: &mut Cx<'_>) {
        self.wallpaper.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// Plants the shade, rail and every Home part the switches leave over the wallpaper.
fn chrome(scene: &mut Scene, stage: NodeId, look: &Look) -> NodeId {
    let root = scene.add(stage, Content::Group);
    scene.set_style(root, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    let stops = vec![(0.0, Color { a: 0.28, ..SHADE }), (0.3, SHADE), (1.0, Color { a: 0.45, ..SHADE })];
    let shade =
        scene.add(root, Content::Box(BoxLook { fill: Fill::Linear { angle: 180.0, stops }, ..BoxLook::default() }));
    scene.set_style(shade, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    let row = scene.add(root, Content::Group);
    scene.set_style(row, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    plant_rail(scene, row, look);
    let main = scene.add(row, Content::Group);
    scene.set_style(main, Style { grow: 1.0, min: (px(0.0), Dim::Auto), ..flow() });
    if look.socials {
        plant_socials(scene, main);
    }
    if look.actions {
        plant_actions(scene, main, look);
    }
    let corner = scene.add(main, Content::Group);
    let place = edges(Dim::Auto, Dim::Auto, px(22.0), px(18.0));
    let column = Style {
        direction: Direction::Column,
        align: Align::Start,
        gap: (0.0, 12.0),
        ..absolute(place, (Dim::Auto, Dim::Auto))
    };
    scene.set_style(corner, column);
    if look.news {
        plant_news(scene, corner, look);
    }
    plant_start(scene, corner, look);
    plant_window_buttons(scene, root);
    root
}

// ------------ The Rail ------------

// Plants the rail with the logo, page buttons, game icons and the version block at its foot.
fn plant_rail(scene: &mut Scene, parent: NodeId, look: &Look) {
    let aside = scene.add(parent, Content::Group);
    scene.set_style(aside, Style { size: (px(60.0), Dim::Auto), direction: Direction::Column, shrink: 0.0, ..flow() });
    let mut rail_glass = super::glass(Recipe::Rail);
    rail_glass.blur *= SCALE;
    let backdrop = scene.add(aside, Content::Glass(rail_glass));
    scene.set_style(backdrop, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
    let inner = scene.add(aside, Content::Group);
    let padding = Edges { top: 13.0, right: 0.0, bottom: 11.0, left: 0.0 };
    let column = Style {
        direction: Direction::Column,
        align: Align::Center,
        grow: 1.0,
        padding,
        min: (Dim::Auto, px(0.0)),
        ..flow()
    };
    scene.set_style(inner, column);
    let logo = scene.add(inner, logo().map_or(Content::Group, Content::Image));
    let below = Edges { bottom: px(14.0), ..Edges::all(px(0.0)) };
    scene.set_style(logo, Style { size: (px(LOGO), px(LOGO)), margin: below, shrink: 0.0, ..flow() });
    let nav = scene.add(inner, Content::Group);
    scene.set_style(
        nav,
        Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 6.0), shrink: 0.0, ..flow() },
    );
    for (view, shape) in &look.nav {
        let active = *view == View::Home;
        let button = tile(scene, nav, 40.0, white(if active { 0.08 } else { 0.0 }), RADIUS_UI);
        if active {
            pill(scene, button, (3.0, 22.0, 9.0), 1.0);
        }
        icon(scene, button, shape, 18.0, white(if active { 1.0 } else { 0.6 }));
    }
    let rule = scene.add(inner, Content::Box(plate(white(0.1), None, 0.0)));
    let above = Edges { top: px(11.0), ..Edges::all(px(0.0)) };
    scene.set_style(rule, Style { size: (px(26.0), px(1.0)), margin: above, shrink: 0.0, ..flow() });
    let rail = ScrollLook { axis: Axis::Vertical, bar: Bar::None, fade: 12.0, contain: true };
    let list_scroll = scene.add(inner, Content::Scroll(rail));
    let (min, align_self) = ((Dim::Auto, px(0.0)), Some(Align::Stretch));
    scene.set_style(list_scroll, Style { grow: 1.0, min, align_self, direction: Direction::Column, ..flow() });
    let list = scene.add(list_scroll, Content::Group);
    let padding = Edges { top: 12.0, right: 0.0, bottom: 12.0, left: 0.0 };
    let rows = Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 6.0), padding, ..flow() };
    scene.set_style(list, rows);
    for (id, source) in &look.games {
        let active = *id == look.game;
        let button = tile(scene, list, 40.0, white(if active { 0.08 } else { 0.0 }), RADIUS_UI);
        if active {
            pill(scene, button, (2.0, 18.0, 11.0), 0.8);
        }
        let image = source.clone().map_or(Content::Group, |source| Content::Image(game_icon(source)));
        let image = scene.add(button, image);
        scene.set_style(image, Style { size: (px(RAIL_ICON), px(RAIL_ICON)), ..flow() });
    }
    if let Some((channel, version)) = &look.version {
        let block = scene.add(inner, Content::Group);
        let auto_top = Edges { top: Dim::Auto, ..Edges::all(px(0.0)) };
        let style = Style {
            direction: Direction::Column,
            align: Align::Center,
            gap: (0.0, 5.0),
            margin: auto_top,
            shrink: 0.0,
            ..flow()
        };
        scene.set_style(block, style);
        let mut upper = label(channel, super::sans(9.0, 500), white(0.5));
        (upper.upper, upper.tracking_em) = (true, 0.1);
        let node = scene.add(block, Content::Text(upper));
        scene.set_style(node, flow());
        if !version.is_empty() {
            let mut line = label(version, super::sans(9.0, 400), white(0.5));
            line.tracking_em = 0.06;
            let node = scene.add(block, Content::Text(line));
            scene.set_style(node, flow());
        }
    }
}

// Plants the accent pill that marks the active rail button.
fn pill(scene: &mut Scene, parent: NodeId, (width, height, top): (f32, f32, f32), opacity: f32) {
    let radius = Corners { tl: 0.0, tr: width, br: width, bl: 0.0 };
    let node = scene.add(parent, Content::Box(BoxLook { fill: accent_grad(), radius, ..BoxLook::default() }));
    scene.set_style(node, absolute(edges(px(top), Dim::Auto, Dim::Auto, px(-10.0)), (px(width), px(height))));
    scene.set(node, Property::Opacity, opacity);
}

// ------------ Home's Pieces ------------

// Plants the social links strip on the right edge.
fn plant_socials(scene: &mut Scene, parent: NodeId) {
    let height = SOCIALS.len() as f32 * 48.0 + 16.0;
    let radius = Corners { tl: 11.0, tr: 0.0, br: 0.0, bl: 11.0 };
    let sides = Sides { right: false, ..Sides::all() };
    let strip = scene.add(parent, glass(radius, sides, false));
    let place = edges(Dim::Pct(45.0), px(0.0), Dim::Auto, Dim::Auto);
    let margin = Edges { top: px(-height / 2.0), ..Edges::all(px(0.0)) };
    let style = Style {
        direction: Direction::Column,
        padding: Edges { top: 8.0, bottom: 8.0, ..Edges::all(0.0) },
        margin,
        ..absolute(place, (px(56.0), px(height)))
    };
    scene.set_style(strip, style);
    for mark in SOCIALS {
        let item = scene.add(strip, Content::Group);
        let margin = Edges { top: px(2.0), right: px(6.0), bottom: px(2.0), left: px(6.0) };
        let padding = Edges { left: 10.0, right: 10.0, ..Edges::all(0.0) };
        scene.set_style(
            item,
            Style { size: (Dim::Auto, px(44.0)), align: Align::Center, margin, padding, shrink: 0.0, ..flow() },
        );
        let holder = tile(scene, item, 24.0, white(0.0), 0.0);
        let path = scene.add(holder, Content::Path(filled_path(mark, white(0.9))));
        scene.set_style(path, Style { size: (px(22.0), px(22.0)), ..flow() });
    }
}

// Plants a glass pop-out button of the given width at the bottom of Home.
fn pop(scene: &mut Scene, parent: NodeId, width: f32) -> NodeId {
    let node = scene.add(parent, glass(Corners::all(RADIUS_UI), Sides::all(), true));
    let rise = Edges { top: px(-2.0), ..Edges::all(px(0.0)) };
    let style = Style { size: (px(width), px(48.0)), align: Align::Center, margin: rise, shrink: 0.0, ..flow() };
    scene.set_style(node, style);
    scene.set_clip(node, Clip::Rounded(Corners::all(RADIUS_UI)));
    node
}

// Plants the community tools and quick settings buttons in the bottom right.
fn plant_actions(scene: &mut Scene, parent: NodeId, look: &Look) {
    let row = scene.add(parent, Content::Group);
    let place = edges(Dim::Auto, px(16.0), px(22.0), Dim::Auto);
    scene.set_style(row, Style { align: Align::End, gap: (10.0, 0.0), ..absolute(place, (Dim::Auto, Dim::Auto)) });
    for (shape, words) in [(USERS, &look.words[3]), (SETTINGS, &look.words[4])] {
        let holder = pop(scene, row, 236.0);
        let line = scene.add(holder, Content::Group);
        let padding = Edges { left: 13.0, right: 13.0, ..Edges::all(0.0) };
        scene.set_style(line, Style { align: Align::Center, gap: (10.0, 0.0), padding, grow: 1.0, ..flow() });
        let square = tile(scene, line, 28.0, white(0.07), RADIUS_TILE);
        icon(scene, square, shape, 15.0, white(0.7));
        let mut name = label(words, super::sans(13.0, 500), white(1.0));
        name.trim = Trim::Ellipsis;
        let node = scene.add(line, Content::Text(name));
        scene.set_style(node, Style { grow: 1.0, min: (px(0.0), Dim::Auto), ..flow() });
        icon(scene, line, CHEVRON_UP, 16.0, white(0.45));
    }
}

// Plants the news card with the still as its banner and placeholder title lines.
fn plant_news(scene: &mut Scene, parent: NodeId, look: &Look) {
    let card = scene.add(parent, glass(Corners::all(11.0), Sides::all(), true));
    scene.set_style(card, Style { size: (px(NEWS_CARD.0), Dim::Auto), direction: Direction::Column, ..flow() });
    scene.set_clip(card, Clip::Rounded(Corners::all(11.0)));
    let banner = scene.add(card, Content::Box(plate(black(0.3), None, 0.0)));
    scene.set_style(banner, Style { size: (Dim::Auto, px(NEWS_CARD.1)), ..flow() });
    plant_still(scene, banner, &look.still, Corners::default());
    let dots = scene.add(banner, Content::Group);
    scene.set_style(dots, absolute(edges(Dim::Auto, px(6.0), px(4.0), Dim::Auto), (Dim::Auto, Dim::Auto)));
    for (index, width) in [14.0, 4.0, 4.0].into_iter().enumerate() {
        let holder = scene.add(dots, Content::Group);
        let padding = Edges { left: 4.0, right: 4.0, ..Edges::all(0.0) };
        scene.set_style(holder, Style { size: (Dim::Auto, px(12.0)), align: Align::Center, padding, ..flow() });
        let dot = scene.add(holder, Content::Box(plate(white(if index == 0 { 1.0 } else { 0.5 }), None, 2.0)));
        scene.set_style(dot, Style { size: (px(width), px(4.0)), ..flow() });
    }
    let head = scene.add(card, Content::Group);
    let padding = Edges { top: 10.0, right: 15.0, bottom: 10.0, left: 15.0 };
    scene.set_style(head, Style { align: Align::Center, gap: (8.0, 0.0), padding, ..flow() });
    icon(scene, head, NEWSPAPER, 14.0, white(0.45));
    text(scene, head, &look.words[0], 12.5, 600, white(0.85));
    let body = scene.add(card, Content::Group);
    let padding = Edges { top: 4.0, right: 9.0, bottom: 10.0, left: 9.0 };
    let style = Style { direction: Direction::Column, padding, min: (Dim::Auto, px(106.0 + 14.0)), ..flow() };
    scene.set_style(body, style);
    for width in TITLE_WIDTHS {
        let line = scene.add(body, Content::Group);
        let padding = Edges { left: 7.0, right: 7.0, ..Edges::all(0.0) };
        let row = Style {
            size: (Dim::Auto, px(33.0)),
            align: Align::Center,
            justify: Align::Between,
            gap: (12.0, 0.0),
            padding,
            ..flow()
        };
        scene.set_style(line, row);
        let title = scene.add(line, Content::Box(plate(white(0.55), None, 3.0)));
        scene.set_style(title, Style { size: (Dim::Pct(width), px(10.0)), ..flow() });
        let date = scene.add(line, Content::Box(plate(white(0.3), None, 3.0)));
        scene.set_style(date, Style { size: (px(34.0), px(8.0)), shrink: 0.0, ..flow() });
    }
}

// Plants the Launch button and, when shown, the playtime pill beside it.
fn plant_start(scene: &mut Scene, parent: NodeId, look: &Look) {
    let row = scene.add(parent, Content::Group);
    scene.set_style(row, Style { align: Align::End, gap: (14.0, 0.0), ..flow() });
    let mut face = plate(white(1.0), None, 12.0);
    face.shadows = vec![START];
    let button = scene.add(row, Content::Box(face));
    let middle = Align::Center;
    scene.set_style(
        button,
        Style { size: (px(200.0), px(46.0)), align: middle, justify: middle, gap: (10.0, 0.0), ..flow() },
    );
    let play =
        scene.add(button, Content::Path(PathLook { stroke: Some((1.5, START_INK)), ..filled_path(PLAY, START_INK) }));
    scene.set_style(play, Style { size: (px(16.0), px(16.0)), ..flow() });
    let mut launch = label(&look.words[1], super::sans(15.0, 600), START_INK);
    launch.tracking_em = -0.005;
    let node = scene.add(button, Content::Text(launch));
    scene.set_style(node, flow());
    if look.playtime {
        let holder = pop(scene, row, 200.0);
        let line = scene.add(holder, Content::Group);
        let padding = Edges { left: 16.0, right: 16.0, ..Edges::all(0.0) };
        scene.set_style(line, Style { align: Align::Center, gap: (8.0, 0.0), padding, grow: 1.0, ..flow() });
        let clock = icon(scene, line, CLOCK_4, 14.0, white(1.0));
        scene.set(clock, Property::Opacity, 0.75);
        text(scene, line, &look.words[2], 13.0, 500, white(0.7));
        let total = text(scene, line, &fmt_hm(look.minutes), 14.0, 600, white(1.0));
        let auto_left = Edges { left: Dim::Auto, ..Edges::all(px(0.0)) };
        scene.set_style(total, Style { margin: auto_left, ..flow() });
    }
}

// Plants the notification and window buttons strip in the top right.
fn plant_window_buttons(scene: &mut Scene, parent: NodeId) {
    let strip = scene.add(parent, glass(Corners::all(RADIUS_UI), Sides::all(), false));
    let place = edges(px(12.0), px(14.0), Dim::Auto, Dim::Auto);
    let padding = Edges { top: 3.0, right: 7.0, bottom: 3.0, left: 7.0 };
    scene.set_style(strip, Style { align: Align::Center, padding, ..absolute(place, (Dim::Auto, Dim::Auto)) });
    for (shape, size) in [(BELL, 15.0), (MINUS, 15.0), (SQUARE, 14.0), (X, 15.0)] {
        let holder = tile(scene, strip, 30.0, white(0.0), RADIUS_KEY);
        icon(scene, holder, shape, size, white(1.0));
    }
}

// ------------ Card Stages ------------
// The Appearance cards' stages: the Default or Custom tag in a top corner, and the icon card's scene.
// The icon card shows a blurred, dimmed still, a five-game slice of the rail and the big icon with its name.

const RAIL_WINDOW: usize = 5;
const ICON_SHADOW: Shadow = Shadow { dx: 0.0, dy: 10.0, blur: 24.0, spread: -8.0, color: black(0.7), inset: false };
const ICON_RING: Shadow = Shadow { dx: 0.0, dy: 0.0, blur: 0.0, spread: 1.0, color: white(0.12), inset: false };
const BACKDROP_ZOOM: f32 = 1.1;
const BACKDROP_BLUR: f32 = 6.0;
const BACKDROP_DIM: f32 = 0.45;
pub const ICON_STAGE_MIN: f32 = 200.0;
pub const ICON_SIDE: f32 = 84.0;

// Returns up to five games around the picked one, kept inside the list.
pub fn rail_window(games: &[GameId], selected: GameId) -> Vec<GameId> {
    let at = games.iter().position(|id| *id == selected).unwrap_or(0);
    let start = at.saturating_sub(RAIL_WINDOW / 2).min(games.len().saturating_sub(RAIL_WINDOW));
    games.iter().skip(start).take(RAIL_WINDOW).copied().collect()
}

// Returns the pill-shaped panel glass the stage tags sit on.
fn tag_glass() -> Content {
    Content::Glass(GlassLook { radius: super::pill(22.0), ..super::glass(Recipe::Panel) })
}

pub struct StageTag {
    text: NodeId,
}

impl StageTag {
    // Plants an empty tag in the stage's top right or top left corner.
    pub fn plant(scene: &mut Scene, parent: NodeId, right: bool) -> StageTag {
        let node = scene.add(parent, tag_glass());
        let (side, away) = (px(10.0), Dim::Auto);
        let inset = if right { edges(side, side, away, away) } else { edges(side, away, away, side) };
        let padding = Edges { top: 5.0, right: 10.0, bottom: 5.0, left: 10.0 };
        scene.set_style(node, Style { padding, ..absolute(inset, (Dim::Auto, Dim::Auto)) });
        let text = scene.add(node, Content::Text(label("", super::sans(10.0, 600), white(0.85))));
        scene.set_style(text, flow());
        StageTag { text }
    }

    // Sets the tag's text to Custom or Default.
    pub fn dress(&self, scene: &mut Scene, custom: bool) {
        let key = if custom { "settings.appearance.customTag" } else { "settings.appearance.defaultTag" };
        let mut look = label(&t(key), super::sans(10.0, 600), white(0.85));
        (look.upper, look.tracking_em) = (true, 0.08);
        scene.set_content(self.text, Content::Text(look));
    }
}

struct RailTile {
    id: GameId,
    node: NodeId,
    glow: NodeId,
    image: Option<(NodeId, Option<Source>)>,
    active: Option<bool>,
}

impl RailTile {
    // Plants an empty rail tile with its hidden highlight.
    fn plant(scene: &mut Scene, parent: NodeId, id: GameId) -> RailTile {
        let node = tile(scene, parent, 34.0, white(0.0), RADIUS_TILE);
        let glow = scene.add(node, Content::Box(plate(white(0.08), None, RADIUS_TILE)));
        scene.set_style(glow, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
        RailTile { id, node, glow, image: None, active: None }
    }

    // Fades the tile's highlight to its state and replaces its icon only when the icon changed.
    fn dress(&mut self, scene: &mut Scene, active: bool, source: Option<Source>) {
        if self.active != Some(active) {
            let opacity = if active { 1.0 } else { 0.0 };
            match self.active {
                Some(_) => scene.animate(self.glow, &[(Property::Opacity, opacity)], css(HOVER_MS)),
                None => scene.set(self.glow, Property::Opacity, opacity),
            }
            self.active = Some(active);
        }
        if self.image.as_ref().is_some_and(|(_, shown)| *shown == source) {
            return;
        }
        if let Some((node, _)) = self.image.take() {
            scene.remove(node);
        }
        let image = source.clone().map_or(Content::Group, |source| {
            Content::Image(ImageLook { radius: Corners::all(RADIUS_SMALL), ..ImageLook::of(source) })
        });
        let node = scene.add(self.node, image);
        scene.set_style(node, Style { size: (px(24.0), px(24.0)), ..flow() });
        self.image = Some((node, source));
    }
}

pub struct IconStage {
    pub holder: NodeId,
    backdrop: CrossfadeMedia,
    list: NodeId,
    tiles: Vec<RailTile>,
    name: NodeId,
    tag: StageTag,
}

// Returns the crossfade settings for a still backdrop that never plays.
fn backdrop_props(src: MediaSrc) -> CrossfadeProps {
    CrossfadeProps {
        src,
        playing: false,
        instant: false,
        wave: None,
        mask: None,
        takes_failures: false,
        at: None,
        quick: false,
    }
}

impl IconStage {
    // Plants the icon card's stage, or nothing when there is no scene.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, still: MediaSrc) -> Option<IconStage> {
        let scene = cx.scene()?;
        let stage = scene.add(parent, Content::Box(plate(STAGE, Some((white(0.12), false)), RADIUS_UI)));
        scene.set_style(stage, Style { grow: 1.0, min: (Dim::Auto, px(ICON_STAGE_MIN)), ..flow() });
        scene.set_clip(stage, Clip::Rounded(Corners::all(RADIUS_UI)));
        let veil = scene.add(stage, Content::Group);
        scene.set_style(veil, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
        scene.set(veil, Property::Scale, BACKDROP_ZOOM);
        scene.set(veil, Property::Blur, BACKDROP_BLUR);
        let backdrop = CrossfadeMedia::plant(cx, veil, backdrop_props(still));
        let scene = cx.scene()?;
        let dim = scene.add(veil, Content::Box(plate(black(BACKDROP_DIM), None, 0.0)));
        scene.set_style(dim, absolute(Edges::all(px(0.0)), (Dim::Auto, Dim::Auto)));
        let rail = scene.add(stage, Content::Box(plate(RAIL, None, 0.0)));
        let padding = Edges { top: 12.0, bottom: 12.0, ..Edges::all(0.0) };
        let (middle, column) = (Align::Center, Direction::Column);
        let thin = (px(52.0), Dim::Auto);
        scene.set_style(
            rail,
            Style { size: thin, direction: column, align: middle, justify: middle, padding, ..flow() },
        );
        scene.set_clip(rail, Clip::Rounded(Corners::all(0.0)));
        scene.set_access(rail, Access { hidden: true, ..Access::new(Role::Group, "") });
        let list = scene.add(rail, Content::Group);
        scene.set_style(list, Style { direction: Direction::Column, gap: (0.0, 4.0), ..flow() });
        let center = scene.add(stage, Content::Group);
        let gap = (0.0, 10.0);
        let room = Edges::all(16.0);
        scene.set_style(
            center,
            Style { direction: column, align: middle, justify: middle, gap, padding: room, grow: 1.0, ..flow() },
        );
        let mut frame = plate(white(0.0), None, 18.0);
        frame.shadows = vec![ICON_RING, ICON_SHADOW];
        let holder = scene.add(center, Content::Box(frame));
        scene.set_style(holder, Style { size: (px(ICON_SIDE), px(ICON_SIDE)), shrink: 0.0, ..flow() });
        scene.set_clip(holder, Clip::Rounded(Corners::all(18.0)));
        let name = scene.add(center, Content::Text(label("", super::sans(13.0, 500), white(1.0))));
        scene.set_style(name, flow());
        let tag = StageTag::plant(scene, stage, true);
        Some(IconStage { holder, backdrop, list, tiles: Vec::new(), name, tag })
    }

    // Updates the backdrop, tag, name and rail tiles, keeping tiles for games still shown.
    pub fn dress(
        &mut self,
        cx: &mut Cx<'_>,
        still: MediaSrc,
        rail: Vec<(GameId, bool, Option<Source>)>,
        name: &str,
        custom: bool,
    ) {
        self.backdrop.set(cx, backdrop_props(still));
        let Some(scene) = cx.scene() else {
            return;
        };
        self.tag.dress(scene, custom);
        let mut words = label(name, super::sans(13.0, 500), white(1.0));
        words.centered = true;
        scene.set_content(self.name, Content::Text(words));
        if rail.iter().map(|shown| shown.0).ne(self.tiles.iter().map(|tile| tile.id)) {
            let (mut kept, gone): (Vec<RailTile>, Vec<RailTile>) =
                self.tiles.drain(..).partition(|tile| rail.iter().any(|shown| shown.0 == tile.id));
            for tile in gone {
                scene.remove(tile.node);
            }
            for (index, (id, ..)) in rail.iter().enumerate() {
                let tile = match kept.iter().position(|tile| tile.id == *id) {
                    Some(at) => kept.remove(at),
                    None => RailTile::plant(scene, self.list, *id),
                };
                scene.reorder(tile.node, index);
                self.tiles.push(tile);
            }
        }
        for (tile, (_, active, source)) in self.tiles.iter_mut().zip(rail) {
            tile.dress(scene, active, source);
        }
    }

    // Passes the event to the backdrop crossfade and tells whether it took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        self.backdrop.event(cx, event).is_some()
    }

    // Releases the backdrop crossfade, leaving the stage nodes to the owner.
    pub fn remove(self, cx: &mut Cx<'_>) {
        self.backdrop.remove(cx);
    }
}

// ------------ Overlay Panel ------------
// The Overlay tab of Settings. Turns the in-game overlay on, sets its shortcuts, and covers screenshot and
// recording options including which audio (even Discord voice) goes into clips.

const NOTE_MEASURE: f32 = 72.0;
const TRACKS_WIDTH: f32 = 460.0;
const INFO_INK: Ink = Ink { rest: white(0.55), hover: white(1.0) };
const TRACK_INK: Ink = Ink { rest: white(0.65), hover: white(1.0) };

// Returns the Overlay tab's settings in the named group, in table order.
fn overlay_rows(group: &str) -> Vec<&'static Setting> {
    section(SettingsCategory::Overlay).settings.iter().filter(|row| row.group == Some(group)).collect()
}

// Returns the icon an audio track wears, a speaker for any track it does not know.
fn track_icon(id: &str) -> &'static [&'static str] {
    match id {
        "mic" => MIC,
        "game" => GAMEPAD_2,
        "discord" => MESSAGE_CIRCLE,
        _ => VOLUME_2,
    }
}

// Tells whether a change to the setting means the overlay config must be read again.
fn reloads_on(key: &str) -> bool {
    key.starts_with("overlay") || key == "launchAction"
}

// Returns the sorted overlay and launch action settings, to spot when one changed.
fn watched_settings(stores: &Stores) -> Vec<(String, String)> {
    let mut watched: Vec<(String, String)> =
        stores.settings.values.iter().filter(|(key, _)| reloads_on(key)).map(|(k, v)| (k.clone(), v.clone())).collect();
    watched.sort();
    watched
}

// Returns the screenshot rows, with the quality row only while the format is JPEG.
fn shot_rows(values: &Stores) -> Vec<&'static Setting> {
    let jpeg = values.settings.value("overlayShotFormat") == "jpeg";
    overlay_rows("common.screenshots").into_iter().filter(|row| row.id != "overlayShotQuality" || jpeg).collect()
}

// Pushes a notification into the list and marks the notifications as changed.
fn push(stores: &mut Stores, kind: NotifType, title: String, text: String) {
    stores.notifications.push(Notice::new(kind, title, text), now_ms());
    stores.changed.insert(Changed::NOTIFICATIONS);
}

// ------------ Reading ------------
// The config and the loader's own shortcuts are read again when the tab opens, when an overlay setting changes and
// when the loader's file changes (that event refreshes the store). The loader answers for the game it picks.

#[derive(Default)]
struct Reads {
    failed: bool,
    loader_game: Option<GameId>,
    unbound: Vec<LoaderSetting>,
}

// Reads the overlay config and the loader's settings again, storing them for the game the loader picks.
fn load(cx: &mut Cx<'_>) {
    get_overlay_config(cx, |cx, _, config| {
        cx.ui.slot::<Reads>().failed = config.is_none();
        cx.stores.changed.insert(Changed::OVERLAY);
        store::set_config(cx.stores, config);
    });
    get_loader_settings(cx, None, |cx, _, read| {
        let game = read.game_id.as_deref().and_then(|id| id.parse::<GameId>().ok());
        let reads = cx.ui.slot::<Reads>();
        reads.loader_game = game;
        match game {
            Some(id) => {
                reads.unbound.clear();
                store::set_loader(cx.stores, id, read.rows);
            }
            None => {
                reads.unbound = read.rows;
                cx.stores.changed.insert(Changed::LOADER);
            }
        }
    });
}

// Returns the loader's game and its key shortcuts, from the store or from the unbound read.
fn loader_keys(cx: &mut Cx<'_>) -> (Option<GameId>, Vec<LoaderSetting>) {
    let reads = cx.ui.slot::<Reads>();
    let game = reads.loader_game;
    let rows = match game {
        Some(id) => cx.stores.overlay.loader.get(&id).cloned().unwrap_or_default(),
        None => reads.unbound.clone(),
    };
    (game, rows.into_iter().filter(|row| row.kind == LoaderSettingKind::Key).collect())
}

// ------------ Notes And Slots ------------
// A slot is an empty column a part plants into, so optional parts keep their place in a box. A note is the dimmed
// line under a row, indented to its text.

// Plants an empty column that an optional part plants into later.
fn slot(scene: &mut Scene, parent: NodeId) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { direction: Direction::Column, ..flow() });
    node
}

struct Note {
    node: NodeId,
    text: NodeId,
}

impl Note {
    // Plants an empty dimmed note indented to the row text.
    fn plant(scene: &mut Scene, parent: NodeId) -> Note {
        let node = scene.add(parent, Content::Box(plate(black(0.12), None, 0.0)));
        let padding = Edges { top: 12.0, right: 20.0, bottom: 12.0, left: 68.0 };
        scene.set_style(node, Style { align: Align::Start, padding, ..flow() });
        let text = scene.add(node, plain_text());
        Note { node, text }
    }

    // Sets the note's words, wrapped to the note's line length.
    fn dress(&self, scene: &mut Scene, words: &str, measure: f32) {
        let mut look = label(words, super::sans(12.5, 400), white(0.55));
        (look.line_height, look.wrap) = (super::LEADING_SNUG, Some(NOTE_MEASURE * measure));
        scene.set_content(self.text, Content::Text(look));
        scene.set_style(self.text, Style { max: (Dim::Px(NOTE_MEASURE * measure), Dim::Auto), ..flow() });
    }
}

// ------------ Shortcut Rows ------------
// A row per shortcut: its key caps in a button, which listens for a new shortcut when pressed ("Press shortcut...")
// and, when the shortcut differs from its default, a Reset button.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bound {
    Overlay,
    Loader,
}

#[derive(Clone, Debug, PartialEq)]
struct ShortcutLook {
    title: String,
    description: Option<String>,
    accelerator: String,
    default: String,
    capturing: bool,
    disabled: bool,
}

struct ShortcutRow {
    id: String,
    bound: Bound,
    card: SettingCard,
    reset: Option<ActionButton>,
    button: NodeId,
    inside: Vec<NodeId>,
    keys: Option<Keys>,
    look: Option<ShortcutLook>,
}

// Returns the shortcut button's frame, bright while listening and lighter on hover.
fn capture_frame(capturing: bool, hovered: bool) -> BoxLook {
    match (capturing, hovered) {
        (true, _) => plate(white(0.12), Some((white(1.0), false)), RADIUS_UI),
        (false, true) => plate(white(0.09), Some((white(0.25), false)), RADIUS_UI),
        (false, false) => plate(white(0.05), Some((white(0.15), false)), RADIUS_UI),
    }
}

impl ShortcutRow {
    // Plants a shortcut card with an empty key button.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, id: &str, bound: Bound) -> ShortcutRow {
        let card = SettingCard::plant(cx, parent, CardProps::default());
        let button = match cx.scene() {
            Some(scene) => {
                let node = scene.add(card.control, plain_box());
                let padding = Edges { top: 5.0, right: 9.0, bottom: 5.0, left: 9.0 };
                let style =
                    Style { align: Align::Center, gap: (5.0, 0.0), padding, min: (Dim::Auto, Dim::Px(34.0)), ..flow() };
                scene.set_style(node, style);
                node
            }
            None => card.control,
        };
        ShortcutRow { id: id.to_string(), bound, card, reset: None, button, inside: Vec::new(), keys: None, look: None }
    }

    // Updates the card, the Reset button and the key caps or placeholder words, skipping an unchanged look.
    fn dress(&mut self, cx: &mut Cx<'_>, look: ShortcutLook) {
        if self.look.as_ref() == Some(&look) {
            return;
        }
        let icon = Some(Icon { shape: KEYBOARD, size: 18.0, spin: false });
        let card = CardProps {
            title: look.title.clone(),
            description: look.description.clone(),
            icon,
            disabled: look.disabled,
            ..CardProps::default()
        };
        self.card.set(cx, card);
        let changed = !look.default.is_empty() && look.accelerator != look.default;
        match (changed, self.reset.as_mut()) {
            (true, Some(_)) => {}
            (true, None) => {
                let props = ButtonProps { label: t("common.reset"), ..ButtonProps::default() };
                let reset = ActionButton::plant(cx, self.card.control, props);
                if let Some(scene) = cx.scene() {
                    scene.reorder(reset.node, 0);
                }
                self.reset = Some(reset);
            }
            (false, _) => {
                if let Some(reset) = self.reset.take() {
                    reset.remove(cx);
                }
            }
        }
        let redraw = self
            .look
            .as_ref()
            .is_none_or(|old| (old.capturing, &old.accelerator) != (look.capturing, &look.accelerator));
        if redraw {
            if let Some(keys) = self.keys.take() {
                keys.remove(cx);
            }
            if let Some(scene) = cx.scene() {
                for node in self.inside.drain(..) {
                    scene.remove(node);
                }
            }
            let words = match (look.capturing, look.accelerator.is_empty()) {
                (true, _) => Some((t("overlay.settings.pressShortcut"), white(1.0))),
                (false, true) => Some((t("settings.overlay.notSet"), white(0.7))),
                (false, false) => None,
            };
            match words {
                Some((words, tone)) => {
                    if let Some(scene) = cx.scene() {
                        let text = scene.add(self.button, Content::Text(label(&words, super::sans(12.5, 500), tone)));
                        let padding = Edges { left: 6.0, right: 6.0, ..Edges::all(0.0) };
                        scene.set_style(text, Style { padding, ..flow() });
                        scene.set_input(text, Input { hit: Hit::None, ..Input::default() });
                        self.inside.push(text);
                    }
                }
                None => {
                    let keys = Keys::plant(
                        cx,
                        self.button,
                        KeysProps { accelerator: look.accelerator.clone(), compact: false },
                    );
                    if let Some(scene) = cx.scene() {
                        scene.set_input(keys.node, Input { hit: Hit::None, ..Input::default() });
                    }
                    self.keys = Some(keys);
                }
            }
        }
        if let Some(scene) = cx.scene() {
            let shown =
                if look.accelerator.is_empty() { t("settings.overlay.notSet") } else { look.accelerator.clone() };
            let name = format!("{}: {shown}", look.title);
            let rest = capture_frame(look.capturing, false);
            let hover = capture_frame(look.capturing, true);
            scene.set_content(self.button, Content::Box(rest.clone()));
            scene.set_states(self.button, lit(&rest, hover, None));
            scene.set_input(self.button, pressable(Focus::Stop, look.disabled));
            scene.set_access(self.button, Access::new(Role::Button, &name));
        }
        self.look = Some(look);
    }

    // Removes the shortcut row's card.
    fn remove(self, cx: &mut Cx<'_>) {
        self.card.remove(cx);
    }
}

// ------------ Audio Tracks ------------
// Pill checkboxes for the sound that goes into clips; one that is not available rests with a tip saying why.

struct TrackPill {
    id: String,
    hint: Hint,
    node: NodeId,
    ink: NodeId,
    drawn: Option<(bool, bool, String)>,
    hovered: bool,
}

impl TrackPill {
    // Plants an empty audio track pill with its tooltip.
    fn plant(cx: &mut Cx<'_>, parent: NodeId, track: &OverlayAudioTrack) -> Option<TrackPill> {
        let mut hint = Hint::plant(cx, parent, HintProps::default());
        let scene = cx.scene()?;
        let node = scene.add(hint.node, plain_box());
        let padding = Edges { top: 0.0, right: 14.0, bottom: 0.0, left: 12.0 };
        scene.set_style(node, Style { align: Align::Center, size: (Dim::Auto, Dim::Px(34.0)), padding, ..flow() });
        let ink = scene.add(node, Content::Group);
        scene.set_style(ink, Style { align: Align::Center, gap: (8.0, 0.0), ..flow() });
        scene.set_input(ink, Input { hit: Hit::None, ..Input::default() });
        hint.focus_with(node);
        Some(TrackPill { id: track.id.clone(), hint, node, ink, drawn: None, hovered: false })
    }

    // Draws the pill as checked or not, dimmed with a tip when the track is unavailable.
    fn dress(&mut self, cx: &mut Cx<'_>, track: &OverlayAudioTrack, on: bool) {
        let words = audio_track_label(&track.id, &track.label);
        let drawn = (on, track.available, words.clone());
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let tip = (!track.available).then(|| t("settings.overlay.trackUnavailable"));
        self.hint.set(cx, HintProps { tip, placement: Placement::Bottom, wrap: None });
        let Some(scene) = cx.scene() else {
            return;
        };
        let (fill, border) = if on { (white(0.12), white(0.5)) } else { (white(0.0), white(0.12)) };
        let rest = plate(fill, Some((border, false)), RADIUS_UI);
        let hover =
            if on || !track.available { rest.clone() } else { plate(fill, Some((white(0.25), false)), RADIUS_UI) };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, hover, None));
        scene.set_input(self.node, pressable(Focus::Stop, !track.available));
        scene.set_access(self.node, Access { checked: Some(on), ..Access::new(Role::Checkbox, &words) });
        scene.set(self.node, Property::Opacity, if track.available { 1.0 } else { 0.4 });
        scene.remove(self.ink);
        self.ink = scene.add(self.node, Content::Group);
        scene.set_style(self.ink, Style { align: Align::Center, gap: (8.0, 0.0), ..flow() });
        scene.set_input(self.ink, Input { hit: Hit::None, ..Input::default() });
        plant_icon(scene, self.ink, Icon { shape: track_icon(&track.id), size: 14.0, spin: false }, white(1.0));
        let text = scene.add(self.ink, Content::Text(label(&words, super::sans(13.0, 500), white(1.0))));
        scene.set_style(text, flow());
        if on {
            plant_icon(scene, self.ink, Icon { shape: CHECK, size: 13.0, spin: false }, white(1.0));
        }
        self.drawn = Some(drawn);
        self.shade(scene);
    }

    // Fades the pill's icon and words for hover, staying bright while it is checked.
    fn shade(&self, scene: &mut Scene) {
        let (on, available) = self.drawn.as_ref().map_or((false, true), |drawn| (drawn.0, drawn.1));
        let ink = if on { Ink::fixed(white(1.0)) } else { TRACK_INK };
        ink_to(scene, self.ink, ink, self.hovered && available);
    }
}

struct Tracks {
    node: NodeId,
    row: NodeId,
    title: NodeId,
    description: NodeId,
    pills_node: NodeId,
    pills: Vec<TrackPill>,
    note: Note,
}

impl Tracks {
    // Plants the audio tracks row with its title, description, pill area and the Windows 11 note.
    fn plant(cx: &mut Cx<'_>, parent: NodeId) -> Option<Tracks> {
        let scene = cx.scene()?;
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { direction: Direction::Column, ..flow() });
        let row = scene.add(node, Content::Group);
        let padding = Edges { top: 16.0, right: 20.0, bottom: 16.0, left: 20.0 };
        scene.set_style(
            row,
            Style { align: Align::Start, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() },
        );
        let left = scene.add(row, Content::Group);
        let min = (Dim::Px(0.0), Dim::Auto);
        scene.set_style(left, Style { align: Align::Center, gap: (12.0, 0.0), min, ..flow() });
        let tile = scene.add(left, Content::Box(plate(white(0.05), None, RADIUS_TILE)));
        let middle = Align::Center;
        let side = (Dim::Px(36.0), Dim::Px(36.0));
        scene.set_style(tile, Style { size: side, align: middle, justify: middle, shrink: 0.0, ..flow() });
        plant_icon(scene, tile, Icon { shape: VOLUME_2, size: 18.0, spin: false }, white(0.7));
        let column = scene.add(left, Content::Group);
        scene.set_style(column, Style { direction: Direction::Column, min, ..flow() });
        let title = scene.add(column, plain_text());
        scene.set_style(title, flow());
        let description = scene.add(column, plain_text());
        let pills_node = scene.add(row, Content::Group);
        let max = (Dim::Px(TRACKS_WIDTH), Dim::Auto);
        scene.set_style(pills_node, Style { wrap: true, justify: Align::End, gap: (8.0, 8.0), max, ..flow() });
        let note = Note::plant(scene, node);
        Some(Tracks { node, row, title, description, pills_node, pills: Vec::new(), note })
    }

    // Updates the pills to the config's tracks, dims the row when the overlay is off and shows the note.
    fn dress(&mut self, cx: &mut Cx<'_>, config: &OverlayConfig, enabled: bool) {
        let measure = measure_of(cx);
        if config.audio_tracks.iter().map(|track| &track.id).ne(self.pills.iter().map(|pill| &pill.id)) {
            for pill in self.pills.drain(..) {
                pill.hint.remove(cx);
            }
            for track in &config.audio_tracks {
                if let Some(pill) = TrackPill::plant(cx, self.pills_node, track) {
                    self.pills.push(pill);
                }
            }
        }
        for (pill, track) in self.pills.iter_mut().zip(&config.audio_tracks) {
            let on = config.selected_audio_tracks.contains(&track.id);
            pill.dress(cx, track, on);
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let title = t("settings.overlay.audio");
        scene.set_content(self.title, Content::Text(label(&title, super::sans(14.0, 500), white(1.0))));
        let room = MEASURE * measure;
        let mut line = label(&t("settings.overlay.audioDescription"), super::sans(12.5, 400), white(0.55));
        (line.line_height, line.wrap) = (super::LEADING_SNUG, Some(room));
        scene.set_content(self.description, Content::Text(line));
        let margin = Edges { top: Dim::Px(4.0), ..Edges::all(Dim::Px(0.0)) };
        scene.set_style(self.description, Style { margin, max: (Dim::Px(room), Dim::Auto), ..flow() });
        scene.set_access(self.pills_node, Access::new(Role::Group, &title));
        scene.set_input(self.row, Input { disabled: !enabled, ..Input::default() });
        scene.set(self.row, Property::Opacity, if enabled { 1.0 } else { 0.5 });
        let display = if config.per_app_audio { Display::None } else { Display::Flex };
        let padding = Edges { top: 12.0, right: 20.0, bottom: 12.0, left: 68.0 };
        scene.set_style(self.note.node, Style { display, align: Align::Start, padding, ..flow() });
        self.note.dress(scene, &t("settings.overlay.perAppNeedsWindows11"), measure);
    }
}

// ------------ The Panel ------------

struct Master {
    row: SettingRow,
    info: Option<(Hint, NodeId, NodeId)>,
    closes: CardRow,
    window_error: CardRow,
    note: Note,
}

pub struct OverlayPanel {
    pub node: NodeId,
    overlay: SettingsGroup,
    master: Option<Master>,
    shortcuts: SettingsGroup,
    shortcut_rows: Vec<ShortcutRow>,
    screenshots: SettingsGroup,
    shot_rows: Vec<(&'static str, SettingRow)>,
    recording: SettingsGroup,
    rec_rows: Vec<SettingRow>,
    tracks_slot: NodeId,
    tracks: Option<Tracks>,
    files_group: SettingsGroup,
    folder: CardRow,
    failed: CardRow,
    capture: ShortcutCapture,
    hinted: bool,
    watched: Vec<(String, String)>,
}

impl OverlayPanel {
    // Returns the stores whose changes redraw the Overlay tab.
    pub fn reads() -> Changed {
        Changed::SETTINGS | Changed::MODS | Changed::OVERLAY | Changed::LOADER | Changed::LANGUAGE | Changed::UI
    }

    // Plants the overlay, shortcut, screenshot, recording and files groups and starts reading the config.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId) -> OverlayPanel {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, gap: (0.0, 28.0), ..flow() });
                node
            }
            None => parent,
        };
        let group = |cx: &mut Cx<'_>| SettingsGroup::plant(cx, node, GroupProps::default());
        let overlay = group(cx);
        let master = setting("overlayEnabled").and_then(|row| {
            let row = SettingRow::plant(cx, overlay.body.node, row);
            let closes = CardRow::plant(cx, overlay.body.node);
            let window_error = CardRow::plant(cx, overlay.body.node);
            let note = Note::plant(cx.scene()?, overlay.body.node);
            Some(Master { row, info: None, closes, window_error, note })
        });
        let shortcuts = group(cx);
        let screenshots = group(cx);
        let recording = group(cx);
        let rec_rows: Vec<SettingRow> = overlay_rows("settings.groups.recording")
            .into_iter()
            .map(|row| SettingRow::plant(cx, recording.body.node, row))
            .collect();
        let tracks_slot = cx.scene().map_or(recording.body.node, |scene| slot(scene, recording.body.node));
        let files_group = group(cx);
        let folder = CardRow::plant(cx, files_group.body.node);
        let failed = CardRow::plant(cx, files_group.body.node);
        let mut panel = OverlayPanel {
            node,
            overlay,
            master,
            shortcuts,
            shortcut_rows: Vec::new(),
            screenshots,
            shot_rows: Vec::new(),
            recording,
            rec_rows,
            tracks_slot,
            tracks: None,
            files_group,
            folder,
            failed,
            capture: ShortcutCapture::default(),
            hinted: false,
            watched: watched_settings(cx.stores),
        };
        load(cx);
        store::reload_status(cx);
        panel.update(cx, Changed::NONE);
        panel
    }

    // Tells whether the overlay switch is on.
    fn enabled(stores: &Stores) -> bool {
        setting("overlayEnabled").is_some_and(|row| setting_on(row, stores.settings.value(row.id)))
    }

    // Reads the config again when a watched setting changed and redraws every group.
    pub fn update(&mut self, cx: &mut Cx<'_>, changed: Changed) {
        if !cx.stores.ui.focused && self.capture.capturing().is_some() {
            self.capture.end(cx);
        }
        if changed.meets(Changed::SETTINGS) {
            let watched = watched_settings(cx.stores);
            if watched != self.watched {
                self.watched = watched;
                load(cx);
            }
        }
        let enabled = Self::enabled(cx.stores);
        let config = cx.stores.overlay.config.clone();
        let window_error =
            cx.stores.overlay.status.as_ref().and_then(|status| status.window_error.clone()).filter(|e| !e.is_empty());
        self.overlay.set(cx, GroupProps { label: Some(t("common.overlay")), ..GroupProps::default() });
        self.dress_master(cx, enabled, config.as_ref(), window_error);
        self.dress_shortcuts(cx, enabled, config.as_ref());
        self.screenshots.set(cx, GroupProps { label: Some(t("common.screenshots")), ..GroupProps::default() });
        let wanted = shot_rows(cx.stores);
        if wanted.iter().map(|row| row.id).ne(self.shot_rows.iter().map(|(id, _)| *id)) {
            for (_, row) in self.shot_rows.drain(..) {
                row.remove(cx);
            }
            for row in wanted {
                self.shot_rows.push((row.id, SettingRow::plant(cx, self.screenshots.body.node, row)));
            }
        }
        for row in self.shot_rows.iter_mut().map(|(_, row)| row).chain(self.rec_rows.iter_mut()) {
            row.update(cx);
        }
        if let Some(master) = self.master.as_mut() {
            master.row.update(cx);
        }
        self.recording.set(cx, GroupProps { label: Some(t("settings.groups.recording")), ..GroupProps::default() });
        match (&config, self.tracks.as_mut()) {
            (Some(config), Some(tracks)) => tracks.dress(cx, config, enabled),
            (Some(config), None) => {
                self.tracks = Tracks::plant(cx, self.tracks_slot);
                if let Some(tracks) = self.tracks.as_mut() {
                    tracks.dress(cx, config, enabled);
                }
            }
            (None, _) => {
                if let (Some(tracks), Some(scene)) = (self.tracks.take(), cx.scene()) {
                    scene.remove(tracks.node);
                }
            }
        }
        self.files_group.set(cx, GroupProps { label: Some(t("settings.groups.files")), ..GroupProps::default() });
        self.dress_files(cx, config.as_ref());
    }

    // Draws the master switch's info button, the closes-on-launch warning, the window error and the off note.
    fn dress_master(&mut self, cx: &mut Cx<'_>, enabled: bool, config: Option<&OverlayConfig>, error: Option<String>) {
        let measure = measure_of(cx);
        let Some(master) = self.master.as_mut() else {
            return;
        };
        match (enabled, master.info.is_some()) {
            (true, false) => {
                let tip = Some(t("settings.overlay.borderlessDescription"));
                let mut hint = Hint::plant(
                    cx,
                    master.row.card.badge,
                    HintProps { tip, placement: Placement::Bottom, wrap: Some(NARROW) },
                );
                if let Some(scene) = cx.scene() {
                    let button = scene.add(hint.node, Content::Box(plate(white(0.0), None, 10.0)));
                    let rest = plate(white(0.0), None, 10.0);
                    scene.set_states(button, lit(&rest, plate(white(0.1), None, 10.0), None));
                    let middle = Align::Center;
                    let side = (Dim::Px(20.0), Dim::Px(20.0));
                    scene.set_style(button, Style { size: side, align: middle, justify: middle, ..flow() });
                    scene.set_input(button, pressable(Focus::Stop, false));
                    scene.set_access(button, Access::new(Role::Button, &t("settings.overlay.borderlessDescription")));
                    let icon = plant_icon(scene, button, Icon { shape: INFO, size: 15.0, spin: false }, white(1.0));
                    scene.set_input(icon, Input { hit: Hit::None, ..Input::default() });
                    scene.set(icon, Property::Opacity, INFO_INK.opacity(false));
                    hint.focus_with(button);
                    master.info = Some((hint, button, icon));
                }
            }
            (false, true) => {
                if let Some((hint, ..)) = master.info.take() {
                    hint.remove(cx);
                }
            }
            _ => {}
        }
        let alert = Some(Icon { shape: ALERT_TRIANGLE, size: 18.0, spin: false });
        let closes = config.filter(|config| config.launch_action == "close").map(|_| {
            let props = CardProps {
                title: t("settings.overlay.closesTitle"),
                description: Some(t("settings.overlay.closesDescription")),
                icon: alert,
                danger: true,
                ..CardProps::default()
            };
            let instead = ButtonProps { label: t("settings.overlay.minimizeInstead"), ..ButtonProps::default() };
            (props, vec![Control::Button { id: "minimize", props: instead, tip: None }])
        });
        master.closes.set(cx, closes);
        let error = error.filter(|_| enabled).map(|error| {
            let props = CardProps {
                title: t("settings.overlay.windowErrorTitle"),
                description: Some(tv("settings.overlay.windowErrorDescription", &[("error", Arg::Text(error))])),
                icon: alert,
                danger: true,
                ..CardProps::default()
            };
            (props, Vec::new())
        });
        master.window_error.set(cx, error);
        if let Some(scene) = cx.scene() {
            let display = if enabled { Display::None } else { Display::Flex };
            let padding = Edges { top: 12.0, right: 20.0, bottom: 12.0, left: 68.0 };
            scene.set_style(master.note.node, Style { display, align: Align::Start, padding, ..flow() });
            master.note.dress(scene, &t("settings.overlay.featuresHint"), measure);
        }
    }

    // Builds the overlay and loader shortcut rows, planting them again only when the set of shortcuts changed.
    fn dress_shortcuts(&mut self, cx: &mut Cx<'_>, enabled: bool, config: Option<&OverlayConfig>) {
        let hint = Some(t("settings.overlay.shortcutsDescription"));
        self.shortcuts.set(cx, GroupProps { label: Some(t("settings.groups.shortcuts")), hint });
        if let Some(scene) = cx.scene() {
            let display = if config.is_some() { Display::Flex } else { Display::None };
            scene.set_style(self.shortcuts.node, Style { display, direction: Direction::Column, ..flow() });
        }
        let (loader_game, loader) = loader_keys(cx);
        let capturing = self.capture.capturing().map(str::to_string);
        let mut wanted: Vec<(String, Bound, ShortcutLook)> = Vec::new();
        for hotkey in config.map(|config| config.hotkeys.as_slice()).unwrap_or_default() {
            let look = ShortcutLook {
                title: hotkey_label(&hotkey.id, &hotkey.label),
                description: None,
                accelerator: hotkey.accelerator.clone(),
                default: hotkey.default.clone(),
                capturing: capturing.as_deref() == Some(hotkey.id.as_str()),
                disabled: !enabled,
            };
            wanted.push((hotkey.id.clone(), Bound::Overlay, look));
        }
        let game_name = loader_game.map(|id| game(id).name);
        for row in loader.iter().filter(|_| config.is_some()) {
            let description = Some(match game_name {
                Some(name) => tv(
                    "settings.overlay.loaderKeyDescription",
                    &[("description", Arg::Text(row.description.clone())), ("game", Arg::Text(name.to_string()))],
                ),
                None => tv(
                    "settings.overlay.loaderKeyDescriptionActiveGame",
                    &[("description", Arg::Text(row.description.clone()))],
                ),
            });
            let look = ShortcutLook {
                title: row.label.clone(),
                description,
                accelerator: row.accelerator.clone().unwrap_or_default(),
                default: row.default_accelerator.clone().unwrap_or_default(),
                capturing: capturing.as_deref() == Some(row.id.as_str()),
                disabled: !enabled,
            };
            wanted.push((row.id.clone(), Bound::Loader, look));
        }
        let same = wanted
            .iter()
            .map(|(id, bound, _)| (id, bound))
            .eq(self.shortcut_rows.iter().map(|row| (&row.id, &row.bound)));
        if !same {
            for row in self.shortcut_rows.drain(..) {
                row.remove(cx);
            }
            for (id, bound, _) in &wanted {
                self.shortcut_rows.push(ShortcutRow::plant(cx, self.shortcuts.body.node, id, *bound));
            }
        }
        for (row, (_, _, look)) in self.shortcut_rows.iter_mut().zip(wanted) {
            row.dress(cx, look);
        }
    }

    // Draws the captures folder row with its buttons and the card shown when the config could not be read.
    fn dress_files(&mut self, cx: &mut Cx<'_>, config: Option<&OverlayConfig>) {
        let button = |id: &'static str, key: &str| Control::Button {
            id,
            props: ButtonProps { label: t(key), ..ButtonProps::default() },
            tip: None,
        };
        let folder = config.map(|config| {
            let props = CardProps {
                title: t("settings.overlay.capturesFolder"),
                description: Some(config.capture_folder.clone()),
                icon: Some(Icon { shape: FOLDER_OPEN, size: 18.0, spin: false }),
                ..CardProps::default()
            };
            let reset = (!config.capture_folder_is_default).then(|| button("reset", "common.reset"));
            let controls =
                [Some(button("open", "common.open")), reset, Some(button("change", "settings.overlay.change"))];
            (props, controls.into_iter().flatten().collect())
        });
        self.folder.set(cx, folder);
        let failed = cx.ui.slot::<Reads>().failed.then(|| {
            let props = CardProps {
                title: t("settings.overlay.readFailedTitle"),
                description: Some(t("settings.overlay.readFailedDescription")),
                icon: Some(Icon { shape: INFO, size: 18.0, spin: false }),
                ..CardProps::default()
            };
            (props, Vec::new())
        });
        self.failed.set(cx, failed);
    }

    // Handles shortcut capture, rows, the info tip, track toggles and the captures folder buttons.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        if self.capture_event(cx, event) {
            return true;
        }
        let mut took = false;
        if let Some(master) = self.master.as_mut() {
            took |= master.row.event(cx, event);
            if let Some((hint, button, icon)) = master.info.as_mut() {
                took |= hint.event(cx, event);
                if let Event::Hover { node, on } = event {
                    if node == button {
                        if let Some(scene) = cx.scene() {
                            ink_to(scene, *icon, INFO_INK, *on);
                        }
                    }
                }
            }
            if master.closes.event(cx, event) == Some(Picked::Pressed("minimize")) {
                store::set(cx, "launchAction", "minimize");
                return true;
            }
        }
        for row in self.shot_rows.iter_mut().map(|(_, row)| row).chain(self.rec_rows.iter_mut()) {
            took |= row.event(cx, event);
        }
        if let Some(out) = self.shortcut_event(cx, event) {
            return out;
        }
        if let Some(tracks) = self.tracks.as_mut() {
            let mut toggled = None;
            for pill in &mut tracks.pills {
                took |= pill.hint.event(cx, event);
                if let Event::Hover { node, on } = event {
                    if *node == pill.node {
                        pill.hovered = *on;
                        if let Some(scene) = cx.scene() {
                            pill.shade(scene);
                        }
                    }
                }
                let available = pill.drawn.as_ref().is_some_and(|drawn| drawn.1);
                if available && activated(cx, pill.node, event) {
                    toggled = Some(pill.id.clone());
                }
            }
            if let Some(id) = toggled {
                toggle_track(cx, &id);
                return true;
            }
        }
        match self.folder.event(cx, event) {
            Some(Picked::Pressed("open")) => open_capture_folder(cx),
            Some(Picked::Pressed("reset")) => reset_capture_folder(cx, |cx, _, _| load(cx)),
            Some(Picked::Pressed(_)) => choose_capture_folder(cx, |cx, _, picked| {
                if let Some(picked) = picked {
                    load(cx);
                    push(cx.stores, NotifType::Success, t("settings.overlay.capturesFolderChanged"), picked);
                }
            }),
            _ => return took,
        }
        true
    }

    // Starts or stops listening on a pressed shortcut, or resets one, returning nothing otherwise.
    fn shortcut_event(&mut self, cx: &mut Cx<'_>, event: &Event) -> Option<bool> {
        let mut picked = None;
        let mut reset = None;
        for row in &mut self.shortcut_rows {
            let disabled = row.look.as_ref().is_none_or(|look| look.disabled);
            if !disabled && activated(cx, row.button, event) {
                picked = Some(row.id.clone());
            }
            if row.reset.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
                let default = row.look.as_ref().map(|look| look.default.clone()).unwrap_or_default();
                reset = Some((row.id.clone(), row.bound, default));
            }
        }
        if let Some(id) = picked {
            if self.capture.capturing() == Some(id.as_str()) {
                self.capture.end(cx);
            } else {
                self.hinted = false;
                self.capture.start(cx, &id);
            }
            self.update(cx, Changed::NONE);
            return Some(true);
        }
        if let Some((id, bound, default)) = reset {
            apply(cx, &id, bound, &default);
            return Some(true);
        }
        None
    }

    // Takes every key while a shortcut is listening and stops listening when focus moves elsewhere.
    fn capture_event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        let Some(capturing) = self.capture.capturing().map(str::to_string) else {
            return false;
        };
        let Some(row) = self.shortcut_rows.iter().find(|row| row.id == capturing) else {
            self.capture.end(cx);
            return false;
        };
        let (button, bound) = (row.button, row.bound);
        match event {
            Event::Key(key) => {
                if key.down {
                    self.keyed(cx, key, &capturing, bound);
                }
                true
            }
            Event::Focus { node, .. } if *node != Some(button) => {
                self.capture.end(cx);
                self.update(cx, Changed::NONE);
                false
            }
            _ => false,
        }
    }

    // Feeds a key to the shortcut capture, warning once about keys that cannot be used, and saves the result.
    fn keyed(&mut self, cx: &mut Cx<'_>, key: &Key, id: &str, bound: Bound) {
        let hint = (key.vk != VK_ESCAPE && accelerator_of(key).is_none()).then(|| capture_hint(key)).flatten();
        if let Some(hint) = hint.filter(|_| !self.hinted) {
            self.hinted = true;
            let notice = Notice::new(NotifType::Warning, t("settings.overlay.pickDifferent"), hint);
            cx.stores.notifications.toast(notice, now_ms());
            cx.stores.changed.insert(Changed::NOTIFICATIONS);
        }
        let accelerator = self.capture.key(cx, key);
        if self.capture.capturing().is_none() {
            self.update(cx, Changed::NONE);
        }
        if let Some(accelerator) = accelerator {
            apply(cx, id, bound, &accelerator);
        }
    }

    // Stops any capture and removes the tab and its tooltips.
    pub fn remove(self, cx: &mut Cx<'_>) {
        self.capture.remove(cx);
        if let Some((hint, ..)) = self.master.and_then(|master| master.info) {
            hint.remove(cx);
        }
        for pill in self.tracks.into_iter().flat_map(|tracks| tracks.pills) {
            pill.hint.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Saving ------------
// A new overlay shortcut is saved and read back, with a notice when it saved with a catch; a loader shortcut is
// written to the loader's file for its game. A track is toggled at once and read back if saving fails.

// Saves an overlay or loader shortcut and reads the config back, with a notice on a warning or failure.
fn apply(cx: &mut Cx<'_>, id: &str, bound: Bound, accelerator: &str) {
    match bound {
        Bound::Overlay => set_overlay_hotkey(cx, id, accelerator, false, |cx, _, saved| {
            if let Some(warning) = saved.warning.filter(|warning| !warning.is_empty()) {
                push(cx.stores, NotifType::Warning, t("settings.overlay.savedWithCatch"), warning);
            }
            if saved.ok {
                load(cx);
            }
        }),
        Bound::Loader => {
            let game = cx.ui.slot::<Reads>().loader_game.map(|id| id.as_str());
            set_loader_setting(cx, game, id, accelerator, true, |cx, _, saved| {
                if saved.ok {
                    return load(cx);
                }
                let text = saved.error.unwrap_or_else(|| t("settings.overlay.loaderRejected"));
                push(cx.stores, NotifType::Error, t("settings.overlay.notSaved"), text);
            });
        }
    }
}

// Toggles an audio track at once and saves the list, reading the config back if saving fails.
fn toggle_track(cx: &mut Cx<'_>, id: &str) {
    let Some(mut latest) = cx.stores.overlay.config.clone() else {
        return;
    };
    let next = toggled_audio_tracks(&latest.selected_audio_tracks, id);
    let joined = next.join(",");
    latest.selected_audio_tracks = next;
    store::set_config(cx.stores, Some(latest));
    set_setting(cx, "overlayAudioTracks", &joined, |cx, _, saved| {
        if !saved {
            load(cx);
        }
    });
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use crate::views::ipc::{MediaSlice, MediaType};

    use super::*;

    // ------------ Settings Page Tests ------------
    // The tab keys, the tabs in table order, how rows group, the underline's edges, the library column's breakpoint and
    // what the page reads.

    #[test]
    fn the_arrows_wrap_and_home_and_end_jump() {
        assert_eq!(tab_key_target(VK_RIGHT, 0, 7), Some(1));
        assert_eq!(tab_key_target(VK_RIGHT, 6, 7), Some(0));
        assert_eq!(tab_key_target(VK_LEFT, 0, 7), Some(6));
        assert_eq!(tab_key_target(VK_LEFT, 3, 7), Some(2));
        assert_eq!(tab_key_target(VK_HOME, 4, 7), Some(0));
        assert_eq!(tab_key_target(VK_END, 1, 7), Some(6));
        assert_eq!(tab_key_target(0x41, 1, 7), None);
        assert_eq!(tab_key_target(VK_RIGHT, 0, 0), None);
    }

    #[test]
    fn the_tabs_follow_the_table_and_mods_has_none() {
        let cats: Vec<SettingsCategory> = tabs().into_iter().map(|(cat, _)| cat).collect();
        use SettingsCategory::*;
        assert_eq!(cats, [General, Appearance, Games, Shaders, Overlay, Launcher]);
        assert!(tabs().iter().all(|(_, tab)| assets::lucide(tab.icon).is_some()));
    }

    #[test]
    fn rows_group_by_runs_of_the_same_group() {
        let general = grouped(data::section(SettingsCategory::General).settings);
        let names: Vec<Option<&str>> = general.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            [
                Some("settings.groups.languageAndStartup"),
                Some("settings.groups.windowBehavior"),
                Some("settings.groups.notificationsAndDiscord"),
                Some("settings.groups.gameDownloads"),
            ]
        );
        assert!(general[2].1.iter().any(|setting| setting.id == "osNotifications"));
        let appearance = grouped(data::section(SettingsCategory::Appearance).settings);
        assert!(appearance.iter().any(|(name, _)| *name == Some(HOME_GROUP)));
        assert!(appearance.iter().any(|(name, _)| *name == Some(SIDEBAR_GROUP)));
    }

    #[test]
    fn the_underline_spans_its_tab_and_the_library_narrows_at_1100() {
        let tab = Rect { x: 120.0, y: 0.0, w: 90.0, h: 40.0 };
        assert_eq!(underline_edges(tab, 700.0), (120.0, -490.0));
        assert_eq!(library_width(1100.0), 240.0);
        assert_eq!(library_width(1101.0), 292.0);
    }

    #[test]
    fn the_page_reads_what_its_tabs_show() {
        for bit in [Changed::SETTINGS, Changed::SESSION, Changed::SHADERS, Changed::GAMES] {
            assert!(SettingsPage::reads().meets(bit));
        }
        for bit in [Changed::CUSTOMIZATION, Changed::LANGUAGE] {
            assert!(SettingsPage::reads().meets(bit));
        }
        assert!(!SettingsPage::reads().meets(Changed::QUEUE));
        assert!(everyone(&Event::Focus { node: None, keyboard: false }) && !everyone(&Event::Timer(1)));
    }

    // ------------ Setting Row Tests ------------
    // The switch value with and without invert, the dimming rules, the choices a row offers, the number box's shown
    // value and what leaving it saves, and the expander's line.

    fn row(id: &str) -> &'static Setting {
        let Some(found) = data::setting(id) else {
            panic!("{id} is in the settings table");
        };
        found
    }

    fn dimmed(id: &str, values: &[(&str, &str)], mods_enabled: bool) -> bool {
        let values: HashMap<&str, &str> = values.iter().copied().collect();
        row_disabled(row(id), |key| values.get(key).copied(), mods_enabled)
    }

    #[test]
    fn a_switch_is_on_by_its_value_and_an_inverted_one_by_the_opposite() {
        let (plain, shown) = (row("startOnBoot"), row("hideNewsPanel"));
        assert!(setting_on(plain, "true") && !setting_on(plain, "false") && !setting_on(plain, ""));
        assert!(!setting_on(shown, "true") && setting_on(shown, "false") && setting_on(shown, ""));
        assert!(!setting_on(row("launchAction"), "true"));
        assert_eq!((toggle_value(false, true), toggle_value(false, false)), ("true", "false"));
        assert_eq!((toggle_value(true, true), toggle_value(true, false)), ("false", "true"));
    }

    #[test]
    fn a_row_dims_under_an_off_parent_its_own_rule_and_mods_being_off() {
        assert!(dimmed("startOnBootAction", &[("startOnBoot", "false")], true));
        assert!(dimmed("startOnBootAction", &[], true));
        assert!(!dimmed("startOnBootAction", &[("startOnBoot", "true")], true));
        assert!(dimmed("reopenAfterGameClose", &[("launchAction", "close")], true));
        assert!(!dimmed("reopenAfterGameClose", &[("launchAction", "tray")], true));
        assert!(dimmed("showNsfwMods", &[], false) && !dimmed("showNsfwMods", &[], true));
        assert!(!dimmed("startOnBoot", &[("startOnBoot", "false")], false));
        assert!(dimmed("overlayShotQuality", &[("overlayEnabled", "false")], true));
    }

    #[test]
    fn only_a_folding_row_hides_under_its_off_parent() {
        let folded = |id: &str, values: &[(&str, &str)]| {
            let values: HashMap<&str, &str> = values.iter().copied().collect();
            row_folded(row(id), |key| values.get(key).copied())
        };
        assert!(folded("startOnBootAction", &[("startOnBoot", "false")]));
        assert!(folded("startOnBootAction", &[]));
        assert!(!folded("startOnBootAction", &[("startOnBoot", "true")]));
        assert!(!folded("overlayShotQuality", &[("overlayEnabled", "false")]));
        assert!(!folded("discordAccount", &[("discordPresence", "false")]));
        assert!(!folded("startOnBoot", &[]));
    }

    #[test]
    fn a_value_the_list_does_not_hold_is_still_offered_with_its_unit() {
        let list = vec![("0".to_string(), "Unlimited".to_string()), ("5".to_string(), "5 MB/s".to_string())];
        assert_eq!(options_for(list.clone(), "5", Some("MB/s")), list);
        assert_eq!(options_for(list.clone(), "", Some("MB/s")), list);
        let kept = options_for(list.clone(), "7", Some("MB/s"));
        assert_eq!(kept.last(), Some(&("7".to_string(), "7 MB/s".to_string())));
        let plain = options_for(list, "x", None);
        assert_eq!(plain.last(), Some(&("x".to_string(), "x".to_string())));
        let Kind::Select { options, .. } = row("language").kind else {
            panic!("the language row is a dropdown");
        };
        let languages = choices(options);
        assert_eq!(languages.first().map(|(value, _)| value.as_str()), Some("system"));
        assert!(languages.iter().any(|(value, _)| value == "en"));
    }

    #[test]
    fn the_number_box_shows_only_real_numbers_other_than_zero() {
        assert_eq!(shown_number("85"), "85");
        assert_eq!(shown_number("0"), "");
        assert_eq!(shown_number(""), "");
        assert_eq!(shown_number("8.5"), "");
        assert_eq!(shown_number("abc"), "");
    }

    #[test]
    fn leaving_the_number_box_clamps_and_saves_only_a_change() {
        assert_eq!(committed("120", "85", 40, 100, ""), ("100".to_string(), Some("100".to_string())));
        assert_eq!(committed("7", "85", 40, 100, ""), ("40".to_string(), Some("40".to_string())));
        assert_eq!(committed("85", "85", 40, 100, ""), ("85".to_string(), None));
        assert_eq!(committed("", "85", 40, 100, ""), ("85".to_string(), None));
        assert_eq!(committed("", "0", 40, 100, ""), (String::new(), None));
        assert_eq!(committed("", "250", 0, 10000, "0"), (String::new(), Some("0".to_string())));
        assert_eq!(committed("00", "250", 0, 10000, "0"), (String::new(), Some("0".to_string())));
        assert_eq!(committed("0", "0", 0, 10000, "0"), (String::new(), None));
        assert_eq!(committed("99999", "250", 0, 10000, "0"), ("10000".to_string(), Some("10000".to_string())));
        assert_eq!(committed("012", "250", 0, 10000, "0"), ("12".to_string(), Some("12".to_string())));
    }

    #[test]
    fn the_expander_shows_its_summary_shut_and_its_description_open() {
        assert_eq!(expander_line(false, Some("On"), Some("Long")), Some("On".to_string()));
        assert_eq!(expander_line(true, Some("On"), Some("Long")), Some("Long".to_string()));
        assert_eq!(expander_line(true, Some("On"), None), Some("On".to_string()));
        assert_eq!(expander_line(false, None, Some("Long")), None);
        assert_eq!(expander_line(false, Some(""), None), None);
    }

    #[test]
    fn rows_read_the_settings_mods_and_language_bits() {
        for bit in [Changed::SETTINGS, Changed::MODS, Changed::LANGUAGE] {
            assert!(SettingRow::reads().meets(bit));
        }
        assert!(!SettingRow::reads().meets(Changed::QUEUE));
        assert_eq!(number_frame().border.map(|line| line.color), Some(white(0.15)));
        let ring = number_ring().border.map_or(0.0, |line| line.color.a);
        assert!((0.15 + ring * (1.0 - 0.15) - 0.3).abs() < 1e-6);
        let look = number_look("0");
        assert_eq!((look.digits, look.max_len, look.placeholder.as_str()), (true, Some(DRAFT_DIGITS), "0"));
    }

    // ------------ Discord Account Row Tests ------------
    // A client's second line, the chosen account counted missing only when it is set and not running, the card looks
    // and the initial letter.

    fn client(id: &str, name: &str, tag: &str) -> DiscordClient {
        DiscordClient { id: id.to_string(), name: name.to_string(), tag: tag.to_string(), avatar: String::new() }
    }

    #[test]
    fn a_client_shows_its_tag_unless_it_is_its_name() {
        assert_eq!(client_subtitle(&client("1", "Ana", "ana_99")), "@ana_99");
        assert_eq!(client_subtitle(&client("1", "Ana", "Ana")), "Signed in");
        assert_eq!(client_subtitle(&client("1", "Ana", "")), "Signed in");
    }

    #[test]
    fn the_chosen_account_is_missing_only_when_set_and_not_running() {
        let clients = [client("1", "Ana", ""), client("2", "Bo", "")];
        assert!(!chosen_missing("", &clients));
        assert!(!chosen_missing("2", &clients));
        assert!(chosen_missing("3", &clients));
        assert!(chosen_missing("3", &[]));
    }

    #[test]
    fn the_chosen_card_takes_the_accent_outline_and_the_others_brighten_on_hover() {
        let (rest, hover, ink) = card_looks(true);
        assert_eq!((rest.clone(), ink), (hover, Ink::fixed(white(1.0))));
        assert_eq!(rest.border.map(|line| line.color), Some(Color { a: 0.6, ..ACCENT_B }));
        let chosen = rest.fill;
        let (rest, hover, ink) = card_looks(false);
        assert_eq!(rest.fill, chosen);
        assert_eq!(rest.border.map(|line| line.color), Some(white(0.1)));
        assert_eq!(hover.border.map(|line| line.color), Some(white(0.25)));
        assert_eq!((ink.opacity(false), ink.opacity(true)), (0.7, 1.0));
        assert_eq!((initial("ana"), initial("")), ("A".to_string(), String::new()));
        assert_eq!(BoxLook::default().radius, Corners::default());
    }

    // ------------ Appearance Editors Tests ------------
    // The sidebar's games with the picked one added, the Home screen rows, and the card stages' sizes the preload
    // warms.

    #[test]
    fn the_picked_game_joins_the_sidebars_list_when_it_is_hidden() {
        let mut stores = Stores::default();
        assert_eq!(sidebar_games(&stores).len(), GameId::BASE.len());
        stores.library.visible = vec![GameId::Wuwa];
        assert_eq!(with_selected(sidebar_games(&stores), GameId::Zzz), [GameId::Wuwa, GameId::Zzz]);
        assert_eq!(with_selected(sidebar_games(&stores), GameId::Wuwa), [GameId::Wuwa]);
        assert_eq!(home_rows().len(), 4);
    }

    #[test]
    fn the_card_stages_share_one_line_by_their_grow_or_take_the_column() {
        let ((wide, tall), icon) = stage_sizes(1016.0);
        assert_eq!((wide, tall, icon), (550.0, 309.375, (366.0, 309.375)));
        assert_eq!(stage_sizes(600.0), ((558.0, 313.875), (558.0, ICON_STAGE_MIN)));
        assert_eq!(stage_sizes(796.0), ((418.0, 235.125), (278.0, 235.125)));
        let stores = Stores::default();
        let listed = artwork_pictures(&stores, GameId::Dna, 1016.0);
        let wallpaper = media_look(&wallpaper_shown(&stores, GameId::Dna).0);
        let warmed = listed.iter().any(|(look, at)| Some(look) == wallpaper.as_ref() && *at == (wide, tall));
        assert_eq!(wallpaper.is_some(), warmed);
    }

    // ------------ Game Colors Tests ------------
    // Colours as text and the picker's presets, and the sample week's colour slots.

    #[test]
    fn a_colour_reads_as_its_hex_and_the_presets_hold_sixteen_distinct_ones() {
        let mut overrides = HashMap::new();
        assert_eq!(color_text(GameId::Wuwa, &overrides), hex(game(GameId::Wuwa).color));
        overrides.insert(GameId::Wuwa, "#abc".to_string());
        assert_eq!(color_text(GameId::Wuwa, &overrides), "#abc");
        overrides.insert(GameId::Wuwa, "nope".to_string());
        assert_eq!(color_text(GameId::Wuwa, &overrides), hex(game(GameId::Wuwa).color));
        let presets = color_presets();
        assert!(presets.len() <= 16 && presets.iter().all(|hex| hex.starts_with('#') && hex.len() == 7));
        let mut unique = presets.clone();
        unique.dedup();
        assert_eq!(unique.len(), presets.len());
    }

    #[test]
    fn the_sample_week_numbers_its_colour_slots_in_order() {
        let week = sample_week();
        assert_eq!(week.len(), 7);
        assert_eq!(week[0], vec![(0, 46.0), (1, 22.0)]);
        assert_eq!(week[1][2], (4, 12.0));
        assert_eq!(week.iter().map(Vec::len).sum::<usize>(), 17);
    }

    // ------------ Home Preview Tests ------------
    // A moving wallpaper shows its still, the switches and the sidebar's list decide what the preview draws, and its
    // pictures are listed at the sizes it draws them.

    #[test]
    fn a_video_wallpaper_shows_the_still_under_it() {
        let mut stores = Stores::default();
        let video = MediaSlice { kind: MediaType::Custom, path: Some("C:/clips/loop.mp4".into()) };
        stores.customization.wallpaper.insert(GameId::Dna, video);
        assert_eq!(still_of(GameId::Dna, &stores), wallpaper_for(GameId::Dna, None, None, false));
        let picture = MediaSlice { kind: MediaType::Custom, path: Some("C:/pics/mine.png".into()) };
        stores.customization.wallpaper.insert(GameId::Dna, picture.clone());
        assert_eq!(still_of(GameId::Dna, &stores), wallpaper_for(GameId::Dna, Some(&picture), None, false));
    }

    #[test]
    fn the_preview_lists_its_pictures_at_the_sizes_it_draws_them() {
        let mut stores = Stores::default();
        let picture = MediaSlice { kind: MediaType::Custom, path: Some("C:/pics/mine.png".into()) };
        stores.customization.wallpaper.insert(GameId::Dna, picture);
        let still = media_look(&still_of(GameId::Dna, &stores));
        let sized = |pictures: &[(ImageLook, (f32, f32))], area: (f32, f32)| {
            pictures.iter().any(|(look, at)| *at == area && Some(look) == still.as_ref())
        };
        let listed = pictures(&stores, GameId::Dna);
        assert_eq!(still.is_some(), sized(&listed, WIN) && sized(&listed, NEWS_CARD));
        let icons = rail_games(&stores).into_iter().filter(|(_, source)| source.is_some()).count();
        assert_eq!(listed.iter().filter(|(_, at)| *at == (RAIL_ICON, RAIL_ICON)).count(), icons);
        stores.settings.values.insert("hideNewsPanel".into(), "true".into());
        assert!(!sized(&pictures(&stores, GameId::Dna), NEWS_CARD));
    }

    #[test]
    fn the_rail_window_centres_the_game_and_stays_inside_the_list() {
        let games = GameId::BASE.to_vec();
        assert_eq!(rail_window(&games, games[0]), games[..5].to_vec());
        assert_eq!(rail_window(&games, games[6]), games[4..9].to_vec());
        assert_eq!(rail_window(&games, games[17]), games[13..18].to_vec());
        assert_eq!(rail_window(&games[..3], games[1]), games[..3].to_vec());
    }

    #[test]
    fn the_switches_hide_their_parts_and_the_preview_is_a_third_of_the_window() {
        let mut stores = Stores::default();
        assert!(shown(&stores, "hideSocials"));
        stores.settings.values.insert("hideSocials".into(), "true".into());
        assert!(!shown(&stores, "hideSocials"));
        assert_eq!((SCALE, WIN.1 * SCALE), (0.375, 270.0));
    }

    // ------------ Overlay Panel Tests ------------
    // Which setting changes read the config again, the screenshot rows JPEG adds, and the icon each track wears.

    #[test]
    fn overlay_settings_and_the_launch_action_read_the_config_again() {
        assert!(reloads_on("overlayEnabled") && reloads_on("overlayRecFps") && reloads_on("launchAction"));
        assert!(!reloads_on("closeAction") && !reloads_on("language"));
        let mut stores = Stores::default();
        stores.settings.values.insert("language".into(), "en".into());
        stores.settings.values.insert("overlayShotFormat".into(), "png".into());
        let watched = watched_settings(&stores);
        assert!(watched.iter().all(|(key, _)| reloads_on(key)));
        assert!(watched.contains(&("overlayShotFormat".to_string(), "png".to_string())));
        assert!(watched.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[test]
    fn the_quality_row_shows_only_for_jpeg() {
        let mut stores = Stores::default();
        stores.settings.values.insert("overlayShotFormat".into(), "png".into());
        assert!(shot_rows(&stores).iter().all(|row| row.id != "overlayShotQuality"));
        stores.settings.values.insert("overlayShotFormat".into(), "jpeg".into());
        assert!(shot_rows(&stores).iter().any(|row| row.id == "overlayShotQuality"));
        assert!(!overlay_rows("settings.groups.recording").is_empty());
    }

    #[test]
    fn each_track_wears_its_icon() {
        assert_eq!(track_icon("mic"), MIC);
        assert_eq!(track_icon("discord"), MESSAGE_CIRCLE);
        assert_eq!(track_icon("game"), GAMEPAD_2);
        assert_eq!(track_icon("desktop"), VOLUME_2);
        assert_eq!(track_icon("other"), VOLUME_2);
        assert_eq!(capture_frame(true, true).border.map(|line| line.color), Some(white(1.0)));
    }
}
