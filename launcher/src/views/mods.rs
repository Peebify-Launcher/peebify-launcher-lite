// ------------ Mods ------------
// The Mods page: its faces, setup and game picker, the Library view with its two lists and profiles, and the
// FPS unlock section. Browsing GameBanana is in mod_browser.rs.

use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::time::Duration;

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, LayerId, Phase, Role, States};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::image::{Fit, ImageLook, Source};
use peebify_ui::layer::{self, Dismiss};
use peebify_ui::look::{
    Align, Border, BoxLook, Clip, Columns, Content, Corners, Dim, Direction, Display, Edges, Fill, Position, Style,
};
use peebify_ui::motion::reduced;
use peebify_ui::path::{PathLook, Shape};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::spring::Motion;
use peebify_ui::stage::Stage;
use peebify_ui::text::{Font, LineHeight, TextLook};
use peebify_ui::{focus, input, Color, Rect};
use serde_json::{json, Value};
use windows::Win32::Globalization::{CompareStringEx, CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN, SORT_STRINGSORT};
use windows::core::PCWSTR;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;

use crate::views::actions::{fetch_remembered, reads, recall, remember_answer};
use crate::views::app::{Cx, Screens};
use crate::views::assets::{
    self, fade, icon_fallback, icon_src_for, X, ALERT_TRIANGLE, ARROW_UP_CIRCLE, CHECK, COPY, EYE, FADE_MS, FOLDER_COG,
    FOLDER_OPEN, GAUGE, HOVER_MS, LAYERS, LIST_MINUS, LIST_PLUS, LOADER_2, LOCK, MONITOR_OFF, MORE_HORIZONTAL, PENCIL,
    PLAY, PLUS, PUZZLE, REFRESH_CW, SEARCH, SETTINGS_2, SLIDERS_HORIZONTAL, SPRING_START, TARGET, TIMER, TRASH_2,
    UNDO_2, UPLOAD, WAND_2,
};
use crate::views::data::{game, mods_settings, GameId};
use crate::views::ipc::{
    choose_mods_path, delete_mod, get_loader_settings, get_mods_status, import_mod_archive, open_mods_folder, parse,
    reset_mods_path, roll_back_mod, roll_back_mod_tools, set_config_value, set_fps_unlock, set_loader_setting,
    set_mod_enabled, update_game_banana_mod, ApplyProfileResult, FpsUnlock, FpsUnlockPatch, FpsUnlockState,
    FpsUnlockStatus, Imported, LoaderSetting, LoaderSettingKind, ModEntry, ModProfile, ModProgress, ModSourceKind,
    ModSupportedGame, ModUpdate, ModsStatus,
};
use crate::views::menus::{
    menu_panel, menu_surface, Fold, Hint, HintProps, MenuItem, MenuOut, MenuProps, Placement, PopoverMenu, Select,
    SelectProps,
};
use crate::views::mod_browser::{BrowseMods, BrowseOut, BrowseProps};
use crate::views::settings::{ExpanderProps, NumberField, NumberProps, SettingRow, SettingsExpander};
use crate::views::store::{
    self, active_install_for, apply_profile, create_profile, duplicate_profile, refresh_if_current, remove_profile,
    rename_profile, Changed, Confirm, ModsTab, Notice, NotifType, PreparedMods, PreparedProfiles, Stores,
    MOD_RISK_WARNING,
};
use crate::views::text::{fmt_bytes, now_ms, t, tv, Arg};
use crate::views::widgets::{
    activated, flow, glyph, ink_to, label, lit, pad, plain_box, plain_text, plant_icon, plate, pressable, pulse,
    ActionButton, BarSize, BoxProps, ButtonProps, CardProps, GlassPage, GroupBox, GroupLabel, Icon, Ink, LabelProps,
    PageProps, ProgressBar, ProgressProps, SearchField, SearchOut, SearchProps, SegmentProps, SegmentedControl,
    SettingCard, Slider, SliderOut, SliderProps, Toggle, ToggleProps, Variant,
};
use crate::views::{
    black, hairline, ipc, pill, white, ACCENT_B, CLEAR, DANGER_SOFT, RADIUS_KEY, RADIUS_SMALL, RADIUS_TILE, RADIUS_UI,
    RED, SHADOW_2XL, START, START_PRESSED, START_RAISED, WARNING, Z_BANNER,
};

// ------------ Mods Page ------------
// The mods page: the installed list, profiles, browsing and the FPS unlock.

// ------------ Mods Page ------------
// The Mods tab: the opt-in panel while mod support is off; once it is on, the game picker, the mod support box with
// the mod tools setup, the frame rate unlock, and the Library and Browse views.

const FACE_FADE_MS: u32 = 200;
const SWAP_WAIT: Duration = Duration::from_millis(2500);

// ------------ Sub-views ------------
// The Library and Browse views below the switch. A view reports what the page must do: open Browse, open Browse at a
// mod, or that it has shown the mod it was opened at.

#[derive(Clone, Debug, PartialEq)]
pub struct BrowseSeed {
    pub mod_id: i64,
    pub name: String,
    pub thumbnail_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PartOut {
    Took,
    Browse,
    OpenGameBanana(BrowseSeed),
    InitialModHandled,
}

pub enum Part {
    Hub(ModsHub),
    Browse(BrowseMods),
}

impl Part {
    // Lets the Library or Browse view redraw when the turn changed what it reads.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        match self {
            Part::Hub(hub) if changed.meets(ModsHub::reads()) => hub.update(cx),
            Part::Browse(browse) if changed.meets(BrowseMods::reads()) => browse.update(cx, changed),
            Part::Hub(_) | Part::Browse(_) => {}
        }
    }

    // Passes the event to the shown view and turns its answer into what the page must do.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<PartOut> {
        match self {
            Part::Hub(hub) => hub.event(cx, event).map(|out| match out {
                HubOut::Took => PartOut::Took,
                HubOut::Browse => PartOut::Browse,
                HubOut::OpenGameBanana { mod_id, name, thumbnail_url } => {
                    PartOut::OpenGameBanana(BrowseSeed { mod_id, name, thumbnail_url })
                }
            }),
            Part::Browse(browse) => browse.event(cx, event).map(|out| match out {
                BrowseOut::Took => PartOut::Took,
                BrowseOut::InitialModHandled => PartOut::InitialModHandled,
            }),
        }
    }

    // Removes the shown Library or Browse view.
    pub fn remove(self, cx: &mut Cx) {
        match self {
            Part::Hub(hub) => hub.remove(cx),
            Part::Browse(browse) => browse.remove(cx),
        }
    }
}

// Plants the Library or Browse view for the tab, opening Browse at the seeded mod when there is one.
fn part_for(cx: &mut Cx, facts: &Facts, seed: Option<BrowseSeed>, parent: NodeId) -> Part {
    match facts.tab {
        ModsTab::Installed => Part::Hub(ModsHub::plant(cx, parent, facts.shown, facts.gamebanana)),
        ModsTab::Browse => {
            let initial_mod = seed.map(|seed| (seed.mod_id, seed.name, seed.thumbnail_url));
            let props = BrowseProps { game: facts.shown, initial_mod, compact: false };
            let mut browse = BrowseMods::plant(cx, parent, props);
            if let Some(scroller) = facts.scroller {
                browse.set_scroller(scroller);
            }
            Part::Browse(browse)
        }
    }
}

// ------------ Page Rules ------------
// The loader name with its version, the setup line, each picker tile's status, the loader rows the page draws, which
// face shows, and which view the switch shows.

// Returns the loader's name with its installed version when that is known.
pub fn version_label(status: &ModsStatus) -> String {
    let variant = version_variant(status);
    match status.variant.as_ref().and_then(|name| status.versions.get(name)) {
        Some(version) => format!("{variant} {version}"),
        None => variant,
    }
}

// Returns the setup line: installing, not installed, or the loader version on or off for the game.
pub fn setup_summary(status: &ModsStatus, game_name: &str) -> String {
    let vars = [("version", Arg::Text(version_label(status))), ("game", Arg::Text(game_name.to_string()))];
    match (status.toolchain_installed, status.tools_installing, status.game_enabled) {
        (false, true, _) => t("mods.page.setup.summaryInstalling"),
        (false, false, _) => t("mods.page.setup.summaryNotInstalled"),
        (true, _, true) => tv("mods.page.setup.summaryOn", &vars),
        (true, _, false) => tv("mods.page.setup.summaryOff", &vars),
    }
}

// Returns a picker tile's status line and tone for the game, or no support when the loader lacks it.
pub fn picker_subtitle(status: &ModsStatus, id: GameId) -> Subtitle {
    let Some(found) = status.supported_games.iter().find(|row| row.id == id.as_str()) else {
        return Subtitle { text: t("mods.page.picker.noSupport"), tone: PickerTone::Off };
    };
    let vars = [("variant", Arg::Text(found.variant.to_uppercase()))];
    let (key, tone) = match (found.installed, status.tools_installing, found.enabled) {
        (false, true, _) => ("mods.page.picker.installing", PickerTone::Off),
        (false, false, _) => ("mods.page.picker.notInstalled", PickerTone::Off),
        (true, _, false) => ("mods.page.picker.ready", PickerTone::Off),
        (true, _, true) => ("mods.page.picker.on", PickerTone::On),
    };
    Subtitle { text: tv(key, &vars), tone }
}

// Returns only the loader settings the page knows how to draw.
pub fn drawn_loader_rows(rows: &[LoaderSetting]) -> Vec<LoaderSetting> {
    let drawn = |row: &&LoaderSetting| {
        matches!(row.kind, LoaderSettingKind::Bool | LoaderSettingKind::Millis | LoaderSettingKind::Choice)
    };
    rows.iter().filter(drawn).cloned().collect()
}

// Tells whether the game has a GameBanana page to browse.
pub fn has_gamebanana(status: &ModsStatus, id: GameId) -> bool {
    status.supported_games.iter().any(|row| row.id == id.as_str() && row.game_banana_id.is_some())
}

// Returns the tab to show, falling back to the Library when the game has no GameBanana.
pub fn shown_tab(tab: ModsTab, gamebanana: bool) -> ModsTab {
    if gamebanana {
        tab
    } else {
        ModsTab::Installed
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaceKind {
    OptIn,
    Mods,
}

// Returns which face to show, or none until the mods status has loaded.
pub fn face_kind(status: Option<&ModsStatus>) -> Option<FaceKind> {
    status.map(|status| if status.master_enabled { FaceKind::Mods } else { FaceKind::OptIn })
}

// Returns the view switch options, with the library count and Browse only when GameBanana exists.
fn view_options(count: usize, gamebanana: bool) -> Vec<(String, String)> {
    let library = if count > 0 {
        tv("mods.page.view.libraryCount", &[("count", Arg::Number(count as f64))])
    } else {
        t("mods.page.view.library")
    };
    let mut options = vec![("installed".to_string(), library)];
    if gamebanana {
        options.push(("browse".to_string(), t("mods.page.view.browse")));
    }
    options
}

// Returns the switch value for a tab.
fn tab_value(tab: ModsTab) -> &'static str {
    match tab {
        ModsTab::Installed => "installed",
        ModsTab::Browse => "browse",
    }
}

// ------------ Facts ------------
// What one redraw reads: the status, the game on screen and whether the mods store has loaded it, and the page's own
// open setup, refresh and view.

struct Facts {
    status: ModsStatus,
    shown: GameId,
    name: &'static str,
    current: bool,
    tools: bool,
    show_setup: bool,
    rescanning: bool,
    master: bool,
    count: usize,
    gamebanana: bool,
    tab: ModsTab,
    loader: Vec<LoaderSetting>,
    scroller: Option<NodeId>,
}

impl Facts {
    // Gathers what one redraw reads for the shown game, or none until the mods status has loaded.
    fn of(
        cx: &mut Cx,
        shown: GameId,
        setup_open: Option<bool>,
        rescanning: bool,
        scroller: Option<NodeId>,
    ) -> Option<Facts> {
        let mods = &cx.stores.mods;
        let status = mods.status.clone()?;
        let tools = status.toolchain_installed;
        let gamebanana = has_gamebanana(&status, shown);
        let loader = cx.stores.overlay.loader.get(&shown).map(|rows| drawn_loader_rows(rows)).unwrap_or_default();
        Some(Facts {
            shown,
            name: game(shown).name,
            current: mods.loaded_game.as_deref() == Some(shown.as_str()),
            tools,
            show_setup: setup_open.unwrap_or(!tools),
            rescanning,
            master: mods.master_enabled,
            count: mods.mods.len(),
            gamebanana,
            tab: shown_tab(cx.stores.session.mods_tab, gamebanana),
            loader,
            scroller,
            status,
        })
    }

    // Returns the game name as the text argument for a translated line.
    fn game_var(&self) -> [(&'static str, Arg); 1] {
        [("game", Arg::Text(self.name.to_string()))]
    }
}

// ------------ What A Press Asks For ------------
// Every control reports here; the page carries it out with the game on screen.

enum Ask {
    TurnOn,
    Master(bool),
    UseMods(bool),
    GameSetting(String, bool),
    Rescan,
    Loader(String, String),
    OpenFolder,
    ChangeFolder,
    ResetFolder,
    RollBackTools,
    Setup(bool),
    Tab(ModsTab),
    Part(PartOut),
}

// Returns a card icon of the given shape at the settings card size.
fn icon(shape: &'static [&'static str]) -> Option<Icon> {
    Some(Icon { shape, size: 18.0, spin: false })
}

// Plants a column group with the given style.
fn column(cx: &mut Cx, parent: NodeId, style: Style) -> NodeId {
    cx.scene().map_or(parent, |scene| {
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { direction: Direction::Column, ..style });
        node
    })
}

// Fades a node in from fully clear.
fn fade_in(scene: &mut Scene, node: NodeId, ms: u32) {
    scene.set(node, Property::Opacity, 0.0);
    scene.animate(node, &[(Property::Opacity, 1.0)], fade(ms));
}

// Pushes a notice and marks the notifications as changed.
fn push_notice(cx: &mut Cx, notice: Notice) {
    cx.stores.notifications.push(notice, now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// ------------ Library And Browse ------------
// The segmented switch with the library count, and the view under it. Changing the view fades the old one out, then
// the new one in (framer's wait mode, 120 ms each way); a new game swaps the view at once, as its web key did.

struct ViewSwitch {
    node: NodeId,
    segments: SegmentedControl,
    holder: NodeId,
    part: Option<Part>,
    leaving: Option<(u32, NodeId, Option<Part>)>,
    tab: ModsTab,
    game: GameId,
}

// Returns the view switch props for the shown tab and count.
fn segment_props(facts: &Facts) -> SegmentProps {
    SegmentProps {
        options: view_options(facts.count, facts.gamebanana),
        value: tab_value(facts.tab).to_string(),
        aria: Some(t("mods.page.view.ariaLabel")),
        ..SegmentProps::default()
    }
}

impl ViewSwitch {
    // Plants the view switch with its segments and the shown view under them.
    fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts, seed: &Option<BrowseSeed>) -> ViewSwitch {
        let node = column(cx, parent, flow());
        let margin = Edges { top: Dim::Px(24.0), bottom: Dim::Px(20.0), ..Edges::all(Dim::Px(0.0)) };
        let bar = column(cx, node, Style { direction: Direction::Row, margin, ..flow() });
        let segments = SegmentedControl::plant(cx, bar, segment_props(facts));
        let holder = column(cx, node, flow());
        let mut view =
            ViewSwitch { node, segments, holder, part: None, leaving: None, tab: facts.tab, game: facts.shown };
        view.part = view.part_for(cx, facts, seed);
        view
    }

    // Plants the view for the tab, passing the seed only to Browse.
    fn part_for(&self, cx: &mut Cx, facts: &Facts, seed: &Option<BrowseSeed>) -> Option<Part> {
        let seed = if facts.tab == ModsTab::Browse { seed.clone() } else { None };
        Some(part_for(cx, facts, seed, self.holder))
    }

    // Updates the switch, fading out on a tab change, swapping the view at once on a new game.
    fn set(&mut self, cx: &mut Cx, facts: &Facts, changed: Changed, seed: &Option<BrowseSeed>) {
        self.segments.set(cx, segment_props(facts));
        if self.leaving.is_some() {
            return;
        }
        if facts.tab != self.tab {
            self.tab = facts.tab;
            self.game = facts.shown;
            if let Some(scene) = cx.scene() {
                scene.animate(self.holder, &[(Property::Opacity, 0.0)], fade(FADE_MS));
            }
            let timer = cx.timer(Duration::from_millis(u64::from(FADE_MS)));
            self.leaving = Some((timer, self.holder, self.part.take()));
            return;
        }
        if facts.shown != self.game {
            self.game = facts.shown;
            if let Some(part) = self.part.take() {
                part.remove(cx);
            }
            self.part = self.part_for(cx, facts, seed);
            return;
        }
        if let Some(part) = self.part.as_mut() {
            part.update(cx, changed);
        }
    }

    // Ends the fade out by planting the new view and fading it in, telling whether the timer was its own.
    fn timer(&mut self, cx: &mut Cx, id: u32, facts: &Facts, seed: &Option<BrowseSeed>) -> bool {
        if self.leaving.as_ref().is_none_or(|(timer, _, _)| *timer != id) {
            return false;
        }
        if let Some((_, holder, part)) = self.leaving.take() {
            if let Some(part) = part {
                part.remove(cx);
            }
            if let Some(scene) = cx.scene() {
                scene.remove(holder);
            }
        }
        self.holder = column(cx, self.node, flow());
        if let Some(scene) = cx.scene() {
            fade_in(scene, self.holder, FADE_MS);
        }
        (self.tab, self.game) = (facts.tab, facts.shown);
        self.part = self.part_for(cx, facts, seed);
        true
    }

    // Collects a tab pick or the view's answer as asks for the page.
    fn event(&mut self, cx: &mut Cx, event: &Event, asks: &mut Vec<Ask>) {
        if let Some(value) = self.segments.event(cx, event) {
            asks.push(Ask::Tab(if value == "browse" { ModsTab::Browse } else { ModsTab::Installed }));
        }
        if let Some(out) = self.part.as_mut().and_then(|part| part.event(cx, event)) {
            asks.push(Ask::Part(out));
        }
    }

    // Removes the shown view, any view still fading out and the switch.
    fn remove(mut self, cx: &mut Cx) {
        if let Some(part) = self.part.take() {
            part.remove(cx);
        }
        if let Some((_, _, Some(part))) = self.leaving.take() {
            part.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ The Game Swap ------------
// A new game's mods, profiles and loader settings are read in the background and committed together.
// The page swaps then, or after 2.5 s if slow, and a newer game or leaving the page drops older answers.

// Tells whether every read the game swap needs is already in for the game.
fn already_loaded(stores: &Stores, id: GameId) -> bool {
    let game = id.as_str();
    let held =
        |loaded: Option<&str>, asked: Option<&str>| loaded == Some(game) && asked.is_none_or(|asked| asked == game);
    let mods = stores.mods.status.is_some()
        && held(stores.mods.loaded_game.as_deref(), stores.mods.requested_game.as_deref());
    let profiles = held(stores.profiles.loaded_game.as_deref(), stores.profiles.requested_game.as_deref());
    let tools = stores.mods.status.as_ref().is_some_and(|status| status.toolchain_installed);
    let loader = !tools || stores.overlay.loader.contains_key(&id);
    mods && profiles && loader
}

#[derive(Default)]
struct Swap {
    token: u64,
    game: Option<GameId>,
    swapped: bool,
    landed: bool,
    mods: Option<PreparedMods>,
    profiles: Option<PreparedProfiles>,
    loader: Option<Vec<LoaderSetting>>,
}

// Returns the swap only while it is still for the given token.
fn live(swap: &Weak<RefCell<Swap>>, token: u64) -> Option<Rc<RefCell<Swap>>> {
    swap.upgrade().filter(|swap| swap.borrow().token == token)
}

// Stores one answer in a live swap and commits it when it is the last one missing.
fn fill(cx: &mut Cx, swap: &Weak<RefCell<Swap>>, token: u64, put: impl FnOnce(&mut Swap)) {
    if let Some(swap) = live(swap, token) {
        put(&mut swap.borrow_mut());
        land(cx, &swap);
    }
}

// Commits the mods, profiles and loader settings together once all have arrived.
fn land(cx: &mut Cx, swap: &Rc<RefCell<Swap>>) {
    let parts = {
        let mut held = swap.borrow_mut();
        let ready = held.mods.is_some() && held.profiles.is_some() && held.loader.is_some();
        if !ready {
            return;
        }
        (held.game, held.mods.take(), held.profiles.take(), held.loader.take())
    };
    let (Some(id), Some(found), Some(profiles), Some(loader)) = parts else {
        return;
    };
    store::commit(cx, found);
    store::commit_profiles(cx, profiles);
    store::set_loader(cx.stores, id, loader);
    swap.borrow_mut().landed = true;
    cx.stores.changed.insert(Changed::MODS);
}

// Stores the game's mods, then starts the profiles and loader reads it still needs.
fn prepared(cx: &mut Cx, swap: Weak<RefCell<Swap>>, token: u64, id: GameId, found: PreparedMods) {
    let Some(held) = live(&swap, token) else {
        return;
    };
    let tools = found.status.toolchain_installed;
    {
        let mut held = held.borrow_mut();
        held.mods = Some(found);
        if !tools {
            held.loader = Some(Vec::new());
        }
    }
    let weak = swap.clone();
    store::prepare_profiles(cx, id, move |cx, _, list| {
        fill(cx, &weak, token, |held| held.profiles = Some(list))
    });
    if tools {
        get_loader_settings(cx, Some(id), move |cx, _, read| {
            fill(cx, &swap, token, |held| held.loader = Some(read.rows))
        });
    }
}

// ------------ The Page ------------
// The glass page holds one face at a time; changing face fades the old one out, then the new one in.
// It keeps the opened setup, the mod Browse was asked to open, and a refresh until both lists have answered.

struct Rescan {
    began: std::time::Instant,
    mods: bool,
    profiles: bool,
}

pub struct ModsPage {
    page: GlassPage,
    face: Option<Face>,
    leaving: Option<(u32, Face)>,
    shown: GameId,
    wanted: GameId,
    setup_open: Option<bool>,
    browse_seed: Option<BrowseSeed>,
    rescan: Option<Rescan>,
    loader_key: Option<(GameId, bool, bool)>,
    swap: Rc<RefCell<Swap>>,
    swap_timer: Option<u32>,
}

// Returns the page's title and subtitle.
fn page_props() -> PageProps {
    PageProps { title: t("common.mods"), subtitle: Some(t("mods.page.subtitle")) }
}

impl ModsPage {
    // Returns the store changes the Mods page redraws for.
    pub fn reads() -> Changed {
        Changed::MODS
            | Changed::PROFILES
            | Changed::LOADER
            | Changed::FPS
            | Changed::SETTINGS
            | Changed::LANGUAGE
            | Changed::UI
            | Changed::GAMES
            | Changed::SESSION
            | Changed::CUSTOMIZATION
    }

    // Plants the page with its face, starting a game swap unless the game's reads are already in.
    pub fn plant(cx: &mut Cx, parent: NodeId) -> Result<ModsPage, String> {
        if cx.scene().is_none() {
            return Err("the window has no scene to plant the Mods page in".to_string());
        }
        let page = GlassPage::plant(cx, parent, page_props());
        let active = cx.stores.ui.active_game;
        let mut mods_page = ModsPage {
            page,
            face: None,
            leaving: None,
            shown: active,
            wanted: active,
            setup_open: None,
            browse_seed: None,
            rescan: None,
            loader_key: None,
            swap: Rc::new(RefCell::new(Swap::default())),
            swap_timer: None,
        };
        if let Some(facts) = mods_page.facts(cx) {
            let kind = face_kind(Some(&facts.status)).unwrap_or(FaceKind::OptIn);
            mods_page.face = Some(Face::plant(cx, mods_page.page.body, kind, &facts, &None));
        }
        if already_loaded(cx.stores, active) {
            mods_page.swap.borrow_mut().swapped = true;
            let tools = cx.stores.mods.status.as_ref().is_some_and(|status| status.toolchain_installed);
            mods_page.loader_key = Some((active, tools, true));
        } else {
            mods_page.start_swap(cx);
        }
        mods_page.follow(cx);
        Ok(mods_page)
    }

    // Starts a swap when the active game moved, lands a finished one, tracks a refresh and redraws.
    pub fn update(&mut self, cx: &mut Cx, changed: Changed) {
        if !changed.meets(ModsPage::reads()) {
            return;
        }
        if cx.stores.ui.active_game != self.wanted {
            self.start_swap(cx);
        }
        let landed = {
            let mut swap = self.swap.borrow_mut();
            std::mem::take(&mut swap.landed) && !std::mem::replace(&mut swap.swapped, true)
        };
        if landed {
            self.swap_to_wanted();
        }
        if let Some(rescan) = self.rescan.as_mut().filter(|rescan| rescan.began != cx.now) {
            rescan.mods |= changed.meets(Changed::MODS);
            rescan.profiles |= changed.meets(Changed::PROFILES);
            if rescan.mods && rescan.profiles {
                self.rescan = None;
            }
        }
        self.follow(cx);
        self.draw(cx, changed);
    }

    // Handles timers, carries out what the face asked for and redraws when anything took the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if let Event::Timer(id) = event {
            if self.timer(cx, *id) {
                return true;
            }
        }
        let mut asks = Vec::new();
        let mut took = self.face.as_mut().is_some_and(|face| face.event(cx, event, &mut asks));
        took |= !asks.is_empty();
        for ask in asks {
            self.act(cx, ask);
        }
        if took {
            self.draw(cx, Changed::NONE);
        }
        took
    }

    // Drops the pending swap's answers and removes the faces and the page.
    pub fn remove(self, cx: &mut Cx) {
        self.swap.borrow_mut().token += 1;
        if let Some(face) = self.face {
            face.remove(cx);
        }
        if let Some((_, face)) = self.leaving {
            face.remove(cx);
        }
        self.page.remove(cx);
    }

    // Gathers the redraw facts for the shown game.
    fn facts(&self, cx: &mut Cx) -> Option<Facts> {
        Facts::of(cx, self.shown, self.setup_open, self.rescan.is_some(), Some(self.page.node))
    }

    // Shows the wanted game and forgets which setup was opened.
    fn swap_to_wanted(&mut self) {
        self.shown = self.wanted;
        self.setup_open = None;
    }

    // Starts reading the active game in the background with a new token and the 2.5 s wait.
    fn start_swap(&mut self, cx: &mut Cx) {
        let id = cx.stores.ui.active_game;
        self.wanted = id;
        let token = {
            let mut swap = self.swap.borrow_mut();
            *swap = Swap { token: swap.token + 1, game: Some(id), ..Swap::default() };
            swap.token
        };
        self.swap_timer = Some(cx.timer(SWAP_WAIT));
        let swap = Rc::downgrade(&self.swap);
        store::prepare(cx, id, move |cx, _, held| prepared(cx, swap, token, id, held));
    }

    // Refreshes mods for the active game when needed, and reloads loader settings when the shown game changes.
    fn follow(&mut self, cx: &mut Cx) {
        let active = cx.stores.ui.active_game;
        let store = &cx.stores.mods;
        let elsewhere = store.loaded_game.as_deref().is_some_and(|loaded| loaded != active.as_str());
        if elsewhere && store.requested_game.as_deref() != Some(active.as_str()) {
            store::refresh(cx, active.as_str());
        }
        let store = &cx.stores.mods;
        let tools = store.status.as_ref().is_some_and(|status| status.toolchain_installed);
        let current = store.loaded_game.as_deref() == Some(self.shown.as_str());
        let key = (self.shown, tools, current);
        if self.loader_key == Some(key) {
            return;
        }
        self.loader_key = Some(key);
        match (current, tools) {
            (true, true) => store::reload_loader(cx, self.shown),
            (true, false) => store::set_loader(cx.stores, self.shown, Vec::new()),
            (false, _) => {}
        }
    }

    // Handles the swap wait, the face fade and the view's fade, telling whether the timer was the page's.
    fn timer(&mut self, cx: &mut Cx, id: u32) -> bool {
        if self.swap_timer == Some(id) {
            self.swap_timer = None;
            if !std::mem::replace(&mut self.swap.borrow_mut().swapped, true) {
                self.swap_to_wanted();
                self.follow(cx);
                self.draw(cx, Changed::NONE);
            }
            return true;
        }
        if self.leaving.as_ref().is_some_and(|(timer, _)| *timer == id) {
            if let Some((_, face)) = self.leaving.take() {
                face.remove(cx);
            }
            if let Some(facts) = self.facts(cx) {
                let kind = face_kind(Some(&facts.status)).unwrap_or(FaceKind::OptIn);
                let face = Face::plant(cx, self.page.body, kind, &facts, &self.browse_seed);
                if let Some(scene) = cx.scene() {
                    fade_in(scene, face.node(), FACE_FADE_MS);
                }
                self.face = Some(face);
            }
            return true;
        }
        let Some(facts) = self.facts(cx) else {
            return false;
        };
        let seed = self.browse_seed.clone();
        self.face.as_mut().is_some_and(|face| face.timer(cx, id, &facts, &seed))
    }

    // Fades to the other face when mod support switched, else redraws the current one.
    fn draw(&mut self, cx: &mut Cx, changed: Changed) {
        self.page.set(cx, page_props());
        let facts = self.facts(cx);
        let wanted = face_kind(facts.as_ref().map(|facts| &facts.status));
        if self.leaving.is_none() && wanted != self.face.as_ref().map(Face::kind) {
            match self.face.take() {
                Some(face) => {
                    if let Some(scene) = cx.scene() {
                        scene.animate(face.node(), &[(Property::Opacity, 0.0)], fade(FACE_FADE_MS));
                    }
                    let timer = cx.timer(Duration::from_millis(u64::from(FACE_FADE_MS)));
                    self.leaving = Some((timer, face));
                }
                None => {
                    if let (Some(kind), Some(facts)) = (wanted, facts.as_ref()) {
                        let face = Face::plant(cx, self.page.body, kind, facts, &self.browse_seed);
                        if let Some(scene) = cx.scene() {
                            fade_in(scene, face.node(), FACE_FADE_MS);
                        }
                        self.face = Some(face);
                    }
                }
            }
            return;
        }
        if let (Some(face), Some(facts)) = (self.face.as_mut(), facts.as_ref()) {
            face.set(cx, facts, changed, &self.browse_seed);
        }
    }

    // Carries out one ask against the shown game, from switches and folder changes to tab picks.
    fn act(&mut self, cx: &mut Cx, ask: Ask) {
        let id = self.shown;
        match ask {
            Ask::TurnOn => enable_master(cx),
            Ask::Master(on) => set_config_value(cx, "behavior.modsEnabled", json!(on), move |cx, _, saved| {
                if saved {
                    store::edit(cx, |store| store.master_enabled = on);
                }
            }),
            Ask::UseMods(on) => {
                let args = vec![json!(id.as_str()), json!(on)];
                ipc::action(cx, Some("actions.failed.saveSetting"), "set-game-mods-enabled", args, move |cx, _, _| {
                    store::refresh_if_current(cx, id.as_str());
                });
            }
            Ask::GameSetting(key, on) => {
                let path = format!("games.{}.{key}", id.as_str());
                set_config_value(cx, &path, json!(on), move |cx, _, _| {
                    store::refresh_if_current(cx, id.as_str())
                });
            }
            Ask::Rescan => {
                if self.rescan.is_none() {
                    self.rescan = Some(Rescan { began: cx.now, mods: false, profiles: false });
                    store::refresh(cx, id.as_str());
                    store::refresh_profiles(cx, id.as_str());
                }
            }
            Ask::Loader(setting, value) => {
                set_loader_setting(cx, Some(id.as_str()), &setting, &value, false, move |cx, _, saved| {
                    if saved.ok {
                        store::reload_loader(cx, id);
                    }
                });
            }
            Ask::OpenFolder => open_mods_folder(cx, id),
            Ask::ChangeFolder | Ask::ResetFolder => {
                let status = cx.stores.mods.status.clone().unwrap_or_default();
                let folder = status.toolchain_path.clone();
                confirm_folder(cx, matches!(ask, Ask::ResetFolder), folder, version_variant(&status));
            }
            Ask::RollBackTools => roll_back_mod_tools(cx, id, move |cx, _, done| {
                if done {
                    let text = tv("mods.page.toasts.rolledBackText", &[("game", Arg::Text(game(id).name.to_string()))]);
                    push(cx, NotifType::Success, t("mods.page.toasts.rolledBackTitle"), text);
                }
                store::refresh_if_current(cx, id.as_str());
            }),
            Ask::Setup(open) => self.setup_open = Some(open),
            Ask::Tab(tab) => store::set_mods_tab(cx.stores, tab),
            Ask::Part(PartOut::Took) => {}
            Ask::Part(PartOut::Browse) => store::set_mods_tab(cx.stores, ModsTab::Browse),
            Ask::Part(PartOut::OpenGameBanana(seed)) => {
                self.browse_seed = Some(seed);
                store::set_mods_tab(cx.stores, ModsTab::Browse);
            }
            Ask::Part(PartOut::InitialModHandled) => self.browse_seed = None,
        }
    }
}

// Returns the loader's name in capitals, or XXMI when it is not known.
fn version_variant(status: &ModsStatus) -> String {
    status.variant.as_deref().map_or_else(|| "XXMI".to_string(), str::to_uppercase)
}

// Turns mod support on, refreshes the active game's mods and pushes a success notice.
fn enable_master(cx: &mut Cx) {
    set_config_value(cx, "behavior.modsEnabled", json!(true), |cx, _, saved| {
        if !saved {
            return;
        }
        store::edit(cx, |store| store.master_enabled = true);
        let active = cx.stores.ui.active_game;
        store::refresh_if_current(cx, active.as_str());
        let notice = Notice::new(NotifType::Success, t("mods.page.off.enabledTitle"), t("mods.page.off.enabledText"));
        push_notice(cx, notice);
    });
}

// ------------ The Faces ------------
// Off: the opt-in panel. On: the picker, the mod support box, the frame rate unlock, then
// the view switch while the game supports mods.

struct ModsFace {
    node: NodeId,
    grid: GamePickerGrid,
    heading: GroupLabel,
    master: Switch,
    rows: Vec<SettingRow>,
    setup_slot: NodeId,
    setup: Option<Setup>,
    fps_slot: NodeId,
    fps: Option<FpsUnlockSection>,
    view_slot: NodeId,
    view: Option<ViewSwitch>,
}

enum Face {
    OptIn(ModsOptIn),
    Mods(Box<ModsFace>),
}

// Returns the game picker props, limited to games with mod support and their status lines.
fn picker_props(facts: &Facts) -> GamePickerProps {
    let capable: Vec<GameId> =
        facts.status.supported_games.iter().filter_map(|row| row.id.parse::<GameId>().ok()).collect();
    let ids = (!capable.is_empty()).then_some(capable);
    let shown = ids.clone().unwrap_or_else(|| GameId::ALL.to_vec());
    let subtitle_for = shown.into_iter().map(|id| (id, picker_subtitle(&facts.status, id))).collect();
    GamePickerProps { ids, subtitle_for }
}

// Returns the mod-capable games with their loaders for the opt-in panel.
fn opt_in_games(status: &ModsStatus) -> Vec<OptInGame> {
    let row = |found: &ModSupportedGame| {
        found.id.parse::<GameId>().ok().map(|id| OptInGame { id, variant: found.variant.clone() })
    };
    status.supported_games.iter().filter_map(row).collect()
}

// Returns the mod support switch's card and toggle, with the risk warning as its description.
fn master_props(facts: &Facts) -> (CardProps, ToggleProps) {
    let title = t("settings.mods.enableModSupport");
    let card = CardProps {
        title: title.clone(),
        description: Some(t(MOD_RISK_WARNING)),
        icon: icon(ALERT_TRIANGLE),
        ..CardProps::default()
    };
    (card, switch(facts.master, false, &title))
}

impl ModsFace {
    // Plants the mods face: picker, mod support box, frame rate unlock and the view slot.
    fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts, seed: &Option<BrowseSeed>) -> ModsFace {
        let node = column(cx, parent, flow());
        let grid = GamePickerGrid::plant(cx, node, picker_props(facts));
        let section = column(cx, node, flow());
        let heading = GroupLabel::plant(cx, section, LabelProps::default());
        let group = GroupBox::plant(cx, section, BoxProps::default());
        let (card, toggle) = master_props(facts);
        let master = Switch::plant(cx, group.node, card, toggle);
        let rows = mods_settings().iter().map(|setting| SettingRow::plant(cx, group.node, setting)).collect();
        let setup_slot = column(cx, group.node, flow());
        let fps_slot = column(cx, node, flow());
        let view_slot = column(cx, node, flow());
        let mut face = ModsFace {
            node,
            grid,
            heading,
            master,
            rows,
            setup_slot,
            setup: None,
            fps_slot,
            fps: None,
            view_slot,
            view: None,
        };
        face.set(cx, facts, Changed::NONE, seed);
        face
    }

    // Redraws the face, swapping between the tools setup and the unsupported card as support changes.
    fn set(&mut self, cx: &mut Cx, facts: &Facts, changed: Changed, seed: &Option<BrowseSeed>) {
        self.grid.set(cx, picker_props(facts));
        self.heading.set(cx, LabelProps { label: t("settings.groups.modSupport"), ..LabelProps::default() });
        let (card, toggle) = master_props(facts);
        self.master.set(cx, card, toggle);
        for row in &mut self.rows {
            row.update(cx);
        }
        match (facts.status.supports_mods, self.setup.as_mut()) {
            (true, Some(Setup::Tools(tools))) => tools.set(cx, facts),
            (false, Some(Setup::Unsupported(card))) => card.set(cx, unsupported_props(facts)),
            (supported, _) => {
                match self.setup.take() {
                    Some(Setup::Tools(tools)) => tools.remove(cx),
                    Some(Setup::Unsupported(card)) => card.remove(cx),
                    None => {}
                }
                self.setup = Some(if supported {
                    Setup::Tools(Box::new(Tools::plant(cx, self.setup_slot, facts)))
                } else {
                    Setup::Unsupported(SettingCard::plant(cx, self.setup_slot, unsupported_props(facts)))
                });
            }
        }
        FpsUnlockSection::place(cx, self.fps_slot, &mut self.fps, facts.shown);
        match (facts.status.supports_mods, self.view.as_mut()) {
            (true, Some(view)) => view.set(cx, facts, changed, seed),
            (true, None) => self.view = Some(ViewSwitch::plant(cx, self.view_slot, facts, seed)),
            (false, _) => {
                if let Some(view) = self.view.take() {
                    view.remove(cx);
                }
            }
        }
    }

    // Passes the event to every part of the face, collecting asks and telling whether one took it.
    fn event(&mut self, cx: &mut Cx, event: &Event, asks: &mut Vec<Ask>) -> bool {
        let mut took = self.grid.event(cx, event).is_some();
        if let Some(on) = self.master.toggle.event(cx, event) {
            asks.push(Ask::Master(on));
        }
        for row in &mut self.rows {
            took |= row.event(cx, event);
        }
        if let Some(Setup::Tools(tools)) = self.setup.as_mut() {
            tools.event(cx, event, asks);
        }
        if let Some(section) = self.fps.as_mut() {
            took |= section.event(cx, event);
        }
        if let Some(view) = self.view.as_mut() {
            view.event(cx, event, asks);
        }
        took
    }

    // Removes every part of the face and the face itself.
    fn remove(self, cx: &mut Cx) {
        self.grid.remove(cx);
        for row in self.rows {
            row.remove(cx);
        }
        match self.setup {
            Some(Setup::Tools(tools)) => tools.remove(cx),
            Some(Setup::Unsupported(card)) => card.remove(cx),
            None => {}
        }
        if let Some(section) = self.fps {
            section.remove(cx);
        }
        if let Some(view) = self.view {
            view.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

impl Face {
    // Plants the opt-in or mods face.
    fn plant(cx: &mut Cx, parent: NodeId, kind: FaceKind, facts: &Facts, seed: &Option<BrowseSeed>) -> Face {
        match kind {
            FaceKind::OptIn => Face::OptIn(ModsOptIn::plant(cx, parent, opt_in_games(&facts.status))),
            FaceKind::Mods => Face::Mods(Box::new(ModsFace::plant(cx, parent, facts, seed))),
        }
    }

    // Returns which face this is.
    fn kind(&self) -> FaceKind {
        match self {
            Face::OptIn(_) => FaceKind::OptIn,
            Face::Mods(_) => FaceKind::Mods,
        }
    }

    // Returns the face's root node.
    fn node(&self) -> NodeId {
        match self {
            Face::OptIn(face) => face.node,
            Face::Mods(face) => face.node,
        }
    }

    // Redraws the face, relabelling the opt-in panel only when the language changed.
    fn set(&mut self, cx: &mut Cx, facts: &Facts, changed: Changed, seed: &Option<BrowseSeed>) {
        match self {
            Face::OptIn(face) => {
                face.set(cx, opt_in_games(&facts.status), changed.meets(Changed::LANGUAGE));
            }
            Face::Mods(face) => face.set(cx, facts, changed, seed),
        }
    }

    // Passes the event to the face, turning the opt-in button's press into the turn-on ask.
    fn event(&mut self, cx: &mut Cx, event: &Event, asks: &mut Vec<Ask>) -> bool {
        match self {
            Face::OptIn(face) => match face.event(cx, event) {
                Some(OptInOut::TurnOn) => {
                    asks.push(Ask::TurnOn);
                    true
                }
                Some(OptInOut::Took) => true,
                None => false,
            },
            Face::Mods(face) => face.event(cx, event, asks),
        }
    }

    // Passes a timer to the view switch of the mods face, telling whether it was its own.
    fn timer(&mut self, cx: &mut Cx, id: u32, facts: &Facts, seed: &Option<BrowseSeed>) -> bool {
        match self {
            Face::Mods(face) => face.view.as_mut().is_some_and(|view| view.timer(cx, id, facts, seed)),
            Face::OptIn(_) => false,
        }
    }

    // Removes the face from the scene.
    fn remove(self, cx: &mut Cx) {
        match self {
            Face::OptIn(face) => face.remove(cx),
            Face::Mods(face) => face.remove(cx),
        }
    }
}

// ------------ Mods Page Setup ------------
// The mod tools setup inside the Mods page's mod support box: the expander and its rows, the loader's own settings,
// and changing the mod tools folder.

const MILLIS_MAX: f64 = 10_000.0;

// ------------ A Card With A Switch ------------

struct Switch {
    card: SettingCard,
    toggle: Toggle,
}

impl Switch {
    // Plants a setting card with a switch in its control slot.
    fn plant(cx: &mut Cx, parent: NodeId, card: CardProps, toggle: ToggleProps) -> Switch {
        let card = SettingCard::plant(cx, parent, card);
        let toggle = Toggle::plant(cx, card.control, toggle);
        Switch { card, toggle }
    }

    // Updates the card and its switch.
    fn set(&mut self, cx: &mut Cx, card: CardProps, toggle: ToggleProps) {
        self.card.set(cx, card);
        self.toggle.set(cx, toggle);
    }
}

// Returns full-size switch props with the given state and spoken label.
fn switch(checked: bool, disabled: bool, aria: &str) -> ToggleProps {
    ToggleProps { checked, disabled, aria: Some(aria.to_string()), compact: false }
}

// ------------ Loader Rows ------------
// One card per loader setting the page draws: a switch for on/off, segments for a choice, a millisecond box.

enum LoaderControl {
    Toggle(Toggle),
    Choice(SegmentedControl),
    Millis(NumberField),
}

struct LoaderRow {
    shape: (String, LoaderSettingKind, Vec<(String, String)>),
    card: SettingCard,
    control: LoaderControl,
}

// Returns what decides a loader row's control: its id, kind and choice options.
fn loader_shape(row: &LoaderSetting) -> (String, LoaderSettingKind, Vec<(String, String)>) {
    let options = row.options.iter().flatten().map(|option| (option.value.clone(), option.label.clone())).collect();
    (row.id.clone(), row.kind, options)
}

// Returns a loader setting's card, with an icon that matches its kind.
fn loader_card(row: &LoaderSetting) -> CardProps {
    let shape = match row.kind {
        LoaderSettingKind::Bool => EYE,
        LoaderSettingKind::Choice => SLIDERS_HORIZONTAL,
        LoaderSettingKind::Millis | LoaderSettingKind::Key => TIMER,
    };
    let description =
        tv("mods.page.setup.loaderSettingDescription", &[("description", Arg::Text(row.description.clone()))]);
    CardProps { title: row.label.clone(), description: Some(description), icon: icon(shape), ..CardProps::default() }
}

// Returns a millisecond box's props within the setting's bounds, off while the game is not loaded.
fn millis_props(row: &LoaderSetting, current: bool) -> NumberProps {
    let bound = |value: Option<f64>, fallback: f64| value.unwrap_or(fallback).clamp(0.0, f64::from(u32::MAX)) as u32;
    NumberProps {
        value: row.value.clone(),
        min: bound(row.min, 0.0),
        max: bound(row.max, MILLIS_MAX),
        unit: t("mods.page.setup.msUnit"),
        zero_label: "0".to_string(),
        disabled: !current,
        aria: Some(row.label.clone()),
    }
}

impl LoaderRow {
    // Plants a loader setting's card with its switch, segments or millisecond box.
    fn plant(cx: &mut Cx, parent: NodeId, row: &LoaderSetting, current: bool) -> LoaderRow {
        let card = SettingCard::plant(cx, parent, loader_card(row));
        let shape = loader_shape(row);
        let slot = card.control;
        let control = match row.kind {
            LoaderSettingKind::Bool => LoaderControl::Toggle(Toggle::plant(cx, slot, switch(false, true, ""))),
            LoaderSettingKind::Choice => {
                LoaderControl::Choice(SegmentedControl::plant(cx, slot, SegmentProps::default()))
            }
            LoaderSettingKind::Millis | LoaderSettingKind::Key => {
                LoaderControl::Millis(NumberField::plant(cx, slot, millis_props(row, current)))
            }
        };
        let mut drawn = LoaderRow { shape, card, control };
        drawn.set(cx, row, current);
        drawn
    }

    // Updates the loader row's card and control from the setting's current value.
    fn set(&mut self, cx: &mut Cx, row: &LoaderSetting, current: bool) {
        self.card.set(cx, loader_card(row));
        match &mut self.control {
            LoaderControl::Toggle(toggle) => toggle.set(cx, switch(row.value == "1", !current, &row.label)),
            LoaderControl::Choice(segments) => {
                let options = self.shape.2.clone();
                let props = SegmentProps {
                    options,
                    value: row.value.clone(),
                    aria: Some(row.label.clone()),
                    ..SegmentProps::default()
                };
                segments.set(cx, props);
            }
            LoaderControl::Millis(number) => number.set(cx, millis_props(row, current)),
        }
    }

    // Returns the new value the user set on the loader row, if any.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<String> {
        match &mut self.control {
            LoaderControl::Toggle(toggle) => toggle.event(cx, event).map(|on| if on { "1" } else { "0" }.to_string()),
            LoaderControl::Choice(segments) => segments.event(cx, event),
            LoaderControl::Millis(number) => number.event(cx, event),
        }
    }
}

// ------------ Mod Tools Setup ------------
// The expander under the mod support switch: use mods in this game, the DX11 notice, the game's own mod settings,
// refreshing the mod list, the loader's settings and the mod tools folder.

struct Tools {
    expander: SettingsExpander,
    use_mods: Switch,
    dx11_slot: NodeId,
    dx11: Option<SettingCard>,
    settings_slot: NodeId,
    settings: Vec<(String, Switch)>,
    rescan: SettingCard,
    rescan_button: ActionButton,
    loader_slot: NodeId,
    loader: Vec<LoaderRow>,
    roll_back_slot: NodeId,
    roll_back: Option<(SettingCard, ActionButton)>,
    folder: SettingCard,
    open: ActionButton,
    change: ActionButton,
    reset: ActionButton,
}

// Returns the loader roll back card and button when an earlier loader version is kept, or none.
fn roll_back_props(facts: &Facts) -> Option<(CardProps, ButtonProps)> {
    let previous = facts.status.previous_version.as_ref().filter(|_| facts.tools)?;
    let version = format!("{} {previous}", version_variant(&facts.status));
    let card = CardProps {
        title: t("mods.page.setup.rollBackTitle"),
        description: Some(tv("mods.page.setup.rollBackDescription", &[("version", Arg::Text(version))])),
        icon: icon(UNDO_2),
        ..CardProps::default()
    };
    let button = ButtonProps {
        label: t("mods.page.setup.rollBack"),
        disabled: !facts.current || facts.status.tools_installing,
        ..ButtonProps::default()
    };
    Some((card, button))
}

// Returns the setup expander's props with its summary line and open state.
fn expander_props(facts: &Facts) -> ExpanderProps {
    ExpanderProps {
        icon: Icon { shape: SETTINGS_2, size: 18.0, spin: false },
        title: t("mods.page.setup.title"),
        summary: Some(setup_summary(&facts.status, facts.name)),
        description: None,
        disabled: false,
        open: Some(facts.show_setup),
    }
}

// Returns the use-mods card and switch, off without mod tools or while the game is not loaded.
fn use_mods_props(facts: &Facts) -> (CardProps, ToggleProps) {
    let title = tv("mods.page.setup.useMods", &facts.game_var());
    let key = match (facts.tools, facts.status.experimental) {
        (false, _) => "mods.page.setup.useModsNoTools",
        (true, true) => "mods.page.setup.useModsExperimental",
        (true, false) => "mods.page.setup.useModsDescription",
    };
    let card = CardProps {
        title: title.clone(),
        description: Some(t(key)),
        icon: icon(PUZZLE),
        disabled: !facts.tools,
        ..CardProps::default()
    };
    (card, switch(facts.status.game_enabled, !facts.tools || !facts.current, &title))
}

// Returns the mod tools folder card, saying when the folder is the default one.
fn folder_props(facts: &Facts) -> CardProps {
    let path = facts.status.toolchain_path.clone();
    let description = if facts.status.is_default {
        tv("mods.page.setup.folderDefault", &[("path", Arg::Text(path))]).trim().to_string()
    } else {
        path
    };
    CardProps {
        title: t("mods.page.setup.folderTitle"),
        description: Some(description),
        icon: icon(FOLDER_COG),
        ..CardProps::default()
    }
}

// Returns the refresh card and its button, spinning and disabled while a refresh runs.
fn rescan_props(facts: &Facts) -> (CardProps, ButtonProps) {
    let card = CardProps {
        title: t("mods.page.setup.rescanTitle"),
        description: Some(t("mods.page.setup.rescanDescription")),
        icon: icon(REFRESH_CW),
        ..CardProps::default()
    };
    let spin = facts.rescanning && !peebify_ui::motion::reduced();
    let button = ButtonProps {
        label: t("common.refresh"),
        icon: Some(Icon { shape: REFRESH_CW, size: 15.0, spin }),
        disabled: facts.rescanning || !facts.current,
        ..ButtonProps::default()
    };
    (card, button)
}

// Returns the folder's open, change and reset buttons, with reset off on the default folder.
fn folder_buttons(facts: &Facts) -> [ButtonProps; 3] {
    let open = ButtonProps {
        label: t("common.open"),
        icon: Some(Icon { shape: FOLDER_OPEN, size: 15.0, spin: false }),
        disabled: !facts.tools || !facts.current,
        ..ButtonProps::default()
    };
    let change = ButtonProps { label: t("mods.page.setup.change"), ..ButtonProps::default() };
    let reset = ButtonProps { label: t("common.reset"), disabled: facts.status.is_default, ..ButtonProps::default() };
    [open, change, reset]
}

impl Tools {
    // Plants the setup expander with every card and button, then fills them.
    fn plant(cx: &mut Cx, parent: NodeId, facts: &Facts) -> Tools {
        let expander = SettingsExpander::plant(cx, parent, expander_props(facts));
        let body = expander.body;
        let (card, toggle) = use_mods_props(facts);
        let use_mods = Switch::plant(cx, body, card, toggle);
        let dx11_slot = column(cx, body, flow());
        let settings_slot = column(cx, body, flow());
        let (card, button) = rescan_props(facts);
        let rescan = SettingCard::plant(cx, body, card);
        let rescan_button = ActionButton::plant(cx, rescan.control, button);
        let loader_slot = column(cx, body, flow());
        let roll_back_slot = column(cx, body, flow());
        let folder = SettingCard::plant(cx, body, folder_props(facts));
        let [open, change, reset] = folder_buttons(facts);
        let open = ActionButton::plant(cx, folder.control, open);
        let change = ActionButton::plant(cx, folder.control, change);
        let reset = ActionButton::plant(cx, folder.control, reset);
        let mut tools = Tools {
            expander,
            use_mods,
            dx11_slot,
            dx11: None,
            settings_slot,
            settings: Vec::new(),
            rescan,
            rescan_button,
            loader_slot,
            loader: Vec::new(),
            roll_back_slot,
            roll_back: None,
            folder,
            open,
            change,
            reset,
        };
        tools.set(cx, facts);
        tools
    }

    // Redraws the setup, showing the DX11 notice only when mods force it on a game with an API choice.
    fn set(&mut self, cx: &mut Cx, facts: &Facts) {
        self.expander.set(cx, expander_props(facts));
        let (card, toggle) = use_mods_props(facts);
        self.use_mods.set(cx, card, toggle);
        let dx11 = facts.status.forces_dx11 && facts.status.game_enabled && game(facts.shown).graphics_api_choice;
        let dx11_card = CardProps {
            title: t("mods.page.setup.dx11Title"),
            description: Some(tv("mods.page.setup.dx11Description", &facts.game_var())),
            icon: icon(LOCK),
            ..CardProps::default()
        };
        match (dx11, self.dx11.as_mut()) {
            (true, Some(card)) => card.set(cx, dx11_card),
            (true, None) => self.dx11 = Some(SettingCard::plant(cx, self.dx11_slot, dx11_card)),
            (false, _) => {
                if let Some(card) = self.dx11.take() {
                    card.remove(cx);
                }
            }
        }
        self.set_game_settings(cx, facts);
        let (card, button) = rescan_props(facts);
        self.rescan.set(cx, card);
        self.rescan_button.set(cx, button);
        self.set_loader(cx, facts);
        match (roll_back_props(facts), self.roll_back.as_mut()) {
            (Some((card, button)), Some((drawn, press))) => {
                drawn.set(cx, card);
                press.set(cx, button);
            }
            (Some((card, button)), None) => {
                let drawn = SettingCard::plant(cx, self.roll_back_slot, card);
                let press = ActionButton::plant(cx, drawn.control, button);
                self.roll_back = Some((drawn, press));
            }
            (None, _) => {
                if let Some((drawn, _)) = self.roll_back.take() {
                    drawn.remove(cx);
                }
            }
        }
        self.folder.set(cx, folder_props(facts));
        let [open, change, reset] = folder_buttons(facts);
        self.open.set(cx, open);
        self.change.set(cx, change);
        self.reset.set(cx, reset);
    }

    // Keeps one switch per game mod setting, replanting them all when the keys change.
    fn set_game_settings(&mut self, cx: &mut Cx, facts: &Facts) {
        let rows = &facts.status.game_settings;
        let keys: Vec<&str> = rows.iter().map(|row| row.key.as_str()).collect();
        if keys != self.settings.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>() {
            for (_, row) in self.settings.drain(..) {
                row.card.remove(cx);
            }
        }
        for (at, row) in rows.iter().enumerate() {
            let card = CardProps {
                title: row.label.clone(),
                description: Some(row.description.clone()),
                icon: icon(WAND_2),
                ..CardProps::default()
            };
            let toggle = switch(row.value, !facts.current, &row.label);
            match self.settings.get_mut(at) {
                Some((_, drawn)) => drawn.set(cx, card, toggle),
                None => {
                    let drawn = Switch::plant(cx, self.settings_slot, card, toggle);
                    self.settings.push((row.key.clone(), drawn));
                }
            }
        }
    }

    // Keeps one row per drawn loader setting, replanting them all when their shapes change.
    fn set_loader(&mut self, cx: &mut Cx, facts: &Facts) {
        let shapes: Vec<_> = facts.loader.iter().map(loader_shape).collect();
        if shapes != self.loader.iter().map(|row| row.shape.clone()).collect::<Vec<_>>() {
            for row in self.loader.drain(..) {
                row.card.remove(cx);
            }
            for row in &facts.loader {
                let drawn = LoaderRow::plant(cx, self.loader_slot, row, facts.current);
                self.loader.push(drawn);
            }
            return;
        }
        for (drawn, row) in self.loader.iter_mut().zip(&facts.loader) {
            drawn.set(cx, row, facts.current);
        }
    }

    // Collects what the user changed in the setup as asks for the page.
    fn event(&mut self, cx: &mut Cx, event: &Event, asks: &mut Vec<Ask>) {
        if let Some(open) = self.expander.event(cx, event) {
            asks.push(Ask::Setup(open));
        }
        if let Some(on) = self.use_mods.toggle.event(cx, event) {
            asks.push(Ask::UseMods(on));
        }
        for (key, row) in &mut self.settings {
            if let Some(on) = row.toggle.event(cx, event) {
                asks.push(Ask::GameSetting(key.clone(), on));
            }
        }
        if self.rescan_button.event(cx, event).is_some() {
            asks.push(Ask::Rescan);
        }
        for row in &mut self.loader {
            if let Some(value) = row.event(cx, event) {
                asks.push(Ask::Loader(row.shape.0.clone(), value));
            }
        }
        if self.roll_back.as_mut().is_some_and(|(_, press)| press.event(cx, event).is_some()) {
            asks.push(Ask::RollBackTools);
        }
        for (button, ask) in [
            (&mut self.open, Ask::OpenFolder),
            (&mut self.change, Ask::ChangeFolder),
            (&mut self.reset, Ask::ResetFolder),
        ] {
            if button.event(cx, event).is_some() {
                asks.push(ask);
            }
        }
    }

    // Removes the loader rows and the whole expander.
    fn remove(self, cx: &mut Cx) {
        for row in self.loader {
            row.card.remove(cx);
        }
        self.expander.remove(cx);
    }
}

enum Setup {
    Unsupported(SettingCard),
    Tools(Box<Tools>),
}

// Returns the card shown when no loader supports the game.
fn unsupported_props(facts: &Facts) -> CardProps {
    CardProps {
        title: tv("mods.page.unsupported.title", &facts.game_var()),
        description: Some(t("mods.page.unsupported.noLoader")),
        icon: icon(PUZZLE),
        ..CardProps::default()
    }
}

// ------------ Folder Changes ------------
// Changing or resetting the mod tools folder asks first; once it is done the toast says whether the tools are in it.

// Asks before changing or resetting the mod tools folder, then does it and announces the result.
fn confirm_folder(cx: &mut Cx, reset: bool, folder: String, variant: String) {
    let (title, message, confirm) = if reset {
        (
            "mods.page.confirm.resetFolderTitle",
            "mods.page.confirm.resetFolderMessage",
            "mods.page.confirm.resetFolderConfirm",
        )
    } else {
        (
            "mods.page.confirm.changeFolderTitle",
            "mods.page.confirm.changeFolderMessage",
            "mods.page.confirm.changeFolderConfirm",
        )
    };
    let on_confirm = Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| {
        let variant = variant.clone();
        let done = move |cx: &mut Cx<'_>, _: &mut Screens, path: Option<String>| announce_folder(cx, path, variant);
        if reset {
            reset_mods_path(cx, done);
        } else {
            choose_mods_path(cx, done);
        }
    });
    let confirm = Confirm {
        title: t(title),
        message: tv(message, &[("folder", Arg::Text(folder))]),
        confirm_label: Some(t(confirm)),
        cancel_label: None,
        danger: false,
        on_confirm,
    };
    store::open_confirm(cx.stores, confirm);
}

// Refreshes the mods and tells in a toast whether the mod tools are in the new folder.
fn announce_folder(cx: &mut Cx, path: Option<String>, variant: String) {
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        return;
    };
    let active = cx.stores.ui.active_game;
    store::refresh_if_current(cx, active.as_str());
    get_mods_status(cx, active, move |cx, _, status| {
        let key = if status.toolchain_installed {
            "mods.page.toasts.folderChangedFound"
        } else {
            "mods.page.toasts.folderChangedMissing"
        };
        let text = tv(key, &[("path", Arg::Text(path)), ("variant", Arg::Text(variant))]);
        push_notice(cx, Notice::new(NotifType::Info, t("mods.page.toasts.folderChangedTitle"), text));
    });
}

// ------------ Mods Opt-In ------------
// What the Mods tab shows while mod support is off: what mods add, the games they work with, and the risk right
// beside the button that turns them on.

const FEATURES: [(&[&str], &str, &str); 2] = [
    (LAYERS, "mods.page.off.library", "mods.page.off.libraryText"),
    (SEARCH, "mods.page.off.browse", "mods.page.off.browseText"),
];
const BUTTON_INK: Color = Color { r: 17, g: 17, b: 17, a: 1.0 };
const BUTTON_RADIUS: f32 = 12.0;
const BUTTON_PRESS: f32 = 0.975;
const BODY_MEASURE: f32 = 50.0;
const RISK_MEASURE: f32 = 62.0;

// ------------ Words ------------
// Each line of text the panel draws, kept by its key so a language change redraws it in place.

#[derive(Clone, Copy)]
struct Words {
    key: &'static str,
    font: Font,
    color: Color,
    leading: LineHeight,
    upper: bool,
    measure: Option<f32>,
}

// Returns a line of text for the key in the given font, colour and line height.
const fn words(key: &'static str, font: Font, color: Color, leading: LineHeight) -> Words {
    Words { key, font, color, leading, upper: false, measure: None }
}

// Returns a small spaced capital line, as used for the badge and the games heading.
fn eyebrow(key: &'static str, color: Color) -> Words {
    Words { upper: true, ..words(key, super::sans(10.0, 600), color, LineHeight::Times(1.0)) }
}

// Builds the text look of a line in the current language, wrapped at its measure when it has one.
fn look_of(words: Words, ch: f32) -> TextLook {
    let mut look = label(&t(words.key), words.font, words.color);
    look.line_height = words.leading;
    look.wrap = Some(words.measure.map_or(100_000.0, |count| count * ch));
    if words.upper {
        (look.upper, look.tracking_em) = (true, 0.08);
    }
    look
}

// Returns the width of one figure in the font, never less than a pixel.
fn ch_of(cx: &mut Cx, font: Font) -> f32 {
    Stage::of(cx.ui).measure(&label("0", font, white(1.0)), 1.0).width.max(1.0)
}

// ------------ Game Tiles ------------
// One tile per mod-capable game: its icon (the stock one when a custom icon fails), its name cut short to fit, and
// the loader it uses.

#[derive(Clone, Debug, PartialEq)]
pub struct OptInGame {
    pub id: GameId,
    pub variant: String,
}

struct OptInTile {
    node: NodeId,
    id: GameId,
    icon: NodeId,
    source: Option<Source>,
}

// Returns a game tile's icon picture, or a faint box when there is none.
fn opt_in_icon_content(source: Option<&Source>) -> Content {
    match source {
        Some(source) => {
            Content::Image(ImageLook { radius: Corners::all(RADIUS_TILE), ..ImageLook::of(source.clone()) })
        }
        None => Content::Box(plate(white(0.06), None, RADIUS_TILE)),
    }
}

// Plants one game tile with its icon, its shortened name and its loader.
fn plant_tile(scene: &mut Scene, parent: NodeId, game_row: &OptInGame, source: Option<Source>) -> OptInTile {
    let node = scene.add(parent, Content::Box(plate(white(0.05), Some((white(0.08), false)), RADIUS_UI)));
    let min = (Dim::Px(0.0), Dim::Auto);
    let row = Style { align: Align::Center, gap: (10.0, 0.0), padding: pad(13.0, 11.0), min, ..flow() };
    scene.set_style(node, row);
    let icon = scene.add(node, opt_in_icon_content(source.as_ref()));
    scene.set_style(icon, Style { size: (Dim::Px(30.0), Dim::Px(30.0)), shrink: 0.0, ..flow() });
    let words = scene.add(node, Content::Group);
    scene.set_style(words, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let name = scene.add(words, plain_text());
    let mut name_look = label(game(game_row.id).name, super::sans(13.0, 500), white(1.0));
    (name_look.trim, name_look.line_height) = (Trim::Ellipsis, LineHeight::Times(18.0 / 13.0));
    scene.set_content(name, Content::Text(name_look));
    scene.set_style(name, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    let variant = scene.add(words, plain_text());
    let mut variant_look = label(&game_row.variant, super::sans(11.5, 500), white(0.55));
    (variant_look.upper, variant_look.line_height) = (true, LineHeight::Times(1.3));
    scene.set_content(variant, Content::Text(variant_look));
    scene.set_style(variant, flow());
    OptInTile { node, id: game_row.id, icon, source }
}

// ------------ The Panel ------------
// Two faint panels in a column.
// The first pitches mods beside the Works with tiles, and the second holds the warning and the turn-on button.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptInOut {
    TurnOn,
    Took,
}

pub struct ModsOptIn {
    pub node: NodeId,
    texts: Vec<(NodeId, Words)>,
    side: NodeId,
    grid: NodeId,
    tiles: Vec<OptInTile>,
    games: Vec<OptInGame>,
    button: NodeId,
    button_text: NodeId,
}

// Plants one of the faint wrapping panels with its gap, padding and alignment.
fn panel(scene: &mut Scene, parent: NodeId, gap: (f32, f32), padding: (f32, f32), align: Align) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(white(0.05), Some((white(0.08), false)), RADIUS_UI)));
    let padding = pad(padding.0, padding.1);
    scene.set_style(node, Style { direction: Direction::Row, wrap: true, align, gap, padding, ..flow() });
    node
}

// Plants a column group with the given gap.
fn stack(scene: &mut Scene, parent: NodeId, gap: f32) -> NodeId {
    let node = scene.add(parent, Content::Group);
    scene.set_style(node, Style { direction: Direction::Column, gap: (0.0, gap), ..flow() });
    node
}

// Plants a fixed square box that centres what it holds.
fn square_box(scene: &mut Scene, parent: NodeId, side: f32, fill: Color, radius: f32) -> NodeId {
    let node = scene.add(parent, Content::Box(plate(fill, None, radius)));
    let (size, middle) = ((Dim::Px(side), Dim::Px(side)), Align::Center);
    scene.set_style(node, Style { size, align: middle, justify: middle, shrink: 0.0, ..flow() });
    node
}

// Returns the turn-on button's white box, with the raised shadow when hovered.
fn button_look(raised: bool) -> BoxLook {
    let shadows = if raised { START_RAISED.to_vec() } else { vec![START] };
    BoxLook { shadows, ..plate(white(1.0), None, BUTTON_RADIUS) }
}

// Returns the turn-on button's hover and press looks, with its slight shrink when pressed.
fn button_states() -> States {
    let press = BoxLook { shadows: vec![START_PRESSED], ..button_look(false) };
    let hover = Some(Content::Box(button_look(true)));
    States { hover, press: Some(Content::Box(press)), press_scale: Some(BUTTON_PRESS), ms: HOVER_MS }
}

// Returns a shrinking column style with the given grow, basis and gap.
fn flex(grow: f32, basis: f32, gap: f32) -> Style {
    let min = (Dim::Px(0.0), Dim::Auto);
    Style { direction: Direction::Column, grow, shrink: 1.0, basis: Dim::Px(basis), min, gap: (0.0, gap), ..flow() }
}

// Returns the figure widths of the pitch and the risk text fonts.
fn measures(cx: &mut Cx) -> (f32, f32) {
    (ch_of(cx, super::sans(14.0, 400)), ch_of(cx, super::sans(13.0, 400)))
}

impl ModsOptIn {
    // Plants both panels and the button.
    pub fn plant(cx: &mut Cx, parent: NodeId, games: Vec<OptInGame>) -> ModsOptIn {
        let (body_ch, risk_ch) = measures(cx);
        let Some(scene) = cx.scene() else {
            let (texts, tiles, games) = (Vec::new(), Vec::new(), Vec::new());
            let (node, side, grid, button, button_text) = (parent, parent, parent, parent, parent);
            return ModsOptIn { node, texts, side, grid, tiles, games, button, button_text };
        };
        let face = stack(scene, parent, 0.0);
        let node = stack(scene, face, 18.0);
        let mut texts = Vec::new();
        let mut text = |scene: &mut Scene, parent: NodeId, words: Words, style: Style| {
            let node = scene.add(parent, plain_text());
            scene.set_style(node, style);
            texts.push((node, words));
        };
        let first = panel(scene, node, (44.0, 28.0), (33.0, 31.0), Align::Stretch);
        let lead = scene.add(first, Content::Group);
        scene.set_style(lead, flex(1.25, 400.0, 22.0));
        let top = stack(scene, lead, 10.0);
        let badge = scene.add(top, Content::Box(plate(white(0.1), None, RADIUS_SMALL)));
        scene.set_style(badge, Style { align_self: Some(Align::Start), padding: pad(8.0, 4.0), ..flow() });
        text(scene, badge, eyebrow("mods.page.off.badge", white(0.75)), flow());
        let heading = words("mods.page.off.title", super::display(22.0, 600), white(1.0), super::LEADING_TIGHT);
        text(scene, top, heading, flow());
        let pitch = Words {
            measure: Some(BODY_MEASURE),
            ..words("mods.page.off.body", super::sans(14.0, 400), white(0.8), LineHeight::Times(1.5))
        };
        text(scene, top, pitch, Style { max: (Dim::Px(BODY_MEASURE * body_ch), Dim::Auto), ..flow() });
        let features = stack(scene, lead, 16.0);
        for (shape, title, body) in FEATURES {
            let row = scene.add(features, Content::Group);
            scene.set_style(row, Style { align: Align::Start, gap: (14.0, 0.0), ..flow() });
            let tile = square_box(scene, row, 36.0, white(0.05), RADIUS_TILE);
            plant_icon(scene, tile, Icon { shape, size: 16.0, spin: false }, white(0.7));
            let lines = stack(scene, row, 2.0);
            let name = words(title, super::sans(14.0, 500), white(1.0), LineHeight::Times(20.0 / 14.0));
            text(scene, lines, name, flow());
            text(scene, lines, words(body, super::sans(12.5, 400), white(0.55), super::LEADING_SNUG), flow());
        }
        let side = scene.add(first, Content::Group);
        scene.set_style(side, flex(1.0, 320.0, 12.0));
        text(scene, side, eyebrow("mods.page.off.worksWith", white(0.55)), flow());
        let grid = scene.add(side, Content::Group);
        let columns = Columns::Count(2);
        scene.set_style(grid, Style { display: Display::Grid, columns, gap: (8.0, 8.0), ..flow() });
        let second = panel(scene, node, (32.0, 20.0), (33.0, 25.0), Align::Center);
        let warning = scene.add(second, Content::Group);
        let (min, basis) = ((Dim::Px(0.0), Dim::Auto), Dim::Px(420.0));
        scene.set_style(warning, Style { align: Align::Start, gap: (16.0, 0.0), grow: 999.0, basis, min, ..flow() });
        let tile = square_box(scene, warning, 36.0, white(0.05), RADIUS_TILE);
        plant_icon(scene, tile, Icon { shape: ALERT_TRIANGLE, size: 16.0, spin: false }, white(0.7));
        let lines = stack(scene, warning, 5.0);
        let risk =
            words("mods.page.off.riskTitle", super::display(15.0, 600), white(1.0), LineHeight::Times(20.0 / 15.0));
        text(scene, lines, risk, flow());
        let risk_text = Words {
            measure: Some(RISK_MEASURE),
            ..words(MOD_RISK_WARNING, super::sans(13.0, 400), white(0.8), LineHeight::Times(1.5))
        };
        text(scene, lines, risk_text, Style { max: (Dim::Px(RISK_MEASURE * risk_ch), Dim::Auto), ..flow() });
        let button = scene.add(second, Content::Box(button_look(false)));
        let size = (Dim::Px(220.0), Dim::Px(46.0));
        scene.set_style(button, Style { size, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() });
        scene.set_input(button, pressable(Focus::Stop, false));
        scene.set_states(button, button_states());
        let button_text = scene.add(button, plain_text());
        scene.set_style(button_text, flow());
        scene.set_input(button_text, Input { hit: Hit::None, ..Input::default() });
        let (tiles, kept) = (Vec::new(), Vec::new());
        let mut opt_in = ModsOptIn { node: face, texts, side, grid, tiles, games: kept, button, button_text };
        opt_in.relabel(scene, body_ch, risk_ch);
        opt_in.set(cx, games, false);
        opt_in
    }

    // Updates the game tiles, redrawing every line first when asked to relabel.
    pub fn set(&mut self, cx: &mut Cx, games: Vec<OptInGame>, relabel: bool) {
        if relabel {
            let (body_ch, risk_ch) = measures(cx);
            if let Some(scene) = cx.scene() {
                self.relabel(scene, body_ch, risk_ch);
            }
        }
        let icons = &cx.stores.customization.game_icons;
        let wanted: Vec<Option<Source>> = games.iter().map(|row| icon_src_for(row.id, icons)).collect();
        if let Some(scene) = cx.scene() {
            self.set_tiles(scene, games, wanted);
        }
    }

    // Lifts the button on hover, swaps a failed custom icon for the stock one and reports a press.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<OptInOut> {
        match event {
            Event::Hover { node, on } if *node == self.button => {
                let lift = if *on { -1.0 } else { 0.0 };
                let motion = if reduced() { Motion::Instant } else { Motion::Spring(SPRING_START) };
                if let Some(scene) = cx.scene() {
                    scene.animate(self.button, &[(Property::OffsetY, lift)], motion);
                }
                None
            }
            Event::Image { node, ok: false } => {
                let tile = self.tiles.iter_mut().find(|tile| tile.icon == *node)?;
                let fallback = icon_fallback(tile.id).filter(|stock| Some(stock) != tile.source.as_ref());
                if let (Some(stock), Some(scene)) = (fallback, cx.scene()) {
                    scene.set_content(tile.icon, opt_in_icon_content(Some(&stock)));
                    tile.source = Some(stock);
                }
                Some(OptInOut::Took)
            }
            _ => activated(cx, self.button, event).then_some(OptInOut::TurnOn),
        }
    }

    // Removes the whole panel from the scene.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Replants the tiles when the games change, else only swaps icons that changed.
    fn set_tiles(&mut self, scene: &mut Scene, games: Vec<OptInGame>, wanted: Vec<Option<Source>>) {
        if games == self.games {
            for (tile, source) in self.tiles.iter_mut().zip(wanted) {
                if source != tile.source {
                    tile.source = source;
                    scene.set_content(tile.icon, opt_in_icon_content(tile.source.as_ref()));
                }
            }
            return;
        }
        for tile in self.tiles.drain(..) {
            scene.remove(tile.node);
        }
        let display = if games.is_empty() { Display::None } else { Display::Flex };
        scene.set_style(self.side, Style { display, ..flex(1.0, 320.0, 12.0) });
        for (row, source) in games.iter().zip(wanted) {
            self.tiles.push(plant_tile(scene, self.grid, row, source));
        }
        self.games = games;
    }

    // Redraws every line and the button's label and spoken risk in the current language.
    fn relabel(&self, scene: &mut Scene, body_ch: f32, risk_ch: f32) {
        for (node, words) in &self.texts {
            let ch = if words.measure == Some(RISK_MEASURE) { risk_ch } else { body_ch };
            scene.set_content(*node, Content::Text(look_of(*words, ch)));
        }
        let turn_on = t("mods.page.off.turnOn");
        let mut text = label(&turn_on, super::sans(15.0, 600), BUTTON_INK);
        text.tracking_em = -0.005;
        scene.set_content(self.button_text, Content::Text(text));
        let description = Some(t(MOD_RISK_WARNING));
        scene.set_access(self.button, Access { description, ..Access::new(Role::Button, &turn_on) });
    }
}

// ------------ Game Picker Grid ------------
// The row of game tiles at the top of the Mods tab. Click one to switch to that game, with a small status line
// under each. Its tile border style is also reused by the first run setup.

const MAX_PER_ROW: usize = 6;
const GAP: f32 = 8.0;
const PRESS: f32 = 0.97;
const ICON: f32 = 38.0;
const ON_FILL: Color = white(0.07);
const RESTING_ICON: f32 = 0.8;
const TONE_ON: Color = Color { a: 0.8, ..super::EMERALD_300 };
const TONE_OFF: Color = white(0.55);

// ------------ Tile Border ------------
// The picked tile has an accent hairline and leaves its fill to the caller; the others have a faint hairline and
// fill that brighten on hover. Each is the resting look and the hover look.

// Returns a tile's resting and hover looks, with an accent hairline when it is picked.
pub fn tile_border(active: bool) -> (BoxLook, BoxLook) {
    if active {
        let on = plate(CLEAR, Some((Color { a: 0.55, ..ACCENT_B }, false)), RADIUS_UI);
        return (on.clone(), on);
    }
    let rest = plate(white(0.03), Some((white(0.08), false)), RADIUS_UI);
    (rest, plate(white(0.06), Some((white(0.2), false)), RADIUS_UI))
}

// Returns a tile's resting and hover looks, filling the picked one.
fn tile_looks(active: bool) -> (BoxLook, BoxLook) {
    let (mut rest, mut hover) = tile_border(active);
    if active {
        (rest.fill, hover.fill) = (Fill::Solid(ON_FILL), Fill::Solid(ON_FILL));
    }
    (rest, hover)
}

// Returns how many columns spread the tiles most evenly, at most six.
fn columns_for(count: usize) -> u16 {
    let rows = count.div_ceil(MAX_PER_ROW).max(1);
    count.div_ceil(rows).clamp(1, MAX_PER_ROW) as u16
}

// ------------ Props ------------
// The games to show (every game when none are given) and the status line under each, green when it is on.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PickerTone {
    On,
    #[default]
    Off,
}

impl PickerTone {
    // Returns the status line colour, green when on and soft white when off.
    fn color(self) -> Color {
        match self {
            PickerTone::On => TONE_ON,
            PickerTone::Off => TONE_OFF,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Subtitle {
    pub text: String,
    pub tone: PickerTone,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct GamePickerProps {
    pub ids: Option<Vec<GameId>>,
    pub subtitle_for: HashMap<GameId, Subtitle>,
}

impl GamePickerProps {
    // Returns the games to show, every game when none were given.
    fn games(&self) -> Vec<GameId> {
        self.ids.clone().unwrap_or_else(|| GameId::BASE.to_vec())
    }
}

// Returns the game's short name, or its full name when it has none.
fn short_name(id: GameId) -> &'static str {
    let shown = game(id);
    if shown.short.is_empty() {
        shown.name
    } else {
        shown.short
    }
}

// ------------ A Tile ------------
// One game: its icon, dimmed unless picked and swapped for the stock one when it fails to load, its short name and
// its status line, inside a Hint that shows the full name on hover and on keyboard focus.

#[derive(Clone, Debug, PartialEq)]
struct Drawn {
    on: bool,
    subtitle: Subtitle,
}

struct Tile {
    id: GameId,
    hint: Hint,
    node: NodeId,
    icon: NodeId,
    pictured: Option<Source>,
    failed: Option<Source>,
    name: NodeId,
    status: NodeId,
    drawn: Option<Drawn>,
}

// Returns the rounded icon image, or a plain box when there is no picture.
fn icon_content(source: Option<Source>) -> Content {
    match source {
        Some(source) => Content::Image(ImageLook { radius: Corners::all(RADIUS_UI), ..ImageLook::of(source) }),
        None => Content::Box(plate(white(0.06), None, RADIUS_UI)),
    }
}

// Returns the fixed square size of a tile icon.
fn icon_style() -> Style {
    Style { size: (Dim::Px(ICON), Dim::Px(ICON)), shrink: 0.0, ..flow() }
}

impl Tile {
    // Plants a game tile with its icon, name and status line inside a full name tooltip.
    fn plant(cx: &mut Cx, parent: NodeId, id: GameId, source: Option<Source>) -> Option<Tile> {
        let tip = HintProps { tip: Some(game(id).name.to_string()), ..HintProps::default() };
        let mut hint = Hint::plant(cx, parent, tip);
        let scene = cx.scene()?;
        scene.set_style(hint.node, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let node = scene.add(hint.node, Content::Box(tile_looks(false).0));
        let style = Style {
            direction: Direction::Row,
            align: Align::Center,
            gap: (10.0, 0.0),
            padding: Edges::all(11.0),
            grow: 1.0,
            min: (Dim::Px(0.0), Dim::Auto),
            ..flow()
        };
        scene.set_style(node, style);
        scene.set_input(node, pressable(Focus::Stop, false));
        hint.focus_with(node);
        let icon = scene.add(node, icon_content(source.clone()));
        scene.set_style(icon, icon_style());
        let words = scene.add(node, Content::Group);
        scene.set_style(words, Style { direction: Direction::Column, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        let name = scene.add(words, plain_text());
        let status = scene.add(words, plain_text());
        for line in [name, status] {
            scene.set_style(line, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
        }
        Some(Tile { id, hint, node, icon, pictured: source, failed: None, name, status, drawn: None })
    }

    // Swaps the tile icon, using the stock icon when the wanted one failed to load.
    fn picture(&mut self, scene: &mut Scene, wanted: Option<Source>) {
        let wanted = match wanted {
            Some(source) if Some(&source) == self.failed.as_ref() => icon_fallback(self.id),
            other => other,
        };
        if wanted == self.pictured {
            return;
        }
        match (&self.pictured, &wanted) {
            (Some(_), Some(source)) => scene.set_content(self.icon, icon_content(Some(source.clone()))),
            _ => {
                scene.remove(self.icon);
                self.icon = scene.insert(self.node, 0, icon_content(wanted.clone()));
                scene.set_style(self.icon, icon_style());
                let on = self.drawn.as_ref().is_none_or(|drawn| drawn.on);
                scene.set(self.icon, Property::Opacity, if on { 1.0 } else { RESTING_ICON });
            }
        }
        self.pictured = wanted;
    }

    // Draws the tile as picked or not with its status line, skipping when nothing changed.
    fn shade(&mut self, scene: &mut Scene, on: bool, subtitle: Subtitle) {
        let drawn = Drawn { on, subtitle };
        if self.drawn.as_ref() == Some(&drawn) {
            return;
        }
        let first = self.drawn.is_none();
        let (rest, hover) = tile_looks(on);
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_states(self.node, lit(&rest, hover, Some(PRESS)));
        let access = Access { checked: Some(on), ..Access::new(Role::Button, game(self.id).name) };
        scene.set_access(self.node, access);
        let opacity = if on { 1.0 } else { RESTING_ICON };
        if first {
            scene.set(self.icon, Property::Opacity, opacity);
        } else {
            scene.animate(self.icon, &[(Property::Opacity, opacity)], assets::css(HOVER_MS));
        }
        let mut name = label(short_name(self.id), super::sans(13.0, 500), if on { white(1.0) } else { white(0.75) });
        name.trim = Trim::Ellipsis;
        let mut status = label(&drawn.subtitle.text, super::sans(11.0, 400), drawn.subtitle.tone.color());
        (status.trim, status.line_height) = (Trim::Ellipsis, LineHeight::Times(1.4));
        scene.set_content(self.name, Content::Text(name));
        scene.set_content(self.status, Content::Text(status));
        self.drawn = Some(drawn);
    }
}

// ------------ The Grid ------------
// Equal columns, at most six to a row, spread so the rows are as even as they can be.
// It reads the active game and custom icons on every set, so its owner calls set when those stores change.

pub struct GamePickerGrid {
    pub node: NodeId,
    tiles: Vec<Tile>,
    props: GamePickerProps,
}

impl GamePickerGrid {
    // Plants the grid and its tiles.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: GamePickerProps) -> GamePickerGrid {
        let Some(scene) = cx.scene() else {
            return GamePickerGrid { node: parent, tiles: Vec::new(), props };
        };
        let node = scene.add(parent, Content::Group);
        scene.set_input(node, Input::default());
        let mut grid = GamePickerGrid { node, tiles: Vec::new(), props: GamePickerProps::default() };
        grid.dress(cx, props);
        grid
    }

    // Updates the grid with new props and rereads the active game and icons.
    pub fn set(&mut self, cx: &mut Cx, props: GamePickerProps) {
        self.dress(cx, props);
    }

    // Switches the active game when another tile is picked and returns it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<GameId> {
        for tile in &mut self.tiles {
            if tile.hint.event(cx, event) {
                return None;
            }
        }
        if let Event::Image { node, ok: false } = event {
            let tile = self.tiles.iter_mut().find(|tile| tile.icon == *node)?;
            tile.failed = tile.pictured.clone();
            let wanted = tile.pictured.clone();
            let scene = cx.scene()?;
            tile.picture(scene, wanted);
            return None;
        }
        let id = self.tiles.iter().find(|tile| activated(cx, tile.node, event)).map(|tile| tile.id)?;
        if id == cx.stores.ui.active_game {
            return None;
        }
        store::set_active_game(cx, id);
        self.shade(cx);
        Some(id)
    }

    // Removes the grid with every tile's tooltip.
    pub fn remove(self, cx: &mut Cx) {
        for tile in self.tiles {
            tile.hint.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Rebuilds the tiles when the games change, then redraws them.
    fn dress(&mut self, cx: &mut Cx, props: GamePickerProps) {
        let games = props.games();
        if games != self.props.games() || self.tiles.is_empty() {
            for tile in self.tiles.drain(..) {
                tile.hint.remove(cx);
            }
            let style = Style {
                display: Display::Grid,
                columns: Columns::Count(columns_for(games.len())),
                gap: (GAP, GAP),
                margin: Edges { bottom: Dim::Px(16.0), ..Edges::all(Dim::Px(0.0)) },
                ..flow()
            };
            if let Some(scene) = cx.scene() {
                scene.set_style(self.node, style);
            }
            for id in &games {
                let source = icon_src_for(*id, &cx.stores.customization.game_icons);
                if let Some(tile) = Tile::plant(cx, self.node, *id, source) {
                    self.tiles.push(tile);
                }
            }
        }
        self.props = props;
        self.shade(cx);
    }

    // Redraws every tile's icon, picked state and status line.
    fn shade(&mut self, cx: &mut Cx) {
        let active = cx.stores.ui.active_game;
        let wanted: Vec<Option<Source>> =
            self.tiles.iter().map(|tile| icon_src_for(tile.id, &cx.stores.customization.game_icons)).collect();
        let Some(scene) = cx.scene() else {
            return;
        };
        for (tile, source) in self.tiles.iter_mut().zip(wanted) {
            tile.picture(scene, source);
            let subtitle = self.props.subtitle_for.get(&tile.id).cloned().unwrap_or_default();
            tile.shade(scene, tile.id == active, subtitle);
        }
    }
}

// ------------ Mod Progress Row ------------
// A thin progress bar with a message that shows while a mod is being downloaded or installed for this game.

// ------------ Shown Progress ------------
// Only the progress of the game on screen shows, clamped to 0..100 and rounded for its label.

// Returns the message and percent to show, only for this game, kept between 0 and 100.
pub fn shown_progress<'a>(progress: Option<&'a ModProgress>, game: &str) -> Option<(&'a str, f32)> {
    let progress = progress.filter(|progress| progress.game_id == game)?;
    let percent = if progress.percentage.is_nan() { 0.0 } else { progress.percentage.clamp(0.0, 100.0) };
    Some((progress.message.as_str(), percent as f32))
}

// ------------ The Row ------------
// A faint box (hairline white/8 over white/4) with the message and its percent above a small bar. Nothing takes room
// while no mod of this game is installing; a new install starts a fresh bar.

struct Shown {
    message: NodeId,
    percent: NodeId,
    bar: ProgressBar,
}

pub struct ModProgressRow {
    pub node: NodeId,
    shown: Option<Shown>,
}

impl ModProgressRow {
    // Returns the store changes the row redraws on.
    pub fn reads() -> Changed {
        Changed::MODS
    }

    // Plants the row hidden and shows it at once when this game has an install running.
    pub fn plant(cx: &mut Cx<'_>, parent: NodeId, game: &str) -> ModProgressRow {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Box(plate(white(0.04), Some((white(0.08), false)), RADIUS_UI)));
                scene.set_style(node, hidden());
                node
            }
            None => parent,
        };
        let mut row = ModProgressRow { node, shown: None };
        row.update(cx, game);
        row
    }

    // Shows or updates the progress for this game, hiding the row when no install is running.
    pub fn update(&mut self, cx: &mut Cx<'_>, game: &str) {
        let progress = shown_progress(cx.stores.mods.progress.as_ref(), game).map(|(text, at)| (text.to_string(), at));
        match (progress, self.shown.take()) {
            (Some((message, percent)), kept) => {
                let shown = match kept {
                    Some(shown) => shown,
                    None => self.show(cx, &message, percent),
                };
                self.shown = Some(self.dress(cx, shown, message, percent));
            }
            (None, Some(shown)) => {
                shown.bar.remove(cx);
                if let Some(scene) = cx.scene() {
                    scene.remove(shown.message);
                    scene.remove(shown.percent);
                    scene.set_style(self.node, hidden());
                }
            }
            (None, None) => {}
        }
    }

    // Passes an event to the progress bar, telling whether it took it.
    pub fn event(&mut self, cx: &mut Cx<'_>, event: &Event) -> bool {
        self.shown.as_mut().is_some_and(|shown| shown.bar.event(cx, event))
    }

    // Removes the number box from the scene.
    pub fn remove(self, cx: &mut Cx<'_>) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Opens the row and plants its message, percent and a fresh bar.
    fn show(&self, cx: &mut Cx<'_>, message: &str, percent: f32) -> Shown {
        let (text, number) = match cx.scene() {
            Some(scene) => {
                scene.set_style(self.node, card());
                let line = scene.add(self.node, Content::Group);
                let margin = Edges { bottom: Dim::Px(8.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(line, Style { align: Align::Center, justify: Align::Between, margin, ..flow() });
                let text = scene.add(line, plain_text());
                let number = scene.add(line, plain_text());
                scene.set_style(text, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
                let margin = Edges { left: Dim::Px(12.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(number, Style { margin, shrink: 0.0, ..flow() });
                (text, number)
            }
            None => (self.node, self.node),
        };
        let props =
            ProgressProps { value: percent, size: BarSize::Sm, aria: Some(message.to_string()), compact: false };
        let bar = ProgressBar::plant(cx, self.node, props);
        Shown { message: text, percent: number, bar }
    }

    // Writes the message and rounded percent and moves the bar.
    fn dress(&self, cx: &mut Cx<'_>, mut shown: Shown, message: String, percent: f32) -> Shown {
        if let Some(scene) = cx.scene() {
            let mut text = label(&message, super::sans(12.5, 400), white(0.6));
            text.trim = Trim::Ellipsis;
            scene.set_content(shown.message, Content::Text(text));
            let mut number = label(&format!("{}%", percent.round()), super::sans(12.5, 400), white(0.6));
            number.tabular = true;
            scene.set_content(shown.percent, Content::Text(number));
        }
        let props = ProgressProps { value: percent, size: BarSize::Sm, aria: Some(message), compact: false };
        shown.bar.set(cx, props);
        shown
    }
}

// Returns the row's box style with its padding and bottom margin.
fn card() -> Style {
    let margin = Edges { bottom: Dim::Px(16.0), ..Edges::all(Dim::Px(0.0)) };
    let padding = Edges { top: 13.0, right: 17.0, bottom: 13.0, left: 17.0 };
    Style { direction: Direction::Column, margin, padding, ..flow() }
}

// Returns the row's style while it takes no room.
fn hidden() -> Style {
    Style { display: Display::None, ..card() }
}

// ------------ Mods Library ------------
// The Library view inside Mods: the mod list and the profiles list for one game, turning mods on and off,
// updates, rescans and dropped files, and the profiles themselves.

// ------------ Library View ------------
// The Library view inside Mods. Ties together the mod list and the profiles list for one game, and handles turning
// mods on and off, uninstalling, checking for updates, rescanning the mods folder and dropping in mod files.

// ------------ Work In Flight ------------
// What the Library is doing for a game, kept outside the view so it outlives a redraw.
// A Library planted again starts idle, and a reply to a call made before that changes nothing.

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Work {
    pub busy: bool,
    pub rescanning: bool,
    pub updating: Option<String>,
    pub updating_all: bool,
    pub toggling: HashSet<String>,
    pub created: Option<String>,
    pub planted: u64,
}

#[derive(Default)]
struct Works(HashMap<GameId, Work>);

// Returns the Library's work in flight for a game, idle when there is none.
pub fn work(cx: &mut Cx<'_>, id: GameId) -> Work {
    cx.ui.slot::<Works>().0.get(&id).cloned().unwrap_or_default()
}

// Changes the game's work in flight and marks the mods bit.
pub fn edit_work(cx: &mut Cx<'_>, id: GameId, change: impl FnOnce(&mut Work)) {
    change(cx.ui.slot::<Works>().0.entry(id).or_default());
    cx.stores.changed.insert(Changed::MODS);
}

// Returns the stamp of the Library planting the game's work belongs to.
pub fn planted(cx: &mut Cx<'_>, id: GameId) -> u64 {
    work(cx, id).planted
}

// Changes the game's work only when it still belongs to the same planting.
pub fn edit_work_from(cx: &mut Cx<'_>, id: GameId, planted: u64, change: impl FnOnce(&mut Work)) {
    let work = cx.ui.slot::<Works>().0.entry(id).or_default();
    if work.planted == planted {
        change(work);
        cx.stores.changed.insert(Changed::MODS);
    }
}

// Resets the game's work to idle under a new planting stamp.
fn restart_work(cx: &mut Cx<'_>, id: GameId) {
    let work = cx.ui.slot::<Works>().0.entry(id).or_default();
    *work = Work { planted: work.planted.wrapping_add(1), ..Work::default() };
}

// Reads the game's mods and profiles again when the game is still the one shown.
pub fn refresh_all(cx: &mut Cx<'_>, id: GameId) {
    store::refresh_if_current(cx, id.as_str());
    store::refresh_profiles_if_current(cx, id.as_str());
}

// Adds a notification and marks the notifications bit.
fn push(cx: &mut Cx<'_>, kind: NotifType, title: String, text: String) {
    cx.stores.notifications.push(Notice::new(kind, title, text), now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// Shows a short toast and marks the notifications bit.
fn toast(cx: &mut Cx<'_>, kind: NotifType, title: String, text: String) {
    cx.stores.notifications.toast(Notice::new(kind, title, text), now_ms());
    cx.stores.changed.insert(Changed::NOTIFICATIONS);
}

// Warns that another mod is still installing.
fn still_installing(cx: &mut Cx<'_>) {
    push(cx, NotifType::Warning, t("mods.hub.stillInstallingTitle"), t("mods.hub.stillInstallingText"));
}

// Returns the game's name as a text argument.
fn game_name(id: GameId) -> Arg {
    Arg::Text(game(id).name.to_string())
}

// Builds the count argument for translated text.
fn count(n: usize) -> [(&'static str, Arg); 1] {
    [("count", Arg::Number(n as f64))]
}

// ------------ Rescan Summary ------------
// What a rescan found, worded as one list: new mods, mods gone, mods switched on or off outside Peebify, and mods
// renamed in their folder.

// Returns what a rescan changed as one line, or nothing when nothing changed.
pub fn rescan_summary(before: &[ModEntry], after: &[ModEntry]) -> Option<String> {
    let previous: HashMap<&str, &ModEntry> = before.iter().map(|m| (m.mod_id.as_str(), m)).collect();
    let current: HashSet<&str> = after.iter().map(|m| m.mod_id.as_str()).collect();
    let by_folder: HashMap<&str, &ModEntry> = before.iter().map(|m| (m.folder_name.as_str(), m)).collect();
    let added = after.iter().filter(|m| !previous.contains_key(m.mod_id.as_str())).count();
    let removed = before.iter().filter(|m| !current.contains(m.mod_id.as_str())).count();
    let switched =
        after.iter().filter(|m| previous.get(m.mod_id.as_str()).is_some_and(|prev| prev.enabled != m.enabled)).count();
    let renamed =
        after.iter().filter(|m| by_folder.get(m.folder_name.as_str()).is_some_and(|prev| prev.name != m.name)).count();
    let found = [
        (added, "mods.hub.rescan.newMods"),
        (removed, "mods.hub.rescan.goneMods"),
        (switched, "mods.hub.rescan.switched"),
        (renamed, "mods.hub.rescan.renamed"),
    ];
    let mut bits: Vec<String> = found.iter().filter(|(n, _)| *n > 0).map(|(n, key)| tv(key, &count(*n))).collect();
    let last = bits.pop()?;
    if bits.is_empty() {
        return Some(last);
    }
    let rest = bits.join(&t("mods.hub.rescan.listSeparator"));
    Some(tv("mods.hub.rescan.listLast", &[("rest", Arg::Text(rest)), ("last", Arg::Text(last))]))
}

// Tells whether a path ends in zip, 7z or rar, ignoring case.
pub fn is_archive(path: &str) -> bool {
    let lower = path.to_lowercase();
    [".zip", ".7z", ".rar"].iter().any(|ext| lower.ends_with(ext))
}

// Returns the updates for mods still installed, or none when they are for another game.
pub fn updates_for(updates: &[ModUpdate], shown: bool, mods: &[ModEntry]) -> Vec<ModUpdate> {
    let listed = |update: &&ModUpdate| mods.iter().any(|m| m.mod_id == update.mod_id);
    if !shown {
        return Vec::new();
    }
    updates.iter().filter(listed).cloned().collect()
}

// ------------ Calls ------------
// Importing, rescanning, checking and installing updates, switching mods, moving them in and out of a profile, and
// uninstalling. Only one install runs per game; a second asks to wait.

// Returns the imported mods' names, saying how many extra variants of an archive were left off.
fn imported_text(installed: &[String]) -> String {
    let names: Vec<&str> = installed.iter().map(|folder| folder.strip_prefix("DISABLED ").unwrap_or(folder)).collect();
    let off = installed.iter().filter(|folder| folder.starts_with("DISABLED ")).count();
    match off {
        0 => names.join(", "),
        off => format!("{} {}", names.join(", "), tv("mods.hub.variantsOff", &count(off))),
    }
}

// Imports mod archives, picked or dropped, refusing while another install runs, and reports the result.
fn run_import(cx: &mut Cx<'_>, id: GameId, paths: Option<Vec<String>>) {
    let key = format!("{}:import", id.as_str());
    let updating = work(cx, id).updating.is_some();
    let installs = &mut cx.stores.mods;
    if updating || active_install_for(&installs.installing, id.as_str()).is_some() || !installs.begin_install(&key) {
        return still_installing(cx);
    }
    edit_work(cx, id, |work| work.busy = true);
    let planted = planted(cx, id);
    import_mod_archive(cx, id, paths, move |cx, _, result| {
        cx.stores.mods.end_install(&key);
        edit_work_from(cx, id, planted, |work| work.busy = false);
        match result {
            Some(Imported::Cancelled) => {}
            Some(Imported::Done { installed, failed }) => {
                let kind = if failed.is_empty() { NotifType::Success } else { NotifType::Warning };
                let title = if installed.is_empty() {
                    t("mods.hub.nothingInstalled")
                } else {
                    tv("mods.hub.importedTitle", &count(installed.len()))
                };
                let text = if failed.is_empty() { imported_text(&installed) } else { failed.join("; ") };
                push(cx, kind, title, text);
            }
            None => refresh_all(cx, id),
        }
    });
}

// Reads the mods and profiles again and reports what changed once both are in.
fn rescan(cx: &mut Cx<'_>, id: GameId) {
    edit_work(cx, id, |work| work.rescanning = true);
    let before = cx.stores.mods.mods.clone();
    let scan = Rc::new(RescanSummary { planted: planted(cx, id), left: Cell::new(2), before });
    let profiles = Rc::clone(&scan);
    store::prepare_profiles(cx, id, move |cx, _, prepared| {
        store::commit_profiles(cx, prepared);
        rescanned(cx, id, &profiles);
    });
    store::prepare(cx, id, move |cx, _, prepared| {
        store::commit(cx, prepared);
        rescanned(cx, id, &scan);
    });
}

struct RescanSummary {
    planted: u64,
    left: Cell<u8>,
    before: Vec<ModEntry>,
}

// Counts down the rescan's replies and, after the last, tells what changed or that nothing did.
fn rescanned(cx: &mut Cx<'_>, id: GameId, scan: &RescanSummary) {
    scan.left.set(scan.left.get().saturating_sub(1));
    if scan.left.get() > 0 {
        return;
    }
    edit_work_from(cx, id, scan.planted, |work| work.rescanning = false);
    match rescan_summary(&scan.before, &cx.stores.mods.mods) {
        Some(changes) => {
            let text = tv("mods.hub.rescan.updatedText", &[("changes", Arg::Text(changes))]);
            push(cx, NotifType::Success, t("mods.hub.rescan.updatedTitle"), text);
        }
        None => {
            let text = tv("mods.hub.rescan.nothingText", &[("game", game_name(id))]);
            toast(cx, NotifType::Info, t("mods.hub.rescan.nothingTitle"), text);
        }
    }
}

// Checks GameBanana for mod updates and says what it found.
fn check_updates(cx: &mut Cx<'_>, id: GameId) {
    store::check_updates(cx, id.as_str(), true, move |cx, _, found| match found {
        None => push(cx, NotifType::Warning, t("mods.hub.checkFailedTitle"), t("mods.hub.checkFailedText")),
        Some(found) if !found.is_empty() => {
            let names: Vec<String> = found.iter().map(|u| u.name.clone()).collect();
            push(cx, NotifType::Success, tv("mods.hub.updatesAvailable", &count(found.len())), names.join(", "));
        }
        Some(_) => {
            let text = tv("mods.hub.allCurrentText", &[("game", game_name(id))]);
            toast(cx, NotifType::Success, t("mods.hub.allCurrentTitle"), text);
        }
    });
}

// Takes the game's update install slot, warning and giving nothing when another install runs.
fn take_update_lock(cx: &mut Cx<'_>, id: GameId) -> Option<String> {
    let key = format!("{}:update", id.as_str());
    let installs = &mut cx.stores.mods;
    if active_install_for(&installs.installing, id.as_str()).is_some() || !installs.begin_install(&key) {
        still_installing(cx);
        return None;
    }
    cx.stores.changed.insert(Changed::MODS);
    Some(key)
}

// Updates one GameBanana mod to its newest file and says when it is done.
fn update_one(cx: &mut Cx<'_>, id: GameId, entry: ModEntry) {
    if work(cx, id).updating.is_some() {
        return;
    }
    let Some(key) = take_update_lock(cx, id) else {
        return;
    };
    let mod_id = entry.mod_id.clone();
    edit_work(cx, id, |work| work.updating = Some(mod_id.clone()));
    let planted = planted(cx, id);
    update_game_banana_mod(cx, id, &mod_id, None, move |cx, _, folder| {
        cx.stores.mods.end_install(&key);
        edit_work_from(cx, id, planted, |work| work.updating = None);
        store::set_progress(cx, None);
        if folder.is_none() {
            return refresh_all(cx, id);
        }
        store::edit(cx, |store| store.drop_update(&entry.mod_id));
        let text = tv("mods.hub.updatedNewest", &[("name", Arg::Text(entry.name.clone()))]);
        push(cx, NotifType::Success, t("mods.toast.updatedTitle"), text);
    });
}

// Starts updating every listed mod in turn, unless an update is already running.
fn update_all(cx: &mut Cx<'_>, id: GameId, queue: Vec<String>) {
    let now = work(cx, id);
    if now.updating_all || now.updating.is_some() {
        return;
    }
    let Some(key) = take_update_lock(cx, id) else {
        return;
    };
    edit_work(cx, id, |work| work.updating_all = true);
    let run = UpdateRun { id, key, planted: planted(cx, id) };
    update_next(cx, run, queue.into(), (0, 0));
}

struct UpdateRun {
    id: GameId,
    key: String,
    planted: u64,
}

// Updates the next mod in the queue, and after the last says how many were updated.
fn update_next(cx: &mut Cx<'_>, run: UpdateRun, mut queue: VecDeque<String>, (tried, done): (usize, usize)) {
    let (id, planted) = (run.id, run.planted);
    let Some(mod_id) = queue.pop_front() else {
        cx.stores.mods.end_install(&run.key);
        edit_work_from(cx, id, planted, |work| (work.updating, work.updating_all) = (None, false));
        store::set_progress(cx, None);
        let (kind, title, text) = if done > 0 {
            let text = tv("mods.hub.updatedAllText", &[("game", game_name(id))]);
            (NotifType::Success, tv("mods.hub.updatedAllTitle", &count(done)), text)
        } else {
            (NotifType::Warning, t("mods.hub.nothingUpdated"), t("mods.hub.updatedAllFailed"))
        };
        push(cx, kind, title, text);
        if done < tried {
            refresh_all(cx, id);
        }
        return;
    };
    let listed = mod_id.clone();
    edit_work_from(cx, id, planted, |work| work.updating = Some(listed));
    let asked = mod_id.clone();
    update_game_banana_mod(cx, id, &asked, None, move |cx, _, folder| {
        let done = done + usize::from(folder.is_some());
        if folder.is_some() {
            store::edit(cx, |store| store.drop_update(&mod_id));
        }
        update_next(cx, run, queue, (tried + 1, done));
    });
}

// Switches a mod on or off at once on screen, ignoring a mod already being switched.
fn toggle_enabled(cx: &mut Cx<'_>, id: GameId, entry: &ModEntry, on: bool, busy_from: Option<u64>) {
    let free = move |cx: &mut Cx<'_>| {
        if let Some(stamp) = busy_from {
            edit_work_from(cx, id, stamp, |work| work.busy = false);
        }
    };
    if work(cx, id).toggling.contains(&entry.mod_id) {
        return free(cx);
    }
    let mod_id = entry.mod_id.clone();
    edit_work(cx, id, |work| {
        work.toggling.insert(mod_id.clone());
    });
    let planted = planted(cx, id);
    store::edit(cx, |store| store.patch_mod_local(&mod_id, Some(on), None));
    set_mod_enabled(cx, id, &entry.folder_name, on, move |cx, _, folder| {
        if let Some(folder) = folder.as_deref() {
            store::edit(cx, |store| store.patch_mod_local(&mod_id, Some(on), Some(folder)));
        }
        edit_work_from(cx, id, planted, |work| {
            work.toggling.remove(&mod_id);
        });
        free(cx);
        if folder.is_none() {
            store::refresh_if_current(cx, id.as_str());
        }
    });
}

// Puts a mod in or out of a profile, switching it too when that profile is active.
fn set_membership(cx: &mut Cx<'_>, id: GameId, profile: Option<(String, String)>, entry: ModEntry, inside: bool) {
    let Some((profile_id, active_id)) = profile else {
        return;
    };
    edit_work(cx, id, |work| work.busy = true);
    let planted = planted(cx, id);
    let moved = vec![entry.mod_id.clone()];
    let (add, remove) = if inside { (moved, Vec::new()) } else { (Vec::new(), moved) };
    let shown = profile_id.clone();
    store::set_profile_members(cx, id, &profile_id, add, remove, move |cx, _, ok| {
        let now = cx.stores.mods.mods.iter().find(|m| m.mod_id == entry.mod_id).cloned().unwrap_or(entry);
        if ok && shown == active_id && now.enabled != inside {
            return toggle_enabled(cx, id, &now, inside, Some(planted));
        }
        edit_work_from(cx, id, planted, |work| work.busy = false);
    });
}

// Puts back the files a mod had before its last update and says so.
fn roll_back(cx: &mut Cx<'_>, id: GameId, entry: ModEntry) {
    edit_work(cx, id, |work| work.busy = true);
    let planted = planted(cx, id);
    roll_back_mod(cx, id, &entry.folder_name, move |cx, _, done| {
        edit_work_from(cx, id, planted, |work| work.busy = false);
        if done {
            let text = tv("mods.hub.rolledBackText", &[("name", Arg::Text(entry.name.clone()))]);
            push(cx, NotifType::Success, t("mods.hub.rolledBackTitle"), text);
        }
    });
}

// Asks before uninstalling a mod, then deletes it and reads the lists again when that fails.
fn uninstall(cx: &mut Cx<'_>, id: GameId, entry: ModEntry) {
    let title = tv("mods.hub.uninstallTitle", &[("name", Arg::Text(entry.name.clone()))]);
    let on_confirm = Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| {
        edit_work(cx, id, |work| work.busy = true);
        let planted = planted(cx, id);
        delete_mod(cx, id, &entry.folder_name, Some(&entry.mod_id), move |cx, _, deleted| {
            edit_work_from(cx, id, planted, |work| work.busy = false);
            if !deleted {
                refresh_all(cx, id);
            }
        });
    });
    let confirm = Confirm {
        title,
        message: t("mods.hub.uninstallMessage"),
        confirm_label: Some(t("common.uninstall")),
        cancel_label: None,
        danger: true,
        on_confirm,
    };
    store::open_confirm(cx.stores, confirm);
}

// ------------ Toolbar ------------
// Import, Open folder and Refresh always; Check for updates while some mod is from GameBanana, and Update all while
// more than one update waits.

struct Toolbar {
    node: NodeId,
    import: ActionButton,
    folder: ActionButton,
    refresh: ActionButton,
    check: Option<ActionButton>,
    update_all: Option<ActionButton>,
}

// Returns a toolbar button's 15 px icon.
fn spin_icon(shape: &'static [&'static str], spin: bool) -> Option<Icon> {
    Some(Icon { shape, size: 15.0, spin })
}

// Returns a plain toolbar button's props.
fn plain(label: String, shape: &'static [&'static str], spin: bool, disabled: bool) -> ButtonProps {
    ButtonProps { label, icon: spin_icon(shape, spin), disabled, ..ButtonProps::default() }
}

// Plants, updates or removes an optional toolbar button at its place in the bar.
fn keep(cx: &mut Cx, slot: &mut Option<ActionButton>, parent: NodeId, at: usize, props: Option<ButtonProps>) {
    match (props, slot.as_mut()) {
        (Some(props), Some(button)) => button.set(cx, props),
        (Some(props), None) => {
            let button = ActionButton::plant(cx, parent, props);
            if let Some(scene) = cx.scene() {
                scene.reorder(button.node, at);
            }
            *slot = Some(button);
        }
        (None, _) => {
            if let Some(button) = slot.take() {
                button.remove(cx);
            }
        }
    }
}

// ------------ Dropping Files ------------
// While files are held over the window the Library is outlined in the accent and a glass label in the middle of the
// window says to drop them.

struct DropLabel {
    layer: LayerId,
}

impl DropLabel {
    // Opens the glass Drop to import label in the middle of the window.
    fn open(cx: &mut Cx) -> Option<DropLabel> {
        let look = menu_surface();
        let scene = cx.scene()?;
        let (layer, group) = layer::open_layer(scene, Z_BANNER, Dismiss::default());
        scene.set_style(group, Style { align: Align::Center, justify: Align::Center, ..filled() });
        scene.set_input(group, inert());
        let card = scene.add(group, Content::Glass(look));
        scene.set_style(card, Style { padding: pad(33.0, 21.0), ..flow() });
        let text = label(&t("mods.hub.dropToImport"), super::sans(15.0, 500), white(1.0));
        let text = scene.add(card, Content::Text(text));
        scene.set_style(text, flow());
        Some(DropLabel { layer })
    }

    // Closes the drop label's layer.
    fn close(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            layer::close_layer(scene, self.layer);
        }
    }
}

// Adds the accent ring drawn around the Library while files are held over it.
fn drop_outline(scene: &mut Scene, parent: NodeId) -> NodeId {
    let ring = Border { width: 2.0, ..hairline(Color { a: 0.6, ..ACCENT_B }) };
    let radius = Corners::all(RADIUS_UI + 2.0);
    let look = BoxLook { fill: Fill::None, border: Some(ring), radius, shadows: Vec::new() };
    let node = scene.add(parent, Content::Box(look));
    scene.set_style(node, Style { inset: Edges::all(Dim::Px(-2.0)), ..filled() });
    scene.set_input(node, inert());
    node
}

// ------------ The Library ------------
// The toolbar above two columns: the profiles box and the lists.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubOut {
    Took,
    Browse,
    OpenGameBanana { mod_id: i64, name: String, thumbnail_url: Option<String> },
}

pub struct ModsHub {
    pub node: NodeId,
    id: GameId,
    toolbar: Toolbar,
    profiles: ModsHubProfiles,
    list: ModsHubList,
    selected: Option<String>,
    ring: Option<NodeId>,
    drop: Option<DropLabel>,
}

impl ModsHub {
    // Returns the store changes the Library redraws for.
    pub fn reads() -> Changed {
        Changed::MODS | Changed::PROFILES | Changed::LANGUAGE
    }

    // Plants the Library for a game with its toolbar, profiles and lists, and lets files be dropped on it.
    pub fn plant(cx: &mut Cx, parent: NodeId, id: GameId, gamebanana: bool) -> ModsHub {
        restart_work(cx, id);
        let (node, bar, grid) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, Style { direction: Direction::Column, ..flow() });
                let bar = scene.add(node, Content::Group);
                let margin = Edges { bottom: Dim::Px(16.0), ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(bar, Style { wrap: true, align: Align::Center, gap: (8.0, 8.0), margin, ..flow() });
                let grid = scene.add(node, Content::Group);
                scene.set_style(grid, Style { gap: (16.0, 16.0), ..flow() });
                (node, bar, grid)
            }
            None => (parent, parent, parent),
        };
        let import = ActionButton::plant(cx, bar, plain(t("mods.hub.importMod"), UPLOAD, false, false));
        let folder = ActionButton::plant(cx, bar, plain(t("common.openFolder"), FOLDER_OPEN, false, true));
        let refresh = ActionButton::plant(cx, bar, plain(t("common.refresh"), REFRESH_CW, false, true));
        let toolbar = Toolbar { node: bar, import, folder, refresh, check: None, update_all: None };
        let profiles = ModsHubProfiles::plant(cx, grid, id);
        let list = ModsHubList::plant(cx, grid, id, gamebanana);
        input::accept_files(cx.ui, cx.window, true);
        store::refresh_profiles(cx, id.as_str());
        let mut hub = ModsHub { node, id, toolbar, profiles, list, selected: None, ring: None, drop: None };
        hub.update(cx);
        hub
    }

    // Redraws the toolbar, profiles and lists from the mods and profiles stores.
    pub fn update(&mut self, cx: &mut Cx) {
        let id = self.id;
        if let Some(created) = cx.ui.slot::<Works>().0.get_mut(&id).and_then(|work| work.created.take()) {
            self.selected = Some(created);
        }
        if cx.stores.mods.installed_game.take().is_some_and(|game| game == id.as_str()) {
            store::refresh_profiles_if_current(cx, id.as_str());
        }
        let now = work(cx, id);
        let store = &cx.stores.mods;
        let loaded = store.status.is_some() && store.loaded_game.as_deref() == Some(id.as_str());
        let tools = loaded && store.status.as_ref().is_some_and(|s| s.toolchain_installed);
        let can_apply = tools && store.status.as_ref().is_some_and(|s| s.game_enabled);
        let downloading = active_install_for(&store.installing, id.as_str());
        let updates = updates_for(&store.updates, store.updates_game.as_deref() == Some(id.as_str()), &store.mods);
        let has_gamebanana = store.mods.iter().any(|m| m.source.kind == ModSourceKind::Gamebanana);
        let checking = store.checking_updates;
        let profiles = &cx.stores.profiles;
        let applying = profiles.applying.is_some();
        let profile = selected_profile(&profiles.profiles, self.selected.as_deref(), &profiles.active_id).cloned();
        let profile_is_active = profile.as_ref().is_some_and(|p| p.id == profiles.active_id);
        let busy = now.busy;
        let bar = self.toolbar.node;
        let import_off = busy || downloading.is_some() || now.updating.is_some();
        self.toolbar.import.set(cx, plain(t("mods.hub.importMod"), UPLOAD, false, import_off));
        self.toolbar.folder.set(cx, plain(t("common.openFolder"), FOLDER_OPEN, false, !tools));
        self.toolbar.refresh.set(cx, plain(t("common.refresh"), REFRESH_CW, now.rescanning, now.rescanning || !loaded));
        let check = has_gamebanana.then(|| {
            let text = if checking { t("common.checking") } else { t("common.checkForUpdates") };
            plain(text, ARROW_UP_CIRCLE, checking, checking || !loaded || busy)
        });
        keep(cx, &mut self.toolbar.check, bar, 3, check);
        let ready = updates.iter().filter(|update| !update.removed).count();
        let all = (ready > 1).then(|| {
            let text = if now.updating_all { t("common.updating") } else { tv("mods.hub.updateAll", &count(ready)) };
            let disabled = now.updating_all || now.updating.is_some() || downloading.is_some() || busy;
            ButtonProps { label: text, variant: Variant::Accent, disabled, ..ButtonProps::default() }
        });
        let at = 3 + usize::from(self.toolbar.check.is_some());
        keep(cx, &mut self.toolbar.update_all, bar, at, all);
        let selected = profile.as_ref().map(|p| p.id.clone());
        self.profiles.update(cx, ProfilesProps { can_apply, selected, disabled: busy || !loaded });
        let list = ListProps {
            loaded,
            profile,
            profile_is_active,
            busy: busy || applying,
            toggling: now.toggling,
            downloading,
            updates: updates.into_iter().map(|u| (u.mod_id.clone(), u)).collect(),
            updating: now.updating,
        };
        self.list.update(cx, list);
    }

    // Routes dropped files, toolbar presses, profile picks and list choices to their calls.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<HubOut> {
        let id = self.id;
        if let Event::Files { over, paths, .. } = event {
            self.files(cx, *over, paths);
            return Some(HubOut::Took);
        }
        if let Some(out) = self.toolbar_event(cx, event) {
            return Some(out);
        }
        if shared(event) {
            let profiles = self.profiles.event(cx, event).is_some();
            let lists = self.list.event(cx, event).is_some();
            return (profiles || lists).then_some(HubOut::Took);
        }
        match self.profiles.event(cx, event) {
            Some(ProfilesOut::Select(picked)) => {
                self.selected = Some(picked);
                self.update(cx);
                return Some(HubOut::Took);
            }
            Some(ProfilesOut::Took) => return Some(HubOut::Took),
            None => {}
        }
        let out = self.list.event(cx, event)?;
        let profile = {
            let profiles = &cx.stores.profiles;
            let shown = selected_profile(&profiles.profiles, self.selected.as_deref(), &profiles.active_id);
            shown.map(|p| (p.id.clone(), profiles.active_id.clone()))
        };
        match out {
            ListOut::Took => {}
            ListOut::Toggle { entry, on } if profile.as_ref().is_some_and(|(shown, active)| shown == active) => {
                set_membership(cx, id, profile, entry, on)
            }
            ListOut::Toggle { entry, on } => toggle_enabled(cx, id, &entry, on, None),
            ListOut::Add(entry) => set_membership(cx, id, profile, entry, true),
            ListOut::Remove(entry) => set_membership(cx, id, profile, entry, false),
            ListOut::Uninstall(entry) => uninstall(cx, id, entry),
            ListOut::RollBack(entry) => roll_back(cx, id, entry),
            ListOut::Update(entry) => update_one(cx, id, entry),
            ListOut::Retry => store::refresh(cx, id.as_str()),
            ListOut::Browse => return Some(HubOut::Browse),
            ListOut::OpenGameBanana(entry) => {
                let Some(mod_id) = entry.source.gb_mod_id else {
                    return Some(HubOut::Took);
                };
                let (name, thumbnail_url) = (entry.name, entry.thumbnail_url);
                return Some(HubOut::OpenGameBanana { mod_id: mod_id as i64, name, thumbnail_url });
            }
        }
        Some(HubOut::Took)
    }

    // Removes the Library, closing the drop label and no longer accepting dropped files.
    pub fn remove(mut self, cx: &mut Cx) {
        input::accept_files(cx.ui, cx.window, false);
        if let Some(drop) = self.drop.take() {
            drop.close(cx);
        }
        self.profiles.remove(cx);
        self.list.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Runs the toolbar button that was pressed, giving nothing when none was.
    fn toolbar_event(&mut self, cx: &mut Cx, event: &Event) -> Option<HubOut> {
        let id = self.id;
        if self.toolbar.import.event(cx, event).is_some() {
            run_import(cx, id, None);
        } else if self.toolbar.folder.event(cx, event).is_some() {
            open_mods_folder(cx, id);
        } else if self.toolbar.refresh.event(cx, event).is_some() {
            rescan(cx, id);
        } else if self.toolbar.check.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            check_updates(cx, id);
        } else if self.toolbar.update_all.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            let store = &cx.stores.mods;
            let shown = store.updates_game.as_deref() == Some(id.as_str());
            let listed = updates_for(&store.updates, shown, &store.mods);
            let queue = listed.into_iter().filter(|u| !u.removed).map(|u| u.mod_id).collect();
            update_all(cx, id, queue);
        } else {
            return None;
        }
        Some(HubOut::Took)
    }

    // Outlines the Library while files are held over it and imports the archives and folders dropped.
    fn files(&mut self, cx: &mut Cx, over: bool, paths: &[PathBuf]) {
        self.dragging(cx, over);
        if over || paths.is_empty() {
            return;
        }
        let importable = |path: &&PathBuf| path.is_dir() || is_archive(&path.to_string_lossy());
        let archives: Vec<String> =
            paths.iter().filter(importable).map(|path| path.to_string_lossy().into_owned()).collect();
        if archives.is_empty() {
            push(cx, NotifType::Warning, t("mods.hub.notModFileTitle"), t("mods.hub.notModFileText"));
            return;
        }
        run_import(cx, self.id, Some(archives));
    }

    // Shows or hides the drop outline and label.
    fn dragging(&mut self, cx: &mut Cx, on: bool) {
        match (on, self.ring) {
            (true, None) => {
                self.ring = cx.scene().map(|scene| drop_outline(scene, self.node));
                self.drop = DropLabel::open(cx);
            }
            (false, Some(ring)) => {
                if let Some(scene) = cx.scene() {
                    scene.remove(ring);
                }
                self.ring = None;
                if let Some(drop) = self.drop.take() {
                    drop.close(cx);
                }
            }
            _ => {}
        }
    }
}

// ------------ Mod Profiles ------------
// The profiles list in the Mods Library. Create, rename, duplicate, delete and pick a profile, and apply one so only
// its mods are switched on in the game.

const NAME_LIMIT: usize = 60;
const SELECTION: Color = Color { r: 0, g: 120, b: 215, a: 1.0 };

// ------------ Applying ------------
// What the notice says after a profile is applied: what changed, a note when mods are not loaded for this game yet,
// and the failures when some mods could not be switched.

// Builds the notice kind, title and text shown after a profile is applied, listing any failures.
fn apply_notice(result: &ApplyProfileResult, can_apply: bool, name: &str) -> (NotifType, String, String) {
    let count = |n: usize| [("count", Arg::Number(n as f64))];
    let mut parts = Vec::new();
    if !result.enabled.is_empty() {
        parts.push(tv("mods.profiles.partOn", &count(result.enabled.len())));
    }
    if !result.disabled.is_empty() {
        parts.push(tv("mods.profiles.partOff", &count(result.disabled.len())));
    }
    if !result.missing.is_empty() {
        parts.push(tv("mods.profiles.partMissing", &count(result.missing.len())));
    }
    let joined = parts.join(", ");
    let note = t("mods.profiles.offNote");
    let summary = match (can_apply, parts.is_empty()) {
        (true, true) => t("mods.profiles.nothingNeeded"),
        (true, false) => joined,
        (false, true) => note,
        (false, false) => {
            tv("mods.profiles.summaryWithNote", &[("summary", Arg::Text(joined)), ("note", Arg::Text(note))])
        }
    };
    let named = [("name", Arg::Text(name.to_string()))];
    let changed = result.enabled.len() + result.disabled.len() > 0;
    let title = tv(if changed { "mods.profiles.switchedTo" } else { "mods.profiles.alreadyApplied" }, &named);
    if result.failed.is_empty() {
        return (NotifType::Success, title, summary);
    }
    let failed: Vec<String> = result.failed.iter().map(|f| format!("{}: {}", f.folder_name, f.error)).collect();
    (NotifType::Warning, title, failed.join("; "))
}

// Applies the profile to the game, then refreshes its mods and pushes the result notice.
fn apply(cx: &mut Cx<'_>, id: GameId, profile: &ModProfile, can_apply: bool) {
    let name = profile.name.clone();
    apply_profile(cx, id, &profile.id, move |cx, _, result| {
        refresh_if_current(cx, id.as_str());
        let Some(result) = result else {
            return;
        };
        let (kind, title, text) = apply_notice(&result, can_apply, &name);
        cx.stores.notifications.push(Notice::new(kind, title, text), now_ms());
        cx.stores.changed.insert(Changed::NOTIFICATIONS);
    });
}

// Opens the danger confirm that deletes the profile once the user agrees.
fn confirm_delete(cx: &mut Cx<'_>, id: GameId, profile: &ModProfile) {
    let profile_id = profile.id.clone();
    let confirm = Confirm {
        title: tv("mods.profiles.deleteTitle", &[("name", Arg::Text(profile.name.clone()))]),
        message: t("mods.profiles.deleteMessage"),
        confirm_label: Some(t("mods.profiles.deleteConfirm")),
        cancel_label: None,
        danger: true,
        on_confirm: Rc::new(move |cx: &mut Cx<'_>, _: &mut Screens| remove_profile(cx, id, &profile_id)),
    };
    store::open_confirm(cx.stores, confirm);
}

// ------------ Profile Rows ------------
// A row per profile: its name, a check on the active one and its count of installed mods, each with a tooltip. One
// click picks it, a second one renames it.

#[derive(Clone, Debug, PartialEq)]
struct ProfileRowProps {
    name: String,
    count: usize,
    active: bool,
    selected: bool,
}

const ROW_INK: Ink = Ink { rest: white(0.7), hover: white(1.0) };

// Returns the white check icon shown on the active profile.
fn check_mark() -> Content {
    let stroke = Some((2.5, white(1.0)));
    let shape = Shape::Icon(CHECK);
    Content::Path(PathLook { shape, view: (24.0, 24.0), stroke, fill: None, round: true, fixed_stroke: false })
}

// Returns a profile row's layout, collapsed while that row is being renamed.
fn profile_row_style(hidden: bool) -> Style {
    let display = if hidden { Display::None } else { Display::Flex };
    Style { display, align: Align::Center, gap: (8.0, 0.0), padding: pad(10.0, 8.0), ..flow() }
}

struct ProfileRow {
    node: NodeId,
    key: String,
    name: NodeId,
    active: Option<Hint>,
    count: Hint,
    number: NodeId,
    props: Option<ProfileRowProps>,
    hovered: bool,
    hidden: bool,
}

impl ProfileRow {
    // Plants a profile row with its name and installed count, then dresses it.
    fn plant(cx: &mut Cx, parent: NodeId, key: &str, props: ProfileRowProps) -> ProfileRow {
        let (node, name) = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, plain_box());
                let name = scene.add(node, plain_text());
                let grow = Style { grow: 1.0, basis: Dim::Px(0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() };
                scene.set_style(name, grow);
                (node, name)
            }
            None => (parent, parent),
        };
        let count = Hint::plant(cx, node, HintProps::default());
        let number = match cx.scene() {
            Some(scene) => {
                scene.set_style(count.node, Style { shrink: 0.0, ..flow() });
                let number = scene.add(count.node, plain_text());
                scene.set_style(number, flow());
                number
            }
            None => node,
        };
        let key = key.to_string();
        let mut row =
            ProfileRow { node, key, name, active: None, count, number, props: None, hovered: false, hidden: false };
        row.set(cx, props);
        row
    }

    // Updates the row's tooltips, active check and look, doing nothing when the props are unchanged.
    fn set(&mut self, cx: &mut Cx, props: ProfileRowProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        let tip = tv("mods.profiles.installedCount", &[("count", Arg::Number(props.count as f64))]);
        self.count.set(cx, HintProps { tip: Some(tip), placement: Placement::Bottom, wrap: None });
        match (props.active, self.active.is_some()) {
            (true, false) => {
                let tip = Some(t("mods.profiles.active"));
                let hint = Hint::plant(cx, self.node, HintProps { tip, placement: Placement::Bottom, wrap: None });
                if let Some(scene) = cx.scene() {
                    scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
                    let mark = scene.add(hint.node, check_mark());
                    scene.set_style(mark, Style { size: (Dim::Px(13.0), Dim::Px(13.0)), ..flow() });
                    scene.set_access(mark, Access::new(Role::Image, &t("mods.profiles.active")));
                    scene.reorder(hint.node, 1);
                }
                self.active = Some(hint);
            }
            (false, true) => {
                if let Some(hint) = self.active.take() {
                    hint.remove(cx);
                }
            }
            _ => {}
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, &props);
        }
        self.props = Some(props);
    }

    // Draws the row's fill, hover state, spoken label and installed count.
    fn dress(&self, scene: &mut Scene, props: &ProfileRowProps) {
        let fill = if props.selected { white(0.1) } else { white(0.0) };
        let hover = if props.selected { white(0.1) } else { white(0.06) };
        let rest = plate(fill, None, RADIUS_KEY);
        let style = profile_row_style(self.hidden);
        let suffix = tv("mods.profiles.installedSuffix", &[("count", Arg::Number(props.count as f64))]);
        let access = Access {
            checked: Some(props.selected),
            ..Access::new(Role::Button, &format!("{}, {} {suffix}", props.name, props.count))
        };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_style(self.node, style);
        scene.set_input(self.node, pressable(Focus::Stop, false));
        scene.set_states(self.node, lit(&rest, plate(hover, None, RADIUS_KEY), None));
        scene.set_access(self.node, access);
        let mut number = label(&props.count.to_string(), super::sans(11.0, 400), white(0.35));
        number.tabular = true;
        scene.set_content(self.number, Content::Text(number));
        self.shade(scene, props);
    }

    // Redraws the row's name in its picked or hovered brightness.
    fn shade(&self, scene: &mut Scene, props: &ProfileRowProps) {
        let ink = if props.selected { Ink::fixed(white(1.0)) } else { ROW_INK };
        let mut name = label(&props.name, super::sans(12.5, 500), ink.drawn(self.hovered));
        name.trim = Trim::Ellipsis;
        scene.set_content(self.name, Content::Text(name));
        ink_to(scene, self.name, ink, self.hovered);
    }

    // Hides or shows the row, restyling it only when that changes.
    fn hidden(&mut self, scene: &mut Scene, hidden: bool) {
        if std::mem::replace(&mut self.hidden, hidden) != hidden {
            scene.set_style(self.node, profile_row_style(hidden));
        }
    }

    // Returns the click count when a click lands on the row or one of its hints.
    fn clicked(&self, event: &Event) -> Option<u8> {
        let mine = |node: NodeId| {
            node == self.node || node == self.count.node || self.active.as_ref().is_some_and(|hint| hint.node == node)
        };
        match event {
            Event::Click { node, count, .. } if mine(*node) => Some(*count),
            _ => None,
        }
    }

    // Passes the event to the row's hints, tracks hover and returns the click count of a press.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<u8> {
        self.count.event(cx, event);
        if let Some(hint) = self.active.as_mut() {
            hint.event(cx, event);
        }
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let (Some(props), Some(scene)) = (self.props.clone(), cx.scene()) {
                    self.shade(scene, &props);
                }
            }
            return None;
        }
        self.clicked(event).or_else(|| activated(cx, self.node, event).then_some(1))
    }

    // Removes the row and its tooltips from the scene.
    fn remove(self, cx: &mut Cx) {
        if let Some(hint) = self.active {
            hint.remove(cx);
        }
        self.count.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Name Field ------------
// The inline field a new or renamed profile is typed into: Enter or leaving it saves, Escape gives up.

struct Editor {
    mode: EditMode,
    frame: NodeId,
    field: NodeId,
    focused: bool,
}

// Plants the focused name field with the draft selected, for a new or renamed profile.
fn plant_editor(scene: &mut Scene, parent: NodeId, mode: EditMode, draft: &str) -> Editor {
    let ring = Some((Color { a: 0.5, ..ACCENT_B }, false));
    let frame = scene.add(parent, Content::Box(plate(white(0.06), ring, RADIUS_KEY)));
    scene.set_style(frame, Style { padding: pad(11.0, 8.0), ..flow() });
    scene.set_input(frame, Input { hit: Hit::Box, ..Input::default() });
    let placeholder = if mode == EditMode::New { t("mods.profiles.namePlaceholder") } else { String::new() };
    let look = FieldLook {
        text: label("", super::sans(12.5, 400), white(1.0)),
        placeholder,
        placeholder_color: white(0.3),
        caret: white(1.0),
        selection: SELECTION,
        mask: false,
        max_len: Some(NAME_LIMIT),
        digits: false,
        hidden: false,
    };
    let field = scene.add(frame, Content::Field(look));
    scene.set_input(field, field::INPUT);
    scene.set_style(field, Style { grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    scene.set_access(field, Access::new(Role::TextInput, &t("mods.profiles.namePlaceholder")));
    field::set_value(scene, field, draft);
    focus::focus(scene, Some(field), false);
    field::select_all(scene, field);
    Editor { mode, frame, field, focused: false }
}

// ------------ The Profiles Box ------------
// A header with the new-profile button, the rows (a pulse while they load), the field when typing a name, a note on
// mods the picked profile lists that are gone, and Apply with Rename, Duplicate and Delete.

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct ProfilesProps {
    pub can_apply: bool,
    pub selected: Option<String>,
    pub disabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ProfilesOut {
    Took,
    Select(String),
}

struct Missing {
    node: NodeId,
    text: NodeId,
}

pub(super) struct ModsHubProfiles {
    pub group: GroupBox,
    id: GameId,
    add: SquareButton,
    list: NodeId,
    loading: Option<NodeId>,
    rows: Vec<ProfileRow>,
    none: Option<NodeId>,
    missing: Option<Missing>,
    apply: ActionButton,
    rename: SquareButton,
    duplicate: SquareButton,
    delete: SquareButton,
    editor: Option<Editor>,
    order: Vec<NodeId>,
    props: ProfilesProps,
}

// Builds the props of a profiles square button whose tooltip repeats its label.
fn square(label: String, icon: &'static [&'static str], disabled: bool, danger: bool) -> SquareProps {
    SquareProps { tip: Some(label.clone()), label, icon, size: 14.0, disabled, danger, expanded: None }
}

impl ModsHubProfiles {
    // Plants the profiles box with its header, list, Apply and edit buttons, all disabled until data comes.
    pub fn plant(cx: &mut Cx, parent: NodeId, id: GameId) -> ModsHubProfiles {
        let group = GroupBox::plant(cx, parent, BoxProps::default());
        let (header, list, footer, tools) = match cx.scene() {
            Some(scene) => {
                let (column, middle) = (Direction::Column, Align::Center);
                let size = (Dim::Px(240.0), Dim::Auto);
                let boxed = Style { direction: column, padding: Edges::all(1.0), ..flow() };
                scene.set_style(group.node, Style { size, shrink: 0.0, align_self: Some(Align::Start), ..boxed });
                let header = scene.add(group.node, Content::Group);
                let heading = Style { align: middle, justify: Align::Between, padding: pad(16.0, 12.0), ..flow() };
                scene.set_style(header, heading);
                let title = scene.add(header, Content::Group);
                scene.set_style(title, Style { align: middle, gap: (8.0, 0.0), ..flow() });
                plant_icon(scene, title, Icon { shape: LAYERS, size: 14.0, spin: false }, white(0.55));
                let text = label(&t("mods.profiles.title"), super::sans(12.5, 500), white(0.55));
                let text = scene.add(title, Content::Text(text));
                scene.set_style(text, flow());
                let list = scene.add(group.node, Content::Group);
                let listing = Style { direction: column, gap: (0.0, 2.0), padding: Edges::all(5.0), ..flow() };
                scene.set_style(list, listing);
                let footer = scene.add(group.node, Content::Group);
                let footing = Style { wrap: true, align: middle, gap: (6.0, 6.0), padding: pad(12.0, 12.0), ..flow() };
                scene.set_style(footer, footing);
                (header, list, footer, footer)
            }
            None => (parent, parent, parent, parent),
        };
        let add = SquareButton::plant(cx, header, square(t("mods.profiles.newProfile"), PLUS, true, false));
        let apply_props = ButtonProps {
            label: t("common.apply"),
            variant: Variant::Accent,
            icon: Some(Icon { shape: PLAY, size: 14.0, spin: false }),
            disabled: true,
            ..ButtonProps::default()
        };
        let apply = ActionButton::plant(cx, footer, apply_props);
        let tools = match cx.scene() {
            Some(scene) => {
                let tools = scene.add(tools, Content::Group);
                let margin = Edges { left: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
                scene.set_style(tools, Style { gap: (6.0, 0.0), margin, ..flow() });
                tools
            }
            None => tools,
        };
        let rename = SquareButton::plant(cx, tools, square(t("common.rename"), PENCIL, true, false));
        let duplicate = SquareButton::plant(cx, tools, square(t("common.duplicate"), COPY, true, false));
        let delete = SquareButton::plant(cx, tools, square(t("common.delete"), TRASH_2, true, true));
        ModsHubProfiles {
            group,
            id,
            add,
            list,
            loading: None,
            rows: Vec::new(),
            none: None,
            missing: None,
            apply,
            rename,
            duplicate,
            delete,
            editor: None,
            order: Vec::new(),
            props: ProfilesProps::default(),
        }
    }

    // Redraws the box from the profiles store, locking the buttons while a profile applies or the box is off.
    pub fn update(&mut self, cx: &mut Cx, props: ProfilesProps) {
        self.props = props;
        let store = &cx.stores.profiles;
        let loaded = store.loaded_game.as_deref() == Some(self.id.as_str());
        let profiles = store.profiles.clone();
        let active = store.active_id.clone();
        let applying = store.applying.is_some();
        let locked = self.props.disabled || applying;
        let selected = self.selected(cx);
        let editing = self.editor.as_ref().map(|editor| editor.mode);
        self.add.set(cx, square(t("mods.profiles.newProfile"), PLUS, locked || editing.is_some(), false));
        self.fill_rows(cx, loaded, &profiles, &active, selected.as_ref());
        let missing = selected.as_ref().map_or(0.0, |p| p.mod_count - p.resolved_count).max(0.0) as usize;
        self.show_missing(cx, missing);
        let apply_label = if applying { t("mods.profiles.applying") } else { t("common.apply") };
        let apply_props = ButtonProps {
            label: apply_label,
            variant: Variant::Accent,
            icon: Some(Icon { shape: PLAY, size: 14.0, spin: false }),
            disabled: locked || selected.is_none(),
            ..ButtonProps::default()
        };
        self.apply.set(cx, apply_props);
        let none_picked = locked || selected.is_none();
        self.rename.set(cx, square(t("common.rename"), PENCIL, none_picked || editing.is_some(), false));
        self.duplicate.set(cx, square(t("common.duplicate"), COPY, none_picked, false));
        let delete_label = if profiles.len() > 1 { t("common.delete") } else { t("mods.profiles.needOne") };
        self.delete.set(cx, square(delete_label, TRASH_2, none_picked || profiles.len() <= 1, true));
        let none = loaded && profiles.is_empty() && editing != Some(EditMode::New);
        self.show_none(cx, none);
    }

    // Returns the picked profile from the store, or none when nothing is picked.
    fn selected(&self, cx: &mut Cx) -> Option<ModProfile> {
        let wanted = self.props.selected.as_deref()?;
        cx.stores.profiles.profiles.iter().find(|p| p.id == wanted).cloned()
    }

    // Keeps one row per loaded profile, pulses while loading and places the name field beside its row.
    fn fill_rows(
        &mut self,
        cx: &mut Cx,
        loaded: bool,
        profiles: &[ModProfile],
        active: &str,
        selected: Option<&ModProfile>,
    ) {
        match (loaded, self.loading) {
            (false, None) => {
                if let Some(scene) = cx.scene() {
                    let node = scene.insert(self.list, 0, Content::Box(plate(white(0.04), None, RADIUS_KEY)));
                    scene.set_style(node, Style { size: (Dim::Auto, Dim::Px(34.0)), ..flow() });
                    pulse(scene, node);
                    self.loading = Some(node);
                }
            }
            (true, Some(node)) => {
                if let Some(scene) = cx.scene() {
                    scene.remove(node);
                }
                self.loading = None;
            }
            _ => {}
        }
        let wanted: &[ModProfile] = if loaded { profiles } else { &[] };
        let mut old = std::mem::take(&mut self.rows);
        let mut kept = Vec::with_capacity(wanted.len());
        for profile in wanted {
            let props = ProfileRowProps {
                name: profile.name.clone(),
                count: profile.resolved_count.max(0.0) as usize,
                active: profile.id == active,
                selected: selected.is_some_and(|s| s.id == profile.id),
            };
            match old.iter().position(|row| row.key == profile.id) {
                Some(at) => {
                    let mut row = old.remove(at);
                    row.set(cx, props);
                    kept.push(row);
                }
                None => kept.push(ProfileRow::plant(cx, self.list, &profile.id, props)),
            }
        }
        for row in old {
            row.remove(cx);
        }
        self.rows = kept;
        let renaming = self.editor.as_ref().filter(|editor| editor.mode == EditMode::Rename).is_some();
        let Some(scene) = cx.scene() else {
            return;
        };
        let mut order: Vec<NodeId> = self.loading.into_iter().collect();
        for row in self.rows.iter_mut() {
            let editing = renaming && selected.is_some_and(|s| s.id == row.key);
            row.hidden(scene, editing);
            order.push(row.node);
            if let (true, Some(editor)) = (editing, self.editor.as_ref()) {
                order.push(editor.frame);
            }
        }
        if let Some(editor) = self.editor.as_ref().filter(|editor| editor.mode == EditMode::New) {
            order.push(editor.frame);
        }
        if order != self.order {
            for (at, node) in order.iter().enumerate() {
                scene.reorder(*node, at);
            }
            self.order = order;
        }
    }

    // Shows or hides the note counting mods the picked profile lists that are no longer installed.
    fn show_missing(&mut self, cx: &mut Cx, missing: usize) {
        let Some(scene) = cx.scene() else {
            return;
        };
        match (missing > 0, self.missing.as_ref()) {
            (true, None) => {
                let node = scene.insert(self.group.node, 2, Content::Group);
                let line = Style { align: Align::Center, gap: (6.0, 0.0), padding: pad(16.0, 12.0), ..flow() };
                scene.set_style(node, line);
                plant_icon(scene, node, Icon { shape: X, size: 12.0, spin: false }, white(0.45));
                let text = scene.add(node, plain_text());
                scene.set_style(text, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
                self.missing = Some(Missing { node, text });
            }
            (false, Some(note)) => {
                scene.remove(note.node);
                self.missing = None;
            }
            _ => {}
        }
        if let Some(note) = self.missing.as_ref() {
            let text = tv("mods.profiles.missing", &[("count", Arg::Number(missing as f64))]);
            let mut look = label(&text, super::sans(12.0, 400), white(0.45));
            look.wrap = Some(100_000.0);
            scene.set_content(note.text, Content::Text(look));
        }
    }

    // Shows the no-profiles line at the end of the list, or removes it.
    fn show_none(&mut self, cx: &mut Cx, shown: bool) {
        let Some(scene) = cx.scene() else {
            return;
        };
        match (shown, self.none) {
            (true, None) => {
                let text = label(&t("mods.profiles.none"), super::sans(12.0, 400), white(0.4));
                let node = scene.add(self.list, Content::Text(text));
                scene.set_style(node, Style { padding: pad(10.0, 8.0), ..flow() });
                self.none = Some(node);
            }
            (false, Some(node)) => {
                scene.remove(node);
                self.none = None;
            }
            (true, Some(node)) => scene.reorder(node, usize::MAX),
            (false, None) => {}
        }
    }

    // Handles the name field, row picks and the box's buttons; a double click on a row renames it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ProfilesOut> {
        let edited = self.editor_event(cx, event);
        if edited.is_some() && !shared(event) {
            return edited;
        }
        let locked = self.props.disabled || cx.stores.profiles.applying.is_some();
        let mut picked = None;
        for row in self.rows.iter_mut() {
            if let Some(count) = row.event(cx, event) {
                picked = Some((row.key.clone(), count));
            }
        }
        if let Some((key, count)) = picked {
            if count >= 2 && !locked {
                let name = cx.stores.profiles.profiles.iter().find(|p| p.id == key).map(|p| p.name.clone());
                self.props.selected = Some(key.clone());
                self.edit(cx, EditMode::Rename, &name.unwrap_or_default());
            }
            return Some(ProfilesOut::Select(key));
        }
        let selected = self.selected(cx);
        if self.add.event(cx, event).is_some() {
            self.edit(cx, EditMode::New, "");
            return Some(ProfilesOut::Took);
        }
        if self.apply.event(cx, event).is_some() {
            if let Some(profile) = selected.as_ref().filter(|_| !locked) {
                apply(cx, self.id, profile, self.props.can_apply);
            }
            return Some(ProfilesOut::Took);
        }
        if self.rename.event(cx, event).is_some() {
            if let Some(profile) = selected.as_ref() {
                self.edit(cx, EditMode::Rename, &profile.name);
            }
            return Some(ProfilesOut::Took);
        }
        if self.duplicate.event(cx, event).is_some() {
            if let Some(profile) = selected.as_ref() {
                duplicate_profile(cx, self.id, &profile.id);
            }
            return Some(ProfilesOut::Took);
        }
        if self.delete.event(cx, event).is_some() {
            if let Some(profile) = selected.as_ref() {
                confirm_delete(cx, self.id, profile);
            }
            return Some(ProfilesOut::Took);
        }
        edited
    }

    // Removes the rows, the buttons and the whole box from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        for row in std::mem::take(&mut self.rows) {
            row.remove(cx);
        }
        self.add.remove(cx);
        self.rename.remove(cx);
        self.duplicate.remove(cx);
        self.delete.remove(cx);
        self.group.remove(cx);
    }

    // Opens a fresh name field in the given mode, closing any open one first.
    fn edit(&mut self, cx: &mut Cx, mode: EditMode, draft: &str) {
        self.close_editor(cx);
        if let Some(scene) = cx.scene() {
            self.editor = Some(plant_editor(scene, self.list, mode, draft));
        }
        let props = self.props.clone();
        self.update(cx, props);
    }

    // Removes the name field if one is open.
    fn close_editor(&mut self, cx: &mut Cx) {
        if let (Some(editor), Some(scene)) = (self.editor.take(), cx.scene()) {
            scene.remove(editor.frame);
        }
    }

    // Saves the name on Enter or when focus leaves, and gives up on Escape unless text is being composed.
    fn editor_event(&mut self, cx: &mut Cx, event: &Event) -> Option<ProfilesOut> {
        let editor = self.editor.as_mut()?;
        let field = editor.field;
        match event {
            Event::Submit { node } if *node == field => self.commit(cx),
            Event::Key(key) if key.vk == VK_ESCAPE && key.down => {
                let scene = cx.scene()?;
                if focus::focused(scene) != Some(field) || field::composing(scene, field) {
                    return None;
                }
                self.close_editor(cx);
                let props = self.props.clone();
                self.update(cx, props);
            }
            Event::Focus { node, .. } if *node == Some(field) => {
                editor.focused = true;
                return None;
            }
            Event::Focus { .. } if editor.focused => self.commit(cx),
            Event::Click { node, .. } if *node == editor.frame => {
                if let Some(scene) = cx.scene() {
                    focus::focus(scene, Some(field), false);
                }
            }
            _ => return None,
        }
        Some(ProfilesOut::Took)
    }

    // Closes the field and creates or renames the profile from the typed name, remembering a new one.
    fn commit(&mut self, cx: &mut Cx) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let draft = cx.scene().map(|scene| field::value(scene, editor.field)).unwrap_or_default();
        let mode = editor.mode;
        let selected = self.selected(cx);
        self.close_editor(cx);
        let id = self.id;
        let planted = planted(cx, id);
        match commit_of(Some(mode), &draft, selected.as_ref()) {
            Commit::Nothing => {}
            Commit::Create(name) => create_profile(cx, id, &name, move |cx, _, created| {
                if let Some(created) = created {
                    edit_work_from(cx, id, planted, |work| work.created = Some(created.id));
                }
            }),
            Commit::Rename { profile_id, name } => rename_profile(cx, id, &profile_id, &name),
        }
        let props = self.props.clone();
        self.update(cx, props);
    }
}

// ------------ Mod Lists ------------
// The Library's two mod lists with search and sorting, the row parts both lists and the drawer share, and
// dragging a mod from one list to the other.

// ------------ Mods Library Lists ------------
// The mod lists inside the Library: the mods in the chosen profile and every mod installed. Has search and sorting,
// and mods can be dragged between the two.

// ------------ Sorting ------------
// By name, newest first (mods with no install time last, by name), or largest first.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SortKey {
    #[default]
    Name,
    Newest,
    Largest,
}

const SORTS: [(SortKey, &str, &str); 3] = [
    (SortKey::Name, "name", "mods.list.sort.name"),
    (SortKey::Newest, "newest", "mods.list.sort.newest"),
    (SortKey::Largest, "largest", "mods.list.sort.largest"),
];

// Returns the mods sorted by name, newest first with undated ones last, or largest first.
fn sort_mods(list: &[ModEntry], sort: SortKey) -> Vec<ModEntry> {
    let mut sorted = list.to_vec();
    match sort {
        SortKey::Name => sorted.sort_by(|a, b| name_order(&a.name, &b.name)),
        SortKey::Newest => sorted.sort_by(|a, b| {
            let (at, bt) = (a.installed_at.as_deref().unwrap_or(""), b.installed_at.as_deref().unwrap_or(""));
            match (at.is_empty(), bt.is_empty()) {
                (true, true) => name_order(&a.name, &b.name),
                (true, false) => std::cmp::Ordering::Greater,
                (false, true) => std::cmp::Ordering::Less,
                (false, false) => bt.cmp(at),
            }
        }),
        SortKey::Largest => sorted.sort_by(|a, b| b.size_bytes.unwrap_or(0.0).total_cmp(&a.size_bytes.unwrap_or(0.0))),
    }
    sorted
}

// ------------ Skeleton ------------
// Placeholder rows that pulse while the mods load.

pub(super) struct Skeleton {
    pub node: NodeId,
}

impl Skeleton {
    // Plants the given number of pulsing placeholder rows.
    pub fn plant(cx: &mut Cx, parent: NodeId, rows: usize) -> Skeleton {
        let Some(scene) = cx.scene() else {
            return Skeleton { node: parent };
        };
        let node = scene.add(parent, Content::Group);
        scene.set_style(node, Style { direction: Direction::Column, gap: (0.0, 8.0), ..flow() });
        scene.set_access(node, Access::new(Role::Status, &t("mods.list.loading")));
        for _ in 0..rows {
            let row = scene.add(node, Content::Box(plate(white(0.04), Some((white(0.08), false)), RADIUS_UI)));
            scene.set_style(row, Style { size: (Dim::Auto, Dim::Px(58.0)), ..flow() });
        }
        pulse(scene, node);
        Skeleton { node }
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Row Rules ------------
// With no profile picked, or the active one, the switch turns a mod on and off and the active profile follows.
// For another profile it moves the mod in or out. The menu offers the profile move, Browse, Roll back and Uninstall.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowSwitch {
    Enable,
    Include,
}

// Returns what a row's switch does and its props, on and off or in and out of the shown profile.
fn toggle_for(
    entry: &ModEntry,
    profile: Option<&ModProfile>,
    profile_is_active: bool,
    busy: bool,
    toggling: &HashSet<String>,
    in_profile: &HashSet<String>,
) -> (RowSwitch, ToggleProps) {
    match profile.filter(|_| !profile_is_active) {
        None => {
            let aria = tv("mods.list.toggleEnable", &[("name", Arg::Text(entry.name.clone()))]);
            let disabled = busy || toggling.contains(&entry.mod_id);
            (RowSwitch::Enable, ToggleProps { checked: entry.enabled, disabled, aria: Some(aria), compact: false })
        }
        Some(profile) => {
            let vars = [("name", Arg::Text(entry.name.clone())), ("profile", Arg::Text(profile.name.clone()))];
            let aria = tv("mods.list.toggleInclude", &vars);
            let checked = in_profile.contains(&entry.mod_id);
            (RowSwitch::Include, ToggleProps { checked, disabled: busy, aria: Some(aria), compact: false })
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum RowAction {
    RemoveFromProfile,
    AddToProfile(String),
    ShowInBrowse,
    RollBack,
    Uninstall,
}

// Returns a row's menu actions: the profile move when allowed, Show in Browse and Uninstall.
fn menu_for(
    entry: &ModEntry,
    in_profile_list: bool,
    profile: Option<&ModProfile>,
    busy: bool,
    in_profile: &HashSet<String>,
    gamebanana: bool,
) -> Vec<RowAction> {
    let mut menu = Vec::new();
    if let Some(profile) = profile.filter(|_| !busy) {
        if in_profile_list || in_profile.contains(&entry.mod_id) {
            menu.push(RowAction::RemoveFromProfile);
        } else {
            menu.push(RowAction::AddToProfile(profile.name.clone()));
        }
    }
    if gamebanana && entry.source.gb_mod_id.is_some() {
        menu.push(RowAction::ShowInBrowse);
    }
    if entry.can_roll_back && !busy {
        menu.push(RowAction::RollBack);
    }
    menu.push(RowAction::Uninstall);
    menu
}

// Returns the menu item for a row action, with Uninstall in red.
fn menu_item(action: &RowAction) -> MenuItem {
    let (text, shape, danger) = match action {
        RowAction::RemoveFromProfile => (t("mods.row.removeFromProfile"), LIST_MINUS, false),
        RowAction::AddToProfile(name) => {
            (tv("mods.row.addTo", &[("profile", Arg::Text(name.clone()))]), LIST_PLUS, false)
        }
        RowAction::ShowInBrowse => (t("mods.row.showInBrowse"), SEARCH, false),
        RowAction::RollBack => (t("mods.row.rollBack"), UNDO_2, false),
        RowAction::Uninstall => (t("common.uninstall"), TRASH_2, true),
    };
    MenuItem { label: text, icon: Some(Icon { shape, size: 14.0, spin: false }), danger, disabled: false }
}

// ------------ Mod Rows ------------
// Each row shows the mod and an on/off switch, plus an Update badge and button and a menu with things like Remove
// from profile and Uninstall. A draggable row takes the grab cursor and fades while it is carried.

#[derive(Clone, Debug, PartialEq)]
struct RowProps {
    entry: ModEntry,
    update: Option<ModUpdate>,
    updating: bool,
    any_updating: bool,
    draggable: bool,
    dragging: bool,
    busy: bool,
    switch: RowSwitch,
    toggle: ToggleProps,
    menu_open: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowOut {
    Toggle(bool),
    Update,
    Menu,
}

// Returns the row's Update button props, spinning while this mod updates.
fn update_props(props: &RowProps) -> ButtonProps {
    let (shape, spin, text) = if props.updating {
        (LOADER_2, true, t("common.updating"))
    } else {
        (ARROW_UP_CIRCLE, false, t("common.update"))
    };
    ButtonProps {
        label: text,
        variant: Variant::Accent,
        icon: Some(Icon { shape, size: 14.0, spin }),
        disabled: props.updating || props.busy || props.any_updating,
        ..ButtonProps::default()
    }
}

// Returns the props of the row's more button, marked expanded while its menu is open.
fn more_props(props: &RowProps) -> SquareProps {
    SquareProps {
        label: tv("mods.row.more", &[("name", Arg::Text(props.entry.name.clone()))]),
        icon: MORE_HORIZONTAL,
        size: 15.0,
        tip: None,
        disabled: false,
        danger: false,
        expanded: Some(props.menu_open),
    }
}

struct ModRow {
    node: NodeId,
    key: String,
    body: RowBody,
    badge: Option<Badge>,
    update: Option<ActionButton>,
    toggle: Toggle,
    menu: SquareButton,
    props: RowProps,
}

impl ModRow {
    // Plants a mod row with its body, switch and more button.
    fn plant(cx: &mut Cx, parent: NodeId, props: RowProps) -> ModRow {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                scene.set_style(node, row_style());
                node
            }
            None => parent,
        };
        let body = RowBody::plant(cx, node, &props.entry);
        let toggle = Toggle::plant(cx, node, props.toggle.clone());
        let menu = SquareButton::plant(cx, node, more_props(&props));
        let key = props.entry.mod_id.clone();
        let mut row = ModRow { node, key, body, badge: None, update: None, toggle, menu, props: props.clone() };
        row.dress(cx, props, true);
        row
    }

    // Updates the row when its props changed, otherwise only refreshes its body.
    fn set(&mut self, cx: &mut Cx, props: RowProps) {
        if props == self.props {
            self.body.set(cx, &props.entry);
            return;
        }
        self.dress(cx, props, false);
    }

    // Redraws the row's update badge and button, switch, menu button and drag state.
    fn dress(&mut self, cx: &mut Cx, props: RowProps, first: bool) {
        self.body.set(cx, &props.entry);
        match (&props.update, self.badge.as_mut()) {
            (Some(update), Some(badge)) => badge.set(cx, update),
            (Some(update), None) => self.badge = Some(Badge::plant(cx, self.body.line, update)),
            (None, _) => {
                if let Some(badge) = self.badge.take() {
                    badge.hint.remove(cx);
                }
            }
        }
        match (props.update.is_some(), self.update.as_mut()) {
            (true, Some(button)) => button.set(cx, update_props(&props)),
            (true, None) => {
                let button = ActionButton::plant(cx, self.node, update_props(&props));
                if let Some(scene) = cx.scene() {
                    scene.reorder(button.node, 2);
                }
                self.update = Some(button);
            }
            (false, _) => {
                if let Some(button) = self.update.take() {
                    button.remove(cx);
                }
            }
        }
        self.toggle.set(cx, props.toggle.clone());
        self.menu.set(cx, more_props(&props));
        if let Some(scene) = cx.scene() {
            if first || props.draggable != self.props.draggable {
                scene.set_input(self.node, drag_input(props.draggable));
                scene.set_input(self.body.hint.node, drag_input(props.draggable));
            }
            if first || props.dragging != self.props.dragging {
                fade_dragged(scene, self.node, props.dragging);
            }
        }
        self.props = props;
    }

    // Tells whether a node is the row or its name, the parts a drag can grab.
    fn grabbed(&self, node: NodeId) -> bool {
        node == self.node || node == self.body.hint.node
    }

    // Shows the closed hand on a draggable row while the pointer holds it.
    fn hold(&self, scene: &mut Scene, held: bool) {
        if self.props.draggable {
            scene.set_input(self.node, held_input(held));
            scene.set_input(self.body.hint.node, held_input(held));
        }
    }

    // Returns the row's Update, switch or menu press, if any.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<RowOut> {
        self.body.event(cx, event);
        if let Some(badge) = self.badge.as_mut() {
            badge.hint.event(cx, event);
        }
        if self.update.as_mut().is_some_and(|button| button.event(cx, event).is_some()) {
            return Some(RowOut::Update);
        }
        if let Some(on) = self.toggle.event(cx, event) {
            return Some(RowOut::Toggle(on));
        }
        self.menu.event(cx, event).map(|_| RowOut::Menu)
    }

    // Removes the row and its badge, menu button and body from the scene.
    fn remove(self, cx: &mut Cx) {
        if let Some(badge) = self.badge {
            badge.hint.remove(cx);
        }
        self.menu.remove(cx);
        self.body.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Sections ------------
// Each list is a section that shows a pulse while loading, an empty state, or its rows in a box. Rows are kept by
// mod and moved into the new order.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EmptyAction {
    Retry,
    Browse,
}

#[derive(Clone, Debug, PartialEq)]
enum RowShape {
    Loading(usize),
    Empty(EmptyProps, Option<EmptyAction>),
    Rows(Vec<RowProps>),
}

enum Body {
    Loading(Skeleton, usize),
    Empty(Empty, Option<EmptyAction>),
    Rows(GroupBox, Vec<ModRow>),
}

enum SectionOut {
    Empty(EmptyAction),
    Row(String, RowOut),
    Grab(String, (f32, f32)),
}

struct Section {
    section: ModSection,
    body: Option<Body>,
}

// Tells whether the planted body already fits the wanted shape.
fn same_body(body: &Body, shape: &RowShape) -> bool {
    match (body, shape) {
        (Body::Loading(_, had), RowShape::Loading(rows)) => had == rows,
        (Body::Empty(_, had), RowShape::Empty(_, action)) => had == action,
        (Body::Rows(..), RowShape::Rows(_)) => true,
        _ => false,
    }
}

impl Section {
    // Plants a list section with its title.
    fn plant(cx: &mut Cx, parent: NodeId, title: String) -> Section {
        let section = ModSection::plant(cx, parent, SectionProps { title, count: None, tone: None });
        Section { section, body: None }
    }

    // Updates the section's title and count, replanting its body when the shape changed.
    fn update(&mut self, cx: &mut Cx, props: SectionProps, shape: RowShape) {
        self.section.set(cx, props);
        if !self.body.as_ref().is_some_and(|body| same_body(body, &shape)) {
            if let Some(body) = self.body.take() {
                drop_body(cx, body);
            }
            let parent = self.section.node;
            self.body = Some(match &shape {
                RowShape::Loading(rows) => Body::Loading(Skeleton::plant(cx, parent, *rows), *rows),
                RowShape::Empty(props, action) => Body::Empty(Empty::plant(cx, parent, props.clone()), *action),
                RowShape::Rows(_) => Body::Rows(GroupBox::plant(cx, parent, BoxProps::default()), Vec::new()),
            });
        }
        match (self.body.as_mut(), shape) {
            (Some(Body::Empty(empty, _)), RowShape::Empty(props, _)) => empty.set(cx, props),
            (Some(Body::Rows(group, rows)), RowShape::Rows(wanted)) => fill_rows(cx, group.node, rows, wanted),
            _ => {}
        }
    }

    // Returns the section's rows, none while it shows a pulse or a message.
    fn rows(&self) -> &[ModRow] {
        match &self.body {
            Some(Body::Rows(_, rows)) => rows,
            _ => &[],
        }
    }

    // Returns a row press, a grab for dragging or an empty state's button press.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<SectionOut> {
        match self.body.as_mut()? {
            Body::Empty(empty, action) => {
                empty.event(cx, event)?;
                action.map(SectionOut::Empty)
            }
            Body::Rows(_, rows) => {
                if let Event::Drag { node, phase: Phase::Start, x, y } = event {
                    let row = rows.iter().find(|row| row.grabbed(*node))?;
                    return Some(SectionOut::Grab(row.key.clone(), (*x, *y)));
                }
                let mut picked = None;
                for row in rows.iter_mut() {
                    if let Some(out) = row.event(cx, event) {
                        picked = Some(SectionOut::Row(row.key.clone(), out));
                    }
                }
                picked
            }
            Body::Loading(..) => None,
        }
    }

    // Removes the list with its body and section.
    fn remove(mut self, cx: &mut Cx) {
        if let Some(body) = self.body.take() {
            drop_body(cx, body);
        }
        self.section.remove(cx);
    }
}

// Removes a section body and everything planted in it.
fn drop_body(cx: &mut Cx, body: Body) {
    match body {
        Body::Loading(skeleton, _) => skeleton.remove(cx),
        Body::Empty(empty, _) => empty.remove(cx),
        Body::Rows(group, rows) => {
            for row in rows {
                row.remove(cx);
            }
            group.remove(cx);
        }
    }
}

// Matches the rows to the wanted mods, keeping existing rows and moving them into order.
fn fill_rows(cx: &mut Cx, group: NodeId, rows: &mut Vec<ModRow>, wanted: Vec<RowProps>) {
    let mut old = std::mem::take(rows);
    let before: Vec<String> = old.iter().map(|row| row.key.clone()).collect();
    let mut kept = Vec::with_capacity(wanted.len());
    for props in wanted {
        match old.iter().position(|row| row.key == props.entry.mod_id) {
            Some(at) => {
                let mut row = old.remove(at);
                row.set(cx, props);
                kept.push(row);
            }
            None => kept.push(ModRow::plant(cx, group, props)),
        }
    }
    for row in old {
        row.remove(cx);
    }
    let moved = !before.iter().map(String::as_str).eq(kept.iter().map(|row| row.key.as_str()));
    if let (true, Some(scene)) = (moved, cx.scene()) {
        for (at, row) in kept.iter().enumerate() {
            scene.reorder(row.node, at);
        }
    }
    *rows = kept;
}

// ------------ The Lists ------------
// The install progress, the search and sort row while there are mods, the profile's mods and every installed mod.
// One row menu is open at a time.

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct ListProps {
    pub loaded: bool,
    pub profile: Option<ModProfile>,
    pub profile_is_active: bool,
    pub busy: bool,
    pub toggling: HashSet<String>,
    pub downloading: Option<String>,
    pub updates: HashMap<String, ModUpdate>,
    pub updating: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum ListOut {
    Took,
    Toggle { entry: ModEntry, on: bool },
    Add(ModEntry),
    Remove(ModEntry),
    Uninstall(ModEntry),
    RollBack(ModEntry),
    Update(ModEntry),
    Retry,
    Browse,
    OpenGameBanana(ModEntry),
}

struct ListTools {
    node: NodeId,
    search: SearchField,
    select: Select,
}

struct OpenMenu {
    menu: PopoverMenu,
    key: String,
    from: ListKind,
    actions: Vec<RowAction>,
    closing: bool,
}

pub(super) struct ModsHubList {
    pub node: NodeId,
    id: GameId,
    gamebanana: bool,
    progress: ModProgressRow,
    tools: Option<ListTools>,
    profile: Section,
    installed: Section,
    drag: ModDrag,
    menu: Option<OpenMenu>,
    search: String,
    sort: SortKey,
    shown_profile: Option<String>,
    props: ListProps,
}

// Returns the sort menu's choices.
fn sort_options() -> Vec<(String, String)> {
    SORTS.iter().map(|(_, value, key)| (value.to_string(), t(key))).collect()
}

impl ModsHubList {
    // Plants the progress row and the profile and installed sections.
    pub fn plant(cx: &mut Cx, parent: NodeId, id: GameId, gamebanana: bool) -> ModsHubList {
        let node = match cx.scene() {
            Some(scene) => {
                let node = scene.add(parent, Content::Group);
                let style = Style {
                    direction: Direction::Column,
                    gap: (0.0, 24.0),
                    grow: 1.0,
                    basis: Dim::Px(0.0),
                    min: (Dim::Px(0.0), Dim::Auto),
                    ..flow()
                };
                scene.set_style(node, style);
                node
            }
            None => parent,
        };
        let progress = ModProgressRow::plant(cx, node, id.as_str());
        let profile = Section::plant(cx, node, t("mods.list.inProfile.title"));
        let installed = Section::plant(cx, node, t("mods.list.installed.title"));
        ModsHubList {
            node,
            id,
            gamebanana,
            progress,
            tools: None,
            profile,
            installed,
            drag: ModDrag::default(),
            menu: None,
            search: String::new(),
            sort: SortKey::Name,
            shown_profile: None,
            props: ListProps::default(),
        }
    }

    // Takes new props and redraws, clearing the search and any drag when the profile changes.
    pub fn update(&mut self, cx: &mut Cx, props: ListProps) {
        let profile_id = props.profile.as_ref().map(|p| p.id.clone());
        if profile_id != self.shown_profile {
            self.shown_profile = profile_id;
            self.search.clear();
            self.drag.end(cx);
        }
        self.props = props;
        self.redraw(cx);
    }

    // Redraws the tools, both lists and the drag from the mods store and the props.
    fn redraw(&mut self, cx: &mut Cx) {
        let props = self.props.clone();
        let mods = cx.stores.mods.mods.clone();
        let error = cx.stores.mods.mods_error;
        self.progress.update(cx, self.id.as_str());
        self.show_tools(cx, props.loaded && !error && !mods.is_empty());
        let query = self.search.trim().to_lowercase();
        let members = profile_members(&mods, props.profile.as_ref(), &query);
        let filtered: Vec<ModEntry> = mods.iter().filter(|m| matches(m, &query)).cloned().collect();
        let visible = sort_mods(&filtered, self.sort);
        let dragged = self.drag.dragging().map(|(key, from)| (key.to_string(), from));
        let open = self.menu.as_ref().filter(|open| !open.closing).map(|open| (open.key.clone(), open.from));
        let any_updating = props.updating.is_some() || props.downloading.is_some();
        let row = |entry: &ModEntry, from: ListKind| {
            let (switch, toggle) = toggle_for(
                entry,
                props.profile.as_ref(),
                props.profile_is_active,
                props.busy,
                &props.toggling,
                &members.in_profile,
            );
            RowProps {
                entry: entry.clone(),
                update: props.updates.get(&entry.mod_id).cloned(),
                updating: props.updating.as_deref() == Some(entry.mod_id.as_str()),
                any_updating,
                draggable: from == ListKind::Profile
                    || (props.profile.is_some() && !members.in_profile.contains(&entry.mod_id)),
                dragging: dragged.as_ref().is_some_and(|(key, _)| *key == entry.mod_id),
                busy: props.busy,
                switch,
                toggle,
                menu_open: open.as_ref() == Some(&(entry.mod_id.clone(), from)),
            }
        };
        let over = self.drag.over();
        let tone_of = |armed: Option<ListKind>| Some(tone(dragged.as_ref().map(|(_, from)| *from) == armed, over));
        let ready = props.loaded && !error;
        let profile_count = (ready && props.profile.is_some()).then_some(members.members.len());
        let profile_props = SectionProps {
            title: t("mods.list.inProfile.title"),
            count: profile_count,
            tone: tone_of(Some(ListKind::Installed)),
        };
        let note =
            |icon, key: &str| RowShape::Empty(EmptyProps { icon, text: t(key), narrow: false, button: None }, None);
        let profile_shape = if !props.loaded {
            RowShape::Loading(1)
        } else if props.profile.is_none() {
            note(Some(LAYERS), "mods.list.inProfile.pickProfile")
        } else if error {
            note(None, "mods.list.inProfile.readError")
        } else if members.members.is_empty() {
            note(Some(LAYERS), "mods.list.inProfile.empty")
        } else if members.shown.is_empty() {
            note(None, "mods.list.noMatches")
        } else {
            RowShape::Rows(members.shown.iter().map(|entry| row(entry, ListKind::Profile)).collect())
        };
        self.profile.update(cx, profile_props, profile_shape);
        let installed_props = SectionProps {
            title: t("mods.list.installed.title"),
            count: ready.then_some(mods.len()),
            tone: tone_of(Some(ListKind::Profile)),
        };
        let named = [("game", Arg::Text(game(self.id).name.to_string()))];
        let installed_shape = if !props.loaded {
            RowShape::Loading(3)
        } else if error {
            let button = ButtonProps { label: t("common.retry"), ..ButtonProps::default() };
            let text = tv("mods.list.installed.readError", &named);
            let props = EmptyProps { icon: Some(ALERT_TRIANGLE), text, narrow: true, button: Some(button) };
            RowShape::Empty(props, Some(EmptyAction::Retry))
        } else if mods.is_empty() {
            let (text, button) = if self.gamebanana {
                let button = ButtonProps { label: t("mods.list.installed.browseMods"), ..ButtonProps::default() };
                (tv("mods.list.installed.emptyBrowse", &named), Some(button))
            } else {
                (tv("mods.list.installed.empty", &named), None)
            };
            let action = button.is_some().then_some(EmptyAction::Browse);
            RowShape::Empty(EmptyProps { icon: Some(PUZZLE), text, narrow: true, button }, action)
        } else if visible.is_empty() {
            note(None, "mods.list.noMatches")
        } else {
            RowShape::Rows(visible.iter().map(|entry| row(entry, ListKind::Installed)).collect())
        };
        self.installed.update(cx, installed_props, installed_shape);
        let carried = dragged.and_then(|(key, _)| mods.into_iter().find(|m| m.mod_id == key));
        self.drag.refresh(cx, carried.as_ref());
    }

    // Shows, updates or removes the search and sort row.
    fn show_tools(&mut self, cx: &mut Cx, shown: bool) {
        let search = SearchProps {
            value: self.search.clone(),
            placeholder: t("mods.list.searchPlaceholder"),
            aria: t("mods.list.searchLabel"),
            min_width: 200.0,
        };
        let value = SORTS.iter().find(|(key, ..)| *key == self.sort).map_or("name", |(_, value, _)| value);
        let select = SelectProps {
            value: value.to_string(),
            options: sort_options(),
            disabled: false,
            aria: Some(t("common.sort")),
        };
        match (shown, self.tools.as_mut()) {
            (true, Some(tools)) => {
                tools.search.set(cx, search);
                tools.select.set(cx, select);
            }
            (true, None) => {
                let Some(node) = cx.scene().map(|scene| {
                    let node = scene.insert(self.node, 1, Content::Group);
                    let margin = Edges { bottom: Dim::Px(-8.0), ..Edges::all(Dim::Px(0.0)) };
                    let align = Align::Center;
                    scene.set_style(node, Style { wrap: true, align, gap: (8.0, 8.0), margin, ..flow() });
                    node
                }) else {
                    return;
                };
                let search = SearchField::plant(cx, node, search);
                let select = Select::plant(cx, node, select);
                self.tools = Some(ListTools { node, search, select });
            }
            (false, _) => {
                if let Some(tools) = self.tools.take() {
                    tools.search.remove(cx);
                    tools.select.remove(cx);
                    if let Some(scene) = cx.scene() {
                        scene.remove(tools.node);
                    }
                }
            }
        }
    }

    // Routes an event to the menu, drag, progress, tools and sections, giving the first choice.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<ListOut> {
        self.hold_row(cx, event);
        let everyone = shared(event);
        let menu = self.menu_event(cx, event);
        if menu.is_some() && !everyone {
            return menu;
        }
        if let Some(out) = self.drag_event(cx, event) {
            return Some(out);
        }
        let progressed = self.progress.event(cx, event);
        let tools = self.tools_event(cx, event);
        if tools.is_some() && !everyone {
            return tools;
        }
        let from_profile = self.profile.event(cx, event).map(|out| (out, ListKind::Profile));
        let from_installed = self.installed.event(cx, event).map(|out| (out, ListKind::Installed));
        if let Some((out, from)) = from_profile.or(from_installed) {
            return Some(self.section_out(cx, out, from));
        }
        (menu.is_some() || tools.is_some() || progressed).then_some(ListOut::Took)
    }

    // Ends any drag and removes the menu, tools, sections and progress row from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.drag.end(cx);
        if let Some(open) = self.menu.take() {
            open.menu.remove(cx);
        }
        if let Some(tools) = self.tools.take() {
            tools.search.remove(cx);
            tools.select.remove(cx);
        }
        self.profile.remove(cx);
        self.installed.remove(cx);
        self.progress.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Returns the installed mod with the given id, if it is still there.
    fn entry(&self, cx: &mut Cx, key: &str) -> Option<ModEntry> {
        cx.stores.mods.mods.iter().find(|m| m.mod_id == key).cloned()
    }

    // Turns a section's output into the list's choice, starting a drag or opening a menu.
    fn section_out(&mut self, cx: &mut Cx, out: SectionOut, from: ListKind) -> ListOut {
        match out {
            SectionOut::Empty(EmptyAction::Retry) => ListOut::Retry,
            SectionOut::Empty(EmptyAction::Browse) => ListOut::Browse,
            SectionOut::Grab(key, at) => {
                let Some(entry) = self.entry(cx, &key) else {
                    return ListOut::Took;
                };
                let props = &self.props;
                let inside = props.profile.as_ref().is_some_and(|p| p.mod_ids.contains(&entry.mod_id));
                if !props.busy && props.profile.is_some() && !(from == ListKind::Installed && inside) {
                    self.drag.start(&key, from, at);
                }
                ListOut::Took
            }
            SectionOut::Row(key, out) => {
                let Some(entry) = self.entry(cx, &key) else {
                    return ListOut::Took;
                };
                match out {
                    RowOut::Update if self.props.updates.get(&key).is_some_and(|update| update.removed) => {
                        ListOut::OpenGameBanana(entry)
                    }
                    RowOut::Update => ListOut::Update(entry),
                    RowOut::Toggle(on) => {
                        let rows = if from == ListKind::Profile { self.profile.rows() } else { self.installed.rows() };
                        let switch = rows.iter().find(|row| row.key == key).map(|row| row.props.switch);
                        match (switch, on) {
                            (Some(RowSwitch::Include), true) => ListOut::Add(entry),
                            (Some(RowSwitch::Include), false) => ListOut::Remove(entry),
                            _ => ListOut::Toggle { entry, on },
                        }
                    }
                    RowOut::Menu => {
                        self.toggle_menu(cx, &entry, from);
                        ListOut::Took
                    }
                }
            }
        }
    }

    // Opens a row's menu, or closes it when the same row's menu is already open.
    fn toggle_menu(&mut self, cx: &mut Cx, entry: &ModEntry, from: ListKind) {
        if let Some(mut open) = self.menu.take() {
            let same = open.key == entry.mod_id && open.from == from && !open.closing;
            if same {
                open.menu.close(cx);
                open.closing = true;
                self.menu = Some(open);
                self.redraw(cx);
                return;
            }
            open.menu.remove(cx);
        }
        let rows = if from == ListKind::Profile { self.profile.rows() } else { self.installed.rows() };
        let Some(anchor) = rows.iter().find(|row| row.key == entry.mod_id).map(|row| row.menu.node) else {
            return;
        };
        let (profile, busy) = (self.props.profile.as_ref(), self.props.busy);
        let in_profile: HashSet<String> = profile.map(|p| p.mod_ids.iter().cloned().collect()).unwrap_or_default();
        let listed = from == ListKind::Profile;
        let actions = menu_for(entry, listed, profile, busy, &in_profile, self.gamebanana);
        let items: Vec<MenuItem> = actions.iter().map(menu_item).collect();
        let estimated_height = items.len() as f32 * 42.0 + 12.0;
        let menu = PopoverMenu::open(cx, MenuProps { anchor, width: 220.0, estimated_height, items });
        self.menu = menu.map(|menu| OpenMenu { menu, key: entry.mod_id.clone(), from, actions, closing: false });
        self.redraw(cx);
    }

    // Handles the open menu, turning a picked action into the list's choice.
    fn menu_event(&mut self, cx: &mut Cx, event: &Event) -> Option<ListOut> {
        let open = self.menu.as_mut()?;
        let out = open.menu.event(cx, event)?;
        let picked = match out {
            MenuOut::Picked(at) => {
                open.closing = true;
                open.actions.get(at).cloned().map(|action| (action, open.key.clone()))
            }
            MenuOut::Closed => {
                open.closing = true;
                None
            }
            MenuOut::Gone => {
                self.menu = None;
                None
            }
        };
        self.redraw(cx);
        let Some((action, key)) = picked else {
            return Some(ListOut::Took);
        };
        let Some(entry) = self.entry(cx, &key) else {
            return Some(ListOut::Took);
        };
        Some(match action {
            RowAction::RemoveFromProfile => ListOut::Remove(entry),
            RowAction::AddToProfile(_) => ListOut::Add(entry),
            RowAction::ShowInBrowse => ListOut::OpenGameBanana(entry),
            RowAction::RollBack => ListOut::RollBack(entry),
            RowAction::Uninstall => ListOut::Uninstall(entry),
        })
    }

    // Shows the closed hand on the row a drag starts on and lifts it when the drag ends.
    fn hold_row(&self, cx: &mut Cx, event: &Event) {
        let Event::Drag { node, phase, .. } = event else {
            return;
        };
        let held = match phase {
            Phase::Start => true,
            Phase::End | Phase::Cancel => false,
            Phase::Move => return,
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        let rows = self.profile.rows().iter().chain(self.installed.rows());
        for row in rows.filter(|row| row.grabbed(*node)) {
            row.hold(scene, held);
        }
    }

    // Handles the drag, turning a drop on the other list into adding or removing the mod.
    fn drag_event(&mut self, cx: &mut Cx, event: &Event) -> Option<ListOut> {
        if self.drag.ghost_event(cx, event) {
            return Some(ListOut::Took);
        }
        if !matches!(event, Event::Drag { .. } | Event::Key(_)) {
            return None;
        }
        let key = self.drag.pressed()?.to_string();
        let (profile, installed) = (self.profile.section.node, self.installed.section.node);
        let targets = cx.scene().map_or((None, None), |scene| (scene.bounds(profile), scene.bounds(installed)));
        let entry = self.entry(cx, &key);
        let out = self.drag.event(cx, event, targets, entry.as_ref())?;
        self.redraw(cx);
        match (out, entry) {
            (DragOut::Dropped { from: ListKind::Installed, .. }, Some(entry)) => Some(ListOut::Add(entry)),
            (DragOut::Dropped { from: ListKind::Profile, .. }, Some(entry)) => Some(ListOut::Remove(entry)),
            _ => Some(ListOut::Took),
        }
    }

    // Applies a search or sort change and redraws, giving nothing when neither changed.
    fn tools_event(&mut self, cx: &mut Cx, event: &Event) -> Option<ListOut> {
        let tools = self.tools.as_mut()?;
        let searched = tools.search.event(cx, event);
        let sorted = tools.select.event(cx, event);
        match (searched, sorted) {
            (Some(SearchOut::Changed(text)), _) => self.search = text,
            (Some(SearchOut::Cleared), _) => self.search.clear(),
            (None, Some(value)) => {
                self.sort = SORTS.iter().find(|(_, v, _)| *v == value).map_or(SortKey::Name, |(key, ..)| *key);
            }
            (None, None) => return None,
        }
        self.redraw(cx);
        Some(ListOut::Took)
    }
}

// ------------ Mod Row Parts ------------
// What the mod lists share: a mod's thumbnail, name and source, the square icon buttons, the titled list sections and
// their empty states, and the profile helpers. The drawer uses the compact look of each.

const ROOM: f32 = 100_000.0;
const RELAXED: LineHeight = LineHeight::Times(1.625);

// Returns edges of zero pixels on every side.
fn zero() -> Edges<Dim> {
    Edges::all(Dim::Px(0.0))
}

// Returns a style that fills its parent from edge to edge.
pub fn filled() -> Style {
    Style { position: Position::Absolute, inset: zero(), ..Style::default() }
}

// Returns input that lets the pointer pass through to what lies below.
pub fn inert() -> Input {
    Input { hit: Hit::None, ..Input::default() }
}

// Orders two mod names as Windows sorts strings, putting lowercase first when they tie.
pub fn name_order(a: &str, b: &str) -> Ordering {
    let plain = || a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| b.cmp(a));
    if a.is_empty() || b.is_empty() {
        return plain();
    }
    let (first, second): (Vec<u16>, Vec<u16>) = (a.encode_utf16().collect(), b.encode_utf16().collect());
    let said = unsafe { CompareStringEx(PCWSTR::null(), SORT_STRINGSORT, &first, &second, None, None, None) };
    match said {
        CSTR_LESS_THAN => Ordering::Less,
        CSTR_GREATER_THAN => Ordering::Greater,
        CSTR_EQUAL => b.cmp(a),
        _ => plain(),
    }
}

// Returns the layout of a mod row: centred, with its gaps and padding.
pub fn row_style() -> Style {
    Style { align: Align::Center, gap: (12.0, 0.0), padding: pad(12.0, 9.0), ..flow() }
}

// Tells whether an event is one every part must see, such as focus, frame, resize or dismiss.
pub fn shared(event: &Event) -> bool {
    matches!(event, Event::Focus { .. } | Event::Frame(_) | Event::Sized { .. } | Event::Dismiss(_))
}

// Returns a copy of the mods sorted by name.
pub fn by_name(list: &[ModEntry]) -> Vec<ModEntry> {
    let mut sorted = list.to_vec();
    sorted.sort_by(|a, b| name_order(&a.name, &b.name));
    sorted
}

// Returns the width of the given number of figures at a font size.
pub fn measure(cx: &mut Cx, size: f32, chars: f32) -> f32 {
    let figure = Stage::of(cx.ui).measure(&label("0", super::sans(size, 400), white(1.0)), 1.0).width;
    figure.max(1.0) * chars
}

// ------------ Thumbnails ------------
// A mod's picture, fetched once per address for every row that shows it, and kept empty while it loads.
// Without a picture it shows the puzzle piece, or faint stripes at the drawer's square size.

// Returns the faint diagonal stripes a square thumbnail shows without a picture.
fn stripes() -> Fill {
    Fill::Stripes { angle: 135.0, a: (5.0, white(0.09)), b: (5.0, white(0.02)) }
}

#[derive(Default)]
struct Thumbs {
    failed: HashSet<String>,
    waiting: HashSet<String>,
}

// Returns the cached picture for an address, or starts one fetch and returns none until it lands.
fn thumb_source(cx: &mut Cx, url: &str) -> Option<Source> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        let path = PathBuf::from(url);
        return path.is_absolute().then_some(Source::File(path));
    }
    if cx.ui.slot::<Thumbs>().failed.contains(url) {
        return None;
    }
    if let Some(found) = assets::cached(cx.ui, url) {
        return Some(found);
    }
    if cx.ui.slot::<Thumbs>().waiting.insert(url.to_string()) {
        let address = url.to_string();
        assets::fetch(cx, url, move |cx, _, found| {
            let thumbs = cx.ui.slot::<Thumbs>();
            thumbs.waiting.remove(&address);
            if found.is_none() {
                thumbs.failed.insert(address);
            }
            cx.stores.changed.insert(Changed::MODS);
        });
    }
    None
}

pub struct Thumb {
    pub node: NodeId,
    image: Option<NodeId>,
    puzzle: Option<NodeId>,
    source: Option<Source>,
    url: Option<String>,
    dim: bool,
    side: Option<f32>,
}

impl Thumb {
    // Plants a mod's thumbnail at the row size.
    pub fn plant(cx: &mut Cx, parent: NodeId, url: Option<&str>, dim: bool) -> Thumb {
        Thumb::make(cx, parent, url, dim, None)
    }

    // Plants a mod's square thumbnail at the given side.
    pub fn sized(cx: &mut Cx, parent: NodeId, url: Option<&str>, dim: bool, side: f32) -> Thumb {
        Thumb::make(cx, parent, url, dim, Some(side))
    }

    // Plants the thumbnail box in the row or square shape, then shows its picture.
    fn make(cx: &mut Cx, parent: NodeId, url: Option<&str>, dim: bool, side: Option<f32>) -> Thumb {
        let node = match cx.scene() {
            Some(scene) => {
                let (look, size, radius) = match side {
                    Some(side) => (plain_box(), (Dim::Px(side), Dim::Px(side)), RADIUS_TILE),
                    None => (
                        Content::Box(plate(white(0.06), None, RADIUS_SMALL)),
                        (Dim::Px(64.0), Dim::Px(40.0)),
                        RADIUS_SMALL,
                    ),
                };
                let node = scene.add(parent, look);
                let style = Style { size, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() };
                scene.set_style(node, style);
                scene.set_clip(node, Clip::Rounded(Corners::all(radius)));
                node
            }
            None => parent,
        };
        let mut thumb = Thumb { node, image: None, puzzle: None, source: None, url: None, dim, side };
        thumb.set(cx, url, dim);
        thumb
    }

    // Shows the picture, puzzle piece or stripes for the address, greyed and faded when the mod is off.
    pub fn set(&mut self, cx: &mut Cx, url: Option<&str>, dim: bool) {
        let url = url.filter(|url| !url.is_empty()).map(str::to_string);
        let failed = url.as_deref().is_some_and(|url| cx.ui.slot::<Thumbs>().failed.contains(url));
        if url != self.url || failed {
            self.source = None;
        }
        if self.source.is_none() && !failed {
            self.source = url.as_deref().and_then(|url| thumb_source(cx, url));
        }
        let Some(scene) = cx.scene() else {
            return;
        };
        let (inset, radius) = if self.side.is_some() { (1.0, RADIUS_TILE - 1.0) } else { (0.0, 0.0) };
        let look = |source: &Source| {
            let plain = ImageLook { fit: Fit::Cover, gray: dim, thumb: true, ..ImageLook::of(source.clone()) };
            Content::Image(ImageLook { radius: Corners::all(radius), ..plain })
        };
        match (&self.source, self.image) {
            (Some(source), None) => {
                let image = scene.add(self.node, look(source));
                let inside =
                    Style { position: Position::Absolute, inset: Edges::all(Dim::Px(inset)), ..Style::default() };
                scene.set_style(image, inside);
                scene.set_input(image, inert());
                self.image = Some(image);
            }
            (Some(source), Some(image)) => scene.set_content(image, look(source)),
            (None, Some(image)) => {
                scene.remove(image);
                self.image = None;
            }
            (None, None) => {}
        }
        let puzzled = url.is_none() || failed;
        if self.side.is_some() {
            let fill = if puzzled { stripes() } else { Fill::None };
            let border = Some((white(0.1), false));
            scene.set_content(self.node, Content::Box(BoxLook { fill, ..plate(white(0.0), border, RADIUS_TILE) }));
        }
        match (puzzled && self.side.is_none(), self.puzzle) {
            (true, None) => {
                let icon = plant_icon(scene, self.node, Icon { shape: PUZZLE, size: 16.0, spin: false }, white(0.35));
                scene.set_input(icon, inert());
                self.puzzle = Some(icon);
            }
            (false, Some(icon)) => {
                scene.remove(icon);
                self.puzzle = None;
            }
            _ => {}
        }
        scene.set(self.node, Property::Opacity, if dim { 0.5 } else { 1.0 });
        (self.url, self.dim) = (url, dim);
    }

    // Marks the address as failed when its picture cannot load, telling whether the event was its own.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Event::Image { node, ok: false } = event else {
            return false;
        };
        if self.image != Some(*node) {
            return false;
        }
        if let Some(url) = self.url.clone() {
            cx.ui.slot::<Thumbs>().failed.insert(url.clone());
            let dim = self.dim;
            self.set(cx, Some(&url), dim);
        }
        true
    }
}

// ------------ Row Body ------------
// The thumbnail, then the name (with its tooltip, faded while the mod is off) beside an optional badge, and the
// source, version and size below it.

// Returns the words for where a mod came from.
pub fn source_label(kind: ModSourceKind) -> String {
    match kind {
        ModSourceKind::Gamebanana => t("mods.row.source.gamebanana"),
        ModSourceKind::Archive => t("mods.row.source.archive"),
        ModSourceKind::Manual => t("mods.row.source.manual"),
    }
}

// Returns a mod's source, version and size joined into one line, skipping the missing ones.
pub fn meta_line(entry: &ModEntry) -> String {
    let version = entry.version.as_deref().filter(|v| !v.is_empty()).map(|v| format!("v{v}"));
    let size = entry.size_bytes.filter(|n| *n > 0.0).map(fmt_bytes);
    let parts = [Some(source_label(entry.source.kind)), version, size];
    parts.into_iter().flatten().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(", ")
}

// Returns the name's tooltip, with the mod's own toggle keys after it when it defines any.
pub fn name_tip(entry: &ModEntry) -> String {
    if entry.keys.is_empty() {
        return entry.name.clone();
    }
    tv("mods.row.nameWithKeys", &[("name", Arg::Text(entry.name.clone())), ("keys", Arg::Text(entry.keys.join(", ")))])
}

// Returns the clash pill's tooltip naming the switched-on mods that change the same textures.
pub fn clash_tip(entry: &ModEntry) -> String {
    tv("mods.row.clashTip", &[("names", Arg::Text(entry.clashes_with.join(", ")))])
}

pub struct RowBody {
    pub thumb: Thumb,
    pub line: NodeId,
    pub hint: Hint,
    name: NodeId,
    meta: NodeId,
    compact: bool,
    clash: Option<Hint>,
    shown: Option<(String, bool, String, String)>,
}

impl RowBody {
    // Plants a mod's row body at the full size.
    pub fn plant(cx: &mut Cx, parent: NodeId, entry: &ModEntry) -> RowBody {
        RowBody::make(cx, parent, entry, false)
    }

    // Plants a mod's row body in the drawer's compact look.
    pub fn compact(cx: &mut Cx, parent: NodeId, entry: &ModEntry) -> RowBody {
        RowBody::make(cx, parent, entry, true)
    }

    // Plants the thumbnail, the name with its tooltip and the meta line below it.
    fn make(cx: &mut Cx, parent: NodeId, entry: &ModEntry, compact: bool) -> RowBody {
        let (url, dim) = (entry.thumbnail_url.as_deref(), !entry.enabled);
        let thumb = if compact { Thumb::sized(cx, parent, url, dim, 36.0) } else { Thumb::plant(cx, parent, url, dim) };
        let (column, line) = match cx.scene() {
            Some(scene) => {
                let column = scene.add(parent, Content::Group);
                let grow = Style { direction: Direction::Column, grow: 1.0, basis: Dim::Px(0.0), ..flow() };
                scene.set_style(column, Style { min: (Dim::Px(0.0), Dim::Auto), ..grow });
                let line = scene.add(column, Content::Group);
                let row = Style { align: Align::Center, gap: (8.0, 0.0), min: (Dim::Px(0.0), Dim::Auto), ..flow() };
                scene.set_style(line, row);
                (column, line)
            }
            None => (parent, parent),
        };
        let tip = HintProps { tip: Some(name_tip(entry)), placement: Placement::Bottom, wrap: None };
        let hint = Hint::plant(cx, line, tip);
        let (name, meta) = match cx.scene() {
            Some(scene) => {
                scene.set_style(hint.node, Style { align: Align::Center, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
                let name = scene.add(hint.node, plain_text());
                let meta = scene.add(column, plain_text());
                let shrink = Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() };
                scene.set_style(name, shrink.clone());
                scene.set_style(meta, shrink);
                (name, meta)
            }
            None => (parent, parent),
        };
        let mut body = RowBody { thumb, line, hint, name, meta, compact, clash: None, shown: None };
        body.set(cx, entry);
        body
    }

    // Updates the thumbnail, name, clash pill and meta line, redrawing text only when they changed.
    pub fn set(&mut self, cx: &mut Cx, entry: &ModEntry) {
        self.thumb.set(cx, entry.thumbnail_url.as_deref(), !entry.enabled);
        self.set_clash(cx, entry);
        let shown = (entry.name.clone(), entry.enabled, meta_line(entry), name_tip(entry));
        if self.shown.as_ref() == Some(&shown) {
            return;
        }
        let tip = HintProps { tip: Some(shown.3.clone()), placement: Placement::Bottom, wrap: None };
        self.hint.set(cx, tip);
        if let Some(scene) = cx.scene() {
            let tint = if entry.enabled { white(1.0) } else { white(0.55) };
            let mut name = label(&shown.0, super::sans(13.0, 500), tint);
            name.trim = Trim::Ellipsis;
            scene.set_content(self.name, Content::Text(name));
            let (size, tint) = if self.compact { (11.0, white(0.4)) } else { (11.5, white(0.55)) };
            let mut meta = label(&shown.2, super::sans(size, 400), tint);
            meta.trim = Trim::Ellipsis;
            scene.set_content(self.meta, Content::Text(meta));
        }
        self.shown = Some(shown);
    }

    // Shows the calm clash pill beside the name of a switched-on mod that shares textures, at the full size only.
    fn set_clash(&mut self, cx: &mut Cx, entry: &ModEntry) {
        let wanted = !self.compact && entry.enabled && !entry.clashes_with.is_empty();
        let tip = HintProps { tip: Some(clash_tip(entry)), placement: Placement::Bottom, wrap: None };
        match (wanted, self.clash.as_mut()) {
            (true, Some(hint)) => hint.set(cx, tip),
            (true, None) => {
                let hint = Hint::plant(cx, self.line, tip);
                if let Some(scene) = cx.scene() {
                    scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
                    let tint = |a: f32| Color { a, ..WARNING };
                    let plain = plate(tint(0.1), Some((tint(0.4), false)), 0.0);
                    let look = BoxLook { radius: pill(10.5 * 1.5 + 4.0), ..plain };
                    let chip = scene.add(hint.node, Content::Box(look));
                    scene.set_style(chip, Style { padding: pad(9.0, 2.0), ..flow() });
                    let text = scene.add(chip, plain_text());
                    scene.set_style(text, flow());
                    let words = label(&t("mods.row.clash"), super::sans(10.5, 500), white(0.85));
                    scene.set_content(text, Content::Text(words));
                }
                self.clash = Some(hint);
            }
            (false, _) => {
                if let Some(hint) = self.clash.take() {
                    hint.remove(cx);
                }
            }
        }
    }

    // Passes the event to the name's and clash pill's tooltips and the thumbnail, telling whether any took it.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let clash = self.clash.as_mut().is_some_and(|hint| hint.event(cx, event));
        self.hint.event(cx, event) | clash | self.thumb.event(cx, event)
    }

    // Removes the chip together with its tooltips.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(hint) = self.clash {
            hint.remove(cx);
        }
        self.hint.remove(cx);
    }
}

// ------------ Square Buttons ------------
// The 30 px icon buttons beside a row and under the profiles: a faint hairline box that brightens on hover, red for a
// dangerous one, faded while off, with an optional tooltip.

#[derive(Clone, Debug, PartialEq)]
pub struct SquareProps {
    pub label: String,
    pub icon: &'static [&'static str],
    pub size: f32,
    pub tip: Option<String>,
    pub disabled: bool,
    pub danger: bool,
    pub expanded: Option<bool>,
}

// Returns the icon colours of a square button, red for a dangerous one.
fn square_ink(danger: bool) -> Ink {
    if danger {
        Ink::fixed(DANGER_SOFT)
    } else {
        Ink { rest: white(0.55), hover: white(0.85) }
    }
}

pub struct SquareButton {
    pub node: NodeId,
    hint: Option<Hint>,
    icon: NodeId,
    props: Option<SquareProps>,
    hovered: bool,
}

impl SquareButton {
    // Plants a square icon button, inside its tooltip when it has one.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: SquareProps) -> SquareButton {
        let mut hint = props.tip.clone().map(|tip| {
            let props = HintProps { tip: Some(tip), placement: Placement::Bottom, wrap: None };
            Hint::plant(cx, parent, props)
        });
        let holder = hint.as_ref().map_or(parent, |hint| hint.node);
        let Some(scene) = cx.scene() else {
            return SquareButton { node: parent, hint, icon: parent, props: None, hovered: false };
        };
        let node = scene.add(holder, plain_box());
        let icon = plant_icon(scene, node, Icon { shape: props.icon, size: props.size, spin: false }, white(1.0));
        scene.set_input(icon, inert());
        if let Some(hint) = hint.as_mut() {
            hint.focus_with(node);
        }
        let mut button = SquareButton { node, hint, icon, props: None, hovered: false };
        button.dress(scene, props);
        button
    }

    // Returns the button's outermost node, which is its tooltip when it has one.
    pub fn root(&self) -> NodeId {
        self.hint.as_ref().map_or(self.node, |hint| hint.node)
    }

    // Updates the button's tooltip and look, doing nothing when the props are unchanged.
    pub fn set(&mut self, cx: &mut Cx, props: SquareProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        if let (Some(hint), Some(tip)) = (self.hint.as_mut(), props.tip.clone()) {
            hint.set(cx, HintProps { tip: Some(tip), placement: Placement::Bottom, wrap: None });
        }
        if let Some(scene) = cx.scene() {
            self.dress(scene, props);
        }
    }

    // Tracks hover and reports a press, ignoring presses while the button is off.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        if self.hint.as_mut().is_some_and(|hint| hint.event(cx, event)) {
            return None;
        }
        let props = self.props.clone()?;
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene, &props);
                }
            }
            return None;
        }
        (!props.disabled && activated(cx, self.node, event)).then_some(())
    }

    // Removes the button, or its tooltip holding it, from the scene.
    pub fn remove(self, cx: &mut Cx) {
        match self.hint {
            Some(hint) => hint.remove(cx),
            None => {
                if let Some(scene) = cx.scene() {
                    scene.remove(self.node);
                }
            }
        }
    }

    // Draws the button's box, hover state, spoken label and faded look while off.
    fn dress(&mut self, scene: &mut Scene, props: SquareProps) {
        let rest = plate(white(0.04), Some((white(0.08), false)), RADIUS_UI);
        let border = if props.danger { Color { a: 0.4, ..RED } } else { white(0.08) };
        let hover = plate(white(0.1), Some((border, false)), RADIUS_UI);
        let side = (Dim::Px(30.0), Dim::Px(30.0));
        let style = Style { size: side, align: Align::Center, justify: Align::Center, shrink: 0.0, ..flow() };
        let access = Access { expanded: props.expanded, ..Access::new(Role::Button, &props.label) };
        scene.set_content(self.node, Content::Box(rest.clone()));
        scene.set_style(self.node, style);
        let input = pressable(Focus::Stop, props.disabled);
        scene.set_input(self.node, Input { disabled: false, inert: props.disabled, ..input });
        scene.set_states(self.node, lit(&rest, hover, None));
        scene.set_access(self.node, access);
        scene.set(self.node, Property::Opacity, if props.disabled { 0.3 } else { 1.0 });
        self.shade(scene, &props);
        self.props = Some(props);
    }

    // Redraws the button's icon in its rest or hover colour.
    fn shade(&self, scene: &mut Scene, props: &SquareProps) {
        let ink = square_ink(props.danger);
        scene.set_content(self.icon, Content::Path(glyph(props.icon, ink.drawn(self.hovered))));
        ink_to(scene, self.icon, ink, self.hovered);
    }
}

// ------------ List Sections ------------
// A titled section with its count, and the dashed outline it shows as a drop target while a mod is dragged.
// Each outline look is its own layer under the heading, so changing look is a fade between layers.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Rest,
    Armed,
    Over,
}

// Returns the drop target look for whether a drag is on and whether it is over this list.
pub fn tone(armed: bool, over: bool) -> Tone {
    match (armed, over) {
        (false, _) => Tone::Rest,
        (true, false) => Tone::Armed,
        (true, true) => Tone::Over,
    }
}

// Returns the fill and border colours of a drop target look.
fn tone_look(tone: Tone) -> (Color, Color) {
    match tone {
        Tone::Rest => (white(0.0), white(0.0)),
        Tone::Armed => (white(0.0), Color { a: 0.5, ..ACCENT_B }),
        Tone::Over => (Color { a: 0.1, ..ACCENT_B }, ACCENT_B),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SectionProps {
    pub title: String,
    pub count: Option<usize>,
    pub tone: Option<Tone>,
}

pub struct ModSection {
    pub node: NodeId,
    title: NodeId,
    count: NodeId,
    armed: NodeId,
    over: NodeId,
    compact: bool,
    props: Option<SectionProps>,
}

// Plants one hidden outline layer of a drop target look over the section.
fn tone_layer(scene: &mut Scene, parent: NodeId, tone: Tone, radius: f32) -> NodeId {
    let (fill, border) = tone_look(tone);
    let node = scene.add(parent, Content::Box(plate(fill, Some((border, true)), radius)));
    scene.set_style(node, filled());
    scene.set_input(node, inert());
    scene.set(node, Property::Opacity, 0.0);
    node
}

// Returns how visible the armed and over layers are for a drop target look.
fn layers_lit(tone: Option<Tone>) -> (f32, f32) {
    match tone {
        None | Some(Tone::Rest) => (0.0, 0.0),
        Some(Tone::Armed) => (1.0, 0.0),
        Some(Tone::Over) => (1.0, 1.0),
    }
}

// Returns the outline's margin, padding and corner radius for the full or compact section.
fn outline(compact: bool) -> (Edges<Dim>, Edges<f32>, f32) {
    if compact {
        let side = Edges { left: Dim::Px(-8.0), right: Dim::Px(-8.0), ..zero() };
        (side, Edges { top: 5.0, right: 9.0, bottom: 9.0, left: 9.0 }, 12.0)
    } else {
        (Edges::all(Dim::Px(-8.0)), Edges::all(9.0), RADIUS_UI)
    }
}

impl ModSection {
    // Plants a titled list section at the full size.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: SectionProps) -> ModSection {
        ModSection::make(cx, parent, props, false)
    }

    // Plants a titled list section in the drawer's compact look.
    pub fn compact(cx: &mut Cx, parent: NodeId, props: SectionProps) -> ModSection {
        ModSection::make(cx, parent, props, true)
    }

    // Plants the section with its two outline layers and its heading of title and count.
    fn make(cx: &mut Cx, parent: NodeId, props: SectionProps, compact: bool) -> ModSection {
        let Some(scene) = cx.scene() else {
            let (node, title, count, armed, over) = (parent, parent, parent, parent, parent);
            return ModSection { node, title, count, armed, over, compact, props: None };
        };
        let node = scene.add(parent, plain_box());
        let radius = outline(compact).2;
        let armed = tone_layer(scene, node, Tone::Armed, radius);
        let over = tone_layer(scene, node, Tone::Over, radius);
        let heading = scene.add(node, Content::Group);
        let margin = Edges { bottom: Dim::Px(8.0), ..zero() };
        scene.set_style(heading, Style { align: Align::Baseline, gap: (8.0, 0.0), margin, ..flow() });
        let title = scene.add(heading, plain_text());
        let count = scene.add(heading, plain_text());
        scene.set_style(title, flow());
        let mut section = ModSection { node, title, count, armed, over, compact, props: None };
        section.dress(scene, props);
        section
    }

    // Redraws the section, doing nothing when the props are unchanged.
    pub fn set(&mut self, cx: &mut Cx, props: SectionProps) {
        if self.props.as_ref() == Some(&props) {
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

    // Draws the title and count and fades the outline layers to the new look, at once the first time.
    fn dress(&mut self, scene: &mut Scene, props: SectionProps) {
        let column = Style { direction: Direction::Column, ..flow() };
        let (margin, padding, _) = outline(self.compact);
        let style = match props.tone {
            Some(_) => Style { margin, padding, ..column },
            None => column,
        };
        let (armed, over) = layers_lit(props.tone);
        if self.props.is_some() {
            let fade = assets::css(HOVER_MS);
            scene.animate(self.armed, &[(Property::Opacity, armed)], fade);
            scene.animate(self.over, &[(Property::Opacity, over)], fade);
        } else {
            scene.set(self.armed, Property::Opacity, armed);
            scene.set(self.over, Property::Opacity, over);
        }
        scene.set_style(self.node, style);
        scene.set_access(self.node, Access::new(Role::Region, &props.title));
        let (font, figures) = if self.compact {
            (super::sans(11.0, 400), super::mono(11.0, 400))
        } else {
            (super::display(12.5, 500), super::display(12.5, 500))
        };
        let mut title = label(&props.title, font, white(0.55));
        if self.compact {
            (title.upper, title.tracking_em) = (true, 0.08);
        }
        scene.set_content(self.title, Content::Text(title));
        let shown = props.count.map(|count| count.to_string()).unwrap_or_default();
        let mut count = label(&shown, figures, white(0.3));
        count.tabular = true;
        scene.set_content(self.count, Content::Text(count));
        let display = if props.count.is_some() { Display::Flex } else { Display::None };
        scene.set_style(self.count, Style { display, ..flow() });
        self.props = Some(props);
    }
}

// ------------ Empty States ------------
// The dashed box a section shows when it has nothing to list: an optional faded icon, a centred line (held to 46
// figures where the web held it), and an optional button. The drawer's compact box is smaller and holds only a line.

#[derive(Clone, Debug, PartialEq)]
pub struct EmptyProps {
    pub icon: Option<&'static [&'static str]>,
    pub text: String,
    pub narrow: bool,
    pub button: Option<ButtonProps>,
}

pub struct Empty {
    pub node: NodeId,
    icon: Option<NodeId>,
    text: NodeId,
    button: Option<ActionButton>,
    compact: bool,
    props: Option<EmptyProps>,
}

impl Empty {
    // Plants a section's empty box at the full size.
    pub fn plant(cx: &mut Cx, parent: NodeId, props: EmptyProps) -> Empty {
        Empty::make(cx, parent, props, false)
    }

    // Plants a compact empty box holding only a line.
    pub fn compact(cx: &mut Cx, parent: NodeId, text: String) -> Empty {
        Empty::make(cx, parent, EmptyProps { icon: None, text, narrow: false, button: None }, true)
    }

    // Plants the dashed empty box with its line, then fills it.
    fn make(cx: &mut Cx, parent: NodeId, props: EmptyProps, compact: bool) -> Empty {
        let Some(scene) = cx.scene() else {
            return Empty { node: parent, icon: None, text: parent, button: None, compact, props: None };
        };
        let (radius, padding) = if compact { (10.0, pad(17.0, 21.0)) } else { (RADIUS_UI, pad(25.0, 33.0)) };
        let node = scene.add(parent, Content::Box(plate(white(0.02), Some((white(0.12), true)), radius)));
        let style = Style { direction: Direction::Column, align: Align::Center, gap: (0.0, 12.0), padding, ..flow() };
        scene.set_style(node, style);
        let text = scene.add(node, plain_text());
        let mut empty = Empty { node, icon: None, text, button: None, compact, props: None };
        empty.set(cx, props);
        empty
    }

    // Updates the empty box's line, icon and button, doing nothing when the props are unchanged.
    pub fn set(&mut self, cx: &mut Cx, props: EmptyProps) {
        if self.props.as_ref() == Some(&props) {
            return;
        }
        let room = if props.narrow { measure(cx, 13.0, 46.0) } else { ROOM };
        if let Some(scene) = cx.scene() {
            let size = if self.compact { 12.5 } else { 13.0 };
            let mut look = label(&props.text, super::sans(size, 400), white(0.5));
            (look.centered, look.wrap) = (true, Some(room));
            if self.compact {
                look.line_height = RELAXED;
            }
            scene.set_content(self.text, Content::Text(look));
            let max = if props.narrow { Dim::Px(room) } else { Dim::Auto };
            scene.set_style(self.text, Style { max: (max, Dim::Auto), ..flow() });
            let had = self.props.as_ref().and_then(|old| old.icon);
            if had != props.icon {
                if let Some(old) = self.icon.take() {
                    scene.remove(old);
                }
                self.icon = props.icon.map(|shape| {
                    let icon = plant_icon(scene, self.node, Icon { shape, size: 20.0, spin: false }, white(0.3));
                    scene.reorder(icon, 0);
                    icon
                });
            }
        }
        match (props.button.clone(), self.button.as_mut()) {
            (Some(wanted), Some(button)) => button.set(cx, wanted),
            (Some(wanted), None) => self.button = Some(ActionButton::plant(cx, self.node, wanted)),
            (None, _) => {
                if let Some(button) = self.button.take() {
                    button.remove(cx);
                }
            }
        }
        self.props = Some(props);
    }

    // Reports a press of the empty box's button, if it has one.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<()> {
        self.button.as_mut()?.event(cx, event)
    }

    // Takes the shortcut's keys off the screen.
    pub fn remove(self, cx: &mut Cx) {
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Update Badge ------------
// The small pill beside a mod's name when GameBanana has a newer file, with the version when it is known.

pub struct Badge {
    pub hint: Hint,
    text: NodeId,
    update: Option<ModUpdate>,
}

// Returns the update badge's tooltip, naming the new version when it is known or the removed file.
fn badge_tip(update: &ModUpdate) -> HintProps {
    let tip = match update.version.as_deref() {
        _ if update.removed => t("mods.row.fileRemovedTitle"),
        Some(version) => tv("mods.row.updateVersionTitle", &[("version", Arg::Text(version.to_string()))]),
        None => t("mods.row.updateTitle"),
    };
    HintProps { tip: Some(tip), placement: Placement::Bottom, wrap: None }
}

impl Badge {
    // Plants the update pill beside a mod's name.
    pub fn plant(cx: &mut Cx, parent: NodeId, update: &ModUpdate) -> Badge {
        let hint = Hint::plant(cx, parent, badge_tip(update));
        let text = match cx.scene() {
            Some(scene) => {
                scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
                let tint = |a: f32| Color { a, ..ACCENT_B };
                let plain = plate(tint(0.15), Some((tint(0.5), false)), 0.0);
                let look = BoxLook { radius: pill(10.5 * 1.5 + 4.0), ..plain };
                let chip = scene.add(hint.node, Content::Box(look));
                scene.set_style(chip, Style { padding: pad(9.0, 2.0), ..flow() });
                let text = scene.add(chip, plain_text());
                scene.set_style(text, flow());
                text
            }
            None => parent,
        };
        let mut badge = Badge { hint, text, update: None };
        badge.set(cx, update);
        badge
    }

    // Updates the badge's tooltip and text, doing nothing when the update is unchanged.
    pub fn set(&mut self, cx: &mut Cx, update: &ModUpdate) {
        if self.update.as_ref() == Some(update) {
            return;
        }
        self.hint.set(cx, badge_tip(update));
        let shown = match update.version.as_deref() {
            _ if update.removed => t("mods.row.fileRemoved"),
            Some(version) => tv("mods.row.updateBadgeVersion", &[("version", Arg::Text(version.to_string()))]),
            None => t("common.update"),
        };
        if let Some(scene) = cx.scene() {
            scene.set_content(self.text, Content::Text(label(&shown, super::sans(10.5, 500), white(0.85))));
        }
        self.update = Some(update.clone());
    }
}

// ------------ Profile Helpers ------------
// What the profiles list and the mod lists share: which profile is shown (the picked one, else the active one), the
// mods in it by name, and the editor's commit.

// Returns the picked profile, else the active one, or none when neither exists.
pub fn selected_profile<'a>(
    profiles: &'a [ModProfile],
    selected: Option<&str>,
    active: &str,
) -> Option<&'a ModProfile> {
    let picked = selected.and_then(|id| profiles.iter().find(|p| p.id == id));
    picked.or_else(|| profiles.iter().find(|p| p.id == active))
}

pub struct Members {
    pub in_profile: HashSet<String>,
    pub members: Vec<ModEntry>,
    pub shown: Vec<ModEntry>,
}

// Tells whether a mod's name contains the lowercase search, with an empty search matching all.
pub fn matches(entry: &ModEntry, query: &str) -> bool {
    query.is_empty() || entry.name.to_lowercase().contains(query)
}

// Returns the installed mods in the profile by name, and those the search still shows.
pub fn profile_members(mods: &[ModEntry], profile: Option<&ModProfile>, query: &str) -> Members {
    let in_profile: HashSet<String> = profile.map(|p| p.mod_ids.iter().cloned().collect()).unwrap_or_default();
    let listed: Vec<ModEntry> = mods.iter().filter(|m| in_profile.contains(&m.mod_id)).cloned().collect();
    let members = by_name(&listed);
    let shown = members.iter().filter(|m| matches(m, query)).cloned().collect();
    Members { in_profile, members, shown }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditMode {
    New,
    Rename,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Commit {
    Nothing,
    Create(String),
    Rename { profile_id: String, name: String },
}

// Tells what saving the typed name does: create, rename, or nothing when blank or unchanged.
pub fn commit_of(mode: Option<EditMode>, draft: &str, selected: Option<&ModProfile>) -> Commit {
    let name = draft.trim();
    match (mode, selected) {
        _ if name.is_empty() => Commit::Nothing,
        (Some(EditMode::New), _) => Commit::Create(name.to_string()),
        (Some(EditMode::Rename), Some(profile)) if profile.name != name => {
            Commit::Rename { profile_id: profile.id.clone(), name: name.to_string() }
        }
        _ => Commit::Nothing,
    }
}

// ------------ Dragging Between Mod Lists ------------
// A press on a draggable row becomes a drag once the pointer moves 6 px; a chip with the mod's picture and name follows
// the pointer, and a release over the other list drops the mod there. Escape or a lost pointer calls it off.

const DRAG_THRESHOLD: f32 = 6.0;
const GHOST_OFFSET: f32 = 14.0;
const ROOM_GHOST: Color = Color { r: 8, g: 8, b: 11, a: 0.86 };

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind {
    Profile,
    Installed,
}

struct Press {
    mod_id: String,
    from: ListKind,
    at: (f32, f32),
    started: bool,
}

struct Ghost {
    layer: Option<LayerId>,
    chip: NodeId,
    thumb: Thumb,
}

#[derive(Default)]
pub struct ModDrag {
    press: Option<Press>,
    over: bool,
    ghost: Option<Ghost>,
    room: Option<NodeId>,
}

// Tells whether a point lies inside a list's rectangle, false when there is none.
pub fn inside(rect: Option<Rect>, (x, y): (f32, f32)) -> bool {
    rect.is_some_and(|r| x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h)
}

// Tells whether the pointer has moved at least 6 px from the press.
pub fn past_threshold(from: (f32, f32), to: (f32, f32)) -> bool {
    (to.0 - from.0).hypot(to.1 - from.1) >= DRAG_THRESHOLD
}

// Returns the list a drag from the given list drops into.
pub fn other(from: ListKind) -> ListKind {
    match from {
        ListKind::Profile => ListKind::Installed,
        ListKind::Installed => ListKind::Profile,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DragOut {
    Moved,
    Dropped { from: ListKind },
    Ended,
}

impl ModDrag {
    // Returns a drag that plants its chip in the room the drawer lends.
    pub fn in_room(room: NodeId) -> ModDrag {
        ModDrag { room: Some(room), ..ModDrag::default() }
    }

    // Returns the mod being dragged and its list, once the press has become a drag.
    pub fn dragging(&self) -> Option<(&str, ListKind)> {
        self.press.as_ref().filter(|press| press.started).map(|press| (press.mod_id.as_str(), press.from))
    }

    // Returns the mod pressed, whether or not it has become a drag yet.
    pub fn pressed(&self) -> Option<&str> {
        self.press.as_ref().map(|press| press.mod_id.as_str())
    }

    // Tells whether the dragged chip is over the other list.
    pub fn over(&self) -> bool {
        self.over
    }

    // Records a press on a row, which becomes a drag once the pointer moves far enough.
    pub fn start(&mut self, mod_id: &str, from: ListKind, at: (f32, f32)) {
        self.press = Some(Press { mod_id: mod_id.to_string(), from, at, started: false });
        self.over = false;
    }

    // Moves the chip with the pointer and reports a move, a drop on the other list or a drag called off.
    pub fn event(
        &mut self,
        cx: &mut Cx,
        event: &Event,
        (profile, installed): (Option<Rect>, Option<Rect>),
        entry: Option<&ModEntry>,
    ) -> Option<DragOut> {
        let target = |kind: ListKind| if kind == ListKind::Profile { profile } else { installed };
        match event {
            Event::Key(key) if key.vk == VK_ESCAPE && key.down && self.press.is_some() => {
                let was = self.dragging().is_some();
                self.end(cx);
                was.then_some(DragOut::Ended)
            }
            Event::Drag { phase: Phase::Move, x, y, .. } => {
                let press = self.press.as_mut()?;
                if !press.started && !past_threshold(press.at, (*x, *y)) {
                    return None;
                }
                let first = !std::mem::replace(&mut press.started, true);
                let from = press.from;
                if first {
                    self.ghost = entry.and_then(|entry| open_ghost(cx, entry, self.room));
                }
                if let Some(ghost) = &self.ghost {
                    place_ghost(cx, ghost.chip, (*x, *y));
                }
                let over = inside(target(other(from)), (*x, *y));
                let changed = first || over != self.over;
                self.over = over;
                changed.then_some(DragOut::Moved)
            }
            Event::Drag { phase: Phase::End, x, y, .. } => {
                let press = self.press.as_ref()?;
                let dropped = press.started && inside(target(other(press.from)), (*x, *y));
                let out = dropped.then_some(DragOut::Dropped { from: press.from });
                let was = press.started;
                self.end(cx);
                out.or(was.then_some(DragOut::Ended))
            }
            Event::Drag { phase: Phase::Cancel, .. } if self.press.is_some() => {
                let was = self.dragging().is_some();
                self.end(cx);
                was.then_some(DragOut::Ended)
            }
            _ => None,
        }
    }

    // Passes an event to the chip's thumbnail, telling whether it took it.
    pub fn ghost_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        self.ghost.as_mut().is_some_and(|ghost| ghost.thumb.event(cx, event))
    }

    // Refreshes the chip's thumbnail from the mod's latest entry.
    pub fn refresh(&mut self, cx: &mut Cx, entry: Option<&ModEntry>) {
        if let (Some(ghost), Some(entry)) = (self.ghost.as_mut(), entry) {
            ghost.thumb.set(cx, entry.thumbnail_url.as_deref(), false);
        }
    }

    // Ends the press or drag and removes the chip.
    pub fn end(&mut self, cx: &mut Cx) {
        self.press = None;
        self.over = false;
        let (Some(ghost), Some(scene)) = (self.ghost.take(), cx.scene()) else {
            return;
        };
        match ghost.layer {
            Some(layer) => layer::close_layer(scene, layer),
            None => scene.remove(ghost.chip),
        }
    }
}

// ------------ The Ghost ------------
// On a page it is a glass chip in its own layer; in the drawer it is the darker compact chip, planted in the
// full-window room the drawer lends, with a smaller thumbnail.

// Returns the chip's look, glass on a page and a darker box in the drawer.
fn chip_look(compact: bool) -> Content {
    if !compact {
        return Content::Glass(menu_panel());
    }
    let mut look = plate(ROOM_GHOST, Some((white(0.15), false)), 10.0);
    look.shadows = vec![SHADOW_2XL];
    Content::Box(look)
}

// Plants the chip with the mod's picture and name, in its own layer or the drawer's room.
fn open_ghost(cx: &mut Cx, entry: &ModEntry, room: Option<NodeId>) -> Option<Ghost> {
    let look = chip_look(room.is_some());
    let (layer, chip, name) = {
        let scene = cx.scene()?;
        let (layer, group) = match room {
            Some(room) => (None, room),
            None => {
                let (layer, group) = layer::open_layer(scene, Z_BANNER, Dismiss::default());
                scene.set_style(group, filled());
                scene.set_input(group, inert());
                (Some(layer), group)
            }
        };
        let chip = scene.add(group, look);
        let inset = Edges { top: Dim::Px(0.0), right: Dim::Auto, bottom: Dim::Auto, left: Dim::Px(0.0) };
        let widest = if room.is_some() { 260.0 } else { 280.0 };
        let style = Style {
            position: Position::Absolute,
            inset,
            max: (Dim::Px(widest), Dim::Auto),
            align: Align::Center,
            gap: (8.0, 0.0),
            padding: pad(13.0, 9.0),
            ..Style::default()
        };
        scene.set_style(chip, style);
        scene.set_input(chip, inert());
        (layer, chip, scene.add(chip, plain_text()))
    };
    let thumb = match room {
        Some(_) => Thumb::sized(cx, chip, entry.thumbnail_url.as_deref(), false, 28.0),
        None => Thumb::plant(cx, chip, entry.thumbnail_url.as_deref(), false),
    };
    let scene = cx.scene()?;
    scene.reorder(thumb.node, 0);
    let mut text = label(&entry.name, super::sans(12.5, 500), white(1.0));
    text.trim = Trim::Ellipsis;
    scene.set_content(name, Content::Text(text));
    scene.set_style(name, Style { min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    Some(Ghost { layer, chip, thumb })
}

// Moves the chip just below and right of the pointer.
fn place_ghost(cx: &mut Cx, chip: NodeId, (x, y): (f32, f32)) {
    if let Some(scene) = cx.scene() {
        scene.set(chip, Property::OffsetX, x + GHOST_OFFSET);
        scene.set(chip, Property::OffsetY, y + GHOST_OFFSET);
    }
}

// ------------ Rows ------------
// A draggable row takes the grab cursor and the kit's drag, and the closed hand while the pointer holds it; a row
// being carried fades to 40 %.

// Returns a row's input, with the grab cursor and drag only when it can be dragged.
pub fn drag_input(draggable: bool) -> Input {
    let cursor = if draggable { Cursor::Grab } else { Cursor::Default };
    Input { hit: Hit::Box, cursor, drag: draggable, ..Input::default() }
}

// Returns a draggable row's input, with the closed hand while it is held.
pub fn held_input(held: bool) -> Input {
    let cursor = if held { Cursor::Grabbing } else { Cursor::Grab };
    Input { cursor, ..drag_input(true) }
}

// Fades a row to 40 % while it is carried and back when it is not.
pub fn fade_dragged(scene: &mut Scene, node: NodeId, dragged: bool) {
    scene.animate(node, &[(Property::Opacity, if dragged { 0.4 } else { 1.0 })], assets::css(HOVER_MS));
}

// ------------ FPS Unlock Section ------------
// The frame rate unlock settings on the Mods page: the switch with its live status, and under it the target frame
// rate and a lower cap while tabbed out. A game unlocked through its own settings shows the switch alone.

const MIN_FPS: f64 = 30.0;
const MAX_FPS: f64 = 360.0;
const FPS_STEP: f64 = 10.0;
const BACKGROUND_PRESETS: [&str; 4] = ["off", "10", "30", "60"];
const PILL_HEIGHT: f32 = 23.0;

// ------------ Config Rules ------------
// What the live status says once the game starts, a change merged over the shown config, the target kept in range,
// the tabbed-out choice read from and written to the config, and the config remembered for the next open.

// Returns the status tag's text and whether it is red, or nothing while idle.
pub fn status_pill(state: FpsUnlockState) -> Option<(&'static str, bool)> {
    match state {
        FpsUnlockState::Launching => Some(("settings.fpsUnlock.status.launching", false)),
        FpsUnlockState::Attaching => Some(("settings.fpsUnlock.status.attaching", false)),
        FpsUnlockState::Locating => Some(("settings.fpsUnlock.status.locating", false)),
        FpsUnlockState::Ready => Some(("settings.fpsUnlock.status.ready", false)),
        FpsUnlockState::Failed => Some(("common.failed", true)),
        FpsUnlockState::Idle => None,
    }
}

// Applies the live status to the config, clearing the next-launch note once the unlock attaches.
pub fn heard(config: FpsUnlock, status: &FpsUnlockStatus) -> FpsUnlock {
    let attached = !matches!(status.state, FpsUnlockState::Idle | FpsUnlockState::Failed);
    let mut next = config;
    next.session.state = status.state;
    next.session.error = status.error.clone();
    if attached {
        next.applies_next_launch = false;
    }
    next
}

// Merges a change over the config, keeping every field it does not name.
pub fn patched(config: FpsUnlock, patch: &FpsUnlockPatch) -> FpsUnlock {
    FpsUnlock {
        enabled: patch.enabled.unwrap_or(config.enabled),
        target_fps: patch.target_fps.unwrap_or(config.target_fps),
        power_save: patch.power_save.unwrap_or(config.power_save),
        background_fps: patch.background_fps.unwrap_or(config.background_fps),
        ..config
    }
}

// Keeps a target frame rate between 30 and 360.
pub fn clamped_target(value: f64) -> f64 {
    value.clamp(MIN_FPS, MAX_FPS)
}

// Formats a number without a decimal point when it is whole.
pub fn whole(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        value.to_string()
    }
}

// Returns the tabbed-out choice for the config, off or the cap.
pub fn tabbed_value(config: &FpsUnlock) -> String {
    if config.power_save {
        whole(config.background_fps)
    } else {
        "off".to_string()
    }
}

// Turns a tabbed-out choice into the matching change, or nothing for an unknown value.
pub fn tabbed_patch(value: &str) -> Option<FpsUnlockPatch> {
    if value == "off" {
        return Some(FpsUnlockPatch { power_save: Some(false), ..FpsUnlockPatch::default() });
    }
    let fps = value.parse::<f64>().ok()?;
    Some(FpsUnlockPatch { power_save: Some(true), background_fps: Some(fps), ..FpsUnlockPatch::default() })
}

// Writes the config in the answer shape remembered for the next open.
pub fn remembered(config: &FpsUnlock) -> Value {
    json!({
        "success": true,
        "supported": config.supported,
        "fixedFps": config.fixed_fps,
        "enabled": config.enabled,
        "targetFps": config.target_fps,
        "powerSave": config.power_save,
        "backgroundFps": config.background_fps,
        "session": { "state": config.session.state.as_str(), "error": config.session.error },
        "appliesNextLaunch": config.applies_next_launch,
    })
}

// ------------ Status Pill ------------
// The small rounded tag beside the title while the game starts: accent for the steps, red when it failed.

struct Pill {
    node: NodeId,
    text: NodeId,
    drawn: (&'static str, bool),
}

// Returns the status tag's box and ink, red when it failed and accent otherwise.
fn pill_look(danger: bool) -> (BoxLook, peebify_ui::Color) {
    let (fill, line, ink) = if danger {
        (peebify_ui::Color { a: 0.14, ..RED }, peebify_ui::Color { a: 0.28, ..RED }, DANGER_SOFT)
    } else {
        (peebify_ui::Color { a: 0.14, ..ACCENT_B }, peebify_ui::Color { a: 0.28, ..ACCENT_B }, white(1.0))
    };
    let (fill, border) = (Fill::Solid(fill), Some(hairline(line)));
    let look = BoxLook { fill, border, radius: pill(PILL_HEIGHT), shadows: Vec::new() };
    (look, ink)
}

// Draws the status tag's box and its upper-case text.
fn dress_pill(scene: &mut Scene, pill: &Pill) {
    let (look, ink) = pill_look(pill.drawn.1);
    let mut text = label(&t(pill.drawn.0), super::sans(10.0, 500), ink);
    (text.upper, text.tracking_em) = (true, 0.08);
    scene.set_content(pill.node, Content::Box(look));
    scene.set_style(pill.node, Style { padding: pad(9.0, 4.0), shrink: 0.0, ..flow() });
    scene.set_content(pill.text, Content::Text(text));
}

// ------------ The Section ------------
// The config shows the last remembered answer until the fresh one is in, and the switch waits for either.
// A game without the unlock hides the whole section once its answer says so.

#[derive(Default)]
struct Inbox {
    fetched: Option<FpsUnlock>,
    applies: Option<bool>,
}

pub struct FpsUnlockSection {
    pub node: NodeId,
    heading: GroupLabel,
    group: GroupBox,
    card: SettingCard,
    toggle: Toggle,
    pill: Option<Pill>,
    fold: Fold,
    failure_slot: NodeId,
    failure: Option<NodeId>,
    next_slot: NodeId,
    next: Option<NodeId>,
    cap: SettingCard,
    slider: Slider,
    tabbed: SettingCard,
    presets: SegmentedControl,
    id: GameId,
    loaded: Option<FpsUnlock>,
    inbox: Rc<RefCell<Inbox>>,
    heard: Option<FpsUnlockStatus>,
    running: bool,
    drawn: bool,
}

// Adds a column node to the scene.
fn fps_column(scene: &mut Scene, parent: NodeId, content: Content) -> NodeId {
    let node = scene.add(parent, content);
    scene.set_style(node, Style { direction: Direction::Column, ..flow() });
    node
}

// Adds a column node, or hands back the parent when there is no scene.
fn group_of(cx: &mut Cx, parent: NodeId, content: Content) -> NodeId {
    cx.scene().map_or(parent, |scene| fps_column(scene, parent, content))
}

// Returns the section's style, taking no room when hidden.
fn section_style(hidden: bool) -> Style {
    let display = if hidden { Display::None } else { Display::Flex };
    let margin = Edges { top: Dim::Px(24.0), ..Edges::all(Dim::Px(0.0)) };
    Style { display, direction: Direction::Column, margin, ..flow() }
}

// Returns a setting card's 18 px icon.
fn tile(shape: &'static [&'static str]) -> Option<Icon> {
    Some(Icon { shape, size: 18.0, spin: false })
}

// Returns the tabbed-out cap choices, with off shown as no cap.
fn preset_options() -> Vec<(String, String)> {
    let shown = |value: &str| if value == "off" { t("settings.fpsUnlock.noCap") } else { value.to_string() };
    BACKGROUND_PRESETS.iter().map(|value| (value.to_string(), shown(value))).collect()
}

impl FpsUnlockSection {
    // Plants the FPS unlock section for a game and asks for its config.
    pub fn plant(cx: &mut Cx, parent: NodeId, id: GameId) -> FpsUnlockSection {
        let node = group_of(cx, parent, Content::Group);
        let heading = GroupLabel::plant(cx, node, LabelProps::default());
        let group = GroupBox::plant(cx, node, BoxProps::default());
        let card = SettingCard::plant(cx, group.node, CardProps::default());
        let toggle = Toggle::plant(cx, card.control, ToggleProps::default());
        let fold = match cx.scene() {
            Some(scene) => Fold::plant(scene, group.node),
            None => Fold::empty(group.node),
        };
        let inner = group_of(cx, fold.body, Content::Box(plate(black(0.14), None, 0.0)));
        let failure_slot = group_of(cx, inner, Content::Group);
        let next_slot = group_of(cx, inner, Content::Group);
        let cap = SettingCard::plant(cx, inner, CardProps::default());
        let slider = Slider::plant(cx, cap.control, SliderProps::default());
        let tabbed = SettingCard::plant(cx, inner, CardProps::default());
        let presets = SegmentedControl::plant(cx, tabbed.control, SegmentProps::default());
        let heard = cx.stores.games.fps_unlock.get(&id).cloned();
        let running = cx.stores.games.running.contains(&id);
        let mut section = FpsUnlockSection {
            node,
            heading,
            group,
            card,
            toggle,
            pill: None,
            fold,
            failure_slot,
            failure: None,
            next_slot,
            next: None,
            cap,
            slider,
            tabbed,
            presets,
            id,
            loaded: None,
            inbox: Rc::new(RefCell::new(Inbox::default())),
            heard,
            running,
            drawn: false,
        };
        section.fetch(cx);
        section.draw(cx);
        section
    }

    // Keeps a section planted for the game on screen when it has the unlock, and none otherwise.
    pub fn place(cx: &mut Cx, slot: NodeId, held: &mut Option<FpsUnlockSection>, shown: GameId) {
        let wanted = game(shown).fps_unlock.then_some(shown);
        match held.as_mut() {
            Some(section) if Some(section.id) == wanted => section.update(cx),
            _ => {
                if let Some(old) = held.take() {
                    old.remove(cx);
                }
                *held = wanted.map(|id| FpsUnlockSection::plant(cx, slot, id));
            }
        }
    }

    // Takes in fetched answers, live status and a game stop, then redraws.
    pub fn update(&mut self, cx: &mut Cx) {
        let inbox = std::mem::take(&mut *self.inbox.borrow_mut());
        if let Some(fetched) = inbox.fetched {
            self.loaded = Some(fetched);
        }
        if let Some(applies) = inbox.applies {
            self.change(cx, |config| FpsUnlock { applies_next_launch: applies, ..config });
        }
        let status = cx.stores.games.fps_unlock.get(&self.id).cloned();
        if status != self.heard {
            self.heard = status.clone();
            if let Some(status) = status {
                self.change(cx, |config| heard(config, &status));
            }
        }
        let running = cx.stores.games.running.contains(&self.id);
        if self.running && !running {
            self.change(cx, |config| FpsUnlock { applies_next_launch: false, ..config });
        }
        self.running = running;
        self.draw(cx);
    }

    // Saves switch, slider and tabbed-out changes, telling whether it took the event.
    pub fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut took = false;
        self.fold.event(cx, event);
        if let Some(on) = self.toggle.event(cx, event) {
            self.save(cx, FpsUnlockPatch { enabled: Some(on), ..FpsUnlockPatch::default() });
            took = true;
        }
        match self.slider.event(cx, event) {
            Some(SliderOut::Commit(value)) => {
                self.set_target(cx, f64::from(value));
                took = true;
            }
            Some(SliderOut::Draft(_)) => took = true,
            None => {}
        }
        if let Some(patch) = self.presets.event(cx, event).as_deref().and_then(tabbed_patch) {
            self.save(cx, patch);
            took = true;
        }
        took
    }

    // Removes the section and its controls from the scene.
    pub fn remove(mut self, cx: &mut Cx) {
        self.fold.stop(cx);
        self.toggle.remove(cx);
        self.slider.remove(cx);
        self.presets.remove(cx);
        self.cap.remove(cx);
        self.tabbed.remove(cx);
        self.card.remove(cx);
        self.heading.remove(cx);
        self.group.remove(cx);
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }

    // Returns the config to show, the fresh one or else the last remembered answer.
    fn shown(&self, cx: &mut Cx) -> Option<FpsUnlock> {
        self.loaded.clone().or_else(|| recall(cx.ui, &reads::fps_unlock(self.id)).map(parse))
    }

    // Changes the shown config, doing nothing until one is known.
    fn change(&mut self, cx: &mut Cx, change: impl FnOnce(FpsUnlock) -> FpsUnlock) {
        if let Some(base) = self.shown(cx) {
            self.loaded = Some(change(base));
        }
    }

    // Asks for the game's config and posts the answer to the section's inbox.
    fn fetch(&self, cx: &mut Cx) {
        let inbox = Rc::downgrade(&self.inbox);
        fetch_remembered(cx, &reads::fps_unlock(self.id), move |cx, _, answer| {
            if let (Some(inbox), Some(answer)) = (Weak::upgrade(&inbox), answer) {
                inbox.borrow_mut().fetched = Some(parse(&answer));
                cx.stores.changed.insert(Changed::FPS);
            }
        });
    }

    // Shows a change at once, remembers it and sends it, taking the next-launch reply later.
    fn save(&mut self, cx: &mut Cx, patch: FpsUnlockPatch) {
        let shown = self.shown(cx);
        self.change(cx, |config| patched(config, &patch));
        if let Some(shown) = shown {
            remember_answer(cx.ui, &reads::fps_unlock(self.id), remembered(&patched(shown, &patch)));
        }
        let inbox = Rc::downgrade(&self.inbox);
        set_fps_unlock(cx, self.id, &patch, move |cx, _, applies| {
            if let (Some(inbox), Some(applies)) = (Weak::upgrade(&inbox), applies) {
                inbox.borrow_mut().applies = Some(applies);
                cx.stores.changed.insert(Changed::FPS);
            }
        });
        self.draw(cx);
    }

    // Saves a new target frame rate when it differs from the current one.
    fn set_target(&mut self, cx: &mut Cx, value: f64) {
        let clamped = clamped_target(value);
        let config = self.shown(cx).filter(|config| config.supported);
        if config.is_some_and(|config| config.target_fps != clamped) {
            self.save(cx, FpsUnlockPatch { target_fps: Some(clamped), ..FpsUnlockPatch::default() });
        }
    }

    // Draws the switch, status tag, notes, slider and tabbed-out cap from the shown config.
    fn draw(&mut self, cx: &mut Cx) {
        let shown = self.shown(cx);
        let ready = shown.is_some();
        let config = shown.filter(|config| config.supported);
        let enabled = config.as_ref().is_some_and(|config| config.enabled);
        let name = game(self.id).name;
        let title = t("settings.fpsUnlock.title");
        if let Some(scene) = cx.scene() {
            scene.set_style(self.node, section_style(ready && config.is_none()));
        }
        self.heading.set(cx, LabelProps { label: t("settings.groups.fpsUnlock"), ..LabelProps::default() });
        let fixed = config.as_ref().and_then(|config| config.fixed_fps);
        let description = match fixed {
            Some(fps) => {
                let vars = [("game", Arg::Text(name.to_string())), ("fps", Arg::Text(whole(fps)))];
                tv("settings.fpsUnlock.settingDescription", &vars)
            }
            None => tv("settings.fpsUnlock.description", &[("game", Arg::Text(name.to_string()))]),
        };
        let (icon, description) = (tile(GAUGE), Some(description));
        self.card.set(cx, CardProps { title: title.clone(), description, icon, ..CardProps::default() });
        self.toggle.set(cx, ToggleProps { checked: enabled, disabled: !ready, aria: Some(title), compact: false });
        let pill = config.as_ref().and_then(|config| status_pill(config.session.state));
        self.draw_pill(cx, pill);
        let open = enabled && fixed.is_none();
        match (self.drawn, open) {
            (true, _) => self.fold.go(cx, open),
            (false, true) => self.fold.set_now(cx, true),
            (false, false) => {}
        }
        self.drawn = true;
        let failure = config
            .as_ref()
            .filter(|config| config.session.state == FpsUnlockState::Failed)
            .and_then(|config| config.session.error.clone())
            .filter(|error| !error.is_empty());
        let next = config
            .as_ref()
            .filter(|config| config.applies_next_launch)
            .map(|_| tv("settings.fpsUnlock.nextLaunch", &[("game", Arg::Text(name.to_string()))]));
        if let Some(scene) = cx.scene() {
            line(scene, self.failure_slot, &mut self.failure, failure.map(|text| (text, DANGER_SOFT)));
            line(scene, self.next_slot, &mut self.next, next.map(|text| (text, white(0.55))));
        }
        let fallback = FpsUnlock::default();
        let values = config.as_ref().unwrap_or(&fallback);
        let cap_title = t("settings.fpsUnlock.capTitle");
        let cap = CardProps {
            title: cap_title.clone(),
            description: Some(t("settings.fpsUnlock.capDescription")),
            icon: tile(TARGET),
            disabled: !ready,
            ..CardProps::default()
        };
        self.cap.set(cx, cap);
        let slider = SliderProps {
            min: MIN_FPS as f32,
            max: MAX_FPS as f32,
            step: FPS_STEP as f32,
            value: values.target_fps as f32,
            unit: t("settings.fpsUnlock.fpsUnit"),
            ticks: vec![whole(MIN_FPS), whole(MAX_FPS)],
            disabled: false,
            aria: Some(cap_title),
            compact: false,
        };
        self.slider.set(cx, slider);
        let tabbed = CardProps {
            title: t("settings.fpsUnlock.tabbedOut"),
            description: Some(t("settings.fpsUnlock.tabbedOutDescription")),
            icon: tile(MONITOR_OFF),
            disabled: !ready,
            ..CardProps::default()
        };
        self.tabbed.set(cx, tabbed);
        let presets = SegmentProps {
            options: preset_options(),
            value: tabbed_value(values),
            aria: Some(t("settings.fpsUnlock.tabbedOutAria")),
            ..SegmentProps::default()
        };
        self.presets.set(cx, presets);
    }

    // Adds, updates or removes the status tag beside the title.
    fn draw_pill(&mut self, cx: &mut Cx, wanted: Option<(&'static str, bool)>) {
        let badge = self.card.badge;
        let Some(scene) = cx.scene() else {
            return;
        };
        match (wanted, self.pill.as_mut()) {
            (Some(drawn), Some(pill)) => {
                pill.drawn = drawn;
                dress_pill(scene, pill);
            }
            (Some(drawn), None) => {
                let node = scene.add(badge, Content::Box(BoxLook::default()));
                let text = scene.add(node, plain_text());
                scene.set_style(text, flow());
                let pill = Pill { node, text, drawn };
                dress_pill(scene, &pill);
                self.pill = Some(pill);
            }
            (None, _) => {
                if let Some(pill) = self.pill.take() {
                    scene.remove(pill.node);
                }
            }
        }
    }
}

// Shows, updates or removes a wrapped note line in its slot.
fn line(scene: &mut Scene, slot: NodeId, at: &mut Option<NodeId>, wanted: Option<(String, peebify_ui::Color)>) {
    match (wanted, *at) {
        (Some((text, color)), node) => {
            let node = node.unwrap_or_else(|| {
                let node = scene.add(slot, plain_text());
                scene.set_style(node, Style { padding: pad(20.0, 12.0), ..flow() });
                node
            });
            let mut look = label(&text, super::sans(12.5, 400), color);
            (look.line_height, look.wrap) = (super::LEADING_SNUG, Some(100_000.0));
            scene.set_content(node, Content::Text(look));
            *at = Some(node);
        }
        (None, Some(node)) => {
            scene.remove(node);
            *at = None;
        }
        (None, None) => {}
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use peebify_ui::look::Fill;

    use crate::views::ipc::{FpsSession, ModFailure, ProfileMod};

    use super::*;

    // ------------ Mods Opt-In Tests ------------
    // The button lifts its shadow on hover and drops it while pressed, the eyebrow lines are small capitals, and the
    // pitch stops at its measure.

    #[test]
    fn the_button_raises_its_shadow_on_hover_dips_it_when_pressed_and_keeps_its_corners() {
        assert_eq!(button_look(false).shadows, vec![START]);
        assert_eq!(button_look(true).shadows, START_RAISED.to_vec());
        assert_eq!(button_look(true).radius, Corners::all(BUTTON_RADIUS));
        assert_eq!(button_look(false).fill, Fill::Solid(white(1.0)));
        let states = button_states();
        assert_eq!(states.hover, Some(Content::Box(button_look(true))));
        let pressed = BoxLook { shadows: vec![START_PRESSED], ..button_look(false) };
        assert_eq!((states.press, states.press_scale), (Some(Content::Box(pressed)), Some(BUTTON_PRESS)));
    }

    #[test]
    fn eyebrows_are_small_spaced_capitals_and_the_pitch_wraps_at_its_measure() {
        let badge = look_of(eyebrow("mods.page.off.badge", white(0.75)), 7.0);
        assert!(badge.upper && badge.tracking_em == 0.08 && badge.font.size == 10.0);
        let pitch = Words {
            measure: Some(BODY_MEASURE),
            ..words("mods.page.off.body", super::super::sans(14.0, 400), white(0.8), LineHeight::Times(1.5))
        };
        assert_eq!(look_of(pitch, 8.0).wrap, Some(400.0));
        assert_eq!(FEATURES.len(), 2);
    }

    // ------------ Game Picker Grid Tests ------------
    // The column count GamePickerGrid.tsx works out, the tile borders shared with first run, the status tones and the
    // name each tile shows.

    #[test]
    fn rows_hold_at_most_six_tiles_and_split_as_evenly_as_they_can() {
        let cases = [(0, 1), (1, 1), (3, 3), (6, 6), (7, 4), (8, 4), (12, 6), (13, 5), (16, 6), (18, 6), (19, 5)];
        for (count, columns) in cases {
            assert_eq!(columns_for(count), columns, "{count} games");
        }
    }

    #[test]
    fn the_picked_tile_has_the_accent_hairline_and_the_others_brighten_on_hover() {
        let line = |look: &BoxLook| look.border.map(|border| (border.color, border.width));
        let (on, on_hover) = tile_border(true);
        assert_eq!(line(&on), Some((Color { r: 212, g: 212, b: 216, a: 0.55 }, 1.0)));
        assert_eq!((on.fill.clone(), on_hover), (Fill::Solid(CLEAR), on.clone()));
        let (off, off_hover) = tile_border(false);
        assert_eq!((off.fill.clone(), line(&off)), (Fill::Solid(white(0.03)), Some((white(0.08), 1.0))));
        assert_eq!((off_hover.fill.clone(), line(&off_hover)), (Fill::Solid(white(0.06)), Some((white(0.2), 1.0))));
        assert_eq!(off_hover.radius, Corners::all(9.0));
        let (picked, picked_hover) = tile_looks(true);
        assert_eq!((picked.fill, picked_hover.fill), (Fill::Solid(white(0.07)), Fill::Solid(white(0.07))));
        assert_eq!(tile_looks(false), tile_border(false));
    }

    #[test]
    fn a_status_line_is_green_when_on_and_soft_white_otherwise() {
        assert_eq!(PickerTone::On.color(), Color { r: 94, g: 233, b: 181, a: 0.8 });
        assert_eq!(PickerTone::Off.color(), white(0.55));
        assert_eq!(Subtitle::default().tone, PickerTone::Off);
    }

    #[test]
    fn every_game_shows_unless_some_are_given_and_tiles_use_the_short_name() {
        assert_eq!(GamePickerProps::default().games(), GameId::BASE.to_vec());
        let some = GamePickerProps { ids: Some(vec![GameId::Zzz, GameId::Wuwa]), ..GamePickerProps::default() };
        assert_eq!(some.games(), vec![GameId::Zzz, GameId::Wuwa]);
        assert_eq!(short_name(GameId::Wuwa), "WW");
        for id in GameId::ALL {
            assert!(!short_name(id).is_empty());
        }
    }

    // ------------ Mod Progress Row Tests ------------
    // Only this game's install shows, and its percent stays in range.

    fn progress(game: &str, percentage: f64) -> ModProgress {
        ModProgress {
            game_id: game.to_string(),
            message: "Installing".to_string(),
            percentage,
            done: false,
            failed: false,
        }
    }

    #[test]
    fn only_this_games_install_shows_and_its_percent_stays_in_range() {
        assert_eq!(shown_progress(None, "wuwa"), None);
        assert_eq!(shown_progress(Some(&progress("zzz", 40.0)), "wuwa"), None);
        assert_eq!(shown_progress(Some(&progress("wuwa", 40.5)), "wuwa"), Some(("Installing", 40.5)));
        assert_eq!(shown_progress(Some(&progress("wuwa", 140.0)), "wuwa"), Some(("Installing", 100.0)));
        assert_eq!(shown_progress(Some(&progress("wuwa", -3.0)), "wuwa"), Some(("Installing", 0.0)));
        assert_eq!(shown_progress(Some(&progress("wuwa", f64::NAN)), "wuwa"), Some(("Installing", 0.0)));
        let card = card();
        assert_eq!((card.padding.left, card.padding.top, card.margin.bottom), (17.0, 13.0, Dim::Px(16.0)));
        assert_eq!(hidden().display, Display::None);
    }

    // ------------ Mods Library Tests ------------
    // The rescan summary's wording, which dropped files count as mods, and which updates the Library lists.

    fn entry(id: &str, name: &str, folder: &str, enabled: bool) -> ModEntry {
        ModEntry {
            mod_id: id.to_string(),
            name: name.to_string(),
            folder_name: folder.to_string(),
            enabled,
            ..ModEntry::default()
        }
    }

    #[test]
    fn a_rescan_with_no_changes_says_nothing() {
        let list = vec![entry("a", "Hat", "hat", true)];
        assert_eq!(rescan_summary(&list, &list), None);
    }

    #[test]
    fn one_change_is_said_alone_and_several_are_joined_with_and() {
        let before = vec![entry("a", "Hat", "hat", true), entry("b", "Coat", "coat", true)];
        let mut added = before.clone();
        added.push(entry("c", "Bow", "bow", true));
        assert_eq!(rescan_summary(&before, &added).as_deref(), Some("1 new mod"));
        let after =
            vec![entry("a", "Cap", "hat", false), entry("c", "Bow", "bow", true), entry("d", "Axe", "axe", true)];
        let said = "2 new mods, 1 mod gone, 1 switched on or off and 1 renamed";
        assert_eq!(rescan_summary(&before, &after).as_deref(), Some(said));
    }

    #[test]
    fn only_zip_7z_and_rar_files_are_imported() {
        assert!(is_archive("C:\\Mods\\Hat.ZIP") && is_archive("a.7z") && is_archive("b.rar"));
        assert!(!is_archive("c.txt") && !is_archive("zip"));
    }

    #[test]
    fn updates_list_only_this_games_installed_mods() {
        let update = |id: &str| ModUpdate { mod_id: id.to_string(), ..ModUpdate::default() };
        let mods = vec![entry("a", "Hat", "hat", true)];
        let listed = updates_for(&[update("a"), update("gone")], true, &mods);
        assert_eq!(listed.iter().map(|u| u.mod_id.as_str()).collect::<Vec<_>>(), ["a"]);
        assert!(updates_for(&[update("a")], false, &mods).is_empty());
    }

    // ------------ Mod Profiles Tests ------------
    // The notice after applying a profile: what changed, the note while mods are off, and the failures.

    fn folders(n: usize) -> Vec<ProfileMod> {
        (0..n).map(|i| ProfileMod { folder_name: format!("m{i}") }).collect()
    }

    #[test]
    fn the_notice_lists_what_changed_or_says_nothing_needed() {
        let result = ApplyProfileResult { enabled: folders(2), disabled: folders(1), ..ApplyProfileResult::default() };
        let (kind, title, text) = apply_notice(&result, true, "Raid");
        assert_eq!(kind, NotifType::Success);
        assert_eq!(title, tv("mods.profiles.switchedTo", &[("name", Arg::Text("Raid".into()))]));
        assert_eq!(text, "2 on, 1 off");
        let (_, title, text) = apply_notice(&ApplyProfileResult::default(), true, "Raid");
        assert_eq!(title, tv("mods.profiles.alreadyApplied", &[("name", Arg::Text("Raid".into()))]));
        assert_eq!(text, t("mods.profiles.nothingNeeded"));
    }

    #[test]
    fn with_mods_off_the_notice_adds_the_note_and_failures_replace_the_summary() {
        let (_, _, text) = apply_notice(&ApplyProfileResult::default(), false, "Raid");
        assert_eq!(text, t("mods.profiles.offNote"));
        let result = ApplyProfileResult { missing: vec!["x".to_string()], ..ApplyProfileResult::default() };
        let (_, _, text) = apply_notice(&result, false, "Raid");
        assert_eq!(text, format!("1 no longer installed. {}", t("mods.profiles.offNote")));
        let failed = vec![ModFailure { folder_name: "Hat".to_string(), error: "Locked".to_string() }];
        let result = ApplyProfileResult { enabled: folders(1), failed, ..ApplyProfileResult::default() };
        let (kind, _, text) = apply_notice(&result, true, "Raid");
        assert_eq!((kind, text.as_str()), (NotifType::Warning, "Hat: Locked"));
    }

    // ------------ FPS Unlock Section Tests ------------
    // The status tags, what the live status and a change do to the config, the target range, the tabbed-out choice both
    // ways, and a remembered config reading back as itself.

    fn config() -> FpsUnlock {
        FpsUnlock { supported: true, enabled: true, applies_next_launch: true, ..FpsUnlock::default() }
    }

    fn status(state: FpsUnlockState, error: Option<&str>) -> FpsUnlockStatus {
        FpsUnlockStatus { game_id: "genshin".to_string(), state, error: error.map(str::to_string) }
    }

    #[test]
    fn the_steps_show_an_accent_tag_a_failure_a_red_one_and_idle_none() {
        assert_eq!(status_pill(FpsUnlockState::Ready), Some(("settings.fpsUnlock.status.ready", false)));
        assert_eq!(status_pill(FpsUnlockState::Locating), Some(("settings.fpsUnlock.status.locating", false)));
        assert_eq!(status_pill(FpsUnlockState::Failed), Some(("common.failed", true)));
        assert_eq!(status_pill(FpsUnlockState::Idle), None);
    }

    #[test]
    fn an_attached_status_clears_the_next_launch_note_and_a_failure_keeps_it() {
        let attached = heard(config(), &status(FpsUnlockState::Attaching, None));
        assert_eq!((attached.session.state, attached.applies_next_launch), (FpsUnlockState::Attaching, false));
        let failed = heard(config(), &status(FpsUnlockState::Failed, Some("No access.")));
        assert_eq!(failed.session, FpsSession { state: FpsUnlockState::Failed, error: Some("No access.".to_string()) });
        assert!(failed.applies_next_launch);
        assert!(heard(config(), &status(FpsUnlockState::Idle, None)).applies_next_launch);
    }

    #[test]
    fn a_change_merges_only_the_fields_it_names() {
        let patch = FpsUnlockPatch { target_fps: Some(144.0), ..FpsUnlockPatch::default() };
        let next = patched(config(), &patch);
        assert_eq!((next.target_fps, next.enabled, next.background_fps), (144.0, true, 30.0));
        assert_eq!(clamped_target(10.0), 30.0);
        assert_eq!(clamped_target(500.0), 360.0);
        assert_eq!(clamped_target(144.0), 144.0);
    }

    #[test]
    fn the_tabbed_out_choice_reads_off_or_the_cap_and_writes_the_matching_change() {
        let mut shown = config();
        assert_eq!(tabbed_value(&shown), "off");
        shown.power_save = true;
        shown.background_fps = 10.0;
        assert_eq!(tabbed_value(&shown), "10");
        assert_eq!(tabbed_patch("off"), Some(FpsUnlockPatch { power_save: Some(false), ..FpsUnlockPatch::default() }));
        let capped = tabbed_patch("60").map(|patch| (patch.power_save, patch.background_fps));
        assert_eq!(capped, Some((Some(true), Some(60.0))));
        assert_eq!(tabbed_patch("fast"), None);
        assert_eq!((whole(360.0), whole(2.5)), ("360".to_string(), "2.5".to_string()));
        let options = preset_options();
        assert_eq!(options.iter().map(|(value, _)| value.as_str()).collect::<Vec<_>>(), BACKGROUND_PRESETS);
    }

    #[test]
    fn a_remembered_config_reads_back_as_itself() {
        let mut shown = config();
        shown.session = FpsSession { state: FpsUnlockState::Failed, error: Some("Denied.".to_string()) };
        shown.target_fps = 165.0;
        shown.fixed_fps = Some(120.0);
        assert_eq!(parse::<FpsUnlock>(&remembered(&shown)), shown);
    }

    #[test]
    fn a_section_hidden_for_an_unsupported_game_takes_no_room() {
        assert_eq!(section_style(true).display, Display::None);
        assert_eq!(section_style(false).margin.top, Dim::Px(24.0));
        assert_eq!(pill_look(true).1, DANGER_SOFT);
        assert_eq!(pill_look(false).0.radius, pill(PILL_HEIGHT));
    }
}

#[cfg(test)]
mod lists_tests {
    use crate::views::ipc::ModSource;

    use super::*;

    // ------------ Mod Row Parts Tests ------------
    // The meta line, name order, the profile shown and its members, the editor's commit, the section tones and the
    // compact section outline.

    fn entry(id: &str, name: &str) -> ModEntry {
        ModEntry { mod_id: id.to_string(), name: name.to_string(), ..ModEntry::default() }
    }

    fn profile(id: &str, name: &str, mods: &[&str]) -> ModProfile {
        ModProfile {
            id: id.to_string(),
            name: name.to_string(),
            mod_ids: mods.iter().map(|m| m.to_string()).collect(),
            ..ModProfile::default()
        }
    }

    #[test]
    fn the_meta_line_names_the_source_then_version_and_size() {
        let mut mod_entry = entry("a", "Hat");
        mod_entry.source = ModSource { kind: ModSourceKind::Gamebanana, ..ModSource::default() };
        assert_eq!(meta_line(&mod_entry), "GameBanana");
        mod_entry.version = Some("1.2".to_string());
        mod_entry.size_bytes = Some(0.0);
        assert_eq!(meta_line(&mod_entry), "GameBanana, v1.2");
        mod_entry.size_bytes = Some(2048.0);
        assert_eq!(meta_line(&mod_entry), format!("GameBanana, v1.2, {}", fmt_bytes(2048.0)));
        assert_eq!(meta_line(&entry("b", "Coat")), "Imported");
    }

    #[test]
    fn names_sort_without_case_and_lowercase_first_on_a_tie() {
        let sorted = by_name(&[entry("1", "beta"), entry("2", "Alpha"), entry("3", "alpha")]);
        let names: Vec<&str> = sorted.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["alpha", "Alpha", "beta"]);
        let accented = by_name(&[entry("1", "fox"), entry("2", "école"), entry("3", "eagle")]);
        let names: Vec<&str> = accented.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["eagle", "école", "fox"]);
    }

    #[test]
    fn the_shown_profile_is_the_picked_one_else_the_active_one() {
        let profiles = vec![profile("p1", "Main", &[]), profile("p2", "Alt", &[])];
        assert_eq!(selected_profile(&profiles, Some("p2"), "p1").map(|p| p.id.as_str()), Some("p2"));
        assert_eq!(selected_profile(&profiles, Some("gone"), "p1").map(|p| p.id.as_str()), Some("p1"));
        assert_eq!(selected_profile(&profiles, None, "p9"), None);
    }

    #[test]
    fn members_are_the_profiles_installed_mods_by_name_and_the_search_narrows_them() {
        let mods = vec![entry("a", "Zed"), entry("b", "Bow"), entry("c", "Cap")];
        let shown = profile("p", "Main", &["a", "b", "x"]);
        let found = profile_members(&mods, Some(&shown), "");
        assert_eq!(found.members.iter().map(|m| m.mod_id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        assert!(found.in_profile.contains("x"));
        let narrowed = profile_members(&mods, Some(&shown), "ze");
        assert_eq!(narrowed.shown.len(), 1);
        assert!(profile_members(&mods, None, "").members.is_empty());
    }

    #[test]
    fn a_commit_creates_renames_or_does_nothing() {
        let main = profile("p1", "Main", &[]);
        assert_eq!(commit_of(Some(EditMode::New), "  Raid ", None), Commit::Create("Raid".to_string()));
        assert_eq!(commit_of(Some(EditMode::New), "   ", None), Commit::Nothing);
        let renamed = Commit::Rename { profile_id: "p1".to_string(), name: "Raid".to_string() };
        assert_eq!(commit_of(Some(EditMode::Rename), "Raid", Some(&main)), renamed);
        assert_eq!(commit_of(Some(EditMode::Rename), "Main", Some(&main)), Commit::Nothing);
        assert_eq!(commit_of(Some(EditMode::Rename), "Raid", None), Commit::Nothing);
        assert_eq!(commit_of(None, "Raid", Some(&main)), Commit::Nothing);
    }

    #[test]
    fn tones_light_the_target_and_the_compact_outline_keeps_its_side_bleed() {
        assert_eq!((tone(false, true), tone(true, false), tone(true, true)), (Tone::Rest, Tone::Armed, Tone::Over));
        assert_eq!(tone_look(Tone::Armed).1, Color { a: 0.5, ..ACCENT_B });
        assert_eq!(tone_look(Tone::Over).0, Color { a: 0.1, ..ACCENT_B });
        assert_eq!((layers_lit(None), layers_lit(Some(Tone::Rest))), ((0.0, 0.0), (0.0, 0.0)));
        assert_eq!((layers_lit(Some(Tone::Armed)), layers_lit(Some(Tone::Over))), ((1.0, 0.0), (1.0, 1.0)));
        assert_eq!(square_ink(true), Ink::fixed(DANGER_SOFT));
        let (margin, padding, radius) = outline(true);
        assert_eq!(
            (margin.left, margin.top, padding.top, padding.bottom, radius),
            (Dim::Px(-8.0), Dim::Px(0.0), 5.0, 9.0, 12.0)
        );
        assert_eq!(outline(false).2, RADIUS_UI);
        assert!(matches!(stripes(), Fill::Stripes { angle, .. } if angle == 135.0));
    }

    // ------------ Dragging Between Mod Lists Tests ------------
    // The drag threshold, the drop test, the list a drag goes to and the held row's cursor.

    #[test]
    fn a_drag_starts_past_six_pixels_and_drops_inside_the_other_list() {
        assert!(!past_threshold((10.0, 10.0), (13.0, 14.0)));
        assert!(past_threshold((10.0, 10.0), (16.0, 10.0)));
        let rect = Some(Rect { x: 0.0, y: 100.0, w: 200.0, h: 50.0 });
        assert!(inside(rect, (200.0, 150.0)) && !inside(rect, (201.0, 120.0)) && !inside(None, (0.0, 0.0)));
        assert_eq!((other(ListKind::Profile), other(ListKind::Installed)), (ListKind::Installed, ListKind::Profile));
    }

    #[test]
    fn a_new_drag_is_pressed_but_not_dragging_until_it_moves() {
        let mut drag = ModDrag::default();
        drag.start("m1", ListKind::Installed, (4.0, 4.0));
        assert_eq!((drag.pressed(), drag.dragging(), drag.over()), (Some("m1"), None, false));
        assert_eq!(drag.room, None);
    }

    #[test]
    fn a_held_row_shows_the_closed_hand_and_keeps_its_drag() {
        assert_eq!((held_input(true).cursor, held_input(false).cursor), (Cursor::Grabbing, Cursor::Grab));
        assert!(held_input(true).drag && held_input(false).drag);
        assert_eq!(drag_input(false).cursor, Cursor::Default);
    }
}

#[cfg(test)]
mod page_tests {
    use std::collections::HashMap;

    use crate::views::ipc::ModSupportedGame;

    use super::{millis_props, opt_in_games, picker_props, OptInGame, *};

    // ------------ Mods Page Tests ------------
    // The loader label, the setup line, each picker status, which loader rows draw, the face and the view the switch
    // shows, the switch's options, the games the picker lists, and when opening the page reads nothing again.

    fn status() -> ModsStatus {
        let supported = |id: &str, installed: bool, enabled: bool, banana: Option<f64>| ModSupportedGame {
            id: id.to_string(),
            variant: "wwmi".to_string(),
            game_banana_id: banana,
            installed,
            enabled,
        };
        ModsStatus {
            supports_mods: true,
            variant: Some("wwmi".to_string()),
            versions: HashMap::from([("wwmi".to_string(), "0.9.1".to_string())]),
            supported_games: vec![
                supported("wuwa", true, true, Some(20357.0)),
                supported("zzz", true, false, None),
                supported("hsr", false, false, None),
            ],
            ..ModsStatus::default()
        }
    }

    #[test]
    fn the_loader_label_carries_its_version_when_known() {
        assert_eq!(version_label(&status()), "WWMI 0.9.1");
        let unversioned = ModsStatus { versions: HashMap::new(), ..status() };
        assert_eq!(version_label(&unversioned), "WWMI");
        assert_eq!(version_label(&ModsStatus::default()), "XXMI");
        assert_eq!(version_variant(&ModsStatus::default()), "XXMI");
    }

    #[test]
    fn the_setup_line_follows_the_tools_and_the_game_switch() {
        let missing = ModsStatus { toolchain_installed: false, ..status() };
        assert_eq!(setup_summary(&missing, "Wuthering Waves"), t("mods.page.setup.summaryNotInstalled"));
        let installing = ModsStatus { tools_installing: true, ..missing };
        assert_eq!(setup_summary(&installing, "Wuthering Waves"), t("mods.page.setup.summaryInstalling"));
        let on = ModsStatus { toolchain_installed: true, game_enabled: true, ..status() };
        let vars =
            [("version", Arg::Text("WWMI 0.9.1".to_string())), ("game", Arg::Text("Wuthering Waves".to_string()))];
        assert_eq!(setup_summary(&on, "Wuthering Waves"), tv("mods.page.setup.summaryOn", &vars));
        let off = ModsStatus { game_enabled: false, ..on };
        assert_eq!(setup_summary(&off, "Wuthering Waves"), tv("mods.page.setup.summaryOff", &vars));
    }

    #[test]
    fn each_picker_tile_says_where_its_loader_stands() {
        let variant = [("variant", Arg::Text("WWMI".to_string()))];
        assert_eq!(
            picker_subtitle(&status(), GameId::Wuwa),
            Subtitle { text: tv("mods.page.picker.on", &variant), tone: PickerTone::On }
        );
        assert_eq!(picker_subtitle(&status(), GameId::Zzz).text, tv("mods.page.picker.ready", &variant));
        assert_eq!(picker_subtitle(&status(), GameId::Hsr).text, tv("mods.page.picker.notInstalled", &variant));
        let installing = ModsStatus { tools_installing: true, ..status() };
        assert_eq!(picker_subtitle(&installing, GameId::Hsr).text, tv("mods.page.picker.installing", &variant));
        let none = picker_subtitle(&status(), GameId::Genshin);
        assert_eq!((none.text, none.tone), (t("mods.page.picker.noSupport"), PickerTone::Off));
    }

    #[test]
    fn only_switches_choices_and_milliseconds_draw_as_loader_rows() {
        let row = |id: &str, kind| LoaderSetting { id: id.to_string(), kind, ..LoaderSetting::default() };
        let rows = [
            row("a", LoaderSettingKind::Bool),
            row("b", LoaderSettingKind::Key),
            row("c", LoaderSettingKind::Millis),
            row("d", LoaderSettingKind::Choice),
        ];
        let drawn: Vec<String> = drawn_loader_rows(&rows).into_iter().map(|row| row.id).collect();
        assert_eq!(drawn, ["a", "c", "d"]);
        let props = millis_props(&LoaderSetting { min: Some(50.0), ..row("c", LoaderSettingKind::Millis) }, false);
        assert_eq!((props.min, props.max, props.zero_label.as_str(), props.disabled), (50, 10_000, "0", true));
    }

    #[test]
    fn the_face_follows_the_master_switch_and_browse_needs_gamebanana() {
        assert_eq!(face_kind(None), None);
        assert_eq!(face_kind(Some(&status())), Some(FaceKind::OptIn));
        let on = ModsStatus { master_enabled: true, ..status() };
        assert_eq!(face_kind(Some(&on)), Some(FaceKind::Mods));
        assert!(has_gamebanana(&status(), GameId::Wuwa) && !has_gamebanana(&status(), GameId::Zzz));
        assert_eq!(shown_tab(ModsTab::Browse, true), ModsTab::Browse);
        assert_eq!(shown_tab(ModsTab::Browse, false), ModsTab::Installed);
        assert_eq!((tab_value(ModsTab::Installed), tab_value(ModsTab::Browse)), ("installed", "browse"));
    }

    #[test]
    fn the_switch_counts_the_library_and_offers_browse_only_with_gamebanana() {
        let counted = view_options(3, true);
        assert_eq!(
            counted[0],
            ("installed".to_string(), tv("mods.page.view.libraryCount", &[("count", Arg::Number(3.0))]))
        );
        assert_eq!(counted[1], ("browse".to_string(), t("mods.page.view.browse")));
        assert_eq!(view_options(0, false), vec![("installed".to_string(), t("mods.page.view.library"))]);
    }

    #[test]
    fn the_picker_lists_the_capable_games_or_every_game() {
        let facts = |status: ModsStatus| Facts {
            status,
            shown: GameId::Wuwa,
            name: "Wuthering Waves",
            current: true,
            tools: true,
            show_setup: false,
            rescanning: false,
            master: true,
            count: 0,
            gamebanana: false,
            tab: ModsTab::Installed,
            loader: Vec::new(),
            scroller: None,
        };
        let some = picker_props(&facts(status()));
        assert_eq!(some.ids, Some(vec![GameId::Wuwa, GameId::Zzz, GameId::Hsr]));
        assert_eq!(some.subtitle_for.len(), 3);
        let all = picker_props(&facts(ModsStatus::default()));
        assert_eq!((all.ids, all.subtitle_for.len()), (None, GameId::ALL.len()));
        let games = opt_in_games(&status());
        assert_eq!(games[0], OptInGame { id: GameId::Wuwa, variant: "wwmi".to_string() });
    }

    #[test]
    fn the_page_reads_nothing_again_when_every_read_of_its_game_is_in() {
        let mut stores = Stores::default();
        assert!(!already_loaded(&stores, GameId::Wuwa));
        stores.mods.status = Some(ModsStatus { toolchain_installed: true, ..status() });
        stores.mods.loaded_game = Some("wuwa".to_string());
        stores.profiles.loaded_game = Some("wuwa".to_string());
        assert!(!already_loaded(&stores, GameId::Wuwa), "the loader settings are not in yet");
        stores.overlay.loader.insert(GameId::Wuwa, Vec::new());
        assert!(already_loaded(&stores, GameId::Wuwa));
        assert!(!already_loaded(&stores, GameId::Zzz));
        stores.mods.requested_game = Some("zzz".to_string());
        assert!(!already_loaded(&stores, GameId::Wuwa), "another game's read is on its way");
        stores.mods.requested_game = Some("wuwa".to_string());
        assert!(already_loaded(&stores, GameId::Wuwa));
    }
}

#[cfg(test)]
mod list_tests {
    use crate::views::ipc::ModSource;

    use super::*;

    // ------------ Mods Library Lists Tests ------------
    // The three sorts, what the switch does for each profile, and which menu items a row offers.

    fn entry(id: &str, name: &str) -> ModEntry {
        ModEntry { mod_id: id.to_string(), name: name.to_string(), enabled: true, ..ModEntry::default() }
    }

    fn ids(list: &[ModEntry]) -> Vec<&str> {
        list.iter().map(|m| m.mod_id.as_str()).collect()
    }

    #[test]
    fn sorts_by_name_newest_and_largest() {
        let mut a = entry("a", "Bow");
        a.installed_at = Some("2026-01-02".to_string());
        a.size_bytes = Some(10.0);
        let mut b = entry("b", "axe");
        b.installed_at = Some("2026-03-01".to_string());
        let mut c = entry("c", "Cap");
        c.size_bytes = Some(50.0);
        let d = entry("d", "Arc");
        let list = vec![a, b, c, d];
        assert_eq!(ids(&sort_mods(&list, SortKey::Name)), ["d", "b", "a", "c"]);
        assert_eq!(ids(&sort_mods(&list, SortKey::Newest)), ["b", "a", "d", "c"]);
        assert_eq!(ids(&sort_mods(&list, SortKey::Largest)), ["c", "a", "b", "d"]);
        assert_eq!(sort_options().len(), 3);
    }

    #[test]
    fn the_switch_enables_mods_unless_another_profile_is_shown() {
        let mod_entry = entry("a", "Bow");
        let profile = ModProfile { id: "p".to_string(), name: "Raid".to_string(), ..ModProfile::default() };
        let (none, set) = (HashSet::new(), HashSet::from(["a".to_string()]));
        let (switch, toggle) = toggle_for(&mod_entry, None, false, false, &set, &none);
        assert_eq!((switch, toggle.checked, toggle.disabled), (RowSwitch::Enable, true, true));
        let (switch, toggle) = toggle_for(&mod_entry, Some(&profile), true, false, &none, &none);
        assert_eq!((switch, toggle.disabled), (RowSwitch::Enable, false));
        let (switch, toggle) = toggle_for(&mod_entry, Some(&profile), false, true, &none, &set);
        assert_eq!((switch, toggle.checked, toggle.disabled), (RowSwitch::Include, true, true));
    }

    #[test]
    fn the_menu_offers_the_profile_move_browse_and_uninstall() {
        let mut mod_entry = entry("a", "Bow");
        let profile = ModProfile { id: "p".to_string(), name: "Raid".to_string(), ..ModProfile::default() };
        let none = HashSet::new();
        let menu = menu_for(&mod_entry, false, Some(&profile), false, &none, true);
        assert_eq!(menu, [RowAction::AddToProfile("Raid".to_string()), RowAction::Uninstall]);
        mod_entry.source = ModSource { gb_mod_id: Some(5.0), ..ModSource::default() };
        let menu = menu_for(&mod_entry, true, Some(&profile), false, &none, true);
        assert_eq!(menu, [RowAction::RemoveFromProfile, RowAction::ShowInBrowse, RowAction::Uninstall]);
        let menu = menu_for(&mod_entry, false, Some(&profile), true, &none, false);
        assert_eq!(menu, [RowAction::Uninstall]);
        assert!(menu_item(&RowAction::Uninstall).danger && !menu_item(&RowAction::ShowInBrowse).danger);
    }
}
