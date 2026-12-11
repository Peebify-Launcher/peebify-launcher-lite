// ------------ Overlay Module ------------
// Wires the overlay helper together and exposes its shared section, plus the watchdog the helper uses to notice
// that the launcher has exited.

// ------------ Overlay Shared Layout ------------
// The overlay shared memory: hotkey bindings and press counters, helper status and errors, and whether the game is
// in front. The launcher and helper must agree on this layout exactly, so it is checked at compile time.
pub mod shared {
    use core::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};

    use crate::common::errbuf;

    pub const SECTION_NAME: &str = "Local\\Peebify.Overlay.v1";
    pub const SIGNAL_TO_LAUNCHER: &str = "Local\\Peebify.Overlay.v1.Up";
    pub const SIGNAL_TO_HELPER: &str = "Local\\Peebify.Overlay.v1.Down";
    pub const DRAWER_TITLE: &str = "Peebify Overlay";

    pub const SECTION_SIZE: usize = 16384;
    pub const MAGIC: u32 = u32::from_le_bytes(*b"POVL");
    pub const LAYOUT_VERSION: u32 = 4;
    pub const ERROR_CAPACITY: usize = 256;

    pub const STATUS_IDLE: u32 = 0;
    pub const STATUS_STARTING: u32 = 1;
    pub const STATUS_RUNNING: u32 = 2;
    pub const STATUS_FAILED: u32 = 3;

    #[repr(C, align(8))]
    pub struct OverlayShared {
        pub magic: AtomicU32,
        pub layout_version: AtomicU32,
        pub status: AtomicU32,
        pub sample_seq: AtomicU32,

        pub game_pid: AtomicU32,
        pub helper_protocol: AtomicU32,
        pub _reserved_game_hwnd: AtomicU64,
        pub stop: AtomicU32,
        pub hotkey_vk: [AtomicU32; HOTKEY_COUNT],
        pub hotkey_mods: [AtomicU32; HOTKEY_COUNT],
        pub hotkey_generation: AtomicU32,
        pub _reserved_reload_epoch: AtomicU32,

        pub hotkey_epoch: [AtomicU32; HOTKEY_COUNT],

        pub error: [AtomicU8; ERROR_CAPACITY],

        pub hotkey_registered: AtomicU32,

        pub hotkey_suspend: AtomicU32,

        pub game_in_front: AtomicU32,
    }

    pub const HOTKEY_TOGGLE: usize = 0;
    pub const HOTKEY_SHOT: usize = 1;
    pub const HOTKEY_RECORD: usize = 2;
    pub const HOTKEY_REPLAY: usize = 3;
    pub const HOTKEY_COUNT: usize = 4;

    const _: () = assert!(core::mem::size_of::<OverlayShared>() <= SECTION_SIZE);

    pub const HELPER_PROTOCOL: u32 = MAGIC
        ^ (core::mem::size_of::<OverlayShared>() as u32)
        ^ ((core::mem::offset_of!(OverlayShared, hotkey_epoch) as u32) << 16)
        ^ ((core::mem::offset_of!(OverlayShared, game_in_front) as u32) << 4);

    const _: () = {
        assert!(core::mem::offset_of!(OverlayShared, magic) == 0);
        assert!(core::mem::offset_of!(OverlayShared, layout_version) == 4);
        assert!(core::mem::offset_of!(OverlayShared, status) == 8);
        assert!(core::mem::offset_of!(OverlayShared, sample_seq) == 12);
        assert!(core::mem::offset_of!(OverlayShared, game_pid) == 16);
        assert!(core::mem::offset_of!(OverlayShared, helper_protocol) == 20);
        assert!(core::mem::offset_of!(OverlayShared, _reserved_game_hwnd) == 24);
        assert!(core::mem::offset_of!(OverlayShared, stop) == 32);
        assert!(core::mem::offset_of!(OverlayShared, _reserved_reload_epoch) == 72);
        assert!(core::mem::offset_of!(OverlayShared, hotkey_epoch) == 76);
    };

    impl OverlayShared {
        // Clears bindings, counters and status, then stamps the magic last so readers see a whole section.
        pub fn initialize(&self) {
            self.status.store(STATUS_IDLE, Ordering::Relaxed);
            self.sample_seq.store(0, Ordering::Relaxed);
            self.game_pid.store(0, Ordering::Relaxed);
            self.stop.store(0, Ordering::Relaxed);
            self.hotkey_generation.store(0, Ordering::Relaxed);
            self.hotkey_registered.store(0, Ordering::Relaxed);
            self.helper_protocol.store(0, Ordering::Relaxed);
            self.game_in_front.store(0, Ordering::Relaxed);
            for i in 0..HOTKEY_COUNT {
                self.hotkey_vk[i].store(0, Ordering::Relaxed);
                self.hotkey_mods[i].store(0, Ordering::Relaxed);
                self.hotkey_epoch[i].store(0, Ordering::Relaxed);
            }
            self.clear_error();
            self.layout_version.store(LAYOUT_VERSION, Ordering::Relaxed);
            self.magic.store(MAGIC, Ordering::Release);
        }

        // Clears what the last helper left for a new session, keeping bindings and press counters.
        pub fn reset_session(&self) {
            self.stop.store(0, Ordering::Relaxed);
            self.status.store(STATUS_IDLE, Ordering::Relaxed);
            self.helper_protocol.store(0, Ordering::Relaxed);
            self.hotkey_registered.store(0, Ordering::Relaxed);
            self.hotkey_suspend.store(0, Ordering::Relaxed);
            self.clear_error();
            self.layout_version.store(LAYOUT_VERSION, Ordering::Relaxed);
            self.magic.store(MAGIC, Ordering::Release);
        }

        // Tells whether the section was set up by a helper of this same layout version.
        pub fn is_valid(&self) -> bool {
            self.magic.load(Ordering::Acquire) == MAGIC
                && self.layout_version.load(Ordering::Relaxed) == LAYOUT_VERSION
        }

        // Empties the error message.
        pub fn clear_error(&self) {
            errbuf::clear(&self.error);
        }

        // Records the error message and marks the helper as failed.
        pub fn fail(&self, message: &str) {
            self.set_error(message);
            self.status.store(STATUS_FAILED, Ordering::Release);
        }

        // Records an error message without changing the helper status.
        pub fn set_error(&self, message: &str) {
            errbuf::write(&self.error, message);
        }

        // Reads the error message the other side wrote.
        pub fn error_message(&self) -> String {
            errbuf::read(&self.error)
        }
    }

    #[cfg(windows)]
    impl crate::common::section::Layout for OverlayShared {
        const NAME: &'static str = SECTION_NAME;
        const SIZE: usize = SECTION_SIZE;
        // Prepares a freshly mapped section the same way as OverlayShared's own initialize.
        fn initialize(&self) {
            OverlayShared::initialize(self);
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_new_session_clears_what_the_last_helper_left_but_keeps_hotkey_epochs() {
            let shared: Box<OverlayShared> = Box::new(unsafe { core::mem::zeroed() });
            shared.initialize();
            shared.stop.store(1, Ordering::Relaxed);
            shared.status.store(STATUS_RUNNING, Ordering::Relaxed);
            shared.helper_protocol.store(HELPER_PROTOCOL, Ordering::Relaxed);
            shared.hotkey_registered.store(0b101, Ordering::Relaxed);
            shared.hotkey_suspend.store(1, Ordering::Relaxed);
            shared.game_in_front.store(0, Ordering::Relaxed);
            shared.hotkey_epoch[2].store(7, Ordering::Relaxed);
            shared.hotkey_vk[0].store(0x50, Ordering::Relaxed);
            shared.fail("old helper");

            shared.reset_session();

            assert_eq!(shared.stop.load(Ordering::Relaxed), 0);
            assert_eq!(shared.status.load(Ordering::Relaxed), STATUS_IDLE);
            assert_eq!(shared.helper_protocol.load(Ordering::Relaxed), 0);
            assert_eq!(shared.hotkey_registered.load(Ordering::Relaxed), 0);
            assert_eq!(shared.hotkey_suspend.load(Ordering::Relaxed), 0);
            assert_eq!(shared.game_in_front.load(Ordering::Relaxed), 0);
            assert_eq!(shared.error_message(), "");
            assert_eq!(shared.hotkey_epoch[2].load(Ordering::Relaxed), 7);
            assert_eq!(shared.hotkey_vk[0].load(Ordering::Relaxed), 0x50);
            assert!(shared.is_valid());
        }

        #[test]
        fn a_fresh_section_holds_no_shortcuts_until_the_game_is_in_front() {
            let shared: Box<OverlayShared> = Box::new(unsafe { core::mem::zeroed() });
            shared.game_in_front.store(1, Ordering::Relaxed);
            shared.initialize();
            assert_eq!(shared.game_in_front.load(Ordering::Relaxed), 0);
        }
    }
}

// ------------ Overlay Hotkeys ------------
// Registers the overlay global hotkeys with Windows and handles their messages. Keys are let go while the game is not
// in front or while a binding is being captured, and each press bumps a counter the launcher watches.
#[cfg(all(windows, feature = "overlay-runtime"))]
pub mod hotkeys {
    use core::sync::atomic::Ordering;

    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE, WM_HOTKEY,
    };

    use crate::overlay::shared::{OverlayShared, HOTKEY_COUNT};
    use crate::overlay::telemetry::log_line;

    pub struct Registrations {
        registered: [bool; HOTKEY_COUNT],
        generation: u32,
        suspended: bool,
    }

    impl Default for Registrations {
        // Starts with nothing registered and a generation that forces the first sync to register.
        fn default() -> Self {
            Self {
                registered: [false; HOTKEY_COUNT],
                generation: u32::MAX,
                suspended: false,
            }
        }
    }

    impl Registrations {
        // Registers or releases the hotkeys to match the bindings and whether they should be held.
        pub fn sync(&mut self, shared: &OverlayShared) {
            let reason = release_reason(
                shared.hotkey_suspend.load(Ordering::Acquire) != 0,
                shared.game_in_front.load(Ordering::Acquire) != 0,
            );
            let suspend = reason.is_some();
            if suspend != self.suspended {
                self.suspended = suspend;
                if let Some(reason) = reason {
                    log_line(reason);
                    self.unregister_all();
                    return;
                }
                log_line("hotkeys resumed");
                self.generation = u32::MAX;
            }
            if self.suspended {
                return;
            }

            let generation = shared.hotkey_generation.load(Ordering::Acquire);
            if generation == self.generation {
                return;
            }
            self.generation = generation;
            self.unregister_all();

            let mut bits = 0u32;
            let mut bound = Vec::new();
            for index in 0..HOTKEY_COUNT {
                let vk = shared.hotkey_vk[index].load(Ordering::Relaxed);
                if vk == 0 {
                    continue;
                }
                let mods = shared.hotkey_mods[index].load(Ordering::Relaxed);
                let modifiers = (mods | MOD_NOREPEAT) as HOT_KEY_MODIFIERS;
                let ok = unsafe { RegisterHotKey(core::ptr::null_mut(), index as i32, modifiers, vk) };
                self.registered[index] = ok != 0;
                if ok != 0 {
                    bits |= 1 << index;
                    bound.push(format!("{index} {}", accelerator_label(vk, mods)));
                } else {
                    let code = unsafe { GetLastError() };
                    log_line(&format!(
                        "could not register hotkey {index} {} (vk {vk}, mods {mods}, error {code}). Another app may already own it",
                        accelerator_label(vk, mods)
                    ));
                }
            }
            if !bound.is_empty() {
                log_line(&format!("hotkeys registered: {}", bound.join(", ")));
            }
            shared.hotkey_registered.store(bits, Ordering::Release);
        }

        // Releases every hotkey this helper currently holds with Windows.
        pub fn unregister_all(&mut self) {
            for index in 0..HOTKEY_COUNT {
                if self.registered[index] {
                    unsafe { UnregisterHotKey(core::ptr::null_mut(), index as i32) };
                    self.registered[index] = false;
                }
            }
        }

        // Tells whether any hotkey is currently registered.
        pub fn any_registered(&self) -> bool {
            self.registered.iter().any(|r| *r)
        }
    }

    // Returns why the hotkeys should be let go right now, or none when they should be held.
    fn release_reason(capturing: bool, game_in_front: bool) -> Option<&'static str> {
        if capturing {
            Some("hotkeys suspended while the overlay captures a binding")
        } else if !game_in_front {
            Some("hotkeys released while another app is in front")
        } else {
            None
        }
    }

    // Formats a binding like the settings show it, such as Ctrl+Alt+P.
    fn accelerator_label(vk: u32, mods: u32) -> String {
        const NAMES: [(u32, &str); 4] = [
            (0x0002, "Ctrl"),
            (0x0001, "Alt"),
            (0x0004, "Shift"),
            (0x0008, "Win"),
        ];
        let mut parts: Vec<String> = NAMES
            .iter()
            .filter(|(bit, _)| mods & bit != 0)
            .map(|(_, name)| (*name).to_string())
            .collect();
        parts.push(key_name(vk));
        parts.join("+")
    }

    // Returns the readable name of a virtual key, or its number for keys without one.
    fn key_name(vk: u32) -> String {
        match vk {
            0x70..=0x87 => format!("F{}", vk - 0x6F),
            0x41..=0x5A | 0x30..=0x39 => char::from_u32(vk).map(String::from).unwrap_or_default(),
            0x20 => "Space".to_string(),
            0x09 => "Tab".to_string(),
            0x2D => "Insert".to_string(),
            0x2E => "Delete".to_string(),
            0x24 => "Home".to_string(),
            0x23 => "End".to_string(),
            0x21 => "PageUp".to_string(),
            0x22 => "PageDown".to_string(),
            0x25 => "ArrowLeft".to_string(),
            0x26 => "ArrowUp".to_string(),
            0x27 => "ArrowRight".to_string(),
            0x28 => "ArrowDown".to_string(),
            0x0D => "Enter".to_string(),
            0x08 => "Backspace".to_string(),
            _ => format!("vk {vk}"),
        }
    }

    // Handles waiting messages, bumping the press counter per hotkey and telling if any fired.
    pub fn pump(shared: &OverlayShared) -> bool {
        let mut fired = false;
        let mut message: MSG = unsafe { core::mem::zeroed() };

        while unsafe { PeekMessageW(&mut message, core::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            if message.message == WM_HOTKEY {
                let index = message.wParam as usize;
                if index < HOTKEY_COUNT {
                    shared.hotkey_epoch[index].fetch_add(1, Ordering::Release);
                    log_line(&format!("hotkey {index} pressed"));
                    fired = true;
                }
            }
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        fired
    }

    // Lets the launcher bring its own window to the front, when its pid is known.
    pub fn allow_foreground(launcher_pid: u32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
        if launcher_pid != 0 {
            unsafe { AllowSetForegroundWindow(launcher_pid) };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn labels_read_like_the_settings_accelerators() {
            assert_eq!(accelerator_label(0x50, 0x0001), "Alt+P");
            assert_eq!(accelerator_label(0x50, 0x0005), "Alt+Shift+P");
            assert_eq!(accelerator_label(0x53, 0x000F), "Ctrl+Alt+Shift+Win+S");
            assert_eq!(accelerator_label(0x79, 0), "F10");
            assert_eq!(accelerator_label(0x31, 0x0002), "Ctrl+1");
            assert_eq!(accelerator_label(0x22, 0x0001), "Alt+PageDown");
            assert_eq!(accelerator_label(0x26, 0x0001), "Alt+ArrowUp");
            assert_eq!(accelerator_label(0x0D, 0x0002), "Ctrl+Enter");
            assert_eq!(accelerator_label(0xBA, 0x0001), "Alt+vk 186");
        }

        #[test]
        fn keys_stay_registered_only_while_the_game_is_in_front_and_no_binding_is_captured() {
            assert_eq!(release_reason(false, true), None);
            assert!(release_reason(false, false).is_some_and(|r| r.contains("another app")));
            assert!(release_reason(true, true).is_some_and(|r| r.contains("captures")));
            assert!(release_reason(true, false).is_some_and(|r| r.contains("captures")));
        }
    }
}

// ------------ Overlay Helper Log ------------
// Writes overlay-helper.log in the launcher's logs folder and rolls it over past 1 MB.
#[cfg(all(windows, feature = "overlay-runtime"))]
pub mod telemetry {
    const MAX_LOG_BYTES: u64 = 1024 * 1024;

    // Moves the helper log aside once it has grown past 1 MB.
    pub fn rotate_log() {
        if let Some(path) = log_path() {
            rotate_if_larger(&path, MAX_LOG_BYTES);
        }
    }

    // Renames the log to its old copy when larger than the limit and tells whether it did.
    fn rotate_if_larger(path: &std::path::Path, limit: u64) -> bool {
        let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if size <= limit {
            return false;
        }
        let rotated = path.with_extension("old.log");
        let _ = std::fs::remove_file(&rotated);
        std::fs::rename(path, rotated).is_ok()
    }

    // Writes a time-stamped line to the helper log and stderr, silently skipping on failure.
    pub fn log_line(message: &str) {
        eprintln!("[overlay-helper] {message}");
        let Some(path) = log_path() else { return };
        let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        else {
            return;
        };
        use std::io::Write;
        let _ = writeln!(file, "[{}] {message}", stamp());
    }

    // Returns the helper log path in the launcher's logs folder, creating the folder.
    fn log_path() -> Option<std::path::PathBuf> {
        let roaming = std::env::var_os("APPDATA")?;
        let dir = std::path::PathBuf::from(roaming)
            .join("Peebify Launcher")
            .join("logs");
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir.join("overlay-helper.log"))
    }

    // Returns the current UTC time in the stamp format the logs use.
    fn stamp() -> String {
        use windows_sys::Win32::Foundation::SYSTEMTIME;
        use windows_sys::Win32::System::SystemInformation::GetSystemTime;
        let mut now: SYSTEMTIME = unsafe { core::mem::zeroed() };
        unsafe { GetSystemTime(&mut now) };
        format_stamp(&now)
    }

    // Formats a system time as an ISO UTC stamp with milliseconds.
    fn format_stamp(now: &windows_sys::Win32::Foundation::SYSTEMTIME) -> String {
        format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            now.wYear,
            now.wMonth,
            now.wDay,
            now.wHour,
            now.wMinute,
            now.wSecond,
            now.wMilliseconds
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn stamp_matches_the_launch_log_format() {
            let now = windows_sys::Win32::Foundation::SYSTEMTIME {
                wYear: 2026,
                wMonth: 9,
                wDayOfWeek: 2,
                wDay: 22,
                wHour: 20,
                wMinute: 58,
                wSecond: 49,
                wMilliseconds: 925,
            };
            assert_eq!(format_stamp(&now), "2026-09-22T20:58:49.925Z");
        }

        #[test]
        fn rotation_moves_only_an_oversized_log_aside() {
            let dir = std::env::temp_dir().join(format!("peebify-helper-log-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("overlay-helper.log");
            let rotated = dir.join("overlay-helper.old.log");
            std::fs::write(&rotated, b"stale").unwrap();

            std::fs::write(&path, [b'x'; 8]).unwrap();
            assert!(!rotate_if_larger(&path, 8));
            assert!(path.exists());

            std::fs::write(&path, [b'x'; 9]).unwrap();
            assert!(rotate_if_larger(&path, 8));
            assert!(!path.exists());
            assert_eq!(std::fs::read(&rotated).unwrap().len(), 9);

            assert!(!rotate_if_larger(&path, 8));
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}

#[cfg(windows)]
pub mod section {
    pub use crate::common::section::Signal;

    use super::shared::OverlayShared;

    pub type SectionView = crate::common::section::SectionView<OverlayShared>;

    pub mod watchdog {
        use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        };

        pub struct Launcher(HANDLE);

        unsafe impl Send for Launcher {}

        impl Drop for Launcher {
            // Closes the wake event.
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { CloseHandle(self.0) };
                }
            }
        }

        // Opens the launcher process for waiting, or none when the pid is zero or cannot be opened.
        pub fn open(pid: u32) -> Option<Launcher> {
            if pid == 0 {
                return None;
            }
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            (!handle.is_null()).then_some(Launcher(handle))
        }

        // Tells whether the watched launcher has exited, and false when none is watched.
        pub fn gone(launcher: &Option<Launcher>) -> bool {
            let Some(launcher) = launcher else {
                return false;
            };
            unsafe { WaitForSingleObject(launcher.0, 0) == WAIT_OBJECT_0 }
        }
    }
}
