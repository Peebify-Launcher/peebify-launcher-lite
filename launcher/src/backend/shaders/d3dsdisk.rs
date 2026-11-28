// ------------ Shader D3DSCache On Disk ------------
// What a game holds in Windows' D3DSCache on NVIDIA 621 and later: whether its compiled pipelines are still there, how
// much its folders take, and clearing them with the staged and waiting ones. Dbs are only listed here, never opened.

use std::io::ErrorKind;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

use crate::backend::library::game_profiles;
use crate::backend::system::host::{self, App};
use super::ShaderService;
use super::cache::{CacheLoss, TRIMMED_SHARE};
use super::d3dscache::{
    compiled_on_d3dscache, driver_moved, folder_name, folders_in, folding, is_link, on_d3dscache, read_folder, root,
    staged_folders, turn, waiting_dir, windows_keeps, DbLength, Folder, Game, Halt,
};
use super::gpu::Gpu;
use super::stage::client_exe;
use super::status::{game_path, load_state, GameState};

const DB_SUFFIX: &str = ".dxcache";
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

// Returns a time as milliseconds since the Unix epoch, zero before it.
fn millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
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

#[cfg(test)]
mod tests {
    use crate::backend::shaders::d3dscache::FoldState;
    use crate::backend::shaders::fold::tests::{make_db, temp, ADAPTER};
    use crate::backend::shaders::gpu::Vendor;
    use super::*;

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
