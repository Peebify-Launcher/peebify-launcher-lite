// ------------ Shared Shader Downloads ------------
// Brings the entries this PC lacks into shared.pack (own game version first, up to a size per game) as whole checked
// records, following the copy of each game's shared index, and trims shared.pack back to what still matters.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use peebify_helpers::shaders::pack::{self, Key, Record};
use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, RANGE};
use serde::{Deserialize, Serialize};
use tokio::sync::OwnedMutexGuard;

use crate::backend::system::host::{self, App};
use crate::backend::system::http;
use super::cloud::{
    answer_failure, decode_entry, key_at, record_len, reqwest_failure, Failure, Server, KIND_BLOB, KIND_ITEM,
    KIND_LAYOUT, MAX_ITEM_BYTES,
};
use super::gpu::Caps;
use super::index::{
    append_index, disk_cost, last_listed, load_index, paging, Listed, Page, Paged, FLAG_LAYOUTS, INDEX_FILE,
};
use super::library::{mtime_ms, pack_keys, pack_scan, write_atomic, LIBRARY_FILE, RECORDING_FILE, SHARED_FILE};
use super::status::{game_enabled, load_crashed, load_keys, load_state, shared_on, CRASHED_FILE, WARMED_FILE};
use super::upload::first_refusal;

mod trim;

const SAVED_FILE: &str = "shared.json";
pub(super) const OLD_SENT_FILE: &str = "shared-sent.bin";
const OLD_PART_PREFIX: &str = "shared-";
const OLD_PART_SUFFIX: &str = ".part";
const COMMIT_BYTES: usize = 4 * 1024 * 1024;
const SHARED_BUDGET: u64 = 512 * 1024 * 1024;
const ITEM_SHARE: u64 = 4;
const COMPACT_SLACK: u64 = 32 * 1024 * 1024;
const MERGE_GAP: u64 = 64 * 1024;
const MAX_RUN: u64 = 8 * 1024 * 1024;
const FULL_HOLD_MS: i64 = 24 * 60 * 60 * 1000;

// ------------ What A Game Has Received ------------
// Saved per game in shared.json: how far the index copy reaches, what this PC has, the full-database hold, and the
// stamp of the last quiet pass. Files an older build kept beside it are cleared once per run.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Saved {
    cursor: u32,
    revision: u32,
    epoch: u32,
    versions: Vec<(u16, String)>,
    pub(super) entries: u64,
    pub(super) have: u64,
    pub(super) mine: u64,
    pub(super) foreign: u64,
    pub(super) checked_at_ms: Option<i64>,
    pub(super) synced_at_ms: Option<i64>,
    upload_hold_until_ms: Option<i64>,
    idle: Option<IdleStamp>,
}

impl Saved {
    // Holds this game's uploads for a day, after the server said its shared database is full.
    pub(super) fn hold_uploads(&mut self, now: i64) {
        self.upload_hold_until_ms = Some(now + FULL_HOLD_MS);
    }

    // Tells whether this game's uploads are still held for a full shared database.
    pub(super) fn uploads_held(&self, now: i64) -> bool {
        self.upload_hold_until_ms.is_some_and(|until| now < until)
    }

    // Returns the index's id for a game version label, or nothing when it is unknown.
    fn version_of(&self, label: Option<&str>) -> Option<u16> {
        let label = label?;
        self.versions.iter().find(|(_, l)| l == label).map(|(id, _)| *id)
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub(super) struct IdleStamp {
    packs: [(u64, i64); 3],
    index: u64,
    flags: (bool, bool),
    #[serde(default)]
    takes: u8,
    #[serde(default)]
    refused: Option<i64>,
    version: Option<String>,
    api: String,
    #[serde(default)]
    layouts: bool,
}

impl IdleStamp {
    // Stamps the packs, index, settings and refusals that decide whether a pass has work.
    fn of(dir: &Path, flags: (bool, bool), takes: u8, version: Option<String>, api: String, now: i64) -> IdleStamp {
        let packs = [SHARED_FILE, RECORDING_FILE, LIBRARY_FILE].map(|name| stat(dir, name));
        let refused = first_refusal(dir, now);
        IdleStamp { packs, index: stat(dir, INDEX_FILE).0, flags, takes, refused, version, api, layouts: false }
    }
}

// Returns a file's size and change time, zeros when it is missing.
fn stat(dir: &Path, name: &str) -> (u64, i64) {
    std::fs::metadata(dir.join(name)).map_or((0, 0), |m| (m.len(), mtime_ms(&m)))
}

// Tells whether nothing changed since the last quiet pass, never right after fresh index pages.
fn idle(fresh: bool, now: &IdleStamp, last: Option<&IdleStamp>) -> bool {
    !fresh && last == Some(now)
}

// Reads the game's shared.json, or a fresh record when it is missing or damaged.
pub(super) fn load_saved(dir: &Path) -> Saved {
    std::fs::read(dir.join(SAVED_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

// Writes the game's shared.json in one step, ignoring a failure.
fn save_saved(dir: &Path, saved: &Saved) {
    if let Ok(bytes) = serde_json::to_vec_pretty(saved) {
        let _ = write_atomic(&dir.join(SAVED_FILE), &bytes);
    }
}

// Deletes the sent list and part files an older build kept beside shared.json.
pub(super) fn clear_old_parts(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(OLD_SENT_FILE));
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(OLD_PART_PREFIX) && name.ends_with(OLD_PART_SUFFIX) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

// ------------ Choosing What To Fetch ------------
// Own version first, then newer before older: D3D12 takes pipelines (up to a quarter of the share) then their shaders,
// D3D11 takes shaders after input layouts where each layout compiles a vertex shader. Close records share a request.
type Rank = (bool, Reverse<u16>, u32);

// Ranks an entry own version first, then newest, then by index order.
fn rank(e: &Listed, own: Option<u16>) -> Rank {
    (Some(e.version) != own, Reverse(e.version), e.n)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Round {
    Items,
    Refs,
    Layouts,
    Blobs,
}

// Returns the fetch rounds for an API, pipelines then shaders on DX12 and layouts then shaders on DX11.
fn rounds(api: &str) -> &'static [Round] {
    match api {
        "dx12" => &[Round::Items, Round::Refs],
        "dx11" => &[Round::Layouts, Round::Blobs],
        _ => &[],
    }
}

// Tells whether this GPU takes D3D11 input layouts, compiling recorded ones that need them.
pub(super) fn takes_layouts(caps: Option<Caps>) -> bool {
    caps.is_some_and(|caps| caps.compile_recorded && caps.vs_needs_layouts)
}

// Chooses the missing shaders that whole pipelines name, best ranked first, within the room.
fn closure<'a>(
    index: &[Listed],
    items: impl IntoIterator<Item = (&'a Key, &'a [Key])>,
    have: impl Fn(&Key) -> bool,
    own: Option<u16>,
    room: u64,
) -> Vec<Listed> {
    let listed: HashMap<Key, &Listed> = index.iter().map(|e| (e.key, e)).collect();
    let mut order: Vec<(Option<Rank>, &Key, &[Key])> =
        items.into_iter().map(|(key, refs)| (listed.get(key).map(|e| rank(e, own)), key, refs)).collect();
    order.sort_by_key(|(at, key, _)| (at.is_none(), *at, **key));
    let (mut chosen, mut taken, mut used) = (Vec::new(), HashSet::new(), 0u64);
    for (_, _, refs) in order {
        let lacking: Option<Vec<Listed>> =
            refs.iter().filter(|r| !have(*r) && !taken.contains(*r)).map(|r| listed.get(r).map(|e| **e)).collect();
        let Some(lacking) = lacking else {
            continue;
        };
        let cost: u64 = lacking.iter().map(Listed::cost).sum();
        if used + cost <= room {
            used += cost;
            taken.extend(lacking.iter().map(|e| e.key));
            chosen.extend(lacking);
        }
    }
    chosen
}

// Chooses the missing entries of one kind, best ranked first, as many as fit the room.
fn choose(index: &[Listed], kind: u8, skip: impl Fn(&Key) -> bool, own: Option<u16>, room: u64) -> Vec<Listed> {
    let mut missing: Vec<Listed> = index.iter().filter(|e| e.kind == kind && !skip(&e.key)).copied().collect();
    missing.sort_by_key(|e| rank(e, own));
    let mut used = 0u64;
    missing
        .into_iter()
        .filter(|e| {
            let fits = used + e.cost() <= room;
            if fits {
                used += e.cost();
            }
            fits
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
struct Run {
    segment: u32,
    from: u64,
    to: u64,
    keys: HashSet<Key>,
}

// Groups chosen entries into ranged reads, merging close ones in a segment up to 8 MiB each.
fn runs(mut chosen: Vec<Listed>) -> Vec<Run> {
    chosen.sort_by_key(|e| (e.segment, e.at));
    let mut out: Vec<Run> = Vec::new();
    for e in chosen {
        match out.last_mut() {
            Some(run) if run.segment == e.segment && e.at as u64 <= run.to + MERGE_GAP && e.end() - run.from <= MAX_RUN => {
                run.to = run.to.max(e.end());
                run.keys.insert(e.key);
            }
            _ => out.push(Run { segment: e.segment, from: e.at as u64, to: e.end(), keys: HashSet::from([e.key]) }),
        }
    }
    out
}

// Builds the Range header for one read.
fn range_header(run: &Run) -> String {
    format!("bytes={}-{}", run.from, run.to.saturating_sub(1))
}

// Returns where in the segment the response body starts, or nothing for another status.
fn body_starts_at(code: u16, content_range: Option<&str>) -> Option<u64> {
    match code {
        200 => Some(0),
        206 => content_range?.trim().strip_prefix("bytes ")?.split('-').next()?.trim().parse().ok(),
        _ => None,
    }
}

// ------------ Saving What Arrives ------------
// Checked records go to the end of shared.pack; a pipeline lands once all its shaders are here, and an input layout is
// new D3D11 work. A sink holds its game's turn while it lives and counts only the entries this PC takes.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::backend) struct Arrived {
    pub(super) entries: usize,
    pub(super) blobs: usize,
    pub(super) items: usize,
    pub(super) layouts: usize,
}

impl Arrived {
    // Counts the arrivals that are new work, pipelines on DX12 and shaders and layouts otherwise.
    pub(super) fn fresh(&self, api: &str) -> usize {
        match api {
            "dx12" => self.items,
            _ => self.blobs + self.layouts,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Held {
    item: bool,
    cost: u64,
    refs: Vec<Key>,
}

type HeldScan = Arc<(HashMap<Key, Held>, u64)>;

static HELD: LazyLock<Mutex<HashMap<PathBuf, ((u64, i64), HeldScan)>>> = LazyLock::new(Default::default);

// Returns what shared.pack holds, reusing the last scan while the file is unchanged.
fn read_held(path: &Path) -> HeldScan {
    let Ok(meta) = std::fs::metadata(path) else {
        HELD.lock().remove(path);
        return HeldScan::default();
    };
    let stamp = (meta.len(), mtime_ms(&meta));
    if let Some((_, scan)) = HELD.lock().get(path).filter(|(at, _)| *at == stamp) {
        return Arc::clone(scan);
    }
    let scan = Arc::new(walk_held(path));
    HELD.lock().insert(path.to_path_buf(), (stamp, Arc::clone(&scan)));
    scan
}

// Trims the remembered shared.pack scans down to the newest ones.
pub(super) fn trim_held() {
    super::library::keep_newest(&mut HELD.lock(), super::library::KEEP_NEWEST, |((_, at), _)| *at);
}

// Walks shared.pack for its entries, their costs and shader keys, and the length of its whole records.
fn walk_held(path: &Path) -> (HashMap<Key, Held>, u64) {
    let mut held = HashMap::new();
    let good = File::open(path)
        .and_then(|file| {
            pack::walk(file, MAX_ITEM_BYTES, |found| match found {
                pack::Found::Blob { key, len, .. } => {
                    held.insert(key, Held { item: false, cost: disk_cost(false, len), refs: Vec::new() });
                }
                pack::Found::Item { raw, .. } => {
                    if let Some(item) = pack::decode_framed(&raw) {
                        let cost = disk_cost(true, raw.len() as u64);
                        let item = Held { item: !matches!(item, Record::Layout11(_)), cost, refs: item.keys() };
                        held.insert(pack::sha1_of(&raw), item);
                    }
                }
                pack::Found::Session(_) => {}
            })
        })
        .unwrap_or(0);
    (held, good)
}

// Joins the keys held in shared.pack, recorded and in the library.
fn known_of(held: &HashMap<Key, Held>, recorded: &HashSet<Key>, library: &HashSet<Key>) -> HashSet<Key> {
    held.keys().chain(recorded).chain(library).copied().collect()
}

static SET_ASIDE: LazyLock<Mutex<HashMap<PathBuf, ((u64, i64), HashSet<Key>)>>> = LazyLock::new(Default::default);

#[derive(Default)]
pub(super) struct Sink {
    dir: PathBuf,
    _turn: Option<OwnedMutexGuard<()>>,
    pub(super) saved: Saved,
    pub(super) flags: u8,
    pub(super) layouts: bool,
    held: HashMap<Key, Held>,
    known: HashSet<Key>,
    recorded: HashSet<Key>,
    library: HashSet<Key>,
    settled: HashSet<Key>,
    aside: HashSet<Key>,
    good: u64,
    restarted: bool,
    arrived: Arrived,
    waiting: Vec<Key>,
}

impl Sink {
    // Opens a game's download state, holding its turn, with the cursor read from the index copy.
    pub(super) fn new(dir: &Path, turn: Option<OwnedMutexGuard<()>>) -> Sink {
        let _ = std::fs::create_dir_all(dir);
        let mut saved = load_saved(dir);
        saved.cursor = last_listed(dir);
        Sink { dir: dir.to_path_buf(), _turn: turn, saved, ..Sink::default() }
    }

    // Reads what the game's packs hold and which pipelines still wait for their shaders.
    pub(super) fn scan_packs(&mut self) {
        let scan = read_held(&self.dir.join(SHARED_FILE));
        let (held, good) = (scan.0.clone(), scan.1);
        let recording = pack_scan(&self.dir, RECORDING_FILE);
        let library = pack_keys(&self.dir, LIBRARY_FILE);
        let mut recorded = recording.blobs;
        recorded.extend(recording.items);
        let known = known_of(&held, &recorded, &library);
        let mut settled =
            load_keys(&self.dir.join(WARMED_FILE), &load_state(&self.dir)).map(|file| file.keys).unwrap_or_default();
        settled.extend(load_crashed(&self.dir.join(CRASHED_FILE)).map(|file| file.keys).unwrap_or_default());
        self.waiting = held
            .iter()
            .filter(|(key, h)| h.item && !settled.contains(*key) && !h.refs.iter().all(|r| known.contains(r)))
            .map(|(key, _)| *key)
            .collect();
        let files = stat(&self.dir, LIBRARY_FILE);
        let aside = SET_ASIDE.lock().get(&self.dir).filter(|(at, _)| *at == files).map(|(_, keys)| keys.clone());
        (self.held, self.good, self.known, self.recorded, self.library, self.settled, self.aside) =
            (held, good, known, recorded, library, settled, aside.unwrap_or_default());
    }

    // Saves the game's shared.json.
    fn save(&self) {
        save_saved(&self.dir, &self.saved);
    }

    // Returns the space left in shared.pack's 512 MiB budget.
    fn room(&self) -> u64 {
        SHARED_BUDGET.saturating_sub(self.good.max(pack::HEADER_LEN as u64))
    }

    // Tells whether a key is held in shared.pack or the library.
    pub(super) fn stored(&self, key: &Key) -> bool {
        self.held.contains_key(key) || self.library.contains(key)
    }

    // Tells whether a key is in the game's library pack.
    pub(super) fn in_library(&self, key: &Key) -> bool {
        self.library.contains(key)
    }

    // Stamps the game's current state, for telling whether the next pass is idle.
    pub(super) fn stamp(&self, flags: (bool, bool), version: Option<String>, api: String) -> IdleStamp {
        let stamp = IdleStamp::of(&self.dir, flags, self.flags, version, api, crate::backend::now_ms());
        IdleStamp { layouts: self.layouts, ..stamp }
    }

    // Tells whether this pass has nothing new to do since the last quiet one.
    pub(super) fn idle(&self, fresh: bool, stamp: &IdleStamp) -> bool {
        idle(fresh, stamp, self.saved.idle.as_ref())
    }

    // Takes one page of the shared index, starting over when the server rebuilt or rewound it.
    fn take_page(&mut self, page: &Page) -> std::io::Result<Paged> {
        self.saved.versions = page.versions.clone();
        self.flags = page.flags;
        let rebuilt = page.epoch != self.saved.epoch;
        if rebuilt || page.revision < self.saved.revision || self.saved.cursor > page.revision {
            let _ = std::fs::remove_file(self.dir.join(INDEX_FILE));
            self.saved.cursor = 0;
            self.saved.revision = page.revision;
            self.saved.epoch = page.epoch;
            self.restarted = true;
            return Ok(Paged::Restarted);
        }
        self.saved.revision = page.revision;
        let paged = paging(page, self.saved.cursor);
        if let Paged::More(last) = paged {
            append_index(&self.dir, &page.entries)?;
            self.saved.cursor = last;
        }
        Ok(paged)
    }

    // Reads the saved index copy, dropping it to be read again when it doesn't check out.
    fn read_index(&mut self) -> std::io::Result<Option<Arc<[Listed]>>> {
        let index = load_index(&self.dir)?;
        if index.is_none() {
            log::warn!("shaders: the saved copy of the shared shader index did not check out, so it is read again");
            let _ = std::fs::remove_file(self.dir.join(INDEX_FILE));
            self.saved.cursor = 0;
        }
        Ok(index.map(Arc::from))
    }

    // Saves the wanted records of a download that check out and are new, skipping the rest.
    fn take(&mut self, wanted: &HashSet<Key>, bytes: &[u8]) -> std::io::Result<()> {
        let (mut out, mut kept, mut taken) = (Vec::new(), Vec::new(), HashSet::new());
        let (mut rejected, mut at) = (0usize, 0usize);
        while let Ok(len) = record_len(&bytes[at..]) {
            let record = &bytes[at..at + len];
            at += len;
            let key = key_at(record, 1);
            if !wanted.contains(&key) || self.known.contains(&key) || taken.contains(&key) {
                continue;
            }
            match decode_entry(record) {
                Ok(entry) => {
                    out.extend(entry.pack_bytes());
                    let cost = disk_cost(entry.kind != KIND_BLOB, entry.raw.len() as u64);
                    let held = Held { item: entry.kind == KIND_ITEM, cost, refs: entry.refs };
                    taken.insert(entry.key);
                    kept.push((entry.key, entry.kind, held));
                }
                Err(reason) => {
                    rejected += 1;
                    log::debug!("shaders: skipped a shared entry ({reason:?})");
                }
            }
        }
        if rejected > 0 {
            log::warn!("shaders: {rejected} shared entries did not check out and were skipped");
        }
        self.append(&out)?;
        for (key, kind, held) in kept {
            self.known.insert(key);
            self.note(key, kind);
            self.held.insert(key, held);
        }
        Ok(())
    }

    // Counts an arrived entry by kind, noting pipelines that still wait to be compiled.
    fn note(&mut self, key: Key, kind: u8) {
        self.arrived.entries += 1;
        match kind {
            KIND_BLOB if !self.library.contains(&key) => self.arrived.blobs += 1,
            KIND_LAYOUT => self.arrived.layouts += 1,
            KIND_ITEM if !self.settled.contains(&key) => self.waiting.push(key),
            _ => {}
        }
    }

    // Tells whether this PC takes an entry, input layouts only when it uses them.
    fn takes(&self, e: &Listed) -> bool {
        e.kind != KIND_LAYOUT || self.layouts
    }

    // Tells whether shared.pack ends in a record cut short.
    pub(super) fn cut(&self) -> bool {
        std::fs::metadata(self.dir.join(SHARED_FILE)).is_ok_and(|meta| meta.len() > self.good)
    }

    // Returns what arrived, counting only pipelines whose shaders are all here.
    pub(super) fn arrival(&self) -> Arrived {
        let complete = |key: &Key| self.held.get(key).is_some_and(|h| h.refs.iter().all(|r| self.known.contains(r)));
        Arrived { items: self.waiting.iter().filter(|key| complete(key)).count(), ..self.arrived }
    }

    // Appends records to shared.pack after its last whole record, writing the header first when new.
    fn append(&mut self, out: &[u8]) -> std::io::Result<()> {
        if out.is_empty() {
            return Ok(());
        }
        let mut bytes = if self.good == 0 { pack::header() } else { Vec::new() };
        bytes.extend_from_slice(out);
        let mut file = OpenOptions::new().write(true).create(true).truncate(false).open(self.dir.join(SHARED_FILE))?;
        if file.metadata()?.len() > self.good {
            file.set_len(self.good)?;
        }
        file.seek(SeekFrom::Start(self.good))?;
        file.write_all(&bytes)?;
        self.good += bytes.len() as u64;
        Ok(())
    }

    // Saves the counts of entries listed, held and recorded, and when this game was checked and synced.
    pub(super) fn settle(&mut self, index: &[Listed], now: i64, synced: bool, idle: Option<IdleStamp>) {
        let listed: HashSet<Key> = index.iter().map(|e| e.key).collect();
        let taken: Vec<&Listed> = index.iter().filter(|e| self.takes(e)).collect();
        self.saved.entries = taken.len() as u64;
        self.saved.have = taken.iter().filter(|e| self.known.contains(&e.key)).count() as u64;
        self.saved.mine = taken.iter().filter(|e| self.recorded.contains(&e.key)).count() as u64;
        self.saved.foreign = self.held.values().filter(|h| self.foreign(h, &listed)).count() as u64;
        self.saved.checked_at_ms = Some(now);
        if synced {
            self.saved.synced_at_ms = Some(now);
        }
        self.saved.idle = idle.filter(|_| synced);
        self.save();
    }

    // Marks the game as checked and synced now.
    pub(super) fn touch(&mut self, now: i64) {
        (self.saved.checked_at_ms, self.saved.synced_at_ms) = (Some(now), Some(now));
        self.save();
    }

    // Tells whether a key is held outside shared.pack, recorded or in the library.
    fn outside(&self, key: &Key) -> bool {
        self.recorded.contains(key) || self.library.contains(key)
    }

    // Tells whether a held pipeline names a shader neither listed nor held outside shared.pack.
    fn foreign(&self, held: &Held, listed: &HashSet<Key>) -> bool {
        held.item && held.refs.iter().any(|r| !self.outside(r) && !listed.contains(r))
    }

    // Returns the held pipelines whose shaders can no longer be had.
    fn foreign_held(&self, index: &[Listed]) -> HashSet<Key> {
        let listed: HashSet<Key> = index.iter().map(|e| e.key).collect();
        self.held.iter().filter(|(_, h)| self.foreign(h, &listed)).map(|(key, _)| *key).collect()
    }

    // Chooses the pipelines to hold within the share, skipping dead and set-aside ones.
    fn item_share(&self, index: &[Listed], own: Option<u16>, cap: u64) -> Vec<Listed> {
        let dead = self.foreign_held(index);
        choose(index, KIND_ITEM, |key| dead.contains(key) || self.aside.contains(key), own, cap)
    }

    // Chooses the entries one fetch round brings in for the game.
    fn round(&self, round: Round, index: &[Listed], own: Option<&str>) -> Vec<Listed> {
        let own = self.saved.version_of(own);
        let known = |key: &Key| self.known.contains(key);
        match round {
            Round::Items => {
                let share = self.item_share(index, own, SHARED_BUDGET / ITEM_SHARE);
                choose(&share, KIND_ITEM, known, own, self.room())
            }
            Round::Refs => {
                let items = self.held.iter().filter(|(_, h)| h.item).map(|(key, h)| (key, h.refs.as_slice()));
                closure(index, items, known, own, self.room())
            }
            Round::Layouts if self.layouts && self.flags & FLAG_LAYOUTS != 0 => {
                choose(index, KIND_LAYOUT, known, own, self.room())
            }
            Round::Layouts => Vec::new(),
            Round::Blobs => choose(index, KIND_BLOB, known, own, self.room()),
        }
    }
}

// ------------ Downloading ------------
// The index comes up to date, then each round's entries are read in as few ranged requests as possible and whole
// records are saved as they stream in. A read that doesn't split into whole records isn't asked for again this run.
static BROKEN: LazyLock<Mutex<HashSet<(String, u32, u64, u64)>>> = LazyLock::new(Default::default);

// Runs work on the game's sink on a blocking thread.
pub(super) async fn on_sink<T: Send + 'static>(
    sink: &Arc<Mutex<Sink>>,
    work: impl FnOnce(&mut Sink) -> T + Send + 'static,
) -> Result<T, Failure> {
    let sink = Arc::clone(sink);
    host::spawn_blocking(move || work(&mut sink.lock()))
        .await
        .map_err(|e| Failure::Error(e.to_string()))
}

// Brings the saved shared index up to date page by page and tells whether anything new came.
pub(super) async fn sync_index(server: &Server, sink: &Arc<Mutex<Sink>>) -> Result<bool, Failure> {
    let (mut fresh, mut restarted) = (false, false);
    loop {
        let cursor = sink.lock().saved.cursor;
        let page = server.entries(cursor).await?;
        let paged = on_sink(sink, move |s| s.take_page(&page))
            .await?
            .map_err(|e| Failure::Error(format!("could not save the shared shader index: {e}")))?;
        match paged {
            Paged::Done => return Ok(fresh),
            Paged::More(_) => fresh = true,
            Paged::Restarted if !restarted => {
                BROKEN.lock().retain(|place| place.0 != server.game);
                (fresh, restarted) = (true, true);
            }
            Paged::Stuck | Paged::Restarted => return Err(Failure::Error("the shared shader index did not move".into())),
        }
    }
}

// Returns the saved shared index, fetching it again once when it doesn't check out.
pub(super) async fn listed_index(server: &Server, sink: &Arc<Mutex<Sink>>) -> Result<Arc<[Listed]>, Failure> {
    let mut again = false;
    loop {
        let index = on_sink(sink, Sink::read_index)
            .await?
            .map_err(|e| Failure::Error(format!("could not read the shared shader index: {e}")))?;
        match index {
            Some(index) => return Ok(index),
            None if again => return Err(Failure::Error("the shared shader index did not check out".into())),
            None => {
                sync_index(server, sink).await?;
                again = true;
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Framed {
    Whole,
    Cut(usize),
    Broken,
}

struct Framer {
    skip: usize,
    span: usize,
    taken: usize,
    ready: usize,
    buf: Vec<u8>,
}

impl Framer {
    // Starts framing a response that skips some leading bytes and spans one read.
    fn new(skip: u64, span: u64) -> Framer {
        Framer { skip: skip as usize, span: span as usize, taken: 0, ready: 0, buf: Vec::new() }
    }

    // Adds a downloaded chunk within the read and finds the whole records it completes.
    fn add(&mut self, chunk: &[u8]) {
        let cut = self.skip.min(chunk.len());
        self.skip -= cut;
        let data = &chunk[cut..];
        let room = self.span - self.taken - self.buf.len();
        self.buf.extend_from_slice(&data[..data.len().min(room)]);
        while let Ok(len) = record_len(&self.buf[self.ready..]) {
            self.ready += len;
        }
    }

    // Tells whether the whole read has arrived.
    fn full(&self) -> bool {
        self.taken + self.buf.len() >= self.span
    }

    // Takes the whole records that are ready so far.
    fn take(&mut self) -> Vec<u8> {
        let ready = std::mem::take(&mut self.ready);
        self.taken += ready;
        self.buf.drain(..ready).collect()
    }

    // Tells whether the read came whole, was cut short, or did not split into whole records.
    fn finish(&self) -> Framed {
        if !self.full() {
            Framed::Cut(self.taken + self.buf.len())
        } else if self.buf.len() > self.ready {
            Framed::Broken
        } else {
            Framed::Whole
        }
    }
}

// Saves a batch of downloaded records into the sink.
async fn keep(sink: &Arc<Mutex<Sink>>, wanted: &Arc<HashSet<Key>>, bytes: Vec<u8>) -> Result<(), Failure> {
    if bytes.is_empty() {
        return Ok(());
    }
    let wanted = Arc::clone(wanted);
    on_sink(sink, move |s| s.take(&wanted, &bytes))
        .await?
        .map_err(|e| Failure::Error(format!("could not save the shared shaders: {e}")))
}

// Downloads one ranged read and saves its records as they stream in, marking a broken read.
async fn fetch_run(server: &Server, sink: &Arc<Mutex<Sink>>, run: Run) -> Result<(), Failure> {
    let mut response = http::download_client()
        .get(server.url(&format!("segments/{}", run.segment)))
        .header(RANGE, range_header(&run))
        .header(ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(reqwest_failure)?;
    let code = response.status().as_u16();
    if code != 200 && code != 206 {
        return Err(answer_failure(response, false).await);
    }
    let range = response.headers().get(CONTENT_RANGE).and_then(|v| v.to_str().ok()).map(str::to_string);
    let start = body_starts_at(code, range.as_deref())
        .filter(|at| *at <= run.from)
        .ok_or_else(|| Failure::Error("the server sent the wrong part of a shared segment".into()))?;
    let place = (server.game.clone(), run.segment, run.from, run.to);
    let wanted = Arc::new(run.keys);
    let mut framer = Framer::new(run.from - start, run.to - run.from);
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => framer.add(&chunk),
            Ok(None) => break,
            Err(e) => {
                keep(sink, &wanted, framer.take()).await?;
                return Err(reqwest_failure(e));
            }
        }
        if framer.ready >= COMMIT_BYTES {
            keep(sink, &wanted, framer.take()).await?;
        }
        if framer.full() {
            break;
        }
    }
    keep(sink, &wanted, framer.take()).await?;
    match framer.finish() {
        Framed::Whole => Ok(()),
        Framed::Cut(got) => {
            Err(Failure::Offline(format!("a shared segment read stopped after {got} of {} bytes", framer.span)))
        }
        Framed::Broken => {
            BROKEN.lock().insert(place);
            Err(Failure::Error("a shared segment did not split into whole entries".into()))
        }
    }
}

// Tells whether a read was found broken earlier in this run.
fn broken(game: &str, run: &Run) -> bool {
    BROKEN.lock().contains(&(game.to_string(), run.segment, run.from, run.to))
}

// Logs a failed read and keeps going, remembering the first error, but passes other failures on.
fn carry_on(game: &str, result: Result<(), Failure>, first_error: &mut Option<Failure>) -> Result<(), Failure> {
    match result {
        Err(Failure::Error(e)) => {
            log::warn!("shaders: {game}: a shared segment read failed: {e}");
            first_error.get_or_insert(Failure::Error(e));
            Ok(())
        }
        other => other,
    }
}

// Tells whether downloading may go on, with sharing and the game both turned on.
fn keep_fetching(download_on: bool, game_on: bool) -> bool {
    download_on && game_on
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Fetched {
    pub(super) finished: bool,
    pub(super) chosen: usize,
}

// Downloads each round's chosen entries for the game and tells whether it finished.
pub(super) async fn download(
    app: &App,
    server: &Server,
    sink: &Arc<Mutex<Sink>>,
    index: &Arc<[Listed]>,
    own: Option<&str>,
    api: &str,
) -> Result<Fetched, Failure> {
    let (mut first_error, mut chosen) = (None, 0);
    for &round in rounds(api) {
        let (index, own) = (Arc::clone(index), own.map(str::to_string));
        let (count, bytes, reads) = on_sink(sink, move |s| {
            let picked = s.round(round, &index, own.as_deref());
            (picked.len(), picked.iter().map(Listed::cost).sum::<u64>(), runs(picked))
        })
        .await?;
        chosen += count;
        if count > 0 {
            let (game, kib, requests) = (&server.game, bytes / 1024, reads.len());
            log::info!("shaders: {game}: fetching {count} shared entries (about {kib} KiB) in {requests} requests");
        }
        for run in reads {
            if !keep_fetching(shared_on(app), game_enabled(app, &server.game)) {
                log::info!("shaders: {}: downloading stopped because sharing was turned off", server.game);
                return first_error.map_or(Ok(Fetched { finished: false, chosen }), Err);
            }
            if broken(&server.game, &run) {
                log::debug!("shaders: {}: a segment read that didn't split into whole entries is left out", server.game);
                continue;
            }
            carry_on(&server.game, fetch_run(server, sink, run).await, &mut first_error)?;
        }
    }
    first_error.map_or(Ok(Fetched { finished: true, chosen }), Err)
}

#[cfg(test)]
pub(super) mod tests;
