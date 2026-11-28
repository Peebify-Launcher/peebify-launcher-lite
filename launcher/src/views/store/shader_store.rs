// ------------ Shader Store ------------
// The running jobs and their recent speed, the queue, the last overview and the sharing status as the backend reports
// them, plus the master switch. Every write says whether it changed anything, so Changed::SHADERS is marked only then.

use std::collections::HashMap;

use crate::views::lib::ipc_shaders::{
    CloudStatus, ShaderGameStatus, ShaderJob, ShaderOverview, ShaderPhase, ShaderQueueState,
};
use crate::views::lib::shaders_charts::{listed_rates, next_rates, RateHistory};
use crate::views::lib::shaders_queue::same_queue;

const ENDED: [ShaderPhase; 4] = [ShaderPhase::Idle, ShaderPhase::Done, ShaderPhase::Stopped, ShaderPhase::Error];

// ------------ Unchanged Rows ------------
// A new overview keeps the old one when nothing but the queue or the sharing status moved (the store holds those
// apart), and otherwise names the rows that changed so only those redraw.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shared {
    Same,
    Changed { rows: Vec<String> },
}

// Tells whether a new overview changed anything beyond the queue and sharing status, and which rows moved.
pub fn share_unchanged(previous: Option<&ShaderOverview>, next: &ShaderOverview) -> Shared {
    let Some(previous) = previous else {
        return Shared::Changed { rows: next.games.iter().map(|g| g.game_id.clone()).collect() };
    };
    let rest = |overview: &ShaderOverview| ShaderOverview {
        games: Vec::new(),
        queue: ShaderQueueState::default(),
        cloud: CloudStatus::default(),
        ..overview.clone()
    };
    if next.games == previous.games && rest(next) == rest(previous) {
        return Shared::Same;
    }
    let unchanged = |row: &ShaderGameStatus| previous.games.iter().any(|old| old == row);
    Shared::Changed { rows: next.games.iter().filter(|row| !unchanged(row)).map(|g| g.game_id.clone()).collect() }
}

// ------------ The Store ------------

#[derive(Default)]
pub struct ShaderStore {
    pub jobs: HashMap<String, ShaderJob>,
    pub rates: HashMap<String, RateHistory>,
    pub overview: Option<ShaderOverview>,
    pub queue: ShaderQueueState,
    pub queue_rev: u64,
    pub cloud: Option<CloudStatus>,
    pub cloud_at: f64,
}

impl ShaderStore {
    // Takes a new overview, keeping parts that did not move, and tells whether anything changed.
    pub fn set_overview(&mut self, overview: ShaderOverview, requested_at: f64) -> bool {
        let shared = share_unchanged(self.overview.as_ref(), &overview);
        let queue_moved = !same_queue(&self.queue, &overview.queue);
        let cloud_moved = self.cloud_at < requested_at && self.cloud.as_ref() != Some(&overview.cloud);
        if shared == Shared::Same && !queue_moved && !cloud_moved {
            return false;
        }
        if queue_moved {
            self.queue = overview.queue.clone();
        }
        if cloud_moved {
            self.cloud = Some(overview.cloud.clone());
        }
        if shared != Shared::Same {
            self.overview = Some(overview);
        }
        listed_rates(&mut self.rates, &self.queue);
        true
    }

    // Stores a new compile queue unless it is the same, and tells whether it moved.
    pub fn set_queue(&mut self, queue: ShaderQueueState) -> bool {
        if same_queue(&self.queue, &queue) {
            return false;
        }
        listed_rates(&mut self.rates, &queue);
        self.queue = queue;
        true
    }

    // Stores a queue sent by the backend and counts the event so the page refreshes.
    pub fn set_queue_from_event(&mut self, queue: ShaderQueueState) -> bool {
        let moved = self.set_queue(queue);
        if moved {
            self.queue_rev += 1;
        }
        moved
    }

    // Stores a sharing status event and tells whether it differed from the last one.
    pub fn set_cloud(&mut self, cloud: CloudStatus, now_ms: f64) -> bool {
        self.cloud_at = now_ms;
        if self.cloud.as_ref() == Some(&cloud) {
            return false;
        }
        self.cloud = Some(cloud);
        true
    }

    // Takes a job progress event, dropping the job once it ended, and tells whether anything moved.
    pub fn apply(&mut self, job: ShaderJob, now_ms: f64) -> bool {
        let rates_moved = next_rates(&mut self.rates, &job, now_ms);
        let jobs_moved = if ENDED.contains(&job.phase) {
            self.jobs.remove(&job.game_id).is_some()
        } else if self.jobs.get(&job.game_id) == Some(&job) {
            false
        } else {
            self.jobs.insert(job.game_id.clone(), job);
            true
        };
        rates_moved || jobs_moved
    }
}

// Tells whether shader pre-compilation is on, which it is unless turned off.
pub fn master(values: &HashMap<String, String>) -> bool {
    values.get("shaderPrecompile").map(String::as_str) != Some("false")
}

// ------------ Tests ------------
// Unchanged rows, the sharing status against older overviews, the queue from overviews, events and local reorders, and
// the progress events with their speed history.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::lib::ipc_shaders::{
        CloudState, ShaderCache, ShaderCoverage, ShaderEngine, ShaderGpu, ShaderJobKind, ShaderMemory, ShaderQueueItem,
        ShaderQueueSource, ShaderStatusCode, ShaderThreads, ShaderVendor, ShaderWaitingFor,
    };
    use crate::views::lib::shaders::is_scanning;

    fn game(game_id: &str, pending: f64) -> ShaderGameStatus {
        ShaderGameStatus {
            game_id: game_id.into(),
            engine: Some(ShaderEngine::Unity),
            supported: true,
            ready: pending > 0.0,
            status: ShaderStatusCode::Compiled,
            api: "dx11".into(),
            enabled: true,
            shaders: 10.0,
            items: 8.0,
            pending,
            compiled: 8.0 - pending,
            coverage: ShaderCoverage::Files,
            recordable: true,
            ..ShaderGameStatus::default()
        }
    }

    fn cloud(state: CloudState, have: f64) -> CloudStatus {
        CloudStatus { state, have, ..CloudStatus::default() }
    }

    fn queue_of(ids: &[&str], running: bool) -> ShaderQueueState {
        let items = ids
            .iter()
            .enumerate()
            .map(|(i, id)| ShaderQueueItem {
                game_id: id.to_string(),
                source: ShaderQueueSource::Manual,
                running: running && i == 0,
                waiting_for: match (running, i) {
                    (true, 0) => None,
                    (true, _) => Some(ShaderWaitingFor::Turn),
                    _ => Some(ShaderWaitingFor::Start),
                },
                ..ShaderQueueItem::default()
            })
            .collect();
        ShaderQueueState {
            started: running,
            head: running.then(|| ids[0].to_string()),
            items,
            ..ShaderQueueState::default()
        }
    }

    fn overview(
        games: Vec<ShaderGameStatus>,
        used: f64,
        queue: ShaderQueueState,
        status: CloudStatus,
    ) -> ShaderOverview {
        ShaderOverview {
            gpu: Some(ShaderGpu { vendor: ShaderVendor::Nvidia, name: "GPU".into(), driver_version: "1".into() }),
            cache: ShaderCache { used_bytes: used, free_bytes: Some(5.0), can_change: true, ..ShaderCache::default() },
            threads: ShaderThreads { auto: 6.0, max: 8.0, ..ShaderThreads::default() },
            memory: ShaderMemory { auto: 6.0, max: 30.0, ram_gb: 32.0 },
            queue,
            games,
            cloud: status,
            ..ShaderOverview::default()
        }
    }

    fn plain(games: Vec<ShaderGameStatus>, used: f64) -> ShaderOverview {
        overview(games, used, ShaderQueueState::default(), cloud(CloudState::Synced, 5.0))
    }

    fn job(game_id: &str, phase: ShaderPhase) -> ShaderJob {
        ShaderJob { game_id: game_id.into(), phase, ..ShaderJob::default() }
    }

    // ------------ shareUnchanged ------------

    #[test]
    fn keeps_the_very_same_overview_when_nothing_changed() {
        let before = plain(vec![game("a", 0.0), game("b", 0.0)], 100.0);
        assert_eq!(share_unchanged(Some(&before), &plain(vec![game("a", 0.0), game("b", 0.0)], 100.0)), Shared::Same);
    }

    #[test]
    fn names_only_the_rows_that_changed_so_only_the_changed_row_redraws() {
        let before = plain(vec![game("a", 0.0), game("b", 0.0)], 100.0);
        let after = plain(vec![game("a", 0.0), game("b", 4.0)], 100.0);
        assert_eq!(share_unchanged(Some(&before), &after), Shared::Changed { rows: vec!["b".into()] });
        let mut store = ShaderStore::default();
        store.set_overview(before, 1.0);
        assert!(store.set_overview(after, 2.0));
        assert_eq!(store.overview.as_ref().map(|o| o.games[1].pending), Some(4.0));
    }

    #[test]
    fn keeps_every_row_when_only_the_summary_changed() {
        let before = plain(vec![game("a", 0.0)], 100.0);
        let after = plain(vec![game("a", 0.0)], 200.0);
        assert_eq!(share_unchanged(Some(&before), &after), Shared::Changed { rows: Vec::new() });
        let mut store = ShaderStore::default();
        store.set_overview(before, 1.0);
        assert!(store.set_overview(after, 2.0));
        assert_eq!(store.overview.as_ref().map(|o| o.cache.used_bytes), Some(200.0));
    }

    #[test]
    fn takes_the_first_overview_as_it_is() {
        let first = plain(vec![game("a", 0.0)], 100.0);
        assert_eq!(share_unchanged(None, &first), Shared::Changed { rows: vec!["a".into()] });
        let mut store = ShaderStore::default();
        assert!(store.set_overview(first.clone(), 1.0));
        assert_eq!(store.overview, Some(first));
    }

    #[test]
    fn keeps_the_overview_when_only_the_queue_or_the_sharing_status_changed() {
        let before = plain(vec![game("a", 0.0)], 100.0);
        let queued = overview(vec![game("a", 0.0)], 100.0, queue_of(&["a"], true), cloud(CloudState::Synced, 5.0));
        assert_eq!(share_unchanged(Some(&before), &queued), Shared::Same);
        let checking =
            overview(vec![game("a", 0.0)], 100.0, ShaderQueueState::default(), cloud(CloudState::Checking, 5.0));
        assert_eq!(share_unchanged(Some(&before), &checking), Shared::Same);
        let reordered = plain(vec![game("b", 0.0), game("a", 0.0)], 100.0);
        let two = plain(vec![game("a", 0.0), game("b", 0.0)], 100.0);
        assert_eq!(share_unchanged(Some(&two), &reordered), Shared::Changed { rows: Vec::new() });
    }

    // ------------ Sharing Status ------------

    #[test]
    fn takes_the_status_from_the_overview() {
        let mut store = ShaderStore::default();
        store.set_overview(plain(vec![game("a", 0.0)], 100.0), 10.0);
        assert_eq!(store.cloud.map(|c| c.state), Some(CloudState::Synced));
    }

    #[test]
    fn lets_a_newer_event_win_over_an_overview_asked_for_before_it() {
        let mut store = ShaderStore::default();
        store.set_overview(plain(vec![game("a", 0.0)], 100.0), 10.0);
        store.set_cloud(cloud(CloudState::Checking, 5.0), 50.0);
        let event_at = store.cloud_at;
        store.set_overview(plain(vec![game("a", 0.0)], 200.0), event_at - 1.0);
        assert_eq!(store.cloud.as_ref().map(|c| c.state), Some(CloudState::Checking));
        let newer = overview(vec![game("a", 0.0)], 300.0, ShaderQueueState::default(), cloud(CloudState::Synced, 9.0));
        store.set_overview(newer, event_at + 1.0);
        assert_eq!(store.cloud.map(|c| c.have), Some(9.0));
    }

    #[test]
    fn keeps_the_same_status_when_an_event_changes_nothing() {
        let mut store = ShaderStore::default();
        assert!(store.set_cloud(cloud(CloudState::Synced, 5.0), 1.0));
        assert!(!store.set_cloud(cloud(CloudState::Synced, 5.0), 2.0));
        assert_eq!(store.cloud_at, 2.0);
    }

    #[test]
    fn leaves_the_overview_and_its_rows_alone_on_an_event() {
        let mut store = ShaderStore::default();
        store.set_overview(plain(vec![game("a", 0.0)], 100.0), 10.0);
        let before = store.overview.clone();
        let offline = CloudStatus { retry_at_ms: Some(5000.0), ..cloud(CloudState::Offline, 5.0) };
        assert!(store.set_cloud(offline, 20.0));
        assert_eq!(store.overview, before);
        assert_eq!(store.cloud.map(|c| c.state), Some(CloudState::Offline));
    }

    // ------------ setOverview ------------

    #[test]
    fn takes_the_queue_from_the_overview_without_counting_it_as_an_event() {
        let mut store = ShaderStore::default();
        let queued = overview(vec![game("a", 0.0)], 100.0, queue_of(&["a"], false), cloud(CloudState::Synced, 5.0));
        store.set_overview(queued, 1.0);
        assert_eq!(store.queue.items.iter().map(|i| i.game_id.as_str()).collect::<Vec<_>>(), ["a"]);
        assert_eq!(store.queue_rev, 0);
    }

    #[test]
    fn keeps_the_same_queue_when_the_overview_carries_the_same_queue() {
        let mut store = ShaderStore::default();
        let at = |used| overview(vec![game("a", 0.0)], used, queue_of(&["a"], false), cloud(CloudState::Synced, 5.0));
        store.set_overview(at(100.0), 1.0);
        let first = store.queue.clone();
        assert!(store.set_overview(at(200.0), 2.0));
        assert_eq!(store.queue, first);
        assert!(!store.set_overview(at(200.0), 3.0));
    }

    // ------------ Queue Events ------------

    #[test]
    fn stores_the_queue_and_counts_the_event_so_the_page_refreshes() {
        let mut store = ShaderStore::default();
        assert!(store.set_queue_from_event(queue_of(&["a", "b"], true)));
        assert!(store.queue.started);
        assert_eq!(store.queue.items.len(), 2);
        assert_eq!(store.queue_rev, 1);
    }

    #[test]
    fn ignores_an_event_that_changes_nothing() {
        let mut store = ShaderStore::default();
        store.set_queue_from_event(queue_of(&["a"], false));
        let before = store.queue.clone();
        assert!(!store.set_queue_from_event(queue_of(&["a"], false)));
        assert_eq!(store.queue, before);
        assert_eq!(store.queue_rev, 1);
    }

    #[test]
    fn applies_a_local_reorder_without_counting_it_as_an_event() {
        let mut store = ShaderStore::default();
        store.set_queue_from_event(queue_of(&["a", "b"], false));
        assert!(store.set_queue(queue_of(&["b", "a"], false)));
        assert_eq!(store.queue.items.iter().map(|i| i.game_id.as_str()).collect::<Vec<_>>(), ["b", "a"]);
        assert_eq!(store.queue_rev, 1);
    }

    // ------------ Progress Events ------------

    #[test]
    fn keeps_a_running_job_and_drops_it_once_it_ended() {
        let mut store = ShaderStore::default();
        assert!(store.apply(ShaderJob { done: 5.0, total: 10.0, ..job("a", ShaderPhase::Compiling) }, 0.0));
        assert_eq!(store.jobs["a"].done, 5.0);
        assert!(!store.apply(ShaderJob { done: 5.0, total: 10.0, ..job("a", ShaderPhase::Compiling) }, 1.0));
        assert!(store.apply(job("a", ShaderPhase::Done), 2.0));
        assert!(!store.jobs.contains_key("a"));
        assert!(!store.apply(job("a", ShaderPhase::Done), 3.0));
    }

    #[test]
    fn keeps_a_scan_job_apart_from_the_compile_of_another_game() {
        let mut store = ShaderStore::default();
        store.apply(ShaderJob { kind: ShaderJobKind::Scan, ..job("a", ShaderPhase::Scanning) }, 0.0);
        store.apply(job("b", ShaderPhase::Scanning), 0.0);
        assert!(store.queue.items.is_empty());
        assert_eq!([store.jobs["a"].kind, store.jobs["b"].kind], [ShaderJobKind::Scan, ShaderJobKind::Compile]);
        assert_eq!([is_scanning(store.jobs.get("a")), is_scanning(store.jobs.get("b"))], [true, false]);
    }

    #[test]
    fn remembers_how_fast_a_compile_runs_while_its_game_is_queued_and_forgets_it_once_the_game_leaves() {
        let mut store = ShaderStore::default();
        let speed = |store: &ShaderStore| store.rates.get("a").map(|rates| rates.values.clone());
        store.set_queue_from_event(queue_of(&["a"], true));
        store.apply(ShaderJob { rate: 120.0, ..job("a", ShaderPhase::Compiling) }, 0.0);
        assert_eq!(speed(&store), Some(vec![120.0]));
        store.apply(job("a", ShaderPhase::Stopped), 10.0);
        assert_eq!(speed(&store), Some(vec![120.0]));
        store.set_queue_from_event(queue_of(&["a", "b"], false));
        assert_eq!(speed(&store), Some(vec![120.0]));
        store.set_queue_from_event(queue_of(&["b"], false));
        assert_eq!(speed(&store), None);
    }

    #[test]
    fn the_master_switch_is_on_unless_it_was_turned_off() {
        let values = |value: &str| HashMap::from([("shaderPrecompile".to_string(), value.to_string())]);
        assert!(master(&HashMap::new()));
        assert!(master(&values("true")));
        assert!(!master(&values("false")));
    }
}
