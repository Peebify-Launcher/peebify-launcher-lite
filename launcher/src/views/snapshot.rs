// ------------ Snapshot Mode ------------
// Debug builds only, switched on by PEEBIFY_SNAPSHOT=<scenes.json> with PEEBIFY_SNAPSHOT_OUT=<folder>: renders the
// screenshot contract's scenes, each in its own process, with every backend call answered from the fixture.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use peebify_ui::event::Role;
use peebify_ui::probe::{self, Found};
use peebify_ui::thread::Ui;
use peebify_ui::window::WindowId;
use peebify_ui::{clock, frame, pacer, Px, Rect};
use serde_json::{json, Map, Value};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::Interface;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, SM_CXVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, WM_CHAR, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WS_EX_APPWINDOW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW,
};

use crate::backend::system::host::App;
use crate::views::app::{self, Windows};
use crate::views::text::{self, Arg};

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
            self::rezoom(ui, ratio, maximized);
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
    let kept = lookup(config, "behavior.uiScale");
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
    let name = safe_id(id) + &frame.map_or_else(String::new, |ms| format!("__t{ms}"));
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
    let hud_setting = lookup(&fixture.config, "behavior.overlayShotToast");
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
    let started = crate::backend::system::host::start_bare(|_| ());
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
    let name = safe_id(id) + &frame.map_or_else(String::new, |ms| format!("__t{ms}"));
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
    let file = data.join(crate::backend::system::tray::FILE_NAME);
    if file.exists() {
        std::fs::remove_file(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    crate::backend::system::tray::set_dir(data.to_path_buf());
    for (key, value) in merged.get("uiState").and_then(Value::as_object).into_iter().flatten() {
        crate::backend::system::tray::put(key, value.clone());
    }
    Ok(())
}

// ------------ Snapshot Fixture ------------
// The contract a snapshot run reads: scenes.json, the base layer and the named states merged over it, the macros a
// scene's steps expand from, and the answer every backend call gets from the merged replies.

// ------------ The Contract ------------
// Where everything is: scenes.json, the fixtures beside it, the media folder the {media} token names, and the web
// app's public folder that remote images are read from (a "media:" remote is read from the media folder).

pub struct Contract {
    pub scenes: Value,
    pub fixtures: PathBuf,
    pub media: PathBuf,
    pub public: Vec<PathBuf>,
}

impl Contract {
    // Reads scenes.json and works out the fixtures, media and public folders that sit around it.
    pub fn load(scenes_path: &Path) -> Result<Contract, String> {
        let scenes = read_json(scenes_path)?;
        let folder = scenes_path.parent().ok_or("scenes.json has no folder")?.to_path_buf();
        let fixtures = folder.join("fixtures");
        let media = fixtures.join("media");
        let public = vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("assets")];
        Ok(Contract { scenes, fixtures, media, public })
    }

    // Returns every scene the contract lists, or none when the list is missing.
    pub fn scene_list(&self) -> Vec<Value> {
        self.scenes.get("scenes").and_then(Value::as_array).cloned().unwrap_or_default()
    }

    // Returns the scene with the given id, or nothing when no scene has it.
    pub fn scene(&self, id: &str) -> Option<Value> {
        self.scene_list().into_iter().find(|scene| scene.get("id").and_then(Value::as_str) == Some(id))
    }

    // Returns the media folder as a Windows path, the text the media token is replaced with.
    pub fn media_text(&self) -> String {
        self.media.to_string_lossy().replace('/', "\\")
    }

    // Merges the named states over the base layer, sorts its events by time and fills in the media path.
    pub fn merged(&self, states: &[String]) -> Result<Value, String> {
        let mut merged = read_json(&self.fixtures.join("base.json"))?;
        let mut applied = Vec::new();
        for state in states {
            self.apply(&mut merged, state, &mut applied)?;
        }
        if let Some(events) = merged.get_mut("events").and_then(Value::as_array_mut) {
            events.sort_by(|a, b| at(a).total_cmp(&at(b)));
        }
        Ok(with_media(merged, &self.media_text()))
    }

    // Layers one state over the merge after its parents, skipping a state that was already applied.
    fn apply(&self, merged: &mut Value, state: &str, applied: &mut Vec<String>) -> Result<(), String> {
        if applied.iter().any(|done| done == state) {
            return Ok(());
        }
        applied.push(state.to_string());
        let layer = read_json(&self.fixtures.join("states").join(format!("{state}.json")))?;
        for parent in layer.get("extends").and_then(Value::as_array).into_iter().flatten() {
            if let Some(parent) = parent.as_str() {
                self.apply(merged, parent, applied)?;
            }
        }
        layer_over(merged, &layer);
        Ok(())
    }

    // Reads a file from the first public folder that has it, or nothing when none does.
    pub fn public_file(&self, path: &str) -> Option<Vec<u8>> {
        let relative = path.trim_start_matches(['/', '\\']);
        self.public.iter().find_map(|root| std::fs::read(root.join(relative)).ok())
    }

    // Returns a scene's steps with every macro expanded and the media path filled in.
    pub fn steps(&self, scene: &Value) -> Vec<Value> {
        let steps = scene.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut out = Vec::new();
        self.expand(&steps, &mut out, 0);
        out.into_iter().map(|step| with_media(step, &self.media_text())).collect()
    }

    // Returns the strip trigger as an index into the expanded steps, or nothing for a scene without one.
    pub fn trigger(&self, scene: &Value) -> Option<usize> {
        let raw = scene.pointer("/strip/trigger").and_then(Value::as_u64)? as usize;
        let steps = scene.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut before = Vec::new();
        self.expand(&steps[..raw.min(steps.len())], &mut before, 0);
        Some(before.len())
    }

    // Expands macro steps into their bodies with arguments filled, at most eight levels deep.
    fn expand(&self, steps: &[Value], out: &mut Vec<Value>, depth: usize) {
        for step in steps {
            let macro_name = step.get("modal").and_then(Value::as_str).filter(|_| op(step) == "open");
            let Some(name) = macro_name.filter(|_| depth < 8) else {
                out.push(step.clone());
                continue;
            };
            let body = self.scenes.pointer(&format!("/macros/{name}/steps")).and_then(Value::as_array).cloned();
            let args = step.get("args").cloned().unwrap_or(Value::Null);
            let filled: Vec<Value> = body.unwrap_or_default().iter().map(|inner| fill(inner, &args)).collect();
            self.expand(&filled, out, depth + 1);
        }
    }
}

// Returns a step's operation name, or an empty string when it has none.
pub fn op(step: &Value) -> &str {
    step.get("do").and_then(Value::as_str).unwrap_or("")
}

// Reads a JSON file, skipping a byte order mark and naming the file in any error.
fn read_json(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| format!("{}: {e}", path.display()))
}

// Returns an event's time in milliseconds, zero when it has none.
fn at(event: &Value) -> f64 {
    event.get("at").and_then(Value::as_f64).unwrap_or(0.0)
}

// Fills macro arguments into a value, keeping an argument's own type when it is the whole string.
fn fill(value: &Value, args: &Value) -> Value {
    match value {
        Value::String(text) => {
            if let Some(name) = text.strip_prefix("${").and_then(|rest| rest.strip_suffix('}')) {
                if let Some(arg) = args.get(name) {
                    return arg.clone();
                }
            }
            let mut out = text.clone();
            for (name, arg) in args.as_object().into_iter().flatten() {
                let shown = arg.as_str().map_or_else(|| arg.to_string(), str::to_string);
                out = out.replace(&format!("${{{name}}}"), &shown);
            }
            Value::String(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(|item| fill(item, args)).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), fill(v, args))).collect()),
        other => other.clone(),
    }
}

// Replaces the media token in every string of a value with the media folder.
fn with_media(value: Value, media: &str) -> Value {
    match value {
        Value::String(text) if text.contains("{media}") => Value::String(text.replace("{media}", media)),
        Value::Array(items) => Value::Array(items.into_iter().map(|item| with_media(item, media)).collect()),
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, with_media(v, media))).collect()),
        other => other,
    }
}

// ------------ Layering ------------
// Objects merge key by key, everything else replaces, {"$delete": true} removes; replies prepend a newer $byArgs
// list; events and files concatenate.

// Tells whether a layer value asks for its key to be removed.
fn deleted(value: &Value) -> bool {
    value.get("$delete").and_then(Value::as_bool) == Some(true)
}

// Layers one state over the merge, with replies, events and files handled by their own rules.
fn layer_over(merged: &mut Value, layer: &Value) {
    let Some(layer) = layer.as_object() else {
        return;
    };
    for (key, value) in layer {
        match key.as_str() {
            "name" | "description" | "extends" => {}
            "replies" => {
                let replies = slot(merged, "replies");
                for (channel, rule) in value.as_object().into_iter().flatten() {
                    reply_over(replies, channel, rule);
                }
            }
            "events" | "files" => {
                let list = merged.as_object_mut().map(|map| map.entry(key.clone()).or_insert_with(|| json!([])));
                if let (Some(Value::Array(list)), Some(more)) = (list, value.as_array()) {
                    list.extend(more.iter().cloned());
                }
            }
            _ => object_over(merged, key, value),
        }
    }
}

// Returns the object under a key, making it an empty object first when it is not one.
fn slot<'a>(merged: &'a mut Value, key: &str) -> &'a mut Map<String, Value> {
    if !merged.get(key).is_some_and(Value::is_object) {
        if let Some(map) = merged.as_object_mut() {
            map.insert(key.to_string(), json!({}));
        }
    }
    match merged.get_mut(key) {
        Some(Value::Object(map)) => map,
        _ => unreachable!("the slot was just made an object"),
    }
}

// Merges a value into an object key by key, replacing non-objects and removing deleted keys.
fn object_over(target: &mut Value, key: &str, value: &Value) {
    let Some(map) = target.as_object_mut() else {
        return;
    };
    if deleted(value) {
        map.remove(key);
        return;
    }
    match (map.get_mut(key), value) {
        (Some(old @ Value::Object(_)), Value::Object(new)) => {
            for (inner, inner_value) in new {
                object_over(old, inner, inner_value);
            }
        }
        _ => {
            map.insert(key.to_string(), value.clone());
        }
    }
}

// Layers a reply rule over a channel, putting a newer argument list first and keeping the old default.
fn reply_over(replies: &mut Map<String, Value>, channel: &str, rule: &Value) {
    if deleted(rule) {
        replies.remove(channel);
        return;
    }
    let Some(entries) = rule.get("$byArgs").and_then(Value::as_array) else {
        replies.insert(channel.to_string(), rule.clone());
        return;
    };
    let old = replies.remove(channel);
    let mut list = entries.clone();
    let mut fallback = None;
    if let Some(old) = old {
        match old.get("$byArgs").and_then(Value::as_array) {
            Some(kept) => {
                list.extend(kept.iter().cloned());
                fallback = old.get("$default").cloned();
            }
            None => fallback = Some(old),
        }
    }
    if let Some(given) = rule.get("$default") {
        fallback = Some(given.clone());
    }
    let mut made = Map::new();
    made.insert("$byArgs".to_string(), Value::Array(list));
    if let Some(fallback) = fallback {
        made.insert("$default".to_string(), fallback);
    }
    replies.insert(channel.to_string(), Value::Object(made));
}

// ------------ Answers ------------
// A call's rule: the first $byArgs entry whose arguments match as a prefix ("*" matches anything, even a missing
// argument), else $default; then $hold, $throw, $delayMs and $computed. A channel with no rule answers success.

pub struct Answer {
    pub outcome: Option<Result<Value, String>>,
    pub delay: Option<Duration>,
    pub then: Option<(String, Value)>,
    pub rule: String,
}

pub struct Fixture {
    pub merged: Value,
    pub config: Value,
}

impl Fixture {
    // Creates a fixture from the merged layers, taking its config as the live settings.
    pub fn new(merged: Value) -> Fixture {
        let config = merged.get("config").cloned().unwrap_or_else(|| json!({}));
        Fixture { merged, config }
    }

    // Answers a backend call from its reply rule, with plain success for a channel that has none.
    pub fn answer(&mut self, channel: &str, args: &[Value]) -> Answer {
        let Some(rule) = self.merged.pointer(&format!("/replies/{}", pointer_key(channel))).cloned() else {
            return Answer {
                outcome: Some(Ok(json!({ "success": true }))),
                delay: Some(Duration::ZERO),
                then: None,
                rule: "unmocked".to_string(),
            };
        };
        let (leaf, label) = match rule.get("$byArgs").and_then(Value::as_array) {
            Some(entries) => {
                let found = entries.iter().enumerate().find(|(_, entry)| {
                    entry.get("args").and_then(Value::as_array).is_some_and(|pattern| matches(pattern, args))
                });
                match (found, rule.get("$default")) {
                    (Some((index, entry)), _) => {
                        (entry.get("reply").cloned().unwrap_or(Value::Null), format!("byArgs[{index}]"))
                    }
                    (None, Some(fallback)) => (fallback.clone(), "default".to_string()),
                    (None, None) => {
                        return Answer { outcome: None, delay: Some(Duration::ZERO), then: None, rule: "none".into() }
                    }
                }
            }
            None => (rule, "plain".to_string()),
        };
        self.leaf(&leaf, args, label, Duration::ZERO)
    }

    // Turns a matched reply into an answer that holds, fails, waits or is computed from the config.
    fn leaf(&mut self, leaf: &Value, args: &[Value], label: String, delay: Duration) -> Answer {
        if leaf.get("$hold").and_then(Value::as_bool) == Some(true) {
            return Answer { outcome: None, delay: None, then: None, rule: format!("{label}:hold") };
        }
        if let Some(message) = leaf.get("$throw") {
            let text = message.as_str().map_or_else(|| message.to_string(), str::to_string);
            return Answer { outcome: Some(Err(text)), delay: Some(delay), then: None, rule: format!("{label}:throw") };
        }
        if let (Some(ms), Some(reply)) = (leaf.get("$delayMs").and_then(Value::as_f64), leaf.get("reply")) {
            let later = delay + Duration::from_millis(ms.max(0.0) as u64);
            return self.leaf(&reply.clone(), args, format!("{label}:delay"), later);
        }
        if let Some(name) = leaf.get("$computed").and_then(Value::as_str) {
            let (reply, then) = self.computed(name, args);
            return Answer { outcome: Some(Ok(reply)), delay: Some(delay), then, rule: format!("{label}:{name}") };
        }
        Answer { outcome: Some(Ok(leaf.clone())), delay: Some(delay), then: None, rule: label }
    }

    // Computes a reply from the live config, reading or writing it and naming any event to send after.
    fn computed(&mut self, name: &str, args: &[Value]) -> (Value, Option<(String, Value)>) {
        let first = args.first().cloned().unwrap_or(Value::Null);
        let second = args.get(1).cloned().unwrap_or(Value::Null);
        match name {
            "config.get" => match &first {
                Value::Array(keys) => {
                    let values: Map<String, Value> = keys
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|key| (key.to_string(), lookup(&self.config, key)))
                        .collect();
                    (json!({ "success": true, "values": values }), None)
                }
                _ => (json!({ "success": true, "value": lookup(&self.config, first.as_str().unwrap_or("")) }), None),
            },
            "config.set" => {
                let key = first.as_str().unwrap_or("").to_string();
                write_value(&mut self.config, &key, second);
                (json!({ "success": true }), Some(("settings-changed".into(), json!({ "key": key }))))
            }
            "config.settings" => {
                let mut settings = Map::new();
                for (key, value) in self.config.get("behavior").and_then(Value::as_object).into_iter().flatten() {
                    let text = match value {
                        Value::Bool(on) => on.to_string(),
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    };
                    settings.insert(key.clone(), Value::String(text));
                }
                let notice = self.merged.get("configNotice").cloned().unwrap_or(Value::Null);
                (json!({ "success": true, "settings": settings, "configNotice": notice }), None)
            }
            "config.setSetting" => {
                let key = first.as_str().unwrap_or("").to_string();
                write_value(&mut self.config, &format!("behavior.{key}"), second);
                let changed = json!({ "key": format!("behavior.{key}") });
                (json!({ "success": true }), Some(("settings-changed".into(), changed)))
            }
            "config.activeGame" => {
                write_value(&mut self.config, "behavior.activeGameId", first.clone());
                (json!({ "success": true, "activeGameId": first }), None)
            }
            _ => (json!({ "success": true }), None),
        }
    }

    // Returns the bytes listed for a remote image, read from the media or public folder.
    pub fn remote(&self, url: &str, contract: &Contract) -> Option<Arc<[u8]>> {
        let listed = self.merged.get("remote")?.get(url)?.as_str()?;
        if let Some(path) = listed.strip_prefix("media:") {
            return std::fs::read(contract.media.join(path.trim_start_matches(['/', '\\']))).ok().map(Arc::from);
        }
        let path = listed.strip_prefix("public:")?;
        contract.public_file(path).map(Arc::from)
    }
}

// Escapes a channel name for use as one part of a JSON pointer.
fn pointer_key(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

// Tells whether the call's arguments start with the pattern, where a star matches anything.
fn matches(pattern: &[Value], args: &[Value]) -> bool {
    pattern.iter().enumerate().all(|(index, wanted)| wanted.as_str() == Some("*") || args.get(index) == Some(wanted))
}

// Returns the config value at a dotted key, or null when any part is missing.
pub fn lookup(config: &Value, key: &str) -> Value {
    let mut at = config;
    for part in key.split('.').filter(|part| !part.is_empty()) {
        match at.get(part) {
            Some(next) => at = next,
            None => return Value::Null,
        }
    }
    at.clone()
}

// Writes a value at a dotted key in the config, making the missing objects on the way.
fn write_value(config: &mut Value, key: &str, value: Value) {
    let parts: Vec<&str> = key.split('.').filter(|part| !part.is_empty()).collect();
    let Some((last, path)) = parts.split_last() else {
        return;
    };
    let mut at = config;
    for part in path {
        if !at.get(*part).is_some_and(Value::is_object) {
            if let Some(map) = at.as_object_mut() {
                map.insert((*part).to_string(), json!({}));
            }
        }
        match at.get_mut(*part) {
            Some(next) => at = next,
            None => return,
        }
    }
    if let Some(map) = at.as_object_mut() {
        map.insert((*last).to_string(), value);
    }
}

// ------------ Snapshot Driver ------------
// One scene in one process: the bare UI thread, the window opened off screen at scale 1 (its zoom undoes the display's
// scale) and never activated, the held clock moved step by step, every step run inside the app, and the capture.

const FRAME: Duration = Duration::from_millis(16);
const SETTLE: Duration = Duration::from_millis(1200);
const ASK_WAIT: Duration = Duration::from_secs(20);
const IMAGE_WAIT: Duration = Duration::from_secs(8);
const SHOW_WAIT: Duration = Duration::from_millis(250);
const WILD: char = '\u{1}';
const MK_LBUTTON: usize = 1;
const WHEEL: &str = "PEEBIFY_SNAPSHOT_WHEEL";
const WHEEL_MOST: f32 = 27000.0;
const SCALE: &str = "PEEBIFY_SNAPSHOT_SCALE";
const REAL_TIME: &str = "PEEBIFY_SNAPSHOT_REAL_TIME";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Main,
    Drawer,
    Hud,
}

pub struct Scene {
    pub id: String,
    pub kind: Kind,
    pub size: (i32, i32),
    pub steps: Vec<Value>,
    pub trigger: Option<usize>,
    pub focused: bool,
}

pub struct Driver<'a> {
    contract: &'a Contract,
    scene: Scene,
    app: App,
    out: PathBuf,
}

// ------------ Asking The UI Thread ------------
// Every job runs on the UI thread and its answer comes back here; a thread that stopped answering ends the scene.

// Runs a job on the UI thread and returns its answer, or an error when the thread stops answering.
fn ask<R: Send + 'static>(job: impl FnOnce(&mut Ui) -> R + Send + 'static) -> Result<R, String> {
    let (tell, told) = mpsc::channel();
    crate::backend::system::host::post(move |ui| {
        let _ = tell.send(job(ui));
    });
    told.recv_timeout(ASK_WAIT).map_err(|_| "the UI thread stopped answering".to_string())
}

// Returns the window the scene drives, taking the HUD as any window that is not main or drawer.
fn window_of(ui: &mut Ui, kind: Kind) -> Option<WindowId> {
    let windows = ui.slot::<Windows>();
    let (main, drawer) = (windows.main, windows.drawer);
    match kind {
        Kind::Main => main,
        Kind::Drawer => drawer,
        Kind::Hud => probe::windows(ui).into_iter().find(|window| Some(*window) != main && Some(*window) != drawer),
    }
}

// Sends a pointer message to the middle of a rect, converted to the window's device pixels.
fn pointed(ui: &mut Ui, window: WindowId, message: u32, wparam: usize, rect: Rect) {
    let scale = peebify_ui::window::scale(ui, window);
    let at = |middle: f32| (middle * scale).round() as i32;
    let (x, y) = (at(rect.x + rect.w / 2.0), at(rect.y + rect.h / 2.0));
    let lparam = ((y as u16 as isize) << 16) | (x as u16 as isize);
    probe::send(ui, window, message, wparam, lparam)
}

// Returns a rect of the given size placed just right of the whole virtual screen.
fn offscreen(size: (i32, i32)) -> Px {
    let (left, top, wide) = unsafe {
        (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN), GetSystemMetrics(SM_CXVIRTUALSCREEN))
    };
    Px { x: left + wide + 64, y: top, w: size.0, h: size.1 }
}

// Sets the window's zoom so it draws at scale 1, or at the scale the environment asks for.
fn one_to_one(ui: &mut Ui, window: WindowId) {
    let wanted = std::env::var(SCALE).ok().and_then(|scale| scale.parse::<f32>().ok()).filter(|scale| *scale > 0.0);
    let scale = peebify_ui::window::scale(ui, window);
    if scale.is_finite() && scale > 0.0 {
        peebify_ui::window::set_zoom(ui, window, wanted.unwrap_or(1.0) / scale);
    }
}

// Takes the window off the taskbar and stops it from ever being activated.
fn quiet(ui: &mut Ui, window: WindowId) {
    let Some(hwnd) = peebify_ui::window::hwnd(ui, window) else {
        return;
    };
    unsafe {
        let style = GetWindowLongPtrW(hwnd as _, GWL_EXSTYLE) as u32;
        let quiet = (style & !WS_EX_APPWINDOW) | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        SetWindowLongPtrW(hwnd as _, GWL_EXSTYLE, quiet as isize);
    }
}

impl<'a> Driver<'a> {
    // Creates a driver for one scene with a fresh backend host and the capture folder.
    pub fn new(contract: &'a Contract, scene: Scene, out: PathBuf) -> Driver<'a> {
        Driver { contract, scene, app: App::new(), out }
    }

    // ------------ The Run ------------
    // Boot, the steps, then one capture, or for a strip the steps up to the trigger and the frame's time.
    // Every moving value is posed at the held clock first, so the compositor's own time never shows.

    // Boots the scene, runs its steps and captures it, returning a log with the outcome and timings.
    pub fn run(&mut self, frame: Option<u64>) -> Log {
        let started = Instant::now();
        let mut log = Log::new(&self.scene.id);
        let outcome = self.boot().and_then(|()| self.steps(frame));
        let name = file_name(&self.scene.id, frame, outcome.is_err());
        let shot = self.capture(&name);
        log.virtual_ms = clock::elapsed().as_millis() as u64;
        log.real_ms = started.elapsed().as_millis() as u64;
        match (outcome, shot) {
            (Ok(()), Ok(())) => log.ok = true,
            (Err(failure), _) | (Ok(()), Err(failure)) => log.failure = Some(failure),
        }
        log
    }

    // Runs the scene's steps, or for a strip frame the steps up to the trigger and then the frame's time.
    fn steps(&mut self, frame: Option<u64>) -> Result<(), String> {
        let steps = self.scene.steps.clone();
        let last = match (frame, self.scene.trigger) {
            (Some(_), Some(trigger)) => trigger.min(steps.len().saturating_sub(1)),
            _ => steps.len(),
        };
        for (index, step) in steps.iter().enumerate().take(last) {
            self.step(index, step)?;
        }
        if let (Some(ms), Some(trigger)) = (frame, steps.get(last).filter(|_| self.scene.trigger.is_some())) {
            let held = clock::elapsed();
            self.step(last, trigger)?;
            let gone = clock::elapsed().saturating_sub(held);
            let paced = std::env::var_os(REAL_TIME).is_some();
            self.advance(Duration::from_millis(ms).saturating_sub(gone), !paced, paced)?;
            if paced {
                ask(|_| peebify_ui::image::hold_arrivals(true))?;
            }
        }
        Ok(())
    }

    // ------------ Boot ------------
    // The window opens off screen at the scene's size, never activated, with no taskbar button.
    // It is drawn at scale 1, or at PEEBIFY_SNAPSHOT_SCALE when that is set.

    // Opens the scene's window off screen at scale 1, schedules the fixture events and lets it settle.
    fn boot(&mut self) -> Result<(), String> {
        let (kind, size, focused) = (self.scene.kind, self.scene.size, self.scene.focused);
        let rect = offscreen(size);
        match kind {
            Kind::Main => ask(move |ui| {
                crate::views::open_main(ui, rect, 1.0);
                let window = window_of(ui, Kind::Main)?;
                one_to_one(ui, window);
                quiet(ui, window);
                frame::show(ui, window, false);
                app::with(ui, window, |cx, screens| screens.activated(cx, focused));
                Some(())
            })?
            .ok_or("the main window did not open")?,
            Kind::Drawer => ask(move |ui| {
                crate::views::overlay::open(ui, rect);
                let window = window_of(ui, Kind::Drawer)?;
                one_to_one(ui, window);
                quiet(ui, window);
                crate::views::overlay::place(ui, None, Some(true), None);
                app::with(ui, window, |cx, screens| screens.activated(cx, focused));
                Some(())
            })?
            .ok_or("the drawer did not open")?,
            Kind::Hud => crate::backend::overlay::hud::open_at(&self.app, rect),
        }
        self.drain(false)?;
        if kind == Kind::Hud {
            ask(|ui| {
                if let Some(window) = window_of(ui, Kind::Hud) {
                    one_to_one(ui, window);
                }
            })?;
        }
        self.schedule_events()?;
        self.advance(SETTLE, true, false)
    }

    // Puts every fixture event on the held clock at its time, sent where the backend would send it.
    fn schedule_events(&self) -> Result<(), String> {
        let events = fixture_events();
        let (kind, app) = (self.scene.kind, self.app.clone());
        ask(move |ui| {
            for (at, name, payload) in events {
                let app = app.clone();
                ui.after(Duration::from_millis(at), move |ui| emit(ui, kind, &app, &name, payload));
            }
        })
    }

    // ------------ The Held Clock ------------
    // The clock moves a frame at a time and never past the next delay, so a step's work paints before its picture.
    // With PEEBIFY_SNAPSHOT_REAL_TIME set, frames after a strip's trigger are paced in real time and skip decodes.

    // Runs due work until nothing more fires, optionally waiting a while for image decodes first.
    fn drain(&self, images: bool) -> Result<(), String> {
        let waiting = Instant::now();
        for _ in 0..400 {
            let fired = ask(|ui| ui.fire_due())?;
            let busy = images && ask(|_| peebify_ui::image::busy() || peebify_ui::image::warming())?;
            if busy && waiting.elapsed() < IMAGE_WAIT {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            if !fired && !ask(|ui| ui.fire_due())? {
                return Ok(());
            }
        }
        Ok(())
    }

    // Moves the held clock forward by a total, one frame at a time, stopping at each pending delay.
    fn advance(&self, total: Duration, images: bool, paced: bool) -> Result<(), String> {
        let end = clock::elapsed() + total;
        self.drain(false)?;
        while clock::elapsed() < end {
            let next = ask(|ui| ui.next_due())?;
            let now = clock::now();
            let mut step = FRAME.min(end - clock::elapsed());
            if let Some(next) = next {
                step = step.min(next.saturating_duration_since(now));
            }
            if !step.is_zero() {
                clock::advance(step);
                if paced {
                    std::thread::sleep(step);
                }
                ask(|ui| {
                    pacer::step(ui);
                })?;
            }
            self.drain(images)?;
        }
        Ok(())
    }

    // ------------ Steps ------------
    // Steps run inside the app: clicks, hovers and typing are window messages the kit routes like real ones.
    // A pause waits in real time while the clock stays held, and a block makes the UI thread itself wait.

    // Runs one contract step inside the app, failing on an unknown step or a missing target.
    fn step(&mut self, index: usize, step: &Value) -> Result<(), String> {
        match op(step) {
            "settle" => self.advance(SETTLE, true, false),
            "wait" => {
                let ms = step.get("ms").and_then(Value::as_u64).unwrap_or(0);
                self.advance(Duration::from_millis(ms), false, false)
            }
            "pause" | "block" => {
                let ms = Duration::from_millis(step.get("ms").and_then(Value::as_u64).unwrap_or(0));
                if op(step) == "block" {
                    ask(move |_| std::thread::sleep(ms))?;
                } else {
                    std::thread::sleep(ms);
                }
                self.drain(false)
            }
            "navigate" => {
                let page = step.get("page").and_then(Value::as_str).unwrap_or("home");
                let name = self.contract.scenes.pointer(&format!("/pages/{page}")).cloned().unwrap_or(Value::Null);
                let target = json!({ "role": "button", "name": name, "in": "sidebar" });
                let found = self.find(index, &target)?;
                self.click(found.rect)
            }
            "tab" => {
                let name = step.get("name").cloned().unwrap_or(Value::Null);
                let nth = step.get("index").cloned().unwrap_or(Value::Null);
                let tab = self.find(index, &json!({ "role": "tab", "name": name.clone(), "index": nth.clone() }));
                let found =
                    tab.or_else(|_| self.find(index, &json!({ "role": "radio", "name": name, "index": nth })))?;
                self.click(found.rect)
            }
            "click" => {
                let found = self.find(index, step)?;
                self.click(found.rect)
            }
            "hover" => {
                let found = self.find(index, step)?;
                self.pointer(WM_MOUSEMOVE, 0, found.rect)
            }
            "sweep" => self.sweep(index, step),
            "focus" => {
                let found = self.find(index, step)?;
                self.on_window(move |ui, window| probe::focus_key(ui, window, found.node))
            }
            "type" => {
                let found = self.find(index, step)?;
                let node = found.node;
                self.on_window(move |ui, window| {
                    probe::focus_key(ui, window, node);
                    probe::select_all(ui, window, node);
                })?;
                let text = step.get("text").and_then(Value::as_str).unwrap_or("").to_string();
                for unit in text.encode_utf16() {
                    self.on_window(move |ui, window| probe::send(ui, window, WM_CHAR, usize::from(unit), 1))?;
                }
                Ok(())
            }
            "scroll" => self.scroll(index, step),
            "emit" => {
                let name = step.get("event").and_then(Value::as_str).unwrap_or("").to_string();
                let payload = step.get("payload").cloned().unwrap_or(Value::Null);
                let (kind, app) = (self.scene.kind, self.app.clone());
                ask(move |ui| emit(ui, kind, &app, &name, payload))?;
                self.drain(false)
            }
            other => Err(format!("unknown-step: {other} at step {index}")),
        }
    }

    // Runs a job on the scene's window, if it still exists, then lets the due work run.
    fn on_window(&self, job: impl FnOnce(&mut Ui, WindowId) + Send + 'static) -> Result<(), String> {
        let kind = self.scene.kind;
        ask(move |ui| {
            if let Some(window) = window_of(ui, kind) {
                job(ui, window);
            }
        })?;
        self.drain(false)
    }

    // Sends one pointer message to the middle of a rect on the scene's window.
    fn pointer(&self, message: u32, wparam: usize, rect: Rect) -> Result<(), String> {
        self.on_window(move |ui, window| pointed(ui, window, message, wparam, rect))
    }

    // Moves the pointer over several targets in turn, later moves waiting as delays on the held clock.
    fn sweep(&mut self, index: usize, step: &Value) -> Result<(), String> {
        let every = Duration::from_millis(step.get("every").and_then(Value::as_u64).unwrap_or(30));
        let targets = step.get("targets").and_then(Value::as_array).cloned().unwrap_or_default();
        let rects = targets.iter().map(|target| self.find(index, target).map(|found| found.rect));
        let rects = rects.collect::<Result<Vec<Rect>, String>>()?;
        let kind = self.scene.kind;
        ask(move |ui| {
            for (at, rect) in rects.into_iter().enumerate() {
                let reach = move |ui: &mut Ui| {
                    if let Some(window) = window_of(ui, kind) {
                        pointed(ui, window, WM_MOUSEMOVE, 0, rect);
                    }
                };
                if at == 0 {
                    reach(ui);
                } else {
                    ui.after(every * at as u32, reach);
                }
            }
        })?;
        self.drain(false)
    }

    // Clicks the middle of a rect with a move, a left button press and a release.
    fn click(&self, rect: Rect) -> Result<(), String> {
        self.pointer(WM_MOUSEMOVE, 0, rect)?;
        self.pointer(WM_LBUTTONDOWN, MK_LBUTTON, rect)?;
        self.pointer(WM_LBUTTONUP, 0, rect)
    }

    // Scrolls the page or a target, either instantly or with wheel messages when the environment asks.
    fn scroll(&mut self, index: usize, step: &Value) -> Result<(), String> {
        let y = step.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32;
        if step.get("role").and_then(Value::as_str) == Some("page") {
            let listing = self.listing()?;
            let rail = rail_edge(self.contract, &listing);
            let (w, h) = (self.scene.size.0 as f32, self.scene.size.1 as f32);
            let x = rail + (w - rail) / 2.0;
            if std::env::var_os(WHEEL).is_some() {
                return self.on_window(move |ui, window| probe::wheel(ui, window, x, h / 2.0, y.min(WHEEL_MOST)));
            }
            return self.on_window(move |ui, window| probe::scroll_at(ui, window, x, h / 2.0, y));
        }
        let found = self.find(index, step)?;
        if std::env::var_os(WHEEL).is_some() {
            let (w, h) = (self.scene.size.0 as f32, self.scene.size.1 as f32);
            let x = (found.rect.x + found.rect.w / 2.0).clamp(0.0, w - 1.0);
            let top = found.rect.y.clamp(0.0, h - 1.0);
            let at = (top + (found.rect.y + found.rect.h).clamp(top, h - 1.0)) / 2.0;
            return self.on_window(move |ui, window| probe::wheel(ui, window, x, at, y.min(WHEEL_MOST)));
        }
        self.on_window(move |ui, window| probe::scroll_to(ui, window, found.node, y))
    }

    // ------------ Targets ------------
    // Targets come from the reader's tree, narrowed by role, name and area, counted in reading order.
    // A target found only outside the window is scrolled into view, then kindred roles and a looser name are tried.

    // Returns the reader's tree of the scene's window, empty when the window is gone.
    fn listing(&self) -> Result<Vec<Found>, String> {
        let kind = self.scene.kind;
        ask(move |ui| window_of(ui, kind).map(|window| probe::listing(ui, window)).unwrap_or_default())
    }

    // Finds a step's target, scrolling it into view and looking it up again when it was off screen.
    fn find(&self, index: usize, target: &Value) -> Result<Found, String> {
        let (found, offscreen) = self.seek(index, target)?;
        if !offscreen {
            return Ok(found);
        }
        let node = found.node;
        self.on_window(move |ui, window| probe::reveal(ui, window, node))?;
        ask(|ui| {
            pacer::step(ui);
        })?;
        self.drain(false)?;
        Ok(self.listing()?.into_iter().find(|seen| seen.node == node).unwrap_or(found))
    }

    // Looks a target up by role, name, area and index, telling whether the match lies off screen.
    fn seek(&self, index: usize, target: &Value) -> Result<(Found, bool), String> {
        let listing = self.listing()?;
        let role = target.get("role").and_then(Value::as_str).unwrap_or("");
        let wanted = Wanted::of(target.get("name").unwrap_or(&Value::Null));
        let area = target.get("in").and_then(Value::as_str);
        let nth = target.get("index").and_then(Value::as_u64).map(|nth| nth as usize);
        let (w, h) = (self.scene.size.0 as f32, self.scene.size.1 as f32);
        let rail = rail_edge(self.contract, &listing);
        let scope = scope(&listing, area);
        let gather = |role: &str, wanted: &Wanted| {
            let (mut shown, mut hidden): (Vec<&Found>, Vec<&Found>) = (Vec::new(), Vec::new());
            for (at, found) in listing.iter().enumerate() {
                let rect = found.rect;
                let centre = rect.x + rect.w / 2.0;
                let placed = match area {
                    Some("sidebar") => centre < rail,
                    Some("page") => centre >= rail,
                    Some("nav") => centre < w * NAV_SHARE,
                    Some("dialog") | Some("menu") => scope.is_some_and(|top| under(&listing, at, top)),
                    _ => true,
                };
                let fits = role_fits(role, found.role) && wanted.fits(&found.name);
                if rect.w <= 0.0 || rect.h <= 0.0 || found.inert || !placed || !fits {
                    continue;
                }
                let inside = rect.x < w && rect.y < h && rect.x + rect.w > 0.0 && rect.y + rect.h > 0.0;
                if inside {
                    shown.push(found);
                } else {
                    hidden.push(found);
                }
            }
            for list in [&mut shown, &mut hidden] {
                list.sort_by_key(|found| (found.rect.y.round() as i64, found.rect.x.round() as i64));
            }
            (shown, hidden)
        };
        let pick = |(shown, hidden): (Vec<&Found>, Vec<&Found>)| {
            let count = shown.len();
            let at = nth.unwrap_or(0);
            shown.into_iter().chain(hidden).nth(at).map(|found| (found.clone(), at >= count))
        };
        let (shown, hidden) = gather(role, &wanted);
        if std::env::var_os("PEEBIFY_SNAPSHOT_DUMP").is_some() || shown.len() != 1 {
            for found in &listing {
                let rect = found.rect;
                eprintln!("[snapshot] {:?} \"{}\" at {:.0},{:.0} {:.0}x{:.0}{}", found.role, found.name, rect.x, rect.y, rect.w, rect.h, if found.inert { " inert" } else { "" });
            }
        }
        if let Some(found) = shown.get(nth.unwrap_or(0)) {
            return Ok(((*found).clone(), false));
        }
        let missing = || format!("target-missing: {role} \"{}\" in {} at step {index}", wanted.shown(), area.unwrap_or("window"));
        if role == "page" {
            return Err(missing());
        }
        if let Some(found) = pick((shown, hidden)) {
            return Ok(found);
        }
        let alternates = role_alternates(role);
        for alternate in alternates {
            if let Some(found) = pick(gather(alternate, &wanted)) {
                return Ok(found);
            }
        }
        let loose = wanted.loose();
        for each in std::iter::once(&role).chain(alternates) {
            if let Some(found) = pick(gather(each, &loose)) {
                return Ok(found);
            }
        }
        Err(missing())
    }

    // ------------ Capture ------------
    // Every moving value posed at the held clock, then after a short real pause so the compositor has drawn the last
    // commit, the window's root visual is captured.

    // Poses moving values, captures the window into the named file and writes a blank one for a missing HUD.
    fn capture(&self, name: &str) -> Result<(), String> {
        let (kind, size) = (self.scene.kind, self.scene.size);
        ask(move |ui| {
            if let Some(window) = window_of(ui, kind) {
                probe::pose(ui, window);
            }
        })?;
        std::thread::sleep(SHOW_WAIT);
        let begun = ask(move |ui| match window_of(ui, kind) {
            Some(window) => begin(ui, window, size),
            None if kind == Kind::Hud => Ok(false),
            None => Err("the window is gone".to_string()),
        })??;
        let path = self.out.join(name);
        if !begun {
            return write_empty(&path, size);
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(frame) = ask(poll)? {
                return write(&path, frame?, size);
            }
            if Instant::now() > deadline {
                ask(end)?;
                return Err("capture-timeout: no frame arrived".to_string());
            }
            std::thread::sleep(Duration::from_millis(8));
        }
    }
}

// ------------ The Interface Size ------------
// A changed Interface size runs the backend's transition on the held clock: the same phases and pauses as
// native_window's rezoom, the window grown or shrunk where it stands off screen and never activated.

// Runs the Interface size transition on the held clock with the same phases as the real window.
pub fn rezoom(ui: &mut Ui, ratio: f32, maximized: bool) {
    use crate::backend::system::window::{SCALE_ANIMATION, SCALE_FADE, SCALE_PIN, SCALE_SETTLE, SCALE_TAIL};
    use crate::views::assets::Phase;
    use crate::views::rescale;
    let Some(window) = window_of(ui, Kind::Main) else {
        return;
    };
    let to = peebify_ui::window::zoom(ui, window) * ratio;
    if maximized {
        rescale(ui, Phase::Darken);
        ui.after(SCALE_FADE, move |ui| {
            rescale(ui, Phase::Zoom { zoom: to, focus: false });
            ui.after(SCALE_SETTLE, |ui| rescale(ui, Phase::Lighten));
        });
        return;
    }
    rescale(ui, Phase::Pin);
    ui.after(SCALE_PIN, move |ui| {
        if ratio > 1.0 {
            resize(ui, window, ratio);
        }
        ui.after(SCALE_SETTLE, move |ui| {
            rescale(ui, Phase::Start { ratio, zoom: to, ms: SCALE_ANIMATION.as_millis() as u32 });
            ui.after(SCALE_ANIMATION + SCALE_TAIL, move |ui| {
                rescale(ui, Phase::Zoom { zoom: to, focus: true });
                if ratio < 1.0 {
                    resize(ui, window, ratio);
                }
            });
        });
    });
}

// Grows or shrinks the window by a ratio where it stands, without activating it.
fn resize(ui: &mut Ui, window: WindowId, ratio: f32) {
    use windows_sys::Win32::Foundation::RECT;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SetWindowPos, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER,
    };
    let Some(hwnd) = peebify_ui::window::hwnd(ui, window) else {
        return;
    };
    let mut rect = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    if unsafe { GetWindowRect(hwnd as _, &mut rect) } == 0 {
        return;
    }
    let w = ((rect.right - rect.left) as f32 * ratio).round() as i32;
    let h = ((rect.bottom - rect.top) as f32 * ratio).round() as i32;
    unsafe { SetWindowPos(hwnd as _, std::ptr::null_mut(), 0, 0, w, h, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE) };
}

const NAV_SHARE: f32 = 0.22;

// Sends a backend event to the HUD or the views, first showing or hiding the drawer for open and close.
fn emit(ui: &mut Ui, kind: Kind, app: &App, name: &str, payload: Value) {
    note_event(name, &payload);
    let shown = match name {
        "overlay-opened" => Some(true),
        "overlay-closed" => Some(false),
        _ => None,
    };
    if let (Kind::Drawer, Some(shown)) = (kind, shown) {
        crate::views::overlay::place(ui, None, Some(shown), None);
    }
    match kind {
        Kind::Hud => crate::backend::overlay::hud::feedback(app, name, &payload),
        _ => crate::views::event(ui, name, payload),
    }
}

// Returns the right edge of the sidebar, judged from the Home button, or zero when it is missing.
fn rail_edge(contract: &Contract, listing: &[Found]) -> f32 {
    let home = Wanted::of(contract.scenes.pointer("/pages/home").unwrap_or(&Value::Null));
    listing
        .iter()
        .find(|found| found.role == Role::Button && home.fits(&found.name))
        .map_or(0.0, |found| found.rect.x * 2.0 + found.rect.w)
}

// Returns the topmost live dialog or menu in the listing when the area asks for one.
fn scope(listing: &[Found], area: Option<&str>) -> Option<usize> {
    let tops: &[Role] = match area {
        Some("dialog") => &[Role::Dialog, Role::AlertDialog],
        Some("menu") => &[Role::Menu, Role::ListBox],
        _ => return None,
    };
    listing.iter().rposition(|found| tops.contains(&found.role) && !found.inert)
}

// Tells whether a listing entry sits anywhere under the given ancestor.
fn under(listing: &[Found], at: usize, top: usize) -> bool {
    let mut parent = listing.get(at).and_then(|found| found.parent);
    while let Some(up) = parent {
        if up == top {
            return true;
        }
        parent = listing.get(up).and_then(|found| found.parent);
    }
    false
}

// Returns the kindred roles tried when no target with the asked role is found.
fn role_alternates(web: &str) -> &'static [&'static str] {
    match web {
        "menuitem" => &["button", "option"],
        "button" => &["menuitem", "link", "tab", "radio", "option", "checkbox", "switch", "combobox"],
        "radio" => &["tab", "button", "option"],
        "tab" => &["radio", "button"],
        "combobox" => &["button", "listbox"],
        "link" => &["button"],
        "img" => &["group", "region", "button"],
        "textbox" => &["combobox"],
        "switch" => &["checkbox", "button"],
        "checkbox" => &["switch", "button"],
        "option" => &["menuitem", "button", "radio"],
        _ => &[],
    }
}

// Tells whether a kit role answers to the given web role name.
fn role_fits(web: &str, role: Role) -> bool {
    match web {
        "button" => role == Role::Button,
        "link" => role == Role::Link,
        "switch" => role == Role::Toggle,
        "checkbox" => role == Role::Checkbox,
        "radio" => role == Role::Radio,
        "radiogroup" => role == Role::RadioGroup,
        "tab" => role == Role::Tab,
        "tablist" => role == Role::TabList,
        "tabpanel" => role == Role::TabPanel,
        "slider" => role == Role::Slider,
        "textbox" => role == Role::TextInput,
        "combobox" => role == Role::Combobox,
        "listbox" => role == Role::ListBox,
        "option" => role == Role::Option,
        "menu" => role == Role::Menu,
        "menuitem" => role == Role::MenuItem,
        "dialog" => matches!(role, Role::Dialog | Role::AlertDialog),
        "img" => role == Role::Image,
        "progressbar" => role == Role::ProgressBar,
        "heading" => matches!(role, Role::Heading(_)),
        "region" => role == Role::Region,
        "group" => role == Role::Group,
        "status" => role == Role::Status,
        "alert" => role == Role::Alert,
        "list" => role == Role::List,
        "listitem" => role == Role::ListItem,
        "tooltip" => role == Role::Tooltip,
        _ => false,
    }
}

// ------------ Names ------------
// A name from this side's own strings (or literal text), with "*" variables as holes, compared after whitespace is
// collapsed: exactly, as a prefix, or anywhere, or anywhere in any case as the last resort.

const LOOSE: &str = "loose";

struct Wanted {
    parts: Vec<String>,
    how: String,
}

// Collapses every run of whitespace into a single space and trims the ends.
fn clean(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Wanted {
    // Builds a wanted name from a string key or literal text, with a hole for each wildcard.
    fn of(name: &Value) -> Wanted {
        let how = name.get("match").and_then(Value::as_str).unwrap_or("exact").to_string();
        let text = match name.get("t").and_then(Value::as_str) {
            Some(key) => {
                let vars: Vec<(String, Arg)> = name
                    .get("vars")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                    .map(|(var, value)| {
                        let arg = match value {
                            Value::String(text) if text == "*" => Arg::Text(WILD.to_string()),
                            Value::String(text) => Arg::Text(text.clone()),
                            Value::Number(number) => Arg::Number(number.as_f64().unwrap_or(0.0)),
                            other => Arg::Text(other.to_string()),
                        };
                        (var.clone(), arg)
                    })
                    .collect();
                let borrowed: Vec<(&str, Arg)> = vars.iter().map(|(var, arg)| (var.as_str(), arg.clone())).collect();
                text::tv(key, &borrowed)
            }
            None => name.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
        };
        Wanted { parts: clean(&text).split(WILD).map(str::to_string).collect(), how }
    }

    // Returns the wanted name as text with a star in each hole, for error messages.
    fn shown(&self) -> String {
        self.parts.join("*")
    }

    // Returns a lowercase copy of the name that matches anywhere in any case.
    fn loose(&self) -> Wanted {
        Wanted { parts: self.parts.iter().map(|part| part.to_lowercase()).collect(), how: LOOSE.to_string() }
    }

    // Tells whether a name matches exactly, as a prefix or anywhere, with every hole filled in order.
    fn fits(&self, name: &str) -> bool {
        let folded = self.how == LOOSE;
        let name = if folded { clean(name).to_lowercase() } else { clean(name) };
        let how = if folded { "contains" } else { self.how.as_str() };
        let anchored = how != "contains";
        let (Some(first), Some(last)) = (self.parts.first(), self.parts.last()) else {
            return false;
        };
        if self.parts.len() == 1 {
            return match how {
                "prefix" => name.starts_with(first.as_str()),
                "contains" => name.contains(first.as_str()),
                _ => name == *first,
            };
        }
        let mut at = 0;
        for (index, part) in self.parts.iter().enumerate() {
            if index == 0 && anchored {
                if !name.starts_with(part.as_str()) {
                    return false;
                }
                at = part.len();
                continue;
            }
            match name[at..].find(part.as_str()) {
                Some(found) => at += found + part.len(),
                None => return false,
            }
        }
        how != "exact" || (name.ends_with(last.as_str()) && name.len() >= first.len() + last.len())
    }
}

// ------------ Snapshot Capture ------------
// The window's root visual captured through Windows Graphics Capture (composition effects, glass and shadows
// included), read back from the graphics card, written as a straight-alpha RGBA PNG, and the scene's log beside it.

// ------------ The Log ------------
// What a scene did, written next to its picture.

pub struct Log {
    pub scene: String,
    pub ok: bool,
    pub failure: Option<String>,
    pub virtual_ms: u64,
    pub real_ms: u64,
}

impl Log {
    // Starts a scene's log, marked as not passed until the driver says otherwise.
    pub fn new(scene: &str) -> Log {
        Log { scene: scene.to_string(), ok: false, failure: None, virtual_ms: 0, real_ms: 0 }
    }

    // Builds the scene's log as JSON with its frame, calls, unmocked channels and events.
    pub fn json(&self, frame: Option<u64>, calls: Vec<Value>, unmocked: Vec<String>, events: Vec<Value>) -> Value {
        json!({
            "scene": self.scene,
            "side": "native",
            "frame": frame,
            "ok": self.ok,
            "failure": self.failure,
            "virtualMs": self.virtual_ms,
            "realMs": self.real_ms,
            "calls": calls,
            "unmocked": unmocked,
            "events": events,
        })
    }
}

// Makes a scene id safe for a file name by replacing slashes.
pub fn safe_id(id: &str) -> String {
    id.replace('/', "__")
}

// Names a scene's picture file, with its frame time and a failed mark when needed.
pub fn file_name(id: &str, frame: Option<u64>, failed: bool) -> String {
    match (frame, failed) {
        (Some(ms), false) => format!("{}__t{ms}.png", safe_id(id)),
        (Some(ms), true) => format!("{}__t{ms}.failed.png", safe_id(id)),
        (None, false) => format!("{}.png", safe_id(id)),
        (None, true) => format!("{}.failed.png", safe_id(id)),
    }
}

// ------------ Taking A Frame ------------
// Begun on the UI thread from the root visual (or, if Windows will not capture a visual, from the window), then
// polled from the driver until one frame arrives; everything stays on the UI thread.

struct Taking {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
}

thread_local! {
    static TAKING: RefCell<Option<Taking>> = const { RefCell::new(None) };
}

pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

// Creates a hardware Direct3D 11 device with its context and the matching WinRT device.
fn device() -> Result<(ID3D11Device, ID3D11DeviceContext, IDirect3DDevice), String> {
    let (mut device, mut context) = (None, None);
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(|e| format!("capture-device: {e}"))?;
    let (device, context): (ID3D11Device, ID3D11DeviceContext) =
        (device.ok_or("capture-device: none")?, context.ok_or("capture-device: no context")?);
    let dxgi: IDXGIDevice = device.cast().map_err(|e| format!("capture-device: {e}"))?;
    let winrt = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .and_then(|inspectable| inspectable.cast::<IDirect3DDevice>())
        .map_err(|e| format!("capture-device: {e}"))?;
    Ok((device, context, winrt))
}

// Gets the capture item for the root visual, or for the window when the visual can't be captured.
fn item(ui: &mut Ui, window: WindowId, size: (i32, i32)) -> Result<GraphicsCaptureItem, String> {
    let wanted = std::env::var("PEEBIFY_SNAPSHOT_CAPTURE").unwrap_or_default();
    if wanted != "window" {
        if let Some(visual) = probe::root(ui, window, (size.0 as f32, size.1 as f32)) {
            match GraphicsCaptureItem::CreateFromVisual(&visual) {
                Ok(item) => return Ok(item),
                Err(error) => log::warn!("[snapshot] the root visual could not be captured: {error}"),
            }
        }
    }
    let hwnd = peebify_ui::window::hwnd(ui, window).ok_or("capture: the window has no handle")?;
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|e| format!("capture: {e}"))?;
    unsafe { interop.CreateForWindow::<GraphicsCaptureItem>(HWND(hwnd as _)) }.map_err(|e| format!("capture: {e}"))
}

// Starts capturing the window, ending any capture already running.
pub fn begin(ui: &mut Ui, window: WindowId, size: (i32, i32)) -> Result<bool, String> {
    end(ui);
    let item = item(ui, window, size)?;
    let (device, context, winrt) = device()?;
    let measured = item.Size().unwrap_or(SizeInt32 { Width: size.0, Height: size.1 });
    let extent = SizeInt32 { Width: measured.Width.max(1), Height: measured.Height.max(1) };
    let format = DirectXPixelFormat::B8G8R8A8UIntNormalized;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&winrt, format, 2, extent)
        .map_err(|e| format!("capture: {e}"))?;
    let session = pool.CreateCaptureSession(&item).map_err(|e| format!("capture: {e}"))?;
    let _ = session.SetIsBorderRequired(false);
    let _ = session.SetIsCursorCaptureEnabled(false);
    session.StartCapture().map_err(|e| format!("capture: {e}"))?;
    TAKING.with(|taking| *taking.borrow_mut() = Some(Taking { device, context, pool, session }));
    Ok(true)
}

// Returns the next captured frame once one arrives and closes the capture, or nothing yet.
pub fn poll(_: &mut Ui) -> Option<Result<Frame, String>> {
    let read = TAKING.with(|taking| {
        let taking = taking.borrow();
        let taking = taking.as_ref()?;
        let frame = taking.pool.TryGetNextFrame().ok()?;
        Some(read_frame(taking, &frame))
    });
    if read.is_some() {
        TAKING.with(|taking| {
            if let Some(done) = taking.borrow_mut().take() {
                let _ = done.session.Close();
                let _ = done.pool.Close();
            }
        });
    }
    read
}

// Closes the running capture, if any, and is safe to call when none runs.
pub fn end(_: &mut Ui) {
    TAKING.with(|taking| {
        if let Some(done) = taking.borrow_mut().take() {
            let _ = done.session.Close();
            let _ = done.pool.Close();
        }
    });
}

// Copies a captured frame back from the graphics card into BGRA bytes cropped to its content.
fn read_frame(taking: &Taking, frame: &windows::Graphics::Capture::Direct3D11CaptureFrame) -> Result<Frame, String> {
    let surface = frame.Surface().map_err(|e| format!("capture-read: {e}"))?;
    let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(|e| format!("capture-read: {e}"))?;
    let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(|e| format!("capture-read: {e}"))?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut desc) };
    let content = frame.ContentSize().unwrap_or(SizeInt32 { Width: desc.Width as i32, Height: desc.Height as i32 });
    let (width, height) =
        ((content.Width.max(0) as u32).min(desc.Width), (content.Height.max(0) as u32).min(desc.Height));
    let staging_desc = D3D11_TEXTURE2D_DESC {
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        BindFlags: 0,
        MiscFlags: 0,
        ..desc
    };
    let mut staging = None;
    unsafe { taking.device.CreateTexture2D(&staging_desc, None, Some(&mut staging)) }
        .map_err(|e| format!("capture-read: {e}"))?;
    let staging: ID3D11Texture2D = staging.ok_or("capture-read: no staging texture")?;
    unsafe { taking.context.CopyResource(&staging, &texture) };
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    unsafe { taking.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
        .map_err(|e| format!("capture-read: {e}"))?;
    let row = width as usize * 4;
    let mut bgra = vec![0u8; row * height as usize];
    if !mapped.pData.is_null() {
        for y in 0..height as usize {
            let source = unsafe {
                std::slice::from_raw_parts((mapped.pData as *const u8).add(y * mapped.RowPitch as usize), row)
            };
            bgra[y * row..(y + 1) * row].copy_from_slice(source);
        }
    }
    unsafe { taking.context.Unmap(&staging, 0) };
    Ok(Frame { width, height, bgra })
}

// ------------ Writing ------------
// Premultiplied BGRA turned into straight RGBA, cropped or padded with transparency to exactly the scene's size.

// Writes the frame as a straight-alpha RGBA PNG, cropped or padded to the scene's size.
pub fn write(path: &Path, frame: Frame, size: (i32, i32)) -> Result<(), String> {
    let (w, h) = (size.0.max(1) as u32, size.1.max(1) as u32);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h.min(frame.height) {
        for x in 0..w.min(frame.width) {
            let from = ((y * frame.width + x) * 4) as usize;
            let to = ((y * w + x) * 4) as usize;
            let (b, g, r, a) = (frame.bgra[from], frame.bgra[from + 1], frame.bgra[from + 2], frame.bgra[from + 3]);
            let straight = |c: u8| match a {
                0 => 0,
                255 => c,
                _ => ((u32::from(c) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8,
            };
            rgba[to..to + 4].copy_from_slice(&[straight(r), straight(g), straight(b), a]);
        }
    }
    save(path, w, h, rgba)
}

// Writes a fully transparent PNG of the scene's size.
pub fn write_empty(path: &Path, size: (i32, i32)) -> Result<(), String> {
    let (w, h) = (size.0.max(1) as u32, size.1.max(1) as u32);
    save(path, w, h, vec![0u8; (w * h * 4) as usize])
}

// Saves RGBA bytes as a PNG file.
fn save(path: &Path, w: u32, h: u32, rgba: Vec<u8>) -> Result<(), String> {
    let image = image::RgbaImage::from_raw(w, h, rgba).ok_or("capture-write: wrong size")?;
    image.save_with_format(path, image::ImageFormat::Png).map_err(|e| format!("capture-write: {e}"))
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Snapshot Fixture Tests ------------
    // The merge rules and the reply matching on small hand-made layers.

    #[test]
    fn a_newer_by_args_list_comes_first_and_the_old_plain_reply_becomes_its_default() {
        let mut replies = Map::new();
        replies.insert("get-x".into(), json!({ "success": true, "v": 1 }));
        reply_over(&mut replies, "get-x", &json!({ "$byArgs": [{ "args": ["a"], "reply": { "v": 2 } }] }));
        reply_over(&mut replies, "get-x", &json!({ "$byArgs": [{ "args": ["*", 3], "reply": { "v": 3 } }] }));
        let mut fixture = Fixture::new(json!({ "replies": replies, "config": {} }));
        assert_eq!(fixture.answer("get-x", &[json!("b"), json!(3)]).outcome, Some(Ok(json!({ "v": 3 }))));
        assert_eq!(fixture.answer("get-x", &[json!("a")]).outcome, Some(Ok(json!({ "v": 2 }))));
        assert_eq!(fixture.answer("get-x", &[]).outcome, Some(Ok(json!({ "success": true, "v": 1 }))));
        assert_eq!(fixture.answer("nope", &[]).rule, "unmocked");
    }

    #[test]
    fn objects_merge_deleted_keys_go_and_events_concatenate() {
        let mut merged = json!({ "config": { "a": { "b": 1, "c": 2 } }, "events": [{ "at": 5 }] });
        layer_over(&mut merged, &json!({ "config": { "a": { "c": { "$delete": true }, "d": 4 } }, "events": [{ "at": 1 }] }));
        assert_eq!(merged["config"], json!({ "a": { "b": 1, "d": 4 } }));
        assert_eq!(merged["events"].as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn computed_settings_are_strings_and_a_set_writes_the_dotted_path() {
        let mut fixture = Fixture::new(json!({ "config": { "behavior": { "on": true, "n": 3, "s": "x" } }, "replies": {
            "get-settings": { "$computed": "config.settings" }, "set-config": { "$computed": "config.set" },
            "get-config": { "$computed": "config.get" } } }));
        let settings = fixture.answer("get-settings", &[]).outcome;
        assert_eq!(settings.and_then(Result::ok).map(|reply| reply["settings"].clone()), Some(json!({ "on": "true", "n": "3", "s": "x" })));
        let set = fixture.answer("set-config", &[json!("games.genshin.gamePath"), json!("D:\\G")]);
        assert_eq!(set.then.map(|(name, _)| name).as_deref(), Some("settings-changed"));
        let read = fixture.answer("get-config", &[json!("games.genshin.gamePath")]).outcome;
        assert_eq!(read.and_then(Result::ok).map(|reply| reply["value"].clone()), Some(json!("D:\\G")));
    }

    #[test]
    fn a_macro_argument_that_is_the_whole_string_keeps_its_type() {
        let args = json!({ "downgrade": true, "version": "5.3.0" });
        assert_eq!(fill(&json!("${downgrade}"), &args), json!(true));
        assert_eq!(fill(&json!("v${version}!"), &args), json!("v5.3.0!"));
    }
}

#[cfg(test)]
mod driver_tests {
    use super::*;

    // ------------ Snapshot Driver Tests ------------
    // Name matching with holes, prefixes and collapsed whitespace, and the web roles each kit role answers to.

    fn wanted(parts: &[&str], how: &str) -> Wanted {
        Wanted { parts: parts.iter().map(|part| part.to_string()).collect(), how: how.to_string() }
    }

    #[test]
    fn names_match_exactly_by_prefix_or_anywhere_with_holes() {
        assert!(wanted(&["Downloads"], "prefix").fits("Downloads  3"));
        assert!(!wanted(&["Downloads"], "exact").fits("Downloads 3"));
        assert!(wanted(&["Mods"], "contains").fits("Open Mods now"));
        assert!(wanted(&["Installing ", "% done"], "exact").fits("Installing 42% done"));
        assert!(!wanted(&["Installing ", "% done"], "exact").fits("Installing 42% done!"));
        assert!(wanted(&["a", "b"], "prefix").fits("a x b y"));
    }

    #[test]
    fn web_roles_map_to_kit_roles() {
        assert!(role_fits("switch", Role::Toggle));
        assert!(role_fits("heading", Role::Heading(3)));
        assert!(role_fits("dialog", Role::AlertDialog));
        assert!(!role_fits("button", Role::Link));
        assert_eq!(role_alternates("link"), ["button"]);
    }
}
