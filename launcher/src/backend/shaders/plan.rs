// ------------ Shader Plan ------------
// Turns a game's library into the items the warm helper compiles (D3D11 shaders and pairs, recorded and learned D3D12
// pipelines) within time and memory limits, writes their pack and keeps plan.bin with the stamp it was made from.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::Write;
use std::mem::size_of;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use peebify_helpers::shaders::dxbc::{self, Container, Declarations, Element, Stage};
use peebify_helpers::shaders::pack::{self, Key, Layout11, Record};
use peebify_helpers::shaders::rootsig;

use crate::backend::library::game_profiles;
use super::cache;
use super::freshness::read_by_older;
use super::gpu::{self, Caps, Vendor, STATE_OBJECT_ITEMS};
use super::learned::LEARN_TIME;
use super::library::{
    item_key, item_units, key_of, mtime_ms, write_streamed, Library, INDEX_FILE, LIBRARY_FILE, RECORDING_FILE,
    SHARED_FILE,
};
use super::outcome::{Code, Outcome};
use super::status::{
    load_state, load_warmed, restamp, same_target, save_keys, save_warmed, update_state, GameState, PLAN_FILE,
    WARMED_FILE,
};
use super::verdict::{complete, key_counts};
use layouts::plan_d3d11;

mod layouts;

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
pub const PLANNER_VERSION: u32 = 5;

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

    // Plans the D3D12 or D3D11 items once, from the whole library or from recorded shaders alone.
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

#[cfg(test)]
mod tests;
