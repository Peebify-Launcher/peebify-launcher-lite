// ------------ Direct3D 12 Pipelines ------------
// What the recorder saves for a Direct3D 12 pipeline or ray tracing state object and the warm helper replays: the
// game's description with each pointer swapped for the SHA-1 key of its bytes, fixed state blocks in classic form.

use super::pack::Key;

// ------------ Ray Tracing State Objects ------------
// A state object the game made or grew: its kind and subobjects in order, root signatures and libraries as keys, a
// collection or the object it grew from kept whole inside it, and an association naming its subobject by place.
mod state_objects {
    use super::super::pack::Key;
    use super::{Reader, Writer, MAX_NESTING};

    pub(super) const NO_TEXT: u32 = u32::MAX;

    pub mod state {
        pub const COLLECTION: u32 = 0;
        pub const RAYTRACING_PIPELINE: u32 = 3;
        pub const CONFIG: u32 = 0;
        pub const GLOBAL_ROOT_SIGNATURE: u32 = 1;
        pub const LOCAL_ROOT_SIGNATURE: u32 = 2;
        pub const NODE_MASK: u32 = 3;
        pub const DXIL_LIBRARY: u32 = 5;
        pub const EXISTING_COLLECTION: u32 = 6;
        pub const ASSOCIATION: u32 = 7;
        pub const DXIL_ASSOCIATION: u32 = 8;
        pub const SHADER_CONFIG: u32 = 9;
        pub const PIPELINE_CONFIG: u32 = 10;
        pub const HIT_GROUP: u32 = 11;
        pub const PIPELINE_CONFIG1: u32 = 12;
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Export {
        pub name: String,
        pub rename: Option<String>,
        pub flags: u32,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct HitGroup {
        pub kind: u32,
        pub export: String,
        pub any_hit: Option<String>,
        pub closest_hit: Option<String>,
        pub intersection: Option<String>,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Subobject {
        Config(u32),
        GlobalRoot(Key),
        LocalRoot(Key),
        NodeMask(u32),
        Library { dxil: Key, exports: Vec<Export> },
        Collection { collection: Box<StateObject>, exports: Vec<Export> },
        Association { subobject: u32, exports: Vec<String> },
        DxilAssociation { subobject: String, exports: Vec<String> },
        ShaderConfig { payload: u32, attributes: u32 },
        PipelineConfig(u32),
        HitGroup(HitGroup),
        PipelineConfig1 { depth: u32, flags: u32 },
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct StateObject {
        pub kind: u32,
        pub grows: Option<Box<StateObject>>,
        pub subobjects: Vec<Subobject>,
    }

    // Writes a list of exports with their names, renames and flags.
    fn write_exports(w: &mut Writer, exports: &[Export]) {
        w.u32(exports.len() as u32);
        for export in exports {
            w.text(Some(&export.name));
            w.text(export.rename.as_deref());
            w.u32(export.flags);
        }
    }

    // Writes a list of export names after their count.
    fn write_names(w: &mut Writer, names: &[String]) {
        w.u32(names.len() as u32);
        for name in names {
            w.text(Some(name));
        }
    }

    // Reads a list of exports, or none when any is malformed.
    fn read_exports(r: &mut Reader) -> Option<Vec<Export>> {
        (0..r.count()?).map(|_| Some(Export { name: r.name()?, rename: r.text()?, flags: r.u32()? })).collect()
    }

    // Reads a list of export names, or none when any is malformed.
    fn read_names(r: &mut Reader) -> Option<Vec<String>> {
        (0..r.count()?).map(|_| r.name()).collect()
    }

    impl StateObject {
        // Returns how deeply collections and grown-from objects are nested inside this one.
        pub fn nesting(&self) -> usize {
            let taken = self.subobjects.iter().filter_map(|subobject| match subobject {
                Subobject::Collection { collection, .. } => Some(collection.nesting() + 1),
                _ => None,
            });
            self.grows.iter().map(|grows| grows.nesting() + 1).chain(taken).max().unwrap_or(0)
        }

        // Returns every root signature and library key the state object uses, nested ones included.
        pub fn keys(&self) -> Vec<Key> {
            let mut out = Vec::new();
            self.gather_keys(&mut out, false);
            out
        }

        // Returns only the root signature keys the state object uses, nested ones included.
        pub fn roots(&self) -> Vec<Key> {
            let mut out = Vec::new();
            self.gather_keys(&mut out, true);
            out
        }

        // Collects keys from this object and everything nested in it, optionally roots only.
        fn gather_keys(&self, out: &mut Vec<Key>, roots_only: bool) {
            if let Some(grows) = &self.grows {
                grows.gather_keys(out, roots_only);
            }
            for subobject in &self.subobjects {
                match subobject {
                    Subobject::GlobalRoot(key) | Subobject::LocalRoot(key) => out.push(*key),
                    Subobject::Library { dxil, .. } if !roots_only => out.push(*dxil),
                    Subobject::Collection { collection, .. } => collection.gather_keys(out, roots_only),
                    _ => {}
                }
            }
        }

        // Writes the state object as a record.
        pub fn encode(&self) -> Vec<u8> {
            let mut w = Writer(Vec::with_capacity(256));
            self.write(&mut w);
            w.0
        }

        // Writes the kind, the grown-from object and each subobject in order.
        fn write(&self, w: &mut Writer) {
            w.u32(self.kind);
            match &self.grows {
                Some(grows) => {
                    w.u32(1);
                    grows.write(w);
                }
                None => w.u32(0),
            }
            w.u32(self.subobjects.len() as u32);
            for subobject in &self.subobjects {
                match subobject {
                    Subobject::Config(flags) => {
                        w.u32(state::CONFIG);
                        w.u32(*flags);
                    }
                    Subobject::GlobalRoot(key) => {
                        w.u32(state::GLOBAL_ROOT_SIGNATURE);
                        w.bytes(key);
                    }
                    Subobject::LocalRoot(key) => {
                        w.u32(state::LOCAL_ROOT_SIGNATURE);
                        w.bytes(key);
                    }
                    Subobject::NodeMask(mask) => {
                        w.u32(state::NODE_MASK);
                        w.u32(*mask);
                    }
                    Subobject::Library { dxil, exports } => {
                        w.u32(state::DXIL_LIBRARY);
                        w.bytes(dxil);
                        write_exports(w, exports);
                    }
                    Subobject::Collection { collection, exports } => {
                        w.u32(state::EXISTING_COLLECTION);
                        collection.write(w);
                        write_exports(w, exports);
                    }
                    Subobject::Association { subobject, exports } => {
                        w.u32(state::ASSOCIATION);
                        w.u32(*subobject);
                        write_names(w, exports);
                    }
                    Subobject::DxilAssociation { subobject, exports } => {
                        w.u32(state::DXIL_ASSOCIATION);
                        w.text(Some(subobject));
                        write_names(w, exports);
                    }
                    Subobject::ShaderConfig { payload, attributes } => {
                        w.u32(state::SHADER_CONFIG);
                        w.u32(*payload);
                        w.u32(*attributes);
                    }
                    Subobject::PipelineConfig(depth) => {
                        w.u32(state::PIPELINE_CONFIG);
                        w.u32(*depth);
                    }
                    Subobject::HitGroup(group) => {
                        w.u32(state::HIT_GROUP);
                        w.u32(group.kind);
                        w.text(Some(&group.export));
                        for import in [&group.any_hit, &group.closest_hit, &group.intersection] {
                            w.text(import.as_deref());
                        }
                    }
                    Subobject::PipelineConfig1 { depth, flags } => {
                        w.u32(state::PIPELINE_CONFIG1);
                        w.u32(*depth);
                        w.u32(*flags);
                    }
                }
            }
        }

        // Reads a state object record, or none when it is malformed or has bytes left over.
        pub fn decode(bytes: &[u8]) -> Option<StateObject> {
            let mut r = Reader(bytes);
            let object = StateObject::read(&mut r, 0)?;
            r.0.is_empty().then_some(object)
        }

        // Reads one state object, refusing deep nesting, unknown kinds and associations pointing outside.
        fn read(r: &mut Reader, depth: usize) -> Option<StateObject> {
            if depth > MAX_NESTING {
                return None;
            }
            let kind = r.u32()?;
            if !matches!(kind, state::COLLECTION | state::RAYTRACING_PIPELINE) {
                return None;
            }
            let grows = match r.u32()? {
                0 => None,
                1 => Some(Box::new(StateObject::read(r, depth + 1)?)),
                _ => return None,
            };
            let count = r.count()?;
            let mut subobjects = Vec::with_capacity(count);
            for _ in 0..count {
                subobjects.push(match r.u32()? {
                    state::CONFIG => Subobject::Config(r.u32()?),
                    state::GLOBAL_ROOT_SIGNATURE => Subobject::GlobalRoot(r.key()?),
                    state::LOCAL_ROOT_SIGNATURE => Subobject::LocalRoot(r.key()?),
                    state::NODE_MASK => Subobject::NodeMask(r.u32()?),
                    state::DXIL_LIBRARY => Subobject::Library { dxil: r.key()?, exports: read_exports(r)? },
                    state::EXISTING_COLLECTION => Subobject::Collection {
                        collection: Box::new(StateObject::read(r, depth + 1)?),
                        exports: read_exports(r)?,
                    },
                    state::ASSOCIATION => Subobject::Association { subobject: r.u32()?, exports: read_names(r)? },
                    state::DXIL_ASSOCIATION => {
                        Subobject::DxilAssociation { subobject: r.name()?, exports: read_names(r)? }
                    }
                    state::SHADER_CONFIG => Subobject::ShaderConfig { payload: r.u32()?, attributes: r.u32()? },
                    state::PIPELINE_CONFIG => Subobject::PipelineConfig(r.u32()?),
                    state::HIT_GROUP => Subobject::HitGroup(HitGroup {
                        kind: r.u32()?,
                        export: r.name()?,
                        any_hit: r.text()?,
                        closest_hit: r.text()?,
                        intersection: r.text()?,
                    }),
                    state::PIPELINE_CONFIG1 => Subobject::PipelineConfig1 { depth: r.u32()?, flags: r.u32()? },
                    _ => return None,
                });
            }
            let points_inside = |subobject: &Subobject| match subobject {
                Subobject::Association { subobject, .. } => (*subobject as usize) < count,
                _ => true,
            };
            subobjects.iter().all(points_inside).then_some(StateObject { kind, grows, subobjects })
        }
    }
}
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

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct HeapProperties {
        pub kind: u32,
        pub cpu_page: u32,
        pub memory_pool: u32,
        pub creation_nodes: u32,
        pub visible_nodes: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct ResourceDesc {
        pub dimension: u32,
        pub alignment: u64,
        pub width: u64,
        pub height: u32,
        pub depth_or_array_size: u16,
        pub mip_levels: u16,
        pub format: u32,
        pub sample_count: u32,
        pub sample_quality: u32,
        pub layout: u32,
        pub flags: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct ResourceDesc1 {
        pub dimension: u32,
        pub alignment: u64,
        pub width: u64,
        pub height: u32,
        pub depth_or_array_size: u16,
        pub mip_levels: u16,
        pub format: u32,
        pub sample_count: u32,
        pub sample_quality: u32,
        pub layout: u32,
        pub flags: u32,
        pub feedback_mip_region: [u32; 3],
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct AllocationInfo {
        pub size: u64,
        pub alignment: u64,
    }

    #[repr(C)]
    pub struct HeapDesc {
        pub size: u64,
        pub properties: HeapProperties,
        pub alignment: u64,
        pub flags: u32,
    }

    #[repr(C)]
    pub struct QueueDesc {
        pub kind: i32,
        pub priority: i32,
        pub flags: u32,
        pub node_mask: u32,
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
        same!(D3D12_HEAP_PROPERTIES, raw::HeapProperties, Type = kind, CPUPageProperty = cpu_page,
            MemoryPoolPreference = memory_pool, CreationNodeMask = creation_nodes, VisibleNodeMask = visible_nodes);
        same!(D3D12_RESOURCE_DESC, raw::ResourceDesc, Dimension = dimension, Alignment = alignment, Width = width,
            Height = height, DepthOrArraySize = depth_or_array_size, MipLevels = mip_levels, Format = format,
            SampleDesc = sample_count, Layout = layout, Flags = flags);
        same!(D3D12_RESOURCE_DESC1, raw::ResourceDesc1, Dimension = dimension, Alignment = alignment, Width = width,
            Height = height, DepthOrArraySize = depth_or_array_size, MipLevels = mip_levels, Format = format,
            SampleDesc = sample_count, Layout = layout, Flags = flags, SamplerFeedbackMipRegion = feedback_mip_region);
        assert_eq!(offset_of!(D3D12_RESOURCE_DESC, SampleDesc) + 4, offset_of!(raw::ResourceDesc, sample_quality));
        same!(D3D12_RESOURCE_ALLOCATION_INFO, raw::AllocationInfo, SizeInBytes = size, Alignment = alignment);
        same!(D3D12_HEAP_DESC, raw::HeapDesc, SizeInBytes = size, Properties = properties, Alignment = alignment,
            Flags = flags);
        same!(D3D12_COMMAND_QUEUE_DESC, raw::QueueDesc, Type = kind, Priority = priority, Flags = flags,
            NodeMask = node_mask);
        for (real, mine) in [
            (size_of::<D3D12_HEAP_PROPERTIES>(), size_of::<raw::HeapProperties>()),
            (size_of::<D3D12_RESOURCE_DESC>(), size_of::<raw::ResourceDesc>()),
            (size_of::<D3D12_RESOURCE_DESC1>(), size_of::<raw::ResourceDesc1>()),
            (size_of::<D3D12_RESOURCE_ALLOCATION_INFO>(), size_of::<raw::AllocationInfo>()),
            (size_of::<D3D12_HEAP_DESC>(), size_of::<raw::HeapDesc>()),
            (size_of::<D3D12_COMMAND_QUEUE_DESC>(), size_of::<raw::QueueDesc>()),
        ] {
            assert_eq!(real, mine);
        }
    }
}

// ------------ Direct3D 12 Pipelines Tests ------------
// Graphics and compute pipelines and ray tracing state objects read back as written, stream sizes and splitting,
// unknown or cut subobjects, newer blocks in classic form and omitted state.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_graphics_pipeline_reads_back_as_it_was_written() {
        let pso = sample_graphics();
        let bytes = pso.encode();
        assert_eq!(GraphicsPso::decode(&bytes), Some(pso.clone()));
        assert_eq!(pso.keys(), vec![[1; 20], [2; 20], [3; 20]]);
        assert!(GraphicsPso::decode(&bytes[..bytes.len() - 1]).is_none());
        let mut longer = bytes;
        longer.push(0);
        assert!(GraphicsPso::decode(&longer).is_none());
    }

    #[test]
    fn the_stream_sizes_match_the_fixed_state_the_hooks_copy() {
        let size = |kind| subobject_layout(kind).map(|(size, _)| size);
        assert_eq!(size(sub::BLEND), Some(BLEND_BYTES));
        assert_eq!(size(sub::RASTERIZER), Some(RASTERIZER_BYTES));
        assert_eq!(size(sub::DEPTH_STENCIL), Some(DEPTH_STENCIL_BYTES));
        assert_eq!(size(sub::DEPTH_STENCIL1), Some(DEPTH_STENCIL_BYTES + 4));
        for kind in sub::VS..=sub::CS {
            assert_eq!(size(kind), Some(16), "a shader's pointer and length");
        }
        assert_eq!(subobject_layout(sub::SERIALIZED_ROOT_SIGNATURE), Some((16, 8)), "a blob's pointer and length");
    }

    #[test]
    fn a_compute_pipeline_reads_back_as_it_was_written() {
        let pso = ComputePso { root_signature: NONE, shader: [5; 20], node_mask: 1, flags: 2 };
        assert_eq!(ComputePso::decode(&pso.encode()), Some(pso.clone()));
        assert_eq!(pso.keys(), vec![[5; 20]]);
        assert!(ComputePso::decode(&[0; 10]).is_none());
    }

    #[test]
    fn a_units_key_turns_on_the_stage_the_shader_and_the_root_signature() {
        let (root, other_root, vs, ps) = ([1u8; 20], [9u8; 20], [2u8; 20], [3u8; 20]);
        assert_ne!(stage_unit(sub::VS as u8, &vs, &root), stage_unit(sub::PS as u8, &vs, &root), "stage");
        assert_ne!(stage_unit(sub::VS as u8, &vs, &root), stage_unit(sub::VS as u8, &ps, &root), "shader");
        assert_ne!(stage_unit(sub::VS as u8, &vs, &root), stage_unit(sub::VS as u8, &vs, &other_root), "root");

        let mut pso = sample_graphics();
        pso.root_signature = root;
        pso.shaders = [vs, ps, NONE, NONE, NONE];
        assert_eq!(
            pso.stage_units(),
            vec![stage_unit(sub::VS as u8, &vs, &root), stage_unit(sub::PS as u8, &ps, &root)],
            "one unit per non-empty stage"
        );
        let mut state_only = pso.clone();
        state_only.topology = 1;
        state_only.dsv_format = 45;
        state_only.sample_mask = 7;
        assert_eq!(state_only.stage_units(), pso.stage_units(), "fixed-function state is free of the unit");

        let compute = ComputePso { root_signature: root, shader: vs, node_mask: 0, flags: 0 };
        assert_eq!(compute.stage_units(), vec![stage_unit(sub::CS as u8, &vs, &root)]);
        assert!(ComputePso { root_signature: root, shader: NONE, node_mask: 0, flags: 0 }.stage_units().is_empty());
    }

    fn subobject(kind: u32, data: &[u8], align: usize) -> Vec<u8> {
        let mut out = kind.to_le_bytes().to_vec();
        out.resize(align.max(4), 0);
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(8) * 8, 0);
        out
    }

    #[test]
    fn a_stream_is_split_at_eight_byte_boundaries() {
        let mut stream = subobject(sub::ROOT_SIGNATURE, &[1; 8], 8);
        stream.extend(subobject(sub::SAMPLE_MASK, &[2; 4], 4));
        stream.extend(subobject(sub::VS, &[3; 16], 8));
        stream.extend(subobject(sub::RT_FORMATS, &[4; 36], 4));
        stream.extend(subobject(sub::TOPOLOGY, &[5; 4], 4));
        let parts = parse_stream(&stream).unwrap();
        let kinds: Vec<u32> = parts.iter().map(|(k, _)| *k).collect();
        assert_eq!(kinds, vec![sub::ROOT_SIGNATURE, sub::SAMPLE_MASK, sub::VS, sub::RT_FORMATS, sub::TOPOLOGY]);
        assert_eq!(parts[0].1, &[1; 8]);
        assert_eq!(parts[1].1, &[2; 4]);
        assert_eq!(parts[2].1, &[3; 16]);
        assert_eq!(parts[3].1.len(), 36);
        assert_eq!(parts[4].1, &[5; 4]);
    }

    #[test]
    fn a_stream_with_an_unknown_or_cut_subobject_is_refused() {
        assert_eq!(parse_stream(&subobject(99, &[0; 4], 4)), Err(StreamError::Unknown(99)));
        let stream = subobject(sub::VS, &[3; 16], 8);
        assert_eq!(parse_stream(&stream[..stream.len() - 1]), Err(StreamError::Cut));
        assert_eq!(parse_stream(&[]), Ok(Vec::new()));
    }

    #[test]
    fn an_unreal_style_stream_with_its_empty_extra_subobjects_reads() {
        let mut stream = subobject(sub::FLAGS, &[0; 4], 4);
        stream.extend(subobject(sub::ROOT_SIGNATURE, &[1; 8], 8));
        stream.extend(subobject(sub::VS, &[3; 16], 8));
        stream.extend(subobject(sub::STREAM_OUTPUT, &[0; STREAM_OUTPUT_BYTES], 8));
        stream.extend(subobject(sub::AS, &[0; 16], 8));
        stream.extend(subobject(sub::MS, &[0; 16], 8));
        stream.extend(subobject(sub::DEPTH_STENCIL1, &[0; DEPTH_STENCIL_BYTES + 4], 4));
        stream.extend(subobject(sub::VIEW_INSTANCING, &[0; VIEW_INSTANCING_BYTES], 8));
        stream.extend(subobject(sub::DEPTH_STENCIL2, &[0; DEPTH_STENCIL2_BYTES], 4));
        stream.extend(subobject(sub::RASTERIZER1, &[0; RASTERIZER1_BYTES], 4));
        stream.extend(subobject(sub::RASTERIZER2, &[0; RASTERIZER2_BYTES], 4));
        let kinds: Vec<u32> = parse_stream(&stream).unwrap().iter().map(|(k, _)| *k).collect();
        assert_eq!(
            kinds,
            vec![
                sub::FLAGS,
                sub::ROOT_SIGNATURE,
                sub::VS,
                sub::STREAM_OUTPUT,
                sub::AS,
                sub::MS,
                sub::DEPTH_STENCIL1,
                sub::VIEW_INSTANCING,
                sub::DEPTH_STENCIL2,
                sub::RASTERIZER1,
                sub::RASTERIZER2
            ]
        );
    }

    #[test]
    fn newer_rasterizer_and_depth_blocks_become_the_nearest_classic_ones() {
        let mut one = default_rasterizer();
        one[12..16].copy_from_slice(&(-4.0f32).to_bits().to_le_bytes());
        let classic = rasterizer_from1(&one).unwrap();
        assert_eq!(&classic[12..16], &(-4i32).to_le_bytes());
        assert_eq!(&classic[..12], &one[..12]);
        for (bias, whole) in [(0.5f32, 1i32), (-2.4, -2), (f32::NAN, 0), (f32::INFINITY, i32::MAX), (-1e12, i32::MIN)] {
            one[12..16].copy_from_slice(&bias.to_bits().to_le_bytes());
            assert_eq!(
                &rasterizer_from1(&one).unwrap()[12..16],
                &whole.to_le_bytes(),
                "a depth bias of {bias} is rounded"
            );
        }
        assert!(rasterizer_from1(&one[..RASTERIZER1_BYTES - 1]).is_none());

        let two = words(&[3, 3, 0, 2.0f32.to_bits(), 0, 0, 1, 1, 0, 0]);
        let classic = rasterizer_from2(&two).unwrap();
        assert_eq!(classic, words(&[3, 3, 0, 2, 0, 0, 1, 0, 1, 0, 0])[..], "alpha-antialiased lines");
        assert_eq!(&rasterizer_from2(&words(&[3, 3, 0, 0, 0, 0, 1, 2, 0, 0])).unwrap()[28..36], &words(&[1, 0])[..]);
        let narrow = rasterizer_from2(&words(&[3, 3, 0, 0.25f32.to_bits(), 0, 0, 1, 3, 0, 0])).unwrap();
        assert_eq!(&narrow[12..16], &0u32.to_le_bytes());
        assert_eq!(&narrow[28..36], &words(&[1, 0])[..], "narrow quad lines are kept as wide ones");
        assert!(rasterizer_from2(&two[..RASTERIZER2_BYTES - 4]).is_none());

        let classic = default_depth_stencil();
        let mut two = vec![0u8; DEPTH_STENCIL2_BYTES];
        two[..16].copy_from_slice(&classic[..16]);
        for at in [16, 36] {
            two[at..at + 16].copy_from_slice(&classic[20..36]);
            two[at + 16] = 0xff;
            two[at + 17] = 0xff;
        }
        assert_eq!(depth_stencil_from2(&two), Some(classic));
        two[36 + 17] = 0x0f;
        two[56] = 1;
        assert_eq!(depth_stencil_from2(&two), Some(classic), "the front face's masks and no depth bounds test");
        assert!(depth_stencil_from2(&two[..DEPTH_STENCIL2_BYTES - 1]).is_none());
    }

    fn sample_state() -> StateObject {
        let export = |name: &str| Export { name: name.into(), rename: None, flags: 0 };
        let collection = StateObject {
            kind: state::COLLECTION,
            grows: None,
            subobjects: vec![
                Subobject::Library { dxil: [4; 20], exports: vec![export("Miss")] },
                Subobject::ShaderConfig { payload: 16, attributes: 8 },
            ],
        };
        StateObject {
            kind: state::RAYTRACING_PIPELINE,
            grows: None,
            subobjects: vec![
                Subobject::Config(4),
                Subobject::GlobalRoot([1; 20]),
                Subobject::LocalRoot([2; 20]),
                Subobject::NodeMask(1),
                Subobject::Library {
                    dxil: [3; 20],
                    exports: vec![
                        export("RayGen"),
                        Export { name: "Hit".into(), rename: Some("ClosestHit".into()), flags: 0 },
                    ],
                },
                Subobject::Collection { collection: Box::new(collection), exports: Vec::new() },
                Subobject::Association { subobject: 2, exports: vec!["HitGroup".into()] },
                Subobject::DxilAssociation {
                    subobject: "Config".into(),
                    exports: vec!["RayGen".into(), "Miss".into()],
                },
                Subobject::ShaderConfig { payload: 32, attributes: 8 },
                Subobject::PipelineConfig(1),
                Subobject::HitGroup(HitGroup {
                    kind: 0,
                    export: "HitGroup".into(),
                    any_hit: None,
                    closest_hit: Some("Hit".into()),
                    intersection: None,
                }),
                Subobject::PipelineConfig1 { depth: 2, flags: 0x100 },
            ],
        }
    }

    #[test]
    fn a_state_object_with_its_collection_and_the_object_it_grew_from_reads_back_as_it_was_written() {
        let object = sample_state();
        let bytes = object.encode();
        assert_eq!(StateObject::decode(&bytes), Some(object.clone()));
        assert_eq!(object.keys(), vec![[1; 20], [2; 20], [3; 20], [4; 20]], "roots, libraries and the collection's");
        assert!(StateObject::decode(&bytes[..bytes.len() - 1]).is_none());
        let mut longer = bytes;
        longer.push(0);
        assert!(StateObject::decode(&longer).is_none());

        let grown = StateObject {
            kind: state::RAYTRACING_PIPELINE,
            grows: Some(Box::new(object.clone())),
            subobjects: vec![Subobject::Library { dxil: [9; 20], exports: Vec::new() }],
        };
        assert_eq!(StateObject::decode(&grown.encode()), Some(grown.clone()));
        assert_eq!(grown.keys().last(), Some(&[9; 20]), "what it grew from comes first");
    }

    #[test]
    fn a_state_object_that_could_not_be_rebuilt_is_refused() {
        let mut work_graph = sample_state();
        work_graph.kind = 4;
        assert!(StateObject::decode(&work_graph.encode()).is_none(), "only collections and ray tracing pipelines");
        let mut outside = sample_state();
        outside.subobjects.push(Subobject::Association { subobject: 99, exports: Vec::new() });
        assert!(StateObject::decode(&outside.encode()).is_none(), "an association names a subobject in its own list");
        let mut long = sample_state();
        long.subobjects
            .push(Subobject::DxilAssociation { subobject: "x".repeat(MAX_EXPORT_NAME + 1), exports: Vec::new() });
        assert!(StateObject::decode(&long.encode()).is_none());
        let mut deep = sample_state();
        for _ in 0..=MAX_NESTING {
            deep =
                StateObject { kind: state::RAYTRACING_PIPELINE, grows: Some(Box::new(deep)), subobjects: Vec::new() };
        }
        assert!(StateObject::decode(&deep.encode()).is_none(), "growing is followed only so far");
    }

    #[test]
    fn a_state_object_reads_back_up_to_the_nesting_its_record_can_hold() {
        let mut object = sample_state();
        assert_eq!(object.nesting(), 1, "the collection it takes in");
        while object.nesting() < MAX_NESTING {
            object =
                StateObject { kind: state::RAYTRACING_PIPELINE, grows: Some(Box::new(object)), subobjects: Vec::new() };
        }
        assert_eq!(StateObject::decode(&object.encode()).map(|read| read.nesting()), Some(MAX_NESTING));
        let deeper =
            StateObject { kind: state::RAYTRACING_PIPELINE, grows: Some(Box::new(object)), subobjects: Vec::new() };
        assert_eq!(deeper.nesting(), MAX_NESTING + 1);
        assert!(StateObject::decode(&deeper.encode()).is_none());
    }

    #[test]
    fn omitted_state_is_what_windows_fills_in_not_zeros() {
        let rasterizer = default_rasterizer();
        assert_eq!(&rasterizer[..4], &3u32.to_le_bytes(), "solid fill");
        assert_eq!(&rasterizer[24..28], &1u32.to_le_bytes(), "depth clip on");
        let depth = default_depth_stencil();
        assert_eq!(&depth[..4], &1u32.to_le_bytes(), "depth test on");
        assert_eq!(depth[16], 0xff);
        let blend = default_blend();
        assert_eq!(blend[8 + 40 * 7 + 36], 0x0f, "every target writes all channels");
        assert_eq!(&blend[8 + 32..8 + 36], &4u32.to_le_bytes(), "no logic op");
    }

    #[test]
    fn absurd_input_layouts_are_refused() {
        let mut pso = sample_graphics();
        pso.input = vec![pso.input[0].clone(); MAX_ELEMENTS + 1];
        assert!(GraphicsPso::decode(&pso.encode()).is_none());
        let mut pso = sample_graphics();
        pso.input[0].name = "x".repeat(MAX_NAME + 1);
        assert!(GraphicsPso::decode(&pso.encode()).is_none());
    }

    #[test]
    fn the_largest_layout_the_recorder_keeps_still_reads() {
        let mut pso = sample_graphics();
        let mut element = pso.input[0].clone();
        element.name = "x".repeat(MAX_NAME);
        pso.input = vec![element; MAX_ELEMENTS];
        assert_eq!(GraphicsPso::decode(&pso.encode()), Some(pso));
    }
}
