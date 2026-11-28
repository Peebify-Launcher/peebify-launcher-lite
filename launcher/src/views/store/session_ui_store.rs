// ------------ Session UI Store ------------
// Remembers the tab, view, range and game open on the Settings, Shaders, Mods and Playtime pages while running.
// A link to one game's shaders leaves its id here for the Shaders page to pick.

use super::{Changed, Stores};
use crate::views::data::games::GameId;
use crate::views::data::settings::SettingsCategory;
use crate::views::lib::playtime::{GameFilter, PlaytimeRange};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShadersView {
    #[default]
    Overview,
    Options,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModsTab {
    #[default]
    Installed,
    Browse,
}

pub struct SessionUiStore {
    pub settings_cat: SettingsCategory,
    pub settings_game: GameId,
    pub shaders_view: ShadersView,
    pub shaders_game: Option<String>,
    pub mods_tab: ModsTab,
    pub playtime_range: PlaytimeRange,
    pub playtime_game: GameFilter,
}

impl Default for SessionUiStore {
    // Starts on General settings, the shaders overview, installed mods and a month of every game.
    fn default() -> SessionUiStore {
        SessionUiStore {
            settings_cat: SettingsCategory::General,
            settings_game: GameId::ALL[0],
            shaders_view: ShadersView::Overview,
            shaders_game: None,
            mods_tab: ModsTab::Installed,
            playtime_range: PlaytimeRange::Month,
            playtime_game: GameFilter::All,
        }
    }
}

// Sets one remembered field, marking the session changed only when the value differs.
fn put<T: PartialEq>(stores: &mut Stores, field: impl FnOnce(&mut SessionUiStore) -> &mut T, value: T) {
    let slot = field(&mut stores.session);
    if *slot != value {
        *slot = value;
        stores.changed.insert(Changed::SESSION);
    }
}

// Remembers the settings category last open.
pub fn set_settings_cat(stores: &mut Stores, cat: SettingsCategory) {
    put(stores, |s| &mut s.settings_cat, cat);
}

// Remembers the game whose settings were last open.
pub fn set_settings_game(stores: &mut Stores, id: GameId) {
    put(stores, |s| &mut s.settings_game, id);
}

// Remembers whether the Shaders page shows the overview or the options.
pub fn set_shaders_view(stores: &mut Stores, view: ShadersView) {
    put(stores, |s| &mut s.shaders_view, view);
}

// Points the Shaders page at one game on its overview.
pub fn show_shaders_game(stores: &mut Stores, game_id: &str) {
    put(stores, |s| &mut s.shaders_view, ShadersView::Overview);
    put(stores, |s| &mut s.shaders_game, Some(game_id.to_string()));
}

// Remembers whether the Mods page shows installed mods or the browser.
pub fn set_mods_tab(stores: &mut Stores, tab: ModsTab) {
    put(stores, |s| &mut s.mods_tab, tab);
}

// Remembers the time range the Playtime page shows.
pub fn set_playtime_range(stores: &mut Stores, range: PlaytimeRange) {
    put(stores, |s| &mut s.playtime_range, range);
}

// Remembers which game the Playtime page is filtered to.
pub fn set_playtime_game(stores: &mut Stores, game: GameFilter) {
    put(stores, |s| &mut s.playtime_game, game);
}

// ------------ Tests ------------
// The defaults the web opens with, and a write marks the session bit only when it changes something.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_on_general_overview_installed_and_a_month_of_every_game() {
        let session = SessionUiStore::default();
        assert_eq!(session.settings_cat, SettingsCategory::General);
        assert_eq!((session.shaders_view, session.mods_tab), (ShadersView::Overview, ModsTab::Installed));
        assert_eq!((session.playtime_range, session.playtime_game), (PlaytimeRange::Month, GameFilter::All));
    }

    #[test]
    fn a_write_marks_the_session_bit_only_when_it_changes_something() {
        let mut stores = Stores::default();
        set_mods_tab(&mut stores, ModsTab::Installed);
        assert!(!stores.changed.meets(Changed::SESSION));
        set_mods_tab(&mut stores, ModsTab::Browse);
        set_playtime_game(&mut stores, GameFilter::Game(GameId::Zzz));
        set_settings_cat(&mut stores, SettingsCategory::Launcher);
        set_settings_game(&mut stores, GameId::Hsr);
        set_shaders_view(&mut stores, ShadersView::Options);
        set_playtime_range(&mut stores, PlaytimeRange::All);
        assert!(stores.changed.meets(Changed::SESSION));
        assert_eq!(stores.session.mods_tab, ModsTab::Browse);
        show_shaders_game(&mut stores, "zzz");
        assert_eq!(
            (stores.session.shaders_view, stores.session.shaders_game.as_deref()),
            (ShadersView::Overview, Some("zzz"))
        );
    }
}
