#![windows_subsystem = "windows"]

// ------------ GPU Tool ------------
// Runs as administrator to set the NVIDIA cache size, switch Automatic Shader Compilation or guard D3DSCache.
// Each run does one request and leaves one JSON result line at the path the launcher gave.

#[cfg(windows)]
mod tool {
    use std::io::Write;
    use std::path::{Path, PathBuf};

    use peebify_helpers::common::process::user_sid;
    use peebify_helpers::common::result_line;
    use peebify_helpers::shaders::nvapi::{self, AutoShader, WriteError};
    use peebify_helpers::shaders::nvosc;

    const EXIT_FAILED: i32 = 1;
    const EXIT_BAD_ARGUMENTS: i32 = 2;
    const EXIT_NEEDS_ADMINISTRATOR: i32 = 3;

    enum Request {
        CacheLimit(Option<u32>),
        AutoShader(AutoShader, String),
        Cleanup(bool),
    }

    // Reads a cache size as default, unlimited, off or a positive size in MiB, or nothing when invalid.
    fn parse(value: &str) -> Option<Option<u32>> {
        match value.to_ascii_lowercase().as_str() {
            "default" => Some(None),
            "unlimited" => Some(Some(nvapi::UNLIMITED)),
            "off" => Some(Some(0)),
            mib => mib.parse::<u32>().ok().filter(|v| *v > 0 && *v != nvapi::UNLIMITED).map(Some),
        }
    }

    // Reads one request and the result path from the command line, dropping the request on any stray flag.
    fn arguments() -> (Option<Request>, Option<PathBuf>) {
        let mut arguments = std::env::args().skip(1);
        let (mut limit, mut auto, mut sid, mut result, mut understood) = (None, None, None, None, true);
        let mut cleanup = None;
        while let Some(flag) = arguments.next() {
            match (flag.as_str(), arguments.next()) {
                ("--cache-limit", Some(value)) if limit.is_none() => limit = Some(parse(&value)),
                ("--auto-shader", Some(value)) if auto.is_none() => auto = Some(AutoShader::parse(&value)),
                ("--sid", Some(value)) if sid.is_none() => sid = Some(value),
                ("--d3dscache-cleanup", Some(value)) if cleanup.is_none() => {
                    cleanup = Some(match value.as_str() {
                        "keep" => Some(true),
                        "allow" => Some(false),
                        _ => None,
                    })
                }
                ("--result", Some(path)) if result.is_none() => result = Some(PathBuf::from(path)),
                _ => understood = false,
            }
        }
        let request = match (limit, auto, sid, cleanup) {
            (Some(limit), None, None, None) => limit.map(Request::CacheLimit),
            (None, Some(level), Some(sid), None) => level.map(|level| Request::AutoShader(level, sid)),
            (None, None, None, Some(keep)) => keep.map(Request::Cleanup),
            _ => None,
        };
        (request.filter(|_| understood), result)
    }

    // Writes the result line to a new file at the path, leaving an existing file alone.
    fn report(path: &Path, ok: bool, message: &str) {
        let Ok(mut file) = std::fs::OpenOptions::new().write(true).create_new(true).open(path) else {
            return;
        };
        let _ = file.write_all(result_line(ok, message).as_bytes());
    }

    // Saves the NVIDIA cache size and returns the exit code with a message for the launcher.
    fn cache_limit(limit: Option<u32>) -> (i32, String) {
        match nvapi::write_cache_limit(limit) {
            Ok(()) => (0, String::new()),
            Err(WriteError::NeedsAdministrator) => {
                (EXIT_NEEDS_ADMINISTRATOR, "The NVIDIA driver needs administrator rights to save the cache size.".to_string())
            }
            Err(WriteError::Failed(error)) => (EXIT_FAILED, format!("The NVIDIA driver didn't save the cache size: {error}.")),
        }
    }

    // Switches Automatic Shader Compilation for the named account, refusing when it is not the current user.
    fn auto_shader(level: AutoShader, sid: &str) -> (i32, String) {
        if let Some(why) = nvosc::account_mismatch(user_sid().as_deref(), sid) {
            return (EXIT_FAILED, why.to_string());
        }
        match nvosc::apply(level) {
            Ok(_) => (0, String::new()),
            Err(WriteError::NeedsAdministrator) => (
                EXIT_NEEDS_ADMINISTRATOR,
                "The NVIDIA driver needs administrator rights to switch Automatic Shader Compilation, so nothing was \
                 changed."
                    .to_string(),
            ),
            Err(WriteError::Failed(error)) => (EXIT_FAILED, error),
        }
    }

    // ------------ Windows' Disk Cleanup ------------
    // Windows empties D3DSCache when the handler's Autorun is 1. Keeping saves the old value beside it and sets 0.
    // Allowing puts the saved value back, or 1 when none was saved.
    const CLEANUP_HANDLER: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\VolumeCaches\D3D Shader Cache";
    const AUTORUN: &str = "Autorun";
    const SAVED: &str = "PeebifyAutorun";
    const NO_VALUE: u32 = u32::MAX;

    struct Handler(windows_sys::Win32::System::Registry::HKEY);

    impl Handler {
        // Opens Windows' disk cleanup handler for the shader cache, explaining a missing key or denied access.
        fn open() -> Result<Handler, (i32, String)> {
            use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND};
            use windows_sys::Win32::System::Registry::{
                RegOpenKeyExW, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, KEY_WOW64_64KEY,
            };
            let path = peebify_helpers::common::wide(CLEANUP_HANDLER);
            let mut key = std::ptr::null_mut();
            let access = KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_WOW64_64KEY;
            match unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, path.as_ptr(), 0, access, &mut key) } {
                0 => Ok(Handler(key)),
                ERROR_ACCESS_DENIED => Err((
                    EXIT_NEEDS_ADMINISTRATOR,
                    "Changing Windows' disk cleanup needs administrator rights.".to_string(),
                )),
                ERROR_FILE_NOT_FOUND => Err((EXIT_FAILED, "Windows' disk cleanup has no shader cache entry here.".into())),
                code => Err((EXIT_FAILED, format!("Windows' disk cleanup setting couldn't be opened ({code})."))),
            }
        }

        // Reads a number value from the handler key, or nothing when it is missing.
        fn read(&self, name: &str) -> Option<u32> {
            use windows_sys::Win32::System::Registry::{RegGetValueW, RRF_RT_REG_DWORD};
            let name = peebify_helpers::common::wide(name);
            let (mut data, mut size) = (0u32, 4u32);
            let read = unsafe {
                RegGetValueW(
                    self.0,
                    std::ptr::null(),
                    name.as_ptr(),
                    RRF_RT_REG_DWORD,
                    std::ptr::null_mut(),
                    (&mut data as *mut u32).cast(),
                    &mut size,
                )
            };
            (read == 0).then_some(data)
        }

        // Sets a number value on the handler key, or deletes it when none is given, treating already gone as done.
        fn write(&self, name: &str, value: Option<u32>) -> bool {
            use windows_sys::Win32::System::Registry::{RegDeleteValueW, RegSetValueExW, REG_DWORD};
            let wide = peebify_helpers::common::wide(name);
            match value {
                Some(value) => {
                    let bytes = value.to_le_bytes();
                    unsafe { RegSetValueExW(self.0, wide.as_ptr(), 0, REG_DWORD, bytes.as_ptr(), 4) == 0 }
                }
                None => {
                    let code = unsafe { RegDeleteValueW(self.0, wide.as_ptr()) };
                    code == 0 || code == windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND
                }
            }
        }
    }

    impl Drop for Handler {
        // Closes the registry key of the disk cleanup handler.
        fn drop(&mut self) {
            unsafe { windows_sys::Win32::System::Registry::RegCloseKey(self.0) };
        }
    }

    // Keeps or allows the disk cleanup of D3DSCache, saving the old value and checking the change stuck.
    fn cleanup(keep: bool) -> (i32, String) {
        let handler = match Handler::open() {
            Ok(handler) => handler,
            Err(failed) => return failed,
        };
        let now = handler.read(AUTORUN);
        let want = match keep {
            true => Some(0),
            false => match handler.read(SAVED) {
                Some(NO_VALUE) => None,
                Some(saved) => Some(saved),
                None => Some(1),
            },
        };
        if keep && now != Some(0) && handler.read(SAVED).is_none() && !handler.write(SAVED, Some(now.unwrap_or(NO_VALUE))) {
            return (EXIT_FAILED, "Windows' disk cleanup setting couldn't be saved.".to_string());
        }
        if now != want && !handler.write(AUTORUN, want) {
            return (EXIT_FAILED, "Windows' disk cleanup setting couldn't be changed.".to_string());
        }
        if handler.read(AUTORUN) != want {
            return (EXIT_FAILED, "Windows' disk cleanup setting didn't keep the change.".to_string());
        }
        if !keep {
            handler.write(SAVED, None);
        }
        (0, String::new())
    }

    // Runs the one request from the command line, writes its result line and returns the exit code.
    pub fn main() -> i32 {
        unsafe {
            windows_sys::Win32::System::LibraryLoader::SetDefaultDllDirectories(
                windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        let (request, result) = arguments();
        let (code, message) = match request {
            None => (EXIT_BAD_ARGUMENTS, "The GPU tool didn't understand the request.".to_string()),
            Some(Request::CacheLimit(limit)) => cache_limit(limit),
            Some(Request::AutoShader(level, sid)) => auto_shader(level, &sid),
            Some(Request::Cleanup(keep)) => cleanup(keep),
        };
        if let Some(path) = result {
            report(&path, code == 0, &message);
        }
        code
    }
}

// Exits with the code the GPU tool run returns.
#[cfg(windows)]
fn main() {
    std::process::exit(tool::main());
}

// Exits with a failure code, since the launch shim only works on Windows.
#[cfg(not(windows))]
fn main() {
    std::process::exit(1);
}
