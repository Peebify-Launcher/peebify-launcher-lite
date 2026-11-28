// ------------ Learned Pipelines ------------
// A Unity game on Direct3D 12 builds its root signatures as it runs, so where the driver caches each stage on its own,
// the game files' shaders are paired with the root signatures its recorded pipelines used for the same resource counts.

use std::collections::{HashMap, HashSet};
use std::mem::size_of;
use std::time::{Duration, Instant};

use peebify_helpers::shaders::d3d12::{
    default_blend, default_depth_stencil, default_rasterizer, stage_unit, sub, ComputePso, GraphicsPso, InputElement,
    NONE,
};
use peebify_helpers::shaders::dxbc::{self, Binding, Container, Counts, Element, Stage};
use peebify_helpers::shaders::pack::{Key, Record};
use peebify_helpers::shaders::rootsig::{self, Ranges, ALLOW_INPUT_LAYOUT};

use super::library::Library;
use super::plan::{keep, Plan, PlanBudget, PlanStop};

pub(super) const LEARN_TIME: Duration = Duration::from_secs(2 * 60);
pub(super) const LEARN_BEFORE_LAUNCH: Duration = Duration::from_secs(10);
const MAX_EXAMINED: usize = 5_000_000;
const CLOCK_EVERY: usize = 1024;
const KEY_BYTES: u64 = size_of::<Key>() as u64;

// ------------ Learning From Recorded Pipelines ------------
// Each recorded or shared pipeline of only a vertex and pixel shader, and each compute pipeline, teaches the root
// signatures used for its stages' resource counts, in recording order with this PC's own first.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Shape {
    Pair(Counts, Counts),
    Compute(Counts),
}

struct Shader {
    key: Key,
    stage: Stage,
    counts: Counts,
    bindings: Vec<Binding>,
    inputs: Vec<Element>,
    outputs: Vec<Element>,
}

impl Shader {
    // Reads a Direct3D 12 vertex, pixel or compute shader up to model 5.1, or nothing for any other.
    fn read(key: Key, bytes: &[u8]) -> Option<Shader> {
        let c = Container::parse(bytes)?;
        let stage = c.stage();
        if c.is_dxil() || c.version()? > (5, 1) || !matches!(stage, Stage::Vertex | Stage::Pixel | Stage::Compute) {
            return None;
        }
        let bindings = c.bindings();
        Some(Shader { key, stage, counts: dxbc::counts(&bindings), bindings, inputs: c.inputs(), outputs: c.outputs() })
    }

    // Returns roughly how many bytes this shader takes in memory, for the plan's budget.
    fn bytes(&self) -> u64 {
        let elements = (self.inputs.len() + self.outputs.len()) * size_of::<Element>();
        (size_of::<Shader>() + elements + self.bindings.len() * size_of::<Binding>()) as u64
    }

    // Returns the stage number the shader's stage unit key is made with.
    fn unit_stage(&self) -> u8 {
        let stage = match self.stage {
            Stage::Vertex => sub::VS,
            Stage::Pixel => sub::PS,
            _ => sub::CS,
        };
        stage as u8
    }
}

#[derive(Default)]
struct Learning {
    roots: HashMap<Shape, Vec<Key>>,
    parts: HashSet<(Stage, Counts)>,
}

// Learns which root signatures recorded pipelines used for each shape of resource counts.
fn learn<'a>(
    pipelines: &[Record],
    blob: &'a dyn Fn(&Key) -> Option<&'a [u8]>,
    budget: &mut PlanBudget,
) -> Result<Learning, PlanStop> {
    let (mut learning, mut read) = (Learning::default(), HashMap::<Key, Option<Counts>>::new());
    for item in pipelines {
        budget.tick()?;
        let (stages, root) = match item {
            Record::Graphics12(pso) if pso.shaders[2..].iter().all(|key| *key == NONE) => {
                (vec![(Stage::Vertex, pso.shaders[0]), (Stage::Pixel, pso.shaders[1])], pso.root_signature)
            }
            Record::Compute12(pso) => (vec![(Stage::Compute, pso.shader)], pso.root_signature),
            _ => continue,
        };
        if blob(&root).is_none() {
            continue;
        }
        let mut parts = Vec::with_capacity(stages.len());
        for (stage, key) in stages {
            if !read.contains_key(&key) {
                budget.charge(KEY_BYTES + size_of::<Option<Counts>>() as u64)?;
                let shader = blob(&key).and_then(|bytes| Shader::read(key, bytes)).filter(|s| s.stage == stage);
                read.insert(key, shader.map(|s| s.counts));
            }
            match read[&key] {
                Some(counts) => parts.push((stage, counts)),
                None => break,
            }
        }
        let shape = match parts.as_slice() {
            [(Stage::Vertex, vs), (Stage::Pixel, ps)] => Shape::Pair(*vs, *ps),
            [(Stage::Compute, cs)] => Shape::Compute(*cs),
            _ => continue,
        };
        learning.parts.extend(parts);
        let roots = learning.roots.entry(shape).or_default();
        if !roots.contains(&root) {
            budget.charge(KEY_BYTES)?;
            roots.push(root);
        }
    }
    Ok(learning)
}

// ------------ Pairs From The Files ------------
// Per file group: each compute shader with a learned shape, and each vertex and pixel shader whose counts were recorded
// together, that link and that the first such root signature covering both (static samplers counted) can take.
struct Roots<'a> {
    keys: Vec<Key>,
    ranges: Vec<Option<Ranges>>,
    at: HashMap<Key, usize>,
    covers: HashMap<(usize, usize), bool>,
    units: HashMap<(usize, usize), Key>,
    blob: &'a dyn Fn(&Key) -> Option<&'a [u8]>,
}

impl Roots<'_> {
    // Returns the root signature's place in the list, reading its ranges the first time it is seen.
    fn id(&mut self, key: &Key, budget: &mut PlanBudget) -> Result<usize, PlanStop> {
        if let Some(at) = self.at.get(key) {
            return Ok(*at);
        }
        budget.charge(KEY_BYTES + size_of::<Option<Ranges>>() as u64)?;
        let ranges = (self.blob)(key).and_then(rootsig::ranges);
        budget.charge(ranges.as_ref().map_or(0, |r| (r.ranges.len() * size_of::<rootsig::Range>()) as u64))?;
        self.keys.push(*key);
        self.ranges.push(ranges);
        self.at.insert(*key, self.keys.len() - 1);
        Ok(self.keys.len() - 1)
    }

    // Tells whether a root signature covers a shader's bindings and its input layout, remembering the answer.
    fn covers(&mut self, root: usize, at: usize, shader: &Shader) -> bool {
        *self.covers.entry((root, at)).or_insert_with(|| {
            let Some(ranges) = &self.ranges[root] else { return false };
            let laid = shader.stage != Stage::Vertex || !shader.inputs.iter().any(Element::from_vertex_buffer);
            (laid || ranges.flags & ALLOW_INPUT_LAYOUT != 0)
                && rootsig::uncovered(ranges, shader.stage, &shader.bindings).is_none()
        })
    }

    // Returns the stage unit key of a shader with a root signature, remembering it.
    fn unit(&mut self, root: usize, at: usize, shader: &Shader) -> Key {
        let key = self.keys[root];
        *self.units.entry((root, at)).or_insert_with(|| stage_unit(shader.unit_stage(), &shader.key, &key))
    }
}

struct Pace {
    examined: usize,
    started: Instant,
    limit: Duration,
    stopped: Option<String>,
}

impl Pace {
    // Tells whether pairing has run out of time, noting why the first time.
    fn late(&mut self) -> bool {
        if self.stopped.is_none() && self.started.elapsed() >= self.limit {
            self.stopped = Some(format!("pairing took over {} s", self.limit.as_secs()));
        }
        self.stopped.is_some()
    }

    // Counts one more pair examined and tells whether pairing may go on within its time and count.
    fn step(&mut self, budget: &mut PlanBudget) -> Result<bool, PlanStop> {
        if self.stopped.is_some() {
            return Ok(false);
        }
        self.examined += 1;
        budget.tick()?;
        if self.examined > MAX_EXAMINED {
            self.stopped = Some(format!("over {MAX_EXAMINED} pairs examined"));
        } else if self.examined % CLOCK_EVERY == 0 && self.started.elapsed() >= self.limit {
            self.stopped = Some(format!("pairing took over {} s", self.limit.as_secs()));
        }
        Ok(self.stopped.is_none())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Want {
    Both,
    Any,
}

struct Taken {
    items: Vec<Record<'static>>,
    covered: HashSet<Key>,
    placed: HashSet<usize>,
    uncovered: HashSet<(usize, Option<usize>)>,
}

impl Taken {
    // Keeps a pairing with its first covering root signature when it brings the new units wanted.
    fn take(
        &mut self,
        parts: &[usize],
        keys: &[Key],
        shaders: &[Shader],
        roots: &mut Roots,
        want: Want,
        budget: &mut PlanBudget,
    ) -> Result<bool, PlanStop> {
        let Some(root) = first_covering(keys, parts, shaders, roots, budget)? else {
            if self.uncovered.insert((parts[0], parts.get(1).copied())) {
                budget.charge(size_of::<(usize, Option<usize>)>() as u64)?;
            }
            return Ok(false);
        };
        let units: Vec<Key> = parts.iter().map(|at| roots.unit(root, *at, &shaders[*at])).collect();
        let new = units.iter().filter(|unit| !self.covered.contains(*unit)).count();
        let wanted = match want {
            Want::Both => new == units.len(),
            Want::Any => new > 0,
        };
        if wanted {
            budget.charge(KEY_BYTES * units.len() as u64)?;
            self.covered.extend(units);
            self.placed.extend(parts.iter().copied());
            let second = parts.get(1).map(|at| &shaders[*at]);
            keep(&mut self.items, made(&shaders[parts[0]], second, roots.keys[root]), budget)?;
        }
        Ok(wanted)
    }
}

// Groups a file group's shaders of one stage by their resource counts, in the order first seen.
fn by_counts(shaders: &[Shader], here: &[usize], stage: Stage) -> Vec<(Counts, Vec<usize>)> {
    let (mut out, mut at): (Vec<(Counts, Vec<usize>)>, HashMap<Counts, usize>) = (Vec::new(), HashMap::new());
    for shader in here.iter().copied().filter(|s| shaders[*s].stage == stage) {
        let slot = *at.entry(shaders[shader].counts).or_insert_with(|| {
            out.push((shaders[shader].counts, Vec::new()));
            out.len() - 1
        });
        out[slot].1.push(shader);
    }
    out
}

// Returns the first learned root signature that covers every shader of a pairing, or nothing.
fn first_covering(
    list: &[Key],
    parts: &[usize],
    shaders: &[Shader],
    roots: &mut Roots,
    budget: &mut PlanBudget,
) -> Result<Option<usize>, PlanStop> {
    for key in list {
        let root = roots.id(key, budget)?;
        if parts.iter().all(|at| roots.covers(root, *at, &shaders[*at])) {
            return Ok(Some(root));
        }
    }
    Ok(None)
}

// ------------ Made Pipelines ------------
// A kept pair becomes a graphics pipeline with default blend and rasterizer, depth off, an input layout read from the
// vertex shader (in register order, 32-bit formats, packed in slot 0) and a 32-bit target per pixel shader output.
const TRIANGLE: u32 = 3;
const TARGET: u32 = 64;
const FLOAT_FORMATS: [u32; 4] = [41, 16, 6, 2];
const UINT_FORMATS: [u32; 4] = [42, 17, 7, 3];
const SINT_FORMATS: [u32; 4] = [43, 18, 8, 4];

// Returns the 32-bit formats with one to four components for a signature's component type.
fn formats(component_type: u32) -> [u32; 4] {
    match component_type {
        1 => UINT_FORMATS,
        2 => SINT_FORMATS,
        _ => FLOAT_FORMATS,
    }
}

// Builds an input layout from the vertex shader's inputs, packed in register order in slot 0.
fn input_layout(inputs: &[Element]) -> Vec<InputElement> {
    let mut read: Vec<&Element> = inputs.iter().filter(|e| e.from_vertex_buffer()).collect();
    read.sort_by_key(|e| e.register);
    let mut offset = 0;
    read.into_iter()
        .map(|e| {
            let components = e.components().clamp(1, 4);
            let format = formats(e.component_type)[components as usize - 1];
            let element = InputElement {
                name: e.name.clone(),
                semantic_index: e.index,
                format,
                slot: 0,
                offset,
                class: 0,
                step: 0,
            };
            offset += 4 * components;
            element
        })
        .collect()
}

// Returns how many render targets the pixel shader writes and a 32-bit format for each one.
fn targets(outputs: &[Element]) -> (u32, [u32; 8]) {
    let (mut count, mut out) = (0, [0u32; 8]);
    let written = outputs.iter().filter(|e| e.system_value == TARGET || e.name.eq_ignore_ascii_case("SV_Target"));
    for target in written.filter(|e| e.index < 8) {
        out[target.index as usize] = formats(target.component_type)[3];
        count = count.max(target.index + 1);
    }
    (count, out)
}

// Makes a compute pipeline, or a graphics pipeline with default state, from a kept pairing.
fn made(first: &Shader, second: Option<&Shader>, root: Key) -> Record<'static> {
    let Some(ps) = second else {
        return Record::Compute12(ComputePso { root_signature: root, shader: first.key, node_mask: 0, flags: 0 });
    };
    let mut depth_stencil = default_depth_stencil();
    depth_stencil[..8].fill(0);
    let (num_render_targets, rtv_formats) = targets(&ps.outputs);
    Record::Graphics12(Box::new(GraphicsPso {
        root_signature: root,
        shaders: [first.key, ps.key, NONE, NONE, NONE],
        blend: default_blend(),
        sample_mask: u32::MAX,
        rasterizer: default_rasterizer(),
        depth_stencil,
        input: input_layout(&first.inputs),
        ib_strip_cut: 0,
        topology: TRIANGLE,
        num_render_targets,
        rtv_formats,
        dsv_format: 0,
        sample_count: 1,
        sample_quality: 0,
        node_mask: 0,
        flags: 0,
    }))
}

// ------------ Covering Each Unit Once ------------
// A unit is a stage's shader with its root signature, and each pairing kept must bring a unit the plan lacks.
// Shaders whose counts no recording has count as not recorded yet. Pairing out of time keeps what it chose.
pub(super) struct Learned {
    pub(super) items: Vec<Record<'static>>,
    pub(super) shapes: usize,
    pub(super) uncovered: usize,
    pub(super) unrecorded: usize,
    pub(super) stopped: Option<String>,
}

// Pairs the game files' shaders with learned root signatures so each unit the plan lacks is covered once.
pub(super) fn learned<'a>(
    groups: &[Vec<Key>],
    pipelines: &[Record],
    planned: &[Record],
    blob: &'a dyn Fn(&Key) -> Option<&'a [u8]>,
    budget: &mut PlanBudget,
) -> Result<Learned, PlanStop> {
    let started = Instant::now();
    let learning = learn(pipelines, blob, budget)?;
    let mut roots = Roots {
        keys: Vec::new(),
        ranges: Vec::new(),
        at: HashMap::new(),
        covers: HashMap::new(),
        units: HashMap::new(),
        blob,
    };
    let mut taken = Taken { items: Vec::new(), covered: HashSet::new(), placed: HashSet::new(), uncovered: HashSet::new() };
    for item in planned {
        let units = match item {
            Record::Graphics12(pso) => pso.stage_units(),
            Record::Compute12(pso) => pso.stage_units(),
            _ => continue,
        };
        budget.charge(KEY_BYTES * units.len() as u64)?;
        taken.covered.extend(units);
    }
    let mut pace = Pace { examined: 0, started, limit: budget.learn, stopped: None };
    let (mut shaders, mut read): (Vec<Shader>, HashMap<Key, Option<usize>>) = (Vec::new(), HashMap::new());
    'groups: for group in groups {
        budget.tick()?;
        if pace.late() {
            break;
        }
        let (mut here, mut seen) = (Vec::new(), HashSet::new());
        for key in group {
            if !read.contains_key(key) {
                budget.charge(KEY_BYTES + size_of::<Option<usize>>() as u64)?;
                let shader = blob(key).and_then(|bytes| Shader::read(*key, bytes));
                budget.charge(shader.as_ref().map_or(0, Shader::bytes))?;
                read.insert(*key, shader.map(|shader| {
                    shaders.push(shader);
                    shaders.len() - 1
                }));
            }
            if let Some(at) = read[key].filter(|at| seen.insert(*at)) {
                here.push(at);
            }
        }
        let pixels = by_counts(&shaders, &here, Stage::Pixel);
        let mut buckets = Vec::new();
        for (vertex_counts, vertices) in by_counts(&shaders, &here, Stage::Vertex) {
            for (pixel_counts, pixel_shaders) in &pixels {
                if let Some(keys) = learning.roots.get(&Shape::Pair(vertex_counts, *pixel_counts)) {
                    buckets.push((vertices.clone(), pixel_shaders.clone(), keys));
                }
            }
        }
        for want in [Want::Both, Want::Any] {
            if want == Want::Any {
                for (counts, list) in by_counts(&shaders, &here, Stage::Compute) {
                    let Some(keys) = learning.roots.get(&Shape::Compute(counts)) else { continue };
                    for cs in list {
                        if !pace.step(budget)? {
                            break 'groups;
                        }
                        taken.take(&[cs], keys, &shaders, &mut roots, Want::Any, budget)?;
                    }
                }
            }
            for (vertices, pixel_shaders, keys) in &buckets {
                for ps in pixel_shaders {
                    for vs in vertices {
                        if taken.placed.contains(ps) {
                            break;
                        }
                        if want == Want::Both && taken.placed.contains(vs) {
                            continue;
                        }
                        if !pace.step(budget)? {
                            break 'groups;
                        }
                        if dxbc::links(&shaders[*vs].outputs, &shaders[*ps].inputs, Stage::Pixel) {
                            taken.take(&[*vs, *ps], keys, &shaders, &mut roots, want, budget)?;
                        }
                    }
                }
            }
        }
        for (vertices, pixel_shaders, keys) in &buckets {
            for vs in vertices {
                for ps in pixel_shaders {
                    if taken.placed.contains(vs) {
                        break;
                    }
                    if !pace.step(budget)? {
                        break 'groups;
                    }
                    if dxbc::links(&shaders[*vs].outputs, &shaders[*ps].inputs, Stage::Pixel) {
                        taken.take(&[*vs, *ps], keys, &shaders, &mut roots, Want::Any, budget)?;
                    }
                }
            }
        }
    }
    let unrecorded = shaders.iter().filter(|s| !learning.parts.contains(&(s.stage, s.counts))).count();
    let shapes = learning.roots.len();
    let uncovered = taken.uncovered.len();
    Ok(Learned { items: taken.items, shapes, uncovered, unrecorded, stopped: pace.stopped })
}

impl Library {
    // Adds pipelines made from the game files to the plan up to its cap, and tells whether pairing was cut.
    pub(super) fn with_learned(
        &self,
        mut plan: Plan,
        cap: Option<usize>,
        budget: &mut PlanBudget,
    ) -> Result<(Plan, bool), PlanStop> {
        let groups = self.file_groups();
        if groups.is_empty() || self.pipelines().is_empty() {
            return Ok((plan, false));
        }
        let (game, blob) = (self.game(), |key: &Key| self.blob(key));
        let learned = learned(&groups, self.pipelines(), &plan.items, &blob, budget)?;
        let cut = learned.stopped.is_some();
        if let Some(why) = &learned.stopped {
            log::warn!("shaders: {game}: {why}, so it keeps the {} pairings chosen so far", learned.items.len());
        }
        log::info!(
            "shaders: {game}: {} resource count keys learned, {} pipelines made from the game files, {} pairs no \
             learned root signature covers, {} shaders not recorded yet",
            learned.shapes,
            learned.items.len(),
            learned.uncovered,
            learned.unrecorded
        );
        plan.left_out.unrecorded += learned.unrecorded;
        for item in learned.items {
            match cap.is_some_and(|cap| plan.items.len() >= cap) {
                true => plan.left_out.over_cache += 1,
                false => keep(&mut plan.items, item, budget)?,
            }
        }
        Ok((plan, cut))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use peebify_helpers::shaders::dxbc::bind;
    use peebify_helpers::shaders::pack;
    use crate::backend::shaders::gpu::{self, Vendor};
    use crate::backend::shaders::library::{key_of, INDEX_FILE, LIBRARY_FILE, RECORDING_FILE};
    use crate::backend::shaders::unity;
    use super::*;

    type Signature<'a> = &'a [(&'a str, u32, u32, u32)];

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    fn signature(elements: Signature) -> Vec<u8> {
        let mut out = words(&[elements.len() as u32, 8]);
        let names_at = 8 + elements.len() * 24;
        let mut names = Vec::new();
        for (name, sv, register, mask) in elements {
            out.extend(words(&[(names_at + names.len()) as u32, 0, *sv, 3, *register, *mask]));
            names.extend(name.as_bytes());
            names.push(0);
        }
        out.extend(names);
        out
    }

    fn rdef(bindings: &[(u32, u32)]) -> Vec<u8> {
        let mut out = words(&[0, 0, bindings.len() as u32, 28, 0x0500_ffff, 0, 0]);
        for (kind, point) in bindings {
            out.extend(words(&[0, *kind, 5, 4, 0, *point, 1, 0]));
        }
        out
    }

    fn shader(kind: u32, bindings: &[(u32, u32)], inputs: Signature, outputs: Signature, tail: u32) -> Vec<u8> {
        let program = words(&[(kind << 16) | 0x50, 3, tail]);
        let (inputs, outputs) = (signature(inputs), signature(outputs));
        wrapped(&[(b"RDEF", rdef(bindings)), (b"ISGN", inputs), (b"OSGN", outputs), (b"SHEX", program)])
    }

    fn stripped(kind: u32, declared: &[u32], inputs: Signature, outputs: Signature, tail: u32) -> Vec<u8> {
        let mut program = vec![(kind << 16) | 0x50, 3 + declared.len() as u32];
        program.extend(declared);
        program.push(tail);
        wrapped(&[(b"ISGN", signature(inputs)), (b"OSGN", signature(outputs)), (b"SHEX", words(&program))])
    }

    fn wrapped(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let base = 32 + 4 * chunks.len();
        let (mut body, mut offsets) = (Vec::new(), Vec::new());
        for (fourcc, data) in chunks {
            offsets.push((base + body.len()) as u32);
            body.extend(fourcc.iter());
            body.extend((data.len() as u32).to_le_bytes());
            body.extend(data);
        }
        let mut out = b"DXBC".to_vec();
        out.extend([0u8; 16]);
        out.extend(words(&[1, (base + body.len()) as u32, chunks.len() as u32]));
        out.extend(words(&offsets));
        out.extend(body);
        out
    }

    fn root(flags: u32, ranges: &[[u32; 4]]) -> Vec<u8> {
        let mut out = words(&[2, 1, 24, 0, 0, flags, 0, 0, 36, ranges.len() as u32, 44]);
        for [kind, count, base, space] in ranges {
            out.extend(words(&[*kind, *count, *base, *space, 0, 0]));
        }
        out
    }

    const POS: (&str, u32, u32, u32) = ("SV_Position", 1, 0, 0xf);
    const UV: (&str, u32, u32, u32) = ("TEXCOORD", 0, 1, 0x3);
    const TARGET_0: (&str, u32, u32, u32) = ("SV_Target", 64, 0, 0xf);
    const COVERING: [[u32; 4]; 3] = [[2, 1, 0, 0], [0, 4, 0, 0], [3, 1, 0, 0]];

    fn vertex(cbuffer: u32, tail: u32) -> Vec<u8> {
        let inputs = [("POSITION", 0, 0, 0x7), ("NORMAL", 0, 2, 0x7)];
        shader(1, &[(bind::CBUFFER, cbuffer)], &inputs, &[POS, UV], tail)
    }

    fn pixel(textures: &[u32], tail: u32) -> Vec<u8> {
        let mut bindings: Vec<(u32, u32)> = textures.iter().map(|t| (bind::TEXTURE, *t)).collect();
        bindings.push((bind::SAMPLER, 0));
        shader(0, &bindings, &[POS, UV], &[TARGET_0], tail)
    }

    fn compute(tail: u32) -> Vec<u8> {
        shader(5, &[(bind::UAV_TYPED, 0)], &[], &[], tail)
    }

    #[derive(Default)]
    struct Game {
        blobs: HashMap<Key, Vec<u8>>,
        pipelines: Vec<Record<'static>>,
    }

    impl Game {
        fn add(&mut self, bytes: Vec<u8>) -> Key {
            let key = key_of(&bytes);
            self.blobs.insert(key, bytes);
            key
        }

        fn record(&mut self, root: Key, vs: Key, ps: Key) {
            let (vs, ps) = (blank(vs, Stage::Vertex), blank(ps, Stage::Pixel));
            self.pipelines.push(made(&vs, Some(&ps), root));
        }

        fn learned(&self, groups: &[Vec<Key>], learn: Duration) -> Result<Learned, String> {
            let go = AtomicBool::new(false);
            let mut budget = PlanBudget::new(&go);
            budget.learn = learn;
            let blob = |key: &Key| self.blobs.get(key).map(Vec::as_slice);
            let learned = learned(groups, &self.pipelines, &self.pipelines, &blob, &mut budget).unwrap();
            match learned.stopped.clone() {
                Some(why) => Err(why),
                None => Ok(learned),
            }
        }
    }

    fn blank(key: Key, stage: Stage) -> Shader {
        Shader { key, stage, counts: [0; 4], bindings: Vec::new(), inputs: Vec::new(), outputs: Vec::new() }
    }

    fn shaders_of(items: &[Record]) -> Vec<(Key, Key, Key)> {
        items
            .iter()
            .map(|item| match item {
                Record::Graphics12(pso) => (pso.root_signature, pso.shaders[0], pso.shaders[1]),
                Record::Compute12(pso) => (pso.root_signature, pso.shader, NONE),
                _ => unreachable!(),
            })
            .collect()
    }

    #[test]
    fn a_recorded_pair_teaches_its_root_signature_to_an_unrecorded_pair_with_the_same_counts() {
        let mut game = Game::default();
        let rs = game.add(root(ALLOW_INPUT_LAYOUT, &COVERING));
        let (va, pa) = (game.add(vertex(0, 1)), game.add(pixel(&[0], 1)));
        let (vb, pb) = (game.add(vertex(0, 2)), game.add(pixel(&[1], 2)));
        game.record(rs, va, pa);
        let found = game.learned(&[vec![va, pa, vb, pb]], LEARN_TIME).unwrap();
        assert_eq!(shaders_of(&found.items), vec![(rs, vb, pb)], "the recorded pair and its units aren't repeated");
        assert_eq!((found.shapes, found.uncovered, found.unrecorded), (1, 0, 0));
        let Record::Graphics12(pso) = &found.items[0] else { unreachable!() };
        let laid: Vec<(&str, u32, u32)> = pso.input.iter().map(|e| (e.name.as_str(), e.format, e.offset)).collect();
        assert_eq!(laid, vec![("POSITION", 6, 0), ("NORMAL", 6, 12)], "the inputs it reads, in register order");
        assert_eq!((pso.num_render_targets, pso.rtv_formats[0], pso.rtv_formats[1]), (1, 2, 0));
        assert_eq!((pso.topology, pso.dsv_format, pso.sample_count, pso.sample_mask), (3, 0, 1, u32::MAX));
        assert_eq!(&pso.depth_stencil[..8], &[0; 8], "depth off, as no depth buffer is bound");
        assert_eq!((pso.blend, pso.rasterizer), (default_blend(), default_rasterizer()));
    }

    #[test]
    fn only_counts_recorded_together_pair_up_and_shaders_no_recording_has_are_counted_once() {
        let mut game = Game::default();
        let rs = game.add(root(ALLOW_INPUT_LAYOUT, &COVERING));
        let (va, pa, vb) = (game.add(vertex(0, 1)), game.add(pixel(&[0], 1)), game.add(vertex(0, 2)));
        let two = game.add(pixel(&[0, 1], 3));
        let bare = game.add(shader(1, &[], &[("POSITION", 0, 0, 0x7)], &[POS, UV], 4));
        game.record(rs, va, pa);
        let found = game.learned(&[vec![va, pa, vb, two, bare], vec![two, bare]], LEARN_TIME).unwrap();
        assert_eq!(shaders_of(&found.items), vec![(rs, vb, pa)], "no pair takes counts never recorded together");
        assert_eq!(found.unrecorded, 2, "the two-texture pixel shader and the cbuffer-less vertex shader, once each");
    }

    #[test]
    fn shaders_stripped_of_their_rdef_part_pair_by_the_resources_they_declare() {
        let mut game = Game::default();
        let rs = game.add(root(ALLOW_INPUT_LAYOUT, &COVERING));
        let inputs = [("POSITION", 0, 0, 0x7)];
        let cbuffer = [0x59 | (4 << 24), 2 << 20, 0, 4];
        let texture = |at: u32| [0x58 | (3 << 11) | (4 << 24), 1 << 20, at, 0x5555];
        let sampler = [0x5a | (3 << 24), 1 << 20, 0];
        let pixel_of = |textures: &[u32], tail: u32| {
            let mut declared: Vec<u32> = textures.iter().flat_map(|at| texture(*at)).collect();
            declared.extend(sampler);
            stripped(0, &declared, &[POS, UV], &[TARGET_0], tail)
        };
        let va = game.add(stripped(1, &cbuffer, &inputs, &[POS, UV], 1));
        let vb = game.add(stripped(1, &cbuffer, &inputs, &[POS, UV], 2));
        let (pa, pb) = (game.add(pixel_of(&[0], 1)), game.add(pixel_of(&[1], 2)));
        let wide = game.add(pixel_of(&[0, 1, 2, 3, 4, 5], 3));
        game.record(rs, va, pa);
        let found = game.learned(&[vec![va, pa, vb, pb, wide]], LEARN_TIME).unwrap();
        assert_eq!(shaders_of(&found.items), vec![(rs, vb, pb)], "six textures aren't the one texture recorded");
        assert_eq!(found.unrecorded, 1);
    }

    #[test]
    fn a_root_signature_that_leaves_a_resource_out_is_skipped_for_the_next_one_that_covers_it() {
        let mut game = Game::default();
        let wider = [[2, 2, 0, 0], [0, 4, 0, 0], [3, 1, 0, 0]];
        let narrow = game.add(root(ALLOW_INPUT_LAYOUT, &COVERING));
        let no_layout = game.add(root(0, &wider));
        let wide = game.add(root(ALLOW_INPUT_LAYOUT, &wider));
        let (va, pa, at_b1) = (game.add(vertex(0, 1)), game.add(pixel(&[0], 1)), game.add(vertex(1, 2)));
        game.record(narrow, va, pa);
        let alone = game.learned(&[vec![va, pa, at_b1]], LEARN_TIME).unwrap();
        assert!(alone.items.is_empty() && alone.uncovered == 1, "b1 isn't in the recorded root signature");
        game.record(no_layout, va, pa);
        let unlaid = game.learned(&[vec![va, pa, at_b1]], LEARN_TIME).unwrap();
        assert!(unlaid.items.is_empty(), "a vertex shader reading buffers needs the input assembler allowed");
        game.record(wide, va, pa);
        let found = game.learned(&[vec![va, pa, at_b1]], LEARN_TIME).unwrap();
        assert_eq!(shaders_of(&found.items), vec![(wide, at_b1, pa)]);
    }

    #[test]
    fn each_unit_is_covered_once_new_pairs_first_and_compute_shaders_take_their_learned_root_signature() {
        let mut game = Game::default();
        let rs = game.add(root(ALLOW_INPUT_LAYOUT, &COVERING));
        let (va, pa) = (game.add(vertex(0, 1)), game.add(pixel(&[0], 1)));
        let (vb, pb, vc) = (game.add(vertex(0, 2)), game.add(pixel(&[1], 2)), game.add(vertex(0, 3)));
        let compute_root = game.add(root(0, &[[1, 1, 0, 0]]));
        let (recorded_cs, file_cs) = (game.add(compute(1)), game.add(compute(2)));
        game.record(rs, va, pa);
        let cs = ComputePso { root_signature: compute_root, shader: recorded_cs, node_mask: 0, flags: 0 };
        game.pipelines.push(Record::Compute12(cs));
        let found = game.learned(&[vec![va, vb, vc, pa, pb, file_cs, recorded_cs]], LEARN_TIME).unwrap();
        let want = vec![(rs, vb, pb), (compute_root, file_cs, NONE), (rs, vc, pa)];
        assert_eq!(shaders_of(&found.items), want);
    }

    #[test]
    fn pairing_past_its_limits_gives_way_to_the_recorded_pipelines() {
        let mut game = Game::default();
        let rs = game.add(root(ALLOW_INPUT_LAYOUT, &COVERING));
        let (va, pa, vb) = (game.add(vertex(0, 1)), game.add(pixel(&[0], 1)), game.add(vertex(0, 2)));
        game.record(rs, va, pa);
        let late = game.learned(&[vec![va, pa, vb]], Duration::ZERO).err();
        assert_eq!(late.as_deref(), Some("pairing took over 0 s"));
        let go = AtomicBool::new(false);
        let mut budget = PlanBudget::new(&go);
        let mut pace = Pace { examined: MAX_EXAMINED - 1, started: Instant::now(), limit: LEARN_TIME, stopped: None };
        assert_eq!(pace.step(&mut budget), Ok(true));
        assert_eq!(pace.step(&mut budget), Ok(false));
        assert_eq!(pace.stopped, Some(format!("over {MAX_EXAMINED} pairs examined")));
        assert_eq!(pace.step(&mut budget), Ok(false), "and it stays stopped");
    }

    #[test]
    fn a_unity_game_on_direct3d_12_gets_learned_pipelines_on_nvidia_and_only_its_recorded_ones_on_amd() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-learned-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut game = Game::default();
        let rs = game.add(root(ALLOW_INPUT_LAYOUT, &COVERING));
        let (va, pa) = (game.add(vertex(0, 1)), game.add(pixel(&[0], 1)));
        let (vb, pb, two) = (game.add(vertex(0, 2)), game.add(pixel(&[1], 2)), game.add(pixel(&[0, 1], 3)));
        game.record(rs, va, pa);
        let blob = |key: &Key| pack::encode(&Record::Blob { key: *key, bytes: &game.blobs[key] });
        let files = [vb, pb, two].map(|key| blob(&key)).concat();
        std::fs::write(dir.join(LIBRARY_FILE), [pack::header(), files].concat()).unwrap();
        let recorded = [blob(&rs), blob(&va), blob(&pa), pack::encode(&game.pipelines[0])].concat();
        std::fs::write(dir.join(RECORDING_FILE), [pack::header(), recorded].concat()).unwrap();
        let group: Vec<String> = [va, pa, vb, pb, two].iter().map(hex::encode).collect();
        let index = serde_json::json!({
            "version": 1,
            "reader": unity::READER_VERSION,
            "files": { "data.unity3d": { "size": 1, "mtime": 1, "state": "shaders", "groups": [group] } },
        });
        std::fs::write(dir.join(INDEX_FILE), index.to_string()).unwrap();

        let library = Library::load_for_plan(&dir, true, true);
        let go = AtomicBool::new(false);
        let plan =
            |vendor: Vendor, api: &str, budget: &mut PlanBudget| library.plan(api, gpu::caps(vendor), true, budget);
        let (nvidia, recorded_only) = plan(Vendor::Nvidia, "dx12", &mut PlanBudget::new(&go)).unwrap();
        assert_eq!(shaders_of(&nvidia.items), vec![(rs, va, pa), (rs, vb, pb)]);
        assert_eq!((nvidia.left_out.unrecorded, nvidia.left_out.total(), recorded_only), (1, 1, false));
        assert_eq!(nvidia.left_out.describe(), "left out: 1 not recorded yet");
        let (amd, _) = plan(Vendor::Amd, "dx12", &mut PlanBudget::new(&go)).unwrap();
        assert_eq!(shaders_of(&amd.items), vec![(rs, va, pa)], "AMD's cache keeps the whole pipeline state");
        let (intel, _) = plan(Vendor::Intel, "dx12", &mut PlanBudget::new(&go)).unwrap();
        assert_eq!(shaders_of(&intel.items), vec![(rs, va, pa)], "so does Intel's: learned pairs stay NVIDIA's");
        let (dx11, _) = plan(Vendor::Nvidia, "dx11", &mut PlanBudget::new(&go)).unwrap();
        assert!(dx11.items.iter().all(|item| !matches!(item, Record::Graphics12(_))));
        let mut late = PlanBudget::new(&go);
        late.learn = Duration::ZERO;
        let (cut, recorded_only) = plan(Vendor::Nvidia, "dx12", &mut late).unwrap();
        assert_eq!((shaders_of(&cut.items), recorded_only), (vec![(rs, va, pa)], true));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
