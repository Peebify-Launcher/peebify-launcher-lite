// ------------ Common Helpers ------------
// What several helpers share: wide strings for Windows calls, JSON text escaping for the lines they print, and the
// one-line result the elevated GPU tool leaves for the launcher.

// ------------ The Elevated Helper ------------
// One exe does every job that needs administrator rights; the launcher names the job as its first argument.

pub const ELEVATED_EXE: &str = "peebify-elevated.exe";
pub const MODE_FPS: &str = "fps";
pub const MODE_MODS: &str = "mods";
pub const MODE_SHIM: &str = "shim";
pub const MODE_GPU: &str = "gpu";

// ------------ Error Buffer ------------
// A fixed-size error message that lives in shared memory. One side writes it, the other reads it back, and long
// text is cut on a character boundary so it never ends mid-letter.
pub mod errbuf {
    use core::sync::atomic::{AtomicU8, Ordering};

    // Empties the shared error buffer by zeroing every byte.
    pub fn clear(buffer: &[AtomicU8]) {
        for byte in buffer {
            byte.store(0, Ordering::Relaxed);
        }
    }

    // Stores the message in the buffer, cut on a character boundary and zero-filling the old tail.
    pub fn write(buffer: &[AtomicU8], message: &str) {
        let bytes = message.as_bytes();
        let mut len = bytes.len().min(buffer.len().saturating_sub(1));
        while !message.is_char_boundary(len) {
            len -= 1;
        }
        for (slot, byte) in buffer.iter().zip(&bytes[..len]) {
            slot.store(*byte, Ordering::Relaxed);
        }
        for slot in buffer[len..].iter() {
            slot.store(0, Ordering::Relaxed);
        }
    }

    // Reads the message back up to its first zero byte, replacing any broken text.
    pub fn read(buffer: &[AtomicU8]) -> String {
        let bytes: Vec<u8> = buffer
            .iter()
            .map(|b| b.load(Ordering::Relaxed))
            .take_while(|b| *b != 0)
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn buffer(len: usize) -> Vec<AtomicU8> {
            (0..len).map(|_| AtomicU8::new(0xFF)).collect()
        }

        #[test]
        fn round_trips_a_short_message() {
            let buffer = buffer(16);
            write(&buffer, "no game");
            assert_eq!(read(&buffer), "no game");
        }

        #[test]
        fn truncation_keeps_whole_characters() {
            let buffer = buffer(8);
            write(&buffer, "abcdefé");
            assert_eq!(read(&buffer), "abcdef");
            write(&buffer, "ab\u{1F600}cdef");
            assert_eq!(read(&buffer), "ab\u{1F600}c");
            write(&buffer, "\u{1F600}\u{1F600}");
            assert_eq!(read(&buffer), "\u{1F600}");
        }

        #[test]
        fn shorter_message_clears_the_old_tail() {
            let buffer = buffer(8);
            write(&buffer, "abcdefg");
            write(&buffer, "xy");
            assert_eq!(read(&buffer), "xy");
        }
    }
}

// ------------ Game Command Line ------------
// Builds the command line a helper starts a game with, quoting each argument the way CreateProcess expects, and
// explains the one start error people actually hit (a folder on a mapped or subst drive).
#[cfg(windows)]
pub mod cmdline {
    // Returns the argument as is when it needs no quotes, otherwise quoted for CreateProcess.
    pub fn quote_argument(argument: &str) -> String {
        if !argument.is_empty() && !argument.contains([' ', '\t', '"']) {
            return argument.to_string();
        }
        quote_always(argument)
    }

    // Wraps the argument in quotes, escaping inner quotes and trailing backslashes for CreateProcess.
    pub fn quote_always(argument: &str) -> String {
        let mut quoted = String::with_capacity(argument.len() + 2);
        quoted.push('"');
        let mut backslashes = 0usize;
        for character in argument.chars() {
            match character {
                '\\' => {
                    backslashes += 1;
                    quoted.push('\\');
                }
                '"' => {
                    quoted.extend(std::iter::repeat_n('\\', backslashes + 1));
                    quoted.push('"');
                    backslashes = 0;
                }
                other => {
                    backslashes = 0;
                    quoted.push(other);
                }
            }
        }
        quoted.extend(std::iter::repeat_n('\\', backslashes));
        quoted.push('"');
        quoted
    }

    // Joins the executable and its arguments into one command line, quoting each where needed.
    pub fn build_command_line(executable: &str, arguments: &[String]) -> String {
        let mut line = quote_argument(executable);
        for argument in arguments {
            line.push(' ');
            line.push_str(&quote_argument(argument));
        }
        line
    }

    // Explains a folder-not-found start error in plain words, or returns nothing for other codes.
    pub fn describe_start_error(code: u32) -> Option<&'static str> {
        matches!(code, 2 | 3 | 267).then_some(
            "Windows could not find that folder from an administrator program. If it is on a mapped \
         or subst drive letter, move it to a local drive.",
        )
    }

    #[cfg(test)]
    mod tests {
        use super::quote_argument;

        #[test]
        fn quote_argument_doubles_backslashes_before_the_closing_quote() {
            assert_eq!(quote_argument(r"D:\my logs\"), r#""D:\my logs\\""#);
            assert_eq!(quote_argument(r"D:\logs\"), r"D:\logs\");
            assert_eq!(quote_argument(""), "\"\"");
        }
    }
}

// ------------ Process And File Helpers ------------
// Finds and checks processes and windows, hooks a pinned library into a game and opens files that refuse links.
// A pinned library stays open so it cannot be swapped between its checksum and its load.
#[cfg(windows)]
pub mod process {
    use std::ffi::{CStr, OsString};
    use std::fs::File;
    use std::io::{Read, Seek};
    use std::time::{Duration, Instant};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};

    use windows_sys::core::BOOL;
    use windows_sys::Win32::Foundation::{
        CloseHandle, FILETIME, HANDLE, HMODULE, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT, NTSTATUS, WPARAM,
    };
    use windows_sys::Win32::Security::Cryptography::{BCRYPT_ALG_HANDLE, BCRYPT_SHA256_ALG_HANDLE};
    use windows_sys::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, VOLUME_NAME_DOS, VOLUME_NAME_GUID, VOLUME_NAME_NT,
    };
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LoadLibraryW, LOAD_LIBRARY_SEARCH_SYSTEM32,
    };
    use windows_sys::Win32::System::SystemInformation::IMAGE_FILE_MACHINE_UNKNOWN;
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetExitCodeProcess, GetProcessTimes, IsWow64Process2, OpenProcess, OpenProcessToken,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible, PostThreadMessageW,
        SendMessageTimeoutW, SetWindowsHookExW, UnhookWindowsHookEx, SMTO_ABORTIFHUNG, SMTO_BLOCK, WH_GETMESSAGE,
    };

    use super::wide;

    const STILL_ACTIVE: u32 = 259;
    const ATTACH_TIMEOUT: Duration = Duration::from_secs(20);
    const ATTACH_POLL: Duration = Duration::from_millis(250);
    const WM_NULL: u32 = 0;
    const ANSWER_WAIT_MS: u32 = 1000;

    type HookProcedure = unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT;

    // Returns the session the process runs in, or nothing when Windows will not say.
    fn session_of(pid: u32) -> Option<u32> {
        let mut session = 0u32;
        (unsafe { ProcessIdToSessionId(pid, &mut session) } != 0).then_some(session)
    }

    // Tells whether another process shares setup's session, counting all when setup's own is unknown.
    fn in_own_session(own: Option<u32>, other: Option<u32>) -> bool {
        match own {
            Some(own) => other == Some(own),
            None => true,
        }
    }

    // Lists every running process as its exe name, id and parent id, empty when the snapshot fails.
    pub fn list_processes() -> Vec<(String, u32, u32)> {
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
        if snapshot == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = Vec::new();
        if unsafe { Process32FirstW(snapshot, &mut entry) } != 0 {
            loop {
                let end = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
                found.push((name, entry.th32ProcessID, entry.th32ParentProcessID));
                if unsafe { Process32NextW(snapshot, &mut entry) } == 0 {
                    break;
                }
            }
        }
        unsafe { CloseHandle(snapshot) };
        found
    }

    // Finds the ids of processes with this exe name, ignoring case, in our own session only.
    pub fn find_processes(name: &str) -> Vec<u32> {
        let own_session = session_of(std::process::id());
        list_processes()
            .into_iter()
            .filter(|(exe, pid, _)| {
                exe.eq_ignore_ascii_case(name) && in_own_session(own_session, session_of(*pid))
            })
            .map(|(_, pid, _)| pid)
            .collect()
    }

    // Normalizes a path for comparison: backslashes, lower case, no verbatim prefix or trailing slash.
    fn comparable_path(path: &str) -> String {
        let path = path.replace('/', "\\").to_lowercase();
        let path = path.strip_prefix(r"\\?\").unwrap_or(&path);
        path.trim_end_matches('\\').to_string()
    }

    // Tells whether the image path lies strictly inside one of the given root folders.
    pub fn image_inside(image: &str, roots: &[String]) -> bool {
        let image = comparable_path(image);
        roots.iter().map(|root| comparable_path(root)).any(|root| {
            let below = image.strip_prefix(root.as_str()).is_some_and(|rest| rest.len() > 1 && rest.starts_with('\\'));
            !root.is_empty() && below
        })
    }

    // Returns the root folder as given plus its resolved real path, for matching process images.
    pub fn root_forms(root: &Path) -> Vec<String> {
        let mut forms = vec![root.to_string_lossy().to_string()];
        if let Ok(real) = std::fs::canonicalize(root) {
            forms.push(real.to_string_lossy().to_string());
        }
        forms
    }

    // Returns the full path of the process's exe, or nothing when it cannot be opened.
    pub fn image_path_of(pid: u32) -> Option<String> {
        use windows_sys::Win32::System::Threading::QueryFullProcessImageNameW;
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return None;
        }
        let mut buffer = vec![0u16; 32_768];
        let mut size = buffer.len() as u32;
        let read = unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut size) } != 0;
        unsafe { CloseHandle(handle) };
        read.then(|| String::from_utf16_lossy(&buffer[..size as usize]))
    }

    // Finds processes with this exe name inside the roots, keeping those whose path cannot be read.
    pub fn find_processes_under(name: &str, roots: &[String]) -> Vec<u32> {
        find_processes(name)
            .into_iter()
            .filter(|&pid| roots.is_empty() || image_path_of(pid).is_none_or(|image| image_inside(&image, roots)))
            .collect()
    }

    // Lists the visible top-level windows that belong to the process.
    pub fn visible_windows_of(pid: u32) -> Vec<HWND> {
        struct Search {
            pid: u32,
            found: Vec<HWND>,
        }

        unsafe extern "system" fn collect(window: HWND, param: LPARAM) -> BOOL {
            let search = &mut *(param as *mut Search);
            let mut owner = 0u32;
            GetWindowThreadProcessId(window, &mut owner);
            if owner == search.pid && IsWindowVisible(window) != 0 {
                search.found.push(window);
            }
            1
        }

        let mut search = Search {
            pid,
            found: Vec::new(),
        };
        unsafe { EnumWindows(Some(collect), &mut search as *mut Search as LPARAM) };
        search.found
    }

    pub const UNITY_WINDOW: &str = "UnityWndClass";

    pub struct GameWindow {
        pub handle: isize,
        pub thread: u32,
        pub class: String,
        pub matched: bool,
        pub windows: usize,
    }

    // Finds the process's Unity game window, or its first visible window when there is none.
    pub fn game_window(pid: u32) -> Option<GameWindow> {
        window_of_class(pid, UNITY_WINDOW)
    }

    // Picks the window with the wanted class, else the first one, telling whether the class matched.
    pub fn pick_window(classes: &[String], wanted: &str) -> Option<(usize, bool)> {
        match classes.iter().position(|class| class == wanted) {
            Some(at) => Some((at, true)),
            None => (!classes.is_empty()).then_some((0, false)),
        }
    }

    // Finds the process's window of the wanted class, falling back to its first visible window.
    pub fn window_of_class(pid: u32, wanted: &str) -> Option<GameWindow> {
        let windows = visible_windows_of(pid);
        let classes: Vec<String> = windows
            .iter()
            .map(|window| {
                let mut class = [0u16; 64];
                let length = unsafe { GetClassNameW(*window, class.as_mut_ptr(), class.len() as i32) };
                String::from_utf16_lossy(&class[..length.max(0) as usize])
            })
            .collect();
        let (at, matched) = pick_window(&classes, wanted)?;
        let mut owner = 0u32;
        let thread = unsafe { GetWindowThreadProcessId(windows[at], &mut owner) };
        (thread != 0 && owner == pid).then(|| GameWindow {
            handle: windows[at] as isize,
            thread,
            class: classes[at].clone(),
            matched,
            windows: windows.len(),
        })
    }

    // Tells whether the window answers a message within a second, so its thread is taking messages.
    pub fn answers(handle: isize) -> bool {
        let mut result = 0usize;
        let flags = SMTO_ABORTIFHUNG | SMTO_BLOCK;
        unsafe { SendMessageTimeoutW(handle as HWND, WM_NULL, 0, 0, flags, ANSWER_WAIT_MS, &mut result) != 0 }
    }

    // Returns the thread that owns the game's window, or nothing when it has no window yet.
    pub fn game_window_thread(pid: u32) -> Option<u32> {
        game_window(pid).map(|window| window.thread)
    }

    // Tells whether this process runs as administrator.
    pub fn is_elevated() -> bool {
        process_elevated(unsafe { GetCurrentProcess() }) == Some(true)
    }

    // Tells whether the process runs elevated, or nothing when its token cannot be read.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn process_elevated(process: HANDLE) -> Option<bool> {
        let mut token: HANDLE = std::ptr::null_mut();
        if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut size = 0u32;
        let read = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                &mut elevation as *mut TOKEN_ELEVATION as *mut std::ffi::c_void,
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut size,
            )
        };
        unsafe { CloseHandle(token) };
        (read != 0).then_some(elevation.TokenIsElevated != 0)
    }

    // Tells whether the process is a 32-bit one running under WOW64, or nothing on failure.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn is_wow64(process: HANDLE) -> Option<bool> {
        let (mut machine, mut native) = (0u16, 0u16);
        let read = unsafe { IsWow64Process2(process, &mut machine, &mut native) };
        (read != 0).then_some(machine != IMAGE_FILE_MACHINE_UNKNOWN)
    }

    // Returns this process user's SID as text, or nothing when it cannot be read.
    pub fn user_sid() -> Option<String> {
        use windows_sys::Win32::Foundation::LocalFree;
        use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
        use windows_sys::Win32::Security::{TokenUser, TOKEN_USER};

        let mut token: HANDLE = std::ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        let mut buffer = vec![0u64; 64];
        let mut size = 0u32;
        let read = unsafe {
            GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), (buffer.len() * 8) as u32, &mut size)
        };
        unsafe { CloseHandle(token) };
        if read == 0 {
            return None;
        }
        let sid = unsafe { (*(buffer.as_ptr() as *const TOKEN_USER)).User.Sid };
        let mut text: *mut u16 = std::ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 || text.is_null() {
            return None;
        }
        let len = (0..).take_while(|i| unsafe { *text.add(*i) } != 0).count();
        let sid = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
        unsafe { LocalFree(text.cast()) };
        Some(sid)
    }

    pub struct Hook<'a> {
        pub library: &'a PinnedLibrary,
        pub export: &'a CStr,
        pub who: &'a str,
    }

    impl Hook<'_> {
        // Hooks the pinned library into the game's window thread and waits until its code reports in.
        pub fn attach(
            &self,
            thread: u32,
            process: HANDLE,
            hooked: impl FnOnce(),
            attached: impl Fn() -> bool,
            called_off: impl Fn() -> bool,
        ) -> Result<(), String> {
            let who = self.who;
            let failed = |error: std::io::Error| format!("Could not load {} ({error}).", self.library.path().display());
            let module = self.library.load().map_err(failed)?;
            let Some(procedure) = (unsafe { GetProcAddress(module, self.export.as_ptr() as *const u8) }) else {
                return Err(format!("The {who} is missing its hook procedure."));
            };
            let procedure = unsafe { std::mem::transmute::<RawExport, HookProcedure>(procedure) };
            let hook = unsafe { SetWindowsHookExW(WH_GETMESSAGE, Some(procedure), module, thread) };
            if hook.is_null() {
                return Err(format!(
                    "Windows would not let the {who} attach to the game ({}).",
                    std::io::Error::last_os_error()
                ));
            }
            hooked();

            let deadline = Instant::now() + ATTACH_TIMEOUT;
            let mut ready = false;
            while !ready {
                unsafe { PostThreadMessageW(thread, WM_NULL, 0, 0) };
                std::thread::sleep(ATTACH_POLL);
                ready = attached();
                if !ready && (Instant::now() >= deadline || !is_running(process) || called_off()) {
                    break;
                }
            }
            unsafe { UnhookWindowsHookEx(hook) };
            if ready {
                Ok(())
            } else {
                Err(format!("The {who} attached to the game but its code never started running."))
            }
        }
    }

    // Tells whether the process has not exited yet.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn is_running(process: HANDLE) -> bool {
        let mut code = 0u32;
        unsafe { GetExitCodeProcess(process, &mut code) != 0 && code == STILL_ACTIVE }
    }

    // Tells whether a process with this id is still running.
    pub fn process_alive(pid: u32) -> bool {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let alive = is_running(handle);
        unsafe { CloseHandle(handle) };
        alive
    }

    // Returns when the process was created, as file time ticks, or nothing when unknown.
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn process_created(process: HANDLE) -> Option<u64> {
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        let read = unsafe { GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user) };
        let ticks = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        (read != 0 && ticks != 0).then_some(ticks)
    }

    // Tells whether the process is still running and is the same one, by its creation time.
    pub fn alive_since(pid: u32, created: u64) -> bool {
        if pid == 0 {
            return false;
        }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let alive = is_running(handle) && (created == 0 || process_created(handle) == Some(created));
        unsafe { CloseHandle(handle) };
        alive
    }

    pub struct PinnedLibrary {
        file: File,
        path: PathBuf,
    }

    impl PinnedLibrary {
        // Opens the library and holds it so no one can change it, recording its real final path.
        pub fn open(path: &Path) -> std::io::Result<PinnedLibrary> {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ)
                .open(path)?;
            if !file.metadata()?.is_file() {
                return Err(std::io::Error::other("it is not a file"));
            }
            let path = final_path(&file)?;
            Ok(PinnedLibrary { file, path })
        }

        // Returns the real path the pinned library was opened at.
        pub fn path(&self) -> &Path {
            &self.path
        }

        // Opens and holds the library, refusing it unless its SHA-256 is the one this Peebify was built with.
        pub fn open_checked(path: &Path, expected: &[u8; 32]) -> Result<PinnedLibrary, String> {
            let pinned = PinnedLibrary::open(path)
                .map_err(|error| format!("Could not open {} ({error}).", path.display()))?;
            let found = pinned
                .sha256()
                .map_err(|error| format!("Could not read {} to check it ({error}).", pinned.path().display()))?;
            if found != *expected {
                return Err(format!(
                    "{} does not match this version of Peebify (expected {}, found {}). Reinstall Peebify to \
                     restore it.",
                    pinned.path().display(),
                    super::sha256_hex(expected),
                    super::sha256_hex(&found)
                ));
            }
            Ok(pinned)
        }

        // Reads the whole pinned file from its held handle.
        pub fn contents(&self) -> std::io::Result<Vec<u8>> {
            let mut file = &self.file;
            file.rewind()?;
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            Ok(bytes)
        }

        // Hashes the whole pinned file with SHA-256 through Windows' own crypto library.
        pub fn sha256(&self) -> std::io::Result<[u8; 32]> {
            sha256_of(&self.contents()?)
        }

        // Loads the pinned library by its real path and returns its module handle.
        pub fn load(&self) -> std::io::Result<HMODULE> {
            let path: Vec<u16> = self
                .path
                .as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let module = unsafe { LoadLibraryW(path.as_ptr()) };
            if module.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            Ok(module)
        }
    }

    // Hashes the bytes with SHA-256 through Windows' own crypto library.
    pub fn sha256_of(bytes: &[u8]) -> std::io::Result<[u8; 32]> {
        let length = u32::try_from(bytes.len()).map_err(|_| std::io::Error::other("it is too large to check"))?;
        let hash = bcrypt_hash()?;
        let mut digest = [0u8; 32];
        let status = unsafe {
            hash(
                BCRYPT_SHA256_ALG_HANDLE,
                std::ptr::null(),
                0,
                bytes.as_ptr(),
                length,
                digest.as_mut_ptr(),
                digest.len() as u32,
            )
        };
        if status < 0 {
            return Err(std::io::Error::other(format!("Windows could not hash it (status {status:#010x})")));
        }
        Ok(digest)
    }

    // Reads the file's attributes and link count through its open handle.
    fn handle_info(file: &File) -> std::io::Result<BY_HANDLE_FILE_INFORMATION> {
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(info)
    }

    // Normalizes a path for comparison, dropping verbatim prefixes, trailing slashes and case.
    fn path_key(path: &Path) -> String {
        let text = path.to_string_lossy().replace('/', "\\");
        let text = match text.strip_prefix(r"\\?\UNC\") {
            Some(rest) => format!(r"\\{rest}"),
            None => text.strip_prefix(r"\\?\").unwrap_or(&text).to_string(),
        };
        text.trim_end_matches('\\').to_lowercase()
    }

    // Opens the file's folder and fails when the folder is a link or resolves elsewhere.
    fn checked_folder(path: &Path) -> std::io::Result<(File, PathBuf, OsString)> {
        let redirected = || std::io::Error::other("its folder is a link or does not match its path");
        let name = path
            .file_name()
            .ok_or_else(|| std::io::Error::other("it has no file name"))?
            .to_os_string();
        let path = std::path::absolute(path)?;
        let parent = path
            .parent()
            .ok_or_else(|| std::io::Error::other("it has no folder"))?;

        let folder = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(parent)?;
        let folder_info = handle_info(&folder)?;
        let folder_path = final_path(&folder)?;
        if folder_info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || path_key(&folder_path) != path_key(parent)
        {
            return Err(redirected());
        }
        Ok((folder, folder_path, name))
    }

    // Opens or creates the file for reading and writing, refusing links and redirected folders.
    pub fn open_unlinked(path: &Path) -> std::io::Result<File> {
        let (folder, folder_path, name) = checked_folder(path)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(folder_path.join(&name))?;
        let info = handle_info(&file)?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || info.nNumberOfLinks != 1
            || path_key(&final_path(&file)?) != path_key(&folder_path.join(&name))
        {
            return Err(std::io::Error::other("it is a link to another file"));
        }
        drop(folder);
        Ok(file)
    }

    // Opens the log file safely like other unlinked files and empties it.
    pub fn create_log_file(path: &Path) -> std::io::Result<File> {
        let file = open_unlinked(path)?;
        file.set_len(0)?;
        Ok(file)
    }

    // Renames the file inside its folder, refusing when the folder is a link or redirected.
    pub fn rename_unlinked(path: &Path, new_name: &std::ffi::OsStr) -> std::io::Result<()> {
        let (folder, folder_path, name) = checked_folder(path)?;
        std::fs::rename(folder_path.join(name), folder_path.join(new_name))?;
        drop(folder);
        Ok(())
    }

    type BCryptHashFn = unsafe extern "system" fn(
        BCRYPT_ALG_HANDLE,
        *const u8,
        u32,
        *const u8,
        u32,
        *mut u8,
        u32,
    ) -> NTSTATUS;
    type RawExport = unsafe extern "system" fn() -> isize;

    // Loads BCryptHash from the system's own bcrypt library.
    fn bcrypt_hash() -> std::io::Result<BCryptHashFn> {
        let name = wide("bcrypt.dll");
        let module = unsafe {
            LoadLibraryExW(
                name.as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let export = unsafe { GetProcAddress(module, c"BCryptHash".as_ptr() as *const u8) }
            .ok_or_else(|| std::io::Error::other("bcrypt.dll has no BCryptHash"))?;
        Ok(unsafe { std::mem::transmute::<RawExport, BCryptHashFn>(export) })
    }

    // Returns the real path Windows has for the open file, trying drive, volume and device names.
    fn final_path(file: &File) -> std::io::Result<PathBuf> {
        let path = match final_name(file, VOLUME_NAME_DOS) {
            Ok(path) => without_verbatim_prefix(&path),
            Err(error) => match final_name(file, VOLUME_NAME_GUID) {
                Ok(path) => path,
                Err(_) => {
                    let device = final_name(file, VOLUME_NAME_NT).map_err(|_| error)?;
                    r"\\?\GLOBALROOT".encode_utf16().chain(device).collect()
                }
            },
        };
        Ok(PathBuf::from(OsString::from_wide(&path)))
    }

    // Asks Windows for the open file's final path in the given volume form, growing the buffer as needed.
    fn final_name(file: &File, volume: u32) -> std::io::Result<Vec<u16>> {
        let handle = file.as_raw_handle() as HANDLE;
        let mut buffer = vec![0u16; 512];
        loop {
            let length = unsafe {
                GetFinalPathNameByHandleW(
                    handle,
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    FILE_NAME_NORMALIZED | volume,
                )
            } as usize;
            if length == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if length < buffer.len() {
                buffer.truncate(length);
                return Ok(buffer);
            }
            buffer.resize(length, 0);
        }
    }

    // Drops the verbatim prefix from a drive or network path when the short form still fits.
    fn without_verbatim_prefix(path: &[u16]) -> Vec<u16> {
        const MAX_PATH: usize = 260;
        let utf16 = |text: &str| -> Vec<u16> { text.encode_utf16().collect() };
        let (verbatim, unc) = (utf16(r"\\?\"), utf16(r"\\?\UNC\"));
        let short = if path.starts_with(&unc) {
            [&utf16(r"\\")[..], &path[unc.len()..]].concat()
        } else if path.starts_with(&verbatim) && path.get(verbatim.len() + 1) == Some(&(b':' as u16)) {
            path[verbatim.len()..].to_vec()
        } else {
            return path.to_vec();
        };
        if short.len() < MAX_PATH {
            short
        } else {
            path.to_vec()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_process_is_only_the_same_one_while_its_creation_time_matches() {
            let created = process_created(unsafe { GetCurrentProcess() }).expect("a process has a creation time");
            let pid = std::process::id();
            assert!(alive_since(pid, created));
            assert!(!alive_since(pid, created + 1), "the pid was reused by another process");
            assert!(alive_since(pid, 0), "an unknown creation time falls back to the pid");
            assert!(!alive_since(0, created));
        }

        #[test]
        fn this_64_bit_test_runs_outside_wow64_and_its_elevation_is_read() {
            let own = unsafe { GetCurrentProcess() };
            assert_eq!(is_wow64(own), Some(false));
            assert_eq!(process_elevated(own), Some(is_elevated()));
        }

        fn scratch(test: &str) -> PathBuf {
            let folder =
                std::env::temp_dir().join(format!("peebify-helpers-{test}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder).unwrap();
            folder
        }

        fn utf16(text: &str) -> Vec<u16> {
            text.encode_utf16().collect()
        }

        #[test]
        fn pinned_library_cannot_be_changed_or_moved() {
            let folder = scratch("pinned");
            let path = folder.join("library.dll");
            std::fs::write(&path, b"abc").unwrap();

            let pinned = PinnedLibrary::open(&path).unwrap();
            assert!(std::fs::OpenOptions::new().write(true).open(&path).is_err());
            assert!(std::fs::remove_file(&path).is_err());
            assert!(std::fs::rename(&path, folder.join("moved.dll")).is_err());
            let mut renamed = folder.clone().into_os_string();
            renamed.push("-renamed");
            assert!(std::fs::rename(&folder, &renamed).is_err());

            assert!(pinned.path().is_absolute());
            assert!(pinned.path().ends_with("library.dll"));
            assert_eq!(
                pinned.sha256().unwrap(),
                [
                    0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                    0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                    0xf2, 0x00, 0x15, 0xad,
                ]
            );
            assert_eq!(pinned.sha256().unwrap(), pinned.sha256().unwrap());

            drop(pinned);
            std::fs::rename(&path, folder.join("moved.dll")).unwrap();
            let _ = std::fs::remove_dir_all(&folder);
        }

        #[test]
        fn pinned_library_loads_while_held() {
            use windows_sys::Win32::Foundation::FreeLibrary;

            let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
            let folder = scratch("load");
            let path = folder.join("pinned-version.dll");
            std::fs::copy(system.join("System32").join("version.dll"), &path).unwrap();

            let pinned = PinnedLibrary::open(&path).unwrap();
            let module = pinned.load().unwrap();
            let export =
                unsafe { GetProcAddress(module, c"GetFileVersionInfoSizeW".as_ptr() as *const u8) };
            assert!(export.is_some());
            unsafe { FreeLibrary(module) };
            drop(pinned);
            let _ = std::fs::remove_dir_all(&folder);
        }

        #[test]
        fn fallback_path_forms_load() {
            use windows_sys::Win32::Foundation::FreeLibrary;

            let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
            let folder = scratch("volume");
            for (index, volume) in [VOLUME_NAME_GUID, VOLUME_NAME_NT].into_iter().enumerate() {
                let path = folder.join(format!("pinned-version-{index}.dll"));
                std::fs::copy(system.join("System32").join("version.dll"), &path).unwrap();
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(FILE_SHARE_READ)
                    .open(&path)
                    .unwrap();
                let name = final_name(&file, volume).unwrap();
                let name = if volume == VOLUME_NAME_NT {
                    [utf16(r"\\?\GLOBALROOT"), name].concat()
                } else {
                    assert!(name.starts_with(&utf16(r"\\?\Volume{")));
                    name
                };
                let pinned = PinnedLibrary {
                    file,
                    path: PathBuf::from(OsString::from_wide(&name)),
                };
                let module = pinned.load().unwrap();
                unsafe { FreeLibrary(module) };
                drop(pinned);
            }
            let _ = std::fs::remove_dir_all(&folder);
        }

        #[test]
        fn links_resolve_to_their_target_and_folders_are_refused() {
            let folder = scratch("link");
            let target = folder.join("real.dll");
            std::fs::write(&target, b"abc").unwrap();
            let link = folder.join("link.dll");
            if std::os::windows::fs::symlink_file(&target, &link).is_ok() {
                let pinned = PinnedLibrary::open(&link).unwrap();
                assert!(pinned.path().ends_with("real.dll"));
                assert!(std::fs::rename(&target, folder.join("moved.dll")).is_err());
            }
            assert!(PinnedLibrary::open(&folder).is_err());
            let _ = std::fs::remove_dir_all(&folder);
        }

        #[test]
        fn log_file_is_created_and_truncated_in_a_plain_folder() {
            use std::io::Write;
            let folder = scratch("log-plain");
            let path = folder.join("mod-loader.log");
            std::fs::write(&path, b"old contents").unwrap();
            let mut file = create_log_file(&path).unwrap();
            writeln!(file, "new").unwrap();
            drop(file);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), "new\n");
            let slashed = PathBuf::from(path.to_string_lossy().replace('\\', "/"));
            assert!(create_log_file(&slashed).is_ok());
            let _ = std::fs::remove_dir_all(&folder);
        }

        #[test]
        fn log_file_refuses_a_hard_link_and_leaves_its_target_alone() {
            let folder = scratch("log-link");
            let target = folder.join("protected.dll");
            std::fs::write(&target, b"keep me").unwrap();
            let path = folder.join("mod-loader.log");
            std::fs::hard_link(&target, &path).unwrap();
            assert!(create_log_file(&path).is_err());
            assert_eq!(std::fs::read(&target).unwrap(), b"keep me");
            let _ = std::fs::remove_dir_all(&folder);
        }

        #[test]
        fn log_file_refuses_a_junctioned_folder() {
            let folder = scratch("log-junction");
            let real = folder.join("real");
            std::fs::create_dir_all(&real).unwrap();
            std::fs::write(real.join("mod-loader.log"), b"keep me").unwrap();
            let junction = folder.join("logs");
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&junction)
                .arg(&real)
                .output()
                .is_ok_and(|out| out.status.success());
            if made {
                assert!(create_log_file(&junction.join("mod-loader.log")).is_err());
                assert_eq!(std::fs::read(real.join("mod-loader.log")).unwrap(), b"keep me");
            }
            let _ = std::fs::remove_dir_all(&folder);
        }

        #[test]
        fn an_unlinked_open_keeps_what_the_file_holds_and_refuses_links_and_junctioned_folders() {
            use std::io::Write;
            let folder = scratch("unlinked");
            let path = folder.join("recording.pack");
            std::fs::write(&path, b"kept").unwrap();
            let mut file = open_unlinked(&path).unwrap();
            let mut held = Vec::new();
            file.read_to_end(&mut held).unwrap();
            assert_eq!(held, b"kept");
            file.write_all(b" and more").unwrap();
            drop(file);
            assert_eq!(std::fs::read(&path).unwrap(), b"kept and more");
            assert!(open_unlinked(&folder.join("new.pack")).unwrap().metadata().unwrap().len() == 0);

            let target = folder.join("protected.dll");
            std::fs::write(&target, b"keep me").unwrap();
            std::fs::hard_link(&target, folder.join("linked.pack")).unwrap();
            assert!(open_unlinked(&folder.join("linked.pack")).is_err());
            assert!(rename_unlinked(&path, std::ffi::OsStr::new("recording.pack.bad")).is_ok());
            assert_eq!(std::fs::read(folder.join("recording.pack.bad")).unwrap(), b"kept and more");

            let real = folder.join("real");
            std::fs::create_dir_all(&real).unwrap();
            std::fs::write(real.join("recording.pack"), b"keep me").unwrap();
            let junction = folder.join("shaders");
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&junction)
                .arg(&real)
                .output()
                .is_ok_and(|out| out.status.success());
            if made {
                assert!(open_unlinked(&junction.join("recording.pack")).is_err());
                let moved =
                    rename_unlinked(&junction.join("recording.pack"), std::ffi::OsStr::new("recording.pack.bad"));
                assert!(moved.is_err());
                assert_eq!(std::fs::read(real.join("recording.pack")).unwrap(), b"keep me");
            }
            let _ = std::fs::remove_dir_all(&folder);
        }

        #[test]
        fn session_filter_keeps_only_matching_sessions() {
            assert!(in_own_session(Some(1), Some(1)));
            assert!(!in_own_session(Some(1), Some(0)));
            assert!(!in_own_session(Some(1), None));
            assert!(in_own_session(None, Some(0)));
            assert!(session_of(std::process::id()).is_some());
        }

        #[test]
        fn verbatim_prefixes_are_dropped_when_the_path_fits() {
            assert_eq!(
                without_verbatim_prefix(&utf16(r"\\?\C:\Peebify\a.dll")),
                utf16(r"C:\Peebify\a.dll")
            );
            assert_eq!(
                without_verbatim_prefix(&utf16(r"\\?\UNC\server\share\a.dll")),
                utf16(r"\\server\share\a.dll")
            );
            assert_eq!(
                without_verbatim_prefix(&utf16(r"\\?\Volume{1234}\a.dll")),
                utf16(r"\\?\Volume{1234}\a.dll")
            );
            assert_eq!(
                without_verbatim_prefix(&utf16(r"C:\a.dll")),
                utf16(r"C:\a.dll")
            );
            let long = format!(r"\\?\C:\{}\a.dll", "x".repeat(300));
            assert_eq!(without_verbatim_prefix(&utf16(&long)), utf16(&long));
        }

        #[test]
        fn only_a_game_exe_inside_the_install_folder_counts() {
            let roots = vec![r"D:\Games\Genshin Impact\".to_string(), "e:/real/genshin".to_string()];
            assert!(image_inside(r"D:\Games\Genshin Impact\GenshinImpact.exe", &roots));
            assert!(image_inside(r"\\?\d:\games\genshin impact\sub\GenshinImpact.exe", &roots));
            assert!(image_inside(r"E:\Real\Genshin\GenshinImpact.exe", &roots));
            assert!(!image_inside(r"D:\Games\Genshin Impact Old\GenshinImpact.exe", &roots));
            assert!(!image_inside(r"C:\Other\GenshinImpact.exe", &roots));
            assert!(!image_inside(r"D:\Games\Genshin Impact", &roots));
            assert!(!image_inside(r"C:\a.exe", &[String::new()]));
            let own = std::env::current_exe().unwrap();
            let folder = own.parent().unwrap();
            let name = own.file_name().unwrap().to_string_lossy().to_string();
            assert!(find_processes_under(&name, &root_forms(folder)).contains(&std::process::id()));
            assert!(!find_processes_under(&name, &[r"C:\Nowhere\At\All".to_string()]).contains(&std::process::id()));
        }
    }
}

// ------------ Shared Section ------------
// Named shared memory and events that link the launcher and its helpers, each helper with its own layout.
// A section an elevated process makes is writable only by elevated processes, so the user opens it read-only.
#[cfg(windows)]
pub mod section {
    use core::ffi::c_void;
    use core::marker::PhantomData;

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_ALREADY_EXISTS, ERROR_INVALID_SECURITY_DESCR, HANDLE, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetSecurityDescriptorDacl, GetSecurityDescriptorOwner, GetTokenInformation, TokenUser, ACL, PSID,
        SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ,
        FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, OpenEventW, OpenProcessToken, ResetEvent, SetEvent, WaitForSingleObject,
        SYNCHRONIZATION_SYNCHRONIZE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        MsgWaitForMultipleObjectsEx, MWMO_INPUTAVAILABLE, QS_ALLINPUT,
    };

    use super::process::is_elevated;
    use super::wide;

    const INVALID_HANDLE: HANDLE = -1isize as HANDLE;

    // Returns the current process user's SID as text, or nothing when Windows will not tell.
    fn current_user_sid() -> Option<String> {
        let mut token: HANDLE = core::ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        let mut size = 0u32;
        unsafe { GetTokenInformation(token, TokenUser, core::ptr::null_mut(), 0, &mut size) };
        let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(1)];
        let read = unsafe {
            GetTokenInformation(token, TokenUser, buffer.as_mut_ptr() as *mut c_void, size, &mut size)
        };
        unsafe { CloseHandle(token) };
        if read == 0 {
            return None;
        }
        let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
        let mut text: *mut u16 = core::ptr::null_mut();
        if unsafe { ConvertSidToStringSidW(user.User.Sid, &mut text) } == 0 || text.is_null() {
            return None;
        }
        let length = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
        let sid = String::from_utf16_lossy(unsafe { core::slice::from_raw_parts(text, length) });
        unsafe { LocalFree(text as *mut c_void) };
        Some(sid)
    }

    const USER_QUERY_MAP_WRITE_READ: &str = "0x7";
    const USER_QUERY_MAP_READ: &str = "0x5";

    // Builds the security descriptor text, giving the user read-only access when the creator is elevated.
    fn user_sddl(user_sid: &str, elevated: bool) -> String {
        let (rights, label) = if elevated {
            (USER_QUERY_MAP_READ, "HI")
        } else {
            (USER_QUERY_MAP_WRITE_READ, "ME")
        };
        format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;{rights};;;{user_sid})S:(ML;;NW;;;{label})")
    }

    pub struct Access {
        descriptor: *mut c_void,
        attributes: SECURITY_ATTRIBUTES,
    }

    impl Access {
        // Builds the access rules for a section open to the current user, or nothing if that fails.
        fn for_current_user() -> Option<Self> {
            Self::from_sddl(&user_sddl(&current_user_sid()?, is_elevated()))
        }

        // Turns descriptor text into security attributes for creating an object, or nothing if it is invalid.
        pub fn from_sddl(sddl: &str) -> Option<Self> {
            let sddl = wide(sddl);
            let mut descriptor = core::ptr::null_mut();
            let converted = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl.as_ptr(),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    core::ptr::null_mut(),
                )
            };
            if converted == 0 || descriptor.is_null() {
                return None;
            }
            Some(Self {
                descriptor,
                attributes: SECURITY_ATTRIBUTES {
                    nLength: core::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: descriptor,
                    bInheritHandle: 0,
                },
            })
        }

        // Returns the security attributes that carry these access rules, for creating an object with them.
        pub fn attributes(&self) -> *const SECURITY_ATTRIBUTES {
            &self.attributes
        }

        // Returns the descriptor's owner and access list, or nothing when it does not name both.
        pub fn owner_and_dacl(&self) -> Option<(PSID, *const ACL)> {
            let (mut owner, mut dacl): (PSID, *mut ACL) = (core::ptr::null_mut(), core::ptr::null_mut());
            let (mut defaulted, mut present) = (0, 0);
            let read = unsafe {
                GetSecurityDescriptorOwner(self.descriptor, &mut owner, &mut defaulted) != 0
                    && GetSecurityDescriptorDacl(self.descriptor, &mut present, &mut dacl, &mut defaulted) != 0
            };
            (read && present != 0 && !owner.is_null() && !dacl.is_null()).then_some((owner, dacl as *const ACL))
        }
    }

    impl Drop for Access {
        // Frees the security descriptor Windows allocated.
        fn drop(&mut self) {
            unsafe { LocalFree(self.descriptor) };
        }
    }

    pub trait Layout {
        const NAME: &'static str;
        const SIZE: usize;
        // Must set up the fresh contents of a section the first time it is created.
        fn initialize(&self);
    }

    pub struct SectionView<T: Layout> {
        mapping: HANDLE,
        view: *mut c_void,
        pub created: bool,
        pub read_only: bool,
        layout: PhantomData<T>,
    }

    unsafe impl<T: Layout> Send for SectionView<T> {}
    unsafe impl<T: Layout> Sync for SectionView<T> {}

    impl<T: Layout> SectionView<T> {
        // Creates or opens the named section with default security.
        pub fn create() -> Result<Self, u32> {
            Self::create_with(T::NAME, core::ptr::null())
        }

        // Opens the section if it exists, else creates it open to the current user, failing otherwise.
        pub fn create_for_user() -> Result<Self, u32> {
            Self::create_for_user_named(T::NAME)
        }

        // Opens the section of this name if it exists, else creates it open to the current user, failing otherwise.
        pub fn create_for_user_named(name: &str) -> Result<Self, u32> {
            if let Ok(existing) = Self::open_named(name) {
                return Ok(existing);
            }
            let access = Access::for_current_user().ok_or(ERROR_INVALID_SECURITY_DESCR)?;
            Self::create_with(name, &access.attributes)
        }

        // Creates the section of this name with the given security and maps it, noting whether it was new.
        fn create_with(name: &str, attributes: *const SECURITY_ATTRIBUTES) -> Result<Self, u32> {
            let name = wide(name);
            let mapping = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE,
                    attributes,
                    PAGE_READWRITE,
                    0,
                    T::SIZE as u32,
                    name.as_ptr(),
                )
            };
            if mapping.is_null() {
                return Err(unsafe { GetLastError() });
            }
            let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
            Self::map(mapping, !existed, false)
        }

        // Opens an existing section for reading and writing.
        pub fn open() -> Result<Self, u32> {
            Self::open_with(T::NAME, false)
        }

        // Opens an existing section for reading only.
        pub fn open_read() -> Result<Self, u32> {
            Self::open_with(T::NAME, true)
        }

        // Opens the existing section of this name for reading and writing.
        pub fn open_named(name: &str) -> Result<Self, u32> {
            Self::open_with(name, false)
        }

        // Opens the existing section of this name for reading only.
        pub fn open_read_named(name: &str) -> Result<Self, u32> {
            Self::open_with(name, true)
        }

        // Opens an existing section of this name with read or read-write access and maps it.
        fn open_with(name: &str, read_only: bool) -> Result<Self, u32> {
            let name = wide(name);
            let mapping = unsafe { OpenFileMappingW(Self::access(read_only), 0, name.as_ptr()) };
            if mapping.is_null() {
                return Err(unsafe { GetLastError() });
            }
            Self::map(mapping, false, read_only)
        }

        // Returns the map access flags for a read-only or read-write view.
        fn access(read_only: bool) -> u32 {
            if read_only {
                FILE_MAP_READ
            } else {
                FILE_MAP_READ | FILE_MAP_WRITE
            }
        }

        // Maps a view of the section, setting up its contents when it was just created.
        fn map(mapping: HANDLE, created: bool, read_only: bool) -> Result<Self, u32> {
            let MEMORY_MAPPED_VIEW_ADDRESS { Value: view } =
                unsafe { MapViewOfFile(mapping, Self::access(read_only), 0, 0, T::SIZE) };
            if view.is_null() {
                let error = unsafe { GetLastError() };
                unsafe { CloseHandle(mapping) };
                return Err(error);
            }
            let section = Self {
                mapping,
                view,
                created,
                read_only,
                layout: PhantomData,
            };
            if created {
                section.shared().initialize();
            }
            Ok(section)
        }

        // Returns the section's contents as its layout type.
        pub fn shared(&self) -> &T {
            unsafe { &*(self.view as *const T) }
        }
    }

    impl<T: Layout> Drop for SectionView<T> {
        // Unmaps the view and closes the section handle.
        fn drop(&mut self) {
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.view });
                CloseHandle(self.mapping);
            }
        }
    }

    pub struct Signal(HANDLE);

    unsafe impl Send for Signal {}
    unsafe impl Sync for Signal {}

    impl Signal {
        // Creates or opens the named auto-reset event.
        pub fn open_or_create(name: &str) -> Result<Self, u32> {
            Self::create(name, false)
        }

        // Creates or opens the named manual-reset event, which stays raised until reset.
        pub fn manual(name: &str) -> Result<Self, u32> {
            Self::create(name, true)
        }

        // Creates or opens the named event with the given reset mode.
        fn create(name: &str, manual_reset: bool) -> Result<Self, u32> {
            let name = wide(name);
            let handle = unsafe { CreateEventW(core::ptr::null(), i32::from(manual_reset), 0, name.as_ptr()) };
            if handle.is_null() {
                return Err(unsafe { GetLastError() });
            }
            Ok(Self(handle))
        }

        // Opens a named event that must already exist, with only the right to wait on it.
        pub fn open_existing(name: &str) -> Result<Self, u32> {
            let name = wide(name);
            let handle = unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr()) };
            if handle.is_null() {
                return Err(unsafe { GetLastError() });
            }
            Ok(Self(handle))
        }

        // Raises the event to wake the other side.
        pub fn raise(&self) {
            unsafe { SetEvent(self.0) };
        }

        // Lowers a manual-reset event again.
        pub fn reset(&self) {
            unsafe { ResetEvent(self.0) };
        }

        // Waits up to the timeout and tells whether the event was raised.
        pub fn wait(&self, timeout_ms: u32) -> bool {
            unsafe { WaitForSingleObject(self.0, timeout_ms) == WAIT_OBJECT_0 }
        }

        // Waits for the event or window input, telling whether it was the event that woke it.
        pub fn wait_or_message(&self, timeout_ms: u32) -> bool {
            let woke = unsafe {
                MsgWaitForMultipleObjectsEx(1, &self.0, timeout_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            };
            woke == WAIT_OBJECT_0
        }
    }

    // Blocks until window input arrives or the timeout passes.
    pub fn wait_for_message(timeout_ms: u32) {
        unsafe {
            MsgWaitForMultipleObjectsEx(
                0,
                core::ptr::null(),
                timeout_ms,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            )
        };
    }

    impl Drop for Signal {
        // Closes the event handle.
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use core::sync::atomic::{AtomicU32, Ordering};
        use windows_sys::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
        use windows_sys::Win32::Security::DACL_SECURITY_INFORMATION;

        struct Probe(AtomicU32);

        impl Layout for Probe {
            const NAME: &'static str = "Local\\Peebify.SectionTest.ForUser";
            const SIZE: usize = 64;
            fn initialize(&self) {
                self.0.store(7, Ordering::Relaxed);
            }
        }

        #[test]
        fn the_descriptor_names_system_administrators_and_the_user_with_a_medium_label() {
            assert_eq!(
                user_sddl("S-1-5-21-1-2-3-1001", false),
                "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x7;;;S-1-5-21-1-2-3-1001)S:(ML;;NW;;;ME)"
            );
        }

        #[test]
        fn an_elevated_creator_gives_the_user_read_access_and_a_high_label() {
            let sddl = user_sddl("S-1-5-21-1-2-3-1001", true);
            assert_eq!(sddl, "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x5;;;S-1-5-21-1-2-3-1001)S:(ML;;NW;;;HI)");
            assert!(Access::from_sddl(&sddl).is_some());
        }

        #[test]
        fn the_user_is_never_given_the_right_to_change_the_descriptor() {
            for elevated in [false, true] {
                let sddl = user_sddl("S-1-5-21-1-2-3-1001", elevated);
                assert!(!sddl.contains(";;GA;;;S-1-5-21"));
            }
        }

        #[test]
        fn a_read_only_open_maps_a_section_the_user_cannot_write() {
            if is_elevated() {
                return;
            }
            let user = current_user_sid().unwrap();
            let access = Access::from_sddl(&format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x5;;;{user})")).unwrap();
            let made = SectionView::<ReadProbe>::create_with(ReadProbe::NAME, &access.attributes).unwrap();
            assert!(made.created && !made.read_only);
            assert!(SectionView::<ReadProbe>::open().is_err());
            let read = SectionView::<ReadProbe>::open_read().unwrap();
            assert!(read.read_only);
            assert_eq!(read.shared().0.load(Ordering::Relaxed), 7);
        }

        struct ReadProbe(AtomicU32);

        impl Layout for ReadProbe {
            const NAME: &'static str = "Local\\Peebify.SectionTest.ReadOnly";
            const SIZE: usize = 64;
            fn initialize(&self) {
                self.0.store(7, Ordering::Relaxed);
            }
        }

        #[test]
        fn the_current_user_gets_a_descriptor_that_windows_accepts() {
            let user = current_user_sid().expect("the process has a user");
            assert!(user.starts_with("S-1-"));
            let access = Access::for_current_user().expect("the descriptor parses");
            let mut text: *mut u16 = core::ptr::null_mut();
            let converted = unsafe {
                ConvertSecurityDescriptorToStringSecurityDescriptorW(
                    access.descriptor,
                    SDDL_REVISION_1,
                    DACL_SECURITY_INFORMATION,
                    &mut text,
                    core::ptr::null_mut(),
                )
            };
            assert_ne!(converted, 0);
            let length = (0..).take_while(|&i| unsafe { *text.add(i) } != 0).count();
            let dacl = String::from_utf16_lossy(unsafe { core::slice::from_raw_parts(text, length) });
            unsafe { LocalFree(text as *mut c_void) };
            assert!(dacl.starts_with("D:P"));
            assert!(dacl.contains(&user));
            assert!(dacl.contains(";;;SY)") && dacl.contains(";;;BA)"));
        }

        #[test]
        fn a_section_made_for_the_user_opens_again_and_keeps_its_contents() {
            let made = SectionView::<Probe>::create_for_user().unwrap();
            assert!(made.created);
            assert_eq!(made.shared().0.load(Ordering::Relaxed), 7);
            made.shared().0.store(9, Ordering::Relaxed);
            let opened = SectionView::<Probe>::open().unwrap();
            assert_eq!(opened.shared().0.load(Ordering::Relaxed), 9);
            let again = SectionView::<Probe>::create_for_user().unwrap();
            assert!(!again.created);
        }
    }
}

// Reads a 64-character hex SHA-256, or none when the text is not exactly that.
pub fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let mut digest = [0u8; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(digest)
}

// Writes a SHA-256 digest as lowercase hex.
pub fn sha256_hex(digest: &[u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

// Reads a checksum argument, failing with a message that quotes the bad text.
pub fn checksum_argument(text: String) -> Result<[u8; 32], String> {
    parse_sha256(&text).ok_or_else(|| format!("bad checksum {text}"))
}

// Turns the text into a zero-terminated wide string for Windows calls.
pub fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(core::iter::once(0)).collect()
}

// Escapes quotes, backslashes and control characters so the text fits inside a JSON string.
pub fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

// Builds the one-line JSON result with the ok flag and the escaped message.
pub fn result_line(ok: bool, message: &str) -> String {
    format!(r#"{{"ok":{ok},"message":"{}"}}"#, json_escape(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_result_line_escapes_quotes_backslashes_and_control_characters() {
        assert_eq!(result_line(true, ""), r#"{"ok":true,"message":""}"#);
        assert_eq!(
            result_line(false, "say \"hi\" in C:\\x\n\tnow\u{1}"),
            r#"{"ok":false,"message":"say \"hi\" in C:\\x\u000a\u0009now\u0001"}"#
        );
        assert_eq!(result_line(false, "caf\u{e9}"), "{\"ok\":false,\"message\":\"caf\u{e9}\"}");
        assert!(!result_line(false, "one\r\ntwo").contains(['\r', '\n']));
    }
}
