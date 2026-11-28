// ------------ Uninstall ------------
// What an uninstall removes (sparing anything not ours, Steam libraries and the captures folder), the second stage
// run from a temp copy of setup, and its last steps: the device id, the startup entry and the self delete.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::consts;
use crate::ilog::ilog;
use crate::msg::{status, warn, EngineError, EventSink};
use crate::paths;
use crate::swap;
use crate::win;
use super::{band, release_install_dir, webview_profile, InstallManifest};

// ------------ Uninstall Helpers ------------
// Uninstall starts here. These work out what to remove: the launcher files, installed games, settings and cache,
// always sparing anything that is not ours, anything in Steam libraries and the captures folder.
#[derive(Debug, Clone)]
pub struct UninstallOptions {
    pub install_dir: PathBuf,
    pub remove_data: bool,
    pub remove_games: bool,
}

// Reads the launcher's saved settings, or nothing when they are missing or unreadable.
fn read_launcher_config() -> Option<serde_json::Value> {
    let path = consts::user_data_dir()?.join("launcher-config.json");
    let bytes = std::fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

// Returns the game folders the launcher's settings list.
fn configured_game_paths(config: Option<&serde_json::Value>) -> Vec<PathBuf> {
    config
        .and_then(|json| json.get("games"))
        .and_then(|games| games.as_object())
        .map(|games| {
            games
                .values()
                .filter_map(|game| game.get("gamePath").and_then(|p| p.as_str()))
                .map(|path| PathBuf::from(path.trim()))
                .collect()
        })
        .unwrap_or_default()
}

// Returns a folder set under the behavior settings, or nothing when it is unset or blank.
fn configured_behavior_folder(config: Option<&serde_json::Value>, key: &str) -> Option<PathBuf> {
    config?
        .get("behavior")?
        .get(key)?
        .as_str()
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

// Returns the folder the overlay saves captures to, when one is set.
fn configured_capture_folder(config: Option<&serde_json::Value>) -> Option<PathBuf> {
    configured_behavior_folder(config, "overlayCaptureFolder")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameDirVerdict {
    Removable,
    Steam,
    Guarded,
}

// Tells whether a game folder may be deleted, is managed by Steam, or is too risky to touch.
pub fn game_dir_verdict(dir: &Path) -> GameDirVerdict {
    if !paths::safe_to_remove_game_dir(dir) {
        GameDirVerdict::Guarded
    } else if paths::in_steam_library(dir) {
        GameDirVerdict::Steam
    } else {
        GameDirVerdict::Removable
    }
}

// Returns the progress line shown while one game folder is being removed.
fn game_removal_phase(game_dir: &Path) -> String {
    let name = game_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| game_dir.display().to_string());
    format!("Removing {name}…")
}

// Returns the installed game folders, read from the launcher's settings and its games folder.
pub fn installed_game_dirs(install_dir: &Path) -> Vec<PathBuf> {
    game_dirs_from(install_dir, read_launcher_config().as_ref())
}

// Lists existing game folders from the settings and the games folder, each once.
fn game_dirs_from(install_dir: &Path, config: Option<&serde_json::Value>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut push = |dir: PathBuf| {
        if !dir.as_os_str().is_empty()
            && dir.is_dir()
            && !dirs.iter().any(|existing| existing == &dir)
        {
            dirs.push(dir);
        }
    };

    for path in configured_game_paths(config) {
        push(path);
    }

    if let Ok(entries) = std::fs::read_dir(install_dir.join(consts::GAMES_DIR_NAME)) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                push(entry.path());
            }
        }
    }
    dirs
}

// Adds up the size of every file under a folder, skipping parts it cannot read.
pub fn dir_size(dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            match entry.metadata() {
                Ok(meta) if meta.is_dir() => stack.push(entry.path()),
                Ok(meta) => total = total.saturating_add(meta.len()),
                Err(_) => {}
            }
        }
    }
    total
}

// Returns a lowercase backslash form of a path so paths can be compared as text.
pub(super) fn sweep_key(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_lowercase()
}

// Tells whether a path key equals a folder key or lies inside that folder.
fn is_same_or_inside(key: &str, ancestor: &str) -> bool {
    key.strip_prefix(ancestor)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

// Deletes everything in a folder except the kept paths, returning what could not be removed.
pub(super) fn remove_dir_contents_keeping(dir: &Path, keep: &[PathBuf]) -> Vec<PathBuf> {
    let keep: Vec<String> = keep.iter().map(|path| sweep_key(path)).collect();
    let dir_key = sweep_key(dir);
    let mut leftovers = Vec::new();
    if keep.iter().any(|kept| is_same_or_inside(&dir_key, kept)) {
        return leftovers;
    }
    sweep_keeping(dir, &keep, &mut leftovers);
    leftovers
}

// Walks a folder deleting entries, stepping into folders that hold kept paths and sparing those.
fn sweep_keeping(dir: &Path, keep: &[String], leftovers: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let key = sweep_key(&path);
        if keep.contains(&key) {
            continue;
        }
        if keep.iter().any(|kept| is_same_or_inside(kept, &key)) {
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                sweep_keeping(&path, keep, leftovers);
            }
            continue;
        }
        let result = win::remove_quietly(|| {
            if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            }
        });
        if let Err(e) = result {
            ilog!("sweep: could not remove {} ({e})", path.display());
            leftovers.push(path);
        }
    }
}

// Warns the user about items that are still on disk after a sweep, if any.
fn report_leftovers(sink: &EventSink, dir: &Path, leftovers: &[PathBuf]) {
    let leftovers: Vec<&PathBuf> = leftovers.iter().filter(|path| path.exists()).collect();
    if leftovers.is_empty() {
        return;
    }
    ilog!(
        "uninstall: {} item(s) in {} could not be removed",
        leftovers.len(),
        dir.display()
    );
    warn(
        sink,
        format!(
            "Setup could not remove {} item(s) from {}. Close any program using them and delete them by hand.",
            leftovers.len(),
            dir.display()
        ),
    );
}

// Returns a path rewritten under the given root when it lies inside it, else nothing.
fn rebase_inside(root: &Path, path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let path = paths::normalize_install_dir(path);
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = path.as_path();
    loop {
        if paths::same_path(cur, root) {
            return Some(
                tail.iter()
                    .rev()
                    .fold(root.to_path_buf(), |acc, part| acc.join(part)),
            );
        }
        tail.push(cur.file_name()?.to_os_string());
        cur = cur.parent()?;
    }
}

// Returns the existing candidates that lie inside the root, each once, for a keep list.
pub(super) fn keep_inside(root: &Path, candidates: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut keep: Vec<PathBuf> = Vec::new();
    for candidate in candidates {
        if !candidate.exists() {
            continue;
        }
        let Some(inside) = rebase_inside(root, &candidate) else {
            continue;
        };
        if !keep.iter().any(|kept| sweep_key(kept) == sweep_key(&inside)) {
            keep.push(inside);
        }
    }
    keep
}

// Lists what must survive in the install folder: games, mods and captures as the options say.
pub(super) fn owned_dir_keep_list(
    dir: &Path,
    opts: &UninstallOptions,
    config: Option<&serde_json::Value>,
) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if !opts.remove_games {
        candidates.push(dir.join(consts::GAMES_DIR_NAME));
        candidates.extend(configured_game_paths(config));
    }
    if !opts.remove_data {
        candidates.extend(configured_behavior_folder(config, "modsPath"));
    }
    candidates.extend(configured_capture_folder(config));
    keep_inside(dir, candidates)
}

// Lists what must survive in the data folder: games, captures and the setup log.
pub(super) fn data_dir_keep_list(
    data: &Path,
    install_dir: &Path,
    opts: &UninstallOptions,
    config: Option<&serde_json::Value>,
) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if !opts.remove_games {
        candidates.extend(game_dirs_from(install_dir, config));
    }
    candidates.extend(configured_capture_folder(config));
    candidates.push(data.join("logs").join("installer.log"));
    keep_inside(data, candidates)
}

// Returns the cache folders to delete: all of it with data removal, else only the web profile.
pub(super) fn app_cache_removals(cache: &Path, remove_data: bool) -> Vec<PathBuf> {
    if remove_data {
        return vec![cache.to_path_buf()];
    }
    vec![webview_profile(cache)]
}

// Tells whether a record entry is a plain relative path that cannot climb out of its folder.
fn is_plain_relative(rel: &str) -> bool {
    use std::path::Component;
    let mut named = false;
    for component in Path::new(rel).components() {
        match component {
            Component::Normal(_) => named = true,
            Component::CurDir => {}
            Component::ParentDir | Component::Prefix(_) | Component::RootDir => return false,
        }
    }
    named
}

// Returns the full path of an install record entry, or nothing when it would leave the folder.
pub(super) fn manifest_entry_path(dir: &Path, rel: &str) -> Option<PathBuf> {
    if !is_plain_relative(rel) {
        return None;
    }
    let path = dir.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
    paths::is_strictly_inside(&path, dir).then_some(path)
}

// Lists the folders implied by the recorded files, deepest first so they empty out in order.
pub(super) fn manifest_parent_dirs(files: &[String]) -> Vec<String> {
    let mut dirs: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for rel in files {
        if !is_plain_relative(rel) {
            continue;
        }
        let parts: Vec<&str> = rel
            .split(['/', '\\'])
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        for depth in 1..parts.len() {
            dirs.insert(parts[..depth].join("/"));
        }
    }
    let mut dirs: Vec<String> = dirs.into_iter().collect();
    dirs.sort_by_key(|dir| std::cmp::Reverse(dir.matches('/').count()));
    dirs
}

// Removes the empty folders our recorded files lived in, then the install folder if empty.
pub(super) fn prune_manifest_dirs(dir: &Path, manifest: Option<&InstallManifest>) {
    for rel in manifest
        .map(|m| manifest_parent_dirs(&m.files))
        .unwrap_or_default()
    {
        if let Some(path) = manifest_entry_path(dir, &rel) {
            let _ = std::fs::remove_dir(path);
        }
    }
    let _ = std::fs::remove_dir(dir);
}

// Removes the launcher's known top level files and folders when there is no record to go by.
pub(super) fn remove_known_layout(dir: &Path, keep: &[PathBuf]) -> Vec<PathBuf> {
    let mut leftovers = Vec::new();
    if !dir.join(consts::MAIN_BINARY).is_file() {
        return leftovers;
    }
    for name in swap::expected_top_names() {
        let path = dir.join(&name);
        if path.is_dir() {
            leftovers.extend(remove_dir_contents_keeping(&path, keep));
            let _ = std::fs::remove_dir(&path);
            continue;
        }
        let result = win::remove_quietly(|| std::fs::remove_file(&path));
        if let Err(e) = result {
            ilog!("uninstall: could not remove {} ({e})", path.display());
            leftovers.push(path);
        }
    }
    leftovers
}

// Tells whether setup may treat the install folder as its own, from the old record or the folder.
pub(super) fn directory_ownership(dir: &Path, old: Option<&InstallManifest>) -> bool {
    match old {
        Some(old) => old.created_dir,
        None => !dir.exists() || paths::may_claim_existing_dir(dir),
    }
}

// Tells whether uninstall may delete the whole install folder rather than only our files.
pub(super) fn owns_directory(dir: &Path, manifest: Option<&InstallManifest>) -> bool {
    manifest.map(|m| m.created_dir).unwrap_or(false) || paths::is_default_install_dir(dir)
}

// ------------ Uninstall Run ------------
// The installed uninstall.exe cannot delete its own folder, so setup reruns itself from a temp copy.
// That second stage either opens the uninstall window to choose what goes, or goes straight to removing.
pub(super) const UNINSTALL_RUN_PREFIX: &str = "peebify-uninstall";

// Tells whether a folder is one of the temp run folders setup makes for an uninstall.
pub(super) fn is_run_dir(dir: &Path) -> bool {
    dir.file_name()
        .is_some_and(|name| name.to_string_lossy().starts_with(&format!("{UNINSTALL_RUN_PREFIX}-")))
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SecondStage {
    Choose,
    Run,
    Silent,
}

// Copies setup to a temp run folder and starts the uninstall second stage from there.
pub fn respawn_for_uninstall(opts: &UninstallOptions, stage: SecondStage) -> Result<(), String> {
    let current = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let run_dir =
        win::create_run_dir(UNINSTALL_RUN_PREFIX).map_err(|e| format!("stage uninstaller: {e}"))?;
    let temp_copy = run_dir.join(format!("{UNINSTALL_RUN_PREFIX}.exe"));
    if let Err(e) = std::fs::copy(&current, &temp_copy) {
        let _ = std::fs::remove_dir_all(&run_dir);
        return Err(format!("stage uninstaller: {e}"));
    }
    let dir_arg = opts.install_dir.display().to_string();
    let mut args: Vec<&str> = vec!["/uninstall", "--second-stage", "--dir", &dir_arg];
    if stage == SecondStage::Choose {
        args.push("--choose");
    }
    if opts.remove_data {
        args.push("--remove-data");
    }
    if opts.remove_games {
        args.push("--remove-games");
    }
    if stage == SecondStage::Silent {
        args.push("/S");
    }
    if let Err(e) = win::spawn_detached(&temp_copy, &args, Some(&run_dir)) {
        let _ = std::fs::remove_dir_all(&run_dir);
        return Err(e);
    }
    ilog!(
        "uninstall: second stage spawned from {}",
        temp_copy.display()
    );
    Ok(())
}

// Removes the launcher, its Windows entries and, as chosen, its games and data, warning on leftovers.
pub fn perform_uninstall(opts: &UninstallOptions, silent: bool, sink: &EventSink) -> Result<(), EngineError> {
    let dir = &opts.install_dir;
    ilog!(
        "uninstall: {} (remove data: {}, remove games: {})",
        dir.display(),
        opts.remove_data,
        opts.remove_games
    );

    status(sink, "Closing Peebify Launcher…", 5.0);
    let main_binary = InstallManifest::load(dir)
        .map(|m| m.main_binary)
        .unwrap_or_else(|_| consts::MAIN_BINARY.to_string());
    if !win::close_all_by_name(&main_binary, Duration::from_secs(4), Duration::from_secs(5)) {
        return Err(format!(
            "{} is still running and could not be closed. Close it manually and try again.",
            consts::PRODUCT_NAME
        )
        .into());
    }
    release_install_dir(dir)?;
    win::restore_disk_cleanup(dir, silent);

    status(sink, "Removing files…", 20.0);
    let manifest = InstallManifest::load(dir).ok();
    let owned = owns_directory(dir, manifest.as_ref());
    let config = read_launcher_config();
    let mut leftovers: Vec<PathBuf> = Vec::new();
    match &manifest {
        Some(manifest) => {
            let total = manifest.files.len().max(1);
            for (i, rel) in manifest.files.iter().enumerate() {
                let Some(path) = manifest_entry_path(dir, rel) else {
                    ilog!(
                        "uninstall: skipping manifest entry {rel:?}, it is not inside {}",
                        dir.display()
                    );
                    continue;
                };
                let result = win::remove_quietly(|| std::fs::remove_file(&path));
                if let Err(e) = result {
                    ilog!("uninstall: could not remove {} ({e})", path.display());
                    leftovers.push(path);
                }
                status(
                    sink,
                    "Removing files…",
                    20.0 + (i as f32 / total as f32) * 50.0,
                );
            }
        }
        None => {
            warn(
                sink,
                "The install record was missing, so setup removed only the launcher's own \
                 files and folders."
                    .to_string(),
            );
            if !owned {
                let keep = owned_dir_keep_list(dir, opts, config.as_ref());
                leftovers.extend(remove_known_layout(dir, &keep));
            }
        }
    }
    for name in [
        consts::INSTALL_MANIFEST_NAME,
        consts::UNINSTALLER_NAME,
        consts::UPDATE_STATE_NAME,
    ] {
        let _ = std::fs::remove_file(dir.join(name));
    }
    for name in [consts::STAGED_DIR_NAME, consts::BACKUP_DIR_NAME] {
        let _ = std::fs::remove_dir_all(dir.join(name));
    }

    let games_dir = dir.join(consts::GAMES_DIR_NAME);
    if !owned {
        ilog!(
            "uninstall: {} was not created by setup, removing only our files",
            dir.display()
        );
        prune_manifest_dirs(dir, manifest.as_ref());
    } else {
        let keep = owned_dir_keep_list(dir, opts, config.as_ref());
        if keep.is_empty() {
            let result = win::remove_quietly(|| std::fs::remove_dir_all(dir));
            if let Err(e) = result {
                warn(sink, format!("Could not remove {}: {e}", dir.display()));
            }
        } else {
            for kept in &keep {
                ilog!("uninstall: keeping {}", kept.display());
            }
            leftovers.extend(remove_dir_contents_keeping(dir, &keep));
        }
    }
    report_leftovers(sink, dir, &leftovers);

    status(sink, "Removing shortcuts and registry entries…", 80.0);
    let registered = win::registered_install_location();
    let other_install = registered
        .as_deref()
        .filter(|registered| !paths::same_path(registered, dir));
    match other_install {
        Some(registered) => {
            ilog!(
                "uninstall: keeping the shortcuts and install entry of {}",
                registered.display()
            );
        }
        None => {
            win::remove_shortcuts();
            win::delete_uninstall_entry();
            win::delete_app_user_model_id();
        }
    }
    remove_startup_registration(dir);

    if let Some(cache) = consts::app_cache_dir() {
        for target in app_cache_removals(&cache, opts.remove_data) {
            let result = win::remove_quietly(|| std::fs::remove_dir_all(&target));
            if let Err(e) = result {
                ilog!("uninstall: could not remove the cache folder {} ({e})", target.display());
            }
        }
    }
    if opts.remove_games {
        status(sink, "Removing installed games…", 85.0);
        let game_dirs = game_dirs_from(dir, config.as_ref());
        let count = game_dirs.len();
        for (i, game_dir) in game_dirs.into_iter().enumerate() {
            status(
                sink,
                &game_removal_phase(&game_dir),
                band(i as f32 / count as f32, 85.0, 90.0),
            );
            match game_dir_verdict(&game_dir) {
                GameDirVerdict::Removable => {}
                GameDirVerdict::Steam => {
                    warn(
                        sink,
                        format!("Kept {} because Steam manages that folder.", game_dir.display()),
                    );
                    continue;
                }
                GameDirVerdict::Guarded => {
                    warn(
                        sink,
                        format!(
                            "Kept {} because setup cannot safely delete that folder.",
                            game_dir.display()
                        ),
                    );
                    continue;
                }
            }
            ilog!("uninstall: removing game folder {}", game_dir.display());
            let result = win::remove_quietly(|| std::fs::remove_dir_all(&game_dir));
            if let Err(e) = result {
                warn(
                    sink,
                    format!("Could not remove {}: {e}", game_dir.display()),
                );
            }
        }
    }
    if !owned {
        let _ = std::fs::remove_dir(&games_dir);
        let _ = std::fs::remove_dir(dir);
    }
    if opts.remove_data {
        status(sink, "Removing settings and data…", 90.0);
        if let Some(data) = consts::user_data_dir() {
            let device_id = device_id_in(config.as_ref());
            let keep = data_dir_keep_list(&data, dir, opts, config.as_ref());
            if keep.is_empty() {
                let result = win::remove_quietly(|| std::fs::remove_dir_all(&data));
                if let Err(e) = result {
                    ilog!("uninstall: could not remove the data folder {} ({e})", data.display());
                }
            } else {
                for kept in &keep {
                    ilog!("uninstall: keeping {} inside the data folder", kept.display());
                }
                let leftovers = remove_dir_contents_keeping(&data, &keep);
                report_leftovers(sink, &data, &leftovers);
            }
            if let Some(id) = device_id {
                restore_device_id(&data, &id);
            }
        }
    }

    ilog!("uninstall: complete");
    Ok(())
}

// ------------ Startup Entry And Self Delete ------------
// Last bits of uninstall: keeping the device id when settings are removed, dropping the start with Windows entry
// and scheduling the temp copy of setup to delete itself.

// Returns the device id from the settings when it looks valid, else nothing.
fn device_id_in(config: Option<&serde_json::Value>) -> Option<String> {
    let id = config?.get("deviceId")?.as_str()?.trim().to_string();
    let valid =
        (8..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    valid.then_some(id)
}

// Writes a fresh settings file holding only the device id, so a reinstall rejoins the same device.
fn restore_device_id(data_dir: &Path, device_id: &str) {
    if std::fs::create_dir_all(data_dir).is_err() {
        return;
    }
    let body = serde_json::json!({ "deviceId": device_id }).to_string();
    if std::fs::write(data_dir.join("launcher-config.json"), body).is_ok() {
        ilog!("uninstall: kept deviceId so a reinstall rejoins the same device");
    }
}

// Returns the program path at the start of a command line, quoted or not.
pub(super) fn run_command_exe(cmd: &str) -> Option<&str> {
    let cmd = cmd.trim_start();
    let exe = match cmd.strip_prefix('"') {
        Some(rest) => rest.split('"').next(),
        None => cmd.split(' ').next(),
    };
    exe.filter(|exe| !exe.is_empty())
}

// Tells whether a command line runs a program that sits directly in the given folder.
pub(super) fn run_command_targets(cmd: &str, dir: &Path) -> bool {
    run_command_exe(cmd)
        .and_then(|exe| Path::new(exe).parent())
        .is_some_and(|parent| paths::same_path(parent, dir))
}

// Deletes the start with Windows entry when it points at this install folder.
fn remove_startup_registration(dir: &Path) {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE};
    let hkcu = winreg::RegKey::predef(HKEY_CURRENT_USER);
    if let Ok(key) = hkcu.open_subkey_with_flags(consts::RUN_KEY, KEY_READ | KEY_SET_VALUE) {
        if let Ok(cmd) = key.get_value::<String, _>(consts::RUN_VALUE) {
            if run_command_targets(&cmd, dir) {
                let _ = key.delete_value(consts::RUN_VALUE);
            }
        }
    }
}

// Builds the cmd arguments that wait a few seconds, delete setup and then its run folder.
pub(super) fn self_delete_command(me: &Path, system32: &Path) -> String {
    let mut script = format!(
        "\"{}\" 127.0.0.1 -n 4 >nul & del /f \"{}\"",
        system32.join("PING.EXE").display(),
        me.display()
    );
    if let Some(run_dir) = me.parent().filter(|dir| is_run_dir(dir)) {
        script.push_str(&format!(" & rmdir \"{}\"", run_dir.display()));
    }
    format!("/S /C \"{script}\"")
}

// Starts a hidden command that deletes this setup copy shortly after it exits.
pub fn schedule_self_delete() {
    let Ok(me) = std::env::current_exe() else {
        return;
    };
    use crate::win::CREATE_NO_WINDOW;
    use std::os::windows::process::CommandExt;
    let system32 = win::system32_dir();
    let _ = std::process::Command::new(system32.join("cmd.exe"))
        .raw_arg(self_delete_command(&me, &system32))
        .current_dir(&system32)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}
