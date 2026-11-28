#![windows_subsystem = "windows"]

// ------------ Shader Recorder Helper ------------
// peebify-shader-rec.exe: waits for the game to start from its install folder, reads that folder for anti-cheat files,
// hooks the recorder DLL into it once its main window is up, and does both again if the game starts itself over.

#[cfg(windows)]
mod helper {
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeSet;
    use std::fs::File;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, Sleep, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use peebify_helpers::common::process::{
        alive_since, create_log_file, find_processes, is_elevated, is_running, is_wow64, process_created,
        process_elevated, window_of_class, Hook, UNITY_WINDOW,
    };
    use peebify_helpers::common::section::Signal;
    use peebify_helpers::shaders::helper_log::{self, log_path_for, LineLog, FAILED_PREFIX, LOG_LIMIT};
    use peebify_helpers::shaders::{MarkerWalk, Walked, MARKER_WAIT};
    use peebify_helpers::shaders::session::{
        status_name, Session, SessionView, API_ANY, API_D3D11, API_D3D12, DLL_NAME, EXIT_ALREADY_RECORDING,
        EXIT_ANTI_CHEAT, EXIT_BAD_ARGUMENTS, EXIT_FAILED, EXIT_FOREIGN_SECTION, EXIT_NO_SECTION, EXIT_OK, EXIT_STOPPED,
        EXIT_UNCHECKED, EXPORT_NAME, STATUS_ATTACHED, STATUS_FAILED, STATUS_INJECTING, STATUS_RECORDING,
        STATUS_STOPPED, STATUS_WAITING,
    };

    const PROCESS_TIMEOUT: Duration = Duration::from_secs(6 * 60);
    const WINDOW_TIMEOUT: Duration = Duration::from_secs(4 * 60);
    const WINDOW_GRACE: Duration = Duration::from_secs(30);
    const READY_WARNING: Duration = Duration::from_secs(12 * 60);
    const RESTART_GRACE: Duration = Duration::from_secs(20);
    const HEARTBEAT: Duration = Duration::from_secs(5);
    const MAX_ATTEMPTS: u32 = 6;
    const POLL_MS: u32 = 250;
    const WATCH_MS: u32 = 500;

    // ------------ Arguments ------------
    // The exe, install folder and window class to wait for, the recording's settings and the stop event.
    // Without --accepted, naming the anti-cheat ids the person accepted, nothing is ever attached.
    #[derive(Debug)]
    struct Options {
        attach: String,
        root: String,
        out: String,
        api: u32,
        limit_mb: u32,
        layouts: bool,
        reuse: bool,
        stop_event: Option<String>,
        window: String,
        accepted: Option<BTreeSet<String>>,
    }

    // Reads the command line into options, naming the first missing or bad value.
    fn parse_options(arguments: &[String]) -> Result<Options, String> {
        let mut attach = None;
        let mut root = None;
        let mut out = None;
        let mut api = API_ANY;
        let mut limit_mb = 0;
        let mut layouts = false;
        let mut reuse = false;
        let mut stop_event = None;
        let mut window = UNITY_WINDOW.to_string();
        let mut accepted = None;
        let mut arguments = arguments.iter().cloned();
        while let Some(argument) = arguments.next() {
            let mut value = || {
                arguments
                    .next()
                    .ok_or_else(|| format!("{argument} needs a value"))
            };
            match argument.as_str() {
                "--attach" => attach = Some(value()?),
                "--root" => root = Some(value()?).filter(|root: &String| !root.trim().is_empty()),
                "--out" => out = Some(value()?),
                "--api" => {
                    api = match value()?.as_str() {
                        "dx11" => API_D3D11,
                        "dx12" => API_D3D12,
                        other => return Err(format!("unknown --api {other}")),
                    }
                }
                "--limit-mb" => {
                    limit_mb = value()?
                        .parse()
                        .map_err(|_| "--limit-mb needs a number".to_string())?
                }
                "--layouts" => layouts = true,
                "--reuse" => reuse = true,
                "--stop-event" => stop_event = Some(value()?),
                "--window" => {
                    window = Some(value()?)
                        .filter(|class: &String| !class.trim().is_empty())
                        .ok_or("--window needs a window class")?
                }
                "--profile" => {
                    value()?;
                }
                "--accepted" => {
                    accepted = Some(value()?.split(',').filter(|id| !id.is_empty()).map(str::to_string).collect())
                }
                other => return Err(format!("unexpected argument {other}")),
            }
        }
        Ok(Options {
            attach: attach.ok_or("--attach is required")?,
            root: root.ok_or("--root is required")?,
            out: out.ok_or("--out is required")?,
            api,
            limit_mb,
            layouts,
            reuse,
            stop_event,
            window,
            accepted,
        })
    }

    // Returns the value that follows the flag, or nothing when the flag is absent.
    fn value_after(arguments: &[String], flag: &str) -> Option<String> {
        let at = arguments.iter().position(|argument| argument == flag)?;
        arguments.get(at + 1).cloned()
    }

    #[derive(Debug, PartialEq)]
    enum Section {
        Mine,
        Recording(u32),
        Foreign,
        Leftover,
    }

    // Decides whether the shared memory is ours, in use by a live recorder, foreign or left over.
    fn judge_section(created: bool, valid: bool, recording: Option<u32>, elevated: bool) -> Section {
        if created {
            return Section::Mine;
        }
        match recording {
            Some(pid) if valid => Section::Recording(pid),
            _ if elevated => Section::Foreign,
            _ => Section::Leftover,
        }
    }

    // Tells whether to attach now: the wanted window is up, or another one has been up long enough.
    fn window_ready(matched: bool, seen_for: Duration) -> bool {
        matched || seen_for >= WINDOW_GRACE
    }

    // Tells whether to set the hook again because the game's window thread has not run it yet.
    fn hook_again(set: bool, status: u32, hooking_for: Duration) -> bool {
        set && status == STATUS_INJECTING && hooking_for < WINDOW_TIMEOUT
    }

    // ------------ Before Each Attach ------------
    // The recorder only goes into a 64-bit game running with the helper's own rights, and only after a finished walk of
    // the game's folder, made once the game has started, finds no anti-cheat beyond the ones accepted.
    const THIRTY_TWO_BIT: &str = "The game is a 32-bit program, which the recorder can't go into.";
    const NONE_ACCEPTED: &str = "Peebify did not say which anti-cheat files were accepted, so the recorder stays out.";
    const ANTI_CHEAT_ADDED: &str = "Anti-cheat files appeared in the game's folder, so the recorder stays out.";
    const FOLDER_UNCHECKED: &str = "The game's folder could not be checked for anti-cheat files, so the recorder stays out.";

    // Tells whether the game must be refused as 32-bit, also when its bitness is unknown.
    fn refuses_bitness(wow64: Option<bool>) -> bool {
        wow64 != Some(false)
    }

    // Explains why the recorder and game cannot meet when only one of them runs as administrator.
    fn elevation_mismatch(helper: bool, game: Option<bool>) -> Option<&'static str> {
        match (helper, game) {
            (true, Some(false)) => {
                Some("The game runs without administrator rights, so a recorder running as administrator can't reach it.")
            }
            (false, Some(true) | None) => Some("The game runs as administrator, so the recorder can't get in without it."),
            _ => None,
        }
    }

    // Tells whether a finished folder walk found only accepted anti-cheat files.
    fn may_attach(found: Option<&BTreeSet<String>>, accepted: &BTreeSet<String>) -> bool {
        found.is_some_and(|found| found.is_subset(accepted))
    }

    // Returns the anti-cheat names joined for the log, or none when there are none.
    fn named(ids: &BTreeSet<String>) -> String {
        if ids.is_empty() {
            "none".to_string()
        } else {
            ids.iter().cloned().collect::<Vec<_>>().join(", ")
        }
    }

    enum Gate {
        Open,
        Refused(&'static str, u32),
        Stopped,
    }

    // Checks bitness, rights and the game's folder for anti-cheat files before an attach.
    fn gate(log: &Log, stop: &Stop, options: &Options, process: HANDLE) -> Gate {
        if refuses_bitness(is_wow64(process)) {
            return Gate::Refused(THIRTY_TWO_BIT, EXIT_FAILED);
        }
        if let Some(reason) = elevation_mismatch(is_elevated(), process_elevated(process)) {
            return Gate::Refused(reason, EXIT_FAILED);
        }
        let Some(accepted) = options.accepted.as_ref() else {
            return Gate::Refused(NONE_ACCEPTED, EXIT_UNCHECKED);
        };
        let started = Instant::now();
        let walk = MarkerWalk::start(Path::new(&options.root), MARKER_WAIT);
        let found = loop {
            if stop.called() {
                return Gate::Stopped;
            }
            match walk.wait_for(Duration::from_millis(u64::from(POLL_MS))) {
                Walked::Pending => {}
                Walked::Finished(found) => break Some(found),
                Walked::Unfinished => break None,
            }
        };
        let took = started.elapsed().as_millis();
        match &found {
            Some(found) => log.line(&format!("anti-cheat files in the game's folder after {took} ms: {}", named(found))),
            None => log.line(&format!("the game's folder could not be read through within {took} ms")),
        }
        if may_attach(found.as_ref(), accepted) {
            Gate::Open
        } else if found.is_some() {
            Gate::Refused(ANTI_CHEAT_ADDED, EXIT_ANTI_CHEAT)
        } else {
            Gate::Refused(FOLDER_UNCHECKED, EXIT_UNCHECKED)
        }
    }

    struct Log(Option<RefCell<LineLog<File>>>);

    impl Log {
        // Creates the log file at the path, or a log that writes nothing when it cannot be made.
        fn open(path: &Path) -> Log {
            Log(create_log_file(path).ok().map(|file| RefCell::new(LineLog::new(file, 0, LOG_LIMIT))))
        }

        // Opens the log beside the recording's output file.
        fn beside(out: &str) -> Log {
            Log::open(&log_path_for(Path::new(out)))
        }

        // Opens the log in the temp folder, for when the output path is unknown.
        fn in_temp() -> Log {
            Log::open(&std::env::temp_dir().join("peebify-shader-rec.log"))
        }

        // Writes one line to the log when there is one.
        fn line(&self, text: &str) {
            if let Some(log) = &self.0 {
                log.borrow_mut().write(text);
            }
        }
    }

    struct Stop<'a> {
        signal: Option<Signal>,
        session: &'a Session,
        log: &'a Log,
        seen: Cell<bool>,
    }

    impl Stop<'_> {
        // Tells whether Peebify asked the recorder to stop, passing the request on and logging it once.
        fn called(&self) -> bool {
            if self.seen.get() {
                return true;
            }
            if !self.signal.as_ref().is_some_and(|signal| signal.wait(0)) && !self.session.stop_requested() {
                return false;
            }
            self.seen.set(true);
            self.session.request_stop();
            self.log.line("Peebify asked the recorder to stop, so it hooks nothing more and recording stops");
            true
        }
    }

    // Normalizes a path for comparison: backslashes, lower case and no verbatim prefix.
    fn comparable(path: &str) -> String {
        let path = path.replace('/', "\\").to_lowercase();
        if let Some(share) = path.strip_prefix(r"\\?\unc\") {
            return format!(r"\\{share}");
        }
        match path.strip_prefix(r"\\?\") {
            Some(rest) => rest.to_string(),
            None => path,
        }
    }

    // Returns the install folder as given and as resolved, in the form paths are compared.
    fn root_forms(root: &str) -> Vec<String> {
        let given = Path::new(root);
        folder_forms(given, std::fs::canonicalize(given).ok().as_deref())
    }

    // Returns each distinct comparable folder form, ending in a backslash, skipping empty ones.
    fn folder_forms(given: &Path, real: Option<&Path>) -> Vec<String> {
        let mut forms = Vec::new();
        for path in std::iter::once(given).chain(real) {
            let form = comparable(&path.to_string_lossy());
            let form = form.trim_end_matches('\\');
            if form.is_empty() {
                continue;
            }
            let form = format!("{form}\\");
            if !forms.contains(&form) {
                forms.push(form);
            }
        }
        forms
    }

    // Tells whether the image path starts inside one of the folder forms.
    fn inside(image: &str, roots: &[String]) -> bool {
        let image = comparable(image);
        roots.iter().any(|root| image.starts_with(root.as_str()))
    }

    // Tells whether the image runs from the install folder, also after resolving links.
    fn in_install(image: &str, roots: &[String]) -> bool {
        inside(image, roots)
            || std::fs::canonicalize(image).is_ok_and(|real| inside(&real.to_string_lossy(), roots))
    }

    // Returns the full exe path of the open process, or nothing when Windows will not tell.
    fn image_of(process: HANDLE) -> Option<String> {
        let mut buffer = vec![0u16; 32_768];
        let mut size = buffer.len() as u32;
        if unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut size) } == 0 {
            return None;
        }
        Some(String::from_utf16_lossy(&buffer[..size as usize]))
    }

    // Returns the path of the recorder DLL beside this helper.
    fn dll_path() -> Result<PathBuf, String> {
        let exe = std::env::current_exe()
            .map_err(|error| format!("Could not find the recorder's own folder ({error})."))?;
        Ok(exe.with_file_name(DLL_NAME))
    }

    // Hooks the recorder DLL into the game's window thread and waits until it attaches or fails.
    fn inject(
        log: &Log,
        view: &SessionView,
        stop: &Stop,
        set: &Cell<bool>,
        thread: u32,
        process: HANDLE,
    ) -> Result<(), String> {
        let session = view.shared();
        let dll = dll_path()?;
        let export = std::ffi::CString::new(EXPORT_NAME).map_err(|e| e.to_string())?;
        match std::fs::metadata(&dll) {
            Ok(meta) => log.line(&format!("injecting the recorder DLL ({} bytes)", meta.len())),
            Err(error) => log.line(&format!("the recorder DLL beside this helper is not readable ({error})")),
        }
        let last = Cell::new(STATUS_INJECTING);
        Hook { dll: &dll, export: &export, who: "recorder" }.attach(
            thread,
            process,
            || {
                set.set(true);
                let _ = session.status.compare_exchange(
                    STATUS_WAITING,
                    STATUS_INJECTING,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                log.line("window hook set, waiting for the recorder's code to start in the game");
            },
            || {
                let status = session.status.load(Ordering::Acquire);
                if status != last.get() {
                    last.set(status);
                    log.line(&format!("status is now {}", status_name(status)));
                }
                matches!(status, STATUS_ATTACHED | STATUS_RECORDING | STATUS_FAILED)
            },
            || stop.called(),
        )
    }

    enum Found {
        Game(u32, HANDLE),
        Refused(u32, u32),
        Missing,
        Stopped,
    }

    // Waits for the game's exe to run from its install folder, skipping the old process and outsiders.
    fn find_game(log: &Log, stop: &Stop, name: &str, roots: &[String], skip: Option<u32>, wait: Duration) -> Found {
        let started = Instant::now();
        let mut beat = Instant::now();
        let mut skipped = Vec::new();
        let mut refused = None;
        loop {
            if stop.called() {
                return Found::Stopped;
            }
            let found = find_processes(name)
                .into_iter()
                .filter(|pid| Some(*pid) != skip)
                .find_map(|pid| {
                    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
                    if handle.is_null() {
                        let error = unsafe { GetLastError() };
                        if !skipped.contains(&pid) {
                            skipped.push(pid);
                            log.line(&format!(
                                "skipping pid {pid} for now: Windows would not let the recorder see where it runs from (error {error})"
                            ));
                        }
                        refused = Some((pid, error));
                        return None;
                    }
                    let image = image_of(handle);
                    match image {
                        Some(image) if in_install(&image, roots) => Some((pid, handle, image)),
                        _ => {
                            if !skipped.contains(&pid) {
                                skipped.push(pid);
                                log.line(&format!(
                                    "skipping pid {pid}: {} is not inside the game's folder",
                                    image.as_deref().unwrap_or("its path, which can't be read,")
                                ));
                            }
                            unsafe { CloseHandle(handle) };
                            None
                        }
                    }
                });
            if let Some((pid, handle, image)) = found {
                log.line(&format!(
                    "process found: pid {pid} after {} ms, {image}",
                    started.elapsed().as_millis()
                ));
                return Found::Game(pid, handle);
            }
            if started.elapsed() >= wait {
                return match refused {
                    Some((pid, error)) => Found::Refused(pid, error),
                    None => Found::Missing,
                };
            }
            if beat.elapsed() >= HEARTBEAT {
                beat = Instant::now();
                log.line(&format!("still waiting for {name} ({} s)", started.elapsed().as_secs()));
            }
            unsafe { Sleep(POLL_MS) };
        }
    }

    enum Attempt {
        Ended,
        Closed,
        Failed(String),
        Stopped,
    }

    // Waits for the game's window, hooks the recorder in and watches until the game closes or a stop.
    fn attach(log: &Log, view: &SessionView, stop: &Stop, wanted: &str, pid: u32, process: HANDLE) -> Attempt {
        let session = view.shared();
        let started = Instant::now();
        let mut beat = Instant::now();
        let mut first_window: Option<Instant> = None;
        let mut window = loop {
            if stop.called() {
                return Attempt::Stopped;
            }
            if let Some(window) = window_of_class(pid, wanted) {
                let seen = *first_window.get_or_insert_with(|| {
                    if !window.matched {
                        log.line(&format!(
                            "found a {} window but no {wanted} window yet, giving the game {} s to open one",
                            window.class,
                            WINDOW_GRACE.as_secs()
                        ));
                    }
                    Instant::now()
                });
                if window_ready(window.matched, seen.elapsed()) {
                    break window;
                }
            }
            if !is_running(process) {
                log.line("the game closed before it opened a window");
                return Attempt::Closed;
            }
            if started.elapsed() >= WINDOW_TIMEOUT {
                return Attempt::Failed("The game never opened a window, so the recorder could not attach.".into());
            }
            if beat.elapsed() >= HEARTBEAT {
                beat = Instant::now();
                log.line(&format!("still waiting for the game's window ({} s)", started.elapsed().as_secs()));
            }
            unsafe { Sleep(POLL_MS) };
        };
        log.line(&format!(
            "window found: class {}, thread {}, {} visible window(s), after {} ms",
            window.class,
            window.thread,
            window.windows,
            started.elapsed().as_millis()
        ));

        let hooking = Instant::now();
        loop {
            if stop.called() {
                return Attempt::Stopped;
            }
            let set = Cell::new(false);
            let Err(error) = inject(log, view, stop, &set, window.thread, process) else {
                break;
            };
            if stop.called() {
                return Attempt::Stopped;
            }
            if !is_running(process) {
                log.line(&format!("the game closed while the recorder was attaching ({error})"));
                return Attempt::Closed;
            }
            if !hook_again(set.get(), session.status.load(Ordering::Acquire), hooking.elapsed()) {
                return Attempt::Failed(error);
            }
            if let Some(now) = window_of_class(pid, wanted).filter(|now| now.thread != window.thread) {
                log.line(&format!("the game's window moved to thread {} ({})", now.thread, now.class));
                window = now;
            }
            log.line(&format!(
                "the game's window thread has not run the hook after {} s, so it may be busy loading and the hook is set again",
                hooking.elapsed().as_secs()
            ));
        }

        let ready = Instant::now();
        let mut reached = false;
        let mut warned = false;
        let mut reported_failure = false;
        let mut last = session.status.load(Ordering::Acquire);
        log.line(&format!("attached, status is {}", status_name(last)));
        loop {
            if stop.called() {
                return Attempt::Stopped;
            }
            let status = session.status.load(Ordering::Acquire);
            if status != last {
                last = status;
                log.line(&format!("status is now {}", status_name(status)));
            }
            if status == STATUS_RECORDING && !reached {
                reached = true;
                log.line("recording has started");
            }
            if status == STATUS_FAILED {
                let error = session.error_message();
                if !reached {
                    return Attempt::Failed(error);
                }
                if !reported_failure {
                    reported_failure = true;
                    log.line(&format!("{FAILED_PREFIX}{error}"));
                }
            }
            if !is_running(process) {
                log.line(&format!(
                    "the game closed after {} s, {} new entries recorded",
                    ready.elapsed().as_secs(),
                    session.recorded.load(Ordering::Relaxed)
                ));
                return if reached { Attempt::Ended } else { Attempt::Closed };
            }
            if !reached && !warned && ready.elapsed() >= READY_WARNING {
                warned = true;
                log.line("recording has not started after 12 minutes, the game may use a different Direct3D version");
            }
            unsafe { Sleep(WATCH_MS) };
        }
    }

    // Marks the session stopped unless it failed, and returns the stopped exit code.
    fn stopped(session: &Session, log: &Log) -> u32 {
        if session.status.load(Ordering::Acquire) != STATUS_FAILED {
            session.status.store(STATUS_STOPPED, Ordering::Release);
        }
        log.line("recording stopped, so the recorder is finished and does not look for the game again");
        EXIT_STOPPED
    }

    // Finds and records the game, again each time it restarts, and returns the helper's exit code.
    fn run(log: &Log, options: &Options, view: &SessionView, stop: &Stop) -> u32 {
        let session = view.shared();
        let refuse = |message: &str, code: u32| {
            log.line(&format!("{FAILED_PREFIX}{message}"));
            session.fail(message);
            code
        };
        let fail = |message: &str| refuse(message, EXIT_FAILED);
        let roots = root_forms(&options.root);
        log.line(&format!("the game counts only when it runs from inside {}", roots.join(" or ")));
        let mut previous: Option<u32> = None;
        let mut closed_early = false;
        let mut attempts = 0;
        loop {
            let wait = if previous.is_some() { RESTART_GRACE } else { PROCESS_TIMEOUT };
            let (pid, process) = match find_game(log, stop, &options.attach, &roots, previous, wait) {
                Found::Game(pid, process) => (pid, process),
                Found::Stopped => return stopped(session, log),
                Found::Refused(pid, error) if previous.is_none() || closed_early => {
                    return fail(&format!(
                        "Windows would not let the recorder see the game (pid {pid}, error {error}). Run the recorder as administrator for this game."
                    ))
                }
                Found::Missing if previous.is_none() => {
                    return fail(&format!("{} never started, so there was nothing to record.", options.attach))
                }
                Found::Missing if closed_early => {
                    return fail("The game closed before the recorder could record from it.")
                }
                Found::Missing | Found::Refused(..) => {
                    log.line("the game did not start again, so the recorder is finished");
                    return EXIT_OK;
                }
            };
            match gate(log, stop, options, process) {
                Gate::Open => {}
                Gate::Refused(message, code) => {
                    unsafe { CloseHandle(process) };
                    return refuse(message, code);
                }
                Gate::Stopped => {
                    unsafe { CloseHandle(process) };
                    return stopped(session, log);
                }
            }
            session.begin_attempt(options.api, options.limit_mb, options.layouts, options.reuse);
            let created = process_created(process).unwrap_or(0);
            if !session.publish(pid, created, &options.out) {
                unsafe { CloseHandle(process) };
                return fail("The recording's path is too long for the recorder.");
            }
            let outcome = attach(log, view, stop, &options.window, pid, process);
            unsafe { CloseHandle(process) };
            session.finish(pid);
            match outcome {
                Attempt::Failed(message) => return fail(&message),
                Attempt::Stopped => return stopped(session, log),
                Attempt::Closed => closed_early = true,
                Attempt::Ended => closed_early = false,
            }
            previous = Some(pid);
            attempts += 1;
            if attempts >= MAX_ATTEMPTS {
                log.line("the game has started too many times, so the recorder is finished");
                return if closed_early { fail("The game kept closing before it could be recorded.") } else { EXIT_OK };
            }
            log.line(&format!("looking for the game again for {} s", RESTART_GRACE.as_secs()));
        }
    }

    // Reads the options, claims the shared memory and runs the recorder, returning its exit code.
    pub fn main() -> u32 {
        unsafe {
            windows_sys::Win32::System::LibraryLoader::SetDefaultDllDirectories(
                windows_sys::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        let arguments: Vec<String> = std::env::args().skip(1).collect();
        if let Some(profile) = value_after(&arguments, "--profile") {
            helper_log::use_profile(&profile);
        }
        let options = match parse_options(&arguments) {
            Ok(options) => options,
            Err(error) => {
                let log = value_after(&arguments, "--out").map_or_else(Log::in_temp, |out| Log::beside(&out));
                log.line(&format!("{FAILED_PREFIX}bad arguments: {error} (got {arguments:?})"));
                return EXIT_BAD_ARGUMENTS;
            }
        };
        let log = Log::beside(&options.out);
        let out = Path::new(&options.out).file_name().map_or_else(|| options.out.clone(), |name| name.to_string_lossy().into_owned());
        log.line(&format!(
            "helper started: pid {}, {}, attach {} in {}, api {}, limit {} MB, layouts {}, pipelines {}, window {}, anti-cheat accepted {}, {out} beside this log",
            std::process::id(),
            if is_elevated() { "elevated" } else { "not elevated" },
            options.attach,
            options.root,
            options.api,
            options.limit_mb,
            if options.layouts { "saved" } else { "not saved" },
            if options.reuse { "created again are handed back" } else { "always reach the driver" },
            options.window,
            options.accepted.as_ref().map_or_else(|| "not given".to_string(), named)
        ));
        let view = match SessionView::create_for_user() {
            Ok(view) => view,
            Err(code) => {
                log.line(&format!("{FAILED_PREFIX}could not open the shared memory (windows error {code})"));
                return EXIT_NO_SECTION;
            }
        };
        let session = view.shared();
        log.line(&format!("shared memory {}", if view.created { "created" } else { "opened" }));
        let (pid, created) = session.game();
        let recording = alive_since(pid, created).then_some(pid);
        match judge_section(view.created, session.is_valid(), recording, is_elevated()) {
            Section::Mine => {}
            Section::Recording(pid) => {
                log.line(&format!("another recorder is already recording pid {pid}, so this one is stopping"));
                return EXIT_ALREADY_RECORDING;
            }
            Section::Foreign => {
                log.line(&format!(
                    "{FAILED_PREFIX}the shared memory was made by another program, so an elevated recorder will not use it"
                ));
                return EXIT_FOREIGN_SECTION;
            }
            Section::Leftover => session.initialize(),
        }
        session.status.store(STATUS_WAITING, Ordering::Release);
        let signal = match options.stop_event.as_deref().map(Signal::open_existing) {
            Some(Ok(signal)) => Some(signal),
            Some(Err(code)) => {
                log.line(&format!("the stop signal could not be opened (windows error {code}), so only shared memory can stop this recorder"));
                None
            }
            None => {
                log.line("no stop signal was given, so only shared memory can stop this recorder");
                None
            }
        };
        let stop = Stop { signal, session, log: &log, seen: Cell::new(false) };
        let code = run(&log, &options, &view, &stop);
        log.line(&format!("helper finished with exit code {code}"));
        code
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use peebify_helpers::common::process::pick_window;

        fn args(list: &[&str]) -> Vec<String> {
            list.iter().map(|a| a.to_string()).collect()
        }

        #[test]
        fn the_launchers_arguments_are_understood() {
            let options = parse_options(&args(&[
                "--attach", "Endfield.exe", "--root", "D:\\Games\\Endfield", "--out", "C:\\data\\recording.pack", "--api",
                "dx12", "--limit-mb", "300", "--stop-event", "Local\\Peebify.ShaderRecorder.Stop.endfield", "--window",
                "UnrealWindow",
            ]))
            .unwrap();
            assert_eq!(options.attach, "Endfield.exe");
            assert_eq!(options.root, "D:\\Games\\Endfield");
            assert_eq!(options.out, "C:\\data\\recording.pack");
            assert_eq!(options.api, API_D3D12);
            assert_eq!(options.limit_mb, 300);
            assert!(!options.layouts);
            assert_eq!(options.stop_event.as_deref(), Some("Local\\Peebify.ShaderRecorder.Stop.endfield"));
            assert_eq!(options.window, "UnrealWindow");
            let blank = args(&["--attach", "a.exe", "--root", "C:\\a", "--out", "r.pack", "--window", " "]);
            assert!(parse_options(&blank).unwrap_err().contains("--window"));
        }

        #[test]
        fn the_launchers_user_folder_is_taken_but_not_needed() {
            let given = args(&["--attach", "a.exe", "--root", "C:\\a", "--out", "r.pack", "--profile", "C:\\Users\\Peebify Missing"]);
            assert_eq!(parse_options(&given).unwrap().attach, "a.exe");
            assert_eq!(value_after(&given, "--profile").as_deref(), Some("C:\\Users\\Peebify Missing"));
            assert!(parse_options(&args(&["--attach", "a.exe", "--root", "C:\\a", "--out", "r.pack", "--profile"]))
                .unwrap_err()
                .contains("needs a value"));
        }

        #[test]
        fn api_limit_and_stop_signal_are_optional() {
            let options = parse_options(&args(&["--attach", "a.exe", "--root", "C:\\a", "--out", "r.pack"])).unwrap();
            assert_eq!(options.api, API_ANY);
            assert_eq!(options.limit_mb, 0);
            assert!(!options.layouts, "an older launcher's arguments save no layouts");
            assert!(!options.reuse, "and hand no pipeline back");
            let given = ["--attach", "a.exe", "--root", "C:\\a", "--out", "r.pack", "--layouts", "--api", "dx11", "--reuse"];
            let laid = parse_options(&args(&given)).unwrap();
            assert!(laid.layouts && laid.reuse && laid.api == API_D3D11, "flags without a value");
            assert_eq!(options.stop_event, None);
            assert_eq!(options.window, UNITY_WINDOW, "an older launcher's arguments wait for a Unity window as before");
        }

        fn blank() -> Box<Session> {
            let session: Box<Session> = Box::new(unsafe { core::mem::zeroed() });
            session.initialize();
            session
        }

        #[test]
        fn a_raised_stop_signal_is_passed_on_to_the_dll_and_stays_seen() {
            let name = format!("Local\\Peebify.RecTest.Stop.{}", std::process::id());
            let launcher = Signal::manual(&name).unwrap();
            let session = blank();
            let log = Log(None);
            let stop = Stop { signal: Signal::open_existing(&name).ok(), session: &session, log: &log, seen: Cell::new(false) };
            assert!(stop.signal.is_some(), "the helper opens the signal the launcher made");
            assert!(!stop.called());
            assert!(!session.stop_requested());
            launcher.raise();
            assert!(stop.called());
            assert!(session.stop_requested(), "the DLL reads the stop from shared memory");
            launcher.reset();
            assert!(stop.called(), "a stop is never taken back");
        }

        #[test]
        fn a_stop_written_to_shared_memory_is_seen_without_a_signal() {
            let session = blank();
            let log = Log(None);
            let stop = Stop { signal: None, session: &session, log: &log, seen: Cell::new(false) };
            assert!(!stop.called());
            session.request_stop();
            assert!(stop.called());
            assert!(Signal::open_existing("Local\\Peebify.RecTest.NoSuchStop").is_err(), "the helper never makes the signal");
        }

        #[test]
        fn a_stop_before_the_recorder_reached_the_game_leaves_it_stopped_but_keeps_a_failure() {
            let session = blank();
            let log = Log(None);
            session.status.store(STATUS_WAITING, Ordering::Relaxed);
            assert_eq!(stopped(&session, &log), EXIT_STOPPED);
            assert_eq!(session.status.load(Ordering::Relaxed), STATUS_STOPPED);
            session.fail("it broke");
            assert_eq!(stopped(&session, &log), EXIT_STOPPED);
            assert_eq!(session.status.load(Ordering::Relaxed), STATUS_FAILED);
        }

        #[test]
        fn bad_arguments_are_named() {
            assert!(parse_options(&args(&["--attach", "a.exe", "--root", "C:\\a"])).unwrap_err().contains("--out"));
            assert!(parse_options(&args(&["--root", "C:\\a", "--out", "r.pack"])).unwrap_err().contains("--attach"));
            assert!(parse_options(&args(&["--attach", "a.exe", "--out", "r.pack"])).unwrap_err().contains("--root"));
            assert!(parse_options(&args(&["--attach", "a.exe", "--root", " ", "--out", "r.pack"]))
                .unwrap_err()
                .contains("--root"));
            assert!(parse_options(&args(&["--attach", "a.exe", "--out", "r", "--api", "vulkan"]))
                .unwrap_err()
                .contains("vulkan"));
            assert!(parse_options(&args(&["--attach", "a.exe", "--out", "r", "--limit-mb", "big"])).is_err());
            assert!(parse_options(&args(&["--attach", "a.exe", "--out", "r", "--wat"]))
                .unwrap_err()
                .contains("--wat"));
            assert!(parse_options(&args(&["--attach"])).unwrap_err().contains("needs a value"));
        }

        #[test]
        fn the_log_folder_is_found_even_when_the_arguments_are_bad() {
            let given = args(&["--attach", "a.exe", "--out", "C:\\data\\recording.pack", "--wat"]);
            assert_eq!(value_after(&given, "--out").as_deref(), Some("C:\\data\\recording.pack"));
            assert_eq!(value_after(&args(&["--attach", "a.exe"]), "--out"), None);
            assert_eq!(value_after(&args(&["--out"]), "--out"), None);
        }

        #[test]
        fn the_engines_window_is_used_at_once_and_any_other_only_after_the_grace() {
            assert!(window_ready(true, Duration::ZERO));
            assert!(!window_ready(false, Duration::from_secs(5)));
            assert!(window_ready(false, WINDOW_GRACE));

            let classes = |list: &[&str]| list.iter().map(|class| class.to_string()).collect::<Vec<_>>();
            let wuwa = classes(&["KuroProtocolBgWin", "UnrealWindow"]);
            assert_eq!(pick_window(&wuwa, "UnrealWindow"), Some((1, true)), "the Unreal window, not the first one");
            assert_eq!(pick_window(&classes(&["UnrealWindow"]), UNITY_WINDOW), Some((0, false)), "a Unity wait keeps its grace");
            assert_eq!(pick_window(&classes(&["UnityWndClass"]), UNITY_WINDOW), Some((0, true)));
            assert_eq!(pick_window(&wuwa[..1], "UnrealWindow"), Some((0, false)), "another class only after the grace");
            assert_eq!(pick_window(&[], "UnrealWindow"), None);
        }

        #[test]
        fn an_elevated_helper_only_trusts_a_section_it_made_itself() {
            assert_eq!(judge_section(true, true, None, true), Section::Mine);
            assert_eq!(judge_section(false, true, None, true), Section::Foreign);
            assert_eq!(judge_section(false, false, None, true), Section::Foreign);
            assert_eq!(judge_section(false, true, Some(7), true), Section::Recording(7));
        }

        #[test]
        fn a_normal_helper_reuses_a_leftover_section_unless_a_recorder_is_running() {
            assert_eq!(judge_section(false, true, None, false), Section::Leftover);
            assert_eq!(judge_section(false, false, None, false), Section::Leftover);
            assert_eq!(judge_section(false, true, Some(9), false), Section::Recording(9));
            assert_eq!(judge_section(false, false, Some(9), false), Section::Leftover);
        }

        #[test]
        fn only_an_exe_inside_the_install_folder_is_the_game() {
            let roots = root_forms("C:\\Peebify Missing Folder\\Wuthering Waves");
            assert_eq!(roots, ["c:\\peebify missing folder\\wuthering waves\\"]);
            let exe = "Client\\Binaries\\Win64\\Client-Win64-Shipping.exe";
            assert!(in_install(&format!("C:/Peebify Missing Folder/Wuthering Waves/{exe}"), &roots));
            assert!(!in_install(&format!("E:\\Other Game\\{exe}"), &roots), "the same name in another game");
            assert!(!in_install(&format!("C:\\Peebify Missing Folder\\Wuthering Waves Beta\\{exe}"), &roots));
            assert!(
                !in_install("C:\\Users\\me\\AppData\\Roaming\\Peebify\\shaders\\wuwa\\stage\\Client-Win64-Shipping.exe", &roots),
                "a shader warm-up copy lives in Peebify's data folder"
            );
        }

        #[test]
        fn the_install_folder_is_matched_through_a_junction_a_subst_drive_or_at_a_drive_root() {
            let roots = folder_forms(Path::new("S:\\Games\\bd2\\"), Some(Path::new("\\\\?\\D:\\Real\\Games\\bd2")));
            assert_eq!(roots, ["s:\\games\\bd2\\", "d:\\real\\games\\bd2\\"]);
            assert!(inside("D:\\Real\\Games\\bd2\\BrownDust II.exe", &roots), "the image is reported at the real path");
            assert!(inside("S:\\Games\\bd2\\BrownDust II.exe", &roots));
            assert!(!inside("D:\\Real\\Games\\bd2 copy\\BrownDust II.exe", &roots));
            assert_eq!(folder_forms(Path::new("D:\\"), None), ["d:\\"]);
            assert!(inside("D:\\BrownDust II.exe", &folder_forms(Path::new("D:\\"), None)));
            assert!(folder_forms(Path::new(""), None).is_empty(), "an empty root matches nothing");
            let plain = Path::new("C:\\Games\\bd2");
            assert_eq!(folder_forms(plain, Some(Path::new("\\\\?\\C:\\Games\\bd2"))).len(), 1);
            assert_eq!(comparable("\\\\?\\UNC\\Server\\Share\\stage"), "\\\\server\\share\\stage");
        }

        #[test]
        fn a_real_exe_counts_through_a_junctioned_install_folder() {
            let folder = std::env::temp_dir().join(format!("peebify-rec-root-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            let (real, other) = (folder.join("real"), folder.join("other"));
            std::fs::create_dir_all(&real).unwrap();
            std::fs::create_dir_all(&other).unwrap();
            std::fs::write(real.join("Game.exe"), b"exe").unwrap();
            std::fs::write(other.join("Game.exe"), b"exe").unwrap();
            let junction = folder.join("linked");
            let made = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&junction)
                .arg(&real)
                .output()
                .is_ok_and(|out| out.status.success());
            if made {
                let roots = root_forms(&junction.to_string_lossy());
                assert_eq!(roots.len(), 2, "the junction and the folder it points to");
                assert!(in_install(&real.join("Game.exe").to_string_lossy(), &roots));
                assert!(in_install(&junction.join("Game.exe").to_string_lossy(), &roots));
                assert!(!in_install(&other.join("Game.exe").to_string_lossy(), &roots));
            }
            let _ = std::fs::remove_dir_all(&folder);
        }

        #[test]
        fn the_game_is_the_process_with_that_name_inside_the_install_folder_and_no_other() {
            let exe = std::env::current_exe().unwrap();
            let name = exe.file_name().unwrap().to_string_lossy().to_string();
            let session = blank();
            let log = Log(None);
            let stop = Stop { signal: None, session: &session, log: &log, seen: Cell::new(false) };
            let own = root_forms(&exe.parent().unwrap().to_string_lossy());
            match find_game(&log, &stop, &name, &own, None, Duration::ZERO) {
                Found::Game(pid, process) => {
                    unsafe { CloseHandle(process) };
                    assert_eq!(pid, std::process::id());
                }
                _ => panic!("this test runs from inside its own folder"),
            }
            let elsewhere = root_forms(&std::env::temp_dir().join("peebify-rec-elsewhere").to_string_lossy());
            assert!(matches!(find_game(&log, &stop, &name, &elsewhere, None, Duration::ZERO), Found::Missing));
        }

        #[test]
        fn the_accepted_anti_cheats_are_read_and_without_the_flag_nothing_is_ever_attached() {
            let base = ["--attach", "a.exe", "--root", "C:\\a", "--out", "r.pack"];
            let given = |extra: &[&str]| parse_options(&args(&[&base[..], extra].concat())).unwrap().accepted;
            let ids = |list: &[&str]| Some(list.iter().map(|id| id.to_string()).collect::<BTreeSet<_>>());
            assert_eq!(given(&["--accepted", "ace,hoyo"]), ids(&["ace", "hoyo"]));
            assert_eq!(given(&["--accepted", ""]), ids(&[]), "none accepted");
            assert_eq!(given(&[]), None, "an older launcher's arguments");
            let bare = args(&[&base[..], &["--accepted"][..]].concat());
            assert!(parse_options(&bare).unwrap_err().contains("needs a value"));
        }

        #[test]
        fn only_a_finished_walk_with_no_anti_cheat_beyond_the_accepted_ones_lets_the_recorder_in() {
            let set = |list: &[&str]| list.iter().map(|id| id.to_string()).collect::<BTreeSet<_>>();
            let accepted = set(&["hoyo"]);
            assert!(!may_attach(None, &accepted), "an unfinished walk");
            assert!(may_attach(Some(&set(&[])), &accepted));
            assert!(may_attach(Some(&set(&["hoyo"])), &accepted));
            assert!(!may_attach(Some(&set(&["ace", "hoyo"])), &accepted), "an anti-cheat added since the opt-in");
            assert!(!may_attach(Some(&set(&["ace"])), &set(&[])));
        }

        #[test]
        fn a_32_bit_game_or_one_whose_bitness_is_unknown_is_refused() {
            assert!(refuses_bitness(Some(true)));
            assert!(refuses_bitness(None));
            assert!(!refuses_bitness(Some(false)));
        }

        #[test]
        fn a_helper_and_game_with_different_administrator_rights_are_told_apart_at_once() {
            assert!(elevation_mismatch(true, Some(false)).unwrap().contains("without administrator"));
            assert!(elevation_mismatch(false, Some(true)).unwrap().contains("runs as administrator"));
            assert!(elevation_mismatch(false, None).unwrap().contains("runs as administrator"), "its token is closed");
            assert_eq!(elevation_mismatch(true, Some(true)), None);
            assert_eq!(elevation_mismatch(false, Some(false)), None);
            assert_eq!(elevation_mismatch(true, None), None);
        }

        #[test]
        fn a_window_thread_that_runs_the_hook_late_is_hooked_again_until_the_window_timeout() {
            assert!(hook_again(true, STATUS_INJECTING, Duration::from_secs(20)));
            assert!(hook_again(true, STATUS_INJECTING, WINDOW_TIMEOUT - Duration::from_secs(1)));
            assert!(!hook_again(true, STATUS_INJECTING, WINDOW_TIMEOUT), "the window thread had its time");
            assert!(!hook_again(false, STATUS_WAITING, Duration::from_secs(1)), "the hook could not be set at all");
            assert!(!hook_again(true, STATUS_FAILED, Duration::from_secs(20)), "the recorder ran and failed");
            assert!(!hook_again(true, STATUS_STOPPED, Duration::from_secs(20)));
        }
    }
}

// Runs the recorder helper and exits with its result code.
#[cfg(windows)]
fn main() {
    std::process::exit(helper::main() as i32);
}

// Exits with a failure code, since the launch shim only works on Windows.
#[cfg(not(windows))]
fn main() {
    std::process::exit(1);
}
