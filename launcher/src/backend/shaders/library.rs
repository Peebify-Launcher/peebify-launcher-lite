// ------------ Shader Library ------------
// What Peebify knows about one game's shaders on this PC: the shaders read from the game's files, with a note of which
// file gave which so a rescan reads only files that changed, and the shaders the recorder saw the game create.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use parking_lot::Mutex;
use peebify_helpers::shaders::d3d12::NONE;
use peebify_helpers::shaders::pack::{self, Key, Layout11, Record, View};
use peebify_transfer::fsx::{replace_retrying, retry_while_locked};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::cloud::MAX_ITEM_BYTES;
use super::gpu::Caps;
use super::unity::{self};

mod game_files;

pub const INDEX_FILE: &str = "files.json";
pub const LIBRARY_FILE: &str = "library.pack";
pub const RECORDING_FILE: &str = "recording.pack";
pub const RECORDING_ASIDE_FILE: &str = "recording.pack.bad";
pub const SHARED_FILE: &str = "shared.pack";
const RECORDED_GROUP: usize = 128;
const INDEX_VERSION: u32 = 1;
const CANCELLED: &str = "cancelled";
const WRITE_BUFFER: usize = 1 << 20;
const BLOB_HEAD: usize = 25;
const NAMED_SKIPS: usize = 20;
const DEAD_PARTS: usize = 3;
const PARK_AT: usize = 256 << 20;
const PARK_AT_LOW_MEMORY: usize = 64 << 20;
const LOW_MEMORY: u64 = 2 << 30;
const PARK_EVERY: Duration = Duration::from_secs(60);

// Returns the SHA-1 key a shader or record is stored under.
pub fn key_of(bytes: &[u8]) -> Key {
    pack::sha1_of(bytes)
}

// Returns the key of a pipeline or other record from its encoded bytes.
pub fn item_key(item: &Record) -> Key {
    key_of(&pack::encode(item))
}

// ------------ Driver Cache Units ------------
// A unit is one D3D12 stage (shader and root signature) where the driver caches stages without fixed state, or one D3D11
// shader where it caches each alone; items sharing every unit are the same work, and others compile whole.
pub const UNIT_COVER: bool = true;

// Returns the given keys without the empty ones.
fn with(keys: [Key; 2]) -> Vec<Key> {
    keys.into_iter().filter(|k| *k != NONE).collect()
}

// Returns the driver cache units an item stands for, or nothing when it has to compile whole on this card.
pub fn item_units(item: &Record, caps: Caps) -> Option<Vec<Key>> {
    let (d3d12, d3d11) = (caps.state_independent && UNIT_COVER, caps.d3d11_per_shader && UNIT_COVER);
    match item {
        Record::Graphics12(pso) if d3d12 => Some(pso.stage_units()),
        Record::Compute12(pso) if d3d12 => Some(pso.stage_units()),
        Record::Vertex { vs } if d3d11 => Some(with([*vs, NONE])),
        Record::Pixel { vs, ps } if d3d11 => Some(with([*vs, *ps])),
        Record::Compute { cs } if d3d11 => Some(with([*cs, NONE])),
        Record::Geometry { gs } if d3d11 => Some(with([*gs, NONE])),
        Record::Tessellation { hs, ds } if d3d11 => Some(with([*hs, *ds])),
        _ => None,
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
enum FileState {
    Shaders,
    Empty,
    Unreadable,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct HexKey(Key);

impl Serialize for HexKey {
    // Writes the key as hex text in the file notes.
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&hex::encode(self.0))
    }
}

impl<'de> Deserialize<'de> for HexKey {
    // Reads a key back from its hex text, failing on anything that is not 20 bytes of hex.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let mut key = [0u8; 20];
        hex::decode_to_slice(&text, &mut key).map_err(serde::de::Error::custom)?;
        Ok(HexKey(key))
    }
}

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct FileEntry {
    size: u64,
    mtime: i64,
    state: FileState,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    groups: Vec<Vec<HexKey>>,
}

#[derive(Serialize, Deserialize, Default)]
struct FileIndex {
    version: u32,
    #[serde(default = "first_reader")]
    reader: u32,
    files: BTreeMap<String, FileEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    library: Option<u64>,
}

#[derive(Deserialize)]
struct IndexHead {
    version: u32,
    #[serde(default = "first_reader")]
    reader: u32,
}

#[derive(Deserialize)]
struct NotedIndex {
    version: u32,
    #[serde(default = "first_reader")]
    reader: u32,
    files: BTreeMap<String, NotedFile>,
}

#[derive(Deserialize)]
struct NotedFile {
    size: u64,
    mtime: i64,
    state: FileState,
}

// Returns the reader version assumed for notes saved before it was recorded.
fn first_reader() -> u32 {
    1
}

// Returns empty file notes stamped with the current notes and reader versions.
fn fresh_index() -> FileIndex {
    FileIndex { version: INDEX_VERSION, reader: unity::READER_VERSION, files: BTreeMap::new(), library: None }
}

#[derive(Default, Clone)]
pub struct ScanReport {
    pub files: usize,
    pub read: usize,
    pub unreadable: usize,
    pub containers: usize,
    pub with_shaders: usize,
    pub objects: usize,
    pub blobs_changed: bool,
    pub index_changed: bool,
    pub skipped: usize,
    pub failed: usize,
    pub unreadable_files: Vec<(String, String)>,
    pub unreadable_folders: Vec<(String, String)>,
}

impl ScanReport {
    // Counts a file the scan could not read and names it, up to the first twenty.
    fn skip(&mut self, rel: &str, why: String) {
        self.unreadable += 1;
        self.skipped += 1;
        if self.unreadable_files.len() < NAMED_SKIPS {
            self.unreadable_files.push((rel.to_string(), why));
        }
    }

    // Counts a file whose read failed outright, also counting it as skipped.
    fn fail(&mut self, rel: &str, why: String) {
        self.failed += 1;
        self.skip(rel, why);
    }

    // Logs the folders that could not be listed and the files skipped, with a count of the rest.
    pub(super) fn log_skipped(&self, game_id: &str) {
        for (rel, why) in &self.unreadable_folders {
            log::warn!("shaders: {game_id}: couldn't list {rel}: {why}");
        }
        for (rel, why) in &self.unreadable_files {
            log::warn!("shaders: {game_id}: skipped {rel}: {why}");
        }
        let more = self.skipped.saturating_sub(self.unreadable_files.len());
        if more > 0 {
            log::warn!("shaders: {game_id}: ...and {more} more");
        }
    }
}

enum Noted {
    Entry(FileEntry),
    Other(FileEntry),
    Unnoted,
    Stopped,
}

#[derive(Default)]
struct Fresh {
    blobs: HashMap<Key, Vec<u8>>,
    bytes: usize,
}

impl Fresh {
    // Holds a newly read shader in memory until it is saved, once per key.
    fn add(&mut self, key: Key, bytes: Vec<u8>) {
        if let std::collections::hash_map::Entry::Vacant(slot) = self.blobs.entry(key) {
            self.bytes += bytes.len();
            slot.insert(bytes);
        }
    }
}

// Tells whether a file's note changed, ignoring a file that had and still has no shaders.
fn noted_change(old: Option<&FileEntry>, new: Option<&FileEntry>, other: bool) -> bool {
    let empty = |entry: Option<&FileEntry>| entry.is_none_or(|entry| entry.state == FileState::Empty);
    old != new && !(empty(old) && empty(new) && (other || new.is_none()))
}

// Returns how many bytes of new shaders to hold in memory before parking them, less when memory is low.
fn park_at() -> usize {
    let low = peebify_helpers::shaders::physical_memory().is_some_and(|(_, available)| available < LOW_MEMORY);
    if low { PARK_AT_LOW_MEMORY } else { PARK_AT }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Span {
    at: usize,
    len: usize,
}

impl Span {
    // Returns where a slice lies inside the bytes it was taken from.
    fn within(whole: &[u8], part: &[u8]) -> Span {
        Span { at: part.as_ptr() as usize - whole.as_ptr() as usize, len: part.len() }
    }

    // Returns the bytes this span covers, or nothing when it runs past the end.
    fn of(self, bytes: &[u8]) -> Option<&[u8]> {
        bytes.get(self.at..self.at + self.len)
    }
}

#[derive(PartialEq, Eq, Debug)]
enum Blob {
    Stored(Span),
    Fresh(Vec<u8>),
}

pub struct Library {
    dir: PathBuf,
    use_shared: bool,
    index: FileIndex,
    stored: Option<View>,
    blobs: HashMap<Key, Blob>,
    spare: HashMap<Key, Span>,
    packs: Vec<View>,
    recorded: HashMap<Key, (usize, Span)>,
    recorded_order: Vec<Key>,
    pipelines: Vec<Record<'static>>,
    layouts: Vec<Layout11>,
    own: usize,
    blobs_changed: bool,
    index_changed: bool,
    park_at: usize,
}

static PACK_COUNTS: LazyLock<Mutex<HashMap<PathBuf, (u64, i64, Counted)>>> = LazyLock::new(Default::default);

pub(super) const KEEP_NEWEST: usize = 2;

// Keeps only the newest entries of a map by their stamp, removing the rest.
pub(super) fn keep_newest<K: Eq + std::hash::Hash + Clone, V, T: Ord>(
    map: &mut HashMap<K, V>,
    keep: usize,
    stamp: impl Fn(&V) -> T,
) {
    if map.len() <= keep {
        return;
    }
    let mut by_age: Vec<(T, K)> = map.iter().map(|(key, value)| (stamp(value), key.clone())).collect();
    by_age.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, key) in by_age.into_iter().skip(keep) {
        map.remove(&key);
    }
}

// Trims the saved pack counts to the two newest packs.
pub(super) fn trim_counts() {
    keep_newest(&mut PACK_COUNTS.lock(), KEEP_NEWEST, |(_, at, _)| *at);
}

// Returns a file's last change time in milliseconds, or 0 when it cannot be read.
pub(super) fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// Returns a path relative to the data folder with forward slashes.
fn relative_name(path: &Path, data_dir: &Path) -> String {
    path.strip_prefix(data_dir)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

// Returns the folders that could not be listed, or nothing when the data folder itself could not be.
fn unlisted_folders(unlisted: &[(PathBuf, String)], data_dir: &Path) -> Option<Vec<String>> {
    let names: Vec<String> = unlisted.iter().map(|(folder, _)| relative_name(folder, data_dir)).collect();
    (!names.iter().any(String::is_empty)).then_some(names)
}

// Tells whether a relative file name lies inside any of the given folders.
fn under_any(rel: &str, folders: &[String]) -> bool {
    folders.iter().any(|folder| rel.strip_prefix(folder.as_str()).is_some_and(|rest| rest.starts_with('/')))
}

// Writes a file through a temp copy so a reader never sees half of it.
pub(super) fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = write_tmp(path, 0, |out| out.write_all(bytes))?;
    replace_tmp(&tmp, path)
}

// Writes a large file through a buffered temp copy so a reader never sees half of it.
pub(super) fn write_streamed(
    path: &Path,
    write: impl FnOnce(&mut BufWriter<File>) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let tmp = write_tmp(path, WRITE_BUFFER, write)?;
    replace_tmp(&tmp, path)
}

// Writes a temp copy beside the file and flushes it to disk, removing it when the write fails.
fn write_tmp(
    path: &Path,
    buffer: usize,
    write: impl FnOnce(&mut BufWriter<File>) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = writer_tmp(path);
    let written = File::create(&tmp).and_then(|file| {
        let mut out = BufWriter::with_capacity(buffer, file);
        write(&mut out)?;
        out.into_inner().map_err(std::io::IntoInnerError::into_error)?.sync_all()
    });
    match written {
        Ok(()) => Ok(tmp),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

// Puts the temp copy in place of the file, retrying while it is locked and removing it on failure.
fn replace_tmp(tmp: &Path, path: &Path) -> std::io::Result<()> {
    let result = replace_retrying(tmp, path);
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result
}

// Returns a temp file path beside the file, unique to this process and thread.
pub(super) fn writer_tmp(path: &Path) -> PathBuf {
    let thread: String = format!("{:?}", std::thread::current().id()).chars().filter(char::is_ascii_digit).collect();
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}-{thread}.tmp", std::process::id()));
    PathBuf::from(name)
}

// Scans a pack in the game's folder, empty when it is missing or unreadable.
pub(super) fn pack_scan(dir: &Path, file: &str) -> pack::Scan {
    std::fs::File::open(dir.join(file))
        .ok()
        .and_then(|mut f| pack::scan_pack(&mut f).ok())
        .unwrap_or_default()
}

// Returns the keys of the shaders a pack in the game's folder holds.
pub(super) fn pack_keys(dir: &Path, file: &str) -> HashSet<Key> {
    pack_scan(dir, file).blobs
}

#[derive(Clone, Copy, Default)]
struct Counted {
    shaders: usize,
    pipelines: usize,
    states: usize,
    good: u64,
}

// Counts the shaders, pipelines and ray tracing objects in a pack, reusing the count until it changes.
fn pack_counted(path: &Path) -> Counted {
    let Ok(meta) = std::fs::metadata(path) else {
        return Counted::default();
    };
    let stamp = (meta.len(), mtime_ms(&meta));
    if let Some(&(len, at, counted)) = PACK_COUNTS.lock().get(path) {
        if (len, at) == stamp {
            return counted;
        }
    }
    let (mut shaders, mut pipelines, mut states) = (0, 0, 0);
    let good = std::fs::File::open(path)
        .and_then(|file| {
            pack::walk(file, MAX_ITEM_BYTES, |found| match found {
                pack::Found::Blob { .. } => shaders += 1,
                pack::Found::Item { raw, .. } if raw[0] == pack::TAG_LAYOUT11 => {}
                pack::Found::Item { raw, .. } => {
                    pipelines += 1;
                    states += usize::from(raw[0] == pack::TAG_STATE12);
                }
                pack::Found::Session(_) => {}
            })
        })
        .unwrap_or(0);
    let counted = Counted { shaders, pipelines, states, good };
    PACK_COUNTS.lock().insert(path.to_path_buf(), (stamp.0, stamp.1, counted));
    counted
}

// ------------ The Library ------------
// The file notes and library.pack, plus the recorded and (while downloading) shared shaders: saves only what changed
// and hands the planner shaders by key, groups, pipelines (this PC's first) and D3D11 input layouts.
impl Library {
    // Opens a game's library, using its file notes only when they match the current reader.
    pub fn load(dir: &Path, use_shared: bool) -> Library {
        let index = std::fs::read(dir.join(INDEX_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice::<FileIndex>(&b).ok())
            .filter(|i| i.version == INDEX_VERSION && i.reader == unity::READER_VERSION)
            .unwrap_or_default();
        let stored = View::open(&dir.join(LIBRARY_FILE)).ok();
        let trusted = index.library.map(|len| len as usize);
        let found = stored.as_ref().map(|view| stored_blobs(view.bytes(), trusted)).unwrap_or_default();
        let noted: HashSet<Key> = index.files.values().flat_map(|e| e.groups.iter().flatten()).map(|k| k.0).collect();
        let (live, spare): (HashMap<Key, Span>, HashMap<Key, Span>) =
            found.into_iter().partition(|(key, _)| noted.contains(key));
        Library {
            dir: dir.to_path_buf(),
            use_shared,
            index,
            stored,
            blobs: live.into_iter().map(|(key, span)| (key, Blob::Stored(span))).collect(),
            spare,
            packs: Vec::new(),
            recorded: HashMap::new(),
            recorded_order: Vec::new(),
            pipelines: Vec::new(),
            layouts: Vec::new(),
            own: 0,
            blobs_changed: false,
            index_changed: false,
            park_at: park_at(),
        }
    }

    // Opens a game's library for planning with its recordings, dropping file shaders when not wanted.
    pub fn load_for_plan(dir: &Path, from_files: bool, use_shared: bool) -> Library {
        let mut library = Library::load(dir, use_shared);
        match from_files {
            true => library.load_recording(),
            false => {
                library.refresh_recorded();
            }
        }
        library
    }

    // Tells whether the game's file notes were made by the current notes and reader versions.
    pub fn notes_current(dir: &Path) -> bool {
        let head = std::fs::read(dir.join(INDEX_FILE)).ok().and_then(|b| serde_json::from_slice::<IndexHead>(&b).ok());
        head.is_some_and(|head| head.version == INDEX_VERSION && head.reader == unity::READER_VERSION)
    }

    // Lists the game files that hold shaders, each with its size and change time.
    pub fn shader_files(&self) -> Vec<(String, String)> {
        let found = self.index.files.iter().filter(|(_, entry)| entry.state == FileState::Shaders);
        found.map(|(name, entry)| (name.clone(), format!("{}:{}", entry.size, entry.mtime))).collect()
    }

    // Tells whether the file notes still match the game's files, so a scan would find nothing new.
    pub fn index_matches(dir: &Path, data_dir: &Path) -> bool {
        let noted = std::fs::read(dir.join(INDEX_FILE)).ok().and_then(|b| serde_json::from_slice::<NotedIndex>(&b).ok());
        let Some(noted) = noted.filter(|i| i.version == INDEX_VERSION && i.reader == unity::READER_VERSION) else {
            return false;
        };
        let (files, unlisted) = unity::candidate_files(data_dir);
        let Some(unlisted) = unlisted_folders(&unlisted, data_dir) else {
            return false;
        };
        let mut present = HashSet::with_capacity(files.len());
        for path in files {
            let rel = relative_name(&path, data_dir);
            let note = noted.files.get(&rel);
            let stamp = std::fs::metadata(&path).ok().map(|meta| (meta.len(), mtime_ms(&meta)));
            let same = note.is_some_and(|file| stamp == Some((file.size, file.mtime)));
            let empty = note.is_none_or(|file| file.state == FileState::Empty);
            if !same && !(empty && unity::may_hold_shaders(&path) == Some(false)) {
                return false;
            }
            present.insert(rel);
        }
        noted.files.iter().all(|(rel, file)| {
            present.contains(rel) || file.state == FileState::Empty || under_any(rel, &unlisted)
        })
    }

    // Reads the recorded and shared packs into shaders by key, pipelines with this PC's first, and layouts.
    fn load_recording(&mut self) {
        self.packs.clear();
        self.recorded.clear();
        self.recorded_order.clear();
        self.pipelines.clear();
        self.layouts.clear();
        self.own = 0;
        let mut seen = HashSet::new();
        let (mut unreadable, mut scratch) = (0, Vec::new());
        for file in recorded_files(self.use_shared) {
            let Ok(view) = View::open(&self.dir.join(file)) else {
                continue;
            };
            let Ok((records, skipped)) = pack::parse_lenient(view.bytes()) else {
                continue;
            };
            let pack = self.packs.len();
            unreadable += skipped;
            for record in records {
                match record {
                    Record::Blob { key, bytes } => {
                        if self.recorded.insert(key, (pack, Span::within(view.bytes(), bytes))).is_none() {
                            self.recorded_order.push(key);
                        }
                    }
                    Record::Graphics12(_) | Record::Compute12(_) | Record::State12(_) => {
                        scratch.clear();
                        pack::encode_into(&mut scratch, &record).expect("a Vec takes every write");
                        if seen.insert(key_of(&scratch)) {
                            self.pipelines.push(match record {
                                Record::Graphics12(pso) => Record::Graphics12(pso),
                                Record::Compute12(pso) => Record::Compute12(pso),
                                Record::State12(object) => Record::State12(object),
                                _ => continue,
                            });
                            self.own += usize::from(*file == RECORDING_FILE);
                        }
                    }
                    Record::Layout11(_) => {
                        scratch.clear();
                        pack::encode_into(&mut scratch, &record).expect("a Vec takes every write");
                        if let (true, Record::Layout11(layout)) = (seen.insert(key_of(&scratch)), record) {
                            self.layouts.push(*layout);
                        }
                    }
                    _ => {}
                }
            }
            self.packs.push(view);
        }
        if unreadable > 0 {
            log::warn!("shaders: {}: {unreadable} saved records could not be read and were skipped", self.game());
        }
    }

    // Tells whether the recording, or the shared pack when used, holds any shaders.
    pub fn has_recorded_shaders(dir: &Path, use_shared: bool) -> bool {
        recorded_files(use_shared).iter().any(|file| Library::pack_shaders(dir, file) > 0)
    }

    // Returns how many shaders a pack in the game's folder holds.
    pub fn pack_shaders(dir: &Path, file: &str) -> usize {
        pack_counted(&dir.join(file)).shaders
    }

    // Returns how many pipelines the recording and the shared pack hold together.
    pub fn pack_pipelines(dir: &Path) -> usize {
        [RECORDING_FILE, SHARED_FILE].iter().map(|file| pack_counted(&dir.join(file)).pipelines).sum()
    }

    // Returns how many pipelines the shared pack holds.
    pub fn shared_pipelines(dir: &Path) -> usize {
        pack_counted(&dir.join(SHARED_FILE)).pipelines
    }

    // Returns how many ray tracing state objects the recording, and the shared pack when used, hold.
    pub fn ray_tracing_objects(dir: &Path, use_shared: bool) -> usize {
        recorded_files(use_shared).iter().map(|file| pack_counted(&dir.join(file)).states).sum()
    }

    // Adds a session marker to the recording after its last good record, or returns false if none can be read.
    pub fn mark_session(dir: &Path, label: &str, flags: u8) -> std::io::Result<bool> {
        let path = dir.join(RECORDING_FILE);
        let len = std::fs::metadata(&path).map_or(0, |m| m.len());
        let counted = pack_counted(&path);
        let good = counted.good;
        if len > 0 && good == 0 {
            return Ok(false);
        }
        std::fs::create_dir_all(dir)?;
        let mut bytes = if good == 0 { pack::header() } else { Vec::new() };
        bytes.extend(pack::session_record(label, flags));
        let mut file =
            retry_while_locked(|| std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(&path))?;
        if len > good {
            file.set_len(good)?;
        }
        file.seek(SeekFrom::Start(good))?;
        file.write_all(&bytes)?;
        file.sync_data()?;
        drop(file);
        let meta = std::fs::metadata(&path)?;
        let counted = Counted { good: good + bytes.len() as u64, ..counted };
        PACK_COUNTS.lock().insert(path, (meta.len(), mtime_ms(&meta), counted));
        Ok(true)
    }

    // Returns a shader's bytes by key from the library or the recordings, or nothing when it is unknown.
    pub fn blob(&self, key: &Key) -> Option<&[u8]> {
        let stored = |span: &Span| self.stored.as_ref().and_then(|view| span.of(view.bytes()));
        let library = match self.blobs.get(key) {
            Some(Blob::Fresh(bytes)) => Some(bytes.as_slice()),
            Some(Blob::Stored(span)) => stored(span),
            None => self.spare.get(key).and_then(stored),
        };
        library.or_else(|| {
            let (pack, span) = self.recorded.get(key)?;
            span.of(self.packs.get(*pack)?.bytes())
        })
    }

    // Saves library.pack and the file notes, writing only what changed.
    pub fn save(&mut self) -> Result<(), String> {
        if self.blobs_changed {
            self.save_blobs().map_err(|e| e.to_string())?;
            self.blobs_changed = false;
            let saved = self.stored.as_ref().map(|view| view.bytes().len() as u64);
            self.index_changed |= saved != self.index.library;
            self.index.library = saved;
        }
        if self.index_changed {
            let index = serde_json::to_vec(&self.index).map_err(|e| e.to_string())?;
            write_atomic(&self.dir.join(INDEX_FILE), &index).map_err(|e| e.to_string())?;
            self.index_changed = false;
        }
        Ok(())
    }

    // Returns the shader groups from the game files followed by those from recordings.
    pub(super) fn groups(&self) -> Vec<Vec<Key>> {
        let mut groups = self.file_groups();
        groups.extend(self.recorded_groups());
        groups
    }

    // Returns the shader groups read from the game files.
    pub(super) fn file_groups(&self) -> Vec<Vec<Key>> {
        let files = self.index.files.values().flat_map(|e| e.groups.iter());
        files.map(|g| g.iter().map(|k| k.0).collect()).collect()
    }

    // Returns the keys of every recorded shader.
    pub(super) fn recorded_keys(&self) -> HashSet<Key> {
        self.recorded_order.iter().copied().collect()
    }

    // Returns recorded shaders not used only by Direct3D 12 pipelines, in groups of 128.
    pub(super) fn recorded_groups(&self) -> Vec<Vec<Key>> {
        let (mut d3d12, mut d3d11) = (HashSet::new(), HashSet::new());
        for item in &self.pipelines {
            match item {
                Record::Graphics12(_) | Record::Compute12(_) | Record::State12(_) => d3d12.extend(item.keys()),
                Record::Layout11(_) => d3d11.extend(item.keys()),
                _ => {}
            }
        }
        let d3d11_shader = |key: &&Key| !d3d12.contains(*key) || d3d11.contains(*key);
        let keys: Vec<Key> = self.recorded_order.iter().filter(d3d11_shader).copied().collect();
        keys.chunks(RECORDED_GROUP).map(<[Key]>::to_vec).collect()
    }

    // Returns the game's id, taken from its folder name, for the logs.
    pub(super) fn game(&self) -> String {
        self.dir.file_name().unwrap_or_default().to_string_lossy().into_owned()
    }

    // Returns the recorded and shared pipelines, this PC's own first.
    pub(super) fn pipelines(&self) -> &[Record<'static>] {
        &self.pipelines
    }

    // Returns how many of the pipelines were recorded on this PC.
    pub(super) fn own_pipelines(&self) -> usize {
        self.own
    }

    // Returns the recorded Direct3D 11 input layouts.
    pub(super) fn layouts(&self) -> &[Layout11] {
        &self.layouts
    }
}

// ------------ Saving library.pack ------------
// New shaders are added to the end of library.pack, also while a long read goes on, and dropped ones stay as dead space
// until it passes a third of the file; the notes record its length, and on load what lies past it must match its key.
impl Library {
    // Saves new shaders by adding them to library.pack, or rewrites it when it is damaged or too much is dead.
    fn save_blobs(&mut self) -> std::io::Result<()> {
        let mut fresh: Vec<Key> =
            self.blobs.iter().filter(|(_, blob)| matches!(blob, Blob::Fresh(_))).map(|(key, _)| *key).collect();
        fresh.sort();
        let adding: usize = fresh.iter().filter_map(|key| self.blob(key)).map(|bytes| BLOB_HEAD + bytes.len()).sum();
        let live: usize = self.stored_spans().map(|span| BLOB_HEAD + span.len).sum();
        let end = self.stored_end();
        let on_disk = std::fs::metadata(self.dir.join(LIBRARY_FILE)).map_or(0, |meta| meta.len());
        let whole = |bytes: &[u8]| bytes.len() == end && bytes.starts_with(&pack::header());
        match self.stored.as_ref().is_some_and(|view| whole(view.bytes())) && on_disk == end as u64 {
            true if !compacts(end, live, adding) => self.append_blobs(&fresh, end),
            _ => self.rewrite_blobs(),
        }
    }

    // Returns where each live shader lies in the stored library.pack.
    fn stored_spans(&self) -> impl Iterator<Item = Span> + '_ {
        self.blobs.values().filter_map(|blob| match blob {
            Blob::Stored(span) => Some(*span),
            Blob::Fresh(_) => None,
        })
    }

    // Returns where the last stored shader in library.pack ends, or the header's end when there is none.
    fn stored_end(&self) -> usize {
        let end = self.stored_spans().chain(self.spare.values().copied()).map(|span| span.at + span.len).max();
        end.unwrap_or(pack::HEADER_LEN)
    }

    // Adds the shaders held in memory to library.pack during a long read, returning its new length or nothing.
    fn park(&mut self, fresh: &mut Fresh) -> std::io::Result<Option<u64>> {
        let path = self.dir.join(LIBRARY_FILE);
        if self.stored.is_none() && self.blobs.is_empty() && self.spare.is_empty() && !path.exists() {
            write_atomic(&path, &pack::header())?;
            self.stored = View::open(&path).ok();
        }
        let end = self.stored_end();
        let on_disk = std::fs::metadata(&path).map_or(0, |meta| meta.len());
        let whole = |bytes: &[u8]| bytes.len() == end && bytes.starts_with(&pack::header());
        if !self.stored.as_ref().is_some_and(|view| whole(view.bytes())) || on_disk != end as u64 {
            return Ok(None);
        }
        let mut keys: Vec<Key> = fresh.blobs.keys().copied().collect();
        keys.sort();
        let file = retry_while_locked(|| std::fs::OpenOptions::new().append(true).open(&path))?;
        let mut out = BufWriter::with_capacity(WRITE_BUFFER, file);
        let (mut spans, mut at) = (Vec::with_capacity(keys.len()), end);
        for key in &keys {
            let bytes = &fresh.blobs[key];
            pack::write_blob(&mut out, key, bytes)?;
            spans.push(Span { at: at + BLOB_HEAD, len: bytes.len() });
            at += BLOB_HEAD + bytes.len();
        }
        out.into_inner().map_err(std::io::IntoInnerError::into_error)?.sync_data()?;
        if let Ok(view) = View::open(&path) {
            self.stored = Some(view);
        }
        if self.stored.as_ref().map(|view| view.bytes().len()) != Some(at) {
            return Err(std::io::Error::other(format!("{} could not be read back", path.display())));
        }
        for (key, span) in keys.into_iter().zip(spans) {
            fresh.blobs.remove(&key);
            self.spare.insert(key, span);
        }
        fresh.bytes = 0;
        Ok(Some(at as u64))
    }

    // Adds new shaders to the end of library.pack and checks the file reads back at its new length.
    fn append_blobs(&mut self, keys: &[Key], end: usize) -> std::io::Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let path = self.dir.join(LIBRARY_FILE);
        let file = retry_while_locked(|| std::fs::OpenOptions::new().append(true).open(&path))?;
        let mut out = BufWriter::with_capacity(WRITE_BUFFER, file);
        let (mut spans, mut at) = (Vec::with_capacity(keys.len()), end);
        for key in keys {
            let bytes = self.blob(key).ok_or_else(|| std::io::Error::other("a new shader could not be read"))?;
            pack::write_blob(&mut out, key, bytes)?;
            spans.push(Span { at: at + BLOB_HEAD, len: bytes.len() });
            at += BLOB_HEAD + bytes.len();
        }
        out.into_inner().map_err(std::io::IntoInnerError::into_error)?.sync_data()?;
        self.stored = View::open(&path).ok();
        self.read_back(&path, at, keys.iter().copied().zip(spans))
    }

    // Writes library.pack again with only the live shaders.
    fn rewrite_blobs(&mut self) -> std::io::Result<()> {
        let path = self.dir.join(LIBRARY_FILE);
        let mut keys: Vec<Key> = self.blobs.keys().copied().collect();
        keys.sort();
        let mut spans = Vec::with_capacity(keys.len());
        let tmp = write_tmp(&path, WRITE_BUFFER, |out| {
            out.write_all(&pack::header())?;
            let mut at = pack::HEADER_LEN;
            for key in &keys {
                let bytes = self.blob(key).ok_or_else(|| std::io::Error::other("a saved shader could not be read"))?;
                pack::write_blob(out, key, bytes)?;
                spans.push(Span { at: at + BLOB_HEAD, len: bytes.len() });
                at += BLOB_HEAD + bytes.len();
            }
            Ok(())
        })?;
        let end = spans.last().map_or(pack::HEADER_LEN, |span| span.at + span.len);
        self.stored = None;
        let replaced = replace_tmp(&tmp, &path);
        self.stored = View::open(&path).ok();
        replaced?;
        self.spare.clear();
        self.read_back(&path, end, keys.into_iter().zip(spans))
    }

    // Checks library.pack has the expected length and marks the saved shaders as stored there.
    fn read_back(&mut self, path: &Path, end: usize, saved: impl Iterator<Item = (Key, Span)>) -> std::io::Result<()> {
        if self.stored.as_ref().map(|view| view.bytes().len()) != Some(end) {
            self.stored = None;
            return Err(std::io::Error::other(format!("{} could not be read back", path.display())));
        }
        for (key, span) in saved {
            self.blobs.insert(key, Blob::Stored(span));
        }
        Ok(())
    }
}

// Tells whether dead space in library.pack has passed a third of it, so it is written again.
fn compacts(end: usize, live: usize, adding: usize) -> bool {
    let dead = end.saturating_sub(pack::HEADER_LEN + live);
    dead * DEAD_PARTS > end + adding - pack::HEADER_LEN
}

// Returns the recorded packs to read, adding the shared pack when it is used.
fn recorded_files(use_shared: bool) -> &'static [&'static str] {
    match use_shared {
        true => &[RECORDING_FILE, SHARED_FILE],
        false => &[RECORDING_FILE],
    }
}

// Finds the shaders stored in library.pack, checking keys only for what lies past the noted length.
fn stored_blobs(bytes: &[u8], trusted: Option<usize>) -> HashMap<Key, Span> {
    let Ok((records, _)) = pack::parse_lenient(bytes) else {
        return HashMap::new();
    };
    let sound = |key: &Key, blob: &[u8], span: Span| {
        trusted.is_none_or(|len| span.at + span.len <= len) || key_of(blob) == *key
    };
    records
        .into_iter()
        .filter_map(|record| match record {
            Record::Blob { key, bytes: blob } => {
                let span = Span::within(bytes, blob);
                sound(&key, blob, span).then_some((key, span))
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests;
