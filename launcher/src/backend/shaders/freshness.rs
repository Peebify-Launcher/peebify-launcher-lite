// ------------ Shader Freshness ------------
// Whether what Peebify saved for a game still matches the game and what its plan was made from: its fingerprint, plans
// made again without compiling, the background scan of a changed game, and Play skipping a compile it doesn't need.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::backend::library::game_profiles::{self, Engine, ShaderProfile};
use crate::backend::system::host;
use super::api::profile_api;
use super::cache;
use super::cloud::game_version;
use super::compile::at_background_priority;
use super::d3dscache::{self, When};
use super::gpu::{Caps, Gpu, Vendor};
use super::library::{key_of, mtime_ms, Library, INDEX_FILE, LIBRARY_FILE, RECORDING_FILE, SHARED_FILE};
use super::outcome::Outcome;
use super::plan::{self, file_stamp, stamp_now, PlanTarget, Replan};
use super::queue::{Kind, Source, Trigger};
use super::recorder::RECORD_SETTLE;
use super::status::{
    game_dir, game_enabled, has_file_reader, load_state, load_warmed, needs_scan, precompile_on, same_target,
    scan_found, shared_on, target_now, update_state, GameState, Support, PLAN_FILE, WARMED_FILE,
};
use super::unity::{self, READER_VERSION};
use super::verdict::{complete, key_counts};
use super::warm;
use super::{service, ShaderService};

const MANAGER_FILES: [&str; 4] = ["globalgamemanagers", "globalgamemanagers.assets", "data.unity3d", "mainData"];
const PRINT_HASH_BYTES: usize = 8;

// ------------ The Game's Fingerprint ------------
// The reader's version, installed version, exe and Unity manager sizes and times, and a hash over the shader files and
// their folders' times; with both versions known the version alone decides, and a reader change alone is an older read.

// Returns the size and time stamp of each shader file in the data folder, empty without one.
fn stat_files(data_dir: Option<&Path>, files: &[String]) -> Vec<(String, String)> {
    let Some(data_dir) = data_dir else {
        return Vec::new();
    };
    files.iter().map(|name| (name.clone(), file_stamp(&data_dir.join(name)))).collect()
}

// Builds the game's fingerprint from the reader and game versions, exe, manager files and shader files.
fn fingerprint_of(
    exe: &Path,
    data_dir: Option<&Path>,
    files: &[(String, String)],
    version: Option<&str>,
) -> String {
    let (managers, held) = match data_dir {
        Some(dir) => (managers_of(dir), files_hash(dir, files)),
        None => (String::new(), String::new()),
    };
    format!("r{READER_VERSION}|{}|{}|{managers}|{held}", version.unwrap_or_default(), file_stamp(exe))
}

// Lists the Unity manager files present with their stamps, as one text.
fn managers_of(data_dir: &Path) -> String {
    let present = MANAGER_FILES.iter().map(|name| (name, file_stamp(&data_dir.join(name))));
    let present: Vec<String> =
        present.filter(|(_, stamp)| !stamp.is_empty()).map(|(name, stamp)| format!("{name}={stamp}")).collect();
    present.join(",")
}

// Hashes the shader files' stamps and their folders' times into a short hex text.
fn files_hash(data_dir: &Path, files: &[(String, String)]) -> String {
    let mut folders = BTreeSet::from([""]);
    let mut text = String::new();
    for (name, stamp) in files {
        folders.insert(name.rsplit_once('/').map_or("", |(folder, _)| folder));
        text.push_str(&format!("{name}:{stamp}\n"));
    }
    for folder in folders {
        let path = if folder.is_empty() { data_dir.to_path_buf() } else { data_dir.join(folder) };
        let written = std::fs::metadata(&path).map(|m| mtime_ms(&m)).unwrap_or_default();
        text.push_str(&format!("{folder}/:{written}\n"));
    }
    hex::encode(&key_of(text.as_bytes())[..PRINT_HASH_BYTES])
}

// Returns the game version a fingerprint holds, or nothing when it has none.
fn print_version(print: &str) -> Option<&str> {
    let mut parts = print.split('|');
    parts.next().filter(|head| head.starts_with('r'))?;
    parts.next().filter(|version| !version.is_empty())
}

// Tells whether the game changed since its saved fingerprint, by version alone when both have one.
pub(super) fn game_changed(saved: &str, current: Option<&str>) -> bool {
    let Some(current) = current.filter(|_| !saved.is_empty()) else {
        return false;
    };
    match (print_version(saved), print_version(current)) {
        (Some(was), Some(now)) => was != now,
        _ => saved != current,
    }
}

// Tells whether two fingerprints differ only in the reader version, meaning an older reader read the game.
pub(super) fn read_by_older(was: &str, now: &str) -> bool {
    let (mut was, mut now) = (was.split('|'), now.split('|'));
    let readers = was.next().zip(now.next()).filter(|(a, b)| a.starts_with('r') && b.starts_with('r'));
    readers.is_some_and(|(a, b)| a != b) && was.take(3).eq(now.take(3))
}

pub(super) struct Print {
    exe: PathBuf,
    data_dir: Option<PathBuf>,
    files: Vec<String>,
    version: Option<String>,
    taken: String,
}

impl Print {
    // Takes the game's fingerprint before a scan reads its files.
    pub(super) fn before(exe: &Path, data_dir: Option<&Path>, files: Vec<String>, version: Option<String>) -> Print {
        let taken = fingerprint_of(exe, data_dir, &stat_files(data_dir, &files), version.as_deref());
        Print { exe: exe.to_path_buf(), data_dir: data_dir.map(Path::to_path_buf), files, version, taken }
    }

    // Returns the fingerprint with the files a scan found, or the earlier one when the game changed meanwhile.
    pub(super) fn settled(self, found: &[(String, String)]) -> String {
        let (data_dir, version) = (self.data_dir.as_deref(), self.version.as_deref());
        let again = fingerprint_of(&self.exe, data_dir, &stat_files(data_dir, &self.files), version);
        match again == self.taken {
            true => fingerprint_of(&self.exe, data_dir, found, version),
            false => self.taken,
        }
    }
}

impl ShaderService {
    // Returns the game's current fingerprint and its Unity data folder, or nothing when it isn't found.
    pub(super) async fn fingerprint(&self, game_id: &str) -> Option<(String, Option<PathBuf>)> {
        let (_, exe, _) = self.locate(game_id).await.ok()?;
        let (app, id) = (self.app.clone(), game_id.to_string());
        let printed = host::spawn_blocking(move || {
            let data_dir = unity::data_dir(&exe);
            let files = stat_files(data_dir.as_deref(), &load_state(&game_dir(&app, &id)).shader_files);
            (fingerprint_of(&exe, data_dir.as_deref(), &files, game_version(&app, &id).as_deref()), data_dir)
        });
        printed.await.ok()
    }
}

// ------------ Stale Plans ------------
// A plan is stale when its stamp differs from what it would be made from now (ray tracing choice included), plan.bin is
// gone with something to plan, a Unity game was never read, or a launch cut its learning short (made again once).
const CUT: &str = "|cut";

// Marks a plan stamp as cut short by a launch, so the plan is made again once.
pub(super) fn kept_stamp(stamp: String, cut: bool) -> String {
    if cut { format!("{stamp}{CUT}") } else { stamp }
}

// Tells whether the plan's stamp is out of date, or plan.bin is gone while there is something to plan.
fn stamp_stale(dir: &Path, state: &GameState, api: &str, vendor: Vendor, ray_tracing: bool) -> bool {
    let saved = [LIBRARY_FILE, RECORDING_FILE, SHARED_FILE].iter().any(|name| dir.join(name).exists());
    state.plan_stamp != stamp_now(dir, api, vendor, ray_tracing) || (saved && !dir.join(PLAN_FILE).exists())
}

// Tells whether the game's plan is stale, or a Unity game was never read.
pub(super) fn plan_stale(support: &Support, vendor: Vendor, engine: Option<Engine>) -> bool {
    let Support { dir, state, api, ray_tracing, .. } = support;
    let unread = engine == Some(Engine::Unity) && state.scan.is_none() && !dir.join(INDEX_FILE).exists();
    unread || stamp_stale(dir, state, api, vendor, *ray_tracing)
}

// ------------ Making The Plan Again ------------
// A stale plan is made again without compiling after sessions, shared arrivals, settings changes, Clear and at start,
// from Peebify's own files, giving way to any launch or running game.

// Tells whether the pending count grew from a known earlier count.
fn grew(before: Option<usize>, after: usize) -> bool {
    before.is_some_and(|before| after > before)
}

impl ShaderService {
    // Returns the game's support and GPU when its plan is stale and wasn't already failed for this stamp.
    fn stale_inputs(&self, game_id: &str) -> Option<(Support, Gpu)> {
        if !precompile_on(&self.app) || !game_enabled(&self.app, game_id) {
            return None;
        }
        let support = self.support_of(game_id);
        let gpu = self.gpu().filter(|_| support.verdict.is_ok())?;
        let stale = stamp_stale(&support.dir, &support.state, &support.api, gpu.vendor, support.ray_tracing);
        let failed = !support.state.replan_failed.is_empty()
            && support.state.replan_failed == stamp_now(&support.dir, &support.api, gpu.vendor, support.ray_tracing);
        (stale && !failed).then_some((support, gpu))
    }

    // Tells whether a plan may be made now, with no launch, waiting question or running game.
    fn may_plan(&self) -> bool {
        let inner = self.inner.lock();
        let free = inner.launching.is_empty() && !inner.queue.wants_person();
        drop(inner);
        free && !self.app.backend().game.is_any_game_active()
    }

    // Makes a stale plan again without compiling and tells whether it found more to compile.
    async fn refresh_plan(self: &Arc<Self>, game_id: &str) -> bool {
        if self.stale_inputs(game_id).is_none() {
            return false;
        }
        let _job = self.job.lock().await;
        let Some((support, gpu)) = self.stale_inputs(game_id).filter(|_| self.may_plan()) else {
            return false;
        };
        let profile = game_profiles::shader_profile(game_profiles::profile(game_id));
        let from_files = profile.is_some_and(|shaders| has_file_reader(shaders.engine));
        let identity = target_now(game_id, &support.state, &gpu, &support.api);
        let (id, dir, api) = (game_id.to_string(), support.dir, support.api);
        let (vendor, traced) = (gpu.vendor, support.ray_tracing);
        let (api_now, vendor_now, traced_now) = (api.clone(), vendor, traced);
        let made = self.blocking(move |service| {
            let before = dir.join(PLAN_FILE).exists().then(|| service.judge(&id).counts.pending);
            let made = at_background_priority(true, || {
                let to = PlanTarget { dir: &dir, api: &api, identity: &identity, vendor, ray_tracing: traced };
                plan::replan(&to, from_files, shared_on(&service.app), &|| service.may_plan())
            })?;
            let grown = matches!(made, Replan::Made(..)) && grew(before, service.judge(&id).counts.pending);
            Ok::<_, String>((made, grown))
        });
        match made.await.unwrap_or_else(|| Err("the plan's task ended early".into())) {
            Ok((Replan::Made(items, left_out), grown)) => {
                log::info!(
                    "shaders: {game_id}: its plan was made again from what Peebify saved, {items} items ({})",
                    left_out.describe()
                );
                grown
            }
            Ok((Replan::Later, _)) => {
                log::info!("shaders: a game runs or is starting, so {game_id}'s plan is made again later");
                false
            }
            Ok((Replan::Unread, _)) => {
                log::debug!("shaders: {game_id}'s plan waits for its files to be read again");
                false
            }
            Err(e) => {
                log::warn!("shaders: {game_id}'s plan couldn't be made again, so it isn't tried again until it changes: {e}");
                let dir = game_dir(&self.app, game_id);
                let stamp = stamp_now(&dir, &api_now, vendor_now, traced_now);
                let _ = update_state(&dir, |state| state.replan_failed = stamp);
                false
            }
        }
    }

    // Makes every shader game's stale plan again, queueing a compile where it found more.
    async fn refresh_all(self: &Arc<Self>) {
        for id in game_profiles::shader_game_ids() {
            if self.refresh_plan(id).await {
                self.background_trigger(id, Trigger::Startup).await;
            }
        }
    }

    // Starts making every stale plan again in the background.
    pub(super) fn refresh_stale(&self) {
        let app = self.app.clone();
        host::spawn(async move { service(&app).refresh_all().await });
    }

    // Folds, notes the run and makes the plan again after the game closes, then queues what it found.
    pub(super) fn after_session(&self, game_id: &str, recorded: bool) {
        let (app, id) = (self.app.clone(), game_id.to_string());
        host::spawn(async move {
            if recorded {
                tokio::time::sleep(RECORD_SETTLE).await;
            }
            let service = service(&app);
            d3dscache::note_played(&game_dir(&app, &id));
            service.fold(&id, When::Exit).await;
            let shaders = game_profiles::shader_profile(game_profiles::profile(&id));
            if shaders.is_some_and(|shaders| shaders.engine == Engine::Unity) {
                let _job = service.job.lock().await;
                service.note_last_run(&id).await;
            }
            let grew = service.refresh_plan(&id).await;
            match recorded {
                true => {
                    service.background_trigger(&id, Trigger::Recorded).await;
                }
                false if grew => {
                    service.background_trigger(&id, Trigger::Startup).await;
                }
                false => {}
            }
            service.refresh_all().await;
        });
    }

    // Makes the plan again after shared shaders arrived, then queues the game for them.
    pub(super) fn after_shared(&self, game_id: &str) {
        let (app, id) = (self.app.clone(), game_id.to_string());
        host::spawn(async move {
            let service = service(&app);
            service.refresh_plan(&id).await;
            service.background_trigger(&id, Trigger::Shared).await;
        });
    }

    // Rechecks each game's plan, compile and scan in the background after a settings change.
    pub(super) fn recheck(&self, ids: Vec<String>) {
        for id in ids {
            let app = self.app.clone();
            host::spawn(async move {
                let service = service(&app);
                service.refresh_plan(&id).await;
                service.background_trigger(&id, Trigger::Startup).await;
                service.scan_trigger(&id).await;
            });
        }
    }
}

// ------------ Nothing To Compile Before A Launch ------------
// Play skips the compile when nothing changed: same stamp and fingerprint, files noted as they are, nothing pending,
// and either a last plan that found nothing or the same target compiled whole with no lost cache or items left behind.
#[derive(Clone)]
struct Now {
    target: String,
    stamp: String,
    print: String,
    files_noted: bool,
    kept: bool,
    pending: usize,
}

// Tells whether nothing changed since the last plan or whole compile, so Play may skip compiling.
fn unchanged(state: &GameState, warmed: Option<&str>, now: &Now, caps: Caps) -> bool {
    let compiled = || {
        let same = warmed.is_some_and(|identity| same_target(identity, &now.target, caps));
        same && now.kept && complete(state, now.pending)
    };
    state.plan_stamp == now.stamp
        && state.print == now.print
        && now.files_noted
        && now.pending == 0
        && (state.nothing_found || compiled())
}

impl ShaderService {
    // Tells whether the game can launch without a compile, with plan, files, cache and target all unchanged.
    pub(super) async fn launch_unchanged(&self, game_id: &str) -> bool {
        let Support { api, dir, state, verdict, ray_tracing, .. } = self.support_of(game_id);
        let Some(gpu) = self.gpu_now().filter(|_| verdict.is_ok()) else {
            return false;
        };
        let Some((print, data_dir)) = self.fingerprint(game_id).await else {
            return false;
        };
        let profile = game_profiles::shader_profile(game_profiles::profile(game_id));
        let reads = profile.is_some_and(|shaders| has_file_reader(shaders.engine));
        let loss = cache::cache_loss_async(game_id, &dir, &state, &gpu).await;
        let cache_kept = !loss.is_some_and(cache::CacheLoss::lost);
        let exited = !self.inner.lock().exit_growth.contains_key(game_id);
        let id = game_id.to_string();
        let checked = host::spawn_blocking(move || {
            let (target, caps) = (target_now(&id, &state, &gpu, &api), gpu.caps());
            let warmed = load_warmed(&dir.join(WARMED_FILE), &state).map(|file| file.identity);
            let left = warm::leftover_created(&dir, |owner| same_target(owner, &target, caps));
            let now = Now {
                stamp: stamp_now(&dir, &api, gpu.vendor, ray_tracing),
                print,
                files_noted: !reads || data_dir.as_deref().is_none_or(|data| Library::index_matches(&dir, data)),
                kept: cache_kept && exited && left.is_empty(),
                pending: key_counts(&dir, &state, &target, caps, false).pending,
                target,
            };
            unchanged(&state, warmed.as_deref(), &now, caps)
        });
        checked.await.unwrap_or(false)
    }
}

// ------------ Auto Scan ------------
// A Unity game is scanned in the background before its first plan and whenever its fingerprint changes.
// A scan that finds or adds shaders is then compiled, offered or left as the after-update setting says.

// Tells whether a game gets scanned on its own, a DX11 game with a file reader on a GPU that allows it.
fn wants_auto_scan(master: bool, shaders: Option<ShaderProfile>, api: &str, caps: Option<Caps>) -> bool {
    master
        && shaders.is_some_and(|s| has_file_reader(s.engine))
        && api == "dx11"
        && caps.is_some_and(|caps| caps.auto_scan)
}

// Returns what a scan that found shaders should trigger, a first start or an update that added some.
pub(super) fn after_scan(outcome: &Outcome, before: (bool, usize), now: (bool, usize)) -> Option<Trigger> {
    if !matches!(outcome, Outcome::Scanned(_)) || !now.0 {
        return None;
    }
    match before.0 {
        false => Some(Trigger::Startup),
        true => (now.1 > before.1).then_some(Trigger::Updated(true)),
    }
}

impl ShaderService {
    // Returns whether a scan job's game had shaders found and how many are pending, for scan jobs only.
    pub(super) async fn scan_view(self: &Arc<Self>, game_id: &str, kind: Kind) -> Option<(bool, usize)> {
        if kind != Kind::Scan {
            return None;
        }
        let id = game_id.to_string();
        let view = move |service: &ShaderService| {
            (scan_found(&load_state(&game_dir(&service.app, &id))), service.judge(&id).counts.pending)
        };
        self.blocking(view).await
    }

    // Queues a background scan when the game wants one and its fingerprint shows it needs it.
    pub(super) async fn scan_trigger(&self, game_id: &str) {
        let profile = game_profiles::profile(game_id);
        let wanted = wants_auto_scan(
            precompile_on(&self.app),
            game_profiles::shader_profile(profile),
            &profile_api(&self.app, game_id, profile),
            self.gpu().map(|g| g.caps()),
        );
        if !wanted
            || !game_enabled(&self.app, game_id)
            || !self.installed(game_id)
            || self.inner.lock().queue.get(game_id).is_some()
        {
            return;
        }
        let state = load_state(&game_dir(&self.app, game_id));
        let Some((print, Some(_))) = self.fingerprint(game_id).await else {
            return;
        };
        if needs_scan(&state, &print) {
            self.add_item(game_id, Source::Background, Kind::Scan);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;
    use crate::backend::shaders::gpu::{self, Vendor};
    use crate::backend::shaders::status::ScanRecord;
    use super::*;

    fn temp_game(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("peebify-fresh-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data = dir.join("Game_Data");
        std::fs::create_dir_all(data.join("aa").join("StandaloneWindows64")).unwrap();
        std::fs::create_dir_all(data.join("Other")).unwrap();
        let exe = dir.join("Game.exe");
        std::fs::write(&exe, b"exe").unwrap();
        (dir, data, exe)
    }

    fn settle() {
        std::thread::sleep(Duration::from_millis(30));
    }

    fn print_now(exe: &Path, data: &Path, files: &[String]) -> String {
        fingerprint_of(exe, Some(data), &stat_files(Some(data), files), Some("2.6.0"))
    }

    #[test]
    fn the_fingerprint_follows_the_files_that_hold_shaders_and_nothing_else() {
        let (dir, data, exe) = temp_game("print");
        let bundle = "aa/StandaloneWindows64/shaders.bundle".to_string();
        std::fs::write(data.join(&bundle), [1u8; 40]).unwrap();
        std::fs::write(data.join("data.unity3d"), [1u8; 40]).unwrap();
        std::fs::write(data.join("Other").join("movie.usm"), [1u8; 40]).unwrap();
        let files = vec![bundle.clone()];
        let first = print_now(&exe, &data, &files);
        assert_eq!(first, print_now(&exe, &data, &files));
        assert!(first.starts_with(&format!("r{READER_VERSION}|2.6.0|3:")));

        settle();
        std::fs::write(data.join("Other").join("movie.usm"), [1u8; 41]).unwrap();
        assert_eq!(first, print_now(&exe, &data, &files), "an unrelated file elsewhere");

        std::fs::write(data.join("data.unity3d"), [1u8; 41]).unwrap();
        let managers = print_now(&exe, &data, &files);
        assert_ne!(first, managers, "data.unity3d changed and there is no globalgamemanagers");

        settle();
        std::fs::write(data.join(&bundle), [2u8; 42]).unwrap();
        let patched = print_now(&exe, &data, &files);
        assert_ne!(managers, patched, "a listed shader bundle changed");

        settle();
        std::fs::write(data.join("aa").join("StandaloneWindows64").join("new.bundle"), [1u8; 40]).unwrap();
        assert_ne!(patched, print_now(&exe, &data, &files), "a file added beside a shader file");
        assert_ne!(print_now(&exe, &data, &files), print_now(&exe, &data, &[]), "the list is part of it");
        assert_eq!(fingerprint_of(&exe, None, &[], None), format!("r{READER_VERSION}||3:{}||", mtime(&exe)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn mtime(path: &Path) -> i64 {
        mtime_ms(&std::fs::metadata(path).unwrap())
    }

    #[test]
    fn a_read_keeps_the_print_from_before_when_the_game_changed_while_it_read() {
        let (dir, data, exe) = temp_game("settle");
        let bundle = "aa/StandaloneWindows64/shaders.bundle".to_string();
        std::fs::write(data.join(&bundle), [1u8; 40]).unwrap();
        let found = vec![(bundle.clone(), file_stamp(&data.join(&bundle)))];

        let quiet = Print::before(&exe, Some(&data), Vec::new(), Some("2.6.0".into()));
        let settled = quiet.settled(&found);
        assert_eq!(settled, print_now(&exe, &data, &[bundle.clone()]), "the print over what the read found");

        let busy = Print::before(&exe, Some(&data), vec![bundle.clone()], Some("2.6.0".into()));
        let taken = busy.taken.clone();
        settle();
        std::fs::write(data.join(&bundle), [2u8; 41]).unwrap();
        assert_eq!(busy.settled(&found), taken, "patched during the read, so the next look reads it again");
        assert_ne!(taken, print_now(&exe, &data, &[bundle]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_game_changed_by_its_version_when_both_prints_know_it_and_else_by_its_files() {
        assert!(!game_changed("", Some("r1|2.6|a|b|c")), "nothing saved yet, so nothing to compare");
        assert!(!game_changed("r1|2.6|a|b|c", None), "an unlocatable game is not called changed");
        assert!(!game_changed("r1|2.6|a|b|c", Some("r1|2.6|a|b|c")));
        assert!(!game_changed("r1|2.6|a|b|c", Some("r1|2.6|x|y|z")), "a Steam verify touching the exe");
        assert!(game_changed("r1|2.6|a|b|c", Some("r1|2.7|a|b|c")), "a pak-only update still names a new version");
        assert!(game_changed("r1||a|b|c", Some("r1||a|b|d")), "no version known, so the files decide");
        assert!(game_changed("r1|2.6|a|b|c", Some("r1||a|b|d")));
        assert!(game_changed("684848:1792265889091|", Some("r1|2.6|684848:1792265889091|||")), "an old print");
        let scan = ScanRecord { fingerprint: "684848:1|".into(), ..ScanRecord::default() };
        let old = GameState { scan: Some(scan), ..GameState::default() };
        assert!(needs_scan(&old, "r1|2.6|684848:1|||"), "an old print is read again once");
    }

    #[test]
    fn a_read_by_another_reader_is_told_apart_only_while_the_game_build_stayed_the_same() {
        assert!(read_by_older("r1|2.6|e|m|a", "r2|2.6|e|m|b"), "the newer reader found shaders in more files");
        assert!(read_by_older("r1||e|m|a", "r2||e|m|a"));
        assert!(!read_by_older("r2|2.6|e|m|a", "r2|2.6|e|m|b"), "the same reader");
        assert!(!read_by_older("r1|2.6|e|m|a", "r2|2.7|e|m|a"), "a game update");
        assert!(!read_by_older("r1|2.6|e|m|a", "r2|2.6|x|m|a"), "a patched exe");
        assert!(!read_by_older("r1|2.6|e|m|a", "r2|2.6|e|n|a"), "patched manager files");
        assert!(!read_by_older("684848:1|", "r2|2.6|684848:1|||"), "a print from before readers were named");
        assert!(!read_by_older("", "r2|2.6|e|m|a"));
    }

    #[test]
    fn a_plan_is_stale_until_it_is_made_from_what_is_saved_now() {
        let dir = std::env::temp_dir().join(format!("peebify-fresh-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let unity = Some(Engine::Unity);
        let mut state = GameState::default();
        let support = |state: &GameState, api: &str, ray_tracing: bool| Support {
            api: api.into(),
            dir: dir.clone(),
            state: state.clone(),
            recorded: false,
            verdict: Ok(()),
            ray_tracing,
        };
        let stale = |state: &GameState, api: &str, vendor, engine| plan_stale(&support(state, api, true), vendor, engine);
        assert!(stale(&state, "dx11", Vendor::Nvidia, unity), "a Unity game nothing was read from");
        state.plan_stamp = stamp_now(&dir, "dx11", Vendor::Nvidia, true);
        assert!(!stale(&state, "dx11", Vendor::Nvidia, Some(Engine::Unreal)));
        assert!(stale(&state, "dx11", Vendor::Nvidia, unity));
        state.scan = Some(ScanRecord::default());
        assert!(!stale(&state, "dx11", Vendor::Nvidia, unity));
        assert!(stale(&state, "dx12", Vendor::Nvidia, unity), "another graphics API");
        assert!(stale(&state, "dx11", Vendor::Amd, unity), "another vendor");
        assert!(!plan_stale(&support(&state, "dx11", false), Vendor::Nvidia, unity), "DirectX 11 traces no rays");
        let dx12 = GameState { plan_stamp: stamp_now(&dir, "dx12", Vendor::Nvidia, true), ..state.clone() };
        assert!(!plan_stale(&support(&dx12, "dx12", true), Vendor::Nvidia, unity));
        assert!(plan_stale(&support(&dx12, "dx12", false), Vendor::Nvidia, unity), "ray tracing turned off");
        std::fs::write(dir.join(RECORDING_FILE), b"new").unwrap();
        assert!(stale(&state, "dx11", Vendor::Nvidia, unity), "a new recording");
        state.plan_stamp = stamp_now(&dir, "dx11", Vendor::Nvidia, true);
        assert!(stamp_stale(&dir, &state, "dx11", Vendor::Nvidia, true), "plan.bin is gone while there is a recording");
        std::fs::write(dir.join(PLAN_FILE), b"").unwrap();
        assert!(!stamp_stale(&dir, &state, "dx11", Vendor::Nvidia, true));
        let cut = GameState { plan_stamp: kept_stamp(state.plan_stamp.clone(), true), ..state.clone() };
        assert!(stamp_stale(&dir, &cut, "dx11", Vendor::Nvidia, true), "a launch cut its learning short");
        let plain = stamp_now(&dir, "dx11", Vendor::Nvidia, true);
        let replanned = GameState { plan_stamp: kept_stamp(plain, false), ..cut };
        assert!(!stamp_stale(&dir, &replanned, "dx11", Vendor::Nvidia, true), "the plan made again after the session");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plan_made_again_is_offered_only_when_it_grew_past_the_one_it_replaced() {
        assert!(grew(Some(3), 40));
        assert!(!grew(Some(40), 40), "the same work");
        assert!(!grew(Some(40), 3), "a deleted recording");
        assert!(!grew(None, 40), "a first plan, or one made again after Clear");
    }

    #[test]
    fn a_scan_offers_a_compile_when_it_first_finds_shaders_or_an_update_adds_pending_ones() {
        use crate::backend::shaders::outcome::ScanCounts;
        let scanned = Outcome::Scanned(ScanCounts { blobs: 56, ..ScanCounts::default() });
        assert_eq!(after_scan(&scanned, (false, 0), (true, 40)), Some(Trigger::Startup));
        assert_eq!(after_scan(&scanned, (true, 0), (true, 40)), Some(Trigger::Updated(true)), "an update added some");
        assert_eq!(after_scan(&scanned, (true, 40), (true, 40)), None, "nothing new");
        assert_eq!(after_scan(&scanned, (true, 40), (true, 12)), None, "fewer pending");
        assert_eq!(after_scan(&scanned, (false, 0), (false, 0)), None, "it found nothing");
        assert_eq!(after_scan(&Outcome::Stopped, (false, 0), (true, 40)), None);
    }

    #[test]
    fn play_skips_the_compile_only_when_nothing_changed() {
        let caps = gpu::caps(Vendor::Nvidia);
        let state = GameState {
            plan_stamp: "2|dx11|nvidia|a|b|c|d".into(),
            print: "r1|2.6|e|m|h".into(),
            complete_ms: Some(5),
            ..GameState::default()
        };
        let now = Now {
            target: "d|Game.exe|dx11".into(),
            stamp: state.plan_stamp.clone(),
            print: state.print.clone(),
            files_noted: true,
            kept: true,
            pending: 0,
        };
        assert!(unchanged(&state, Some("d|Game.exe|dx11"), &now, caps));
        assert!(unchanged(&state, Some("d|GAME.EXE|dx11"), &now, caps), "the exe name as NVIDIA keys it");
        assert!(!unchanged(&state, None, &now, caps), "nothing compiled yet");
        assert!(!unchanged(&state, Some("e|Game.exe|dx11"), &now, caps), "another driver");
        assert!(!unchanged(&state, Some("d|Game.exe|dx12"), &now, caps), "another graphics API");
        let warmed = Some("d|Game.exe|dx11");
        assert!(!unchanged(&state, warmed, &Now { stamp: "2|dx11|nvidia|a|b|x|d".into(), ..now.clone() }, caps));
        assert!(!unchanged(&state, warmed, &Now { print: "r1|2.6|e|m|patched".into(), ..now.clone() }, caps));
        assert!(!unchanged(&state, warmed, &Now { files_noted: false, ..now.clone() }, caps), "a bundle-only patch");
        assert!(!unchanged(&state, warmed, &Now { kept: false, ..now.clone() }, caps), "the cache lost files");
        assert!(!unchanged(&state, warmed, &Now { pending: 3, ..now.clone() }, caps));
        let unfinished = GameState { complete_ms: None, ..state.clone() };
        assert!(!unchanged(&unfinished, warmed, &now, caps), "the compile marks its plan finished");
        let empty = GameState { nothing_found: true, ..unfinished };
        assert!(unchanged(&empty, None, &Now { kept: false, ..now.clone() }, caps), "a last plan that found nothing");
        assert!(!unchanged(&empty, None, &Now { stamp: "2|dx11|nvidia|a|b|x|d".into(), ..now.clone() }, caps));
        assert!(!unchanged(&empty, None, &Now { print: "r1|2.6|e|m|patched".into(), ..now.clone() }, caps));
        assert!(!unchanged(&empty, None, &Now { files_noted: false, ..now }, caps));
    }

    #[test]
    fn a_unity_direct3d_11_game_is_scanned_on_its_own_whenever_pre_compiling_is_on() {
        let hidden = Some(ShaderProfile {
            engine: Engine::Unity,
            api: None,
            admin: false,
            files: false,
            cache_bytes_per_item: None,
            log: None,
        });
        let nvidia = Some(gpu::caps(Vendor::Nvidia));
        assert!(wants_auto_scan(true, hidden, "dx11", nvidia), "whatever happens after an update");
        assert!(!wants_auto_scan(false, hidden, "dx11", nvidia), "pre-compiling turned off");
        let readable = Some(ShaderProfile { files: true, ..hidden.unwrap() });
        assert!(wants_auto_scan(true, readable, "dx11", nvidia), "its first plan comes from a scan too");
        let unreal = Some(ShaderProfile { engine: Engine::Unreal, ..hidden.unwrap() });
        assert!(!wants_auto_scan(true, unreal, "dx11", nvidia));
        assert!(!wants_auto_scan(true, None, "dx11", nvidia));
        assert!(!wants_auto_scan(true, hidden, "dx12", nvidia));
        assert!(!wants_auto_scan(true, hidden, "vulkan", nvidia));
        assert!(wants_auto_scan(true, hidden, "dx11", Some(gpu::caps(Vendor::Amd))), "AMD scans too");
        assert!(wants_auto_scan(true, hidden, "dx11", Some(gpu::caps(Vendor::Intel))), "and Intel");
        assert!(!wants_auto_scan(true, hidden, "dx11", Some(gpu::caps(Vendor::Other))));
        assert!(!wants_auto_scan(true, hidden, "dx11", None));
        let scans = Caps { auto_scan: true, ..gpu::caps(Vendor::Other) };
        assert!(wants_auto_scan(true, hidden, "dx11", Some(scans)), "the capability decides, not the vendor");
    }
}
