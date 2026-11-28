// ------------ Mod Library ------------
// Installed mods for the games that support them: the mods folder and its library file, mod progress, and the commands
// behind the Mods page and the mod loader. Importing, scanning and toggling mods are submodules.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::backend::library::game_profiles;
use crate::backend::system::fs_util::{self, dialog::Pick};
use crate::backend::system::host::{self, App};
use super::{arg_str, err_response, ok_with, resolve_profile};

pub(crate) mod fps_unlock;
pub(crate) mod game_settings;
pub(crate) mod gamebanana;
mod import;
pub(crate) mod optimizer;
pub(crate) mod profiles;
mod scan;
mod toggle;
pub(crate) mod xxmi;

use scan::{fill_sizes_in_background, scan_and_reconcile, Scan, SIZING_FAILED};

pub use import::{install_archive, ArchiveOptions};
pub(super) use import::{prune_stale_staging, sweep_replaced_copies};
pub(crate) use toggle::{gamebanana_entries, mods_dir_for, snapshot, GbEntry};
pub(super) use toggle::{
    apply_enabled, delete_mod, log_launch_state, mod_ids_for_folders, open_mods_folder, remove_game_mods, replace_mod, set_mod_enabled,
    set_mods_enabled_bulk, set_mods_path, storage_dir,
};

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

// Builds what the Mods page shows for one mod, filling gaps with the folder name and manual source.
fn mod_view_json(game_id: &str, folder: &str, meta: Option<&Value>) -> Value {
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
        "thumbnailUrl": meta.and_then(|m| m.get("thumbnailUrl")).cloned().unwrap_or(Value::Null),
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
    let supported: Vec<Value> = game_profiles::GAME_IDS
        .iter()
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
        "toolsInstalling": xxmi::installing(),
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
    for (index, path) in paths.iter().enumerate() {
        let archive = PathBuf::from(path);
        let label = archive
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| path.clone());
        let archive = if from_renderer {
            match importable_archive(path) {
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
    let ids = mod_ids_for_folders(app, &profile_id, &installed);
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

// Checks that a path given by the page is a zip, 7z or rar file on a local drive.
fn importable_archive(path: &str) -> Result<PathBuf, String> {
    let archive = PathBuf::from(path);
    let local = matches!(
        archive.components().next(),
        Some(std::path::Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_))
    );
    if !local || !archive.is_absolute() {
        return Err("Only archives on this PC's drives can be imported.".to_string());
    }
    let extension_ok = archive
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| IMPORT_EXTENSIONS.iter().any(|ok| e.eq_ignore_ascii_case(ok)));
    if !extension_ok {
        return Err("Only .zip, .7z and .rar archives can be imported.".to_string());
    }
    if !std::fs::symlink_metadata(&archive).is_ok_and(|m| m.is_file()) {
        return Err("That archive could not be found.".to_string());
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

// ------------ Mod Library Tests ------------
// Unit tests for folder naming, importing by path, progress throttling, the disabled-folder rules and missing previews.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_folder_names_windows_would_rewrite_are_refused() {
        assert!(is_valid_mod_folder("Keqing"));
        assert!(is_valid_mod_folder("DISABLED_Keqing v1.2"));
        for bad in ["", ".", "..", " .", ". ", " ", "a.", "a ", "a/b", r"a\b", "C:x", "a?", "a\u{7}"] {
            assert!(!is_valid_mod_folder(bad), "{bad:?} was accepted");
        }
    }

    #[test]
    fn only_local_archive_files_can_be_imported_by_path() {
        let dir = std::env::temp_dir().join(format!("peebify-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let zip = dir.join("mod.zip");
        std::fs::write(&zip, "x").unwrap();
        std::fs::write(dir.join("mod.exe"), "x").unwrap();
        assert_eq!(importable_archive(&zip.to_string_lossy()).unwrap(), zip);
        assert!(importable_archive(&dir.join("mod.exe").to_string_lossy()).is_err());
        assert!(importable_archive(&dir.join("gone.7z").to_string_lossy()).is_err());
        assert!(importable_archive(r"\\attacker\share\mod.zip").is_err());
        assert!(importable_archive(r"\\?\C:\mod.zip").is_err());
        assert!(importable_archive("mod.zip").is_err());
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
}
