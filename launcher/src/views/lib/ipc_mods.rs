// ------------ Mods Bridge ------------
// Typed calls and readers for mod support: a game's status, the loader's settings, importing and toggling mods, mod
// profiles (named sets of mods you can swap between), the mods folder and mod install progress.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{json, Value};

use super::ipc::{get_config_value, id_of, parse, set_config_value, string, vocab};
use super::rpc::{self, Reply};
use crate::views::app::{Cx, Screens};
use crate::views::data::games::GameId;

// ------------ Mods ------------
// Mod support for a game, the loader's own settings, and the installed mods with their profiles.

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModSupportedGame {
    pub id: String,
    pub variant: String,
    pub game_banana_id: Option<f64>,
    pub installed: bool,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ModGameSetting {
    pub key: String,
    pub label: String,
    pub description: String,
    pub value: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModsStatus {
    pub master_enabled: bool,
    pub game_enabled: bool,
    pub game_id: String,
    pub supports_mods: bool,
    pub experimental: bool,
    pub forces_dx11: bool,
    pub loaded_in_game: bool,
    pub variant: Option<String>,
    pub toolchain_installed: bool,
    pub toolchain_path: String,
    pub is_default: bool,
    pub versions: HashMap<String, String>,
    pub tools_installing: bool,
    pub progress_running: Option<bool>,
    pub supported_games: Vec<ModSupportedGame>,
    pub game_settings: Vec<ModGameSetting>,
}

impl Default for ModsStatus {
    // Returns the status of a game without mod support, with the default mods folder.
    fn default() -> ModsStatus {
        ModsStatus {
            master_enabled: false,
            game_enabled: false,
            game_id: String::new(),
            supports_mods: false,
            experimental: false,
            forces_dx11: false,
            loaded_in_game: false,
            variant: None,
            toolchain_installed: false,
            toolchain_path: String::new(),
            is_default: true,
            versions: HashMap::new(),
            tools_installing: false,
            progress_running: None,
            supported_games: Vec::new(),
            game_settings: Vec::new(),
        }
    }
}

// Reads a game's mod status, falling back to no mod support when the read failed.
pub fn mods_status(raw: Option<&Value>) -> ModsStatus {
    raw.map(parse).unwrap_or_default()
}

// Reads the game's mod support, loader and toolchain status and hands it to the caller.
pub fn get_mods_status(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, ModsStatus) + 'static,
) {
    rpc::read(cx, "mods-status", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, mods_status(reply.as_ref().map(Reply::value)));
    });
}

// Reads whether mods are switched on for the launcher as a whole.
pub fn get_mods_master_enabled(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static) {
    get_config_value(cx, "behavior.modsEnabled", move |cx, screens, value| {
        then(cx, screens, value == Some(Value::Bool(true)));
    });
}

// Saves one of the game's own mod settings without telling the caller how it went.
pub fn set_mod_game_setting(cx: &mut Cx<'_>, id: GameId, key: &str, value: bool) {
    set_config_value(cx, &format!("games.{}.{key}", id.as_str()), json!(value), |_, _, _| {});
}

vocab!(LoaderSettingKind {
    #[default]
    Bool = "bool",
    Millis = "millis",
    Key = "key",
    Choice = "choice",
});

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct LoaderOption {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct LoaderSetting {
    pub id: String,
    pub label: String,
    pub description: String,
    pub kind: LoaderSettingKind,
    pub options: Option<Vec<LoaderOption>>,
    pub value: String,
    pub accelerator: Option<String>,
    pub default_accelerator: Option<String>,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LoaderSettings {
    pub game_id: Option<String>,
    pub rows: Vec<LoaderSetting>,
}

// Reads the loader's settings rows and the game they belong to, empty when the read failed.
pub fn loader_settings(raw: Option<&Value>) -> LoaderSettings {
    let Some(raw) = raw else {
        return LoaderSettings::default();
    };
    LoaderSettings {
        game_id: raw.get("gameId").and_then(Value::as_str).map(str::to_string),
        rows: raw.get("settings").map(parse).unwrap_or_default(),
    }
}

// Builds the arguments for a loader settings read, empty for the shared settings.
pub fn loader_settings_args(id: Option<GameId>) -> Vec<Value> {
    id.map(|id| json!(id.as_str())).into_iter().collect()
}

// Reads the loader's settings for a game, or the shared ones when no game is given.
pub fn get_loader_settings(
    cx: &mut Cx<'_>,
    id: Option<GameId>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, LoaderSettings) + 'static,
) {
    rpc::read(cx, "mod-ini-settings", loader_settings_args(id), move |cx, screens, reply| {
        then(cx, screens, loader_settings(reply.as_ref().map(Reply::value)));
    });
}

#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub ok: bool,
    pub error: Option<String>,
}

// Saves one loader setting, reporting a failure unless asked to stay quiet.
pub fn set_loader_setting(
    cx: &mut Cx<'_>,
    game_id: Option<&str>,
    id: &str,
    value: &str,
    quiet: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Saved) + 'static,
) {
    let label = (!quiet).then_some("actions.failed.saveLoaderSetting");
    let args = vec![json!(game_id), json!(id), json!(value)];
    rpc::action(cx, label, "set-mod-ini-setting", args, move |cx, screens, reply| {
        then(cx, screens, Saved { ok: reply.ok(), error: reply.error() });
    });
}

vocab!(ModSourceKind {
    #[default]
    Archive = "archive",
    Gamebanana = "gamebanana",
    Manual = "manual",
});

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModSource {
    pub kind: ModSourceKind,
    pub gb_mod_id: Option<f64>,
    pub gb_file_id: Option<f64>,
    pub version: Option<String>,
    pub thumbnail_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModEntry {
    pub mod_id: String,
    pub folder_name: String,
    pub name: String,
    pub enabled: bool,
    pub size_bytes: Option<f64>,
    pub source: ModSource,
    pub version: Option<String>,
    pub installed_at: Option<String>,
    pub thumbnail_url: Option<String>,
}

// Reads the game's installed mods, handing the caller none when the read fails.
pub fn list_mods(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Vec<ModEntry>>) + 'static,
) {
    rpc::read(cx, "list-mods", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| reply.value().get("mods").map(parse).unwrap_or_default()));
    });
}

// Switches mods on or off for the game.
pub fn set_game_mods_enabled(cx: &mut Cx<'_>, id: GameId, enabled: bool) {
    let args = vec![json!(id.as_str()), json!(enabled)];
    rpc::action(cx, Some("actions.failed.saveSetting"), "set-game-mods-enabled", args, |_, _, _| {});
}

#[derive(Clone, Debug, PartialEq)]
pub enum Imported {
    Done { installed: Vec<String>, failed: Vec<String> },
    Cancelled,
}

// Reads an import reply into the installed and failed mods, cancelled, or none on failure.
pub fn imported(reply: &Reply) -> Option<Imported> {
    if reply.cancelled() {
        return Some(Imported::Cancelled);
    }
    let list = |name: &str| reply.get::<Vec<String>>(name).unwrap_or_default();
    reply.ok().then(|| Imported::Done { installed: list("installed"), failed: list("failed") })
}

// Imports mod archives for the game, asking the player to pick them when no paths are given.
pub fn import_mod_archive(
    cx: &mut Cx<'_>,
    id: GameId,
    paths: Option<Vec<String>>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<Imported>) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(paths)];
    rpc::action(cx, Some("actions.failed.importMod"), "import-mod-archive", args, move |cx, screens, reply| {
        then(cx, screens, imported(&reply));
    });
}

// Turns one mod on or off and hands back its folder name, which may change, or none on failure.
pub fn set_mod_enabled(
    cx: &mut Cx<'_>,
    id: GameId,
    folder_name: &str,
    enabled: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let label = if enabled { "actions.failed.enableMod" } else { "actions.failed.disableMod" };
    let (folder, args) = (folder_name.to_string(), vec![json!(id.as_str()), json!(folder_name), json!(enabled)]);
    rpc::action(cx, Some(label), "set-mod-enabled", args, move |cx, screens, reply| {
        let renamed = reply.succeeded().map(|reply| reply.get::<String>("folderName").unwrap_or(folder));
        then(cx, screens, renamed);
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModToggled {
    pub folder_name: String,
    pub previous_folder_name: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModFailure {
    pub folder_name: String,
    pub error: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct BulkToggleResult {
    pub changed: Vec<ModToggled>,
    pub failed: Vec<ModFailure>,
}

// Turns several mods on or off at once and hands back which changed and which failed.
pub fn set_mods_enabled_bulk(
    cx: &mut Cx<'_>,
    id: GameId,
    folder_names: Vec<String>,
    enabled: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<BulkToggleResult>) + 'static,
) {
    let label = if enabled { "actions.failed.enableMods" } else { "actions.failed.disableMods" };
    let args = vec![json!(id.as_str()), json!(folder_names), json!(enabled)];
    rpc::action(cx, Some(label), "set-mods-enabled-bulk", args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().map(|reply| parse(reply.value())));
    });
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModProfile {
    pub id: String,
    pub name: String,
    pub mod_ids: Vec<String>,
    pub created_at: String,
    pub mod_count: f64,
    pub resolved_count: f64,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ProfileCounts {
    pub mod_count: Option<f64>,
    pub resolved_count: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ModProfileList {
    pub game_id: String,
    pub profiles: Vec<ModProfile>,
    pub active_id: String,
}

// Reads the game's mod profiles and which one is active, or none when the read fails.
pub fn list_mod_profiles(
    cx: &mut Cx<'_>,
    id: GameId,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ModProfileList>) + 'static,
) {
    rpc::read(cx, "list-mod-profiles", vec![json!(id.as_str())], move |cx, screens, reply| {
        then(cx, screens, reply.map(|reply| parse(reply.value())));
    });
}

// Sends a profile command and hands the caller the profile it returns, or none on failure.
fn profile_call(
    cx: &mut Cx<'_>,
    label: &'static str,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ModProfile>) + 'static,
) {
    rpc::action(cx, Some(label), channel, args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().and_then(|reply| reply.value().get("profile").map(parse)));
    });
}

// Creates a mod profile with the given name for the game.
pub fn create_mod_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    name: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ModProfile>) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(name)];
    profile_call(cx, "actions.failed.createProfile", "create-mod-profile", args, then);
}

// Makes a copy of one of the game's mod profiles.
pub fn duplicate_mod_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ModProfile>) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(profile_id)];
    profile_call(cx, "actions.failed.duplicateProfile", "duplicate-mod-profile", args, then);
}

// Adds and removes mods in a profile and hands back the profile with its counts.
pub fn set_mod_profile_members(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    add: Vec<String>,
    remove: Vec<String>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<(ModProfile, ProfileCounts)>) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(profile_id), json!(add), json!(remove)];
    let label = Some("actions.failed.updateProfile");
    rpc::action(cx, label, "set-mod-profile-members", args, move |cx, screens, reply| {
        let raw = reply.succeeded().and_then(|reply| reply.value().get("profile").cloned());
        then(cx, screens, raw.map(|raw| (parse(&raw), parse(&raw))));
    });
}

// Sends a command, reporting a failure, and tells the caller whether it worked.
fn ok_action(
    cx: &mut Cx<'_>,
    label: &'static str,
    channel: &'static str,
    args: Vec<Value>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    rpc::action(cx, Some(label), channel, args, move |cx, screens, reply| then(cx, screens, reply.ok()));
}

// Renames one of the game's mod profiles and tells the caller whether it worked.
pub fn rename_mod_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    name: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(profile_id), json!(name)];
    ok_action(cx, "actions.failed.renameProfile", "rename-mod-profile", args, then);
}

// Deletes one of the game's mod profiles and tells the caller whether it worked.
pub fn delete_mod_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let args = vec![json!(id.as_str()), json!(profile_id)];
    ok_action(cx, "actions.failed.deleteProfile", "delete-mod-profile", args, then);
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ProfileMod {
    pub folder_name: String,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct ApplyProfileResult {
    pub active_id: String,
    pub enabled: Vec<ProfileMod>,
    pub disabled: Vec<ProfileMod>,
    pub failed: Vec<ModFailure>,
    pub missing: Vec<String>,
}

// Reads the result of applying a profile, keeping the asked profile as active if the reply names none.
pub fn applied_profile(reply: &Reply, profile_id: &str) -> ApplyProfileResult {
    let mut result: ApplyProfileResult = parse(reply.value());
    if result.active_id.is_empty() {
        result.active_id = profile_id.to_string();
    }
    result
}

// Applies a mod profile and hands back which mods were turned on, off, failed or missing.
pub fn apply_mod_profile(
    cx: &mut Cx<'_>,
    id: GameId,
    profile_id: &str,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<ApplyProfileResult>) + 'static,
) {
    let (profile, args) = (profile_id.to_string(), vec![json!(id.as_str()), json!(profile_id)]);
    rpc::action(cx, Some("actions.failed.applyProfile"), "apply-mod-profile", args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().map(|reply| applied_profile(&reply, &profile)));
    });
}

// Deletes one of the game's mods by folder, and by mod id when one is known.
pub fn delete_mod(
    cx: &mut Cx<'_>,
    id: GameId,
    folder_name: &str,
    mod_id: Option<&str>,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, bool) + 'static,
) {
    let mut args = vec![json!(id.as_str()), json!(folder_name)];
    args.extend(mod_id.filter(|mod_id| !mod_id.is_empty()).map(|mod_id| json!(mod_id)));
    ok_action(cx, "actions.failed.deleteMod", "delete-mod", args, then);
}

// ------------ Mods Folder ------------
// Opening and choosing the mods folder, and the progress of a mod install.

// Opens the game's mods folder.
pub fn open_mods_folder(cx: &mut Cx<'_>, id: GameId) {
    ok_action(cx, "actions.failed.openModsFolder", "open-mods-folder", vec![json!(id.as_str())], |_, _, _| {});
}

// Picks a new mods folder or resets it to the default, handing back the folder now in use.
fn mods_path(
    cx: &mut Cx<'_>,
    label: &'static str,
    pick: bool,
    then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static,
) {
    let args = vec![if pick { json!("pick") } else { Value::Null }];
    rpc::action(cx, Some(label), "set-mods-path", args, move |cx, screens, reply| {
        then(cx, screens, reply.succeeded().and_then(|reply| reply.get("path")));
    });
}

// Lets the player choose a new mods folder and hands back the folder now in use.
pub fn choose_mods_path(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    mods_path(cx, "actions.failed.changeModsFolder", true, then);
}

// Puts the mods folder back to the default and hands back the folder now in use.
pub fn reset_mods_path(cx: &mut Cx<'_>, then: impl FnOnce(&mut Cx<'_>, &mut Screens, Option<String>) + 'static) {
    mods_path(cx, "actions.failed.resetModsFolder", false, then);
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModProgress {
    pub game_id: String,
    pub message: String,
    pub percentage: f64,
    pub done: bool,
    pub failed: bool,
}

// Reads a mod install progress event, defaulting any missing field.
pub fn mod_progress(p: &Value) -> ModProgress {
    let message = match p.get("message") {
        None | Some(Value::Null) => String::new(),
        Some(other) => other.as_str().map_or_else(|| other.to_string(), str::to_string),
    };
    ModProgress {
        game_id: id_of(p),
        message,
        percentage: p.get("percentage").and_then(Value::as_f64).unwrap_or(0.0),
        done: p.get("done") == Some(&Value::Bool(true)),
        failed: p.get("failed") == Some(&Value::Bool(true)),
    }
}

// Reads the id of the game whose loader settings changed.
pub fn mod_ini_changed(p: &Value) -> String {
    string(&p["gameId"])
}

// Reads the id of the game whose mod status changed, or none without one.
pub fn mods_status_changed(p: &Value) -> Option<String> {
    p.get("gameId").and_then(Value::as_str).filter(|id| !id.is_empty()).map(str::to_string)
}

// ------------ Tests ------------
// The readers' defaults: mod status, loader settings, imports, profiles and progress.

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_status_read_gives_the_no_mods_status() {
        let none = mods_status(None);
        assert!(!none.master_enabled && !none.supports_mods && none.is_default);
        let some = mods_status(Some(&json!({ "success": true, "masterEnabled": true, "gameId": "zzz" })));
        assert!(some.master_enabled && some.is_default);
        assert_eq!(some.game_id, "zzz");
    }

    #[test]
    fn loader_settings_read_their_rows_and_kinds() {
        let raw = json!({ "gameId": "wuwa", "settings": [{ "id": "reloadMods", "kind": "key", "value": "F10" }] });
        let read = loader_settings(Some(&raw));
        assert_eq!(read.game_id.as_deref(), Some("wuwa"));
        assert_eq!(read.rows[0].kind, LoaderSettingKind::Key);
        assert_eq!(read.rows[0].min, None);
        assert_eq!(loader_settings(None), LoaderSettings::default());
        assert_eq!(loader_settings_args(None), Vec::<Value>::new());
        assert_eq!(loader_settings_args(Some(GameId::Zzz)), vec![json!("zzz")]);
    }

    #[test]
    fn an_import_is_cancelled_done_or_failed() {
        assert_eq!(imported(&Reply::new(json!({ "success": false, "cancelled": true }))), Some(Imported::Cancelled));
        assert_eq!(imported(&Reply::new(json!({ "success": false, "error": "Bad zip." }))), None);
        let done = imported(&Reply::new(json!({ "success": true, "installed": ["A"] })));
        assert_eq!(done, Some(Imported::Done { installed: vec!["A".to_string()], failed: Vec::new() }));
    }

    #[test]
    fn an_applied_profile_keeps_its_own_id_when_the_reply_has_none() {
        let reply = Reply::new(json!({ "success": true, "enabled": [{ "folderName": "A" }] }));
        let result = applied_profile(&reply, "p1");
        assert_eq!(result.active_id, "p1");
        assert_eq!(result.enabled[0].folder_name, "A");
        assert!(result.missing.is_empty());
    }

    #[test]
    fn mod_progress_defaults_every_missing_field() {
        let progress = mod_progress(&json!({ "gameId": "wuwa", "percentage": 40, "done": "yes" }));
        assert_eq!(progress, ModProgress { game_id: "wuwa".to_string(), percentage: 40.0, ..ModProgress::default() });
        assert_eq!(mod_progress(&Value::Null), ModProgress::default());
        assert_eq!(mods_status_changed(&json!({})), None);
        assert_eq!(mods_status_changed(&json!({ "gameId": "zzz" })).as_deref(), Some("zzz"));
        assert_eq!(mod_ini_changed(&json!({ "gameId": "zzz", "settingId": "x" })), "zzz");
    }
}
