// ------------ Install, Repair and Clean-up Engine ------------
// What installs, repairs and clean-ups share: the job core (profile, pause and cancel, keeping the PC awake, progress),
// the mirror set a job fetches from, the transfer adapters, error wording and disk space. Each operation is a submodule.
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use parking_lot::Mutex;
use peebify_transfer::control::RunGate;
use peebify_transfer::net::url_host;
use peebify_transfer::progress::ProgressTracker;
use serde_json::{json, Value};

use crate::backend::system::host::App;
use crate::backend::system::platform::TransferGuard;
use crate::backend::{library::game_profiles, system::http};
use super::extract::ExtractionProgress;
use super::queue::{Phase, Update};

mod adapters;
mod cleanup;
mod delta;
mod install;
mod repair;
mod tidy;

pub(super) use cleanup::stray_artifact;
pub use install::{combine_url, CompletionHook, GameDownloadManager};
pub(in crate::backend) use install::{
    get_install_preview, invalidate_preview, merge_parts, offline_or, package_preview, resource_list_preview, Preview,
};
pub use repair::GameRepairManager;
pub(super) use tidy::{clean_up, CLEANUP_KIND};
use adapters::{FileProgress, TransferJob};
pub(crate) use adapters::{note_write, BeforeWrite};

pub mod status {
    pub const FETCHING_CONFIG: &str = "Fetching remote configuration...";
    pub const FETCHING_REPAIR_CONFIG: &str = "Fetching configuration...";
    pub const FETCHING_INDEX: &str = "Fetching file index...";
    pub const DOWNLOADING: &str = "Downloading...";
    pub const VALIDATING: &str = "Validating";
    pub const REPAIRING: &str = "Repairing";
    pub const UNPACKING: &str = "Unpacking the client package";
    pub const FINALIZING: &str = "Finalizing...";
    pub const CLEANING_UP: &str = "Cleaning up old files...";
    pub const CHECKING_DOWNLOAD: &str = "Checking the downloaded data...";
    pub const PATCHING: &str = "Patching files...";
    pub const PAUSED: &str = "Paused";
    pub const CANCELLED: &str = "Cancelled";
    pub const COMPLETED: &str = "Completed";
    pub const ERROR: &str = "Error";
    pub const WAITING_NETWORK: &str = "Waiting for connection...";
    pub const HELD_FOR_GAME: &str = "Paused while you play";
    pub const OFFLINE: &str = "Internet connection lost. It will resume automatically.";
}

pub(super) const SCAN_PHASE: Phase = Phase::Verifying;
pub(super) const READ_BACK_SHARE: f64 = 30.0;

// ------------ Error Wording ------------
// Turns raw network and server errors into plain advice; anything else is shown as it is.

// Turns HTTP and network errors into plain advice, or gives nothing so the error is shown as it is.
pub(super) fn user_facing_error(error: &str) -> Option<String> {
    if let Some(code) = http::http_status(error) {
        return Some(format!(
            "The download server answered with HTTP {code}. Press Retry, or try again later if it keeps happening."
        ));
    }
    (crate::backend::system::fs_util::classify(error) == crate::backend::system::fs_util::FailureKind::Network)
        .then(|| {
            "Lost the connection to the download server. Check your internet connection and press Retry."
                .to_string()
        })
}

// ------------ Disk Space ------------
// Checks there is enough free space before a job writes, with headroom on top.
pub(in crate::backend) const HEADROOM_INSTALL: u64 = 2 << 30;
pub(super) const HEADROOM_REPAIR: u64 = 256 << 20;
pub(super) const SPLIT_ARCHIVE_MULTIPLIER: f64 = 2.1;

// Returns the space replacing files needs: their growth plus old copies still held beside them.
pub(super) fn replacement_bytes(files: &[(u64, u64)], in_flight: usize, waiting_cap: u64) -> u64 {
    let growth: u64 = files
        .iter()
        .map(|(size, on_disk)| size.saturating_sub(*on_disk))
        .sum();
    let mut overlaps: Vec<u64> = files
        .iter()
        .map(|(size, on_disk)| (*size).min(*on_disk))
        .filter(|overlap| *overlap > 0)
        .collect();
    overlaps.sort_unstable_by(|a, b| b.cmp(a));
    let flying: u64 = overlaps.iter().take(in_flight).sum();
    let waiting: u64 = overlaps.iter().skip(in_flight).sum::<u64>().min(waiting_cap);
    growth.saturating_add(flying).saturating_add(waiting)
}

// Pairs each file's wanted size with the size it has on disk now, zero when it is missing.
pub(super) fn sizes_on_disk(dir: &Path, files: &[(String, u64)]) -> Vec<(u64, u64)> {
    files
        .iter()
        .map(|(dest, size)| {
            let on_disk = crate::backend::system::fs_util::safe_join(dir, dest)
                .ok()
                .and_then(|p| std::fs::metadata(p).ok())
                .filter(|m| m.is_file())
                .map_or(0, |m| m.len());
            (*size, on_disk)
        })
        .collect()
}

// Returns the bytes and multiplier an archive install needs, assuming split archives if size is unknown.
pub(in crate::backend) fn archive_space(download: u64, unpacked: u64) -> (u64, f64) {
    match unpacked {
        0 => (download, SPLIT_ARCHIVE_MULTIPLIER),
        unpacked => (download.saturating_add(unpacked), 1.0),
    }
}

// Returns the free bytes a write needs, scaled and with headroom, or zero when nothing is written.
pub(in crate::backend) fn required_free_bytes(write_bytes: u64, multiplier: f64, headroom_floor: u64) -> u64 {
    if write_bytes == 0 {
        return 0;
    }
    let scaled = (write_bytes as f64 * multiplier) as u64;
    let headroom = (write_bytes / 20).max(headroom_floor);
    scaled.saturating_add(headroom)
}

// Fails with advice when the drive lacks room, and passes when free space cannot be read.
pub(in crate::backend) fn ensure_disk_space(
    install_path: &Path,
    write_bytes: u64,
    multiplier: f64,
    headroom_floor: u64,
) -> Result<(), String> {
    if write_bytes == 0 {
        return Ok(());
    }
    let required = required_free_bytes(write_bytes, multiplier, headroom_floor);
    let Some(free) = crate::backend::system::fs_util::free_bytes_for(install_path) else {
        log::warn!(
            "Could not read the free space for {}, so the disk space check was skipped.",
            install_path.display()
        );
        return Ok(());
    };
    if free < required {
        let gib = |b: u64| b as f64 / (1u64 << 30) as f64;
        return Err(format!(
            "Not enough disk space in {}. This needs about {:.1} GB free but only {:.1} GB is available. Free up space and try again.",
            install_path.display(),
            gib(required),
            gib(free)
        ));
    }
    Ok(())
}

// ------------ Job Core ------------
// One game's install or repair: its profile, pause and cancel, the power guard that keeps the PC awake while it runs,
// and how it publishes progress. A clean-up runs on one of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::backend) enum JobKind {
    Install,
    Repair,
    Cleanup,
}

pub struct JobCore {
    pub(crate) app: App,
    pub(super) kind: JobKind,
    pub tracker: Arc<ProgressTracker>,
    pub(crate) gate: RunGate,
    profile: Mutex<&'static Value>,
    running: AtomicBool,
    starting: AtomicBool,
    power: Mutex<Weak<TransferGuard>>,
    patch: Mutex<Option<String>>,
    stage: Mutex<StageSpan>,
    check: Mutex<StageSpan>,
    verify: Mutex<StageSpan>,
}

// ------------ Stage Spans ------------
// A patched update downloads in rounds, and each round's percent fills its share so the bar never steps back.
// The checks before and after a download work the same way, each laid over its part of Check or Finalize.
#[derive(Default)]
pub(super) struct StageSpan {
    span: Option<(f64, f64)>,
    last: f64,
}

impl StageSpan {
    // Makes a span that lays a single round over the stage from zero up to the given percent.
    pub(super) fn over(upto: f64) -> Self {
        Self { span: Some((0.0, upto)), last: 0.0 }
    }

    // Starts the next round where the bar stands now, ending at the given percent of the stage.
    pub(super) fn round(&mut self, upto: f64) {
        self.span = Some((self.last, upto.clamp(self.last, 100.0)));
    }

    // Maps a round's percent onto the stage, never below what was shown, or nothing when no span is set.
    pub(super) fn percent(&mut self, round: f64) -> Option<f64> {
        let (from, to) = self.span?;
        self.last = (from + (to - from) * round.clamp(0.0, 100.0) / 100.0).max(self.last);
        Some(self.last)
    }

    // Tells whether the current round ends before the stage does, so more rounds follow.
    fn more(&self) -> bool {
        self.span.is_some_and(|(_, to)| to < 100.0)
    }
}

impl JobCore {
    // Creates a job core of the given kind for the game profile with a fresh run gate.
    pub(super) fn new(app: App, kind: JobKind, profile: &'static Value) -> Arc<Self> {
        Self::with_gate(app, kind, profile, RunGate::new())
    }

    // Builds the job core around the given run gate with its progress spans reset.
    fn with_gate(app: App, kind: JobKind, profile: &'static Value, gate: RunGate) -> Arc<Self> {
        Arc::new(Self {
            app,
            kind,
            tracker: Arc::new(ProgressTracker::new()),
            gate,
            profile: Mutex::new(profile),
            running: AtomicBool::new(false),
            starting: AtomicBool::new(false),
            power: Mutex::new(Weak::new()),
            patch: Mutex::new(None),
            stage: Mutex::new(StageSpan::default()),
            check: Mutex::new(StageSpan::over(100.0)),
            verify: Mutex::new(StageSpan::over(READ_BACK_SHARE)),
        })
    }

    // Switches the game profile the job reports and works for.
    pub fn set_profile(&self, profile: &'static Value) {
        *self.profile.lock() = profile;
    }

    // Returns the game profile the job currently works for.
    pub(crate) fn profile(&self) -> &'static Value {
        *self.profile.lock()
    }

    // Returns the id of the game the job works for.
    pub(crate) fn profile_id(&self) -> String {
        game_profiles::profile_id(self.profile()).to_string()
    }

    // Tells whether the job has been cancelled.
    pub(crate) fn is_cancelled(&self) -> bool {
        self.gate.is_cancelled()
    }

    // Tells whether the job is running right now.
    pub(super) fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    // Tells whether the job is running and paused, so an idle job never reads as paused.
    pub fn is_paused(&self) -> bool {
        self.is_running() && self.gate.is_paused()
    }

    // Returns the word logs and failure messages use for this kind of job.
    fn noun(&self) -> &'static str {
        match self.kind {
            JobKind::Install => "Download",
            JobKind::Repair => "Repair",
            JobKind::Cleanup => "Clean-up",
        }
    }

    // Tells the power guard keeping the PC awake that the job is paused or running again.
    pub(super) fn set_paused_power(&self, paused: bool) {
        if let Some(power) = self.power.lock().upgrade() {
            power.set_paused(paused);
        }
    }

    // Tells the power guard keeping the PC awake that the job is offline or back online.
    pub(super) fn set_offline_power(&self, offline: bool) {
        if let Some(power) = self.power.lock().upgrade() {
            power.set_offline(offline);
        }
    }

    // Readies the gate for a start so a cancel before the job begins still counts, unless it already runs.
    pub fn prepare_start(&self) {
        if self.is_running() {
            return;
        }
        self.gate.reset();
        self.starting.store(true, Ordering::SeqCst);
    }

    // Drops the pending start so a later begin resets the gate again.
    pub fn abandon_start(&self) {
        self.starting.store(false, Ordering::SeqCst);
    }

    // Tells whether the user cancelled a start that had not begun running yet.
    pub fn start_cancelled(&self) -> bool {
        self.starting.load(Ordering::SeqCst) && self.gate.is_cancelled()
    }

    // Marks the job running with fresh progress and a power guard, or returns nothing if already running.
    pub(super) fn begin(&self) -> Option<Arc<TransferGuard>> {
        if self.running.swap(true, Ordering::SeqCst) {
            return None;
        }
        if !self.starting.swap(false, Ordering::SeqCst) {
            self.gate.reset();
        }
        self.tracker.reset();
        *self.patch.lock() = None;
        *self.stage.lock() = StageSpan::default();
        *self.check.lock() = StageSpan::over(100.0);
        self.verify_round(true);
        let power = Arc::new(TransferGuard::acquire());
        *self.power.lock() = Arc::downgrade(&power);
        if self.gate.is_paused() {
            power.set_paused(true);
        }
        Some(power)
    }

    // Marks the job stopped and clears its progress and patch version.
    pub(super) fn end(&self) {
        self.running.store(false, Ordering::SeqCst);
        self.tracker.reset();
        *self.patch.lock() = None;
    }

    // Cancels the job if it is running or about to start, and leaves an idle job alone.
    pub(super) fn cancel(&self) {
        if self.is_running() || self.starting.load(Ordering::SeqCst) {
            log::info!("Cancelling {} ({})...", self.noun().to_lowercase(), self.profile_id());
            self.gate.cancel();
        }
    }

    // Lets a running job carry on while the game is played, returning false when nothing is running.
    pub(super) fn keep_while_playing(&self) -> bool {
        if !self.is_running() {
            return false;
        }
        let verb = if self.kind == JobKind::Repair { "repairing" } else { "downloading" };
        log::info!("{} keeps {verb} while the game runs.", self.profile_id());
        self.gate.set_hold_override(true);
        true
    }

    // Runs the operation and stops it early with an error when the job is cancelled.
    pub(super) async fn cancellable<T>(
        &self,
        operation: impl std::future::Future<Output = Result<T, String>>,
    ) -> Result<T, String> {
        self.gate.cancellable(operation).await
    }

    // Blocks the calling thread while the job is paused, returning at once on cancel.
    pub(super) fn block_while_paused(&self) {
        while self.gate.is_paused() && !self.is_cancelled() {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }

    // Lifts a pending pause before unpacking starts, since unpacking cannot pause.
    pub(super) fn lift_pause_for_unpacking(&self) {
        if self.gate.resume() {
            self.set_paused_power(false);
            log::info!("Unpacking cannot pause, so the pending pause was lifted.");
        }
    }

    // Replaces the error with the user abort message when the job was cancelled.
    pub(in crate::backend) fn cancel_aware(&self, error: String) -> String {
        if self.is_cancelled() {
            "Download aborted by user.".to_string()
        } else {
            error
        }
    }

    // Starts unpacking progress for one archive and returns the callback that reports its percent.
    pub(in crate::backend) fn unpacking(
        self: &Arc<Self>,
        archive: &Path,
        total: u64,
        files: usize,
        label: String,
    ) -> Arc<dyn Fn(f64) + Send + Sync> {
        self.lift_pause_for_unpacking();
        self.tracker.begin("extracting", total as f64, files, None);
        self.tracker.force_next_update();
        let (job, archive) = (Arc::clone(self), archive.to_path_buf());
        let extraction = Mutex::new(ExtractionProgress::new(1, std::collections::HashMap::new()));
        let report = move |percent: f64| job.emit_extraction_progress(&extraction, &archive, percent, total as f64, &label);
        report(0.0);
        Arc::new(report)
    }

    // Publishes the unpacking percent, speed and time left, throttled except at the end of an archive.
    pub(super) fn emit_extraction_progress(
        &self,
        extraction: &Mutex<ExtractionProgress>,
        archive: &Path,
        archive_percent: f64,
        total_bytes: f64,
        phase_text: &str,
    ) {
        let tick = extraction.lock().tick(archive, archive_percent, total_bytes);
        if archive_percent < 100.0 && !self.tracker.should_update_ui() {
            return;
        }
        let status = if self.kind == JobKind::Repair { status::UNPACKING } else { "Extracting packages..." };
        self.send_progress(
            Phase::Extracting,
            status,
            json!({
                "percentage": tick.percent,
                "speed": tick.speed,
                "networkSpeed": 0,
                "diskSpeed": tick.speed,
                "processedBytes": tick.unpacked,
                "totalBytes": total_bytes,
                "eta": tick.eta,
                "message": phase_text,
            }),
        );
    }

    // Clears the game's note that an update was left unfinished.
    pub(super) fn clear_unfinished_update(&self) {
        super::file_channels::clear_update_incomplete(&self.app, &self.profile_id());
    }

    // Drops the game's cached update information so it is fetched again.
    pub(in crate::backend) fn clear_update_cache(&self) {
        self.app
            .backend()
            .game
            .clear_update_cache(&self.profile_id());
    }

    // ------------ Progress ------------
    // Every job update goes to the queue with the game's id, and reads "Paused" while the job is paused.

    // Returns the event name the job's progress goes out on, kept apart for repairs.
    fn event(&self) -> &'static str {
        match self.kind {
            JobKind::Repair => "repair-progress",
            JobKind::Install | JobKind::Cleanup => "download-progress",
        }
    }

    // Sends an update to the queue tagged with the game's id, reading Paused while the job is paused.
    pub(crate) fn publish(&self, update: impl Into<Update>, payload: Value) {
        let update = update.into();
        let order = super::queue::in_order();
        let paused = self.gate.is_paused() && !update.phase().is_terminal();
        let mut payload = payload;
        if let Some(map) = payload.as_object_mut() {
            map.insert("gameId".to_string(), json!(self.profile_id()));
            if paused {
                map.insert("status".to_string(), json!(status::PAUSED));
            }
        }
        super::queue::publish_in_order(&order, &self.app, self.event(), update.paused(paused), payload);
    }

    // Publishes the tracker's numbers with the status, laying the percent over the stage span for its phase.
    pub(crate) fn send_progress(&self, update: impl Into<Update>, status_text: &str, extra: Value) {
        let update = update.into();
        let mut payload = self.tracker.calculate_metrics();
        let standing = update.is_resumed() || (self.gate.is_paused() && !update.phase().is_terminal());
        if let Some(map) = payload.as_object_mut() {
            map.insert("status".to_string(), json!(status_text));
            if let Value::Object(extra) = extra {
                map.extend(extra);
            }
            let span = match (update.phase(), self.kind) {
                (Phase::Downloading | Phase::Patching, _) => Some(&self.stage),
                (Phase::Scanning, JobKind::Install | JobKind::Cleanup) => Some(&self.check),
                (Phase::Verifying, JobKind::Install | JobKind::Cleanup) => Some(&self.verify),
                _ => None,
            };
            match span {
                _ if standing => drop(map.remove("percentage")),
                Some(span) => {
                    let round = map.get("percentage").and_then(Value::as_f64).unwrap_or(0.0);
                    if let Some(percent) = span.lock().percent(round) {
                        map.insert("percentage".to_string(), json!(percent));
                    }
                }
                None => {}
            }
        }
        self.publish(update, payload);
    }

    // Starts a new download round ending at the given stage percent, or drops the span when given none.
    pub(super) fn stage_round(&self, upto: Option<f64>) {
        match upto {
            Some(upto) => {
                self.tracker.reset();
                self.stage.lock().round(upto);
            }
            None => *self.stage.lock() = StageSpan::default(),
        }
    }

    // Starts the next part of the Check stage, ending at the given percent.
    pub(super) fn check_round(&self, upto: f64) {
        self.check.lock().round(upto);
    }

    // Resets the read-back span when fresh, or starts its next round over the same share.
    pub(super) fn verify_round(&self, fresh: bool) {
        let mut verify = self.verify.lock();
        match fresh {
            true => *verify = StageSpan::over(READ_BACK_SHARE),
            false => verify.round(READ_BACK_SHARE),
        }
    }

    // Records the patch version so the download status names it.
    pub(super) fn set_patch(&self, version: &str) {
        *self.patch.lock() = Some(version.to_string());
    }

    // Returns the phase a transfer shows: Repairing for a repair and Downloading otherwise.
    pub(super) fn transfer_phase(&self) -> Phase {
        match self.kind {
            JobKind::Repair => Phase::Repairing,
            JobKind::Install | JobKind::Cleanup => Phase::Downloading,
        }
    }

    // Returns the transfer's status text, naming the patch version when one is being downloaded.
    pub(crate) fn transfer_status(&self) -> String {
        match (self.kind, self.patch.lock().as_ref()) {
            (JobKind::Repair, _) => status::REPAIRING.to_string(),
            (_, Some(v)) => format!("Downloading Patch {v}"),
            (_, None) => status::DOWNLOADING.to_string(),
        }
    }

    // Publishes the transfer's progress, showing checking once all bytes are in but still hashing.
    pub(crate) fn report_transfer(&self) {
        let more = self.stage.lock().more();
        match self.tracker.read_back_percent() {
            Some(_) if more => {
                let idle = json!({ "speed": 0, "networkSpeed": 0, "diskSpeed": 0, "eta": 0 });
                self.send_progress(Update::new(self.transfer_phase()).checking(true), status::CHECKING_DOWNLOAD, idle);
            }
            Some(percent) => self.report_read_back(percent),
            None => self.send_progress(self.transfer_phase(), &self.transfer_status(), json!({})),
        }
    }

    // Publishes the read-back after a download, as Verifying for an install and Repairing for a repair.
    fn report_read_back(&self, percent: f64) {
        let idle = json!({ "speed": 0, "networkSpeed": 0, "diskSpeed": 0, "eta": 0 });
        match self.kind {
            JobKind::Repair => self.send_progress(Phase::Repairing, status::CHECKING_DOWNLOAD, idle),
            JobKind::Install | JobKind::Cleanup => {
                let mut payload = idle;
                payload["percentage"] = json!(percent);
                self.send_progress(Phase::Verifying, status::CHECKING_DOWNLOAD, payload);
            }
        }
    }

    // Publishes the Patching phase with no network speed.
    pub(super) fn report_patching(&self) {
        let writing = json!({ "speed": 0, "networkSpeed": 0, "eta": 0 });
        self.send_progress(Phase::Patching, status::PATCHING, writing);
    }

    // Publishes the Finalizing phase at the given percent with all speeds zero.
    pub(super) fn report_finalizing(&self, percent: f64) {
        self.tracker.set_phase("finalizing");
        self.publish(
            Phase::Finalizing,
            json!({
                "status": status::FINALIZING,
                "percentage": percent,
                "speed": 0,
                "networkSpeed": 0,
                "diskSpeed": 0,
                "eta": 0,
            }),
        );
    }

    // Publishes a scan update with the status text, on the phase this kind of job scans under.
    pub(super) fn report_scan(&self, status_text: &str) {
        match self.kind {
            JobKind::Install | JobKind::Cleanup => {
                self.send_progress(Phase::Scanning, status_text, json!({ "speed": 0, "eta": 0 }))
            }
            JobKind::Repair => self.send_progress(SCAN_PHASE, status_text, json!({})),
        }
    }

    // Shows the job waiting for the network, or resumes normal progress when the message is empty.
    pub(super) fn report_offline(&self, message: &str) {
        if self.kind == JobKind::Cleanup {
            return;
        }
        self.set_offline_power(!message.is_empty());
        if message.is_empty() {
            self.tracker.reset_speed_baseline();
            self.report_transfer();
            return;
        }
        let update = Update::new(self.transfer_phase()).waiting_network(true);
        match self.kind {
            JobKind::Repair => self.publish(
                update,
                json!({ "status": status::REPAIRING, "speed": 0, "subStatus": message }),
            ),
            _ => self.send_progress(
                update,
                status::WAITING_NETWORK,
                json!({ "speed": 0, "subStatus": message }),
            ),
        }
    }

    // Returns a publisher that reports transfer progress on a timer, showing a hold while the game runs.
    pub(super) fn publish_while_transferring(self: &Arc<Self>) -> peebify_transfer::progress::Publisher {
        let me = Arc::clone(self);
        peebify_transfer::progress::Publisher::every(
            std::time::Duration::from_millis(peebify_transfer::progress::MIN_UI_UPDATE_INTERVAL_MS),
            move || {
                if me.gate.is_held() {
                    let update = Update::new(me.transfer_phase()).held_for_game(true);
                    match me.kind {
                        JobKind::Repair => me.publish(
                            update,
                            json!({ "status": status::HELD_FOR_GAME, "speed": 0 }),
                        ),
                        _ => me.send_progress(update, status::HELD_FOR_GAME, json!({ "speed": 0 })),
                    }
                } else if !me.gate.is_paused() {
                    me.report_transfer();
                }
            },
        )
    }

    // Reports the job as cancelled or failed and returns the result the caller hands back.
    pub(super) fn fail(&self, error: &str, code: Option<&str>) -> Value {
        let noun = self.noun();
        if self.is_cancelled() {
            log::info!("{noun} cancelled ({}).", self.profile_id());
            self.send_progress(Phase::Cancelled, status::CANCELLED, json!({ "error": error }));
            return json!({ "success": false, "cancelled": true, "error": error });
        }
        log::error!("{noun} failed ({}): {error}", self.profile_id());
        let shown = user_facing_error(error).unwrap_or_else(|| error.to_string());
        self.send_progress(
            Phase::Error,
            status::ERROR,
            json!({ "error": shown, "detail": error, "errorCode": code }),
        );
        json!({ "success": false, "cancelled": false, "error": shown, "detail": error })
    }
}

// ------------ Mirrors ------------
// The servers one job may fetch from. URLs on any of them move onto the active one, and a server that is down or
// refuses a file hands over to the next one not tried yet.

// Returns the scheme, host and port of a URL, or nothing when it does not parse.
pub(crate) fn url_origin(url: &str) -> Option<String> {
    let url = reqwest::Url::parse(url).ok()?;
    let host = url.host_str()?;
    Some(match url.port() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    })
}

// Returns the rest of the URL after the base, only when the base ends at a path boundary.
fn strip_base<'a>(url: &'a str, base: &str) -> Option<&'a str> {
    let base = base.trim_end_matches('/');
    let rest = url.strip_prefix(base)?;
    (rest.is_empty() || rest.starts_with('/') || rest.starts_with('?')).then_some(rest)
}

// Moves the URL onto another server by its longest matching base, or nothing when no base matches.
pub(crate) fn mirror_rebase(url: &str, bases: &[String], to: &str) -> Option<String> {
    let (_, rest) = bases
        .iter()
        .filter_map(|base| strip_base(url, base).map(|rest| (base.len(), rest)))
        .max_by_key(|(len, _)| *len)?;
    Some(format!("{}{rest}", to.trim_end_matches('/')))
}

// Tells whether the URL lies under any of the mirror bases.
pub(crate) fn mirror_covers(url: &str, bases: &[String]) -> bool {
    bases.iter().any(|base| strip_base(url, base).is_some())
}

#[derive(Default)]
pub(crate) struct MirrorSet {
    state: Mutex<MirrorState>,
    epoch: AtomicU64,
}

#[derive(Default)]
struct MirrorState {
    bases: Vec<String>,
    active: Option<usize>,
    tried: HashSet<String>,
}

pub(crate) enum Switch {
    Stuck,
    Moved,
    To { failed: String, to: String },
}

impl MirrorSet {
    // Creates a mirror set over the bases with the given server active.
    pub(crate) fn new(bases: Vec<String>, active: Option<usize>) -> Self {
        let set = Self::default();
        set.reset(bases, active);
        set
    }

    // Replaces the bases and active server and forgets which servers were tried.
    pub(crate) fn reset(&self, bases: Vec<String>, active: Option<usize>) {
        let active = active.map(|i| if i < bases.len() { i } else { 0 });
        *self.state.lock() = MirrorState {
            bases,
            active,
            tried: HashSet::new(),
        };
    }

    // Returns how many times the hold has been engaged.
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    // Moves a URL onto the active server, leaving it as it is when no base covers it.
    pub(crate) fn route(&self, url: &str) -> String {
        let state = self.state.lock();
        match state.active.and_then(|i| state.bases.get(i)) {
            Some(to) => mirror_rebase(url, &state.bases, to).unwrap_or_else(|| url.to_string()),
            None => url.to_string(),
        }
    }

    // Moves off a failed server onto the next one not tried yet, or says it is stuck or already moved.
    pub(crate) fn switch_from(&self, failed_url: &str) -> Switch {
        let failed = url_host(failed_url);
        let mut state = self.state.lock();
        if !mirror_covers(failed_url, &state.bases) {
            return Switch::Stuck;
        }
        let active_host = state.active.and_then(|i| state.bases.get(i)).map(|b| url_host(b));
        if active_host.is_some_and(|host| host != failed) {
            return Switch::Moved;
        }
        state.tried.insert(failed.clone());
        let Some(next) = state.bases.iter().position(|base| !state.tried.contains(&url_host(base))) else {
            return Switch::Stuck;
        };
        state.active = Some(next);
        let to = state.bases[next].clone();
        drop(state);
        self.epoch.fetch_add(1, Ordering::SeqCst);
        Switch::To { failed, to }
    }
}

// ------------ Tests ------------
// Error wording and failure kinds, disk space and headroom, and mirror routing and failover.
#[cfg(test)]
mod tests;
