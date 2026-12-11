// ------------ Shader D3DSCache ------------
// NVIDIA 621 and later keep DirectX 12 pipelines in Windows' D3DSCache, one folder per exe path: the game's folder and
// the staged compiler's are found from their dbs, and the compiler's output is folded into the game's while it is closed.

use std::collections::{BTreeSet, HashMap};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use rusqlite::{params, Connection, ErrorCode, OpenFlags};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_SHARE_READ};

use crate::backend::library::game_profiles;
use crate::backend::now_ms;
use crate::backend::shaders::cache::{file_id, CacheLoss, TRIMMED_SHARE};
use crate::backend::shaders::compile::{client_exe, take_compile_fields};
use crate::backend::shaders::gpu::{self, Gpu, Vendor};
use crate::backend::shaders::jobs::{Kind, Outcome, Trigger};
use crate::backend::shaders::status::{game_dir, game_path, load_state, unreached, update_state, GameState, WARMED_FILE};
use crate::backend::shaders::verdict::{complete, forget_counts};
use crate::backend::shaders::warm::{no_flush, Target};
use crate::backend::shaders::{Phase, ShaderService};
use crate::backend::system::fs_util::free_bytes_for;
use crate::backend::system::host::{self, App};
use crate::backend::system::process;

const FOLD_DRIVER: u32 = 621;
const CRC_POLY: u64 = 0x92C6_4265_D321_39A4;
const CRC_INIT: u64 = 0x0123_4567_8ABC_DEF0;
const DB_SUFFIX: &str = ".dxcache";
const WAITING_DIR: &str = "d3dscache";
pub(super) const COPYING: &str = ".copying";
const SINCE_SLACK_MS: i64 = 2_000;
const STAGE_DEPTH: usize = 8;
const EXIT_POLLS: usize = 60;
const EXIT_POLL: Duration = Duration::from_secs(1);
const EXIT_MISSES: usize = 2;
const WATCH_EVERY: Duration = Duration::from_secs(3);
const WATCH_SAFETY: Duration = Duration::from_secs(45);
const LAUNCH_FOLD_GRACE: Duration = Duration::from_secs(15);
const FREE_SLACK: u64 = 512 << 20;
const KEEPS_BUILD: u32 = 26_100;
const REFUSED_COMPILER: &str = "compiler";
const REFUSED_RAN: &str = "ran";
const MIB: f64 = (1u64 << 20) as f64;
const DRIVE_FIXED: u32 = 3;

static TURN: Mutex<()> = Mutex::new(());
static FOLDING: Mutex<Option<(String, u64)>> = Mutex::new(None);
static FOLD_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static WATCHERS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
static QUIT: AtomicBool = AtomicBool::new(false);
static HALTED: LazyLock<Mutex<HashMap<String, usize>>> = LazyLock::new(Default::default);
static WAIT_NOTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
static GAME_STOPPED: tokio::sync::Notify = tokio::sync::Notify::const_new();
const FOLD_WAITS_EVENT: &str = "shader-fold-waits";

// ------------ The Driver Boundary ------------
// Today's driver and Windows decide whether a compile lands in D3DSCache, which builds before 26100 do not keep.
// A saved compile is read by the driver and Windows it ran on. An unknown driver counts as older.

// Tells whether a Windows build keeps D3DSCache, counting an unknown build as keeping it.
pub(super) fn keeps_d3dscache(build: Option<u32>) -> bool {
    build.is_none_or(|build| build >= KEEPS_BUILD)
}

// Reads the Windows build number from the registry once and remembers it.
fn windows_build() -> Option<u32> {
    static BUILD: OnceLock<Option<u32>> = OnceLock::new();
    *BUILD.get_or_init(|| {
        winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE)
            .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
            .ok()
            .and_then(|key| key.get_value::<String, _>("CurrentBuildNumber").ok())
            .and_then(|build| build.trim().parse().ok())
    })
}

// Tells whether this PC's Windows keeps D3DSCache.
pub(super) fn windows_keeps() -> bool {
    keeps_d3dscache(windows_build())
}

// Tells whether the GPU is NVIDIA on driver 621 or later, which uses D3DSCache.
pub(super) fn driver_moved(gpu: &Gpu) -> bool {
    gpu.vendor == Vendor::Nvidia && gpu.driver_major().is_some_and(|major| major >= FOLD_DRIVER)
}

// Tells whether a compile today lands in D3DSCache, by driver and Windows.
pub(super) fn on_d3dscache(gpu: &Gpu) -> bool {
    driver_moved(gpu) && windows_keeps()
}

// Tells whether the game's last compile ran on a driver and Windows that kept D3DSCache.
pub(super) fn compiled_on_d3dscache(state: &GameState) -> bool {
    let moved = state.driver.starts_with("10de:")
        && gpu::driver_major(&state.driver_label).is_some_and(|major| major >= FOLD_DRIVER);
    moved && state.d3dscache.windows_keeps.unwrap_or_else(windows_keeps)
}

// Tells whether a complete DX12 compile on D3DSCache was never marked as kept in the game's folder.
fn needs_rescue(state: &GameState) -> bool {
    state.api == "dx12" && compiled_on_d3dscache(state) && !state.d3dscache.kept && complete(state, 0)
}

// ------------ Saved State ------------
// Each game remembers its D3DSCache folder and exe, a folder made early, a pending compile and why output waits.
// Waiting shows as for the game to close, for one run of it, or for a later fold.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct AppIdentity {
    pub(super) name: Option<String>,
    pub(super) engine: Option<String>,
    pub(super) version: i64,
    pub(super) engine_version: i64,
}

impl AppIdentity {
    // Tells whether the app identity holds nothing at all.
    pub(super) fn none(&self) -> bool {
        *self == AppIdentity::default()
    }
}

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct DbLength {
    pub(super) name: String,
    pub(super) len: u64,
}

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Eq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct FoldState {
    pub(super) folder: String,
    pub(super) exe: String,
    pub(super) made: String,
    pub(super) since_ms: Option<i64>,
    pub(super) damaged: bool,
    pub(super) kept: bool,
    pub(super) dbs: Vec<DbLength>,
    pub(super) read_ms: Option<i64>,
    pub(super) identity: Option<AppIdentity>,
    pub(super) traced: bool,
    pub(super) windows_keeps: Option<bool>,
    pub(super) refused: String,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) enum Waits {
    #[default]
    Nothing,
    Fold,
    Exit,
    Run,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct FoldView {
    pub(super) damaged: bool,
    pub(super) waits: Waits,
}

// Says what a game's compiled output waits for: nothing, a fold, the game closing or one run of it.
pub(super) fn waits_of(staged: bool, waiting: bool, running: bool, refused: &str) -> Waits {
    match (staged || waiting, running) {
        (false, _) => Waits::Nothing,
        (true, true) => Waits::Exit,
        _ if waiting && !staged && refused == REFUSED_COMPILER => Waits::Run,
        _ => Waits::Fold,
    }
}

// Returns the folder in the game's dir where refused D3DSCache folders wait.
pub(super) fn waiting_dir(dir: &Path) -> PathBuf {
    dir.join(WAITING_DIR)
}

// Lists the folders waiting for a later fold, skipping links and half-copied ones.
fn waiting_folders(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(waiting_dir(dir)) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && !is_link(path) && !path.to_string_lossy().ends_with(COPYING))
        .collect();
    found.sort();
    found
}

// Tells whether any folder waits for a later fold.
pub(super) fn has_waiting(dir: &Path) -> bool {
    !waiting_folders(dir).is_empty()
}

// Tells whether a compile left output pending a fold, never for DX11.
pub(super) fn staged_output(state: &GameState) -> bool {
    state.d3dscache.since_ms.is_some() && state.api != "dx11"
}

// Returns whether the game's fold found damage and what its output waits for, for the Shaders page.
pub(super) fn view(service: &ShaderService, game_id: &str, dir: &Path, state: &GameState) -> FoldView {
    let windows = compiled_on_d3dscache(state);
    let staged = windows && staged_output(state) && !service.warm_busy(game_id, false);
    let waiting = windows && has_waiting(dir);
    let held = service.inner.lock().launching.contains_key(game_id);
    let running = || (!held && service.app.backend().game.is_game_active_id(game_id)) || service.exe_running(game_id);
    let running = (staged || waiting) && running();
    FoldView { damaged: state.d3dscache.damaged, waits: waits_of(staged, waiting, running, &state.d3dscache.refused) }
}

// Marks output that waited for one run of the game as ready for a fold, once the game has run.
pub(super) fn note_played(dir: &Path) {
    if load_state(dir).d3dscache.refused != REFUSED_COMPILER {
        return;
    }
    let _ = update_state(dir, |state| {
        if state.d3dscache.refused == REFUSED_COMPILER {
            state.d3dscache.refused = REFUSED_RAN.into();
        }
    });
}

// ------------ Folder And File Names ------------
// A folder is named by the CRC-64 of its exe path's UTF-16LE bytes (reflected, no final XOR) in lowercase hex; a db is
// an uppercase GUID, an adapter's with its PCI ids, ending in .dxcache.

// Returns the D3DSCache folder name for an exe path.
pub(super) fn folder_name(exe: &str) -> String {
    let crc = exe.encode_utf16().flat_map(u16::to_le_bytes).fold(CRC_INIT, |mut crc, byte| {
        crc ^= u64::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 { (crc >> 1) ^ CRC_POLY } else { crc >> 1 };
        }
        crc
    });
    format!("{crc:x}")
}

// Tells whether a file is an adapter's D3DSCache db, or gives nothing when the name is no db at all.
pub(super) fn db_name(name: &str) -> Option<bool> {
    let stem = name.strip_suffix(DB_SUFFIX)?;
    let (guid, rest) = stem.split_at_checked(36)?;
    let guid_ok = guid.bytes().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        _ => b.is_ascii_digit() || (b'A'..=b'F').contains(&b),
    });
    if !guid_ok {
        return None;
    }
    if rest.is_empty() {
        return Some(false);
    }
    let parts: Vec<&str> = rest.strip_prefix('_')?.split('&').collect();
    let fields = ["VEN_", "DEV_", "SUBSYS_", "REV_"];
    let hex = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_hexdigit());
    let adapter = parts.len() == fields.len()
        && parts.iter().zip(fields).all(|(part, field)| part.strip_prefix(field).is_some_and(hex));
    adapter.then_some(true)
}

// Returns a db's path with a suffix such as -wal or -shm added.
pub(super) fn sidecar(db: &Path, suffix: &str) -> PathBuf {
    let mut path = db.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
}

// Returns the D3DSCache folder under Local AppData, or nothing when that is unset.
pub(super) fn root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|local| PathBuf::from(local).join("D3DSCache"))
}

// ------------ Reading A Folder ------------
// Dbs are read without a lock through an immutable URI, and app_id rows still in the WAL from their raw bytes.
// A folder is read again only when its files change. A user's link is followed one hop to a fixed drive.
#[derive(Clone, Debug, Default)]
pub(super) struct Folder {
    pub(super) path: PathBuf,
    name: String,
    pub(super) dbs: Vec<PathBuf>,
    pub(super) paths: BTreeSet<String>,
    pub(super) unreadable: bool,
    newest: Option<SystemTime>,
    created_ms: Option<i64>,
}

type Stamp = Vec<(String, u64, Option<SystemTime>)>;

static FOLDERS: LazyLock<Mutex<HashMap<PathBuf, (Stamp, Folder)>>> = LazyLock::new(Default::default);
static RAW: LazyLock<Mutex<HashMap<PathBuf, (Stamp, BTreeSet<String>)>>> = LazyLock::new(Default::default);
static MISSED: LazyLock<Mutex<HashMap<String, BTreeSet<PathBuf>>>> = LazyLock::new(Default::default);

// Builds the SQLite immutable URI for a db so it opens without taking a lock.
fn immutable_uri(db: &Path) -> String {
    let text = db.to_string_lossy().replace('\\', "/");
    format!("file:///{}?immutable=1", text.replace('%', "%25").replace('#', "%23").replace('?', "%3f"))
}

// Opens a db read-only without a lock, so a running game is never disturbed.
pub(super) fn open_immutable(db: &Path) -> rusqlite::Result<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(immutable_uri(db), flags)
}

// Lists the table names in one schema of a db.
pub(super) fn tables(conn: &Connection, schema: &str) -> rusqlite::Result<BTreeSet<String>> {
    let mut stmt = conn.prepare(&format!("SELECT name FROM {schema}.sqlite_master WHERE type = 'table'"))?;
    let names = stmt.query_map([], |row| row.get::<_, String>(0))?;
    names.collect()
}

// Tells whether the tables are a D3DSCache db's keys, vals and app_id.
pub(super) fn cache_tables(tables: &BTreeSet<String>) -> bool {
    ["keys", "vals", "app_id"].iter().all(|name| tables.contains(*name))
}

// Reads the exe paths in a db's app_id table, none while its tables are only in its log, or nothing when unreadable.
pub(super) fn sql_paths(db: &Path) -> Option<BTreeSet<String>> {
    let conn = open_immutable(db).ok()?;
    let names = tables(&conn, "main").ok()?;
    if names.is_empty() {
        return Some(BTreeSet::new());
    }
    if !cache_tables(&names) {
        return None;
    }
    let mut stmt = conn.prepare("SELECT exe_path FROM app_id").ok()?;
    let rows = stmt.query_map([], |row| row.get::<_, Option<String>>(0)).ok()?;
    rows.collect::<rusqlite::Result<Vec<_>>>().ok().map(|paths| paths.into_iter().flatten().collect())
}

// Tells whether a path is a link or junction.
pub(super) fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

// Tells whether a path starts with the drive letter of a fixed drive.
fn fixed_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return false;
    }
    let drive: Vec<u16> = path[..3].encode_utf16().chain([0]).collect();
    unsafe { GetDriveTypeW(drive.as_ptr()) == DRIVE_FIXED }
}

// Follows a folder link one hop to a plain folder on a fixed drive outside the root, or gives nothing.
fn followed(link: &Path) -> Option<PathBuf> {
    let target = verbatim_free(&std::fs::read_link(link).ok()?);
    if !fixed_drive(&target) {
        return None;
    }
    let root = verbatim_free(&std::fs::canonicalize(link.parent()?).ok()?);
    let real = verbatim_free(&std::fs::canonicalize(&target).ok()?);
    let target = PathBuf::from(target);
    let inside = plain(&real) == plain(&root) || under(&real, &root);
    let chained = target.ancestors().any(is_link);
    let same_file = file_id(link).is_some_and(|id| file_id(&target) == Some(id));
    let same = same_file && plain(&real) == plain(&target.to_string_lossy());
    (target.is_dir() && !inside && !chained && same).then_some(target)
}

// Lists a folder's db files with their sizes and times as a change stamp, or nothing when unreadable.
pub(super) fn listing(path: &Path) -> Option<(Stamp, Vec<PathBuf>)> {
    let (mut stamp, mut dbs) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(path).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.contains(DB_SUFFIX) {
            continue;
        }
        let meta = entry.metadata().ok();
        stamp.push((name.clone(), meta.as_ref().map_or(0, |m| m.len()), meta.and_then(|m| m.modified().ok())));
        if db_name(&name).is_some() {
            dbs.push(entry.path());
        }
    }
    stamp.sort();
    dbs.sort();
    Some((stamp, dbs))
}

// Returns a time as milliseconds since the Unix epoch, zero before it.
fn millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

// Reads a folder's dbs and the exe paths they name, reusing the last read while its files are unchanged.
pub(super) fn read_folder(path: &Path) -> Option<Folder> {
    let real = if is_link(path) { followed(path)? } else { path.to_path_buf() };
    if !real.is_dir() {
        return None;
    }
    let (stamp, dbs) = listing(&real)?;
    if let Some((seen, folder)) = FOLDERS.lock().get(path) {
        if *seen == stamp && folder.path == real {
            return Some(folder.clone());
        }
    }
    let mut folder = Folder {
        path: real.clone(),
        name: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        created_ms: std::fs::metadata(&real).and_then(|m| m.created()).ok().map(millis),
        ..Folder::default()
    };
    for db in &dbs {
        folder.newest = folder.newest.max(std::fs::metadata(db).and_then(|m| m.modified()).ok());
        match sql_paths(db) {
            Some(paths) => folder.paths.extend(paths),
            None => folder.unreadable = true,
        }
        let wal = sidecar(db, "-wal");
        if std::fs::metadata(&wal).is_ok_and(|m| m.len() > 0) {
            match raw_paths(&wal) {
                Some(paths) => folder.paths.extend(paths),
                None => folder.unreadable = true,
            }
        }
    }
    folder.dbs = dbs;
    FOLDERS.lock().insert(path.to_path_buf(), (stamp, folder.clone()));
    Some(folder)
}

// Trims the remembered folder reads down to the newest ones.
pub(super) fn trim_folders() {
    let keep = super::library::KEEP_NEWEST;
    let newest = |stamp: &Stamp| stamp.iter().filter_map(|(_, _, at)| *at).max();
    super::library::keep_newest(&mut FOLDERS.lock(), keep, |(stamp, _)| newest(stamp));
    super::library::keep_newest(&mut RAW.lock(), keep, |(stamp, _)| newest(stamp));
}

// Returns the exe paths in the raw bytes of a folder's dbs, remembered until its files change.
fn raw_folder(folder: &Folder) -> BTreeSet<String> {
    let stamp = listing(&folder.path).map(|(stamp, _)| stamp).unwrap_or_default();
    if let Some((seen, raw)) = RAW.lock().get(&folder.path) {
        if *seen == stamp {
            return raw.clone();
        }
    }
    let files = folder.dbs.iter().flat_map(|db| [db.clone(), sidecar(db, "-wal")]);
    let raw: BTreeSet<String> = files.flat_map(|file| raw_paths(&file).unwrap_or_default()).collect();
    RAW.lock().insert(folder.path.clone(), (stamp, raw.clone()));
    raw
}

// Lists the folders directly inside a folder, empty when it can't be read.
pub(super) fn folders_in(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
}

// ------------ Whose Folder ------------
// The game's folder names only the game's exe (the same path, or the same file), which exists and hashes to its name,
// the newest winning; folders already looked through are skipped until a launch. Staged ones name only staged exes.

// Returns a path as text without its verbatim prefix.
fn verbatim_free(path: &Path) -> String {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
    }
}

// Returns a path in one comparable form, lowercase with backslashes and no verbatim prefix.
pub(super) fn plain(path: &str) -> String {
    verbatim_free(Path::new(path)).replace('/', "\\").to_lowercase()
}

// Tells whether a path lies inside a folder, compared in plain form.
fn under(path: &str, root: &str) -> bool {
    let (path, root) = (plain(path), plain(root));
    let root = root.trim_end_matches('\\');
    path.len() > root.len() && path.starts_with(root) && path[root.len()..].starts_with('\\')
}

pub(super) struct Game {
    launch: String,
    final_path: Option<String>,
    id: Option<(u32, u64)>,
}

impl Game {
    // Remembers the game's launch path, its final path and its file id.
    pub(super) fn new(exe: &Path) -> Game {
        let final_path = std::fs::canonicalize(exe).ok().map(|path| verbatim_free(&path));
        Game { launch: exe.to_string_lossy().into_owned(), final_path, id: file_id(exe) }
    }

    // Tells whether a path is the game's exe, by the same path or by the same file under that name.
    pub(super) fn owns(&self, path: &str) -> bool {
        if plain(path) == plain(&self.launch) {
            return true;
        }
        let name = |p: &str| Path::new(p).file_name().map(|n| n.to_string_lossy().to_lowercase());
        name(path) == name(&self.launch) && self.id.is_some() && file_id(Path::new(path)) == self.id
    }
}

// Returns the game's exe when a readable folder names only it and is named after it.
fn game_exe_of(folder: &Folder, game: &Game) -> Option<String> {
    if folder.unreadable || folder.paths.len() != 1 {
        return None;
    }
    let path = folder.paths.first()?;
    (game.owns(path) && Path::new(path).is_file() && folder_name(path) == folder.name).then(|| path.clone())
}

// Finds the game's D3DSCache folder, the newest winning, looking through every folder unless cheap.
fn find_game_folder(root: &Path, game: &Game, remembered: &str, cheap: bool) -> Option<(Folder, String)> {
    let mut names = vec![remembered.to_string(), folder_name(&game.launch)];
    names.extend(game.final_path.as_deref().map(folder_name));
    names.retain(|name| !name.is_empty());
    names.sort();
    names.dedup();
    let fits = |path: &Path| read_folder(path).and_then(|f| game_exe_of(&f, game).map(|exe| (f, exe)));
    let mut found: Vec<(Folder, String)> = names.iter().filter_map(|name| fits(&root.join(name))).collect();
    if found.is_empty() && !cheap {
        let all = folders_in(root);
        let missed = MISSED.lock().get(&plain(&game.launch)).cloned().unwrap_or_default();
        found = all.iter().filter(|path| !missed.contains(*path)).filter_map(|path| fits(path)).collect();
        match found.is_empty() {
            true => MISSED.lock().insert(plain(&game.launch), all.into_iter().collect()),
            false => MISSED.lock().remove(&plain(&game.launch)),
        };
    }
    found.into_iter().max_by_key(|(folder, _)| folder.newest)
}

// Tells whether every folder was already looked through for this game without finding it.
fn looked_for(game: &Game) -> bool {
    MISSED.lock().contains_key(&plain(&game.launch))
}

// Returns the game's stage folder both as given and as resolved.
fn stage_roots(dir: &Path) -> Vec<String> {
    let stage = dir.join("stage");
    let mut roots = vec![stage.to_string_lossy().into_owned()];
    roots.extend(std::fs::canonicalize(&stage).ok().map(|path| verbatim_free(&path)));
    roots.dedup_by(|a, b| plain(a) == plain(b));
    roots
}

// Collects staged copies of the exe by name, a few folders deep, without following links.
fn stage_exes(dir: &Path, name: &str, depth: usize, into: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let (path, kind) = (entry.path(), entry.file_type());
        if kind.as_ref().is_ok_and(|k| k.is_dir()) && depth > 0 && !is_link(&path) {
            stage_exes(&path, name, depth - 1, into);
        } else if kind.is_ok_and(|k| k.is_file()) && entry.file_name().to_string_lossy().eq_ignore_ascii_case(name) {
            into.push(path);
        }
    }
}

// Returns the D3DSCache folder names of every staged exe, by its path and its resolved path.
fn staged_names(dir: &Path, exe_name: &str) -> Vec<String> {
    let mut exes = Vec::new();
    stage_exes(&dir.join("stage"), exe_name, STAGE_DEPTH, &mut exes);
    let mut names: Vec<String> = exes
        .iter()
        .flat_map(|exe| {
            let resolved = std::fs::canonicalize(exe).ok().map(|path| verbatim_free(&path));
            [Some(exe.to_string_lossy().into_owned()), resolved].into_iter().flatten()
        })
        .map(|path| folder_name(&path))
        .collect();
    names.sort();
    names.dedup();
    names
}

// Tells whether a folder holds dbs only staged exes made, or a renamed one made since the compile.
fn staged_folder(folder: &Folder, roots: &[String], game: &Game, recent: bool) -> bool {
    if folder.dbs.is_empty() {
        return false;
    }
    let staged = |paths: &BTreeSet<String>| {
        !paths.is_empty() && paths.iter().all(|path| roots.iter().any(|root| under(path, root)))
    };
    if !folder.unreadable {
        let renamed = recent
            && !folder.paths.is_empty()
            && folder.paths.iter().all(|path| game.owns(path) && folder_name(path) != folder.name);
        return staged(&folder.paths) || renamed;
    }
    let raw = raw_folder(folder);
    staged(&raw) && raw.iter().any(|path| folder_name(path) == folder.name)
}

// Finds the compiler's D3DSCache folders among those made since the compile, or among all of them.
pub(super) fn staged_folders(
    root: &Path,
    dir: &Path,
    game: &Game,
    exe_name: &str,
    since_ms: Option<i64>,
    all: bool,
) -> Vec<Folder> {
    let roots = stage_roots(dir);
    let mut paths: Vec<PathBuf> = staged_names(dir, exe_name).iter().map(|name| root.join(name)).collect();
    let created = |path: &Path| std::fs::metadata(path).and_then(|m| m.created()).ok().map(millis);
    let since_made = |made: Option<i64>| matches!((since_ms, made), (Some(since), Some(made)) if made >= since - SINCE_SLACK_MS);
    match (all, since_ms) {
        (true, _) => paths.extend(folders_in(root)),
        (false, Some(_)) => paths.extend(folders_in(root).into_iter().filter(|path| since_made(created(path)))),
        (false, None) => {}
    }
    paths.sort();
    paths.dedup();
    let recent = |folder: &Folder| since_made(folder.created_ms);
    paths
        .iter()
        .filter(|path| !is_link(path))
        .filter_map(|path| read_folder(path))
        .filter(|folder| staged_folder(folder, &roots, game, recent(folder)))
        .collect()
}

// ------------ When It Runs ------------
// Folds run after a compile, before a launch, when the game exits and at start, never while game or compiler runs.
// A fold put off is watched for and runs once both have closed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum When {
    Compiled,
    Stopped,
    Launch,
    Exit,
    Start,
}

impl When {
    // Returns when a fold runs, for the log.
    fn note(self) -> &'static str {
        match self {
            When::Compiled => "after a compile",
            When::Stopped => "after a stopped compile",
            When::Launch => "before a launch",
            When::Exit => "after the game closed",
            When::Start => "at start",
        }
    }
}

#[derive(PartialEq, Eq, Debug)]
enum Folded {
    Done,
    Damaged,
    Later,
}

impl ShaderService {
    // Tells whether a compile of the game runs, unless it is the fold's own, or its compiler is still closing.
    pub(super) fn warm_busy(&self, game_id: &str, own: bool) -> bool {
        let inner = self.inner.lock();
        let compiling = !own && inner.active.as_ref().is_some_and(|a| a.game_id == game_id && a.kind == Kind::Compile);
        compiling || inner.exiting.contains_key(game_id)
    }

    // Tells whether the game runs or is starting, ignoring the launcher's own flag while its launch waits on shaders.
    pub(super) fn game_running(&self, game_id: &str, when: When) -> bool {
        let held = when == When::Launch || self.inner.lock().launching.contains_key(game_id);
        let active = !held && self.app.backend().game.is_game_active_id(game_id);
        active || self.exe_running_now(game_id)
    }

    // Waits until the game's exe has been gone for two polls, giving up after a minute.
    async fn settle_exit(&self, game_id: &str) {
        let mut misses = 0;
        for _ in 0..EXIT_POLLS {
            misses = if self.exe_running_now(game_id) { 0 } else { misses + 1 };
            if misses >= EXIT_MISSES {
                return;
            }
            tokio::time::sleep(EXIT_POLL).await;
        }
    }

    // Folds the game's compiled output, then forgets the folders searched when it was a launch.
    pub(super) async fn fold(self: &Arc<Self>, game_id: &str, when: When) {
        self.fold_once(game_id, when).await;
        if when == When::Launch {
            MISSED.lock().clear();
        }
    }

    // Folds the game's output when there is any and nothing holds it, else watches for the game to close.
    async fn fold_once(self: &Arc<Self>, game_id: &str, when: When) {
        let dir = game_dir(&self.app, game_id);
        let state = load_state(&dir);
        let Some(gpu) = self.gpu() else {
            return;
        };
        if gpu.vendor != Vendor::Nvidia || !(on_d3dscache(&gpu) || compiled_on_d3dscache(&state)) {
            return;
        }
        let rescue = needs_rescue(&state) && when != When::Launch;
        let fold = &state.d3dscache;
        let made = !fold.made.is_empty() && matches!(when, When::Exit | When::Start);
        let staged = staged_output(&state);
        let moved = !fold.exe.is_empty() && !Path::new(&fold.exe).exists();
        if !rescue && !made && !staged && !moved && waiting_folders(&dir).is_empty() {
            return;
        }
        let own = matches!(when, When::Compiled | When::Stopped);
        if self.warm_busy(game_id, own) {
            return self.watch_exit(game_id);
        }
        if when == When::Exit {
            self.settle_exit(game_id).await;
        }
        if self.game_running(game_id, when) {
            log::info!("shaders: {game_id} is running or starting, so its compiled pipelines go into its cache later");
            self.note_fold_waits(game_id);
            return self.watch_exit(game_id);
        }
        let Ok((_, exe, exe_name)) = self.locate(game_id).await else {
            return;
        };
        let (service, id) = (Arc::clone(self), game_id.to_string());
        let folded = self
            .blocking(move |_| {
                let _turn = TURN.lock();
                let _folding = Folding::new(&id);
                match service.warm_busy(&id, own) {
                    true => Folded::Later,
                    false => service.fold_now(&id, &dir, &exe, &exe_name, when, rescue),
                }
            })
            .await;
        match folded {
            Some(Folded::Damaged) => {
                WAIT_NOTED.lock().remove(game_id);
                self.background_trigger(game_id, Trigger::Startup).await;
            }
            Some(Folded::Later) => {
                if !halted(game_id) && self.game_running(game_id, when) {
                    self.note_fold_waits(game_id);
                }
                self.watch_exit(game_id)
            }
            Some(Folded::Done) => {
                WAIT_NOTED.lock().remove(game_id);
            }
            None => {}
        }
    }

    // Tells the page once that the game's fold waits for it to close.
    fn note_fold_waits(&self, game_id: &str) {
        if WAIT_NOTED.lock().insert(game_id.to_string()) {
            let _ = self.app.emit(FOLD_WAITS_EVENT, serde_json::json!({ "gameId": game_id }));
        }
    }

    // Runs the fold on the calling thread with progress, saves the result and says how it ended.
    fn fold_now(self: &Arc<Self>, game_id: &str, dir: &Path, exe: &Path, exe_name: &str, when: When, rescue: bool) -> Folded {
        let Some(root) = root() else {
            return Folded::Done;
        };
        let game = Game::new(exe);
        let identity = decide_identity(&registry_read(game.final_path.as_deref().unwrap_or(&game.launch)));
        let (service, id) = (Arc::clone(self), game_id.to_string());
        let stop = Stop::new(move || halted(&id) || service.game_running(&id, when));
        let state = load_state(dir).d3dscache;
        let (was_damaged, since, was_refused) = (state.damaged, state.since_ms, state.refused.clone());
        let cheap = when == When::Launch;
        let dir_buf = dir.to_path_buf();
        let own = matches!(when, When::Compiled | When::Stopped);
        let shown = Arc::new(AtomicBool::new(false));
        let report: Option<Report> = (when != When::Launch).then(|| {
            let (service, id, shown, started) = (Arc::clone(self), game_id.to_string(), Arc::clone(&shown), Instant::now());
            Box::new(move |done: u64, total: u64| {
                let rate = hand_rate(done, started.elapsed().as_secs_f64());
                let (done, total) = ((done >> 20) as usize, (total >> 20).max(1) as usize);
                if own {
                    service.progress(Phase::Handing, done, total, rate);
                } else if service.emit_handing(&id, done, total, rate) {
                    shown.store(true, Ordering::Release);
                }
            }) as Report
        });
        let (home, moved, bytes) = (None, 0, (0, 0));
        let started = Instant::now();
        let mut run =
            FoldRun { root, dir: dir_buf, game_id, game, identity, stop, state, home, moved, cheap, report, bytes, when };
        let all = run.fold(exe_name, rescue);
        if run.bytes.1 > 0 || run.moved > 0 {
            let rest = match (run.stop.now(), all) {
                (true, _) => ", then it stopped for the game or a launch",
                (false, false) => ", and some of it waits for a later fold",
                (false, true) => "",
            };
            let ms = started.elapsed().as_millis();
            log::info!("shaders: {game_id}: the hand-over {} ended in {ms} ms with {} dbs in{rest}", when.note(), run.moved);
        }
        if run.moved > 0 {
            run.record();
        }
        if shown.load(Ordering::Acquire) && !self.inner.lock().active.as_ref().is_some_and(|a| a.game_id == game_id) {
            self.emit_idle(game_id);
        }
        let damaged = run.state.damaged && !was_damaged;
        let refused = (run.state.refused != was_refused).then(|| run.state.refused.clone());
        let (folded, moved) = (run.state, run.moved);
        let _ = update_state(dir, |fresh| {
            keep_folded(fresh, folded, since, moved > 0);
            if let Some(refused) = refused {
                fresh.d3dscache.refused = refused;
            }
            if rescue {
                rescued(fresh, dir, game_id, moved, all);
            }
        });
        match (damaged, run.stop.now()) {
            (true, _) => Folded::Damaged,
            (false, true) => Folded::Later,
            (false, false) => Folded::Done,
        }
    }

    // Watches the game and its compiler in the background and folds once both have closed.
    fn watch_exit(self: &Arc<Self>, game_id: &str) {
        if QUIT.load(Ordering::Acquire) || !WATCHERS.lock().insert(game_id.to_string()) {
            return;
        }
        let (service, id) = (Arc::clone(self), game_id.to_string());
        host::spawn(async move {
            let mut misses = 0;
            while misses < EXIT_MISSES && !QUIT.load(Ordering::Acquire) {
                if misses == 0 {
                    let _ = tokio::time::timeout(WATCH_SAFETY, GAME_STOPPED.notified()).await;
                } else {
                    tokio::time::sleep(WATCH_EVERY).await;
                }
                let busy = service.exe_running_now(&id) || service.warm_busy(&id, false);
                misses = if busy { 0 } else { misses + 1 };
            }
            WATCHERS.lock().remove(&id);
            if !QUIT.load(Ordering::Acquire) {
                service.fold(&id, When::Exit).await;
            }
        });
    }

    // Saves when a compile whose output waits for a fold started, and whether Windows keeps D3DSCache.
    pub(super) async fn note_since(
        self: &Arc<Self>,
        dir: &Path,
        state: &mut GameState,
        marked: bool,
        gpu: &Gpu,
        api: &str,
    ) -> Result<(), String> {
        let since = no_flush(gpu, api) && state.d3dscache.since_ms.is_none();
        let windows = driver_moved(gpu).then(windows_keeps).filter(|keeps| state.d3dscache.windows_keeps != Some(*keeps));
        if !since && windows.is_none() {
            return Ok(());
        }
        let (dir, compiled) = (dir.to_path_buf(), state.clone());
        let saved = self.blocking(move |_| {
            let _turn = TURN.lock();
            let noted = update_state(&dir, |fresh| {
                fresh.d3dscache.windows_keeps = windows.or(fresh.d3dscache.windows_keeps);
                if since {
                    take_compile_fields(fresh, &compiled, marked);
                    fresh.d3dscache.since_ms.get_or_insert_with(now_ms);
                }
            });
            noted.map(|noted| noted.d3dscache)
        });
        let saved = saved.await.unwrap_or_else(|| Err("the compile's start couldn't be saved".into()))?;
        match since {
            true => state.d3dscache = saved,
            false => state.d3dscache.windows_keeps = saved.windows_keeps,
        }
        Ok(())
    }

    // Folds after a compile on D3DSCache, first marking a complete one kept once its compiler exits.
    pub(super) async fn fold_after_compile(
        self: &Arc<Self>,
        game_id: &str,
        target: &Target,
        outcome: &Outcome,
        cancel: &AtomicBool,
    ) {
        if !on_d3dscache(&target.gpu) {
            return;
        }
        let complete = matches!(outcome, Outcome::Done);
        if complete {
            self.wait_for_warm_exit(game_id, Some(cancel)).await;
            let _ = update_state(&target.dir, |state| state.d3dscache.kept = true);
        }
        self.fold(game_id, if complete { When::Compiled } else { When::Stopped }).await;
    }

    // Folds every installed shader game's output when Peebify starts.
    pub(super) async fn fold_at_start(self: &Arc<Self>) {
        for id in game_profiles::shader_game_ids() {
            if self.installed(id) {
                self.fold(id, When::Start).await;
            }
        }
    }
}

// Takes the lock that keeps folds and compile saves one at a time.
pub(super) fn turn() -> parking_lot::MutexGuard<'static, ()> {
    TURN.lock()
}

// Tells whether a fold of the game is running now.
pub(super) fn folding(game_id: &str) -> bool {
    fold_serial(game_id).is_some()
}

// Returns the serial of the game's running fold, or nothing when none runs.
fn fold_serial(game_id: &str) -> Option<u64> {
    FOLDING.lock().as_ref().filter(|(id, _)| id == game_id).map(|(_, serial)| *serial)
}

// Waits until the game's fold is over or the job is cancelled.
pub(super) async fn wait_for_fold(game_id: &str, cancel: &AtomicBool) {
    while folding(game_id) && !cancel.load(Ordering::Acquire) {
        tokio::time::sleep(STOP_EVERY).await;
    }
}

// Stops every fold and watcher as Peebify quits.
pub(super) fn quit() {
    QUIT.store(true, Ordering::Release);
    GAME_STOPPED.notify_waiters();
}

// Wakes the watchers to check whether their game has closed.
pub(super) fn game_stopped() {
    GAME_STOPPED.notify_waiters();
}

// Tells whether folds of the game must stop now, for quitting or a halt.
fn halted(game_id: &str) -> bool {
    QUIT.load(Ordering::Acquire) || HALTED.lock().contains_key(game_id)
}

pub(super) struct Halt(String);

impl Halt {
    // Halts folds of the game until the returned guard is dropped.
    pub(super) fn new(game_id: &str) -> Halt {
        *HALTED.lock().entry(game_id.to_string()).or_default() += 1;
        Halt(game_id.to_string())
    }
}

impl Drop for Halt {
    // Lets folds of the game run again once no other halt holds them.
    fn drop(&mut self) {
        let mut halted = HALTED.lock();
        if let Some(count) = halted.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 {
                halted.remove(&self.0);
            }
        }
    }
}

// ------------ A Launch Never Waits Long On A Fold ------------
// A fold the launch would wait on (a compile's, the one at start, one after the game closed) gets 15 s; past that it is
// halted, rolls back, and runs again once the game has closed.

pub(super) struct LaunchLimit(Arc<AtomicBool>);

impl LaunchLimit {
    // Watches the game's folds while it launches and halts one that has run past the grace.
    pub(super) fn new(game_id: &str) -> LaunchLimit {
        let live = Arc::new(AtomicBool::new(true));
        let (watching, id) = (Arc::clone(&live), game_id.to_string());
        host::spawn(async move {
            let mut seen: Option<(u64, Instant)> = None;
            while watching.load(Ordering::Acquire) {
                seen = match (fold_serial(&id), seen) {
                    (Some(now), Some((was, at))) if now == was => Some((was, at)),
                    (Some(now), _) => Some((now, Instant::now())),
                    (None, _) => None,
                };
                if let Some((serial, at)) = seen.filter(|(_, at)| at.elapsed() >= LAUNCH_FOLD_GRACE) {
                    log::info!(
                        "shaders: {id} is launching and its hand-over ran past {}s, so it stops and goes on after the \
                         game closes",
                        at.elapsed().as_secs()
                    );
                    let _halt = Halt::new(&id);
                    while watching.load(Ordering::Acquire) && fold_serial(&id) == Some(serial) {
                        tokio::time::sleep(STOP_EVERY).await;
                    }
                    seen = None;
                    continue;
                }
                tokio::time::sleep(STOP_EVERY).await;
            }
        });
        LaunchLimit(live)
    }
}

impl Drop for LaunchLimit {
    // Ends the watch, which lets halted folds run again.
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

struct Folding;

impl Folding {
    // Marks the game as folding until the guard is dropped, each fold under its own serial.
    fn new(game_id: &str) -> Folding {
        let serial = FOLD_SERIAL.fetch_add(1, Ordering::AcqRel);
        *FOLDING.lock() = Some((game_id.to_string(), serial));
        Folding
    }
}

impl Drop for Folding {
    // Clears the mark that a game is folding.
    fn drop(&mut self) {
        *FOLDING.lock() = None;
    }
}

// Marks a rescued compile kept when its pipelines went in, or makes it compile again when none were found.
fn rescued(state: &mut GameState, dir: &Path, game_id: &str, moved: usize, all: bool) {
    if state.reach.is_some_and(|reach| !reach.reached) {
        state.reach = None;
    }
    if !all || !waiting_folders(dir).is_empty() {
        return;
    }
    if moved > 0 {
        state.d3dscache.kept = true;
        log::info!("shaders: {game_id}: the pipelines its last compile left outside the game's cache went in");
    } else {
        let _ = std::fs::remove_file(dir.join(WARMED_FILE));
        forget_counts(dir);
        state.complete_ms = None;
        log::info!("shaders: {game_id}: its last compile never reached the game's D3DSCache folder, so it compiles again");
    }
}

// ------------ Folding A Folder ------------
// A folder's dbs go into the game's folder (found, remembered or made before its first run) one by one; a damaged one
// flags the compile, and a folder that can't go in for good waits in <gameDir>\d3dscache for a later fold.

struct Home {
    path: PathBuf,
    exe: String,
}

type Report = Box<dyn Fn(u64, u64) + Send>;

struct FoldRun<'a> {
    root: PathBuf,
    dir: PathBuf,
    game_id: &'a str,
    game: Game,
    identity: Result<Option<AppIdentity>, &'static str>,
    stop: Arc<Stop>,
    state: FoldState,
    home: Option<Home>,
    moved: usize,
    cheap: bool,
    report: Option<Report>,
    bytes: (u64, u64),
    when: When,
}

impl FoldRun<'_> {
    // Returns the game's folder to fold into, choosing it on first use.
    fn home(&mut self) -> Result<&Home, Fail> {
        if self.home.is_none() {
            self.home = Some(self.find_home()?);
        }
        self.home.as_ref().ok_or_else(|| Fail::Refuse("the game's folder couldn't be chosen".into()))
    }

    // Chooses the game's folder, found, remembered or made before its first run, refusing a taken name.
    fn find_home(&mut self) -> Result<Home, Fail> {
        if let Some((folder, exe)) = find_game_folder(&self.root, &self.game, &self.state.folder, self.cheap) {
            (self.state.folder, self.state.exe) = (folder.name, exe.clone());
            return Ok(Home { path: folder.path, exe });
        }
        let state = &self.state;
        let remembered = !state.folder.is_empty() && self.game.owns(&state.exe) && folder_name(&state.exe) == state.folder;
        let path = self.root.join(&state.folder);
        let empty = |path: &Path| listing(path).is_none_or(|(stamp, _)| stamp.is_empty());
        let home = if is_link(&path) { followed(&path) } else { Some(path) };
        if let Some(path) = home.filter(|path| remembered && empty(path)) {
            std::fs::create_dir_all(&path).map_err(|e| Fail::Wait(e.to_string()))?;
            return Ok(Home { path, exe: state.exe.clone() });
        }
        if self.cheap && !looked_for(&self.game) {
            return Err(Fail::Wait("its D3DSCache folder is looked for once it closes".into()));
        }
        let name = folder_name(&self.game.launch);
        let path = self.root.join(&name);
        if is_link(&path) || (path.exists() && std::fs::read_dir(&path).map_or(true, |mut e| e.next().is_some())) {
            return Err(Fail::Refuse("the folder for the game's launch path holds something else".into()));
        }
        std::fs::create_dir_all(&path).map_err(|e| Fail::Wait(e.to_string()))?;
        log::info!("shaders: {}: its D3DSCache folder was made before its first run", self.game_id);
        (self.state.folder, self.state.exe, self.state.made) = (name.clone(), self.game.launch.clone(), name);
        Ok(Home { path, exe: self.game.launch.clone() })
    }

    // Puts one folder's dbs into the game's folder, dropping damaged ones, and returns the dbs copied whole.
    fn put_folder(&mut self, folder: &Path, into: Option<&Home>) -> Result<Vec<String>, Fail> {
        let (_, mut dbs) = listing(folder).ok_or_else(|| Fail::Wait("it couldn't be listed".into()))?;
        for db in &dbs {
            if [db.clone(), sidecar(db, "-wal"), sidecar(db, "-shm")].iter().any(|p| is_link(p)) {
                return Err(Fail::Refuse("one of its files is a link".into()));
            }
            if held(db) || held(&sidecar(db, "-wal")) {
                return Err(Fail::Wait("another program has its files open".into()));
            }
        }
        let mut damaged = Vec::new();
        for db in &dbs {
            match intact(db, &self.stop) {
                Ok(()) => {}
                Err(Fail::Damaged(why)) => damaged.push((db.clone(), why)),
                Err(other) => return Err(other),
            }
        }
        if !damaged.is_empty() && damaged.len() == dbs.len() {
            return Err(Fail::Damaged(damaged.remove(0).1));
        }
        for (db, why) in &damaged {
            log::warn!("shaders: {}: {why}, so that part of the compile is left out and compiles again", self.game_id);
            self.state.damaged = true;
            for file in [db.clone(), sidecar(db, "-wal"), sidecar(db, "-shm")] {
                let _ = std::fs::remove_file(file);
            }
        }
        dbs.retain(|db| !damaged.iter().any(|(bad, _)| bad == db));
        if dbs.is_empty() {
            return Ok(Vec::new());
        }
        let identity = self.identity.clone().map_err(|why| Fail::Refuse(why.into()))?;
        let (home_path, exe) = match into {
            Some(home) => (home.path.clone(), home.exe.clone()),
            None => self.home().map(|home| (home.path.clone(), home.exe.clone()))?,
        };
        let mut moved = Vec::new();
        for db in &dbs {
            self.stop.fail()?;
            let name = db.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let target = home_path.join(&name);
            if is_link(&target) {
                return Err(Fail::Refuse("the game's db is a link".into()));
            }
            let len = std::fs::metadata(db).map_or(0, |meta| meta.len());
            let in_place = !target.exists() && same_volume(db, &home_path);
            if !in_place && free_bytes_for(&home_path).is_some_and(|free| free < len + FREE_SLACK) {
                return Err(Fail::Wait("the game's drive is short of free space".into()));
            }
            let started = Instant::now();
            let how = if target.exists() {
                let game = &self.game;
                let into = len_of(&target);
                merge_db(db, &target, &|path| game.owns(path), identity.as_ref(), &self.stop)?;
                format!("merged into the game's {} db", megabytes(into))
            } else {
                copy_db(db, &target, &exe, identity.as_ref(), &self.stop)?;
                moved.push(name.clone());
                "moved in whole".to_string()
            };
            log::info!(
                "shaders: {}: {name} ({}) {how} in {} ms",
                self.game_id,
                megabytes(len),
                started.elapsed().as_millis()
            );
            if db_name(&name) == Some(true) {
                self.state.identity = Some(identity.clone().unwrap_or_default());
            }
            self.advance(len);
        }
        self.moved += dbs.len();
        Ok(moved)
    }

    // Adds the bytes handed over and reports the fold's progress.
    fn advance(&mut self, len: u64) {
        self.bytes.0 += len;
        self.bytes.1 = self.bytes.1.max(self.bytes.0);
        if let Some(report) = &self.report {
            report(self.bytes.0, self.bytes.1);
        }
    }

    // Returns the old folder of a game that moved, when it holds dbs naming only the old exe.
    fn moved_folder(&self) -> Option<PathBuf> {
        let state = &self.state;
        let gone = !state.exe.is_empty() && !self.game.owns(&state.exe) && !Path::new(&state.exe).exists();
        if !gone || state.folder.is_empty() {
            return None;
        }
        let path = self.root.join(&state.folder);
        let old = plain(&state.exe);
        let folder = read_folder(&path)?;
        let only_old = !folder.paths.is_empty() && folder.paths.iter().all(|p| plain(p) == old);
        (!folder.unreadable && !folder.dbs.is_empty() && !is_link(&path) && only_old).then_some(path)
    }

    // Folds a moved game's old folder into its new one, keeping the old record when it must wait.
    fn adopt_moved(&mut self) -> bool {
        let Some(old) = self.moved_folder() else {
            return true;
        };
        let was = (std::mem::take(&mut self.state.folder), std::mem::take(&mut self.state.exe));
        let made = std::mem::take(&mut self.state.made);
        self.home = None;
        let result = self.put_folder(&old, None);
        if matches!(result, Err(Fail::Wait(_))) {
            (self.state.folder, self.state.exe) = was;
            self.state.made = made;
            self.home = None;
        } else {
            log::info!("shaders: {}: the game moved, so its compiled pipelines follow it to its new folder", self.game_id);
        }
        self.settle(&old, result, false)
    }

    // Removes, keeps or sets aside a folder by how it went in, and tells whether it is dealt with.
    fn settle(&mut self, folder: &Path, result: Result<Vec<String>, Fail>, park: bool) -> bool {
        let id = self.game_id;
        match result {
            Ok(_) => {
                let _ = std::fs::remove_dir_all(folder);
                log::info!("shaders: {id}: the compiled pipelines in {} went into its D3DSCache folder", folder.display());
                true
            }
            Err(Fail::Wait(why)) => {
                log::info!("shaders: {id}: {} waits for a later fold: {why}", folder.display());
                false
            }
            Err(Fail::Damaged(why)) => {
                log::warn!("shaders: {id}: the compile's Windows shader cache is damaged ({why}), so it compiles again");
                self.state.damaged = true;
                let _ = std::fs::remove_dir_all(folder);
                true
            }
            Err(Fail::Refuse(why)) if park => match park_folder(folder, &waiting_dir(&self.dir)) {
                Ok(at) => {
                    log::warn!("shaders: {id}: {} can't go in ({why}), so it waits in {}", folder.display(), at.display());
                    self.state.refused = if why == OTHER_COMPILER { REFUSED_COMPILER.into() } else { String::new() };
                    true
                }
                Err(e) => {
                    log::warn!("shaders: {id}: {} can't go in ({why}) and couldn't be set aside ({e})", folder.display());
                    false
                }
            },
            Err(Fail::Refuse(why)) => {
                log::info!("shaders: {id}: {} still can't go in ({why})", folder.display());
                true
            }
        }
    }

    // Folds the staged, moved and waiting folders into the game's and tells whether all of them went in.
    fn fold(&mut self, exe_name: &str, rescue: bool) -> bool {
        clear_copying(&waiting_dir(&self.dir));
        let staged = staged_folders(&self.root, &self.dir, &self.game, exe_name, self.state.since_ms, rescue);
        let folders = staged.iter().map(|folder| folder.path.clone()).chain(waiting_folders(&self.dir));
        let moving = self.moved_folder();
        self.bytes.1 = folders.chain(moving).map(|path| folder_bytes(&path)).sum();
        if self.bytes.1 > 0 {
            let size = megabytes(self.bytes.1);
            log::info!("shaders: {}: {size} of compiled pipelines go into its D3DSCache {}", self.game_id, self.when.note());
            self.advance(0);
        }
        let mut all = self.adopt_moved();
        for folder in &staged {
            if self.stop.now() {
                all = false;
                break;
            }
            if let Some(made_by) = folder_compiler(&folder.path) {
                for waiting in waiting_folders(&self.dir) {
                    if folder_compiler(&waiting).is_some_and(|other| other != made_by) {
                        log::info!("shaders: {}: {} was an older driver's, so it was removed", self.game_id, waiting.display());
                        let _ = std::fs::remove_dir_all(&waiting);
                    }
                }
            }
            let result = self.put_folder(&folder.path, None);
            all &= self.settle(&folder.path, result, true);
        }
        if all && !self.stop.now() {
            self.state.since_ms = None;
        }
        self.reconcile_made();
        for waiting in waiting_folders(&self.dir) {
            if self.stop.now() {
                return false;
            }
            let result = self.put_folder(&waiting, None);
            all &= self.settle(&waiting, result, false);
        }
        if waiting_folders(&self.dir).is_empty() {
            self.state.refused.clear();
        }
        all && !self.stop.now()
    }

    // Merges a folder made before the first run into the one the game really uses, then removes it.
    fn reconcile_made(&mut self) {
        if self.state.made.is_empty() || self.stop.now() {
            return;
        }
        let made = self.root.join(&self.state.made);
        let Some((found, exe)) = find_game_folder(&self.root, &self.game, "", self.cheap) else {
            return;
        };
        if found.name == self.state.made || is_link(&made) {
            return;
        }
        let Some(ours) = read_folder(&made).filter(|f| !f.unreadable && f.paths.iter().all(|p| self.game.owns(p))) else {
            return;
        };
        let before = listing(&made).map(|(stamp, _)| stamp).unwrap_or_default();
        let home = Home { path: found.path.clone(), exe: exe.clone() };
        let Ok(moved) = self.put_folder(&ours.path, Some(&home)) else {
            return;
        };
        let after = listing(&made).map(|(stamp, _)| stamp).unwrap_or_default();
        let expected: Stamp = before.into_iter().filter(|(name, ..)| !moved.iter().any(|m| name.starts_with(m))).collect();
        let free = ours.dbs.iter().all(|db| !held(db));
        if after == expected && free && std::fs::remove_dir_all(&made).is_ok() {
            log::info!("shaders: {}: the D3DSCache folder made before its first run went into the one it uses", self.game_id);
            (self.state.made, self.state.folder, self.state.exe) = (String::new(), found.name, exe);
        }
    }

    // Records the game folder's db names and sizes after a fold, so a later look can tell whether they were trimmed.
    fn record(&mut self) {
        if self.state.folder.is_empty() {
            return;
        }
        let Some((stamp, _)) = listing(&self.root.join(&self.state.folder)) else {
            return;
        };
        self.state.dbs = stamp
            .into_iter()
            .filter(|(name, ..)| db_name(name).is_some())
            .map(|(name, len, _)| DbLength { name, len })
            .collect();
        self.state.read_ms = Some(now_ms());
    }
}

// Returns the total size of a folder's dbs.
fn folder_bytes(path: &Path) -> u64 {
    listing(path).map_or(0, |(_, dbs)| dbs.iter().filter_map(|db| std::fs::metadata(db).ok()).map(|m| m.len()).sum())
}

// Returns a size in megabytes with one decimal, for the log.
fn megabytes(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / MIB)
}

// Returns the hand-over speed in megabytes a second, zero within the first second.
fn hand_rate(done: u64, secs: f64) -> f64 {
    match done > 0 && secs >= 1.0 {
        true => done as f64 / MIB / secs,
        false => 0.0,
    }
}

// Copies a fold's results into the saved state, clearing the pending compile only if no newer one began.
fn keep_folded(saved: &mut GameState, folded: FoldState, since: Option<i64>, moved: bool) {
    let into = &mut saved.d3dscache;
    (into.folder, into.exe, into.made, into.identity) = (folded.folder, folded.exe, folded.made, folded.identity);
    into.damaged |= folded.damaged;
    if folded.since_ms.is_none() && into.since_ms == since {
        into.since_ms = None;
    }
    if moved {
        (into.dbs, into.read_ms) = (folded.dbs, folded.read_ms);
        if unreached(saved) {
            saved.reach = None;
        }
    }
}

// ------------ Shader Fold ------------
// How a staged D3DSCache db goes into the game's: the app identity Windows registers for the game, the safety rules
// (stop when the game starts, never a held file, never replace one), raw exe paths and the copy or insert-only merge.

const SHADER_CACHE_KEY: &str = r"Software\Microsoft\DirectX\ShaderCache";
pub(super) const STOP_EVERY: Duration = Duration::from_millis(250);
const PROGRESS_STEPS: i32 = 10_000;
const SCAN_CHUNK: usize = 4 << 20;
const SCAN_OVERLAP: usize = 4096;
const MIN_HEADER: usize = 3;
const MAX_HEADER: usize = 64;
pub(super) const OTHER_COMPILER: &str = "another driver compiled it";

// ------------ App Identity ------------
// The registry's DirectX shader cache registrations for the exe's final path decide the identity an adapter db carries:
// one is stamped, several refuse the fold, none (or an unreadable key with at most one) stamps none.
#[derive(Default, Debug)]
pub(super) struct RegistryRead {
    pub(super) unreadable: bool,
    pub(super) found: Vec<AppIdentity>,
}

// Returns the one identity Windows registers for the exe, none when unclear, or refuses several.
pub(super) fn decide_identity(read: &RegistryRead) -> Result<Option<AppIdentity>, &'static str> {
    match (read.unreadable, read.found.as_slice()) {
        (false, [one]) => Ok(Some(one.clone())),
        (_, [_, _, ..]) => Err("Windows registers the game's exe under more than one app identity"),
        _ => Ok(None),
    }
}

// Reads a DWORD or QWORD registry value as a number, zero when missing or of another type.
fn reg_number(key: &winreg::RegKey, name: &str) -> i64 {
    use winreg::enums::RegType;
    match key.get_raw_value(name) {
        Ok(value) if value.vtype == RegType::REG_DWORD && value.bytes.len() >= 4 => {
            i64::from(u32::from_le_bytes([value.bytes[0], value.bytes[1], value.bytes[2], value.bytes[3]]))
        }
        Ok(value) if value.vtype == RegType::REG_QWORD && value.bytes.len() >= 8 => {
            let mut bytes = [0u8; 8];
            bytes.copy_from_slice(&value.bytes[..8]);
            i64::from_le_bytes(bytes)
        }
        _ => 0,
    }
}

// Collects the DirectX shader cache identities registered for an exe path, noting unreadable keys.
pub(super) fn registry_read(final_path: &str) -> RegistryRead {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};
    use winreg::RegKey;
    let mut read = RegistryRead::default();
    let open = |parent: &RegKey, path: &str, read: &mut RegistryRead| match parent.open_subkey_with_flags(path, KEY_READ) {
        Ok(key) => Some(key),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(_) => {
            read.unreadable = true;
            None
        }
    };
    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let Some(cache) = open(&RegKey::predef(hive), SHADER_CACHE_KEY, &mut read) else {
            continue;
        };
        for installer in cache.enum_keys().collect::<Vec<_>>() {
            let Some(installer) = installer.ok().and_then(|name| open(&cache, &name, &mut read)) else {
                continue;
            };
            for app in installer.enum_keys().collect::<Vec<_>>() {
                let Some(app) = app.ok().and_then(|name| open(&installer, &name, &mut read)) else {
                    continue;
                };
                let exe = match app.get_value::<String, _>("ExePath") {
                    Ok(exe) => exe,
                    Err(e) if e.kind() == ErrorKind::NotFound => continue,
                    Err(_) => {
                        read.unreadable = true;
                        continue;
                    }
                };
                if plain(&exe) != plain(final_path) {
                    continue;
                }
                let identity = AppIdentity {
                    name: app.get_value("Name").ok(),
                    engine: app.get_value("EngineName").ok(),
                    version: reg_number(&app, "Version"),
                    engine_version: reg_number(&app, "EngineVersion"),
                };
                if !read.found.contains(&identity) {
                    read.found.push(identity);
                }
            }
        }
    }
    read
}

// ------------ Safety ------------
// A fold stops once the game is seen running (checked at most every 250 ms, also inside SQLite every 10,000 steps and
// before each rename), never touches a file another program holds, never goes through a link and never replaces a file.
pub(super) struct Stop {
    check: Box<dyn Fn() -> bool + Send + Sync>,
    seen: Mutex<(Option<Instant>, bool)>,
}

impl Stop {
    // Wraps the check that tells a fold to stop.
    pub(super) fn new(check: impl Fn() -> bool + Send + Sync + 'static) -> Arc<Stop> {
        Arc::new(Stop { check: Box::new(check), seen: Mutex::new((None, false)) })
    }

    // Tells whether the fold must stop, asking at most every 250 ms and staying stopped once seen.
    pub(super) fn now(&self) -> bool {
        let mut seen = self.seen.lock();
        if seen.1 || seen.0.is_some_and(|at| at.elapsed() < STOP_EVERY) {
            return seen.1;
        }
        seen.1 = (self.check)();
        seen.0 = Some(Instant::now());
        seen.1
    }

    // Returns a wait failure once the game has started, so the fold stops there.
    pub(super) fn fail(&self) -> Result<(), Fail> {
        match self.now() {
            true => Err(Fail::Wait("the game started".into())),
            false => Ok(()),
        }
    }
}

// Tells whether another program holds a file open, false when it is missing.
pub(super) fn held(path: &Path) -> bool {
    match OpenOptions::new().read(true).write(true).share_mode(0).open(path) {
        Ok(_) => false,
        Err(e) => e.kind() != ErrorKind::NotFound,
    }
}

// Returns a file's size, zero when it is missing.
fn len_of(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

// Tells whether two paths are on the same volume.
pub(super) fn same_volume(a: &Path, b: &Path) -> bool {
    matches!((file_id(a), file_id(b)), (Some((x, _)), Some((y, _))) if x == y)
}

// Moves a file or folder, failing rather than replacing anything at the target.
pub(super) fn move_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    let (from, to) = (process::wide_path(from), process::wide_path(to));
    match unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } {
        0 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    }
}

// ------------ Setting A Folder Aside ------------
// A folder that can't go in moves to the waiting folder under a free name; across volumes it is copied into
// <name>.copying first, and a copy cut short is removed then or at the next fold.

// Sets a folder aside in the waiting folder under a free name and returns where it went.
pub(super) fn park_folder(folder: &Path, waiting: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(waiting)?;
    let name = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let dest = (1..1000)
        .map(|n| waiting.join(if n == 1 { name.clone() } else { format!("{name}-{n}") }))
        .find(|dest| !dest.exists() && !sidecar(dest, COPYING).exists())
        .ok_or_else(|| std::io::Error::other("no free name"))?;
    if same_volume(folder, waiting) {
        move_no_replace(folder, &dest)?;
        return Ok(dest);
    }
    let copying = sidecar(&dest, COPYING);
    let copied = (|| {
        std::fs::create_dir_all(&copying)?;
        for entry in std::fs::read_dir(folder)?.flatten() {
            if entry.file_type().is_ok_and(|t| t.is_file()) {
                std::fs::copy(entry.path(), copying.join(entry.file_name()))?;
            }
        }
        move_no_replace(&copying, &dest)
    })();
    if let Err(e) = copied {
        let _ = std::fs::remove_dir_all(&copying);
        return Err(e);
    }
    std::fs::remove_dir_all(folder)?;
    Ok(dest)
}

// Removes copies into the waiting folder that were cut short.
pub(super) fn clear_copying(waiting: &Path) {
    let Ok(entries) = std::fs::read_dir(waiting) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        if path.to_string_lossy().ends_with(COPYING) && !is_link(&path) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

// ------------ Exe Paths In Raw Bytes ------------
// app_id rows still only in a WAL, or in a db SQLite can't open, are read from raw bytes by their record header, so a
// ".exe" inside a folder name can't cut a path.

// Reads a SQLite varint, returning its value and its length in bytes.
fn varint(bytes: &[u8]) -> Option<(u64, usize)> {
    let mut value = 0u64;
    for (i, byte) in bytes.iter().take(9).enumerate() {
        if i == 8 {
            return Some(((value << 8) | u64::from(*byte), 9));
        }
        value = (value << 7) | u64::from(byte & 0x7f);
        if byte & 0x80 == 0 {
            return Some((value, i + 1));
        }
    }
    None
}

// Reads the exe path of the app_id record whose text starts here, when a fitting header precedes it.
fn record_path(bytes: &[u8], start: usize) -> Option<String> {
    for header in MIN_HEADER..=MAX_HEADER {
        let Some(record) = start.checked_sub(header) else {
            break;
        };
        if usize::from(bytes[record]) != header {
            continue;
        }
        let types = &bytes[record + 1..start];
        let Some((first, used)) = varint(types).filter(|(t, _)| matches!(t, 0 | 8 | 9)) else {
            continue;
        };
        let Some((text, more)) = varint(&types[used..]).filter(|(t, _)| *t >= 13 && t % 2 == 1) else {
            continue;
        };
        let mut at = used + more;
        while at < types.len() {
            match varint(&types[at..]) {
                Some((_, n)) => at += n,
                None => break,
            }
        }
        if at != types.len() || first > 9 {
            continue;
        }
        let len = usize::try_from((text - 13) / 2).ok()?;
        let path = std::str::from_utf8(bytes.get(start..start.checked_add(len)?)?).ok()?;
        if path.len() > 4 && path[path.len() - 4..].eq_ignore_ascii_case(".exe") {
            return Some(path.to_string());
        }
    }
    None
}

// Adds every exe path found in app_id records within a byte window.
fn row_paths(bytes: &[u8], into: &mut BTreeSet<String>) {
    for i in 1..bytes.len().saturating_sub(1) {
        if bytes[i] == b':' && bytes[i + 1] == b'\\' && bytes[i - 1].is_ascii_alphabetic() {
            if let Some(path) = record_path(bytes, i - 1) {
                into.insert(path);
            }
        }
    }
}

// Scans a file's raw bytes in overlapping chunks for app_id exe paths, or nothing when unreadable.
pub(super) fn raw_paths(path: &Path) -> Option<BTreeSet<String>> {
    let mut file = File::open(path).ok()?;
    let (mut found, mut window, mut chunk) = (BTreeSet::new(), Vec::new(), vec![0u8; SCAN_CHUNK]);
    loop {
        let read = file.read(&mut chunk).ok()?;
        if read == 0 {
            return Some(found);
        }
        window.extend_from_slice(&chunk[..read]);
        row_paths(&window, &mut found);
        let keep = window.len().saturating_sub(SCAN_OVERLAP);
        window.drain(..keep);
    }
}

// ------------ Putting A Db In ------------
// A missing target gets the whole file, checkpointed, checked and stamped with the game's exe (and identity on the adapter
// db); an existing one gets only the keys and values it lacks, under an exclusive lock, never overwriting or deleting.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Fail {
    Wait(String),
    Refuse(String),
    Damaged(String),
}

impl From<rusqlite::Error> for Fail {
    // Turns a SQLite error into a wait when the game started or the db was busy, else a refusal.
    fn from(e: rusqlite::Error) -> Fail {
        match e.sqlite_error_code() {
            Some(ErrorCode::OperationInterrupted) => Fail::Wait("the game started".into()),
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => {
                Fail::Wait("it is in use by another process".into())
            }
            _ => Fail::Refuse(e.to_string()),
        }
    }
}

// Opens a db for writing without waiting on locks.
fn open_rw(db: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(Duration::ZERO)?;
    Ok(conn)
}

// Runs SQLite's quick check on one schema and tells whether it passed.
fn quick_check(conn: &Connection, schema: &str) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(&format!("PRAGMA {schema}.quick_check"))?;
    let rows: Vec<String> = stmt.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(rows == ["ok"])
}

// Checks a db with SQLite, failing as damaged when corrupt and as a wait when it can't be opened or the fold stops.
pub(super) fn intact(db: &Path, stop: &Arc<Stop>) -> Result<(), Fail> {
    let damaged = |why: String| Fail::Damaged(format!("{} {why}", db.display()));
    let watch = Arc::clone(stop);
    let checked = open_rw(db).and_then(|mut conn| {
        conn.progress_handler(PROGRESS_STEPS, Some(move || watch.now()))?;
        quick_check(&conn, "main")
    });
    match checked {
        Ok(true) => Ok(()),
        Ok(false) => Err(damaged("fails SQLite's check".into())),
        Err(e) if matches!(e.sqlite_error_code(), Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)) => {
            Err(damaged(format!("is damaged ({e})")))
        }
        Err(e) => Err(Fail::Wait(format!("{} couldn't be checked ({e})", db.display()))),
    }
}

// Returns a db schema's tables and their SQL as one text, to compare two dbs.
fn fingerprint(conn: &Connection, schema: &str) -> rusqlite::Result<String> {
    let sql = format!("SELECT name || ':' || ifnull(sql, '') FROM {schema}.sqlite_master");
    let mut rows: Vec<String> = conn.prepare(&sql)?.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
    rows.sort();
    Ok(rows.join("|"))
}

// Returns a db's compiler rows as one text, or nothing without a compiler table.
fn compiler(conn: &Connection, schema: &str) -> rusqlite::Result<Option<String>> {
    if !tables(conn, schema)?.contains("compiler_id") {
        return Ok(None);
    }
    let sql = format!(
        "SELECT ifnull(abi, '') || ':' || ifnull(version, '') || ':' || ifnull(family, '') FROM {schema}.compiler_id \
         ORDER BY id"
    );
    let rows: Vec<String> = conn.prepare(&sql)?.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(Some(rows.join("|")))
}

// Returns the compiler that made a folder's adapter db, or nothing.
pub(super) fn folder_compiler(folder: &Path) -> Option<String> {
    let (_, dbs) = listing(folder)?;
    let adapter = dbs.iter().find(|db| db.file_name().is_some_and(|n| db_name(&n.to_string_lossy()) == Some(true)))?;
    let conn = open_immutable(adapter).ok()?;
    compiler(&conn, "main").ok().flatten().filter(|c| !c.is_empty())
}

// Folds a db's write-ahead log into it, waiting when that can't finish.
fn checkpoint(conn: &Connection) -> Result<(), Fail> {
    let busy: i64 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
    match busy {
        0 => Ok(()),
        _ => Err(Fail::Wait("its write-ahead log couldn't be checkpointed".into())),
    }
}

// Names the game's exe in every app_id row, and its identity on the adapter db, then checkpoints.
fn stamp_db(db: &Path, exe: &str, identity: Option<&AppIdentity>, adapter: bool) -> Result<(), Fail> {
    let conn = open_rw(db)?;
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let stamped = (|| -> Result<(), Fail> {
        conn.execute("UPDATE app_id SET exe_path = ?1", [exe])?;
        let (rows, named): (i64, i64) = conn.query_row(
            "SELECT count(*), count(CASE WHEN exe_path = ?1 THEN 1 END) FROM app_id",
            [exe],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if rows == 0 || rows != named {
            return Err(Fail::Refuse("its app_id rows couldn't all name the game's exe".into()));
        }
        if adapter {
            let id = identity.cloned().unwrap_or_default();
            conn.execute(
                "UPDATE app_id SET app_name = ?1, engine_name = ?2, app_version = ?3, engine_version = ?4",
                params![id.name, id.engine, id.version, id.engine_version],
            )?;
        }
        Ok(conn.execute_batch("COMMIT")?)
    })();
    if stamped.is_err() {
        let _ = conn.execute_batch("ROLLBACK");
    }
    stamped?;
    checkpoint(&conn)
}

// Moves or copies a staged db in as the game's, checked and stamped, never replacing a file.
pub(super) fn copy_db(staged: &Path, target: &Path, exe: &str, identity: Option<&AppIdentity>, stop: &Stop) -> Result<(), Fail> {
    let adapter = target.file_name().is_some_and(|n| db_name(&n.to_string_lossy()) == Some(true));
    if len_of(&sidecar(target, "-wal")) > 0 {
        return Err(Fail::Refuse("a write-ahead log sits where the game's db would go".into()));
    }
    {
        let conn = open_rw(staged)?;
        checkpoint(&conn)?;
        if !quick_check(&conn, "main")? {
            return Err(Fail::Damaged("it fails SQLite's check".into()));
        }
        if !cache_tables(&tables(&conn, "main")?) {
            return Err(Fail::Refuse("it isn't a shader cache db".into()));
        }
    }
    let home = target.parent().ok_or_else(|| Fail::Refuse("the game's folder is missing".into()))?;
    if same_volume(staged, home) {
        stamp_db(staged, exe, identity, adapter)?;
        if len_of(&sidecar(staged, "-wal")) > 0 || held(staged) {
            return Err(Fail::Wait("it was opened again before it could move".into()));
        }
        stop.fail()?;
        move_no_replace(staged, target).map_err(|e| Fail::Wait(format!("it couldn't move in ({e})")))?;
        let _ = std::fs::remove_file(sidecar(staged, "-shm"));
        let _ = std::fs::remove_file(sidecar(staged, "-wal"));
        return Ok(());
    }
    let temp = sidecar(target, &format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
    let copied = (|| -> Result<(), Fail> {
        let mut source = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(staged)
            .map_err(|e| Fail::Wait(format!("it couldn't be read alone ({e})")))?;
        let mut copy = OpenOptions::new().write(true).create_new(true).open(&temp).map_err(|e| Fail::Wait(e.to_string()))?;
        std::io::copy(&mut source, &mut copy).map_err(|e| Fail::Wait(e.to_string()))?;
        drop(copy);
        stamp_db(&temp, exe, identity, adapter)?;
        if len_of(&sidecar(&temp, "-wal")) > 0 {
            return Err(Fail::Wait("its copy kept a write-ahead log".into()));
        }
        stop.fail()?;
        move_no_replace(&temp, target).map_err(|e| Fail::Wait(format!("it couldn't move in ({e})")))
    })();
    for leftover in [temp.clone(), sidecar(&temp, "-wal"), sidecar(&temp, "-shm")] {
        let _ = std::fs::remove_file(leftover);
    }
    copied?;
    let _ = std::fs::remove_file(staged);
    Ok(())
}

// Tells whether the staged db holds keys or values the game's db lacks.
fn missing_entries(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS (SELECT 1 FROM staged.keys s WHERE NOT EXISTS (SELECT 1 FROM main.keys m WHERE m.key = s.key)) \
         OR EXISTS (SELECT 1 FROM staged.vals v JOIN staged.keys s ON s.keyid = v.keyid \
         JOIN main.keys m ON m.key = s.key \
         WHERE NOT EXISTS (SELECT 1 FROM main.vals x WHERE x.keyid = m.keyid AND x.type = v.type))",
        [],
        |row| row.get(0),
    )
}

// Adds only the keys and values the game's db lacks, refusing another exe, identity or compiler.
pub(super) fn merge_db(
    staged: &Path,
    target: &Path,
    owns: &dyn Fn(&str) -> bool,
    identity: Option<&AppIdentity>,
    stop: &Arc<Stop>,
) -> Result<(), Fail> {
    let adapter = target.file_name().is_some_and(|n| db_name(&n.to_string_lossy()) == Some(true));
    if held(target) || held(&sidecar(target, "-wal")) {
        return Err(Fail::Wait("the game's db is in use by another process".into()));
    }
    let mut conn = open_rw(target)?;
    let watch = Arc::clone(stop);
    conn.progress_handler(PROGRESS_STEPS, Some(move || watch.now()))?;
    conn.execute_batch("PRAGMA main.locking_mode = EXCLUSIVE")?;
    conn.query_row("SELECT count(*) FROM main.sqlite_master", [], |row| row.get::<_, i64>(0))?;
    conn.execute("ATTACH DATABASE ?1 AS staged", [staged.to_string_lossy().into_owned()])?;
    if fingerprint(&conn, "main")? != fingerprint(&conn, "staged")? {
        return Err(Fail::Refuse("its tables differ from the game's db".into()));
    }
    let compilers = (compiler(&conn, "main")?, compiler(&conn, "staged")?);
    if compilers.0.is_some() && (compilers.0 != compilers.1 || compilers.0.as_deref() == Some("")) {
        return Err(Fail::Refuse(OTHER_COMPILER.into()));
    }
    stop.fail()?;
    let missing = missing_entries(&conn)?;
    conn.execute_batch("BEGIN IMMEDIATE")?;
    let merged = (|| -> Result<(), Fail> {
        let sql = "SELECT exe_path, app_name, engine_name, ifnull(app_version, 0), ifnull(engine_version, 0) FROM main.app_id";
        let rows: Vec<(Option<String>, AppIdentity)> = conn
            .prepare(sql)?
            .query_map([], |row| {
                let identity =
                    AppIdentity { name: row.get(1)?, engine: row.get(2)?, version: row.get(3)?, engine_version: row.get(4)? };
                Ok((row.get(0)?, identity))
            })?
            .collect::<rusqlite::Result<_>>()?;
        if rows.iter().any(|(exe, _)| !exe.as_deref().is_some_and(owns)) {
            return Err(Fail::Refuse("the game's db names another exe".into()));
        }
        if let Some(registered) = identity {
            if rows.iter().any(|(_, id)| !id.none() && id != registered) {
                return Err(Fail::Refuse("the game's db carries another app identity".into()));
            }
            if adapter {
                conn.execute(
                    "UPDATE main.app_id SET app_name = ?1, engine_name = ?2, app_version = ?3, engine_version = ?4 \
                     WHERE app_name IS NULL AND engine_name IS NULL AND ifnull(app_version, 0) = 0 \
                     AND ifnull(engine_version, 0) = 0",
                    params![registered.name, registered.engine, registered.version, registered.engine_version],
                )?;
            }
        }
        if !missing {
            return Ok(conn.execute_batch("COMMIT")?);
        }
        conn.execute_batch(
            "INSERT INTO main.keys(key, last_accessed) SELECT s.key, s.last_accessed FROM staged.keys s \
             WHERE NOT EXISTS (SELECT 1 FROM main.keys m WHERE m.key = s.key) ORDER BY s.keyid; \
             INSERT INTO main.vals(keyid, type, value) SELECT m.keyid, v.type, v.value FROM staged.vals v \
             JOIN staged.keys s ON s.keyid = v.keyid JOIN main.keys m ON m.key = s.key \
             WHERE NOT EXISTS (SELECT 1 FROM main.vals x WHERE x.keyid = m.keyid AND x.type = v.type);",
        )?;
        stop.fail()?;
        Ok(conn.execute_batch("COMMIT")?)
    })();
    if merged.is_err() {
        let _ = conn.execute_batch("ROLLBACK");
    }
    merged
}

// ------------ Shader D3DSCache On Disk ------------
// What a game holds in Windows' D3DSCache on NVIDIA 621 and later: whether its compiled pipelines are still there, how
// much its folders take, and clearing them with the staged and waiting ones. Dbs are only listed here, never opened.

const MIN_BYTES: u64 = 1 << 20;
const MAX_NAME: usize = 16;

// Tells whether a name looks like a D3DSCache folder name, short lowercase hex.
fn folder_named(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// Keeps only the valid folder names, sorted and without repeats.
fn named(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut names: Vec<String> = names.into_iter().filter(|name| folder_named(name)).collect();
    names.sort();
    names.dedup();
    names
}

// Returns the game's recorded D3DSCache folder and the one made before its first run.
fn recorded_names(state: &GameState) -> Vec<String> {
    named([state.d3dscache.folder.clone(), state.d3dscache.made.clone()])
}

// Returns the game's recorded folder names plus the one its launch path names.
fn game_names(state: &GameState, exe: Option<&Path>) -> Vec<String> {
    let launch = exe.map(|exe| folder_name(&exe.to_string_lossy()));
    named(recorded_names(state).into_iter().chain(launch))
}

// Tells whether a file is a plain file and not a link.
fn plain_file(meta: &std::fs::Metadata) -> bool {
    meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

// ------------ Whether The Pipelines Are Still There ------------
// D3DSCache decides a kept D3D12 compile on NVIDIA 621 or later, and DXCache counts too only for ray tracing.
// A db the game made again after the fold counts as lost. One restored or copied over still holds what it held.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct DbSeen {
    pub(super) name: String,
    pub(super) len: u64,
    pub(super) created_ms: Option<i64>,
    pub(super) modified_ms: Option<i64>,
}

// Tells whether D3DSCache decides if the game's DX12 compile is still there.
pub(super) fn decides(state: &GameState) -> bool {
    state.api == "dx12" && state.d3dscache.kept && compiled_on_d3dscache(state)
}

// Tells whether DXCache counts too, because the compile held ray tracing state objects.
pub(super) fn dx_counts(state: &GameState) -> bool {
    state.d3dscache.traced
}

// Lists the dbs in the named folders with sizes and times, skipping missing folders, or nothing on error.
pub(super) fn seen_dbs(root: &Path, names: &[String]) -> Option<Vec<DbSeen>> {
    let mut dbs = Vec::new();
    for name in names {
        let entries = match std::fs::read_dir(root.join(name)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => return None,
        };
        for entry in entries {
            let entry = entry.ok()?;
            let file = entry.file_name().to_string_lossy().into_owned();
            if file.len() <= DB_SUFFIX.len() || !file[file.len() - DB_SUFFIX.len()..].eq_ignore_ascii_case(DB_SUFFIX) {
                continue;
            }
            let meta = entry.metadata().ok()?;
            if meta.is_file() {
                let (created_ms, modified_ms) = (meta.created().ok().map(millis), meta.modified().ok().map(millis));
                dbs.push(DbSeen { name: file, len: meta.len(), created_ms, modified_ms });
            }
        }
    }
    Some(dbs)
}

// Tells whether a folder holds anything, false when missing and nothing when unreadable.
fn holds_any(dir: &Path) -> Option<bool> {
    match std::fs::read_dir(dir) {
        Ok(mut entries) => Some(entries.next().is_some()),
        Err(e) if e.kind() == ErrorKind::NotFound => Some(false),
        Err(_) => None,
    }
}

// Tells whether the game's dbs are gone, or trimmed past the allowed share since the fold.
pub(super) fn trimmed(
    recorded: &[DbLength],
    now: &[DbSeen],
    fold_ms: Option<i64>,
    waiting: Option<bool>,
) -> Option<CacheLoss> {
    if now.is_empty() {
        return (waiting == Some(false)).then_some(CacheLoss::Gone);
    }
    let written_since = |db: &DbSeen, made: i64| db.modified_ms.is_none_or(|written| made <= written);
    let made_after =
        |db: &DbSeen| matches!((db.created_ms, fold_ms), (Some(made), Some(fold)) if made > fold && written_since(db, made));
    let held = |name: &str| {
        let same = |db: &&DbSeen| db.name.eq_ignore_ascii_case(name) && !made_after(db);
        now.iter().filter(same).map(|db| db.len).max().unwrap_or(0)
    };
    let was: u64 = recorded.iter().map(|db| db.len).sum();
    let kept: u64 = recorded.iter().map(|db| held(&db.name).min(db.len)).sum();
    ((kept as f64) < was as f64 * (1.0 - TRIMMED_SHARE)).then_some(CacheLoss::PartGone)
}

// Tells whether the game's compiled pipelines left D3DSCache, unknown while a compile or fold runs.
pub(super) fn presence(root: &Path, dir: &Path, state: &GameState, free: impl Fn() -> bool) -> Option<CacheLoss> {
    let names = recorded_names(state);
    if names.is_empty() || state.d3dscache.since_ms.is_some() || !free() {
        return None;
    }
    let now = seen_dbs(root, &names)?;
    let found = trimmed(&state.d3dscache.dbs, &now, state.d3dscache.read_ms, holds_any(&waiting_dir(dir)));
    found.filter(|_| free())
}

// Checks the game's D3DSCache for lost pipelines, unknown while its fold or compile is pending.
pub(super) fn d3d12_loss(game_id: &str, dir: &Path, state: &GameState) -> Option<CacheLoss> {
    let free = || !folding(game_id) && load_state(dir).d3dscache.since_ms.is_none();
    presence(&root()?, dir, state, free)
}

// Joins the D3DSCache and DXCache verdicts, DXCache counting only when the compile traced rays.
pub(super) fn combined(d3d12: Option<CacheLoss>, dx: Option<CacheLoss>, dx_counts: bool) -> Option<CacheLoss> {
    if !dx_counts {
        return d3d12;
    }
    let lost = |loss: Option<CacheLoss>| loss.filter(|loss| loss.lost());
    match (lost(d3d12), lost(dx)) {
        (Some(CacheLoss::Gone), Some(CacheLoss::Gone)) => Some(CacheLoss::Gone),
        (None, None) => dx.or(d3d12),
        _ => Some(CacheLoss::PartGone),
    }
}

// ------------ Disk Space ------------
// With the current driver on 621 or later, a game's D3DSCache bytes are its recorded folder's, the one made before its
// first run and the one its launch path names, links skipped; under 1 MiB is dbs without pipelines and counts nothing.

// Sums the sizes of the plain files directly in a folder.
fn files_bytes(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries.flatten().filter_map(|entry| entry.metadata().ok()).filter(plain_file).map(|meta| meta.len()).sum()
}

// Sums the named folders' files, skipping links, and gives nothing under 1 MiB.
pub(super) fn folders_bytes(root: &Path, names: &[String]) -> Option<u64> {
    let folders = names.iter().map(|name| root.join(name)).filter(|path| !is_link(path));
    let total: u64 = folders.map(|path| files_bytes(&path)).sum();
    (total >= MIN_BYTES).then_some(total)
}

// Returns the game's D3DSCache bytes on NVIDIA 621 or later, and nothing otherwise.
pub(super) fn game_bytes(state: &GameState, exe: Option<&Path>, gpu: &Gpu) -> Option<u64> {
    if !on_d3dscache(gpu) {
        return None;
    }
    folders_bytes(&root()?, &game_names(state, exe))
}

// Returns the game's D3DSCache bytes, finding its exe from its install folder.
pub(in crate::backend) fn launched_bytes(app: &App, game_id: &str, state: &GameState, gpu: &Gpu) -> Option<u64> {
    if !on_d3dscache(gpu) {
        return None;
    }
    let profile = game_profiles::profile(game_id);
    let exe = game_path(app, game_id).and_then(|root| client_exe(Path::new(&root), profile));
    game_bytes(state, exe.as_deref(), gpu)
}

// ------------ Clearing ------------
// Staged and waiting folders always go, the game's own only on NVIDIA 621 or later or after a compile made there.
// Never a link, a folder another exe shares or an unreadable one.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Cleared {
    pub(super) folders: usize,
    pub(super) bytes: u64,
}

// Deletes a folder's plain files and the folder itself, returning the bytes freed, never through a link.
fn empty_folder(path: &Path) -> Option<u64> {
    if is_link(path) {
        return None;
    }
    let mut bytes = 0;
    for entry in std::fs::read_dir(path).ok()?.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if plain_file(&meta) && std::fs::remove_file(entry.path()).is_ok() {
            bytes += meta.len();
        }
    }
    let _ = std::fs::remove_dir(path);
    Some(bytes)
}

// Deletes the game's waiting folders, never following a link.
fn clear_waiting(dir: &Path) {
    let waiting = waiting_dir(dir);
    if is_link(&waiting) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(&waiting) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if is_link(&path) {
            continue;
        }
        let _ = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
    }
    let _ = std::fs::remove_dir(&waiting);
}

// Deletes the staged folders and the waiting folder, plus the game's own when asked, and counts them.
pub(super) fn clear_folders(
    root: &Path,
    dir: &Path,
    state: &GameState,
    exes: &[PathBuf],
    exe_name: &str,
    own: bool,
) -> Cleared {
    let games: Vec<Game> = exes.iter().map(|exe| Game::new(exe)).collect();
    let nobody = Game::new(Path::new(""));
    let lead = games.first().unwrap_or(&nobody);
    let mut folders: Vec<PathBuf> =
        staged_folders(root, dir, lead, exe_name, None, own).into_iter().map(|folder| folder.path).collect();
    if own {
        let game_owns = |path: &String| games.iter().any(|game| game.owns(path));
        let owned = |folder: &Folder| !folder.unreadable && folder.paths.iter().all(game_owns);
        let theirs = |path: &PathBuf| read_folder(path).is_some_and(|f| !f.paths.is_empty() && owned(&f));
        folders.extend(folders_in(root).into_iter().filter(theirs));
        let recorded = recorded_names(state).into_iter().map(|name| root.join(name));
        folders.extend(recorded.filter(|path| read_folder(path).is_some_and(|f| f.dbs.is_empty() || owned(&f))));
    }
    folders.sort();
    folders.dedup();
    let mut cleared = Cleared::default();
    for bytes in folders.iter().filter_map(|folder| empty_folder(folder)) {
        cleared.folders += 1;
        cleared.bytes += bytes;
    }
    clear_waiting(dir);
    cleared
}

// Tells whether clearing takes the game's own folder too, by driver, Windows or where it compiled.
fn clears_own(gpu: Option<&Gpu>, windows_keeps: bool, state: &GameState) -> bool {
    (gpu.is_some_and(driver_moved) && windows_keeps) || compiled_on_d3dscache(state)
}

impl ShaderService {
    // Clears the game's D3DSCache folders in the background, halting any fold first, and logs what went.
    pub(super) async fn clear_d3dscache(&self, game_id: &str, dir: &Path) {
        let located = self.locate(game_id).await.ok().map(|(_, exe, _)| exe);
        let (id, dir, gpu) = (game_id.to_string(), dir.to_path_buf(), self.gpu());
        let cleared = host::spawn_blocking(move || {
            let _halt = Halt::new(&id);
            let state = load_state(&dir);
            let own = clears_own(gpu.as_ref(), windows_keeps(), &state);
            let mut exes: Vec<PathBuf> = located.into_iter().collect();
            exes.extend(Some(&state.d3dscache.exe).filter(|exe| !exe.is_empty()).map(PathBuf::from));
            let exe_name = game_profiles::client_process_name(game_profiles::profile(&id));
            let _turn = turn();
            root().map(|root| clear_folders(&root, &dir, &state, &exes, exe_name, own))
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
        if cleared.folders > 0 {
            let mib = cleared.bytes as f64 / (1u64 << 20) as f64;
            log::info!("shaders: {game_id}: removed {} D3DSCache folders ({mib:.1} MiB)", cleared.folders);
        }
    }
}

// ------------ Windows' Disk Cleanup ------------
// Windows' automatic cleanup empties D3DSCache when the "D3D Shader Cache" handler's Autorun is 1 and Storage Sense is
// on (its policy, else the user's switch). Kept: Autorun is 0. Only read here; the GPU tool changes it as administrator.
const CLEANUP_HANDLER: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\VolumeCaches\D3D Shader Cache";
const SENSE_POLICY: &str = r"SOFTWARE\Policies\Microsoft\Windows\StorageSense";
const SENSE_USER: &str = r"Software\Microsoft\Windows\CurrentVersion\StorageSense\Parameters\StoragePolicy";

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Cleanup {
    pub(super) present: bool,
    pub(super) kept: bool,
    pub(super) clears: bool,
}

// Works out whether Windows' cleanup keeps or empties D3DSCache from its registry values.
fn cleanup_of(autorun: Option<Option<u32>>, policy: Option<u32>, user: Option<u32>) -> Cleanup {
    let Some(autorun) = autorun else {
        return Cleanup::default();
    };
    let sense = policy.or(user) == Some(1);
    Cleanup { present: true, kept: autorun == Some(0), clears: autorun == Some(1) && sense }
}

// Reads Windows' Disk Cleanup and Storage Sense settings for D3DSCache.
pub(super) fn cleanup() -> Cleanup {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;
    let machine = RegKey::predef(HKEY_LOCAL_MACHINE);
    let dword = |key: &RegKey, name: &str| key.get_value::<u32, _>(name).ok();
    let autorun = machine.open_subkey(CLEANUP_HANDLER).ok().map(|handler| dword(&handler, "Autorun"));
    let policy = machine.open_subkey(SENSE_POLICY).ok().and_then(|key| dword(&key, "AllowStorageSenseGlobal"));
    let user = RegKey::predef(HKEY_CURRENT_USER).open_subkey(SENSE_USER).ok().and_then(|key| dword(&key, "01"));
    cleanup_of(autorun, policy, user)
}

// ------------ Tests ------------

#[cfg(test)]
pub(super) mod tests {
    use crate::backend::shaders::gpu::Vendor;

    use super::{sql_paths, Fail, FoldState, OTHER_COMPILER, *};

    // ------------ Shader D3DSCache Tests ------------
    // Folder and db names, the driver and Windows boundary, rescues, folding, moving, damaged dbs, setting a folder
    // aside, the fields a compile and a fold save, the hand-over speed, a noted game run and a user's linked folder.

    #[test]
    fn folder_names_are_the_crc_64_of_the_exe_path_as_windows_names_them() {
        let cases = [
            (
                r"C:\Users\Yudoki\AppData\Roaming\Peebify Launcher\shaders\zzz\stage\Zenless Zone Zero\ZenlessZoneZero.exe",
                "2fce204f074eac3e",
            ),
            (
                r"C:\Users\Yudoki\AppData\Local\Programs\Peebify Launcher\games\Zenless Zone Zero\ZenlessZoneZero.exe",
                "1bf11e2878681b5c",
            ),
            (
                r"C:\Users\Yudoki\AppData\Local\Programs\Peebify Launcher\games\Wuthering Waves\Client\Binaries\Win64\Client-Win64-Shipping.exe",
                "6c98ef40b4c68a33",
            ),
        ];
        for (exe, name) in cases {
            assert_eq!(folder_name(exe), name, "{exe}");
        }
        assert_ne!(folder_name(r"c:\games\game.exe"), folder_name(r"C:\Games\Game.exe"), "the case counts");
    }

    #[test]
    fn the_boundary_is_driver_621_in_either_form_and_an_unknown_driver_is_older() {
        assert_eq!(gpu::driver_major("621.01"), Some(621));
        assert_eq!(gpu::driver_major("32.0.16.2101"), Some(621));
        assert_eq!(gpu::driver_major("31.0.15.8742"), Some(587));
        assert_eq!(gpu::driver_major(""), None);
        let kept = FoldState { windows_keeps: Some(true), ..FoldState::default() };
        let mut state = GameState {
            driver: "10de:2b85:1431196e:0020000000100835".into(),
            driver_label: "621.01".into(),
            d3dscache: kept,
            ..GameState::default()
        };
        assert!(compiled_on_d3dscache(&state));
        state.d3dscache.windows_keeps = Some(false);
        assert!(!compiled_on_d3dscache(&state), "compiled on a Windows that kept nothing in D3DSCache");
        state.d3dscache.windows_keeps = Some(true);
        state.driver_label = "617.42".into();
        assert!(!compiled_on_d3dscache(&state));
        state.driver = "1002:744c:0:1".into();
        state.driver_label = "625.00".into();
        assert!(!compiled_on_d3dscache(&state), "only NVIDIA's cache moved");
    }

    #[test]
    fn windows_keeps_d3dscache_from_build_26100_and_an_unread_build_counts_as_keeping_it() {
        assert!(!keeps_d3dscache(Some(19_045)), "Windows 10");
        assert!(!keeps_d3dscache(Some(22_631)), "Windows 11 23H2");
        assert!(keeps_d3dscache(Some(26_100)) && keeps_d3dscache(Some(26_300)));
        assert!(keeps_d3dscache(None));
    }

    #[test]
    fn the_hand_over_speed_is_its_megabytes_over_the_whole_time_so_far() {
        assert_eq!(hand_rate(0, 10.0), 0.0);
        assert_eq!(hand_rate(64 << 20, 0.5), 0.0, "too soon to tell");
        assert_eq!(hand_rate(64 << 20, 4.0), 16.0);
    }

    #[test]
    fn a_run_of_the_game_is_noted_only_for_a_compile_set_aside_for_another_drivers_compiler() {
        let dir = temp("played");
        note_played(&dir);
        assert_eq!(load_state(&dir).d3dscache.refused, "");
        update_state(&dir, |state| state.d3dscache.refused = REFUSED_COMPILER.into()).unwrap();
        note_played(&dir);
        assert_eq!(load_state(&dir).d3dscache.refused, REFUSED_RAN);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_old_complete_direct3d_12_compiles_on_621_are_rescued() {
        let base = GameState {
            driver: "10de:2b85:1431196e:0020000000100835".into(),
            driver_label: "621.01".into(),
            api: "dx12".into(),
            complete_ms: Some(5),
            d3dscache: FoldState { windows_keeps: Some(true), ..FoldState::default() },
            ..GameState::default()
        };
        assert!(needs_rescue(&base));
        let older_windows = FoldState { windows_keeps: Some(false), ..FoldState::default() };
        assert!(!needs_rescue(&GameState { d3dscache: older_windows, ..base.clone() }), "it went to DXCache");
        assert!(!needs_rescue(&GameState { api: "dx11".into(), ..base.clone() }), "DirectX 11 stays in DXCache");
        assert!(!needs_rescue(&GameState { complete_ms: None, ..base.clone() }));
        let kept = GameState { d3dscache: FoldState { kept: true, ..FoldState::default() }, ..base };
        assert!(!needs_rescue(&kept));
    }

    #[test]
    fn runtime_db_names_are_a_guid_with_an_optional_adapter() {
        assert_eq!(db_name(ADAPTER), Some(true));
        assert_eq!(db_name("F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768.dxcache"), Some(false));
        assert_eq!(db_name("f4eb2d6c-ed2b-4bdd-ad9d-f913287e6768.dxcache"), None, "lowercase isn't the runtime's");
        assert_eq!(db_name("F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768.dxcache-wal"), None);
        assert_eq!(db_name("F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768_VEN_10DE&DEV_2B85.dxcache"), None);
        assert_eq!(db_name("F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768.idx"), None);
    }

    #[test]
    fn paths_match_under_a_stage_folder_ignoring_case_and_the_verbatim_prefix() {
        let stage = r"C:\Users\A\AppData\Roaming\Peebify Launcher\shaders\zzz\stage";
        assert!(under(r"c:\users\a\appdata\roaming\peebify launcher\shaders\zzz\stage\1\Game.exe", stage));
        assert!(under(r"\\?\C:\Users\A\AppData\Roaming\Peebify Launcher\shaders\zzz\stage\Game.exe", stage));
        assert!(!under(r"C:\Users\A\AppData\Roaming\Peebify Launcher\shaders\zzz\stage2\Game.exe", stage));
        assert!(!under(stage, stage));
        assert_eq!(verbatim_free(Path::new(r"\\?\UNC\server\share\x.exe")), r"\\server\share\x.exe");
    }

    #[test]
    fn a_fold_finds_the_staged_folder_and_makes_the_games_before_its_first_run() {
        let base = temp("fold");
        let (root, data, games) = (base.join("D3DSCache"), base.join("data").join("zzz"), base.join("games"));
        let exe = games.join("Game.exe");
        let staged_exe = data.join("stage").join("Root").join("Game.exe");
        for dir in [&root, &games, staged_exe.parent().unwrap()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(&exe, b"game").unwrap();
        std::fs::write(&staged_exe, b"warm").unwrap();
        let staged_path = staged_exe.to_string_lossy().into_owned();
        let staged_dir = root.join(folder_name(&staged_path));
        std::fs::create_dir_all(&staged_dir).unwrap();
        make_db(&staged_dir.join(ADAPTER), &staged_path, "NV_GB202", &[(b"k1", b"one"), (b"k2", b"two")]);
        let mut launch = run_for(&root, &data, &exe, true);
        assert!(!launch.fold("game.exe", false), "a launch never looks through every folder");
        assert!(staged_dir.exists() && launch.state.since_ms.is_some() && launch.state.made.is_empty());
        let mut run = run_for(&root, &data, &exe, false);
        assert!(run.fold("game.exe", false));
        run.record();
        let home = root.join(folder_name(&exe.to_string_lossy()));
        assert!(!staged_dir.exists(), "the staged folder goes once folded");
        assert_eq!(values(&home.join(ADAPTER)).len(), 2);
        assert_eq!(run.state.since_ms, None);
        assert_eq!(run.state.made, folder_name(&exe.to_string_lossy()));
        assert_eq!(run.state.identity, Some(AppIdentity::default()));
        assert_eq!(run.state.dbs.len(), 1);
        let found = find_game_folder(&root, &run.game, "", false).map(|(folder, path)| (folder.name, path));
        assert_eq!(found, Some((run.state.made.clone(), exe.to_string_lossy().into_owned())));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_moved_game_takes_its_compiled_pipelines_to_its_new_folder() {
        let base = temp("moved");
        let (root, data) = (base.join("D3DSCache"), base.join("data").join("zzz"));
        let (old_exe, new_exe) = (base.join("old").join("Game.exe"), base.join("new").join("Game.exe"));
        for dir in [&root, &data, new_exe.parent().unwrap()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(&new_exe, b"game").unwrap();
        let old_path = old_exe.to_string_lossy().into_owned();
        let old_dir = root.join(folder_name(&old_path));
        std::fs::create_dir_all(&old_dir).unwrap();
        make_db(&old_dir.join(ADAPTER), &old_path, "NV_GB202", &[(b"k1", b"one")]);
        let mut run = run_for(&root, &data, &new_exe, false);
        run.state = FoldState { folder: folder_name(&old_path), exe: old_path, ..FoldState::default() };
        assert!(run.fold("game.exe", false));
        let home = root.join(folder_name(&new_exe.to_string_lossy()));
        assert!(!old_dir.exists(), "the old location's folder goes");
        assert_eq!(values(&home.join(ADAPTER)).len(), 1);
        assert_eq!(sql_paths(&home.join(ADAPTER)), Some([new_exe.to_string_lossy().into_owned()].into()));
        assert_eq!(run.state.folder, folder_name(&new_exe.to_string_lossy()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_games_folder_is_found_while_a_db_still_keeps_its_tables_in_its_write_ahead_log() {
        let base = temp("wal-only");
        let (root, games) = (base.join("D3DSCache"), base.join("games"));
        let exe = games.join("Game.exe");
        std::fs::create_dir_all(&games).unwrap();
        std::fs::write(&exe, b"game").unwrap();
        let exe_path = exe.to_string_lossy().into_owned();
        let home = root.join(folder_name(&exe_path));
        std::fs::create_dir_all(&home).unwrap();
        make_db(&home.join(ADAPTER), &exe_path, "NV_GB202", &[(b"k1", b"one")]);
        let small = home.join("F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768.dxcache");
        let conn = rusqlite::Connection::open(&small).unwrap();
        conn.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true).unwrap();
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;").unwrap();
        conn.execute_batch(crate::backend::shaders::d3dscache::tests::SCHEMA).unwrap();
        conn.execute("INSERT INTO app_id VALUES (0, ?1, NULL, NULL, 0, 0, 7)", [&exe_path]).unwrap();
        drop(conn);
        assert!(std::fs::metadata(sidecar(&small, "-wal")).is_ok_and(|m| m.len() > 0), "the tables stay in the log");
        assert_eq!(sql_paths(&small), Some(BTreeSet::new()), "an empty main file names no exe yet");
        let folder = read_folder(&home).unwrap();
        assert!(!folder.unreadable);
        assert_eq!(folder.paths, BTreeSet::from([exe_path.clone()]));
        let found = find_game_folder(&root, &Game::new(&exe), "", false).map(|(folder, path)| (folder.name, path));
        assert_eq!(found, Some((folder_name(&exe_path), exe_path)));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_damaged_db_is_left_out_and_the_rest_of_its_folder_goes_in() {
        let base = temp("one-damaged");
        let (root, data, games) = (base.join("D3DSCache"), base.join("data").join("zzz"), base.join("games"));
        let exe = games.join("Game.exe");
        let staged_exe = data.join("stage").join("Root").join("Game.exe");
        for dir in [&root, &games, staged_exe.parent().unwrap()] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(&exe, b"game").unwrap();
        std::fs::write(&staged_exe, b"warm").unwrap();
        let staged_path = staged_exe.to_string_lossy().into_owned();
        let staged_dir = root.join(folder_name(&staged_path));
        std::fs::create_dir_all(&staged_dir).unwrap();
        make_db(&staged_dir.join(ADAPTER), &staged_path, "NV_GB202", &[(b"k1", b"one")]);
        std::fs::write(staged_dir.join("F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768.dxcache"), b"not a database").unwrap();
        let mut run = run_for(&root, &data, &exe, false);
        assert!(run.fold("game.exe", false));
        let home = root.join(folder_name(&exe.to_string_lossy()));
        assert_eq!(values(&home.join(ADAPTER)).len(), 1, "the intact db still went in");
        assert!(run.state.damaged, "the compile is flagged to compile again");
        let _ = std::fs::remove_dir_all(&base);
    }

    fn junction(link: &Path, target: &Path) -> bool {
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output();
        made.is_ok_and(|out| out.status.success())
    }

    #[test]
    fn a_users_junction_is_followed_by_name_to_a_plain_folder_outside_the_root_and_never_cleared_through() {
        let base = temp("junction");
        let (root, games, elsewhere) = (base.join("D3DSCache"), base.join("games"), base.join("elsewhere"));
        let hop = base.join("hop");
        for dir in [&root, &games, &elsewhere, &root.join("sibling")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let exe = games.join("Game.exe");
        std::fs::write(&exe, b"game").unwrap();
        let text = exe.to_string_lossy().into_owned();
        make_db(&elsewhere.join(ADAPTER), &text, "NV_GB202", &[(b"k", b"v")]);
        let link = root.join(folder_name(&text));
        if !junction(&link, &elsewhere)
            || !junction(&root.join("1"), &root.join("sibling"))
            || !junction(&hop, &elsewhere)
        {
            let _ = std::fs::remove_dir_all(&base);
            return;
        }
        assert!(junction(&root.join("2"), &hop));
        assert_eq!(followed(&root.join("1")), None, "a folder inside the root");
        assert_eq!(followed(&root.join("2")), None, "a link to a link");
        let found = find_game_folder(&root, &Game::new(&exe), "", true).unwrap();
        assert_eq!((found.0.name.as_str(), found.1.as_str()), (folder_name(&text).as_str(), text.as_str()));
        assert_eq!(plain(&found.0.path.to_string_lossy()), plain(&elsewhere.to_string_lossy()), "the target is read");
        let recorded = FoldState { folder: folder_name(&text), ..FoldState::default() };
        let state = GameState { d3dscache: recorded, ..GameState::default() };
        let data = base.join("data");
        let cleared = crate::backend::shaders::d3dscache::clear_folders(&root, &data, &state, &[exe], "Game.exe", true);
        assert_eq!(cleared.folders, 0);
        assert!(elsewhere.join(ADAPTER).exists(), "Clear never deletes through a link");
        let _ = std::fs::remove_dir_all(&base);
    }

    fn run_for<'a>(root: &Path, data: &Path, exe: &Path, cheap: bool) -> FoldRun<'a> {
        FoldRun {
            root: root.to_path_buf(),
            dir: data.to_path_buf(),
            game_id: "zzz",
            game: Game::new(exe),
            identity: Ok(None),
            stop: never(),
            state: FoldState { since_ms: Some(1), ..FoldState::default() },
            home: None,
            moved: 0,
            cheap,
            report: None,
            bytes: (0, 0),
            when: When::Start,
        }
    }

    #[test]
    fn a_folder_that_cant_be_set_aside_waits_and_keeps_the_compile_pending() {
        let base = temp("park-fails");
        let (folder, data) = (base.join("2fce204f074eac3e"), base.join("data"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(waiting_dir(&data), b"a file where the waiting folder goes").unwrap();
        let mut run = run_for(&base, &data, &base.join("Game.exe"), false);
        assert!(!run.settle(&folder, Err(Fail::Refuse("another identity".into())), true));
        assert!(folder.exists(), "it stays where the next fold finds it");
        std::fs::remove_file(waiting_dir(&data)).unwrap();
        assert!(run.settle(&folder, Err(Fail::Refuse("another identity".into())), true));
        assert!(!folder.exists() && waiting_folders(&data).len() == 1);
        assert_eq!(run.state.refused, "", "another identity isn't cleared by a run of the game");
        let compiled_by_another = base.join("1bf11e2878681b5c");
        std::fs::create_dir_all(&compiled_by_another).unwrap();
        assert!(run.settle(&compiled_by_another, Err(Fail::Refuse(OTHER_COMPILER.into())), true));
        assert_eq!(run.state.refused, REFUSED_COMPILER, "one run of the game rewrites the compiler row");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_compile_saves_over_its_own_fields_only_and_a_fold_over_its_own() {
        let dir = temp("fields");
        let folded = FoldState {
            folder: "abc".into(),
            kept: true,
            since_ms: Some(7),
            dbs: vec![DbLength::default()],
            ..FoldState::default()
        };
        update_state(&dir, |state| state.d3dscache = folded.clone()).unwrap();
        let compiling = GameState {
            api: "dx12".into(),
            d3dscache: FoldState { traced: true, ..FoldState::default() },
            ..GameState::default()
        };
        update_state(&dir, |fresh| take_compile_fields(fresh, &compiling, false)).unwrap();
        let saved = load_state(&dir);
        assert_eq!(saved.api, "dx12");
        assert_eq!(
            saved.d3dscache,
            FoldState { traced: true, ..folded.clone() },
            "the fold's fields stay as it saved them"
        );

        let mut fresh = GameState {
            complete_ms: Some(5),
            reach: Some(crate::backend::shaders::status::Reach { compile_ms: 5, reached: false }),
            d3dscache: FoldState { since_ms: Some(9), kept: true, ..FoldState::default() },
            ..GameState::default()
        };
        let run = FoldState { folder: "def".into(), damaged: true, read_ms: Some(3), ..FoldState::default() };
        keep_folded(&mut fresh, run.clone(), Some(7), false);
        assert_eq!(fresh.d3dscache.since_ms, Some(9), "a newer compile's start stays");
        assert!(fresh.d3dscache.kept && fresh.d3dscache.damaged && fresh.d3dscache.folder == "def");
        assert_eq!(
            (fresh.d3dscache.read_ms, fresh.reach.is_some()),
            (None, true),
            "nothing moved: the recorded dbs stay"
        );
        fresh.d3dscache.since_ms = Some(7);
        keep_folded(&mut fresh, run, Some(7), true);
        assert_eq!((fresh.d3dscache.since_ms, fresh.d3dscache.read_ms), (None, Some(3)));
        assert_eq!(fresh.reach, None, "a fold that moved pipelines in clears the verdict that they never reached it");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_old_compile_is_kept_only_once_everything_went_in_and_never_redone_while_its_output_waits() {
        let dir = temp("rescue");
        let base = GameState { complete_ms: Some(5), ..GameState::default() };
        let mut some = base.clone();
        rescued(&mut some, &dir, "zzz", 2, false);
        assert!(!some.d3dscache.kept && some.complete_ms == Some(5), "the rest is looked for again");
        let mut all = base.clone();
        rescued(&mut all, &dir, "zzz", 2, true);
        assert!(all.d3dscache.kept);
        std::fs::create_dir_all(waiting_dir(&dir).join("2fce204f074eac3e")).unwrap();
        let mut parked = base.clone();
        rescued(&mut parked, &dir, "zzz", 0, true);
        assert!(!parked.d3dscache.kept && parked.complete_ms == Some(5), "it waits to go in");
        std::fs::remove_dir_all(waiting_dir(&dir)).unwrap();
        let mut lost = base;
        rescued(&mut lost, &dir, "zzz", 0, true);
        assert_eq!(lost.complete_ms, None, "nothing of it is anywhere: it compiles again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------ Shader Fold Tests ------------

    pub(crate) const SCHEMA: &str = "CREATE TABLE keys(keyid INTEGER PRIMARY KEY, key BLOB, last_accessed REAL); \
        CREATE UNIQUE INDEX key_index ON keys(key); CREATE INDEX lru ON keys(last_accessed DESC); \
        CREATE TABLE vals(keyid INTEGER REFERENCES keys(keyid) ON DELETE CASCADE, type INTEGER, value BLOB); \
        CREATE UNIQUE INDEX value_index ON vals(keyid, type); \
        CREATE TABLE app_id(id INTEGER PRIMARY KEY, exe_path TEXT, app_name TEXT, engine_name TEXT, app_version INTEGER, \
        engine_version INTEGER, app_profile_version INTEGER); \
        CREATE TABLE compiler_id(id INTEGER PRIMARY KEY, abi INTEGER, version INTEGER, family TEXT);";
    pub(crate) const ADAPTER: &str = "6F75932F-7DFC-4FB0-B4B8-12DE1AC415DA_VEN_10DE&DEV_2B85&SUBSYS_1431&REV_A1.dxcache";

    pub(crate) fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-d3ds-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub(crate) fn make_db(path: &Path, exe: &str, family: &str, keys: &[(&[u8], &[u8])]) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(&format!("PRAGMA journal_mode = WAL; {SCHEMA}")).unwrap();
        conn.execute("INSERT INTO app_id VALUES (0, ?1, NULL, NULL, 0, 0, 7)", [exe]).unwrap();
        conn.execute("INSERT INTO compiler_id VALUES (0, 5, 5, ?1)", [family]).unwrap();
        for (key, value) in keys {
            conn.execute("INSERT INTO keys(key, last_accessed) VALUES (?1, 1.0)", [key]).unwrap();
            conn.execute("INSERT INTO vals VALUES (last_insert_rowid(), 1, ?1)", [value]).unwrap();
        }
    }

    pub(crate) fn values(path: &Path) -> Vec<(Vec<u8>, Vec<u8>)> {
        let conn = Connection::open(path).unwrap();
        let mut stmt = conn.prepare("SELECT k.key, v.value FROM keys k JOIN vals v ON v.keyid = k.keyid ORDER BY k.key").unwrap();
        stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect()
    }

    pub(crate) fn never() -> Arc<Stop> {
        Stop::new(|| false)
    }

    #[test]
    fn the_registry_decides_one_identity_refuses_several_and_otherwise_stamps_none() {
        let one = AppIdentity { name: Some("Game".into()), engine: Some("Unity".into()), version: 3, engine_version: 2022 };
        let other = AppIdentity { version: 4, ..one.clone() };
        let read = |unreadable, found: Vec<AppIdentity>| RegistryRead { unreadable, found };
        assert_eq!(decide_identity(&read(false, vec![])), Ok(None));
        assert_eq!(decide_identity(&read(false, vec![one.clone()])), Ok(Some(one.clone())));
        assert!(decide_identity(&read(false, vec![one.clone(), other.clone()])).is_err());
        assert_eq!(decide_identity(&read(true, vec![one.clone()])), Ok(None), "an unreadable key writes no identity");
        assert!(decide_identity(&read(true, vec![one, other])).is_err());
    }

    #[test]
    fn a_stop_is_checked_at_most_every_250_ms_and_stays_once_seen() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let stop = Stop::new(move || counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 1);
        assert!(!stop.now());
        assert!(!stop.now(), "within 250 ms the last answer stands");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        std::thread::sleep(STOP_EVERY + Duration::from_millis(20));
        assert!(stop.now());
        assert!(stop.now());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_eq!(stop.fail(), Err(Fail::Wait("the game started".into())));
    }

    #[test]
    fn a_merge_adds_only_missing_keys_and_values_and_never_changes_the_games() {
        let dir = temp("merge");
        let (staged, target) = (dir.join("staged.dxcache"), dir.join("target.dxcache"));
        make_db(&staged, r"C:\data\stage\Game.exe", "NV_GB202", &[(b"k1", b"new"), (b"k2", b"two")]);
        make_db(&target, r"C:\Games\Game.exe", "NV_GB202", &[(b"k1", b"old")]);
        let owns = |path: &str| path == r"C:\Games\Game.exe";
        merge_db(&staged, &target, &owns, None, &never()).unwrap();
        assert_eq!(values(&target), vec![(b"k1".to_vec(), b"old".to_vec()), (b"k2".to_vec(), b"two".to_vec())]);
        merge_db(&staged, &target, &owns, None, &never()).unwrap();
        assert_eq!(values(&target).len(), 2, "merging again adds nothing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_merge_refuses_another_compiler_another_exe_and_a_running_game() {
        let dir = temp("refuse");
        let (staged, target, other) = (dir.join("s.dxcache"), dir.join("t.dxcache"), dir.join("o.dxcache"));
        make_db(&staged, r"C:\data\stage\Game.exe", "NV_GB202", &[(b"k2", b"two")]);
        make_db(&target, r"C:\Games\Game.exe", "NV_AD102", &[(b"k1", b"one")]);
        make_db(&other, r"C:\Games\Other.exe", "NV_GB202", &[(b"k1", b"one")]);
        let owns = |path: &str| path == r"C:\Games\Game.exe";
        assert!(matches!(merge_db(&staged, &target, &owns, None, &never()), Err(Fail::Refuse(_))));
        assert!(matches!(merge_db(&staged, &other, &owns, None, &never()), Err(Fail::Refuse(_))));
        assert_eq!(values(&other).len(), 1, "a refused merge changes nothing");
        let running = Stop::new(|| true);
        let fresh = dir.join("f.dxcache");
        make_db(&fresh, r"C:\Games\Game.exe", "NV_GB202", &[]);
        assert!(matches!(merge_db(&staged, &fresh, &owns, None, &running), Err(Fail::Wait(_))));
        assert!(values(&fresh).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_merge_stamps_a_registered_identity_and_refuses_a_different_one() {
        let dir = temp("identity");
        let (staged, target) = (dir.join("s.dxcache"), dir.join(ADAPTER));
        make_db(&staged, r"C:\data\stage\Game.exe", "NV_GB202", &[(b"k2", b"two")]);
        make_db(&target, r"C:\Games\Game.exe", "NV_GB202", &[]);
        let owns = |path: &str| path == r"C:\Games\Game.exe";
        let one = AppIdentity { name: Some("Game".into()), engine: Some("Unity".into()), version: 3, engine_version: 2022 };
        merge_db(&staged, &target, &owns, Some(&one), &never()).unwrap();
        let conn = Connection::open(&target).unwrap();
        let stamped: (String, i64) = conn.query_row("SELECT app_name, app_version FROM app_id", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(stamped, ("Game".to_string(), 3));
        drop(conn);
        let other = AppIdentity { version: 9, ..one };
        assert!(matches!(merge_db(&staged, &target, &owns, Some(&other), &never()), Err(Fail::Refuse(_))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_db_is_moved_in_whole_named_for_the_game_with_no_identity() {
        let dir = temp("copy");
        let (from, into) = (dir.join("staged"), dir.join("game"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&into).unwrap();
        let staged = from.join(ADAPTER);
        make_db(&staged, r"C:\data\stage\Game.exe", "NV_GB202", &[(b"k1", b"one")]);
        copy_db(&staged, &into.join(ADAPTER), r"C:\Games\Game.exe", None, &never()).unwrap();
        assert!(!staged.exists());
        let moved = into.join(ADAPTER);
        assert_eq!(values(&moved).len(), 1);
        assert_eq!(sql_paths(&moved), Some(BTreeSet::from([r"C:\Games\Game.exe".to_string()])));
        assert!(!sidecar(&moved, "-wal").exists(), "it goes in checkpointed");
        let again = from.join(ADAPTER);
        make_db(&again, r"C:\data\stage\Game.exe", "NV_GB202", &[]);
        assert!(matches!(copy_db(&again, &moved, r"C:\Games\Game.exe", None, &never()), Err(Fail::Wait(_))), "never replaced");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_db_is_caught_and_a_held_one_waits() {
        let dir = temp("damaged");
        let broken = dir.join(ADAPTER);
        std::fs::write(&broken, vec![0x5a; 8192]).unwrap();
        assert!(matches!(intact(&broken, &never()), Err(Fail::Damaged(_))), "not a database");
        let missing = intact(&dir.join("missing.dxcache"), &never());
        assert!(matches!(missing, Err(Fail::Wait(_))), "one that can't be opened waits");
        let good = dir.join("F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768.dxcache");
        make_db(&good, r"C:\data\stage\Game.exe", "NV_GB202", &[]);
        assert!(intact(&good, &never()).is_ok());
        let holder = File::open(&good).unwrap();
        assert!(held(&good));
        drop(holder);
        assert!(!held(&good));
        assert!(!held(&dir.join("missing.dxcache")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn record(path: &str, tail: &[u8]) -> Vec<u8> {
        let mut types = vec![0u8];
        let mut serial = 13 + 2 * path.len() as u64;
        let mut text = Vec::new();
        loop {
            text.insert(0, (serial & 0x7f) as u8 | if text.is_empty() { 0 } else { 0x80 });
            serial >>= 7;
            if serial == 0 {
                break;
            }
        }
        types.extend(text);
        types.extend([0, 0, 1, 1, 6]);
        let mut out = vec![(types.len() + 1) as u8];
        out.extend(types);
        out.extend(path.as_bytes());
        out.extend(tail);
        out
    }

    #[test]
    fn wal_rows_give_their_exe_path_by_its_record_length() {
        let short = r"C:\Games\Game.exe";
        let tricky = r"D:\My.exe Tools\Long Folder Name For A Varint Of Two Bytes\Game\Bin\Client-Win64-Shipping.exe";
        let mut bytes = b"noise C:\\not a row.exe".to_vec();
        bytes.extend(record(short, b"\x00\x00\x07garbage"));
        bytes.extend([0xff; 7]);
        bytes.extend(record(tricky, b"tail.exe"));
        let mut found = BTreeSet::new();
        row_paths(&bytes, &mut found);
        assert_eq!(found, BTreeSet::from([short.to_string(), tricky.to_string()]));
        let mut cut = BTreeSet::new();
        row_paths(&record(tricky, b"")[..40], &mut cut);
        assert!(cut.is_empty(), "a row cut short is left for the next window");
    }

    #[test]
    fn a_folder_set_aside_takes_a_free_name_and_a_cut_short_copy_is_cleared() {
        let dir = temp("park");
        let (folder, waiting) = (dir.join("2fce204f074eac3e"), dir.join("d3dscache"));
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join(ADAPTER), b"db").unwrap();
        std::fs::create_dir_all(waiting.join("2fce204f074eac3e")).unwrap();
        let at = park_folder(&folder, &waiting).unwrap();
        assert_eq!(at, waiting.join("2fce204f074eac3e-2"));
        assert!(at.join(ADAPTER).exists() && !folder.exists());
        let leftover = waiting.join(format!("abc{COPYING}"));
        std::fs::create_dir_all(&leftover).unwrap();
        std::fs::write(leftover.join(ADAPTER), b"half").unwrap();
        clear_copying(&waiting);
        assert!(!leftover.exists() && at.exists(), "only a copy cut short goes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ------------ Shader D3DSCache On Disk Tests ------------

    const PLAIN: &str = "F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768.dxcache";

    fn db(name: &str, len: u64) -> DbLength {
        DbLength { name: name.into(), len }
    }

    fn seen(name: &str, len: u64, created_ms: Option<i64>) -> DbSeen {
        DbSeen { name: name.into(), len, created_ms, modified_ms: created_ms }
    }

    fn compiled() -> GameState {
        let fold = FoldState { folder: "1bf11e2878681b5c".into(), kept: true, windows_keeps: Some(true), ..FoldState::default() };
        GameState {
            driver: "10de:2b85:1431196e:0020000000100835".into(),
            driver_label: "621.01".into(),
            api: "dx12".into(),
            d3dscache: fold,
            ..GameState::default()
        }
    }

    #[test]
    fn windows_cleanup_clears_compiled_shaders_only_with_autorun_on_and_storage_sense_on() {
        assert_eq!(cleanup_of(None, Some(1), Some(1)), Cleanup::default(), "no handler, nothing to say");
        let on = cleanup_of(Some(Some(1)), None, Some(1));
        assert_eq!(on, Cleanup { present: true, kept: false, clears: true });
        assert!(!cleanup_of(Some(Some(1)), Some(0), Some(1)).clears, "the policy wins over the user's switch");
        assert!(!cleanup_of(Some(Some(1)), None, None).clears, "Storage Sense off");
        assert_eq!(cleanup_of(Some(Some(0)), None, Some(1)), Cleanup { present: true, kept: true, clears: false });
        assert_eq!(cleanup_of(Some(None), None, Some(1)), Cleanup { present: true, kept: false, clears: false });
    }

    #[test]
    fn d3dscache_decides_a_kept_direct3d_12_compile_on_621_and_dxcache_counts_only_for_ray_tracing() {
        let state = compiled();
        assert!(decides(&state));
        assert!(!decides(&GameState { api: "dx11".into(), ..state.clone() }), "DirectX 11 shaders stay in DXCache");
        let unkept = GameState { d3dscache: FoldState { kept: false, ..state.d3dscache.clone() }, ..state.clone() };
        assert!(!decides(&unkept), "the dbs of an older compile weren't kept");
        assert!(!decides(&GameState { driver_label: "617.42".into(), ..state.clone() }), "compiled before 621");
        let older_windows = FoldState { windows_keeps: Some(false), ..state.d3dscache.clone() };
        assert!(!decides(&GameState { d3dscache: older_windows, ..state.clone() }), "Windows kept nothing in D3DSCache");
        assert!(!dx_counts(&state));
        assert!(dx_counts(&GameState { d3dscache: FoldState { traced: true, ..FoldState::default() }, ..state }));
    }

    #[test]
    fn no_dbs_and_nothing_waiting_is_gone_and_a_quarter_less_or_a_db_made_again_is_part_gone() {
        let recorded = [db(ADAPTER, 1_000), db(PLAIN, 200)];
        assert_eq!(trimmed(&recorded, &[], Some(10), Some(false)), Some(CacheLoss::Gone), "Disk Cleanup emptied it");
        assert_eq!(trimmed(&recorded, &[], Some(10), Some(true)), None, "the compile still waits to go in");
        assert_eq!(trimmed(&recorded, &[], Some(10), None), None, "a waiting folder that can't be read");
        let all = [seen(ADAPTER, 1_000, Some(5)), seen(PLAIN, 200, Some(5))];
        assert_eq!(trimmed(&recorded, &all, Some(10), Some(false)), None);
        let grown = [seen(ADAPTER, 900, Some(5)), seen(PLAIN, 5_000, Some(5))];
        assert_eq!(trimmed(&recorded, &grown, Some(10), Some(false)), None, "one db's growth counts only up to its record");
        let lost = [seen(ADAPTER, 600, Some(5)), seen(PLAIN, 5_000, Some(5))];
        assert_eq!(trimmed(&recorded, &lost, Some(10), Some(false)), Some(CacheLoss::PartGone), "800 of 1,200");
        let again = [seen(ADAPTER, 1_000, Some(11)), seen(PLAIN, 200, Some(5))];
        assert_eq!(trimmed(&recorded, &again, Some(10), Some(false)), Some(CacheLoss::PartGone), "made after the fold");
        assert_eq!(trimmed(&recorded, &again, None, Some(false)), None, "no fold time recorded");
        let copied = [DbSeen { modified_ms: Some(4), ..seen(ADAPTER, 1_000, Some(11)) }, seen(PLAIN, 200, Some(5))];
        assert_eq!(trimmed(&recorded, &copied, Some(10), Some(false)), None, "restored or copied across drives");
        let written = [DbSeen { modified_ms: Some(30), ..seen(ADAPTER, 1_000, Some(11)) }, seen(PLAIN, 200, Some(5))];
        assert_eq!(trimmed(&recorded, &written, Some(10), Some(false)), Some(CacheLoss::PartGone), "made again, then written");
        let unknown = [DbSeen { modified_ms: None, ..seen(ADAPTER, 1_000, Some(11)) }, seen(PLAIN, 200, Some(5))];
        assert_eq!(trimmed(&recorded, &unknown, Some(10), Some(false)), Some(CacheLoss::PartGone), "no write time read");
        let other = [seen("A".repeat(36).as_str(), 9_999, Some(5))];
        assert_eq!(trimmed(&recorded, &other, Some(10), Some(false)), Some(CacheLoss::PartGone), "another db isn't the game's");
        assert_eq!(trimmed(&[], &other, Some(10), Some(false)), None, "nothing recorded");
        let cased = [seen(&ADAPTER.to_lowercase(), 1_000, Some(5)), seen(PLAIN, 200, Some(5))];
        assert_eq!(trimmed(&recorded, &cased, Some(10), Some(false)), None, "names in any case");
    }

    #[test]
    fn presence_lists_only_the_recorded_folders_and_waits_for_a_compile_or_fold() {
        let base = temp("presence");
        let (root, dir) = (base.join("D3DSCache"), base.join("data"));
        let home = root.join("1bf11e2878681b5c");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(home.join(ADAPTER), vec![0u8; 1_000]).unwrap();
        std::fs::write(home.join(format!("{ADAPTER}-wal")), vec![0u8; 9_000]).unwrap();
        let mut state = compiled();
        state.d3dscache.dbs = vec![db(ADAPTER, 1_000)];
        state.d3dscache.read_ms = Some(millis(SystemTime::now()) + 60_000);
        assert_eq!(presence(&root, &dir, &state, || true), None);
        let listed = seen_dbs(&root, &["1bf11e2878681b5c".into()]).unwrap();
        assert_eq!(listed.len(), 1, "only the dbs, never the WAL");
        std::fs::remove_file(home.join(ADAPTER)).unwrap();
        assert_eq!(presence(&root, &dir, &state, || true), Some(CacheLoss::Gone));
        assert_eq!(presence(&root, &dir, &state, || false), None, "a fold or compile of the game runs");
        let compiling = GameState { d3dscache: FoldState { since_ms: Some(1), ..state.d3dscache.clone() }, ..state.clone() };
        assert_eq!(presence(&root, &dir, &compiling, || true), None, "staged output not in yet");
        std::fs::create_dir_all(waiting_dir(&dir).join("2fce204f074eac3e")).unwrap();
        assert_eq!(presence(&root, &dir, &state, || true), None, "it waits to go in");
        let unrecorded = GameState { d3dscache: FoldState { folder: String::new(), ..state.d3dscache.clone() }, ..state };
        assert_eq!(presence(&root, &dir, &unrecorded, || true), None, "no folder on record");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn dxcache_joins_the_verdict_only_when_it_counts() {
        use CacheLoss::{Gone, OverLimit, PartGone};
        assert_eq!(combined(None, Some(Gone), false), None, "unused .nvph files going never redoes D3D12 pipelines");
        assert_eq!(combined(Some(Gone), None, false), Some(Gone));
        assert_eq!(combined(Some(Gone), Some(Gone), true), Some(Gone));
        assert_eq!(combined(None, None, true), None);
        assert_eq!(combined(Some(Gone), None, true), Some(PartGone));
        assert_eq!(combined(None, Some(Gone), true), Some(PartGone), "the ray tracing state objects went");
        assert_eq!(combined(Some(PartGone), Some(Gone), true), Some(PartGone));
        assert_eq!(combined(None, Some(OverLimit), true), Some(OverLimit), "the limit is DXCache's alone");
        assert_eq!(combined(Some(Gone), Some(OverLimit), true), Some(PartGone));
        assert_eq!(combined(None, Some(OverLimit), false), None);
    }

    #[test]
    fn disk_space_sums_the_named_folders_skips_links_and_ignores_under_a_mebibyte() {
        let base = temp("bytes");
        let (a, b) = (base.join("aaa"), base.join("bbb"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(b.join("sub")).unwrap();
        std::fs::write(a.join(ADAPTER), vec![0u8; 700_000]).unwrap();
        std::fs::write(b.join(PLAIN), vec![0u8; 600_000]).unwrap();
        std::fs::write(b.join("sub").join("x"), vec![0u8; 5_000_000]).unwrap();
        assert_eq!(folders_bytes(&base, &["aaa".into()]), None, "dbs without pipelines");
        assert_eq!(folders_bytes(&base, &["aaa".into(), "bbb".into(), "ccc".into()]), Some(1_300_000));
        let link = base.join("ddd");
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&b).output();
        if made.is_ok_and(|out| out.status.success()) {
            assert_eq!(folders_bytes(&base, &["aaa".into(), "ddd".into()]), None, "a link is skipped");
        }
        let state = GameState { d3dscache: FoldState { folder: "aaa".into(), made: "../x".into(), ..FoldState::default() }, ..compiled() };
        let names = game_names(&state, Some(Path::new(r"C:\Games\Game.exe")));
        assert_eq!(names, vec![folder_name(r"C:\Games\Game.exe"), "aaa".to_string()], "a name that isn't a folder name is dropped");
        let _ = std::fs::remove_dir_all(&base);
    }

    fn gone(path: &Path) -> bool {
        for _ in 0..50 {
            if !path.exists() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        !path.exists()
    }

    #[test]
    fn clear_takes_the_games_own_folder_only_on_nvidia_621_with_windows_keeping_it_or_after_a_compile_made_there() {
        let card = |vendor, driver_version: &str| Gpu {
            vendor,
            name: String::new(),
            luid: 0,
            ids: (0, 0, 0),
            memory: 0,
            driver_id: String::new(),
            driver_version: driver_version.into(),
        };
        let none = GameState::default();
        assert!(!clears_own(Some(&card(Vendor::Amd, "32.0.21025.1024")), true, &none), "AMD");
        assert!(!clears_own(Some(&card(Vendor::Nvidia, "617.42")), true, &none), "NVIDIA before 621");
        assert!(!clears_own(Some(&card(Vendor::Nvidia, "621.01")), false, &none), "Windows build 22631 keeps nothing");
        assert!(!clears_own(None, true, &none), "no card found");
        assert!(clears_own(Some(&card(Vendor::Nvidia, "32.0.16.2101")), true, &none), "NVIDIA 621 on build 26100");
        assert!(clears_own(Some(&card(Vendor::Amd, "32.0.21025.1024")), false, &compiled()), "a compile made on 621");
    }

    #[test]
    fn clear_removes_staged_game_and_waiting_folders_and_never_another_exes() {
        let base = temp("clear");
        let (root, dir, games) = (base.join("D3DSCache"), base.join("data").join("zzz"), base.join("games"));
        let exe = games.join("Game.exe");
        let staged = dir.join("stage").join("Root").join("Game.exe");
        let other = games.join("Other.exe");
        for d in [&root, &games, staged.parent().unwrap()] {
            std::fs::create_dir_all(d).unwrap();
        }
        for file in [&exe, &staged, &other] {
            std::fs::write(file, b"exe").unwrap();
        }
        let folder = |path: &Path| {
            let text = path.to_string_lossy().into_owned();
            let at = root.join(folder_name(&text));
            std::fs::create_dir_all(&at).unwrap();
            make_db(&at.join(ADAPTER), &text, "NV_GB202", &[(b"k", b"v")]);
            at
        };
        let (game_dir, staged_dir, other_dir) = (folder(&exe), folder(&staged), folder(&other));
        let broken = root.join("abc");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join(PLAIN), b"not a database").unwrap();
        let parked = waiting_dir(&dir).join("2fce204f074eac3e");
        std::fs::create_dir_all(&parked).unwrap();
        std::fs::write(parked.join(ADAPTER), b"x").unwrap();
        let state = GameState::default();
        let only_ours = clear_folders(&root, &dir, &state, &[exe.clone()], "Game.exe", false);
        assert_eq!(only_ours.folders, 1);
        assert!(gone(&staged_dir) && game_dir.exists(), "below 621 the game's own folder stays");
        assert!(gone(&waiting_dir(&dir)), "the waiting folder goes");
        let all = clear_folders(&root, &dir, &state, &[exe.clone()], "Game.exe", true);
        assert_eq!(all.folders, 1);
        assert!(gone(&game_dir), "the game's folder goes on 621");
        assert!(other_dir.join(ADAPTER).exists(), "another exe's folder stays");
        assert!(broken.join(PLAIN).exists(), "an unreadable folder stays");
        let _ = std::fs::remove_dir_all(&base);
    }
}
