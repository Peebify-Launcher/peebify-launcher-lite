// ------------ Direct3D 12 Hooks ------------
// Watches the root signatures, pipelines and ray tracing state objects a game gives Direct3D 12 and saves each one it
// can fully read as keys plus fixed state, counting every skip in the session by its reason.

use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use peebify_helpers::shaders::d3d12::raw::{
    AssociationDesc, CollectionDesc, ComputeDesc, DxilAssociationDesc, ExportDesc, GraphicsDesc, HitGroupDesc,
    InputElementDesc, LibraryDesc, StateObjectDesc, StateSubobject, StreamDesc,
};
use peebify_helpers::shaders::d3d12::{
    self, state, sub, ComputePso, Export, GraphicsPso, HitGroup, InputElement, StateObject, StreamError, Subobject,
    MAX_ELEMENTS, MAX_EXPORT_NAME, MAX_NAME, MAX_NESTING, MAX_SUBOBJECTS, NONE, SLOT_ADD_TO_STATE_OBJECT,
    SLOT_CREATE_COMPUTE, SLOT_CREATE_GRAPHICS, SLOT_CREATE_PIPELINE_STATE, SLOT_CREATE_ROOT_SIGNATURE,
    SLOT_CREATE_STATE_OBJECT, SLOT_LOAD_COMPUTE, SLOT_LOAD_GRAPHICS, SLOT_LOAD_PIPELINE,
};
use peebify_helpers::shaders::helper_log::{NO_PIPELINES_LINE, PIPELINES_AFTER_ALL_LINE};
use peebify_helpers::shaders::pack::{self, Key, Record, MAX_ITEM_BYTES};
use peebify_helpers::shaders::session::{
    SKIP_BEFORE_RECORDER, SKIP_QUEUE_FULL, SKIP_REASONS, SKIP_UNREADABLE, SKIP_UNSUPPORTED,
};
use windows_sys::core::GUID;

use crate::reuse12;
use crate::writer::{self, Refused};

// ------------ Swapping The Tables ------------
// Every device, and every pipeline library, shares one method table, found through a throwaway device and library; a
// newer interface's own table gets its own originals. d3d12.dll is Windows' own; the d3d12core.dll in use is logged.
mod tables {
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
                None => writer::log(
                    "Direct3D 12: a ray tracing method sits in a table the recorder doesn't know, so it isn't hooked",
                ),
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
            return writer::log(
                "Direct3D 12 pipeline libraries are not available here, so loads from them aren't recorded",
            );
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
        let sdk = GetProcAddress(core, c"D3D12SDKVersion".as_ptr() as *const u8)
            .map(|export| *(export as usize as *const u32));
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
            return device_refused(
                &DEVICE_FAILURES,
                "the small device the recorder makes to find the pipeline methods kept failing",
            );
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
}
pub use tables::install;

const SLOT_COUNT: usize = 72;
const SLOT_QUERY_INTERFACE: usize = 0;
const TABLES: usize = 4;
const LIBRARY: usize = 2;
const LIBRARY1: usize = 3;
const FEATURE_LEVEL_11_0: i32 = 0xb000;
const MAX_STREAM: usize = 4096;
const LOGGED_REASONS: usize = 32;
const STALL_AFTER: Duration = Duration::from_secs(120);
const WATCH_EVERY: Duration = Duration::from_secs(5);

type CreateDevice = unsafe extern "system" fn(*mut c_void, i32, *const GUID, *mut *mut c_void) -> i32;
type QueryInterface = unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32;
type CreateRootSignature = unsafe extern "system" fn(*mut c_void, u32, *const c_void, usize, *const GUID, *mut *mut c_void) -> i32;
type CreateState = unsafe extern "system" fn(*mut c_void, *const c_void, *const GUID, *mut *mut c_void) -> i32;
type LoadState = unsafe extern "system" fn(*mut c_void, *const u16, *const c_void, *const GUID, *mut *mut c_void) -> i32;
type GrowState = unsafe extern "system" fn(*mut c_void, *const c_void, *mut c_void, *const GUID, *mut *mut c_void) -> i32;
type CreateLibrary = unsafe extern "system" fn(*mut c_void, *const c_void, usize, *const GUID, *mut *mut c_void) -> i32;
type Reader = unsafe fn(*const c_void) -> Result<Record<'static>, Skip>;
type Extra = unsafe fn(*const c_void) -> Option<Vec<u8>>;

static ORIGINALS: [[AtomicUsize; SLOT_COUNT]; TABLES] = [const { [const { AtomicUsize::new(0) }; SLOT_COUNT] }; TABLES];
static INSTALLED: AtomicBool = AtomicBool::new(false);
static CORE_SEEN: AtomicBool = AtomicBool::new(false);
static DEVICE_FAILURES: AtomicU32 = AtomicU32::new(0);
static ROOTS_SEEN: AtomicU32 = AtomicU32::new(0);
static PIPELINES_SEEN: AtomicU32 = AtomicU32::new(0);
static ROOT_SIGNATURES: OnceLock<Mutex<HashMap<usize, Result<Key, Refused>>>> = OnceLock::new();
static STATE_OBJECTS: OnceLock<Mutex<HashMap<usize, Option<Arc<StateObject>>>>> = OnceLock::new();
static SKIPS: OnceLock<&'static [AtomicU32; SKIP_REASONS]> = OnceLock::new();

struct Skip(usize, Cow<'static, str>);

const EARLY_ROOT: Skip = Skip(SKIP_BEFORE_RECORDER, Cow::Borrowed("its root signature was made before recording"));
const CUT: &str = "its description is cut short";

// Makes a skip for a pipeline whose description could not be read.
fn unreadable(reason: impl Into<Cow<'static, str>>) -> Skip {
    Skip(SKIP_UNREADABLE, reason.into())
}

// Makes a skip for a pipeline that uses something a record cannot hold.
fn unsupported(reason: impl Into<Cow<'static, str>>) -> Skip {
    Skip(SKIP_UNSUPPORTED, reason.into())
}

// Turns a writer refusal into a skip, counting a full queue under its own reason.
fn refused(why: Refused, what: &'static str) -> Skip {
    match why {
        Refused::Full => Skip(SKIP_QUEUE_FULL, Cow::Borrowed("the recorder's queue was full")),
        Refused::Invalid | Refused::Stopped => unreadable(what),
    }
}

// Points the skip counting at the session's per-reason counters.
pub fn count_skips(counters: &'static [AtomicU32; SKIP_REASONS]) {
    let _ = SKIPS.set(counters);
}

// Counts a skipped pipeline by its reason and logs each new reason once, up to a limit.
fn skipped(skip: Skip) {
    static LOGGED: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    if writer::stopped() {
        return;
    }
    let Skip(kind, reason) = skip;
    if let Some(count) = SKIPS.get().and_then(|counts| counts.get(kind)) {
        count.fetch_add(1, Ordering::Relaxed);
    }
    let mut logged = locked(&LOGGED);
    if logged.len() < LOGGED_REASONS && !logged.contains(reason.as_ref()) {
        logged.insert(reason.to_string());
        writer::log(&format!("skipped a pipeline: {reason} (later ones for the same reason are not logged)"));
    }
}

// Returns the GUID for the number form an interface id is kept in.
fn guid(value: u128) -> GUID {
    GUID::from_u128(value)
}

// Locks a lazily made shared map, carrying on even when another thread panicked holding it.
fn locked<T>(map: &'static OnceLock<Mutex<T>>) -> std::sync::MutexGuard<'static, T>
where
    T: Default,
{
    map.get_or_init(Default::default).lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Remembers the key a root signature object was saved under, or why it was not saved.
fn remember_root(pointer: usize, made: Result<Key, Refused>) {
    locked(&ROOT_SIGNATURES).insert(pointer, made);
}

// Returns the saved key of a root signature object, or why its pipeline must be skipped.
fn root_key(pointer: *mut c_void) -> Result<Key, Skip> {
    if pointer.is_null() {
        return Ok(NONE);
    }
    match locked(&ROOT_SIGNATURES).get(&(pointer as usize)) {
        Some(Ok(key)) => Ok(*key),
        Some(Err(why)) => Err(refused(*why, "its root signature could not be saved")),
        None => Err(EARLY_ROOT),
    }
}

// Returns the bytes at the pointer, or nothing when it is null or the length is zero.
unsafe fn bytes_of<'a>(pointer: *const c_void, length: usize) -> Option<&'a [u8]> {
    (!pointer.is_null() && length > 0).then(|| core::slice::from_raw_parts(pointer as *const u8, length))
}

// Submits a shader's bytecode and returns its key, or the empty key when there is no shader.
unsafe fn shader_key(pointer: *const c_void, length: usize) -> Result<Key, Skip> {
    match bytes_of(pointer, length) {
        Some(bytes) => writer::submit(bytes).map_err(|why| refused(why, "a shader is not a DXBC container")),
        None => Ok(NONE),
    }
}

// Reads a semantic name as text, skipping the pipeline when it is missing, too long or not text.
unsafe fn name_at<'a>(name: *const c_char) -> Result<&'a str, Skip> {
    if name.is_null() {
        return Err(unreadable("its input layout can't be read"));
    }
    let length = (0..=MAX_NAME)
        .find(|&at| *name.add(at) == 0)
        .ok_or_else(|| unsupported(format!("a semantic name is longer than {MAX_NAME} bytes")))?;
    core::str::from_utf8(core::slice::from_raw_parts(name as *const u8, length))
        .map_err(|_| unreadable("a semantic name is not text"))
}

// Reads an input layout into elements, skipping the pipeline when it is too long or unreadable.
unsafe fn input_layout(elements: *const InputElementDesc, count: u32) -> Result<Vec<InputElement>, Skip> {
    if count as usize > MAX_ELEMENTS {
        return Err(unsupported(format!("its input layout has more than {MAX_ELEMENTS} elements")));
    }
    if count > 0 && elements.is_null() {
        return Err(unreadable("its input layout can't be read"));
    }
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        let e = &*elements.add(i);
        out.push(InputElement {
            name: name_at(e.name)?.to_string(),
            semantic_index: e.semantic_index,
            format: e.format,
            slot: e.slot,
            offset: e.offset,
            class: e.class,
            step: e.step,
        });
    }
    Ok(out)
}

// Reads a classic graphics pipeline description into keys plus fixed state, refusing stream output.
unsafe fn graphics_of(desc: &GraphicsDesc) -> Result<GraphicsPso, Skip> {
    if desc.stream_output.num_entries != 0 || desc.stream_output.num_strides != 0 {
        return Err(unsupported("it uses stream output"));
    }
    let input = input_layout(desc.input_layout.elements, desc.input_layout.count)?;
    Ok(GraphicsPso {
        root_signature: root_key(desc.root_signature)?,
        shaders: [
            shader_key(desc.vs.data, desc.vs.length)?,
            shader_key(desc.ps.data, desc.ps.length)?,
            shader_key(desc.ds.data, desc.ds.length)?,
            shader_key(desc.hs.data, desc.hs.length)?,
            shader_key(desc.gs.data, desc.gs.length)?,
        ],
        blend: desc.blend,
        sample_mask: desc.sample_mask,
        rasterizer: desc.rasterizer,
        depth_stencil: desc.depth_stencil,
        input,
        ib_strip_cut: desc.ib_strip_cut,
        topology: desc.topology,
        num_render_targets: desc.num_render_targets,
        rtv_formats: desc.rtv_formats,
        dsv_format: desc.dsv_format,
        sample_count: desc.sample_count,
        sample_quality: desc.sample_quality,
        node_mask: desc.node_mask,
        flags: desc.flags,
    })
}

// Reads a compute pipeline description into its root signature key, shader key and flags.
unsafe fn compute_of(desc: &ComputeDesc) -> Result<ComputePso, Skip> {
    Ok(ComputePso {
        root_signature: root_key(desc.root_signature)?,
        shader: shader_key(desc.cs.data, desc.cs.length)?,
        node_mask: desc.node_mask,
        flags: desc.flags,
    })
}

// Reads a little-endian 32-bit word at the offset, or zero when the data is too short.
fn word(data: &[u8], at: usize) -> u32 {
    data.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap_or([0; 4])))
}

// Reads a pointer at the offset, or null when the data is too short.
fn pointer_at(data: &[u8], at: usize) -> *const c_void {
    data.get(at..at + 8).map_or(core::ptr::null(), |b| usize::from_le_bytes(b.try_into().unwrap_or([0; 8])) as *const c_void)
}

// Reads the byte length that follows the pointer in a bytecode subobject, or zero.
fn length_in(data: &[u8]) -> usize {
    data.get(8..16).map_or(0, |b| usize::from_le_bytes(b.try_into().unwrap_or([0; 8])))
}

// Copies the first bytes of the data as a fixed block, skipping when it is cut short.
fn exact<const N: usize>(data: &[u8]) -> Result<[u8; N], Skip> {
    data.get(..N).and_then(|head| head.try_into().ok()).ok_or_else(|| unreadable(CUT))
}

// Submits the shader a stream subobject points at and returns its key.
unsafe fn shader_in(data: &[u8]) -> Result<Key, Skip> {
    shader_key(pointer_at(data, 0), length_in(data))
}

// Submits the serialized root signature a stream subobject holds and returns its key.
unsafe fn serialized_root_in(data: &[u8]) -> Result<Key, Skip> {
    let blob = bytes_of(pointer_at(data, 0), length_in(data)).ok_or_else(|| unreadable("its root signature is empty"))?;
    writer::submit_blob(blob).map_err(|why| refused(why, "its root signature could not be saved"))
}

// Tells whether a stream subobject's shader is absent.
fn empty_shader(data: &[u8]) -> bool {
    pointer_at(data, 0).is_null() || length_in(data) == 0
}

// Returns a subobject converted to its classic form, skipping when it was cut short.
fn classic<const N: usize>(form: Option<[u8; N]>) -> Result<[u8; N], Skip> {
    form.ok_or_else(|| unreadable(CUT))
}

enum Streamed {
    Graphics(GraphicsPso),
    Compute(ComputePso),
}

// Reads a pipeline stream into a graphics or compute pipeline, skipping mesh shader pipelines.
unsafe fn stream_of(desc: &StreamDesc) -> Result<Streamed, Skip> {
    if desc.size == 0 || desc.size > MAX_STREAM {
        return Err(unreadable(format!("its description is {} bytes", desc.size)));
    }
    let stream = bytes_of(desc.stream, desc.size).ok_or_else(|| unreadable("its description is empty"))?;
    let mut pso = GraphicsPso {
        root_signature: NONE,
        shaders: [NONE; 5],
        blend: d3d12::default_blend(),
        sample_mask: u32::MAX,
        rasterizer: d3d12::default_rasterizer(),
        depth_stencil: d3d12::default_depth_stencil(),
        input: Vec::new(),
        ib_strip_cut: 0,
        topology: 0,
        num_render_targets: 0,
        rtv_formats: [0; 8],
        dsv_format: 0,
        sample_count: 1,
        sample_quality: 0,
        node_mask: 0,
        flags: 0,
    };
    let mut compute: Option<Key> = None;
    let parts = d3d12::parse_stream(stream).map_err(|e| match e {
        StreamError::Unknown(kind) => unsupported(format!("its description has subobject type {kind}")),
        StreamError::Cut => unreadable(CUT),
    })?;
    for (kind, data) in parts {
        match kind {
            sub::ROOT_SIGNATURE => pso.root_signature = root_key(pointer_at(data, 0) as *mut c_void)?,
            sub::SERIALIZED_ROOT_SIGNATURE => pso.root_signature = serialized_root_in(data)?,
            sub::VS..=sub::GS => pso.shaders[(kind - sub::VS) as usize] = shader_in(data)?,
            sub::CS => compute = Some(shader_in(data)?),
            sub::AS | sub::MS if !empty_shader(data) => return Err(unsupported("it is a mesh shader pipeline")),
            sub::STREAM_OUTPUT if word(data, 8) != 0 || word(data, 24) != 0 => return Err(unsupported("it uses stream output")),
            sub::VIEW_INSTANCING if word(data, 0) != 0 => return Err(unsupported("it uses view instancing")),
            sub::BLEND => pso.blend = exact(data)?,
            sub::SAMPLE_MASK => pso.sample_mask = word(data, 0),
            sub::RASTERIZER => pso.rasterizer = exact(data)?,
            sub::RASTERIZER1 => pso.rasterizer = classic(d3d12::rasterizer_from1(data))?,
            sub::RASTERIZER2 => pso.rasterizer = classic(d3d12::rasterizer_from2(data))?,
            sub::DEPTH_STENCIL | sub::DEPTH_STENCIL1 => pso.depth_stencil = exact(data)?,
            sub::DEPTH_STENCIL2 => pso.depth_stencil = classic(d3d12::depth_stencil_from2(data))?,
            sub::INPUT_LAYOUT => pso.input = input_layout(pointer_at(data, 0) as *const InputElementDesc, word(data, 8))?,
            sub::IB_STRIP_CUT => pso.ib_strip_cut = word(data, 0),
            sub::TOPOLOGY => pso.topology = word(data, 0),
            sub::RT_FORMATS => {
                for (i, format) in pso.rtv_formats.iter_mut().enumerate() {
                    *format = word(data, 4 * i);
                }
                pso.num_render_targets = word(data, 32);
            }
            sub::DSV_FORMAT => pso.dsv_format = word(data, 0),
            sub::SAMPLE_DESC => {
                pso.sample_count = word(data, 0);
                pso.sample_quality = word(data, 4);
            }
            sub::NODE_MASK => pso.node_mask = word(data, 0),
            sub::FLAGS => pso.flags = word(data, 0),
            _ => {}
        }
    }
    Ok(match compute {
        Some(shader) => Streamed::Compute(ComputePso {
            root_signature: pso.root_signature,
            shader,
            node_mask: pso.node_mask,
            flags: pso.flags,
        }),
        None => Streamed::Graphics(pso),
    })
}

// ------------ Ray Tracing State Objects ------------
// A state object is read subobject by subobject. A collection it takes in, or the object AddToStateObject grows, is
// kept whole inside it from what was saved when that one was made, so one made before recording leaves it out.

// Locks the map of state objects saved so far by their pointer.
fn state_objects() -> std::sync::MutexGuard<'static, HashMap<usize, Option<Arc<StateObject>>>> {
    locked(&STATE_OBJECTS)
}

// Remembers what a state object was saved as, or that it could not be saved.
fn remember_state(pointer: usize, made: Option<Arc<StateObject>>) {
    state_objects().insert(pointer, made);
}

// Returns a copy of a saved state object to build on, or why the one built on it must be skipped.
fn built_on(pointer: *mut c_void, what: &str) -> Result<Box<StateObject>, Skip> {
    match state_objects().get(&(pointer as usize)) {
        Some(Some(object)) if object.nesting() >= MAX_NESTING => {
            Err(unsupported(format!("{what} already holds {MAX_NESTING} levels of state objects")))
        }
        Some(Some(object)) => Ok(Box::new((**object).clone())),
        Some(None) => Err(unreadable(format!("{what} could not be saved"))),
        None => Err(Skip(SKIP_BEFORE_RECORDER, Cow::Owned(format!("{what} was made before recording")))),
    }
}

// Returns a counted list from its pointer, skipping when it is too long or the pointer is missing.
unsafe fn list_of<'a, T>(items: *const T, count: u32) -> Result<&'a [T], Skip> {
    if count as usize > MAX_SUBOBJECTS {
        return Err(unsupported(format!("it lists more than {MAX_SUBOBJECTS} subobjects or exports")));
    }
    match (count, items.is_null()) {
        (0, _) => Ok(&[]),
        (_, true) => Err(unreadable(CUT)),
        _ => Ok(core::slice::from_raw_parts(items, count as usize)),
    }
}

// Reads an optional export name, skipping when it is too long or not text.
unsafe fn text_at(text: *const u16) -> Result<Option<String>, Skip> {
    if text.is_null() {
        return Ok(None);
    }
    let too_long = || unsupported(format!("an export name is longer than {MAX_EXPORT_NAME} bytes"));
    let length = (0..=MAX_EXPORT_NAME).find(|&at| *text.add(at) == 0).ok_or_else(too_long)?;
    let name = String::from_utf16(core::slice::from_raw_parts(text, length)).map_err(|_| unreadable("an export name is not text"))?;
    match name.len() <= MAX_EXPORT_NAME {
        true => Ok(Some(name)),
        false => Err(too_long()),
    }
}

// Reads an export name that must be present.
unsafe fn name_of(text: *const u16) -> Result<String, Skip> {
    text_at(text)?.ok_or_else(|| unreadable("an export has no name"))
}

// Reads a list of exports with their names, renames and flags.
unsafe fn exports_of(list: *const ExportDesc, count: u32) -> Result<Vec<Export>, Skip> {
    let read = |e: &ExportDesc| Ok(Export { name: name_of(e.name)?, rename: text_at(e.rename)?, flags: e.flags });
    list_of(list, count)?.iter().map(read).collect()
}

// Reads a list of export names.
unsafe fn names_of(list: *const *const u16, count: u32) -> Result<Vec<String>, Skip> {
    list_of(list, count)?.iter().map(|name| name_of(*name)).collect()
}

// Returns which subobject of the description an association points at, skipping when outside it.
unsafe fn place_of(target: *const StateSubobject, first: *const StateSubobject, count: usize) -> Result<u32, Skip> {
    let size = core::mem::size_of::<StateSubobject>();
    let offset = (target as usize).wrapping_sub(first as usize);
    match !target.is_null() && offset % size == 0 && offset / size < count {
        true => Ok((offset / size) as u32),
        false => Err(unsupported("an association points outside its description")),
    }
}

// Reads a collection or ray tracing pipeline state object subobject by subobject.
unsafe fn state_of(desc: &StateObjectDesc, grows: Option<Box<StateObject>>) -> Result<StateObject, Skip> {
    if !matches!(desc.kind, state::COLLECTION | state::RAYTRACING_PIPELINE) {
        return Err(unsupported(format!("it is a state object of type {}", desc.kind)));
    }
    let parts = list_of(desc.subobjects, desc.count)?;
    let mut subobjects = Vec::with_capacity(parts.len());
    for part in parts {
        let data = part.desc;
        if data.is_null() {
            return Err(unreadable(CUT));
        }
        let words = data as *const u32;
        subobjects.push(match part.kind {
            state::CONFIG => Subobject::Config(*words),
            state::GLOBAL_ROOT_SIGNATURE => Subobject::GlobalRoot(root_key(*(data as *const *mut c_void))?),
            state::LOCAL_ROOT_SIGNATURE => Subobject::LocalRoot(root_key(*(data as *const *mut c_void))?),
            state::NODE_MASK => Subobject::NodeMask(*words),
            state::DXIL_LIBRARY => {
                let library = &*(data as *const LibraryDesc);
                Subobject::Library {
                    dxil: shader_key(library.library.data, library.library.length)?,
                    exports: exports_of(library.exports, library.count)?,
                }
            }
            state::EXISTING_COLLECTION => {
                let collection = &*(data as *const CollectionDesc);
                Subobject::Collection {
                    collection: built_on(collection.collection, "a collection it takes in")?,
                    exports: exports_of(collection.exports, collection.count)?,
                }
            }
            state::ASSOCIATION => {
                let association = &*(data as *const AssociationDesc);
                Subobject::Association {
                    subobject: place_of(association.subobject, desc.subobjects, parts.len())?,
                    exports: names_of(association.exports, association.count)?,
                }
            }
            state::DXIL_ASSOCIATION => {
                let association = &*(data as *const DxilAssociationDesc);
                Subobject::DxilAssociation {
                    subobject: name_of(association.subobject)?,
                    exports: names_of(association.exports, association.count)?,
                }
            }
            state::SHADER_CONFIG => Subobject::ShaderConfig { payload: *words, attributes: *words.add(1) },
            state::PIPELINE_CONFIG => Subobject::PipelineConfig(*words),
            state::HIT_GROUP => {
                let group = &*(data as *const HitGroupDesc);
                Subobject::HitGroup(HitGroup {
                    kind: group.kind,
                    export: name_of(group.export)?,
                    any_hit: text_at(group.any_hit)?,
                    closest_hit: text_at(group.closest_hit)?,
                    intersection: text_at(group.intersection)?,
                })
            }
            state::PIPELINE_CONFIG1 => Subobject::PipelineConfig1 { depth: *words, flags: *words.add(1) },
            other => return Err(unsupported(format!("its description has state subobject type {other}"))),
        });
    }
    Ok(StateObject { kind: desc.kind, grows, subobjects })
}

// Saves a state object record when it fits and remembers it for objects built on it later.
fn record_state(pointer: usize, made: Result<StateObject, Skip>, micros: u32) {
    let record = match made {
        Ok(object) => Record::State12(Box::new(object)),
        Err(skip) => {
            remember_state(pointer, None);
            return skipped(skip);
        }
    };
    let saved = match pack::encode(&record).len() <= MAX_ITEM_BYTES {
        true => submit(&record, Some(micros)),
        false => Err(unsupported("its description is too large to keep")),
    };
    if let Record::State12(object) = record {
        remember_state(pointer, Some(Arc::from(object)));
    }
    if let Err(skip) = saved {
        skipped(skip);
    }
}

// ------------ The Swapped Methods ------------
// Each calls the original first and records only what it made. A library load is recorded with no create time.
// With reuse on, a create matching a kept pipeline nobody holds gets it back without a driver call.

// Hands a record and its create time to the writer, turning a refusal into a skip.
fn submit(record: &Record, micros: Option<u32>) -> Result<(), Skip> {
    writer::submit_item(record, micros).map_err(|why| refused(why, "its record would not read back"))
}

// Counts a pipeline the call made and tells whether it should be recorded now.
unsafe fn to_record(result: i32, desc: *const c_void, out: *mut *mut c_void) -> bool {
    let made = result >= 0 && !desc.is_null() && !out.is_null() && !(*out).is_null();
    if made {
        PIPELINES_SEEN.fetch_add(1, Ordering::Relaxed);
    }
    made && !writer::stopped()
}

// Returns the microseconds since the start, capped to fit 32 bits.
fn micros_since(started: Instant) -> u32 {
    started.elapsed().as_micros().min(u128::from(u32::MAX)) as u32
}

// Returns the original method saved for the slot of the given table.
unsafe fn original<const T: usize, F>(slot: usize) -> F {
    core::mem::transmute_copy(&ORIGINALS[T][slot].load(Ordering::Acquire))
}

// Counts and logs the skip when recording did not work.
fn recorded(outcome: Result<(), Skip>) {
    if let Err(skip) = outcome {
        skipped(skip);
    }
}

// Reads a classic graphics pipeline description into a record.
unsafe fn graphics_record(desc: *const c_void) -> Result<Record<'static>, Skip> {
    graphics_of(&*(desc as *const GraphicsDesc)).map(|pso| Record::Graphics12(Box::new(pso)))
}

// Reads a compute pipeline description into a record.
unsafe fn compute_record(desc: *const c_void) -> Result<Record<'static>, Skip> {
    compute_of(&*(desc as *const ComputeDesc)).map(Record::Compute12)
}

// Reads a pipeline stream description into a graphics or compute record.
unsafe fn stream_record(desc: *const c_void) -> Result<Record<'static>, Skip> {
    stream_of(&*(desc as *const StreamDesc)).map(|streamed| match streamed {
        Streamed::Graphics(pso) => Record::Graphics12(Box::new(pso)),
        Streamed::Compute(pso) => Record::Compute12(pso),
    })
}

// Returns the extra stream bytes the reuse key needs, within the stream size limit.
unsafe fn stream_extra(desc: *const c_void) -> Option<Vec<u8>> {
    reuse12::stream_extra(desc, MAX_STREAM)
}

const FAILED_LOGGED: u32 = 20;
static FAILED_CREATES: AtomicU32 = AtomicU32::new(0);

// Logs a pipeline the game failed to create, by its key, for the first twenty failures only.
fn failed_create(result: i32, record: Result<Record, Skip>) {
    let count = FAILED_CREATES.fetch_add(1, Ordering::Relaxed) + 1;
    if count > FAILED_LOGGED {
        return;
    }
    let name = match record {
        Ok(record) => pack::sha1_of(&pack::encode(&record)).iter().map(|b| format!("{b:02x}")).collect::<String>(),
        Err(_) => "(one the recorder can't read)".to_string(),
    };
    writer::log(&format!("the game failed to create pipeline {name} ({:#010x})", result as u32));
    if count == FAILED_LOGGED {
        writer::log("later pipelines the game fails to create are not logged");
    }
}

// Reads a description with the reader and records it with its create time.
unsafe fn record_with(read: Reader, desc: *const c_void, micros: Option<u32>) {
    recorded(read(desc).and_then(|record| submit(&record, micros)));
}

// Runs a pipeline create, handing back a kept one when reuse allows, else records and keeps the new one.
unsafe fn create_with(
    (this, desc, riid, out): (*mut c_void, *const c_void, *const GUID, *mut *mut c_void),
    call: CreateState,
    read: Reader,
    extra: Extra,
) -> i32 {
    let Some(device) = (!desc.is_null()).then(|| reuse12::device_for(this, riid, out)).flatten() else {
        let started = Instant::now();
        let result = call(this, desc, riid, out);
        let took = micros_since(started);
        if to_record(result, desc, out) {
            record_with(read, desc, Some(took));
        } else if result < 0 && !desc.is_null() {
            failed_create(result, read(desc));
        }
        return result;
    };
    let made = read(desc);
    let key = made.as_ref().ok().and_then(|record| Some(reuse12::key_of(device, record, &extra(desc)?)));
    if let Some(result) = key.and_then(|key| reuse12::claim(this, device, &key, riid, out)) {
        PIPELINES_SEEN.fetch_add(1, Ordering::Relaxed);
        return result;
    }
    let started = Instant::now();
    let result = reuse12::through(|| call(this, desc, riid, out));
    let took = micros_since(started);
    if to_record(result, desc, out) {
        recorded(made.and_then(|record| submit(&record, Some(took))));
        if let Some(key) = key {
            reuse12::keep(device, key, *out);
        }
    } else if result < 0 {
        failed_create(result, made);
    }
    result
}

// Creates a root signature through the original method and saves its blob under its object.
unsafe extern "system" fn create_root_signature<const T: usize>(
    this: *mut c_void,
    node_mask: u32,
    blob: *const c_void,
    length: usize,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    let call: CreateRootSignature = original::<T, _>(SLOT_CREATE_ROOT_SIGNATURE);
    let result = call(this, node_mask, blob, length, riid, out);
    if result >= 0 && !out.is_null() && !(*out).is_null() {
        ROOTS_SEEN.fetch_add(1, Ordering::Relaxed);
        if !writer::stopped() {
            let made = bytes_of(blob, length).ok_or(Refused::Invalid).and_then(writer::submit_blob);
            remember_root(*out as usize, made);
        }
    }
    result
}

// Creates a graphics pipeline through the shared create path for the given table.
unsafe extern "system" fn create_graphics<const T: usize>(
    this: *mut c_void,
    desc: *const c_void,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    create_with((this, desc, riid, out), original::<T, _>(SLOT_CREATE_GRAPHICS), graphics_record, reuse12::graphics_extra)
}

// Creates a compute pipeline through the shared create path for the given table.
unsafe extern "system" fn create_compute<const T: usize>(
    this: *mut c_void,
    desc: *const c_void,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    create_with((this, desc, riid, out), original::<T, _>(SLOT_CREATE_COMPUTE), compute_record, reuse12::compute_extra)
}

// Creates a pipeline from a stream description through the shared create path for the given table.
unsafe extern "system" fn create_stream<const T: usize>(
    this: *mut c_void,
    desc: *const c_void,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    create_with((this, desc, riid, out), original::<T, _>(SLOT_CREATE_PIPELINE_STATE), stream_record, stream_extra)
}

// Creates a state object through the original method, then records it with its create time.
unsafe extern "system" fn create_state_object<const T: usize>(
    this: *mut c_void,
    desc: *const c_void,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    let call: CreateState = original::<T, _>(SLOT_CREATE_STATE_OBJECT);
    let started = Instant::now();
    let result = call(this, desc, riid, out);
    let took = micros_since(started);
    if to_record(result, desc, out) {
        record_state(*out as usize, state_of(&*(desc as *const StateObjectDesc), None), took);
    }
    result
}

// Grows a state object through the original method, then records the grown one on top of its base.
unsafe extern "system" fn add_to_state_object<const T: usize>(
    this: *mut c_void,
    addition: *const c_void,
    grows: *mut c_void,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    let call: GrowState = original::<T, _>(SLOT_ADD_TO_STATE_OBJECT);
    let started = Instant::now();
    let result = call(this, addition, grows, riid, out);
    let took = micros_since(started);
    if to_record(result, addition, out) {
        let made = built_on(grows, "the state object it grows")
            .and_then(|base| state_of(&*(addition as *const StateObjectDesc), Some(base)));
        record_state(*out as usize, made, took);
    }
    result
}

// Loads a graphics pipeline from a library, then records it without a create time.
unsafe extern "system" fn load_graphics<const T: usize>(
    this: *mut c_void,
    name: *const u16,
    desc: *const c_void,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    let call: LoadState = original::<T, _>(SLOT_LOAD_GRAPHICS);
    let result = call(this, name, desc, riid, out);
    if to_record(result, desc, out) {
        record_with(graphics_record, desc, None);
    }
    result
}

// Loads a compute pipeline from a library, then records it without a create time.
unsafe extern "system" fn load_compute<const T: usize>(
    this: *mut c_void,
    name: *const u16,
    desc: *const c_void,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    let call: LoadState = original::<T, _>(SLOT_LOAD_COMPUTE);
    let result = call(this, name, desc, riid, out);
    if to_record(result, desc, out) {
        record_with(compute_record, desc, None);
    }
    result
}

// Loads a stream-described pipeline from a library, then records it without a create time.
unsafe extern "system" fn load_pipeline<const T: usize>(
    this: *mut c_void,
    name: *const u16,
    desc: *const c_void,
    riid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    let call: LoadState = original::<T, _>(SLOT_LOAD_PIPELINE);
    let result = call(this, name, desc, riid, out);
    if to_record(result, desc, out) {
        record_with(stream_record, desc, None);
    }
    result
}

// ------------ Hooked But No Pipelines ------------
// Some games build every pipeline in a way these hooks don't see. Once root signatures have come in for two minutes
// with no pipeline made or loaded, the log says so once, and says so again if a pipeline comes after all.

// Tells whether root signatures came in for two minutes with no pipeline seen.
fn stalled(hooked_for: Duration, roots: u32, pipelines: u32) -> bool {
    hooked_for >= STALL_AFTER && roots > 0 && pipelines == 0
}

// Logs once when root signatures come in but no pipelines, and again if a pipeline shows up later.
fn watch_pipelines(hooked_at: Instant) {
    let mut said = false;
    while !writer::stopped() {
        std::thread::sleep(WATCH_EVERY);
        let pipelines = PIPELINES_SEEN.load(Ordering::Relaxed);
        if pipelines > 0 {
            if said {
                writer::log(PIPELINES_AFTER_ALL_LINE);
            }
            return;
        }
        if !said && stalled(hooked_at.elapsed(), ROOTS_SEEN.load(Ordering::Relaxed), pipelines) {
            writer::log(NO_PIPELINES_LINE);
            said = true;
        }
    }
}

// ------------ Direct3D 12 Hooks Tests ------------
// What a pipeline, root signature or ray tracing state object saves or skips, fixed state in classic form, keys
// never handed over twice, stalls and the runtime line.
#[cfg(test)]
mod tests {
    use std::ffi::CString;
    use peebify_helpers::common::wide;
    use super::*;
    use super::tables::runtime_line;

    fn element(name: &CString) -> InputElementDesc {
        InputElementDesc { name: name.as_ptr(), semantic_index: 0, format: 6, slot: 0, offset: 0, class: 0, step: 0 }
    }

    fn kind_of<T>(result: Result<T, Skip>) -> Option<usize> {
        result.err().map(|Skip(kind, _)| kind)
    }

    fn add(stream: &mut Vec<u8>, kind: u32, data: &[u8], align: usize) {
        stream.extend_from_slice(&kind.to_le_bytes());
        stream.resize(stream.len() + align.max(4) - 4, 0);
        stream.extend_from_slice(data);
        stream.resize(stream.len().div_ceil(8) * 8, 0);
    }

    #[test]
    fn a_semantic_name_too_long_to_read_back_skips_the_pipeline_instead_of_storing_it() {
        let long = CString::new("A".repeat(200)).unwrap();
        let fits = CString::new("B".repeat(MAX_NAME)).unwrap();
        let read = unsafe { input_layout([element(&fits)].as_ptr(), 1) };
        assert_eq!(read.ok().map(|input| input[0].name.len()), Some(MAX_NAME));
        assert_eq!(
            kind_of(unsafe { input_layout([element(&fits), element(&long)].as_ptr(), 2) }),
            Some(SKIP_UNSUPPORTED)
        );
        assert_eq!(
            kind_of(unsafe { input_layout([element(&fits)].as_ptr(), MAX_ELEMENTS as u32 + 1) }),
            Some(SKIP_UNSUPPORTED)
        );
        let mut nameless = element(&fits);
        nameless.name = core::ptr::null();
        assert_eq!(kind_of(unsafe { input_layout([nameless].as_ptr(), 1) }), Some(SKIP_UNREADABLE));
        assert_eq!(kind_of(unsafe { input_layout(core::ptr::null(), 1) }), Some(SKIP_UNREADABLE));
        assert!(unsafe { input_layout(core::ptr::null(), 0) }.is_ok_and(|input| input.is_empty()));
    }

    #[test]
    fn short_fixed_state_is_a_skip_and_a_well_formed_stream_reads_unchanged() {
        assert_eq!(kind_of(exact::<4>(&[1, 2, 3])), Some(SKIP_UNREADABLE));
        assert_eq!(exact::<2>(&[1, 2, 3]).ok(), Some([1, 2]));
        assert_eq!(length_in(&[0; 12]), 0);

        let (blend, rasterizer) = ([7u8; d3d12::BLEND_BYTES], [8u8; d3d12::RASTERIZER_BYTES]);
        let mut depth = vec![9u8; d3d12::DEPTH_STENCIL_BYTES];
        depth.extend(0u32.to_le_bytes());
        let mut stream = Vec::new();
        add(&mut stream, sub::BLEND, &blend, 4);
        add(&mut stream, sub::RASTERIZER, &rasterizer, 4);
        add(&mut stream, sub::DEPTH_STENCIL1, &depth, 4);
        add(&mut stream, sub::TOPOLOGY, &3u32.to_le_bytes(), 4);
        let desc = StreamDesc { size: stream.len(), stream: stream.as_ptr().cast() };
        let Ok(Streamed::Graphics(pso)) = (unsafe { stream_of(&desc) }) else { panic!("a graphics pipeline") };
        assert_eq!(
            (pso.blend, pso.rasterizer, pso.depth_stencil),
            (blend, rasterizer, [9u8; d3d12::DEPTH_STENCIL_BYTES])
        );
        assert_eq!((pso.topology, pso.root_signature, pso.shaders), (3, NONE, [NONE; 5]));

        let cut = StreamDesc { size: stream.len() - 4, stream: stream.as_ptr().cast() };
        assert_eq!(kind_of(unsafe { stream_of(&cut) }), Some(SKIP_UNREADABLE));
    }

    #[test]
    fn newer_fixed_state_is_kept_in_its_nearest_classic_form_while_stream_output_is_still_skipped() {
        let mut bounded = vec![9u8; d3d12::DEPTH_STENCIL_BYTES];
        bounded.extend(1u32.to_le_bytes());
        let mut rasterizer = d3d12::default_rasterizer();
        rasterizer[12..16].copy_from_slice(&1.5f32.to_bits().to_le_bytes());
        let mut stream = Vec::new();
        add(&mut stream, sub::DEPTH_STENCIL1, &bounded, 4);
        add(&mut stream, sub::RASTERIZER1, &rasterizer, 4);
        let desc = StreamDesc { size: stream.len(), stream: stream.as_ptr().cast() };
        let Ok(Streamed::Graphics(pso)) = (unsafe { stream_of(&desc) }) else { panic!("recorded, not skipped") };
        assert_eq!(pso.depth_stencil, [9u8; d3d12::DEPTH_STENCIL_BYTES], "the depth bounds test is left off");
        assert_eq!(&pso.rasterizer[12..16], &2i32.to_le_bytes(), "the depth bias is rounded");

        let mut output = Vec::new();
        let mut entries = vec![0u8; 32];
        entries[8] = 1;
        add(&mut output, sub::STREAM_OUTPUT, &entries, 8);
        let desc = StreamDesc { size: output.len(), stream: output.as_ptr().cast() };
        assert_eq!(kind_of(unsafe { stream_of(&desc) }), Some(SKIP_UNSUPPORTED));
        let mut views = Vec::new();
        add(&mut views, sub::VIEW_INSTANCING, &[[2u8, 0, 0, 0], [0; 4], [0; 4], [0; 4], [0; 4], [0; 4]].concat(), 8);
        let desc = StreamDesc { size: views.len(), stream: views.as_ptr().cast() };
        assert_eq!(kind_of(unsafe { stream_of(&desc) }), Some(SKIP_UNSUPPORTED));
    }

    #[test]
    fn a_serialized_root_signature_in_a_stream_is_read_instead_of_ending_the_pipeline() {
        let mut stream = Vec::new();
        add(&mut stream, sub::SERIALIZED_ROOT_SIGNATURE, &[0u8; 16], 8);
        add(&mut stream, sub::TOPOLOGY, &3u32.to_le_bytes(), 4);
        let desc = StreamDesc { size: stream.len(), stream: stream.as_ptr().cast() };
        assert_eq!(
            kind_of(unsafe { stream_of(&desc) }),
            Some(SKIP_UNREADABLE),
            "an empty blob, not an unknown subobject"
        );
    }

    #[test]
    fn a_root_signature_address_used_again_never_hands_over_the_old_key() {
        let (early, reused) = (0x7000_1000usize, 0x7000_2000usize);
        assert_eq!(kind_of(root_key(early as *mut c_void)), Some(SKIP_BEFORE_RECORDER));
        remember_root(reused, Ok([4; 20]));
        assert_eq!(root_key(reused as *mut c_void).ok(), Some([4; 20]));
        remember_root(reused, Err(Refused::Full));
        assert_eq!(kind_of(root_key(reused as *mut c_void)), Some(SKIP_QUEUE_FULL));
        remember_root(reused, Err(Refused::Invalid));
        assert_eq!(kind_of(root_key(reused as *mut c_void)), Some(SKIP_UNREADABLE));
        assert_eq!(root_key(core::ptr::null_mut()).ok(), Some(NONE));
    }

    #[test]
    fn a_ray_tracing_state_object_is_read_subobject_by_subobject() {
        let (config, shader_config, depth) = (4u32, [32u32, 8], 2u32);
        let (group, hit, raygen) = (wide("HitGroup"), wide("Hit"), wide("RayGen"));
        let names = [group.as_ptr(), raygen.as_ptr()];
        let hit_group = HitGroupDesc {
            kind: 0,
            export: group.as_ptr(),
            any_hit: core::ptr::null(),
            closest_hit: hit.as_ptr(),
            intersection: core::ptr::null(),
        };
        let mut parts = vec![
            StateSubobject { kind: state::CONFIG, desc: (&config as *const u32).cast() },
            StateSubobject { kind: state::SHADER_CONFIG, desc: shader_config.as_ptr().cast() },
            StateSubobject { kind: state::HIT_GROUP, desc: (&hit_group as *const HitGroupDesc).cast() },
            StateSubobject { kind: state::PIPELINE_CONFIG, desc: (&depth as *const u32).cast() },
            StateSubobject { kind: state::ASSOCIATION, desc: core::ptr::null() },
        ];
        let association =
            AssociationDesc { subobject: unsafe { parts.as_ptr().add(1) }, count: 2, exports: names.as_ptr() };
        parts[4].desc = (&association as *const AssociationDesc).cast();
        let desc =
            StateObjectDesc { kind: state::RAYTRACING_PIPELINE, count: parts.len() as u32, subobjects: parts.as_ptr() };
        let object = unsafe { state_of(&desc, None) }.ok().expect("a state object");
        assert_eq!(object.subobjects[0], Subobject::Config(4));
        assert_eq!(object.subobjects[1], Subobject::ShaderConfig { payload: 32, attributes: 8 });
        assert_eq!(
            object.subobjects[2],
            Subobject::HitGroup(HitGroup {
                kind: 0,
                export: "HitGroup".into(),
                any_hit: None,
                closest_hit: Some("Hit".into()),
                intersection: None,
            })
        );
        assert_eq!(
            object.subobjects[4],
            Subobject::Association { subobject: 1, exports: vec!["HitGroup".into(), "RayGen".into()] }
        );
        assert_eq!(
            StateObject::decode(&object.encode()),
            Some(object.clone()),
            "what is read is a record that reads back"
        );

        let outside = AssociationDesc {
            subobject: (&parts[0] as *const StateSubobject).wrapping_add(9),
            count: 0,
            exports: core::ptr::null(),
        };
        parts[4].desc = (&outside as *const AssociationDesc).cast();
        let desc =
            StateObjectDesc { kind: state::RAYTRACING_PIPELINE, count: parts.len() as u32, subobjects: parts.as_ptr() };
        assert_eq!(kind_of(unsafe { state_of(&desc, None) }), Some(SKIP_UNSUPPORTED));
        let graph = StateObjectDesc { kind: 4, count: 0, subobjects: core::ptr::null() };
        assert_eq!(kind_of(unsafe { state_of(&graph, None) }), Some(SKIP_UNSUPPORTED), "a work graph");
        let unknown = [StateSubobject { kind: 13, desc: (&config as *const u32).cast() }];
        let desc = StateObjectDesc { kind: state::COLLECTION, count: 1, subobjects: unknown.as_ptr() };
        assert_eq!(kind_of(unsafe { state_of(&desc, None) }), Some(SKIP_UNSUPPORTED));
        let long = wide(&"x".repeat(MAX_EXPORT_NAME + 1));
        let named = DxilAssociationDesc { subobject: long.as_ptr(), count: 0, exports: core::ptr::null() };
        let parts =
            [StateSubobject { kind: state::DXIL_ASSOCIATION, desc: (&named as *const DxilAssociationDesc).cast() }];
        let desc = StateObjectDesc { kind: state::COLLECTION, count: 1, subobjects: parts.as_ptr() };
        assert_eq!(kind_of(unsafe { state_of(&desc, None) }), Some(SKIP_UNSUPPORTED));
    }

    #[test]
    fn a_collection_or_grown_object_is_kept_whole_only_when_it_was_saved_while_recording() {
        let (saved, failed, early) = (0x6000_1000usize, 0x6000_2000usize, 0x6000_3000usize);
        let collection = StateObject { kind: state::COLLECTION, grows: None, subobjects: vec![Subobject::NodeMask(1)] };
        remember_state(saved, Some(Arc::new(collection.clone())));
        remember_state(failed, None);
        assert_eq!(built_on(saved as *mut c_void, "a collection").ok().map(|object| *object), Some(collection.clone()));
        assert_eq!(kind_of(built_on(failed as *mut c_void, "a collection")), Some(SKIP_UNREADABLE));
        assert_eq!(kind_of(built_on(early as *mut c_void, "a collection")), Some(SKIP_BEFORE_RECORDER));

        let taken = CollectionDesc { collection: saved as *mut c_void, count: 0, exports: core::ptr::null() };
        let parts =
            [StateSubobject { kind: state::EXISTING_COLLECTION, desc: (&taken as *const CollectionDesc).cast() }];
        let desc = StateObjectDesc { kind: state::RAYTRACING_PIPELINE, count: 1, subobjects: parts.as_ptr() };
        let grown = unsafe { state_of(&desc, Some(Box::new(collection.clone()))) }.ok().expect("a pipeline");
        assert_eq!(
            grown.subobjects,
            vec![Subobject::Collection { collection: Box::new(collection.clone()), exports: Vec::new() }]
        );
        assert_eq!(grown.grows.as_deref(), Some(&collection));
    }

    #[test]
    fn an_object_already_as_deep_as_a_record_can_hold_is_not_copied_to_grow_it() {
        let (shallow, deep) = (0x6000_4000usize, 0x6000_5000usize);
        let mut object =
            StateObject { kind: state::RAYTRACING_PIPELINE, grows: None, subobjects: vec![Subobject::NodeMask(1)] };
        while object.nesting() < MAX_NESTING - 1 {
            object =
                StateObject { kind: state::RAYTRACING_PIPELINE, grows: Some(Box::new(object)), subobjects: Vec::new() };
        }
        remember_state(shallow, Some(Arc::new(object.clone())));
        assert!(
            built_on(shallow as *mut c_void, "the state object it grows").is_ok(),
            "one more level still reads back"
        );
        let deeper =
            StateObject { kind: state::RAYTRACING_PIPELINE, grows: Some(Box::new(object)), subobjects: Vec::new() };
        remember_state(deep, Some(Arc::new(deeper)));
        assert_eq!(kind_of(built_on(deep as *mut c_void, "the state object it grows")), Some(SKIP_UNSUPPORTED));
    }

    #[test]
    fn hooked_with_root_signatures_but_no_pipeline_for_two_minutes_is_a_stall() {
        assert!(stalled(STALL_AFTER, 3, 0));
        assert!(!stalled(STALL_AFTER - Duration::from_secs(1), 3, 0), "too soon");
        assert!(!stalled(STALL_AFTER, 0, 0), "nothing at all came in yet");
        assert!(!stalled(STALL_AFTER * 4, 3, 1), "a pipeline came");
    }

    #[test]
    fn the_runtime_line_names_the_sdk_and_keeps_the_user_folder_out() {
        let path = r"C:\Users\Zoë Q\Games\Wuthering Waves\Client\Binaries\Win64\D3D12\D3D12Core.dll";
        let masked = peebify_helpers::shaders::helper_log::mask_with(
            &runtime_line(path, Some(614)),
            &[r"C:\Users\Zoë Q".into()],
        );
        assert!(!masked.contains("Zoë"), "{masked}");
        assert!(masked.contains(r"%USERPROFILE%\Games") && masked.ends_with("SDK version 614"), "{masked}");
        assert!(runtime_line(r"C:\Windows\System32\D3D12Core.dll", None).ends_with("without an SDK version"));
    }
}
