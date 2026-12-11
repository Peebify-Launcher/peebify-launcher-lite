// ------------ Recorder Session ------------
// The shared memory the recorder helper and DLL agree on, one section per game (what to record and Peebify's stop one
// way; status, counts, skips and errors the other; a newer field reads zero from an older helper), and the exit codes.

use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicU8, Ordering};

use crate::common::errbuf;
use crate::shaders::pack::Key;

pub const SECTION_PREFIX: &str = "Local\\Peebify.ShaderRecorder.v3.";
pub const LOOKUP_PREFIX: &str = "Local\\Peebify.ShaderRecorder.v3.pid.";
pub const LAYER_HOLD_PREFIX: &str = "Local\\Peebify.ShaderRecorder.v3.layer.";
pub const STOP_EVENT: &str = "Local\\Peebify.ShaderRecorder.Stop";
pub const TRAVERSAL_STOP_EVENT: &str = "Local\\Peebify.ShaderRecorder.TraversalStop";
pub const GAME_ID_CAPACITY: usize = 64;
pub const DLL_NAME: &str = "peebify_shader_recorder.dll";
pub const EXPORT_NAME: &str = "RecorderProc";
pub const RECORDING_ASIDE_SUFFIX: &str = ".bad";
pub const VK_LAYER_NAME: &str = "VK_LAYER_PEEBIFY_shader_recorder";
pub const VK_RECORD_ENV: &str = "PEEBIFY_VK_RECORD";
pub const VK_RECORD_OFF_ENV: &str = "PEEBIFY_VK_RECORD_OFF";
pub const VK_RECORD_GAME_ENV: &str = "PEEBIFY_VK_RECORD_GAME";
pub const VK_LAYER_MANIFEST: &str = "peebify-vk-layer.json";
pub const VK_LAYER_KEY: &str = r"SOFTWARE\Khronos\Vulkan\ImplicitLayers";

pub const SECTION_SIZE: usize = 4096;
pub const MAGIC: u32 = u32::from_le_bytes(*b"PSRC");
pub const LAYOUT_VERSION: u32 = 3;
pub const PATH_CAPACITY: usize = 520;
pub const ERROR_CAPACITY: usize = 256;

pub const STATUS_IDLE: u32 = 0;
pub const STATUS_WAITING: u32 = 1;
pub const STATUS_INJECTING: u32 = 2;
pub const STATUS_ATTACHED: u32 = 3;
pub const STATUS_RECORDING: u32 = 4;
pub const STATUS_FAILED: u32 = 5;
pub const STATUS_STOPPED: u32 = 6;

pub const COMMAND_NONE: u32 = 0;
pub const COMMAND_STOP: u32 = 1;

pub const STAGE_NONE: u32 = 0;
pub const STAGE_MATCHED: u32 = 1;
pub const STAGE_WRITER: u32 = 2;
pub const STAGE_HOOKED: u32 = 3;

pub const API_ANY: u32 = 0;
pub const API_D3D11: u32 = 1;
pub const API_D3D12: u32 = 2;
pub const API_VULKAN: u32 = 3;

pub const MODE_TRAVERSAL: u32 = 1;
pub const MODE_NO_RECORD: u32 = 2;

pub const TRAVERSAL_NONE: u32 = 0;
pub const TRAVERSAL_WAITING: u32 = 1;
pub const TRAVERSAL_HOOKED: u32 = 2;
pub const TRAVERSAL_ACTIVE: u32 = 3;
pub const TRAVERSAL_REFUSED: u32 = 4;
pub const TRAVERSAL_FAILED: u32 = 5;

pub const SKIP_BEFORE_RECORDER: usize = 0;
pub const SKIP_UNSUPPORTED: usize = 1;
pub const SKIP_UNREADABLE: usize = 2;
pub const SKIP_QUEUE_FULL: usize = 3;
pub const SKIP_REASONS: usize = 4;

pub const EXIT_OK: u32 = 0;
pub const EXIT_FAILED: u32 = 1;
pub const EXIT_BAD_ARGUMENTS: u32 = 2;
pub const EXIT_NO_SECTION: u32 = 3;
pub const EXIT_ALREADY_RECORDING: u32 = 10;
pub const EXIT_FOREIGN_SECTION: u32 = 11;
pub const EXIT_STOPPED: u32 = 12;
pub const EXIT_ANTI_CHEAT: u32 = 13;
pub const EXIT_UNCHECKED: u32 = 14;
pub const EXIT_LAUNCHER_GONE: u32 = 15;
pub const EXIT_KEPT_OUT: u32 = 16;

// Tells whether a game id can name its recorder sections: 1 to 64 ASCII letters, digits, hyphens or underscores.
pub fn valid_game_id(game_id: &str) -> bool {
    let fits = !game_id.is_empty() && game_id.len() <= GAME_ID_CAPACITY;
    fits && game_id.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

// Gives the name of the game's own recorder section, or none for an id that can't name one.
pub fn section_name(game_id: &str) -> Option<String> {
    valid_game_id(game_id).then(|| format!("{SECTION_PREFIX}{game_id}"))
}

// Gives the name of the small section that points the process with this id at its game's recorder section.
pub fn lookup_name(pid: u32) -> String {
    format!("{LOOKUP_PREFIX}{pid}")
}

// Gives a recorder status code's name for logs, or unknown for one it doesn't know.
pub fn status_name(status: u32) -> &'static str {
    match status {
        STATUS_IDLE => "idle",
        STATUS_WAITING => "waiting",
        STATUS_INJECTING => "injecting",
        STATUS_ATTACHED => "attached",
        STATUS_RECORDING => "recording",
        STATUS_FAILED => "failed",
        STATUS_STOPPED => "stopped",
        _ => "unknown",
    }
}

#[repr(C, align(8))]
pub struct Session {
    pub magic: AtomicU32,
    pub layout_version: AtomicU32,
    pub game_pid: AtomicU32,
    pub command: AtomicU32,
    pub game_created: AtomicU64,
    pub status: AtomicU32,
    pub recorded: AtomicU32,
    pub api: AtomicU32,
    pub limit_mb: AtomicU32,
    pub path_len: AtomicU32,
    pub path: [AtomicU16; PATH_CAPACITY],
    pub error: [AtomicU8; ERROR_CAPACITY],
    pub dll_stage: AtomicU32,
    pub skipped: [AtomicU32; SKIP_REASONS],
    pub layouts: AtomicU32,
    pub reuse: AtomicU32,
    pub vk_layer_helper: AtomicU32,
    pub mode: AtomicU32,
    pub traversal_command: AtomicU32,
    pub traversal_stage: AtomicU32,
    pub placed: AtomicU64,
}

const _: () = assert!(core::mem::size_of::<Session>() <= SECTION_SIZE);

impl Session {
    // Resets every field to idle and empty, then stamps the magic and layout version last.
    pub fn initialize(&self) {
        self.game_pid.store(0, Ordering::Relaxed);
        self.command.store(COMMAND_NONE, Ordering::Relaxed);
        self.game_created.store(0, Ordering::Relaxed);
        self.status.store(STATUS_IDLE, Ordering::Relaxed);
        self.recorded.store(0, Ordering::Relaxed);
        self.api.store(API_ANY, Ordering::Relaxed);
        self.limit_mb.store(0, Ordering::Relaxed);
        self.path_len.store(0, Ordering::Relaxed);
        self.clear_error();
        self.dll_stage.store(STAGE_NONE, Ordering::Relaxed);
        self.clear_skips();
        self.layouts.store(0, Ordering::Relaxed);
        self.reuse.store(0, Ordering::Relaxed);
        self.vk_layer_helper.store(0, Ordering::Relaxed);
        self.mode.store(0, Ordering::Relaxed);
        self.traversal_command.store(COMMAND_NONE, Ordering::Relaxed);
        self.traversal_stage.store(TRAVERSAL_NONE, Ordering::Relaxed);
        self.placed.store(0, Ordering::Relaxed);
        self.layout_version.store(LAYOUT_VERSION, Ordering::Relaxed);
        self.magic.store(MAGIC, Ordering::Release);
    }

    // Resets the counts, skips and error for a new attempt and sets what to record, then marks it waiting.
    pub fn begin_attempt(&self, api: u32, limit_mb: u32, layouts: bool, reuse: bool) {
        self.recorded.store(0, Ordering::Relaxed);
        self.dll_stage.store(STAGE_NONE, Ordering::Relaxed);
        self.api.store(api, Ordering::Relaxed);
        self.limit_mb.store(limit_mb, Ordering::Relaxed);
        self.layouts.store(u32::from(layouts), Ordering::Relaxed);
        self.reuse.store(u32::from(reuse), Ordering::Relaxed);
        self.clear_error();
        self.clear_skips();
        self.status.store(STATUS_WAITING, Ordering::Release);
    }

    // Zeroes every skip count.
    fn clear_skips(&self) {
        for count in &self.skipped {
            count.store(0, Ordering::Relaxed);
        }
    }

    // Reads how many pipelines were skipped for each reason.
    pub fn skips(&self) -> [u32; SKIP_REASONS] {
        core::array::from_fn(|reason| self.skipped[reason].load(Ordering::Relaxed))
    }

    // Tells whether the recorder should save Direct3D 11 input layouts.
    pub fn saves_layouts(&self) -> bool {
        self.layouts.load(Ordering::Acquire) != 0
    }

    // Tells whether the recorder may reuse pipelines it already saved.
    pub fn reuses_pipelines(&self) -> bool {
        self.reuse.load(Ordering::Acquire) != 0
    }

    // Sets which jobs the DLL carries into the game: recording, the traversal fix, or both.
    pub fn set_mode(&self, mode: u32) {
        self.mode.store(mode, Ordering::Release);
    }

    // Tells whether the DLL should record pipelines, which a section from an older helper always does.
    pub fn records(&self) -> bool {
        self.mode.load(Ordering::Acquire) & MODE_NO_RECORD == 0
    }

    // Tells whether the DLL should run the traversal fix.
    pub fn traverses(&self) -> bool {
        self.mode.load(Ordering::Acquire) & MODE_TRAVERSAL != 0
    }

    // Asks the traversal fix in the game to place nothing more.
    pub fn request_traversal_stop(&self) {
        self.traversal_command.store(COMMAND_STOP, Ordering::Release);
    }

    // Tells whether the traversal fix has been asked to stop.
    pub fn traversal_stop_requested(&self) -> bool {
        self.traversal_command.load(Ordering::Acquire) == COMMAND_STOP
    }

    // Reads how far the traversal fix got and how many resources it placed.
    pub fn traversal(&self) -> (u32, u64) {
        (self.traversal_stage.load(Ordering::Acquire), self.placed.load(Ordering::Relaxed))
    }

    // Tells whether the given recorder helper registered the Vulkan layer and still holds it.
    pub fn layer_registered_by(&self, helper: u32) -> bool {
        helper != 0 && self.vk_layer_helper.load(Ordering::Acquire) == helper
    }

    // Tells whether the section was set up by a helper of this same layout version.
    pub fn is_valid(&self) -> bool {
        self.magic.load(Ordering::Acquire) == MAGIC
            && self.layout_version.load(Ordering::Relaxed) == LAYOUT_VERSION
    }

    // Hands the game's process, start time and recording path to the DLL, refusing an empty or too long path.
    pub fn publish(&self, game_pid: u32, created: u64, path: &str) -> bool {
        let units: Vec<u16> = path.encode_utf16().collect();
        if units.is_empty() || units.len() > PATH_CAPACITY {
            return false;
        }
        for (slot, unit) in self.path.iter().zip(&units) {
            slot.store(*unit, Ordering::Relaxed);
        }
        self.path_len.store(units.len() as u32, Ordering::Relaxed);
        self.game_created.store(created, Ordering::Relaxed);
        self.game_pid.store(game_pid, Ordering::Release);
        true
    }

    // Gives the published game's process id and start time.
    pub fn game(&self) -> (u32, u64) {
        let pid = self.game_pid.load(Ordering::Acquire);
        (pid, self.game_created.load(Ordering::Relaxed))
    }

    // Clears the published game only if it is still the one given, telling whether it was.
    pub fn finish(&self, game_pid: u32) -> bool {
        if game_pid == 0
            || self.game_pid.compare_exchange(game_pid, 0, Ordering::AcqRel, Ordering::Acquire).is_err()
        {
            return false;
        }
        self.game_created.store(0, Ordering::Relaxed);
        self.path_len.store(0, Ordering::Release);
        true
    }

    // Asks the recorder in the game to stop.
    pub fn request_stop(&self) {
        self.command.store(COMMAND_STOP, Ordering::Release);
    }

    // Tells whether a stop has been asked for.
    pub fn stop_requested(&self) -> bool {
        self.command.load(Ordering::Acquire) == COMMAND_STOP
    }

    // Reads the published recording path, or none when there is none or it is damaged.
    pub fn path(&self) -> Option<String> {
        let len = self.path_len.load(Ordering::Relaxed) as usize;
        if len == 0 || len > PATH_CAPACITY {
            return None;
        }
        let units: Vec<u16> = self.path[..len].iter().map(|u| u.load(Ordering::Relaxed)).collect();
        String::from_utf16(&units).ok()
    }

    // Empties the error message.
    pub fn clear_error(&self) {
        errbuf::clear(&self.error);
    }

    // Writes an error message and marks the session failed.
    pub fn fail(&self, message: &str) {
        errbuf::write(&self.error, message);
        self.status.store(STATUS_FAILED, Ordering::Release);
    }

    // Reads the error message the other side wrote.
    pub fn error_message(&self) -> String {
        errbuf::read(&self.error)
    }
}

#[cfg(windows)]
impl crate::common::section::Layout for Session {
    const NAME: &'static str = SECTION_PREFIX;
    const SIZE: usize = SECTION_SIZE;
    // Sets up a freshly created section by resetting the session to idle.
    fn initialize(&self) {
        Session::initialize(self);
    }
}

#[cfg(windows)]
pub type SessionView = crate::common::section::SectionView<Session>;

// Opens the game's recorder section for reading and writing, or none when it can't.
#[cfg(windows)]
pub fn open_game_session(game_id: &str) -> Option<SessionView> {
    SessionView::open_named(&section_name(game_id)?).ok()
}

// ------------ The Process Lookup ------------
// Before it hooks a game in, the helper makes a small section named for the game's process id that names the game, so
// the DLL or layer in that process finds its own game's section among several recorded at once.
pub const LOOKUP_SIZE: usize = 128;
pub const LOOKUP_MAGIC: u32 = u32::from_le_bytes(*b"PSRP");

#[repr(C, align(8))]
pub struct Lookup {
    pub magic: AtomicU32,
    pub len: AtomicU32,
    pub game: [AtomicU8; GAME_ID_CAPACITY],
}

const _: () = assert!(core::mem::size_of::<Lookup>() <= LOOKUP_SIZE);

impl Lookup {
    // Empties the lookup so it names no game.
    pub fn initialize(&self) {
        self.magic.store(0, Ordering::Relaxed);
        self.len.store(0, Ordering::Release);
    }

    // Names the game whose section the process records into, refusing an id that can't name one.
    pub fn point_at(&self, game_id: &str) -> bool {
        if !valid_game_id(game_id) {
            return false;
        }
        self.magic.store(0, Ordering::Release);
        for (slot, byte) in self.game.iter().zip(game_id.bytes()) {
            slot.store(byte, Ordering::Relaxed);
        }
        self.len.store(game_id.len() as u32, Ordering::Relaxed);
        self.magic.store(LOOKUP_MAGIC, Ordering::Release);
        true
    }

    // Reads the game the lookup names, or none when it names none or is damaged.
    pub fn game_id(&self) -> Option<String> {
        if self.magic.load(Ordering::Acquire) != LOOKUP_MAGIC {
            return None;
        }
        let len = (self.len.load(Ordering::Relaxed) as usize).min(GAME_ID_CAPACITY);
        let bytes: Vec<u8> = self.game[..len].iter().map(|byte| byte.load(Ordering::Relaxed)).collect();
        String::from_utf8(bytes).ok().filter(|game_id| valid_game_id(game_id))
    }
}

#[cfg(windows)]
impl crate::common::section::Layout for Lookup {
    const NAME: &'static str = LOOKUP_PREFIX;
    const SIZE: usize = LOOKUP_SIZE;
    // Sets up a freshly created lookup with no game named.
    fn initialize(&self) {
        Lookup::initialize(self);
    }
}

#[cfg(windows)]
pub type LookupView = crate::common::section::SectionView<Lookup>;

// Reads which game's section the process with this id records into, or none when no helper named one for it.
#[cfg(windows)]
pub fn lookup_game(pid: u32) -> Option<String> {
    LookupView::open_read_named(&lookup_name(pid)).ok()?.shared().game_id()
}

// ------------ The Vulkan Layer ------------
// The recorder DLL also loads as an implicit Vulkan layer through a manifest the recorder helper registers while it
// runs (for every user when elevated, else for the user); the loader turns it on only with PEEBIFY_VK_RECORD=1.

// Builds the implicit layer manifest that points the Vulkan loader at the recorder DLL.
pub fn vk_layer_manifest(library: &str) -> String {
    format!(
        concat!(
            "{{\n  \"file_format_version\": \"1.1.2\",\n  \"layer\": {{\n    \"name\": \"{}\",\n",
            "    \"type\": \"GLOBAL\",\n    \"library_path\": \"{}\",\n    \"api_version\": \"1.4.309\",\n",
            "    \"implementation_version\": \"1\",\n    \"description\": \"Peebify shader recorder\",\n",
            "    \"enable_environment\": {{ \"{}\": \"1\" }},\n",
            "    \"disable_environment\": {{ \"{}\": \"1\" }}\n  }}\n}}\n"
        ),
        VK_LAYER_NAME,
        crate::common::json_escape(library),
        VK_RECORD_ENV,
        VK_RECORD_OFF_ENV
    )
}

// Tells whether a registered implicit layer is Peebify's manifest, by its file name.
pub fn is_vk_layer_manifest(name: &str) -> bool {
    let file = name.rsplit(['\\', '/']).next().unwrap_or(name);
    file.eq_ignore_ascii_case(VK_LAYER_MANIFEST)
}

// Gives the registry hive for the layer: the machine's when asked, else the user's.
#[cfg(windows)]
fn vk_layer_hive(machine: bool) -> windows_sys::Win32::System::Registry::HKEY {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    if machine {
        HKEY_LOCAL_MACHINE
    } else {
        HKEY_CURRENT_USER
    }
}

// Registers the manifest as an implicit Vulkan layer, for every user when machine is set, else for the user.
#[cfg(windows)]
pub fn register_vk_layer(machine: bool, manifest: &str) -> Result<(), u32> {
    register_layer_in(vk_layer_hive(machine), VK_LAYER_KEY, manifest)
}

// Removes each registration of Peebify's layer manifest that no running helper holds, giving how many went.
#[cfg(windows)]
pub fn unregister_vk_layers(machine: bool) -> Result<usize, u32> {
    unregister_layers_in(vk_layer_hive(machine), VK_LAYER_KEY, &|name| !vk_layer_held(name))
}

// Removes this one manifest's registration, leaving every other game's, and gives how many went.
#[cfg(windows)]
pub fn unregister_vk_layer(machine: bool, manifest: &str) -> Result<usize, u32> {
    unregister_layers_in(vk_layer_hive(machine), VK_LAYER_KEY, &|name| same_manifest(name, manifest))
}

// Tells whether two registered manifest paths name the same file, as Windows compares them.
fn same_manifest(a: &str, b: &str) -> bool {
    a.replace('/', "\\").to_lowercase() == b.replace('/', "\\").to_lowercase()
}

// Gives the name of the event a recorder helper holds for as long as its layer manifest is registered.
pub fn layer_hold_name(manifest: &str) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let path = manifest.replace('/', "\\").to_lowercase();
    let hash = path.encode_utf16().fold(OFFSET, |hash, unit| (hash ^ u64::from(unit)).wrapping_mul(PRIME));
    format!("{LAYER_HOLD_PREFIX}{hash:016x}")
}

// Holds the manifest's registration for as long as the returned event lives, so no other helper's sweep removes it.
#[cfg(windows)]
pub fn hold_vk_layer(manifest: &str) -> Result<crate::common::section::Signal, u32> {
    crate::common::section::Signal::manual(&layer_hold_name(manifest))
}

// Tells whether a running recorder helper holds the manifest's registration, taking any doubt as held.
#[cfg(windows)]
pub fn vk_layer_held(manifest: &str) -> bool {
    use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    match crate::common::section::Signal::open_existing(&layer_hold_name(manifest)) {
        Ok(_) => true,
        Err(code) => code != ERROR_FILE_NOT_FOUND,
    }
}

// Adds the manifest under the key as a layer that is on, making the key when it is missing.
#[cfg(windows)]
fn register_layer_in(root: windows_sys::Win32::System::Registry::HKEY, sub: &str, manifest: &str) -> Result<(), u32> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, KEY_SET_VALUE, KEY_WOW64_64KEY, REG_DWORD,
        REG_OPTION_NON_VOLATILE,
    };
    let (sub, name) = (crate::common::wide(sub), crate::common::wide(manifest));
    let mut key = core::ptr::null_mut();
    let made = unsafe {
        RegCreateKeyExW(
            root,
            sub.as_ptr(),
            0,
            core::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | KEY_WOW64_64KEY,
            core::ptr::null(),
            &mut key,
            core::ptr::null_mut(),
        )
    };
    if made != 0 {
        return Err(made);
    }
    let on = 0u32.to_le_bytes();
    let set = unsafe { RegSetValueExW(key, name.as_ptr(), 0, REG_DWORD, on.as_ptr(), 4) };
    unsafe { RegCloseKey(key) };
    match set {
        0 => Ok(()),
        code => Err(code),
    }
}

// Deletes each value under the key that names Peebify's manifest and is to go, taking a missing key as nothing to do.
#[cfg(windows)]
fn unregister_layers_in(
    root: windows_sys::Win32::System::Registry::HKEY,
    sub: &str,
    goes: &dyn Fn(&str) -> bool,
) -> Result<usize, u32> {
    use core::ptr::null_mut;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_ITEMS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, KEY_QUERY_VALUE, KEY_SET_VALUE, KEY_WOW64_64KEY,
    };
    let sub = crate::common::wide(sub);
    let mut key = core::ptr::null_mut();
    let access = KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_WOW64_64KEY;
    match unsafe { RegOpenKeyExW(root, sub.as_ptr(), 0, access, &mut key) } {
        0 => {}
        ERROR_FILE_NOT_FOUND => return Ok(0),
        code => return Err(code),
    }
    let mut ours = Vec::new();
    for index in 0.. {
        let mut name = vec![0u16; 32_768];
        let mut len = name.len() as u32;
        let (none, reserved) = (core::ptr::null_mut(), core::ptr::null());
        let read = unsafe { RegEnumValueW(key, index, name.as_mut_ptr(), &mut len, reserved, none, null_mut(), none) };
        if read == ERROR_NO_MORE_ITEMS {
            break;
        }
        if read != 0 {
            continue;
        }
        name.truncate(len as usize);
        let text = String::from_utf16_lossy(&name);
        if is_vk_layer_manifest(&text) && goes(&text) {
            name.push(0);
            ours.push(name);
        }
    }
    let removed = ours.iter().filter(|name| unsafe { RegDeleteValueW(key, name.as_ptr()) } == 0).count();
    unsafe { RegCloseKey(key) };
    Ok(removed)
}

// ------------ The Machine's Layer Copies ------------
// A layer registered for every user must sit where only administrators can write, so an elevated helper copies the
// checked DLL and its manifest into its own folder under %ProgramData%\Peebify\vk, held while it is registered.

pub const VK_COPIES_DIR: [&str; 2] = ["Peebify", "vk"];
const VK_COPIES_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";

// Gives the machine's folder for the layer copies under ProgramData, or nothing when Windows won't name ProgramData.
#[cfg(windows)]
pub fn vk_copies_dir() -> Option<std::path::PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{SHGetKnownFolderPath, FOLDERID_ProgramData};
    let mut text: windows_sys::core::PWSTR = core::ptr::null_mut();
    let result = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramData, 0, core::ptr::null_mut(), &mut text) };
    if result < 0 || text.is_null() {
        if !text.is_null() {
            unsafe { CoTaskMemFree(text as *const core::ffi::c_void) };
        }
        return None;
    }
    let length = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
    let base = std::ffi::OsString::from_wide(unsafe { core::slice::from_raw_parts(text, length) });
    unsafe { CoTaskMemFree(text as *const core::ffi::c_void) };
    let base = std::path::PathBuf::from(base);
    (base.is_absolute()).then(|| VK_COPIES_DIR.iter().fold(base, |path, part| path.join(part)))
}

// Tells whether a folder name under the copies folder is one a helper made: a game id, a dot and a process id.
pub fn vk_copy_folder_name(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(game, pid)| {
        valid_game_id(game) && !pid.is_empty() && pid.bytes().all(|byte| byte.is_ascii_digit())
    })
}

#[cfg(windows)]
pub struct VkLayerCopy {
    pub manifest: String,
    folder: std::path::PathBuf,
    held: Vec<std::fs::File>,
}

#[cfg(windows)]
impl Drop for VkLayerCopy {
    // Lets go of the copy's files and folders and deletes the copy, leaving it for a sweep while a game still uses it.
    fn drop(&mut self) {
        self.held.clear();
        let _ = std::fs::remove_dir_all(&self.folder);
    }
}

// Copies the checked recorder DLL's bytes and a manifest naming that copy into a fresh admin-only folder, held open.
#[cfg(windows)]
pub fn make_vk_layer_copy(game: &str, dll: &[u8], expected: &[u8; 32]) -> Result<VkLayerCopy, String> {
    if !valid_game_id(game) {
        return Err(format!("{game} can't name a layer folder."));
    }
    let base = vk_copies_dir().ok_or("Windows did not say where ProgramData is.")?;
    let parent = base.parent().ok_or("The layer folder has no parent.")?.to_path_buf();
    let descriptor = crate::common::section::Access::from_sddl(VK_COPIES_SDDL)
        .ok_or("The layer folder's access rules could not be built.")?;
    let mut held = vec![secure_dir(&parent, &descriptor)?, secure_dir(&base, &descriptor)?];
    let folder = base.join(format!("{game}.{}", std::process::id()));
    if std::fs::symlink_metadata(&folder).is_ok() {
        std::fs::remove_dir_all(&folder)
            .map_err(|error| format!("An old layer folder {} could not be removed ({error}).", folder.display()))?;
    }
    held.push(secure_dir(&folder, &descriptor)?);
    let library = folder.join(DLL_NAME);
    held.push(write_held(&library, dll)?);
    if crate::common::process::sha256_of(dll).ok().as_ref() != Some(expected) {
        return Err("The recorder DLL changed while it was copied.".to_string());
    }
    let manifest = folder.join(VK_LAYER_MANIFEST);
    held.push(write_held(&manifest, vk_layer_manifest(&library.to_string_lossy()).as_bytes())?);
    Ok(VkLayerCopy { manifest: manifest.to_string_lossy().into_owned(), folder, held })
}

// Makes or opens a folder, refusing a link, and makes it Administrators' own with the copies' access rules, held open.
#[cfg(windows)]
fn secure_dir(path: &std::path::Path, descriptor: &crate::common::section::Access) -> Result<std::fs::File, String> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
    use windows_sys::Win32::Security::Authorization::{SetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, READ_CONTROL, WRITE_DAC,
        WRITE_OWNER,
    };
    let name = crate::common::wide(&path.to_string_lossy());
    if unsafe { CreateDirectoryW(name.as_ptr(), descriptor.attributes()) } == 0
        && unsafe { GetLastError() } != ERROR_ALREADY_EXISTS
    {
        return Err(format!("{} could not be made ({}).", path.display(), std::io::Error::last_os_error()));
    }
    let folder = std::fs::OpenOptions::new()
        .access_mode(READ_CONTROL | WRITE_DAC | WRITE_OWNER | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| format!("{} could not be opened ({error}).", path.display()))?;
    let attributes = folder.metadata().map_err(|error| format!("{} can't be read ({error}).", path.display()))?;
    let attributes = attributes.file_attributes();
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 || attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(format!("{} is a link or not a folder, so the layer is not put there.", path.display()));
    }
    let (owner, dacl) = descriptor.owner_and_dacl().ok_or("The layer folder's access rules are incomplete.")?;
    let applied = unsafe {
        SetSecurityInfo(
            folder.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            owner,
            core::ptr::null_mut(),
            dacl,
            core::ptr::null(),
        )
    };
    if applied != 0 {
        return Err(format!("{} could not be locked to administrators (windows error {applied}).", path.display()));
    }
    Ok(folder)
}

// Writes a new file that must not exist yet, then holds it open for reading only so no one can change it.
#[cfg(windows)]
fn write_held(path: &std::path::Path, bytes: &[u8]) -> Result<std::fs::File, String> {
    use std::io::{Read, Write};
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    };
    let failed = |error: std::io::Error| format!("{} could not be written ({error}).", path.display());
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(failed)?;
    file.write_all(bytes).and_then(|()| file.flush()).map_err(failed)?;
    drop(file);
    let mut held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(failed)?;
    let linked = held.metadata().map_err(failed)?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    let mut written = Vec::with_capacity(bytes.len());
    held.read_to_end(&mut written).map_err(failed)?;
    if linked || written != bytes {
        return Err(format!("{} changed after it was written.", path.display()));
    }
    Ok(held)
}

// Deletes the layer copies no running helper holds, and with tidy the empty folders above them, giving how many went.
#[cfg(windows)]
pub fn sweep_vk_copies(tidy: bool) -> usize {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    let Some(base) = vk_copies_dir() else {
        return 0;
    };
    let plain = |path: &std::path::Path| {
        std::fs::symlink_metadata(path)
            .is_ok_and(|meta| meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0)
    };
    let parent = base.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    if !plain(&parent) || !plain(&base) {
        return 0;
    }
    let mut removed = 0;
    for entry in std::fs::read_dir(&base).into_iter().flatten().flatten() {
        let folder = entry.path();
        let named = entry.file_name().to_str().is_some_and(vk_copy_folder_name);
        let manifest = folder.join(VK_LAYER_MANIFEST);
        if !named || vk_layer_held(&manifest.to_string_lossy()) {
            continue;
        }
        if std::fs::remove_dir_all(&folder).is_ok() {
            removed += 1;
        }
    }
    if tidy {
        let _ = std::fs::remove_dir(&base);
        let _ = std::fs::remove_dir(&parent);
    }
    removed
}

// ------------ Pipeline Creation Times ------------
// creates.bin beside the recording: each Direct3D 12 pipeline's first create time in a session, in microseconds, keyed
// like its item after a session start mark; written only while the launcher leaves the file there, up to a size cap.
pub const CREATES_NAME: &str = "creates.bin";
pub const CREATES_LIMIT: u64 = 4 << 20;
pub const CREATE_RECORD: usize = 24;
const SESSION_MARK: Key = [0xFF; 20];

pub struct Creates {
    pub started_secs: u32,
    pub times: Vec<(Key, u32)>,
}

// Builds one creates.bin record from a pipeline key and its create time in microseconds.
pub fn create_record(key: &Key, micros: u32) -> [u8; CREATE_RECORD] {
    let mut record = [0u8; CREATE_RECORD];
    record[..20].copy_from_slice(key);
    record[20..].copy_from_slice(&micros.to_le_bytes());
    record
}

// Builds the creates.bin mark that starts a session, holding its start time in seconds.
pub fn session_mark(started_secs: u32) -> [u8; CREATE_RECORD] {
    create_record(&SESSION_MARK, started_secs)
}

// Reads creates.bin into sessions of create times, dropping records before the first mark and a cut tail.
pub fn parse_creates(bytes: &[u8]) -> Vec<Creates> {
    let mut sessions: Vec<Creates> = Vec::new();
    for record in bytes.as_chunks::<CREATE_RECORD>().0 {
        let [key @ .., a, b, c, d] = *record;
        let value = u32::from_le_bytes([a, b, c, d]);
        if key == SESSION_MARK {
            sessions.push(Creates { started_secs: value, times: Vec::new() });
        } else if let Some(session) = sessions.last_mut() {
            session.times.push((key, value));
        }
    }
    sessions
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creation_times_read_back_by_session_and_a_torn_tail_or_unmarked_start_is_dropped() {
        let mut bytes = create_record(&[7; 20], 5).to_vec();
        bytes.extend(session_mark(1_700_000_000));
        bytes.extend(create_record(&[1; 20], 42_000));
        bytes.extend(create_record(&[2; 20], 900));
        bytes.extend(session_mark(1_700_000_600));
        bytes.extend(create_record(&[1; 20], 4_000));
        bytes.extend(&create_record(&[3; 20], 1)[..10]);
        let sessions = parse_creates(&bytes);
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].started_secs, 1_700_000_000);
        assert_eq!(sessions[0].times, vec![([1; 20], 42_000), ([2; 20], 900)]);
        assert_eq!((sessions[1].started_secs, sessions[1].times.clone()), (1_700_000_600, vec![([1; 20], 4_000)]));
        assert!(parse_creates(&[]).is_empty());
    }

    fn blank() -> Box<Session> {
        let session: Box<Session> = Box::new(unsafe { core::mem::zeroed() });
        session.initialize();
        session
    }

    #[test]
    fn a_published_path_reads_back_for_its_process() {
        let session = blank();
        assert!(session.is_valid());
        assert_eq!(session.path(), None);
        assert!(session.publish(42, 133_000_000_000_000_000, "C:\\Users\\Zoë\\shaders\\recording.pack"));
        assert_eq!(session.game(), (42, 133_000_000_000_000_000));
        assert_eq!(session.path().as_deref(), Some("C:\\Users\\Zoë\\shaders\\recording.pack"));
    }

    #[test]
    fn a_new_attempt_clears_what_the_last_one_left() {
        let session = blank();
        session.fail("it went wrong");
        session.recorded.store(5, Ordering::Relaxed);
        session.dll_stage.store(STAGE_HOOKED, Ordering::Relaxed);
        session.skipped[SKIP_BEFORE_RECORDER].store(7, Ordering::Relaxed);
        session.begin_attempt(API_D3D12, 300, true, true);
        assert!(session.saves_layouts() && session.reuses_pipelines());
        session.begin_attempt(API_D3D12, 300, false, false);
        assert!(!session.saves_layouts() && !session.reuses_pipelines(), "each attempt says it again");
        assert_eq!(session.status.load(Ordering::Relaxed), STATUS_WAITING);
        assert_eq!(session.recorded.load(Ordering::Relaxed), 0);
        assert_eq!(session.dll_stage.load(Ordering::Relaxed), STAGE_NONE);
        assert_eq!(session.api.load(Ordering::Relaxed), API_D3D12);
        assert_eq!(session.limit_mb.load(Ordering::Relaxed), 300);
        assert_eq!(session.error_message(), "");
        assert_eq!(session.skips(), [0; SKIP_REASONS]);
    }

    #[test]
    fn the_layouts_field_comes_after_every_older_one_so_an_older_section_reads_it_as_off() {
        let session = blank();
        session.layouts.store(1, Ordering::Relaxed);
        session.dll_stage.store(STAGE_HOOKED, Ordering::Relaxed);
        let base = core::ptr::from_ref(&*session) as usize;
        let at = |field: usize| field - base;
        assert!(at(core::ptr::from_ref(&session.layouts) as usize) > at(core::ptr::from_ref(&session.skipped) as usize));
        assert!(at(core::ptr::from_ref(&session.reuse) as usize) > at(core::ptr::from_ref(&session.layouts) as usize));
        let helper = at(core::ptr::from_ref(&session.vk_layer_helper) as usize);
        assert!(helper > at(core::ptr::from_ref(&session.reuse) as usize), "so an older helper leaves it at zero");
        assert_eq!(session.dll_stage.load(Ordering::Relaxed), STAGE_HOOKED, "the stage keeps its own values");
        session.reuse.store(1, Ordering::Relaxed);
        session.initialize();
        assert!(!session.saves_layouts() && !session.reuses_pipelines());
        assert_eq!(LAYOUT_VERSION, 3, "each game's own section came with layout 3; an added field needs no new one");
    }

    #[test]
    fn the_traversal_fields_come_last_so_an_older_helper_means_record_only_and_its_stop_is_its_own() {
        let session = blank();
        let base = core::ptr::from_ref(&*session) as usize;
        let at = |field: usize| field - base;
        let mode = at(core::ptr::from_ref(&session.mode) as usize);
        assert!(mode > at(core::ptr::from_ref(&session.vk_layer_helper) as usize));
        assert!(at(core::ptr::from_ref(&session.placed) as usize) > mode);
        assert!(session.records() && !session.traverses(), "a zero mode records, as before");
        session.set_mode(MODE_TRAVERSAL);
        assert!(session.records() && session.traverses());
        session.set_mode(MODE_TRAVERSAL | MODE_NO_RECORD);
        assert!(!session.records() && session.traverses());
        session.request_stop();
        assert!(!session.traversal_stop_requested(), "a recording stop leaves the traversal fix running");
        session.request_traversal_stop();
        assert!(session.traversal_stop_requested());
        session.traversal_stage.store(TRAVERSAL_ACTIVE, Ordering::Relaxed);
        session.placed.store(12, Ordering::Relaxed);
        session.begin_attempt(API_D3D12, 0, false, false);
        assert_eq!(session.traversal(), (TRAVERSAL_ACTIVE, 12), "a game restart keeps what the fix did");
        session.initialize();
        assert_eq!(session.traversal(), (TRAVERSAL_NONE, 0));
        assert!(!session.traversal_stop_requested() && !session.traverses());
    }

    #[test]
    fn every_status_has_a_name() {
        let names: Vec<_> = (STATUS_IDLE..=STATUS_STOPPED).map(status_name).collect();
        assert_eq!(names, ["idle", "waiting", "injecting", "attached", "recording", "failed", "stopped"]);
        assert_eq!(status_name(99), "unknown");
    }

    #[test]
    fn empty_and_oversized_paths_are_refused() {
        let session = blank();
        assert!(!session.publish(1, 5, ""));
        assert!(!session.publish(1, 5, &"x".repeat(PATH_CAPACITY + 1)));
        assert!(session.publish(1, 5, &"x".repeat(PATH_CAPACITY)));
    }

    #[test]
    fn a_stop_reads_back_through_the_layout_and_only_a_new_session_clears_it() {
        let session = blank();
        assert_eq!(LAYOUT_VERSION, 3);
        assert_eq!(section_name("bd2").as_deref(), Some(r"Local\Peebify.ShaderRecorder.v3.bd2"));
        assert!(!session.stop_requested());
        session.request_stop();
        assert_eq!(session.command.load(Ordering::Relaxed), COMMAND_STOP);
        session.begin_attempt(API_D3D11, 0, false, false);
        assert!(session.stop_requested(), "a new attempt keeps the stop");
        session.initialize();
        assert_eq!(session.command.load(Ordering::Relaxed), COMMAND_NONE);
    }

    #[test]
    fn a_finished_attempt_leaves_no_game_behind_but_keeps_its_outcome_and_the_stop() {
        let session = blank();
        assert!(session.publish(42, 7, "C:\\data\\recording.pack"));
        session.status.store(STATUS_RECORDING, Ordering::Relaxed);
        session.recorded.store(9, Ordering::Relaxed);
        session.request_stop();
        assert!(!session.finish(43), "another attempt's game is left alone");
        assert_eq!(session.game(), (42, 7));
        assert!(session.finish(42));
        assert_eq!(session.game(), (0, 0));
        assert_eq!(session.path(), None);
        assert_eq!(session.status.load(Ordering::Relaxed), STATUS_RECORDING);
        assert_eq!(session.recorded.load(Ordering::Relaxed), 9);
        assert!(session.stop_requested(), "the DLL still in the game reads the stop");
        assert!(!session.finish(0));
    }

    #[test]
    fn the_layer_manifest_names_the_dll_and_turns_on_only_with_the_record_variable() {
        let manifest = vk_layer_manifest(r"C:\Program Files\Peebify\peebify_shader_recorder.dll");
        assert!(manifest.contains(r#""library_path": "C:\\Program Files\\Peebify\\peebify_shader_recorder.dll""#));
        assert!(manifest.contains(r#""enable_environment": { "PEEBIFY_VK_RECORD": "1" }"#));
        assert!(manifest.contains(r#""disable_environment""#), "the loader needs one for an implicit layer");
        assert!(manifest.contains(VK_LAYER_NAME));
    }

    #[test]
    fn only_the_helper_that_registered_the_layer_counts_and_a_new_session_forgets_it() {
        let session = blank();
        assert!(!session.layer_registered_by(0), "no helper is not a registration");
        assert!(!session.layer_registered_by(77));
        session.vk_layer_helper.store(77, Ordering::Release);
        assert!(session.layer_registered_by(77));
        assert!(!session.layer_registered_by(78), "another recorder helper's registration");
        session.begin_attempt(API_VULKAN, 0, false, false);
        assert!(session.layer_registered_by(77), "a new attempt keeps the registration");
        session.initialize();
        assert!(!session.layer_registered_by(77));
    }

    #[test]
    fn only_peebifys_own_layer_manifests_count_as_its_layer() {
        assert!(is_vk_layer_manifest(r"C:\Users\a\AppData\Roaming\Peebify\shaders\endfield\peebify-vk-layer.json"));
        assert!(is_vk_layer_manifest(r"D:\Data\PEEBIFY-VK-LAYER.JSON"), "Windows paths ignore case");
        assert!(is_vk_layer_manifest("D:/Data/peebify-vk-layer.json"));
        assert!(!is_vk_layer_manifest(r"C:\Program Files\Overlay\vk-layer.json"));
        assert!(!is_vk_layer_manifest(r"C:\peebify-vk-layer.json.bak"));
        assert!(!is_vk_layer_manifest(""));
    }

    #[cfg(windows)]
    #[test]
    fn the_sweep_removes_only_peebifys_layers_and_a_missing_key_is_nothing_to_do() {
        use windows_sys::Win32::System::Registry::{RegDeleteTreeW, RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
        let sub = format!(r"Software\PeebifyTestVkLayer{}", std::process::id());
        let ours = r"C:\Users\a\AppData\Roaming\Peebify\shaders\endfield\peebify-vk-layer.json";
        let other = r"C:\Program Files\Overlay\overlay-layer.json";
        assert_eq!(unregister_layers_in(HKEY_CURRENT_USER, &sub, &|_| true), Ok(0), "no key yet");
        assert_eq!(register_layer_in(HKEY_CURRENT_USER, &sub, ours), Ok(()));
        assert_eq!(register_layer_in(HKEY_CURRENT_USER, &sub, other), Ok(()));
        let present = |name: &str| {
            let (sub, name) = (crate::common::wide(&sub), crate::common::wide(name));
            let (mut data, mut size) = (u32::MAX, 4u32);
            let read = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    sub.as_ptr(),
                    name.as_ptr(),
                    RRF_RT_REG_DWORD,
                    core::ptr::null_mut(),
                    (&mut data as *mut u32).cast(),
                    &mut size,
                )
            };
            (read == 0).then_some(data)
        };
        assert_eq!(present(ours), Some(0), "registered as a layer that is on");
        assert_eq!(unregister_layers_in(HKEY_CURRENT_USER, &sub, &|_| true), Ok(1));
        assert_eq!(present(ours), None);
        assert_eq!(present(other), Some(0), "another program's layer stays");
        assert_eq!(unregister_layers_in(HKEY_CURRENT_USER, &sub, &|_| true), Ok(0), "a second sweep finds nothing");
        let made = crate::common::wide(&sub);
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, made.as_ptr()) };
    }

    #[cfg(windows)]
    #[test]
    fn a_sweep_leaves_a_layer_its_helper_still_holds_and_a_helper_removes_only_its_own() {
        use windows_sys::Win32::System::Registry::{RegDeleteTreeW, RegGetValueW, HKEY_CURRENT_USER, RRF_RT_ANY};
        let sub = format!(r"Software\PeebifyTestVkHold{}", std::process::id());
        let id = std::process::id();
        let endfield = format!(r"C:\Peebify Test {id}\shaders\endfield\peebify-vk-layer.json");
        let china = format!(r"C:\Peebify Test {id}\shaders\endfield-cn\peebify-vk-layer.json");
        let present = |name: &str| {
            let (sub, name) = (crate::common::wide(&sub), crate::common::wide(name));
            let (hive, none) = (HKEY_CURRENT_USER, core::ptr::null_mut());
            let read = unsafe {
                RegGetValueW(hive, sub.as_ptr(), name.as_ptr(), RRF_RT_ANY, none, none.cast(), none)
            };
            read == 0
        };
        let sweep = |sub: &str| unregister_layers_in(HKEY_CURRENT_USER, sub, &|name| !vk_layer_held(name));
        let hold = hold_vk_layer(&endfield).unwrap();
        assert!(vk_layer_held(&endfield) && !vk_layer_held(&china));
        assert!(vk_layer_held(&endfield.to_uppercase().replace('\\', "/")), "the same file, as Windows compares it");
        assert_eq!(register_layer_in(HKEY_CURRENT_USER, &sub, &endfield), Ok(()));
        assert_eq!(register_layer_in(HKEY_CURRENT_USER, &sub, &china), Ok(()));
        assert_eq!(sweep(&sub), Ok(1), "only the one no helper holds");
        assert!(present(&endfield) && !present(&china));
        assert_eq!(register_layer_in(HKEY_CURRENT_USER, &sub, &china), Ok(()));
        let own = |name: &str| same_manifest(name, &endfield);
        assert_eq!(unregister_layers_in(HKEY_CURRENT_USER, &sub, &own), Ok(1));
        assert!(!present(&endfield) && present(&china), "another game's registration stays");
        drop(hold);
        assert!(!vk_layer_held(&endfield), "the hold ends with its helper");
        let made = crate::common::wide(&sub);
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, made.as_ptr()) };
    }

    #[test]
    fn every_game_id_names_its_own_sections_and_nothing_else_does() {
        for id in ["genshin", "genshin-cn", "hi3-sea", "gf2_haoplay", "r1999-kr", &"x".repeat(GAME_ID_CAPACITY)] {
            assert!(valid_game_id(id), "{id}");
            assert_eq!(section_name(id), Some(format!(r"Local\Peebify.ShaderRecorder.v3.{id}")));
        }
        for id in ["", "a\\b", "a/b", "a.b", "pid.7", "a b", "zoë", &"x".repeat(GAME_ID_CAPACITY + 1)] {
            assert!(!valid_game_id(id) && section_name(id).is_none(), "{id:?}");
        }
        assert_eq!(lookup_name(4242), r"Local\Peebify.ShaderRecorder.v3.pid.4242");
        assert_ne!(section_name("pid").unwrap(), lookup_name(7), "a game called pid can't take a process lookup");
        let hold = layer_hold_name(r"C:\Data\peebify-vk-layer.json");
        assert!(hold.starts_with(LAYER_HOLD_PREFIX) && hold.len() == LAYER_HOLD_PREFIX.len() + 16);
        assert_eq!(hold, layer_hold_name("c:/data/PEEBIFY-VK-LAYER.JSON"));
        assert_ne!(hold, layer_hold_name(r"C:\Data2\peebify-vk-layer.json"));
    }

    #[test]
    fn a_lookup_names_its_game_only_once_it_is_whole() {
        let lookup: Box<Lookup> = Box::new(unsafe { core::mem::zeroed() });
        lookup.initialize();
        assert_eq!(lookup.game_id(), None);
        assert!(!lookup.point_at("a\\b"), "an id that can't name a section");
        assert_eq!(lookup.game_id(), None);
        assert!(lookup.point_at("endfield-cn"));
        assert_eq!(lookup.game_id().as_deref(), Some("endfield-cn"));
        assert!(lookup.point_at("bd2"));
        assert_eq!(lookup.game_id().as_deref(), Some("bd2"), "a shorter id isn't read with the old one's tail");
        lookup.len.store(200, Ordering::Relaxed);
        assert_eq!(lookup.game_id(), None, "a damaged length");
    }

    #[cfg(windows)]
    #[test]
    fn two_games_sections_sit_side_by_side_and_a_process_finds_its_own_through_its_lookup() {
        let id = std::process::id();
        let (first, second) = (format!("test-a-{id}"), format!("test-b-{id}"));
        let a = SessionView::create_for_user_named(&section_name(&first).unwrap()).unwrap();
        let b = SessionView::create_for_user_named(&section_name(&second).unwrap()).unwrap();
        assert!(a.created && b.created, "each game gets a section of its own");
        assert!(a.shared().publish(id, 1, r"C:\data\a\recording.pack"));
        assert!(b.shared().publish(id + 4, 2, r"C:\data\b\recording.pack"));
        b.shared().request_stop();
        assert_eq!(a.shared().game(), (id, 1));
        assert!(!a.shared().stop_requested(), "a stop for one game never reaches another");
        assert_eq!(b.shared().path().as_deref(), Some(r"C:\data\b\recording.pack"));

        assert_eq!(lookup_game(id), None, "no helper named a game for this process yet");
        let lookup = LookupView::create_for_user_named(&lookup_name(id)).unwrap();
        assert!(lookup.created && lookup.shared().point_at(&first));
        assert_eq!(lookup_game(id).as_deref(), Some(first.as_str()));
        let found = open_game_session(&lookup_game(id).unwrap()).unwrap();
        assert_eq!(found.shared().game().0, id, "the section it names is the one published for this process");
        assert_eq!(found.shared().path().as_deref(), Some(r"C:\data\a\recording.pack"));
        drop(lookup);
        assert_eq!(lookup_game(id), None, "the lookup goes with the helper that made it");
        assert!(open_game_session("not a game id").is_none());
    }
}
