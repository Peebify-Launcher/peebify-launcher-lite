// ------------ Queue Store ------------
// The live download queue as last sent by the backend, minus updates that changed nothing, and the watches that tell
// whether a job a call asked for has reached the queue.

use crate::views::app::{Cx, Screens};
use crate::views::lib::ipc_games::{QueueJob, ENDED_PHASES};

pub type OnQueued = Box<dyn FnOnce(&mut Cx<'_>, &mut Screens)>;

// Tells whether two queue jobs match in every field a screen shows.
pub fn job_equals(a: &QueueJob, b: &QueueJob) -> bool {
    a.id == b.id
        && a.game_id == b.game_id
        && a.kind == b.kind
        && a.base_kind == b.base_kind
        && a.phase == b.phase
        && a.total == b.total
        && a.downloaded == b.downloaded
        && a.percent == b.percent
        && a.speed == b.speed
        && a.network_speed == b.network_speed
        && a.disk_speed == b.disk_speed
        && a.eta_secs == b.eta_secs
        && a.paused == b.paused
        && a.parked == b.parked
        && a.waiting_network == b.waiting_network
        && a.held_for_game == b.held_for_game
        && a.checking == b.checking
        && a.message == b.message
        && a.warning == b.warning
        && a.error == b.error
        && a.error_code == b.error_code
        && a.freed_bytes == b.freed_bytes
        && a.freed_files == b.freed_files
}

// Tells whether two job lists hold equal jobs in the same order.
fn jobs_equal(a: &[QueueJob], b: &[QueueJob]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| job_equals(a, b))
}

// Tells whether the queue holds an unfinished job of the game and one of the given kinds.
fn ours(jobs: &[QueueJob], game_id: &str, kinds: &[&str]) -> bool {
    jobs.iter().any(|job| {
        job.game_id == game_id
            && kinds.contains(&job.base_kind_or_kind())
            && !ENDED_PHASES.contains(&job.phase.as_str())
    })
}

// ------------ Watches ------------
// Set before a call that queues a job, taken (handing back its callback) when a job of that game and kind first shows
// up unfinished. A job already queued when the watch began is not the call's own, so no watch is kept for it.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchId(u64);

struct Watch {
    id: u64,
    game_id: String,
    kinds: &'static [&'static str],
    taken: bool,
    on_queued: Option<OnQueued>,
}

pub struct JobsSet {
    pub changed: bool,
    pub queued: Vec<OnQueued>,
}

#[derive(Default)]
pub struct QueueStore {
    pub jobs: Vec<QueueJob>,
    pub hydrated: bool,
    watches: Vec<Watch>,
    made: u64,
}

impl QueueStore {
    // Stores a new job list unless it changed nothing, and hands back the callbacks of watches it took.
    pub fn set_jobs(&mut self, jobs: Vec<QueueJob>) -> JobsSet {
        if self.hydrated && jobs_equal(&self.jobs, &jobs) {
            return JobsSet { changed: false, queued: Vec::new() };
        }
        self.jobs = jobs;
        self.hydrated = true;
        let mut queued = Vec::new();
        for watch in &mut self.watches {
            if watch.taken || !ours(&self.jobs, &watch.game_id, watch.kinds) {
                continue;
            }
            watch.taken = true;
            queued.extend(watch.on_queued.take());
        }
        JobsSet { changed: true, queued }
    }

    // Starts watching for the game's next job of the given kinds, skipped when one is already queued.
    pub fn watch(&mut self, game_id: &str, kinds: &'static [&'static str], on_queued: Option<OnQueued>) -> WatchId {
        self.made += 1;
        let id = WatchId(self.made);
        if !ours(&self.jobs, game_id, kinds) {
            self.watches.push(Watch { id: id.0, game_id: game_id.to_string(), kinds, taken: false, on_queued });
        }
        id
    }

    // Tells whether the watched job has reached the queue.
    pub fn taken(&self, watch: WatchId) -> bool {
        self.watches.iter().any(|kept| kept.id == watch.0 && kept.taken)
    }

    // Stops a watch and tells whether its job had reached the queue.
    pub fn stop(&mut self, watch: WatchId) -> bool {
        let taken = self.taken(watch);
        self.watches.retain(|kept| kept.id != watch.0);
        taken
    }
}

// ------------ Tests ------------
// Equal job lists change nothing once hydrated, any listed field counts as a change, and a watch takes only a job that
// appears after it began.

#[cfg(test)]
mod tests {
    use super::*;

    fn job(game_id: &str, kind: &str, phase: &str) -> QueueJob {
        QueueJob {
            id: game_id.to_string(),
            game_id: game_id.to_string(),
            kind: kind.to_string(),
            base_kind: Some(kind.to_string()),
            phase: phase.to_string(),
            ..QueueJob::default()
        }
    }

    #[test]
    fn the_first_list_always_lands_and_an_equal_one_changes_nothing() {
        let mut store = QueueStore::default();
        assert!(store.set_jobs(Vec::new()).changed);
        assert!(store.hydrated);
        assert!(!store.set_jobs(Vec::new()).changed);
        assert!(store.set_jobs(vec![job("wuwa", "update", "queued")]).changed);
        assert!(!store.set_jobs(vec![job("wuwa", "update", "queued")]).changed);
    }

    #[test]
    fn every_listed_field_counts_as_a_change() {
        let base = job("wuwa", "update", "downloading");
        let changes: Vec<fn(&mut QueueJob)> = vec![
            |j| j.percent = 5.0,
            |j| j.speed = 1.0,
            |j| j.network_speed = 1.0,
            |j| j.disk_speed = 1.0,
            |j| j.eta_secs = 9.0,
            |j| j.paused = true,
            |j| j.parked = true,
            |j| j.waiting_network = true,
            |j| j.held_for_game = true,
            |j| j.checking = true,
            |j| j.warning = true,
            |j| j.message = Some("Checking".to_string()),
            |j| j.error = Some("Disk full.".to_string()),
            |j| j.error_code = Some("disk".to_string()),
            |j| j.base_kind = None,
            |j| j.total = 10.0,
            |j| j.downloaded = 2.0,
            |j| j.freed_bytes = 4096.0,
            |j| j.freed_files = 3.0,
        ];
        for change in changes {
            let mut other = base.clone();
            change(&mut other);
            assert!(!job_equals(&base, &other), "{other:?}");
        }
        assert!(job_equals(&base, &base.clone()));
    }

    #[test]
    fn a_watch_is_taken_once_when_its_job_shows_up_unfinished() {
        let mut store = QueueStore::default();
        let watch = store.watch("genshin", &["install", "update"], Some(Box::new(|_, _| {})));
        assert!(!store.taken(watch));
        assert!(store.set_jobs(vec![job("genshin", "cleanup", "queued")]).queued.is_empty());
        assert_eq!(store.set_jobs(vec![job("genshin", "update", "queued")]).queued.len(), 1);
        assert!(store.taken(watch));
        assert!(store.set_jobs(vec![job("genshin", "update", "downloading")]).queued.is_empty());
        assert!(store.stop(watch));
        assert!(!store.taken(watch));
    }

    #[test]
    fn an_ended_job_or_another_game_does_not_take_a_watch() {
        let mut store = QueueStore::default();
        let watch = store.watch("genshin", &["move"], None);
        store.set_jobs(vec![job("genshin", "move", "done"), job("hsr", "move", "moving")]);
        assert!(!store.stop(watch));
    }
}
