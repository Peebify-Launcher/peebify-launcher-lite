// ------------ Swapping The Tables ------------
// Every device, and every pipeline library, shares one method table, found through a throwaway device and library; a
// newer interface's own table gets its own originals. d3d12.dll is Windows' own; the d3d12core.dll in use is logged.

use core::ffi::c_void;
use core::sync::atomic::Ordering;
use std::time::Instant;

use peebify_helpers::common::wide;
use peebify_helpers::shaders::d3d12::{
    IID_DEVICE, IID_DEVICE1, IID_DEVICE2, IID_DEVICE5, IID_DEVICE7, IID_PIPELINE_LIBRARY, IID_PIPELINE_LIBRARY1,
    SLOT_ADD_TO_STATE_OBJECT, SLOT_CREATE_COMPUTE, SLOT_CREATE_GRAPHICS, SLOT_CREATE_PIPELINE_LIBRARY,
    SLOT_CREATE_PIPELINE_STATE, SLOT_CREATE_ROOT_SIGNATURE, SLOT_CREATE_STATE_OBJECT, SLOT_LOAD_COMPUTE,
    SLOT_LOAD_GRAPHICS, SLOT_LOAD_PIPELINE,
};
use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW, GetProcAddress};

use crate::hooks::{device_refused, patch_slot, release, system_module, Install};
use crate::reuse12;
use crate::writer::{self};
use super::{
    add_to_state_object, create_compute, create_graphics, create_root_signature, create_state_object, create_stream,
    guid, load_compute, load_graphics, load_pipeline, watch_pipelines, CreateDevice, CreateLibrary, QueryInterface,
    CORE_SEEN, DEVICE_FAILURES, FEATURE_LEVEL_11_0, INSTALLED, LIBRARY, LIBRARY1, ORIGINALS, SLOT_QUERY_INTERFACE,
};

// Swaps one method in a table for a detour, saving the original under that table's index.
unsafe fn replace(table: *mut usize, index: usize, slot: usize, detour: usize) -> bool {
    patch_slot(table, slot, detour, &ORIGINALS[index][slot])
}

// Returns the method table of a COM object.
unsafe fn table_of(object: *mut c_void) -> *mut usize {
    *(object as *const *mut usize)
}

// Asks an object for another interface, or null when it does not have it.
unsafe fn query(object: *mut c_void, iid: u128) -> *mut c_void {
    let mut out = core::ptr::null_mut();
    let call: QueryInterface = core::mem::transmute(*table_of(object).add(SLOT_QUERY_INTERFACE));
    match call(object, &guid(iid), &mut out) >= 0 {
        true => out,
        false => core::ptr::null_mut(),
    }
}

// Hooks the pipeline and root signature creates of a device table and returns how many went in.
unsafe fn patch_device(table: *mut usize, index: usize, with_stream: bool) -> usize {
    let (graphics, compute, root, stream) = match index {
        0 => (
            create_graphics::<0> as *const () as usize,
            create_compute::<0> as *const () as usize,
            create_root_signature::<0> as *const () as usize,
            create_stream::<0> as *const () as usize,
        ),
        _ => (
            create_graphics::<1> as *const () as usize,
            create_compute::<1> as *const () as usize,
            create_root_signature::<1> as *const () as usize,
            create_stream::<1> as *const () as usize,
        ),
    };
    let mut hooked = 0;
    for (slot, detour) in [
        (SLOT_CREATE_GRAPHICS, graphics),
        (SLOT_CREATE_COMPUTE, compute),
        (SLOT_CREATE_ROOT_SIGNATURE, root),
    ] {
        hooked += usize::from(replace(table, index, slot, detour));
    }
    if with_stream {
        hooked += usize::from(replace(table, index, SLOT_CREATE_PIPELINE_STATE, stream));
    }
    hooked
}

// Hooks the state object create and grow methods in whichever known device table holds them.
unsafe fn patch_states(device: *mut c_void, tables: [*mut usize; 2]) {
    let mut hooked = 0;
    for (iid, slot, detours) in [
        (
            IID_DEVICE5,
            SLOT_CREATE_STATE_OBJECT,
            [create_state_object::<0> as *const () as usize, create_state_object::<1> as *const () as usize],
        ),
        (
            IID_DEVICE7,
            SLOT_ADD_TO_STATE_OBJECT,
            [add_to_state_object::<0> as *const () as usize, add_to_state_object::<1> as *const () as usize],
        ),
    ] {
        let newer = query(device, iid);
        if newer.is_null() {
            continue;
        }
        match tables.iter().position(|table| !table.is_null() && *table == table_of(newer)) {
            Some(index) => hooked += usize::from(replace(tables[index], index, slot, detours[index])),
            None => writer::log("Direct3D 12: a ray tracing method sits in a table the recorder doesn't know, so it isn't hooked"),
        }
        release(newer);
    }
    if hooked > 0 {
        writer::log("hooked Direct3D 12 ray tracing state objects");
    }
}

// Hooks the load methods of a pipeline library table and returns how many went in.
unsafe fn patch_library(table: *mut usize, index: usize, with_stream: bool) -> usize {
    let (graphics, compute, stream) = match index {
        LIBRARY => (
            load_graphics::<LIBRARY> as *const () as usize,
            load_compute::<LIBRARY> as *const () as usize,
            load_pipeline::<LIBRARY> as *const () as usize,
        ),
        _ => (
            load_graphics::<LIBRARY1> as *const () as usize,
            load_compute::<LIBRARY1> as *const () as usize,
            load_pipeline::<LIBRARY1> as *const () as usize,
        ),
    };
    let mut hooked = usize::from(replace(table, index, SLOT_LOAD_GRAPHICS, graphics));
    hooked += usize::from(replace(table, index, SLOT_LOAD_COMPUTE, compute));
    if with_stream {
        hooked += usize::from(replace(table, index, SLOT_LOAD_PIPELINE, stream));
    }
    hooked
}

// Makes a throwaway pipeline library to find its table and hooks its loads, logging when unavailable.
unsafe fn patch_libraries(device: *mut c_void) {
    let first = query(device, IID_DEVICE1);
    if first.is_null() {
        return writer::log("Direct3D 12 pipeline libraries are not available here, so loads from them aren't recorded");
    }
    let create: CreateLibrary = core::mem::transmute(*table_of(first).add(SLOT_CREATE_PIPELINE_LIBRARY));
    let mut library = core::ptr::null_mut();
    let made = create(first, core::ptr::null(), 0, &guid(IID_PIPELINE_LIBRARY), &mut library);
    release(first);
    if made < 0 || library.is_null() {
        return writer::log(&format!(
            "Direct3D 12 pipeline libraries are not supported here ({:#010x}), so loads from them aren't recorded",
            made as u32
        ));
    }
    let newer = query(library, IID_PIPELINE_LIBRARY1);
    let base = table_of(library);
    let separate = !newer.is_null() && table_of(newer) != base;
    let mut hooked = patch_library(base, LIBRARY, !newer.is_null() && !separate);
    if separate {
        hooked += patch_library(table_of(newer), LIBRARY1, true);
    }
    release(newer);
    release(library);
    writer::log(match hooked {
        0 => "Windows would not let the pipeline library table be changed, so loads from it aren't recorded",
        _ => "hooked Direct3D 12 pipeline library loads",
    });
}

// Builds the log line naming the Direct3D 12 runtime and its SDK version.
pub(super) fn runtime_line(path: &str, sdk: Option<u32>) -> String {
    match sdk {
        Some(version) => format!("Direct3D 12 runtime: {path}, SDK version {version}"),
        None => format!("Direct3D 12 runtime: {path}, without an SDK version"),
    }
}

// Returns the log line for the d3d12core.dll in use, with its SDK version when it exports one.
unsafe fn runtime_of(core: HMODULE) -> String {
    let mut path = vec![0u16; 1024];
    let length = (GetModuleFileNameW(core, path.as_mut_ptr(), path.len() as u32) as usize).min(path.len());
    let sdk = GetProcAddress(core, c"D3D12SDKVersion".as_ptr() as *const u8).map(|export| *(export as usize as *const u32));
    runtime_line(&String::from_utf16_lossy(&path[..length]), sdk)
}

// Hooks the Direct3D 12 device methods once the runtime is loaded and starts pipeline reuse and the watch.
pub unsafe fn install() -> Install {
    if INSTALLED.load(Ordering::Acquire) {
        return Install::Done;
    }
    let module = system_module("d3d12.dll");
    if module.is_null() {
        return Install::NotYet;
    }
    let core = GetModuleHandleW(wide("d3d12core.dll").as_ptr());
    if core.is_null() || !CORE_SEEN.swap(true, Ordering::AcqRel) {
        return Install::NotYet;
    }
    let Some(create) = GetProcAddress(module, c"D3D12CreateDevice".as_ptr() as *const u8) else {
        return Install::Failed("d3d12.dll has no D3D12CreateDevice");
    };
    let create: CreateDevice = core::mem::transmute(create);
    let mut device = core::ptr::null_mut();
    if create(core::ptr::null_mut(), FEATURE_LEVEL_11_0, &guid(IID_DEVICE), &mut device) < 0 || device.is_null() {
        return device_refused(&DEVICE_FAILURES, "the small device the recorder makes to find the pipeline methods kept failing");
    }
    let newer = query(device, IID_DEVICE2);
    let base = table_of(device);
    let mut hooked = 0;
    let mut expected = 3;
    if !INSTALLED.swap(true, Ordering::AcqRel) {
        writer::log(&runtime_of(core));
        let separate = !newer.is_null() && table_of(newer) != base;
        hooked += patch_device(base, 0, !newer.is_null() && !separate);
        expected += usize::from(!newer.is_null() && !separate);
        let mut tables = [base, core::ptr::null_mut()];
        if separate {
            tables[1] = table_of(newer);
            hooked += patch_device(tables[1], 1, true);
            expected += 4;
        }
        if hooked > 0 {
            let creates = [SLOT_CREATE_GRAPHICS, SLOT_CREATE_COMPUTE, SLOT_CREATE_PIPELINE_STATE];
            let originals: Vec<usize> = (0..2)
                .flat_map(|index| creates.map(|slot| ORIGINALS[index][slot].load(Ordering::Acquire)))
                .filter(|original| *original != 0)
                .collect();
            reuse12::start(core, &tables, &originals);
            patch_states(device, tables);
            patch_libraries(device);
            let hooked_at = Instant::now();
            let _ = std::thread::Builder::new()
                .name("peebify-pipeline-watch".into())
                .spawn(move || watch_pipelines(hooked_at));
        }
    }
    release(newer);
    release(device);
    if hooked == 0 {
        return Install::Failed("Windows would not let the Direct3D 12 table be changed");
    }
    if hooked < expected {
        writer::log(&format!("Direct3D 12: only {hooked} of {expected} methods could be hooked"));
    }
    Install::Done
}
