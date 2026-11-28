// ------------ Download Stores ------------
// What the Downloads page shows beyond the live queue: the recent speed of each job and the jobs that finished. The
// queue itself is in queue_store.rs, which the drawer reads too.

use std::collections::HashMap;
use std::time::Duration;

use serde_json::{json, Map, Value};

use crate::backend::system::ui_state;
use crate::views::app::Cx;
use crate::views::lib::download::is_active_job;
use crate::views::lib::hooks::now_ms;
use crate::views::lib::ipc_games::QueueJob;
use super::Changed;

// ------------ Speed History ------------
// The last minute of network and disk write speed per job, sampled every second while any job is active, to draw the
// two graphs. A paused, waiting or held job samples zero; a queued one is left out.

pub const SPEED_WINDOW: usize = 60;
const SAMPLE: Duration = Duration::from_millis(1000);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpeedSamples {
    pub network: Vec<f64>,
    pub disk: Vec<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpeedSample {
    pub network: f64,
    pub disk: f64,
}

// Returns the samples with the next one added, keeping only the last minute.
fn push_capped(samples: &[f64], next: f64) -> Vec<f64> {
    let mut out: Vec<f64> = samples.iter().copied().chain(std::iter::once(next)).collect();
    let extra = out.len().saturating_sub(SPEED_WINDOW);
    out.drain(..extra);
    out
}

// Returns this second's speed per active job, with idle jobs at zero and queued ones left out.
pub fn job_speeds(jobs: &[QueueJob]) -> Vec<(String, SpeedSample)> {
    let active = jobs.iter().filter(|job| is_active_job(job) && job.phase != "queued");
    active
        .map(|job| {
            let idle = job.paused || job.waiting_network || job.held_for_game;
            let sample = if idle {
                SpeedSample { network: 0.0, disk: 0.0 }
            } else {
                SpeedSample { network: job.network_speed.max(0.0), disk: job.disk_speed.max(0.0) }
            };
            (job.id.clone(), sample)
        })
        .collect()
}

// ------------ Download History ------------
// The last few finished, cancelled or failed jobs, newest first, so the Downloads page can still show them. Kept in
// the interface state file; an entry from an older build loses its unknown fields and an unknown phase is a failure.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryPhase {
    Done,
    Cancelled,
    Error,
}

impl HistoryPhase {
    // Returns the phase as it is saved in the history.
    fn as_str(self) -> &'static str {
        match self {
            HistoryPhase::Done => "done",
            HistoryPhase::Cancelled => "cancelled",
            HistoryPhase::Error => "error",
        }
    }

    // Reads a saved phase, counting any unknown one as a failure.
    fn of(phase: &str) -> HistoryPhase {
        match phase {
            "done" => HistoryPhase::Done,
            "cancelled" => HistoryPhase::Cancelled,
            _ => HistoryPhase::Error,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HistoryEntry {
    pub key: String,
    pub game_id: String,
    pub kind: String,
    pub phase: HistoryPhase,
    pub error: Option<String>,
    pub message: Option<String>,
    pub finished_at: f64,
    pub freed_bytes: f64,
}

const HISTORY_KEY: &str = "downloadHistory";
const MAX_ENTRIES: usize = 20;

// Reads the saved download history, skipping entries that are not objects.
pub fn history_from(saved: Option<&Value>) -> Vec<HistoryEntry> {
    let entries = saved.and_then(Value::as_array).into_iter().flatten().filter(|entry| entry.is_object());
    entries
        .map(|e| {
            let text = |name: &str| e.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
            let maybe = |name: &str| e.get(name).and_then(Value::as_str).map(str::to_string);
            HistoryEntry {
                key: text("key"),
                game_id: text("gameId"),
                kind: text("kind"),
                phase: HistoryPhase::of(&text("phase")),
                error: maybe("error"),
                message: maybe("message"),
                finished_at: e.get("finishedAt").and_then(Value::as_f64).unwrap_or(0.0),
                freed_bytes: e.get("freedBytes").and_then(Value::as_f64).unwrap_or(0.0),
            }
        })
        .collect()
}

// Turns the history into the value saved in the interface state file.
pub fn history_value(entries: &[HistoryEntry]) -> Value {
    let saved = entries.iter().map(|e| {
        let mut entry = Map::new();
        entry.insert("key".to_string(), json!(e.key));
        entry.insert("gameId".to_string(), json!(e.game_id));
        entry.insert("kind".to_string(), json!(e.kind));
        entry.insert("phase".to_string(), json!(e.phase.as_str()));
        entry.insert("error".to_string(), json!(e.error));
        entry.insert("message".to_string(), json!(e.message));
        entry.insert("finishedAt".to_string(), json!(e.finished_at));
        if e.freed_bytes > 0.0 {
            entry.insert("freedBytes".to_string(), json!(e.freed_bytes));
        }
        Value::Object(entry)
    });
    Value::Array(saved.collect())
}

// ------------ The Store ------------

#[derive(Default)]
pub struct Downloads {
    pub by_job: HashMap<String, SpeedSamples>,
    pub history: Vec<HistoryEntry>,
    sampler: u64,
    sampling: bool,
}

impl Downloads {
    // Loads the download history saved by an earlier run.
    pub fn restore(&mut self) {
        self.history = history_from(ui_state::get(HISTORY_KEY).as_ref());
    }

    // Adds a sample per job and drops jobs no longer sampled, telling whether anything changed.
    pub fn sample(&mut self, speeds: &[(String, SpeedSample)]) -> bool {
        if speeds.is_empty() {
            let had = !self.by_job.is_empty();
            self.by_job.clear();
            return had;
        }
        let mut next = HashMap::new();
        for (id, speed) in speeds {
            let prev = self.by_job.get(id).cloned().unwrap_or_default();
            let samples = SpeedSamples {
                network: push_capped(&prev.network, speed.network),
                disk: push_capped(&prev.disk, speed.disk),
            };
            next.insert(id.clone(), samples);
        }
        self.by_job = next;
        true
    }

    // Puts an ended job at the top of the history, keeping only the newest twenty.
    pub fn add(&mut self, job: &QueueJob, now: f64) {
        let entry = HistoryEntry {
            key: format!("{}-{}", job.id, now as u64),
            game_id: job.game_id.clone(),
            kind: job.kind.clone(),
            phase: HistoryPhase::of(&job.phase),
            error: job.error.clone(),
            message: job.message.clone(),
            finished_at: now,
            freed_bytes: if job.phase == "done" { job.freed_bytes.max(0.0) } else { 0.0 },
        };
        self.history.insert(0, entry);
        self.history.truncate(MAX_ENTRIES);
    }
}

// ------------ Changes ------------
// The sampler runs once a second while a job is active and clears the graphs when the last one ends; whoever sees the
// queue change calls `sync_sampler`.

// Adds an ended job to the history and saves it.
pub fn add_history(cx: &mut Cx<'_>, job: &QueueJob) {
    let downloads = &mut cx.stores.downloads;
    downloads.add(job, now_ms());
    ui_state::put(HISTORY_KEY, history_value(&downloads.history));
    cx.stores.changed.insert(Changed::DOWNLOADS);
}

// Empties the download history and saves it empty.
pub fn clear_history(cx: &mut Cx<'_>) {
    cx.stores.downloads.history.clear();
    ui_state::put(HISTORY_KEY, json!([]));
    cx.stores.changed.insert(Changed::DOWNLOADS);
}

// Starts the once-a-second sampler while a job is active and clears the graphs once none are.
pub fn sync_sampler(cx: &mut Cx<'_>) {
    let active = cx.stores.queue.jobs.iter().any(is_active_job);
    let downloads = &mut cx.stores.downloads;
    if active == downloads.sampling {
        return;
    }
    downloads.sampling = active;
    downloads.sampler += 1;
    if active {
        let run = downloads.sampler;
        cx.after(SAMPLE, move |cx, _| tick(cx, run));
    } else if downloads.sample(&[]) {
        cx.stores.changed.insert(Changed::DOWNLOADS);
    }
}

// Takes one speed sample and schedules the next, stopping once a newer sampler run took over.
fn tick(cx: &mut Cx<'_>, run: u64) {
    if cx.stores.downloads.sampler != run {
        return;
    }
    let speeds = job_speeds(&cx.stores.queue.jobs);
    if cx.stores.downloads.sample(&speeds) {
        cx.stores.changed.insert(Changed::DOWNLOADS);
    }
    cx.after(SAMPLE, move |cx, _| tick(cx, run));
}

// ------------ Tests ------------
// The speed window, which jobs are sampled, and history entries saved without old fields.

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: &str, phase: &str, change: impl FnOnce(&mut QueueJob)) -> QueueJob {
        let mut job = QueueJob {
            id: id.to_string(),
            game_id: "hsr".to_string(),
            kind: "update".to_string(),
            phase: phase.to_string(),
            network_speed: 5.0,
            disk_speed: 3.0,
            ..QueueJob::default()
        };
        change(&mut job);
        job
    }

    #[test]
    fn loads_an_old_entry_that_still_carries_total() {
        let saved = json!([{
            "key": "job-1-1700000000000", "gameId": "genshin", "kind": "install", "phase": "done", "error": null,
            "message": null, "finishedAt": 1_700_000_000_000_u64, "total": 123_456_789,
        }]);
        let expected = HistoryEntry {
            key: "job-1-1700000000000".to_string(),
            game_id: "genshin".to_string(),
            kind: "install".to_string(),
            phase: HistoryPhase::Done,
            error: None,
            message: None,
            finished_at: 1_700_000_000_000.0,
            freed_bytes: 0.0,
        };
        assert_eq!(history_from(Some(&saved)), vec![expected]);
        assert_eq!(history_from(Some(&json!([{ "phase": "exploded" }])))[0].phase, HistoryPhase::Error);
        assert!(history_from(Some(&json!("junk"))).is_empty());
    }

    #[test]
    fn does_not_save_total_again_when_a_new_entry_is_added() {
        let mut downloads = Downloads::default();
        downloads.history =
            history_from(Some(&json!([{ "key": "a", "gameId": "genshin", "phase": "done", "total": 9 }])));
        downloads.add(&job("job-2", "error", |j| j.error = Some("disk full".to_string())), 1_700_000_000_500.0);
        let saved = history_value(&downloads.history);
        let saved = saved.as_array().unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!((saved[0]["gameId"].as_str(), saved[0]["phase"].as_str()), (Some("hsr"), Some("error")));
        assert_eq!(saved[0]["error"], json!("disk full"));
        assert!(saved.iter().all(|entry| entry.get("total").is_none()));
    }

    #[test]
    fn keeps_the_space_a_finished_job_freed() {
        let mut downloads = Downloads::default();
        downloads.add(&job("a", "done", |j| j.freed_bytes = 4096.0), 1.0);
        downloads.add(&job("b", "error", |j| j.freed_bytes = 4096.0), 2.0);
        let saved = history_value(&downloads.history);
        assert_eq!((saved[1]["freedBytes"].as_f64(), saved[0].get("freedBytes")), (Some(4096.0), None));
        assert_eq!(history_from(Some(&saved)), downloads.history);
    }

    #[test]
    fn keeps_the_newest_twenty_entries() {
        let mut downloads = Downloads::default();
        for at in 0..25 {
            downloads.add(&job(&format!("j{at}"), "done", |_| {}), f64::from(at));
        }
        assert_eq!(downloads.history.len(), 20);
        assert_eq!(downloads.history[0].key, "j24-24");
    }

    #[test]
    fn samples_active_jobs_with_idle_ones_at_zero_and_skips_queued_and_ended_ones() {
        let jobs = [
            job("a", "downloading", |_| {}),
            job("b", "downloading", |j| j.held_for_game = true),
            job("c", "queued", |_| {}),
            job("d", "done", |_| {}),
            job("e", "downloading", |j| j.network_speed = -4.0),
        ];
        let speeds = job_speeds(&jobs);
        let ids: Vec<&str> = speeds.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "e"]);
        assert_eq!(speeds[0].1, SpeedSample { network: 5.0, disk: 3.0 });
        assert_eq!(speeds[1].1, SpeedSample { network: 0.0, disk: 0.0 });
        assert_eq!(speeds[2].1.network, 0.0);
    }

    #[test]
    fn keeps_a_minute_of_samples_per_job_and_drops_jobs_no_longer_sampled() {
        let mut downloads = Downloads::default();
        for at in 0..70 {
            downloads.sample(&[("a".to_string(), SpeedSample { network: f64::from(at), disk: 1.0 })]);
        }
        let a = &downloads.by_job["a"];
        assert_eq!((a.network.len(), a.network[0], a.network[59]), (SPEED_WINDOW, 10.0, 69.0));
        downloads.sample(&[("b".to_string(), SpeedSample { network: 1.0, disk: 1.0 })]);
        assert_eq!(downloads.by_job.keys().collect::<Vec<_>>(), ["b"]);
        assert!(downloads.sample(&[]));
        assert!(!downloads.sample(&[]));
    }
}
