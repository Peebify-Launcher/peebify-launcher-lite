// ------------ Driver Shader Cache ------------
// Which driver cache files belong to which game, per vendor: names, keys, what a compile added and a game's size.
// Also tells whether the driver trimmed or lost a game's files, and whether a game keeps a shader cache of its own.

use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use peebify_helpers::shaders::nvapi::Limit;
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

use crate::backend::library::game_profiles::{self};
use crate::backend::system::host;
use super::ShaderService;
use super::d3dsdisk;
use super::gpu::{self, Caps, Gpu, Vendor};
use super::kept;
use super::queue::Trigger;
use super::status::{game_dir, load_state, GameState, Unsupported};
use super::unity::local_low;

mod amd_key;
pub(super) use amd_key::{fills, note_profile_key, warm_name, GameKey};
#[cfg(test)]
pub(in crate::backend::shaders) use amd_key::name_key;

const NVPH_NAME_LEN: usize = 21;
const INTEL_NAME_LEN: usize = 64;
const NVPH_SUFFIX: &[u8] = b".nvph";
const NVPH_MAGIC: &[u8] = b"nvph";
const MAX_HEX_DIGITS: usize = 16;
const MAX_SLOT_DIGITS: usize = 10;
const MAX_DEPTH: usize = 8;
pub(super) const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
const LISTING_FRESH: Duration = Duration::from_secs(30);
pub(super) const TRIMMED_SHARE: f64 = 0.25;
const FULL_TENTHS: u128 = 9;
const COPY_SLACK_MS: i64 = 2_000;
const OWN_CACHE_MARK: &str = "d3ddriverbytecodeblob";
const OWN_CACHE_DEPTH: usize = 3;

// Locks the mutex, carrying on with its data even when another thread panicked holding it.
fn locked<T>(slot: &Mutex<T>) -> MutexGuard<'_, T> {
    slot.lock().unwrap_or_else(|p| p.into_inner())
}

// ------------ Cache Folders ------------
// NVIDIA keeps both APIs in DXCache (older drivers' LocalLow one when it holds the newest file), AMD D3D12 in DxcCache
// (the first, holding its cap) and D3D11 in DxCache, Intel both in LocalLow's ShaderCache. A junction is followed.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Folder {
    Nvidia,
    AmdD3d12,
    AmdD3d11,
    Intel,
}

impl Folder {
    // Returns the folder on disk this cache folder lives in, or nothing when the profile path is unknown.
    pub(super) fn path(self) -> Option<PathBuf> {
        let local = || std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        Some(match self {
            Folder::Nvidia => nvidia_dir()?.0,
            Folder::AmdD3d12 => local()?.join("AMD").join("DxcCache"),
            Folder::AmdD3d11 => local()?.join("AMD").join("DxCache"),
            Folder::Intel => local_low()?.join("Intel").join("ShaderCache"),
        })
    }

    // Returns the game key a cache file name in this folder stands for, or nothing for other files.
    pub(super) fn key(self, name: &str) -> Option<String> {
        match self {
            Folder::Nvidia => nvidia_key(name).or_else(|| nvidia_dir().filter(|(_, old)| *old).and(legacy_key(name))),
            Folder::AmdD3d12 => amd_key(name, true),
            Folder::AmdD3d11 => amd_key(name, false),
            Folder::Intel => intel_key(name),
        }
    }

    // Tells whether this folder holds NVIDIA's nvph files, whose header gives the bytes in use.
    fn nvph(self) -> bool {
        self == Folder::Nvidia
    }

    // Tells whether this folder's files can only be compared by size, as on Intel.
    fn sized_only(self) -> bool {
        self == Folder::Intel
    }
}

// Returns the cache folder a vendor's driver uses for a graphics API, or nothing for other vendors.
pub(super) fn folder(vendor: Vendor, api: &str) -> Option<Folder> {
    match vendor {
        Vendor::Nvidia => Some(Folder::Nvidia),
        Vendor::Amd if api == "dx11" => Some(Folder::AmdD3d11),
        Vendor::Amd => Some(Folder::AmdD3d12),
        Vendor::Intel => Some(Folder::Intel),
        Vendor::Other => None,
    }
}

// Returns every cache folder a vendor uses, the one holding the cap first.
fn folders(vendor: Vendor) -> &'static [Folder] {
    match vendor {
        Vendor::Nvidia => &[Folder::Nvidia],
        Vendor::Amd => &[Folder::AmdD3d12, Folder::AmdD3d11],
        Vendor::Intel => &[Folder::Intel],
        Vendor::Other => &[],
    }
}

static NVIDIA_DIR: OnceLock<Option<(PathBuf, bool)>> = OnceLock::new();

// Returns NVIDIA's cache folder and whether it is the older drivers' one, worked out once per run.
fn nvidia_dir() -> Option<(PathBuf, bool)> {
    let pick = || {
        let current = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("NVIDIA").join("DXCache");
        Some(pick_nvidia(current, local_low().map(|low| low.join("NVIDIA").join("PerDriverVersion").join("DXCache"))))
    };
    NVIDIA_DIR.get_or_init(pick).clone()
}

// Returns the newest last write time of any file under a folder, links skipped, to a set depth.
fn newest(dir: &Path, depth: usize) -> Option<SystemTime> {
    let mut found = None;
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            continue;
        }
        let time = match meta.is_dir() {
            true if depth > 0 => newest(&entry.path(), depth - 1),
            true => None,
            false => meta.modified().ok(),
        };
        found = found.max(time);
    }
    found
}

// Picks the older drivers' NVIDIA folder only when it holds a newer file than the current one.
pub(super) fn pick_nvidia(current: PathBuf, legacy: Option<PathBuf>) -> (PathBuf, bool) {
    match legacy {
        Some(legacy) if newest(&legacy, MAX_DEPTH) > newest(&current, MAX_DEPTH) => (legacy, true),
        _ => (current, false),
    }
}

// Returns the main cache folder of a vendor, the one holding the cap.
pub(super) fn cache_dir(vendor: Vendor) -> Option<PathBuf> {
    folders(vendor).first()?.path()
}

// Tells whether a folder exists and its path resolves, so a broken junction counts as unreadable.
pub(super) fn readable(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok() && std::fs::canonicalize(dir).is_ok()
}

// Tells whether a folder entry exists but points nowhere, as with a junction to a missing target.
pub(super) fn link_missing(dir: &Path) -> bool {
    std::fs::symlink_metadata(dir).is_ok() && !readable(dir)
}

// Returns the first of a vendor's cache folders that is a link to a missing target.
pub(super) fn missing_link(vendor: Vendor) -> Option<PathBuf> {
    folders(vendor).iter().filter_map(|folder| folder.path()).find(|dir| link_missing(dir))
}

// Tells why a compile can't fill the cache, when its folder is unreachable or the driver's cache is off.
pub(super) fn cache_block(caps: Caps, limit: Option<Limit>, unreachable: bool) -> Result<(), Unsupported> {
    if unreachable {
        return Err(Unsupported::CacheMissing);
    }
    match limit {
        Some(limit) if caps.cache_limit_settable && limit.off() => Err(Unsupported::CacheOff),
        _ => Ok(()),
    }
}

// Checks the vendor's cache folders and cache limit and tells why a compile can't run, if it can't.
pub(super) fn cache_hold(vendor: Vendor, caps: Caps) -> Result<(), Unsupported> {
    let unreachable = missing_link(vendor).is_some();
    cache_block(caps, caps.cache_limit_settable.then(gpu::cache_limit).flatten(), unreachable)
}

// ------------ NVIDIA's Cache Files ------------
// 16 hex digits and .nvph: four that change with the driver, four more, then the exe-name key D3D11 and D3D12 share;
// older drivers' .bin and .toc pairs are keyed by name. The header's u64 at 8 holds the bytes in use, else unknown.

// Returns the exe-name key of an NVIDIA nvph cache file name, or nothing for any other name.
pub(super) fn nvidia_key(name: &str) -> Option<String> {
    let bytes = name.as_bytes();
    let named = bytes.len() == NVPH_NAME_LEN
        && bytes[..16].iter().all(u8::is_ascii_hexdigit)
        && bytes[16..].eq_ignore_ascii_case(NVPH_SUFFIX);
    named.then(|| name[8..16].to_ascii_lowercase())
}

// Returns the key of an older NVIDIA driver's bin or toc cache file, taken from its name.
pub(super) fn legacy_key(name: &str) -> Option<String> {
    let (stem, kind) = name.rsplit_once('.')?;
    let paired = !stem.is_empty() && (kind.eq_ignore_ascii_case("bin") || kind.eq_ignore_ascii_case("toc"));
    paired.then(|| format!("nvdx:{}", stem.to_lowercase()))
}

// Reads the bytes in use from an NVIDIA file's header, or nothing when the file can't be opened.
fn used_bytes(path: &Path, len: u64) -> Option<Option<u64>> {
    let mut file = std::fs::OpenOptions::new().read(true).share_mode(SHARE_ALL).open(path).ok()?;
    let mut head = [0u8; 16];
    file.read_exact(&mut head).ok()?;
    let used = u64::from_le_bytes(head[8..].try_into().ok()?);
    Some((head.starts_with(NVPH_MAGIC) && used > 0 && used <= len).then_some(used))
}

// Returns the bytes in use just read, else the last known figure while it still fits the file.
pub(super) fn used_or_known(read: Option<Option<u64>>, known: Option<u64>, len: u64) -> Option<u64> {
    match read {
        Some(used) => used,
        None => known.filter(|known| *known <= len),
    }
}

static USED: Mutex<Option<HashMap<PathBuf, u64>>> = Mutex::new(None);

// Returns an NVIDIA file's bytes in use and remembers it for when the driver holds the file locked.
fn in_use(path: &Path, len: u64) -> Option<u64> {
    let read = used_bytes(path, len);
    let mut known = locked(&USED);
    let known = known.get_or_insert_default();
    let used = used_or_known(read, known.get(path).copied(), len);
    match (read, used) {
        (Some(_), Some(used)) => known.insert(path.to_path_buf(), used),
        (Some(None), None) => known.remove(path),
        _ => None,
    };
    used
}

// Returns a file's creation time in milliseconds since 1970, or zero when it can't be read.
pub(super) fn created_ms(meta: &std::fs::Metadata) -> i64 {
    meta.created()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64)
}

// ------------ AMD's Cache Files ------------
// '<app>.<f2>.<kind>.<build>.<slot>.parc', the app key 'dxc:' plus 8 hex (DxcCache) or 'dx:' plus 16 (DxCache). Only
// their NTFS file ids are read, never their contents, and an id tells a file made again under the same name.

// Parses a plain hex part of an AMD file name, refusing empty, too long or zero-padded ones.
fn hex_part(part: &str) -> Option<u64> {
    let bytes = part.as_bytes();
    let plain = !bytes.is_empty()
        && bytes.len() <= MAX_HEX_DIGITS
        && bytes.iter().all(u8::is_ascii_hexdigit)
        && (bytes[0] != b'0' || bytes.len() == 1);
    plain.then(|| u64::from_str_radix(part, 16).ok()).flatten()
}

// Returns the app key of an AMD parc cache file name for DxcCache or DxCache, or nothing.
pub(super) fn amd_key(name: &str, d3d12: bool) -> Option<String> {
    let parts: Vec<&str> = name.split('.').collect();
    let [app, f2, kind, build, slot, parc] = parts[..] else {
        return None;
    };
    let slot_ok = !slot.is_empty() && slot.len() <= MAX_SLOT_DIGITS && slot.bytes().all(|b| b.is_ascii_digit());
    let named = [f2, kind, build].into_iter().all(|part| hex_part(part).is_some())
        && slot_ok
        && parc.eq_ignore_ascii_case("parc");
    let app = hex_part(app).filter(|_| named)?;
    match d3d12 {
        true => u32::try_from(app).ok().map(|app| format!("dxc:{app:08x}")),
        false => Some(format!("dx:{app:016x}")),
    }
}

// Returns a file's volume serial and NTFS file id without reading its contents.
pub(super) fn file_id(path: &Path) -> Option<(u32, u64)> {
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let read = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    read.then_some((info.dwVolumeSerialNumber, index))
}

// ------------ Intel's Cache Files ------------
// One file per exe name (case unmeasured, so a compile runs as the game was launched), named by 64 hex digits that can't
// be worked out from the name, so learned from what a compile holds open; past 512 MiB the driver drops its entries.

// Returns the key of an Intel cache file, its 64 hex digit name in lower case.
pub(super) fn intel_key(name: &str) -> Option<String> {
    let named = name.len() == INTEL_NAME_LEN && name.bytes().all(|b| b.is_ascii_hexdigit());
    named.then(|| name.to_ascii_lowercase())
}

// ------------ Listing The Folder ------------
// Listings skip links, give nothing rather than an empty listing on failure, and are kept 30s for the page.
// An NVIDIA file the driver holds open unshared keeps its last known bytes in use, else the compile's saved figure.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct CacheFile {
    pub(super) len: u64,
    pub(super) used: Option<u64>,
    pub(super) created_ms: i64,
    pub(super) id: Option<(u32, u64)>,
}

impl CacheFile {
    // Returns the bytes this cache file holds, its bytes in use when known, else its length.
    fn size(&self) -> u64 {
        self.used.unwrap_or(self.len)
    }
}

#[derive(Clone, Default, Debug)]
pub(in crate::backend) struct Listing {
    pub(super) folder: Option<Folder>,
    pub(super) files: HashMap<String, CacheFile>,
    pub(super) written_ms: HashMap<String, i64>,
    pub(super) total: u64,
}

impl Listing {
    // Returns the game key a file name in this listing stands for.
    fn key(&self, name: &str) -> Option<String> {
        self.folder?.key(name)
    }

    // Tells whether a file in this listing belongs to one of the given game keys.
    fn owned(&self, name: &str, keys: &BTreeSet<String>) -> bool {
        self.key(name).is_some_and(|key| keys.contains(&key))
    }
}

// Lists a cache folder's size and key files, or nothing when the folder can't be read.
pub(super) fn list(dir: &Path, folder: Folder) -> Option<Listing> {
    let mut listing = Listing { folder: Some(folder), ..Listing::default() };
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            continue;
        }
        if meta.is_dir() && !folder.nvph() {
            listing.total += tree_bytes(&entry.path(), MAX_DEPTH);
        }
        if !meta.is_file() {
            continue;
        }
        listing.total += meta.len();
        let name = entry.file_name().to_string_lossy().into_owned();
        if folder.key(&name).is_some() {
            let (used, id) = match (folder.nvph(), folder.sized_only()) {
                (true, _) => (in_use(&entry.path(), meta.len()), None),
                (false, true) => (None, None),
                (false, false) => (None, file_id(&entry.path())),
            };
            if let Some(written) = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()) {
                listing.written_ms.insert(name.clone(), written.as_millis() as i64);
            }
            listing.files.insert(name, CacheFile { len: meta.len(), used, created_ms: created_ms(&meta), id });
        }
    }
    Some(listing)
}

// Adds up the file sizes under a folder to a set depth, links skipped.
fn tree_bytes(dir: &Path, depth: usize) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut total = 0;
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            continue;
        }
        if meta.is_file() {
            total += meta.len();
        } else if meta.is_dir() && depth > 0 {
            total += tree_bytes(&entry.path(), depth - 1);
        }
    }
    total
}

type Listed = HashMap<Folder, (Instant, Option<Arc<Listing>>)>;

static LISTED: Mutex<Option<Listed>> = Mutex::new(None);

// Returns a cache folder's listing, reusing one made within the last 30 seconds.
pub(super) fn listing(folder: Folder) -> Option<Arc<Listing>> {
    if let Some((at, listing)) = locked(&LISTED).as_ref().and_then(|kept| kept.get(&folder)) {
        if at.elapsed() < LISTING_FRESH {
            return listing.clone();
        }
    }
    let listing = folder.path().and_then(|dir| list(&dir, folder)).map(Arc::new);
    locked(&LISTED).get_or_insert_default().insert(folder, (Instant::now(), listing.clone()));
    listing
}

// Drops every kept folder listing so the next look lists the folders again.
pub(super) fn forget_cache_used() {
    *locked(&LISTED) = None;
}

// Drops the kept folder listings older than 30 seconds.
pub(super) fn trim_listings() {
    if let Some(kept) = locked(&LISTED).as_mut() {
        kept.retain(|_, (at, _)| at.elapsed() < LISTING_FRESH);
    }
}

// Returns the bytes all of a vendor's cache folders take on disk.
pub(super) fn cache_used(vendor: Vendor) -> u64 {
    folders(vendor).iter().filter_map(|folder| listing(*folder)).map(|listing| listing.total).sum()
}

// Returns the bytes the vendor's capped cache folder takes, zero when it can't be listed.
pub(super) fn cap_used(vendor: Vendor) -> u64 {
    folders(vendor).first().and_then(|folder| listing(*folder)).map_or(0, |listing| listing.total)
}

// Tells whether the bytes used reach 90% of a cap.
fn past_full_share(used: u64, cap: u64) -> bool {
    u128::from(used) * 10 >= u128::from(cap) * FULL_TENTHS
}

// Tells whether the driver's whole cache is full, for drivers with a fixed cap.
pub(super) fn full(caps: Caps, cap_used: u64) -> bool {
    caps.fixed_cap_bytes.is_some_and(|cap| past_full_share(cap_used, cap))
}

// Tells whether one game's cache is full, for drivers with a fixed per-game cap.
pub(super) fn game_full(caps: Caps, game_bytes: u64) -> bool {
    caps.game_cap_bytes.is_some_and(|cap| past_full_share(game_bytes, cap))
}

// Returns a file's bytes in use, else the compile's saved figure, else its length.
fn size_with(file: &CacheFile, saved: Option<&WarmedFile>) -> u64 {
    let known = || saved.and_then(|saved| saved.used).filter(|used| *used <= file.len);
    file.used.or_else(known).unwrap_or(file.len)
}

// Returns the bytes a game's key files hold across the vendor's folders, or nothing without keys.
fn held_on_disk(vendor: Vendor, keys: &BTreeSet<String>, saved: &[WarmedFile]) -> Option<u64> {
    if keys.is_empty() {
        return None;
    }
    let listings: Vec<Arc<Listing>> = folders(vendor).iter().filter_map(|folder| listing(*folder)).collect();
    let saved_as = |name: &str| saved.iter().find(|file| file.name == name);
    let owned = |listing: &Arc<Listing>| -> u64 {
        let mine = listing.files.iter().filter(|(name, _)| listing.owned(name, keys));
        mine.map(|(name, file)| size_with(file, saved_as(name))).sum()
    };
    (!listings.is_empty()).then(|| listings.iter().map(owned).sum())
}

// Returns the bytes the files of the given game keys hold in the vendor's cache folders.
pub(in crate::backend) fn on_disk(vendor: Vendor, keys: &BTreeSet<String>) -> Option<u64> {
    held_on_disk(vendor, keys, &[])
}

// Returns the bytes a game's cache files hold, using the compile's saved figures for locked files.
pub(super) fn on_disk_for(vendor: Vendor, state: &GameState) -> Option<u64> {
    held_on_disk(vendor, &state.cache_keys, &state.warmed_files)
}

// ------------ Measuring A Compile ------------
// The folder is listed around each warm run: what a compile added is its game's files' growth (the whole folder's until
// a key is learned). A complete compile keeps the keys and sizes that later tell a trimmed or lost cache apart.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub(super) struct WarmedFile {
    pub(super) name: String,
    pub(super) len: u64,
    pub(super) used: Option<u64>,
    pub(super) created_ms: i64,
    pub(super) id: Option<(u32, u64)>,
}

// Lists the cache folder for a vendor and API off the async thread, empty when it can't be read.
pub(super) async fn measure(vendor: Vendor, api: &str) -> Arc<Listing> {
    let folder = folder(vendor, api);
    let listed = host::spawn_blocking(move || folder.and_then(|f| list(&f.path()?, f)));
    Arc::new(listed.await.ok().flatten().unwrap_or_default())
}

// Returns how much a game's files grew between two listings, or the whole folder's growth without keys.
pub(super) fn growth(before: &Listing, after: &Listing, keys: &BTreeSet<String>) -> u64 {
    if keys.is_empty() {
        return after.total.saturating_sub(before.total);
    }
    after
        .files
        .iter()
        .filter(|(name, _)| after.owned(name, keys))
        .map(|(name, file)| file.size().saturating_sub(before.files.get(name).map_or(0, CacheFile::size)))
        .sum()
}

// Tells whether the driver may evict older games' files when this API's cache fills up.
pub(super) fn evicts(caps: Caps, vendor: Vendor, api: &str) -> bool {
    let capped = |folder: Folder| folders(vendor).first() == Some(&folder);
    caps.fixed_cap_bytes.is_some() && folder(vendor, api).is_some_and(capped)
}

// Tells whether any of a game's files in the first listing is gone from the second.
pub(super) fn evicted(before: &Listing, after: &Listing, keys: &BTreeSet<String>) -> bool {
    let earlier = |name: &&String| before.owned(name, keys);
    after.folder.is_some() && before.files.keys().filter(earlier).any(|name| !after.files.contains_key(name))
}

// Saves a complete compile's keys, files, bytes per item and time in the game's state.
pub(super) fn record(state: &mut GameState, after: &Listing, learned: &BTreeSet<String>, items: usize, at_ms: i64) {
    state.cache_keys.extend(learned.iter().cloned());
    let mut files: Vec<WarmedFile> = after
        .files
        .iter()
        .filter(|(name, _)| after.owned(name, &state.cache_keys))
        .map(|(name, file)| WarmedFile {
            name: name.clone(),
            len: file.len,
            used: file.used,
            created_ms: file.created_ms,
            id: file.id,
        })
        .collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    state.bytes_per_item = item_bytes(&files, items).or(state.bytes_per_item);
    state.warmed_files = files;
    state.warmed_at_ms = Some(at_ms);
}

// Forgets a game's cache keys when its exe name or AGS app name changed since they were learned.
pub(super) fn keep_keys(state: &mut GameState, exe: &str, ags: &str, caps: Caps) {
    let same = match caps.key_case_sensitive {
        true => state.exe == exe,
        false => state.exe.eq_ignore_ascii_case(exe),
    };
    if !state.exe.is_empty() && (!same || state.warmed_ags != ags) {
        state.cache_keys.clear();
    }
}

// ------------ Estimating A Game's Cache ------------
// A game's cache size at so many bytes an item (measured after 1,000 compiled items, else the profile's, else the
// vendor's) over the plan's or recorded items; what its files hold wins when more. The queue notes the capped folder.
pub(super) const MEASURED_FROM: usize = 1_000;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct CacheSize {
    pub(super) bytes: Option<u64>,
    pub(super) estimate: Option<u64>,
    pub(super) growth: Option<u64>,
    pub(super) capped: bool,
}

// Returns the bytes per item a compile's files show, once at least 1,000 items were compiled.
fn item_bytes(files: &[WarmedFile], items: usize) -> Option<u64> {
    let held: u64 = files.iter().map(|file| file.used.unwrap_or(file.len)).sum();
    (items >= MEASURED_FROM && held > 0).then(|| held / items as u64)
}

// Returns the bytes per item to estimate with, measured first, then the profile's, then the vendor's.
pub(super) fn bytes_per_item(measured: Option<u64>, profile: Option<u64>, caps: Caps) -> u64 {
    measured.or(profile).unwrap_or(caps.cache_bytes_per_item)
}

// Builds a game's cache size estimate from its items, keeping what its files hold when that is more.
pub(super) fn sized(bytes: Option<u64>, per_item: u64, items: usize, pending: usize, on_disk: Option<u64>) -> CacheSize {
    let estimate = Some(items as u64 * per_item).filter(|planned| *planned > 0).max(on_disk);
    CacheSize { bytes, estimate, growth: Some(pending as u64 * per_item), capped: false }
}

// ------------ Trimmed Or Lost ------------
// Checked after a complete compile, from each file's name, file id, size and creation time against the saved ones.
// A file created after the compile but last written over 2s before that was restored or copied, so it isn't remade.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum CacheLoss {
    Gone,
    PartGone,
    OverLimit,
    Full,
    GameFull,
    Missed,
}

impl CacheLoss {
    // Returns the code the page uses for this kind of cache loss.
    pub(super) fn code(self) -> &'static str {
        match self {
            CacheLoss::Gone => "gone",
            CacheLoss::PartGone => "partGone",
            CacheLoss::OverLimit => "overLimit",
            CacheLoss::Full => "full",
            CacheLoss::GameFull => "gameFull",
            CacheLoss::Missed => "missed",
        }
    }

    // Tells whether this loss means compiled shaders are gone, rather than the cache being too small.
    pub(super) fn lost(self) -> bool {
        matches!(self, CacheLoss::Gone | CacheLoss::PartGone | CacheLoss::Missed)
    }

    // Returns the reason shown to the user for this kind of cache loss.
    pub(super) fn why(self) -> &'static str {
        match self {
            CacheLoss::Gone => "the driver's cache no longer holds its compiled shaders",
            CacheLoss::PartGone => "the driver's cache lost part of its compiled shaders",
            CacheLoss::OverLimit => "its compiled shaders don't fit in the driver's cache limit",
            CacheLoss::Full => "the driver's shader cache is full, so it removed the files of older games",
            CacheLoss::GameFull => "the driver's shader cache for this game is full, so it drops the game's entries",
            CacheLoss::Missed => "the compile didn't reach this game's cache",
        }
    }

    // Returns the log line for this kind of cache loss, with what to do about it.
    fn note(self) -> &'static str {
        match self {
            CacheLoss::Gone => "its compiled shader cache is gone, compile again",
            CacheLoss::PartGone => "part of its compiled shader cache is gone, compile again",
            CacheLoss::OverLimit => "its compiled shaders are bigger than the driver's cache limit, so raise the limit",
            CacheLoss::Full => {
                "the AMD driver's shader cache is full, so it removed the files of older games; it isn't compiled \
                 again on its own, since that would only push out another game"
            }
            CacheLoss::GameFull => {
                "the driver's shader cache for this game is at its fixed size, so the driver drops the game's own \
                 entries; it isn't compiled again on its own, since that would only push out more of them"
            }
            CacheLoss::Missed => "the compile didn't reach the cache key the game uses, so it compiles again for it",
        }
    }
}

// Tells whether a size fell by more than a quarter.
fn quarter_less(before: u64, after: u64) -> bool {
    (after as f64) < before as f64 * (1.0 - TRIMMED_SHARE)
}

// Tells whether a cache file got smaller than the compile left it.
fn shrunk(was: &WarmedFile, now: &CacheFile) -> bool {
    match (was.used, now.used) {
        (Some(before), Some(after)) => quarter_less(before, after),
        (Some(_), None) => false,
        (None, _) => now.len < was.len,
    }
}

// Tells whether a cache file was made again after the compile, treating a restored copy as kept.
fn made_again(was: &WarmedFile, now: &CacheFile, written_ms: Option<i64>, at: i64) -> bool {
    let copied = now.created_ms > at && written_ms.is_some_and(|written| written + COPY_SLACK_MS < now.created_ms);
    match (was.id, now.id) {
        _ if copied => false,
        (Some(was), Some(now)) => was != now,
        _ => now.created_ms > at,
    }
}

// Tells whether an AMD D3D12 compile filled another key than the one the game uses.
fn missed(state: &GameState, listing: &Listing) -> bool {
    let Some(game) = state.game_key.as_ref().filter(|game| game.reachable && listing.folder == Some(Folder::AmdD3d12))
    else {
        return false;
    };
    let filled = state.cache_keys.is_empty() || state.cache_keys.contains(&game.key);
    state.api == "dx12" && !filled && !fills(game, &state.exe, &state.warmed_ags)
}

// Returns how a compiled game's cache was trimmed or lost, or nothing when it is all still there.
pub(super) fn loss(
    state: &GameState,
    caps: Caps,
    limit: Option<Limit>,
    listing: Option<&Listing>,
    cap_used: u64,
) -> Option<CacheLoss> {
    let listing = listing.filter(|_| !state.warmed_files.is_empty())?;
    if missed(state, listing) {
        return Some(CacheLoss::Missed);
    }
    let at = state.warmed_at_ms.unwrap_or(i64::MAX);
    let keys: BTreeSet<String> = state.warmed_files.iter().filter_map(|file| listing.key(&file.name)).collect();
    let owned: Vec<&CacheFile> =
        listing.files.iter().filter(|(name, _)| listing.owned(name, &keys)).map(|(_, file)| file).collect();
    let sized_only = listing.folder.is_some_and(Folder::sized_only);
    let trimmed = state.warmed_files.iter().any(|was| match listing.files.get(&was.name) {
        None => true,
        Some(now) if sized_only => quarter_less(was.len, now.len),
        Some(now) => made_again(was, now, listing.written_ms.get(&was.name).copied(), at) || shrunk(was, now),
    });
    let need = state.cache_bytes.unwrap_or(0).max(state.warmed_files.iter().map(|file| file.len).sum());
    let at_cap = game_full(caps, owned.iter().map(|file| file.size()).sum());
    let lost = match (!owned.is_empty(), trimmed) {
        (false, _) => CacheLoss::Gone,
        (true, true) if at_cap || game_full(caps, need) => CacheLoss::GameFull,
        (true, true) => CacheLoss::PartGone,
        (true, false) => return None,
    };
    let limit = limit.filter(|limit| caps.cache_limit_settable && !limit.off()).and_then(Limit::bytes);
    let over = limit.is_some_and(|bytes| need >= bytes);
    Some(if over { CacheLoss::OverLimit } else if full(caps, cap_used) { CacheLoss::Full } else { lost })
}

// Tells whether a compile should start over from nothing for this loss, or because it was asked.
pub(super) fn starts_over(loss: CacheLoss, asked: bool) -> bool {
    loss.lost() || asked
}

// Notes a game's latest loss and tells whether it differs from the one noted before.
fn changed(seen: &mut HashMap<String, Option<CacheLoss>>, game_id: &str, loss: Option<CacheLoss>) -> bool {
    seen.insert(game_id.to_string(), loss) != Some(loss)
}

static LOGGED: Mutex<Option<HashMap<String, Option<CacheLoss>>>> = Mutex::new(None);
static QUEUED: Mutex<Option<HashMap<String, Option<CacheLoss>>>> = Mutex::new(None);

// Returns the loss of a game's driver cache files, counting the AMD files kept aside.
fn dx_loss(dir: &Path, state: &GameState, gpu: &Gpu) -> Option<CacheLoss> {
    let caps = gpu.caps();
    let limit = caps.cache_limit_settable.then(gpu::cache_limit).flatten();
    let listing = folder(gpu.vendor, &state.api).and_then(listing);
    let seen = listing.as_deref().and_then(|listing| kept::seen_with_kept(dir, listing, caps));
    let used = if evicts(caps, gpu.vendor, &state.api) { cap_used(gpu.vendor) } else { 0 };
    loss(state, caps, limit, seen.as_ref().or(listing.as_deref()), used)
}

// Returns how a game's compiled cache was lost under the same driver, logging each new finding once.
pub(super) fn cache_loss(game_id: &str, dir: &Path, state: &GameState, gpu: &Gpu) -> Option<CacheLoss> {
    let same_driver = gpu.driver_id.is_empty() || gpu.driver_id == state.driver;
    let (d3d12, dx_counts) = (d3dsdisk::decides(state), d3dsdisk::dx_counts(state));
    if (state.warmed_files.is_empty() && !d3d12) || !same_driver {
        return None;
    }
    let dx = (!d3d12 || dx_counts).then(|| dx_loss(dir, state, gpu)).flatten();
    let found = match d3d12 {
        true => d3dsdisk::combined(d3dsdisk::d3d12_loss(game_id, dir, state), dx, dx_counts),
        false => dx,
    };
    if changed(locked(&LOGGED).get_or_insert_default(), game_id, found) {
        if let Some(found) = found {
            log::info!("shaders: {game_id}: {}", found.note());
        }
    }
    found
}

// Tells whether a game's compiled shaders are gone from the driver's cache.
pub(super) fn cache_lost(game_id: &str, dir: &Path, state: &GameState, gpu: &Gpu) -> bool {
    cache_loss(game_id, dir, state, gpu).is_some_and(CacheLoss::lost)
}

// Works out a game's cache loss off the async thread.
pub(super) async fn cache_loss_async(game_id: &str, dir: &Path, state: &GameState, gpu: &Gpu) -> Option<CacheLoss> {
    let (id, dir, state, gpu) = (game_id.to_string(), dir.to_path_buf(), state.clone(), gpu.clone());
    host::spawn_blocking(move || cache_loss(&id, &dir, &state, &gpu)).await.ok().flatten()
}

impl ShaderService {
    // Checks every game's cache again in the background and queues a compile for each newly lost one.
    pub(super) fn recheck_caches(&self) {
        *locked(&OWN_CACHE) = None;
        let app = self.app.clone();
        host::spawn(async move {
            let service = super::service(&app);
            let Some(gpu) = service.gpu() else {
                return;
            };
            forget_cache_used();
            let lost = host::spawn_blocking(move || {
                let mut queued = locked(&QUEUED);
                let queued = queued.get_or_insert_default();
                game_profiles::shader_game_ids()
                    .filter(|id| {
                        let dir = game_dir(&app, id);
                        let found = cache_loss(id, &dir, &load_state(&dir), &gpu);
                        changed(queued, id, found) && found.is_some_and(CacheLoss::lost)
                    })
                    .map(String::from)
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
            for id in lost {
                service.background_trigger(&id, Trigger::Startup).await;
            }
        });
    }
}

// ------------ A Game's Own Cache ------------
// Peebify never touches a game's own driver-made cache, a D3DDriverByteCodeBlob file under a top folder's Saved.
// Only names are read, links skipped, and the answer is kept per install until a game closes.
static OWN_CACHE: Mutex<Option<HashMap<PathBuf, bool>>> = Mutex::new(None);

// Tells whether an entry is a real folder and not a link.
fn plain_folder(meta: &std::fs::Metadata) -> bool {
    meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

// Tells whether a folder holds a D3DDriverByteCodeBlob file, looking a set number of folders down.
fn holds_blob(dir: &Path, depth: usize) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let Ok(meta) = entry.metadata() else {
            return false;
        };
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            false
        } else if meta.is_dir() {
            depth > 0 && holds_blob(&entry.path(), depth - 1)
        } else {
            meta.is_file() && entry.file_name().to_string_lossy().to_ascii_lowercase().contains(OWN_CACHE_MARK)
        }
    })
}

// Tells whether an install keeps its own driver-made shader cache in a top folder's Saved.
pub(super) fn keeps_own_cache(install: &Path) -> bool {
    let Ok(children) = std::fs::read_dir(install) else {
        return false;
    };
    children.flatten().filter(|child| child.metadata().is_ok_and(|meta| plain_folder(&meta))).any(|child| {
        let saved = child.path().join("Saved");
        std::fs::symlink_metadata(&saved).is_ok_and(|meta| plain_folder(&meta)) && holds_blob(&saved, OWN_CACHE_DEPTH)
    })
}

// Tells whether an install keeps its own shader cache, looking once and remembering the answer.
pub(super) fn own_cache(install: &Path) -> bool {
    if let Some(known) = locked(&OWN_CACHE).as_ref().and_then(|kept| kept.get(install).copied()) {
        return known;
    }
    let found = keeps_own_cache(install);
    locked(&OWN_CACHE).get_or_insert_default().insert(install.to_path_buf(), found);
    found
}

#[cfg(test)]
mod tests;
