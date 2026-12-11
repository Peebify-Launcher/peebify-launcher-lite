// ------------ Mod Library ------------
// Installed mods for the games that support them: the mods folder and its library file, mod progress, and the commands
// behind the Mods page and the mod loader. Scanning is below; importing and toggling are in files.rs.

pub(crate) mod files;
pub(crate) mod fps_unlock;
pub(crate) mod game_settings;
pub(crate) mod gamebanana;
pub(crate) mod profiles;
pub(crate) mod xxmi;
pub(crate) mod xxmi_tools;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::backend::library::game_profiles;
use crate::backend::mods::files::{install_archive, mod_ids_for_folders, ArchiveOptions};
use crate::backend::system::fs_util::dialog::Pick;
use crate::backend::system::fs_util::{self};
use crate::backend::system::host::{self, App};
use crate::backend::{arg_str, err_response, ok_with, resolve_profile};

const PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_millis(120);

type ProgressMarks = std::collections::BTreeMap<String, (std::time::Instant, String)>;

static LAST_PROGRESS: parking_lot::Mutex<ProgressMarks> =
    parking_lot::Mutex::new(std::collections::BTreeMap::new());

// Tells whether a progress update should go out now, holding back a repeat of the same message.
fn progress_due(
    last: &mut ProgressMarks,
    game_id: &str,
    message: &str,
    done: bool,
    now: std::time::Instant,
) -> bool {
    if done {
        last.remove(game_id);
        return true;
    }
    if last
        .get(game_id)
        .is_some_and(|(t, m)| m == message && now.duration_since(*t) < PROGRESS_INTERVAL)
    {
        return false;
    }
    last.insert(game_id.to_string(), (now, message.to_string()));
    true
}

// Sends a mod progress event for a game, throttled, where a percent outside 0 to 100 means done.
pub(crate) fn publish_progress(app: &App, game_id: &str, message: &str, percent: f64) {
    let done = !(0.0..100.0).contains(&percent);

    if !progress_due(
        &mut LAST_PROGRESS.lock(),
        game_id,
        message,
        done,
        std::time::Instant::now(),
    ) {
        return;
    }

    let _ = app.emit(
        "mods-progress",
        json!({
            "gameId": game_id,
            "message": message,
            "percentage": percent,
            "done": done,
            "failed": percent < 0.0,
        }),
    );
}

// Tells whether a game has mod progress showing that has not finished yet.
fn progress_running(game_id: &str) -> bool {
    LAST_PROGRESS.lock().contains_key(game_id)
}

// Sends the final progress event for a game, marked as failed or complete.
pub(crate) fn finish_progress(app: &App, game_id: &str, failed: bool) {
    publish_progress(app, game_id, "", if failed { -1.0 } else { 100.0 });
}

// Tells the Mods page that a game's mod list changed and should be read again.
pub(super) fn notify_mods_changed(app: &App, game_id: &str) {
    let _ = app.emit("mods-status-changed", json!({ "gameId": game_id }));
}

// ------------ Mod Folders and Library File ------------
// A disabled mod is just a folder renamed with a DISABLED prefix. Each mod also gets a stable id, and extra
// details (names, sizes, thumbnails, where it came from) are kept in library.json next to the mods.
const DISABLED_PREFIX: &str = "DISABLED ";

const DISABLED_MARK: &str = "DISABLED";

const LIBRARY_FILE: &str = "library.json";

const ROOTS_KEY: &str = "_roots";

pub(crate) const PARKED_KEY: &str = "_parked";

const REPLACED_PREFIX: &str = ".peebify-old-";

const KEPT_PREFIX: &str = ".peebify-prev-";

const SPENT_PREFIX: &str = ".peebify-spent-";

const MAX_UNPACKED_BYTES: u64 = 30 << 30;

const UNPACK_HEADROOM: u64 = 1 << 30;

// Returns the mods folder under the user data folder, where the library file lives.
fn mods_root(app: &App) -> PathBuf {
    let state = app.backend();
    state.user_data.join("mods")
}

// Returns the folder the mod loader tools are installed in, from the settings.
pub(crate) fn toolchain_root(app: &App) -> PathBuf {
    let state = app.backend();
    xxmi::root(&state.config, &state.user_data)
}

// Tells whether the master mod support switch is on.
pub fn master_enabled(app: &App) -> bool {
    app.backend()
        .config
        .get("behavior.modsEnabled")
        == Value::Bool(true)
}

// Tells whether mods will load for a game: master switch, game switch and its loader all present.
pub fn active_for(app: &App, profile_id: &str, profile: &Value) -> bool {
    let Some(variant) = game_profiles::mod_variant(profile) else {
        return false;
    };
    if !master_enabled(app) {
        return false;
    }
    if app
        .backend()
        .config
        .get(&format!("games.{profile_id}.modsEnabled"))
        != Value::Bool(true)
    {
        return false;
    }
    xxmi::variant_installed(&toolchain_root(app), variant)
}

// ------------ After A Game Update ------------
// A game update can break mods, so the loader's updater and the GameBanana check run right away, and the next modded
// launch tells once that some mods may need updates.

const NOTICE_AFTER_UPDATE: &str = "modsNoticeAfterUpdate";

// Wakes the mod loader's updater and the GameBanana check for a modded game that was just updated.
pub(crate) fn after_game_update(app: &App, game_id: &str) {
    if !active_for(app, game_id, game_profiles::profile(game_id)) {
        return;
    }
    log::info!("mods: {game_id} was updated, so the mod tools and its GameBanana mods are checked now.");
    let key = format!("games.{game_id}.{NOTICE_AFTER_UPDATE}");
    crate::backend::system::config::set_config_value(app, &key, json!(true));
    xxmi_tools::wake();
    let (app, game_id) = (app.clone(), game_id.to_string());
    host::spawn(async move {
        if let Err(e) = gamebanana::check_updates(&app, &[json!(game_id), json!(true)]).await {
            log::info!("mods: the GameBanana check after {game_id}'s update failed: {e}");
        }
    });
}

// Tells once, at the first modded launch after the game was updated, that a notice is due.
pub(crate) fn take_update_notice(app: &App, game_id: &str) -> bool {
    let key = format!("games.{game_id}.{NOTICE_AFTER_UPDATE}");
    if app.backend().config.get(&key) != Value::Bool(true) {
        return false;
    }
    crate::backend::system::config::set_config_value(app, &key, json!(false));
    true
}

// Returns the mod loader variant a game uses, or an error saying the game has no mod loader.
pub(crate) fn variant_for(profile: &Value) -> Result<String, String> {
    game_profiles::mod_variant(profile)
        .map(str::to_string)
        .ok_or_else(|| {
            format!(
                "Peebify has no mod loader for {}, so it can't use mods.",
                game_profiles::display_name(profile)
            )
        })
}

// Tells whether a mod folder name starts with the DISABLED mark, in any letter case.
pub(crate) fn is_disabled_folder(name: &str) -> bool {
    name.get(..DISABLED_MARK.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(DISABLED_MARK))
}

// Returns the name a mod folder shows, without its DISABLED mark and the separators after it.
pub(crate) fn display_name_of(folder: &str) -> &str {
    if is_disabled_folder(folder) {
        folder[DISABLED_MARK.len()..].trim_start_matches([' ', '_', '-'])
    } else {
        folder
    }
}

// Returns the folder name that disables a mod with the given shown name.
fn disabled_name(display: &str) -> String {
    format!("{DISABLED_PREFIX}{display}")
}

// Returns a stable mod id made from the game and the mod's shown name, ignoring letter case.
fn derived_mod_id(game_id: &str, display: &str) -> String {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(game_id.to_lowercase().as_bytes());
    hasher.update([0u8]);
    hasher.update(display.to_lowercase().as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Builder::from_sha1_bytes(bytes)
        .into_uuid()
        .to_string()
}

// Returns a fresh mod id for a folder, varied by the attempt number when an id is already taken.
fn folder_mod_id(game_id: &str, folder: &str, attempt: u32) -> String {
    derived_mod_id(game_id, &format!("\u{0}folder\u{0}{folder}\u{0}{attempt}"))
}

// Returns the mod id saved in a mod's library entry, or nothing when it has none.
fn stored_mod_id(meta: Option<&Value>) -> Option<&str> {
    meta.and_then(|m| m.get("modId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

// Returns a mod's saved id, or the id derived from its shown name when none is saved.
pub(crate) fn mod_id_of(game_id: &str, folder: &str, meta: Option<&Value>) -> String {
    stored_mod_id(meta)
        .map(str::to_string)
        .unwrap_or_else(|| derived_mod_id(game_id, display_name_of(folder)))
}

// Returns a folder name safe for Windows, falling back to Mod when nothing usable is left.
fn sanitize_folder_name(name: &str) -> String {
    let safe = crate::backend::system::fs_util::sanitize_folder_name(name);
    if safe.is_empty() {
        "Mod".to_string()
    } else {
        safe
    }
}

// Creates and returns a new mod folder named like the wanted one, numbered when the name is taken.
fn claim_folder(mods_dir: &Path, desired: &str) -> Result<String, String> {
    let shown: std::collections::HashSet<String> = std::fs::read_dir(mods_dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| display_name_of(&e.file_name().to_string_lossy()).to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let taken = |name: &str| {
        mods_dir.join(name).exists()
            || mods_dir.join(disabled_name(name)).exists()
            || shown.contains(&display_name_of(name).to_lowercase())
    };
    let candidates = std::iter::once(desired.to_string())
        .chain((2..1000).map(|n| format!("{desired} ({n})")))
        .chain(std::iter::once(format!(
            "{desired} ({})",
            chrono::Utc::now().timestamp()
        )));
    for candidate in candidates {
        if taken(&candidate) {
            continue;
        }
        match std::fs::create_dir(mods_dir.join(&candidate)) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Could not create the folder for {candidate}: {e}")),
        }
    }
    Err(format!("There's no free folder name left for {desired}."))
}

// Returns the path of the mod library file.
fn library_path(app: &App) -> PathBuf {
    mods_root(app).join(LIBRARY_FILE)
}

// Returns the normalized tools folder path that the library records each game's entries against.
fn library_root_key(app: &App) -> String {
    fs_util::normalize_path(&toolchain_root(app).to_string_lossy())
}

// Reads the library and points it at the current tools folder, telling whether that changed it.
fn load_claimed_library(app: &App) -> Result<(Value, bool), String> {
    let mut library = crate::backend::system::fs_util::read_kept_json_store(&library_path(app))
        .map(|stored| stored.filter(Value::is_object).unwrap_or_else(|| json!({})))?;
    let claimed = claim_root(&mut library, &library_root_key(app));
    Ok((library, claimed))
}

// Reads the mod library, already matched to the current tools folder.
pub(crate) fn load_library(app: &App) -> Result<Value, String> {
    load_claimed_library(app).map(|(library, _)| library)
}

// Reads the mod library, giving an empty one and a log line when it cannot be read.
fn read_library(app: &App) -> Value {
    load_library(app).unwrap_or_else(|e| {
        log::warn!("mods: {e}, so the mod library reads as empty");
        json!({})
    })
}

// Returns the object stored under a key, putting an empty object there when it is missing or not one.
fn object_at<'a>(
    map: &'a mut serde_json::Map<String, Value>,
    key: &str,
) -> &'a mut serde_json::Map<String, Value> {
    let slot = map.entry(key).or_insert_with(|| json!({}));
    if !slot.is_object() {
        *slot = json!({});
    }
    match slot {
        Value::Object(inner) => inner,
        _ => unreachable!("the slot was just made an object"),
    }
}

// Points every game's library entries at a tools folder, telling whether anything changed.
fn claim_root(library: &mut Value, root: &str) -> bool {
    let mut changed = false;
    for game_id in game_profiles::GAME_IDS {
        changed |= claim_game(library, game_id, root);
    }
    changed
}

// Moves a game's entries to a new tools folder, parking the old ones and restoring any parked there.
fn claim_game(library: &mut Value, game_id: &str, root: &str) -> bool {
    let Some(top) = library.as_object_mut() else {
        return false;
    };
    let roots = object_at(top, ROOTS_KEY);
    let recorded = roots.get(game_id).and_then(Value::as_str).map(str::to_string);
    if recorded.as_deref() == Some(root) {
        return false;
    }
    roots.insert(game_id.to_string(), json!(root));
    let Some(recorded) = recorded else {
        return true;
    };

    let outgoing = top
        .remove(game_id)
        .filter(|entries| entries.as_object().is_some_and(|m| !m.is_empty()));
    let parked_games = object_at(top, PARKED_KEY);
    let parked = object_at(parked_games, game_id);
    let incoming = parked.remove(root).filter(Value::is_object);
    if let Some(outgoing) = outgoing {
        parked.insert(recorded.clone(), outgoing);
    }
    if parked.is_empty() {
        parked_games.remove(game_id);
    }
    if parked_games.is_empty() {
        top.remove(PARKED_KEY);
    }
    if let Some(incoming) = incoming {
        top.insert(game_id.to_string(), incoming);
    }
    log::info!("mods: the {game_id} library now follows {root} (was {recorded})");
    true
}

// Saves the library once it has been matched to a new tools folder, logging any failure.
fn pin_library_root(app: &App) {
    let _guard = LIBRARY_LOCK.lock();
    match load_claimed_library(app) {
        Ok((library, true)) => {
            if let Err(e) = write_library(app, &library) {
                log::warn!("mods: could not record the library's tools folder: {e}");
            }
        }
        Ok((_, false)) => {}
        Err(e) => log::warn!("mods: could not record the library's tools folder: {e}"),
    }
}

pub(crate) static LIBRARY_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// Writes the mod library file safely and clears the list of mods whose sizing failed.
pub(crate) fn write_library(app: &App, library: &Value) -> Result<(), String> {
    let body = serde_json::to_string_pretty(library).map_err(|e| e.to_string())?;
    crate::backend::system::fs_util::write_atomic(&mods_root(app).join(LIBRARY_FILE), body.as_bytes())?;
    SIZING_FAILED.lock().clear();
    Ok(())
}

// Takes the library lock and applies an edit, saving only when the edit reports a change.
fn update_library(app: &App, what: &str, edit: impl FnOnce(&mut Value) -> bool) {
    let _guard = LIBRARY_LOCK.lock();
    update_library_locked(app, what, edit);
}

// Applies an edit to the library for a caller already holding the lock, logging any failure.
fn update_library_locked(app: &App, what: &str, edit: impl FnOnce(&mut Value) -> bool) {
    let mut library = match load_library(app) {
        Ok(library) => library,
        Err(e) => {
            log::warn!("mods: could not {what}: {e}");
            return;
        }
    };
    if edit(&mut library) {
        if let Err(e) = write_library(app, &library) {
            log::warn!("mods: could not {what}: {e}");
        }
    }
}

// Saves the library entry for one mod folder, replacing whatever was there.
fn record_metadata(app: &App, game_id: &str, folder: &str, meta: Value) {
    update_library(app, &format!("record metadata for {folder}"), |library| {
        if !library[game_id].is_object() {
            library[game_id] = json!({});
        }
        library[game_id][folder] = meta;
        true
    });
}

// Moves library entries to their new folder names after mods were renamed, under a held lock.
fn rename_metadata_locked(app: &App, game_id: &str, moves: &[Toggled]) {
    if moves.is_empty() {
        return;
    }
    update_library_locked(app, &format!("re-key metadata for {game_id}"), |library| {
        let Some(map) = library[game_id].as_object_mut() else {
            return false;
        };
        let mut changed = false;
        for m in moves {
            if let Some(entry) = map.remove(&m.from) {
                map.insert(m.to.clone(), entry);
                changed = true;
            }
        }
        changed
    });
}

// Removes the library entry of one mod folder.
fn forget_metadata(app: &App, game_id: &str, folder: &str) {
    update_library(app, &format!("forget the metadata of {folder}"), |library| {
        library[game_id]
            .as_object_mut()
            .is_some_and(|map| map.remove(folder).is_some())
    });
}

const THUMBNAIL_CHECKED_KEY: &str = "thumbnailCheckedAt";

const THUMBNAIL_RECHECK_SECS: i64 = 7 * 24 * 60 * 60;

// Lists the GameBanana mods of a game that still need a preview image looked up.
pub(super) fn mods_missing_thumbnails(app: &App, game_id: &str) -> Vec<(String, u64)> {
    missing_thumbnails_in(&read_library(app), game_id, chrono::Utc::now().timestamp())
}

// Finds GameBanana mods without a preview that were not checked within the last week.
fn missing_thumbnails_in(library: &Value, game_id: &str, now: i64) -> Vec<(String, u64)> {
    let Some(map) = library[game_id].as_object() else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(folder, meta)| {
            let has_thumbnail = meta
                .get("thumbnailUrl")
                .and_then(Value::as_str)
                .map(|s| !s.is_empty())
                .unwrap_or(false);
            if has_thumbnail {
                return None;
            }
            let checked_recently = meta
                .get(THUMBNAIL_CHECKED_KEY)
                .and_then(Value::as_i64)
                .is_some_and(|at| (0..THUMBNAIL_RECHECK_SECS).contains(&now.saturating_sub(at)));
            if checked_recently {
                return None;
            }
            let source = meta.get("source")?;
            if source.get("kind").and_then(Value::as_str) != Some("gamebanana") {
                return None;
            }
            let mod_id = source.get("gbModId").and_then(Value::as_u64)?;
            Some((folder.clone(), mod_id))
        })
        .collect()
}

// Saves looked-up preview images for a game's mods, noting the time for mods that have none.
pub(super) fn set_mod_thumbnails(
    app: &App,
    game_id: &str,
    thumbnails: &[(String, Option<String>)],
) {
    if thumbnails.is_empty() {
        return;
    }
    update_library(app, &format!("save the thumbnails for {game_id}"), |library| {
        apply_thumbnails(library, game_id, thumbnails, chrono::Utc::now().timestamp())
    });
}

// Writes found preview links into the library and stamps the check time for those not found.
fn apply_thumbnails(
    library: &mut Value,
    game_id: &str,
    thumbnails: &[(String, Option<String>)],
    now: i64,
) -> bool {
    let Some(map) = library[game_id].as_object_mut() else {
        return false;
    };
    let mut changed = false;
    for (folder, url) in thumbnails {
        let Some(entry) = map.get_mut(folder).and_then(Value::as_object_mut) else {
            continue;
        };
        match url {
            Some(url) => {
                entry.insert("thumbnailUrl".to_string(), json!(url));
                entry.remove(THUMBNAIL_CHECKED_KEY);
            }
            None => {
                entry.insert(THUMBNAIL_CHECKED_KEY.to_string(), json!(now));
            }
        }
        changed = true;
    }
    changed
}

// Returns the saved size of a mod from its library entry, if known.
fn size_of_meta(meta: Option<&Value>) -> Option<u64> {
    meta?.get("sizeBytes")?.as_u64()
}

// Returns the shown name of a mod, from its details or else its folder name.
fn shown_name<'a>(folder: &'a str, meta: Option<&'a Value>) -> &'a str {
    meta.and_then(|m| m.get("name")).and_then(Value::as_str).unwrap_or_else(|| display_name_of(folder))
}

// Returns the picture a mod shows: its GameBanana preview, else a preview file found in its folder.
fn thumbnail_of(mods_dir: &Path, folder: &str, meta: Option<&Value>) -> Value {
    let linked = meta.and_then(|m| m.get("thumbnailUrl")).filter(|url| url.as_str().is_some_and(|url| !url.is_empty()));
    if let Some(url) = linked {
        return url.clone();
    }
    let file = meta.and_then(|m| m.get(PREVIEW_KEY)).and_then(Value::as_str).filter(|name| is_preview_name(name));
    file.map_or(Value::Null, |name| json!(mods_dir.join(folder).join(name).to_string_lossy()))
}

// Builds what the Mods page shows for one mod, filling gaps with the folder name and manual source.
fn mod_view_json(game_id: &str, folder: &str, meta: Option<&Value>, mods_dir: &Path, clashes: Vec<String>) -> Value {
    let display = display_name_of(folder).to_string();
    json!({
        "modId": mod_id_of(game_id, folder, meta),
        "folderName": folder,
        "name": meta
            .and_then(|m| m.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(&display),
        "enabled": !is_disabled_folder(folder),
        "sizeBytes": size_of_meta(meta),
        "source": meta
            .and_then(|m| m.get("source"))
            .cloned()
            .unwrap_or_else(|| json!({ "kind": "manual" })),
        "version": meta.and_then(|m| m.get("version")).cloned().unwrap_or(Value::Null),
        "installedAt": meta.and_then(|m| m.get("installedAt")).cloned().unwrap_or(Value::Null),
        "thumbnailUrl": thumbnail_of(mods_dir, folder, meta),
        "canRollBack": meta.is_some_and(files::can_roll_back),
        "keys": meta.and_then(|m| m.get(KEYS_KEY)).cloned().unwrap_or_else(|| json!([])),
        "clashesWith": clashes,
    })
}

// ------------ Mod Loader and Mod List Commands ------------
// The commands behind the Mods page: mod loader status, installing and removing the loader, the master and
// per-game switches, listing mods and importing an archive.

// Returns mod loader status for a game: switches, installed tools, versions and supported games.
pub(super) async fn mods_status(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let profile_id = game_profiles::profile_id(profile).to_string();
    let root = toolchain_root(app);
    let versions = xxmi::installed_versions(&root);

    let config = &app.backend().config;
    let visible = config.get("library.visible");
    let supported: Vec<Value> = game_profiles::GAME_IDS
        .iter()
        .filter(|id| game_profiles::listed(id, &visible))
        .filter_map(|id| {
            let p = game_profiles::profile(id);
            let variant = game_profiles::mod_variant(p)?;
            Some(json!({
                "id": id,
                "variant": variant,
                "gameBananaId": game_profiles::mod_gamebanana_id(p),
                "installed": xxmi::variant_installed(&root, variant),
                "enabled": config.get(&format!("games.{id}.modsEnabled")) == Value::Bool(true),
            }))
        })
        .collect();

    let variant = game_profiles::mod_variant(profile);
    let installed = variant
        .map(|v| xxmi::variant_installed(&root, v))
        .unwrap_or(false);

    let versions: serde_json::Map<String, Value> = versions
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();

    Ok(ok_with(json!({
        "masterEnabled": master_enabled(app),
        "gameEnabled": active_for(app, &profile_id, profile),
        "gameId": profile_id,
        "supportsMods": game_profiles::mod_config(profile).is_some(),
        "experimental": game_profiles::mod_is_experimental(profile),
        "forcesDx11": !game_profiles::mod_force_dx11_args(profile).is_empty(),
        "loadedInGame": xxmi::loaded_in_game(&profile_id),
        "gameSettings": game_settings::status(profile, config, &profile_id),
        "variant": variant,
        "toolchainInstalled": installed,
        "toolchainPath": root.to_string_lossy(),
        "isDefault": fs_util::same_path(
            &root.to_string_lossy(),
            &xxmi::default_root(&app.backend().user_data).to_string_lossy(),
        ),
        "versions": Value::Object(versions),
        "previousVersion": variant.and_then(|v| xxmi_tools::previous_version(&root, v)),
        "toolsInstalling": xxmi_tools::installing(),
        "progressRunning": progress_running(&profile_id),
        "supportedGames": supported,
    })))
}

// Turns mods on or off for one game and tells the shader service the settings changed.
pub(crate) async fn set_game_mods_enabled(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let profile_id = game_profiles::profile_id(profile).to_string();
    if game_profiles::mod_config(profile).is_none() {
        return Ok(err_response(format!(
            "{} can't use mods.",
            game_profiles::display_name(profile)
        )));
    }
    let enabled = args.get(1) == Some(&Value::Bool(true));

    app.backend()
        .config
        .set(&format!("games.{profile_id}.modsEnabled"), json!(enabled));
    app.backend().shaders.settings_changed();
    if enabled {
        xxmi_tools::wake();
    }

    log::info!(
        "mods: {} for {profile_id}",
        if enabled { "enabled" } else { "disabled" }
    );
    Ok(ok_with(json!({ "enabled": enabled })))
}

// Scans a game's mods folder, updates the library to match and returns the mod list.
pub(super) async fn list_mods(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let profile_id = game_profiles::profile_id(profile).to_string();
    let Ok(variant) = variant_for(profile) else {
        return Ok(ok_with(json!({ "mods": [] })));
    };

    let mods_dir = xxmi::mods_dir(&toolchain_root(app), &variant);
    let scanned = {
        let app = app.clone();
        let profile_id = profile_id.clone();
        let mods_dir = mods_dir.clone();
        host::spawn_blocking(move || -> Result<Scan, String> {
            let _guard = LIBRARY_LOCK.lock();
            let (mut library, claimed) = load_claimed_library(&app)?;
            let scan = scan_and_reconcile(&profile_id, &library_root_key(&app), &mods_dir, &mut library);
            if scan.changed || claimed {
                if let Err(e) = write_library(&app, &library) {
                    log::warn!("mods: could not reconcile the library for {profile_id}: {e}");
                }
            }
            Ok(scan)
        })
        .await
        .map_err(|e| e.to_string())
        .and_then(|scanned| scanned)
    };
    let scan = match scanned {
        Ok(scan) => scan,
        Err(e) => {
            log::warn!("mods: could not list the mods for {profile_id}: {e}");
            return Ok(err_response(e));
        }
    };
    if let Some(e) = scan.unreadable {
        return Ok(err_response(format!(
            "Couldn't read the Mods folder at {}: {e}",
            mods_dir.display()
        )));
    }
    if !scan.unmeasured.is_empty() {
        fill_sizes_in_background(app, &profile_id, mods_dir.clone(), scan.unmeasured);
    }
    Ok(ok_with(json!({ "mods": scan.mods })))
}

// Imports mod archives into a game, asking for files when none were given, and reports each result.
pub(super) async fn import_mod_archive(app: &App, args: &[Value]) -> Result<Value, String> {
    if !master_enabled(app) {
        return Ok(err_response("Turn on mod support first."));
    }
    let profile = match resolve_profile(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let profile_id = game_profiles::profile_id(profile).to_string();
    let variant = match variant_for(profile) {
        Ok(v) => v,
        Err(e) => return Ok(err_response(e)),
    };

    let mut paths = profiles::string_list(args.get(1));
    let from_renderer = !paths.is_empty();

    if paths.is_empty() {
        paths = crate::backend::system::fs_util::dialog::pick_files(
            Pick {
                title: "Choose mod archives".into(),
                filters: &[("Mod archive", &["zip", "7z", "rar"])],
                ..Pick::default()
            },
        )
        .await?;
        if paths.is_empty() {
            return Ok(json!({ "success": false, "cancelled": true }));
        }
    }

    let mut installed = Vec::new();
    let mut failures = Vec::new();
    let count = paths.len();
    let kept = [toolchain_root(app), mods_root(app)];
    for (index, path) in paths.iter().enumerate() {
        let archive = PathBuf::from(path);
        let label = archive
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| path.clone());
        let archive = if from_renderer {
            match importable_path(path, &kept) {
                Ok(archive) => archive,
                Err(e) => {
                    log::warn!("mods: refused to import {path}: {e}");
                    failures.push(format!("{label}: {e}"));
                    continue;
                }
            }
        } else {
            archive
        };
        let message = format!("Importing {label} ({} of {count})…", index + 1);
        let from = index as f64 * 100.0 / count as f64;
        let to = (index + 1) as f64 * 100.0 / count as f64;
        publish_progress(app, &profile_id, &message, from.clamp(1.0, 99.0));
        match install_archive(
            app,
            &profile_id,
            &variant,
            &archive,
            json!({ "kind": "archive" }),
            ArchiveOptions {
                label: None,
                progress: Some((&message, from, to)),
                disabled: false,
            },
        )
        .await
        {
            Ok(names) => installed.extend(names),
            Err(e) => {
                log::warn!("mods: import of {label} failed: {e}");
                failures.push(format!("{label}: {e}"));
            }
        }
    }

    if installed.is_empty() {
        finish_progress(app, &profile_id, true);
        return Ok(err_response(failures.join("; ")));
    }
    finish_progress(app, &profile_id, false);
    let switched_on: Vec<String> = installed.iter().filter(|folder| !is_disabled_folder(folder)).cloned().collect();
    let ids = mod_ids_for_folders(app, &profile_id, &switched_on);
    profiles::add_to_active(app, &profile_id, &ids);
    notify_mods_changed(app, &profile_id);
    Ok(ok_with(json!({
        "installed": installed,
        "failed": failures,
    })))
}

// Tells whether a mod folder name is a single plain name Windows will keep as written.
fn is_valid_mod_folder(folder: &str) -> bool {
    !folder.is_empty()
        && !folder.contains(['/', '\\'])
        && !folder.contains("..")
        && !folder.contains(':')
        && folder != "."
        && !folder.ends_with(['.', ' '])
        && !folder
            .chars()
            .any(|c| (c as u32) < 0x20 || matches!(c, '<' | '>' | '"' | '|' | '?' | '*'))
}

const IMPORT_EXTENSIONS: [&str; 3] = ["zip", "7z", "rar"];

// Checks that a path from the page is a zip, 7z or rar file or a plain folder on a local drive, apart from our own.
fn importable_path(path: &str, kept: &[PathBuf]) -> Result<PathBuf, String> {
    let archive = PathBuf::from(path);
    let local = matches!(
        archive.components().next(),
        Some(std::path::Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_))
    );
    if !local || !archive.is_absolute() {
        return Err("Only archives and folders on this PC's drives can be imported.".to_string());
    }
    let Ok(meta) = std::fs::symlink_metadata(&archive) else {
        return Err("That file or folder could not be found.".to_string());
    };
    if meta.is_dir() {
        if archive.parent().is_none() {
            return Err("A whole drive can't be imported as a mod.".to_string());
        }
        let plain = |path: &Path| {
            let path = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
            let text = path.to_string_lossy().trim_start_matches(r"\\?\").to_lowercase();
            format!("{}\\", text.trim_end_matches(['\\', '/']))
        };
        let folder = plain(&archive);
        let overlaps = |own: &PathBuf| {
            let own = plain(own);
            folder.starts_with(&own) || own.starts_with(&folder)
        };
        if kept.iter().any(overlaps) {
            return Err("That folder holds Peebify's own mod files, so it can't be imported.".to_string());
        }
        return Ok(archive);
    }
    let extension_ok = archive
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMPORT_EXTENSIONS.iter().any(|ok| e.eq_ignore_ascii_case(ok)));
    if !meta.is_file() || !extension_ok {
        return Err("Only .zip, .7z and .rar archives or mod folders can be imported.".to_string());
    }
    Ok(archive)
}

pub(super) struct Toggled {
    pub from: String,
    pub to: String,
}

pub(crate) struct ModView {
    pub mod_id: String,
    pub folder: String,
    pub enabled: bool,
}

// ------------ Scanning the Mods Folder ------------
// Reads what is actually on disk, matches it with the library file, fixes ids and renamed folders, and
// measures folder sizes in the background so the list shows up quickly.

pub(super) struct Scan {
    pub(super) mods: Vec<Value>,
    pub(super) changed: bool,
    pub(super) unmeasured: Vec<(String, i64)>,
    pub(super) unreadable: Option<String>,
}

type Listing = (Vec<String>, bool, Option<String>, HashMap<String, i64>);

// Lists the mod folders with their modified times, telling whether the listing is complete enough to prune.
fn list_mod_folders(mods_dir: &Path) -> Listing {
    let entries = match std::fs::read_dir(mods_dir) {
        Ok(entries) => entries,
        Err(e) => {
            let missing = e.kind() == std::io::ErrorKind::NotFound;
            let variant_present = mods_dir.parent().is_some_and(Path::is_dir);
            let removed = missing && variant_present;
            if !removed {
                log::warn!(
                    "mods: cannot read {} ({e}), so the library is left as it is",
                    mods_dir.display()
                );
            }
            return (Vec::new(), removed, (!missing).then(|| e.to_string()), HashMap::new());
        }
    };
    let mut complete = true;
    let mut folders = Vec::new();
    let mut stamps = HashMap::new();
    for entry in entries {
        match entry {
            Ok(entry) => {
                let name = entry.file_name().to_string_lossy().to_string();
                if entry.path().is_dir() && !name.starts_with('.') {
                    // A folder listing can carry a stale time for a subfolder, so the folder's own record is read.
                    let stamp = std::fs::metadata(entry.path()).map(|meta| modified_ms(&meta)).unwrap_or(0);
                    stamps.insert(name.clone(), stamp);
                    folders.push(name);
                }
            }
            Err(e) => {
                log::warn!(
                    "mods: an entry in {} could not be read ({e}), so nothing is pruned this time",
                    mods_dir.display()
                );
                complete = false;
            }
        }
    }
    (folders, complete, None, stamps)
}

// Returns a modified time in milliseconds, or zero when it cannot be read.
fn modified_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(i64::MAX))
}

// Tells whether a library entry holds only an id, a manual source and what the folder scan found.
fn is_placeholder_entry(entry: &Value) -> bool {
    entry.as_object().is_some_and(|map| {
        map.keys().all(|k| {
            matches!(k.as_str(), "modId" | "source" | "sizeBytes" | HASHES_KEY | KEYS_KEY | PREVIEW_KEY | SCANNED_KEY)
        })
    }) && entry["source"]["kind"].as_str().unwrap_or("manual") == "manual"
}

// Tells whether a mod still needs its folder scanned: never measured, or changed since its last scan.
fn needs_scan(meta: Option<&Value>, stamp: i64) -> bool {
    size_of_meta(meta).is_none()
        || meta.and_then(|m| m.get(SCANNED_KEY)).and_then(Value::as_i64) != Some(stamp)
        || meta.and_then(|m| m.get(HASHES_KEY)).is_none_or(|hashes| !hashes.is_array())
}

// Returns, for each switched-on mod, the shown names of the other switched-on mods that change the same textures.
fn clashes_in(map: &serde_json::Map<String, Value>, folders: &[String]) -> HashMap<String, Vec<String>> {
    let on: Vec<&String> = folders.iter().filter(|folder| !is_disabled_folder(folder)).collect();
    let mut owners: HashMap<&str, Vec<&String>> = HashMap::new();
    for &folder in &on {
        let hashes = map.get(folder.as_str()).and_then(|meta| meta[HASHES_KEY].as_array());
        for hash in hashes.into_iter().flatten().filter_map(Value::as_str) {
            let list = owners.entry(hash).or_default();
            if list.last() != Some(&folder) {
                list.push(folder);
            }
        }
    }
    let mut clashes: HashMap<String, Vec<String>> = HashMap::new();
    for shared in owners.values().filter(|list| list.len() > 1) {
        for &folder in shared {
            let names = clashes.entry(folder.clone()).or_default();
            for &other in shared.iter().filter(|&&other| other != folder) {
                let name = shown_name(other, map.get(other.as_str())).to_string();
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
    }
    for names in clashes.values_mut() {
        names.sort_by_key(|name| name.to_lowercase());
    }
    clashes
}

// Moves the details of folders renamed outside Peebify to their new name when the match is unambiguous.
fn rekey_renamed(map: &mut serde_json::Map<String, Value>, folders: &[String]) -> bool {
    let present: std::collections::HashSet<&str> = folders.iter().map(String::as_str).collect();
    let orphans: Vec<String> = map
        .keys()
        .filter(|key| !present.contains(key.as_str()))
        .cloned()
        .collect();
    if orphans.is_empty() {
        return false;
    }
    let key = |folder: &str| display_name_of(folder).to_ascii_lowercase();
    let mut by_name: std::collections::HashMap<String, Vec<&String>> =
        std::collections::HashMap::new();
    for folder in folders {
        by_name.entry(key(folder)).or_default().push(folder);
    }
    let mut orphan_names: std::collections::HashMap<String, usize> =
        std::collections::HashMap::new();
    for orphan in &orphans {
        *orphan_names.entry(key(orphan)).or_default() += 1;
    }
    let mut changed = false;
    for orphan in &orphans {
        let name = key(orphan);
        if orphan_names.get(&name) != Some(&1) {
            continue;
        }
        let Some(&[target]) = by_name.get(&name).map(Vec::as_slice) else {
            continue;
        };
        let orphan_id = stored_mod_id(map.get(orphan));
        if map.get(target).is_some_and(|entry| {
            !is_placeholder_entry(entry)
                || stored_mod_id(Some(entry)).is_some_and(|id| Some(id) != orphan_id)
        }) {
            continue;
        }
        if let Some(entry) = map.remove(orphan) {
            log::info!("mods: \"{orphan}\" was renamed to \"{target}\" outside Peebify, so its details moved with it");
            map.insert(target.clone(), entry);
            changed = true;
        }
    }
    changed
}

// Gives every mod folder a unique id, keeping stored and GameBanana ids first when two collide.
fn assign_unique_ids(
    game_id: &str,
    map: &mut serde_json::Map<String, Value>,
    folders: &[String],
    listed: bool,
) -> bool {
    let mut used: std::collections::HashSet<String> = if listed {
        std::collections::HashSet::new()
    } else {
        let present: std::collections::HashSet<&str> =
            folders.iter().map(String::as_str).collect();
        map.iter()
            .filter(|(folder, _)| !present.contains(folder.as_str()))
            .filter_map(|(_, meta)| stored_mod_id(Some(meta)).map(str::to_string))
            .collect()
    };
    let mut order: Vec<&String> = folders.iter().collect();
    order.sort_by_cached_key(|folder| {
        let meta = map.get(*folder);
        (
            stored_mod_id(meta).is_none(),
            meta.is_none_or(|m| m["source"]["kind"].as_str() != Some("gamebanana")),
            is_disabled_folder(folder),
            folder.to_lowercase(),
        )
    });

    let mut changed = false;
    for folder in order {
        let stored = stored_mod_id(map.get(folder)).map(str::to_string);
        let wanted = stored
            .clone()
            .unwrap_or_else(|| derived_mod_id(game_id, display_name_of(folder)));
        let id = if used.contains(&wanted) {
            (0u32..)
                .map(|attempt| folder_mod_id(game_id, folder, attempt))
                .find(|id| !used.contains(id))
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
        } else {
            wanted
        };
        if stored.as_deref() != Some(id.as_str()) {
            let entry = map
                .entry(folder.clone())
                .or_insert_with(|| json!({ "source": { "kind": "manual" } }));
            if !entry.is_object() {
                *entry = json!({ "source": { "kind": "manual" } });
            }
            entry["modId"] = Value::String(id.clone());
            changed = true;
        }
        used.insert(id);
    }
    changed
}

// Matches the Mods folder with the library, fixing ids and pruning gone folders, and lists the mods.
pub(super) fn scan_and_reconcile(game_id: &str, root: &str, mods_dir: &Path, library: &mut Value) -> Scan {
    let (folders, listed, unreadable, stamps) = list_mod_folders(mods_dir);

    let mut changed = claim_game(library, game_id, root);
    let mut unmeasured = Vec::new();
    let mut mods = Vec::with_capacity(folders.len());

    if !folders.is_empty() && !library[game_id].is_object() {
        library[game_id] = json!({});
        changed = true;
    }
    if let Some(map) = library[game_id].as_object_mut() {
        if listed && rekey_renamed(map, &folders) {
            changed = true;
        }
        changed |= assign_unique_ids(game_id, map, &folders, listed);
        let mut clashes = clashes_in(map, &folders);
        for folder in &folders {
            let meta = map.get(folder);
            let stamp = stamps.get(folder).copied().unwrap_or(0);
            if needs_scan(meta, stamp) {
                unmeasured.push((folder.clone(), stamp));
            }
            let clashing = clashes.remove(folder).unwrap_or_default();
            mods.push(mod_view_json(game_id, folder, meta, mods_dir, clashing));
        }
        let before = map.len();
        if listed {
            let present: std::collections::HashSet<&str> =
                folders.iter().map(String::as_str).collect();
            map.retain(|folder, _| present.contains(folder.as_str()));
        }
        if map.len() != before {
            changed = true;
        }
    }

    mods.sort_by(|a, b| {
        let name = |v: &Value| v["name"].as_str().unwrap_or_default().to_lowercase();
        name(a).cmp(&name(b))
    });
    Scan {
        mods,
        changed,
        unmeasured,
        unreadable,
    }
}

// Returns the game's mods as found on disk without saving any library changes.
pub(super) fn scan_mods(app: &App, game_id: &str, mods_dir: &Path) -> Vec<Value> {
    let mut library = read_library(app);
    scan_and_reconcile(game_id, &library_root_key(app), mods_dir, &mut library).mods
}

static SIZING: parking_lot::Mutex<Option<std::collections::HashSet<String>>> =
    parking_lot::Mutex::new(None);

pub(super) static SIZING_FAILED: parking_lot::Mutex<std::collections::BTreeSet<String>> =
    parking_lot::Mutex::new(std::collections::BTreeSet::new());

// ------------ Scanning One Mod Folder ------------
// One walk per changed mod gives its size, the texture hashes its [TextureOverride*] sections replace (to spot two
// mods changing the same thing), the keys its [Key*] sections toggle with, and a preview picture beside it.

const HASHES_KEY: &str = "hashes";
const KEYS_KEY: &str = "keys";
const PREVIEW_KEY: &str = "preview";
const SCANNED_KEY: &str = "scannedAt";
const MAX_HASHES: usize = 256;
const MAX_KEYS: usize = 8;
const MAX_INI_BYTES: u64 = 4 << 20;
const MOD_SCAN_DEPTH: usize = 12;
const PREVIEW_TYPES: [&str; 5] = ["png", "jpg", "jpeg", "webp", "gif"];

#[derive(Default, Debug, PartialEq)]
struct FolderScan {
    size: u64,
    hashes: std::collections::BTreeSet<String>,
    keys: Vec<String>,
    preview: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
enum IniPart {
    Texture,
    Key,
    Other,
}

// Tells whether a file name is a preview picture, such as preview.png.
fn is_preview_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(stem, kind)| {
        stem.eq_ignore_ascii_case("preview") && PREVIEW_TYPES.iter().any(|ok| kind.eq_ignore_ascii_case(ok))
    })
}

// Adds the texture hashes and toggle keys one ini file defines to the scan.
fn read_ini_marks(text: &str, scan: &mut FolderScan) {
    let mut part = IniPart::Other;
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}').trim();
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            let name = rest.split(']').next().unwrap_or_default().trim().to_ascii_lowercase();
            part = if name.starts_with("textureoverride") {
                IniPart::Texture
            } else if name.starts_with("key") {
                IniPart::Key
            } else {
                IniPart::Other
            };
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        match part {
            IniPart::Texture if key.eq_ignore_ascii_case("hash") => {
                let hash = value.trim_start_matches("0x").to_ascii_lowercase();
                let plain = (1..=16).contains(&hash.len()) && hash.chars().all(|c| c.is_ascii_hexdigit());
                if plain && scan.hashes.len() < MAX_HASHES {
                    scan.hashes.insert(hash);
                }
            }
            IniPart::Key if key.eq_ignore_ascii_case("key") && !value.is_empty() && !value.contains('$') => {
                let shortcut = xxmi::ini_to_accelerator(value);
                let whole = !shortcut.is_empty() && !shortcut.ends_with('+');
                if whole && !scan.keys.contains(&shortcut) && scan.keys.len() < MAX_KEYS {
                    scan.keys.push(shortcut);
                }
            }
            _ => {}
        }
    }
}

// Walks a mod folder without following links, adding up its size and reading its switched-on ini files.
fn walk_mod(dir: &Path, depth: usize, on: bool, scan: &mut FolderScan) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let (Ok(kind), Ok(meta)) = (entry.file_type(), entry.metadata()) else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let switched_on = on && !is_disabled_folder(&name);
        if kind.is_dir() {
            if depth < MOD_SCAN_DEPTH {
                walk_mod(&entry.path(), depth + 1, switched_on, scan);
            }
            continue;
        }
        scan.size = scan.size.saturating_add(meta.len());
        if depth == 0 && scan.preview.is_none() && is_preview_name(&name) {
            scan.preview = Some(name.clone());
        }
        let ini = name.to_ascii_lowercase().ends_with(".ini");
        if switched_on && ini && meta.len() <= MAX_INI_BYTES {
            if let Ok(bytes) = std::fs::read(entry.path()) {
                read_ini_marks(&String::from_utf8_lossy(&bytes), scan);
            }
        }
    }
}

// Scans one mod folder for its size, texture hashes, toggle keys and preview picture.
fn scan_folder(dir: &Path) -> FolderScan {
    let mut scan = FolderScan::default();
    walk_mod(dir, 0, true, &mut scan);
    scan
}

// Writes what a folder scan found into a mod's library entry.
fn record_scan(entry: &mut serde_json::Map<String, Value>, scan: FolderScan, stamp: i64) {
    entry.insert("sizeBytes".to_string(), json!(scan.size));
    entry.insert(HASHES_KEY.to_string(), json!(scan.hashes));
    entry.insert(SCANNED_KEY.to_string(), json!(stamp));
    if scan.keys.is_empty() {
        entry.remove(KEYS_KEY);
    } else {
        entry.insert(KEYS_KEY.to_string(), json!(scan.keys));
    }
    match scan.preview {
        Some(name) => entry.insert(PREVIEW_KEY.to_string(), json!(name)),
        None => entry.remove(PREVIEW_KEY),
    };
}

// Measures and scans changed mod folders off the main thread and saves them, at most once per game at a time.
pub(super) fn fill_sizes_in_background(app: &App, game_id: &str, mods_dir: PathBuf, folders: Vec<(String, i64)>) {
    if SIZING_FAILED.lock().contains(game_id) {
        return;
    }
    {
        let mut sizing = SIZING.lock();
        let set = sizing.get_or_insert_with(std::collections::HashSet::new);
        if !set.insert(game_id.to_string()) {
            return;
        }
    }
    let app = app.clone();
    let game_id = game_id.to_string();
    let root = library_root_key(&app);
    host::spawn(async move {
        let scans: Vec<(String, i64, FolderScan)> = host::spawn_blocking(move || {
            folders.into_iter().map(|(folder, stamp)| {
                let scan = scan_folder(&mods_dir.join(&folder));
                (folder, stamp, scan)
            })
            .collect()
        })
        .await
        .unwrap_or_default();

        let mut stale = false;
        let saved = 'save: {
            let _guard = LIBRARY_LOCK.lock();
            if library_root_key(&app) != root {
                log::info!("mods: the tools folder changed while sizing {game_id}'s mods, so the sizes are dropped");
                stale = true;
                break 'save false;
            }
            let mut library = match load_library(&app) {
                Ok(library) => library,
                Err(e) => {
                    log::warn!("mods: could not record mod sizes for {game_id}: {e}");
                    break 'save false;
                }
            };
            if !library[game_id.as_str()].is_object() {
                library[game_id.as_str()] = json!({});
            }
            if let Some(map) = library[game_id.as_str()].as_object_mut() {
                for (folder, stamp, scan) in scans {
                    let slot = map.entry(folder).or_insert_with(|| json!({ "source": { "kind": "manual" } }));
                    if !slot.is_object() {
                        *slot = json!({ "source": { "kind": "manual" } });
                    }
                    if let Some(entry) = slot.as_object_mut() {
                        record_scan(entry, scan, stamp);
                    }
                }
            }
            match write_library(&app, &library) {
                Ok(()) => true,
                Err(e) => {
                    log::warn!("mods: could not record mod sizes for {game_id}: {e}");
                    false
                }
            }
        };
        if !saved && !stale {
            SIZING_FAILED.lock().insert(game_id.clone());
        }
        if let Some(set) = SIZING.lock().as_mut() {
            set.remove(&game_id);
        }
        if saved {
            let _ = app.emit("mods-status-changed", json!({ "gameId": game_id }));
        }
    });
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::system::fs_util;

    use super::*;

    // ------------ Mod Library Tests ------------
    // Unit tests for folder naming, importing by path, progress throttling, the disabled-folder rules and missing
    // previews.

    #[test]
    fn mod_folder_names_windows_would_rewrite_are_refused() {
        assert!(is_valid_mod_folder("Keqing"));
        assert!(is_valid_mod_folder("DISABLED_Keqing v1.2"));
        for bad in ["", ".", "..", " .", ". ", " ", "a.", "a ", "a/b", r"a\b", "C:x", "a?", "a\u{7}"] {
            assert!(!is_valid_mod_folder(bad), "{bad:?} was accepted");
        }
    }

    #[test]
    fn only_local_archives_and_folders_can_be_imported_by_path() {
        let dir = std::env::temp_dir().join(format!("peebify-import-{}", std::process::id()));
        let tools = dir.join("tools");
        std::fs::create_dir_all(tools.join("GIMI").join("Mods")).unwrap();
        std::fs::create_dir_all(dir.join("Some Mod")).unwrap();
        let zip = dir.join("mod.zip");
        std::fs::write(&zip, "x").unwrap();
        std::fs::write(dir.join("mod.exe"), "x").unwrap();
        let importable = |path: &Path| importable_path(&path.to_string_lossy(), std::slice::from_ref(&tools));
        assert_eq!(importable(&zip).unwrap(), zip);
        assert_eq!(importable(&dir.join("Some Mod")).unwrap(), dir.join("Some Mod"));
        assert!(importable(&dir.join("mod.exe")).is_err());
        assert!(importable(&dir.join("gone.7z")).is_err());
        assert!(importable(&tools.join("GIMI").join("Mods")).is_err(), "nothing inside the tools");
        assert!(importable(&dir).is_err(), "nothing holding the tools");
        assert!(importable(Path::new(r"C:\")).is_err());
        assert!(importable(Path::new(r"\\attacker\share\mod.zip")).is_err());
        assert!(importable(Path::new(r"\\?\C:\mod.zip")).is_err());
        assert!(importable(Path::new("mod.zip")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn progress_throttle_is_per_game_and_never_holds_back_a_new_message() {
        let mut last = std::collections::BTreeMap::new();
        let start = std::time::Instant::now();
        assert!(progress_due(&mut last, "genshin", "a", false, start));
        assert!(!progress_due(&mut last, "genshin", "a", false, start));
        assert!(progress_due(&mut last, "zzz", "a", false, start));
        assert!(progress_due(&mut last, "genshin", "a", false, start + PROGRESS_INTERVAL));
        assert!(progress_due(&mut last, "zzz", "a", true, start));
        assert!(!last.contains_key("zzz"));
        assert!(progress_due(&mut last, "zzz", "a", false, start));
        assert!(progress_due(&mut last, "zzz", "b", false, start));
    }

    #[test]
    fn mod_folder_names_avoid_reserved_devices() {
        assert_eq!(sanitize_folder_name("nul"), "nul_");
        assert_eq!(sanitize_folder_name("AUX"), "AUX_");
        assert_eq!(sanitize_folder_name("  ...  "), "Mod");
        assert_eq!(sanitize_folder_name("Keqing: Outfit"), "Keqing_ Outfit");
    }

    pub(super) fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-mods-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn every_disabled_spelling_is_recognised() {
        assert!(is_disabled_folder("DISABLED Keqing"));
        assert!(is_disabled_folder("DISABLED_Keqing Outfit"));
        assert!(is_disabled_folder("disabledKeqing"));
        assert!(!is_disabled_folder("Keqing"));
        assert!(!is_disabled_folder("DISABLE"));
        assert!(!is_disabled_folder("日本語テキスト"));
        assert_eq!(display_name_of("DISABLED Keqing"), "Keqing");
        assert_eq!(display_name_of("DISABLED_Keqing Outfit"), "Keqing Outfit");
        assert_eq!(display_name_of("DISABLED - Keqing"), "Keqing");
        assert_eq!(display_name_of("DISABLEDKeqing"), "Keqing");
        assert_eq!(display_name_of("Keqing"), "Keqing");
    }

    #[test]
    fn a_new_folder_never_takes_a_name_shown_by_a_disabled_one() {
        let dir = scratch("unique-name");
        std::fs::create_dir_all(dir.join("DISABLED_Keqing")).unwrap();
        assert_eq!(claim_folder(&dir, "Keqing").unwrap(), "Keqing (2)");
        assert_eq!(claim_folder(&dir, "keqing").unwrap(), "keqing (3)");
        assert_eq!(claim_folder(&dir, "Ellen").unwrap(), "Ellen");
        assert!(dir.join("Ellen").is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn gb_part(id: &str, gb_mod: i64, gb_file: i64, name: &str, root: &str) -> Value {
        json!({
            "modId": id,
            "name": name,
            "source": { "kind": "gamebanana", "gbModId": gb_mod, "gbFileId": gb_file, "root": root },
        })
    }

    #[test]
    fn a_mod_without_a_preview_is_not_asked_about_every_session() {
        let now = 1_000_000_000;
        let mut library = json!({
            "genshin": {
                "Bare": gb_part("a", 1, 10, "Bare", ""),
                "Shown": gb_part("b", 2, 20, "Shown", ""),
                "Manual": { "modId": "c", "source": { "kind": "manual" } },
            },
        });
        let missing = |library: &Value, now| {
            let mut ids: Vec<u64> = missing_thumbnails_in(library, "genshin", now)
                .into_iter()
                .map(|(_, id)| id)
                .collect();
            ids.sort_unstable();
            ids
        };
        assert_eq!(missing(&library, now), vec![1, 2]);

        let answers = [
            ("Bare".to_string(), None),
            ("Shown".to_string(), Some("https://img/b.jpg".to_string())),
            ("Removed".to_string(), Some("https://img/x.jpg".to_string())),
        ];
        assert!(apply_thumbnails(&mut library, "genshin", &answers, now));
        assert_eq!(library["genshin"]["Shown"]["thumbnailUrl"], "https://img/b.jpg");
        assert!(library["genshin"].get("Removed").is_none());
        assert!(missing(&library, now + 60).is_empty());
        assert_eq!(missing(&library, now + THUMBNAIL_RECHECK_SECS), vec![1]);
        assert_eq!(missing(&library, now - 60), vec![1]);
        assert!(!apply_thumbnails(&mut library, "hkrpg", &answers, now));
    }

    // ------------ Scanning the Mods Folder Tests ------------

    fn comparable_path(path: &Path) -> String {
        fs_util::normalize_path(&path.to_string_lossy())
    }

    fn gb_entry(id: &str) -> Value {
        json!({ "modId": id, "source": { "kind": "gamebanana", "gbModId": 1, "gbFileId": 2 }, "installedAt": "x" })
    }

    #[test]
    fn a_folder_renamed_outside_peebify_keeps_its_details() {
        let folders = vec!["DISABLED Ellen".to_string()];
        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        assert!(rekey_renamed(&mut map, &folders));
        assert_eq!(map["DISABLED Ellen"]["modId"], "u1");
        assert!(!map.contains_key("Ellen"));

        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        map.insert(
            "ellen".into(),
            json!({ "source": { "kind": "manual" }, "sizeBytes": 4 }),
        );
        assert!(rekey_renamed(&mut map, &["ellen".to_string()]));
        assert_eq!(map["ellen"]["modId"], "u1");

        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        map.insert(
            "DISABLED Ellen".into(),
            json!({ "modId": "d", "source": { "kind": "manual" }, "sizeBytes": 4 }),
        );
        assert!(!rekey_renamed(&mut map, &["DISABLED Ellen".to_string()]));
        assert_eq!(map["DISABLED Ellen"]["modId"], "d");

        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        map.insert("DISABLED Ellen".into(), gb_entry("u2"));
        assert!(!rekey_renamed(&mut map, &["DISABLED Ellen".to_string()]));

        let mut map = serde_json::Map::new();
        map.insert("Ellen".into(), gb_entry("u1"));
        let two = vec!["DISABLED Ellen".to_string(), "DISABLED_Ellen".to_string()];
        assert!(!rekey_renamed(&mut map, &two));
    }

    #[test]
    fn an_unreachable_mods_folder_leaves_the_library_alone() {
        let dir = scratch("unreachable");
        let root = comparable_path(&dir);
        let mut library = json!({
            "_roots": { "genshin": root },
            "genshin": { "Ellen": gb_entry("u1") },
        });

        let offline = dir.join("unplugged").join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &root, &offline, &mut library);
        assert!(!scan.changed);
        assert!(scan.unreadable.is_none());
        assert!(library["genshin"]["Ellen"].is_object());

        let not_installed = dir.join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &root, &not_installed, &mut library);
        assert!(!scan.changed);
        assert!(scan.unreadable.is_none());
        assert!(library["genshin"]["Ellen"].is_object());

        std::fs::create_dir_all(dir.join("gimi")).unwrap();
        std::fs::write(&not_installed, b"not a folder").unwrap();
        let scan = scan_and_reconcile("genshin", &root, &not_installed, &mut library);
        assert!(!scan.changed);
        assert!(scan.unreadable.is_some());
        assert!(library["genshin"]["Ellen"].is_object());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_deleted_mods_folder_prunes_the_library() {
        let dir = scratch("deleted-mods");
        let root = comparable_path(&dir);
        std::fs::create_dir_all(dir.join("gimi")).unwrap();
        let mut library = json!({
            "_roots": { "genshin": root },
            "genshin": { "Ellen": gb_entry("u1") },
        });

        let deleted = dir.join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &root, &deleted, &mut library);
        assert!(scan.changed);
        assert!(library["genshin"]["Ellen"].is_null());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_tools_folder_leaves_the_old_ones_library_alone() {
        let dir = scratch("root-change");
        let old_root = dir.join("old");
        let new_root = dir.join("new");
        let (old_key, new_key) = (comparable_path(&old_root), comparable_path(&new_root));
        std::fs::create_dir_all(old_root.join("gimi").join("Mods").join("Ellen")).unwrap();
        std::fs::create_dir_all(new_root.join("gimi").join("Mods")).unwrap();

        let mut library = json!({ "genshin": { "Ellen": gb_entry("u1") } });
        let old_mods = old_root.join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &old_key, &old_mods, &mut library);
        assert!(scan.changed);
        assert_eq!(library["_roots"]["genshin"], old_key.as_str());
        assert_eq!(scan.mods[0]["modId"], "u1");

        let new_mods = new_root.join("gimi").join("Mods");
        let scan = scan_and_reconcile("genshin", &new_key, &new_mods, &mut library);
        assert!(scan.mods.is_empty());
        assert!(library["genshin"]["Ellen"].is_null());
        assert_eq!(library["_parked"]["genshin"][old_key.as_str()]["Ellen"]["modId"], "u1");

        let scan = scan_and_reconcile("genshin", &old_key, &old_mods, &mut library);
        assert_eq!(scan.mods[0]["modId"], "u1");
        assert_eq!(scan.mods[0]["source"]["kind"], "gamebanana");
        assert_eq!(library["genshin"]["Ellen"]["modId"], "u1");
        assert!(library.get("_parked").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn manual_entry(id: &str) -> Value {
        json!({ "modId": id, "source": { "kind": "manual" }, "sizeBytes": 1 })
    }

    fn ids_by_folder(scan: &Scan) -> std::collections::BTreeMap<String, String> {
        scan.mods
            .iter()
            .map(|m| {
                (
                    m["folderName"].as_str().unwrap().to_string(),
                    m["modId"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    fn mods_dir_with(name: &str, folders: &[&str]) -> (PathBuf, String, PathBuf) {
        let dir = scratch(name);
        let mods = dir.join("gimi").join("Mods");
        for folder in folders {
            std::fs::create_dir_all(mods.join(folder)).unwrap();
        }
        let root = comparable_path(&dir);
        (dir, root, mods)
    }

    #[test]
    fn folders_that_differ_only_by_disabled_get_their_own_ids() {
        let (dir, root, mods) = mods_dir_with("unique-ids", &["Keqing", "DISABLED_Keqing"]);
        let mut library = json!({ "_roots": { "genshin": root } });

        let scan = scan_and_reconcile("genshin", &root, &mods, &mut library);
        let ids = ids_by_folder(&scan);
        assert_ne!(ids["Keqing"], ids["DISABLED_Keqing"]);
        assert_eq!(ids["Keqing"], derived_mod_id("genshin", "Keqing"));
        assert!(scan.changed);
        assert_eq!(
            library["genshin"]["DISABLED_Keqing"]["modId"],
            ids["DISABLED_Keqing"].as_str()
        );

        let mut unsaved = json!({ "_roots": { "genshin": root } });
        let again = scan_and_reconcile("genshin", &root, &mods, &mut unsaved);
        assert_eq!(ids_by_folder(&again), ids);
        let stored = scan_and_reconcile("genshin", &root, &mods, &mut library);
        assert_eq!(ids_by_folder(&stored), ids);
        assert!(!stored.changed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_shared_stored_id_is_split_once() {
        let (dir, root, mods) = mods_dir_with(
            "split-ids",
            &["Keqing", "DISABLED Keqing", "Raiden", "DISABLED Raiden", "Ellen"],
        );
        let shared = derived_mod_id("genshin", "Keqing");
        let original = json!({
            "_roots": { "genshin": root },
            "genshin": {
                "Keqing": manual_entry(&shared),
                "DISABLED Keqing": manual_entry(&shared),
                "Raiden": manual_entry(&shared),
                "DISABLED Raiden": manual_entry(&shared),
                "Ellen": gb_entry("u1"),
            },
        });

        let mut library = original.clone();
        let scan = scan_and_reconcile("genshin", &root, &mods, &mut library);
        let ids = ids_by_folder(&scan);
        assert_eq!(ids["Keqing"], shared);
        assert_eq!(ids["Ellen"], "u1");
        assert_ne!(ids["DISABLED Keqing"], shared);
        assert_ne!(ids["Raiden"], shared);
        assert_ne!(ids["Raiden"], ids["DISABLED Keqing"]);
        assert_ne!(ids["DISABLED Raiden"], shared);
        assert_ne!(ids["DISABLED Raiden"], ids["Raiden"]);
        assert!(scan.changed);

        let after = scan_and_reconcile("genshin", &root, &mods, &mut library);
        assert!(!after.changed);
        assert_eq!(ids_by_folder(&after), ids);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_gamebanana_id_is_never_the_one_replaced() {
        let (dir, root, mods) =
            mods_dir_with("gb-keeps-id", &["Keqing", "DISABLED Keqing", "Ellen"]);
        let mut library = json!({
            "_roots": { "genshin": root },
            "genshin": {
                "Keqing": manual_entry("u1"),
                "DISABLED Keqing": gb_entry("u1"),
                "Ellen": manual_entry("u1"),
            },
        });
        let scan = scan_and_reconcile("genshin", &root, &mods, &mut library);
        let ids = ids_by_folder(&scan);
        assert_eq!(ids["DISABLED Keqing"], "u1");
        assert_ne!(ids["Keqing"], "u1");
        assert_ne!(ids["Ellen"], "u1");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn texture_hashes_and_toggle_keys_are_read_from_a_mod_ini() {
        let text = "\u{feff}[TextureOverrideHair]\nhash = 0x1A2B3C4D\n; hash = ffffffff\n[TextureOverrideBad]\n\
                    hash = not-hex\n[KeySwap]\nkey = ctrl VK_F1\n[KeyCycle]\nkey = $var\n[KeyTwice]\nkey = ctrl VK_F1\n\
                    [Constants]\nhash = 99999999\n";
        let mut scan = FolderScan::default();
        read_ini_marks(text, &mut scan);
        assert_eq!(scan.hashes.into_iter().collect::<Vec<_>>(), vec!["1a2b3c4d".to_string()]);
        assert_eq!(scan.keys.len(), 1, "a variable and a repeat are left out: {:?}", scan.keys);
    }

    #[test]
    fn only_a_preview_picture_counts_as_the_thumbnail() {
        assert!(is_preview_name("preview.png") && is_preview_name("Preview.JPG") && is_preview_name("preview.webp"));
        assert!(!is_preview_name("preview.ini") && !is_preview_name("cover.png") && !is_preview_name("preview"));
    }

    #[test]
    fn a_folder_is_scanned_again_when_its_time_changes_or_its_hashes_are_missing() {
        let scanned = json!({ "sizeBytes": 10, "hashes": [], "scannedAt": 5 });
        assert!(!needs_scan(Some(&scanned), 5));
        assert!(needs_scan(Some(&scanned), 6));
        assert!(needs_scan(Some(&json!({ "sizeBytes": 10, "scannedAt": 5 })), 5));
        assert!(needs_scan(None, 0));
    }

    #[test]
    fn switched_on_mods_sharing_a_texture_name_each_other() {
        let library = json!({
            "Hat": { "name": "Red Hat", "hashes": ["aa", "bb"] },
            "Cap": { "hashes": ["bb"] },
            "DISABLED_Old": { "hashes": ["aa"] },
            "Coat": { "hashes": ["cc"] },
        });
        let map = library.as_object().unwrap();
        let folders: Vec<String> = ["Hat", "Cap", "DISABLED_Old", "Coat"].map(String::from).to_vec();
        let clashes = clashes_in(map, &folders);
        assert_eq!(clashes["Hat"], vec!["Cap".to_string()]);
        assert_eq!(clashes["Cap"], vec!["Red Hat".to_string()]);
        assert!(!clashes.contains_key("DISABLED_Old") && !clashes.contains_key("Coat"));
    }

    #[test]
    fn a_folder_scan_skips_switched_off_parts_and_finds_its_preview() {
        let dir = std::env::temp_dir().join(format!("peebify-scan-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("DISABLED_Extra")).unwrap();
        std::fs::write(dir.join("mod.ini"), "[TextureOverrideA]\nhash = 0a0a0a0a\n").unwrap();
        std::fs::write(dir.join("DISABLED_Extra").join("x.ini"), "[TextureOverrideB]\nhash = 0b0b0b0b\n").unwrap();
        std::fs::write(dir.join("Preview.png"), "png").unwrap();
        let scan = scan_folder(&dir);
        assert_eq!(scan.hashes.iter().collect::<Vec<_>>(), vec!["0a0a0a0a"]);
        assert_eq!(scan.preview.as_deref(), Some("Preview.png"));
        assert!(scan.size > 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
