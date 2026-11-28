// ------------ Shader Compile Crashes ------------
// Runs a compile again past pipelines that crash or hang the graphics driver or outgrow the PC's memory.
// crashed.bin keeps the pipelines this driver skips, and after a driver update the old ones are probed alone first.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use peebify_helpers::shaders::pack::Key;
use peebify_helpers::shaders::warm_states::{self, State, HUNG_MS};

use crate::backend::system::host;
use super::cache;
use super::gpu::Caps;
use super::outcome::{Code, Failure};
use super::status::{decode_keys, encode_keys, same_target, write_key_file};
use super::warm::{self, Ended, WarmEnd, ORDER_FILE, STATES_FILE};

const MAX_FRUITLESS: usize = 20;
const MAX_FRESH_STARTS: usize = 8;
const FRESH_PROGRESS: usize = 1000;
const RUN_SLACK: usize = 20;
const STORM_CRASHES: usize = 1000;
pub(super) const MAX_HUNG_MS: u64 = 300_000;
const RESET_WINDOW_MS: i64 = 60_000;
const RESETS_ALLOWED: usize = 3;
const AGAIN: &str = "compiling again picks up where it stopped";

// Spells a pipeline key as lowercase hex for log lines.
pub(super) fn hex(key: &Key) -> String {
    key.iter().map(|b| format!("{b:02x}")).collect()
}

// ------------ Running Again After A Crash ------------
// Items in flight at a crash, device loss or hang become suspects, and the next run takes them one at a time.
// A lone suspect at a device loss is skipped on this driver. Too many runs or a crash storm end the job.
#[derive(Default)]
pub(super) struct Tries {
    runs: usize,
    fruitless: usize,
    total: usize,
    crashed: usize,
    passed: usize,
    stuck: usize,
    fewer: usize,
    ran: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum GiveUp {
    Runs,
    Fruitless,
    Storm,
    Memory,
}

impl Tries {
    // Raises the item count the run limit is measured against, never lowering it.
    pub(super) fn for_total(&mut self, total: usize) {
        self.total = self.total.max(total);
    }

    // Returns the thread count for the next run, capped while a memory run eased it, and remembers it.
    pub(super) fn eased(&mut self, threads: usize) -> usize {
        self.ran = match self.fewer {
            0 => threads,
            fewer => fewer.min(threads),
        };
        self.ran
    }

    // Returns the eased thread count after a slow memory run, or zero when all threads may run.
    pub(super) fn fewer(&self) -> usize {
        self.fewer
    }

    // Tells whether the job should give up, for a crash storm, too many runs or too many fruitless ones.
    fn exhausted(&self) -> Option<GiveUp> {
        if self.crashed >= STORM_CRASHES && self.crashed * 4 > self.passed {
            Some(GiveUp::Storm)
        } else if self.runs > self.total * 2 + RUN_SLACK {
            Some(GiveUp::Runs)
        } else if self.fruitless >= MAX_FRUITLESS {
            Some(GiveUp::Fruitless)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Culprit {
    Crashes(usize),
    Skip(usize),
    Memory(usize),
}

impl Culprit {
    // Returns the position of the blamed item among the run's written keys.
    fn index(self) -> usize {
        match self {
            Culprit::Crashes(index) | Culprit::Skip(index) | Culprit::Memory(index) => index,
        }
    }

    // Writes the log line telling why the blamed pipeline is skipped and for how long.
    fn note(self, key: &Key) -> String {
        match self {
            Culprit::Crashes(_) => format!(
                "pipeline {} was being compiled when the graphics driver lost its device, so it is skipped on this \
                 driver from now on",
                hex(key)
            ),
            Culprit::Skip(_) => format!(
                "the compiler closed while pipeline {} was compiled on its own, so it is skipped for this compile and \
                 tried again next time",
                hex(key)
            ),
            Culprit::Memory(_) => format!(
                "pipeline {} outgrew the PC's memory while it was compiled on its own, so it is skipped for this \
                 compile and tried again next time",
                hex(key)
            ),
        }
    }
}

#[derive(PartialEq, Eq, Debug)]
pub(super) enum Next {
    Relaunch { culprit: Option<Culprit>, order: Vec<usize>, isolate: usize, stuck: Vec<usize> },
    GiveUp(GiveUp),
}

// Tells whether an item's state byte means it is done with, whether created or not.
fn finished(byte: u8) -> bool {
    let done = [State::Created, State::Refused, State::Unbuildable, State::Unsupported, State::Hung];
    State::from_byte(byte).is_some_and(|state| done.contains(&state))
}

// Plans the run after a crash, device loss or hang, or gives up, putting the suspects first to run alone.
pub(super) fn next_run(states: &[u8], ended: Ended, isolate: usize, tries: &mut Tries) -> Next {
    let indices = |wanted: &dyn Fn(State) -> bool| -> Vec<usize> {
        (0..states.len()).filter(|i| State::from_byte(states[*i]).is_some_and(wanted)).collect()
    };
    let suspects = indices(&|s| matches!(s, State::Running | State::Suspect));
    let isolated: Vec<usize> = suspects.iter().copied().filter(|i| *i < isolate).collect();
    let culprit = match (ended, suspects.as_slice(), isolated.as_slice()) {
        (Ended::Removed, [one], _) | (Ended::Removed, _, [one]) => Some(Culprit::Crashes(*one)),
        (Ended::Crashed, [one], [_]) => Some(Culprit::Skip(*one)),
        _ => None,
    };
    let hung = indices(&|s| s == State::Hung);
    let (stuck, retry): (Vec<usize>, Vec<usize>) = hung.into_iter().partition(|i| *i < isolate);
    tries.runs += 1;
    tries.passed += states.iter().filter(|byte| finished(**byte)).count() + usize::from(culprit.is_some());
    tries.crashed += usize::from(matches!(culprit, Some(Culprit::Crashes(_))));
    let found = culprit.is_some() || !retry.is_empty() || !stuck.is_empty();
    tries.fruitless = if found { 0 } else { tries.fruitless + 1 };
    if let Some(why) = tries.exhausted() {
        return Next::GiveUp(why);
    }
    let blamed = culprit.map(Culprit::index);
    let first: Vec<usize> = suspects.into_iter().filter(|i| Some(*i) != blamed).chain(retry).collect();
    let isolate = first.len();
    let order = first.into_iter().chain(indices(&|s| matches!(s, State::Waiting | State::Left))).collect();
    Next::Relaunch { culprit, order, isolate, stuck }
}

// ------------ Starting Afresh For Memory ------------
// A run out of memory goes on with what it left, and a slow one takes its items in flight alone on half the workers.
// An item starved alone waits for the next compile. More than 8 runs in a row that finish nothing give up.

// Plans the run after the compiler ran out of memory, easing threads when it got little done, or gives up.
pub(super) fn fresh_run(states: &[u8], isolate: usize, tries: &mut Tries) -> Next {
    let state = |at: &usize| match State::from_byte(states[*at]) {
        Some(State::Suspect) => Some(State::Running),
        state => state,
    };
    let moved = states.iter().filter(|byte| finished(**byte)).count();
    let in_flight: Vec<usize> = (0..states.len()).filter(|at| state(at) == Some(State::Running)).collect();
    let culprit = match in_flight.as_slice() {
        [one] if moved == 0 && (*one < isolate || tries.ran == 1) => Some(Culprit::Memory(*one)),
        _ => None,
    };
    tries.passed += moved + usize::from(culprit.is_some());
    tries.stuck = if moved == 0 { tries.stuck + 1 } else { 0 };
    if tries.stuck > MAX_FRESH_STARTS {
        return Next::GiveUp(GiveUp::Memory);
    }
    let fast = moved >= FRESH_PROGRESS || moved * 4 >= states.len();
    tries.fewer = if fast { 0 } else { (tries.ran / 2).max(1) };
    let blamed = culprit.map(Culprit::index);
    let alone = |at: &usize| match state(at) {
        Some(State::Starved) => *at >= isolate,
        Some(State::Running) => !fast && Some(*at) != blamed,
        _ => false,
    };
    let after = |at: &usize| match state(at) {
        Some(State::Waiting | State::Left) => true,
        Some(State::Running) => fast,
        _ => false,
    };
    let first: Vec<usize> = (0..states.len()).filter(alone).collect();
    let isolate = first.len();
    let order = first.into_iter().chain((0..states.len()).filter(after)).collect();
    Next::Relaunch { culprit, order, isolate, stuck: Vec::new() }
}

// Counts the items starved of memory that this compile gives up on.
pub(super) fn starved(states: &[u8], ended: Ended, isolate: usize) -> usize {
    let given_up = |at: usize| match ended {
        Ended::Memory => at < isolate,
        Ended::Stopped | Ended::Killed | Ended::Failed => false,
        _ => true,
    };
    states.iter().enumerate().filter(|(at, byte)| **byte == State::Starved as u8 && given_up(*at)).count()
}

// ------------ Going On From The First Pack ------------
// A run started again writes no pack: it keeps the first one and names, in an order file, which of its items it takes
// and in what order, with the keys of just those in items.bin.
pub(super) type Leg = (Vec<usize>, Vec<Key>);

// Picks the given items from the first pack's indices and keys, in the new order.
fn reordered(packed: &[usize], written: &[Key], order: &[usize]) -> Leg {
    order.iter().filter_map(|at| Some((*packed.get(*at)?, *written.get(*at)?))).unzip()
}

// Writes the order file and item keys for a restarted run and returns its new indices and keys.
pub(super) async fn order_leg(
    work: &Path,
    identity: &str,
    (packed, written): Leg,
    order: Vec<usize>,
) -> Result<Leg, String> {
    let (work, identity) = (work.to_path_buf(), identity.to_string());
    host::spawn_blocking(move || {
        let (packed, written) = reordered(&packed, &written, &order);
        let _ = std::fs::remove_file(work.join(STATES_FILE));
        let path = work.join(ORDER_FILE);
        std::fs::write(&path, warm_states::encode_order(&packed))
            .map_err(|e| format!("could not write {}: {e}", path.display()))?;
        warm::write_items(&work, &identity, &written)?;
        Ok((packed, written))
    })
    .await
    .map_err(|e| e.to_string())?
}

// ------------ Slow Pipelines ------------
// An item in the driver past the hang limit is tried alone, and each hang alone doubles the limit up to 300s.
// One that hangs alone at 300s is skipped on this driver. A stop ends a complete run only if hung items were left.
pub(super) struct Slow {
    pub(super) ms: u64,
    hung: HashSet<Key>,
}

impl Default for Slow {
    // Starts the hang limit at the helper's default with no item seen hanging yet.
    fn default() -> Self {
        Slow { ms: HUNG_MS, hung: HashSet::new() }
    }
}

impl Slow {
    // Doubles the hang limit when a slow item proved it short, and returns the items to retry alone or skip.
    pub(super) fn settle(&mut self, written: &[Key], states: &[u8], stuck: &[usize]) -> (Vec<usize>, Vec<Key>) {
        let is = |byte: u8, state: State| State::from_byte(byte) == Some(state);
        let pairs = || written.iter().zip(states.iter().copied());
        let slow_but_done = pairs().any(|(key, byte)| self.hung.contains(key) && is(byte, State::Created));
        let room = self.ms < MAX_HUNG_MS;
        if room && (slow_but_done || !stuck.is_empty()) {
            self.ms = (self.ms * 2).min(MAX_HUNG_MS);
        }
        self.hung.extend(pairs().filter(|(_, byte)| is(*byte, State::Hung)).map(|(key, _)| *key));
        match room {
            true => (stuck.to_vec(), Vec::new()),
            false => (Vec::new(), stuck.iter().filter_map(|at| written.get(*at).copied()).collect()),
        }
    }
}

pub(super) struct AfterRun {
    pub(super) next: Option<Next>,
    pub(super) culprit: Option<Culprit>,
    pub(super) hung_out: Vec<Key>,
    pub(super) starved: usize,
}

// Decides the next run after one ends, along with the item blamed and the hung ones to skip.
pub(super) fn after_run(
    end: &mut WarmEnd,
    cancel: &AtomicBool,
    learned: &mut BTreeSet<String>,
    isolate: usize,
    tries: &mut Tries,
    slow: &mut Slow,
    written: &[Key],
) -> AfterRun {
    let hung_left = end.states.as_deref().is_some_and(|states| states.contains(&(State::Hung as u8)));
    if end.ended == Ended::Complete && hung_left && cancel.load(Ordering::Acquire) {
        end.ended = Ended::Stopped;
    }
    learned.append(&mut end.keys);
    cache::forget_cache_used();
    let starved = end.states.as_deref().map_or(0, |states| starved(states, end.ended, isolate));
    let mut next = match (end.ended, end.states.as_deref()) {
        (Ended::Crashed | Ended::Removed | Ended::Hang, Some(states)) => {
            Some(next_run(states, end.ended, isolate, tries))
        }
        (Ended::Complete, Some(states)) if hung_left => Some(next_run(states, end.ended, isolate, tries)),
        (Ended::Memory, Some(states)) => Some(fresh_run(states, isolate, tries)),
        _ => None,
    };
    let mut hung_out = Vec::new();
    if let (Some(Next::Relaunch { order, isolate, stuck, .. }), Some(states)) = (next.as_mut(), end.states.as_deref()) {
        let (retry, out) = slow.settle(written, states, stuck);
        *isolate += retry.len();
        order.splice(0..0, retry);
        stuck.clear();
        hung_out = out;
    }
    let culprit = match &next {
        Some(Next::Relaunch { culprit, .. }) => *culprit,
        _ => None,
    };
    if matches!(&next, Some(Next::Relaunch { order, .. }) if order.is_empty()) {
        (next, end.ended) = (None, Ended::Complete);
    }
    AfterRun { next, culprit, hung_out, starved }
}

// Logs the blamed pipeline and saves it to crashed.bin when it crashed the driver.
pub(super) fn blame(
    game_id: &str,
    culprit: Option<Culprit>,
    written: &[Key],
    crashed: &mut Crashes,
    crashed_path: &Path,
    identity: &str,
) -> Result<Option<(Culprit, Key)>, String> {
    let Some((culprit, key)) = culprit.and_then(|c| Some((c, *written.get(c.index())?))) else {
        return Ok(None);
    };
    log::warn!("shaders: {game_id}: {}", culprit.note(&key));
    if matches!(culprit, Culprit::Crashes(_)) && crashed.skip.insert(key) {
        crashed.save(crashed_path, identity)?;
    }
    Ok(Some((culprit, key)))
}

// Adds pipelines that hung alone at the longest limit to crashed.bin, saving it only when any were new.
pub(super) fn skip_hung(
    game_id: &str,
    hung: &[Key],
    crashed: &mut Crashes,
    crashed_path: &Path,
    identity: &str,
) -> Result<(), String> {
    let added = hung.iter().filter(|key| crashed.skip.insert(**key)).count();
    if added > 0 {
        log::warn!(
            "shaders: {game_id}: {added} pipelines hung the graphics driver for over {}s on their own, so they are \
             skipped on this driver from now on",
            MAX_HUNG_MS / 1000
        );
        crashed.save(crashed_path, identity)?;
    }
    Ok(())
}

// Names the reason a run ended, for the job's message.
pub(super) fn ending(ended: Ended) -> &'static str {
    match ended {
        Ended::Removed => "the graphics driver lost its device",
        Ended::Hang => "the graphics driver kept hanging",
        Ended::Complete => "some pipelines hung the graphics driver",
        Ended::Memory => "the compiler grew too large",
        _ => "the shader compiler closed partway",
    }
}

// Builds the failure shown when a compile gives up, worded for what kept going wrong.
pub(super) fn gave_up(ended: Ended, culprits: usize, why: GiveUp) -> Failure {
    let detail = match (why, ended, culprits) {
        (GiveUp::Memory, ..) => format!(
            "the compiler kept outgrowing the PC's memory without finishing a pipeline, so the compile stopped; {AGAIN}"
        ),
        (GiveUp::Storm, _, n) => format!(
            "the graphics driver crashed on {n} pipelines, too large a share of this compile, so it stopped; {AGAIN} \
             past them"
        ),
        (_, Ended::Hang, _) => format!("the graphics driver kept hanging, so the compile stopped; {AGAIN}"),
        (_, _, 0) => "the graphics driver kept crashing, and no single pipeline could be blamed".into(),
        (_, _, 1) => format!("1 pipeline that crashes the graphics driver was skipped, but it kept crashing; {AGAIN}"),
        (_, _, n) => {
            format!("{n} pipelines that crash the graphics driver were skipped, but it kept crashing; {AGAIN}")
        }
    };
    let code = match (why, ended) {
        (GiveUp::Memory, _) => Code::CompilerCrashed,
        (_, Ended::Hang) => Code::DriverHung,
        _ => Code::DriverCrashed,
    };
    Failure::new(code, detail)
}

// ------------ Driver Resets ------------
// Windows stops the PC after five GPU resets within a minute, so a compile holds its next run while three device
// losses fall within the last minute.

// Returns how long to hold the next run while three device losses fall within a minute, or nothing.
pub(super) fn reset_pause(resets: &[i64], now: i64) -> Option<u64> {
    let recent: Vec<i64> = resets.iter().copied().filter(|at| now - at < RESET_WINDOW_MS).collect();
    if recent.len() < RESETS_ALLOWED {
        return None;
    }
    let oldest = recent[recent.len() - RESETS_ALLOWED];
    Some((oldest + RESET_WINDOW_MS - now).max(0) as u64)
}

// ------------ Crashed Pipelines ------------
// crashed.bin belongs to a driver, exe, API and AGS app: this driver's skip list, then an older driver's probes.
// Probes run alone first, and one that fails puts them all in the skip list. A complete compile drops the rest.
#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub(super) struct Crashes {
    pub(super) skip: HashSet<Key>,
    pub(super) probe: HashSet<Key>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kept {
    As,
    Rewrite,
    Remove,
}

#[derive(PartialEq, Eq, Debug)]
pub(super) enum Probed {
    Going,
    Failed(HashSet<Key>),
    Passed(usize),
}

impl Crashes {
    // Tells whether a pipeline is on this driver's skip list.
    pub(super) fn contains(&self, key: &Key) -> bool {
        self.skip.contains(key)
    }

    // Writes crashed.bin with the skip list and, while there is one, the probe list.
    pub(super) fn save(&self, path: &Path, identity: &str) -> Result<(), String> {
        let sections: Vec<&HashSet<Key>> = match self.probe.is_empty() {
            true => vec![&self.skip],
            false => vec![&self.skip, &self.probe],
        };
        write_key_file(path, &encode_keys(identity, &sections))
    }

    // Ends probing when a probe failed, skipping every probe, or when a complete compile passed them.
    pub(super) fn settle_probe(&mut self, failed: bool, complete: bool) -> Probed {
        match (self.probe.is_empty(), failed, complete) {
            (true, ..) | (false, false, false) => Probed::Going,
            (false, true, _) => {
                let probed = std::mem::take(&mut self.probe);
                self.skip.extend(probed.iter().copied());
                Probed::Failed(probed)
            }
            (false, false, true) => Probed::Passed(std::mem::take(&mut self.probe).len()),
        }
    }
}

// Tells whether a saved identity is the same target on another driver.
fn other_driver(saved: &str, identity: &str, caps: Caps) -> bool {
    let rest = |identity: &str| identity.split_once('|').map(|(_, rest)| format!("|{rest}"));
    match (rest(saved), rest(identity)) {
        (Some(saved), Some(now)) => same_target(&saved, &now, caps),
        _ => false,
    }
}

// Carries saved crash lists to this target, turning an old driver's into probes and dropping others.
pub(super) fn carried(saved: Option<(String, Crashes)>, identity: &str, caps: Caps) -> (Crashes, Kept) {
    match saved {
        Some((owner, crashes)) if same_target(&owner, identity, caps) => (crashes, Kept::As),
        Some((owner, Crashes { skip, probe })) if other_driver(&owner, identity, caps) => {
            let probe: HashSet<Key> = skip.into_iter().chain(probe).collect();
            let kept = if probe.is_empty() { Kept::Remove } else { Kept::Rewrite };
            (Crashes { skip: HashSet::new(), probe }, kept)
        }
        Some(_) => (Crashes::default(), Kept::Remove),
        None => (Crashes::default(), Kept::As),
    }
}

// Reads crashed.bin's identity, skip list and probe list, or nothing when it is missing or unreadable.
fn read_crashed(path: &Path) -> Option<(String, Crashes)> {
    let (identity, sections) = decode_keys(&std::fs::read(path).ok()?)?;
    let mut sections = sections.into_iter();
    let skip = sections.next()?;
    Some((identity, Crashes { skip, probe: sections.next().unwrap_or_default() }))
}

// Returns the crash lists for this target, rewriting or removing crashed.bin to match.
pub(super) fn crashed_for(path: &Path, identity: &str, caps: Caps) -> Crashes {
    let (crashes, kept) = carried(read_crashed(path), identity, caps);
    match kept {
        Kept::As => {}
        Kept::Rewrite => {
            let _ = crashes.save(path, identity);
        }
        Kept::Remove => {
            let _ = std::fs::remove_file(path);
        }
    }
    crashes
}

// Orders item indices with the probed pipelines first.
pub(super) fn probe_order(keys: &[Key], probe: &HashSet<Key>) -> Vec<usize> {
    let (first, rest): (Vec<usize>, Vec<usize>) = (0..keys.len()).partition(|at| probe.contains(&keys[*at]));
    first.into_iter().chain(rest).collect()
}

// Counts the probed pipelines at the front of the written keys, the ones that run alone.
pub(super) fn leading(written: &[Key], probe: &HashSet<Key>) -> usize {
    written.iter().take_while(|key| probe.contains(*key)).count()
}

// Tells whether any probed pipeline was refused, hung, suspected or blamed in this run.
pub(super) fn probe_failed(
    probe: &HashSet<Key>,
    written: &[Key],
    states: Option<&[u8]>,
    culprit: Option<Culprit>,
) -> bool {
    let probed = |at: usize| written.get(at).is_some_and(|key| probe.contains(key));
    let failed = |byte: &u8| matches!(State::from_byte(*byte), Some(State::Refused | State::Hung | State::Suspect));
    let alone = states.is_some_and(|states| states.iter().enumerate().any(|(at, byte)| probed(at) && failed(byte)));
    alone || culprit.is_some_and(|culprit| probed(culprit.index()))
}

// Drops probed items from a run order and returns how many suspects are left at its front.
pub(super) fn without_probed(
    order: Vec<usize>,
    suspects: usize,
    written: &[Key],
    probed: &HashSet<Key>,
) -> (Vec<usize>, usize) {
    let kept = |at: &usize| written.get(*at).is_none_or(|key| !probed.contains(key));
    let suspects = order.iter().take(suspects).filter(|at| kept(at)).count();
    (order.into_iter().filter(kept).collect(), suspects)
}

#[cfg(test)]
mod tests;
