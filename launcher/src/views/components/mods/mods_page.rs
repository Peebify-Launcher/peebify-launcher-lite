// ------------ Mods Page ------------
// The Mods tab: the opt-in panel while mod support is off; once it is on, the game picker, the mod support box with
// the mod tools setup, the frame rate unlock, and the Library and Browse views.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Duration;

use peebify_ui::event::Event;
use peebify_ui::look::{Content, Dim, Direction, Edges, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use serde_json::json;

use super::browse_mods::{BrowseMods, BrowseOut, BrowseProps};
use super::mods_hub::{HubOut, ModsHub};
use crate::views::app::Cx;
use crate::views::components::dialogs::game_picker_grid::{Subtitle, Tone};
use crate::views::components::ui::controls::{SegmentProps, SegmentedControl};
use crate::views::components::ui::glass_page::{GlassPage, PageProps};
use crate::views::components::ui::{flow, Icon};
use crate::views::data::games::{game, GameId};
use crate::views::lib::hooks::now_ms;
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::ipc::set_config_value;
use crate::views::lib::ipc_mods::{get_loader_settings, open_mods_folder, set_loader_setting, LoaderSetting};
use crate::views::lib::ipc_mods::{LoaderSettingKind, ModsStatus};
use crate::views::lib::motion::{fade, FADE_MS};
use crate::views::lib::rpc;
use crate::views::store::mods_store::{self, PreparedMods, PreparedProfiles};
use crate::views::store::notifications_store::{Notice, NotifType};
use crate::views::store::session_ui_store::{self, ModsTab};
use crate::views::store::{overlay_store, Changed, Stores};
use setup::confirm_folder;
use faces::Face;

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
        return Subtitle { text: t("mods.page.picker.noSupport"), tone: Tone::Off };
    };
    let vars = [("variant", Arg::Text(found.variant.to_uppercase()))];
    let (key, tone) = match (found.installed, status.tools_installing, found.enabled) {
        (false, true, _) => ("mods.page.picker.installing", Tone::Off),
        (false, false, _) => ("mods.page.picker.notInstalled", Tone::Off),
        (true, _, false) => ("mods.page.picker.ready", Tone::Off),
        (true, _, true) => ("mods.page.picker.on", Tone::On),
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
fn push(cx: &mut Cx, notice: Notice) {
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
    mods_store::commit(cx, found);
    mods_store::commit_profiles(cx, profiles);
    overlay_store::set_loader(cx.stores, id, loader);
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
    mods_store::prepare_profiles(cx, id, move |cx, _, list| fill(cx, &weak, token, |held| held.profiles = Some(list)));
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
        mods_store::prepare(cx, id, move |cx, _, held| prepared(cx, swap, token, id, held));
    }

    // Refreshes mods for the active game when needed, and reloads loader settings when the shown game changes.
    fn follow(&mut self, cx: &mut Cx) {
        let active = cx.stores.ui.active_game;
        let store = &cx.stores.mods;
        let elsewhere = store.loaded_game.as_deref().is_some_and(|loaded| loaded != active.as_str());
        if elsewhere && store.requested_game.as_deref() != Some(active.as_str()) {
            mods_store::refresh(cx, active.as_str());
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
            (true, true) => overlay_store::reload_loader(cx, self.shown),
            (true, false) => overlay_store::set_loader(cx.stores, self.shown, Vec::new()),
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
                    mods_store::edit(cx, |store| store.master_enabled = on);
                }
            }),
            Ask::UseMods(on) => {
                let args = vec![json!(id.as_str()), json!(on)];
                rpc::action(cx, Some("actions.failed.saveSetting"), "set-game-mods-enabled", args, move |cx, _, _| {
                    mods_store::refresh_if_current(cx, id.as_str());
                });
            }
            Ask::GameSetting(key, on) => {
                let path = format!("games.{}.{key}", id.as_str());
                set_config_value(cx, &path, json!(on), move |cx, _, _| mods_store::refresh_if_current(cx, id.as_str()));
            }
            Ask::Rescan => {
                if self.rescan.is_none() {
                    self.rescan = Some(Rescan { began: cx.now, mods: false, profiles: false });
                    mods_store::refresh(cx, id.as_str());
                    mods_store::refresh_profiles(cx, id.as_str());
                }
            }
            Ask::Loader(setting, value) => {
                set_loader_setting(cx, Some(id.as_str()), &setting, &value, false, move |cx, _, saved| {
                    if saved.ok {
                        overlay_store::reload_loader(cx, id);
                    }
                });
            }
            Ask::OpenFolder => open_mods_folder(cx, id),
            Ask::ChangeFolder | Ask::ResetFolder => {
                let status = cx.stores.mods.status.clone().unwrap_or_default();
                let folder = status.toolchain_path.clone();
                confirm_folder(cx, matches!(ask, Ask::ResetFolder), folder, version_variant(&status));
            }
            Ask::Setup(open) => self.setup_open = Some(open),
            Ask::Tab(tab) => session_ui_store::set_mods_tab(cx.stores, tab),
            Ask::Part(PartOut::Took) => {}
            Ask::Part(PartOut::Browse) => session_ui_store::set_mods_tab(cx.stores, ModsTab::Browse),
            Ask::Part(PartOut::OpenGameBanana(seed)) => {
                self.browse_seed = Some(seed);
                session_ui_store::set_mods_tab(cx.stores, ModsTab::Browse);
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
        mods_store::edit(cx, |store| store.master_enabled = true);
        let active = cx.stores.ui.active_game;
        mods_store::refresh_if_current(cx, active.as_str());
        let notice = Notice::new(NotifType::Success, t("mods.page.off.enabledTitle"), t("mods.page.off.enabledText"));
        push(cx, notice);
    });
}

// ------------ Parts ------------
// The faces live in mods_page/faces.rs, the mod tools setup in mods_page/setup.rs and the tests in mods_page/tests.rs.

mod faces;
mod setup;
#[cfg(test)]
mod tests;
