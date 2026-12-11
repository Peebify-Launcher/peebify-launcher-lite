// ------------ Process Utilities ------------
// Windows helpers for finding, starting and stopping processes, and for resolving subst drives.
// Tools run as administrator only once their hash matches the build's, and a job ends helpers with the launcher.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Once;
use std::time::{Duration, Instant};

use peebify_helpers::common::cmdline::quote_always;
use peebify_helpers::common::process::list_processes;
use peebify_helpers::common::wide;
use peebify_ui::thread::{heartbeat, Beat};
use tokio::process::{Child, Command};
use windows_sys::Win32::Foundation::{
    CloseHandle, DuplicateHandle, LocalFree, DUPLICATE_SAME_ACCESS, HANDLE, HMODULE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::Debug::{IMAGEHLP_LINEW64, SYMBOL_INFOW};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Thread32First, Thread32Next, MODULEENTRY32W,
    TH32CS_SNAPMODULE, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, GetThreadDescription, OpenThread, THREAD_GET_CONTEXT,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageTimeoutW, SMTO_BLOCK, SMTO_ERRORONEXIT, WM_NULL};

pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// Turns a path into a null-terminated wide string for Windows calls.
pub(in crate::backend) fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

// Lists running processes with their pid and parent pid, names in lower case.
pub fn snapshot_with_parents() -> Vec<(String, u32, u32)> {
    let mut entries = list_processes();
    if entries.is_empty() {
        log::warn!("Process listing failed: the snapshot came back empty");
    }
    for (name, _, _) in &mut entries {
        *name = name.to_lowercase();
    }
    entries
}

// Lists running processes by lower-case name and pid, or nothing when the snapshot failed.
pub(crate) fn snapshot_processes() -> Option<Vec<(String, u32)>> {
    let entries = snapshot_with_parents();
    (!entries.is_empty()).then(|| entries.into_iter().map(|(name, pid, _)| (name, pid)).collect())
}

// Rewrites a drive path onto the folder its subst device points to, or nothing for a real drive.
fn rewrite_subst(path: &str, device: &str) -> Option<String> {
    let bytes = path.as_bytes();
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    let rest = &path[2..];
    if !(rest.is_empty() || rest.starts_with('\\') || rest.starts_with('/')) {
        return None;
    }
    let target = device.strip_prefix(r"\??\")?;
    let base = match target.strip_prefix(r"UNC\") {
        Some(share) => format!(r"\\{share}"),
        None => target.to_string(),
    };
    let mut resolved = format!("{}{rest}", base.trim_end_matches('\\'));
    if resolved.ends_with(':') {
        resolved.push('\\');
    }
    Some(resolved)
}

// Follows one subst drive letter of a path to its target folder.
fn subst_step(path: &Path) -> Option<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::QueryDosDeviceW;

    let text = path.to_str()?;
    let drive = wide(text.get(..2)?);
    let mut buffer = vec![0u16; 1024];
    let written =
        unsafe { QueryDosDeviceW(drive.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32) };
    if written == 0 {
        return None;
    }
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    let device = String::from_utf16_lossy(&buffer[..end]);
    rewrite_subst(text, &device).map(PathBuf::from)
}

// Follows subst drive letters, up to four levels, to the real path behind them.
pub fn subst_target(path: &Path) -> PathBuf {
    let mut current = path.to_path_buf();
    for _ in 0..4 {
        match subst_step(&current) {
            Some(next) if next != current => current = next,
            _ => break,
        }
    }
    current
}

// Gives the real path behind a subst drive and logs when it differs, for administrator programs.
pub fn resolve_subst(path: &Path) -> PathBuf {
    let current = subst_target(path);
    if current != path {
        log::info!(
            "Using {} for {} because administrator programs cannot see subst drive letters",
            current.display(),
            path.display()
        );
    }
    current
}

// Tells whether a process with this name, ignoring case, is running.
pub async fn is_process_running(process_name: &str) -> bool {
    let name = process_name.to_lowercase();
    snapshot_processes()
        .map(|procs| procs.iter().any(|(n, _)| *n == name))
        .unwrap_or(false)
}

// Finds the pid of each named process that runs, or nothing when the snapshot failed.
pub async fn pids_by_name(names: &[String]) -> Option<HashMap<String, u32>> {
    if names.is_empty() {
        return Some(HashMap::new());
    }
    let processes = super::host::spawn_blocking(snapshot_processes).await.ok()??;
    Some(pick_wanted(&processes, names))
}

// Picks the first pid of each wanted name from a process list, ignoring case.
fn pick_wanted(processes: &[(String, u32)], names: &[String]) -> HashMap<String, u32> {
    let wanted: HashSet<String> = names.iter().map(|n| n.to_lowercase()).collect();
    let mut found = HashMap::new();
    for (name, pid) in processes {
        if wanted.contains(name) && !found.contains_key(name) {
            found.insert(name.clone(), *pid);
        }
    }
    found
}

// Tells whether a pid still runs, counting a process it may not open as alive.
pub fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, STILL_ACTIVE,
    };
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    if pid == 0 {
        return false;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return GetLastError() == ERROR_ACCESS_DENIED;
        }
        let mut code: u32 = 0;
        let ok = GetExitCodeProcess(handle, &mut code);
        CloseHandle(handle);
        ok != 0 && code == STILL_ACTIVE as u32
    }
}

// Starts a game through the Windows shell, as a double-click would.
pub async fn launch_game_via_shell(
    executable_path: &Path,
    args: &[String],
    cwd: Option<&Path>,
) -> Result<(), SpawnError> {
    shell_start(executable_path, args, cwd).await
}

const ERROR_CANCELLED: u32 = 1223;

// Starts a program through the shell off the async thread, marking a refused prompt as declined.
async fn shell_start(
    executable_path: &Path,
    args: &[String],
    cwd: Option<&Path>,
) -> Result<(), SpawnError> {
    let failed = |message: String| SpawnError {
        declined: false,
        message,
    };
    let working_dir = cwd
        .map(|p| p.to_path_buf())
        .or_else(|| executable_path.parent().map(|p| p.to_path_buf()))
        .ok_or_else(|| failed("could not resolve working directory".to_string()))?;

    let parameters = args
        .iter()
        .map(|a| quote_always(a))
        .collect::<Vec<_>>()
        .join(" ");
    let file = executable_path.to_path_buf();
    let started = super::host::spawn_blocking(move || {
        shell_execute(&file, &parameters, &working_dir)
    })
    .await
    .map_err(|e| failed(e.to_string()))?;

    started.map_err(|code| {
        let reason = std::io::Error::from_raw_os_error(code as i32);
        log::warn!("Windows did not start {}: {reason}", executable_path.display());
        SpawnError {
            declined: code == ERROR_CANCELLED,
            message: reason.to_string(),
        }
    })
}

// Starts a program through the shell in a normal window, without elevation.
fn shell_execute(
    executable_path: &Path,
    parameters: &str,
    working_dir: &Path,
) -> Result<(), u32> {
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    shell_execute_with(executable_path, parameters, working_dir, SW_SHOWNORMAL, false).map(drop)
}

include!(concat!(env!("OUT_DIR"), "/helper_hashes.rs"));

pub struct HeldHelper {
    _file: Option<std::fs::File>,
}

// Gives a helper's file name, or a generic name when the path has none.
fn helper_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| "The helper".to_string(), |name| name.to_string_lossy().into_owned())
}

// Builds the message for a helper the install does not know.
fn unknown_helper(name: &str) -> String {
    format!("{name} is not a helper this Peebify install knows, so it was not started as administrator.")
}

// Checks a helper's hash against the table and keeps it open so it cannot be swapped before start.
fn verify_helper(path: &Path, table: &[(&str, [u8; 32])]) -> Result<HeldHelper, String> {
    use sha2::Digest;
    use std::io::Read;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    let name = helper_name(path);
    let unreadable = |error: std::io::Error| {
        format!("{name} could not be read, so it was not started as administrator: {error}")
    };
    let Some((_, expected)) = table.iter().find(|(known, _)| known.eq_ignore_ascii_case(&name)) else {
        return Err(unknown_helper(&name));
    };
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(unreadable)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(unreadable)?;
    if sha2::Sha256::digest(&bytes).as_slice() != expected.as_slice() {
        log::warn!("{name} does not match the copy this launcher was built with, so it was not started as administrator");
        return Err(format!(
            "{name} does not match this version of Peebify, so it was not started as administrator. Reinstall Peebify to restore it."
        ));
    }
    Ok(HeldHelper { _file: Some(file) })
}

// Allows only known helpers to run as administrator, skipping the hash check in debug builds.
pub fn verified_helper(path: &Path) -> Result<HeldHelper, String> {
    let name = helper_name(path);
    if !HELPER_NAMES.iter().any(|known| known.eq_ignore_ascii_case(&name)) {
        return Err(unknown_helper(&name));
    }
    if cfg!(debug_assertions) {
        return Ok(HeldHelper { _file: None });
    }
    verify_helper(path, std::hint::black_box(&HELPER_HASHES[..]))
}

// Gives the hex SHA-256 a helper must find in a DLL it loads: the build's own, or in debug builds the file's.
pub fn hook_dll_sha256(path: &Path) -> Result<String, String> {
    use sha2::Digest;

    let name = helper_name(path);
    if cfg!(debug_assertions) {
        let bytes = std::fs::read(path).map_err(|e| format!("{name} could not be read ({e})."))?;
        return Ok(sha2::Sha256::digest(&bytes).iter().map(|byte| format!("{byte:02x}")).collect());
    }
    std::hint::black_box(&DLL_HASHES[..])
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(&name))
        .map(|(_, digest)| peebify_helpers::common::sha256_hex(digest))
        .ok_or_else(|| format!("{name} is not a library this Peebify install knows, so no helper loads it."))
}

pub enum HelperOutcome {
    Exited(u32),
    TimedOut,
    Refused(String),
}

// Runs a verified helper hidden as administrator and waits for its exit code up to a timeout.
pub fn run_elevated_helper(
    executable_path: &Path,
    args: &[String],
    working_dir: &Path,
    timeout: std::time::Duration,
) -> Result<HelperOutcome, u32> {
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let parameters = args
        .iter()
        .map(|arg| peebify_helpers::common::cmdline::quote_argument(arg))
        .collect::<Vec<_>>()
        .join(" ");
    let executable = resolve_subst(executable_path);
    let held = match verified_helper(&executable) {
        Ok(held) => held,
        Err(message) => return Ok(HelperOutcome::Refused(message)),
    };
    let process = shell_execute_with(&executable, &parameters, &resolve_subst(working_dir), SW_HIDE, true);
    drop(held);
    let process = process?;
    Ok(process
        .and_then(|process| process.wait(timeout))
        .map_or(HelperOutcome::TimedOut, HelperOutcome::Exited))
}

// Calls ShellExecuteEx, optionally elevated, and gives the process handle when Windows returns one.
fn shell_execute_with(
    executable_path: &Path,
    parameters: &str,
    working_dir: &Path,
    show: i32,
    elevate: bool,
) -> Result<Option<ProcessHandle>, u32> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
        SEE_MASK_NOZONECHECKS, SHELLEXECUTEINFOW,
    };

    let file = wide_path(executable_path);
    let params = wide(parameters);
    let dir = wide_path(working_dir);
    let verb = wide("runas");

    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOZONECHECKS;
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.lpDirectory = dir.as_ptr();
    info.nShow = show;
    if elevate {
        info.lpVerb = verb.as_ptr();
        info.fMask |= SEE_MASK_NOCLOSEPROCESS;
    }

    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(unsafe { GetLastError() });
    }
    Ok((!info.hProcess.is_null()).then(|| ProcessHandle(info.hProcess as isize)))
}

// Starts a tool with no window and silenced output, with extra environment values.
pub async fn spawn_tool(
    executable_path: &Path,
    args: &[String],
    env: &[(&str, &str)],
    cwd: &Path,
) -> Result<Child, String> {
    let mut cmd = Command::new(executable_path);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, value) in env {
        cmd.env(key, value);
    }
    cmd.creation_flags(CREATE_NO_WINDOW);

    cmd.spawn()
        .map_err(|e| format!("could not start {}: {e}", executable_path.display()))
}

// Normalizes a path for comparison and drops the long-path prefix.
fn normalized_path(path: &str) -> String {
    let path = super::fs_util::normalize_path(path);
    path.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(path)
}

// Tells whether an executable path lies strictly inside one of the given root folders.
fn image_is_under(image: &str, roots: &[String]) -> bool {
    let image = normalized_path(image);
    roots.iter().any(|root| {
        let root = normalized_path(root);
        !root.is_empty()
            && image.len() > root.len()
            && image.starts_with(&root)
            && image[root.len()..].starts_with('\\')
    })
}

// Gives an install root both as written and with its subst drive resolved.
fn install_roots(root: &Path) -> [String; 2] {
    [
        root.to_string_lossy().to_string(),
        resolve_subst(root).to_string_lossy().to_string(),
    ]
}

// Reads the full executable path of an open process handle.
pub(crate) unsafe fn image_path(handle: windows_sys::Win32::Foundation::HANDLE) -> Option<String> {
    use windows_sys::Win32::System::Threading::{QueryFullProcessImageNameW, PROCESS_NAME_WIN32};

    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    (QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len) != 0)
        .then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

// Finds the pid of a named process whose executable lies inside the given install root.
pub async fn find_by_name_under(process_name: &str, root: &Path) -> Option<u32> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    let name = process_name.to_lowercase();
    let processes = snapshot_processes()?;
    let roots = install_roots(root);
    processes
        .iter()
        .filter(|(n, _)| *n == name)
        .find_map(|(proc_name, pid)| unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, *pid);
            if handle.is_null() {
                log::debug!("Could not open {proc_name} (pid {pid}) to read its image path");
                return None;
            }
            let image = image_path(handle);
            CloseHandle(handle);
            image
                .filter(|image| image_is_under(image, &roots))
                .map(|_| *pid)
        })
}

// Tells whether the named process runs from one of the folders themselves, or anywhere when none is given.
pub fn runs_from(process_name: &str, dirs: &[PathBuf]) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    let name = process_name.to_lowercase();
    let Some(processes) = snapshot_processes() else {
        return false;
    };
    let named: Vec<u32> = processes.iter().filter(|(n, _)| *n == name).map(|(_, pid)| *pid).collect();
    if named.is_empty() || dirs.is_empty() {
        return !named.is_empty();
    }
    let wanted: Vec<String> = dirs.iter().flat_map(|dir| install_roots(dir)).map(|dir| normalized_path(&dir)).collect();
    named.into_iter().any(|pid| unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let image = image_path(handle);
        CloseHandle(handle);
        let folder = image.as_deref().map(Path::new).and_then(Path::parent);
        folder.is_some_and(|folder| wanted.contains(&normalized_path(&folder.to_string_lossy())))
    })
}

// Ends every named process inside the install root, leaving other installs alone, and counts them.
pub async fn terminate_by_name_under(process_name: &str, root: &Path) -> usize {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
    };

    let name = process_name.to_lowercase();
    let Some(processes) = snapshot_processes() else {
        return 0;
    };
    let roots = install_roots(root);
    let mut killed = 0usize;
    for (proc_name, pid) in processes.iter().filter(|(n, _)| *n == name) {
        unsafe {
            let handle = OpenProcess(
                PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                *pid,
            );
            if handle.is_null() {
                log::warn!("Could not open {proc_name} (pid {pid}) to terminate it");
                continue;
            }
            match image_path(handle) {
                Some(image) if image_is_under(&image, &roots) => {
                    if TerminateProcess(handle, 1) != 0 {
                        killed += 1;
                    }
                }
                Some(image) => {
                    log::debug!("Leaving {proc_name} (pid {pid}) running because {image} belongs to another install");
                }
                None => {
                    log::debug!("Leaving {proc_name} (pid {pid}) running because its image path is unreadable");
                }
            }
            CloseHandle(handle);
        }
    }
    killed
}

pub struct SpawnError {
    pub declined: bool,
    pub message: String,
}

pub enum ReadyOutcome {
    Ready,
    Exited(u32),
    TimedOut,
}

pub struct ProcessHandle(isize);

unsafe impl Send for ProcessHandle {}
unsafe impl Sync for ProcessHandle {}

impl ProcessHandle {
    const STILL_ACTIVE: u32 = 259;

    // Gives the raw Windows handle of the process.
    fn raw(&self) -> windows_sys::Win32::Foundation::HANDLE {
        self.0 as windows_sys::Win32::Foundation::HANDLE
    }

    // Gives the process id, or zero when Windows will not tell.
    pub fn id(&self) -> u32 {
        unsafe { windows_sys::Win32::System::Threading::GetProcessId(self.raw()) }
    }

    // Gives the process exit code, or nothing while it still runs.
    pub fn exit_code(&self) -> Option<u32> {
        use windows_sys::Win32::System::Threading::GetExitCodeProcess;
        let mut code = 0u32;
        let ok = unsafe { GetExitCodeProcess(self.raw(), &mut code) } != 0;
        (ok && code != Self::STILL_ACTIVE).then_some(code)
    }

    // Waits up to the timeout for the process to end and gives its exit code.
    pub fn wait(&self, timeout: std::time::Duration) -> Option<u32> {
        use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
        use windows_sys::Win32::System::Threading::WaitForSingleObject;
        let millis = timeout.as_millis().min(u32::MAX as u128) as u32;
        if unsafe { WaitForSingleObject(self.raw(), millis) } == WAIT_OBJECT_0 {
            return self.exit_code();
        }
        None
    }
}

impl Drop for ProcessHandle {
    // Closes the process handle.
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        unsafe { CloseHandle(self.raw()) };
    }
}

#[derive(Clone)]
pub struct NamedEvent(std::sync::Arc<EventHandle>);

struct EventHandle(isize);

unsafe impl Send for EventHandle {}
unsafe impl Sync for EventHandle {}

impl Drop for EventHandle {
    // Closes the event handle once the last copy is gone.
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        unsafe { CloseHandle(self.0 as windows_sys::Win32::Foundation::HANDLE) };
    }
}

impl NamedEvent {
    // Creates or opens a named manual-reset event, starting unset.
    pub fn create(name: &str) -> Option<NamedEvent> {
        use windows_sys::Win32::System::Threading::CreateEventW;
        let handle = unsafe { CreateEventW(std::ptr::null(), 1, 0, wide(name).as_ptr()) };
        (!handle.is_null()).then(|| NamedEvent(std::sync::Arc::new(EventHandle(handle as isize))))
    }

    // Gives the raw Windows handle of the event.
    fn raw(&self) -> windows_sys::Win32::Foundation::HANDLE {
        self.0 .0 as windows_sys::Win32::Foundation::HANDLE
    }

    // Sets the event so waiting processes go on.
    pub fn set(&self) {
        use windows_sys::Win32::System::Threading::SetEvent;
        unsafe { SetEvent(self.raw()) };
    }

    // Resets the event to unset.
    pub fn reset(&self) {
        use windows_sys::Win32::System::Threading::ResetEvent;
        unsafe { ResetEvent(self.raw()) };
    }
}

// Tells whether a named event exists, counting one an elevated process made, which this one may not open, as there.
pub fn named_event_exists(name: &str) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED};
    use windows_sys::Win32::System::Threading::{OpenEventW, SYNCHRONIZATION_SYNCHRONIZE};
    let handle = unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, wide(name).as_ptr()) };
    if handle.is_null() {
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    }
    unsafe { CloseHandle(handle) };
    true
}

// Waits until the helper signals ready, exits or the timeout passes, and says which came first.
pub fn wait_ready_or_exit(
    ready: &NamedEvent,
    process: &ProcessHandle,
    timeout: std::time::Duration,
) -> ReadyOutcome {
    use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::WaitForMultipleObjects;
    let handles = [ready.raw(), process.raw()];
    let millis = timeout.as_millis().min(u32::MAX as u128) as u32;
    let result = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, millis) };
    if result == WAIT_OBJECT_0 {
        ReadyOutcome::Ready
    } else if result == WAIT_OBJECT_0 + 1 {
        ReadyOutcome::Exited(process.exit_code().unwrap_or(0))
    } else if result == WAIT_TIMEOUT {
        ReadyOutcome::TimedOut
    } else {
        ReadyOutcome::Exited(process.exit_code().unwrap_or(0))
    }
}

// Starts a verified helper hidden as administrator and gives its process handle.
pub fn spawn_tool_elevated_handle(
    executable_path: &Path,
    args: &[String],
    cwd: &Path,
) -> Result<ProcessHandle, SpawnError> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_CANCELLED};
    use windows_sys::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
        SHELLEXECUTEINFOW,
    };

    const SW_HIDE: i32 = 0;

    let line = args
        .iter()
        .map(|arg| peebify_helpers::common::cmdline::quote_argument(arg))
        .collect::<Vec<_>>()
        .join(" ");

    let executable = resolve_subst(executable_path);
    let held = verified_helper(&executable).map_err(|message| SpawnError { declined: false, message })?;
    let verb = wide("runas");
    let file = wide_path(&executable);
    let params = wide(&line);
    let dir = wide_path(&resolve_subst(cwd));

    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.lpDirectory = dir.as_ptr();
    info.nShow = SW_HIDE;

    let ok = unsafe { ShellExecuteExW(&mut info) } != 0;
    let code = unsafe { GetLastError() };
    drop(held);
    if !ok || info.hProcess.is_null() {
        return Err(SpawnError {
            declined: code == ERROR_CANCELLED,
            message: peebify_helpers::common::cmdline::describe_start_error(code)
                .map(str::to_string)
                .unwrap_or_else(|| format!("ShellExecuteExW failed with error {code}")),
        });
    }
    Ok(ProcessHandle(info.hProcess as isize))
}

static LAUNCHER_JOB: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
static BIND_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// Sets the limit flags on a job object.
fn set_job_limits(job: windows_sys::Win32::Foundation::HANDLE, flags: u32) -> std::io::Result<()> {
    use windows_sys::Win32::System::JobObjects::{
        JobObjectExtendedLimitInformation, SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    };

    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    limits.BasicLimitInformation.LimitFlags = flags;
    let set = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if set == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

// Creates a job that ends its processes when closed while still letting them break away.
fn kill_on_close_job() -> std::io::Result<usize> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    if let Err(error) = set_job_limits(job, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK) {
        unsafe { CloseHandle(job) };
        return Err(error);
    }
    Ok(job as usize)
}

// Gives the launcher's helper job, created once, or nothing when Windows refused it.
fn launcher_job() -> Option<usize> {
    *LAUNCHER_JOB.get_or_init(|| match kill_on_close_job() {
        Ok(job) => Some(job),
        Err(error) => {
            log::warn!("Could not set up the job that ends helpers with the launcher, so they may outlive a crash: {error}");
            None
        }
    })
}

// Ties a helper process to the launcher's job so it ends if the launcher crashes, warning once on failure.
pub fn bind_to_launcher(process: std::os::windows::io::RawHandle) {
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;

    let Some(job) = launcher_job() else {
        return;
    };
    if unsafe { AssignProcessToJobObject(job as windows_sys::Win32::Foundation::HANDLE, process) } != 0 {
        return;
    }
    let error = std::io::Error::last_os_error();
    if !BIND_FAILED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        log::warn!("Could not tie a helper to the launcher's job, so it may outlive a crash: {error}");
    }
}

// Lets bound helpers outlive the launcher on a graceful quit by lifting the kill-on-close limit.
pub fn release_bound_helpers() {
    use windows_sys::Win32::System::JobObjects::JOB_OBJECT_LIMIT_BREAKAWAY_OK;

    let Some(Some(job)) = LAUNCHER_JOB.get().copied() else {
        return;
    };
    if let Err(error) = set_job_limits(job as windows_sys::Win32::Foundation::HANDLE, JOB_OBJECT_LIMIT_BREAKAWAY_OK) {
        log::warn!("Could not let helpers outlive the launcher's job, so they end with it: {error}");
    }
}

// Tells how long since the user last touched the keyboard or mouse.
pub fn idle_time() -> std::time::Duration {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

    let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    if unsafe { GetLastInputInfo(&mut info) } == 0 {
        return std::time::Duration::ZERO;
    }
    let now = unsafe { GetTickCount() };
    std::time::Duration::from_millis(u64::from(now.wrapping_sub(info.dwTime)))
}

// Tells whether the computer runs on battery power.
pub fn on_battery() -> bool {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

    let mut status: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    let read = unsafe { GetSystemPowerStatus(&mut status) } != 0;
    read && status.ACLineStatus == 0
}

// ------------ Hang Watch ------------
// A watchdog thread that notices when the UI thread has not come back to its message loop for over five seconds and,
// once per hang, writes the stack of every thread in the process to crashes.log and the launch log.

const STALL: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(2500);
const IDLE_POLL: Duration = Duration::from_secs(5);
const ANSWER_WAIT_MS: u32 = 2000;
const MAX_FRAMES: usize = 48;
const MAX_SYMBOL_CHARS: u32 = 512;
const SYMBOL_OPTIONS: u32 = 0x2 | 0x4 | 0x10 | 0x200 | 0x80000;

// Starts the hang watch thread once, however often it is called.
pub(crate) fn start() {
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("hang-watch".to_string()).spawn(watch) {
            log::warn!("hang: the hang watch could not be started: {e}");
        }
    });
}

// ------------ Watching ------------
// The UI thread's heartbeat is read every few seconds, less often while it waits. A busy stretch over the limit is
// confirmed by a message the thread must answer within two seconds; only then are the stacks written, once a stretch.

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Wait,
    Ask(Beat),
    Answered,
}

// Decides from the heartbeat whether to wait, ask the UI thread, or note that a reported hang ended.
fn step(beat: Option<Beat>, reported: Option<u64>) -> Step {
    match (beat, reported) {
        (Some(beat), Some(since)) if beat.since == since => Step::Wait,
        (_, Some(_)) => Step::Answered,
        (Some(beat), None) if beat.busy >= STALL => Step::Ask(beat),
        _ => Step::Wait,
    }
}

struct Reported {
    since: u64,
    at: Instant,
    busy: Duration,
}

// Runs the watch loop forever, reporting each confirmed hang once and noting when it ends.
fn watch() {
    let mut reported: Option<Reported> = None;
    let mut busy = false;
    loop {
        std::thread::sleep(if busy { POLL } else { IDLE_POLL });
        let beat = heartbeat();
        busy = beat.is_some() || reported.is_some();
        match step(beat, reported.as_ref().map(|r| r.since)) {
            Step::Wait => {}
            Step::Answered => {
                if let Some(r) = reported.take() {
                    let lasted = (r.busy + r.at.elapsed()).as_secs();
                    tell(format!("hang: the UI thread answers again after about {lasted} s"));
                }
            }
            Step::Ask(beat) => {
                if answers(beat.mailbox) {
                    continue;
                }
                let Some(still) = heartbeat().filter(|now| now.since == beat.since) else {
                    continue;
                };
                report(&still);
                reported = Some(Reported { since: still.since, at: Instant::now(), busy: still.busy });
            }
        }
    }
}

// Tells whether the UI thread's window answers a message within two seconds.
fn answers(mailbox: isize) -> bool {
    let mut result = 0usize;
    let flags = SMTO_BLOCK | SMTO_ERRORONEXIT;
    unsafe { SendMessageTimeoutW(mailbox as _, WM_NULL, 0, 0, flags, ANSWER_WAIT_MS, &mut result) != 0 }
}

// Logs a warning from a fresh thread, so a logger held by a stopped thread cannot block the watch.
fn tell(text: String) {
    let spawned = std::thread::Builder::new().name("hang-log".to_string()).spawn(move || log::warn!("{text}"));
    if let Err(e) = spawned {
        super::logger::append("crash", &format!("hang: the launch log could not be written: {e}"));
    }
}

// Reads every other thread's stack and writes the hang report to the crash log and the launch log.
fn report(beat: &Beat) {
    let started = Instant::now();
    let me = unsafe { GetCurrentThreadId() };
    let modules = modules();
    let mut threads: Vec<u32> = thread_ids().into_iter().filter(|id| *id != me).collect();
    threads.sort_by_key(|id| *id != beat.thread_id);
    let stacks: Vec<Stack> = threads.into_iter().map(|id| capture(id, &modules)).collect();
    let symbols = Symbols::load();
    let text = describe(beat, &stacks, &modules, symbols.as_ref(), started.elapsed());
    drop(symbols);
    super::logger::append("crash", &text);
    tell(text);
}

// ------------ Threads And Modules ------------
// The process's threads and loaded modules, read before any thread is stopped, with each module's table of
// functions found in its own headers so that walking a stopped thread takes no lock.

struct Module {
    base: u64,
    size: u64,
    name: String,
    table: u64,
    count: usize,
}

impl Module {
    // Tells whether an address lies inside this module.
    fn holds(&self, pc: u64) -> bool {
        pc >= self.base && pc - self.base < self.size
    }

    // Finds the function table entry covering an address in this module, or None for code without one.
    fn function(&self, pc: u64) -> Option<*const c_void> {
        if self.table == 0 || !self.holds(pc) {
            return None;
        }
        let rva = u32::try_from(pc - self.base).ok()?;
        let entries = unsafe { std::slice::from_raw_parts(self.table as *const [u32; 3], self.count) };
        let found = entries.get(entries.partition_point(|entry| entry[0] <= rva).checked_sub(1)?)?;
        if rva >= found[1] {
            return None;
        }
        let chained = found[2] & 1 != 0;
        let entry = if chained { self.base + u64::from(found[2] & !1) } else { found as *const [u32; 3] as u64 };
        Some(entry as *const c_void)
    }
}

// Finds a loaded module's function table from its own headers, or None when it has none.
fn exception_table(base: u64, size: u64) -> Option<(u64, usize)> {
    let read = |offset: u64, bytes: u64| -> Option<u32> {
        if offset.checked_add(bytes)? > size {
            return None;
        }
        Some(unsafe {
            match bytes {
                2 => u32::from(((base + offset) as *const u16).read_unaligned()),
                _ => ((base + offset) as *const u32).read_unaligned(),
            }
        })
    };
    let headers = u64::from(read(0x3C, 4)?);
    if read(headers, 4)? != 0x4550 || read(headers + 24, 2)? != 0x20B || read(headers + 24 + 108, 4)? < 4 {
        return None;
    }
    let (rva, length) = (u64::from(read(headers + 24 + 136, 4)?), u64::from(read(headers + 24 + 140, 4)?));
    (rva != 0 && length >= 12 && rva + length <= size).then(|| (base + rva, (length / 12) as usize))
}

// Turns a zero-terminated wide string into text.
fn from_wide(text: &[u16]) -> String {
    String::from_utf16_lossy(&text[..text.iter().position(|c| *c == 0).unwrap_or(text.len())])
}

// Lists the process's loaded modules with their function tables, read before any thread is stopped.
fn modules() -> Vec<Module> {
    let mut found = Vec::new();
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return found;
    }
    let mut entry = MODULEENTRY32W { dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32, ..Default::default() };
    let mut more = unsafe { Module32FirstW(snapshot, &mut entry) } != 0;
    while more {
        let (base, size) = (entry.modBaseAddr as u64, u64::from(entry.modBaseSize));
        let (table, count) = exception_table(base, size).unwrap_or((0, 0));
        found.push(Module { base, size, name: from_wide(&entry.szModule), table, count });
        more = unsafe { Module32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    found
}

// Lists the ids of every thread in this process.
fn thread_ids() -> Vec<u32> {
    let mut found = Vec::new();
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return found;
    }
    let process = unsafe { GetCurrentProcessId() };
    let mut entry = THREADENTRY32 { dwSize: std::mem::size_of::<THREADENTRY32>() as u32, ..Default::default() };
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == process {
            found.push(entry.th32ThreadID);
        }
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    found
}

// Returns a thread's name, or an empty string when it has none.
fn thread_name(handle: HANDLE) -> String {
    let mut text: *mut u16 = std::ptr::null_mut();
    if unsafe { GetThreadDescription(handle, &mut text) } < 0 || text.is_null() {
        return String::new();
    }
    let length = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
    let name = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, length) });
    unsafe { LocalFree(text.cast()) };
    name
}

// ------------ Stacks ------------
// Threads are stopped one at a time and unwound into a buffer made beforehand, then let go.
// Nothing in between allocates or locks, so a stopped thread holding the heap or the logger cannot stall the watch.

struct Stack {
    id: u32,
    name: String,
    frames: Vec<u64>,
    problem: Option<&'static str>,
}

// Reads one thread's name and stack, noting why when the stack could not be read.
fn capture(id: u32, modules: &[Module]) -> Stack {
    let access = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_LIMITED_INFORMATION;
    let handle = unsafe { OpenThread(access, 0, id) };
    if handle.is_null() {
        return Stack { id, name: String::new(), frames: Vec::new(), problem: Some("it could not be opened") };
    }
    let mut frames = [0u64; MAX_FRAMES];
    let walked = walk_stopped(handle, modules, &mut frames);
    let name = thread_name(handle);
    unsafe { CloseHandle(handle) };
    match walked {
        Ok(count) => Stack { id, name, frames: frames[..count].to_vec(), problem: None },
        Err(problem) => Stack { id, name, frames: Vec::new(), problem: Some(problem) },
    }
}

// Stops a thread, unwinds its stack into the buffer and lets it go, returning the frame count.
#[cfg(target_arch = "x86_64")]
fn walk_stopped(handle: HANDLE, modules: &[Module], frames: &mut [u64]) -> Result<usize, &'static str> {
    use windows_sys::Win32::System::Diagnostics::Debug::{GetThreadContext, CONTEXT, CONTEXT_FULL_AMD64};
    use windows_sys::Win32::System::Threading::{ResumeThread, SuspendThread};

    #[repr(C, align(16))]
    struct Aligned(CONTEXT);

    if unsafe { SuspendThread(handle) } == u32::MAX {
        return Err("it could not be stopped");
    }
    let mut context = Aligned(unsafe { std::mem::zeroed() });
    context.0.ContextFlags = CONTEXT_FULL_AMD64;
    let walked = if unsafe { GetThreadContext(handle, &mut context.0) } != 0 {
        Ok(unwind(&mut context.0, modules, frames))
    } else {
        Err("its registers could not be read")
    };
    unsafe { ResumeThread(handle) };
    walked
}

// Reports that stacks cannot be read on anything but x64.
#[cfg(not(target_arch = "x86_64"))]
fn walk_stopped(_: HANDLE, _: &[Module], _: &mut [u64]) -> Result<usize, &'static str> {
    Err("stacks are only read on x64")
}

// Returns the committed memory region holding the stack pointer, or None when it is not committed.
#[cfg(target_arch = "x86_64")]
fn stack_region(sp: u64) -> Option<std::ops::Range<u64>> {
    use windows_sys::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION, MEM_COMMIT};
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
    if unsafe { VirtualQuery(sp as *const c_void, &mut info, size) } != size || info.State != MEM_COMMIT {
        return None;
    }
    let start = info.BaseAddress as u64;
    Some(start..start + info.RegionSize as u64)
}

// Unwinds a stopped thread's registers frame by frame into the buffer, returning how many it filled.
#[cfg(target_arch = "x86_64")]
fn unwind(
    context: &mut windows_sys::Win32::System::Diagnostics::Debug::CONTEXT,
    modules: &[Module],
    frames: &mut [u64],
) -> usize {
    use windows_sys::Win32::System::Diagnostics::Debug::{RtlVirtualUnwind, UNW_FLAG_NHANDLER};
    let stack = stack_region(context.Rsp);
    let mut count = 0;
    while count < frames.len() {
        let (pc, sp) = (context.Rip, context.Rsp);
        if pc == 0 {
            break;
        }
        frames[count] = pc;
        count += 1;
        let (Some(module), Some(stack)) = (modules.iter().find(|m| m.holds(pc)), stack.as_ref()) else {
            break;
        };
        if !stack.contains(&sp) || !stack.contains(&(sp + 7)) {
            break;
        }
        match module.function(pc) {
            Some(entry) => unsafe {
                let (mut data, mut frame) = (std::ptr::null_mut(), 0u64);
                RtlVirtualUnwind(
                    UNW_FLAG_NHANDLER,
                    module.base,
                    pc,
                    entry.cast(),
                    context,
                    &mut data,
                    &mut frame,
                    std::ptr::null_mut(),
                );
            },
            None => {
                context.Rip = unsafe { (sp as *const u64).read() };
                context.Rsp = sp + 8;
            }
        }
        if context.Rsp <= sp && context.Rip == pc {
            break;
        }
    }
    count
}

// ------------ Symbols ------------
// Names from the PDB beside each module when there is one, through the system's dbghelp loaded only for a report,
// under its own handle so the panic hook's use of it is left alone. Without a PDB a frame is its module and offset.

type SymSetOptions = unsafe extern "system" fn(u32) -> u32;
type SymInitializeW = unsafe extern "system" fn(HANDLE, *const u16, i32) -> i32;
type SymFromAddrW = unsafe extern "system" fn(HANDLE, u64, *mut u64, *mut SYMBOL_INFOW) -> i32;
type SymGetLineFromAddrW64 = unsafe extern "system" fn(HANDLE, u64, *mut u32, *mut IMAGEHLP_LINEW64) -> i32;
type SymCleanup = unsafe extern "system" fn(HANDLE) -> i32;

struct Symbols {
    process: HANDLE,
    from_addr: SymFromAddrW,
    line: SymGetLineFromAddrW64,
    cleanup: SymCleanup,
}

// Looks up an exported function in a loaded library by name.
fn found(library: HMODULE, name: &str) -> Option<unsafe extern "system" fn() -> isize> {
    let name: Vec<u8> = name.bytes().chain([0]).collect();
    unsafe { GetProcAddress(library, name.as_ptr()) }
}

impl Symbols {
    // Loads dbghelp from the system folder under its own process handle, or None when it is unavailable.
    fn load() -> Option<Symbols> {
        let name = wide("dbghelp.dll");
        let library = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if library.is_null() {
            return None;
        }
        let (options, initialize, from_addr, line, cleanup) = unsafe {
            (
                std::mem::transmute::<_, SymSetOptions>(found(library, "SymSetOptions")?),
                std::mem::transmute::<_, SymInitializeW>(found(library, "SymInitializeW")?),
                std::mem::transmute::<_, SymFromAddrW>(found(library, "SymFromAddrW")?),
                std::mem::transmute::<_, SymGetLineFromAddrW64>(found(library, "SymGetLineFromAddrW64")?),
                std::mem::transmute::<_, SymCleanup>(found(library, "SymCleanup")?),
            )
        };
        let mut process: HANDLE = std::ptr::null_mut();
        let me = unsafe { GetCurrentProcess() };
        if unsafe { DuplicateHandle(me, me, me, &mut process, 0, 0, DUPLICATE_SAME_ACCESS) } == 0 {
            return None;
        }
        let search = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|dir| dir.display().to_string()));
        let search = wide(&search.unwrap_or_default());
        unsafe { options(SYMBOL_OPTIONS) };
        if unsafe { initialize(process, search.as_ptr(), 1) } == 0 {
            unsafe { CloseHandle(process) };
            return None;
        }
        Some(Symbols { process, from_addr, line, cleanup })
    }

    // Returns the symbol name at an address and the offset into it, or None without a PDB.
    fn name(&self, address: u64) -> Option<(String, u64)> {
        const WORDS: usize = (std::mem::size_of::<SYMBOL_INFOW>() + MAX_SYMBOL_CHARS as usize * 2) / 8 + 1;
        let mut buffer = [0u64; WORDS];
        let info = buffer.as_mut_ptr().cast::<SYMBOL_INFOW>();
        let mut displacement = 0u64;
        unsafe {
            (*info).SizeOfStruct = std::mem::size_of::<SYMBOL_INFOW>() as u32;
            (*info).MaxNameLen = MAX_SYMBOL_CHARS;
            if (self.from_addr)(self.process, address, &mut displacement, info) == 0 {
                return None;
            }
            let length = ((*info).NameLen.min(MAX_SYMBOL_CHARS)) as usize;
            let name = std::slice::from_raw_parts(std::ptr::addr_of!((*info).Name).cast::<u16>(), length);
            Some((String::from_utf16_lossy(name), displacement))
        }
    }

    // Returns the source file and line for an address, or None when unknown.
    fn line(&self, address: u64) -> Option<(String, u32)> {
        let size = std::mem::size_of::<IMAGEHLP_LINEW64>() as u32;
        let mut line = IMAGEHLP_LINEW64 { SizeOfStruct: size, ..Default::default() };
        let mut displacement = 0u32;
        if unsafe { (self.line)(self.process, address, &mut displacement, &mut line) } == 0 || line.FileName.is_null() {
            return None;
        }
        let length = (0..).take_while(|&i| unsafe { *line.FileName.add(i) } != 0).count();
        let file = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(line.FileName, length) });
        Some((file, line.LineNumber))
    }
}

impl Drop for Symbols {
    // Releases dbghelp's symbols and closes the process handle they were loaded under.
    fn drop(&mut self) {
        unsafe {
            (self.cleanup)(self.process);
            CloseHandle(self.process);
        }
    }
}

// ------------ The Report ------------
// The UI thread first, then every other thread; a stack the same as one already written names that thread instead.

// Formats one stack frame with its module, symbol and source line where known.
fn frame_text(index: usize, address: u64, modules: &[Module], symbols: Option<&Symbols>) -> String {
    let lookup = if index == 0 { address } else { address.saturating_sub(1) };
    let module = modules.iter().find(|m| m.holds(address));
    let module_name = module.map_or("?", |m| m.name.as_str());
    let mut text = format!("    #{index:02} 0x{address:016x} ");
    match symbols.and_then(|s| s.name(lookup)) {
        Some((name, displacement)) => text.push_str(&format!("{module_name}!{name}+0x{displacement:x}")),
        None => match module {
            Some(m) => text.push_str(&format!("{module_name}+0x{:x}", address - m.base)),
            None => text.push('?'),
        },
    }
    if let Some((file, line)) = symbols.and_then(|s| s.line(lookup)) {
        text.push_str(&format!(" ({file}:{line})"));
    }
    text
}

// Builds the hang report text, naming an earlier thread instead of repeating an identical stack.
fn describe(beat: &Beat, stacks: &[Stack], modules: &[Module], symbols: Option<&Symbols>, took: Duration) -> String {
    let mut text = format!(
        "hang: the UI thread (id {}) has not come back to its message loop for {} s; the stacks of all {} other \
         threads follow (read in {} ms{})",
        beat.thread_id,
        beat.busy.as_secs(),
        stacks.len(),
        took.as_millis(),
        if symbols.is_some() { "" } else { ", no symbols" }
    );
    for (at, stack) in stacks.iter().enumerate() {
        let ui = if stack.id == beat.thread_id { " (the UI thread)" } else { "" };
        text.push_str(&format!("\nthread {} \"{}\"{ui}:", stack.id, stack.name));
        if let Some(problem) = stack.problem {
            text.push_str(&format!(" no stack, {problem}"));
            continue;
        }
        let twin = stacks[..at].iter().find(|other| !other.frames.is_empty() && other.frames == stack.frames);
        if let Some(twin) = twin {
            text.push_str(&format!(" the same stack as thread {}", twin.id));
            continue;
        }
        for (index, address) in stack.frames.iter().enumerate() {
            text.push('\n');
            text.push_str(&frame_text(index, *address, modules, symbols));
        }
    }
    text
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use peebify_helpers::common::cmdline::quote_always;

    use super::{image_is_under, rewrite_subst, verify_helper, *};

    // ------------ Process Utilities Tests ------------

    fn helper_copy(name: &str, bytes: &[u8]) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("peebify-verify-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        (dir, path)
    }

    fn digest(bytes: &[u8]) -> [u8; 32] {
        use sha2::Digest;
        sha2::Sha256::digest(bytes).as_slice().try_into().unwrap()
    }

    #[test]
    fn a_helper_is_accepted_only_when_its_hash_matches_its_table_entry() {
        let bytes = b"MZ peebify test helper".to_vec();
        let (dir, path) = helper_copy("peebify-test-helper.exe", &bytes);
        let table = [("peebify-test-helper.exe", digest(&bytes))];
        assert!(verify_helper(&path, &table).is_ok());

        let mut flipped = bytes.clone();
        flipped[5] ^= 0x01;
        std::fs::write(&path, &flipped).unwrap();
        let changed = verify_helper(&path, &table).err().expect("a changed helper is refused");
        assert!(changed.starts_with("peebify-test-helper.exe does not match"), "{changed}");
        assert!(!changed.contains(&*dir.to_string_lossy()), "{changed}");

        let unknown = verify_helper(&path, &[("peebify-other-helper.exe", digest(&flipped))])
            .err()
            .expect("a helper missing from the table is refused");
        assert!(unknown.starts_with("peebify-test-helper.exe is not a helper"), "{unknown}");
        assert!(verify_helper(&path, &[]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_debug_build_hands_helpers_the_checksum_of_the_dll_on_disk() {
        let (dir, path) = helper_copy("peebify_shader_recorder.dll", b"abc");
        let sum = super::hook_dll_sha256(&path).unwrap();
        let missing = super::hook_dll_sha256(&dir.join("peebify_helpers.dll"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(sum, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(missing.is_err());
        let build = include_str!("../../../build.rs");
        for name in [peebify_helpers::fps::shared::STUB_NAME, peebify_helpers::shaders::session::DLL_NAME] {
            assert!(build.contains(&format!("{name:?}")), "{name} is loaded by a helper but the build never hashes it");
        }
    }

    #[test]
    fn every_helper_started_as_administrator_is_one_the_build_expects() {
        let callers = [
            crate::backend::shaders::gpu::GPU_TOOL,
            peebify_helpers::mods::EXE_NAME,
            crate::backend::shaders::recorder::HELPER,
        ];
        for name in callers {
            assert!(super::HELPER_NAMES.contains(&name), "{name} is started as administrator but the build does not expect it");
        }
        let refused = super::verified_helper(std::path::Path::new(r"C:\Peebify\resources\peebify-unlisted.exe"))
            .err()
            .expect("a helper the build does not expect is refused in every build");
        assert!(refused.starts_with("peebify-unlisted.exe is not a helper"), "{refused}");
    }

    #[test]
    fn the_release_script_marks_exactly_the_helpers_the_build_expects_as_elevated() {
        const RELEASE_SCRIPT: &str = include_str!("../../../../xtask/src/build_installer.rs");
        let list = RELEASE_SCRIPT
            .split("const HELPER_ARTIFACTS: &[Helper] = &[")
            .nth(1)
            .and_then(|rest| rest.split("];").next())
            .expect("build_installer.rs lists HELPER_ARTIFACTS");
        let mut marked: Vec<&str> = list
            .lines()
            .filter(|line| line.contains("elevated: true"))
            .filter_map(|line| line.split("file: \"").nth(1)?.split('"').next())
            .collect();
        let mut expected = super::HELPER_NAMES.to_vec();
        marked.sort_unstable();
        expected.sort_unstable();
        assert_eq!(marked, expected);
    }

    #[test]
    fn a_verified_helper_cannot_be_replaced_or_deleted_while_it_is_held() {
        let bytes = b"MZ peebify held helper".to_vec();
        let (dir, path) = helper_copy("peebify-held-helper.exe", &bytes);
        let held = verify_helper(&path, &[("peebify-held-helper.exe", digest(&bytes))]).expect("verified");
        let write = std::fs::OpenOptions::new().write(true).open(&path);
        assert_eq!(write.err().and_then(|e| e.raw_os_error()), Some(32));
        assert_eq!(std::fs::remove_file(&path).err().and_then(|e| e.raw_os_error()), Some(32));
        drop(held);
        assert!(std::fs::remove_file(&path).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_still_starts_a_helper_while_it_is_held() {
        use std::os::windows::process::CommandExt;

        let system = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from);
        let bytes = std::fs::read(system.join("System32").join("cmd.exe")).unwrap();
        let (dir, path) = helper_copy("peebify-held-cmd.exe", &bytes);
        let held = verify_helper(&path, &[("peebify-held-cmd.exe", digest(&bytes))]).expect("verified");
        let status = std::process::Command::new(&path)
            .args(["/d", "/c", "exit 7"])
            .creation_flags(super::CREATE_NO_WINDOW)
            .status()
            .expect("the held copy starts");
        assert_eq!(status.code(), Some(7));
        drop(held);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn launch_arguments_reach_the_program_unchanged() {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

        let args = [
            "%PATH%",
            "!USERNAME!",
            "a&b|c^d<e>f",
            r#"say "hi""#,
            r"D:\My Games\",
            "",
            "-dx11",
        ];
        let line = std::iter::once("game.exe".to_string())
            .chain(args.iter().map(|a| quote_always(a)))
            .collect::<Vec<_>>()
            .join(" ");
        let wide: Vec<u16> = line.encode_utf16().chain(std::iter::once(0)).collect();

        let mut count = 0i32;
        let argv = unsafe { CommandLineToArgvW(wide.as_ptr(), &mut count) };
        assert!(!argv.is_null());
        let parsed: Vec<String> = (1..count as usize)
            .map(|i| unsafe {
                let arg = *argv.add(i);
                let len = (0..).take_while(|&n| *arg.add(n) != 0).count();
                String::from_utf16_lossy(std::slice::from_raw_parts(arg, len))
            })
            .collect();
        unsafe { LocalFree(argv.cast()) };

        assert_eq!(parsed, args);
    }

    #[test]
    fn rewrite_subst_follows_dos_device_targets() {
        assert_eq!(
            rewrite_subst(r"S:\Games\Genshin", r"\??\C:\Subst").as_deref(),
            Some(r"C:\Subst\Games\Genshin")
        );
        assert_eq!(
            rewrite_subst(r"S:\Games", r"\??\C:\").as_deref(),
            Some(r"C:\Games")
        );
        assert_eq!(rewrite_subst("S:", r"\??\C:\").as_deref(), Some(r"C:\"));
        assert_eq!(
            rewrite_subst(r"S:\Mods", r"\??\UNC\server\share").as_deref(),
            Some(r"\\server\share\Mods")
        );
    }

    #[test]
    fn rewrite_subst_leaves_real_drives_alone() {
        assert_eq!(rewrite_subst(r"C:\Games", r"\Device\HarddiskVolume3"), None);
        assert_eq!(
            rewrite_subst(r"Z:\Mods", r"\Device\LanmanRedirector\;Z:0000\server\share"),
            None
        );
        assert_eq!(rewrite_subst(r"\\server\share\x", r"\??\C:\"), None);
        assert_eq!(rewrite_subst(r"S:relative", r"\??\C:\"), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_graceful_quit_lets_bound_helpers_outlive_the_launcher_job() {
        use windows_sys::Win32::System::JobObjects::{
            JobObjectExtendedLimitInformation, QueryInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        let limits = |job: usize| {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            let read = unsafe {
                QueryInformationJobObject(
                    job as windows_sys::Win32::Foundation::HANDLE,
                    JobObjectExtendedLimitInformation,
                    &mut info as *mut _ as *mut core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    std::ptr::null_mut(),
                )
            };
            assert_ne!(read, 0, "the job's limits are readable");
            info.BasicLimitInformation.LimitFlags
        };
        let job = super::launcher_job().expect("the launcher job is made");
        assert_eq!(limits(job), JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK);
        super::release_bound_helpers();
        assert_eq!(limits(job), JOB_OBJECT_LIMIT_BREAKAWAY_OK);
    }

    #[test]
    fn companions_only_match_inside_the_install_root() {
        let roots = [r"D:\Games\Reverse1999\".to_string(), String::new()];
        assert!(image_is_under(r"d:\games\reverse1999\UnityCrashHandler64.exe", &roots));
        assert!(image_is_under(r"\\?\D:/Games/Reverse1999/sub/ZFGameBrowser.exe", &roots));
        assert!(!image_is_under(r"D:\Games\Reverse1999 Beta\UnityCrashHandler64.exe", &roots));
        assert!(!image_is_under(r"D:\Games\Genshin\UnityCrashHandler64.exe", &roots));
        assert!(!image_is_under(r"C:\UnityCrashHandler64.exe", &[String::new()]));
    }

    // ------------ Hang Watch Tests ------------
    // The watch's steps, the function table of this test exe, and a parked thread's stack read and named from the PDB.

    fn beat(since: u64, busy_s: u64) -> Beat {
        Beat { thread_id: 7, mailbox: 1, since, busy: Duration::from_secs(busy_s) }
    }

    #[test]
    fn a_long_busy_stretch_is_asked_about_once_and_its_end_is_noticed() {
        assert_eq!(step(None, None), Step::Wait);
        assert_eq!(step(Some(beat(10, 4)), None), Step::Wait);
        assert_eq!(step(Some(beat(10, 5)), None), Step::Ask(beat(10, 5)));
        assert_eq!(step(Some(beat(10, 30)), Some(10)), Step::Wait);
        assert_eq!(step(Some(beat(99, 0)), Some(10)), Step::Answered);
        assert_eq!(step(None, Some(10)), Step::Answered);
    }

    #[inline(never)]
    fn parked_for_the_hang_watch(id: std::sync::mpsc::Sender<u32>, wake: std::sync::mpsc::Receiver<()>) {
        let _ = id.send(unsafe { GetCurrentThreadId() });
        let _ = wake.recv();
    }

    #[test]
    fn this_exe_has_a_function_table_that_finds_its_own_code() {
        let modules = modules();
        let pc = parked_for_the_hang_watch as *const () as u64;
        let module = modules.iter().find(|m| m.holds(pc)).expect("the test exe is a loaded module");
        assert!(module.count > 100);
        assert!(module.function(pc + 1).is_some());
        assert!(module.function(module.base).is_none());
    }

    #[test]
    #[cfg(target_arch = "x86_64")]
    fn a_parked_thread_is_read_named_and_let_go() {
        let (tell, heard) = std::sync::mpsc::channel();
        let (wake, woken) = std::sync::mpsc::channel();
        let parked = std::thread::Builder::new()
            .name("parked-for-test".to_string())
            .spawn(move || parked_for_the_hang_watch(tell, woken))
            .unwrap();
        let id = heard.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let modules = modules();
        let stack = capture(id, &modules);
        assert_eq!(stack.problem, None);
        assert_eq!(stack.name, "parked-for-test");
        assert!(stack.frames.len() > 3, "{:x?}", stack.frames);
        let symbols = Symbols::load();
        let beat = Beat { thread_id: id, mailbox: 1, since: 1, busy: Duration::from_secs(6) };
        let text = describe(&beat, &[stack], &modules, symbols.as_ref(), Duration::ZERO);
        assert!(text.contains("\"parked-for-test\" (the UI thread)"), "{text}");
        assert!(text.contains("parked_for_the_hang_watch"), "{text}");
        wake.send(()).unwrap();
        parked.join().unwrap();
    }
}
