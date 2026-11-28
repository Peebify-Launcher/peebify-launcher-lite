// ------------ NVIDIA Auto Shader Compilation ------------
// NVIDIA App's Automatic Shader Compilation: a driver level (nvapi.rs) that compiles only through the idle task the
// driver's NvOSC.exe registers. Reads that task, plans a switch, runs NvOSC.exe in the GPU tool and words failures.

use std::path::{Component, Path};

use super::nvapi::AutoShader;

pub const TASK: &str = "NVIDIA Shader Compiler";
pub const REGISTER: &str = "-register";
pub const DEREGISTER: &str = "-deregister";
const PRIORITIES: [u32; 3] = [10, 4, 2];
const EXITS: [&str; 12] = [
    "no error",
    "a general failure",
    "a major error",
    "a library that wouldn't load",
    "a start-up failure",
    "a task scheduler failure",
    "a memory or resource failure",
    "a configuration or command line error",
    "a compile error",
    "a file or disk cache error",
    "a memory leak",
    "a thread pool that wouldn't start",
];

// ------------ State And Steps ------------
// A task is ready when enabled, running the active driver's NvOSC.exe with the priority it gives the level (10, 4, 2);
// unreadable XML is enabled but not ready. A switch writes the level and runs NvOSC.exe only where not yet as asked.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Task {
    pub enabled: bool,
    pub ready: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct State {
    pub level: AutoShader,
    pub task: Task,
}

impl State {
    // Tells whether the driver level and idle task already match the level asked for.
    pub fn is(self, wanted: AutoShader) -> bool {
        self.level == wanted
            && match wanted {
                AutoShader::Off => !self.task.enabled,
                _ => self.task.ready,
            }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Steps {
    pub write: bool,
    pub run: Option<&'static str>,
}

// Plans a switch, writing the level only when it differs and running NvOSC.exe unless all already matches.
pub fn steps(now: Option<State>, wanted: AutoShader) -> Steps {
    if now.is_some_and(|state| state.is(wanted)) {
        return Steps { write: false, run: None };
    }
    let run = if wanted == AutoShader::Off { DEREGISTER } else { REGISTER };
    Steps { write: now.is_none_or(|state| state.level != wanted), run: Some(run) }
}

// Finds an XML element by name and gives its inner text, empty for a self-closing one.
fn element<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    let open = format!("<{name}");
    let mut from = 0;
    loop {
        let start = from + xml[from..].find(&open)?;
        let after = start + open.len();
        let next = xml[after..].chars().next()?;
        if next == '>' || next == '/' || next.is_whitespace() {
            let end = after + xml[after..].find('>')?;
            if xml[..end].ends_with('/') {
                return Some("");
            }
            let close = format!("</{name}>");
            let inner = end + 1;
            return Some(&xml[inner..inner + xml[inner..].find(&close)?]);
        }
        from = after;
    }
}

// Reads the idle task XML into whether it is enabled and ready for the level and this driver's NvOSC.exe.
pub fn task_of(xml: Option<&str>, level: AutoShader, nvosc: Option<&Path>) -> Task {
    let Some(xml) = xml.map(str::trim).filter(|xml| !xml.is_empty()) else {
        return Task::default();
    };
    let unreadable = Task { enabled: true, ready: false };
    let Some(task) = element(xml, "Task") else {
        return unreadable;
    };
    let settings = element(task, "Settings");
    let enabled = match settings.and_then(|s| element(s, "Enabled")).map(str::trim) {
        None => true,
        Some(value) if value.eq_ignore_ascii_case("true") => true,
        Some(value) if value.eq_ignore_ascii_case("false") => false,
        Some(_) => return unreadable,
    };
    let command = element(task, "Actions").and_then(|a| element(a, "Exec")).and_then(|e| element(e, "Command"));
    let runs_nvosc = match (command.map(|c| c.trim().trim_matches('"')), nvosc) {
        (Some(command), Some(nvosc)) => command.eq_ignore_ascii_case(&nvosc.to_string_lossy()),
        _ => false,
    };
    let priority = settings.and_then(|s| element(s, "Priority")).and_then(|p| p.trim().parse::<u32>().ok());
    let priority_fits = match (level, priority) {
        (AutoShader::Off, _) => true,
        (level, Some(priority)) if PRIORITIES.contains(&priority) => PRIORITIES[level.raw() as usize - 1] == priority,
        _ => true,
    };
    Task { enabled, ready: enabled && runs_nvosc && priority_fits }
}

// ------------ What Went Wrong ------------
// Each failure names its step and whether the setting was saved, with NvOSC.exe's named exit codes and its last error
// line as the reason; one with no end after a minute may still be working, so a retry waits a minute.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Ran {
    Exited(i32),
    TimedOut,
    NotStarted(String),
}

// Gives NvOSC.exe's name for an exit code, or a fallback when it has none.
pub fn exit_name(code: i32) -> &'static str {
    usize::try_from(code).ok().and_then(|index| EXITS.get(index)).copied().unwrap_or("an error it has no name for")
}

// Picks NvOSC.exe's last line with an error code, else its last line before it says it is exiting.
pub fn reason_line(output: &str) -> Option<&str> {
    let lines = || output.lines().map(str::trim).filter(|line| !line.is_empty());
    lines()
        .filter(|line| line.to_ascii_lowercase().contains("0x"))
        .last()
        .or_else(|| lines().filter(|line| !line.starts_with("Exiting")).last())
}

// Replaces the user's folder name in a path with %USERNAME%, in any case.
pub fn mask_user(text: &str, user: &str) -> String {
    if user.is_empty() {
        return text.to_string();
    }
    let needle = format!("\\users\\{}\\", user.to_ascii_lowercase());
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    while let Some(found) = lower[from..].find(&needle) {
        out.push_str(&text[from..from + found]);
        out.push_str("\\Users\\%USERNAME%\\");
        from += found + needle.len();
    }
    out.push_str(&text[from..]);
    out
}

// Gives the lead-in a failure message uses when the setting was already saved.
fn saved_note(saved: bool) -> &'static str {
    if saved {
        "The setting is saved, but "
    } else {
        ""
    }
}

// Words a failed NvOSC.exe run with its step, whether the setting was saved and how to retry.
pub fn nvosc_failure(arg: &str, ran: &Ran, saved: bool, output: &str) -> String {
    let task = if arg == DEREGISTER { "removed" } else { "set up" };
    let said = reason_line(output).map(|reason| format!(" NvOSC.exe said: {reason}")).unwrap_or_default();
    let saved = saved_note(saved);
    match ran {
        Ran::TimedOut => format!(
            "{saved}NvOSC.exe {arg} was still running after a minute, so NVIDIA's idle compile task may not be {task} \
             yet.{said} Wait a minute before applying again."
        ),
        Ran::Exited(code) => format!(
            "{saved}NVIDIA's idle compile task wasn't {task}: NvOSC.exe {arg} ended with {} (exit code {code}).{said} \
             Apply again to retry.",
            exit_name(*code)
        ),
        Ran::NotStarted(error) => format!("{saved}NvOSC.exe {arg} couldn't start ({error}). Apply again to retry."),
    }
}

// Names what still differs after a switch, or none when the state now matches.
pub fn not_switched(wanted: AutoShader, after: Option<State>, arg: &str, saved: bool) -> Option<String> {
    let saved = saved_note(saved);
    match after {
        Some(state) if state.is(wanted) => None,
        Some(state) if state.level != wanted => Some(format!(
            "{saved}the driver still reads {} after NvOSC.exe {arg}. Apply again to retry.",
            state.level.as_str()
        )),
        Some(_) => Some(format!(
            "{saved}NvOSC.exe {arg} finished and NVIDIA's idle compile task {}. Apply again to retry.",
            if wanted == AutoShader::Off { "is still enabled" } else { "still isn't set up" }
        )),
        None => Some(format!("{saved}Peebify couldn't read the setting back after NvOSC.exe {arg}. Apply again to retry.")),
    }
}

// Refuses turning it on while the driver's shader cache is off.
pub fn refusal(wanted: AutoShader, cache_off: bool) -> Option<&'static str> {
    (wanted != AutoShader::Off && cache_off).then_some(
        "The driver's shader cache is turned off, so there is nothing to compile into. Set a cache size first.",
    )
}

// Refuses when Windows ran the GPU tool as another account than the caller's, or one it can't read.
pub fn account_mismatch(own: Option<&str>, caller: &str) -> Option<&'static str> {
    (!own.is_some_and(|own| own.eq_ignore_ascii_case(caller))).then_some(
        "Windows ran the GPU tool as another account, so nothing was changed: NVIDIA's idle compile task would belong to \
         that account instead of yours. Apply again and approve the prompt with your own account.",
    )
}

// Tells whether a folder lies strictly inside the driver store, refusing dot segments.
pub fn inside(store: &Path, dir: &Path) -> bool {
    let store = store.to_string_lossy().trim_end_matches(['\\', '/']).to_ascii_lowercase();
    let dir_text = dir.to_string_lossy().to_ascii_lowercase();
    !dir.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        && dir_text.strip_prefix(&store).is_some_and(|rest| rest.starts_with(['\\', '/']) && rest.len() > 1)
}

#[cfg(windows)]
pub use imp::{apply, nvosc_path, read_state};

#[cfg(windows)]
mod imp {
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_MULTI_SZ};
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    use super::*;
    use crate::shaders::nvapi::{self, WriteError};
    use crate::shaders::{display_driver_keys, registry_text};

    const NVIDIA: u32 = 0x10de;
    const NVOSC_WAIT: Duration = Duration::from_secs(60);

    // Gives the Windows System32 folder.
    fn system_dir() -> Option<PathBuf> {
        let mut buffer = [0u16; 260];
        let len = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
        (len > 0 && len < buffer.len()).then(|| PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
    }

    // Lists the folders of the NVIDIA display drivers' user-mode DLLs from the registry.
    fn nvidia_driver_folders() -> Vec<PathBuf> {
        let first = |key: &str| {
            registry_text(HKEY_LOCAL_MACHINE, key, "UserModeDriverName", RRF_RT_REG_MULTI_SZ)
                .and_then(|names| names.split('\0').map(str::trim).find(|n| !n.is_empty()).map(PathBuf::from))
        };
        let dlls = display_driver_keys(NVIDIA).into_iter().filter_map(|key| first(&key));
        dlls.filter_map(|dll| dll.parent().map(Path::to_path_buf)).collect()
    }

    // Finds the active NVIDIA driver's NvOSC.exe inside the driver store, or none.
    pub fn nvosc_path() -> Option<PathBuf> {
        let store = system_dir()?.join("DriverStore").join("FileRepository");
        nvidia_driver_folders()
            .into_iter()
            .filter(|folder| inside(&store, folder))
            .map(|folder| folder.join("NvOSC.exe"))
            .find(|exe| exe.is_file())
    }

    // Reads the idle task's XML through schtasks, trying the user's own task before the global one.
    fn task_xml() -> Option<String> {
        let schtasks = system_dir()?.join("schtasks.exe");
        let user = std::env::var("USERNAME").unwrap_or_default();
        let own = (!user.is_empty()).then(|| format!("\\Users\\{user}\\{TASK}"));
        own.into_iter().chain([format!("\\{TASK}")]).find_map(|name| {
            let out = Command::new(&schtasks)
                .args(["/Query", "/TN", name.as_str(), "/XML"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .output()
                .ok()?;
            out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
        })
    }

    // Reads the driver level and the idle task's state, or none when the level can't be read.
    pub fn read_state() -> Option<State> {
        let level = nvapi::read_auto_shader().ok().flatten()?;
        let task = task_of(task_xml().as_deref(), level, nvosc_path().as_deref());
        Some(State { level, task })
    }

    // Runs NvOSC.exe with one argument, waiting up to a minute, and gives how it ended and its output.
    fn run(exe: &Path, arg: &str) -> (Ran, String) {
        let child = Command::new(exe)
            .arg(arg)
            .current_dir(exe.parent().unwrap_or(Path::new(".")))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
        let child = match child {
            Ok(child) => child,
            Err(e) => return (Ran::NotStarted(e.to_string()), String::new()),
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(child.wait_with_output());
        });
        match receiver.recv_timeout(NVOSC_WAIT) {
            Ok(Ok(out)) => {
                let text = [out.stdout, out.stderr].map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).join("\n");
                (Ran::Exited(out.status.code().unwrap_or(-1)), text)
            }
            Ok(Err(e)) => (Ran::NotStarted(e.to_string()), String::new()),
            Err(_) => (Ran::TimedOut, String::new()),
        }
    }

    // Switches Automatic Shader Compilation to the level asked for, telling whether anything changed.
    pub fn apply(wanted: AutoShader) -> Result<bool, WriteError> {
        let steps = steps(read_state(), wanted);
        let Some(arg) = steps.run else {
            return Ok(false);
        };
        let cache_off = nvapi::read_cache_limit().is_ok_and(|limit| limit.off());
        if let Some(why) = refusal(wanted, cache_off) {
            return Err(WriteError::Failed(why.into()));
        }
        let exe = nvosc_path().ok_or_else(|| {
            WriteError::Failed(
                "NvOSC.exe wasn't found in the NVIDIA driver's folder, so nothing was changed. Automatic Shader \
                 Compilation needs driver 610 or later."
                    .into(),
            )
        })?;
        if steps.write {
            nvapi::write_auto_shader(wanted).map_err(|e| match e {
                WriteError::Failed(e) => {
                    WriteError::Failed(format!("The NVIDIA driver didn't save the setting, so nothing was changed: {e}."))
                }
                e => e,
            })?;
        }
        let (ran, output) = run(&exe, arg);
        if ran != Ran::Exited(0) {
            let output = mask_user(&output, &std::env::var("USERNAME").unwrap_or_default());
            return Err(WriteError::Failed(nvosc_failure(arg, &ran, steps.write, &output)));
        }
        match not_switched(wanted, read_state(), arg, steps.write) {
            Some(message) => Err(WriteError::Failed(message)),
            None => Ok(true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NVOSC: &str = r"C:\Windows\System32\DriverStore\FileRepository\nv_dispi.inf_amd64_feedb8c0271ca811\NvOSC.exe";

    fn task_xml(enabled: Option<&str>, priority: &str, command: &str) -> String {
        let enabled = enabled.map(|e| format!("<Enabled>{e}</Enabled>")).unwrap_or_default();
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-16\"?>\r\r\n<Task version=\"1.2\" xmlns=\"http://schemas.microsoft.com/windows/2004/02/mit/task\">\
             <Settings><MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>{enabled}<Priority>{priority}</Priority>\
             <IdleSettings><Duration>PT1M</Duration></IdleSettings></Settings><Triggers><IdleTrigger /></Triggers>\
             <Actions Context=\"Author\"><Exec><Command>{command}</Command><Arguments>-runTool</Arguments></Exec></Actions></Task>"
        )
    }

    fn on(level: AutoShader, enabled: bool, ready: bool) -> Option<State> {
        Some(State { level, task: Task { enabled, ready } })
    }

    #[test]
    fn switching_does_only_what_differs_and_nothing_when_the_state_already_matches() {
        let none = Steps { write: false, run: None };
        assert_eq!(steps(on(AutoShader::Medium, true, true), AutoShader::Medium), none, "already on");
        assert_eq!(steps(on(AutoShader::Off, false, false), AutoShader::Off), none, "already off");
        let register = |write| Steps { write, run: Some(REGISTER) };
        assert_eq!(steps(on(AutoShader::Medium, true, true), AutoShader::High), register(true), "a level change");
        assert_eq!(steps(on(AutoShader::High, true, false), AutoShader::High), register(false), "the task needs repair");
        assert_eq!(steps(on(AutoShader::Off, false, false), AutoShader::Low), register(true));
        assert_eq!(steps(None, AutoShader::Low), register(true), "an unreadable level is written as asked");
        let deregister = |write| Steps { write, run: Some(DEREGISTER) };
        assert_eq!(steps(on(AutoShader::Off, true, false), AutoShader::Off), deregister(false), "a task left enabled");
        assert_eq!(steps(on(AutoShader::Low, true, true), AutoShader::Off), deregister(true));
        assert_eq!(steps(None, AutoShader::Off), deregister(true));
    }

    #[test]
    fn the_task_is_ready_when_enabled_running_this_drivers_nvosc_at_the_levels_priority() {
        let nvosc = Some(Path::new(NVOSC));
        let ready = |xml: &str, level| task_of(Some(xml), level, nvosc);
        let quoted = format!("\"{}\"", NVOSC.to_ascii_uppercase());
        assert_eq!(ready(&task_xml(None, "4", &quoted), AutoShader::Medium), Task { enabled: true, ready: true });
        assert_eq!(ready(&task_xml(Some("true"), "10", NVOSC), AutoShader::Low), Task { enabled: true, ready: true });
        assert_eq!(ready(&task_xml(Some("false"), "4", NVOSC), AutoShader::Medium), Task { enabled: false, ready: false });
        assert_eq!(ready(&task_xml(None, "2", NVOSC), AutoShader::Medium), Task { enabled: true, ready: false }, "High's priority");
        assert!(ready(&task_xml(None, "7", NVOSC), AutoShader::High).ready, "a priority NvOSC never writes isn't judged");
        let older = NVOSC.replace("feedb8c0271ca811", "0123456789abcdef");
        assert_eq!(ready(&task_xml(None, "4", &older), AutoShader::Medium), Task { enabled: true, ready: false }, "another driver's");
        assert!(!task_of(Some(&task_xml(None, "4", NVOSC)), AutoShader::Medium, None).ready, "no NvOSC.exe was found");
        assert_eq!(task_of(None, AutoShader::Medium, nvosc), Task::default(), "no task");
        assert_eq!(task_of(Some("  "), AutoShader::Off, nvosc), Task::default());
        let unreadable = Task { enabled: true, ready: false };
        assert_eq!(ready("<Task><Settings>", AutoShader::Low), unreadable, "XML that won't parse");
        assert_eq!(ready(&task_xml(Some("maybe"), "10", NVOSC), AutoShader::Low), unreadable);
    }

    #[test]
    fn off_is_the_setting_off_with_no_enabled_task_and_a_level_needs_its_task_ready() {
        assert!(on(AutoShader::Off, false, false).unwrap().is(AutoShader::Off));
        assert!(!on(AutoShader::Off, true, true).unwrap().is(AutoShader::Off));
        assert!(on(AutoShader::Low, true, true).unwrap().is(AutoShader::Low));
        assert!(!on(AutoShader::Low, true, false).unwrap().is(AutoShader::Low));
        assert!(!on(AutoShader::Low, true, true).unwrap().is(AutoShader::High));
    }

    #[test]
    fn nvoscs_reason_is_its_last_line_with_an_error_code_else_its_last_line_before_exiting() {
        let output = "Registering task\nCreate failed hr=0x80070005\nAccess denied\nExiting with code 5\n";
        assert_eq!(reason_line(output), Some("Create failed hr=0x80070005"));
        assert_eq!(reason_line("Starting\r\nThe old task couldn't be removed\r\nExiting with code 5"), Some("The old task couldn't be removed"));
        assert_eq!(reason_line("Exiting with code 1\n\n"), None);
        assert_eq!(reason_line(""), None);
    }

    #[test]
    fn nvoscs_exit_codes_have_names_and_an_unknown_one_says_so() {
        assert_eq!(exit_name(0), "no error");
        assert_eq!(exit_name(5), "a task scheduler failure");
        assert_eq!(exit_name(11), "a thread pool that wouldn't start");
        assert_eq!(exit_name(12), "an error it has no name for");
        assert_eq!(exit_name(-1), "an error it has no name for");
    }

    #[test]
    fn a_failure_says_which_step_failed_whether_the_setting_is_saved_and_how_to_retry() {
        let failed = nvosc_failure(REGISTER, &Ran::Exited(5), true, "x\nhr=0x1\nExiting with code 5");
        assert!(failed.starts_with("The setting is saved, but NVIDIA's idle compile task wasn't set up"), "{failed}");
        assert!(failed.contains("a task scheduler failure (exit code 5)") && failed.contains("NvOSC.exe said: hr=0x1"));
        assert!(failed.ends_with("Apply again to retry."));
        let removed = nvosc_failure(DEREGISTER, &Ran::Exited(1), false, "");
        assert!(removed.starts_with("NVIDIA's idle compile task wasn't removed") && !removed.contains("said"));
        let slow = nvosc_failure(REGISTER, &Ran::TimedOut, true, "");
        assert!(slow.contains("still running after a minute") && slow.ends_with("Wait a minute before applying again."));
        let missing = nvosc_failure(REGISTER, &Ran::NotStarted("access denied".into()), false, "");
        assert_eq!(missing, "NvOSC.exe -register couldn't start (access denied). Apply again to retry.");
    }

    #[test]
    fn reading_back_names_what_still_differs() {
        assert_eq!(not_switched(AutoShader::High, on(AutoShader::High, true, true), REGISTER, true), None);
        let level = not_switched(AutoShader::High, on(AutoShader::Low, true, true), REGISTER, true).unwrap();
        assert!(level.starts_with("The setting is saved, but the driver still reads low"));
        let task = not_switched(AutoShader::Off, on(AutoShader::Off, true, false), DEREGISTER, false).unwrap();
        assert!(task.contains("is still enabled") && task.starts_with("NvOSC.exe -deregister finished"));
        assert!(not_switched(AutoShader::Low, None, REGISTER, true).unwrap().contains("couldn't read the setting back"));
    }

    #[test]
    fn turning_it_on_is_refused_while_the_drivers_cache_is_off() {
        assert!(refusal(AutoShader::Medium, true).is_some());
        assert!(refusal(AutoShader::Off, true).is_none(), "turning it off is always fine");
        assert!(refusal(AutoShader::High, false).is_none());
    }

    #[test]
    fn the_tool_refuses_when_windows_ran_it_as_another_account() {
        let sid = "S-1-5-21-264137285-884415880-1686759559-1000";
        assert_eq!(account_mismatch(Some(sid), sid), None);
        assert_eq!(account_mismatch(Some(&sid.to_ascii_lowercase()), sid), None);
        let other = account_mismatch(Some("S-1-5-21-1-2-3-500"), sid).unwrap();
        assert!(other.starts_with("Windows ran the GPU tool as another account, so nothing was changed"));
        assert!(account_mismatch(None, sid).is_some(), "an account it can't read isn't trusted");
    }

    #[test]
    fn nvoscs_folder_must_be_inside_the_driver_store() {
        let store = Path::new(r"C:\WINDOWS\System32\DriverStore\FileRepository");
        assert!(inside(store, Path::new(r"C:\Windows\System32\DriverStore\FileRepository\nv_dispi.inf_amd64_1")));
        assert!(!inside(store, Path::new(r"C:\Windows\System32\DriverStore\FileRepository")));
        assert!(!inside(store, Path::new(r"C:\Windows\System32\DriverStore\FileRepositoryX\nv")));
        assert!(!inside(store, Path::new(r"C:\Windows\System32\DriverStore\FileRepository\..\..\evil")));
        assert!(!inside(store, Path::new(r"D:\nvidia\nv_dispi.inf_amd64_1")));
    }

    #[test]
    fn a_user_folder_in_nvoscs_output_is_masked() {
        let text = r"Task \Users\Yudoki\NVIDIA Shader Compiler failed; \USERS\yudoki\x";
        assert_eq!(mask_user(text, "Yudoki"), r"Task \Users\%USERNAME%\NVIDIA Shader Compiler failed; \Users\%USERNAME%\x");
        assert_eq!(mask_user(text, ""), text);
    }
}
