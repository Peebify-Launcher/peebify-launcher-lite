// ------------ Shader D3DSCache ------------
// NVIDIA 621 and later keep DirectX 12 pipelines in Windows' D3DSCache, one folder per exe path: the game's folder and
// the staged compiler's are found from their dbs, and the compiler's output is folded into the game's while it is closed.

use std::collections::{BTreeSet, HashMap};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, FILE_ATTRIBUTE_REPARSE_POINT};

use crate::backend::system::host;
use crate::backend::{library::game_profiles, now_ms};
use super::cache::file_id;
use super::compile::take_compile_fields;
use super::fold::{decide_identity, raw_paths, registry_read, Stop, STOP_EVERY};
use super::gpu::{self, Gpu, Vendor};
use super::outcome::Outcome;
use super::queue::{Kind, Trigger};
use super::speed::no_flush;
use super::status::{game_dir, load_state, update_state, GameState, WARMED_FILE};
use super::verdict::{complete, forget_counts};
use super::warm::Target;
use super::{Phase, ShaderService};
use folding::{hand_rate, keep_folded, FoldRun, Report};

mod folding;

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
const FREE_SLACK: u64 = 512 << 20;
const FULL_CHECK_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const KEEPS_BUILD: u32 = 26_100;
const REFUSED_COMPILER: &str = "compiler";
const REFUSED_RAN: &str = "ran";
const MIB: f64 = (1u64 << 20) as f64;
const DRIVE_FIXED: u32 = 3;

static TURN: Mutex<()> = Mutex::new(());
static FOLDING: Mutex<Option<String>> = Mutex::new(None);
static WATCHERS: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
static QUIT: AtomicBool = AtomicBool::new(false);
static HALTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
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
    let running = || service.app.backend().game.is_game_active_id(game_id) || service.exe_running(game_id);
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

// Reads the exe paths in a db's app_id table, or nothing when it is no readable cache db.
pub(super) fn sql_paths(db: &Path) -> Option<BTreeSet<String>> {
    let conn = open_immutable(db).ok()?;
    if !cache_tables(&tables(&conn, "main").ok()?) {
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

    // Tells whether the game runs or is starting, ignoring the launcher's own flag before a launch.
    pub(super) fn game_running(&self, game_id: &str, when: When) -> bool {
        let active = when != When::Launch && self.app.backend().game.is_game_active_id(game_id);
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
        let mut run = FoldRun { root, dir: dir_buf, game_id, game, identity, stop, state, home, moved, cheap, report, bytes };
        let all = run.fold(exe_name, rescue);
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
    FOLDING.lock().as_deref() == Some(game_id)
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
    QUIT.load(Ordering::Acquire) || HALTED.lock().contains(game_id)
}

pub(super) struct Halt(String);

impl Halt {
    // Halts folds of the game until the returned guard is dropped.
    pub(super) fn new(game_id: &str) -> Halt {
        HALTED.lock().insert(game_id.to_string());
        Halt(game_id.to_string())
    }
}

impl Drop for Halt {
    // Lets folds of the game run again.
    fn drop(&mut self) {
        HALTED.lock().remove(&self.0);
    }
}

struct Folding;

impl Folding {
    // Marks the game as folding until the guard is dropped.
    fn new(game_id: &str) -> Folding {
        *FOLDING.lock() = Some(game_id.to_string());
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

#[cfg(test)]
mod tests;
