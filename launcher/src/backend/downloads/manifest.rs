// ------------ Game Manifests ------------
// What a publisher says its game holds: files with their sources and checksums, folders, archives and patches.
// Also the file and chunk executors that fetch entries, and the Publisher trait every game implements.
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use futures::future::BoxFuture;
use md5::{Digest, Md5};
use parking_lot::Mutex;
use peebify_transfer::control::{FileEvent as Event, FileHooks as Hooks};
use peebify_transfer::files::SharedFile;
use peebify_transfer::part::with_suffix;
use peebify_transfer::{FileSpec, Sealed};
use serde_json::{json, Value};

use crate::backend::games::{bd2, bluepoch, dna, gf2, hypergryph, kuro, nte, sophon, yostar};
use crate::backend::library::game_manager::local_game_version_at;
use crate::backend::library::game_profiles::InstallMode;
use crate::backend::system::fs_util::{json_version, md5_hex, safe_join, write_all_at, CRC32_PREFIX, CRC64_PREFIX};
use crate::backend::system::host::App;
use super::engine::{combine_url, note_write, BeforeWrite, JobCore, JobKind, Preview};
use super::extract::Extracted;
use super::validator::{update_game_config_file, FileCheck, Record, Triage};

mod delta;

pub(in crate::backend) use delta::{Base, Delta, Patch, PatchFile, PatchJob, Patched, Patcher};
pub(super) use delta::PATCH_CANCELLED;

pub(in crate::backend) const MAX_CHUNK_BYTES: u64 = 64 << 20;

#[derive(Default)]
pub(in crate::backend) struct Manifest {
    pub(in crate::backend) version: String,
    pub(in crate::backend) entries: Vec<Entry>,
    pub(in crate::backend) dirs: Vec<Box<str>>,
    pub(in crate::backend) containers: Vec<Container>,
    pub(in crate::backend) mirrors: Vec<String>,
    pub(in crate::backend) groups: Vec<String>,
    pub(in crate::backend) listed: Vec<Entry>,
    pub(in crate::backend) deltas: Vec<Delta>,
}

impl Manifest {
    // Iterates every file to fetch, the plain entries first and then each container's parts.
    pub(super) fn files(&self) -> impl Iterator<Item = &Entry> {
        self.entries
            .iter()
            .chain(self.containers.iter().flat_map(|c| c.parts.iter()))
    }

    // Returns the files that end up in the install, the plain entries plus those listed inside archives.
    pub(super) fn installed(&self) -> Vec<Entry> {
        self.entries.iter().chain(&self.listed).cloned().collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Entry {
    pub(in crate::backend) path: Box<str>,
    pub(in crate::backend) size: u64,
    pub(in crate::backend) hash: Hash,
    pub(in crate::backend) source: Source,
    pub(in crate::backend) live: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Hash {
    None,
    Md5([u8; 16]),
    Crc32(u32),
    Crc64(u64),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Source {
    Url(Box<str>),
    Range { url: Box<str>, offset: u64 },
    Segments { object: Box<str>, parts: Arc<[Segment]> },
    Zip { url: Box<str>, size: u64, hash: Hash },
    Chunks { store: Arc<Store>, chunks: Arc<[Chunk]> },
    Member { packs: Arc<[Pack]>, at: Option<MemberLoc> },
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Pack {
    pub(in crate::backend) url: Box<str>,
    pub(in crate::backend) size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MemberLoc {
    pub(super) csize: u64,
    pub(super) header_start: u64,
    pub(super) method: u16,
    pub(super) flags: u16,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Segment {
    pub(in crate::backend) src: u64,
    pub(in crate::backend) dst: u64,
    pub(in crate::backend) size: u64,
    pub(in crate::backend) md5: [u8; 16],
}

#[derive(Debug, PartialEq)]
pub(crate) struct Store {
    pub(in crate::backend) prefix: Box<str>,
    pub(in crate::backend) compressed: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Chunk {
    pub(in crate::backend) name: Box<str>,
    pub(in crate::backend) md5: [u8; 16],
    pub(in crate::backend) offset: u64,
    pub(in crate::backend) compressed_size: u64,
    pub(in crate::backend) size: u64,
}

impl Store {
    // Returns the download URL of a chunk in this store.
    pub(super) fn url(&self, chunk: &Chunk) -> String {
        format!("{}/{}", self.prefix.trim_end_matches('/'), chunk.name)
    }
}

#[derive(Default)]
pub(in crate::backend) struct Container {
    pub(in crate::backend) parts: Vec<Entry>,
    pub(in crate::backend) unpack: Option<Arc<dyn Unpacker>>,
    pub(in crate::backend) room: u64,
}

pub(in crate::backend) trait Unpacker: Send + Sync {
    // Tells whether a downloaded file name is one of the packages this unpacker opens.
    fn is_package(&self, name: &str) -> bool;

    // Unpacks an archive into the install, only the wanted files when a set is given, and lists what it wrote.
    fn unpack<'a>(
        &'a self,
        job: &'a Arc<JobCore>,
        dir: &'a Path,
        archive: &'a Path,
        wanted: Option<&'a HashSet<String>>,
    ) -> BoxFuture<'a, Result<Unpacked, String>>;
}

pub(in crate::backend) struct Unpacked {
    pub(in crate::backend) written: Extracted,
    pub(in crate::backend) files: Vec<Entry>,
}

impl Hash {
    // Reads a checksum from text as crc64, crc32 or md5, giving no checksum when it is none of them.
    pub(in crate::backend) fn parse(text: &str) -> Self {
        let text = text.trim();
        if let Some(value) = text.strip_prefix(CRC64_PREFIX) {
            return value.parse().map_or(Self::None, Self::Crc64);
        }
        if let Some(value) = text.strip_prefix(CRC32_PREFIX) {
            return value.parse().map_or(Self::None, Self::Crc32);
        }
        let mut md5 = [0u8; 16];
        match hex::decode_to_slice(text, &mut md5) {
            Ok(()) => Self::Md5(md5),
            Err(_) => Self::None,
        }
    }

    // Writes the checksum back as text in the form the parser reads, empty when there is none.
    pub(in crate::backend) fn expected(&self) -> String {
        match self {
            Self::None => String::new(),
            Self::Md5(md5) => hex::encode(md5),
            Self::Crc32(value) => format!("{CRC32_PREFIX}{value}"),
            Self::Crc64(value) => format!("{CRC64_PREFIX}{value}"),
        }
    }
}

impl Entry {
    // Makes an entry fetched from a plain URL.
    pub(in crate::backend) fn new(path: impl Into<Box<str>>, size: u64, hash: Hash, url: impl Into<Box<str>>) -> Self {
        Self {
            path: path.into(),
            size,
            hash,
            source: Source::Url(url.into()),
            live: false,
        }
    }

    // Marks the entry as live, so the file may change on the server while it is fetched.
    pub(in crate::backend) fn live(mut self) -> Self {
        self.live = true;
        self
    }

    // Returns the URL the entry downloads from, or an empty string for chunk and archive member entries.
    pub(in crate::backend) fn url(&self) -> &str {
        match &self.source {
            Source::Url(url) | Source::Range { url, .. } | Source::Zip { url, .. } => url,
            Source::Segments { object, .. } => object,
            Source::Chunks { .. } | Source::Member { .. } => "",
        }
    }

    // Tells whether the entry comes from a chunk store.
    pub(super) fn chunked(&self) -> bool {
        matches!(self.source, Source::Chunks { .. })
    }

    // Tells whether the entry is written in place, piece by piece, rather than as one stream.
    pub(super) fn in_place(&self) -> bool {
        matches!(self.source, Source::Chunks { .. } | Source::Segments { .. })
    }

    // Returns how many bytes fetching the entry downloads, which is the compressed size where there is one.
    pub(in crate::backend) fn fetch_size(&self) -> u64 {
        match &self.source {
            Source::Url(_) | Source::Range { .. } => self.size,
            Source::Zip { size, .. } => *size,
            Source::Segments { parts, .. } => parts.iter().map(|p| p.size).sum(),
            Source::Chunks { chunks, .. } => chunks.iter().map(|c| c.compressed_size).sum(),
            Source::Member { at, .. } => at.map_or(self.size, |at| at.csize),
        }
    }

    // Turns the entry into a member of the given archive packs, to be located later.
    pub(in crate::backend) fn member_of(self, packs: &Arc<[Pack]>) -> Self {
        Self { source: Source::Member { packs: Arc::clone(packs), at: None }, ..self }
    }

    // Reads an entry from a file list item, using its own URL first and else joining the base and path.
    pub(in crate::backend) fn from_json(value: &Value, base: &str) -> Self {
        let dest = value.get("dest").and_then(Value::as_str).unwrap_or("");
        let url = match value.get("fullUrl").and_then(Value::as_str).filter(|u| !u.is_empty()) {
            Some(url) => url.to_string(),
            None if base.is_empty() => String::new(),
            None => combine_url(base, dest),
        };
        let md5 = value.get("md5").and_then(Value::as_str).unwrap_or("");
        Self::new(dest, json_u64(value.get("size")).unwrap_or(0), Hash::parse(md5), url)
    }

    // Writes the entry as a file list item, with the size as text and no URL when it has none.
    pub(super) fn to_json(&self) -> Value {
        json!({
            "dest": &*self.path,
            "size": self.size.to_string(),
            "md5": self.hash.expected(),
            "fullUrl": Some(self.url()).filter(|u| !u.is_empty()),
        })
    }
}

// Reads a number that a feed may send as either a string or a number.
pub(in crate::backend) fn json_u64(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::String(s) => s.trim().parse().ok(),
        Value::Number(n) => n.as_u64(),
        _ => None,
    }
}

// Returns the origin of the first part that has a URL, or an empty list.
pub(in crate::backend) fn origin_of(parts: &[Entry]) -> Vec<String> {
    parts.iter().find_map(|p| super::engine::url_origin(p.url())).into_iter().collect()
}

// Creates the manifest's empty folders under the install, skipping any path that escapes it.
pub(super) fn make_dirs(dir: &Path, dirs: &[Box<str>]) {
    for folder in dirs {
        match safe_join(dir, folder) {
            Ok(path) => {
                let _ = std::fs::create_dir_all(path);
            }
            Err(e) => log::warn!("Skipping a folder from the manifest: {e}"),
        }
    }
}

// ------------ File Executor ------------
// Entries from a URL, pieces of a shared object and zips go to the transfer core as files. Pieces are written straight
// into their file, which carries a marker until every piece is in; a zip is fetched beside its file, then unpacked.

pub(super) struct Specs {
    files: Vec<FileSpec>,
    zips: Vec<(PathBuf, Box<str>)>,
    empty: Vec<(Box<str>, u64)>,
}

// Turns URL, range, piece and zip entries into transfer specs, setting aside files with no pieces.
pub(super) fn file_specs(dir: &Path, files: &[Entry], before_write: &BeforeWrite) -> Result<Specs, String> {
    let mut specs = Specs { files: Vec::new(), zips: Vec::new(), empty: Vec::new() };
    for entry in files {
        let (id, path) = (entry.path.to_string(), safe_join(dir, &entry.path)?);
        let spec = FileSpec { id: id.clone(), path: path.clone(), size: entry.size, ..Default::default() };
        match &entry.source {
            Source::Url(url) => {
                let (md5, url, live) = (entry.hash.expected(), url.to_string(), entry.live);
                specs.files.push(FileSpec { md5, url, live, ..spec });
            }
            Source::Range { url, offset } => {
                let (md5, url) = (entry.hash.expected(), url.to_string());
                specs.files.push(FileSpec { md5, url, source_offset: *offset, ..spec });
            }
            Source::Zip { url, size, hash } => {
                let zip = with_suffix(&path, ".peebify-zip");
                specs.files.push(FileSpec { path: zip.clone(), size: *size, md5: hash.expected(), url: url.to_string(), ..spec });
                specs.zips.push((zip, entry.path.clone()));
            }
            Source::Segments { object, parts } => {
                let parts: Vec<&Segment> = parts.iter().filter(|p| p.size > 0).collect();
                if parts.is_empty() {
                    specs.empty.push((entry.path.clone(), entry.size));
                    continue;
                }
                let file = SharedFile::new(id, path, entry.size, parts.len(), Some(pending_marker(&spec.path)), before_write.clone());
                for part in parts {
                    specs.files.push(FileSpec {
                        id: spec.id.clone(),
                        path: spec.path.clone(),
                        size: part.size,
                        md5: hex::encode(part.md5),
                        url: object.to_string(),
                        source_offset: part.src,
                        target: peebify_transfer::files::Target::InPlace(Arc::clone(&file), part.dst),
                        ..Default::default()
                    });
                }
            }
            Source::Chunks { .. } | Source::Member { .. } => return Err(format!("{} is not fetched as a file", entry.path)),
        }
    }
    Ok(specs)
}

// Fetches the entries through the file, archive member and chunk executors, each with its own kind.
pub(super) async fn fetch_entries(
    dir: &Path,
    files: &[Entry],
    job: Arc<dyn peebify_transfer::JobHooks>,
    hooks: Arc<dyn Hooks>,
    before_write: BeforeWrite,
) -> Result<Sealed, String> {
    let (chunked, rest): (Vec<Entry>, Vec<Entry>) = files.iter().cloned().partition(Entry::chunked);
    let (members, rest): (Vec<Entry>, Vec<Entry>) = rest.into_iter().partition(|f| matches!(f.source, Source::Member { .. }));
    let mut sealed = Sealed::nothing_written();
    if !rest.is_empty() {
        sealed = fetch_files(dir, &rest, Arc::clone(&job), before_write.clone()).await?;
    }
    if !members.is_empty() {
        sealed = super::members::fetch_members(dir, &members, Arc::clone(&job), before_write.clone()).await?;
    }
    if !chunked.is_empty() {
        sealed = fetch_chunked(dir, &chunked, job, hooks, before_write).await?;
    }
    Ok(sealed)
}

// Downloads file entries, creates the empty ones, unpacks fetched zips and seals what was written.
async fn fetch_files(
    dir: &Path,
    files: &[Entry],
    job: Arc<dyn peebify_transfer::JobHooks>,
    before_write: BeforeWrite,
) -> Result<Sealed, String> {
    let specs = file_specs(dir, files, &before_write)?;
    for (path, size) in &specs.empty {
        note_write(&before_write);
        open_asset_file(dir, path, *size)?;
    }
    let ledger = peebify_transfer::Ledger::new(before_write);
    let report = peebify_transfer::download_files(
        &crate::backend::system::http::shared_transfer(),
        Arc::clone(&job),
        &ledger,
        specs.files,
    )
    .await?;
    log::info!(
        "Transferred {} file(s), {:.2} GB ({} range split(s), {:.2} GB hashed by reading back).",
        report.files,
        report.bytes as f64 / f64::from(1u32 << 30),
        report.splits,
        report.read_back as f64 / f64::from(1u32 << 30)
    );
    for (zip, name) in specs.zips {
        if job.gate().is_cancelled() {
            return Err("Download aborted by user.".to_string());
        }
        let (dir, ledger, job) = (dir.to_path_buf(), Arc::clone(&ledger), Arc::clone(&job));
        crate::backend::system::host::spawn_blocking(move || {
            let unpacked = super::members::extract_member(&zip, &name, &dir, job.gate(), &ledger);
            let _ = std::fs::remove_file(&zip);
            unpacked
        })
        .await
        .map_err(|e| format!("unpack task panicked: {e}"))??;
    }
    ledger.seal().await
}

// Returns the marker path that shows a pieced file is not finished yet.
fn pending_marker(path: &Path) -> PathBuf {
    with_suffix(path, ".peebify-pending")
}

// Checks a pieced file and returns the entry narrowed to the pieces that fail, or nothing when whole.
pub(super) fn scan_segments(
    path: &Path,
    entry: &Entry,
    quick: bool,
    scratch: &mut Vec<u8>,
    cancelled: &AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> Result<Option<(Entry, FileCheck)>, String> {
    let Source::Segments { object, parts } = &entry.source else {
        return Err(format!("{} has no pieces to check", entry.path));
    };
    let whole = |check| Ok(Some((entry.clone(), check)));
    let marker = pending_marker(path);
    let interrupted = marker.exists();
    let Ok(meta) = std::fs::metadata(path) else {
        return whole(FileCheck::Missing);
    };
    if !meta.is_file() || quick && !interrupted && meta.len() != entry.size {
        return whole(FileCheck::SizeMismatch);
    }
    if quick && !interrupted {
        return Ok(None);
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return whole(FileCheck::Unreadable);
    };
    scratch.resize(scratch.len().max(1 << 20), 0);
    let mut broken: Vec<Segment> = Vec::new();
    for part in parts.iter() {
        if cancelled.load(Ordering::SeqCst) {
            return Err("Validation cancelled".to_string());
        }
        if part.dst.saturating_add(part.size) > meta.len() {
            broken.push(*part);
            continue;
        }
        let mut hasher = Md5::new();
        let mut left = part.size;
        let read = file.seek(SeekFrom::Start(part.dst)).and_then(|_| {
            while left > 0 {
                let want = (scratch.len() as u64).min(left) as usize;
                file.read_exact(&mut scratch[..want])?;
                hasher.update(&scratch[..want]);
                on_progress(want as u64);
                left -= want as u64;
            }
            Ok(())
        });
        if read.is_err() {
            return whole(FileCheck::Unreadable);
        }
        if <[u8; 16]>::from(hasher.finalize()) != part.md5 {
            broken.push(*part);
        }
    }
    if broken.is_empty() && meta.len() != entry.size {
        match parts.last() {
            Some(last) => broken.push(*last),
            None => return whole(FileCheck::SizeMismatch),
        }
    }
    if broken.is_empty() {
        if interrupted {
            let _ = std::fs::remove_file(marker);
        }
        return Ok(None);
    }
    let source = Source::Segments { object: object.clone(), parts: broken.into() };
    Ok(Some((Entry { source, ..entry.clone() }, FileCheck::HashMismatch)))
}

// ------------ Chunk Executor ------------
// Entries that come from a chunk store are checked chunk by chunk, so only the chunks that fail come again. A chunk
// several files share is fetched once and written into each of them, in place.

// Checks a chunked file and returns the entry narrowed to the chunks that fail, or nothing when whole.
pub(super) fn scan_chunks(
    path: &Path,
    entry: &Entry,
    scratch: &mut Vec<u8>,
    cancelled: &AtomicBool,
    mut on_progress: impl FnMut(u64),
) -> Result<Option<(Entry, FileCheck)>, String> {
    let Source::Chunks { store, chunks } = &entry.source else {
        return Err(format!("{} has no chunks to check", entry.path));
    };
    let whole = |check| Ok(Some((entry.clone(), check)));
    let Ok(meta) = std::fs::metadata(path) else {
        return whole(FileCheck::Missing);
    };
    if !meta.is_file() || meta.len() != entry.size {
        return whole(FileCheck::SizeMismatch);
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return whole(FileCheck::Unreadable);
    };
    let largest = chunks.iter().map(|c| usize::try_from(c.size).unwrap_or(usize::MAX)).max().unwrap_or(0);
    if scratch.len() < largest {
        scratch.resize(largest, 0);
    }
    let mut missing = Vec::new();
    for chunk in chunks.iter() {
        if cancelled.load(Ordering::SeqCst) {
            return Err("Validation cancelled".to_string());
        }
        let want = usize::try_from(chunk.size).unwrap_or(usize::MAX);
        let ok = file
            .seek(SeekFrom::Start(chunk.offset))
            .and_then(|_| file.read_exact(&mut scratch[..want]))
            .is_ok()
            && md5_hex(&scratch[..want]) == hex::encode(chunk.md5);
        if !ok {
            missing.push(chunk.clone());
        }
        on_progress(chunk.size);
    }
    if missing.is_empty() {
        return Ok(None);
    }
    let source = Source::Chunks { store: Arc::clone(store), chunks: missing.into() };
    Ok(Some((Entry { source, ..entry.clone() }, FileCheck::HashMismatch)))
}

// Opens or creates a file under the install at its full size without truncating what is there.
fn open_asset_file(install_dir: &Path, name: &str, size: u64) -> Result<(PathBuf, std::fs::File), String> {
    let path = safe_join(install_dir, name)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_dir(&path);
    }
    let file = crate::backend::system::fs_util::retry_while_locked(|| {
        std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
    })
    .map_err(|e| crate::backend::system::fs_util::fmt_io(&format!("Could not open {}", path.display()), &e))?;
    file.set_len(size).map_err(|e| {
        crate::backend::system::fs_util::explain_disk_full(
            &path,
            size,
            format!("Could not size {}: {e}", path.display()),
        )
    })?;
    Ok((path, file))
}

struct Target {
    path: Box<str>,
    size: u64,
    missing: usize,
}

struct OpenAsset {
    file: Arc<std::fs::File>,
    path: PathBuf,
    remaining: AtomicUsize,
}

struct AssetFiles {
    open: Mutex<HashMap<usize, Arc<OpenAsset>>>,
    before_write: BeforeWrite,
}

impl AssetFiles {
    // Starts an empty set of open asset files.
    fn new(before_write: BeforeWrite) -> Self {
        Self {
            open: Mutex::new(HashMap::new()),
            before_write,
        }
    }

    // Returns the open handle for a target file, opening and sizing it on first use.
    fn acquire(&self, install_dir: &Path, target: &Target, index: usize) -> Result<Arc<OpenAsset>, String> {
        if let Some(existing) = self.open.lock().get(&index) {
            return Ok(Arc::clone(existing));
        }
        note_write(&self.before_write);
        let (path, file) = open_asset_file(install_dir, &target.path, target.size)?;
        let mut open = self.open.lock();
        if let Some(existing) = open.get(&index) {
            return Ok(Arc::clone(existing));
        }
        let handle = Arc::new(OpenAsset {
            file: Arc::new(file),
            path,
            remaining: AtomicUsize::new(target.missing),
        });
        open.insert(index, Arc::clone(&handle));
        Ok(handle)
    }

    // Takes the target's handle out of the open set once its last chunk is written.
    fn release(&self, index: usize) -> Option<Arc<OpenAsset>> {
        self.open.lock().remove(&index)
    }
}

struct JobTarget {
    target_idx: usize,
    offset: u64,
    compressed_size: u64,
}

struct ChunkJob {
    name: Arc<str>,
    compressed: bool,
    md5: [u8; 16],
    size: u64,
    targets: Vec<JobTarget>,
}

// Plans the chunk fetches so a chunk shared by several files is downloaded only once.
fn build_chunk_jobs(files: &[Entry]) -> (Vec<Target>, Vec<ChunkJob>, Vec<peebify_transfer::ChunkSpec>) {
    let mut targets: Vec<Target> = Vec::new();
    let mut jobs: Vec<ChunkJob> = Vec::new();
    let mut specs: Vec<peebify_transfer::ChunkSpec> = Vec::new();
    let mut by_content: HashMap<([u8; 16], u64), usize> = HashMap::new();

    for file in files {
        let Source::Chunks { store, chunks } = &file.source else {
            continue;
        };
        let target_idx = targets.len();
        for chunk in chunks.iter() {
            let target = JobTarget {
                target_idx,
                offset: chunk.offset,
                compressed_size: chunk.compressed_size,
            };
            match by_content.entry((chunk.md5, chunk.size)) {
                std::collections::hash_map::Entry::Occupied(slot) => {
                    jobs[*slot.get()].targets.push(target);
                }
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(jobs.len());
                    let name: Arc<str> = Arc::from(&*chunk.name);
                    specs.push(peebify_transfer::ChunkSpec {
                        id: Arc::clone(&name),
                        url: store.url(chunk),
                        size_hint: chunk.compressed_size,
                    });
                    jobs.push(ChunkJob {
                        name,
                        compressed: store.compressed,
                        md5: chunk.md5,
                        size: chunk.size,
                        targets: vec![target],
                    });
                }
            }
        }
        targets.push(Target {
            path: file.path.clone(),
            size: file.size,
            missing: chunks.len(),
        });
    }
    (targets, jobs, specs)
}

// Decompresses a fetched chunk when needed and checks its size and md5, failing on a damaged copy.
fn decode_chunk<'a>(job: &ChunkJob, raw: &'a [u8]) -> Result<std::borrow::Cow<'a, [u8]>, String> {
    let bytes: std::borrow::Cow<[u8]> = if job.compressed {
        let capacity = usize::try_from(job.size)
            .map_err(|_| format!("chunk {} size {} does not fit in memory", job.name, job.size))?;
        std::borrow::Cow::Owned(
            zstd::bulk::decompress(raw, capacity).map_err(|e| format!("chunk {} is not valid zstd: {e}", job.name))?,
        )
    } else {
        std::borrow::Cow::Borrowed(raw)
    };
    if bytes.len() as u64 != job.size {
        return Err(format!(
            "chunk {} decompressed to {} bytes, expected {}",
            job.name,
            bytes.len(),
            job.size
        ));
    }
    let got = md5_hex(&bytes);
    if got != hex::encode(job.md5) {
        return Err(format!(
            "chunk {} failed verification (got {got}, expected {})",
            job.name,
            hex::encode(job.md5)
        ));
    }
    Ok(bytes)
}

struct ChunkWriter {
    install_dir: PathBuf,
    jobs: Vec<ChunkJob>,
    targets: Vec<Target>,
    files: AssetFiles,
    hooks: Arc<dyn Hooks>,
    ledger: Arc<peebify_transfer::Ledger>,
}

impl peebify_transfer::ChunkSink for ChunkWriter {
    // Writes a fetched chunk into every file that holds it and hands finished files to the ledger.
    fn accept(&self, index: usize, raw: bytes::Bytes) -> Result<(), peebify_transfer::ChunkError> {
        use peebify_transfer::ChunkError;
        let job = &self.jobs[index];
        let bytes = decode_chunk(job, &raw).map_err(ChunkError::Corrupt)?;
        for t in &job.targets {
            let Some(target) = self.targets.get(t.target_idx) else {
                continue;
            };
            let open = self
                .files
                .acquire(&self.install_dir, target, t.target_idx)
                .map_err(ChunkError::Fatal)?;
            write_all_at(&open.file, &bytes, t.offset)
                .map_err(|e| ChunkError::Fatal(crate::backend::system::fs_util::fmt_io("Write error", &e)))?;
            let previous = open.remaining.fetch_sub(1, Ordering::SeqCst);
            self.hooks.event(Event::Written { delta: bytes.len() as u64 });
            self.hooks.event(Event::Bytes {
                path: &target.path,
                delta: t.compressed_size,
            });
            if previous <= 1 {
                if let Some(done) = self.files.release(t.target_idx) {
                    self.ledger.complete_in_place(Arc::clone(&done.file), done.path.clone());
                }
                self.hooks.event(Event::FileDone { path: &target.path });
            }
        }
        Ok(())
    }
}

// Downloads chunked entries into their files in place and creates the ones that have no chunks.
pub(super) async fn fetch_chunked(
    install_dir: &Path,
    files: &[Entry],
    job: Arc<dyn peebify_transfer::JobHooks>,
    hooks: Arc<dyn Hooks>,
    before_write: BeforeWrite,
) -> Result<Sealed, String> {
    let empty: Vec<(Box<str>, u64)> = files
        .iter()
        .filter(|f| matches!(&f.source, Source::Chunks { chunks, .. } if chunks.is_empty()))
        .map(|f| (f.path.clone(), f.size))
        .collect();
    if !empty.is_empty() {
        let install_dir = install_dir.to_path_buf();
        let hooks = Arc::clone(&hooks);
        let before_write = before_write.clone();
        crate::backend::system::host::spawn_blocking(move || -> Result<(), String> {
            for (path, size) in empty {
                if hooks.is_cancelled() {
                    return Err("Operation cancelled by user.".to_string());
                }
                note_write(&before_write);
                open_asset_file(&install_dir, &path, size)?;
                hooks.event(Event::FileDone { path: &path });
            }
            Ok(())
        })
        .await
        .map_err(|e| format!("file setup task failed: {e}"))??;
    }

    let (targets, jobs, specs) = build_chunk_jobs(files);
    if jobs.is_empty() {
        return Ok(Sealed::nothing_written());
    }
    let unique = jobs.len();
    let occurrences: usize = jobs.iter().map(|j| j.targets.len()).sum();
    if occurrences > unique {
        log::info!(
            "{unique} unique chunks cover {occurrences} chunk slots, so {} duplicate downloads are skipped.",
            occurrences - unique
        );
    }

    let ledger = peebify_transfer::Ledger::new(None);
    let writer = Arc::new(ChunkWriter {
        install_dir: install_dir.to_path_buf(),
        jobs,
        targets,
        files: AssetFiles::new(before_write),
        hooks,
        ledger: Arc::clone(&ledger),
    });
    let (report, sealed) = peebify_transfer::fetch_chunks(
        &crate::backend::system::http::shared_transfer(),
        job,
        &ledger,
        specs,
        writer as Arc<dyn peebify_transfer::ChunkSink>,
        MAX_CHUNK_BYTES,
    )
    .await?;
    log::info!(
        "Fetched {} chunk(s), {:.2} GB, {} fetched again after a damaged copy.",
        report.chunks,
        report.bytes as f64 / f64::from(1u32 << 30),
        report.refetched
    );
    Ok(sealed)
}

// ------------ Publishers ------------
// What each game supplies around a reconcile: manifest, version lookups, install preview, repair and leftovers.
// Adding a game adds a publisher, never a branch in the engine.
pub(in crate::backend) struct Cx<'a> {
    pub(in crate::backend) app: &'a App,
    pub(in crate::backend) profile: &'static Value,
    pub(in crate::backend) dir: &'a Path,
    pub(in crate::backend) purpose: JobKind,
    pub(in crate::backend) job: Arc<dyn peebify_transfer::JobHooks>,
}

pub(in crate::backend) struct Before {
    pub(in crate::backend) version: Option<String>,
    pub(in crate::backend) record: Record,
}

#[derive(Default)]
pub(in crate::backend) struct Leftovers {
    pub(in crate::backend) files: Vec<Leftover>,
    pub(in crate::backend) dirs: Vec<Box<str>>,
    pub(in crate::backend) keep: Vec<Box<str>>,
    pub(in crate::backend) owned: Vec<Box<str>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::backend) struct Leftover {
    pub(in crate::backend) path: Box<str>,
    pub(in crate::backend) size: Option<u64>,
}

impl Leftover {
    // Makes a leftover whose size is not known.
    pub(in crate::backend) fn new(path: impl Into<Box<str>>) -> Self {
        Self { path: path.into(), size: None }
    }

    // Makes a leftover with a known size.
    pub(in crate::backend) fn sized(path: impl Into<Box<str>>, size: u64) -> Self {
        Self { path: path.into(), size: Some(size) }
    }
}

#[derive(Default)]
pub(in crate::backend) struct Policy {
    pub(in crate::backend) latest: bool,
    pub(in crate::backend) checksums: bool,
    pub(in crate::backend) records: bool,
    pub(in crate::backend) nested: bool,
}

pub(in crate::backend) trait Publisher: Send + Sync {
    // Builds the manifest of what the game should hold for this job.
    fn manifest<'a>(&'a self, cx: &'a Cx<'a>) -> BoxFuture<'a, Result<Manifest, String>>;

    // Looks up the game's latest version info, skipping any cache when fresh is asked for.
    fn latest<'a>(&'a self, profile: &'a Value, fresh: bool) -> BoxFuture<'a, Result<Value, String>>;

    // Returns the install preview with its download and install sizes, for the chosen quality if any.
    fn preview<'a>(&'a self, profile: &'a Value, quality: Option<&'a str>) -> BoxFuture<'a, Result<Preview, String>>;

    // Returns the disk room an install needs and a safety factor, by default the larger of the two sizes.
    fn write_space(&self, download: u64, install: u64) -> (u64, f64) {
        (download.max(install), 1.0)
    }

    // Reads the version installed in the folder, by default from the launcher's local version file.
    fn installed_version(&self, dir: &Path) -> Option<String> {
        local_game_version_at(dir)
    }

    // Tells whether an update is still pending beyond the version number, by default never.
    fn update_pending(&self, _latest: &Value, _dir: &Path) -> bool {
        false
    }

    // Returns how the game repairs and checks its files, by default with every option off.
    fn policy(&self, _dir: &Path) -> Policy {
        Policy::default()
    }

    // Sorts the files into those that need checking and those the install record vouches for.
    fn triage(&self, dir: &Path, files: &[Entry]) -> Triage {
        Record::load(dir).triage(dir, files)
    }

    // Runs the game's steps after the files are sealed, by default writing its config file.
    fn after_seal<'a>(
        &'a self,
        _job: &'a Arc<JobCore>,
        dir: &'a Path,
        manifest: &'a Manifest,
        sealed: &'a Sealed,
    ) -> BoxFuture<'a, Result<bool, String>> {
        Box::pin(async move { update_game_config_file(sealed, dir, &manifest.version).map(|()| true) })
    }

    // Names the old files only this game knows to remove after a reconcile, by default none.
    fn leftovers<'a>(&'a self, _cx: &'a Cx<'a>, _manifest: &'a Manifest, _before: &'a Before) -> BoxFuture<'a, Leftovers> {
        Box::pin(async { Leftovers::default() })
    }

    // Returns the files of the previous build, by default an empty list.
    fn previous_files<'a>(&'a self, _cx: &'a Cx<'a>, _before: &'a Before) -> BoxFuture<'a, Result<Vec<Entry>, String>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    // Returns the game's own repair when it has one, or nothing to use the engine's repair.
    fn repair<'a>(&'a self, _job: &'a Arc<JobCore>, _dir: &'a Path, _start_ms: i64) -> Option<BoxFuture<'a, Result<(), String>>> {
        None
    }

    // Returns the game's variant name, such as its region, or nothing when it has none.
    fn variant(&self, _app: &App, _profile: &Value) -> Option<String> {
        None
    }

    // Reads the latest version from the feed's version field.
    fn latest_version(&self, latest: &Value) -> Option<String> {
        latest.get("version").and_then(json_version)
    }

    // Tells why the game may not be launched from this folder, by default never refusing.
    fn launch_refusal(&self, _app: &App, _profile: &Value, _root: &Path, _via_steam: bool) -> Option<String> {
        None
    }

    // Returns the extra launch arguments the game needs, by default none.
    fn launch_args(&self, _app: &App, _profile: &Value, _root: &Path) -> Vec<String> {
        Vec::new()
    }

    // Forgets any pending work only this game tracks, by default nothing.
    fn forget_pending(&self, _app: &App, _profile_id: &str) {}

    // Tells whether the game keeps a local file index that a repair must write too.
    fn keeps_local_index(&self) -> bool {
        false
    }
}

// Returns the publisher for the game's install mode, the default one when the mode is unknown.
pub(in crate::backend) fn publisher(profile: &Value) -> Arc<dyn Publisher> {
    match InstallMode::of(profile) {
        InstallMode::Default | InstallMode::Unknown => Arc::new(kuro::Kuro::default()),
        InstallMode::Yostar => Arc::new(yostar::Yostar),
        InstallMode::Gf2 => Arc::new(gf2::Gf2),
        InstallMode::Bluepoch => Arc::new(bluepoch::Bluepoch),
        InstallMode::Hypergryph => Arc::new(hypergryph::Hypergryph),
        InstallMode::Sophon => Arc::new(sophon::Sophon),
        InstallMode::Netease => Arc::new(nte::Nte),
        InstallMode::Bd2 => Arc::new(bd2::Bd2::default()),
        InstallMode::Dna => Arc::new(dna::Dna),
    }
}

// ------------ Tests ------------
// Checksum parsing, file list entries, and the file, segment and chunk executors.
#[cfg(test)]
mod tests;
