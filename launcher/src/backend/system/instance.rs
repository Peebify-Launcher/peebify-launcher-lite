// ------------ Single Instance ------------
// Keeps one copy of the launcher running: the three names, the claim, the sender and receiver of a second start
// with both payload formats, and the release.

use std::time::Duration;

use parking_lot::Mutex;
use peebify_ui::thread::Ui;
use peebify_ui::window::{self, Sent};

use crate::backend::BackendState;
use super::host::{App, IDENTIFIER};
use super::native;

pub(crate) const QUIT_FOR_UPDATE_FLAG: &str = "--quit-for-update";

const BAR_PAYLOAD: usize = 1542;
const NUL_PAYLOAD: usize = 1543;
const FIND_TRIES: u32 = 40;
const FIND_EVERY: Duration = Duration::from_millis(25);
const FORWARD_WAIT: Duration = Duration::from_secs(10);

pub(crate) enum Claim {
    First,
    Second,
}

struct Names {
    mutex: String,
    class: String,
    window: String,
}

struct Held(isize);

static HELD: parking_lot::Mutex<Option<Held>> = parking_lot::Mutex::new(None);

// Claims the single-instance mutex and tells whether this copy is the first or a second start.
pub(crate) fn claim() -> Claim {
    match claim_as(&names(IDENTIFIER)) {
        Some(held) => {
            *HELD.lock() = Some(held);
            Claim::First
        }
        None => Claim::Second,
    }
}

// Lets go of the single-instance claim so a new copy can start as the first.
pub(crate) fn release() {
    HELD.lock().take();
}

// Builds the mutex, window class and window names from an app identifier.
fn names(identifier: &str) -> Names {
    Names {
        mutex: format!("{identifier}-sim"),
        class: format!("{identifier}-sic"),
        window: format!("{identifier}-siw"),
    }
}

// Creates the named mutex, or None when another copy already holds it.
fn claim_as(names: &Names) -> Option<Held> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let name = peebify_helpers::common::wide(&names.mutex);
    let handle = unsafe { CreateMutexW(std::ptr::null(), 1, name.as_ptr()) };
    let error = unsafe { GetLastError() };
    if error == ERROR_ALREADY_EXISTS {
        if !handle.is_null() {
            unsafe { CloseHandle(handle) };
        }
        return None;
    }
    if handle.is_null() {
        log::warn!("The single-instance mutex could not be made (error {error}), so this copy starts as the first.");
    }
    Some(Held(handle as isize))
}

impl Drop for Held {
    // Closes the single-instance mutex handle.
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0 as _) };
        }
    }
}

// ------------ The Sender ------------
// What a second start does: it finds the first copy's window and hands over its folder and arguments in the one
// payload every receiver reads, then leaves.

// Hands this start's folder and arguments to the running copy, logging when it cannot be reached.
pub(crate) fn forward() {
    let cwd = std::env::current_dir().unwrap_or_default().to_string_lossy().into_owned();
    let args: Vec<String> = std::env::args_os().map(|arg| arg.to_string_lossy().into_owned()).collect();
    match forward_to(&names(IDENTIFIER), &cwd, &args) {
        Sent::Delivered => {}
        Sent::NotFound => log::warn!("A launcher is already running, but its single-instance window was not found."),
        Sent::TimedOut => log::warn!(
            "A launcher is already running, but it did not take this start's arguments within {} s.",
            FORWARD_WAIT.as_secs()
        ),
    }
}

// Sends the folder and arguments to the running copy's hidden window and reports how it went.
fn forward_to(names: &Names, cwd: &str, args: &[String]) -> Sent {
    let payload = encode(cwd, args);
    window::send_data(&names.class, &names.window, BAR_PAYLOAD, &payload, FIND_TRIES, FIND_EVERY, FORWARD_WAIT)
}

// Builds the bar-separated payload with one closing NUL that every receiver reads.
fn encode(cwd: &str, args: &[String]) -> Vec<u8> {
    format!("{cwd}|{}\0", args.join("|")).into_bytes()
}

// ------------ The Receiver ------------
// What the first copy does with a second start: it reads either payload format, then quits for setup or shows the
// window. A start that comes before the backend is built is kept (a quit outranks a show) and served once it is.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    Quit,
    Show,
}

// Opens the hidden window that receives second starts, logging when it cannot be made.
pub(crate) fn listen(ui: &mut Ui, host: App) {
    if !listen_as(ui, &names(IDENTIFIER), move |args| second_start(&host, &args)) {
        log::error!("The single-instance window could not be made, so a second start will not reach this launcher.");
    }
}

// Opens the hidden window under the given names and passes each decoded argument list on.
fn listen_as(ui: &mut Ui, names: &Names, received: impl Fn(Vec<String>) + 'static) -> bool {
    window::listen(ui, &names.class, &names.window, move |kind, bytes| {
        if let Some(args) = decode(kind, bytes) {
            received(args);
        }
    })
}

// Reads the arguments from a bar or NUL separated payload, or None for an unknown kind.
fn decode(kind: usize, bytes: &[u8]) -> Option<Vec<String>> {
    let (bytes, separator) = match kind {
        NUL_PAYLOAD => (bytes, '\0'),
        BAR_PAYLOAD => (bytes.split(|byte| *byte == 0).next().unwrap_or_default(), '|'),
        _ => return None,
    };
    let text = String::from_utf8_lossy(bytes);
    Some(text.split(separator).skip(1).map(str::to_string).collect())
}

// Tells whether a second start asks the launcher to quit for an update or to show itself.
fn request(args: &[String]) -> Request {
    if args.iter().any(|arg| arg == QUIT_FOR_UPDATE_FLAG) {
        Request::Quit
    } else {
        Request::Show
    }
}

static WANTED: Mutex<Option<Request>> = Mutex::new(None);

// Quits the launcher or shows its window, as the second start asked.
fn act(state: &BackendState, request: Request) {
    match request {
        Request::Quit => {
            log::info!("quit requested by setup");
            state.window.quit_app();
        }
        Request::Show => state.window.show_asked(),
    }
}

// Handles a second start's arguments as a quit or show request.
fn second_start(host: &App, args: &[String]) {
    serve(&WANTED, host, request(args), act);
}

// Serves a second start that arrived before the backend was built.
pub(crate) fn serve_early_start(host: &App) {
    serve_kept(&WANTED, host, act);
}

// Keeps a request for later, never letting a show replace a kept quit.
fn keep(kept: &mut Option<Request>, request: Request) {
    if *kept != Some(Request::Quit) {
        *kept = Some(request);
    }
}

// Acts on a request now, keeping it when the backend is not built and ignoring a show while leaving.
fn serve(wanted: &Mutex<Option<Request>>, host: &App, request: Request, act: impl FnOnce(&BackendState, Request)) {
    let state = {
        let mut kept = wanted.lock();
        match host.try_backend() {
            Some(state) => state,
            None => {
                log::info!("A second start came before the backend was built; it is served once it is.");
                keep(&mut kept, request);
                return;
            }
        }
    };
    let leaving = native::exiting() || state.window.is_quitting();
    if request == Request::Show && leaving {
        return;
    }
    act(state, request);
}

// Takes the kept request, if any, and serves it.
fn serve_kept(wanted: &Mutex<Option<Request>>, host: &App, act: impl FnOnce(&BackendState, Request)) {
    let kept = wanted.lock().take();
    if let Some(request) = kept {
        serve(wanted, host, request, act);
    }
}

// ------------ Tests ------------
// The payload bytes against the steps of the plugin this replaces, the second start's rules, and a real mutex and
// hidden window under names made from this process's id.

#[cfg(test)]
mod tests {
    use std::ffi::CStr;
    use std::sync::{mpsc, Arc, Mutex};

    use super::super::config::LauncherConfig;
    use super::super::fs_util::TempDir;
    use super::*;

    const LONG_WAIT: Duration = Duration::from_secs(30);

    fn test_names(tag: &str) -> Names {
        names(&format!("peebify-instance-test-{}-{tag}", std::process::id()))
    }

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    fn samples() -> Vec<(&'static str, Vec<String>)> {
        vec![
            ("C:\\Program Files\\Peebify", strings(&["C:\\Program Files\\Peebify\\Peebify Launcher.exe"])),
            ("C:\\Games", strings(&["Peebify Launcher.exe", QUIT_FOR_UPDATE_FLAG])),
            ("D:\\Spiele\\Größe 東京", strings(&["launcher.exe", "--after-recovery", "名前"])),
            ("", strings(&["launcher.exe", "", "--last"])),
        ]
    }

    fn the_older_plugins_payload(cwd: &str, args: &[String]) -> Vec<u8> {
        let args = args.join("|");
        let data = format!("{cwd}|{args}\0",);
        data.as_bytes().to_vec()
    }

    fn the_newer_plugins_payload(cwd: &str, args: &[String]) -> Vec<u8> {
        let mut data = cwd.to_string();
        for arg in args {
            data.push('\0');
            data.push_str(arg);
        }
        data.as_bytes().to_vec()
    }

    fn the_older_plugins_receiver(kind: usize, bytes: &[u8]) -> Option<(String, Vec<String>)> {
        assert_eq!(bytes.last(), Some(&0));
        if kind != 1542 {
            return None;
        }
        let data = unsafe { CStr::from_ptr(bytes.as_ptr() as _).to_string_lossy() };
        let mut s = data.split('|');
        let cwd = s.next().unwrap();
        let args = s.map(|s| s.to_string()).collect();
        Some((cwd.to_string(), args))
    }

    fn the_newer_plugins_receiver(kind: usize, bytes: &[u8]) -> Option<(String, Vec<String>)> {
        let separator = match kind {
            1543 => '\0',
            1542 => '|',
            _ => return None,
        };
        let bytes = if separator == '|' { bytes.split(|b| *b == 0).next().unwrap_or_default() } else { bytes };
        let data = String::from_utf8_lossy(bytes);
        let mut s = data.split(separator);
        let cwd = s.next().unwrap_or_default().to_string();
        let args = s.map(|s| s.to_string()).collect();
        Some((cwd, args))
    }

    fn with_a_backend(dir: &TempDir) -> App {
        let app = App::new();
        let config = LauncherConfig::load(dir.path());
        app.set_backend(BackendState::assemble(&app, dir.path().to_path_buf(), config));
        app
    }

    #[test]
    fn the_instance_names_come_from_the_app_identifier() {
        assert_eq!(IDENTIFIER, "com.peebify.launcher");
        let real = names(IDENTIFIER);
        assert_eq!(real.mutex, "com.peebify.launcher-sim");
        assert_eq!(real.class, "com.peebify.launcher-sic");
        assert_eq!(real.window, "com.peebify.launcher-siw");
        let other = names("some.other.app");
        assert_eq!(other.mutex, "some.other.app-sim");
        assert_eq!(other.class, "some.other.app-sic");
        assert_eq!(other.window, "some.other.app-siw");
    }

    #[test]
    fn a_second_instance_sends_the_payload_every_receiver_reads() {
        let names = test_names("sends");
        let cwd = "C:\\Program Files\\Peebify Launcher";
        let args = strings(&["C:\\Program Files\\Peebify Launcher\\Peebify Launcher.exe", QUIT_FOR_UPDATE_FLAG]);
        let running = peebify_ui::thread::start(|_| {}).unwrap();
        assert!(running.wait_ready(LONG_WAIT));
        let got = Arc::new(Mutex::new(Vec::new()));
        let (kept, class, title) = (got.clone(), names.class.clone(), names.window.clone());
        let (opened, open) = mpsc::channel();
        running.poster().post(move |ui| {
            let keep = move |kind: usize, bytes: &[u8]| kept.lock().unwrap().push((kind, bytes.to_vec()));
            opened.send(window::listen(ui, &class, &title, keep)).unwrap();
        });
        assert!(open.recv_timeout(LONG_WAIT).unwrap());

        assert_eq!(forward_to(&names, cwd, &args), Sent::Delivered);
        let got = got.lock().unwrap().clone();
        assert_eq!(got.len(), 1);
        let (kind, bytes) = &got[0];
        assert_eq!(*kind, 1542);
        assert_eq!(*bytes, the_older_plugins_payload(cwd, &args));
        assert_eq!(the_older_plugins_receiver(*kind, bytes), Some((cwd.to_string(), args.clone())));
        assert_eq!(the_newer_plugins_receiver(*kind, bytes), Some((cwd.to_string(), args.clone())));
        assert_eq!(decode(*kind, bytes), Some(args));
        assert!(running.stop(LONG_WAIT));
    }

    #[test]
    fn the_legacy_payload_ends_with_one_counted_nul() {
        let bytes = encode("C:\\dir", &strings(&["launcher.exe", "--flag"]));
        assert_eq!(bytes, b"C:\\dir|launcher.exe|--flag\0");
        for (cwd, args) in samples().into_iter().chain([("C:\\none", Vec::new())]) {
            let bytes = encode(cwd, &args);
            assert_eq!(bytes, the_older_plugins_payload(cwd, &args));
            assert_eq!(bytes.last(), Some(&0));
            assert_eq!(bytes.iter().filter(|byte| **byte == 0).count(), 1);
        }
    }

    #[test]
    fn the_payload_an_old_receiver_parses_gives_back_the_arguments_sent() {
        for (cwd, args) in samples() {
            let bytes = encode(cwd, &args);
            assert_eq!(the_older_plugins_receiver(BAR_PAYLOAD, &bytes), Some((cwd.to_string(), args.clone())));
            assert_eq!(the_newer_plugins_receiver(BAR_PAYLOAD, &bytes), Some((cwd.to_string(), args.clone())));
            assert_eq!(request(&the_older_plugins_receiver(BAR_PAYLOAD, &bytes).unwrap().1), request(&args));
        }
    }

    #[test]
    fn the_receiver_reads_the_nul_separated_payload_of_newer_senders() {
        let mut all = samples();
        all.push(("C:\\bars", strings(&["launcher.exe", "one|two", "--name=a|b"])));
        all.push(("C:\\empty-last", strings(&["launcher.exe", ""])));
        all.push(("C:\\none", Vec::new()));
        for (cwd, args) in all {
            let bytes = the_newer_plugins_payload(cwd, &args);
            assert_eq!(decode(1543, &bytes), Some(args.clone()));
            assert_eq!(decode(1543, &bytes), the_newer_plugins_receiver(1543, &bytes).map(|(_, args)| args));
        }
        assert_eq!(decode(1543, b""), Some(Vec::new()));
        assert_eq!(decode(1543, b"C:\\dir\0a\0"), Some(strings(&["a", ""])));
    }

    #[test]
    fn the_receiver_reads_the_bar_separated_payload_of_older_senders() {
        for (cwd, args) in samples() {
            let bytes = the_older_plugins_payload(cwd, &args);
            assert_eq!(decode(1542, &bytes), Some(args.clone()));
            assert_eq!(decode(1542, &bytes), the_newer_plugins_receiver(1542, &bytes).map(|(_, args)| args));
        }
        assert_eq!(decode(1542, b"C:\\dir|a|b\0left|over"), Some(strings(&["a", "b"])));
        assert_eq!(decode(1542, b"C:\\dir|a|b"), Some(strings(&["a", "b"])));
        assert_eq!(decode(1542, b"C:\\dir|\0"), Some(strings(&[""])));
        assert_eq!(decode(1542, b""), Some(Vec::new()));
    }

    #[test]
    fn an_unknown_payload_kind_is_ignored() {
        let bytes = encode("C:\\dir", &strings(&["launcher.exe", QUIT_FOR_UPDATE_FLAG]));
        for kind in [0, 1, 1541, 1544, usize::MAX] {
            assert_eq!(decode(kind, &bytes), None);
            assert_eq!(the_newer_plugins_receiver(kind, &bytes), None);
        }
        assert!(decode(BAR_PAYLOAD, &bytes).is_some());
        assert!(decode(NUL_PAYLOAD, &bytes).is_some());
    }

    #[test]
    fn only_the_exact_quit_flag_means_quit_and_everything_else_means_show() {
        assert_eq!(request(&strings(&["launcher.exe", "--quit-for-update"])), Request::Quit);
        assert_eq!(request(&strings(&["--quit-for-update"])), Request::Quit);
        assert_eq!(request(&strings(&["launcher.exe", "--other", "--quit-for-update", "--more"])), Request::Quit);
        for args in [
            strings(&[]),
            strings(&["launcher.exe"]),
            strings(&["launcher.exe", "--quit-for-update=1"]),
            strings(&["launcher.exe", "--QUIT-FOR-UPDATE"]),
            strings(&["launcher.exe", " --quit-for-update"]),
            strings(&["launcher.exe", "quit-for-update"]),
            strings(&["launcher.exe", "--after-recovery"]),
        ] {
            assert_eq!(request(&args), Request::Show);
        }
    }

    #[test]
    fn the_quit_flag_is_the_one_setup_passes() {
        let setup = include_str!("../../../../installer/src/win.rs");
        assert!(setup.contains(&format!("const QUIT_FOR_UPDATE_FLAG: &str = \"{QUIT_FOR_UPDATE_FLAG}\";")));
        assert!(setup.contains("cmd.arg(QUIT_FOR_UPDATE_FLAG)"));
    }

    #[test]
    fn a_request_before_the_backend_exists_is_kept_without_waiting_and_served_once_it_does() {
        let dir = TempDir::new("instance-early");
        let app = App::new();
        let wanted = parking_lot::Mutex::new(None);
        let mut served = Vec::new();
        serve(&wanted, &app, request(&strings(&["launcher.exe"])), |_, request| served.push(request));
        assert!(served.is_empty());
        assert_eq!(*wanted.lock(), Some(Request::Show));
        serve_kept(&wanted, &app, |_, request| served.push(request));
        assert!(served.is_empty(), "still no backend, so the start stays kept");
        assert_eq!(*wanted.lock(), Some(Request::Show));
        let config = LauncherConfig::load(dir.path());
        app.set_backend(BackendState::assemble(&app, dir.path().to_path_buf(), config));
        serve_kept(&wanted, &app, |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show]);
        assert_eq!(*wanted.lock(), None);
        serve_kept(&wanted, &app, |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show]);
    }

    #[test]
    fn a_kept_quit_outranks_a_later_show() {
        let app = App::new();
        let wanted = parking_lot::Mutex::new(None);
        let quit = request(&strings(&["launcher.exe", QUIT_FOR_UPDATE_FLAG]));
        serve(&wanted, &app, request(&strings(&["launcher.exe"])), |_, _| {});
        serve(&wanted, &app, quit, |_, _| {});
        serve(&wanted, &app, request(&strings(&["launcher.exe"])), |_, _| {});
        assert_eq!(*wanted.lock(), Some(Request::Quit));
    }

    #[test]
    fn a_show_request_while_the_launcher_leaves_is_ignored_and_a_quit_request_is_not() {
        let dir = TempDir::new("instance-leaving");
        let app = with_a_backend(&dir);
        let wanted = parking_lot::Mutex::new(None);
        let show = request(&strings(&["launcher.exe"]));
        let quit = request(&strings(&["launcher.exe", QUIT_FOR_UPDATE_FLAG]));
        let mut served = Vec::new();
        serve(&wanted, &app, show, |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show]);
        app.backend().window.begin_exit();
        serve(&wanted, &app, show, |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show]);
        serve(&wanted, &app, quit, |_, request| served.push(request));
        assert_eq!(served, vec![Request::Show, Request::Quit]);
        assert_eq!(*wanted.lock(), None);
    }

    #[test]
    fn a_test_never_uses_the_launchers_own_instance_names() {
        let tests = include_str!("instance.rs").split_once("mod tests {").unwrap().1;
        for public in ["claim", "forward", "release"] {
            assert!(!tests.contains(&format!("{public}()")), "a test calls {public}");
        }
        let listens = ["listen", "("].concat();
        assert_eq!(tests.matches(&listens).count(), tests.matches(&format!("window::{listens}")).count());
        assert_eq!(tests.matches(&["names(IDENT", "IFIER)"].concat()).count(), 1);
        assert_eq!(tests.matches(&[IDENTIFIER, "-si"].concat()).count(), 3);
        assert!(test_names("any").mutex.starts_with("peebify-instance-test-"));
        assert!(!test_names("any").class.contains(IDENTIFIER));
    }

    #[test]
    fn a_second_claim_under_the_same_names_is_second() {
        let names = test_names("second");
        let first = claim_as(&names);
        assert!(first.as_ref().is_some_and(|held| held.0 != 0));
        assert!(claim_as(&names).is_none());
        assert!(claim_as(&names).is_none());
        assert!(claim_as(&test_names("second-other")).is_some());
        drop(first);
    }

    #[test]
    fn a_released_claim_lets_the_next_one_be_first() {
        let names = test_names("released");
        let first = claim_as(&names);
        assert!(first.is_some());
        assert!(claim_as(&names).is_none());
        std::thread::spawn(move || drop(first)).join().unwrap();
        let next = claim_as(&names);
        assert!(next.as_ref().is_some_and(|held| held.0 != 0));
        assert!(claim_as(&names).is_none());
    }
}
