// ------------ Install, Repair and Clean-up Engine ------------
// What installs, repairs and clean-ups share: the job core (profile, pause and cancel, keeping the PC awake, progress),
// the mirror set a job fetches from, the transfer adapters, error wording and disk space. Each operation is a file.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Weak};

use parking_lot::Mutex;
use peebify_transfer::control::{self, RunGate};
use peebify_transfer::net::url_host;
use peebify_transfer::progress::ProgressTracker;
use serde_json::{json, Value};

use crate::backend::downloads::extract::ExtractionProgress;
use crate::backend::downloads::install::Steps;
use crate::backend::downloads::manifest::{self, Cx, Entry, Manifest, Source, Store};
use crate::backend::downloads::queue::{Phase, Update};
use crate::backend::downloads::validator::{Record, PATCH_SUFFIX, PENDING_SUFFIX};
use crate::backend::library::game_profiles;
use crate::backend::system::fs_util::{finalize_replace, is_version_newer, list_files, manifest_key, safe_join};
use crate::backend::system::host::{self, App};
use crate::backend::system::http;
use crate::backend::system::platform::TransferGuard;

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
    pub const PARKED: &str = "Waiting for the network. It resumes once the download server answers.";
}

const NET_ONLINE: u8 = 0;
const NET_WAITING: u8 = 1;
const NET_PARKED: u8 = 2;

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
    network: AtomicU8,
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
            network: AtomicU8::new(NET_ONLINE),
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
        self.network.store(NET_ONLINE, Ordering::SeqCst);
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
        super::commands::clear_update_incomplete(&self.app, &self.profile_id());
    }

    // Drops the game's cached update and pre-download information so both are fetched again.
    pub(in crate::backend) fn clear_update_cache(&self) {
        forget_offer(&self.profile_id());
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
            self.network.store(NET_ONLINE, Ordering::SeqCst);
            self.tracker.reset_speed_baseline();
            self.report_transfer();
            return;
        }
        let _ = self.network.compare_exchange(NET_ONLINE, NET_WAITING, Ordering::SeqCst, Ordering::SeqCst);
        self.publish_offline(message);
    }

    // Shows the job parked until its server answers again, or back to only waiting for the network.
    pub(super) fn report_parked(&self, parked: bool) {
        if self.kind == JobKind::Cleanup {
            return;
        }
        self.network.store(if parked { NET_PARKED } else { NET_WAITING }, Ordering::SeqCst);
        self.publish_offline(if parked { status::PARKED } else { status::OFFLINE });
    }

    // Publishes the waiting-for-the-network state with the message, flagged as parked when it is.
    fn publish_offline(&self, message: &str) {
        let parked = self.network.load(Ordering::SeqCst) == NET_PARKED;
        let update = Update::new(self.transfer_phase()).waiting_network(true).network_parked(parked);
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

    // Returns a publisher that reports transfer progress on a timer, showing a hold or a lost network as it lasts.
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
                    match me.network.load(Ordering::SeqCst) {
                        NET_PARKED => me.publish_offline(status::PARKED),
                        NET_WAITING => me.publish_offline(status::OFFLINE),
                        _ => me.report_transfer(),
                    }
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
// The servers one job may fetch from. URLs on any of them move onto the active one; a server that is down hands over
// to the next one not tried yet, and a refused file alone moves on until one server refuses several.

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

// Returns the rest of the URL after its longest matching base, which names the same file on every server.
fn mirror_rest<'a>(url: &'a str, bases: &[String]) -> Option<&'a str> {
    let (_, rest) = bases
        .iter()
        .filter_map(|base| strip_base(url, base).map(|rest| (base.len(), rest)))
        .max_by_key(|(len, _)| *len)?;
    Some(rest)
}

// Moves the URL onto another server by its longest matching base, or nothing when no base matches.
pub(crate) fn mirror_rebase(url: &str, bases: &[String], to: &str) -> Option<String> {
    let rest = mirror_rest(url, bases)?;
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

pub(crate) const REFUSED_FILES_TO_LEAVE: usize = 3;

#[derive(Default)]
struct MirrorState {
    bases: Vec<String>,
    active: Option<usize>,
    tried: HashSet<String>,
    refused: HashMap<String, HashSet<String>>,
    refusals: HashMap<String, usize>,
}

impl MirrorState {
    // Returns the active server's base, if one is chosen.
    fn active_base(&self) -> Option<&String> {
        self.active.and_then(|i| self.bases.get(i))
    }

    // Returns the first server neither left behind nor known to refuse the file.
    fn base_for(&self, refused: &HashSet<String>) -> Option<&String> {
        self.bases.iter().find(|base| {
            let host = url_host(base);
            !refused.contains(&host) && !self.tried.contains(&host)
        })
    }
}

pub(crate) enum Switch {
    Stuck,
    Moved,
    File,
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
        *self.state.lock() = MirrorState { bases, active, ..MirrorState::default() };
    }

    // Returns how many times the hold has been engaged.
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }

    // Moves a URL onto the active server, or onto another one when the active server refused that file.
    pub(crate) fn route(&self, url: &str) -> String {
        let state = self.state.lock();
        let refused = match state.refused.is_empty() {
            true => None,
            false => mirror_rest(url, &state.bases).and_then(|rest| state.refused.get(rest)),
        };
        let on_refusing = |refused: &HashSet<String>| {
            refused.contains(&state.active_base().map_or_else(|| url_host(url), |base| url_host(base)))
        };
        let to = match refused {
            Some(refused) if on_refusing(refused) => state.base_for(refused).or(state.active_base()),
            _ => state.active_base(),
        };
        match to {
            Some(to) => mirror_rebase(url, &state.bases, to).unwrap_or_else(|| url.to_string()),
            None => url.to_string(),
        }
    }

    // Moves off a failed server onto the next one not tried yet, or says it is stuck or already moved.
    pub(crate) fn switch_from(&self, failed_url: &str) -> Switch {
        let failed = url_host(failed_url);
        let state = self.state.lock();
        if !mirror_covers(failed_url, &state.bases) {
            return Switch::Stuck;
        }
        let active_host = state.active_base().map(|b| url_host(b));
        if active_host.is_some_and(|host| host != failed) {
            return Switch::Moved;
        }
        self.leave(state, failed)
    }

    // Notes that a server refused one file, which then comes from another server, until it refuses several.
    pub(crate) fn refused(&self, failed_url: &str) -> Switch {
        let failed = url_host(failed_url);
        let mut state = self.state.lock();
        let Some(rest) = mirror_rest(failed_url, &state.bases).map(str::to_string) else {
            return Switch::Stuck;
        };
        if state.refused.entry(rest.clone()).or_default().insert(failed.clone()) {
            *state.refusals.entry(failed.clone()).or_default() += 1;
        }
        let on_active = state.active_base().is_none_or(|base| url_host(base) == failed);
        let many = state.refusals.get(&failed).is_some_and(|files| *files >= REFUSED_FILES_TO_LEAVE);
        if many && on_active && !state.tried.contains(&failed) {
            return self.leave(state, failed);
        }
        match state.refused.get(&rest).and_then(|refused| state.base_for(refused)) {
            Some(_) => Switch::File,
            None => Switch::Stuck,
        }
    }

    // Leaves the failed server for good and makes the next one not tried yet active, or says it is stuck.
    fn leave(&self, mut state: parking_lot::MutexGuard<'_, MirrorState>, failed: String) -> Switch {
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

// ------------ Transfer Adapters ------------
// How the transfer core and the publishers' scanners reach a job: its pause and cancel, its progress, its network
// status and the mirrors it fetches from.

pub(crate) type BeforeWrite = Option<Arc<dyn Fn() + Send + Sync>>;

// Runs the before-write note when the job has one.
pub(crate) fn note_write(before_write: &BeforeWrite) {
    if let Some(note) = before_write {
        note();
    }
}

pub(super) struct TransferJob {
    core: Arc<JobCore>,
    install_dir: PathBuf,
    mirrors: Option<Arc<MirrorSet>>,
    verified: Option<Arc<Mutex<HashSet<String>>>>,
}

impl TransferJob {
    // Creates the transfer hooks for a job writing into the folder, with optional mirrors.
    pub(super) fn new(core: &Arc<JobCore>, install_dir: &Path, mirrors: Option<Arc<MirrorSet>>) -> Self {
        Self {
            core: Arc::clone(core),
            install_dir: install_dir.to_path_buf(),
            mirrors,
            verified: None,
        }
    }

    // Makes the hooks record each file id the transfer verifies into the shared set.
    pub(super) fn noting_verified(mut self, verified: Arc<Mutex<HashSet<String>>>) -> Self {
        self.verified = Some(verified);
        self
    }

    // Wraps the hooks for handing to the transfer core.
    pub(super) fn shared(self) -> Arc<dyn peebify_transfer::JobHooks> {
        Arc::new(self)
    }

    // Asks the mirror set to move off a failed URL's server and logs the switch, false when it cannot.
    fn switch_from(&self, url: &str) -> bool {
        let Some(mirrors) = &self.mirrors else {
            return false;
        };
        match mirrors.switch_from(url) {
            Switch::Stuck => false,
            Switch::Moved | Switch::File => true,
            Switch::To { failed, to } => {
                if self.core.kind == JobKind::Repair {
                    log::warn!("{failed} failed, so the repair continues from {}.", url_host(&to));
                } else {
                    log::warn!("{failed} is unreachable, switching the download to {}.", url_host(&to));
                    self.core.report_transfer();
                }
                true
            }
        }
    }
}

impl peebify_transfer::JobHooks for TransferJob {
    // Returns the job's run gate for pause and cancel.
    fn gate(&self) -> &RunGate {
        &self.core.gate
    }

    // Returns the job's progress tracker.
    fn tracker(&self) -> &ProgressTracker {
        &self.core.tracker
    }

    // Returns the folder the transfer writes into.
    fn install_dir(&self) -> &Path {
        &self.install_dir
    }

    // Moves a URL onto the active mirror, or leaves it as it is without mirrors.
    fn route(&self, url: &str) -> String {
        match &self.mirrors {
            Some(mirrors) => mirrors.route(url),
            None => url.to_string(),
        }
    }

    // Returns the mirror epoch, or zero without mirrors.
    fn route_epoch(&self) -> u64 {
        self.mirrors.as_ref().map_or(0, |m| m.epoch())
    }

    // Fetches a refused file from another mirror, and moves the job off a server that refuses several files.
    fn on_refused(&self, url: &str) -> bool {
        let Some(mirrors) = &self.mirrors else {
            return false;
        };
        match mirrors.refused(url) {
            Switch::Stuck => false,
            Switch::Moved | Switch::File => true,
            Switch::To { failed, to } => {
                log::warn!(
                    "{failed} refused {REFUSED_FILES_TO_LEAVE} different files, so the rest come from {}.",
                    url_host(&to)
                );
                if self.core.kind != JobKind::Repair {
                    self.core.report_transfer();
                }
                true
            }
        }
    }

    // Tries the next mirror when a server is down.
    fn on_outage(&self, url: &str) -> bool {
        self.switch_from(url)
    }

    // Checks whether the internet itself can be reached.
    fn reaches_home(&self) -> futures::future::BoxFuture<'static, bool> {
        Box::pin(http::reaches_home())
    }

    // Checks whether the server behind the URL can be reached.
    fn can_reach(&self, url: &str) -> futures::future::BoxFuture<'static, bool> {
        let url = url.to_string();
        Box::pin(async move { http::can_reach(&url).await })
    }

    // Notes whether the network is reachable and shows or clears the offline status.
    fn network_waiting(&self, waiting: bool) {
        if waiting {
            http::note_unreachable();
        } else {
            http::note_reachable();
        }
        self.core.report_offline(if waiting { status::OFFLINE } else { "" });
    }

    // Shows the job parked until its server answers again, or back to waiting for the network.
    fn network_parked(&self, parked: bool) {
        self.core.report_parked(parked);
    }

    // Records a verified file id when the hooks were asked to note them.
    fn verified(&self, id: &str) {
        if let Some(verified) = &self.verified {
            verified.lock().insert(id.to_string());
        }
    }

    // Words a locked-file error for an install as advice to close the game, other jobs keep it as it is.
    fn locked_message(&self, error: &str) -> String {
        match self.core.kind {
            JobKind::Install => format!(
                "A game file is in use and could not be replaced. Close {} and press Update again. ({error})",
                game_profiles::display_name(self.core.profile())
            ),
            _ => error.to_string(),
        }
    }
}

pub(super) struct FileProgress {
    core: Arc<JobCore>,
    mirrors: Option<Arc<MirrorSet>>,
}

impl FileProgress {
    // Creates file progress hooks for the job with no mirrors.
    pub(super) fn transfer(core: &Arc<JobCore>) -> Self {
        Self {
            core: Arc::clone(core),
            mirrors: None,
        }
    }

    // Makes the file progress hooks reroute URLs through the mirror set.
    pub(super) fn on(mut self, mirrors: &Arc<MirrorSet>) -> Self {
        self.mirrors = Some(Arc::clone(mirrors));
        self
    }
}

impl control::Control for FileProgress {
    // Tells whether the job has been cancelled.
    fn is_cancelled(&self) -> bool {
        self.core.is_cancelled()
    }

    // Returns the job's run gate so file work pauses with it.
    fn gate(&self) -> Option<&RunGate> {
        Some(&self.core.gate)
    }
}

impl control::FileHooks for FileProgress {
    // Feeds file bytes, writes and finished files into the tracker, counting repaired files on a repair.
    fn event(&self, event: control::FileEvent) {
        let tracker = &self.core.tracker;
        match event {
            control::FileEvent::Bytes { path, delta } => {
                tracker.update_file_progress(path, delta as f64, false);
                if tracker.should_update_ui() {
                    self.core.report_transfer();
                }
            }
            control::FileEvent::Written { delta } => tracker.add_disk(delta),
            control::FileEvent::FileDone { path } => {
                tracker.update_file_progress(path, 0.0, true);
                if self.core.kind == JobKind::Repair {
                    tracker.increment_repaired_files();
                }
            }
        }
    }

    // Returns the URL moved onto the active mirror, or nothing when it stays the same.
    fn rebase_url(&self, url: &str) -> Option<String> {
        let moved = self.mirrors.as_ref()?.route(url);
        (moved != url).then_some(moved)
    }

    // Passes a network status message on as the job's offline status.
    fn status(&self, message: &str) {
        self.core.report_offline(message);
    }
}

// ------------ Pre-download Staging ------------
// Where a pre-download keeps the next version's chunks, patches and files inside the game folder, and how an update
// reads them as local sources. Also what an update costs when no patch leads from the installed version.

pub(in crate::backend) const STAGE_DIR: &str = ".peebify-predownload";
const STATE_FILE: &str = "stage.json";
const OFFER_TTL: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const TAGGED_TTL: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

static OFFERS: http::TtlCache<Value> = http::TtlCache::new(OFFER_TTL, 32);
static TAGGED: http::TtlCache<(String, Value)> = http::TtlCache::new(TAGGED_TTL, 64);
static GAPS: http::TtlCache<Value> = http::TtlCache::new(OFFER_TTL, 32);
static PACKAGED: http::TtlCache<bool> = http::TtlCache::new(OFFER_TTL, 32);

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct State {
    pub(super) version: String,
    pub(super) done: bool,
    pub(super) bytes: u64,
}

pub(super) struct Stage {
    root: PathBuf,
}

// Returns a version as a folder name, keeping letters, digits, dots, dashes and underscores.
fn folder_name(version: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    let name: String = version.trim().chars().map(|c| if plain(c) { c } else { '_' }).collect();
    name.trim_start_matches('.').to_string()
}

impl Stage {
    // Returns the staging folder of a version of the game in the folder.
    pub(super) fn at(dir: &Path, version: &str) -> Self {
        Self { root: dir.join(STAGE_DIR).join(folder_name(version)) }
    }

    // Returns the folder the staged chunks are kept in.
    pub(super) fn chunks(&self) -> PathBuf {
        self.root.join("chunks")
    }

    // Returns the folder the staged whole files are kept in, at their paths in the game.
    pub(super) fn files(&self) -> PathBuf {
        self.root.join("files")
    }

    // Returns the folder the staged patches are kept in, at the paths an update fetches them to.
    pub(super) fn patches(&self) -> PathBuf {
        self.root.join("patches")
    }

    // Reads what the staging holds, or nothing when there is no readable state.
    pub(super) fn state(&self) -> Option<State> {
        let text = std::fs::read_to_string(self.root.join(STATE_FILE)).ok()?;
        serde_json::from_str(&text).ok()
    }

    // Tells whether the staging holds everything the version needs.
    pub(super) fn is_done(&self, version: &str) -> bool {
        self.state().is_some_and(|state| state.done && state.version == version)
    }

    // Returns how many bytes the staging holds, off the async thread.
    pub(super) async fn size(&self) -> u64 {
        let root = self.root.clone();
        host::spawn_blocking(move || list_files(&root).iter().map(|(_, len)| len).sum()).await.unwrap_or(0)
    }

    // Saves what the staging holds, creating its folder.
    pub(super) fn save(&self, state: &State) -> Result<(), String> {
        std::fs::create_dir_all(&self.root).map_err(|e| format!("Could not create {}: {e}", self.root.display()))?;
        let text = serde_json::to_string(state).map_err(|e| e.to_string())?;
        crate::backend::system::fs_util::write_atomic(&self.root.join(STATE_FILE), text.as_bytes())
    }
}

// Lists the stagings in the game folder with the version each one names.
fn stagings(dir: &Path) -> Vec<(PathBuf, Option<String>)> {
    let Ok(entries) = std::fs::read_dir(dir.join(STAGE_DIR)) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| {
            let root = entry.path();
            let version = Stage { root: root.clone() }.state().map(|state| state.version);
            (root, version)
        })
        .collect()
}

// Tells whether the game folder holds a finished staging, one that waits for its version to be released.
pub(in crate::backend) fn holds_finished_staging(dir: &Path) -> bool {
    stagings(dir).into_iter().any(|(root, _)| Stage { root }.state().is_some_and(|state| state.done))
}

// Tells whether the game folder holds a finished staging of exactly this version.
pub(in crate::backend) fn staged_done(dir: &Path, version: &str) -> bool {
    Stage::at(dir, version).is_done(version)
}

// Removes the stagings the rule does not keep, and the staging folder itself once it is empty.
fn prune_with(dir: &Path, keep: impl Fn(Option<&str>) -> bool) {
    for (root, version) in stagings(dir) {
        if keep(version.as_deref()) {
            continue;
        }
        let named = version.as_deref().unwrap_or("an unknown version");
        match std::fs::remove_dir_all(&root) {
            Ok(()) => log::info!("Removed the pre-download for {named} from {}.", dir.display()),
            Err(e) => log::warn!("Could not remove the old pre-download {}: {e}", root.display()),
        }
    }
    let _ = std::fs::remove_dir(dir.join(STAGE_DIR));
}

// Removes every staging in the game folder except the one for the given version, off the async thread.
pub(super) async fn keep_only(dir: &Path, version: &str) {
    let (dir, version) = (dir.to_path_buf(), version.to_string());
    let _ = host::spawn_blocking(move || prune_with(&dir, |staged| staged == Some(version.as_str()))).await;
}

// Removes the stagings of versions the installed one has reached, keeping newer ones and any still being started.
pub(super) async fn drop_reached(dir: &Path, installed: Option<String>) {
    let dir = dir.to_path_buf();
    let _ = host::spawn_blocking(move || {
        let ahead = |staged: &str| installed.as_deref().is_none_or(|installed| is_version_newer(staged, installed));
        prune_with(&dir, |staged| staged.is_none_or(ahead))
    })
    .await;
}

// Removes, once an update is sealed, every staging the installed version reached or that names no version.
pub(super) async fn settle(dir: &Path, installed: &str) {
    if installed.trim().is_empty() {
        return;
    }
    let (dir, installed) = (dir.to_path_buf(), installed.to_string());
    let _ = host::spawn_blocking(move || {
        prune_with(&dir, |staged| staged.is_some_and(|staged| is_version_newer(staged, &installed)))
    })
    .await;
}

// ------------ Update Day ------------
// An update reads hash-checked chunks from every staging, its own first, but takes only its own patches and files.
// The stagings the new version reached are removed only once the update is sealed.

// Returns the staged chunk folders in the game folder, the given version's first.
pub(super) fn staged_chunk_dirs(dir: &Path, version: &str) -> Vec<PathBuf> {
    let own = Stage::at(dir, version).chunks();
    let others = stagings(dir).into_iter().map(|(root, _)| Stage { root }.chunks()).filter(|chunks| *chunks != own);
    std::iter::once(own.clone()).chain(others).filter(|chunks| chunks.is_dir()).collect()
}

// Points the manifest's chunked files at the staged chunk folders, so they are read from disk before the network.
pub(super) fn attach_chunks(manifest: &mut Manifest, chunk_dirs: Vec<PathBuf>) -> bool {
    if chunk_dirs.is_empty() {
        return false;
    }
    let mut stores: HashMap<*const Store, Arc<Store>> = HashMap::new();
    let containers = manifest.containers.iter_mut().flat_map(|container| container.parts.iter_mut());
    for entry in manifest.entries.iter_mut().chain(containers) {
        let Source::Chunks { store, chunks: list } = &entry.source else {
            continue;
        };
        let local = Arc::clone(stores.entry(Arc::as_ptr(store)).or_insert_with(|| {
            Arc::new(Store { prefix: store.prefix.clone(), compressed: store.compressed, local: chunk_dirs.clone() })
        }));
        entry.source = Source::Chunks { store: local, chunks: Arc::clone(list) };
    }
    true
}

// Moves the staged patches into the game folder, where the update finds them as already fetched.
pub(super) async fn place_patches(dir: &Path, stage: &Stage) -> usize {
    let (dir, from) = (dir.to_path_buf(), stage.patches());
    host::spawn_blocking(move || {
        let mut placed = 0usize;
        for (path, _) in list_files(&from) {
            let named = path.file_name().and_then(|name| name.to_str()).is_some_and(|n| n.ends_with(PATCH_SUFFIX));
            let rel = path.strip_prefix(&from).ok().map(|rel| rel.to_string_lossy().to_string());
            let Some(rel) = rel.filter(|_| named) else {
                continue;
            };
            let Ok(dest) = safe_join(&dir, &rel) else {
                continue;
            };
            if let Some(parent) = dest.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if let Err(e) = finalize_replace(&path, &dest) {
                log::warn!("A pre-downloaded patch could not be put in place, so it is fetched again: {e}");
                continue;
            }
            placed += 1;
            // A rename keeps the old modified time, and the start-up sweep removes stray patch files a week old.
            let touched = std::fs::OpenOptions::new().write(true).open(&dest);
            if let Err(e) = touched.and_then(|file| file.set_modified(std::time::SystemTime::now())) {
                log::debug!("The placed patch {} keeps its old modified time: {e}", dest.display());
            }
        }
        placed
    })
    .await
    .unwrap_or(0)
}

// Moves the staged copies of files still to fetch into place once they check out, and returns their paths.
pub(super) async fn place_files<S: Steps + ?Sized>(
    s: &S,
    dir: &Path,
    stage: &Stage,
    fetch: &mut Vec<Entry>,
) -> Result<Vec<PathBuf>, String> {
    let from = stage.files();
    if fetch.is_empty() || !from.is_dir() {
        return Ok(Vec::new());
    }
    let staged = |entry: &Entry| {
        let path = safe_join(&from, &entry.path).ok()?;
        let whole = std::fs::metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() == entry.size);
        let pending = peebify_transfer::part::with_suffix(&path, PENDING_SUFFIX).exists();
        (whole && !pending).then_some(path)
    };
    let candidates: Vec<Entry> =
        fetch.iter().filter(|entry| !entry.chunked() && staged(entry).is_some()).cloned().collect();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }
    let invalid = s.check(&from, candidates.clone(), "Checking the pre-downloaded files...", false).await?.invalid;
    let refused: HashSet<String> = invalid.iter().map(|entry| manifest_key(&entry.path)).collect();
    let ready: Vec<(Entry, PathBuf)> = candidates
        .into_iter()
        .filter(|entry| !refused.contains(&manifest_key(&entry.path)))
        .filter_map(|entry| staged(&entry).map(|path| (entry, path)))
        .collect();
    if ready.is_empty() {
        return Ok(Vec::new());
    }
    s.note_write();
    let dir = dir.to_path_buf();
    let placed = host::spawn_blocking(move || {
        let mut placed: Vec<(String, PathBuf)> = Vec::new();
        for (entry, from) in ready {
            let Ok(dest) = safe_join(&dir, &entry.path) else {
                continue;
            };
            if let Some(parent) = dest.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match finalize_replace(&from, &dest) {
                Ok(()) => {
                    let _ = std::fs::remove_file(peebify_transfer::part::with_suffix(&dest, PENDING_SUFFIX));
                    placed.push((manifest_key(&entry.path), dest));
                }
                Err(e) => log::warn!("{} is downloaded instead of taken from the pre-download: {e}", entry.path),
            }
        }
        placed
    })
    .await
    .map_err(|e| format!("pre-download task panicked: {e}"))?;
    let keys: HashSet<&str> = placed.iter().map(|(key, _)| key.as_str()).collect();
    fetch.retain(|entry| !keys.contains(manifest_key(&entry.path).as_str()));
    log::info!("Took {} file(s) from the pre-download instead of downloading them.", placed.len());
    Ok(placed.into_iter().map(|(_, path)| path).collect())
}

// ------------ The Offer ------------
// Whether a pre-download is open for the installed game, its version, rough size and whether it is staged. Answers
// are kept a while, an open one for hours per version. A look removes only stagings the installed game reached.

// Returns roughly what a pre-download fetches from the install record alone, or nothing when the record is empty.
pub(super) fn estimate(dir: &Path, manifest: &Manifest) -> Option<u64> {
    let record = Record::load(dir);
    if record.is_empty() || record.held() {
        return None;
    }
    let files: Vec<Entry> = manifest.files().cloned().collect();
    let trusted = record.triage(dir, &files).trusted;
    let changed: HashMap<String, &Entry> = files
        .iter()
        .map(|entry| (manifest_key(&entry.path), entry))
        .filter(|(key, _)| !trusted.contains(key))
        .collect();
    let recorded: HashMap<String, (u64, String)> =
        record.files().iter().map(|file| (manifest_key(&file.path), (file.size, file.hash.to_lowercase()))).collect();
    let (mut bytes, mut covered) = (0u64, HashSet::new());
    for delta in &manifest.deltas {
        let outputs: Vec<String> = delta.outputs.iter().map(|path| manifest_key(path)).collect();
        let fits = delta.bases.iter().all(|base| {
            let recorded = recorded.get(&manifest_key(&base.path));
            recorded.is_some_and(|(size, hash)| *size == base.size && *hash == base.hash.expected())
        });
        let wanted = outputs.iter().any(|key| changed.contains_key(key));
        if !fits || !wanted || outputs.iter().any(|key| covered.contains(key)) {
            continue;
        }
        bytes += delta.patch.size;
        covered.extend(outputs);
    }
    let whole: u64 =
        changed.iter().filter(|(key, _)| !covered.contains(*key)).map(|(_, entry)| entry.fetch_size()).sum();
    Some(bytes + whole)
}

// Forgets the game's cached pre-download offer and patch gap so the next look asks its publisher again.
pub(super) fn forget_offer(profile_id: &str) {
    OFFERS.remove(profile_id);
    TAGGED.remove(profile_id);
    GAPS.remove(profile_id);
    PACKAGED.remove(profile_id);
}

// Returns an open offer kept for the installed and live versions, with whether it is staged read again from disk.
async fn tagged_offer(profile_id: &str, tag: &str, dir: &Path) -> Option<Value> {
    let (_, mut answer) = TAGGED.get(profile_id).filter(|(kept, _)| kept == tag)?;
    let (path, version) = (dir.to_path_buf(), answer["version"].as_str()?.to_string());
    answer["done"] = json!(host::spawn_blocking(move || staged_done(&path, &version)).await.unwrap_or(false));
    log::debug!("{profile_id}: the pre-download offer kept for {tag} is used again.");
    Some(answer)
}

// Returns the pre-download open for the installed game, with its version, size and whether it is staged, or null.
pub(in crate::backend) async fn offer(app: &App, profile: &'static Value, dir: &Path, live: &str) -> Value {
    let profile_id = game_profiles::profile_id(profile).to_string();
    if let Some(known) = OFFERS.get(&profile_id) {
        return known;
    }
    let publisher = manifest::publisher(profile);
    let tag = format!("{}>{live}", publisher.installed_version(dir).unwrap_or_default());
    if let Some(known) = tagged_offer(&profile_id, &tag, dir).await {
        OFFERS.set(&profile_id, known.clone());
        return known;
    }
    let core = JobCore::new(app.clone(), JobKind::Install, profile);
    let cx = Cx { app, profile, dir, purpose: JobKind::Install, job: TransferJob::new(&core, dir, None).shared() };
    let found = match publisher.predownload(&cx).await {
        Ok(found) => found,
        Err(e) => {
            log::warn!("{profile_id}: could not read the pre-download offer: {e}");
            return Value::Null;
        }
    };
    let (path, installed) = (dir.to_path_buf(), publisher.installed_version(dir));
    let ahead = |next: &Manifest| installed.as_deref().is_some_and(|known| is_version_newer(&next.version, known));
    let answer = match found.filter(ahead) {
        Some(next) => {
            drop_reached(dir, installed.clone()).await;
            let version = next.version.clone();
            let sized = move || (estimate(&path, &next), Stage::at(&path, &next.version).is_done(&next.version));
            let (bytes, done) = host::spawn_blocking(sized).await.unwrap_or((None, false));
            let answer = json!({ "version": version, "downloadBytes": bytes, "done": done });
            TAGGED.set(&profile_id, (tag, answer.clone()));
            answer
        }
        None => {
            drop_reached(dir, installed).await;
            Value::Null
        }
    };
    OFFERS.set(&profile_id, answer.clone());
    answer
}

// ------------ Too Old To Patch ------------
// An update its publisher has no patch for from the installed version, and that fetches at least half of the game
// again, is named with its size, so it is confirmed first and auto update leaves it to the user.

// Returns the version and download size of an update too old to patch that fetches most of the game, or null.
pub(in crate::backend) async fn patch_gap(app: &App, profile: &'static Value, dir: &Path) -> Value {
    let profile_id = game_profiles::profile_id(profile).to_string();
    if let Some(known) = GAPS.get(&profile_id) {
        return known;
    }
    let publisher = manifest::publisher(profile);
    let core = JobCore::new(app.clone(), JobKind::Install, profile);
    let cx = Cx { app, profile, dir, purpose: JobKind::Install, job: TransferJob::new(&core, dir, None).shared() };
    let next = match publisher.manifest(&cx).await {
        Ok(next) => next,
        Err(e) => {
            log::warn!("{profile_id}: could not size the update: {e}");
            return Value::Null;
        }
    };
    PACKAGED.set(&profile_id, !next.containers.is_empty());
    let answer = if next.unpatched {
        let (path, version) = (dir.to_path_buf(), next.version.clone());
        match host::spawn_blocking(move || whole_share(&path, &next)).await.ok().flatten() {
            Some(bytes) => {
                log::info!("{profile_id}: no patch leads from the installed version to {version}; {bytes} bytes to fetch.");
                json!({ "version": version, "downloadBytes": bytes })
            }
            None => Value::Null,
        }
    } else {
        Value::Null
    };
    GAPS.set(&profile_id, answer.clone());
    answer
}

// Tells whether the game's update, as last sized, comes in packages, or nothing when it was not sized lately.
pub(in crate::backend) fn packaged_update(profile_id: &str) -> Option<bool> {
    PACKAGED.get(profile_id)
}

// Returns what an unpatched update fetches when that is at least half of the whole game, or nothing.
pub(super) fn whole_share(dir: &Path, manifest: &Manifest) -> Option<u64> {
    let whole: u64 = manifest.files().map(Entry::fetch_size).sum();
    let fetched = estimate(dir, manifest).unwrap_or(whole);
    (whole > 0 && fetched.saturating_mul(2) >= whole).then_some(fetched)
}

// ------------ Tests ------------

#[cfg(test)]
mod tests {
    use crate::backend::downloads::manifest::{Base, Chunk, Delta, Hash, Patch, Publisher};
    use crate::backend::games::{bd2, bluepoch, hypergryph, sophon, yostar};
    use crate::backend::system::fs_util::TempDir;

    use super::*;

    // ------------ Install, Repair and Clean-up Engine Tests ------------
    // Error wording and failure kinds, disk space and headroom, and mirror routing and failover.

    #[test]
    fn raw_transfer_errors_reach_the_user_as_plain_advice() {
        let http =
            user_facing_error("HTTP Error: 404 Not Found for URL https://cdn.example.com/a.pak")
                .unwrap();
        assert!(http.contains("HTTP 404"), "{http}");
        assert!(!http.contains("cdn.example.com"), "{http}");
        let short = user_facing_error("HTTP 404 for https://x/y").unwrap();
        assert!(short.contains("HTTP 404"), "{short}");
        assert!(!short.contains("https://x/y"), "{short}");
        let network = user_facing_error("Stream error: error decoding response body").unwrap();
        assert!(network.contains("press Retry"), "{network}");
        assert_eq!(
            user_facing_error(
                "a.pak is in use and could not be replaced. Close PGR and press Update again. (Finalize error for a.pak: Could not replace a.pak. Is the game running? [os:32])"
            ),
            None
        );
        assert_eq!(user_facing_error("Validation failed: 2 file(s) are still corrupt."), None);
        for text in [http, short, network] {
            assert!(!text.contains(" \u{2014} ") && !text.contains(" \u{2013} ") && !text.contains(" - "));
        }
    }

    #[test]
    fn a_host_outage_is_passed_on_as_it_is_and_never_read_as_a_network_blip() {
        let message = peebify_transfer::files::host_unreachable_message("cdn.example.com");
        assert_ne!(
            crate::backend::system::fs_util::classify(&message),
            crate::backend::system::fs_util::FailureKind::Network
        );
        assert_eq!(user_facing_error(&message), None);
    }

    #[test]
    fn a_full_disk_is_recognized_from_the_os_and_from_the_space_check() {
        use crate::backend::system::fs_util::is_disk_full;
        assert!(is_disk_full(
            "Not enough disk space in D:\\Games. This needs about 3.0 GB free but only 1.0 GB is available. Free up space and try again."
        ));
        assert!(is_disk_full("Write error: x (os error 112)"));
        assert!(!is_disk_full("range request failed: connection reset"));
    }

    #[test]
    fn replaced_files_count_their_growth_and_the_copies_waiting_beside_their_parts() {
        let gib = 1u64 << 30;
        let mib = 1u64 << 20;
        let cap = peebify_transfer::ledger::CHECKPOINT_BYTES;
        let paks: Vec<(u64, u64)> = (0..10).map(|_| (2 * gib, 2 * gib - 100 * mib)).collect();
        let needed = replacement_bytes(&paks, 4, cap);
        let growth = 10 * 100 * mib;
        let in_flight = 4 * (2 * gib - 100 * mib);
        assert_eq!(needed, growth + in_flight + cap);
        assert!(needed < 20 * gib);

        assert_eq!(replacement_bytes(&[(gib, 0), (10 * mib, 0)], 24, cap), gib + 10 * mib);
        assert_eq!(replacement_bytes(&[(10 * mib, 50 * mib)], 24, cap), 10 * mib);

        let small: Vec<(u64, u64)> = (0..40).map(|_| (mib, mib)).collect();
        assert_eq!(replacement_bytes(&small, 24, cap), 40 * mib);
        assert_eq!(replacement_bytes(&[], 24, cap), 0);

        let hashed = [(10u64 << 30, 10u64 << 30), (10 << 30, 10 << 30)];
        assert_eq!(replacement_bytes(&hashed, 1, 0), 10 << 30);
        assert_eq!(replacement_bytes(&hashed, 24, 0), 20 << 30);
        assert_eq!(replacement_bytes(&[(500, 0)], 24, 0), 500);
        assert_eq!(replacement_bytes(&[(500, 200)], 24, 0), 300 + 200);
        assert_eq!(replacement_bytes(&[(100, 400)], 24, 0), 100);

        assert_eq!(replacement_bytes(&[(12, 0), (12, 4), (12, 12)], 0, 0), 20);
    }

    #[test]
    fn nothing_to_write_needs_nothing() {
        assert_eq!(required_free_bytes(0, 2.1, HEADROOM_INSTALL), 0);
    }

    #[test]
    fn small_writes_use_the_headroom_floor() {
        let gib = 1u64 << 30;
        assert_eq!(required_free_bytes(gib, 1.0, HEADROOM_INSTALL), gib + HEADROOM_INSTALL);
    }

    #[test]
    fn large_writes_scale_the_headroom() {
        let write = 100u64 << 30;
        assert_eq!(
            required_free_bytes(write, SPLIT_ARCHIVE_MULTIPLIER, HEADROOM_INSTALL),
            (write as f64 * SPLIT_ARCHIVE_MULTIPLIER) as u64 + write / 20
        );
    }

    #[test]
    fn rebase_moves_a_url_onto_another_mirror() {
        let bases: Vec<String> = vec!["https://a.example.com/game".into(), "https://b.example.com/game".into()];
        assert_eq!(
            mirror_rebase("https://a.example.com/game/data/x.pak", &bases, "https://b.example.com/game").as_deref(),
            Some("https://b.example.com/game/data/x.pak")
        );
        assert_eq!(mirror_rebase("https://a.example.com/gamex/x.pak", &bases, "https://b.example.com/game"), None);
        assert_eq!(mirror_rebase("https://other.example.com/game/x", &bases, "https://b.example.com/game"), None);
        assert!(mirror_covers("https://b.example.com/game/x", &bases));
        assert!(!mirror_covers("https://b.example.com/gamex", &bases));
    }

    #[test]
    fn rebase_prefers_the_longest_base() {
        let bases: Vec<String> = vec!["https://a.example.com".into(), "https://a.example.com/deep".into()];
        assert_eq!(
            mirror_rebase("https://a.example.com/deep/f", &bases, "https://b.example.com/x").as_deref(),
            Some("https://b.example.com/x/f")
        );
    }

    #[test]
    fn a_mirror_set_routes_to_the_active_server_and_moves_on_when_one_fails() {
        let moved = |switch: Switch| !matches!(switch, Switch::Stuck);
        let mirrors = MirrorSet::new(
            vec!["https://a.example.com/game".into(), "https://b.example.com/game".into()],
            Some(1),
        );
        assert_eq!(mirrors.route("https://a.example.com/game/x.pak"), "https://b.example.com/game/x.pak");
        assert_eq!(mirrors.route("https://other.example.com/x.pak"), "https://other.example.com/x.pak");

        assert!(moved(mirrors.switch_from("https://b.example.com/game/x.pak")));
        assert_eq!(mirrors.epoch(), 1);
        assert_eq!(mirrors.route("https://a.example.com/game/x.pak"), "https://a.example.com/game/x.pak");
        assert!(moved(mirrors.switch_from("https://b.example.com/game/y.pak")), "already moved off b");
        assert!(!moved(mirrors.switch_from("https://a.example.com/game/x.pak")), "every server failed");
        assert!(!moved(mirrors.switch_from("https://other.example.com/x.pak")));

        let publisher_only = MirrorSet::new(vec!["https://a.example.com/pkg".into()], Some(0));
        assert_eq!(publisher_only.route("https://a.example.com/pkg/full.zip"), "https://a.example.com/pkg/full.zip");
        assert!(!moved(publisher_only.switch_from("https://a.example.com/pkg/full.zip")));

        let untouched = MirrorSet::new(vec!["https://a.example.com/game".into()], None);
        assert_eq!(untouched.route("https://a.example.com/game/x.pak"), "https://a.example.com/game/x.pak");
    }

    #[test]
    fn a_refused_file_alone_moves_until_one_server_refuses_several() {
        let bases: Vec<String> = ["a", "b", "c"].iter().map(|h| format!("https://{h}.example.com/game")).collect();
        let mirrors = MirrorSet::new(bases, None);
        let on = |host: &str, file: &str| format!("https://{host}.example.com/game/{file}");
        assert!(matches!(mirrors.refused(&on("a", "x%402x.png")), Switch::File));
        assert_eq!(mirrors.route(&on("a", "x%402x.png")), on("b", "x%402x.png"), "only the refused file moves");
        assert_eq!(mirrors.route(&on("a", "y.png")), on("a", "y.png"));
        assert!(matches!(mirrors.refused(&on("a", "x%402x.png")), Switch::File), "the same file counts once");
        assert_eq!(mirrors.epoch(), 0);

        assert!(matches!(mirrors.refused(&on("b", "x%402x.png")), Switch::File));
        assert_eq!(mirrors.route(&on("a", "x%402x.png")), on("c", "x%402x.png"));
        assert!(matches!(mirrors.refused(&on("c", "x%402x.png")), Switch::Stuck), "every server refused it");

        assert!(matches!(mirrors.refused(&on("b", "v.png")), Switch::File));
        assert!(matches!(mirrors.refused(&on("a", "y.png")), Switch::File));
        match mirrors.refused(&on("a", "z.png")) {
            Switch::To { failed, to } => {
                assert_eq!((failed.as_str(), to.as_str()), ("a.example.com", "https://b.example.com/game"))
            }
            _ => panic!("a server that refuses {REFUSED_FILES_TO_LEAVE} files is left"),
        }
        assert_eq!(mirrors.epoch(), 1);
        assert_eq!(mirrors.route(&on("a", "w.png")), on("b", "w.png"));
        assert_eq!(mirrors.route(&on("a", "v.png")), on("c", "v.png"), "b refused this one before");
        assert_eq!(mirrors.route(&on("a", "x%402x.png")), on("b", "x%402x.png"), "refused everywhere, so it stays");

        let alone = MirrorSet::new(vec!["https://a.example.com/game".into()], Some(0));
        assert!(matches!(alone.refused(&on("a", "x.png")), Switch::Stuck), "no other server to try");
        assert!(matches!(alone.refused("https://other.example.com/x.png"), Switch::Stuck));
    }

    const GIB: u64 = 1 << 30;

    fn required(game: impl Publisher, download: u64, install: u64) -> u64 {
        let (write_bytes, multiplier) = game.write_space(download, install);
        required_free_bytes(write_bytes, multiplier, HEADROOM_INSTALL)
    }

    #[test]
    fn each_kind_of_install_needs_room_for_what_it_writes() {
        let archives = (50 * GIB) as f64 * SPLIT_ARCHIVE_MULTIPLIER;
        let archives = archives as u64 + (50 * GIB / 20).max(HEADROOM_INSTALL);
        assert_eq!(required(hypergryph::Hypergryph, 50 * GIB, 0), archives);
        assert_eq!(required(bluepoch::Bluepoch, 50 * GIB, 60 * GIB), archives);
        assert_eq!(
            required(hypergryph::Hypergryph, 50 * GIB, 60 * GIB),
            110 * GIB + (110 * GIB / 20).max(HEADROOM_INSTALL)
        );
        assert_eq!(required(bd2::Bd2::default(), 4 * GIB, 6 * GIB), 10 * GIB + HEADROOM_INSTALL);
        assert_eq!(required(sophon::Sophon, 20 * GIB, 30 * GIB), 30 * GIB + HEADROOM_INSTALL);
        assert_eq!(required(yostar::Yostar, 30 * GIB, 0), 30 * GIB + HEADROOM_INSTALL);
        assert_eq!(required(yostar::Yostar, 0, 0), 0, "unknown sizes need nothing");
    }

    #[test]
    fn only_client_errors_are_permanent_for_a_transfer() {
        let status = http::permanent_client_status;
        for code in [403, 404, 410] {
            assert_eq!(status(&format!("HTTP {code} for https://cdn/x.pak")), Some(code));
        }
        for transient in [
            "HTTP 408 for https://cdn/x.pak",
            "HTTP 429 for https://cdn/x.pak",
            "HTTP 503 for https://cdn/x.pak",
            "HTTP 206 for https://cdn/x.pak",
        ] {
            assert_eq!(status(transient), None, "{transient}");
        }
        let refused = "The server could not continue a.pak from where it stopped, so it starts over.";
        for other in [
            "Request error: timed out",
            "failed verification after re-download (got a, expected b)",
            "Write error: HTTP 404",
            refused,
        ] {
            assert_eq!(status(other), None, "{other}");
        }
        assert_eq!(
            crate::backend::system::fs_util::classify(refused),
            crate::backend::system::fs_util::FailureKind::Other
        );
        assert!(status("HTTP Error: 404 for URL https://cdn/a.pak").is_some());
    }

    #[test]
    fn a_download_whose_bytes_are_all_in_but_still_hashing_shows_as_checking_with_no_speed() {
        let app = App::new();
        let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
        let log = Arc::clone(&seen);
        app.subscribe(move |event| {
            if let Some(job) =
                event.payload["jobs"].as_array().and_then(|jobs| jobs.iter().find(|j| j["gameId"] == "pgr"))
            {
                log.lock().push(job.clone());
            }
        });
        let latest = || seen.lock().last().cloned().unwrap();
        for kind in [JobKind::Install, JobKind::Repair] {
            let core = JobCore::new(app.clone(), kind, game_profiles::profile("pgr"));
            let tracker = &core.tracker;
            tracker.begin("downloading", 1000.0, 1, Some([("a.pak".to_string(), 1000.0)].into()));
            tracker.queue_read_back(800);
            tracker.add_bytes("a.pak", 600);
            tracker.add_network(600);
            core.report_transfer();
            assert_eq!(latest()["phase"], core.transfer_phase().as_str(), "bytes are still coming");

            tracker.add_bytes("a.pak", 400);
            tracker.read_back(200);
            core.report_transfer();
            let job = latest();
            assert_eq!((job["speed"].as_f64(), job["networkSpeed"].as_f64()), (Some(0.0), Some(0.0)));
            match kind {
                JobKind::Repair => assert_eq!(job["phase"], "repairing", "a repair stays on its replace stage"),
                _ => assert_eq!(
                    (job["phase"].as_str(), job["percent"].as_f64()),
                    (Some("verifying"), Some(READ_BACK_SHARE / 4.0))
                ),
            }

            core.gate.pause();
            core.publish(Phase::Downloading, json!({ "status": status::PAUSED }));
            assert_eq!(
                (latest()["phase"].as_str(), latest()["paused"].as_bool()),
                (Some(job["phase"].as_str().unwrap()), Some(true))
            );
            core.gate.resume();

            tracker.read_back(600);
            core.report_transfer();
            if kind == JobKind::Install {
                assert_eq!(
                    (latest()["phase"].as_str(), latest()["percent"].as_f64()),
                    (Some("verifying"), Some(READ_BACK_SHARE))
                );
            }
            core.publish(Phase::Cancelled, json!({ "status": status::CANCELLED }));
        }
    }

    #[test]
    fn patching_shows_its_own_phase_with_no_speed_and_stays_put_while_paused() {
        let app = App::new();
        let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
        let log = Arc::clone(&seen);
        app.subscribe(move |event| {
            if let Some(job) =
                event.payload["jobs"].as_array().and_then(|jobs| jobs.iter().find(|j| j["gameId"] == "hsr"))
            {
                log.lock().push(job.clone());
            }
        });
        let latest = || seen.lock().last().cloned().unwrap();
        let core = JobCore::new(app.clone(), JobKind::Install, game_profiles::profile("hsr"));
        core.tracker.begin("patching", 400.0, 2, None);
        core.tracker.update_validation_progress(100.0);
        core.report_patching();
        let job = latest();
        assert_eq!((job["phase"].as_str(), job["percent"].as_f64()), (Some("patching"), Some(25.0)));
        assert_eq!(
            (job["speed"].as_f64(), job["networkSpeed"].as_f64(), job["etaSecs"].as_f64()),
            (Some(0.0), Some(0.0), Some(0.0))
        );

        core.gate.pause();
        core.send_progress(Phase::Downloading, status::PAUSED, json!({}));
        assert_eq!((latest()["phase"].as_str(), latest()["paused"].as_bool()), (Some("patching"), Some(true)));
        core.gate.resume();
        core.send_progress(Update::new(Phase::Downloading).resumed(), &core.transfer_status(), json!({}));
        assert_eq!((latest()["phase"].as_str(), latest()["paused"].as_bool()), (Some("patching"), Some(false)));

        let done =
            json!({ "percentage": 100, "freedBytes": 4096, "freedFiles": 3, "unknownBytes": 10, "unknownFiles": 1 });
        core.send_progress(Phase::Done, status::COMPLETED, done);
        let ended = seen.lock().iter().rev().find(|job| job["phase"] == "done").cloned().unwrap();
        assert_eq!((ended["freedBytes"].as_f64(), ended["freedFiles"].as_f64()), (Some(4096.0), Some(3.0)));
        assert_eq!((ended["unknownBytes"].as_f64(), ended["unknownFiles"].as_f64()), (Some(10.0), Some(1.0)));
        assert_eq!(job["freedBytes"].as_f64(), Some(0.0), "a job that is still running has freed nothing yet");
    }

    #[test]
    fn the_rounds_of_a_patched_update_report_one_download_stage() {
        let app = App::new();
        let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
        let log = Arc::clone(&seen);
        app.subscribe(move |event| {
            if let Some(job) =
                event.payload["jobs"].as_array().and_then(|jobs| jobs.iter().find(|j| j["gameId"] == "hsr"))
            {
                log.lock().push(job.clone());
            }
        });
        let latest = || {
            let job = seen.lock().last().cloned().unwrap();
            (job["phase"].as_str().unwrap().to_string(), job["percent"].as_f64().unwrap())
        };
        let at = |phase: &str, percent: f64| (phase.to_string(), percent);
        let core = JobCore::new(app.clone(), JobKind::Install, game_profiles::profile("hsr"));

        core.stage_round(Some(20.0));
        core.tracker.begin("downloading", 1000.0, 1, Some([("p".to_string(), 1000.0)].into()));
        core.tracker.queue_read_back(1000);
        core.tracker.add_bytes("p", 500);
        core.report_transfer();
        assert_eq!(latest(), at("downloading", 10.0));
        core.tracker.add_bytes("p", 500);
        core.report_transfer();
        assert_eq!(latest(), at("downloading", 20.0), "fetched patches are checked inside the download stage");
        assert_eq!(seen.lock().last().unwrap()["speed"].as_f64(), Some(0.0));

        core.stage_round(Some(60.0));
        core.tracker.begin("patching", 400.0, 2, None);
        core.tracker.update_validation_progress(100.0);
        core.report_patching();
        assert_eq!(latest(), at("patching", 30.0));
        core.gate.pause();
        core.send_progress(Phase::Downloading, status::PAUSED, json!({}));
        assert_eq!(latest(), at("patching", 30.0), "a pause leaves the bar where it stood");
        core.gate.resume();
        core.send_progress(Update::new(Phase::Downloading).resumed(), &core.transfer_status(), json!({}));
        assert_eq!(latest(), at("patching", 30.0));

        core.stage_round(Some(100.0));
        core.report_transfer();
        assert_eq!(latest(), at("downloading", 30.0), "the last round starts where the bar stood, not at its end");
        core.tracker.begin("downloading", 200.0, 1, Some([("c".to_string(), 200.0)].into()));
        core.tracker.queue_read_back(200);
        core.tracker.add_bytes("c", 100);
        core.report_transfer();
        assert_eq!(latest(), at("downloading", 65.0));
        core.tracker.add_bytes("c", 100);
        core.report_transfer();
        assert_eq!(latest().0, "verifying", "the read-back after the last round is the verify stage");

        core.stage_round(None);
        let plain = JobCore::new(app.clone(), JobKind::Install, game_profiles::profile("hsr"));
        plain.tracker.begin("downloading", 100.0, 1, Some([("f".to_string(), 100.0)].into()));
        plain.tracker.add_bytes("f", 40);
        plain.report_transfer();
        assert_eq!(latest(), at("downloading", 40.0), "a job with one round reports that round as it is");
    }

    #[test]
    fn checksum_failures_classify_as_validation() {
        assert_eq!(
            crate::backend::system::fs_util::classify(
                "failed verification after re-download (got a, expected b)"
            ),
            crate::backend::system::fs_util::FailureKind::Validation
        );
    }

    // ------------ Pre-download Staging Tests ------------
    // Staging folder names, pruning, the staged chunk store and the size estimate.

    fn state(version: &str) -> State {
        State { version: version.to_string(), done: true, bytes: 1 }
    }

    #[test]
    fn a_version_becomes_a_plain_folder_name() {
        assert_eq!(folder_name("5.2.0"), "5.2.0");
        assert_eq!(folder_name(" 2.5.1-beta "), "2.5.1-beta");
        assert_eq!(folder_name("../x y"), "_x_y");
    }

    #[test]
    fn only_the_kept_version_survives_a_prune_and_an_empty_staging_folder_goes() {
        let dir = TempDir::new("stage-prune");
        let (old, next) = (Stage::at(dir.path(), "1.1"), Stage::at(dir.path(), "1.2"));
        old.save(&state("1.1")).unwrap();
        next.save(&state("1.2")).unwrap();
        assert!(next.is_done("1.2") && !next.is_done("1.3"));
        prune_with(dir.path(), |version| version == Some("1.2"));
        assert!(old.state().is_none());
        assert_eq!(next.state(), Some(state("1.2")));
        prune_with(dir.path(), |_| false);
        assert!(!dir.path().join(STAGE_DIR).exists());
    }

    #[test]
    fn chunked_files_read_the_staged_chunks_first_through_one_shared_store() {
        let dir = TempDir::new("stage-chunks");
        let stage = Stage::at(dir.path(), "2.0");
        let store = Arc::new(Store { prefix: "https://cdn.example.com/c".into(), compressed: true, local: Vec::new() });
        let chunked = |path: &str| Entry {
            path: path.into(),
            size: 4,
            hash: Hash::None,
            source: Source::Chunks { store: Arc::clone(&store), chunks: vec![Chunk::default()].into() },
            live: false,
        };
        let mut manifest = Manifest { entries: vec![chunked("a"), chunked("b")], ..Manifest::default() };
        assert!(!attach_chunks(&mut manifest, staged_chunk_dirs(dir.path(), "2.0")), "nothing is staged yet");
        let retagged = Stage::at(dir.path(), "1.9");
        std::fs::create_dir_all(retagged.chunks()).unwrap();
        assert_eq!(staged_chunk_dirs(dir.path(), "2.0"), vec![retagged.chunks()], "another version's chunks count");
        std::fs::create_dir_all(stage.chunks()).unwrap();
        assert_eq!(staged_chunk_dirs(dir.path(), "2.0"), vec![stage.chunks(), retagged.chunks()], "its own go first");
        assert!(attach_chunks(&mut manifest, staged_chunk_dirs(dir.path(), "2.0")));
        let stores: Vec<&Arc<Store>> = manifest
            .entries
            .iter()
            .filter_map(|entry| match &entry.source {
                Source::Chunks { store, .. } => Some(store),
                _ => None,
            })
            .collect();
        assert_eq!(stores[0].local, vec![stage.chunks(), retagged.chunks()]);
        assert_eq!(&*stores[0].prefix, "https://cdn.example.com/c");
        assert!(Arc::ptr_eq(stores[0], stores[1]));
    }

    #[test]
    fn the_estimate_counts_changed_files_once_and_a_patch_in_place_of_the_file_it_writes() {
        let dir = TempDir::new("stage-estimate");
        let (same, old, new) = (Hash::Md5([1; 16]), Hash::Md5([2; 16]), Hash::Md5([3; 16]));
        dir.write("a.bin", b"aaaa");
        dir.write("b.bin", b"bbbbbb");
        let installed = [Entry::new("a.bin", 4, same, ""), Entry::new("b.bin", 6, old, "")];
        Record::of(dir.path(), "1.0", &installed).save(dir.path()).unwrap();
        let next = |deltas| Manifest {
            version: "1.1".to_string(),
            entries: vec![
                Entry::new("a.bin", 4, same, "u"),
                Entry::new("b.bin", 10, new, "u"),
                Entry::new("c.bin", 5, new, "u"),
            ],
            deltas,
            ..Manifest::default()
        };
        assert_eq!(estimate(dir.path(), &next(Vec::new())), Some(15));
        let patch = |base_hash| {
            let patcher = crate::backend::downloads::extract::hpatchz_patcher();
            Delta::single(Patch::whole("u", 3, Hash::None), Base::new("b.bin", 6, base_hash), "b.bin", patcher)
        };
        assert_eq!(estimate(dir.path(), &next(vec![patch(old)])), Some(8));
        assert_eq!(estimate(dir.path(), &next(vec![patch(new)])), Some(15), "a patch for other old files counts not");
        assert_eq!(estimate(&dir.path().join("missing"), &next(Vec::new())), None);
        assert_eq!(whole_share(dir.path(), &next(Vec::new())), Some(15), "15 of 19 bytes is most of the game");
        assert_eq!(whole_share(dir.path(), &next(vec![patch(old)])), None, "8 of 19 bytes is not");
        assert_eq!(whole_share(&dir.path().join("missing"), &next(Vec::new())), Some(19), "no record fetches it all");
    }
}
