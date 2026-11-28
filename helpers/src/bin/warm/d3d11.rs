// ------------ D3D11 Replay ------------
// One device per worker. Each item binds its shaders, an input layout (the signature's, or the game's recorded one) and
// a dummy of every declared resource, then draws or dispatches with zero counts, so the driver compiles, nothing runs.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};

use peebify_helpers::shaders::d3d12::{InputElement, NONE};
use peebify_helpers::shaders::dxbc::{self, bind, primitive, Container, Stage};
use peebify_helpers::shaders::pack::{Key, Record};
use peebify_helpers::shaders::warm_states::{self, Reason, Replay, D3d11};
use windows::core::{Interface, PCSTR};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;
use windows::Win32::System::Threading::{
    GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL,
};

use crate::warm::note;

const POLL_SPINS: u32 = 64;
const MAX_SRV: u32 = 128;
const MAX_SAMPLERS: u32 = 16;
const MAX_CBUFFERS: u32 = 14;
const MAX_UAV: u32 = 8;
const DUMMY_BYTES: u32 = 64 * 1024;
const TEXTURE2DMS: u32 = 6;
const TEXTURE2DMS_ARRAY: u32 = 7;
const MAX_SAMPLES: u32 = 32;
const MAX_PASS_THROUGH_NOTES: usize = 10;
const VS_CACHE_CAP: usize = 2048;
const LAID_STRIDE: u32 = 16;

static PASS_THROUGH_NOTES: AtomicUsize = AtomicUsize::new(0);

struct Dummies {
    srv_by_dimension: HashMap<u32, ID3D11ShaderResourceView>,
    multisampled: HashMap<(u32, u32), Option<ID3D11ShaderResourceView>>,
    structured_srv: ID3D11ShaderResourceView,
    raw_srv: ID3D11ShaderResourceView,
    uav_texture: ID3D11UnorderedAccessView,
    uav_raw: ID3D11UnorderedAccessView,
    uav_structured: ID3D11UnorderedAccessView,
    cbuffer: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    vertex_buffer: ID3D11Buffer,
    draw_args: ID3D11Buffer,
    dispatch_args: ID3D11Buffer,
    target: ID3D11RenderTargetView,
}

pub struct Replayer {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dummies: Dummies,
    query: ID3D11Query,
    pass_throughs: HashMap<String, Result<Rc<[u8]>, u32>>,
    vertex_shaders: HashMap<Key, Result<Rc<VertexShader>, Replay>>,
    vendor_id: u32,
    zero_pixel: Option<Result<Rc<[u8]>, u32>>,
}

// ------------ Cached Vertex Shaders ------------
// A vertex shader and its input layout are made once per key and reused behind every pixel item; a refused creation is
// kept too so it isn't tried again (one that ran out of memory is), and the cache stops growing once full.
struct VertexShader {
    shader: ID3D11VertexShader,
    layout: Option<ID3D11InputLayout>,
    stride: u32,
}

// Returns the vertex shader key a draw item can share with others, or nothing for other items.
fn draw_vs_key(item: &Record) -> Option<Key> {
    match item {
        Record::Vertex { vs } => Some(*vs),
        Record::Pixel { vs, .. } if *vs != NONE => Some(*vs),
        _ => None,
    }
}

// ------------ Dummy Resources ------------
// One of each resource a shader can declare, made once per device (a multisampled texture when first asked for), and
// each binding a shader declares given the matching dummy in its slot.
#[derive(Default)]
struct Bound {
    srv: Vec<(u32, ID3D11ShaderResourceView)>,
    samplers: Vec<u32>,
    cbuffers: Vec<u32>,
    uav: Vec<(u32, ID3D11UnorderedAccessView)>,
}

// Creates a zero-filled dummy buffer of the given size, binding and stride.
fn buffer(
    device: &ID3D11Device,
    bytes: u32,
    bind: D3D11_BIND_FLAG,
    misc: D3D11_RESOURCE_MISC_FLAG,
    stride: u32,
) -> windows::core::Result<ID3D11Buffer> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: bytes,
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: misc.0 as u32,
        StructureByteStride: stride,
    };
    let zeros = vec![0u8; bytes as usize];
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: zeros.as_ptr().cast(),
        SysMemPitch: 0,
        SysMemSlicePitch: 0,
    };
    let mut out = None;
    unsafe { device.CreateBuffer(&desc, Some(&init), Some(&mut out))? };
    out.ok_or_else(windows::core::Error::empty)
}

// Creates a 1x1 dummy texture view of the declared dimension, defaulting to a 2D one.
fn texture_srv(
    device: &ID3D11Device,
    dimension: u32,
) -> windows::core::Result<ID3D11ShaderResourceView> {
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    let srv_bind = D3D11_BIND_SHADER_RESOURCE.0 as u32;
    let resource: ID3D11Resource = match dimension {
        2 | 3 => {
            let desc = D3D11_TEXTURE1D_DESC {
                Width: 1,
                MipLevels: 1,
                ArraySize: if dimension == 3 { 2 } else { 1 },
                Format: format,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: srv_bind,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut t = None;
            unsafe { device.CreateTexture1D(&desc, None, Some(&mut t))? };
            t.ok_or_else(windows::core::Error::empty)?.cast()?
        }
        8 => {
            let desc = D3D11_TEXTURE3D_DESC {
                Width: 1,
                Height: 1,
                Depth: 1,
                MipLevels: 1,
                Format: format,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: srv_bind,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut t = None;
            unsafe { device.CreateTexture3D(&desc, None, Some(&mut t))? };
            t.ok_or_else(windows::core::Error::empty)?.cast()?
        }
        _ => {
            let (array, misc) = match dimension {
                5 => (2, 0),
                9 => (6, D3D11_RESOURCE_MISC_TEXTURECUBE.0 as u32),
                10 => (12, D3D11_RESOURCE_MISC_TEXTURECUBE.0 as u32),
                _ => (1, 0),
            };
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 1,
                Height: 1,
                MipLevels: 1,
                ArraySize: array,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: srv_bind,
                CPUAccessFlags: 0,
                MiscFlags: misc,
            };
            let mut t = None;
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut t))? };
            t.ok_or_else(windows::core::Error::empty)?.cast()?
        }
    };
    let view_dimension = match dimension {
        2 => D3D11_SRV_DIMENSION_TEXTURE1D,
        3 => D3D11_SRV_DIMENSION_TEXTURE1DARRAY,
        5 => D3D11_SRV_DIMENSION_TEXTURE2DARRAY,
        8 => D3D11_SRV_DIMENSION_TEXTURE3D,
        9 => D3D11_SRV_DIMENSION_TEXTURECUBE,
        10 => D3D11_SRV_DIMENSION_TEXTURECUBEARRAY,
        _ => D3D11_SRV_DIMENSION_TEXTURE2D,
    };
    let mut desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: view_dimension,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0::default(),
    };
    match dimension {
        2 => desc.Anonymous.Texture1D = D3D11_TEX1D_SRV { MostDetailedMip: 0, MipLevels: 1 },
        3 => {
            desc.Anonymous.Texture1DArray = D3D11_TEX1D_ARRAY_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                FirstArraySlice: 0,
                ArraySize: 2,
            }
        }
        5 => {
            desc.Anonymous.Texture2DArray = D3D11_TEX2D_ARRAY_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                FirstArraySlice: 0,
                ArraySize: 2,
            }
        }
        8 => desc.Anonymous.Texture3D = D3D11_TEX3D_SRV { MostDetailedMip: 0, MipLevels: 1 },
        9 => desc.Anonymous.TextureCube = D3D11_TEXCUBE_SRV { MostDetailedMip: 0, MipLevels: 1 },
        10 => {
            desc.Anonymous.TextureCubeArray = D3D11_TEXCUBE_ARRAY_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                First2DArrayFace: 0,
                NumCubes: 2,
            }
        }
        _ => desc.Anonymous.Texture2D = D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 },
    }
    let mut view = None;
    unsafe { device.CreateShaderResourceView(&resource, Some(&desc), Some(&mut view))? };
    view.ok_or_else(windows::core::Error::empty)
}

// Creates a 1x1 multisampled dummy texture view, failing when the card lacks that sample count.
fn multisampled_srv(
    device: &ID3D11Device,
    dimension: u32,
    samples: u32,
) -> windows::core::Result<ID3D11ShaderResourceView> {
    let format = DXGI_FORMAT_R8G8B8A8_UNORM;
    if unsafe { device.CheckMultisampleQualityLevels(format, samples)? } == 0 {
        return Err(windows::core::Error::empty());
    }
    let array = if dimension == TEXTURE2DMS_ARRAY { 2 } else { 1 };
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 1,
        Height: 1,
        MipLevels: 1,
        ArraySize: array,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: samples, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
    let texture = texture.ok_or_else(windows::core::Error::empty)?;
    let mut view_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2DMS,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0::default(),
    };
    if dimension == TEXTURE2DMS_ARRAY {
        view_desc.ViewDimension = D3D11_SRV_DIMENSION_TEXTURE2DMSARRAY;
        view_desc.Anonymous.Texture2DMSArray = D3D11_TEX2DMS_ARRAY_SRV { FirstArraySlice: 0, ArraySize: array };
    }
    let mut view = None;
    unsafe { device.CreateShaderResourceView(&texture, Some(&view_desc), Some(&mut view))? };
    view.ok_or_else(windows::core::Error::empty)
}

// Creates a shader resource view over a dummy buffer with the given format and element count.
fn buffer_srv(
    device: &ID3D11Device,
    resource: &ID3D11Buffer,
    format: DXGI_FORMAT,
    elements: u32,
    flags: u32,
) -> windows::core::Result<ID3D11ShaderResourceView> {
    let mut desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D11_SRV_DIMENSION_BUFFEREX,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0::default(),
    };
    desc.Anonymous.BufferEx = D3D11_BUFFEREX_SRV {
        FirstElement: 0,
        NumElements: elements,
        Flags: flags,
    };
    let mut view = None;
    unsafe { device.CreateShaderResourceView(resource, Some(&desc), Some(&mut view))? };
    view.ok_or_else(windows::core::Error::empty)
}

// Creates an unordered access view over a dummy buffer with the given format and element count.
fn buffer_uav(
    device: &ID3D11Device,
    resource: &ID3D11Buffer,
    format: DXGI_FORMAT,
    elements: u32,
    flags: u32,
) -> windows::core::Result<ID3D11UnorderedAccessView> {
    let mut desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
        Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0::default(),
    };
    desc.Anonymous.Buffer = D3D11_BUFFER_UAV {
        FirstElement: 0,
        NumElements: elements,
        Flags: flags,
    };
    let mut view = None;
    unsafe { device.CreateUnorderedAccessView(resource, Some(&desc), Some(&mut view))? };
    view.ok_or_else(windows::core::Error::empty)
}

impl Dummies {
    // Creates one dummy of each resource kind a shader can declare, once per device.
    fn new(device: &ID3D11Device) -> windows::core::Result<Dummies> {
        let mut srv_by_dimension = HashMap::new();
        for dimension in [2, 3, 4, 5, 8, 9, 10] {
            srv_by_dimension.insert(dimension, texture_srv(device, dimension)?);
        }
        let typed = buffer(device, DUMMY_BYTES, D3D11_BIND_SHADER_RESOURCE, D3D11_RESOURCE_MISC_FLAG(0), 0)?;
        srv_by_dimension.insert(1, buffer_srv(device, &typed, DXGI_FORMAT_R32G32B32A32_FLOAT, DUMMY_BYTES / 16, 0)?);
        srv_by_dimension.insert(11, buffer_srv(device, &typed, DXGI_FORMAT_R32G32B32A32_FLOAT, DUMMY_BYTES / 16, 0)?);

        let srv_uav = D3D11_BIND_FLAG(D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_UNORDERED_ACCESS.0);
        let structured = buffer(device, DUMMY_BYTES, srv_uav, D3D11_RESOURCE_MISC_BUFFER_STRUCTURED, 16)?;
        let raw = buffer(device, DUMMY_BYTES, srv_uav, D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS, 0)?;
        let structured_srv = buffer_srv(device, &structured, DXGI_FORMAT_UNKNOWN, DUMMY_BYTES / 16, 0)?;
        let raw_srv = buffer_srv(
            device,
            &raw,
            DXGI_FORMAT_R32_TYPELESS,
            DUMMY_BYTES / 4,
            D3D11_BUFFEREX_SRV_FLAG_RAW.0 as u32,
        )?;
        let uav_structured = buffer_uav(device, &structured, DXGI_FORMAT_UNKNOWN, DUMMY_BYTES / 16, 0)?;
        let uav_raw = buffer_uav(
            device,
            &raw,
            DXGI_FORMAT_R32_TYPELESS,
            DUMMY_BYTES / 4,
            D3D11_BUFFER_UAV_FLAG_RAW.0 as u32,
        )?;
        let uav_texture = {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 1,
                Height: 1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R32_UINT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut t = None;
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut t))? };
            let t = t.ok_or_else(windows::core::Error::empty)?;
            let mut v = None;
            unsafe { device.CreateUnorderedAccessView(&t, None, Some(&mut v))? };
            v.ok_or_else(windows::core::Error::empty)?
        };
        let cbuffer = buffer(device, DUMMY_BYTES, D3D11_BIND_CONSTANT_BUFFER, D3D11_RESOURCE_MISC_FLAG(0), 0)?;
        let vertex_buffer = buffer(device, DUMMY_BYTES, D3D11_BIND_VERTEX_BUFFER, D3D11_RESOURCE_MISC_FLAG(0), 0)?;
        let draw_args = buffer(device, 32, D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_DRAWINDIRECT_ARGS, 0)?;
        let dispatch_args = buffer(device, 16, D3D11_BIND_FLAG(0), D3D11_RESOURCE_MISC_DRAWINDIRECT_ARGS, 0)?;
        let sampler = {
            let desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: f32::MAX,
            };
            let mut s = None;
            unsafe { device.CreateSamplerState(&desc, Some(&mut s))? };
            s.ok_or_else(windows::core::Error::empty)?
        };
        let target = {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 1,
                Height: 1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut t = None;
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut t))? };
            let t = t.ok_or_else(windows::core::Error::empty)?;
            let mut v = None;
            unsafe { device.CreateRenderTargetView(&t, None, Some(&mut v))? };
            v.ok_or_else(windows::core::Error::empty)?
        };
        Ok(Dummies {
            srv_by_dimension,
            multisampled: HashMap::new(),
            structured_srv,
            raw_srv,
            uav_texture,
            uav_raw,
            uav_structured,
            cbuffer,
            sampler,
            vertex_buffer,
            draw_args,
            dispatch_args,
            target,
        })
    }

    // Returns the dummy view for a texture dimension, making multisampled ones when first asked for.
    fn texture(&mut self, device: &ID3D11Device, dimension: u32, samples: u32) -> Option<ID3D11ShaderResourceView> {
        if matches!(dimension, TEXTURE2DMS | TEXTURE2DMS_ARRAY) {
            let samples = samples.clamp(1, MAX_SAMPLES);
            let made = self.multisampled.entry((dimension, samples));
            return made.or_insert_with(|| multisampled_srv(device, dimension, samples).ok()).clone();
        }
        self.srv_by_dimension.get(&dimension).or_else(|| self.srv_by_dimension.get(&4)).cloned()
    }

    // Matches each binding the shader declares with the dummy for its slot, skipping slots past the limits.
    fn bound(&mut self, device: &ID3D11Device, shader: &Container) -> Bound {
        let mut out = Bound::default();
        for b in shader.bindings() {
            if b.space != 0 {
                continue;
            }
            let slots = b.point..b.point.saturating_add(b.count.clamp(1, 16));
            for slot in slots {
                match b.kind {
                    bind::CBUFFER if slot < MAX_CBUFFERS => out.cbuffers.push(slot),
                    bind::SAMPLER if slot < MAX_SAMPLERS => out.samplers.push(slot),
                    bind::TEXTURE | bind::TBUFFER if slot < MAX_SRV => {
                        if let Some(view) = self.texture(device, b.dimension, b.samples) {
                            out.srv.push((slot, view));
                        }
                    }
                    bind::STRUCTURED if slot < MAX_SRV => out.srv.push((slot, self.structured_srv.clone())),
                    bind::BYTEADDRESS if slot < MAX_SRV => out.srv.push((slot, self.raw_srv.clone())),
                    bind::UAV_TYPED if slot < MAX_UAV => out.uav.push((slot, self.uav_texture.clone())),
                    bind::UAV_BYTEADDRESS if slot < MAX_UAV => out.uav.push((slot, self.uav_raw.clone())),
                    bind::UAV_STRUCTURED
                    | bind::UAV_APPEND
                    | bind::UAV_CONSUME
                    | bind::UAV_STRUCTURED_COUNTER
                        if slot < MAX_UAV =>
                    {
                        out.uav.push((slot, self.uav_structured.clone()))
                    }
                    _ => {}
                }
            }
        }
        out
    }
}

// ------------ Replay ------------
// Each item is bound on a cleared context with a 1x1 viewport and drawn or dispatched with zero counts; confirming
// flushes, waits on an event query and reports a removed device.

// Turns a Direct3D error into a refused shader replay with its error code.
fn refused(error: windows::core::Error) -> Replay {
    Replay::turned_down(Reason::Shader, error.code().0 as u32)
}

// Notes why a stage had no fitting pass-through vertex shader, for the first 10 times a run.
fn pass_through_note(stage: Stage, why: &str) {
    let what = match stage {
        Stage::Geometry => "geometry",
        Stage::Hull => "hull",
        _ => "pixel",
    };
    if PASS_THROUGH_NOTES.fetch_add(1, Ordering::Relaxed) < MAX_PASS_THROUGH_NOTES {
        note(&format!("no pass-through vertex shader fits a {what} shader, so it is skipped: {why}"));
    }
}

// Returns the 32-bit vertex format for an input's component type and count.
fn element_format(component_type: u32, components: u32) -> DXGI_FORMAT {
    let table = match component_type {
        1 => [DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G32_UINT, DXGI_FORMAT_R32G32B32_UINT, DXGI_FORMAT_R32G32B32A32_UINT],
        2 => [DXGI_FORMAT_R32_SINT, DXGI_FORMAT_R32G32_SINT, DXGI_FORMAT_R32G32B32_SINT, DXGI_FORMAT_R32G32B32A32_SINT],
        _ => [DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32G32_FLOAT, DXGI_FORMAT_R32G32B32_FLOAT, DXGI_FORMAT_R32G32B32A32_FLOAT],
    };
    table[components.clamp(1, 4) as usize - 1]
}

impl Replayer {
    // Creates the worker's Direct3D 11 device, its dummy resources and an event query.
    pub fn new(adapter: &IDXGIAdapter1, below_normal: bool) -> Result<Replayer, String> {
        if below_normal {
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
        }
        let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(|e| format!("could not create a D3D11 device: {e}"))?;
        let device: ID3D11Device = device.ok_or("no D3D11 device")?;
        let context: ID3D11DeviceContext = context.ok_or("no D3D11 context")?;
        let vendor_id = unsafe { adapter.GetDesc1() }.map_or(0, |desc| desc.VendorId);
        let dummies = Dummies::new(&device).map_err(|e| format!("could not create dummy resources: {e}"))?;
        let desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
        let mut query = None;
        unsafe { device.CreateQuery(&desc, Some(&mut query)) }
            .map_err(|e| format!("could not create a D3D11 query: {e}"))?;
        Ok(Replayer {
            query: query.ok_or("no D3D11 query")?,
            device,
            context,
            dummies,
            pass_throughs: HashMap::new(),
            vertex_shaders: HashMap::new(),
            vendor_id,
            zero_pixel: None,
        })
    }

    // Replays one item as the draw or dispatch its record calls for and tells how it went.
    pub fn replay(&mut self, item: &Record, blobs: &HashMap<Key, &[u8]>) -> Replay {
        let vs_key = draw_vs_key(item);
        match warm_states::d3d11_item(item, |key| blobs.get(key).copied()) {
            Ok(D3d11::Draw(vs, None)) if warm_states::zero_pixel_behind(self.vendor_id, &vs) => match self.zero_pixel() {
                Some(bytes) => self.draw(vs_key, &vs, Container::parse(&bytes).as_ref()),
                None => self.draw(vs_key, &vs, None),
            },
            Ok(D3d11::Draw(vs, ps)) => self.draw(vs_key, &vs, ps.as_ref()),
            Ok(D3d11::Laid(vs, input)) => self.laid(&vs, &input),
            Ok(D3d11::Fed(ps)) => self.fed(&ps, Stage::Pixel, |r, vs| r.draw(None, vs, Some(&ps))),
            Ok(D3d11::Geometry(gs, input)) => self.fed(&gs, Stage::Geometry, |r, vs| r.geometry(vs, &gs, input)),
            Ok(D3d11::Tessellation(hs, ds, points)) => {
                self.fed(&hs, Stage::Hull, |r, vs| r.tessellate(vs, &hs, &ds, points))
            }
            Ok(D3d11::Dispatch(cs)) => self.dispatch(&cs),
            Err(reason) => Replay::Unbuildable(reason, 0),
        }
    }

    // Flushes the work and waits until the driver finishes it, returning the device-lost reason if any.
    pub fn confirm(&mut self, abandoned: &dyn Fn() -> bool) -> Option<u32> {
        unsafe {
            self.context.Flush();
            self.context.End(&self.query);
        }
        let mut spins = 0;
        loop {
            let mut done = 0i32;
            let polled = unsafe { self.context.GetData(&self.query, Some((&mut done as *mut i32).cast()), 4, 0) };
            if polled.is_err() || done != 0 || abandoned() {
                break;
            }
            spins += 1;
            if spins < POLL_SPINS {
                std::thread::yield_now();
            } else {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        self.lost()
    }

    // Returns the device-removed reason when the device was lost, or nothing.
    pub fn lost(&self) -> Option<u32> {
        unsafe { self.device.GetDeviceRemovedReason() }.err().map(|e| e.code().0 as u32)
    }

    // Clears the context and sets a 1x1 viewport, optionally binding the dummy render target.
    fn reset(&self, target: bool) {
        unsafe {
            self.context.ClearState();
            if target {
                self.context.OMSetRenderTargets(Some(&[Some(self.dummies.target.clone())]), None);
            }
            self.context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: 1.0,
                Height: 1.0,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            self.context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        }
    }

    // Builds an input layout from the vertex shader's own inputs with its stride, or none without inputs.
    fn input_layout(&self, vs: &Container) -> Result<(Option<ID3D11InputLayout>, u32), Replay> {
        let inputs = vs.inputs();
        let names: Vec<std::ffi::CString> =
            inputs.iter().map(|e| std::ffi::CString::new(e.name.clone()).unwrap_or_default()).collect();
        let mut descs = Vec::new();
        let mut stride = 0;
        for (e, name) in inputs.iter().zip(&names) {
            if e.system_value != 0 {
                continue;
            }
            let components = e.components().max(1);
            descs.push(D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: e.index,
                Format: element_format(e.component_type, components),
                InputSlot: 0,
                AlignedByteOffset: stride,
                InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                InstanceDataStepRate: 0,
            });
            stride += 4 * components;
        }
        if descs.is_empty() {
            return Ok((None, 0));
        }
        let mut layout = None;
        unsafe { self.device.CreateInputLayout(&descs, vs.bytes(), Some(&mut layout)) }
            .map_err(|e| Replay::Unbuildable(Reason::Layout, e.code().0 as u32))?;
        Ok((layout, stride))
    }

    // Draws the vertex shader with an optional pixel shader on dummies so the driver compiles them.
    fn draw(&mut self, key: Option<Key>, vs: &Container, ps: Option<&Container>) -> Replay {
        self.reset(true);
        let vertex = match self.vertex_shader(key, vs) {
            Ok(vertex) => vertex,
            Err(outcome) => return outcome,
        };
        let mut pixel = None;
        if let Some(ps) = ps {
            if let Err(e) = unsafe { self.device.CreatePixelShader(ps.bytes(), None, Some(&mut pixel)) } {
                return refused(e);
            }
        }
        unsafe {
            self.context.IASetInputLayout(vertex.layout.as_ref());
            if vertex.stride > 0 {
                let buffers = [Some(self.dummies.vertex_buffer.clone())];
                let strides = [vertex.stride];
                let offsets = [0u32];
                self.context.IASetVertexBuffers(
                    0,
                    1,
                    Some(buffers.as_ptr()),
                    Some(strides.as_ptr()),
                    Some(offsets.as_ptr()),
                );
            }
            self.context.VSSetShader(Some(&vertex.shader), None);
            self.bind_stage(vs, Stage::Vertex);
            if let (Some(ps), Some(pixel)) = (ps, pixel.as_ref()) {
                self.context.PSSetShader(pixel, None);
                self.bind_stage(ps, Stage::Pixel);
            }
            self.context.DrawInstancedIndirect(&self.dummies.draw_args, 0);
        }
        Replay::Created
    }

    // ------------ A Recorded Input Layout ------------
    // The vertex shader with the elements the game gave Direct3D, a dummy vertex buffer in each slot they use and, on a
    // card that compiles the pixel stage with it, the zero pixel shader; drawn as a triangle list.

    // Draws the vertex shader with the game's recorded input layout, adding the zero pixel shader when wanted.
    fn laid(&mut self, vs: &Container, input: &[InputElement]) -> Replay {
        self.reset(true);
        let names: Vec<std::ffi::CString> =
            input.iter().map(|e| std::ffi::CString::new(e.name.as_str()).unwrap_or_default()).collect();
        let descs: Vec<D3D11_INPUT_ELEMENT_DESC> = input
            .iter()
            .zip(&names)
            .map(|(e, name)| D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: e.semantic_index,
                Format: DXGI_FORMAT(e.format as i32),
                InputSlot: e.slot,
                AlignedByteOffset: e.offset,
                InputSlotClass: D3D11_INPUT_CLASSIFICATION(e.class as i32),
                InstanceDataStepRate: e.step,
            })
            .collect();
        let mut shader = None;
        if let Err(e) = unsafe { self.device.CreateVertexShader(vs.bytes(), None, Some(&mut shader)) } {
            return refused(e);
        }
        let mut layout = None;
        if let Err(e) = unsafe { self.device.CreateInputLayout(&descs, vs.bytes(), Some(&mut layout)) } {
            return Replay::Unbuildable(Reason::Layout, e.code().0 as u32);
        }
        let mut pixel = None;
        if warm_states::zero_pixel_behind_layout(self.vendor_id, vs) {
            if let Some(bytes) = self.zero_pixel() {
                if let Err(e) = unsafe { self.device.CreatePixelShader(&bytes[..], None, Some(&mut pixel)) } {
                    return refused(e);
                }
            }
        }
        let mut slots: Vec<u32> = input.iter().map(|e| e.slot).collect();
        slots.sort_unstable();
        slots.dedup();
        unsafe {
            self.context.IASetInputLayout(layout.as_ref());
            for slot in slots {
                let buffers = [Some(self.dummies.vertex_buffer.clone())];
                let (strides, offsets) = ([LAID_STRIDE], [0u32]);
                self.context.IASetVertexBuffers(
                    slot,
                    1,
                    Some(buffers.as_ptr()),
                    Some(strides.as_ptr()),
                    Some(offsets.as_ptr()),
                );
            }
            self.context.VSSetShader(shader.as_ref(), None);
            self.bind_stage(vs, Stage::Vertex);
            if let Some(pixel) = pixel.as_ref() {
                self.context.PSSetShader(pixel, None);
            }
            self.context.DrawInstancedIndirect(&self.dummies.draw_args, 0);
        }
        Replay::Created
    }

    // Returns the cached vertex shader for the key, making and caching it until the cache is full.
    fn vertex_shader(&mut self, key: Option<Key>, vs: &Container) -> Result<Rc<VertexShader>, Replay> {
        if let Some(key) = key {
            if let Some(found) = self.vertex_shaders.get(&key) {
                return found.clone();
            }
        }
        let made = self.make_vertex(vs);
        if let Some(key) = key {
            if self.vertex_shaders.len() < VS_CACHE_CAP && !matches!(made, Err(Replay::Starved(..))) {
                self.vertex_shaders.insert(key, made.clone());
            }
        }
        made
    }

    // Creates the vertex shader and its input layout.
    fn make_vertex(&self, vs: &Container) -> Result<Rc<VertexShader>, Replay> {
        let mut shader = None;
        unsafe { self.device.CreateVertexShader(vs.bytes(), None, Some(&mut shader)) }.map_err(refused)?;
        let shader = shader.ok_or(Replay::Refused(Reason::Shader, 0))?;
        let (layout, stride) = self.input_layout(vs)?;
        Ok(Rc::new(VertexShader { shader, layout, stride }))
    }

    // Creates the compute shader and dispatches it with zero groups on dummies.
    fn dispatch(&mut self, cs: &Container) -> Replay {
        self.reset(true);
        let mut compute = None;
        if let Err(e) = unsafe { self.device.CreateComputeShader(cs.bytes(), None, Some(&mut compute)) } {
            return refused(e);
        }
        unsafe {
            self.context.CSSetShader(compute.as_ref(), None);
            self.bind_stage(cs, Stage::Compute);
            self.context.DispatchIndirect(&self.dummies.dispatch_args, 0);
        }
        Replay::Created
    }

    // Draws a geometry shader behind a vertex shader with the topology its input calls for.
    fn geometry(&mut self, vs: &Container, gs: &Container, input: u32) -> Replay {
        let topology = match input {
            primitive::POINT => D3D_PRIMITIVE_TOPOLOGY_POINTLIST,
            primitive::LINE => D3D_PRIMITIVE_TOPOLOGY_LINELIST,
            primitive::LINE_ADJ => D3D_PRIMITIVE_TOPOLOGY_LINELIST_ADJ,
            primitive::TRIANGLE_ADJ => D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST_ADJ,
            _ => D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
        };
        self.reset(false);
        let (mut vertex, mut geometry) = (None, None);
        if let Err(e) = unsafe { self.device.CreateVertexShader(vs.bytes(), None, Some(&mut vertex)) } {
            return refused(e);
        }
        if let Err(e) = unsafe { self.device.CreateGeometryShader(gs.bytes(), None, Some(&mut geometry)) } {
            return refused(e);
        }
        unsafe {
            self.context.IASetPrimitiveTopology(topology);
            self.context.VSSetShader(vertex.as_ref(), None);
            self.context.GSSetShader(geometry.as_ref(), None);
            self.bind_stage(gs, Stage::Geometry);
            self.context.DrawInstancedIndirect(&self.dummies.draw_args, 0);
        }
        Replay::Created
    }

    // Draws hull and domain shaders behind a vertex shader as a patch list with the given control points.
    fn tessellate(&mut self, vs: &Container, hs: &Container, ds: &Container, points: u32) -> Replay {
        self.reset(false);
        let (mut vertex, mut hull, mut domain) = (None, None, None);
        if let Err(e) = unsafe { self.device.CreateVertexShader(vs.bytes(), None, Some(&mut vertex)) } {
            return refused(e);
        }
        if let Err(e) = unsafe { self.device.CreateHullShader(hs.bytes(), None, Some(&mut hull)) } {
            return refused(e);
        }
        if let Err(e) = unsafe { self.device.CreateDomainShader(ds.bytes(), None, Some(&mut domain)) } {
            return refused(e);
        }
        let patches = D3D_PRIMITIVE_TOPOLOGY(D3D_PRIMITIVE_TOPOLOGY_1_CONTROL_POINT_PATCHLIST.0 + points as i32 - 1);
        unsafe {
            self.context.IASetPrimitiveTopology(patches);
            self.context.VSSetShader(vertex.as_ref(), None);
            self.context.HSSetShader(hull.as_ref(), None);
            self.context.DSSetShader(domain.as_ref(), None);
            self.bind_stage(hs, Stage::Hull);
            self.bind_stage(ds, Stage::Domain);
            self.context.DrawInstancedIndirect(&self.dummies.draw_args, 0);
        }
        Replay::Created
    }

    // ------------ Pass-through Vertex Shaders ------------
    // Made per worker for each layout a consumer needs and compiled once, failures kept too, and used only when its
    // outputs fit the consumer's inputs; an item without one is unbuildable, and a run notes the first 10 reasons.

    // Finds a pass-through vertex shader for the stage and draws with it, unbuildable when none fits.
    fn fed(&mut self, consumer: &Container, stage: Stage, draw: impl FnOnce(&mut Self, &Container) -> Replay) -> Replay {
        match self.pass_through(consumer, stage) {
            Ok(bytes) => match Container::parse(&bytes) {
                Some(vs) => draw(self, &vs),
                None => Replay::Unbuildable(Reason::PassThrough, 0),
            },
            Err(outcome) => outcome,
        }
    }

    // Compiles or reuses a pass-through vertex shader fitting the consumer's inputs, noting why if none does.
    fn pass_through(&mut self, consumer: &Container, stage: Stage) -> Result<Rc<[u8]>, Replay> {
        let skipped = |hr| Replay::Unbuildable(Reason::PassThrough, hr);
        let inputs = consumer.inputs();
        let Some(hlsl) = dxbc::pass_through_hlsl(&inputs, &consumer.declarations(), stage) else {
            pass_through_note(stage, "its inputs overlap or carry a name HLSL can't write");
            return Err(skipped(0));
        };
        let compiled = self.pass_throughs.entry(hlsl).or_insert_with_key(|hlsl| {
            dxbc::compile(hlsl, c"vs_5_0").map(Rc::from).map_err(|(hr, message)| {
                pass_through_note(stage, &format!("the HLSL compiler failed ({hr:#010x}): {message}"));
                hr
            })
        });
        let bytes = compiled.clone().map_err(skipped)?;
        if !Container::parse(&bytes).is_some_and(|vs| dxbc::links(&vs.outputs(), &inputs, stage)) {
            pass_through_note(stage, "the vertex shader made for it doesn't line up with its inputs");
            return Err(skipped(0));
        }
        Ok(bytes)
    }

    // ------------ A Pixel Shader Behind A Vertex Shader Drawn Alone ------------
    // Compiled once per worker for the card that wants one (warm_states.rs); a failure is kept and noted, and the
    // vertex shader is then drawn alone.

    // Returns the zero pixel shader drawn behind lone vertex shaders, compiling it once per worker.
    fn zero_pixel(&mut self) -> Option<Rc<[u8]>> {
        let made = self.zero_pixel.get_or_insert_with(|| {
            dxbc::compile(warm_states::ZERO_PIXEL_HLSL, c"ps_5_0").map(Rc::from).map_err(|(hr, message)| {
                note(&format!("the pixel shader drawn behind vertex shaders didn't compile ({hr:#010x}): {message}"));
                hr
            })
        });
        made.clone().ok()
    }

    // Binds the dummies for every resource, sampler and constant buffer the shader declares at its stage.
    unsafe fn bind_stage(&mut self, shader: &Container, stage: Stage) {
        let bound = self.dummies.bound(&self.device, shader);
        let ctx = &self.context;
        for (slot, view) in &bound.srv {
            let views = [Some(view.clone())];
            match stage {
                Stage::Vertex => ctx.VSSetShaderResources(*slot, Some(&views)),
                Stage::Pixel => ctx.PSSetShaderResources(*slot, Some(&views)),
                Stage::Geometry => ctx.GSSetShaderResources(*slot, Some(&views)),
                Stage::Hull => ctx.HSSetShaderResources(*slot, Some(&views)),
                Stage::Domain => ctx.DSSetShaderResources(*slot, Some(&views)),
                _ => ctx.CSSetShaderResources(*slot, Some(&views)),
            }
        }
        for slot in &bound.samplers {
            let samplers = [Some(self.dummies.sampler.clone())];
            match stage {
                Stage::Vertex => ctx.VSSetSamplers(*slot, Some(&samplers)),
                Stage::Pixel => ctx.PSSetSamplers(*slot, Some(&samplers)),
                Stage::Geometry => ctx.GSSetSamplers(*slot, Some(&samplers)),
                Stage::Hull => ctx.HSSetSamplers(*slot, Some(&samplers)),
                Stage::Domain => ctx.DSSetSamplers(*slot, Some(&samplers)),
                _ => ctx.CSSetSamplers(*slot, Some(&samplers)),
            }
        }
        for slot in &bound.cbuffers {
            let buffers = [Some(self.dummies.cbuffer.clone())];
            match stage {
                Stage::Vertex => ctx.VSSetConstantBuffers(*slot, Some(&buffers)),
                Stage::Pixel => ctx.PSSetConstantBuffers(*slot, Some(&buffers)),
                Stage::Geometry => ctx.GSSetConstantBuffers(*slot, Some(&buffers)),
                Stage::Hull => ctx.HSSetConstantBuffers(*slot, Some(&buffers)),
                Stage::Domain => ctx.DSSetConstantBuffers(*slot, Some(&buffers)),
                _ => ctx.CSSetConstantBuffers(*slot, Some(&buffers)),
            }
        }
        match stage {
            Stage::Compute => {
                for (slot, view) in &bound.uav {
                    let views = [Some(view.clone())];
                    ctx.CSSetUnorderedAccessViews(*slot, 1, Some(views.as_ptr()), None);
                }
            }
            Stage::Pixel if !bound.uav.is_empty() => {
                let first = bound.uav.iter().map(|(s, _)| *s).min().unwrap_or(1).max(1);
                let last = bound.uav.iter().map(|(s, _)| *s).max().unwrap_or(first);
                if last >= first {
                    let mut views: Vec<Option<ID3D11UnorderedAccessView>> = vec![None; (last - first + 1) as usize];
                    for (slot, view) in &bound.uav {
                        if *slot >= first {
                            views[(slot - first) as usize] = Some(view.clone());
                        }
                    }
                    ctx.OMSetRenderTargetsAndUnorderedAccessViews(
                        Some(&[Some(self.dummies.target.clone())]),
                        None,
                        first,
                        views.len() as u32,
                        Some(views.as_ptr()),
                        None,
                    );
                }
            }
            _ => {}
        }
    }
}
