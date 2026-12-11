// ------------ Shared Shader Downloads And Uploads ------------
// Fetches the shared shaders a game is missing, trims what it keeps of them, and uploads this PC's own compiled
// shaders when sharing is on.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;
use peebify_helpers::shaders::pack::{self, Key, Record, Session, SESSION_OTHER_GPU};
use peebify_transfer::fsx::replace_retrying;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, RANGE};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::OwnedMutexGuard;

use crate::backend::shaders::cache::is_directx;
use crate::backend::shaders::cloud::{
    answer_failure, append_index, decode_entry, disk_cost, encode_entry, key_at, last_listed, load_index, paging,
    record_len, reqwest_failure, set_uploading, u32_at, whole_container, Failure, Listed, Page, Paged, Server,
    FLAG_FILE_REFS, FLAG_LAYOUTS, FLAG_STATE_OBJECTS, INDEX_FILE, KIND_BLOB, KIND_ITEM, KIND_LAYOUT, MAX_BLOB_BYTES,
    MAX_BODY_BYTES, MAX_ITEM_BYTES, MAX_REFS,
};
use crate::backend::shaders::gpu::Caps;
use crate::backend::shaders::library::{
    mtime_ms, pack_keys, pack_scan, write_atomic, writer_tmp, LIBRARY_FILE, RECORDING_FILE, SHARED_FILE,
};
use crate::backend::shaders::recorder::opted_in;
use crate::backend::shaders::status::{
    game_enabled, load_crashed, load_keys, load_state, share_flags, shared_on, CRASHED_FILE, WARMED_FILE,
};
use crate::backend::system::host::{self, App};
use crate::backend::system::http;

// ------------ Shared Shader Downloads ------------
// Brings the entries this PC lacks into shared.pack (own game version first, up to a size per game) as whole checked
// records, following the copy of each game's shared index, and trims shared.pack back to what still matters.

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

// ------------ Trimming shared.pack ------------
// Keeps what a download for the current API would hold, then the other API's and other versions' entries while they
// fit; a pipeline for another version that goes isn't fetched again until the game's files change.

pub(in crate::backend::shaders) struct Trimmed {
    pub(in crate::backend::shaders) before: u64,
    pub(in crate::backend::shaders) after: u64,
    pub(in crate::backend::shaders) unlisted: usize,
    pub(in crate::backend::shaders) older: usize,
    pub(in crate::backend::shaders) damaged: usize,
}

// Tells whether shared.pack is worth rewriting, after a restart, unlisted entries or 32 MiB left out.
fn needs_compaction(restarted: bool, unlisted: usize, left_out: u64) -> bool {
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
fn rewrite(path: &Path, keep: &HashSet<Key>) -> std::io::Result<(HashMap<Key, Held>, u64)> {
    let tmp = writer_tmp(path);
    let result = write_kept(path, &tmp, keep).and_then(|kept| replace_retrying(&tmp, path).map(|()| kept));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

impl Sink {
    // Returns the keys shared.pack should keep, the current API first, then the rest while they fit.
    fn ideal(&self, index: &[Listed], own: Option<u16>, apis: &[&str]) -> HashSet<Key> {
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

// ------------ Shared Shader Uploads ------------
// What this PC recorded that the index doesn't list and neither shared.pack nor the game's own files hold, from clean
// sessions of the installed version: blobs first and the items that use them after, in batches of at most 8 MiB.

const UPLOAD_BATCH_BYTES: usize = 8 * 1024 * 1024;
const UPLOAD_BATCH_RECORDS: usize = 2048;
const UPLOAD_BATCH_RAW: usize = 64 * 1024 * 1024;
pub(super) const REFUSED_FILE: &str = "shared-refused.bin";
const REFUSED_ENTRY: usize = 28;
pub(super) const REFUSED_FOR_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_REFUSED: usize = 20_000;

static TOLD_UNSENT: LazyLock<Mutex<HashMap<String, &'static str>>> = LazyLock::new(Default::default);

#[derive(Clone)]
enum Local {
    Blob { key: Key, at: u64, len: usize, session: Option<Arc<Session>> },
    Item { kind: u8, key: Key, at: u64, len: usize, refs: Vec<Key>, roots: Vec<Key>, session: Option<Arc<Session>> },
}

impl Local {
    // Returns the content key of this recorded blob or item.
    fn key(&self) -> Key {
        match self {
            Local::Blob { key, .. } | Local::Item { key, .. } => *key,
        }
    }

    // Returns the session mark recorded before this entry, if there was one.
    fn session(&self) -> Option<&Session> {
        match self {
            Local::Blob { session, .. } | Local::Item { session, .. } => session.as_deref(),
        }
    }

    // Returns the shader keys an item names, or nothing for a blob.
    fn refs(&self) -> &[Key] {
        match self {
            Local::Blob { .. } => &[],
            Local::Item { refs, .. } => refs,
        }
    }

    // Returns the root signature keys an item names, or nothing for a blob.
    fn roots(&self) -> &[Key] {
        match self {
            Local::Blob { .. } => &[],
            Local::Item { roots, .. } => roots,
        }
    }

    // Returns the wire kind of this entry: blob, item or input layout.
    fn kind(&self) -> u8 {
        match self {
            Local::Blob { .. } => KIND_BLOB,
            Local::Item { kind, .. } => *kind,
        }
    }

    // Reads the entry back from the recording and encodes it for upload, or gives none if it fails the checks.
    fn wire(&self, file: &mut File) -> Option<Vec<u8>> {
        let (kind, key, at, len) = match self {
            Local::Blob { key, at, len, .. } => (KIND_BLOB, key, *at, *len),
            Local::Item { kind, key, at, len, .. } => (*kind, key, *at, *len),
        };
        if len > MAX_BLOB_BYTES {
            return None;
        }
        let mut raw = vec![0u8; len];
        file.seek(SeekFrom::Start(at)).ok()?;
        file.read_exact(&mut raw).ok()?;
        if pack::sha1_of(&raw) != *key {
            return None;
        }
        let record = encode_entry(kind, &raw, self.refs());
        decode_entry(&record).is_ok().then_some(record)
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Takes {
    file_refs: bool,
    states: bool,
    layouts: bool,
}

impl Takes {
    // Tells which optional kinds the server takes from its index flags.
    fn of(flags: u8) -> Takes {
        Takes {
            file_refs: flags & FLAG_FILE_REFS != 0,
            states: flags & FLAG_STATE_OBJECTS != 0,
            layouts: flags & FLAG_LAYOUTS != 0,
        }
    }
}

// Reads the recording into its blobs and shareable items, plus the keys only unshared state objects name.
fn read_local(path: &Path, takes: Takes) -> (Vec<Local>, HashSet<Key>) {
    let (mut out, mut held) = (Vec::new(), HashSet::new());
    let Ok(file) = File::open(path) else {
        return (out, held);
    };
    let mut session: Option<Arc<Session>> = None;
    let _ = pack::walk(file, MAX_ITEM_BYTES, |found| match found {
        pack::Found::Session(mark) => session = mark.map(Arc::new),
        pack::Found::Blob { key, at, len } => {
            out.push(Local::Blob { key, at, len: len as usize, session: session.clone() })
        }
        pack::Found::Item { at, raw } => match pack::decode_framed(&raw) {
            Some(item) if shared_kind(&item, takes) => {
                let kind = if matches!(item, Record::Layout11(_)) { KIND_LAYOUT } else { KIND_ITEM };
                let (key, len, refs, roots) = (pack::sha1_of(&raw), raw.len(), item.keys(), item.roots());
                out.push(Local::Item { kind, key, at, len, refs, roots, session: session.clone() });
            }
            Some(Record::State12(object)) => held.extend(object.keys()),
            _ => {}
        },
    });
    (out, held)
}

// Tells whether an item of this kind may be shared with what the server takes.
fn shared_kind(item: &Record, takes: Takes) -> bool {
    match item {
        Record::Graphics12(_) | Record::Compute12(_) => true,
        Record::State12(_) => takes.states,
        Record::Layout11(_) => takes.layouts,
        _ => false,
    }
}

// ------------ Choosing What Goes Up ------------
// Items from clean sessions of the installed version whose shaders are listed, go along or sit in the game's files, and
// their blobs, minus last week's refusals; a non-NVIDIA session shares only input layouts, under the same rules.

// Returns the session flags an entry of this kind may carry and still go up.
fn allowed_flags(kind: u8) -> u8 {
    match kind {
        KIND_LAYOUT => SESSION_OTHER_GPU,
        _ => 0,
    }
}

// Picks the blobs and items to send, blobs first, keeping only complete items from clean current sessions.
fn choose_unsent(
    local: Vec<Local>,
    held: &HashSet<Key>,
    stored: impl Fn(&Key) -> bool,
    in_library: impl Fn(&Key) -> bool,
    listed: &HashSet<Key>,
    label: &str,
    file_refs: bool,
) -> Vec<Local> {
    let clean = |s: Option<&Session>| s.is_some_and(|s| s.flags == 0);
    let current = |l: &Local| l.session().is_some_and(|s| s.flags & !allowed_flags(l.kind()) == 0 && s.label == label);
    let sendable = |b: &Local| {
        matches!(b, Local::Blob { len, .. } if *len <= MAX_BLOB_BYTES) && clean(b.session()) && !stored(&b.key())
    };
    let (blobs, items): (Vec<Local>, Vec<Local>) = local.into_iter().partition(|l| matches!(l, Local::Blob { .. }));
    let usable: HashSet<Key> =
        blobs.iter().filter(|b| sendable(b)).map(Local::key).chain(listed.iter().copied()).collect();
    let reachable = |key: &Key, root: bool| usable.contains(key) || (file_refs && !root && in_library(key));
    let fresh = |key: &Key, seen: &HashSet<Key>| !stored(key) && !listed.contains(key) && !seen.contains(key);
    let (mut seen, mut named, mut later) = (HashSet::new(), HashSet::new(), Vec::new());
    for item in items {
        let refs = item.refs();
        let complete = match item.kind() {
            KIND_LAYOUT => refs.len() == 1 && usable.contains(&refs[0]),
            _ => (1..=MAX_REFS).contains(&refs.len()) && refs.iter().all(|r| reachable(r, item.roots().contains(r))),
        };
        if current(&item) && complete && fresh(&item.key(), &seen) {
            seen.insert(item.key());
            named.extend(refs.iter().copied());
            later.push(item);
        }
    }
    let mut first = Vec::new();
    for blob in blobs {
        let key = blob.key();
        let named_here = named.contains(&key);
        let only_held = held.contains(&key) && !named_here;
        let goes = sendable(&blob) && ((current(&blob) && !only_held) || named_here);
        if goes && fresh(&key, &seen) {
            seen.insert(key);
            first.push(blob);
        }
    }
    first.extend(later);
    first
}

// Lists what this recording holds that the server lacks, leaving out last week's refusals.
fn unsent(
    recording: &Path,
    index: &[Listed],
    label: &str,
    takes: Takes,
    refused: &Refused,
    stored: impl Fn(&Key) -> bool,
    in_library: impl Fn(&Key) -> bool,
) -> Vec<Local> {
    let listed: HashSet<Key> = index.iter().map(|e| e.key).collect();
    let (mut local, held) = read_local(recording, takes);
    local.retain(|entry| !refused.holds(&entry.key()));
    choose_unsent(local, &held, stored, in_library, &listed, label, takes.file_refs)
}

// ------------ Refused Entries ------------
// What peebify.net turned away, kept for 7 days in shared-refused.bin (a 20-byte key and an 8-byte time apiece), at
// most 20,000 with the oldest dropped first, and written only when the list changed.
#[derive(Default, Debug)]
struct Refused {
    keys: HashMap<Key, i64>,
    changed: bool,
}

impl Refused {
    // Reads the refused list from disk, dropping entries older than a week.
    fn load(dir: &Path, now: i64) -> Refused {
        let bytes = std::fs::read(dir.join(REFUSED_FILE)).unwrap_or_default();
        let entries = bytes
            .chunks_exact(REFUSED_ENTRY)
            .map(|entry| (key_at(entry, 0), i64::from_le_bytes(entry[20..].try_into().expect("8 bytes"))));
        let keys: HashMap<Key, i64> =
            entries.filter(|(_, at)| (0..REFUSED_FOR_MS).contains(&now.saturating_sub(*at))).collect();
        let changed = keys.len() * REFUSED_ENTRY != bytes.len();
        Refused { keys, changed }
    }

    // Tells whether this key was refused within the last week.
    fn holds(&self, key: &Key) -> bool {
        self.keys.contains_key(key)
    }

    // Returns the time of the oldest refusal still on the list, if any.
    fn first(&self) -> Option<i64> {
        self.keys.values().min().copied()
    }

    // Adds refused keys at this time and drops the oldest past the cap.
    fn add(&mut self, keys: impl IntoIterator<Item = Key>, now: i64) {
        for key in keys {
            self.keys.insert(key, now);
            self.changed = true;
        }
        if self.keys.len() > MAX_REFUSED {
            let mut by_age: Vec<(i64, Key)> = self.keys.iter().map(|(key, at)| (*at, *key)).collect();
            by_age.sort_unstable();
            for (_, key) in &by_age[..by_age.len() - MAX_REFUSED] {
                self.keys.remove(key);
            }
        }
    }

    // Writes the refused list only when it changed, removing the file once it is empty.
    fn save(&self, dir: &Path) -> std::io::Result<()> {
        if !self.changed {
            return Ok(());
        }
        if self.keys.is_empty() {
            return match std::fs::remove_file(dir.join(REFUSED_FILE)) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let mut entries: Vec<(i64, Key)> = self.keys.iter().map(|(key, at)| (*at, *key)).collect();
        entries.sort_unstable();
        let bytes: Vec<u8> = entries.iter().flat_map(|(at, key)| key.iter().copied().chain(at.to_le_bytes())).collect();
        write_atomic(&dir.join(REFUSED_FILE), &bytes)
    }
}

// Returns when the oldest refusal still in force was made, if any.
pub(super) fn first_refusal(dir: &Path, now: i64) -> Option<i64> {
    Refused::load(dir, now).first()
}

// ------------ Building A Batch ------------
// Each entry is read again from the recording and checked the way the server checks it before it goes. A blob that
// can't be read back, doesn't check out or doesn't fit a request is noted, and every later item that names it stays.

// Builds one upload batch from a start point and gives back where the next one starts.
fn build_batch(path: &Path, list: &[Local], start: usize, failed: &mut HashSet<Key>) -> (Vec<u8>, usize) {
    let mut file = File::open(path).ok();
    let (mut body, mut count, mut unpacked, mut at) = (Vec::new(), 0usize, 0usize, start);
    while at < list.len() {
        let local = &list[at];
        let record = match file.as_mut() {
            Some(file) if !local.refs().iter().any(|r| failed.contains(r)) => local.wire(file),
            _ => None,
        };
        let Some(record) = record.filter(|r| r.len() <= MAX_BODY_BYTES) else {
            if matches!(local, Local::Blob { .. }) {
                failed.insert(local.key());
            }
            at += 1;
            continue;
        };
        let raw_len = u32_at(&record, 21) as usize;
        let over = body.len() + record.len() > UPLOAD_BATCH_BYTES
            || unpacked + raw_len > UPLOAD_BATCH_RAW
            || count >= UPLOAD_BATCH_RECORDS;
        if count > 0 && over {
            break;
        }
        body.extend(record);
        unpacked += raw_len;
        count += 1;
        at += 1;
    }
    (body, at)
}

// Lists the kind and key of every record in a built batch.
fn batch_keys(body: &[u8]) -> Vec<(u8, Key)> {
    let mut at = 0;
    std::iter::from_fn(|| {
        let len = record_len(&body[at..]).ok()?;
        at += len;
        Some((body[at - len], key_at(&body[at - len..], 1)))
    })
    .collect()
}

// ------------ Sending ------------
// Uploads wait while a game runs and stop once sharing is turned off. A full database holds the game's uploads for a
// day; what the server refuses is remembered, and later batches leave out the items that name a refused shader.
#[derive(Default, Clone, Debug, PartialEq)]
pub(super) struct Uploaded {
    pub(super) chosen: usize,
    pub(super) accepted: u64,
    pub(super) duplicates: u64,
    pub(super) waiting: u64,
    pub(super) rejected: u64,
    pub(super) rejected_keys: Vec<Key>,
    pub(super) full: bool,
    pub(super) refused: bool,
    pub(super) said: Option<String>,
    pub(super) stopped: bool,
}

// Returns the blobs of a batch that the server refused or named as rejected.
fn turned_away(batch: &[(u8, Key)], sent: &Uploaded) -> Vec<Key> {
    let rejected: HashSet<&Key> = sent.rejected_keys.iter().collect();
    let blobs = batch.iter().filter(|(kind, key)| *kind == KIND_BLOB && (sent.refused || rejected.contains(key)));
    blobs.map(|(_, key)| *key).collect()
}

// Reads the server's upload answer into its counts and the keys it rejected.
pub(super) fn reply_of(body: &[u8]) -> Result<Uploaded, Failure> {
    let reply: Value = serde_json::from_slice(body)
        .map_err(|e| Failure::Error(format!("the server's answer could not be read: {e}")))?;
    let count = |name: &str| reply[name].as_u64().unwrap_or(0);
    let key = |text: &str| {
        let mut key = [0u8; 20];
        hex::decode_to_slice(text, &mut key).ok().map(|()| key)
    };
    let refused = reply["rejectedKeys"].as_array().into_iter().flatten();
    Ok(Uploaded {
        accepted: count("accepted"),
        duplicates: count("duplicates"),
        waiting: count("waiting"),
        rejected: count("rejected"),
        rejected_keys: refused.filter_map(|k| k.as_str().and_then(key)).collect(),
        ..Uploaded::default()
    })
}

// Tells whether any game is running right now.
pub(super) fn game_running(app: &App) -> bool {
    app.backend().game.is_any_game_active()
}

// Tells whether another batch may go: entries are left, no game runs and sharing is on.
fn keep_sending(next: usize, len: usize, running: bool, upload_on: bool) -> bool {
    next < len && !running && upload_on
}

// Formats what the server said as a quoted note for the log, or nothing.
fn in_words(said: Option<&str>) -> String {
    said.map(|text| format!(" (\"{text}\")")).unwrap_or_default()
}

// Gives the reason for the log when nothing recorded on this PC qualifies to be sent.
fn why_unsent(local: &[Local], opted_in: bool, known: impl Fn(&Key) -> bool) -> &'static str {
    match local {
        [] if !opted_in => "recording is off for this game",
        [] => "nothing is recorded yet",
        _ if local.iter().all(|entry| known(&entry.key())) => "all of it is already on peebify.net",
        _ => "none of it qualifies (another game version, a session with layers or another GPU, or refused this week)",
    }
}

// Returns the reason only when it differs from the one last told for this game.
fn newly_unsent(
    told: &mut HashMap<String, &'static str>,
    game: &str,
    why: Option<&'static str>,
) -> Option<&'static str> {
    match why {
        Some(why) => (told.insert(game.to_string(), why) != Some(why)).then_some(why),
        None => {
            told.remove(game);
            None
        }
    }
}

// Sends this game's unshared recordings in batches until done, stopped or the database is full.
pub(super) async fn upload(
    app: &App,
    server: &Server,
    sink: &Arc<Mutex<Sink>>,
    dir: &Path,
    index: &Arc<[Listed]>,
    version: Option<&str>,
) -> Result<Uploaded, Failure> {
    let mut total = Uploaded::default();
    let Some(label) = version.and_then(pack::version_label).map(str::to_string) else {
        log::info!("shaders: {}: the installed version can't be read, so nothing is shared this time", server.game);
        return Ok(total);
    };
    let recording = dir.join(RECORDING_FILE);
    let opted = opted_in(app, &server.game);
    let (path, listed, wanted, folder) = (recording.clone(), Arc::clone(index), label.clone(), dir.to_path_buf());
    let (mine, mut refused, why) = on_sink(sink, move |s| {
        let refused = Refused::load(&folder, crate::backend::now_ms());
        let takes = Takes::of(s.flags);
        let mine = unsent(&path, &listed, &wanted, takes, &refused, |key| s.stored(key), |key| s.in_library(key));
        let why = mine.is_empty().then(|| {
            let known: HashSet<Key> = listed.iter().map(|e| e.key).collect();
            why_unsent(&read_local(&path, takes).0, opted, |key| s.stored(key) || known.contains(key))
        });
        (mine, refused, why)
    })
    .await?;
    let mine = Arc::new(mine);
    total.chosen = mine.len();
    if let Some(why) = newly_unsent(&mut TOLD_UNSENT.lock(), &server.game, why) {
        log::info!("shaders: {}: nothing recorded on this PC is sent to peebify.net, as {why}", server.game);
    }
    if mine.is_empty() {
        save_refused(server, dir, refused).await;
        return Ok(total);
    }
    set_uploading(app, true);
    let go_on = |next: usize| {
        let upload_on = share_flags(app).0;
        (keep_sending(next, mine.len(), game_running(app), upload_on), !upload_on)
    };
    let (mut next, mut failed) = (0, HashSet::new());
    let result = loop {
        let (more, off) = go_on(next);
        if !more {
            total.stopped = off && next < mine.len();
            break Ok(());
        }
        let (list, path, start, mut gone) = (Arc::clone(&mine), recording.clone(), next, std::mem::take(&mut failed));
        let built = host::spawn_blocking(move || (build_batch(&path, &list, start, &mut gone), gone));
        let ((body, after), gone) = match built.await {
            Ok(batch) => batch,
            Err(e) => break Err(Failure::Error(e.to_string())),
        };
        failed = gone;
        if !body.is_empty() {
            let (more, off) = go_on(next);
            if !more {
                total.stopped = off;
                break Ok(());
            }
            let keys = batch_keys(&body);
            match server.send(body, Some(&label)).await {
                Ok(sent) if sent.full => {
                    sink.lock().saved.hold_uploads(crate::backend::now_ms());
                    let (game, said) = (&server.game, in_words(sent.said.as_deref()));
                    log::info!("shaders: the shared database of {game} is full{said}, so nothing is sent for a day");
                    break Ok(());
                }
                Ok(sent) if sent.refused => {
                    let (game, count, said) = (&server.game, keys.len(), in_words(sent.said.as_deref()));
                    log::warn!("shaders: {game}: peebify.net refused a batch of {count}{said}; it isn't sent for a week");
                    failed.extend(turned_away(&keys, &sent));
                    refused.add(keys.into_iter().map(|(_, key)| key), crate::backend::now_ms());
                }
                Ok(sent) => {
                    total.accepted += sent.accepted;
                    total.duplicates += sent.duplicates;
                    total.waiting += sent.waiting;
                    total.rejected += sent.rejected;
                    failed.extend(turned_away(&keys, &sent));
                    refused.add(sent.rejected_keys, crate::backend::now_ms());
                }
                Err(failure) => break Err(failure),
            }
        }
        next = after;
    };
    if total.stopped {
        log::info!("shaders: {}: uploading stopped because sharing was turned off", server.game);
    }
    if !failed.is_empty() {
        let (game, count) = (&server.game, failed.len());
        log::info!("shaders: {game}: {count} recorded shaders couldn't be read back, checked or sent, so their pipelines stay");
    }
    set_uploading(app, false);
    save_refused(server, dir, refused).await;
    result.map(|()| total)
}

// Saves the refused list off the async thread, logging a failure instead of returning it.
async fn save_refused(server: &Server, dir: &Path, refused: Refused) {
    let folder = dir.to_path_buf();
    let saved = host::spawn_blocking(move || refused.save(&folder)).await;
    if let Ok(Err(e)) = saved {
        log::warn!("shaders: {}: the list of refused shared entries could not be saved: {e}", server.game);
    }
}

// ------------ Tests ------------

#[cfg(test)]
pub(super) mod tests {
    use peebify_helpers::shaders::d3d12::{ComputePso, InputElement};
    use peebify_helpers::shaders::pack::Layout11;

    use crate::backend::shaders::cloud::tests::{container, entry_bytes, key_of, listed, page_bytes, page_in, temp};
    use crate::backend::shaders::cloud::{
        encode_entry, game_json, gzip, parse_page, wire, Entry, FLAG_FILE_REFS, FLAG_STATE_OBJECTS, HEAD, INDEX_ENTRY,
        MAX_BODY_BYTES, PACK_OVERHEAD,
    };

    use super::{needs_compaction, rewrite, REFUSED_FILE, REFUSED_FOR_MS, *};

    // ------------ Shared Shader Downloads Tests ------------
    // Which entries come down and in what order, the per-game room and the pipelines' quarter of it, input layouts,
    // walking shared.pack again only when it changed, and trimming what the index no longer lists.

    fn listed_item(n: u32, key: Key, version: u16, raw: u32) -> Listed {
        Listed { kind: KIND_ITEM, ..listed(n, key, version, 1, n * 100, 10, raw) }
    }

    pub(crate) fn compute(root: Key, shader: Key) -> Record<'static> {
        Record::Compute12(ComputePso { root_signature: root, shader, node_mask: 0, flags: 0 })
    }

    pub(crate) fn layout(vs: Key) -> Record<'static> {
        let element = InputElement {
            name: "POSITION".into(),
            semantic_index: 0,
            format: 6,
            slot: 0,
            offset: 0,
            class: 0,
            step: 0,
        };
        Record::Layout11(Box::new(Layout11 { vs, input: vec![element] }))
    }

    pub(crate) fn scanned(dir: &Path) -> Sink {
        let mut sink = Sink::new(dir, None);
        sink.scan_packs();
        sink
    }

    fn shared_pack(dir: &Path, blobs: &[&[u8]], tail: &[u8]) -> Vec<u8> {
        let mut shared = pack::header();
        for bytes in blobs {
            shared.extend(pack::encode(&Record::Blob { key: key_of(bytes), bytes }));
        }
        shared.extend(tail);
        std::fs::write(dir.join(SHARED_FILE), &shared).unwrap();
        shared
    }

    #[test]
    fn missing_entries_are_chosen_own_version_first_then_newest_within_the_room() {
        let index = [
            listed(1, [1; 20], 1, 1, 0, 10, 100),
            listed(2, [2; 20], 2, 1, 10, 10, 100),
            listed(3, [3; 20], 3, 1, 20, 10, 100),
            listed(4, [4; 20], 2, 1, 30, 10, 100),
            listed(5, [5; 20], 0, 1, 40, 10, 100),
            listed_item(6, [6; 20], 2, 10),
        ];
        let known = HashSet::from([[4; 20]]);
        let order = |own, room| {
            choose(&index, KIND_BLOB, |k| known.contains(k), own, room).iter().map(|e| e.n).collect::<Vec<_>>()
        };
        assert_eq!(order(Some(2), u64::MAX), vec![2, 3, 1, 5], "own version, then newer before older");
        assert_eq!(order(None, u64::MAX), vec![3, 2, 1, 5]);
        assert_eq!(order(Some(2), 2 * (100 + PACK_OVERHEAD)), vec![2, 3], "nothing past the room");
        assert!(order(Some(2), 50).is_empty());
        assert_eq!(rounds("dx11"), &[Round::Layouts, Round::Blobs], "a Direct3D 11 game takes shaders by version");
        assert_eq!(
            rounds("dx12"),
            &[Round::Items, Round::Refs],
            "a Direct3D 12 game never takes a shader no pipeline names"
        );
        assert!(rounds("vulkan").is_empty());
    }

    #[test]
    fn a_pipeline_brings_the_shaders_it_names_whatever_version_sent_them() {
        let (own, old, newer, other, lost) = ([1u8; 20], [2u8; 20], [3u8; 20], [4u8; 20], [9u8; 20]);
        let (shader_a, shader_b, shader_c) = ([11u8; 20], [12u8; 20], [13u8; 20]);
        let index = [
            listed(1, shader_a, 1, 1, 0, 10, 100),
            listed(2, shader_b, 3, 1, 10, 10, 100),
            listed(3, shader_c, 2, 1, 20, 10, 100),
            listed_item(4, own, 3, 50),
            listed_item(5, old, 1, 50),
        ];
        let one = 100 + PACK_OVERHEAD;
        let by_version = choose(&index, KIND_BLOB, |_| false, Some(3), one);
        assert_eq!(
            by_version.iter().map(|e| e.n).collect::<Vec<_>>(),
            vec![2],
            "by version alone shader a misses the cut"
        );

        let items =
            [(old, vec![shader_b]), (own, vec![shader_a]), (other, vec![shader_c]), (newer, vec![shader_a, lost])];
        let pairs = || items.iter().map(|(key, refs)| (key, refs.as_slice()));
        let fetched = |have: &dyn Fn(&Key) -> bool, room| {
            closure(&index, pairs(), have, Some(3), room).iter().map(|e| e.n).collect::<Vec<_>>()
        };
        assert_eq!(fetched(&|_| false, one), vec![1], "the own version's pipeline comes first, its old shader with it");
        assert_eq!(fetched(&|_| false, u64::MAX), vec![1, 2, 3], "then older pipelines, then ones the index lost");
        assert_eq!(fetched(&|key| *key == shader_a, one), vec![2], "nothing this PC already has");
    }

    #[test]
    fn pipelines_take_at_most_a_quarter_of_the_games_share() {
        let dir = temp("item-share");
        let sink = scanned(&dir);
        let size = (SHARED_BUDGET / 10) as u32;
        let mut index: Vec<Listed> = (1..=5).map(|n| listed_item(n, [n as u8; 20], 1, size)).collect();
        index.push(listed(6, [6; 20], 1, 1, 600, 10, 10));
        let chosen = sink.round(Round::Items, &index, None);
        assert_eq!(chosen.iter().map(|e| e.n).collect::<Vec<_>>(), vec![1, 2]);
        assert!(chosen.iter().map(Listed::cost).sum::<u64>() <= SHARED_BUDGET / ITEM_SHARE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pipeline_counts_as_arrived_only_once_every_shader_it_names_is_here() {
        let dir = temp("arrival");
        let (a, b) = (container(30), container(31));
        let item = compute(key_of(&a), key_of(&b));
        let raw = pack::encode(&item);
        let index = [listed(1, key_of(&a), 1, 1, 0, 1, 1), listed(2, key_of(&b), 1, 1, 1, 1, 1)];
        let wanted = HashSet::from([key_of(&a), key_of(&b), key_of(&raw)]);

        let mut sink = scanned(&dir);
        sink.take(&wanted, &[encode_entry(KIND_BLOB, &a, &[]), encode_entry(KIND_ITEM, &raw, &item.keys())].concat())
            .unwrap();
        assert_eq!(
            sink.arrival(),
            Arrived { entries: 2, blobs: 1, items: 0, layouts: 0 },
            "the pipeline still lacks a shader"
        );
        let lacking = sink.round(Round::Refs, &index, None);
        assert_eq!(lacking.iter().map(|e| e.key).collect::<Vec<_>>(), vec![key_of(&b)]);
        drop(sink);

        let mut sink = scanned(&dir);
        let lacking = sink.round(Round::Refs, &index, None);
        assert_eq!(lacking.iter().map(|e| e.key).collect::<Vec<_>>(), vec![key_of(&b)], "a later pass still finds it");
        sink.take(&wanted, &encode_entry(KIND_ITEM, &raw, &item.keys())).unwrap();
        sink.take(&wanted, &encode_entry(KIND_BLOB, &b, &[])).unwrap();
        assert_eq!(
            sink.arrival(),
            Arrived { entries: 1, blobs: 1, items: 1, layouts: 0 },
            "a pipeline from an earlier pass counts once its last shader comes"
        );
        assert!(sink.round(Round::Refs, &index, None).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_card_that_compiles_a_vertex_shader_per_layout_takes_shared_layouts() {
        use crate::backend::shaders::gpu::{caps, Vendor};
        assert!(takes_layouts(Some(caps(Vendor::Amd))));
        assert!(!takes_layouts(Some(caps(Vendor::Nvidia))));
        assert!(!takes_layouts(Some(caps(Vendor::Intel))), "Intel takes shared pipelines and shaders as NVIDIA does");
        assert!(!takes_layouts(Some(caps(Vendor::Other))), "a card that compiles nothing");
        assert!(!takes_layouts(None));
    }

    #[test]
    fn input_layouts_are_fetched_kept_and_counted_only_where_they_are_taken() {
        let dir = temp("layouts");
        let vs = container(40);
        let laid = pack::encode(&layout(key_of(&vs)));
        let index = [
            listed(1, key_of(&vs), 1, 1, 0, 10, vs.len() as u32),
            Listed { kind: KIND_LAYOUT, ..listed(2, key_of(&laid), 1, 1, 10, 10, laid.len() as u32) },
        ];
        let mut nvidia = scanned(&dir);
        nvidia.flags = FLAG_LAYOUTS;
        assert!(nvidia.round(Round::Layouts, &index, None).is_empty(), "NVIDIA never takes a layout");
        assert_eq!(nvidia.round(Round::Blobs, &index, None).len(), 1, "only the shader");
        nvidia.settle(&index, 1, true, None);
        assert_eq!(
            (nvidia.saved.entries, nvidia.saved.have),
            (1, 0),
            "nor counts one, so its numbers stay as they were"
        );
        drop(nvidia);

        let mut amd = scanned(&dir);
        amd.layouts = true;
        assert!(amd.round(Round::Layouts, &index, None).is_empty(), "not before the server says it takes layouts");
        amd.flags = FLAG_LAYOUTS;
        let chosen = amd.round(Round::Layouts, &index, None);
        assert_eq!(chosen.iter().map(|e| e.n).collect::<Vec<_>>(), vec![2]);
        assert_eq!(chosen[0].cost(), laid.len() as u64, "a layout costs its record, like a pipeline");
        let wanted = HashSet::from([key_of(&vs), key_of(&laid)]);
        let sent = [encode_entry(KIND_BLOB, &vs, &[]), encode_entry(KIND_LAYOUT, &laid, &[key_of(&vs)])].concat();
        amd.take(&wanted, &sent).unwrap();
        let arrived = amd.arrival();
        assert_eq!(arrived, Arrived { entries: 2, blobs: 1, items: 0, layouts: 1 });
        assert_eq!((arrived.fresh("dx11"), arrived.fresh("dx12")), (2, 0), "new Direct3D 11 work");
        amd.settle(&index, 1, true, None);
        assert_eq!((amd.saved.entries, amd.saved.have), (2, 2));
        drop(amd);

        let mut again = scanned(&dir);
        (again.layouts, again.flags, again.restarted) = (true, FLAG_LAYOUTS, true);
        assert!(again.round(Round::Layouts, &index, None).is_empty(), "shared.pack holds it now");
        again.compact(&index, None, &["dx11"]).unwrap().unwrap();
        assert!(again.held.contains_key(&key_of(&laid)) && again.held.contains_key(&key_of(&vs)), "a trim keeps both");
        assert_eq!(read_held(&dir.join(SHARED_FILE)).0.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unchanged_shared_pack_is_walked_once_and_a_changed_one_again() {
        let dir = temp("held-cache");
        let (a, b) = (container(40), container(41));
        shared_pack(&dir, &[&a], &[]);
        let path = dir.join(SHARED_FILE);
        let first = read_held(&path);
        assert!(Arc::ptr_eq(&first, &read_held(&path)), "an unchanged file is not walked again");
        shared_pack(&dir, &[&a, &b], &[]);
        let changed = read_held(&path);
        assert!(!Arc::ptr_eq(&first, &changed), "a write changes the stamp");
        assert_eq!((first.0.len(), changed.0.len()), (1, 2));
        assert!(Arc::ptr_eq(&changed, &read_held(&path)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_shared_pack_that_is_gone_is_dropped_from_the_cache() {
        let dir = temp("held-gone");
        shared_pack(&dir, &[&container(42)], &[]);
        let path = dir.join(SHARED_FILE);
        assert_eq!(read_held(&path).0.len(), 1);
        assert!(HELD.lock().contains_key(&path));
        std::fs::remove_file(&path).unwrap();
        assert!(read_held(&path).0.is_empty());
        assert!(!HELD.lock().contains_key(&path), "a missing file keeps nothing for the rest of the run");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pipeline_that_crashes_the_graphics_driver_never_counts_as_arrived() {
        let dir = temp("arrival-crashed");
        let (a, b) = (container(32), container(33));
        let item = compute(key_of(&a), key_of(&b));
        let raw = pack::encode(&item);
        let wanted = HashSet::from([key_of(&a), key_of(&b), key_of(&raw)]);
        let entries = [encode_entry(KIND_BLOB, &a, &[]), encode_entry(KIND_BLOB, &b, &[])].concat();
        let crashed = HashSet::from([key_of(&raw)]);
        crate::backend::shaders::status::save_keys(&dir.join(CRASHED_FILE), "d|Game.exe|dx12", &crashed).unwrap();
        let mut sink = scanned(&dir);
        sink.take(&wanted, &[entries, encode_entry(KIND_ITEM, &raw, &item.keys())].concat()).unwrap();
        assert_eq!(sink.arrival(), Arrived { entries: 3, blobs: 2, items: 0, layouts: 0 });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn entries_the_index_stopped_listing_and_damaged_ones_are_trimmed_away() {
        let dir = temp("trim-unlisted");
        let (a, b, c) = (container(40), container(41), container(42));
        let shared = shared_pack(&dir, &[&a, &b], &pack::encode(&Record::Blob { key: [7; 20], bytes: &c }));
        let index = [listed(1, key_of(&a), 1, 1, 0, 1, a.len() as u32), listed(2, [7; 20], 1, 1, 1, 1, c.len() as u32)];

        let mut sink = scanned(&dir);
        let trimmed = sink.compact(&index, None, &["dx11"]).unwrap().expect("an entry the index no longer lists");
        assert_eq!((trimmed.unlisted, trimmed.older, trimmed.damaged), (1, 0, 1));
        let after = std::fs::read(dir.join(SHARED_FILE)).unwrap();
        assert_eq!(pack::parse(&after).unwrap(), vec![Record::Blob { key: key_of(&a), bytes: &a }]);
        assert_eq!(
            (trimmed.before, trimmed.after, sink.good),
            (shared.len() as u64, after.len() as u64, after.len() as u64)
        );
        assert!(sink.known.contains(&key_of(&a)) && !sink.known.contains(&[7; 20]), "a damaged entry is fetched again");
        assert!(sink.compact(&index, None, &["dx11"]).unwrap().is_none(), "nothing left to trim");
        sink.restarted = true;
        assert!(
            sink.compact(&index, None, &["dx11"]).unwrap().is_some(),
            "an index that started over checks everything"
        );
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temp file is left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_direct3d_12_game_keeps_only_pipelines_with_their_shaders_and_not_within_the_slack() {
        let dir = temp("trim-orphans");
        let (a, orphan) = (container(43), container(44));
        let item = compute(key_of(&a), key_of(&a));
        let raw = pack::encode(&item);
        let shared = shared_pack(&dir, &[&a, &orphan], &raw);
        let index = [
            listed(1, key_of(&a), 1, 1, 0, 1, a.len() as u32),
            listed(2, key_of(&orphan), 1, 1, 1, 1, orphan.len() as u32),
            listed_item(3, key_of(&raw), 1, raw.len() as u32),
        ];

        let mut sink = scanned(&dir);
        assert!(sink.compact(&index, None, &["dx12"]).unwrap().is_none(), "a small orphan is within the slack");
        assert_eq!(std::fs::read(dir.join(SHARED_FILE)).unwrap(), shared);
        sink.restarted = true;
        let trimmed = sink.compact(&index, None, &["dx12"]).unwrap().unwrap();
        assert_eq!((trimmed.unlisted, trimmed.older, trimmed.damaged), (0, 1, 0));
        let after = std::fs::read(dir.join(SHARED_FILE)).unwrap();
        assert_eq!(pack::parse(&after).unwrap(), vec![Record::Blob { key: key_of(&a), bytes: &a }, item]);
        assert!(!needs_compaction(false, 0, COMPACT_SLACK - 1));
        assert!(
            needs_compaction(false, 0, COMPACT_SLACK) && needs_compaction(false, 1, 0) && needs_compaction(true, 0, 0)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn over_budget_the_own_versions_pipelines_and_their_shaders_beat_older_ones() {
        let dir = temp("trim-rank");
        let mut sink = scanned(&dir);
        let half = (SHARED_BUDGET / 2) as u32;
        let (own, old, shader_a, shader_b, orphan, recorded) =
            ([1u8; 20], [2u8; 20], [3u8; 20], [4u8; 20], [5u8; 20], [6u8; 20]);
        let index = [
            listed_item(1, old, 1, 1000),
            listed(2, shader_a, 1, 1, 200, 1, half),
            listed_item(3, own, 2, 1000),
            listed(4, shader_b, 1, 1, 400, 1, half),
            listed(5, orphan, 2, 1, 500, 1, 10),
        ];
        let held = |item, cost, refs: Vec<Key>| Held { item, cost, refs };
        sink.held = HashMap::from([
            (old, held(true, 1000, vec![shader_a, recorded])),
            (own, held(true, 1000, vec![shader_b, recorded])),
            (shader_a, held(false, half as u64 + PACK_OVERHEAD, Vec::new())),
            (shader_b, held(false, half as u64 + PACK_OVERHEAD, Vec::new())),
            (orphan, held(false, 10 + PACK_OVERHEAD, Vec::new())),
        ]);
        sink.recorded.insert(recorded);

        let dx12 = sink.ideal(&index, Some(2), &["dx12"]);
        assert_eq!(
            dx12,
            HashSet::from([own, shader_b, old]),
            "the own version's pipeline with the older shader it names"
        );
        assert!(
            !dx12.contains(&shader_a),
            "the older pipeline keeps its place in the share, but its shader doesn't fit"
        );
        let dx11 = sink.ideal(&index, Some(2), &["dx11"]);
        assert_eq!(dx11, HashSet::from([orphan, shader_a]), "shaders alone, own version first, then by age and order");
        assert!(sink.ideal(&index, Some(2), &["vulkan"]).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn hold(sink: &mut Sink, index: &[Listed], keys: &[Key], refs: &HashMap<Key, Vec<Key>>) {
        for e in index.iter().filter(|e| keys.contains(&e.key)) {
            let item = e.kind == KIND_ITEM;
            sink.held.insert(e.key, Held { item, cost: e.cost(), refs: refs.get(&e.key).cloned().unwrap_or_default() });
        }
        sink.good = pack::HEADER_LEN as u64 + sink.held.values().map(|h| h.cost).sum::<u64>();
        sink.known = known_of(&sink.held, &sink.recorded, &sink.library);
    }

    fn fetch(sink: &mut Sink, round: Round, index: &[Listed], refs: &HashMap<Key, Vec<Key>>) -> Vec<Key> {
        let keys: Vec<Key> = sink.round(round, index, None).iter().map(|e| e.key).collect();
        hold(sink, index, &keys, refs);
        keys
    }

    #[test]
    fn a_trim_keeps_what_the_download_brought_so_nothing_is_fetched_twice() {
        let dir = temp("trim-agree-dx11");
        let mut sink = scanned(&dir);
        let unit = SHARED_BUDGET / 8;
        let index: Vec<Listed> =
            (1..=10).map(|n| listed(n, [n as u8; 20], 1, 1, n * 10, 1, (unit - PACK_OVERHEAD) as u32)).collect();
        sink.recorded.extend([[1u8; 20], [2u8; 20]]);
        let none = HashMap::new();
        hold(&mut sink, &index, &[], &none);
        let first = fetch(&mut sink, Round::Blobs, &index, &none);
        assert_eq!(first, (3..=9).map(|n| [n as u8; 20]).collect::<Vec<_>>(), "what this PC recorded costs no room");
        let ideal = sink.ideal(&index, None, &["dx11"]);
        assert!(sink.held.keys().all(|key| ideal.contains(key)), "the trim keeps everything the download brought");
        assert!(sink.compact(&index, None, &["dx11"]).unwrap().is_none());
        assert!(sink.round(Round::Blobs, &index, None).is_empty(), "and the next download brings nothing back");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_trim_gives_a_direct3d_12_game_the_same_room_its_download_has() {
        let dir = temp("trim-agree-dx12");
        let mut sink = scanned(&dir);
        let unit = SHARED_BUDGET / 8;
        let (mine, first, second) = ([1u8; 20], [2u8; 20], [3u8; 20]);
        let shaders: Vec<Key> = (11..=15).map(|n| [n as u8; 20]).collect();
        let items_raw = 60_000u64 + 1000 + 1000;
        let last = SHARED_BUDGET - pack::HEADER_LEN as u64 - (items_raw - 60_000) - 3 * unit;
        let mut index =
            vec![listed_item(1, mine, 1, 60_000), listed_item(2, first, 1, 1000), listed_item(3, second, 1, 1000)];
        for (n, key) in shaders.iter().enumerate().take(3) {
            index.push(listed(11 + n as u32, *key, 1, 1, 1000 + n as u32 * 10, 1, (unit - PACK_OVERHEAD) as u32));
        }
        index.push(listed(14, shaders[3], 1, 1, 2000, 1, (last - PACK_OVERHEAD) as u32));
        index.push(listed(15, shaders[4], 1, 1, 2010, 1, 10));
        sink.recorded.extend([mine, shaders[4]]);
        let refs =
            HashMap::from([(first, shaders[..3].to_vec()), (second, vec![shaders[3]]), (mine, vec![shaders[4]])]);
        hold(&mut sink, &index, &[], &refs);

        assert_eq!(fetch(&mut sink, Round::Items, &index, &refs), vec![first, second]);
        assert_eq!(fetch(&mut sink, Round::Refs, &index, &refs), shaders[..4].to_vec(), "the last shader fits exactly");
        let ideal = sink.ideal(&index, None, &["dx12"]);
        assert!(
            sink.held.keys().all(|key| ideal.contains(key)),
            "a recorded pipeline takes no room from the trim either"
        );
        assert!(sink.compact(&index, None, &["dx12"]).unwrap().is_none());
        assert!(sink.round(Round::Items, &index, None).is_empty() && sink.round(Round::Refs, &index, None).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_game_that_can_switch_api_keeps_the_other_apis_entries_while_they_fit() {
        let dir = temp("trim-apis");
        let mut sink = scanned(&dir);
        let unit = SHARED_BUDGET / 8;
        let (item, shader) = ([1u8; 20], [2u8; 20]);
        let mut index = vec![listed_item(1, item, 2, 1000), listed(2, shader, 2, 1, 100, 1, 500)];
        index.extend((3..=7).map(|n| listed(n, [n as u8; 20], 1, 1, n * 100, 1, (unit - PACK_OVERHEAD) as u32)));
        let blobs: Vec<Key> = (3..=7).map(|n| [n as u8; 20]).collect();
        let held: Vec<Key> = [item, shader].into_iter().chain(blobs.iter().copied()).collect();
        hold(&mut sink, &index, &held, &HashMap::from([(item, vec![shader])]));
        let everything: HashSet<Key> = held.iter().copied().collect();

        assert_eq!(sink.ideal(&index, Some(2), &["dx12", "dx11"]), everything, "Direct3D 11 shaders stay beside");
        assert_eq!(sink.ideal(&index, Some(2), &["dx11", "dx12"]), everything, "and the pipeline stays in Direct3D 11");
        let modded: HashSet<Key> = blobs.iter().copied().chain([shader]).collect();
        assert_eq!(
            sink.ideal(&index, Some(2), &["vulkan", "dx11"]),
            modded,
            "a Vulkan game keeps its Direct3D 11 side"
        );
        sink.restarted = true;
        assert!(
            sink.compact(&index, Some("2"), &["vulkan"]).unwrap().is_none(),
            "a game with no DirectX side is left alone"
        );

        let named: Vec<Listed> =
            (8..=11).map(|n| listed(n, [n as u8; 20], 2, 1, n * 100, 1, (unit - PACK_OVERHEAD) as u32)).collect();
        let more = [index.clone(), named].concat();
        let wide = [8u8, 9, 10, 11].map(|n| [n; 20]);
        hold(&mut sink, &more, &wide, &HashMap::new());
        sink.held.get_mut(&item).unwrap().refs.extend(wide);
        let kept = sink.ideal(&more, Some(2), &["dx12", "dx11"]);
        assert!(wide.iter().all(|key| kept.contains(key)), "the current side comes first");
        assert!(blobs[..3].iter().all(|key| kept.contains(key)), "the other side keeps what still fits");
        assert!(!kept.contains(&blobs[3]) && !kept.contains(&blobs[4]), "and gives way once the room runs out");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_index_that_cannot_be_read_or_came_back_short_trims_nothing() {
        let dir = temp("trim-short");
        assert!(load_index(&dir).unwrap().unwrap().is_empty(), "no copy yet");
        std::fs::create_dir(dir.join(INDEX_FILE)).unwrap();
        assert!(load_index(&dir).is_err(), "a copy that can't be read isn't an empty index");
        std::fs::remove_dir(dir.join(INDEX_FILE)).unwrap();

        let a = container(46);
        shared_pack(&dir, &[&a], &[]);
        let mut sink = scanned(&dir);
        sink.saved.entries = 5;
        assert!(sink.compact(&[], None, &["dx11"]).unwrap().is_none(), "fewer entries than last time, with no restart");
        sink.restarted = true;
        assert!(sink.compact(&[], None, &["dx11"]).unwrap().is_some(), "a server that started over may list fewer");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rewrite_that_cannot_take_the_old_files_place_leaves_no_temp_behind() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp("trim-locked");
        let a = container(45);
        let shared = shared_pack(&dir, &[&a], &[]);
        let held_open = OpenOptions::new().read(true).share_mode(1).open(dir.join(SHARED_FILE)).unwrap();
        assert!(rewrite(&dir.join(SHARED_FILE), &HashSet::from([key_of(&a)])).is_err());
        drop(held_open);
        let names: Vec<String> =
            std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect();
        assert_eq!(names, vec![SHARED_FILE.to_string()]);
        assert_eq!(std::fs::read(dir.join(SHARED_FILE)).unwrap(), shared);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn downloading_stops_once_sharing_or_the_game_is_turned_off() {
        assert!(keep_fetching(true, true) && !keep_fetching(false, true) && !keep_fetching(true, false));
    }

    #[test]
    fn neighbouring_entries_are_read_in_one_request() {
        let chosen = vec![
            listed(3, [3; 20], 0, 1, 1000, 100, 0),
            listed(1, [1; 20], 0, 1, 0, 100, 0),
            listed(2, [2; 20], 0, 1, 1100 + MERGE_GAP as u32, 100, 0),
            listed(4, [4; 20], 0, 2, 0, 100, 0),
            listed(5, [5; 20], 0, 1, 7_000_000, 100, 0),
        ];
        let found = runs(chosen);
        let spans: Vec<(u32, u64, u64, usize)> =
            found.iter().map(|r| (r.segment, r.from, r.to, r.keys.len())).collect();
        assert_eq!(
            spans,
            vec![(1, 0, 1200 + MERGE_GAP, 3), (1, 7_000_000, 7_000_100, 1), (2, 0, 100, 1)],
            "gaps up to the limit merge; far records and other segments don't"
        );
        assert_eq!(range_header(&found[2]), "bytes=0-99");
        let huge =
            vec![listed(1, [1; 20], 0, 1, 0, MAX_RUN as u32, 0), listed(2, [2; 20], 0, 1, MAX_RUN as u32, 10, 0)];
        assert_eq!(runs(huge).len(), 2, "a read never grows past the run limit");
    }

    #[test]
    fn a_ranged_answer_says_where_its_body_starts() {
        assert_eq!(body_starts_at(206, Some("bytes 30-79/80")), Some(30));
        assert_eq!(body_starts_at(200, None), Some(0));
        assert_eq!(body_starts_at(206, None), None);
        assert_eq!(body_starts_at(416, Some("bytes */80")), None);
    }

    #[test]
    fn the_index_copy_grows_with_each_page_and_starts_over_when_the_server_did() {
        let dir = temp("index");
        let mut sink = scanned(&dir);
        let first = [listed(1, [1; 20], 1, 1, 0, 40, 5), listed(2, [2; 20], 1, 1, 40, 40, 5)];
        let page = parse_page(&page_bytes(2, &[(1, "1.0")], &first)).unwrap();
        assert_eq!(sink.take_page(&page).unwrap(), Paged::More(2));
        assert_eq!((sink.saved.cursor, sink.saved.revision), (2, 2));
        let more = [listed(3, [3; 20], 1, 1, 80, 40, 5)];
        assert_eq!(sink.take_page(&parse_page(&page_bytes(3, &[(1, "1.0")], &more)).unwrap()).unwrap(), Paged::More(3));
        assert_eq!(load_index(&dir).unwrap().unwrap().iter().map(|e| e.n).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(sink.saved.version_of(Some("1.0")), Some(1));
        assert_eq!(sink.saved.version_of(Some("2.0")), None);
        sink.save();
        drop(sink);
        assert_eq!(scanned(&dir).saved.cursor, 3, "the cursor follows the copy on disk");

        let mut sink = scanned(&dir);
        let fewer = parse_page(&page_bytes(1, &[], &[])).unwrap();
        assert_eq!(sink.take_page(&fewer).unwrap(), Paged::Restarted, "the server has fewer entries now");
        assert_eq!(sink.saved.cursor, 0);
        assert!(load_index(&dir).unwrap().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_read_keeps_only_the_chosen_entries_this_pc_lacks() {
        let dir = temp("take");
        let (a, b, c, d) = (container(4), container(5), container(6), container(7));
        let mut library = pack::header();
        library.extend(pack::encode(&Record::Blob { key: key_of(&d), bytes: &d }));
        std::fs::write(dir.join(LIBRARY_FILE), &library).unwrap();
        let item =
            Record::Compute12(ComputePso { root_signature: key_of(&a), shader: key_of(&b), node_mask: 0, flags: 0 });
        let raw = pack::encode(&item);
        let bytes = [
            encode_entry(KIND_BLOB, &a, &[]),
            encode_entry(KIND_BLOB, &c, &[]),
            encode_entry(KIND_BLOB, &b, &[]),
            encode_entry(KIND_ITEM, &raw, &item.keys()),
            encode_entry(KIND_BLOB, &d, &[]),
        ]
        .concat();
        let wanted = HashSet::from([key_of(&a), key_of(&b), key_of(&raw), key_of(&d)]);

        let mut sink = scanned(&dir);
        sink.take(&wanted, &bytes).unwrap();
        assert_eq!(
            sink.arrival(),
            Arrived { entries: 3, blobs: 2, items: 1, layouts: 0 },
            "not the unchosen blob, nor what the files hold"
        );
        let shared = std::fs::read(dir.join(SHARED_FILE)).unwrap();
        assert_eq!(
            pack::parse(&shared).unwrap(),
            vec![Record::Blob { key: key_of(&a), bytes: &a }, Record::Blob { key: key_of(&b), bytes: &b }, item]
        );
        sink.take(&wanted, &bytes).unwrap();
        assert_eq!(std::fs::read(dir.join(SHARED_FILE)).unwrap().len(), shared.len(), "nothing is added twice");

        let bad = wire(KIND_BLOB, &[8; 20], c.len(), &[], &gzip(&c));
        sink.take(&HashSet::from([[8; 20]]), &bad).unwrap();
        assert_eq!(
            std::fs::read(dir.join(SHARED_FILE)).unwrap().len(),
            shared.len(),
            "a record that doesn't match its key"
        );

        let index = [
            listed(1, key_of(&a), 0, 1, 0, 1, 1),
            listed(2, key_of(&c), 0, 1, 1, 1, 1),
            listed(3, key_of(&d), 0, 1, 2, 1, 1),
        ];
        sink.settle(&index, 9, true, None);
        assert_eq!((sink.saved.entries, sink.saved.have, sink.saved.mine, sink.saved.synced_at_ms), (3, 2, 0, Some(9)));
        sink.recorded.insert(key_of(&c));
        sink.settle(&index, 10, true, None);
        assert_eq!(sink.saved.mine, 1, "entries this PC recorded count as its own");
        sink.settle(&index, 11, false, None);
        assert_eq!(
            (sink.saved.checked_at_ms, sink.saved.synced_at_ms),
            (Some(11), Some(10)),
            "a stopped pass isn't synced"
        );
        let stamp = sink.stamp((true, true), Some("1.0".into()), "dx12".into());
        sink.settle(&index, 12, false, Some(stamp.clone()));
        assert!(sink.saved.idle.is_none(), "a pass that didn't succeed leaves no stamp to skip by");
        sink.settle(&index, 13, true, Some(stamp.clone()));
        assert_eq!(load_saved(&dir).idle, Some(stamp), "a quiet pass that succeeded is remembered");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_arrives_is_added_where_a_zero_filled_tail_starts() {
        let dir = temp("zeros");
        let (a, b) = (container(13), container(14));
        let mut shared = pack::header();
        shared.extend(pack::encode(&Record::Blob { key: key_of(&a), bytes: &a }));
        let whole = shared.len();
        shared.extend([0u8; 512]);
        std::fs::write(dir.join(SHARED_FILE), &shared).unwrap();

        let mut sink = scanned(&dir);
        assert_eq!(sink.good as usize, whole);
        sink.take(&HashSet::from([key_of(&b)]), &encode_entry(KIND_BLOB, &b, &[])).unwrap();
        let after = std::fs::read(dir.join(SHARED_FILE)).unwrap();
        assert_eq!(
            pack::parse(&after).unwrap(),
            vec![Record::Blob { key: key_of(&a), bytes: &a }, Record::Blob { key: key_of(&b), bytes: &b }],
            "the zeros are cut off"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn old_partial_segment_copies_are_cleared_and_an_old_shared_json_still_reads() {
        let dir = temp("parts");
        std::fs::write(dir.join("shared-000001.part"), b"old").unwrap();
        std::fs::write(dir.join(OLD_SENT_FILE), [1u8; 20]).unwrap();
        std::fs::write(
            dir.join(SAVED_FILE),
            br#"{"etag":"W/\"r9\"","revision":9,"received":{"1":3},"entries":9,"have":9}"#,
        )
        .unwrap();
        let sink = scanned(&dir);
        assert!(
            dir.join("shared-000001.part").exists(),
            "a sharing pass doesn't look for old files; startup does, once"
        );
        assert_eq!((sink.saved.revision, sink.saved.cursor, sink.saved.entries), (9, 0, 9));
        clear_old_parts(&dir);
        assert!(!dir.join("shared-000001.part").exists());
        assert!(!dir.join(OLD_SENT_FILE).exists(), "the server's index decides what is sent, not a local list");
        assert!(dir.join(SAVED_FILE).exists());
        assert_eq!(load_saved(&dir).revision, 9);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_index_copy_is_dropped_and_read_again_from_the_start() {
        let dir = temp("index-checks");
        let good = |n| listed(n, [n as u8; 20], 1, 1, n * 100, 100, 50);
        let write = |entries: &[Listed]| {
            std::fs::write(dir.join(INDEX_FILE), entries.iter().flat_map(entry_bytes).collect::<Vec<_>>()).unwrap()
        };
        write(&[good(1), good(2), good(5)]);
        assert_eq!(load_index(&dir).unwrap().unwrap().len(), 3);

        let damaged = [
            vec![good(1), good(3), good(2)],
            vec![good(1), good(1)],
            vec![good(1), Listed { kind: b'X', ..good(2) }],
            vec![Listed { bytes: HEAD as u32 - 1, ..good(1) }],
            vec![Listed { bytes: MAX_BODY_BYTES as u32 + 1, ..good(1) }],
            vec![Listed { raw: 0, ..good(1) }],
            vec![Listed { kind: KIND_ITEM, raw: MAX_ITEM_BYTES as u32 + 1, ..good(1) }],
            vec![Listed { segment: 0, ..good(1) }],
        ];
        for entries in damaged {
            write(&entries);
            assert!(load_index(&dir).unwrap().is_none(), "{entries:?}");
            let mut sink = scanned(&dir);
            assert_eq!(sink.saved.cursor, entries.last().unwrap().n);
            assert!(sink.read_index().unwrap().is_none());
            assert_eq!(sink.saved.cursor, 0, "the next page starts from the beginning");
            assert!(!dir.join(INDEX_FILE).exists());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pages_are_taken_while_they_move_past_the_copy_however_small_they_are() {
        let page = |entries: &[Listed]| parse_page(&page_bytes(9, &[], entries)).unwrap();
        let one = |n| listed(n, [n as u8; 20], 1, 1, 0, 40, 5);
        assert_eq!(paging(&page(&[]), 4), Paged::Done);
        assert_eq!(paging(&page(&[one(5)]), 4), Paged::More(5), "a page far smaller than the server's usual size");
        assert_eq!(paging(&page(&[one(5), one(9)]), 4), Paged::More(9));
        assert_eq!(paging(&page(&[one(4)]), 4), Paged::Stuck, "a page that doesn't move past the cursor");
        assert_eq!(paging(&page(&[one(5), one(5)]), 4), Paged::Stuck);
        assert_eq!(paging(&page(&[one(7), one(6)]), 4), Paged::Stuck);

        let dir = temp("index-stuck");
        let mut sink = scanned(&dir);
        assert_eq!(sink.take_page(&page(&[one(1), one(2)])).unwrap(), Paged::More(2));
        assert_eq!(sink.take_page(&page(&[one(2)])).unwrap(), Paged::Stuck);
        assert_eq!(load_index(&dir).unwrap().unwrap().len(), 2, "a page that doesn't move adds nothing");
        assert_eq!(sink.saved.cursor, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_segment_read_keeps_its_whole_records_and_tells_a_cut_stream_from_a_broken_one() {
        let (a, b) = (encode_entry(KIND_BLOB, &container(50), &[]), encode_entry(KIND_BLOB, &container(51), &[]));
        let span = [a.clone(), b.clone()].concat();
        let mut whole = Framer::new(3, span.len() as u64);
        for chunk in [b"xyz".as_slice(), &span[..10], &span[10..], b"after the span"] {
            whole.add(chunk);
        }
        assert!(whole.full());
        assert_eq!(whole.take(), span);
        assert_eq!(whole.finish(), Framed::Whole);

        let mut cut = Framer::new(0, span.len() as u64);
        cut.add(&span[..a.len() + 5]);
        assert!(!cut.full());
        assert_eq!(cut.take(), a);
        assert_eq!(cut.finish(), Framed::Cut(a.len() + 5), "a stream that ended early is the connection, not the data");

        let mut claims_more = b.clone();
        claims_more[25..29].copy_from_slice(&(b.len() as u32 * 4).to_le_bytes());
        let bad = [a.clone(), claims_more].concat();
        let mut broken = Framer::new(0, bad.len() as u64);
        broken.add(&bad);
        assert!(broken.full());
        assert_eq!(broken.take(), a, "the whole records before it are kept");
        assert_eq!(broken.finish(), Framed::Broken);
    }

    #[test]
    fn a_failed_read_lets_the_next_one_go_and_a_lost_connection_ends_the_download() {
        let mut first = None;
        assert_eq!(carry_on("bd2", Err(Failure::Error("broken".into())), &mut first), Ok(()));
        assert_eq!(carry_on("bd2", Ok(()), &mut first), Ok(()));
        assert_eq!(carry_on("bd2", Err(Failure::Error("later".into())), &mut first), Ok(()));
        assert_eq!(first, Some(Failure::Error("broken".into())), "the first error is the one reported");
        assert!(carry_on("bd2", Err(Failure::Offline("cut".into())), &mut first).is_err());
        assert!(carry_on("bd2", Err(Failure::Throttled(std::time::Duration::from_secs(9))), &mut first).is_err());

        let run = Run { segment: 4, from: 10, to: 90, keys: HashSet::new() };
        assert!(!broken("broken-test", &run));
        BROKEN.lock().insert(("broken-test".to_string(), 4, 10, 90));
        assert!(broken("broken-test", &run) && !broken("other-game", &run));
        BROKEN.lock().retain(|place| place.0 != "broken-test");
    }

    #[test]
    fn entries_count_as_here_only_once_their_bytes_are_saved() {
        let dir = temp("take-fails");
        let a = container(52);
        std::fs::create_dir(dir.join(SHARED_FILE)).unwrap();
        let mut sink = scanned(&dir);
        assert!(sink.take(&HashSet::from([key_of(&a)]), &encode_entry(KIND_BLOB, &a, &[])).is_err());
        assert!(!sink.known.contains(&key_of(&a)), "it is fetched again next time");
        assert!(!sink.held.contains_key(&key_of(&a)));
        assert_eq!(sink.arrival(), Arrived::default(), "nothing starts a compile");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rebuilt_index_starts_the_copy_over_and_a_plain_new_page_does_not() {
        let dir = temp("index-epoch");
        let page =
            |revision, epoch, entries: &[Listed]| parse_page(&page_in(2, revision, epoch, &[], entries)).unwrap();
        let one = |n: u32| listed(n, [n as u8; 20], 1, 1, n * 40, 40, 5);
        let mut sink = scanned(&dir);
        assert_eq!(sink.take_page(&page(2, 0, &[one(1), one(2)])).unwrap(), Paged::More(2));
        assert_eq!(sink.flags, FLAG_FILE_REFS | FLAG_STATE_OBJECTS, "the server's abilities are kept for the pass");
        assert_eq!(sink.take_page(&page(3, 0, &[one(3)])).unwrap(), Paged::More(3), "the same epoch, a new page");
        assert!(!sink.restarted);
        assert_eq!(sink.take_page(&page(9, 41, &[one(4)])).unwrap(), Paged::Restarted, "the server rebuilt the game");
        assert_eq!((sink.saved.cursor, sink.saved.epoch, sink.restarted), (0, 41, true));
        assert!(!dir.join(INDEX_FILE).exists(), "even with more entries than the copy had");
        assert_eq!(sink.take_page(&page(9, 41, &[one(1)])).unwrap(), Paged::More(1), "read again from the start");
        sink.save();
        drop(sink);
        assert_eq!(load_saved(&dir).epoch, 41);

        let mut sink = scanned(&dir);
        let older = parse_page(&page_bytes(9, &[], &[])).unwrap();
        assert_eq!(sink.take_page(&older).unwrap(), Paged::Restarted, "a format 1 page is the first epoch");
        assert_eq!(sink.flags, 0, "and says the server takes nothing new");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pipeline_for_another_version_brings_nothing_never_arrives_and_is_counted_apart_until_the_files_change() {
        let dir = temp("foreign");
        let (root, own) = (container(60), container(61));
        let (kr, ko) = (key_of(&root), key_of(&own));
        let (mine, theirs) = (compute(kr, ko), compute(kr, [77; 20]));
        let (raw_mine, raw_theirs) = (pack::encode(&mine), pack::encode(&theirs));
        let index = [
            listed(1, kr, 1, 1, 0, HEAD as u32, root.len() as u32),
            listed_item(2, key_of(&raw_mine), 1, raw_mine.len() as u32),
            listed_item(3, key_of(&raw_theirs), 1, raw_theirs.len() as u32),
        ];
        let wanted: HashSet<Key> = index.iter().map(|e| e.key).collect();
        let items =
            [encode_entry(KIND_ITEM, &raw_mine, &mine.keys()), encode_entry(KIND_ITEM, &raw_theirs, &theirs.keys())];
        let mut sink = scanned(&dir);
        sink.take(&wanted, &items.concat()).unwrap();
        assert!(sink.round(Round::Refs, &index, None).is_empty(), "not even the root signature both of them list");
        assert_eq!(sink.arrival().items, 0);
        sink.settle(&index, 1, true, None);
        assert_eq!(game_json(&dir)["foreign"], 2);

        let mut library = pack::header();
        library.extend(pack::encode(&Record::Blob { key: ko, bytes: &own }));
        std::fs::write(dir.join(LIBRARY_FILE), &library).unwrap();
        let mut sink = scanned(&dir);
        let lacking = sink.round(Round::Refs, &index, None);
        assert_eq!(lacking.iter().map(|e| e.key).collect::<Vec<_>>(), vec![kr], "its shader is in this PC's files now");
        sink.take(&wanted, &encode_entry(KIND_BLOB, &root, &[])).unwrap();
        assert_eq!(sink.arrival().items, 1, "and it arrives once its root signature is here");
        sink.settle(&index, 2, true, None);
        assert_eq!(game_json(&dir)["foreign"], 1, "the other version's pipeline is still counted apart");
        assert!(sink.round(Round::Items, &index, None).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cut_or_changed_record_is_never_taken_and_never_panics() {
        let dir = temp("take-sweep");
        let shader = container(70);
        let item = compute(key_of(&shader), key_of(&shader));
        let raw = pack::encode(&item);
        let records = [encode_entry(KIND_BLOB, &shader, &[]), encode_entry(KIND_ITEM, &raw, &item.keys())];
        let originals: Vec<Entry> = records.iter().map(|r| decode_entry(r).unwrap()).collect();
        let wanted = HashSet::from([key_of(&shader), key_of(&raw)]);
        let mut sink = scanned(&dir);
        for (record, original) in records.iter().zip(&originals) {
            for cut in 0..record.len() {
                assert!(decode_entry(&record[..cut]).is_err(), "cut at {cut}");
                sink.take(&wanted, &record[..cut]).unwrap();
            }
            for at in 0..record.len() {
                for flip in [0x01u8, 0x80] {
                    let mut changed = record.clone();
                    changed[at] ^= flip;
                    if let Ok(entry) = decode_entry(&changed) {
                        assert_eq!(&entry, original, "a byte at {at} that leaves the entry as it was");
                    }
                    sink.take(&wanted, &changed).unwrap();
                }
            }
        }
        let shared = std::fs::read(dir.join(SHARED_FILE)).unwrap_or_else(|_| pack::header());
        let originals = [Record::Blob { key: key_of(&shader), bytes: &shader }, item];
        assert!(pack::parse(&shared).unwrap().iter().all(|kept| originals.contains(kept)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_trim_keeps_a_ray_tracing_state_object_like_any_pipeline() {
        use peebify_helpers::shaders::d3d12::{state, StateObject, Subobject};
        let dir = temp("trim-state");
        let library = container(80);
        let object = Record::State12(Box::new(StateObject {
            kind: state::RAYTRACING_PIPELINE,
            grows: None,
            subobjects: vec![Subobject::Library { dxil: key_of(&library), exports: Vec::new() }],
        }));
        let raw = pack::encode(&object);
        shared_pack(&dir, &[&library], &raw);
        let keep = HashSet::from([key_of(&library), key_of(&raw)]);
        let (held, _) = rewrite(&dir.join(SHARED_FILE), &keep).unwrap();
        assert_eq!(held.get(&key_of(&raw)).map(|h| h.refs.clone()), Some(vec![key_of(&library)]));
        let after = std::fs::read(dir.join(SHARED_FILE)).unwrap();
        assert_eq!(pack::parse(&after).unwrap(), vec![Record::Blob { key: key_of(&library), bytes: &library }, object]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pipeline_for_another_version_stays_while_there_is_room_and_once_trimmed_isnt_fetched_again() {
        let dir = temp("foreign-trim");
        let theirs = compute([60; 20], [77; 20]);
        let raw = pack::encode(&theirs);
        let (mine, big, foreign) = ([1u8; 20], [2u8; 20], key_of(&raw));
        let left = SHARED_BUDGET - pack::HEADER_LEN as u64;
        let index = [
            listed_item(1, mine, 1, 1000),
            listed(2, big, 1, 1, 0, 1, (left - 1000 - PACK_OVERHEAD) as u32),
            listed_item(3, foreign, 1, raw.len() as u32),
        ];
        let mut sink = scanned(&dir);
        sink.take(&HashSet::from([foreign]), &encode_entry(KIND_ITEM, &raw, &theirs.keys())).unwrap();
        sink.restarted = true;
        assert!(sink.compact(&index[2..], None, &["dx12"]).unwrap().is_some());
        assert!(sink.held.contains_key(&foreign), "it stays while there is room");
        assert!(sink.round(Round::Items, &index, None).iter().all(|e| e.key != foreign));

        sink.held.insert(mine, Held { item: true, cost: 1000, refs: vec![big] });
        sink.restarted = true;
        assert!(sink.compact(&index, None, &["dx12"]).unwrap().is_some());
        assert!(!sink.held.contains_key(&foreign), "it goes first once the room is needed");
        assert!(sink.round(Round::Items, &index, None).iter().all(|e| e.key != foreign), "and isn't fetched again");
        assert!(
            scanned(&dir).round(Round::Items, &index, None).iter().all(|e| e.key != foreign),
            "nor by the next pass"
        );

        let mut library = pack::header();
        library.extend(pack::encode(&Record::Blob { key: [77; 20], bytes: &container(62) }));
        std::fs::write(dir.join(LIBRARY_FILE), &library).unwrap();
        let picked = scanned(&dir).round(Round::Items, &index, None);
        assert!(picked.iter().any(|e| e.key == foreign), "until the game's files change");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_full_database_holds_uploads_for_a_day() {
        let mut saved = Saved::default();
        assert!(!saved.uploads_held(0));
        saved.hold_uploads(1_000);
        assert!(saved.uploads_held(1_000 + FULL_HOLD_MS - 1));
        assert!(!saved.uploads_held(1_000 + FULL_HOLD_MS));
    }

    #[test]
    fn a_game_is_skipped_only_when_nothing_is_new_and_everything_is_as_the_last_quiet_pass_left_it() {
        let dir = temp("idle");
        let at = |flags, takes, version: &str, api: &str, now| {
            IdleStamp::of(&dir, flags, takes, Some(version.into()), api.into(), now)
        };
        let stamp = |flags, version: &str, api: &str| at(flags, 0, version, api, 0);
        let last = stamp((true, true), "1.0", "dx12");
        assert!(idle(false, &stamp((true, true), "1.0", "dx12"), Some(&last)));
        assert!(!idle(true, &last, Some(&last)), "a page with new entries");
        assert!(!idle(false, &last, None), "the last pass failed, stopped or had work");
        assert!(!idle(false, &stamp((true, true), "1.1", "dx12"), Some(&last)), "the game updated");
        assert!(!idle(false, &stamp((true, true), "1.0", "dx11"), Some(&last)), "the game runs on another API now");
        assert!(!idle(false, &stamp((false, true), "1.0", "dx12"), Some(&last)), "a sharing switch changed");
        let takes = FLAG_FILE_REFS | FLAG_STATE_OBJECTS;
        assert!(!idle(false, &at((true, true), takes, "1.0", "dx12", 0), Some(&last)), "peebify.net takes more now");
        let refused = [[5u8; 20].as_slice(), &1_000i64.to_le_bytes()].concat();
        std::fs::write(dir.join(REFUSED_FILE), refused).unwrap();
        let held_back = at((true, true), 0, "1.0", "dx12", 2_000);
        assert!(!idle(false, &held_back, Some(&last)), "something was refused since");
        assert!(idle(false, &at((true, true), 0, "1.0", "dx12", 1_000 + REFUSED_FOR_MS - 1), Some(&held_back)));
        let expired = at((true, true), 0, "1.0", "dx12", 1_000 + REFUSED_FOR_MS);
        assert!(!idle(false, &expired, Some(&held_back)), "a refusal ran out, so what it held back may go again");
        std::fs::remove_file(dir.join(REFUSED_FILE)).unwrap();
        std::fs::write(dir.join(RECORDING_FILE), pack::header()).unwrap();
        assert!(!idle(false, &stamp((true, true), "1.0", "dx12"), Some(&last)), "a recording grew");
        let recorded = stamp((true, true), "1.0", "dx12");
        std::fs::write(dir.join(INDEX_FILE), [0u8; INDEX_ENTRY]).unwrap();
        assert!(!idle(false, &stamp((true, true), "1.0", "dx12"), Some(&recorded)), "the index copy changed");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod upload_tests {
    use peebify_helpers::shaders::d3d12::{state, StateObject, Subobject};
    use peebify_helpers::shaders::pack::{Record, SESSION_LAYERS};

    use crate::backend::shaders::cloud::tests::{container, key_of, listed, temp};
    use crate::backend::shaders::library::LIBRARY_FILE;

    use super::tests::{compute, scanned};
    use super::{OLD_SENT_FILE, *};

    // ------------ Shared Shader Uploads Tests ------------
    // What goes up and in what order: blobs before the items that use them, clean sessions of the installed version,
    // input layouts, AMD and Intel sessions, and what the server will hold.

    const BEFORE: Takes = Takes { file_refs: false, states: false, layouts: false };
    const NOW: Takes = Takes { file_refs: true, states: true, layouts: true };

    fn keys_of(
        path: &Path,
        index: &[Listed],
        label: &str,
        takes: Takes,
        stored: impl Fn(&Key) -> bool,
        in_library: impl Fn(&Key) -> bool,
    ) -> Vec<Key> {
        unsent(path, index, label, takes, &Refused::default(), stored, in_library).iter().map(Local::key).collect()
    }

    fn sent(body: &[u8]) -> Vec<Key> {
        let mut at = 0;
        std::iter::from_fn(|| {
            let len = record_len(&body[at..]).ok()?;
            at += len;
            Some(decode_entry(&body[at - len..at]).unwrap().key)
        })
        .collect()
    }

    #[test]
    fn only_recordings_nobody_shared_and_shared_pack_lacks_go_up_blobs_first() {
        let dir = temp("upload");
        let (a, b, c, e, f) = (container(8), container(9), container(10), container(11), container(12));
        let (ka, kb, kc, ke, kf) = (key_of(&a), key_of(&b), key_of(&c), key_of(&e), key_of(&f));
        let ready = compute(ka, kc);
        let lacking = compute(ka, [9; 20]);
        let mut recording = pack::header();
        recording.extend(pack::session_record("1.0", 0));
        recording.extend(pack::encode(&ready));
        for (key, bytes) in [(ka, &a), (kb, &b), (ke, &e), (kf, &f)] {
            recording.extend(pack::encode(&Record::Blob { key, bytes }));
        }
        recording.extend(pack::encode(&lacking));
        recording.extend(pack::encode(&Record::Blob { key: ka, bytes: &a }));
        std::fs::write(dir.join(RECORDING_FILE), &recording).unwrap();
        let mut library = pack::header();
        library.extend(pack::encode(&Record::Blob { key: ke, bytes: &e }));
        std::fs::write(dir.join(LIBRARY_FILE), &library).unwrap();
        std::fs::write(dir.join(OLD_SENT_FILE), kb).unwrap();
        let index = [listed(1, kc, 0, 1, 0, 1, 1), listed(2, kf, 0, 1, 1, 1, 1)];

        let sink = scanned(&dir);
        let path = dir.join(RECORDING_FILE);
        let list =
            unsent(&path, &index, "1.0", NOW, &Refused::default(), |key| sink.stored(key), |key| sink.in_library(key));
        let keys: Vec<Key> = list.iter().map(Local::key).collect();
        assert_eq!(
            keys,
            vec![ka, kb, key_of(&pack::encode(&ready))],
            "not what the index lists or the files hold; what was sent before but the server lost goes up again"
        );
        let other = keys_of(&path, &index, "1.1", NOW, |key| sink.stored(key), |key| sink.in_library(key));
        assert!(other.is_empty(), "recorded under another version");

        let (body, next) = build_batch(&path, &list, 0, &mut HashSet::new());
        assert_eq!(next, 3);
        let first = record_len(&body).unwrap();
        assert_eq!(decode_entry(&body[..first]).unwrap().raw, a);
        let second = first + record_len(&body[first..]).unwrap();
        assert_eq!(decode_entry(&body[first..second]).unwrap().raw, b);
        let item = decode_entry(&body[second..]).unwrap();
        assert_eq!((item.kind, item.raw), (KIND_ITEM, pack::encode(&ready)), "an item is read back from where it sits");
        let kinds = vec![(KIND_BLOB, ka), (KIND_BLOB, kb), (KIND_ITEM, key_of(&pack::encode(&ready)))];
        assert_eq!(batch_keys(&body), kinds);
        let refused = Uploaded { refused: true, ..Uploaded::default() };
        assert_eq!(turned_away(&kinds, &refused), vec![ka, kb], "a refused batch: its shaders are out for this pass");
        let named = Uploaded { rejected_keys: vec![ka, kinds[2].1], ..Uploaded::default() };
        assert_eq!(turned_away(&kinds, &named), vec![ka], "only the shaders the answer named");
        let mut failed: HashSet<Key> = turned_away(&kinds, &named).into_iter().collect();
        let (body, _) = build_batch(&path, &list, 0, &mut failed);
        assert!(batch_keys(&body).iter().all(|(_, key)| *key != kinds[2].1), "the item naming it stays");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_ray_tracing_state_object_and_its_library_go_up_only_once_peebify_net_takes_that_kind() {
        let dir = temp("upload-state");
        let (a, b, root) = (container(30), container(31), container(32));
        let (ka, kb, kr) = (key_of(&a), key_of(&b), key_of(&root));
        let object = Record::State12(Box::new(StateObject {
            kind: state::RAYTRACING_PIPELINE,
            grows: None,
            subobjects: vec![Subobject::GlobalRoot(kr), Subobject::Library { dxil: kb, exports: Vec::new() }],
        }));
        let mut recording = pack::header();
        recording.extend(pack::session_record("1.0", 0));
        for (key, bytes) in [(ka, &a), (kb, &b), (kr, &root)] {
            recording.extend(pack::encode(&Record::Blob { key, bytes }));
        }
        recording.extend(pack::encode(&object));
        recording.extend(pack::encode(&compute(ka, ka)));
        let path = dir.join(RECORDING_FILE);
        std::fs::write(&path, &recording).unwrap();
        let (local, held) = read_local(&path, BEFORE);
        let items: Vec<Key> =
            local.iter().filter(|local| matches!(local, Local::Item { .. })).map(Local::key).collect();
        assert_eq!(items, vec![key_of(&pack::encode(&compute(ka, ka)))]);
        assert_eq!(held, HashSet::from([kr, kb]));
        let shared = key_of(&pack::encode(&compute(ka, ka)));
        let before = keys_of(&path, &[], "1.0", BEFORE, |_| false, |_| false);
        assert_eq!(before, vec![ka, shared], "the root signature and DXIL library only the state object names stay");

        let (local, held) = read_local(&path, NOW);
        let Some(Local::Item { refs, roots, .. }) = local.iter().find(|l| l.key() == key_of(&pack::encode(&object)))
        else {
            panic!("the state object is an item once the server takes it");
        };
        assert_eq!((refs.clone(), roots.clone(), held.is_empty()), (vec![kr, kb], vec![kr], true));
        let now = keys_of(&path, &[], "1.0", NOW, |_| false, |_| false);
        assert_eq!(now, vec![ka, kb, kr, key_of(&pack::encode(&object)), shared], "with the blobs it names");
        let (body, _) = build_batch(
            &path,
            &unsent(&path, &[], "1.0", NOW, &Refused::default(), |_| false, |_| false),
            0,
            &mut HashSet::new(),
        );
        assert_eq!(sent(&body), now, "a state object checks out the way the server checks it");

        let shared_too = compute(ka, kb);
        let mut both = std::fs::read(&path).unwrap();
        both.extend(pack::encode(&shared_too));
        std::fs::write(&path, &both).unwrap();
        assert!(
            keys_of(&path, &[], "1.0", BEFORE, |_| false, |_| false).contains(&kb),
            "a blob a shared item also names goes up"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_entry_carries_the_session_mark_before_it() {
        let dir = temp("upload-marks");
        let (a, b, c) = (container(20), container(21), container(22));
        let mut recording = pack::header();
        recording.extend(pack::encode(&Record::Blob { key: key_of(&a), bytes: &a }));
        recording.extend(pack::session_record("1.0", 0));
        recording.extend(pack::encode(&Record::Blob { key: key_of(&b), bytes: &b }));
        recording.extend(pack::encode(&compute(key_of(&b), key_of(&b))));
        recording.extend(pack::session_record("1.1", SESSION_LAYERS));
        recording.extend(pack::encode(&Record::Blob { key: key_of(&c), bytes: &c }));
        std::fs::write(dir.join(RECORDING_FILE), &recording).unwrap();

        let (local, _) = read_local(&dir.join(RECORDING_FILE), NOW);
        let marks: Vec<Option<Session>> = local.iter().map(|l| l.session().cloned()).collect();
        let first = Some(Session { label: "1.0".into(), flags: 0 });
        let second = Some(Session { label: "1.1".into(), flags: SESSION_LAYERS });
        assert_eq!(marks, vec![None, first.clone(), first, second]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn item(n: u8, refs: Vec<Key>, roots: Vec<Key>, session: Option<Arc<Session>>) -> Local {
        Local::Item { kind: KIND_ITEM, key: [n; 20], at: 0, len: 0, refs, roots, session }
    }

    #[test]
    fn only_clean_sessions_of_the_installed_version_go_up_with_the_older_blobs_their_items_name() {
        let mark = |label: &str, flags| Some(Arc::new(Session { label: label.into(), flags }));
        let blob = |n: u8, session| Local::Blob { key: [n; 20], at: 0, len: 1, session };
        let local = vec![
            blob(1, None),
            blob(2, mark("1.0", 0)),
            blob(3, mark("1.0", 0)),
            blob(4, mark("1.0", SESSION_LAYERS)),
            blob(5, mark("1.1", 0)),
            item(10, vec![[2; 20], [5; 20]], Vec::new(), mark("1.1", 0)),
            item(11, vec![[1; 20]], Vec::new(), mark("1.1", 0)),
            item(12, vec![[4; 20]], Vec::new(), mark("1.1", 0)),
            item(13, vec![[2; 20]], Vec::new(), mark("1.0", 0)),
            item(14, vec![[5; 20]], Vec::new(), mark("1.1", SESSION_LAYERS)),
            item(15, vec![[6; 20]], Vec::new(), mark("1.1", 0)),
        ];
        let listed = HashSet::from([[6u8; 20]]);
        let none = HashSet::new();
        let chosen = choose_unsent(local, &none, |_| false, |_| false, &listed, "1.1", true);
        let keys: Vec<u8> = chosen.iter().map(|l| l.key()[0]).collect();
        assert_eq!(
            keys,
            vec![2, 5, 10, 15],
            "an older clean blob only because a current item names it; nothing from before a mark, a flagged \
             session or another version, and an item may name what the index already lists"
        );
    }

    #[test]
    fn an_input_layout_goes_once_its_vertex_shader_is_listed_or_goes_with_it_even_from_an_amd_session() {
        let mark = |label: &str, flags| Some(Arc::new(Session { label: label.into(), flags }));
        let laid = |n: u8, vs: u8, session| Local::Item {
            kind: KIND_LAYOUT,
            key: [n; 20],
            at: 0,
            len: 0,
            refs: vec![[vs; 20]],
            roots: Vec::new(),
            session,
        };
        let local = vec![
            Local::Blob { key: [1; 20], at: 0, len: 10, session: mark("1.1", 0) },
            Local::Blob { key: [2; 20], at: 0, len: 10, session: mark("1.1", SESSION_OTHER_GPU) },
            laid(10, 1, mark("1.1", 0)),
            laid(11, 2, mark("1.1", 0)),
            laid(12, 3, mark("1.1", 0)),
            laid(13, 4, mark("1.1", 0)),
            laid(14, 3, mark("1.1", SESSION_OTHER_GPU)),
            laid(15, 3, mark("1.0", 0)),
            laid(16, 3, mark("1.1", SESSION_LAYERS)),
            laid(17, 3, mark("1.1", SESSION_OTHER_GPU | SESSION_LAYERS)),
            laid(18, 3, mark("1.0", SESSION_OTHER_GPU)),
        ];
        let none = HashSet::new();
        let in_files = |key: &Key| *key == [4; 20];
        let listed = HashSet::from([[3u8; 20]]);
        let chosen = choose_unsent(local, &none, |_| false, in_files, &listed, "1.1", true);
        let keys: Vec<u8> = chosen.iter().map(|l| l.key()[0]).collect();
        assert_eq!(
            keys,
            vec![1, 10, 12, 14],
            "its shader goes first or is listed; an AMD session shares its layouts but not its shaders, a layout never \
             names the game's files, and nothing from a modded session or another version"
        );
    }

    #[test]
    fn an_amd_session_shares_its_input_layouts_but_never_its_pipelines_or_shaders() {
        use crate::backend::shaders::share::tests::layout;
        let dir = temp("upload-amd");
        let (vs, own) = (container(24), container(25));
        let (kv, ko) = (key_of(&vs), key_of(&own));
        let laid = pack::encode(&layout(kv));
        let recording = |flags| {
            let mut recording = pack::header();
            recording.extend(pack::session_record("1.0", flags));
            for (key, bytes) in [(kv, &vs), (ko, &own)] {
                recording.extend(pack::encode(&Record::Blob { key, bytes }));
            }
            recording.extend(pack::encode(&compute(kv, kv)));
            recording.extend(pack::encode(&compute(ko, ko)));
            recording.extend(&laid);
            recording.extend(pack::encode(&layout(ko)));
            recording
        };
        let path = dir.join(RECORDING_FILE);
        let index = [listed(1, kv, 0, 1, 0, 10, vs.len() as u32)];
        std::fs::write(&path, recording(SESSION_OTHER_GPU)).unwrap();
        let list = unsent(&path, &index, "1.0", NOW, &Refused::default(), |_| false, |_| false);
        let keys: Vec<Key> = list.iter().map(Local::key).collect();
        assert_eq!(keys, vec![key_of(&laid)], "the layout of a shader the index lists");
        let (body, _) = build_batch(&path, &list, 0, &mut HashSet::new());
        assert_eq!(batch_keys(&body), vec![(KIND_LAYOUT, key_of(&laid))]);
        let unlisted = keys_of(&path, &[], "1.0", NOW, |_| false, |_| false);
        assert!(unlisted.is_empty(), "its own shaders never go, so neither does a layout that would need them");
        std::fs::write(&path, recording(SESSION_OTHER_GPU | SESSION_LAYERS)).unwrap();
        assert!(keys_of(&path, &index, "1.0", NOW, |_| false, |_| false).is_empty(), "nor anything recorded with mods");
        std::fs::write(&path, recording(0)).unwrap();
        let clean = keys_of(&path, &index, "1.0", NOW, |_| false, |_| false);
        assert_eq!(clean.len(), 5, "an NVIDIA session of the same recording shares its shader and pipelines too");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_intel_session_saves_no_input_layouts_so_nothing_it_records_goes_up() {
        let dir = temp("upload-intel");
        let shader = container(26);
        let key = key_of(&shader);
        let mut recording = pack::header();
        recording.extend(pack::session_record("1.0", SESSION_OTHER_GPU));
        recording.extend(pack::encode(&Record::Blob { key, bytes: &shader }));
        recording.extend(pack::encode(&compute(key, key)));
        let path = dir.join(RECORDING_FILE);
        std::fs::write(&path, &recording).unwrap();
        let index = [listed(1, key, 0, 1, 0, 10, shader.len() as u32)];
        assert!(keys_of(&path, &index, "1.0", NOW, |_| false, |_| false).is_empty(), "not even what the index lists");
        assert!(keys_of(&path, &[], "1.0", NOW, |_| false, |_| false).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn input_layouts_are_read_from_the_recording_only_once_the_server_takes_them() {
        use crate::backend::shaders::share::tests::layout;
        let dir = temp("upload-layouts");
        let vs = container(23);
        let raw = pack::encode(&layout(key_of(&vs)));
        let mut recording = pack::header();
        recording.extend(pack::session_record("1.0", 0));
        recording.extend(pack::encode(&Record::Blob { key: key_of(&vs), bytes: &vs }));
        recording.extend(&raw);
        let path = dir.join(RECORDING_FILE);
        std::fs::write(&path, &recording).unwrap();
        let (before, _) = read_local(&path, Takes { layouts: false, ..NOW });
        assert!(before.iter().all(|l| l.kind() == KIND_BLOB), "an older server never gets a layout");
        let listed = [listed(1, key_of(&vs), 0, 1, 0, 10, vs.len() as u32)];
        assert_eq!(keys_of(&path, &listed, "1.0", NOW, |_| false, |_| false), vec![key_of(&raw)]);
        let list = unsent(&path, &listed, "1.0", NOW, &Refused::default(), |_| false, |_| false);
        let (body, _) = build_batch(&path, &list, 0, &mut HashSet::new());
        assert_eq!(batch_keys(&body), vec![(KIND_LAYOUT, key_of(&raw))], "checked the way the server checks it");
        let with = keys_of(&path, &[], "1.0", NOW, |_| false, |_| false);
        assert_eq!(with, vec![key_of(&vs), key_of(&raw)], "its shader goes first when the index doesn't list it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_item_goes_only_with_blobs_the_server_will_hold() {
        let current = Some(Arc::new(Session { label: "1.1".into(), flags: 0 }));
        let blob = |n: u8, len| Local::Blob { key: [n; 20], at: 0, len, session: current.clone() };
        let local = vec![
            blob(1, 10),
            blob(2, 10),
            blob(3, MAX_BLOB_BYTES + 1),
            item(10, vec![[1; 20], [2; 20]], Vec::new(), current.clone()),
            item(11, vec![[1; 20]], Vec::new(), current.clone()),
            item(12, vec![[3; 20]], Vec::new(), current.clone()),
        ];
        let none = HashSet::new();
        let in_library = |key: &Key| *key == [2; 20];
        let keys = |listed: &HashSet<Key>| -> Vec<u8> {
            let chosen = choose_unsent(local.clone(), &none, in_library, |_| false, listed, "1.1", false);
            chosen.iter().map(|l| l.key()[0]).collect()
        };
        assert_eq!(keys(&none), vec![1, 11], "not with a blob shared.pack or the game's files hold, nor one too large");
        assert_eq!(keys(&HashSet::from([[2u8; 20]])), vec![1, 10, 11], "unless the index already lists it");
    }

    #[test]
    fn a_pipeline_naming_game_file_shaders_goes_by_key_once_peebify_net_takes_that_but_never_without_its_root() {
        let current = Some(Arc::new(Session { label: "1.1".into(), flags: 0 }));
        let blob = |n: u8| Local::Blob { key: [n; 20], at: 0, len: 10, session: current.clone() };
        let (root, from_files, root_in_files) = ([1u8; 20], [2u8; 20], [3u8; 20]);
        let local = vec![
            blob(1),
            item(10, vec![root, from_files], vec![root], current.clone()),
            item(11, vec![from_files], Vec::new(), current.clone()),
            item(12, vec![root_in_files, from_files], vec![root_in_files], current.clone()),
        ];
        let library = |key: &Key| *key == from_files || *key == root_in_files;
        let stored = |key: &Key| library(key);
        let none = HashSet::new();
        let keys = |file_refs: bool| -> Vec<u8> {
            let chosen = choose_unsent(local.clone(), &none, stored, library, &none, "1.1", file_refs);
            chosen.iter().map(|l| l.key()[0]).collect()
        };
        assert_eq!(keys(false), vec![1], "a server that wants every shader's bytes gets none of these items");
        assert_eq!(keys(true), vec![1, 10, 11], "the shaders by key and the root signature as bytes");
        let bytes: Vec<Key> = choose_unsent(local.clone(), &none, stored, library, &none, "1.1", true)
            .iter()
            .filter(|l| matches!(l, Local::Blob { .. }))
            .map(Local::key)
            .collect();
        assert_eq!(bytes, vec![root], "the game's own files are never sent");
    }

    fn padded(size: usize) -> Vec<u8> {
        let mut body = b"SHEX".to_vec();
        body.extend((4 + size as u32).to_le_bytes());
        body.extend([0x50, 0, 1, 0]);
        body.extend(vec![0u8; size]);
        let mut out = b"DXBC".to_vec();
        out.extend([0u8; 16]);
        for v in [1u32, 36 + body.len() as u32, 1, 36] {
            out.extend(v.to_le_bytes());
        }
        out.extend(body);
        out
    }

    #[test]
    fn a_blob_that_cant_be_read_back_or_checked_stays_with_every_item_that_names_it() {
        let dir = temp("upload-closure");
        let (a, b, packed) = (container(40), container(41), padded(200_000));
        let (ka, kb, kp) = (key_of(&a), key_of(&b), key_of(&packed));
        let (uses_a, uses_b, uses_packed) = (compute(ka, ka), compute(kb, kb), compute(kp, kp));
        let mut recording = pack::header();
        recording.extend(pack::session_record("1.0", 0));
        for (key, bytes) in [(ka, &a), (kb, &b), (kp, &packed)] {
            recording.extend(pack::encode(&Record::Blob { key, bytes }));
        }
        for item in [&uses_a, &uses_b, &uses_packed] {
            recording.extend(pack::encode(item));
        }
        let path = dir.join(RECORDING_FILE);
        std::fs::write(&path, &recording).unwrap();
        let list = unsent(&path, &[], "1.0", NOW, &Refused::default(), |_| false, |_| false);
        let keys: Vec<Key> = list.iter().map(Local::key).collect();
        let item_keys = [&uses_a, &uses_b, &uses_packed].map(|item| key_of(&pack::encode(item)));
        assert_eq!(keys, [vec![ka, kb, kp], item_keys.to_vec()].concat());

        let Local::Blob { at, .. } = list[0] else { panic!("blob a comes first") };
        recording[at as usize + 40] ^= 0xff;
        std::fs::write(&path, &recording).unwrap();
        let mut failed = HashSet::new();
        let (body, next) = build_batch(&path, &list[..3], 0, &mut failed);
        assert_eq!((sent(&body), next), (vec![kb], 3), "a changed blob and one packed tighter than the server takes");
        assert_eq!(failed, HashSet::from([ka, kp]));
        let (body, next) = build_batch(&path, &list, 3, &mut failed);
        assert_eq!((sent(&body), next), (vec![item_keys[1]], 6), "a later batch leaves out the items that name them");
        let (body, _) = build_batch(&path, &list, 3, &mut HashSet::new());
        assert_eq!(sent(&body), item_keys.to_vec(), "the items themselves read back fine");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_peebify_net_refused_stays_for_a_week_kept_compactly_with_the_oldest_dropped_past_the_cap() {
        let dir = temp("upload-refused");
        let day = 24 * 60 * 60 * 1000;
        let mut refused = Refused::load(&dir, 0);
        assert!(!refused.changed && refused.keys.is_empty());
        refused.save(&dir).unwrap();
        assert!(!dir.join(REFUSED_FILE).exists(), "nothing changed, nothing written");
        refused.add([[1u8; 20], [2u8; 20]], 10 * day);
        refused.add([[3u8; 20]], 12 * day);
        refused.save(&dir).unwrap();
        assert_eq!(std::fs::metadata(dir.join(REFUSED_FILE)).unwrap().len(), 3 * REFUSED_ENTRY as u64);

        let read = Refused::load(&dir, 16 * day);
        assert!(read.holds(&[1; 20]) && read.holds(&[3; 20]) && !read.changed);
        let read = Refused::load(&dir, 17 * day + 1);
        assert!(!read.holds(&[1; 20]) && !read.holds(&[2; 20]) && read.holds(&[3; 20]), "a week later it may go again");
        assert!(read.changed);
        read.save(&dir).unwrap();
        assert_eq!(std::fs::metadata(dir.join(REFUSED_FILE)).unwrap().len(), REFUSED_ENTRY as u64);
        Refused::load(&dir, 30 * day).save(&dir).unwrap();
        assert!(!dir.join(REFUSED_FILE).exists(), "an empty list leaves no file");

        let mut full = Refused::default();
        full.add((0..MAX_REFUSED as u32).map(|n| {
            let mut key = [0u8; 20];
            key[..4].copy_from_slice(&n.to_le_bytes());
            key
        }), day);
        full.add([[9u8; 20]], 2 * day);
        assert_eq!(full.keys.len(), MAX_REFUSED);
        assert!(full.holds(&[9; 20]) && !full.holds(&[0; 20]), "the oldest goes first");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refused_entry_is_left_out_and_so_are_the_items_that_need_it() {
        let dir = temp("upload-refused-skip");
        let (a, b) = (container(50), container(51));
        let (ka, kb) = (key_of(&a), key_of(&b));
        let (uses_a, uses_b) = (compute(ka, ka), compute(kb, kb));
        let mut recording = pack::header();
        recording.extend(pack::session_record("1.0", 0));
        for (key, bytes) in [(ka, &a), (kb, &b)] {
            recording.extend(pack::encode(&Record::Blob { key, bytes }));
        }
        recording.extend(pack::encode(&uses_a));
        recording.extend(pack::encode(&uses_b));
        let path = dir.join(RECORDING_FILE);
        std::fs::write(&path, &recording).unwrap();
        let mut refused = Refused::default();
        refused.add([ka, key_of(&pack::encode(&uses_b))], 0);
        let list = unsent(&path, &[], "1.0", NOW, &refused, |_| false, |_| false);
        assert_eq!(list.iter().map(Local::key).collect::<Vec<_>>(), vec![kb]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_upload_answer_is_read_with_and_without_the_keys_it_refused() {
        let plain = reply_of(br#"{"accepted":2,"duplicates":1,"rejected":0,"revision":9}"#).unwrap();
        assert_eq!((plain.accepted, plain.duplicates, plain.rejected, plain.rejected_keys.len()), (2, 1, 0, 0));
        assert_eq!(plain.waiting, 0, "a server that waits for no second sender leaves the count out");
        assert_eq!(reply_of(br#"{"accepted":1,"waiting":3}"#).unwrap().waiting, 3);
        let key = [0xab; 20];
        let text = format!(r#"{{"accepted":0,"rejected":2,"rejectedKeys":["{}","not a key"]}}"#, hex::encode(key));
        let named = reply_of(text.as_bytes()).unwrap();
        assert_eq!((named.rejected, named.rejected_keys), (2, vec![key]));
        assert!(matches!(reply_of(b"not json"), Err(Failure::Error(_))));
    }

    #[test]
    fn sending_stops_once_sharing_is_off_or_a_game_runs() {
        assert!(keep_sending(0, 3, false, true));
        assert!(!keep_sending(0, 3, false, false), "sharing was turned off");
        assert!(!keep_sending(1, 3, true, true), "a game started");
        assert!(!keep_sending(3, 3, false, true), "everything went");
        assert_eq!(Takes::of(0), BEFORE);
        assert_eq!(Takes::of(FLAG_FILE_REFS | FLAG_STATE_OBJECTS | FLAG_LAYOUTS), NOW);
        assert!(!Takes::of(FLAG_FILE_REFS | FLAG_STATE_OBJECTS).layouts, "a server that names no layouts takes none");
        assert_eq!(in_words(Some("full")), " (\"full\")");
    }

    #[test]
    fn an_upload_with_nothing_to_send_says_why_once_until_the_reason_changes() {
        let blob = |b: u8| Local::Blob { key: [b; 20], at: 0, len: 4, session: None };
        assert_eq!(why_unsent(&[], false, |_| false), "recording is off for this game");
        assert_eq!(why_unsent(&[], true, |_| false), "nothing is recorded yet");
        let recorded = [blob(1), blob(2)];
        assert_eq!(why_unsent(&recorded, true, |_| true), "all of it is already on peebify.net");
        assert!(why_unsent(&recorded, true, |key| key[0] == 1).starts_with("none of it qualifies"));
        let mut told = HashMap::new();
        assert_eq!(newly_unsent(&mut told, "bd2", Some("nothing is recorded yet")), Some("nothing is recorded yet"));
        assert_eq!(newly_unsent(&mut told, "bd2", Some("nothing is recorded yet")), None, "not on every pass");
        assert_eq!(newly_unsent(&mut told, "zzz", Some("nothing is recorded yet")), Some("nothing is recorded yet"));
        assert_eq!(newly_unsent(&mut told, "bd2", None), None, "something was sent");
        assert!(newly_unsent(&mut told, "bd2", Some("nothing is recorded yet")).is_some(), "so it is said again");
    }
}
