// ------------ Kept Cache Files ------------
// On AMD a compiled game's DxcCache files are kept aside as hard links, so an eviction at the cap removes only names
// that come back before the game or a compile runs. Off unless turned on, and it never fails a compile or a launch.

use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use peebify_helpers::common::process::list_processes;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use windows_sys::Win32::Storage::FileSystem::FILE_WRITE_ATTRIBUTES;

use crate::backend::library::game_profiles;
use crate::backend::system::host;
use super::ShaderService;
use super::api::api_for;
use super::cache::{self, CacheFile, Folder, Listing, SHARE_ALL};
use super::gpu::{Caps, Gpu};
use super::holders;
use super::library::write_atomic;
use super::recorder::RECORD_SETTLE;
use super::status::{game_dir, load_state, GameState};

pub(super) const KEPT_DIR: &str = "kept";
const KEPT_FILE: &str = "kept.json";
const RADEON_OVERLAY: &str = "AMDRSSrcExt.exe";

static TURN: Mutex<()> = Mutex::new(());

// Takes the lock that lets only one keep, put back or release run at a time.
fn turn() -> std::sync::MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(|p| p.into_inner())
}

// ------------ The Record ------------
// kept.json, written atomically: the driver and each link's name, NTFS file id and length. Only a link with its
// recorded id is ever removed or put back, so nothing Peebify didn't link is touched.
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Kept {
    pub(super) driver: String,
    pub(super) files: Vec<KeptFile>,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(rename_all = "camelCase")]
pub(super) struct KeptFile {
    pub(super) name: String,
    pub(super) id: (u32, u64),
    pub(super) len: u64,
}

// Reads the game's kept record, or an empty one when it is missing or damaged.
pub(super) fn load(dir: &Path) -> Kept {
    let bytes = std::fs::read(dir.join(KEPT_FILE)).ok();
    bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

// Saves the kept record, removing it and the empty kept folder when nothing is kept.
fn save(dir: &Path, kept: &Kept) {
    let path = dir.join(KEPT_FILE);
    let saved = match kept.files.is_empty() {
        true => {
            let _ = std::fs::remove_dir(dir.join(KEPT_DIR));
            std::fs::remove_file(&path).or_else(|e| if e.kind() == ErrorKind::NotFound { Ok(()) } else { Err(e) })
        }
        false => serde_json::to_vec_pretty(kept)
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_atomic(&path, &bytes)),
    };
    if let Err(e) = saved {
        log::warn!("shaders: {} couldn't be saved ({e})", path.display());
    }
}

// Tells whether the kept link is still the very file the record names.
fn linked(kept_dir: &Path, file: &KeptFile) -> bool {
    cache::file_id(&kept_dir.join(&file.name)) == Some(file.id)
}

// ------------ Where Links Can Be Made ------------
// Hard links need one NTFS volume: DxcCache has to be a real folder, with no junction or link on it or on any folder
// above it, and on the same volume as the game's data folder, both judged by their final paths.

// Returns the volume a folder is on, or nothing when it cannot be read.
fn volume(dir: &Path) -> Option<u32> {
    cache::file_id(dir).map(|(volume, _)| volume)
}

// Returns a path in lowercase without its long-path prefix or trailing slash, for comparing.
fn plain_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.strip_prefix(r"\\?\").unwrap_or(&text).trim_end_matches('\\').to_lowercase()
}

// Tells whether a folder is reached with no junction or link on it or above it.
fn real_folder(dir: &Path) -> bool {
    std::fs::canonicalize(dir).is_ok_and(|real| plain_path(&real) == plain_path(dir))
}

// Tells whether links can be made, needing a real folder on the same known volume as the data folder.
fn fits(real: bool, cache_volume: Option<u32>, data_volume: Option<u32>) -> bool {
    real && cache_volume.is_some() && cache_volume == data_volume
}

// Tells whether hard links can be made between the cache folder and the game's data folder.
pub(super) fn usable(cache: &Path, data: &Path) -> bool {
    fits(real_folder(cache), volume(cache), volume(data))
}

// ------------ Which Files Are The Game's Own ------------
// The game's files are those of its learned keys and of the key a launch proved, less any key another game holds too.

// Returns the game's cache keys and its proven launch key, less any key another game holds too.
pub(super) fn own_keys(state: &GameState, others: &[GameState]) -> BTreeSet<String> {
    let keys = |state: &GameState| -> BTreeSet<String> {
        state.cache_keys.iter().cloned().chain(state.game_key.as_ref().map(|game| game.key.clone())).collect()
    };
    let shared: BTreeSet<String> = others.iter().flat_map(keys).collect();
    keys(state).into_iter().filter(|key| !shared.contains(key)).collect()
}

// Tells whether a DxcCache file name belongs to one of the game's own keys.
fn owned(name: &str, own: &BTreeSet<String>) -> bool {
    Folder::AmdD3d12.key(name).is_some_and(|key| own.contains(&key))
}

// ------------ Keeping Files Aside ------------
// After a complete compile and when the game closes, each of its DxcCache files is linked into kept unless already
// there; stale links go, and one held open without delete sharing stays for next time, naming the program holding it.
#[derive(Default, Debug)]
pub(super) struct Held {
    pub(super) count: usize,
    pub(super) holders: BTreeSet<String>,
}

// Returns the name to show for a program holding a file, calling the Radeon overlay by name.
pub(super) fn holder_name(exe: &str) -> String {
    match exe.eq_ignore_ascii_case(RADEON_OVERLAY) {
        true => "the Radeon overlay".into(),
        false => exe.to_string(),
    }
}

// Returns the names of the programs holding a file open, empty when Windows cannot tell.
fn holder_names(path: &Path) -> Vec<String> {
    let Some(pids) = holders::holders(path) else {
        return Vec::new();
    };
    let processes = list_processes();
    let name = |pid: &usize| processes.iter().find(|(_, id, _)| *id as usize == *pid).map(|(name, ..)| name.as_str());
    pids.iter().filter_map(name).map(holder_name).collect()
}

// Removes a link and tells whether it is gone, noting who holds it when it cannot be removed.
fn remove_link(path: &Path, held: &mut Held) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => true,
        Err(_) => {
            held.count += 1;
            held.holders.extend(holder_names(path));
            false
        }
    }
}

// Links the game's cache files into the kept folder and drops stale links, returning what stays held.
pub(super) fn keep(cache: &Path, kept_dir: &Path, listing: &Listing, own: &BTreeSet<String>, kept: &mut Kept) -> Held {
    let mut held = Held::default();
    kept.files.retain(|file| {
        linked(kept_dir, file) && (owned(&file.name, own) || !remove_link(&kept_dir.join(&file.name), &mut held))
    });
    let mut files: Vec<(&String, &CacheFile)> = listing.files.iter().filter(|(name, _)| owned(name, own)).collect();
    files.sort_by(|a, b| a.0.cmp(b.0));
    for (name, file) in files {
        let Some(id) = file.id else {
            continue;
        };
        let link = kept_dir.join(name);
        if let Some(at) = kept.files.iter().position(|was| was.name == *name) {
            let ours = linked(kept_dir, &kept.files[at]);
            if ours && kept.files[at].id == id {
                kept.files[at].len = file.len;
                continue;
            }
            if ours && !remove_link(&link, &mut held) {
                continue;
            }
            kept.files.remove(at);
        }
        if std::fs::symlink_metadata(&link).is_ok() || std::fs::create_dir_all(kept_dir).is_err() {
            continue;
        }
        if std::fs::hard_link(cache.join(name), &link).is_err() {
            continue;
        }
        if let Some(now) = cache::file_id(&link) {
            kept.files.push(KeptFile { name: name.clone(), id: now, len: file.len });
        }
    }
    held
}

// ------------ Putting Files Back ------------
// Before every launch and compile, a kept file whose name is gone is linked back, never over a name that is there, with
// only its access time set to now, so the driver's next trim takes other files first.

// Links kept files back into the cache where their names are gone and returns how many went back.
pub(super) fn put_back(cache: &Path, kept_dir: &Path, kept: &Kept) -> usize {
    let mut back = 0;
    for file in &kept.files {
        let name = cache.join(&file.name);
        if std::fs::symlink_metadata(&name).is_ok() || !linked(kept_dir, file) {
            continue;
        }
        if std::fs::hard_link(kept_dir.join(&file.name), &name).is_ok() {
            touch(&name);
            back += 1;
        }
    }
    back
}

// Sets a file's last access time to now so the driver's next trim takes other files first.
fn touch(path: &Path) {
    let opened = std::fs::OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES).share_mode(SHARE_ALL).open(path);
    if let Ok(file) = opened {
        let _ = file.set_times(std::fs::FileTimes::new().set_accessed(SystemTime::now()));
    }
}

// ------------ Letting Go ------------
// The links go, never the driver's files, on a driver change, a card without use for them, Clear, or a reset cache (no
// kept name left and the cache under half its cap, which an eviction never leaves).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Release {
    Card,
    Driver,
    Reset,
    Cleared,
}

impl Release {
    // Returns the reason the log gives for letting the kept files go.
    fn why(self) -> &'static str {
        match self {
            Release::Card => "the graphics card has no use for compiled files kept aside",
            Release::Driver => "the graphics driver changed",
            Release::Reset => "the driver's shader cache was reset",
            Release::Cleared => "it was cleared",
        }
    }
}

// Tells whether the driver's cache was reset, with no kept name left and the cache under half its cap.
pub(super) fn was_reset(kept: &Kept, listing: &Listing, caps: Caps) -> bool {
    let half = caps.fixed_cap_bytes.unwrap_or(0) / 2;
    !kept.files.iter().any(|file| listing.files.contains_key(&file.name)) && listing.total < half
}

// Returns why the kept files should be let go on this card, driver or cache, or nothing to keep them.
pub(super) fn release_for(gpu: &Gpu, kept: &Kept, listing: Option<&Listing>) -> Option<Release> {
    let caps = gpu.caps();
    let driver_changed = !gpu.driver_id.is_empty() && !kept.driver.is_empty() && gpu.driver_id != kept.driver;
    if !caps.keep_aside {
        Some(Release::Card)
    } else if driver_changed {
        Some(Release::Driver)
    } else {
        listing.filter(|listing| was_reset(kept, listing, caps)).map(|_| Release::Reset)
    }
}

// Removes every kept link Peebify made, returning the ones another program still holds open.
pub(super) fn release(kept_dir: &Path, kept: &mut Kept) -> Held {
    let mut held = Held::default();
    kept.files.retain(|file| linked(kept_dir, file) && !remove_link(&kept_dir.join(&file.name), &mut held));
    held
}

// Lets every kept file of a game go, saves the record and logs why.
fn let_go(game_id: &str, dir: &Path, kept: &mut Kept, why: Release) {
    let had = kept.files.len();
    let held = release(&dir.join(KEPT_DIR), kept);
    save(dir, kept);
    log::info!("shaders: {game_id}: {}, so the {had} compiled files kept aside for it were let go", why.why());
    note_held(game_id, &held);
}

// Logs which programs hold kept files open so they go later, and nothing when none are held.
fn note_held(game_id: &str, held: &Held) {
    if held.count == 0 {
        return;
    }
    let by = match held.holders.is_empty() {
        true => "another program".to_string(),
        false => held.holders.iter().cloned().collect::<Vec<_>>().join(", "),
    };
    log::info!("shaders: {game_id}: {} kept files are held open by {by}, so they go later", held.count);
}

// Lets every file kept aside for a game go, as Clear asks.
pub(super) fn clear_kept(game_id: &str, dir: &Path) {
    let _turn = turn();
    let mut kept = load(dir);
    if !kept.files.is_empty() {
        let_go(game_id, dir, &mut kept, Release::Cleared);
    }
}

// ------------ What The Cache Holds With Its Kept Files ------------
// A kept file whose name was removed still counts, since it goes back before the game runs; after a reset kept files
// count for nothing. The page shows what is kept and how much only the kept links hold.

// Returns the cache listing with kept files whose names were removed added back, or nothing if none count.
pub(super) fn with_kept(
    listing: &Listing,
    kept: &Kept,
    caps: Caps,
    linked: impl Fn(&KeptFile) -> bool,
) -> Option<Listing> {
    let usable = listing.folder == Some(Folder::AmdD3d12) && !kept.files.is_empty() && !was_reset(kept, listing, caps);
    let missing: Vec<&KeptFile> = match usable {
        true => kept.files.iter().filter(|file| !listing.files.contains_key(&file.name) && linked(file)).collect(),
        false => Vec::new(),
    };
    if missing.is_empty() {
        return None;
    }
    let mut seen = listing.clone();
    for file in missing {
        seen.files.insert(file.name.clone(), CacheFile { len: file.len, used: None, created_ms: 0, id: Some(file.id) });
    }
    Some(seen)
}

// Returns the cache listing as it will be once kept files go back, or nothing when nothing is added.
pub(super) fn seen_with_kept(dir: &Path, listing: &Listing, caps: Caps) -> Option<Listing> {
    let kept = caps.keep_aside.then(|| load(dir)).filter(|kept| !kept.files.is_empty())?;
    let kept_dir = dir.join(KEPT_DIR);
    with_kept(listing, &kept, caps, |file| linked(&kept_dir, file))
}

// Returns what the Shaders page shows of the game's kept files, read against the cache right now.
pub(super) fn kept_now(dir: &Path) -> Value {
    kept_json(dir, cache::listing(Folder::AmdD3d12).as_deref())
}

// Returns the bytes kept for a game and how much only the kept links hold, or null when nothing is kept.
pub(super) fn kept_json(dir: &Path, listing: Option<&Listing>) -> Value {
    let kept = load(dir);
    if kept.files.is_empty() {
        return Value::Null;
    }
    let held_here = |l: &Listing, file: &KeptFile| l.files.get(&file.name).is_none_or(|now| now.id != Some(file.id));
    let outside = |file: &&KeptFile| listing.is_some_and(|l| held_here(l, file));
    json!({
        "bytes": kept.files.iter().map(|file| file.len).sum::<u64>(),
        "outside": kept.files.iter().filter(outside).map(|file| file.len).sum::<u64>(),
    })
}

// ------------ When ------------
// Files go back before every Peebify launch and every compile, are kept after a complete compile and once a closed
// game has settled, and are let go on a new driver or card, or a Clear.
impl ShaderService {
    // Puts the game's kept files back in the cache before a launch or compile, off the async threads.
    pub(super) async fn put_back(self: &Arc<Self>, game_id: &str) {
        let id = game_id.to_string();
        self.blocking(move |service| service.put_back_now(&id)).await;
    }

    // Keeps the game's cache files aside after a complete compile, off the async threads.
    pub(super) async fn keep_aside(self: &Arc<Self>, game_id: &str) {
        let id = game_id.to_string();
        self.blocking(move |service| service.keep_now(&id)).await;
    }

    // Keeps the game's cache files aside once its closed session has settled, without waiting for it.
    pub(super) fn keep_after_session(&self, game_id: &str) {
        let (app, id) = (self.app.clone(), game_id.to_string());
        host::spawn(async move {
            tokio::time::sleep(RECORD_SETTLE).await;
            super::service(&app).keep_aside(&id).await;
        });
    }

    // Lets go, in the background, the kept files of every game whose card or driver no longer fits them.
    pub(super) fn sweep_kept(&self) {
        let app = self.app.clone();
        host::spawn_blocking(move || {
            let service = super::service(&app);
            for id in game_profiles::shader_game_ids() {
                service.release_stale(id);
            }
        });
    }

    // Lets the game's kept files go when the card has no use for them or the driver changed.
    fn release_stale(&self, game_id: &str) {
        let _turn = turn();
        let dir = game_dir(&self.app, game_id);
        let mut kept = load(&dir);
        let Some(gpu) = self.gpu().filter(|_| !kept.files.is_empty()) else {
            return;
        };
        if let Some(why) = release_for(&gpu, &kept, None) {
            let_go(game_id, &dir, &mut kept, why);
        }
    }

    // Links the game's kept files back into the cache, first letting them go if they no longer fit.
    fn put_back_now(&self, game_id: &str) {
        let _turn = turn();
        let dir = game_dir(&self.app, game_id);
        let mut kept = load(&dir);
        let Some(gpu) = self.gpu().filter(|_| !kept.files.is_empty()) else {
            return;
        };
        let Some(cache) = Folder::AmdD3d12.path() else {
            return;
        };
        let listing = cache::list(&cache, Folder::AmdD3d12);
        if let Some(why) = release_for(&gpu, &kept, listing.as_ref()) {
            return let_go(game_id, &dir, &mut kept, why);
        }
        if !usable(&cache, &dir) {
            return;
        }
        let back = put_back(&cache, &dir.join(KEPT_DIR), &kept);
        if back > 0 {
            cache::forget_cache_used();
            log::info!("shaders: {game_id}: put {back} compiled files the AMD driver had removed back in its cache");
        }
    }

    // Keeps the game's Direct3D 12 cache files aside on AMD when the folders allow hard links.
    fn keep_now(&self, game_id: &str) {
        let _turn = turn();
        let Some(gpu) = self.gpu().filter(|gpu| gpu.caps().keep_aside) else {
            return;
        };
        let dir = game_dir(&self.app, game_id);
        let state = load_state(&dir);
        let api = api_for(&self.app, game_id, game_profiles::profile(game_id), &state);
        let Some(cache) = Folder::AmdD3d12.path().filter(|_| api == "dx12") else {
            return;
        };
        if !usable(&cache, &dir) {
            log::debug!("shaders: {game_id}: DxcCache isn't a plain folder on the data folder's drive, so none is kept");
            return;
        }
        let Some(listing) = cache::list(&cache, Folder::AmdD3d12) else {
            return;
        };
        let mut kept = load(&dir);
        if let Some(why) = release_for(&gpu, &kept, None) {
            let_go(game_id, &dir, &mut kept, why);
        }
        let others: Vec<GameState> = game_profiles::shader_game_ids()
            .filter(|id| *id != game_id)
            .map(|id| load_state(&game_dir(&self.app, id)))
            .collect();
        let own = own_keys(&state, &others);
        if own.is_empty() && kept.files.is_empty() {
            return;
        }
        if !gpu.driver_id.is_empty() {
            kept.driver = gpu.driver_id.clone();
        }
        let held = keep(&cache, &dir.join(KEPT_DIR), &listing, &own, &mut kept);
        save(&dir, &kept);
        let bytes: u64 = kept.files.iter().map(|file| file.len).sum();
        log::info!("shaders: {game_id}: {} compiled files ({bytes} bytes) are kept aside", kept.files.len());
        note_held(game_id, &held);
    }
}

#[cfg(test)]
mod tests {
    use crate::backend::shaders::cache::{loss, CacheLoss, GameKey, WarmedFile};
    use crate::backend::shaders::gpu::{self, Vendor};
    use super::*;

    const A: &str = "1a2b3c4d.1.2.3.0.parc";
    const B: &str = "1a2b3c4d.1.2.3.1.parc";
    const OTHER: &str = "99.1.2.3.0.parc";

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-kept-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("DxcCache")).unwrap();
        std::fs::create_dir_all(dir.join("game")).unwrap();
        dir
    }

    fn listed(cache: &Path) -> Listing {
        cache::list(cache, Folder::AmdD3d12).unwrap()
    }

    fn own() -> BTreeSet<String> {
        ["dxc:1a2b3c4d".to_string()].into()
    }

    fn amd(driver: &str) -> Gpu {
        Gpu {
            vendor: Vendor::Amd,
            name: "Radeon".into(),
            luid: 1,
            ids: (0x1002, 0x744c, 0),
            memory: 0,
            driver_id: driver.into(),
            driver_version: String::new(),
        }
    }

    #[test]
    fn a_kept_file_goes_back_as_the_same_file_and_never_over_a_name_that_is_there() {
        let dir = temp_dir("back");
        let (cache, kept_dir) = (dir.join("DxcCache"), dir.join("game").join(KEPT_DIR));
        std::fs::write(cache.join(A), vec![1; 4096]).unwrap();
        std::fs::write(cache.join(B), vec![2; 2048]).unwrap();
        std::fs::write(cache.join(OTHER), vec![3; 1024]).unwrap();
        let mut kept = Kept::default();
        let held = keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        assert_eq!((held.count, kept.files.len()), (0, 2), "another app's file isn't kept");
        let id = cache::file_id(&cache.join(A)).unwrap();
        assert_eq!(kept.files.iter().find(|file| file.name == A).map(|file| (file.id, file.len)), Some((id, 4096)));
        std::fs::remove_file(cache.join(A)).unwrap();
        std::fs::remove_file(cache.join(B)).unwrap();
        std::fs::write(cache.join(B), vec![9; 16]).unwrap();
        assert_eq!(put_back(&cache, &kept_dir, &kept), 1, "only the name that is gone");
        assert_eq!(cache::file_id(&cache.join(A)), Some(id), "the same file, so the compile stays on record");
        assert_eq!(std::fs::read(cache.join(B)).unwrap(), vec![9; 16], "a name that is there is never replaced");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_made_again_replaces_its_link_and_a_link_someone_else_made_is_left_alone() {
        let dir = temp_dir("again");
        let (cache, kept_dir) = (dir.join("DxcCache"), dir.join("game").join(KEPT_DIR));
        std::fs::write(cache.join(A), vec![1; 4096]).unwrap();
        let mut kept = Kept::default();
        keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        assert_eq!(kept.files.len(), 1);
        std::fs::remove_file(cache.join(A)).unwrap();
        std::fs::remove_file(kept_dir.join(A)).unwrap();
        std::fs::write(kept_dir.join(A), b"not ours").unwrap();
        std::fs::write(cache.join(A), vec![2; 8192]).unwrap();
        keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        assert!(kept.files.is_empty(), "the stale record goes, and a file Peebify didn't link isn't replaced");
        assert_eq!(std::fs::read(kept_dir.join(A)).unwrap(), b"not ours");
        std::fs::remove_file(kept_dir.join(A)).unwrap();
        keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        std::fs::remove_file(cache.join(A)).unwrap();
        std::fs::write(cache.join(A), vec![3; 100]).unwrap();
        keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        let again = cache::file_id(&cache.join(A)).unwrap();
        assert_eq!(kept.files.iter().map(|file| (file.id, file.len)).collect::<Vec<_>>(), vec![(again, 100)]);
        assert_eq!(cache::file_id(&kept_dir.join(A)), Some(again), "the link follows the file made again");
        keep(&cache, &kept_dir, &listed(&cache), &BTreeSet::new(), &mut kept);
        assert!(kept.files.is_empty() && !kept_dir.join(A).exists(), "a key that is no longer the game's goes");
        assert!(cache.join(A).exists(), "the driver's own file is never touched");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reset_cache_a_new_driver_or_the_setting_turned_off_let_the_links_go() {
        let dir = temp_dir("release");
        let (cache, kept_dir) = (dir.join("DxcCache"), dir.join("game").join(KEPT_DIR));
        std::fs::write(cache.join(A), vec![1; 4096]).unwrap();
        let mut kept = Kept { driver: "d".into(), ..Kept::default() };
        keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        let caps = gpu::caps(Vendor::Amd);
        let present = listed(&cache);
        assert_eq!(release_for(&amd("d"), &kept, Some(&present)), None, "its file is still there");
        assert_eq!(release_for(&amd(""), &kept, None), None, "a driver that can't be read is the same one");
        assert_eq!(release_for(&amd("e"), &kept, None), Some(Release::Driver));
        let nvidia = Gpu { vendor: Vendor::Nvidia, ..amd("d") };
        assert_eq!(release_for(&nvidia, &kept, None), Some(Release::Card));
        std::fs::remove_file(cache.join(A)).unwrap();
        let reset = listed(&cache);
        assert!(was_reset(&kept, &reset, caps), "none of its files left and the cache far under its cap");
        assert_eq!(release_for(&amd("d"), &kept, Some(&reset)), Some(Release::Reset));
        let evicted = Listing { total: 16 << 30, ..reset.clone() };
        assert!(!was_reset(&kept, &evicted, caps), "an eviction leaves the cache just under its cap");
        let held = release(&kept_dir, &mut kept);
        assert_eq!((held.count, kept.files.len()), (0, 0));
        assert!(!kept_dir.join(A).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn links_need_a_real_cache_folder_on_the_data_folders_volume() {
        let dir = temp_dir("usable");
        let (cache, data) = (dir.join("DxcCache"), dir.join("game"));
        assert!(usable(&cache, &data));
        let target = dir.join("elsewhere");
        std::fs::create_dir_all(&target).unwrap();
        let junction = dir.join("Linked");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&target)
            .output()
            .is_ok_and(|out| out.status.success());
        if made {
            assert!(!usable(&junction, &data), "a junction on the folder");
            std::fs::create_dir_all(junction.join("DxcCache")).unwrap();
            assert!(!usable(&junction.join("DxcCache"), &data), "a junction above it");
            let _ = std::fs::remove_dir(&junction);
        }
        assert!(!usable(&dir.join("missing"), &data));
        assert!(!fits(true, Some(1), Some(2)), "another volume");
        assert!(!fits(true, None, None) && !fits(false, Some(1), Some(1)) && fits(true, Some(1), Some(1)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_kept_aside_as_the_same_file_is_not_trimmed() {
        let dir = temp_dir("trimmed");
        let (cache, kept_dir) = (dir.join("DxcCache"), dir.join("game").join(KEPT_DIR));
        std::fs::write(cache.join(A), vec![1; 4096]).unwrap();
        std::fs::write(cache.join(B), vec![2; 4096]).unwrap();
        let mut kept = Kept::default();
        keep(&cache, &kept_dir, &listed(&cache), &own(), &mut kept);
        let warmed = |name: &str| WarmedFile {
            name: name.into(),
            len: 4096,
            used: None,
            created_ms: 0,
            id: cache::file_id(&cache.join(name)),
        };
        let state = GameState {
            api: "dx12".into(),
            warmed_files: vec![warmed(A), warmed(B)],
            warmed_at_ms: Some(i64::MAX),
            ..GameState::default()
        };
        std::fs::remove_file(cache.join(A)).unwrap();
        let caps = gpu::caps(Vendor::Amd);
        let after = Listing { total: 16 << 30, ..listed(&cache) };
        assert_eq!(loss(&state, caps, None, Some(&after), 0), Some(CacheLoss::PartGone), "without what is kept");
        let seen = with_kept(&after, &kept, caps, |file| linked(&kept_dir, file)).unwrap();
        assert_eq!(loss(&state, caps, None, Some(&seen), 0), None, "kept aside as the same file");
        let reset = Listing { total: 0, files: Default::default(), ..after.clone() };
        assert!(with_kept(&reset, &kept, caps, |_| true).is_none(), "after a reset what is kept counts for nothing");
        let elsewhere = Listing { folder: Some(Folder::AmdD3d11), ..after.clone() };
        assert!(with_kept(&elsewhere, &kept, caps, |_| true).is_none(), "only DxcCache files are kept");
        save(&dir.join("game"), &kept);
        let shown = kept_json(&dir.join("game"), Some(&after));
        assert_eq!((shown["bytes"].as_u64(), shown["outside"].as_u64()), (Some(8192), Some(4096)), "what only the link holds");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_game_keeps_only_keys_no_other_game_holds_and_the_radeon_overlay_is_named() {
        let mine = GameState {
            cache_keys: ["dxc:00000001".to_string(), "dxc:00000002".to_string()].into(),
            game_key: Some(GameKey { key: "dxc:00000003".into(), name: "Client".into(), ags: true, reachable: true }),
            ..GameState::default()
        };
        let other = GameState { cache_keys: ["dxc:00000002".to_string()].into(), ..GameState::default() };
        let keys: Vec<String> = own_keys(&mine, &[other]).into_iter().collect();
        assert_eq!(keys, ["dxc:00000001", "dxc:00000003"]);
        assert_eq!(holder_name("amdrssrcext.exe"), "the Radeon overlay");
        assert_eq!(holder_name("Game.exe"), "Game.exe");
    }

    #[test]
    fn the_record_round_trips_and_an_empty_one_leaves_nothing_behind() {
        let dir = temp_dir("record");
        let game = dir.join("game");
        let kept = Kept { driver: "d".into(), files: vec![KeptFile { name: A.into(), id: (7, 9), len: 3 }] };
        save(&game, &kept);
        assert_eq!(load(&game), kept);
        std::fs::create_dir_all(game.join(KEPT_DIR)).unwrap();
        save(&game, &Kept::default());
        assert!(!game.join(KEPT_FILE).exists() && !game.join(KEPT_DIR).exists());
        assert_eq!(load(&game), Kept::default());
        assert_eq!(kept_json(&game, None), Value::Null);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
