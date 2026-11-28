// ------------ Finalize Clean-up ------------
// Removes what a finished job leaves: dropped files, earlier leftovers, Peebify's artifacts and publisher leftovers.
// Each removal is proven safe first, unknown files are only counted, and no file's contents are ever read.
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::backend::system::fs_util::{fmt_io, manifest_key, remove_empty_parents, safe_join};
use crate::backend::system::host;
use super::JobCore;
use super::super::manifest::{Before, Cx, Leftovers, Manifest, Publisher};
use super::super::validator::{
    modified_nanos, Record, RecordEntry, Tidied, Unknown, GAME_CONFIG_FILE, INSTALL_MARKER_FILE, INSTALL_RECORD_FILE, LOCAL_INDEX_FILE,
    PART_ARTIFACT_SUFFIXES, PENDING_SUFFIX,
};

const STATE_FILES: &[&str] = &[
    INSTALL_RECORD_FILE,
    INSTALL_MARKER_FILE,
    LOCAL_INDEX_FILE,
    GAME_CONFIG_FILE,
    "steam_appid.txt",
    "GameVersion.json",
    "reverse1999_version.ini",
    "launcher.settings",
    "Version.txt",
    ".peebify-gf2.json",
    "GENERAL_DATA.bin.bak",
    "UserEngine.ini",
];
const STATE_DIRS: &[&str] = &["launcherDownloadConfig"];
const USER_DIRS: &[&str] = &["Saved", "Persistent", "LocalStorage", "LocalCache", "ShaderCache", "D3DSCache", "Screenshots", "ScreenShot"];
const MOD_DIRS: &[&str] = &["Mods", "~mods", "LogicMods"];
const WRITTEN_ATOMICALLY: &[&str] = &[INSTALL_RECORD_FILE, LOCAL_INDEX_FILE, GAME_CONFIG_FILE];
const PART_SUFFIX: &str = ".part";
const PART_RECORDS: &[&str] = &[".segments.json", ".id.json"];
const LOCKED_RETRY_MS: u64 = 100;
const LOCKED_RETRIES: u32 = 5;
const LOCKED_BUDGET_MS: u64 = 2000;
const LOGGED_KEPT: usize = 25;
const PROGRESS_EVERY: usize = 64;
const MASS_DROP_BYTES: u64 = 1 << 30;

#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::backend) struct Cleaned {
    pub(in crate::backend) freed_bytes: u64,
    pub(in crate::backend) freed_files: u64,
    pub(in crate::backend) unknown_bytes: u64,
    pub(in crate::backend) unknown_files: u64,
    pub(in crate::backend) leftovers: Vec<RecordEntry>,
}

impl Cleaned {
    // Adds the bytes and files to what the clean-up freed.
    pub(in crate::backend) fn freed(&mut self, bytes: u64, files: u64) {
        self.freed_bytes += bytes;
        self.freed_files += files;
    }

    // Hands over the leftovers and unknown-file counts for the install record, emptying the leftover list.
    pub(in crate::backend) fn tidied(&mut self) -> Tidied {
        let unknown = Unknown { files: self.unknown_files, bytes: self.unknown_bytes };
        Tidied { leftovers: std::mem::take(&mut self.leftovers), unknown }
    }

    // Returns the freed and unknown counts for the job's final progress update.
    pub(in crate::backend) fn payload(&self) -> Value {
        json!({
            "freedBytes": self.freed_bytes,
            "freedFiles": self.freed_files,
            "unknownBytes": self.unknown_bytes,
            "unknownFiles": self.unknown_files,
        })
    }
}

// Sweeps the game folder after a job and returns what it freed, keeping all leftovers if the sweep fails.
pub(super) async fn finalize_cleanup<P: Publisher + ?Sized>(
    job: &Arc<JobCore>,
    publisher: &P,
    cx: &Cx<'_>,
    manifest: &Manifest,
    before: Before,
    unremoved: Vec<RecordEntry>,
    repairing: bool,
) -> Cleaned {
    let hook = publisher.leftovers(cx, manifest, &before).await;
    let installed: Vec<Box<str>> = manifest.entries.iter().chain(&manifest.listed).map(|e| e.path.clone()).collect();
    let previous = if before.record.is_empty() && !installed.is_empty() {
        log::debug!(
            "{}: nothing is recorded for the installed version ({}), so its publisher is asked what it held.",
            job.profile_id(),
            before.version.as_deref().unwrap_or("unknown")
        );
        publisher.previous_files(cx, &before).await.unwrap_or_else(|e| {
            log::warn!("{}: could not list the files of the version installed before: {e}", job.profile_id());
            Vec::new()
        })
    } else {
        Vec::new()
    };
    let ledger: Vec<RecordEntry> = unremoved.into_iter().chain(before.record.leftovers().iter().cloned()).collect();
    let held: u64 = manifest.entries.iter().chain(&manifest.listed).map(|entry| entry.size).sum();
    let sweep = Sweep {
        dir: cx.dir.to_path_buf(),
        installed,
        ceiling: held.max(MASS_DROP_BYTES),
        parts: manifest.containers.iter().flat_map(|c| c.parts.iter().map(|p| p.path.clone())).collect(),
        recorded: before.record.files().to_vec(),
        ledger: ledger.clone(),
        previous: previous.iter().map(RecordEntry::of).collect(),
        hook,
        spare_current: repairing,
        playing: crate::backend::system::http::shared_transfer().is_playing(),
    };
    let worker = Arc::clone(job);
    let swept = host::spawn_blocking(move || {
        let report = |fraction: f64| {
            if !repairing {
                worker.report_finalizing(50.0 + 15.0 * fraction.clamp(0.0, 1.0));
            }
        };
        sweep.run(&|| worker.is_cancelled(), &report)
    })
    .await;
    swept.unwrap_or_else(|e| {
        log::warn!("{}: the clean-up did not finish: {e}", job.profile_id());
        Cleaned { leftovers: ledger, ..Cleaned::default() }
    })
}

// Reads the installed version and install record before a job changes the folder, empty if that fails.
pub(super) async fn installed_before<P: Publisher + ?Sized + 'static>(publisher: &Arc<P>, dir: &Path) -> Before {
    let (publisher, dir) = (Arc::clone(publisher), dir.to_path_buf());
    host::spawn_blocking(move || Before { version: publisher.installed_version(&dir), record: Record::load(&dir) })
        .await
        .unwrap_or_else(|_| Before { version: None, record: Record::default() })
}

// ------------ Sweep ------------
// The clean-up itself, on plain lists so it runs the same for every game: what the new build holds, what the record
// and its leftovers list, what the publisher names, and the folders those files live in.
pub(super) struct Sweep {
    pub(super) dir: PathBuf,
    pub(super) installed: Vec<Box<str>>,
    pub(super) ceiling: u64,
    pub(super) parts: Vec<Box<str>>,
    pub(super) recorded: Vec<RecordEntry>,
    pub(super) ledger: Vec<RecordEntry>,
    pub(super) previous: Vec<RecordEntry>,
    pub(super) hook: Leftovers,
    pub(super) spare_current: bool,
    pub(super) playing: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Proof {
    Recorded,
    Listed,
    Artifact,
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Removed(u64),
    Gone,
    Kept(&'static str),
    Failed(String),
}

#[derive(Default)]
struct Tally {
    files: u64,
    bytes: u64,
}

impl Tally {
    // Counts one more file of the given size.
    fn add(&mut self, bytes: u64) {
        self.files += 1;
        self.bytes += bytes;
    }
}

struct Remover<'a> {
    dir: &'a Path,
    real_dir: Option<PathBuf>,
    keep: &'a HashSet<String>,
    rules: Vec<String>,
    owned: Vec<String>,
    playing: bool,
    budget_ms: u64,
    kept_logged: usize,
    kept: u64,
}

// Formats bytes as gigabytes with two decimals for the logs.
fn gb(bytes: u64) -> String {
    format!("{:.2} GB", bytes as f64 / f64::from(1u32 << 30))
}

// Tells whether the name matches any of the names, ignoring case.
fn named(names: &[&str], part: &str) -> bool {
    names.iter().any(|name| name.eq_ignore_ascii_case(part))
}

// Tells whether the path is a launcher or version file, or lies in a launcher state folder.
fn is_state(key: &str) -> bool {
    let mut parts = key.rsplit('/');
    let name = parts.next().unwrap_or_default();
    named(STATE_FILES, name) || named(STATE_DIRS, name) || parts.any(|part| named(STATE_DIRS, part))
}

// Tells whether a folder on the path has one of the names, counting the last part only when whole.
fn inside(folders: &[&str], key: &str, whole: bool) -> bool {
    let mut parts = key.rsplit('/');
    if !whole {
        parts.next();
    }
    parts.any(|part| named(folders, part))
}

// Tells whether the path is a state file or sits in a saves, settings or mods folder.
fn guarded(key: &str) -> bool {
    is_state(key) || inside(USER_DIRS, key, false) || inside(MOD_DIRS, key, false)
}

// Tells whether the file must never be moved: a state file or anything in a mods folder.
pub(super) fn never_moved(key: &str) -> bool {
    is_state(key) || inside(MOD_DIRS, key, false)
}

// Tells whether the file's real name on disk matches the key exactly, not another spelling of it.
pub(super) fn spelled_as(real_dir: &Path, path: &Path, key: &str) -> bool {
    let real = std::fs::canonicalize(path).ok();
    real.as_deref().and_then(|real| real.strip_prefix(real_dir).ok()).is_some_and(|rel| manifest_key(&rel.to_string_lossy()) == key)
}

// Tells whether the entry is a symbolic link or another reparse point.
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

// Tells whether a folder between the game folder and the path is a link, true when outside it.
pub(super) fn behind_link(dir: &Path, path: &Path) -> bool {
    let Ok(rel) = path.strip_prefix(dir) else {
        return true;
    };
    let mut at = dir.to_path_buf();
    let mut parts: Vec<_> = rel.components().collect();
    parts.pop();
    for part in parts {
        at.push(part);
        match std::fs::symlink_metadata(&at) {
            Ok(meta) if meta.is_dir() && !is_link(&meta) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
            _ => return true,
        }
    }
    false
}

// Returns how many names link to the file, without following a link at the path itself.
fn link_count(path: &Path) -> std::io::Result<u32> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const SHARE_ALL: u32 = 7;
    const BACKUP_SEMANTICS_AND_OPEN_REPARSE_POINT: u32 = 0x0220_0000;
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(BACKUP_SEMANTICS_AND_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(info.nNumberOfLinks)
}

// Returns the folder part of a relative path, empty for a file at the top.
fn folder_of(rel: &str) -> String {
    let normal = rel.replace('\\', "/");
    let parts: Vec<&str> = normal.split('/').filter(|part| !part.is_empty() && *part != ".").collect();
    parts[..parts.len().saturating_sub(1)].join("/")
}

// Returns the file name a download artifact belongs to, or nothing when the name is not an artifact.
fn artifact_stem(name: &str) -> Option<&str> {
    let suffixes = PART_ARTIFACT_SUFFIXES.iter().chain(std::iter::once(&PENDING_SUFFIX));
    let stem = suffixes.filter_map(|suffix| name.strip_suffix(suffix)).find(|stem| !stem.is_empty());
    stem.or_else(|| name.strip_suffix(".tmp").filter(|stem| named(WRITTEN_ATOMICALLY, stem)))
}

// Tells whether an artifact may go: a bare part file needs a known file or a Peebify sidecar beside it.
fn part_proven(name: &str, stem: &str, known: bool, beside: impl Fn(&str) -> bool) -> bool {
    let bare_part = name.ends_with(PART_SUFFIX) && artifact_stem(stem).is_none();
    !bare_part || known || PART_RECORDS.iter().any(|record| beside(&format!("{name}{record}")))
}

impl Remover<'_> {
    // Tells whether the publisher says to keep the path or a folder holding it.
    fn ruled(&self, key: &str) -> bool {
        self.rules.iter().any(|rule| key == rule || key.strip_prefix(rule.as_str()).is_some_and(|rest| rest.starts_with('/')))
    }

    // Tells whether a sized, non-artifact file lies in a user folder the publisher says it owns.
    fn owns(&self, key: &str, proof: Proof, sized: bool) -> bool {
        let under = |rule: &String| key.strip_prefix(rule.as_str()).is_some_and(|rest| rest.starts_with('/'));
        sized && proof != Proof::Artifact && self.owned.iter().any(under)
    }

    // Returns why the file must be kept, or nothing when the rules allow removing it.
    fn refusal(&self, key: &str, proof: Proof, sized: bool, stamped: bool) -> Option<&'static str> {
        if key.is_empty() {
            return Some("it names no file");
        }
        if self.keep.contains(key) {
            return Some("the new build lists it");
        }
        if self.ruled(key) {
            return Some("the game keeps it");
        }
        if is_state(key) {
            return Some("it is a launcher or version file");
        }
        if inside(MOD_DIRS, key, false) {
            return Some("it sits in a mods folder");
        }
        if inside(USER_DIRS, key, false) && !(proof == Proof::Recorded && stamped) && !self.owns(key, proof, sized) {
            return Some("it sits in a folder of saves or settings");
        }
        None
    }

    // Tells whether the path's real spelling under the game folder matches the key.
    fn spelled(&self, path: &Path, key: &str) -> bool {
        self.real_dir.as_deref().is_some_and(|real_dir| spelled_as(real_dir, path, key))
    }

    // Removes a file if it is proven safe and logs the first few it keeps and why.
    fn remove(&mut self, rel: &str, size: Option<u64>, mtime: Option<u64>, proof: Proof) -> Outcome {
        let outcome = self.try_remove(rel, size, mtime, proof);
        if let Outcome::Kept(why) = &outcome {
            self.kept += 1;
            if proof != Proof::Artifact && self.kept_logged < LOGGED_KEPT {
                self.kept_logged += 1;
                log::info!("Clean-up kept {rel}: {why}.");
            }
        }
        outcome
    }

    // Removes the file only when it passes every check of name, place, size, time, spelling and links.
    fn try_remove(&mut self, rel: &str, size: Option<u64>, mtime: Option<u64>, proof: Proof) -> Outcome {
        let key = manifest_key(rel);
        if let Some(why) = self.refusal(&key, proof, size.is_some(), mtime.is_some()) {
            return Outcome::Kept(why);
        }
        let Ok(path) = safe_join(self.dir, rel) else {
            return Outcome::Kept("its path does not stay inside the game folder");
        };
        if behind_link(self.dir, &path) {
            return Outcome::Kept("it sits behind a link");
        }
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Outcome::Gone,
            Err(e) => return Outcome::Failed(fmt_io("could not be read", &e)),
        };
        if !meta.is_file() || is_link(&meta) {
            return Outcome::Kept("it is not a plain file");
        }
        if size.is_some_and(|size| size != meta.len()) {
            return Outcome::Kept("its size changed since it was installed");
        }
        if mtime.is_some_and(|mtime| modified_nanos(&meta) != Some(mtime)) {
            return Outcome::Kept("it was modified since it was installed");
        }
        if !self.spelled(&path, &key) {
            return Outcome::Kept("its name is another spelling of a file's real name");
        }
        match link_count(&path) {
            Ok(1) => {}
            Ok(_) => return Outcome::Kept("another name links to it"),
            Err(e) => return Outcome::Failed(fmt_io("could not be opened", &e)),
        }
        match self.delete(&path, &meta) {
            Ok(()) => {
                remove_empty_parents(&path, self.dir);
                Outcome::Removed(meta.len())
            }
            Err(e) => Outcome::Failed(e),
        }
    }

    // Deletes the file, clearing read-only and retrying briefly while locked unless a game runs.
    fn delete(&mut self, path: &Path, meta: &std::fs::Metadata) -> Result<(), String> {
        let read_only = |on: bool| {
            let mut perms = meta.permissions();
            perms.set_readonly(on);
            std::fs::set_permissions(path, perms).is_ok()
        };
        let (mut cleared, mut retries) = (false, 0u32);
        loop {
            let e = match std::fs::remove_file(path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => e,
            };
            let code = e.raw_os_error();
            if code == Some(5) && !cleared && meta.permissions().readonly() && read_only(false) {
                cleared = true;
                continue;
            }
            let locked = matches!(code, Some(32) | Some(33));
            if !locked || self.playing || retries >= LOCKED_RETRIES || self.budget_ms < LOCKED_RETRY_MS {
                if cleared {
                    read_only(true);
                }
                return Err(fmt_io("could not be removed", &e));
            }
            retries += 1;
            self.budget_ms -= LOCKED_RETRY_MS;
            std::thread::sleep(std::time::Duration::from_millis(LOCKED_RETRY_MS));
        }
    }

    // Removes a whole folder the publisher names, unless any file inside must be kept.
    fn remove_tree(&mut self, rel: &str) -> Option<Tally> {
        let key = manifest_key(rel);
        let holds_current = self.keep.iter().any(|kept| kept.strip_prefix(key.as_str()).is_some_and(|rest| rest.starts_with('/')));
        let user_folder = inside(USER_DIRS, &key, true) || inside(MOD_DIRS, &key, true);
        let refused = key.is_empty() || holds_current || self.ruled(&key) || is_state(&key) || user_folder;
        let path = safe_join(self.dir, rel).ok().filter(|_| !refused)?;
        let plain = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir() && !is_link(&meta));
        if behind_link(self.dir, &path) || !plain || !self.spelled(&path, &key) {
            return None;
        }
        let mut held = Tally::default();
        for (file, len) in crate::backend::system::fs_util::list_files(&path) {
            let inner = file.strip_prefix(self.dir).map(|rel| manifest_key(&rel.to_string_lossy())).unwrap_or_default();
            if inner.is_empty() || guarded(&inner) || self.ruled(&inner) {
                log::info!("Clean-up kept the folder {rel}: it holds {}.", file.display());
                return None;
            }
            held.add(len);
        }
        match std::fs::remove_dir_all(&path) {
            Ok(()) => {
                remove_empty_parents(&path, self.dir);
                Some(held)
            }
            Err(e) => {
                log::warn!("Clean-up could not remove the folder {rel}: {e}");
                None
            }
        }
    }
}

impl Sweep {
    // Runs the clean-up over the folder and returns what it freed, what is left and the unknown files.
    pub(super) fn run(self, cancelled: &dyn Fn() -> bool, progress: &dyn Fn(f64)) -> Cleaned {
        let key_of = |rel: &Box<str>| manifest_key(rel);
        let prune = !self.installed.is_empty();
        let keep: HashSet<String> = self.installed.iter().chain(&self.parts).map(key_of).collect();
        let mut remover = Remover {
            dir: &self.dir,
            real_dir: std::fs::canonicalize(&self.dir).ok(),
            keep: &keep,
            rules: self.hook.keep.iter().map(key_of).filter(|rule| !rule.is_empty()).collect(),
            owned: self.hook.owned.iter().map(key_of).filter(|rule| inside(USER_DIRS, rule, false)).collect(),
            playing: self.playing,
            budget_ms: LOCKED_BUDGET_MS,
            kept_logged: 0,
            kept: 0,
        };
        let mut cleaned = Cleaned::default();
        if !prune {
            cleaned.leftovers = self.ledger.clone();
        }

        let mut seen: HashSet<String> = HashSet::new();
        let mut dropped: Vec<&RecordEntry> = [&self.ledger, &self.recorded, &self.previous]
            .into_iter()
            .flatten()
            .filter(|_| prune)
            .filter(|file| {
                let key = manifest_key(&file.path);
                !keep.contains(&key) && seen.insert(key)
            })
            .collect();
        let waited: HashSet<String> = self.ledger.iter().map(|file| manifest_key(&file.path)).collect();
        let fresh = |file: &&RecordEntry| !waited.contains(&manifest_key(&file.path));
        let on_disk = |file: &RecordEntry| {
            let meta = safe_join(&self.dir, &file.path).ok().and_then(|path| std::fs::symlink_metadata(path).ok());
            meta.is_some_and(|meta| meta.is_file() && meta.len() == file.size)
        };
        let at_stake: u64 = dropped.iter().filter(|file| fresh(file) && on_disk(file)).map(|file| file.size).sum();
        if at_stake > self.ceiling {
            log::warn!(
                "Clean-up kept {} file(s) the new file list no longer names, {}: that is more than the new build holds, so the list is not believed.",
                dropped.iter().filter(|file| fresh(file)).count(),
                gb(at_stake)
            );
            dropped.retain(|file| !fresh(file));
        }
        let mut folders: BTreeMap<String, String> = BTreeMap::from([(String::new(), String::new())]);
        let mut known: HashSet<String> = HashSet::new();
        let listed = self.hook.files.iter().map(|file| &*file.path);
        let covered = self.installed.iter().chain(&self.parts).map(|path| &**path);
        let lists = [&self.ledger, &self.recorded, &self.previous].into_iter().flatten().map(|file| file.path.as_str());
        for rel in covered.chain(lists).chain(listed) {
            let folder = folder_of(rel);
            folders.entry(manifest_key(&folder)).or_insert(folder);
            known.insert(manifest_key(rel));
        }
        let total = (dropped.len() + self.hook.files.len() + self.hook.dirs.len() + folders.len()).max(1);
        let mut done = 0usize;
        let step = |done: &mut usize| {
            *done += 1;
            if *done % PROGRESS_EVERY == 0 {
                progress(*done as f64 / total as f64);
            }
        };

        let mut pruned = Tally::default();
        for file in dropped {
            if cancelled() {
                cleaned.leftovers.push(file.clone());
                continue;
            }
            match remover.remove(&file.path, Some(file.size), file.mtime, Proof::Recorded) {
                Outcome::Removed(bytes) => pruned.add(bytes),
                Outcome::Failed(why) => {
                    log::warn!("Clean-up: {} {why}, so the next update tries again.", file.path);
                    cleaned.leftovers.push(file.clone());
                }
                Outcome::Gone | Outcome::Kept(_) => {}
            }
            step(&mut done);
        }
        let changed = remover.kept;

        let (mut told, mut told_dirs) = (Tally::default(), 0u64);
        for file in &self.hook.files {
            if cancelled() {
                break;
            }
            match remover.remove(&file.path, file.size, None, Proof::Listed) {
                Outcome::Removed(bytes) => told.add(bytes),
                Outcome::Failed(why) => log::warn!("Clean-up: {} {why}.", file.path),
                Outcome::Gone | Outcome::Kept(_) => {}
            }
            step(&mut done);
        }
        for rel in &self.hook.dirs {
            if cancelled() {
                break;
            }
            if let Some(held) = remover.remove_tree(rel) {
                told.files += held.files;
                told.bytes += held.bytes;
                told_dirs += 1;
            }
            step(&mut done);
        }

        let waiting_keys: HashSet<String> = cleaned.leftovers.iter().map(|file| manifest_key(&file.path)).collect();
        let game_folders: HashSet<String> = self.installed.iter().map(|path| manifest_key(&folder_of(path))).collect();
        let (mut artifacts, mut unknown) = (Tally::default(), Tally::default());
        for (folder_key, folder) in &folders {
            if cancelled() {
                break;
            }
            step(&mut done);
            let probe = if folder.is_empty() { Ok(self.dir.join("_")) } else { safe_join(&self.dir, &format!("{folder}/_")) };
            let Some(probe) = probe.ok().filter(|probe| !behind_link(&self.dir, probe)) else {
                continue;
            };
            if is_state(folder_key) || inside(USER_DIRS, folder_key, true) || inside(MOD_DIRS, folder_key, true) || remover.ruled(folder_key) {
                continue;
            }
            let Some(entries) = probe.parent().and_then(|path| std::fs::read_dir(path).ok()) else {
                continue;
            };
            let files: Vec<(String, u64)> = entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
                .filter_map(|entry| Some((entry.file_name().to_str()?.to_string(), entry.metadata().ok()?.len())))
                .collect();
            let names: HashSet<String> = files.iter().map(|(name, _)| name.to_lowercase()).collect();
            let within = |name: &str| if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") };
            for (name, len) in &files {
                let rel = within(name);
                let key = manifest_key(&rel);
                if keep.contains(&key) {
                    continue;
                }
                let Some(stem) = artifact_stem(name) else {
                    let counted = game_folders.contains(folder_key)
                        && !waiting_keys.contains(&key)
                        && !is_state(&key)
                        && !remover.ruled(&key);
                    if counted {
                        unknown.add(*len);
                    }
                    continue;
                };
                let stem_key = manifest_key(&within(stem));
                if self.spare_current && keep.contains(&stem_key) {
                    continue;
                }
                if !part_proven(name, stem, known.contains(&stem_key), |sidecar| names.contains(&sidecar.to_lowercase())) {
                    continue;
                }
                if let Outcome::Removed(bytes) = remover.remove(&rel, None, None, Proof::Artifact) {
                    artifacts.add(bytes);
                }
            }
        }
        progress(1.0);

        cleaned.freed(pruned.bytes + told.bytes + artifacts.bytes, pruned.files + told.files + artifacts.files);
        (cleaned.unknown_bytes, cleaned.unknown_files) = (unknown.bytes, unknown.files);
        if pruned.files > 0 {
            log::info!("Clean-up removed {} file(s) the new version no longer ships, {}.", pruned.files, gb(pruned.bytes));
        }
        if changed > 0 {
            log::info!("Clean-up kept {changed} dropped file(s) it could not prove safe to remove.");
        }
        if !cleaned.leftovers.is_empty() {
            log::info!("Clean-up left {} file(s) for the next update to remove.", cleaned.leftovers.len());
        }
        if told.files > 0 || told_dirs > 0 {
            log::info!(
                "Clean-up removed {} file(s) and {told_dirs} folder(s) the game's updates left behind, {}.",
                told.files,
                gb(told.bytes)
            );
        }
        if artifacts.files > 0 {
            log::info!("Clean-up removed {} unfinished download file(s), {}.", artifacts.files, gb(artifacts.bytes));
        }
        if unknown.files > 0 {
            log::info!("Clean-up found {} unknown file(s) among the game's files, {}; they are kept.", unknown.files, gb(unknown.bytes));
        }
        cleaned
    }
}

// Removes an old file a patch replaced, giving it back as a leftover when the removal failed.
pub(super) fn remove_base(dir: &Path, base: &RecordEntry, keep: &HashSet<String>, playing: bool) -> Result<u64, Option<RecordEntry>> {
    let mut remover = Remover {
        dir,
        real_dir: std::fs::canonicalize(dir).ok(),
        keep,
        rules: Vec::new(),
        owned: Vec::new(),
        playing,
        budget_ms: LOCKED_RETRY_MS * u64::from(LOCKED_RETRIES),
        kept_logged: 0,
        kept: 0,
    };
    match remover.remove(&base.path, Some(base.size), base.mtime, Proof::Recorded) {
        Outcome::Removed(bytes) => Ok(bytes),
        Outcome::Failed(why) => {
            log::warn!("{} {why}, so the clean-up tries again.", base.path);
            Err(Some(base.clone()))
        }
        Outcome::Gone | Outcome::Kept(_) => Err(None),
    }
}

// ------------ Start-up Sweep ------------
// The start-up sweep may take a Peebify artifact, or a bare part file the record or a sidecar proves.
// Never one in a saves, mods or launcher folder, behind a link, or that is a link itself.

// Tells whether a file found by the start-up sweep is a download artifact that is safe to remove.
pub(in crate::backend) fn stray_artifact(dir: &Path, path: &Path, recorded: &HashSet<String>) -> bool {
    let (Some(name), Ok(rel)) = (path.file_name().and_then(|name| name.to_str()), path.strip_prefix(dir)) else {
        return false;
    };
    let Some(stem) = artifact_stem(name) else {
        return false;
    };
    let key = manifest_key(&rel.to_string_lossy());
    if key.is_empty() || guarded(&key) || behind_link(dir, path) {
        return false;
    }
    if !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && !is_link(&meta)) {
        return false;
    }
    let folder = folder_of(&key);
    let stem_key = if folder.is_empty() { manifest_key(stem) } else { manifest_key(&format!("{folder}/{stem}")) };
    part_proven(name, stem, recorded.contains(&stem_key), |sidecar| path.with_file_name(sidecar).is_file())
}

#[cfg(test)]
mod tests;
