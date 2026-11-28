// ------------ The Sessions The Launcher Holds ------------
// One per game, so launching another game never drops this one's. A session goes once its own helper has exited and its
// report has been read. A game left out because another game was being recorded keeps a session that says so.

use std::collections::{BTreeSet, HashMap};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime};

use parking_lot::Mutex;
use peebify_helpers::common::section::Signal;
use peebify_helpers::shaders::session::{Session, SessionView, DLL_NAME, EXIT_ANTI_CHEAT, EXIT_STOPPED, EXIT_UNCHECKED};

use crate::backend::system::host::{self, App};
use crate::backend::{library::game_profiles, system::{fs_util, process_utils}};
use super::super::markers;
use super::super::report::{
    explain_exit, file_len, Baseline, BUSY, CANCELLED, DECLINED, MISSING, MODDED, NEW_ANTI_CHEAT, NOT_STARTED,
    UNCHECKED,
};
use super::super::verdict::offer_reach;
use super::super::{api, d3dscache, status};
use super::{
    enabled, final_recording, game_alive, helper_elevated, log_verdict, mark_session, needs_admin, recheck_while_live,
    recorder_api, recorder_loaded, recording_into, recording_path, records_into, saves_layouts, stop, stop_signal_name,
    window_args, with_stop_signal, HELPER, HELPER_WATCH_LIMIT, HELPER_WATCH_STEP, LINGER_END_STEP, LINGER_END_WAIT,
    MODS_ON, UNCHECKED_REASON, UNMARKED,
};

pub(super) struct Hold {
    pub(super) dir: PathBuf,
    pub(super) view: Option<SessionView>,
    elevated: bool,
    pub(super) reported: bool,
    pub(super) stopped: bool,
    pub(super) exit: Arc<Mutex<Option<u32>>>,
    pub(super) baseline: Baseline,
}

impl Hold {
    // Makes a held session for a game's recording with its exit slot and starting counts.
    pub(super) fn new(
        dir: &Path,
        view: Option<SessionView>,
        elevated: bool,
        exit: Option<u32>,
        baseline: Baseline,
    ) -> Self {
        let exit = Arc::new(Mutex::new(exit));
        Hold { dir: dir.to_path_buf(), view, elevated, reported: false, stopped: false, exit, baseline }
    }

    // Tells whether the held session belongs to another folder, was stopped or its helper ended.
    pub(super) fn is_stale(&self, dir: &Path) -> bool {
        self.dir != dir || self.stopped || self.exit.lock().is_some()
    }

    // Tells whether the session's helper still runs or its game is still being recorded.
    pub(super) fn live(&self) -> bool {
        self.exit.lock().is_none() || self.view.as_ref().is_some_and(|view| recording_into(view.shared(), &self.dir))
    }

    // Tells whether the session is still starting, unreported, unstopped and with its helper running.
    pub(super) fn starting(&self) -> bool {
        !self.reported && !self.stopped && self.exit.lock().is_none()
    }

    // Tells whether a stopped session's recorder is still loaded in the game.
    pub(super) fn left_in_game(&self) -> bool {
        self.stopped && self.view.as_ref().is_some_and(|view| recorder_loaded(view.shared(), &self.dir))
    }

    // Opens the shared memory an elevated helper made, once it records this game.
    pub(super) fn adopt_view(&mut self) {
        if self.view.is_some() || !self.elevated {
            return;
        }
        let Ok(view) = SessionView::open_read() else {
            return;
        };
        if recording_into(view.shared(), &self.dir) {
            self.view = Some(view);
        }
    }
}

pub(super) static HOLDS: LazyLock<Mutex<HashMap<String, Hold>>> = LazyLock::new(Default::default);

// Describes a file for the log with its path, size and age.
fn describe_file(path: &Path) -> String {
    let age = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map_or_else(|| "unknown age".to_string(), |d| format!("{} min old", d.as_secs() / 60));
    format!("{} ({} bytes, {age})", path.display(), file_len(path))
}

pub(super) enum Running {
    Elevated(process_utils::ProcessHandle),
    Plain(Child),
}

impl Running {
    // Waits up to the timeout for the helper to end and returns its exit code if it did.
    fn wait(&mut self, timeout: Duration) -> Option<u32> {
        match self {
            Running::Elevated(handle) => handle.wait(timeout),
            Running::Plain(child) => {
                std::thread::sleep(timeout);
                child.try_wait().ok().flatten().map(|status| status.code().unwrap_or(0) as u32)
            }
        }
    }

    // Ends a plain helper and tells whether it could, which an elevated one cannot.
    fn end(&mut self) -> bool {
        match self {
            Running::Elevated(_) => false,
            Running::Plain(child) => {
                let _ = child.kill();
                let _ = child.wait();
                true
            }
        }
    }
}

// Starts the recorder helper, elevated through a prompt or hidden and tied to the launcher.
fn start_helper(
    helper: &Path,
    args: &[String],
    workdir: &Path,
    elevate: bool,
) -> Result<Running, process_utils::SpawnError> {
    if elevate {
        return process_utils::spawn_tool_elevated_handle(helper, args, workdir).map(Running::Elevated);
    }
    Command::new(helper)
        .args(args)
        .current_dir(workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(process_utils::CREATE_NO_WINDOW)
        .spawn()
        .inspect(|child| process_utils::bind_to_launcher(child.as_raw_handle()))
        .map(Running::Plain)
        .map_err(|error| process_utils::SpawnError { declined: false, message: error.to_string() })
}

// Lets the held session with this exit slot pick up the helper's shared memory.
fn adopt_held_view(exit: &Arc<Mutex<Option<u32>>>) {
    if let Some(held) = HOLDS.lock().values_mut().find(|h| Arc::ptr_eq(&h.exit, exit)) {
        held.adopt_view();
    }
}

// Drops the held session with this exit slot once its report has been read.
pub(super) fn release_reported(exit: &Arc<Mutex<Option<u32>>>) {
    HOLDS.lock().retain(|_, held| !(Arc::ptr_eq(&held.exit, exit) && held.reported));
}

// Turns the helper's anti-cheat and unchecked exits into the report's own codes.
pub(super) fn kept_out_by_helper(code: u32) -> u32 {
    match code {
        EXIT_ANTI_CHEAT => NEW_ANTI_CHEAT,
        EXIT_UNCHECKED => UNCHECKED,
        code => code,
    }
}

// Watches the helper for up to a day, noting its exit and revoking the game on anti-cheat.
pub(super) fn watch_helper(
    game_id: String,
    mut running: Running,
    exit: Arc<Mutex<Option<u32>>>,
    anti_cheat: impl FnOnce(),
) {
    let started = Instant::now();
    while started.elapsed() < HELPER_WATCH_LIMIT {
        if *exit.lock() == Some(CANCELLED) && running.end() {
            log::info!("shaders: the recorder helper for {game_id} was ended because the game did not start");
            return;
        }
        let finished = running.wait(HELPER_WATCH_STEP);
        adopt_held_view(&exit);
        if let Some(code) = finished {
            *exit.lock() = Some(kept_out_by_helper(code));
            release_reported(&exit);
            let seconds = started.elapsed().as_secs();
            match code {
                0 => log::info!("shaders: the recorder helper for {game_id} finished after {seconds}s"),
                EXIT_STOPPED => log::info!("shaders: the recorder helper for {game_id} ended after {seconds}s: {}", explain_exit(code)),
                EXIT_ANTI_CHEAT => {
                    log::warn!(
                        "shaders: the recorder helper for {game_id} ended after {seconds}s: {}",
                        explain_exit(code)
                    );
                    anti_cheat();
                }
                _ => log::warn!("shaders: the recorder helper for {game_id} stopped after {seconds}s: {}", explain_exit(code)),
            }
            return;
        }
    }
}

// Drops a game's held session when it is stale.
pub(super) fn release_stale(game_id: &str, dir: &Path) {
    let mut holds = HOLDS.lock();
    if holds.get(game_id).is_some_and(|h| h.is_stale(dir)) {
        holds.remove(game_id);
    }
}

// Returns the exit slot of a reported helper still waiting for this game to start again.
pub(super) fn lingering(game_id: &str, dir: &Path) -> Option<Arc<Mutex<Option<u32>>>> {
    HOLDS.lock().get(game_id).filter(|h| h.reported && !h.is_stale(dir)).map(|h| Arc::clone(&h.exit))
}

// Ends a lingering helper before a new launch and tells whether the way is clear.
pub(super) fn end_lingering(game_id: &str, dir: &Path) -> bool {
    let Some(exit) = lingering(game_id, dir) else {
        return true;
    };
    if !with_stop_signal(game_id, Signal::raise) {
        return false;
    }
    let started = Instant::now();
    while exit.lock().is_none() {
        if started.elapsed() >= LINGER_END_WAIT {
            return false;
        }
        std::thread::sleep(LINGER_END_STEP);
    }
    release_stale(game_id, dir);
    log::info!("shaders: {game_id}'s last recorder helper was only waiting in case the game started itself again, so it was ended and a new one starts for this launch");
    true
}

// Lets a still-running helper attach to this launch, with fresh counts, when one is held.
pub(super) fn continue_session(game_id: &str, dir: &Path) -> bool {
    let mut holds = HOLDS.lock();
    let Some(held) = holds.get_mut(game_id).filter(|h| !h.is_stale(dir)) else {
        return false;
    };
    held.baseline = Baseline::now(dir);
    held.reported = false;
    true
}

// Creates the recorder's shared memory for a plain helper, resetting a stale one.
fn open_session(elevated: bool) -> Option<SessionView> {
    if elevated {
        return None;
    }
    match SessionView::create_for_user() {
        Ok(view) => {
            let session = view.shared();
            if !view.created && !(session.is_valid() && game_alive(session)) {
                session.initialize();
            }
            Some(view)
        }
        Err(code) => {
            log::warn!("shaders: could not set up the recorder's shared memory (error {code}), so its progress will not show");
            None
        }
    }
}

// Opens the recorder's shared memory if it exists, read-only when writing is refused.
pub(super) fn open_existing() -> Option<SessionView> {
    SessionView::open().or_else(|_| SessionView::open_read()).ok()
}

// Returns the path another live game is being recorded into, or none.
pub(super) fn elsewhere(session: &Session, dir: &Path) -> Option<String> {
    let path = session.path()?;
    let theirs = !records_into(Some(&path), dir, final_recording);
    (session.is_valid() && game_alive(session) && theirs).then_some(path)
}

// Returns the anti-cheat files accepted for the game, or why it is kept out this launch.
fn kept_out(game_id: &str, dir: &Path, root: &Path, modded: bool) -> Result<BTreeSet<String>, (u32, &'static str)> {
    if modded {
        log::info!("shaders: mods are on for this launch of {game_id}, so it isn't recorded and no mod shader reaches its recording");
        return Err((MODDED, MODS_ON));
    }
    markers::accepted(game_id, dir, root).ok_or_else(|| {
        log::info!("shaders: {game_id} isn't recorded this time, because its folder could not be checked for anti-cheat files");
        (UNCHECKED, UNCHECKED_REASON)
    })
}

// Returns a running game whose stopped recorder is still loaded in it, other than this one.
fn left_in_other_game(app: &App, game_id: &str) -> Option<String> {
    let left: Vec<String> = HOLDS
        .lock()
        .iter()
        .filter(|(id, held)| id.as_str() != game_id && held.left_in_game())
        .map(|(id, _)| id.clone())
        .collect();
    let game = &app.backend().game;
    left.into_iter().find(|id| game.is_game_active_id(id))
}

// Gets the recorder ready for a game launch without blocking the caller.
pub async fn prepare(app: &App, game_id: &str, dir: &Path, root: &Path, modded: bool) {
    let (app, game_id, dir, root) = (app.clone(), game_id.to_string(), dir.to_path_buf(), root.to_path_buf());
    let _ = host::spawn_blocking(move || prepare_now(&app, &game_id, &dir, &root, modded)).await;
}

// Starts the recorder helper for a launch, or holds a session saying why it was kept out.
fn prepare_now(app: &App, game_id: &str, dir: &Path, root: &Path, modded: bool) {
    release_stale(game_id, dir);
    log_verdict(app, game_id);
    if !enabled(app, game_id) {
        return;
    }
    let accepted = match kept_out(game_id, dir, root, modded) {
        Ok(accepted) => accepted,
        Err((code, reason)) => {
            stop(app, game_id, reason);
            HOLDS.lock().insert(game_id.to_string(), Hold::new(dir, None, false, Some(code), Baseline::now(dir)));
            return;
        }
    };
    if !end_lingering(game_id, dir) {
        log::warn!("shaders: {game_id}'s last recorder helper did not end in time, so this launch isn't recorded");
        return;
    }
    let profile = game_profiles::profile(game_id);
    let (Some(helper), Some(dll)) = (fs_util::resource(HELPER), fs_util::resource(DLL_NAME)) else {
        log::warn!("shaders: the recorder is missing from this install (antivirus may have removed it), so {game_id} isn't recorded");
        HOLDS.lock().insert(game_id.to_string(), Hold::new(dir, None, false, Some(MISSING), Baseline::now(dir)));
        return;
    };
    if let Some(other) = SessionView::open_read().ok().and_then(|view| elsewhere(view.shared(), dir)) {
        log::info!("shaders: another game is being recorded into {other}, so {game_id} isn't recorded this time and no helper starts");
        HOLDS.lock().insert(game_id.to_string(), Hold::new(dir, None, false, Some(BUSY), Baseline::now(dir)));
        return;
    }
    if let Some(other) = left_in_other_game(app, game_id) {
        log::info!("shaders: {other}'s stopped recorder is still in its game, so {game_id} isn't recorded this time and no helper starts");
        HOLDS.lock().insert(game_id.to_string(), Hold::new(dir, None, false, Some(BUSY), Baseline::now(dir)));
        return;
    }
    let marked = mark_session(app, game_id, dir, root, profile);
    offer_reach(app, dir);
    if continue_session(game_id, dir) {
        match marked {
            Ok(_) => log::info!("shaders: the recorder helper for {game_id} is still running, so it will attach to this launch"),
            Err(e) => {
                UNMARKED.lock().insert(game_id.to_string());
                log::warn!("shaders: could not mark the start of {game_id}'s recording ({e}) while its recorder helper still waits to attach, so nothing of {game_id} is shared until Peebify starts again");
            }
        }
        return;
    }
    let layered = match marked {
        Ok(layered) => layered,
        Err(e) => {
            log::warn!("shaders: could not mark the start of {game_id}'s recording ({e}), so it isn't recorded this time");
            return;
        }
    };
    let _ = std::fs::create_dir_all(dir);
    log::info!("shaders: recorder helper {}, dll {}", describe_file(&helper), describe_file(&dll));
    if !with_stop_signal(game_id, Signal::reset) {
        log::warn!("shaders: {game_id}'s recorder can only be stopped through shared memory");
    }
    let out = final_recording(&recording_path(dir));
    if out != recording_path(dir) {
        log::info!("shaders: {game_id}'s recorder is given {}, the final path of its recording", out.display());
    }
    let mut args = vec![
        "--attach".to_string(),
        game_profiles::client_process_name(profile).to_string(),
        "--root".to_string(),
        process_utils::resolve_subst(root).to_string_lossy().to_string(),
        "--out".to_string(),
        out.to_string_lossy().to_string(),
        "--api".to_string(),
        recorder_api(&api::profile_api(app, game_id, profile)).to_string(),
        "--limit-mb".to_string(),
        status::record_limit_mb(app).to_string(),
        "--stop-event".to_string(),
        stop_signal_name(game_id),
        "--accepted".to_string(),
        accepted.into_iter().collect::<Vec<_>>().join(","),
    ];
    args.extend(window_args(profile));
    let card = app.backend().shaders.gpu();
    if card.as_ref().is_some_and(|gpu| saves_layouts(gpu.caps())) {
        args.push("--layouts".to_string());
    }
    if !layered && card.as_ref().is_some_and(d3dscache::on_d3dscache) {
        args.push("--reuse".to_string());
    }
    if let Some(profile) = std::env::var("USERPROFILE").ok().filter(|profile| !profile.trim().is_empty()) {
        args.extend(["--profile".to_string(), profile]);
    }
    drop(HOLDS.lock().remove(game_id));
    let elevate = needs_admin(profile);
    let elevated = helper_elevated(profile);
    let held = Hold::new(dir, open_session(elevated), elevated, None, Baseline::now(dir));
    let exit = Arc::clone(&held.exit);
    HOLDS.lock().insert(game_id.to_string(), held);
    recheck_while_live(app, game_id, &exit, card.map(|gpu| gpu.vendor));
    let (app, game_id, fallback) = (app.clone(), game_id.to_string(), dir.to_path_buf());
    host::spawn_blocking(move || {
        if *exit.lock() == Some(CANCELLED) {
            log::info!("shaders: {game_id} did not start, so its recorder helper isn't started");
            return;
        }
        let workdir = helper.parent().unwrap_or(&fallback).to_path_buf();
        match start_helper(&helper, &args, &workdir, elevate) {
            Ok(running) => {
                log::info!(
                    "shaders: the recorder helper started for {game_id}{}",
                    if elevate { " (as administrator)" } else { "" }
                );
                let name = format!("shader-recorder-{game_id}");
                let revoked = game_id.clone();
                let anti_cheat = move || markers::revoke(&app, &revoked, "named in recorder-helper.log");
                let _ = std::thread::Builder::new()
                    .name(name)
                    .spawn(move || watch_helper(game_id, running, exit, anti_cheat));
            }
            Err(error) if error.declined => {
                log::info!("shaders: the recorder's permission prompt for {game_id} was declined");
                *exit.lock() = Some(DECLINED);
            }
            Err(error) => {
                log::warn!("shaders: could not start the recorder for {game_id}: {}", error.message);
                *exit.lock() = Some(NOT_STARTED);
            }
        }
    });
}
