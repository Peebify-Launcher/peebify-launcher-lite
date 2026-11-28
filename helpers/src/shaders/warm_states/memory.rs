// ------------ Warm Memory Rules ------------
// The warm helper's memory rules: the budget that holds workers back in a D3D12 run, and when a compiler that keeps
// growing ends its run to be started afresh.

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
// A create the runtime or driver had no memory for is starved, not refused. Beside other items it ends the run, so a
// fresh process tries it alone; starved alone (isolated, or the only worker's) it is left for the next compile.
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
        assert!(!outgrown(&Held { done: 0, ..held(13_000, 6_144, 6_000, 32_000) }), "not before it finished something");
        assert!(!outgrown(&held(900, 400, 100, 32_000)), "it hasn't grown a gigabyte");
        assert!(outgrown(&held(13_000, 6_144, 0, 0)), "an unknown total can't say there is plenty");
        assert!(plentiful(9_025, 9_025, 32_000) && !plentiful(9_024, 9_025, 32_000) && !plentiful(1, 1, 0));
    }

    #[test]
    fn a_pc_nearly_out_of_memory_starts_a_compiler_afresh_only_while_it_still_grows() {
        let low = |low_for_ms: u64, growing: bool| Held { low_for_ms, growing, ..held(2_000, 0, 1_000, 32_000) };
        assert!(!outgrown(&low(LOW_MEMORY_MS - 1, true)), "low memory for under 10s");
        assert!(outgrown(&low(LOW_MEMORY_MS, true)), "the PC is nearly out of memory");
        assert!(!outgrown(&low(LOW_MEMORY_MS, false)), "another program holds the memory, so a restart frees nothing");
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
        assert!(out_of_memory(E_OUTOFMEMORY) && out_of_memory(NOT_ENOUGH_MEMORY) && out_of_memory(COMMITMENT_LIMIT));
        assert!(!out_of_memory(0x8007_0057) && !out_of_memory(0x887A_0005) && !out_of_memory(0));
        assert!(starved_alone(1, 2, 16), "an isolated item ran on its own");
        assert!(!starved_alone(2, 2, 16), "beside others the PC may just have been short");
        assert!(starved_alone(9, 0, 1), "the only worker's item");
    }

    fn run_budget(budget: &mut Budget, from: u64, to: u64, used: impl Fn(u64) -> u64, low: bool) -> Vec<(u64, Step)> {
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
        assert_eq!(run_budget(&mut budget, 5_200, 10_100, |_| 7_200, false), [], "5s go by before the drop is judged");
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
        assert_eq!((held.allowed, held.kept), (19, 2_300), "a useless drop counts the excess but a low PC keeps it");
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
        assert_eq!(run_budget(&mut budget, 61_100, 200_000, |_| 5_500, false), [], "none while it is near its budget");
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
        assert_eq!(run_budget(&mut budget, 5_200, 35_100, |_| 4_900, false), [], "under the limit but not well under");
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
