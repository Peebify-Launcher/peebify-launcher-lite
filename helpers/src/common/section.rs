// ------------ Shared Section ------------
// Named shared memory and events that link the launcher and its helpers, each helper with its own layout.
// A section an elevated process makes is writable only by elevated processes, so the user opens it read-only.

use core::ffi::c_void;
use core::marker::PhantomData;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenUser, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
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

struct Access {
    descriptor: *mut c_void,
    attributes: SECURITY_ATTRIBUTES,
}

impl Access {
    // Builds the access rules for a section open to the current user, or nothing if that fails.
    fn for_current_user() -> Option<Self> {
        Self::from_sddl(&user_sddl(&current_user_sid()?, is_elevated()))
    }

    // Turns descriptor text into security attributes for creating a section, or nothing if it is invalid.
    fn from_sddl(sddl: &str) -> Option<Self> {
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
        Self::create_with(core::ptr::null())
    }

    // Opens the section if it exists, else creates it open to the current user, or with default security.
    pub fn create_for_user() -> Result<Self, u32> {
        if let Ok(existing) = Self::open() {
            return Ok(existing);
        }
        match Access::for_current_user() {
            Some(access) => Self::create_with(&access.attributes)
                .or_else(|_| Self::create_with(core::ptr::null())),
            None => Self::create_with(core::ptr::null()),
        }
    }

    // Creates the named section with the given security and maps it, noting whether it was new.
    fn create_with(attributes: *const SECURITY_ATTRIBUTES) -> Result<Self, u32> {
        let name = wide(T::NAME);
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
        Self::open_with(false)
    }

    // Opens an existing section for reading only.
    pub fn open_read() -> Result<Self, u32> {
        Self::open_with(true)
    }

    // Opens an existing named section with read or read-write access and maps it.
    fn open_with(read_only: bool) -> Result<Self, u32> {
        let name = wide(T::NAME);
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
        let made = SectionView::<ReadProbe>::create_with(&access.attributes).unwrap();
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
