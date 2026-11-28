// ------------ Trimming shared.pack ------------
// Keeps what a download for the current API would hold, then the other API's and other versions' entries while they
// fit; a pipeline for another version that goes isn't fetched again until the game's files change.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

use peebify_helpers::shaders::pack::{self, Key, Record};
use peebify_transfer::fsx::replace_retrying;

use super::super::api::is_directx;
use super::super::cloud::{whole_container, KIND_BLOB, KIND_ITEM, KIND_LAYOUT, MAX_BLOB_BYTES, MAX_ITEM_BYTES};
use super::super::index::{disk_cost, Listed};
use super::super::library::{writer_tmp, LIBRARY_FILE, SHARED_FILE};
use super::{choose, closure, known_of, stat, Held, Sink, COMPACT_SLACK, ITEM_SHARE, SET_ASIDE, SHARED_BUDGET};

pub(in crate::backend::shaders) struct Trimmed {
    pub(in crate::backend::shaders) before: u64,
    pub(in crate::backend::shaders) after: u64,
    pub(in crate::backend::shaders) unlisted: usize,
    pub(in crate::backend::shaders) older: usize,
    pub(in crate::backend::shaders) damaged: usize,
}

// Tells whether shared.pack is worth rewriting, after a restart, unlisted entries or 32 MiB left out.
pub(super) fn needs_compaction(restarted: bool, unlisted: usize, left_out: u64) -> bool {
    restarted || unlisted > 0 || left_out >= COMPACT_SLACK
}

// Reads one shader's bytes from shared.pack, or nothing when too large or unreadable.
fn read_blob(file: &mut File, at: u64, len: u64) -> Option<Vec<u8>> {
    if len > MAX_BLOB_BYTES as u64 {
        return None;
    }
    let mut raw = vec![0u8; len as usize];
    file.seek(SeekFrom::Start(at)).ok()?;
    file.read_exact(&mut raw).ok()?;
    Some(raw)
}

// Writes the kept entries that still check out into a fresh pack and returns what it holds.
fn write_kept(path: &Path, tmp: &Path, keep: &HashSet<Key>) -> std::io::Result<(HashMap<Key, Held>, u64)> {
    let mut source = File::open(path)?;
    let walker = File::open(path)?;
    let mut out = BufWriter::new(File::create(tmp)?);
    out.write_all(&pack::header())?;
    let (mut held, mut written, mut failed) = (HashMap::new(), pack::HEADER_LEN as u64, None);
    pack::walk(walker, MAX_ITEM_BYTES, |found| {
        if failed.is_some() {
            return;
        }
        let step = match found {
            pack::Found::Blob { key, at, len } if keep.contains(&key) && !held.contains_key(&key) => {
                match read_blob(&mut source, at, len) {
                    Some(raw) if pack::sha1_of(&raw) == key && whole_container(&raw) => {
                        let entry = Held { item: false, cost: disk_cost(false, len), refs: Vec::new() };
                        pack::write_blob(&mut out, &key, &raw).map(|()| Some((key, entry.cost, entry)))
                    }
                    _ => Ok(None),
                }
            }
            pack::Found::Item { raw, .. } => {
                let key = pack::sha1_of(&raw);
                match pack::decode_framed(&raw) {
                    Some(
                        item @ (Record::Graphics12(_) | Record::Compute12(_) | Record::State12(_) | Record::Layout11(_)),
                    ) if keep.contains(&key) && !held.contains_key(&key) => {
                        let pipeline = !matches!(item, Record::Layout11(_));
                        let entry = Held { item: pipeline, cost: disk_cost(true, raw.len() as u64), refs: item.keys() };
                        out.write_all(&raw).map(|()| Some((key, entry.cost, entry)))
                    }
                    _ => Ok(None),
                }
            }
            _ => Ok(None),
        };
        match step {
            Ok(Some((key, bytes, entry))) => {
                written += bytes;
                held.insert(key, entry);
            }
            Ok(None) => {}
            Err(e) => failed = Some(e),
        }
    })?;
    if let Some(e) = failed {
        return Err(e);
    }
    out.into_inner().map_err(std::io::IntoInnerError::into_error)?.sync_all()?;
    Ok((held, written))
}

// Rewrites shared.pack with only the kept entries, replacing it in one step.
pub(super) fn rewrite(path: &Path, keep: &HashSet<Key>) -> std::io::Result<(HashMap<Key, Held>, u64)> {
    let tmp = writer_tmp(path);
    let result = write_kept(path, &tmp, keep).and_then(|kept| replace_retrying(&tmp, path).map(|()| kept));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

impl Sink {
    // Returns the keys shared.pack should keep, the current API first, then the rest while they fit.
    pub(super) fn ideal(&self, index: &[Listed], own: Option<u16>, apis: &[&str]) -> HashSet<Key> {
        let held: Vec<Listed> = index.iter().filter(|e| self.held.contains_key(&e.key)).copied().collect();
        let (mut keep, mut left) = (HashSet::new(), SHARED_BUDGET - pack::HEADER_LEN as u64);
        for (at, api) in apis.iter().enumerate() {
            let (kept, used) = self.ideal_for(if at == 0 { index } else { &held }, own, api, left, &keep);
            keep.extend(kept);
            left = left.saturating_sub(used);
        }
        let foreign = self.foreign_held(index);
        keep.extend(choose(index, KIND_ITEM, |key| !foreign.contains(key), own, left).iter().map(|e| e.key));
        keep
    }

    // Returns the keys one API keeps within the space left, and how much they take.
    fn ideal_for(
        &self,
        index: &[Listed],
        own: Option<u16>,
        api: &str,
        left: u64,
        kept: &HashSet<Key>,
    ) -> (Vec<Key>, u64) {
        let free = |key: &Key| self.outside(key) || kept.contains(key);
        match api {
            "dx12" => {
                let items = self.item_share(index, own, left.min(SHARED_BUDGET / ITEM_SHARE));
                let items_cost: u64 = items.iter().filter(|e| !free(&e.key)).map(Listed::cost).sum();
                let present = items
                    .iter()
                    .filter_map(|e| self.held.get_key_value(&e.key))
                    .map(|(key, h)| (key, h.refs.as_slice()));
                let refs = closure(index, present, free, own, left.saturating_sub(items_cost));
                let used = items_cost + refs.iter().map(Listed::cost).sum::<u64>();
                (items.iter().chain(&refs).map(|e| e.key).collect(), used)
            }
            "dx11" => {
                let layouts = match self.layouts {
                    true => choose(index, KIND_LAYOUT, free, own, left),
                    false => Vec::new(),
                };
                let laid: u64 = layouts.iter().map(Listed::cost).sum();
                let blobs = choose(index, KIND_BLOB, free, own, left.saturating_sub(laid));
                let used = laid + blobs.iter().map(Listed::cost).sum::<u64>();
                (layouts.iter().chain(&blobs).map(|e| e.key).collect(), used)
            }
            _ => (Vec::new(), 0),
        }
    }

    // Trims shared.pack to what still matters when enough would go, and reports the trim.
    pub(in crate::backend::shaders) fn compact(
        &mut self,
        index: &[Listed],
        own: Option<&str>,
        apis: &[&str],
    ) -> std::io::Result<Option<Trimmed>> {
        let short = !self.restarted && (index.iter().filter(|e| self.takes(e)).count() as u64) < self.saved.entries;
        if self.good == 0 || short || !apis.iter().any(|api| is_directx(api)) {
            return Ok(None);
        }
        let own = self.saved.version_of(own);
        let listed: HashSet<Key> = index.iter().map(|e| e.key).collect();
        let ideal = self.ideal(index, own, apis);
        let (mut unlisted, mut older, mut left_out) = (0, 0, 0);
        for (key, held) in self.held.iter().filter(|(key, _)| !ideal.contains(*key)) {
            if listed.contains(key) {
                older += 1;
            } else {
                unlisted += 1;
            }
            left_out += held.cost;
        }
        if !needs_compaction(self.restarted, unlisted, left_out) {
            return Ok(None);
        }
        let keep: HashSet<Key> = self.held.keys().filter(|key| ideal.contains(*key)).copied().collect();
        let dropped: Vec<Key> = self.foreign_held(index).into_iter().filter(|key| !keep.contains(key)).collect();
        let (held, good) = rewrite(&self.dir.join(SHARED_FILE), &keep)?;
        let damaged = keep.iter().filter(|key| !held.contains_key(*key)).count();
        let before = self.good;
        self.known = known_of(&held, &self.recorded, &self.library);
        (self.held, self.good, self.restarted) = (held, good, false);
        if !dropped.is_empty() {
            self.aside.extend(dropped);
            SET_ASIDE.lock().insert(self.dir.clone(), (stat(&self.dir, LIBRARY_FILE), self.aside.clone()));
        }
        Ok(Some(Trimmed { before, after: good, unlisted, older, damaged }))
    }
}
