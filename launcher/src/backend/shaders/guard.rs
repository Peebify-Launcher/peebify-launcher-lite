// ------------ Shader Job Guards ------------
// What holds a game's job back or stops it: the person coming back, the game's own download, repair or move, its exe
// running outside Peebify, the graphics card missing while its driver installs, and a drive short of space.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::backend::system::host::App;
use crate::backend::{library::game_profiles, system::{fs_util, process_utils}};
use super::api::profile_api;
use super::status::{background_mode, game_dir, Background};
use super::warm;
use super::{Phase, ShaderService, Suspended, IDLE_START};
use super::{cache, d3dscache};

const IDLE_STOP: Duration = Duration::from_secs(5);
const SNAPSHOT_FRESH: Duration = Duration::from_secs(2);
const EXE_CHECK_EVERY: Duration = Duration::from_secs(5);
const DISK_CHECK_EVERY: Duration = Duration::from_secs(10);
const DISK_FLOOR: u64 = 4 << 30;
const DISK_ROOM: u64 = 5 << 30;

// ------------ The Game Running Outside Peebify ------------
// The exe is looked for by name in one process snapshot (reused 2s by the queue), so any same-named exe counts;
// Peebify's own warm copies are told apart by pid.
#[derive(Default)]
pub(in crate::backend) struct ExeWatch {
    at: Option<Instant>,
    processes: Vec<(String, u32)>,
    ours: Vec<u32>,
    leftovers: HashSet<u32>,
    checked: Option<Instant>,
    disk_checked: Option<Instant>,
}

pub(super) struct WarmPid<'a>(&'a ShaderService, Option<u32>);

impl<'a> WarmPid<'a> {
    // Marks a warm's pid as Peebify's own so it is not taken for the game, until the guard is dropped.
    pub(super) fn new(service: &'a ShaderService, pid: Option<u32>) -> Self {
        if let Some(pid) = pid {
            service.inner.lock().warms.insert(pid);
        }
        Self(service, pid)
    }
}

impl Drop for WarmPid<'_> {
    // Forgets the warm's pid once the warm is gone.
    fn drop(&mut self) {
        if let Some(pid) = self.1 {
            self.0.inner.lock().warms.remove(&pid);
        }
    }
}

// Tells whether a process with this exe name runs that is not Peebify's own, ignoring case.
fn named_running(processes: &[(String, u32)], name: &str, ours: impl Fn(u32) -> bool) -> bool {
    let name = name.to_lowercase();
    !name.is_empty() && processes.iter().any(|(n, pid)| *n == name && !ours(*pid))
}

// Returns the real path of the game's stage folder, or nothing when it does not exist.
pub(super) fn stage_folder(app: &App, game_id: &str) -> Option<PathBuf> {
    std::fs::canonicalize(game_dir(app, game_id).join("stage")).ok()
}

impl ShaderService {
    // Tells whether the game's exe runs outside Peebify, reusing a process snapshot up to 2s old.
    pub(super) fn exe_running(&self, game_id: &str) -> bool {
        self.look_for_exe(game_id, false)
    }

    // Tells whether the game's exe runs outside Peebify, from a fresh process snapshot.
    pub(in crate::backend) fn exe_running_now(&self, game_id: &str) -> bool {
        self.look_for_exe(game_id, true)
    }

    // Tells whether the game's exe runs outside Peebify, taking a new snapshot when stale, asked or needed.
    fn look_for_exe(&self, game_id: &str, fresh: bool) -> bool {
        let name = game_profiles::client_process_name(game_profiles::profile(game_id));
        let ours: Vec<u32> = {
            let inner = self.inner.lock();
            inner.warms.iter().chain(inner.exiting.values()).copied().collect()
        };
        let now = Instant::now();
        let mut watch = self.exe_watch.lock();
        let ended = watch.ours.iter().any(|pid| !ours.contains(pid));
        if fresh || ended || watch.at.is_none_or(|at| now.saturating_duration_since(at) >= SNAPSHOT_FRESH) {
            match process_utils::snapshot_processes() {
                Some(processes) => {
                    watch.leftovers.retain(|pid| processes.iter().any(|(_, p)| p == pid));
                    watch.processes = processes;
                }
                None => watch.processes.clear(),
            }
            (watch.at, watch.ours) = (Some(now), ours.clone());
        }
        let is_ours = |pid| ours.contains(&pid) || watch.leftovers.contains(&pid);
        named_running(&watch.processes, name, is_ours)
    }

    // Tells whether any shader game's exe runs outside Peebify.
    pub(super) fn any_exe_running(&self) -> bool {
        game_profiles::shader_game_ids().filter(|id| self.exe_running(id)).count() > 0
    }

    // Resumes compilers an earlier run left in stage folders and marks them as Peebify's own, not the game.
    pub(super) async fn adopt_leftovers(&self) {
        for id in game_profiles::shader_game_ids() {
            let Some(stage) = stage_folder(&self.app, id) else {
                continue;
            };
            let name = game_profiles::client_process_name(game_profiles::profile(id));
            if let Some(pid) = process_utils::find_by_name_under(name, &stage).await {
                log::info!("shaders: {id}: a compiler left by an earlier run (pid {pid}) isn't taken for the game");
                warm::resume_pid(pid);
                self.exe_watch.lock().leftovers.insert(pid);
            }
        }
    }

    // Stops the game's job and returns true when its exe runs outside Peebify, keeping its queue place.
    pub(super) fn held_by_game(&self, game_id: &str) -> bool {
        if !self.exe_running(game_id) {
            return false;
        }
        log::info!("shaders: {game_id} is running outside Peebify, so its compile waits until it closes");
        self.stop_active(Some(game_id), true);
        true
    }

    // Stops the game's job and returns true while the graphics card it compiles for is missing.
    pub(super) fn held_for_card(&self, game_id: &str) -> bool {
        if !self.gpu_missing() {
            return false;
        }
        log::info!("shaders: the graphics card Peebify compiles for isn't there, so {game_id}'s compile waits for its driver");
        self.stop_active(Some(game_id), true);
        true
    }
}

// ------------ Low Disk Space ------------
// Every 10s the drives a compile writes are checked, following a moved folder's link to where it really is.
// Under 4 GiB free on any one suspends the compiler until each has 5 GiB, unless a launch waits on it.

// Returns where a folder really is with links followed, using its nearest existing parent if not made yet.
fn real_folder(path: &Path) -> PathBuf {
    let there = fs_util::nearest_existing_dir(path).unwrap_or(path);
    std::fs::canonicalize(there).unwrap_or_else(|_| there.to_path_buf())
}

// Lists the real folders a compile writes, each one once.
fn written_folders(cache: Option<PathBuf>, d3dscache: Option<PathBuf>, work: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> =
        cache.iter().chain(&d3dscache).map(|folder| real_folder(folder)).chain([real_folder(work)]).collect();
    folders.sort();
    folders.dedup();
    folders
}

// Tells whether any drive is short, needing 5 GiB to go on once held and 4 GiB otherwise.
fn short_of_space(held: bool, free: impl IntoIterator<Item = u64>) -> bool {
    let needed = if held { DISK_ROOM } else { DISK_FLOOR };
    free.into_iter().any(|free| free < needed)
}

impl ShaderService {
    // Holds the running compile while a drive it writes is short of space, and resumes it once there is room.
    fn hold_for_disk(&self) {
        let game = {
            let inner = self.inner.lock();
            let active = inner.active.as_ref().filter(|a| a.process.is_some() && !a.prelaunch);
            active.filter(|a| !a.cancel.load(Ordering::Acquire)).map(|a| (a.game_id.clone(), a.suspended.disk))
        };
        let Some((game_id, held)) = game else {
            return;
        };
        {
            let mut watch = self.exe_watch.lock();
            if watch.disk_checked.is_some_and(|at| at.elapsed() < DISK_CHECK_EVERY) {
                return;
            }
            watch.disk_checked = Some(Instant::now());
        }
        let api = profile_api(&self.app, &game_id, game_profiles::profile(&game_id));
        let cache = self.gpu().and_then(|gpu| cache::folder(gpu.vendor, &api)).and_then(|folder| folder.path());
        let folders = written_folders(cache, d3dscache::root(), &game_dir(&self.app, &game_id));
        let free: Vec<(u64, &PathBuf)> =
            folders.iter().filter_map(|folder| Some((fs_util::free_bytes_for(folder)?, folder))).collect();
        let short = short_of_space(held, free.iter().map(|(free, _)| *free));
        if short == held {
            return;
        }
        let changed = {
            let mut inner = self.inner.lock();
            match inner.active.as_mut().filter(|a| a.game_id == game_id && !a.cancel.load(Ordering::Acquire)) {
                Some(active) => active.hold(Suspended { disk: short, ..active.suspended }),
                None => false,
            }
        };
        if !changed {
            return;
        }
        match free.iter().min_by_key(|(free, _)| *free).filter(|_| short) {
            Some((free, folder)) => log::warn!(
                "shaders: {game_id}: the drive of {} has {} MB free, so its compile is suspended until it has room",
                folder.display(),
                free >> 20
            ),
            None => log::info!("shaders: {game_id}: its drives have room again, so the suspended compile carries on"),
        }
        self.emit_queue();
    }
}

// ------------ Checking A Running Job ------------
// Every second a background job yields to the person or battery, and a compile is held while a drive is short.
// Any job stops for its game's download, repair or move, or its exe running, and keeps its queue place.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Guard {
    FileOp,
    Outside,
}

// Tells what should stop a running job, and never stops one that is finishing or handing over.
fn guard(phase: Phase, file_op: bool, exe_due: bool, exe_runs: impl FnOnce() -> bool) -> Option<Guard> {
    match phase {
        Phase::Finishing | Phase::Handing => None,
        _ if file_op => Some(Guard::FileOp),
        _ if exe_due && exe_runs() => Some(Guard::Outside),
        _ => None,
    }
}

// Tells whether a background job should give way because the person was active in the last 5 seconds.
fn should_yield(mode: Background, idle: Duration) -> bool {
    mode == Background::Idle && idle < IDLE_STOP
}

// Tells whether a background job with no compiler bound should pause, never once it is finishing.
fn pauses_unbound(phase: Phase, background: bool, yields: bool) -> bool {
    background && yields && phase != Phase::Finishing
}

// Tells whether a background job stays suspended, on battery until plugged in, else until idle again.
fn keeps_yielding(background: bool, mode: Background, idle: Duration, battery: bool, yielded: bool) -> bool {
    match yielded {
        _ if !background => false,
        _ if battery => true,
        true => mode == Background::Idle && idle < IDLE_START,
        false => should_yield(mode, idle),
    }
}

impl ShaderService {
    // Runs the once-a-second checks on the running job and stops it for a file operation or its game running.
    pub(super) fn tick(&self) {
        self.yield_to_user();
        self.hold_for_disk();
        let running = {
            let inner = self.inner.lock();
            let active = inner.active.as_ref().filter(|a| !a.cancel.load(Ordering::Acquire));
            active.map(|a| (a.game_id.clone(), a.kind, a.progress.phase))
        };
        let Some((game_id, kind, phase)) = running else {
            return;
        };
        let file_op = self.app.backend().engine.queue.launch_blocker(&game_id);
        let exe_due = {
            let mut watch = self.exe_watch.lock();
            let due = watch.checked.is_none_or(|at| at.elapsed() >= EXE_CHECK_EVERY);
            if due {
                watch.checked = Some(Instant::now());
            }
            due
        };
        let what = kind.as_str();
        match guard(phase, file_op.is_some(), exe_due, || self.exe_running(&game_id)) {
            Some(Guard::FileOp) => {
                let op = file_op.unwrap_or_default();
                log::info!("shaders: {game_id}'s {op} is queued or running, so its {what} stops and goes on after it");
            }
            Some(Guard::Outside) => {
                log::info!("shaders: {game_id} is running outside Peebify, so its {what} waits until it closes");
            }
            None => return,
        }
        self.stop_active(Some(&game_id), true);
    }

    // Suspends, resumes or pauses the background job as the person comes and goes or the PC goes on battery.
    fn yield_to_user(&self) {
        let background = self.is_background();
        let (mode, idle) = (background_mode(&self.app), process_utils::idle_time());
        let battery = background && process_utils::on_battery();
        let (kind, held) = {
            let mut inner = self.inner.lock();
            let Some(active) = inner.active.as_mut().filter(|a| !a.cancel.load(Ordering::Acquire)) else {
                return;
            };
            let yielded = keeps_yielding(background, mode, idle, battery, active.suspended.yielded);
            let held = match active.process {
                Some(_) if yielded != active.suspended.yielded => {
                    active.hold(Suspended { yielded, ..active.suspended });
                    Some(yielded)
                }
                Some(_) => return,
                None if pauses_unbound(active.progress.phase, background, battery || should_yield(mode, idle)) => None,
                None => return,
            };
            (active.kind, held)
        };
        let (why, until) = match battery {
            true => ("the PC runs on battery", "it is plugged in"),
            false => ("you're back", "the PC is idle again"),
        };
        let note = match held {
            Some(true) => format!("{why}, so the background compile is suspended until {until}"),
            Some(false) => "the suspended background compile carries on".to_string(),
            None => {
                let kind = kind.as_str();
                log::info!("shaders: {why}, so the background {kind} pauses until {until}");
                self.stop_active(None, true);
                return;
            }
        };
        log::info!("shaders: {note}");
        self.emit_queue();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn the_game_counts_as_running_by_its_exe_name_unless_the_process_is_peebifys_own_warm_copy() {
        let processes = vec![("explorer.exe".to_string(), 4), ("browndust ii.exe".to_string(), 10)];
        assert!(named_running(&processes, "BrownDust II.EXE", |_| false), "the name match ignores case");
        assert!(!named_running(&processes, "BrownDust II.exe", |pid| pid == 10), "the warm copy is Peebify's");
        assert!(!named_running(&processes, "Arknights.exe", |_| false));
        assert!(!named_running(&processes, "", |_| false));
        let two = vec![("game.exe".to_string(), 10), ("game.exe".to_string(), 20)];
        assert!(named_running(&two, "Game.exe", |pid| pid == 10), "a second copy that isn't the warm still counts");
        assert!(!named_running(&two, "Game.exe", |pid| pid == 10 || pid == 20));
    }

    #[test]
    fn a_running_job_stops_for_its_own_games_file_operation_and_exe_but_not_while_saving_the_cache() {
        let ops = HashMap::from([("hsr", "download"), ("bd2", "repair")]);
        let file_op = |id: &str| ops.get(id).is_some();
        assert_eq!(guard(Phase::Compiling, file_op("bd2"), false, || false), Some(Guard::FileOp));
        assert_eq!(guard(Phase::Scanning, file_op("bd2"), false, || false), Some(Guard::FileOp));
        assert_eq!(guard(Phase::Compiling, file_op("arknights"), false, || true), None, "another game's download");
        assert_eq!(guard(Phase::Compiling, false, true, || true), Some(Guard::Outside));
        assert_eq!(guard(Phase::Compiling, false, true, || false), None);
        assert_eq!(guard(Phase::Compiling, false, false, || panic!("checked only every 5s")), None);
        assert_eq!(guard(Phase::Finishing, true, true, || true), None, "the driver is saving what it compiled");
    }

    #[test]
    fn a_compile_is_held_under_4_gib_free_on_any_drive_it_writes_and_goes_on_at_5() {
        const GIB: u64 = 1 << 30;
        assert!(!short_of_space(false, [4 * GIB, 900 * GIB]), "4 GiB is enough to go on");
        assert!(short_of_space(false, [900 * GIB, 4 * GIB - 1]), "any one drive short holds it");
        assert!(short_of_space(true, [5 * GIB - 1, 900 * GIB]), "held, it waits for a little more than the floor");
        assert!(!short_of_space(true, [5 * GIB, 900 * GIB]));
        assert!(!short_of_space(false, []), "a drive that can't be read holds nothing");
    }

    #[test]
    fn the_drive_checked_is_the_one_a_moved_cache_folder_really_is_on_and_each_folder_is_checked_once() {
        let dir = std::env::temp_dir().join(format!("peebify-guard-disk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (moved, link, work) = (dir.join("elsewhere").join("DXCache"), dir.join("DXCache"), dir.join("game"));
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        let real = |path: &Path| std::fs::canonicalize(path).unwrap();
        assert_eq!(real_folder(&work.join("work").join("warm.pack")), real(&work), "a folder not made yet");
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(&link).arg(&moved).output();
        if made.is_ok_and(|out| out.status.success()) {
            assert_eq!(real_folder(&link), real(&moved), "the link is followed to where the cache really is");
            let folders = written_folders(Some(link.clone()), Some(moved.clone()), &work);
            assert_eq!(folders, vec![real(&moved), real(&work)], "the same folder reached twice is one");
            let _ = std::fs::remove_dir(&link);
        }
        assert_eq!(written_folders(None, None, &work), vec![real(&work)]);
        assert!(fs_util::free_bytes_for(&real_folder(&work)).is_some_and(|free| free > 0), "and its drive can be read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_background_compile_pauses_as_soon_as_the_person_is_back() {
        assert!(should_yield(Background::Idle, Duration::from_secs(1)));
        assert!(!should_yield(Background::Idle, IDLE_STOP));
        assert!(!should_yield(Background::Ask, Duration::ZERO));
        assert!(!should_yield(Background::Off, Duration::ZERO));
    }

    #[test]
    fn a_background_compile_suspended_for_the_person_carries_on_once_the_pc_is_idle_again() {
        let secs = Duration::from_secs;
        assert!(keeps_yielding(true, Background::Idle, secs(1), false, false), "the person is back");
        assert!(!keeps_yielding(true, Background::Idle, IDLE_STOP, false, false));
        assert!(keeps_yielding(true, Background::Idle, secs(60), false, true), "still not idle long enough");
        assert!(!keeps_yielding(true, Background::Idle, IDLE_START, false, true), "idle again");
        assert!(!keeps_yielding(true, Background::Ask, secs(1), false, true), "the setting changed");
        assert!(!keeps_yielding(false, Background::Idle, secs(1), false, true), "the person started the run");
        assert!(!keeps_yielding(false, Background::Idle, secs(1), false, false));
    }

    #[test]
    fn a_background_compile_that_finished_isnt_paused_while_the_driver_saves_its_cache() {
        assert!(pauses_unbound(Phase::Compiling, true, true), "no compiler bound yet, so it stops and goes on later");
        assert!(!pauses_unbound(Phase::Finishing, true, true), "done, with nothing left to yield");
        assert!(!pauses_unbound(Phase::Compiling, false, true), "the person started the run");
        assert!(!pauses_unbound(Phase::Compiling, true, false));
    }

    #[test]
    fn a_background_compile_gives_way_on_battery_until_the_pc_is_plugged_in_and_idle() {
        let long = IDLE_START + Duration::from_secs(1);
        assert!(keeps_yielding(true, Background::Idle, long, true, false), "the PC switched to battery");
        assert!(keeps_yielding(true, Background::Idle, long, true, true), "still on battery");
        assert!(!keeps_yielding(true, Background::Idle, long, false, true), "plugged in and idle");
        assert!(!keeps_yielding(false, Background::Idle, long, true, false), "the person's own run carries on");
    }
}
