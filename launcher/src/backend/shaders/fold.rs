// ------------ Shader Fold ------------
// How a staged D3DSCache db goes into the game's: the app identity Windows registers for the game, the safety rules
// (stop when the game starts, never a held file, never replace one), raw exe paths and the copy or insert-only merge.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use rusqlite::{params, Connection, ErrorCode, OpenFlags};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

use crate::backend::system::process_utils;
use super::cache::file_id;
use super::d3dscache::{
    cache_tables, db_name, is_link, listing, open_immutable, plain, sidecar, tables, AppIdentity, COPYING,
};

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
    let (from, to) = (process_utils::wide_path(from), process_utils::wide_path(to));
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

// Checks a db with SQLite, failing as damaged when corrupt and as a wait when it can't be opened.
pub(super) fn intact(db: &Path) -> Result<(), Fail> {
    let damaged = |why: String| Fail::Damaged(format!("{} {why}", db.display()));
    match open_rw(db).and_then(|conn| quick_check(&conn, "main")) {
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
    check: bool,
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
        if check && missing && !quick_check(&conn, "main")? {
            return Err(Fail::Refuse("the game's db fails SQLite's check".into()));
        }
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

#[cfg(test)]
pub(super) mod tests {
    use crate::backend::shaders::d3dscache::sql_paths;
    use super::*;

    const SCHEMA: &str = "CREATE TABLE keys(keyid INTEGER PRIMARY KEY, key BLOB, last_accessed REAL); \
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
        merge_db(&staged, &target, &owns, None, &never(), true).unwrap();
        assert_eq!(values(&target), vec![(b"k1".to_vec(), b"old".to_vec()), (b"k2".to_vec(), b"two".to_vec())]);
        merge_db(&staged, &target, &owns, None, &never(), true).unwrap();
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
        assert!(matches!(merge_db(&staged, &target, &owns, None, &never(), true), Err(Fail::Refuse(_))));
        assert!(matches!(merge_db(&staged, &other, &owns, None, &never(), true), Err(Fail::Refuse(_))));
        assert_eq!(values(&other).len(), 1, "a refused merge changes nothing");
        let running = Stop::new(|| true);
        let fresh = dir.join("f.dxcache");
        make_db(&fresh, r"C:\Games\Game.exe", "NV_GB202", &[]);
        assert!(matches!(merge_db(&staged, &fresh, &owns, None, &running, true), Err(Fail::Wait(_))));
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
        merge_db(&staged, &target, &owns, Some(&one), &never(), true).unwrap();
        let conn = Connection::open(&target).unwrap();
        let stamped: (String, i64) = conn.query_row("SELECT app_name, app_version FROM app_id", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(stamped, ("Game".to_string(), 3));
        drop(conn);
        let other = AppIdentity { version: 9, ..one };
        assert!(matches!(merge_db(&staged, &target, &owns, Some(&other), &never(), true), Err(Fail::Refuse(_))));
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
        assert!(matches!(intact(&broken), Err(Fail::Damaged(_))), "not a database");
        assert!(matches!(intact(&dir.join("missing.dxcache")), Err(Fail::Wait(_))), "one that can't be opened waits");
        let good = dir.join("F4EB2D6C-ED2B-4BDD-AD9D-F913287E6768.dxcache");
        make_db(&good, r"C:\data\stage\Game.exe", "NV_GB202", &[]);
        assert!(intact(&good).is_ok());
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
}
