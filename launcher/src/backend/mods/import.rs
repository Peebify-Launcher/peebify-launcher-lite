// ------------ Importing Mod Archives ------------
// Finds the real mod folders inside an archive, checks there is room to unpack, extracts it and moves the result
// into the mods folder. Installs for the same game are queued so two imports never collide.
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::backend::library::game_profiles;
use crate::backend::system::host::{self, App};
use super::toggle::{remove_dir_with_retry, rename_with_retry};
use super::xxmi;
use super::{
    claim_folder, disabled_name, display_name_of, is_valid_mod_folder, mods_root, publish_progress, record_metadata, sanitize_folder_name,
    toolchain_root, MAX_UNPACKED_BYTES, REPLACED_PREFIX, SPENT_PREFIX, UNPACK_HEADROOM,
};

// Returns the name of a loader config file found in a folder, which means it is not a mod.
fn rogue_config_in(dir: &Path) -> Option<String> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file()
            || !path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("ini"))
        {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if name.eq_ignore_ascii_case("d3dx.ini") || name.eq_ignore_ascii_case("d3dx_user.ini") {
            return Some(name);
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if super::optimizer::is_rogue_config(&text) {
            return Some(name);
        }
    }
    None
}

// Collects the folders holding an ini file, stopping at the first one down each branch.
fn find_mod_roots(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    if depth > 6 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let entries: Vec<_> = entries
        .flatten()
        .filter(|e| !is_mac_metadata(&e.file_name().to_string_lossy()))
        .collect();

    let has_ini = entries.iter().any(|e| {
        e.path().is_file()
            && e.path()
                .extension()
                .map(|x| x.eq_ignore_ascii_case("ini"))
                .unwrap_or(false)
    });
    if has_ini {
        found.push(dir.to_path_buf());
        return;
    }
    for entry in entries.iter().filter(|e| e.path().is_dir()) {
        find_mod_roots(&entry.path(), depth + 1, found);
    }
}

// Tells whether a name is macOS archive metadata that mods never need.
fn is_mac_metadata(name: &str) -> bool {
    name.eq_ignore_ascii_case("__MACOSX") || name.starts_with("._")
}

// Deletes macOS metadata files and folders under an unpacked archive, without following links.
fn remove_mac_metadata(dir: &Path, depth: usize) {
    if depth > 8 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if is_mac_metadata(&entry.file_name().to_string_lossy()) {
            let removed = if kind.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            if let Err(e) = removed {
                log::warn!("mods: could not remove macOS metadata {} ({e})", path.display());
            }
        } else if kind.is_dir() && !kind.is_symlink() {
            remove_mac_metadata(&path, depth + 1);
        }
    }
}

// Moves an unpacked mod into its folder, putting everything back when a move fails.
fn place_mod(source: &Path, destination: &Path) -> Result<(), String> {
    let mut moved = Vec::new();
    if let Err(e) = move_contents(source, destination, &mut moved) {
        for name in moved.iter().rev() {
            let _ = std::fs::rename(destination.join(name), source.join(name));
        }
        let _ = std::fs::remove_dir_all(destination);
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(source);
    Ok(())
}

// Moves or copies each entry into the destination, noting which ones were moved.
fn move_contents(
    source: &Path,
    destination: &Path,
    moved: &mut Vec<std::ffi::OsString>,
) -> Result<(), String> {
    let entries =
        std::fs::read_dir(source).map_err(|e| format!("Could not read {source:?}: {e}"))?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let target = destination.join(&name);
        if std::fs::rename(entry.path(), &target).is_ok() {
            moved.push(name);
        } else if entry.path().is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)
                .map_err(|e| format!("Could not copy {name:?}: {e}"))?;
        }
    }
    Ok(())
}

// Copies a folder and everything in it to a new folder.
fn copy_dir(source: &Path, destination: &Path) -> Result<(), String> {
    std::fs::create_dir(destination)
        .map_err(|e| format!("Could not create {destination:?}: {e}"))?;
    let entries =
        std::fs::read_dir(source).map_err(|e| format!("Could not read {source:?}: {e}"))?;
    for entry in entries.flatten() {
        let target = destination.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)
                .map_err(|e| format!("Could not copy {:?}: {e}", entry.file_name()))?;
        }
    }
    Ok(())
}

// Deletes staging entries older than the given age, logging what it removes.
pub(in crate::backend) fn prune_stale_staging(dir: &Path, max_age: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age >= max_age);
        if !stale {
            continue;
        }
        let path = entry.path();
        let removed = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        match removed {
            Ok(()) => log::info!("Removed abandoned staging entry {}", path.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("Could not remove staging entry {}: {e}", path.display()),
        }
    }
}

const REPLACED_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(60 * 60);

const MAX_UNPACKED_ENTRIES: u64 = 200_000;

// Restores or removes every leftover replaced mod copy for all mod loaders, whatever its age.
pub(in crate::backend) fn sweep_replaced_copies(root: &Path) {
    let variants: std::collections::BTreeSet<&str> = game_profiles::GAME_IDS
        .iter()
        .filter_map(|id| game_profiles::mod_variant(game_profiles::profile(id)))
        .collect();
    for variant in variants {
        sweep_replaced_in(&xxmi::mods_dir(root, variant), std::time::Duration::ZERO);
    }
}

// Returns the hidden name a mod folder gets while an update replaces it.
pub(super) fn replaced_copy_name(folder: &str, stamp_ms: i64) -> String {
    format!("{REPLACED_PREFIX}{stamp_ms}-{folder}")
}

// Puts back replaced copies whose original is gone and removes old or spent ones.
fn sweep_replaced_in(mods_dir: &Path, max_age: std::time::Duration) {
    let Some(holder) = mods_dir.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(holder) else {
        return;
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let max_age_ms = i64::try_from(max_age.as_millis()).unwrap_or(i64::MAX);
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(SPENT_PREFIX) {
            let path = entry.path();
            match remove_dir_with_retry(&path) {
                Ok(()) => log::info!("mods: removed {}", path.display()),
                Err(e) => log::warn!("mods: could not remove {} ({e})", path.display()),
            }
            continue;
        }
        let Some((stamp, folder)) = name
            .strip_prefix(REPLACED_PREFIX)
            .and_then(|rest| rest.split_once('-'))
        else {
            continue;
        };
        let Ok(stamp) = stamp.parse::<i64>() else {
            continue;
        };
        if now_ms.saturating_sub(stamp) < max_age_ms {
            continue;
        }
        let path = entry.path();
        let original = mods_dir.join(folder);
        if is_valid_mod_folder(folder) && mods_dir.is_dir() && !original.exists() {
            match rename_with_retry(&path, &original) {
                Ok(()) => log::info!("mods: put \"{folder}\" back after an update that did not finish"),
                Err(e) => log::warn!("mods: could not put \"{folder}\" back from {} ({e})", path.display()),
            }
            continue;
        }
        match remove_dir_with_retry(&path) {
            Ok(()) => log::info!("mods: removed the replaced copy of \"{folder}\""),
            Err(e) => log::warn!("mods: could not remove {} ({e})", path.display()),
        }
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Unpacked {
    bytes: u64,
    entries: u64,
    listing: bool,
}

impl Unpacked {
    // Adds one line of a 7-Zip technical listing to the file count and unpacked size.
    fn read_line(&mut self, line: &str) {
        let line = line.trim_end();
        if line.starts_with("----------") {
            self.listing = true;
            return;
        }
        if !self.listing {
            return;
        }
        if line.starts_with("Path = ") {
            self.entries += 1;
        } else if let Some(size) = line.strip_prefix("Size = ") {
            self.bytes = self.bytes.saturating_add(size.trim().parse().unwrap_or(0));
        }
    }
}

// Lists an archive with 7-Zip to total its unpacked size, stopping early once it is too big.
async fn archive_unpacked_size(seven_zip: &Path, archive: &Path) -> Result<Unpacked, String> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};

    let mut cmd = tokio::process::Command::new(seven_zip);
    cmd.arg("l")
        .arg("-slt")
        .arg(archive)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    cmd.creation_flags(crate::backend::system::process_utils::CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|e| format!("7z spawn failed: {e}"))?;
    let stdout = child.stdout.take().ok_or("failed to capture 7z stdout")?;
    let mut stderr_pipe = child.stderr.take().ok_or("failed to capture 7z stderr")?;
    let stderr_task = host::spawn(async move {
        let mut buf = String::new();
        let _ = stderr_pipe.read_to_string(&mut buf).await;
        buf
    });

    let mut tally = Unpacked::default();
    let mut lines = tokio::io::BufReader::new(stdout).lines();
    while let Some(line) = lines
        .next_line()
        .await
        .map_err(|e| format!("7z stdout read failed: {e}"))?
    {
        tally.read_line(&line);
        if tally.bytes > MAX_UNPACKED_BYTES || tally.entries > MAX_UNPACKED_ENTRIES {
            let _ = child.kill().await;
            return Ok(tally);
        }
    }

    let status = child
        .wait()
        .await
        .map_err(|e| format!("7z wait failed: {e}"))?;
    let stderr_text = stderr_task.await.unwrap_or_default();
    if !status.success() {
        return Err(format!(
            "7z could not list it (code {}): {}",
            status.code().unwrap_or(-1),
            if stderr_text.trim().is_empty() {
                "unknown error"
            } else {
                stderr_text.trim()
            }
        ));
    }
    Ok(tally)
}

// Refuses archives that unpack too large or to too many files, then checks free disk space.
fn check_unpack_budget(name: &str, unpacked: Unpacked, dirs: &[&Path]) -> Result<(), String> {
    if unpacked.bytes > MAX_UNPACKED_BYTES || unpacked.entries > MAX_UNPACKED_ENTRIES {
        log::warn!(
            "mods: refused {name}, which lists {} bytes in {} entries",
            unpacked.bytes,
            unpacked.entries
        );
        return Err(format!(
            "{name} would unpack to more than {} GB or {MAX_UNPACKED_ENTRIES} files, far more than any mod needs, so Peebify did not extract it.",
            MAX_UNPACKED_BYTES >> 30
        ));
    }
    for dir in dirs {
        crate::backend::downloads::engine::ensure_disk_space(dir, unpacked.bytes, 1.0, UNPACK_HEADROOM)?;
    }
    Ok(())
}

#[derive(Clone, Copy, Default)]
pub struct ArchiveOptions<'a> {
    pub label: Option<&'a str>,
    pub progress: Option<(&'a str, f64, f64)>,
    pub disabled: bool,
}

type InstallLocks =
    std::collections::BTreeMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>;

static INSTALL_LOCKS: parking_lot::Mutex<InstallLocks> =
    parking_lot::Mutex::new(std::collections::BTreeMap::new());

// Waits for and holds a game's install lock so mods are placed one at a time.
pub(super) async fn lock_installs(game_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
    let lock = INSTALL_LOCKS
        .lock()
        .entry(game_id.to_string())
        .or_default()
        .clone();
    lock.lock_owned().await
}

// Installs a mod archive into a game's mods folder and returns the folders it made.
pub async fn install_archive(
    app: &App,
    game_id: &str,
    variant: &str,
    archive: &Path,
    source: Value,
    options: ArchiveOptions<'_>,
) -> Result<Vec<String>, String> {
    let root = toolchain_root(app);
    let mods_dir = xxmi::mods_dir(&root, variant);
    std::fs::create_dir_all(&mods_dir)
        .map_err(|e| format!("Could not create the Mods folder: {e}"))?;

    let staging_root = mods_root(app).join(".staging");
    prune_stale_staging(&staging_root, std::time::Duration::from_secs(60 * 60 * 24));
    sweep_replaced_in(&mods_dir, REPLACED_MAX_AGE);
    std::fs::create_dir_all(&staging_root)
        .map_err(|e| format!("Could not create staging dir: {e}"))?;
    let staging = staging_root.join(uuid::Uuid::new_v4().simple().to_string());
    std::fs::create_dir(&staging).map_err(|e| format!("Could not create staging dir: {e}"))?;

    let result =
        extract_and_place(app, game_id, archive, &staging, &mods_dir, source, options).await;
    let _ = std::fs::remove_dir_all(&staging);
    result
}

// Extracts an archive, refuses links, places the mods, tidies them and records each one.
async fn extract_and_place(
    app: &App,
    game_id: &str,
    archive: &Path,
    staging: &Path,
    mods_dir: &Path,
    source: Value,
    options: ArchiveOptions<'_>,
) -> Result<Vec<String>, String> {
    let started = std::time::Instant::now();
    let name = archive
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "the archive".to_string());
    let seven_zip = crate::backend::downloads::extract::resolve_bundled_7z_binary().await?;
    log::info!("Extracting {name} with {}", seven_zip.display());
    let unpacked = archive_unpacked_size(&seven_zip, archive)
        .await
        .map_err(|e| format!("Could not read {name}: {e}"))?;
    check_unpack_budget(&name, unpacked, &[staging, mods_dir])?;
    crate::backend::downloads::extract::run_7z_extract(&seven_zip, archive, staging, |p| {
        if let Some((message, from, to)) = options.progress {
            let percent = from + (to - from) * (p.clamp(0.0, 100.0) / 100.0);
            publish_progress(app, game_id, message, percent.clamp(1.0, 99.0));
        }
    })
    .await
    .map_err(|e| format!("Could not extract {name}: {e}"))?;
    let scan_dir = staging.to_path_buf();
    if let Ok(Some(link)) =
        host::spawn_blocking(move || super::fs_util::find_link(&scan_dir)).await
    {
        log::warn!("mods: refused {name}, which unpacked a link at {}", link.display());
        return Err(format!(
            "{name} contains a shortcut link to another folder, which mods never need, so Peebify did not install it."
        ));
    }

    let archive_stem = archive
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "Mod".to_string());
    let staging_dir = staging.to_path_buf();
    let target_dir = mods_dir.to_path_buf();
    let label = options.label.map(str::trim).filter(|l| !l.is_empty());
    let blocking_label = label.map(str::to_string);
    let disabled = options.disabled;
    let _placing = lock_installs(game_id).await;
    let placed = host::spawn_blocking(move || {
        place_extracted(&staging_dir, &target_dir, &archive_stem, blocking_label.as_deref(), disabled)
    })
    .await
    .map_err(|e| format!("Could not place the mod: {e}"))??;

    let folders: Vec<PathBuf> = placed.iter().map(|(folder, ..)| mods_dir.join(folder)).collect();
    let variant_dir = mods_dir.parent().unwrap_or(mods_dir).to_path_buf();
    let rules = super::optimizer::Rules::of(game_profiles::profile(game_id), &variant_dir);
    let tidied = host::spawn_blocking(move || {
        folders.iter().map(|folder| super::optimizer::tidy(folder, &rules)).collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    for report in tidied.iter().filter(|report| !report.is_empty()) {
        log::info!("mods: {}", report.summary(game_id));
    }

    let mut installed = Vec::new();
    let mut total_bytes = 0u64;
    for (folder, size, relative, display) in placed {
        let mut folder_source = source.clone();
        if let Some(map) = folder_source.as_object_mut() {
            map.insert("root".to_string(), Value::String(relative));
            if let Some(label) = label {
                map.insert("label".to_string(), json!(label));
            }
        }
        record_metadata(
            app,
            game_id,
            &folder,
            json!({
                "modId": uuid::Uuid::new_v4().to_string(),
                "name": display,
                "source": folder_source,
                "installedAt": chrono::Utc::now().to_rfc3339(),
                "version": source.get("version").cloned().unwrap_or(Value::Null),
                "thumbnailUrl": source.get("thumbnailUrl").cloned().unwrap_or(Value::Null),
                "sizeBytes": size,
            }),
        );
        total_bytes += size;
        installed.push(folder);
    }

    log::info!(
        "mods: installed {installed:?} for {game_id} from {name} ({total_bytes} bytes, {} ms)",
        started.elapsed().as_millis()
    );
    Ok(installed)
}

type Placed = Vec<(String, u64, String, String)>;

// Moves each mod found in the unpacked archive into its own new folder, undoing all on failure.
fn place_extracted(
    staging: &Path,
    mods_dir: &Path,
    archive_stem: &str,
    label: Option<&str>,
    disabled: bool,
) -> Result<Placed, String> {
    let label = label.map(str::trim).filter(|l| !l.is_empty());
    remove_mac_metadata(staging, 0);
    let mut roots = Vec::new();
    find_mod_roots(staging, 0, &mut roots);
    if roots.is_empty() {
        return Err(
            "That file doesn't look like a mod. There was no .ini file inside it.".to_string(),
        );
    }
    for root_path in &roots {
        if let Some(name) = rogue_config_in(root_path) {
            return Err(format!(
                "This archive contains a 3DMigoto config ({name}), not a mod, so Peebify did not install it."
            ));
        }
    }

    let mut placed = Vec::new();
    for root_path in &roots {
        let raw_name = if roots.len() == 1 {
            label.unwrap_or(archive_stem).to_string()
        } else {
            root_path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| archive_stem.to_string())
        };
        let desired = sanitize_folder_name(&raw_name);
        let folder = match claim_folder(mods_dir, &desired) {
            Ok(folder) if disabled => disabled_name(&folder),
            Ok(folder) => folder,
            Err(e) => {
                take_back_placed(mods_dir, &placed);
                return Err(e);
            }
        };
        let target = mods_dir.join(&folder);
        if let Err(e) = place_mod(root_path, &target) {
            take_back_placed(mods_dir, &placed);
            return Err(e);
        }
        let size = super::fs_util::directory_size(&target);
        let relative = root_path
            .strip_prefix(staging)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let display = match label {
            Some(label) if roots.len() == 1 => label.to_string(),
            Some(label) => format!("{label} ({raw_name})"),
            None => display_name_of(&folder).to_string(),
        };
        placed.push((folder, size, relative, display));
    }
    Ok(placed)
}

// Removes folders placed by an install that failed, switching them off when they cannot be removed.
fn take_back_placed(mods_dir: &Path, placed: &Placed) {
    for (folder, ..) in placed {
        let path = mods_dir.join(folder);
        let Err(e) = remove_dir_with_retry(&path) else {
            continue;
        };
        let parked = mods_dir.join(disabled_name(display_name_of(folder)));
        match rename_with_retry(&path, &parked) {
            Ok(()) => log::warn!(
                "mods: \"{folder}\" from an install that did not finish could not be removed ({e}), so it was switched off"
            ),
            Err(off) => log::error!(
                "mods: \"{folder}\" from an install that did not finish could not be removed ({e}) or switched off ({off})"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tests::scratch;

    #[cfg(windows)]
    #[test]
    fn a_failed_copy_leaves_no_partial_mod() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = scratch("partial");
        let source = dir.join("source");
        std::fs::create_dir_all(&source).unwrap();
        std::fs::write(source.join("a.ini"), b"[x]").unwrap();
        std::fs::write(source.join("b.dds"), b"data").unwrap();
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(source.join("b.dds"))
            .unwrap();
        std::fs::create_dir_all(dir.join("Mods")).unwrap();
        let folder = claim_folder(&dir.join("Mods"), "Keqing").unwrap();
        let destination = dir.join("Mods").join(folder);
        assert!(place_mod(&source, &destination).is_err());
        assert!(!destination.exists());
        drop(lock);
        assert!(source.join("a.ini").is_file());
        assert!(source.join("b.dds").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_single_root_takes_the_display_label() {
        let dir = scratch("label");
        let staging = dir.join("staging");
        std::fs::create_dir_all(staging.join("Release")).unwrap();
        std::fs::write(staging.join("Release").join("mod.ini"), b"[x]").unwrap();
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let placed =
            place_extracted(&staging, &mods_dir, "Release", Some("Keqing: Summer"), false).unwrap();
        assert_eq!(placed[0].0, "Keqing_ Summer");
        assert_eq!(placed[0].3, "Keqing: Summer");
        assert!(mods_dir.join("Keqing_ Summer").join("mod.ini").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn several_roots_keep_their_folders_and_name_the_label() {
        let dir = scratch("roots");
        let staging = dir.join("staging");
        for root in ["Body", "Hair"] {
            std::fs::create_dir_all(staging.join(root)).unwrap();
            std::fs::write(staging.join(root).join("mod.ini"), b"[x]").unwrap();
        }
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let mut placed =
            place_extracted(&staging, &mods_dir, "pack", Some("Ellen"), false).unwrap();
        placed.sort();
        assert_eq!(placed[0].0, "Body");
        assert_eq!(placed[0].3, "Ellen (Body)");
        assert_eq!(placed[1].3, "Ellen (Hair)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replaced_copies_are_restored_or_removed() {
        let dir = scratch("sweep");
        let mods = dir.join("Mods");
        std::fs::create_dir_all(mods.join("Kept")).unwrap();
        let orphaned = dir.join(replaced_copy_name("Lost", 1));
        let stale = dir.join(replaced_copy_name("Kept", 1));
        let fresh_stamp = chrono::Utc::now().timestamp_millis();
        let fresh = dir.join(replaced_copy_name("Kept", fresh_stamp));
        for path in [&orphaned, &stale, &fresh] {
            std::fs::create_dir_all(path).unwrap();
        }

        sweep_replaced_in(&mods, REPLACED_MAX_AGE);
        assert!(mods.join("Lost").is_dir());
        assert!(!orphaned.exists());
        assert!(!stale.exists());
        assert!(fresh.exists());

        sweep_replaced_in(&mods, std::time::Duration::ZERO);
        assert!(!fresh.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_listing_is_totalled_after_its_header() {
        let listing = "Listing archive: pack.zip\n\n--\nPath = pack.zip\nType = zip\nPhysical Size = 900\n\n----------\nPath = a.ini\nFolder = -\nSize = 100\nPacked Size = 40\n\nPath = dir\nFolder = +\nSize = 0\n\nPath = dir/b.buf\nSize = 2500\r\n";
        let mut tally = Unpacked::default();
        for line in listing.lines() {
            tally.read_line(line);
        }
        assert_eq!(tally.bytes, 2600);
        assert_eq!(tally.entries, 3);
    }

    #[test]
    fn a_decompression_bomb_is_refused() {
        let bomb = Unpacked {
            bytes: MAX_UNPACKED_BYTES + 1,
            entries: 1,
            listing: true,
        };
        assert!(check_unpack_budget("bomb.zip", bomb, &[]).is_err());
        let swarm = Unpacked {
            bytes: 1,
            entries: MAX_UNPACKED_ENTRIES + 1,
            listing: true,
        };
        assert!(check_unpack_budget("swarm.zip", swarm, &[]).is_err());
        let fine = Unpacked {
            bytes: 10,
            entries: 2,
            listing: true,
        };
        assert!(check_unpack_budget("fine.zip", fine, &[]).is_ok());
    }

    #[test]
    fn macos_metadata_is_not_installed() {
        let dir = scratch("macosx");
        let staging = dir.join("staging");
        std::fs::create_dir_all(staging.join("Keqing")).unwrap();
        std::fs::write(staging.join("Keqing").join("mod.ini"), b"[x]").unwrap();
        std::fs::write(staging.join("Keqing").join("._mod.ini"), b"\x00\x05\x16\x07").unwrap();
        std::fs::create_dir_all(staging.join("__MACOSX").join("Keqing")).unwrap();
        std::fs::write(
            staging.join("__MACOSX").join("Keqing").join("._mod.ini"),
            b"\x00\x05\x16\x07",
        )
        .unwrap();
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        let placed = place_extracted(&staging, &mods_dir, "Keqing", None, false).unwrap();
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].0, "Keqing");
        assert!(mods_dir.join("Keqing").join("mod.ini").is_file());
        assert!(!mods_dir.join("Keqing").join("._mod.ini").exists());

        let flat = dir.join("flat");
        std::fs::create_dir_all(flat.join("__MACOSX")).unwrap();
        std::fs::write(flat.join("mod.ini"), b"[x]").unwrap();
        std::fs::write(flat.join("__MACOSX").join("._mod.ini"), b"\x00").unwrap();
        let placed = place_extracted(&flat, &mods_dir, "Ellen", None, false).unwrap();
        assert_eq!(placed[0].0, "Ellen");
        assert!(!mods_dir.join("Ellen").join("__MACOSX").exists());

        let mut roots = Vec::new();
        let only_meta = dir.join("only-meta");
        std::fs::create_dir_all(only_meta.join("__MACOSX").join("X")).unwrap();
        std::fs::write(only_meta.join("__MACOSX").join("X").join("._a.ini"), b"\x00").unwrap();
        find_mod_roots(&only_meta, 0, &mut roots);
        assert!(roots.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn a_failed_pack_install_takes_back_the_parts_it_placed() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = scratch("pack-rollback");
        let staging = dir.join("staging");
        for root in ["Body", "Hair"] {
            std::fs::create_dir_all(staging.join(root)).unwrap();
            std::fs::write(staging.join(root).join("mod.ini"), b"[x]").unwrap();
        }
        std::fs::write(staging.join("Hair").join("b.dds"), b"data").unwrap();
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(staging.join("Hair").join("b.dds"))
            .unwrap();
        let mods_dir = dir.join("Mods");
        std::fs::create_dir_all(&mods_dir).unwrap();
        assert!(place_extracted(&staging, &mods_dir, "pack", Some("Ellen"), false).is_err());
        drop(lock);
        let left: Vec<String> = std::fs::read_dir(&mods_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(left.is_empty(), "left behind: {left:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
