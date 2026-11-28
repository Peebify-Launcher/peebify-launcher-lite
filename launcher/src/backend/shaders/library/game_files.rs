// ------------ Reading Game Files ------------
// Only new or changed files are read, new shaders parked in library.pack and the notes saved as it goes; an unreadable
// file or folder keeps its notes, a non-Unity file's change alone isn't saved, and without a reader recordings count.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use peebify_helpers::shaders::pack::Key;

use super::super::unity::{self, FileShaders};
use super::{
    fresh_index, key_of, mtime_ms, noted_change, relative_name, under_any, unlisted_folders, write_atomic, Blob,
    FileEntry, FileIndex, FileState, Fresh, HexKey, Library, Noted, ScanReport, CANCELLED, INDEX_FILE, INDEX_VERSION,
    PARK_EVERY,
};

struct ReadProgress<'a> {
    data_dir: &'a Path,
    unlisted: &'a [String],
    since: Instant,
    parking: bool,
    noting: bool,
    unsaved: bool,
    trusted: Option<u64>,
}

impl Library {
    // Forgets the shaders from game files and reads only the recordings again, for games without a reader.
    pub fn refresh_recorded(&mut self) -> ScanReport {
        self.index = fresh_index();
        self.blobs.clear();
        self.spare.clear();
        self.stored = None;
        self.load_recording();
        ScanReport::default()
    }

    // Reads only new or changed game files for shaders, saving progress as it goes, and reports what it found.
    pub fn refresh(
        &mut self,
        data_dir: &Path,
        cancel: &AtomicBool,
        mut progress: impl FnMut(usize, usize),
    ) -> Result<ScanReport, String> {
        let (files, unlisted) = unity::candidate_files(data_dir);
        let Some(unlisted_names) = unlisted_folders(&unlisted, data_dir) else {
            let why = unlisted.first().map_or_else(String::new, |(_, why)| why.clone());
            return Err(format!("the game's data folder couldn't be read: {why}"));
        };
        let mut report = ScanReport {
            files: files.len(),
            unreadable_folders: unlisted_names.iter().cloned().zip(unlisted.into_iter().map(|(_, why)| why)).collect(),
            ..ScanReport::default()
        };
        let mut next = fresh_index();
        let mut fresh = Fresh::default();
        let (mut cancelled_at, mut changed) = (None, false);
        let unread = self.index.version != INDEX_VERSION;
        let mut read = ReadProgress {
            data_dir,
            unlisted: &unlisted_names,
            since: Instant::now(),
            parking: true,
            noting: true,
            unsaved: unread,
            trusted: self.index.library,
        };
        for (i, path) in files.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                cancelled_at = Some(i);
                break;
            }
            progress(i, files.len());
            let rel = relative_name(path, data_dir);
            let meta = std::fs::metadata(path);
            let (entry, other) = match self.note_file(&rel, meta, path, cancel, &mut fresh, &mut report) {
                Noted::Entry(entry) => (Some(entry), false),
                Noted::Other(entry) => (Some(entry), true),
                Noted::Unnoted => (None, false),
                Noted::Stopped => {
                    cancelled_at = Some(i);
                    break;
                }
            };
            let change = noted_change(self.index.files.get(&rel), entry.as_ref(), other);
            (changed, read.unsaved) = (changed || change, read.unsaved || change);
            if let Some(entry) = entry {
                next.files.insert(rel, entry);
            }
            self.checkpoint(&mut read, &mut fresh, &next, &files[i + 1..]);
        }
        if let Some(at) = cancelled_at {
            self.keep_unreached(&mut next, &files[at..], data_dir);
        } else {
            progress(files.len(), files.len());
        }
        self.keep_unlisted(&mut next, &unlisted_names);
        self.load_recording();
        let had = self.blobs.len();
        let wanted: HashSet<Key> = next
            .files
            .values()
            .flat_map(|e| e.groups.iter().flatten())
            .map(|k| k.0)
            .collect();
        let mut blobs = HashMap::with_capacity(wanted.len());
        let mut kept = 0;
        for key in &wanted {
            kept += usize::from(self.blobs.contains_key(key));
            let stored = self.blobs.remove(key).or_else(|| self.spare.remove(key).map(Blob::Stored));
            if let Some(blob) = stored.or_else(|| fresh.blobs.remove(key).map(Blob::Fresh)) {
                blobs.insert(*key, blob);
            }
        }
        for (key, blob) in self.blobs.drain() {
            if let Blob::Stored(span) = blob {
                self.spare.insert(key, span);
            }
        }
        report.containers = blobs.len();
        report.with_shaders = next.files.values().filter(|e| e.state == FileState::Shaders).count();
        report.objects = next.files.values().map(|e| e.groups.len()).sum();
        report.blobs_changed = blobs.len() != had || kept != blobs.len();
        let vanished =
            self.index.files.iter().any(|(rel, old)| !next.files.contains_key(rel) && old.state != FileState::Empty);
        report.index_changed = changed || vanished || (unread && !next.files.is_empty());
        self.blobs_changed |= report.blobs_changed;
        self.index_changed |= report.index_changed;
        next.library = self.index.library;
        self.index = next;
        self.blobs = blobs;
        if cancelled_at.is_some() {
            return Err(CANCELLED.into());
        }
        Ok(report)
    }

    // Notes one game file, reusing its note when unchanged and reading it for shaders otherwise.
    pub(super) fn note_file(
        &self,
        rel: &str,
        meta: std::io::Result<std::fs::Metadata>,
        path: &Path,
        cancel: &AtomicBool,
        fresh: &mut Fresh,
        report: &mut ScanReport,
    ) -> Noted {
        let previous = self.index.files.get(rel);
        let kept = || previous.cloned().map_or(Noted::Unnoted, Noted::Entry);
        let meta = match meta {
            Ok(meta) => meta,
            Err(e) => {
                report.fail(rel, e.to_string());
                return kept();
            }
        };
        let (size, mtime) = (meta.len(), mtime_ms(&meta));
        let known = previous
            .filter(|e| e.size == size && e.mtime == mtime)
            .filter(|e| e.groups.iter().flatten().all(|k| self.blobs.contains_key(&k.0)));
        if let Some(entry) = known {
            report.unreadable += usize::from(entry.state == FileState::Unreadable);
            return Noted::Entry(entry.clone());
        }
        report.read += 1;
        let (state, groups) = match unity::scan_file(path, cancel) {
            FileShaders::Shaders(groups) => (FileState::Shaders, self.keyed(groups, fresh)),
            FileShaders::NoShaders => (FileState::Empty, Vec::new()),
            FileShaders::NotUnity => {
                return Noted::Other(FileEntry { size, mtime, state: FileState::Empty, groups: Vec::new() })
            }
            FileShaders::Unreadable(why) => {
                report.skip(rel, why);
                (FileState::Unreadable, Vec::new())
            }
            FileShaders::Failed(why) => {
                report.fail(rel, why);
                return kept();
            }
            FileShaders::Stopped => return Noted::Stopped,
        };
        Noted::Entry(FileEntry { size, mtime, state, groups })
    }

    // Turns a file's shader groups into keys, holding any new shaders until they are saved.
    fn keyed(&self, groups: Vec<unity::Group>, fresh: &mut Fresh) -> Vec<Vec<HexKey>> {
        let mut keyed = Vec::with_capacity(groups.len());
        for group in groups {
            let mut keys = Vec::with_capacity(group.len());
            for bytes in group {
                let key = key_of(&bytes);
                keys.push(HexKey(key));
                if !self.blobs.contains_key(&key) && !self.spare.contains_key(&key) {
                    fresh.add(key, bytes);
                }
            }
            keyed.push(keys);
        }
        keyed
    }

    // Keeps the notes of files inside folders that could not be listed.
    fn keep_unlisted(&self, next: &mut FileIndex, folders: &[String]) {
        for (rel, entry) in &self.index.files {
            if under_any(rel, folders) && !next.files.contains_key(rel) {
                next.files.insert(rel.clone(), entry.clone());
            }
        }
    }

    // Keeps the notes of files a stopped read did not reach.
    fn keep_unreached(&self, next: &mut FileIndex, rest: &[PathBuf], data_dir: &Path) {
        for path in rest {
            let rel = relative_name(path, data_dir);
            if let Some(entry) = self.index.files.get(&rel) {
                next.files.insert(rel, entry.clone());
            }
        }
    }

    // Parks new shaders when memory fills or a minute passes, and saves the read's progress.
    fn checkpoint(&mut self, read: &mut ReadProgress, fresh: &mut Fresh, next: &FileIndex, rest: &[PathBuf]) {
        let full = read.parking && fresh.bytes >= self.park_at;
        if !full && read.since.elapsed() < PARK_EVERY {
            return;
        }
        read.since = Instant::now();
        if read.parking && fresh.bytes > 0 {
            match self.park(fresh) {
                Ok(Some(len)) => read.trusted = Some(len),
                Ok(None) => read.parking = false,
                Err(e) => {
                    log::warn!("shaders: {}: new shaders stay in memory until the read ends: {e}", self.game());
                    read.parking = false;
                }
            }
        }
        if read.noting && read.unsaved {
            match self.note_progress(read, next, rest) {
                Ok(()) => read.unsaved = false,
                Err(e) => {
                    log::warn!("shaders: {}: the read's progress couldn't be saved: {e}", self.game());
                    read.noting = false;
                }
            }
        }
    }

    // Saves the file notes as they stand mid-read, keeping those for files not reached yet.
    fn note_progress(&self, read: &ReadProgress, next: &FileIndex, rest: &[PathBuf]) -> Result<(), String> {
        let mut index = FileIndex { files: next.files.clone(), library: read.trusted, ..fresh_index() };
        self.keep_unreached(&mut index, rest, read.data_dir);
        self.keep_unlisted(&mut index, read.unlisted);
        let bytes = serde_json::to_vec(&index).map_err(|e| e.to_string())?;
        write_atomic(&self.dir.join(INDEX_FILE), &bytes).map_err(|e| e.to_string())
    }
}
