// ------------ Shader Recorder ------------
// peebify_shader_recorder.dll: the helper hooks it into a game, or Vulkan loads it as a layer. It saves what the game
// gives Direct3D or Vulkan to the recording the helper named, and in a Direct3D 12 game can run the traversal fix.

#![cfg(windows)]

mod hooks;
mod hooks12;
mod layer;
mod reuse12;
mod traversal;
mod writer;

use core::ffi::c_void;
use core::sync::atomic::Ordering;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use peebify_helpers::shaders::helper_log::DLL_LOG_MARK;
use peebify_helpers::shaders::session::{
    lookup_game, open_game_session, Session, SessionView, API_ANY, API_D3D11, API_D3D12, SKIP_BEFORE_RECORDER,
    STAGE_HOOKED, STAGE_MATCHED, STAGE_WRITER, STATUS_ATTACHED, STATUS_RECORDING, STATUS_STOPPED,
};
use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{CloseHandle, HMODULE, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, FreeLibraryAndExitThread, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    GET_MODULE_HANDLE_EX_FLAG_PIN,
};
use windows_sys::Win32::System::Threading::{CreateThread, GetCurrentProcessId, Sleep};
use windows_sys::Win32::UI::WindowsAndMessaging::CallNextHookEx;

const DLL_PROCESS_ATTACH: u32 = 1;
const POLL_MS: u32 = 250;
const SLOW_POLL_MS: u32 = 2000;
const FAST_POLLING: Duration = Duration::from_secs(60);
const REMINDER: Duration = Duration::from_secs(30);

type ApiHook = (&'static str, u32, unsafe fn() -> hooks::Install);

static APIS: [ApiHook; 2] = [
    ("Direct3D 11", API_D3D11, hooks::install),
    ("Direct3D 12", API_D3D12, hooks12::install),
];

// Passes every window message on untouched, since the hook only exists to load the DLL.
#[no_mangle]
pub unsafe extern "system" fn RecorderProc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    CallNextHookEx(core::ptr::null_mut(), code, wparam, lparam)
}

// Starts the recorder thread on process attach, holding a reference to the DLL for it.
#[no_mangle]
pub unsafe extern "system" fn DllMain(instance: *mut c_void, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason != DLL_PROCESS_ATTACH {
        return 1;
    }
    DisableThreadLibraryCalls(instance);
    let Some(module) = held_self() else {
        return 1;
    };
    let thread = CreateThread(core::ptr::null(), 0, Some(worker), module, 0, core::ptr::null_mut());
    if !thread.is_null() {
        CloseHandle(thread);
    }
    1
}

// ------------ Getting In ------------
// A window-message hook loads the DLL. DllMain holds a reference so an unhook can't unload it under its thread.
// The thread hooks nothing unless it could pin the DLL, and after a stop the hooks keep calling through until exit.

// Takes a reference to this DLL, or nothing when Windows will not give one.
unsafe fn held_self() -> Option<HMODULE> {
    let mut module = core::ptr::null_mut();
    let address = worker as *const () as *const u16;
    let held = GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, address, &mut module);
    (held != 0 && !module.is_null()).then_some(module)
}

// Pins this DLL so it stays loaded until the game exits, and tells whether that worked.
pub(crate) unsafe fn pin_self() -> bool {
    let mut module = core::ptr::null_mut();
    let flags = GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS;
    GetModuleHandleExW(flags, worker as *const () as *const u16, &mut module) != 0
}

// Reports a failed pin to the session, or marks the stage as matched when the pin held.
fn keep_loaded(pinned: bool, session: &Session) -> bool {
    if !pinned {
        session.fail("The recorder could not keep itself loaded.");
        return false;
    }
    session.dll_stage.store(STAGE_MATCHED, Ordering::Release);
    true
}

// Opens the session the helper pointed this process at and pins the DLL, or nothing when it is not wanted.
unsafe fn pinned_session() -> Option<&'static Session> {
    let view = open_game_session(&lookup_game(GetCurrentProcessId())?)?;
    let session = view.shared();
    if !session.is_valid() || session.game_pid.load(Ordering::Acquire) != GetCurrentProcessId() {
        return None;
    }
    if !has_work(session) {
        session.status.store(STATUS_STOPPED, Ordering::Release);
        return None;
    }
    if !keep_loaded(pin_self(), session) {
        return None;
    }
    let view: &'static SessionView = Box::leak(Box::new(view));
    Some(view.shared())
}

// Tells whether a job the session carries is still wanted: recording, or the traversal fix.
fn has_work(session: &Session) -> bool {
    (session.records() && !session.stop_requested())
        || (session.traverses() && !session.traversal_stop_requested())
}

// Serves the session when one is meant for this game, else lets the DLL unload; the Vulkan layer arms itself.
unsafe extern "system" fn worker(module: *mut c_void) -> u32 {
    if layer::layer_mode() {
        FreeLibraryAndExitThread(module, 0);
    }
    match pinned_session() {
        Some(session) => serve(session),
        None => FreeLibraryAndExitThread(module, 0),
    }
}

// Opens the log, starts the traversal fix when it is wanted and records when recording still is.
unsafe fn serve(session: &'static Session) -> u32 {
    let Some(path) = session.path() else {
        session.fail("The recorder was not told where to save.");
        return 0;
    };
    let path = PathBuf::from(path);
    if let Some(dir) = path.parent() {
        writer::open_log(dir);
    }
    writer::log(&format!("{DLL_LOG_MARK} in pid {}", GetCurrentProcessId()));
    if session.traverses() && !session.traversal_stop_requested() {
        traversal::start(session);
    }
    let status = match (session.records(), session.stop_requested()) {
        (true, false) => return record(session, &path),
        (true, true) => STATUS_STOPPED,
        (false, _) => STATUS_ATTACHED,
    };
    session.status.store(status, Ordering::Release);
    0
}

// Starts the writer and keeps trying to hook each wanted Direct3D version until all are in or refused.
unsafe fn record(session: &'static Session, path: &Path) -> u32 {
    session.status.store(STATUS_ATTACHED, Ordering::Release);
    let saved = |saved| session.recorded.store(saved, Ordering::Relaxed);
    let failed = |message: &str| {
        reuse12::stop();
        session.fail(message)
    };
    let stopped = || {
        reuse12::stop();
        session.status.store(STATUS_STOPPED, Ordering::Release)
    };
    let limit = u64::from(session.limit_mb.load(Ordering::Relaxed)) << 20;
    let early = &session.skipped[SKIP_BEFORE_RECORDER];
    if let Err(error) = writer::start(path, limit, &session.command, early, saved, failed, stopped) {
        session.fail(&format!("The recording could not be opened ({error})."));
        return 0;
    }
    session.dll_stage.store(STAGE_WRITER, Ordering::Release);
    hooks12::count_skips(&session.skipped);
    if session.reuses_pipelines() {
        reuse12::ask();
    }
    if session.saves_layouts() {
        hooks::record_layouts();
    }

    let wanted = session.api.load(Ordering::Acquire);
    let mut pending: Vec<&ApiHook> = APIS.iter().filter(|(_, api, _)| wanted == API_ANY || wanted == *api).collect();
    let started = Instant::now();
    let mut reminded = Duration::ZERO;
    let mut hooked = false;
    let mut refused: Option<String> = None;
    while !pending.is_empty() {
        if writer::halted() {
            writer::log("Peebify stopped the recording before every Direct3D version was hooked, so nothing more is hooked");
            return 0;
        }
        if writer::failed() {
            writer::log("the recording stopped before every Direct3D version was hooked, so nothing more is hooked");
            return 0;
        }
        pending.retain(|&&(name, _, attempt)| match attempt() {
            hooks::Install::Done => {
                hooked = true;
                writer::log(&format!("hooked {name}"));
                session.dll_stage.store(STAGE_HOOKED, Ordering::Release);
                let _ = session
                    .status
                    .compare_exchange(STATUS_ATTACHED, STATUS_RECORDING, Ordering::AcqRel, Ordering::Acquire);
                false
            }
            hooks::Install::NotYet => true,
            hooks::Install::Failed(message) => {
                writer::log(&format!("{name}: {message}"));
                refused.get_or_insert_with(|| format!("{name}: {message}"));
                false
            }
        });
        if !pending.is_empty() {
            if started.elapsed() >= reminded + REMINDER {
                reminded += REMINDER;
                let names: Vec<&str> = pending.iter().map(|(name, _, _)| *name).collect();
                writer::log(&format!(
                    "still waiting for {} ({} s)",
                    names.join(" and "),
                    started.elapsed().as_secs()
                ));
            }
            Sleep(if started.elapsed() < FAST_POLLING { POLL_MS } else { SLOW_POLL_MS });
        }
    }
    if !hooked {
        match &refused {
            Some(reason) => session.fail(&format!("The recorder could not hook the game ({reason}).")),
            None => session.fail("The game never used a Direct3D version the recorder can watch."),
        }
        writer::log("nothing was hooked");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use peebify_helpers::shaders::session::{MODE_TRAVERSAL, STAGE_NONE, STATUS_FAILED};

    fn blank() -> Box<Session> {
        let session: Box<Session> = Box::new(unsafe { core::mem::zeroed() });
        session.initialize();
        session
    }

    #[test]
    fn a_recorder_that_could_not_pin_itself_reports_it_and_goes_no_further() {
        let session = blank();
        assert!(!keep_loaded(false, &session));
        assert_eq!(session.status.load(Ordering::Acquire), STATUS_FAILED);
        assert_eq!(session.dll_stage.load(Ordering::Acquire), STAGE_NONE, "no stage past the pin");
        assert!(session.error_message().contains("keep itself loaded"));
        let session = blank();
        assert!(keep_loaded(true, &session));
        assert_eq!(session.dll_stage.load(Ordering::Acquire), STAGE_MATCHED);
        assert!(unsafe { pin_self() }, "pinning the module this code lives in works");
    }

    #[test]
    fn the_dll_stays_for_the_traversal_fix_after_a_recording_stop_and_leaves_when_both_are_off() {
        let session = blank();
        assert!(has_work(&session));
        session.request_stop();
        assert!(!has_work(&session), "a recording alone, stopped");
        session.set_mode(MODE_TRAVERSAL);
        assert!(has_work(&session), "the traversal fix is still wanted");
        session.request_traversal_stop();
        assert!(!has_work(&session));
    }
}
