// ------------ FPS Unlocker Helper ------------
// Runs as administrator: starts or waits for the game, then hooks the stub DLL in so it can lift the frame cap.
// Progress and errors go back to the launcher through shared memory.

#[cfg(windows)]
pub mod helper {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, OpenProcess, Sleep, PROCESS_INFORMATION, PROCESS_QUERY_INFORMATION,
        STARTUPINFOW,
    };

    use peebify_helpers::common::process::{
        find_processes_under, game_window_thread, is_running, root_forms, Hook, PinnedLibrary,
    };
    use peebify_helpers::common::{checksum_argument, wide};
    use peebify_helpers::common::cmdline;
    use peebify_helpers::fps::section::SectionView;
    use peebify_helpers::fps::shared::{
        Shared, STATUS_ATTACHED, STATUS_FAILED, STATUS_INJECTING, STATUS_LAUNCHING, STATUS_READY,
        STOP_NONE, STUB_NAME,
    };

    const PROCESS_TIMEOUT: Duration = Duration::from_secs(6 * 60);
    const WINDOW_TIMEOUT: Duration = Duration::from_secs(240);
    const READY_TIMEOUT: Duration = Duration::from_secs(60);

    const POLL: Duration = Duration::from_millis(250);

    struct Options {
        game: Option<PathBuf>,
        attach: Option<String>,
        root: Option<PathBuf>,
        game_arguments: Vec<String>,
        dll_sha256: Option<[u8; 32]>,
    }

    struct Game {
        handle: HANDLE,
        pid: u32,
    }

    // Reads the command line into options, failing unless exactly one of game or attach is given.
    fn parse_options() -> Result<Options, String> {
        let mut game = None;
        let mut attach = None;
        let mut root = None;
        let mut game_arguments = Vec::new();
        let mut dll_sha256 = None;

        let mut arguments = std::env::args().skip(crate::JOB_ARGUMENTS);
        while let Some(argument) = arguments.next() {
            let mut value = || {
                arguments
                    .next()
                    .ok_or_else(|| format!("{argument} needs a value"))
            };
            match argument.as_str() {
                "--game" => game = Some(PathBuf::from(value()?)),
                "--attach" => attach = Some(value()?),
                "--root" => root = Some(PathBuf::from(value()?)),
                "--dll-sha256" => dll_sha256 = Some(checksum_argument(value()?)?),
                "--" => {
                    game_arguments.extend(arguments);
                    break;
                }
                other => return Err(format!("unexpected argument {other}")),
            }
        }

        if game.is_some() == attach.is_some() {
            return Err("pass either --game or --attach".to_string());
        }

        Ok(Options {
            game,
            attach,
            root,
            game_arguments,
            dll_sha256,
        })
    }

    // Waits for the named game process to appear under the given root, giving up on stop or timeout.
    fn wait_for_process(shared: &Shared, name: &str, root: Option<&Path>) -> Result<Game, String> {
        let deadline = Instant::now() + PROCESS_TIMEOUT;
        let roots = root.map(root_forms).unwrap_or_default();
        loop {
            if let Some(&pid) = find_processes_under(name, &roots).first() {
                let handle = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid) };
                if !handle.is_null() {
                    return Ok(Game { handle, pid });
                }
            }
            if called_off(shared) {
                return Err("The unlocker was stopped before the game started.".to_string());
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "{name} never started, so the unlocker could not attach."
                ));
            }
            unsafe { Sleep(POLL.as_millis() as u32) };
        }
    }

    // Starts the game from its own folder with its arguments, explaining a refused start in plain words.
    fn start_game(path: &Path, options: &Options) -> Result<Game, String> {
        let game = path.to_string_lossy().to_string();
        let directory = path.parent().ok_or("could not work out the game's folder")?;

        let application = wide(&game);
        let mut command_line = wide(&cmdline::build_command_line(
            &game,
            &options.game_arguments,
        ));
        let directory = wide(&directory.to_string_lossy());

        let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
        let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

        let started = unsafe {
            CreateProcessW(
                application.as_ptr(),
                command_line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0,
                std::ptr::null(),
                directory.as_ptr(),
                &startup,
                &mut process,
            )
        };
        if started == 0 {
            let code = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            return Err(
                match cmdline::describe_start_error(code as u32) {
                    Some(message) => message.to_string(),
                    None => format!("Windows refused to start the game (error {code})."),
                },
            );
        }
        unsafe { CloseHandle(process.hThread) };
        Ok(Game {
            handle: process.hProcess,
            pid: process.dwProcessId,
        })
    }

    // Tells whether the launcher has asked the unlocker to stop.
    fn called_off(shared: &Shared) -> bool {
        shared.stop.load(Ordering::Acquire) != STOP_NONE
    }

    // Waits for the game's window and returns the thread that owns it, failing if the game closes first.
    fn wait_for_window(shared: &Shared, process: HANDLE, pid: u32) -> Result<u32, String> {
        let deadline = Instant::now() + WINDOW_TIMEOUT;
        loop {
            if let Some(thread) = game_window_thread(pid) {
                return Ok(thread);
            }
            if !is_running(process) || called_off(shared) {
                return Err("The game closed before the unlocker could attach.".to_string());
            }
            if Instant::now() >= deadline {
                return Err(
                    "The game never opened a window, so the unlocker could not attach.".to_string(),
                );
            }
            unsafe { Sleep(POLL.as_millis() as u32) };
        }
    }

    // Returns the path of the stub DLL that sits beside the helper exe.
    fn stub_path() -> Result<PathBuf, String> {
        let exe = std::env::current_exe()
            .map_err(|error| format!("Could not find the unlocker's own folder ({error})."))?;
        Ok(exe.with_file_name(STUB_NAME))
    }

    // Hooks the checked stub DLL into the game's window thread and waits for the stub to report in.
    fn inject(shared: &Shared, thread: u32, process: HANDLE, expected: Option<[u8; 32]>) -> Result<(), String> {
        if thread == 0 {
            return Err("The game's window closed before the unlocker could attach.".to_string());
        }
        let expected = expected.ok_or("Peebify passed no checksum for the unlocker's stub, so it is not loaded.")?;
        let library = PinnedLibrary::open_checked(&stub_path()?, &expected)?;
        Hook { library: &library, export: c"WndProc", who: "unlocker" }.attach(
            thread,
            process,
            || shared.status.store(STATUS_INJECTING, Ordering::Release),
            || {
                matches!(
                    shared.status.load(Ordering::Acquire),
                    STATUS_ATTACHED | STATUS_READY | STATUS_FAILED
                )
            },
            || called_off(shared),
        )
    }

    // Waits for the stub to find the frame-rate setting, treating a closed game or stop as success.
    fn wait_until_ready(shared: &Shared, process: HANDLE) -> Result<(), String> {
        let deadline = Instant::now() + READY_TIMEOUT;
        loop {
            match shared.status.load(Ordering::Acquire) {
                STATUS_READY => return Ok(()),
                STATUS_FAILED => return Err(shared.error_message()),
                _ => {}
            }
            if !is_running(process) || called_off(shared) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(
                    "The unlocker could not find the game's frame-rate setting.".to_string()
                );
            }
            unsafe { Sleep(POLL.as_millis() as u32) };
        }
    }

    // Just starts the game when there is no launcher session to report to.
    fn start_plain(options: &Options) -> i32 {
        let Some(path) = &options.game else {
            return 2;
        };
        match start_game(path, options) {
            Ok(game) => {
                unsafe { CloseHandle(game.handle) };
                0
            }
            Err(_) => 1,
        }
    }

    // Runs the unlocker from start or attach through to a ready stub and returns the exit code.
    pub fn main() -> i32 {
        unsafe {
            windows_sys::Win32::System::LibraryLoader::SetDefaultDllDirectories(
                windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        let options = parse_options();
        let section = SectionView::open()
            .ok()
            .filter(|section| section.shared().is_configured());
        let Some(section) = section else {
            return match &options {
                Ok(options) => start_plain(options),
                Err(_) => 2,
            };
        };
        let shared = section.shared();
        let options = match options {
            Ok(options) => options,
            Err(error) => {
                shared.fail(&format!("bad arguments: {error}"));
                return 2;
            }
        };
        shared.clear_error();
        shared.status.store(STATUS_LAUNCHING, Ordering::Release);

        let started = match (&options.game, &options.attach) {
            (Some(path), _) => start_game(path, &options),
            (_, Some(name)) => wait_for_process(shared, name, options.root.as_deref()),
            _ => Err("nothing to launch or attach to".to_string()),
        };
        let game = match started {
            Ok(game) => game,
            Err(error) => {
                shared.fail(&error);
                return 1;
            }
        };
        shared.game_pid.store(game.pid, Ordering::Release);

        let outcome = wait_for_window(shared, game.handle, game.pid)
            .and_then(|thread| inject(shared, thread, game.handle, options.dll_sha256))
            .and_then(|()| wait_until_ready(shared, game.handle));

        unsafe { CloseHandle(game.handle) };

        match outcome {
            Ok(()) => 0,
            Err(error) => {
                shared.fail(&error);
                1
            }
        }
    }
}

