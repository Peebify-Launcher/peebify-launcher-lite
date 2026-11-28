// ------------ File Validator and Install Records ------------
// Checks installed files by size and checksum on a few worker threads and hands back the ones to repair.
// Also keeps what an install leaves in its folder: the ownership marker, the install record and the version file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;
use peebify_transfer::part::discard_part;
use peebify_transfer::Sealed;
use serde_json::{json, Value};

use crate::backend::library::game_profiles;
use crate::backend::system::fs_util::manifest_key;
use crate::backend::system::host;
use super::engine::{stray_artifact, JobCore, JobKind};
use super::manifest::{Entry, Hash, Source};
use super::queue::{Phase, Update};

mod record;
pub(super) use record::{
    forget_record, hold_record, keep_tidied, modified_nanos, on_disk_stamp, record_install, Tidied, Unknown,
    INSTALL_RECORD_FILE, LOCAL_INDEX_FILE,
};
pub(in crate::backend) use record::{recorded, Record, RecordEntry, Triage};

const LOGGED_INVALID_FILES: usize = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileCheck {
    Valid,
    Missing,
    SizeMismatch,
    HashMismatch,
    Unreadable,
}

impl FileCheck {
    // Returns the words the log uses for this check result, such as fails the checksum.
    pub(crate) fn describe(self) -> &'static str {
        match self {
            FileCheck::Valid => "is valid",
            FileCheck::Missing => "is missing",
            FileCheck::SizeMismatch => "has the wrong size",
            FileCheck::HashMismatch => "fails the checksum",
            FileCheck::Unreadable => "could not be read",
        }
    }
}

pub struct FileValidator;

impl FileValidator {
    // Checks one file against its expected size and checksum, checking by size alone when none is given.
    pub fn check(
        path: &Path,
        expected_size: u64,
        expected_md5: &str,
        cancelled: Option<&AtomicBool>,
        on_progress: impl FnMut(u64),
    ) -> Result<FileCheck, String> {
        Self::hashed(path, expected_size, expected_md5, cancelled, on_progress).map(|(check, _)| check)
    }

    // Checks one file and also returns the checksum it computed, erroring only when cancelled.
    pub fn hashed(
        path: &Path,
        expected_size: u64,
        expected_md5: &str,
        cancelled: Option<&AtomicBool>,
        mut on_progress: impl FnMut(u64),
    ) -> Result<(FileCheck, Option<String>), String> {
        let meta = match std::fs::metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((FileCheck::Missing, None)),
            Err(e) => {
                log::debug!("validate: could not stat {}: {e}", path.display());
                return Ok((FileCheck::Unreadable, None));
            }
        };
        if meta.len() != expected_size {
            return Ok((FileCheck::SizeMismatch, None));
        }
        if expected_md5.is_empty() {
            return Ok((FileCheck::Valid, None));
        }

        match crate::backend::system::fs_util::checksum_file(
            path,
            expected_md5,
            &mut || cancelled.is_some_and(|flag| flag.load(Ordering::SeqCst)),
            &mut |n| on_progress(n),
        ) {
            Ok(actual) if crate::backend::system::fs_util::checksum_matches(expected_md5, &actual) => {
                Ok((FileCheck::Valid, Some(actual)))
            }
            Ok(actual) => Ok((FileCheck::HashMismatch, Some(actual))),
            Err(e) if e == crate::backend::system::fs_util::CANCELLED_MSG => {
                Err("Validation cancelled".to_string())
            }
            Err(e) => {
                log::warn!("validate: {e}");
                Ok((FileCheck::Unreadable, None))
            }
        }
    }
}

// ------------ Hashed Files ------------
// Checksums a check already read, with each file's size and time then, so a later step can skip a reread.
// An answer holds only while the file keeps that size and time, and only for a checksum of the same kind.
#[derive(Clone, Debug, Default)]
pub(super) struct Hashed(HashMap<String, Vec<((u64, u64), String)>>);

impl Hashed {
    // Remembers a checksum read for a file at the given size and modified time.
    pub(super) fn note(&mut self, key: String, stamp: (u64, u64), actual: String) {
        self.0.entry(key).or_default().push((stamp, actual));
    }

    // Adds every checksum another check learned to this one.
    pub(super) fn extend(&mut self, other: Hashed) {
        for (key, seen) in other.0 {
            self.0.entry(key).or_default().extend(seen);
        }
    }

    // Tells whether a file at this stamp is known to match the hash, or None when nothing fits to ask.
    pub(super) fn knows(&self, key: &str, stamp: Option<(u64, u64)>, hash: Hash) -> Option<bool> {
        let (stamp, expected) = (stamp?, hash.expected());
        let same_kind = |actual: &str| std::mem::discriminant(&Hash::parse(actual)) == std::mem::discriminant(&hash);
        let seen = self.0.get(key)?.iter().filter(|(at, actual)| *at == stamp && same_kind(actual));
        let mut answers = seen.map(|(_, actual)| actual.eq_ignore_ascii_case(&expected)).peekable();
        answers.peek()?;
        Some(answers.all(|matched| matched))
    }
}

pub(super) struct Checked {
    pub(super) invalid: Vec<Entry>,
    pub(super) hashed: Hashed,
}

// Checks the files on worker threads with progress and returns the ones missing or wrong.
pub(super) async fn check_files(
    job: &Arc<JobCore>,
    dir: &Path,
    files: Vec<Entry>,
    quick: bool,
    status: &str,
    after_fetch: bool,
) -> Result<Vec<(Entry, FileCheck)>, String> {
    check_hashing(job, dir, files, quick, status, after_fetch).await.map(|(flagged, _)| flagged)
}

// Checks the files with progress, returning the bad ones and the checksums it read along the way.
pub(super) async fn check_hashing(
    job: &Arc<JobCore>,
    dir: &Path,
    files: Vec<Entry>,
    quick: bool,
    status: &str,
    after_fetch: bool,
) -> Result<(Vec<(Entry, FileCheck)>, Hashed), String> {
    let total = files.len();
    let total_bytes: u64 = files.iter().map(|f| f.size).sum();
    job.tracker.begin("validating", total_bytes as f64, total, None);
    log::info!(
        "{}: checking {total} files ({:.2} GB){}.",
        job.profile_id(),
        peebify_transfer::progress::gib(total_bytes as f64),
        if quick { " by size" } else { "" }
    );
    let started = Instant::now();
    let report: Arc<dyn Fn() + Send + Sync> = {
        let (job, status) = (Arc::clone(job), status.to_string());
        Arc::new(move || {
            if !job.tracker.should_update_ui() {
                return;
            }
            if after_fetch {
                job.send_progress(Update::new(Phase::Verifying).kind("verify"), &status, json!({}));
            } else {
                job.report_scan(&status);
            }
        })
    };
    let workers = match job.kind {
        JobKind::Repair => peebify_transfer::cores().min(8),
        _ => crate::backend::system::platform::validation_workers(),
    };
    let (dir, worker_job, worker_report) = (dir.to_path_buf(), Arc::clone(job), Arc::clone(&report));
    let flagged = host::spawn_blocking(move || {
        let (job, report) = (worker_job, worker_report);
        let cancelled = job.gate.flag();
        par_scan(&files, workers, "validation worker", Vec::new, |scratch, file| {
            job.block_while_paused();
            if cancelled.load(Ordering::SeqCst) {
                return Err("Validation cancelled".to_string());
            }
            let path = match crate::backend::system::fs_util::safe_join(&dir, &file.path) {
                Ok(path) => path,
                Err(e) => {
                    log::warn!("validate: skipping a file: {e}");
                    return Ok(None);
                }
            };
            let mut hashed = 0u64;
            let mut on_progress = |chunk: u64| {
                hashed += chunk;
                job.tracker.update_validation_progress(chunk as f64);
                report();
                job.block_while_paused();
            };
            let (flagged, noted) = match &file.source {
                Source::Chunks { .. } => (super::manifest::scan_chunks(&path, file, scratch, cancelled, &mut on_progress)?, None),
                Source::Segments { .. } => {
                    (super::manifest::scan_segments(&path, file, quick, scratch, cancelled, &mut on_progress)?, None)
                }
                _ => {
                    let expected = if quick { String::new() } else { file.hash.expected() };
                    let stamp = on_disk_stamp(&dir, &file.path);
                    let (check, actual) = FileValidator::hashed(&path, file.size, &expected, Some(cancelled), &mut on_progress)?;
                    let noted = stamp.zip(actual).map(|(stamp, actual)| (manifest_key(&file.path), stamp, actual));
                    ((check != FileCheck::Valid).then(|| (file.clone(), check)), noted)
                }
            };
            let unreported = file.size.saturating_sub(hashed);
            if unreported > 0 {
                job.tracker.update_validation_progress(unreported as f64);
            }
            report();
            Ok((flagged.is_some() || noted.is_some()).then_some((flagged, noted)))
        })
    })
    .await
    .map_err(|e| format!("validation worker panicked: {e}"))??;
    let mut hashed = Hashed::default();
    let flagged: Vec<(Entry, FileCheck)> = flagged
        .into_iter()
        .filter_map(|(flagged, noted)| {
            if let Some((key, stamp, actual)) = noted {
                hashed.note(key, stamp, actual);
            }
            flagged
        })
        .collect();

    job.tracker.force_next_update();
    report();
    let count = |kind: FileCheck| flagged.iter().filter(|(_, check)| *check == kind).count();
    log::info!(
        "{}: checked {total} files in {:.1}s, {} invalid ({} missing, {} wrong size, {} bad checksum, {} unreadable).",
        job.profile_id(),
        started.elapsed().as_secs_f64(),
        flagged.len(),
        count(FileCheck::Missing),
        count(FileCheck::SizeMismatch),
        count(FileCheck::HashMismatch),
        count(FileCheck::Unreadable),
    );
    for (file, check) in flagged.iter().take(LOGGED_INVALID_FILES) {
        log::info!("Invalid file: {} {}", file.path, check.describe());
    }
    if flagged.len() > LOGGED_INVALID_FILES {
        log::info!("{} more invalid files are not listed.", flagged.len() - LOGGED_INVALID_FILES);
    }
    Ok((flagged, hashed))
}

// Runs a scan over the items on several threads and returns what it found in item order.
pub(super) fn par_scan<T, S, R>(
    items: &[T],
    workers: usize,
    label: &str,
    init: impl Fn() -> S + Sync,
    scan: impl Fn(&mut S, &T) -> Result<Option<R>, String> + Sync,
) -> Result<Vec<R>, String>
where
    T: Sync,
    R: Send,
{
    let workers = workers.min(items.len()).max(1);
    let cursor = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let first_error: Mutex<Option<String>> = Mutex::new(None);
    let fail = |e: String| {
        stop.store(true, Ordering::SeqCst);
        let mut slot = first_error.lock();
        if slot.is_none() {
            *slot = Some(e);
        }
    };
    let mut collected: Vec<(usize, R)> = Vec::new();
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    let mut state = init();
                    let mut local: Vec<(usize, R)> = Vec::new();
                    while !stop.load(Ordering::SeqCst) {
                        let index = cursor.fetch_add(1, Ordering::SeqCst);
                        let Some(item) = items.get(index) else {
                            break;
                        };
                        match scan(&mut state, item) {
                            Ok(Some(found)) => local.push((index, found)),
                            Ok(None) => {}
                            Err(e) => {
                                fail(e);
                                break;
                            }
                        }
                    }
                    local
                })
            })
            .collect();
        for handle in handles {
            match handle.join() {
                Ok(local) => collected.extend(local),
                Err(_) => fail(format!("{label} panicked")),
            }
        }
    });
    if let Some(e) = first_error.into_inner() {
        return Err(e);
    }
    collected.sort_by_key(|(index, _)| *index);
    Ok(collected.into_iter().map(|(_, found)| found).collect())
}

// ------------ Install Folder Bookkeeping ------------
// Marks the install folder as ours, sweeps leftover part files the clean-up can prove are Peebify's, and writes the
// game's own config files.
pub(in crate::backend) const GAME_CONFIG_FILE: &str = "launcherDownloadConfig.json";
pub(in crate::backend) const INSTALL_MARKER_FILE: &str = ".peebify-install";

// Tells whether a folder exists and holds nothing.
fn dir_is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(false)
}

// Checks the install folder is writable and short enough, then marks it as this game's install.
pub(super) fn prepare_install_dir(install_path: &Path, game_id: &str) -> Result<(), String> {
    let owned_dir = !install_path.exists() || dir_is_empty(install_path);

    let profile = game_profiles::profile(game_id);
    if let Some(too_deep) = game_profiles::path_budget_error(install_path, profile) {
        if owned_dir {
            return Err(too_deep);
        }
        log::warn!(
            "{} is installed at {} ({} characters), which is deeper than the {} this game can work from. {too_deep}",
            game_profiles::display_name(profile),
            install_path.display(),
            game_profiles::root_len(install_path),
            game_profiles::max_install_root_len(profile),
        );
    }

    let not_writable = |e: &std::io::Error| {
        if crate::backend::system::fs_util::is_access_denied(e) {
            log::warn!("{} is not writable: {e}", install_path.display());
            crate::backend::system::fs_util::not_writable_message(install_path)
        } else {
            crate::backend::system::fs_util::fmt_io(
                &format!("Could not prepare {}", install_path.display()),
                e,
            )
        }
    };
    crate::backend::system::fs_util::probe_writable(install_path).map_err(|e| not_writable(&e))?;

    let marker = install_path.join(INSTALL_MARKER_FILE);
    if marker.exists() {
        let owner = read_install_marker(install_path)
            .and_then(|m| m.get("gameId").and_then(Value::as_str).map(str::to_string));
        if owner.as_deref() == Some(game_id) {
            return Ok(());
        }
        log::warn!(
            "Replacing the install marker in {} (it was for {}).",
            install_path.display(),
            owner.as_deref().unwrap_or("an unknown game")
        );
    }
    let payload = json!({
        "gameId": game_id,
        "ownedDir": owned_dir,
        "startedAt": chrono::Utc::now().to_rfc3339(),
    });
    let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    match std::fs::write(&marker, text) {
        Ok(()) => {}
        Err(e) if crate::backend::system::fs_util::is_access_denied(&e) => return Err(not_writable(&e)),
        Err(e) => log::warn!("Could not write install marker {}: {e}", marker.display()),
    }
    Ok(())
}

// Removes the install marker from a folder, staying quiet when there is none.
pub(in crate::backend) fn clear_install_marker(install_path: &Path) {
    let marker = install_path.join(INSTALL_MARKER_FILE);
    if let Err(e) = std::fs::remove_file(&marker) {
        if e.kind() != std::io::ErrorKind::NotFound {
            log::warn!("Could not remove install marker {}: {e}", marker.display());
        }
    }
}

// Reads the install marker in a folder, or None when it is missing or broken.
fn read_install_marker(install_path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(install_path.join(INSTALL_MARKER_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

// Tells whether Peebify made the install folder itself, or None when it has no marker.
pub(in crate::backend) fn install_marker_owns_dir(install_path: &Path) -> Option<bool> {
    let marker = read_install_marker(install_path)?;
    Some(
        marker
            .get("ownedDir")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    )
}

// Lists every file under a folder.
fn list_paths(dir: &Path) -> Vec<PathBuf> {
    crate::backend::system::fs_util::list_files(dir).into_iter().map(|(path, _)| path).collect()
}

// Tells whether the marker says Peebify made the folder for this very game.
fn marker_owns_dir_for(marker: &Value, game_id: &str) -> bool {
    marker.get("ownedDir").and_then(Value::as_bool).unwrap_or(false)
        && marker.get("gameId").and_then(Value::as_str) == Some(game_id)
}

pub(super) const PATCH_SUFFIX: &str = ".peebify-patch";
pub(super) const STAGED_SUFFIX: &str = ".peebify-new";
pub(super) const PENDING_SUFFIX: &str = ".peebify-pending";

pub(super) const PART_ARTIFACT_SUFFIXES: &[&str] = &[
    ".part",
    ".part.segments.json",
    ".part.segments.json.tmp",
    ".part.id.json",
    ".part.id.json.tmp",
    ".peebify_tmp",
    ".peebify-tmp",
    ".peebify-part",
    ".peebify-zip",
    STAGED_SUFFIX,
    PATCH_SUFFIX,
];

// Tells whether a file name is a part or staging file a download leaves while it works.
fn is_part_artifact(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    PART_ARTIFACT_SUFFIXES
        .iter()
        .any(|suffix| name.len() > suffix.len() && name.ends_with(suffix))
}

// Returns the keys of every file the install record lists.
fn recorded_keys(install_path: &Path) -> HashSet<String> {
    Record::load(install_path).files().iter().map(|file| manifest_key(&file.path)).collect()
}

// Removes abandoned part files older than the given age that the record does not list, with counts.
pub(in crate::backend) fn sweep_orphaned_parts(
    install_path: &Path,
    min_age: std::time::Duration,
) -> (u64, u64) {
    if !install_path.is_dir() {
        return (0, 0);
    }

    let files = list_paths(install_path);
    let recorded = recorded_keys(install_path);

    let mut removed_files = 0u64;
    let mut removed_bytes = 0u64;
    for file in files.iter().filter(|f| is_part_artifact(f) && stray_artifact(install_path, f, &recorded)) {
        let Ok(meta) = std::fs::symlink_metadata(file) else {
            continue;
        };
        let stale = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age >= min_age);
        if !stale {
            continue;
        }
        let size = meta.len();
        match std::fs::remove_file(file) {
            Ok(()) => {
                removed_files += 1;
                removed_bytes += size;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("Part sweep: could not remove {}: {e}", file.display()),
        }
    }

    if removed_files > 0 {
        log::info!(
            "Part sweep: removed {removed_files} abandoned part file(s), {:.2} GB from {}.",
            removed_bytes as f64 / 1e9,
            install_path.display()
        );
    }
    (removed_files, removed_bytes)
}

// Removes an unfinished install, the whole folder when Peebify made it, otherwise only its part files.
pub(super) fn discard_partial_install_for(install_path: &Path, game_id: &str) -> (u64, u64) {
    let Some(marker) = read_install_marker(install_path) else {
        log::info!(
            "Discard: no install marker at {}; leaving the folder untouched.",
            install_path.display()
        );
        return (0, 0);
    };
    let owned_dir = marker_owns_dir_for(&marker, game_id);

    let mut files = list_paths(install_path);
    if !owned_dir {
        let recorded = recorded_keys(install_path);
        files.retain(|f| {
            (is_part_artifact(f) && stray_artifact(install_path, f, &recorded))
                || f.file_name().is_some_and(|n| n == INSTALL_MARKER_FILE)
        });
    }

    let mut removed_files = 0u64;
    let mut removed_bytes = 0u64;
    for file in &files {
        let size = std::fs::metadata(file).map(|m| m.len()).unwrap_or(0);
        match std::fs::remove_file(file) {
            Ok(()) => {
                removed_files += 1;
                removed_bytes += size;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("Discard: could not remove {}: {e}", file.display()),
        }
    }

    if owned_dir {
        if let Err(e) = std::fs::remove_dir_all(install_path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                log::warn!("Discard: could not remove {}: {e}", install_path.display());
            }
        }
    }

    log::info!(
        "Discard: removed {removed_files} file(s), {:.2} GB from {} (owned={owned_dir}).",
        removed_bytes as f64 / 1e9,
        install_path.display()
    );
    (removed_files, removed_bytes)
}

// Reads the entries of a saved resource index file, or an empty list when it is missing or broken.
pub(super) fn read_index_file(path: &Path) -> Vec<Entry> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    data.get("resource")
        .or_else(|| data.get("resources"))
        .and_then(|v| v.as_array())
        .map(|list| list.iter().map(|v| Entry::from_json(v, "")).collect())
        .unwrap_or_default()
}

// Saves the local resource index used for quick repair, doing nothing for an empty list.
pub(super) fn write_local_index(dir: &Path, files: &[Entry]) {
    if files.is_empty() {
        return;
    }
    let listed: Vec<Value> = files.iter().map(Entry::to_json).collect();
    let text = serde_json::to_string_pretty(&json!({ "resource": listed })).unwrap_or_default();
    match crate::backend::system::fs_util::write_atomic(&dir.join(LOCAL_INDEX_FILE), text.as_bytes()) {
        Ok(()) => log::info!("Local game resources index saved for quick repair."),
        Err(e) => log::error!("Failed to save local resources index: {e}"),
    }
}

// ------------ Version File ------------
// launcherDownloadConfig.json, which the game's official launcher reads, names the installed version.

// Writes the version file the game's official launcher reads.
pub fn update_game_config_file(
    sealed: &Sealed,
    install_path: &Path,
    version: &str,
) -> Result<(), String> {
    write_game_config(sealed, install_path, version, None, None)
}

// Writes the version file, with the app id and bundles when given.
pub(in crate::backend) fn write_game_config(
    _sealed: &Sealed,
    install_path: &Path,
    version: &str,
    app_id: Option<&str>,
    bundles: Option<Value>,
) -> Result<(), String> {
    let version = version.trim();
    let mut payload = match bundles {
        Some(bundles) => json!({ "version": version, "state": "", "bundles": bundles }),
        None => json!({ "version": version, "reUseVersion": "", "state": "" }),
    };
    if let Some(id) = app_id {
        payload["appId"] = json!(id);
    }
    let text = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    crate::backend::system::fs_util::write_atomic(&install_path.join(GAME_CONFIG_FILE), text.as_bytes())
}

// Returns the listed files that are missing or smaller or larger than their expected size.
pub(super) fn undersized_files(install_path: &Path, listed: Vec<(String, u64)>) -> HashSet<String> {
    listed
        .into_iter()
        .filter(|(dest, size)| {
            crate::backend::system::fs_util::safe_join(install_path, dest)
                .is_ok_and(|path| FileValidator::check(&path, *size, "", None, |_| {}) != Ok(FileCheck::Valid))
        })
        .map(|(dest, _)| dest)
        .collect()
}

// Removes the part files of the given download targets.
pub(super) fn remove_part_files(install_path: &Path, dests: &[String]) {
    for dest in dests {
        if let Ok(path) = crate::backend::system::fs_util::safe_join(install_path, dest) {
            discard_part(&path);
        }
    }
}
// ------------ Tests ------------
// File checks, the install marker, the install record with its migration and leftovers, scan records and part sweeps.
#[cfg(test)]
mod tests;
