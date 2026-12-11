// ------------ Shader Warm Runner ------------
// Runs the staged shader warm helper for a compile job, reads its progress and states, and keeps its output log.
// A stop lets it finish its current items so the driver writes its cache, while a pause suspends it instead.

use std::collections::{BTreeSet, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use peebify_helpers::shaders::pack::Key;
use peebify_helpers::shaders::warm_states::{
    self, Reason, State, ADAPTER_MISSING_EXIT, AGILITY_FAILED_EXIT, COMMIT_UNSEEN_EXIT, HUNG_MS,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::task::JoinHandle;
use windows_sys::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, IDLE_PRIORITY_CLASS};

use crate::backend::library::game_profiles;
use crate::backend::shaders::amd::GameKey;
use crate::backend::shaders::cache::{self, Listing};
use crate::backend::shaders::compile::{self, Sampler, SHOW_AFTER_SECS};
use crate::backend::shaders::d3dscache::on_d3dscache;
use crate::backend::shaders::gpu::{self, Caps, Gpu, Vendor};
use crate::backend::shaders::jobs::{stage_folder, Code, Failure, WarmPid};
use crate::backend::shaders::status::{
    behavior, decode_keys, encode_keys, game_dir, load_state, same_target, take_u32, target_identity, with_ags,
    write_key_file, Counts, GameState,
};
use crate::backend::shaders::unity;
use crate::backend::shaders::{Phase, Progress, ShaderService};
use crate::backend::system::host::App;
use crate::backend::system::{fs_util, host, logger, process};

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
// AMD saves its D3D12 cache behind the creates and Vulkan saves Unity's file as it goes, so a marking run counts only
// items below its last mark; a run that couldn't mark counts as before, one Peebify didn't see end counts nothing.

// Tells whether the cache is saved behind the creates: AMD's on Direct3D 12, and Unity's cache file on Vulkan.
fn saves_behind(vendor: Vendor, api: &str) -> bool {
    (vendor == Vendor::Amd && api == "dx12") || api == "vulkan"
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
    let path = process::wide_path(exe);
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

// ------------ Unity's Vulkan Cache File ------------
// A Vulkan compile starts from the game's own cache file and the last compile's copy, and saves into that copy.

// Builds the compiler arguments that name Unity's cache files on Vulkan, or none for Direct3D.
fn pso_args(target: &Target) -> Vec<OsString> {
    if target.api != "vulkan" {
        return Vec::new();
    }
    let pending = target.dir.join(unity::PSO_PENDING);
    let game = unity::data_dir(&target.exe).and_then(|data| unity::pso_cache(&data));
    let seeds = game.into_iter().chain([pending.clone()]).filter(|seed| seed.is_file());
    let named = seeds.flat_map(|seed| [OsString::from("--pso-seed"), seed.into_os_string()]);
    let mut args: Vec<OsString> = named.collect();
    args.extend([OsString::from("--pso-out"), pending.into_os_string()]);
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
            Some(stage) => process::find_by_name_under(name, stage).await,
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
            let left = leftover.filter(|pid| process::is_pid_alive(*pid));
            if (!handed && left.is_none()) || released || cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                break;
            }
            if started.elapsed() > EXIT_LIMIT {
                if let (Some(_), Some(stage)) = (left, &stage) {
                    log::warn!("shaders: {game_id}: {UNSAVED}");
                    process::terminate_by_name_under(name, stage).await;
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

// ------------ Choosing The Direct3D 12 Runtime And The Graphics Card ------------
// A game's own Agility runtime is tried first and, if no device can be made on it, the compile runs again on the system
// runtime; a card not found (a driver update gives it a new LUID) fails as changed, and the service finds it again.

enum Attempt {
    Done(WarmEnd),
    AgilityFailed,
    AdapterMissing,
}

// Tells whether the game's own Direct3D 12 runtime failed to make a device, so the run goes again.
fn agility_failed(sdk_version: u32, done_missing: bool, exit: Option<u32>) -> bool {
    sdk_version > 0 && done_missing && exit == Some(AGILITY_FAILED_EXIT)
}

// Tells whether the compiler exited because it couldn't find the chosen graphics card.
fn adapter_missing(done_missing: bool, exit: Option<u32>) -> bool {
    done_missing && exit == Some(ADAPTER_MISSING_EXIT)
}

// Runs the compile on the game's own runtime first, then on the system one when no device can be made.
async fn run_warm(
    service: &ShaderService,
    run: &Warm<'_>,
    stop_event: &str,
    checkpoint: Checkpoint<'_>,
) -> Result<WarmEnd, Failure> {
    match attempt(service, run, stop_event, &mut *checkpoint, run.sdk_version).await? {
        Attempt::Done(end) => return Ok(end),
        Attempt::AdapterMissing => return Err(adapter_lost(run.game_id)),
        Attempt::AgilityFailed => {}
    }
    log::warn!(
        "shaders: {}: the game's own Direct3D 12 runtime couldn't create a device, so the compile runs again on the \
         system runtime",
        run.game_id
    );
    match attempt(service, run, stop_event, checkpoint, 0).await? {
        Attempt::Done(end) => Ok(end),
        Attempt::AdapterMissing => Err(adapter_lost(run.game_id)),
        Attempt::AgilityFailed => Err(Failure::new(Code::Device, RUNTIME_FAILED)),
    }
}

// Logs that the chosen graphics card was not found and returns the changed card failure.
fn adapter_lost(game_id: &str) -> Failure {
    log::warn!("shaders: {game_id}: the compiler didn't find the graphics card Peebify chose, so it compiled nothing");
    Failure::new(Code::Device, ADAPTER_CHANGED)
}

// Starts the compiler once, follows its output until it ends or is closed, and returns how it ended.
async fn attempt(
    service: &ShaderService,
    run: &Warm<'_>,
    stop_event: &str,
    checkpoint: Checkpoint<'_>,
    sdk_version: u32,
) -> Result<Attempt, Failure> {
    let (vendor, device, subsystem) = run.target.gpu.ids;
    let priority = priority(run.prelaunch, run.background);
    let mut cmd = tokio::process::Command::new(run.staged);
    cmd.arg("--pack")
        .arg(run.pack)
        .arg("--states")
        .arg(run.states)
        .args(["--stop-event", stop_event])
        .args(["--adapter", &format!("{:x}", run.target.gpu.luid)])
        .args(["--adapter-id", &format!("{vendor:x}:{device:x}:{subsystem:x}")])
        .args(["--parent", &std::process::id().to_string()])
        .args(["--priority", priority])
        .args(["--threads", &run.threads.to_string()])
        .args(["--memory-mb", &run.memory_mb.to_string()])
        .args(["--sdk-version", &sdk_version.to_string()])
        .args(["--hung-ms", &run.hung_ms.to_string()])
        .args(ags_args(run.target.ags.as_ref()))
        .current_dir(run.staged.parent().unwrap_or(Path::new(".")))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .creation_flags(process::CREATE_NO_WINDOW | priority_class(priority));
    if run.isolate > 0 {
        cmd.args(["--isolate", &run.isolate.to_string()]);
    }
    if let Some(order) = run.order {
        cmd.arg("--order").arg(order);
    }
    if run.eased < run.threads {
        cmd.args(["--eased", &run.eased.to_string()]);
    }
    if no_flush(&run.target.gpu, &run.target.api) {
        cmd.arg("--no-flush");
    }
    cmd.args(pso_args(run.target));
    let since_ms = crate::backend::now_ms();
    let mut child = cmd
        .spawn()
        .map_err(|e| Failure::new(Code::CompilerStart, format!("could not start the shader compiler: {e}")))?;
    if let Some(handle) = child.raw_handle() {
        process::bind_to_launcher(handle);
    }
    let pid = child.id();
    let _warm = WarmPid::new(service, pid);
    let mut sampler: Option<Sampler> = None;
    let silent = || Failure::new(Code::CompilerSilent, "no output from the shader compiler");
    let stdout = child.stdout.take().ok_or_else(silent)?;
    service.bind_process(child.raw_handle().map(|handle| handle as usize));
    let log = Arc::new(Mutex::new(WarmLog::default()));
    let tail = child.stderr.take().map(|stderr| read_tail(stderr, Arc::clone(&log)));
    let (mut stdout, mut raw) = (BufReader::new(stdout), Vec::new());
    let mut finished: Option<Done> = None;
    let mut error: Option<String> = None;
    let mut started = None::<Instant>;
    let (mut stop_at, mut done_at) = (None::<Instant>, None::<Instant>);
    let (mut stuck, mut shown, mut settling, mut stalled, mut heard) = (false, false, false, false, false);
    let (mut yield_checked, mut saved_at) = (Instant::now(), Instant::now());
    let (mut exited_at, mut limit, mut unread, mut killed) = (None::<Instant>, EXIT_LIMIT, false, false);
    let (mut marking, mut written, mut hurried) = (false, 0, false);
    loop {
        if yield_checked.elapsed() >= YIELD_CHECK {
            yield_checked = Instant::now();
            service.tick();
        }
        if saved_at.elapsed() >= CHECKPOINT_EVERY {
            saved_at = Instant::now();
            tokio::task::block_in_place(|| {
                if let Some(states) = pid.and_then(|pid| warm_states::read(run.states, pid, run.items)) {
                    checkpoint(&states, durable(marking, written));
                }
            });
        }
        let now = Instant::now();
        if service.cancel_requested() {
            stop_at.get_or_insert(now);
        }
        if let Exit::Kill(why) = exit_action(stop_at, done_at, now, limit) {
            log::warn!("shaders: {}: {why}", run.game_id);
            let _ = child.start_kill();
            (stuck, killed) = (done_at.is_none(), true);
            break;
        }
        if exited_at.is_none() && matches!(child.try_wait(), Ok(Some(_))) {
            exited_at = Some(now);
        }
        if exited_at.is_some_and(|at| now.saturating_duration_since(at) > HELD_OUTPUT) {
            log::warn!("shaders: {}: {HELD}", run.game_id);
            break;
        }
        if done_at.is_none() && stop_at.is_none() && service.stalled_secs().is_some_and(|s| s >= STALL_END_SECS) {
            log::warn!("shaders: {}: {STALLED}", run.game_id);
            let _ = child.start_kill();
            (stuck, stalled, killed) = (true, true, true);
            break;
        }
        if let (Some(at), Some(_), None) = (done_at, stop_at, exited_at) {
            if let Some(done) = finished.take() {
                let states = read_states(run.states, pid, run.items);
                let keys = compile::sampled(sampler.take()).await;
                hand_off(service, run, child, (at, limit), (tail, log), &keys);
                return Ok(Attempt::Done(done.end(None, states, true, keys, durable(marking, written))));
            }
        }
        if marking && done_at.is_some() && stop_at.is_none() && !hurried {
            hurried = service.hurry_for_launch(run.game_id);
        }
        if !shown && settling && done_at.is_some_and(|at| at.elapsed().as_secs_f64() >= SHOW_AFTER_SECS) {
            shown = service.show_finishing(run.game_id);
        }
        let line = match tokio::time::timeout(LINE_WAIT, stdout.read_until(b'\n', &mut raw)).await {
            Ok(Ok(0)) if raw.is_empty() => break,
            Ok(Ok(_)) => line_of(&std::mem::take(&mut raw)),
            Ok(Err(e)) => {
                if !std::mem::replace(&mut unread, true) {
                    log::warn!("shaders: {}: {UNREAD} ({e})", run.game_id);
                }
                tokio::time::sleep(LINE_WAIT).await;
                continue;
            }
            Err(_) => continue,
        };
        heard = true;
        let Ok(event) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let num = |k: &str| event.get(k).and_then(Value::as_f64).unwrap_or(0.0);
        let done_so_far = |event: &Value| run.before + event.get("done").and_then(Value::as_u64).unwrap_or(0) as usize;
        match event.get("event").and_then(Value::as_str) {
            Some("start") => {
                log::info!("shaders: {}: {}", run.game_id, start_note(&event, run.isolate));
                started = Some(Instant::now());
                marking = run.target.saves_behind() && event.get("marking") == Some(&Value::Bool(true));
                service.progress(Phase::Compiling, run.before, run.total, 0.0);
            }
            Some("written") => {
                let at = event.get("at").and_then(Value::as_u64).unwrap_or(0) as usize;
                written = written.max(at.min(run.items));
            }
            Some("progress") => {
                if sampler.is_none() {
                    let vendor = run.target.gpu.vendor;
                    let api = run.target.api.as_str();
                    sampler = pid.and_then(|pid| Sampler::start(vendor, api, pid, &run.known_keys, since_ms));
                }
                service.report(progress_of(&event, run.before, run.total))
            }
            Some("note") => {
                log::warn!("shaders: {}: {}", run.game_id, event["message"].as_str().unwrap_or_default());
            }
            Some("memory") => {
                log::info!("shaders: {}: {}", run.game_id, event["message"].as_str().unwrap_or_default());
            }
            Some("done") => {
                let done = parse_done(&event);
                let note = done_note(&done, num("total") as usize);
                log::info!("shaders: {}: {note}", run.game_id);
                log.lock().push(&note);
                done_at = Some(Instant::now());
                limit = exit_limit(done.reported.hung);
                service.bind_process(None);
                settling = matches!(done.ended, Ended::Complete | Ended::Stopped);
                if settling && !service.cancel_requested() {
                    service.progress(Phase::Finishing, done_so_far(&event), run.total, 0.0);
                }
                finished = Some(done);
            }
            Some("error") => {
                error = event["message"].as_str().map(str::to_string);
                log.lock().push(&format!("error: {}", error.as_deref().unwrap_or_default()));
            }
            _ => {}
        }
    }
    service.bind_process(None);
    let keys = compile::sampled(sampler.take()).await;
    let (left, why) = exit_wait(stop_at, done_at, Instant::now(), limit);
    let (status, late) = match killed {
        true => (child.wait().await.ok(), false),
        false => wait_exit(&mut child, left).await,
    };
    if late {
        log::warn!("shaders: {}: {why}", run.game_id);
        stuck |= done_at.is_none() && stop_at.is_some();
    }
    let exit = exit_code(status);
    let failed = !exit_fine(exit) || finished.is_none();
    let rerun = agility_failed(sdk_version, finished.is_none(), exit);
    let lines = tail_lines(tail).await;
    save_log(&run.target.dir, run.game_id, &log, exit, failed && !rerun);
    if rerun {
        return Ok(Attempt::AgilityFailed);
    }
    if adapter_missing(finished.is_none(), exit) {
        return Ok(Attempt::AdapterMissing);
    }
    let states = read_states(run.states, pid, run.items);
    let (ended, message) = match stalled {
        true => (Ended::Failed, Some(Failure::new(Code::DriverHung, STALLED))),
        false if !heard && !stuck => (Ended::Failed, Some(compile::start_failure(&run.target.exe_name))),
        false => classify(finished.as_ref().map(|d| d.ended), error, stuck, exit),
    };
    if failed {
        log_exit(run.game_id, exit, &lines);
    }
    let ran_for = |at: Instant| stop_at.unwrap_or_else(Instant::now).saturating_duration_since(at).as_secs_f64();
    let durable = durable(marking, written);
    Ok(Attempt::Done(match finished {
        Some(done) => done.end(message, states, false, keys, durable),
        None => WarmEnd {
            reported: Counts::default(),
            seconds: started.map_or(0.0, ran_for),
            ended,
            error: message,
            flushing: false,
            noflush: false,
            states,
            top: Vec::new(),
            first: Vec::new(),
            keys,
            durable,
        },
    }))
}

impl ShaderService {
    // Signals the compiler to stop waiting for the driver's save when its game is launching.
    fn hurry_for_launch(&self, game_id: &str) -> bool {
        let inner = self.inner.lock();
        let active = inner.active.as_ref().filter(|active| active.game_id == game_id);
        let waits = inner.launching.contains_key(game_id);
        let Some(event) = active.and_then(|active| active.stop_event).filter(|_| waits) else {
            return false;
        };
        log::info!("shaders: {game_id} is launching, so its compiler stops waiting for the driver to save its cache");
        set_event(event);
        true
    }
}

// Tells whether the compiler exit code counts as a clean exit.
fn exit_fine(exit: Option<u32>) -> bool {
    matches!(exit, Some(0)) || exit == Some(COMMIT_UNSEEN_EXIT)
}

// ------------ Shader Speed ------------
// How many threads and how much memory a compile gets and how fast it runs on them: its own cold measured speed on the
// same driver and flush mode scaled to the threads, else other games' on the same vendor and API, else the vendor's.

// ------------ Threads ------------
// Auto gives a compile every logical processor but two, and a background compile a quarter of them. A setting chooses
// up to all of them.

// Returns how many logical processors the PC has, at least one.
pub(super) fn logical_cpus() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

// Reads a thread count setting capped at the processor count, or zero when it is Auto or unreadable.
fn threads_value(app: &App, key: &str) -> usize {
    behavior(app, key)
        .as_str()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .map_or(0, |n| n.min(logical_cpus()))
}

// Returns the Auto thread count: all processors but two, or a quarter of them in the background.
pub(super) fn auto_threads(background: bool) -> usize {
    let logical = logical_cpus();
    if background {
        (logical / 4).max(1)
    } else {
        logical.saturating_sub(2).max(1)
    }
}

// Returns the threads a compile gets from its setting, falling back to Auto.
pub(super) fn threads_for(app: &App, background: bool) -> usize {
    let key = if background { "shaderBackgroundThreads" } else { "shaderThreads" };
    match threads_value(app, key) {
        0 => auto_threads(background),
        n => n,
    }
}

// ------------ Compile Memory ------------
// What a compile may gain after loading its pack: Auto gives 2, 4, 6 or 8 GB up to 20, 28, 40 or 56 GB of RAM, then a
// quarter (at least 16); the setting spans 2 GB to RAM less 2 GB (at least 16), and background compiles use Auto.
pub(in crate::backend) const MIN_COMPILE_MEMORY_GB: u64 = 2;

// Returns the PC's installed memory in GB, or zero when Windows cannot tell.
pub(in crate::backend) fn ram_gb() -> f64 {
    peebify_helpers::shaders::physical_memory().map_or(0.0, |(total, _)| total as f64 / (1u64 << 30) as f64)
}

// Returns the Auto compile memory for this much RAM, from 2 GB up to a quarter of large amounts.
pub(super) fn auto_memory_gb(ram_gb: f64) -> u64 {
    match ram_gb {
        gb if gb <= 20.0 => 2,
        gb if gb <= 28.0 => 4,
        gb if gb <= 40.0 => 6,
        gb if gb <= 56.0 => 8,
        gb => ((gb / 4.0).floor() as u64).max(16),
    }
}

// Returns the most compile memory the setting allows: RAM less 2 GB, at least 16.
pub(in crate::backend) fn max_memory_gb(ram_gb: f64) -> u64 {
    (ram_gb.floor() as u64).saturating_sub(2).max(16)
}

// Picks the compile memory in GB from the setting, using Auto for background compiles.
fn budget_gb(setting: u64, background: bool, ram_gb: f64) -> u64 {
    match (setting, background) {
        (0, _) | (_, true) => auto_memory_gb(ram_gb),
        (gb, false) => gb.clamp(MIN_COMPILE_MEMORY_GB, max_memory_gb(ram_gb)),
    }
}

// Returns the memory budget in MB a compile may use after loading its pack.
pub(super) fn memory_budget_mb(app: &App, background: bool) -> u64 {
    let setting = behavior(app, "shaderCompileMemory").as_str().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    budget_gb(setting, background, ram_gb()) * 1024
}

// ------------ Measuring ------------
// Only a cold compile measures, from clean legs in one flush mode with 1,000 pipelines in over a second.
// D3D12 on NVIDIA 621 and later skips D3DSCache's flushes, so the flush mode is kept with the speed.
const MEASURE_FROM: usize = 1_000;

// Tells whether this card and API compile without D3DSCache flushes.
pub(super) fn no_flush(gpu: &Gpu, api: &str) -> bool {
    api == "dx12" && on_d3dscache(gpu)
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(rename_all = "camelCase")]
pub(super) struct Speed {
    pub(super) rate: f64,
    pub(super) workers: usize,
    pub(super) api: String,
    pub(super) vendor: String,
    pub(super) items: usize,
    #[serde(default)]
    pub(super) driver: String,
    #[serde(default)]
    pub(super) noflush: bool,
}

#[derive(Serialize, Deserialize, Default, Clone, Copy, PartialEq, Debug)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct ColdRun {
    pub(super) items: usize,
    pub(super) created: usize,
    pub(super) secs: f64,
    pub(super) worker_secs: f64,
    pub(super) noflush: Option<bool>,
}

// Adds a clean leg to the cold run, dropping the run when the leg's flush mode differs.
pub(super) fn add_leg(cold: &mut Option<ColdRun>, leg: &Counts, secs: f64, workers: usize, clean: bool, noflush: bool) {
    let Some(run) = cold.as_mut().filter(|_| clean && secs > 0.0) else {
        return;
    };
    if run.noflush.is_some_and(|mode| mode != noflush) {
        *cold = None;
        return;
    }
    run.noflush = Some(noflush);
    run.items += leg.items;
    run.created += leg.created;
    run.secs += secs;
    run.worker_secs += secs * workers as f64;
}

// Turns a cold run into a saved speed, or nothing when it made too few pipelines or ran too briefly.
pub(super) fn measured(cold: Option<ColdRun>, api: &str, gpu: &Gpu, items: usize) -> Option<Speed> {
    let run = cold.filter(|run| run.created >= MEASURE_FROM && run.secs > 1.0)?;
    let workers = ((run.worker_secs / run.secs).round() as usize).max(1);
    let (api, vendor, driver) = (api.to_string(), gpu.vendor.as_str().to_string(), gpu.driver_id.clone());
    let noflush = run.noflush.unwrap_or_default();
    Some(Speed { rate: run.items as f64 / run.secs, workers, api, vendor, items, driver, noflush })
}

// ------------ Estimating ------------
// A game takes its own speed on this driver, then its older rate, then its peers', then the vendor's.
// A speed saved before drivers were kept still counts while flushes stay on.
const D3D11_DEVICES: usize = 4;
const D3D11_CURVE: [(usize, f64); 4] = [(0, 0.0), (2, 714.0), (4, 1_030.0), (8, 1_130.0)];

// Returns how many workers a compile runs on this API, at most four devices on D3D11.
pub(super) fn workers(api: &str, threads: usize) -> usize {
    match api {
        "dx11" => threads.clamp(1, D3D11_DEVICES),
        _ => threads.max(1),
    }
}

// Returns the D3D11 rate for a device count along the measured curve.
fn devices_rate(devices: usize) -> f64 {
    let (mut low, mut rate) = (0, 0.0);
    for (at, value) in D3D11_CURVE {
        if devices <= at {
            return rate + (value - rate) * (devices - low) as f64 / (at - low).max(1) as f64;
        }
        (low, rate) = (at, value);
    }
    rate
}

// Tells whether a speed holds a real positive rate.
fn usable(speed: &&Speed) -> bool {
    speed.rate.is_finite() && speed.rate > 0.0
}

// Scales a speed to another thread count, in proportion on D3D12 and along the curve on D3D11.
pub(super) fn scaled(speed: &Speed, threads: usize) -> f64 {
    let to = workers(&speed.api, threads);
    match speed.api.as_str() {
        "dx11" => speed.rate * devices_rate(to) / devices_rate(workers("dx11", speed.workers)),
        _ => speed.rate / speed.workers.max(1) as f64 * to as f64,
    }
}

// Returns the vendor's default speed for an API, for when nothing has been measured.
fn vendor_speed(api: &str, vendor: Vendor) -> Speed {
    let (rate, workers) = match api {
        "dx11" => (devices_rate(D3D11_DEVICES), D3D11_DEVICES),
        _ => {
            let (rate, workers) = gpu::caps(vendor).d3d12_rate;
            (f64::from(rate), workers)
        }
    };
    let (vendor, driver) = (vendor.as_str().to_string(), String::new());
    Speed { rate, workers, api: api.to_string(), vendor, items: 0, driver, noflush: false }
}

// Estimates a game's compile rate for these threads on the current card and flush mode.
pub(super) fn rate_for(state: &GameState, api: &str, gpu: &Gpu, others: &[Speed], threads: usize) -> Option<f64> {
    rate_with(state, api, gpu, no_flush(gpu, api), others, threads)
}

// Estimates a compile rate from the game's own speed, its older rate, its peers' or the vendor's.
fn rate_with(state: &GameState, api: &str, gpu: &Gpu, noflush: bool, others: &[Speed], threads: usize) -> Option<f64> {
    let vendor = gpu.vendor;
    let fits = |speed: &&Speed| usable(speed) && speed.api == api && speed.vendor == vendor.as_str();
    let same_run = |speed: &&Speed| {
        fits(speed)
            && match speed.driver.is_empty() {
                true => !speed.noflush && !noflush,
                false => speed.driver == gpu.driver_id,
            }
    };
    if let Some(own) = state.speed.as_ref().filter(same_run) {
        return Some(scaled(own, threads));
    }
    if let Some(rate) = state.rate.filter(|rate| state.speed.is_none() && rate.is_finite() && *rate > 0.0) {
        return Some(rate);
    }
    let same: Vec<&Speed> = others.iter().filter(same_run).collect();
    let pool = match same.is_empty() {
        true => others.iter().filter(fits).collect(),
        false => same,
    };
    if !pool.is_empty() {
        let weight = |speed: &Speed| speed.items.max(1) as f64;
        let time: f64 = pool.iter().map(|speed| weight(speed) / scaled(speed, threads)).sum();
        return Some(pool.iter().map(|speed| weight(speed)).sum::<f64>() / time);
    }
    Some(vendor_speed(api, vendor)).filter(|speed| usable(&speed)).map(|speed| scaled(&speed, threads))
}

// Returns the seconds left for the pending items, or nothing without a rate or work.
pub(super) fn secs_for(pending: usize, rate: Option<f64>) -> Option<f64> {
    rate.filter(|rate| *rate > 0.0 && pending > 0).map(|rate| pending as f64 / rate)
}

impl ShaderService {
    // Collects the saved speeds of every shader game.
    pub(super) fn speeds(&self) -> Vec<Speed> {
        game_profiles::shader_game_ids().filter_map(|id| load_state(&game_dir(&self.app, id)).speed).collect()
    }
}

// ------------ Time Left ------------
// A running compile's time left follows its speed since the job began, with paused and yielded time left out; until
// it has run 30 seconds and 1,000 items, the helper's recent speed stands in. The recent speed stays the one shown.
const OVERALL_ITEMS: usize = 1_000;
const OVERALL_SECS: f64 = 30.0;

#[derive(Clone, Copy, Default, Debug)]
pub(in crate::backend) struct Overall {
    first: Option<usize>,
    secs: f64,
    since: Option<Instant>,
    pub(super) recent: Option<f64>,
}

impl Overall {
    // Records progress and returns the rate for time left, the recent one until enough has run.
    pub(super) fn note(&mut self, done: usize, recent: f64, now: Instant) -> f64 {
        if let Some(since) = self.since {
            self.secs += now.saturating_duration_since(since).as_secs_f64();
        }
        let first = *self.first.get_or_insert(done);
        (self.since, self.recent) = (Some(now), Some(recent));
        let items = done.saturating_sub(first);
        match items >= OVERALL_ITEMS && self.secs >= OVERALL_SECS {
            true => items as f64 / self.secs,
            false => recent,
        }
    }

    // Stops or restarts the running clock as the compile is held or let go.
    pub(super) fn hold(&mut self, held: bool, now: Instant) {
        match (held, self.since) {
            (true, Some(since)) => {
                self.secs += now.saturating_duration_since(since).as_secs_f64();
                self.since = None;
            }
            (false, None) if self.first.is_some() => self.since = Some(now),
            _ => {}
        }
    }
}

// ------------ Shader Compile Crashes ------------
// Runs a compile again past pipelines that crash or hang the graphics driver or outgrow the PC's memory.
// crashed.bin keeps the pipelines this driver skips, and after a driver update the old ones are probed alone first.

const MAX_FRUITLESS: usize = 20;
const MAX_FRESH_STARTS: usize = 8;
const FRESH_PROGRESS: usize = 1000;
const RUN_SLACK: usize = 20;
const STORM_CRASHES: usize = 1000;
pub(super) const MAX_HUNG_MS: u64 = 300_000;
const RESET_WINDOW_MS: i64 = 60_000;
const RESETS_ALLOWED: usize = 3;
const AGAIN: &str = "compiling again picks up where it stopped";

// Spells a pipeline key as lowercase hex for log lines.
pub(super) fn hex(key: &Key) -> String {
    key.iter().map(|b| format!("{b:02x}")).collect()
}

// ------------ Running Again After A Crash ------------
// Items in flight at a crash, device loss or hang become suspects, and the next run takes them one at a time.
// A lone suspect at a device loss is skipped on this driver. Too many runs or a crash storm end the job.
#[derive(Default)]
pub(super) struct Tries {
    runs: usize,
    fruitless: usize,
    total: usize,
    crashed: usize,
    passed: usize,
    stuck: usize,
    fewer: usize,
    ran: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum GiveUp {
    Runs,
    Fruitless,
    Storm,
    Memory,
}

impl Tries {
    // Raises the item count the run limit is measured against, never lowering it.
    pub(super) fn for_total(&mut self, total: usize) {
        self.total = self.total.max(total);
    }

    // Returns the thread count for the next run, capped while a memory run eased it, and remembers it.
    pub(super) fn eased(&mut self, threads: usize) -> usize {
        self.ran = match self.fewer {
            0 => threads,
            fewer => fewer.min(threads),
        };
        self.ran
    }

    // Returns the eased thread count after a slow memory run, or zero when all threads may run.
    pub(super) fn fewer(&self) -> usize {
        self.fewer
    }

    // Tells whether the job should give up, for a crash storm, too many runs or too many fruitless ones.
    fn exhausted(&self) -> Option<GiveUp> {
        if self.crashed >= STORM_CRASHES && self.crashed * 4 > self.passed {
            Some(GiveUp::Storm)
        } else if self.runs > self.total * 2 + RUN_SLACK {
            Some(GiveUp::Runs)
        } else if self.fruitless >= MAX_FRUITLESS {
            Some(GiveUp::Fruitless)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Culprit {
    Crashes(usize),
    Skip(usize),
    Memory(usize),
}

impl Culprit {
    // Returns the position of the blamed item among the run's written keys.
    fn index(self) -> usize {
        match self {
            Culprit::Crashes(index) | Culprit::Skip(index) | Culprit::Memory(index) => index,
        }
    }

    // Writes the log line telling why the blamed pipeline is skipped and for how long.
    fn note(self, key: &Key) -> String {
        match self {
            Culprit::Crashes(_) => format!(
                "pipeline {} was being compiled when the graphics driver lost its device, so it is skipped on this \
                 driver from now on",
                hex(key)
            ),
            Culprit::Skip(_) => format!(
                "the compiler closed while pipeline {} was compiled on its own, so it is skipped for this compile and \
                 tried again next time",
                hex(key)
            ),
            Culprit::Memory(_) => format!(
                "pipeline {} outgrew the PC's memory while it was compiled on its own, so it is skipped for this \
                 compile and tried again next time",
                hex(key)
            ),
        }
    }
}

#[derive(PartialEq, Eq, Debug)]
pub(super) enum Next {
    Relaunch { culprit: Option<Culprit>, order: Vec<usize>, isolate: usize, stuck: Vec<usize> },
    GiveUp(GiveUp),
}

// Tells whether an item's state byte means it is done with, whether created or not.
fn finished(byte: u8) -> bool {
    let done = [State::Created, State::Refused, State::Unbuildable, State::Unsupported, State::Hung];
    State::from_byte(byte).is_some_and(|state| done.contains(&state))
}

// Plans the run after a crash, device loss or hang, or gives up, putting the suspects first to run alone.
pub(super) fn next_run(states: &[u8], ended: Ended, isolate: usize, tries: &mut Tries) -> Next {
    let indices = |wanted: &dyn Fn(State) -> bool| -> Vec<usize> {
        (0..states.len()).filter(|i| State::from_byte(states[*i]).is_some_and(wanted)).collect()
    };
    let suspects = indices(&|s| matches!(s, State::Running | State::Suspect));
    let isolated: Vec<usize> = suspects.iter().copied().filter(|i| *i < isolate).collect();
    let culprit = match (ended, suspects.as_slice(), isolated.as_slice()) {
        (Ended::Removed, [one], _) | (Ended::Removed, _, [one]) => Some(Culprit::Crashes(*one)),
        (Ended::Crashed, [one], [_]) => Some(Culprit::Skip(*one)),
        _ => None,
    };
    let hung = indices(&|s| s == State::Hung);
    let (stuck, retry): (Vec<usize>, Vec<usize>) = hung.into_iter().partition(|i| *i < isolate);
    tries.runs += 1;
    tries.passed += states.iter().filter(|byte| finished(**byte)).count() + usize::from(culprit.is_some());
    tries.crashed += usize::from(matches!(culprit, Some(Culprit::Crashes(_))));
    let found = culprit.is_some() || !retry.is_empty() || !stuck.is_empty();
    tries.fruitless = if found { 0 } else { tries.fruitless + 1 };
    if let Some(why) = tries.exhausted() {
        return Next::GiveUp(why);
    }
    let blamed = culprit.map(Culprit::index);
    let first: Vec<usize> = suspects.into_iter().filter(|i| Some(*i) != blamed).chain(retry).collect();
    let isolate = first.len();
    let order = first.into_iter().chain(indices(&|s| matches!(s, State::Waiting | State::Left))).collect();
    Next::Relaunch { culprit, order, isolate, stuck }
}

// ------------ Starting Afresh For Memory ------------
// A run out of memory goes on with what it left, and a slow one takes its items in flight alone on half the workers.
// An item starved alone waits for the next compile. More than 8 runs in a row that finish nothing give up.

// Plans the run after the compiler ran out of memory, easing threads when it got little done, or gives up.
pub(super) fn fresh_run(states: &[u8], isolate: usize, tries: &mut Tries) -> Next {
    let state = |at: &usize| match State::from_byte(states[*at]) {
        Some(State::Suspect) => Some(State::Running),
        state => state,
    };
    let moved = states.iter().filter(|byte| finished(**byte)).count();
    let in_flight: Vec<usize> = (0..states.len()).filter(|at| state(at) == Some(State::Running)).collect();
    let culprit = match in_flight.as_slice() {
        [one] if moved == 0 && (*one < isolate || tries.ran == 1) => Some(Culprit::Memory(*one)),
        _ => None,
    };
    tries.passed += moved + usize::from(culprit.is_some());
    tries.stuck = if moved == 0 { tries.stuck + 1 } else { 0 };
    if tries.stuck > MAX_FRESH_STARTS {
        return Next::GiveUp(GiveUp::Memory);
    }
    let fast = moved >= FRESH_PROGRESS || moved * 4 >= states.len();
    tries.fewer = if fast { 0 } else { (tries.ran / 2).max(1) };
    let blamed = culprit.map(Culprit::index);
    let alone = |at: &usize| match state(at) {
        Some(State::Starved) => *at >= isolate,
        Some(State::Running) => !fast && Some(*at) != blamed,
        _ => false,
    };
    let after = |at: &usize| match state(at) {
        Some(State::Waiting | State::Left) => true,
        Some(State::Running) => fast,
        _ => false,
    };
    let first: Vec<usize> = (0..states.len()).filter(alone).collect();
    let isolate = first.len();
    let order = first.into_iter().chain((0..states.len()).filter(after)).collect();
    Next::Relaunch { culprit, order, isolate, stuck: Vec::new() }
}

// Counts the items starved of memory that this compile gives up on.
pub(super) fn starved(states: &[u8], ended: Ended, isolate: usize) -> usize {
    let given_up = |at: usize| match ended {
        Ended::Memory => at < isolate,
        Ended::Stopped | Ended::Killed | Ended::Failed => false,
        _ => true,
    };
    states.iter().enumerate().filter(|(at, byte)| **byte == State::Starved as u8 && given_up(*at)).count()
}

// ------------ Going On From The First Pack ------------
// A run started again writes no pack: it keeps the first one and names, in an order file, which of its items it takes
// and in what order, with the keys of just those in items.bin.
pub(super) type Leg = (Vec<usize>, Vec<Key>);

// Picks the given items from the first pack's indices and keys, in the new order.
fn reordered(packed: &[usize], written: &[Key], order: &[usize]) -> Leg {
    order.iter().filter_map(|at| Some((*packed.get(*at)?, *written.get(*at)?))).unzip()
}

// Writes the order file and item keys for a restarted run and returns its new indices and keys.
pub(super) async fn order_leg(
    work: &Path,
    identity: &str,
    (packed, written): Leg,
    order: Vec<usize>,
) -> Result<Leg, String> {
    let (work, identity) = (work.to_path_buf(), identity.to_string());
    host::spawn_blocking(move || {
        let (packed, written) = reordered(&packed, &written, &order);
        let _ = std::fs::remove_file(work.join(STATES_FILE));
        let path = work.join(ORDER_FILE);
        std::fs::write(&path, warm_states::encode_order(&packed))
            .map_err(|e| format!("could not write {}: {e}", path.display()))?;
        write_items(&work, &identity, &written)?;
        Ok((packed, written))
    })
    .await
    .map_err(|e| e.to_string())?
}

// ------------ Slow Pipelines ------------
// An item in the driver past the hang limit is tried alone, and each hang alone doubles the limit up to 300s.
// One that hangs alone at 300s is skipped on this driver. A stop ends a complete run only if hung items were left.
pub(super) struct Slow {
    pub(super) ms: u64,
    hung: HashSet<Key>,
}

impl Default for Slow {
    // Starts the hang limit at the helper's default with no item seen hanging yet.
    fn default() -> Self {
        Slow { ms: HUNG_MS, hung: HashSet::new() }
    }
}

impl Slow {
    // Doubles the hang limit when a slow item proved it short, and returns the items to retry alone or skip.
    pub(super) fn settle(&mut self, written: &[Key], states: &[u8], stuck: &[usize]) -> (Vec<usize>, Vec<Key>) {
        let is = |byte: u8, state: State| State::from_byte(byte) == Some(state);
        let pairs = || written.iter().zip(states.iter().copied());
        let slow_but_done = pairs().any(|(key, byte)| self.hung.contains(key) && is(byte, State::Created));
        let room = self.ms < MAX_HUNG_MS;
        if room && (slow_but_done || !stuck.is_empty()) {
            self.ms = (self.ms * 2).min(MAX_HUNG_MS);
        }
        self.hung.extend(pairs().filter(|(_, byte)| is(*byte, State::Hung)).map(|(key, _)| *key));
        match room {
            true => (stuck.to_vec(), Vec::new()),
            false => (Vec::new(), stuck.iter().filter_map(|at| written.get(*at).copied()).collect()),
        }
    }
}

pub(super) struct AfterRun {
    pub(super) next: Option<Next>,
    pub(super) culprit: Option<Culprit>,
    pub(super) hung_out: Vec<Key>,
    pub(super) starved: usize,
}

// Decides the next run after one ends, along with the item blamed and the hung ones to skip.
pub(super) fn after_run(
    end: &mut WarmEnd,
    cancel: &AtomicBool,
    learned: &mut BTreeSet<String>,
    isolate: usize,
    tries: &mut Tries,
    slow: &mut Slow,
    written: &[Key],
) -> AfterRun {
    let hung_left = end.states.as_deref().is_some_and(|states| states.contains(&(State::Hung as u8)));
    if end.ended == Ended::Complete && hung_left && cancel.load(Ordering::Acquire) {
        end.ended = Ended::Stopped;
    }
    learned.append(&mut end.keys);
    cache::forget_cache_used();
    let starved = end.states.as_deref().map_or(0, |states| starved(states, end.ended, isolate));
    let mut next = match (end.ended, end.states.as_deref()) {
        (Ended::Crashed | Ended::Removed | Ended::Hang, Some(states)) => {
            Some(next_run(states, end.ended, isolate, tries))
        }
        (Ended::Complete, Some(states)) if hung_left => Some(next_run(states, end.ended, isolate, tries)),
        (Ended::Memory, Some(states)) => Some(fresh_run(states, isolate, tries)),
        _ => None,
    };
    let mut hung_out = Vec::new();
    if let (Some(Next::Relaunch { order, isolate, stuck, .. }), Some(states)) = (next.as_mut(), end.states.as_deref()) {
        let (retry, out) = slow.settle(written, states, stuck);
        *isolate += retry.len();
        order.splice(0..0, retry);
        stuck.clear();
        hung_out = out;
    }
    let culprit = match &next {
        Some(Next::Relaunch { culprit, .. }) => *culprit,
        _ => None,
    };
    if matches!(&next, Some(Next::Relaunch { order, .. }) if order.is_empty()) {
        (next, end.ended) = (None, Ended::Complete);
    }
    AfterRun { next, culprit, hung_out, starved }
}

// Logs the blamed pipeline and saves it to crashed.bin when it crashed the driver.
pub(super) fn blame(
    game_id: &str,
    culprit: Option<Culprit>,
    written: &[Key],
    crashed: &mut Crashes,
    crashed_path: &Path,
    identity: &str,
) -> Result<Option<(Culprit, Key)>, String> {
    let Some((culprit, key)) = culprit.and_then(|c| Some((c, *written.get(c.index())?))) else {
        return Ok(None);
    };
    log::warn!("shaders: {game_id}: {}", culprit.note(&key));
    if matches!(culprit, Culprit::Crashes(_)) && crashed.skip.insert(key) {
        crashed.save(crashed_path, identity)?;
    }
    Ok(Some((culprit, key)))
}

// Adds pipelines that hung alone at the longest limit to crashed.bin, saving it only when any were new.
pub(super) fn skip_hung(
    game_id: &str,
    hung: &[Key],
    crashed: &mut Crashes,
    crashed_path: &Path,
    identity: &str,
) -> Result<(), String> {
    let added = hung.iter().filter(|key| crashed.skip.insert(**key)).count();
    if added > 0 {
        log::warn!(
            "shaders: {game_id}: {added} pipelines hung the graphics driver for over {}s on their own, so they are \
             skipped on this driver from now on",
            MAX_HUNG_MS / 1000
        );
        crashed.save(crashed_path, identity)?;
    }
    Ok(())
}

// Names the reason a run ended, for the job's message.
pub(super) fn ending(ended: Ended) -> &'static str {
    match ended {
        Ended::Removed => "the graphics driver lost its device",
        Ended::Hang => "the graphics driver kept hanging",
        Ended::Complete => "some pipelines hung the graphics driver",
        Ended::Memory => "the compiler grew too large",
        _ => "the shader compiler closed partway",
    }
}

// Builds the failure shown when a compile gives up, worded for what kept going wrong.
pub(super) fn gave_up(ended: Ended, culprits: usize, why: GiveUp) -> Failure {
    let detail = match (why, ended, culprits) {
        (GiveUp::Memory, ..) => format!(
            "the compiler kept outgrowing the PC's memory without finishing a pipeline, so the compile stopped; {AGAIN}"
        ),
        (GiveUp::Storm, _, n) => format!(
            "the graphics driver crashed on {n} pipelines, too large a share of this compile, so it stopped; {AGAIN} \
             past them"
        ),
        (_, Ended::Hang, _) => format!("the graphics driver kept hanging, so the compile stopped; {AGAIN}"),
        (_, _, 0) => "the graphics driver kept crashing, and no single pipeline could be blamed".into(),
        (_, _, 1) => format!("1 pipeline that crashes the graphics driver was skipped, but it kept crashing; {AGAIN}"),
        (_, _, n) => {
            format!("{n} pipelines that crash the graphics driver were skipped, but it kept crashing; {AGAIN}")
        }
    };
    let code = match (why, ended) {
        (GiveUp::Memory, _) => Code::CompilerCrashed,
        (_, Ended::Hang) => Code::DriverHung,
        _ => Code::DriverCrashed,
    };
    Failure::new(code, detail)
}

// ------------ Driver Resets ------------
// Windows stops the PC after five GPU resets within a minute, so a compile holds its next run while three device
// losses fall within the last minute.

// Returns how long to hold the next run while three device losses fall within a minute, or nothing.
pub(super) fn reset_pause(resets: &[i64], now: i64) -> Option<u64> {
    let recent: Vec<i64> = resets.iter().copied().filter(|at| now - at < RESET_WINDOW_MS).collect();
    if recent.len() < RESETS_ALLOWED {
        return None;
    }
    let oldest = recent[recent.len() - RESETS_ALLOWED];
    Some((oldest + RESET_WINDOW_MS - now).max(0) as u64)
}

// ------------ Crashed Pipelines ------------
// crashed.bin belongs to a driver, exe, API and AGS app: this driver's skip list, then an older driver's probes.
// Probes run alone first, and one that fails puts them all in the skip list. A complete compile drops the rest.
#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub(super) struct Crashes {
    pub(super) skip: HashSet<Key>,
    pub(super) probe: HashSet<Key>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kept {
    As,
    Rewrite,
    Remove,
}

#[derive(PartialEq, Eq, Debug)]
pub(super) enum Probed {
    Going,
    Failed(HashSet<Key>),
    Passed(usize),
}

impl Crashes {
    // Tells whether a pipeline is on this driver's skip list.
    pub(super) fn contains(&self, key: &Key) -> bool {
        self.skip.contains(key)
    }

    // Writes crashed.bin with the skip list and, while there is one, the probe list.
    pub(super) fn save(&self, path: &Path, identity: &str) -> Result<(), String> {
        let sections: Vec<&HashSet<Key>> = match self.probe.is_empty() {
            true => vec![&self.skip],
            false => vec![&self.skip, &self.probe],
        };
        write_key_file(path, &encode_keys(identity, &sections))
    }

    // Ends probing when a probe failed, skipping every probe, or when a complete compile passed them.
    pub(super) fn settle_probe(&mut self, failed: bool, complete: bool) -> Probed {
        match (self.probe.is_empty(), failed, complete) {
            (true, ..) | (false, false, false) => Probed::Going,
            (false, true, _) => {
                let probed = std::mem::take(&mut self.probe);
                self.skip.extend(probed.iter().copied());
                Probed::Failed(probed)
            }
            (false, false, true) => Probed::Passed(std::mem::take(&mut self.probe).len()),
        }
    }
}

// Tells whether a saved identity is the same target on another driver.
fn other_driver(saved: &str, identity: &str, caps: Caps) -> bool {
    let rest = |identity: &str| identity.split_once('|').map(|(_, rest)| format!("|{rest}"));
    match (rest(saved), rest(identity)) {
        (Some(saved), Some(now)) => same_target(&saved, &now, caps),
        _ => false,
    }
}

// Carries saved crash lists to this target, turning an old driver's into probes and dropping others.
pub(super) fn carried(saved: Option<(String, Crashes)>, identity: &str, caps: Caps) -> (Crashes, Kept) {
    match saved {
        Some((owner, crashes)) if same_target(&owner, identity, caps) => (crashes, Kept::As),
        Some((owner, Crashes { skip, probe })) if other_driver(&owner, identity, caps) => {
            let probe: HashSet<Key> = skip.into_iter().chain(probe).collect();
            let kept = if probe.is_empty() { Kept::Remove } else { Kept::Rewrite };
            (Crashes { skip: HashSet::new(), probe }, kept)
        }
        Some(_) => (Crashes::default(), Kept::Remove),
        None => (Crashes::default(), Kept::As),
    }
}

// Reads crashed.bin's identity, skip list and probe list, or nothing when it is missing or unreadable.
fn read_crashed(path: &Path) -> Option<(String, Crashes)> {
    let (identity, sections) = decode_keys(&std::fs::read(path).ok()?)?;
    let mut sections = sections.into_iter();
    let skip = sections.next()?;
    Some((identity, Crashes { skip, probe: sections.next().unwrap_or_default() }))
}

// Returns the crash lists for this target, rewriting or removing crashed.bin to match.
pub(super) fn crashed_for(path: &Path, identity: &str, caps: Caps) -> Crashes {
    let (crashes, kept) = carried(read_crashed(path), identity, caps);
    match kept {
        Kept::As => {}
        Kept::Rewrite => {
            let _ = crashes.save(path, identity);
        }
        Kept::Remove => {
            let _ = std::fs::remove_file(path);
        }
    }
    crashes
}

// Orders item indices with the probed pipelines first.
pub(super) fn probe_order(keys: &[Key], probe: &HashSet<Key>) -> Vec<usize> {
    let (first, rest): (Vec<usize>, Vec<usize>) = (0..keys.len()).partition(|at| probe.contains(&keys[*at]));
    first.into_iter().chain(rest).collect()
}

// Counts the probed pipelines at the front of the written keys, the ones that run alone.
pub(super) fn leading(written: &[Key], probe: &HashSet<Key>) -> usize {
    written.iter().take_while(|key| probe.contains(*key)).count()
}

// Tells whether any probed pipeline was refused, hung, suspected or blamed in this run.
pub(super) fn probe_failed(
    probe: &HashSet<Key>,
    written: &[Key],
    states: Option<&[u8]>,
    culprit: Option<Culprit>,
) -> bool {
    let probed = |at: usize| written.get(at).is_some_and(|key| probe.contains(key));
    let failed = |byte: &u8| matches!(State::from_byte(*byte), Some(State::Refused | State::Hung | State::Suspect));
    let alone = states.is_some_and(|states| states.iter().enumerate().any(|(at, byte)| probed(at) && failed(byte)));
    alone || culprit.is_some_and(|culprit| probed(culprit.index()))
}

// Drops probed items from a run order and returns how many suspects are left at its front.
pub(super) fn without_probed(
    order: Vec<usize>,
    suspects: usize,
    written: &[Key],
    probed: &HashSet<Key>,
) -> (Vec<usize>, usize) {
    let kept = |at: &usize| written.get(*at).is_none_or(|key| !probed.contains(key));
    let suspects = order.iter().take(suspects).filter(|at| kept(at)).count();
    (order.into_iter().filter(kept).collect(), suspects)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use peebify_helpers::shaders::warm_states::{ADAPTER_MISSING_EXIT, AGILITY_FAILED_EXIT, COMMIT_UNSEEN_EXIT};

    use crate::backend::shaders::d3dscache::windows_keeps;
    use crate::backend::shaders::gpu::{self, Vendor};

    use super::{adapter_missing, agility_failed, *};

    // ------------ Shader Warm Runner Tests ------------
    // AGS registration on AMD, work folders and what a compile leaves behind, the item list and checkpoints, stopping a
    // stuck or hung warm, and reading the helper's output lines.

    fn proven(name: &str, ags: bool) -> GameKey {
        GameKey { key: super::super::amd::name_key(name), name: name.into(), ags, reachable: true }
    }

    #[test]
    fn only_amd_registers_a_proven_ags_app_through_the_dll_peebify_ships_and_only_for_direct3d_12() {
        let exe = Path::new("games/Client-Win64-Shipping.exe");
        let shipped = || Some(PathBuf::from("resources/amd_ags_x64.dll"));
        let unused = || -> Option<PathBuf> { panic!("only a compile that registers an app looks for the DLL") };
        let (amd, nvidia) = (gpu::caps(Vendor::Amd), gpu::caps(Vendor::Nvidia));
        let key = proven("Client", true);
        let ags = ags_for(amd, "dx12", Some(&key), exe, true, shipped).unwrap();
        assert_eq!((ags.dll, ags.app.as_str()), (PathBuf::from("resources/amd_ags_x64.dll"), "Client"));
        assert_eq!(ags.engine, "", "an exe without a version names no engine");
        assert_eq!(ags_for(amd, "dx12", Some(&key), exe, true, || None), None, "the shipped DLL missing or changed");
        assert_eq!(ags_for(nvidia, "dx12", Some(&key), exe, true, unused), None, "an NVIDIA compile never loads AGS");
        assert_eq!(ags_for(amd, "dx11", Some(&key), exe, true, unused), None, "AGS registers Direct3D 12 devices");
        assert_eq!(ags_for(amd, "dx12", Some(&proven("Client-Win64-Shipping.exe", false)), exe, true, unused), None);
        assert_eq!(ags_for(amd, "dx12", None, exe, true, unused), None, "an app name is used once a launch proved it");
        assert_eq!(ags_app(amd, "dx12", Some(&proven("", true))), None);
    }

    #[test]
    fn only_the_ags_build_peebify_ships_passes_its_check() {
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources").join(AGS_DLL);
        assert!(trusted_ags(&shipped), "the pinned SHA-256 is the bundled build's");
        let dir = std::env::temp_dir().join(format!("peebify-warm-ags-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bytes = std::fs::read(&shipped).unwrap();
        let changed = dir.join(AGS_DLL);
        std::fs::write(&changed, &bytes[..bytes.len() - 1]).unwrap();
        assert!(!trusted_ags(&changed), "a changed file");
        assert!(!trusted_ags(&dir.join("missing.dll")), "a missing one");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_compiler_gets_the_ags_arguments_only_with_a_registration_and_unreal_names_its_engine_version() {
        assert!(ags_args(None).is_empty());
        let (dll, engine) = (PathBuf::from("resources/amd_ags_x64.dll"), "UnrealEngine4.26".to_string());
        let ags = Ags { dll, app: "Client".into(), engine };
        let args: Vec<String> = ags_args(Some(&ags)).iter().map(|arg| arg.to_string_lossy().into_owned()).collect();
        let wanted =
            ["--ags-dll", "resources/amd_ags_x64.dll", "--ags-app", "Client", "--ags-engine", "UnrealEngine4.26"];
        assert_eq!(args, wanted);
        assert_eq!(engine_name(true, Some((4, 26))), "UnrealEngine4.26");
        assert_eq!(engine_name(true, Some((5, 3))), "UnrealEngine5.3");
        assert_eq!(engine_name(true, Some((1, 0))), "", "a project version, not the engine's");
        assert_eq!(engine_name(false, Some((4, 26))), "", "only Unreal names its engine this way");
        assert_eq!(engine_name(true, None), "");
        let file = std::env::current_exe().unwrap();
        assert!(file_version(&file).is_none_or(|(major, _)| major < 100), "reads the fixed version when there is one");
    }

    #[test]
    fn a_compile_registered_as_an_ags_app_is_a_target_of_its_own() {
        let mut target = Target {
            root: PathBuf::from("games"),
            exe: PathBuf::from("games/Client-Win64-Shipping.exe"),
            exe_name: "Client-Win64-Shipping.exe".into(),
            api: "dx12".into(),
            gpu: Gpu {
                vendor: Vendor::Amd,
                name: "GPU".into(),
                luid: 1,
                ids: (0x1002, 0x744c, 0),
                memory: 0,
                driver_id: "d".into(),
                driver_version: String::new(),
            },
            dir: PathBuf::from("data"),
            ags: None,
            ray_tracing: true,
        };
        assert_eq!(target.identity(), "d|Client-Win64-Shipping.exe|dx12");
        let dll = PathBuf::from("resources/amd_ags_x64.dll");
        target.ags = Some(Ags { dll, app: "Client".into(), engine: String::new() });
        assert_eq!(target.identity(), "d|Client-Win64-Shipping.exe|dx12|ags=Client");
        assert_eq!(target.ags_app(), "Client");
    }

    #[test]
    fn the_first_work_folder_that_can_be_emptied_is_used() {
        let dir = Path::new("data\\game");
        assert_eq!(pick_work(dir, |_| true), Some(dir.join("work")));
        let mut tried = Vec::new();
        let held = |work: &Path| {
            tried.push(work.file_name().unwrap().to_string_lossy().to_string());
            !work.ends_with("work") && !work.ends_with("work-1")
        };
        assert_eq!(pick_work(dir, held), Some(dir.join("work-2")));
        assert_eq!(tried, ["work", "work-1", "work-2"], "the folders after it are left alone");
        assert_eq!(pick_work(dir, |_| false), None, "ten held folders and the compile can't run");
    }

    fn leftover(work: &Path, identity: &str, keys: &[Key], states: &[u8]) {
        std::fs::create_dir_all(work).unwrap();
        write_items(work, identity, keys).unwrap();
        let mut file = warm_states::header(4321, states.len() as u32).to_vec();
        file.extend(states);
        std::fs::write(work.join(STATES_FILE), file).unwrap();
    }

    #[test]
    fn a_compile_peebify_didnt_see_end_leaves_only_its_created_items_behind() {
        let dir = std::env::temp_dir().join(format!("peebify-warm-left-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let keys: Vec<Key> = (1u8..=6).map(|b| [b; 20]).collect();
        let (created, running, left) = (State::Created as u8, State::Running as u8, State::Left as u8);
        let states = [created, running, State::Suspect as u8, created, left, State::Refused as u8];
        leftover(&dir.join("work"), "d|Game.exe|dx11", &keys, &states);
        leftover(&dir.join("work-3"), "d|Game.exe|dx11", &keys[..2], &[left, created]);
        leftover(&dir.join("work-4"), "old|Game.exe|dx11", &keys[2..], &[created; 4]);
        let owner = |id: &'static str| move |owner: &str| owner == id;
        let found = leftover_created(&dir, owner("d|Game.exe|dx11"));
        assert_eq!(found, vec![[1; 20], [4; 20], [2; 20]], "suspects, running and left items don't count");
        assert!(leftover_created(&dir, owner("new|Game.exe|dx11")).is_empty(), "another driver, exe or API");
        std::fs::write(dir.join("work").join(STATES_FILE), warm_states::header(4321, 5)).unwrap();
        assert_eq!(leftover_created(&dir, owner("d|Game.exe|dx11")), vec![[2; 20]], "states of another pack");
        clear_work(&dir);
        assert!(work_folders(&dir).all(|work| !work.exists()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_item_list_round_trips_and_anything_else_reads_as_nothing() {
        let keys: Vec<Key> = vec![[9; 20], [3; 20], [9; 20]];
        let bytes = encode_items("d|Game.exe|dx12", &keys);
        assert_eq!(decode_items(&bytes), Some(("d|Game.exe|dx12", keys.clone())), "order and repeats are kept");
        assert_eq!(decode_items(&bytes[..bytes.len() - 1]), None, "truncated");
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(decode_items(&longer), None);
        let mut newer = bytes.clone();
        newer[8] = 2;
        assert_eq!(decode_items(&newer), None, "another version");
        assert_eq!(decode_items(b"PEEBKEYS"), None);
        assert_eq!(decode_items(&encode_items("", &[])), Some(("", Vec::new())));
    }

    #[test]
    fn a_checkpoint_takes_only_the_items_created_so_far() {
        let keys: Vec<Key> = (1u8..=5).map(|b| [b; 20]).collect();
        let states = [State::Created, State::Running, State::Waiting, State::Left, State::Created].map(|s| s as u8);
        assert_eq!(created_keys(&states, &keys), vec![[1; 20], [5; 20]]);
        assert!(created_keys(&[], &keys).is_empty());
    }

    #[test]
    fn a_stuck_stop_is_closed_but_a_warm_saving_its_cache_is_left_alone() {
        let t0 = Instant::now();
        let at = |secs: f64| t0 + Duration::from_secs_f64(secs);
        let action = |stop, done, now| exit_action(stop, done, now, EXIT_LIMIT);
        assert_eq!(action(Some(t0), None, at(31.0)), Exit::Kill(STUCK), "progress lines don't keep it alive");
        assert_eq!(action(Some(t0), None, at(29.5)), Exit::Wait);
        assert_eq!(action(Some(t0), Some(at(5.0)), at(595.0)), Exit::Wait, "done, then 590s of silence");
        assert_eq!(action(None, Some(t0), at(590.0)), Exit::Wait, "a complete run saving its cache");
        assert_eq!(action(None, Some(t0), at(601.0)), Exit::Kill(UNSAVED));
        assert_eq!(action(Some(t0), Some(t0), at(601.0)), Exit::Kill(UNSAVED));
        assert_eq!(action(None, None, at(10_000.0)), Exit::Wait, "the helper's watchdog owns hangs");
    }

    #[test]
    fn a_warm_that_left_a_hung_worker_in_the_driver_gets_a_minute_to_exit() {
        let t0 = Instant::now();
        let at = |secs: f64| t0 + Duration::from_secs_f64(secs);
        assert_eq!((exit_limit(0), exit_limit(2)), (EXIT_LIMIT, HUNG_EXIT_LIMIT));
        assert_eq!(exit_action(None, Some(t0), at(59.0), exit_limit(1)), Exit::Wait);
        assert_eq!(exit_action(None, Some(t0), at(61.0), exit_limit(1)), Exit::Kill(UNSAVED));
        assert_eq!(exit_wait(None, Some(t0), at(20.0), exit_limit(1)), (Duration::from_secs(40), UNSAVED));
        assert_eq!(exit_wait(Some(t0), None, at(10.0), EXIT_LIMIT), (Duration::from_secs(20), STUCK));
        assert_eq!(exit_wait(None, None, t0, EXIT_LIMIT), (EXIT_LIMIT, OPEN_AFTER_OUTPUT), "output closed early");
        assert_eq!(exit_wait(None, Some(t0), at(700.0), EXIT_LIMIT).0, Duration::ZERO);
    }

    #[test]
    fn only_amd_direct3d_12_and_vulkan_runs_that_mark_count_just_what_was_confirmed_saved() {
        assert!(saves_behind(Vendor::Amd, "dx12"));
        assert!(!saves_behind(Vendor::Amd, "dx11") && !saves_behind(Vendor::Nvidia, "dx12"));
        assert!(!saves_behind(Vendor::Intel, "dx12"));
        assert!(saves_behind(Vendor::Nvidia, "vulkan"), "Unity's cache file is saved as the compile goes");
        assert_eq!(durable(false, 0), usize::MAX, "no marks at all counts as before");
        assert_eq!(durable(true, 0), 0, "a marking run that saw no confirmation counts nothing");
        assert_eq!(durable(true, 1500), 1500, "everything below the last confirmed mark");
        assert!(exit_fine(Some(0)) && exit_fine(Some(COMMIT_UNSEEN_EXIT)), "an unconfirmed commit isn't a failure");
        assert!(!exit_fine(Some(1)) && !exit_fine(None));
        let waits = Duration::from_millis(warm_states::COMMIT_WAIT_MS);
        assert!(waits < EXIT_LIMIT, "the compiler gives up before Peebify closes it");
    }

    #[test]
    fn a_line_of_output_that_isnt_utf8_still_reads() {
        assert_eq!(line_of(b"{\"event\":\"alive\"}\r\n"), r#"{"event":"alive"}"#);
        assert_eq!(line_of(b"bad \xff\xfe line\n"), "bad \u{fffd}\u{fffd} line");
        assert_eq!(line_of(b"last words"), "last words", "the end of output without a newline");
        assert_eq!(line_of(b"\n"), "");
    }

    #[test]
    fn done_lines_of_this_compiler_and_of_an_older_one_both_read() {
        let new = serde_json::json!({
            "event": "done", "done": 10, "total": 12, "created": 6, "refused": 2, "unbuilt": 1, "hung": 1,
            "seconds": 4.5, "ended": "stopped", "peakMb": 5_100, "budgetMb": 6_144, "workers": 3,
            "top": [{ "reason": "rootSignature", "hr": 2147942487u32, "count": 2 }, { "reason": "nope", "hr": 1, "count": 1 }],
            "first": [{ "item": 3, "hr": 2147942487u32 }, { "item": "x" }],
        });
        let done = parse_done(&new);
        let want = Counts { items: 10, created: 6, refused: 2, unbuilt: 1, crashed: 0, hung: 1 };
        assert_eq!((done.reported, done.ended, done.seconds), (want, Ended::Stopped, 4.5));
        assert_eq!(done.top, vec![Tally { reason: Reason::RootSignature, hr: 0x8007_0057, count: 2 }]);
        assert_eq!(done.first, vec![(3, 0x8007_0057)]);
        assert_eq!(done.memory, Memory { peak_mb: 5_100, budget_mb: 6_144, workers: 3 });
        assert!(done_note(&done, 12).ends_with("peaked at 5100 MB of a 6144 MB budget, with 3 workers at the end"));
        assert!(!done.noflush, "flushes as usual unless the compiler says it held them");
        let held = parse_done(&serde_json::json!({ "ended": "complete", "noflush": true }));
        assert!(held.noflush && done_note(&held, 0).ends_with("waited until every create was done"));
        let old = serde_json::json!({ "event": "done", "done": 10, "total": 10, "failed": 3, "seconds": 2.0, "stopped": false });
        let done = parse_done(&old);
        assert_eq!((done.reported.created, done.reported.refused, done.ended), (7, 3, Ended::Complete));
        let stopped = parse_done(&serde_json::json!({ "done": 1, "stopped": true }));
        assert_eq!(stopped.ended, Ended::Stopped);
        assert_eq!(parse_done(&serde_json::json!({ "ended": "removed" })).ended, Ended::Removed);
        assert_eq!(parse_done(&serde_json::json!({ "ended": "hang" })).ended, Ended::Hang);
        assert_eq!(parse_done(&serde_json::json!({ "ended": "odd" })).ended, Ended::Crashed, "anything else");
    }

    #[test]
    fn a_progress_line_carries_the_threads_the_memory_budget_lets_take_items() {
        let line = serde_json::json!({ "event": "progress", "done": 40, "total": 100, "workers": 4, "threads": 32, "rate": 12.5 });
        let progress = progress_of(&line, 900, 1_000);
        assert_eq!(
            (progress.phase, progress.done, progress.total, progress.rate),
            (Phase::Compiling, 940, 1_000, 12.5)
        );
        assert_eq!((progress.workers, progress.threads), (4, 32));
        let older = progress_of(&serde_json::json!({ "done": 1 }), 0, 9);
        assert_eq!((older.workers, older.threads), (0, 0));
    }

    #[test]
    fn a_run_ends_as_its_done_line_says_fails_on_an_error_line_and_crashed_otherwise() {
        let fault = Some(0xC000_0005);
        assert_eq!(classify(Some(Ended::Complete), None, false, fault), (Ended::Complete, None), "done wins");
        assert_eq!(classify(Some(Ended::Stopped), Some("late".into()), true, Some(1)), (Ended::Stopped, None));
        let panic = classify(None, Some("the shader compiler failed: boom".into()), false, Some(0xC000_0409));
        let failed = |code, detail: &str| Some(Failure::new(code, detail));
        assert_eq!(panic, (Ended::Failed, failed(Code::CompilerCrashed, "the shader compiler failed: boom")));
        assert_eq!(classify(None, None, true, Some(1)), (Ended::Killed, None), "closed for being stuck");
        let crashed = classify(None, None, false, fault);
        let closed = "the shader compiler closed partway (access violation)";
        assert_eq!(crashed, (Ended::Crashed, failed(Code::CompilerCrashed, closed)));
        assert_eq!(classify(None, None, false, None), (Ended::Crashed, failed(Code::CompilerCrashed, CLOSED)));
        assert_eq!(classify(None, None, false, Some(0)), (Ended::Crashed, failed(Code::CompilerCrashed, CLOSED)));
        let device = classify(None, Some("could not create a D3D12 device: 0x887a0004".into()), false, Some(1));
        assert_eq!(device.1.map(|f| f.code), Some(Code::Device));
        assert_eq!(
            classify(None, Some("states file busy".into()), false, Some(1)).1.map(|f| f.code),
            Some(Code::Other)
        );
        assert_eq!(exit_text(0xC000_0409), "0xc0000409 (fail-fast abort)");
        assert_eq!(exit_text(0xC000_001D), "0xc000001d (illegal instruction)");
        assert_eq!(exit_text(0xC000_0135), "0xc0000135");
        assert_eq!(exit_text(1), "1");
    }

    #[test]
    fn a_states_file_of_another_run_or_shape_is_not_read() {
        let dir = std::env::temp_dir().join(format!("peebify-warm-read-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("states.bin");
        let mut good = warm_states::header(40, 3).to_vec();
        good.extend([2, 3, 4]);
        std::fs::write(&path, &good).unwrap();
        assert_eq!(read_states(&path, Some(40), 3), Some(vec![2, 3, 4]));
        assert_eq!(read_states(&path, Some(41), 3), None, "another process");
        assert_eq!(read_states(&path, None, 3), None, "no process id");
        assert_eq!(read_states(&path, Some(40), 2), None, "another size");
        std::fs::write(&path, &good[..good.len() - 1]).unwrap();
        assert_eq!(read_states(&path, Some(40), 3), None, "truncated");
        let mut foreign = good.clone();
        foreign[0] = b'Z';
        std::fs::write(&path, &foreign).unwrap();
        assert_eq!(read_states(&path, Some(40), 3), None, "another magic");
        std::fs::write(&path, []).unwrap();
        assert_eq!(read_states(&path, Some(40), 0), None, "empty");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_compile_log_keeps_its_head_and_tail_says_what_it_left_out_and_masks_the_user_folder() {
        let home = std::env::var("USERPROFILE").unwrap();
        let mut log = WarmLog::default();
        log.push(&format!(r"first {}\AppData", home.trim_end_matches(['\\', '/'])));
        let line = "x".repeat(99);
        for _ in 0..4_000 {
            log.push(&line);
        }
        log.push("last");
        let text = log.text();
        let first = "first %USERPROFILE%\\AppData\n";
        assert!(text.starts_with(first), "{}", &text[..40]);
        assert!(text.ends_with(&format!("{line}\nlast\n")));
        assert!(text.len() <= LOG_CAP);
        assert!(log.head.len() <= LOG_CAP / 4 && log.head.len() > LOG_CAP / 4 - 100, "the first quarter");
        let gap = format!("[{} bytes left out]\n", log.left_out);
        assert!(text.contains(&gap));
        let written = first.len() + 4_000 * 100 + "last\n".len();
        assert_eq!(text.len() - gap.len() + log.left_out, written, "nothing is lost but what the gap line counts");
        let mut short = WarmLog::default();
        short.push("only");
        assert_eq!(short.text(), "only\n");
    }

    #[test]
    fn every_run_is_below_normal_and_background_runs_idle() {
        assert_eq!(priority(true, false), "below", "a run before a launch is never normal");
        assert_eq!(priority(true, true), "below", "nor idle while a launch waits on it");
        assert_eq!(priority(false, true), "idle");
        assert_eq!(priority(false, false), "below");
        assert_eq!(
            priority_class("below"),
            BELOW_NORMAL_PRIORITY_CLASS,
            "set at spawn so the driver's threads inherit it"
        );
        assert_eq!(priority_class("idle"), IDLE_PRIORITY_CLASS);
    }

    #[test]
    fn the_compiler_reruns_on_the_system_runtime_only_for_the_agility_exit_code() {
        assert!(
            agility_failed(616, true, Some(AGILITY_FAILED_EXIT)),
            "asked for the game's runtime and it couldn't start"
        );
        assert!(!agility_failed(0, true, Some(AGILITY_FAILED_EXIT)), "the system runtime never reports it");
        assert!(!agility_failed(616, false, Some(AGILITY_FAILED_EXIT)), "a done line means it did run");
        assert!(!agility_failed(616, true, Some(1)), "any other exit is an ordinary failure");
        assert!(!agility_failed(616, true, None));
    }

    #[test]
    fn a_compiler_that_found_no_graphics_card_it_was_given_is_told_apart_by_its_exit_code() {
        assert!(adapter_missing(true, Some(ADAPTER_MISSING_EXIT)));
        assert!(!adapter_missing(false, Some(ADAPTER_MISSING_EXIT)), "a done line means it did run");
        assert!(!adapter_missing(true, Some(AGILITY_FAILED_EXIT)));
        assert!(!adapter_missing(true, Some(1)));
        assert!(!adapter_missing(true, None));
    }

    // ------------ Shader Speed Tests ------------

    #[test]
    fn auto_gives_a_compile_a_memory_budget_by_the_pcs_ram_and_a_quarter_of_it_above_64_gb() {
        for (ram, gb) in [(15.8, 2), (23.9, 4), (31.7, 6), (47.65, 8), (63.6, 16), (128.0, 32), (188.0, 47)] {
            assert_eq!(auto_memory_gb(ram), gb, "{ram} GB of RAM");
        }
        assert_eq!((max_memory_gb(47.65), max_memory_gb(8.0)), (45, 16), "2 GB below the RAM, at least 16");
    }

    #[test]
    fn a_background_compile_always_uses_auto_and_a_foreground_one_the_setting_within_its_range() {
        assert_eq!(budget_gb(0, false, 31.7), 6);
        assert_eq!(budget_gb(12, false, 31.7), 12);
        assert_eq!(budget_gb(12, true, 31.7), 6, "background");
        assert_eq!(budget_gb(500, false, 31.7), 29, "never more than 2 GB below the RAM");
        assert_eq!(budget_gb(1, false, 31.7), MIN_COMPILE_MEMORY_GB);
    }

    fn leg(items: usize, created: usize) -> Counts {
        Counts { items, created, ..Counts::default() }
    }

    const DRIVER: &str = "10de:2b85:1431196e:0020000000100835";

    fn speed(rate: f64, workers: usize, api: &str, items: usize) -> Speed {
        Speed { rate, workers, api: api.into(), vendor: "nvidia".into(), items, driver: DRIVER.into(), noflush: false }
    }

    fn card(vendor: Vendor, driver: &str, version: &str) -> Gpu {
        Gpu {
            vendor,
            name: String::new(),
            luid: 1,
            ids: (0x10de, 0x2b85, 0x1431_196e),
            memory: 0,
            driver_id: driver.into(),
            driver_version: version.into(),
        }
    }

    fn nvidia() -> Gpu {
        card(Vendor::Nvidia, DRIVER, "581.57")
    }

    #[test]
    fn only_a_cold_run_with_a_thousand_pipelines_created_in_complete_or_stopped_legs_measures_a_speed() {
        let mut warm = None;
        add_leg(&mut warm, &leg(5_000, 5_000), 10.0, 30, true, false);
        assert_eq!(warm, None, "a compile that didn't start cold measures nothing");
        let mut cold = Some(ColdRun::default());
        add_leg(&mut cold, &leg(999, 999), 2.0, 30, true, false);
        assert_eq!(measured(cold, "dx12", &nvidia(), 8_000), None, "999 pipelines are too few");
        add_leg(&mut cold, &leg(4_000, 4_000), 8.0, 30, false, false);
        assert_eq!(measured(cold, "dx12", &nvidia(), 8_000), None, "a crashed leg adds nothing");
        add_leg(&mut cold, &leg(1_001, 1_001), 2.0, 30, true, false);
        let found = measured(cold, "dx12", &nvidia(), 8_000).unwrap();
        assert_eq!(found, speed(500.0, 30, "dx12", 8_000), "two stopped legs together");
        let mut one = Some(ColdRun::default());
        add_leg(&mut one, &leg(5_000, 5_000), 10.0, 8, true, false);
        assert_eq!(measured(one, "dx11", &nvidia(), 6_000).map(|s| (s.rate, s.workers)), Some((500.0, 8)));
        let mut quick = Some(ColdRun::default());
        add_leg(&mut quick, &leg(1_200, 1_200), 1.0, 8, true, false);
        assert_eq!(measured(quick, "dx12", &nvidia(), 1_200), None, "a second or less measures nothing");
    }

    #[test]
    fn legs_on_different_threads_measure_on_the_workers_they_averaged() {
        let mut cold = Some(ColdRun::default());
        add_leg(&mut cold, &leg(1_000, 1_000), 10.0, 8, true, false);
        add_leg(&mut cold, &leg(3_000, 3_000), 10.0, 30, true, false);
        assert_eq!(measured(cold, "dx12", &nvidia(), 4_000).map(|s| (s.rate, s.workers)), Some((200.0, 19)));
    }

    #[test]
    fn a_direct3d_12_speed_scales_with_its_workers_and_a_direct3d_11_one_along_the_device_curve() {
        let d3d12 = speed(450.0, 30, "dx12", 0);
        assert_eq!(scaled(&d3d12, 30), 450.0);
        assert_eq!(scaled(&d3d12, 8), 120.0, "a background compile on fewer threads");
        let d3d11 = speed(1_030.0, 4, "dx11", 0);
        assert_eq!(scaled(&d3d11, 30), 1_030.0, "never more than four devices");
        assert_eq!(scaled(&d3d11, 2), 714.0);
        assert_eq!(scaled(&d3d11, 1), 357.0);
        assert_eq!(scaled(&speed(714.0, 2, "dx11", 0), 4), 1_030.0, "not twice as fast on twice the devices");
        assert_eq!(devices_rate(3), 872.0);
        assert_eq!((devices_rate(8), devices_rate(16)), (1_130.0, 1_130.0));
        assert_eq!((workers("dx11", 32), workers("dx12", 32), workers("dx12", 0)), (4, 32, 1));
    }

    #[test]
    fn a_game_without_its_own_speed_takes_the_others_weighted_by_their_plans_then_the_vendors() {
        let none = GameState::default();
        let others = [speed(100.0, 30, "dx12", 1_000), speed(300.0, 30, "dx12", 3_000), speed(9.0, 4, "dx11", 50)];
        assert_eq!(rate_for(&none, "dx12", &nvidia(), &others, 30), Some(200.0), "4,000 items in 20 seconds");
        assert_eq!(rate_for(&none, "dx12", &nvidia(), &others, 15), Some(100.0));
        let amd = [Speed { vendor: "amd".into(), ..speed(999.0, 30, "dx12", 10) }];
        assert_eq!(rate_for(&none, "dx12", &nvidia(), &amd, 30), Some(450.0), "not another vendor's speed");
        assert_eq!(rate_for(&none, "dx12", &nvidia(), &[], 8), Some(120.0));
        assert_eq!(rate_for(&none, "dx12", &card(Vendor::Amd, DRIVER, "581.57"), &[], 8), Some(160.0));
        assert_eq!(rate_for(&none, "dx11", &nvidia(), &[], 16), Some(1_030.0));
        let (intel, other) = (card(Vendor::Intel, DRIVER, "581.57"), card(Vendor::Other, DRIVER, "581.57"));
        assert_eq!(rate_for(&none, "dx12", &intel, &[], 8), Some(96.0), "a first estimate until one is measured");
        assert_eq!(rate_for(&none, "dx12", &other, &[], 8), None, "no figure for a card Peebify doesn't know");
    }

    #[test]
    fn a_games_own_speed_comes_first_and_its_older_rate_counts_only_until_one_is_measured() {
        let own = GameState { speed: Some(speed(600.0, 30, "dx12", 9_000)), rate: Some(5.0), ..GameState::default() };
        let others = [speed(100.0, 30, "dx12", 1_000)];
        assert_eq!(rate_for(&own, "dx12", &nvidia(), &others, 15), Some(300.0));
        assert_eq!(rate_for(&own, "dx11", &nvidia(), &[], 4), Some(1_030.0), "measured on another API");
        let legacy = GameState { rate: Some(5.0), ..GameState::default() };
        assert_eq!(rate_for(&legacy, "dx12", &nvidia(), &others, 30), Some(5.0));
        assert_eq!(secs_for(1_000, Some(200.0)), Some(5.0));
        assert_eq!((secs_for(0, Some(200.0)), secs_for(10, None), secs_for(10, Some(0.0))), (None, None, None));
    }

    const DRIVER_621: &str = "10de:2b85:1431196e:0020000000102101";

    #[test]
    fn a_games_own_speed_counts_only_on_the_driver_it_was_measured_on() {
        let own = GameState { speed: Some(speed(600.0, 30, "dx12", 9_000)), ..GameState::default() };
        assert_eq!(rate_for(&own, "dx12", &nvidia(), &[], 30), Some(600.0));
        let updated = card(Vendor::Nvidia, "10de:2b85:1431196e:0020000000100900", "581.80");
        assert_eq!(rate_for(&own, "dx12", &updated, &[], 30), Some(450.0), "another driver takes the vendor's figure");
        let on_621 = card(Vendor::Nvidia, DRIVER_621, "621.01");
        assert_eq!(no_flush(&on_621, "dx12"), windows_keeps(), "only while Windows keeps D3DSCache");
        assert!(!no_flush(&on_621, "dx11") && !no_flush(&nvidia(), "dx12"));
        assert!(!no_flush(&on_621, "vulkan"), "Vulkan never goes through D3DSCache");
        assert_eq!(rate_for(&own, "dx12", &on_621, &[], 30), Some(450.0), "measured with flushes, run without");
        let at_621 = |noflush| Speed { noflush, driver: DRIVER_621.into(), ..speed(800.0, 30, "dx12", 9_000) };
        let held = GameState { speed: Some(at_621(true)), ..own.clone() };
        assert_eq!(rate_for(&held, "dx12", &on_621, &[], 30), Some(800.0));
        let hook_failed = GameState { speed: Some(at_621(false)), ..own.clone() };
        assert_eq!(rate_for(&hook_failed, "dx12", &on_621, &[], 30), Some(800.0), "flushes stayed on, as they will again");
    }

    #[test]
    fn a_speed_saved_before_drivers_were_kept_counts_only_while_flushes_stay_on() {
        let legacy = Speed { driver: String::new(), ..speed(600.0, 30, "dx12", 9_000) };
        let old = GameState { speed: Some(legacy.clone()), rate: Some(5.0), ..GameState::default() };
        let amd = GameState { speed: Some(Speed { vendor: "amd".into(), ..legacy }), ..GameState::default() };
        assert_eq!(rate_for(&amd, "dx12", &card(Vendor::Amd, DRIVER, "25.9.1"), &[], 30), Some(600.0), "other vendors");
        assert_eq!(rate_for(&old, "dx12", &nvidia(), &[], 30), Some(600.0), "before 621");
        let on_621 = card(Vendor::Nvidia, DRIVER_621, "621.01");
        assert_eq!(rate_with(&old, "dx12", &on_621, true, &[], 30), Some(450.0), "run without flushes");
        assert_eq!(rate_with(&old, "dx12", &on_621, false, &[], 30), Some(600.0), "a Windows without D3DSCache flushes");
        assert_eq!(rate_for(&old, "dx11", &on_621, &[], 30), Some(1_030.0), "measured on another API");
    }

    #[test]
    fn peers_on_the_same_driver_come_before_the_rest() {
        let none = GameState::default();
        let held = Speed { noflush: true, driver: DRIVER_621.into(), ..speed(900.0, 30, "dx12", 1_000) };
        let others = [speed(100.0, 30, "dx12", 1_000), held];
        let on_621 = card(Vendor::Nvidia, DRIVER_621, "621.01");
        assert_eq!(rate_for(&none, "dx12", &on_621, &others, 30), Some(900.0));
        assert_eq!(rate_for(&none, "dx12", &nvidia(), &others, 30), Some(100.0));
        let elsewhere = card(Vendor::Nvidia, "10de:2b85:1431196e:0020000000100900", "581.80");
        assert_eq!(rate_for(&none, "dx12", &elsewhere, &others, 30), Some(180.0), "all of them when none match");
    }

    #[test]
    fn a_cold_run_measures_one_flush_mode_and_keeps_its_driver() {
        let mut cold = Some(ColdRun::default());
        add_leg(&mut cold, &leg(2_000, 2_000), 2.0, 30, true, true);
        let found = measured(cold, "dx12", &nvidia(), 2_000).unwrap();
        assert_eq!((found.driver.as_str(), found.noflush, found.rate), (DRIVER, true, 1_000.0));
        add_leg(&mut cold, &leg(2_000, 2_000), 2.0, 30, true, false);
        assert_eq!(cold, None, "legs with and without flushes measure nothing together");
    }

    #[test]
    fn time_left_follows_the_whole_compiles_speed_once_it_has_run_a_while_and_leaves_out_pauses() {
        let start = Instant::now();
        let at = |secs: u64| start + std::time::Duration::from_secs(secs);
        let mut overall = Overall::default();
        assert_eq!(overall.note(200, 0.0, at(0)), 0.0, "the leg's start, nothing measured yet");
        assert_eq!(overall.note(700, 50.0, at(10)), 50.0, "early on, the recent speed");
        assert_eq!(overall.note(2_200, 1.0, at(40)), 50.0, "a slow stretch doesn't show days left");
        assert_eq!(overall.recent, Some(1.0), "the speed shown stays the recent one");
        overall.hold(true, at(40));
        overall.hold(true, at(500));
        overall.hold(false, at(1_000));
        assert_eq!(overall.note(2_700, 50.0, at(1_010)), 50.0, "paused time isn't counted");
        let mut fresh = Overall::default();
        fresh.hold(false, at(5));
        assert_eq!(fresh.note(0, 20.0, at(60)), 20.0, "a resume before any progress starts no clock");
        assert_eq!(fresh.note(1_000, 0.0, at(110)), 20.0);
    }
}

#[cfg(test)]
mod crashes_tests {
    use crate::backend::shaders::gpu;
    use crate::backend::shaders::status::{save_keys, Counts, CRASHED_FILE};

    use super::*;
    use super::Ended::{Crashed, Hang, Removed};

    // ------------ Shader Compile Crashes Tests ------------
    // Suspects blamed and run alone, giving up, running out of memory and starved pipelines, the order of a run started
    // again, and crashed.bin across driver updates.

    const CREATED: u8 = State::Created as u8;
    const REFUSED: u8 = State::Refused as u8;
    const RUNNING: u8 = State::Running as u8;
    const WAITING: u8 = State::Waiting as u8;
    const SUSPECT: u8 = State::Suspect as u8;
    const LEFT: u8 = State::Left as u8;
    const HUNG: u8 = State::Hung as u8;
    const UNBUILT: u8 = State::Unbuildable as u8;
    const STARVED: u8 = State::Starved as u8;

    fn relaunch(culprit: Option<Culprit>, order: &[usize], isolate: usize) -> Next {
        Next::Relaunch { culprit, order: order.to_vec(), isolate, stuck: Vec::new() }
    }

    fn set(keys: &[u8]) -> HashSet<Key> {
        keys.iter().map(|b| [*b; 20]).collect()
    }

    fn keys(from: u8, count: u8) -> Vec<Key> {
        (from..from + count).map(|b| [b; 20]).collect()
    }

    #[test]
    fn a_removed_device_with_one_suspect_blames_it_at_once() {
        let mut tries = Tries::default();
        let states = [CREATED, SUSPECT, LEFT, CREATED, LEFT];
        assert_eq!(next_run(&states, Removed, 0, &mut tries), relaunch(Some(Culprit::Crashes(1)), &[2, 4], 0));
        let isolated = [SUSPECT, CREATED, SUSPECT, LEFT];
        assert_eq!(
            next_run(&isolated, Removed, 1, &mut tries),
            relaunch(Some(Culprit::Crashes(0)), &[2, 3], 1),
            "the item compiled alone when the device went"
        );
        assert_eq!((tries.runs, tries.fruitless), (2, 0));
    }

    #[test]
    fn a_compiler_that_closed_on_an_item_compiled_alone_skips_it_for_this_compile_only() {
        let mut tries = Tries::default();
        let states = [RUNNING, WAITING, WAITING];
        assert_eq!(next_run(&states, Crashed, 1, &mut tries), relaunch(Some(Culprit::Skip(0)), &[1, 2], 0));
        assert_eq!(
            next_run(&[CREATED, RUNNING, WAITING], Crashed, 0, &mut tries),
            relaunch(None, &[1, 2], 1),
            "an item that wasn't alone is isolated before it is blamed"
        );
        assert_eq!(tries.fruitless, 1);
    }

    #[test]
    fn several_suspects_run_first_and_one_at_a_time_next() {
        let mut tries = Tries::default();
        let states = [CREATED, RUNNING, WAITING, RUNNING, REFUSED, RUNNING, WAITING];
        assert_eq!(next_run(&states, Crashed, 0, &mut tries), relaunch(None, &[1, 3, 5, 2, 6], 3));
        let removed = [SUSPECT, SUSPECT, LEFT];
        assert_eq!(next_run(&removed, Removed, 0, &mut tries), relaunch(None, &[0, 1, 2], 2));
        let hang = [CREATED, HUNG, LEFT, LEFT];
        assert_eq!(next_run(&hang, Hang, 0, &mut tries), relaunch(None, &[1, 2, 3], 1), "a hung item is tried alone");
        assert_eq!(tries.fruitless, 0, "a hang found something new");
        let alone = [HUNG, CREATED, LEFT];
        let stuck = Next::Relaunch { culprit: None, order: vec![2], isolate: 0, stuck: vec![0] };
        assert_eq!(next_run(&alone, Hang, 1, &mut tries), stuck, "one that hung alone is handed back");
    }

    #[test]
    fn a_job_gives_up_after_twenty_fruitless_runs_twice_its_items_or_a_crash_storm() {
        let mut tries = Tries::default();
        tries.for_total(1000);
        let nothing = [CREATED, RUNNING, RUNNING, WAITING];
        for _ in 0..MAX_FRUITLESS - 1 {
            assert!(matches!(next_run(&nothing, Crashed, 0, &mut tries), Next::Relaunch { culprit: None, .. }));
        }
        assert_eq!(next_run(&nothing, Crashed, 0, &mut tries), Next::GiveUp(GiveUp::Fruitless));

        let mut tries = Tries::default();
        tries.for_total(10);
        let blamed = [SUSPECT, CREATED, WAITING];
        for _ in 0..10 * 2 + RUN_SLACK {
            assert!(matches!(next_run(&blamed, Removed, 0, &mut tries), Next::Relaunch { culprit: Some(_), .. }));
        }
        assert_eq!(next_run(&blamed, Removed, 0, &mut tries), Next::GiveUp(GiveUp::Runs), "past twice its items + 20");

        let mut storm = Tries { total: 1_000_000, crashed: STORM_CRASHES - 1, passed: 3000, ..Tries::default() };
        assert_eq!(next_run(&[SUSPECT, WAITING], Removed, 0, &mut storm), Next::GiveUp(GiveUp::Storm));
        let mut calm = Tries { total: 1_000_000, crashed: STORM_CRASHES - 1, passed: 10_000, ..Tries::default() };
        assert!(matches!(next_run(&[SUSPECT, WAITING], Removed, 0, &mut calm), Next::Relaunch { .. }), "a small share");

        let hung = gave_up(Hang, 3, GiveUp::Fruitless);
        assert_eq!(hung.detail, format!("the graphics driver kept hanging, so the compile stopped; {AGAIN}"));
        assert_eq!(hung.code, Code::DriverHung);
        assert!(gave_up(Removed, 0, GiveUp::Runs).detail.ends_with("no single pipeline could be blamed"));
        assert!(gave_up(Crashed, 1, GiveUp::Runs).detail.starts_with("1 pipeline that crashes"));
        let four = gave_up(Removed, 4, GiveUp::Runs);
        assert!(four.detail.starts_with("4 pipelines that crash") && four.detail.ends_with(AGAIN));
        assert_eq!(four.code, Code::DriverCrashed);
        assert!(gave_up(Removed, 1200, GiveUp::Storm).detail.starts_with("the graphics driver crashed on 1200"));
    }

    fn run_of(parts: &[(u8, usize)]) -> Vec<u8> {
        parts.iter().flat_map(|(state, count)| std::iter::repeat_n(*state, *count)).collect()
    }

    #[test]
    fn a_compiler_that_outgrew_its_memory_goes_on_with_what_is_left_however_often_while_it_gets_further() {
        let mut tries = Tries::default();
        assert_eq!(tries.eased(16), 16);
        let states = [CREATED, RUNNING, REFUSED, WAITING, HUNG, LEFT];
        for _ in 0..MAX_FRESH_STARTS * 4 {
            assert_eq!(fresh_run(&states, 0, &mut tries), relaunch(None, &[1, 3, 5], 0), "nothing finished runs again");
        }
        assert_eq!((tries.runs, tries.stuck, tries.eased(16)), (0, 0, 16), "a fresh start is no try, nor slower");
        let lost = [CREATED, SUSPECT, WAITING];
        assert_eq!(fresh_run(&lost, 0, &mut tries), relaunch(None, &[1, 2], 0), "one in flight as the device went too");
        let big = run_of(&[(CREATED, FRESH_PROGRESS), (RUNNING, 2), (LEFT, 9_000)]);
        let Next::Relaunch { order, isolate, .. } = fresh_run(&big, 0, &mut tries) else {
            panic!("a run that finished 1,000 items goes on");
        };
        assert_eq!((order.len(), order[0], isolate), (9_002, FRESH_PROGRESS, 0), "in its order, nothing alone");
    }

    #[test]
    fn a_run_that_got_little_done_before_its_memory_ran_out_takes_the_items_in_flight_alone_and_halves_its_threads() {
        let mut tries = Tries::default();
        let slow = run_of(&[(CREATED, 3), (RUNNING, 2), (LEFT, 40)]);
        let first: Vec<usize> = (3..45).collect();
        for threads in [16, 8, 4, 2, 1, 1] {
            assert_eq!(tries.eased(16), threads);
            assert_eq!(fresh_run(&slow, 0, &mut tries), relaunch(None, &first, 2), "the two in flight go first, alone");
        }
        assert_eq!(tries.stuck, 0, "it finished something every time, so nothing counts toward giving up");
        assert_eq!(tries.eased(16), 1);
        assert_eq!(tries.eased(1), 1, "never more than the job was given");
        let through = run_of(&[(CREATED, 12), (RUNNING, 1), (LEFT, 30)]);
        assert_eq!(fresh_run(&through, 0, &mut tries), relaunch(None, &(12..43).collect::<Vec<_>>(), 0));
        assert_eq!((tries.eased(16), tries.fewer()), (16, 0), "past the heavy stretch it has all its threads again");
    }

    #[test]
    fn only_runs_that_finished_nothing_count_toward_giving_up_and_an_item_stuck_alone_is_skipped() {
        let mut tries = Tries::default();
        tries.eased(16);
        let crowd = [RUNNING, RUNNING, LEFT, LEFT];
        assert_eq!(fresh_run(&crowd, 0, &mut tries), relaunch(None, &[0, 1, 2, 3], 2), "nobody to blame beside others");
        assert_eq!((tries.stuck, tries.eased(16)), (1, 8));
        let alone = [RUNNING, LEFT, LEFT, LEFT];
        assert_eq!(fresh_run(&alone, 2, &mut tries), relaunch(Some(Culprit::Memory(0)), &[1, 2, 3], 0));
        assert_eq!(tries.stuck, 2);
        let some = [CREATED, RUNNING, LEFT, LEFT, LEFT, LEFT];
        assert_eq!(fresh_run(&some, 0, &mut tries), relaunch(None, &[1, 2, 3, 4, 5], 1));
        assert_eq!(tries.stuck, 0, "getting anywhere starts the count again");
        assert_eq!(tries.eased(16), 4);
        assert_eq!(tries.eased(1), 1);
        let one_thread = fresh_run(&[RUNNING, LEFT], 0, &mut tries);
        assert_eq!(one_thread, relaunch(Some(Culprit::Memory(0)), &[1], 0), "alone on the only thread");
        for _ in 1..MAX_FRESH_STARTS {
            assert!(matches!(fresh_run(&crowd, 0, &mut tries), Next::Relaunch { culprit: None, .. }));
        }
        assert_eq!(fresh_run(&crowd, 0, &mut tries), Next::GiveUp(GiveUp::Memory), "nine in a row got nowhere");
        let gone = gave_up(Ended::Memory, 0, GiveUp::Memory);
        assert_eq!(gone.code, Code::CompilerCrashed);
        assert!(gone.detail.starts_with("the compiler kept outgrowing") && gone.detail.ends_with(AGAIN));
        assert!(Culprit::Memory(0).note(&[7; 20]).ends_with("tried again next time"));
    }

    #[test]
    fn a_starved_pipeline_is_tried_again_alone_and_one_starved_alone_is_left_for_the_next_compile() {
        let mut tries = Tries::default();
        tries.eased(16);
        let states = [STARVED, CREATED, STARVED, RUNNING, WAITING, CREATED, CREATED];
        assert_eq!(fresh_run(&states, 1, &mut tries), relaunch(None, &[2, 3, 4], 1), "the one starved beside others");
        assert_eq!(tries.eased(16), 16, "a run that got through enough keeps its threads");
        assert_eq!(starved(&states, Ended::Memory, 1), 1, "the one that was alone is given up for this compile");
        assert_eq!(starved(&states, Ended::Complete, 0), 2, "a run that ended otherwise doesn't try them again");
        assert_eq!(starved(&states, Crashed, 0), 2);
        assert_eq!(starved(&states, Ended::Stopped, 0), 0, "a stopped compile counts nothing as skipped");
        let crashed = next_run(&states, Crashed, 0, &mut tries);
        assert_eq!(crashed, relaunch(None, &[3, 4], 1), "a run after a crash leaves them out");
    }

    #[test]
    fn a_run_started_again_names_the_first_packs_items_in_its_order_file_and_keeps_their_keys() {
        let (packed, written): Leg = ((0..5).collect(), keys(0, 5));
        let (second, second_keys) = reordered(&packed, &written, &[3, 1, 4]);
        assert_eq!((&second, &second_keys), (&vec![3, 1, 4], &vec![[3; 20], [1; 20], [4; 20]]));
        let (third, third_keys) = reordered(&second, &second_keys, &[2, 0, 9]);
        assert_eq!((&third, &third_keys), (&vec![4, 3], &vec![[4; 20], [3; 20]]), "its indices are the first pack's");
        assert_eq!(warm_states::order_of(&warm_states::encode_order(&third), 5), Some(third), "what the helper reads");
    }

    #[test]
    fn a_slow_pipeline_doubles_the_hang_limit_up_to_five_minutes_then_is_skipped() {
        let written = keys(0, 3);
        let mut slow = Slow::default();
        assert_eq!(slow.ms, HUNG_MS);
        assert_eq!(slow.settle(&written, &[HUNG, CREATED, CREATED], &[]), (vec![], vec![]), "hung beside others");
        assert_eq!(slow.ms, HUNG_MS, "the limit stays until it hangs or finishes alone");
        assert_eq!(slow.settle(&written, &[CREATED, CREATED, CREATED], &[]), (vec![], vec![]));
        assert_eq!(slow.ms, HUNG_MS * 2, "it finished alone, so the limit was too short");
        assert_eq!(slow.settle(&written, &[HUNG, LEFT, LEFT], &[0]), (vec![0], vec![]));
        assert_eq!(slow.ms, 240_000);
        assert_eq!(slow.settle(&written, &[HUNG, LEFT, LEFT], &[0]), (vec![0], vec![]));
        assert_eq!(slow.ms, MAX_HUNG_MS);
        assert_eq!(slow.settle(&written, &[HUNG, LEFT, LEFT], &[0]), (vec![], vec![[0; 20]]), "hung alone at 300s");
        assert_eq!(slow.ms, MAX_HUNG_MS);
    }

    fn ended(ended: Ended, states: &[u8]) -> WarmEnd {
        WarmEnd {
            reported: Counts::default(),
            seconds: 0.0,
            ended,
            error: None,
            flushing: false,
            noflush: false,
            states: Some(states.to_vec()),
            top: Vec::new(),
            first: Vec::new(),
            keys: BTreeSet::new(),
            durable: usize::MAX,
        }
    }

    #[test]
    fn a_stop_after_every_item_compiled_ends_complete_and_only_hung_items_left_make_it_stopped() {
        let after = |end: &mut WarmEnd, cancel: bool| {
            let (mut learned, mut tries, mut slow) = (BTreeSet::new(), Tries::default(), Slow::default());
            after_run(end, &AtomicBool::new(cancel), &mut learned, 0, &mut tries, &mut slow, &keys(0, 3))
        };
        let mut done = ended(Ended::Complete, &[CREATED, REFUSED, CREATED]);
        assert!(after(&mut done, true).next.is_none());
        assert_eq!(done.ended, Ended::Complete, "nothing was left to stop");
        let mut hung = ended(Ended::Complete, &[CREATED, HUNG, CREATED]);
        assert!(after(&mut hung, true).next.is_none());
        assert_eq!(hung.ended, Ended::Stopped, "the hung item isn't run again after a stop");
        let mut going = ended(Ended::Complete, &[CREATED, HUNG, CREATED]);
        assert!(matches!(after(&mut going, false).next, Some(Next::Relaunch { .. })), "tried alone without a stop");
        assert_eq!(going.ended, Ended::Complete);
    }

    #[test]
    fn three_device_losses_in_a_minute_hold_the_next_run() {
        assert_eq!(reset_pause(&[], 0), None);
        assert_eq!(reset_pause(&[1_000, 2_000], 3_000), None);
        assert_eq!(reset_pause(&[1_000, 2_000, 3_000], 3_000), Some(58_000));
        assert_eq!(reset_pause(&[0, 30_000, 50_000, 55_000], 60_000), Some(30_000), "the three most recent count");
        assert_eq!(reset_pause(&[1_000, 2_000, 3_000], 70_000), None, "older than a minute");
    }

    #[test]
    fn crashed_pipelines_belong_to_one_target_and_a_new_driver_probes_them() {
        let dir = std::env::temp_dir().join(format!("peebify-crashed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(CRASHED_FILE);
        let nvidia = gpu::caps(gpu::Vendor::Nvidia);
        save_keys(&path, "d|Game.exe|dx12", &set(&[4, 5])).unwrap();
        let same = Crashes { skip: set(&[4, 5]), probe: HashSet::new() };
        assert_eq!(crashed_for(&path, "d|Game.exe|dx12", nvidia), same);
        assert_eq!(crashed_for(&path, "d|game.exe|dx12", nvidia), same, "NVIDIA ignores the exe name's case");
        let probing = Crashes { skip: HashSet::new(), probe: set(&[4, 5]) };
        assert_eq!(crashed_for(&path, "new|Game.exe|dx12", nvidia), probing, "a new driver probes them");
        assert_eq!(crashed_for(&path, "new|Game.exe|dx12", nvidia), probing, "saved under the new driver");
        assert_eq!(crashed_for(&path, "d|Game.exe|dx11", nvidia), Crashes::default(), "another API starts afresh");
        assert!(!path.exists(), "and the old list is gone");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_driver_update_turns_both_lists_into_the_probe_and_anything_else_forgets_them() {
        let nvidia = gpu::caps(gpu::Vendor::Nvidia);
        let saved = |skip: &[u8], probe: &[u8]| {
            Some(("a|Game.exe|dx12".to_string(), Crashes { skip: set(skip), probe: set(probe) }))
        };
        let (kept, how) = carried(saved(&[1], &[2]), "a|Game.exe|dx12", nvidia);
        assert_eq!((kept, how), (Crashes { skip: set(&[1]), probe: set(&[2]) }, Kept::As));
        let (moved, how) = carried(saved(&[1], &[2]), "b|Game.exe|dx12", nvidia);
        assert_eq!((moved, how), (Crashes { skip: HashSet::new(), probe: set(&[1, 2]) }, Kept::Rewrite));
        assert_eq!(carried(saved(&[], &[]), "b|Game.exe|dx12", nvidia).1, Kept::Remove, "nothing to probe");
        assert_eq!(carried(saved(&[1], &[]), "a|Other.exe|dx12", nvidia), (Crashes::default(), Kept::Remove));
        let ags = carried(saved(&[1], &[]), "b|Game.exe|dx12|ags=App", nvidia);
        assert_eq!(ags, (Crashes::default(), Kept::Remove), "another AGS app is another target");
        assert_eq!(carried(None, "a|Game.exe|dx12", nvidia), (Crashes::default(), Kept::As));
    }

    #[test]
    fn probes_go_first_and_only_the_ones_written_at_the_front_are_isolated() {
        let all = keys(0, 5);
        assert_eq!(probe_order(&all, &set(&[3, 1])), vec![1, 3, 0, 2, 4]);
        assert_eq!(probe_order(&all, &HashSet::new()), vec![0, 1, 2, 3, 4]);
        let written = [[1; 20], [3; 20], [0; 20], [2; 20]];
        assert_eq!(leading(&written, &set(&[3, 1])), 2);
        assert_eq!(leading(&written, &set(&[3, 1, 9])), 2, "a probe the pack left out isn't waited for");
        assert_eq!(leading(&written, &HashSet::new()), 0);
    }

    #[test]
    fn a_probe_that_crashes_is_skipped_or_fails_alone_fails_them_all() {
        let (probe, written) = (set(&[0, 1]), keys(0, 4));
        let fine = [CREATED, CREATED, CREATED, WAITING];
        assert!(!probe_failed(&probe, &written, Some(&fine), None));
        assert!(probe_failed(&probe, &written, Some(&[CREATED, SUSPECT, LEFT, LEFT]), Some(Culprit::Crashes(1))));
        assert!(probe_failed(&probe, &written, Some(&[RUNNING, WAITING, WAITING, WAITING]), Some(Culprit::Skip(0))));
        assert!(probe_failed(&probe, &written, Some(&[REFUSED, CREATED, CREATED, CREATED]), None), "refused alone");
        assert!(probe_failed(&probe, &written, Some(&[CREATED, HUNG, CREATED, CREATED]), None), "hung alone");
        assert!(!probe_failed(&probe, &written, Some(&[UNBUILT, CREATED, CREATED, CREATED]), None), "not the driver");
        let others = [CREATED, CREATED, REFUSED, CREATED];
        assert!(!probe_failed(&probe, &written, Some(&others), Some(Culprit::Crashes(3))));
        assert!(!probe_failed(&HashSet::new(), &written, Some(&[SUSPECT]), Some(Culprit::Crashes(0))));
    }

    #[test]
    fn a_failed_probe_skips_every_probe_key_and_a_complete_compile_drops_the_rest() {
        let mut crashes = Crashes { skip: set(&[9]), probe: set(&[1, 2, 3]) };
        assert_eq!(crashes.settle_probe(false, false), Probed::Going, "a stopped or crashed compile probes again");
        assert_eq!(crashes.settle_probe(true, false), Probed::Failed(set(&[1, 2, 3])));
        assert_eq!(crashes, Crashes { skip: set(&[1, 2, 3, 9]), probe: HashSet::new() });
        assert_eq!(crashes.settle_probe(true, true), Probed::Going, "probing has stopped");
        let mut passed = Crashes { skip: HashSet::new(), probe: set(&[1, 2]) };
        assert_eq!(passed.settle_probe(false, true), Probed::Passed(2));
        assert_eq!(passed, Crashes::default());
        assert!(crashes.contains(&[1; 20]) && !passed.contains(&[1; 20]));
    }

    #[test]
    fn the_run_after_a_failed_probe_leaves_the_other_probes_out() {
        let written = keys(0, 6);
        let (order, suspects) = without_probed(vec![4, 1, 2, 5, 3], 2, &written, &set(&[1, 2]));
        assert_eq!((order, suspects), (vec![4, 5, 3], 1));
        assert_eq!(without_probed(vec![0, 9], 0, &written, &set(&[1])), (vec![0, 9], 0), "an index past the end stays");
    }

    #[test]
    fn crashed_bin_keeps_its_probe_in_a_second_section_only_while_there_is_one() {
        let dir = std::env::temp_dir().join(format!("peebify-probe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(CRASHED_FILE);
        let nvidia = gpu::caps(gpu::Vendor::Nvidia);
        let both = Crashes { skip: set(&[1]), probe: set(&[2]) };
        both.save(&path, "d|Game.exe|dx12").unwrap();
        assert_eq!(crashed_for(&path, "d|Game.exe|dx12", nvidia), both);
        let first = crate::backend::shaders::status::load_crashed(&path).unwrap();
        assert_eq!(first.keys, set(&[1]), "readers of the skip list see only the skip list");
        Crashes { skip: set(&[1]), probe: HashSet::new() }.save(&path, "d|Game.exe|dx12").unwrap();
        assert_eq!(crashed_for(&path, "d|Game.exe|dx12", nvidia).probe, HashSet::new());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
