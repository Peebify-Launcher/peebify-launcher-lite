// ------------ Recorded Input Layouts ------------
// A vertex shader reading a vertex buffer is drawn with up to 16 of its own recorded layouts, else up to 4 that fit it
// (same semantic, index and number kind per input it reads); layouts building the same shader are drawn once.

use std::collections::{HashMap, HashSet};
use std::mem::size_of;

use peebify_helpers::shaders::d3d12::{InputElement, NONE};
use peebify_helpers::shaders::dxbc::{self, primitive, Container, Element, Stage};
use peebify_helpers::shaders::pack::{Key, Layout11, Record};

use super::{keep, read, signature_key, Info, LeftOut, Plan, PlanBudget, PlanStop, KEY_BYTES};

const PROJECTED: usize = 4;
pub(super) const OWN_LAYOUTS: usize = 16;
const APPEND_ALIGNED: u32 = u32::MAX;
const UINT_FORMATS: [u32; 11] = [3, 7, 12, 17, 25, 30, 36, 42, 50, 57, 62];
const SINT_FORMATS: [u32; 10] = [4, 8, 14, 18, 32, 38, 43, 52, 59, 64];

// Tells whether a vertex format holds unsigned, signed or float numbers.
pub(super) fn number_kind(format: u32) -> u32 {
    if UINT_FORMATS.contains(&format) {
        1
    } else if SINT_FORMATS.contains(&format) {
        2
    } else {
        3
    }
}

// Tells whether a layout supplies each vertex buffer input with a matching semantic, index and kind.
pub(super) fn fits(layout: &[InputElement], inputs: &[Element]) -> bool {
    inputs.iter().filter(|input| input.from_vertex_buffer()).all(|input| {
        layout.iter().any(|e| {
            let kind = input.component_type == 0 || number_kind(e.format) == input.component_type;
            e.name.eq_ignore_ascii_case(&input.name) && e.semantic_index == input.index && kind
        })
    })
}

struct Laid<'a> {
    own: HashMap<Key, Vec<&'a [InputElement]>>,
    popular: Vec<&'a [InputElement]>,
}

impl<'a> Laid<'a> {
    // Groups recorded layouts by vertex shader and ranks them by how many shaders use them.
    fn new(recorded: &'a [Layout11], budget: &mut PlanBudget) -> Result<Laid<'a>, PlanStop> {
        budget.charge((recorded.len() * 2 * size_of::<(Key, &[InputElement])>()) as u64)?;
        let mut own: HashMap<Key, Vec<&[InputElement]>> = HashMap::new();
        let mut made: HashMap<&[InputElement], usize> = HashMap::new();
        for layout in recorded {
            budget.tick()?;
            let mine = own.entry(layout.vs).or_default();
            if !mine.contains(&layout.input.as_slice()) {
                mine.push(&layout.input);
                *made.entry(&layout.input).or_default() += 1;
            }
        }
        let mut popular: Vec<(&[InputElement], usize)> = made.into_iter().collect();
        popular.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        Ok(Laid { own, popular: popular.into_iter().map(|(input, _)| input).collect() })
    }

    // Picks the layouts to draw a vertex shader with: up to 16 of its own, else 4 popular ones that fit.
    fn for_shader(&self, vs: &Key, inputs: &[Element]) -> Vec<&'a [InputElement]> {
        let (layouts, most, own) = match self.own.get(vs) {
            Some(own) => (own.as_slice(), OWN_LAYOUTS, true),
            None => (self.popular.as_slice(), PROJECTED, false),
        };
        let mut built = HashSet::new();
        let fitting = layouts.iter().filter(|layout| own || fits(layout, inputs));
        let distinct = fitting.filter(|layout| fetched(layout, inputs).is_none_or(|fetch| built.insert(fetch)));
        distinct.take(most).copied().collect()
    }
}

type Fetch = (u32, u32, u32, Vec<u32>, u32, u32);

// Finds an element's byte offset, or the formats before it when it is appended after them.
fn placed(layout: &[InputElement], at: usize) -> (u32, Vec<u32>) {
    let (mut at, mut after) = (at, Vec::new());
    while layout[at].offset == APPEND_ALIGNED {
        let Some(before) = layout[..at].iter().rposition(|e| e.slot == layout[at].slot) else {
            return (0, after);
        };
        after.push(layout[before].format);
        at = before;
    }
    (layout[at].offset, after)
}

// Describes how a layout feeds the inputs a shader reads, so layouts building the same shader match.
fn fetched(layout: &[InputElement], inputs: &[Element]) -> Option<Vec<Fetch>> {
    let read = inputs.iter().filter(|input| input.from_vertex_buffer() && input.read_mask() != 0);
    read.map(|input| {
        let named = |e: &InputElement| e.name.eq_ignore_ascii_case(&input.name) && e.semantic_index == input.index;
        let at = layout.iter().position(named)?;
        let ((offset, after), e) = (placed(layout, at), &layout[at]);
        Some((e.format, e.slot, offset, after, e.class, e.step))
    })
    .collect()
}

// Tells whether a hull and domain shader declare, match and link as one tessellation pair.
fn tessellation_pair(hs: &Info, ds: &Info) -> bool {
    dxbc::tessellation_pairs(&hs.declared, &ds.declared)
        && dxbc::same_signature(&hs.outputs, &ds.inputs)
        && dxbc::same_signature(&hs.patch, &ds.patch)
        && dxbc::links(&hs.outputs, &ds.inputs, Stage::Domain)
}

// Plans D3D11 items covering each shader once, pairing pixel shaders with vertex shaders feeding them.
pub fn plan_d3d11<'a>(
    groups: &[Vec<Key>],
    blob: impl Fn(&Key) -> Option<&'a [u8]>,
    recorded: Option<&[Layout11]>,
    budget: &mut PlanBudget,
) -> Result<Plan, PlanStop> {
    let laid = recorded.map(|recorded| Laid::new(recorded, budget)).transpose()?;
    let layouts = laid.is_some();
    let mut info: HashMap<Key, Info> = HashMap::new();
    let mut left_out = LeftOut::default();
    let mut seen = HashSet::new();
    for key in groups.iter().flatten() {
        budget.tick()?;
        if !seen.insert(*key) {
            continue;
        }
        budget.charge(KEY_BYTES)?;
        match blob(key).and_then(Container::parse) {
            Some(c) => {
                if let Some(read) = read(&c, &mut left_out) {
                    budget.charge(read.bytes())?;
                    info.insert(*key, read);
                }
            }
            None => left_out.not_dxbc += 1,
        }
    }
    let of_stage = |stage: Stage| {
        let mut seen = HashSet::new();
        groups
            .iter()
            .flatten()
            .filter(|k| info.get(*k).is_some_and(|i| i.stage == stage) && seen.insert(**k))
            .copied()
            .collect::<Vec<Key>>()
    };
    let all_vs = of_stage(Stage::Vertex);
    budget.charge(KEY_BYTES * all_vs.len() as u64)?;
    let mut items = Vec::new();
    let mut covered: HashSet<Key> = HashSet::new();
    let mut fallback: HashMap<String, Option<Key>> = HashMap::new();
    let (mut pairs, mut tried): (Vec<(Key, Key)>, HashSet<(Key, Key)>) = (Vec::new(), HashSet::new());
    let links = |vs: &Key, ps: &Key| dxbc::links(&info[vs].outputs, &info[ps].inputs, Stage::Pixel);
    for group in groups {
        let here = |stage: Stage| -> Vec<&Key> {
            let mut seen = HashSet::new();
            group.iter().filter(|k| info.get(*k).is_some_and(|i| i.stage == stage) && seen.insert(**k)).collect()
        };
        let vs_here = here(Stage::Vertex);
        for hs in here(Stage::Hull).into_iter().filter(|_| !layouts) {
            for ds in here(Stage::Domain) {
                budget.tick()?;
                if tried.insert((*hs, *ds)) {
                    budget.charge(2 * KEY_BYTES)?;
                    if tessellation_pair(&info[hs], &info[ds]) {
                        budget.charge(2 * KEY_BYTES)?;
                        pairs.push((*hs, *ds));
                    }
                }
            }
        }
        for key in group {
            budget.tick()?;
            let Some(i) = info.get(key) else { continue };
            match i.stage {
                Stage::Compute if covered.insert(*key) => {
                    budget.charge(KEY_BYTES)?;
                    keep(&mut items, Record::Compute { cs: *key }, budget)?;
                }
                Stage::Geometry if covered.insert(*key) => {
                    budget.charge(KEY_BYTES)?;
                    match (layouts, primitive::drawable(i.declared.primitive)) {
                        (true, _) => left_out.needs_layouts += 1,
                        (false, true) => keep(&mut items, Record::Geometry { gs: *key }, budget)?,
                        (false, false) => left_out.gs_patch += 1,
                    }
                }
                Stage::Pixel if layouts && covered.insert(*key) => {
                    budget.charge(KEY_BYTES)?;
                    keep(&mut items, Record::Pixel { vs: NONE, ps: *key }, budget)?;
                }
                Stage::Pixel if covered.insert(*key) => {
                    budget.charge(KEY_BYTES)?;
                    let local = vs_here
                        .iter()
                        .filter(|vs| links(vs, key))
                        .min_by_key(|vs| covered.contains(**vs))
                        .map(|vs| **vs);
                    let vs = match local {
                        Some(vs) => Some(vs),
                        None => {
                            let signature = signature_key(&i.inputs);
                            match fallback.get(&signature) {
                                Some(found) => *found,
                                None => {
                                    budget.tick()?;
                                    let found = all_vs.iter().find(|vs| links(vs, key)).copied();
                                    let entry = size_of::<(String, Option<Key>)>() + signature.len();
                                    budget.charge(entry as u64)?;
                                    fallback.insert(signature, found);
                                    found
                                }
                            }
                        }
                    };
                    if vs.is_some_and(|vs| covered.insert(vs)) {
                        budget.charge(KEY_BYTES)?;
                    }
                    keep(&mut items, Record::Pixel { vs: vs.unwrap_or(NONE), ps: *key }, budget)?;
                }
                _ => {}
            }
        }
    }
    for both_new in [true, false] {
        for (hs, ds) in &pairs {
            let new = usize::from(!covered.contains(hs)) + usize::from(!covered.contains(ds));
            if new == 2 || (new == 1 && !both_new) {
                covered.insert(*hs);
                covered.insert(*ds);
                budget.charge(2 * KEY_BYTES)?;
                keep(&mut items, Record::Tessellation { hs: *hs, ds: *ds }, budget)?;
            }
        }
    }
    let tessellation = of_stage(Stage::Hull).into_iter().chain(of_stage(Stage::Domain));
    let unpaired = tessellation.filter(|key| !covered.contains(key)).count();
    match layouts {
        true => left_out.needs_layouts += unpaired,
        false => left_out.tess_unpaired += unpaired,
    }
    for vs in &all_vs {
        if covered.insert(*vs) {
            budget.charge(KEY_BYTES)?;
            let inputs = &info[vs].inputs;
            match &laid {
                Some(laid) if inputs.iter().any(Element::from_vertex_buffer) => {
                    let found = laid.for_shader(vs, inputs);
                    left_out.needs_layouts += usize::from(found.is_empty());
                    for input in found {
                        let layout = Layout11 { vs: *vs, input: input.to_vec() };
                        keep(&mut items, Record::Layout11(Box::new(layout)), budget)?;
                    }
                }
                _ => keep(&mut items, Record::Vertex { vs: *vs }, budget)?,
            }
        }
    }
    Ok(Plan { items, left_out, variants: 0 })
}
