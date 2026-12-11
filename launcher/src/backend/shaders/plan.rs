// ------------ Shader Plan ------------
// Turns a game's library into the items the warm helper compiles (D3D11 shaders and pairs, recorded and learned D3D12
// pipelines) within time and memory limits, writes their pack and keeps plan.bin with the stamp it was made from.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::mem::size_of;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use peebify_helpers::shaders::d3d12::{
    default_blend, default_depth_stencil, default_rasterizer, stage_unit, sub, ComputePso, GraphicsPso, InputElement,
    NONE,
};
use peebify_helpers::shaders::dxbc::{self, primitive, Binding, Container, Counts, Declarations, Element, Stage};
use peebify_helpers::shaders::pack::{self, Key, Layout11, Record};
use peebify_helpers::shaders::rootsig::{self, Ranges, ALLOW_INPUT_LAYOUT};

use crate::backend::library::game_profiles;
use crate::backend::shaders::cache;
use crate::backend::shaders::gpu::{self, Caps, Vendor, STATE_OBJECT_ITEMS};
use crate::backend::shaders::jobs::{Code, Outcome};
use crate::backend::shaders::library::{
    item_key, item_units, key_of, mtime_ms, write_streamed, Library, INDEX_FILE, LIBRARY_FILE, RECORDING_FILE,
    SHARED_FILE,
};
use crate::backend::shaders::status::{
    load_state, load_warmed, read_by_older, restamp, same_target, save_keys, save_warmed, update_state, GameState,
    PLAN_FILE, WARMED_FILE,
};
use crate::backend::shaders::verdict::{complete, key_counts};

// ------------ Planning Limits ------------
// A plan stops at Stop, after 30 minutes or at half the PC's memory (4 to 32 GiB, counted by the planner).
// One stopped by memory is made again from recorded shaders alone, and one stopped by time keeps the saved plan.
const PLAN_TIME: Duration = Duration::from_secs(30 * 60);
const CLOCK_EVERY: u32 = 256;
const MIN_PLAN_BYTES: u64 = 4 << 30;
const MAX_PLAN_BYTES: u64 = 32 << 30;
const MIN_BACKGROUND_BYTES: u64 = 2 << 30;
const MAX_BACKGROUND_BYTES: u64 = 8 << 30;
const KEY_BYTES: u64 = size_of::<Key>() as u64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PlanStop {
    Cancelled,
    Time,
    Memory,
}

pub struct PlanBudget<'a> {
    started: Instant,
    time: Duration,
    bytes: u64,
    used: u64,
    items: usize,
    cancel: &'a AtomicBool,
    go_on: Option<&'a dyn Fn() -> bool>,
    ticks: u32,
    pub(super) learn: Duration,
}

impl<'a> PlanBudget<'a> {
    // Makes the normal planning budget of 30 minutes and half the PC's memory, between 4 and 32 GiB.
    pub fn new(cancel: &'a AtomicBool) -> PlanBudget<'a> {
        let ram = peebify_helpers::shaders::physical_memory().map_or(0, |(total, _)| total);
        PlanBudget::with(cancel, PLAN_TIME, (ram / 2).clamp(MIN_PLAN_BYTES, MAX_PLAN_BYTES))
    }

    // Makes the background replan budget of 30 minutes and a quarter of memory, between 2 and 8 GiB.
    pub fn background(cancel: &'a AtomicBool) -> PlanBudget<'a> {
        let ram = peebify_helpers::shaders::physical_memory().map_or(0, |(total, _)| total);
        PlanBudget::with(cancel, PLAN_TIME, (ram / 4).clamp(MIN_BACKGROUND_BYTES, MAX_BACKGROUND_BYTES))
    }

    // Makes a budget with the given time and memory limits, starting its clock now.
    pub fn with(cancel: &'a AtomicBool, time: Duration, bytes: u64) -> PlanBudget<'a> {
        let started = Instant::now();
        PlanBudget { started, time, bytes, used: 0, items: 0, cancel, go_on: None, ticks: 0, learn: LEARN_TIME }
    }

    // Returns the budget with a go-on check that ends planning as cancelled once it says stop.
    pub fn yielding(self, go_on: &'a dyn Fn() -> bool) -> PlanBudget<'a> {
        PlanBudget { go_on: Some(go_on), ..self }
    }

    // Tells whether the go-on check has asked planning to give way.
    fn yielded(&self) -> bool {
        self.go_on.is_some_and(|go_on| !go_on())
    }

    // Counts one step of work, stopping at once on cancel and checking time and yielding every 256 steps.
    pub fn tick(&mut self) -> Result<(), PlanStop> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(PlanStop::Cancelled);
        }
        self.ticks = self.ticks.wrapping_add(1);
        if self.ticks % CLOCK_EVERY != 0 {
            return Ok(());
        }
        if self.yielded() {
            return Err(PlanStop::Cancelled);
        }
        match self.started.elapsed() >= self.time {
            true => Err(PlanStop::Time),
            false => Ok(()),
        }
    }

    // Adds bytes to the memory counted so far and stops planning once it passes the limit.
    pub fn charge(&mut self, bytes: u64) -> Result<(), PlanStop> {
        self.used = self.used.saturating_add(bytes);
        match self.used > self.bytes {
            true => Err(PlanStop::Memory),
            false => Ok(()),
        }
    }

    // Counts one kept item and charges its memory to the budget.
    fn item(&mut self, item: &Record) -> Result<(), PlanStop> {
        self.items += 1;
        self.charge(size_of::<Record>() as u64 + KEY_BYTES * item.keys().len() as u64)
    }

    // Forgets the memory and items counted so far, ready for a second planning try.
    fn release(&mut self) {
        (self.used, self.items) = (0, 0);
    }

    // Describes for the log where planning stopped and how many items it had by then.
    fn why(&self, stop: PlanStop) -> String {
        let at = match stop {
            PlanStop::Memory => format!("at its {:.1} GB limit", self.bytes as f64 / (1u64 << 30) as f64),
            _ => format!("after {} min", self.started.elapsed().as_secs() / 60),
        };
        format!("planning stopped {at}, {} items so far", self.items)
    }
}

impl PlanStop {
    // Gives the plain reason shown to the user for each way planning can stop.
    fn detail(self) -> &'static str {
        match self {
            PlanStop::Cancelled => "planning was stopped",
            PlanStop::Time => "planning took over 30 minutes",
            PlanStop::Memory => "the plan grew past its share of this PC's memory",
        }
    }
}

// Turns a planning stop into the job outcome, stopped when cancelled and failed otherwise.
pub(super) fn stopped(stop: PlanStop) -> Outcome {
    match stop {
        PlanStop::Cancelled => Outcome::Stopped,
        PlanStop::Time => Outcome::failed(Code::PlanTime, stop.detail()),
        PlanStop::Memory => Outcome::failed(Code::PlanMemory, stop.detail()),
    }
}

// ------------ Planning ------------
// D3D11 covers each shader once, leaving out DXIL and SM 5.1. D3D12 keeps recorded and learned pipelines.
// Both fit the driver's fixed cache, counted in the game's own bytes per item, a state object as six.
pub const PLANNER_VERSION: u32 = 6;

// Gives the caps the game's cache bytes per item: measured, else its profile's, else the vendor's.
pub(super) fn sized_caps(dir: &Path, caps: Caps) -> Caps {
    let game = dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let profile = game_profiles::known_profile(&game)
        .and_then(game_profiles::shader_profile)
        .and_then(|shaders| shaders.cache_bytes_per_item);
    caps.with_item_bytes(cache::bytes_per_item(load_state(dir).bytes_per_item, profile, caps))
}

// Tells how many cache items a plan item counts as, more for a ray tracing state object.
fn charge(item: &Record) -> usize {
    match item {
        Record::State12(_) => STATE_OBJECT_ITEMS,
        _ => 1,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LeftOut {
    pub dxil: usize,
    pub sm51: usize,
    pub not_dxbc: usize,
    pub gs_patch: usize,
    pub tess_unpaired: usize,
    pub incomplete: usize,
    pub needs_layouts: usize,
    pub over_cache: usize,
    pub unrecorded: usize,
    pub stencil_ref: usize,
    pub intrinsics: usize,
}

impl LeftOut {
    // Adds up every reason into the number of shaders and pipelines left out.
    pub fn total(&self) -> usize {
        let shaders = self.dxil + self.sm51 + self.not_dxbc + self.gs_patch + self.tess_unpaired + self.needs_layouts;
        shaders + self.unrecorded + self.incomplete + self.over_cache + self.stencil_ref + self.intrinsics
    }

    // Lists each reason with its count for the log, or says none were left out.
    pub fn describe(&self) -> String {
        let parts: Vec<String> = [
            (self.dxil, "DXIL"),
            (self.sm51, "shader model 5.1"),
            (self.not_dxbc, "not DXBC"),
            (self.gs_patch, "geometry with patch input"),
            (self.tess_unpaired, "unpaired hull/domain"),
            (self.incomplete, "incomplete"),
            (self.needs_layouts, "needing the game's vertex layouts"),
            (self.over_cache, "over the driver's cache size"),
            (self.unrecorded, "not recorded yet"),
            (self.stencil_ref, "writing the stencil reference, which this GPU can't build"),
            (self.intrinsics, "using AMD shader intrinsics, which the compiler's device doesn't turn on"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
        match parts.is_empty() {
            true => "none left out".into(),
            false => format!("left out: {}", parts.join(", ")),
        }
    }
}

pub struct Plan {
    pub items: Vec<Record<'static>>,
    pub left_out: LeftOut,
    pub variants: usize,
}

struct Info {
    stage: Stage,
    inputs: Vec<Element>,
    outputs: Vec<Element>,
    patch: Vec<Element>,
    declared: Declarations,
}

impl Info {
    // Estimates the memory one read shader's details take, for the planning budget.
    fn bytes(&self) -> u64 {
        let elements = self.inputs.len() + self.outputs.len() + self.patch.len();
        (size_of::<(Key, Info)>() + elements * size_of::<Element>()) as u64
    }
}

impl Library {
    // Plans the game's items, retrying from recorded shaders alone when memory runs out, and says which.
    pub fn plan(
        &self,
        api: &str,
        caps: Caps,
        ray_tracing: bool,
        budget: &mut PlanBudget,
    ) -> Result<(Plan, bool), PlanStop> {
        let stop = match self.plan_api(api, caps, ray_tracing, budget, false) {
            Ok(planned) => return Ok(planned),
            Err(PlanStop::Cancelled) => return Err(PlanStop::Cancelled),
            Err(stop) => stop,
        };
        let why = budget.why(stop);
        if stop == PlanStop::Memory {
            budget.release();
            match self.plan_api(api, caps, ray_tracing, budget, true) {
                Ok((plan, _)) if !plan.items.is_empty() => {
                    log::warn!("shaders: {}: {why}, so it plans only the recorded pipelines", self.game());
                    return Ok((plan, true));
                }
                Err(PlanStop::Cancelled) => return Err(PlanStop::Cancelled),
                _ => {}
            }
        }
        log::warn!("shaders: {}: {why}", self.game());
        Err(stop)
    }

    // Plans the D3D12, Vulkan or D3D11 items once, from the whole library or from recorded shaders alone.
    fn plan_api(
        &self,
        api: &str,
        caps: Caps,
        ray_tracing: bool,
        budget: &mut PlanBudget,
        recorded_only: bool,
    ) -> Result<(Plan, bool), PlanStop> {
        let layouts = caps.vs_needs_layouts.then(|| self.layouts());
        match (api, recorded_only) {
            ("vulkan", _) => Ok((self.plan_vulkan(budget)?, recorded_only)),
            ("dx12", _) => {
                let cap = caps.plan_cap();
                let plan = self.plan_d3d12(cap, ray_tracing, budget)?;
                let heavier = plan.items.iter().map(charge).sum::<usize>() - plan.items.len();
                let (plan, recorded_only) = match caps.state_independent && !recorded_only {
                    true => self.with_learned(plan, cap.map(|cap| cap.saturating_sub(heavier)), budget)?,
                    false => (plan, recorded_only),
                };
                Ok((self.without_stencil_ref(plan, caps), recorded_only))
            }
            (_, false) => Ok((self.within_cap(self.plan_d3d11(layouts, budget)?, caps.d3d11_plan_cap()), false)),
            (_, true) => {
                let plan = plan_d3d11(&self.recorded_groups(), |key| self.blob(key), layouts, budget)?;
                Ok((self.within_cap(plan, caps.d3d11_plan_cap()), true))
            }
        }
    }

    // Plans every recorded Vulkan pipeline whose shaders, layout, render pass and device were all kept.
    fn plan_vulkan(&self, budget: &mut PlanBudget) -> Result<Plan, PlanStop> {
        let (mut items, mut left_out) = (Vec::new(), LeftOut::default());
        for item in self.vulkan_pipelines() {
            budget.tick()?;
            match item.keys().iter().all(|key| self.blob(key).is_some()) {
                true => keep(&mut items, item.clone(), budget)?,
                false => left_out.incomplete += 1,
            }
        }
        Ok(Plan { items, left_out, variants: 0 })
    }

    // Drops pipelines whose pixel shader writes the stencil reference when this GPU cannot build them.
    fn without_stencil_ref(&self, mut plan: Plan, caps: Caps) -> Plan {
        if caps.stencil_ref {
            return plan;
        }
        let mut seen: HashMap<Key, bool> = HashMap::new();
        let mut writes = |ps: &Key| {
            *seen.entry(*ps).or_insert_with(|| {
                let outputs = self.blob(ps).and_then(Container::parse).map(|shader| shader.outputs());
                outputs.is_some_and(|outputs| outputs.iter().any(Element::is_stencil_ref))
            })
        };
        let before = plan.items.len();
        plan.items.retain(|item| !matches!(item, Record::Graphics12(pso) if writes(&pso.shaders[1])));
        plan.left_out.stencil_ref = before - plan.items.len();
        if plan.left_out.stencil_ref > 0 {
            log::info!(
                "shaders: {}: {} pipelines whose pixel shader writes the stencil reference are left out, as this GPU \
                 fails them",
                self.game(),
                plan.left_out.stencil_ref
            );
        }
        plan
    }

    // Trims the plan to the cache cap, keeping items with recorded shaders first.
    fn within_cap(&self, mut plan: Plan, cap: Option<usize>) -> Plan {
        let over = cap.map_or(0, |cap| plan.items.len().saturating_sub(cap));
        if over > 0 {
            let recorded = self.recorded_keys();
            let seen = |item: &Record| item.keys().iter().any(|key| recorded.contains(key));
            plan.items.sort_by_key(|item| !seen(item));
            plan.items.truncate(plan.items.len() - over);
            plan.left_out.over_cache += over;
            log::info!("shaders: {}: {over} items left out to stay under the driver's fixed shader cache size", self.game());
        }
        plan
    }

    // Plans the D3D11 items from all of the library's shader groups.
    pub fn plan_d3d11(&self, layouts: Option<&[Layout11]>, budget: &mut PlanBudget) -> Result<Plan, PlanStop> {
        plan_d3d11(&self.groups(), |key| self.blob(key), layouts, budget)
    }

    // Picks the D3D12 pipelines that fit the cache, skipping incomplete and AMD intrinsics ones.
    pub fn plan_d3d12(&self, cap: Option<usize>, ray_tracing: bool, budget: &mut PlanBudget) -> Result<Plan, PlanStop> {
        let filtering = other_filtering(self.pipelines(), self.own_pipelines(), |key| self.blob(key));
        let (mut items, mut left_out, mut variants, mut untraced) = (Vec::new(), LeftOut::default(), 0, 0);
        let mut charged = 0;
        let mut intrinsics: HashMap<Key, bool> = HashMap::new();
        let mut uses_intrinsics = |item: &Record| {
            let (roots, pipeline) = (item.roots(), matches!(item, Record::Graphics12(_) | Record::Compute12(_)));
            pipeline
                && item.keys().into_iter().filter(|key| !roots.contains(key)).any(|key| {
                    *intrinsics.entry(key).or_insert_with(|| {
                        let shader = self.blob(&key).and_then(Container::parse);
                        shader.is_some_and(|shader| shader.binds_space(dxbc::AMD_INTRINSICS_SPACE))
                    })
                })
        };
        for (at, item) in self.pipelines().iter().enumerate() {
            budget.tick()?;
            if !ray_tracing && matches!(item, Record::State12(_)) {
                untraced += 1;
            } else if !item.keys().iter().all(|key| self.blob(key).is_some()) {
                left_out.incomplete += 1;
            } else if uses_intrinsics(item) {
                left_out.intrinsics += 1;
            } else if filtering.left_out.contains(&at) {
                variants += 1;
            } else if cap.is_some_and(|cap| charged + charge(item) > cap) {
                left_out.over_cache += 1;
            } else {
                charged += charge(item);
                keep(&mut items, item.clone(), budget)?;
            }
        }
        if variants > 0 {
            let kept: Vec<String> = filtering.kept.iter().map(|anisotropy| format!("{anisotropy}x")).collect();
            log::debug!("shaders: {}: plans the texture filtering of {}", self.game(), kept.join(", "));
        }
        if left_out.over_cache > 0 {
            log::info!(
                "shaders: {}: {} pipelines left out to stay under the driver's fixed shader cache size",
                self.game(),
                left_out.over_cache
            );
        }
        if untraced > 0 {
            let game = self.game();
            log::info!("shaders: {game}: {untraced} ray tracing state objects left out, as compiling them is off");
        }
        if left_out.intrinsics > 0 {
            log::info!(
                "shaders: {}: {} pipelines using AMD shader intrinsics left out, as the compiler's device doesn't turn \
                 them on",
                self.game(),
                left_out.intrinsics
            );
        }
        let own = self.own_pipelines().min(self.pipelines().len());
        let traced = |item: &&Record| matches!(item, Record::State12(_));
        let own_traced: HashSet<Key> = self.pipelines()[..own].iter().filter(traced).map(item_key).collect();
        items.sort_by_key(|item| matches!(item, Record::State12(_)) && !own_traced.contains(&item_key(item)));
        Ok(Plan { items, left_out, variants })
    }
}

// ------------ One Texture Filtering Setting ------------
// A shared pipeline whose root signature differs from a kept one only in how its static samplers filter is left out;
// the kept setting is this PC's own recording's, else the one most shared pipelines use.
struct Filtering {
    left_out: HashSet<usize>,
    kept: Vec<u32>,
}

// Returns a D3D12 pipeline's root signature key, or none for other items.
fn root_of<'a>(item: &'a Record) -> Option<&'a Key> {
    match item {
        Record::Graphics12(pso) => Some(&pso.root_signature),
        Record::Compute12(pso) => Some(&pso.root_signature),
        _ => None,
    }
}

// Finds shared pipelines that differ from kept ones only in how their static samplers filter.
fn other_filtering<'a>(
    pipelines: &[Record],
    own: usize,
    blob: impl Fn(&Key) -> Option<&'a [u8]>,
) -> Filtering {
    let (mut read, mut ids, mut sets) = (HashMap::new(), HashMap::new(), Vec::new());
    let placed: Vec<Option<(Key, usize)>> = pipelines
        .iter()
        .map(|item| {
            let root = root_of(item)?;
            *read.entry(*root).or_insert_with(|| {
                let samplers = rootsig::static_samplers(blob(root)?)?;
                let id = *ids.entry(samplers.set.to_vec()).or_insert_with(|| {
                    sets.push((samplers.set.to_vec(), samplers.anisotropy()));
                    sets.len() - 1
                });
                Some((samplers.base, id))
            })
        })
        .collect();
    let own = own.min(placed.len());
    let mut on_base: HashMap<Key, BTreeSet<usize>> = HashMap::new();
    for (base, set) in placed.iter().flatten() {
        on_base.entry(*base).or_default().insert(*set);
    }
    let mut kept: BTreeSet<usize> = placed[..own].iter().flatten().map(|(_, set)| *set).collect();
    if kept.is_empty() {
        let mut votes: HashMap<usize, usize> = HashMap::new();
        for (_, set) in placed[own..].iter().flatten().filter(|(base, _)| on_base[base].len() > 1) {
            *votes.entry(*set).or_default() += 1;
        }
        let most = votes.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| sets[b.0].0.cmp(&sets[a.0].0)));
        kept.extend(most.map(|(set, _)| set));
    }
    let other: HashSet<usize> = on_base
        .values()
        .filter(|seen| seen.iter().any(|set| kept.contains(set)))
        .flat_map(|seen| seen.iter().filter(|set| !kept.contains(*set)).copied())
        .collect();
    let left_out = (own..placed.len()).filter(|at| placed[*at].is_some_and(|(_, set)| other.contains(&set))).collect();
    Filtering { left_out, kept: kept.iter().map(|set| sets[*set].1).collect() }
}

// Adds an item to the plan after charging it to the budget.
pub(super) fn keep(
    items: &mut Vec<Record<'static>>,
    item: Record<'static>,
    budget: &mut PlanBudget,
) -> Result<(), PlanStop> {
    budget.item(&item)?;
    items.push(item);
    Ok(())
}

// Builds a text key from a shader's input signature so vertex shader matches can be reused.
fn signature_key(elements: &[Element]) -> String {
    let mut out = String::new();
    for e in elements {
        out.push_str(&format!(
            "{}{}:{}:{}:{}:{}:{}:{};",
            e.name.to_ascii_uppercase(),
            e.index,
            e.register,
            e.mask,
            e.rw_mask,
            e.system_value,
            e.component_type,
            e.min_precision
        ));
    }
    out
}

// Reads a shader's stage and signatures, counting DXIL, SM 5.1 and non-DXBC ones as left out.
fn read(c: &Container, left_out: &mut LeftOut) -> Option<Info> {
    if c.is_dxil() {
        left_out.dxil += 1;
        return None;
    }
    let stage = c.stage();
    match c.version() {
        Some(version) if version > (5, 0) => left_out.sm51 += 1,
        Some(_) if stage != Stage::Other => {
            let tessellation = matches!(stage, Stage::Hull | Stage::Domain);
            let declared = match stage {
                Stage::Geometry | Stage::Hull | Stage::Domain => c.declarations(),
                _ => Declarations::default(),
            };
            let patch = if tessellation { c.patch_constants() } else { Vec::new() };
            return Some(Info { stage, inputs: c.inputs(), outputs: c.outputs(), patch, declared });
        }
        _ => left_out.not_dxbc += 1,
    }
    None
}

// ------------ Warm Pack ------------
// The pack the warm helper reads: each item after every shader it names, each shader written once, streamed to disk as
// it is put together. An item missing a shader is left out. A run started again reads the same pack.

// Writes the warm pack for the items from the library's shaders and returns the written item keys.
pub fn write_pack(path: &Path, items: &[Record], library: &Library) -> Result<Vec<Key>, String> {
    write_pack_with(path, items, |key| library.blob(key))
}

// Streams each item and its shaders once into the pack, skipping items missing a shader.
fn write_pack_with<'b>(
    path: &Path,
    items: &[Record],
    blob: impl Fn(&Key) -> Option<&'b [u8]>,
) -> Result<Vec<Key>, String> {
    let mut written: HashSet<Key> = HashSet::new();
    let (mut written_items, mut scratch) = (Vec::new(), Vec::new());
    write_streamed(path, |out| {
        out.write_all(&pack::header())?;
        for item in items {
            let keys = item.keys();
            if keys.is_empty() || keys.iter().any(|k| blob(k).is_none()) {
                continue;
            }
            for key in keys {
                if written.insert(key) {
                    pack::write_blob(out, &key, blob(&key).unwrap_or_default())?;
                }
            }
            scratch.clear();
            pack::encode_into(&mut scratch, item)?;
            out.write_all(&scratch)?;
            written_items.push(key_of(&scratch));
        }
        Ok(())
    })
    .map_err(|e| format!("could not write {}: {e}", path.display()))?;
    Ok(written_items)
}

// ------------ What A Plan Was Made From ------------
// A plan's stamp names the planner version, API, vendor, the sizes and times of library.pack, files.json and the packs
// (stamped before reading), and the ray tracing choice; a plan is stale when its stamp differs from now.

// Gives a file's size and modified time as a stamp, or empty when it is missing.
pub(super) fn file_stamp(path: &Path) -> String {
    std::fs::metadata(path).map(|m| format!("{}:{}", m.len(), mtime_ms(&m))).unwrap_or_default()
}

// Stamps the recording and shared packs together, taken before they are read.
pub(super) fn pack_stamps(dir: &Path) -> String {
    [RECORDING_FILE, SHARED_FILE].map(|name| file_stamp(&dir.join(name))).join("|")
}

// Builds the stamp a plan is saved with from planner version, API, vendor, files and ray tracing.
pub(super) fn plan_stamp(dir: &Path, api: &str, vendor: Vendor, ray_tracing: bool, packs: &str) -> String {
    let saved = [LIBRARY_FILE, INDEX_FILE].map(|name| file_stamp(&dir.join(name))).join("|");
    let rt_off = if ray_tracing || api != "dx12" { "" } else { "|no-rt" };
    format!("{PLANNER_VERSION}|{api}|{}|{saved}|{packs}{rt_off}", vendor.as_str())
}

// Builds the plan stamp the game's files would give right now.
pub(super) fn stamp_now(dir: &Path, api: &str, vendor: Vendor, ray_tracing: bool) -> String {
    plan_stamp(dir, api, vendor, ray_tracing, &pack_stamps(dir))
}

// Tells whether a stamp was made by a different planner version.
fn planned_by_older(stamp: &str) -> bool {
    stamp.split('|').next().is_some_and(|planner| !planner.is_empty() && planner != PLANNER_VERSION.to_string())
}

// ------------ Keeping The Plan ------------
// plan.bin is written with its stamp and whether it is recorded-only, by compiles, scans and plans made again from
// Peebify's own files; a plan stopped at its limit writes nothing, and growth from a newer Peebify is noted as such.

// Saves the plan's keys and puts its left-out count, recorded-only flag and stamp in the state.
pub(super) fn keep_plan(
    dir: &Path,
    identity: &str,
    keys: &[Key],
    left_out: usize,
    recorded_only: bool,
    stamp: String,
    state: &mut GameState,
) -> Result<(), String> {
    save_keys(&dir.join(PLAN_FILE), identity, &keys.iter().copied().collect())?;
    state.left_out = left_out;
    state.recorded_only = recorded_only;
    restamp(state, stamp);
    Ok(())
}

pub(super) struct PlanTarget<'a> {
    pub(super) dir: &'a Path,
    pub(super) api: &'a str,
    pub(super) identity: &'a str,
    pub(super) vendor: Vendor,
    pub(super) ray_tracing: bool,
}

// Plans the game and saves it with its stamp, noting when a newer planner found more to compile.
pub(super) fn save_plan(
    library: &Library,
    to: &PlanTarget,
    packs: &str,
    mut budget: PlanBudget,
    finish: impl FnOnce(&mut GameState),
) -> Result<Result<(usize, LeftOut), PlanStop>, String> {
    let caps = gpu::caps(to.vendor);
    let planned = library.plan(to.api, sized_caps(to.dir, caps), to.ray_tracing, &mut budget);
    if matches!(planned, Err(PlanStop::Cancelled)) || budget.yielded() {
        return Ok(Err(PlanStop::Cancelled));
    }
    let mut planning = load_state(to.dir);
    let pending = |state: &GameState| key_counts(to.dir, state, to.identity, caps, false).pending;
    let (before, older, read_was) = (pending(&planning), planned_by_older(&planning.plan_stamp), planning.scan.clone());
    let kept = match planned {
        Ok((plan, recorded_only)) => {
            let (keys, units) = planned_units(&plan.items, caps);
            let stamp = plan_stamp(to.dir, to.api, to.vendor, to.ray_tracing, packs);
            keep_plan(to.dir, to.identity, &keys, plan.left_out.total(), recorded_only, stamp, &mut planning)?;
            cover_planned(&to.dir.join(WARMED_FILE), to.identity, &planning, &units, caps)?;
            Ok((keys.len(), plan.left_out))
        }
        Err(stop) => Err(stop),
    };
    let after = kept.is_ok().then(|| pending(&planning));
    update_state(to.dir, |state| {
        if after.is_some() {
            (state.left_out, state.recorded_only) = (planning.left_out, planning.recorded_only);
            restamp(state, planning.plan_stamp);
        }
        finish(state);
        if let Some(after) = after {
            let now = state.scan.as_ref();
            let reread = read_was.zip(now).is_some_and(|(was, now)| read_by_older(&was.fingerprint, &now.fingerprint));
            state.planned_more = match after > before {
                true => (older || reread) && complete(state, after),
                false => state.planned_more && after > 0,
            };
        }
    })?;
    Ok(kept)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Replan {
    Made(usize, LeftOut),
    Later,
    Unread,
}

// Makes the plan again in the background, giving way whenever the caller says to stop.
pub(super) fn replan(
    to: &PlanTarget,
    from_files: bool,
    use_shared: bool,
    go_on: &dyn Fn() -> bool,
) -> Result<Replan, String> {
    let packs = pack_stamps(to.dir);
    if !go_on() {
        return Ok(Replan::Later);
    }
    if from_files && !Library::notes_current(to.dir) {
        return Ok(Replan::Unread);
    }
    let library = Library::load_for_plan(to.dir, from_files, use_shared);
    if !go_on() {
        return Ok(Replan::Later);
    }
    let never = AtomicBool::new(false);
    match save_plan(&library, to, &packs, PlanBudget::background(&never).yielding(go_on), |_| {})? {
        Ok((items, left_out)) => Ok(Replan::Made(items, left_out)),
        Err(PlanStop::Cancelled) => Ok(Replan::Later),
        Err(stop) => Err(stop.detail().into()),
    }
}

// ------------ Covering Plan Items By Their Units ------------
// An item whose units are all warmed counts as compiled, and within a plan only the first item adding a unit is kept;
// items without units compile whole. A compile keeps only compiled items its plan still has, with their units.

// Drops compiled keys the plan no longer has and returns how many went.
pub(super) fn trim_to_plan(warmed: &mut HashSet<Key>, plan: &[Key]) -> usize {
    let before = warmed.len();
    let planned: HashSet<&Key> = plan.iter().collect();
    warmed.retain(|key| planned.contains(key));
    before - warmed.len()
}

// Returns each item's key and, for items that have units, the units they consist of.
pub(super) fn planned_units(items: &[Record], caps: Caps) -> (Vec<Key>, HashMap<Key, Vec<Key>>) {
    let keys: Vec<Key> = items.iter().map(item_key).collect();
    let units = items.iter().zip(&keys).filter_map(|(item, key)| Some((*key, item_units(item, caps)?))).collect();
    (keys, units)
}

// Marks planned items whose units are all compiled as compiled in the saved warmed file.
pub(super) fn cover_planned(
    path: &Path,
    identity: &str,
    state: &GameState,
    units_map: &HashMap<Key, Vec<Key>>,
    caps: Caps,
) -> Result<(), String> {
    let Some(mut file) = load_warmed(path, state).filter(|file| same_target(&file.identity, identity, caps)) else {
        return Ok(());
    };
    let before = file.items.len();
    sweep_covered(&mut file.items, &file.units, units_map);
    match file.items.len() > before {
        true => save_warmed(path, identity, &file.items, &file.units, &file.partial),
        false => Ok(()),
    }
}

#[derive(Default)]
pub(super) struct Covered {
    pub(super) pending: Vec<Record<'static>>,
    pub(super) covered: usize,
    pub(super) deduped: usize,
}

// Sorts items into those still to compile, those covered by compiled units and duplicates.
pub(super) fn to_compile_covered(
    items: Vec<Record<'static>>,
    keys: &[Key],
    warmed: &mut HashSet<Key>,
    skip: impl Fn(&Key) -> bool,
    warmed_units: &HashSet<Key>,
    units_map: &HashMap<Key, Vec<Key>>,
) -> Covered {
    let mut out = Covered::default();
    let mut running = warmed_units.clone();
    for (item, key) in items.into_iter().zip(keys) {
        if warmed.contains(key) || skip(key) {
            continue;
        }
        match units_map.get(key) {
            Some(units) if units.iter().all(|unit| warmed_units.contains(unit)) => {
                warmed.insert(*key);
                out.covered += 1;
            }
            Some(units) if units.iter().any(|unit| !running.contains(unit)) => {
                running.extend(units.iter().copied());
                out.pending.push(item);
            }
            Some(_) => out.deduped += 1,
            None => out.pending.push(item),
        }
    }
    out
}

// Adds the units of every compiled item to the set of compiled units.
pub(super) fn extend_units(warmed_units: &mut HashSet<Key>, warmed: &HashSet<Key>, units_map: &HashMap<Key, Vec<Key>>) {
    for key in warmed {
        if let Some(units) = units_map.get(key) {
            warmed_units.extend(units.iter().copied());
        }
    }
}

// Marks as compiled every planned item whose units are all compiled.
pub(super) fn sweep_covered(
    warmed: &mut HashSet<Key>,
    warmed_units: &HashSet<Key>,
    units_map: &HashMap<Key, Vec<Key>>,
) {
    for (key, units) in units_map {
        if !warmed.contains(key) && units.iter().all(|unit| warmed_units.contains(unit)) {
            warmed.insert(*key);
        }
    }
}

// ------------ Recorded Input Layouts ------------
// A vertex shader reading a vertex buffer is drawn with up to 16 of its own recorded layouts, else up to 4 that fit it
// (same semantic, index and number kind per input it reads); layouts building the same shader are drawn once.

const PROJECTED: usize = 4;
const OWN_LAYOUTS: usize = 16;
const APPEND_ALIGNED: u32 = u32::MAX;
const UINT_FORMATS: [u32; 11] = [3, 7, 12, 17, 25, 30, 36, 42, 50, 57, 62];
const SINT_FORMATS: [u32; 10] = [4, 8, 14, 18, 32, 38, 43, 52, 59, 64];

// Tells whether a vertex format holds unsigned, signed or float numbers.
fn number_kind(format: u32) -> u32 {
    if UINT_FORMATS.contains(&format) {
        1
    } else if SINT_FORMATS.contains(&format) {
        2
    } else {
        3
    }
}

// Tells whether a layout supplies each vertex buffer input with a matching semantic, index and kind.
fn fits(layout: &[InputElement], inputs: &[Element]) -> bool {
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

// ------------ Learned Pipelines ------------
// A Unity game on Direct3D 12 builds its root signatures as it runs, so where the driver caches each stage on its own,
// the game files' shaders are paired with the root signatures its recorded pipelines used for the same resource counts.

pub(super) const LEARN_TIME: Duration = Duration::from_secs(2 * 60);
pub(super) const LEARN_BEFORE_LAUNCH: Duration = Duration::from_secs(10);
const MAX_EXAMINED: usize = 5_000_000;
const LEARN_CLOCK_EVERY: usize = 1024;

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
        } else if self.examined % LEARN_CLOCK_EVERY == 0 && self.started.elapsed() >= self.limit {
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
const LEARNED_UINT_FORMATS: [u32; 4] = [42, 17, 7, 3];
const LEARNED_SINT_FORMATS: [u32; 4] = [43, 18, 8, 4];

// Returns the 32-bit formats with one to four components for a signature's component type.
fn formats(component_type: u32) -> [u32; 4] {
    match component_type {
        1 => LEARNED_UINT_FORMATS,
        2 => LEARNED_SINT_FORMATS,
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

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use peebify_helpers::shaders::d3d12::{InputElement, NONE};
    use peebify_helpers::shaders::dxbc::primitive;

    use crate::backend::shaders::library::{item_key, RECORDING_FILE};

    use super::{fits, number_kind, OWN_LAYOUTS, *};

    // ------------ Shader Plan Tests ------------
    // Which shaders and pipelines a plan takes and leaves out, how vertex and pixel shaders pair, layouts, the caps by
    // time, memory and cache size, recordings and learned pipelines, and the pack and plan.bin it writes.

    fn unlimited(cancel: &AtomicBool) -> PlanBudget<'_> {
        PlanBudget::new(cancel)
    }

    fn signature(elements: &[(&str, u32, u32, u32)]) -> Vec<u8> {
        let mut out = (elements.len() as u32).to_le_bytes().to_vec();
        out.extend(8u32.to_le_bytes());
        let names_at = 8 + elements.len() * 24;
        let mut names = Vec::new();
        for (name, sv, register, mask) in elements {
            for v in [(names_at + names.len()) as u32, 0, *sv, 3, *register, *mask] {
                out.extend(v.to_le_bytes());
            }
            names.extend(name.as_bytes());
            names.push(0);
        }
        out.extend(names);
        out
    }

    fn program(kind: u32, version: u32, tokens: &[u32]) -> Vec<u8> {
        let words = [(kind << 16) | version, 2 + tokens.len() as u32];
        words.iter().chain(tokens).flat_map(|word| word.to_le_bytes()).collect()
    }

    fn container(kind: u32, inputs: &[(&str, u32, u32, u32)], outputs: &[(&str, u32, u32, u32)]) -> Vec<u8> {
        built(&[(b"ISGN", signature(inputs)), (b"OSGN", signature(outputs)), (b"SHEX", program(kind, 0x50, &[]))])
    }

    fn built(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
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
        for v in [1, (base + body.len()) as u32, chunks.len() as u32] {
            out.extend(v.to_le_bytes());
        }
        for o in offsets {
            out.extend(o.to_le_bytes());
        }
        out.extend(body);
        out
    }

    #[test]
    fn every_shader_is_planned_once_with_a_vertex_shader_that_feeds_it() {
        let pos = ("SV_Position", 1, 0, 0xf);
        let vs_a = container(1, &[("POSITION", 0, 0, 0x7)], &[pos, ("TEXCOORD", 0, 1, 0x3)]);
        let ps_a = container(0, &[pos, ("TEXCOORD", 0, 1, 0x3)], &[("SV_Target", 0, 0, 0xf)]);
        let ps_b = container(0, &[pos, ("COLOR", 0, 2, 0xf)], &[("SV_Target", 0, 0, 0xf)]);
        let ps_lost = container(0, &[pos, ("NORMAL", 0, 3, 0x7)], &[("SV_Target", 0, 0, 0xf)]);
        let cs = container(5, &[], &[]);
        let vs_b = container(1, &[("POSITION", 0, 0, 0x7)], &[pos, ("COLOR", 0, 2, 0xf)]);
        let vs_alone = container(1, &[("POSITION", 0, 0, 0x7)], &[pos]);

        let mut blobs = HashMap::new();
        let mut key = |bytes: &Vec<u8>| {
            let k = key_of(bytes);
            blobs.insert(k, bytes.clone());
            k
        };
        let (va, pa, pb, pl, c, vb, vl) =
            (key(&vs_a), key(&ps_a), key(&ps_b), key(&ps_lost), key(&cs), key(&vs_b), key(&vs_alone));
        let groups = vec![vec![va, pa, pb, pl, c], vec![vb, pl], vec![vl]];

        let go = AtomicBool::new(false);
        let plan = plan_d3d11(&groups, |k| blobs.get(k).map(Vec::as_slice), None, &mut unlimited(&go)).unwrap();
        assert_eq!(
            plan.items,
            vec![
                Record::Pixel { vs: va, ps: pa },
                Record::Pixel { vs: vb, ps: pb },
                Record::Pixel { vs: NONE, ps: pl },
                Record::Compute { cs: c },
                Record::Vertex { vs: vl },
            ],
            "a pixel shader no vertex shader feeds is planned once, for a pass-through vertex shader"
        );
        assert_eq!(plan.left_out, LeftOut::default());
        assert_eq!(plan.left_out.describe(), "none left out");
    }

    #[test]
    fn a_vertex_shader_feeds_a_pixel_shader_only_with_the_same_types_and_what_it_reads_written() {
        let pos = ("SV_Position", 1, 0, 0xf);
        let vs = container(1, &[], &[pos, ("TEXCOORD", 0, 1, 0x3)]);
        let mut wants = signature(&[pos, ("TEXCOORD", 0, 1, 0x3)]);
        wants[8 + 24 + 12] = 1;
        let ps = built(&[(b"ISGN", wants), (b"OSGN", signature(&[])), (b"SHEX", program(0, 0x50, &[]))]);
        let (vk, pk) = (key_of(&vs), key_of(&ps));
        let blobs: HashMap<Key, Vec<u8>> = [(vk, vs), (pk, ps)].into_iter().collect();
        let go = AtomicBool::new(false);
        let blob = |k: &Key| blobs.get(k).map(Vec::as_slice);
        let plan = plan_d3d11(&[vec![vk, pk]], blob, None, &mut unlimited(&go)).unwrap();
        assert_eq!(
            plan.items,
            vec![Record::Pixel { vs: NONE, ps: pk }, Record::Vertex { vs: vk }],
            "uint against float"
        );
    }

    #[test]
    fn geometry_and_tessellation_stages_are_planned_and_the_rest_left_out_once_by_reason() {
        let point = [("SV_Position", 1, 0, 0xf), ("TEXCOORD", 0, 1, 0x3)];
        let patch = signature(&[("SV_TessFactor", 13, 0, 0x1), ("KEEP", 0, 1, 0x1)]);
        let gs = |input: u32, tag: u32| {
            let tokens = [0x0100_006a | (tag << 11), 0x0100_005d | (input << 11)];
            built(&[(b"ISGN", signature(&point)), (b"OSGN", signature(&point)), (b"SHEX", program(2, 0x50, &tokens))])
        };
        let tess = |kind: u32, domain: u32, tag: u32| {
            let points = if kind == 3 { 0x0100_0094 } else { 0x0100_0093 };
            let inputs = 0x0100_0093 | (3 << 11);
            let tokens = [0x0100_006a | (tag << 11), points | (3 << 11), inputs, 0x0100_0095 | (domain << 11)];
            built(&[
                (b"ISGN", signature(&point)),
                (b"OSGN", signature(&point)),
                (b"PCSG", patch.clone()),
                (b"SHEX", program(kind, 0x50, &tokens)),
            ])
        };
        let dxil = built(&[(b"DXIL", program(0, 0x60, &[]))]);
        let sm51 = built(&[(b"ISGN", signature(&point)), (b"SHEX", program(0, 0x51, &[]))]);

        let mut blobs = HashMap::new();
        let mut key = |bytes: Vec<u8>| {
            let k = key_of(&bytes);
            blobs.insert(k, bytes);
            k
        };
        let (g, g_patch) = (key(gs(primitive::TRIANGLE, 1)), key(gs(11, 2)));
        let (h1, h2, h3) = (key(tess(3, 2, 1)), key(tess(3, 2, 2)), key(tess(3, 2, 3)));
        let (d1, d2, d3, d_quad) = (key(tess(4, 2, 1)), key(tess(4, 2, 2)), key(tess(4, 2, 3)), key(tess(4, 3, 4)));
        let (x, s, junk, gone) = (key(dxil), key(sm51), key(b"DXBC but not really".to_vec()), [9u8; 20]);
        let groups =
            vec![vec![g, h1, h2, d1, d2, d_quad, x, s], vec![g, g_patch, h3, x], vec![d3, junk], vec![d3, gone, s]];

        let go = AtomicBool::new(false);
        let plan = plan_d3d11(&groups, |k| blobs.get(k).map(Vec::as_slice), None, &mut unlimited(&go)).unwrap();
        assert_eq!(
            plan.items,
            vec![
                Record::Geometry { gs: g },
                Record::Tessellation { hs: h1, ds: d1 },
                Record::Tessellation { hs: h2, ds: d2 },
            ],
            "each geometry shader once, and the fewest pairs that cover every hull and domain shader"
        );
        let want = LeftOut { dxil: 1, sm51: 1, not_dxbc: 2, gs_patch: 1, tess_unpaired: 3, ..LeftOut::default() };
        assert_eq!(plan.left_out, want, "pairs come from one group; a domain mismatch never pairs");
        assert_eq!(
            plan.left_out.describe(),
            "left out: 1 DXIL, 1 shader model 5.1, 2 not DXBC, 1 geometry with patch input, 3 unpaired hull/domain"
        );
        let amd = plan_d3d11(&groups, |k| blobs.get(k).map(Vec::as_slice), Some(&[]), &mut unlimited(&go)).unwrap();
        assert!(amd.items.is_empty(), "geometry, hull and domain shaders compile with the vertex shader before them");
        let want = LeftOut { dxil: 1, sm51: 1, not_dxbc: 2, needs_layouts: 9, ..LeftOut::default() };
        assert_eq!(amd.left_out, want, "each one once, under one reason");
    }

    #[test]
    fn where_a_vertex_shader_needs_the_games_layouts_only_stages_that_compile_alike_in_any_state_are_planned() {
        let pos = ("SV_Position", 1, 0, 0xf);
        let point = [pos, ("TEXCOORD", 0, 1, 0x3)];
        let vs_fed = container(1, &[("POSITION", 0, 0, 0x7)], &point);
        let vs_free = container(1, &[("SV_VertexID", 6, 0, 0x1)], &point);
        let ps = container(0, &point, &[("SV_Target", 0, 0, 0xf)]);
        let cs = container(5, &[], &[]);
        let triangles = [0x0100_005d | (primitive::TRIANGLE << 11)];
        let gs = built(&[
            (b"ISGN", signature(&point)),
            (b"OSGN", signature(&point)),
            (b"SHEX", program(2, 0x50, &triangles)),
        ]);
        let tess = |kind: u32| {
            let points = if kind == 3 { 0x0100_0094 } else { 0x0100_0093 };
            let tokens = [points | (3 << 11), 0x0100_0093 | (3 << 11), 0x0100_0095 | (2 << 11)];
            built(&[
                (b"ISGN", signature(&point)),
                (b"OSGN", signature(&point)),
                (b"PCSG", signature(&[("SV_TessFactor", 13, 0, 0x1)])),
                (b"SHEX", program(kind, 0x50, &tokens)),
            ])
        };
        let mut blobs = HashMap::new();
        let mut key = |bytes: Vec<u8>| {
            let k = key_of(&bytes);
            blobs.insert(k, bytes);
            k
        };
        let (vf, vl, p, c, g, h, d) =
            (key(vs_fed), key(vs_free), key(ps), key(cs), key(gs), key(tess(3)), key(tess(4)));
        let groups = vec![vec![vf, p, c, g, h, d], vec![vl]];
        let go = AtomicBool::new(false);
        let blob = |k: &Key| blobs.get(k).map(Vec::as_slice);

        let amd = plan_d3d11(&groups, blob, Some(&[]), &mut unlimited(&go)).unwrap();
        assert_eq!(
            amd.items,
            vec![Record::Pixel { vs: NONE, ps: p }, Record::Compute { cs: c }, Record::Vertex { vs: vl }],
            "a pixel shader goes behind the pass-through vertex shader, never a game's, and a vertex shader that reads \
             only system values is planned on its own"
        );
        let want = LeftOut { needs_layouts: 4, ..LeftOut::default() };
        assert_eq!(amd.left_out, want, "the vertex shader that reads POSITION, the geometry, hull and domain shaders");
        assert_eq!(amd.left_out.describe(), "left out: 4 needing the game's vertex layouts");

        let nvidia = plan_d3d11(&groups, blob, None, &mut unlimited(&go)).unwrap();
        assert_eq!(
            nvidia.items,
            vec![
                Record::Pixel { vs: vf, ps: p },
                Record::Compute { cs: c },
                Record::Geometry { gs: g },
                Record::Tessellation { hs: h, ds: d },
                Record::Vertex { vs: vl },
            ],
            "NVIDIA's plan is the one it always was"
        );
        assert_eq!(nvidia.left_out, LeftOut::default());
    }

    fn element(name: &str, semantic_index: u32, format: u32) -> InputElement {
        InputElement { name: name.into(), semantic_index, format, slot: 0, offset: u32::MAX, class: 0, step: 0 }
    }

    #[test]
    fn where_a_vertex_shader_needs_the_games_layouts_it_is_drawn_with_the_recorded_ones_or_up_to_four_that_fit() {
        let pos = ("SV_Position", 1, 0, 0xf);
        let fed = |inputs: &[(&str, u32, u32, u32)]| container(1, inputs, &[pos]);
        let vs_own = fed(&[("POSITION", 0, 0, 0x707)]);
        let vs_lit = fed(&[("POSITION", 0, 0, 0x707), ("normal", 0, 1, 0x707)]);
        let vs_odd = fed(&[("BLENDINDICES", 0, 0, 0xf0f)]);
        let vs_free = fed(&[("SV_VertexID", 6, 0, 0x1)]);
        let mut blobs = HashMap::new();
        let mut key = |bytes: Vec<u8>| {
            let k = key_of(&bytes);
            blobs.insert(k, bytes);
            k
        };
        let (own, lit, odd, free) = (key(vs_own), key(vs_lit), key(vs_odd), key(vs_free));
        let blob = |k: &Key| blobs.get(k).map(Vec::as_slice);
        let groups = vec![vec![own, lit, odd, free]];
        let position = vec![element("POSITION", 0, 6)];
        let lit_full = vec![element("POSITION", 0, 6), element("NORMAL", 0, 6), element("TEXCOORD", 0, 16)];
        let lit_packed = vec![element("POSITION", 0, 6), element("NORMAL", 0, 28)];
        let lit_uint = vec![element("POSITION", 0, 6), element("NORMAL", 0, 30)];
        let blend_uint = vec![element("BLENDINDICES", 0, 30)];
        let other = |n: u8| Layout11 { vs: [n; 20], input: lit_full.clone() };
        let recorded = vec![
            Layout11 { vs: own, input: position.clone() },
            Layout11 { vs: own, input: position.clone() },
            Layout11 { vs: [50; 20], input: lit_packed.clone() },
            other(51),
            other(52),
            Layout11 { vs: [53; 20], input: lit_uint.clone() },
            Layout11 { vs: [54; 20], input: blend_uint.clone() },
        ];
        let go = AtomicBool::new(false);
        let amd = plan_d3d11(&groups, blob, Some(&recorded), &mut unlimited(&go)).unwrap();
        let laid =
            |vs: Key, input: &Vec<InputElement>| Record::Layout11(Box::new(Layout11 { vs, input: input.clone() }));
        assert_eq!(
            amd.items,
            vec![laid(own, &position), laid(lit, &lit_full), laid(lit, &lit_packed), Record::Vertex { vs: free }],
            "its own layout once; layouts made for the most vertex shaders first, a normal read as floats never fed \
             integers, and a uint layout never fits a float input"
        );
        assert_eq!(amd.left_out, LeftOut { needs_layouts: 1, ..LeftOut::default() }, "the one nothing fits");

        let formats = [2, 6, 10, 16, 24, 28];
        let many: Vec<Layout11> = (0..6u8)
            .map(|n| {
                let input = vec![element("POSITION", 0, formats[usize::from(n)]), element("COLOR", n.into(), 28)];
                Layout11 { vs: [60 + n; 20], input }
            })
            .collect();
        let capped = plan_d3d11(&[vec![own]], blob, Some(&many), &mut unlimited(&go)).unwrap();
        assert_eq!(capped.items.len(), 4, "at most four made-up pairings for a shader the recorder never saw laid out");
        let none = plan_d3d11(&groups, blob, Some(&[]), &mut unlimited(&go)).unwrap();
        assert_eq!(none.items, vec![Record::Vertex { vs: free }]);
        assert_eq!(none.left_out.needs_layouts, 3);
        let nvidia = plan_d3d11(&groups, blob, None, &mut unlimited(&go)).unwrap();
        assert_eq!(nvidia.items.len(), 4, "NVIDIA plans every vertex shader alone, as it always did");
        assert!(nvidia.items.iter().all(|item| matches!(item, Record::Vertex { .. })));
        assert!(fits(&lit_full, &Container::parse(blob(&lit).unwrap()).unwrap().inputs()));
        assert_eq!((number_kind(30), number_kind(32), number_kind(28), number_kind(41)), (1, 2, 3, 3));
    }

    #[test]
    fn layouts_that_build_the_same_amd_vertex_shader_are_drawn_once_and_sixteen_at_most_each() {
        let pos = ("SV_Position", 1, 0, 0xf);
        let vs = container(1, &[("POSITION", 0, 0, 0x707), ("TEXCOORD", 0, 1, 0x3), ("NORMAL", 0, 2, 0x707)], &[pos]);
        let key = key_of(&vs);
        let blob = |k: &Key| (*k == key).then_some(vs.as_slice());
        let go = AtomicBool::new(false);
        let plan = |recorded: Vec<Layout11>| {
            plan_d3d11(&[vec![key]], blob, Some(&recorded), &mut unlimited(&go)).unwrap()
        };
        let own = |layouts: &[&Vec<InputElement>]| {
            plan(layouts.iter().map(|input| Layout11 { vs: key, input: input.to_vec() }).collect()).items
        };
        let at = |name: &str, format: u32, offset: u32| InputElement { offset, ..element(name, 0, format) };
        let base = vec![element("POSITION", 0, 6), element("NORMAL", 0, 6), element("TEXCOORD", 0, 16)];
        let half = vec![element("POSITION", 0, 6), element("NORMAL", 0, 6), element("TEXCOORD", 0, 34)];
        let laid = |input: &Vec<InputElement>| Record::Layout11(Box::new(Layout11 { vs: key, input: input.clone() }));
        assert_eq!(own(&[&base, &half]), vec![laid(&base)], "only an input the shader never reads differs");
        let placed = vec![at("POSITION", 6, 0), at("NORMAL", 6, 12), at("TEXCOORD", 16, 24)];
        let reordered = vec![at("TEXCOORD", 16, 24), at("NORMAL", 6, 12), at("POSITION", 6, 0)];
        assert_eq!(own(&[&placed, &reordered]).len(), 1, "the same places in another order");
        let shifted = vec![element("TEXCOORD", 0, 16), element("POSITION", 0, 6), element("NORMAL", 0, 6)];
        assert_eq!(own(&[&base, &shifted]).len(), 2, "an unread element before them moves the ones that follow it");
        let anchored = vec![element("TEXCOORD", 0, 16), at("POSITION", 6, 0), element("NORMAL", 0, 6)];
        assert_eq!(own(&[&base, &anchored]).len(), 1, "unless the next one has an offset of its own");
        let slotted = vec![element("POSITION", 0, 6), InputElement { slot: 1, ..element("NORMAL", 0, 6) }];
        assert_eq!(own(&[&base, &slotted]).len(), 2, "another slot");
        let stepped = vec![element("POSITION", 0, 6), InputElement { class: 1, step: 1, ..element("NORMAL", 0, 6) }];
        assert_eq!(own(&[&base, &stepped]).len(), 2, "per-instance data");
        let lacking = vec![element("POSITION", 0, 6), element("TEXCOORD", 0, 16)];
        let lacking_half = vec![element("POSITION", 0, 6), element("TEXCOORD", 0, 34)];
        assert_eq!(own(&[&lacking, &lacking_half]).len(), 2, "one missing a read input is never taken for another");

        let many: Vec<Vec<InputElement>> =
            (0..20).map(|n| vec![at("POSITION", 6, 0), at("NORMAL", 6, 12 + 4 * n), at("TEXCOORD", 16, 200)]).collect();
        let kept = own(&many.iter().collect::<Vec<_>>());
        assert_eq!(kept, many[..OWN_LAYOUTS].iter().map(laid).collect::<Vec<_>>(), "the first 16 the game made");

        let other = |n: u8, input: &Vec<InputElement>| Layout11 { vs: [70 + n; 20], input: input.clone() };
        let projected = plan(vec![other(0, &base), other(1, &half), other(2, &shifted)]).items;
        assert_eq!(projected.len(), 2, "made-up pairings are drawn once per vertex shader the driver would build");
        assert!(projected.iter().all(|item| matches!(item, Record::Layout11(layout) if layout.vs == key)));
    }

    #[test]
    fn a_capped_plan_charges_a_ray_tracing_state_object_as_six_pipelines_and_counts_in_the_games_own_item_size() {
        use peebify_helpers::shaders::d3d12::{state, ComputePso, StateObject, Subobject};
        let dir = std::env::temp_dir().join(format!("peebify-shader-plan-weight-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (root, dxil) = ([9u8; 20], [5u8; 20]);
        let pso =
            |cs: u8| Record::Compute12(ComputePso { root_signature: root, shader: [cs; 20], node_mask: 0, flags: 0 });
        let object = Record::State12(Box::new(StateObject {
            kind: state::RAYTRACING_PIPELINE,
            grows: None,
            subobjects: vec![Subobject::GlobalRoot(root), Subobject::Library { dxil, exports: Vec::new() }],
        }));
        let blob = |key: Key, bytes: &[u8]| pack::encode(&Record::Blob { key, bytes });
        let blobs = [blob(root, b"root"), blob([1; 20], b"one"), blob([2; 20], b"two"), blob(dxil, b"lib")];
        let items = [pack::encode(&pso(1)), pack::encode(&object), pack::encode(&pso(2))];
        std::fs::write(
            dir.join(RECORDING_FILE),
            [vec![pack::header()], blobs.to_vec(), items.to_vec()].concat().concat(),
        )
        .unwrap();

        let library = Library::load_for_plan(&dir, false, true);
        let go = AtomicBool::new(false);
        let planned = |cap: usize| library.plan_d3d12(Some(cap), true, &mut unlimited(&go)).unwrap();
        assert_eq!(planned(8).items.len(), 3, "one, six and one fit in eight");
        let tight = planned(7);
        assert_eq!((tight.items, tight.left_out.over_cache), (vec![pso(1), object.clone()], 1), "no room for the last");
        let small = planned(6);
        assert_eq!(small.items, vec![pso(1), pso(2)], "the state object alone would fill it, the pipelines still fit");
        assert_eq!(small.left_out.over_cache, 1);
        assert_eq!(charge(&object), STATE_OBJECT_ITEMS);
        assert_eq!(charge(&pso(1)), 1);

        let amd = gpu::caps(Vendor::Amd);
        assert_eq!(sized_caps(&dir, amd), amd, "an unknown game without a measure counts the vendor's bytes an item");
        update_state(&dir, |state| state.bytes_per_item = Some(50_000)).unwrap();
        assert_eq!(sized_caps(&dir, amd).cache_bytes_per_item, 50_000, "what this game's compiles measured");
        assert_eq!(sized_caps(&dir, amd).plan_cap(), Some(343_597), "so fewer items fit AMD's 16 GiB");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_capped_direct3d_12_plan_keeps_the_recorded_pipelines_first_and_counts_the_rest_over_the_cache() {
        use peebify_helpers::shaders::d3d12::ComputePso;
        let dir = std::env::temp_dir().join(format!("peebify-shader-plan-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pso = |cs: u8| {
            Record::Compute12(ComputePso { root_signature: [9; 20], shader: [cs; 20], node_mask: 0, flags: 0 })
        };
        let blob = |key: u8, bytes: &[u8]| pack::encode(&Record::Blob { key: [key; 20], bytes });
        let (one, two) = (pack::encode(&pso(1)), pack::encode(&pso(2)));
        let own = [pack::header(), blob(9, b"root"), blob(1, b"one"), blob(2, b"two"), one, two];
        std::fs::write(dir.join(RECORDING_FILE), own.concat()).unwrap();
        let shared = [pack::header(), blob(9, b"root"), blob(3, b"three"), pack::encode(&pso(3))];
        std::fs::write(dir.join(SHARED_FILE), shared.concat()).unwrap();

        let library = Library::load_for_plan(&dir, false, true);
        let go = AtomicBool::new(false);
        let capped = library.plan_d3d12(Some(2), true, &mut unlimited(&go)).unwrap();
        assert_eq!(capped.items, vec![pso(1), pso(2)], "the recording's pipelines come first");
        assert_eq!((capped.left_out, capped.left_out.total()), (LeftOut { over_cache: 1, ..LeftOut::default() }, 1));
        let whole = library.plan_d3d12(None, true, &mut unlimited(&go)).unwrap();
        assert_eq!(whole.items, vec![pso(1), pso(2), pso(3)], "no cap keeps every pipeline");
        let (amd, _) = library.plan("dx12", gpu::caps(Vendor::Amd), true, &mut unlimited(&go)).unwrap();
        assert_eq!((amd.items.len(), amd.left_out.over_cache), (3, 0), "far below what AMD's cache holds");
        let intel = gpu::caps(Vendor::Intel);
        let (per_game, _) = library.plan("dx12", intel, true, &mut unlimited(&go)).unwrap();
        assert_eq!(per_game.items, vec![pso(1), pso(2), pso(3)], "far below what Intel keeps for one game");
        let small = Caps { cache_bytes_per_item: 256 << 20, ..intel };
        let (capped, _) = library.plan("dx12", small, true, &mut unlimited(&go)).unwrap();
        assert_eq!((capped.items, capped.left_out.over_cache), (vec![pso(1), pso(2)], 1), "its 512 MiB is the budget");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ray_tracing_state_objects_and_the_libraries_only_they_use_are_left_out_while_compiling_them_is_off() {
        use peebify_helpers::shaders::d3d12::{state, ComputePso, StateObject, Subobject};
        let dir = std::env::temp_dir().join(format!("peebify-shader-plan-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (root, cs, dxil) = ([9u8; 20], [1u8; 20], [5u8; 20]);
        let compute = Record::Compute12(ComputePso { root_signature: root, shader: cs, node_mask: 0, flags: 0 });
        let object = Record::State12(Box::new(StateObject {
            kind: state::RAYTRACING_PIPELINE,
            grows: None,
            subobjects: vec![Subobject::GlobalRoot(root), Subobject::Library { dxil, exports: Vec::new() }],
        }));
        let blob = |key: Key, bytes: &[u8]| pack::encode(&Record::Blob { key, bytes });
        let own =
            [pack::header(), blob(root, b"root"), blob(cs, b"compute"), blob(dxil, b"lib"), pack::encode(&compute)];
        std::fs::write(dir.join(RECORDING_FILE), own.concat()).unwrap();
        std::fs::write(dir.join(SHARED_FILE), [pack::header(), pack::encode(&object)].concat()).unwrap();

        let library = Library::load_for_plan(&dir, false, true);
        let (go, nvidia) = (AtomicBool::new(false), gpu::caps(Vendor::Nvidia));
        let (on, _) = library.plan("dx12", nvidia, true, &mut unlimited(&go)).unwrap();
        assert_eq!(on.items, vec![compute.clone(), object]);
        let (off, _) = library.plan("dx12", nvidia, false, &mut unlimited(&go)).unwrap();
        assert_eq!(off.items, vec![compute.clone()], "no ray tracing item");
        assert_eq!(off.left_out.total(), 0, "and none counted as missing");
        let out = dir.join("warm.pack");
        write_pack(&out, &off.items, &library).unwrap();
        let bytes = std::fs::read(&out).unwrap();
        let blobs: Vec<Key> = pack::parse(&bytes)
            .unwrap()
            .iter()
            .filter_map(|record| if let Record::Blob { key, .. } = record { Some(*key) } else { None })
            .collect();
        assert_eq!(blobs, vec![root, cs], "the library only the state object uses stays out of the warm pack");
        let with_rt = stamp_now(&dir, "dx12", Vendor::Nvidia, true);
        assert_ne!(
            with_rt,
            stamp_now(&dir, "dx12", Vendor::Nvidia, false),
            "turning it off or on makes the plan again"
        );
        let dx11 = stamp_now(&dir, "dx11", Vendor::Nvidia, true);
        assert_eq!(dx11, stamp_now(&dir, "dx11", Vendor::Nvidia, false), "DirectX 11 has nothing to leave out");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_recording_adds_its_shaders_to_the_plan_and_survives_a_cut_tail() {
        let pos = ("SV_Position", 1, 0, 0xf);
        let vs = container(1, &[("POSITION", 0, 0, 0x7)], &[pos, ("TEXCOORD", 0, 1, 0x3)]);
        let ps = container(0, &[pos, ("TEXCOORD", 0, 1, 0x3)], &[("SV_Target", 0, 0, 0xf)]);
        let (vk, pk) = (key_of(&vs), key_of(&ps));

        let dir = std::env::temp_dir().join(format!("peebify-shader-recording-{}", std::process::id()));
        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        assert!(!Library::has_recorded_shaders(&dir, true));

        let mut file = pack::header();
        file.extend(pack::encode(&Record::Blob { key: vk, bytes: &vs }));
        file.extend(pack::encode(&Record::Blob { key: pk, bytes: &ps }));
        file.extend(pack::encode(&Record::Blob { key: [9; 20], bytes: &ps }));
        file.truncate(file.len() - 10);
        std::fs::write(dir.join(RECORDING_FILE), &file).unwrap();
        assert!(Library::has_recorded_shaders(&dir, true));
        assert_eq!(Library::pack_shaders(&dir, RECORDING_FILE), 2);

        let mut library = Library::load(&dir, true);
        let report = library.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
        assert_eq!((report.files, report.containers, report.blobs_changed, report.index_changed), (0, 0, false, false));
        let plan = library.plan_d3d11(None, &mut unlimited(&AtomicBool::new(false))).unwrap();
        assert_eq!(plan.items, vec![Record::Pixel { vs: vk, ps: pk }]);
        assert_eq!(library.blob(&vk), Some(&vs[..]));

        let fed = Record::Pixel { vs: NONE, ps: pk };
        let written = write_pack(&dir.join("warm.pack"), &[fed.clone()], &library).unwrap();
        assert_eq!(written, vec![item_key(&fed)], "a pixel shader the warm feeds itself needs no vertex shader blob");
        let records = pack::parse(&std::fs::read(dir.join("warm.pack")).unwrap()).unwrap().len();
        assert_eq!(records, 2, "the pixel shader and the item");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn directx_12_pipelines_are_planned_only_when_everything_they_name_was_recorded() {
        use peebify_helpers::shaders::d3d12::{self, ComputePso, GraphicsPso};

        let (root, vs, ps, cs, lost) = ([1u8; 20], [2u8; 20], [3u8; 20], [4u8; 20], [9u8; 20]);
        let pso = |ps_key: Key| GraphicsPso {
            root_signature: root,
            shaders: [vs, ps_key, d3d12::NONE, d3d12::NONE, d3d12::NONE],
            blend: d3d12::default_blend(),
            sample_mask: u32::MAX,
            rasterizer: d3d12::default_rasterizer(),
            depth_stencil: d3d12::default_depth_stencil(),
            input: Vec::new(),
            ib_strip_cut: 0,
            topology: 3,
            num_render_targets: 1,
            rtv_formats: [28, 0, 0, 0, 0, 0, 0, 0],
            dsv_format: 0,
            sample_count: 1,
            sample_quality: 0,
            node_mask: 0,
            flags: 0,
        };
        let complete = Record::Graphics12(Box::new(pso(ps)));
        let missing_shader = Record::Graphics12(Box::new(pso(lost)));
        let compute = Record::Compute12(ComputePso { root_signature: root, shader: cs, node_mask: 0, flags: 0 });

        let dir = std::env::temp_dir().join(format!("peebify-shader-dx12-{}", std::process::id()));
        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let mut file = pack::header();
        for (key, bytes) in [(root, &b"root-signature"[..]), (vs, b"vertex"), (ps, b"pixel"), (cs, b"compute")] {
            file.extend(pack::encode(&Record::Blob { key, bytes }));
        }
        for item in [&complete, &complete, &missing_shader, &compute] {
            file.extend(pack::encode(item));
        }
        std::fs::write(dir.join(RECORDING_FILE), &file).unwrap();

        let mut library = Library::load(&dir, true);
        library.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
        let go = AtomicBool::new(false);
        let mut budget = unlimited(&go);
        let plan = library.plan_d3d12(None, true, &mut budget).unwrap();
        assert_eq!((budget.ticks, library.pipelines().len()), (3, 3), "a step for every recorded pipeline");
        let stop = AtomicBool::new(true);
        assert_eq!(library.plan_d3d12(None, true, &mut unlimited(&stop)).err(), Some(PlanStop::Cancelled));
        assert_eq!(
            plan.items,
            vec![complete.clone(), compute.clone()],
            "repeats and incomplete pipelines are left out"
        );
        assert_eq!(plan.left_out, LeftOut { incomplete: 1, ..LeftOut::default() });

        let out = dir.join("warm.pack");
        let written = write_pack(&out, &plan.items, &library).unwrap();
        assert_eq!(written, vec![item_key(&complete), item_key(&compute)]);
        let bytes = std::fs::read(&out).unwrap();
        let (mut whole, mut seen) = (pack::header(), HashSet::new());
        for item in &plan.items {
            for key in item.keys().into_iter().filter(|key| seen.insert(*key)) {
                whole.extend(pack::encode(&Record::Blob { key, bytes: library.blob(&key).unwrap() }));
            }
            whole.extend(pack::encode(item));
        }
        assert_eq!(bytes, whole, "streamed, the pack is byte for byte the one built in memory");
        let records = pack::parse(&bytes).unwrap();
        assert_eq!(records.iter().filter(|r| matches!(r, Record::Blob { .. })).count(), 4);
        assert_eq!(records.iter().filter(|r| r.is_item()).count(), 2);

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn dxil_binding(space: u32) -> Vec<u8> {
        let words = |values: &[u32]| values.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        let psv = words(&[8, 0, 0, 1, 16, 4, space, 0, 0]);
        let mut out = b"DXBC".to_vec();
        out.extend([0u8; 16]);
        out.extend(words(&[1, (32 + 4 + 8 + psv.len()) as u32, 1, 36]));
        out.extend(b"PSV0");
        out.extend(words(&[psv.len() as u32]));
        out.extend(psv);
        out
    }

    #[test]
    fn a_directx_12_pipeline_whose_shader_binds_amds_intrinsics_space_is_left_out() {
        use peebify_helpers::shaders::d3d12::ComputePso;

        let (root, plain, fsr) = ([1u8; 20], [2u8; 20], [3u8; 20]);
        let compute =
            |cs: Key| Record::Compute12(ComputePso { root_signature: root, shader: cs, node_mask: 0, flags: 0 });
        let dir = std::env::temp_dir().join(format!("peebify-shader-intrinsics-{}", std::process::id()));
        let data = dir.join("data");
        std::fs::create_dir_all(&data).unwrap();
        let mut file = pack::header();
        let (other, intrinsics) = (dxil_binding(1), dxil_binding(dxbc::AMD_INTRINSICS_SPACE));
        for (key, bytes) in [(root, &b"root-signature"[..]), (plain, &other[..]), (fsr, &intrinsics[..])] {
            file.extend(pack::encode(&Record::Blob { key, bytes }));
        }
        for item in [&compute(plain), &compute(fsr)] {
            file.extend(pack::encode(item));
        }
        std::fs::write(dir.join(RECORDING_FILE), &file).unwrap();

        let mut library = Library::load(&dir, true);
        library.refresh(&data, &AtomicBool::new(false), |_, _| {}).unwrap();
        let go = AtomicBool::new(false);
        let plan = library.plan_d3d12(None, true, &mut unlimited(&go)).unwrap();
        assert_eq!(plan.items, vec![compute(plain)], "on every card, as it is only refused off AMD");
        assert_eq!((plan.left_out, plan.left_out.total()), (LeftOut { intrinsics: 1, ..LeftOut::default() }, 1));
        assert!(plan.left_out.describe().contains("1 using AMD shader intrinsics"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plans_stamp_names_the_planner_api_vendor_and_every_file_it_was_made_from() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-stamp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let first = stamp_now(&dir, "dx11", Vendor::Nvidia, true);
        assert_eq!(first, format!("{PLANNER_VERSION}|dx11|nvidia||||"), "a new planner makes every plan stale");
        assert_ne!(first, stamp_now(&dir, "dx12", Vendor::Nvidia, true));
        assert_ne!(first, stamp_now(&dir, "dx11", Vendor::Amd, true));
        let mut seen = vec![first];
        for name in [LIBRARY_FILE, INDEX_FILE, RECORDING_FILE, SHARED_FILE] {
            std::fs::write(dir.join(name), b"one").unwrap();
            let stamp = stamp_now(&dir, "dx11", Vendor::Nvidia, true);
            assert!(!seen.contains(&stamp), "{name}");
            seen.push(stamp);
        }
        std::fs::write(dir.join(SHARED_FILE), b"longer").unwrap();
        assert!(!seen.contains(&stamp_now(&dir, "dx11", Vendor::Nvidia, true)), "a pack's size");
        let packs = pack_stamps(&dir);
        std::fs::write(dir.join(RECORDING_FILE), b"grew while it was read").unwrap();
        let kept = plan_stamp(&dir, "dx11", Vendor::Nvidia, true, &packs);
        assert_ne!(kept, stamp_now(&dir, "dx11", Vendor::Nvidia, true), "a pack that grew while read leaves it behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_recorded_game_is_planned_again_from_its_packs_without_a_shared_pipeline_that_lacks_a_shader() {
        use peebify_helpers::shaders::d3d12::ComputePso;
        use crate::backend::shaders::status::target_identity;
        use crate::backend::shaders::verdict::key_counts;

        let dir = std::env::temp_dir().join(format!("peebify-shader-replan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (root, cs, lost) = ([1u8; 20], [2u8; 20], [9u8; 20]);
        let compute = |shader| Record::Compute12(ComputePso { root_signature: root, shader, node_mask: 0, flags: 0 });
        let mut recording = pack::header();
        recording.extend(pack::encode(&Record::Blob { key: root, bytes: b"root-signature" }));
        recording.extend(pack::encode(&Record::Blob { key: cs, bytes: b"compute" }));
        recording.extend(pack::encode(&compute(cs)));
        std::fs::write(dir.join(RECORDING_FILE), &recording).unwrap();
        std::fs::write(dir.join(SHARED_FILE), [pack::header(), pack::encode(&compute(lost))].concat()).unwrap();

        let identity = target_identity("d", "Game.exe", "dx12");
        let to = PlanTarget { dir: &dir, api: "dx12", identity: &identity, vendor: Vendor::Nvidia, ray_tracing: true };
        assert_eq!(replan(&to, false, true, &|| false), Ok(Replan::Later), "it gives up when a launch waits");
        let calls = std::cell::Cell::new(0);
        let until_planned = || {
            calls.set(calls.get() + 1);
            calls.get() <= 2
        };
        assert_eq!(replan(&to, false, true, &until_planned), Ok(Replan::Later), "and when one starts while it plans");
        assert!(!dir.join(PLAN_FILE).exists());
        assert_eq!(
            replan(&to, true, true, &|| true),
            Ok(Replan::Unread),
            "a game read from its files waits for its notes"
        );
        let reader = crate::backend::shaders::unity::READER_VERSION + 1;
        let other_reader = format!(r#"{{"version":1,"reader":{reader},"files":{{}}}}"#);
        std::fs::write(dir.join(INDEX_FILE), other_reader).unwrap();
        assert_eq!(replan(&to, true, true, &|| true), Ok(Replan::Unread), "notes another reader wrote");
        std::fs::remove_file(dir.join(INDEX_FILE)).unwrap();
        assert!(!dir.join(PLAN_FILE).exists() && load_state(&dir).plan_stamp.is_empty(), "nothing was written");
        let made = replan(&to, false, true, &|| true);
        assert_eq!(made, Ok(Replan::Made(1, LeftOut { incomplete: 1, ..LeftOut::default() })));
        let state = load_state(&dir);
        assert_eq!((state.plan_stamp.clone(), state.left_out), (stamp_now(&dir, "dx12", Vendor::Nvidia, true), 1));
        let counts = key_counts(&dir, &state, &identity, gpu::caps(Vendor::Nvidia), false);
        assert_eq!((counts.items, counts.pending), (1, 1), "the incomplete shared one is neither planned nor pending");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_a_newer_peebify_adds_to_a_compiled_games_plan_is_noted_until_other_growth_or_nothing_is_left() {
        use peebify_helpers::shaders::d3d12::ComputePso;
        use crate::backend::shaders::status::{save_state, target_identity, ScanRecord};

        let dir = std::env::temp_dir().join(format!("peebify-shader-more-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let root = [1u8; 20];
        let pso = |n: u8| ComputePso { root_signature: root, shader: [n; 20], node_mask: 0, flags: 0 };
        let compute = |n: u8| Record::Compute12(pso(n));
        let record = |shaders: &[u8]| {
            let mut recording = pack::header();
            recording.extend(pack::encode(&Record::Blob { key: root, bytes: b"root-signature" }));
            for n in shaders {
                recording.extend(pack::encode(&Record::Blob { key: [*n; 20], bytes: &[*n; 8] }));
                recording.extend(pack::encode(&compute(*n)));
            }
            std::fs::write(dir.join(RECORDING_FILE), recording).unwrap();
        };
        let identity = target_identity("d", "Game.exe", "dx12");
        let to = PlanTarget { dir: &dir, api: "dx12", identity: &identity, vendor: Vendor::Nvidia, ray_tracing: true };
        let made = |state: &GameState| {
            save_state(&dir, state).unwrap();
            assert!(matches!(replan(&to, false, true, &|| true), Ok(Replan::Made(..))));
            load_state(&dir)
        };
        let compiled = |shaders: &[u8]| {
            let items: HashSet<Key> = shaders.iter().map(|n| item_key(&compute(*n))).collect();
            save_warmed(&dir.join(WARMED_FILE), &identity, &items, &HashSet::new(), &HashSet::new()).unwrap();
        };
        let older = |state: &GameState| {
            format!("{}|{}", PLANNER_VERSION + 1, state.plan_stamp.split_once('|').unwrap().1)
        };

        record(&[2]);
        let first = made(&GameState::default());
        compiled(&[2]);
        let done = GameState { complete_ms: Some(5), ..first.clone() };
        record(&[2, 3]);
        let never = made(&GameState { complete_ms: None, plan_stamp: older(&first), ..first.clone() });
        assert!(!never.planned_more, "only a compiled game");
        record(&[2]);
        made(&done);
        record(&[2, 3]);
        let grown = made(&GameState { plan_stamp: older(&done), ..done.clone() });
        assert!(grown.planned_more, "an older planner's plan grew");
        assert!(made(&grown).planned_more, "made again with nothing new, it stays");
        record(&[2, 3, 4]);
        assert!(!made(&grown).planned_more, "growth from a new recording");
        let noted = GameState { planned_more: true, ..load_state(&dir) };
        compiled(&[2, 3, 4]);
        assert!(!made(&noted).planned_more, "nothing left to compile");

        compiled(&[2]);
        let print = |reader: u32, version: &str| format!("r{reader}|{version}|3:1|globalgamemanagers=9:1|ab");
        let reader = crate::backend::shaders::unity::READER_VERSION;
        let scanned = |was: String, now: String| {
            let read = |fingerprint: String| Some(ScanRecord { fingerprint, ..ScanRecord::default() });
            record(&[2]);
            made(&GameState { scan: read(was), ..done.clone() });
            record(&[2, 3]);
            let library = Library::load_for_plan(&dir, false, true);
            let never = AtomicBool::new(false);
            let finish = |state: &mut GameState| state.scan = read(now);
            save_plan(&library, &to, &pack_stamps(&dir), PlanBudget::new(&never), finish).unwrap().unwrap();
            load_state(&dir).planned_more
        };
        assert!(scanned(print(reader + 1, "2.6"), print(reader, "2.6")), "the same build read by an older reader");
        assert!(!scanned(print(reader + 1, "2.6"), print(reader, "2.7")), "a game update");
        assert!(!scanned(print(reader, "2.6"), print(reader, "2.6")), "the same reader");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn linked_pair(name: &str) -> (Vec<u8>, Vec<u8>) {
        let pos = ("SV_Position", 1, 0, 0xf);
        let vs = container(1, &[("POSITION", 0, 0, 0x7)], &[pos, (name, 0, 1, 0x3)]);
        let ps = container(0, &[pos, (name, 0, 1, 0x3)], &[("SV_Target", 0, 0, 0xf)]);
        (vs, ps)
    }

    #[test]
    fn a_plan_stops_at_stop_on_its_clock_or_past_its_memory_and_a_stop_maps_to_its_outcome() {
        let (go, stop) = (AtomicBool::new(false), AtomicBool::new(true));
        assert_eq!(PlanBudget::with(&stop, PLAN_TIME, u64::MAX).tick(), Err(PlanStop::Cancelled));
        let mut timed = PlanBudget::with(&go, Duration::ZERO, u64::MAX);
        for _ in 1..CLOCK_EVERY {
            assert_eq!(timed.tick(), Ok(()));
        }
        assert_eq!(timed.tick(), Err(PlanStop::Time), "the clock is read every 256th step");
        let launching = || false;
        let mut yielding = PlanBudget::with(&go, PLAN_TIME, u64::MAX).yielding(&launching);
        for _ in 1..CLOCK_EVERY {
            assert_eq!(yielding.tick(), Ok(()));
        }
        assert_eq!(yielding.tick(), Err(PlanStop::Cancelled), "a waiting launch is looked for with the clock");
        assert_eq!(PlanBudget::with(&go, PLAN_TIME, 1).charge(2), Err(PlanStop::Memory));
        assert!((MIN_PLAN_BYTES..=MAX_PLAN_BYTES).contains(&PlanBudget::new(&go).bytes));

        let (vs, ps) = linked_pair("TEXCOORD");
        let blobs: HashMap<Key, Vec<u8>> = [(key_of(&vs), vs), (key_of(&ps), ps)].into_iter().collect();
        let groups = vec![blobs.keys().copied().collect::<Vec<Key>>()];
        let blob = |k: &Key| blobs.get(k).map(Vec::as_slice);
        let small = plan_d3d11(&groups, blob, None, &mut PlanBudget::with(&go, PLAN_TIME, 1));
        assert_eq!(small.err(), Some(PlanStop::Memory));
        let stopped_first = plan_d3d11(&groups, blob, None, &mut PlanBudget::with(&stop, PLAN_TIME, u64::MAX));
        assert_eq!(stopped_first.err(), Some(PlanStop::Cancelled), "before any item");

        assert!(matches!(stopped(PlanStop::Cancelled), Outcome::Stopped));
        assert!(matches!(stopped(PlanStop::Time), Outcome::Failed(f) if f.code.as_str() == "planTime"));
        assert!(matches!(stopped(PlanStop::Memory), Outcome::Failed(f) if f.code.as_str() == "planMemory"));
    }

    #[test]
    fn an_intel_direct3d_11_plan_stays_within_the_games_cache_share_and_counts_the_rest_over_the_cache() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-plan-dx11-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (vs, ps) = linked_pair("TEXCOORD");
        let cs = container(5, &[], &[]);
        let (vk, pk, ck) = (key_of(&vs), key_of(&ps), key_of(&cs));
        let mut recording = pack::header();
        for (key, bytes) in [(vk, &vs), (pk, &ps), (ck, &cs)] {
            recording.extend(pack::encode(&Record::Blob { key, bytes }));
        }
        std::fs::write(dir.join(RECORDING_FILE), recording).unwrap();

        let go = AtomicBool::new(false);
        let library = Library::load_for_plan(&dir, true, true);
        let intel = gpu::caps(Vendor::Intel);
        let (whole, _) = library.plan("dx11", intel, true, &mut unlimited(&go)).unwrap();
        assert_eq!((whole.items.len(), whole.left_out.over_cache), (2, 0), "far below what Intel keeps for one game");
        let small = Caps { cache_bytes_per_item: 256 << 20, ..intel };
        let (capped, _) = library.plan("dx11", small, true, &mut unlimited(&go)).unwrap();
        assert_eq!((capped.items, capped.left_out.over_cache), (whole.items.clone(), 0), "exactly at the cap");
        let tiny = Caps { cache_bytes_per_item: 512 << 20, ..intel };
        let (capped, _) = library.plan("dx11", tiny, true, &mut unlimited(&go)).unwrap();
        assert_eq!(
            (capped.items, capped.left_out.over_cache),
            (whole.items[..1].to_vec(), 1),
            "its 512 MiB is the budget"
        );
        let amd = Caps { cache_bytes_per_item: 512 << 20, ..gpu::caps(Vendor::Amd) };
        let (uncapped, _) = library.plan("dx11", amd, true, &mut unlimited(&go)).unwrap();
        assert_eq!(uncapped.left_out.over_cache, 0, "AMD's Direct3D 11 folder has no cap");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_plan_past_its_memory_falls_back_to_the_recorded_shaders_and_without_any_keeps_its_stop() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-plan-limit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let ((vf, pf), (vr, pr)) = (linked_pair("TEXCOORD"), linked_pair("COLOR"));
        let cs = container(5, &[], &[]);
        let (vfk, pfk, csk, vrk, prk) = (key_of(&vf), key_of(&pf), key_of(&cs), key_of(&vr), key_of(&pr));
        let mut stored = pack::header();
        for (key, bytes) in [(vfk, &vf), (pfk, &pf), (csk, &cs)] {
            stored.extend(pack::encode(&Record::Blob { key, bytes }));
        }
        std::fs::write(dir.join(LIBRARY_FILE), stored).unwrap();
        let (vfh, pfh, csh) = (hex::encode(vfk), hex::encode(pfk), hex::encode(csk));
        let index = format!(
            r#"{{"version":1,"reader":{},"files":{{"level0":{{"size":1,"mtime":1,"state":"shaders","groups":[["{vfh}","{pfh}","{csh}"]]}}}}}}"#,
            crate::backend::shaders::unity::READER_VERSION
        );
        std::fs::write(dir.join(INDEX_FILE), index).unwrap();
        let mut recording = pack::header();
        recording.extend(pack::encode(&Record::Blob { key: vrk, bytes: &vr }));
        recording.extend(pack::encode(&Record::Blob { key: prk, bytes: &pr }));
        std::fs::write(dir.join(RECORDING_FILE), recording).unwrap();

        let go = AtomicBool::new(false);
        let library = Library::load_for_plan(&dir, true, true);
        let mut whole = unlimited(&go);
        let (plan, recorded_only) = library.plan("dx11", gpu::caps(Vendor::Nvidia), true, &mut whole).unwrap();
        assert_eq!((plan.items.len(), recorded_only), (3, false), "nothing changes within the limit");
        let mut alone = unlimited(&go);
        plan_d3d11(&library.recorded_groups(), |k| library.blob(k), None, &mut alone).unwrap();
        assert!(alone.used < whole.used);

        let mut tight = PlanBudget::with(&go, PLAN_TIME, alone.used);
        let (plan, recorded_only) = library.plan("dx11", gpu::caps(Vendor::Nvidia), true, &mut tight).unwrap();
        assert_eq!(plan.items, vec![Record::Pixel { vs: vrk, ps: prk }]);
        assert!(recorded_only);

        std::fs::remove_file(dir.join(RECORDING_FILE)).unwrap();
        let unrecorded = Library::load_for_plan(&dir, true, true);
        let mut tight = PlanBudget::with(&go, PLAN_TIME, alone.used);
        assert_eq!(unrecorded.plan("dx11", gpu::caps(Vendor::Nvidia), true, &mut tight).err(), Some(PlanStop::Memory));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn graphics(vs: Key, topology: u32) -> Record<'static> {
        use peebify_helpers::shaders::d3d12 as d12;
        Record::Graphics12(Box::new(d12::GraphicsPso {
            root_signature: [1; 20],
            shaders: [vs, [2; 20], d12::NONE, d12::NONE, d12::NONE],
            blend: d12::default_blend(),
            sample_mask: u32::MAX,
            rasterizer: d12::default_rasterizer(),
            depth_stencil: d12::default_depth_stencil(),
            input: Vec::new(),
            ib_strip_cut: 0,
            topology,
            num_render_targets: 1,
            rtv_formats: [28, 0, 0, 0, 0, 0, 0, 0],
            dsv_format: 0,
            sample_count: 1,
            sample_quality: 0,
            node_mask: 0,
            flags: 0,
        }))
    }

    fn unit_map(items: &[Record<'static>], keys: &[Key], vendor: Vendor) -> HashMap<Key, Vec<Key>> {
        items.iter().zip(keys).filter_map(|(it, k)| item_units(it, gpu::caps(vendor)).map(|u| (*k, u))).collect()
    }

    #[test]
    fn a_scanned_pair_whose_shaders_are_both_compiled_is_not_pending_on_nvidia_or_intel() {
        use crate::backend::shaders::status::target_identity;
        use crate::backend::shaders::verdict::key_counts;
        let dir = std::env::temp_dir().join(format!("peebify-scan-cover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let items = vec![Record::Pixel { vs: [7; 20], ps: [8; 20] }, Record::Pixel { vs: [7; 20], ps: [9; 20] }];
        let (identity, state) = (target_identity("d", "Game.exe", "dx11"), GameState::default());
        let warmed_path = dir.join(WARMED_FILE);
        let units: HashSet<Key> = [[7; 20], [8; 20]].into_iter().collect();
        for (vendor, pending) in [(Vendor::Nvidia, 1), (Vendor::Amd, 2), (Vendor::Intel, 1)] {
            save_warmed(&warmed_path, &identity, &HashSet::new(), &units, &HashSet::new()).unwrap();
            let (keys, map) = planned_units(&items, gpu::caps(vendor));
            save_keys(&dir.join(PLAN_FILE), &identity, &keys.iter().copied().collect()).unwrap();
            cover_planned(&warmed_path, &identity, &state, &map, gpu::caps(vendor)).unwrap();
            assert_eq!(key_counts(&dir, &state, &identity, gpu::caps(vendor), false).pending, pending, "{vendor:?}");
        }
        save_warmed(&warmed_path, "other|Game.exe|dx11", &HashSet::new(), &units, &HashSet::new()).unwrap();
        let nvidia = gpu::caps(Vendor::Nvidia);
        cover_planned(&warmed_path, &identity, &state, &planned_units(&items, nvidia).1, nvidia).unwrap();
        assert!(load_warmed(&warmed_path, &state).unwrap().items.is_empty(), "units of another driver cover nothing");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_compile_keeps_only_the_compiled_items_its_plan_still_has() {
        let mut warmed: HashSet<Key> = [[1; 20], [2; 20], [3; 20]].into_iter().collect();
        assert_eq!(trim_to_plan(&mut warmed, &[[2; 20], [3; 20], [4; 20]]), 1);
        assert_eq!(warmed, [[2; 20], [3; 20]].into_iter().collect());
        assert_eq!(trim_to_plan(&mut warmed, &[[3; 20], [2; 20]]), 0, "nothing more to drop");
        assert_eq!(trim_to_plan(&mut warmed, &[]), 2);
        assert!(warmed.is_empty());
    }

    #[test]
    fn a_covered_or_duplicate_item_leaves_the_pack_and_the_first_contributor_stays() {
        let a = graphics([10; 20], 3);
        let variant = graphics([10; 20], 1);
        let b = graphics([11; 20], 3);
        let items = vec![a.clone(), variant.clone(), b.clone()];
        let item_keys: Vec<Key> = items.iter().map(item_key).collect();
        let map = unit_map(&items, &item_keys, Vendor::Nvidia);

        let mut warmed = HashSet::new();
        let out = to_compile_covered(items.clone(), &item_keys, &mut warmed, |_| false, &HashSet::new(), &map);
        assert_eq!((out.pending.len(), out.covered, out.deduped), (2, 0, 1), "the state-only variant is a duplicate");

        let warmed_units: HashSet<Key> = item_units(&a, gpu::caps(Vendor::Nvidia)).unwrap().into_iter().collect();
        let mut warmed = HashSet::new();
        let out = to_compile_covered(items.clone(), &item_keys, &mut warmed, |_| false, &warmed_units, &map);
        assert_eq!((out.pending.len(), out.covered), (1, 2), "a and its state-only variant are already compiled");
        assert!(warmed.contains(&item_key(&a)) && warmed.contains(&item_key(&variant)));

        let amd = unit_map(&items, &item_keys, Vendor::Amd);
        let mut warmed = HashSet::new();
        let out = to_compile_covered(items.clone(), &item_keys, &mut warmed, |_| false, &HashSet::new(), &amd);
        assert_eq!(out.pending.len(), 3, "AMD keeps whole-record identity, so every variant compiles");
    }

    #[test]
    fn a_d3d11_pair_whose_shaders_are_both_warmed_is_covered() {
        let pair = Record::Pixel { vs: [5; 20], ps: [6; 20] };
        let key = item_key(&pair);
        let units = item_units(&pair, gpu::caps(Vendor::Nvidia)).unwrap();
        let map: HashMap<Key, Vec<Key>> = [(key, units)].into_iter().collect();
        let warmed_units: HashSet<Key> = [[5; 20], [6; 20]].into_iter().collect();
        let mut warmed = HashSet::new();
        let out = to_compile_covered(vec![pair], &[key], &mut warmed, |_| false, &warmed_units, &map);
        assert_eq!((out.pending.len(), out.covered), (0, 1));
        assert!(warmed.contains(&key));
    }

    #[test]
    fn known_d3d12_stages_in_a_new_combination_are_covered_and_a_new_root_signature_is_not() {
        let pso = |vs: u8, ps: u8, root: u8| match graphics([vs; 20], 3) {
            Record::Graphics12(mut pso) => {
                pso.shaders[1] = [ps; 20];
                pso.root_signature = [root; 20];
                Record::Graphics12(pso)
            }
            other => other,
        };
        let compiled = [pso(10, 20, 1), pso(11, 21, 1)];
        let warmed_units: HashSet<Key> =
            compiled.iter().flat_map(|item| item_units(item, gpu::caps(Vendor::Nvidia)).unwrap()).collect();
        let items = vec![pso(10, 21, 1), pso(11, 20, 1), pso(10, 20, 2)];
        let item_keys: Vec<Key> = items.iter().map(item_key).collect();
        let map = unit_map(&items, &item_keys, Vendor::Nvidia);
        let mut warmed = HashSet::new();
        let out = to_compile_covered(items.clone(), &item_keys, &mut warmed, |_| false, &warmed_units, &map);
        assert_eq!((out.pending.len(), out.covered), (1, 2), "only the pipeline on a new root signature compiles");
        assert!(!warmed.contains(&item_keys[2]));
        let amd = unit_map(&items, &item_keys, Vendor::Amd);
        let out = to_compile_covered(items, &item_keys, &mut HashSet::new(), |_| false, &warmed_units, &amd);
        assert_eq!(out.pending.len(), 3, "AMD compiles each pipeline whole");
    }

    fn root(flags: u32, samplers: &[(u32, u32)]) -> Vec<u8> {
        let mut part = Vec::new();
        for v in [2, 0, 24, samplers.len() as u32, 24, flags] {
            part.extend(v.to_le_bytes());
        }
        for (register, anisotropy) in samplers {
            for v in [0x55, 3, 3, 3, 0, *anisotropy, 0, 0, 0, 0x7f7f_ffff, *register, 0, 0] {
                part.extend(v.to_le_bytes());
            }
        }
        built(&[(b"RTS0", part)])
    }

    struct Roots(HashMap<Key, Vec<u8>>);

    impl Roots {
        fn new(roots: &[Vec<u8>]) -> Roots {
            Roots(roots.iter().map(|bytes| (key_of(bytes), bytes.clone())).collect())
        }

        fn left_out(&self, pipelines: &[Record], own: usize) -> Vec<usize> {
            let filtering = other_filtering(pipelines, own, |key| self.0.get(key).map(Vec::as_slice));
            let mut left_out: Vec<usize> = filtering.left_out.into_iter().collect();
            left_out.sort_unstable();
            left_out
        }
    }

    fn cs(root: &[u8], shader: u8) -> Record<'static> {
        use peebify_helpers::shaders::d3d12::ComputePso;
        Record::Compute12(ComputePso { root_signature: key_of(root), shader: [shader; 20], node_mask: 0, flags: 0 })
    }

    #[test]
    fn the_texture_filtering_this_pc_recorded_is_kept_and_another_setting_of_a_shared_pipeline_left_out() {
        let (a1, a16, b1) = (root(0, &[(0, 1)]), root(0, &[(0, 16)]), root(1, &[(0, 1)]));
        let roots = Roots::new(&[a1.clone(), a16.clone(), b1.clone()]);
        let pipelines = [cs(&a16, 1), cs(&a1, 2), cs(&a16, 3)];
        assert_eq!(roots.left_out(&pipelines, 1), vec![1], "own 16x keeps the shared 16x and leaves out 1x");
        let filtering = other_filtering(&pipelines, 1, |key| roots.0.get(key).map(Vec::as_slice));
        assert_eq!(filtering.kept, vec![16]);

        let unrecorded = [cs(&a16, 1), cs(&a1, 2), cs(&b1, 3)];
        assert_eq!(roots.left_out(&unrecorded, 1), vec![1, 2], "the same samplers at 1x on a base this PC never saw");
        assert_eq!(roots.left_out(&[cs(&a1, 1), cs(&a16, 2)], 1), vec![1], "an own pipeline is never left out");
    }

    #[test]
    fn without_a_recording_the_setting_most_shared_pipelines_use_is_kept_the_lowest_bytes_on_a_tie() {
        let (a4, a16) = (root(0, &[(0, 4)]), root(0, &[(0, 16)]));
        let roots = Roots::new(&[a4.clone(), a16.clone()]);
        let shared = [cs(&a4, 1), cs(&a4, 2), cs(&a4, 3), cs(&a16, 4)];
        assert_eq!(roots.left_out(&shared, 0), vec![3], "three at 4x against one at 16x");
        assert_eq!(roots.left_out(&[cs(&a16, 1), cs(&a4, 2)], 0), vec![0], "a tie, whatever the order");
        assert_eq!(roots.left_out(&[cs(&a4, 1), cs(&a16, 2)], 0), vec![1]);
        let flat = [cs(&a4, 1), cs(&a16, 2), cs(&a16, 3), cs(&a4, 4)];
        assert_eq!(roots.left_out(&flat, 0), vec![1, 2]);
    }

    #[test]
    fn a_base_seen_at_one_setting_two_own_settings_and_unreadable_root_signatures_stay() {
        let (a4, a16, c1) = (root(0, &[(0, 4)]), root(0, &[(0, 16)]), root(2, &[(5, 1)]));
        let roots = Roots::new(&[a4.clone(), a16.clone(), c1.clone()]);
        let shared = [cs(&a4, 1), cs(&a4, 2), cs(&a16, 3), cs(&c1, 4)];
        assert_eq!(roots.left_out(&shared, 0), vec![2], "the samplers only base C has stay");
        assert!(roots.left_out(&[cs(&c1, 1), cs(&a4, 2), cs(&c1, 3)], 0).is_empty(), "no base at two settings");

        let a1 = root(0, &[(0, 1)]);
        let roots = Roots::new(&[a1.clone(), a4.clone(), a16.clone()]);
        let both = [cs(&a16, 1), cs(&a4, 2), cs(&a1, 3), cs(&a4, 4), cs(&a16, 5)];
        assert_eq!(roots.left_out(&both, 2), vec![2], "an own recording at two settings keeps both");

        let (none, junk) = (root(0, &[]), b"not a root signature".to_vec());
        let roots = Roots::new(&[a1.clone(), a16.clone(), none.clone(), junk.clone()]);
        let odd = [cs(&a16, 1), cs(&none, 2), cs(&junk, 3), cs(&[7; 20], 4), cs(&a1, 5)];
        assert_eq!(roots.left_out(&odd, 1), vec![4], "root signatures without samplers or unread pass through");
    }

    #[test]
    fn a_plan_counts_the_shared_pipelines_left_out_for_another_texture_filtering_setting() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-filtering-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (a1, a16) = (root(0, &[(0, 1)]), root(0, &[(0, 16)]));
        let blobs = |list: &[(&[u8], Key)]| -> Vec<u8> {
            let records = list.iter().map(|(bytes, key)| pack::encode(&Record::Blob { key: *key, bytes }));
            records.flatten().collect()
        };
        let shaders: Vec<(&[u8], Key)> = (1..=3).map(|n| (&b"compute"[..], [n; 20])).collect();
        let mut recording = pack::header();
        recording.extend(blobs(&[(&a16, key_of(&a16)), shaders[0]]));
        recording.extend(pack::encode(&cs(&a16, 1)));
        std::fs::write(dir.join(RECORDING_FILE), recording).unwrap();
        let mut shared = pack::header();
        shared.extend(blobs(&[(&a1, key_of(&a1)), shaders[1], shaders[2]]));
        shared.extend(pack::encode(&cs(&a1, 2)));
        shared.extend(pack::encode(&cs(&a16, 3)));
        std::fs::write(dir.join(SHARED_FILE), shared).unwrap();

        let library = Library::load_for_plan(&dir, false, true);
        let plan = library.plan_d3d12(None, true, &mut unlimited(&AtomicBool::new(false))).unwrap();
        assert_eq!(plan.items, vec![cs(&a16, 1), cs(&a16, 3)]);
        assert_eq!((plan.variants, plan.left_out.total()), (1, 0), "kept apart from what is left out");
        let go = AtomicBool::new(false);
        assert_eq!(library.plan_d3d11(None, &mut unlimited(&go)).unwrap().variants, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod learned_tests {
    use std::sync::atomic::AtomicBool;

    use peebify_helpers::shaders::dxbc::bind;
    use peebify_helpers::shaders::pack;

    use crate::backend::shaders::gpu::{self, Vendor};
    use crate::backend::shaders::library::{key_of, INDEX_FILE, LIBRARY_FILE, RECORDING_FILE};
    use crate::backend::shaders::unity;

    use super::*;

    // ------------ Learned Pipelines Tests ------------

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
