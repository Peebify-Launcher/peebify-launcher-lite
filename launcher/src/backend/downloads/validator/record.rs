// ------------ Install Records ------------
// The install record Peebify keeps in a game's folder, and the older records its migration still reads.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::backend::system::fs_util::manifest_key;
use crate::backend::system::host;
use super::super::manifest::{Entry, Hash, Manifest, Pack, Source};
use super::read_index_file;

// ------------ Install Record ------------
// What Peebify installed: version, unfinished update target, groups, source archive and each file's stamp.
// An untouched file skips its checksum, and older installs are read from the records older Peebify kept.
pub(in crate::backend::downloads) const INSTALL_RECORD_FILE: &str = "peebify-install.json";
pub(super) const INSTALL_RECORD_FORMAT: &str = "peebify-install-v1";
pub(in crate::backend::downloads) const LOCAL_INDEX_FILE: &str = "LocalGameResources.json";
pub(super) const SOPHON_RECORD_FILE: &str = "PeebifySophonManifest.json";
pub(super) const SPLIT_RECORD_FILE: &str = "PeebifyManifest.json";
pub(super) const BD2_RECORD_FILE: &str = "peebify_bd2_files.json";

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(in crate::backend) struct Record {
    pub(super) format: String,
    pub(in crate::backend) version: String,
    #[serde(default)]
    pub(super) pending: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::backend) groups: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(in crate::backend) packs: Vec<Pack>,
    pub(super) files: Vec<RecordEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) leftovers: Vec<RecordEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) unknown: Option<Unknown>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(in crate::backend::downloads) struct Unknown {
    pub(in crate::backend::downloads) files: u64,
    pub(in crate::backend::downloads) bytes: u64,
}

pub(in crate::backend::downloads) struct Tidied {
    pub(in crate::backend::downloads) leftovers: Vec<RecordEntry>,
    pub(in crate::backend::downloads) unknown: Unknown,
}

#[derive(serde::Deserialize)]
struct RecordHead {
    format: String,
    version: String,
    #[serde(rename = "files")]
    _files: serde::de::IgnoredAny,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(in crate::backend) struct RecordEntry {
    #[serde(alias = "dest")]
    pub(in crate::backend) path: String,
    pub(in crate::backend) size: u64,
    #[serde(alias = "md5")]
    pub(in crate::backend) hash: String,
    #[serde(default)]
    pub(in crate::backend) mtime: Option<u64>,
}

impl RecordEntry {
    // Makes a record entry for a manifest entry, without a modified time.
    pub(in crate::backend::downloads) fn of(entry: &Entry) -> Self {
        Self { path: entry.path.to_string(), size: entry.size, hash: entry.hash.expected(), mtime: None }
    }

    // Tells whether the file still has the size and modified time it was recorded with.
    pub(in crate::backend) fn untouched(&self, dir: &Path) -> bool {
        self.mtime.is_some() && on_disk_stamp(dir, &self.path) == self.mtime.map(|mtime| (self.size, mtime))
    }
}

#[derive(Debug, Default)]
pub(in crate::backend) struct Triage {
    pub(in crate::backend) trusted: HashSet<String>,
    pub(in crate::backend) stale: HashSet<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Check,
    Trusted,
    Stale,
}

// Tells whether a recorded file is trusted, stale or must be checked, from its stamp and checksum.
pub(super) fn verdict(recorded: Option<&RecordEntry>, size: u64, hash: &str, on_disk: Option<(u64, u64)>) -> Verdict {
    let (Some(recorded), Some((len, mtime))) = (recorded, on_disk) else {
        return Verdict::Check;
    };
    let untouched = recorded.size == size && len == size && recorded.mtime == Some(mtime);
    if hash.is_empty() || recorded.hash.is_empty() || !untouched {
        Verdict::Check
    } else if recorded.hash.eq_ignore_ascii_case(hash) {
        Verdict::Trusted
    } else {
        Verdict::Stale
    }
}

impl Record {
    // Reads the install record in a folder, building one from older records when there is none.
    pub(in crate::backend) fn load(dir: &Path) -> Self {
        let read = std::fs::read_to_string(dir.join(INSTALL_RECORD_FILE))
            .ok()
            .and_then(|text| serde_json::from_str::<Self>(&text).ok());
        match read {
            Some(record) if record.format == INSTALL_RECORD_FORMAT => record,
            _ => Self::migrated(dir),
        }
    }

    // Builds an install record from the records an older Peebify left, merging the scan, index and split ones.
    fn migrated(dir: &Path) -> Self {
        if let Some(record) = read_sophon_record(dir).or_else(|| read_bd2_record(dir)) {
            return record;
        }
        let mut files = read_scan_record(dir);
        for entry in read_index_file(&dir.join(LOCAL_INDEX_FILE)) {
            files.entry(manifest_key(&entry.path)).or_insert_with(|| RecordEntry {
                path: entry.path.to_string(),
                size: entry.size,
                hash: entry.hash.expected(),
                mtime: None,
            });
        }
        let mut record = read_split_record(dir).unwrap_or_default();
        for file in std::mem::take(&mut record.files) {
            files.insert(manifest_key(&file.path), file);
        }
        record.files = files.into_values().collect();
        record
    }

    // Tells whether the record lists no files.
    pub(in crate::backend) fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    // Returns the files the record lists.
    pub(in crate::backend) fn files(&self) -> &[RecordEntry] {
        &self.files
    }

    // Returns the files a clean-up could not remove, kept for the next job to try again.
    pub(in crate::backend::downloads) fn leftovers(&self) -> &[RecordEntry] {
        &self.leftovers
    }

    // Returns the count and size of the unknown files the last clean-up found, if it counted them.
    pub(in crate::backend::downloads) fn unknown(&self) -> Option<Unknown> {
        self.unknown
    }

    // Tells whether an unfinished update is holding the record.
    pub(in crate::backend::downloads) fn held(&self) -> bool {
        self.pending.is_some()
    }

    // Returns the installed version the record names, reading only its head, or None when it has none.
    pub(in crate::backend) fn version_at(dir: &Path) -> Option<String> {
        let head = std::fs::read_to_string(dir.join(INSTALL_RECORD_FILE))
            .ok()
            .and_then(|text| serde_json::from_str::<RecordHead>(&text).ok());
        let version = match head {
            Some(head) if head.format == INSTALL_RECORD_FORMAT => head.version,
            _ => Self::migrated(dir).version,
        };
        Some(version).filter(|version| !version.is_empty())
    }

    // Makes a record of the files now on disk at their expected size, stamped with their modified time.
    pub(in crate::backend) fn of(dir: &Path, version: &str, files: &[Entry]) -> Self {
        let packs = files
            .iter()
            .find_map(|file| match &file.source {
                Source::Member { packs, .. } => Some(packs.to_vec()),
                _ => None,
            })
            .unwrap_or_default();
        let files = files
            .iter()
            .filter_map(|file| {
                let (len, mtime) = on_disk_stamp(dir, &file.path)?;
                (len == file.size).then(|| RecordEntry {
                    path: file.path.to_string(),
                    size: file.size,
                    hash: file.hash.expected(),
                    mtime: Some(mtime),
                })
            })
            .collect();
        Self {
            format: INSTALL_RECORD_FORMAT.to_string(),
            version: version.trim().to_string(),
            packs,
            files,
            ..Self::default()
        }
    }

    // Saves the record and removes the older record files it replaces.
    pub(in crate::backend) fn save(&mut self, dir: &Path) -> Result<(), String> {
        self.format = INSTALL_RECORD_FORMAT.to_string();
        let text = serde_json::to_string(self).map_err(|e| e.to_string())?;
        crate::backend::system::fs_util::write_atomic(&dir.join(INSTALL_RECORD_FILE), text.as_bytes())?;
        forget_older_records(dir);
        Ok(())
    }

    // Returns the files whose size and checksum are the same as recorded.
    pub(super) fn unchanged(&self, files: &[Entry]) -> HashSet<String> {
        let recorded: HashMap<String, &RecordEntry> = self.files.iter().map(|f| (manifest_key(&f.path), f)).collect();
        files
            .iter()
            .filter(|file| {
                let hash = file.hash.expected();
                let key = manifest_key(&file.path);
                !hash.is_empty()
                    && recorded.get(&key).is_some_and(|r| r.size == file.size && r.hash.eq_ignore_ascii_case(&hash))
            })
            .map(|file| manifest_key(&file.path))
            .collect()
    }

    // Returns the files that are unchanged in the record and still the right size on disk.
    pub(in crate::backend) fn vouches(&self, dir: &Path, files: &[Entry]) -> HashSet<String> {
        let unchanged = self.unchanged(files);
        files
            .iter()
            .map(|file| (manifest_key(&file.path), file))
            .filter(|(key, file)| {
                unchanged.contains(key) && on_disk_stamp(dir, &file.path).is_some_and(|(len, _)| len == file.size)
            })
            .map(|(key, _)| key)
            .collect()
    }

    // Marks the record as held by an update to this version, leaving an empty record alone.
    pub(in crate::backend::downloads) fn hold(dir: &Path, version: &str) {
        let mut record = Self::load(dir);
        if record.files.is_empty() {
            return;
        }
        record.pending = Some(version.to_string());
        if let Err(e) = record.save(dir) {
            log::warn!("Could not update {INSTALL_RECORD_FILE}: {e}");
        }
    }

    // Returns the recorded files as manifest entries.
    pub(in crate::backend) fn entries(&self) -> Vec<Entry> {
        self.files
            .iter()
            .map(|f| Entry::new(f.path.as_str(), f.size, Hash::parse(&f.hash), ""))
            .collect()
    }

    // Sorts the files into trusted and stale by the record, trusting none while an update holds it.
    pub(in crate::backend) fn triage(&self, dir: &Path, files: &[Entry]) -> Triage {
        let mut triage = Triage::default();
        if self.pending.is_some() || self.files.is_empty() {
            return triage;
        }
        let recorded: HashMap<String, &RecordEntry> =
            self.files.iter().map(|f| (manifest_key(&f.path), f)).collect();
        for file in files {
            let key = manifest_key(&file.path);
            let on_disk = on_disk_stamp(dir, &file.path);
            match verdict(recorded.get(&key).copied(), file.size, &file.hash.expected(), on_disk) {
                Verdict::Trusted => triage.trusted.insert(key),
                Verdict::Stale => triage.stale.insert(key),
                Verdict::Check => false,
            };
        }
        triage
    }
}

// Marks the record as held by an update to this version, off the async thread.
pub(in crate::backend::downloads) async fn hold_record(dir: &Path, version: &str) {
    let (dir, version) = (dir.to_path_buf(), version.to_string());
    if let Err(e) = host::spawn_blocking(move || Record::hold(&dir, &version)).await {
        log::warn!("Install record task panicked: {e}");
    }
}

// Reads the install record off the async thread, or an empty one if the read fails.
pub(in crate::backend) async fn recorded(dir: &Path) -> Record {
    let dir = dir.to_path_buf();
    host::spawn_blocking(move || Record::load(&dir)).await.unwrap_or_default()
}

// Removes the install record, or keeps only the leftovers when some could not be removed.
pub(in crate::backend::downloads) fn forget_record(dir: &Path, leftovers: Vec<RecordEntry>) {
    if leftovers.is_empty() {
        let _ = std::fs::remove_file(dir.join(INSTALL_RECORD_FILE));
        forget_older_records(dir);
        return;
    }
    if let Err(e) = (Record { leftovers, ..Record::default() }).save(dir) {
        log::warn!("Could not save {INSTALL_RECORD_FILE}: {e}");
    }
}

// Saves a clean-up's leftovers and unknown-file counts into the record, skipping when nothing changed.
pub(in crate::backend::downloads) async fn keep_tidied(dir: &Path, tidied: Tidied) {
    let dir = dir.to_path_buf();
    let kept = host::spawn_blocking(move || {
        let mut record = Record::load(&dir);
        let unknown = Some(tidied.unknown).filter(|_| !record.files.is_empty());
        if record.leftovers == tidied.leftovers && record.unknown == unknown {
            return Ok(());
        }
        (record.leftovers, record.unknown) = (tidied.leftovers, unknown);
        record.save(&dir)
    })
    .await
    .map_err(|e| format!("install record task panicked: {e}"))
    .and_then(|saved| saved);
    if let Err(e) = kept {
        log::warn!("Could not save {INSTALL_RECORD_FILE}: {e}");
    }
}

// Removes the older record files the install record replaces.
fn forget_older_records(dir: &Path) {
    clear_scan_record(dir);
    for older in [SOPHON_RECORD_FILE, SPLIT_RECORD_FILE, BD2_RECORD_FILE] {
        let _ = std::fs::remove_file(dir.join(older));
    }
}

// Saves the install record of a finished install, keeping earlier leftovers unless new ones come.
pub(in crate::backend::downloads) async fn record_install(dir: &Path, manifest: &Manifest, tidied: Option<Tidied>) {
    let (dir, version, groups, files) =
        (dir.to_path_buf(), manifest.version.clone(), manifest.groups.clone(), manifest.installed());
    let saved = host::spawn_blocking(move || {
        let (leftovers, unknown) = match tidied {
            Some(tidied) => (tidied.leftovers, Some(tidied.unknown)),
            None => {
                let before = Record::load(&dir);
                (before.leftovers, before.unknown)
            }
        };
        Record { groups, leftovers, unknown, ..Record::of(&dir, &version, &files) }.save(&dir)
    })
        .await
        .map_err(|e| format!("install record task panicked: {e}"))
        .and_then(|saved| saved);
    match saved {
        Ok(()) => log::info!("Install record saved for quick repair and the next update."),
        Err(e) => log::warn!("Could not save {INSTALL_RECORD_FILE}: {e}"),
    }
}

// ------------ Scan Record ------------
// What an older Peebify kept of the files it checked, which the install record's migration still reads.
pub(super) const SCAN_RECORD_FILE: &str = "peebify-scan-record.json";
pub(super) const SCAN_RECORD_FORMAT: &str = "peebify-scan-record-v1";

#[derive(Debug, serde::Deserialize)]
struct ScanRecord {
    format: String,
    files: Vec<RecordEntry>,
}

// Returns a file's modified time in nanoseconds since 1970, or None when it cannot be read.
pub(in crate::backend::downloads) fn modified_nanos(meta: &std::fs::Metadata) -> Option<u64> {
    let since = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    u64::try_from(since.as_nanos()).ok()
}

// Returns a file's size and modified time, or None when it is missing or not a file.
pub(in crate::backend::downloads) fn on_disk_stamp(install_path: &Path, dest: &str) -> Option<(u64, u64)> {
    let path = crate::backend::system::fs_util::safe_join(install_path, dest).ok()?;
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((meta.len(), modified_nanos(&meta)?))
}

// Removes the old scan record from an install folder.
pub(super) fn clear_scan_record(install_path: &Path) {
    match std::fs::remove_file(install_path.join(SCAN_RECORD_FILE)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("Could not remove {SCAN_RECORD_FILE}: {e}"),
    }
}

// Reads the files the old scan record lists, or nothing when it is missing or another format.
fn read_scan_record(install_path: &Path) -> HashMap<String, RecordEntry> {
    let Ok(text) = std::fs::read_to_string(install_path.join(SCAN_RECORD_FILE)) else {
        return HashMap::new();
    };
    match serde_json::from_str::<ScanRecord>(&text) {
        Ok(record) if record.format == SCAN_RECORD_FORMAT => record
            .files
            .into_iter()
            .map(|entry| (entry.path.clone(), entry))
            .collect(),
        _ => HashMap::new(),
    }
}

// Reads the old Sophon record as an install record with its groups, or None when it is absent.
fn read_sophon_record(dir: &Path) -> Option<Record> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Applied {
        format: String,
        tag: String,
        categories: Vec<Category>,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Category {
        matching_field: String,
        files: Vec<RecordEntry>,
    }
    let applied: Applied = serde_json::from_str(&std::fs::read_to_string(dir.join(SOPHON_RECORD_FILE)).ok()?).ok()?;
    (applied.format == "sophon-v1").then(|| Record {
        version: applied.tag.trim().to_string(),
        groups: applied.categories.iter().map(|c| c.matching_field.clone()).collect(),
        files: applied.categories.into_iter().flat_map(|c| c.files).collect(),
        ..Record::default()
    })
}

// Reads the old split zip record with its archives and CRC32 checksums, or None when it is absent.
fn read_split_record(dir: &Path) -> Option<Record> {
    #[derive(serde::Deserialize)]
    struct Old {
        format: String,
        version: String,
        packs: Vec<Pack>,
        files: Vec<OldFile>,
    }
    #[derive(serde::Deserialize)]
    struct OldFile {
        path: String,
        size: u64,
        crc32: u32,
    }
    let old: Old = serde_json::from_str(&std::fs::read_to_string(dir.join(SPLIT_RECORD_FILE)).ok()?).ok()?;
    (old.format == "hypergryph-split-zip-v1").then(|| Record {
        version: old.version.trim().to_string(),
        packs: old.packs,
        files: (old.files.into_iter())
            .map(|f| RecordEntry { path: f.path, size: f.size, hash: Hash::Crc32(f.crc32).expected(), mtime: None })
            .collect(),
        ..Record::default()
    })
}

// Reads the old Brown Dust II file record with its CRC32 checksums, or None when it is absent.
fn read_bd2_record(dir: &Path) -> Option<Record> {
    #[derive(serde::Deserialize)]
    struct Old {
        version: String,
        files: Vec<OldFile>,
    }
    #[derive(serde::Deserialize)]
    struct OldFile {
        path: String,
        size: u64,
        crc: String,
    }
    let old: Old = serde_json::from_str(&std::fs::read_to_string(dir.join(BD2_RECORD_FILE)).ok()?).ok()?;
    Some(Record {
        version: old.version.trim().to_string(),
        files: (old.files.into_iter())
            .filter(|f| !f.path.is_empty())
            .map(|f| RecordEntry {
                hash: Hash::Crc32(u32::from_str_radix(&f.crc, 16).unwrap_or(0)).expected(),
                path: f.path,
                size: f.size,
                mtime: None,
            })
            .collect(),
        ..Record::default()
    })
}
