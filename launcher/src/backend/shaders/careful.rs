// ------------ Careful Compile ------------
// Where what the driver keeps depends on how it compiled (AMD), a compiled Direct3D 12 game whose compile crashed is
// compiled again carefully, once: every pipeline replayed in passes on a few workers, each shader set spread across them.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use peebify_helpers::shaders::d3d12::NONE;
use peebify_helpers::shaders::pack::{Key, Record};
use peebify_helpers::shaders::warm_states::State;

use crate::backend::system::host;
use super::ShaderService;
use super::cache;
use super::compile::{note_unsaved, pick, prepare_run, refresh_library, wait_out, write_leg, Prepared, CRASHED};
use super::crashes::{
    after_run, blame, crashed_for, ending, gave_up, reset_pause, skip_hung, AfterRun, Culprit, Next, Slow, Tries,
};
use super::gpu::Caps;
use super::library::item_key;
use super::outcome::{Code, Failure, Outcome};
use super::plan::{self, PlanBudget};
use super::speed::{memory_budget_mb, secs_for, threads_for};
use super::status::{
    failure_mark, game_dir, load_keys, load_state, load_warmed, same_target, save_keys, update_state, view_keys,
    GameState, Support, CRASHED_FILE, WARMED_FILE,
};
use super::warm::{self, Ended, Target, Warm};

pub(super) const CAREFUL_FILE: &str = "careful.bin";
const NOT_CAREFUL: &str = "A careful compile is only for DirectX 12 games on an AMD graphics card.";
const PASSES: usize = 32;
const MAX_WORKERS: usize = 4;
const CAREFUL_RATE: f64 = 67.0;

// Tells whether a card and graphics API take a careful compile, only Direct3D 12 on cards that need it.
pub(super) fn careful_fits(caps: Caps, api: &str) -> bool {
    caps.careful_compile && api == "dx12"
}

// Returns the workers a careful compile uses, between one and four.
fn careful_threads(threads: usize) -> usize {
    threads.clamp(1, MAX_WORKERS)
}

// ------------ When A Compile Runs Carefully ------------
// A crashed queued compile of a compiled game owes one careful compile for that driver and build.
// The next queued compile, never one before a launch, runs carefully and clears the debt however it ends.

// Tells whether a failure code means the compiler or driver crashed or hung.
pub(super) fn crash_code(code: Code) -> bool {
    matches!(code, Code::CompilerCrashed | Code::DriverCrashed | Code::DriverHung)
}

// Owes or clears a game's careful compile after a compile ended, once per driver and build.
pub(super) fn settle_careful(state: &mut GameState, careful: bool, ended: bool, crashed: bool) {
    if careful {
        state.careful_owed &= !ended;
        return;
    }
    let mark = failure_mark(&state.driver, &state.print);
    if crashed && state.last.is_some() && state.careful_mark != mark {
        (state.careful_owed, state.careful_mark) = (true, mark);
    }
}

impl ShaderService {
    // Tells whether this machine's card takes a careful compile for the given graphics API.
    fn careful_here(&self, api: &str) -> bool {
        self.gpu().is_some_and(|gpu| careful_fits(gpu.caps(), api))
    }

    // Marks a game's queued compile as careful when one is owed and the card takes it.
    pub(super) fn begin_careful(&self, game_id: &str) {
        let Support { api, state, .. } = self.support_of(game_id);
        let careful = state.careful_owed && self.careful_here(&api);
        if self.inner.lock().queue.set_careful(game_id, careful) && careful {
            log::info!("shaders: {game_id}'s last compile crashed, so this one runs carefully");
        }
    }

    // Saves whether a game now owes a careful compile, after a careful or crashed compile.
    pub(super) fn note_careful(&self, game_id: &str, careful: bool, ended: bool, crashed: bool) {
        if !careful && !crashed {
            return;
        }
        let crashed = crashed && self.careful_here(&self.support_of(game_id).api);
        let _ = update_state(&game_dir(&self.app, game_id), |state| settle_careful(state, careful, ended, crashed));
    }
}

// ------------ Passes ------------
// An item's shader set is its stages and shaders, sorted; the k-th item of a set goes to pass k mod 32, so a pass holds
// one item per set (sets above 32 wrap). A careful compile resumes at the first unsettled pass and counts every item.

// Returns an item's shader set, its stages and shaders sorted, root signature left out.
fn shader_set(item: &Record) -> Vec<(u8, Key)> {
    let mut set: Vec<(u8, Key)> = match item {
        Record::Graphics12(pso) => {
            pso.shaders.iter().zip(0u8..).filter(|(key, _)| **key != NONE).map(|(key, stage)| (stage, *key)).collect()
        }
        Record::Compute12(pso) => vec![(5, pso.shader)],
        other => {
            let roots = other.roots();
            other.keys().into_iter().filter(|key| !roots.contains(key)).map(|key| (6, key)).collect()
        }
    };
    set.sort();
    set
}

// Splits the items into passes so each pass holds one item per shader set.
fn passes(items: &[Record]) -> Vec<Vec<usize>> {
    let (mut seen, mut passes): (HashMap<Vec<(u8, Key)>, usize>, Vec<Vec<usize>>) = (HashMap::new(), Vec::new());
    for (at, item) in items.iter().enumerate() {
        let count = seen.entry(shader_set(item)).or_default();
        let pass = *count % PASSES;
        *count += 1;
        if passes.len() <= pass {
            passes.resize_with(pass + 1, Vec::new);
        }
        passes[pass].push(at);
    }
    passes
}

// Returns the first pass with unsettled items and those items, or nothing when all are settled.
fn next_pass(passes: &[Vec<usize>], settled: impl Fn(usize) -> bool) -> Option<(usize, Vec<usize>)> {
    passes.iter().enumerate().find_map(|(pass, items)| {
        let left: Vec<usize> = items.iter().copied().filter(|at| !settled(*at)).collect();
        (!left.is_empty()).then_some((pass, left))
    })
}

// Counts the settled items among the first so many.
fn settled_count(total: usize, settled: impl Fn(usize) -> bool) -> usize {
    (0..total).filter(|at| settled(*at)).count()
}

// Tells whether a key is in any of the done, crashed or skipped sets.
fn gone(key: &Key, sets: [&HashSet<Key>; 3]) -> bool {
    sets.iter().any(|set| set.contains(key))
}

// Splits a run's items into settled ones and ones that hung or ran out of memory.
fn settle(states: &[u8], written: &[Key]) -> (Vec<Key>, Vec<Key>) {
    let (mut settled, mut hung) = (Vec::new(), Vec::new());
    for (key, byte) in written.iter().zip(states) {
        match State::from_byte(*byte) {
            Some(State::Created | State::Refused | State::Unbuildable | State::Unsupported) => settled.push(*key),
            Some(State::Hung | State::Starved) => hung.push(*key),
            _ => {}
        }
    }
    (settled, hung)
}

// Estimates the seconds a careful compile needs for the items it hasn't settled yet.
pub(super) fn careful_secs(dir: &Path, state: &GameState, items: usize) -> Option<f64> {
    let bytes = std::fs::read(dir.join(CAREFUL_FILE)).unwrap_or_default();
    let settled = view_keys(&bytes, state).and_then(|view| view.sections.first().map(|keys| keys.len()));
    secs_for(items.saturating_sub(settled.unwrap_or(0)), Some(CAREFUL_RATE))
}

// ------------ The Job ------------
// Replays every item but driver crashers, one compiler run per pass, with careful.bin keeping each run's progress.
// A created item counts only once the driver confirmed it saved, and no speed is kept.
impl ShaderService {
    // Runs a careful compile of a game pass by pass, resuming where an earlier one stopped.
    pub(super) async fn careful(self: &Arc<Self>, game_id: &str, cancel: &Arc<AtomicBool>) -> Outcome {
        let target = match self.target(game_id).await {
            Ok(target) => target,
            Err(reason) => return Outcome::Unsupported(reason),
        };
        let (caps, traced) = (target.gpu.caps(), target.ray_tracing);
        if !careful_fits(caps, &target.api) {
            return Outcome::failed(Code::Other, NOT_CAREFUL);
        }
        if self.held_for_card(game_id) {
            return Outcome::Stopped;
        }
        let service = Arc::clone(self);
        let (dir, api, plan_cancel) = (target.dir.clone(), target.api.clone(), Arc::clone(cancel));
        let planned = host::spawn_blocking(move || {
            let (library, _) = refresh_library(&dir, None, &plan_cancel, &service)?;
            let sized = plan::sized_caps(&dir, caps);
            let planned = library.plan(&api, sized, traced, &mut PlanBudget::new(&plan_cancel));
            Ok::<_, String>((library, planned))
        })
        .await;
        let (library, plan) = match planned {
            Ok(Ok((library, Ok((plan, _))))) => (library, plan),
            Ok(Ok((_, Err(stop)))) => return plan::stopped(stop),
            Ok(Err(_)) if cancel.load(Ordering::Acquire) => return Outcome::Stopped,
            Ok(Err(e)) => return Outcome::failed(Code::ReadFailed, e),
            Err(e) => return Outcome::failed(Code::Other, e.to_string()),
        };
        if plan.items.is_empty() {
            return Outcome::Nothing;
        }
        self.wait_for_warm_exit(game_id, Some(cancel)).await;
        if cancel.load(Ordering::Acquire) || self.held_by_game(game_id) {
            return Outcome::Stopped;
        }
        let state = load_state(&target.dir);
        let identity = target.identity();
        let (careful_path, crashed_path) = (target.dir.join(CAREFUL_FILE), target.dir.join(CRASHED_FILE));
        let mut crashed = crashed_for(&crashed_path, &identity, caps);
        let mut done = load_keys(&careful_path, &state)
            .filter(|file| !file.legacy && same_target(&file.identity, &identity, caps))
            .map(|file| file.keys)
            .unwrap_or_default();
        let mut skipped: HashSet<Key> = HashSet::new();
        let keys: Vec<Key> = plan.items.iter().map(item_key).collect();
        let (passes, total) = (passes(&plan.items), keys.len());
        let before = settled_count(total, |at| gone(&keys[at], [&done, &crashed.skip, &skipped]));
        let count = passes.len();
        log::info!("shaders: {game_id}: careful compile of {total} pipelines in {count} passes, {before} settled");

        let prepared = match prepare_run(&target, cancel).await {
            Ok(prepared) => prepared,
            Err(outcome) => return outcome,
        };
        let Prepared { staged, sdk_version, work, pack: pack_path, states } = prepared;
        let library = Arc::new(library);
        let (mut tries, mut culprits, mut learned) = (Tries::default(), 0, BTreeSet::new());
        let (mut slow, mut resets) = (Slow::default(), Vec::<i64>::new());
        tries.for_total(total);
        let mut again: Option<(Vec<Record<'static>>, usize)> = None;
        let outcome = loop {
            let (items, isolate) = match again.take() {
                Some(again) => again,
                None => match next_pass(&passes, |at| gone(&keys[at], [&done, &crashed.skip, &skipped])) {
                    Some((pass, left)) => {
                        let (at, size) = (pass + 1, left.len());
                        log::info!("shaders: {game_id}: careful pass {at} of {count}, {size} pipelines");
                        (left.iter().map(|at| plan.items[*at].clone()).collect(), 0)
                    }
                    None => break Outcome::Done,
                },
            };
            let before = settled_count(total, |at| gone(&keys[at], [&done, &crashed.skip, &skipped]));
            let (written, kept) = match write_leg(&work, &identity, items, &library).await {
                Ok(leg) => leg,
                Err(e) => break Outcome::failed(Code::PackWrite, e),
            };
            if cancel.load(Ordering::Acquire) {
                break Outcome::Stopped;
            }
            let background = self.is_background();
            let threads = careful_threads(threads_for(&self.app, background));
            if let Some(active) = self.inner.lock().active.as_mut() {
                (active.background_speed, active.expected) = (background, Some(CAREFUL_RATE));
            }
            let run = Warm {
                game_id,
                staged: &staged,
                pack: &pack_path,
                states: &states,
                order: None,
                items: written.len(),
                isolate,
                before,
                total,
                target: &target,
                prelaunch: false,
                background,
                threads,
                eased: tries.eased(threads),
                memory_mb: memory_budget_mb(&self.app, background),
                cache_before: cache::measure(target.gpu.vendor, &target.api).await,
                known_keys: state.cache_keys.clone(),
                sdk_version,
                hung_ms: slow.ms,
            };
            let mut checkpoint = |item_states: &[u8], durable: usize| {
                let had = done.len();
                let mut saved = item_states.to_vec();
                warm::cap_states(&mut saved, durable);
                done.extend(settle(&saved, &written).0);
                if done.len() > had {
                    let _ = save_keys(&careful_path, &identity, &done);
                }
            };
            let mut end = match warm::warm(&**self, run, &mut checkpoint).await {
                Ok(end) => end,
                Err(e) => break Outcome::Failed(e),
            };
            if end.ended == Ended::Removed {
                resets.push(crate::backend::now_ms());
            }
            let unsaved = note_unsaved(game_id, &mut end);
            let AfterRun { next, culprit, hung_out, .. } =
                after_run(&mut end, cancel, &mut learned, isolate, &mut tries, &mut slow, &written);
            if let Some(item_states) = end.states.as_deref() {
                let (settled, hung) = settle(item_states, &written);
                done.extend(settled);
                skipped.extend(hung);
            }
            if end.ended == Ended::Complete {
                skipped.extend(unsaved.iter().filter_map(|at| written.get(*at)));
                let saved = written.iter().take(end.durable);
                done.extend(saved.filter(|key| !skipped.contains(*key)).copied());
            }
            match blame(game_id, culprit, &written, &mut crashed, &crashed_path, &identity) {
                Ok(Some((Culprit::Skip(_) | Culprit::Memory(_), key))) => {
                    culprits += 1;
                    skipped.insert(key);
                }
                Ok(found) => culprits += usize::from(found.is_some()),
                Err(e) => break Outcome::failed(Code::PackWrite, e),
            }
            if let Err(e) = skip_hung(game_id, &hung_out, &mut crashed, &crashed_path, &identity) {
                break Outcome::failed(Code::PackWrite, e);
            }
            if let Err(e) = save_keys(&careful_path, &identity, &done) {
                break Outcome::failed(Code::PackWrite, e);
            }
            match next {
                Some(Next::GiveUp(_)) if cancel.load(Ordering::Acquire) => break Outcome::Stopped,
                Some(Next::GiveUp(why)) => break Outcome::Failed(gave_up(end.ended, culprits, why)),
                Some(Next::Relaunch { order, isolate, .. }) => {
                    if let Some(ms) = reset_pause(&resets, crate::backend::now_ms()) {
                        log::warn!(
                            "shaders: {game_id}: the graphics driver reset 3 times within a minute, so the careful \
                             compile waits {}s before it goes on",
                            ms.div_ceil(1000)
                        );
                        if !wait_out(ms, cancel).await {
                            break Outcome::Stopped;
                        }
                    }
                    if cancel.load(Ordering::Acquire) {
                        break Outcome::Stopped;
                    }
                    let why = ending(end.ended);
                    log::info!("shaders: {game_id}: {why}, so the careful pass goes on with {} items", order.len());
                    again = Some((pick(kept, &order), isolate));
                }
                None => match end.ended {
                    Ended::Complete => {}
                    Ended::Stopped | Ended::Killed => break Outcome::Stopped,
                    _ => {
                        let crashed = || Failure::new(Code::CompilerCrashed, CRASHED);
                        break Outcome::Failed(end.error.unwrap_or_else(crashed));
                    }
                },
            }
        };
        warm::clear_work(&target.dir);
        match outcome {
            Outcome::Done => careful_done(game_id, &target, &learned, skipped.len()).await,
            outcome => outcome,
        }
    }
}

// Finishes a careful compile by dropping its progress file and saving the cache it filled.
async fn careful_done(game_id: &str, target: &Target, learned: &BTreeSet<String>, skipped: usize) -> Outcome {
    let _ = std::fs::remove_file(target.dir.join(CAREFUL_FILE));
    let after = cache::measure(target.gpu.vendor, &target.api).await;
    let state = load_state(&target.dir);
    let compiled = load_warmed(&target.dir.join(WARMED_FILE), &state).map_or(0, |file| file.items.len());
    let saved = update_state(&target.dir, |state| {
        cache::record(state, &after, learned, compiled, crate::backend::now_ms());
        state.last_compile_ms = Some(crate::backend::now_ms());
    });
    log::info!(
        "shaders: {game_id}: careful compile done, {skipped} pipelines left that hung, closed the compiler or weren't \
         saved by the driver"
    );
    match saved {
        Ok(_) => Outcome::Done,
        Err(e) => Outcome::failed(Code::StateWrite, e),
    }
}

#[cfg(test)]
mod tests {
    use peebify_helpers::shaders::d3d12::{self as d12, ComputePso};
    use crate::backend::shaders::gpu::{self, Vendor};
    use super::*;

    fn compute(shader: u8, root: u8) -> Record<'static> {
        Record::Compute12(ComputePso { root_signature: [root; 20], shader: [shader; 20], node_mask: 0, flags: 0 })
    }

    fn graphics(vs: u8, ps: u8, root: u8, topology: u32) -> Record<'static> {
        Record::Graphics12(Box::new(d12::GraphicsPso {
            root_signature: [root; 20],
            shaders: [[vs; 20], [ps; 20], d12::NONE, d12::NONE, d12::NONE],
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

    #[test]
    fn a_shader_set_is_the_stages_and_shaders_sorted_without_the_root_signature() {
        assert_eq!(shader_set(&graphics(7, 3, 1, 3)), vec![(0, [7; 20]), (1, [3; 20])]);
        assert_eq!(shader_set(&graphics(7, 3, 2, 4)), shader_set(&graphics(7, 3, 1, 3)), "state and root aside");
        assert_ne!(shader_set(&graphics(3, 7, 1, 3)), shader_set(&graphics(7, 3, 1, 3)), "the stage counts");
        assert_eq!(shader_set(&compute(4, 1)), vec![(5, [4; 20])]);
    }

    #[test]
    fn siblings_spread_over_the_passes_and_a_set_of_more_than_32_wraps_to_the_first() {
        let items = [graphics(1, 2, 1, 3), graphics(1, 2, 1, 4), compute(9, 1), graphics(1, 2, 2, 3), compute(8, 1)];
        assert_eq!(passes(&items), vec![vec![0, 2, 4], vec![1], vec![3]], "the k-th item of a set goes to pass k");
        let many: Vec<Record> = (0..34u8).map(|root| compute(5, root)).chain([compute(6, 0)]).collect();
        let split = passes(&many);
        assert_eq!(split.len(), PASSES);
        assert_eq!(split[0], vec![0, 32, 34], "the 33rd sibling wraps to the first pass");
        assert_eq!(split[1], vec![1, 33]);
        assert!(split[2..].iter().all(|pass| pass.len() == 1));
        assert!(passes(&[]).is_empty());
    }

    #[test]
    fn progress_counts_every_pass_and_a_stopped_compile_goes_on_inside_its_pass() {
        let passes = vec![vec![0, 2, 4], vec![1, 3], vec![5]];
        let settled = |done: &'static [usize]| move |at: usize| done.contains(&at);
        assert_eq!(next_pass(&passes, settled(&[])), Some((0, vec![0, 2, 4])));
        assert_eq!(settled_count(6, settled(&[])), 0);
        assert_eq!(next_pass(&passes, settled(&[0, 2, 4])), Some((1, vec![1, 3])), "the first pass is done");
        assert_eq!(settled_count(6, settled(&[0, 2, 4])), 3, "a run of the second pass starts at 3 of 6");
        assert_eq!(next_pass(&passes, settled(&[0, 2, 4, 1])), Some((1, vec![3])), "it goes on inside its pass");
        assert_eq!(settled_count(6, settled(&[0, 2, 4, 1])), 4);
        assert_eq!(next_pass(&passes, settled(&[0, 2, 4, 3, 1, 5])), None);
        assert_eq!(next_pass(&passes, settled(&[0, 2, 4, 1, 3])), Some((2, vec![5])));
    }

    #[test]
    fn a_run_settles_what_was_created_refused_or_cant_be_built_and_sets_hung_ones_aside() {
        let written = [[1u8; 20], [2; 20], [3; 20], [4; 20], [5; 20], [6; 20]];
        let states = [State::Created, State::Refused, State::Unbuildable, State::Hung, State::Left, State::Suspect];
        let (settled, hung) = settle(&states.map(|s| s as u8), &written);
        assert_eq!((settled, hung), (written[..3].to_vec(), vec![written[3]]));
        let (crashed, skipped, done) = (HashSet::from([[7u8; 20]]), HashSet::new(), HashSet::from([[1u8; 20]]));
        assert!(gone(&[7; 20], [&done, &crashed, &skipped]) && gone(&[1; 20], [&done, &crashed, &skipped]));
        assert!(!gone(&[2; 20], [&done, &crashed, &skipped]));
    }

    #[test]
    fn a_careful_run_settles_a_created_item_only_once_the_driver_confirmed_it_saved() {
        let written = [[1u8; 20], [2; 20], [3; 20]];
        let mut states = [State::Created, State::Unsupported, State::Created].map(|s| s as u8);
        warm::cap_states(&mut states, 2);
        assert_eq!(settle(&states, &written), (written[..2].to_vec(), Vec::new()), "the third is made again");
    }

    #[test]
    fn a_crashed_compile_of_a_compiled_game_owes_one_careful_compile_for_its_driver_and_build() {
        let compiled = || GameState {
            driver: "d".into(),
            print: "p".into(),
            last: Some(Default::default()),
            ..GameState::default()
        };
        let mut state = compiled();
        settle_careful(&mut state, false, true, true);
        assert!(state.careful_owed && state.careful_mark == "d|p");
        settle_careful(&mut state, true, false, false);
        assert!(state.careful_owed, "a stopped careful compile goes on next time");
        settle_careful(&mut state, true, true, true);
        assert!(!state.careful_owed, "it ended, so nothing more is owed even though it crashed too");
        settle_careful(&mut state, false, true, true);
        assert!(!state.careful_owed, "the same driver and build never owe a second one");
        state.driver = "e".into();
        settle_careful(&mut state, false, true, true);
        assert!(state.careful_owed, "a new driver may");
        let mut first = GameState { last: None, ..compiled() };
        settle_careful(&mut first, false, true, true);
        assert!(!first.careful_owed, "a game never compiled carries on with a plain compile");
        let mut fine = compiled();
        settle_careful(&mut fine, false, true, false);
        assert!(!fine.careful_owed, "a healthy compile never turns careful");
        assert!(crash_code(Code::DriverHung) && crash_code(Code::CompilerCrashed) && !crash_code(Code::PlanTime));
    }

    #[test]
    fn only_a_direct3d_12_game_on_a_card_that_compiles_carefully_takes_one_on_at_most_4_workers() {
        assert!(careful_fits(gpu::caps(Vendor::Amd), "dx12"));
        assert!(!careful_fits(gpu::caps(Vendor::Amd), "dx11"));
        assert!(!careful_fits(gpu::caps(Vendor::Nvidia), "dx12"), "NVIDIA has no careful compile");
        assert!(!careful_fits(gpu::caps(Vendor::Intel), "dx12"));
        assert_eq!((careful_threads(30), careful_threads(3), careful_threads(0)), (4, 3, 1));
    }

    #[test]
    fn a_careful_compile_is_estimated_at_67_pipelines_a_second_for_what_it_hasnt_settled() {
        let dir = std::env::temp_dir().join(format!("peebify-shader-careful-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let state = GameState::default();
        assert_eq!(careful_secs(&dir, &state, 670), Some(10.0));
        let settled: HashSet<Key> = (0..67u8).map(|n| [n; 20]).collect();
        save_keys(&dir.join(CAREFUL_FILE), "d|game.exe|dx12", &settled).unwrap();
        assert_eq!(careful_secs(&dir, &state, 670), Some(9.0));
        assert_eq!(careful_secs(&dir, &state, 0), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
