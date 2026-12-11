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
use serde_json::Value;
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
};

use crate::backend::library::game_profiles::{self, Engine};
use crate::backend::library::launch::split_launch_args;
use crate::backend::mods;
use crate::backend::shaders::amd::fills;
use crate::backend::shaders::gpu::{self, Caps, Gpu, Vendor};
use crate::backend::shaders::jobs::Trigger;
use crate::backend::shaders::status::{game_dir, load_state, update_state, GameState, Reach, Unsupported};
use crate::backend::shaders::unity::local_low;
use crate::backend::shaders::{amd, d3dscache, unity, ShaderService};
use crate::backend::system::host::{self, App};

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
pub(super) fn locked<T>(slot: &Mutex<T>) -> MutexGuard<'_, T> {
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

// Returns the cache folder a vendor's driver uses for a graphics API, or nothing for Vulkan and other vendors.
pub(super) fn folder(vendor: Vendor, api: &str) -> Option<Folder> {
    match vendor {
        _ if api == "vulkan" => None,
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
    pub(super) fn key(&self, name: &str) -> Option<String> {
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
    let seen = listing.as_deref().and_then(|listing| amd::seen_with_kept(dir, listing, caps));
    let used = if evicts(caps, gpu.vendor, &state.api) { cap_used(gpu.vendor) } else { 0 };
    loss(state, caps, limit, seen.as_ref().or(listing.as_deref()), used)
}

// Returns a Vulkan game's loss: the compile's copy of Unity's cache file gone after one was handed to the game.
fn pso_loss(dir: &Path, state: &GameState) -> Option<CacheLoss> {
    let handed = !state.pso.handed.is_empty();
    (handed && !dir.join(unity::PSO_PENDING).is_file()).then_some(CacheLoss::Gone)
}

// Returns how a game's compiled cache was lost under the same driver, logging each new finding once.
pub(super) fn cache_loss(game_id: &str, dir: &Path, state: &GameState, gpu: &Gpu) -> Option<CacheLoss> {
    let same_driver = gpu.driver_id.is_empty() || gpu.driver_id == state.driver;
    let (d3d12, dx_counts) = (d3dscache::decides(state), d3dscache::dx_counts(state));
    let vulkan = state.api == "vulkan";
    if (state.warmed_files.is_empty() && !d3d12 && !vulkan) || !same_driver {
        return None;
    }
    let dx = || (!d3d12 || dx_counts).then(|| dx_loss(dir, state, gpu)).flatten();
    let found = match d3d12 {
        _ if vulkan => pso_loss(dir, state),
        true => d3dscache::combined(d3dscache::d3d12_loss(game_id, dir, state), dx(), dx_counts),
        false => dx(),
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

// ------------ Shader Graphics API ------------
// Which graphics API a game's shaders are planned for, and the other DirectX ones it can run. It goes by Peebify's
// launch choice, the game's own last run and its build, as each launch, session and scan notes them.

// ------------ What The Game Was Seen Running ------------
// The last Peebify launch's choice and arguments, the API the game's last run logged (with the log's size, write time
// and launch), and the renderers the build lists in the order the player tries them.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Launch {
    pub(super) choice: Option<String>,
    pub(super) args: Vec<String>,
}

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct LastRun {
    pub(super) api: String,
    pub(super) log: String,
    pub(super) launch: Option<Launch>,
}

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct ApiSeen {
    pub(super) launched: Option<Launch>,
    pub(super) last_run: Option<LastRun>,
    pub(super) build: Vec<String>,
}

// ------------ Choosing The API ------------
// Mods forcing DirectX 11 win, then the last API flag in the player's arguments, then a choice that passes arguments.
// Otherwise the last run launched the same way, the profile's API, the choice, the build's renderer, then DirectX 11.

// Tells whether an API name is DirectX 11 or 12.
pub(super) fn is_directx(api: &str) -> bool {
    matches!(api, "dx11" | "dx12")
}

// Tells whether Peebify can compile shaders for an API: DirectX 11 or 12, or Vulkan.
pub(super) fn can_compile(api: &str) -> bool {
    is_directx(api) || api == "vulkan"
}

// Returns the API choice and arguments a launch would use right now, mods and player flags first.
fn launch_now(app: &App, game_id: &str, profile: &Value) -> Launch {
    let forced = game_profiles::mod_force_dx11_args(profile);
    if !forced.is_empty() && mods::active_for(app, game_id, profile) {
        return Launch { choice: Some("dx11".into()), args: forced };
    }
    let custom = app.backend().config.get(&format!("games.{game_id}.launchArgs"));
    if let Some((api, flag)) = custom.as_str().and_then(|custom| forced_api(&split_launch_args(custom))) {
        return Launch { choice: Some(api.into()), args: vec![flag] };
    }
    let choice = app.backend().game.graphics_api(game_id, profile);
    let args = choice.as_deref().and_then(|choice| profile.get("graphicsApiArgs")?.get(choice)?.as_array());
    let args = args.map(|args| args.iter().filter_map(Value::as_str).map(str::to_string).collect());
    Launch { choice, args: args.unwrap_or_default() }
}

// Finds the last API flag in launch arguments and returns its API with the flag.
fn forced_api(args: &[String]) -> Option<(&'static str, String)> {
    args.iter().rev().find_map(|arg| {
        let api = match arg.to_ascii_lowercase().as_str() {
            "-force-d3d11" | "-dx11" | "-d3d11" => "dx11",
            "-force-d3d12" | "-dx12" | "-d3d12" => "dx12",
            "-force-vulkan" | "-vulkan" => "vulkan",
            _ => return None,
        };
        Some((api, arg.clone()))
    })
}

// Picks the API to plan shaders for from the launch, what was seen and the profile's API.
pub(super) fn planned_api(now: &Launch, seen: &ApiSeen, named: Option<&str>) -> String {
    if let Some(choice) = now.choice.as_deref().filter(|_| !now.args.is_empty()) {
        return choice.to_string();
    }
    let same_launch = |run: &&LastRun| run.launch.as_ref().map_or(now.choice.is_none(), |launch| launch == now);
    let ran = seen.last_run.as_ref().filter(same_launch).map(|run| run.api.as_str());
    let built = seen.build.iter().map(String::as_str).find(|api| matches!(*api, "dx11" | "dx12" | "vulkan"));
    ran.or(named).or(now.choice.as_deref()).or(built).unwrap_or("dx11").to_string()
}

// Returns the API to plan the game's shaders for, given its saved state.
pub(super) fn api_for(app: &App, game_id: &str, profile: &Value, state: &GameState) -> String {
    let named = game_profiles::shader_profile(profile).and_then(|shaders| shaders.api);
    planned_api(&launch_now(app, game_id, profile), &state.api_seen, named)
}

// Returns the API to plan the game's shaders for, loading its saved state.
pub(super) fn profile_api(app: &App, game_id: &str, profile: &Value) -> String {
    api_for(app, game_id, profile, &load_state(&game_dir(app, game_id)))
}

// Lists the current API first, then each other DirectX API the game can run.
pub(super) fn profile_apis(profile: &Value, current: &str) -> Vec<String> {
    let chosen = profile.get("graphicsApiArgs").and_then(Value::as_object).into_iter().flat_map(|by| by.keys().cloned());
    let forced = (!game_profiles::mod_force_dx11_args(profile).is_empty()).then(|| "dx11".to_string());
    let named = game_profiles::shader_profile(profile).and_then(|shaders| shaders.api).map(str::to_string);
    let mut apis = vec![current.to_string()];
    for api in chosen.chain(forced).chain(named) {
        if is_directx(&api) && !apis.contains(&api) {
            apis.push(api);
        }
    }
    apis
}

// ------------ Noting Runs ------------
// A launch notes its choice and arguments. After a session and before a Unity scan, a changed log is kept with its
// launch and the build's renderers are read again; a run on another API is logged; a Vulkan run judges the cache file.
impl ShaderService {
    // Saves the API choice and arguments of the launch being made.
    pub(super) fn note_launch(&self, game_id: &str) {
        let profile = game_profiles::profile(game_id);
        let launch = launch_now(&self.app, game_id, profile);
        let _ = update_state(&game_dir(&self.app, game_id), |state| state.api_seen.launched = Some(launch));
    }

    // Reads a Unity game's last run log and build renderers into its state, logging a run on another API.
    pub(super) async fn note_last_run(&self, game_id: &str) {
        let profile = game_profiles::profile(game_id);
        let read_files = game_profiles::shader_profile(profile).filter(|shaders| shaders.engine == Engine::Unity);
        let Some(shaders) = read_files else {
            return;
        };
        let Ok((_, exe, _)) = self.locate(game_id).await else {
            return;
        };
        let dir = game_dir(&self.app, game_id);
        let (log, delivered) = (shaders.log.map(str::to_string), load_state(&dir).pso.delivered_ms);
        let read = host::spawn_blocking(move || {
            let data_dir = unity::data_dir(&exe)?;
            let taken = delivered.and_then(|since| unity::pso_taken(&data_dir, log.as_deref(), since));
            Some((unity::last_run(&data_dir, log.as_deref()), unity::build_apis(&data_dir), taken))
        });
        let Ok(Some((ran, build, taken))) = read.await else {
            return;
        };
        let build: Vec<String> = build.into_iter().map(str::to_string).collect();
        let mut noted = false;
        let saved = update_state(&dir, |state| {
            let fresh = ran.filter(|(_, log)| state.api_seen.last_run.as_ref().is_none_or(|run| run.log != *log));
            noted = fresh.is_some();
            state.api_seen.build = build;
            if let Some((api, log)) = fresh {
                let launch = state.api_seen.launched.clone();
                state.api_seen.last_run = Some(LastRun { api: api.to_string(), log, launch });
            }
            if let Some(took) = taken.filter(|_| state.pso.delivered_ms == delivered) {
                judge_pso(state, took);
            }
        });
        let Ok(state) = saved else {
            return;
        };
        match taken {
            Some(true) => log::info!("shaders: {game_id} took the compiled Vulkan cache Peebify handed it"),
            Some(false) => log::warn!(
                "shaders: {game_id} refused the header of the Vulkan cache Peebify handed it and built its pipelines \
                 itself, so that header isn't handed over again"
            ),
            None => {}
        }
        let planned = api_for(&self.app, game_id, profile, &state);
        if let Some(run) = state.api_seen.last_run.as_ref().filter(|run| noted && run.api != planned) {
            log::info!("shaders: {game_id}'s last run used {}, but its shaders are planned for {planned}", run.api);
        }
    }
}

// Notes whether the game took the cache file handed to it, keeping a refused header so it isn't handed over again.
fn judge_pso(state: &mut GameState, took: bool) {
    state.pso.delivered_ms = None;
    if !took {
        state.pso.refused = state.pso.header.clone();
    }
    if let Some(compile_ms) = state.complete_ms {
        state.reach = Some(Reach { compile_ms, reached: took });
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::io::Write;

    use serde_json::json;

    use crate::backend::shaders::amd::{
        candidates, evidence, keys_by_case, launched_name, name_key, project_name, reaches, staging_name, warm_name,
        GameKey,
    };

    use super::*;

    // ------------ Driver Shader Cache Tests ------------
    // Each vendor's file names and keys, bytes in use, what a compile added, trimmed, lost and remade caches, the
    // limits, and what an item takes.

    const MIB: u64 = 1 << 20;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-cache-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn nvph(dir: &Path, name: &str, used: u64, len: u64) {
        let mut bytes = vec![0u8; len as usize];
        bytes[..4].copy_from_slice(NVPH_MAGIC);
        bytes[8..16].copy_from_slice(&used.to_le_bytes());
        std::fs::File::create(dir.join(name)).unwrap().write_all(&bytes).unwrap();
    }

    fn keys(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|k| k.to_string()).collect()
    }

    const A: &str = "0f6da91d1a2b3c4d.nvph";
    const B: &str = "0f6ea91d1a2b3c4d.nvph";
    const OTHER: &str = "0f6da91d99999999.nvph";

    fn compiled(dir: &Path, learned: &[&str]) -> GameState {
        let mut state = GameState { cache_bytes: Some(MIB), ..GameState::default() };
        record(&mut state, &list(dir, Folder::Nvidia).unwrap(), &keys(learned), 0, crate::backend::now_ms() + 1_000);
        state
    }

    fn nvidia() -> Caps {
        gpu::caps(Vendor::Nvidia)
    }

    fn loss_in(dir: &Path, state: &GameState) -> Option<CacheLoss> {
        loss(state, nvidia(), None, list(dir, Folder::Nvidia).as_ref(), 0)
    }

    #[test]
    fn nvidias_file_names_give_the_key_from_the_exe_name_in_lower_case() {
        assert_eq!(nvidia_key("0f6da91d1A2B3C4D.nvph").as_deref(), Some("1a2b3c4d"));
        assert_eq!(nvidia_key("0F6DA91D1a2b3c4d.NVPH").as_deref(), Some("1a2b3c4d"), "case doesn't matter");
        assert_eq!(nvidia_key(A), nvidia_key(B), "the driver's own digits don't change the key");
        assert_eq!(nvidia_key("0f6da91d1a2b3c4.nvph"), None, "20 characters");
        assert_eq!(nvidia_key("0f6da91d1a2b3c4dd.nvph"), None, "22 characters");
        assert_eq!(nvidia_key("0f6da91d1a2b3c4g.nvph"), None, "not hex");
        assert_eq!(nvidia_key("0f6da91d1a2b3c4d.nvpx"), None);
        assert_eq!(nvidia_key("0f6da91d1a2b3c4d_nvph"), None);
        assert_eq!(nvidia_key("é0f6da91d1a2b3c.nvph"), None, "not ASCII");
    }

    #[test]
    fn the_bytes_in_use_come_from_a_header_that_makes_sense() {
        let dir = temp_dir("header");
        nvph(&dir, A, 4_000, 4_096);
        assert_eq!(used_bytes(&dir.join(A), 4_096), Some(Some(4_000)));
        nvph(&dir, A, 0, 4_096);
        assert_eq!(used_bytes(&dir.join(A), 4_096), Some(None), "nothing in use");
        nvph(&dir, A, 5_000, 4_096);
        assert_eq!(used_bytes(&dir.join(A), 4_096), Some(None), "more than the file holds");
        std::fs::write(dir.join(A), [b'x'; 64]).unwrap();
        assert_eq!(used_bytes(&dir.join(A), 64), Some(None), "another magic");
        std::fs::write(dir.join(A), b"nvph").unwrap();
        assert_eq!(used_bytes(&dir.join(A), 4), None, "too short to read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_another_process_holds_counts_its_last_known_bytes_in_use_never_its_length() {
        assert_eq!(used_or_known(Some(Some(4_000)), Some(1_000), 8_192), Some(4_000), "a header read wins");
        assert_eq!(used_or_known(Some(None), Some(1_000), 8_192), None, "a readable header that holds nothing");
        assert_eq!(used_or_known(None, Some(1_000), 8_192), Some(1_000), "held: the last figure read");
        assert_eq!(used_or_known(None, Some(9_000), 8_192), None, "a figure past the file is another file's");
        let dir = temp_dir("held");
        nvph(&dir, A, 4_000, 8_192);
        let size = |dir: &Path| list(dir, Folder::Nvidia).unwrap().files[A].size();
        assert_eq!(size(&dir), 4_000);
        let held = std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(dir.join(A)).unwrap();
        assert_eq!(size(&dir), 4_000, "the driver holds it open unshared");
        drop(held);
        let saved = WarmedFile { name: A.into(), len: 8_192, used: Some(3_000), created_ms: 0, id: None };
        let unread = CacheFile { len: 8_192, used: None, created_ms: 0, id: None };
        assert_eq!(size_with(&unread, Some(&saved)), 3_000, "nothing read this run: the saved figure");
        assert_eq!(size_with(&unread, None), 8_192);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_compile_adds_what_its_own_files_grew_by_and_a_new_file_counts_from_nothing() {
        let file = |len, used| CacheFile { len, used, created_ms: 0, id: None };
        let before = Listing {
            folder: Some(Folder::Nvidia),
            files: [(A.to_string(), file(4_096, Some(1_000)))].into_iter().collect(),
            total: 10_000,
            ..Listing::default()
        };
        let after = Listing {
            folder: Some(Folder::Nvidia),
            files: [
                (A.to_string(), file(4_096, Some(3_500))),
                (OTHER.to_string(), file(4_096, Some(4_000))),
                ("0f6da91d55555555.nvph".to_string(), file(65_536, None)),
            ]
            .into_iter()
            .collect(),
            total: 90_000,
            ..Listing::default()
        };
        assert_eq!(growth(&before, &after, &keys(&["1a2b3c4d"])), 2_500);
        assert_eq!(
            growth(&before, &after, &keys(&["1a2b3c4d", "55555555"])),
            2_500 + 65_536,
            "a new file, length alone"
        );
        assert_eq!(growth(&before, &after, &BTreeSet::new()), 80_000, "no key learned: the folder's growth");
        assert_eq!(growth(&after, &before, &keys(&["1a2b3c4d"])), 0, "a file that shrank adds nothing");
    }

    #[test]
    fn the_listing_skips_links_and_other_files_and_an_unlistable_folder_gives_none() {
        let dir = temp_dir("listing");
        nvph(&dir, A, 1_000, 4_096);
        std::fs::write(dir.join("notes.txt"), b"12345").unwrap();
        std::fs::create_dir(dir.join("sub")).unwrap();
        let listing = list(&dir, Folder::Nvidia).unwrap();
        assert_eq!(listing.total, 4_096 + 5);
        assert_eq!(listing.files.len(), 1);
        assert_eq!(listing.files[A].used, Some(1_000));
        assert!(list(&dir.join("missing"), Folder::Nvidia).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_complete_compile_keeps_its_keys_and_files_and_a_new_exe_name_forgets_the_keys() {
        let dir = temp_dir("record");
        nvph(&dir, A, 1_000, 4_096);
        nvph(&dir, OTHER, 1_000, 4_096);
        let mut state = GameState { exe: "Game.exe".into(), ..GameState::default() };
        record(&mut state, &list(&dir, Folder::Nvidia).unwrap(), &keys(&["1a2b3c4d"]), 0, 7);
        assert_eq!(state.cache_keys, keys(&["1a2b3c4d"]));
        assert_eq!(state.warmed_files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), vec![A]);
        assert_eq!((state.warmed_files[0].used, state.warmed_at_ms), (Some(1_000), Some(7)));
        record(&mut state, &list(&dir, Folder::Nvidia).unwrap(), &BTreeSet::new(), 0, 8);
        assert_eq!(state.warmed_files.len(), 1, "a warm that learned no key keeps the game's keys");
        keep_keys(&mut state, "GAME.EXE", "", nvidia());
        assert!(!state.cache_keys.is_empty(), "NVIDIA's key ignores the exe name's case");
        let mut cleared = crate::backend::shaders::status::cleared_state(state.clone()).unwrap();
        keep_keys(&mut cleared, "Game.exe", "Client", nvidia());
        assert_eq!(cleared.cache_keys, keys(&["1a2b3c4d"]), "Clear keeps the keys for the next compile");
        let mut registered = state.clone();
        keep_keys(&mut registered, "Game.exe", "Client", nvidia());
        assert!(registered.cache_keys.is_empty(), "the keys of a plain compile aren't those of an AGS app's");
        keep_keys(&mut state, "Other.exe", "", nvidia());
        assert!(state.cache_keys.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_game_whose_files_are_all_gone_or_partly_gone_or_made_again_says_so() {
        let dir = temp_dir("gone");
        nvph(&dir, A, 61_440, 65_536);
        nvph(&dir, B, 1_000, 4_096);
        let state = compiled(&dir, &["1a2b3c4d"]);
        assert_eq!(state.warmed_files.len(), 2);
        assert_eq!(loss_in(&dir, &state), None, "all there");
        std::fs::remove_file(dir.join(B)).unwrap();
        assert_eq!(loss_in(&dir, &state), Some(CacheLoss::PartGone), "one file missing");
        std::fs::remove_file(dir.join(A)).unwrap();
        nvph(&dir, OTHER, 1_000, 4_096);
        assert_eq!(loss_in(&dir, &state), Some(CacheLoss::Gone), "another game's file doesn't count");
        nvph(&dir, A, 61_440, 65_536);
        nvph(&dir, B, 1_000, 4_096);
        let made_again = GameState { warmed_at_ms: Some(state.warmed_files[0].created_ms - 1), ..state.clone() };
        assert_eq!(loss_in(&dir, &made_again), Some(CacheLoss::PartGone), "made again after the compile");
        assert_eq!(loss(&state, nvidia(), None, None, 0), None, "a folder that can't be listed says nothing");
        assert_eq!(loss_in(&dir, &GameState::default()), None, "nothing recorded");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_quarter_less_in_use_is_trimmed_and_a_grown_or_unreadable_file_is_not() {
        let dir = temp_dir("trimmed");
        nvph(&dir, A, 61_440, 65_536);
        let state = compiled(&dir, &["1a2b3c4d"]);
        nvph(&dir, A, 34_816, 65_536);
        assert_eq!(loss_in(&dir, &state), Some(CacheLoss::PartGone), "61,440 to 34,816 bytes");
        nvph(&dir, A, 36_864, 65_536);
        let state = compiled(&dir, &["1a2b3c4d"]);
        nvph(&dir, A, 31_949, 65_536);
        assert_eq!(loss_in(&dir, &state), None, "36,864 to 31,949 is less than a quarter");
        nvph(&dir, A, 65_000, 65_536);
        assert_eq!(loss_in(&dir, &state), None, "a file that grew is fine");
        nvph(&dir, A, 1_000, 65_536);
        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(dir.join(A)).unwrap();
        assert_eq!(loss_in(&dir, &state), None, "a header held by the driver is unknown, not trimmed");
        drop(held);
        let unread = GameState {
            warmed_files: vec![WarmedFile { used: None, ..state.warmed_files[0].clone() }],
            ..state.clone()
        };
        assert_eq!(loss_in(&dir, &unread), None, "no bytes in use recorded: the same length is fine");
        nvph(&dir, A, 1_000, 4_096);
        assert_eq!(loss_in(&dir, &unread), Some(CacheLoss::PartGone), "and a shorter file is trimmed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_game_that_needs_more_than_the_limit_is_over_it_and_an_unlimited_or_unread_limit_never_is() {
        let dir = temp_dir("limit");
        nvph(&dir, A, 1_000, 4_096);
        let state = GameState { cache_bytes: Some(20 * MIB), ..compiled(&dir, &["1a2b3c4d"]) };
        std::fs::remove_file(dir.join(A)).unwrap();
        nvph(&dir, OTHER, 1_000, 4_096);
        let listing = list(&dir, Folder::Nvidia);
        let with = |raw: u32| loss(&state, nvidia(), Some(Limit { raw, is_default: false }), listing.as_ref(), 0);
        assert_eq!(with(10), Some(CacheLoss::OverLimit));
        assert_eq!(with(20), Some(CacheLoss::OverLimit), "exactly the limit");
        assert_eq!(with(100), Some(CacheLoss::Gone));
        assert_eq!(with(peebify_helpers::shaders::nvapi::UNLIMITED), Some(CacheLoss::Gone));
        assert_eq!(with(0), Some(CacheLoss::Gone), "a cache turned off holds compiles instead");
        assert_eq!(
            loss(&state, nvidia(), None, listing.as_ref(), 0),
            Some(CacheLoss::Gone),
            "a limit that can't be read"
        );
        let fixed = Caps { cache_limit_settable: false, ..nvidia() };
        assert_eq!(
            loss(&state, fixed, Some(Limit { raw: 10, is_default: false }), listing.as_ref(), 0),
            Some(CacheLoss::Gone)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_new_driver_wins_over_files_that_are_gone() {
        let file = WarmedFile { name: A.into(), len: 4_096, used: Some(1_000), created_ms: 0, id: None };
        let state =
            GameState { driver: "d".into(), warmed_files: vec![file], warmed_at_ms: Some(1), ..GameState::default() };
        let gpu = Gpu {
            vendor: Vendor::Nvidia,
            name: String::new(),
            luid: 0,
            ids: (0x10de, 0, 0),
            memory: 0,
            driver_id: "e".into(),
            driver_version: String::new(),
        };
        let dir = Path::new("data");
        assert_eq!(cache_loss("bd2", dir, &state, &gpu), None, "everything is pending for the new driver already");
        assert_eq!(cache_loss("bd2", dir, &GameState { warmed_files: Vec::new(), ..state }, &gpu), None);
    }

    #[test]
    fn a_lost_cache_starts_over_and_one_over_the_limit_only_when_someone_asks() {
        assert!(starts_over(CacheLoss::Gone, false) && starts_over(CacheLoss::PartGone, false));
        assert!(!starts_over(CacheLoss::OverLimit, false), "no background compile loop");
        assert!(starts_over(CacheLoss::OverLimit, true));
        assert!(CacheLoss::Gone.lost() && CacheLoss::PartGone.lost() && !CacheLoss::OverLimit.lost());
        assert!(!starts_over(CacheLoss::Full, false) && starts_over(CacheLoss::Full, true), "a full AMD cache too");
        assert!(starts_over(CacheLoss::Missed, false), "a compile that missed the game's key starts over");
        assert_eq!((CacheLoss::Full.code(), CacheLoss::Missed.code()), ("full", "missed"));
        assert_eq!(
            (CacheLoss::Gone.code(), CacheLoss::PartGone.code(), CacheLoss::OverLimit.code()),
            ("gone", "partGone", "overLimit")
        );
    }

    #[test]
    fn an_item_takes_the_measured_bytes_else_the_profiles_else_the_vendors() {
        assert_eq!(bytes_per_item(Some(30_000), Some(46_700), nvidia()), 30_000, "a measured figure wins");
        assert_eq!(bytes_per_item(None, Some(46_700), nvidia()), 46_700);
        assert_eq!(bytes_per_item(None, None, nvidia()), 24_576);
    }

    #[test]
    fn the_bytes_an_item_takes_are_measured_from_a_thousand_items_and_kept_through_a_small_compile() {
        let file = |used, len| WarmedFile { name: A.into(), len, used, created_ms: 0, id: None };
        assert_eq!(
            item_bytes(&[file(Some(3_000_000), 4_194_304), file(Some(1_500_000), 2_097_152)], 1_500),
            Some(3_000)
        );
        assert_eq!(
            item_bytes(&[file(None, 3_000_000)], 1_000),
            Some(3_000),
            "the length when the header can't be read"
        );
        assert_eq!(item_bytes(&[file(Some(3_000_000), 4_194_304)], 999), None, "too few items to tell");
        assert_eq!(item_bytes(&[], 5_000), None);
        let dir = temp_dir("per-item");
        nvph(&dir, A, 1_500_000, 2_097_152);
        nvph(&dir, OTHER, 1_000_000, 2_097_152);
        let mut state = GameState::default();
        record(&mut state, &list(&dir, Folder::Nvidia).unwrap(), &keys(&["1a2b3c4d"]), 1_500, 1);
        assert_eq!(state.bytes_per_item, Some(1_000), "the game's own files over its items");
        record(&mut state, &list(&dir, Folder::Nvidia).unwrap(), &BTreeSet::new(), 10, 2);
        assert_eq!(state.bytes_per_item, Some(1_000), "a small compile keeps the figure");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_games_cache_is_its_items_at_the_bytes_each_and_a_compile_adds_what_is_pending() {
        let size = sized(Some(5), 40_000, 1_000, 250, None);
        let want = CacheSize { bytes: Some(5), estimate: Some(40_000_000), growth: Some(10_000_000), capped: false };
        assert_eq!(size, want);
        assert_eq!(sized(None, 40_000, 1_000, 0, None).growth, Some(0), "a compiled game queued again adds nothing");
        assert_eq!(
            sized(None, 40_000, 1_000, 0, Some(90_000_000)).estimate,
            Some(90_000_000),
            "what is on disk, when more"
        );
        assert_eq!(sized(None, 40_000, 1_000, 0, Some(1)).estimate, Some(40_000_000));
        assert_eq!(sized(None, 40_000, 0, 0, None).estimate, None, "nothing planned or recorded");
    }

    #[test]
    fn a_loss_is_logged_once_per_change() {
        let mut seen = HashMap::new();
        assert!(changed(&mut seen, "wuwa", Some(CacheLoss::PartGone)));
        assert!(!changed(&mut seen, "wuwa", Some(CacheLoss::PartGone)));
        assert!(changed(&mut seen, "bd2", Some(CacheLoss::PartGone)), "per game");
        assert!(changed(&mut seen, "wuwa", Some(CacheLoss::Gone)));
        assert!(changed(&mut seen, "wuwa", None));
        assert!(!changed(&mut seen, "wuwa", None));
        assert!(changed(&mut seen, "wuwa", Some(CacheLoss::Gone)), "lost again after a compile");
    }

    #[test]
    fn a_cache_turned_off_or_a_folder_that_cant_be_reached_holds_compiles() {
        let limit = |raw| Some(Limit { raw, is_default: false });
        assert_eq!(cache_block(nvidia(), limit(0), false), Err(Unsupported::CacheOff));
        assert_eq!(cache_block(nvidia(), limit(peebify_helpers::shaders::nvapi::UNLIMITED), false), Ok(()));
        assert_eq!(cache_block(nvidia(), limit(4096), false), Ok(()));
        assert_eq!(cache_block(nvidia(), None, false), Ok(()), "a limit that can't be read never holds them");
        assert_eq!(cache_block(nvidia(), None, true), Err(Unsupported::CacheMissing));
        assert_eq!(cache_block(nvidia(), limit(0), true), Err(Unsupported::CacheMissing));
        assert_eq!(cache_block(gpu::caps(Vendor::Amd), limit(0), false), Ok(()));
        assert_eq!((Unsupported::CacheOff.code(), Unsupported::CacheMissing.code()), ("cacheOff", "cacheMissing"));
        assert_eq!(cache_block(gpu::caps(Vendor::Intel), limit(0), false), Ok(()), "Intel's cache has no setting");
        assert_eq!(cache_dir(Vendor::Other), None);
    }

    fn amd() -> Caps {
        gpu::caps(Vendor::Amd)
    }

    fn parc(dir: &Path, name: &str, len: usize) {
        std::fs::write(dir.join(name), vec![0u8; len]).unwrap();
    }

    const P1: &str = "2fa1c3d4.1.3.a0b1.0.parc";
    const P2: &str = "2fa1c3d4.1.3.a0b1.1.PARC";
    const POTHER: &str = "11111111.1.3.a0b1.0.parc";

    fn amd_compiled(dir: &Path, learned: &[&str]) -> GameState {
        let mut state = GameState { api: "dx12".into(), ..GameState::default() };
        record(&mut state, &list(dir, Folder::AmdD3d12).unwrap(), &keys(learned), 0, crate::backend::now_ms() + 1_000);
        state
    }

    #[test]
    fn amds_file_names_give_the_app_key_of_their_folder() {
        assert_eq!(amd_key(P1, true).as_deref(), Some("dxc:2fa1c3d4"));
        assert_eq!(amd_key(P2, true).as_deref(), Some("dxc:2fa1c3d4"), "'parc' in any case");
        assert_eq!(amd_key("A.1.3.a0b1.12.parc", true).as_deref(), Some("dxc:0000000a"), "upper-case hex");
        assert_eq!(amd_key("1a2b3c4d5e6f7a8b.1.3.a0b1.0.parc", false).as_deref(), Some("dx:1a2b3c4d5e6f7a8b"));
        assert_eq!(amd_key("1a2b3c4d5.1.3.a0b1.0.parc", true), None, "a 64-bit Direct3D 12 id");
        assert_eq!(amd_key("1a2b3c4d5.1.3.a0b1.0.parc", false).as_deref(), Some("dx:00000001a2b3c4d5"));
        assert_eq!(amd_key("2fa1c3d4.1.3.a0b1.0.7.parc", true), None, "7 parts");
        assert_eq!(amd_key("2fa1c3d4.1.3.a0b1.parc", true), None, "5 parts");
        assert_eq!(amd_key("2fa1c3dg.1.3.a0b1.0.parc", true), None, "not hex");
        assert_eq!(amd_key("02fa1c3d.1.3.a0b1.0.parc", true), None, "a leading zero");
        assert_eq!(amd_key("2fa1c3d4.0.3.a0b1.0.parc", true).as_deref(), Some("dxc:2fa1c3d4"), "a lone zero");
        assert_eq!(amd_key("2fa1c3d4.1.3.a0b1.x.parc", true), None, "the slot is decimal");
        assert_eq!(amd_key("2fa1c3d4.1.3.a0b1.0.bin", true), None);
        assert_eq!(amd_key("12345678123456789.1.3.a0b1.0.parc", false), None, "17 digits");
        assert_eq!(amd_key("0f6da91d1a2b3c4d.nvph", true), None);
        assert_eq!(nvidia_key(P1), None);
    }

    #[test]
    fn the_folder_follows_the_vendor_and_the_graphics_api() {
        assert_eq!(folder(Vendor::Nvidia, "dx11"), Some(Folder::Nvidia));
        assert_eq!(folder(Vendor::Nvidia, "dx12"), Some(Folder::Nvidia));
        assert_eq!(folder(Vendor::Amd, "dx12"), Some(Folder::AmdD3d12));
        assert_eq!(folder(Vendor::Amd, "dx11"), Some(Folder::AmdD3d11));
        assert_eq!(folder(Vendor::Amd, ""), Some(Folder::AmdD3d12));
        assert_eq!(folder(Vendor::Other, "dx11"), None);
        assert!(Folder::AmdD3d12.path().is_some_and(|dir| dir.ends_with("AMD\\DxcCache")));
        assert!(Folder::AmdD3d11.path().is_some_and(|dir| dir.ends_with("AMD\\DxCache")));
        assert_eq!(cache_dir(Vendor::Amd), Folder::AmdD3d12.path(), "DxcCache carries the fixed cap");
        assert_eq!(cache_dir(Vendor::Nvidia), Folder::Nvidia.path());
    }

    #[test]
    fn amds_cache_is_full_from_90_percent_of_its_fixed_cap() {
        let cap = 16u64 << 30;
        let at = (cap * 9).div_ceil(10);
        assert!(full(amd(), at), "exactly 90%");
        assert!(!full(amd(), at - 1), "1 byte under");
        assert!(full(amd(), cap));
        assert!(!full(nvidia(), u64::MAX), "NVIDIA has no fixed cap");
        assert!(evicts(amd(), Vendor::Amd, "dx12"), "DxcCache carries the cap");
        assert!(!evicts(amd(), Vendor::Amd, "dx11"), "DxCache has none");
        assert!(!evicts(nvidia(), Vendor::Nvidia, "dx12") && !evicts(nvidia(), Vendor::Nvidia, "dx11"));
    }

    #[test]
    fn an_amd_listing_counts_subfolders_reads_file_ids_and_never_a_header() {
        let dir = temp_dir("amd-listing");
        parc(&dir, P1, 4_096);
        std::fs::create_dir_all(dir.join("sub").join("deeper")).unwrap();
        std::fs::write(dir.join("sub").join("deeper").join("x.bin"), [0u8; 100]).unwrap();
        let listing = list(&dir, Folder::AmdD3d12).unwrap();
        assert_eq!(listing.total, 4_196);
        assert_eq!(listing.files[P1].used, None);
        assert!(listing.files[P1].id.is_some(), "the NTFS file id");
        assert_eq!(list(&dir, Folder::Nvidia).unwrap().total, 4_096, "NVIDIA's folder stays one level");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_amd_game_whose_files_are_missing_or_made_again_is_trimmed() {
        let dir = temp_dir("amd-gone");
        parc(&dir, P1, 4_096);
        parc(&dir, P2, 8_192);
        let state = amd_compiled(&dir, &["dxc:2fa1c3d4"]);
        assert_eq!(state.warmed_files.len(), 2);
        let check = |state: &GameState| loss(state, amd(), None, list(&dir, Folder::AmdD3d12).as_ref(), 0);
        assert_eq!(check(&state), None, "all there");
        std::fs::remove_file(dir.join(P2)).unwrap();
        assert_eq!(check(&state), Some(CacheLoss::PartGone), "one file missing");
        std::fs::remove_file(dir.join(P1)).unwrap();
        parc(&dir, POTHER, 4_096);
        assert_eq!(check(&state), Some(CacheLoss::Gone), "another app's file doesn't count");
        parc(&dir, P1, 4_096);
        parc(&dir, P2, 8_192);
        let mut again = amd_compiled(&dir, &["dxc:2fa1c3d4"]);
        again.warmed_at_ms = Some(0);
        assert_eq!(check(&again), None, "the same files, whatever their creation time");
        again.warmed_files[0].id = again.warmed_files[0].id.map(|(volume, index)| (volume, index + 1));
        assert_eq!(check(&again), Some(CacheLoss::PartGone), "a file id that changed was made again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_restored_or_copied_back_after_the_compile_is_not_made_again_unless_written_since() {
        let was = |name: &str, id| WarmedFile { name: name.into(), len: 4_096, used: Some(1_000), created_ms: 5, id };
        let state = |file| GameState { warmed_files: vec![file], warmed_at_ms: Some(10_000), ..GameState::default() };
        let listed = |folder, name: &str, id, written: Option<i64>| Listing {
            folder: Some(folder),
            files: [(name.to_string(), CacheFile { len: 4_096, used: Some(1_000), created_ms: 50_000, id })].into(),
            written_ms: written.map(|written| (name.to_string(), written)).into_iter().collect(),
            total: 4_096,
        };
        let on_nvidia = |written| {
            let listing = listed(Folder::Nvidia, A, None, written);
            loss(&state(was(A, None)), nvidia(), None, Some(&listing), 0)
        };
        assert_eq!(on_nvidia(Some(20_000)), None, "created after the compile, last written before that");
        assert_eq!(on_nvidia(Some(60_000)), Some(CacheLoss::PartGone), "made again, then written");
        assert_eq!(on_nvidia(None), Some(CacheLoss::PartGone), "no write time read");
        let on_amd = |written| {
            let listing = listed(Folder::AmdD3d12, P1, Some((1, 2)), written);
            loss(&state(was(P1, Some((1, 1)))), amd(), None, Some(&listing), 0)
        };
        assert_eq!(on_amd(Some(20_000)), None, "a copy gets a new file id too");
        assert_eq!(on_amd(Some(60_000)), Some(CacheLoss::PartGone));
    }

    #[test]
    fn a_games_own_shader_cache_is_found_by_name_under_a_top_folders_saved_and_never_through_a_link() {
        let dir = temp_dir("own-cache");
        let pso = dir.join("Client").join("Saved").join("PSO");
        std::fs::create_dir_all(pso.join("OnLoad")).unwrap();
        std::fs::write(pso.join("OnLoad").join("Client_PCD3D_SM6.upipelinecache"), b"x").unwrap();
        std::fs::write(dir.join("D3DDriverByteCodeBlob_x.ushaderprecache"), b"x").unwrap();
        assert!(!keeps_own_cache(&dir), "one in the install folder itself, or a pipeline cache alone");
        std::fs::create_dir_all(pso.join("D3D12")).unwrap();
        std::fs::write(pso.join("D3D12").join("D3DDriverByteCodeBlob_V4318_B3.7_C0.ushaderprecache"), b"x").unwrap();
        assert!(keeps_own_cache(&dir));
        let linked = temp_dir("own-cache-link");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(linked.join("Client"))
            .arg(dir.join("Client"))
            .output()
            .is_ok_and(|out| out.status.success());
        if made {
            assert!(!keeps_own_cache(&linked), "behind a junction");
        }
        let _ = std::fs::remove_dir_all(&linked);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_full_amd_cache_turns_a_trim_into_full_and_keeps_what_is_compiled() {
        let dir = temp_dir("amd-full");
        parc(&dir, P1, 4_096);
        parc(&dir, P2, 4_096);
        let state = amd_compiled(&dir, &["dxc:2fa1c3d4"]);
        std::fs::remove_file(dir.join(P2)).unwrap();
        let listing = list(&dir, Folder::AmdD3d12);
        let cap = 16u64 << 30;
        assert_eq!(loss(&state, amd(), None, listing.as_ref(), cap - 1), Some(CacheLoss::Full));
        assert_eq!(loss(&state, amd(), None, listing.as_ref(), cap / 2), Some(CacheLoss::PartGone));
        assert!(!CacheLoss::Full.lost(), "its compiled set isn't reset, so nothing new is pending");
        std::fs::remove_file(dir.join(P1)).unwrap();
        let listing = list(&dir, Folder::AmdD3d12);
        assert_eq!(loss(&state, amd(), None, listing.as_ref(), cap), Some(CacheLoss::Full), "all gone, but full");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_run_that_saw_the_games_earlier_files_vanish_lost_them() {
        let file = CacheFile { len: 4_096, used: None, created_ms: 0, id: None };
        let listed = |names: &[&str]| Listing {
            folder: Some(Folder::AmdD3d12),
            files: names.iter().map(|name| (name.to_string(), file)).collect(),
            ..Listing::default()
        };
        let game = keys(&["dxc:2fa1c3d4"]);
        assert!(evicted(&listed(&[P1, P2]), &listed(&[P2]), &game));
        assert!(!evicted(&listed(&[P1, POTHER]), &listed(&[P1]), &game), "another app's file");
        assert!(
            !evicted(&listed(&[P1, POTHER]), &listed(&[P1]), &BTreeSet::new()),
            "no key known: no file is the game's"
        );
        assert!(!evicted(&listed(&[P1]), &listed(&[P1, P2]), &game));
        assert!(!evicted(&listed(&[P1]), &Listing::default(), &game), "a folder that couldn't be listed");
    }

    #[test]
    fn amds_key_is_fnv_1a_over_the_utf16_name_and_tells_case_apart() {
        assert_eq!(name_key("selftest.exe"), "dxc:207c35a9");
        assert_eq!(name_key("chrome.exe"), "dxc:3c98ec7d");
        assert_eq!(name_key("steamwebhelper.exe"), "dxc:7d588db3");
        assert_ne!(name_key("AMDTESTA.EXE"), name_key("amdtestA.exe"));
        assert!(keys_by_case(amd()) && !keys_by_case(nvidia()));
    }

    #[test]
    fn the_launched_case_comes_from_the_snapshot_entry() {
        let snapshot = vec![
            ("explorer.exe".to_string(), 4, 0),
            ("client-win64-shipping.exe".to_string(), 90, 4),
            ("Client-Win64-Shipping.exe".to_string(), 120, 4),
        ];
        let client = "Client-Win64-Shipping.exe";
        assert_eq!(launched_name(&snapshot, Some(90), client).as_deref(), Some("client-win64-shipping.exe"));
        assert_eq!(launched_name(&snapshot, Some(120), client).as_deref(), Some("Client-Win64-Shipping.exe"));
        assert_eq!(launched_name(&snapshot, Some(7), client).as_deref(), Some("client-win64-shipping.exe"), "by name");
        assert_eq!(launched_name(&snapshot, None, "Other.exe"), None);
    }

    #[test]
    fn growth_across_a_session_names_the_candidate_key_the_game_uses() {
        let file = |len| CacheFile { len, used: None, created_ms: 0, id: None };
        let listed = |files: &[(String, u64)]| Listing {
            folder: Some(Folder::AmdD3d12),
            files: files.iter().map(|(name, len)| (name.clone(), file(*len))).collect(),
            ..Listing::default()
        };
        let named = |key: &str| format!("{}.1.3.a0b1.0.parc", key.trim_start_matches("dxc:").trim_start_matches('0'));
        let cands = candidates(&["Client-Win64-Shipping.exe", "client-win64-shipping.exe", ""], Some("Client"));
        assert_eq!(cands.len(), 3, "an empty name is no candidate");
        let (upper, lower, ags) = (named(&cands[0].key), named(&cands[1].key), named(&cands[2].key));
        assert!(cands[2].ags && !cands[0].ags);
        let before = listed(&[(upper.clone(), 4_096), (lower.clone(), 4_096)]);
        let grew = listed(&[(upper.clone(), 8_192), (lower.clone(), 4_096)]);
        assert_eq!(evidence(&before, &grew, &cands).map(|k| k.name).as_deref(), Some("Client-Win64-Shipping.exe"));
        let made = listed(&[(upper.clone(), 8_192), (lower.clone(), 4_096), (ags, 4_096)]);
        assert_eq!(
            evidence(&before, &made, &cands).map(|k| k.name).as_deref(),
            Some("Client"),
            "a new file weighs most"
        );
        let other = listed(&[(upper, 4_096), (lower, 4_096), ("1234.1.3.a0b1.0.parc".into(), 9_999)]);
        assert_eq!(evidence(&before, &other, &cands), None, "other apps' keys are ignored");
        assert_eq!(evidence(&before, &before, &cands), None, "no growth keeps what was believed");
        assert_eq!(candidates(&["Game.exe", "Game.exe"], None).len(), 1, "one candidate per key");
    }

    #[test]
    fn an_unreal_games_ags_app_is_the_project_folder_above_binaries() {
        let exe = Path::new("D:\\Games\\Wuthering Waves Game\\Client\\Binaries\\Win64\\Client-Win64-Shipping.exe");
        assert_eq!(project_name(exe).as_deref(), Some("Client"));
        let nte = Path::new("C:\\NTE\\HTGame\\binaries\\Win64\\HTGame.exe");
        assert_eq!(project_name(nte).as_deref(), Some("HTGame"), "Binaries in any case");
        assert_eq!(project_name(Path::new("C:\\Games\\Game\\Game.exe")), None);
    }

    #[test]
    fn the_warm_is_staged_under_the_proven_name_then_the_launched_one_then_the_one_launched_then_on_disk() {
        let on_disk = "Client-Win64-Shipping.exe";
        let mut state = GameState::default();
        assert_eq!(staging_name(&state, None, on_disk), on_disk);
        assert_eq!(staging_name(&state, Some("client-win64-shipping.exe"), on_disk), "client-win64-shipping.exe");
        assert_eq!(staging_name(&state, Some("Launcher.exe"), on_disk), on_disk, "a launcher isn't the client");
        state.launched_name = "CLIENT-Win64-Shipping.exe".into();
        assert_eq!(staging_name(&state, Some("client-win64-shipping.exe"), on_disk), "CLIENT-Win64-Shipping.exe");
        let proven = |name: &str, ags| Some(GameKey { key: name_key(name), name: name.into(), ags, reachable: true });
        state.game_key = proven("client-WIN64-shipping.exe", false);
        assert_eq!(staging_name(&state, None, on_disk), "client-WIN64-shipping.exe", "evidence wins");
        state.game_key = proven("Client", true);
        assert_eq!(staging_name(&state, None, on_disk), "CLIENT-Win64-Shipping.exe", "an AGS key isn't an exe name");
        assert_eq!(
            warm_name(nvidia(), &state, Path::new("C:\\nowhere"), "bd2", on_disk),
            on_disk,
            "NVIDIA ignores case"
        );
    }

    #[test]
    fn a_proven_key_is_reached_by_its_exe_name_in_any_case_on_disk_or_by_the_ags_app_the_compiler_registers() {
        let key = |name: &str, ags| GameKey { key: name_key(name), name: name.into(), ags, reachable: false };
        let on_disk = "Client-Win64-Shipping.exe";
        assert!(reaches(&key("client-WIN64-shipping.exe", false), on_disk, None));
        assert!(!reaches(&key("Launcher.exe", false), on_disk, None), "a name that isn't the client on disk");
        assert!(reaches(&key("Client", true), on_disk, Some("Client")));
        assert!(!reaches(&key("Client", true), on_disk, None), "the AGS library Peebify ships missing or changed");
        assert!(fills(&key("Client", true), on_disk, "Client") && !fills(&key("Client", true), on_disk, ""));
        assert!(fills(&key(on_disk, false), on_disk, "") && !fills(&key(on_disk, false), on_disk, "Client"));
        assert!(!fills(&key("client-win64-shipping.exe", false), on_disk, ""), "the case the compile ran as");
    }

    #[test]
    fn a_compile_that_filled_another_key_than_the_games_proven_one_missed_it() {
        let dir = temp_dir("amd-missed");
        parc(&dir, P1, 4_096);
        let mut state = amd_compiled(&dir, &["dxc:2fa1c3d4"]);
        let listing = list(&dir, Folder::AmdD3d12);
        let check = |state: &GameState| loss(state, amd(), None, listing.as_ref(), 0);
        assert_eq!(check(&state), None);
        let key =
            |key: &str, name: &str, ags| Some(GameKey { key: key.into(), name: name.into(), ags, reachable: true });
        state.game_key = key("dxc:2fa1c3d4", "Game.exe", false);
        assert_eq!(check(&state), None, "the key the compile filled");
        state.game_key = key("dxc:12345678", "game.exe", false);
        assert_eq!(check(&state), Some(CacheLoss::Missed));
        assert!(starts_over(CacheLoss::Missed, false));
        let aimed = GameState { exe: "game.exe".into(), ..state.clone() };
        assert_eq!(check(&aimed), None, "the last compile ran under that name, so another would end the same way");
        state.game_key = key("dxc:12345678", "Client", true);
        assert_eq!(check(&state), Some(CacheLoss::Missed), "an AGS app the next compile registers");
        let registered = GameState { warmed_ags: "Client".into(), ..state.clone() };
        assert_eq!(check(&registered), None, "the last compile registered it");
        state.game_key.as_mut().unwrap().reachable = false;
        assert_eq!(check(&state), None, "an AGS app no compile can register: compiling again wouldn't reach it");
        state.game_key = key("dxc:12345678", "game.exe", false);
        let dx11 = GameState { api: "dx11".into(), ..state.clone() };
        assert_eq!(
            loss(&dx11, amd(), None, list(&dir, Folder::AmdD3d11).as_ref(), 0),
            None,
            "DxCache keys aren't learned"
        );
        let nvidia_list = list(&dir, Folder::Nvidia);
        assert_eq!(loss(&state, nvidia(), None, nvidia_list.as_ref(), 0), Some(CacheLoss::Gone), "not on NVIDIA");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_is_readable_only_when_its_entry_and_its_target_are_there() {
        let dir = temp_dir("link");
        let (target, link) = (dir.join("target"), dir.join("link"));
        std::fs::create_dir(&target).unwrap();
        assert!(readable(&target) && !link_missing(&target));
        assert!(
            !readable(&dir.join("missing")) && !link_missing(&dir.join("missing")),
            "no folder yet isn't a broken link"
        );
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&target)
            .output()
            .is_ok_and(|out| out.status.success());
        if made {
            assert!(readable(&link));
            std::fs::remove_dir(&target).unwrap();
            assert!(!readable(&link) && link_missing(&link), "a junction to a folder that is gone");
            assert!(list(&link, Folder::Nvidia).is_none(), "and it can't be listed");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn intel() -> Caps {
        gpu::caps(Vendor::Intel)
    }

    const I1: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn intels_file_names_are_their_own_key_in_one_folder_for_both_apis() {
        assert_eq!(intel_key(I1).as_deref(), Some(I1));
        assert_eq!(intel_key(&I1.to_ascii_uppercase()).as_deref(), Some(I1), "in lower case");
        assert_eq!(intel_key(&I1[1..]), None, "63 digits");
        assert_eq!(intel_key(&format!("{I1}0")), None, "65 digits");
        assert_eq!(intel_key(&format!("{}g", &I1[1..])), None, "not hex");
        assert_eq!((intel_key(A), nvidia_key(I1), amd_key(I1, true)), (None, None, None));
        assert_eq!(
            (folder(Vendor::Intel, "dx11"), folder(Vendor::Intel, "dx12")),
            (Some(Folder::Intel), Some(Folder::Intel))
        );
        assert!(Folder::Intel.path().is_some_and(|dir| dir.ends_with("LocalLow\\Intel\\ShaderCache")));
        assert_eq!(cache_dir(Vendor::Intel), Folder::Intel.path());
        assert!(!evicts(intel(), Vendor::Intel, "dx12") && !full(intel(), u64::MAX), "no cap on the whole folder");
        let launched = GameState { launched_name: "game.EXE".into(), ..GameState::default() };
        assert_eq!(
            warm_name(intel(), &launched, Path::new("C:\\nowhere"), "bd2", "Game.exe"),
            "game.EXE",
            "as launched"
        );
    }

    #[test]
    fn an_intel_listing_reads_sizes_alone() {
        let dir = temp_dir("intel-listing");
        std::fs::write(dir.join(I1), vec![0u8; 4_096]).unwrap();
        std::fs::write(dir.join("index.bin"), [0u8; 10]).unwrap();
        let listing = list(&dir, Folder::Intel).unwrap();
        assert_eq!((listing.total, listing.files.len()), (4_106, 1));
        assert!(listing.files[I1].used.is_none() && listing.files[I1].id.is_none(), "never a header or a file id");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn intel_state(len: u64) -> GameState {
        let file = WarmedFile { name: I1.into(), len, used: None, created_ms: 5, id: None };
        GameState { warmed_files: vec![file], warmed_at_ms: Some(1), ..GameState::default() }
    }

    fn intel_listing(len: Option<u64>) -> Listing {
        let file = |len| (I1.to_string(), CacheFile { len, used: None, created_ms: 9, id: None });
        let files = len.map(file).into_iter().collect();
        Listing { folder: Some(Folder::Intel), files, total: len.unwrap_or(0), ..Listing::default() }
    }

    #[test]
    fn an_intel_game_is_trimmed_by_size_alone_and_its_own_full_cache_never_starts_a_compile_over() {
        let at = ((512 * MIB) * 9).div_ceil(10);
        let check = |was: u64, now: Option<u64>| loss(&intel_state(was), intel(), None, Some(&intel_listing(now)), 0);
        assert_eq!(check(100 * MIB, Some(100 * MIB)), None);
        assert_eq!(check(100 * MIB, Some(90 * MIB)), None, "written again a little smaller isn't a trim");
        assert_eq!(check(100 * MIB, Some(74 * MIB)), Some(CacheLoss::PartGone), "a quarter smaller");
        assert_eq!(check(100 * MIB, None), Some(CacheLoss::Gone));
        assert_eq!(check(100 * MIB, Some(at)), None, "an untrimmed file at its cap gets no verdict, as on AMD");
        assert_eq!(check(at, Some(at)), None, "a compile that filled the game's share isn't a warning");
        assert_eq!(check(100 * MIB, Some(at - 1)), None);
        assert_eq!(check(512 * MIB, Some(300 * MIB)), Some(CacheLoss::GameFull), "trimmed after the compile filled it");
        assert_eq!(check(512 * MIB, None), Some(CacheLoss::Gone), "a file that is gone wasn't trimmed by the cap");
        assert!(!CacheLoss::GameFull.lost() && !starts_over(CacheLoss::GameFull, false), "no background compile loop");
        assert!(starts_over(CacheLoss::GameFull, true));
        assert_eq!(CacheLoss::GameFull.code(), "gameFull");
        assert!(game_full(intel(), at) && !game_full(intel(), at - 1));
        assert!(!game_full(amd(), u64::MAX) && !game_full(nvidia(), u64::MAX), "only Intel caps each game");
    }

    #[test]
    fn older_drivers_bin_and_toc_pairs_are_keyed_by_their_name() {
        assert_eq!(legacy_key("Game_ABC123.bin").as_deref(), Some("nvdx:game_abc123"));
        assert_eq!(legacy_key("game_abc123.TOC").as_deref(), Some("nvdx:game_abc123"), "the pair shares its key");
        assert_eq!(legacy_key(".bin"), None);
        assert_eq!(legacy_key("Game.nvph"), None);
        assert_eq!(legacy_key("Game"), None);
    }

    #[test]
    fn the_older_drivers_folder_is_picked_only_when_it_holds_the_newest_file() {
        let dir = temp_dir("legacy");
        let (current, legacy) = (dir.join("Local").join("DXCache"), dir.join("LocalLow").join("DXCache"));
        std::fs::create_dir_all(current.join("sub")).unwrap();
        std::fs::create_dir_all(&legacy).unwrap();
        let at = |path: &Path, secs: u64| {
            let file = std::fs::File::create(path).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
        };
        at(&current.join(A), 1_000);
        at(&legacy.join("game.bin"), 2_000);
        assert_eq!(pick_nvidia(current.clone(), Some(legacy.clone())), (legacy.clone(), true));
        at(&current.join("sub").join("x.bin"), 3_000);
        assert_eq!(pick_nvidia(current.clone(), Some(legacy.clone())), (current.clone(), false), "a subfolder counts");
        assert_eq!(pick_nvidia(current.clone(), None), (current.clone(), false));
        assert_eq!(pick_nvidia(current.clone(), Some(dir.join("missing"))), (current, false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------ Shader Graphics API Tests ------------

    fn launch(choice: Option<&str>, args: &[&str]) -> Launch {
        Launch { choice: choice.map(str::to_string), args: args.iter().map(|arg| arg.to_string()).collect() }
    }

    #[test]
    fn an_api_flag_in_the_players_own_arguments_decides_and_the_last_one_wins() {
        let args = |list: &[&str]| list.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
        assert_eq!(forced_api(&args(&["-popupwindow", "-force-d3d12"])), Some(("dx12", "-force-d3d12".into())));
        assert_eq!(forced_api(&args(&["-DX11"])), Some(("dx11", "-DX11".into())), "any case, Unreal's spelling too");
        assert_eq!(forced_api(&args(&["-force-vulkan", "-force-d3d11"])), Some(("dx11", "-force-d3d11".into())));
        assert_eq!(forced_api(&args(&["-screen-fullscreen", "0"])), None);
        let forced = launch(Some("dx11"), &["-force-d3d11"]);
        assert_eq!(planned_api(&forced, &seen(Some(("dx12", forced.clone())), &[]), Some("dx12")), "dx11");
    }

    fn seen(run: Option<(&str, Launch)>, build: &[&str]) -> ApiSeen {
        let last_run = run.map(|(api, launch)| LastRun { api: api.into(), log: "1:1".into(), launch: Some(launch) });
        ApiSeen { launched: None, last_run, build: build.iter().map(|api| api.to_string()).collect() }
    }

    #[test]
    fn the_planned_api_follows_mods_then_arguments_then_the_last_run_launched_the_same_way() {
        let forced = launch(Some("dx11"), &["-force-d3d11"]);
        let dx12 = launch(Some("dx12"), &["-use-d3d12"]);
        let plain = launch(Some("dx11"), &[]);
        let none = launch(None, &[]);
        let ran12 = |launch: &Launch| seen(Some(("dx12", launch.clone())), &[]);
        assert_eq!(planned_api(&forced, &ran12(&forced), Some("vulkan")), "dx11", "mods force DirectX 11");
        assert_eq!(planned_api(&dx12, &seen(Some(("dx11", dx12.clone())), &[]), None), "dx12", "an argument decides");
        assert_eq!(planned_api(&plain, &ran12(&plain), None), "dx12", "no argument: the game's own setting ran");
        assert_eq!(planned_api(&plain, &ran12(&dx12), None), "dx11", "a run launched another way says nothing");
        assert_eq!(planned_api(&plain, &ran12(&forced), None), "dx11", "nor does one with mods on");
        assert_eq!(planned_api(&plain, &seen(None, &["dx12"]), None), "dx11", "the choice before the build");
        let dna = launch(Some("dx12"), &[]);
        assert_eq!(planned_api(&dna, &ApiSeen::default(), None), "dx12", "a choice that passes nothing still counts");
        assert_eq!(planned_api(&none, &ran12(&none), Some("dx11")), "dx12", "a game without a choice");
        let elsewhere = LastRun { api: "dx12".into(), ..LastRun::default() };
        let unlaunched = ApiSeen { last_run: Some(elsewhere), ..ApiSeen::default() };
        assert_eq!(planned_api(&none, &unlaunched, Some("dx11")), "dx12", "launched elsewhere, with nothing to differ");
        assert_eq!(planned_api(&plain, &unlaunched, None), "dx11", "a choice needs the run to have come from it");
        assert_eq!(planned_api(&none, &seen(None, &["gl", "vulkan"]), Some("vulkan")), "vulkan", "the profile's own");
        assert_eq!(planned_api(&none, &seen(None, &["gl", "dx12", "dx11"]), None), "dx12", "the build's first");
        assert_eq!(planned_api(&none, &seen(None, &["gl"]), None), "dx11");
    }

    #[test]
    fn a_game_lists_its_current_api_first_then_each_other_directx_one_it_can_run() {
        let chosen = json!({ "graphicsApiArgs": { "dx11": [], "dx12": ["-dx12"] }, "shaders": { "engine": "unity" } });
        assert_eq!(profile_apis(&chosen, "dx12"), vec!["dx12", "dx11"]);
        let modded = json!({ "mods": { "forceDx11Args": ["-force-d3d11"] }, "shaders": { "engine": "unity", "api": "vulkan" } });
        assert_eq!(profile_apis(&modded, "vulkan"), vec!["vulkan", "dx11"]);
        assert_eq!(profile_apis(&modded, "dx11"), vec!["dx11"]);
        assert_eq!(profile_apis(&json!({ "shaders": { "engine": "unity", "api": "dx11" } }), "dx11"), vec!["dx11"]);
    }

    #[test]
    fn what_was_seen_round_trips_through_the_state_and_an_older_state_loads_without_it() {
        let api_seen = seen(Some(("vulkan", launch(None, &[]))), &["dx11", "vulkan"]);
        let state = GameState { api_seen, ..GameState::default() };
        let text = serde_json::to_string(&state).unwrap();
        assert!(text.contains(r#""apiSeen":{"launched":null,"lastRun":{"api":"vulkan","log":"1:1""#));
        let back: GameState = serde_json::from_str(&text).unwrap();
        assert_eq!(back.api_seen, state.api_seen);
        let older: GameState = serde_json::from_str(r#"{"driver":"d","api":"dx11"}"#).unwrap();
        assert_eq!(older.api_seen, ApiSeen::default());
    }

    #[test]
    fn a_vulkan_games_cache_is_its_copy_of_unitys_file_and_its_next_run_judges_the_handover() {
        let dir = temp_dir("pso");
        let gpu = Gpu {
            vendor: Vendor::Nvidia,
            name: String::new(),
            luid: 0,
            ids: (0x10de, 0, 0),
            memory: 0,
            driver_id: "d".into(),
            driver_version: String::new(),
        };
        let mut state = GameState { api: "vulkan".into(), driver: "d".into(), ..GameState::default() };
        assert_eq!(cache_loss("v", &dir, &state, &gpu), None, "nothing was handed over yet");
        state.pso.handed = "9:1".into();
        assert_eq!(cache_loss("v", &dir, &state, &gpu), Some(CacheLoss::Gone), "the copy is gone");
        std::fs::write(dir.join(unity::PSO_PENDING), b"pso").unwrap();
        assert_eq!(cache_loss("v", &dir, &state, &gpu), None);
        (state.pso.delivered_ms, state.pso.header, state.complete_ms) = (Some(7), "aa".into(), Some(5));
        let mut refused = state.clone();
        judge_pso(&mut refused, false);
        assert_eq!((refused.pso.delivered_ms, refused.pso.refused.as_str()), (None, "aa"));
        assert_eq!(refused.reach, Some(Reach { compile_ms: 5, reached: false }), "the page says it never reached");
        judge_pso(&mut state, true);
        assert_eq!((state.pso.refused.as_str(), state.reach.map(|reach| reach.reached)), ("", Some(true)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
