// ------------ File System Helpers ------------
// Shared disk helpers: bundled resources, write probes, path checks, the JSON stores and disk space.
// Also dotted version strings, INI files, the native file pickers and which local files the interface may open.

use std::path::{Path, PathBuf};

pub use peebify_transfer::fsx::{
    checksum_file, checksum_matches, classify, explain_disk_full, fat_limit_message, finalize_replace, fmt_io,
    is_access_denied, md5_file, md5_hex, not_writable_message, ready_for_write, replace_retrying, retry_while_locked,
    safe_join, tmp_sibling, write_all_at, write_atomic, FailureKind, CANCELLED_MSG, CRC32_PREFIX, CRC64_PREFIX,
};

// Tells whether an error message means the disk is full.
pub fn is_disk_full(message: &str) -> bool {
    message.starts_with("Not enough disk space") || classify(message) == FailureKind::DiskFull
}

// Visits every file under a folder with its size and returns false if cancelled partway.
pub fn walk_files(
    dir: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    mut visit: impl FnMut(&Path, u64),
) -> bool {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(next) = stack.pop() {
        if cancel.load(std::sync::atomic::Ordering::SeqCst) {
            return false;
        }
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            match entry.file_type() {
                Ok(t) if t.is_dir() => stack.push(entry.path()),
                Ok(t) if t.is_file() => {
                    visit(&entry.path(), entry.metadata().map(|m| m.len()).unwrap_or(0));
                }
                _ => {}
            }
        }
    }
    true
}

// Adds up the bytes of every file under a folder, or None when cancelled.
pub fn folder_bytes(dir: &Path, cancel: &std::sync::atomic::AtomicBool) -> Option<u64> {
    let mut total = 0u64;
    walk_files(dir, cancel, |_, len| total = total.saturating_add(len)).then_some(total)
}

// Returns the total bytes of every file under a folder, zero when it cannot be read.
pub fn directory_size(dir: &Path) -> u64 {
    folder_bytes(dir, &std::sync::atomic::AtomicBool::new(false)).unwrap_or(0)
}

// Finds a bundled resource file beside the launcher, also checking the build folders in debug builds.
pub fn resource(name: &str) -> Option<PathBuf> {
    if let Some(resource_dir) = super::host::resource_dir() {
        for candidate in [
            resource_dir.join("resources").join(name),
            resource_dir.join(name),
        ] {
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    if cfg!(debug_assertions) {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        for candidate in [
            root.join("resources").join(name),
            root.join("..").join("target").join("release").join(name),
            root.join("..").join("target").join("debug").join(name),
        ] {
            if candidate.exists() {
                log::info!(
                    "resolved {name} to {} (modified {:?})",
                    candidate.display(),
                    std::fs::metadata(&candidate)
                        .and_then(|m| m.modified())
                        .ok()
                );
                return Some(candidate);
            }
        }
    }
    None
}

// Turns a relative path into the lowercase forward-slash key used in manifests.
pub fn manifest_key(rel: &str) -> String {
    rel.replace('\\', "/")
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>()
        .join("/")
        .to_lowercase()
}

const WRITE_PROBE_NAME: &str = ".peebify-write-test";

// Creates the folder and proves it is writable by writing and removing an empty file.
pub fn probe_writable(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let probe = dir.join(WRITE_PROBE_NAME);
    std::fs::write(&probe, b"")?;
    std::fs::remove_file(&probe)
}

// Tells whether Windows refuses a new file in an existing folder, leaving no file behind.
pub fn dir_denies_writes(dir: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;

    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!("{WRITE_PROBE_NAME}-{}", uuid::Uuid::new_v4().simple()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true).custom_flags(0x0400_0000);
    match options.open(&probe) {
        Ok(file) => {
            drop(file);
            false
        }
        Err(e) => is_access_denied(&e),
    }
}

// Lists every file under a folder with its size, without following linked folders.
pub fn list_files(dir: &Path) -> Vec<(PathBuf, u64)> {
    fn walk(dir: &Path, files: &mut Vec<(PathBuf, u64)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            log::warn!("Cannot read {}", dir.display());
            return;
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let is_dir = entry
                .file_type()
                .map(|t| t.is_dir() && !t.is_symlink())
                .unwrap_or(false);
            if is_dir {
                walk(&entry.path(), files);
            } else {
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                files.push((entry.path(), size));
            }
        }
    }
    let mut files = Vec::new();
    walk(dir, &mut files);
    files
}

// Finds the first symbolic link or junction under a folder, or None when there is none.
pub fn find_link(dir: &Path) -> Option<PathBuf> {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(current) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                return Some(path);
            }
            if meta.is_dir() {
                pending.push(path);
            }
        }
    }
    None
}

// Makes a name safe as a Windows folder name, returning an empty string when nothing is left.
pub fn sanitize_folder_name(name: &str) -> String {
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];

    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']).trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let capped: String = trimmed.chars().take(120).collect();
    let stem = capped.split('.').next().unwrap_or(&capped).to_uppercase();
    if RESERVED.contains(&stem.as_str()) {
        return format!("{capped}_");
    }
    capped
}

// Returns the path as text without the long-path prefix Windows adds.
pub fn plain_path(path: &Path) -> String {
    let text = path.to_string_lossy().to_string();
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
    }
}

// Returns a timestamped sibling path to set a damaged file aside under.
pub fn corrupt_sibling(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.corrupt-{}", path.display(), chrono::Utc::now().timestamp_millis()))
}

// Reads a JSON store, setting a damaged file aside and starting empty rather than failing.
pub fn read_json_store(path: &Path) -> Result<Option<serde_json::Value>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(unfinished_save(path)),
        Err(e) => return Err(fmt_io(&format!("Could not read {}", path.display()), &e)),
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => Ok(Some(value)),
        Err(e) => {
            let aside = corrupt_sibling(path);
            match std::fs::rename(path, &aside) {
                Ok(()) => log::warn!(
                    "{} could not be parsed ({e}), so it was set aside as {} and starts empty",
                    path.display(),
                    aside.display()
                ),
                Err(re) => log::warn!(
                    "{} could not be parsed ({e}) and could not be set aside ({re}), so it starts empty",
                    path.display()
                ),
            }
            Ok(None)
        }
    }
}

static KEPT_STORES: parking_lot::Mutex<Vec<PathBuf>> = parking_lot::Mutex::new(Vec::new());

// Returns the path of a store's last good copy.
fn bak_sibling(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.bak", path.display()))
}

// Returns the newest readable copy of a store from its unfinished save or its last good copy.
fn newest_copy(path: &Path) -> Option<(serde_json::Value, Vec<u8>)> {
    [tmp_sibling(path), bak_sibling(path)]
        .into_iter()
        .filter_map(|copy| {
            let bytes = std::fs::read(&copy).ok()?;
            let value = serde_json::from_slice(&bytes).ok()?;
            Some((std::fs::metadata(&copy).and_then(|m| m.modified()).ok(), value, bytes))
        })
        .max_by_key(|(modified, ..)| *modified)
        .map(|(_, value, bytes)| (value, bytes))
}

// Writes a store's last good copy once per run, skipping the write when it already matches.
fn keep_backup_once(path: &Path, bytes: &[u8]) {
    {
        let mut kept = KEPT_STORES.lock();
        if kept.iter().any(|p| p == path) {
            return;
        }
        kept.push(path.to_path_buf());
    }
    let bak = bak_sibling(path);
    if std::fs::read(&bak).is_ok_and(|held| held == bytes) {
        return;
    }
    if let Err(e) = write_atomic(&bak, bytes) {
        log::warn!("Could not keep a last good copy of {}: {e}", path.display());
    }
}

// Writes a kept copy back in place of the store, logging when that fails.
fn put_back(path: &Path, bytes: &[u8]) {
    if let Err(e) = write_atomic(path, bytes) {
        log::warn!("Could not put {} back from its copy: {e}", path.display());
    }
}

// Reads a JSON store that keeps a last good copy, falling back to it when the file is gone or damaged.
pub fn read_kept_json_store(path: &Path) -> Result<Option<serde_json::Value>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(value) = unfinished_save(path) {
                return Ok(Some(value));
            }
            let bak = std::fs::read(bak_sibling(path)).unwrap_or_default();
            let Ok(value) = serde_json::from_slice(&bak) else {
                return Ok(None);
            };
            log::warn!("{} is missing, so its last good copy was used", path.display());
            put_back(path, &bak);
            return Ok(Some(value));
        }
        Err(e) => return Err(fmt_io(&format!("Could not read {}", path.display()), &e)),
    };
    match serde_json::from_slice(&bytes) {
        Ok(value) => {
            keep_backup_once(path, &bytes);
            Ok(Some(value))
        }
        Err(e) => {
            let aside = corrupt_sibling(path);
            let moved = match std::fs::rename(path, &aside) {
                Ok(()) => format!("set aside as {}", aside.display()),
                Err(re) => format!("could not be set aside ({re})"),
            };
            let Some((value, copy)) = newest_copy(path) else {
                log::warn!("{} could not be parsed ({e}) and was {moved}, so it starts empty", path.display());
                return Ok(None);
            };
            log::warn!("{} could not be parsed ({e}) and was {moved}, so its last good copy was used", path.display());
            put_back(path, &copy);
            Ok(Some(value))
        }
    }
}

// Reads the copy an unfinished save left behind, or None when there is no usable one.
fn unfinished_save(path: &Path) -> Option<serde_json::Value> {
    let tmp = tmp_sibling(path);
    let bytes = std::fs::read(&tmp).ok()?;
    let value = serde_json::from_slice(&bytes).ok()?;
    log::warn!(
        "{} is missing, so the copy an unfinished save left in {} was used",
        path.display(),
        tmp.display()
    );
    Some(value)
}

// ------------ Version Strings ------------
// Game versions are dotted strings that are not always semver ("2.4.0", "1.0.12.3", "1.2.0b").

// Splits a dotted version into numbers, keeping parts that are not numbers as lowercase text.
fn version_parts(version: &str) -> Vec<Result<i64, String>> {
    version
        .trim()
        .split('.')
        .map(|part| part.parse::<i64>().map_err(|_| part.to_lowercase()))
        .collect()
}

// Tells whether the remote version is newer, treating an empty version as never newer.
pub fn is_version_newer(remote: &str, local: &str) -> bool {
    if remote.is_empty() || local.is_empty() {
        return false;
    }
    let (remote, local) = (version_parts(remote), version_parts(local));
    let number = |parts: &[Result<i64, String>], i: usize| match parts.get(i) {
        Some(Ok(n)) => *n,
        _ => 0,
    };
    (0..remote.len().max(local.len()))
        .map(|i| number(&remote, i).cmp(&number(&local, i)))
        .find(|order| order.is_ne())
        .is_some_and(|order| order.is_gt())
}

// Reads a version given as a string or a number, or None when it is empty or missing.
pub fn json_version(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

// Tells whether two versions are equal, treating missing trailing parts as zero.
pub fn same_version(a: &str, b: &str) -> bool {
    let (a, b) = (version_parts(a), version_parts(b));
    let zero = Ok(0i64);
    (0..a.len().max(b.len())).all(|i| a.get(i).unwrap_or(&zero) == b.get(i).unwrap_or(&zero))
}

// ------------ INI Files ------------

// Splits an INI line into its trimmed key and value, skipping comment lines.
pub fn ini_key_value(line: &str) -> Option<(&str, &str)> {
    let trimmed = line.trim();
    if trimmed.starts_with(';') || trimmed.starts_with('#') {
        return None;
    }
    let (k, v) = trimmed.split_once('=')?;
    Some((k.trim(), v.trim()))
}

// Walks an INI text, yielding each key and value with the section it sits in.
pub fn ini_entries(text: &str) -> impl Iterator<Item = (&str, &str, &str)> {
    let mut section = "";
    text.lines().filter_map(move |line| {
        let trimmed = line.trim();
        if let Some(name) = trimmed.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.trim();
            return None;
        }
        let (key, value) = ini_key_value(trimmed)?;
        Some((section, key, value))
    })
}

// Finds a value in an INI text by section and key, ignoring case.
pub fn ini_value(text: &str, section: &str, key: &str) -> Option<String> {
    ini_entries(text)
        .find(|(s, k, _)| s.eq_ignore_ascii_case(section) && k.eq_ignore_ascii_case(key))
        .map(|(_, _, v)| v.to_string())
}

// ------------ Disk Space and Folder Access ------------
// Free space on the drive under a path, a write probe that leaves nothing behind, and folders only this account can change.

// Returns the drive root of a path, such as C:\, or None when it has none.
pub fn drive_root(path: &str) -> Option<String> {
    if path.is_empty() {
        return None;
    }
    let mut components = Path::new(path).components();
    match components.next() {
        Some(std::path::Component::Prefix(prefix)) => {
            Some(format!("{}\\", prefix.as_os_str().to_string_lossy()))
        }
        _ => None,
    }
}

// Returns the closest folder on the path that exists, or None when none does.
pub fn nearest_existing_dir(path: &Path) -> Option<&Path> {
    path.ancestors()
        .find(|p| !p.as_os_str().is_empty() && p.is_dir())
}

// Returns the closest existing folder as text ending in a backslash, ready for a disk space query.
pub fn existing_probe_dir(path: &Path) -> Option<String> {
    let text = nearest_existing_dir(path)?.to_string_lossy();
    Some(if text.ends_with('\\') || text.ends_with('/') {
        text.into_owned()
    } else {
        format!("{text}\\")
    })
}

// Returns the free and total bytes of the drive a path is on, even when the path does not exist yet.
pub fn disk_space_for(path: &Path) -> Option<(u64, u64)> {
    let probe = existing_probe_dir(path)?;
    disk_free_total(&probe).ok()
}

// Removes the empty folders above a path, stopping at the root or the first folder that is not empty.
pub fn remove_empty_parents(path: &Path, root: &Path) {
    let mut parent = path.parent();
    while let Some(folder) = parent {
        if folder == root || std::fs::remove_dir(folder).is_err() {
            break;
        }
        parent = folder.parent();
    }
}

// Returns the free bytes on the drive a path is on, or None when unknown.
pub fn free_bytes_for(path: &Path) -> Option<u64> {
    disk_space_for(path).map(|(free, _)| free)
}

// Returns the free bytes available to this account and the total bytes of a drive.
pub fn disk_free_total(root: &str) -> Result<(u64, u64), String> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide = peebify_helpers::common::wide(root);
    let mut free_available: u64 = 0;
    let mut total: u64 = 0;
    let mut total_free: u64 = 0;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_available,
            &mut total,
            &mut total_free,
        )
    };
    if ok == 0 {
        return Err(format!("GetDiskFreeSpaceExW failed for {root}"));
    }
    Ok((free_available, total))
}

// Checks that a folder could be written to, probing its closest existing parent without leaving anything.
pub fn preview_writable(dir: &Path) -> Result<(), String> {
    let Some(existing) = nearest_existing_dir(dir) else {
        return Err(format!("{} is not reachable.", dir.display()));
    };
    if existing == dir {
        return if dir_denies_writes(dir) {
            Err(format!("Access is denied to {}.", dir.display()))
        } else {
            Ok(())
        };
    }
    let probe = existing.join(format!(
        ".peebify-folder-test-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir(&probe).map_err(|e| e.to_string())?;
    if let Err(e) = std::fs::remove_dir(&probe) {
        log::warn!("Could not remove the write probe {}: {e}", probe.display());
    }
    Ok(())
}

// Creates a folder only this account, SYSTEM and administrators can change, returning false if it exists.
pub fn create_restricted_dir(dir: &Path) -> Result<bool, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, HANDLE};
    use windows_sys::Win32::Security::{
        AddAccessAllowedAceEx, CreateWellKnownSid, GetLengthSid, GetTokenInformation,
        InitializeAcl, InitializeSecurityDescriptor, SetSecurityDescriptorControl,
        SetSecurityDescriptorDacl, TokenUser, WinAuthenticatedUserSid,
        WinBuiltinAdministratorsSid, WinLocalSystemSid, ACL, ACL_REVISION,
        CONTAINER_INHERIT_ACE, OBJECT_INHERIT_ACE, PSID, SECURITY_ATTRIBUTES,
        SECURITY_DESCRIPTOR, SECURITY_MAX_SID_SIZE, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER,
        WELL_KNOWN_SID_TYPE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateDirectoryW, FILE_ALL_ACCESS, FILE_GENERIC_EXECUTE, FILE_GENERIC_READ,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    const SECURITY_DESCRIPTOR_REVISION: u32 = 1;
    let failed = |what: &str| format!("{what} failed: {}", std::io::Error::last_os_error());

    let mut token: HANDLE = std::ptr::null_mut();
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(failed("OpenProcessToken"));
    }
    let mut user_buf = vec![0u64; 64];
    let mut needed = 0u32;
    let read = unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            user_buf.as_mut_ptr().cast(),
            (user_buf.len() * std::mem::size_of::<u64>()) as u32,
            &mut needed,
        )
    };
    let read_error = (read == 0).then(|| failed("GetTokenInformation"));
    unsafe { CloseHandle(token) };
    if let Some(e) = read_error {
        return Err(e);
    }
    let user_sid: PSID = unsafe { (*(user_buf.as_ptr() as *const TOKEN_USER)).User.Sid };

    let well_known = |kind: WELL_KNOWN_SID_TYPE| -> Result<Vec<u8>, String> {
        let mut sid = vec![0u8; SECURITY_MAX_SID_SIZE as usize];
        let mut size = SECURITY_MAX_SID_SIZE;
        let ok = unsafe {
            CreateWellKnownSid(kind, std::ptr::null_mut(), sid.as_mut_ptr().cast(), &mut size)
        };
        if ok == 0 {
            return Err(failed("CreateWellKnownSid"));
        }
        Ok(sid)
    };
    let mut system = well_known(WinLocalSystemSid)?;
    let mut admins = well_known(WinBuiltinAdministratorsSid)?;
    let mut everyone_signed_in = well_known(WinAuthenticatedUserSid)?;
    let entries: [(PSID, u32); 4] = [
        (user_sid, FILE_ALL_ACCESS),
        (system.as_mut_ptr().cast(), FILE_ALL_ACCESS),
        (admins.as_mut_ptr().cast(), FILE_ALL_ACCESS),
        (
            everyone_signed_in.as_mut_ptr().cast(),
            FILE_GENERIC_READ | FILE_GENERIC_EXECUTE,
        ),
    ];

    let acl_len = std::mem::size_of::<ACL>() as u32
        + entries
            .iter()
            .map(|(sid, _)| 8 + unsafe { GetLengthSid(*sid) })
            .sum::<u32>();
    let mut acl_buf = vec![0u32; (acl_len as usize).div_ceil(4)];
    let acl = acl_buf.as_mut_ptr() as *mut ACL;
    if unsafe { InitializeAcl(acl, acl_len, ACL_REVISION) } == 0 {
        return Err(failed("InitializeAcl"));
    }
    for (sid, mask) in entries {
        let ok = unsafe {
            AddAccessAllowedAceEx(
                acl,
                ACL_REVISION,
                OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
                mask,
                sid,
            )
        };
        if ok == 0 {
            return Err(failed("AddAccessAllowedAceEx"));
        }
    }

    let mut descriptor: SECURITY_DESCRIPTOR = unsafe { std::mem::zeroed() };
    let descriptor_ptr = (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast();
    if unsafe { InitializeSecurityDescriptor(descriptor_ptr, SECURITY_DESCRIPTOR_REVISION) } == 0 {
        return Err(failed("InitializeSecurityDescriptor"));
    }
    if unsafe { SetSecurityDescriptorDacl(descriptor_ptr, 1, acl, 0) } == 0 {
        return Err(failed("SetSecurityDescriptorDacl"));
    }
    if unsafe {
        SetSecurityDescriptorControl(descriptor_ptr, SE_DACL_PROTECTED, SE_DACL_PROTECTED)
    } == 0
    {
        return Err(failed("SetSecurityDescriptorControl"));
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor_ptr,
        bInheritHandle: 0,
    };
    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    if unsafe { CreateDirectoryW(wide.as_ptr(), &attributes) } == 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) {
            return Ok(false);
        }
        return Err(format!("CreateDirectoryW failed: {error}"));
    }
    Ok(true)
}

// Turns a path into lowercase with backslashes and no trailing slash, for comparing paths.
pub fn normalize_path(path: &str) -> String {
    path.replace('/', "\\").trim_end_matches('\\').to_lowercase()
}

// Tells whether two paths name the same place, ignoring case and slash style.
pub fn same_path(a: &str, b: &str) -> bool {
    normalize_path(a) == normalize_path(b)
}

// Tells whether a path is the parent folder itself or somewhere inside it.
pub fn is_same_or_inside(child: &str, parent: &str) -> bool {
    let (child, parent) = (normalize_path(child), normalize_path(parent));
    !parent.is_empty() && (child == parent || child.starts_with(&format!("{parent}\\")))
}

// Creates the shared root with restricted access when the install path is inside it, telling if it did.
pub fn create_shared_root_for(install_path: &Path, shared_root: &Path) -> bool {
    let root = shared_root.to_string_lossy();
    if !install_path
        .ancestors()
        .any(|dir| same_path(&dir.to_string_lossy(), &root))
    {
        return false;
    }
    match create_restricted_dir(shared_root) {
        Ok(true) => {
            log::info!(
                "Created {} writable by this account only.",
                shared_root.display()
            );
            true
        }
        Ok(false) => false,
        Err(e) => {
            log::warn!(
                "Could not create {} with restricted access: {e}",
                shared_root.display()
            );
            false
        }
    }
}

#[cfg(test)]
pub(crate) struct TempDir(pub(crate) PathBuf);

#[cfg(test)]
impl TempDir {
    // Creates an empty temporary folder named after the tag, the process and the thread.
    pub(crate) fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "peebify-test-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    // Returns the temporary folder's path.
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }

    // Writes a file at a relative path inside the temporary folder, creating its folders.
    pub(crate) fn write(&self, rel: &str, bytes: &[u8]) -> PathBuf {
        let path = safe_join(&self.0, rel).unwrap();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

#[cfg(test)]
impl Drop for TempDir {
    // Removes the temporary folder and everything in it.
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

// ------------ Native Dialogs ------------
// File and folder pickers, plus opening a folder or a web link with Windows. A picker asked for by the drawer is
// owned by the drawer's own window; every other one by the main window while it is shown.
pub mod dialog {
    use std::num::NonZeroIsize;
    use std::path::Path;

    use crate::backend::overlay::windows::{drawer_hwnd, DRAWER_LABEL};
    use super::super::window::{parent_dialog, shown_main};

    // Makes the dialog owned by the drawer's window or the shown main window.
    fn parented(owner: &str, dialog: rfd::AsyncFileDialog) -> rfd::AsyncFileDialog {
        let hwnd = if owner == DRAWER_LABEL { drawer_hwnd().and_then(NonZeroIsize::new) } else { shown_main() };
        parent_dialog(hwnd, dialog)
    }

    #[derive(Default)]
    pub struct Pick {
        pub title: String,
        pub default_path: Option<String>,
        pub filters: &'static [(&'static str, &'static [&'static str])],
        pub owner: &'static str,
    }

    #[derive(Clone, Copy)]
    enum Kind {
        Folder,
        File,
        Files,
    }

    // Shows a folder or file picker and returns the paths chosen, empty when cancelled.
    async fn pick(p: Pick, kind: Kind) -> Result<Vec<String>, String> {
        let builder = super::super::host::spawn_blocking(move || {
            let mut builder = rfd::AsyncFileDialog::new().set_can_create_directories(true);
            builder = parented(p.owner, builder);
            if !p.title.is_empty() {
                builder = builder.set_title(&p.title);
            }
            if let Some(dp) = p.default_path.as_deref().filter(|s| !s.is_empty()) {
                builder = builder.set_directory(dp);
            }
            for (name, extensions) in p.filters {
                builder = builder.add_filter(*name, extensions);
            }
            builder
        })
        .await
        .map_err(|e| e.to_string())?;
        let picked = match kind {
            Kind::Folder => builder.pick_folder().await.map(|f| vec![f]),
            Kind::File => builder.pick_file().await.map(|f| vec![f]),
            Kind::Files => builder.pick_files().await,
        };
        Ok(picked.unwrap_or_default().into_iter().map(|f| f.path().display().to_string()).collect())
    }

    // Shows a folder picker and returns the folder chosen, or None when cancelled.
    pub async fn pick_folder(p: Pick) -> Result<Option<String>, String> {
        Ok(pick(p, Kind::Folder).await?.pop())
    }

    // Shows a file picker and returns the file chosen, or None when cancelled.
    pub async fn pick_file(p: Pick) -> Result<Option<String>, String> {
        Ok(pick(p, Kind::File).await?.pop())
    }

    // Shows a picker for several files and returns the files chosen.
    pub async fn pick_files(p: Pick) -> Result<Vec<String>, String> {
        pick(p, Kind::Files).await
    }

    // Opens an existing folder in Explorer, refusing anything that is not a folder.
    pub fn open_folder(path: &Path) -> Result<(), String> {
        let resolved = std::fs::canonicalize(path)
            .map_err(|_| format!("Folder not found: {}", path.display()))?;
        if !resolved.is_dir() {
            return Err("Only folders can be opened.".to_string());
        }
        open::that_detached(super::plain_path(&resolved)).map_err(|e| e.to_string())
    }

    // Opens a web link in the default browser, refusing anything but http and https with a host.
    pub fn open_url(raw: &str) -> Result<(), String> {
        let url = url::Url::parse(raw.trim()).map_err(|_| "Invalid URL.".to_string())?;
        match url.scheme() {
            "http" | "https" => {}
            other => return Err(format!("Refusing to open a {other}: link.")),
        }
        if url.host_str().is_none_or(str::is_empty) {
            return Err("Refusing to open a URL with no host.".to_string());
        }
        open::that_detached(url.to_string()).map_err(|e| e.to_string())
    }
}

// ------------ Files the Interface May Open ------------
// Local images and videos the interface shows: an absolute path that is no drive root, and none of the launcher's own
// private files (config, caches, logs, the mod library, the downloaded updates, the interface state), however spelt.
const PRIVATE_FILES: [&str; 4] = [
    "launcher-config.json",
    "api-config-cache.json",
    r"mods\library.json",
    super::tray::FILE_NAME,
];
const PRIVATE_FOLDERS: [&str; 3] = ["logs", "manifest-cache", "updates"];

// Tells whether the interface may show a local file, refusing the launcher's own private files.
pub fn ui_may_open(path: &Path) -> bool {
    let data = crate::backend::user_data_dir_before_setup();
    may_open_in(path, data.as_deref())
}

// Tells whether a path may be opened, refusing private files and folders under the given data folder.
fn may_open_in(path: &Path, data: Option<&Path>) -> bool {
    if !openable_shape(path) {
        return false;
    }
    let asked = spellings(path);
    !data.map(spellings).unwrap_or_default().iter().any(|root| {
        asked.iter().any(|path| {
            PRIVATE_FILES.iter().any(|name| {
                let file = format!("{root}\\{name}");
                *path == file || path.starts_with(&format!("{file}."))
            }) || PRIVATE_FOLDERS.iter().any(|folder| is_same_or_inside(path, &format!("{root}\\{folder}")))
        })
    })
}

// Tells whether a path is absolute, not a drive root and free of dot parts and stream names.
fn openable_shape(path: &Path) -> bool {
    use std::path::Component;

    path.is_absolute()
        && path.parent().is_some()
        && path.components().all(|part| match part {
            Component::Prefix(_) | Component::RootDir => true,
            Component::Normal(name) => !name.to_string_lossy().contains(':'),
            Component::CurDir | Component::ParentDir => false,
        })
}

// Returns the normalized spellings of a path, both as given and as resolved on disk.
fn spellings(path: &Path) -> Vec<String> {
    let mut spellings = vec![normalize_path(&plain_path(path))];
    if let Ok(real) = std::fs::canonicalize(path) {
        let real = normalize_path(&plain_path(&real));
        if !spellings.contains(&real) {
            spellings.push(real);
        }
    }
    spellings
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ File System Tests ------------
    // Covers the helpers in fs_util.rs, the files the interface may open among them.

    #[test]
    fn folder_bytes_adds_up_nested_files() {
        let dir = TempDir::new("bytes");
        dir.write("a.bin", &[0u8; 7]);
        dir.write("sub/b.bin", &[0u8; 3]);
        let never = std::sync::atomic::AtomicBool::new(false);
        assert_eq!(folder_bytes(dir.path(), &never), Some(10));
        assert_eq!(folder_bytes(&dir.path().join("missing"), &never), Some(0));
        assert_eq!(folder_bytes(dir.path(), &std::sync::atomic::AtomicBool::new(true)), None);
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peebify-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_store_whose_swap_never_finished_loads_from_its_tmp() {
        let dir = scratch("recover");
        let path = dir.join("profiles.json");
        std::fs::write(tmp_sibling(&path), b"{\"a\":1}").unwrap();

        let recovered = read_json_store(&path);
        std::fs::write(tmp_sibling(&path), b"{\"a\":").unwrap();
        let partial = read_json_store(&path);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(recovered, Ok(Some(serde_json::json!({ "a": 1 }))));
        assert_eq!(partial, Ok(None));
    }

    #[test]
    fn json_stores_separate_missing_corrupt_and_unreadable() {
        let dir = std::env::temp_dir().join(format!("peebify-store-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("store.json");

        let missing = read_json_store(&path);
        std::fs::write(&path, b"{\"a\":1}").unwrap();
        let good = read_json_store(&path);
        std::fs::write(&path, b"{\"a\":").unwrap();
        let corrupt = read_json_store(&path);
        let set_aside = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("store.json.corrupt-"));
        let original_left = path.exists();
        std::fs::create_dir_all(&path).unwrap();
        let unreadable = read_json_store(&path);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(missing, Ok(None));
        assert_eq!(good, Ok(Some(serde_json::json!({ "a": 1 }))));
        assert_eq!(corrupt, Ok(None));
        assert!(set_aside);
        assert!(!original_left);
        assert!(unreadable.is_err());
    }

    #[test]
    fn a_kept_store_comes_back_from_its_last_good_copy() {
        let dir = scratch("kept-store");
        let path = dir.join("library.json");
        let bak = PathBuf::from(format!("{}.bak", path.display()));
        let good = serde_json::json!({ "a": 1 });

        let first_run = read_kept_json_store(&path);
        std::fs::write(&path, b"{\"a\":1}").unwrap();
        let loaded = read_kept_json_store(&path);
        let backed_up = std::fs::read(&bak).unwrap();
        std::fs::write(&path, b"{\"a\":").unwrap();
        let damaged = read_kept_json_store(&path);
        let put_back = std::fs::read(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        let missing = read_kept_json_store(&path);
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_file(&bak).unwrap();
        let gone = read_kept_json_store(&path);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(first_run, Ok(None));
        assert_eq!(loaded, Ok(Some(good.clone())));
        assert_eq!(backed_up, b"{\"a\":1}");
        assert_eq!(damaged, Ok(Some(good.clone())));
        assert_eq!(put_back, b"{\"a\":1}");
        assert_eq!(missing, Ok(Some(good)));
        assert_eq!(gone, Ok(None));
    }

    #[test]
    fn a_store_with_invalid_utf8_is_set_aside_and_starts_empty() {
        let dir = scratch("store-utf8");
        let path = dir.join("library.json");
        std::fs::write(&path, b"{\"a\":\"\xff\xfe\"}").unwrap();

        let torn = read_json_store(&path);
        let set_aside = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("library.json.corrupt-"));
        let original_left = path.exists();
        std::fs::write(tmp_sibling(&path), b"{\"a\":\"\xff\"}").unwrap();
        let torn_tmp = read_json_store(&path);
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(torn, Ok(None));
        assert!(set_aside);
        assert!(!original_left);
        assert_eq!(torn_tmp, Ok(None));
    }

    #[test]
    fn folder_names_can_never_be_a_path() {
        for name in ["../escape", r"..\escape", "a/b", r"a\b", "C:/x"] {
            let safe = sanitize_folder_name(name);
            assert!(
                !safe.contains('/') && !safe.contains('\\') && !safe.contains(':'),
                "{name} sanitized to {safe}, which still has a separator"
            );
        }
    }

    #[test]
    fn links_inside_an_extracted_tree_are_found() {
        let dir = std::env::temp_dir().join(format!("peebify-links-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("a").join("b")).unwrap();
        std::fs::write(dir.join("a").join("b").join("f.txt"), "x").unwrap();
        assert_eq!(find_link(&dir), None);
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dir.join("a").join("j"))
            .arg(std::env::temp_dir())
            .output()
            .is_ok_and(|o| o.status.success());
        if made {
            assert_eq!(find_link(&dir), Some(dir.join("a").join("j")));
            std::fs::remove_dir(dir.join("a").join("j")).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_keys_agree_for_every_spelling_of_one_file() {
        let key = manifest_key("Client/Content/Paks/pakchunk0.pak");
        assert_eq!(manifest_key(r"/client\Content/./Paks/PAKCHUNK0.pak"), key);
        assert_eq!(manifest_key("CLIENT//content/paks/pakchunk0.pak"), key);
        assert_ne!(manifest_key("Client/Content/Paks/pakchunk1.pak"), key);
    }

    #[test]
    fn a_writable_folder_passes_both_probes_and_leaves_nothing() {
        let dir = std::env::temp_dir().join(format!("peebify-probe-{}", uuid::Uuid::new_v4()));
        let nested = dir.join("a").join("b");

        let probed = probe_writable(&nested);
        let denied = dir_denies_writes(&nested);
        let leftovers = std::fs::read_dir(&nested).map(|rd| rd.count()).unwrap_or(99);
        let missing_denied = dir_denies_writes(&dir.join("missing"));
        let _ = std::fs::remove_dir_all(&dir);

        assert!(probed.is_ok());
        assert!(!denied);
        assert_eq!(leftovers, 0);
        assert!(!missing_denied);
    }

    #[test]
    fn versions_compare_by_number_and_match_with_missing_parts_as_zero() {
        assert!(is_version_newer("2.4.1", "2.4.0"));
        assert!(is_version_newer("2.10", "2.9.9"));
        assert!(!is_version_newer("2.4", "2.4.0"));
        assert!(is_version_newer("1.0.5", "1.0.b"), "a part that is not a number counts as zero");
        assert!(!is_version_newer("1.0.b", "1.0.a"));
        assert!(!is_version_newer("", "1.0") && !is_version_newer("1.0", ""));

        assert!(same_version(" 1.2 ", "1.2.0"));
        assert!(same_version("1.2.0B", "1.2.0b"));
        assert!(!same_version("1.2.a", "1.2.0"), "text is not zero when matching");
        assert!(!same_version("1.2", "1.3"));
    }

    #[test]
    fn ini_values_are_found_by_section_and_key_without_case() {
        let text = "top = 0\n[General]\n; game_version = 9\ngame_version = 5.1.0\n[ Other ]\nGame_Version=\n";
        assert_eq!(ini_value(text, "general", "GAME_VERSION").as_deref(), Some("5.1.0"));
        assert_eq!(ini_value(text, "other", "game_version").as_deref(), Some(""));
        assert_eq!(ini_value(text, "", "top").as_deref(), Some("0"));
        assert_eq!(ini_value(text, "missing", "top"), None);
        assert_eq!(ini_entries(text).count(), 3);
    }

    #[test]
    fn free_space_is_measured_at_the_nearest_folder_that_exists() {
        let dir = scratch("free");
        let missing = dir.join("not").join("yet").join("created");

        let probe = existing_probe_dir(&missing).expect("an existing ancestor");
        assert_eq!(
            Path::new(probe.trim_end_matches('\\')),
            dir.as_path(),
            "probed {probe}"
        );
        assert!(probe.ends_with('\\'));
        assert!(free_bytes_for(&missing).is_some());
        assert!(existing_probe_dir(Path::new("")).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    fn dacl_is_protected(dir: &Path) -> bool {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Security::{
            GetFileSecurityW, GetSecurityDescriptorControl, DACL_SECURITY_INFORMATION,
            SE_DACL_PROTECTED,
        };

        let wide: Vec<u16> = dir
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut needed = 0u32;
        unsafe {
            GetFileSecurityW(
                wide.as_ptr(),
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                0,
                &mut needed,
            )
        };
        let mut buf = vec![0u64; (needed as usize).div_ceil(8).max(1)];
        let read = unsafe {
            GetFileSecurityW(
                wide.as_ptr(),
                DACL_SECURITY_INFORMATION,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut needed,
            )
        };
        assert_ne!(read, 0, "could not read the DACL of {}", dir.display());
        let (mut control, mut revision) = (0u16, 0u32);
        let ok = unsafe {
            GetSecurityDescriptorControl(buf.as_mut_ptr().cast(), &mut control, &mut revision)
        };
        assert_ne!(ok, 0);
        control & SE_DACL_PROTECTED != 0
    }

    #[test]
    fn a_restricted_root_stays_fully_usable_by_this_account() {
        let dir = scratch("acl");
        let root = dir.join("Peebify Games");

        assert_eq!(create_restricted_dir(&root), Ok(true));
        #[cfg(windows)]
        assert!(dacl_is_protected(&root), "the drive root's access was inherited");
        let game = root.join("Some Game");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("data.bin"), b"x").unwrap();
        assert_eq!(std::fs::read(game.join("data.bin")).unwrap(), b"x");
        assert_eq!(create_restricted_dir(&root), Ok(false));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_preview_probe_never_leaves_a_folder_behind() {
        let dir = scratch("preview");
        let target = dir.join("Peebify Games").join("Game");
        assert_eq!(preview_writable(&target), Ok(()));
        assert!(!target.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert_eq!(preview_writable(&dir), Ok(()));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn a_fresh_install_creates_only_a_missing_shared_root() {
        let dir = scratch("shared-root");
        let root = dir.join("Peebify Games");

        assert!(!create_shared_root_for(&dir.join("Elsewhere").join("Game"), &root));
        assert!(!root.exists(), "a folder outside the shared root created it");

        let install = dir.join("peebify games").join("Game");
        assert!(create_shared_root_for(&install, &root));
        assert!(root.is_dir());
        assert!(!install.exists(), "the game folder is left to the install");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_shared_root_the_user_already_has_keeps_its_access() {
        let dir = scratch("shared-root-kept");
        let root = dir.join("Peebify Games");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("notes.txt"), b"mine").unwrap();

        assert!(!create_shared_root_for(&root.join("Game"), &root));
        #[cfg(windows)]
        assert!(!dacl_is_protected(&root), "a folder Peebify did not create was tightened");
        assert_eq!(std::fs::read(root.join("notes.txt")).unwrap(), b"mine");

        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn paths_compare_without_case_slashes_or_a_trailing_separator() {
        assert!(same_path(r"D:\Games\WW\", "d:/games/ww"));
        assert!(!same_path(r"D:\Games\WW", r"E:\Games\WW"));
    }

    // ------------ Files the Interface May Open ------------

    struct Folders {
        scratch: TempDir,
        data: PathBuf,
    }

    impl Folders {
        fn new(tag: &str) -> Self {
            let scratch = TempDir::new(tag);
            for rel in [
                "Peebify Launcher/launcher-config.json",
                "Peebify Launcher/logs/launcher.log",
                "Peebify Launcher/wallpaper-cache/wall.png",
            ] {
                scratch.write(rel, b"x");
            }
            let data = scratch.path().join("Peebify Launcher");
            Self { scratch, data }
        }

        fn may_open(&self, path: &Path) -> bool {
            may_open_in(path, Some(&self.data))
        }
    }

    #[test]
    fn only_absolute_paths_below_a_drive_root_may_be_opened() {
        for path in ["", "wall.png", r"\Users\me\wall.png", "C:wall.png"] {
            assert!(!ui_may_open(Path::new(path)), "{path}");
        }
        let shape = |path: &str| may_open_in(Path::new(path), None);
        assert!(shape(r"C:\Games\wall.png"));
        assert!(shape(r"\\?\D:\Walls\night.mp4"));
        assert!(shape(r"\\server\share\caps\shot.png"));
        assert!(!shape(r"C:\"));
        assert!(!shape(r"C:\Games\..\wall.png"));
        assert!(!shape(r"C:\Games\wall.png:hidden"));
        assert!(!shape(r"C:\Games\wall.png::$DATA"));
    }

    #[test]
    fn the_launchers_private_files_are_refused_however_spelt() {
        let f = Folders::new("ui-open-private");
        assert!(f.may_open(&f.data.join("wallpaper-cache").join("wall.png")));
        for rel in [
            "launcher-config.json",
            "launcher-config.json.tmp",
            "LAUNCHER-CONFIG.JSON",
            "launcher-config.json ",
            "api-config-cache.json",
            "api-config-cache.json.bak",
            "logs",
            "logs/launcher.log",
            r"Logs\Old\launcher.log",
            "manifest-cache/sophon/abc",
            "mods/library.json",
            "mods/library.json.tmp",
            "ui-state.json",
            "ui-state.json.corrupt-1",
        ] {
            assert!(!f.may_open(&f.data.join(rel)), "{rel}");
        }
        let verbatim = format!(r"\\?\{}", f.data.join("launcher-config.json").display());
        assert!(!f.may_open(Path::new(&verbatim)));
    }

    #[test]
    fn a_link_into_a_private_folder_is_refused() {
        let f = Folders::new("ui-open-link");
        let link = f.scratch.path().join("link");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(f.data.join("logs"))
            .output()
            .is_ok_and(|o| o.status.success());
        if made {
            assert!(!f.may_open(&link.join("launcher.log")));
            std::fs::remove_dir(&link).unwrap();
        }
    }

    const PRIVATE_PATTERNS: [&str; 8] = [
        "$DATA/Peebify Launcher/launcher-config.json",
        "$DATA/Peebify Launcher/launcher-config.json.*",
        "$DATA/Peebify Launcher/api-config-cache.json",
        "$DATA/Peebify Launcher/api-config-cache.json.*",
        "$DATA/Peebify Launcher/logs/**",
        "$DATA/Peebify Launcher/mods/library.json",
        "$DATA/Peebify Launcher/mods/library.json.*",
        "$DATA/Peebify Launcher/manifest-cache/**",
    ];

    #[test]
    fn every_private_launcher_pattern_is_refused() {
        let f = Folders::new("ui-open-scope");
        for pattern in PRIVATE_PATTERNS {
            let path = pattern
                .replace("$DATA/Peebify Launcher", &f.data.to_string_lossy())
                .replace("/**", "/x.bin")
                .replace(".*", ".tmp");
            assert!(!path.contains('$'), "{pattern}");
            assert!(!f.may_open(Path::new(&path)), "{pattern} as {path}");
        }
    }
}
