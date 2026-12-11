// ------------ GPU ------------
// The graphics card shader pre-compilation targets and what its vendor can do: the card followed through driver
// reloads, its driver and the label people know it by, and NVIDIA's driver settings.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use peebify_helpers::shaders;
use peebify_helpers::shaders::nvapi::{self, Limit};
use serde_json::Value;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
use windows::core::Interface;

use crate::backend::system::host::{self, App};
use crate::backend::system::process::{run_elevated_helper, HelperOutcome};
use crate::backend::{arg_str, err_response, ok_response};

const NVIDIA: u32 = 0x10de;
const AMD: u32 = 0x1002;
const INTEL: u32 = 0x8086;
const MICROSOFT: u32 = 0x1414;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
    Other,
}

impl Vendor {
    // Returns the vendor's lowercase name as the Shaders page and the logs use it.
    pub fn as_str(self) -> &'static str {
        match self {
            Vendor::Nvidia => "nvidia",
            Vendor::Amd => "amd",
            Vendor::Intel => "intel",
            Vendor::Other => "other",
        }
    }
}

// Names the vendor for a PCI vendor id, with Other for any vendor it does not know.
fn vendor_of(id: u32) -> Vendor {
    match id {
        NVIDIA => Vendor::Nvidia,
        AMD => Vendor::Amd,
        INTEL => Vendor::Intel,
        _ => Vendor::Other,
    }
}

// ------------ What Each Vendor Can Do ------------
// Vendor rules read these flags instead of naming a vendor. Only NVIDIA's figures are pinned by a test.
// A cap counts items of the game's own size once known, and a ray tracing state object as six items.
pub const STATE_OBJECT_ITEMS: usize = 6;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Caps {
    pub compile_files_dx11: bool,
    pub compile_recorded: bool,
    pub record: bool,
    pub auto_scan: bool,
    pub cache_limit_settable: bool,
    pub key_case_sensitive: bool,
    pub state_independent: bool,
    pub d3d11_per_shader: bool,
    pub cache_files_named: bool,
    pub reach_check: bool,
    pub cache_bytes_per_item: u64,
    pub d3d12_rate: (u32, usize),
    pub fixed_cap_bytes: Option<u64>,
    pub game_cap_bytes: Option<u64>,
    pub vs_needs_layouts: bool,
    pub careful_compile: bool,
    pub ags_app_key: bool,
    pub nt_heap: bool,
    pub keep_aside: bool,
    pub stencil_ref: bool,
    pub vulkan: bool,
}

impl Caps {
    // Returns how many cache items fit under the smallest of the given byte caps, or nothing without one.
    fn items_within(&self, caps: &[Option<u64>]) -> Option<usize> {
        let per_item = Some(self.cache_bytes_per_item).filter(|bytes| *bytes > 0)?;
        let cap = caps.iter().flatten().min()?;
        Some((cap / per_item) as usize)
    }

    // Returns how many pipelines a plan may hold under the fixed and per-game caps, or nothing when uncapped.
    pub fn plan_cap(&self) -> Option<usize> {
        self.items_within(&[self.fixed_cap_bytes, self.game_cap_bytes])
    }

    // Returns how many Direct3D 11 items a plan may hold under the per-game cap alone.
    pub fn d3d11_plan_cap(&self) -> Option<usize> {
        self.items_within(&[self.game_cap_bytes])
    }

    // Returns these caps with the game's own measured bytes per cache item.
    pub fn with_item_bytes(self, bytes: u64) -> Caps {
        Caps { cache_bytes_per_item: bytes, ..self }
    }
}

const AMD_CAP_BYTES: u64 = 16 << 30;
const INTEL_GAME_CAP_BYTES: u64 = 512 << 20;

const NO_CAPS: Caps = Caps {
    compile_files_dx11: false,
    compile_recorded: false,
    record: false,
    auto_scan: false,
    cache_limit_settable: false,
    key_case_sensitive: true,
    state_independent: false,
    d3d11_per_shader: false,
    cache_files_named: false,
    reach_check: false,
    cache_bytes_per_item: 0,
    d3d12_rate: (0, 0),
    fixed_cap_bytes: None,
    game_cap_bytes: None,
    vs_needs_layouts: false,
    careful_compile: false,
    ags_app_key: false,
    nt_heap: false,
    keep_aside: false,
    stencil_ref: true,
    vulkan: false,
};

// Returns what shader pre-compilation can do on a vendor's cards, and nothing at all for unknown vendors.
pub fn caps(vendor: Vendor) -> Caps {
    match vendor {
        Vendor::Nvidia => Caps {
            compile_files_dx11: true,
            compile_recorded: true,
            record: true,
            auto_scan: true,
            cache_limit_settable: true,
            key_case_sensitive: false,
            state_independent: true,
            d3d11_per_shader: true,
            cache_files_named: true,
            reach_check: true,
            cache_bytes_per_item: 24_576,
            d3d12_rate: (450, 30),
            fixed_cap_bytes: None,
            game_cap_bytes: None,
            vs_needs_layouts: false,
            careful_compile: false,
            ags_app_key: false,
            nt_heap: false,
            keep_aside: false,
            stencil_ref: false,
            vulkan: true,
        },
        Vendor::Amd => Caps {
            compile_files_dx11: true,
            compile_recorded: true,
            record: true,
            auto_scan: true,
            cache_files_named: true,
            cache_bytes_per_item: 28_672,
            d3d12_rate: (160, 8),
            fixed_cap_bytes: Some(AMD_CAP_BYTES),
            vs_needs_layouts: true,
            careful_compile: true,
            ags_app_key: true,
            nt_heap: true,
            keep_aside: true,
            ..NO_CAPS
        },
        Vendor::Intel => Caps {
            compile_files_dx11: true,
            compile_recorded: true,
            record: true,
            auto_scan: true,
            d3d11_per_shader: true,
            cache_files_named: true,
            cache_bytes_per_item: 28_672,
            d3d12_rate: (96, 8),
            game_cap_bytes: Some(INTEL_GAME_CAP_BYTES),
            ..NO_CAPS
        },
        Vendor::Other => NO_CAPS,
    }
}

// ------------ The Card And Its Driver ------------
// Every hardware adapter but Microsoft's basic display driver, with its PCI ids; the driver id is DXGI's driver version
// with those ids, and the label is NVIDIA's short version, AMD's Adrenalin release, or DXGI's version (Intel's own).
#[derive(Clone, Debug, PartialEq)]
pub struct Gpu {
    pub vendor: Vendor,
    pub name: String,
    pub luid: u64,
    pub ids: (u32, u32, u32),
    pub memory: usize,
    pub driver_id: String,
    pub driver_version: String,
}

impl Gpu {
    // Returns what shader pre-compilation can do on this card's vendor.
    pub fn caps(&self) -> Caps {
        caps(self.vendor)
    }

    // Returns this card's driver release number, such as 621, when it can be read.
    pub fn driver_major(&self) -> Option<u32> {
        driver_major(&self.driver_version)
    }
}

// Reads the NVIDIA release number from a short label or a four-part DXGI version, or gives nothing.
pub fn driver_major(version: &str) -> Option<u32> {
    let parts: Option<Vec<u32>> = version.split('.').map(|part| part.trim().parse().ok()).collect();
    match parts?.as_slice() {
        [major, _] => Some(*major),
        [_, _, minor, build] if *build < 10_000 => Some(((minor % 10) * 10_000 + build) / 100),
        _ => None,
    }
}

// Builds the id that changes with the card's PCI ids or driver, empty when the driver version is unknown.
fn driver_id(ids: (u32, u32, u32), umd: Option<i64>) -> String {
    umd.map(|umd| format!("{:04x}:{:04x}:{:08x}:{umd:016x}", ids.0, ids.1, ids.2)).unwrap_or_default()
}

// Formats DXGI's packed driver version as four dotted parts.
fn version_text(umd: i64) -> String {
    let v = umd as u64;
    format!("{}.{}.{}.{}", v >> 48, (v >> 32) & 0xffff, (v >> 16) & 0xffff, v & 0xffff)
}

// Turns a four-part driver version into the NVIDIA release people know, passing odd versions through.
fn nvidia_label(version: &str) -> String {
    let parts: Option<Vec<u32>> = version.split('.').map(|part| part.parse().ok()).collect();
    match parts.as_deref() {
        Some(&[_, _, minor, build]) if build < 10_000 => {
            let release = (minor % 10) * 10_000 + build;
            format!("{}.{:02}", release / 100, release % 100)
        }
        _ => version.to_string(),
    }
}

// Joins the Adrenalin release and the driver version, using whichever exists or else the fallback.
fn amd_label(radeon: Option<&str>, driver: Option<&str>, fallback: &str) -> String {
    match (radeon, driver) {
        (Some(radeon), Some(driver)) => format!("{radeon} ({driver})"),
        (Some(one), None) | (None, Some(one)) => one.to_string(),
        (None, None) => fallback.to_string(),
    }
}

// Reads the Adrenalin release and driver version from the registry, preferring the card's own key.
fn amd_versions(name: &str) -> (Option<String>, Option<String>) {
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ};
    let text = |key: &winreg::RegKey, value: &str| {
        key.get_value::<String, _>(value).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
    };
    let hklm = winreg::RegKey::predef(HKEY_LOCAL_MACHINE);
    let mut best: Option<(bool, Option<String>, Option<String>)> = None;
    for path in shaders::display_driver_keys(AMD) {
        let Ok(key) = hklm.open_subkey_with_flags(&path, KEY_READ) else {
            continue;
        };
        let named = text(&key, "DriverDesc").as_deref() == Some(name.trim());
        if best.as_ref().is_none_or(|(had, _, _)| named && !had) {
            best = Some((named, text(&key, "RadeonSoftwareVersion"), text(&key, "DriverVersion")));
        }
    }
    let (_, radeon, driver) = best.unwrap_or_default();
    let radeon = radeon.or_else(|| text(&hklm.open_subkey_with_flags(r"SOFTWARE\AMD\CN", KEY_READ).ok()?, "RadeonSoftwareVersion"));
    (radeon, driver)
}

// Returns the driver label people know for the card, in its vendor's own style.
fn driver_label(vendor: Vendor, name: &str, umd: i64) -> String {
    let text = version_text(umd);
    match vendor {
        Vendor::Nvidia => nvidia_label(&text),
        Vendor::Amd => {
            let (radeon, driver) = amd_versions(name);
            amd_label(radeon.as_deref(), driver.as_deref(), &text)
        }
        Vendor::Intel | Vendor::Other => text,
    }
}

// Lists every hardware graphics card, skipping software adapters and Microsoft's basic display driver.
fn adapters(factory: Option<&IDXGIFactory1>) -> Vec<Gpu> {
    let Some(factory) = factory else {
        return Vec::new();
    };
    let mut list = Vec::new();
    for index in 0.. {
        let Ok(adapter) = (unsafe { factory.EnumAdapters1(index) }) else {
            break;
        };
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || desc.VendorId == MICROSOFT {
            continue;
        }
        let umd = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }.ok();
        let vendor = vendor_of(desc.VendorId);
        let name = String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_string();
        let ids = (desc.VendorId, desc.DeviceId, desc.SubSysId);
        list.push(Gpu {
            vendor,
            luid: shaders::luid(desc.AdapterLuid.HighPart, desc.AdapterLuid.LowPart),
            ids,
            memory: desc.DedicatedVideoMemory,
            driver_id: driver_id(ids, umd),
            driver_version: umd.map(|umd| driver_label(vendor, &name, umd)).unwrap_or_default(),
            name,
        });
    }
    list
}

// ------------ Following The Card ------------
// The card with the most video memory is followed by LUID or PCI ids, and dropped at once for one with more.
// A missing card makes compiles wait, and is given up only after 15 minutes with another card there.
const SWITCH_AFTER: Duration = Duration::from_secs(15 * 60);
const GPU_FRESH: Duration = Duration::from_secs(60);
const GPU_RETRY: Duration = Duration::from_secs(5);
const GPU_RELIST: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Debug, PartialEq)]
enum Follow {
    Found(Gpu),
    Missing,
    Switch(Gpu),
}

// Turns the listed cards into the candidates the shared adapter pickers take.
fn candidates(list: &[Gpu]) -> Vec<shaders::Candidate> {
    list.iter().map(|g| shaders::Candidate { luid: g.luid, ids: g.ids, memory: g.memory, software: false }).collect()
}

// Returns the card with the most video memory, the first one of equals.
fn most_memory(list: &[Gpu]) -> Option<&Gpu> {
    shaders::best_adapter(&candidates(list)).map(|index| &list[index])
}

// Decides whether the followed card is still there, missing for now, or should give way to another.
fn follow(prev: Option<&Gpu>, list: &[Gpu], missing_since: Option<Instant>, now: Instant) -> Follow {
    let best = most_memory(list);
    let Some(prev) = prev else {
        return best.cloned().map_or(Follow::Missing, Follow::Switch);
    };
    let same = shaders::wanted_adapter(&candidates(list), prev.luid, Some(prev.ids)).map(|index| &list[index]);
    if let Some(same) = same {
        if let Some(bigger) = best.filter(|best| best.memory > same.memory) {
            return Follow::Switch(bigger.clone());
        }
        let mut found = same.clone();
        if found.driver_id.is_empty() {
            found.driver_id.clone_from(&prev.driver_id);
            found.driver_version.clone_from(&prev.driver_version);
        }
        return Follow::Found(found);
    }
    let gone_long = missing_since.is_some_and(|since| now.saturating_duration_since(since) >= SWITCH_AFTER);
    match best {
        Some(other) if gone_long => Follow::Switch(other.clone()),
        _ => Follow::Missing,
    }
}

#[derive(Default)]
pub struct Follower {
    gpu: Option<Gpu>,
    checked: Option<Instant>,
    missing_since: Option<Instant>,
    factory: Option<IDXGIFactory1>,
    listed: Option<Instant>,
}

impl Follower {
    // Tells whether the card list can be trusted without listing again, with no change reported this hour.
    fn unchanged(&self, now: Instant) -> bool {
        self.gpu.is_some()
            && self.missing_since.is_none()
            && self.listed.is_some_and(|at| now.saturating_duration_since(at) < GPU_RELIST)
            && self.factory.as_ref().is_some_and(|factory| unsafe { factory.IsCurrent() }.as_bool())
    }

    // Returns the card to compile for, listing the cards again only when stale or asked, and logs any change.
    pub fn get(&mut self, fresh: bool) -> Option<Gpu> {
        let now = Instant::now();
        let wait = if self.gpu.is_some() { GPU_FRESH } else { GPU_RETRY };
        if !fresh && self.checked.is_some_and(|at| now.saturating_duration_since(at) < wait) {
            return self.gpu.clone();
        }
        self.checked = Some(now);
        if !fresh && self.unchanged(now) {
            return self.gpu.clone();
        }
        self.factory = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }.ok();
        self.listed = Some(now);
        match follow(self.gpu.as_ref(), &adapters(self.factory.as_ref()), self.missing_since, now) {
            Follow::Found(gpu) => {
                if let Some(prev) = &self.gpu {
                    if self.missing_since.is_some() {
                        log::info!("shaders: {} is back, so compiles go on", gpu.name);
                    } else if prev.luid != gpu.luid {
                        log::info!("shaders: the graphics driver reloaded {}", gpu.name);
                    }
                }
                self.missing_since = None;
                self.gpu = Some(gpu);
            }
            Follow::Missing => {
                if let Some(prev) = self.gpu.as_ref().filter(|_| self.missing_since.is_none()) {
                    log::warn!("shaders: {} isn't there right now (its driver may be installing), so compiles wait for it", prev.name);
                    self.missing_since = Some(now);
                }
            }
            Follow::Switch(gpu) => {
                match &self.gpu {
                    Some(prev) if self.missing_since.is_some() => log::warn!(
                        "shaders: the graphics card Peebify compiled for is gone ({}), it now compiles for {}",
                        prev.name,
                        gpu.name
                    ),
                    Some(prev) => {
                        log::info!("shaders: {} has more video memory than {}, so it now compiles for it", gpu.name, prev.name)
                    }
                    None if gpu.driver_version.is_empty() => {
                        log::info!("shaders: the graphics card is {} (its driver version can't be read)", gpu.name)
                    }
                    None => log::info!("shaders: the graphics card is {} (driver {})", gpu.name, gpu.driver_version),
                }
                self.missing_since = None;
                self.gpu = Some(gpu);
            }
        }
        self.gpu.clone()
    }

    // Tells whether the followed card is gone right now, so compiles wait.
    pub fn missing(&self) -> bool {
        self.missing_since.is_some()
    }
}

// ------------ Reading NVIDIA's Settings ------------
// The cache limit, read again at most every five minutes.
static LIMIT: Mutex<Option<(Instant, Option<Limit>)>> = Mutex::new(None);
const SETTING_FRESH: Duration = Duration::from_secs(300);

// Returns the saved value when read in the last five minutes, else reads and saves it again.
fn cached<T: Copy>(slot: &Mutex<Option<(Instant, T)>>, read: impl FnOnce() -> T) -> T {
    if let Some((at, value)) = *slot.lock().unwrap_or_else(|p| p.into_inner()) {
        if at.elapsed() < SETTING_FRESH {
            return value;
        }
    }
    let value = read();
    *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some((Instant::now(), value));
    value
}

// Returns NVIDIA's shader cache limit, asking the driver again at most every five minutes.
pub fn cache_limit() -> Option<Limit> {
    cached(&LIMIT, || nvapi::read_cache_limit().ok())
}

// Drops the saved cache limit so the next read asks the driver again.
pub fn forget_cache_limit() {
    *LIMIT.lock().unwrap_or_else(|p| p.into_inner()) = None;
}

// ------------ Changing NVIDIA's Settings ------------
// The elevated helper's gpu job changes the cache limit and Windows' disk cleanup as administrator, leaving a result.
pub(in crate::backend) const GPU_TOOL: &str = peebify_helpers::common::ELEVATED_EXE;
const TOOL_WAIT: Duration = Duration::from_secs(60);
const DECLINED: u32 = 1223;
const CACHE_ADMIN: &str = "Changing the cache size needs administrator rights.";
const CLEANUP_ADMIN: &str = "Changing Windows' disk cleanup needs administrator rights.";

// Turns a cache limit request into the GPU tool's argument, refusing sizes outside 1 to 65,536 GB.
fn cache_limit_argument(mode: Option<&str>, gigabytes: Option<f64>) -> Result<String, &'static str> {
    match mode {
        Some("default") => Ok("default".to_string()),
        Some("unlimited") => Ok("unlimited".to_string()),
        Some("off") => Ok("off".to_string()),
        Some("size") => gigabytes
            .filter(|gb| (1.0..=65_536.0).contains(gb))
            .map(|gb| ((gb * 1024.0).round() as u64).to_string())
            .ok_or("Pick a cache size between 1 and 65,536 GB."),
        _ => Err("Unknown cache limit"),
    }
}

// Reads the GPU tool's one-line result into whether it worked and its message.
fn tool_result(text: &str) -> Option<(bool, String)> {
    let line: Value = serde_json::from_str(text.trim()).ok()?;
    let ok = line.get("ok")?.as_bool()?;
    let message = line.get("message").and_then(Value::as_str).unwrap_or_default().trim().to_string();
    Some((ok, message))
}

// Turns the tool's result line, or else its exit code, into success or a message the person can read.
fn tool_outcome(outcome: Result<HelperOutcome, u32>, result: Option<&str>, needs_admin: &str) -> Result<(), String> {
    match result.and_then(tool_result) {
        Some((true, _)) => return Ok(()),
        Some((false, message)) if !message.is_empty() => return Err(message),
        _ => {}
    }
    match outcome {
        Ok(HelperOutcome::Exited(0)) => Ok(()),
        Ok(HelperOutcome::Exited(2)) => Err("The GPU tool didn't understand the request.".to_string()),
        Ok(HelperOutcome::Exited(3)) => Err(needs_admin.to_string()),
        Ok(HelperOutcome::Exited(code)) => Err(format!("The GPU tool failed (exit code {code}).")),
        Ok(HelperOutcome::TimedOut) => Err("The GPU tool is still running. Check again in a minute.".to_string()),
        Ok(HelperOutcome::Refused(message)) => Err(message),
        Err(DECLINED) => Err("You declined the Windows prompt.".to_string()),
        Err(code) => Err(format!(
            "Windows could not start the GPU tool: {}",
            std::io::Error::from_raw_os_error(code as i32)
        )),
    }
}

// Returns a fresh temp file path for the GPU tool to write its result to.
fn result_path() -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!("peebify-gpu-tool-{}-{stamp}.json", std::process::id()))
}

// Runs the GPU tool as administrator, waiting up to a minute, and returns what it reported.
fn run_tool(helper: &std::path::Path, mut arguments: Vec<String>, needs_admin: &str) -> Result<(), String> {
    let dir = helper.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    let result = result_path();
    arguments.insert(0, peebify_helpers::common::MODE_GPU.to_string());
    arguments.extend(["--result".to_string(), result.to_string_lossy().into_owned()]);
    let outcome = run_elevated_helper(helper, &arguments, &dir, TOOL_WAIT);
    let text = std::fs::read_to_string(&result).ok();
    let _ = std::fs::remove_file(&result);
    tool_outcome(outcome, text.as_deref(), needs_admin)
}

// Returns the GPU tool's path, or an error response when this install lacks it.
fn gpu_tool() -> Result<PathBuf, Value> {
    crate::backend::system::fs_util::resource(GPU_TOOL)
        .ok_or_else(|| err_response("The GPU tool is missing from this install."))
}

// Sets NVIDIA's shader cache limit through the GPU tool and answers with success or the reason it failed.
pub async fn set_cache_limit(_app: &App, args: &[Value]) -> Result<Value, String> {
    let value = match cache_limit_argument(arg_str(args, 0), args.get(1).and_then(Value::as_f64)) {
        Ok(value) => value,
        Err(message) => return Ok(err_response(message)),
    };
    let helper = match gpu_tool() {
        Ok(helper) => helper,
        Err(missing) => return Ok(missing),
    };
    let requested = value.clone();
    let ran = host::spawn_blocking(move || {
        run_tool(&helper, vec!["--cache-limit".to_string(), value], CACHE_ADMIN)
    })
    .await
    .map_err(|e| e.to_string())?;
    forget_cache_limit();
    match ran {
        Ok(()) => {
            log::info!("shaders: the GPU tool set the NVIDIA cache limit to {requested}");
            Ok(ok_response())
        }
        Err(message) => {
            log::warn!("shaders: the NVIDIA cache limit was not set to {requested}: {message}");
            Ok(err_response(message))
        }
    }
}

// Keeps compiled shaders from Windows' disk cleanup, or allows it again, through the GPU tool.
pub async fn set_cleanup(_app: &App, args: &[Value]) -> Result<Value, String> {
    let Some(keep) = args.first().and_then(Value::as_bool) else {
        return Ok(err_response("Say whether to keep compiled shaders from Windows' disk cleanup"));
    };
    let helper = match gpu_tool() {
        Ok(helper) => helper,
        Err(missing) => return Ok(missing),
    };
    let value = if keep { "keep" } else { "allow" };
    let ran = host::spawn_blocking(move || {
        run_tool(&helper, vec!["--d3dscache-cleanup".to_string(), value.to_string()], CLEANUP_ADMIN)
    })
    .await
    .map_err(|e| e.to_string())?;
    match ran {
        Ok(()) => {
            match keep {
                true => log::info!("shaders: Windows' automatic disk cleanup no longer clears compiled shaders"),
                false => log::info!("shaders: Windows' automatic disk cleanup may clear compiled shaders again"),
            }
            Ok(ok_response())
        }
        Err(message) => {
            log::warn!("shaders: Windows' disk cleanup setting was not changed: {message}");
            Ok(err_response(message))
        }
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ GPU Tests ------------

    fn card(luid: u64, device: u32, memory: usize, driver: &str) -> Gpu {
        Gpu {
            vendor: Vendor::Nvidia,
            name: format!("card {device:x}"),
            luid,
            ids: (NVIDIA, device, 0x1431_196e),
            memory,
            driver_id: driver.into(),
            driver_version: if driver.is_empty() { String::new() } else { "617.42".into() },
        }
    }

    #[test]
    fn driver_versions_read_as_four_parts() {
        let umd = (32i64 << 48) | (0 << 32) | (16 << 16) | 1742;
        assert_eq!(version_text(umd), "32.0.16.1742");
    }

    #[test]
    fn a_driver_version_that_cant_be_read_leaves_the_driver_id_unknown() {
        let umd = (32i64 << 48) | (16 << 16) | 1742;
        assert_eq!(driver_id((NVIDIA, 0x2b85, 0x1431_196e), Some(umd)), "10de:2b85:1431196e:00200000001006ce");
        assert_eq!(driver_id((NVIDIA, 0x2b85, 0x1431_196e), None), "", "never a made-up 0.0.0.0");
    }

    #[test]
    fn nvidias_driver_label_is_the_release_people_know_and_an_odd_version_passes_through() {
        assert_eq!(nvidia_label("32.0.16.1714"), "617.14");
        assert_eq!(nvidia_label("32.0.15.6094"), "560.94");
        assert_eq!(nvidia_label("32.0.15.0694"), "506.94");
        assert_eq!(nvidia_label("1.2.3"), "1.2.3");
        assert_eq!(nvidia_label("beta"), "beta");
        assert_eq!(nvidia_label("32.0.16.12345"), "32.0.16.12345");
    }

    #[test]
    fn the_driver_major_version_reads_from_nvidias_label_or_dxgis_version() {
        assert_eq!(driver_major("621.01"), Some(621));
        assert_eq!(driver_major("32.0.16.2101"), Some(621));
        assert_eq!(driver_major("32.0.15.6094"), Some(560));
        assert_eq!(driver_major("25.9.1"), None);
        assert_eq!(driver_major("beta"), None);
        assert_eq!(card(1, 0x2b85, 0, "d").driver_major(), Some(617));
    }

    #[test]
    fn amds_driver_label_is_its_release_with_the_driver_version_or_what_there_is() {
        assert_eq!(amd_label(Some("25.9.1"), Some("32.0.21030.2001"), "x"), "25.9.1 (32.0.21030.2001)");
        assert_eq!(amd_label(Some("25.9.1"), None, "x"), "25.9.1");
        assert_eq!(amd_label(None, Some("32.0.21030.2001"), "x"), "32.0.21030.2001");
        assert_eq!(amd_label(None, None, "32.0.21030.2001"), "32.0.21030.2001");
    }

    #[test]
    fn pci_vendor_ids_name_the_vendor() {
        assert_eq!(vendor_of(0x10de), Vendor::Nvidia);
        assert_eq!(vendor_of(0x1002), Vendor::Amd);
        assert_eq!(vendor_of(0x8086), Vendor::Intel);
        assert_eq!(vendor_of(0x5143), Vendor::Other);
        assert_eq!(Vendor::Intel.as_str(), "intel");
    }

    #[test]
    fn nvidias_capabilities_are_pinned_and_other_cards_compile_nothing() {
        let nvidia = caps(Vendor::Nvidia);
        assert!(nvidia.compile_files_dx11);
        assert!(nvidia.compile_recorded);
        assert!(nvidia.record);
        assert!(nvidia.auto_scan);
        assert!(nvidia.cache_limit_settable);
        assert!(!nvidia.key_case_sensitive, "NVIDIA's cache key ignores the exe name's case");
        assert!(nvidia.state_independent, "NVIDIA caches each stage apart from fixed-function state");
        assert!(nvidia.cache_files_named && nvidia.reach_check);
        assert_eq!(nvidia.cache_bytes_per_item, 24 * 1024);
        assert_eq!(nvidia.d3d12_rate, (450, 30), "450 pipelines a second on 30 threads");
        assert_eq!(nvidia.fixed_cap_bytes, None, "NVIDIA's cache size is a setting");
        assert_eq!(nvidia.game_cap_bytes, None);
        assert_eq!(caps(Vendor::Other), NO_CAPS);
        assert!(NO_CAPS.key_case_sensitive);
        assert!(!(NO_CAPS.compile_files_dx11 || NO_CAPS.compile_recorded || NO_CAPS.record || NO_CAPS.auto_scan));
        assert!(!NO_CAPS.cache_limit_settable);
        assert!(!(NO_CAPS.state_independent || NO_CAPS.cache_files_named || NO_CAPS.reach_check));
    }

    #[test]
    fn amd_compiles_files_and_recordings_records_with_its_layouts_and_keeps_a_fixed_16_gib_cache() {
        let amd = caps(Vendor::Amd);
        assert!(amd.compile_files_dx11 && amd.compile_recorded && amd.auto_scan);
        assert!(amd.record && amd.vs_needs_layouts, "the recorder runs and saves the game's input layouts too");
        assert!(!amd.cache_limit_settable);
        assert!(amd.key_case_sensitive, "AMD's cache key tells the exe name's case apart");
        assert!(!amd.state_independent && !amd.reach_check);
        assert!(amd.cache_files_named, "its .parc files start with the app key");
        assert_eq!(amd.cache_bytes_per_item, 28 * 1024);
        assert_eq!(amd.d3d12_rate, (160, 8));
        assert_eq!(amd.fixed_cap_bytes, Some(17_179_869_184));
    }

    #[test]
    fn only_amd_leaves_out_vertex_shaders_without_their_layouts_caps_its_plans_and_compiles_carefully() {
        let amd = caps(Vendor::Amd);
        assert!(amd.vs_needs_layouts && amd.careful_compile);
        assert_eq!(amd.plan_cap(), Some(599_186), "16 GiB of 28 KiB pipelines");
        assert_eq!(amd.with_item_bytes(46_700).plan_cap(), Some(367_877), "fewer of a game's larger pipelines fit");
        assert_eq!(STATE_OBJECT_ITEMS as u64 * amd.cache_bytes_per_item, 172_032, "a state object's 168 KiB");
        let nvidia = caps(Vendor::Nvidia);
        assert!(!nvidia.vs_needs_layouts && !nvidia.careful_compile);
        assert_eq!(nvidia.plan_cap(), None, "NVIDIA plans keep every pipeline");
        assert_eq!(nvidia.with_item_bytes(46_700).plan_cap(), None, "whatever its pipelines weigh");
        assert!(!NO_CAPS.vs_needs_layouts && !NO_CAPS.careful_compile && NO_CAPS.plan_cap().is_none());
        assert_eq!(Caps { cache_bytes_per_item: 0, ..amd }.plan_cap(), None, "no item size, no cap");
    }

    #[test]
    fn only_amd_registers_through_ags_compiles_on_the_nt_heap_and_keeps_its_files_aside() {
        let amd = caps(Vendor::Amd);
        assert!(amd.ags_app_key && amd.nt_heap && amd.keep_aside);
        let nvidia = caps(Vendor::Nvidia);
        assert!(!nvidia.ags_app_key, "an NVIDIA compile never loads AGS");
        assert!(!nvidia.nt_heap, "NVIDIA's compiler threads queue on the NT heap's lock");
        assert!(!nvidia.keep_aside);
        assert!(!(NO_CAPS.ags_app_key || NO_CAPS.nt_heap || NO_CAPS.keep_aside));
    }

    #[test]
    fn intel_compiles_files_and_recordings_and_records_with_a_512_mib_cache_per_game() {
        let intel = caps(Vendor::Intel);
        assert!(intel.compile_files_dx11 && intel.compile_recorded && intel.auto_scan);
        assert!(intel.record && !intel.vs_needs_layouts, "every Direct3D 11 stage is warmed, as on NVIDIA");
        assert!(intel.key_case_sensitive, "case unmeasured: compiles run under the name the game was launched as");
        assert!(!intel.state_independent, "per stage, but state changes recompile: pipelines are replayed whole");
        assert!(intel.cache_files_named && !intel.reach_check, "its files are learned from what a compile holds open");
        assert_eq!(intel.cache_bytes_per_item, 28 * 1024);
        assert_eq!(intel.d3d12_rate, (96, 8));
        assert_eq!(intel.fixed_cap_bytes, None, "no cap on the whole cache");
        assert_eq!(intel.game_cap_bytes, Some(536_870_912), "512 MiB for each exe name");
        assert_eq!(intel.plan_cap(), Some(18_724), "512 MiB of 28 KiB pipelines");
        assert!(!(intel.cache_limit_settable || intel.careful_compile));
        assert!(!(intel.ags_app_key || intel.nt_heap || intel.keep_aside));
        let both = Caps { fixed_cap_bytes: Some(AMD_CAP_BYTES), ..intel };
        assert_eq!(both.plan_cap(), Some(18_724), "the smaller cap wins");
    }

    #[test]
    fn intels_driver_label_is_dxgis_driver_version_as_is() {
        let umd = (32i64 << 48) | (101 << 16) | 6881;
        assert_eq!(driver_label(Vendor::Intel, "Intel(R) Arc(TM) B390 GPU", umd), "32.0.101.6881");
    }

    fn igpu(luid: u64, memory: usize) -> Gpu {
        Gpu { vendor: Vendor::Intel, ids: (INTEL, 0xe20b, 0), ..card(luid, 0, memory, "i") }
    }

    #[test]
    fn a_lone_integrated_card_without_video_memory_is_chosen_and_a_discrete_one_beside_it_wins() {
        let now = Instant::now();
        let lone = [igpu(7, 0)];
        assert_eq!(follow(None, &lone, None, now), Follow::Switch(lone[0].clone()), "no dedicated memory at all");
        let laptop = [igpu(7, 0), card(8, 0x2b85, 8 << 30, "d")];
        assert_eq!(follow(None, &laptop, None, now), Follow::Switch(laptop[1].clone()));
        let other_order = [card(8, 0x2b85, 8 << 30, "d"), igpu(7, 128 << 20)];
        assert_eq!(follow(None, &other_order, None, now), Follow::Switch(other_order[0].clone()));
        let appeared = follow(Some(&lone[0]), &laptop, None, now);
        assert_eq!(appeared, Follow::Switch(laptop[1].clone()), "a discrete card that appears takes over");
        assert_eq!(follow(Some(&laptop[1]), &laptop, None, now), Follow::Found(laptop[1].clone()));
    }

    #[test]
    fn direct3d_11_is_cached_per_shader_on_nvidia_and_intel_and_only_intels_share_caps_its_plans() {
        assert!(caps(Vendor::Nvidia).d3d11_per_shader && caps(Vendor::Intel).d3d11_per_shader);
        assert!(!caps(Vendor::Amd).d3d11_per_shader, "AMD's vertex shaders are built for their layouts");
        assert!(!NO_CAPS.d3d11_per_shader);
        assert_eq!(caps(Vendor::Intel).d3d11_plan_cap(), Some(18_724), "one file per exe name holds both APIs");
        assert_eq!(caps(Vendor::Amd).d3d11_plan_cap(), None, "AMD's cap is on its Direct3D 12 folder");
        assert_eq!(caps(Vendor::Nvidia).d3d11_plan_cap(), None);
    }

    #[test]
    fn the_first_card_is_the_one_with_the_most_video_memory() {
        let now = Instant::now();
        let list = [card(1, 0x10, 512, "a"), card(2, 0x20, 8192, "b"), card(3, 0x30, 8192, "c")];
        assert_eq!(follow(None, &list, None, now), Follow::Switch(list[1].clone()), "the first of equals");
        assert_eq!(follow(None, &[], None, now), Follow::Missing);
    }

    #[test]
    fn the_same_card_is_followed_by_its_luid_and_through_a_driver_reload_by_its_ids() {
        let now = Instant::now();
        let followed = card(1, 0x2b85, 8192, "old");
        let list = [card(2, 0x20, 8192, "b"), card(1, 0x2b85, 8192, "new")];
        assert_eq!(follow(Some(&followed), &list, None, now), Follow::Found(list[1].clone()), "not a card with as much");
        let reloaded = [card(2, 0x20, 8192, "b"), card(9, 0x2b85, 8192, "new")];
        assert_eq!(follow(Some(&followed), &reloaded, None, now), Follow::Found(reloaded[1].clone()), "a new LUID");
        let bigger = [card(1, 0x2b85, 8192, "new"), card(2, 0x20, 16384, "b")];
        assert_eq!(follow(Some(&followed), &bigger, None, now), Follow::Switch(bigger[1].clone()), "one with more");
    }

    #[test]
    fn a_card_whose_driver_cant_be_read_keeps_the_driver_it_had() {
        let now = Instant::now();
        let followed = card(1, 0x2b85, 512, "10de:2b85:1431196e:0020000010006ce");
        let unread = [card(1, 0x2b85, 512, "")];
        let Follow::Found(found) = follow(Some(&followed), &unread, None, now) else {
            panic!("the same card");
        };
        assert_eq!((found.driver_id, found.driver_version), (followed.driver_id.clone(), followed.driver_version.clone()));
        let Follow::Switch(first) = follow(None, &unread, None, now) else {
            panic!("a first card");
        };
        assert!(first.driver_id.is_empty() && first.driver_version.is_empty(), "nothing to keep: unknown");
    }

    #[test]
    fn a_missing_card_is_kept_for_15_minutes_and_then_another_one_takes_over() {
        let now = Instant::now();
        let followed = card(1, 0x2b85, 512, "a");
        let others = [card(2, 0x20, 128, "b"), card(3, 0x30, 4096, "c")];
        assert_eq!(follow(Some(&followed), &others, None, now), Follow::Missing, "just went missing");
        let since = now - Duration::from_secs(14 * 60);
        assert_eq!(follow(Some(&followed), &others, Some(since), now), Follow::Missing, "under 15 minutes");
        let since = now - SWITCH_AFTER;
        assert_eq!(follow(Some(&followed), &others, Some(since), now), Follow::Switch(others[1].clone()));
        assert_eq!(follow(Some(&followed), &[], Some(since), now), Follow::Missing, "nothing else to switch to");
    }

    #[test]
    fn a_cache_limit_request_becomes_the_argument_the_gpu_tool_takes() {
        assert_eq!(cache_limit_argument(Some("default"), None), Ok("default".to_string()));
        assert_eq!(cache_limit_argument(Some("unlimited"), None), Ok("unlimited".to_string()));
        assert_eq!(cache_limit_argument(Some("off"), Some(5.0)), Ok("off".to_string()));
        assert_eq!(cache_limit_argument(Some("size"), Some(100.0)), Ok("102400".to_string()));
        assert_eq!(cache_limit_argument(Some("size"), Some(0.4)).is_err(), true);
        assert!(cache_limit_argument(Some("size"), Some(70_000.0)).is_err());
        assert!(cache_limit_argument(Some("size"), None).is_err());
        assert!(cache_limit_argument(Some("bogus"), None).is_err());
        assert!(cache_limit_argument(None, None).is_err());
    }

    #[test]
    fn the_gpu_tools_result_line_wins_and_its_exit_code_explains_the_rest() {
        let exited = |code| Ok(HelperOutcome::Exited(code));
        let limit_outcome = |outcome, result| tool_outcome(outcome, result, CACHE_ADMIN);
        assert_eq!(limit_outcome(exited(0), Some(r#"{"ok":true,"message":""}"#)), Ok(()));
        assert_eq!(limit_outcome(exited(1), Some("{\"ok\":true}\r\n")), Ok(()));
        let failed = r#"{"ok":false,"message":"The NVIDIA driver didn't save the cache size: NvAPI_DRS_SaveSettings failed: -1 NVAPI_ERROR."}"#;
        assert_eq!(
            limit_outcome(exited(1), Some(failed)),
            Err("The NVIDIA driver didn't save the cache size: NvAPI_DRS_SaveSettings failed: -1 NVAPI_ERROR.".to_string())
        );
        assert_eq!(limit_outcome(exited(0), None), Ok(()));
        assert!(limit_outcome(exited(2), None).unwrap_err().contains("didn't understand"));
        assert!(limit_outcome(exited(3), None).unwrap_err().contains("administrator"));
        assert_eq!(limit_outcome(exited(1), None), Err("The GPU tool failed (exit code 1).".to_string()));
        assert_eq!(limit_outcome(exited(1), Some(r#"{"ok":false,"message":""}"#)), Err("The GPU tool failed (exit code 1).".to_string()));
        assert_eq!(limit_outcome(exited(3), Some(r#"{"ok":"#)).unwrap_err(), "Changing the cache size needs administrator rights.");
        assert!(limit_outcome(Ok(HelperOutcome::TimedOut), None).unwrap_err().contains("still running"));
        let refused = "peebify-elevated.exe does not match this version of Peebify.".to_string();
        assert_eq!(limit_outcome(Ok(HelperOutcome::Refused(refused.clone())), None), Err(refused));
        assert_eq!(limit_outcome(Err(1223), None), Err("You declined the Windows prompt.".to_string()));
        assert!(limit_outcome(Err(2), None).unwrap_err().starts_with("Windows could not start the GPU tool"));
        assert_eq!(tool_outcome(exited(3), None, CLEANUP_ADMIN).unwrap_err(), CLEANUP_ADMIN);
    }
}
