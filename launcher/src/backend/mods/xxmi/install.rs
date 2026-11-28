// ------------ Install And Update ------------
// Makes sure the core and a game's package are present and current, downloading and
// unpacking them under a per-package lock so two installs never collide.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use parking_lot::Mutex;
use peebify_helpers::mods::EXE_NAME;
use serde_json::Value;

use crate::backend::{library::game_profiles, system::{fs_util, host, http}};
use super::tools::{check_package, file_sha256, install_package};
use super::{
    core_installed, ini_text_is_safe, installed_versions, is_known_variant, mods_dir, sanitize_stored, variant_dir, CORE_KEY, CORE_LIBS,
    COPY_RETRIES, PRESERVE_ON_UPDATE, SHADERFIXES_EXTRAS, XCMD_FILE, XCMD_ROOTS,
};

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

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::scratch;
    use super::super::CORE_FILES;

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
}
