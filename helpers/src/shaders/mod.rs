// ------------ Shader Pre-compilation Module ------------
// Shared code for the launcher, helpers and recorder: packs, DXBC, PE, root signatures, records and the session.
// Also memory, driver keys, adapter choice, mapped files and the walk for anti-cheat files in a game's folder.

use std::collections::BTreeSet;
#[cfg(windows)]
use std::collections::{HashMap, HashSet};
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
#[cfg(windows)]
use std::path::Path;
#[cfg(windows)]
use std::sync::mpsc::{Receiver, RecvTimeoutError};
#[cfg(windows)]
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;
#[cfg(windows)]
use std::time::Instant;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FileIdInfo, GetFileInformationByHandle, GetFileInformationByHandleEx, GetFileSizeEx,
    BY_HANDLE_FILE_INFORMATION, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
#[cfg(windows)]
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
    PAGE_READONLY, PAGE_READWRITE,
};

pub mod d3d12;
pub mod dxbc;
pub mod helper_log;
pub mod nvapi;
pub mod nvosc;
pub mod pack;
pub mod pe;
pub mod rootsig;
pub mod session;
pub mod vulkan;
pub mod warm_states;

// ------------ Mapped Files ------------
// A file opened with every share mode and mapped: the warm's states file, written in place, or a whole file Peebify
// wrote, read-only at its size when opened. Windows won't cut a mapped file; a rename over it leaves the view as is.
#[cfg(windows)]
pub(crate) struct Mapped {
    file: HANDLE,
    mapping: HANDLE,
    view: *mut u8,
    len: usize,
}

#[cfg(windows)]
unsafe impl Send for Mapped {}
#[cfg(windows)]
unsafe impl Sync for Mapped {}

#[cfg(windows)]
impl Mapped {
    // Opens and maps a file with every share mode, created afresh to write or checked to be the size given.
    pub(crate) fn open(path: &Path, write: bool, size: usize) -> Result<Mapped, u32> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(core::iter::once(0)).collect();
        let (access, disposition) = match write {
            true => (GENERIC_READ | GENERIC_WRITE, CREATE_ALWAYS),
            false => (GENERIC_READ, OPEN_EXISTING),
        };
        let file = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                core::ptr::null(),
                disposition,
                FILE_ATTRIBUTE_NORMAL,
                core::ptr::null_mut(),
            )
        };
        if file == INVALID_HANDLE_VALUE {
            return Err(unsafe { GetLastError() });
        }
        let mut mapped = Mapped { file, mapping: core::ptr::null_mut(), view: core::ptr::null_mut(), len: size };
        if !write {
            let mut length = 0i64;
            if unsafe { GetFileSizeEx(file, &mut length) } == 0 || length != size as i64 {
                return Err(0);
            }
        }
        let protect = if write { PAGE_READWRITE } else { PAGE_READONLY };
        let wide_size = size as u64;
        mapped.mapping = unsafe {
            CreateFileMappingW(
                file,
                core::ptr::null(),
                protect,
                (wide_size >> 32) as u32,
                wide_size as u32,
                core::ptr::null(),
            )
        };
        if mapped.mapping.is_null() {
            return Err(unsafe { GetLastError() });
        }
        let access = if write { FILE_MAP_WRITE } else { FILE_MAP_READ };
        let MEMORY_MAPPED_VIEW_ADDRESS { Value: view } = unsafe { MapViewOfFile(mapped.mapping, access, 0, 0, size) };
        if view.is_null() {
            return Err(unsafe { GetLastError() });
        }
        mapped.view = view.cast();
        Ok(mapped)
    }

    // Maps a whole existing file read-only at its current size, refusing an empty one.
    pub(crate) fn whole(path: &Path) -> Result<Mapped, u32> {
        let size = std::fs::metadata(path).map_err(|e| e.raw_os_error().unwrap_or(0) as u32)?.len();
        match usize::try_from(size) {
            Ok(size) if size > 0 => Mapped::open(path, false, size),
            _ => Err(0),
        }
    }

    // Gives the raw pointer to the start of the mapped view.
    pub(crate) fn view(&self) -> *mut u8 {
        self.view
    }

    // Gives the mapped view as a byte slice of the mapped length.
    pub(crate) fn bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.view, self.len) }
    }
}

#[cfg(windows)]
impl Drop for Mapped {
    // Unmaps the view and closes the mapping and file handles.
    fn drop(&mut self) {
        unsafe {
            if !self.view.is_null() {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view.cast() });
            }
            if !self.mapping.is_null() {
                CloseHandle(self.mapping);
            }
            CloseHandle(self.file);
        }
    }
}

// ------------ Memory ------------
// The PC's physical memory and how much of it is free, in bytes.

// Returns the PC's total and free physical memory in bytes, or none when Windows won't say.
#[cfg(windows)]
pub fn physical_memory() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX { dwLength: core::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some((status.ullTotalPhys, status.ullAvailPhys))
}

// ------------ Display Drivers ------------
// The display class's numbered driver keys, as paths under HKLM, whose MatchingDeviceId names a PCI vendor, and a text
// value read from a registry key.
#[cfg(windows)]
const DISPLAY_CLASS: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";

// Reads a text value from a registry key, giving none when it is missing or unreadable.
#[cfg(windows)]
pub fn registry_text(
    key: windows_sys::Win32::System::Registry::HKEY,
    sub: &str,
    value: &str,
    kind: windows_sys::Win32::System::Registry::REG_ROUTINE_FLAGS,
) -> Option<String> {
    use windows_sys::Win32::System::Registry::RegGetValueW;
    let (sub, value) = (crate::common::wide(sub), crate::common::wide(value));
    let mut size = 0u32;
    let read = |data: *mut core::ffi::c_void, size: &mut u32| unsafe {
        RegGetValueW(key, sub.as_ptr(), value.as_ptr(), kind, core::ptr::null_mut(), data, size)
    };
    if read(core::ptr::null_mut(), &mut size) != 0 {
        return None;
    }
    let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
    if read(buffer.as_mut_ptr().cast(), &mut size) != 0 {
        return None;
    }
    buffer.truncate(size as usize / 2);
    Some(String::from_utf16_lossy(&buffer))
}

// Lists the display class driver keys whose MatchingDeviceId names the given PCI vendor.
#[cfg(windows)]
pub fn display_driver_keys(vendor: u32) -> Vec<String> {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_SZ,
    };
    const NO_MORE_ITEMS: u32 = 259;
    let mut class: HKEY = core::ptr::null_mut();
    let path = crate::common::wide(DISPLAY_CLASS);
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, path.as_ptr(), 0, KEY_READ, &mut class) } != 0 {
        return Vec::new();
    }
    let tag = format!("VEN_{vendor:04X}");
    let mut keys = Vec::new();
    for index in 0.. {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        let code = unsafe {
            RegEnumKeyExW(
                class,
                index,
                name.as_mut_ptr(),
                &mut len,
                core::ptr::null(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )
        };
        if code == NO_MORE_ITEMS {
            break;
        }
        let sub = String::from_utf16_lossy(&name[..len as usize]);
        if code != 0 || sub.len() != 4 || !sub.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let matching = registry_text(class, &sub, "MatchingDeviceId", RRF_RT_REG_SZ);
        if matching.is_some_and(|id| id.to_ascii_uppercase().contains(&tag)) {
            keys.push(format!("{DISPLAY_CLASS}\\{sub}"));
        }
    }
    unsafe { RegCloseKey(class) };
    keys
}

// ------------ Adapter Choice ------------
// Software adapters never count. With nothing asked for, the most video memory wins, the first on a tie; the one asked
// for is found by LUID, or after a driver reload by its PCI ids, else none. The launcher follows its card the same way.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Candidate {
    pub luid: u64,
    pub ids: (u32, u32, u32),
    pub memory: usize,
    pub software: bool,
}

// Packs an adapter LUID's high and low parts into one number.
pub fn luid(high: i32, low: u32) -> u64 {
    ((high as u32 as u64) << 32) | low as u64
}

// Finds the hardware adapter with the most video memory among those kept, the first on a tie.
fn most_memory(candidates: &[Candidate], keep: impl Fn(&Candidate) -> bool) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (index, candidate) in candidates.iter().enumerate() {
        if candidate.software || !keep(candidate) {
            continue;
        }
        if best.is_none_or(|(_, most)| candidate.memory > most) {
            best = Some((index, candidate.memory));
        }
    }
    best.map(|(index, _)| index)
}

// Picks the hardware adapter with the most video memory, or none when there is no hardware one.
pub fn best_adapter(candidates: &[Candidate]) -> Option<usize> {
    most_memory(candidates, |_| true)
}

// Finds the adapter asked for by its LUID, then by its PCI ids, never swapping in another card.
pub fn wanted_adapter(candidates: &[Candidate], luid: u64, ids: Option<(u32, u32, u32)>) -> Option<usize> {
    most_memory(candidates, |c| c.luid == luid).or_else(|| most_memory(candidates, |c| Some(c.ids) == ids))
}

// ------------ Anti-Cheat Markers ------------
// Names are the same for every game, matched whole or by a prefix ending in '*', in any case.
// One walk per disk runs at a time, and an unreadable folder or a walk past its limits is unfinished.
pub const MARKER_WAIT: Duration = Duration::from_secs(60);
const WALK_DEPTH: usize = 24;
const WALK_LIMIT: usize = 400_000;
const MARKERS: [(&str, &str); 26] = [
    ("ace", "anticheatexpert"),
    ("ace", "ace-*"),
    ("ace", "sguard*"),
    ("hoyo", "mhyprot*"),
    ("hoyo", "mhypbase.dll"),
    ("hoyo", "hoyokprotect.sys"),
    ("netease", "nep2*"),
    ("pgameprotect", "pgameprotect*"),
    ("eac", "easyanticheat*"),
    ("eac", "start_protected_game.exe"),
    ("battleye", "battleye"),
    ("battleye", "beservice*"),
    ("battleye", "beclient*"),
    ("battleye", "bedaisy.sys"),
    ("gameguard", "gameguard"),
    ("gameguard", "gamemon*"),
    ("gameguard", "npgg*"),
    ("xigncode", "xigncode*"),
    ("xigncode", "x3.xem"),
    ("xigncode", "xhunter*"),
    ("hackshield", "hshield"),
    ("hackshield", "ehsvc.dll"),
    ("tencent", "tersafe*"),
    ("tencent", "tp3helper*"),
    ("vanguard", "vgk.sys"),
    ("anticheat", "anticheat*"),
];

// Tells which anti-cheat a file or folder name marks, matching in any case.
fn marker_of(name: &str) -> Option<&'static str> {
    let name = name.to_ascii_lowercase();
    MARKERS.iter().find_map(|(id, rule)| {
        let hit = match rule.strip_suffix('*') {
            Some(start) => name.starts_with(start),
            None => name == *rule,
        };
        hit.then_some(*id)
    })
}

#[derive(Debug, PartialEq)]
pub enum Walked {
    Pending,
    Finished(BTreeSet<String>),
    Unfinished,
}

// Reads a folder's volume serial and file id so a link to it is walked only once.
#[cfg(windows)]
fn folder_id(path: &Path) -> Option<(u64, u128)> {
    let folder = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let handle = folder.as_raw_handle() as HANDLE;
    let mut id = FILE_ID_INFO::default();
    let size = core::mem::size_of::<FILE_ID_INFO>() as u32;
    if unsafe { GetFileInformationByHandleEx(handle, FileIdInfo, (&mut id as *mut FILE_ID_INFO).cast(), size) } != 0 {
        return Some((id.VolumeSerialNumber, u128::from_le_bytes(id.FileId.Identifier)));
    }
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { core::mem::zeroed() };
    let read = unsafe { GetFileInformationByHandle(handle, &mut info) } != 0;
    let index = (u128::from(info.nFileIndexHigh) << 32) | u128::from(info.nFileIndexLow);
    read.then_some((u64::from(info.dwVolumeSerialNumber), index))
}

// Walks every name under a folder for anti-cheat markers, giving none when the walk could not finish.
#[cfg(windows)]
fn walk_markers(root: &Path, limit: usize) -> Option<BTreeSet<String>> {
    let mut found = BTreeSet::new();
    let mut read = HashSet::from([folder_id(root)?]);
    let mut pending = vec![(root.to_path_buf(), 0usize)];
    let mut seen = 0usize;
    while let Some((dir, depth)) = pending.pop() {
        for entry in std::fs::read_dir(&dir).ok()? {
            let entry = entry.ok()?;
            seen += 1;
            if seen > limit {
                return None;
            }
            if let Some(id) = marker_of(&entry.file_name().to_string_lossy()) {
                found.insert(id.to_string());
            }
            let kind = entry.file_type().ok()?;
            let folder = if kind.is_symlink() {
                let path = entry.path();
                std::fs::metadata(&path).ok()?.is_dir() && read.insert(folder_id(&path)?)
            } else {
                kind.is_dir()
            };
            if folder {
                if depth >= WALK_DEPTH {
                    return None;
                }
                pending.push((entry.path(), depth + 1));
            }
        }
    }
    Some(found)
}

#[cfg(windows)]
static DISKS: LazyLock<Mutex<HashMap<u64, Arc<Mutex<()>>>>> = LazyLock::new(Default::default);

// Walks a folder for markers while holding its disk's turn, so one walk per disk runs at a time.
#[cfg(windows)]
fn walk_alone(root: &Path) -> Option<BTreeSet<String>> {
    let (disk, _) = folder_id(root)?;
    let turn = Arc::clone(DISKS.lock().unwrap_or_else(PoisonError::into_inner).entry(disk).or_default());
    let _alone = turn.lock().unwrap_or_else(PoisonError::into_inner);
    walk_markers(root, WALK_LIMIT)
}

#[cfg(windows)]
pub struct MarkerWalk {
    done: Receiver<Option<BTreeSet<String>>>,
    until: Instant,
}

#[cfg(windows)]
impl MarkerWalk {
    // Starts a marker walk on its own thread with a deadline for its answer.
    pub fn start(root: &Path, wait: Duration) -> MarkerWalk {
        let (send, done) = std::sync::mpsc::channel();
        let root = root.to_path_buf();
        let _ = std::thread::Builder::new().name("peebify-marker-walk".to_string()).spawn(move || {
            let _ = send.send(walk_alone(&root));
        });
        MarkerWalk { done, until: Instant::now() + wait }
    }

    // Waits up to the time given for the walk, telling whether it is still pending, finished or unfinished.
    pub fn wait_for(&self, at_most: Duration) -> Walked {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Walked::Unfinished;
        }
        match self.done.recv_timeout(left.min(at_most)) {
            Ok(Some(found)) => Walked::Finished(found),
            Err(RecvTimeoutError::Timeout) if at_most < left => Walked::Pending,
            _ => Walked::Unfinished,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(luid: u64, device: u32, memory: usize, software: bool) -> Candidate {
        Candidate { luid, ids: (0x10de, device, 0x1431_196e), memory, software }
    }

    #[test]
    fn the_hardware_adapter_with_the_most_video_memory_is_chosen() {
        let candidates = [card(10, 1, 512, false), card(20, 2, 8192, true), card(30, 3, 4096, false), card(40, 4, 4096, false)];
        assert_eq!(best_adapter(&candidates), Some(2), "software skipped, most memory wins, the first of equals");
        assert_eq!(best_adapter(&[card(10, 1, 0, true)]), None);
        assert_eq!(best_adapter(&[]), None);
    }

    #[test]
    fn an_integrated_card_without_video_memory_is_chosen_alone_and_a_discrete_card_beside_it_wins() {
        let igpu = |luid, memory| Candidate { luid, ids: (0x8086, 0xe20b, 0), memory, software: false };
        assert_eq!(best_adapter(&[igpu(5, 0)]), Some(0), "it shares system memory, so DXGI reports none of its own");
        assert_eq!(best_adapter(&[igpu(5, 0), card(10, 1, 8 << 30, false)]), Some(1));
        assert_eq!(best_adapter(&[card(10, 1, 8 << 30, false), igpu(5, 128 << 20)]), Some(0));
        assert_eq!(best_adapter(&[card(20, 2, 8 << 30, true), igpu(5, 0)]), Some(1), "over a software adapter");
        assert_eq!(wanted_adapter(&[card(10, 1, 8 << 30, false), igpu(5, 0)], 5, None), Some(1), "asked for by its LUID");
    }

    #[test]
    fn the_adapter_asked_for_is_found_by_its_luid_then_by_its_ids_and_never_replaced_by_another() {
        let candidates = [card(10, 1, 512, false), card(20, 2, 8192, true), card(30, 3, 4096, false)];
        let ids = |vendor, device, subsystem| Some((vendor, device, subsystem));
        let board = 0x1431_196e;
        assert_eq!(wanted_adapter(&candidates, 10, ids(0x10de, 1, board)), Some(0), "the adapter asked for wins with less memory");
        assert_eq!(wanted_adapter(&candidates, 20, ids(0x10de, 2, board)), None, "a software adapter is never chosen");
        assert_eq!(wanted_adapter(&candidates, 99, ids(0x10de, 3, board)), Some(2), "a driver reload gave it a new LUID");
        assert_eq!(wanted_adapter(&candidates, 99, ids(0x1002, 3, board)), None, "another vendor's card isn't it");
        assert_eq!(wanted_adapter(&candidates, 99, ids(0x10de, 3, 0x1111_196e)), None, "another board of the model isn't it");
        assert_eq!(wanted_adapter(&candidates, 99, None), None, "a card that is gone isn't swapped for the biggest one");
    }

    #[test]
    fn a_luid_packs_its_high_part_above_its_low_part() {
        assert_eq!(luid(0, 0x1234), 0x1234);
        assert_eq!(luid(1, 0xffff_ffff), 0x1_ffff_ffff);
        assert_eq!(luid(-1, 7), ((-1i32 as u64) << 32) | 7, "a negative high part packs as it always did");
        assert_eq!(luid(-1, 7), 0xffff_ffff_0000_0007);
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-markers-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn junction(link: &Path, target: &Path) -> bool {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|out| out.status.success())
    }

    #[test]
    fn markers_are_matched_by_whole_name_or_prefix_in_any_case() {
        for (_, rule) in MARKERS {
            let name = rule.replace('*', "x.log");
            assert!(marker_of(&name).is_some(), "{name}");
        }
        assert_eq!(marker_of("AntiCheatExpert"), Some("ace"));
        assert_eq!(marker_of("ACE-CORE.sys2"), Some("ace"));
        assert_eq!(marker_of("HoYoKProtect.sys"), Some("hoyo"));
        assert_eq!(marker_of("NEP2.dll"), Some("netease"));
        assert_eq!(marker_of("PGameProtectDriver_X64.sys"), Some("pgameprotect"));
        assert_eq!(marker_of("EasyAntiCheat_EOS_Setup.exe"), Some("eac"));
        assert_eq!(marker_of("UnityPlayer.dll"), None);
        assert_eq!(marker_of("race-track.dll"), None);
    }

    #[test]
    fn the_walk_finds_markers_anywhere_and_an_unfinished_walk_says_so() {
        let root = scratch("walk");
        let exe = root.join("Client").join("Binaries").join("Win64");
        put(&exe.join("Client-Win64-Shipping.exe"), b"exe");
        assert_eq!(walk_markers(&root, WALK_LIMIT), Some(BTreeSet::new()));
        put(&exe.join("ThirdParty").join("AntiCheatExpert").join("ACE-Base64.dll"), b"ace");
        put(&root.join("mhypbase.dll"), b"hoyo");
        let found = walk_markers(&root, WALK_LIMIT).unwrap();
        assert_eq!(found.into_iter().collect::<Vec<_>>(), ["ace", "hoyo"]);
        assert!(walk_markers(&root, 3).is_none(), "a walk past its size is not finished");
        assert!(walk_markers(&root.join("missing"), WALK_LIMIT).is_none());
        assert_eq!(MarkerWalk::start(&root, Duration::ZERO).wait_for(MARKER_WAIT), Walked::Unfinished, "no time left");
        let walked = MarkerWalk::start(&root, MARKER_WAIT).wait_for(MARKER_WAIT);
        assert_eq!(walked, Walked::Finished(["ace", "hoyo"].map(String::from).into()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn folder_links_are_followed_once_and_one_that_leads_nowhere_leaves_the_walk_unfinished() {
        let (root, elsewhere) = (scratch("links"), scratch("links-elsewhere"));
        put(&root.join("Game.exe"), b"exe");
        put(&elsewhere.join("Plugins").join("mhypbase.dll"), b"hoyo");
        if !junction(&root.join("Moved"), &elsewhere) {
            return;
        }
        assert!(junction(&root.join("Moved").join("Plugins").join("up"), &root));
        assert!(junction(&root.join("Self"), &root));
        assert_eq!(walk_markers(&root, WALK_LIMIT).unwrap().into_iter().collect::<Vec<_>>(), ["hoyo"]);
        let gone = root.join("gone");
        std::fs::create_dir_all(&gone).unwrap();
        assert!(junction(&root.join("Broken"), &gone));
        std::fs::remove_dir(&gone).unwrap();
        assert!(walk_markers(&root, WALK_LIMIT).is_none(), "a link to a folder that is gone");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&elsewhere);
    }
}
