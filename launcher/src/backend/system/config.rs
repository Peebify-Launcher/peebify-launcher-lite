// ------------ Launcher Config ------------
// Owns launcher-config.json in the app data folder: every setting, each game's path and playtime, and the library. It
// loads it safely, saves with a small delay and keeps backups; the defaults and the window's commands are submodules.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use serde_json::{json, Map, Value};

use crate::backend::library::game_profiles::{self, GAME_IDS};
use super::fs_util;
use super::host;

mod commands;
mod defaults;
mod media;

use defaults::{deep_merge, default_config, heal_game_settings, heal_games, heal_library, heal_media};

pub(crate) use commands::{apply_game_packs, set_config_value};
pub(in crate::backend) use commands::{
    browse_game_path, browse_start_dir, detect_default_game_path, get_app_version, get_config, get_settings, set_active_game,
    set_config, set_custom_launcher, set_setting,
};
pub use defaults::{sanitize_behavior, transfer_settings};
pub(in crate::backend) use media::{
    open_external_url, open_logs_folder, save_media_slice, select_media_file, wipe_launcher_data,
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

#[cfg(test)]
mod tests;
