// ------------ Games Store ------------
// Which games are installed, running, launching, waiting on an install, or have an update available, and what the
// FPS unlock is doing in each running game.

use std::collections::HashMap;

use super::{Changed, Stores};
use crate::views::data::games::{GameId, ResourceQuality};
use crate::views::lib::ipc::{FpsUnlockStatus, PendingInstall};
use crate::views::lib::ipc_games::{GameInfo, GameUpdateVersions};

// ------------ The Store ------------
// Launching ends once a game runs; a game no longer installed drops its update state. A read of the running games
// answers for the moment it was asked, so a start or stop heard since then wins over it.

#[derive(Default)]
pub struct GamesStore {
    pub running: Vec<GameId>,
    pub launching: Vec<GameId>,
    pub launching_via_steam: Vec<GameId>,
    pub installed: Vec<GameId>,
    pub pending_installs: HashMap<GameId, PendingInstall>,
    pub quality_switches: HashMap<GameId, ResourceQuality>,
    pub updates: Vec<GameId>,
    pub update_versions: HashMap<GameId, GameUpdateVersions>,
    pub fps_unlock: HashMap<GameId, FpsUnlockStatus>,
    running_epoch: u64,
}

impl GamesStore {
    // Sets the running games, ending launching for any now running, and tells whether anything changed.
    pub fn set_running(&mut self, ids: Vec<GameId>) -> bool {
        let changed = self.running != ids
            || self.launching.iter().any(|id| ids.contains(id))
            || self.launching_via_steam.iter().any(|id| ids.contains(id));
        self.launching.retain(|id| !ids.contains(id));
        self.launching_via_steam.retain(|id| !ids.contains(id));
        self.running = ids;
        changed
    }

    // Marks a game as launching or not, and whether through Steam, and tells whether that changed.
    pub fn set_launching(&mut self, id: GameId, launching: bool, via_steam: bool) -> bool {
        let before = (self.launching.clone(), self.launching_via_steam.clone());
        if launching {
            if !self.launching.contains(&id) {
                self.launching.push(id);
            }
        } else {
            self.launching.retain(|known| *known != id);
        }
        if launching && via_steam {
            if !self.launching_via_steam.contains(&id) {
                self.launching_via_steam.push(id);
            }
        } else {
            self.launching_via_steam.retain(|known| *known != id);
        }
        before != (self.launching.clone(), self.launching_via_steam.clone())
    }

    // Sets the installed games, dropping the update state of games no longer installed.
    pub fn set_installed(&mut self, ids: Vec<GameId>) -> bool {
        let changed = self.installed != ids
            || self.updates.iter().any(|id| !ids.contains(id))
            || self.update_versions.keys().any(|id| !ids.contains(id));
        self.updates.retain(|id| ids.contains(id));
        self.update_versions.retain(|id, _| ids.contains(id));
        self.installed = ids;
        changed
    }

    // Sets whether a game has an update, keeping known versions until the update goes away.
    pub fn set_update(&mut self, id: GameId, available: bool, versions: Option<GameUpdateVersions>) -> bool {
        let before = (self.updates.clone(), self.update_versions.get(&id).cloned());
        match versions {
            Some(versions) => {
                self.update_versions.insert(id, versions);
            }
            None if !available => {
                self.update_versions.remove(&id);
            }
            None => {}
        }
        if available {
            if !self.updates.contains(&id) {
                self.updates.push(id);
            }
        } else {
            self.updates.retain(|known| *known != id);
        }
        before != (self.updates.clone(), self.update_versions.get(&id).cloned())
    }

    // Takes the listed games' installs, pending installs and quality switches, telling if any changed.
    pub fn apply_listed(&mut self, games: &[GameInfo]) -> bool {
        let installed: Vec<GameId> = games.iter().filter(|g| g.installed).map(|g| g.id).collect();
        let pending: HashMap<GameId, PendingInstall> =
            games.iter().filter_map(|g| Some((g.id, g.pending_install.clone()?))).collect();
        let switches: HashMap<GameId, ResourceQuality> =
            games.iter().filter(|g| g.installed).filter_map(|g| Some((g.id, g.quality_switch?))).collect();
        let mut changed = self.set_installed(installed);
        changed |= self.pending_installs != pending || self.quality_switches != switches;
        self.pending_installs = pending;
        self.quality_switches = switches;
        changed
    }

    // Adds a game to the running ones and moves the epoch on so older running reads lose.
    pub fn started(&mut self, id: GameId) -> bool {
        self.running_epoch += 1;
        let mut running = self.running.clone();
        if !running.contains(&id) {
            running.push(id);
        }
        self.set_running(running)
    }

    // Takes one game or every game off the running list and drops its FPS unlock state.
    pub fn stopped(&mut self, id: Option<GameId>) -> bool {
        self.running_epoch += 1;
        let running = match id {
            Some(id) => self.running.iter().copied().filter(|known| *known != id).collect(),
            None => Vec::new(),
        };
        let fps = id.is_some_and(|id| self.fps_unlock.remove(&id).is_some());
        self.set_running(running) | fps
    }

    // Takes a game off both the running and launching lists after its launch failed.
    pub fn launch_failed(&mut self, id: GameId) -> bool {
        self.running_epoch += 1;
        let running = self.running.iter().copied().filter(|known| *known != id).collect();
        self.set_running(running) | self.set_launching(id, false, false)
    }

    // Returns the running epoch to pass along with a read of the running games.
    pub fn seed_epoch(&self) -> u64 {
        self.running_epoch
    }

    // Takes a read of the running games only if no start or stop was heard since it was asked.
    pub fn seeded(&mut self, epoch: u64, ids: Vec<GameId>) -> bool {
        epoch == self.running_epoch && self.set_running(ids)
    }

    // Keeps a running game's FPS unlock status, ignoring an unknown game.
    pub fn set_fps_unlock(&mut self, status: FpsUnlockStatus) -> bool {
        let Ok(id) = status.game_id.parse::<GameId>() else {
            return false;
        };
        let changed = self.fps_unlock.get(&id) != Some(&status);
        self.fps_unlock.insert(id, status);
        changed
    }
}

// ------------ Changes ------------
// The writes the events and the launch button make, each marking the games bit (and the FPS bit) when it changed.

// Marks the games as changed when something changed.
fn mark(stores: &mut Stores, changed: bool) {
    if changed {
        stores.changed.insert(Changed::GAMES);
    }
}

// Records that a game started and marks the games changed.
pub fn game_started(stores: &mut Stores, id: GameId) {
    let changed = stores.games.started(id);
    mark(stores, changed);
}

// Records that a game or every game stopped, marking the FPS unlock changed when it had one.
pub fn game_stopped(stores: &mut Stores, id: Option<GameId>) {
    let had_fps = id.is_some_and(|id| stores.games.fps_unlock.contains_key(&id));
    let changed = stores.games.stopped(id);
    mark(stores, changed);
    if had_fps {
        stores.changed.insert(Changed::FPS);
    }
}

// Records that a game's launch failed and marks the games changed.
pub fn launch_failed(stores: &mut Stores, id: GameId) {
    let changed = stores.games.launch_failed(id);
    mark(stores, changed);
}

// Marks a game as launching or not and marks the games changed.
pub fn set_launching(stores: &mut Stores, id: GameId, launching: bool, via_steam: bool) {
    let changed = stores.games.set_launching(id, launching, via_steam);
    mark(stores, changed);
}

// Sets whether a game has an update and marks the games changed.
pub fn set_update(stores: &mut Stores, id: GameId, available: bool, versions: Option<GameUpdateVersions>) {
    let changed = stores.games.set_update(id, available, versions);
    mark(stores, changed);
}

// Takes the listed games from the backend and marks the games changed.
pub fn apply_listed(stores: &mut Stores, games: &[GameInfo]) {
    let changed = stores.games.apply_listed(games);
    mark(stores, changed);
}

// Takes a read of the running games unless a newer start or stop already won.
pub fn seed_running(stores: &mut Stores, epoch: u64, ids: Vec<GameId>) {
    let changed = stores.games.seeded(epoch, ids);
    mark(stores, changed);
}

// Keeps a game's FPS unlock status and marks it changed.
pub fn fps_unlock_status(stores: &mut Stores, status: FpsUnlockStatus) {
    if stores.games.set_fps_unlock(status) {
        stores.changed.insert(Changed::FPS);
    }
}

// ------------ Tests ------------
// Installed games keep only their own update state, launching ends when running starts, and a slow read of the
// running games loses to a newer start or stop.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc::FpsUnlockState;

    fn versions() -> GameUpdateVersions {
        GameUpdateVersions::default()
    }

    #[test]
    fn drops_the_update_state_of_a_game_that_is_no_longer_installed() {
        let mut store = GamesStore::default();
        store.set_installed(vec![GameId::Genshin, GameId::Hsr]);
        store.set_update(GameId::Genshin, true, Some(versions()));
        store.set_update(GameId::Hsr, true, Some(versions()));
        assert!(store.set_installed(vec![GameId::Hsr]));
        assert_eq!(store.updates, [GameId::Hsr]);
        assert_eq!(store.update_versions.keys().copied().collect::<Vec<_>>(), [GameId::Hsr]);
    }

    #[test]
    fn keeps_the_same_update_state_when_nothing_was_uninstalled() {
        let mut store = GamesStore::default();
        store.set_installed(vec![GameId::Hsr]);
        store.set_update(GameId::Hsr, true, Some(versions()));
        let before = (store.updates.clone(), store.update_versions.clone());
        assert!(store.set_installed(vec![GameId::Hsr, GameId::Genshin]));
        assert_eq!((store.updates.clone(), store.update_versions.clone()), before);
        assert!(!store.set_installed(vec![GameId::Hsr, GameId::Genshin]));
    }

    #[test]
    fn launching_ends_when_the_game_starts_running() {
        let mut store = GamesStore::default();
        assert!(store.set_launching(GameId::Zzz, true, true));
        assert_eq!((store.launching.len(), store.launching_via_steam.len()), (1, 1));
        assert!(!store.set_launching(GameId::Zzz, true, true));
        assert!(store.started(GameId::Zzz));
        assert!(store.launching.is_empty() && store.launching_via_steam.is_empty());
        assert!(store.stopped(None));
        assert!(store.running.is_empty());
    }

    #[test]
    fn a_running_read_from_before_a_start_or_stop_is_dropped() {
        let mut store = GamesStore::default();
        let epoch = store.seed_epoch();
        store.started(GameId::Wuwa);
        assert!(!store.seeded(epoch, Vec::new()));
        assert_eq!(store.running, [GameId::Wuwa]);
        let fresh = store.seed_epoch();
        assert!(store.seeded(fresh, vec![GameId::Wuwa, GameId::Hsr]));
    }

    #[test]
    fn an_update_without_versions_keeps_the_known_ones_until_it_goes_away() {
        let mut store = GamesStore::default();
        let known = GameUpdateVersions { latest_version: Some("2.0".to_string()), ..versions() };
        store.set_update(GameId::Wuwa, true, Some(known.clone()));
        assert!(!store.set_update(GameId::Wuwa, true, None));
        assert_eq!(store.update_versions.get(&GameId::Wuwa), Some(&known));
        assert!(store.set_update(GameId::Wuwa, false, None));
        assert!(store.updates.is_empty() && store.update_versions.is_empty());
    }

    #[test]
    fn the_fps_unlock_state_is_kept_per_game_and_cleared_when_the_game_stops() {
        let mut stores = Stores::default();
        let status = |id: &str| FpsUnlockStatus { game_id: id.to_string(), state: FpsUnlockState::Ready, error: None };
        fps_unlock_status(&mut stores, status("wuwa"));
        fps_unlock_status(&mut stores, status("nope"));
        assert!(stores.changed.meets(Changed::FPS));
        assert_eq!(stores.games.fps_unlock.len(), 1);
        stores.changed.clear();
        game_stopped(&mut stores, Some(GameId::Wuwa));
        assert!(stores.games.fps_unlock.is_empty() && stores.changed.meets(Changed::FPS));
    }

    #[test]
    fn a_listed_game_carries_its_pending_install_and_its_quality_switch_only_when_installed() {
        let info = |id, installed, switch| GameInfo { id, installed, pending_install: None, quality_switch: switch };
        let pending = PendingInstall { path: "D:/Games".to_string(), version_type: "default".to_string() };
        let games = [
            info(GameId::Wuwa, true, Some(ResourceQuality::Uhd)),
            GameInfo { pending_install: Some(pending.clone()), ..info(GameId::Zzz, false, Some(ResourceQuality::Sd)) },
        ];
        let mut store = GamesStore::default();
        assert!(store.apply_listed(&games));
        assert_eq!(store.installed, [GameId::Wuwa]);
        assert_eq!(store.pending_installs.get(&GameId::Zzz), Some(&pending));
        assert_eq!(store.quality_switches.len(), 1);
        assert!(!store.apply_listed(&games));
    }
}
