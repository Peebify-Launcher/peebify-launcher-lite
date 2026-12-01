// ------------ Progress Tracking ------------
// Counts bytes and files for a running job and works out the percentage, smoothed speed and time left.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};

pub const MIN_UI_UPDATE_INTERVAL_MS: u64 = 200;
const BACKGROUND_UI_UPDATE_INTERVAL_MS: u64 = 1000;
const SPEED_SMOOTHING_FACTOR: f64 = 0.7;

static BACKGROUND: AtomicBool = AtomicBool::new(false);

// Tells every tracker whether the launcher is in the background, so progress is sent less often.
pub fn set_background(background: bool) {
    BACKGROUND.store(background, Ordering::Relaxed);
}

// Returns the minimum gap between progress updates, longer while in the background.
fn ui_interval_ms(background: bool) -> u64 {
    if background {
        BACKGROUND_UI_UPDATE_INTERVAL_MS
    } else {
        MIN_UI_UPDATE_INTERVAL_MS
    }
}

// Tells whether a publisher tick should send progress, always in front and once a second behind.
fn publish_due(ticks: u64, tick: Duration, background: bool) -> bool {
    !background || ticks.saturating_mul(tick.as_millis() as u64) >= BACKGROUND_UI_UPDATE_INTERVAL_MS
}
const SPEED_FLOOR: f64 = 1.0;

struct TrackerState {
    total_bytes: f64,

    total_files: usize,
    file_sizes: HashMap<String, f64>,

    average_speed: f64,
    last_update: Instant,
    last_bytes: f64,

    network_speed: f64,
    last_network: u64,
    disk_speed: f64,
    last_disk: u64,

    phase: String,

    repaired_files: usize,
}

impl TrackerState {
    // Creates an idle state with no totals and no measured speeds.
    fn new() -> Self {
        Self {
            total_bytes: 0.0,
            total_files: 0,
            file_sizes: HashMap::new(),
            average_speed: 0.0,
            last_update: Instant::now(),
            last_bytes: 0.0,
            network_speed: 0.0,
            last_network: 0,
            disk_speed: 0.0,
            last_disk: 0,
            phase: "idle".to_string(),
            repaired_files: 0,
        }
    }

    // Tells whether the job is downloading or repairing rather than checking files.
    fn is_transfer_phase(&self) -> bool {
        self.phase == "downloading" || self.phase == "repairing"
    }
}

pub struct ProgressTracker {
    state: Mutex<TrackerState>,
    downloaded: AtomicI64,
    processed: AtomicI64,
    network: AtomicU64,
    disk: AtomicU64,
    hash_left: AtomicI64,
    hash_done: AtomicU64,
    file_counters: RwLock<HashMap<String, Arc<AtomicI64>>>,
    ui_epoch: Instant,
    last_ui_ms: AtomicU64,
    force_ui: AtomicBool,
}

#[derive(Clone)]
pub struct FileCounter(Arc<AtomicI64>);

impl FileCounter {
    // Returns the bytes counted so far for this file.
    pub fn get(&self) -> i64 {
        self.0.load(Ordering::Relaxed)
    }
}

impl Default for ProgressTracker {
    // Creates an idle tracker with nothing counted.
    fn default() -> Self {
        Self::new()
    }
}

impl ProgressTracker {
    // Creates an idle tracker that sends its first update right away.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(TrackerState::new()),
            downloaded: AtomicI64::new(0),
            processed: AtomicI64::new(0),
            network: AtomicU64::new(0),
            disk: AtomicU64::new(0),
            hash_left: AtomicI64::new(0),
            hash_done: AtomicU64::new(0),
            file_counters: RwLock::new(HashMap::new()),
            ui_epoch: Instant::now(),
            last_ui_ms: AtomicU64::new(0),
            force_ui: AtomicBool::new(true),
        }
    }

    // Clears every count, total, speed and per-file counter back to idle.
    pub fn reset(&self) {
        *self.state.lock() = TrackerState::new();
        self.downloaded.store(0, Ordering::SeqCst);
        self.processed.store(0, Ordering::SeqCst);
        self.network.store(0, Ordering::SeqCst);
        self.disk.store(0, Ordering::SeqCst);
        self.hash_left.store(0, Ordering::SeqCst);
        self.hash_done.store(0, Ordering::SeqCst);
        self.file_counters.write().clear();
    }

    // Adds bytes received from the network to the network speed count.
    pub fn add_network(&self, bytes: u64) {
        self.network.fetch_add(bytes, Ordering::Relaxed);
    }

    // Adds bytes written to disk to the disk speed count.
    pub fn add_disk(&self, bytes: u64) {
        self.disk.fetch_add(bytes, Ordering::Relaxed);
    }

    // Starts the network and disk speed measurements again from the current counts.
    fn rebase_rates(&self, s: &mut TrackerState) {
        s.last_network = self.network.load(Ordering::Relaxed);
        s.last_disk = self.disk.load(Ordering::Relaxed);
    }

    // Returns the bytes done for the current phase, kept between zero and the total.
    fn current_bytes(&self, state: &TrackerState) -> f64 {
        let raw = if state.is_transfer_phase() {
            self.downloaded.load(Ordering::Relaxed)
        } else {
            self.processed.load(Ordering::Relaxed)
        };
        (raw.max(0) as f64).min(state.total_bytes.max(0.0)).max(0.0)
    }

    // Returns the shared counter for a file, creating it on first use.
    fn counter_for(&self, file_id: &str) -> Arc<AtomicI64> {
        let existing = self.file_counters.read().get(file_id).map(Arc::clone);
        if let Some(counter) = existing {
            return counter;
        }
        let mut map = self.file_counters.write();
        Arc::clone(
            map.entry(file_id.to_string())
                .or_insert_with(|| Arc::new(AtomicI64::new(0))),
        )
    }

    // Returns a handle to a file's counter so hot loops can skip the name lookup.
    pub fn counter(&self, file_id: &str) -> FileCounter {
        FileCounter(self.counter_for(file_id))
    }

    // Resets the tracker and starts a new phase with its totals and optional file sizes.
    pub fn begin(
        &self,
        phase: &str,
        total_bytes: f64,
        total_files: usize,
        file_sizes: Option<HashMap<String, f64>>,
    ) {
        self.reset();
        self.set_totals(total_bytes, total_files);
        if let Some(sizes) = file_sizes {
            self.set_file_sizes(sizes);
        }
        self.set_phase(phase);
    }

    // Sets the total bytes and file count the percentage is measured against.
    pub fn set_totals(&self, total_bytes: f64, total_files: usize) {
        let mut s = self.state.lock();
        s.total_bytes = total_bytes;
        s.total_files = total_files;
    }

    // Sets each file's expected size and gives every file a fresh counter.
    pub fn set_file_sizes(&self, sizes: HashMap<String, f64>) {
        {
            let mut counters = self.file_counters.write();
            counters.clear();
            for id in sizes.keys() {
                counters.insert(id.clone(), Arc::new(AtomicI64::new(0)));
            }
        }
        self.state.lock().file_sizes = sizes;
    }

    // Switches to a new phase and restarts the speed measurement from where it stands.
    pub fn set_phase(&self, phase: &str) {
        let mut s = self.state.lock();
        s.phase = phase.to_string();
        s.last_update = Instant::now();
        s.last_bytes = self.current_bytes(&s);
        self.rebase_rates(&mut s);
    }

    // Returns the name of the current phase.
    pub fn phase(&self) -> String {
        self.state.lock().phase.clone()
    }

    // Counts one more file that a repair replaced.
    pub fn increment_repaired_files(&self) {
        self.state.lock().repaired_files += 1;
    }

    // Returns how many files a repair has replaced.
    pub fn repaired_files(&self) -> usize {
        self.state.lock().repaired_files
    }

    // Returns the total number of files in the job.
    pub fn total_files(&self) -> usize {
        self.state.lock().total_files
    }

    // Adds bytes checked during verification to the processed count.
    pub fn update_validation_progress(&self, bytes: f64) {
        self.processed.fetch_add(bytes as i64, Ordering::Relaxed);
    }

    // Adds bytes to a file, or settles it at its full size once it is complete.
    pub fn update_file_progress(&self, file_id: &str, bytes: f64, complete: bool) {
        if complete {
            self.file_done(file_id);
        } else {
            self.add_bytes(file_id, bytes as i64);
        }
    }

    // Adds or takes back bytes for a file by name.
    pub fn add_bytes(&self, file_id: &str, delta: i64) {
        let counter = self.counter_for(file_id);
        self.add_to(&FileCounter(counter), delta);
    }

    // Adds or takes back bytes for a file through its counter handle.
    pub fn add_to(&self, counter: &FileCounter, delta: i64) {
        self.downloaded.fetch_add(delta, Ordering::Relaxed);
        self.processed.fetch_add(delta, Ordering::Relaxed);
        counter.0.fetch_add(delta, Ordering::Relaxed);
    }

    // Settles a finished file at its expected size, correcting any over or under count.
    pub fn file_done(&self, file_id: &str) {
        let expected = self
            .state
            .lock()
            .file_sizes
            .get(file_id)
            .copied()
            .unwrap_or(0.0) as i64;
        self.settle(&self.counter_for(file_id), expected);
    }

    // Sets a file's counter to a byte count and moves the totals by the difference.
    fn settle(&self, counter: &AtomicI64, bytes: i64) {
        let counted = counter.swap(bytes, Ordering::Relaxed);
        let settle = bytes - counted;
        if settle != 0 {
            self.downloaded.fetch_add(settle, Ordering::Relaxed);
            self.processed.fetch_add(settle, Ordering::Relaxed);
        }
    }

    // Adds bytes that still have to be read back and hashed after writing.
    pub fn queue_read_back(&self, bytes: i64) {
        self.hash_left.fetch_add(bytes, Ordering::Relaxed);
    }

    // Moves bytes from waiting to done in the read-back count.
    pub fn read_back(&self, bytes: u64) {
        self.hash_left.fetch_sub(bytes as i64, Ordering::Relaxed);
        self.hash_done.fetch_add(bytes, Ordering::Relaxed);
    }

    // Returns how many bytes are still waiting to be read back, never below zero.
    pub fn read_back_left(&self) -> u64 {
        self.hash_left.load(Ordering::Relaxed).max(0) as u64
    }

    // Returns the read-back percentage once every byte has arrived, or none before that.
    pub fn read_back_percent(&self) -> Option<f64> {
        let (left, done) = (self.read_back_left() as f64, self.hash_done.load(Ordering::Relaxed) as f64);
        let (current, total) = self.transfer_bytes();
        if done + left <= 0.0 || total <= 0.0 || current < total {
            return None;
        }
        Some(done / (done + left) * 100.0)
    }

    // Returns the bytes done and the total for the current phase.
    pub fn transfer_bytes(&self) -> (f64, f64) {
        let s = self.state.lock();
        (self.current_bytes(&s), s.total_bytes)
    }

    // Restarts the speed measurement from now so a pause does not drag the average down.
    pub fn reset_speed_baseline(&self) {
        let mut s = self.state.lock();
        s.last_update = Instant::now();
        s.last_bytes = self.current_bytes(&s);
        self.rebase_rates(&mut s);
    }

    // Sets the counts to the total so the job shows as fully done.
    pub fn force_completion(&self) {
        let mut s = self.state.lock();
        let total = s.total_bytes.max(0.0) as i64;
        self.downloaded.store(total, Ordering::SeqCst);
        self.processed.store(total, Ordering::SeqCst);
        s.last_bytes = s.total_bytes;
        log::info!("Progress forced to completion state.");
    }

    // Updates the smoothed overall, network and disk speeds when enough time has passed.
    fn update_speed_metrics(&self, s: &mut TrackerState) {
        let now = Instant::now();
        let time_diff = now.duration_since(s.last_update).as_secs_f64();
        if time_diff > 0.1 {
            let current = self.current_bytes(s);
            let instant = ((current - s.last_bytes) / time_diff).max(0.0);
            s.average_speed = smoothed_speed(s.average_speed, instant);
            let network = self.network.load(Ordering::Relaxed);
            let disk = self.disk.load(Ordering::Relaxed);
            let per_second = |now: u64, last: u64| now.saturating_sub(last) as f64 / time_diff;
            s.network_speed = smoothed_speed(s.network_speed, per_second(network, s.last_network));
            s.disk_speed = smoothed_speed(s.disk_speed, per_second(disk, s.last_disk));
            s.last_network = network;
            s.last_disk = disk;
            s.last_update = now;
            s.last_bytes = current;
        }
    }

    // Returns the percentage, speeds, time left, bytes and phase as the progress event payload.
    pub fn calculate_metrics(&self) -> Value {
        let mut s = self.state.lock();
        self.update_speed_metrics(&mut s);

        let current_bytes = self.current_bytes(&s);
        let percentage = if s.total_bytes > 0.0 {
            ((current_bytes / s.total_bytes) * 100.0).min(100.0)
        } else {
            0.0
        };
        let remaining = s.total_bytes - current_bytes;
        let eta = if s.average_speed > 0.0 {
            remaining / s.average_speed
        } else {
            0.0
        };
        json!({
            "percentage": percentage,
            "speed": s.average_speed,
            "networkSpeed": s.network_speed,
            "diskSpeed": s.disk_speed,
            "eta": eta,
            "processedBytes": current_bytes,
            "totalBytes": s.total_bytes,
            "phase": s.phase,
        })
    }

    // Tells whether enough time has passed to send another progress update.
    pub fn should_update_ui(&self) -> bool {
        self.ui_update_due(BACKGROUND.load(Ordering::Relaxed))
    }

    // Tells whether an update is due, letting only one caller claim each interval.
    fn ui_update_due(&self, background: bool) -> bool {
        let now = self.ui_epoch.elapsed().as_millis() as u64;
        if self.force_ui.swap(false, Ordering::Relaxed) {
            self.last_ui_ms.store(now, Ordering::Relaxed);
            return true;
        }
        let last = self.last_ui_ms.load(Ordering::Relaxed);
        if now.saturating_sub(last) >= ui_interval_ms(background) {
            self.last_ui_ms
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        } else {
            false
        }
    }

    // Makes the next update check pass at once.
    pub fn force_next_update(&self) {
        self.force_ui.store(true, Ordering::Relaxed);
    }
}

// Blends a new speed reading into the previous one, dropping to zero when the speed dies out.
fn smoothed_speed(previous: f64, instant: f64) -> f64 {
    let next = if previous <= 0.0 {
        instant
    } else {
        previous * SPEED_SMOOTHING_FACTOR + instant * (1.0 - SPEED_SMOOTHING_FACTOR)
    };
    if instant <= 0.0 && next < SPEED_FLOOR {
        return 0.0;
    }
    next.max(0.0)
}

// Converts bytes to gibibytes.
pub fn gib(bytes: f64) -> f64 {
    bytes / 1024.0 / 1024.0 / 1024.0
}

pub struct Publisher {
    task: tokio::task::JoinHandle<()>,
}

impl Publisher {
    // Starts a task that calls the publisher on every interval, less often in the background.
    pub fn every(interval: Duration, mut publish: impl FnMut() + Send + 'static) -> Self {
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            ticker.tick().await;
            let mut ticks = 0u64;
            loop {
                ticker.tick().await;
                ticks += 1;
                if publish_due(ticks, interval, BACKGROUND.load(Ordering::Relaxed)) {
                    ticks = 0;
                    publish();
                }
            }
        });
        Self { task }
    }
}

impl Drop for Publisher {
    // Stops the publishing task.
    fn drop(&mut self) {
        self.task.abort();
    }
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use super::*;

    // ------------ Progress Tracking Tests ------------

    fn downloaded(tracker: &ProgressTracker, bytes: i64) {
        tracker.downloaded.fetch_add(bytes, Ordering::Relaxed);
    }

    fn processed(tracker: &ProgressTracker) -> f64 {
        tracker.calculate_metrics()["processedBytes"].as_f64().unwrap()
    }

    #[test]
    fn in_the_background_progress_slows_but_forced_updates_go_through_at_once() {
        let tracker = ProgressTracker::new();
        assert!(tracker.ui_update_due(true));
        assert!(!tracker.ui_update_due(true));
        tracker.force_next_update();
        assert!(tracker.ui_update_due(true));
        let tick = Duration::from_millis(MIN_UI_UPDATE_INTERVAL_MS);
        assert!(publish_due(1, tick, false));
        assert!(!publish_due(4, tick, true));
        assert!(publish_due(5, tick, true));
    }

    #[test]
    fn begin_downloading_reflects_download_progress() {
        let tracker = ProgressTracker::new();
        tracker.begin("downloading", 1000.0, 2, None);
        downloaded(&tracker, 400);
        let metrics = tracker.calculate_metrics();
        assert_eq!(metrics["processedBytes"].as_f64(), Some(400.0));
        assert_eq!(metrics["phase"].as_str(), Some("downloading"));
        assert_eq!(tracker.total_files(), 2);
        assert_eq!(metrics["percentage"].as_f64(), Some(40.0));
    }

    #[test]
    fn a_bare_reset_ignores_download_progress() {
        let tracker = ProgressTracker::new();
        tracker.reset();
        tracker.set_totals(1000.0, 1);
        downloaded(&tracker, 400);
        assert_eq!(processed(&tracker), 0.0);
    }

    #[test]
    fn begin_clears_the_previous_stage() {
        let tracker = ProgressTracker::new();
        tracker.begin("downloading", 1000.0, 1, None);
        downloaded(&tracker, 900);
        tracker.begin("validating", 500.0, 1, None);
        assert_eq!(processed(&tracker), 0.0);
        tracker.update_validation_progress(200.0);
        assert_eq!(processed(&tracker), 200.0);
    }

    #[test]
    fn file_done_settles_to_the_recorded_size() {
        let tracker = ProgressTracker::new();
        let sizes = HashMap::from([("a".to_string(), 300.0), ("b".to_string(), 700.0)]);
        tracker.begin("downloading", 1000.0, 2, Some(sizes));
        tracker.add_bytes("a", 120);
        tracker.file_done("a");
        assert_eq!(processed(&tracker), 300.0);
        tracker.add_bytes("b", 800);
        tracker.file_done("b");
        assert_eq!(processed(&tracker), 1000.0);
    }

    #[test]
    fn a_counter_handle_moves_the_same_totals_as_the_named_api() {
        let tracker = ProgressTracker::new();
        let sizes = HashMap::from([("a".to_string(), 300.0)]);
        tracker.begin("downloading", 300.0, 1, Some(sizes));
        let a = tracker.counter("a");
        tracker.add_to(&a, 100);
        tracker.add_bytes("a", 50);
        assert_eq!(a.get(), 150);
        assert_eq!(processed(&tracker), 150.0);
        tracker.file_done("a");
        assert_eq!(processed(&tracker), 300.0);
    }

    #[test]
    fn force_completion_reads_full() {
        let tracker = ProgressTracker::new();
        tracker.begin("downloading", 1000.0, 1, None);
        downloaded(&tracker, 10);
        tracker.force_completion();
        assert_eq!(
            tracker.calculate_metrics()["percentage"].as_f64(),
            Some(100.0)
        );
    }

    #[test]
    fn a_steady_rate_reads_true_from_the_first_sample() {
        assert_eq!(smoothed_speed(0.0, 100.0), 100.0);
        let mut speed = 0.0;
        for _ in 0..5 {
            speed = smoothed_speed(speed, 100.0);
        }
        assert!((speed - 100.0).abs() < 1e-9, "{speed}");
    }

    #[test]
    fn a_speed_drop_is_followed_within_a_few_seconds() {
        let mut speed = 100.0;
        for _ in 0..10 {
            speed = smoothed_speed(speed, 10.0);
        }
        assert!(speed > 10.0 && speed < 13.0, "{speed}");
    }

    #[test]
    fn a_speed_that_stopped_settles_at_zero_instead_of_a_tail() {
        let mut speed = 478.0e6;
        let mut ticks = 0;
        while speed > 0.0 {
            speed = smoothed_speed(speed, 0.0);
            ticks += 1;
        }
        assert!(ticks < 60, "{ticks}");
        assert_eq!(smoothed_speed(0.0, 300.0), 300.0);
    }

    #[test]
    fn read_back_shows_only_once_every_byte_is_in_and_counts_up() {
        let tracker = ProgressTracker::new();
        tracker.begin("downloading", 1000.0, 1, None);
        tracker.queue_read_back(600);
        downloaded(&tracker, 900);
        assert_eq!(tracker.read_back_percent(), None, "bytes are still coming");
        downloaded(&tracker, 100);
        assert_eq!(tracker.read_back_percent(), Some(0.0));
        tracker.read_back(150);
        assert_eq!(tracker.read_back_percent(), Some(25.0));
        tracker.read_back(450);
        assert_eq!(tracker.read_back_percent(), Some(100.0), "it stays checked until the transfer ends");
        tracker.queue_read_back(10);
        tracker.reset();
        assert_eq!((tracker.read_back_left(), tracker.read_back_percent()), (0, None));
    }

    #[test]
    fn the_tracker_reports_the_first_measured_rate_in_full() {
        let tracker = ProgressTracker::new();
        tracker.begin("downloading", 10_000.0, 1, None);
        tracker.state.lock().last_update = Instant::now() - Duration::from_secs(1);
        downloaded(&tracker, 1000);
        let speed = tracker.calculate_metrics()["speed"].as_f64().unwrap();
        assert!(speed > 800.0 && speed <= 1000.0, "{speed}");
    }

    #[test]
    fn speed_is_measured_on_the_monotonic_clock() {
        let tracker = ProgressTracker::new();
        tracker.begin("downloading", 1000.0, 1, None);
        tracker.state.lock().last_update = Instant::now() - Duration::from_secs(1);
        downloaded(&tracker, 500);
        let speed = tracker.calculate_metrics()["speed"].as_f64().unwrap();
        assert!(speed > 0.0);
    }

    #[test]
    fn network_and_disk_rates_ignore_progress_that_moved_no_bytes() {
        let tracker = ProgressTracker::new();
        tracker.begin("downloading", 10_000.0, 1, None);
        tracker.state.lock().last_update = Instant::now() - Duration::from_secs(1);
        downloaded(&tracker, 5000);
        tracker.add_network(200);
        tracker.add_disk(400);
        let metrics = tracker.calculate_metrics();
        let network = metrics["networkSpeed"].as_f64().unwrap();
        let disk = metrics["diskSpeed"].as_f64().unwrap();
        assert!(network > 150.0 && network <= 200.0, "{network}");
        assert!(disk > 300.0 && disk <= 400.0, "{disk}");
        assert!(metrics["speed"].as_f64().unwrap() > 4000.0);
    }

    #[tokio::test]
    async fn the_publisher_beats_until_it_is_dropped() {
        let beats = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&beats);
        let publisher = Publisher::every(Duration::from_millis(10), move || {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        tokio::time::sleep(Duration::from_millis(80)).await;
        drop(publisher);
        let seen = beats.load(Ordering::SeqCst);
        assert!(seen >= 2, "{seen}");
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert_eq!(beats.load(Ordering::SeqCst), seen);
    }
}
