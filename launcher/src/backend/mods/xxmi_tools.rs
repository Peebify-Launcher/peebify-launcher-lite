// ------------ XXMI Installs And Updates ------------
// Installs the XXMI core and each game's package under a per-package lock, and keeps them current once mod
// support is on: release checks, signature and checksum checks, and holding back while a modded game runs.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use peebify_helpers::mods::EXE_NAME;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::backend::downloads::extract::{resolve_7z_binary, run_7z_extract};
use crate::backend::library::game_profiles;
use crate::backend::mods::xxmi::{
    core_installed, forget_version, ini_text_is_safe, installed_versions, is_known_variant, loader_active, mods_dir,
    package_dir, record_version, repo_for, root, sanitize_stored, variant_dir, COPY_RETRIES, CORE_FILES, CORE_KEY,
    CORE_LIBS, D3DX_BACKUP, PRESERVE_ON_UPDATE, SHADERFIXES_EXTRAS, XCMD_FILE, XCMD_ROOTS,
};
use crate::backend::system::host::{self, App};
use crate::backend::system::{fs_util, http};

// ------------ Install And Update ------------
// Makes sure the core and a game's package are present and current, downloading and
// unpacking them under a per-package lock so two installs never collide.

static INSTALLING: Mutex<Option<HashSet<String>>> = Mutex::new(None);
static INSTALL_DONE: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub struct InstallGuard(String);

impl Drop for InstallGuard {
    // Frees the package's install slot and wakes anyone waiting for it.
    fn drop(&mut self) {
        if let Some(set) = INSTALLING.lock().as_mut() {
            set.remove(&self.0);
        }
        INSTALL_DONE.notify_waiters();
    }
}

// Claims the install slot of a package, or gives nothing when another install holds it.
pub fn try_lock_variant(variant: &str) -> Option<InstallGuard> {
    let mut guard = INSTALLING.lock();
    let set = guard.get_or_insert_with(HashSet::new);
    if !set.insert(variant.to_string()) {
        return None;
    }
    Some(InstallGuard(variant.to_string()))
}

// Waits up to the given time for a package's install slot to be free and claims it.
pub async fn lock_variant_when_free(variant: &str, patience: Duration) -> Option<InstallGuard> {
    let deadline = tokio::time::Instant::now() + patience;
    loop {
        let notified = INSTALL_DONE.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if let Some(guard) = try_lock_variant(variant) {
            return Some(guard);
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let _ = tokio::time::timeout(remaining, notified).await;
    }
}

// Lists each loader package some supported game uses, once each and sorted.
pub fn supported_variants() -> Vec<&'static str> {
    let mut variants: Vec<&'static str> = game_profiles::GAME_IDS
        .iter()
        .filter_map(|id| game_profiles::mod_variant(game_profiles::profile(id)))
        .collect();
    variants.sort_unstable();
    variants.dedup();
    variants
}

// Copies the core libraries into the game's package and makes sure its Mods folder exists.
pub async fn finish_variant(root: &Path, variant: &str, force: bool) -> Result<(), String> {
    let (link_root, link_variant) = (root.to_path_buf(), variant.to_string());
    host::spawn_blocking(move || link_core_libs(&link_root, &link_variant, force))
        .await
        .map_err(|e| format!("Could not place the mod tools: {e}"))??;
    std::fs::create_dir_all(mods_dir(root, variant))
        .map_err(|e| format!("Could not create the Mods folder: {e}"))
}

// Installs the core and the game's package when missing, then readies the package folder.
pub async fn ensure_variant(
    root: &Path,
    variant: &str,
    mut on_percent: impl FnMut(&str, f64),
) -> Result<(), String> {
    if !is_known_variant(variant) {
        return Err(format!("Peebify has no mod loader called \"{variant}\"."));
    }

    let installed = installed_versions(root);
    let mut changed = false;
    for package in [CORE_KEY, variant] {
        if installed.contains_key(package) && package_looks_installed(root, package) {
            continue;
        }
        let release = check_package(root, package).await?;
        install_package(root, package, &release, |p| on_percent(package, p)).await?;
        changed = true;
    }

    finish_variant(root, variant, changed).await
}

// Tells whether a package's files are on disk, regardless of the version record.
pub fn package_looks_installed(root: &Path, package: &str) -> bool {
    if package == CORE_KEY {
        core_installed(root)
    } else {
        variant_dir(root, package).join("d3dx.ini").exists()
    }
}

// Tells whether two files have the same size and the same SHA-256 hash.
fn same_contents(source: &Path, target: &Path) -> bool {
    let (Ok(ms), Ok(mt)) = (std::fs::metadata(source), std::fs::metadata(target)) else {
        return false;
    };
    ms.len() == mt.len()
        && matches!((file_sha256(source), file_sha256(target)), (Ok(a), Ok(b)) if a == b)
}

// Copies the core libraries into a game's package, skipping copies that already match unless forced.
pub(super) fn link_core_libs(root: &Path, variant: &str, force: bool) -> Result<(), String> {
    let target_dir = variant_dir(root, variant);
    for lib in CORE_LIBS {
        let source = root.join(lib);
        if !source.exists() {
            return Err(format!(
                "The XXMI mod tools are missing {lib}. Install them again to fix this."
            ));
        }
        let target = target_dir.join(lib);
        if !force && same_contents(&source, &target) {
            continue;
        }
        copy_file(&source, &target)?;
    }
    Ok(())
}

// Copies a file, retrying while it is in use and naming security software when it blocks the copy.
fn copy_file(source: &Path, target: &Path) -> Result<(), String> {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut delay = Duration::from_millis(200);
    let mut attempt = 0;
    loop {
        match std::fs::copy(source, target) {
            Ok(_) => return Ok(()),
            Err(e) if matches!(e.raw_os_error(), Some(225 | 226)) => {
                return Err(format!(
                    "Windows security software blocked {name}. Allow the mod tools folder (shown under \
                     Mods > Setup) in it and try again."
                ))
            }
            Err(e) if attempt < COPY_RETRIES && matches!(e.raw_os_error(), Some(5 | 32 | 33)) => {
                log::debug!("xxmi: {name} is in use, retrying the copy: {e}");
                std::thread::sleep(delay);
                delay *= 2;
                attempt += 1;
            }
            Err(e) => return Err(format!("Could not copy {name}: {e}")),
        }
    }
}

// Renames the optional ShaderFixes extras with a DISABLED prefix so the loader skips them.
pub fn disable_shaderfixes_extras(variant_dir: &Path) {
    let dir = variant_dir.join("ShaderFixes");
    for name in SHADERFIXES_EXTRAS {
        let path = dir.join(name);
        if path.is_file() {
            let parked = dir.join(format!("DISABLED_{name}"));
            let _ = std::fs::remove_file(&parked);
            if std::fs::rename(&path, &parked).is_ok() {
                log::info!("xxmi: parked ShaderFixes/{name}");
            }
        }
    }
}

// Returns the only subfolder when a folder holds just one, else the folder itself.
pub fn unwrap_single_dir(dir: &Path) -> PathBuf {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return dir.to_path_buf();
    };
    let entries: Vec<_> = entries.flatten().collect();
    if entries.len() == 1 && entries[0].path().is_dir() {
        return entries[0].path();
    }
    dir.to_path_buf()
}

// Copies an unpacked package over the installed one, keeping the player's Mods, shader cache and user ini.
pub fn merge_dir(source: &Path, destination: &Path) -> Result<(), String> {
    let entries =
        std::fs::read_dir(source).map_err(|e| format!("Could not read {source:?}: {e}"))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy().to_string();
        let target = destination.join(&name);

        if PRESERVE_ON_UPDATE
            .iter()
            .any(|p| p.eq_ignore_ascii_case(&name_str))
            && target.exists()
        {
            log::debug!("xxmi: keeping existing {name_str}");
            continue;
        }

        if entry.path().is_dir() {
            std::fs::create_dir_all(&target)
                .map_err(|e| format!("Could not create {target:?}: {e}"))?;
            merge_dir(&entry.path(), &target)?;
        } else {
            copy_file(&entry.path(), &target)?;
        }
    }
    Ok(())
}

// Turns a delete command's path into a file inside Core or ShaderFixes, refusing anything else.
fn xcmd_delete_target(package_dir: &Path, value: &str) -> Result<PathBuf, String> {
    let parts: Vec<&str> = value
        .split(['/', '\\'])
        .map(str::trim)
        .filter(|p| !p.is_empty() && *p != "." && *p != "..")
        .collect();
    let Some(first) = parts.first() else {
        return Err("an empty path".to_string());
    };
    if parts.iter().any(|p| p.contains(':')) {
        return Err(format!("{value} is not a relative path"));
    }
    if !XCMD_ROOTS.iter().any(|r| r.eq_ignore_ascii_case(first)) {
        return Err(format!("{value} is outside Core and ShaderFixes"));
    }
    if parts.len() == 1 {
        return Err(format!("{value} would remove a whole folder"));
    }
    Ok(parts.iter().fold(package_dir.to_path_buf(), |path, part| path.join(part)))
}

// Returns the name and value of each command in one section of an update command file.
fn xcmd_commands(text: &str, section: &str) -> Vec<(String, String)> {
    fs_util::ini_entries(text)
        .filter(|(s, _, _)| s.eq_ignore_ascii_case(section))
        .map(|(_, name, value)| (name.to_string(), value.to_string()))
        .collect()
}

// Returns where a package keeps its update command file.
pub fn xcmd_path(package_dir: &Path) -> PathBuf {
    XCMD_FILE.iter().fold(package_dir.to_path_buf(), |path, part| path.join(part))
}

// Runs the delete commands of one section of a package's update file and returns how many succeeded.
pub fn run_update_commands(xcmd: &Path, section: &str, package_dir: &Path) -> usize {
    let Ok(text) = std::fs::read_to_string(xcmd) else {
        return 0;
    };
    let mut removed = 0;
    for (name, value) in xcmd_commands(&text, section) {
        if !name.eq_ignore_ascii_case("delete") {
            log::warn!("xxmi: skipped the unknown {section} command {name} = {value}");
            continue;
        }
        let target = match xcmd_delete_target(package_dir, &value) {
            Ok(target) => target,
            Err(e) => {
                log::warn!("xxmi: skipped {section} delete = {value}: {e}");
                continue;
            }
        };
        let Ok(meta) = std::fs::symlink_metadata(&target) else {
            continue;
        };
        let result = if meta.is_dir() {
            std::fs::remove_dir_all(&target)
        } else {
            std::fs::remove_file(&target)
        };
        match result {
            Ok(()) => {
                log::info!("xxmi: {section} removed {}", target.display());
                removed += 1;
            }
            Err(e) => log::warn!("xxmi: {section} could not remove {}: {e}", target.display()),
        }
    }
    removed
}

// Downloads a package to a file with progress, refusing anything larger than a package should be.
pub async fn download_to(
    url: &str,
    destination: &Path,
    mut on_percent: impl FnMut(f64),
) -> Result<(), String> {
    let job = http::ToolJob::new(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
    let refusal = |received: u64, announced: u64| {
        if announced > MAX_PACKAGE_BYTES {
            Some(format!("{url} is {announced} bytes, more than any mod tools package should be"))
        } else if received > MAX_PACKAGE_BYTES {
            Some(format!(
                "{url} sent more than {MAX_PACKAGE_BYTES} bytes, more than any mod tools package should be"
            ))
        } else {
            None
        }
    };
    peebify_transfer::download_stream(
        &http::shared_transfer(),
        &job,
        url,
        destination,
        &refusal,
        &mut |written, announced| {
            if announced > 0 {
                on_percent((written as f64 / announced as f64) * 100.0);
            }
        },
    )
    .await
    .map(|_| ())
}

const MAX_PACKAGE_BYTES: u64 = 512 << 20;

#[derive(Default)]
pub struct IniOptions {
    pub target: String,
    pub hunting_mode: u64,
    pub reload_key: String,
    pub defaults: Vec<(String, String, String)>,
    pub screen: Option<(i32, i32)>,
}

pub(super) enum IniEntry {
    Set(String),
    Unset,
    EnsureLine(String),
    Default(String),
}

// Tells whether an ini key is one Peebify always manages, so saved settings may not change it.
pub(super) fn is_reserved(section: &str, key: &str) -> bool {
    const RESERVED: [(&str, &str); 10] = [
        ("Loader", "target"),
        ("Loader", "loader"),
        ("Loader", "launch"),
        ("Include", "include_recursive"),
        ("Include", "exclude_recursive"),
        ("Hunting", "hunting"),
        ("Hunting", "reload_fixes"),
        ("Hunting", "reload_config"),
        ("System", "check_foreground_window"),
        ("System", "additional_foreground_window"),
    ];
    RESERVED
        .iter()
        .any(|(s, k)| s.eq_ignore_ascii_case(section) && k.eq_ignore_ascii_case(key))
}

pub const HUNTING_KEYBINDS_ONLY: u64 = 2;

pub const DEFAULT_RELOAD_KEY: &str = "no_modifiers VK_F10";

pub const DEFAULT_TOGGLE_INPUT: &str = "ctrl alt shift VK_END";

const LOADER_DEFAULTS: [(&str, &str, &str); 4] = [
    ("System", "clear_unknown_settings", "1"),
    ("Input", "input", "1"),
    ("Input", "input_disable_mode", "mods"),
    ("Logging", "log_level", "disabled"),
];

// Writes the entries into d3dx.ini, telling whether the file actually changed.
fn write_ini_entries(path: &Path, entries: &[(String, String, IniEntry)]) -> Result<bool, String> {
    let original =
        std::fs::read_to_string(path).map_err(|e| format!("Could not read d3dx.ini: {e}"))?;
    let updated = rewrite_ini(&original, entries);
    if updated == original {
        return Ok(false);
    }
    fs_util::write_atomic(path, updated.as_bytes())?;
    Ok(true)
}

// Turns saved overrides into ini entries, dropping any that touch a reserved key.
fn override_entries(overrides: &[(String, String, String)]) -> Vec<(String, String, IniEntry)> {
    overrides
        .iter()
        .filter(|(section, key, _)| !is_reserved(section, key))
        .map(|(section, key, value)| (section.clone(), key.clone(), IniEntry::Set(value.clone())))
        .collect()
}

// Writes Peebify's loader defaults, the game's defaults, overrides and managed keys into d3dx.ini.
pub(super) fn apply_managed_ini(
    variant_dir: &Path,
    options: &IniOptions,
    overrides: &[(String, String, String)],
) -> Result<(), String> {
    let mut entries: Vec<(String, String, IniEntry)> = LOADER_DEFAULTS
        .iter()
        .map(|(section, key, value)| (section.to_string(), key.to_string(), IniEntry::Set(value.to_string())))
        .collect();
    entries.push((
        "Input".into(),
        "toggle_input".into(),
        IniEntry::Default(DEFAULT_TOGGLE_INPUT.into()),
    ));
    entries.append(&mut override_entries(&options.defaults));
    if let Some((width, height)) = options.screen {
        entries.push(("System".into(), "screen_width".into(), IniEntry::Set(width.to_string())));
        entries.push(("System".into(), "screen_height".into(), IniEntry::Set(height.to_string())));
    }
    entries.append(&mut override_entries(overrides));

    let mut managed: Vec<(String, String, IniEntry)> = vec![
        (
            "Loader".into(),
            "loader".into(),
            IniEntry::Set(EXE_NAME.to_string()),
        ),
        ("Loader".into(), "launch".into(), IniEntry::Unset),
        (
            "Include".into(),
            "include_recursive".into(),
            IniEntry::Set("Mods".into()),
        ),
        (
            "Include".into(),
            "exclude_recursive".into(),
            IniEntry::EnsureLine("DISABLED*".into()),
        ),
        (
            "Hunting".into(),
            "hunting".into(),
            IniEntry::Set(options.hunting_mode.to_string()),
        ),
        (
            "Hunting".into(),
            "reload_fixes".into(),
            IniEntry::Set(options.reload_key.clone()),
        ),
        (
            "Hunting".into(),
            "reload_config".into(),
            IniEntry::Set(options.reload_key.clone()),
        ),
        (
            "System".into(),
            "check_foreground_window".into(),
            IniEntry::Set("1".into()),
        ),
        (
            "System".into(),
            "additional_foreground_window".into(),
            IniEntry::Set("Peebify Overlay".into()),
        ),
    ];
    if !options.target.is_empty() {
        managed.insert(
            0,
            (
                "Loader".into(),
                "target".into(),
                IniEntry::Set(options.target.clone()),
            ),
        );
    }

    entries.append(&mut managed);
    write_ini_entries(&variant_dir.join("d3dx.ini"), &entries).map(|_| ())
}

// Returns the game's saved loader settings that are allowed, logging and skipping the rest.
pub(super) fn stored_overrides(
    config: &crate::backend::system::config::LauncherConfig,
    game_id: &str,
) -> Vec<(String, String, String)> {
    let Value::Object(map) = config.get(&format!("games.{game_id}.modIni")) else {
        return Vec::new();
    };
    map.iter()
        .filter_map(|(compound, value)| {
            let sanitized = sanitize_stored(compound, value);
            if sanitized.is_none() {
                log::warn!("Ignoring the saved mod loader setting \"{compound}\" for {game_id}: it is not a setting Peebify manages or its value is not valid.");
            }
            let (section, key, text) = sanitized?;
            Some((section.to_string(), key.to_string(), text))
        })
        .collect()
}

// Writes only the saved loader settings into d3dx.ini, telling whether the file changed.
pub(super) fn apply_ini_overrides(
    variant_dir: &Path,
    overrides: &[(String, String, String)],
) -> Result<bool, String> {
    let entries = override_entries(overrides);
    if entries.is_empty() {
        return Ok(false);
    }
    write_ini_entries(&variant_dir.join("d3dx.ini"), &entries)
}

// Returns the ini text with the entries applied, keeping its line endings and other lines.
fn rewrite_ini(original: &str, managed: &[(String, String, IniEntry)]) -> String {
    let uses_crlf = original.contains("\r\n");
    let newline = if uses_crlf { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = original.lines().map(str::to_string).collect();

    for (section, key, entry) in managed {
        let value_safe = match entry {
            IniEntry::Set(value) | IniEntry::EnsureLine(value) | IniEntry::Default(value) => {
                ini_text_is_safe(value)
            }
            IniEntry::Unset => true,
        };
        if !value_safe
            || !ini_text_is_safe(section)
            || !ini_text_is_safe(key)
        {
            log::warn!("Skipped a d3dx.ini entry in [{}] because it contains a line break or a bracket.", section.escape_debug());
            continue;
        }
        let mut section_start: Option<usize> = None;
        let mut section_end = lines.len();

        for (i, line) in lines.iter().enumerate() {
            let Some(name) = section_header(line) else {
                continue;
            };
            if section_start.is_some() {
                section_end = i;
                break;
            }
            if name.eq_ignore_ascii_case(section) {
                section_start = Some(i);
            }
        }

        let Some(start) = section_start else {
            let value = match entry {
                IniEntry::Set(value) | IniEntry::EnsureLine(value) | IniEntry::Default(value) => value,
                IniEntry::Unset => continue,
            };
            if !lines.last().map(|l| l.trim().is_empty()).unwrap_or(true) {
                lines.push(String::new());
            }
            lines.push(format!("[{section}]"));
            lines.push(format!("{key} = {value}"));
            continue;
        };

        let existing = (start + 1..section_end).find(|&i| {
            fs_util::ini_key_value(&lines[i])
                .map(|(k, _)| k.eq_ignore_ascii_case(key))
                .unwrap_or(false)
        });

        let insert_line = |lines: &mut Vec<String>, text: String| {
            let mut insert_at = section_end;
            while insert_at > start + 1 && lines[insert_at - 1].trim().is_empty() {
                insert_at -= 1;
            }
            lines.insert(insert_at, text);
        };

        match (existing, entry) {
            (Some(i), IniEntry::Set(value)) => lines[i] = format!("{key} = {value}"),
            (Some(i), IniEntry::Unset) => lines[i] = format!(";{}", lines[i]),
            (None, IniEntry::Set(value) | IniEntry::Default(value)) => {
                insert_line(&mut lines, format!("{key} = {value}"))
            }
            (None, IniEntry::Unset) | (Some(_), IniEntry::Default(_)) => {}
            (_, IniEntry::EnsureLine(value)) => {
                let present = (start + 1..section_end).any(|i| {
                    fs_util::ini_key_value(&lines[i])
                        .map(|(k, v)| k.eq_ignore_ascii_case(key) && v.eq_ignore_ascii_case(value))
                        .unwrap_or(false)
                });
                if !present {
                    insert_line(&mut lines, format!("{key} = {value}"));
                }
            }
        }
    }

    let mut out = lines.join(newline);
    if original.ends_with('\n') && !out.ends_with('\n') {
        out.push_str(newline);
    }
    out
}

// Returns the section name when the line is a section header.
fn section_header(line: &str) -> Option<&str> {
    let rest = line.trim().strip_prefix('[')?;
    Some(rest[..rest.find(']')?].trim())
}

// Returns the primary screen's size in pixels, or nothing when Windows reports none.
pub(super) fn screen_size() -> Option<(i32, i32)> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    let width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let height = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    (width > 0 && height > 0).then_some((width, height))
}

// ------------ Mod Tools Updates ------------
// Installs and updates the XXMI packages once mod support is on: release checks when the launcher opens and every 12
// hours, signature and checksum checks on each download, and holding an install back while a modded game runs.

pub const STATE_FILE: &str = "update-state.json";
pub const STAGING_DIR: &str = ".staging";
const CHECK_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(30 * 60);
const OFFLINE: &str = "offline";
const RATE_LIMIT_FALLBACK_SECS: i64 = 30 * 60;

const SPECTRUM_KEY: &str = "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEYac352uRGKZh6LOwK0fVDW/TpyECEfnRtUp+bP2PJPP63SWOkJ3a/d9pAnPfYezRVJ1hWjZtpRTT8HEAN/b4mWpJvqO43SAEV/1Q6vz9Rk/VvRV3jZ6B/tmqVnIeHKEb";
const GIMI_KEY: &str = "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAET5SWORxEdlJ3RXWIFiuwMX6oyZedz+DgaxtsbpWyxNQJDgIDj4uKLLJlvhRNpnkFEuQntgJKzJs0SpASBEguPOTE7VSnmp+x5uyDmsQsWzsRSAZip++a02jqR/K2j18H";
const ZZMI_KEY: &str = "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEb11GjbKQS6SmRe8TcIc5VMu5Ob3moo5v2YeD+s53xEe4bVPGcToUNLu3Jgqo0OwWZ4RsNy1nR0HId6pR09HedyEMifxebsyPT3T5PH82QozEXHQlTDySklWUfGItoOdf";
const HIMI_KEY: &str = "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEeigvK7REsX3f/vb+RRuFkZt/6VRbykI2oQcEU3IiI3N9s6jWqKkxAE2cTC9wKXDlkeSzlHjPxgzrTrKdqwkFzROMjw5T2LixFB5BYaT633aU/cCiHDbArIJ46+GrqemG";

const PUBLIC_KEYS: [(&str, &str); 7] = [
    ("xxmi", SPECTRUM_KEY),
    ("gimi", GIMI_KEY),
    ("srmi", SPECTRUM_KEY),
    ("zzmi", ZZMI_KEY),
    ("wwmi", SPECTRUM_KEY),
    ("himi", HIMI_KEY),
    ("efmi", SPECTRUM_KEY),
];

pub static UPDATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static PENDING: AtomicBool = AtomicBool::new(false);
static WAITING_LOGGED: AtomicBool = AtomicBool::new(false);
static INSTALLING_NEW: AtomicBool = AtomicBool::new(false);
static WAKE: tokio::sync::Notify = tokio::sync::Notify::const_new();

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct PackageState {
    pub etag: Option<String>,
    pub latest_tag: Option<String>,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub signature: Option<String>,
    pub retry_after: Option<i64>,
    pub current: Option<KeptRelease>,
    pub previous: Option<KeptRelease>,
    pub held_tag: Option<String>,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct KeptRelease {
    pub tag: String,
    pub signature: String,
}

#[derive(Serialize, Deserialize, Default, Clone, Debug)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateState {
    pub packages: BTreeMap<String, PackageState>,
    pub integrity: BTreeMap<String, String>,
}

static STATE_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// Reads the update state file, treating a damaged file as empty.
fn load_state(root: &Path) -> Result<UpdateState, String> {
    let Some(stored) = super::super::system::fs_util::read_json_store(&root.join(STATE_FILE))? else {
        return Ok(UpdateState::default());
    };
    Ok(serde_json::from_value(stored).unwrap_or_else(|e| {
        log::warn!("xxmi: {STATE_FILE} could not be parsed ({e}), so it is read as empty");
        UpdateState::default()
    }))
}

// Reads the update state under the state lock.
fn current_state(root: &Path) -> Result<UpdateState, String> {
    let _guard = STATE_LOCK.lock();
    load_state(root)
}

// Writes the update state file atomically.
fn write_state(root: &Path, state: &UpdateState) -> Result<(), String> {
    let text = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    fs_util::write_atomic(&root.join(STATE_FILE), text.as_bytes())
}

// Reads, changes and saves the update state under the lock so concurrent writers lose nothing.
fn update_state(root: &Path, change: impl FnOnce(&mut UpdateState)) -> Result<(), String> {
    let _guard = STATE_LOCK.lock();
    let mut state = load_state(root)?;
    change(&mut state);
    write_state(root, &state)
}

// Changes one package's saved release check, logging rather than failing when it cannot be saved.
fn update_package(root: &Path, package: &str, change: impl FnOnce(&mut PackageState)) {
    if let Err(e) = update_state(root, |state| {
        change(state.packages.entry(package.to_string()).or_default())
    }) {
        log::warn!("xxmi: could not record the {package} release check: {e}");
    }
}

#[derive(Clone, Debug)]
pub struct Release {
    pub tag: String,
    pub asset_name: String,
    pub download_url: String,
    pub signature: Option<String>,
}

// Returns the current time in Unix seconds.
fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

// Returns the last release seen for a package, or nothing when none was saved.
fn cached_release(state: &PackageState) -> Option<Release> {
    Some(Release {
        tag: state.latest_tag.clone()?,
        asset_name: state.asset_name.clone()?,
        download_url: state.asset_url.clone()?,
        signature: state.signature.clone(),
    })
}

// Reads the publisher's base64 signature out of a release's notes, or nothing when absent.
pub fn parse_signature(body: &str) -> Option<String> {
    static PATTERN: std::sync::OnceLock<regex_lite::Regex> = std::sync::OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        regex_lite::Regex::new(
            r"(?m)^## Signature[\r\n]+- ((?:[A-Za-z0-9+/]{4})*(?:[A-Za-z0-9+/]{4}|[A-Za-z0-9+/]{3}=|[A-Za-z0-9+/]{2}==))\s*$",
        )
        .expect("signature pattern")
    });
    pattern
        .captures(body)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

// Reads a GitHub release's tag, package zip, download link and signature.
pub fn parse_release(package: &str, text: &str) -> Result<Release, String> {
    let json: Value = serde_json::from_str(text)
        .map_err(|e| format!("Invalid release JSON for {package}: {e}"))?;

    let tag = json
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("No tag_name in the latest {package} release"))?
        .to_string();

    let assets = json
        .get("assets")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("No assets in the latest {package} release"))?;

    let asset = assets
        .iter()
        .find(|a| {
            a.get("name")
                .and_then(Value::as_str)
                .map(|n| {
                    let lower = n.to_ascii_lowercase();
                    lower.ends_with(".zip") && lower.contains("package")
                })
                .unwrap_or(false)
        })
        .ok_or_else(|| format!("The latest {package} release has no package zip"))?;

    let asset_name = asset
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let download_url = asset
        .get("browser_download_url")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("The {package} package asset has no download URL"))?
        .to_string();
    let signature = json
        .get("body")
        .and_then(Value::as_str)
        .and_then(parse_signature);

    Ok(Release {
        tag,
        asset_name,
        download_url,
        signature,
    })
}

// Returns when GitHub allows release checks again, falling back to half an hour from now.
fn rate_limit_reset(headers: &reqwest::header::HeaderMap) -> i64 {
    if let Some(secs) = http::retry_after_secs(headers) {
        return now() + secs as i64;
    }
    headers
        .get("x-ratelimit-reset")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|reset| *reset > now())
        .unwrap_or_else(|| now() + RATE_LIMIT_FALLBACK_SECS)
}

// Asks GitHub for a package's latest release, using the cached one when unchanged or rate limited.
pub async fn check_package(root: &Path, package: &str) -> Result<Release, String> {
    let repo = repo_for(package).ok_or_else(|| format!("Unknown mod package \"{package}\""))?;
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");

    let entry = current_state(root)?
        .packages
        .remove(package)
        .unwrap_or_default();

    if let Some(until) = entry.retry_after.filter(|until| *until > now()) {
        if let Some(cached) = cached_release(&entry) {
            log::info!(
                "xxmi: GitHub is rate limited for {} more s, using the cached {package} release",
                until - now()
            );
            return Ok(cached);
        }
        return Err(format!(
            "GitHub is rate limiting release checks for another {} minutes.",
            ((until - now()) / 60).max(1)
        ));
    }

    let mut request = http::client()
        .get(&url)
        .header("Accept", "application/vnd.github+json");
    if let Some(etag) = entry.etag.as_deref().filter(|e| !e.is_empty()) {
        request = request.header(reqwest::header::IF_NONE_MATCH, etag);
    }
    let response = request
        .send()
        .await
        .map_err(|e| format!("Request error: {e}"))?;
    let status = response.status().as_u16();

    match status {
        304 => {
            update_package(root, package, |stored| stored.retry_after = None);
            cached_release(&entry).ok_or_else(|| format!("GitHub said the {package} release was unchanged, but nothing was cached."))
        }
        200 => {
            let etag = response
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let text = http::read_text_capped(response, &url, http::MAX_FEED_RESPONSE).await?;
            let release = parse_release(package, &text)?;
            update_package(root, package, |stored| {
                stored.etag = etag;
                stored.latest_tag = Some(release.tag.clone());
                stored.asset_name = Some(release.asset_name.clone());
                stored.asset_url = Some(release.download_url.clone());
                stored.signature = release.signature.clone();
                stored.retry_after = None;
            });
            log::info!(
                "xxmi: {package} {} resolves to asset \"{}\"",
                release.tag,
                release.asset_name
            );
            Ok(release)
        }
        403 | 429 => {
            let until = rate_limit_reset(response.headers());
            update_package(root, package, |stored| stored.retry_after = Some(until));
            let cached = cached_release(&entry);
            log::warn!(
                "xxmi: GitHub rate limited the {package} check (HTTP {status}), retrying after {} s",
                until - now()
            );
            cached.ok_or_else(|| {
                "GitHub is rate limiting release checks right now. Try again in a while.".to_string()
            })
        }
        other => Err(format!("HTTP {other} for {url}")),
    }
}

// Returns the publisher's public key for a package, or nothing for an unknown one.
pub fn public_key_for(package: &str) -> Option<&'static str> {
    PUBLIC_KEYS
        .iter()
        .find(|(key, _)| *key == package)
        .map(|(_, key)| *key)
}

// Checks a downloaded package against its publisher's signature.
pub fn verify_signature(package: &str, bytes: &[u8], signature: &str) -> Result<(), String> {
    let key_text = public_key_for(package)
        .ok_or_else(|| format!("Peebify has no publisher key for the {package} package."))?;
    verify_with_key(package, key_text, bytes, signature)
}

// Checks the bytes against a signature with the given publisher key.
fn verify_with_key(package: &str, key_text: &str, bytes: &[u8], signature: &str) -> Result<(), String> {
    use base64::Engine;
    use p384::ecdsa::signature::hazmat::PrehashVerifier;
    use p384::ecdsa::{Signature, VerifyingKey};
    use p384::pkcs8::DecodePublicKey;
    use sha2::{Digest, Sha256};

    let key_der = base64::engine::general_purpose::STANDARD
        .decode(key_text)
        .map_err(|e| format!("The {package} publisher key is malformed: {e}"))?;
    let key = VerifyingKey::from_public_key_der(&key_der)
        .map_err(|e| format!("The {package} publisher key could not be parsed: {e}"))?;
    let signature_der = base64::engine::general_purpose::STANDARD
        .decode(signature.trim())
        .map_err(|e| format!("The {package} release signature is malformed: {e}"))?;
    let signature = Signature::from_der(&signature_der)
        .map_err(|e| format!("The {package} release signature could not be parsed: {e}"))?;
    let digest = Sha256::digest(bytes);
    key.verify_prehash(&digest, &signature).map_err(|_| {
        format!(
            "The {package} package does not match its publisher's signature. \
             Peebify will not install it."
        )
    })
}

// Returns the SHA-256 hash of a file in hex.
pub fn file_sha256(path: &Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        match std::io::Read::read(&mut file, &mut buffer) {
            Ok(0) => break,
            Ok(read) => hasher.update(&buffer[..read]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(hex::encode(hasher.finalize()))
}

// Returns the hash of every core file on disk.
fn integrity_digests(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut pins = BTreeMap::new();
    for name in CORE_FILES {
        let digest = file_sha256(&root.join(name))
            .map_err(|e| format!("Could not read {name} to record its checksum: {e}"))?;
        pins.insert(name.to_string(), digest);
    }
    Ok(pins)
}

// Records the hashes of the core files as the trusted copy and returns them.
pub fn record_integrity(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let pins = integrity_digests(root)?;
    update_state(root, |state| state.integrity = pins.clone())?;
    Ok(pins)
}

#[derive(Debug)]
pub enum IntegrityError {
    Mismatch(String),
    Unrecorded(String),
    Unreadable(String),
}

impl IntegrityError {
    // Returns the message a player sees when the core files cannot be trusted or read.
    pub fn message(self) -> String {
        match self {
            IntegrityError::Mismatch(name) => format!(
                "{name} on disk still does not match the copy Peebify installed after a fresh install, so \
                 mods will not be loaded. Security software may be changing it. Allow the mod tools folder \
                 (shown under Mods > Setup) in it and launch again."
            ),
            IntegrityError::Unrecorded(name) => format!(
                "Peebify has no record of the {name} it installed, even after a fresh install, so mods will not be \
                 loaded. Launch again to retry."
            ),
            IntegrityError::Unreadable(message) => message,
        }
    }
}

// Checks the core files against their recorded hashes off the main thread.
pub(super) async fn verify_off_thread(root: &Path) -> Result<Result<BTreeMap<String, String>, IntegrityError>, String> {
    let root = root.to_path_buf();
    host::spawn_blocking(move || verify_integrity(&root))
        .await
        .map_err(|e| format!("Could not check the mod tools: {e}"))
}

// Checks the core files against their recorded hashes, refusing any file with no hash on record.
pub fn verify_integrity(root: &Path) -> Result<BTreeMap<String, String>, IntegrityError> {
    let _guard = STATE_LOCK.lock();
    let state = load_state(root).map_err(IntegrityError::Unreadable)?;
    let mut verified = BTreeMap::new();
    for name in CORE_FILES {
        let Some(recorded) = state.integrity.get(name) else {
            log::warn!("xxmi: {name} has no recorded checksum, so the copy on disk is not trusted");
            return Err(IntegrityError::Unrecorded(name.to_string()));
        };
        let digest = file_sha256(&root.join(name)).map_err(|e| {
            IntegrityError::Unreadable(format!("Could not read {name} before starting the mod loader: {e}"))
        })?;
        if *recorded != digest {
            log::error!("xxmi: {name} checksum mismatch, recorded {recorded}, found {digest}");
            return Err(IntegrityError::Mismatch(name.to_string()));
        }
        verified.insert(name.to_string(), digest);
    }
    Ok(verified)
}

// Downloads, verifies and unpacks a package into place, then records its version.
pub async fn install_package(
    root: &Path,
    package: &str,
    release: &Release,
    mut on_percent: impl FnMut(f64),
) -> Result<String, String> {
    let signature = release.signature.as_deref().ok_or_else(|| {
        format!(
            "The latest {package} release carries no publisher signature, so Peebify will not \
             install it."
        )
    })?;

    if !release.download_url.starts_with("https://") {
        return Err(format!(
            "The {package} release links to a download that is not HTTPS, so Peebify will not \
             install it."
        ));
    }

    std::fs::create_dir_all(root).map_err(|e| format!("Could not create {root:?}: {e}"))?;
    let staging = root.join(STAGING_DIR);
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("Could not create staging dir: {e}"))?;

    let archive_name = super::super::system::fs_util::sanitize_folder_name(&release.asset_name);
    let archive_name = if archive_name.to_ascii_lowercase().ends_with(".zip") {
        archive_name
    } else {
        format!("{package}-package.zip")
    };
    let archive = staging.join(archive_name);
    download_to(&release.download_url, &archive, |p| on_percent(p * 0.6)).await?;

    let checked = {
        let (archive, owned_package, signature) =
            (archive.clone(), package.to_string(), signature.to_string());
        host::spawn_blocking(move || {
            let bytes = std::fs::read(&archive).map_err(|e| {
                format!("Could not read the downloaded {owned_package} package: {e}")
            })?;
            verify_signature(&owned_package, &bytes, &signature)
        })
        .await
        .map_err(|e| format!("Could not check the downloaded {package} package: {e}"))?
    };
    checked.inspect_err(|_| {
        let _ = std::fs::remove_dir_all(&staging);
    })?;
    on_percent(62.0);

    unpack_package(root, package, &archive, &staging, &release.tag, &mut on_percent).await?;
    keep_archive(root, package, &archive, &release.tag, signature);
    let _ = std::fs::remove_dir_all(&staging);
    on_percent(100.0);
    log::info!(
        "xxmi: installed {package} {} into {} (signature verified)",
        release.tag,
        package_dir(root, package).display()
    );
    Ok(release.tag.clone())
}

// Unpacks a verified package zip into place, runs its install steps and records its version.
async fn unpack_package(
    root: &Path,
    package: &str,
    archive: &Path,
    staging: &Path,
    tag: &str,
    on_percent: &mut impl FnMut(f64),
) -> Result<(), String> {
    let extract_dir = staging.join("out");
    std::fs::create_dir_all(&extract_dir)
        .map_err(|e| format!("Could not create extract dir: {e}"))?;
    let seven_zip = resolve_7z_binary().await?;
    run_7z_extract(&seven_zip, &archive, &extract_dir, |p| {
        on_percent(62.0 + p * 0.33)
    })
    .await?;
    if let Some(link) = super::super::system::fs_util::find_link(&extract_dir) {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(format!(
            "The {package} package contains a link ({}), so Peebify will not install it.",
            link.display()
        ));
    }

    let source = unwrap_single_dir(&extract_dir);
    let destination = package_dir(root, package);
    std::fs::create_dir_all(&destination)
        .map_err(|e| format!("Could not create {}: {e}", destination.display()))?;
    let is_core = package == CORE_KEY;
    if !is_core {
        let ini = destination.join("d3dx.ini");
        if ini.is_file() {
            if let Err(e) = std::fs::copy(&ini, destination.join(D3DX_BACKUP)) {
                log::warn!("xxmi: could not back up {package}'s d3dx.ini before updating: {e}");
            }
        }
        run_update_commands(&xcmd_path(&source), "PreInstall", &destination);
    }
    {
        let (source, destination) = (source.clone(), destination.clone());
        let merged = host::spawn_blocking(move || merge_dir(&source, &destination))
            .await
            .map_err(|e| format!("Could not install the {package} package: {e}"))
            .and_then(|merged| merged);
        if let Err(e) = merged {
            if let Err(forget) = forget_version(root, package) {
                log::warn!("xxmi: could not mark {package} for a reinstall: {forget}");
            }
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    }
    if !is_core {
        run_update_commands(&xcmd_path(&destination), "PostInstall", &destination);
    }
    on_percent(98.0);
    let _ = std::fs::remove_dir_all(&extract_dir);

    if is_core {
        record_integrity(root)?;
    } else {
        disable_shaderfixes_extras(&destination);
    }
    record_version(root, package, tag)
}

// ------------ Rolling Back A Package ------------
// Each installed package zip is kept with its signature, and the one it replaced too, so a game's package can go back
// one version. The release left behind is then held until a newer one comes out.

const KEPT_DIR: &str = ".peebify-kept";

// Returns where a package's current or previous zip is kept.
fn kept_zip(root: &Path, package: &str, previous: bool) -> PathBuf {
    let which = if previous { "previous" } else { "current" };
    root.join(KEPT_DIR).join(format!("{package}-{which}.zip"))
}

// Keeps the zip just installed as the package's current one, moving the one before it to previous.
fn keep_archive(root: &Path, package: &str, archive: &Path, tag: &str, signature: &str) {
    let kept = (|| -> Result<Option<KeptRelease>, String> {
        std::fs::create_dir_all(root.join(KEPT_DIR)).map_err(|e| e.to_string())?;
        let stored = current_state(root)?.packages.remove(package).unwrap_or_default();
        let (current, previous) = (kept_zip(root, package, false), kept_zip(root, package, true));
        let mut moved = stored.previous.clone();
        if let Some(installed) = stored.current.filter(|kept| kept.tag != tag && current.is_file()) {
            std::fs::rename(&current, &previous).map_err(|e| e.to_string())?;
            moved = Some(installed);
        }
        std::fs::rename(archive, &current)
            .or_else(|_| std::fs::copy(archive, &current).map(|_| ()))
            .map_err(|e| e.to_string())?;
        Ok(moved)
    })();
    match kept {
        Ok(previous) => update_package(root, package, |stored| {
            stored.current = Some(KeptRelease { tag: tag.to_string(), signature: signature.to_string() });
            stored.previous = previous;
            stored.held_tag = None;
        }),
        Err(e) => log::warn!("xxmi: could not keep the {package} {tag} zip for a roll back: {e}"),
    }
}

// Returns the version a package can go back to, when its kept zip is on disk.
pub fn previous_version(root: &Path, package: &str) -> Option<String> {
    let stored = current_state(root).ok()?.packages.remove(package)?;
    stored.previous.filter(|_| kept_zip(root, package, true).is_file()).map(|kept| kept.tag)
}

// Puts a game's package back to the version before its last update and holds the newer one back.
pub(in crate::backend) async fn roll_back_tools(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match crate::backend::resolve_profile(app, crate::backend::arg_str(args, 0)) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let Some(variant) = game_profiles::mod_variant(profile) else {
        return Ok(crate::backend::err_response("This game has no mod tools to roll back."));
    };
    if toolchain_in_use(app) {
        return Ok(crate::backend::err_response("Close the modded game before rolling back the mod tools."));
    }
    let root = current_root(app);
    let _update = UPDATE_LOCK.lock().await;
    let Some(_guard) = try_lock_variant(variant) else {
        return Ok(crate::backend::err_response("The mod tools are being updated. Try again in a moment."));
    };
    match roll_back_package(&root, variant).await {
        Ok(tag) => {
            if let Err(e) = finish_variant(&root, variant, false).await {
                log::warn!("xxmi: could not finish setting up {variant} after the roll back: {e}");
            }
            let _ = app.emit("mods-status-changed", json!({}));
            Ok(crate::backend::ok_with(json!({ "version": tag })))
        }
        Err(e) => {
            log::warn!("xxmi: could not roll {variant} back: {e}");
            Ok(crate::backend::err_response(e))
        }
    }
}

// Installs a package's previous zip again after checking its signature, swapping the kept zips round.
async fn roll_back_package(root: &Path, package: &str) -> Result<String, String> {
    let stored = current_state(root)?.packages.remove(package).unwrap_or_default();
    let (current_zip, previous_zip) = (kept_zip(root, package, false), kept_zip(root, package, true));
    let previous = stored
        .previous
        .filter(|_| previous_zip.is_file())
        .ok_or("There's no earlier version of the mod tools to go back to.")?;
    let staging = root.join(STAGING_DIR);
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| format!("Could not create staging dir: {e}"))?;
    let archive = staging.join(format!("{package}-package.zip"));
    let checked = {
        let (source, copy, owned, signature) =
            (previous_zip.clone(), archive.clone(), package.to_string(), previous.signature.clone());
        host::spawn_blocking(move || {
            std::fs::copy(&source, &copy).map_err(|e| format!("Could not read the kept {owned} zip: {e}"))?;
            let bytes = std::fs::read(&copy).map_err(|e| format!("Could not read the kept {owned} zip: {e}"))?;
            verify_signature(&owned, &bytes, &signature)
        })
        .await
        .map_err(|e| format!("Could not check the kept {package} zip: {e}"))
        .and_then(|checked| checked)
    };
    if let Err(e) = checked {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    unpack_package(root, package, &archive, &staging, &previous.tag, &mut |_| {}).await?;
    let _ = std::fs::remove_dir_all(&staging);

    let left = stored.current.clone();
    let swap = root.join(KEPT_DIR).join(format!("{package}-swap.zip"));
    let swapped = std::fs::rename(&current_zip, &swap)
        .and_then(|()| std::fs::rename(&previous_zip, &current_zip))
        .and_then(|()| std::fs::rename(&swap, &previous_zip));
    if let Err(e) = swapped {
        log::warn!("xxmi: the kept {package} zips could not be swapped round ({e})");
    }
    update_package(root, package, |stored| {
        stored.held_tag = left.as_ref().map(|kept| kept.tag.clone());
        stored.previous = left;
        stored.current = Some(previous.clone());
    });
    log::info!("xxmi: rolled {package} back to {} (signature verified)", previous.tag);
    Ok(previous.tag)
}

// Tells whether a release is the one a roll back left, which the updater then leaves alone.
fn is_held(root: &Path, package: &str, release: &Release) -> bool {
    current_state(root)
        .ok()
        .and_then(|mut state| state.packages.remove(package))
        .and_then(|stored| stored.held_tag)
        .is_some_and(|held| held == release.tag)
}

// Tells whether the background updater is installing a package that was missing.
pub fn installing() -> bool {
    INSTALLING_NEW.load(Ordering::SeqCst)
}

// Returns the mod tools folder from the current settings.
fn current_root(app: &App) -> PathBuf {
    let state = app.backend();
    root(&state.config, &state.user_data)
}

struct InstallingGuard(App);

impl InstallingGuard {
    // Marks a first install as running and tells the page.
    fn start(app: &App) -> Self {
        INSTALLING_NEW.store(true, Ordering::SeqCst);
        let _ = app.emit("mods-status-changed", json!({}));
        Self(app.clone())
    }
}

impl Drop for InstallingGuard {
    // Clears the first install mark and tells the page.
    fn drop(&mut self) {
        INSTALLING_NEW.store(false, Ordering::SeqCst);
        let _ = self.0.emit("mods-status-changed", json!({}));
    }
}

// Starts the background loop that checks for mod tools updates while mods are on.
pub fn start_background(app: &App) {
    let app = app.clone();
    host::spawn(async move {
        let mut next: Option<(Instant, PathBuf)> = None;
        let mut was_on = false;
        loop {
            let on = super::master_enabled(&app);
            let root = current_root(&app);
            let due = !was_on
                || next
                    .as_ref()
                    .is_none_or(|(at, planned_for)| Instant::now() >= *at || *planned_for != root);
            if on && due {
                let wait = match run_once(&app).await {
                    Ok(true) => Some(CHECK_INTERVAL),
                    Ok(false) => Some(RETRY_INTERVAL),
                    Err(e) if e == OFFLINE => None,
                    Err(e) => {
                        log::warn!("xxmi: background update check skipped: {e}");
                        Some(CHECK_INTERVAL)
                    }
                };
                if let Some(wait) = wait {
                    next = Some((Instant::now() + wait, root));
                }
            }
            was_on = on;
            let wait = match &next {
                Some((at, _)) if on => at.saturating_duration_since(Instant::now()).min(RETRY_INTERVAL),
                _ => RETRY_INTERVAL,
            };
            let _ = tokio::time::timeout(wait, WAKE.notified()).await;
        }
    });
}

// Wakes the background updater to check again right away.
pub fn wake() {
    WAKE.notify_one();
}

// Tells whether any running game has mods turned on.
fn modded_game_active(app: &App) -> bool {
    let state = app.backend();
    game_profiles::GAME_IDS.iter().any(|&id| {
        state.game.is_game_active_id(id) && super::active_for(app, id, game_profiles::profile(id))
    })
}

// Tells whether a modded game or the loader is using the mod tools right now.
fn toolchain_in_use(app: &App) -> bool {
    modded_game_active(app) || loader_active()
}

// Runs an update that was held back once the modded game closes.
pub fn on_game_stopped(app: &App) {
    if !PENDING.swap(false, Ordering::SeqCst) {
        return;
    }
    let app = app.clone();
    host::spawn(async move {
        if let Err(e) = run_once(&app).await {
            log::warn!("xxmi: deferred update check skipped: {e}");
        }
    });
}

// Lists the game packages the updater looks after: those of games with mods on, and missing ones of listed games.
fn tended_variants(app: &App, root: &Path) -> Vec<&'static str> {
    let config = &app.backend().config;
    let visible = config.get("library.visible");
    let wanted = |variant: &str| {
        game_profiles::GAME_IDS.iter().any(|id| {
            game_profiles::mod_variant(game_profiles::profile(id)) == Some(variant)
                && (config.get(&format!("games.{id}.modsEnabled")) == Value::Bool(true)
                    || (game_profiles::listed(id, &visible) && !package_looks_installed(root, variant)))
        })
    };
    supported_variants().into_iter().filter(|variant| wanted(variant)).collect()
}

// Tells whether the installed package matches the given release.
fn is_current(root: &Path, package: &str, release: &Release) -> bool {
    package_looks_installed(root, package)
        && installed_versions(root).get(package) == Some(&release.tag)
}

// Checks and installs every package update, holding them back while a modded game runs.
async fn run_once(app: &App) -> Result<bool, String> {
    if !super::master_enabled(app) {
        return Ok(true);
    }
    if !http::is_online_cached() {
        return Err(OFFLINE.to_string());
    }
    let root = current_root(app);
    let mut packages = vec![CORE_KEY];
    packages.extend(tended_variants(app, &root));

    let missing = packages.iter().any(|p| !package_looks_installed(&root, p));
    let _installing = missing.then(|| InstallingGuard::start(app));

    let mut complete = true;
    let mut core_changed = false;
    for package in packages {
        let release = match check_package(&root, package).await {
            Ok(release) => release,
            Err(e) => {
                log::warn!("xxmi: could not check {package} for updates: {e}");
                complete = false;
                continue;
            }
        };
        if is_current(&root, package, &release) || is_held(&root, package, &release) {
            continue;
        }
        let _update = UPDATE_LOCK.lock().await;
        if is_current(&root, package, &release) {
            continue;
        }
        if toolchain_in_use(app) {
            PENDING.store(true, Ordering::SeqCst);
            if !WAITING_LOGGED.swap(true, Ordering::SeqCst) {
                log::info!("xxmi: {package} {} is ready, installing once no game is running", release.tag);
            }
            break;
        }
        let Some(_guard) = try_lock_variant(package) else {
            continue;
        };
        let tag = match install_package(&root, package, &release, |_| {}).await {
            Ok(tag) => tag,
            Err(e) => {
                log::warn!("xxmi: background install of {package} failed: {e}");
                complete = false;
                continue;
            }
        };
        log::info!("xxmi: background update installed {package} {tag}");
        WAITING_LOGGED.store(false, Ordering::SeqCst);
        if package == CORE_KEY {
            core_changed = true;
        } else if let Err(e) = finish_variant(&root, package, core_changed).await {
            log::warn!("xxmi: could not finish setting up {package}: {e}");
        }
        let _ = app.emit("mods-status-changed", json!({}));
    }
    Ok(complete)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::mods::xxmi::tests::scratch;
    use crate::backend::mods::xxmi::{CORE_FILES, LOADER_DLL};

    use super::*;

    // ------------ Install And Update Tests ------------

    fn install_core(root: &Path) {
        for name in CORE_FILES {
            std::fs::write(root.join(name), b"MZ").unwrap();
        }
    }

    #[test]
    fn the_launch_key_is_commented_out_rather_than_left_empty() {
        let original = "[Loader]\nloader = 3dmloader.exe\nlaunch = Game.exe\nrequire_admin = 1\n";
        let managed = vec![
            (
                "Loader".to_string(),
                "loader".to_string(),
                IniEntry::Set(EXE_NAME.to_string()),
            ),
            ("Loader".to_string(), "launch".to_string(), IniEntry::Unset),
        ];
        let out = rewrite_ini(original, &managed);
        assert!(out.contains(";launch = Game.exe"), "{out}");
        assert!(!out.lines().any(|l| l.trim() == "launch ="), "{out}");
        assert!(out.contains(&format!("loader = {EXE_NAME}")), "{out}");
    }

    #[test]
    fn exclude_recursive_keeps_the_other_patterns() {
        let original = "[Include]\ninclude_recursive = Mods\nexclude_recursive = desktop.ini\n\n[Hunting]\nhunting = 0\n";
        let managed = vec![(
            "Include".to_string(),
            "exclude_recursive".to_string(),
            IniEntry::EnsureLine("DISABLED*".to_string()),
        )];
        let out = rewrite_ini(original, &managed);
        assert!(out.contains("exclude_recursive = desktop.ini"), "{out}");
        assert!(out.contains("exclude_recursive = DISABLED*"), "{out}");
        let again = rewrite_ini(&out, &managed);
        assert_eq!(again, out);
        assert_eq!(out.matches("DISABLED*").count(), 1);
    }

    #[test]
    fn entries_with_line_breaks_or_brackets_are_never_written() {
        let original = "[Hunting]\nhunting = 0\n";
        let managed = vec![
            (
                "Hunting".to_string(),
                "reload_fixes".to_string(),
                IniEntry::Set("no_modifiers VK_F10\r\n[System]\nproxy_d3d11 = x.dll".to_string()),
            ),
            (
                "System]\n[Loader".to_string(),
                "launch".to_string(),
                IniEntry::Set("x.exe".to_string()),
            ),
            (
                "Hunting".to_string(),
                "hunting".to_string(),
                IniEntry::Set("2".to_string()),
            ),
        ];
        let out = rewrite_ini(original, &managed);
        assert_eq!(out, "[Hunting]\nhunting = 2\n");
    }

    #[test]
    fn defaults_lose_to_user_overrides_and_managed_keys() {
        let dir = scratch("ini");
        let variant = dir.join("zzmi");
        std::fs::write(
            variant.join("d3dx.ini"),
            "[Loader]\ntarget = Game.exe\nloader = XXMI Launcher.exe\nrequire_admin = true\n\n[Rendering]\ntexture_hash = 0\n\n[Logging]\nshow_warnings = 1\n",
        )
        .unwrap();
        apply_managed_ini(
            &variant,
            &IniOptions {
                target: "Real.exe".into(),
                hunting_mode: HUNTING_KEYBINDS_ONLY,
                reload_key: DEFAULT_RELOAD_KEY.into(),
                defaults: vec![
                    ("Rendering".into(), "texture_hash".into(), "1".into()),
                    ("Logging".into(), "show_warnings".into(), "0".into()),
                    ("Loader".into(), "target".into(), "Ignored.exe".into()),
                ],
                screen: Some((2560, 1440)),
            },
            &[("Logging".into(), "show_warnings".into(), "1".into())],
        )
        .unwrap();
        let out = std::fs::read_to_string(variant.join("d3dx.ini")).unwrap();
        assert!(out.contains("target = Real.exe"), "{out}");
        assert!(out.contains("texture_hash = 1"), "{out}");
        assert!(out.contains("show_warnings = 1"), "{out}");
        assert!(out.contains("screen_width = 2560"), "{out}");
        assert!(out.contains(&format!("loader = {EXE_NAME}")), "{out}");
        assert!(out.contains("require_admin = true"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn updates_merge_into_shaderfixes_without_dropping_extra_files() {
        let root = scratch("merge");
        let source = root.join("pkg");
        std::fs::create_dir_all(source.join("ShaderFixes")).unwrap();
        std::fs::create_dir_all(source.join("Mods")).unwrap();
        std::fs::write(source.join("ShaderFixes").join("fix.ini"), "new").unwrap();
        std::fs::write(source.join("d3dx.ini"), "[Loader]").unwrap();
        let destination = root.join("zzmi");
        std::fs::create_dir_all(destination.join("ShaderFixes")).unwrap();
        std::fs::create_dir_all(destination.join("Mods")).unwrap();
        std::fs::write(destination.join("ShaderFixes").join("fix.ini"), "old").unwrap();
        std::fs::write(destination.join("ShaderFixes").join("dump.txt"), "mine").unwrap();
        merge_dir(&source, &destination).unwrap();
        assert!(destination.join("d3dx.ini").is_file());
        let fix = std::fs::read_to_string(destination.join("ShaderFixes").join("fix.ini")).unwrap();
        assert_eq!(fix, "new");
        assert!(destination.join("ShaderFixes").join("dump.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn update_commands_follow_xxmi_path_rules() {
        let dir = Path::new("X");
        assert_eq!(
            xcmd_delete_target(dir, "Core\\GIMI\\old.ini").unwrap(),
            dir.join("Core").join("GIMI").join("old.ini")
        );
        assert_eq!(
            xcmd_delete_target(dir, "../ShaderFixes/./x.txt").unwrap(),
            dir.join("ShaderFixes").join("x.txt")
        );
        assert!(xcmd_delete_target(dir, "Core").is_err());
        assert!(xcmd_delete_target(dir, "Mods/a").is_err());
        assert!(xcmd_delete_target(dir, "C:\\Windows\\x").is_err());
        assert!(xcmd_delete_target(dir, "").is_err());
        let text = "[PreInstall]\ndelete = Core/a.ini\n; delete = Core/b.ini\n[PostInstall]\ndelete = ShaderFixes/c.ini\nrun = x\n";
        assert_eq!(
            xcmd_commands(text, "PreInstall"),
            vec![("delete".to_string(), "Core/a.ini".to_string())]
        );
        assert_eq!(xcmd_commands(text, "postinstall").len(), 2);
    }

    #[test]
    fn update_commands_delete_inside_the_package_only() {
        let root = scratch("xcmd");
        let variant = root.join("zzmi");
        std::fs::create_dir_all(variant.join("Core").join("Old")).unwrap();
        std::fs::write(variant.join("Core").join("Old").join("a.ini"), "x").unwrap();
        std::fs::write(variant.join("Core").join("keep.ini"), "x").unwrap();
        std::fs::write(
            xcmd_path(&variant),
            "[PostInstall]\ndelete = Core\\Old\ndelete = Core\ndelete = ..\\..\\zzmi\\d3dx.ini\n",
        )
        .unwrap();
        assert_eq!(run_update_commands(&xcmd_path(&variant), "PostInstall", &variant), 1);
        assert!(!variant.join("Core").join("Old").exists());
        assert!(variant.join("Core").join("keep.ini").exists());
        assert!(variant.join("d3dx.ini").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_variant_copy_with_the_same_size_and_time_is_still_replaced() {
        let dir = scratch("relink");
        install_core(&dir);
        link_core_libs(&dir, "zzmi", false).unwrap();
        let copy = dir.join("zzmi").join("d3d11.dll");
        let modified = std::fs::metadata(&copy).unwrap().modified().unwrap();
        std::fs::write(&copy, b"XX").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&copy)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        link_core_libs(&dir, "zzmi", false).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"MZ");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_entries_never_replace_an_existing_value() {
        let original = "[Input] ; keys\ntoggle_input = no_modifiers VK_F9\n";
        let managed = vec![
            ("Input".to_string(), "toggle_input".to_string(), IniEntry::Default(DEFAULT_TOGGLE_INPUT.into())),
            ("Input".to_string(), "input".to_string(), IniEntry::Set("1".into())),
        ];
        assert_eq!(
            rewrite_ini(original, &managed),
            "[Input] ; keys\ntoggle_input = no_modifiers VK_F9\ninput = 1\n"
        );
        let added = rewrite_ini("[Loader]\n", &managed[..1]);
        assert_eq!(added, format!("[Loader]\n\n[Input]\ntoggle_input = {DEFAULT_TOGGLE_INPUT}\n"));
    }

    #[test]
    fn new_loader_defaults_are_written_and_user_choices_win() {
        let dir = scratch("loader-defaults");
        let variant = dir.join("zzmi");
        apply_managed_ini(
            &variant,
            &IniOptions {
                target: "Game.exe".into(),
                hunting_mode: HUNTING_KEYBINDS_ONLY,
                reload_key: DEFAULT_RELOAD_KEY.into(),
                defaults: Vec::new(),
                screen: None,
            },
            &[("Logging".into(), "log_level".into(), "debug".into())],
        )
        .unwrap();
        let out = std::fs::read_to_string(variant.join("d3dx.ini")).unwrap();
        assert!(out.contains("clear_unknown_settings = 1"), "{out}");
        assert!(out.contains("input_disable_mode = mods"), "{out}");
        assert!(out.contains(&format!("toggle_input = {DEFAULT_TOGGLE_INPUT}")), "{out}");
        assert!(out.contains("log_level = debug"), "{out}");
        assert!(!out.contains("log_level = disabled"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prelaunch_commands_clear_stale_shader_files() {
        let dir = scratch("prelaunch");
        let variant = dir.join("zzmi");
        std::fs::create_dir_all(variant.join("Core")).unwrap();
        std::fs::create_dir_all(variant.join("ShaderFixes")).unwrap();
        std::fs::write(variant.join("ShaderFixes").join("old-vs_replace.bin"), b"x").unwrap();
        std::fs::write(
            xcmd_path(&variant),
            "[PreInstall]\n[PreLaunch]\ndelete = ShaderFixes\\old-vs_replace.bin\n",
        )
        .unwrap();
        assert_eq!(run_update_commands(&xcmd_path(&variant), "PreLaunch", &variant), 1);
        assert!(!variant.join("ShaderFixes").join("old-vs_replace.bin").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------ Mod Tools Updates Tests ------------

    #[test]
    fn a_signature_is_read_out_of_the_release_notes() {
        let body = "Some notes\r\n\r\n## Signature\r\n- MEUCIQDabc+/==\r\n\r\nmore";
        assert_eq!(parse_signature(body), None);
        let body = "## Signature\n- MEUCIQDa\n";
        assert_eq!(parse_signature(body).as_deref(), Some("MEUCIQDa"));
        let body = "## Signature\r\n- MEUCIQDabcd=\r\n";
        assert_eq!(parse_signature(body).as_deref(), Some("MEUCIQDabcd="));
    }

    #[test]
    fn a_release_needs_a_package_zip_and_keeps_its_signature() {
        let text = r###"{"tag_name":"v1.2.3","body":"## Signature\n- AAAA\n","assets":[{"name":"XXMI-PACKAGE-v1.2.3.zip","browser_download_url":"https://x/y.zip"}]}"###;
        let release = parse_release("xxmi", text).unwrap();
        assert_eq!(release.tag, "v1.2.3");
        assert_eq!(release.asset_name, "XXMI-PACKAGE-v1.2.3.zip");
        assert_eq!(release.signature.as_deref(), Some("AAAA"));
        let text = r#"{"tag_name":"v1","body":"","assets":[{"name":"notes.txt","browser_download_url":"u"}]}"#;
        assert!(parse_release("xxmi", text).is_err());
    }

    #[test]
    fn every_package_has_a_publisher_key_that_parses() {
        use base64::Engine;
        use p384::ecdsa::VerifyingKey;
        use p384::pkcs8::DecodePublicKey;
        for (package, key) in PUBLIC_KEYS {
            let der = base64::engine::general_purpose::STANDARD.decode(key).unwrap();
            assert!(VerifyingKey::from_public_key_der(&der).is_ok(), "{package}");
        }
    }

    #[test]
    fn a_bad_signature_is_refused() {
        let bogus = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            [0x30u8, 0x06, 0x02, 0x01, 0x01, 0x02, 0x01, 0x01],
        );
        assert!(verify_signature("xxmi", b"hello", &bogus).is_err());
        assert!(verify_signature("xxmi", b"hello", "not base64!").is_err());
    }

    fn empty_scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-xxmi-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_missing_pin_and_a_changed_file_are_both_refused() {
        let dir = empty_scratch("pins");
        for name in CORE_FILES {
            std::fs::write(dir.join(name), name.as_bytes()).unwrap();
        }
        let mut state = UpdateState::default();
        for name in [LOADER_DLL, "d3d11.dll"] {
            state
                .integrity
                .insert(name.to_string(), file_sha256(&dir.join(name)).unwrap());
        }
        write_state(&dir, &state).unwrap();
        let refused = verify_integrity(&dir);
        assert!(matches!(refused, Err(IntegrityError::Unrecorded(name)) if name == "d3dcompiler_47.dll"));
        assert!(!current_state(&dir).unwrap().integrity.contains_key("d3dcompiler_47.dll"));
        let blank = empty_scratch("no-pins");
        assert!(matches!(verify_integrity(&blank), Err(IntegrityError::Unrecorded(_))));
        let _ = std::fs::remove_dir_all(&blank);
        record_integrity(&dir).unwrap();
        let verified = verify_integrity(&dir).unwrap();
        for name in CORE_FILES {
            assert_eq!(verified[name], file_sha256(&dir.join(name)).unwrap());
        }
        std::fs::write(dir.join("d3dcompiler_47.dll"), b"swapped").unwrap();
        assert!(verify_integrity(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_state_file_reads_as_empty() {
        let dir = empty_scratch("torn");
        std::fs::write(dir.join(STATE_FILE), "{\"packages\":{\"xx").unwrap();
        assert!(current_state(&dir).unwrap().packages.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_state_file_that_cannot_be_read_is_left_alone() {
        let dir = empty_scratch("blocked");
        for name in CORE_FILES {
            std::fs::write(dir.join(name), name.as_bytes()).unwrap();
        }
        std::fs::create_dir_all(dir.join(STATE_FILE)).unwrap();
        let recorded = record_integrity(&dir);
        let still_there = dir.join(STATE_FILE).is_dir();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(recorded.is_err());
        assert!(still_there);
    }

    #[test]
    fn a_release_check_keeps_pins_recorded_while_it_ran() {
        let dir = empty_scratch("pin-race");
        for name in CORE_FILES {
            std::fs::write(dir.join(name), name.as_bytes()).unwrap();
        }
        let mut stale = UpdateState::default();
        stale.integrity.insert("d3d11.dll".into(), "00".into());
        stale.packages.insert(
            "xxmi".into(),
            PackageState {
                etag: Some("\"abc\"".into()),
                ..Default::default()
            },
        );
        write_state(&dir, &stale).unwrap();

        let entry = current_state(&dir).unwrap().packages.remove("xxmi").unwrap();
        let pins = record_integrity(&dir).unwrap();
        update_package(&dir, "xxmi", |stored| stored.latest_tag = Some("v2".into()));
        let after = current_state(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(entry.etag.as_deref(), Some("\"abc\""));
        assert_eq!(after.integrity, pins);
        assert_eq!(after.packages["xxmi"].latest_tag.as_deref(), Some("v2"));
        assert_eq!(after.packages["xxmi"].etag.as_deref(), Some("\"abc\""));
    }

    #[test]
    fn concurrent_state_writers_lose_nothing() {
        let dir = empty_scratch("writers");
        for name in CORE_FILES {
            std::fs::write(dir.join(name), name.as_bytes()).unwrap();
        }
        let packages: Vec<String> = (0..8).map(|i| format!("pkg{i}")).collect();
        std::thread::scope(|scope| {
            for package in &packages {
                let dir = &dir;
                scope.spawn(move || {
                    for round in 0..5 {
                        update_package(dir, package, |stored| stored.retry_after = Some(round));
                    }
                });
            }
            scope.spawn(|| {
                for _ in 0..5 {
                    record_integrity(&dir).unwrap();
                    verify_integrity(&dir).unwrap();
                }
            });
        });
        let state = current_state(&dir).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(state.integrity.len(), CORE_FILES.len());
        for package in &packages {
            assert_eq!(state.packages[package].retry_after, Some(4), "{package}");
        }
    }

    #[test]
    fn a_pinned_publisher_signature_still_verifies() {
        let key = "MHYwEAYHKoZIzj0CAQYFK4EEACIDYgAEcszeM3U3YiReAV2pLkj6AoSVUi3EI1bH499R3PVqXhnedCrNOhn3mvNy3JcF9WDYV7kFEaBAasE3vmG2lZnOTIbBxTEK7cxP8LBKvJOuXGPRXkoBV89q57pfrIXn3mZi";
        let sig = "MGYCMQDDJeBNaUthhNxgQeHTZNF4sG7Su4LXw0kifkTE8koTy6FVoxfhqaoM/6hBb3w8WKkCMQCnUcUcckgCdy2g8pz2+l4e/7TxTgleQHEVReI660bVqm80AnqFfR5WXQwikLYG03Y=";
        assert!(verify_with_key("xxmi", key, b"peebify-xxmi-kat", sig).is_ok());
        assert!(verify_with_key("xxmi", key, b"peebify-xxmi-kaT", sig).is_err());
    }
}
