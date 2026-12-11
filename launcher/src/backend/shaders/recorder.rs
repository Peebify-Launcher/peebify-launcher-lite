// ------------ Shader Recorder ------------
// The per-game, opt-in recorder: a helper hooks a small DLL into the game as it starts, which saves its Direct3D 11
// shaders and Direct3D 12 pipelines and root signatures to a recording in Peebify's data folder, never the game's.

use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::Ordering;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use peebify_helpers::common::process::{alive_since, is_elevated};
use peebify_helpers::common::section::Signal;
use peebify_helpers::shaders::helper_log::{
    failure_of, message_of, DLL_LOG_KEPT, DLL_LOG_MARK, DLL_LOG_NAME, DLL_LOG_OLDER, EARLY_ROOTS_LINE,
    LIMIT_REACHED_LINE, LOG_NAME, NO_PIPELINES_LINE, PIPELINES_AFTER_ALL_LINE,
};
use peebify_helpers::shaders::pack::{version_label, SESSION_LAYERS, SESSION_OTHER_GPU};
use peebify_helpers::shaders::session::{
    section_name, sweep_vk_copies, unregister_vk_layers, Session, SessionView, CREATES_NAME, DLL_NAME,
    EXIT_ALREADY_RECORDING, EXIT_ANTI_CHEAT, EXIT_BAD_ARGUMENTS, EXIT_FAILED, EXIT_FOREIGN_SECTION, EXIT_KEPT_OUT,
    EXIT_LAUNCHER_GONE, EXIT_NO_SECTION, EXIT_OK, EXIT_STOPPED, EXIT_UNCHECKED, SKIP_BEFORE_RECORDER, SKIP_QUEUE_FULL,
    SKIP_REASONS, SKIP_UNREADABLE, SKIP_UNSUPPORTED, STAGE_HOOKED, STAGE_NONE, STATUS_ATTACHED, STATUS_FAILED,
    STATUS_IDLE, STATUS_INJECTING, STATUS_RECORDING, STATUS_STOPPED, STOP_EVENT, TRAVERSAL_ACTIVE, TRAVERSAL_STOP_EVENT,
    VK_RECORD_ENV, VK_RECORD_GAME_ENV,
};
use peebify_helpers::shaders::{MarkerWalk, Walked, MARKER_WAIT};
use serde_json::{json, Value};

use crate::backend::library::game_profiles;
use crate::backend::mods;
use crate::backend::shaders::gpu::{Caps, Vendor};
use crate::backend::shaders::verdict::{judge_reach, offer_reach};
use crate::backend::shaders::{cache, cloud, compile, d3dscache, library, status};
use crate::backend::system::host::{self, App};
use crate::backend::system::remote_config::Policy;
use crate::backend::system::{config, fs_util, process};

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
    if kept_out_by_game(profile) {
        return Some("protected");
    }
    block_of(
        game_profiles::shader_profile(profile).is_some(),
        &cache::profile_api(app, game_id, profile),
        state.shaders.gpu().map(|g| g.caps()),
        state.policy.shader_recorder(game_id),
    )
}

// Tells whether the game's own protection keeps the recorder's hook out, as its profile says.
fn kept_out_by_game(profile: &Value) -> bool {
    game_profiles::shader_profile(profile).is_some_and(|shaders| !shaders.recorder)
}

// Picks the block reason: an API it can't record, a card that cannot record it, or blocked by the server.
fn block_of(shaders: bool, api: &str, caps: Option<Caps>, allowed: bool) -> Option<&'static str> {
    if !shaders || !cache::can_compile(api) {
        Some("notDirectX")
    } else if !caps.is_some_and(|caps| caps.record && (api != "vulkan" || caps.vulkan)) {
        Some("gpu")
    } else if !allowed {
        Some("blocked")
    } else {
        None
    }
}

// Tells whether the user turned recording on for the game.
pub(super) fn opted_in(app: &App, game_id: &str) -> bool {
    app.backend().config.get(&opt_in_key(game_id)) == Value::Bool(true)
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
        _ => process::subst_target(out),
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

// Gives the API the recorder watches: Direct3D 12 or Vulkan for games that use it, Direct3D 11 for the rest.
fn recorder_api(api: &str) -> &'static str {
    match api {
        "dx12" => "dx12",
        "vulkan" => "vulkan",
        _ => "dx11",
    }
}

// Gives the helper's window class argument from the game's engine, or nothing without a profile.
fn window_args(profile: &Value) -> Vec<String> {
    match game_profiles::shader_profile(profile) {
        Some(shaders) => vec!["--window".to_string(), shaders.engine.window_class().to_string()],
        None => Vec::new(),
    }
}

// ------------ The Vulkan Layer ------------
// The recorder helper registers Peebify's implicit layer while it runs. The launch sets the layer's variable for the
// game alone, only once the game's folder passed the anti-cheat check and the helper said the layer is registered.
const LAYER_WAIT: Duration = Duration::from_secs(10);
const LAYER_STEP: Duration = Duration::from_millis(100);

// Removes the layer registrations and copies no running helper holds, the machine's only when Peebify runs elevated.
pub(super) fn unregister_layers() {
    for machine in [false, true].into_iter().filter(|machine| !*machine || is_elevated()) {
        match unregister_vk_layers(machine) {
            Ok(0) => {}
            Ok(count) => log::info!("shaders: removed {count} registration(s) of the recorder's Vulkan layer"),
            Err(code) => log::warn!("shaders: the recorder's Vulkan layer registrations couldn't be checked ({code})"),
        }
    }
    if is_elevated() {
        match sweep_vk_copies(false) {
            0 => {}
            count => log::info!("shaders: removed {count} copy folder(s) of the recorder's Vulkan layer"),
        }
    }
}

// Tells whether a recorder helper that is still running holds this game's Vulkan layer registration.
fn layer_live(session: &Session) -> bool {
    let helper = session.vk_layer_helper.load(Ordering::Acquire);
    session.is_valid() && alive_since(helper, 0)
}

// Waits for the helper just started to register the Vulkan layer, and tells whether it did before it ended.
fn layer_ready(game_id: &str, running: &mut Running) -> bool {
    let helper = running.id();
    let started = Instant::now();
    while started.elapsed() < LAYER_WAIT {
        if open_existing(game_id).is_some_and(|view| view.shared().layer_registered_by(helper)) {
            return true;
        }
        if running.wait(LAYER_STEP).is_some() {
            return false;
        }
    }
    false
}

// Returns what a launch sets for the game alone so it loads the recorder's layer and finds its game's section.
pub fn launch_env(game_id: &str, layer_armed: bool) -> Vec<(String, String)> {
    match layer_armed {
        true => vec![
            (VK_RECORD_ENV.to_string(), "1".to_string()),
            (VK_RECORD_GAME_ENV.to_string(), game_id.to_string()),
        ],
        false => Vec::new(),
    }
}

// Turns the folder check made before a Vulkan launch into a go-ahead, or the code and reason that keep it out.
fn launch_verdict(check: &Check) -> Result<(), (u32, &'static str)> {
    match check {
        Check::Clear => Ok(()),
        Check::Added(_) => Err((NEW_ANTI_CHEAT, NEW_ANTI_CHEAT_REASON)),
        Check::Unchecked => Err((UNCHECKED, UNCHECKED_REASON)),
        Check::Lost => Err((LOST, LOST_REASON)),
    }
}

// Walks a Vulkan game's folder and compares it with the accepted anti-cheats, turning recording off on a new one.
fn checked_before_launch(app: &App, game_id: &str, dir: &Path, root: &Path) -> Result<(), (u32, &'static str)> {
    let check = check_dirs(game_id, dir, root, MARKER_WAIT);
    if let Check::Added(added) = &check {
        revoke(app, game_id, &added.join(", "));
    }
    launch_verdict(&check)
}

// ------------ The Traversal Fix ------------
// A per-game switch for Direct3D 12 games on cards with more than 8 GB: the recorder's helper and DLL carry it, and the
// DLL places small resources in pooled heaps. It shares the recorder's consent, anti-cheat check and verdict file.
const TRAVERSAL_LEAST_MEMORY: usize = 8 << 30;
pub(in crate::backend) const TRAVERSAL_TURNED_OFF: &str = "the traversal fix was turned off for it";
const TRAVERSAL_BLOCKED: &str = "peebify.net no longer allows the traversal fix for it";

// Returns why the traversal fix can't run for a game on this PC right now, or none when it can.
pub fn traversal_block(app: &App, game_id: &str) -> Option<&'static str> {
    let state = app.backend();
    let profile = game_profiles::profile(game_id);
    let dx12 = game_profiles::shader_profile(profile).is_some() && cache::profile_api(app, game_id, profile) == "dx12";
    if dx12 && kept_out_by_game(profile) {
        return Some("protected");
    }
    let memory = state.shaders.gpu().filter(|gpu| gpu.caps().record).map(|gpu| gpu.memory);
    traversal_block_of(dx12, memory, state.policy.traversal_fix(game_id))
}

// Picks the block reason: not a Direct3D 12 game, no card with more than 8 GB, or blocked by the server.
fn traversal_block_of(dx12: bool, memory: Option<usize>, allowed: bool) -> Option<&'static str> {
    if !dx12 {
        Some("notDx12")
    } else if !memory.is_some_and(|memory| memory > TRAVERSAL_LEAST_MEMORY) {
        Some("gpu")
    } else if !allowed {
        Some("blocked")
    } else {
        None
    }
}

// Tells whether the user turned the traversal fix on for the game.
pub(super) fn traversal_opted_in(app: &App, game_id: &str) -> bool {
    app.backend().config.get(&traversal_key(game_id)) == Value::Bool(true)
}

// Tells whether the game is opted in to the traversal fix and nothing blocks it.
pub fn traversal_enabled(app: &App, game_id: &str) -> bool {
    traversal_opted_in(app, game_id) && traversal_block(app, game_id).is_none()
}

// Returns the config key that holds the game's traversal fix opt-in.
fn traversal_key(game_id: &str) -> String {
    format!("games.{game_id}.shaderTraversal")
}

// Gives why the traversal fix must stop: turned off, or blocked by the server.
fn traversal_refusal(opted_in: bool, allowed: bool) -> Option<&'static str> {
    if !opted_in {
        Some(TRAVERSAL_TURNED_OFF)
    } else if !allowed {
        Some(TRAVERSAL_BLOCKED)
    } else {
        None
    }
}

// Checks the game's traversal fix opt-in and policy now, giving why the fix must stop.
fn traversal_refusal_now(app: &App, game_id: &str) -> Option<&'static str> {
    traversal_refusal(traversal_opted_in(app, game_id), app.backend().policy.traversal_fix(game_id))
}

// Turns what a session's traversal fix reached into the run kept for the page: active, and how many it placed.
fn traversal_run(session: &Session) -> status::TraversalRun {
    let (stage, placed) = session.traversal();
    status::TraversalRun { active: stage == TRAVERSAL_ACTIVE || placed > 0, placed }
}

// Reads how the traversal fix went in the game's session that just closed, from the held session or its shared memory.
fn traversal_report(game_id: &str, dir: &Path) -> Option<status::TraversalRun> {
    let mut holds = HOLDS.lock();
    if let Some(held) = holds.get_mut(game_id).filter(|held| held.dir == dir && held.traverses) {
        held.adopt_view(game_id);
        let shared = held.view.as_ref().map(SessionView::shared);
        let run = shared.filter(|s| s.is_valid() && s.traverses() && belongs(s, dir)).map(traversal_run);
        if !held.records && held.exit.lock().is_some() {
            holds.remove(game_id);
        } else if !held.records {
            held.reported = true;
        }
        return Some(run.unwrap_or_default());
    }
    drop(holds);
    let view = session_view(game_id)?;
    let session = view.shared();
    let ours = session.traverses() && records_into(session.path().as_deref(), dir, final_recording);
    let ours = ours && session.is_valid();
    ours.then(|| traversal_run(session))
}

// Saves how the traversal fix went in the game's session that just closed and tells the page.
pub(super) fn traversal_after_session(app: &App, game_id: &str) {
    let dir = status::game_dir(app, game_id);
    let Some(run) = traversal_report(game_id, &dir) else {
        return;
    };
    let how = if run.active { "was active" } else { "did not take effect" };
    log::info!("shaders: the traversal fix {how} in {game_id}'s last session and placed {} resources", run.placed);
    let (app, game_id) = (app.clone(), game_id.to_string());
    host::spawn_blocking(move || {
        if let Err(e) = status::update_state(&dir, |state| state.traversal = Some(run)) {
            log::warn!("shaders: how the traversal fix went in {game_id} could not be saved: {e}");
        }
        if let Some(state) = app.try_backend() {
            state.shaders.emit_idle(&game_id);
        }
    });
}

// ------------ The Saved Recorder Verdict ------------
// The server's recorder and traversal fix switches, saved so a blocked game stays blocked before the first policy fetch
// and offline; an unreadable file blocks both, and only a launcher that never saved one starts with them allowed.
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

type Switch<'a> = (bool, Vec<&'a str>);

// Builds the saved verdict from the recorder and traversal fix switches, each with its blocked game list.
fn verdict_json(recorder: Switch, traversal: Switch) -> Value {
    json!({
        "features": { "shaderRecorder": recorder.0, "traversalFix": traversal.0 },
        "shaders": { "recorderBlocked": recorder.1, "traversalBlocked": traversal.1 },
    })
}

// Takes one switch and its blocked list out of a policy, allowing it when they are missing.
fn switch_of<'a>(policy: &'a Value, feature: &str, blocked: &str) -> Switch<'a> {
    let allowed = policy.pointer(&format!("/features/{feature}")).and_then(Value::as_bool).unwrap_or(true);
    let ids = policy
        .pointer(&format!("/shaders/{blocked}"))
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    (allowed, ids)
}

// Takes the recorder and traversal fix switches out of a policy, allowing each when it is missing.
fn verdict_of(policy: &Value) -> Value {
    verdict_json(
        switch_of(policy, "shaderRecorder", "recorderBlocked"),
        switch_of(policy, "traversalFix", "traversalBlocked"),
    )
}

// Reads one saved switch and its blocked list back, or none when either is missing or malformed.
fn saved_switch<'a>(value: &'a Value, feature: &str, blocked: &str) -> Option<Switch<'a>> {
    let allowed = value.pointer(&format!("/features/{feature}"))?.as_bool()?;
    let blocked = value.pointer(&format!("/shaders/{blocked}"))?.as_array()?;
    Some((allowed, blocked.iter().map(Value::as_str).collect::<Option<Vec<&str>>>()?))
}

// Reads a saved verdict back, or none when any part is malformed; one saved before the traversal fix allows it.
fn parse_verdict(value: &Value) -> Option<Value> {
    let recorder = saved_switch(value, "shaderRecorder", "recorderBlocked")?;
    let older = ["/features/traversalFix", "/shaders/traversalBlocked"].iter().all(|at| value.pointer(at).is_none());
    let traversal = if older { (true, Vec::new()) } else { saved_switch(value, "traversalFix", "traversalBlocked")? };
    Some(verdict_json(recorder, traversal))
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
            log::info!(
                "shaders: no recorder verdict was saved yet, so the recorder and the traversal fix are allowed until \
                 the policy loads"
            );
            *kept = Kept { source: "default", saved: None };
        }
        Saved::Verdict(verdict) => {
            log::info!("shaders: until the policy loads, the recorder follows the saved verdict {verdict}");
            policy.adopt(verdict.clone());
            *kept = Kept { source: "saved", saved: Some((path, verdict)) };
        }
        Saved::Malformed => {
            log::warn!(
                "shaders: {} can't be read, so the recorder and the traversal fix stay off until the policy loads",
                path.display()
            );
            policy.adopt(verdict_json((false, Vec::new()), (false, Vec::new())));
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

// Logs whether the current verdict allows recording and the traversal fix for an opted-in game, and its source.
fn log_verdict(app: &App, game_id: &str) {
    let policy = &app.backend().policy;
    let says = |allowed| if allowed { "allows" } else { "blocks" };
    if opted_in(app, game_id) {
        let verdict = says(policy.shader_recorder(game_id));
        log::info!("shaders: the {} recorder verdict {verdict} recording {game_id}", VERDICT.lock().source);
    }
    if traversal_opted_in(app, game_id) {
        let verdict = says(policy.traversal_fix(game_id));
        log::info!("shaders: the {} recorder verdict {verdict} the traversal fix in {game_id}", VERDICT.lock().source);
    }
}

// ------------ Stopping A Recording ------------
// Every opt-out or block raises the game's stop signal and writes the stop to shared memory where it may; a hooked
// recorder stays, saving nothing. The traversal fix has its own signal and stop. Both are checked every 2 minutes.
pub(in crate::backend) const TURNED_OFF: &str = "recording was turned off for it";
const BLOCKED: &str = "peebify.net no longer allows recording it";
const NO_CARD: &str = "this graphics card can no longer record it";
const MODS_ON: &str = "mods are on for this launch";
const UNCHECKED_REASON: &str = "its folder could not be checked for anti-cheat files";
const LOST_REASON: &str = "the anti-cheat files accepted for it are missing or damaged";
pub(super) const NEW_ANTI_CHEAT_REASON: &str = "anti-cheat files appeared in its folder since it was turned on";

static STOPS: LazyLock<Mutex<HashMap<String, Signal>>> = LazyLock::new(Default::default);

// Gives the name of the game's recorder stop signal.
fn stop_signal_name(game_id: &str) -> String {
    format!("{STOP_EVENT}.{game_id}")
}

// Gives the name of the game's traversal fix stop signal.
fn traversal_signal_name(game_id: &str) -> String {
    format!("{TRAVERSAL_STOP_EVENT}.{game_id}")
}

// Runs an action on the named stop signal, making it first, and tells whether it exists.
fn with_signal(name: &str, act: impl FnOnce(&Signal)) -> bool {
    let mut stops = STOPS.lock();
    let signal = match stops.entry(name.to_string()) {
        Entry::Occupied(made) => made.into_mut(),
        Entry::Vacant(slot) => match Signal::manual(name) {
            Ok(signal) => slot.insert(signal),
            Err(code) => {
                log::warn!("shaders: the stop signal {name} could not be made (error {code})");
                return false;
            }
        },
    };
    act(signal);
    true
}

// Runs an action on the game's recorder stop signal, making it first, and tells whether it exists.
fn with_stop_signal(game_id: &str, act: impl FnOnce(&Signal)) -> bool {
    with_signal(&stop_signal_name(game_id), act)
}

// Runs an action on the game's traversal fix stop signal, making it first, and tells whether it exists.
fn with_traversal_signal(game_id: &str, act: impl FnOnce(&Signal)) -> bool {
    with_signal(&traversal_signal_name(game_id), act)
}

// Raises both of the game's stop signals so its helper ends whatever it carries, and tells whether both were raised.
fn end_helper(game_id: &str) -> bool {
    let recording = with_stop_signal(game_id, Signal::raise);
    with_traversal_signal(game_id, Signal::raise) && recording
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

// Writes a traversal fix stop request to shared memory when it is ours and carries the fix for this game.
fn write_traversal_stop(view: &SessionView, dir: &Path) -> bool {
    let session = view.shared();
    let ours = !view.read_only && recording_into(session, dir) && session.traverses();
    if ours {
        session.request_traversal_stop();
    }
    ours
}

// Words how a stop reached the helper: through its signal, shared memory, both or neither.
fn stop_how(raised: bool, wrote: bool) -> &'static str {
    match (raised, wrote) {
        (true, true) => "its stop signal is raised and the stop is in shared memory",
        (true, false) => "its stop signal is raised",
        (false, true) => "the stop is in shared memory",
        (false, false) => "its helper can't be reached",
    }
}

// Stops recording a game through its stop signal and shared memory, logging why and how.
pub fn stop(app: &App, game_id: &str, reason: &str) {
    let wrote = {
        let mut holds = HOLDS.lock();
        match holds.get_mut(game_id) {
            Some(held) if !held.records || held.stopped || !held.live() => return,
            Some(held) => {
                held.stopped = true;
                held.view.as_ref().is_some_and(|view| write_stop(view, &held.dir))
            }
            None => {
                let dir = status::game_dir(app, game_id);
                let Some(view) = open_existing(game_id).filter(|view| recording_into(view.shared(), &dir)) else {
                    return;
                };
                write_stop(&view, &dir)
            }
        }
    };
    let how = stop_how(with_stop_signal(game_id, Signal::raise), wrote);
    log::info!(
        "shaders: recording {game_id} stops because {reason}: {how}. Anything already hooked stays in the game until it \
         closes but records nothing more"
    );
}

// Stops the traversal fix in a game through its own stop signal and shared memory, logging why and how.
pub fn stop_traversal(app: &App, game_id: &str, reason: &str) {
    let wrote = {
        let mut holds = HOLDS.lock();
        match holds.get_mut(game_id) {
            Some(held) if !held.traverses || held.traversal_stopped || !held.live() => return,
            Some(held) => {
                held.traversal_stopped = true;
                held.view.as_ref().is_some_and(|view| write_traversal_stop(view, &held.dir))
            }
            None => {
                let dir = status::game_dir(app, game_id);
                let carries = |view: &SessionView| recording_into(view.shared(), &dir) && view.shared().traverses();
                let Some(view) = open_existing(game_id).filter(carries) else {
                    return;
                };
                write_traversal_stop(&view, &dir)
            }
        }
    };
    let how = stop_how(with_traversal_signal(game_id, Signal::raise), wrote);
    log::info!(
        "shaders: the traversal fix in {game_id} stops because {reason}: {how}. What it already placed stays until the \
         game frees it, and nothing new is placed"
    );
}

// Calls off the helper for a game that did not start, raising its stop signals.
pub fn cancel(game_id: &str) {
    let Some(held) = HOLDS.lock().remove(game_id) else {
        return;
    };
    if !called_off(&held.exit) {
        return;
    }
    let unsignalled = if end_helper(game_id) {
        ""
    } else {
        ", though its stop signals can't be raised, so a helper running as administrator waits until it gives up"
    };
    log::info!("shaders: {game_id} did not start, so its recorder is called off{unsignalled}");
}

// Stops each helper still waiting for a game that hasn't started as Peebify quits; one already in its game stays.
pub fn quit(app: &App) {
    let waiting: Vec<String> =
        HOLDS.lock().iter().filter(|(_, held)| held.waiting()).map(|(id, _)| id.clone()).collect();
    let game = &app.backend().game;
    for game_id in waiting.into_iter().filter(|id| !game.is_game_running_id(id)) {
        if end_helper(&game_id) {
            log::info!("shaders: Peebify is quitting before {game_id} started, so its recorder helper is stopped");
        }
    }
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

// Stops recording and the traversal fix in every live game the new policy no longer allows them in.
pub fn policy_changed(app: &App) {
    let state = app.backend();
    for game_id in revoked(live_games(), &state.policy) {
        stop(app, &game_id, BLOCKED);
    }
    for game_id in traversal_games().into_iter().filter(|id| !state.policy.traversal_fix(id)) {
        stop_traversal(app, &game_id, TRAVERSAL_BLOCKED);
    }
}

// Lists the games whose recording is live and not stopped.
fn live_games() -> Vec<String> {
    let recording = |held: &Hold| held.records && !held.stopped && held.live();
    HOLDS.lock().iter().filter(|(_, held)| recording(held)).map(|(id, _)| id.clone()).collect()
}

// Lists the games whose traversal fix is live and not stopped.
fn traversal_games() -> Vec<String> {
    let placing = |held: &Hold| held.traverses && !held.traversal_stopped && held.live();
    HOLDS.lock().iter().filter(|(_, held)| placing(held)).map(|(id, _)| id.clone()).collect()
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

// Tells which jobs of this helper's held, live session still go on: recording, and the traversal fix.
fn watched(game_id: &str, exit: &Arc<Mutex<Option<u32>>>) -> (bool, bool) {
    let holds = HOLDS.lock();
    match holds.get(game_id).filter(|held| Arc::ptr_eq(&held.exit, exit) && held.live()) {
        Some(held) => held.carries(),
        None => (false, false),
    }
}

// Checks every two minutes while the session is live and stops each job once it may no longer go on.
fn recheck_while_live(app: &App, game_id: &str, exit: &Arc<Mutex<Option<u32>>>, started: Option<Vendor>) {
    let (app, game_id, exit) = (app.clone(), game_id.to_string(), Arc::clone(exit));
    host::spawn(async move {
        loop {
            tokio::time::sleep(RECHECK_EVERY).await;
            let (recording, traversal) = watched(&game_id, &exit);
            if !recording && !traversal {
                return;
            }
            if let Some(reason) = recording.then(|| refusal_now(&app, &game_id, true, started)).flatten() {
                stop(&app, &game_id, reason);
            }
            if let Some(reason) = traversal.then(|| traversal_refusal_now(&app, &game_id)).flatten() {
                stop_traversal(&app, &game_id, reason);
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

// Takes over each recording left running by an earlier launcher, stopping any that may no longer record.
pub fn adopt_leftover(app: &App) {
    for game_id in game_profiles::shader_game_ids() {
        adopt_leftover_of(app, game_id);
    }
}

// Takes over the game's recording left running by an earlier launcher, stopping it if it may no longer record.
fn adopt_leftover_of(app: &App, game_id: &str) {
    let Some(view) = open_existing(game_id) else {
        return;
    };
    let dir = status::game_dir(app, game_id);
    if leftover(view.shared(), [(game_id, dir.clone())]).is_none() {
        let session = view.shared();
        match session.path().filter(|_| session.is_valid() && game_alive(session)) {
            Some(path) => log::info!("shaders: {game_id}'s recorder left by an earlier Peebify records into {path}, which isn't its folder now, so it is left alone"),
            None => log::debug!("shaders: {game_id}'s recorder shared memory is still open, but it records nothing now"),
        }
        return;
    }
    let (pid, _) = view.shared().game();
    let (records, traverses) = (view.shared().records(), view.shared().traverses());
    log::info!("shaders: {game_id}'s recorder (game pid {pid}) was left running by an earlier Peebify, so its session is taken over");
    let elevated = view.read_only;
    let held = Hold::new(&dir, Some(view), elevated, Some(LEFT_RUNNING), Baseline::unknown());
    let held = held.carrying(records, traverses);
    let exit = Arc::clone(&held.exit);
    HOLDS.lock().insert(game_id.to_string(), held);
    if records {
        app.backend().shaders.inner.lock().recording.insert(game_id.to_string());
    }
    let refused = records.then(|| refusal_now(app, game_id, false, None)).flatten();
    if let Some(reason) = refused {
        stop(app, game_id, reason);
    }
    let refused_traversal = traverses.then(|| traversal_refusal_now(app, game_id)).flatten();
    if let Some(reason) = refused_traversal {
        stop_traversal(app, game_id, reason);
    }
    if (records && refused.is_none()) || (traverses && refused_traversal.is_none()) {
        log::info!("shaders: {game_id}'s helper may go on, so it does and is checked again every two minutes");
        recheck_while_live(app, game_id, &exit, None);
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

// Lists the folders of the game's client and launch executables, where a proxy DLL or ReShade would sit.
fn exe_dirs(root: &Path, profile: &Value) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = compile::client_exe(root, profile)
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .into_iter()
        .collect();
    if let Some(launch) = game_profiles::launch_executable_path(root, profile).parent() {
        if !dirs.iter().any(|d| d == launch) {
            dirs.push(launch.to_path_buf());
        }
    }
    dirs
}

// Marks the recording's start with version and flags and tells whether mods or layers are in.
fn mark_session(app: &App, game_id: &str, dir: &Path, root: &Path, profile: &Value) -> std::io::Result<bool> {
    let modded = mods::active_for(app, game_id, profile) || layers_beside(&exe_dirs(root, profile));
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
static ADOPTED: LazyLock<Mutex<HashMap<PathBuf, (u32, usize)>>> = LazyLock::new(Default::default);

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

// Returns the shader count before a taken-over session, worked out once per game process and kept per game.
fn adopted_baseline(dir: &Path, pid: u32, new: usize, shaders: impl FnOnce() -> usize) -> usize {
    let mut kept = ADOPTED.lock();
    match kept.get(dir) {
        Some((id, before)) if *id == pid => *before,
        _ => {
            let before = shaders().saturating_sub(new);
            kept.insert(dir.to_path_buf(), (pid, before));
            before
        }
    }
}

// Opens the game's recorder shared memory read-only, or none.
pub fn session_view(game_id: &str) -> Option<SessionView> {
    SessionView::open_read_named(&section_name(game_id)?).ok()
}

// Returns the game's live recorder status, or waiting while its helper starts, else null.
pub fn live_status(dir: &Path, opened_view: Option<&SessionView>) -> Value {
    let mut holds = HOLDS.lock();
    let held = holds.iter_mut().find(|(_, h)| h.dir == dir);
    let unreported = held.as_ref().is_some_and(|(_, h)| !h.reported);
    let starting = held.as_ref().is_some_and(|(_, h)| h.starting());
    let (held_view, before) = match held {
        Some((game_id, held)) => {
            held.adopt_view(game_id);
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

// Builds the live status from a session recording this game, or null when it does not record or not this game.
fn session_status(session: &Session, dir: &Path, show_kept_failure: bool, before: Option<usize>) -> Value {
    let own_failure = show_kept_failure && session.status.load(Ordering::Acquire) == STATUS_FAILED;
    let ours = own_failure || records_into(session.path().as_deref(), dir, final_recording);
    if !session.is_valid() || !session.records() || !ours {
        return Value::Null;
    }
    let shaders = || recorded_shaders(dir);
    let (pid, _) = session.game();
    let total = |new| before.unwrap_or_else(|| adopted_baseline(dir, pid, new, shaders)) + new;
    status_value(session, game_alive(session), show_kept_failure, || at_limit(session, dir), total, shaders)
}

// ------------ The Report ------------
// A held session reads its game's own shared memory, or the one its helper finished; a session recording into another
// folder is not read. The report itself is built below.

// Tells whether a session records this game, counting one with no path yet as its own.
fn belongs(session: &Session, dir: &Path) -> bool {
    session.path().is_none_or(|path| records_into(Some(&path), dir, final_recording))
}

// Builds the report of the game's last session and forgets the held session once its helper ended.
pub fn session_report(game_id: &str, dir: &Path) -> Value {
    let mut holds = HOLDS.lock();
    if let Some((game_id, held)) = holds.iter_mut().find(|(_, h)| h.dir == dir) {
        held.adopt_view(game_id);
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
    let session = session_view(game_id);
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
        let reported = id.clone();
        let Ok(report) = host::spawn_blocking(move || session_report(&reported, &read)).await else {
            return;
        };
        let api = recorder_api(&cache::profile_api(&app, &id, game_profiles::profile(&id)));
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

// ------------ The Sessions The Launcher Holds ------------
// One per game, each with its own shared memory, so games record side by side. A session goes once its own helper has
// exited and its report has been read. A game kept out of a launch keeps a session that says why.

struct Hold {
    dir: PathBuf,
    view: Option<SessionView>,
    elevated: bool,
    reported: bool,
    stopped: bool,
    exit: Arc<Mutex<Option<u32>>>,
    baseline: Baseline,
    records: bool,
    traverses: bool,
    traversal_stopped: bool,
}

impl Hold {
    // Makes a held session for a game's recording with its exit slot and starting counts.
    fn new(
        dir: &Path,
        view: Option<SessionView>,
        elevated: bool,
        exit: Option<u32>,
        baseline: Baseline,
    ) -> Self {
        let exit = Arc::new(Mutex::new(exit));
        let (records, traverses, traversal_stopped) = (true, false, false);
        let dir = dir.to_path_buf();
        let (reported, stopped) = (false, false);
        Hold { dir, view, elevated, reported, stopped, exit, baseline, records, traverses, traversal_stopped }
    }

    // Sets which jobs the session's helper carries: recording, the traversal fix or both.
    fn carrying(self, records: bool, traverses: bool) -> Self {
        Hold { records, traverses, ..self }
    }

    // Tells which of the helper's jobs still go on: recording, and the traversal fix.
    fn carries(&self) -> (bool, bool) {
        (self.records && !self.stopped, self.traverses && !self.traversal_stopped)
    }

    // Tells whether every job the helper carries was stopped.
    fn all_stopped(&self) -> bool {
        self.carries() == (false, false)
    }

    // Tells whether the held session belongs to another folder, was stopped or its helper ended.
    fn is_stale(&self, dir: &Path) -> bool {
        self.dir != dir || self.all_stopped() || self.exit.lock().is_some()
    }

    // Tells whether the session's helper still runs or its game is still being recorded.
    fn live(&self) -> bool {
        self.exit.lock().is_none() || self.view.as_ref().is_some_and(|view| recording_into(view.shared(), &self.dir))
    }

    // Tells whether the recording is still starting, unreported, unstopped and with its helper running.
    fn starting(&self) -> bool {
        self.records && !self.reported && !self.stopped && self.exit.lock().is_none()
    }

    // Tells whether the session's helper still runs, with a job not stopped and no game of its own running yet.
    fn waiting(&self) -> bool {
        let in_game = self.view.as_ref().is_some_and(|view| game_alive(view.shared()));
        !self.all_stopped() && self.exit.lock().is_none() && !in_game
    }

    // Tells whether a stopped session's recorder is still loaded in the game.
    fn left_in_game(&self) -> bool {
        self.stopped && self.view.as_ref().is_some_and(|view| recorder_loaded(view.shared(), &self.dir))
    }

    // Opens the game's shared memory an elevated helper made, once it records this game.
    fn adopt_view(&mut self, game_id: &str) {
        if self.view.is_some() || !self.elevated {
            return;
        }
        let Some(view) = session_view(game_id) else {
            return;
        };
        if recording_into(view.shared(), &self.dir) {
            self.view = Some(view);
        }
    }
}

static HOLDS: LazyLock<Mutex<HashMap<String, Hold>>> = LazyLock::new(Default::default);

// Describes a file for the log with its path, size and age.
fn describe_file(path: &Path) -> String {
    let age = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .map_or_else(|| "unknown age".to_string(), |d| format!("{} min old", d.as_secs() / 60));
    format!("{} ({} bytes, {age})", path.display(), file_len(path))
}

enum Running {
    Elevated(process::ProcessHandle),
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

    // Returns the helper's process id.
    fn id(&self) -> u32 {
        match self {
            Running::Elevated(handle) => handle.id(),
            Running::Plain(child) => child.id(),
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

// Starts the recorder helper, elevated through a prompt or hidden; it ends with the launcher only while it waits.
fn start_helper(
    helper: &Path,
    args: &[String],
    workdir: &Path,
    elevate: bool,
) -> Result<Running, process::SpawnError> {
    if elevate {
        return process::spawn_tool_elevated_handle(helper, args, workdir).map(Running::Elevated);
    }
    Command::new(helper)
        .args(args)
        .current_dir(workdir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(process::CREATE_NO_WINDOW)
        .spawn()
        .map(Running::Plain)
        .map_err(|error| process::SpawnError { declined: false, message: error.to_string() })
}

// Lets the held session with this exit slot pick up the helper's shared memory.
fn adopt_held_view(exit: &Arc<Mutex<Option<u32>>>) {
    if let Some((game_id, held)) = HOLDS.lock().iter_mut().find(|(_, h)| Arc::ptr_eq(&h.exit, exit)) {
        held.adopt_view(game_id);
    }
}

// Drops the held session with this exit slot once its report has been read.
fn release_reported(exit: &Arc<Mutex<Option<u32>>>) {
    HOLDS.lock().retain(|_, held| !(Arc::ptr_eq(&held.exit, exit) && held.reported));
}

// Turns the helper's anti-cheat, unchecked and kept-out exits into the report's own codes.
fn kept_out_by_helper(code: u32) -> u32 {
    match code {
        EXIT_ANTI_CHEAT => NEW_ANTI_CHEAT,
        EXIT_UNCHECKED => UNCHECKED,
        EXIT_KEPT_OUT => KEPT_OUT,
        code => code,
    }
}

// Watches the helper for up to a day, noting its exit and turning the game off on anti-cheat or a kept-out hook.
fn watch_helper(
    game_id: String,
    mut running: Running,
    exit: Arc<Mutex<Option<u32>>>,
    turned_off: impl FnOnce(u32),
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
                EXIT_ANTI_CHEAT | EXIT_KEPT_OUT => {
                    log::warn!(
                        "shaders: the recorder helper for {game_id} ended after {seconds}s: {}",
                        explain_exit(code)
                    );
                    turned_off(code);
                }
                _ => log::warn!("shaders: the recorder helper for {game_id} stopped after {seconds}s: {}", explain_exit(code)),
            }
            return;
        }
    }
}

// Drops a game's held session when it is stale.
fn release_stale(game_id: &str, dir: &Path) {
    let mut holds = HOLDS.lock();
    if holds.get(game_id).is_some_and(|h| h.is_stale(dir)) {
        holds.remove(game_id);
    }
}

// Returns the exit slot of a running helper this launch can't take on: waiting for a restart, or carrying other jobs.
fn lingering(game_id: &str, dir: &Path, wanted: (bool, bool)) -> Option<Arc<Mutex<Option<u32>>>> {
    let other = |h: &Hold| h.reported || h.carries() != wanted;
    HOLDS.lock().get(game_id).filter(|h| !h.is_stale(dir) && other(h)).map(|h| Arc::clone(&h.exit))
}

// Ends a lingering helper before a launch wanting recording, the traversal fix or both, telling if the way is clear.
fn end_lingering(game_id: &str, dir: &Path, wanted: (bool, bool)) -> bool {
    let Some(exit) = lingering(game_id, dir, wanted) else {
        return true;
    };
    if !end_helper(game_id) {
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
    log::info!(
        "shaders: {game_id}'s last recorder helper was only waiting in case the game started itself again, or carried \
         other jobs, so it was ended and a new one starts for this launch"
    );
    true
}

// Lets a still-running helper attach to this launch, with fresh counts, when one is held.
fn continue_session(game_id: &str, dir: &Path) -> bool {
    let mut holds = HOLDS.lock();
    let Some(held) = holds.get_mut(game_id).filter(|h| !h.is_stale(dir)) else {
        return false;
    };
    held.baseline = Baseline::now(dir);
    held.reported = false;
    true
}

// Creates the game's recorder shared memory for a plain helper, resetting a stale one.
fn open_session(game_id: &str, elevated: bool) -> Option<SessionView> {
    let name = section_name(game_id).filter(|_| !elevated)?;
    match SessionView::create_for_user_named(&name) {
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

// Opens the game's recorder shared memory if it exists, read-only when writing is refused.
fn open_existing(game_id: &str) -> Option<SessionView> {
    let name = section_name(game_id)?;
    SessionView::open_named(&name).or_else(|_| SessionView::open_read_named(&name)).ok()
}

// Returns the anti-cheat files accepted for the game, or why it is kept out this launch.
fn kept_out(game_id: &str, dir: &Path, root: &Path, modded: bool) -> Result<BTreeSet<String>, (u32, &'static str)> {
    if modded {
        log::info!("shaders: mods are on for this launch of {game_id}, so no helper starts and nothing is recorded");
        return Err((MODDED, MODS_ON));
    }
    accepted(game_id, dir, root).map_err(|unaccepted| match unaccepted {
        Unaccepted::Lost => (LOST, LOST_REASON),
        Unaccepted::Unchecked => {
            log::info!("shaders: {game_id}'s folder could not be checked for anti-cheat files, so no helper starts");
            (UNCHECKED, UNCHECKED_REASON)
        }
    })
}

// Notes that the traversal fix was wanted but kept out of this launch, so the page shows no older session's count.
fn traversal_kept_out(dir: &Path, traverse: bool) {
    if traverse {
        let _ = status::update_state(dir, |state| state.traversal = Some(status::TraversalRun::default()));
    }
}

// Gets the recorder ready for a game launch, and tells whether the launch should hand the game the layer's variable.
pub async fn prepare(app: &App, game_id: &str, dir: &Path, root: &Path, modded: bool, carries_env: bool) -> bool {
    let (app, game_id, dir, root) = (app.clone(), game_id.to_string(), dir.to_path_buf(), root.to_path_buf());
    host::spawn_blocking(move || prepare_now(&app, &game_id, &dir, &root, modded, carries_env)).await.unwrap_or(false)
}

// Starts the helper that records, runs the traversal fix or both for a launch, telling if a Vulkan layer is armed.
fn prepare_now(app: &App, game_id: &str, dir: &Path, root: &Path, modded: bool, carries_env: bool) -> bool {
    release_stale(game_id, dir);
    log_verdict(app, game_id);
    let (record, traverse) = (enabled(app, game_id), traversal_enabled(app, game_id));
    if !record && !traverse {
        return false;
    }
    let profile = game_profiles::profile(game_id);
    let api = recorder_api(&cache::profile_api(app, game_id, profile));
    let vulkan = api == "vulkan";
    if vulkan && !carries_env && !modded {
        log::info!(
            "shaders: {game_id} starts through Steam, a custom launcher or the FPS unlocker this time, which can't hand \
             the recorder's Vulkan layer to the game alone, so it isn't recorded"
        );
        return false;
    }
    let layers = traverse && layers_beside(&exe_dirs(root, profile));
    if layers {
        log::info!("shaders: a proxy DLL or ReShade sits beside {game_id}, so the traversal fix stays off this launch");
        traversal_kept_out(dir, traverse);
    }
    let traverse = traverse && !layers;
    if !record && !traverse {
        return false;
    }
    let accepted = kept_out(game_id, dir, root, modded).and_then(|accepted| match vulkan {
        true => checked_before_launch(app, game_id, dir, root).map(|()| accepted),
        false => Ok(accepted),
    });
    let accepted = match accepted {
        Ok(accepted) => accepted,
        Err((LOST, reason)) => {
            stop(app, game_id, reason);
            stop_traversal(app, game_id, reason);
            traversal_kept_out(dir, traverse);
            lost_consent(app, game_id, dir);
            return false;
        }
        Err((code, reason)) => {
            stop(app, game_id, reason);
            stop_traversal(app, game_id, reason);
            traversal_kept_out(dir, traverse);
            if record {
                HOLDS.lock().insert(game_id.to_string(), Hold::new(dir, None, false, Some(code), Baseline::now(dir)));
            }
            return false;
        }
    };
    if !end_lingering(game_id, dir, (record, traverse)) {
        log::warn!("shaders: {game_id}'s last recorder helper did not end in time, so none starts for this launch");
        traversal_kept_out(dir, traverse);
        return false;
    }
    let (Some(helper), Some(dll)) = (fs_util::resource(HELPER), fs_util::resource(DLL_NAME)) else {
        log::warn!("shaders: the recorder is missing from this install (antivirus may have removed it), so {game_id} isn't recorded");
        traversal_kept_out(dir, traverse);
        if record {
            HOLDS.lock().insert(game_id.to_string(), Hold::new(dir, None, false, Some(MISSING), Baseline::now(dir)));
        }
        return false;
    };
    let dll_sum = match process::hook_dll_sha256(&helper.with_file_name(DLL_NAME)) {
        Ok(sum) => sum,
        Err(e) => {
            log::warn!("shaders: the recorder's DLL can't be checked ({e}), so {game_id} isn't recorded");
            traversal_kept_out(dir, traverse);
            if record {
                let hold = Hold::new(dir, None, false, Some(MISSING), Baseline::now(dir));
                HOLDS.lock().insert(game_id.to_string(), hold);
            }
            return false;
        }
    };
    let marked = record.then(|| mark_session(app, game_id, dir, root, profile));
    if record {
        offer_reach(app, dir);
    }
    if continue_session(game_id, dir) {
        match marked {
            Some(Err(e)) => {
                UNMARKED.lock().insert(game_id.to_string());
                log::warn!("shaders: could not mark the start of {game_id}'s recording ({e}) while its recorder helper still waits to attach, so nothing of {game_id} is shared until Peebify starts again");
            }
            _ => log::info!("shaders: the recorder helper for {game_id} is still running, so it will attach to this launch"),
        }
        return vulkan && open_existing(game_id).is_some_and(|view| layer_live(view.shared()));
    }
    let layered = match marked {
        Some(Ok(layered)) => layered,
        Some(Err(e)) => {
            log::warn!("shaders: could not mark the start of {game_id}'s recording ({e}), so no helper starts");
            traversal_kept_out(dir, traverse);
            return false;
        }
        None => false,
    };
    let _ = std::fs::create_dir_all(dir);
    log::info!("shaders: recorder helper {}, dll {}", describe_file(&helper), describe_file(&dll));
    if !with_stop_signal(game_id, Signal::reset) {
        log::warn!("shaders: {game_id}'s recorder can only be stopped through shared memory");
    }
    if !with_traversal_signal(game_id, Signal::reset) && traverse {
        log::warn!("shaders: {game_id}'s traversal fix can only be stopped through shared memory");
    }
    let out = final_recording(&recording_path(dir));
    if out != recording_path(dir) {
        log::info!("shaders: {game_id}'s recorder is given {}, the final path of its recording", out.display());
    }
    let mut args = vec![
        "--game".to_string(),
        game_id.to_string(),
        "--launcher-pid".to_string(),
        std::process::id().to_string(),
        "--attach".to_string(),
        game_profiles::client_process_name(profile).to_string(),
        "--root".to_string(),
        process::resolve_subst(root).to_string_lossy().to_string(),
        "--out".to_string(),
        out.to_string_lossy().to_string(),
        "--api".to_string(),
        api.to_string(),
        "--limit-mb".to_string(),
        status::record_limit_mb(app).to_string(),
        "--stop-event".to_string(),
        stop_signal_name(game_id),
        "--accepted".to_string(),
        accepted.into_iter().collect::<Vec<_>>().join(","),
        "--dll-sha256".to_string(),
        dll_sum,
    ];
    args.extend(window_args(profile));
    args.extend(job_args(game_id, record, traverse));
    let card = app.backend().shaders.gpu();
    if record && card.as_ref().is_some_and(|gpu| saves_layouts(gpu.caps())) {
        args.push("--layouts".to_string());
    }
    if record && !layered && card.as_ref().is_some_and(d3dscache::on_d3dscache) {
        args.push("--reuse".to_string());
    }
    if let Some(profile) = std::env::var("USERPROFILE").ok().filter(|profile| !profile.trim().is_empty()) {
        args.extend(["--profile".to_string(), profile]);
    }
    drop(HOLDS.lock().remove(game_id));
    let elevate = needs_admin(profile);
    let elevated = helper_elevated(profile);
    let held = Hold::new(dir, open_session(game_id, elevated), elevated, None, Baseline::now(dir));
    let held = held.carrying(record, traverse);
    let exit = Arc::clone(&held.exit);
    HOLDS.lock().insert(game_id.to_string(), held);
    recheck_while_live(app, game_id, &exit, card.map(|gpu| gpu.vendor));
    let workdir = helper.parent().unwrap_or(dir).to_path_buf();
    let start = HelperStart { helper, args, workdir, elevate, vulkan };
    if vulkan {
        return start_and_watch(app.clone(), game_id.to_string(), start, exit);
    }
    let (app, game_id) = (app.clone(), game_id.to_string());
    host::spawn_blocking(move || start_and_watch(app, game_id, start, exit));
    false
}

// Gives the helper's arguments for its jobs: no recording when only the fix is wanted, and the fix with its own stop.
fn job_args(game_id: &str, record: bool, traverse: bool) -> Vec<String> {
    let mut args = Vec::new();
    if !record {
        args.push("--no-record".to_string());
    }
    if traverse {
        args.extend(["--traversal".to_string(), "--traversal-stop-event".to_string(), traversal_signal_name(game_id)]);
    }
    args
}

struct HelperStart {
    helper: PathBuf,
    args: Vec<String>,
    workdir: PathBuf,
    elevate: bool,
    vulkan: bool,
}

// Starts the recorder helper and the thread that watches it, and tells whether it registered the Vulkan layer in time.
fn start_and_watch(app: App, game_id: String, start: HelperStart, exit: Arc<Mutex<Option<u32>>>) -> bool {
    if *exit.lock() == Some(CANCELLED) {
        log::info!("shaders: {game_id} did not start, so its recorder helper isn't started");
        return false;
    }
    let mut running = match start_helper(&start.helper, &start.args, &start.workdir, start.elevate) {
        Ok(running) => running,
        Err(error) if error.declined => {
            log::info!("shaders: the recorder's permission prompt for {game_id} was declined");
            *exit.lock() = Some(DECLINED);
            return false;
        }
        Err(error) => {
            log::warn!("shaders: could not start the recorder for {game_id}: {}", error.message);
            *exit.lock() = Some(NOT_STARTED);
            return false;
        }
    };
    let how = if start.elevate { " (as administrator)" } else { "" };
    log::info!("shaders: the recorder helper started for {game_id}{how}");
    let layer_armed = start.vulkan && layer_ready(&game_id, &mut running);
    if start.vulkan && !layer_armed {
        log::warn!(
            "shaders: {game_id}'s recorder helper didn't register the Vulkan layer in time, so it is stopped and this \
             launch isn't recorded"
        );
        with_stop_signal(&game_id, Signal::raise);
    }
    let name = format!("shader-recorder-{game_id}");
    let revoked = game_id.clone();
    let turned_off = move |code| match code {
        EXIT_ANTI_CHEAT => revoke(&app, &revoked, "named in recorder-helper.log"),
        _ => shut_out(&app, &revoked),
    };
    let _ = std::thread::Builder::new().name(name).spawn(move || watch_helper(game_id, running, exit, turned_off));
    layer_armed
}

// ------------ Shader Recorder Report ------------
// What a recorded session tells once the game has closed, from the recorder's shared memory, the helper's exit code,
// both logs and how the recording grew since the launch began.

const LOG_READ_LIMIT: u64 = 256 * 1024;
const SHORTEST_JUDGED_SECS: f64 = 30.0;
pub(super) const DECLINED: u32 = 0xFFFF_FFF0;
pub(super) const NOT_STARTED: u32 = 0xFFFF_FFF1;
pub(super) const LEFT_RUNNING: u32 = 0xFFFF_FFF3;
pub(super) const CANCELLED: u32 = 0xFFFF_FFF4;
pub(super) const MODDED: u32 = 0xFFFF_FFF5;
pub(super) const NEW_ANTI_CHEAT: u32 = 0xFFFF_FFF6;
pub(super) const UNCHECKED: u32 = 0xFFFF_FFF7;
pub(super) const MISSING: u32 = 0xFFFF_FFF8;
pub(super) const LOST: u32 = 0xFFFF_FFF9;
pub(super) const KEPT_OUT: u32 = 0xFFFF_FFFA;

#[derive(Clone, Copy)]
pub(super) struct Baseline {
    since: SystemTime,
    dll_log_start: u64,
    bytes: u64,
    pub(super) shaders: Option<usize>,
}

impl Baseline {
    // Returns a baseline with no start time or sizes, for when the launch moment is not known.
    pub(super) fn unknown() -> Self {
        Baseline { since: UNIX_EPOCH, dll_log_start: 0, bytes: 0, shaders: None }
    }

    // Records the recording's size, shader count and recorder log position as the launch begins.
    pub(super) fn now(dir: &Path) -> Self {
        Baseline {
            since: SystemTime::now(),
            dll_log_start: dll_log_start(&dir.join(DLL_LOG_NAME)),
            bytes: file_len(&dir.join(library::RECORDING_FILE)),
            shaders: Some(library::Library::pack_shaders(dir, library::RECORDING_FILE)),
        }
    }
}

// Returns a file's size in bytes, or zero when it cannot be read.
pub(super) fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

// Returns where this launch's recorder log lines will start, or zero when the log is about to be trimmed.
fn dll_log_start(path: &Path) -> u64 {
    let length = file_len(path);
    if length > DLL_LOG_KEPT {
        0
    } else {
        length
    }
}

// Explains a recorder helper exit code as a short phrase for the report.
pub(super) fn explain_exit(code: u32) -> String {
    match code {
        EXIT_FAILED => "it reported a failure".to_string(),
        EXIT_BAD_ARGUMENTS => {
            "it did not understand its arguments, so it is a different version than this launcher".to_string()
        }
        EXIT_NO_SECTION => "it could not open the shared memory".to_string(),
        EXIT_ALREADY_RECORDING => "another recorder was already recording".to_string(),
        EXIT_FOREIGN_SECTION => "it would not use shared memory that another program had made".to_string(),
        EXIT_STOPPED => "Peebify stopped the recording".to_string(),
        EXIT_LAUNCHER_GONE => "Peebify ended before the game started, so it ended too".to_string(),
        EXIT_ANTI_CHEAT => "it found anti-cheat files that weren't accepted, so it stayed out of the game".to_string(),
        EXIT_UNCHECKED => {
            "it could not check the game's folder for anti-cheat files, so it stayed out of the game".to_string()
        }
        EXIT_KEPT_OUT => "the game kept the recorder's hook out, so recording is turned off for it".to_string(),
        CANCELLED => "the game did not start, so Peebify called it off".to_string(),
        0xC000_0135 => "a library it needs is missing".to_string(),
        0xC000_007B => "it is not a valid program for this Windows".to_string(),
        other => format!("exit code {other:#x}"),
    }
}

pub(super) struct Snapshot {
    status: u32,
    stage: u32,
    recorded: u32,
    error: String,
    limit_mb: u32,
    skipped: [u32; SKIP_REASONS],
}

// Copies the recorder's status, stage, counts, error and skips out of the shared memory.
pub(super) fn snapshot(session: &Session) -> Snapshot {
    Snapshot {
        status: session.status.load(Ordering::Acquire),
        stage: session.dll_stage.load(Ordering::Acquire),
        recorded: session.recorded.load(Ordering::Relaxed),
        error: session.error_message(),
        limit_mb: session.limit_mb.load(Ordering::Relaxed),
        skipped: session.skips(),
    }
}

#[derive(Default)]
struct LogFacts {
    failure: Option<String>,
    saved: u32,
    hooked: bool,
    early: u32,
    no_pipelines: bool,
    full: bool,
}

// Picks the failure, saved count, hook, skip and limit facts out of the latest session's logs.
fn log_facts(helper_log: &str, dll_log: &str) -> LogFacts {
    let current = dll_log.rfind(DLL_LOG_MARK).map_or("", |at| &dll_log[at..]);
    let messages = || current.lines().map(message_of);
    let saved = messages()
        .filter(|line| line.contains(" new entries saved"))
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .last()
        .unwrap_or(0);
    let early = messages().filter_map(|line| line.strip_suffix(EARLY_ROOTS_LINE)?.trim().parse().ok()).last();
    let no_pipelines = messages().fold(false, |stalled, line| match line {
        NO_PIPELINES_LINE => true,
        PIPELINES_AFTER_ALL_LINE => false,
        _ => stalled,
    });
    LogFacts {
        failure: failure_of(helper_log),
        saved,
        hooked: messages().any(|line| line.starts_with("hooked ")),
        early: early.unwrap_or(0),
        no_pipelines,
        full: messages().any(|line| line.ends_with(LIMIT_REACHED_LINE)),
    }
}

pub(super) struct Facts {
    snapshot: Option<Snapshot>,
    log: LogFacts,
    exit: Option<u32>,
    helper_log: bool,
    dll_log: bool,
    bytes_before: u64,
    bytes_after: u64,
    shaders_before: Option<usize>,
    shaders_after: Option<usize>,
    secs: Option<f64>,
}

// Returns the sentence a report shows for an exit code, or nothing for a normal or stopped exit.
fn exit_sentence(code: u32) -> Option<String> {
    match code {
        EXIT_OK | EXIT_STOPPED | LEFT_RUNNING | CANCELLED => None,
        DECLINED => Some("The Windows permission prompt for the recorder was declined.".to_string()),
        NOT_STARTED => Some("Windows could not start the recorder.".to_string()),
        MODDED => Some("Mods were on, so the recorder stayed out of the game.".to_string()),
        NEW_ANTI_CHEAT => Some("New anti-cheat files appeared in the game's folder, so recording was turned off.".to_string()),
        UNCHECKED => Some("The game's folder could not be checked for anti-cheat files.".to_string()),
        MISSING => Some("The recorder's files are missing from Peebify's folder, so it couldn't go into the game.".to_string()),
        KEPT_OUT => Some("The game answered but never ran the recorder's code, so it keeps the recorder out.".to_string()),
        other => Some(format!("The recorder helper stopped: {}.", explain_exit(other))),
    }
}

// Returns the report state for an exit where the recorder deliberately stayed out of the game.
fn left_out(code: u32) -> Option<&'static str> {
    match code {
        MODDED => Some("modded"),
        NEW_ANTI_CHEAT => Some("anti-cheat"),
        UNCHECKED => Some("unchecked"),
        MISSING => Some("missing"),
        KEPT_OUT => Some("kept-out"),
        _ => None,
    }
}

// Turns a session's facts into the report with its state, added count, error and skipped pipelines.
pub(super) fn build_report(facts: &Facts) -> Value {
    let (status, stage, saved, reported) = match &facts.snapshot {
        Some(s) => (s.status, s.stage, s.recorded, Some(s.error.clone()).filter(|e| !e.is_empty())),
        None => (STATUS_IDLE, STAGE_NONE, 0, None),
    };
    let limit = facts.snapshot.as_ref().map_or(0, |s| u64::from(s.limit_mb) << 20);
    let mut skipped = facts.snapshot.as_ref().map_or([0; SKIP_REASONS], |s| s.skipped);
    skipped[SKIP_BEFORE_RECORDER] = skipped[SKIP_BEFORE_RECORDER].max(facts.log.early);
    let added = match (facts.shaders_before, facts.shaders_after) {
        (Some(before), Some(after)) => after.saturating_sub(before),
        _ => saved.max(facts.log.saved) as usize,
    };
    let hooked = stage >= STAGE_HOOKED || status == STATUS_RECORDING || facts.log.hooked;
    let attached = hooked
        || stage > STAGE_NONE
        || status == STATUS_ATTACHED
        || facts.dll_log
        || facts.bytes_after > facts.bytes_before;
    let exited = facts.exit.and_then(exit_sentence);
    let error = reported
        .filter(|_| status == STATUS_FAILED)
        .or_else(|| facts.log.failure.clone())
        .or_else(|| exited.clone());
    let stopped = status == STATUS_STOPPED || facts.exit == Some(EXIT_STOPPED);
    let full = facts.log.full || (hooked && limit > 0 && facts.bytes_after >= limit);
    let short = facts.secs.is_some_and(|secs| secs < SHORTEST_JUDGED_SECS);
    let say = |text: &str| Some(text.to_string());
    let (state, error) = if let Some(state) = facts.exit.and_then(left_out) {
        (state, exited)
    } else if hooked && facts.log.no_pipelines && error.is_none() {
        ("no-pipelines", None)
    } else if added > 0 {
        ("recorded", error)
    } else if full && error.is_none() {
        ("full", None)
    } else if hooked && error.is_none() {
        ("nothing-new", None)
    } else if stopped && error.is_none() {
        ("stopped", None)
    } else if exited.is_some() && !facts.helper_log {
        ("helper-exited", error)
    } else if error.is_some() {
        ("failed", error)
    } else if short && (attached || facts.helper_log || status != STATUS_IDLE) {
        ("too-short", None)
    } else if attached {
        ("not-hooked", say("The game never used the Direct3D version the recorder watches."))
    } else if !facts.helper_log && status == STATUS_IDLE {
        ("not-started", say("The recorder helper never started. The Windows prompt may have been declined, or the helper is out of date."))
    } else {
        ("not-attached", say("The recorder could not get into the game. The game's protection or Windows may have blocked it; recorder-helper.log has the steps."))
    };
    json!({
        "attached": attached,
        "status": state,
        "added": added,
        "total": facts.shaders_after.unwrap_or(0),
        "error": error,
        "skipped": {
            "beforeRecorder": skipped[SKIP_BEFORE_RECORDER],
            "unsupported": skipped[SKIP_UNSUPPORTED],
            "unreadable": skipped[SKIP_UNREADABLE],
            "queueFull": skipped[SKIP_QUEUE_FULL],
        },
    })
}

// Builds the sentence listing how many pipelines were left out and why, or nothing when none were.
pub(super) fn skip_sentence(report: &Value) -> Option<String> {
    let count = |name: &str| report["skipped"][name].as_u64().unwrap_or(0);
    let parts: Vec<String> = [
        ("beforeRecorder", "were made with a root signature from before the recorder attached"),
        ("unsupported", "use something a recording can't hold"),
        ("unreadable", "could not be read"),
        ("queueFull", "came while the recorder's queue was full"),
    ]
    .into_iter()
    .filter(|(name, _)| count(name) > 0)
    .map(|(name, words)| format!("{} {words}", count(name)))
    .collect();
    (!parts.is_empty()).then(|| format!("pipelines left out of the recording: {}", parts.join(", ")))
}

// Turns log bytes into text, dropping the first partial line when the read started mid-line.
fn recent_text(mut bytes: Vec<u8>, trim_first_line: bool) -> String {
    if trim_first_line {
        let skip = bytes.iter().position(|b| *b == b'\n').map_or(bytes.len(), |at| at + 1);
        bytes.drain(..skip);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

// Reads the tail of a log written since the launch, or nothing when it was not touched since then.
fn read_log(path: &Path, since: SystemTime, start: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.modified().is_ok_and(|written| written >= since) {
        return None;
    }
    let length = meta.len();
    let begin = if start > length { 0 } else { start };
    let from = begin.max(length.saturating_sub(LOG_READ_LIMIT));
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut bytes = Vec::new();
    file.take(LOG_READ_LIMIT).read_to_end(&mut bytes).ok()?;
    Some(recent_text(bytes, from > begin))
}

// Gathers the logs, recording size and shader count after the game closes into report facts.
pub(super) fn facts_for(dir: &Path, snapshot: Option<Snapshot>, exit: Option<u32>, baseline: Baseline) -> Facts {
    let helper_log = read_log(&dir.join(LOG_NAME), baseline.since, 0);
    let dll_log = read_log(&dir.join(DLL_LOG_NAME), baseline.since, baseline.dll_log_start).filter(|text| !text.trim().is_empty());
    let recording = dir.join(library::RECORDING_FILE);
    let readable = std::fs::metadata(&recording).is_ok_and(|meta| meta.len() > 0);
    Facts {
        snapshot,
        log: log_facts(helper_log.as_deref().unwrap_or(""), dll_log.as_deref().unwrap_or("")),
        exit,
        helper_log: helper_log.is_some(),
        dll_log: dll_log.is_some(),
        bytes_before: baseline.bytes,
        bytes_after: file_len(&recording),
        shaders_before: baseline.shaders,
        shaders_after: readable.then(|| library::Library::pack_shaders(dir, library::RECORDING_FILE)),
        secs: (baseline.since != UNIX_EPOCH)
            .then(|| baseline.since.elapsed().map_or(0.0, |lasted| lasted.as_secs_f64())),
    }
}

// Tells whether the recorder failed to get into the game, or nothing when the report cannot say.
pub(super) fn recorder_missed(payload: &Value) -> Option<bool> {
    if payload["attached"] == Value::Bool(true) {
        return Some(false);
    }
    let status = payload["status"].as_str().unwrap_or_default();
    matches!(status, "not-attached" | "not-started" | "helper-exited" | "failed").then_some(true)
}

// Builds the event payload the page gets for a finished recording session.
pub(super) fn recorded_payload(game_id: &str, report: &Value, api: Option<&str>) -> Value {
    let added = report.get("added").and_then(Value::as_u64).unwrap_or(0);
    let total = report.get("total").and_then(Value::as_u64).unwrap_or(0);
    let attached = report.get("attached").and_then(Value::as_bool).unwrap_or(false) || added > 0;
    let error = report.get("error").and_then(Value::as_str).filter(|e| !e.is_empty());
    let status = report.get("status").and_then(Value::as_str).unwrap_or_default();
    let before_recorder = report.pointer("/skipped/beforeRecorder").and_then(Value::as_u64).unwrap_or(0);
    json!({
        "gameId": game_id,
        "added": added,
        "total": total,
        "attached": attached,
        "error": error,
        "status": status,
        "api": api,
        "beforeRecorder": before_recorder,
    })
}

// ------------ Shader Recorder Anti-Cheat Markers ------------
// The anti-cheat files in a game's install that the person accepted by turning recording on. The recorder helper reads
// the whole folder again before every attach, and one that appeared since turns recording off until confirmed again.

const MARKERS_FILE: &str = "recorder-markers.json";

enum Check {
    Clear,
    Added(Vec<String>),
    Unchecked,
    Lost,
}

#[derive(Debug, PartialEq)]
enum Markers {
    Accepted(BTreeSet<String>),
    Pending,
    Lost,
}

#[derive(Debug, PartialEq)]
enum Unaccepted {
    Unchecked,
    Lost,
}

// ------------ The Whole Walk ------------
// Every name under the install root, through folder links, matched against the markers by name alone, one walk per disk
// at a time. A walk that can't read a folder or link, or doesn't finish within its wait, never clears.

// Returns the anti-cheats found under the install root, or nothing when the walk does not finish in time.
fn walk(root: &Path, wait: Duration) -> Option<BTreeSet<String>> {
    match MarkerWalk::start(root, wait).wait_for(wait) {
        Walked::Finished(found) => Some(found),
        Walked::Pending | Walked::Unfinished => None,
    }
}

// ------------ What Was Accepted ------------
// Beside the shader state: the anti-cheats found at the opt-in, or a pending note owing that walk to the next launch.
// An older file's stamp is left unread. A missing or damaged file accepts nothing: recording turns off and asks again.

// Reads the markers file as JSON, or nothing when it is missing or unreadable.
fn read_markers(dir: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(dir.join(MARKERS_FILE)).ok()?).ok()
}

// Reads what the markers file says, taking a missing, unreadable or malformed file as lost.
fn read_saved(dir: &Path) -> Markers {
    let Some(value) = read_markers(dir) else {
        return Markers::Lost;
    };
    if value.get("pending") == Some(&Value::Bool(true)) {
        return Markers::Pending;
    }
    let ids = value.get("accepted").and_then(Value::as_array).and_then(|ids| {
        ids.iter().map(|id| id.as_str().map(str::to_string)).collect::<Option<BTreeSet<String>>>()
    });
    ids.map_or(Markers::Lost, Markers::Accepted)
}

// Saves the markers file, logging a warning when it cannot.
fn save_markers(dir: &Path, value: &Value) {
    let saved = std::fs::create_dir_all(dir)
        .map_err(|e| e.to_string())
        .and_then(|()| fs_util::write_atomic(&dir.join(MARKERS_FILE), value.to_string().as_bytes()));
    if let Err(e) = saved {
        log::warn!("shaders: could not save the anti-cheat files accepted for recording: {e}");
    }
}

// Saves the anti-cheats accepted for the game.
fn save_accepted(dir: &Path, ids: &BTreeSet<String>) {
    save_markers(dir, &json!({ "accepted": ids }));
}

// Saves a note that the next launch walks the install and accepts what it finds.
fn save_pending(dir: &Path) {
    save_markers(dir, &json!({ "pending": true }));
}

// Tells whether recording was turned off because the accepted anti-cheats were lost, so the row asks again.
pub(super) fn asks_again(dir: &Path) -> bool {
    read_markers(dir).is_some_and(|value| value.get("again") == Some(&Value::Bool(true)))
}

// Returns the anti-cheat names joined for the log, or none when there are none.
fn named(ids: &BTreeSet<String>) -> String {
    if ids.is_empty() {
        "none".to_string()
    } else {
        ids.iter().cloned().collect::<Vec<_>>().join(", ")
    }
}

// Logs and saves the anti-cheats found as the ones accepted for recording.
fn accept_found(game_id: &str, dir: &Path, found: &BTreeSet<String>) {
    log::info!("shaders: {game_id} is recorded with these anti-cheat files in its folder: {}", named(found));
    save_accepted(dir, found);
}

// Saves the anti-cheats found when recording is turned on, or a pending note so a launch checks again.
fn accept_dirs(game_id: &str, dir: &Path, root: &Path, wait: Duration) {
    match walk(root, wait) {
        Some(ids) => {
            log::info!("shaders: recording {game_id} was turned on with these anti-cheat files in its folder: {}", named(&ids));
            save_accepted(dir, &ids);
        }
        None => {
            log::warn!("shaders: {game_id}'s folder could not be checked for anti-cheat files, so it is checked again at launch");
            save_pending(dir);
        }
    }
}

// Tells whether anti-cheats appeared in the install that were not accepted, taking the snapshot a pending note owes.
fn check_dirs(game_id: &str, dir: &Path, root: &Path, wait: Duration) -> Check {
    let accepted = match read_saved(dir) {
        Markers::Lost => return Check::Lost,
        Markers::Pending => None,
        Markers::Accepted(ids) => Some(ids),
    };
    let Some(found) = walk(root, wait) else {
        log::warn!("shaders: {game_id}'s folder could not be checked for anti-cheat files");
        return Check::Unchecked;
    };
    let Some(accepted) = accepted else {
        accept_found(game_id, dir, &found);
        return Check::Clear;
    };
    let added: Vec<String> = found.difference(&accepted).cloned().collect();
    if added.is_empty() {
        Check::Clear
    } else {
        Check::Added(added)
    }
}

// Returns the accepted anti-cheats, walking the install when a pending note owes the snapshot.
fn accepted_dirs(game_id: &str, dir: &Path, root: &Path, wait: Duration) -> Result<BTreeSet<String>, Unaccepted> {
    match read_saved(dir) {
        Markers::Accepted(ids) => return Ok(ids),
        Markers::Lost => return Err(Unaccepted::Lost),
        Markers::Pending => {}
    }
    let Some(found) = walk(root, wait) else {
        log::warn!("shaders: {game_id}'s folder could not be checked for anti-cheat files");
        return Err(Unaccepted::Unchecked);
    };
    accept_found(game_id, dir, &found);
    Ok(found)
}

// Returns the anti-cheats accepted for the game to hand to the recorder helper, or why there are none.
fn accepted(game_id: &str, dir: &Path, root: &Path) -> Result<BTreeSet<String>, Unaccepted> {
    accepted_dirs(game_id, dir, root, MARKER_WAIT)
}

// Turns recording and the traversal fix off for a game whose accepted anti-cheats were lost, so its row asks again.
fn ask_again(app: &App, game_id: &str, dir: &Path) {
    save_markers(dir, &json!({ "again": true }));
    turn_off(app, game_id);
    log::warn!(
        "shaders: the anti-cheat files accepted for recording {game_id} are missing or damaged, so recording and the \
         traversal fix are turned off until they are turned on again"
    );
}

// Turns recording and the fix off for a game whose accepted anti-cheats were lost, asking again where it recorded.
fn lost_consent(app: &App, game_id: &str, dir: &Path) {
    if opted_in(app, game_id) {
        return ask_again(app, game_id, dir);
    }
    turn_off(app, game_id);
    log::warn!(
        "shaders: the anti-cheat files accepted for {game_id}'s traversal fix are missing or damaged, so it is turned \
         off until it is turned on again"
    );
}

// Turns recording and the traversal fix off for the game in the config and tells the settings page.
fn turn_off(app: &App, game_id: &str) {
    let key = opt_in_key(game_id);
    config::set_config_value(app, &key, Value::Bool(false));
    let _ = app.emit("settings-changed", json!({ "key": key, "value": false }));
    let key = traversal_key(game_id);
    if drop_switch(&app.backend().config, &key) {
        let _ = app.emit("settings-changed", json!({ "key": key, "value": false }));
    }
}

// Returns the config key that holds the game's recording opt-in.
fn opt_in_key(game_id: &str) -> String {
    format!("games.{game_id}.shaderRecord")
}

// Turns a switch off in the config and tells whether it was on.
fn drop_switch(config: &Arc<config::LauncherConfig>, key: &str) -> bool {
    let was_on = config.get(key) == Value::Bool(true);
    if was_on {
        config.set(key, Value::Bool(false));
    }
    was_on
}

// Turns the recording opt-in off in the config and tells whether it was on.
fn drop_opt_in(config: &Arc<config::LauncherConfig>, game_id: &str) -> bool {
    drop_switch(config, &opt_in_key(game_id))
}

// Turns recording and the traversal fix off for an uninstalled game, so a reinstall asks again.
pub fn forget_opt_in(app: &App, game_id: &str) {
    let config = &app.backend().config;
    if drop_opt_in(config, game_id) {
        let _ = app.emit("settings-changed", json!({ "key": opt_in_key(game_id), "value": false }));
        log::info!("shaders: {game_id} was uninstalled, so recording it is turned off until it is turned on again");
    }
    if drop_switch(config, &traversal_key(game_id)) {
        let _ = app.emit("settings-changed", json!({ "key": traversal_key(game_id), "value": false }));
        log::info!("shaders: {game_id} was uninstalled, so its traversal fix is off until it is turned on again");
    }
}

// ------------ When The Launcher Checks ------------
// Turning recording or the traversal fix on takes the snapshot, which a launch hands to the helper; an update or repair
// by Peebify checks again, so a new anti-cheat turns both off at once. Turning one off asks for a yes again.

// Returns the game's install folder when the game has shaders, or nothing.
async fn install_root(app: &App, game_id: &str) -> Option<PathBuf> {
    let profile = game_profiles::profile(game_id);
    game_profiles::shader_profile(profile)?;
    app.backend().game.resolve_install_root(game_id, profile).await
}

// Notes the consent at once, then takes the anti-cheat snapshot in the background as recording or the fix is turned on.
pub fn accept_now(app: &App, game_id: &str) {
    let (app, game_id) = (app.clone(), game_id.to_string());
    host::spawn(async move {
        let dir = status::game_dir(&app, &game_id);
        save_pending(&dir);
        let Some(root) = install_root(&app, &game_id).await else {
            return;
        };
        let _ = host::spawn_blocking(move || accept_dirs(&game_id, &dir, &root, MARKER_WAIT)).await;
    });
}

// Checks an opted-in game after an update or repair and turns recording and the fix off if a new anti-cheat appeared.
pub(super) async fn after_update(app: &App, game_id: &str) {
    let recorded = opted_in(app, game_id);
    if !recorded && !traversal_opted_in(app, game_id) {
        return;
    }
    let Some(root) = install_root(app, game_id).await else {
        return;
    };
    let (id, dir) = (game_id.to_string(), status::game_dir(app, game_id));
    let checked = dir.clone();
    match host::spawn_blocking(move || check_dirs(&id, &checked, &root, MARKER_WAIT)).await {
        Ok(Check::Added(added)) => {
            revoke(app, game_id, &added.join(", "));
            stop(app, game_id, NEW_ANTI_CHEAT_REASON);
            stop_traversal(app, game_id, NEW_ANTI_CHEAT_REASON);
            if recorded {
                let _ = app.emit(RECORDED_EVENT, recorded_payload(game_id, &json!({ "status": "anti-cheat" }), None));
            }
        }
        Ok(Check::Lost) => {
            lost_consent(app, game_id, &dir);
            stop(app, game_id, LOST_REASON);
            stop_traversal(app, game_id, LOST_REASON);
        }
        _ => {}
    }
}

// Turns recording and the traversal fix off for a game that kept the recorder's hook out, and logs why.
fn shut_out(app: &App, game_id: &str) {
    turn_off(app, game_id);
    log::warn!("shaders: {game_id} kept the recorder's hook out, so its recording and traversal fix are turned off");
}

// Turns recording and the traversal fix off for the game, tells the settings page and logs which anti-cheats appeared.
pub(super) fn revoke(app: &App, game_id: &str, added: &str) {
    turn_off(app, game_id);
    log::warn!(
        "shaders: anti-cheat files that weren't there when recording {game_id} or its traversal fix was turned on \
         appeared in its folder ({added}), so both are turned off until the warning is confirmed again"
    );
}

// ------------ Tests ------------

#[cfg(test)]
pub(super) mod tests {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::Instant;

    use peebify_helpers::shaders::session::{EXIT_ANTI_CHEAT, EXIT_STOPPED, EXIT_UNCHECKED};

    use crate::backend::shaders::gpu;

    use super::{
        continue_session, end_lingering, kept_out_by_helper, lingering, release_reported, release_stale, watch_helper,
        Running, DECLINED, NEW_ANTI_CHEAT, UNCHECKED, *,
    };

    // ------------ Shader Recorder Tests ------------
    // When the recorder attaches and what keeps a game from recording, the saved verdict and policy, the helper's
    // arguments, where recordings live and what deleting them frees.

    #[test]
    fn the_recorder_watches_direct3d_12_or_vulkan_only_for_games_that_use_it() {
        assert_eq!(recorder_api("dx12"), "dx12");
        assert_eq!(recorder_api("vulkan"), "vulkan");
        assert_eq!(recorder_api("dx11"), "dx11");
        assert_eq!(recorder_api("anything"), "dx11");
    }

    #[test]
    fn the_recorder_never_attaches_to_a_game_on_an_api_it_cannot_record() {
        let (nvidia, amd) = (Some(gpu::caps(Vendor::Nvidia)), Some(gpu::caps(Vendor::Amd)));
        assert_eq!(block_of(true, "dx11", nvidia, true), None);
        assert_eq!(block_of(true, "dx12", nvidia, true), None);
        assert_eq!(block_of(true, "vulkan", nvidia, true), None, "NVIDIA records Vulkan through the layer");
        assert_eq!(block_of(true, "gl", nvidia, true), Some("notDirectX"));
        assert_eq!(block_of(true, "vulkan", amd, true), Some("gpu"), "Vulkan isn't recorded on AMD yet");
        assert_eq!(block_of(true, "vulkan", Some(gpu::caps(Vendor::Intel)), true), Some("gpu"));
        assert_eq!(block_of(true, "dx11", amd, true), None, "an AMD card records Direct3D 11 with its layouts");
        assert_eq!(block_of(true, "dx12", amd, true), None);
        assert_eq!(block_of(true, "dx12", Some(gpu::caps(Vendor::Intel)), true), None, "an Intel card records");
        assert_eq!(block_of(true, "dx11", Some(gpu::caps(Vendor::Other)), true), Some("gpu"));
        assert_eq!(block_of(true, "dx11", None, true), Some("gpu"));
        assert_eq!(block_of(false, "dx11", nvidia, true), Some("notDirectX"));
        let records = Caps { record: true, ..gpu::caps(Vendor::Other) };
        assert_eq!(block_of(true, "dx11", Some(records), true), None, "the capability decides, not the vendor");
    }

    #[test]
    fn the_layers_variable_is_set_only_after_a_passing_folder_check_and_a_registered_layer() {
        let env = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let both: Vec<(String, String)> = env(&[(VK_RECORD_ENV, "1"), (VK_RECORD_GAME_ENV, "endfield-cn")]);
        assert_eq!(launch_env("endfield-cn", true), both, "the layer also learns whose section it reads");
        assert!(launch_env("endfield-cn", false).is_empty());
        assert_eq!(launch_verdict(&Check::Clear), Ok(()));
        let kept = |check: Check| launch_verdict(&check).map_err(|(code, _)| code);
        assert_eq!(kept(Check::Added(vec!["ace".to_string()])), Err(NEW_ANTI_CHEAT));
        assert_eq!(kept(Check::Unchecked), Err(UNCHECKED));
        assert_eq!(kept(Check::Lost), Err(LOST));

        let session: Box<Session> = Box::new(unsafe { std::mem::zeroed() });
        session.initialize();
        assert!(!layer_live(&session), "no helper registered the layer");
        session.vk_layer_helper.store(std::process::id(), Ordering::Release);
        assert!(layer_live(&session), "a running helper holds it");
        session.vk_layer_helper.store(u32::MAX - 1, Ordering::Release);
        assert!(!layer_live(&session), "a helper that is gone left nothing to keep");
    }

    #[test]
    fn what_keeps_a_game_from_recording_is_told_most_lasting_first() {
        let (nvidia, amd) = (Some(gpu::caps(Vendor::Nvidia)), Some(gpu::caps(Vendor::Amd)));
        let other = Some(gpu::caps(Vendor::Other));
        assert_eq!(block_of(true, "gl", amd, false), Some("notDirectX"), "a game on another API never records");
        assert_eq!(block_of(true, "vulkan", amd, false), Some("gpu"), "a card that can't record Vulkan");
        assert_eq!(
            block_of(true, "dx12", other, false),
            Some("gpu"),
            "a card that can't record, whatever peebify.net says"
        );
        assert_eq!(block_of(true, "dx12", nvidia, false), Some("blocked"));
        assert_eq!(block_of(true, "dx11", amd, false), Some("blocked"));
    }

    #[test]
    fn only_a_card_that_compiles_a_vertex_shader_per_layout_has_the_recorder_save_layouts() {
        assert!(saves_layouts(gpu::caps(Vendor::Amd)));
        assert!(!saves_layouts(gpu::caps(Vendor::Nvidia)), "NVIDIA's recorder hooks what it always did");
        assert!(!saves_layouts(gpu::caps(Vendor::Intel)), "Intel warms every Direct3D 11 stage, as NVIDIA does");
        assert!(!saves_layouts(gpu::caps(Vendor::Other)), "a card that doesn't record");
    }

    #[test]
    fn a_session_on_any_card_but_nvidia_is_marked_so_an_intel_recording_stays_on_this_pc() {
        assert_eq!(session_flags(false, Some(Vendor::Nvidia)), 0);
        assert_eq!(session_flags(false, Some(Vendor::Intel)), SESSION_OTHER_GPU, "kept off peebify.net");
        assert_eq!(session_flags(false, Some(Vendor::Amd)), SESSION_OTHER_GPU, "AMD shares its layouts alone");
        assert_eq!(session_flags(true, Some(Vendor::Intel)), SESSION_OTHER_GPU | SESSION_LAYERS);
        assert_eq!(session_flags(false, None), SESSION_OTHER_GPU, "no card known");
        assert!(!saves_layouts(gpu::caps(Vendor::Intel)), "so an Intel session has no layouts to share either");
    }

    #[test]
    fn the_saved_verdict_keeps_only_the_recorder_and_traversal_switches_with_their_defaults_written_out() {
        let policy = json!({
            "features": { "shaderRecorder": false, "clipRecording": false, "traversalFix": false },
            "shaders": { "recorderBlocked": ["hsr", 7], "sharing": false, "traversalBlocked": ["wuwa"] },
            "minimumVersion": "9.9.9"
        });
        let kept = json!({
            "features": { "shaderRecorder": false, "traversalFix": false },
            "shaders": { "recorderBlocked": ["hsr"], "traversalBlocked": ["wuwa"] },
        });
        assert_eq!(verdict_of(&policy), kept);
        let open = json!({
            "features": { "shaderRecorder": true, "traversalFix": true },
            "shaders": { "recorderBlocked": [], "traversalBlocked": [] },
        });
        assert_eq!(verdict_of(&json!({})), open);
        assert_eq!(verdict_of(&json!({ "features": { "shaderRecorder": "no" } }))["features"]["shaderRecorder"], true);
    }

    #[test]
    fn a_saved_verdict_is_read_strictly_and_anything_unreadable_means_blocked() {
        let dir = scratch("verdict-read");
        let path = dir.join(VERDICT_FILE);
        assert_eq!(read_verdict(&path), Saved::Missing);
        std::fs::write(
            &path,
            r#"{"features":{"shaderRecorder":true},"shaders":{"recorderBlocked":["bd2"]},"extra":1}"#,
        )
        .unwrap();
        let kept = |traversal: Value, blocked: Value| {
            json!({
                "features": { "shaderRecorder": true, "traversalFix": traversal },
                "shaders": { "recorderBlocked": ["bd2"], "traversalBlocked": blocked },
            })
        };
        assert_eq!(read_verdict(&path), Saved::Verdict(kept(json!(true), json!([]))), "saved before the fix");
        let both = r#"{"features":{"shaderRecorder":true,"traversalFix":false},
            "shaders":{"recorderBlocked":["bd2"],"traversalBlocked":["nte"]}}"#;
        std::fs::write(&path, both).unwrap();
        assert_eq!(read_verdict(&path), Saved::Verdict(kept(json!(false), json!(["nte"]))));
        for bad in [
            "",
            "{\"features\":",
            "[]",
            r#"{"features":{"shaderRecorder":true}}"#,
            r#"{"features":{"shaderRecorder":"yes"},"shaders":{"recorderBlocked":[]}}"#,
            r#"{"features":{"shaderRecorder":true},"shaders":{"recorderBlocked":[5]}}"#,
            r#"{"features":{"shaderRecorder":true,"traversalFix":true},"shaders":{"recorderBlocked":[]}}"#,
            r#"{"features":{"shaderRecorder":true},"shaders":{"recorderBlocked":[],"traversalBlocked":[5]}}"#,
        ] {
            std::fs::write(&path, bad).unwrap();
            assert_eq!(read_verdict(&path), Saved::Malformed, "{bad}");
        }
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(read_verdict(&path), Saved::Malformed, "a folder in its place can't be read");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_policy_follows_the_saved_verdict_until_a_live_one_replaces_it() {
        let dir = scratch("verdict-seed");
        let nothing = Policy::new();
        seed_verdict(&nothing, &dir);
        assert!(nothing.shader_recorder("bd2"), "nothing was saved yet");

        save_verdict(&dir, &json!({ "shaders": { "recorderBlocked": ["bd2"], "sharing": false } }));
        let saved = Policy::new();
        seed_verdict(&saved, &dir);
        assert!(!saved.shader_recorder("bd2") && saved.shader_recorder("re1999"));
        assert!(saved.traversal_fix("bd2"), "the fix has its own list");
        assert!(saved.shader_sharing(), "only the recorder switches are kept");

        save_verdict(&dir, &json!({ "shaders": { "traversalBlocked": ["wuwa"] } }));
        let traversal = Policy::new();
        seed_verdict(&traversal, &dir);
        assert!(!traversal.traversal_fix("wuwa") && traversal.traversal_fix("nte"));
        assert!(traversal.shader_recorder("wuwa"), "the recorder has its own list");

        std::fs::write(dir.join(VERDICT_FILE), b"{\"features\": {").unwrap();
        let broken = Policy::new();
        seed_verdict(&broken, &dir);
        assert!(!broken.shader_recorder("re1999"), "a damaged verdict blocks every game");
        assert!(!broken.traversal_fix("re1999"), "and the traversal fix everywhere");
        assert!(dir.join(VERDICT_FILE).exists(), "and keeps blocking on the next start");

        save_verdict(&dir, &json!({ "features": { "shaderRecorder": true } }));
        let live = Policy::new();
        seed_verdict(&live, &dir);
        assert!(live.shader_recorder("bd2") && live.shader_recorder("re1999"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_games_marked_as_administrator_get_an_elevated_helper() {
        assert!(needs_admin(&json!({ "shaders": { "engine": "unity", "admin": true } })));
        assert!(!needs_admin(&json!({ "shaders": { "engine": "unity" } })));
        assert!(
            !needs_admin(&json!({ "shaders": { "admin": true } })),
            "an entry without a known engine isn't a shaders profile"
        );
        assert!(!needs_admin(&json!({})));
    }

    #[test]
    fn the_helper_is_told_the_main_window_class_of_the_games_engine() {
        let unreal = json!({ "shaders": { "engine": "unreal", "api": "dx12" } });
        assert_eq!(window_args(&unreal), ["--window", "UnrealWindow"]);
        assert_eq!(window_args(&json!({ "shaders": { "engine": "unity" } })), ["--window", "UnityWndClass"]);
        assert!(window_args(&json!({})).is_empty());
        assert_eq!(
            window_args(game_profiles::profile("wuwa")),
            ["--window", "UnrealWindow"],
            "from the profile's engine"
        );
    }

    #[test]
    fn the_recording_lives_in_the_games_data_folder() {
        let dir = Path::new("data").join("shaders").join("bd2");
        assert_eq!(recording_path(&dir), dir.join("recording.pack"));
    }

    #[test]
    fn a_session_published_with_the_subst_drive_resolved_still_belongs_to_the_game() {
        let dir = Path::new(r"S:\Peebify\shaders\bd2");
        let subst = |path: &Path| PathBuf::from(path.to_string_lossy().replacen(r"S:\", r"D:\Real\", 1));
        let resolved = r"D:\Real\Peebify\shaders\bd2\recording.pack";
        assert!(records_into(Some(resolved), dir, subst), "the path the helper was given");
        assert!(records_into(Some(r"S:\Peebify\shaders\bd2\recording.pack"), dir, subst));
        assert!(!records_into(Some(r"D:\Real\Peebify\shaders\hsr\recording.pack"), dir, subst), "another game");
        assert!(!records_into(None, dir, subst));
        assert!(records_into(Some(r"S:\Peebify\shaders\bd2\recording.pack"), dir, Path::to_path_buf), "no subst drive");
    }

    pub(crate) fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-recorder-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_recording_set_aside_counts_on_disk_until_delete_removes_it() {
        use peebify_helpers::shaders::session::RECORDING_ASIDE_SUFFIX;
        let aside = format!("{}{RECORDING_ASIDE_SUFFIX}", library::RECORDING_FILE);
        assert_eq!(library::RECORDING_ASIDE_FILE, aside, "the name the recorder sets a damaged recording aside under");
        let dir = scratch("aside");
        std::fs::write(recording_path(&dir), vec![1u8; 300]).unwrap();
        std::fs::write(dir.join(library::RECORDING_ASIDE_FILE), vec![2u8; 700]).unwrap();
        std::fs::write(dir.join(library::SHARED_FILE), vec![3u8; 50]).unwrap();
        assert_eq!(status::recording_bytes(&dir), 1000);
        delete_recording(&dir);
        assert!(!dir.join(library::RECORDING_ASIDE_FILE).exists() && !recording_path(&dir).exists());
        assert_eq!(status::recording_bytes(&dir), 0);
        assert!(dir.join(library::SHARED_FILE).exists(), "shared shaders are not the recording");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_proxy_dll_or_reshade_beside_the_game_counts_as_a_graphics_layer() {
        let (clean, proxied, shaded) = (scratch("layers-clean"), scratch("layers-dxgi"), scratch("layers-reshade"));
        std::fs::write(clean.join("Game.exe"), b"exe").unwrap();
        std::fs::write(proxied.join("dxgi.dll"), b"dll").unwrap();
        std::fs::write(shaded.join("ReShade.ini"), b"[GENERAL]").unwrap();
        assert!(!layers_beside(&[clean.clone()]));
        assert!(layers_beside(&[clean.clone(), proxied.clone()]));
        assert!(layers_beside(&[shaded.clone()]));
        assert!(!layers_beside(&[]));
        for dir in [clean, proxied, shaded] {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    fn blank_session() -> Box<Session> {
        let session: Box<Session> = Box::new(unsafe { core::mem::zeroed() });
        session.initialize();
        session
    }

    #[test]
    fn the_live_answer_is_empty_once_the_game_is_gone_and_counts_the_recordings_total_while_it_runs() {
        let session = blank_session();
        session.status.store(STATUS_RECORDING, Ordering::Relaxed);
        session.recorded.store(5, Ordering::Relaxed);
        assert_eq!(status_value(&session, false, true, || false, |new| 10 + new, || 99), Value::Null);
        let live = status_value(&session, true, true, || false, |new| 10 + new, || 99);
        assert_eq!(live["phase"], "recording");
        assert_eq!((live["total"].clone(), live["newShaders"].clone()), (json!(15), json!(5)), "held 10, 5 new");
        assert_eq!(status_value(&session, true, true, || true, |new| new, || 0)["phase"], "full");
    }

    #[test]
    fn a_kept_failure_is_shown_after_the_game_is_gone_with_the_recordings_own_count() {
        let session = blank_session();
        session.fail("it went wrong");
        session.recorded.store(5, Ordering::Relaxed);
        let kept = status_value(&session, false, true, || true, |new| new, || 12);
        assert_eq!((kept["phase"].as_str(), kept["hooked"].as_bool()), (Some("failed"), Some(false)));
        assert!(kept.get("error").is_none(), "the recorder's own words stay in the logs");
        assert_eq!((kept["total"].clone(), kept["newShaders"].clone()), (json!(12), json!(0)));
        assert_eq!(status_value(&session, false, false, || false, |new| new, || 12), Value::Null);
        session.dll_stage.store(STAGE_HOOKED, Ordering::Relaxed);
        assert_eq!(
            status_value(&session, false, true, || false, |new| new, || 12)["hooked"],
            true,
            "it failed while recording"
        );
    }

    #[test]
    fn each_recorder_status_has_its_phase_and_the_size_limit_pauses_only_a_recorder_in_the_game() {
        use peebify_helpers::shaders::session::{STATUS_IDLE, STATUS_WAITING};
        let table = [
            (STATUS_IDLE, false, "waiting"),
            (STATUS_WAITING, true, "waiting"),
            (STATUS_INJECTING, true, "attaching"),
            (STATUS_ATTACHED, false, "attached"),
            (STATUS_ATTACHED, true, "full"),
            (STATUS_RECORDING, false, "recording"),
            (STATUS_RECORDING, true, "full"),
            (STATUS_FAILED, true, "failed"),
            (STATUS_STOPPED, true, "stopped"),
        ];
        for (status, full, want) in table {
            assert_eq!(phase(status, full), want, "status {status}, full {full}");
        }
    }

    #[test]
    fn a_recording_at_its_size_limit_is_full_and_no_limit_never_is() {
        let dir = scratch("at-limit");
        let session = blank_session();
        assert!(!at_limit(&session, &dir), "no limit");
        session.limit_mb.store(1, Ordering::Relaxed);
        assert!(!at_limit(&session, &dir), "no recording yet");
        std::fs::write(recording_path(&dir), vec![0u8; (1 << 20) - 1]).unwrap();
        assert!(!at_limit(&session, &dir));
        std::fs::write(recording_path(&dir), vec![0u8; 1 << 20]).unwrap();
        assert!(at_limit(&session, &dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_launch_waiting_for_its_game_shows_as_waiting_until_its_helper_ends_or_is_stopped() {
        let dir = scratch("waiting");
        let mut baseline = Baseline::unknown();
        baseline.shaders = Some(7);
        let held = Hold::new(&dir, None, false, None, baseline);
        let exit = Arc::clone(&held.exit);
        HOLDS.lock().insert("waiting-test".into(), held);
        let live = live_status(&dir, None);
        assert_eq!((live["phase"].as_str(), live["total"].as_u64()), (Some("waiting"), Some(7)));
        HOLDS.lock().get_mut("waiting-test").unwrap().reported = true;
        assert_eq!(live_status(&dir, None), Value::Null, "its game already closed and was reported");
        HOLDS.lock().get_mut("waiting-test").unwrap().reported = false;
        HOLDS.lock().get_mut("waiting-test").unwrap().stopped = true;
        assert_eq!(live_status(&dir, None), Value::Null, "stopped before the game came");
        assert!(!left_in_game(&dir), "nothing got into a game");
        HOLDS.lock().get_mut("waiting-test").unwrap().stopped = false;
        *exit.lock() = Some(0);
        assert_eq!(live_status(&dir, None), Value::Null, "the helper is done");
        HOLDS.lock().remove("waiting-test");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stopped_recording_stays_in_its_game_only_once_the_recorder_was_loaded_there() {
        use peebify_helpers::shaders::session::STAGE_MATCHED;
        let dir = Path::new("data").join("bd2");
        let finished = recording(&dir, own_created());
        assert!(!recorder_loaded(&finished, &dir), "the helper stopped before the recorder got in");
        finished.dll_stage.store(STAGE_MATCHED, Ordering::Relaxed);
        assert!(recorder_loaded(&finished, &dir));
        assert!(finished.finish(std::process::id()));
        assert!(recorder_loaded(&finished, &dir), "still loaded in the game after its helper ended");
        let theirs = recording(&Path::new("data").join("hsr"), own_created());
        theirs.dll_stage.store(STAGE_HOOKED, Ordering::Relaxed);
        assert!(!recorder_loaded(&theirs, &dir), "the session now records another game");
    }

    #[test]
    fn a_launcher_started_mid_session_reads_the_recording_once_for_its_baseline() {
        let dir = Path::new("data").join("baseline");
        let reads = std::cell::Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            40
        };
        assert_eq!(adopted_baseline(&dir, 7, 5, read), 35, "40 on disk, 5 of them from this session");
        assert_eq!(adopted_baseline(&dir, 7, 9, read), 35, "kept for the session");
        assert_eq!(reads.get(), 1);
        assert_eq!(adopted_baseline(&dir, 8, 0, read), 40, "another session reads again");
    }

    #[test]
    fn an_opened_session_recording_another_game_has_no_live_answer_for_this_one() {
        let session = blank_session();
        let (here, other) = (Path::new("data").join("bd2"), Path::new("data").join("endfield"));
        assert!(session.publish(std::process::id(), own_created(), &recording_path(&other).to_string_lossy()));
        session.status.store(STATUS_RECORDING, Ordering::Relaxed);
        assert_eq!(session_status(&session, &here, false, Some(3)), Value::Null);
        assert_eq!(session_status(&session, &other, false, Some(3))["phase"], "recording");
        session.fail("their failure");
        assert_eq!(session_status(&session, &here, false, None), Value::Null, "only a held session keeps its failure");
    }

    fn own_created() -> u64 {
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        peebify_helpers::common::process::process_created(unsafe { GetCurrentProcess() }).unwrap()
    }

    fn recording(dir: &Path, created: u64) -> Box<Session> {
        let session = blank_session();
        assert!(session.publish(std::process::id(), created, &recording_path(dir).to_string_lossy()));
        session
    }

    #[test]
    fn a_reused_pid_is_not_mistaken_for_a_live_recorder() {
        let dir = Path::new("data").join("bd2");
        assert!(game_alive(&recording(&dir, own_created())));
        assert!(!game_alive(&recording(&dir, own_created() + 1)), "same pid, another process");
        assert!(recording_into(&recording(&dir, own_created()), &dir));
        assert!(!recording_into(&recording(&dir, own_created() + 1), &dir));
        let finished = recording(&dir, own_created());
        assert!(finished.finish(std::process::id()));
        assert!(
            !game_alive(&finished) && !recording_into(&finished, &dir),
            "the helper cleared its game when it ended"
        );
    }

    #[test]
    fn a_report_reads_its_own_or_a_finished_session_but_not_another_games() {
        let (here, other) = (Path::new("data").join("bd2"), Path::new("data").join("endfield"));
        assert!(belongs(&recording(&here, 5), &here));
        assert!(!belongs(&recording(&other, 5), &here));
        let finished = recording(&other, 5);
        assert!(finished.finish(std::process::id()));
        assert!(belongs(&finished, &here));
    }

    #[test]
    fn a_session_left_by_an_earlier_launcher_is_taken_only_while_its_game_runs_and_for_a_known_game() {
        let games = || [("bd2", Path::new("data").join("bd2")), ("endfield", Path::new("data").join("endfield"))];
        let live = recording(&Path::new("data").join("endfield"), own_created());
        assert_eq!(leftover(&live, games()).map(|(id, _)| id), Some("endfield"));
        let reused = recording(&Path::new("data").join("endfield"), own_created() + 1);
        assert_eq!(leftover(&reused, games()), None, "the pid now belongs to another process");
        let unknown = recording(&Path::new("data").join("hsr"), own_created());
        assert_eq!(leftover(&unknown, games()), None);
        let broken = recording(&Path::new("data").join("bd2"), own_created());
        broken.magic.store(0, Ordering::Relaxed);
        assert_eq!(leftover(&broken, games()), None);
    }

    #[test]
    fn a_policy_change_stops_only_the_recordings_it_no_longer_allows_and_a_failed_fetch_keeps_a_block() {
        let policy = Policy::new();
        let live = || vec!["bd2".to_string(), "re1999".to_string()];
        assert!(revoked(live(), &policy).is_empty());
        assert!(policy.adopt(json!({ "shaders": { "recorderBlocked": ["bd2"] } })));
        assert_eq!(revoked(live(), &policy), ["bd2"]);
        assert!(!policy.adopt(json!("peebify.net could not be reached")), "a failed fetch adopts nothing");
        assert_eq!(revoked(live(), &policy), ["bd2"]);
        assert_eq!(refusal(true, policy.shader_recorder("bd2"), None, None), Some(BLOCKED));
        assert!(policy.adopt(json!({ "features": { "shaderRecorder": false } })));
        assert_eq!(revoked(live(), &policy), ["bd2", "re1999"]);
    }

    #[test]
    fn the_recheck_stops_for_an_opt_out_a_block_a_card_that_cannot_record_or_another_vendor() {
        let card = |vendor| Some((vendor, gpu::caps(vendor)));
        let (nvidia, amd, intel) = (card(Vendor::Nvidia), card(Vendor::Amd), card(Vendor::Intel));
        let from_nvidia = Some(Vendor::Nvidia);
        assert_eq!(refusal(true, true, nvidia, from_nvidia), None);
        assert_eq!(refusal(false, true, nvidia, from_nvidia), Some(TURNED_OFF));
        assert_eq!(refusal(true, false, nvidia, from_nvidia), Some(BLOCKED));
        assert_eq!(refusal(true, true, card(Vendor::Other), None), Some(NO_CARD));
        assert_eq!(refusal(true, true, intel, Some(Vendor::Intel)), None, "an Intel card records");
        assert_eq!(refusal(true, true, intel, from_nvidia), Some(NO_CARD), "NVIDIA to Intel");
        assert_eq!(refusal(true, true, amd, Some(Vendor::Amd)), None, "an AMD card records");
        assert_eq!(refusal(true, true, amd, from_nvidia), Some(NO_CARD), "NVIDIA to AMD");
        assert_eq!(refusal(true, true, nvidia, Some(Vendor::Amd)), Some(NO_CARD), "and AMD to NVIDIA");
        assert_eq!(refusal(true, true, amd, None), None, "a session taken over has no vendor to compare");
        assert_eq!(refusal(true, true, None, from_nvidia), None, "a card not read yet never stops a recording");
        assert_eq!(stop_signal_name("bd2"), "Local\\Peebify.ShaderRecorder.Stop.bd2");
    }

    #[test]
    fn the_traversal_fix_is_offered_for_direct3d_12_on_a_card_with_more_than_8_gb_unless_the_server_blocks_it() {
        let (big, eight) = (Some(12usize << 30), Some(8usize << 30));
        assert_eq!(traversal_block_of(true, big, true), None);
        assert_eq!(traversal_block_of(false, big, true), Some("notDx12"));
        assert_eq!(traversal_block_of(true, eight, true), Some("gpu"), "8 GB is not more than 8 GB");
        assert_eq!(traversal_block_of(true, None, true), Some("gpu"), "no card read, or one the recorder can't use");
        assert_eq!(traversal_block_of(true, big, false), Some("blocked"));
        assert_eq!(traversal_block_of(false, None, false), Some("notDx12"), "the first reason wins");
        assert_eq!(traversal_refusal(false, true), Some(TRAVERSAL_TURNED_OFF));
        assert_eq!(traversal_refusal(true, false), Some(TRAVERSAL_BLOCKED));
        assert_eq!(traversal_refusal(true, true), None);
        assert_eq!(traversal_key("wuwa-cn"), "games.wuwa-cn.shaderTraversal");
        assert_eq!(traversal_signal_name("nte"), "Local\\Peebify.ShaderRecorder.TraversalStop.nte");
    }

    #[test]
    fn a_helper_gets_the_traversal_arguments_only_for_the_jobs_it_carries() {
        assert!(job_args("nte", true, false).is_empty(), "a recording alone starts as before");
        let stop = traversal_signal_name("nte");
        assert_eq!(job_args("nte", false, true), ["--no-record", "--traversal", "--traversal-stop-event", &stop]);
        assert_eq!(job_args("nte", true, true), ["--traversal", "--traversal-stop-event", &stop]);
    }

    #[test]
    fn a_held_session_stays_while_either_job_goes_on_and_one_that_only_traverses_shows_no_recording() {
        let dir = scratch("hold-traversal");
        let mut held = Hold::new(&dir, None, false, None, Baseline::unknown()).carrying(true, true);
        assert_eq!(held.carries(), (true, true));
        held.stopped = true;
        assert!(!held.is_stale(&dir) && held.waiting(), "the traversal fix still goes on");
        held.traversal_stopped = true;
        assert!(held.is_stale(&dir) && !held.waiting());
        let fix_only = Hold::new(&dir, None, false, None, Baseline::unknown()).carrying(false, true);
        assert!(!fix_only.starting() && fix_only.waiting(), "nothing records, but its helper waits for the game");
        HOLDS.lock().insert("traversal-hold-test".into(), fix_only);
        assert_eq!(live_status(&dir, None), Value::Null, "the recording row shows nothing for it");
        assert!(!live_games().contains(&"traversal-hold-test".to_string()));
        assert!(traversal_games().contains(&"traversal-hold-test".to_string()));
        HOLDS.lock().remove("traversal-hold-test");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_traversal_fix_reports_what_it_placed_and_a_helper_carrying_only_it_is_released_like_a_reported_one() {
        use peebify_helpers::shaders::session::{MODE_NO_RECORD, MODE_TRAVERSAL, TRAVERSAL_HOOKED};
        let (dir, id) = (scratch("traversal-report"), "traversal-report-test");
        let view = SessionView::create_for_user_named(&section_name(id).unwrap()).unwrap();
        assert!(view.shared().publish(std::process::id(), own_created(), &recording_path(&dir).to_string_lossy()));
        view.shared().set_mode(MODE_TRAVERSAL | MODE_NO_RECORD);
        view.shared().traversal_stage.store(TRAVERSAL_HOOKED, Ordering::Relaxed);
        assert_eq!(session_status(view.shared(), &dir, true, None), Value::Null, "it records nothing");
        let held = Hold::new(&dir, Some(view), false, None, Baseline::unknown()).carrying(false, true);
        let exit = Arc::clone(&held.exit);
        HOLDS.lock().insert(id.into(), held);
        let idle = status::TraversalRun { active: false, placed: 0 };
        assert_eq!(traversal_report(id, &dir), Some(idle), "hooked, but no device ever qualified");
        assert!(HOLDS.lock()[id].reported, "a launch ends a helper left waiting for a restart");
        if let Some(view) = HOLDS.lock()[id].view.as_ref() {
            view.shared().traversal_stage.store(TRAVERSAL_ACTIVE, Ordering::Relaxed);
            view.shared().placed.store(3, Ordering::Relaxed);
        }
        *exit.lock() = Some(0);
        assert_eq!(traversal_report(id, &dir), Some(status::TraversalRun { active: true, placed: 3 }));
        assert!(!HOLDS.lock().contains_key(id), "its helper is done, so nothing is kept");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_held_session_is_stale_when_the_folder_differs_it_was_stopped_or_the_helper_has_exited() {
        let dir = Path::new("data").join("bd2");
        let mut held = Hold::new(&dir, None, false, None, Baseline::unknown());
        assert!(!held.is_stale(&dir) && held.live());
        assert!(held.is_stale(&Path::new("data").join("other")));
        held.stopped = true;
        assert!(held.is_stale(&dir));
        held.stopped = false;
        *held.exit.lock() = Some(0);
        assert!(held.is_stale(&dir) && !held.live());
        let left = Hold::new(&dir, None, true, Some(LEFT_RUNNING), Baseline::unknown());
        assert!(left.is_stale(&dir) && !left.live(), "a taken-over session is never continued by a launch");
    }

    #[test]
    fn a_helper_that_found_new_anti_cheat_or_could_not_check_the_folder_is_reported_as_a_launch_kept_out() {
        assert_eq!(kept_out_by_helper(EXIT_ANTI_CHEAT), NEW_ANTI_CHEAT);
        assert_eq!(kept_out_by_helper(EXIT_UNCHECKED), UNCHECKED);
        assert_eq!(kept_out_by_helper(EXIT_KEPT_OUT), KEPT_OUT);
        assert_eq!(kept_out_by_helper(EXIT_STOPPED), EXIT_STOPPED);
    }

    #[test]
    fn a_launch_that_fails_calls_off_its_recorder_so_no_helper_waits_and_no_session_is_kept() {
        let dir = scratch("cancel");
        let kept = || HOLDS.lock().contains_key("cancel-test");
        let held = Hold::new(&dir, None, false, None, Baseline::unknown());
        let exit = Arc::clone(&held.exit);
        HOLDS.lock().insert("cancel-test".into(), held);
        cancel("cancel-test");
        assert!(!kept(), "nothing is left to show a recorder failure on the card");
        assert_eq!(*exit.lock(), Some(CANCELLED));
        let raised = Signal::open_existing(&stop_signal_name("cancel-test")).is_ok_and(|signal| signal.wait(0));
        assert!(raised, "a helper running as administrator reads the stop from the game's own signal");
        with_stop_signal("cancel-test", Signal::reset);

        let finished = Hold::new(&dir, None, false, Some(DECLINED), Baseline::unknown());
        let exit = Arc::clone(&finished.exit);
        HOLDS.lock().insert("cancel-test".into(), finished);
        cancel("cancel-test");
        assert!(!kept());
        assert_eq!(*exit.lock(), Some(DECLINED), "a helper that has already exited keeps its own code");
        cancel("cancel-test");

        let waiting = Command::new("ping")
            .args(["-n", "30", "127.0.0.1"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(process::CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        let pid = waiting.id();
        let started = Instant::now();
        watch_helper("cancel-test".into(), Running::Plain(waiting), Arc::new(Mutex::new(Some(CANCELLED))), |_| ());
        assert!(started.elapsed() < HELPER_WATCH_STEP, "a called-off helper is ended at once");
        assert!(!peebify_helpers::common::process::process_alive(pid));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_a_helper_still_waiting_for_its_game_is_stopped_when_peebify_quits() {
        let dir = scratch("quit-waiting");
        let mut stopped = Hold::new(&dir, None, false, None, Baseline::unknown());
        stopped.stopped = true;
        let waiting = Hold::new(&dir, None, false, None, Baseline::unknown());
        assert!(waiting.waiting() && !stopped.waiting());
        assert!(!Hold::new(&dir, None, false, Some(0), Baseline::unknown()).waiting(), "its helper already ended");
        let session = SessionView::create_for_user_named(&section_name("quit-test").unwrap()).unwrap();
        assert!(session.shared().publish(std::process::id(), own_created(), &recording_path(&dir).to_string_lossy()));
        let in_game = Hold::new(&dir, Some(session), false, None, Baseline::unknown());
        assert!(!in_game.waiting(), "its recorder is in a running game, so it stays until the game closes");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_game_and_region_names_a_recorder_section_of_its_own() {
        let mut names = HashSet::new();
        for id in game_profiles::GAME_IDS {
            let name = section_name(id).unwrap_or_else(|| panic!("{id} can't name a kernel object"));
            assert_eq!(name.matches('\\').count(), 1, "only the namespace's own backslash");
            assert!(names.insert(name), "{id} shares a section with another game");
        }
        assert!(game_profiles::shader_game_ids().all(|id| section_name(id).is_some()));
        assert_eq!(section_name("genshin-cn").as_deref(), Some(r"Local\Peebify.ShaderRecorder.v3.genshin-cn"));
    }

    #[test]
    fn each_game_keeps_its_own_session_until_its_helper_is_done_and_its_report_is_read() {
        let (dir, other) = (scratch("hold-bd2"), scratch("hold-endfield"));
        let kept = |id: &str| HOLDS.lock().contains_key(id);
        let held = Hold::new(&dir, None, false, None, Baseline::now(&dir));
        let exit = Arc::clone(&held.exit);
        HOLDS.lock().insert("bd2".into(), held);
        HOLDS.lock().insert("endfield".into(), Hold::new(&other, None, false, None, Baseline::now(&other)));
        release_stale("endfield", &other);
        assert!(kept("bd2") && kept("endfield"), "launching another game never drops this one's session");

        session_report("bd2", &dir);
        assert!(kept("bd2"), "the helper is in its restart grace, so the session stays");
        assert!(HOLDS.lock()["bd2"].reported);
        release_stale("bd2", &dir);
        assert!(kept("bd2"));
        assert!(continue_session("bd2", &dir));
        assert!(!HOLDS.lock()["bd2"].reported);

        *exit.lock() = Some(0);
        release_stale("bd2", &dir);
        assert!(!kept("bd2") && kept("endfield"));

        HOLDS.lock().insert("bd2".into(), Hold::new(&dir, None, false, Some(DECLINED), Baseline::now(&dir)));
        assert_eq!(session_report("bd2", &dir)["status"], "helper-exited");
        assert!(!kept("bd2"), "a helper that has exited leaves nothing to keep");

        HOLDS.lock().remove("endfield");
        for dir in [dir, other] {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_session_whose_report_was_read_goes_as_soon_as_its_helper_exits_so_it_holds_no_shared_memory() {
        let (dir, other) = (scratch("release-reported"), scratch("release-waiting"));
        let kept = |id: &str| HOLDS.lock().contains_key(id);
        let mut reported = Hold::new(&dir, None, false, None, Baseline::unknown());
        reported.reported = true;
        let exit = Arc::clone(&reported.exit);
        HOLDS.lock().insert("release-reported".into(), reported);
        let waiting = Hold::new(&other, None, false, None, Baseline::unknown());
        let still = Arc::clone(&waiting.exit);
        HOLDS.lock().insert("release-waiting".into(), waiting);

        release_reported(&still);
        assert!(kept("release-waiting"), "its game has not closed yet, so its report is still to come");
        *exit.lock() = Some(0);
        release_reported(&exit);
        assert!(!kept("release-reported") && kept("release-waiting"));
        HOLDS.lock().remove("release-waiting");
        for dir in [dir, other] {
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn a_launch_ends_a_helper_left_only_in_its_restart_grace_and_keeps_one_still_waiting_for_the_game() {
        let dir = scratch("lingering");
        let kept = || HOLDS.lock().contains_key("lingering-test");
        HOLDS.lock().insert("lingering-test".into(), Hold::new(&dir, None, false, None, Baseline::unknown()));
        let wanted = (true, false);
        assert!(end_lingering("lingering-test", &dir, wanted) && kept(), "its game has not started, so it goes on");
        assert!(lingering("lingering-test", &dir, (true, true)).is_some(), "a launch that wants the traversal fix too");
        HOLDS.lock().get_mut("lingering-test").unwrap().stopped = true;
        assert!(lingering("lingering-test", &dir, (false, false)).is_none(), "a stopped recording is stale");
        HOLDS.lock().get_mut("lingering-test").unwrap().stopped = false;

        HOLDS.lock().get_mut("lingering-test").unwrap().reported = true;
        let exit = lingering("lingering-test", &dir, wanted).expect("its game already closed");
        let helper = std::thread::spawn(move || {
            std::thread::sleep(LINGER_END_STEP * 2);
            *exit.lock() = Some(EXIT_STOPPED);
        });
        assert!(end_lingering("lingering-test", &dir, wanted));
        assert!(!kept(), "a new helper starts in its place");
        helper.join().unwrap();
        with_stop_signal("lingering-test", Signal::reset);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_data_folder_reached_through_a_junction_is_given_to_the_recorder_at_its_final_path() {
        use peebify_helpers::common::process::open_unlinked;
        let folder = scratch("final-path");
        let (real, linked) = (folder.join("real"), folder.join("linked"));
        std::fs::create_dir_all(&real).unwrap();
        let made = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&linked)
            .arg(&real)
            .output()
            .is_ok_and(|out| out.status.success());
        if made {
            let given = final_recording(&recording_path(&linked));
            assert_eq!(given, final_recording(&recording_path(&real)));
            assert!(
                open_unlinked(&recording_path(&linked)).is_err(),
                "the recorder refuses the path through the junction"
            );
            assert!(open_unlinked(&given).is_ok(), "and opens the one it is given");
            assert!(records_into(Some(&given.to_string_lossy()), &linked, final_recording));
            assert!(records_into(Some(&recording_path(&linked).to_string_lossy()), &linked, final_recording));
        }
        let missing = folder.join("missing").join(library::RECORDING_FILE);
        assert_eq!(final_recording(&missing), missing, "a folder that isn't there keeps its path");
        let _ = std::fs::remove_dir_all(&folder);
    }
}

#[cfg(test)]
mod report_tests {
    use std::time::Duration;

    use super::*;
    use super::tests::scratch;

    // ------------ Shader Recorder Report Tests ------------
    // Full, recorded, stopped and failed sessions, skipped pipelines put into words, the recorder's log, and the
    // helper's exit codes and own words.

    fn facts() -> Facts {
        Facts {
            snapshot: None,
            log: LogFacts::default(),
            exit: None,
            helper_log: false,
            dll_log: false,
            bytes_before: 0,
            bytes_after: 0,
            shaders_before: Some(0),
            shaders_after: None,
            secs: None,
        }
    }

    fn status(report: &Value) -> &str {
        report["status"].as_str().unwrap()
    }

    fn snap(status: u32, stage: u32, recorded: u32, error: &str) -> Snapshot {
        Snapshot { status, stage, recorded, error: error.to_string(), limit_mb: 0, skipped: [0; SKIP_REASONS] }
    }

    #[test]
    fn a_hooked_session_that_found_the_recording_at_its_limit_says_full_not_nothing_new() {
        let at_limit = |bytes_after| Facts {
            snapshot: Some(Snapshot { limit_mb: 256, ..snap(STATUS_RECORDING, STAGE_HOOKED, 0, "") }),
            helper_log: true,
            bytes_before: 256 << 20,
            bytes_after,
            shaders_before: Some(900),
            shaders_after: Some(900),
            ..facts()
        };
        let report = build_report(&at_limit(256 << 20));
        assert_eq!((status(&report), report["error"].clone()), ("full", Value::Null));
        assert_eq!(status(&build_report(&at_limit((256 << 20) - 1))), "nothing-new");
        let grew = Facts { shaders_after: Some(905), ..at_limit((256 << 20) + 9000) };
        assert_eq!(status(&build_report(&grew)), "recorded", "shaders saved before the limit still count");
        let unlimited = Facts { snapshot: Some(snap(STATUS_RECORDING, STAGE_HOOKED, 0, "")), ..at_limit(1 << 40) };
        assert_eq!(status(&build_report(&unlimited)), "nothing-new");
    }

    #[test]
    fn the_recorders_limit_line_says_full_even_when_its_session_is_gone() {
        let line = |text: &str| format!("2026-10-19T10:00:00.000Z {text}\n");
        let mut log = line("the recording reached its 256 MB limit, so nothing new is saved");
        log += &line(&format!("{DLL_LOG_MARK} in pid 7"));
        log += &line("hooked Direct3D 11");
        assert!(!log_facts("", &log).full, "an earlier session's limit doesn't count");
        log += &line(&format!("the recording reached its 256{LIMIT_REACHED_LINE}"));
        let read = log_facts("", &log);
        assert!(read.full && read.hooked);
        let gone = Facts { log: read, helper_log: true, shaders_before: Some(40), shaders_after: Some(40), ..facts() };
        assert_eq!((status(&build_report(&gone)), build_report(&gone)["error"].clone()), ("full", Value::Null));
        let grew = Facts { shaders_after: Some(52), ..gone };
        assert_eq!(status(&build_report(&grew)), "recorded");
    }

    #[test]
    fn a_recording_that_saved_shaders_and_then_failed_stays_recorded_with_its_error() {
        let report = build_report(&Facts {
            snapshot: Some(snap(STATUS_FAILED, STAGE_HOOKED, 6, "The recording could not be written (disk full).")),
            helper_log: true,
            shaders_before: Some(10),
            shaders_after: Some(16),
            ..facts()
        });
        assert_eq!((status(&report), report["added"].as_u64()), ("recorded", Some(6)));
        assert!(report["error"].as_str().is_some_and(|error| error.contains("written")));
        let payload = recorded_payload("bd2", &report, Some("dx12"));
        assert_eq!((payload["status"].as_str(), payload["api"].as_str()), (Some("recorded"), Some("dx12")));
        assert_eq!(recorded_payload("bd2", &report, None)["api"], Value::Null);
    }

    #[test]
    fn skipped_pipelines_are_counted_by_reason_and_put_into_words() {
        let mut counted = snap(STATUS_RECORDING, STAGE_HOOKED, 0, "");
        counted.skipped[SKIP_BEFORE_RECORDER] = 12;
        counted.skipped[SKIP_QUEUE_FULL] = 2;
        let report = build_report(&Facts { snapshot: Some(counted), helper_log: true, ..facts() });
        assert_eq!(report["skipped"]["beforeRecorder"], 12);
        assert_eq!(
            (report["skipped"]["unsupported"].as_u64(), report["skipped"]["queueFull"].as_u64()),
            (Some(0), Some(2))
        );
        let line = skip_sentence(&report).unwrap();
        assert!(line.contains("12 were made with a root signature from before the recorder attached"), "{line}");
        assert!(
            line.contains("2 came while the recorder's queue was full") && !line.contains("could not be read"),
            "{line}"
        );
        assert_eq!(skip_sentence(&build_report(&facts())), None);
        assert_eq!(
            recorded_payload("wuwa", &report, Some("dx12"))["beforeRecorder"],
            12,
            "the event carries what came too early"
        );
        assert_eq!(recorded_payload("wuwa", &build_report(&facts()), None)["beforeRecorder"], 0);
    }

    #[test]
    fn the_recorders_log_gives_the_early_count_and_a_hooked_game_that_made_no_pipeline_its_own_status() {
        let line = |text: &str| format!("2026-10-19T10:00:00.000Z {text}\n");
        let mut log = line("an earlier session");
        log += &line(NO_PIPELINES_LINE);
        log += &line(&format!("{DLL_LOG_MARK} in pid 7"));
        log += &line("hooked Direct3D 12");
        log += &line("325 new entries saved, 325 in the recording");
        log += &line(&format!("4{EARLY_ROOTS_LINE}"));
        log += &line(&format!("9{EARLY_ROOTS_LINE}"));
        let facts_of = |dll: &str| log_facts("", dll);
        let read = facts_of(&log);
        assert_eq!((read.early, read.no_pipelines, read.saved), (9, false, 325), "only this session's lines count");

        let stalled = log.clone() + &line(NO_PIPELINES_LINE);
        let read = facts_of(&stalled);
        assert!(read.no_pipelines && read.hooked);
        let report = build_report(&Facts {
            snapshot: Some(snap(STATUS_RECORDING, STAGE_HOOKED, 325, "")),
            log: read,
            helper_log: true,
            shaders_after: Some(325),
            ..facts()
        });
        assert_eq!(
            (status(&report), report["added"].as_u64()),
            ("no-pipelines", Some(325)),
            "not recorded or nothing new"
        );
        assert_eq!(report["skipped"]["beforeRecorder"], 9, "the log's count stands in for a session that is gone");
        assert!(!facts_of(&(stalled + &line(PIPELINES_AFTER_ALL_LINE))).no_pipelines, "a pipeline came after all");
    }

    #[test]
    fn a_stopped_recording_is_not_a_failure() {
        let before_hooks = snap(STATUS_STOPPED, 2, 0, "");
        let report = build_report(&Facts { snapshot: Some(before_hooks), helper_log: true, ..facts() });
        assert_eq!(status(&report), "stopped");
        assert!(report["error"].is_null());
        let report = build_report(&Facts { exit: Some(EXIT_STOPPED), helper_log: true, ..facts() });
        assert_eq!(status(&report), "stopped", "the helper stopped before the recorder reached the game");
        let hooked = snap(STATUS_STOPPED, STAGE_HOOKED, 4, "");
        let report = build_report(&Facts {
            snapshot: Some(hooked),
            exit: Some(EXIT_STOPPED),
            helper_log: true,
            shaders_before: Some(10),
            shaders_after: Some(14),
            ..facts()
        });
        assert_eq!(
            (status(&report), report["added"].as_u64()),
            ("recorded", Some(4)),
            "what came before the stop counts"
        );
        assert_eq!(exit_sentence(LEFT_RUNNING), None);
        assert_eq!(
            exit_sentence(CANCELLED),
            None,
            "a helper called off for a launch that failed is no failure of its own"
        );
        assert!(explain_exit(EXIT_STOPPED).contains("stopped"));
    }

    #[test]
    fn a_helper_that_rejected_its_arguments_is_reported_as_out_of_date() {
        let report = build_report(&Facts { exit: Some(2), ..facts() });
        assert_eq!(status(&report), "helper-exited");
        assert_eq!(report["attached"], false);
        assert!(report["error"].as_str().unwrap().contains("arguments"));
    }

    #[test]
    fn a_declined_prompt_and_a_failed_start_are_told_apart() {
        let declined = build_report(&Facts { exit: Some(DECLINED), ..facts() });
        assert_eq!(status(&declined), "helper-exited");
        assert!(declined["error"].as_str().unwrap().contains("declined"));
        let missing = build_report(&Facts { exit: Some(NOT_STARTED), ..facts() });
        assert!(missing["error"].as_str().unwrap().contains("could not start"));
    }

    #[test]
    fn a_hook_that_never_ran_is_a_failure_with_the_helpers_own_words() {
        let message = "The recorder attached to the game but its code never started running.";
        let report = build_report(&Facts {
            helper_log: true,
            exit: Some(1),
            log: LogFacts { failure: Some(message.to_string()), ..LogFacts::default() },
            ..facts()
        });
        assert_eq!(status(&report), "failed");
        assert_eq!(report["error"], message);
        assert_eq!(report["attached"], false);
    }

    #[test]
    fn the_sessions_own_error_wins_while_the_status_is_failed() {
        let report = build_report(&Facts {
            snapshot: Some(snap(STATUS_FAILED, 0, 0, "from the section")),
            helper_log: true,
            log: LogFacts { failure: Some("from the log".into()), ..LogFacts::default() },
            ..facts()
        });
        assert_eq!(report["error"], "from the section");
    }

    #[test]
    fn hooked_without_new_shaders_is_nothing_new() {
        let report = build_report(&Facts {
            helper_log: true,
            log: LogFacts { hooked: true, ..LogFacts::default() },
            shaders_before: Some(28),
            shaders_after: Some(28),
            ..facts()
        });
        assert_eq!(status(&report), "nothing-new");
        assert_eq!(report["attached"], true);
        assert_eq!(report["added"], 0);
        assert_eq!(report["total"], 28);
        assert!(report["error"].is_null());
    }

    #[test]
    fn new_shaders_make_a_recorded_report_with_the_counts() {
        let report = build_report(&Facts {
            helper_log: true,
            log: LogFacts { saved: 12, hooked: true, ..LogFacts::default() },
            shaders_before: Some(28),
            shaders_after: Some(40),
            ..facts()
        });
        assert_eq!(status(&report), "recorded");
        assert_eq!(report["added"], 12);
        assert_eq!(report["total"], 40);
    }

    #[test]
    fn the_pack_growing_counts_even_when_the_logs_are_gone() {
        let report = build_report(&Facts {
            shaders_before: Some(5),
            shaders_after: Some(9),
            bytes_before: 100,
            bytes_after: 900,
            ..facts()
        });
        assert_eq!(status(&report), "recorded");
        assert_eq!(report["added"], 4);
        assert_eq!(report["attached"], true);
    }

    #[test]
    fn attached_but_never_hooked_says_which_part_is_missing() {
        let report = build_report(&Facts {
            snapshot: Some(snap(STATUS_ATTACHED, 2, 0, "")),
            helper_log: true,
            ..facts()
        });
        assert_eq!(status(&report), "not-hooked");
        assert_eq!(report["attached"], true);
    }

    #[test]
    fn a_helper_that_ran_but_never_reached_the_game_is_not_attached() {
        let report = build_report(&Facts { helper_log: true, ..facts() });
        assert_eq!(status(&report), "not-attached");
        assert_eq!(report["attached"], false);
        assert!(report["error"].as_str().unwrap().contains("recorder-helper.log"));
    }

    #[test]
    fn a_launch_over_within_seconds_is_too_short_to_judge_not_a_failed_attach() {
        let attached =
            |secs| Facts { snapshot: Some(snap(STATUS_ATTACHED, 2, 0, "")), helper_log: true, secs, ..facts() };
        let unreached = |secs| Facts { helper_log: true, secs, ..facts() };
        let quick = [build_report(&attached(Some(12.0))), build_report(&unreached(Some(12.0)))];
        assert!(quick.iter().all(|report| status(report) == "too-short" && report["error"].is_null()));
        assert_eq!(status(&build_report(&attached(Some(30.0)))), "not-hooked");
        assert_eq!(status(&build_report(&unreached(Some(30.0)))), "not-attached");
        assert_eq!(status(&build_report(&attached(None))), "not-hooked", "a launch of unknown length");
        assert_eq!(status(&build_report(&Facts { secs: Some(5.0), ..facts() })), "not-started");
        let failed = Facts { log: LogFacts { failure: Some("blocked".into()), ..LogFacts::default() }, ..facts() };
        assert_eq!(status(&build_report(&Facts { secs: Some(5.0), helper_log: true, ..failed })), "failed");
    }

    #[test]
    fn nothing_at_all_means_the_recorder_never_started() {
        let report = build_report(&facts());
        assert_eq!(status(&report), "not-started");
        assert_eq!(report["attached"], false);
        assert_eq!(report["added"], 0);
        assert_eq!(report["total"], 0);
    }

    #[test]
    fn only_the_last_recorder_session_in_the_log_counts() {
        let dll = format!(
            "{DLL_LOG_MARK} in pid 10\nhooked Direct3D 11\n7 new entries saved, 7 in the recording\n\
             2026-10-18T09:00:00.000Z {DLL_LOG_MARK} in pid 20\n\
             2026-10-18T09:00:00.100Z recording to recording.pack (7 entries already in it)\n"
        );
        let facts = log_facts("", &dll);
        assert_eq!(facts.saved, 0);
        assert!(!facts.hooked);
        let both = format!(
            "{dll}2026-10-18T09:00:01.000Z hooked Direct3D 11\n\
             2026-10-18T09:00:02.000Z 3 new entries saved, 10 in the recording\n\
             2026-10-18T09:00:07.000Z 5 new entries saved, 12 in the recording\n"
        );
        let facts = log_facts("2026-10-17T23:05:28.123Z failed: it broke\n", &both);
        assert_eq!(facts.saved, 5);
        assert!(facts.hooked);
        assert_eq!(facts.failure.as_deref(), Some("it broke"));
        let untimed =
            format!("{DLL_LOG_MARK} in pid 30\nhooked Direct3D 12\n4 new entries saved, 4 in the recording\n");
        let facts = log_facts("", &untimed);
        assert_eq!((facts.saved, facts.hooked), (4, true), "a log from before lines had times still reads");
    }

    #[test]
    fn a_launch_left_out_for_mods_or_anti_cheat_says_why_and_adds_nothing() {
        let left_out =
            [(MODDED, "modded"), (NEW_ANTI_CHEAT, "anti-cheat"), (UNCHECKED, "unchecked"), (KEPT_OUT, "kept-out")];
        for (code, state) in left_out {
            let report = build_report(&Facts {
                exit: Some(code),
                shaders_before: Some(40),
                shaders_after: Some(40),
                ..facts()
            });
            assert_eq!(status(&report), state);
            assert_eq!((report["added"].as_u64(), report["attached"].as_bool()), (Some(0), Some(false)));
            assert!(report["error"].as_str().is_some_and(|error| !error.is_empty()));
            assert_eq!(recorded_payload("bd2", &report, None)["status"], state);
        }
    }

    #[test]
    fn added_counts_shaders_not_every_saved_entry() {
        let report = build_report(&Facts {
            helper_log: true,
            snapshot: Some(snap(STATUS_RECORDING, 3, 90, "")),
            log: LogFacts { saved: 95, hooked: true, ..LogFacts::default() },
            shaders_before: Some(10),
            shaders_after: Some(40),
            ..facts()
        });
        assert_eq!(report["added"], 30);
        assert_eq!(report["total"], 40);
    }

    #[test]
    fn entries_that_are_not_shaders_do_not_make_a_recorded_report() {
        let report = build_report(&Facts {
            helper_log: true,
            log: LogFacts { saved: 14, hooked: true, ..LogFacts::default() },
            shaders_before: Some(10),
            shaders_after: Some(10),
            ..facts()
        });
        assert_eq!(status(&report), "nothing-new");
        assert_eq!(report["added"], 0);
    }

    #[test]
    fn the_recorders_own_counters_are_used_only_when_the_pack_cannot_be_compared() {
        let counted = Facts {
            helper_log: true,
            snapshot: Some(snap(STATUS_RECORDING, 3, 6, "")),
            log: LogFacts { saved: 8, hooked: true, ..LogFacts::default() },
            ..facts()
        };
        let unreadable = build_report(&Facts { shaders_after: None, ..counted });
        assert_eq!(unreadable["added"], 8);
        let counted = Facts {
            helper_log: true,
            log: LogFacts { saved: 8, hooked: true, ..LogFacts::default() },
            shaders_before: None,
            shaders_after: Some(50),
            ..facts()
        };
        assert_eq!(build_report(&counted)["added"], 8);
    }

    #[test]
    fn exit_codes_are_explained_in_words() {
        assert!(explain_exit(2).contains("arguments"));
        assert!(explain_exit(0xC000_0135).contains("missing"));
        assert!(explain_exit(11).contains("another program"));
        assert_eq!(explain_exit(77), "exit code 0x4d");
        assert_eq!(exit_sentence(0), None);
    }

    #[test]
    fn every_exit_code_the_helper_shares_has_its_own_wording() {
        let shared = [
            EXIT_FAILED,
            EXIT_BAD_ARGUMENTS,
            EXIT_NO_SECTION,
            EXIT_ALREADY_RECORDING,
            EXIT_FOREIGN_SECTION,
            EXIT_STOPPED,
            EXIT_ANTI_CHEAT,
            EXIT_UNCHECKED,
        ];
        for code in shared {
            assert!(!explain_exit(code).starts_with("exit code"), "{code}");
        }
        assert_eq!(exit_sentence(EXIT_OK), None);
    }

    fn baseline(since: SystemTime, dll_log_start: u64) -> Baseline {
        Baseline { since, dll_log_start, bytes: 0, shaders: Some(0) }
    }

    #[test]
    fn logs_from_an_earlier_session_do_not_decide_this_ones_report() {
        let dir = scratch("stale");
        std::fs::write(dir.join(LOG_NAME), "2026-10-17T23:05:28.123Z failed: the old problem\n").unwrap();
        std::fs::write(
            dir.join(DLL_LOG_NAME),
            format!("{DLL_LOG_MARK} in pid 10\nhooked Direct3D 11\n7 new entries saved, 7 in the recording\n"),
        )
        .unwrap();
        let later = SystemTime::now() + Duration::from_secs(3600);
        let facts = facts_for(&dir, None, Some(DECLINED), baseline(later, 0));
        assert!(!facts.helper_log && !facts.dll_log);
        let report = build_report(&facts);
        assert_eq!(status(&report), "helper-exited");
        assert!(report["error"].as_str().unwrap().contains("declined"));
        assert_eq!(report["added"], 0);
        assert_eq!(report["attached"], false);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn logs_written_since_the_session_began_are_read() {
        let dir = scratch("fresh");
        std::fs::write(dir.join(LOG_NAME), "2026-10-17T23:05:28.123Z failed: the new problem\n").unwrap();
        let earlier = SystemTime::now() - Duration::from_secs(3600);
        let facts = facts_for(&dir, None, Some(1), baseline(earlier, 0));
        assert!(facts.helper_log);
        assert_eq!(facts.log.failure.as_deref(), Some("the new problem"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_recorder_log_written_after_the_session_began_counts() {
        let dir = scratch("offset");
        let path = dir.join(DLL_LOG_NAME);
        let old = format!("{DLL_LOG_MARK} in pid 10\nhooked Direct3D 11\n7 new entries saved, 7 in the recording\n");
        std::fs::write(&path, &old).unwrap();
        let start = old.len() as u64;

        let silent = facts_for(&dir, None, None, baseline(UNIX_EPOCH, start));
        assert!(!silent.dll_log);
        assert_eq!((silent.log.saved, silent.log.hooked), (0, false));

        let new = format!(
            "2026-10-18T09:00:00.000Z {DLL_LOG_MARK} in pid 20\n2026-10-18T09:00:01.000Z hooked Direct3D 12\n\
             2026-10-18T09:00:02.000Z 3 new entries saved, 10 in the recording\n"
        );
        let mut file = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, new.as_bytes()).unwrap();
        let current = facts_for(&dir, None, None, baseline(UNIX_EPOCH, start));
        assert!(current.dll_log);
        assert_eq!((current.log.saved, current.log.hooked), (3, true));

        std::fs::write(&path, format!("{DLL_LOG_MARK} in pid 30\n2 new entries saved, 2 in the recording\n")).unwrap();
        let started_over = facts_for(&dir, None, None, baseline(UNIX_EPOCH, start + 1000));
        assert_eq!(started_over.log.saved, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_report_after_the_recorder_started_its_long_log_over_still_finds_this_sessions_lines() {
        let dir = scratch("reset");
        let path = dir.join(DLL_LOG_NAME);
        let filler = "still waiting for Direct3D 11 (30 s)\n";
        let mut old = format!("{DLL_LOG_MARK} in pid 10\nhooked Direct3D 11\n");
        while old.len() as u64 <= DLL_LOG_KEPT {
            old.push_str(filler);
        }
        std::fs::write(&path, &old).unwrap();
        let start = Baseline::now(&dir).dll_log_start;
        assert_eq!(start, 0, "the recorder will start a log this long over");

        let mut new = format!("{DLL_LOG_MARK} in pid 20\nhooked Direct3D 12\n");
        while new.len() <= old.len() {
            new.push_str(filler);
        }
        new.push_str("3 new entries saved, 3 in the recording\n");
        std::fs::write(&path, &new).unwrap();
        let facts = facts_for(&dir, None, None, baseline(UNIX_EPOCH, start));
        assert_eq!((facts.log.saved, facts.log.hooked), (3, true));

        std::fs::write(&path, &old[..1000]).unwrap();
        assert_eq!(Baseline::now(&dir).dll_log_start, 1000, "a short log is kept, so only what follows counts");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_log_with_bytes_that_are_not_text_is_still_read() {
        let dir = scratch("lossy");
        let path = dir.join(DLL_LOG_NAME);
        let mut bytes = format!("{DLL_LOG_MARK} in pid 1\n").into_bytes();
        bytes.extend_from_slice(b"\xff\xfe junk\nhooked Direct3D 11\n4 new entries saved, 4 in the recording\n");
        std::fs::write(&path, bytes).unwrap();
        let facts = facts_for(&dir, None, None, baseline(UNIX_EPOCH, 0));
        assert_eq!((facts.log.saved, facts.log.hooked), (4, true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_long_log_is_read_from_its_tail_starting_on_a_whole_line() {
        let dir = scratch("tail");
        let path = dir.join(DLL_LOG_NAME);
        let mut text = "0123456789\n".repeat(30_000);
        text.push_str("7 new entries saved, 7 in the recording\n");
        std::fs::write(&path, &text).unwrap();
        let read = read_log(&path, UNIX_EPOCH, 0).unwrap();
        assert!(read.len() as u64 <= LOG_READ_LIMIT);
        assert!(read.starts_with("0123456789\n"));
        assert!(read.ends_with("7 new entries saved, 7 in the recording\n"));
        assert_eq!(recent_text(b"ial line\n5 new entries saved".to_vec(), true), "5 new entries saved");
        assert_eq!(recent_text(b"no break".to_vec(), true), "");
        assert_eq!(recent_text(b"whole\n".to_vec(), false), "whole\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_recorded_event_counts_what_the_session_added() {
        let recorded =
            recorded_payload("bd2", &json!({ "attached": false, "added": 15, "total": 25, "error": "" }), None);
        assert_eq!((recorded["added"].as_u64(), recorded["total"].as_u64()), (Some(15), Some(25)));
        assert_eq!(recorded["attached"], true, "new shaders mean the recorder reached the game");
        assert_eq!(recorded["error"], Value::Null);
        let silent = recorded_payload("bd2", &json!({ "attached": false, "added": 0, "total": 10 }), None);
        assert_eq!((silent["added"].as_u64(), silent["attached"].clone()), (Some(0), Value::Bool(false)));
        assert_eq!(silent["total"], 10);
        let failed = recorded_payload("bd2", &json!({ "attached": false, "added": 0, "error": "blocked" }), None);
        assert_eq!(failed["error"], "blocked");
        let attached = recorded_payload("bd2", &json!({ "attached": true, "added": 0, "error": "" }), None);
        assert_eq!((attached["attached"].clone(), attached["error"].clone()), (Value::Bool(true), Value::Null));
        let nothing = recorded_payload("bd2", &Value::Null, None);
        assert_eq!((nothing["added"].as_u64(), nothing["total"].as_u64()), (Some(0), Some(0)));
        assert_eq!((nothing["attached"].clone(), nothing["beforeRecorder"].clone()), (Value::Bool(false), json!(0)));
    }

    #[test]
    fn a_failed_attach_is_kept_until_the_recorder_reaches_the_game_and_a_short_launch_changes_nothing() {
        let ended = |status: &str, attached: bool, added: u64| {
            let report = json!({ "status": status, "attached": attached, "added": added });
            recorder_missed(&recorded_payload("bd2", &report, None))
        };
        for status in ["not-attached", "not-started", "helper-exited", "failed"] {
            assert_eq!(ended(status, false, 0), Some(true), "{status}");
        }
        assert_eq!(ended("recorded", false, 6), Some(false));
        assert_eq!(ended("nothing-new", true, 0), Some(false));
        for status in ["too-short", "modded", "anti-cheat", "unchecked", "missing"] {
            assert_eq!(ended(status, false, 0), None, "{status}");
        }
    }
}

#[cfg(test)]
mod markers_tests {
    use super::*;

    // ------------ Shader Recorder Anti-Cheat Markers Tests ------------

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-markers-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn ids(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|id| id.to_string()).collect()
    }

    fn install(name: &str) -> PathBuf {
        let root = scratch(name);
        put(&root.join("Client").join("Binaries").join("Win64").join("Client-Win64-Shipping.exe"), b"exe");
        put(&root.join("Client").join("Saved").join("Config").join("Engine.ini"), b"ini");
        put(&root.join("launcher.exe"), b"launcher");
        root
    }

    #[test]
    fn a_new_anti_cheat_three_folders_deep_is_caught_while_the_ones_accepted_at_the_opt_in_never_block() {
        let root = install("check");
        let state = scratch("check-state");
        put(&root.join("HoYoKProtect.sys"), b"hoyo");
        accept_dirs("game", &state, &root, MARKER_WAIT);
        assert_eq!(read_saved(&state), Markers::Accepted(ids(&["hoyo"])));
        assert!(matches!(check_dirs("game", &state, &root, MARKER_WAIT), Check::Clear));

        put(&root.join("ScreenShot").join("1.png"), b"png");
        put(&root.join("mhypbase.dll"), b"hoyo");
        assert!(matches!(check_dirs("game", &state, &root, MARKER_WAIT), Check::Clear), "the same anti-cheat again");

        put(&root.join("Client").join("Binaries").join("AntiCheatExpert").join("ACE-Base64.dll"), b"ace");
        match check_dirs("game", &state, &root, MARKER_WAIT) {
            Check::Added(added) => assert_eq!(added, ["ace"]),
            _ => panic!("a new anti-cheat inside folders that were already there is caught"),
        }
        assert!(matches!(check_dirs("game", &state, &root, Duration::ZERO), Check::Unchecked), "no time to walk");
        assert_eq!(read_saved(&state), Markers::Accepted(ids(&["hoyo"])), "what was accepted does not grow by itself");
        assert_eq!(accepted_dirs("game", &state, &root, Duration::ZERO), Ok(ids(&["hoyo"])), "handed to a launch");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn a_vulkan_launch_is_kept_out_when_an_anti_cheat_appeared_since_the_opt_in() {
        let root = install("vulkan-check");
        let state = scratch("vulkan-check-state");
        accept_dirs("game", &state, &root, MARKER_WAIT);
        assert_eq!(launch_verdict(&check_dirs("game", &state, &root, MARKER_WAIT)), Ok(()));
        put(&root.join("Client").join("AntiCheatExpert").join("ACE-Base64.dll"), b"ace");
        let check = check_dirs("game", &state, &root, MARKER_WAIT);
        assert_eq!(launch_verdict(&check).map_err(|(code, _)| code), Err(NEW_ANTI_CHEAT));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn a_pending_note_accepts_the_install_as_it_is_at_the_next_launch() {
        let root = install("first");
        let state = scratch("first-state");
        put(&root.join("NEP2.dll"), b"nep");
        save_pending(&state);
        assert_eq!(read_saved(&state), Markers::Pending);
        assert_eq!(accepted_dirs("game", &state, &root, MARKER_WAIT), Ok(ids(&["netease"])));
        assert_eq!(read_saved(&state), Markers::Accepted(ids(&["netease"])));
        let unwalked = scratch("first-unwalked");
        save_pending(&unwalked);
        assert_eq!(accepted_dirs("game", &unwalked, &root, Duration::ZERO), Err(Unaccepted::Unchecked));
        assert_eq!(read_saved(&unwalked), Markers::Pending, "an unfinished walk accepts nothing and still owes one");
        std::fs::write(unwalked.join(MARKERS_FILE), r#"{"accepted":["hoyo"],"stamp":"0123abcd"}"#).unwrap();
        assert_eq!(read_saved(&unwalked), Markers::Accepted(ids(&["hoyo"])), "a file saved with a stamp still reads");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state);
        let _ = std::fs::remove_dir_all(&unwalked);
    }

    #[test]
    fn an_opt_in_whose_walk_cannot_finish_leaves_a_pending_note_not_nothing() {
        let root = install("unfinished");
        let state = scratch("unfinished-state");
        accept_dirs("game", &state, &root.join("gone"), MARKER_WAIT);
        assert_eq!(read_saved(&state), Markers::Pending);
        assert!(state.join(MARKERS_FILE).is_file());
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn a_missing_or_damaged_file_accepts_nothing_and_keeps_the_recorder_out() {
        let root = install("lost");
        put(&root.join("NEP2.dll"), b"nep");
        let missing = scratch("lost-missing");
        assert_eq!(read_saved(&missing), Markers::Lost);
        assert_eq!(accepted_dirs("game", &missing, &root, MARKER_WAIT), Err(Unaccepted::Lost));
        assert!(!missing.join(MARKERS_FILE).exists(), "nothing found is accepted by itself");
        assert_eq!(kept_out("game", &missing, &root, false).map_err(|(code, _)| code), Err(LOST));
        assert!(matches!(check_dirs("game", &missing, &root, MARKER_WAIT), Check::Lost));
        for damaged in ["{not json", r#"{"accepted":"hoyo"}"#, r#"{"accepted":[1]}"#, "{}", r#"{"pending":false}"#] {
            std::fs::write(missing.join(MARKERS_FILE), damaged).unwrap();
            assert_eq!(read_saved(&missing), Markers::Lost, "{damaged}");
            assert_eq!(accepted_dirs("game", &missing, &root, MARKER_WAIT), Err(Unaccepted::Lost), "{damaged}");
        }
        assert!(!asks_again(&missing));
        save_markers(&missing, &json!({ "again": true }));
        assert!(asks_again(&missing));
        assert_eq!(read_saved(&missing), Markers::Lost, "a note to ask again is no consent");
        save_accepted(&missing, &ids(&["hoyo"]));
        assert!(!asks_again(&missing), "turning recording on again replaces the note");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&missing);
    }

    #[test]
    fn an_uninstall_turns_the_opt_in_off_so_a_reinstall_asks_again() {
        let dir = scratch("uninstall-config");
        let config = config::LauncherConfig::load(&dir);
        config.set(&opt_in_key("wuwa"), Value::Bool(true));
        assert!(drop_opt_in(&config, "wuwa"));
        assert_eq!(config.get("games.wuwa.shaderRecord"), Value::Bool(false));
        assert!(!drop_opt_in(&config, "wuwa"), "already off");
        assert!(!drop_opt_in(&config, "genshin"), "never on");
        assert_ne!(config.get("games.genshin.shaderRecord"), Value::Bool(true));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
