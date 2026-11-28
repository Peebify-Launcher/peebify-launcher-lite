// ------------ UI Store ------------
// The current page, the active game, the app version, the online state and the window's state. Every start opens on
// Home; the game is kept across restarts in the interface state file and the backend's config settles it after boot.

use std::str::FromStr;

use serde_json::{json, Value};

use crate::backend::system::ui_state;
use crate::views::app::Cx;
use crate::views::data::games::GameId;
use crate::views::lib::ipc::{
    app_info, get_config_value, get_network_status, get_window_maximized, AppInfo, BuildType,
};
use crate::views::lib::ipc_games::apply_active_game;
use super::{Changed, Stores};

const GAME_KEY: &str = "activeGame";
const ACTIVE_GAME_KEY: &str = "behavior.activeGameId";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum View {
    #[default]
    Home,
    Playtime,
    Gallery,
    Mods,
    Settings,
    Downloads,
}

impl View {
    pub const ALL: [View; 6] = [View::Home, View::Playtime, View::Gallery, View::Mods, View::Settings, View::Downloads];

    // Returns the name a page is saved and linked under.
    pub fn as_str(self) -> &'static str {
        match self {
            View::Home => "home",
            View::Playtime => "playtime",
            View::Gallery => "gallery",
            View::Mods => "mods",
            View::Settings => "settings",
            View::Downloads => "downloads",
        }
    }
}

impl FromStr for View {
    type Err = ();

    // Reads a page from its saved name, failing on names no page has.
    fn from_str(value: &str) -> Result<View, ()> {
        View::ALL.into_iter().find(|view| view.as_str() == value).ok_or(())
    }
}

// Returns the saved active game, or the first game when none or an unknown one was saved.
pub fn game_of(saved: Option<&Value>) -> GameId {
    saved.and_then(Value::as_str).and_then(|id| id.parse().ok()).unwrap_or(GameId::ALL[0])
}

// ------------ The Store ------------
// The facts every page reads. A network or maximize event that arrives before the first read wins over it.

pub struct UiStore {
    pub active_game: GameId,
    pub active_view: View,
    pub app_version: String,
    pub build_type: BuildType,
    pub online: bool,
    pub maximized: bool,
    pub covered: bool,
    pub away: bool,
    pub power_save: bool,
    pub focused: bool,
    online_heard: bool,
    maximized_heard: bool,
}

impl Default for UiStore {
    // Starts on Home with the first game, online and the window not maximized.
    fn default() -> UiStore {
        UiStore {
            active_game: GameId::ALL[0],
            active_view: View::Home,
            app_version: String::new(),
            build_type: BuildType::Stable,
            online: true,
            maximized: false,
            covered: false,
            away: false,
            power_save: false,
            focused: false,
            online_heard: false,
            maximized_heard: false,
        }
    }
}

impl UiStore {
    // Opens on Home with the active game saved in the interface state file.
    pub fn restore(&mut self) {
        self.active_view = View::Home;
        self.active_game = game_of(ui_state::get(GAME_KEY).as_ref());
    }
}

// Sets one UI field, marking the UI changed only when the value differs.
fn put<T: PartialEq>(stores: &mut Stores, field: impl FnOnce(&mut UiStore) -> &mut T, value: T) {
    let slot = field(&mut stores.ui);
    if *slot != value {
        *slot = value;
        stores.changed.insert(Changed::UI);
    }
}

// ------------ Changes ------------
// Each write marks the UI bit when it changed something. A page switch lasts for this run only; the page dissolve
// belongs to the shell.

// Switches to another page for this run only.
pub fn set_view(cx: &mut Cx<'_>, view: View) {
    put(cx.stores, |ui| &mut ui.active_view, view);
}

// Makes a game active, saves it and moves the settings page with it, returning false when already active.
fn follow_active_game(stores: &mut Stores, id: GameId) -> bool {
    if stores.ui.active_game == id {
        return false;
    }
    ui_state::put(GAME_KEY, json!(id.as_str()));
    put(stores, |ui| &mut ui.active_game, id);
    stores.session.settings_game = id;
    stores.changed.insert(Changed::SESSION);
    true
}

// Makes a game active and tells the backend, doing nothing when it already is.
pub fn set_active_game(cx: &mut Cx<'_>, id: GameId) {
    if follow_active_game(cx.stores, id) {
        apply_active_game(cx, id);
    }
}

// Points the settings page at the restored game, then follows the backend's saved active game.
pub fn hydrate_active_game(cx: &mut Cx<'_>) {
    let restored = cx.stores.ui.active_game;
    if cx.stores.session.settings_game != restored {
        cx.stores.session.settings_game = restored;
        cx.stores.changed.insert(Changed::SESSION);
    }
    get_config_value(cx, ACTIVE_GAME_KEY, |cx, _, value| {
        if let Some(id) = value.as_ref().and_then(Value::as_str).and_then(|id| id.parse::<GameId>().ok()) {
            follow_active_game(cx.stores, id);
        }
    });
}

// Stores the app version and build type.
pub fn set_app_info(stores: &mut Stores, info: AppInfo) {
    put(stores, |ui| &mut ui.app_version, info.version);
    put(stores, |ui| &mut ui.build_type, info.build_type);
}

// Reads the app version and build type from the backend.
pub fn hydrate_app_info(cx: &mut Cx<'_>) {
    app_info(cx, |cx, _, info| set_app_info(cx.stores, info));
}

// Records an online or offline event, which then wins over any read still answering.
pub fn network_changed(stores: &mut Stores, online: bool) {
    stores.ui.online_heard = true;
    put(stores, |ui| &mut ui.online, online);
}

// Reads the network state unless an online event already arrived.
pub fn hydrate_online(cx: &mut Cx<'_>) {
    get_network_status(cx, |cx, _, online| {
        if let Some(online) = online.filter(|_| !cx.stores.ui.online_heard) {
            put(cx.stores, |ui| &mut ui.online, online);
        }
    });
}

// Records a maximize event, which then wins over any read still answering.
pub fn maximized_changed(stores: &mut Stores, maximized: bool) {
    stores.ui.maximized_heard = true;
    put(stores, |ui| &mut ui.maximized, maximized);
}

// Reads whether the window is maximized unless a maximize event already arrived.
pub fn hydrate_maximized(cx: &mut Cx<'_>) {
    get_window_maximized(cx, |cx, _, maximized| {
        if !cx.stores.ui.maximized_heard {
            put(cx.stores, |ui| &mut ui.maximized, maximized);
        }
    });
}

// Records whether other windows cover the launcher window.
pub fn set_covered(stores: &mut Stores, covered: bool) {
    put(stores, |ui| &mut ui.covered, covered);
}

// Records whether the display is off, so nobody can see the window.
pub fn set_away(stores: &mut Stores, away: bool) {
    put(stores, |ui| &mut ui.away, away);
}

// Tells whether someone can see the window: the display is on and it is focused or uncovered.
pub fn seen(ui: &UiStore, focused: bool) -> bool {
    !ui.away && (focused || !ui.covered)
}

// Records whether the launcher is saving power.
pub fn set_power_save(stores: &mut Stores, power_save: bool) {
    put(stores, |ui| &mut ui.power_save, power_save);
}

// Records whether the launcher window has the focus.
pub fn set_focused(stores: &mut Stores, focused: bool) {
    put(stores, |ui| &mut ui.focused, focused);
}

// ------------ Tests ------------
// Every start opens on Home, a saved game reads back, and writes mark the UI bit only when they change something.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_start_opens_on_home_and_a_saved_game_reads_back() {
        for view in View::ALL {
            let mut ui = UiStore { active_view: view, ..UiStore::default() };
            ui.restore();
            assert_eq!(ui.active_view, View::Home);
            assert_eq!(view.as_str().parse::<View>(), Ok(view));
        }
        assert_eq!(game_of(Some(&json!(GameId::Zzz.as_str()))), GameId::Zzz);
        assert_eq!(game_of(Some(&json!("nothing"))), GameId::ALL[0]);
        assert_eq!(game_of(None), GameId::ALL[0]);
    }

    #[test]
    fn writes_mark_the_ui_bit_only_when_they_change_something() {
        let mut stores = Stores::default();
        set_covered(&mut stores, false);
        assert!(!stores.changed.meets(Changed::UI));
        set_covered(&mut stores, true);
        set_power_save(&mut stores, true);
        assert!(stores.changed.meets(Changed::UI) && stores.ui.covered && stores.ui.power_save);
        assert!(seen(&stores.ui, true) && !seen(&stores.ui, false), "a covered window is seen only when focused");
        set_away(&mut stores, true);
        assert!(!seen(&stores.ui, true), "nobody sees a window whose display is off");
    }

    #[test]
    fn an_event_wins_over_a_read_that_answers_after_it() {
        let mut stores = Stores::default();
        network_changed(&mut stores, false);
        assert!(stores.ui.online_heard && !stores.ui.online);
        maximized_changed(&mut stores, true);
        assert!(stores.ui.maximized_heard && stores.ui.maximized);
    }

    #[test]
    fn a_new_active_game_carries_the_settings_page_with_it() {
        let mut stores = Stores::default();
        assert!(!follow_active_game(&mut stores, GameId::ALL[0]));
        assert!(follow_active_game(&mut stores, GameId::Zzz));
        assert_eq!((stores.ui.active_game, stores.session.settings_game), (GameId::Zzz, GameId::Zzz));
        assert!(stores.changed.meets(Changed::UI | Changed::SESSION));
        set_app_info(&mut stores, AppInfo { version: "5.2.0".to_string(), build_type: BuildType::Beta });
        assert_eq!((stores.ui.app_version.as_str(), stores.ui.build_type), ("5.2.0", BuildType::Beta));
    }
}
