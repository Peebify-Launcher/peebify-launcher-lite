// ------------ Vulkan Recorder Layer ------------
// The same DLL as an implicit Vulkan layer, loaded only into a process started with PEEBIFY_VK_RECORD=1. It notes the
// game's device, shader modules, layouts, render passes and pipelines, and saves them once rec.exe armed the session.

use core::ffi::{c_char, c_void, CStr};
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, Once, OnceLock, RwLock};
use std::time::{Duration, Instant};

use ash::vk::{self, Handle};
use peebify_helpers::shaders::d3d12::NONE;
use peebify_helpers::shaders::helper_log::DLL_LOG_MARK;
use peebify_helpers::shaders::pack::{self, Key, Record};
use peebify_helpers::shaders::session::{
    lookup_game, open_game_session, valid_game_id, Session, SessionView, API_VULKAN, SKIP_BEFORE_RECORDER,
    SKIP_QUEUE_FULL, SKIP_REASONS, SKIP_UNREADABLE, SKIP_UNSUPPORTED, STAGE_HOOKED, STAGE_MATCHED, STAGE_WRITER,
    STATUS_ATTACHED, STATUS_RECORDING, STATUS_STOPPED, STATUS_WAITING, VK_RECORD_ENV, VK_RECORD_GAME_ENV,
};
use peebify_helpers::shaders::vulkan::{
    self as records, Binding, Feature, PipelineLayout, Reference, RenderPass, Sampler, SetLayout, Subpass, ASSEMBLY,
    BLEND, DEPTH, DYNAMIC, MAX_COUNT, MAX_SPEC_BYTES, MAX_TEXT, MULTISAMPLE, NO_REDUCTION, RASTER, RENDERING, STATES,
    TESSELLATION, VERTEX, VIEWPORT,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, Sleep};

use crate::writer::{self, Refused};

const NEGOTIATE_INTERFACE_STRUCT: u32 = 1;
const LAYER_LINK_INFO: u32 = 0;
const LOADER_INSTANCE: vk::StructureType = vk::StructureType::LOADER_INSTANCE_CREATE_INFO;
const LOADER_DEVICE: vk::StructureType = vk::StructureType::LOADER_DEVICE_CREATE_INFO;
const INTERFACE_VERSION: u32 = 2;
const MAX_CHAIN: usize = 64;
const MAX_STAGES: usize = 8;
const ARM_POLL_MS: u32 = 250;
const ARM_WAIT: Duration = Duration::from_secs(10 * 60);
const DROPPED_FLAGS: u32 = 0x4 | 0x100 | 0x200;
const LIBRARY_FLAG: u32 = 0x800;
const TESSELLATION_STAGES: u32 = 0x2 | 0x4;
const MESH_STAGES: u32 = 0x40 | 0x80;
const DYNAMIC_STATE3: core::ops::Range<i32> = 1_000_455_000..1_000_456_000;
const FEATURES_2_WORDS: usize = 55;
const FEATURES: [(vk::StructureType, usize); 62] = [
    (vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_1_FEATURES, 12),
    (vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, 47),
    (vk::StructureType::PHYSICAL_DEVICE_VULKAN_1_3_FEATURES, 15),
    (vk::StructureType::PHYSICAL_DEVICE_MULTIVIEW_FEATURES, 3),
    (vk::StructureType::PHYSICAL_DEVICE_16BIT_STORAGE_FEATURES, 4),
    (vk::StructureType::PHYSICAL_DEVICE_8BIT_STORAGE_FEATURES, 3),
    (vk::StructureType::PHYSICAL_DEVICE_SHADER_FLOAT16_INT8_FEATURES, 2),
    (vk::StructureType::PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_FEATURES, 20),
    (vk::StructureType::PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_BUFFER_DEVICE_ADDRESS_FEATURES, 3),
    (vk::StructureType::PHYSICAL_DEVICE_HOST_QUERY_RESET_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_IMAGELESS_FRAMEBUFFER_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_SEPARATE_DEPTH_STENCIL_LAYOUTS_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_UNIFORM_BUFFER_STANDARD_LAYOUT_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_SCALAR_BLOCK_LAYOUT_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_SHADER_DRAW_PARAMETERS_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_SAMPLER_YCBCR_CONVERSION_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_DYNAMIC_RENDERING_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_SYNCHRONIZATION_2_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_MAINTENANCE_4_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_FEATURES_EXT, 1),
    (vk::StructureType::PHYSICAL_DEVICE_EXTENDED_DYNAMIC_STATE_2_FEATURES_EXT, 3),
    (vk::StructureType::PHYSICAL_DEVICE_ROBUSTNESS_2_FEATURES_EXT, 3),
    (vk::StructureType::PHYSICAL_DEVICE_FRAGMENT_SHADING_RATE_FEATURES_KHR, 3),
    (vk::StructureType::PHYSICAL_DEVICE_SHADER_DEMOTE_TO_HELPER_INVOCATION_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_SUBGROUP_SIZE_CONTROL_FEATURES, 2),
    (vk::StructureType::PHYSICAL_DEVICE_PIPELINE_CREATION_CACHE_CONTROL_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_IMAGE_ROBUSTNESS_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_SHADER_TERMINATE_INVOCATION_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_DEPTH_CLIP_ENABLE_FEATURES_EXT, 1),
    (vk::StructureType::PHYSICAL_DEVICE_CUSTOM_BORDER_COLOR_FEATURES_EXT, 2),
    (vk::StructureType::PHYSICAL_DEVICE_TRANSFORM_FEEDBACK_FEATURES_EXT, 2),
    (vk::StructureType::PHYSICAL_DEVICE_VERTEX_ATTRIBUTE_DIVISOR_FEATURES_KHR, 2),
    (vk::StructureType::PHYSICAL_DEVICE_INDEX_TYPE_UINT8_FEATURES_KHR, 1),
    (vk::StructureType::PHYSICAL_DEVICE_LINE_RASTERIZATION_FEATURES_KHR, 6),
    (vk::StructureType::PHYSICAL_DEVICE_SHADER_ATOMIC_INT64_FEATURES, 2),
    (vk::StructureType::PHYSICAL_DEVICE_SHADER_ATOMIC_FLOAT_FEATURES_EXT, 12),
    (vk::StructureType::PHYSICAL_DEVICE_MEMORY_PRIORITY_FEATURES_EXT, 1),
    (vk::StructureType::PHYSICAL_DEVICE_CONDITIONAL_RENDERING_FEATURES_EXT, 2),
    (vk::StructureType::PHYSICAL_DEVICE_MESH_SHADER_FEATURES_EXT, 5),
    (vk::StructureType::PHYSICAL_DEVICE_RAY_TRACING_PIPELINE_FEATURES_KHR, 5),
    (vk::StructureType::PHYSICAL_DEVICE_ACCELERATION_STRUCTURE_FEATURES_KHR, 5),
    (vk::StructureType::PHYSICAL_DEVICE_RAY_QUERY_FEATURES_KHR, 1),
    (vk::StructureType::PHYSICAL_DEVICE_SHADER_INTEGER_DOT_PRODUCT_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_ZERO_INITIALIZE_WORKGROUP_MEMORY_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_VULKAN_MEMORY_MODEL_FEATURES, 3),
    (vk::StructureType::PHYSICAL_DEVICE_VARIABLE_POINTERS_FEATURES, 2),
    (vk::StructureType::PHYSICAL_DEVICE_PROTECTED_MEMORY_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_SHADER_SUBGROUP_EXTENDED_TYPES_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_INLINE_UNIFORM_BLOCK_FEATURES, 2),
    (vk::StructureType::PHYSICAL_DEVICE_COLOR_WRITE_ENABLE_FEATURES_EXT, 1),
    (vk::StructureType::PHYSICAL_DEVICE_SHADER_CLOCK_FEATURES_KHR, 2),
    (vk::StructureType::PHYSICAL_DEVICE_FRAGMENT_SHADER_INTERLOCK_FEATURES_EXT, 3),
    (vk::StructureType::PHYSICAL_DEVICE_4444_FORMATS_FEATURES_EXT, 2),
    (vk::StructureType::PHYSICAL_DEVICE_PROVOKING_VERTEX_FEATURES_EXT, 2),
    (vk::StructureType::PHYSICAL_DEVICE_TEXTURE_COMPRESSION_ASTC_HDR_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_PRIVATE_DATA_FEATURES, 1),
    (vk::StructureType::PHYSICAL_DEVICE_SHADER_IMAGE_ATOMIC_INT64_FEATURES_EXT, 2),
    (vk::StructureType::PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_FEATURES_EXT, 3),
    (vk::StructureType::PHYSICAL_DEVICE_MAINTENANCE_5_FEATURES_KHR, 1),
    (vk::StructureType::PHYSICAL_DEVICE_PRESENT_ID_FEATURES_KHR, 1),
    (vk::StructureType::PHYSICAL_DEVICE_PRESENT_WAIT_FEATURES_KHR, 1),
];

// ------------ The Loader's Side ------------
// The structures of the Vulkan loader's layer interface (vk_layer.h), which the Vulkan headers ash is made from leave
// out. Only the first pointer of each create info's union is used.
#[repr(C)]
pub struct Negotiate {
    s_type: u32,
    p_next: *mut c_void,
    loader_layer_interface_version: u32,
    get_instance_proc_addr: Option<vk::PFN_vkGetInstanceProcAddr>,
    get_device_proc_addr: Option<vk::PFN_vkGetDeviceProcAddr>,
    get_physical_device_proc_addr: *const c_void,
}

#[repr(C)]
struct InstanceChain {
    next: *mut InstanceChain,
    next_get_instance_proc_addr: vk::PFN_vkGetInstanceProcAddr,
    next_get_physical_device_proc_addr: *const c_void,
}

#[repr(C)]
struct DeviceChain {
    next: *mut DeviceChain,
    next_get_instance_proc_addr: vk::PFN_vkGetInstanceProcAddr,
    next_get_device_proc_addr: vk::PFN_vkGetDeviceProcAddr,
}

#[repr(C)]
struct LayerCreateInfo<T> {
    s_type: vk::StructureType,
    p_next: *const c_void,
    function: u32,
    layer_info: *mut T,
}

struct App {
    api_version: u32,
    name: String,
    version: u32,
    engine: String,
    engine_version: u32,
}

struct InstanceLink {
    instance: vk::Instance,
    next: vk::PFN_vkGetInstanceProcAddr,
    app: App,
}

#[derive(Default)]
struct Calls {
    shader_module: Option<vk::PFN_vkCreateShaderModule>,
    sampler: Option<vk::PFN_vkCreateSampler>,
    set_layout: Option<vk::PFN_vkCreateDescriptorSetLayout>,
    pipeline_layout: Option<vk::PFN_vkCreatePipelineLayout>,
    render_pass: Option<vk::PFN_vkCreateRenderPass>,
    render_pass2: Option<vk::PFN_vkCreateRenderPass2>,
    render_pass2_khr: Option<vk::PFN_vkCreateRenderPass2>,
    graphics: Option<vk::PFN_vkCreateGraphicsPipelines>,
    compute: Option<vk::PFN_vkCreateComputePipelines>,
    destroy_shader_module: Option<vk::PFN_vkDestroyShaderModule>,
    destroy_sampler: Option<vk::PFN_vkDestroySampler>,
    destroy_set_layout: Option<vk::PFN_vkDestroyDescriptorSetLayout>,
    destroy_pipeline_layout: Option<vk::PFN_vkDestroyPipelineLayout>,
    destroy_render_pass: Option<vk::PFN_vkDestroyRenderPass>,
}

struct DeviceLink {
    next: vk::PFN_vkGetDeviceProcAddr,
    key: OnceLock<Key>,
    record: Vec<u8>,
    calls: Calls,
}

impl DeviceLink {
    // Returns the device record's key, handing the record to the writer again when it was refused before.
    fn key(&self) -> Option<Key> {
        if let Some(key) = self.key.get() {
            return Some(*key);
        }
        if self.record.is_empty() {
            return None;
        }
        let key = writer::submit_blob(&self.record).ok()?;
        Some(*self.key.get_or_init(|| key))
    }
}

struct Pass {
    key: Key,
    subpasses: Vec<(bool, bool)>,
}

#[derive(Default)]
struct Objects {
    modules: std::collections::HashMap<(usize, u64), Key>,
    samplers: std::collections::HashMap<(usize, u64), Option<Sampler>>,
    sets: std::collections::HashMap<(usize, u64), Option<SetLayout>>,
    layouts: std::collections::HashMap<(usize, u64), Option<Key>>,
    passes: std::collections::HashMap<(usize, u64), Option<Pass>>,
}

#[derive(Clone, Copy)]
enum Kind {
    Module,
    Sampler,
    Set,
    Layout,
    Pass,
}

impl Objects {
    // Erases what was noted for a destroyed object of the kind under its device and handle.
    fn erase(&mut self, kind: Kind, at: (usize, u64)) {
        match kind {
            Kind::Module => drop(self.modules.remove(&at)),
            Kind::Sampler => drop(self.samplers.remove(&at)),
            Kind::Set => drop(self.sets.remove(&at)),
            Kind::Layout => drop(self.layouts.remove(&at)),
            Kind::Pass => drop(self.passes.remove(&at)),
        }
    }
}

static INSTANCES: Mutex<Vec<(usize, Arc<InstanceLink>)>> = Mutex::new(Vec::new());
static DEVICES: RwLock<Vec<(usize, Arc<DeviceLink>)>> = RwLock::new(Vec::new());
static OBJECTS: LazyLock<Mutex<Objects>> = LazyLock::new(Default::default);
static SKIPS: [AtomicU32; SKIP_REASONS] = [const { AtomicU32::new(0) }; SKIP_REASONS];
static SESSION_SKIPS: AtomicPtr<[AtomicU32; SKIP_REASONS]> = AtomicPtr::new(core::ptr::null_mut());
static ARMING: Once = Once::new();

// Tells whether this process was started to record through the Vulkan layer.
pub fn layer_mode() -> bool {
    std::env::var_os(VK_RECORD_ENV).is_some_and(|value| value == "1")
}

// Locks the mutex, carrying on even when another thread panicked holding it.
fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// Returns the loader's dispatch key, the first pointer inside a dispatchable handle.
unsafe fn dispatch(handle: u64) -> usize {
    match handle {
        0 => 0,
        handle => *(handle as usize as *const usize),
    }
}

// Views a counted array the game passed, empty when the pointer is null or the count is zero.
unsafe fn slice<'a, T>(items: *const T, count: usize) -> &'a [T] {
    match count {
        0 => &[],
        _ if items.is_null() => &[],
        count => std::slice::from_raw_parts(items, count),
    }
}

// Reads a name the game passed, or none when it is missing, too long or not UTF-8.
unsafe fn text(name: *const c_char) -> Option<String> {
    if name.is_null() {
        return None;
    }
    let name = CStr::from_ptr(name).to_str().ok()?;
    (name.len() <= MAX_TEXT).then(|| name.to_string())
}

// Lists the structures chained from a pNext pointer with their types, up to a sane number.
unsafe fn chain(mut next: *const c_void) -> Vec<(vk::StructureType, *const c_void)> {
    let mut found = Vec::new();
    while !next.is_null() && found.len() < MAX_CHAIN {
        let base = &*(next as *const vk::BaseInStructure);
        found.push((base.s_type, next));
        next = base.p_next as *const c_void;
    }
    found
}

// Finds the loader's link info for this layer in a create info's chain.
unsafe fn link_info<T>(next: *const c_void, kind: vk::StructureType) -> Option<*mut LayerCreateInfo<T>> {
    let found = chain(next).into_iter().filter(|(each, _)| *each == kind);
    found.map(|(_, at)| at as *mut LayerCreateInfo<T>).find(|info| {
        let info = &**info;
        info.function == LAYER_LINK_INFO && !info.layer_info.is_null()
    })
}

// Returns the instance link the handle dispatches through, or with newest the latest one when it is not known.
fn instance_link(key: usize, newest: bool) -> Option<Arc<InstanceLink>> {
    let links = held(&INSTANCES);
    let found = links.iter().find(|(at, _)| *at == key);
    found.or(links.last().filter(|_| newest)).map(|(_, link)| Arc::clone(link))
}

// Returns the device link the handle dispatches through.
fn device_link(device: vk::Device) -> Option<Arc<DeviceLink>> {
    let key = unsafe { dispatch(device.as_raw()) };
    let links = DEVICES.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    links.iter().find(|(at, _)| *at == key).map(|(_, link)| Arc::clone(link))
}

// Counts a pipeline left out of the recording, in the session once it is armed.
fn skip(reason: usize) {
    let counts = SESSION_SKIPS.load(Ordering::Acquire);
    let counts = if counts.is_null() { &SKIPS } else { unsafe { &*counts } };
    if let Some(count) = counts.get(reason) {
        count.fetch_add(1, Ordering::Relaxed);
    }
}

// ------------ Entry Points ------------
// The loader negotiates interface version 2 and then asks this layer for every call by name; only the calls that
// create or destroy what a pipeline needs are taken, each passed on, and everything else goes straight to the next one.

// Answers the loader's interface negotiation with this layer's lookups.
#[allow(non_snake_case)]
#[no_mangle]
pub unsafe extern "system" fn vkNegotiateLoaderLayerInterfaceVersion(negotiate: *mut Negotiate) -> vk::Result {
    let Some(negotiate) = negotiate.as_mut() else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    if negotiate.s_type != NEGOTIATE_INTERFACE_STRUCT || negotiate.loader_layer_interface_version < INTERFACE_VERSION {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    }
    negotiate.loader_layer_interface_version = INTERFACE_VERSION;
    negotiate.get_instance_proc_addr = Some(instance_proc);
    negotiate.get_device_proc_addr = Some(device_proc);
    negotiate.get_physical_device_proc_addr = core::ptr::null();
    vk::Result::SUCCESS
}

// Returns this layer's own version of a Vulkan call by name, or none for calls it passes straight on.
fn hook(name: &CStr) -> vk::PFN_vkVoidFunction {
    let own: *const () = match name.to_bytes() {
        b"vkGetInstanceProcAddr" => instance_proc as *const (),
        b"vkGetDeviceProcAddr" => device_proc as *const (),
        b"vkCreateInstance" => create_instance as *const (),
        b"vkCreateDevice" => create_device as *const (),
        b"vkCreateShaderModule" => create_shader_module as *const (),
        b"vkCreateSampler" => create_sampler as *const (),
        b"vkCreateDescriptorSetLayout" => create_set_layout as *const (),
        b"vkCreatePipelineLayout" => create_pipeline_layout as *const (),
        b"vkCreateRenderPass" => create_render_pass as *const (),
        b"vkCreateRenderPass2" => create_render_pass2 as *const (),
        b"vkCreateRenderPass2KHR" => create_render_pass2_khr as *const (),
        b"vkCreateGraphicsPipelines" => create_graphics_pipelines as *const (),
        b"vkCreateComputePipelines" => create_compute_pipelines as *const (),
        b"vkDestroyShaderModule" => destroy_shader_module as *const (),
        b"vkDestroySampler" => destroy_sampler as *const (),
        b"vkDestroyDescriptorSetLayout" => destroy_set_layout as *const (),
        b"vkDestroyPipelineLayout" => destroy_pipeline_layout as *const (),
        b"vkDestroyRenderPass" => destroy_render_pass as *const (),
        _ => return None,
    };
    Some(unsafe { core::mem::transmute::<*const (), unsafe extern "system" fn()>(own) })
}

// Looks up an instance call, this layer's own when it takes it and the next layer has it.
unsafe extern "system" fn instance_proc(instance: vk::Instance, name: *const c_char) -> vk::PFN_vkVoidFunction {
    if name.is_null() {
        return None;
    }
    let wanted = CStr::from_ptr(name);
    let global = matches!(wanted.to_bytes(), b"vkCreateInstance" | b"vkGetInstanceProcAddr");
    if instance == vk::Instance::null() {
        return hook(wanted).filter(|_| global);
    }
    let link = instance_link(dispatch(instance.as_raw()), false)?;
    let next = (link.next)(instance, name);
    match hook(wanted) {
        Some(own) if next.is_some() || global => Some(own),
        _ => next,
    }
}

// Looks up a device call, this layer's own when it takes it and the device has it.
unsafe extern "system" fn device_proc(device: vk::Device, name: *const c_char) -> vk::PFN_vkVoidFunction {
    if name.is_null() {
        return None;
    }
    let next = (device_link(device)?.next)(device, name)?;
    Some(hook(CStr::from_ptr(name)).unwrap_or(next))
}

// Looks up the next layer's version of a device call, typed as the caller asks.
unsafe fn next_call<F: Copy>(lookup: vk::PFN_vkGetDeviceProcAddr, device: vk::Device, name: &CStr) -> Option<F> {
    let found = lookup(device, name.as_ptr())?;
    Some(core::mem::transmute_copy(&found))
}

// Reads the app's names and API version from the instance's create info.
unsafe fn app_of(info: &vk::InstanceCreateInfo) -> App {
    match info.p_application_info.as_ref() {
        Some(app) => App {
            api_version: app.api_version,
            name: text(app.p_application_name).unwrap_or_default(),
            version: app.application_version,
            engine: text(app.p_engine_name).unwrap_or_default(),
            engine_version: app.engine_version,
        },
        None => App { api_version: 0, name: String::new(), version: 0, engine: String::new(), engine_version: 0 },
    }
}

// Creates the instance through the next layer, keeps its lookup and starts waiting for the session.
unsafe extern "system" fn create_instance(
    info: *const vk::InstanceCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::Instance,
) -> vk::Result {
    let failed = vk::Result::ERROR_INITIALIZATION_FAILED;
    let Some(link) = info.as_ref().and_then(|info| link_info::<InstanceChain>(info.p_next, LOADER_INSTANCE)) else {
        return failed;
    };
    let layer = (*link).layer_info;
    let next = (*layer).next_get_instance_proc_addr;
    (*link).layer_info = (*layer).next;
    let Some(create) = next(vk::Instance::null(), c"vkCreateInstance".as_ptr()) else {
        return failed;
    };
    let create: vk::PFN_vkCreateInstance = core::mem::transmute(create);
    let result = create(info, allocator, out);
    if result != vk::Result::SUCCESS || out.is_null() {
        return result;
    }
    let instance = *out;
    let kept = Arc::new(InstanceLink { instance, next, app: app_of(&*info) });
    let mut links = held(&INSTANCES);
    let key = dispatch(instance.as_raw());
    links.retain(|(at, _)| *at != key);
    links.push((key, kept));
    drop(links);
    ARMING.call_once(start_arming);
    result
}


// Creates the device through the next layer, notes what it turned on and keeps its calls.
unsafe extern "system" fn create_device(
    physical: vk::PhysicalDevice,
    info: *const vk::DeviceCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::Device,
) -> vk::Result {
    let failed = vk::Result::ERROR_INITIALIZATION_FAILED;
    let Some(link) = info.as_ref().and_then(|info| link_info::<DeviceChain>(info.p_next, LOADER_DEVICE)) else {
        return failed;
    };
    let layer = (*link).layer_info;
    let (instance_lookup, device_lookup) = ((*layer).next_get_instance_proc_addr, (*layer).next_get_device_proc_addr);
    (*link).layer_info = (*layer).next;
    let owner = instance_link(dispatch(physical.as_raw()), true);
    let instance = owner.as_ref().map_or(vk::Instance::null(), |owner| owner.instance);
    let Some(create) = instance_lookup(instance, c"vkCreateDevice".as_ptr()) else {
        return failed;
    };
    let create: vk::PFN_vkCreateDevice = core::mem::transmute(create);
    let result = create(physical, info, allocator, out);
    if result != vk::Result::SUCCESS || out.is_null() {
        return result;
    }
    let device = *out;
    let calls = Calls {
        shader_module: next_call(device_lookup, device, c"vkCreateShaderModule"),
        sampler: next_call(device_lookup, device, c"vkCreateSampler"),
        set_layout: next_call(device_lookup, device, c"vkCreateDescriptorSetLayout"),
        pipeline_layout: next_call(device_lookup, device, c"vkCreatePipelineLayout"),
        render_pass: next_call(device_lookup, device, c"vkCreateRenderPass"),
        render_pass2: next_call(device_lookup, device, c"vkCreateRenderPass2"),
        render_pass2_khr: next_call(device_lookup, device, c"vkCreateRenderPass2KHR"),
        graphics: next_call(device_lookup, device, c"vkCreateGraphicsPipelines"),
        compute: next_call(device_lookup, device, c"vkCreateComputePipelines"),
        destroy_shader_module: next_call(device_lookup, device, c"vkDestroyShaderModule"),
        destroy_sampler: next_call(device_lookup, device, c"vkDestroySampler"),
        destroy_set_layout: next_call(device_lookup, device, c"vkDestroyDescriptorSetLayout"),
        destroy_pipeline_layout: next_call(device_lookup, device, c"vkDestroyPipelineLayout"),
        destroy_render_pass: next_call(device_lookup, device, c"vkDestroyRenderPass"),
    };
    let record = owner.map_or_else(Vec::new, |owner| device_record(&owner.app, &*info).encode());
    let link = Arc::new(DeviceLink { next: device_lookup, key: OnceLock::new(), record, calls });
    let _ = link.key();
    let mut links = DEVICES.write().unwrap_or_else(|poisoned| poisoned.into_inner());
    let at = dispatch(device.as_raw());
    links.retain(|(key, _)| *key != at);
    links.push((at, link));
    result
}

// Reads a feature structure's switches as zero or one, never past its known length.
unsafe fn switches(first: *const u32, count: usize) -> Vec<u32> {
    slice(first, count).iter().map(|on| u32::from(*on != 0)).collect()
}

// Builds the device record: the app's names, its API version, the extensions and the features it turned on.
unsafe fn device_record(app: &App, info: &vk::DeviceCreateInfo) -> records::Device {
    let names = slice(info.pp_enabled_extension_names, info.enabled_extension_count as usize);
    let mut extensions: Vec<String> = names.iter().filter_map(|name| text(*name)).collect();
    extensions.sort();
    extensions.dedup();
    let features_2 = vk::StructureType::PHYSICAL_DEVICE_FEATURES_2;
    let mut features = Vec::new();
    if !info.p_enabled_features.is_null() {
        let first = info.p_enabled_features as *const u32;
        features.push(Feature { kind: features_2.as_raw() as u32, words: switches(first, FEATURES_2_WORDS) });
    }
    for (kind, at) in chain(info.p_next) {
        let count = match kind {
            _ if kind == features_2 => Some(FEATURES_2_WORDS),
            _ => FEATURES.iter().find(|(known, _)| *known == kind).map(|(_, count)| *count),
        };
        if let Some(count) = count {
            let first = (at as *const u8).add(16) as *const u32;
            features.push(Feature { kind: kind.as_raw() as u32, words: switches(first, count) });
        }
    }
    features.sort_by_key(|feature| feature.kind);
    features.dedup_by_key(|feature| feature.kind);
    records::Device {
        api_version: app.api_version,
        app: app.name.clone(),
        app_version: app.version,
        engine: app.engine.clone(),
        engine_version: app.engine_version,
        extensions,
        features,
    }
}

// ------------ Objects A Pipeline Names ------------
// Shader modules become SPIR-V blobs; samplers and set layouts are kept whole until a pipeline layout holds them;
// layouts and render passes become blobs. A structure chained in that this layer doesn't know marks the object.

// Creates a shader module and keeps its SPIR-V for the recording.
unsafe extern "system" fn create_shader_module(
    device: vk::Device,
    info: *const vk::ShaderModuleCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::ShaderModule,
) -> vk::Result {
    let Some(next) = device_link(device).and_then(|link| link.calls.shader_module) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let result = next(device, info, allocator, out);
    if result == vk::Result::SUCCESS && !writer::stopped() {
        if let (Some(info), Some(module)) = (info.as_ref(), out.as_ref()) {
            let code = slice(info.p_code as *const u8, info.code_size);
            let at = (dispatch(device.as_raw()), module.as_raw());
            match writer::submit_spirv(code) {
                Ok(key) => drop(held(&OBJECTS).modules.insert(at, key)),
                Err(_) => held(&OBJECTS).erase(Kind::Module, at),
            }
        }
    }
    result
}

// Reads a sampler's settings, or none when it chains in a structure this layer doesn't know.
unsafe fn sampler(info: &vk::SamplerCreateInfo) -> Option<Sampler> {
    let mut reduction = NO_REDUCTION;
    for (kind, at) in chain(info.p_next) {
        match kind {
            vk::StructureType::SAMPLER_REDUCTION_MODE_CREATE_INFO => {
                reduction = (*(at as *const vk::SamplerReductionModeCreateInfo)).reduction_mode.as_raw() as u32;
            }
            _ => return None,
        }
    }
    Some([
        info.flags.as_raw(),
        info.mag_filter.as_raw() as u32,
        info.min_filter.as_raw() as u32,
        info.mipmap_mode.as_raw() as u32,
        info.address_mode_u.as_raw() as u32,
        info.address_mode_v.as_raw() as u32,
        info.address_mode_w.as_raw() as u32,
        info.mip_lod_bias.to_bits(),
        info.anisotropy_enable,
        info.max_anisotropy.to_bits(),
        info.compare_enable,
        info.compare_op.as_raw() as u32,
        info.min_lod.to_bits(),
        info.max_lod.to_bits(),
        info.border_color.as_raw() as u32,
        info.unnormalized_coordinates,
        reduction,
    ])
}

// Creates a sampler and keeps its settings for the set layouts that hold it.
unsafe extern "system" fn create_sampler(
    device: vk::Device,
    info: *const vk::SamplerCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::Sampler,
) -> vk::Result {
    let Some(next) = device_link(device).and_then(|link| link.calls.sampler) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let result = next(device, info, allocator, out);
    if result == vk::Result::SUCCESS && !writer::stopped() {
        if let (Some(info), Some(made)) = (info.as_ref(), out.as_ref()) {
            held(&OBJECTS).samplers.insert((dispatch(device.as_raw()), made.as_raw()), sampler(info));
        }
    }
    result
}

// Reads a set layout with its immutable samplers, or none when any part of it can't be saved.
unsafe fn set_layout(at: usize, objects: &Objects, info: &vk::DescriptorSetLayoutCreateInfo) -> Option<SetLayout> {
    let mut binding_flags: &[vk::DescriptorBindingFlags] = &[];
    for (kind, next) in chain(info.p_next) {
        match kind {
            vk::StructureType::DESCRIPTOR_SET_LAYOUT_BINDING_FLAGS_CREATE_INFO => {
                let flags = &*(next as *const vk::DescriptorSetLayoutBindingFlagsCreateInfo);
                binding_flags = slice(flags.p_binding_flags, flags.binding_count as usize);
            }
            _ => return None,
        }
    }
    let given = slice(info.p_bindings, info.binding_count as usize);
    if given.len() > MAX_COUNT || (!binding_flags.is_empty() && binding_flags.len() != given.len()) {
        return None;
    }
    let mut bindings = Vec::with_capacity(given.len());
    for (index, binding) in given.iter().enumerate() {
        let kind = binding.descriptor_type;
        let immutable = matches!(kind, vk::DescriptorType::SAMPLER | vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            && !binding.p_immutable_samplers.is_null();
        let samplers = match immutable {
            true if binding.descriptor_count as usize > MAX_COUNT => return None,
            true => slice(binding.p_immutable_samplers, binding.descriptor_count as usize)
                .iter()
                .map(|handle| objects.samplers.get(&(at, handle.as_raw())).copied().flatten())
                .collect::<Option<Vec<_>>>()?,
            false => Vec::new(),
        };
        bindings.push(Binding {
            binding: binding.binding,
            kind: kind.as_raw() as u32,
            count: binding.descriptor_count,
            stages: binding.stage_flags.as_raw(),
            flags: binding_flags.get(index).map_or(0, |flags| flags.as_raw()),
            samplers,
        });
    }
    Some(SetLayout { flags: info.flags.as_raw(), bindings })
}

// Creates a descriptor set layout and keeps it for the pipeline layouts that hold it.
unsafe extern "system" fn create_set_layout(
    device: vk::Device,
    info: *const vk::DescriptorSetLayoutCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::DescriptorSetLayout,
) -> vk::Result {
    let Some(next) = device_link(device).and_then(|link| link.calls.set_layout) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let result = next(device, info, allocator, out);
    if result == vk::Result::SUCCESS && !writer::stopped() {
        if let (Some(info), Some(made)) = (info.as_ref(), out.as_ref()) {
            let at = dispatch(device.as_raw());
            let mut objects = held(&OBJECTS);
            let layout = set_layout(at, &objects, info);
            objects.sets.insert((at, made.as_raw()), layout);
        }
    }
    result
}

// Reads a pipeline layout with its set layouts whole, or none when any of them can't be saved.
unsafe fn pipeline_layout(at: usize, objects: &Objects, info: &vk::PipelineLayoutCreateInfo) -> Option<PipelineLayout> {
    if !info.p_next.is_null() || info.set_layout_count > 64 || info.push_constant_range_count as usize > MAX_COUNT {
        return None;
    }
    let sets = slice(info.p_set_layouts, info.set_layout_count as usize)
        .iter()
        .map(|set| objects.sets.get(&(at, set.as_raw())).cloned().flatten())
        .collect::<Option<Vec<_>>>()?;
    let push = slice(info.p_push_constant_ranges, info.push_constant_range_count as usize)
        .iter()
        .map(|range| [range.stage_flags.as_raw(), range.offset, range.size])
        .collect();
    Some(PipelineLayout { flags: info.flags.as_raw(), sets, push })
}

// Creates a pipeline layout and saves it as a blob for the pipelines that use it.
unsafe extern "system" fn create_pipeline_layout(
    device: vk::Device,
    info: *const vk::PipelineLayoutCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::PipelineLayout,
) -> vk::Result {
    let Some(next) = device_link(device).and_then(|link| link.calls.pipeline_layout) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let result = next(device, info, allocator, out);
    if result == vk::Result::SUCCESS && !writer::stopped() {
        if let (Some(info), Some(made)) = (info.as_ref(), out.as_ref()) {
            let at = dispatch(device.as_raw());
            let layout = pipeline_layout(at, &held(&OBJECTS), info);
            let key = layout.and_then(|layout| writer::submit_blob(&layout.encode()).ok());
            held(&OBJECTS).layouts.insert((at, made.as_raw()), key);
        }
    }
    result
}

// Notes for each subpass whether it uses a color and a depth attachment, which says which states a pipeline has.
fn subpass_uses(pass: &RenderPass) -> Vec<(bool, bool)> {
    let used = |reference: &Reference| reference[0] != vk::ATTACHMENT_UNUSED;
    pass.subpasses.iter().map(|s| (s.colors.iter().any(used), s.depth.as_ref().is_some_and(used))).collect()
}

// Reads a first-form render pass into the second form, or none when it chains in anything.
unsafe fn render_pass(info: &vk::RenderPassCreateInfo) -> Option<RenderPass> {
    if !info.p_next.is_null() {
        return None;
    }
    let reference = |r: &vk::AttachmentReference| [r.attachment, r.layout.as_raw() as u32, 0];
    let references = |items: *const vk::AttachmentReference, count: u32| -> Vec<Reference> {
        slice(items, count as usize).iter().map(reference).collect()
    };
    let attachments = slice(info.p_attachments, info.attachment_count as usize).iter().map(|a| {
        [
            a.flags.as_raw(),
            a.format.as_raw() as u32,
            a.samples.as_raw(),
            a.load_op.as_raw() as u32,
            a.store_op.as_raw() as u32,
            a.stencil_load_op.as_raw() as u32,
            a.stencil_store_op.as_raw() as u32,
            a.initial_layout.as_raw() as u32,
            a.final_layout.as_raw() as u32,
        ]
    });
    let subpasses = slice(info.p_subpasses, info.subpass_count as usize).iter().map(|s| Subpass {
        flags: s.flags.as_raw(),
        bind_point: s.pipeline_bind_point.as_raw() as u32,
        view_mask: 0,
        inputs: references(s.p_input_attachments, s.input_attachment_count),
        colors: references(s.p_color_attachments, s.color_attachment_count),
        resolves: match s.p_resolve_attachments.is_null() {
            true => Vec::new(),
            false => references(s.p_resolve_attachments, s.color_attachment_count),
        },
        depth: s.p_depth_stencil_attachment.as_ref().map(reference),
        preserve: slice(s.p_preserve_attachments, s.preserve_attachment_count as usize).to_vec(),
    });
    let dependencies = slice(info.p_dependencies, info.dependency_count as usize).iter().map(|d| {
        [
            d.src_subpass,
            d.dst_subpass,
            d.src_stage_mask.as_raw(),
            d.dst_stage_mask.as_raw(),
            d.src_access_mask.as_raw(),
            d.dst_access_mask.as_raw(),
            d.dependency_flags.as_raw(),
            0,
        ]
    });
    Some(RenderPass {
        version: 1,
        flags: info.flags.as_raw(),
        attachments: attachments.collect(),
        subpasses: subpasses.collect(),
        dependencies: dependencies.collect(),
        correlated: Vec::new(),
    })
}

// Reads a second-form render pass, or none when it or any part of it chains in anything.
unsafe fn render_pass2(info: &vk::RenderPassCreateInfo2) -> Option<RenderPass> {
    if !info.p_next.is_null() {
        return None;
    }
    let reference = |r: &vk::AttachmentReference2| {
        r.p_next.is_null().then_some([r.attachment, r.layout.as_raw() as u32, r.aspect_mask.as_raw()])
    };
    let references = |items: *const vk::AttachmentReference2, count: u32| -> Option<Vec<Reference>> {
        slice(items, count as usize).iter().map(reference).collect()
    };
    let mut attachments = Vec::new();
    for a in slice(info.p_attachments, info.attachment_count as usize) {
        if !a.p_next.is_null() {
            return None;
        }
        attachments.push([
            a.flags.as_raw(),
            a.format.as_raw() as u32,
            a.samples.as_raw(),
            a.load_op.as_raw() as u32,
            a.store_op.as_raw() as u32,
            a.stencil_load_op.as_raw() as u32,
            a.stencil_store_op.as_raw() as u32,
            a.initial_layout.as_raw() as u32,
            a.final_layout.as_raw() as u32,
        ]);
    }
    let mut subpasses = Vec::new();
    for s in slice(info.p_subpasses, info.subpass_count as usize) {
        if !s.p_next.is_null() {
            return None;
        }
        subpasses.push(Subpass {
            flags: s.flags.as_raw(),
            bind_point: s.pipeline_bind_point.as_raw() as u32,
            view_mask: s.view_mask,
            inputs: references(s.p_input_attachments, s.input_attachment_count)?,
            colors: references(s.p_color_attachments, s.color_attachment_count)?,
            resolves: match s.p_resolve_attachments.is_null() {
                true => Vec::new(),
                false => references(s.p_resolve_attachments, s.color_attachment_count)?,
            },
            depth: match s.p_depth_stencil_attachment.as_ref() {
                Some(depth) => Some(reference(depth)?),
                None => None,
            },
            preserve: slice(s.p_preserve_attachments, s.preserve_attachment_count as usize).to_vec(),
        });
    }
    let mut dependencies = Vec::new();
    for d in slice(info.p_dependencies, info.dependency_count as usize) {
        if !d.p_next.is_null() {
            return None;
        }
        dependencies.push([
            d.src_subpass,
            d.dst_subpass,
            d.src_stage_mask.as_raw(),
            d.dst_stage_mask.as_raw(),
            d.src_access_mask.as_raw(),
            d.dst_access_mask.as_raw(),
            d.dependency_flags.as_raw(),
            d.view_offset as u32,
        ]);
    }
    let correlated = slice(info.p_correlated_view_masks, info.correlated_view_mask_count as usize).to_vec();
    Some(RenderPass { version: 2, flags: info.flags.as_raw(), attachments, subpasses, dependencies, correlated })
}

// Saves a render pass as a blob, with what each subpass uses, under its handle.
fn keep_pass(device: vk::Device, made: vk::RenderPass, pass: Option<RenderPass>) {
    let too_big = |pass: &RenderPass| pass.attachments.len() > MAX_COUNT || pass.subpasses.len() > MAX_COUNT;
    let pass = pass.filter(|pass| !too_big(pass));
    let kept = pass.and_then(|pass| {
        let key = writer::submit_blob(&pass.encode()).ok()?;
        Some(Pass { key, subpasses: subpass_uses(&pass) })
    });
    let at = unsafe { dispatch(device.as_raw()) };
    held(&OBJECTS).passes.insert((at, made.as_raw()), kept);
}

// Creates a first-form render pass and saves it for the pipelines made against it.
unsafe extern "system" fn create_render_pass(
    device: vk::Device,
    info: *const vk::RenderPassCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::RenderPass,
) -> vk::Result {
    let Some(next) = device_link(device).and_then(|link| link.calls.render_pass) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let result = next(device, info, allocator, out);
    if result == vk::Result::SUCCESS && !writer::stopped() {
        if let (Some(info), Some(made)) = (info.as_ref(), out.as_ref()) {
            keep_pass(device, *made, render_pass(info));
        }
    }
    result
}

// Creates a second-form render pass through the given next call and saves it.
unsafe fn render_pass2_through(
    next: Option<vk::PFN_vkCreateRenderPass2>,
    device: vk::Device,
    info: *const vk::RenderPassCreateInfo2,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::RenderPass,
) -> vk::Result {
    let Some(next) = next else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let result = next(device, info, allocator, out);
    if result == vk::Result::SUCCESS && !writer::stopped() {
        if let (Some(info), Some(made)) = (info.as_ref(), out.as_ref()) {
            keep_pass(device, *made, render_pass2(info));
        }
    }
    result
}

// Creates a second-form render pass through the core call and saves it.
unsafe extern "system" fn create_render_pass2(
    device: vk::Device,
    info: *const vk::RenderPassCreateInfo2,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::RenderPass,
) -> vk::Result {
    let next = device_link(device).and_then(|link| link.calls.render_pass2);
    render_pass2_through(next, device, info, allocator, out)
}

// Creates a second-form render pass through the extension call and saves it.
unsafe extern "system" fn create_render_pass2_khr(
    device: vk::Device,
    info: *const vk::RenderPassCreateInfo2,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::RenderPass,
) -> vk::Result {
    let next = device_link(device).and_then(|link| link.calls.render_pass2_khr);
    render_pass2_through(next, device, info, allocator, out)
}

// ------------ Destroyed Objects ------------
// What was noted for an object goes before the next layer frees its handle, since the driver may give that handle to
// the next object made. Each call still reaches the next layer unchanged.

// Erases what was noted for the object, when it is a real handle.
fn forget(device: vk::Device, kind: Kind, handle: u64) {
    if handle != 0 {
        let at = unsafe { dispatch(device.as_raw()) };
        held(&OBJECTS).erase(kind, (at, handle));
    }
}

// Forgets a shader module's SPIR-V, then destroys it through the next layer.
unsafe extern "system" fn destroy_shader_module(
    device: vk::Device,
    module: vk::ShaderModule,
    allocator: *const vk::AllocationCallbacks,
) {
    forget(device, Kind::Module, module.as_raw());
    if let Some(next) = device_link(device).and_then(|link| link.calls.destroy_shader_module) {
        next(device, module, allocator);
    }
}

// Forgets a sampler's settings, then destroys it through the next layer.
unsafe extern "system" fn destroy_sampler(
    device: vk::Device,
    sampler: vk::Sampler,
    allocator: *const vk::AllocationCallbacks,
) {
    forget(device, Kind::Sampler, sampler.as_raw());
    if let Some(next) = device_link(device).and_then(|link| link.calls.destroy_sampler) {
        next(device, sampler, allocator);
    }
}

// Forgets a descriptor set layout, then destroys it through the next layer.
unsafe extern "system" fn destroy_set_layout(
    device: vk::Device,
    layout: vk::DescriptorSetLayout,
    allocator: *const vk::AllocationCallbacks,
) {
    forget(device, Kind::Set, layout.as_raw());
    if let Some(next) = device_link(device).and_then(|link| link.calls.destroy_set_layout) {
        next(device, layout, allocator);
    }
}

// Forgets a pipeline layout's key, then destroys it through the next layer.
unsafe extern "system" fn destroy_pipeline_layout(
    device: vk::Device,
    layout: vk::PipelineLayout,
    allocator: *const vk::AllocationCallbacks,
) {
    forget(device, Kind::Layout, layout.as_raw());
    if let Some(next) = device_link(device).and_then(|link| link.calls.destroy_pipeline_layout) {
        next(device, layout, allocator);
    }
}

// Forgets a render pass, then destroys it through the next layer.
unsafe extern "system" fn destroy_render_pass(
    device: vk::Device,
    pass: vk::RenderPass,
    allocator: *const vk::AllocationCallbacks,
) {
    forget(device, Kind::Pass, pass.as_raw());
    if let Some(next) = device_link(device).and_then(|link| link.calls.destroy_render_pass) {
        next(device, pass, allocator);
    }
}

// ------------ Pipelines ------------
// Each pipeline the driver made is read after the call returns. A state block is read only where the Vulkan spec says
// the game must pass a valid one, since an ignored pointer may point anywhere.

// Turns an object lookup into its key, a missing one counting as unreadable and a refused one as unsupported.
fn known<T: Clone>(found: Option<&Option<T>>) -> Result<T, usize> {
    match found {
        None => Err(SKIP_UNREADABLE),
        Some(None) => Err(SKIP_UNSUPPORTED),
        Some(Some(value)) => Ok(value.clone()),
    }
}

// Reads one shader stage with its module's key and specialization, or why it can't be saved.
unsafe fn stage(
    at: usize,
    objects: &Objects,
    info: &vk::PipelineShaderStageCreateInfo,
) -> Result<records::Stage, usize> {
    if !info.p_next.is_null() {
        return Err(SKIP_UNSUPPORTED);
    }
    let module = *objects.modules.get(&(at, info.module.as_raw())).ok_or(SKIP_UNREADABLE)?;
    let entry = text(info.p_name).ok_or(SKIP_UNREADABLE)?;
    let (map, data) = match info.p_specialization_info.as_ref() {
        None => (Vec::new(), Vec::new()),
        Some(spec) if spec.data_size > MAX_SPEC_BYTES || spec.map_entry_count as usize > MAX_COUNT => {
            return Err(SKIP_UNSUPPORTED)
        }
        Some(spec) => (
            slice(spec.p_map_entries, spec.map_entry_count as usize)
                .iter()
                .map(|entry| [entry.constant_id, entry.offset, entry.size as u32])
                .collect(),
            slice(spec.p_data as *const u8, spec.data_size).to_vec(),
        ),
    };
    Ok(records::Stage { stage: info.stage.as_raw(), flags: info.flags.as_raw(), module, entry, map, data })
}

// Reads an optional state block through the reader, refusing one that chains in anything or sets reserved flags.
unsafe fn block<T>(
    state: *const T,
    read: impl FnOnce(&T) -> Option<Vec<u32>>,
) -> Result<Option<Vec<u32>>, usize> {
    match state.as_ref() {
        None => Ok(None),
        Some(state) => read(state).map(Some).ok_or(SKIP_UNSUPPORTED),
    }
}

// Reads the vertex input block as binding then attribute words.
unsafe fn vertex(v: &vk::PipelineVertexInputStateCreateInfo) -> Option<Vec<u32>> {
    let bindings = slice(v.p_vertex_binding_descriptions, v.vertex_binding_description_count as usize);
    let attributes = slice(v.p_vertex_attribute_descriptions, v.vertex_attribute_description_count as usize);
    if !v.p_next.is_null() || v.flags.as_raw() != 0 || bindings.len() > MAX_COUNT || attributes.len() > MAX_COUNT {
        return None;
    }
    let mut words = vec![bindings.len() as u32];
    bindings.iter().for_each(|b| words.extend([b.binding, b.stride, b.input_rate.as_raw() as u32]));
    words.push(attributes.len() as u32);
    attributes.iter().for_each(|a| words.extend([a.location, a.binding, a.format.as_raw() as u32, a.offset]));
    Some(words)
}

// Reads the viewport block, with the viewports and scissors only where they aren't dynamic.
unsafe fn viewport(v: &vk::PipelineViewportStateCreateInfo, dynamic: (bool, bool)) -> Option<Vec<u32>> {
    if !v.p_next.is_null() || v.flags.as_raw() != 0 || v.viewport_count > 16 || v.scissor_count > 16 {
        return None;
    }
    let mut words = vec![v.viewport_count, v.scissor_count];
    let viewports = (!dynamic.0).then(|| slice(v.p_viewports, v.viewport_count as usize)).filter(|s| !s.is_empty());
    words.push(u32::from(viewports.is_some()));
    for p in viewports.unwrap_or_default() {
        words.extend([p.x, p.y, p.width, p.height, p.min_depth, p.max_depth].map(f32::to_bits));
    }
    let scissors = (!dynamic.1).then(|| slice(v.p_scissors, v.scissor_count as usize)).filter(|s| !s.is_empty());
    words.push(u32::from(scissors.is_some()));
    for s in scissors.unwrap_or_default() {
        words.extend([s.offset.x as u32, s.offset.y as u32, s.extent.width, s.extent.height]);
    }
    Some(words)
}

// Reads the rasterization block.
fn raster(r: &vk::PipelineRasterizationStateCreateInfo) -> Option<Vec<u32>> {
    (r.p_next.is_null() && r.flags.as_raw() == 0).then(|| {
        vec![
            r.depth_clamp_enable,
            r.rasterizer_discard_enable,
            r.polygon_mode.as_raw() as u32,
            r.cull_mode.as_raw(),
            r.front_face.as_raw() as u32,
            r.depth_bias_enable,
            r.depth_bias_constant_factor.to_bits(),
            r.depth_bias_clamp.to_bits(),
            r.depth_bias_slope_factor.to_bits(),
            r.line_width.to_bits(),
        ]
    })
}

// Reads the multisample block with its sample mask.
unsafe fn multisample(m: &vk::PipelineMultisampleStateCreateInfo) -> Option<Vec<u32>> {
    let samples = m.rasterization_samples.as_raw();
    if !m.p_next.is_null() || m.flags.as_raw() != 0 || samples > 64 {
        return None;
    }
    let mask = slice(m.p_sample_mask, (samples as usize).div_ceil(32));
    let mut words = vec![samples, m.sample_shading_enable, m.min_sample_shading.to_bits(), m.alpha_to_coverage_enable];
    words.extend([m.alpha_to_one_enable, u32::from(!mask.is_empty())]);
    words.extend(mask);
    Some(words)
}

// Reads the depth and stencil block.
fn depth(d: &vk::PipelineDepthStencilStateCreateInfo) -> Option<Vec<u32>> {
    let face = |s: &vk::StencilOpState| {
        [
            s.fail_op.as_raw() as u32,
            s.pass_op.as_raw() as u32,
            s.depth_fail_op.as_raw() as u32,
            s.compare_op.as_raw() as u32,
            s.compare_mask,
            s.write_mask,
            s.reference,
        ]
    };
    (d.p_next.is_null() && d.flags.as_raw() == 0).then(|| {
        let mut words = vec![d.depth_test_enable, d.depth_write_enable, d.depth_compare_op.as_raw() as u32];
        words.extend([d.depth_bounds_test_enable, d.stencil_test_enable]);
        words.extend(face(&d.front));
        words.extend(face(&d.back));
        words.extend([d.min_depth_bounds.to_bits(), d.max_depth_bounds.to_bits()]);
        words
    })
}

// Reads the color blend block with each attachment's blend.
unsafe fn blend(b: &vk::PipelineColorBlendStateCreateInfo) -> Option<Vec<u32>> {
    let attachments = slice(b.p_attachments, b.attachment_count as usize);
    if !b.p_next.is_null() || b.flags.as_raw() != 0 || attachments.len() != b.attachment_count as usize {
        return None;
    }
    if attachments.len() > MAX_COUNT {
        return None;
    }
    let mut words = vec![b.logic_op_enable, b.logic_op.as_raw() as u32, attachments.len() as u32];
    for a in attachments {
        words.extend([
            a.blend_enable,
            a.src_color_blend_factor.as_raw() as u32,
            a.dst_color_blend_factor.as_raw() as u32,
            a.color_blend_op.as_raw() as u32,
            a.src_alpha_blend_factor.as_raw() as u32,
            a.dst_alpha_blend_factor.as_raw() as u32,
            a.alpha_blend_op.as_raw() as u32,
            a.color_write_mask.as_raw(),
        ]);
    }
    words.extend(b.blend_constants.map(f32::to_bits));
    Some(words)
}

// Reads the dynamic rendering formats a pipeline made without a render pass draws to.
unsafe fn rendering(r: &vk::PipelineRenderingCreateInfo) -> Option<Vec<u32>> {
    let formats = slice(r.p_color_attachment_formats, r.color_attachment_count as usize);
    if formats.len() != r.color_attachment_count as usize || formats.len() > MAX_COUNT {
        return None;
    }
    let mut words = vec![r.view_mask, formats.len() as u32];
    words.extend(formats.iter().map(|format| format.as_raw() as u32));
    words.extend([r.depth_attachment_format.as_raw() as u32, r.stencil_attachment_format.as_raw() as u32]);
    Some(words)
}

// Reads a graphics pipeline into its record, or why it can't be saved.
unsafe fn graphics(
    link: &DeviceLink,
    at: usize,
    info: &vk::GraphicsPipelineCreateInfo,
) -> Result<records::Graphics, usize> {
    let mut formats: Option<&vk::PipelineRenderingCreateInfo> = None;
    for (kind, next) in chain(info.p_next) {
        match kind {
            vk::StructureType::PIPELINE_RENDERING_CREATE_INFO => {
                formats = Some(&*(next as *const vk::PipelineRenderingCreateInfo));
            }
            vk::StructureType::PIPELINE_CREATION_FEEDBACK_CREATE_INFO => {}
            _ => return Err(SKIP_UNSUPPORTED),
        }
    }
    let given = slice(info.p_stages, info.stage_count as usize);
    let stage_bits = given.iter().fold(0, |bits, stage| bits | stage.stage.as_raw());
    let library = info.flags.as_raw() & LIBRARY_FLAG != 0;
    if library || given.is_empty() || given.len() > MAX_STAGES || stage_bits & MESH_STAGES != 0 {
        return Err(SKIP_UNSUPPORTED);
    }
    let device = link.key().ok_or(SKIP_UNREADABLE)?;
    let (stages, layout, pass) = {
        let objects = held(&OBJECTS);
        let stages = given.iter().map(|s| stage(at, &objects, s)).collect::<Result<Vec<_>, _>>()?;
        let layout = known(objects.layouts.get(&(at, info.layout.as_raw())))?;
        let pass = match info.render_pass == vk::RenderPass::null() {
            true => None,
            false => match objects.passes.get(&(at, info.render_pass.as_raw())) {
                None => return Err(SKIP_UNREADABLE),
                Some(None) => return Err(SKIP_UNSUPPORTED),
                Some(Some(pass)) => {
                    let uses = pass.subpasses.get(info.subpass as usize).copied().ok_or(SKIP_UNREADABLE)?;
                    Some((pass.key, uses))
                }
            },
        };
        (stages, layout, pass)
    };
    let dynamic = match info.p_dynamic_state.as_ref() {
        None => None,
        Some(d) if !d.p_next.is_null() || d.flags.as_raw() != 0 || d.dynamic_state_count as usize > MAX_COUNT => {
            return Err(SKIP_UNSUPPORTED)
        }
        Some(d) => Some(slice(d.p_dynamic_states, d.dynamic_state_count as usize).to_vec()),
    };
    let listed = dynamic.as_deref().unwrap_or_default();
    if listed.iter().any(|state| DYNAMIC_STATE3.contains(&state.as_raw())) {
        return Err(SKIP_UNSUPPORTED);
    }
    let has = |state: vk::DynamicState| listed.contains(&state);
    let raster_state = info.p_rasterization_state.as_ref().ok_or(SKIP_UNSUPPORTED)?;
    let discard = raster_state.rasterizer_discard_enable != 0 && !has(vk::DynamicState::RASTERIZER_DISCARD_ENABLE);
    let (render_pass, (uses_color, uses_depth)) = match pass {
        Some(pass) => pass,
        None => (
            NONE,
            formats.map_or((false, false), |f| {
                let depth = f.depth_attachment_format != vk::Format::UNDEFINED;
                (f.color_attachment_count > 0, depth || f.stencil_attachment_format != vk::Format::UNDEFINED)
            }),
        ),
    };
    let mut states: [Option<Vec<u32>>; STATES] = Default::default();
    if !has(vk::DynamicState::VERTEX_INPUT_EXT) {
        states[VERTEX] = block(info.p_vertex_input_state, |v| vertex(v))?;
    }
    states[ASSEMBLY] = block(info.p_input_assembly_state, |a| {
        let plain = a.p_next.is_null() && a.flags.as_raw() == 0;
        plain.then(|| vec![a.topology.as_raw() as u32, a.primitive_restart_enable])
    })?;
    if stage_bits & TESSELLATION_STAGES != 0 {
        states[TESSELLATION] = block(info.p_tessellation_state, |t| {
            (t.p_next.is_null() && t.flags.as_raw() == 0).then(|| vec![t.patch_control_points])
        })?;
    }
    states[RASTER] = Some(raster(raster_state).ok_or(SKIP_UNSUPPORTED)?);
    if !discard {
        let viewports = has(vk::DynamicState::VIEWPORT) || has(vk::DynamicState::VIEWPORT_WITH_COUNT);
        let scissors = has(vk::DynamicState::SCISSOR) || has(vk::DynamicState::SCISSOR_WITH_COUNT);
        states[VIEWPORT] = block(info.p_viewport_state, |v| viewport(v, (viewports, scissors)))?;
        states[MULTISAMPLE] = block(info.p_multisample_state, |m| multisample(m))?;
        if uses_depth {
            states[DEPTH] = block(info.p_depth_stencil_state, depth)?;
        }
        if uses_color {
            states[BLEND] = block(info.p_color_blend_state, |b| blend(b))?;
        }
    }
    if let Some(listed) = dynamic {
        let words = std::iter::once(listed.len() as u32).chain(listed.iter().map(|state| state.as_raw() as u32));
        states[DYNAMIC] = Some(words.collect());
    }
    if render_pass == NONE {
        states[RENDERING] = match formats {
            Some(formats) => Some(rendering(formats).ok_or(SKIP_UNSUPPORTED)?),
            None => None,
        };
    }
    let flags = info.flags.as_raw() & !DROPPED_FLAGS;
    Ok(records::Graphics { flags, device, layout, render_pass, subpass: info.subpass, stages, states })
}

// Reads a compute pipeline into its record, or why it can't be saved.
unsafe fn compute(
    link: &DeviceLink,
    at: usize,
    info: &vk::ComputePipelineCreateInfo,
) -> Result<records::Compute, usize> {
    let known_chain = chain(info.p_next)
        .iter()
        .all(|(kind, _)| *kind == vk::StructureType::PIPELINE_CREATION_FEEDBACK_CREATE_INFO);
    if !known_chain || info.flags.as_raw() & LIBRARY_FLAG != 0 {
        return Err(SKIP_UNSUPPORTED);
    }
    let device = link.key().ok_or(SKIP_UNREADABLE)?;
    let objects = held(&OBJECTS);
    let stage = stage(at, &objects, &info.stage)?;
    let layout = known(objects.layouts.get(&(at, info.layout.as_raw())))?;
    Ok(records::Compute { flags: info.flags.as_raw() & !DROPPED_FLAGS, device, layout, stage })
}

// Hands a pipeline record to the writer, counting it when it was left out and why.
fn save(made: Result<Record<'static>, usize>) {
    let record = match made {
        Ok(record) => record,
        Err(reason) => return skip(reason),
    };
    if pack::encode(&record).len() > pack::MAX_ITEM_BYTES {
        return skip(SKIP_UNSUPPORTED);
    }
    match writer::submit_item(&record, None) {
        Ok(()) | Err(Refused::Stopped) => {}
        Err(Refused::Full) => skip(SKIP_QUEUE_FULL),
        Err(Refused::Invalid) => skip(SKIP_UNREADABLE),
    }
}

// Creates graphics pipelines through the next layer and saves each one the driver made.
unsafe extern "system" fn create_graphics_pipelines(
    device: vk::Device,
    cache: vk::PipelineCache,
    count: u32,
    infos: *const vk::GraphicsPipelineCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::Pipeline,
) -> vk::Result {
    let Some(link) = device_link(device) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let Some(next) = link.calls.graphics else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let result = next(device, cache, count, infos, allocator, out);
    if !writer::stopped() {
        let at = dispatch(device.as_raw());
        for (info, made) in slice(infos, count as usize).iter().zip(slice(out, count as usize)) {
            if *made != vk::Pipeline::null() {
                save(graphics(&link, at, info).map(|pipeline| Record::VkGraphics(Box::new(pipeline))));
            }
        }
    }
    result
}

// Creates compute pipelines through the next layer and saves each one the driver made.
unsafe extern "system" fn create_compute_pipelines(
    device: vk::Device,
    cache: vk::PipelineCache,
    count: u32,
    infos: *const vk::ComputePipelineCreateInfo,
    allocator: *const vk::AllocationCallbacks,
    out: *mut vk::Pipeline,
) -> vk::Result {
    let Some(link) = device_link(device) else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let Some(next) = link.calls.compute else {
        return vk::Result::ERROR_INITIALIZATION_FAILED;
    };
    let result = next(device, cache, count, infos, allocator, out);
    if !writer::stopped() {
        let at = dispatch(device.as_raw());
        for (info, made) in slice(infos, count as usize).iter().zip(slice(out, count as usize)) {
            if *made != vk::Pipeline::null() {
                save(compute(&link, at, info).map(|pipeline| Record::VkCompute(Box::new(pipeline))));
            }
        }
    }
    result
}

// ------------ Arming ------------
// Until rec.exe passed its anti-cheat gate and published this process in the session, entries only wait in memory.
// A stop, rec.exe leaving, or no session within 10 minutes drops them and what was noted, and takes nothing more.

#[derive(Debug, PartialEq)]
enum Verdict {
    Arm,
    Wait,
    Drop,
}

// Drops every entry waiting and every object noted, and takes nothing more.
fn discard() {
    writer::discard();
    *held(&OBJECTS) = Objects::default();
}

// Decides whether to arm for this process, keep waiting, or drop what waited because rec.exe stopped or left.
fn verdict(session: &Session, pid: u32) -> Verdict {
    if !session.is_valid() {
        return Verdict::Wait;
    }
    let ours = session.game_pid.load(Ordering::Acquire) == pid && session.api.load(Ordering::Acquire) == API_VULKAN;
    if session.stop_requested() || session.vk_layer_helper.load(Ordering::Acquire) == 0 {
        if ours {
            let (waiting, stopped) = (STATUS_WAITING, STATUS_STOPPED);
            let _ = session.status.compare_exchange(waiting, stopped, Ordering::AcqRel, Ordering::Acquire);
        }
        return Verdict::Drop;
    }
    match ours && session.status.load(Ordering::Acquire) == STATUS_WAITING {
        true => Verdict::Arm,
        false => Verdict::Wait,
    }
}

// Keeps the DLL loaded and starts the thread that waits for the session, dropping everything when either fails.
fn start_arming() {
    if !unsafe { crate::pin_self() } {
        return discard();
    }
    if std::thread::Builder::new().name("peebify-vulkan-arm".into()).spawn(arm).is_err() {
        discard();
    }
}

// Names the game whose section this process reads: the one its helper pointed it at, else the one its launch named.
fn game_for(pid: u32, launched: Option<String>) -> Option<String> {
    lookup_game(pid).or_else(|| launched.filter(|game| valid_game_id(game)))
}

// Waits for rec.exe to arm the session, then starts the recording, or drops what waited once it stopped or left.
fn arm() {
    let started = Instant::now();
    let (pid, launched) = (unsafe { GetCurrentProcessId() }, std::env::var(VK_RECORD_GAME_ENV).ok());
    while started.elapsed() < ARM_WAIT {
        // rec.exe makes the section before it registers the layer, so one that can't be opened means it left.
        let Some(view) = game_for(pid, launched.clone()).and_then(|game| open_game_session(&game)) else {
            return discard();
        };
        match verdict(view.shared(), pid) {
            Verdict::Arm => {
                let view: &'static SessionView = Box::leak(Box::new(view));
                return armed(view.shared());
            }
            Verdict::Drop => return discard(),
            Verdict::Wait => drop(view),
        }
        unsafe { Sleep(ARM_POLL_MS) };
    }
    discard();
}

// Starts the writer on the armed session, hands it any device record refused before, and moves the skip counts in.
fn armed(session: &'static Session) {
    session.dll_stage.store(STAGE_MATCHED, Ordering::Release);
    session.status.store(STATUS_ATTACHED, Ordering::Release);
    let Some(path) = session.path() else {
        session.fail("The recorder was not told where to save.");
        return discard();
    };
    let path = PathBuf::from(path);
    if let Some(dir) = path.parent() {
        writer::open_log(dir);
    }
    writer::log(&format!("{DLL_LOG_MARK} in pid {} as a Vulkan layer", unsafe { GetCurrentProcessId() }));
    let saved = |saved| session.recorded.store(saved, Ordering::Relaxed);
    let failed = |message: &str| session.fail(message);
    let stopped = || session.status.store(STATUS_STOPPED, Ordering::Release);
    let limit = u64::from(session.limit_mb.load(Ordering::Relaxed)) << 20;
    let early = &session.skipped[SKIP_BEFORE_RECORDER];
    if let Err(error) = writer::start(&path, limit, &session.command, early, saved, failed, stopped) {
        session.fail(&format!("The recording could not be opened ({error})."));
        return discard();
    }
    session.dll_stage.store(STAGE_WRITER, Ordering::Release);
    let devices: Vec<Arc<DeviceLink>> = {
        let links = DEVICES.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        links.iter().map(|(_, link)| Arc::clone(link)).collect()
    };
    for link in devices {
        let _ = link.key();
    }
    for (held, count) in SKIPS.iter().zip(&session.skipped) {
        count.fetch_add(held.swap(0, Ordering::AcqRel), Ordering::Relaxed);
    }
    SESSION_SKIPS.store(core::ptr::from_ref(&session.skipped).cast_mut(), Ordering::Release);
    session.dll_stage.store(STAGE_HOOKED, Ordering::Release);
    let _ = session.status.compare_exchange(STATUS_ATTACHED, STATUS_RECORDING, Ordering::AcqRel, Ordering::Acquire);
    writer::log("recording through the Vulkan layer");
}

// ------------ Vulkan Recorder Layer Tests ------------
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_feature_table_never_reads_past_a_structure() {
        use vk::StructureType as Kind;
        let line = size_of::<vk::PhysicalDeviceLineRasterizationFeaturesKHR>();
        let sizes: [(Kind, usize); 4] = [
            (Kind::PHYSICAL_DEVICE_VULKAN_1_1_FEATURES, size_of::<vk::PhysicalDeviceVulkan11Features>()),
            (Kind::PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, size_of::<vk::PhysicalDeviceVulkan12Features>()),
            (Kind::PHYSICAL_DEVICE_VULKAN_1_3_FEATURES, size_of::<vk::PhysicalDeviceVulkan13Features>()),
            (Kind::PHYSICAL_DEVICE_LINE_RASTERIZATION_FEATURES_KHR, line),
        ];
        for (kind, size) in sizes {
            let count = FEATURES.iter().find(|(known, _)| *known == kind).map(|(_, count)| *count).unwrap();
            assert!(16 + 4 * count <= size && size - (16 + 4 * count) < 8, "{}", kind.as_raw());
        }
        assert_eq!(16 + 4 * FEATURES_2_WORDS + 4, size_of::<vk::PhysicalDeviceFeatures2>());
        let mut kinds: Vec<i32> = FEATURES.iter().map(|(kind, _)| kind.as_raw()).collect();
        kinds.sort_unstable();
        kinds.dedup();
        assert_eq!(kinds.len(), FEATURES.len(), "each structure once");
    }

    #[test]
    fn a_graphics_pipeline_reads_back_with_only_the_states_it_must_have() {
        let at = 0x5eed;
        let module = vk::ShaderModule::from_raw(11);
        let layout = vk::PipelineLayout::from_raw(12);
        {
            let mut objects = held(&OBJECTS);
            objects.modules.insert((at, 11), [1; 20]);
            objects.layouts.insert((at, 12), Some([2; 20]));
        }
        let key = OnceLock::from([3; 20]);
        let link = DeviceLink { next: unused_lookup, key, record: Vec::new(), calls: Calls::default() };
        let stages = [
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(module)
                .name(c"main"),
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::FRAGMENT)
                .module(module)
                .name(c"main"),
        ];
        let raster = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0);
        let blend = vk::PipelineColorBlendStateCreateInfo::default();
        let color = [vk::Format::B8G8R8A8_UNORM];
        let mut formats = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&color);
        let dynamic = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic);
        let viewport = vk::PipelineViewportStateCreateInfo::default().viewport_count(1).scissor_count(1);
        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .rasterization_state(&raster)
            .viewport_state(&viewport)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(layout)
            .flags(vk::PipelineCreateFlags::DERIVATIVE)
            .push_next(&mut formats);
        let record = unsafe { graphics(&link, at, &info) }.expect("saved");
        assert_eq!((record.device, record.layout, record.render_pass), ([3; 20], [2; 20], NONE));
        assert_eq!(record.flags, 0, "a derivative needs a base the replay won't have");
        assert_eq!(record.states[VIEWPORT], Some(vec![1, 1, 0, 0]), "dynamic viewports aren't read");
        assert_eq!(record.states[RENDERING], Some(vec![0, 1, 44, 0, 0]));
        assert_eq!(record.states[BLEND], Some(vec![0, 0, 0, 0, 0, 0, 0]));
        assert_eq!(record.states[DEPTH], None, "no depth attachment, so its pointer isn't read");
        assert!(records::Graphics::decode(&record.encode()).is_some());

        let mut unknown = vk::PipelineCreationFeedbackCreateInfo::default();
        let fed = info.push_next(&mut unknown);
        assert!(unsafe { graphics(&link, at, &fed) }.is_ok(), "creation feedback is dropped");
        let mut library = vk::PipelineLibraryCreateInfoKHR::default();
        let linked = vk::GraphicsPipelineCreateInfo { p_next: core::ptr::null(), ..info }.push_next(&mut library);
        assert_eq!(unsafe { graphics(&link, at, &linked) }.err(), Some(SKIP_UNSUPPORTED));
        let missing = vk::GraphicsPipelineCreateInfo { layout: vk::PipelineLayout::from_raw(99), ..info };
        assert_eq!(unsafe { graphics(&link, at, &missing) }.err(), Some(SKIP_UNREADABLE));
    }

    unsafe extern "system" fn unused_lookup(_: vk::Device, _: *const c_char) -> vk::PFN_vkVoidFunction {
        None
    }

    static DESTROYED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

    unsafe extern "system" fn next_destroy(_: vk::Device, module: vk::ShaderModule, _: *const vk::AllocationCallbacks) {
        DESTROYED.store(module.as_raw(), Ordering::SeqCst);
    }

    #[test]
    fn a_destroyed_object_is_forgotten_before_the_call_reaches_the_next_layer_unchanged() {
        let at: Box<usize> = Box::new(0xd00d);
        let device = vk::Device::from_raw(core::ptr::from_ref::<usize>(&at) as u64);
        let calls = Calls { destroy_shader_module: Some(next_destroy), ..Calls::default() };
        let link = DeviceLink { next: unused_lookup, key: OnceLock::new(), record: Vec::new(), calls };
        DEVICES.write().unwrap().push((0xd00d, Arc::new(link)));
        {
            let mut objects = held(&OBJECTS);
            objects.modules.insert((0xd00d, 21), [4; 20]);
            objects.modules.insert((0xd00d, 22), [5; 20]);
            objects.layouts.insert((0xd00d, 21), Some([6; 20]));
        }
        unsafe { destroy_shader_module(device, vk::ShaderModule::from_raw(21), core::ptr::null()) };
        assert_eq!(DESTROYED.load(Ordering::SeqCst), 21, "the game's call is passed on with its handle");
        {
            let objects = held(&OBJECTS);
            assert!(!objects.modules.contains_key(&(0xd00d, 21)), "a recycled handle can't name the old SPIR-V");
            assert!(objects.modules.contains_key(&(0xd00d, 22)));
            assert!(objects.layouts.contains_key(&(0xd00d, 21)), "only the kind destroyed");
        }
        unsafe { destroy_pipeline_layout(device, vk::PipelineLayout::from_raw(21), core::ptr::null()) };
        assert!(!held(&OBJECTS).layouts.contains_key(&(0xd00d, 21)), "a call the device lacks still forgets");
        DEVICES.write().unwrap().retain(|(key, _)| *key != 0xd00d);
        held(&OBJECTS).erase(Kind::Module, (0xd00d, 22));
    }

    #[test]
    fn each_kind_of_object_is_erased_only_from_its_own_table() {
        let mut objects = Objects::default();
        let at = (1, 2);
        objects.modules.insert(at, [1; 20]);
        objects.samplers.insert(at, None);
        objects.sets.insert(at, None);
        objects.layouts.insert(at, None);
        objects.passes.insert(at, None);
        let sizes = |o: &Objects| [o.modules.len(), o.samplers.len(), o.sets.len(), o.layouts.len(), o.passes.len()];
        objects.erase(Kind::Sampler, at);
        assert_eq!(sizes(&objects), [1, 0, 1, 1, 1]);
        objects.erase(Kind::Set, (1, 3));
        assert_eq!(sizes(&objects), [1, 0, 1, 1, 1], "another handle stays");
        for kind in [Kind::Module, Kind::Set, Kind::Layout, Kind::Pass] {
            objects.erase(kind, at);
        }
        assert_eq!(sizes(&objects), [0; 5]);
    }

    fn section() -> Box<Session> {
        let session: Box<Session> = Box::new(unsafe { core::mem::zeroed() });
        session.initialize();
        session
    }

    #[test]
    fn the_layer_arms_only_for_its_own_published_process_and_drops_on_a_stop_or_a_helper_gone() {
        let session = section();
        assert_eq!(verdict(&session, 42), Verdict::Drop, "no helper holds the layer");
        session.vk_layer_helper.store(7, Ordering::Release);
        session.status.store(STATUS_WAITING, Ordering::Release);
        assert_eq!(verdict(&session, 42), Verdict::Wait, "not published yet");
        session.begin_attempt(API_VULKAN, 0, false, false);
        assert!(session.publish(41, 1, "C:\\data\\recording.pack"));
        assert_eq!(verdict(&session, 42), Verdict::Wait, "another process of the game");
        assert!(session.publish(42, 1, "C:\\data\\recording.pack"));
        assert_eq!(verdict(&session, 42), Verdict::Arm);
        session.api.store(peebify_helpers::shaders::session::API_D3D12, Ordering::Release);
        assert_eq!(verdict(&session, 42), Verdict::Wait, "published for Direct3D");
        session.api.store(API_VULKAN, Ordering::Release);

        session.request_stop();
        assert_eq!(verdict(&session, 41), Verdict::Drop, "a stop reaches a layer in any process");
        assert_eq!(session.status.load(Ordering::Acquire), STATUS_WAITING, "another process leaves the status");
        assert_eq!(verdict(&session, 42), Verdict::Drop);
        assert_eq!(session.status.load(Ordering::Acquire), STATUS_STOPPED);

        let refused = section();
        refused.vk_layer_helper.store(7, Ordering::Release);
        refused.begin_attempt(API_VULKAN, 0, false, false);
        assert!(refused.publish(42, 1, "C:\\data\\recording.pack"));
        refused.request_stop();
        refused.fail("Anti-cheat files appeared in the game's folder, so the recorder stays out.");
        assert_eq!(verdict(&refused, 42), Verdict::Drop);
        let failed = peebify_helpers::shaders::session::STATUS_FAILED;
        assert_eq!(refused.status.load(Ordering::Acquire), failed, "the helper's refusal stays the outcome");

        let left = section();
        left.begin_attempt(API_VULKAN, 0, false, false);
        assert!(left.publish(42, 1, "C:\\data\\recording.pack"));
        assert_eq!(verdict(&left, 42), Verdict::Drop, "the helper left and took the registration with it");
        assert_eq!(verdict(&Box::new(unsafe { core::mem::zeroed::<Session>() }), 42), Verdict::Wait, "not set up yet");
    }

    #[test]
    fn the_layer_reads_the_section_its_helper_pointed_it_at_before_the_one_its_launch_named() {
        use peebify_helpers::shaders::session::{lookup_name, LookupView};
        let pid = unsafe { GetCurrentProcessId() };
        assert_eq!(game_for(pid, Some("endfield".into())).as_deref(), Some("endfield"), "no helper pointed it yet");
        assert_eq!(game_for(pid, Some("a/b".into())), None, "a name that can't be a game's");
        assert_eq!(game_for(pid, None), None);
        let lookup = LookupView::create_for_user_named(&lookup_name(pid)).unwrap();
        assert!(lookup.shared().point_at("endfield-cn"));
        assert_eq!(game_for(pid, Some("endfield".into())).as_deref(), Some("endfield-cn"));
        drop(lookup);
        assert_eq!(game_for(pid, None), None);
    }

    #[test]
    fn a_device_record_refused_before_arming_is_handed_over_again_and_kept_once_taken() {
        let link = |key: OnceLock<Key>, record: Vec<u8>| DeviceLink {
            next: unused_lookup,
            key,
            record,
            calls: Calls::default(),
        };
        assert_eq!(link(OnceLock::new(), Vec::new()).key(), None, "a device whose instance wasn't seen has no record");
        let taken = link(OnceLock::from([9; 20]), vec![1]);
        assert_eq!(taken.key(), Some([9; 20]), "a taken record isn't handed over twice");
    }

    #[test]
    fn set_layouts_keep_their_immutable_samplers_and_refuse_an_unknown_one() {
        let at = 0xfeed;
        let known_sampler = vk::SamplerCreateInfo::default().max_lod(4.0);
        let words = unsafe { sampler(&known_sampler) }.expect("a plain sampler");
        assert_eq!((words[13], words[16]), (4.0f32.to_bits(), NO_REDUCTION));
        let mut objects = Objects::default();
        objects.samplers.insert((at, 5), Some(words));
        objects.samplers.insert((at, 6), None);
        let good = [vk::Sampler::from_raw(5)];
        let bad = [vk::Sampler::from_raw(6)];
        fn binding(samplers: &[vk::Sampler]) -> vk::DescriptorSetLayoutBinding<'_> {
            vk::DescriptorSetLayoutBinding::default()
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT)
                .immutable_samplers(samplers)
        }
        let bindings = [binding(&good)];
        let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        let layout = unsafe { set_layout(at, &objects, &info) }.expect("saved");
        assert_eq!(layout.bindings[0].samplers, vec![words]);
        let bindings = [binding(&bad)];
        let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
        assert!(unsafe { set_layout(at, &objects, &info) }.is_none());
    }

    #[test]
    fn a_first_form_render_pass_reads_into_the_second_with_what_each_subpass_uses() {
        let attachments = [vk::AttachmentDescription::default().format(vk::Format::B8G8R8A8_UNORM)];
        let colors = [vk::AttachmentReference { attachment: 0, layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL }];
        let subpasses = [vk::SubpassDescription::default().color_attachments(&colors)];
        let info = vk::RenderPassCreateInfo::default().attachments(&attachments).subpasses(&subpasses);
        let pass = unsafe { render_pass(&info) }.expect("saved");
        assert_eq!(pass.version, 1);
        assert_eq!(pass.subpasses[0].colors, vec![[0, 2, 0]]);
        assert_eq!(subpass_uses(&pass), vec![(true, false)]);
        assert_eq!(RenderPass::decode(&pass.encode()), Some(pass));
    }
}
