// ------------ Snapshot Mode ------------
// Debug builds only, switched on by PEEBIFY_SNAPSHOT=<scenes.json> with PEEBIFY_SNAPSHOT_OUT=<folder>: renders the
// screenshot contract's scenes, each in its own process, with every backend call answered from the fixture.

mod capture;
mod driver;
mod fixture;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use peebify_ui::thread::Ui;
use serde_json::{json, Value};

use driver::{Driver, Kind, Scene};
pub use fixture::Answer;
use fixture::{op, Contract, Fixture};

const SCENES: &str = "PEEBIFY_SNAPSHOT";
const OUT: &str = "PEEBIFY_SNAPSHOT_OUT";
const ONLY: &str = "PEEBIFY_SNAPSHOT_ONLY";
const ONE: &str = "PEEBIFY_SNAPSHOT_SCENE";
const AT: &str = "PEEBIFY_SNAPSHOT_FRAME";
const USER_DATA: &str = "PEEBIFY_USER_DATA";
const SCENE_LIMIT: Duration = Duration::from_secs(120);

// ------------ The Session ------------
// What the seams in the views and the readout read while one scene runs: the merged fixture, the virtual epoch, the
// readout's seeds, and what was called and emitted, for the scene's log.

static ACTIVE: AtomicBool = AtomicBool::new(false);
static EPOCH: AtomicU64 = AtomicU64::new(0);
static SESSION: Mutex<Option<Session>> = Mutex::new(None);

struct Session {
    fixture: Fixture,
    contract: Arc<Contract>,
    calls: Vec<Value>,
    unmocked: Vec<String>,
    events: Vec<Value>,
    hud_recording: Option<(bool, u64)>,
    hud_setting: Value,
    ui_scale: f32,
}

// Tells whether snapshot mode was asked for through its environment variable.
pub fn wanted() -> bool {
    std::env::var_os(SCENES).is_some()
}

// Tells whether a snapshot scene is running in this process.
pub fn active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

// Returns the scene's virtual time in milliseconds, or nothing outside snapshot mode.
pub fn now_ms() -> Option<f64> {
    active().then(|| f64::from_bits(EPOCH.load(Ordering::SeqCst)) + peebify_ui::clock::elapsed().as_secs_f64() * 1000.0)
}

// Answers a backend call from the fixture and notes it for the log, or nothing outside snapshot mode.
pub fn answer(channel: &str, args: &[Value]) -> Option<Answer> {
    if !active() {
        return None;
    }
    let mut kept = SESSION.lock();
    let session = kept.as_mut()?;
    let answer = session.fixture.answer(channel, args);
    session.calls.push(json!({ "channel": channel, "args": args, "rule": answer.rule }));
    if answer.rule == "unmocked" && !session.unmocked.iter().any(|seen| seen == channel) {
        session.unmocked.push(channel.to_string());
    }
    Some(answer)
}

// Sends the event a fixture answer brings and redoes the zoom when it changed the Interface size.
pub fn follow(ui: &mut Ui, then: Option<(String, Value)>) {
    if let Some((name, payload)) = then {
        note_event(&name, &payload);
        let rezoom = payload.get("key").and_then(Value::as_str) == Some("behavior.uiScale");
        crate::views::event(ui, &name, payload);
        if let Some((ratio, maximized)) = rezoom.then(ui_scale_changed).flatten() {
            driver::rezoom(ui, ratio, maximized);
        }
    }
}

// Returns the zoom ratio and maximised state when the fixture's Interface size has changed.
fn ui_scale_changed() -> Option<(f32, bool)> {
    let mut kept = SESSION.lock();
    let session = kept.as_mut()?;
    let user = user_scale(&session.fixture.config)?;
    let ratio = user / std::mem::replace(&mut session.ui_scale, user);
    let maximized = session.fixture.merged.pointer("/window/maximized").and_then(Value::as_bool).unwrap_or(false);
    ((ratio - 1.0).abs() > 0.001).then_some((ratio, maximized))
}

// Reads the Interface size setting from the fixture config when it is a positive number.
fn user_scale(config: &Value) -> Option<f32> {
    let kept = fixture::lookup(config, "behavior.uiScale");
    kept.as_str().and_then(|text| text.parse::<f32>().ok()).filter(|user| *user > 0.0)
}

// Answers a picture download from the fixture, or nothing outside snapshot mode.
pub fn remote(url: &str) -> Option<Option<Arc<[u8]>>> {
    if !active() {
        return None;
    }
    let kept = SESSION.lock();
    let session = kept.as_ref()?;
    Some(session.fixture.remote(url, &session.contract))
}

// Returns the HUD recording state the fixture seeded, if any.
pub fn hud_recording() -> Option<(bool, u64)> {
    SESSION.lock().as_ref().and_then(|session| session.hud_recording)
}

// Returns the HUD screenshot toast setting the fixture seeded, if any.
pub fn hud_setting() -> Option<Value> {
    SESSION.lock().as_ref().map(|session| session.hud_setting.clone())
}

// Notes an emitted event with its time for the scene's log.
fn note_event(name: &str, payload: &Value) {
    let at = peebify_ui::clock::elapsed().as_millis() as u64;
    if let Some(session) = SESSION.lock().as_mut() {
        session.events.push(json!({ "at": at, "event": name, "payload": payload }));
    }
}

// Lists the events the fixture schedules, with their times, names and payloads.
fn fixture_events() -> Vec<(u64, String, Value)> {
    let kept = SESSION.lock();
    let events = kept.as_ref().and_then(|session| session.fixture.merged.get("events").and_then(Value::as_array).cloned());
    events
        .unwrap_or_default()
        .iter()
        .map(|event| {
            let at = event.get("at").and_then(Value::as_f64).unwrap_or(0.0).max(0.0) as u64;
            let name = event.get("event").and_then(Value::as_str).unwrap_or("").to_string();
            (at, name, event.get("payload").cloned().unwrap_or(Value::Null))
        })
        .collect()
}

// ------------ Starting ------------
// Without PEEBIFY_SNAPSHOT_SCENE this process runs the whole set, one child per scene (and per strip frame), so every
// scene starts from nothing; with it, this process is that child. Neither takes the single-instance lock.

// Runs the whole scene set or one scene and exits the process with its code.
pub fn run() -> ! {
    let code = match std::env::var(ONE) {
        Ok(id) => child(&id),
        Err(_) => parent(),
    };
    crate::backend::system::logger::flush();
    std::process::exit(code);
}

// Reads the scenes, output and data folders, refusing a data folder inside the real launcher data.
fn paths() -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let scenes = std::env::var_os(SCENES).map(PathBuf::from).ok_or("PEEBIFY_SNAPSHOT is not set")?;
    let out = std::env::var_os(OUT).map(PathBuf::from).ok_or("PEEBIFY_SNAPSHOT_OUT is not set")?;
    let data = std::env::var_os(USER_DATA).map(PathBuf::from).ok_or("PEEBIFY_USER_DATA must be set")?;
    let real = std::env::var_os("APPDATA").map(|base| PathBuf::from(base).join("Peebify Launcher"));
    if !data.is_absolute() || real.is_some_and(|real| data.starts_with(real)) {
        return Err("PEEBIFY_USER_DATA must be an absolute folder away from the real launcher data".to_string());
    }
    Ok((scenes, out, data))
}

// Lists the contract's scenes, narrowed to the ids or id prefixes asked for when any are.
fn selected(contract: &Contract) -> Vec<Value> {
    let only: Vec<String> = std::env::var(ONLY)
        .unwrap_or_default()
        .split(',')
        .map(|part| part.trim().trim_end_matches('/').to_string())
        .filter(|part| !part.is_empty())
        .collect();
    contract
        .scene_list()
        .into_iter()
        .filter(|scene| {
            let id = scene.get("id").and_then(Value::as_str).unwrap_or("");
            only.is_empty() || only.iter().any(|part| id == part || id.starts_with(&format!("{part}/")))
        })
        .collect()
}

// Runs every chosen scene and strip frame in its own child process and writes the summary.
fn parent() -> i32 {
    let (scenes, out, _) = match paths() {
        Ok(found) => found,
        Err(error) => {
            eprintln!("[snapshot] {error}");
            return 3;
        }
    };
    let contract = match Contract::load(&scenes) {
        Ok(contract) => contract,
        Err(error) => {
            eprintln!("[snapshot] {error}");
            return 3;
        }
    };
    let folder = out.join("native");
    let logs = folder.join("_logs");
    if let Err(error) = std::fs::create_dir_all(&logs) {
        eprintln!("[snapshot] {}: {error}", logs.display());
        return 3;
    }
    let chosen = selected(&contract);
    let mut runs: Vec<(String, Option<u64>)> = Vec::new();
    for scene in &chosen {
        let id = scene.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        match scene.pointer("/strip/frames").and_then(Value::as_array) {
            Some(frames) => runs.extend(frames.iter().filter_map(Value::as_u64).map(|ms| (id.clone(), Some(ms)))),
            None => runs.push((id, None)),
        }
    }
    let (mut passed, mut failed) = (0usize, Vec::new());
    for (number, (id, frame)) in runs.iter().enumerate() {
        let shown = frame.map_or_else(|| id.clone(), |ms| format!("{id}@{ms}"));
        let ok = spawn(&folder, &logs, id, *frame);
        println!("[{}/{}] {shown} {}", number + 1, runs.len(), if ok { "ok" } else { "FAILED" });
        if ok {
            passed += 1;
        } else {
            failed.push(shown);
        }
    }
    let summary = json!({ "side": "native", "runs": runs.len(), "passed": passed, "failed": failed });
    let _ = std::fs::write(folder.join("_summary.json"), serde_json::to_vec_pretty(&summary).unwrap_or_default());
    println!("[snapshot] {passed} of {} runs passed; pictures in {}", runs.len(), folder.display());
    0
}

// Runs one scene in a child process with a time limit and writes a crash log when it left none.
fn spawn(folder: &Path, logs: &Path, id: &str, frame: Option<u64>) -> bool {
    let name = capture::safe_id(id) + &frame.map_or_else(String::new, |ms| format!("__t{ms}"));
    let log_file = std::fs::File::create(logs.join(format!("{name}.log"))).ok();
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let mut command = Command::new(exe);
    command.env(ONE, id).env_remove(AT).stdin(Stdio::null()).stdout(Stdio::null());
    if let Some(ms) = frame {
        command.env(AT, ms.to_string());
    }
    match log_file {
        Some(file) => command.stderr(Stdio::from(file)),
        None => command.stderr(Stdio::null()),
    };
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() > SCENE_LIMIT => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };
    let ok = status.is_some_and(|status| status.success());
    let log_path = folder.join(format!("{name}.json"));
    if !ok && !log_path.exists() {
        let why = status.map_or_else(|| "timed out".to_string(), |status| format!("exited with {status}"));
        let log = json!({ "scene": id, "side": "native", "frame": frame, "ok": false, "failure": format!("crashed: {why}") });
        let _ = std::fs::write(&log_path, serde_json::to_vec_pretty(&log).unwrap_or_default());
    }
    ok
}

// ------------ One Scene ------------
// The fixture merged and seeded (interface state into the data folder, the clock held at the fixture's now), the
// bare UI thread started at scale 1, the scene driven, and its picture and log written.

// Runs this process's one scene and turns its outcome into an exit code.
fn child(id: &str) -> i32 {
    match scene_run(id) {
        Ok(true) => 0,
        Ok(false) => 2,
        Err(error) => {
            eprintln!("[snapshot] {id}: {error}");
            3
        }
    }
}

// Seeds and drives one scene, then writes its log, returning whether the scene passed.
fn scene_run(id: &str) -> Result<bool, String> {
    let (scenes, out, data) = paths()?;
    let contract = Arc::new(Contract::load(&scenes)?);
    let scene = contract.scene(id).ok_or_else(|| format!("no scene {id}"))?;
    let states: Vec<String> =
        scene.get("states").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
    let merged = contract.merged(&states)?;
    let frame = std::env::var(AT).ok().and_then(|ms| ms.parse::<u64>().ok());
    seed(&data, &merged)?;
    let mut fixture = Fixture::new(merged.clone());
    let status = fixture.answer("get-overlay-status", &[]).outcome.and_then(Result::ok).unwrap_or(Value::Null);
    let hud_recording = Some((
        status.get("recording").and_then(Value::as_bool).unwrap_or(false),
        status.get("recordingSinceMs").and_then(Value::as_u64).unwrap_or(0),
    ));
    let hud_setting = fixture::lookup(&fixture.config, "behavior.overlayShotToast");
    let ui_scale = user_scale(&fixture.config).unwrap_or(100.0);
    let epoch = merged.pointer("/clock/now").and_then(Value::as_f64).unwrap_or(0.0);
    *SESSION.lock() = Some(Session {
        fixture,
        contract: contract.clone(),
        calls: Vec::new(),
        unmocked: Vec::new(),
        events: Vec::new(),
        hud_recording,
        hud_setting,
        ui_scale,
    });
    EPOCH.store(epoch.to_bits(), Ordering::SeqCst);
    peebify_ui::clock::hold();
    peebify_ui::probe::drive();
    ACTIVE.store(true, Ordering::SeqCst);
    let started = crate::backend::system::native::start_bare(|_| ());
    if !started {
        return Err("the UI thread did not start".to_string());
    }
    let folder = out.join("native");
    std::fs::create_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    let scene = Scene {
        id: id.to_string(),
        kind: match scene.get("window").and_then(Value::as_str) {
            Some("drawer") => Kind::Drawer,
            Some("hud") => Kind::Hud,
            _ => Kind::Main,
        },
        size: (
            scene.pointer("/size/w").and_then(Value::as_i64).unwrap_or(1280) as i32,
            scene.pointer("/size/h").and_then(Value::as_i64).unwrap_or(800) as i32,
        ),
        steps: contract.steps(&scene),
        trigger: contract.trigger(&scene),
        focused: merged.pointer("/window/focused").and_then(Value::as_bool).unwrap_or(true),
    };
    let unknown: Vec<String> = scene.steps.iter().map(|step| op(step).to_string()).filter(|step| step == "open").collect();
    if !unknown.is_empty() {
        return Err("a macro could not be expanded".to_string());
    }
    let log = Driver::new(&contract, scene, folder.clone()).run(frame);
    let (calls, unmocked, events) = SESSION
        .lock()
        .take()
        .map(|session| (session.calls, session.unmocked, session.events))
        .unwrap_or_default();
    let name = capture::safe_id(id) + &frame.map_or_else(String::new, |ms| format!("__t{ms}"));
    let written = serde_json::to_vec_pretty(&log.json(frame, calls, unmocked, events)).unwrap_or_default();
    std::fs::write(folder.join(format!("{name}.json")), written).map_err(|e| format!("log: {e}"))?;
    if let Some(failure) = &log.failure {
        eprintln!("[snapshot] {id}: {failure}");
    }
    Ok(log.ok)
}

// Starts the data folder's interface state fresh and fills it from the fixture.
fn seed(data: &Path, merged: &Value) -> Result<(), String> {
    std::fs::create_dir_all(data).map_err(|e| format!("{}: {e}", data.display()))?;
    let file = data.join(crate::backend::system::ui_state::FILE_NAME);
    if file.exists() {
        std::fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    crate::backend::system::ui_state::set_dir(data.to_path_buf());
    for (key, value) in merged.get("uiState").and_then(Value::as_object).into_iter().flatten() {
        crate::backend::system::ui_state::put(key, value.clone());
    }
    Ok(())
}
