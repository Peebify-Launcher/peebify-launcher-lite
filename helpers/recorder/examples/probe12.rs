// ------------ Direct3D 12 Probe ------------
// A stand-in for a Direct3D 12 game, to try the recorder without one: it loads the recorder DLL into itself and makes
// root signatures and pipelines. Run with <dll> <recording> <count> [stop], or --burst/--library/--wrapped/--rays/--reuse(-nvapi).

use core::ffi::c_void;
use std::collections::HashSet;
use std::ffi::CString;
use std::mem::ManuallyDrop;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use peebify_helpers::common::wide;
use peebify_helpers::shaders::d3d12::{state, Subobject};
use peebify_helpers::shaders::helper_log::{DLL_LOG_MARK, DLL_LOG_NAME};
use peebify_helpers::shaders::pack::{self, Key, Record};
use peebify_helpers::shaders::session::{
    lookup_name, section_name, LookupView, Session, SessionView, STATUS_FAILED, STATUS_RECORDING, STATUS_STOPPED,
};
use windows::core::{w, Interface, GUID, PCSTR, PCWSTR};
use windows::Win32::Graphics::Direct3D::Dxc::{
    IDxcBlob, IDxcCompiler3, IDxcIncludeHandler, IDxcResult, CLSID_DxcCompiler, DxcBuffer, DXC_CP_UTF8,
};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

const PROBE_GAME: &str = "probe12";

// Compiles HLSL with the old compiler and returns the bytecode, panicking with its errors.
fn compile(source: &str, entry: &str, target: &str) -> Vec<u8> {
    let (entry, target) = (CString::new(entry).unwrap(), CString::new(target).unwrap());
    let (mut code, mut errors): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None,
            PCSTR(entry.as_ptr().cast()),
            PCSTR(target.as_ptr().cast()),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if result.is_err() {
        let text = errors.map(|e| unsafe { String::from_utf8_lossy(std::slice::from_raw_parts(e.GetBufferPointer().cast::<u8>(), e.GetBufferSize())).to_string() });
        panic!("shader failed: {text:?}");
    }
    let code = code.unwrap();
    unsafe { std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize()).to_vec() }
}

// Wraps the bytes as a Direct3D 12 shader bytecode description.
fn bytecode(bytes: &[u8]) -> D3D12_SHADER_BYTECODE {
    D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() }
}

// Copies an interface pointer without adding a reference, for descriptions that only borrow it.
fn borrowed<T: Interface>(object: &T) -> ManuallyDrop<Option<T>> {
    unsafe { core::mem::transmute_copy(object) }
}

// Returns how many entries the session says were recorded and the recording's size on disk.
fn recorded_now(session: &Session, out: &str) -> (u32, u64) {
    (session.recorded.load(Ordering::Relaxed), std::fs::metadata(out).map_or(0, |meta| meta.len()))
}

// Waits long enough for the writer thread to save what was queued.
fn settle() {
    std::thread::sleep(Duration::from_millis(2500));
}

// Returns the keys of every pipeline record in the recording file.
fn recorded_items(out: &str) -> HashSet<Key> {
    let bytes = std::fs::read(out).unwrap();
    let (records, _) = pack::parse_lenient(&bytes).unwrap();
    records.iter().filter(|record| record.is_item()).map(|record| pack::sha1_of(&pack::encode(record))).collect()
}

// Sends Peebify's stop, waits for the recorder to stop and returns what it had recorded.
fn stop_recording(session: &Session, out: &str) -> (u32, u64) {
    std::thread::sleep(Duration::from_millis(1500));
    session.request_stop();
    let asked = Instant::now();
    while session.status.load(Ordering::Acquire) != STATUS_STOPPED {
        assert!(asked.elapsed() < Duration::from_secs(5), "the recorder never stopped");
        std::thread::sleep(Duration::from_millis(50));
    }
    let kept = recorded_now(session, out);
    println!("stop sent: the recorder stopped after {} ms with {} entries recorded", asked.elapsed().as_millis(), kept.0);
    kept
}

// Makes the probe's own recorder section and points this process at it for as long as the probe runs.
fn probe_session() -> SessionView {
    let lookup = LookupView::create_for_user_named(&lookup_name(std::process::id())).unwrap();
    assert!(lookup.shared().point_at(PROBE_GAME));
    std::mem::forget(lookup);
    SessionView::create_for_user_named(&section_name(PROBE_GAME).unwrap()).unwrap()
}

// Publishes a session for this process, loads the recorder DLL and waits until it records.
fn load_recorder(session: &Session, dll: &str, out: &str, reuse: bool) {
    session.initialize();
    session.reuse.store(u32::from(reuse), Ordering::Relaxed);
    assert!(session.publish(std::process::id(), 0, out));
    if let Some(dir) = Path::new(out).parent() {
        std::fs::create_dir_all(dir).unwrap();
    }
    let dll = wide(dll);
    unsafe { LoadLibraryW(PCWSTR(dll.as_ptr())) }.expect("load the recorder");
    let started = Instant::now();
    loop {
        match session.status.load(Ordering::Acquire) {
            STATUS_RECORDING => break,
            STATUS_FAILED => panic!("recorder failed: {}", session.error_message()),
            _ => {}
        }
        assert!(started.elapsed() < Duration::from_secs(20), "the recorder never started recording");
        std::thread::sleep(Duration::from_millis(50));
    }
    println!("the recorder hooked the game after {} ms", started.elapsed().as_millis());
}

// Creates a Direct3D 12 device on the default adapter.
fn make_device() -> ID3D12Device {
    let mut device: Option<ID3D12Device> = None;
    unsafe { D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device) }.unwrap();
    device.unwrap()
}

// Serializes a root signature description into its blob.
fn serialized(desc: &D3D12_ROOT_SIGNATURE_DESC) -> Vec<u8> {
    let (mut blob, mut errs): (Option<ID3DBlob>, Option<ID3DBlob>) = (None, None);
    unsafe { D3D12SerializeRootSignature(desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut errs)) }.unwrap();
    let blob = blob.unwrap();
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }.to_vec()
}

// Returns a serialized root signature with one set of root constants of the given size.
fn root_blob(constants: u32) -> Vec<u8> {
    let params = [D3D12_ROOT_PARAMETER {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
        Anonymous: D3D12_ROOT_PARAMETER_0 {
            Constants: D3D12_ROOT_CONSTANTS { ShaderRegister: 0, RegisterSpace: 0, Num32BitValues: constants },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }];
    let rs_desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: 1,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
    };
    serialized(&rs_desc)
}

// Creates the probe's usual root signature on the device.
fn root_signature(device: &ID3D12Device) -> ID3D12RootSignature {
    unsafe { device.CreateRootSignature(0, &root_blob(4)) }.unwrap()
}

// Appends one subobject to a pipeline stream with its type, alignment and padding.
fn add(stream: &mut Vec<u8>, kind: i32, data: &[u8], align: usize) {
    stream.extend_from_slice(&kind.to_le_bytes());
    stream.resize(stream.len() + align.max(4) - 4, 0);
    stream.extend_from_slice(data);
    stream.resize(stream.len().div_ceil(8) * 8, 0);
}

// Returns the pointer and length bytes a stream subobject uses for a shader.
fn bytes_of_code(code: &[u8]) -> Vec<u8> {
    let mut out = (code.as_ptr() as usize).to_le_bytes().to_vec();
    out.extend_from_slice(&code.len().to_le_bytes());
    out
}

// Returns the render target formats subobject with one RGBA8 target.
fn target_formats() -> Vec<u8> {
    let mut rtv = Vec::new();
    for i in 0..8 {
        rtv.extend_from_slice(&(if i == 0 { DXGI_FORMAT_R8G8B8A8_UNORM.0 } else { 0 }).to_le_bytes());
    }
    rtv.extend_from_slice(&1u32.to_le_bytes());
    rtv
}

// Builds a pipeline stream whose variant bits add rasterizer, sample and mask subobjects.
fn stream_of(root: &ID3D12RootSignature, vs: &[u8], ps: &[u8], variant: u32) -> Vec<u8> {
    let rast = D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_NONE, DepthClipEnable: true.into(), ..Default::default() };
    let rast_bytes = unsafe { std::slice::from_raw_parts((&rast as *const D3D12_RASTERIZER_DESC).cast::<u8>(), 44) }.to_vec();
    let mut stream = Vec::new();
    add(&mut stream, 0, &(root.as_raw() as usize).to_le_bytes(), 8);
    add(&mut stream, 1, &bytes_of_code(vs), 8);
    add(&mut stream, 2, &bytes_of_code(ps), 8);
    add(&mut stream, 14, &D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE.0.to_le_bytes(), 4);
    add(&mut stream, 15, &target_formats(), 4);
    if variant & 1 != 0 {
        add(&mut stream, 10, &rast_bytes, 4);
    }
    if variant & 2 != 0 {
        let mut sample = 1u32.to_le_bytes().to_vec();
        sample.extend_from_slice(&0u32.to_le_bytes());
        add(&mut stream, 17, &sample, 4);
    }
    if variant & 4 != 0 {
        add(&mut stream, 9, &u32::MAX.to_le_bytes(), 4);
    }
    stream
}

// Builds a graphics pipeline description with the given shaders, layout and cull mode.
fn graphics_desc(root: &ID3D12RootSignature, vs: &[u8], ps: &[u8], layout: &[D3D12_INPUT_ELEMENT_DESC], cull: D3D12_CULL_MODE) -> D3D12_GRAPHICS_PIPELINE_STATE_DESC {
    let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC::default();
    desc.pRootSignature = borrowed(root);
    desc.VS = bytecode(vs);
    desc.PS = bytecode(ps);
    desc.RasterizerState = D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: cull, DepthClipEnable: true.into(), ..Default::default() };
    desc.BlendState.RenderTarget[0].RenderTargetWriteMask = 0xf;
    desc.SampleMask = u32::MAX;
    desc.InputLayout = D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: layout.as_ptr(), NumElements: layout.len() as u32 };
    desc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
    desc.NumRenderTargets = 1;
    desc.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.SampleDesc.Count = 1;
    desc
}

// Builds a compute pipeline description with the given shader.
fn compute_desc(root: &ID3D12RootSignature, cs: &[u8]) -> D3D12_COMPUTE_PIPELINE_STATE_DESC {
    D3D12_COMPUTE_PIPELINE_STATE_DESC { pRootSignature: borrowed(root), CS: bytecode(cs), ..Default::default() }
}

const VS: &str = "struct O { float4 p : SV_Position; float2 uv : TEXCOORD0; };\nO main(float3 p : POSITION, float2 uv : TEXCOORD0) { O o; o.p = float4(p, 1); o.uv = uv; return o; }";
const STREAM_VS: &str = "float4 main(uint id : SV_VertexID) : SV_Position { return float4(id, 0, 0, 1); }";
const STREAM_PS: &str = "float4 main(float4 p : SV_Position) : SV_Target { return float4(1, 0, 0, 1); }";

// Compiles a pixel shader that differs for each number.
fn pixel_shader(i: usize) -> Vec<u8> {
    compile(
        &format!("cbuffer C : register(b0) {{ float4 v; }};\nfloat4 main(float4 p : SV_Position, float2 uv : TEXCOORD0) : SV_Target {{ float4 c = v; for (int i = 0; i < {}; i++) {{ c = sin(c * {}.37 + uv.xyxy) * cos(c.wzyx + {}.0); }} return c; }}", 40 + i % 7, i + 1, i + 2),
        "main",
        "ps_5_0",
    )
}

// Compiles a compute shader that differs for each number.
fn compute_shader(i: usize) -> Vec<u8> {
    compile(&format!("cbuffer C : register(b0) {{ float4 v; }};\n[numthreads({}, 1, 1)] void main(uint3 id : SV_DispatchThreadID) {{ }}", i + 1), "main", "cs_5_0")
}

// Makes graphics, compute and stream pipelines on the device and returns how many were made.
fn make_pipelines(device: &ID3D12Device2, root: &ID3D12RootSignature, count: usize, mut before: impl FnMut(usize)) -> usize {
    let vs = compile(VS, "main", "vs_5_0");
    let names = [CString::new("POSITION").unwrap(), CString::new("TEXCOORD").unwrap()];
    let layout = [
        D3D12_INPUT_ELEMENT_DESC { SemanticName: PCSTR(names[0].as_ptr().cast()), SemanticIndex: 0, Format: DXGI_FORMAT_R32G32B32_FLOAT, InputSlot: 0, AlignedByteOffset: 0, InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, InstanceDataStepRate: 0 },
        D3D12_INPUT_ELEMENT_DESC { SemanticName: PCSTR(names[1].as_ptr().cast()), SemanticIndex: 0, Format: DXGI_FORMAT_R32G32_FLOAT, InputSlot: 0, AlignedByteOffset: 12, InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, InstanceDataStepRate: 0 },
    ];
    let mut made = 0;
    for i in 0..count {
        before(i);
        let ps = pixel_shader(i);
        let cull = if i % 2 == 0 { D3D12_CULL_MODE_BACK } else { D3D12_CULL_MODE_NONE };
        let desc = graphics_desc(root, &vs, &ps, &layout, cull);
        let pso = unsafe { device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc) }.expect("graphics pipeline");
        drop(pso);
        made += 1;
    }
    for i in 0..(count / 10).max(2) {
        let cs = compute_shader(i);
        let pso = unsafe { device.CreateComputePipelineState::<ID3D12PipelineState>(&compute_desc(root, &cs)) }.expect("compute pipeline");
        drop(pso);
        made += 1;
    }
    let (stream_vs, stream_ps) = (compile(STREAM_VS, "main", "vs_5_0"), compile(STREAM_PS, "main", "ps_5_0"));
    for variant in 0..8u32 {
        let mut stream = stream_of(root, &stream_vs, &stream_ps, variant);
        let desc = D3D12_PIPELINE_STATE_STREAM_DESC { SizeInBytes: stream.len(), pPipelineStateSubobjectStream: stream.as_mut_ptr().cast() };
        let pso = unsafe { device.CreatePipelineState::<ID3D12PipelineState>(&desc) };
        println!("stream variant {variant:03b} (rast={} sample={} mask={}): {}", variant & 1 != 0, variant & 2 != 0, variant & 4 != 0, if pso.is_ok() { "ok" } else { "refused" });
        if pso.is_ok() {
            made += 1;
        }
    }
    made
}

// Times pipeline creates across threads and checks the recording holds each distinct one once.
fn burst(args: &[String]) {
    const PIXEL_SHADERS: usize = 16;
    let (threads, count) = (args[2].parse::<usize>().unwrap(), args[3].parse::<usize>().unwrap());
    let recorder = args.get(4).zip(args.get(5));
    let view = recorder.map(|_| probe_session());
    let device = make_device();
    if let (Some((dll, out)), Some(view)) = (recorder, &view) {
        let _ = std::fs::remove_file(out);
        load_recorder(view.shared(), dll, out, false);
    }
    let root = root_signature(&device);
    let vs = compile("float4 main(float3 p : POSITION) : SV_Position { return float4(p, 1); }", "main", "vs_5_0");
    let pixel: Vec<Vec<u8>> = (0..PIXEL_SHADERS)
        .map(|i| compile(&format!("float4 main() : SV_Target {{ return float4({i}.0, 0.5, 0.25, 1); }}"), "main", "ps_5_0"))
        .collect();
    let name = CString::new("POSITION").unwrap();
    let per_thread = count / threads;

    let started = Instant::now();
    std::thread::scope(|scope| {
        for thread in 0..threads {
            let (device, root, vs, pixel, name) = (&device, &root, &vs, &pixel, &name);
            scope.spawn(move || {
                let layout = [D3D12_INPUT_ELEMENT_DESC { SemanticName: PCSTR(name.as_ptr().cast()), SemanticIndex: 0, Format: DXGI_FORMAT_R32G32B32_FLOAT, InputSlot: 0, AlignedByteOffset: 0, InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, InstanceDataStepRate: 0 }];
                for i in 0..per_thread {
                    let id = thread * per_thread + if i % 4 == 3 { i - 1 } else { i };
                    let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC::default();
                    desc.pRootSignature = ManuallyDrop::new(Some(root.clone()));
                    desc.VS = bytecode(vs);
                    desc.PS = bytecode(&pixel[id % PIXEL_SHADERS]);
                    desc.RasterizerState = D3D12_RASTERIZER_DESC { FillMode: D3D12_FILL_MODE_SOLID, CullMode: D3D12_CULL_MODE_BACK, DepthBias: (id / PIXEL_SHADERS) as i32, DepthClipEnable: true.into(), ..Default::default() };
                    desc.BlendState.RenderTarget[0].RenderTargetWriteMask = 0xf;
                    desc.SampleMask = u32::MAX;
                    desc.InputLayout = D3D12_INPUT_LAYOUT_DESC { pInputElementDescs: layout.as_ptr(), NumElements: 1 };
                    desc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
                    desc.NumRenderTargets = 1;
                    desc.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
                    desc.SampleDesc.Count = 1;
                    let pso = unsafe { device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc) }.expect("graphics pipeline");
                    unsafe { ManuallyDrop::drop(&mut desc.pRootSignature) };
                    drop(pso);
                }
            });
        }
    });
    let secs = started.elapsed().as_secs_f64();
    let made = threads * per_thread;
    let distinct = threads * (per_thread - per_thread / 4);
    println!("{made} creates on {threads} threads in {secs:.2} s: {:.0} creates/s ({distinct} distinct)", made as f64 / secs);
    if let (Some((_, out)), Some(view)) = (recorder, &view) {
        settle();
        let bytes = std::fs::read(out).unwrap();
        let (records, skipped) = pack::parse_lenient(&bytes).unwrap();
        let pipelines = records.iter().filter(|record| matches!(record, Record::Graphics12(_))).count();
        let blobs: HashSet<Key> = records
            .iter()
            .filter_map(|record| match record {
                Record::Blob { key, .. } => Some(*key),
                _ => None,
            })
            .collect();
        let needed: HashSet<Key> = records.iter().flat_map(Record::keys).collect();
        let missing = needed.difference(&blobs).count();
        println!("the recording holds {pipelines} pipelines and {} blobs, {} needed ({skipped} unreadable records)", blobs.len(), needed.len());
        println!("skipped by reason: {:?}", view.shared().skips());
        assert_eq!(pipelines, distinct, "one record per distinct pipeline");
        assert_eq!(missing, 0, "every shader and root signature a pipeline needs is in the recording");
    }
}

// ------------ Pipelines Loaded From A Library ------------
// The library and what it holds are made before the recorder comes, as a game makes its own at start-up; loading each
// pipeline afterwards must record it, and creating the same ones then must add nothing.

// Checks pipelines loaded from a library made before the recorder are recorded like creates.
fn library(args: &[String]) {
    let (dll, out) = (&args[2], &args[3]);
    let _ = std::fs::remove_file(out);
    let view = probe_session();
    let device = make_device();
    let device2: ID3D12Device2 = device.cast().unwrap();
    let early = root_signature(&device);
    let (vs, ps, cs) = (compile(VS, "main", "vs_5_0"), pixel_shader(3), compute_shader(3));
    let (stream_vs, stream_ps) = (compile(STREAM_VS, "main", "vs_5_0"), compile(STREAM_PS, "main", "ps_5_0"));
    let names = [CString::new("POSITION").unwrap(), CString::new("TEXCOORD").unwrap()];
    let layout = [
        D3D12_INPUT_ELEMENT_DESC { SemanticName: PCSTR(names[0].as_ptr().cast()), SemanticIndex: 0, Format: DXGI_FORMAT_R32G32B32_FLOAT, InputSlot: 0, AlignedByteOffset: 0, InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, InstanceDataStepRate: 0 },
        D3D12_INPUT_ELEMENT_DESC { SemanticName: PCSTR(names[1].as_ptr().cast()), SemanticIndex: 0, Format: DXGI_FORMAT_R32G32_FLOAT, InputSlot: 0, AlignedByteOffset: 12, InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, InstanceDataStepRate: 0 },
    ];
    let graphics = graphics_desc(&early, &vs, &ps, &layout, D3D12_CULL_MODE_BACK);
    let compute = compute_desc(&early, &cs);
    let mut stream = stream_of(&early, &stream_vs, &stream_ps, 1);
    let streamed = D3D12_PIPELINE_STATE_STREAM_DESC { SizeInBytes: stream.len(), pPipelineStateSubobjectStream: stream.as_mut_ptr().cast() };
    let library: ID3D12PipelineLibrary1 = unsafe { device2.CreatePipelineLibrary(&[]) }.expect("an empty pipeline library");
    unsafe {
        library.StorePipeline(w!("graphics"), &device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&graphics).unwrap()).unwrap();
        library.StorePipeline(w!("compute"), &device.CreateComputePipelineState::<ID3D12PipelineState>(&compute).unwrap()).unwrap();
        library.StorePipeline(w!("stream"), &device2.CreatePipelineState::<ID3D12PipelineState>(&streamed).unwrap()).unwrap();
    }

    load_recorder(view.shared(), dll, out, false);
    let again = root_signature(&device);
    println!("the root signature made again is {} object", if again.as_raw() == early.as_raw() { "the same" } else { "another" });
    let loaded: [windows::core::Result<ID3D12PipelineState>; 3] = unsafe {
        [
            library.LoadGraphicsPipeline(w!("graphics"), &graphics),
            library.LoadComputePipeline(w!("compute"), &compute),
            library.LoadPipeline(w!("stream"), &streamed),
        ]
    };
    for (name, made) in ["graphics", "compute", "stream"].iter().zip(&loaded) {
        println!("loaded {name}: {}", if made.is_ok() { "ok" } else { "not in the library" });
    }
    let missing = unsafe { library.LoadGraphicsPipeline::<_, ID3D12PipelineState>(w!("missing"), &graphics) };
    assert!(missing.is_err(), "a name the library doesn't hold fails, and the game would create it instead");
    settle();
    let after_loads = recorded_items(out);
    println!("the recording holds {} pipelines after the loads; skipped by reason: {:?}", after_loads.len(), view.shared().skips());
    assert_eq!(after_loads.len(), 3, "each loaded pipeline is recorded");
    unsafe {
        drop(device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&graphics).unwrap());
        drop(device.CreateComputePipelineState::<ID3D12PipelineState>(&compute).unwrap());
        drop(device2.CreatePipelineState::<ID3D12PipelineState>(&streamed).unwrap());
    }
    settle();
    assert_eq!(recorded_items(out), after_loads, "a load records the same item its create gives");
    println!("library loads are recorded as their creates would be");
}

// ------------ A Streamline-Style Wrapper ------------
// A device object of its own whose methods hand each call to the real device, the way an interposer sits in front of
// the runtime. Only the methods the probe calls are filled in; any other one ends the probe.
#[repr(C)]
struct Forward {
    table: *const usize,
    real: *mut c_void,
}

const FORWARD_SLOTS: usize = 48;

// Returns the real device's method for the slot along with the real device.
unsafe fn real_call<F>(this: *mut c_void, slot: usize) -> (F, *mut c_void) {
    let real = (*(this as *const Forward)).real;
    (core::mem::transmute_copy(&*(*(real as *const *const usize)).add(slot)), real)
}

// Forwards an interface query to the real device.
unsafe extern "system" fn forward_query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    let (call, real): (unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32, _) = real_call(this, 0);
    call(real, iid, out)
}

// Forwards a reference count call to the real device.
unsafe extern "system" fn forward_count<const SLOT: usize>(this: *mut c_void) -> u32 {
    let (call, real): (unsafe extern "system" fn(*mut c_void) -> u32, _) = real_call(this, SLOT);
    call(real)
}

// Forwards a root signature create to the real device.
unsafe extern "system" fn forward_root(this: *mut c_void, node: u32, blob: *const c_void, length: usize, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    type Call = unsafe extern "system" fn(*mut c_void, u32, *const c_void, usize, *const GUID, *mut *mut c_void) -> i32;
    let (call, real): (Call, _) = real_call(this, 16);
    call(real, node, blob, length, iid, out)
}

// Forwards a pipeline create to the real device.
unsafe extern "system" fn forward_state<const SLOT: usize>(this: *mut c_void, desc: *const c_void, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    let (call, real): (unsafe extern "system" fn(*mut c_void, *const c_void, *const GUID, *mut *mut c_void) -> i32, _) = real_call(this, SLOT);
    call(real, desc, iid, out)
}

// Ends the probe when it calls a method the wrapper does not forward.
unsafe extern "system" fn unexpected() -> i32 {
    eprintln!("the probe called a method the wrapper doesn't forward");
    std::process::abort()
}

// Wraps the device in an object of its own that forwards each call to the real one.
fn wrap(device: &ID3D12Device2) -> ID3D12Device2 {
    let mut table = vec![unexpected as *const () as usize; FORWARD_SLOTS];
    table[0] = forward_query as *const () as usize;
    table[1] = forward_count::<1> as *const () as usize;
    table[2] = forward_count::<2> as *const () as usize;
    table[10] = forward_state::<10> as *const () as usize;
    table[11] = forward_state::<11> as *const () as usize;
    table[16] = forward_root as *const () as usize;
    table[47] = forward_state::<47> as *const () as usize;
    let table: &'static [usize] = Box::leak(table.into_boxed_slice());
    let wrapper = Box::into_raw(Box::new(Forward { table: table.as_ptr(), real: device.clone().into_raw() }));
    unsafe { ID3D12Device2::from_raw(wrapper.cast()) }
}

// Checks pipelines made through a wrapping device are recorded the same as on the real device.
fn wrapped(args: &[String]) {
    let (dll, out, count) = (&args[2], &args[3], args[4].parse::<usize>().unwrap());
    let _ = std::fs::remove_file(out);
    let view = probe_session();
    let device2: ID3D12Device2 = make_device().cast().unwrap();
    let wrapper = wrap(&device2);
    assert_ne!(wrapper.as_raw(), device2.as_raw());
    load_recorder(view.shared(), dll, out, false);
    let root = root_signature(&wrapper);
    let made = make_pipelines(&wrapper, &root, count, |_| {});
    settle();
    let through = recorded_items(out);
    println!("{made} pipelines made through the wrapper, {} recorded; skipped by reason: {:?}", through.len(), view.shared().skips());
    assert!(!through.is_empty(), "creates through the wrapper reach the runtime's own methods");
    make_pipelines(&device2, &root, count, |_| {});
    settle();
    assert_eq!(recorded_items(out), through, "the same run on the real device adds nothing");
    println!("the wrapper's creates are recorded as the real device's");
}

// ------------ Ray Tracing State Objects ------------
// A DXIL library compiled with the given dxcompiler.dll (dxil.dll beside it signs it), a collection holding the miss
// shader, a pipeline taking the collection in with an association, and that pipeline grown by a renamed export.
const RAYS: &str = r#"
RaytracingAccelerationStructure Scene : register(t0);
RWStructuredBuffer<float4> Output : register(u0);
struct Payload { float4 color; };
[shader("raygeneration")] void RayGen() {
    RayDesc ray; ray.Origin = float3(0, 0, 0); ray.Direction = float3(0, 0, 1); ray.TMin = 0; ray.TMax = 1000;
    Payload payload; payload.color = float4(0, 0, 0, 0);
    TraceRay(Scene, RAY_FLAG_NONE, 0xFF, 0, 1, 0, ray, payload);
    Output[DispatchRaysIndex().x] = payload.color;
}
[shader("miss")] void Miss(inout Payload payload) { payload.color = float4(0, 0, 1, 1); }
[shader("closesthit")] void Hit(inout Payload payload, in BuiltInTriangleIntersectionAttributes at) {
    payload.color = float4(at.barycentrics, 0, 1);
}
"#;

// Compiles a DXIL library with the given dxcompiler.dll, loading dxil.dll beside it to sign it.
fn dxil_library(dxc: &str, source: &str) -> Vec<u8> {
    type Create = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> i32;
    let signer = Path::new(dxc).with_file_name("dxil.dll");
    unsafe { LoadLibraryW(PCWSTR(wide(&signer.to_string_lossy()).as_ptr())) }.expect("dxil.dll beside dxcompiler.dll");
    let module = unsafe { LoadLibraryW(PCWSTR(wide(dxc).as_ptr())) }.expect("load dxcompiler.dll");
    let create: Create = unsafe { core::mem::transmute(GetProcAddress(module, PCSTR(c"DxcCreateInstance".as_ptr().cast())).expect("DxcCreateInstance")) };
    let mut raw = core::ptr::null_mut();
    assert!(unsafe { create(&CLSID_DxcCompiler, &IDxcCompiler3::IID, &mut raw) } >= 0);
    let compiler = unsafe { IDxcCompiler3::from_raw(raw) };
    let buffer = DxcBuffer { Ptr: source.as_ptr().cast(), Size: source.len(), Encoding: DXC_CP_UTF8.0 };
    let result: IDxcResult = unsafe { compiler.Compile(&buffer, Some(&[w!("-T"), w!("lib_6_3")]), None::<&IDxcIncludeHandler>) }.unwrap();
    if unsafe { result.GetStatus() }.unwrap().is_err() {
        let errors = unsafe { result.GetErrorBuffer() }.unwrap();
        let text = unsafe { std::slice::from_raw_parts(errors.GetBufferPointer().cast::<u8>(), errors.GetBufferSize()) };
        panic!("the library failed: {}", String::from_utf8_lossy(text));
    }
    let blob: IDxcBlob = unsafe { result.GetResult() }.unwrap();
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }.to_vec()
}

// Creates the root signature the ray tracing shaders use.
fn rays_root(device: &ID3D12Device) -> ID3D12RootSignature {
    let descriptor = |kind| D3D12_ROOT_PARAMETER {
        ParameterType: kind,
        Anonymous: D3D12_ROOT_PARAMETER_0 { Descriptor: D3D12_ROOT_DESCRIPTOR { ShaderRegister: 0, RegisterSpace: 0 } },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let params = [descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV), descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV)];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: 2,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    unsafe { device.CreateRootSignature(0, &serialized(&desc)) }.unwrap()
}

// Wraps a description as a state subobject of the given type.
fn part<T>(kind: D3D12_STATE_SUBOBJECT_TYPE, desc: &T) -> D3D12_STATE_SUBOBJECT {
    D3D12_STATE_SUBOBJECT { Type: kind, pDesc: (desc as *const T).cast() }
}

// Builds an export description with an optional rename.
fn export(name: PCWSTR, rename: PCWSTR) -> D3D12_EXPORT_DESC {
    D3D12_EXPORT_DESC { Name: name, ExportToRename: rename, Flags: D3D12_EXPORT_FLAG_NONE }
}

// Checks a collection, a pipeline taking it in and a grown pipeline are recorded whole.
fn rays(args: &[String]) {
    let (dll, out, dxc) = (&args[2], &args[3], &args[4]);
    let dxil = dxil_library(dxc, RAYS);
    let _ = std::fs::remove_file(out);
    let view = probe_session();
    let device = make_device();
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
    let size = core::mem::size_of_val(&options) as u32;
    unsafe { device.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&mut options as *mut D3D12_FEATURE_DATA_D3D12_OPTIONS5).cast(), size) }.unwrap();
    if options.RaytracingTier.0 < D3D12_RAYTRACING_TIER_1_1.0 {
        return println!("this card can't grow ray tracing pipelines, so the probe has nothing to try");
    }
    let (device5, device7): (ID3D12Device5, ID3D12Device7) = (device.cast().unwrap(), device.cast().unwrap());
    load_recorder(view.shared(), dll, out, false);
    let root = rays_root(&device);
    let global = D3D12_GLOBAL_ROOT_SIGNATURE { pGlobalRootSignature: borrowed(&root) };
    let shader_config = D3D12_RAYTRACING_SHADER_CONFIG { MaxPayloadSizeInBytes: 16, MaxAttributeSizeInBytes: 8 };
    let pipeline_config = D3D12_RAYTRACING_PIPELINE_CONFIG { MaxTraceRecursionDepth: 1 };
    let config = D3D12_STATE_OBJECT_CONFIG { Flags: D3D12_STATE_OBJECT_FLAG_ALLOW_STATE_OBJECT_ADDITIONS };

    let miss = [export(w!("Miss"), PCWSTR::null())];
    let miss_library = D3D12_DXIL_LIBRARY_DESC { DXILLibrary: bytecode(&dxil), NumExports: 1, pExports: miss.as_ptr() };
    let parts = [
        part(D3D12_STATE_SUBOBJECT_TYPE_STATE_OBJECT_CONFIG, &config),
        part(D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY, &miss_library),
        part(D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG, &shader_config),
        part(D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE, &global),
        part(D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG, &pipeline_config),
    ];
    let desc = D3D12_STATE_OBJECT_DESC { Type: D3D12_STATE_OBJECT_TYPE_COLLECTION, NumSubobjects: parts.len() as u32, pSubobjects: parts.as_ptr() };
    let collection: ID3D12StateObject = unsafe { device5.CreateStateObject(&desc) }.expect("a collection");

    let main = [export(w!("RayGen"), PCWSTR::null()), export(w!("Hit"), PCWSTR::null())];
    let main_library = D3D12_DXIL_LIBRARY_DESC { DXILLibrary: bytecode(&dxil), NumExports: 2, pExports: main.as_ptr() };
    let group = D3D12_HIT_GROUP_DESC { HitGroupExport: w!("HitGroup"), Type: D3D12_HIT_GROUP_TYPE_TRIANGLES, ClosestHitShaderImport: w!("Hit"), ..Default::default() };
    let taken = D3D12_EXISTING_COLLECTION_DESC { pExistingCollection: borrowed(&collection), NumExports: 0, pExports: core::ptr::null() };
    let associated = [w!("RayGen"), w!("HitGroup")];
    let mut parts = [
        part(D3D12_STATE_SUBOBJECT_TYPE_STATE_OBJECT_CONFIG, &config),
        part(D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY, &main_library),
        part(D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP, &group),
        part(D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG, &shader_config),
        part(D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE, &global),
        part(D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG, &pipeline_config),
        part(D3D12_STATE_SUBOBJECT_TYPE_EXISTING_COLLECTION, &taken),
        D3D12_STATE_SUBOBJECT::default(),
    ];
    let association = D3D12_SUBOBJECT_TO_EXPORTS_ASSOCIATION { pSubobjectToAssociate: parts.as_ptr().wrapping_add(3), NumExports: 2, pExports: associated.as_ptr() };
    parts[7] = part(D3D12_STATE_SUBOBJECT_TYPE_SUBOBJECT_TO_EXPORTS_ASSOCIATION, &association);
    let desc = D3D12_STATE_OBJECT_DESC { Type: D3D12_STATE_OBJECT_TYPE_RAYTRACING_PIPELINE, NumSubobjects: parts.len() as u32, pSubobjects: parts.as_ptr() };
    let pipeline: ID3D12StateObject = unsafe { device5.CreateStateObject(&desc) }.expect("a ray tracing pipeline");

    let renamed = [export(w!("Hit2"), w!("Hit"))];
    let more_library = D3D12_DXIL_LIBRARY_DESC { DXILLibrary: bytecode(&dxil), NumExports: 1, pExports: renamed.as_ptr() };
    let second = D3D12_HIT_GROUP_DESC { HitGroupExport: w!("HitGroup2"), Type: D3D12_HIT_GROUP_TYPE_TRIANGLES, ClosestHitShaderImport: w!("Hit2"), ..Default::default() };
    let parts = [
        part(D3D12_STATE_SUBOBJECT_TYPE_STATE_OBJECT_CONFIG, &config),
        part(D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY, &more_library),
        part(D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP, &second),
        part(D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG, &shader_config),
        part(D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE, &global),
        part(D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG, &pipeline_config),
    ];
    let desc = D3D12_STATE_OBJECT_DESC { Type: D3D12_STATE_OBJECT_TYPE_RAYTRACING_PIPELINE, NumSubobjects: parts.len() as u32, pSubobjects: parts.as_ptr() };
    let grown: windows::core::Result<ID3D12StateObject> = unsafe { device7.AddToStateObject(&desc, &pipeline) };
    println!("the grown pipeline: {}", if grown.is_ok() { "made" } else { "refused" });
    settle();

    let bytes = std::fs::read(out).unwrap();
    let (records, _) = pack::parse_lenient(&bytes).unwrap();
    let blobs: HashSet<Key> = records.iter().filter_map(|r| if let Record::Blob { key, .. } = r { Some(*key) } else { None }).collect();
    let objects: Vec<_> = records.iter().filter_map(|r| if let Record::State12(object) = r { Some(object) } else { None }).collect();
    println!("the recording holds {} state objects; skipped by reason: {:?}", objects.len(), view.shared().skips());
    assert_eq!(objects.len(), 2 + usize::from(grown.is_ok()), "the collection, the pipeline and the grown one");
    assert!(objects.iter().flat_map(|object| object.keys()).all(|key| blobs.contains(&key)), "every library and root signature");
    assert_eq!(objects[0].kind, state::COLLECTION);
    assert!(objects[1].subobjects.iter().any(|s| matches!(s, Subobject::Collection { collection, .. } if collection.kind == state::COLLECTION)));
    assert!(objects[1].subobjects.contains(&Subobject::Association { subobject: 3, exports: vec!["RayGen".into(), "HitGroup".into()] }));
    if grown.is_ok() {
        assert_eq!(objects[2].grows.as_deref(), Some(objects[1].as_ref()), "the grown one holds what it grew from");
    }
    println!("ray tracing state objects are recorded whole");
}

// ------------ Pipelines Created Again ------------
// Asked to reuse, as on NVIDIA 621 or later: a pipeline the game let go comes back as the kept object with no driver call,
// one it still holds is never shared, a debug name changes nothing, and private data of its own or NVAPI ends reuse.

// Returns an object's current reference count.
fn count_of<T: Interface>(object: &T) -> u32 {
    type Count = unsafe extern "system" fn(*mut c_void) -> u32;
    let raw = object.as_raw();
    unsafe {
        let table = *(raw as *const *const usize);
        let (add, release): (Count, Count) = (core::mem::transmute(*table.add(1)), core::mem::transmute(*table.add(2)));
        add(raw);
        release(raw)
    }
}

// Runs the closure and returns its result with the microseconds it took.
fn timed<T>(make: impl FnOnce() -> T) -> (T, u128) {
    let started = Instant::now();
    let made = make();
    (made, started.elapsed().as_micros())
}

// Checks a released pipeline comes back as the kept one when made again.
fn made_again<T: Interface>(what: &str, make: impl Fn() -> T) {
    let (first, made) = timed(&make);
    let raw = first.as_raw();
    drop(first);
    let (again, reused) = timed(&make);
    assert_eq!(again.as_raw(), raw, "the {what} pipeline comes back as the kept one");
    println!("{what}: made in {made} us, made again after its release in {reused} us (the kept one)");
}

// Checks kept pipelines come back with no driver call, held ones are never shared, and reuse ends.
fn reuse(args: &[String]) {
    let (dll, out) = (&args[2], &args[3]);
    let _ = std::fs::remove_file(out);
    let view = probe_session();
    let session = view.shared();
    let device = make_device();
    let device2: ID3D12Device2 = device.cast().unwrap();
    load_recorder(session, dll, out, true);
    let root = root_signature(&device);
    let (vs, ps, cs) = (compile(VS, "main", "vs_5_0"), pixel_shader(11), compute_shader(11));
    let (stream_vs, stream_ps) = (compile(STREAM_VS, "main", "vs_5_0"), compile(STREAM_PS, "main", "ps_5_0"));
    let names = [CString::new("POSITION").unwrap(), CString::new("TEXCOORD").unwrap()];
    let layout = [
        D3D12_INPUT_ELEMENT_DESC { SemanticName: PCSTR(names[0].as_ptr().cast()), SemanticIndex: 0, Format: DXGI_FORMAT_R32G32B32_FLOAT, InputSlot: 0, AlignedByteOffset: 0, InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, InstanceDataStepRate: 0 },
        D3D12_INPUT_ELEMENT_DESC { SemanticName: PCSTR(names[1].as_ptr().cast()), SemanticIndex: 0, Format: DXGI_FORMAT_R32G32_FLOAT, InputSlot: 0, AlignedByteOffset: 12, InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, InstanceDataStepRate: 0 },
    ];
    let graphics = graphics_desc(&root, &vs, &ps, &layout, D3D12_CULL_MODE_BACK);
    let compute = compute_desc(&root, &cs);
    let mut stream = stream_of(&root, &stream_vs, &stream_ps, 1);
    let streamed = D3D12_PIPELINE_STATE_STREAM_DESC { SizeInBytes: stream.len(), pPipelineStateSubobjectStream: stream.as_mut_ptr().cast() };
    let create = || unsafe { device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&graphics) }.expect("graphics pipeline");

    let (first, made) = timed(create);
    let raw = first.as_raw();
    assert_eq!(count_of(&first), 2, "the game's and the recorder's");
    drop(first);
    let (again, reused) = timed(create);
    assert_eq!(again.as_raw(), raw, "the kept pipeline comes back");
    assert_eq!(count_of(&again), 2, "handed back with one count for the game");
    let (held, driver) = timed(create);
    assert_ne!(held.as_raw(), again.as_raw(), "one the game still holds is never shared");
    println!("graphics: made in {made} us, made again after its release in {reused} us (the kept one), made again while held in {driver} us (the driver)");
    let allocator: ID3D12CommandAllocator = unsafe { device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) }.unwrap();
    let list: ID3D12GraphicsCommandList = unsafe { device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, &again) }.unwrap();
    unsafe { list.Close() }.expect("a command list takes the handed-back pipeline");
    unsafe { again.SetName(w!("probe pipeline")) }.unwrap();
    drop((again, held, list));
    let named = create();
    assert_eq!(named.as_raw(), raw, "a debug name keeps reuse on");

    made_again("compute", || unsafe { device.CreateComputePipelineState::<ID3D12PipelineState>(&compute) }.expect("compute pipeline"));
    made_again("stream", || unsafe { device2.CreatePipelineState::<ID3D12PipelineState>(&streamed) }.expect("stream pipeline"));

    let own = GUID::from_u128(0x5eeb_1f1a_0d3c_4c55_9a1e_7d2b_3c4d_5e6f);
    let value = 7u32;
    unsafe { named.SetPrivateData(&own, 4, Some((&value as *const u32).cast())) }.unwrap();
    assert_eq!(count_of(&named), 1, "private data of its own releases every kept pipeline");
    drop(named);
    let log = std::fs::read_to_string(Path::new(out).with_file_name(DLL_LOG_NAME)).unwrap_or_default();
    let session_log = log.rfind(DLL_LOG_MARK).map_or("", |at| &log[at..]);
    assert!(session_log.contains("pipelines created again are handed back"), "turned on by the session");
    let ended = session_log.lines().find(|line| line.contains("no longer handed back")).expect("reuse ended in the log");
    println!("{}", ended.trim());
    assert!(ended.contains("4 creates got a kept pipeline back, 1 found it still held, 3 kept ones released"), "{ended}");
    stop_recording(session, out);
    settle();
    assert_eq!(recorded_items(out).len(), 3, "each pipeline is recorded once");
    println!("pipelines created again are handed back without the driver, and only while nobody else holds them");
}

// Checks reuse stays off when NVAPI is loaded before the recorder and ends when it loads after.
fn reuse_nvapi(args: &[String]) {
    let (dll, out, after) = (&args[2], &args[3], args.get(4).map(String::as_str) == Some("after"));
    let _ = std::fs::remove_file(out);
    let view = probe_session();
    let load_nvapi = || unsafe { LoadLibraryW(w!("nvapi64.dll")) }.expect("nvapi64.dll (an NVIDIA driver)");
    let device = make_device();
    if !after {
        load_nvapi();
    }
    load_recorder(view.shared(), dll, out, true);
    let root = root_signature(&device);
    let (vs, ps) = (compile(VS, "main", "vs_5_0"), pixel_shader(12));
    let names = [CString::new("POSITION").unwrap(), CString::new("TEXCOORD").unwrap()];
    let layout = [
        D3D12_INPUT_ELEMENT_DESC { SemanticName: PCSTR(names[0].as_ptr().cast()), SemanticIndex: 0, Format: DXGI_FORMAT_R32G32B32_FLOAT, InputSlot: 0, AlignedByteOffset: 0, InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, InstanceDataStepRate: 0 },
        D3D12_INPUT_ELEMENT_DESC { SemanticName: PCSTR(names[1].as_ptr().cast()), SemanticIndex: 0, Format: DXGI_FORMAT_R32G32_FLOAT, InputSlot: 0, AlignedByteOffset: 12, InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA, InstanceDataStepRate: 0 },
    ];
    let graphics = graphics_desc(&root, &vs, &ps, &layout, D3D12_CULL_MODE_BACK);
    let create = || unsafe { device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&graphics) }.expect("graphics pipeline");
    if after {
        made_again("graphics", create);
        load_nvapi();
    }
    let first = create();
    assert_eq!(count_of(&first), 1, "nothing is kept once NVAPI is loaded");
    drop(first);
    let log = std::fs::read_to_string(Path::new(out).with_file_name(DLL_LOG_NAME)).unwrap_or_default();
    let session_log = log.rfind(DLL_LOG_MARK).map_or("", |at| &log[at..]);
    let lines: Vec<&str> = session_log.lines().filter(|line| line.contains("NVAPI is loaded")).collect();
    assert_eq!(lines.len(), 1, "named once in the log");
    println!("{}", lines[0].trim());
    assert_eq!(session_log.contains("are handed back from up to"), after, "turned on only while NVAPI wasn't loaded");
    if after {
        assert!(lines[0].contains("1 creates got a kept pipeline back"), "{}", lines[0]);
    }
    stop_recording(view.shared(), out);
    println!("pipelines aren't handed back while NVAPI is loaded ({} the recorder started)", if after { "after" } else { "before" });
}

// ------------ Running It ------------
// <dll> <recording> <count> [stop] makes pipelines before and after the recorder loads, "stop" sending Peebify's stop
// half-way; the other modes in USAGE run the checks above.
const USAGE: &str = "usage: probe12 <dll> <recording> <count> [stop]
       probe12 --burst <threads> <count> [<dll> <recording>]
       probe12 --library <dll> <recording>
       probe12 --wrapped <dll> <recording> <count>
       probe12 --rays <dll> <recording> <dxcompiler.dll>
       probe12 --reuse <dll> <recording>
       probe12 --reuse-nvapi <dll> <recording> before|after";

// Tries to make a stream pipeline on the given root signature and tells whether it worked.
fn early_pipeline(device: &ID3D12Device2, root: &ID3D12RootSignature, vs: &[u8], ps: &[u8]) -> bool {
    let mut stream = stream_of(root, vs, ps, 0);
    let desc = D3D12_PIPELINE_STATE_STREAM_DESC { SizeInBytes: stream.len(), pPipelineStateSubobjectStream: stream.as_mut_ptr().cast() };
    unsafe { device.CreatePipelineState::<ID3D12PipelineState>(&desc) }.is_ok()
}

// Checks pipelines on a root signature made before recording are left out and logged once.
fn check_early_root(out: &str, early: &Key) {
    let log = std::fs::read_to_string(Path::new(out).with_file_name(DLL_LOG_NAME)).unwrap_or_default();
    let session = log.rfind(DLL_LOG_MARK).map_or("", |at| &log[at..]);
    let named = session.matches("its root signature was made before recording").count();
    assert_eq!(named, 1, "the stream pipeline on the early root signature is named as skipped once");
    let bytes = std::fs::read(out).unwrap();
    let (records, _) = pack::parse_lenient(&bytes).unwrap();
    let mentioned = records.iter().any(|record| match record {
        Record::Blob { key, .. } => key == early,
        record => record.keys().contains(early),
    });
    assert!(!mentioned, "nothing made on the root signature from before the recorder is in the recording");
    println!("the pipelines on the root signature made before the recorder were left out and named in its log");
}

// Runs the chosen mode, or makes pipelines before and after loading the recorder with an optional stop.
fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--burst") => return burst(&args),
        Some("--library") => return library(&args),
        Some("--wrapped") => return wrapped(&args),
        Some("--rays") => return rays(&args),
        Some("--reuse") => return reuse(&args),
        Some("--reuse-nvapi") => return reuse_nvapi(&args),
        _ => {}
    }
    let (Some(dll), Some(out), Some(count)) = (args.get(1), args.get(2), args.get(3).and_then(|n| n.parse::<usize>().ok())) else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    let stop_at = (args.get(4).map(String::as_str) == Some("stop")).then_some(count / 2);
    let mut kept = None;

    let view = probe_session();
    let session = view.shared();
    let device = make_device();
    let device2: ID3D12Device2 = device.cast().unwrap();
    let early_blob = root_blob(8);
    let early = unsafe { device.CreateRootSignature::<ID3D12RootSignature>(0, &early_blob) }.unwrap();
    let (stream_vs, stream_ps) = (compile(STREAM_VS, "main", "vs_5_0"), compile(STREAM_PS, "main", "ps_5_0"));
    let cs = compute_shader(0);
    drop(unsafe { device.CreateComputePipelineState::<ID3D12PipelineState>(&compute_desc(&early, &cs)) }.expect("the early pipeline"));
    load_recorder(session, dll, out, false);
    let root = root_signature(&device);
    let streamed = early_pipeline(&device2, &early, &stream_vs, &stream_ps);
    println!("a stream pipeline on the early root signature: {}", if streamed { "made" } else { "refused" });
    let made = make_pipelines(&device2, &root, count, |i| {
        if stop_at == Some(i) {
            kept = Some(stop_recording(session, out));
        }
    });
    println!("created {made} pipelines");
    settle();
    println!("recorded so far: {}", session.recorded.load(Ordering::Relaxed));
    if let Some(kept) = kept {
        assert_eq!(recorded_now(session, out), kept, "nothing is recorded after the stop");
        assert_eq!(session.status.load(Ordering::Acquire), STATUS_STOPPED);
        println!("stopped half-way: the recording kept {} entries and {} bytes, nothing after the stop", kept.0, kept.1);
    }
    if streamed {
        check_early_root(out, &pack::sha1_of(&early_blob));
    }
}
