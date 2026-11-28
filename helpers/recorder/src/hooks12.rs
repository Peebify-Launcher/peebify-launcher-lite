// ------------ Direct3D 12 Hooks ------------
// Watches the root signatures, pipelines and ray tracing state objects a game gives Direct3D 12 and saves each one it
// can fully read as keys plus fixed state, counting every skip in the session by its reason.

use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use peebify_helpers::common::wide;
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

mod tables;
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

#[cfg(test)]
mod tests;
