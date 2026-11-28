// ------------ Mods Stores ------------
// The mods state the Mods page and the drawer share: the installed mods for the current game and its mod profiles,
// and the risk warning shown wherever mods are turned on.

use std::collections::{HashMap, HashSet};

use super::Changed;
use crate::views::app::{Cx, Screens};
use crate::views::data::games::GameId;
use crate::views::lib::gamebanana::{backfill_mod_thumbnails, check_mod_updates, ModUpdate};
use crate::views::lib::ipc_mods::{
    apply_mod_profile, create_mod_profile, delete_mod_profile, duplicate_mod_profile, get_loader_settings,
    get_mods_master_enabled, get_mods_status, list_mod_profiles, list_mods, rename_mod_profile,
    set_mod_profile_members, ApplyProfileResult, ModEntry, ModProfile, ModProfileList, ModProgress, ModSourceKind,
    ModsStatus, ProfileCounts,
};

pub const MOD_RISK_WARNING: &str = "actions.enableMods.riskWarning";

// ------------ Single Flight ------------
// One request per game at a time: a refresh asked for while one runs waits for it and then runs once more, and an
// answer that is already out of date is dropped.

#[derive(Default)]
struct Flights {
    again: HashMap<String, bool>,
}

impl Flights {
    // Starts a request for the game, or marks it to run again and returns false when one already runs.
    fn begin(&mut self, game: &str) -> bool {
        match self.again.get_mut(game) {
            Some(again) => {
                *again = true;
                false
            }
            None => {
                self.again.insert(game.to_string(), false);
                true
            }
        }
    }

    // Ends the game's request and tells whether another was asked for meanwhile.
    fn finish(&mut self, game: &str) -> bool {
        self.again.remove(game).unwrap_or(false)
    }

    // Tells whether another request for the game was asked for while one runs.
    fn queued(&self, game: &str) -> bool {
        self.again.get(game).copied().unwrap_or(false)
    }
}

// Builds the key that names one mod file install for a game.
pub fn mod_install_key(game: &str, gb_mod_id: i64, file_id: i64) -> String {
    format!("{game}:{gb_mod_id}:{file_id}")
}

// Returns the key of any mod install running for the game, or nothing when none is.
pub fn active_install_for(installing: &HashSet<String>, game: &str) -> Option<String> {
    let prefix = format!("{game}:");
    installing.iter().find(|key| key.starts_with(&prefix)).cloned()
}

// Tells whether shown install progress is stale because the backend stopped and no install runs here.
pub fn progress_outlived(
    progress: Option<&ModProgress>,
    game: &str,
    installing: &HashSet<String>,
    running: Option<bool>,
) -> bool {
    progress.is_some_and(|p| p.game_id == game)
        && running == Some(false)
        && active_install_for(installing, game).is_none()
}

// ------------ Mods Store ------------
// The installed mods for the current game, the master mods switch, install progress and update checks.
// The drawer also counts mods changed since it opened that still need a reload in the game.

#[derive(Default)]
pub struct ModsStore {
    pub status: Option<ModsStatus>,
    pub master_enabled: bool,
    pub mods: Vec<ModEntry>,
    pub mods_error: bool,
    pub loaded_game: Option<String>,
    pub requested_game: Option<String>,
    pub progress: Option<ModProgress>,
    pub installed_game: Option<String>,
    pub updates: Vec<ModUpdate>,
    pub updates_game: Option<String>,
    pub checking_updates: bool,
    pub installing: HashSet<String>,
    pub pending: HashMap<String, u32>,
    pub reload_keys: HashMap<String, String>,
    flights: Flights,
    update_token: u64,
    reload_keys_requested: HashSet<String>,
    backfilled: HashSet<String>,
    auto_checked: HashSet<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct FollowUps {
    pub backfill: bool,
    pub check_updates: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Finished {
    pub applied: bool,
    pub again: bool,
}

impl ModsStore {
    // Marks an install as running and tells whether it was not running already.
    pub fn begin_install(&mut self, key: &str) -> bool {
        self.installing.insert(key.to_string())
    }

    // Marks an install as finished.
    pub fn end_install(&mut self, key: &str) {
        self.installing.remove(key);
    }

    // Makes the game the requested one for profiles and tells whether a fetch should start now.
    pub fn begin_refresh(&mut self, game: &str) -> bool {
        self.requested_game = Some(game.to_string());
        self.flights.begin(game)
    }

    // Applies a fetched mods list unless a newer request superseded it, and says whether to fetch again.
    pub fn finish_refresh(
        &mut self,
        game: &str,
        status: ModsStatus,
        listed: Option<Vec<ModEntry>>,
    ) -> (Finished, FollowUps) {
        let stale = self.flights.queued(game) || self.requested_game.as_deref() != Some(game);
        let again = self.flights.finish(game) && self.requested_game.as_deref() == Some(game);
        if stale {
            return (Finished { applied: false, again }, FollowUps::default());
        }
        (Finished { applied: true, again }, self.apply_fetched(game, status, listed))
    }

    // Stores a game's status and mods and says whether a thumbnail backfill or update check is due.
    pub fn apply_fetched(&mut self, game: &str, status: ModsStatus, listed: Option<Vec<ModEntry>>) -> FollowUps {
        self.master_enabled = status.master_enabled;
        self.status = Some(status);
        self.mods_error = listed.is_none();
        self.mods = listed.unwrap_or_default();
        self.loaded_game = Some(game.to_string());
        let from_gamebanana = |m: &&ModEntry| m.source.kind == ModSourceKind::Gamebanana;
        let needs_art = self.mods.iter().filter(from_gamebanana).any(|m| m.thumbnail_url.is_none());
        let backfill = needs_art && self.backfilled.insert(game.to_string());
        let any_gamebanana = self.mods.iter().any(|m| from_gamebanana(&m));
        let check_updates = any_gamebanana && self.auto_checked.insert(game.to_string());
        FollowUps { backfill, check_updates }
    }

    // Starts a new update check and returns its token, so older answers are ignored.
    pub fn begin_updates(&mut self) -> u64 {
        self.update_token += 1;
        self.checking_updates = true;
        self.update_token
    }

    // Stores update results only when they answer the newest check, keeping old ones if the check failed.
    pub fn updates_checked(&mut self, token: u64, game: &str, updates: Option<Vec<ModUpdate>>) -> bool {
        if token != self.update_token {
            return false;
        }
        self.checking_updates = false;
        if let Some(updates) = updates {
            self.updates = updates;
            self.updates_game = Some(game.to_string());
        }
        true
    }

    // Removes one mod from the list of available updates.
    pub fn drop_update(&mut self, mod_id: &str) {
        self.updates.retain(|update| update.mod_id != mod_id);
    }

    // Turns the mods in the given folders on or off in the shown list without asking the backend.
    pub fn set_mods_enabled_local(&mut self, folders: &[String], enabled: bool) {
        for entry in self.mods.iter_mut().filter(|m| folders.contains(&m.folder_name)) {
            entry.enabled = enabled;
        }
    }

    // Changes a mod's enabled state or folder name in the shown list without asking the backend.
    pub fn patch_mod_local(&mut self, mod_id: &str, enabled: Option<bool>, folder_name: Option<&str>) {
        for entry in self.mods.iter_mut().filter(|m| m.mod_id == mod_id) {
            if let Some(enabled) = enabled {
                entry.enabled = enabled;
            }
            if let Some(folder) = folder_name {
                entry.folder_name = folder.to_string();
            }
        }
    }

    // Adds to the game's count of mod changes waiting for a reload in the game, ignoring zero.
    pub fn add_pending(&mut self, game: &str, count: u32) {
        if count > 0 {
            *self.pending.entry(game.to_string()).or_insert(0) += count;
        }
    }

    // Resets the game's count of mod changes waiting for a reload.
    pub fn clear_pending(&mut self, game: &str) {
        self.pending.insert(game.to_string(), 0);
    }

    // Tells whether the game is the one last asked for.
    pub fn is_requested(&self, game: &str) -> bool {
        self.requested_game.as_deref() == Some(game)
    }

    // Returns the game last asked for, or else the one last loaded.
    pub fn current_game(&self) -> Option<&str> {
        self.requested_game.as_deref().or(self.loaded_game.as_deref())
    }
}

// ------------ Mods Calls ------------
// A load reads the status, then the mods only when the game supports them and the master switch is on. After each
// load: one thumbnail backfill per game when some GameBanana mod has no picture, and one quiet update check per game.

// Marks the mods store as changed for this turn.
fn mark(cx: &mut Cx<'_>) {
    cx.stores.changed.insert(Changed::MODS);
}

// Reads the game's mods status, then its mods only when it supports them and the master switch is on.
fn fetch_mods(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, ModsStatus, Option<Vec<ModEntry>>) + 'static,
) {
    get_mods_status(cx, id, move |cx, screens, status| {
        if !(status.supports_mods && status.master_enabled) {
            return then(cx, screens, status, Some(Vec::new()));
        }
        list_mods(cx, id, move |cx, screens, listed| then(cx, screens, status, listed));
    });
}

// Runs the thumbnail backfill and the quiet update check a load asked for.
fn follow_up(cx: &mut Cx<'_>, game: &str, follow: FollowUps) {
    if follow.backfill {
        let id = game.to_string();
        backfill_mod_thumbnails(cx, game, move |cx, _, updated| {
            if updated > 0.0 {
                refresh_if_current(cx, &id);
            }
        });
    }
    if follow.check_updates {
        check_updates(cx, game, false, |_, _, _| {});
    }
}

// Reloads the game's mods, merging overlapping refreshes into one more run, and ignores unknown games.
pub fn refresh(cx: &mut Cx<'_>, game: &str) {
    let Ok(id) = game.parse::<GameId>() else {
        return;
    };
    mark(cx);
    if !cx.stores.mods.begin_refresh(game) {
        return;
    }
    let game = game.to_string();
    fetch_mods(cx, id, move |cx, _, status, listed| {
        let (finished, follow) = cx.stores.mods.finish_refresh(&game, status, listed);
        if finished.applied {
            mark(cx);
            follow_up(cx, &game, follow);
        }
        if finished.again {
            refresh(cx, &game);
        }
    });
}

// Reloads the game's mods only when it is the game last asked for.
pub fn refresh_if_current(cx: &mut Cx<'_>, game: &str) {
    if cx.stores.mods.is_requested(game) {
        refresh(cx, game);
    }
}

pub struct PreparedMods {
    pub game: String,
    pub status: ModsStatus,
    listed: Option<Vec<ModEntry>>,
}

// Fetches a game's mods without showing them yet, so a page can commit them when it opens.
pub fn prepare(cx: &mut Cx<'_>, id: GameId, then: impl FnOnce(&mut Cx<'_>, &mut Screens, PreparedMods) + 'static) {
    cx.stores.mods.requested_game = Some(id.as_str().to_string());
    mark(cx);
    fetch_mods(cx, id, move |cx, screens, status, listed| {
        then(cx, screens, PreparedMods { game: id.as_str().to_string(), status, listed });
    });
}

// Shows prepared mods unless another game has been asked for since.
pub fn commit(cx: &mut Cx<'_>, prepared: PreparedMods) {
    if cx.stores.mods.requested_game.as_deref() != Some(prepared.game.as_str()) {
        return;
    }
    let follow = cx.stores.mods.apply_fetched(&prepared.game, prepared.status, prepared.listed);
    mark(cx);
    follow_up(cx, &prepared.game, follow);
}

// Checks the game's GameBanana mods for updates and keeps only the newest check's answer.
pub fn check_updates(
    cx: &mut Cx<'_>,
    game: &str,
    force: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<ModUpdate>>) + 'static,
) {
    let token = cx.stores.mods.begin_updates();
    mark(cx);
    let id = game.to_string();
    check_mod_updates(cx, game, force, move |cx, screens, updates| {
        if cx.stores.mods.updates_checked(token, &id, updates.clone()) {
            mark(cx);
        }
        then(cx, screens, updates);
    });
}

// Reads the master mods switch from the backend.
pub fn hydrate_master_enabled(cx: &mut Cx<'_>) {
    get_mods_master_enabled(cx, |cx, _, enabled| {
        cx.stores.mods.master_enabled = enabled;
        mark(cx);
    });
}

// Sets the shown mod install progress.
pub fn set_progress(cx: &mut Cx<'_>, progress: Option<ModProgress>) {
    cx.stores.mods.progress = progress;
    mark(cx);
}

// Takes an install progress event, clearing it when done and reloading the mods of the current game.
pub fn mod_progress(cx: &mut Cx<'_>, progress: ModProgress) {
    let done = progress.done && !progress.failed;
    let game = progress.game_id.clone();
    if done {
        cx.stores.mods.installed_game = Some(game.clone());
    }
    set_progress(cx, (!progress.done).then_some(progress));
    if done && cx.stores.mods.current_game() == Some(game.as_str()) {
        refresh(cx, &game);
    }
}

// Applies a change to the mods store and marks it as changed.
pub fn edit(cx: &mut Cx<'_>, change: impl FnOnce(&mut ModsStore)) {
    change(&mut cx.stores.mods);
    mark(cx);
}

// Reads the game's reload mods shortcut once, trying again later if the loader settings were empty.
pub fn load_reload_key(cx: &mut Cx<'_>, id: GameId) {
    let game = id.as_str().to_string();
    if !cx.stores.mods.reload_keys_requested.insert(game.clone()) {
        return;
    }
    get_loader_settings(cx, Some(id), move |cx, _, read| {
        if read.rows.is_empty() {
            cx.stores.mods.reload_keys_requested.remove(&game);
            return;
        }
        let row = read.rows.iter().find(|row| row.id == "reloadMods");
        let Some(accelerator) =
            row.and_then(|row| row.accelerator.as_deref()).map(str::trim).filter(|key| !key.is_empty())
        else {
            return;
        };
        cx.stores.mods.reload_keys.insert(game, accelerator.to_string());
        mark(cx);
    });
}

// Forgets the game's reload shortcut and reads it again if it had been read before.
pub fn reload_key_changed(cx: &mut Cx<'_>, id: GameId) {
    let store = &mut cx.stores.mods;
    let was = store.reload_keys_requested.remove(id.as_str());
    store.reload_keys.remove(id.as_str());
    if was {
        load_reload_key(cx, id);
    }
}

// ------------ Mod Profiles Store ------------
// A game's mod profiles and which one is active, plus create, rename, duplicate, delete and apply. Overlapping
// refreshes are merged into one request; a rename shows at once and goes back if it fails; one apply at a time.

#[derive(Default)]
pub struct ProfilesStore {
    pub profiles: Vec<ModProfile>,
    pub active_id: String,
    pub loaded_game: Option<String>,
    pub requested_game: Option<String>,
    pub applying: Option<String>,
    flights: Flights,
}

impl ProfilesStore {
    // Tells whether the game's profiles are both loaded and still the ones asked for.
    fn showing(&self, game: &str) -> bool {
        self.loaded_game.as_deref() == Some(game) && self.requested_game.as_deref() == Some(game)
    }

    // Stores the game's profiles and active profile, empty when the read failed.
    pub fn apply_list(&mut self, game: &str, list: Option<ModProfileList>) {
        let list = list.unwrap_or_default();
        self.profiles = list.profiles;
        self.active_id = list.active_id;
        self.loaded_game = Some(game.to_string());
    }

    // Makes the game the requested one for profiles and tells whether a fetch should start now.
    pub fn begin_refresh(&mut self, game: &str) -> bool {
        self.requested_game = Some(game.to_string());
        self.flights.begin(game)
    }

    // Applies a fetched profile list unless a newer request superseded it, and says whether to fetch again.
    pub fn finish_refresh(&mut self, game: &str, list: Option<ModProfileList>) -> Finished {
        let stale = self.flights.queued(game) || self.requested_game.as_deref() != Some(game);
        let again = self.flights.finish(game) && self.requested_game.as_deref() == Some(game);
        if !stale {
            self.apply_list(game, list);
        }
        Finished { applied: !stale, again }
    }

    // Renames a profile in the shown list and returns the list as it was before.
    pub fn rename_local(&mut self, profile_id: &str, name: &str) -> Vec<ModProfile> {
        let previous = self.profiles.clone();
        for profile in self.profiles.iter_mut().filter(|p| p.id == profile_id) {
            profile.name = name.to_string();
        }
        previous
    }

    // Replaces a profile with its updated members and counts, only while that game's profiles show.
    pub fn patch_members(&mut self, game: &str, profile_id: &str, updated: ModProfile, counts: ProfileCounts) {
        if !self.showing(game) {
            return;
        }
        for profile in self.profiles.iter_mut().filter(|p| p.id == profile_id) {
            let mod_count = counts.mod_count.unwrap_or(updated.mod_ids.len() as f64);
            let resolved_count = counts.resolved_count.unwrap_or(profile.resolved_count);
            *profile = ModProfile { mod_count, resolved_count, ..updated.clone() };
        }
    }
}

// Marks the profiles store as changed for this turn.
fn mark_profiles(cx: &mut Cx<'_>) {
    cx.stores.changed.insert(Changed::PROFILES);
}

// Reloads the game's mod profiles, merging overlapping refreshes, and ignores unknown games.
pub fn refresh_profiles(cx: &mut Cx<'_>, game: &str) {
    let Ok(id) = game.parse::<GameId>() else {
        return;
    };
    mark_profiles(cx);
    if !cx.stores.profiles.begin_refresh(game) {
        return;
    }
    let game = game.to_string();
    list_mod_profiles(cx, id, move |cx, _, list| {
        let finished = cx.stores.profiles.finish_refresh(&game, list);
        if finished.applied {
            mark_profiles(cx);
        }
        if finished.again {
            refresh_profiles(cx, &game);
        }
    });
}

// Reloads the game's mod profiles only when it is the game last asked for.
pub fn refresh_profiles_if_current(cx: &mut Cx<'_>, game: &str) {
    if cx.stores.profiles.requested_game.as_deref() == Some(game) {
        refresh_profiles(cx, game);
    }
}

pub struct PreparedProfiles {
    pub game: String,
    list: Option<ModProfileList>,
}

// Fetches a game's mod profiles without showing them yet, so a page can commit them when it opens.
pub fn prepare_profiles(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, PreparedProfiles) + 'static,
) {
    cx.stores.profiles.requested_game = Some(id.as_str().to_string());
    mark_profiles(cx);
    list_mod_profiles(cx, id, move |cx, screens, list| {
        then(cx, screens, PreparedProfiles { game: id.as_str().to_string(), list });
    });
}

// Shows prepared profiles unless another game has been asked for since.
pub fn commit_profiles(cx: &mut Cx<'_>, prepared: PreparedProfiles) {
    if cx.stores.profiles.requested_game.as_deref() != Some(prepared.game.as_str()) {
        return;
    }
    cx.stores.profiles.apply_list(&prepared.game, prepared.list);
    mark_profiles(cx);
}

// Creates a mod profile and reloads the list when it worked.
pub fn create_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    name: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ModProfile>) + 'static,
) {
    create_mod_profile(cx, id, name, move |cx, screens, created| {
        if created.is_some() {
            refresh_profiles_if_current(cx, id.as_str());
        }
        then(cx, screens, created);
    });
}

// Renames a profile at once and puts the old name back if the backend refuses.
pub fn rename_profile(cx: &mut Cx<'_>, id: GameId, profile_id: &str, name: &str) {
    let previous = cx.stores.profiles.rename_local(profile_id, name);
    mark_profiles(cx);
    rename_mod_profile(cx, id, profile_id, name, move |cx, _, ok| {
        if !ok {
            cx.stores.profiles.profiles = previous;
            mark_profiles(cx);
        }
    });
}

// Deletes a mod profile and reloads the list when it worked.
pub fn remove_profile(cx: &mut Cx<'_>, id: GameId, profile_id: &str) {
    delete_mod_profile(cx, id, profile_id, move |cx, _, ok| {
        if ok {
            refresh_profiles_if_current(cx, id.as_str());
        }
    });
}

// Duplicates a mod profile and reloads the list when it worked.
pub fn duplicate_profile(cx: &mut Cx<'_>, id: GameId, profile_id: &str) {
    duplicate_mod_profile(cx, id, profile_id, move |cx, _, copy| {
        if copy.is_some() {
            refresh_profiles_if_current(cx, id.as_str());
        }
    });
}

// Applies a mod profile, answering nothing at once when another apply is still running.
pub fn apply_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ApplyProfileResult>) + 'static,
) {
    if cx.stores.profiles.applying.is_some() {
        cx.after(std::time::Duration::ZERO, move |cx, screens| then(cx, screens, None));
        return;
    }
    cx.stores.profiles.applying = Some(profile_id.to_string());
    mark_profiles(cx);
    apply_mod_profile(cx, id, profile_id, move |cx, screens, result| {
        if let Some(result) = result.as_ref().filter(|_| cx.stores.profiles.showing(id.as_str())) {
            cx.stores.profiles.active_id = result.active_id.clone();
        }
        cx.stores.profiles.applying = None;
        mark_profiles(cx);
        refresh_profiles_if_current(cx, id.as_str());
        then(cx, screens, result);
    });
}

// Adds and removes a profile's mods, patches the shown profile and reloads the list.
pub fn set_profile_members(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    add: Vec<String>,
    remove: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let profile = profile_id.to_string();
    set_mod_profile_members(cx, id, profile_id, add, remove, move |cx, screens, updated| {
        let Some((updated, counts)) = updated else {
            return then(cx, screens, false);
        };
        cx.stores.profiles.patch_members(id.as_str(), &profile, updated, counts);
        mark_profiles(cx);
        refresh_profiles_if_current(cx, id.as_str());
        then(cx, screens, true);
    });
}

// Reloads the mods and profiles shown when the backend says a game's mods changed.
pub fn mods_status_changed(cx: &mut Cx<'_>, changed: Option<&str>) {
    let target =
        cx.stores.mods.current_game().map_or_else(|| cx.stores.ui.active_game.as_str().to_string(), str::to_string);
    if changed.is_none_or(|changed| changed == target) {
        refresh(cx, &target);
    }
    let profiles = &cx.stores.profiles;
    let profiles_target = profiles.requested_game.clone().or_else(|| profiles.loaded_game.clone());
    if let Some(target) = profiles_target.filter(|target| changed.is_none_or(|changed| changed == target)) {
        refresh_profiles(cx, &target);
    }
}

// ------------ Tests ------------
// Refreshes when the game changes or a read fails, the follow-ups after a load, and when old install progress is
// cleared.

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> ModsStatus {
        ModsStatus { supports_mods: true, master_enabled: true, ..ModsStatus::default() }
    }

    fn entry(mod_id: &str) -> ModEntry {
        ModEntry {
            mod_id: mod_id.to_string(),
            name: mod_id.to_string(),
            folder_name: mod_id.to_string(),
            enabled: true,
            ..ModEntry::default()
        }
    }

    fn progress(game: &str) -> ModProgress {
        ModProgress {
            game_id: game.to_string(),
            message: "Downloading".to_string(),
            percentage: 40.0,
            done: false,
            failed: false,
        }
    }

    fn keys(list: &[&str]) -> HashSet<String> {
        list.iter().map(|key| key.to_string()).collect()
    }

    #[test]
    fn keeps_the_newer_game_when_an_older_refresh_finishes_last() {
        let mut store = ModsStore::default();
        assert!(store.begin_refresh("wuwa"));
        assert!(store.begin_refresh("zzz"));
        let (zzz, _) = store.finish_refresh("zzz", status(), Some(vec![entry("b")]));
        let (wuwa, _) = store.finish_refresh("wuwa", status(), Some(vec![entry("a")]));
        assert_eq!((zzz.applied, wuwa.applied, wuwa.again), (true, false, false));
        assert_eq!(store.loaded_game.as_deref(), Some("zzz"));
        assert_eq!(store.mods.iter().map(|m| m.mod_id.as_str()).collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    fn a_refresh_during_one_runs_once_more_and_drops_the_first_answer() {
        let mut store = ModsStore::default();
        assert!(store.begin_refresh("wuwa"));
        assert!(!store.begin_refresh("wuwa"));
        assert!(!store.begin_refresh("wuwa"));
        let (first, _) = store.finish_refresh("wuwa", status(), Some(vec![entry("old")]));
        assert_eq!(first, Finished { applied: false, again: true });
        assert!(store.begin_refresh("wuwa"));
        let (second, _) = store.finish_refresh("wuwa", status(), Some(vec![entry("new")]));
        assert_eq!(second, Finished { applied: true, again: false });
        assert_eq!(store.mods[0].mod_id, "new");
    }

    #[test]
    fn refreshing_if_current_ignores_a_game_the_store_has_moved_away_from() {
        let mut store = ModsStore::default();
        store.begin_refresh("zzz");
        store.finish_refresh("zzz", status(), Some(Vec::new()));
        assert!(!store.is_requested("wuwa"));
        assert!(store.is_requested("zzz"));
        assert_eq!(store.requested_game.as_deref(), Some("zzz"));
    }

    #[test]
    fn flags_a_failed_mods_read_instead_of_showing_an_empty_folder() {
        let mut store = ModsStore::default();
        store.begin_refresh("wuwa");
        store.finish_refresh("wuwa", status(), None);
        assert!(store.mods_error && store.mods.is_empty());
    }

    #[test]
    fn backfills_and_checks_updates_once_per_game_with_gamebanana_mods() {
        let mut store = ModsStore::default();
        let gamebanana = || {
            let mut m = entry("g");
            m.source.kind = ModSourceKind::Gamebanana;
            m
        };
        let follow = store.apply_fetched("wuwa", status(), Some(vec![gamebanana()]));
        assert_eq!(follow, FollowUps { backfill: true, check_updates: true });
        let again = store.apply_fetched("wuwa", status(), Some(vec![gamebanana()]));
        assert_eq!(again, FollowUps::default());
        let plain = store.apply_fetched("zzz", status(), Some(vec![entry("a")]));
        assert_eq!(plain, FollowUps::default());
    }

    #[test]
    fn only_the_newest_update_check_lands() {
        let mut store = ModsStore::default();
        let old = store.begin_updates();
        let new = store.begin_updates();
        assert!(!store.updates_checked(old, "wuwa", Some(Vec::new())));
        assert!(store.checking_updates);
        assert!(store.updates_checked(new, "wuwa", None));
        assert!(!store.checking_updates && store.updates_game.is_none());
    }

    #[test]
    fn clears_progress_the_backend_no_longer_runs_and_this_page_is_not_installing() {
        assert!(progress_outlived(Some(&progress("wuwa")), "wuwa", &HashSet::new(), Some(false)));
    }

    #[test]
    fn keeps_progress_while_the_backend_still_runs_it_or_this_page_is_installing() {
        assert!(!progress_outlived(Some(&progress("wuwa")), "wuwa", &HashSet::new(), Some(true)));
        assert!(!progress_outlived(Some(&progress("wuwa")), "wuwa", &keys(&["wuwa:12:34"]), Some(false)));
    }

    #[test]
    fn keeps_progress_when_the_backend_could_not_be_asked() {
        assert!(!progress_outlived(Some(&progress("wuwa")), "wuwa", &HashSet::new(), None));
    }

    #[test]
    fn leaves_other_games_progress_and_an_empty_slot_alone() {
        assert!(!progress_outlived(Some(&progress("wuwa")), "zzz", &HashSet::new(), Some(false)));
        assert!(!progress_outlived(None, "wuwa", &HashSet::new(), Some(false)));
        assert!(progress_outlived(Some(&progress("wuwa")), "wuwa", &keys(&["zzz:1:2"]), Some(false)));
        assert_eq!(mod_install_key("wuwa", 12, 34), "wuwa:12:34");
    }

    #[test]
    fn a_profile_refresh_keeps_the_newer_game_and_a_member_change_patches_only_a_shown_profile() {
        let mut store = ProfilesStore::default();
        store.begin_refresh("wuwa");
        store.begin_refresh("zzz");
        let profile = |id: &str, count: f64| ModProfile {
            id: id.to_string(),
            mod_count: count,
            resolved_count: 2.0,
            ..ModProfile::default()
        };
        let list = ModProfileList {
            game_id: "zzz".to_string(),
            profiles: vec![profile("p1", 2.0)],
            active_id: "p1".to_string(),
        };
        assert!(store.finish_refresh("zzz", Some(list)).applied);
        assert!(!store.finish_refresh("wuwa", None).applied);
        let updated =
            ModProfile { mod_ids: vec!["a".to_string(), "b".to_string(), "c".to_string()], ..profile("p1", 0.0) };
        store.patch_members("wuwa", "p1", updated.clone(), ProfileCounts::default());
        assert_eq!(store.profiles[0].mod_count, 2.0);
        store.patch_members("zzz", "p1", updated.clone(), ProfileCounts::default());
        assert_eq!((store.profiles[0].mod_count, store.profiles[0].resolved_count), (3.0, 2.0));
        let emptied = ProfileCounts { mod_count: Some(3.0), resolved_count: Some(0.0) };
        store.patch_members("zzz", "p1", updated, emptied);
        assert_eq!((store.profiles[0].mod_count, store.profiles[0].resolved_count), (3.0, 0.0));
        let before = store.rename_local("p1", "Main");
        assert_eq!((before[0].name.as_str(), store.profiles[0].name.as_str()), ("", "Main"));
    }

    #[test]
    fn local_patches_change_only_the_named_mods() {
        let mut store = ModsStore::default();
        store.mods = vec![entry("a"), entry("b")];
        store.set_mods_enabled_local(&["a".to_string()], false);
        store.patch_mod_local("b", None, Some("B2"));
        assert_eq!((store.mods[0].enabled, store.mods[1].folder_name.as_str()), (false, "B2"));
        store.add_pending("wuwa", 0);
        assert!(store.pending.is_empty());
        store.add_pending("wuwa", 2);
        store.add_pending("wuwa", 1);
        assert_eq!(store.pending["wuwa"], 3);
        store.clear_pending("wuwa");
        assert_eq!(store.pending["wuwa"], 0);
    }
}
