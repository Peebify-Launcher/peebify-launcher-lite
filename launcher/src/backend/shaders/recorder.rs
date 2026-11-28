// ------------ Shader Recorder ------------
// The per-game, opt-in recorder: a helper hooks a small DLL into the game as it starts, which saves its Direct3D 11
// shaders and Direct3D 12 pipelines and root signatures to a recording in Peebify's data folder, never the game's.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::Mutex;
use peebify_helpers::common::process::{alive_since, is_elevated};
use peebify_helpers::common::section::Signal;
use peebify_helpers::shaders::helper_log::{DLL_LOG_NAME, DLL_LOG_OLDER, LOG_NAME};
use peebify_helpers::shaders::pack::{version_label, SESSION_LAYERS, SESSION_OTHER_GPU};
use peebify_helpers::shaders::session::{
    Session, SessionView, CREATES_NAME, STAGE_HOOKED, STAGE_NONE, STATUS_ATTACHED, STATUS_FAILED, STATUS_INJECTING,
    STATUS_RECORDING, STATUS_STOPPED, STOP_EVENT,
};
use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use crate::backend::{library::game_profiles, mods, system::{fs_util, process_utils}};
use super::gpu::{Caps, Vendor};
use super::policy::Policy;
use super::report::{
    build_report, facts_for, file_len, recorded_payload, recorder_missed, skip_sentence, snapshot, Baseline, CANCELLED,
    LEFT_RUNNING,
};
use super::verdict::judge_reach;
use super::{api, cloud, library, stage, status};

mod sessions;
pub use sessions::prepare;
use sessions::{open_existing, Hold, HOLDS};

pub(in crate::backend) const HELPER: &str = "peebify-shader-rec.exe";
const HELPER_WATCH_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);
const HELPER_WATCH_STEP: Duration = Duration::from_secs(2);
const RECHECK_EVERY: Duration = Duration::from_secs(2 * 60);
const LINGER_END_WAIT: Duration = Duration::from_secs(5);
const LINGER_END_STEP: Duration = Duration::from_millis(100);
pub(super) const RECORDED_EVENT: &str = "shader-recorded";
pub(super) const RECORD_SETTLE: Duration = Duration::from_millis(1500);

// Returns why a game cannot be recorded on this PC right now, or none when it can.
pub fn record_block(app: &App, game_id: &str) -> Option<&'static str> {
    let state = app.backend();
    let profile = game_profiles::profile(game_id);
    block_of(
        game_profiles::shader_profile(profile).is_some(),
        &api::profile_api(app, game_id, profile),
        state.shaders.gpu().map(|g| g.caps()),
        state.policy.shader_recorder(game_id),
    )
}

// Picks the block reason: not DirectX, a card that cannot record, or blocked by the server.
fn block_of(shaders: bool, api: &str, caps: Option<Caps>, allowed: bool) -> Option<&'static str> {
    if !shaders || !api::is_directx(api) {
        Some("notDirectX")
    } else if !caps.is_some_and(|caps| caps.record) {
        Some("gpu")
    } else if !allowed {
        Some("blocked")
    } else {
        None
    }
}

// Tells whether the user turned recording on for the game.
pub(super) fn opted_in(app: &App, game_id: &str) -> bool {
    app.backend().config.get(&format!("games.{game_id}.shaderRecord")) == Value::Bool(true)
}

// Tells whether the game is opted in and nothing blocks recording it.
pub fn enabled(app: &App, game_id: &str) -> bool {
    opted_in(app, game_id) && record_block(app, game_id).is_none()
}

// Returns where the game's recording is kept in its shader folder.
pub fn recording_path(dir: &Path) -> PathBuf {
    dir.join(library::RECORDING_FILE)
}

// Tells whether a session's published path is this game's recording, as written or resolved.
fn records_into(published: Option<&str>, dir: &Path, resolve: impl Fn(&Path) -> PathBuf) -> bool {
    let out = recording_path(dir);
    published.is_some_and(|path| path == out.to_string_lossy() || path == resolve(&out).to_string_lossy())
}

// Gives the recording's real final path, with links and drive substitutes resolved.
fn final_recording(out: &Path) -> PathBuf {
    let real = out.parent().and_then(|dir| std::fs::canonicalize(dir).ok());
    match (real, out.file_name()) {
        (Some(dir), Some(name)) => PathBuf::from(fs_util::plain_path(&dir)).join(name),
        _ => process_utils::subst_target(out),
    }
}

// Tells whether the game's profile needs the recorder helper run as administrator.
fn needs_admin(profile: &Value) -> bool {
    game_profiles::shader_profile(profile).is_some_and(|shaders| shaders.admin)
}

// Tells whether the helper runs elevated, either asked for by the profile or inherited.
fn helper_elevated(profile: &Value) -> bool {
    needs_admin(profile) || is_elevated()
}

// Tells whether the recorder should also save the game's vertex input layouts on this card.
fn saves_layouts(caps: Caps) -> bool {
    caps.record && caps.vs_needs_layouts
}

// Gives the API the recorder watches, Direct3D 12 for dx12 games and Direct3D 11 for the rest.
fn recorder_api(api: &str) -> &'static str {
    if api == "dx12" {
        "dx12"
    } else {
        "dx11"
    }
}

// Gives the helper's window class argument from the game's engine, or nothing without a profile.
fn window_args(profile: &Value) -> Vec<String> {
    match game_profiles::shader_profile(profile) {
        Some(shaders) => vec!["--window".to_string(), shaders.engine.window_class().to_string()],
        None => Vec::new(),
    }
}

// ------------ The Saved Recorder Verdict ------------
// The server's two recorder switches, saved so a blocked game stays blocked before the first policy fetch and offline;
// an unreadable file means blocked, and only a launcher that never saved one starts with the recorder allowed.
const VERDICT_FILE: &str = "recorder-verdict.json";

struct Kept {
    source: &'static str,
    saved: Option<(PathBuf, Value)>,
}

static VERDICT: Mutex<Kept> = Mutex::new(Kept { source: "default", saved: None });

#[derive(Debug, PartialEq)]
enum Saved {
    Missing,
    Verdict(Value),
    Malformed,
}

// Builds the saved verdict from the recorder switch and the blocked game list.
fn verdict_json(allowed: bool, blocked: Vec<&str>) -> Value {
    json!({ "features": { "shaderRecorder": allowed }, "shaders": { "recorderBlocked": blocked } })
}

// Takes the recorder switches out of a policy, allowing recording when they are missing.
fn verdict_of(policy: &Value) -> Value {
    let allowed = policy.pointer("/features/shaderRecorder").and_then(Value::as_bool).unwrap_or(true);
    let blocked = policy
        .pointer("/shaders/recorderBlocked")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    verdict_json(allowed, blocked)
}

// Reads a saved verdict back, or none when any part is missing or malformed.
fn parse_verdict(value: &Value) -> Option<Value> {
    let allowed = value.pointer("/features/shaderRecorder")?.as_bool()?;
    let blocked = value.pointer("/shaders/recorderBlocked")?.as_array()?;
    let ids: Option<Vec<&str>> = blocked.iter().map(Value::as_str).collect();
    Some(verdict_json(allowed, ids?))
}

// Reads the saved verdict file as missing, a verdict or malformed.
fn read_verdict(path: &Path) -> Saved {
    match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Saved::Missing,
        Err(_) => Saved::Malformed,
        Ok(bytes) => serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| parse_verdict(&value))
            .map_or(Saved::Malformed, Saved::Verdict),
    }
}

// Applies the saved verdict before the policy loads, keeping the recorder off if it is unreadable.
pub fn seed_verdict(policy: &Policy, user_data: &Path) {
    let path = user_data.join(VERDICT_FILE);
    let mut kept = VERDICT.lock();
    match read_verdict(&path) {
        Saved::Missing => {
            log::info!("shaders: no recorder verdict was saved yet, so the recorder is allowed until the policy loads");
            *kept = Kept { source: "default", saved: None };
        }
        Saved::Verdict(verdict) => {
            log::info!("shaders: until the policy loads, the recorder follows the saved verdict {verdict}");
            policy.adopt(verdict.clone());
            *kept = Kept { source: "saved", saved: Some((path, verdict)) };
        }
        Saved::Malformed => {
            log::warn!("shaders: {} can't be read, so the recorder stays off until the policy loads", path.display());
            policy.adopt(verdict_json(false, Vec::new()));
            *kept = Kept { source: "unreadable saved", saved: None };
        }
    }
}

// Saves the live policy's recorder verdict when it differs from the one already saved.
pub fn save_verdict(user_data: &Path, policy: &Value) {
    let path = user_data.join(VERDICT_FILE);
    let verdict = verdict_of(policy);
    let mut kept = VERDICT.lock();
    kept.source = "live";
    if kept.saved.as_ref().is_some_and(|(at, saved)| *at == path && *saved == verdict) {
        return;
    }
    match fs_util::write_atomic(&path, verdict.to_string().as_bytes()) {
        Ok(()) => {
            log::info!("shaders: saved the live recorder verdict {verdict}");
            kept.saved = Some((path, verdict));
        }
        Err(e) => log::warn!("shaders: could not save the recorder verdict: {e}"),
    }
}

// Logs whether the current verdict allows recording an opted-in game, and where it came from.
fn log_verdict(app: &App, game_id: &str) {
    if !opted_in(app, game_id) {
        return;
    }
    let verdict = if app.backend().policy.shader_recorder(game_id) { "allows" } else { "blocks" };
    log::info!("shaders: the {} recorder verdict {verdict} recording {game_id}", VERDICT.lock().source);
}

// ------------ Stopping A Recording ------------
// Every opt-out or block raises the game's stop signal and writes the stop to shared memory where it may; a hooked
// recorder stays, saving nothing. Opt-in, policy and card are checked every 2 minutes.
pub(in crate::backend) const TURNED_OFF: &str = "recording was turned off for it";
const BLOCKED: &str = "peebify.net no longer allows recording it";
const NO_CARD: &str = "this graphics card can no longer record it";
const MODS_ON: &str = "mods are on for this launch";
const UNCHECKED_REASON: &str = "its folder could not be checked for anti-cheat files";
pub(super) const NEW_ANTI_CHEAT_REASON: &str = "anti-cheat files appeared in its folder since recording was turned on";

static STOPS: LazyLock<Mutex<HashMap<String, Signal>>> = LazyLock::new(Default::default);

// Gives the name of the game's recorder stop signal.
fn stop_signal_name(game_id: &str) -> String {
    format!("{STOP_EVENT}.{game_id}")
}

// Runs an action on the game's stop signal, making it first, and tells whether it exists.
fn with_stop_signal(game_id: &str, act: impl FnOnce(&Signal)) -> bool {
    let mut stops = STOPS.lock();
    let signal = match stops.entry(game_id.to_string()) {
        Entry::Occupied(made) => made.into_mut(),
        Entry::Vacant(slot) => match Signal::manual(&stop_signal_name(game_id)) {
            Ok(signal) => slot.insert(signal),
            Err(code) => {
                log::warn!("shaders: the stop signal for {game_id}'s recorder could not be made (error {code})");
                return false;
            }
        },
    };
    act(signal);
    true
}

// Writes a stop request to shared memory when it is ours and records this game.
fn write_stop(view: &SessionView, dir: &Path) -> bool {
    let session = view.shared();
    let ours = !view.read_only && recording_into(session, dir);
    if ours {
        session.request_stop();
    }
    ours
}

// Stops recording a game through its stop signal and shared memory, logging why and how.
pub fn stop(app: &App, game_id: &str, reason: &str) {
    let wrote = {
        let mut holds = HOLDS.lock();
        match holds.get_mut(game_id) {
            Some(held) if held.stopped || !held.live() => return,
            Some(held) => {
                held.stopped = true;
                held.view.as_ref().is_some_and(|view| write_stop(view, &held.dir))
            }
            None => {
                let dir = status::game_dir(app, game_id);
                let Some(view) = open_existing().filter(|view| recording_into(view.shared(), &dir)) else {
                    return;
                };
                write_stop(&view, &dir)
            }
        }
    };
    let raised = with_stop_signal(game_id, Signal::raise);
    let how = match (raised, wrote) {
        (true, true) => "its stop signal is raised and the stop is in shared memory",
        (true, false) => "its stop signal is raised",
        (false, true) => "the stop is in shared memory",
        (false, false) => "its recorder can't be reached",
    };
    log::info!(
        "shaders: recording {game_id} stops because {reason}: {how}. Anything already hooked stays in the game until it \
         closes but records nothing more"
    );
}

// Calls off the recorder for a game that did not start, raising its stop signal.
pub fn cancel(game_id: &str) {
    let Some(held) = HOLDS.lock().remove(game_id) else {
        return;
    };
    if !called_off(&held.exit) {
        return;
    }
    let unsignalled = if with_stop_signal(game_id, Signal::raise) {
        ""
    } else {
        ", though its stop signal can't be raised, so a helper running as administrator waits until it gives up"
    };
    log::info!("shaders: {game_id} did not start, so its recorder is called off{unsignalled}");
}

// Marks a helper as cancelled unless it already ended, and tells whether it did.
fn called_off(exit: &Mutex<Option<u32>>) -> bool {
    let mut exit = exit.lock();
    if exit.is_some() {
        return false;
    }
    *exit = Some(CANCELLED);
    true
}

// Stops recording every live game the new policy no longer allows.
pub fn policy_changed(app: &App) {
    let state = app.backend();
    for game_id in revoked(live_games(), &state.policy) {
        stop(app, &game_id, BLOCKED);
    }
}

// Lists the games whose recording is live and not stopped.
fn live_games() -> Vec<String> {
    HOLDS.lock().iter().filter(|(_, held)| !held.stopped && held.live()).map(|(id, _)| id.clone()).collect()
}

// Keeps the games the policy no longer lets the recorder record.
fn revoked(games: Vec<String>, policy: &Policy) -> Vec<String> {
    games.into_iter().filter(|id| !policy.shader_recorder(id)).collect()
}

// Gives why recording must stop: turned off, blocked, or a card that can no longer record.
fn refusal(
    opted_in: bool,
    allowed: bool,
    card: Option<(Vendor, Caps)>,
    started: Option<Vendor>,
) -> Option<&'static str> {
    let changed = |vendor| started.is_some_and(|was| was != vendor);
    if !opted_in {
        Some(TURNED_OFF)
    } else if !allowed {
        Some(BLOCKED)
    } else if card.is_some_and(|(vendor, caps)| !caps.record || changed(vendor)) {
        Some(NO_CARD)
    } else {
        None
    }
}

// Checks the game's opt-in, policy and optionally the card now, giving why recording must stop.
fn refusal_now(app: &App, game_id: &str, with_card: bool, started: Option<Vendor>) -> Option<&'static str> {
    let state = app.backend();
    let card = with_card.then(|| state.shaders.gpu().map(|gpu| (gpu.vendor, gpu.caps()))).flatten();
    refusal(opted_in(app, game_id), state.policy.shader_recorder(game_id), card, started)
}

// Tells whether this helper's session is still held, live and not stopped.
fn watched(game_id: &str, exit: &Arc<Mutex<Option<u32>>>) -> bool {
    HOLDS.lock().get(game_id).is_some_and(|held| Arc::ptr_eq(&held.exit, exit) && !held.stopped && held.live())
}

// Checks every two minutes while the recording is live and stops it once it may no longer go on.
fn recheck_while_live(app: &App, game_id: &str, exit: &Arc<Mutex<Option<u32>>>, started: Option<Vendor>) {
    let (app, game_id, exit) = (app.clone(), game_id.to_string(), Arc::clone(exit));
    host::spawn(async move {
        loop {
            tokio::time::sleep(RECHECK_EVERY).await;
            if !watched(&game_id, &exit) {
                return;
            }
            if let Some(reason) = refusal_now(&app, &game_id, true, started) {
                stop(&app, &game_id, reason);
                return;
            }
        }
    });
}

// ------------ A Session Left By An Earlier Launcher ------------
// After a crash, a helper the earlier launcher started may still record: at start a live session recording one of its
// games is taken as that game's own and stopped at once if it may no longer record. Nothing is started again.

// Finds which of the games a live session left by an earlier launcher records into.
fn leftover<'a>(session: &Session, games: impl IntoIterator<Item = (&'a str, PathBuf)>) -> Option<(&'a str, PathBuf)> {
    if !session.is_valid() || !game_alive(session) {
        return None;
    }
    let path = session.path();
    games.into_iter().find(|(_, dir)| records_into(path.as_deref(), dir, final_recording))
}

// Takes over a recording left running by an earlier launcher, stopping it if it may no longer record.
pub fn adopt_leftover(app: &App) {
    let Some(view) = open_existing() else {
        return;
    };
    let games = game_profiles::shader_game_ids().map(|id| (id, status::game_dir(app, id)));
    let Some((game_id, dir)) = leftover(view.shared(), games) else {
        let session = view.shared();
        match session.path().filter(|_| session.is_valid() && game_alive(session)) {
            Some(path) => log::info!("shaders: a recorder left by an earlier Peebify records into {path}, which is none of this launcher's games, so it is left alone"),
            None => log::debug!("shaders: the recorder's shared memory is still open, but no game is being recorded"),
        }
        return;
    };
    let (pid, _) = view.shared().game();
    log::info!("shaders: {game_id}'s recorder (game pid {pid}) was left running by an earlier Peebify, so its session is taken over");
    let elevated = view.read_only;
    let held = Hold::new(&dir, Some(view), elevated, Some(LEFT_RUNNING), Baseline::unknown());
    let exit = Arc::clone(&held.exit);
    HOLDS.lock().insert(game_id.to_string(), held);
    app.backend().shaders.inner.lock().recording.insert(game_id.to_string());
    match refusal_now(app, game_id, false, None) {
        Some(reason) => stop(app, game_id, reason),
        None => {
            log::info!("shaders: {game_id} may still be recorded, so its recording goes on and is checked again every two minutes");
            recheck_while_live(app, game_id, &exit, None);
        }
    }
}

// ------------ Session Marks ------------
// Before each recorded launch the recording gets a mark: the installed version, whether mods, a proxy DLL or ReShade sit
// in the game (never shared) and whether the card isn't NVIDIA's (only AMD's input layouts are shared).
const LAYER_FILES: [&str; 5] = ["dxgi.dll", "d3d11.dll", "d3d12.dll", "dinput8.dll", "ReShade.ini"];

static UNMARKED: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Default::default);

// Tells whether marking the game's recording start failed, so nothing of it is shared.
pub fn unmarked(game_id: &str) -> bool {
    UNMARKED.lock().contains(game_id)
}

// Tells whether a proxy DLL or ReShade sits beside any of the game's executables.
fn layers_beside(dirs: &[PathBuf]) -> bool {
    dirs.iter().any(|dir| LAYER_FILES.iter().any(|name| dir.join(name).is_file()))
}

// Builds the session mark's flags for mods or layers and for a card that is not NVIDIA's.
fn session_flags(modded: bool, vendor: Option<Vendor>) -> u8 {
    let layers = if modded { SESSION_LAYERS } else { 0 };
    let other = if vendor == Some(Vendor::Nvidia) { 0 } else { SESSION_OTHER_GPU };
    layers | other
}

// Marks the recording's start with version and flags and tells whether mods or layers are in.
fn mark_session(app: &App, game_id: &str, dir: &Path, root: &Path, profile: &Value) -> std::io::Result<bool> {
    let mut dirs: Vec<PathBuf> = stage::client_exe(root, profile)
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .into_iter()
        .collect();
    if let Some(launch) = game_profiles::launch_executable_path(root, profile).parent() {
        if !dirs.iter().any(|d| d == launch) {
            dirs.push(launch.to_path_buf());
        }
    }
    let modded = mods::active_for(app, game_id, profile) || layers_beside(&dirs);
    if modded {
        log::info!("shaders: {game_id} starts with mods or a graphics layer, so what is recorded this time stays on this PC");
    }
    let flags = session_flags(modded, app.backend().shaders.gpu().map(|g| g.vendor));
    let version = cloud::game_version(app, game_id);
    let label = version.as_deref().and_then(version_label).unwrap_or_default();
    if label.is_empty() {
        log::info!("shaders: the installed version of {game_id} can't be read, so what is recorded this time stays on this PC");
    }
    if !library::Library::mark_session(dir, label, flags)? {
        log::warn!("shaders: {game_id}'s recording can't be read, so the recorder starts a new one and this session stays on this PC");
    }
    Ok(modded)
}

// ------------ Live Status ------------
// A live total is the recording's count at launch plus this session's entries, the game alive while its pid keeps its
// creation time; the phase runs from waiting to attaching, attached, recording, full, failed or stopped.
static ADOPTED: Mutex<Option<(PathBuf, u32, usize)>> = Mutex::new(None);

// Tells whether the recorded game is still running, matched by pid and creation time.
fn game_alive(session: &Session) -> bool {
    let (pid, created) = session.game();
    alive_since(pid, created)
}

// Tells whether a valid session with a live game records into this game's recording.
fn recording_into(session: &Session, dir: &Path) -> bool {
    session.is_valid() && game_alive(session) && records_into(session.path().as_deref(), dir, final_recording)
}

// Gives the phase the page shows for a recorder status, full when the recording hit its limit.
fn phase(status: u32, full: bool) -> &'static str {
    match status {
        STATUS_INJECTING => "attaching",
        STATUS_ATTACHED | STATUS_RECORDING if full => "full",
        STATUS_ATTACHED => "attached",
        STATUS_RECORDING => "recording",
        STATUS_FAILED => "failed",
        STATUS_STOPPED => "stopped",
        _ => "waiting",
    }
}

// Tells whether the recording file has reached the session's size limit.
fn at_limit(session: &Session, dir: &Path) -> bool {
    let limit = u64::from(session.limit_mb.load(Ordering::Relaxed)) << 20;
    limit > 0 && file_len(&recording_path(dir)) >= limit
}

// Builds the live status the page shows, or null when nothing is live and no failure is kept.
fn status_value(
    session: &Session,
    live: bool,
    show_kept_failure: bool,
    full: impl FnOnce() -> bool,
    total: impl FnOnce(usize) -> usize,
    shaders: impl FnOnce() -> usize,
) -> Value {
    let status = session.status.load(Ordering::Acquire);
    if !live && !(show_kept_failure && status == STATUS_FAILED) {
        return Value::Null;
    }
    let new = if live { session.recorded.load(Ordering::Relaxed) as usize } else { 0 };
    json!({
        "phase": phase(status, live && full()),
        "hooked": session.dll_stage.load(Ordering::Acquire) >= STAGE_HOOKED,
        "total": if live { total(new) } else { shaders() },
        "newShaders": new,
    })
}

// Builds the waiting status shown while a helper is starting.
fn waiting_value(total: usize) -> Value {
    json!({ "phase": "waiting", "hooked": false, "total": total, "newShaders": 0 })
}

// Returns the shader count before a taken-over session, worked out once per game process.
fn adopted_baseline(dir: &Path, pid: u32, new: usize, shaders: impl FnOnce() -> usize) -> usize {
    let mut kept = ADOPTED.lock();
    match kept.as_ref() {
        Some((at, id, before)) if at == dir && *id == pid => *before,
        _ => {
            let before = shaders().saturating_sub(new);
            *kept = Some((dir.to_path_buf(), pid, before));
            before
        }
    }
}

// Opens the recorder's shared memory read-only, or none.
pub fn session_view() -> Option<SessionView> {
    SessionView::open_read().ok()
}

// Returns the game's live recorder status, or waiting while its helper starts, else null.
pub fn live_status(dir: &Path, opened_view: Option<&SessionView>) -> Value {
    let mut holds = HOLDS.lock();
    let held = holds.values_mut().find(|h| h.dir == dir);
    let unreported = held.as_ref().is_some_and(|h| !h.reported);
    let starting = held.as_ref().is_some_and(|h| h.starting());
    let (held_view, before) = match held {
        Some(held) => {
            held.adopt_view();
            (held.view.as_ref(), held.baseline.shaders)
        }
        None => (None, None),
    };
    let status = match held_view.or(opened_view) {
        Some(view) => session_status(view.shared(), dir, held_view.is_some() && unreported, before),
        None => Value::Null,
    };
    match status {
        Value::Null if starting => waiting_value(before.unwrap_or_else(|| recorded_shaders(dir))),
        status => status,
    }
}

// Tells whether the game's stopped recorder is still loaded in it.
pub fn left_in_game(dir: &Path) -> bool {
    HOLDS.lock().values().find(|h| h.dir == dir).is_some_and(Hold::left_in_game)
}

// Tells whether the session's recorder DLL has loaded into this game.
fn recorder_loaded(session: &Session, dir: &Path) -> bool {
    session.is_valid() && belongs(session, dir) && session.dll_stage.load(Ordering::Acquire) > STAGE_NONE
}

// Counts the shaders in the game's recording.
fn recorded_shaders(dir: &Path) -> usize {
    library::Library::pack_shaders(dir, library::RECORDING_FILE)
}

// Builds the live status from a session recording this game, or null when it is not.
fn session_status(session: &Session, dir: &Path, show_kept_failure: bool, before: Option<usize>) -> Value {
    let own_failure = show_kept_failure && session.status.load(Ordering::Acquire) == STATUS_FAILED;
    if !session.is_valid() || (!own_failure && !records_into(session.path().as_deref(), dir, final_recording)) {
        return Value::Null;
    }
    let shaders = || recorded_shaders(dir);
    let (pid, _) = session.game();
    let total = |new| before.unwrap_or_else(|| adopted_baseline(dir, pid, new, shaders)) + new;
    status_value(session, game_alive(session), show_kept_failure, || at_limit(session, dir), total, shaders)
}

// ------------ The Report ------------
// A held session reads its own shared memory, or the one its helper finished; a session another game's helper took over
// is not read. The report itself is built in report.rs.

// Tells whether a session records this game, counting one with no path yet as its own.
fn belongs(session: &Session, dir: &Path) -> bool {
    session.path().is_none_or(|path| records_into(Some(&path), dir, final_recording))
}

// Builds the report of the game's last session and forgets the held session once its helper ended.
pub fn session_report(dir: &Path) -> Value {
    let mut holds = HOLDS.lock();
    if let Some((game_id, held)) = holds.iter_mut().find(|(_, h)| h.dir == dir) {
        held.adopt_view();
        let shared = held.view.as_ref().map(SessionView::shared);
        let snapshot = shared.filter(|s| s.is_valid() && belongs(s, dir)).map(snapshot);
        let exit = *held.exit.lock();
        let report = build_report(&facts_for(dir, snapshot, exit, held.baseline));
        if exit.is_some() {
            let game_id = game_id.clone();
            holds.remove(&game_id);
        } else {
            held.reported = true;
        }
        return report;
    }
    drop(holds);
    let session = SessionView::open_read().ok();
    let snapshot = session
        .as_ref()
        .filter(|v| {
            v.shared().is_valid() && records_into(v.shared().path().as_deref(), dir, final_recording)
        })
        .map(|v| snapshot(v.shared()));
    build_report(&facts_for(dir, snapshot, None, Baseline::unknown()))
}

// Reads the report once a recorded game closes, logs it, tells the page and judges sharing.
pub(super) fn report_after_session(app: &App, game_id: &str) {
    let (app, id) = (app.clone(), game_id.to_string());
    host::spawn(async move {
        tokio::time::sleep(RECORD_SETTLE).await;
        let dir = status::game_dir(&app, &id);
        let read = dir.clone();
        let Ok(report) = host::spawn_blocking(move || session_report(&read)).await else {
            return;
        };
        let api = recorder_api(&api::profile_api(&app, &id, game_profiles::profile(&id)));
        let payload = recorded_payload(&id, &report, Some(api));
        log::info!(
            "shaders: {id} was recorded ({}): {} new shaders, {} in all, recorder {}{}",
            payload["status"].as_str().unwrap_or_default(),
            payload["added"],
            payload["total"],
            if payload["attached"] == Value::Bool(true) { "attached" } else { "did not attach" },
            payload["error"].as_str().map(|e| format!(" ({e})")).unwrap_or_default()
        );
        if let Some(line) = skip_sentence(&report) {
            log::info!("shaders: {id}: {line}");
        }
        if let Some(missed) = recorder_missed(&payload) {
            let noted = dir.clone();
            let save = move || status::update_state(&noted, |state| state.recorder_missed = missed);
            let _ = host::spawn_blocking(save).await;
        }
        let _ = app.emit(RECORDED_EVENT, payload);
        let _ = host::spawn_blocking(move || judge_reach(&app, &id, &dir)).await;
    });
}

// Deletes the game's recording, its kept-aside copy and the recorder's logs.
pub fn delete_recording(dir: &Path) {
    let names = [
        library::RECORDING_FILE,
        library::RECORDING_ASIDE_FILE,
        DLL_LOG_NAME,
        DLL_LOG_OLDER,
        LOG_NAME,
        CREATES_NAME,
    ];
    for name in names {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

#[cfg(test)]
pub(super) mod tests;
