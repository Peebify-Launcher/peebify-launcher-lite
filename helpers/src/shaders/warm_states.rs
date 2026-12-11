// ------------ Warm Helper Rules ------------
// The warm helper's testable rules, shared with the launcher: command line, exit codes, AGS and the states file.
// Also D3D11 items, isolating suspects, run order, taking turns, what the driver saved, the watchdog and batches.

#[cfg(windows)]
use core::sync::atomic::{AtomicU8, Ordering};
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;

use super::d3d12::{InputElement, NONE};
use super::dxbc::{self, primitive, Binding, Container, Element, Stage};
use super::pack::{Key, Record};
#[cfg(windows)]
use super::Mapped;

// ------------ Warm Memory Rules ------------
// The warm helper's memory rules: the budget that holds workers back in a D3D12 run, and when a compiler that keeps
// growing ends its run to be started afresh.
mod memory {
    // ------------ Memory Budget ------------
    // A D3D12 run keeps its memory growth under budget by running fewer workers, and low memory never removes one.
    // A run started again after its memory ran out begins eased, on the few workers the launcher names.
    pub const BUDGET_STEP_MS: u64 = 5_000;
    pub const BUDGET_SETTLE_MS: u64 = 30_000;

    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Step {
        None,
        Drop,
        Rise,
        Keep,
    }

    #[derive(Clone, Debug)]
    pub struct Budget {
        pub budget: u64,
        pub threads: usize,
        pub allowed: usize,
        pub kept: u64,
        last_change: u64,
        last_step: Step,
        drop_used: u64,
        over_since: Option<u64>,
    }

    impl Budget {
        // Starts a budget with every worker allowed and nothing kept over it.
        pub fn new(budget: u64, threads: usize, now: u64) -> Budget {
            Budget {
                budget,
                threads,
                allowed: threads,
                kept: 0,
                last_change: now,
                last_step: Step::None,
                drop_used: 0,
                over_since: None,
            }
        }

        // Starts the run on only the few workers given, at least one and at most all.
        pub fn eased(mut self, workers: usize) -> Budget {
            self.allowed = workers.clamp(1, self.threads.max(1));
            self
        }

        // Takes a worker that never got going out of the count, keeping at least one.
        pub fn lose(&mut self) {
            self.threads = self.threads.saturating_sub(1).max(1);
            self.allowed = self.allowed.min(self.threads);
        }

        // Gives the memory limit, the budget plus whatever growth the run has been allowed to keep.
        pub fn limit(&self) -> u64 {
            self.budget + self.kept
        }

        // Steps the worker count down while over budget and up when well under, giving what it changed.
        pub fn tick(&mut self, now: u64, used: u64, low: bool) -> Step {
            let limit = self.limit();
            if used <= limit {
                self.over_since = None;
            } else {
                self.over_since.get_or_insert(now);
            }
            let quiet = now.saturating_sub(self.last_change);
            let may_rise = used + self.budget / 5 < limit && !low && self.allowed < self.threads;
            let step = match self.over_since {
                Some(over) => {
                    let useless = self.last_step == Step::Drop
                        && over <= self.last_change
                        && quiet > BUDGET_STEP_MS
                        && used >= self.drop_used;
                    let alone = self.allowed == 1 && now.saturating_sub(over.max(self.last_change)) > BUDGET_SETTLE_MS;
                    if useless || alone {
                        self.kept = used.saturating_sub(self.budget * 7 / 10);
                        self.over_since = None;
                        if useless && !low {
                            self.allowed = (self.allowed + 1).min(self.threads);
                        }
                        Step::Keep
                    } else if self.allowed > 1 && quiet > BUDGET_STEP_MS {
                        self.allowed -= 1;
                        self.drop_used = used;
                        Step::Drop
                    } else {
                        Step::None
                    }
                }
                None if may_rise && quiet > BUDGET_SETTLE_MS => {
                    self.allowed += 1;
                    Step::Rise
                }
                None => Step::None,
            };
            if step != Step::None {
                (self.last_step, self.last_change) = (step, now);
            }
            step
        }
    }

    // ------------ Outgrown ------------
    // A compiler that has grown 1 GB ends its run at once past six tenths of the PC's memory, or its budget if more.
    // Once it finished something, twice its budget or a PC nearly out of memory while it still grows also ends it.
    pub const LOW_MEMORY_MS: u64 = 10_000;
    pub const OUTGROWN_MB: u64 = 1024;
    pub const GROWTH_WINDOW_MS: u64 = 300_000;
    pub const GROWTH_MB: u64 = 64;

    #[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
    pub struct Held {
        pub used_mb: u64,
        pub budget_mb: u64,
        pub free_mb: u64,
        pub commit_mb: u64,
        pub total_mb: u64,
        pub low_for_ms: u64,
        pub growing: bool,
        pub done: usize,
    }

    // Tells whether free memory and free commit are both over a quarter of the PC's memory plus 1 GB.
    pub fn plentiful(free_mb: u64, commit_mb: u64, total_mb: u64) -> bool {
        let room = total_mb / 4 + 1024;
        total_mb > 0 && free_mb > room && commit_mb > room
    }

    // Tells whether a compiler has grown enough that its run should end to be started afresh.
    pub fn outgrown(held: &Held) -> bool {
        if held.used_mb < OUTGROWN_MB {
            return false;
        }
        let known = held.total_mb > 0;
        if known && held.used_mb > (held.total_mb * 6 / 10).max(held.budget_mb) {
            return true;
        }
        if held.done == 0 {
            return false;
        }
        let nearly_out = known && held.free_mb < held.total_mb / 16 && held.low_for_ms >= LOW_MEMORY_MS;
        let over = held.budget_mb > 0 && held.used_mb > held.budget_mb * 2;
        (nearly_out && held.growing) || (over && !plentiful(held.free_mb, held.commit_mb, held.total_mb))
    }

    #[derive(Default)]
    pub struct Growth {
        earlier: u64,
        later: u64,
        marked: u64,
    }

    impl Growth {
        // Tells whether the compiler holds clearly more than it did five to ten minutes earlier.
        pub fn growing(&mut self, now: u64, used_mb: u64) -> bool {
            if now.saturating_sub(self.marked) >= GROWTH_WINDOW_MS {
                (self.earlier, self.later, self.marked) = (self.later, used_mb, now);
            }
            used_mb > self.earlier + GROWTH_MB
        }
    }

    // ------------ Out Of Memory ------------
    // A create the runtime or driver had no memory for is starved, not refused. Beside other items it ends the run, so
    // a fresh process tries it alone; starved alone (isolated, or the only worker's) it is left for the next compile.
    pub const E_OUTOFMEMORY: u32 = 0x8007_000E;
    pub const NOT_ENOUGH_MEMORY: u32 = 0x8007_0008;
    pub const COMMITMENT_LIMIT: u32 = 0x8007_05AF;

    // Tells whether an HRESULT means the runtime or driver ran out of memory.
    pub fn out_of_memory(hr: u32) -> bool {
        matches!(hr, E_OUTOFMEMORY | NOT_ENOUGH_MEMORY | COMMITMENT_LIMIT)
    }

    // Tells whether a starved item was isolated or on the only worker, so it waits for the next compile.
    pub fn starved_alone(index: usize, isolate: usize, workers: usize) -> bool {
        index < isolate || workers <= 1
    }

    #[cfg(test)]
    mod tests {
        use super::super::PASS_MS;
        use super::*;

        fn held(used_mb: u64, budget_mb: u64, free_mb: u64, total_mb: u64) -> Held {
            Held { used_mb, budget_mb, free_mb, commit_mb: free_mb, total_mb, low_for_ms: 0, growing: true, done: 10 }
        }

        #[test]
        fn a_compiler_past_twice_its_budget_starts_afresh_unless_the_pc_has_plenty_of_memory_free() {
            assert!(!outgrown(&held(4_000, 6_144, 6_000, 32_000)), "well within its budget");
            assert!(outgrown(&held(13_000, 6_144, 6_000, 32_000)), "past twice its budget on a PC running short");
            assert!(!outgrown(&held(13_000, 6_144, 12_000, 32_000)), "over a quarter plus 1 GB is still free");
            let no_commit = Held { commit_mb: 5_000, ..held(13_000, 6_144, 12_000, 32_000) };
            assert!(outgrown(&no_commit), "free memory but little commit left");
            assert!(
                !outgrown(&Held { done: 0, ..held(13_000, 6_144, 6_000, 32_000) }),
                "not before it finished something"
            );
            assert!(!outgrown(&held(900, 400, 100, 32_000)), "it hasn't grown a gigabyte");
            assert!(outgrown(&held(13_000, 6_144, 0, 0)), "an unknown total can't say there is plenty");
            assert!(plentiful(9_025, 9_025, 32_000) && !plentiful(9_024, 9_025, 32_000) && !plentiful(1, 1, 0));
        }

        #[test]
        fn a_pc_nearly_out_of_memory_starts_a_compiler_afresh_only_while_it_still_grows() {
            let low = |low_for_ms: u64, growing: bool| Held { low_for_ms, growing, ..held(2_000, 0, 1_000, 32_000) };
            assert!(!outgrown(&low(LOW_MEMORY_MS - 1, true)), "low memory for under 10s");
            assert!(outgrown(&low(LOW_MEMORY_MS, true)), "the PC is nearly out of memory");
            assert!(
                !outgrown(&low(LOW_MEMORY_MS, false)),
                "another program holds the memory, so a restart frees nothing"
            );
            assert!(!outgrown(&Held { total_mb: 0, ..low(LOW_MEMORY_MS, true) }), "an unknown total says nothing");
            assert!(!outgrown(&Held { free_mb: 2_000, ..low(LOW_MEMORY_MS, true) }), "a sixteenth is free");
        }

        #[test]
        fn a_compiler_past_six_tenths_of_the_pcs_memory_starts_afresh_whatever_else_holds() {
            let huge = Held { done: 0, ..held(20_000, 6_144, 11_000, 32_000) };
            assert!(outgrown(&huge), "even with plenty free and nothing finished");
            assert!(!outgrown(&held(19_000, 6_144, 12_000, 32_000)), "under six tenths with plenty free");
            assert!(!outgrown(&held(20_000, 24_000, 11_000, 32_000)), "a budget set above six tenths is the ceiling");
            assert!(outgrown(&held(24_001, 24_000, 7_000, 32_000)));
        }

        #[test]
        fn a_compiler_is_growing_while_it_holds_more_than_five_to_ten_minutes_earlier() {
            let mut growth = Growth::default();
            assert!(growth.growing(1_000, 2_000), "a young compiler grew from nothing");
            assert!(!growth.growing(2_000, GROWTH_MB), "but not by a few megabytes");
            assert!(growth.growing(GROWTH_WINDOW_MS, 3_000), "five minutes in it is compared with its start");
            assert!(growth.growing(GROWTH_WINDOW_MS * 2, 3_500), "ten minutes in, with what it held at five");
            assert!(!growth.growing(GROWTH_WINDOW_MS * 2 + 1_000, 3_000 + GROWTH_MB), "it stopped growing");
            assert!(growth.growing(GROWTH_WINDOW_MS * 2 + 2_000, 3_100));
            assert!(!growth.growing(GROWTH_WINDOW_MS * 3, 3_500), "level with ten minutes in");
        }

        #[test]
        fn a_create_without_memory_is_starved_and_only_one_made_alone_is_left_for_the_next_compile() {
            assert!(
                out_of_memory(E_OUTOFMEMORY) && out_of_memory(NOT_ENOUGH_MEMORY) && out_of_memory(COMMITMENT_LIMIT)
            );
            assert!(!out_of_memory(0x8007_0057) && !out_of_memory(0x887A_0005) && !out_of_memory(0));
            assert!(starved_alone(1, 2, 16), "an isolated item ran on its own");
            assert!(!starved_alone(2, 2, 16), "beside others the PC may just have been short");
            assert!(starved_alone(9, 0, 1), "the only worker's item");
        }

        fn run_budget(
            budget: &mut Budget,
            from: u64,
            to: u64,
            used: impl Fn(u64) -> u64,
            low: bool,
        ) -> Vec<(u64, Step)> {
            let mut steps = Vec::new();
            let mut now = from;
            while now <= to {
                match budget.tick(now, used(now), low) {
                    Step::None => {}
                    step => steps.push((now, step)),
                }
                now += PASS_MS;
            }
            steps
        }

        #[test]
        fn a_run_over_its_budget_drops_a_worker_after_5s_and_undoes_a_drop_that_freed_nothing() {
            let mut budget = Budget::new(6_000, 20, 0);
            assert_eq!(run_budget(&mut budget, 100, 5_000, |_| 6_500, false), [], "nothing changes in the first 5s");
            assert_eq!(run_budget(&mut budget, 5_100, 5_100, |_| 6_500, false), [(5_100, Step::Drop)]);
            assert_eq!(budget.allowed, 19);
            assert_eq!(
                run_budget(&mut budget, 5_200, 10_100, |_| 7_200, false),
                [],
                "5s go by before the drop is judged"
            );
            assert_eq!(run_budget(&mut budget, 10_200, 10_200, |_| 7_200, false), [(10_200, Step::Keep)]);
            assert_eq!((budget.allowed, budget.kept, budget.limit()), (20, 3_000, 9_000), "kept = 7200 - 0.7 x 6000");
            assert_eq!(run_budget(&mut budget, 10_300, 60_000, |_| 7_200, false), [], "now under its limit");
        }

        #[test]
        fn a_drop_that_freed_memory_stays_and_the_next_comes_5s_later() {
            let mut budget = Budget::new(6_000, 20, 0);
            let falling = |now: u64| if now <= 5_100 { 8_000 } else { 7_500 };
            let steps = run_budget(&mut budget, 100, 10_200, falling, false);
            assert_eq!(steps, [(5_100, Step::Drop), (10_200, Step::Drop)]);
            assert_eq!((budget.allowed, budget.kept), (18, 0));
        }

        #[test]
        fn low_memory_never_takes_a_worker_away_and_only_holds_one_back() {
            let mut budget = Budget::new(6_000, 20, 0);
            assert_eq!(run_budget(&mut budget, 100, 120_000, |_| 2_000, true), [], "under its budget nothing changes");
            assert_eq!(budget.tick(130_000, 6_500, false), Step::Drop);
            assert_eq!(run_budget(&mut budget, 130_100, 200_000, |_| 1_000, true), [], "a low PC gets no worker back");
            let back = run_budget(&mut budget, 200_100, 200_100, |_| 1_000, false);
            assert_eq!((back, budget.allowed), (vec![(200_100, Step::Rise)], 20));

            let mut held = Budget::new(6_000, 20, 0);
            run_budget(&mut held, 100, 5_100, |_| 6_500, true);
            assert_eq!(run_budget(&mut held, 5_200, 10_200, |_| 6_500, true), [(10_200, Step::Keep)]);
            assert_eq!(
                (held.allowed, held.kept),
                (19, 2_300),
                "a useless drop counts the excess but a low PC keeps it"
            );
        }

        #[test]
        fn memory_the_driver_keeps_climbing_never_leaves_the_run_on_one_worker() {
            let mut budget = Budget::new(6_000, 20, 0);
            let (mut fewest, mut keeps, mut now) = (20, 0, 0);
            while now < 3_600_000 {
                now += PASS_MS;
                keeps += usize::from(budget.tick(now, 5_000 + now / 100, false) == Step::Keep);
                fewest = fewest.min(budget.allowed);
            }
            assert!(keeps > 1, "each useless drop is undone");
            assert_eq!(fewest, 19, "an hour of climbing never takes more than one worker away");
        }

        #[test]
        fn an_eased_run_starts_on_the_workers_it_is_given_and_gets_the_rest_back_while_memory_allows() {
            let mut budget = Budget::new(6_000, 16, 0).eased(2);
            assert_eq!(budget.allowed, 2);
            let steps = run_budget(&mut budget, 100, 61_000, |_| 1_000, false);
            assert_eq!(steps, [(30_100, Step::Rise), (60_200, Step::Rise)], "one more every 30s well under its budget");
            assert_eq!(
                run_budget(&mut budget, 61_100, 200_000, |_| 5_500, false),
                [],
                "none while it is near its budget"
            );
            assert_eq!(budget.allowed, 4);
            assert_eq!(Budget::new(6_000, 4, 0).eased(9).allowed, 4, "never more than its threads");
            assert_eq!(Budget::new(6_000, 4, 0).eased(0).allowed, 1);
        }

        #[test]
        fn a_worker_that_never_got_going_leaves_the_budgets_count() {
            let mut eased = Budget::new(6_000, 4, 0).eased(1);
            eased.lose();
            assert_eq!((eased.threads, eased.allowed), (3, 1), "the next seat takes the lost one's turn");
            let mut full = Budget::new(6_000, 4, 0);
            full.lose();
            assert_eq!((full.threads, full.allowed), (3, 3), "no worker counted that isn't there");
            let mut one = Budget::new(6_000, 1, 0);
            one.lose();
            assert_eq!((one.threads, one.allowed), (1, 1));
        }

        #[test]
        fn a_worker_comes_back_after_30s_well_under_the_limit() {
            let mut budget = Budget::new(6_000, 4, 0);
            run_budget(&mut budget, 100, 5_100, |_| 7_000, false);
            assert_eq!(budget.allowed, 3);
            assert_eq!(
                run_budget(&mut budget, 5_200, 35_100, |_| 4_900, false),
                [],
                "under the limit but not well under"
            );
            assert_eq!(run_budget(&mut budget, 35_200, 35_200, |_| 4_700, false), [(35_200, Step::Rise)]);
            assert_eq!(run_budget(&mut budget, 35_300, 120_000, |_| 4_700, false), [], "back at its thread count");
            assert_eq!(budget.allowed, 4);
        }

        #[test]
        fn a_run_far_over_its_budget_goes_down_to_one_worker_and_then_only_moves_what_is_kept() {
            let mut budget = Budget::new(2_000, 4, 0);
            let (mut used, mut steps) = (9_000, Vec::new());
            let mut now = 100;
            while budget.allowed > 1 {
                let step = budget.tick(now, used, false);
                if step == Step::Drop {
                    used -= 100;
                }
                steps.extend((step != Step::None).then_some(step));
                now += PASS_MS;
            }
            assert_eq!((steps, now), (vec![Step::Drop, Step::Drop, Step::Drop], 15_400));
            let after = run_budget(&mut budget, now, now + BUDGET_SETTLE_MS + 200, |_| 8_600, false);
            assert_eq!(after, [(45_400, Step::Keep)], "30s alone over the limit");
            assert_eq!((budget.allowed, budget.kept), (1, 7_200), "only what is kept moves");
        }
    }
}

pub use memory::{
    out_of_memory, outgrown, plentiful, starved_alone, Budget, Growth, Held, Step, BUDGET_SETTLE_MS, BUDGET_STEP_MS,
    GROWTH_WINDOW_MS, LOW_MEMORY_MS, OUTGROWN_MB,
};

pub const MAGIC: [u8; 8] = *b"PEEBWARM";
pub const LAYOUT_VERSION: u32 = 1;
pub const HEADER_LEN: usize = 20;
pub const AGILITY_FAILED_EXIT: u32 = 3;
pub const ADAPTER_MISSING_EXIT: u32 = 4;
pub const COMMIT_UNSEEN_EXIT: u32 = 5;

// ------------ States ------------
// Waiting until a worker takes the item, running while the driver has it, then one final state that never changes.
// Suspect was in flight when the device was lost, and an item in flight when a run ends for memory stays running.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum State {
    Waiting = 0,
    Running = 1,
    Created = 2,
    Refused = 3,
    Unbuildable = 4,
    Hung = 5,
    Left = 6,
    Suspect = 7,
    Starved = 8,
    Unsupported = 9,
}

impl State {
    pub const COUNT: usize = 10;

    // Reads a state byte, or none for a byte no state uses.
    pub fn from_byte(byte: u8) -> Option<State> {
        Some(match byte {
            0 => State::Waiting,
            1 => State::Running,
            2 => State::Created,
            3 => State::Refused,
            4 => State::Unbuildable,
            5 => State::Hung,
            6 => State::Left,
            7 => State::Suspect,
            8 => State::Starved,
            9 => State::Unsupported,
            _ => return None,
        })
    }

    // Tells whether this state may replace the stored one, so a final state never changes.
    pub fn may_follow(self, from: u8) -> bool {
        match State::from_byte(from) {
            Some(State::Waiting) => matches!(self, State::Running | State::Left),
            Some(State::Running) => !matches!(self, State::Waiting | State::Running),
            _ => false,
        }
    }
}

// ------------ Replay Outcomes ------------
// Refused is turned down by the runtime or driver with its HRESULT, and starved ran out of memory.
// Unbuildable is what Peebify can't build yet, kept apart as unsupported when this GPU can't build it at all.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Reason {
    Shader,
    Pipeline,
    RootSignature,
    Blob,
    Format,
    Stage,
    Link,
    Layout,
    Record,
    Linkage,
    Uav,
    PassThrough,
    Unsupported,
}

impl Reason {
    const ALL: [Reason; 13] = [
        Reason::Shader,
        Reason::Pipeline,
        Reason::RootSignature,
        Reason::Blob,
        Reason::Format,
        Reason::Stage,
        Reason::Link,
        Reason::Layout,
        Reason::Record,
        Reason::Linkage,
        Reason::Uav,
        Reason::PassThrough,
        Reason::Unsupported,
    ];

    // Gives the reason's code as the launcher and states records spell it.
    pub fn code(self) -> &'static str {
        match self {
            Reason::Shader => "shader",
            Reason::Pipeline => "pipeline",
            Reason::RootSignature => "rootSignature",
            Reason::Blob => "blob",
            Reason::Format => "format",
            Reason::Stage => "stage",
            Reason::Link => "link",
            Reason::Layout => "layout",
            Reason::Record => "record",
            Reason::Linkage => "classLinkage",
            Reason::Uav => "uav",
            Reason::PassThrough => "passThrough",
            Reason::Unsupported => "unsupported",
        }
    }

    // Reads a reason from its code, or none for one this build doesn't know.
    pub fn from_code(code: &str) -> Option<Reason> {
        Reason::ALL.into_iter().find(|reason| reason.code() == code)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Replay {
    Created,
    Refused(Reason, u32),
    Unbuildable(Reason, u32),
    Starved(Reason, u32),
}

impl Replay {
    // Makes a turned-down create starved when its HRESULT means out of memory, else refused.
    pub fn turned_down(reason: Reason, hr: u32) -> Replay {
        match out_of_memory(hr) {
            true => Replay::Starved(reason, hr),
            false => Replay::Refused(reason, hr),
        }
    }

    // Gives the final state this outcome leaves the item in.
    pub fn state(self) -> State {
        match self {
            Replay::Created => State::Created,
            Replay::Refused(..) => State::Refused,
            Replay::Unbuildable(Reason::Unsupported, _) => State::Unsupported,
            Replay::Unbuildable(..) => State::Unbuildable,
            Replay::Starved(..) => State::Starved,
        }
    }

    // Gives the reason and HRESULT of a failed outcome, or none when it was created.
    pub fn failure(self) -> Option<(Reason, u32)> {
        match self {
            Replay::Created => None,
            Replay::Refused(reason, hr) | Replay::Unbuildable(reason, hr) | Replay::Starved(reason, hr) => {
                Some((reason, hr))
            }
        }
    }
}

// ------------ Header ------------
// Magic, layout version, the helper's pid and item count, then one state byte per item. The launcher takes a file only
// when all four match what it started (or the items file of a run it didn't see end) and the size is exact.

// Builds the states file header from the helper's pid and item count.
pub fn header(pid: u32, count: u32) -> [u8; HEADER_LEN] {
    let mut out = [0u8; HEADER_LEN];
    out[..8].copy_from_slice(&MAGIC);
    out[8..12].copy_from_slice(&LAYOUT_VERSION.to_le_bytes());
    out[12..16].copy_from_slice(&pid.to_le_bytes());
    out[16..20].copy_from_slice(&count.to_le_bytes());
    out
}

// Gives the state bytes only when the header matches the pid and count and the size is exact.
pub fn states_of(bytes: &[u8], pid: u32, count: usize) -> Option<&[u8]> {
    let (head, states) = bytes.split_at_checked(HEADER_LEN)?;
    let field = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().expect("4 bytes"));
    let matches = head[..8] == MAGIC
        && field(8) == LAYOUT_VERSION
        && field(12) == pid
        && field(16) as usize == count
        && states.len() == count;
    matches.then_some(states)
}

// Reads the pid of the helper that wrote a states file.
pub fn writer(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(12..16)?.try_into().ok()?))
}

// ------------ What A D3D11 Item Needs ------------
// Checked before any device call: each shader is in the pack, of its slot's stage, without class linkage, linking the
// stage before; a pass-through feeds a lone pixel or geometry shader, and a hull and domain pair match with no UAV.
pub enum D3d11<'a> {
    Draw(Container<'a>, Option<Container<'a>>),
    Laid(Container<'a>, Vec<InputElement>),
    Fed(Container<'a>),
    Geometry(Container<'a>, u32),
    Tessellation(Container<'a>, Container<'a>, u32),
    Dispatch(Container<'a>),
}

// Checks a D3D11 item's shaders before any device call and says how to replay it, or why it can't be.
pub fn d3d11_item<'a>(item: &Record, blob: impl Fn(&Key) -> Option<&'a [u8]>) -> Result<D3d11<'a>, Reason> {
    let shader = |key: &Key, stage: Stage| {
        let container = Container::parse(blob(key).ok_or(Reason::Blob)?).ok_or(Reason::Format)?;
        match container.stage() == stage {
            true if container.declarations().class_linkage => Err(Reason::Linkage),
            true => Ok(container),
            false => Err(Reason::Stage),
        }
    };
    match item {
        Record::Vertex { vs } => Ok(D3d11::Draw(shader(vs, Stage::Vertex)?, None)),
        Record::Pixel { vs, ps } if *vs == NONE => Ok(D3d11::Fed(shader(ps, Stage::Pixel)?)),
        Record::Pixel { vs, ps } => {
            let vs = shader(vs, Stage::Vertex)?;
            let ps = shader(ps, Stage::Pixel)?;
            if !dxbc::links(&vs.outputs(), &ps.inputs(), Stage::Pixel) {
                return Err(Reason::Link);
            }
            Ok(D3d11::Draw(vs, Some(ps)))
        }
        Record::Geometry { gs } => {
            let gs = shader(gs, Stage::Geometry)?;
            let input = gs.declarations().primitive;
            match primitive::drawable(input) {
                true => Ok(D3d11::Geometry(gs, input)),
                false => Err(Reason::Stage),
            }
        }
        Record::Tessellation { hs, ds } => {
            let (hs, ds) = (shader(hs, Stage::Hull)?, shader(ds, Stage::Domain)?);
            let (h, d) = (hs.declarations(), ds.declarations());
            if !dxbc::tessellation_pairs(&h, &d) || !dxbc::links(&hs.outputs(), &ds.inputs(), Stage::Domain) {
                return Err(Reason::Link);
            }
            if hs.bindings().iter().chain(&ds.bindings()).any(Binding::is_uav) {
                return Err(Reason::Uav);
            }
            Ok(D3d11::Tessellation(hs, ds, h.input_points))
        }
        Record::Compute { cs } => Ok(D3d11::Dispatch(shader(cs, Stage::Compute)?)),
        Record::Layout11(layout) => Ok(D3d11::Laid(shader(&layout.vs, Stage::Vertex)?, layout.input.clone())),
        _ => Err(Reason::Record),
    }
}

// ------------ A Vertex Shader Drawn Alone ------------
// AMD compiles a vertex shader with the pixel stage behind it, so there one that writes a position and reads no buffer,
// or has a recorded layout, is drawn with a pixel shader writing zero. Other cards draw a vertex shader alone.
pub const AMD_VENDOR_ID: u32 = 0x1002;
pub const ZERO_PIXEL_HLSL: &str = "float4 main() : SV_Target0\n{\n    return 0;\n}\n";

// Tells whether a vertex shader that reads no buffer is drawn with a zero pixel shader behind it.
pub fn zero_pixel_behind(vendor_id: u32, vs: &Container) -> bool {
    !vs.inputs().iter().any(Element::from_vertex_buffer) && zero_pixel_behind_layout(vendor_id, vs)
}

// Tells whether a vertex shader with a recorded layout is drawn with a zero pixel shader, only on AMD.
pub fn zero_pixel_behind_layout(vendor_id: u32, vs: &Container) -> bool {
    vendor_id == AMD_VENDOR_ID && vs.outputs().iter().any(Element::is_position)
}

// ------------ Isolating Suspects ------------
// After a crash the launcher puts the items in flight first and names how many; the helper creates those one at a time
// on one worker, each D3D11 one confirmed on its own, before any other worker starts.
pub const D3D11_BATCH: usize = 16;

// Tells whether the next item is still one of the suspects to create alone.
pub fn isolating(next: usize, isolate: usize) -> bool {
    isolate > 0 && next <= isolate
}

// Gives how many items go in one batch, one for Direct3D 12 and suspects, else the D3D11 batch size.
pub fn batch_len(direct3d12: bool, index: usize, isolate: usize) -> usize {
    if direct3d12 || index < isolate {
        1
    } else {
        D3D11_BATCH
    }
}

// ------------ The Order Of A Run Started Again ------------
// A run started again reads the first pack and an order file: the pack's item indices it takes, in the order it takes
// them, each once. Its states file then holds one state per index of the order.
pub const ORDER_MAGIC: [u8; 8] = *b"PEEBORDR";

// Encodes the order of a run started again as its magic, count and item indices.
pub fn encode_order(order: &[usize]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ORDER_MAGIC.len() + 4 + order.len() * 4);
    out.extend_from_slice(&ORDER_MAGIC);
    out.extend_from_slice(&(order.len() as u32).to_le_bytes());
    out.extend(order.iter().flat_map(|at| (*at as u32).to_le_bytes()));
    out
}

// Reads an order file, or none unless every index is in range and appears once.
pub fn order_of(bytes: &[u8], items: usize) -> Option<Vec<usize>> {
    let rest = bytes.strip_prefix(ORDER_MAGIC.as_slice())?;
    let (count, rest) = rest.split_at_checked(4)?;
    let (indices, tail) = rest.as_chunks::<4>();
    let order: Vec<usize> = indices.iter().map(|at| u32::from_le_bytes(*at) as usize).collect();
    let mut seen = vec![false; items];
    let once = order.iter().all(|at| seen.get_mut(*at).is_some_and(|seen| !std::mem::replace(seen, true)));
    (tail.is_empty() && u32::from_le_bytes(count.try_into().ok()?) as usize == order.len() && once).then_some(order)
}

// ------------ Taking Turns ------------
// Workers take items by seat while fewer live seats than the allowed count sit below theirs, so a seat whose worker
// never got going (no device, no thread) hands its turn to the next one up.

// Tells whether a worker's seat may take items, passing the turns of seats that never got going.
pub fn admitted(seat: usize, allowed: usize, lost: &[usize]) -> bool {
    seat.saturating_sub(lost.iter().filter(|at| **at < seat).count()) < allowed
}

// ------------ What The Driver Has Saved ------------
// AMD's driver writes its D3D12 cache behind the creates, so every mark_every items a run commits and tags it.
// Once confirmed every item below the tag is saved, and missing the last confirmation exits COMMIT_UNSEEN_EXIT.
pub const MARK_FLOOR: usize = 1000;
pub const COMMIT_WAIT_MS: u64 = 480_000;

// Gives how many items go between commits, a hundredth of the run but at least the floor.
pub fn mark_every(total: usize) -> usize {
    (total / 100).max(MARK_FLOOR)
}

// Gives the index of the first item not yet final, counting an unknown byte as unfinished.
pub fn first_unfinished(states: &[u8]) -> usize {
    let unfinished = |byte: &u8| matches!(State::from_byte(*byte), None | Some(State::Waiting | State::Running));
    states.iter().position(unfinished).unwrap_or(states.len())
}

// ------------ Watchdog ------------
// Time suspended doesn't count, since a gap over 5s is a pause.
// A worker without a device after 3 minutes ends the run, and a run ends as hung after replacing 8 hung workers.
pub const PASS_MS: u64 = 100;
pub const PAUSE_GAP_MS: u64 = 5_000;
pub const HUNG_MS: u64 = 60_000;
pub const STOP_GRACE_MS: u64 = 2_000;
pub const DEVICE_MS: u64 = 180_000;
pub const MAX_REPLACEMENTS: usize = 8;

// Moves the watchdog clock on by a gap, unless the gap is long enough to be a pause.
pub fn advance(clock: u64, gap: u64) -> u64 {
    if gap > PAUSE_GAP_MS {
        clock
    } else {
        clock + gap
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Watched {
    Device,
    Items,
    Closing,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    Fine,
    Hung,
    Left,
    NoDevice,
}

// Judges whether a watched worker is fine, hung, left behind or never got a device.
pub fn verdict(watched: Watched, since: u64, now: u64, stop: Option<u64>, hung_ms: u64) -> Verdict {
    match (watched, stop) {
        (_, Some(stop)) if now.saturating_sub(since.max(stop)) > STOP_GRACE_MS => Verdict::Left,
        (_, Some(_)) => Verdict::Fine,
        (Watched::Device, None) if now.saturating_sub(since) > DEVICE_MS => Verdict::NoDevice,
        (Watched::Closing, None) if now.saturating_sub(since) > DEVICE_MS => Verdict::Left,
        (Watched::Items, None) if now.saturating_sub(since) > hung_ms => Verdict::Hung,
        _ => Verdict::Fine,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AfterHang {
    Replace,
    Carry,
    End,
}

// Decides whether a hung worker is replaced, carried to the end, or ends the run after too many.
pub fn after_hang(replaced: usize, work_left: bool) -> AfterHang {
    match () {
        _ if !work_left => AfterHang::Carry,
        _ if replaced >= MAX_REPLACEMENTS => AfterHang::End,
        _ => AfterHang::Replace,
    }
}

// ------------ D3D11 Batches ------------
// A D3D11 item counts as created only once the GPU has confirmed the batch it was drawn in. One the runtime turned down
// is settled at once; a device lost before the confirmation leaves the whole batch suspect, and the run ends there.
#[derive(Default)]
pub struct Batch {
    waiting: Vec<usize>,
}

impl Batch {
    // Adds a created item to the batch awaiting confirmation, handing a failed one back to settle at once.
    pub fn submit(&mut self, index: usize, outcome: Replay) -> Option<(usize, Replay)> {
        match outcome {
            Replay::Created => {
                self.waiting.push(index);
                None
            }
            failed => Some((index, failed)),
        }
    }

    // Gives how many items await the GPU's confirmation.
    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    // Tells whether no item awaits confirmation.
    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    // Gives the items awaiting confirmation.
    pub fn items(&self) -> &[usize] {
        &self.waiting
    }

    // Empties the batch and gives its items as created, or suspect when the device was lost.
    pub fn confirm(&mut self, lost: bool) -> (Vec<usize>, State) {
        (self.waiting.drain(..).collect(), if lost { State::Suspect } else { State::Created })
    }
}

// ------------ The Command Line ------------
// --pack and --states are required, threads default to all but two and a budget of 0 is none.
// --no-flush holds D3DSCache's file flushes until every create is done, and --eased 0 lets every worker start.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Priority {
    Normal,
    BelowNormal,
    Idle,
}

#[derive(PartialEq, Eq, Debug)]
pub struct Options {
    pub pack: PathBuf,
    pub states: PathBuf,
    pub order: Option<PathBuf>,
    pub threads: usize,
    pub eased: usize,
    pub memory_mb: u64,
    pub isolate: usize,
    pub stop_event: Option<String>,
    pub priority: Priority,
    pub adapter: Option<u64>,
    pub adapter_ids: Option<(u32, u32, u32)>,
    pub parent: Option<u32>,
    pub sdk_version: u32,
    pub ags: Option<Ags>,
    pub no_flush: bool,
    pub hung_ms: u64,
    pub pso_seeds: Vec<PathBuf>,
    pub pso_out: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Ags {
    pub dll: PathBuf,
    pub app: String,
    pub engine: String,
}

// Reads vendor, device and subsystem ids written as hex parts split by colons.
fn hex_ids(text: &str) -> Option<(u32, u32, u32)> {
    let ids: Vec<u32> = text.split(':').map(|id| u32::from_str_radix(id, 16).ok()).collect::<Option<_>>()?;
    match ids[..] {
        [vendor, device, subsystem] => Some((vendor, device, subsystem)),
        _ => None,
    }
}

// Reads the warm helper's command line into options, failing on an unknown or missing argument.
pub fn options(mut args: impl Iterator<Item = String>, logical: usize) -> Result<Options, String> {
    let (mut pack, mut states, mut stop_event, mut adapter, mut parent) = (None, None, None, None, None);
    let (mut adapter_ids, mut order) = (None, None);
    let mut threads = logical.saturating_sub(2).max(1);
    let (mut memory_mb, mut isolate, mut sdk_version, mut priority) = (0, 0, 0, Priority::BelowNormal);
    let mut eased = 0;
    let (mut ags_dll, mut ags_app, mut ags_engine) = (None, None, String::new());
    let (mut no_flush, mut hung_ms) = (false, HUNG_MS);
    let (mut pso_seeds, mut pso_out) = (Vec::new(), None);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--pack" => pack = Some(PathBuf::from(value()?)),
            "--states" => states = Some(PathBuf::from(value()?)),
            "--order" => order = Some(PathBuf::from(value()?)),
            "--threads" => threads = value()?.parse().map_err(|_| "bad --threads")?,
            "--eased" => eased = value()?.parse().map_err(|_| "bad --eased")?,
            "--memory-mb" => memory_mb = value()?.parse().map_err(|_| "bad --memory-mb")?,
            "--isolate" => isolate = value()?.parse().map_err(|_| "bad --isolate")?,
            "--stop-event" => stop_event = Some(value()?),
            "--priority" => {
                priority = match value()?.as_str() {
                    "normal" => Priority::Normal,
                    "idle" => Priority::Idle,
                    _ => Priority::BelowNormal,
                }
            }
            "--adapter" => adapter = Some(u64::from_str_radix(&value()?, 16).map_err(|_| "bad --adapter")?),
            "--adapter-id" => adapter_ids = Some(hex_ids(&value()?).ok_or("bad --adapter-id")?),
            "--parent" => parent = Some(value()?.parse().map_err(|_| "bad --parent")?),
            "--sdk-version" => sdk_version = value()?.parse().map_err(|_| "bad --sdk-version")?,
            "--ags-dll" => ags_dll = Some(PathBuf::from(value()?)),
            "--ags-app" => ags_app = Some(value()?).filter(|app| !app.is_empty()),
            "--ags-engine" => ags_engine = value()?,
            "--no-flush" => no_flush = true,
            "--hung-ms" => hung_ms = value()?.parse().map_err(|_| "bad --hung-ms")?,
            "--pso-seed" => pso_seeds.push(PathBuf::from(value()?)),
            "--pso-out" => pso_out = Some(PathBuf::from(value()?)),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(Options {
        pack: pack.ok_or("--pack is required")?,
        states: states.ok_or("--states is required")?,
        order,
        threads: threads.clamp(1, logical.max(1)),
        eased,
        memory_mb,
        isolate,
        stop_event,
        priority,
        adapter,
        adapter_ids,
        parent,
        sdk_version,
        ags: match (ags_dll, ags_app) {
            (Some(dll), Some(app)) => Some(Ags { dll, app, engine: ags_engine }),
            (None, None) => None,
            _ => return Err("--ags-dll and --ags-app go together".into()),
        },
        no_flush,
        hung_ms: hung_ms.max(HUNG_MS),
        pso_seeds,
        pso_out,
    })
}

// ------------ AMD's AGS Library ------------
// A device made through amd_ags_x64.dll registers the app name AMD keys its cache on. Only the shipped AGS 6.3.1 build,
// by SHA-256, as AGS 6.0 to 6.3 on an AMD card, and only a device whose extensions include app registration counts.
pub const AGS_UNSPECIFIED_VERSION: u32 = 0xFFFF_AD00;
pub const AGS_APP_REGISTRATION: u32 = 1 << 3;
const AGS_MAJOR: i32 = 6;
const AGS_LAST_MINOR: i32 = 3;
const AGS_SHA256: &str = "482b241ea855fdd59aaa7687c385ce4165b5340857e6a0e6d15ba27ecb65ee70";

// Tells whether an AGS DLL's SHA-256 digest is the one shipped build's.
pub fn ags_trusted(digest: &[u8]) -> bool {
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    hex == AGS_SHA256
}

// Unpacks the AGS version number into its major and minor parts.
pub fn ags_version(packed: i32) -> (i32, i32) {
    (packed >> 22, (packed >> 12) & 0x3ff)
}

// Tells whether a packed AGS version is 6.0 to 6.3.
pub fn ags_known(packed: i32) -> bool {
    let (major, minor) = ags_version(packed);
    major == AGS_MAJOR && minor <= AGS_LAST_MINOR
}

// Tells whether a device's AGS extensions include app registration.
pub fn ags_registered(extensions: u32) -> bool {
    extensions & AGS_APP_REGISTRATION != 0
}

// ------------ The States File ------------
// Made by the helper at its full size and mapped, so every store lands in the file at once and stays there if the
// helper dies. The launcher reads it through a mapping of its own, which sees those stores where a plain read may not.
#[cfg(windows)]
pub struct StatesFile {
    mapped: Mapped,
    count: usize,
}

#[cfg(windows)]
impl StatesFile {
    // Creates the states file at its full size, mapped, with its header written.
    pub fn create(path: &Path, pid: u32, count: usize) -> Result<StatesFile, String> {
        let size = HEADER_LEN + count;
        let mapped = Mapped::open(path, true, size)
            .map_err(|code| format!("could not create {} (error {code})", path.display()))?;
        let head = header(pid, count as u32);
        unsafe { core::ptr::copy_nonoverlapping(head.as_ptr(), mapped.view(), HEADER_LEN) };
        Ok(StatesFile { mapped, count })
    }

    // Gives the state byte of an item in the mapped file, or none past the count.
    fn cell(&self, index: usize) -> Option<&AtomicU8> {
        (index < self.count).then(|| unsafe { AtomicU8::from_ptr(self.mapped.view().add(HEADER_LEN + index)) })
    }

    // Sets an item's state only where it may follow the current one, telling whether it did.
    pub fn set(&self, index: usize, to: State) -> bool {
        self.cell(index).is_some_and(|cell| {
            cell.try_update(Ordering::AcqRel, Ordering::Acquire, |from| to.may_follow(from).then_some(to as u8))
                .is_ok()
        })
    }

    // Reads an item's current state byte, or none past the count.
    pub fn get(&self, index: usize) -> Option<u8> {
        self.cell(index).map(|cell| cell.load(Ordering::Acquire))
    }
}

// Copies a states file through a mapping of its exact size, which sees every store the helper made.
#[cfg(windows)]
fn mapped_bytes(path: &Path, count: usize) -> Option<Vec<u8>> {
    let size = HEADER_LEN + count;
    let mapped = Mapped::open(path, false, size).ok()?;
    Some(mapped.bytes().to_vec())
}

// Reads the state bytes of a states file written by the helper with this pid.
#[cfg(windows)]
pub fn read(path: &Path, pid: u32, count: usize) -> Option<Vec<u8>> {
    let bytes = mapped_bytes(path, count)?;
    states_of(&bytes, pid, count).map(<[u8]>::to_vec)
}

// Reads the state bytes of a states file whatever helper wrote it, for a run the launcher didn't see end.
#[cfg(windows)]
pub fn read_left(path: &Path, count: usize) -> Option<Vec<u8>> {
    let bytes = mapped_bytes(path, count)?;
    states_of(&bytes, writer(&bytes)?, count).map(<[u8]>::to_vec)
}

// ------------ Warm Helper Rules Tests ------------
// The states file and item states, replay outcomes, D3D11 items refused before any device call, the zero pixel
// shader, suspects run alone, the order of a run started again, and hangs.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::shaders::dxbc::tests::{container, element, program, rdef, sig_chunk, wrap};

    #[test]
    fn the_header_round_trips_and_anything_else_is_turned_down() {
        let mut file = header(42, 3).to_vec();
        file.extend([State::Created as u8, State::Refused as u8, State::Waiting as u8]);
        assert_eq!(states_of(&file, 42, 3), Some(&[2u8, 3, 0][..]));
        assert_eq!(states_of(&file, 43, 3), None, "another process wrote it");
        assert_eq!(states_of(&file, 42, 4), None, "another pack");
        assert_eq!(states_of(&file[..file.len() - 1], 42, 3), None, "truncated");
        assert_eq!(states_of(&file[..10], 42, 3), None, "cut inside the header");
        let mut longer = file.clone();
        longer.push(0);
        assert_eq!(states_of(&longer, 42, 3), None, "the wrong size");
        let mut foreign = file.clone();
        foreign[0] = b'X';
        assert_eq!(states_of(&foreign, 42, 3), None, "another magic");
        let mut newer = file.clone();
        newer[8] = 2;
        assert_eq!(states_of(&newer, 42, 3), None, "another layout");
        assert_eq!(states_of(&header(7, 0), 7, 0), Some(&[][..]), "an empty pack");
        assert_eq!(writer(&file), Some(42));
        assert_eq!(writer(&file[..15]), None, "cut before the process id ends");
    }

    #[test]
    fn an_item_moves_from_waiting_through_running_to_one_final_state() {
        use State::*;
        let byte = |s: State| s as u8;
        assert!(Running.may_follow(byte(Waiting)) && Left.may_follow(byte(Waiting)));
        assert!(!Created.may_follow(byte(Waiting)), "an item is running before it ends");
        for end in [Created, Refused, Unbuildable, Hung, Left, Suspect, Starved, Unsupported] {
            assert!(end.may_follow(byte(Running)), "{end:?}");
            for next in [Waiting, Running, Created, Refused, Unbuildable, Hung, Left, Suspect, Starved, Unsupported] {
                assert!(!next.may_follow(byte(end)), "{end:?} is final, not {next:?}");
            }
        }
        assert!(!Running.may_follow(byte(Running)) && !Waiting.may_follow(byte(Running)));
        assert!(!Running.may_follow(99), "an unknown byte stays as it is");
        for value in 0..State::COUNT as u8 {
            assert_eq!(State::from_byte(value).map(|s| s as u8), Some(value));
        }
        assert_eq!(State::from_byte(State::COUNT as u8), None);
    }

    #[test]
    fn each_replay_outcome_has_its_state_and_reason() {
        assert_eq!(Replay::Created.state(), State::Created);
        assert_eq!(Replay::Created.failure(), None);
        let refused = Replay::Refused(Reason::Pipeline, 0x8007_0057);
        assert_eq!((refused.state(), refused.failure()), (State::Refused, Some((Reason::Pipeline, 0x8007_0057))));
        let unbuilt = Replay::Unbuildable(Reason::Link, 0);
        assert_eq!((unbuilt.state(), unbuilt.failure()), (State::Unbuildable, Some((Reason::Link, 0))));
        let unblendable = Replay::Unbuildable(Reason::Unsupported, 0x8007_0057);
        assert_eq!(unblendable.state(), State::Unsupported, "this GPU can't build it at all");
        assert_eq!(unblendable.failure(), Some((Reason::Unsupported, 0x8007_0057)));
        assert_eq!(Replay::turned_down(Reason::Pipeline, 0x8007_0057), refused);
        let starved = Replay::turned_down(Reason::Pipeline, 0x8007_000e);
        assert_eq!(starved, Replay::Starved(Reason::Pipeline, 0x8007_000e), "out of memory is not a refusal");
        assert_eq!((starved.state(), starved.failure()), (State::Starved, Some((Reason::Pipeline, 0x8007_000e))));
        for reason in Reason::ALL {
            assert_eq!(Reason::from_code(reason.code()), Some(reason));
        }
        assert_eq!(Reason::from_code("nothing"), None);
    }

    #[test]
    fn a_d3d11_item_peebify_cannot_build_is_named_before_any_device_call() {
        let vs = container(1, &[element("POSITION", 0, 0, 0, 0x7)], &[element("SV_Position", 0, 1, 0, 0xf)]);
        let ps = container(0, &[element("SV_Position", 0, 1, 0, 0xf)], &[element("SV_Target", 0, 64, 0, 0xf)]);
        let needs_uv = container(
            0,
            &[element("SV_Position", 0, 1, 0, 0xf), element("TEXCOORD", 0, 0, 1, 0x3)],
            &[element("SV_Target", 0, 64, 0, 0xf)],
        );
        let cs = container(5, &[], &[]);
        let junk = vec![7u8; 40];
        let pack: Vec<(Key, Vec<u8>)> =
            [vs, ps, needs_uv, cs, junk].into_iter().zip(1u8..).map(|(bytes, k)| ([k; 20], bytes)).collect();
        let blob = |key: &Key| pack.iter().find(|(k, _)| k == key).map(|(_, bytes)| bytes.as_slice());
        let check = |item: Record| d3d11_item(&item, blob).err();
        let (vs, ps, uv, cs, junk, gone) = ([1; 20], [2; 20], [3; 20], [4; 20], [5; 20], [9; 20]);

        assert!(matches!(d3d11_item(&Record::Pixel { vs, ps }, blob), Ok(D3d11::Draw(_, Some(_)))));
        assert!(matches!(d3d11_item(&Record::Vertex { vs }, blob), Ok(D3d11::Draw(_, None))));
        assert!(matches!(d3d11_item(&Record::Compute { cs }, blob), Ok(D3d11::Dispatch(_))));
        assert_eq!(check(Record::Vertex { vs: gone }), Some(Reason::Blob), "missing blob");
        assert_eq!(check(Record::Pixel { vs, ps: gone }), Some(Reason::Blob));
        assert_eq!(check(Record::Vertex { vs: ps }), Some(Reason::Stage), "stage mismatch");
        assert_eq!(check(Record::Pixel { vs, ps: vs }), Some(Reason::Stage));
        assert_eq!(check(Record::Compute { cs: vs }), Some(Reason::Stage));
        assert_eq!(check(Record::Pixel { vs, ps: uv }), Some(Reason::Link), "link mismatch");
        assert_eq!(check(Record::Vertex { vs: junk }), Some(Reason::Format));
        assert_eq!(check(Record::Other { tag: b'z', payload: &[] }), Some(Reason::Record));
        assert!(matches!(d3d11_item(&Record::Pixel { vs: NONE, ps: uv }, blob), Ok(D3d11::Fed(_))));
        assert_eq!(check(Record::Pixel { vs: NONE, ps: vs }), Some(Reason::Stage));

        let input = vec![InputElement {
            name: "POSITION".into(),
            semantic_index: 0,
            format: 6,
            slot: 2,
            offset: 0,
            class: 0,
            step: 0,
        }];
        let laid = |vs: Key| Record::Layout11(Box::new(crate::shaders::pack::Layout11 { vs, input: input.clone() }));
        assert!(matches!(d3d11_item(&laid(vs), blob), Ok(D3d11::Laid(_, ref read)) if *read == input));
        assert_eq!(check(laid(ps)), Some(Reason::Stage), "a layout names a vertex shader");
        assert_eq!(check(laid(gone)), Some(Reason::Blob));
    }

    #[test]
    fn geometry_tessellation_and_class_linkage_are_checked_before_any_device_call() {
        let point = [element("SV_Position", 0, 1, 0, 0xf), element("TEXCOORD", 0, 0, 1, 0x3)];
        let shader = |kind: u32, tokens: &[u32], uav: bool| {
            let mut chunks = vec![
                (b"ISGN", sig_chunk(&point, false)),
                (b"OSGN", sig_chunk(&point, false)),
                (b"SHEX", program(kind, 0x50, tokens)),
            ];
            if uav {
                chunks.push((b"RDEF", rdef(&[(dxbc::bind::UAV_TYPED, 4, 0, 0)])));
            }
            wrap(&chunks)
        };
        let hull = [0x0100_0093 | (3 << 11), 0x0100_0094 | (3 << 11), 0x0100_0095 | (2 << 11)];
        let domain = |points: u32, domain: u32| [0x0100_0093 | (points << 11), 0x0100_0095 | (domain << 11)];
        let pack: Vec<(Key, Vec<u8>)> = [
            shader(2, &[0x0100_005d | (primitive::TRIANGLE << 11)], false),
            shader(2, &[0x0100_005d | (10 << 11)], false),
            shader(3, &hull, false),
            shader(4, &domain(3, 2), false),
            shader(4, &domain(4, 2), false),
            shader(4, &domain(3, 3), false),
            shader(4, &domain(3, 2), true),
            shader(0, &[0x0300_0092, 0, 0], false),
        ]
        .into_iter()
        .zip(1u8..)
        .map(|(bytes, k)| ([k; 20], bytes))
        .collect();
        let blob = |key: &Key| pack.iter().find(|(k, _)| k == key).map(|(_, bytes)| bytes.as_slice());
        let check = |item: Record| d3d11_item(&item, blob).err();
        let (gs, patch_gs, hs, ds, ds_four, ds_quad, ds_uav, linked) =
            ([1; 20], [2; 20], [3; 20], [4; 20], [5; 20], [6; 20], [7; 20], [8; 20]);

        assert!(matches!(d3d11_item(&Record::Geometry { gs }, blob), Ok(D3d11::Geometry(_, primitive::TRIANGLE))));
        assert_eq!(check(Record::Geometry { gs: patch_gs }), Some(Reason::Stage), "a patch input can't be drawn");
        assert!(matches!(d3d11_item(&Record::Tessellation { hs, ds }, blob), Ok(D3d11::Tessellation(_, _, 3))));
        assert_eq!(check(Record::Tessellation { hs, ds: ds_four }), Some(Reason::Link), "control points differ");
        assert_eq!(check(Record::Tessellation { hs, ds: ds_quad }), Some(Reason::Link), "domains differ");
        assert_eq!(check(Record::Tessellation { hs, ds: ds_uav }), Some(Reason::Uav));
        assert_eq!(check(Record::Tessellation { hs: ds, ds: hs }), Some(Reason::Stage));
        assert_eq!(check(Record::Pixel { vs: NONE, ps: linked }), Some(Reason::Linkage));
    }

    #[test]
    fn only_an_amd_card_draws_a_vertex_shader_that_reads_no_vertex_buffer_with_a_zero_pixel_shader() {
        let position = element("SV_Position", 0, 1, 0, 0xf);
        let vertex_id = element("SV_VertexID", 0, 6, 0, 0x1);
        let free = container(1, &[vertex_id.clone()], &[position.clone()]);
        let bare = container(1, &[], &[position.clone()]);
        let buffered = container(1, &[vertex_id.clone(), element("POSITION", 0, 0, 1, 0x7)], &[position]);
        let no_position = container(1, &[vertex_id], &[element("TEXCOORD", 0, 0, 0, 0x3)]);
        let vs = |bytes: &[u8]| zero_pixel_behind(AMD_VENDOR_ID, &Container::parse(bytes).unwrap());
        assert!(vs(&free) && vs(&bare), "system values alone, or no input at all");
        assert!(!vs(&buffered), "a vertex shader that reads a vertex buffer is never drawn on a made-up layout");
        assert!(!vs(&no_position), "nothing to rasterize");
        for nvidia_or_other in [0x10de, 0x8086, 0] {
            assert!(!zero_pixel_behind(nvidia_or_other, &Container::parse(&free).unwrap()), "{nvidia_or_other:#x}");
            assert!(!zero_pixel_behind_layout(nvidia_or_other, &Container::parse(&buffered).unwrap()));
        }
        let laid = |bytes: &[u8]| zero_pixel_behind_layout(AMD_VENDOR_ID, &Container::parse(bytes).unwrap());
        assert!(laid(&buffered) && laid(&free), "a recorded layout feeds the vertex buffer it reads");
        assert!(!laid(&no_position));
    }

    #[cfg(all(windows, feature = "shader-warm"))]
    #[test]
    fn the_zero_pixel_shader_compiles_reads_nothing_and_follows_any_vertex_shader_that_writes_a_position() {
        let bytes = dxbc::compile(ZERO_PIXEL_HLSL, c"ps_5_0").unwrap();
        let ps = Container::parse(&bytes).unwrap();
        assert_eq!((ps.stage(), ps.inputs().len(), ps.outputs().len()), (Stage::Pixel, 0, 1));
        let vs = container(1, &[element("SV_VertexID", 0, 6, 0, 0x1)], &[element("SV_Position", 0, 1, 0, 0xf)]);
        assert!(dxbc::links(&Container::parse(&vs).unwrap().outputs(), &ps.inputs(), Stage::Pixel));
    }

    #[test]
    fn suspects_run_one_at_a_time_and_alone_before_the_other_workers_start() {
        assert!(!isolating(0, 0), "nothing to isolate");
        assert!(isolating(0, 2) && isolating(2, 2), "until the first item after them is taken");
        assert!(!isolating(3, 2));
        assert_eq!(batch_len(false, 0, 2), 1, "an isolated D3D11 item is confirmed on its own");
        assert_eq!(batch_len(false, 2, 2), D3D11_BATCH);
        assert_eq!(batch_len(false, 0, 0), D3D11_BATCH);
        assert_eq!(batch_len(true, 9, 0), 1, "a D3D12 create is its own confirmation");
    }

    #[test]
    fn a_run_started_again_takes_the_first_packs_items_in_the_order_it_is_given_each_once() {
        let bytes = encode_order(&[4, 0, 2]);
        assert_eq!(bytes.len(), 8 + 4 + 12);
        assert_eq!(order_of(&bytes, 5), Some(vec![4, 0, 2]));
        assert_eq!(order_of(&bytes, 4), None, "an index past the pack's items");
        assert_eq!(order_of(&encode_order(&[1, 1]), 5), None, "an item named twice");
        assert_eq!(order_of(&bytes[..bytes.len() - 1], 5), None, "truncated");
        let mut longer = bytes.clone();
        longer.extend([0; 4]);
        assert_eq!(order_of(&longer, 5), None, "more indices than it counts");
        assert_eq!(order_of(b"PEEBWARM", 5), None, "another file");
        assert_eq!(order_of(&encode_order(&[]), 0), Some(Vec::new()));
    }

    #[test]
    fn an_item_hangs_after_a_minute_but_is_only_left_once_a_stop_is_under_way() {
        use Verdict::*;
        use Watched::*;
        assert_eq!(verdict(Items, 1_000, 1_000 + HUNG_MS, None, HUNG_MS), Fine);
        assert_eq!(verdict(Items, 1_000, 1_001 + HUNG_MS, None, HUNG_MS), Hung);
        assert_eq!(verdict(Items, 1_000, 3_500, Some(2_000), HUNG_MS), Fine, "2s after the stop");
        assert_eq!(
            verdict(Items, 1_000, 4_001, Some(2_000), HUNG_MS),
            Left,
            "stuck past the stop's grace is left, not hung"
        );
        assert_eq!(
            verdict(Items, 5_000, 6_500, Some(2_000), HUNG_MS),
            Fine,
            "an item begun after the stop gets its own grace"
        );
        assert_eq!(verdict(Items, 0, 10 * HUNG_MS, Some(10 * HUNG_MS - 100), HUNG_MS), Fine);
        assert_eq!(verdict(Device, 0, HUNG_MS * 2, None, HUNG_MS), Fine, "a device may take longer than an item");
        assert_eq!(verdict(Device, 0, DEVICE_MS + 1, None, HUNG_MS), NoDevice);
        assert_eq!(verdict(Device, 0, 9_000, Some(5_000), HUNG_MS), Left);
        assert_eq!(verdict(Closing, 0, DEVICE_MS, None, HUNG_MS), Fine, "a device may take a while to close");
        assert_eq!(verdict(Closing, 0, DEVICE_MS + 1, None, HUNG_MS), Left, "closing never fails the run");
        assert_eq!(verdict(Closing, 0, 9_000, Some(5_000), HUNG_MS), Left);
    }

    #[test]
    fn a_commit_is_marked_every_thousand_items_or_one_in_a_hundred_at_the_first_item_not_yet_final() {
        assert_eq!((mark_every(0), mark_every(100_000), mark_every(250_000)), (1000, 1000, 2500));
        use State::*;
        let byte = |states: &[State]| states.iter().map(|s| *s as u8).collect::<Vec<u8>>();
        assert_eq!(first_unfinished(&byte(&[Created, Refused, Left, Unsupported])), 4, "all final");
        assert_eq!(first_unfinished(&byte(&[Created, Running, Created, Waiting])), 1, "a gap stops it");
        assert_eq!(first_unfinished(&byte(&[Created, Created, Waiting])), 2);
        assert_eq!(first_unfinished(&[2, 99, 2]), 1, "an unknown byte isn't trusted");
        assert_eq!(first_unfinished(&[]), 0);
        assert!(COMMIT_UNSEEN_EXIT != AGILITY_FAILED_EXIT && COMMIT_UNSEEN_EXIT != ADAPTER_MISSING_EXIT);
    }

    #[test]
    fn a_seat_whose_worker_never_got_going_hands_its_turn_to_the_next_one() {
        assert!(admitted(0, 1, &[]) && !admitted(1, 1, &[]));
        assert!(admitted(1, 1, &[0]), "the only allowed worker has no device");
        assert!(!admitted(2, 1, &[0]), "only one seat moves up");
        assert!(admitted(3, 2, &[0, 2]) && !admitted(4, 2, &[0, 2]));
        assert!(!admitted(1, 1, &[3]), "a seat above the turn line changes nothing below it");
    }

    #[test]
    fn the_watchdog_clock_leaves_out_a_suspended_gap() {
        let mut clock = 0;
        let started = clock;
        for _ in 0..50 {
            clock = advance(clock, PASS_MS);
        }
        clock = advance(clock, 10_000);
        assert_eq!(clock, 5_000, "a 10s gap between passes is a pause");
        for _ in 0..500 {
            clock = advance(clock, PASS_MS);
        }
        assert_eq!(verdict(Watched::Items, started, clock, None, HUNG_MS), Verdict::Fine, "55s busy, not 65s");
        assert_eq!(advance(clock, PAUSE_GAP_MS), clock + PAUSE_GAP_MS, "a slow pass still counts");
    }

    #[test]
    fn a_run_replaces_eight_hung_workers_and_ends_as_hung_at_the_ninth() {
        for replaced in 0..MAX_REPLACEMENTS {
            assert_eq!(after_hang(replaced, true), AfterHang::Replace);
        }
        assert_eq!(after_hang(MAX_REPLACEMENTS, true), AfterHang::End);
        assert_eq!(after_hang(0, false), AfterHang::Carry, "nothing left for a new worker");
        assert_eq!(after_hang(MAX_REPLACEMENTS, false), AfterHang::Carry);
    }

    #[test]
    fn a_d3d11_batch_counts_only_once_confirmed_and_a_lost_device_leaves_it_suspect() {
        let mut batch = Batch::default();
        assert_eq!(batch.submit(4, Replay::Created), None);
        let refused = Replay::Refused(Reason::Shader, 0x8007_000e);
        assert_eq!(batch.submit(5, refused), Some((5, refused)), "a refusal is settled at once");
        let unbuilt = Replay::Unbuildable(Reason::Layout, 1);
        assert_eq!(batch.submit(6, unbuilt), Some((6, unbuilt)));
        assert_eq!(batch.submit(9, Replay::Created), None);
        assert_eq!((batch.len(), batch.items()), (2, &[4, 9][..]));
        assert_eq!(batch.confirm(false), (vec![4, 9], State::Created));
        assert!(batch.is_empty());
        batch.submit(10, Replay::Created);
        batch.submit(11, Replay::Created);
        let (lost, to) = batch.confirm(true);
        assert_eq!((lost, to), (vec![10, 11], State::Suspect), "never refused, so never kept out for good");
        assert!(State::Suspect.may_follow(State::Running as u8));
        assert_eq!(batch.confirm(false), (Vec::new(), State::Created));
    }

    fn parse(args: &[&str], logical: usize) -> Result<Options, String> {
        options(args.iter().map(|a| a.to_string()), logical)
    }

    #[test]
    fn the_warm_reads_its_command_line_with_defaults_for_what_the_launcher_leaves_out() {
        let base = ["--pack", "w.pack", "--states", "s.bin"];
        let plain = parse(&base, 16).unwrap();
        assert_eq!((plain.threads, plain.memory_mb, plain.isolate, plain.sdk_version), (14, 0, 0, 0));
        assert_eq!((plain.priority, plain.adapter, plain.parent), (Priority::BelowNormal, None, None));
        assert_eq!((plain.stop_event, plain.adapter_ids), (None, None));
        let full = [
            &base[..],
            &["--threads", "64", "--memory-mb", "8192", "--isolate", "3", "--priority", "idle", "--adapter", "1a2b"],
            &[
                "--adapter-id",
                "10de:2b85:1431196e",
                "--parent",
                "77",
                "--sdk-version",
                "616",
                "--stop-event",
                "Local\\stop",
            ],
        ]
        .concat();
        let read = parse(&full, 16).unwrap();
        assert_eq!((read.threads, read.memory_mb, read.isolate), (16, 8192, 3), "threads stay within the processors");
        assert_eq!((read.priority, read.adapter, read.parent), (Priority::Idle, Some(0x1a2b), Some(77)));
        assert_eq!(read.adapter_ids, Some((0x10de, 0x2b85, 0x1431_196e)));
        assert_eq!(parse(&[&base[..], &["--adapter-id", "10de"]].concat(), 8).unwrap_err(), "bad --adapter-id");
        assert_eq!(parse(&[&base[..], &["--adapter-id", "10de:2b85"]].concat(), 8).unwrap_err(), "bad --adapter-id");
        assert_eq!(read.sdk_version, 616);
        assert_eq!(read.stop_event.as_deref(), Some("Local\\stop"));
        assert_eq!(parse(&[&base[..], &["--priority", "normal"]].concat(), 2).unwrap().priority, Priority::Normal);
        assert_eq!(parse(&base, 2).unwrap().threads, 1, "never no thread");
        assert_eq!(parse(&[&base[..], &["--memory-mb", "lots"]].concat(), 8).unwrap_err(), "bad --memory-mb");
        assert_eq!(parse(&[&base[..], &["--memory-mb"]].concat(), 8).unwrap_err(), "--memory-mb needs a value");
        assert_eq!(parse(&["--pack", "w.pack"], 8).unwrap_err(), "--states is required");
        assert_eq!(parse(&[&base[..], &["--fast"]].concat(), 8).unwrap_err(), "unknown argument --fast");
        assert_eq!(plain.hung_ms, HUNG_MS, "a minute unless the launcher raises it");
        assert_eq!(parse(&[&base[..], &["--hung-ms", "240000"]].concat(), 8).unwrap().hung_ms, 240_000);
        assert_eq!(parse(&[&base[..], &["--hung-ms", "5"]].concat(), 8).unwrap().hung_ms, HUNG_MS, "never below it");
        assert_eq!(plain.ags, None, "a plain device unless AGS is asked for");
        assert!(!plain.no_flush, "D3DSCache flushes as usual unless asked");
        assert_eq!(plain.order, None, "the whole pack unless an order is given");
        let ordered = parse(&[&base[..], &["--order", "o.bin", "--eased", "2"]].concat(), 8).unwrap();
        assert_eq!((ordered.order, ordered.eased), (Some(PathBuf::from("o.bin")), 2));
        assert_eq!(plain.eased, 0, "every worker takes items unless the run is eased");
        assert!(parse(&[&base[..], &["--no-flush", "--threads", "4"]].concat(), 8).unwrap().no_flush);
        assert_eq!((plain.pso_seeds.len(), plain.pso_out), (0, None), "no pipeline cache file unless asked");
        let files = ["--pso-seed", "a.bin", "--pso-seed", "b.pso", "--pso-out", "c.pso"];
        let vulkan = parse(&[&base[..], &files].concat(), 8).unwrap();
        assert_eq!(vulkan.pso_seeds, vec![PathBuf::from("a.bin"), PathBuf::from("b.pso")]);
        assert_eq!(vulkan.pso_out, Some(PathBuf::from("c.pso")));
    }

    #[test]
    fn the_ags_dll_and_app_name_go_together_and_the_engine_name_is_optional() {
        let base = ["--pack", "w.pack", "--states", "s.bin"];
        let both = [&base[..], &["--ags-dll", "game/amd_ags_x64.dll", "--ags-app", "Client"]].concat();
        let read = parse(&both, 8).unwrap().ags.unwrap();
        assert_eq!((read.dll, read.app.as_str()), (PathBuf::from("game/amd_ags_x64.dll"), "Client"));
        assert_eq!(read.engine, "", "no engine name unless one is given");
        let engine = [&both[..], &["--ags-engine", "UnrealEngine4.26"]].concat();
        assert_eq!(parse(&engine, 8).unwrap().ags.unwrap().engine, "UnrealEngine4.26");
        let alone = "--ags-dll and --ags-app go together";
        assert_eq!(parse(&[&base[..], &["--ags-dll", "a.dll"]].concat(), 8).unwrap_err(), alone);
        assert_eq!(parse(&[&base[..], &["--ags-app", "Client"]].concat(), 8).unwrap_err(), alone);
        assert_eq!(parse(&[&base[..], &["--ags-dll", "a.dll", "--ags-app", ""]].concat(), 8).unwrap_err(), alone);
        assert_eq!(parse(&[&base[..], &["--ags-engine", "Unity"]].concat(), 8).unwrap().ags, None);
        assert_eq!(parse(&[&base[..], &["--ags-app"]].concat(), 8).unwrap_err(), "--ags-app needs a value");
    }

    #[test]
    fn only_ags_6_up_to_its_known_minor_version_is_used_and_only_a_registered_app_counts() {
        let packed = |major: i32, minor: i32, patch: i32| (major << 22) | (minor << 12) | patch;
        assert_eq!(ags_version(packed(6, 2, 0)), (6, 2));
        assert!(ags_known(packed(6, 0, 1)) && ags_known(packed(6, 2, 0)) && ags_known(packed(6, 3, 0)));
        assert!(!ags_known(packed(6, 4, 0)), "a newer minor version may lay its structures out otherwise");
        assert!(!ags_known(packed(5, 4, 2)) && !ags_known(packed(7, 0, 0)) && !ags_known(0));
        assert!(ags_registered(0b1000) && ags_registered(0xffff_ffff));
        assert!(!ags_registered(0b0111), "intrinsics and markers without app registration");
        assert_eq!(AGS_UNSPECIFIED_VERSION, 0xFFFF_AD00);
    }

    #[test]
    fn only_the_ags_build_peebify_ships_is_trusted() {
        let byte = |at: usize| u8::from_str_radix(&AGS_SHA256[at..at + 2], 16).unwrap();
        let pinned: Vec<u8> = (0..AGS_SHA256.len()).step_by(2).map(byte).collect();
        assert_eq!(pinned.len(), 32);
        assert!(ags_trusted(&pinned));
        let mut changed = pinned.clone();
        changed[31] ^= 1;
        assert!(!ags_trusted(&changed), "one changed byte");
        assert!(!ags_trusted(&pinned[..31]) && !ags_trusted(&[]), "a cut digest");
    }

    #[cfg(windows)]
    #[test]
    fn the_file_keeps_each_store_and_reads_back_only_for_its_own_run() {
        let dir = std::env::temp_dir().join(format!("peebify-warm-states-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("states.bin");
        let file = StatesFile::create(&path, 77, 4).unwrap();
        assert!(file.set(0, State::Running) && file.set(0, State::Created));
        assert!(file.set(1, State::Running) && file.set(1, State::Refused));
        assert!(file.set(2, State::Running));
        assert!(!file.set(0, State::Refused), "a final state stays");
        assert!(!file.set(4, State::Running), "past the last item");
        assert_eq!(file.get(2), Some(State::Running as u8));
        let live = read(&path, 77, 4).unwrap();
        assert_eq!(live, vec![2, 3, 1, 0], "readable while the helper runs");
        drop(file);
        assert_eq!(read(&path, 77, 4), Some(vec![2, 3, 1, 0]), "and after it ends");
        assert_eq!(read(&path, 78, 4), None, "another process");
        assert_eq!(read(&path, 77, 5), None, "another item count");
        assert_eq!(read(&dir.join("missing.bin"), 77, 4), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
