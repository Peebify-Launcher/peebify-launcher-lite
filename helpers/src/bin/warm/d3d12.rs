// ------------ D3D12 Replay ------------
// Recreates recorded Direct3D 12 root signatures, pipelines and ray tracing state objects and drops each at once.
// The driver caches each under this exe's name or the AGS app name, and a commit tells when that cache is saved.

use core::ffi::c_void;
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::mem::ManuallyDrop;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::Duration;

use peebify_helpers::common::process::PinnedLibrary;
use peebify_helpers::common::wide;
use peebify_helpers::shaders::d3d12::{ComputePso, Export, GraphicsPso, StateObject, Subobject, NONE};
use peebify_helpers::shaders::pack::{Key, Record};
use peebify_helpers::shaders::warm_states::{self, Reason, Replay};
use windows::core::{Interface, PCSTR, PCWSTR};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Foundation::{CloseHandle, E_INVALIDARG, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_UNKNOWN};
use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetThreadPriority, WaitForSingleObject, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows_sys::Win32::Foundation::{GetLastError, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

use crate::warm::note;

// ------------ Choosing The Runtime ------------
// d3d12.dll is loaded by hand from System32 once the exe's D3D12SDKVersion export is set, so the loader takes the
// game's own runtime from .\D3D12\ when it ships a newer one, and Windows' own otherwise.
type CreateDevice = unsafe extern "system" fn(*mut c_void, i32, *const windows::core::GUID, *mut *mut c_void) -> i32;

// Creates a Direct3D 12 device on the adapter through System32's d3d12.dll, so the staged runtime applies.
fn create_device(adapter: &IDXGIAdapter1) -> Result<ID3D12Device, String> {
    let name = wide("d3d12.dll");
    let module = unsafe { LoadLibraryExW(name.as_ptr(), core::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err("the system Direct3D 12 runtime could not be loaded".into());
    }
    let proc = unsafe { GetProcAddress(module, c"D3D12CreateDevice".as_ptr().cast()) }
        .ok_or("d3d12.dll has no D3D12CreateDevice")?;
    let create: CreateDevice = unsafe { core::mem::transmute(proc) };
    let mut device: *mut c_void = core::ptr::null_mut();
    let hr = unsafe { create(adapter.as_raw(), D3D_FEATURE_LEVEL_11_0.0, &ID3D12Device::IID, &mut device) };
    if hr < 0 || device.is_null() {
        return Err(format!("could not create a D3D12 device: {:#010x}", hr as u32));
    }
    Ok(unsafe { ID3D12Device::from_raw(device) })
}

// Tells whether a Direct3D 12 device can be made on the adapter with the chosen runtime.
pub fn probe(adapter: &IDXGIAdapter1) -> Result<(), String> {
    create_device(adapter).map(drop)
}

// ------------ Saving The Cache ------------
// A commit asks the runtime to finish what the device was given so far and sets its event once that is saved. An event
// not set yet is never closed, as the runtime may still set it.
pub struct Commit(HANDLE);

unsafe impl Send for Commit {}

impl Commit {
    // Asks the driver to commit what the device was given so far, returning an error code if it cannot.
    pub fn start(device: &ID3D12Device) -> Result<Commit, u32> {
        let code = |e: windows::core::Error| e.code().0 as u32;
        let device = device.cast::<ID3D12Device6>().map_err(code)?;
        let commit = Commit(unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(code)?);
        let (mode, action) = (D3D12_BACKGROUND_PROCESSING_MODE_ALLOWED, D3D12_MEASUREMENTS_ACTION_COMMIT_RESULTS);
        unsafe { device.SetBackgroundProcessingMode(mode, action, Some(commit.0), None) }.map_err(code)?;
        Ok(commit)
    }

    // Waits up to the given time and tells whether the driver has saved its cache.
    pub fn saved(&self, wait_ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.0, wait_ms) == WAIT_OBJECT_0 }
    }
}

impl Drop for Commit {
    // Closes the commit event only once it is set, since the runtime may still set it.
    fn drop(&mut self) {
        if self.saved(0) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

// ------------ AMD's AGS Library ------------
// A game proven to keep its cache under its AGS app name compiles under it through the verified, held amd_ags_x64.dll,
// one worker device at a time; a failure falls back to a plain device with one note, and no one waits on a stuck call.
#[repr(C)]
struct AgsDeviceParams {
    adapter: *mut c_void,
    iid: windows::core::GUID,
    level: i32,
}

#[repr(C)]
struct AgsExtensionParams {
    app: *const u16,
    engine: *const u16,
    app_version: u32,
    engine_version: u32,
    uav_slot: u32,
}

#[repr(C)]
struct AgsReturned {
    device: *mut c_void,
    extensions: u32,
    later: [u32; 15],
}

type AgsVersion = unsafe extern "C" fn() -> i32;
type AgsInitialize = unsafe extern "C" fn(i32, *const c_void, *mut *mut c_void, *mut c_void) -> i32;
type AgsDeInitialize = unsafe extern "C" fn(*mut c_void) -> i32;
type AgsCreateDevice =
    unsafe extern "C" fn(*mut c_void, *const AgsDeviceParams, *const AgsExtensionParams, *mut AgsReturned) -> i32;
type AgsDestroyDevice = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut u32) -> i32;
type Proc = unsafe extern "system" fn() -> isize;

const TURN_STEP: Duration = Duration::from_millis(10);

pub struct Ags {
    context: *mut c_void,
    create: AgsCreateDevice,
    destroy: AgsDestroyDevice,
    deinit: AgsDeInitialize,
    app: Vec<u16>,
    engine: Vec<u16>,
    name: String,
    turn: Mutex<()>,
    live: AtomicUsize,
    failed: AtomicBool,
    abandoned: AtomicBool,
    closed: AtomicBool,
}

unsafe impl Send for Ags {}
unsafe impl Sync for Ags {}

// Looks up a named export in the loaded library, naming the library when it is missing.
fn export(module: HMODULE, dll: &str, name: &CStr) -> Result<Proc, String> {
    unsafe { GetProcAddress(module, name.as_ptr().cast()) }
        .ok_or_else(|| format!("{dll} has no {}", name.to_string_lossy()))
}

impl Ags {
    // Loads the verified, held AGS library, checks its version and starts it for the wanted app name.
    pub fn load(wanted: &warm_states::Ags) -> Result<Ags, String> {
        let dll = wanted.dll.display().to_string();
        let pinned = PinnedLibrary::open(&wanted.dll).map_err(|e| format!("{dll} couldn't be opened ({e})"))?;
        let digest = pinned.sha256().map_err(|e| format!("{dll} couldn't be checked ({e})"))?;
        if !warm_states::ags_trusted(&digest) {
            return Err(format!("{dll} isn't the AGS build Peebify ships"));
        }
        let path: Vec<u16> = pinned.path().as_os_str().encode_wide().chain(core::iter::once(0)).collect();
        let module = unsafe { LoadLibraryExW(path.as_ptr(), core::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return Err(format!("{dll} couldn't be loaded (error {})", unsafe { GetLastError() }));
        }
        let version: AgsVersion = unsafe { core::mem::transmute(export(module, &dll, c"agsGetVersionNumber")?) };
        let init: AgsInitialize = unsafe { core::mem::transmute(export(module, &dll, c"agsInitialize")?) };
        let deinit: AgsDeInitialize = unsafe { core::mem::transmute(export(module, &dll, c"agsDeInitialize")?) };
        let create: AgsCreateDevice =
            unsafe { core::mem::transmute(export(module, &dll, c"agsDriverExtensionsDX12_CreateDevice")?) };
        let destroy: AgsDestroyDevice =
            unsafe { core::mem::transmute(export(module, &dll, c"agsDriverExtensionsDX12_DestroyDevice")?) };
        let packed = unsafe { version() };
        if !warm_states::ags_known(packed) {
            let (major, minor) = warm_states::ags_version(packed);
            return Err(format!("{dll} is AGS {major}.{minor}, not an AGS 6 version Peebify knows"));
        }
        let mut context = core::ptr::null_mut();
        let code = unsafe { init(packed, core::ptr::null(), &mut context, core::ptr::null_mut()) };
        if code != 0 || context.is_null() {
            return Err(format!("agsInitialize returned {code}"));
        }
        Ok(Ags {
            context,
            create,
            destroy,
            deinit,
            app: wide(&wanted.app),
            engine: wide(&wanted.engine),
            name: wanted.app.clone(),
            turn: Mutex::new(()),
            live: AtomicUsize::new(0),
            failed: AtomicBool::new(false),
            abandoned: AtomicBool::new(false),
            closed: AtomicBool::new(false),
        })
    }

    // Returns the AGS app name the compile runs under.
    pub fn app(&self) -> &str {
        &self.name
    }

    // Creates a device through AGS under the app name, one at a time, failing when the name is not registered.
    fn device(&self, adapter: &IDXGIAdapter1) -> Result<ID3D12Device, String> {
        let params =
            AgsDeviceParams { adapter: adapter.as_raw(), iid: ID3D12Device::IID, level: D3D_FEATURE_LEVEL_11_0.0 };
        let names = AgsExtensionParams {
            app: self.app.as_ptr(),
            engine: self.engine.as_ptr(),
            app_version: warm_states::AGS_UNSPECIFIED_VERSION,
            engine_version: warm_states::AGS_UNSPECIFIED_VERSION,
            uav_slot: 0,
        };
        let mut made = AgsReturned { device: core::ptr::null_mut(), extensions: 0, later: [0; 15] };
        let _turn = self.turn.lock().unwrap_or_else(|p| p.into_inner());
        if self.closed.load(Ordering::Acquire) {
            return Err("the run had ended".into());
        }
        let code = unsafe { (self.create)(self.context, &params, &names, &mut made) };
        if code != 0 || made.device.is_null() {
            return Err(format!("agsDriverExtensionsDX12_CreateDevice returned {code}"));
        }
        if !warm_states::ags_registered(made.extensions) {
            unsafe { (self.destroy)(self.context, made.device, core::ptr::null_mut()) };
            return Err("the driver didn't register the app name".into());
        }
        self.live.fetch_add(1, Ordering::AcqRel);
        Ok(unsafe { ID3D12Device::from_raw(made.device) })
    }

    // Waits for the AGS turn in short steps, giving up when the run was abandoned.
    fn take_turn(&self) -> Option<MutexGuard<'_, ()>> {
        loop {
            match self.turn.try_lock() {
                Ok(turn) => return Some(turn),
                Err(TryLockError::Poisoned(turn)) => return Some(turn.into_inner()),
                Err(TryLockError::WouldBlock) if self.abandoned.load(Ordering::Acquire) => return None,
                Err(TryLockError::WouldBlock) => std::thread::sleep(TURN_STEP),
            }
        }
    }

    // Destroys the device through AGS, leaking it instead when the run ended or no turn comes.
    fn release(&self, device: ID3D12Device) {
        let turn = self.take_turn().filter(|_| !self.closed.load(Ordering::Acquire));
        let Some(_turn) = turn else {
            std::mem::forget(device);
            return;
        };
        unsafe { (self.destroy)(self.context, device.into_raw(), core::ptr::null_mut()) };
        self.live.fetch_sub(1, Ordering::AcqRel);
    }

    // Marks the run abandoned so no one waits on a stuck AGS call.
    pub fn abandon(&self) {
        self.abandoned.store(true, Ordering::Release);
    }

    // Notes once that the AGS app name could not be used and the compile runs under the exe name.
    fn fell_back(&self, why: &str) {
        if !self.failed.swap(true, Ordering::AcqRel) {
            let name = &self.name;
            note(&format!("the AGS app {name} couldn't be registered ({why}), so the compile runs under the exe name"));
        }
    }

    // Abandons the run and shuts AGS down once no device it made is still alive.
    pub fn finish(&self) {
        self.abandon();
        let Some(_turn) = self.take_turn() else {
            return;
        };
        if self.live.load(Ordering::Acquire) == 0 && !self.closed.swap(true, Ordering::AcqRel) {
            unsafe { (self.deinit)(self.context) };
        }
    }
}

pub struct Replayer {
    device: ManuallyDrop<ID3D12Device>,
    roots: HashMap<Key, Result<ID3D12RootSignature, Replay>>,
    blendable: HashMap<i32, bool>,
    ags: Option<&'static Ags>,
}

const MISSING: Replay = Replay::Unbuildable(Reason::Blob, 0);

// Turns a Direct3D error into a refused replay with its error code.
fn refused(reason: Reason, error: windows::core::Error) -> Replay {
    Replay::turned_down(reason, error.code().0 as u32)
}

// Returns the shader bytecode for the key from the pack's blobs, empty for no shader.
fn bytecode(blobs: &HashMap<Key, &[u8]>, key: &Key) -> Result<D3D12_SHADER_BYTECODE, Replay> {
    if *key == NONE {
        return Ok(D3D12_SHADER_BYTECODE::default());
    }
    let bytes = blobs.get(key).ok_or(MISSING)?;
    Ok(D3D12_SHADER_BYTECODE {
        pShaderBytecode: bytes.as_ptr().cast(),
        BytecodeLength: bytes.len(),
    })
}

// Copies the recorded raw bytes over a Direct3D description of the same size.
unsafe fn overwrite<T, const N: usize>(into: &mut T, bytes: &[u8; N]) {
    debug_assert_eq!(core::mem::size_of::<T>(), N);
    core::ptr::copy_nonoverlapping(bytes.as_ptr(), (into as *mut T).cast::<u8>(), N);
}

impl Replayer {
    // Creates the replayer's device, through AGS when it works and a plain device otherwise.
    pub fn new(adapter: &IDXGIAdapter1, below_normal: bool, ags: Option<&'static Ags>) -> Result<Replayer, String> {
        if below_normal {
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
        }
        let through = ags.filter(|ags| !ags.failed.load(Ordering::Acquire)).map(|ags| (ags, ags.device(adapter)));
        let (device, ags) = match through {
            Some((ags, Ok(device))) => (device, Some(ags)),
            Some((ags, Err(why))) => {
                ags.fell_back(&why);
                (create_device(adapter)?, None)
            }
            None => (create_device(adapter)?, None),
        };
        Ok(Replayer {
            device: ManuallyDrop::new(device),
            roots: HashMap::new(),
            blendable: HashMap::new(),
            ags,
        })
    }

    // Creates or reuses the root signature for the key, caching each result unless the driver was starved.
    fn root(&mut self, key: &Key, blobs: &HashMap<Key, &[u8]>) -> Result<Option<ID3D12RootSignature>, Replay> {
        if *key == NONE {
            return Ok(None);
        }
        if let Some(known) = self.roots.get(key) {
            return known.clone().map(Some);
        }
        let made = match blobs.get(key) {
            Some(bytes) => unsafe { self.device.CreateRootSignature::<ID3D12RootSignature>(0, bytes) }
                .map_err(|e| refused(Reason::RootSignature, e)),
            None => Err(MISSING),
        };
        if !matches!(made, Err(Replay::Starved(..))) {
            self.roots.insert(*key, made.clone());
        }
        made.map(Some)
    }

    // Replays one Direct3D 12 record and tells whether it was created, refused or unbuildable.
    pub fn replay(&mut self, item: &Record, blobs: &HashMap<Key, &[u8]>) -> Replay {
        let made = match item {
            Record::Graphics12(pso) => self.graphics(pso, blobs),
            Record::Compute12(pso) => self.compute(pso, blobs),
            Record::State12(object) => self.state_object(object, blobs).map(drop),
            _ => Err(Replay::Unbuildable(Reason::Record, 0)),
        };
        made.err().unwrap_or(Replay::Created)
    }

    // Returns the device-removed reason when the device was lost, or nothing.
    pub fn lost(&self) -> Option<u32> {
        unsafe { self.device.GetDeviceRemovedReason() }.err().map(|e| e.code().0 as u32)
    }

    // Returns the replayer's Direct3D 12 device.
    pub fn device(&self) -> &ID3D12Device {
        &self.device
    }

    // Creates the recorded graphics pipeline, counting a blend on an unblendable format as unsupported.
    fn graphics(&mut self, pso: &GraphicsPso, blobs: &HashMap<Key, &[u8]>) -> Result<(), Replay> {
        let root = self.root(&pso.root_signature, blobs)?;
        let names: Vec<CString> = pso
            .input
            .iter()
            .map(|e| CString::new(e.name.as_str()).map_err(|_| Replay::Unbuildable(Reason::Record, 0)))
            .collect::<Result<_, _>>()?;
        let elements: Vec<D3D12_INPUT_ELEMENT_DESC> = pso
            .input
            .iter()
            .zip(&names)
            .map(|(e, name)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: e.semantic_index,
                Format: DXGI_FORMAT(e.format as i32),
                InputSlot: e.slot,
                AlignedByteOffset: e.offset,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION(e.class as i32),
                InstanceDataStepRate: e.step,
            })
            .collect();

        let shaders = [
            bytecode(blobs, &pso.shaders[0])?,
            bytecode(blobs, &pso.shaders[1])?,
            bytecode(blobs, &pso.shaders[2])?,
            bytecode(blobs, &pso.shaders[3])?,
            bytecode(blobs, &pso.shaders[4])?,
        ];
        let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC::default();
        desc.pRootSignature = ManuallyDrop::new(root);
        [desc.VS, desc.PS, desc.DS, desc.HS, desc.GS] = shaders;
        unsafe {
            overwrite(&mut desc.BlendState, &pso.blend);
            overwrite(&mut desc.RasterizerState, &pso.rasterizer);
            overwrite(&mut desc.DepthStencilState, &pso.depth_stencil);
        }
        desc.SampleMask = pso.sample_mask;
        desc.InputLayout = D3D12_INPUT_LAYOUT_DESC {
            pInputElementDescs: elements.as_ptr(),
            NumElements: elements.len() as u32,
        };
        desc.IBStripCutValue = D3D12_INDEX_BUFFER_STRIP_CUT_VALUE(pso.ib_strip_cut as i32);
        desc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE(pso.topology as i32);
        desc.NumRenderTargets = pso.num_render_targets;
        for (slot, format) in desc.RTVFormats.iter_mut().zip(pso.rtv_formats) {
            *slot = DXGI_FORMAT(format as i32);
        }
        desc.DSVFormat = DXGI_FORMAT(pso.dsv_format as i32);
        desc.SampleDesc.Count = pso.sample_count;
        desc.SampleDesc.Quality = pso.sample_quality;
        desc.NodeMask = pso.node_mask;
        desc.Flags = D3D12_PIPELINE_STATE_FLAGS(pso.flags as i32);

        let made = unsafe { self.device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc) };
        unsafe { ManuallyDrop::drop(&mut desc.pRootSignature) };
        made.map(drop).map_err(|e| match e.code() == E_INVALIDARG && self.blends_unblendable(&desc) {
            true => Replay::Unbuildable(Reason::Unsupported, e.code().0 as u32),
            false => refused(Reason::Pipeline, e),
        })
    }

    // Tells whether the pipeline blends into a render target format this card cannot blend.
    fn blends_unblendable(&mut self, desc: &D3D12_GRAPHICS_PIPELINE_STATE_DESC) -> bool {
        let independent = desc.BlendState.IndependentBlendEnable.as_bool();
        let targets = (desc.NumRenderTargets as usize).min(desc.RTVFormats.len());
        (0..targets).any(|at| {
            let blend = desc.BlendState.RenderTarget[if independent { at } else { 0 }].BlendEnable.as_bool();
            let format = desc.RTVFormats[at];
            blend && format != DXGI_FORMAT_UNKNOWN && !self.can_blend(format)
        })
    }

    // Tells whether the card can blend into the format, remembering the answer per format.
    fn can_blend(&mut self, format: DXGI_FORMAT) -> bool {
        let device = &self.device;
        *self.blendable.entry(format.0).or_insert_with(|| {
            let mut support = D3D12_FEATURE_DATA_FORMAT_SUPPORT { Format: format, ..Default::default() };
            let size = core::mem::size_of::<D3D12_FEATURE_DATA_FORMAT_SUPPORT>() as u32;
            let data: *mut D3D12_FEATURE_DATA_FORMAT_SUPPORT = &mut support;
            let read = unsafe { device.CheckFeatureSupport(D3D12_FEATURE_FORMAT_SUPPORT, data.cast(), size) };
            read.is_err() || (support.Support1.0 & D3D12_FORMAT_SUPPORT1_BLENDABLE.0) != 0
        })
    }

    // Creates the recorded compute pipeline with its root signature and shader.
    fn compute(&mut self, pso: &ComputePso, blobs: &HashMap<Key, &[u8]>) -> Result<(), Replay> {
        let root = self.root(&pso.root_signature, blobs)?;
        let cs = bytecode(blobs, &pso.shader)?;
        let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC::default();
        desc.pRootSignature = ManuallyDrop::new(root);
        desc.CS = cs;
        desc.NodeMask = pso.node_mask;
        desc.Flags = D3D12_PIPELINE_STATE_FLAGS(pso.flags as i32);
        let made = unsafe { self.device.CreateComputePipelineState::<ID3D12PipelineState>(&desc) };
        unsafe { ManuallyDrop::drop(&mut desc.pRootSignature) };
        made.map(drop).map_err(|e| refused(Reason::Pipeline, e))
    }

    // Builds the recorded state object, its collections and any base it grows from, and creates it.
    fn state_object(&mut self, object: &StateObject, blobs: &HashMap<Key, &[u8]>) -> Result<ID3D12StateObject, Replay> {
        let grown = match &object.grows {
            Some(base) => Some(self.state_object(base, blobs)?),
            None => None,
        };
        let mut held = Held::default();
        let mut parts = vec![D3D12_STATE_SUBOBJECT::default(); object.subobjects.len()];
        let first = parts.as_ptr();
        let mut descs: Vec<Box<Desc>> = Vec::with_capacity(parts.len());
        for subobject in &object.subobjects {
            descs.push(Box::new(match subobject {
                Subobject::Config(flags) => {
                    Desc::Config(D3D12_STATE_OBJECT_CONFIG { Flags: D3D12_STATE_OBJECT_FLAGS(*flags as i32) })
                }
                Subobject::GlobalRoot(key) => {
                    let root = self.root(key, blobs)?;
                    Desc::Global(D3D12_GLOBAL_ROOT_SIGNATURE { pGlobalRootSignature: held.root(root) })
                }
                Subobject::LocalRoot(key) => {
                    let root = self.root(key, blobs)?;
                    Desc::Local(D3D12_LOCAL_ROOT_SIGNATURE { pLocalRootSignature: held.root(root) })
                }
                Subobject::NodeMask(mask) => Desc::Node(D3D12_NODE_MASK { NodeMask: *mask }),
                Subobject::Library { dxil, exports } => Desc::Library(D3D12_DXIL_LIBRARY_DESC {
                    DXILLibrary: bytecode(blobs, dxil)?,
                    NumExports: exports.len() as u32,
                    pExports: held.exports(exports),
                }),
                Subobject::Collection { collection, exports } => {
                    let made = self.state_object(collection, blobs)?;
                    Desc::Collection(D3D12_EXISTING_COLLECTION_DESC {
                        pExistingCollection: held.object(made),
                        NumExports: exports.len() as u32,
                        pExports: held.exports(exports),
                    })
                }
                Subobject::Association { subobject, exports } => {
                    Desc::Association(D3D12_SUBOBJECT_TO_EXPORTS_ASSOCIATION {
                        pSubobjectToAssociate: first.wrapping_add(*subobject as usize),
                        NumExports: exports.len() as u32,
                        pExports: held.names(exports),
                    })
                }
                Subobject::DxilAssociation { subobject, exports } => {
                    Desc::DxilAssociation(D3D12_DXIL_SUBOBJECT_TO_EXPORTS_ASSOCIATION {
                        SubobjectToAssociate: held.text(subobject),
                        NumExports: exports.len() as u32,
                        pExports: held.names(exports),
                    })
                }
                Subobject::ShaderConfig { payload, attributes } => Desc::ShaderConfig(D3D12_RAYTRACING_SHADER_CONFIG {
                    MaxPayloadSizeInBytes: *payload,
                    MaxAttributeSizeInBytes: *attributes,
                }),
                Subobject::PipelineConfig(depth) => {
                    Desc::PipelineConfig(D3D12_RAYTRACING_PIPELINE_CONFIG { MaxTraceRecursionDepth: *depth })
                }
                Subobject::HitGroup(group) => Desc::HitGroup(D3D12_HIT_GROUP_DESC {
                    HitGroupExport: held.text(&group.export),
                    Type: D3D12_HIT_GROUP_TYPE(group.kind as i32),
                    AnyHitShaderImport: held.optional(group.any_hit.as_deref()),
                    ClosestHitShaderImport: held.optional(group.closest_hit.as_deref()),
                    IntersectionShaderImport: held.optional(group.intersection.as_deref()),
                }),
                Subobject::PipelineConfig1 { depth, flags } => Desc::PipelineConfig1(D3D12_RAYTRACING_PIPELINE_CONFIG1 {
                    MaxTraceRecursionDepth: *depth,
                    Flags: D3D12_RAYTRACING_PIPELINE_FLAGS(*flags as i32),
                }),
            }));
        }
        for (part, desc) in parts.iter_mut().zip(&descs) {
            (part.Type, part.pDesc) = desc.typed();
        }
        let desc = D3D12_STATE_OBJECT_DESC {
            Type: D3D12_STATE_OBJECT_TYPE(object.kind as i32),
            NumSubobjects: parts.len() as u32,
            pSubobjects: parts.as_ptr(),
        };
        let lacking = |e: windows::core::Error| refused(Reason::Pipeline, e);
        let made = match grown {
            None => {
                let device = self.device.cast::<ID3D12Device5>().map_err(lacking)?;
                unsafe { device.CreateStateObject::<ID3D12StateObject>(&desc) }
            }
            Some(base) => {
                let device = self.device.cast::<ID3D12Device7>().map_err(lacking)?;
                unsafe { device.AddToStateObject::<_, ID3D12StateObject>(&desc, &base) }
            }
        };
        drop(held);
        made.map_err(|e| refused(Reason::Pipeline, e))
    }
}

impl Drop for Replayer {
    // Releases the device through AGS when it was made there, or drops it plainly.
    fn drop(&mut self) {
        let device = unsafe { ManuallyDrop::take(&mut self.device) };
        match self.ags {
            Some(ags) => {
                self.roots.clear();
                ags.release(device);
            }
            None => drop(device),
        }
    }
}

// ------------ State Object Descriptions ------------
// Each subobject's description sits in its own box so the list can point at it, and what descriptions point at (roots,
// collections, text, export lists) is held until the create returns.
enum Desc {
    Config(D3D12_STATE_OBJECT_CONFIG),
    Global(D3D12_GLOBAL_ROOT_SIGNATURE),
    Local(D3D12_LOCAL_ROOT_SIGNATURE),
    Node(D3D12_NODE_MASK),
    Library(D3D12_DXIL_LIBRARY_DESC),
    Collection(D3D12_EXISTING_COLLECTION_DESC),
    Association(D3D12_SUBOBJECT_TO_EXPORTS_ASSOCIATION),
    DxilAssociation(D3D12_DXIL_SUBOBJECT_TO_EXPORTS_ASSOCIATION),
    ShaderConfig(D3D12_RAYTRACING_SHADER_CONFIG),
    PipelineConfig(D3D12_RAYTRACING_PIPELINE_CONFIG),
    HitGroup(D3D12_HIT_GROUP_DESC),
    PipelineConfig1(D3D12_RAYTRACING_PIPELINE_CONFIG1),
}

// Returns a raw pointer to the description for a state subobject.
fn at<T>(desc: &T) -> *const c_void {
    (desc as *const T).cast()
}

impl Desc {
    // Returns the subobject type and a pointer to its description.
    fn typed(&self) -> (D3D12_STATE_SUBOBJECT_TYPE, *const c_void) {
        match self {
            Desc::Config(d) => (D3D12_STATE_SUBOBJECT_TYPE_STATE_OBJECT_CONFIG, at(d)),
            Desc::Global(d) => (D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE, at(d)),
            Desc::Local(d) => (D3D12_STATE_SUBOBJECT_TYPE_LOCAL_ROOT_SIGNATURE, at(d)),
            Desc::Node(d) => (D3D12_STATE_SUBOBJECT_TYPE_NODE_MASK, at(d)),
            Desc::Library(d) => (D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY, at(d)),
            Desc::Collection(d) => (D3D12_STATE_SUBOBJECT_TYPE_EXISTING_COLLECTION, at(d)),
            Desc::Association(d) => (D3D12_STATE_SUBOBJECT_TYPE_SUBOBJECT_TO_EXPORTS_ASSOCIATION, at(d)),
            Desc::DxilAssociation(d) => (D3D12_STATE_SUBOBJECT_TYPE_DXIL_SUBOBJECT_TO_EXPORTS_ASSOCIATION, at(d)),
            Desc::ShaderConfig(d) => (D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG, at(d)),
            Desc::PipelineConfig(d) => (D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG, at(d)),
            Desc::HitGroup(d) => (D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP, at(d)),
            Desc::PipelineConfig1(d) => (D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG1, at(d)),
        }
    }
}

// Copies an interface pointer without adding a reference, for descriptions that only borrow it.
fn borrowed<T: Interface>(object: &T) -> ManuallyDrop<Option<T>> {
    unsafe { core::mem::transmute_copy(object) }
}

#[derive(Default)]
struct Held {
    text: Vec<Vec<u16>>,
    names: Vec<Vec<PCWSTR>>,
    exports: Vec<Vec<D3D12_EXPORT_DESC>>,
    roots: Vec<ID3D12RootSignature>,
    objects: Vec<ID3D12StateObject>,
}

impl Held {
    // Keeps a wide copy of the text alive until the create returns and points at it.
    fn text(&mut self, text: &str) -> PCWSTR {
        let text = wide(text);
        let at = PCWSTR(text.as_ptr());
        self.text.push(text);
        at
    }

    // Keeps the text alive like any other, or returns a null pointer when there is none.
    fn optional(&mut self, text: Option<&str>) -> PCWSTR {
        text.map_or(PCWSTR::null(), |text| self.text(text))
    }

    // Keeps a list of wide names alive until the create returns and points at it.
    fn names(&mut self, names: &[String]) -> *const PCWSTR {
        let list: Vec<PCWSTR> = names.iter().map(|name| self.text(name)).collect();
        let at = list.as_ptr();
        self.names.push(list);
        at
    }

    // Keeps the export descriptions and their names alive until the create returns.
    fn exports(&mut self, exports: &[Export]) -> *const D3D12_EXPORT_DESC {
        let list: Vec<D3D12_EXPORT_DESC> = exports
            .iter()
            .map(|export| D3D12_EXPORT_DESC {
                Name: self.text(&export.name),
                ExportToRename: self.optional(export.rename.as_deref()),
                Flags: D3D12_EXPORT_FLAGS(export.flags as i32),
            })
            .collect();
        let at = list.as_ptr();
        self.exports.push(list);
        at
    }

    // Holds the root signature until the create returns and returns a borrowed pointer to it.
    fn root(&mut self, root: Option<ID3D12RootSignature>) -> ManuallyDrop<Option<ID3D12RootSignature>> {
        let Some(root) = root else {
            return ManuallyDrop::new(None);
        };
        let pointer = borrowed(&root);
        self.roots.push(root);
        pointer
    }

    // Holds the state object until the create returns and returns a borrowed pointer to it.
    fn object(&mut self, object: ID3D12StateObject) -> ManuallyDrop<Option<ID3D12StateObject>> {
        let pointer = borrowed(&object);
        self.objects.push(object);
        pointer
    }
}
