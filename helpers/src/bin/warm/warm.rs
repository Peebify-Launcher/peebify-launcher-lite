// ------------ Shader Warm ------------
// The compiler both warm exes run, staged under the game's exe name, so the driver caches what it compiles for the
// game. It replays a shader pack's items, keeps their states in a states file and prints one JSON line per event.

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use peebify_helpers::common::{json_escape, wide};
use peebify_helpers::shaders;
use peebify_helpers::shaders::pack::{self, Key, Record};
use peebify_helpers::shaders::pe;
use peebify_helpers::shaders::warm_states::{self, Priority, Replay, StatesFile};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, ProcessPowerThrottling, SetPriorityClass, SetProcessInformation, BELOW_NORMAL_PRIORITY_CLASS,
    IDLE_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_STATE,
};
use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;
use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_READWRITE};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

use super::supervise::{self, Keeper, Run, Signal};
use super::{d3d11, d3d12, vulkan};

// ------------ Agility SDK Exports ------------
// The two data exports the system d3d12.dll reads to load a staged runtime from .\D3D12\: the version starts at 0 (the
// system runtime) and is set from --sdk-version before d3d12.dll is ever loaded.
#[used]
#[no_mangle]
pub static D3D12SDKVersion: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

#[repr(transparent)]
pub struct SdkPath(*const u8);

unsafe impl Sync for SdkPath {}

#[used]
#[no_mangle]
pub static D3D12SDKPath: SdkPath = SdkPath(b".\\D3D12\\\0".as_ptr());

// ------------ D3DSCache Flushes ------------
// On NVIDIA 621 and later d3dscache.dll flushes under its writer lock, which stalls every create.
// When asked, its FlushFileBuffers import skips flushes until every create is done, then flushes again.
const HEADERS_LEN: usize = 4096;
const SYSTEM_DIR_LEN: usize = 260;

static NO_FLUSH: AtomicBool = AtomicBool::new(false);
static FLUSH: AtomicUsize = AtomicUsize::new(0);

type FlushFileBuffers = unsafe extern "system" fn(HANDLE) -> BOOL;

// Skips the flush while flushes are held, otherwise calls the real FlushFileBuffers.
unsafe extern "system" fn flush_when_done(file: HANDLE) -> BOOL {
    if NO_FLUSH.load(Ordering::Acquire) {
        return 1;
    }
    let flush: FlushFileBuffers = core::mem::transmute(FLUSH.load(Ordering::Acquire));
    flush(file)
}

// Points d3dscache.dll's FlushFileBuffers import at the holding stub, saying why when it cannot.
fn hold_flushes() -> Result<(), &'static str> {
    let mut dir = [0u16; SYSTEM_DIR_LEN];
    let len = unsafe { GetSystemDirectoryW(dir.as_mut_ptr(), dir.len() as u32) } as usize;
    if len == 0 || len >= dir.len() {
        return Err("the System32 folder wasn't found");
    }
    let path = format!("{}\\d3dscache.dll", String::from_utf16_lossy(&dir[..len]));
    let base = unsafe { LoadLibraryW(wide(&path).as_ptr()) }.cast::<u8>();
    if base.is_null() {
        return Err("there is no d3dscache.dll");
    }
    let headers = unsafe { core::slice::from_raw_parts(base, HEADERS_LEN) };
    let image = pe::image_len(headers).map(|len| unsafe { core::slice::from_raw_parts(base, len) });
    let at = image.and_then(|image| pe::import_slot(image, "FlushFileBuffers"));
    let slot = at.ok_or("d3dscache.dll imports no FlushFileBuffers")?;
    unsafe {
        let entry = base.add(slot).cast::<usize>();
        let mut was = 0u32;
        if VirtualProtect(entry.cast(), core::mem::size_of::<usize>(), PAGE_READWRITE, &mut was) == 0 {
            return Err("its import table can't be written");
        }
        FLUSH.store(entry.read(), Ordering::Release);
        NO_FLUSH.store(true, Ordering::Release);
        entry.write(flush_when_done as *const () as usize);
        VirtualProtect(entry.cast(), core::mem::size_of::<usize>(), was, &mut was);
    }
    Ok(())
}

// Lets d3dscache.dll flush to disk again, and is safe to call more than once.
pub(crate) fn flush_again() {
    NO_FLUSH.store(false, Ordering::Release);
}

// ------------ Full Speed ------------
// Windows marks a low-priority process for efficiency and keeps it on the efficiency cores of a hybrid CPU, so the
// compiler opts out of that throttling; an older Windows 10 without the setting says so once.

// Opts the compiler out of Windows' efficiency throttling, noting when this Windows cannot.
fn full_speed() {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    let size = core::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32;
    let set = unsafe {
        SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, core::ptr::addr_of!(state).cast(), size)
    };
    if let Err(e) = set {
        note(&format!("Windows may keep this compile on the processor's efficiency cores ({e})"));
    }
}

// ------------ Running The Compiler ------------
// The JSON event lines on stdout (the first says its code runs), the adapter the run compiles on, the items an order
// file picks, and the run from its arguments to its exit code.

// Prints one event line to stdout and flushes it at once.
pub fn emit(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

// Prints a note event with the message for the launcher's log.
pub fn note(message: &str) {
    emit(&format!(r#"{{"event":"note","message":"{}"}}"#, json_escape(message)));
}

// Picks the graphics card to compile on, the one asked for or the best hardware one, with its name.
fn pick_adapter(luid: Option<u64>, ids: Option<(u32, u32, u32)>) -> Result<(IDXGIAdapter1, String), Fail> {
    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| Fail::Message(format!("DXGI is unavailable: {e}")))?;
    let mut adapters = Vec::new();
    let mut candidates = Vec::new();
    for index in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
            break;
        };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        let name = String::from_utf16_lossy(&desc.Description)
            .trim_end_matches('\0')
            .to_string();
        candidates.push(shaders::Candidate {
            luid: shaders::luid(desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart),
            ids: (desc.VendorId, desc.DeviceId, desc.SubSysId),
            memory: desc.DedicatedVideoMemory,
            software: desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0,
        });
        adapters.push((adapter, name));
    }
    let index = match luid {
        Some(luid) => shaders::wanted_adapter(&candidates, luid, ids)
            .ok_or_else(|| Fail::Adapter("the graphics card Peebify compiles for isn't there".to_string()))?,
        None => shaders::best_adapter(&candidates).ok_or_else(|| Fail::Message("no hardware GPU was found".into()))?,
    };
    Ok(adapters.swap_remove(index))
}

pub enum Backend {
    D11(d3d11::Replayer),
    D12(d3d12::Replayer),
    Vk(vulkan::Replayer),
}

impl Backend {
    // Creates the run's replayer: on its Vulkan device, or Direct3D 12's or 11's for the adapter.
    pub fn new(run: &Run) -> Result<Backend, String> {
        match (&run.vulkan, run.pipelines) {
            (Some(context), _) => Ok(Backend::Vk(vulkan::Replayer::new(Arc::clone(context), run.below_normal))),
            (None, true) => d3d12::Replayer::new(&run.adapter, run.below_normal, run.ags).map(Backend::D12),
            (None, false) => d3d11::Replayer::new(&run.adapter, run.below_normal).map(Backend::D11),
        }
    }

    // Replays one pack item on the run's replayer.
    pub fn replay(&mut self, item: &Record, blobs: &HashMap<Key, &[u8]>) -> Replay {
        match self {
            Backend::D11(r) => r.replay(item, blobs),
            Backend::D12(r) => r.replay(item, blobs),
            Backend::Vk(r) => r.replay(item, blobs),
        }
    }

    // Waits for Direct3D 11 to confirm its compiles, returning a failure code, with nothing for the others.
    pub fn confirm(&mut self, abandoned: &dyn Fn() -> bool) -> Option<u32> {
        match self {
            Backend::D11(r) => r.confirm(abandoned),
            Backend::D12(_) | Backend::Vk(_) => None,
        }
    }

    // Returns the device-removed reason when the replayer's device was lost, or nothing.
    pub fn lost(&self) -> Option<u32> {
        match self {
            Backend::D11(r) => r.lost(),
            Backend::D12(r) => r.lost(),
            Backend::Vk(r) => r.lost(),
        }
    }
}

enum Fail {
    Message(String),
    Agility(String),
    Adapter(String),
}

// Reorders the items as the order file lists them, failing when the file does not fit the pack.
fn ordered(items: Vec<Record<'static>>, order: &std::path::Path) -> Result<Vec<Record<'static>>, Fail> {
    let bytes =
        std::fs::read(order).map_err(|e| Fail::Message(format!("could not read {}: {e}", order.display())))?;
    let picked = warm_states::order_of(&bytes, items.len())
        .ok_or_else(|| Fail::Message(format!("{} doesn't fit the pack", order.display())))?;
    let mut slots: Vec<Option<Record<'static>>> = items.into_iter().map(Some).collect();
    Ok(picked.into_iter().filter_map(|at| slots[at].take()).collect())
}

// Runs the whole compile and maps how it ended to the exit code the launcher reads.
pub fn run() -> i32 {
    emit(r#"{"event":"alive"}"#);
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        flush_again();
        let message = format!("the shader compiler failed: {info}");
        emit(&format!(r#"{{"event":"error","message":"{}"}}"#, json_escape(&message)));
        default_hook(info);
    }));
    let result = warm();
    flush_again();
    match result {
        Ok(true) => 0,
        Ok(false) => warm_states::COMMIT_UNSEEN_EXIT as i32,
        Err(Fail::Message(message)) => {
            emit(&format!(r#"{{"event":"error","message":"{}"}}"#, json_escape(&message)));
            1
        }
        Err(Fail::Agility(message)) => {
            emit(&format!(r#"{{"event":"error","message":"{}"}}"#, json_escape(&message)));
            warm_states::AGILITY_FAILED_EXIT as i32
        }
        Err(Fail::Adapter(message)) => {
            emit(&format!(r#"{{"event":"error","message":"{}"}}"#, json_escape(&message)));
            warm_states::ADAPTER_MISSING_EXIT as i32
        }
    }
}

// ------------ Saving The Cache On AMD ------------
// An AMD Direct3D 12 run keeps a device of its own from before the first create to after the last commit.
// A driver that cannot commit leaves the run counting as before. The wait ends at once on a dead parent.
const COMMIT_STEP_MS: u32 = 100;

// Makes the AMD keeper device and checks its driver can commit, or nothing so the run counts as before.
fn keeper(adapter: &IDXGIAdapter1, ags: Option<&'static d3d12::Ags>) -> Option<d3d12::Replayer> {
    let keeper = d3d12::Replayer::new(adapter, false, ags)
        .inspect_err(|why| note(&format!("the compile can't keep a device of its own ({why}), so it counts as before")))
        .ok()?;
    match d3d12::Commit::start(keeper.device()) {
        Ok(_) => Some(keeper),
        Err(hr) => {
            note(&format!("the graphics driver can't commit its cache ({hr:#010x}), so the compile counts as before"));
            None
        }
    }
}

// Waits in short steps for the driver to save its cache, telling whether it did before a stop.
fn last_commit(keeper: &d3d12::Replayer, total: usize, stop: &[Signal], parent: &[Signal]) -> bool {
    let commit = match d3d12::Commit::start(keeper.device()) {
        Ok(commit) => commit,
        Err(hr) => {
            note(&format!("the graphics driver couldn't commit its cache at the end ({hr:#010x})"));
            return false;
        }
    };
    let (began, mut stopped) = (std::time::Instant::now(), None::<std::time::Instant>);
    loop {
        if commit.saved(COMMIT_STEP_MS) {
            emit(&format!(r#"{{"event":"written","at":{total}}}"#));
            return true;
        }
        if parent.iter().any(Signal::is_set) {
            return false;
        }
        if stop.iter().any(Signal::is_set) {
            let since = *stopped.get_or_insert_with(std::time::Instant::now);
            if since.elapsed().as_millis() as u64 > warm_states::STOP_GRACE_MS {
                return false;
            }
        }
        if began.elapsed().as_millis() as u64 > warm_states::COMMIT_WAIT_MS {
            note("the graphics driver didn't confirm it saved its cache within 8 minutes");
            return false;
        }
    }
}

// ------------ Saving Unity's Cache File ------------
// A Vulkan run saves its pipeline cache as Unity's own cache file while it compiles and once more at the end. A save
// that fails at the end leaves the run counting as before.

// Saves the pipeline cache once more at the end, telling whether it was written.
fn last_save(context: &vulkan::Context, path: &Path, total: usize) -> bool {
    match context.save(path) {
        Ok(()) => {
            emit(&format!(r#"{{"event":"written","at":{total}}}"#));
            true
        }
        Err(why) => {
            note(&format!("the pipeline cache couldn't be saved at the end: {why}"));
            false
        }
    }
}

// Makes the Vulkan device the run compiles on, on the graphics card the adapter is.
fn vulkan_context(
    adapter: &IDXGIAdapter1,
    items: &[Record],
    blobs: &HashMap<Key, &[u8]>,
    seeds: &[std::path::PathBuf],
) -> Result<vulkan::Context, Fail> {
    let desc = unsafe { adapter.GetDesc1() }.map_err(|e| Fail::Message(format!("DXGI can't describe the GPU: {e}")))?;
    let luid = shaders::luid(desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart);
    vulkan::Context::for_run(luid, items, blobs, seeds).map_err(Fail::Message)
}

// Reads the options and pack, compiles every item on the workers and tells whether the cache was saved.
fn warm() -> Result<bool, Fail> {
    let logical = std::thread::available_parallelism().map_or(2, |n| n.get());
    let options = warm_states::options(std::env::args().skip(1), logical).map_err(Fail::Message)?;
    D3D12SDKVersion.store(options.sdk_version, Ordering::Release);
    let class = match options.priority {
        Priority::Normal => None,
        Priority::BelowNormal => Some(BELOW_NORMAL_PRIORITY_CLASS),
        Priority::Idle => Some(IDLE_PRIORITY_CLASS),
    };
    if let Some(class) = class {
        unsafe {
            let _ = SetPriorityClass(GetCurrentProcess(), class);
        }
    }
    full_speed();
    let pack = pack::View::open(&options.pack)
        .map_err(|e| Fail::Message(format!("could not read {}: {e}", options.pack.display())))?;
    let bytes: &'static [u8] = Box::leak(Box::new(pack)).bytes();
    let mut blobs: HashMap<Key, &'static [u8]> = HashMap::new();
    let mut items = Vec::new();
    for record in pack::parse(bytes).map_err(Fail::Message)? {
        match record {
            Record::Blob { key, bytes } => {
                blobs.insert(key, bytes);
            }
            r if r.is_item() => items.push(r),
            _ => {}
        }
    }
    if let Some(order) = &options.order {
        items = ordered(items, order)?;
    }
    let total = items.len();
    let (adapter, adapter_name) = pick_adapter(options.adapter, options.adapter_ids)?;
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_default();
    let direct3d12 =
        items.iter().any(|i| matches!(i, Record::Graphics12(_) | Record::Compute12(_) | Record::State12(_)));
    let vulkan = items.iter().any(|i| matches!(i, Record::VkGraphics(_) | Record::VkCompute(_)));
    let context = match vulkan {
        true => Some(Arc::new(vulkan_context(&adapter, &items, &blobs, &options.pso_seeds)?)),
        false => None,
    };
    let no_flush = direct3d12
        && options.no_flush
        && hold_flushes()
            .inspect_err(|why| note(&format!("D3DSCache flushes stay on, so the compile runs at normal speed: {why}")))
            .is_ok();
    if direct3d12 && options.sdk_version > 0 {
        if let Err(reason) = d3d12::probe(&adapter) {
            return Err(Fail::Agility(format!(
                "the game's own Direct3D 12 runtime (SDK version {}) could not create a device ({reason}), so the \
                 system runtime will be used instead",
                options.sdk_version
            )));
        }
    }
    let amd = unsafe { adapter.GetDesc1() }.is_ok_and(|desc| desc.VendorId == warm_states::AMD_VENDOR_ID);
    let ags = options.ags.as_ref().filter(|_| direct3d12 && amd).and_then(|wanted| match d3d12::Ags::load(wanted) {
        Ok(ags) => Some(&*Box::leak(Box::new(ags))),
        Err(why) => {
            let app = &wanted.app;
            note(&format!("the AGS app {app} couldn't be registered ({why}), so the compile runs under the exe name"));
            None
        }
    });
    let workers = supervise::workers(direct3d12 || vulkan, options.threads, total);
    let states = StatesFile::create(&options.states, std::process::id(), total).map_err(Fail::Message)?;
    let keeper = (direct3d12 && amd && total > 0).then(|| keeper(&adapter, ags)).flatten();
    let saving = context.as_ref().filter(|context| context.saves() && total > 0).zip(options.pso_out.as_deref());
    let kept = match (&keeper, saving) {
        (Some(keeper), _) => Some(Keeper::Commit(keeper.device().clone())),
        (None, Some((context, path))) => Some(Keeper::Save(Arc::clone(context), path.to_path_buf())),
        (None, None) => None,
    };
    let marking = kept.is_some();
    let registered = ags.map(|ags| format!(r#","ags":"{}""#, json_escape(ags.app()))).unwrap_or_default();
    let runtime = match (vulkan, direct3d12) {
        (true, _) => "vulkan",
        (false, true) => "d3d12",
        (false, false) => "d3d11",
    };
    emit(&format!(
        concat!(
            r#"{{"event":"start","total":{},"adapter":"{}","exe":"{}","workers":{},"threads":{},"#,
            r#""runtime":"{}","sdkVersion":{},"marking":{}{}}}"#
        ),
        total,
        json_escape(&adapter_name),
        json_escape(&exe),
        workers,
        options.threads,
        runtime,
        options.sdk_version,
        marking,
        registered
    ));

    let stop_event = options.stop_event.as_deref().and_then(Signal::event);
    let events = usize::from(stop_event.is_some());
    let stop: Vec<Signal> = stop_event.into_iter().chain(options.parent.and_then(Signal::process)).collect();
    let run = Run {
        items,
        blobs,
        adapter,
        pipelines: direct3d12 || vulkan,
        vulkan: context.clone(),
        workers,
        eased: options.eased,
        memory_mb: options.memory_mb,
        below_normal: options.priority != Priority::Normal,
        isolate: options.isolate.min(total),
        states,
        ags,
        hung_ms: options.hung_ms,
    };
    let outcome = supervise::run(run, &stop, kept);
    flush_again();
    let finish = |keeper: Option<d3d12::Replayer>| {
        drop(keeper);
        if let Some(ags) = ags {
            ags.finish();
        }
    };

    let done = outcome.done.min(total);
    if outcome.fatal || (done == 0 && total > 0) {
        if let Some(e) = outcome.error {
            finish(keeper);
            return Err(Fail::Message(e));
        }
    }
    let top: Vec<String> = outcome
        .top
        .iter()
        .map(|((reason, hr), count)| format!(r#"{{"reason":"{}","hr":{hr},"count":{count}}}"#, reason.code()))
        .collect();
    let first: Vec<String> =
        outcome.first.iter().map(|(item, hr)| format!(r#"{{"item":{item},"hr":{hr}}}"#)).collect();
    emit(&format!(
        concat!(
            r#"{{"event":"done","done":{},"total":{},{},"seconds":{:.1},"#,
            r#""ended":"{}","peakMb":{},"budgetMb":{},"workers":{},"noflush":{},"writing":{},"#,
            r#""top":[{}],"first":[{}]}}"#
        ),
        done,
        total,
        outcome.counts,
        outcome.seconds,
        outcome.ended,
        outcome.peak_mb,
        outcome.budget_mb,
        outcome.allowed,
        no_flush,
        marking,
        top.join(","),
        first.join(",")
    ));
    let saved = match (&keeper, saving) {
        (Some(keeper), _) => last_commit(keeper, total, &stop[..events], &stop[events..]),
        (None, Some((context, path))) => last_save(context, path, total),
        (None, None) => true,
    };
    finish(keeper);
    Ok(saved)
}
