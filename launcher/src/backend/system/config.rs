// ------------ Launcher Config ------------
// Owns launcher-config.json in the app data folder: every setting, each game's path and playtime, and the library. It
// loads it safely, saves with a small delay and keeps backups; the defaults and the window's commands follow below.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::{Mutex, RwLock};
use serde_json::{json, Map, Value};

use crate::backend::library::file_ops;
use crate::backend::library::game_profiles::{self, GAME_IDS};
use crate::backend::system::fs_util::dialog::{open_folder, open_url, pick_file, pick_folder, Pick};
use crate::backend::system::host::{self, App};
use crate::backend::system::{fs_util, platform};
use crate::backend::{
    active_game_id, arg_str, backend, err_response, known_profile_or_error, ok_response, ok_with, wrap_result,
};

pub(in crate::backend) const CONFIG_FILE: &str = "launcher-config.json";
const SAVE_DEBOUNCE_MS: u64 = 100;
const READ_ATTEMPTS: u32 = 3;
const READ_RETRY_MS: u64 = 200;

// ------------ Safe Reading and Writing ------------
// Reads the file with retries, sets a broken one aside, restores the newest good copy, and writes through temp files so a crash cannot leave half a config.

// Returns the path beside a file with an extra suffix, such as its tmp or bak copy.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}.{suffix}", path.display()))
}

// Reads a file, retrying a few times while another program holds it locked.
fn read_with_retry(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut attempt = 1;
    loop {
        match std::fs::read(path) {
            Err(e)
                if attempt < READ_ATTEMPTS && matches!(e.raw_os_error(), Some(32) | Some(33)) =>
            {
                log::warn!(
                    "[config] {} is held by another program ({e}), retry {attempt}/{READ_ATTEMPTS}",
                    path.display()
                );
                std::thread::sleep(std::time::Duration::from_millis(READ_RETRY_MS));
                attempt += 1;
            }
            other => return other,
        }
    }
}

// Parses config bytes, skipping a byte order mark, and refuses anything that isn't a settings object.
fn parse_config_bytes(bytes: &[u8]) -> Result<Value, String> {
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    match serde_json::from_slice::<Value>(bytes) {
        Ok(v) if v.is_object() => Ok(v),
        Ok(_) => Err("it does not hold a settings object".to_string()),
        Err(e) => Err(e.to_string()),
    }
}

// Reads and parses one copy of the config, or none when it is missing or broken.
fn parse_config_copy(path: &Path) -> Option<Value> {
    parse_config_bytes(&std::fs::read(path).ok()?).ok()
}

// Returns the newest usable tmp or bak copy of the config with which one it was.
fn newest_good_copy(path: &Path) -> Option<(&'static str, Value)> {
    ["tmp", "bak"]
        .into_iter()
        .filter_map(|suffix| {
            let copy = sibling(path, suffix);
            let value = parse_config_copy(&copy)?;
            let modified = std::fs::metadata(&copy).and_then(|m| m.modified()).ok();
            Some((modified, suffix, value))
        })
        .max_by_key(|(modified, _, _)| *modified)
        .map(|(_, suffix, value)| (suffix, value))
}

// Removes the set-aside corrupt configs in the folder, except the one to keep.
fn prune_corrupt_backups(user_data: &Path, keep: Option<&Path>) {
    let prefix = format!("{CONFIG_FILE}.corrupt-");
    let keep = keep.and_then(Path::file_name);
    let Ok(entries) = std::fs::read_dir(user_data) else {
        return;
    };
    for entry in entries.flatten() {
        if keep == Some(entry.file_name().as_os_str()) {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(&prefix) {
            continue;
        }
        match std::fs::remove_file(entry.path()) {
            Ok(()) => log::info!("[config] Removed stale corrupt-config backup {name}"),
            Err(e) => log::warn!("[config] Could not remove {name}: {e}"),
        }
    }
}

// Moves a broken config aside, or copies it when it can't be moved, and returns where it went.
fn set_aside(path: &Path, read: &[u8]) -> std::io::Result<Option<PathBuf>> {
    let aside = fs_util::corrupt_sibling(path);
    let kept = match std::fs::rename(path, &aside) {
        Ok(()) => aside,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => match write_synced(&aside, read) {
            Ok(()) => aside,
            Err(_) => return Err(e),
        },
    };
    if let Some(dir) = path.parent() {
        prune_corrupt_backups(dir, Some(&kept));
    }
    Ok(Some(kept))
}

// Updates the last good copy of the config on a background thread, only touching it when unchanged.
fn keep_last_good_copy(path: &Path, bytes: Vec<u8>) -> Option<std::thread::JoinHandle<()>> {
    let bak = sibling(path, "bak");
    let spawned = std::thread::Builder::new()
        .name("config-backup".into())
        .spawn(move || {
            if std::fs::read(&bak).is_ok_and(|held| held == bytes) {
                let touched = std::fs::File::options()
                    .write(true)
                    .open(&bak)
                    .and_then(|f| f.set_modified(std::time::SystemTime::now()));
                if let Err(e) = touched {
                    log::warn!("[config] Could not refresh the last good copy of the config: {e}");
                }
                return;
            }
            let tmp = sibling(&bak, "tmp");
            let result = write_synced(&tmp, &bytes).and_then(|()| rename_with_retry(&tmp, &bak));
            if let Err(e) = result {
                let _ = std::fs::remove_file(&tmp);
                log::warn!("[config] Could not keep a last good copy of the config: {e}");
            }
        });
    match spawned {
        Ok(handle) => Some(handle),
        Err(e) => {
            log::warn!("[config] Could not start keeping a last good copy of the config: {e}");
            None
        }
    }
}

// Writes a file and flushes it to disk before returning.
fn write_synced(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

// Renames a file, retrying while another program holds it locked.
fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    fs_util::retry_while_locked(|| std::fs::rename(from, to))
}

// Tells whether the drive of a path can be reached, counting a path without a drive as reachable.
fn volume_reachable(path: &str) -> bool {
    match super::fs_util::drive_root(path) {
        Some(root) => std::fs::metadata(&root).is_ok(),
        None => true,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoadIssue {
    Missing,
    Damaged,
    Unreadable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Recovery {
    issue: LoadIssue,
    restored: bool,
}

// Describes for the log where a broken config was set aside.
fn kept_note(kept: &std::io::Result<Option<PathBuf>>) -> String {
    match kept {
        Ok(Some(aside)) => format!("backed up to {}", aside.display()),
        Ok(None) => "it is gone".to_string(),
        Err(e) => format!("it could not be moved aside ({e})"),
    }
}

// Returns the newest good copy of the config after a problem, logging whether defaults are used.
fn restore_newest_copy(path: &Path, problem: &str) -> Option<Value> {
    match newest_good_copy(path) {
        Some((suffix, value)) => {
            log::warn!("[config] {problem}; restored from the .{suffix} copy.");
            Some(value)
        }
        None => {
            log::warn!("[config] {problem}; no usable copy, so defaults are used.");
            None
        }
    }
}

// ------------ Config Store ------------
// The live config the rest of the backend reads and writes by dotted key, like behavior.modsEnabled. Changes are saved in the background.
pub struct LauncherConfig {
    path: PathBuf,
    user_data: PathBuf,
    data: RwLock<Value>,
    dirty: AtomicBool,
    save_pending: AtomicBool,
    read_failed: AtomicBool,
    read_failed_warned: AtomicBool,
    read_failed_kept: AtomicBool,
    save_lock: Mutex<()>,
    recovery: Option<Recovery>,
    backup: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl LauncherConfig {
    // Loads the config with defaults merged in, recovering from a missing, damaged or locked file.
    pub fn load(user_data: &Path) -> Arc<Self> {
        let path = user_data.join(CONFIG_FILE);
        let _ = std::fs::create_dir_all(user_data);

        let mut existing = Value::Object(Map::new());
        let mut unreadable = false;
        let mut recovery = None;
        let mut has_bom = false;
        let mut backup = None;

        match read_with_retry(&path) {
            Ok(bytes) => match parse_config_bytes(&bytes) {
                Ok(v) => {
                    existing = v;
                    has_bom = bytes.starts_with(b"\xEF\xBB\xBF");
                    log::info!("[config] Existing configuration loaded");
                    backup = keep_last_good_copy(&path, bytes);
                }
                Err(e) => {
                    let kept = set_aside(&path, &bytes);
                    let restored = restore_newest_copy(
                        &path,
                        &format!("Config was corrupt ({e}); {}", kept_note(&kept)),
                    );
                    recovery = Some(Recovery {
                        issue: LoadIssue::Damaged,
                        restored: restored.is_some(),
                    });
                    if let Some(v) = restored {
                        existing = v;
                    }
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match newest_good_copy(&path) {
                Some((suffix, v)) => {
                    existing = v;
                    recovery = Some(Recovery {
                        issue: LoadIssue::Missing,
                        restored: true,
                    });
                    log::warn!(
                        "[config] No config found, but its .{suffix} copy was; restored from that copy."
                    );
                }
                None => log::info!(
                    "[config] No existing config found — starting from defaults (first run)."
                ),
            },
            Err(e) => {
                unreadable = true;
                let restored = restore_newest_copy(
                    &path,
                    &format!(
                        "Failed to read existing config ({e}); it is left alone and changes in this session are not saved"
                    ),
                );
                recovery = Some(Recovery {
                    issue: LoadIssue::Unreadable,
                    restored: restored.is_some(),
                });
                if let Some(v) = restored {
                    existing = v;
                }
            }
        }

        let mut merged = default_config();
        if existing.is_object() {
            deep_merge(&mut merged, &existing);
        }
        sanitize_behavior(&mut merged);
        heal_library(&mut merged);
        heal_games(&mut merged);
        heal_media(&mut merged, "wallpaper");
        heal_media(&mut merged, "gameIcons");
        heal_game_settings(&mut merged);

        let needs_save = recovery.is_some() || has_bom || merged != existing;

        let cfg = Arc::new(Self {
            path,
            user_data: user_data.to_path_buf(),
            data: RwLock::new(merged),
            dirty: AtomicBool::new(false),
            save_pending: AtomicBool::new(false),
            read_failed: AtomicBool::new(unreadable),
            read_failed_warned: AtomicBool::new(false),
            read_failed_kept: AtomicBool::new(false),
            save_lock: Mutex::new(()),
            recovery,
            backup: Mutex::new(backup),
        });

        if !unreadable && needs_save {
            cfg.dirty.store(true, Ordering::SeqCst);
            if let Err(e) = cfg.save_now() {
                log::warn!("[config] Could not save merged config immediately: {e}");
            }
        }

        cfg
    }

    // Returns the active game id, or the default game when none is set.
    pub fn active_game_id(&self) -> String {
        match self.get("behavior.activeGameId") {
            Value::String(s) if !s.is_empty() => s,
            _ => game_profiles::DEFAULT_GAME_ID.to_string(),
        }
    }

    // Returns the notice to show at startup when the config was restored, reset or can't be saved.
    pub fn startup_notice(&self) -> Option<Value> {
        let recovery = self.recovery?;
        let loaded = if recovery.restored {
            "the last good copy was loaded"
        } else {
            "Peebify started with default settings"
        };
        let save_blocked = self.read_failed.load(Ordering::SeqCst);
        let (kind, title, text) = if save_blocked {
            (
                "warning",
                "Settings can't be saved",
                format!(
                    "Peebify couldn't open its settings file, most likely because another program is using it, so {loaded}. Changes you make now won't be saved. Close that program and restart Peebify."
                ),
            )
        } else {
            let problem = match recovery.issue {
                LoadIssue::Missing => "was missing",
                LoadIssue::Damaged => "was damaged",
                LoadIssue::Unreadable => "couldn't be opened",
            };
            if recovery.restored {
                (
                    "info",
                    "Settings restored from a backup",
                    format!(
                        "Peebify's settings file {problem}, so {loaded}. Changes from your last session may be missing."
                    ),
                )
            } else {
                (
                    "warning",
                    "Settings were reset",
                    format!(
                        "Peebify's settings file {problem} and no backup of it could be used, so your settings were reset."
                    ),
                )
            }
        };
        Some(json!({ "type": kind, "title": title, "text": text, "saveBlocked": save_blocked }))
    }

    // Clears or fixes install paths that are no longer valid, keeping those on unreachable drives or mid-move.
    pub fn sanitize_installed_paths_deferred(self: &Arc<Self>) -> bool {
        let mut changed = false;
        for id in GAME_IDS {
            let game_path = match self.get(&format!("games.{id}.gamePath")) {
                Value::String(s) if !s.is_empty() => s,
                _ => continue,
            };
            if self.get(&format!("games.{id}.pendingMove")).is_object() {
                log::info!("[config] {id} has an unfinished move, keeping the path for its recovery: {game_path}");
                continue;
            }
            if !volume_reachable(&game_path) {
                log::warn!(
                    "[config] Install drive for {id} is not reachable, keeping the path: {game_path}"
                );
                continue;
            }
            let profile = game_profiles::profile(id);
            let validation = game_profiles::validate_game_path_for_profile(&game_path, profile);
            if !validation.is_valid {
                log::info!(
                    "[config] Clearing invalid install path for {id} ({}): {game_path}",
                    validation.error.as_deref().unwrap_or("not a valid install")
                );
                self.set(&format!("games.{id}.gamePath"), json!(""));
                changed = true;
            } else if let Some(resolved) = validation.resolved_path {
                if resolved != game_path {
                    self.set(&format!("games.{id}.gamePath"), json!(resolved));
                    changed = true;
                }
            }
        }
        changed
    }

    // Reads a value by dotted key, or null when it is missing, and the whole config for an empty key.
    pub fn get(&self, key: &str) -> Value {
        let data = self.data.read();
        if key.is_empty() {
            return data.clone();
        }
        let mut cur: &Value = &data;
        for k in key.split('.') {
            match cur.get(k) {
                Some(v) => cur = v,
                None => return Value::Null,
            }
        }
        cur.clone()
    }

    // Stores a value by dotted key and schedules a save.
    pub fn set(self: &Arc<Self>, key: &str, value: Value) -> bool {
        self.update(key, |slot| {
            *slot = value;
            true
        })
    }

    // Changes a value by dotted key in place, saving only when it really changed.
    pub fn update(self: &Arc<Self>, key: &str, apply: impl FnOnce(&mut Value) -> bool) -> bool {
        if key.is_empty() {
            return false;
        }
        {
            let mut data = self.data.write();
            let mut value = lookup(&data, key).cloned().unwrap_or(Value::Null);
            if !apply(&mut value) {
                return false;
            }
            if lookup(&data, key) == Some(&value) {
                return true;
            }
            set_path(&mut data, key, value);
        }
        self.schedule_save();
        true
    }

    // Marks the config changed and saves it shortly after, merging quick changes into one write.
    fn schedule_save(self: &Arc<Self>) {
        self.dirty.store(true, Ordering::SeqCst);
        if self.save_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = Arc::clone(self);
        host::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(SAVE_DEBOUNCE_MS)).await;
            me.save_pending.store(false, Ordering::SeqCst);
            match host::spawn_blocking(move || me.save_now()).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => log::error!("[config] debounced save failed: {e}"),
                Err(e) => log::error!("[config] debounced save did not run: {e}"),
            }
        });
    }

    // Saves pending changes right away, logging a failure.
    pub fn flush(&self) {
        if let Err(e) = self.save_now() {
            log::error!("[config] flush failed: {e}");
        }
    }

    // Saves pending changes now, holding the save lock.
    fn save_now(&self) -> Result<(), String> {
        let _guard = self.save_lock.lock();
        self.save_locked()
    }

    // Writes the config through a temp file when it changed, holding back while an unread file must be kept.
    fn save_locked(&self) -> Result<(), String> {
        if self.read_failed.load(Ordering::SeqCst) {
            self.dirty.store(true, Ordering::SeqCst);
            if !self.unread_config_replaceable() {
                return Ok(());
            }
            self.read_failed.store(false, Ordering::SeqCst);
        }

        if !self.dirty.swap(false, Ordering::SeqCst) {
            return Ok(());
        }

        let text = serde_json::to_string(&*self.data.read())
            .map_err(|e| format!("serialize failed: {e}"))?;

        let restore_dirty = |e: String| {
            self.dirty.store(true, Ordering::SeqCst);
            e
        };

        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = sibling(&self.path, "tmp");
        fs_util::retry_while_locked(|| write_synced(&tmp, text.as_bytes()))
            .map_err(|e| restore_dirty(format!("write failed for {}: {e}", tmp.display())))?;
        rename_with_retry(&tmp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            restore_dirty(format!("rename failed for {}: {e}", self.path.display()))
        })?;
        Ok(())
    }

    // Tells whether a config that couldn't be read at startup may now be overwritten.
    fn unread_config_replaceable(&self) -> bool {
        if self.read_failed_kept.load(Ordering::SeqCst) {
            return false;
        }
        let reason = if !self.recovery.is_some_and(|r| r.restored) {
            "this session runs on defaults".to_string()
        } else {
            match std::fs::read(&self.path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    log::info!(
                        "[config] The config that could not be read at startup is gone, so settings are saved again."
                    );
                    return true;
                }
                Err(e) => format!("it still can't be read ({e})"),
                Ok(bytes) => match parse_config_bytes(&bytes) {
                    Ok(_) => {
                        self.read_failed_kept.store(true, Ordering::SeqCst);
                        "it can be read now, so it is kept as it is".to_string()
                    }
                    Err(problem) => match set_aside(&self.path, &bytes) {
                        Ok(kept) => {
                            log::warn!(
                                "[config] The config that could not be read at startup is damaged ({problem}); {}, so settings are saved again.",
                                kept_note(&Ok(kept))
                            );
                            return true;
                        }
                        Err(e) => {
                            format!("it is damaged ({problem}) but can't be moved aside ({e})")
                        }
                    },
                },
            }
        };
        if !self.read_failed_warned.swap(true, Ordering::SeqCst) {
            log::error!(
                "[config] The configuration file could not be read at startup and {reason}, so \
                 it is not overwritten and settings changed in this session are not saved. \
                 Restart the launcher once nothing else is holding the file."
            );
        }
        false
    }

    // Waits for the background update of the last good copy to finish.
    fn wait_for_backup(&self) {
        if let Some(handle) = self.backup.lock().take() {
            let _ = handle.join();
        }
    }

    // Resets the config to defaults and removes caches and backups, keeping each game's install path.
    pub fn wipe(&self) -> Result<(), String> {
        log::info!("[config] Wiping launcher configuration data...");
        self.wait_for_backup();
        let _guard = self.save_lock.lock();
        self.read_failed.store(false, Ordering::SeqCst);

        let fresh = {
            let old = self.data.read();
            let mut fresh = default_config();
            for id in GAME_IDS {
                if let Some(path) = old["games"][id]["gamePath"]
                    .as_str()
                    .filter(|p| !p.is_empty())
                {
                    fresh["games"][id]["gamePath"] = json!(path);
                }
            }
            fresh
        };

        let _ = std::fs::remove_file(sibling(&self.path, "tmp"));
        let _ = std::fs::remove_file(sibling(&self.path, "bak"));
        let _ = std::fs::remove_file(sibling(&self.path, "bak.tmp"));
        prune_corrupt_backups(&self.user_data, None);

        for cache in [
            "api-config-cache.json",
            "api-config-cache.json.tmp",
            "mods/profiles.json",
            "mods/profiles.json.tmp",
            "mods/profiles.json.bak",
        ] {
            let _ = std::fs::remove_file(self.user_data.join(cache));
        }
        for dir in ["wallpaper-cache", "manifest-cache"] {
            let path = self.user_data.join(dir);
            if path.exists() {
                match std::fs::remove_dir_all(&path) {
                    Ok(()) => log::info!("[config] Removed cache directory {dir}"),
                    Err(e) => log::warn!("[config] Could not remove {dir}: {e}"),
                }
            }
        }

        *self.data.write() = fresh;
        self.dirty.store(true, Ordering::SeqCst);
        self.save_locked()?;

        log::info!(
            "[config] Configuration data wiped successfully, install locations were kept"
        );
        Ok(())
    }
}

// Finds a value by dotted key, or none when any part is missing.
fn lookup<'a>(root: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.').try_fold(root, |cur, k| cur.get(k))
}

// Sets a value by dotted key, creating or replacing objects along the way.
fn set_path(root: &mut Value, key: &str, value: Value) {
    if !root.is_object() {
        *root = Value::Object(Map::new());
    }
    let keys: Vec<&str> = key.split('.').collect();
    let mut cur = root;
    for k in &keys[..keys.len() - 1] {
        let Some(map) = cur.as_object_mut() else {
            return;
        };
        let entry = map
            .entry((*k).to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !entry.is_object() {
            *entry = Value::Object(Map::new());
        }
        cur = entry;
    }
    if let Some(map) = cur.as_object_mut() {
        map.insert(keys[keys.len() - 1].to_string(), value);
    }
}

// ------------ Settings Commands ------------
// What the window calls to read and change settings: the keys it may write and how each value is checked, switching
// games and finding their install folders, and the general behavior settings.

// ------------ Config Commands ------------
// Reading config for the window, with some keys kept out of its reach, setting a value from the backend, and applying
// each game's voice pack language and content tags.

// Stores a config value from the backend, bypassing the window's write checks.
pub(crate) fn set_config_value(app: &App, key: &str, value: Value) {
    backend(app).config.set(key, value);
}

// Tells whether the window may read a config key, which keeps the account out of its reach.
fn config_key_readable(key: &str) -> bool {
    key != "account" && !key.starts_with("account.")
}

// Answers the window's request for one config key or a list of keys, refusing account keys.
pub(in crate::backend) async fn get_config(app: &App, args: &[Value]) -> Result<Value, String> {
    if let Some(key) = arg_str(args, 0) {
        if !config_key_readable(key) {
            return Ok(err_response(format!("'{key}' cannot be read by the interface")));
        }
        return Ok(ok_with(json!({ "value": backend(app).config.get(key) })));
    }
    if let Some(keys) = args.first().and_then(Value::as_array) {
        let config = &backend(app).config;
        let mut values = Map::new();
        for key in keys {
            let Some(key) = key.as_str().filter(|k| !k.is_empty()) else {
                return Ok(err_response("Config keys must be non-empty strings"));
            };
            if !config_key_readable(key) {
                return Ok(err_response(format!("'{key}' cannot be read by the interface")));
            }
            values.insert(key.to_string(), config.get(key));
        }
        return Ok(ok_with(json!({ "values": values })));
    }
    Ok(err_response("Name the config keys to read."))
}

// Reads a content tag list from a config value, or none when it isn't a list.
pub(crate) fn parse_content_tags(value: &Value) -> Option<Vec<String>> {
    let list = value.as_array()?;
    Some(
        list.iter()
            .filter_map(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

// Applies each game's saved voice pack language, content tags and download server to its profile.
pub(crate) fn apply_game_packs(config: &LauncherConfig) {
    for id in GAME_IDS {
        if let Value::String(lang) = config.get(&format!("games.{id}.voicePackLanguage")) {
            game_profiles::set_audio_language(id, &lang);
        }
        if let Value::String(region) = config.get(&format!("games.{id}.serverRegion")) {
            game_profiles::set_server_region(id, &region);
        }
        let tags = config.get(&format!("games.{id}.contentTags"));
        game_profiles::set_content_tags(id, parse_content_tags(&tags));
    }
}

// ------------ What the Window May Change ------------
// The list of settings the interface can write, with the type each one must have, and the handler that applies a change.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ValueKind {
    Bool,
    Str,
    StrArray,
    StrArrayOrNull,
}

impl ValueKind {
    // Tells whether a value has the type this setting kind needs.
    fn accepts(self, value: &Value) -> bool {
        match self {
            ValueKind::Bool => value.is_boolean(),
            ValueKind::Str => value.is_string(),
            ValueKind::StrArray => value
                .as_array()
                .is_some_and(|list| list.iter().all(Value::is_string)),
            ValueKind::StrArrayOrNull => value.is_null() || ValueKind::StrArray.accepts(value),
        }
    }
}

const WRITABLE_KEYS: &[(&str, ValueKind)] = &[
    ("behavior.modsEnabled", ValueKind::Bool),
    ("library.visible", ValueKind::StrArray),
    ("library.setupComplete", ValueKind::Bool),
];

const WRITABLE_GAME_KEYS: &[(&str, ValueKind)] = &[
    ("afterExit", ValueKind::Str),
    ("autoUpdate", ValueKind::Bool),
    ("autoUpdateOnStartup", ValueKind::Bool),
    ("autoUpdateSchedule", ValueKind::Str),
    ("beforeLaunch", ValueKind::Str),
    ("borderless", ValueKind::Bool),
    ("contentTags", ValueKind::StrArrayOrNull),
    ("customLauncherArgs", ValueKind::Str),
    ("graphicsApi", ValueKind::Str),
    ("highPriority", ValueKind::Bool),
    ("instantReplay", ValueKind::Bool),
    ("launchArgs", ValueKind::Str),
    ("launchEnv", ValueKind::Str),
    ("launchViaSteam", ValueKind::Bool),
    ("overlay", ValueKind::Bool),
    ("playtimeColor", ValueKind::Str),
    ("resolution", ValueKind::Str),
    ("resourceQuality", ValueKind::Str),
    ("serverRegion", ValueKind::Str),
    ("shaderPrecompile", ValueKind::Bool),
    ("shaderRecord", ValueKind::Bool),
    ("shaderTraversal", ValueKind::Bool),
    ("voicePackLanguage", ValueKind::Str),
];

// Checks that the window may write this key with a value of the right type.
fn renderer_may_write(key: &str, value: &Value) -> Result<(), String> {
    if let Some((_, kind)) = WRITABLE_KEYS.iter().find(|(k, _)| *k == key) {
        return if kind.accepts(value) {
            Ok(())
        } else {
            Err(format!("the value for '{key}' has the wrong type"))
        };
    }

    if let Some(rest) = key.strip_prefix("games.") {
        if let Some((id, leaf)) = rest.split_once('.') {
            if !game_profiles::is_known_game_id(id) {
                return Err(format!("'{id}' is not a known game"));
            }
            if let Some((_, kind)) = WRITABLE_GAME_KEYS.iter().find(|(k, _)| *k == leaf) {
                return if kind.accepts(value) {
                    Ok(())
                } else {
                    Err(format!("the value for '{key}' has the wrong type"))
                };
            }
        }
    }

    Err(format!("'{key}' is not a setting the interface may change"))
}

// Refuses a change of download server while the game is installed, since its files came from the other server.
fn server_region_may_change(app: &App, id: &str) -> Result<(), String> {
    let profile = game_profiles::profile(id);
    let path = backend(app).config.get(&format!("games.{id}.gamePath"));
    let installed = path
        .as_str()
        .filter(|path| !path.is_empty())
        .is_some_and(|path| Path::new(path).join(game_profiles::executable_name(profile)).is_file());
    if !installed {
        return Ok(());
    }
    let name = game_profiles::display_name(profile);
    Err(format!("{name} is installed, so its server can only change after it is uninstalled."))
}

const SETTING_LOG_MAX_CHARS: usize = 120;

// Shortens a setting value for the log to at most 120 characters.
fn setting_log_value(value: &str) -> String {
    if value.chars().count() <= SETTING_LOG_MAX_CHARS {
        return value.to_string();
    }
    let head: String = value.chars().take(SETTING_LOG_MAX_CHARS).collect();
    format!("{head}...")
}

// Tells whether a library change matters, ignoring a reordered visible list.
fn library_change_needs_sync(key: &str, previous: &Value, value: &Value) -> bool {
    if key != "library.visible" {
        return previous != value;
    }
    let ids = |list: &Value| -> std::collections::BTreeSet<String> {
        list.as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    };
    ids(previous) != ids(value)
}

// Applies a config write from the window after checking it, then wakes what depends on that key.
pub(in crate::backend) async fn set_config(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(key) = args
        .first()
        .and_then(|v| v.as_str())
        .filter(|k| !k.is_empty())
    else {
        return Ok(err_response("Failed to set config value"));
    };
    let value = args.get(1).cloned().unwrap_or(Value::Null);

    if let Err(reason) = renderer_may_write(key, &value) {
        log::warn!("[config] Rejected a set-config write: {reason}");
        return Ok(err_response(format!(
            "Failed to set config value: {reason}"
        )));
    }
    if let Some(id) = key
        .strip_prefix("games.")
        .and_then(|rest| rest.strip_suffix(".voicePackLanguage"))
    {
        super::super::library::game_profiles::set_audio_language(id, value.as_str().unwrap_or_default());
        crate::backend::downloads::install::invalidate_preview(id);
    }
    if let Some(id) = key.strip_prefix("games.").and_then(|rest| rest.strip_suffix(".serverRegion")) {
        if let Err(reason) = server_region_may_change(app, id) {
            return Ok(err_response(reason));
        }
        super::super::library::game_profiles::set_server_region(id, value.as_str().unwrap_or_default());
        crate::backend::downloads::install::invalidate_preview(id);
    }
    if let Some(id) = key
        .strip_prefix("games.")
        .and_then(|rest| rest.strip_suffix(".contentTags"))
    {
        super::super::library::game_profiles::set_content_tags(id, parse_content_tags(&value));
        crate::backend::downloads::install::invalidate_preview(id);
    }
    let previous = key
        .starts_with("library.")
        .then(|| backend(app).config.get(key));
    set_config_value(app, key, value.clone());
    let shown = value.as_str().map_or_else(|| value.to_string(), str::to_string);
    log::info!("[settings] {key} = {}", setting_log_value(&shown));
    let game_key = key.strip_prefix("games.").and_then(|rest| rest.split_once('.'));
    if let Some((id, "shaderRecord")) = game_key.filter(|_| value == Value::Bool(false)) {
        crate::backend::shaders::recorder::stop(app, id, crate::backend::shaders::recorder::TURNED_OFF);
    }
    if let Some((id, "shaderRecord")) = game_key.filter(|_| value == Value::Bool(true)) {
        crate::backend::shaders::recorder::accept_now(app, id);
    }
    if let Some((id, "shaderTraversal")) = game_key.filter(|_| value == Value::Bool(false)) {
        let reason = crate::backend::shaders::recorder::TRAVERSAL_TURNED_OFF;
        crate::backend::shaders::recorder::stop_traversal(app, id, reason);
    }
    if let Some((id, "shaderTraversal")) = game_key.filter(|_| value == Value::Bool(true)) {
        crate::backend::shaders::recorder::accept_now(app, id);
    }
    if let Some((id, leaf @ ("overlay" | "instantReplay"))) = game_key {
        backend(app).overlay.on_game_setting_changed(id, leaf);
    }
    let game_key = game_key.map(|(_, name)| name);
    let shader_key =
        matches!(game_key, Some("shaderPrecompile" | "graphicsApi" | "modsEnabled"));
    if key == "behavior.modsEnabled" || shader_key {
        backend(app).shaders.settings_changed();
    }
    if key == "behavior.modsEnabled" {
        crate::backend::mods::xxmi_tools::wake();
    }
    if previous.is_some_and(|previous| library_change_needs_sync(key, &previous, &value)) {
        backend(app).wallpaper.wake("after a library change");
    }
    let _ = app.emit("settings-changed", json!({ "key": key, "value": value }));
    Ok(ok_response())
}

// Returns the launcher's version to the window.
pub(in crate::backend) async fn get_app_version(_app: &App) -> Result<Value, String> {
    Ok(ok_with(json!({
        "version": host::VERSION
    })))
}

// ------------ Game Selection and Paths ------------
// Switching the active game, browsing for or auto-detecting an install folder, and choosing a custom launcher.

// Switches the active game and fetches its wallpaper when it isn't cached yet.
pub(in crate::backend) async fn set_active_game(app: &App, args: &[Value]) -> Result<Value, String> {
    let requested = args.first().and_then(|v| v.as_str()).unwrap_or("");
    if let Some(refusal) = crate::backend::unknown_game_refusal(Some(requested)) {
        return Ok(refusal);
    }
    let profile = game_profiles::profile(requested);
    let id = game_profiles::profile_id(profile).to_string();
    set_config_value(app, "behavior.activeGameId", json!(id));
    backend(app).wallpaper.wake_if_uncached(&id);
    Ok(ok_with(json!({ "activeGameId": id })))
}

// Returns the folder a game path picker opens in, from the current path or a default install folder.
pub(in crate::backend) fn browse_start_dir(app: &App, profile: &Value) -> Option<String> {
    let key = format!("games.{}.gamePath", game_profiles::profile_id(profile));
    let current = backend(app).config.get(&key);
    let current_parent = current
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| Path::new(s).parent().map(Path::to_path_buf));
    current_parent
        .into_iter()
        .chain(
            game_profiles::default_install_dirs(profile)
                .into_iter()
                .filter_map(|(_, dir)| dir.parent().map(Path::to_path_buf)),
        )
        .find(|dir| dir.is_dir())
        .map(|dir| dir.to_string_lossy().into_owned())
}

// Refuses to locate a game while it has a download, repair, move or uninstall running or queued.
fn refuse_locate_beside_job(app: &App, profile: &Value) -> Option<Value> {
    let id = game_profiles::profile_id(profile);
    if !backend(app).engine.queue.has_job_for(id) && !file_ops::is_uninstalling(id) {
        return None;
    }
    log::info!("Refusing to locate {id} because it has an operation running or queued.");
    Some(err_response(format!(
        "Finish or cancel {}'s current download, repair or move first.",
        game_profiles::display_name(profile)
    )))
}

// Saves a located install path and clears any pending install and its install markers.
fn adopt_located_path(app: &App, profile: &Value, resolved: &str, picked: Option<&str>) {
    let id = game_profiles::profile_id(profile);
    set_config_value(app, &format!("games.{id}.gamePath"), json!(resolved));
    crate::backend::downloads::commands::clear_pending_install(app, id);
    crate::backend::downloads::validator::clear_install_marker(Path::new(resolved));
    if let Some(picked) = picked.filter(|p| *p != resolved) {
        crate::backend::downloads::validator::clear_install_marker(Path::new(picked));
    }
}

// Lets the user pick a game's install folder, checks it and saves the resolved path.
pub(in crate::backend) async fn browse_game_path(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match known_profile_or_error(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    if let Some(refusal) = refuse_locate_beside_job(app, profile) {
        return Ok(refusal);
    }

    let selected = pick_folder(
        Pick {
            title: format!("Select {} Installation Folder", game_profiles::display_name(profile)),
            default_path: browse_start_dir(app, profile),
            ..Pick::default()
        },
    )
    .await?;
    let Some(selected) = selected else {
        return Ok(cancelled_pick());
    };

    let selected_for_walk = selected.clone();
    let validation = host::spawn_blocking(move || {
        game_profiles::validate_game_path_for_profile(&selected_for_walk, profile)
    })
    .await
    .map_err(|e| e.to_string())?;

    if validation.is_valid {
        if let Some(refusal) = refuse_locate_beside_job(app, profile) {
            return Ok(refusal);
        }
        let resolved = validation.resolved_path.unwrap_or_else(|| selected.clone());
        adopt_located_path(app, profile, &resolved, Some(&selected));
        game_profiles::resolve_audio_language(app, profile, Path::new(&resolved), None).await;
        Ok(ok_with(json!({ "path": resolved })))
    } else {
        Ok(err_response(
            validation.error.as_deref().unwrap_or("Invalid game path"),
        ))
    }
}

const LAUNCHER_EXTENSIONS: [&str; 3] = ["exe", "bat", "cmd"];

// Returns the answer the window gets when the user cancels a picker.
fn cancelled_pick() -> Value {
    json!({ "success": false, "cancelled": true })
}

// Lets the user pick a program that starts the game, or clears the custom launcher.
pub(in crate::backend) async fn set_custom_launcher(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(game_id) = args.first().and_then(Value::as_str) else {
        return Ok(err_response("No game was given."));
    };
    if !game_profiles::is_known_game_id(game_id) {
        return Ok(err_response(format!("'{game_id}' is not a known game.")));
    }
    let key = format!("games.{game_id}.customLauncher");

    if args.get(1).and_then(Value::as_str) != Some("pick") {
        set_config_value(app, &key, Value::String(String::new()));
        log::info!("[config] the custom launcher for {game_id} was cleared");
        return Ok(ok_with(json!({ "path": "" })));
    }

    let picked = pick_file(
        Pick {
            title: "Choose the program that starts the game".into(),
            filters: &[("Program", &LAUNCHER_EXTENSIONS)],
            ..Pick::default()
        },
    )
    .await?;
    let Some(path) = picked else {
        return Ok(cancelled_pick());
    };

    let candidate = Path::new(&path);
    if !candidate
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            LAUNCHER_EXTENSIONS
                .iter()
                .any(|ok| e.eq_ignore_ascii_case(ok))
        })
    {
        return Ok(err_response("Pick a program: an .exe, .bat or .cmd file."));
    }
    if !candidate.is_file() {
        return Ok(err_response(format!("There is no file at {path}.")));
    }

    set_config_value(app, &key, Value::String(path.clone()));
    log::info!("[config] the custom launcher for {game_id} is now {path}");
    Ok(ok_with(json!({ "path": path })))
}

// Looks for the game in Peebify's default install folders and saves it when found.
pub(in crate::backend) async fn detect_default_game_path(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let profile = match known_profile_or_error(app, arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    if let Some(refusal) = refuse_locate_beside_job(app, profile) {
        return Ok(refusal);
    }

    let (found, unfinished) = host::spawn_blocking(move || {
        let found = game_profiles::install_in_default_dirs(profile);
        let unfinished = found.is_none()
            && game_profiles::default_install_dirs(profile)
                .iter()
                .any(|(_, dir)| {
                    dir.is_dir() && game_profiles::is_unfinished_fresh_install(dir, dir)
                });
        (found, unfinished)
    })
    .await
    .map_err(|e| e.to_string())?;

    if let Some(resolved) = found {
        if let Some(refusal) = refuse_locate_beside_job(app, profile) {
            return Ok(refusal);
        }
        adopt_located_path(app, profile, &resolved, None);
        game_profiles::resolve_audio_language(app, profile, Path::new(&resolved), None).await;
        return Ok(ok_with(json!({ "path": resolved })));
    }
    if unfinished {
        return Ok(err_response(
            "The install at Peebify's default location never finished. Install the game again to pick up where it stopped.",
        ));
    }
    Ok(err_response(
        "Nothing installed at Peebify's default install location.",
    ))
}

// ------------ Behavior Settings ------------
// Reads and saves the general launcher settings, merging in only what changed.

// Returns the general settings as flat text values, with the startup config notice.
pub(in crate::backend) async fn get_settings(app: &App) -> Result<Value, String> {
    let behavior = backend(app).config.get("behavior");
    let mut flat = Map::new();
    if let Some(b) = behavior.as_object() {
        for (k, v) in b {
            let s = match v {
                Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            flat.insert(k.clone(), json!(s));
        }
        let truthy = |v: Option<&Value>| match v {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0) != 0.0,
            Some(Value::String(s)) => !s.is_empty(),
            _ => false,
        };
        flat.insert(
            "animatedWallpaper".to_string(),
            json!(if truthy(b.get("disableAnimations")) {
                "false"
            } else {
                "true"
            }),
        );
        super::updater::settings_view(b, &mut flat);
    }
    Ok(ok_with(json!({
        "settings": Value::Object(flat),
        "configNotice": backend(app).config.startup_notice(),
    })))
}

const BACKEND_OWNED_BEHAVIOR: [&str; 4] = ["modsPath", "overlayCaptureFolder", "activeGameId", "overlayDefaults"];

// Checks that a setting id may be set directly, refusing those with their own control.
fn setting_may_write(key: &str) -> Result<(), String> {
    if key.is_empty() || key.contains('.') {
        return Err(format!("'{key}' is not a setting id"));
    }
    if BACKEND_OWNED_BEHAVIOR.contains(&key)
        || crate::backend::overlay::HOTKEYS.iter().any(|(id, _, _)| *id == key)
    {
        return Err(format!("'{key}' has its own control and cannot be set directly"));
    }
    Ok(())
}

// Turns a setting id and text value into the stored behavior changes.
fn setting_delta(key: &str, value: &str) -> Map<String, Value> {
    if let Some(delta) = super::updater::setting_delta(key, value) {
        return delta;
    }
    let mut delta = Map::new();
    match key {
        "animatedWallpaper" => {
            delta.insert("disableAnimations".to_string(), json!(value != "true"));
        }
        _ if value == "true" || value == "false" => {
            delta.insert(key.to_string(), json!(value == "true"));
        }
        _ => {
            delta.insert(key.to_string(), json!(value));
        }
    }
    delta
}

// Saves one general setting from the window and wakes what depends on it.
pub(in crate::backend) async fn set_setting(app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(key) = args
        .first()
        .and_then(|v| v.as_str())
        .filter(|k| !k.is_empty())
    else {
        return Ok(err_response("Missing setting id"));
    };
    let value = args
        .get(1)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    if let Err(reason) = setting_may_write(key) {
        log::warn!("[config] Rejected a set-setting write: {reason}");
        return Ok(err_response(format!("Failed to save the setting: {reason}")));
    }

    let saved = save_behavior_settings(app, &[Value::Object(setting_delta(key, &value))]).await?;
    if saved.get("success") != Some(&Value::Bool(true)) {
        return Ok(saved);
    }
    log::info!("[settings] {key} = {}", setting_log_value(&value));
    if key == "animatedWallpaper" && value == "true" {
        backend(app).wallpaper.wake("after animated wallpapers were turned on");
    }
    if key == "peebifyContent" && value == "true" {
        backend(app).wallpaper.wake("after Peebify online content was turned on");
        crate::backend::system::remote_config::spawn_refresh(app);
    }
    if key == "peebifyContent" {
        super::remote_config::follow_content(app);
    }
    if key == "peebifyContent" || key == "usageCheckIn" {
        super::remote_config::spawn_usage_round(app);
    }
    if key.starts_with("overlay") {
        backend(app).overlay.on_setting_changed(key);
    }
    if key == "uiScale" {
        backend(app).window.apply_ui_scale();
    }
    if key.starts_with("shader") || key == "modsEnabled" || key == "peebifyContent" {
        backend(app).shaders.settings_changed();
    }
    if key == "checkForUpdates" || key == "allowRollback" {
        super::updater::setting_changed(app, key, &value);
    }
    if key.starts_with("download") {
        let behavior = backend(app).config.get("behavior");
        super::http::shared_transfer().apply_settings(transfer_settings(&behavior));
    }
    let _ = app.emit("settings-changed", json!({ "key": key, "value": value }));
    Ok(saved)
}

// Merges changes into the behavior settings and tells whether remembering the window was just turned on.
fn merge_behavior(behavior: &mut Value, delta: &Map<String, Value>) -> bool {
    let current = behavior.take();
    let mut updated = current.as_object().cloned().unwrap_or_default();
    for (k, v) in delta {
        updated.insert(k.clone(), v.clone());
    }
    let mut wrapper = json!({ "behavior": Value::Object(updated) });
    sanitize_behavior(&mut wrapper);
    *behavior = wrapper["behavior"].take();
    delta.get("rememberWindowState") == Some(&Value::Bool(true))
        && current["rememberWindowState"] != Value::Bool(true)
}

// Saves changed behavior settings, updating start with Windows first and failing if that can't be changed.
async fn save_behavior_settings(
    app: &App,
    args: &[Value],
) -> Result<Value, String> {
    let Some(new_behavior) = args.first().and_then(|v| v.as_object()) else {
        return Ok(err_response("Invalid behavior settings payload"));
    };

    let before = backend(app).config.get("behavior");

    let mut note = None;
    if let Some(new_boot) = new_behavior.get("startOnBoot") {
        if *new_boot != before["startOnBoot"] {
            let enable = new_boot.as_bool().unwrap_or(false);
            match platform::manage_windows_startup(enable).await {
                Ok(partial) => {
                    log::info!(
                        "[config] Start on boot {}",
                        if enable { "enabled" } else { "disabled" }
                    );
                    note = partial;
                }
                Err(e) => {
                    log::error!("[config] Failed to manage startup methods: {e}");
                    return Ok(err_response(format!(
                        "Could not update \"start on boot\": {e}"
                    )));
                }
            }
        }
    }

    let mut remember_turned_on = false;
    backend(app).config.update("behavior", |behavior| {
        remember_turned_on = merge_behavior(behavior, new_behavior);
        true
    });
    if remember_turned_on {
        backend(app).window.schedule_window_state_save();
    }
    if new_behavior.contains_key("modsEnabled") || new_behavior.contains_key("modsPath") {
        crate::backend::mods::xxmi_tools::wake();
    }
    if crate::backend::library::discord::settings_changed(&before, &backend(app).config.get("behavior")) {
        crate::backend::library::discord::refresh(app);
    }

    match note {
        Some(text) => Ok(ok_with(json!({
            "warningTitle": "Start with Windows",
            "warning": text,
        }))),
        None => Ok(ok_response()),
    }
}

// ------------ Config Defaults ------------
// What a fresh config looks like, for the launcher and for each game, and the repairs that put back anything missing or
// of the wrong type when a config loads.

const EMPTY_OK: [&str; 1] = ["overlayAudioTracks"];

// Returns a game's empty playtime record, including the empty sessions list.
fn default_playtime_full() -> Value {
    json!({
        "totalPlaytime": 0,
        "dailyPlaytime": {},
        "sessionCount": 0,
        "mostRecentSession": null,
        "sessions": []
    })
}

// Returns the empty playtime record without its sessions list, for healing a game's playtime.
fn default_playtime_slice() -> Value {
    let mut slice = default_playtime_full();
    slice.as_object_mut().expect("the playtime default is an object").remove("sessions");
    slice
}

// Returns a media slice that uses the built-in image with no custom path.
fn default_media_slice() -> Value {
    json!({ "type": "default", "path": null })
}

// Returns the default media slice for every known game, keyed by game id.
fn per_game_media() -> Value {
    Value::Object(
        GAME_IDS
            .iter()
            .map(|id| (id.to_string(), default_media_slice()))
            .collect(),
    )
}

// Gives the default graphics API for a game that offers a choice, or None when it offers none.
fn graphics_api_default(profile: &Value) -> Option<&str> {
    profile.get("graphicsApiArgs")?;
    Some(
        profile
            .get("graphicsApiDefault")
            .and_then(Value::as_str)
            .unwrap_or("dx11"),
    )
}

// Builds a fresh game entry with only the settings its profile supports.
fn default_game(id: &str) -> Value {
    let profile = game_profiles::profile(id);
    let mut game = Map::new();
    game.insert("gamePath".into(), json!(""));
    if let Some(api) = graphics_api_default(profile) {
        game.insert("graphicsApi".into(), json!(api));
    }
    if let Some(quality) = game_profiles::resource_quality_default(profile) {
        game.insert("resourceQuality".into(), json!(quality));
    }
    if profile.get("steamAppId").is_some() {
        game.insert("launchViaSteam".into(), json!(true));
    }
    if game_profiles::mod_config(profile).is_some() {
        game.insert("modsEnabled".into(), json!(false));
    }
    for (key, value) in crate::backend::mods::game_settings::defaults(profile) {
        game.insert(key.into(), value);
    }
    if profile.get("fpsUnlock") == Some(&Value::Bool(true)) || profile.get("fpsSetting").is_some() {
        game.insert("fpsUnlock".into(), json!(false));
        game.insert("fpsUnlockTarget".into(), json!(120));
        game.insert("fpsUnlockPowerSave".into(), json!(false));
        game.insert("fpsUnlockBackgroundFps".into(), json!(30));
    }
    game.insert("playtime".into(), default_playtime_full());
    Value::Object(game)
}

// Builds the whole fresh config: every game, the window, behavior, media and library.
fn default_config() -> Value {
    let games: Map<String, Value> = GAME_IDS
        .iter()
        .map(|id| (id.to_string(), default_game(id)))
        .collect();
    json!({
        "games": games,
        "window": {
            "width": 1280,
            "height": 720,
            "maximized": false
        },
        "behavior": default_behavior(),
        "wallpaper": per_game_media(),
        "gameIcons": per_game_media(),
        "library": {
            "visible": [],
            "setupComplete": false
        }
    })
}

// Returns the default value of every behavior setting.
fn default_behavior() -> Value {
    json!({
        "closeAction": "close",
        "minimizeAction": "minimize",
        "startOnBoot": false,
        "startOnBootAction": "open",
        "launchAction": "minimize",
        "reopenAfterGameClose": true,
        "rememberWindowState": true,
        "hideSocials": false,
        "hideBottomRightButtons": false,
        "hideSidebarPlaytime": false,
        "hideSidebarGallery": false,
        "hideSidebarDownloads": false,
        "hideSidebarMods": false,
        "hideSidebarVersion": false,
        "hidePlaytime": false,
        "hideNewsPanel": false,
        "disableAnimations": false,
        "osNotifications": true,
        "uiScale": "100",
        "activeGameId": "wuwa",

        "downloadSpeedLimit": "0",
        "downloadConnections": "0",
        "downloadWhileGaming": "off",

        "shaderPrecompile": true,
        "shaderBeforeLaunch": "always",
        "shaderBackground": "idle",
        "shaderShareDownload": true,
        "shaderShareUpload": true,
        "shaderThreads": "0",
        "shaderBackgroundThreads": "0",
        "shaderCompileMemory": "0",
        "shaderRecordLimit": "1024",
        "shaderRayTracing": true,

        "modsEnabled": false,
        "modsPath": "",
        "modsPerPage": "16",
        "showNsfwMods": false,

        "overlayEnabled": false,
        "overlayHotkey": "Alt+P",
        "overlayShotHotkey": "Alt+S",
        "overlayRecHotkey": "Alt+C",
        "overlayReplayHotkey": "Alt+L",
        "overlayCaptureFolder": "",
        "overlayShotFormat": "png",
        "overlayShotQuality": "90",
        "overlayShotToast": true,
        "overlayRecRes": "native",
        "overlayRecFps": "60",
        "overlayRecCodec": "h264",
        "overlayRecQuality": "balanced",
        "overlayKeepClips": "forever",
        "overlayAudioTracks": "desktop",
        "overlayAudioDiscord": "",
        "overlayDefaults": 2,

        "peebifyContent": true,
        "usageCheckIn": true,
        "checkForUpdates": true,
        "updateBehavior": "auto-install",
        "allowRollback": true,
        "discordPresence": true,
        "discordAccount": ""
    })
}

// ------------ Repairing Settings ------------
// Replaces anything missing or the wrong type with its default.

// Repairs the library section, keeping only known game ids once each and a boolean setup flag.
fn heal_library(merged: &mut Value) {
    if !merged["library"].is_object() {
        merged["library"] = json!({});
    }
    let mut seen = std::collections::HashSet::new();
    let known: Vec<String> = merged["library"]["visible"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| GAME_IDS.contains(id) && seen.insert(*id))
        .map(str::to_string)
        .collect();
    merged["library"]["visible"] = json!(known);
    if !merged["library"]["setupComplete"].is_boolean() {
        merged["library"]["setupComplete"] = json!(false);
    }
}

// Merges the source into the target, recursing into shared objects and overwriting everything else.
fn deep_merge(target: &mut Value, source: &Value) {
    let Some(source_map) = source.as_object() else {
        return;
    };
    let Some(target_map) = target.as_object_mut() else {
        return;
    };
    for (key, sv) in source_map {
        match target_map.get_mut(key) {
            Some(tv) if tv.is_object() && sv.is_object() => deep_merge(tv, sv),
            _ => {
                target_map.insert(key.clone(), sv.clone());
            }
        }
    }
}

// Moves a config that never changed the old record shortcut or audio tracks onto the new defaults, once.
fn move_old_overlay_defaults(behavior: &mut serde_json::Map<String, Value>) {
    if behavior.get("overlayDefaults").and_then(Value::as_u64).is_some_and(|seen| seen >= 2) {
        return;
    }
    if behavior.get("overlayRecHotkey").and_then(Value::as_str) == Some("Alt+R") {
        behavior.insert("overlayRecHotkey".to_string(), json!("Alt+C"));
    }
    if behavior.get("overlayAudioTracks").and_then(Value::as_str) == Some("desktop,mic") {
        behavior.insert("overlayAudioTracks".to_string(), json!("desktop"));
    }
    behavior.insert("overlayDefaults".to_string(), json!(2));
}

// Puts back every behavior setting that is missing or of the wrong type, then heals the grouped ones.
pub fn sanitize_behavior(merged: &mut Value) {
    let defaults = default_behavior();
    let defaults_map = defaults
        .as_object()
        .expect("behavior defaults are an object");

    if !merged["behavior"].is_object() {
        merged["behavior"] = defaults.clone();
        return;
    }
    let behavior = merged["behavior"].as_object_mut().expect("checked above");
    move_old_overlay_defaults(behavior);

    if let Some(Value::Bool(on)) = behavior.get("shaderBackground") {
        let mode = if *on { "idle" } else { "off" };
        behavior.insert("shaderBackground".to_string(), json!(mode));
    }

    for (key, default_value) in defaults_map {
        let value = behavior.get(key);
        let heal = match default_value {
            Value::Bool(_) => !matches!(value, Some(Value::Bool(_))),
            Value::String(_) => !matches!(
                value,
                Some(Value::String(s))
                    if (!s.is_empty() || EMPTY_OK.contains(&key.as_str()))
                        && s != "null"
                        && s != "undefined"
            ),
            Value::Number(_) => !matches!(value, Some(Value::Number(_))),
            _ => matches!(value, None | Some(Value::Null)),
        };
        if heal {
            behavior.insert(key.clone(), default_value.clone());
        }
    }

    heal_download_settings(behavior);
    heal_shader_settings(behavior);
    super::updater::heal_update_settings(behavior);

    if behavior
        .get("activeGameId")
        .and_then(Value::as_str)
        .is_some_and(|id| !game_profiles::is_known_game_id(id))
    {
        behavior.insert(
            "activeGameId".to_string(),
            json!(game_profiles::DEFAULT_GAME_ID),
        );
    }
}

const MAX_SPEED_LIMIT_MB: u64 = 10_000;
const MAX_RECORD_LIMIT_MB: u32 = 65_536;

// Clamps the speed limit and connection count and resets an unknown while-gaming mode to off.
fn heal_download_settings(behavior: &mut serde_json::Map<String, Value>) {
    let mut clamp = |key: &str, max: u64| {
        let value = behavior
            .get(key)
            .and_then(Value::as_str)
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map_or(0, |n| n.min(max));
        behavior.insert(key.to_string(), json!(value.to_string()));
    };
    clamp("downloadSpeedLimit", MAX_SPEED_LIMIT_MB);
    clamp("downloadConnections", peebify_transfer::runtime::MAX_CONNECTIONS as u64);
    if !matches!(
        behavior.get("downloadWhileGaming").and_then(Value::as_str),
        Some("off" | "slow" | "pause")
    ) {
        behavior.insert("downloadWhileGaming".to_string(), json!("off"));
    }
}

// Clamps the shader thread, memory and record limit settings and resets unknown shader modes.
fn heal_shader_settings(behavior: &mut serde_json::Map<String, Value>) {
    for key in ["shaderThreads", "shaderBackgroundThreads"] {
        let value = behavior
            .get(key)
            .and_then(Value::as_str)
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);
        behavior.insert(key.to_string(), json!(value.to_string()));
    }
    let most = crate::backend::shaders::warm::max_memory_gb(crate::backend::shaders::warm::ram_gb());
    let memory = behavior
        .get("shaderCompileMemory")
        .and_then(Value::as_str)
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map_or(0, |gb| {
            if gb == 0 {
                0
            } else {
                gb.clamp(crate::backend::shaders::warm::MIN_COMPILE_MEMORY_GB, most)
            }
        });
    behavior.insert("shaderCompileMemory".to_string(), json!(memory.to_string()));
    let valid = behavior
        .get("shaderBackground")
        .and_then(Value::as_str)
        .is_some_and(|mode| matches!(mode, "ask" | "idle" | "off"));
    if !valid {
        behavior.insert("shaderBackground".to_string(), json!("idle"));
    }
    let valid = behavior
        .get("shaderBeforeLaunch")
        .and_then(Value::as_str)
        .is_some_and(|mode| matches!(mode, "always" | "quick" | "never"));
    if !valid {
        behavior.insert("shaderBeforeLaunch".to_string(), json!("always"));
    }
    let limit = behavior
        .get("shaderRecordLimit")
        .and_then(Value::as_str)
        .and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|mb| *mb <= MAX_RECORD_LIMIT_MB)
        .unwrap_or(crate::backend::shaders::status::DEFAULT_RECORD_LIMIT_MB);
    behavior.insert("shaderRecordLimit".to_string(), json!(limit.to_string()));
}

// Reads the download settings into the transfer core's settings, treating unreadable numbers as zero.
pub fn transfer_settings(behavior: &Value) -> peebify_transfer::Settings {
    let number = |key: &str| {
        behavior
            .get(key)
            .and_then(Value::as_str)
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    peebify_transfer::Settings {
        speed_limit: number("downloadSpeedLimit").saturating_mul(1_000_000),
        connections: number("downloadConnections") as usize,
        while_gaming: peebify_transfer::WhileGaming::parse(
            behavior
                .get("downloadWhileGaming")
                .and_then(Value::as_str)
                .unwrap_or("off"),
        ),
    }
}

// Makes sure every known game has an entry and a playtime record.
fn heal_games(merged: &mut Value) {
    if !merged["games"].is_object() {
        merged["games"] = json!({});
    }
    for id in GAME_IDS {
        if !merged["games"][id].is_object() {
            merged["games"][id] = json!({ "gamePath": "" });
        }
        if !merged["games"][id]["playtime"].is_object() {
            merged["games"][id]["playtime"] = default_playtime_slice();
        }
    }
}

// Repairs each game's graphics API, resource quality and mods switch, removing any its profile lacks.
fn heal_game_settings(merged: &mut Value) {
    type Rule = (&'static str, fn(&Value) -> Option<Value>, fn(&Value, &Value) -> bool);
    const RULES: [Rule; 3] = [
        (
            "graphicsApi",
            |profile| graphics_api_default(profile).map(|api| json!(api)),
            |_, saved| matches!(saved.as_str(), Some("dx11" | "dx12")),
        ),
        (
            "resourceQuality",
            |profile| game_profiles::resource_quality_default(profile).map(|quality| json!(quality)),
            |profile, saved| saved.as_str().is_some_and(|q| profile["resourceQualityArgs"].get(q).is_some()),
        ),
        (
            "modsEnabled",
            |profile| game_profiles::mod_config(profile).map(|_| json!(false)),
            |_, saved| saved.is_boolean(),
        ),
    ];
    for id in GAME_IDS {
        let Some(game) = merged["games"].get_mut(id).and_then(Value::as_object_mut) else {
            continue;
        };
        let profile = game_profiles::profile(id);
        for (key, default, valid) in RULES {
            match default(profile) {
                None => {
                    game.remove(key);
                }
                Some(default) if !game.get(key).is_some_and(|saved| valid(profile, saved)) => {
                    game.insert(key.to_string(), default);
                }
                Some(_) => {}
            }
        }
    }
}

// Repairs a wallpaper or game icon section, replacing it whole when it is not an object.
fn heal_media(merged: &mut Value, section: &str) {
    if !merged[section].is_object() {
        merged[section] = per_game_media();
        return;
    }
    for id in GAME_IDS {
        heal_media_slice(&mut merged[section], id);
    }
}

// Repairs one game's media slice so it has a type and a path field.
fn heal_media_slice(section: &mut Value, id: &str) {
    if !section[id].is_object() {
        section[id] = default_media_slice();
        return;
    }
    let slice = section[id].as_object_mut().expect("checked above");
    let type_ok = matches!(slice.get("type"), Some(Value::String(s)) if !s.is_empty());
    if !type_ok {
        slice.insert("type".to_string(), json!("default"));
    }
    if !slice.contains_key("path") {
        slice.insert("path".to_string(), Value::Null);
    }
}

// ------------ Media, Logs and Links ------------
// Custom wallpapers and game icons picked from disk, trusting only files actually picked in the dialog; opening the
// logs folder and external links; and wiping launcher data.

const WALLPAPER_EXTENSIONS: [&str; 9] =
    ["mp4", "webm", "mov", "m4v", "png", "jpg", "jpeg", "webp", "gif"];
const ICON_EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "webp", "gif"];

// Returns the file extensions allowed for wallpapers or for game icons.
fn media_extensions(section: &str) -> &'static [&'static str] {
    match section {
        "wallpaper" => &WALLPAPER_EXTENSIONS,
        _ => &ICON_EXTENSIONS,
    }
}

// Returns the word used for wallpapers or game icons in error messages.
fn media_label(section: &str) -> &'static str {
    match section {
        "wallpaper" => "wallpaper",
        _ => "game icon",
    }
}

static PICKED_MEDIA: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());

// Adds a path to the list of files picked in the dialog, once.
fn record_picked_media(path: PathBuf) {
    let mut picked = PICKED_MEDIA.lock();
    if !picked.contains(&path) {
        picked.push(path);
    }
}

// Tells whether the path was picked in the file dialog during this run.
fn was_picked(path: &Path) -> bool {
    PICKED_MEDIA.lock().iter().any(|p| p == path)
}

// Remembers a file the dialog returned when it is an absolute path of an allowed type.
fn remember_picked_media(section: &str, picked: &str) {
    let path = PathBuf::from(picked);
    if custom_media_path_ok(section, &path) {
        record_picked_media(path);
    }
}

// Tells whether a path is absolute and has an extension allowed for the section.
fn custom_media_path_ok(section: &str, path: &Path) -> bool {
    path.is_absolute()
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                media_extensions(section)
                    .iter()
                    .any(|allowed| ext.eq_ignore_ascii_case(allowed))
            })
}

// Parses a saved media slice into its clean stored form and the custom file it points to, if any.
fn parse_media_slice(section: &str, slice: &Value) -> Result<(Value, Option<PathBuf>), String> {
    let label = media_label(section);
    match slice.get("type").and_then(Value::as_str) {
        Some("default") => Ok((json!({ "type": "default", "path": null }), None)),
        Some("custom") => {
            let raw = slice.get("path").and_then(Value::as_str).unwrap_or_default();
            let path = PathBuf::from(raw);
            if !custom_media_path_ok(section, &path) {
                return Err(format!("That file can't be used as a {label}."));
            }
            Ok((json!({ "type": "custom", "path": raw }), Some(path)))
        }
        _ => Err(format!("The {label} setting was not understood.")),
    }
}

// Returns the file dialog filters offered for wallpapers or for game icons.
fn media_dialog_filters(section: &str) -> &'static [(&'static str, &'static [&'static str])] {
    match section {
        "wallpaper" => &[
            ("Images and videos", &WALLPAPER_EXTENSIONS),
            ("Images", &["png", "jpg", "jpeg", "webp", "gif"]),
            ("Videos", &["mp4", "webm", "mov", "m4v"]),
        ],
        _ => &[
            ("All icons", &ICON_EXTENSIONS),
            ("Images", &["png", "jpg", "jpeg"]),
            ("Animated", &["gif", "webp"]),
        ],
    }
}

// Opens the file dialog for a custom wallpaper or icon and remembers the file picked.
pub(in crate::backend) async fn select_media_file(_app: &App, section: &str) -> Result<Value, String> {
    let title = if section == "wallpaper" { "Select Custom Wallpaper" } else { "Select Custom Game Icon" };
    let picked = pick_file(
        Pick {
            title: title.into(),
            filters: media_dialog_filters(section),
            ..Pick::default()
        },
    )
    .await?;
    let Some(path) = picked else {
        return Ok(cancelled_pick());
    };
    remember_picked_media(section, &path);
    Ok(ok_with(json!({ "path": path })))
}

// Saves one game's wallpaper or icon choice, refusing custom files not picked in the dialog.
pub(in crate::backend) async fn save_media_slice(app: &App, args: &[Value], section: &str) -> Result<Value, String> {
    let label = media_label(section);
    let payload = args.first().cloned().unwrap_or(Value::Null);
    if !payload.is_object() {
        return Ok(err_response(format!("The {label} setting was not understood.")));
    }

    let game_id = match payload.get("gameId") {
        None | Some(Value::Null) => active_game_id(app),
        Some(Value::String(id)) if id.is_empty() => active_game_id(app),
        Some(Value::String(id)) if game_profiles::is_known_game_id(id) => id.clone(),
        Some(other) => {
            log::warn!(
                "[config] Rejected a {section} save for an unknown game: {}",
                setting_log_value(&other.to_string())
            );
            return Ok(err_response("That is not a known game."));
        }
    };

    let slice_config = match payload.get("config") {
        Some(c) if !c.is_null() => c,
        _ => &payload,
    };
    let (slice_config, file) = match parse_media_slice(section, slice_config) {
        Ok(parsed) => parsed,
        Err(reason) => {
            log::warn!("[config] Rejected a {section} save for {game_id}: {reason}");
            return Ok(err_response(reason));
        }
    };
    if let Some(file) = &file {
        let stored = backend(app).config.get(&format!("{section}.{game_id}.path"));
        if stored.as_str() != file.to_str() && !was_picked(file) {
            log::warn!(
                "[config] Rejected a {section} save for {game_id}: {} was not picked",
                setting_log_value(&file.display().to_string())
            );
            return Ok(err_response(format!("Choose the {label} with the file picker.")));
        }
    }

    let mut slices = match backend(app).config.get(section) {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    slices.retain(|id, _| game_profiles::is_known_game_id(id));
    slices.insert(game_id, slice_config);
    set_config_value(app, section, Value::Object(slices));

    Ok(ok_response())
}

// ------------ Logs, Folders and Links ------------
// Opening the logs folder and external links, and wiping launcher data.

// Finds the newest launch log in the logs folder, or None when there is none.
fn newest_launch_log(dir: &Path) -> Option<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|name| name.starts_with("launch-") && name.ends_with(".log"))
        .max()
        .map(|name| dir.join(name))
}

// Opens Explorer with the file selected and tells whether Explorer started.
fn reveal_in_explorer(file: &Path) -> bool {
    use std::os::windows::process::CommandExt;
    std::process::Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", file.to_string_lossy()))
        .spawn()
        .is_ok()
}

// Flushes the log and opens the logs folder with the newest launch log selected.
pub(in crate::backend) async fn open_logs_folder(app: &App) -> Result<Value, String> {
    super::logger::flush();
    let logs_dir = backend(app).logs_dir.clone();
    let _ = std::fs::create_dir_all(&logs_dir);
    let logs_str = logs_dir.to_string_lossy().to_string();

    if newest_launch_log(&logs_dir).is_some_and(|current| reveal_in_explorer(&current)) {
        return Ok(ok_with(json!({ "path": logs_str })));
    }

    match open_folder(&logs_dir) {
        Ok(()) => Ok(ok_with(json!({ "path": logs_str }))),
        Err(e) => {
            log::error!("[config] Failed to open logs folder: {e}");
            Ok(err_response(e))
        }
    }
}

// ------------ Diagnostics ------------
// One zip in the Downloads folder with the newest launch log, the crash log, the shader queue and each game's shader
// logs, state and accepted anti-cheats, plus a short about.txt. The user folder is hidden in every file.

const DIAGNOSTIC_SHADER_FILES: [&str; 5] =
    ["state.json", "warm.log", "recorder.log", "recorder-helper.log", "recorder-markers.json"];
const DIAGNOSTICS_EDITION: &str = "Lite";

// Lists the files a diagnostics zip holds, as the name inside the zip and the file on disk, skipping missing ones.
fn diagnostics_files(logs_dir: &Path, shaders_dir: &Path) -> Vec<(String, PathBuf)> {
    let mut files = Vec::new();
    if let Some(log) = newest_launch_log(logs_dir) {
        let name = log.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default();
        files.push((format!("logs/{name}"), log));
    }
    files.push(("logs/crashes.log".to_string(), logs_dir.join("crashes.log")));
    files.push(("shaders/queue.json".to_string(), shaders_dir.join("queue.json")));
    let mut games: Vec<(String, PathBuf)> = std::fs::read_dir(shaders_dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .map(|entry| (entry.file_name().to_string_lossy().to_string(), entry.path()))
                .collect()
        })
        .unwrap_or_default();
    games.sort();
    for (game, dir) in games {
        files.extend(DIAGNOSTIC_SHADER_FILES.iter().map(|file| (format!("shaders/{game}/{file}"), dir.join(file))));
    }
    files.retain(|(_, path)| path.is_file());
    files
}

// Returns the about.txt lines: version, edition, Windows build, and the graphics card with its driver.
fn diagnostics_about(gpu: Option<(&str, &str)>) -> String {
    let card = gpu.map_or_else(|| "unknown".to_string(), |(name, driver)| format!("{name} (driver {driver})"));
    format!(
        "Peebify {} ({})\nEdition: {DIAGNOSTICS_EDITION}\nWindows build: {}\nGraphics card: {card}\n",
        host::VERSION,
        crate::backend::BUILD_TYPE,
        super::logger::windows_build()
    )
}

// Returns the first free zip path in the folder for the date, adding -2, -3 and so on when taken.
fn diagnostics_path(dir: &Path, date: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let first = dir.join(format!("peebify-diagnostics-{date}.zip"));
    if !taken(&first) {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("peebify-diagnostics-{date}-{n}.zip")))
        .find(|path| !taken(path))
        .unwrap_or(first)
}

// Packs named files into a zip, each deflated, and returns its bytes.
fn zip_files(files: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String> {
    use std::io::Write;
    let (time, date) = dos_time(chrono::Local::now().naive_local());
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, bytes) in files {
        let mut crc = flate2::Crc::new();
        crc.update(bytes);
        let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(bytes).map_err(|e| e.to_string())?;
        let packed = encoder.finish().map_err(|e| e.to_string())?;
        let fits = |n: usize| u32::try_from(n).map_err(|_| format!("{name} is too large for a zip"));
        let (offset, size, full) = (fits(out.len())?, fits(packed.len())?, fits(bytes.len())?);
        let name_len = u16::try_from(name.len()).map_err(|_| format!("{name} is too long for a zip"))?;
        let mut shared = Vec::new();
        for half in [20u16, 0x0800, 8, time, date] {
            shared.extend_from_slice(&half.to_le_bytes());
        }
        for word in [crc.sum(), size, full] {
            shared.extend_from_slice(&word.to_le_bytes());
        }
        shared.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&shared);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&packed);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&shared);
        central.extend_from_slice(&[0; 12]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let count = u16::try_from(files.len()).map_err(|_| "too many files for a zip".to_string())?;
    let (central_at, central_len) = (u32::try_from(out.len()), u32::try_from(central.len()));
    let (Ok(central_at), Ok(central_len)) = (central_at, central_len) else {
        return Err("the diagnostics are too large for a zip".to_string());
    };
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&central_len.to_le_bytes());
    out.extend_from_slice(&central_at.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    Ok(out)
}

// Returns a local time as the zip format's two-second time and its date.
fn dos_time(at: chrono::NaiveDateTime) -> (u16, u16) {
    use chrono::{Datelike, Timelike};
    let time = (at.hour() << 11) | (at.minute() << 5) | (at.second() / 2);
    let date = ((at.year().clamp(1980, 2107) - 1980) as u32) << 9 | (at.month() << 5) | at.day();
    (time as u16, date as u16)
}

// Reads the listed files with the user folder hidden and adds about.txt, skipping files that can't be read.
fn diagnostics_contents(files: Vec<(String, PathBuf)>, about: String) -> Vec<(String, Vec<u8>)> {
    let mut contents: Vec<(String, Vec<u8>)> = files
        .into_iter()
        .filter_map(|(name, path)| {
            let bytes = std::fs::read(path).ok()?;
            Some((name, super::logger::mask_profile(&String::from_utf8_lossy(&bytes)).into_bytes()))
        })
        .collect();
    contents.push(("about.txt".to_string(), super::logger::mask_profile(&about).into_bytes()));
    contents
}

// Writes the diagnostics zip into the Downloads folder and shows it selected in Explorer.
pub(in crate::backend) async fn save_diagnostics(app: &App) -> Result<Value, String> {
    super::logger::flush();
    let state = backend(app);
    let (logs_dir, shaders_dir) = (state.logs_dir.clone(), state.user_data.join("shaders"));
    let gpu = state.shaders.gpu();
    let about = diagnostics_about(gpu.as_ref().map(|gpu| (gpu.name.as_str(), gpu.driver_version.as_str())));
    let Some(folder) = host::downloads_dir().or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from)) else {
        return Ok(err_response("Windows did not say where the Downloads folder is."));
    };
    let written = host::spawn_blocking(move || {
        let zip = zip_files(&diagnostics_contents(diagnostics_files(&logs_dir, &shaders_dir), about))?;
        let date = chrono::Local::now().format("%Y-%m-%d").to_string();
        let path = diagnostics_path(&folder, &date, Path::exists);
        std::fs::write(&path, zip).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok::<PathBuf, String>(path)
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|written| written);
    match written {
        Ok(path) => {
            log::info!("[config] Saved diagnostics to {}", path.display());
            reveal_in_explorer(&path);
            Ok(ok_with(json!({ "path": path.to_string_lossy() })))
        }
        Err(e) => {
            log::error!("[config] Could not save diagnostics: {e}");
            Ok(err_response(e))
        }
    }
}

const WIPE_BUSY_MSG: &str =
    "Finish or cancel the running download or uninstall before clearing launcher data.";

// Clears all launcher data and restarts, refusing while a job is running or a game is open.
pub(in crate::backend) async fn wipe_launcher_data(app: &App) -> Result<Value, String> {
    let uninstalling = game_profiles::GAME_IDS
        .iter()
        .any(|id| file_ops::is_uninstalling(id));
    if backend(app).engine.queue.is_busy()
        || uninstalling
        || crate::backend::mods::gamebanana::any_in_flight()
    {
        return Ok(err_response(WIPE_BUSY_MSG));
    }
    if let Some((game_id, _)) = backend(app).game.running_game() {
        return Ok(err_response(format!(
            "Close {} before clearing launcher data.",
            game_profiles::display_name(game_profiles::profile(&game_id))
        )));
    }

    let partials: Vec<(&'static str, std::path::PathBuf)> = {
        let config = &backend(app).config;
        game_profiles::GAME_IDS
            .iter()
            .filter(|id| {
                config
                    .get(&format!("games.{id}.gamePath"))
                    .as_str()
                    .is_none_or(str::is_empty)
            })
            .filter_map(|id| {
                config
                    .get(&format!("games.{id}.pendingInstall.path"))
                    .as_str()
                    .filter(|p| !p.is_empty())
                    .map(|p| (*id, std::path::PathBuf::from(p)))
            })
            .collect()
    };
    let (mut files, mut bytes) = (0, 0);
    for (id, path) in &partials {
        let (f, b) = crate::backend::downloads::commands::discard_partial_install(path, id).await;
        (files, bytes) = (files + f, bytes + b);
    }
    if files > 0 {
        log::info!(
            "[config] Discarded {files} unfinished download file(s), {:.2} GB, before the data wipe",
            bytes as f64 / 1e9
        );
    }

    match platform::manage_windows_startup(false).await {
        Ok(note) => {
            log::info!("[config] Cleaned up startup methods during data wipe");
            if let Some(note) = note {
                log::warn!("[config] {note}");
            }
        }
        Err(e) => log::warn!("[config] Could not clean up startup methods during wipe: {e}"),
    }

    if let Err(e) = backend(app).config.wipe() {
        log::error!("[config] Failed to wipe launcher data: {e}");
        return Ok(err_response(e));
    }
    super::tray::wipe();
    crate::backend::downloads::queue::wipe_saved();

    super::process::release_bound_helpers();
    super::logger::end_session("restart after the data wipe");
    super::window::restart();
    Ok(ok_response())
}

// Opens an external link in the default browser, refusing an empty one.
pub(in crate::backend) async fn open_external_url(args: &[Value]) -> Result<Value, String> {
    let url = args.first().and_then(|v| v.as_str()).unwrap_or("");
    if url.trim().is_empty() {
        return Ok(err_response("Invalid URL provided."));
    }
    Ok(wrap_result(&format!("Failed to open external URL: {url}"), open_url(url)))
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    // ------------ Settings Commands Tests ------------

    #[test]
    fn the_keys_the_interface_actually_writes_are_allowed() {
        for (key, value) in [
            ("behavior.modsEnabled", json!(true)),
            ("library.setupComplete", json!(true)),
            ("library.visible", json!(["wuwa", "zzz"])),
            ("games.wuwa.launchArgs", json!("-dx11")),
            ("games.wuwa.launchViaSteam", json!(false)),
            ("games.zzz.graphicsApi", json!("dx12")),
            ("games.genshin.voicePackLanguage", json!("ja-jp")),
            ("games.hsr.contentTags", json!(["en-us"])),
            ("games.pgr.autoUpdate", json!(true)),
            ("games.pgr.autoUpdateOnStartup", json!(false)),
            ("games.pgr.autoUpdateSchedule", json!("daily")),
        ] {
            assert!(
                renderer_may_write(key, &value).is_ok(),
                "the interface writes {key} but the allowlist rejects it"
            );
        }
    }

    #[test]
    fn state_the_backend_owns_is_refused() {
        for (key, value) in [
            ("games.wuwa.gamePath", json!(r"C:\Windows\System32")),
            ("behavior.modsPath", json!(r"C:\Users\me")),
            ("account.token", json!("stolen")),
            ("account", json!({ "token": "stolen" })),
            ("deviceId", json!("spoofed")),
            ("games.wuwa.pendingInstall", json!({})),
        ] {
            assert!(
                renderer_may_write(key, &value).is_err(),
                "{key} must not be renderer-writable"
            );
        }
    }

    #[test]
    fn a_whole_subtree_cannot_be_written_in_one_go() {
        assert!(
            renderer_may_write("games", &json!({ "wuwa": { "gamePath": r"C:\Windows" } })).is_err()
        );
        assert!(renderer_may_write("behavior", &json!({ "modsEnabled": true })).is_err());
        assert!(renderer_may_write("library", &json!({ "visible": [] })).is_err());
    }

    #[test]
    fn content_tags_accept_null_to_mean_every_pack() {
        assert!(renderer_may_write("games.nte.contentTags", &Value::Null).is_ok());
        assert_eq!(parse_content_tags(&Value::Null), None);
        assert!(renderer_may_write("games.nte.launchArgs", &Value::Null).is_err());
        assert!(renderer_may_write("games.nte.contentTags", &json!([1])).is_err());
    }

    #[test]
    fn set_setting_accepts_every_key_the_interface_writes() {
        for key in [
            "startOnBoot",
            "startOnBootAction",
            "launchAction",
            "closeAction",
            "animatedWallpaper",
            "timeFormat",
            "uiScale",
            "showNsfwMods",
            "overlayEnabled",
            "overlayAudioTracks",
            "overlayAudioDiscord",
            "modsEnabled",
            "modsPerPage",
            "downloadSpeedLimit",
            "downloadConnections",
            "downloadWhileGaming",
            "shaderPrecompile",
            "shaderBeforeLaunch",
            "shaderBackground",
            "shaderShareDownload",
            "shaderShareUpload",
            "shaderThreads",
            "shaderBackgroundThreads",
            "shaderCompileMemory",
            "shaderRecordLimit",
            "shaderRayTracing",
        ] {
            assert!(setting_may_write(key).is_ok(), "the interface writes {key}");
        }
    }

    #[test]
    fn set_setting_refuses_state_with_its_own_channel() {
        for key in [
            "modsPath",
            "overlayCaptureFolder",
            "activeGameId",
            "overlayHotkey",
            "overlayShotHotkey",
            "overlayRecHotkey",
            "overlayReplayHotkey",
            "",
            "account.token",
            "games.wuwa.gamePath",
        ] {
            assert!(setting_may_write(key).is_err(), "{key} must not be set-setting writable");
        }
    }

    #[test]
    fn a_behavior_merge_keeps_the_other_keys_and_reports_its_side_effects() {
        let delta = |v: Value| v.as_object().cloned().unwrap();
        let mut behavior = json!({
            "hideSocials": true,
            "rememberWindowState": false
        });
        let turned_on = merge_behavior(&mut behavior, &delta(json!({ "rememberWindowState": true })));
        assert!(turned_on);
        assert_eq!(behavior["hideSocials"], json!(true));
        assert_eq!(behavior["rememberWindowState"], json!(true));
        assert_eq!(behavior["closeAction"], json!("close"));

        let turned_on = merge_behavior(&mut behavior, &delta(json!({ "hideSocials": false })));
        assert!(!turned_on);
        assert_eq!(behavior["rememberWindowState"], json!(true));
        assert_eq!(behavior["hideSocials"], json!(false));
    }

    #[test]
    fn single_key_reads_never_reach_the_account() {
        assert!(!config_key_readable("account"));
        assert!(!config_key_readable("account.token"));
        assert!(config_key_readable("behavior.modsEnabled"));
        assert!(config_key_readable("games.wuwa"));
        assert!(config_key_readable("accountless"));
    }

    #[test]
    fn unknown_games_and_wrong_types_are_refused() {
        assert!(renderer_may_write("games.notagame.launchArgs", &json!("x")).is_err());
        assert!(renderer_may_write("games.wuwa.launchArgs", &json!(42)).is_err());
        assert!(renderer_may_write("games.wuwa.launchViaSteam", &json!("true")).is_err());
        assert!(renderer_may_write("library.visible", &json!([1, 2])).is_err());
        assert!(renderer_may_write("games.wuwa", &json!({})).is_err());
    }

    // ------------ Config Defaults Tests ------------

    #[test]
    fn download_settings_are_clamped_and_reach_the_transfer_core() {
        let mut merged = json!({ "behavior": {
            "downloadSpeedLimit": "999999",
            "downloadConnections": "lots",
            "downloadWhileGaming": "sometimes",
        }});
        sanitize_behavior(&mut merged);
        let behavior = &merged["behavior"];
        assert_eq!(behavior["downloadSpeedLimit"], json!("10000"));
        assert_eq!(behavior["downloadConnections"], json!("0"));
        assert_eq!(behavior["downloadWhileGaming"], json!("off"));

        let mut merged = json!({ "behavior": { "shaderThreads": "64" }});
        sanitize_behavior(&mut merged);
        assert_eq!(merged["behavior"]["shaderThreads"], json!("64"), "kept for a PC with more threads");
        let mut merged = json!({ "behavior": { "shaderThreads": "many", "shaderBackgroundThreads": " 500 " }});
        sanitize_behavior(&mut merged);
        assert_eq!(merged["behavior"]["shaderThreads"], json!("0"));
        assert_eq!(merged["behavior"]["shaderBackgroundThreads"], json!("500"));
        let most = crate::backend::shaders::warm::max_memory_gb(crate::backend::shaders::warm::ram_gb());
        for (saved, healed) in [("1", "2".to_string()), ("500", most.to_string()), ("abc", "0".into()), ("0", "0".into())] {
            let mut merged = json!({ "behavior": { "shaderCompileMemory": saved }});
            sanitize_behavior(&mut merged);
            assert_eq!(merged["behavior"]["shaderCompileMemory"], json!(healed), "{saved}");
        }

        for (saved, healed) in [
            (json!(true), "idle"),
            (json!(false), "off"),
            (json!("ask"), "ask"),
            (json!("sometimes"), "idle"),
        ] {
            let mut merged = json!({ "behavior": { "shaderBackground": saved }});
            sanitize_behavior(&mut merged);
            assert_eq!(merged["behavior"]["shaderBackground"], json!(healed));
        }
        for (saved, healed) in [
            (json!("always"), "always"),
            (json!("quick"), "quick"),
            (json!("never"), "never"),
            (json!("sometimes"), "always"),
            (json!(false), "always"),
        ] {
            let mut merged = json!({ "behavior": { "shaderBeforeLaunch": saved }});
            sanitize_behavior(&mut merged);
            assert_eq!(merged["behavior"]["shaderBeforeLaunch"], json!(healed));
        }
        for (saved, healed) in [("2048", "2048"), ("0", "0"), ("lots", "1024"), ("99999999", "1024")] {
            let mut merged = json!({ "behavior": { "shaderRecordLimit": saved }});
            sanitize_behavior(&mut merged);
            assert_eq!(merged["behavior"]["shaderRecordLimit"], json!(healed));
        }

        let settings = transfer_settings(&json!({
            "downloadSpeedLimit": "12",
            "downloadConnections": "8",
            "downloadWhileGaming": "pause",
        }));
        assert_eq!(settings.speed_limit, 12_000_000);
        assert_eq!(settings.connections, 8);
        assert_eq!(settings.while_gaming, peebify_transfer::WhileGaming::Pause);
        assert_eq!(transfer_settings(&default_behavior()), peebify_transfer::Settings::default());
    }

    #[test]
    fn an_empty_track_list_is_kept() {
        let mut merged = json!({ "behavior": {
            "overlayAudioTracks": "",
            "closeAction": ""
        } });
        sanitize_behavior(&mut merged);
        assert_eq!(merged["behavior"]["overlayAudioTracks"], json!(""));
        assert_eq!(merged["behavior"]["closeAction"], json!("close"));
    }

    #[test]
    fn a_missing_or_null_track_list_still_heals() {
        let mut merged = json!({ "behavior": { "overlayAudioTracks": "null" } });
        sanitize_behavior(&mut merged);
        assert_eq!(merged["behavior"]["overlayAudioTracks"], json!("desktop"));
    }

    #[test]
    fn the_old_record_shortcut_and_tracks_move_to_the_new_defaults_once() {
        let mut old = json!({ "behavior": { "overlayRecHotkey": "Alt+R", "overlayAudioTracks": "desktop,mic" } });
        sanitize_behavior(&mut old);
        assert_eq!(old["behavior"]["overlayRecHotkey"], json!("Alt+C"));
        assert_eq!(old["behavior"]["overlayAudioTracks"], json!("desktop"));
        assert_eq!(old["behavior"]["overlayDefaults"], json!(2));

        let mut chosen = json!({ "behavior": { "overlayRecHotkey": "Alt+F9", "overlayAudioTracks": "game,mic" } });
        sanitize_behavior(&mut chosen);
        assert_eq!(chosen["behavior"]["overlayRecHotkey"], json!("Alt+F9"));
        assert_eq!(chosen["behavior"]["overlayAudioTracks"], json!("game,mic"));

        old["behavior"]["overlayRecHotkey"] = json!("Alt+R");
        sanitize_behavior(&mut old);
        assert_eq!(old["behavior"]["overlayRecHotkey"], json!("Alt+R"), "a later choice of Alt+R is kept");
    }

    #[test]
    fn missing_behavior_defaults_are_filled() {
        let mut merged = json!({
            "behavior": {
                "closeAction": "tray",
                "showNsfwMods": "yes"
            }
        });
        sanitize_behavior(&mut merged);
        let behavior = merged["behavior"].as_object().unwrap();
        assert_eq!(behavior["closeAction"], json!("tray"));
        assert_eq!(behavior["showNsfwMods"], json!(false));
        assert_eq!(behavior["rememberWindowState"], json!(true));

        let mut fresh = json!({});
        sanitize_behavior(&mut fresh);
        assert_eq!(fresh["behavior"]["closeAction"], json!("close"));
    }

    #[test]
    fn graphics_api_choice_follows_the_profiles() {
        let mut merged = json!({
            "games": {
                "wuwa": {},
                "zzz": { "graphicsApi": "dx12" },
                "pgr": { "graphicsApi": "vulkan" },
                "hsr": { "graphicsApi": "dx12" }
            }
        });
        heal_game_settings(&mut merged);
        assert_eq!(merged["games"]["wuwa"]["graphicsApi"], json!("dx12"));
        assert_eq!(merged["games"]["zzz"]["graphicsApi"], json!("dx12"));
        assert_eq!(merged["games"]["pgr"]["graphicsApi"], json!("dx11"));
        assert!(merged["games"]["hsr"].get("graphicsApi").is_none());
    }

    #[test]
    fn resource_quality_choice_follows_the_profiles() {
        let mut merged = json!({
            "games": {
                "wuwa": { "resourceQuality": "8k" },
                "zzz": { "resourceQuality": "uhd" }
            }
        });
        heal_game_settings(&mut merged);
        assert_eq!(merged["games"]["wuwa"]["resourceQuality"], json!("hd"));
        assert!(merged["games"]["zzz"].get("resourceQuality").is_none());

        merged["games"]["wuwa"]["resourceQuality"] = json!("uhd");
        heal_game_settings(&mut merged);
        assert_eq!(merged["games"]["wuwa"]["resourceQuality"], json!("uhd"));
    }

    // ------------ Media, Logs and Links Tests ------------

    #[test]
    fn a_default_slice_is_stored_without_a_path_or_extra_fields() {
        let (slice, file) = parse_media_slice(
            "wallpaper",
            &json!({ "type": "default", "path": r"C:\x.png", "junk": [1, 2, 3] }),
        )
        .unwrap();
        assert_eq!(slice, json!({ "type": "default", "path": null }));
        assert_eq!(file, None);
    }

    #[test]
    fn a_custom_slice_keeps_only_its_type_and_path() {
        let (slice, file) = parse_media_slice(
            "wallpaper",
            &json!({ "type": "custom", "path": r"D:\Walls\Night.MP4", "extra": { "big": "x" } }),
        )
        .unwrap();
        assert_eq!(slice, json!({ "type": "custom", "path": r"D:\Walls\Night.MP4" }));
        assert_eq!(file, Some(PathBuf::from(r"D:\Walls\Night.MP4")));
        assert!(
            parse_media_slice("gameIcons", &json!({ "type": "custom", "path": r"C:\i\icon.WebP" }))
                .is_ok()
        );
    }

    #[test]
    fn custom_paths_must_be_absolute_and_a_type_their_picker_offers() {
        for (section, path) in [
            ("wallpaper", json!("")),
            ("wallpaper", json!("wall.png")),
            ("wallpaper", json!(r"C:\Users\me\.ssh\id_rsa")),
            ("wallpaper", json!(r"C:\Users\me\notes.txt")),
            ("gameIcons", json!(r"C:\clips\intro.mp4")),
            ("gameIcons", json!(7)),
            ("gameIcons", Value::Null),
        ] {
            let slice = json!({ "type": "custom", "path": path });
            assert!(parse_media_slice(section, &slice).is_err(), "{section} {slice}");
        }
        assert!(parse_media_slice("wallpaper", &json!({ "type": "custom" })).is_err());
    }

    #[test]
    fn unknown_slice_shapes_are_refused() {
        for slice in [
            json!({}),
            json!({ "type": "remote", "path": null }),
            json!({ "type": 1 }),
            json!("custom"),
            Value::Null,
        ] {
            assert!(parse_media_slice("gameIcons", &slice).is_err(), "{slice}");
        }
    }

    #[test]
    fn only_files_from_the_picker_are_remembered() {
        let picked = PathBuf::from(r"C:\peebify-media-test\picked.png");
        let other = PathBuf::from(r"C:\peebify-media-test\other.png");
        record_picked_media(picked.clone());
        record_picked_media(picked.clone());
        assert!(was_picked(&picked));
        assert!(!was_picked(&other));
        assert_eq!(PICKED_MEDIA.lock().iter().filter(|p| **p == picked).count(), 1);
    }
}

#[cfg(test)]
mod config_tests {
    use super::{graphics_api_default, *};

    // ------------ Config Tests ------------
    // Covers loading, recovery from damaged or held files, saving and backups, the data wipe, game paths kept through a
    // missing drive or an unfinished move, and the window's game table.

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "peebify-config-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_device_id_only_config_still_shows_the_picker() {
        let dir = scratch("device-only");
        std::fs::write(dir.join(CONFIG_FILE), r#"{"deviceId":"abcd1234"}"#).unwrap();
        let cfg = LauncherConfig::load(&dir);
        assert_eq!(cfg.get("library.setupComplete"), json!(false));
        assert_eq!(cfg.get("library.visible"), json!([]));
        assert_eq!(cfg.get("deviceId"), json!("abcd1234"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_corrupt_config_is_restored_from_the_last_good_copy() {
        let dir = scratch("restore");
        let good = r#"{"deviceId":"abcd1234","library":{"visible":["wuwa"],"setupComplete":true}}"#;
        std::fs::write(dir.join(CONFIG_FILE), good).unwrap();
        LauncherConfig::load(&dir).wait_for_backup();
        assert!(dir.join(format!("{CONFIG_FILE}.bak")).exists());

        std::fs::write(dir.join(CONFIG_FILE), vec![0u8; 64]).unwrap();
        let cfg = LauncherConfig::load(&dir);
        assert_eq!(cfg.get("deviceId"), json!("abcd1234"));
        assert_eq!(cfg.get("library.visible"), json!(["wuwa"]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn corrupt_copies(dir: &Path) -> Vec<PathBuf> {
        let prefix = format!("{CONFIG_FILE}.corrupt-");
        std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
            .map(|e| e.path())
            .collect()
    }

    fn on_disk(dir: &Path, name: &str) -> Value {
        serde_json::from_slice(&std::fs::read(dir.join(name)).unwrap()).unwrap()
    }

    const GOOD: &str =
        r#"{"deviceId":"abcd1234","library":{"visible":["wuwa"],"setupComplete":true}}"#;

    #[test]
    fn a_config_that_is_not_utf8_is_set_aside_restored_and_saved_again() {
        let dir = scratch("not-utf8");
        std::fs::write(dir.join(CONFIG_FILE), GOOD).unwrap();
        LauncherConfig::load(&dir).wait_for_backup();

        let damaged = b"{\"deviceId\":\"caf\xE9\"}";
        std::fs::write(dir.join(CONFIG_FILE), damaged).unwrap();
        let cfg = LauncherConfig::load(&dir);
        assert_eq!(cfg.get("library.visible"), json!(["wuwa"]));
        assert!(!cfg.read_failed.load(Ordering::SeqCst));
        assert_eq!(on_disk(&dir, CONFIG_FILE)["deviceId"], json!("abcd1234"));
        let kept = corrupt_copies(&dir);
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read(&kept[0]).unwrap(), damaged);
        assert_eq!(cfg.startup_notice().unwrap()["type"], json!("info"));

        drop(cfg);
        assert!(LauncherConfig::load(&dir).startup_notice().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_config_saved_with_a_byte_order_mark_still_loads_and_is_saved_without_it() {
        let dir = scratch("bom");
        std::fs::write(dir.join(CONFIG_FILE), b"\xEF\xBB\xBF{\"deviceId\":\"abcd1234\"}").unwrap();
        let cfg = LauncherConfig::load(&dir);
        assert_eq!(cfg.get("deviceId"), json!("abcd1234"));
        assert!(cfg.startup_notice().is_none());
        assert!(corrupt_copies(&dir).is_empty());
        assert!(!std::fs::read(dir.join(CONFIG_FILE)).unwrap().starts_with(b"\xEF\xBB\xBF"));
        assert_eq!(on_disk(&dir, CONFIG_FILE)["deviceId"], json!("abcd1234"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_config_that_is_not_an_object_counts_as_damaged() {
        let dir = scratch("not-object");
        std::fs::write(dir.join(CONFIG_FILE), GOOD).unwrap();
        LauncherConfig::load(&dir).wait_for_backup();
        std::fs::write(dir.join(CONFIG_FILE), "null").unwrap();
        let cfg = LauncherConfig::load(&dir);
        assert_eq!(cfg.get("deviceId"), json!("abcd1234"));
        assert_eq!(corrupt_copies(&dir).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_first_run_has_nothing_to_report() {
        let dir = scratch("first-run");
        let cfg = LauncherConfig::load(&dir);
        assert!(cfg.startup_notice().is_none());
        assert!(dir.join(CONFIG_FILE).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_config_is_restored_from_its_backup_instead_of_replacing_it() {
        let dir = scratch("missing");
        std::fs::write(dir.join(CONFIG_FILE), GOOD).unwrap();
        LauncherConfig::load(&dir).wait_for_backup();
        std::fs::remove_file(dir.join(CONFIG_FILE)).unwrap();

        let cfg = LauncherConfig::load(&dir);
        assert_eq!(cfg.get("library.visible"), json!(["wuwa"]));
        assert_eq!(on_disk(&dir, CONFIG_FILE)["deviceId"], json!("abcd1234"));
        assert_eq!(
            on_disk(&dir, &format!("{CONFIG_FILE}.bak"))["deviceId"],
            json!("abcd1234")
        );
        assert_eq!(
            cfg.startup_notice().unwrap()["title"],
            json!("Settings restored from a backup")
        );

        drop(cfg);
        let cfg = LauncherConfig::load(&dir);
        assert!(cfg.startup_notice().is_none());
        assert_eq!(cfg.get("library.visible"), json!(["wuwa"]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_newer_of_the_tmp_and_bak_copies_is_restored() {
        let dir = scratch("newest-copy");
        let path = dir.join(CONFIG_FILE);
        std::fs::write(sibling(&path, "bak"), r#"{"deviceId":"from-bak"}"#).unwrap();
        std::fs::write(sibling(&path, "tmp"), r#"{"deviceId":"from-tmp"}"#).unwrap();
        let age = |suffix: &str, secs: u64| {
            let when = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
            std::fs::File::options()
                .write(true)
                .open(sibling(&path, suffix))
                .unwrap()
                .set_modified(when)
                .unwrap();
        };
        age("tmp", 3600);
        assert_eq!(newest_good_copy(&path).unwrap().0, "bak");
        age("bak", 7200);
        assert_eq!(newest_good_copy(&path).unwrap().0, "tmp");
        std::fs::write(sibling(&path, "tmp"), "{\"deviceId\":").unwrap();
        assert_eq!(newest_good_copy(&path).unwrap().0, "bak");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    fn hold(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .unwrap()
    }

    #[cfg(windows)]
    const NEWER: &str =
        r#"{"deviceId":"abcd1234","library":{"visible":["zzz"],"setupComplete":true}}"#;

    #[cfg(windows)]
    fn load_while_held(name: &str) -> (PathBuf, Arc<LauncherConfig>) {
        let dir = scratch(name);
        std::fs::write(dir.join(CONFIG_FILE), GOOD).unwrap();
        LauncherConfig::load(&dir).wait_for_backup();
        std::fs::write(dir.join(CONFIG_FILE), NEWER).unwrap();

        let holder = hold(&dir.join(CONFIG_FILE));
        let cfg = LauncherConfig::load(&dir);
        assert_eq!(cfg.get("library.visible"), json!(["wuwa"]));
        assert!(cfg.read_failed.load(Ordering::SeqCst));
        assert_eq!(cfg.startup_notice().unwrap()["type"], json!("warning"));
        assert_eq!(cfg.startup_notice().unwrap()["saveBlocked"], json!(true));
        cfg.flush();
        drop(holder);
        assert_eq!(std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(), NEWER);
        assert!(corrupt_copies(&dir).is_empty());
        (dir, cfg)
    }

    #[cfg(windows)]
    #[test]
    fn a_config_held_by_another_program_is_kept_after_it_is_let_go() {
        let (dir, cfg) = load_while_held("held");
        set_path(&mut cfg.data.write(), "window.width", json!(1234));
        cfg.flush();
        assert!(cfg.read_failed.load(Ordering::SeqCst));
        assert!(cfg.read_failed_kept.load(Ordering::SeqCst));
        assert_eq!(std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(), NEWER);
        assert!(corrupt_copies(&dir).is_empty());
        assert_eq!(cfg.startup_notice().unwrap()["type"], json!("warning"));

        std::fs::write(dir.join(CONFIG_FILE), "{\"deviceId\":").unwrap();
        cfg.flush();
        assert!(cfg.read_failed.load(Ordering::SeqCst));
        assert!(corrupt_copies(&dir).is_empty());
        std::fs::write(dir.join(CONFIG_FILE), NEWER).unwrap();

        drop(cfg);
        let cfg = LauncherConfig::load(&dir);
        assert_eq!(cfg.get("library.visible"), json!(["zzz"]));
        assert!(cfg.startup_notice().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_held_config_with_no_backup_is_never_saved_over() {
        let dir = scratch("held-no-backup");
        std::fs::write(dir.join(CONFIG_FILE), NEWER).unwrap();
        let holder = hold(&dir.join(CONFIG_FILE));
        let cfg = LauncherConfig::load(&dir);
        assert_eq!(cfg.get("library.setupComplete"), json!(false));
        assert!(cfg.read_failed.load(Ordering::SeqCst));
        assert_eq!(cfg.startup_notice().unwrap()["type"], json!("warning"));
        assert_eq!(cfg.startup_notice().unwrap()["saveBlocked"], json!(true));

        drop(holder);
        set_path(&mut cfg.data.write(), "library.setupComplete", json!(true));
        cfg.flush();
        assert!(cfg.read_failed.load(Ordering::SeqCst));
        assert_eq!(std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(), NEWER);

        std::fs::write(dir.join(CONFIG_FILE), "{\"deviceId\":").unwrap();
        cfg.flush();
        assert!(cfg.read_failed.load(Ordering::SeqCst));
        assert_eq!(
            std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap(),
            "{\"deviceId\":"
        );
        assert!(corrupt_copies(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_held_config_that_is_gone_once_let_go_is_saved_from_the_restored_copy() {
        let (dir, cfg) = load_while_held("held-gone");
        std::fs::remove_file(dir.join(CONFIG_FILE)).unwrap();
        cfg.flush();
        assert!(!cfg.read_failed.load(Ordering::SeqCst));
        assert_eq!(on_disk(&dir, CONFIG_FILE)["library"]["visible"], json!(["wuwa"]));
        assert!(corrupt_copies(&dir).is_empty());
        assert_eq!(cfg.startup_notice().unwrap()["type"], json!("info"));
        assert_eq!(cfg.startup_notice().unwrap()["saveBlocked"], json!(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_held_config_that_is_damaged_once_let_go_is_set_aside() {
        let (dir, cfg) = load_while_held("held-damaged");
        std::fs::write(dir.join(CONFIG_FILE), "{\"deviceId\":").unwrap();
        cfg.flush();
        assert!(!cfg.read_failed.load(Ordering::SeqCst));
        assert_eq!(on_disk(&dir, CONFIG_FILE)["library"]["visible"], json!(["wuwa"]));
        let kept = corrupt_copies(&dir);
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read_to_string(&kept[0]).unwrap(), "{\"deviceId\":");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_saves_never_collide_on_the_temp_file() {
        let dir = scratch("concurrent");
        let cfg = LauncherConfig::load(&dir);
        let workers: Vec<_> = (0..8)
            .map(|n| {
                let cfg = Arc::clone(&cfg);
                std::thread::spawn(move || {
                    for i in 0..25 {
                        set_path(&mut cfg.data.write(), "window.width", json!(n * 100 + i));
                        cfg.dirty.store(true, Ordering::SeqCst);
                        cfg.save_now().unwrap();
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        let on_disk: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap()).unwrap();
        assert_eq!(on_disk["window"]["width"], cfg.get("window.width"));
        assert!(!dir.join(format!("{CONFIG_FILE}.tmp")).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_write_that_changes_nothing_is_not_saved() {
        let dir = scratch("no-op-write");
        std::fs::write(dir.join(CONFIG_FILE), GOOD).unwrap();
        let cfg = LauncherConfig::load(&dir);
        cfg.flush();
        assert!(!cfg.dirty.load(Ordering::SeqCst));

        assert!(cfg.set("behavior.activeGameId", cfg.get("behavior.activeGameId")));
        assert!(cfg.set("library.visible", json!(["wuwa"])));
        assert!(cfg.update("window", |window| {
            window["width"] = window["width"].clone();
            true
        }));
        assert!(!cfg.dirty.load(Ordering::SeqCst));

        assert!(cfg.update("window", |window| {
            window["width"] = json!(1600);
            true
        }));
        assert!(cfg.dirty.load(Ordering::SeqCst));
        cfg.flush();
        assert_eq!(on_disk(&dir, CONFIG_FILE)["window"]["width"], json!(1600));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_startup_backup_is_replaced_whole_and_skipped_when_unchanged() {
        let dir = scratch("backup");
        let bak = dir.join(format!("{CONFIG_FILE}.bak"));
        std::fs::write(dir.join(CONFIG_FILE), GOOD).unwrap();
        LauncherConfig::load(&dir).wait_for_backup();
        assert_eq!(std::fs::read_to_string(&bak).unwrap(), GOOD);
        assert!(!dir.join(format!("{CONFIG_FILE}.bak.tmp")).exists());

        let when = std::time::SystemTime::now() - std::time::Duration::from_secs(3600);
        std::fs::File::options().write(true).open(&bak).unwrap().set_modified(when).unwrap();
        std::fs::write(dir.join(CONFIG_FILE), on_disk(&dir, CONFIG_FILE).to_string()).unwrap();
        let saved = std::fs::read(dir.join(CONFIG_FILE)).unwrap();
        LauncherConfig::load(&dir).wait_for_backup();
        assert_eq!(std::fs::read(&bak).unwrap(), saved);

        let written = std::fs::metadata(&bak).unwrap().modified().unwrap();
        std::fs::File::options().write(true).open(&bak).unwrap().set_modified(when).unwrap();
        LauncherConfig::load(&dir).wait_for_backup();
        assert_eq!(std::fs::read(&bak).unwrap(), saved);
        assert!(!dir.join(format!("{CONFIG_FILE}.bak.tmp")).exists());
        assert!(std::fs::metadata(&bak).unwrap().modified().unwrap() > when);
        assert!(written > when);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unchanged_backup_still_outranks_an_older_leftover_tmp() {
        let dir = scratch("backup-vs-tmp");
        let path = dir.join(CONFIG_FILE);
        std::fs::write(&path, GOOD).unwrap();
        LauncherConfig::load(&dir).wait_for_backup();
        std::fs::write(&path, on_disk(&dir, CONFIG_FILE).to_string()).unwrap();
        LauncherConfig::load(&dir).wait_for_backup();
        let bak = sibling(&path, "bak");
        let tmp = sibling(&path, "tmp");
        let held = std::fs::read(&bak).unwrap();
        assert_eq!(held, std::fs::read(&path).unwrap());
        std::fs::write(&tmp, r#"{"deviceId":"from-tmp"}"#).unwrap();
        let date = |file: &Path, secs: u64| {
            let when = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
            std::fs::File::options().write(true).open(file).unwrap().set_modified(when).unwrap();
        };
        date(&bak, 7200);
        date(&tmp, 3600);
        assert_eq!(newest_good_copy(&path).unwrap().0, "tmp");

        LauncherConfig::load(&dir).wait_for_backup();
        assert_eq!(std::fs::read(&bak).unwrap(), held);
        assert_eq!(newest_good_copy(&path).unwrap().0, "bak");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wipe_keeps_install_locations() {
        let dir = scratch("wipe");
        std::fs::write(
            dir.join(CONFIG_FILE),
            r#"{"games":{"wuwa":{"gamePath":"D:/Games/Wuthering Waves","playtime":{"totalPlaytime":99}}},"library":{"visible":["wuwa"],"setupComplete":true}}"#,
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        std::fs::write(dir.join("mods").join("profiles.json"), "{}").unwrap();
        std::fs::write(dir.join("mods").join("library.json"), "{}").unwrap();
        let cfg = LauncherConfig::load(&dir);
        cfg.wipe().unwrap();

        let on_disk: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join(CONFIG_FILE)).unwrap()).unwrap();
        assert_eq!(on_disk["games"]["wuwa"]["gamePath"], json!("D:/Games/Wuthering Waves"));
        assert_eq!(on_disk["games"]["wuwa"]["playtime"]["totalPlaytime"], json!(0));
        assert_eq!(on_disk["library"]["setupComplete"], json!(false));
        assert!(!dir.join(format!("{CONFIG_FILE}.bak")).exists());
        assert!(!dir.join("mods").join("profiles.json").exists());
        assert!(dir.join("mods").join("library.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_install_on_a_missing_drive_is_kept() {
        let Some(letter) = (b'F'..=b'Z')
            .rev()
            .map(char::from)
            .find(|l| std::fs::metadata(format!("{l}:\\")).is_err())
        else {
            return;
        };
        let dir = scratch("missing-drive");
        let cfg = LauncherConfig::load(&dir);
        let kept = format!("{letter}:\\Games\\Wuthering Waves");
        set_path(&mut cfg.data.write(), "games.wuwa.gamePath", json!(kept));
        assert!(!volume_reachable(&kept));
        assert!(!cfg.sanitize_installed_paths_deferred());
        assert_eq!(cfg.get("games.wuwa.gamePath"), json!(kept));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_game_with_an_unfinished_move_keeps_its_path_for_recovery() {
        let dir = scratch("pending-move");
        let cfg = LauncherConfig::load(&dir);
        let from = dir.join("old").to_string_lossy().into_owned();
        let to = dir.join("new").to_string_lossy().into_owned();
        set_path(&mut cfg.data.write(), "games.wuwa.gamePath", json!(from));
        set_path(
            &mut cfg.data.write(),
            "games.wuwa.pendingMove",
            json!({ "from": from, "to": to }),
        );
        assert!(!cfg.sanitize_installed_paths_deferred());
        assert_eq!(cfg.get("games.wuwa.gamePath"), json!(from));

        set_path(&mut cfg.data.write(), "games.wuwa.pendingMove", Value::Null);
        assert!(cfg.sanitize_installed_paths_deferred());
        assert_eq!(cfg.get("games.wuwa.gamePath"), json!(""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn game_table_agrees_with_the_profiles() {
        let mut ids = Vec::new();
        for game in crate::views::data::GAMES.iter() {
            let id = game.id;
            ids.push(id.to_string());
            let profile = game_profiles::profile(id);
            assert_eq!(game.managed, game_profiles::is_managed(profile), "{id} managed");
            let api = graphics_api_default(profile);
            assert_eq!(game.graphics_api_choice, api.is_some(), "{id} graphics_api_choice");
            if let Some(api) = api {
                assert_eq!(game.graphics_api_default.as_str(), api, "{id} graphics_api_default");
            }
            assert_eq!(
                game.resource_quality_choice,
                game_profiles::resource_quality_default(profile).is_some(),
                "{id} resource_quality_choice"
            );
            assert_eq!(
                game.voice_pack_choice,
                game_profiles::install_mode(profile) == Some("sophon"),
                "{id} voice_pack_choice"
            );
            let unlocks = profile.get("fpsUnlock") == Some(&Value::Bool(true)) || profile.get("fpsSetting").is_some();
            assert_eq!(game.fps_unlock, unlocks, "{id} fps_unlock");
        }
        let mut expected: Vec<String> = GAME_IDS.iter().map(|id| id.to_string()).collect();
        expected.sort();
        ids.sort();
        assert_eq!(ids, expected);
    }

    #[test]
    fn install_folder_names_match_the_install_modal() {
        use crate::views::dialogs::folder_name_for;
        let rust_folder = |profile: &Value| -> String {
            let dirs = crate::backend::library::game_profiles::default_install_dirs(profile);
            let (_, dir) = dirs.last().unwrap();
            dir.file_name().unwrap().to_string_lossy().to_string()
        };

        for game in crate::views::data::GAMES.iter() {
            let profile = game_profiles::profile(game.id);
            assert_eq!(game_profiles::display_name(profile), game.name, "{} name", game.id);
            assert_eq!(rust_folder(profile), folder_name_for(game.name), "{} folder", game.id);
        }

        for name in [" Odd<Game>: Part/2\u{5c}Final|Cut?* ", "A \"Quoted\" Title", "Plain Name"] {
            let profile = json!({ "displayName": name });
            assert_eq!(rust_folder(&profile), folder_name_for(name), "{name}");
        }
    }

    // ------------ Diagnostics Tests ------------

    #[test]
    fn diagnostics_take_only_the_logs_and_shader_notes_never_settings_recordings_or_packs() {
        let root = scratch("diagnostics-files");
        let (logs, shaders) = (root.join("logs"), root.join("shaders"));
        let wuwa = shaders.join("wuwa");
        std::fs::create_dir_all(&wuwa).unwrap();
        std::fs::create_dir_all(shaders.join("genshin")).unwrap();
        std::fs::create_dir_all(&logs).unwrap();
        for (dir, name) in [
            (&logs, "launch-2026-12-01T10-00-00.000Z.log"),
            (&logs, "launch-2026-12-07T10-00-00.000Z.log"),
            (&logs, "crashes.log"),
            (&shaders, "queue.json"),
            (&wuwa, "state.json"),
            (&wuwa, "warm.log"),
            (&wuwa, "recorder-markers.json"),
            (&wuwa, "recording.pack"),
            (&wuwa, "library.bin"),
            (&wuwa, "shared.pack"),
            (&root, CONFIG_FILE),
        ] {
            std::fs::write(dir.join(name), b"x").unwrap();
        }
        let names: Vec<String> = diagnostics_files(&logs, &shaders).into_iter().map(|(name, _)| name).collect();
        assert_eq!(
            names,
            [
                "logs/launch-2026-12-07T10-00-00.000Z.log",
                "logs/crashes.log",
                "shaders/queue.json",
                "shaders/wuwa/state.json",
                "shaders/wuwa/warm.log",
                "shaders/wuwa/recorder-markers.json",
            ]
        );
        assert!(diagnostics_files(&root.join("none"), &root.join("none")).is_empty(), "missing files are skipped");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn diagnostics_hide_the_user_folder_and_unpack_as_a_zip() {
        let Some(profile) = std::env::var("USERPROFILE").ok().filter(|p| p.trim().chars().count() >= 4) else {
            return;
        };
        let root = scratch("diagnostics-mask");
        let log = root.join("warm.log");
        std::fs::write(&log, format!(r"cache at {profile}\AppData\Local\NVIDIA")).unwrap();
        let about = diagnostics_about(Some(("RTX", "591.44")));
        assert!(about.contains("Edition: ") && about.contains("Graphics card: RTX (driver 591.44)"), "{about}");
        let contents = diagnostics_contents(vec![("shaders/wuwa/warm.log".to_string(), log)], about);
        let text = String::from_utf8(contents[0].1.clone()).unwrap();
        assert_eq!(text, r"cache at %USERPROFILE%\AppData\Local\NVIDIA");
        assert_eq!(contents[1].0, "about.txt");
        let zip = zip_files(&contents).unwrap();
        let unpacked = crate::backend::downloads::members::read_member(zip.clone(), "shaders/wuwa/warm.log", 1 << 20);
        assert_eq!(unpacked.unwrap(), contents[0].1);
        let about = crate::backend::downloads::members::read_member(zip, "about.txt", 1 << 20).unwrap();
        assert_eq!(about, contents[1].1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_second_diagnostics_zip_on_the_same_day_gets_a_number() {
        let dir = Path::new(r"C:\Downloads");
        let first = diagnostics_path(dir, "2026-12-07", |_| false);
        assert_eq!(first, dir.join("peebify-diagnostics-2026-12-07.zip"));
        let taken = [first.clone(), dir.join("peebify-diagnostics-2026-12-07-2.zip")];
        let third = diagnostics_path(dir, "2026-12-07", |path| taken.iter().any(|t| t == path));
        assert_eq!(third, dir.join("peebify-diagnostics-2026-12-07-3.zip"));
        let at = chrono::NaiveDate::from_ymd_opt(2026, 12, 7).unwrap().and_hms_opt(13, 45, 31).unwrap();
        assert_eq!(dos_time(at), ((13 << 11) | (45 << 5) | 15, ((2026 - 1980) << 9) | (12 << 5) | 7));
    }
}
