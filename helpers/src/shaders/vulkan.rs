// ------------ Vulkan Records ------------
// The Vulkan objects the recorder layer saves, as plain data: SPIR-V modules are blobs, so are pipeline layouts, render
// passes and the device (each behind a magic), and graphics and compute pipelines are items naming them by key.

use super::d3d12::NONE;
use super::pack::Key;

pub const SPIRV_MAGIC: u32 = 0x0723_0203;
pub const MAX_SPIRV: usize = 16 << 20;
const LAYOUT_MAGIC: &[u8; 4] = b"VKPL";
const PASS_MAGIC: &[u8; 4] = b"VKRP";
const DEVICE_MAGIC: &[u8; 4] = b"VKDV";
const ABSENT: u32 = u32::MAX;
pub const MAX_COUNT: usize = 4096;
pub const MAX_TEXT: usize = 256;
pub const MAX_SPEC_BYTES: usize = 16 * 1024;
pub const MAX_FEATURE_WORDS: usize = 256;
pub const SAMPLER_WORDS: usize = 17;
pub const ATTACHMENT_WORDS: usize = 9;
pub const DEPENDENCY_WORDS: usize = 8;
pub const REFERENCE_WORDS: usize = 3;
pub const NO_REDUCTION: u32 = u32::MAX;

pub const VERTEX: usize = 0;
pub const ASSEMBLY: usize = 1;
pub const TESSELLATION: usize = 2;
pub const VIEWPORT: usize = 3;
pub const RASTER: usize = 4;
pub const MULTISAMPLE: usize = 5;
pub const DEPTH: usize = 6;
pub const BLEND: usize = 7;
pub const DYNAMIC: usize = 8;
pub const RENDERING: usize = 9;
pub const STATES: usize = 10;

pub type Sampler = [u32; SAMPLER_WORDS];
pub type Reference = [u32; REFERENCE_WORDS];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stage {
    pub stage: u32,
    pub flags: u32,
    pub module: Key,
    pub entry: String,
    pub map: Vec<[u32; 3]>,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Graphics {
    pub flags: u32,
    pub device: Key,
    pub layout: Key,
    pub render_pass: Key,
    pub subpass: u32,
    pub stages: Vec<Stage>,
    pub states: [Option<Vec<u32>>; STATES],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Compute {
    pub flags: u32,
    pub device: Key,
    pub layout: Key,
    pub stage: Stage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub binding: u32,
    pub kind: u32,
    pub count: u32,
    pub stages: u32,
    pub flags: u32,
    pub samplers: Vec<Sampler>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SetLayout {
    pub flags: u32,
    pub bindings: Vec<Binding>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PipelineLayout {
    pub flags: u32,
    pub sets: Vec<SetLayout>,
    pub push: Vec<[u32; 3]>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Subpass {
    pub flags: u32,
    pub bind_point: u32,
    pub view_mask: u32,
    pub inputs: Vec<Reference>,
    pub colors: Vec<Reference>,
    pub resolves: Vec<Reference>,
    pub depth: Option<Reference>,
    pub preserve: Vec<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenderPass {
    pub version: u32,
    pub flags: u32,
    pub attachments: Vec<[u32; ATTACHMENT_WORDS]>,
    pub subpasses: Vec<Subpass>,
    pub dependencies: Vec<[u32; DEPENDENCY_WORDS]>,
    pub correlated: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Feature {
    pub kind: u32,
    pub words: Vec<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    pub api_version: u32,
    pub app: String,
    pub app_version: u32,
    pub engine: String,
    pub engine_version: u32,
    pub extensions: Vec<String>,
    pub features: Vec<Feature>,
}

// Tells whether the bytes are a whole SPIR-V module by its magic, length and size cap.
pub fn is_spirv(bytes: &[u8]) -> bool {
    bytes.len() >= 20
        && bytes.len() % 4 == 0
        && bytes.len() <= MAX_SPIRV
        && bytes[..4] == SPIRV_MAGIC.to_le_bytes()
}

// Gives the length a fixed-state block must have from the counts it holds, or none for a bad index or count.
pub fn state_len(index: usize, words: &[u32]) -> Option<usize> {
    let count = |at: usize| words.get(at).map(|w| *w as usize).filter(|n| *n <= MAX_COUNT);
    Some(match index {
        VERTEX => {
            let bindings = count(0)?;
            2 + 3 * bindings + 4 * count(1 + 3 * bindings)?
        }
        ASSEMBLY => 2,
        TESSELLATION => 1,
        VIEWPORT => {
            let viewports = if count(2)? != 0 { 6 * count(0)? } else { 0 };
            let scissors = if count(3 + viewports)? != 0 { 4 * count(1)? } else { 0 };
            4 + viewports + scissors
        }
        RASTER => 10,
        MULTISAMPLE => 6 + if count(5)? != 0 { count(0)?.div_ceil(32) } else { 0 },
        DEPTH => 21,
        BLEND => 7 + 8 * count(2)?,
        DYNAMIC => 1 + count(0)?,
        RENDERING => 4 + count(1)?,
        _ => return None,
    })
}

// ------------ Encoding ------------
// Little-endian words, raw keys, text as a length then UTF-8, and lists as a count then their entries; a reader
// refuses a cut record, trailing bytes, and counts or text past their caps.
#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    // Appends a little-endian word.
    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    // Appends each word in turn.
    fn words(&mut self, values: &[u32]) {
        values.iter().for_each(|value| self.u32(*value));
    }

    // Appends a count then each word.
    fn list(&mut self, values: &[u32]) {
        self.u32(values.len() as u32);
        self.words(values);
    }

    // Appends a count then each fixed block of words.
    fn blocks<const N: usize>(&mut self, blocks: &[[u32; N]]) {
        self.u32(blocks.len() as u32);
        blocks.iter().for_each(|block| self.words(block));
    }

    // Appends text as its length then its UTF-8 bytes.
    fn text(&mut self, text: &str) {
        self.u32(text.len() as u32);
        self.0.extend_from_slice(text.as_bytes());
    }

    // Appends a stage with its module key, entry point and specialization.
    fn stage(&mut self, stage: &Stage) {
        self.words(&[stage.stage, stage.flags]);
        self.0.extend_from_slice(&stage.module);
        self.text(&stage.entry);
        self.blocks(&stage.map);
        self.u32(stage.data.len() as u32);
        self.0.extend_from_slice(&stage.data);
    }
}

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    // Takes the next bytes, or none when the record is cut short.
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = rest;
        Some(head)
    }

    // Reads the next little-endian word.
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    // Reads the next 20-byte key.
    fn key(&mut self) -> Option<Key> {
        self.take(20)?.try_into().ok()
    }

    // Reads a count, refusing one past the cap.
    fn count(&mut self, cap: usize) -> Option<usize> {
        Some(self.u32()? as usize).filter(|n| *n <= cap)
    }

    // Reads a fixed number of words.
    fn words(&mut self, n: usize) -> Option<Vec<u32>> {
        (0..n).map(|_| self.u32()).collect()
    }

    // Reads a count then that many words.
    fn list(&mut self) -> Option<Vec<u32>> {
        let n = self.count(MAX_COUNT)?;
        self.words(n)
    }

    // Reads one fixed block of words.
    fn block<const N: usize>(&mut self) -> Option<[u32; N]> {
        self.words(N)?.try_into().ok()
    }

    // Reads a count then that many fixed blocks of words.
    fn blocks<const N: usize>(&mut self) -> Option<Vec<[u32; N]>> {
        let n = self.count(MAX_COUNT)?;
        (0..n).map(|_| self.block()).collect()
    }

    // Reads text, refusing one past the cap or bad UTF-8.
    fn text(&mut self) -> Option<String> {
        let len = self.count(MAX_TEXT)?;
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }

    // Reads a stage with its module key, entry point and specialization.
    fn stage(&mut self) -> Option<Stage> {
        let (stage, flags, module) = (self.u32()?, self.u32()?, self.key()?);
        let (entry, map) = (self.text()?, self.blocks()?);
        let len = self.count(MAX_SPEC_BYTES)?;
        Some(Stage { stage, flags, module, entry, map, data: self.take(len)?.to_vec() })
    }

    // Checks the magic at the start of a blob.
    fn magic(&mut self, magic: &[u8; 4]) -> Option<()> {
        (self.take(4)? == magic).then_some(())
    }

    // Gives the value only when every byte was read.
    fn done<T>(&self, value: T) -> Option<T> {
        self.0.is_empty().then_some(value)
    }
}

// ------------ Pipelines ------------
// Items in the pack: a pipeline names its device, layout, render pass (none for dynamic rendering) and each stage's
// module by key, and holds each fixed-state block whole, absent when the game passed none.
impl Graphics {
    // Lists every blob key the pipeline needs.
    pub fn keys(&self) -> Vec<Key> {
        let mut keys: Vec<Key> = self.stages.iter().map(|stage| stage.module).collect();
        keys.extend(self.roots());
        keys
    }

    // Lists the layout, render pass and device keys the pipeline needs.
    pub fn roots(&self) -> Vec<Key> {
        [self.layout, self.render_pass, self.device].into_iter().filter(|key| *key != NONE).collect()
    }

    // Encodes the pipeline as an item payload.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Out::default();
        out.u32(self.flags);
        for key in [&self.device, &self.layout, &self.render_pass] {
            out.0.extend_from_slice(key);
        }
        out.u32(self.subpass);
        out.u32(self.stages.len() as u32);
        self.stages.iter().for_each(|stage| out.stage(stage));
        for state in &self.states {
            match state {
                Some(words) => out.list(words),
                None => out.u32(ABSENT),
            }
        }
        out.0
    }

    // Decodes an item payload, refusing a cut one, extra bytes or a fixed-state block of the wrong length.
    pub fn decode(payload: &[u8]) -> Option<Self> {
        let mut r = In(payload);
        let flags = r.u32()?;
        let (device, layout, render_pass, subpass) = (r.key()?, r.key()?, r.key()?, r.u32()?);
        let stages = (0..r.count(8)?).map(|_| r.stage()).collect::<Option<Vec<_>>>()?;
        let mut states: [Option<Vec<u32>>; STATES] = Default::default();
        for (index, state) in states.iter_mut().enumerate() {
            let len = r.u32()?;
            if len == ABSENT {
                continue;
            }
            let words = r.words(Some(len as usize).filter(|n| *n <= 4 * MAX_COUNT)?)?;
            if state_len(index, &words)? != words.len() {
                return None;
            }
            *state = Some(words);
        }
        r.done(Graphics { flags, device, layout, render_pass, subpass, stages, states })
    }
}

impl Compute {
    // Lists every blob key the pipeline needs.
    pub fn keys(&self) -> Vec<Key> {
        let mut keys = vec![self.stage.module];
        keys.extend(self.roots());
        keys
    }

    // Lists the layout and device keys the pipeline needs.
    pub fn roots(&self) -> Vec<Key> {
        [self.layout, self.device].into_iter().filter(|key| *key != NONE).collect()
    }

    // Encodes the pipeline as an item payload.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Out::default();
        out.u32(self.flags);
        out.0.extend_from_slice(&self.device);
        out.0.extend_from_slice(&self.layout);
        out.stage(&self.stage);
        out.0
    }

    // Decodes an item payload, refusing a cut one or extra bytes.
    pub fn decode(payload: &[u8]) -> Option<Self> {
        let mut r = In(payload);
        let (flags, device, layout, stage) = (r.u32()?, r.key()?, r.key()?, r.stage()?);
        r.done(Compute { flags, device, layout, stage })
    }
}

// ------------ Blobs ------------
// A pipeline layout holds its set layouts and their immutable samplers whole, a render pass is kept in its second form
// with the version the game made it through, and the device holds the app's names and what it turned on.
impl PipelineLayout {
    // Encodes the layout as a blob behind its magic.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Out(LAYOUT_MAGIC.to_vec());
        out.u32(self.flags);
        out.u32(self.sets.len() as u32);
        for set in &self.sets {
            out.words(&[set.flags, set.bindings.len() as u32]);
            for b in &set.bindings {
                out.words(&[b.binding, b.kind, b.count, b.stages, b.flags]);
                out.blocks(&b.samplers);
            }
        }
        out.blocks(&self.push);
        out.0
    }

    // Decodes a layout blob, refusing another kind of blob or a damaged one.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = In(bytes);
        r.magic(LAYOUT_MAGIC)?;
        let flags = r.u32()?;
        let sets = (0..r.count(64)?)
            .map(|_| {
                let flags = r.u32()?;
                let bindings = (0..r.count(MAX_COUNT)?)
                    .map(|_| {
                        let (binding, kind, count, stages, flags) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?, r.u32()?);
                        Some(Binding { binding, kind, count, stages, flags, samplers: r.blocks()? })
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some(SetLayout { flags, bindings })
            })
            .collect::<Option<Vec<_>>>()?;
        let push = r.blocks()?;
        r.done(PipelineLayout { flags, sets, push })
    }
}

impl RenderPass {
    // Encodes the render pass as a blob behind its magic.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Out(PASS_MAGIC.to_vec());
        out.words(&[self.version, self.flags]);
        out.blocks(&self.attachments);
        out.u32(self.subpasses.len() as u32);
        for s in &self.subpasses {
            out.words(&[s.flags, s.bind_point, s.view_mask]);
            out.blocks(&s.inputs);
            out.blocks(&s.colors);
            out.blocks(&s.resolves);
            out.blocks(s.depth.as_slice());
            out.list(&s.preserve);
        }
        out.blocks(&self.dependencies);
        out.list(&self.correlated);
        out.0
    }

    // Decodes a render pass blob, refusing another kind of blob or a damaged one.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = In(bytes);
        r.magic(PASS_MAGIC)?;
        let (version, flags, attachments) = (r.u32()?, r.u32()?, r.blocks()?);
        let subpasses = (0..r.count(MAX_COUNT)?)
            .map(|_| {
                let (flags, bind_point, view_mask) = (r.u32()?, r.u32()?, r.u32()?);
                let (inputs, colors, resolves) = (r.blocks()?, r.blocks()?, r.blocks()?);
                let (depths, preserve) = (r.blocks::<REFERENCE_WORDS>()?, r.list()?);
                let fits = (resolves.is_empty() || resolves.len() == colors.len()) && depths.len() <= 1;
                let depth = depths.first().copied();
                fits.then_some(Subpass { flags, bind_point, view_mask, inputs, colors, resolves, depth, preserve })
            })
            .collect::<Option<Vec<_>>>()?;
        let (dependencies, correlated) = (r.blocks()?, r.list()?);
        let known = matches!(version, 1 | 2);
        r.done(RenderPass { version, flags, attachments, subpasses, dependencies, correlated }).filter(|_| known)
    }
}

impl Device {
    // Encodes the device as a blob behind its magic.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Out(DEVICE_MAGIC.to_vec());
        out.u32(self.api_version);
        out.text(&self.app);
        out.u32(self.app_version);
        out.text(&self.engine);
        out.u32(self.engine_version);
        out.u32(self.extensions.len() as u32);
        self.extensions.iter().for_each(|name| out.text(name));
        out.u32(self.features.len() as u32);
        for feature in &self.features {
            out.u32(feature.kind);
            out.list(&feature.words);
        }
        out.0
    }

    // Decodes a device blob, refusing another kind of blob or a damaged one.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut r = In(bytes);
        r.magic(DEVICE_MAGIC)?;
        let (api_version, app, app_version) = (r.u32()?, r.text()?, r.u32()?);
        let (engine, engine_version) = (r.text()?, r.u32()?);
        let extensions = (0..r.count(MAX_COUNT)?).map(|_| r.text()).collect::<Option<Vec<_>>>()?;
        let features = (0..r.count(MAX_COUNT)?)
            .map(|_| {
                let kind = r.u32()?;
                Some(Feature { kind, words: r.list().filter(|words| words.len() <= MAX_FEATURE_WORDS)? })
            })
            .collect::<Option<Vec<_>>>()?;
        r.done(Device { api_version, app, app_version, engine, engine_version, extensions, features })
    }
}

// ------------ Unity's Pipeline Cache File ------------
// vulkan_pso_cache.bin: 32 bytes of Unity's own (a format word, the engine version, the data length, the driver version
// it was written under), then the driver's pipeline cache data, which opens with Vulkan's own 32-byte header.
pub const UNITY_HEAD: usize = 32;
pub const UNITY_TEMPLATE: usize = 24;
const CACHE_HEAD: usize = 32;

pub type Template = [u8; UNITY_TEMPLATE];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheHead {
    pub vendor: u32,
    pub device: u32,
    pub uuid: [u8; 16],
}

// Reads the little-endian word at an offset, or none past the end.
fn word_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

// Reads the vendor, device and cache UUID from Vulkan's pipeline cache header, or none when it isn't one.
pub fn cache_head(data: &[u8]) -> Option<CacheHead> {
    if word_at(data, 0)? as usize != CACHE_HEAD || word_at(data, 4)? != 1 {
        return None;
    }
    let uuid = data.get(16..32)?.try_into().ok()?;
    Some(CacheHead { vendor: word_at(data, 8)?, device: word_at(data, 12)?, uuid })
}

// Splits a whole Unity cache file into its template, driver version and cache data, or none when it isn't whole.
pub fn unity_cache(file: &[u8]) -> Option<(Template, u32, &[u8])> {
    let data = file.get(UNITY_HEAD..)?;
    if word_at(file, UNITY_TEMPLATE)? as usize != data.len() || cache_head(data).is_none() {
        return None;
    }
    Some((file[..UNITY_TEMPLATE].try_into().ok()?, word_at(file, UNITY_TEMPLATE + 4)?, data))
}

// Builds a Unity cache file from a template, the driver version the data was made under and the data.
pub fn unity_file(template: &Template, driver_version: u32, data: &[u8]) -> Option<Vec<u8>> {
    let len = u32::try_from(data.len()).ok()?;
    let mut file = Vec::with_capacity(UNITY_HEAD + data.len());
    file.extend_from_slice(template);
    file.extend_from_slice(&len.to_le_bytes());
    file.extend_from_slice(&driver_version.to_le_bytes());
    file.extend_from_slice(data);
    Some(file)
}

// Builds a small graphics pipeline that uses every kind of record, for tests here and in the warm helper.
pub fn sample_graphics() -> Graphics {
    let mut states: [Option<Vec<u32>>; STATES] = Default::default();
    states[VERTEX] = Some(vec![1, 0, 32, 0, 2, 0, 0, 106, 0, 1, 0, 103, 12]);
    states[ASSEMBLY] = Some(vec![3, 0]);
    states[VIEWPORT] = Some(vec![1, 1, 0, 0]);
    states[RASTER] = Some(vec![0, 0, 0, 2, 0, 0, 0, 0, 0, 1.0f32.to_bits()]);
    states[MULTISAMPLE] = Some(vec![1, 0, 0, 0, 0, 1, u32::MAX]);
    states[DEPTH] = Some([vec![1, 1, 3, 0, 0], vec![0; 14], vec![0, 1.0f32.to_bits()]].concat());
    states[BLEND] = Some(vec![0, 0, 1, 0, 1, 0, 0, 0, 1, 0, 15, 0, 0, 0, 0]);
    states[DYNAMIC] = Some(vec![2, 0, 1]);
    let stage = |stage: u32, module: u8| Stage {
        stage,
        flags: 0,
        module: [module; 20],
        entry: "main".into(),
        map: vec![[0, 0, 4]],
        data: vec![1, 0, 0, 0],
    };
    Graphics {
        flags: 0,
        device: [7; 20],
        layout: [8; 20],
        render_pass: [9; 20],
        subpass: 0,
        stages: vec![stage(1, 1), stage(16, 2)],
        states,
    }
}

// ------------ Vulkan Records Tests ------------
#[cfg(test)]
mod tests {
    use super::*;

    fn sampler() -> Sampler {
        let mut words = [0; SAMPLER_WORDS];
        words[1] = 1;
        words[16] = NO_REDUCTION;
        words
    }

    #[test]
    fn pipelines_read_back_whole_and_name_their_blobs() {
        let graphics = sample_graphics();
        let back = Graphics::decode(&graphics.encode()).expect("decodes");
        assert_eq!(back, graphics);
        assert_eq!(graphics.keys(), vec![[1; 20], [2; 20], [8; 20], [9; 20], [7; 20]]);
        let dynamic = Graphics { render_pass: NONE, ..graphics.clone() };
        assert_eq!(dynamic.roots(), vec![[8; 20], [7; 20]]);

        let compute = Compute { flags: 0, device: [7; 20], layout: [8; 20], stage: graphics.stages[0].clone() };
        assert_eq!(Compute::decode(&compute.encode()), Some(compute.clone()));
        assert_eq!(compute.keys(), vec![[1; 20], [8; 20], [7; 20]]);
    }

    #[test]
    fn a_cut_padded_or_misshapen_pipeline_is_refused() {
        let bytes = sample_graphics().encode();
        assert!(Graphics::decode(&bytes[..bytes.len() - 1]).is_none());
        assert!(Graphics::decode(&[bytes.as_slice(), &[0]].concat()).is_none());
        let mut wrong = sample_graphics();
        wrong.states[RASTER] = Some(vec![0; 9]);
        assert!(Graphics::decode(&wrong.encode()).is_none(), "a raster block is ten words");
        wrong.states[RASTER] = None;
        wrong.states[VERTEX] = Some(vec![1, 0, 32, 0, 1]);
        assert!(Graphics::decode(&wrong.encode()).is_none(), "one attribute needs four words");
    }

    #[test]
    fn fixed_state_lengths_follow_their_counts() {
        assert_eq!(state_len(VERTEX, &[0, 0]), Some(2));
        assert_eq!(state_len(VIEWPORT, &[1, 1, 1, 0, 0, 0, 0, 0, 0, 1]), Some(14));
        assert_eq!(state_len(VIEWPORT, &[1, 1, 0, 0]), Some(4));
        assert_eq!(state_len(MULTISAMPLE, &[64, 0, 0, 0, 0, 1]), Some(8));
        assert_eq!(state_len(BLEND, &[0, 0, 2]), Some(23));
        assert_eq!(state_len(RENDERING, &[0, 1, 44, 0, 0]), Some(5));
        assert_eq!(state_len(DYNAMIC, &[]), None);
        assert_eq!(state_len(STATES, &[0]), None);
        assert_eq!(state_len(DYNAMIC, &[u32::MAX]), None, "a count past the cap");
    }

    #[test]
    fn layouts_render_passes_and_devices_read_back_and_refuse_each_other() {
        let binding = Binding { binding: 0, kind: 1, count: 1, stages: 16, flags: 0, samplers: vec![sampler()] };
        let layout = PipelineLayout {
            flags: 0,
            sets: vec![SetLayout { flags: 0, bindings: vec![binding] }, SetLayout::default()],
            push: vec![[17, 0, 64]],
        };
        let pass = RenderPass {
            version: 2,
            flags: 0,
            attachments: vec![[0, 44, 1, 1, 0, 2, 1, 0, 1000001002]],
            subpasses: vec![Subpass {
                bind_point: 0,
                colors: vec![[0, 2, 1]],
                depth: Some([1, 3, 2]),
                ..Subpass::default()
            }],
            dependencies: vec![[u32::MAX, 0, 1024, 1024, 0, 256, 0, 0]],
            correlated: vec![],
        };
        let device = Device {
            api_version: 1 << 22 | 2 << 12,
            app: "Endfield".into(),
            engine: "Unity".into(),
            extensions: vec!["VK_KHR_swapchain".into()],
            features: vec![Feature { kind: 1000059000, words: vec![1; 55] }],
            ..Device::default()
        };
        assert_eq!(PipelineLayout::decode(&layout.encode()), Some(layout.clone()));
        assert_eq!(RenderPass::decode(&pass.encode()), Some(pass.clone()));
        assert_eq!(Device::decode(&device.encode()), Some(device.clone()));
        assert!(PipelineLayout::decode(&pass.encode()).is_none());
        assert!(Device::decode(&layout.encode()).is_none());
        assert!(RenderPass::decode(&RenderPass { version: 3, ..pass }.encode()).is_none());
    }

    #[test]
    fn a_unity_cache_file_splits_and_builds_back_around_the_drivers_data() {
        let mut data = [32u32, 1, 0x10de, 0x2b85].iter().flat_map(|w| w.to_le_bytes()).collect::<Vec<u8>>();
        data.extend([0x51; 16]);
        data.extend(b"driver entries");
        let mut template = [0u8; UNITY_TEMPLATE];
        template[..4].copy_from_slice(&0x8000_0004u32.to_le_bytes());
        template[4..8].copy_from_slice(&2021u32.to_le_bytes());
        let driver = (621 << 22) | (47 << 14);
        let file = unity_file(&template, driver, &data).expect("fits");
        assert_eq!(file.len(), UNITY_HEAD + data.len());
        assert_eq!(unity_cache(&file), Some((template, driver, &data[..])));
        let head = cache_head(&data).expect("a Vulkan header");
        assert_eq!((head.vendor, head.device, head.uuid), (0x10de, 0x2b85, [0x51; 16]));
        assert!(unity_cache(&file[..file.len() - 1]).is_none(), "a cut file's length no longer matches");
        let mut foreign = file.clone();
        foreign[UNITY_HEAD] = 16;
        assert!(unity_cache(&foreign).is_none(), "the data must open with Vulkan's header");
    }

    #[test]
    fn spirv_is_known_by_its_magic_and_whole_words() {
        let mut module = SPIRV_MAGIC.to_le_bytes().to_vec();
        module.resize(20, 0);
        assert!(is_spirv(&module));
        assert!(!is_spirv(&module[..19]));
        assert!(!is_spirv(&[0u8; 20]));
    }
}
