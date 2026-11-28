// ------------ Direct3D 12 Pipelines ------------
// What the recorder saves for a Direct3D 12 pipeline or ray tracing state object and the warm helper replays: the
// game's description with each pointer swapped for the SHA-1 key of its bytes, fixed state blocks in classic form.

use super::pack::Key;

mod state_objects;
pub use state_objects::{state, Export, HitGroup, StateObject, Subobject};
use state_objects::NO_TEXT;

pub const NONE: Key = [0; 20];

pub const SLOT_CREATE_GRAPHICS: usize = 10;
pub const SLOT_CREATE_COMPUTE: usize = 11;
pub const SLOT_CREATE_ROOT_SIGNATURE: usize = 16;
pub const SLOT_CREATE_PIPELINE_LIBRARY: usize = 44;
pub const SLOT_CREATE_PIPELINE_STATE: usize = 47;
pub const SLOT_CREATE_STATE_OBJECT: usize = 62;
pub const SLOT_ADD_TO_STATE_OBJECT: usize = 66;
pub const SLOT_LOAD_GRAPHICS: usize = 9;
pub const SLOT_LOAD_COMPUTE: usize = 10;
pub const SLOT_LOAD_PIPELINE: usize = 13;
pub const IID_DEVICE: u128 = 0x189819f11db64b57be541821339b85f7;
pub const IID_DEVICE1: u128 = 0x77acce80638e4e658895c1f23386863e;
pub const IID_DEVICE2: u128 = 0x30baa41eb15b475ca0bb1af5c5b64328;
pub const IID_DEVICE5: u128 = 0x8b4f173b2fea4b808f584307191ab95d;
pub const IID_DEVICE7: u128 = 0x5c014b5368a14b9b8bd1dd6046b9358b;
pub const IID_PIPELINE_LIBRARY: u128 = 0xc64226a8920146afb4cc53fb9ff7414f;
pub const IID_PIPELINE_LIBRARY1: u128 = 0x80eabf4225684e5ebd82c37f86961dc3;
pub const BLEND_BYTES: usize = 328;
pub const RASTERIZER_BYTES: usize = 44;
pub const DEPTH_STENCIL_BYTES: usize = 52;
const STREAM_OUTPUT_BYTES: usize = 32;
const VIEW_INSTANCING_BYTES: usize = 24;
pub const DEPTH_STENCIL2_BYTES: usize = 60;
pub const RASTERIZER1_BYTES: usize = 44;
pub const RASTERIZER2_BYTES: usize = 40;
const STAGES: usize = 5;
pub const MAX_ELEMENTS: usize = 64;
pub const MAX_NAME: usize = 128;
pub const MAX_SUBOBJECTS: usize = 4096;
pub const MAX_EXPORT_NAME: usize = 1024;
pub const MAX_NESTING: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InputElement {
    pub name: String,
    pub semantic_index: u32,
    pub format: u32,
    pub slot: u32,
    pub offset: u32,
    pub class: u32,
    pub step: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphicsPso {
    pub root_signature: Key,
    pub shaders: [Key; STAGES],
    pub blend: [u8; BLEND_BYTES],
    pub sample_mask: u32,
    pub rasterizer: [u8; RASTERIZER_BYTES],
    pub depth_stencil: [u8; DEPTH_STENCIL_BYTES],
    pub input: Vec<InputElement>,
    pub ib_strip_cut: u32,
    pub topology: u32,
    pub num_render_targets: u32,
    pub rtv_formats: [u32; 8],
    pub dsv_format: u32,
    pub sample_count: u32,
    pub sample_quality: u32,
    pub node_mask: u32,
    pub flags: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComputePso {
    pub root_signature: Key,
    pub shader: Key,
    pub node_mask: u32,
    pub flags: u32,
}

// ------------ Implicit Defaults ------------
// The blocks Direct3D 12 takes for those a pipeline stream leaves out: every target written with blending off, solid
// back-face culling with depth clip on, and a less-than depth test that writes, with stencil off.

// Packs 32-bit values into their little-endian bytes, one after another.
fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

// Returns the blend block Direct3D 12 uses when a stream leaves it out.
pub fn default_blend() -> [u8; BLEND_BYTES] {
    let mut out = [0u8; BLEND_BYTES];
    for target in 0..8 {
        let at = 8 + 40 * target;
        let block = words(&[0, 0, 2, 1, 1, 2, 1, 1, 4]);
        out[at..at + block.len()].copy_from_slice(&block);
        out[at + 36] = 0x0f;
    }
    out
}

// Returns the rasterizer block Direct3D 12 uses when a stream leaves it out.
pub fn default_rasterizer() -> [u8; RASTERIZER_BYTES] {
    words(&[3, 3, 0, 0, 0, 0, 1, 0, 0, 0, 0]).try_into().expect("44 bytes")
}

// Returns the depth-stencil block Direct3D 12 uses when a stream leaves it out.
pub fn default_depth_stencil() -> [u8; DEPTH_STENCIL_BYTES] {
    let mut out = [0u8; DEPTH_STENCIL_BYTES];
    out[..16].copy_from_slice(&words(&[1, 1, 2, 0]));
    out[16] = 0xff;
    out[17] = 0xff;
    out[20..36].copy_from_slice(&words(&[1, 1, 1, 8]));
    out[36..52].copy_from_slice(&words(&[1, 1, 1, 8]));
    out
}

// ------------ Raw Mirrors ------------
// The description structs a game passes Direct3D 12, laid out as the API lays them out, so the hooks read them in place.
pub mod raw {
    use core::ffi::{c_char, c_void};

    use super::{BLEND_BYTES, DEPTH_STENCIL_BYTES, RASTERIZER_BYTES};

    #[repr(C)]
    pub struct Bytecode {
        pub data: *const c_void,
        pub length: usize,
    }

    #[repr(C)]
    pub struct StreamOutput {
        pub entries: *const c_void,
        pub num_entries: u32,
        pub strides: *const u32,
        pub num_strides: u32,
        pub rasterized: u32,
    }

    #[repr(C)]
    pub struct InputElementDesc {
        pub name: *const c_char,
        pub semantic_index: u32,
        pub format: u32,
        pub slot: u32,
        pub offset: u32,
        pub class: u32,
        pub step: u32,
    }

    #[repr(C)]
    pub struct InputLayout {
        pub elements: *const InputElementDesc,
        pub count: u32,
    }

    #[repr(C)]
    pub struct GraphicsDesc {
        pub root_signature: *mut c_void,
        pub vs: Bytecode,
        pub ps: Bytecode,
        pub ds: Bytecode,
        pub hs: Bytecode,
        pub gs: Bytecode,
        pub stream_output: StreamOutput,
        pub blend: [u8; BLEND_BYTES],
        pub sample_mask: u32,
        pub rasterizer: [u8; RASTERIZER_BYTES],
        pub depth_stencil: [u8; DEPTH_STENCIL_BYTES],
        pub input_layout: InputLayout,
        pub ib_strip_cut: u32,
        pub topology: u32,
        pub num_render_targets: u32,
        pub rtv_formats: [u32; 8],
        pub dsv_format: u32,
        pub sample_count: u32,
        pub sample_quality: u32,
        pub node_mask: u32,
        pub cached: Bytecode,
        pub flags: u32,
    }

    #[repr(C)]
    pub struct ComputeDesc {
        pub root_signature: *mut c_void,
        pub cs: Bytecode,
        pub node_mask: u32,
        pub cached: Bytecode,
        pub flags: u32,
    }

    #[repr(C)]
    pub struct StreamDesc {
        pub size: usize,
        pub stream: *const c_void,
    }

    #[repr(C)]
    pub struct StateObjectDesc {
        pub kind: u32,
        pub count: u32,
        pub subobjects: *const StateSubobject,
    }

    #[repr(C)]
    pub struct StateSubobject {
        pub kind: u32,
        pub desc: *const c_void,
    }

    #[repr(C)]
    pub struct ExportDesc {
        pub name: *const u16,
        pub rename: *const u16,
        pub flags: u32,
    }

    #[repr(C)]
    pub struct LibraryDesc {
        pub library: Bytecode,
        pub count: u32,
        pub exports: *const ExportDesc,
    }

    #[repr(C)]
    pub struct CollectionDesc {
        pub collection: *mut c_void,
        pub count: u32,
        pub exports: *const ExportDesc,
    }

    #[repr(C)]
    pub struct AssociationDesc {
        pub subobject: *const StateSubobject,
        pub count: u32,
        pub exports: *const *const u16,
    }

    #[repr(C)]
    pub struct DxilAssociationDesc {
        pub subobject: *const u16,
        pub count: u32,
        pub exports: *const *const u16,
    }

    #[repr(C)]
    pub struct HitGroupDesc {
        pub export: *const u16,
        pub kind: u32,
        pub any_hit: *const u16,
        pub closest_hit: *const u16,
        pub intersection: *const u16,
    }
}

// ------------ Stream Parsing ------------
// A pipeline state stream: each subobject is a kind word, then its data at the kind's alignment, and the next starts at
// a multiple of 8. An unknown kind or a cut subobject ends the read with an error.
pub mod sub {
    pub const ROOT_SIGNATURE: u32 = 0;
    pub const VS: u32 = 1;
    pub const PS: u32 = 2;
    pub const DS: u32 = 3;
    pub const HS: u32 = 4;
    pub const GS: u32 = 5;
    pub const CS: u32 = 6;
    pub const STREAM_OUTPUT: u32 = 7;
    pub const BLEND: u32 = 8;
    pub const SAMPLE_MASK: u32 = 9;
    pub const RASTERIZER: u32 = 10;
    pub const DEPTH_STENCIL: u32 = 11;
    pub const INPUT_LAYOUT: u32 = 12;
    pub const IB_STRIP_CUT: u32 = 13;
    pub const TOPOLOGY: u32 = 14;
    pub const RT_FORMATS: u32 = 15;
    pub const DSV_FORMAT: u32 = 16;
    pub const SAMPLE_DESC: u32 = 17;
    pub const NODE_MASK: u32 = 18;
    pub const CACHED_PSO: u32 = 19;
    pub const FLAGS: u32 = 20;
    pub const DEPTH_STENCIL1: u32 = 21;
    pub const VIEW_INSTANCING: u32 = 22;
    pub const AS: u32 = 24;
    pub const MS: u32 = 25;
    pub const DEPTH_STENCIL2: u32 = 26;
    pub const RASTERIZER1: u32 = 27;
    pub const RASTERIZER2: u32 = 28;
    pub const SERIALIZED_ROOT_SIGNATURE: u32 = 29;
}

// Returns a stream subobject kind's data size and alignment, or none for unknown kinds.
fn subobject_layout(kind: u32) -> Option<(usize, usize)> {
    Some(match kind {
        sub::ROOT_SIGNATURE => (8, 8),
        sub::VS..=sub::GS | sub::CS | sub::CACHED_PSO | sub::AS | sub::MS | sub::SERIALIZED_ROOT_SIGNATURE => (16, 8),
        sub::STREAM_OUTPUT => (STREAM_OUTPUT_BYTES, 8),
        sub::BLEND => (BLEND_BYTES, 4),
        sub::SAMPLE_MASK | sub::IB_STRIP_CUT | sub::TOPOLOGY | sub::DSV_FORMAT | sub::NODE_MASK | sub::FLAGS => (4, 4),
        sub::RASTERIZER => (RASTERIZER_BYTES, 4),
        sub::DEPTH_STENCIL => (DEPTH_STENCIL_BYTES, 4),
        sub::INPUT_LAYOUT => (16, 8),
        sub::RT_FORMATS => (36, 4),
        sub::SAMPLE_DESC => (8, 4),
        sub::DEPTH_STENCIL1 => (DEPTH_STENCIL_BYTES + 4, 4),
        sub::VIEW_INSTANCING => (VIEW_INSTANCING_BYTES, 8),
        sub::DEPTH_STENCIL2 => (DEPTH_STENCIL2_BYTES, 4),
        sub::RASTERIZER1 => (RASTERIZER1_BYTES, 4),
        sub::RASTERIZER2 => (RASTERIZER2_BYTES, 4),
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamError {
    Unknown(u32),
    Cut,
}

// Splits a pipeline state stream into its subobjects, refusing unknown kinds or cut data.
pub fn parse_stream(stream: &[u8]) -> Result<Vec<(u32, &[u8])>, StreamError> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at < stream.len() {
        let head = stream.get(at..at + 4).ok_or(StreamError::Cut)?;
        let kind = u32::from_le_bytes(head.try_into().map_err(|_| StreamError::Cut)?);
        let (size, align) = subobject_layout(kind).ok_or(StreamError::Unknown(kind))?;
        let data = at + align.max(4);
        out.push((kind, stream.get(data..data + size).ok_or(StreamError::Cut)?));
        at = (data + size).div_ceil(8) * 8;
    }
    Ok(out)
}

// Reads a little-endian word at an offset, giving zero when the bytes are not there.
fn word_at(data: &[u8], at: usize) -> u32 {
    data.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap_or([0; 4])))
}

// ------------ Newer Fixed State In Its Classic Form ------------
// Neither NVIDIA's nor AMD's cache keys on this state, so newer blocks are saved as their nearest classic forms: depth
// bias rounded, narrow quad lines made wide, the front face's stencil masks for the back, the depth bounds test off.

// Rounds a float depth bias to the nearest whole classic bias.
fn nearest_bias(bias: f32) -> u32 {
    (bias.round() as i32) as u32
}

// Turns a newer rasterizer block into its classic form with the depth bias rounded.
pub fn rasterizer_from1(data: &[u8]) -> Option<[u8; RASTERIZER_BYTES]> {
    let mut out: [u8; RASTERIZER_BYTES] = data.get(..RASTERIZER1_BYTES)?.try_into().ok()?;
    out[12..16].copy_from_slice(&nearest_bias(f32::from_bits(word_at(data, 12))).to_le_bytes());
    Some(out)
}

// Turns a rasterizer block with a line mode into the classic form's two line flags.
pub fn rasterizer_from2(data: &[u8]) -> Option<[u8; RASTERIZER_BYTES]> {
    let data = data.get(..RASTERIZER2_BYTES)?;
    let (multisample, antialiased) = match word_at(data, 28) {
        0 => (0, 0),
        1 => (0, 1),
        _ => (1, 0),
    };
    let bias = nearest_bias(f32::from_bits(word_at(data, 12)));
    let fields = [
        word_at(data, 0),
        word_at(data, 4),
        word_at(data, 8),
        bias,
        word_at(data, 16),
        word_at(data, 20),
        word_at(data, 24),
        multisample,
        antialiased,
        word_at(data, 32),
        word_at(data, 36),
    ];
    words(&fields).try_into().ok()
}

// Turns a newer depth-stencil block into the classic form using the front face's masks.
pub fn depth_stencil_from2(data: &[u8]) -> Option<[u8; DEPTH_STENCIL_BYTES]> {
    let data = data.get(..DEPTH_STENCIL2_BYTES)?;
    let (front, back) = (&data[16..36], &data[36..56]);
    let mut out = [0u8; DEPTH_STENCIL_BYTES];
    out[..16].copy_from_slice(&data[..16]);
    out[16] = front[16];
    out[17] = front[17];
    out[20..36].copy_from_slice(&front[..16]);
    out[36..52].copy_from_slice(&back[..16]);
    Some(out)
}

// ------------ Encoding ------------
// Records are little-endian words, raw keys and blocks, and text as a length then UTF-8 (all ones for none). A reader
// refuses a cut record and counts or names past their limits.
struct Writer(Vec<u8>);

impl Writer {
    // Appends a little-endian word to the record.
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }

    // Appends raw bytes to the record.
    fn bytes(&mut self, v: &[u8]) {
        self.0.extend_from_slice(v);
    }

    // Appends text as its length and UTF-8 bytes, or the none marker when absent.
    fn text(&mut self, v: Option<&str>) {
        match v {
            Some(text) => {
                self.u32(text.len() as u32);
                self.bytes(text.as_bytes());
            }
            None => self.u32(NO_TEXT),
        }
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    // Takes the next bytes of the record, or none when it is cut short.
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = rest;
        Some(head)
    }

    // Reads the next little-endian word of the record.
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    // Reads the next 20-byte key of the record.
    fn key(&mut self) -> Option<Key> {
        self.take(20)?.try_into().ok()
    }

    // Reads the next fixed-size block of the record.
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    // Reads optional text, refusing names past the export name limit or bad UTF-8.
    fn text(&mut self) -> Option<Option<String>> {
        let len = self.u32()?;
        if len == NO_TEXT {
            return Some(None);
        }
        if len as usize > MAX_EXPORT_NAME {
            return None;
        }
        String::from_utf8(self.take(len as usize)?.to_vec()).ok().map(Some)
    }

    // Reads text that must be present, refusing the none marker.
    fn name(&mut self) -> Option<String> {
        self.text()?
    }

    // Reads a count, refusing one past the subobject limit.
    fn count(&mut self) -> Option<usize> {
        Some(self.u32()? as usize).filter(|count| *count <= MAX_SUBOBJECTS)
    }
}

// ------------ Driver Cache Units ------------
// NVIDIA's Direct3D 12 cache keys each stage on its shader and whole root signature, all other state free; a unit is
// the SHA-1 of a tag, the stage and those two keys, so pipelines that differ only in free state share every unit.
const UNIT_TAG: &[u8] = b"peebify-d3d12-stage-v1";

// Returns the driver cache unit key for one stage's shader and root signature.
pub fn stage_unit(stage: u8, shader: &Key, root_signature: &Key) -> Key {
    use sha1::Digest;
    let mut hasher = sha1::Sha1::new();
    hasher.update(UNIT_TAG);
    hasher.update([stage]);
    hasher.update(shader);
    hasher.update(root_signature);
    hasher.finalize().into()
}

// ------------ Pipeline Records ------------
// A pipeline's keys, its units and its record: every field in order, the input layout after its count. A record reads
// back only whole, within the element and name limits, with nothing left over.
impl GraphicsPso {
    // Returns the root signature and shader keys the graphics pipeline uses, leaving out empty ones.
    pub fn keys(&self) -> Vec<Key> {
        std::iter::once(self.root_signature)
            .chain(self.shaders)
            .filter(|k| *k != NONE)
            .collect()
    }

    // Returns one driver cache unit per non-empty stage of the graphics pipeline.
    pub fn stage_units(&self) -> Vec<Key> {
        let stages = [sub::VS, sub::PS, sub::DS, sub::HS, sub::GS];
        self.shaders
            .iter()
            .zip(stages)
            .filter(|(key, _)| **key != NONE)
            .map(|(key, stage)| stage_unit(stage as u8, key, &self.root_signature))
            .collect()
    }

    // Writes the graphics pipeline as a record, every field in order.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer(Vec::with_capacity(900));
        w.bytes(&self.root_signature);
        for shader in &self.shaders {
            w.bytes(shader);
        }
        w.bytes(&self.blend);
        w.u32(self.sample_mask);
        w.bytes(&self.rasterizer);
        w.bytes(&self.depth_stencil);
        w.u32(self.input.len() as u32);
        for e in &self.input {
            w.u32(e.name.len() as u32);
            w.bytes(e.name.as_bytes());
            for v in [e.semantic_index, e.format, e.slot, e.offset, e.class, e.step] {
                w.u32(v);
            }
        }
        for v in [self.ib_strip_cut, self.topology, self.num_render_targets] {
            w.u32(v);
        }
        for v in self.rtv_formats {
            w.u32(v);
        }
        for v in [self.dsv_format, self.sample_count, self.sample_quality, self.node_mask, self.flags] {
            w.u32(v);
        }
        w.0
    }

    // Reads a graphics pipeline record, or none when it is cut, too long or past its limits.
    pub fn decode(bytes: &[u8]) -> Option<GraphicsPso> {
        let mut r = Reader(bytes);
        let root_signature = r.key()?;
        let mut shaders = [NONE; STAGES];
        for shader in &mut shaders {
            *shader = r.key()?;
        }
        let blend = r.array()?;
        let sample_mask = r.u32()?;
        let rasterizer = r.array()?;
        let depth_stencil = r.array()?;
        let count = r.u32()? as usize;
        if count > MAX_ELEMENTS {
            return None;
        }
        let mut input = Vec::with_capacity(count);
        for _ in 0..count {
            let len = r.u32()? as usize;
            if len > MAX_NAME {
                return None;
            }
            let name = String::from_utf8(r.take(len)?.to_vec()).ok()?;
            input.push(InputElement {
                name,
                semantic_index: r.u32()?,
                format: r.u32()?,
                slot: r.u32()?,
                offset: r.u32()?,
                class: r.u32()?,
                step: r.u32()?,
            });
        }
        let (ib_strip_cut, topology, num_render_targets) = (r.u32()?, r.u32()?, r.u32()?);
        let mut rtv_formats = [0u32; 8];
        for format in &mut rtv_formats {
            *format = r.u32()?;
        }
        let pso = GraphicsPso {
            root_signature,
            shaders,
            blend,
            sample_mask,
            rasterizer,
            depth_stencil,
            input,
            ib_strip_cut,
            topology,
            num_render_targets,
            rtv_formats,
            dsv_format: r.u32()?,
            sample_count: r.u32()?,
            sample_quality: r.u32()?,
            node_mask: r.u32()?,
            flags: r.u32()?,
        };
        r.0.is_empty().then_some(pso)
    }
}

impl ComputePso {
    // Returns the root signature and shader keys the compute pipeline uses, leaving out empty ones.
    pub fn keys(&self) -> Vec<Key> {
        [self.root_signature, self.shader]
            .into_iter()
            .filter(|k| *k != NONE)
            .collect()
    }

    // Returns the compute pipeline's single driver cache unit, or none without a shader.
    pub fn stage_units(&self) -> Vec<Key> {
        match self.shader == NONE {
            true => Vec::new(),
            false => vec![stage_unit(sub::CS as u8, &self.shader, &self.root_signature)],
        }
    }

    // Writes the compute pipeline as a record.
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer(Vec::with_capacity(48));
        w.bytes(&self.root_signature);
        w.bytes(&self.shader);
        w.u32(self.node_mask);
        w.u32(self.flags);
        w.0
    }

    // Reads a compute pipeline record, or none when it is cut or has bytes left over.
    pub fn decode(bytes: &[u8]) -> Option<ComputePso> {
        let mut r = Reader(bytes);
        let pso = ComputePso {
            root_signature: r.key()?,
            shader: r.key()?,
            node_mask: r.u32()?,
            flags: r.u32()?,
        };
        r.0.is_empty().then_some(pso)
    }
}

#[cfg(test)]
pub fn sample_graphics() -> GraphicsPso {
    GraphicsPso {
        root_signature: [1; 20],
        shaders: [[2; 20], [3; 20], NONE, NONE, NONE],
        blend: [7; BLEND_BYTES],
        sample_mask: u32::MAX,
        rasterizer: [8; RASTERIZER_BYTES],
        depth_stencil: [9; DEPTH_STENCIL_BYTES],
        input: vec![
            InputElement { name: "POSITION".into(), semantic_index: 0, format: 6, slot: 0, offset: 0, class: 0, step: 0 },
            InputElement { name: "TEXCOORD".into(), semantic_index: 1, format: 16, slot: 1, offset: 12, class: 1, step: 1 },
        ],
        ib_strip_cut: 0,
        topology: 3,
        num_render_targets: 1,
        rtv_formats: [28, 0, 0, 0, 0, 0, 0, 0],
        dsv_format: 45,
        sample_count: 1,
        sample_quality: 0,
        node_mask: 0,
        flags: 0,
    }
}

#[cfg(all(test, windows, feature = "shader-warm"))]
mod layout_check {
    use core::mem::{offset_of, size_of};

    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D12::*;

    use super::*;

    #[test]
    fn the_hooked_methods_and_the_copied_blocks_are_where_this_code_expects() {
        let slot = |offset: usize| offset / size_of::<usize>();
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, CreateGraphicsPipelineState)), SLOT_CREATE_GRAPHICS);
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, CreateComputePipelineState)), SLOT_CREATE_COMPUTE);
        assert_eq!(slot(offset_of!(ID3D12Device_Vtbl, CreateRootSignature)), SLOT_CREATE_ROOT_SIGNATURE);
        assert_eq!(slot(offset_of!(ID3D12Device2_Vtbl, CreatePipelineState)), SLOT_CREATE_PIPELINE_STATE);
        assert_eq!(slot(offset_of!(ID3D12Device1_Vtbl, CreatePipelineLibrary)), SLOT_CREATE_PIPELINE_LIBRARY);
        assert_eq!(slot(offset_of!(ID3D12Device5_Vtbl, CreateStateObject)), SLOT_CREATE_STATE_OBJECT);
        assert_eq!(slot(offset_of!(ID3D12Device7_Vtbl, AddToStateObject)), SLOT_ADD_TO_STATE_OBJECT);
        assert_eq!(slot(offset_of!(ID3D12PipelineLibrary_Vtbl, LoadGraphicsPipeline)), SLOT_LOAD_GRAPHICS);
        assert_eq!(slot(offset_of!(ID3D12PipelineLibrary_Vtbl, LoadComputePipeline)), SLOT_LOAD_COMPUTE);
        assert_eq!(slot(offset_of!(ID3D12PipelineLibrary1_Vtbl, LoadPipeline)), SLOT_LOAD_PIPELINE);
        assert_eq!(ID3D12Device::IID.to_u128(), IID_DEVICE);
        assert_eq!(ID3D12Device1::IID.to_u128(), IID_DEVICE1);
        assert_eq!(ID3D12Device2::IID.to_u128(), IID_DEVICE2);
        assert_eq!(ID3D12Device5::IID.to_u128(), IID_DEVICE5);
        assert_eq!(ID3D12Device7::IID.to_u128(), IID_DEVICE7);
        assert_eq!(ID3D12PipelineLibrary::IID.to_u128(), IID_PIPELINE_LIBRARY);
        assert_eq!(ID3D12PipelineLibrary1::IID.to_u128(), IID_PIPELINE_LIBRARY1);
        assert_eq!(size_of::<D3D12_BLEND_DESC>(), BLEND_BYTES);
        assert_eq!(size_of::<D3D12_RASTERIZER_DESC>(), RASTERIZER_BYTES);
        assert_eq!(size_of::<D3D12_DEPTH_STENCIL_DESC>(), DEPTH_STENCIL_BYTES);
        assert_eq!(size_of::<D3D12_GRAPHICS_PIPELINE_STATE_DESC>(), size_of::<raw::GraphicsDesc>());
        assert_eq!(size_of::<D3D12_COMPUTE_PIPELINE_STATE_DESC>(), size_of::<raw::ComputeDesc>());
        assert_eq!(size_of::<D3D12_PIPELINE_STATE_STREAM_DESC>(), size_of::<raw::StreamDesc>());
        assert_eq!(size_of::<D3D12_INPUT_ELEMENT_DESC>(), size_of::<raw::InputElementDesc>());
        assert_eq!(size_of::<D3D12_SHADER_BYTECODE>(), size_of::<raw::Bytecode>());
        assert_eq!(size_of::<D3D12_STREAM_OUTPUT_DESC>(), size_of::<raw::StreamOutput>());
        assert_eq!(size_of::<D3D12_STREAM_OUTPUT_DESC>(), STREAM_OUTPUT_BYTES);
        assert_eq!(size_of::<D3D12_VIEW_INSTANCING_DESC>(), VIEW_INSTANCING_BYTES);
        assert_eq!(size_of::<D3D12_DEPTH_STENCIL_DESC2>(), DEPTH_STENCIL2_BYTES);
        assert_eq!(size_of::<D3D12_RASTERIZER_DESC1>(), RASTERIZER1_BYTES);
        assert_eq!(size_of::<D3D12_RASTERIZER_DESC2>(), RASTERIZER2_BYTES);
        assert_eq!(offset_of!(D3D12_RASTERIZER_DESC1, DepthBias), 12);
        assert_eq!(offset_of!(D3D12_RASTERIZER_DESC2, DepthBias), 12);
        assert_eq!(offset_of!(D3D12_RASTERIZER_DESC2, LineRasterizationMode), 28);
        assert_eq!(offset_of!(D3D12_DEPTH_STENCIL_DESC2, FrontFace), 16);
        assert_eq!(offset_of!(D3D12_DEPTH_STENCIL_DESC2, BackFace), 36);
        assert_eq!(offset_of!(D3D12_DEPTH_STENCIL_DESC2, DepthBoundsTestEnable), 56);
        assert_eq!(offset_of!(D3D12_DEPTH_STENCILOP_DESC1, StencilReadMask), 16);
        assert_eq!(offset_of!(D3D12_STREAM_OUTPUT_DESC, NumStrides), 24);
        assert_eq!(D3D12_LINE_RASTERIZATION_MODE_ALPHA_ANTIALIASED.0, 1);
        assert_eq!(D3D12_LINE_RASTERIZATION_MODE_QUADRILATERAL_WIDE.0, 2);
    }

    #[test]
    fn the_stream_subobject_numbers_are_the_ones_windows_uses() {
        let pairs = [
            (sub::ROOT_SIGNATURE, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE),
            (sub::VS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS),
            (sub::PS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS),
            (sub::DS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DS),
            (sub::HS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_HS),
            (sub::GS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_GS),
            (sub::CS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CS),
            (sub::BLEND, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND),
            (sub::SAMPLE_MASK, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK),
            (sub::RASTERIZER, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER),
            (sub::DEPTH_STENCIL, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL),
            (sub::INPUT_LAYOUT, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT),
            (sub::IB_STRIP_CUT, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE),
            (sub::TOPOLOGY, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY),
            (sub::RT_FORMATS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS),
            (sub::DSV_FORMAT, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT),
            (sub::SAMPLE_DESC, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC),
            (sub::NODE_MASK, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_NODE_MASK),
            (sub::CACHED_PSO, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_CACHED_PSO),
            (sub::FLAGS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_FLAGS),
            (sub::DEPTH_STENCIL1, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1),
            (sub::STREAM_OUTPUT, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_STREAM_OUTPUT),
            (sub::VIEW_INSTANCING, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VIEW_INSTANCING),
            (sub::AS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_AS),
            (sub::MS, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS),
            (sub::DEPTH_STENCIL2, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL2),
            (sub::RASTERIZER1, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER1),
            (sub::RASTERIZER2, D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER2),
        ];
        for (mine, real) in pairs {
            assert_eq!(mine as i32, real.0);
        }
        let parts = [
            (state::CONFIG, D3D12_STATE_SUBOBJECT_TYPE_STATE_OBJECT_CONFIG),
            (state::GLOBAL_ROOT_SIGNATURE, D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE),
            (state::LOCAL_ROOT_SIGNATURE, D3D12_STATE_SUBOBJECT_TYPE_LOCAL_ROOT_SIGNATURE),
            (state::NODE_MASK, D3D12_STATE_SUBOBJECT_TYPE_NODE_MASK),
            (state::DXIL_LIBRARY, D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY),
            (state::EXISTING_COLLECTION, D3D12_STATE_SUBOBJECT_TYPE_EXISTING_COLLECTION),
            (state::ASSOCIATION, D3D12_STATE_SUBOBJECT_TYPE_SUBOBJECT_TO_EXPORTS_ASSOCIATION),
            (state::DXIL_ASSOCIATION, D3D12_STATE_SUBOBJECT_TYPE_DXIL_SUBOBJECT_TO_EXPORTS_ASSOCIATION),
            (state::SHADER_CONFIG, D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG),
            (state::PIPELINE_CONFIG, D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG),
            (state::HIT_GROUP, D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP),
            (state::PIPELINE_CONFIG1, D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG1),
        ];
        for (mine, real) in parts {
            assert_eq!(mine as i32, real.0);
        }
        assert_eq!(state::COLLECTION as i32, D3D12_STATE_OBJECT_TYPE_COLLECTION.0);
        assert_eq!(state::RAYTRACING_PIPELINE as i32, D3D12_STATE_OBJECT_TYPE_RAYTRACING_PIPELINE.0);
    }

    #[test]
    fn every_mirrored_field_sits_where_the_real_structure_has_it() {
        macro_rules! same {
            ($real:ty, $mine:ty, $($a:ident = $b:ident),+ $(,)?) => {
                $(assert_eq!(offset_of!($real, $a), offset_of!($mine, $b), stringify!($b));)+
            };
        }
        same!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, raw::GraphicsDesc,
            pRootSignature = root_signature, VS = vs, PS = ps, DS = ds, HS = hs, GS = gs,
            StreamOutput = stream_output, BlendState = blend, SampleMask = sample_mask,
            RasterizerState = rasterizer, DepthStencilState = depth_stencil, InputLayout = input_layout,
            IBStripCutValue = ib_strip_cut, PrimitiveTopologyType = topology, NumRenderTargets = num_render_targets,
            RTVFormats = rtv_formats, DSVFormat = dsv_format, SampleDesc = sample_count, NodeMask = node_mask,
            CachedPSO = cached, Flags = flags);
        same!(D3D12_COMPUTE_PIPELINE_STATE_DESC, raw::ComputeDesc,
            pRootSignature = root_signature, CS = cs, NodeMask = node_mask, CachedPSO = cached, Flags = flags);
        same!(D3D12_PIPELINE_STATE_STREAM_DESC, raw::StreamDesc,
            SizeInBytes = size, pPipelineStateSubobjectStream = stream);
        same!(D3D12_INPUT_ELEMENT_DESC, raw::InputElementDesc,
            SemanticName = name, SemanticIndex = semantic_index, Format = format, InputSlot = slot,
            AlignedByteOffset = offset, InputSlotClass = class, InstanceDataStepRate = step);
        same!(D3D12_INPUT_LAYOUT_DESC, raw::InputLayout, pInputElementDescs = elements, NumElements = count);
        same!(D3D12_SHADER_BYTECODE, raw::Bytecode, pShaderBytecode = data, BytecodeLength = length);
        same!(D3D12_STREAM_OUTPUT_DESC, raw::StreamOutput, NumEntries = num_entries, RasterizedStream = rasterized);
        assert_eq!(offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, SampleDesc) + 4, offset_of!(raw::GraphicsDesc, sample_quality));
        same!(D3D12_STATE_OBJECT_DESC, raw::StateObjectDesc, Type = kind, NumSubobjects = count, pSubobjects = subobjects);
        same!(D3D12_STATE_SUBOBJECT, raw::StateSubobject, Type = kind, pDesc = desc);
        same!(D3D12_EXPORT_DESC, raw::ExportDesc, Name = name, ExportToRename = rename, Flags = flags);
        same!(D3D12_DXIL_LIBRARY_DESC, raw::LibraryDesc, DXILLibrary = library, NumExports = count, pExports = exports);
        same!(D3D12_EXISTING_COLLECTION_DESC, raw::CollectionDesc,
            pExistingCollection = collection, NumExports = count, pExports = exports);
        same!(D3D12_SUBOBJECT_TO_EXPORTS_ASSOCIATION, raw::AssociationDesc,
            pSubobjectToAssociate = subobject, NumExports = count, pExports = exports);
        same!(D3D12_DXIL_SUBOBJECT_TO_EXPORTS_ASSOCIATION, raw::DxilAssociationDesc,
            SubobjectToAssociate = subobject, NumExports = count, pExports = exports);
        same!(D3D12_HIT_GROUP_DESC, raw::HitGroupDesc, Type = kind, HitGroupExport = export,
            AnyHitShaderImport = any_hit, ClosestHitShaderImport = closest_hit, IntersectionShaderImport = intersection);
        assert_eq!(size_of::<D3D12_STATE_SUBOBJECT>(), size_of::<raw::StateSubobject>());
        assert_eq!(size_of::<D3D12_EXPORT_DESC>(), size_of::<raw::ExportDesc>());
    }
}

#[cfg(test)]
mod tests;
