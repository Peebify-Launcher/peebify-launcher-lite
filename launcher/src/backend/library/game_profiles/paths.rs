// ------------ Game Paths ------------
// Where a game really lives from the folder someone picked, the Windows path length budget, and the places Peebify
// offers to install a game into, best first.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::lookups::{
    display_name, executable_name, install_folder_name, install_root_marker, launch_candidates, max_path_tail,
    LaunchCandidate,
};

// ------------ Game Path Checks ------------
// Figures out where a game really lives from the folder someone picked, looking a few levels in each direction for its executable, and decides if that folder is acceptable.
// It also holds the Windows path length budget, since some games break when installed too deep.

pub struct Validation {
    pub is_valid: bool,
    pub error: Option<String>,
    pub resolved_path: Option<String>,
}

impl Validation {
    // Builds a failed check carrying the given error.
    fn invalid(error: impl Into<String>) -> Self {
        Self {
            is_valid: false,
            error: Some(error.into()),
            resolved_path: None,
        }
    }
}

// Returns the absolute form of a path, or the path itself when that fails.
fn resolve(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

const WALK_DIR_BUDGET: usize = 5_000;
pub(super) const WHOLE_DRIVE: &str = "Pick the game's own folder, not a whole drive.";

// Tells whether the path is the root of a whole drive.
pub(super) fn is_volume_root(path: &Path) -> bool {
    resolve(path).parent().is_none()
}

// Tells whether a folder is hidden, a system folder or the Windows folder, which searches skip.
fn skipped_dir(entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    if entry
        .metadata()
        .is_ok_and(|m| m.file_attributes() & HIDDEN_OR_SYSTEM != 0)
    {
        return true;
    }
    std::env::var_os("SystemRoot")
        .is_some_and(|root| entry.path().as_os_str().eq_ignore_ascii_case(&root))
}

// Lists a folder's searchable subfolders, or nothing once the shared search budget runs out.
fn subdirs(dir: &Path, budget: &mut usize) -> Option<Vec<PathBuf>> {
    if *budget == 0 {
        return None;
    }
    *budget -= 1;
    Some(
        std::fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false) && !skipped_dir(e))
            .map(|e| e.path())
            .collect(),
    )
}

// Finds the folder holding the executable, searching the picked folder and a few levels below it.
pub fn find_game_install_root(
    game_path: &Path,
    executable_name: &str,
    max_depth: u32,
) -> Option<PathBuf> {
    if executable_name.is_empty() {
        return None;
    }
    if game_path.join(executable_name).exists() {
        return Some(game_path.to_path_buf());
    }
    if is_volume_root(game_path) {
        return None;
    }

    fn walk(
        dir: &Path,
        exe: &str,
        depth: u32,
        max_depth: u32,
        budget: &mut usize,
    ) -> Option<PathBuf> {
        if depth > max_depth {
            return None;
        }
        let entries = subdirs(dir, budget)?;

        for sub in &entries {
            if sub.join(exe).exists() {
                return Some(sub.clone());
            }
        }
        for sub in &entries {
            if let Some(found) = walk(sub, exe, depth + 1, max_depth, budget) {
                return Some(found);
            }
        }
        None
    }

    let mut budget = WALK_DIR_BUDGET;
    walk(game_path, executable_name, 1, max_depth, &mut budget)
}

// Finds the install root by its marker file, looking up through the parents and then down.
pub fn find_install_root_by_marker(
    game_path: &Path,
    marker_parts: &[String],
    max_depth: u32,
) -> Option<PathBuf> {
    if marker_parts.is_empty() {
        return None;
    }

    let marker_exists = |root: &Path| {
        let mut p = root.to_path_buf();
        for part in marker_parts {
            p.push(part);
        }
        p.exists()
    };

    let mut dir = resolve(game_path);
    for _ in 0..5 {
        if marker_exists(&dir) {
            return Some(dir);
        }
        match dir.parent() {
            Some(parent) if parent != dir => dir = parent.to_path_buf(),
            _ => break,
        }
    }

    if is_volume_root(game_path) {
        return None;
    }

    fn walk(
        dir: &Path,
        depth: u32,
        max_depth: u32,
        marker_exists: &dyn Fn(&Path) -> bool,
        budget: &mut usize,
    ) -> Option<PathBuf> {
        if depth > max_depth {
            return None;
        }
        if marker_exists(dir) {
            return Some(dir.to_path_buf());
        }
        if depth == max_depth {
            return None;
        }
        for sub in subdirs(dir, budget)? {
            if let Some(found) = walk(&sub, depth + 1, max_depth, marker_exists, budget) {
                return Some(found);
            }
        }
        None
    }

    let mut budget = WALK_DIR_BUDGET;
    walk(&resolve(game_path), 0, max_depth, &marker_exists, &mut budget)
}

// Returns the first launch executable that exists and its arguments, else the first candidate.
pub fn resolve_launch(install_root: &Path, profile: &Value) -> (PathBuf, Vec<String>) {
    let candidates = launch_candidates(profile);
    let joined = |candidate: &LaunchCandidate| {
        candidate
            .parts
            .iter()
            .fold(install_root.to_path_buf(), |p, part| p.join(part))
    };
    for candidate in &candidates {
        let path = joined(candidate);
        if path.exists() {
            return (path, candidate.args.clone());
        }
    }
    match candidates.first() {
        Some(first) => (joined(first), first.args.clone()),
        None => (
            install_root.join(executable_name(profile)),
            Vec::new(),
        ),
    }
}

// Returns the path of the executable a launch would start.
pub fn launch_executable_path(install_root: &Path, profile: &Value) -> PathBuf {
    resolve_launch(install_root, profile).0
}

pub const WINDOWS_MAX_PATH: usize = 259;

// Returns the longest install folder path the game can use under the Windows limit.
pub fn max_install_root_len(profile: &Value) -> usize {
    WINDOWS_MAX_PATH.saturating_sub(max_path_tail(profile))
}

// Tells whether the folder is short enough for the game's path budget.
pub fn fits_path_budget(root: &Path, profile: &Value) -> bool {
    root_len(root) <= max_install_root_len(profile)
}

// Returns a folder path's length in UTF-16 characters, ignoring trailing slashes.
pub(crate) fn root_len(root: &Path) -> usize {
    root.to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .encode_utf16()
        .count()
}

// Explains how far a folder is over the game's path budget, or nothing when it fits.
pub fn path_budget_error(root: &Path, profile: &Value) -> Option<String> {
    let limit = max_install_root_len(profile);
    let len = root_len(root);
    if len <= limit {
        return None;
    }
    Some(format!(
        "This folder is {} character{} too deep for {}. Windows limits the game to {WINDOWS_MAX_PATH}-character paths, and {} needs {} of those for the files it writes itself, so its folder has to be at most {limit} characters long (this one is {len}). Pick a shorter folder, such as one directly off C:\\.",
        len - limit,
        if len - limit == 1 { "" } else { "s" },
        display_name(profile),
        display_name(profile),
        max_path_tail(profile),
    ))
}

// Checks a picked folder for the game and gives back the real install root when it differs.
pub fn validate_game_path_for_profile(game_path: &str, profile: &Value) -> Validation {
    if game_path.is_empty() {
        return Validation::invalid("No path provided.");
    }
    let picked = Path::new(game_path);

    if let Some(marker) = install_root_marker(profile) {
        let Some(install_root) = find_install_root_by_marker(picked, &marker, 4) else {
            return Validation::invalid(if is_volume_root(picked) {
                WHOLE_DRIVE
            } else {
                "Could not find NTE game files in this folder or its parents."
            });
        };
        let launch_exe = launch_executable_path(&install_root, profile);
        if !launch_exe.exists() {
            let base = launch_exe
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            return Validation::invalid(format!(
                "\"{base}\" not found under the detected install folder."
            ));
        }
        let selected = resolve(picked);
        let resolved = resolve(&install_root);
        return Validation {
            is_valid: true,
            error: None,
            resolved_path: (resolved != selected)
                .then(|| install_root.to_string_lossy().to_string()),
        };
    }

    let exe = executable_name(profile);
    let Some(resolved) = find_game_install_root(picked, exe, 4) else {
        return Validation::invalid(if is_volume_root(picked) {
            WHOLE_DRIVE.to_string()
        } else {
            format!("\"{exe}\" not found in this folder or its subfolders.")
        });
    };
    let resolved_str = resolved.to_string_lossy().to_string();
    Validation {
        is_valid: true,
        error: None,
        resolved_path: (resolved_str != game_path).then_some(resolved_str),
    }
}

// ------------ Default Install Folders ------------
// The places Peebify offers to install a game into, best first, and whether a game already sits in one of them.
pub(crate) const GAMES_DIR_NAME: &str = "games";

// Returns the launcher's own folder, or the project folder in debug builds.
pub(crate) fn launcher_dir() -> PathBuf {
    if cfg!(debug_assertions) {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default()
    } else {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|p| p.to_path_buf()))
            .unwrap_or_default()
    }
}

// Tells whether a folder is inside Program Files or the Windows folder.
pub(crate) fn is_protected_root(dir: &Path) -> bool {
    let protected_roots: Vec<String> = [
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "SystemRoot",
        "windir",
    ]
    .iter()
    .filter_map(|var| std::env::var(var).ok())
    .filter(|v| !v.is_empty())
    .map(|v| v.to_lowercase())
    .collect();
    let dir_lower = dir.to_string_lossy().to_lowercase();
    protected_roots
        .iter()
        .any(|root| dir_lower == *root || dir_lower.starts_with(&format!("{root}\\")))
}

// Lists the folders Peebify offers for a new install, those that fit the path budget first.
pub(crate) fn default_install_dirs(profile: &Value) -> Vec<(&'static str, PathBuf)> {
    let folder_name = install_folder_name(profile);

    let mut candidates: Vec<(&'static str, PathBuf)> = Vec::with_capacity(3);

    let dir = launcher_dir();
    if !is_protected_root(&dir) {
        candidates.push(("launcher", dir.join(GAMES_DIR_NAME).join(&folder_name)));
    }

    let home = std::env::var("USERPROFILE").unwrap_or_default();
    if !home.is_empty() {
        candidates.push((
            "user-home",
            Path::new(&home).join("Peebify Games").join(&folder_name),
        ));
    }

    candidates.push(("system-drive", system_drive_games_root().join(&folder_name)));

    candidates.sort_by_key(|(_, dir)| !fits_path_budget(dir, profile));
    candidates
}

// Returns the Peebify Games folder at the root of the system drive.
pub(crate) fn system_drive_games_root() -> PathBuf {
    let system_drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    Path::new(&format!("{system_drive}\\")).join("Peebify Games")
}

// Finds a valid install of the game in one of the default folders, skipping unfinished fresh installs.
pub(crate) fn install_in_default_dirs(profile: &'static Value) -> Option<String> {
    default_install_dirs(profile)
        .into_iter()
        .find_map(|(_, dir)| {
            if !dir.is_dir() {
                return None;
            }
            let picked = dir.to_string_lossy().to_string();
            let validation = validate_game_path_for_profile(&picked, profile);
            if !validation.is_valid {
                return None;
            }
            let resolved = validation.resolved_path.unwrap_or(picked);
            if is_unfinished_fresh_install(&dir, Path::new(&resolved)) {
                log::info!(
                    "Startup scan: skipped {resolved} because a fresh install there never finished."
                );
                return None;
            }
            Some(resolved)
        })
}

// Tells whether a fresh install that never finished owns the folder or its install root.
pub(crate) fn is_unfinished_fresh_install(dir: &Path, resolved: &Path) -> bool {
    crate::backend::downloads::validator::install_marker_owns_dir(dir) == Some(true)
        || crate::backend::downloads::validator::install_marker_owns_dir(resolved) == Some(true)
}
