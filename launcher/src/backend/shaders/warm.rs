// ------------ Shader Warm Runner ------------
// Runs the staged shader warm helper for a compile job, reads its progress and states, and keeps its output log.
// A stop lets it finish its current items so the driver writes its cache, while a pause suspends it instead.

use std::collections::{BTreeSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use peebify_helpers::shaders::pack::Key;
use peebify_helpers::shaders::warm_states::{self, Reason, State};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::task::JoinHandle;
use windows_sys::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, IDLE_PRIORITY_CLASS};

use crate::backend::{library::game_profiles, system::{fs_util, host, logger, process_utils}};
use super::cache::{self, GameKey, Listing};
use super::compile::SHOW_AFTER_SECS;
use super::gpu::{Caps, Gpu, Vendor};
use super::guard::stage_folder;
use super::outcome::{Code, Failure};
use super::status::{take_u32, target_identity, with_ags, Counts};
use super::{Phase, Progress, ShaderService};
use runtime::{exit_fine, run_warm};

mod runtime;

pub(super) const ADAPTER_CHANGED: &str = "the graphics card changed while compiling";
pub(super) const PACK_FILE: &str = "warm.pack";
pub(super) const STATES_FILE: &str = "states.bin";
pub(super) const ORDER_FILE: &str = "order.bin";
pub(super) const AGS_DLL: &str = "amd_ags_x64.dll";
const ITEMS_FILE: &str = "items.bin";
const ITEMS_MAGIC: &[u8; 8] = b"PEEBITEM";
const ITEMS_VERSION: u32 = 1;
const WORK_SLOTS: usize = 10;
const EMPTY_RETRY: Duration = Duration::from_millis(500);
const CHECKPOINT_EVERY: Duration = Duration::from_secs(30);
const STUCK_AFTER_STOP: Duration = Duration::from_secs(30);
const EXIT_LIMIT: Duration = Duration::from_secs(600);
const HUNG_EXIT_LIMIT: Duration = Duration::from_secs(60);
const HELD_OUTPUT: Duration = Duration::from_secs(30);
const STALL_END_SECS: u64 = 600;
const LINE_WAIT: Duration = Duration::from_secs(1);
const YIELD_CHECK: Duration = Duration::from_secs(1);
const EXIT_POLL: Duration = Duration::from_millis(200);
const STDERR_LINES: usize = 20;
const STDERR_WAIT: Duration = Duration::from_secs(1);
const LOG_FILE: &str = "warm.log";
const LOG_CAP: usize = 256 * 1024;
const LOG_GAP_ROOM: usize = 64;
const STUCK: &str = "the compiler was still busy inside the GPU driver long after Stop, so Peebify closed it; the \
                     items it hadn't finished stay to compile";
const UNSAVED: &str = "the driver was still saving its cache long after the compile ended, so Peebify closed the \
                       compiler; the part of the cache it hadn't saved is lost";
const CLOSED: &str = "the shader compiler closed partway";
const HELD: &str = "the shader compiler exited but another process still held its output, so Peebify stopped waiting";
const UNREAD: &str = "the shader compiler's output couldn't be read";
const OPEN_AFTER_OUTPUT: &str = "the shader compiler closed its output but didn't exit, so Peebify closed it";
const STALLED: &str = "the compile made no progress for 10 minutes (the GPU driver or an add-on stopped responding), \
                       so Peebify closed the compiler; compiling again picks up where it stopped";
const RUNTIME_FAILED: &str = "the shader compiler reported a runtime failure on the system runtime";

static EVENT_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) struct Target {
    pub(super) root: PathBuf,
    pub(super) exe: PathBuf,
    pub(super) exe_name: String,
    pub(super) api: String,
    pub(super) gpu: Gpu,
    pub(super) dir: PathBuf,
    pub(super) ags: Option<Ags>,
    pub(super) ray_tracing: bool,
}

impl Target {
    // Returns the AGS app name the compile registers under, or an empty name when it uses none.
    pub(super) fn ags_app(&self) -> &str {
        self.ags.as_ref().map_or("", |ags| ags.app.as_str())
    }

    // Returns the target identity of this compile, including its AGS app name.
    pub(super) fn identity(&self) -> String {
        with_ags(target_identity(&self.gpu.driver_id, &self.exe_name, &self.api), self.ags_app())
    }

    // Tells whether this target's driver saves its cache behind the creates.
    pub(super) fn saves_behind(&self) -> bool {
        saves_behind(self.gpu.vendor, &self.api)
    }
}

// ------------ What The Driver Has Saved ------------
// AMD saves its D3D12 cache behind the creates, so a run that marks saves counts only items below its last mark.
// A run that couldn't mark counts as before, and a compile Peebify didn't see end there counts nothing.

// Tells whether the driver saves its cache behind the creates, which is AMD on Direct3D 12.
fn saves_behind(vendor: Vendor, api: &str) -> bool {
    vendor == Vendor::Amd && api == "dx12"
}

// Returns how many items the driver has saved, or every item when the run couldn't mark.
fn durable(marking: bool, written: usize) -> usize {
    match marking {
        true => written,
        false => usize::MAX,
    }
}

// Turns created items past the saved mark back into left ones, returning the positions it changed.
pub(super) fn cap_states(states: &mut [u8], durable: usize) -> Vec<usize> {
    let (mut capped, created) = (Vec::new(), State::Created as u8);
    for (at, byte) in states.iter_mut().enumerate().skip(durable).filter(|(_, byte)| **byte == created) {
        *byte = State::Left as u8;
        capped.push(at);
    }
    capped
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Ended {
    Complete,
    Stopped,
    Removed,
    Hang,
    Memory,
    Crashed,
    Killed,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Tally {
    pub(super) reason: Reason,
    pub(super) hr: u32,
    pub(super) count: usize,
}

pub(super) struct WarmEnd {
    pub(super) reported: Counts,
    pub(super) seconds: f64,
    pub(super) ended: Ended,
    pub(super) error: Option<Failure>,
    pub(super) flushing: bool,
    pub(super) noflush: bool,
    pub(super) states: Option<Vec<u8>>,
    pub(super) top: Vec<Tally>,
    pub(super) first: Vec<(usize, u32)>,
    pub(super) keys: BTreeSet<String>,
    pub(super) durable: usize,
}

pub(super) struct Warm<'a> {
    pub(super) game_id: &'a str,
    pub(super) staged: &'a Path,
    pub(super) pack: &'a Path,
    pub(super) states: &'a Path,
    pub(super) order: Option<&'a Path>,
    pub(super) items: usize,
    pub(super) isolate: usize,
    pub(super) before: usize,
    pub(super) total: usize,
    pub(super) target: &'a Target,
    pub(super) prelaunch: bool,
    pub(super) background: bool,
    pub(super) threads: usize,
    pub(super) eased: usize,
    pub(super) memory_mb: u64,
    pub(super) cache_before: Arc<Listing>,
    pub(super) known_keys: BTreeSet<String>,
    pub(super) sdk_version: u32,
    pub(super) hung_ms: u64,
}

// ------------ Running The Compiler ------------
// Its states file is read every 30s as a checkpoint with what the driver has saved, and once more when it ends.
// A game launch waiting while the driver saves after the done line cuts that wait short.
pub(super) type Checkpoint<'a> = &'a mut (dyn FnMut(&[u8], usize) + Send);

// Runs the warm helper for one compile with its own stop signal, keeping the PC awake meanwhile.
pub(super) async fn warm(
    service: &ShaderService,
    run: Warm<'_>,
    checkpoint: Checkpoint<'_>,
) -> Result<WarmEnd, Failure> {
    let name = format!(
        "Local\\PeebifyShaderStop-{}-{}",
        std::process::id(),
        EVENT_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let no_signal = || Failure::new(Code::CompilerStart, "could not create the stop signal");
    let event = create_event(&name).ok_or_else(no_signal)?;
    let _awake = crate::backend::system::platform::CompileGuard::acquire();
    service.bind_stop(Some(event));
    let result = run_warm(service, &run, &name, checkpoint).await;
    service.bind_stop(None);
    close_event(event);
    result
}

// Returns the process priority for the compiler: idle for background jobs, else below normal.
fn priority(prelaunch: bool, background: bool) -> &'static str {
    match background && !prelaunch {
        true => "idle",
        false => "below",
    }
}

// Returns the Windows priority class that matches a priority name.
fn priority_class(priority: &str) -> u32 {
    match priority {
        "idle" => IDLE_PRIORITY_CLASS,
        _ => BELOW_NORMAL_PRIORITY_CLASS,
    }
}

// ------------ Registering Through AGS ------------
// On AMD a D3D12 game proven to cache under its AGS app name compiles under it through the shipped, hash-checked AGS,
// Unreal engines named from the exe's version; elsewhere a plain device. The app is part of the compile's target.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Ags {
    pub(super) dll: PathBuf,
    pub(super) app: String,
    pub(super) engine: String,
}

// Returns the AGS app name a game is proven to cache under on AMD Direct3D 12, or none.
pub(super) fn ags_app<'a>(caps: Caps, api: &str, key: Option<&'a GameKey>) -> Option<&'a str> {
    let proven = key.filter(|key| key.ags && caps.ags_app_key && api == "dx12")?;
    Some(proven.name.as_str()).filter(|name| !name.is_empty())
}

// Returns the AGS settings for a compile when the game is proven to cache under an app name, or none.
pub(super) fn ags_for(
    caps: Caps,
    api: &str,
    key: Option<&GameKey>,
    exe: &Path,
    unreal: bool,
    shipped: impl FnOnce() -> Option<PathBuf>,
) -> Option<Ags> {
    let app = ags_app(caps, api, key)?;
    Some(Ags { dll: shipped()?, app: app.to_string(), engine: engine_name(unreal, file_version(exe)) })
}

// Returns the AGS library Peebify ships, but only when its hash checks out.
pub(super) fn shipped_ags() -> Option<PathBuf> {
    fs_util::resource(AGS_DLL).filter(|dll| trusted_ags(dll))
}

// Tells whether the AGS library's SHA-256 hash matches the trusted one.
fn trusted_ags(dll: &Path) -> bool {
    use sha2::Digest;
    std::fs::read(dll).is_ok_and(|bytes| warm_states::ags_trusted(&sha2::Sha256::digest(bytes)))
}

// Returns the Unreal engine name for AGS from the exe version, or an empty name for other games.
fn engine_name(unreal: bool, version: Option<(u16, u16)>) -> String {
    match version.filter(|(major, _)| unreal && *major >= 4) {
        Some((major, minor)) => format!("UnrealEngine{major}.{minor}"),
        None => String::new(),
    }
}

// Reads the major and minor file version of an exe, or none when it has no version info.
fn file_version(exe: &Path) -> Option<(u16, u16)> {
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, VS_FIXEDFILEINFO,
    };
    let path = process_utils::wide_path(exe);
    let size = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), std::ptr::null_mut()) };
    let mut data = vec![0u8; usize::try_from(size).ok().filter(|size| *size > 0)?];
    if unsafe { GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
        return None;
    }
    let (root, mut info, mut len) = ([0x5c_u16, 0], std::ptr::null_mut(), 0u32);
    let found = unsafe { VerQueryValueW(data.as_ptr().cast(), root.as_ptr(), &mut info, &mut len) } != 0;
    if !found || info.is_null() || (len as usize) < std::mem::size_of::<VS_FIXEDFILEINFO>() {
        return None;
    }
    let fixed = unsafe { std::ptr::read_unaligned(info.cast::<VS_FIXEDFILEINFO>()) };
    Some(((fixed.dwFileVersionMS >> 16) as u16, (fixed.dwFileVersionMS & 0xffff) as u16))
}

// Builds the compiler arguments that pass the AGS library, app and engine names.
fn ags_args(ags: Option<&Ags>) -> Vec<OsString> {
    let Some(ags) = ags else {
        return Vec::new();
    };
    let names = [("--ags-app", &ags.app), ("--ags-engine", &ags.engine)];
    let mut args = vec![OsString::from("--ags-dll"), ags.dll.clone().into_os_string()];
    args.extend(names.into_iter().flat_map(|(flag, name)| [OsString::from(flag), OsString::from(name)]));
    args
}

// ------------ What The Compiler Said ------------
// A done line says how a run ended, an error line fails it, and a compiler gone without either crashed.
// One gone before even its first line was closed as it started and isn't run again.
struct Done {
    reported: Counts,
    seconds: f64,
    ended: Ended,
    top: Vec<Tally>,
    first: Vec<(usize, u32)>,
    memory: Memory,
    noflush: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
struct Memory {
    peak_mb: u64,
    budget_mb: u64,
    workers: usize,
}

impl Done {
    // Turns the done line into how the warm ended, with the states, error and cache keys found.
    fn end(
        self,
        error: Option<Failure>,
        states: Option<Vec<u8>>,
        flushing: bool,
        keys: BTreeSet<String>,
        durable: usize,
    ) -> WarmEnd {
        WarmEnd {
            reported: self.reported,
            seconds: self.seconds,
            ended: self.ended,
            error,
            flushing,
            noflush: self.noflush,
            states,
            top: self.top,
            first: self.first,
            keys,
            durable,
        }
    }
}

// Reads the compiler's done line into its counts, how it ended, top failures and memory use.
fn parse_done(event: &Value) -> Done {
    let num = |k: &str| event.get(k).and_then(Value::as_u64).unwrap_or(0) as usize;
    let (created, refused) = match event.get("created") {
        Some(_) => (num("created"), num("refused")),
        None => (num("done").saturating_sub(num("failed")), num("failed")),
    };
    let reported =
        Counts { items: num("done"), created, refused, unbuilt: num("unbuilt"), crashed: 0, hung: num("hung") };
    let ended = match event.get("ended").and_then(Value::as_str) {
        Some("complete") => Ended::Complete,
        Some("stopped") => Ended::Stopped,
        Some("removed") => Ended::Removed,
        Some("hang") => Ended::Hang,
        Some("memory") => Ended::Memory,
        Some(_) => Ended::Crashed,
        None if event.get("stopped") == Some(&Value::Bool(true)) => Ended::Stopped,
        None => Ended::Complete,
    };
    let list = |k: &str| event.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    let field = |v: &Value, k: &str| v.get(k).and_then(Value::as_u64);
    let top = list("top")
        .iter()
        .filter_map(|t| {
            let reason = Reason::from_code(t.get("reason")?.as_str()?)?;
            Some(Tally { reason, hr: field(t, "hr")? as u32, count: field(t, "count")? as usize })
        })
        .collect();
    let first = list("first")
        .iter()
        .filter_map(|f| Some((field(f, "item")? as usize, field(f, "hr")? as u32)))
        .collect();
    let seconds = event.get("seconds").and_then(Value::as_f64).unwrap_or(0.0);
    let memory = Memory { peak_mb: num("peakMb") as u64, budget_mb: num("budgetMb") as u64, workers: num("workers") };
    let noflush = event.get("noflush") == Some(&Value::Bool(true));
    Done { reported, seconds, ended, top, first, memory, noflush }
}

// Reads a progress line into the progress the Shaders page shows.
fn progress_of(event: &Value, before: usize, total: usize) -> Progress {
    let num = |k: &str| event.get(k).and_then(Value::as_u64).unwrap_or(0) as usize;
    Progress {
        phase: Phase::Compiling,
        done: before + num("done"),
        total,
        rate: event.get("rate").and_then(Value::as_f64).unwrap_or(0.0),
        workers: num("workers"),
        threads: num("threads"),
        refused: num("refused"),
    }
}

// Builds the log line for a compile start: items, exe, card, threads and runtime.
fn start_note(event: &Value, isolate: usize) -> String {
    let text = |k: &str| event.get(k).and_then(Value::as_str).unwrap_or("");
    let num = |k: &str| event.get(k).and_then(Value::as_u64).unwrap_or(0);
    let mut note = format!(
        "compiling {} items as {} on {} ({} of {} threads, {})",
        num("total"),
        text("exe"),
        text("adapter"),
        num("workers"),
        num("threads"),
        text("runtime")
    );
    if event.get("sdkVersion").and_then(Value::as_u64).unwrap_or(0) > 0 {
        note.push_str(" on the game's own runtime");
    }
    if !text("ags").is_empty() {
        note.push_str(&format!(", registered as the AGS app {}", text("ags")));
    }
    if isolate > 0 {
        note.push_str(&format!(", the first {isolate} one at a time"));
    }
    note
}

// Builds the log summary of a finished compile with its counts, top failures and memory peak.
fn done_note(done: &Done, total: usize) -> String {
    let r = &done.reported;
    let mut note = format!(
        "{} of {total} items created, {} refused by the driver, {} Peebify can't build yet, {} hung, in {:.1}s",
        r.created, r.refused, r.unbuilt, r.hung, done.seconds
    );
    let tallies: Vec<String> =
        done.top.iter().map(|t| format!("{} {:#010x} x{}", t.reason.code(), t.hr, t.count)).collect();
    if !tallies.is_empty() {
        note.push_str(&format!(" (most often: {})", tallies.join(", ")));
    }
    let m = done.memory;
    note.push_str(&format!("; its memory peaked at {} MB", m.peak_mb));
    if m.budget_mb > 0 {
        note.push_str(&format!(" of a {} MB budget, with {} workers at the end", m.budget_mb, m.workers));
    }
    if done.noflush {
        note.push_str("; D3DSCache's flushes waited until every create was done");
    }
    note
}

// Works out how a run ended and its failure when the compiler gave no done line.
fn classify(done: Option<Ended>, error: Option<String>, killed: bool, exit: Option<u32>) -> (Ended, Option<Failure>) {
    match (done, error) {
        (Some(ended), _) => (ended, None),
        (None, Some(message)) => (Ended::Failed, Some(Failure::new(helper_code(&message), message))),
        (None, None) if killed => (Ended::Killed, None),
        (None, None) => match exit.and_then(exit_name) {
            Some(name) => (Ended::Crashed, Some(Failure::new(Code::CompilerCrashed, format!("{CLOSED} ({name})")))),
            None => (Ended::Crashed, Some(Failure::new(Code::CompilerCrashed, CLOSED))),
        },
    }
}

// Sorts a compiler error message into a failure code: crash, device or other.
fn helper_code(message: &str) -> Code {
    match message.to_ascii_lowercase() {
        lower if lower.starts_with("the shader compiler failed") => Code::CompilerCrashed,
        lower if ["device", "gpu", "dxgi", "graphics card"].iter().any(|word| lower.contains(word)) => Code::Device,
        _ => Code::Other,
    }
}

// Returns a readable name for a known Windows crash exit code, or none.
fn exit_name(code: u32) -> Option<&'static str> {
    Some(match code {
        0xC000_0005 => "access violation",
        0xC000_0409 => "fail-fast abort",
        0xC000_001D => "illegal instruction",
        0xC000_00FD => "stack overflow",
        0xC000_0374 => "heap corruption",
        0x4000_0015 => "abort",
        _ => return None,
    })
}

// Returns the process exit code, or none when it is unknown.
fn exit_code(status: Option<std::process::ExitStatus>) -> Option<u32> {
    status.and_then(|s| s.code()).map(|code| code as u32)
}

// Formats an exit code for the log, in hex with its name for a crash code.
fn exit_text(code: u32) -> String {
    match exit_name(code) {
        Some(name) => format!("{code:#010x} ({name})"),
        None if code >= 0x4000_0000 => format!("{code:#010x}"),
        None => code.to_string(),
    }
}

// Reads the compiler's item states, logging when they can't be read so nothing counts as compiled.
fn read_states(path: &Path, pid: Option<u32>, items: usize) -> Option<Vec<u8>> {
    let states = pid.and_then(|pid| warm_states::read(path, pid, items));
    if states.is_none() {
        log::warn!(
            "shaders: the compiler's item states in {} couldn't be read, so its items don't count as compiled",
            path.display()
        );
    }
    states
}

// ------------ The Compile Log ------------
// warm.log beside the game's state: the last run's stderr, errors, summary and exit code with the user folder masked,
// at most 256 KiB (first quarter, last three quarters); a failed run names it in the app log, and it stays on this PC.
#[derive(Default)]
struct WarmLog {
    head: String,
    tail: VecDeque<String>,
    tail_bytes: usize,
    left_out: usize,
}

impl WarmLog {
    // Adds a line with the user folder masked, dropping the oldest tail lines once the log passes its cap.
    fn push(&mut self, line: &str) {
        let line = format!("{}\n", logger::mask_profile(line));
        if self.tail.is_empty() && self.left_out == 0 && self.head.len() + line.len() <= LOG_CAP / 4 {
            self.head.push_str(&line);
            return;
        }
        self.tail_bytes += line.len();
        self.tail.push_back(line);
        while self.tail_bytes > LOG_CAP - LOG_CAP / 4 - LOG_GAP_ROOM {
            let Some(gone) = self.tail.pop_front() else {
                break;
            };
            self.tail_bytes -= gone.len();
            self.left_out += gone.len();
        }
    }

    // Returns the log text, noting how many bytes were left out in the middle.
    fn text(&self) -> String {
        let mut text = self.head.clone();
        if self.left_out > 0 {
            text.push_str(&format!("[{} bytes left out]\n", self.left_out));
        }
        text.extend(self.tail.iter().map(String::as_str));
        text
    }
}

type Tail = JoinHandle<Vec<String>>;

// Turns raw output bytes into a line without its line ending.
fn line_of(raw: &[u8]) -> String {
    let line = raw.strip_suffix(b"\n").unwrap_or(raw);
    String::from_utf8_lossy(line.strip_suffix(b"\r").unwrap_or(line)).into_owned()
}

// Starts reading the compiler's stderr into the log, keeping its last 20 lines.
fn read_tail(stderr: tokio::process::ChildStderr, log: Arc<Mutex<WarmLog>>) -> Tail {
    host::spawn(async move {
        let mut tail = VecDeque::with_capacity(STDERR_LINES);
        let (mut stderr, mut raw) = (BufReader::new(stderr), Vec::new());
        loop {
            match stderr.read_until(b'\n', &mut raw).await {
                Ok(0) if raw.is_empty() => break,
                Ok(_) => {}
                Err(_) => {
                    tokio::time::sleep(STDERR_WAIT).await;
                    continue;
                }
            }
            let line = line_of(&std::mem::take(&mut raw));
            log.lock().push(&line);
            if tail.len() == STDERR_LINES {
                tail.pop_front();
            }
            tail.push_back(line);
        }
        tail.into()
    })
}

// Returns the last stderr lines, waiting at most a second for the reader to finish.
async fn tail_lines(tail: Option<Tail>) -> Vec<String> {
    match tail {
        Some(tail) => tokio::time::timeout(STDERR_WAIT, tail).await.ok().and_then(Result::ok).unwrap_or_default(),
        None => Vec::new(),
    }
}

// Writes the compile log with its exit code beside the game state, naming it in the app log on failure.
fn save_log(dir: &Path, game_id: &str, log: &Mutex<WarmLog>, exit: Option<u32>, failed: bool) {
    let path = dir.join(LOG_FILE);
    let text = {
        let mut log = log.lock();
        log.push(&format!("exit code {}", exit.map_or_else(|| "unknown".to_string(), exit_text)));
        log.text()
    };
    match std::fs::write(&path, text) {
        Ok(()) if failed => log::warn!("shaders: {game_id}: the shader compiler's output is in {}", path.display()),
        Ok(()) => {}
        Err(e) => log::warn!("shaders: {game_id}: {} couldn't be written ({e})", path.display()),
    }
}

// Logs the compiler's exit code and its last stderr messages.
fn log_exit(game_id: &str, exit: Option<u32>, lines: &[String]) {
    match exit {
        Some(code) => log::warn!("shaders: {game_id}: the shader compiler exited with code {}", exit_text(code)),
        None => log::warn!("shaders: {game_id}: the shader compiler's exit code couldn't be read"),
    }
    if !lines.is_empty() {
        log::warn!("shaders: {game_id}: the shader compiler's last messages:\n{}", lines.join("\n"));
    }
}

// ------------ How Long A Warm May Take To Exit ------------
// Busy 30s after a stop means stuck in the driver, and after its done line it may save its cache for 10 minutes.
// That wait goes to an exit waiter that measures the cache growth, so the job itself ends at once.
#[derive(Debug, PartialEq, Eq)]
enum Exit {
    Wait,
    Kill(&'static str),
}

// Returns how long the compiler may take to exit after its done line, shorter when a worker hung.
fn exit_limit(hung: usize) -> Duration {
    match hung {
        0 => EXIT_LIMIT,
        _ => HUNG_EXIT_LIMIT,
    }
}

// Tells whether to close the compiler now for being stuck after a stop or saving too long.
fn exit_action(stop_at: Option<Instant>, done_at: Option<Instant>, now: Instant, limit: Duration) -> Exit {
    match (stop_at, done_at) {
        (_, Some(done)) if now.saturating_duration_since(done) > limit => Exit::Kill(UNSAVED),
        (Some(stop), None) if now.saturating_duration_since(stop) > STUCK_AFTER_STOP => Exit::Kill(STUCK),
        _ => Exit::Wait,
    }
}

// Returns how long to still wait for the compiler to exit and the reason to log if it doesn't.
fn exit_wait(
    stop_at: Option<Instant>,
    done_at: Option<Instant>,
    now: Instant,
    limit: Duration,
) -> (Duration, &'static str) {
    match (stop_at, done_at) {
        (_, Some(done)) => (limit.saturating_sub(now.saturating_duration_since(done)), UNSAVED),
        (Some(stop), None) => (STUCK_AFTER_STOP.saturating_sub(now.saturating_duration_since(stop)), STUCK),
        (None, None) => (limit, OPEN_AFTER_OUTPUT),
    }
}

type Child = tokio::process::Child;

// Waits up to a time for the compiler to exit, closing it if it doesn't, and tells whether it was late.
async fn wait_exit(child: &mut Child, left: Duration) -> (Option<std::process::ExitStatus>, bool) {
    match tokio::time::timeout(left, child.wait()).await {
        Ok(status) => (status.ok(), false),
        Err(_) => {
            let _ = child.start_kill();
            (child.wait().await.ok(), true)
        }
    }
}

// Hands a stopped compiler to a background waiter that measures the cache growth once it exits.
fn hand_off(
    service: &ShaderService,
    run: &Warm<'_>,
    mut child: Child,
    (done_at, limit): (Instant, Duration),
    (tail, log): (Option<Tail>, Arc<Mutex<WarmLog>>),
    found: &BTreeSet<String>,
) {
    let Some(pid) = child.id() else {
        return;
    };
    let game_id = run.game_id.to_string();
    log::info!("shaders: {game_id}: the stopped compiler is closing while the driver saves its cache");
    service.inner.lock().exiting.insert(game_id.clone(), pid);
    let (vendor, api, seq) = (run.target.gpu.vendor, run.target.api.clone(), EVENT_SEQ.load(Ordering::Relaxed));
    let before = Arc::clone(&run.cache_before);
    let keys: BTreeSet<String> = run.known_keys.union(found).cloned().collect();
    let (app, states, dir) = (service.app.clone(), run.states.to_path_buf(), run.target.dir.clone());
    host::spawn(async move {
        let (status, killed) = wait_exit(&mut child, limit.saturating_sub(done_at.elapsed())).await;
        if killed {
            log::warn!("shaders: {game_id}: {UNSAVED}");
        }
        let grown = match EVENT_SEQ.load(Ordering::Relaxed) == seq {
            true => {
                cache::forget_cache_used();
                Some(cache::growth(&before, &*cache::measure(vendor, &api).await, &keys))
            }
            false => None,
        };
        let _ = std::fs::remove_file(&states);
        let exit = exit_code(status);
        let lines = tail_lines(tail).await;
        save_log(&dir, &game_id, &log, exit, !exit_fine(exit));
        if !exit_fine(exit) {
            log_exit(&game_id, exit, &lines);
        }
        if grown.is_none() {
            log::info!(
                "shaders: {game_id}: another compile started before the stopped one closed, so its cache growth \
                 isn't measured"
            );
        }
        let service = super::service(&app);
        let mut inner = service.inner.lock();
        if let Some(grown) = grown {
            *inner.exit_growth.entry(game_id.clone()).or_default() += grown;
        }
        if inner.exiting.get(&game_id) == Some(&pid) {
            inner.exiting.remove(&game_id);
        }
    });
}

// ------------ Waiting For A Warm To Exit ------------
// NVIDIA gives a second same-name process its own cache, so neither the game nor a new warm starts while a warm copy
// still exits (found through the stage folder's real path); a long wait shows 'finishing' on the Play card.
impl ShaderService {
    // Waits until an earlier compiler copy of this game has exited, so nothing new starts beside it.
    pub(super) async fn wait_for_warm_exit(&self, game_id: &str, cancel: Option<&AtomicBool>) {
        let stage = stage_folder(&self.app, game_id);
        let name = game_profiles::client_process_name(game_profiles::profile(game_id));
        let leftover = match &stage {
            Some(stage) => process_utils::find_by_name_under(name, stage).await,
            None => None,
        };
        if let Some(pid) = leftover {
            resume_pid(pid);
        }
        let started = Instant::now();
        let (mut noted, mut shown) = (false, false);
        loop {
            let (handed, released) = {
                let inner = self.inner.lock();
                (inner.exiting.contains_key(game_id), inner.launching.get(game_id).is_some_and(|l| l.released))
            };
            let left = leftover.filter(|pid| process_utils::is_pid_alive(*pid));
            if (!handed && left.is_none()) || released || cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                break;
            }
            if started.elapsed() > EXIT_LIMIT {
                if let (Some(_), Some(stage)) = (left, &stage) {
                    log::warn!("shaders: {game_id}: {UNSAVED}");
                    process_utils::terminate_by_name_under(name, stage).await;
                }
                break;
            }
            if !noted && started.elapsed().as_secs_f64() >= SHOW_AFTER_SECS {
                noted = true;
                if let Some(pid) = left.filter(|_| !handed) {
                    log::info!("shaders: {game_id}: a compiler from an earlier run (pid {pid}) still saves its cache");
                }
                shown = self.show_finishing(game_id);
            }
            tokio::time::sleep(EXIT_POLL).await;
        }
        if shown && !self.inner.lock().active.as_ref().is_some_and(|a| a.game_id == game_id) {
            self.emit_idle(game_id);
        }
    }
}

// ------------ The Work Folder ------------
// A compile keeps its pack, order file, items.bin (item keys with their target) and states file in work/, or work-1 to
// work-9 when one can't be emptied; only the created items of a run Peebify didn't see end are read back first.

// Lists the work folder and its spare slots for a game.
fn work_folders(dir: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    (0..WORK_SLOTS).map(move |slot| match slot {
        0 => dir.join("work"),
        n => dir.join(format!("work-{n}")),
    })
}

// Returns the first work folder that can be emptied, or fails when none can.
pub(super) async fn work_folder(dir: &Path) -> Result<PathBuf, Failure> {
    let dir = dir.to_path_buf();
    let picked = host::spawn_blocking(move || pick_work(&dir, empty_folder)).await;
    let none = || Failure::new(Code::Prepare, "could not prepare a work folder for the shader compiler");
    picked.ok().flatten().ok_or_else(none)
}

// Returns the first work folder the emptying check accepts.
fn pick_work(dir: &Path, mut empty: impl FnMut(&Path) -> bool) -> Option<PathBuf> {
    work_folders(dir).find(|work| empty(work))
}

// Empties and recreates a work folder, trying once more after a short wait before giving up.
fn empty_folder(work: &Path) -> bool {
    let emptied = || (!work.exists() || std::fs::remove_dir_all(work).is_ok()) && std::fs::create_dir_all(work).is_ok();
    if emptied() {
        return true;
    }
    std::thread::sleep(EMPTY_RETRY);
    if emptied() {
        return true;
    }
    log::warn!("shaders: {} is held by another program, so the compile uses another work folder", work.display());
    false
}

// Removes every work folder of a game along with its item list.
pub(super) fn clear_work(dir: &Path) {
    for work in work_folders(dir) {
        let _ = std::fs::remove_file(work.join(ITEMS_FILE));
        let _ = std::fs::remove_dir_all(&work);
    }
}

// Writes the item list with its target identity into a work folder.
pub(super) fn write_items(work: &Path, identity: &str, keys: &[Key]) -> Result<(), String> {
    let path = work.join(ITEMS_FILE);
    std::fs::write(&path, encode_items(identity, keys)).map_err(|e| format!("could not write {}: {e}", path.display()))
}

// Encodes the target identity and item keys into the item list format.
fn encode_items(identity: &str, keys: &[Key]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ITEMS_MAGIC.len() + 12 + identity.len() + keys.len() * 20);
    out.extend_from_slice(ITEMS_MAGIC);
    out.extend_from_slice(&ITEMS_VERSION.to_le_bytes());
    out.extend_from_slice(&(identity.len() as u32).to_le_bytes());
    out.extend_from_slice(identity.as_bytes());
    out.extend_from_slice(&(keys.len() as u32).to_le_bytes());
    out.extend(keys.iter().flatten());
    out
}

// Decodes an item list into its target identity and keys, or none when it is malformed.
fn decode_items(bytes: &[u8]) -> Option<(&str, Vec<Key>)> {
    let (version, rest) = take_u32(bytes.strip_prefix(ITEMS_MAGIC.as_slice())?)?;
    let (len, rest) = take_u32(rest).filter(|_| version == ITEMS_VERSION)?;
    let (identity, rest) = rest.split_at_checked(len as usize)?;
    let (count, rest) = take_u32(rest)?;
    let (keys, tail) = rest.as_chunks::<20>();
    (tail.is_empty() && keys.len() == count as usize).then_some((std::str::from_utf8(identity).ok()?, keys.to_vec()))
}

// Returns the keys of the items whose state is created.
pub(super) fn created_keys(states: &[u8], keys: &[Key]) -> Vec<Key> {
    keys.iter().zip(states).filter(|(_, state)| **state == State::Created as u8).map(|(key, _)| *key).collect()
}

// Reads back the created items of earlier runs left in the work folders whose target matches.
pub(super) fn leftover_created(dir: &Path, owns: impl Fn(&str) -> bool) -> Vec<Key> {
    let mut created = Vec::new();
    for work in work_folders(dir) {
        let Ok(items) = std::fs::read(work.join(ITEMS_FILE)) else {
            continue;
        };
        let Some((_, keys)) = decode_items(&items).filter(|(owner, _)| owns(owner)) else {
            continue;
        };
        if let Some(states) = warm_states::read_left(&work.join(STATES_FILE), keys.len()) {
            created.extend(created_keys(&states, &keys));
        }
    }
    created
}

// ------------ Stop Signal ------------
// A named event the compiler checks between items: set, it finishes what it is compiling and exits, so the driver
// writes its cache. The process is closed only when it is stuck after a stop or still running past the exit limit.

// Creates the named stop event the compiler checks, or none when Windows refuses.
fn create_event(name: &str) -> Option<usize> {
    use windows_sys::Win32::System::Threading::CreateEventW;
    let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, peebify_helpers::common::wide(name).as_ptr()) };
    (!handle.is_null()).then_some(handle as usize)
}

// Sets the stop event so the compiler finishes its current items and exits.
pub(super) fn set_event(handle: usize) {
    use windows_sys::Win32::System::Threading::SetEvent;
    unsafe { SetEvent(handle as _) };
}

// Closes the stop event handle.
fn close_event(handle: usize) {
    use windows_sys::Win32::Foundation::CloseHandle;
    unsafe { CloseHandle(handle as _) };
}

// ------------ Suspending The Compiler ------------
// Pause and the person's return suspend the compiler instead of stopping it, and every stop resumes it first; one left
// by an earlier run is resumed when found, so its own parent watch can close it.
#[link(name = "ntdll")]
extern "system" {
    // Suspends every thread of a process through ntdll, returning its status code.
    fn NtSuspendProcess(process: *mut std::ffi::c_void) -> i32;
    // Resumes every thread of a suspended process through ntdll, returning its status code.
    fn NtResumeProcess(process: *mut std::ffi::c_void) -> i32;
}

// Suspends or resumes the compiler process, logging when Windows refuses.
pub(super) fn suspend_process(handle: usize, suspend: bool) {
    let status = unsafe {
        match suspend {
            true => NtSuspendProcess(handle as _),
            false => NtResumeProcess(handle as _),
        }
    };
    if status < 0 {
        let what = if suspend { "suspended" } else { "resumed" };
        log::warn!("shaders: the shader compiler couldn't be {what} (status {:#010x})", status as u32);
    }
}

// Resumes a compiler left suspended by an earlier run, found by its process id.
pub(super) fn resume_pid(pid: u32) {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SUSPEND_RESUME};
    let handle = unsafe { OpenProcess(PROCESS_SUSPEND_RESUME, 0, pid) };
    if !handle.is_null() {
        suspend_process(handle as usize, false);
        unsafe { CloseHandle(handle) };
    }
}

#[cfg(test)]
mod tests;
