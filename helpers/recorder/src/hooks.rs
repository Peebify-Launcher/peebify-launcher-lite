// ------------ Direct3D 11 Hooks ------------
// Watches the shaders a game gives Windows' own d3d11.dll, and its input layouts when the session asks: each method,
// found through a throwaway device, calls the original and hands the writer a copy. Nothing the game sees changes.

use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

use peebify_helpers::common::wide;
use peebify_helpers::shaders::d3d12::raw::InputElementDesc;
use peebify_helpers::shaders::d3d12::InputElement;
use peebify_helpers::shaders::pack::{semantic_ok, Layout11, Record, MAX_LAYOUT_ELEMENTS, MAX_SEMANTIC};
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Memory::{VirtualProtect, PAGE_READWRITE};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

use crate::writer;

const SLOT_COUNT: usize = 19;
const SLOT_RELEASE: usize = 2;
const SLOTS: [usize; 6] = [12, 13, 15, 16, 17, 18];
const SLOT_INPUT_LAYOUT: usize = 11;
const D3D_DRIVER_TYPE_HARDWARE: i32 = 1;
const D3D11_SDK_VERSION: u32 = 7;
const DEVICE_TRIES: u32 = 5;
const E_FAIL: i32 = 0x8000_4005_u32 as i32;

static PATCHING: Mutex<()> = Mutex::new(());

type CreateDevice = unsafe extern "system" fn(
    adapter: *mut c_void,
    driver_type: i32,
    software: *mut c_void,
    flags: u32,
    levels: *const i32,
    level_count: u32,
    sdk: u32,
    device: *mut *mut c_void,
    level: *mut i32,
    context: *mut *mut c_void,
) -> i32;

type CreateInputLayout = unsafe extern "system" fn(
    this: *mut c_void,
    elements: *const InputElementDesc,
    count: u32,
    bytecode: *const c_void,
    length: usize,
    out: *mut *mut c_void,
) -> i32;

type CreateShader = unsafe extern "system" fn(
    this: *mut c_void,
    bytecode: *const c_void,
    length: usize,
    linkage: *mut c_void,
    out: *mut *mut c_void,
) -> i32;

static ORIGINALS: [AtomicUsize; SLOT_COUNT] = [const { AtomicUsize::new(0) }; SLOT_COUNT];
static INSTALLED: AtomicBool = AtomicBool::new(false);
static LAYOUTS: AtomicBool = AtomicBool::new(false);
static DEVICE_FAILURES: AtomicU32 = AtomicU32::new(0);

// Creates the shader through the original method, then hands its bytecode to the writer when it worked.
unsafe extern "system" fn detour<const SLOT: usize>(
    this: *mut c_void,
    bytecode: *const c_void,
    length: usize,
    linkage: *mut c_void,
    out: *mut *mut c_void,
) -> i32 {
    let original = ORIGINALS[SLOT].load(Ordering::Acquire);
    if original == 0 {
        return E_FAIL;
    }
    let original: CreateShader = core::mem::transmute(original);
    let result = original(this, bytecode, length, linkage, out);
    if result >= 0 && !bytecode.is_null() && length > 0 && !writer::stopped() {
        let _ = writer::submit(core::slice::from_raw_parts(bytecode as *const u8, length));
    }
    result
}

// ------------ Input Layouts ------------
// Read only after the original made the layout, and only what fits a layout record: a whole DXBC container to key the
// vertex shader by, and every element's semantic name within its length. Anything else is left unsaved.

// Asks for input layouts to be saved as well when the hooks go in.
pub fn record_layouts() {
    LAYOUTS.store(true, Ordering::Release);
}

// Reads a semantic name within the record's length limit, or nothing when it is too long or invalid.
unsafe fn semantic_at(name: *const c_char) -> Option<String> {
    if name.is_null() {
        return None;
    }
    let length = (0..=MAX_SEMANTIC).find(|&at| *name.add(at) == 0)?;
    let bytes = core::slice::from_raw_parts(name as *const u8, length);
    semantic_ok(bytes).then(|| String::from_utf8_lossy(bytes).into_owned())
}

// Reads an input layout keyed by its vertex shader, or nothing when any part does not fit a record.
unsafe fn layout_of(
    elements: *const InputElementDesc,
    count: u32,
    bytecode: *const c_void,
    length: usize,
) -> Option<Layout11> {
    if elements.is_null() || bytecode.is_null() || !(1..=MAX_LAYOUT_ELEMENTS).contains(&(count as usize)) {
        return None;
    }
    let vs = writer::shader_key(core::slice::from_raw_parts(bytecode as *const u8, length))?;
    let descs = core::slice::from_raw_parts(elements, count as usize);
    let input = descs.iter().map(|e| {
        Some(InputElement {
            name: semantic_at(e.name)?,
            semantic_index: e.semantic_index,
            format: e.format,
            slot: e.slot,
            offset: e.offset,
            class: e.class,
            step: e.step,
        })
    });
    Some(Layout11 { vs, input: input.collect::<Option<Vec<_>>>()? })
}

// Creates the input layout through the original method, then saves its layout record when it worked.
unsafe extern "system" fn input_layout(
    this: *mut c_void,
    elements: *const InputElementDesc,
    count: u32,
    bytecode: *const c_void,
    length: usize,
    out: *mut *mut c_void,
) -> i32 {
    let original = ORIGINALS[SLOT_INPUT_LAYOUT].load(Ordering::Acquire);
    if original == 0 {
        return E_FAIL;
    }
    let original: CreateInputLayout = core::mem::transmute(original);
    let result = original(this, elements, count, bytecode, length, out);
    let made = result >= 0 && !out.is_null() && !(*out).is_null();
    if made && !writer::stopped() {
        if let Some(layout) = layout_of(elements, count, bytecode, length) {
            let _ = writer::submit_item(&Record::Layout11(Box::new(layout)), None);
        }
    }
    result
}

// Swaps one method in an object's table for a detour and keeps the original, or false when not writable.
pub unsafe fn patch_slot(table: *mut usize, slot: usize, detour: usize, original: &AtomicUsize) -> bool {
    // The recorder and the traversal fix patch from their own threads, and two tables can share a page.
    let _patching = PATCHING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = table.add(slot);
    let mut previous = 0u32;
    if VirtualProtect(entry as *const c_void, core::mem::size_of::<usize>(), PAGE_READWRITE, &mut previous) == 0 {
        return false;
    }
    original.store(*entry, Ordering::Release);
    *entry = detour;
    let mut ignored = 0u32;
    VirtualProtect(entry as *const c_void, core::mem::size_of::<usize>(), previous, &mut ignored);
    true
}

// Releases a COM object through its own table, ignoring a null pointer.
pub unsafe fn release(object: *mut c_void) {
    if object.is_null() {
        return;
    }
    let table = *(object as *const *const usize);
    let release: unsafe extern "system" fn(*mut c_void) -> u32 = core::mem::transmute(*table.add(SLOT_RELEASE));
    release(object);
}

pub enum Install {
    Done,
    NotYet,
    Failed(&'static str),
}

// Counts a refused device, giving up with the message only after several tries.
pub fn device_refused(failures: &AtomicU32, message: &'static str) -> Install {
    if failures.fetch_add(1, Ordering::AcqRel) + 1 >= DEVICE_TRIES {
        Install::Failed(message)
    } else {
        Install::NotYet
    }
}

// Returns the full path of a file in Windows' system folder, or nothing when it cannot be read.
fn system_path(name: &str) -> Option<Vec<u16>> {
    let mut path = vec![0u16; 1024];
    let length = unsafe { GetSystemDirectoryW(path.as_mut_ptr(), path.len() as u32) } as usize;
    if length == 0 || length >= path.len() {
        return None;
    }
    path.truncate(length);
    path.push(u16::from(b'\\'));
    path.extend(wide(name));
    Some(path)
}

// Returns the module loaded from Windows' system folder by that name, ignoring same-named game copies.
pub fn system_module(name: &str) -> HMODULE {
    system_path(name).map_or(core::ptr::null_mut(), |path| unsafe { GetModuleHandleW(path.as_ptr()) })
}

// Hooks the Direct3D 11 shader methods once d3d11.dll is loaded, waiting while it is not yet there.
pub unsafe fn install() -> Install {
    if INSTALLED.load(Ordering::Acquire) {
        return Install::Done;
    }
    let module = system_module("d3d11.dll");
    if module.is_null() {
        return Install::NotYet;
    }
    let Some(create) = GetProcAddress(module, c"D3D11CreateDevice".as_ptr() as *const u8) else {
        return Install::Failed("d3d11.dll has no D3D11CreateDevice");
    };
    let create: CreateDevice = core::mem::transmute(create);
    let mut device = core::ptr::null_mut();
    let mut context = core::ptr::null_mut();
    let made = create(
        core::ptr::null_mut(),
        D3D_DRIVER_TYPE_HARDWARE,
        core::ptr::null_mut(),
        0,
        core::ptr::null(),
        0,
        D3D11_SDK_VERSION,
        &mut device,
        core::ptr::null_mut(),
        &mut context,
    );
    if made < 0 || device.is_null() {
        return device_refused(&DEVICE_FAILURES, "the small device the recorder makes to find the shader methods kept failing");
    }
    let table = *(device as *const *mut usize);
    let mut hooked = 0;
    if !INSTALLED.swap(true, Ordering::AcqRel) {
        let detours: [usize; 6] = [
            detour::<12> as *const () as usize,
            detour::<13> as *const () as usize,
            detour::<15> as *const () as usize,
            detour::<16> as *const () as usize,
            detour::<17> as *const () as usize,
            detour::<18> as *const () as usize,
        ];
        for (slot, detour) in SLOTS.iter().zip(detours) {
            if patch_slot(table, *slot, detour, &ORIGINALS[*slot]) {
                hooked += 1;
            }
        }
        if LAYOUTS.load(Ordering::Acquire) {
            let layout_detour = input_layout as *const () as usize;
            let laid = patch_slot(table, SLOT_INPUT_LAYOUT, layout_detour, &ORIGINALS[SLOT_INPUT_LAYOUT]);
            writer::log(match laid {
                true => "Direct3D 11: input layouts are saved too",
                false => "Direct3D 11: the input layout method could not be hooked, so no layouts are saved",
            });
        }
    }
    release(context);
    release(device);
    if hooked == 0 {
        return Install::Failed("Windows would not let the shader table be changed");
    }
    if hooked < SLOTS.len() {
        writer::log(&format!("Direct3D 11: only {hooked} of {} shader methods could be hooked", SLOTS.len()));
    }
    Install::Done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_runtime_is_found_by_its_full_path_even_beside_a_module_of_the_same_name() {
        use windows_sys::Win32::Foundation::FreeLibrary;
        use windows_sys::Win32::System::LibraryLoader::{LoadLibraryExW, LoadLibraryW, LOAD_LIBRARY_SEARCH_SYSTEM32};
        assert!(system_module("peebify-no-such-module.dll").is_null());
        let real = unsafe { LoadLibraryExW(wide("d3d11.dll").as_ptr(), core::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        assert!(!real.is_null());
        let folder = std::env::temp_dir().join(format!("peebify-recorder-module-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let version = String::from_utf16_lossy(&system_path("version.dll").unwrap());
        let modded = folder.join("d3d11.dll");
        std::fs::copy(version.trim_end_matches('\0'), &modded).unwrap();
        let other = unsafe { LoadLibraryW(wide(&modded.to_string_lossy()).as_ptr()) };
        assert!(!other.is_null() && other != real, "a game folder's d3d11.dll loads beside Windows' own");
        assert_eq!(system_module("d3d11.dll"), real);
        unsafe { FreeLibrary(other) };
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn an_input_layout_is_read_with_its_vertex_shaders_key_only_when_every_element_fits_a_record() {
        use std::ffi::CString;
        let mut vs = b"DXBC".to_vec();
        vs.extend([9u8; 16]);
        vs.extend([1u32, 40, 0].iter().flat_map(|v| v.to_le_bytes()));
        vs.extend([0u8; 8]);
        let (position, color) = (CString::new("POSITION").unwrap(), CString::new("COLOR").unwrap());
        let desc = |name: &CString, offset| InputElementDesc {
            name: name.as_ptr(),
            semantic_index: 0,
            format: 28,
            slot: 1,
            offset,
            class: 0,
            step: 0,
        };
        let descs = [desc(&position, 0), desc(&color, u32::MAX)];
        let bytes = vs.as_ptr().cast();
        let layout = unsafe { layout_of(descs.as_ptr(), 2, bytes, vs.len()) }.unwrap();
        assert_eq!(layout.vs, peebify_helpers::shaders::pack::sha1_of(&vs));
        let read: Vec<(&str, u32)> = layout.input.iter().map(|e| (e.name.as_str(), e.offset)).collect();
        assert_eq!(read, [("POSITION", 0), ("COLOR", u32::MAX)]);
        assert!(layout.valid());

        let long = CString::new("N".repeat(MAX_SEMANTIC + 1)).unwrap();
        let spaced = CString::new("TEX COORD").unwrap();
        for bad in [desc(&long, 0), desc(&spaced, 0), InputElementDesc { name: core::ptr::null(), ..desc(&color, 0) }] {
            let pair = [desc(&position, 0), bad];
            assert!(unsafe { layout_of(pair.as_ptr(), 2, bytes, vs.len()) }.is_none());
        }
        assert!(unsafe { layout_of(descs.as_ptr(), 0, bytes, vs.len()) }.is_none(), "no elements");
        assert!(unsafe { layout_of(descs.as_ptr(), 2, core::ptr::null(), 0) }.is_none(), "no shader to key it by");
        let text = b"not a shader container at all....";
        assert!(unsafe { layout_of(descs.as_ptr(), 2, text.as_ptr().cast(), text.len()) }.is_none());
    }

    #[test]
    fn a_device_that_keeps_failing_ends_as_a_reported_failure_instead_of_being_tried_forever() {
        let failures = AtomicU32::new(0);
        for _ in 1..DEVICE_TRIES {
            assert!(matches!(device_refused(&failures, "refused"), Install::NotYet));
        }
        assert!(matches!(device_refused(&failures, "refused"), Install::Failed("refused")));
        assert!(matches!(device_refused(&failures, "refused"), Install::Failed(_)), "and stays failed");
    }
}
