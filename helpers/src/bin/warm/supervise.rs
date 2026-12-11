// ------------ Warm Supervision ------------
// Runs the replay workers over the pack's items and watches them for stops, a removed device, hung workers, devices
// that won't close and the memory budget, reporting progress twice a second and what the driver or the file has saved.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use peebify_helpers::common::{json_escape, wide};
use peebify_helpers::shaders::pack::{Key, Record};
use peebify_helpers::shaders::warm_states::{
    admitted, advance, after_hang, batch_len, first_unfinished, isolating, mark_every, outgrown, starved_alone, verdict,
    AfterHang, Batch, Budget, Growth, Held, Reason, Replay, State, StatesFile, Step, Verdict, Watched, PASS_MS,
};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D12::ID3D12Device;
use windows::Win32::Graphics::Dxgi::IDXGIAdapter1;
use windows::Win32::System::Threading::{
    OpenEventW, OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, SYNCHRONIZATION_SYNCHRONIZE,
};

use super::d3d12::{Ags, Commit};
use super::vulkan::Context;
use crate::warm::{emit, note, Backend};

const MAX_D3D11_DEVICES: usize = 4;
const PROGRESS_EVERY: u64 = 5;
const TOP_TALLIES: usize = 3;
const FIRST_REFUSED: usize = 20;
const NO_DEVICE: &str = "the graphics driver didn't create a device within 3 minutes";
const STARVED: &str = "a create ran out of memory beside others, so the compiler starts afresh where it was";
const NO_TURN: &str = "a worker couldn't make its device, so the next one takes its turn";
const LEFT_CLOSING: &str = "a worker's device didn't close within 3 minutes, so the worker was left behind";
const GATE_STEP: Duration = Duration::from_millis(20);
const MARK_STEP: Duration = Duration::from_millis(250);
const MARKS_QUEUED: usize = 4;
const SAVE_GAP: Duration = Duration::from_secs(30);
const MB: u64 = 1024 * 1024;

pub struct Signal(HANDLE);

impl Signal {
    // Opens the launcher's named stop event, or nothing when it does not exist.
    pub fn event(name: &str) -> Option<Signal> {
        let name = wide(name);
        unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) }
            .ok()
            .map(Signal)
    }

    // Opens the parent process so its exit can be seen, or nothing when it is gone.
    pub fn process(pid: u32) -> Option<Signal> {
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.ok().map(Signal)
    }

    // Tells whether the launcher has signalled that its window is on screen.
    pub fn is_set(&self) -> bool {
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for Signal {
    // Closes the event handle.
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

unsafe impl Send for Signal {}
unsafe impl Sync for Signal {}

// Returns how many workers to run, at most four for Direct3D 11 and never more than the items.
pub fn workers(pipelines: bool, threads: usize, total: usize) -> usize {
    let cap = if pipelines { threads } else { MAX_D3D11_DEVICES };
    threads.min(cap).min(total.max(1))
}

// Returns how many workers may take items at first, all of them when no easing is asked.
fn eased(eased: usize, workers: usize) -> usize {
    match eased {
        0 => workers,
        few => few.min(workers),
    }
}

// ------------ Shared Work ------------
// The pack's items and shaders, the states file, the next item, why the run ends, the clock and the counts. An item's
// state moves once and only a move counts, so a worker left behind can't count an item twice.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
enum Halt {
    Running = 0,
    Stopped = 1,
    Removed = 2,
    Hang = 3,
    Failed = 4,
    Memory = 5,
}

#[derive(Default)]
struct Failures {
    tally: HashMap<(Reason, u32), usize>,
    first: Vec<(usize, u32)>,
}

pub struct Run {
    pub items: Vec<Record<'static>>,
    pub blobs: HashMap<Key, &'static [u8]>,
    pub adapter: IDXGIAdapter1,
    pub pipelines: bool,
    pub vulkan: Option<Arc<Context>>,
    pub workers: usize,
    pub eased: usize,
    pub memory_mb: u64,
    pub below_normal: bool,
    pub isolate: usize,
    pub states: StatesFile,
    pub ags: Option<&'static Ags>,
    pub hung_ms: u64,
}

struct Shared {
    run: Run,
    next: AtomicUsize,
    allowed: AtomicUsize,
    lost: Mutex<Vec<usize>>,
    by_state: [AtomicUsize; State::COUNT],
    clock: AtomicU64,
    halt: AtomicU8,
    halt_at: AtomicU64,
    removed: AtomicBool,
    starved: AtomicBool,
    error: Mutex<Option<String>>,
    fatal: AtomicBool,
    failures: Mutex<Failures>,
}

impl Shared {
    // Returns how many items the run has.
    fn total(&self) -> usize {
        self.run.items.len()
    }

    // Returns the run clock in milliseconds.
    fn now(&self) -> u64 {
        self.clock.load(Ordering::Acquire)
    }

    // Hands out the next item index, or nothing once every item is taken.
    fn take(&self) -> Option<usize> {
        let index = self.next.fetch_add(1, Ordering::AcqRel);
        (index < self.total()).then_some(index)
    }

    // Tells whether some items have not been taken yet.
    fn work_left(&self) -> bool {
        self.next.load(Ordering::Acquire) < self.total()
    }

    // Waits in short steps until the seat may take items, the run halts or the work runs out.
    fn wait_turn(&self, seat: usize) {
        while !self.has_turn(seat) && !self.halted() && self.work_left() {
            std::thread::sleep(GATE_STEP);
        }
    }

    // Tells whether the memory budget lets this seat take items now.
    fn has_turn(&self, seat: usize) -> bool {
        admitted(seat, self.allowed.load(Ordering::Acquire), &self.lost.lock().expect("lock"))
    }

    // Records that the seat has no device, telling whether it is the first seat lost.
    fn lose(&self, seat: usize) -> bool {
        let mut lost = self.lost.lock().expect("lock");
        let first = lost.is_empty();
        if !lost.contains(&seat) {
            lost.push(seat);
        }
        first
    }

    // Returns how many seats were lost for want of a device.
    fn lost(&self) -> usize {
        self.lost.lock().expect("lock").len()
    }

    // Tells whether the run has been told to end.
    fn halted(&self) -> bool {
        self.halt.load(Ordering::Acquire) != Halt::Running as u8
    }

    // Ends the run for the given reason, keeping the first reason and when it came.
    fn halt(&self, why: Halt) {
        if self.halted() {
            return;
        }
        self.halt_at.store(self.now(), Ordering::Release);
        let _ = self.halt.compare_exchange(Halt::Running as u8, why as u8, Ordering::AcqRel, Ordering::Acquire);
    }

    // Returns why the run ended, or running while it goes on.
    fn why(&self) -> Halt {
        match self.halt.load(Ordering::Acquire) {
            1 => Halt::Stopped,
            2 => Halt::Removed,
            3 => Halt::Hang,
            4 => Halt::Failed,
            5 => Halt::Memory,
            _ => Halt::Running,
        }
    }

    // Returns the clock time the run was halted at, or nothing while it runs.
    fn stop_at(&self) -> Option<u64> {
        self.halted().then(|| self.halt_at.load(Ordering::Acquire))
    }

    // Notes once that the driver removed the device and ends the run for it.
    fn poison(&self, hr: u32) {
        if !self.removed.swap(true, Ordering::AcqRel) {
            note(&format!("the graphics driver removed the GPU device ({hr:#010x}), so this run ends here"));
        }
        self.halt(Halt::Removed);
    }

    // Tells whether the driver removed the device during the run.
    fn poisoned(&self) -> bool {
        self.removed.load(Ordering::Acquire)
    }

    // Keeps the first error and, when it is fatal, ends the run as failed.
    fn fail(&self, message: String, fatal: bool) {
        self.error.lock().expect("lock").get_or_insert(message);
        if fatal {
            self.fatal.store(true, Ordering::Release);
            self.halt(Halt::Failed);
        }
    }

    // Returns how many items have moved to the given state.
    fn of(&self, state: State) -> usize {
        self.by_state[state as usize].load(Ordering::Acquire)
    }

    // Notes once that a create ran out of memory beside others and ends the run for memory.
    fn starve(&self) {
        if !self.starved.swap(true, Ordering::AcqRel) {
            note(STARVED);
        }
        self.halt(Halt::Memory);
    }

    // Returns how many items have reached a final state.
    fn done(&self) -> usize {
        [State::Created, State::Refused, State::Unbuildable, State::Hung, State::Suspect, State::Starved]
            .into_iter()
            .chain([State::Unsupported])
            .map(|state| self.of(state))
            .sum()
    }

    // Formats the created, refused, unbuilt and hung counts for the event lines.
    fn line(&self) -> String {
        format!(
            r#""created":{},"refused":{},"unbuilt":{},"hung":{}"#,
            self.of(State::Created),
            self.of(State::Refused),
            self.of(State::Unbuildable) + self.of(State::Unsupported),
            self.of(State::Hung)
        )
    }

    // Returns every item's state from the states file, waiting for any it cannot read.
    fn states(&self) -> Vec<u8> {
        (0..self.total()).map(|at| self.run.states.get(at).unwrap_or(State::Waiting as u8)).collect()
    }

    // Moves the item to a state and counts it, telling whether it actually moved.
    fn mark(&self, index: usize, to: State) -> bool {
        let moved = self.run.states.set(index, to);
        if moved {
            self.by_state[to as usize].fetch_add(1, Ordering::AcqRel);
        }
        moved
    }

    // Records the item's outcome and tallies its failure, keeping the first refused items.
    fn settle(&self, index: usize, outcome: Replay) {
        if !self.mark(index, outcome.state()) {
            return;
        }
        if let Some(failure) = outcome.failure() {
            let mut noted = self.failures.lock().expect("lock");
            *noted.tally.entry(failure).or_default() += 1;
            if outcome.state() == State::Refused && noted.first.len() < FIRST_REFUSED {
                noted.first.push((index, failure.1));
            }
        }
    }
}

// ------------ Workers ------------
// A worker publishes each item in its slot before the driver gets it, so a hang names the right items.
// A create that ran out of memory beside others ends the run for memory, and closing a device is watched too.
#[derive(Default)]
struct Watch {
    what: Option<Watched>,
    since: u64,
    items: Vec<usize>,
    retired: bool,
    exited: bool,
}

struct Slot {
    watch: Mutex<Watch>,
    seat: usize,
}

impl Slot {
    // Publishes what the worker is doing, since when and on which items, telling whether it may go on.
    fn watch(&self, what: Watched, since: u64, items: &[usize]) -> bool {
        let mut watch = self.watch.lock().expect("lock");
        watch.what = Some(what);
        watch.since = since;
        watch.items.clear();
        watch.items.extend_from_slice(items);
        !watch.retired
    }

    // Marks the worker as resting, so it is never judged hung.
    fn rest(&self) {
        self.watch.lock().expect("lock").what = None;
    }

    // Tells whether the supervisor has left this worker behind.
    fn retired(&self) -> bool {
        self.watch.lock().expect("lock").retired
    }

    // Returns what a live worker is busy with, since when and on which items, or nothing.
    fn busy(&self) -> Option<(Watched, u64, Vec<usize>)> {
        let watch = self.watch.lock().expect("lock");
        match watch.what {
            Some(what) if !watch.retired && !watch.exited => Some((what, watch.since, watch.items.clone())),
            _ => None,
        }
    }

    // Leaves the worker behind, so anything it finishes later no longer counts.
    fn retire(&self) {
        self.watch.lock().expect("lock").retired = true;
    }

    // Tells whether the worker is neither left behind nor exited.
    fn live(&self) -> bool {
        let watch = self.watch.lock().expect("lock");
        !watch.retired && !watch.exited
    }
}

struct Leave(Arc<Slot>);

impl Drop for Leave {
    // Marks the worker's slot as exited.
    fn drop(&mut self) {
        self.0.watch.lock().expect("lock").exited = true;
    }
}

struct Closing<'a>(&'a Shared, &'a Slot);

impl Drop for Closing<'_> {
    // Starts watching the worker's device close, like its creation.
    fn drop(&mut self) {
        self.1.watch(Watched::Closing, self.0.now(), &[]);
    }
}

struct LastCreates<'a>(&'a Shared);

impl Drop for LastCreates<'_> {
    // Lets d3dscache.dll flush again once the run halted or no item is left to take.
    fn drop(&mut self) {
        if self.0.halted() || !self.0.work_left() {
            super::warm::flush_again();
        }
    }
}

// Makes the worker's device, then replays items in its turn until the work runs out or the run halts.
fn worker(shared: Arc<Shared>, slot: Arc<Slot>) {
    let _leave = Leave(Arc::clone(&slot));
    let run = &shared.run;
    if shared.halted() {
        return;
    }
    slot.watch(Watched::Device, shared.now(), &[]);
    let mut backend = match Backend::new(run) {
        Ok(backend) => backend,
        Err(e) => {
            if shared.lose(slot.seat) && !shared.halted() {
                note(NO_TURN);
            }
            return shared.fail(e, false);
        }
    };
    let _last = LastCreates(&shared);
    let _closing = Closing(&shared, &slot);
    if slot.retired() {
        return;
    }
    slot.rest();
    let mut batch = Batch::default();
    loop {
        shared.wait_turn(slot.seat);
        let next = if shared.halted() { None } else { shared.take() };
        if let Some(index) = next {
            run.states.set(index, State::Running);
            if !slot.watch(Watched::Items, shared.now(), &[index]) {
                return;
            }
            let outcome = backend.replay(&run.items[index], &run.blobs);
            if slot.retired() {
                return;
            }
            if let Some((index, failed)) = batch.submit(index, outcome) {
                let lost = backend.lost();
                if let Some(hr) = lost {
                    shared.poison(hr);
                }
                if lost.is_some() || shared.poisoned() {
                    shared.mark(index, State::Suspect);
                } else {
                    shared.settle(index, failed);
                    if matches!(failed, Replay::Starved(..)) && !starved_alone(index, run.isolate, run.workers) {
                        shared.starve();
                    }
                }
            }
            let room = batch.len() < batch_len(run.pipelines, index, run.isolate);
            if room && !shared.halted() && shared.work_left() {
                slot.rest();
                continue;
            }
        }
        if !batch.is_empty() && !confirm(&shared, &slot, &mut backend, &mut batch) {
            return;
        }
        if next.is_none() {
            return;
        }
        slot.rest();
    }
}

// Confirms the worker's batch with the driver and marks its items, telling whether the device survived.
fn confirm(shared: &Shared, slot: &Slot, backend: &mut Backend, batch: &mut Batch) -> bool {
    if !slot.watch(Watched::Items, shared.now(), batch.items()) {
        return false;
    }
    let lost = backend.confirm(&|| slot.retired());
    if slot.retired() {
        return false;
    }
    if let Some(hr) = lost {
        shared.poison(hr);
    }
    let (items, to) = batch.confirm(lost.is_some());
    for index in items {
        shared.mark(index, to);
    }
    lost.is_none()
}

// ------------ Commit Marks ------------
// On AMD's Direct3D 12 a thread of its own commits as items finish, since a commit may block in the driver; a Vulkan
// run saves Unity's cache file instead, at most every 30 seconds. Each mark names the first item not yet final.
pub enum Keeper {
    Commit(ID3D12Device),
    Save(Arc<Context>, PathBuf),
}

type Kept = Arc<Mutex<Option<Keeper>>>;

// Commits or saves the cache as items finish and reports each saved mark in order until the keeper is taken back.
fn mark(shared: Arc<Shared>, keeper: Kept) {
    let every = mark_every(shared.total());
    let (mut queued, mut last_done, mut last_at) = (VecDeque::<(usize, Commit)>::new(), 0, 0);
    let mut last_save = Instant::now();
    loop {
        std::thread::sleep(MARK_STEP);
        while queued.front().is_some_and(|(_, commit)| commit.saved(0)) {
            if let Some((at, _)) = queued.pop_front() {
                emit(&format!(r#"{{"event":"written","at":{at}}}"#));
            }
        }
        let kept = keeper.lock().expect("lock");
        let Some(kept) = kept.as_ref() else {
            return;
        };
        let done = shared.done();
        let resting = matches!(kept, Keeper::Save(..)) && last_save.elapsed() < SAVE_GAP;
        if shared.halted() || done < last_done + every || queued.len() >= MARKS_QUEUED || resting {
            continue;
        }
        let at = first_unfinished(&shared.states());
        if at <= last_at {
            continue;
        }
        match kept {
            Keeper::Commit(device) => match Commit::start(device) {
                Ok(commit) => queued.push_back((at, commit)),
                Err(hr) => {
                    note(&format!("the graphics driver couldn't commit its cache ({hr:#010x}), so marking ends here"));
                    return;
                }
            },
            Keeper::Save(context, path) => match context.save(path) {
                Ok(()) => {
                    emit(&format!(r#"{{"event":"written","at":{at}}}"#));
                    last_save = Instant::now();
                }
                Err(why) => {
                    note(&format!("the pipeline cache couldn't be saved ({why}), so marking ends here"));
                    return;
                }
            },
        }
        (last_done, last_at) = (done, at);
    }
}

// Starts the marking thread when there is a keeper, noting when it cannot start.
fn start_marking(shared: &Arc<Shared>, keeper: &Kept) {
    if keeper.lock().expect("lock").is_none() {
        return;
    }
    let (on, with) = (Arc::clone(shared), Arc::clone(keeper));
    if let Err(e) = std::thread::Builder::new().spawn(move || mark(on, with)) {
        note(&format!("the compile can't mark what the driver has saved ({e}), so only its last commit counts"));
    }
}

// ------------ The Supervisor ------------
// Every pass advances the clock, judges busy workers, weighs memory and reports progress every fifth time.
// A hung worker is left behind and replaced, and no worker starts after an early stop.
struct Crew {
    slots: Vec<Arc<Slot>>,
    replaced: usize,
}

impl Crew {
    // Starts a worker in the seat, ending the run for memory when no other worker is left.
    fn hire(&mut self, shared: &Arc<Shared>, seat: usize) {
        let slot = Arc::new(Slot { watch: Mutex::default(), seat });
        let (on, at) = (Arc::clone(shared), Arc::clone(&slot));
        match std::thread::Builder::new().spawn(move || worker(on, at)) {
            Ok(_) => self.slots.push(slot),
            Err(e) => {
                shared.lose(seat);
                let alone = !self.slots.iter().any(|slot| slot.live());
                let then = match alone {
                    true => "the compiler starts afresh with fewer workers",
                    false => "the next one takes its turn",
                };
                note(&format!("Windows couldn't start a compile worker ({e}), so {then}"));
                if alone {
                    shared.halt(Halt::Memory);
                }
            }
        }
    }

    // Judges each busy worker, marking hung or left items and replacing hung workers while it may.
    fn judge(&mut self, shared: &Arc<Shared>, clock: u64) {
        let stop = shared.stop_at();
        let poisoned = shared.poisoned();
        let mut hung = Vec::new();
        for slot in &self.slots {
            let Some((what, since, items)) = slot.busy() else {
                continue;
            };
            if poisoned {
                for index in &items {
                    shared.mark(*index, State::Suspect);
                }
            }
            let judged = verdict(what, since, clock, stop, shared.run.hung_ms);
            if judged != Verdict::Fine && what != Watched::Items {
                if let Some(ags) = shared.run.ags {
                    ags.abandon();
                }
            }
            if judged == Verdict::Left && what == Watched::Closing && stop.is_none() {
                note(LEFT_CLOSING);
            }
            let to = match judged {
                Verdict::Fine => continue,
                Verdict::Hung => Some(State::Hung),
                Verdict::Left if shared.why() == Halt::Memory => None,
                Verdict::Left => Some(State::Left),
                Verdict::NoDevice => {
                    slot.retire();
                    shared.fail(NO_DEVICE.into(), true);
                    continue;
                }
            };
            slot.retire();
            if let Some(to) = to {
                for index in &items {
                    shared.mark(*index, to);
                }
            }
            if to == Some(State::Hung) {
                hung.push(slot.seat);
                note(&format!(
                    "the graphics driver spent over {}s on items {items:?}, so they count as hung and the worker was \
                     left behind",
                    shared.run.hung_ms / 1000
                ));
            }
        }
        for seat in hung {
            match after_hang(self.replaced, shared.work_left()) {
                AfterHang::Replace => {
                    self.replaced += 1;
                    self.hire(shared, seat);
                }
                AfterHang::Carry => {}
                AfterHang::End => shared.halt(Halt::Hang),
            }
        }
    }
}

pub struct Outcome {
    pub done: usize,
    pub counts: String,
    pub seconds: f64,
    pub ended: &'static str,
    pub error: Option<String>,
    pub fatal: bool,
    pub top: Vec<((Reason, u32), usize)>,
    pub first: Vec<(usize, u32)>,
    pub peak_mb: u64,
    pub budget_mb: u64,
    pub allowed: usize,
}

// ------------ Memory ------------
// What the helper holds in private memory, the PC's memory with what is free of it and of its commit, and how a change
// of the budget's workers is told to the launcher.

// Returns the helper's private memory in megabytes, or zero when it cannot be read.
fn private_mb() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let read = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&mut counters as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            counters.cb,
        )
    };
    if read == 0 {
        0
    } else {
        counters.PrivateUsage as u64 / MB
    }
}

// Returns the PC's total and free memory and its free commit in megabytes, zeros on failure.
fn pc_memory_mb() -> (u64, u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status = MEMORYSTATUSEX { dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    match unsafe { GlobalMemoryStatusEx(&mut status) } {
        0 => (0, 0, 0),
        _ => (status.ullTotalPhys / MB, status.ullAvailPhys / MB, status.ullAvailPageFile / MB),
    }
}

// Tells the launcher why the memory budget changed how many workers take items.
fn memory_note(step: Step, used: u64, budget: &Budget, free_mb: u64) {
    let what = match step {
        Step::Drop => "over its memory budget, so one worker fewer takes items",
        Step::Rise => "well under its memory budget, so one worker more takes items",
        _ => "over its memory budget, but fewer workers freed nothing, so the excess counts as the driver's",
    };
    let message = format!(
        "the compile is {what}: {used} MB used, {} MB budget, {} MB kept by the driver, {free_mb} MB free, {} of {} \
         workers",
        budget.budget, budget.kept, budget.allowed, budget.threads
    );
    emit(&format!(r#"{{"event":"memory","message":"{}"}}"#, json_escape(&message)));
}

struct Memory {
    base: u64,
    peak: u64,
    budget: Option<Budget>,
    budget_mb: u64,
    low_since: Option<u64>,
    growth: Growth,
    lost: usize,
}

impl Memory {
    // Starts the memory watch from the helper's current use, with a budget only for one pipeline per create.
    fn start(run: &Run) -> Memory {
        let budget = (run.pipelines && run.memory_mb > 0)
            .then(|| Budget::new(run.memory_mb, run.workers, 0).eased(eased(run.eased, run.workers)));
        let growth = Growth::default();
        Memory { base: private_mb(), peak: 0, budget, budget_mb: run.memory_mb, low_since: None, growth, lost: 0 }
    }

    // Weighs memory for one pass and adjusts the workers, telling whether the run must start afresh.
    fn pass(&mut self, clock: u64, allowed: &AtomicUsize, done: usize, lost: usize) -> bool {
        if let Some(budget) = self.budget.as_mut().filter(|_| lost > self.lost) {
            for _ in self.lost..lost {
                budget.lose();
            }
            allowed.store(budget.allowed, Ordering::Release);
        }
        self.lost = self.lost.max(lost);
        let used = private_mb().saturating_sub(self.base);
        self.peak = self.peak.max(used);
        let (total, free, commit) = pc_memory_mb();
        self.low_since = match total > 0 && free < total / 16 {
            true => Some(self.low_since.unwrap_or(clock)),
            false => None,
        };
        let held = Held {
            used_mb: used,
            budget_mb: self.budget_mb,
            free_mb: free,
            commit_mb: commit,
            total_mb: total,
            low_for_ms: self.low_since.map_or(0, |since| clock.saturating_sub(since)),
            growing: self.growth.growing(clock, used),
            done,
        };
        if outgrown(&held) {
            note(&format!(
                "the compiler grew to {used} MB ({free} MB of {total} MB free, {commit} MB of commit left), so it \
                 starts afresh where it was"
            ));
            return true;
        }
        if let Some(budget) = self.budget.as_mut() {
            let step = budget.tick(clock, used, free < total / 8);
            if step != Step::None {
                allowed.store(budget.allowed, Ordering::Release);
                memory_note(step, used, budget, free);
            }
        }
        false
    }
}

// Runs the workers to the end under supervision and returns the counts, failures and how the run ended.
pub fn run(run: Run, stop: &[Signal], keeper: Option<Keeper>) -> Outcome {
    let (workers, allowed) = (run.workers, eased(run.eased, run.workers));
    let mut memory = Memory::start(&run);
    let shared = Arc::new(Shared {
        run,
        next: AtomicUsize::new(0),
        allowed: AtomicUsize::new(allowed),
        lost: Mutex::new(Vec::new()),
        by_state: Default::default(),
        clock: AtomicU64::new(0),
        halt: AtomicU8::new(Halt::Running as u8),
        halt_at: AtomicU64::new(0),
        removed: AtomicBool::new(false),
        starved: AtomicBool::new(false),
        error: Mutex::new(None),
        fatal: AtomicBool::new(false),
        failures: Mutex::new(Failures::default()),
    });
    let total = shared.total();
    let mut crew = Crew { slots: Vec::new(), replaced: 0 };
    if stop.iter().any(Signal::is_set) {
        shared.halt(Halt::Stopped);
    }
    let mut released = !isolating(0, shared.run.isolate);
    let first = if released { workers } else { 1 };
    for seat in 0..if shared.halted() { 0 } else { first } {
        crew.hire(&shared, seat);
    }
    let keeper: Kept = Arc::new(Mutex::new(keeper));
    start_marking(&shared, &keeper);
    let (mut clock, mut passes, mut last_pass) = (0u64, 0u64, Instant::now());
    let (mut last_done, mut last_clock, mut rate) = (0usize, 0u64, 0.0f64);
    loop {
        std::thread::sleep(Duration::from_millis(PASS_MS));
        let now = Instant::now();
        clock = advance(clock, now.saturating_duration_since(last_pass).as_millis() as u64);
        last_pass = now;
        shared.clock.store(clock, Ordering::Release);
        if stop.iter().any(Signal::is_set) {
            shared.halt(Halt::Stopped);
        }
        crew.judge(&shared, clock);
        let next = shared.next.load(Ordering::Acquire);
        if !released && !isolating(next, shared.run.isolate) && shared.work_left() && !shared.halted() {
            released = true;
            for seat in 1..workers {
                crew.hire(&shared, seat);
            }
        }
        if memory.pass(clock, &shared.allowed, shared.done(), shared.lost()) {
            shared.halt(Halt::Memory);
        }
        passes += 1;
        if passes % PROGRESS_EVERY == 0 && clock > last_clock {
            let done = shared.done();
            let instant = done.saturating_sub(last_done) as f64 * 1000.0 / (clock - last_clock) as f64;
            rate = if rate == 0.0 { instant } else { rate * 0.7 + instant * 0.3 };
            (last_done, last_clock) = (done, clock);
            emit(&format!(
                concat!(
                    r#"{{"event":"progress","done":{},"total":{},{},"workers":{},"threads":{},"#,
                    r#""rate":{:.1}}}"#
                ),
                done,
                total,
                shared.line(),
                shared.allowed.load(Ordering::Acquire),
                workers,
                rate
            ));
        }
        if !crew.slots.iter().any(|slot| slot.live()) {
            break;
        }
    }
    keeper.lock().expect("lock").take();

    let why = shared.why();
    let in_flight = if shared.poisoned() { State::Suspect } else { State::Left };
    for index in 0..total {
        match shared.run.states.get(index).and_then(State::from_byte) {
            Some(State::Running) if why != Halt::Memory => {
                shared.mark(index, in_flight);
            }
            Some(State::Waiting) if why != Halt::Running => {
                shared.mark(index, State::Left);
            }
            _ => {}
        }
    }
    let Failures { tally, first } = std::mem::take(&mut *shared.failures.lock().expect("lock"));
    let mut top: Vec<_> = tally.into_iter().collect();
    top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0 .0.code().cmp(b.0 .0.code())).then(a.0 .1.cmp(&b.0 .1)));
    top.truncate(TOP_TALLIES);
    let done = shared.done();
    let error = shared.error.lock().expect("lock").take();
    let ended = match why {
        Halt::Stopped if done < total => "stopped",
        Halt::Removed => "removed",
        Halt::Hang => "hang",
        Halt::Memory => "memory",
        _ => "complete",
    };
    Outcome {
        done,
        counts: shared.line(),
        seconds: clock as f64 / 1000.0,
        ended,
        error,
        fatal: shared.fatal.load(Ordering::Acquire),
        top,
        first,
        peak_mb: memory.peak,
        budget_mb: memory.budget.map_or(0, |budget| budget.budget),
        allowed: shared.allowed.load(Ordering::Acquire),
    }
}
