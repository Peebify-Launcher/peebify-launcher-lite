// ------------ Install ------------
// One game's install or update: the manager that owns it and the reconcile that brings its folder to the manifest.
// It reuses and patches installed files where it can, and previews what an install costs before it starts.
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use futures::future::BoxFuture;
use parking_lot::Mutex;
use peebify_transfer::control::Control;
use peebify_transfer::progress;
use peebify_transfer::Sealed;
use serde_json::{json, Value};

use crate::backend::system::host::{self, App};
use crate::backend::{err_response, library::game_profiles, ok_with, system::http};
use super::cleanup::{self, Cleaned};
use super::delta::{self, Patching, Planned, Reuse};
use super::super::extract::{self, remove_downloaded_packages, Extracted};
use super::super::manifest::{self, Before, Cx, Entry, Hash, Manifest, Publisher, Source};
use super::super::members;
use super::super::queue::{Phase, Update};
use super::super::validator::{
    self, clear_install_marker, prepare_install_dir, remove_part_files, undersized_files, Checked, Hashed, Triage,
};
use super::{
    archive_space, ensure_disk_space, replacement_bytes, required_free_bytes, sizes_on_disk, status, BeforeWrite, FileProgress,
    JobCore, JobKind, MirrorSet, TransferJob, HEADROOM_INSTALL, READ_BACK_SHARE,
};

const MAX_PACKAGE_REFETCH_ROUNDS: u32 = 3;

// Joins a base URL and a path with exactly one slash between them.
pub fn combine_url(base: &str, part: &str) -> String {
    let base = base.strip_suffix('/').unwrap_or(base);
    let part = part.strip_prefix('/').unwrap_or(part);
    format!("{base}/{part}")
}

pub type CompletionHook = Box<dyn FnOnce(std::path::PathBuf) + Send + 'static>;

pub struct GameDownloadManager {
    core: Arc<JobCore>,
    extracting: AtomicBool,
    pub(crate) mirrors: Arc<MirrorSet>,
    on_complete: Mutex<Option<CompletionHook>>,
    verified: Arc<Mutex<HashSet<String>>>,
    install_writes: InstallWrites,
}

impl std::ops::Deref for GameDownloadManager {
    type Target = JobCore;

    // Lets the manager be used as its job core.
    fn deref(&self) -> &JobCore {
        &self.core
    }
}

#[derive(Default)]
struct InstallWrites {
    in_place: AtomicBool,
    touched: AtomicBool,
    recording: Mutex<()>,
}

impl InstallWrites {
    // Notes whether the update writes into the installed game and forgets any earlier write.
    fn begin(&self, in_place: bool) {
        self.in_place.store(in_place, Ordering::SeqCst);
        self.touched.store(false, Ordering::SeqCst);
    }

    // Stops treating writes as going into the installed game.
    fn end(&self) {
        self.in_place.store(false, Ordering::SeqCst);
    }

    // Runs the record step once, on the first write into the installed game, and never again for this job.
    fn before_write(&self, record: impl FnOnce()) {
        if !self.in_place.load(Ordering::SeqCst) || self.touched.load(Ordering::SeqCst) {
            return;
        }
        let _recording = self.recording.lock();
        if !self.touched.load(Ordering::SeqCst) {
            record();
            self.touched.store(true, Ordering::SeqCst);
        }
    }
}

// Returns the disk space writing the files needs, counting old copies held while replacements download.
pub(super) fn write_bytes(dir: &Path, files: &[Entry], waiting: u64) -> u64 {
    let (placed, rest): (Vec<&Entry>, Vec<&Entry>) = files.iter().partition(|f| f.in_place());
    let (members, replaced): (Vec<&Entry>, Vec<&Entry>) = rest.into_iter().partition(|f| matches!(f.source, Source::Member { .. }));
    let on_disk = |list: &[&Entry]| {
        let listed: Vec<(String, u64)> = list.iter().map(|f| (f.path.to_string(), f.size)).collect();
        sizes_on_disk(dir, &listed)
    };
    replacement_bytes(&on_disk(&placed), 0, 0)
        + replacement_bytes(&on_disk(&replaced), http::shared_transfer().connections(), waiting)
        + replacement_bytes(&on_disk(&members), members::MAX_EXTRACT_WORKERS, waiting)
}

pub(in crate::backend) struct ExtractingGuard<'a>(&'a AtomicBool);

impl Drop for ExtractingGuard<'_> {
    // Marks the manager as no longer unpacking.
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl GameDownloadManager {
    // Creates the install manager for the game profile with an empty mirror set.
    pub fn new(app: App, profile: &'static Value) -> Arc<Self> {
        Arc::new(Self {
            core: JobCore::new(app, JobKind::Install, profile),
            extracting: AtomicBool::new(false),
            mirrors: Arc::new(MirrorSet::default()),
            on_complete: Mutex::new(None),
            verified: Arc::new(Mutex::new(HashSet::new())),
            install_writes: InstallWrites::default(),
        })
    }

    // Tells whether the download is unpacking archives right now.
    pub fn is_extracting(&self) -> bool {
        self.extracting.load(Ordering::SeqCst)
    }

    // Pauses the download, ignored while unpacking or finalizing since neither can pause.
    pub fn pause_download(&self) {
        if self.is_extracting() {
            log::info!("Pause ignored because unpacking cannot be paused.");
            return;
        }
        if self.tracker.phase() == "finalizing" {
            log::info!("Pause ignored because the install is finalizing.");
            return;
        }
        if self.is_running() && self.gate.pause() {
            self.set_paused_power(true);
            self.send_progress(Phase::Downloading, status::PAUSED, json!({}));
            log::info!("Download paused ({}).", self.profile_id());
        }
    }

    // Resumes a paused download and restarts its speed measurement.
    pub fn resume_download(&self) {
        if self.is_running() && self.gate.resume() {
            self.set_paused_power(false);
            self.tracker.reset_speed_baseline();
            self.send_progress(
                Update::new(Phase::Downloading).resumed(),
                &self.transfer_status(),
                json!({}),
            );
            log::info!("Download resumed ({}).", self.profile_id());
        }
    }

    // Cancels the download.
    pub fn cancel_download(&self) {
        self.cancel();
    }

    // Lets a running download carry on while the game is played.
    pub fn keep_downloading_while_playing(&self) {
        if self.keep_while_playing() {
            self.report_transfer();
        }
    }

    // Runs the whole install or update for the folder and returns its result, refusing if one already runs.
    pub async fn download_game_with(
        self: &Arc<Self>,
        install_path: &Path,
        in_place: bool,
        on_complete: Option<CompletionHook>,
    ) -> Value {
        let Some(_power) = self.begin() else {
            return err_response("A download is already in progress.");
        };
        self.install_writes.begin(in_place);
        *self.on_complete.lock() = on_complete;
        self.mirrors.reset(Vec::new(), None);
        log::info!(
            "Download for {} starting: mode {}, installed version {}, install path {}",
            self.profile_id(),
            game_profiles::install_mode(self.profile()).unwrap_or("default"),
            crate::backend::library::game_manager::local_game_version_for(
                self.profile(),
                &install_path.to_string_lossy()
            )
            .as_deref()
            .unwrap_or("none"),
            install_path.display()
        );
        let result = if self.is_cancelled() {
            Err("Download aborted by user.".to_string())
        } else {
            self.reconcile(install_path).await
        };

        self.end();
        self.install_writes.end();
        self.verified.lock().clear();
        self.gate.clear_paused();
        self.on_complete.lock().take();

        match result {
            Ok(response) => response,
            Err(e) => self.fail(&e, None),
        }
    }

    // ------------ Manifest Install ------------
    // Checks the folder, reuses and patches what it can, fetches what is missing or wrong and checks that again.
    // Then it unpacks the archives, cleans up and records the install.

    // Brings the folder to the publisher's manifest and returns the install result.
    async fn reconcile(self: &Arc<Self>, dir: &Path) -> Result<Value, String> {
        let profile = self.profile();
        if !game_profiles::is_managed(profile) {
            return Err("This game is not supported for managed install in Peebify Launcher yet.".to_string());
        }
        let publisher = manifest::publisher(profile);
        self.core.stage_round(None);
        self.send_progress(Phase::Scanning, status::FETCHING_CONFIG, json!({}));
        let before = cleanup::installed_before(&publisher, dir).await;
        let cx = Cx { app: &self.app, profile, dir, purpose: JobKind::Install, job: self.transfer_job(dir) };
        let manifest = self.cancellable(publisher.manifest(&cx)).await?;
        self.set_patch(&manifest.version);
        self.install_mirrors(manifest.mirrors.clone());
        prepare_install_dir(dir, &self.profile_id())?;
        manifest.containers.iter().for_each(|c| extract::remove_other_packages(dir, c));

        self.verified.lock().clear();
        let files: Vec<Entry> = manifest.files().cloned().collect();
        let (path, listed, triaging) = (dir.to_path_buf(), files.clone(), Arc::clone(&publisher));
        let triage = host::spawn_blocking(move || triaging.triage(&path, &listed))
            .await
            .map_err(|e| format!("install record task panicked: {e}"))?;
        let extras = delta::up_front(dir, &manifest, &before.record, &triage).await;
        let (fetch, hashed) = plan(self, &self.profile_id(), triage, &files, extras, &manifest.version, dir).await?;
        let mut sealed = Sealed::nothing_written();
        if fetch.is_empty() {
            log::info!("All files are valid for {}, no download needed.", self.profile_id());
        }
        let reuse = delta::plan_reuse(dir, &manifest, &before.record, &fetch).await;
        let spoken_for = delta::reuse_targets(&reuse, false);
        let patches = delta::plan(self, dir, &manifest, &before.record, &fetch, &spoken_for, &hashed).await?;
        if !fetch.is_empty() || !manifest.containers.is_empty() {
            self.ensure_room(&manifest, &fetch, &reuse, &patches, dir).await?;
        }
        let mut patched = Patching::default();
        if !fetch.is_empty() {
            if !manifest.entries.is_empty() {
                validator::hold_record(dir, &manifest.version).await;
            }
            patched = delta::run(self, dir, &manifest, reuse, patches, fetch, &hashed).await?;
            let fetch = std::mem::take(&mut patched.fetch);
            if !patched.written.is_empty() {
                sealed = extract::seal_extracted(vec![Extracted::Files(std::mem::take(&mut patched.written))]).await?;
            }
            if !fetch.is_empty() {
                Steps::begin_round(self, &fetch, None);
                sealed = self.execute_download(fetch.clone(), dir).await?;
            }
            self.core.stage_round(None);
            sealed = verify_fetched(self, &self.verified, &files, fetch, sealed, dir).await?;
        }
        self.seal(publisher.as_ref(), &cx, manifest, &files, sealed, before, patched).await
    }

    // Fails when the drive lacks room for what the update writes, or when a file is too big for a FAT drive.
    async fn ensure_room(
        &self,
        manifest: &Manifest,
        fetch: &[Entry],
        reuse: &[Reuse],
        patches: &[Planned<'_>],
        dir: &Path,
    ) -> Result<(), String> {
        let (moved, patched) = (delta::reuse_targets(reuse, true), delta::patched_outputs(patches));
        let whole: Vec<Entry> = fetch
            .iter()
            .filter(|f| {
                let key = crate::backend::system::fs_util::manifest_key(&f.path);
                !moved.contains(&key) && !patched.contains(&key)
            })
            .cloned()
            .collect();
        let download: u64 = whole.iter().map(|f| f.size).sum();
        let (write_bytes, multiplier) = if manifest.containers.is_empty() {
            (self.update_write_bytes(dir, &whole).await?, 1.0)
        } else {
            let unpacked = manifest.listed.iter().map(|f| f.size).sum::<u64>() + manifest.containers.iter().map(|c| c.room).sum::<u64>();
            archive_space(download, unpacked)
        };
        let write_bytes = write_bytes.saturating_add(delta::patch_room(dir, patches).await);
        ensure_disk_space(dir, write_bytes, multiplier, HEADROOM_INSTALL)?;
        let largest = fetch.iter().map(|f| f.size).max().unwrap_or(0);
        match crate::backend::system::fs_util::fat_limit_message(dir, largest) {
            Some(hint) => Err(hint),
            None => Ok(()),
        }
    }

    // Works out on a worker thread how much disk space writing the files needs.
    async fn update_write_bytes(&self, dir: &Path, files: &[Entry]) -> Result<u64, String> {
        let (dir, files) = (dir.to_path_buf(), files.to_vec());
        host::spawn_blocking(move || write_bytes(&dir, &files, peebify_transfer::ledger::CHECKPOINT_BYTES))
            .await
            .map_err(|e| format!("disk space task panicked: {e}"))
    }

    // Downloads the files into the install folder and fails if the user cancelled.
    pub(super) async fn execute_download(
        self: &Arc<Self>,
        files: Vec<Entry>,
        install_path: &Path,
    ) -> Result<Sealed, String> {
        log::info!(
            "Starting download of {} files for {}...",
            files.len(),
            self.profile_id()
        );
        self.tracker.set_phase("downloading");
        self.report_transfer();

        let sealed = self.transfer_files(files, install_path).await?;
        if self.is_cancelled() {
            return Err("Download was cancelled by the user.".to_string());
        }
        Ok(sealed)
    }

    // Fetches the files through the transfer core while progress is published on a timer.
    async fn transfer_files(self: &Arc<Self>, files: Vec<Entry>, install_path: &Path) -> Result<Sealed, String> {
        let _publisher = self.core.publish_while_transferring();
        let hooks = Arc::new(FileProgress::transfer(&self.core).on(&self.mirrors));
        manifest::fetch_entries(install_path, &files, self.transfer_job(install_path), hooks, self.before_write()).await
    }

    // Unpacks, cleans up and records the install, finishing even if a cancel came after unpacking.
    #[allow(clippy::too_many_arguments)]
    async fn seal(
        self: &Arc<Self>,
        publisher: &dyn Publisher,
        cx: &Cx<'_>,
        mut manifest: Manifest,
        files: &[Entry],
        sealed: Sealed,
        before: Before,
        patched: Patching,
    ) -> Result<Value, String> {
        let dir = cx.dir;
        log::info!(
            "Game download completed successfully ({}).",
            self.profile_id()
        );
        let parts: Vec<Entry> = manifest.containers.iter().flat_map(|c| c.parts.iter().cloned()).collect();
        let (packages, sealed) = match manifest.containers.iter().find(|c| c.unpack.is_some()) {
            Some(container) => {
                let _extracting = self.begin_extracting();
                self.note_install_write();
                let (unpacked, sealed) = extract::unpack_package(&self.core, dir, container, None).await?;
                manifest.listed.extend(unpacked);
                (extract::downloaded_package_paths(dir, &parts), sealed)
            }
            None if parts.is_empty() => (Vec::new(), sealed),
            None => extract::split_archives(self, dir, &parts, sealed).await?,
        };
        let unpacked = !packages.is_empty();
        if self.is_cancelled() {
            if !unpacked {
                return Err("Download aborted by user.".to_string());
            }
            log::info!(
                "Cancel arrived after the packages were unpacked, so the install is finished instead."
            );
        }

        self.report_finalizing(30.0);
        let path = dir.to_path_buf();
        let dests: Vec<String> = files.iter().filter(|f| !f.in_place()).map(|f| f.path.to_string()).collect();
        if let Err(e) =
            host::spawn_blocking(move || remove_part_files(&path, &dests)).await
        {
            log::warn!("Leftover .part cleanup did not finish: {e}");
        }
        if !unpacked && self.is_cancelled() {
            return Err("Download aborted by user.".to_string());
        }

        self.report_finalizing(50.0);
        let mut cleaned = cleanup::finalize_cleanup(&self.core, publisher, cx, &manifest, before, patched.unremoved, false).await;
        cleaned.freed(patched.freed_bytes, patched.freed_files);
        let recorded = !manifest.entries.is_empty() || !manifest.listed.is_empty();
        if !recorded && !manifest.containers.is_empty() {
            validator::forget_record(dir, std::mem::take(&mut cleaned.leftovers));
        }
        manifest::make_dirs(dir, &manifest.dirs);
        self.report_finalizing(65.0);
        let packages_done = publisher.after_seal(&self.core, dir, &manifest, &sealed).await?;
        self.report_finalizing(85.0);
        log::info!(
            "Game config for {} updated to version {}",
            self.profile_id(),
            manifest.version
        );
        if packages_done {
            remove_downloaded_packages(&packages);
        } else if unpacked {
            log::warn!(
                "Kept the {} downloaded package(s) so the next update can unpack them again.",
                packages.len()
            );
        }
        if recorded {
            validator::record_install(dir, &manifest, Some(cleaned.tidied())).await;
        }
        if publisher.keeps_local_index() {
            validator::write_local_index(dir, files);
        }
        self.report_finalizing(95.0);
        self.finish_completion(dir, &cleaned).await;
        let mut done = cleaned.payload();
        done["installPath"] = json!(dir.to_string_lossy());
        done["version"] = json!(manifest.version);
        Ok(ok_with(done))
    }

    // Clears the unfinished-update marks, runs the completion hook and reports the job complete.
    async fn finish_completion(&self, install_path: &Path, cleaned: &Cleaned) {
        clear_install_marker(install_path);
        self.clear_unfinished_update();
        manifest::publisher(self.profile()).forget_pending(&self.app, &self.profile_id());
        self.clear_update_cache();
        let hook = self.on_complete.lock().take();
        if let Some(hook) = hook {
            let path = install_path.to_path_buf();
            if let Err(e) = host::spawn_blocking(move || hook(path)).await {
                log::warn!("The install completion step for {} failed: {e}", self.profile_id());
            }
        }
        let mut done = cleaned.payload();
        done["percentage"] = json!(100);
        self.send_progress(Phase::Done, status::COMPLETED, done);
    }

    // ------------ Install Helpers ------------
    // The mirrors of this download, the transfer core's view of it, and the record that an update is writing into the game.

    // Sets the mirrors for this download to the publisher's servers, in the order given.
    pub(super) fn install_mirrors(&self, publisher: Vec<String>) {
        self.mirrors.reset(publisher, None);
    }

    // Returns the transfer hooks for the folder, routed through the mirrors and noting verified files.
    pub(super) fn transfer_job(&self, install_dir: &Path) -> Arc<dyn peebify_transfer::JobHooks> {
        TransferJob::new(&self.core, install_dir, Some(Arc::clone(&self.mirrors)))
            .noting_verified(Arc::clone(&self.verified))
            .shared()
    }

    // Marks the game unplayable until the update finishes, once, when an update first writes into it.
    pub(in crate::backend) fn note_install_write(&self) {
        self.install_writes.before_write(|| {
            log::info!(
                "Update of {} is writing into the installed game, so it can't be played until the update or a repair finishes.",
                self.profile_id()
            );
            super::super::file_channels::mark_update_incomplete(&self.app, &self.profile_id());
        });
    }

    // Returns the before-write note that marks the installed game as being written into.
    pub(super) fn before_write(self: &Arc<Self>) -> BeforeWrite {
        let me = Arc::clone(self);
        Some(Arc::new(move || me.note_install_write()))
    }

    // Marks the manager unpacking and lifts any pending pause, until the returned guard drops.
    pub(in crate::backend) fn begin_extracting(&self) -> ExtractingGuard<'_> {
        self.extracting.store(true, Ordering::SeqCst);
        self.lift_pause_for_unpacking();
        ExtractingGuard(&self.extracting)
    }
}

// ------------ Install Steps ------------
// Planning, patching and checking, written against the job's side effects so a scripted stand-in can run them too.
// A patched update tells the job where each round ends within its stage.
pub(super) trait Steps: Send + Sync {
    // Tells whether the job has been cancelled.
    fn cancelled(&self) -> bool;
    // Returns the control that pauses and cancels file work with the job.
    fn control(&self) -> Arc<dyn Control>;
    // Notes that the job is about to write into the game folder.
    fn note_write(&self);
    // Starts a new round of progress over the files, showing the status when one is given.
    fn begin_round(&self, files: &[Entry], status: Option<&str>);
    // Starts a new round of the download stage ending at the given percent.
    fn stage_round(&self, upto: f64);
    // Ends the current part of the Check stage at the given percent.
    fn check_round(&self, upto: f64);
    // Starts patching progress and returns the callback that counts written bytes.
    fn patching(&self, bytes: u64, files: usize) -> Arc<dyn Fn(u64) + Send + Sync>;
    // Returns the callback that counts bytes written to disk.
    fn disk_writes(&self) -> Arc<dyn Fn(u64) + Send + Sync>;
    // Reports that the job moved on to the Finalizing stage.
    fn finalizing(&self);
    // Hashes the files and returns those that fail along with what was hashed.
    fn check<'a>(&'a self, dir: &'a Path, files: Vec<Entry>, status: &'a str, after_fetch: bool) -> BoxFuture<'a, Result<Checked, String>>;
    // Downloads the files into the folder and returns what was written.
    fn fetch<'a>(&'a self, files: Vec<Entry>, dir: &'a Path) -> BoxFuture<'a, Result<Sealed, String>>;
}

impl Steps for Arc<GameDownloadManager> {
    // Tells whether the download has been cancelled.
    fn cancelled(&self) -> bool {
        self.is_cancelled()
    }

    // Returns file controls that pause and cancel with the download.
    fn control(&self) -> Arc<dyn Control> {
        Arc::new(FileProgress::transfer(&self.core))
    }

    // Marks the installed game as being written into, once per job.
    fn note_write(&self) {
        self.note_install_write();
    }

    // Starts a download round ending at the given stage percent.
    fn stage_round(&self, upto: f64) {
        self.core.stage_round(Some(upto));
    }

    // Ends the current part of the Check stage at the given percent.
    fn check_round(&self, upto: f64) {
        self.core.check_round(upto);
    }

    // Starts the Patching phase and returns the callback that reports written bytes, held while paused.
    fn patching(&self, bytes: u64, files: usize) -> Arc<dyn Fn(u64) + Send + Sync> {
        self.tracker.begin("patching", bytes as f64, files, None);
        self.tracker.force_next_update();
        self.report_patching();
        let core = Arc::clone(&self.core);
        Arc::new(move |written| {
            core.tracker.update_validation_progress(written as f64);
            if core.tracker.should_update_ui() && !core.gate.is_paused() {
                core.report_patching();
            }
        })
    }

    // Returns the callback that adds written bytes to the disk speed.
    fn disk_writes(&self) -> Arc<dyn Fn(u64) + Send + Sync> {
        let core = Arc::clone(&self.core);
        Arc::new(move |written| core.tracker.add_disk(written))
    }

    // Resets progress to the round's files and sizes, publishing the status when one is given.
    fn begin_round(&self, files: &[Entry], status: Option<&str>) {
        self.tracker.reset();
        self.verify_round(true);
        self.tracker.set_totals(files.iter().map(Entry::fetch_size).sum::<u64>() as f64, files.len());
        self.tracker
            .set_file_sizes(files.iter().map(|f| (f.path.to_string(), f.fetch_size() as f64)).collect());
        if let Some(status) = status {
            self.send_progress(Phase::Downloading, status, json!({}));
        }
    }

    // Reports Finalizing at the point the read-back would have reached.
    fn finalizing(&self) {
        self.report_finalizing(READ_BACK_SHARE);
    }

    // Hashes the files on the job's progress, as the read-back after a fetch when asked.
    fn check<'a>(&'a self, dir: &'a Path, files: Vec<Entry>, status: &'a str, after_fetch: bool) -> BoxFuture<'a, Result<Checked, String>> {
        Box::pin(async move {
            if after_fetch {
                self.verify_round(false);
            }
            let (flagged, hashed) = validator::check_hashing(&self.core, dir, files, false, status, after_fetch).await?;
            Ok(Checked { invalid: flagged.into_iter().map(|(file, _)| file).collect(), hashed })
        })
    }

    // Downloads the files through the manager's normal download path.
    fn fetch<'a>(&'a self, files: Vec<Entry>, dir: &'a Path) -> BoxFuture<'a, Result<Sealed, String>> {
        Box::pin(self.execute_download(files, dir))
    }
}

// Checks the files not trusted by the record and returns what must be fetched and what was hashed.
async fn plan<S: Steps + ?Sized>(
    s: &S,
    id: &str,
    triage: Triage,
    files: &[Entry],
    extras: Vec<Entry>,
    version: &str,
    dir: &Path,
) -> Result<(Vec<Entry>, Hashed), String> {
    let key = |f: &Entry| crate::backend::system::fs_util::manifest_key(&f.path);
    let (stale, check): (Vec<Entry>, Vec<Entry>) = files
        .iter()
        .filter(|f| !triage.trusted.contains(&key(f)))
        .cloned()
        .partition(|f| triage.stale.contains(&key(f)));
    if check.len() < files.len() {
        log::info!(
            "{id}: {} of {} files are unchanged since the last verified install and skip hashing ({} of them changed in this version); checking {}.",
            files.len() - check.len(),
            files.len(),
            stale.len(),
            check.len()
        );
    }

    let bytes = |list: &[Entry]| list.iter().map(|f| f.size).sum::<u64>();
    let (listed, extra) = (bytes(&check), bytes(&extras));
    s.check_round(if listed + extra == 0 { 100.0 } else { listed as f64 / (listed + extra) as f64 * 100.0 });
    let status = format!("Checking files for Patch {version}...");
    let Checked { invalid: mut fetch, mut hashed } = s.check(dir, check, &status, false).await?;
    fetch.extend(stale);
    if !extras.is_empty() {
        log::info!("{id}: checking {} old file(s) and fetched patch(es) the update's patches need.", extras.len());
        s.check_round(100.0);
        hashed.extend(s.check(dir, extras, "Checking the files to patch...", false).await?.hashed);
    }

    s.begin_round(&fetch, None);
    let total_size: u64 = fetch.iter().map(Entry::fetch_size).sum();
    log::info!(
        "Files to download for {id}: {}, Total size: {:.2}GB",
        fetch.len(),
        progress::gib(total_size as f64)
    );
    Ok((fetch, hashed))
}

// Checks fetched files not hashed while streaming and re-fetches failures for up to three rounds.
async fn verify_fetched<S: Steps + ?Sized>(
    s: &S,
    verified: &Mutex<HashSet<String>>,
    files: &[Entry],
    mut pending: Vec<Entry>,
    mut sealed: Sealed,
    dir: &Path,
) -> Result<Sealed, String> {
    let mut round = 0u32;
    loop {
        if s.cancelled() {
            return Err("Download aborted by user.".to_string());
        }
        let streamed = verified.lock().clone();
        let needs_hash: Vec<Entry> = pending
            .into_iter()
            .filter(|f| {
                f.hash != Hash::None
                    && !f.in_place()
                    && !(matches!(f.source, Source::Url(_) | Source::Member { .. }) && streamed.contains(&*f.path))
            })
            .collect();
        let mut invalid: Vec<Entry> = if needs_hash.is_empty() {
            log::info!("Every downloaded file was checksummed while streaming, so no full re-read is needed.");
            s.finalizing();
            Vec::new()
        } else {
            log::info!("Verifying {} file(s) that could not be hashed while streaming...", needs_hash.len());
            s.check(dir, needs_hash, "Verifying integrity...", true).await?.invalid
        };

        if round == 0 {
            let flagged: HashSet<String> = invalid.iter().map(|f| f.path.to_string()).collect();
            let listed: Vec<(String, u64)> = files
                .iter()
                .filter(|f| !f.in_place() && !flagged.contains(&*f.path))
                .map(|f| (f.path.to_string(), f.size))
                .collect();
            let path = dir.to_path_buf();
            let short = host::spawn_blocking(move || undersized_files(&path, listed))
                .await
                .map_err(|e| format!("size check task panicked: {e}"))?;
            invalid.extend(files.iter().filter(|f| short.contains(&*f.path)).cloned());
        }

        if invalid.is_empty() {
            return Ok(sealed);
        }
        round += 1;
        if round > MAX_PACKAGE_REFETCH_ROUNDS {
            return Err(format!(
                "Validation failed: {} file(s) are still corrupt after {MAX_PACKAGE_REFETCH_ROUNDS} re-fetch attempts.",
                invalid.len()
            ));
        }

        let count = invalid.len();
        log::warn!(
            "Validation found {count} incomplete file(s); re-fetching them (round {round}/{MAX_PACKAGE_REFETCH_ROUNDS})."
        );
        s.begin_round(
            &invalid,
            Some(&format!(
                "Re-fetching {count} incomplete package{}...",
                if count == 1 { "" } else { "s" }
            )),
        );
        {
            let mut verified = verified.lock();
            for file in &invalid {
                verified.remove(&*file.path);
            }
        }
        sealed = s.fetch(invalid.clone(), dir).await?;
        pending = invalid;
    }
}

// ------------ Install Preview ------------
// Answers the "what will this cost me?" question before a download starts: download size, install size, the parts
// that make it up and the free disk space needed. Each publisher sizes its own game; results are cached a few minutes.
const PREVIEW_CACHE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);
const OFFLINE: &str = "No internet connection.";

static PREVIEW_CACHE: http::TtlCache<Value> = http::TtlCache::new(PREVIEW_CACHE_TIMEOUT, 16);

pub(in crate::backend) struct Preview {
    pub(in crate::backend) version: String,
    pub(in crate::backend) download_bytes: u64,
    pub(in crate::backend) install_bytes: u64,
    pub(in crate::backend) file_count: u64,
    pub(in crate::backend) approximate: bool,
    pub(in crate::backend) parts: Vec<Value>,
}

// Builds an approximate preview for a game shipped as one package.
pub(in crate::backend) fn package_preview(version: String, download_bytes: u64, install_bytes: u64, files: u64) -> Preview {
    Preview {
        version,
        download_bytes,
        install_bytes,
        file_count: files,
        approximate: true,
        parts: merge_parts(&[("game".to_string(), "game client".to_string(), download_bytes, files)]),
    }
}

// Builds an exact preview from a manifest's file list.
pub(in crate::backend) fn resource_list_preview(manifest: Manifest) -> Preview {
    let bytes = manifest.entries.iter().map(|e| e.size).sum();
    Preview {
        version: manifest.version,
        download_bytes: bytes,
        install_bytes: bytes,
        file_count: manifest.entries.len() as u64,
        approximate: false,
        parts: Vec::new(),
    }
}

// Merges preview parts that share a label, keeping the order they first appear in.
pub(in crate::backend) fn merge_parts(entries: &[(String, String, u64, u64)]) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut totals: std::collections::HashMap<String, (String, u64, u64)> = std::collections::HashMap::new();
    for (key, label, bytes, files) in entries {
        let slot = totals.entry(label.clone()).or_insert_with(|| {
            order.push(label.clone());
            (key.clone(), 0, 0)
        });
        slot.1 += bytes;
        slot.2 += files;
    }
    order
        .iter()
        .filter_map(|label| {
            let (key, bytes, files) = totals.get(label)?;
            Some(json!({ "key": key, "label": label, "bytes": bytes, "files": files }))
        })
        .collect()
}

// Returns the offline message when the internet cannot be reached, otherwise the error as it is.
pub(in crate::backend) async fn offline_or(error: String) -> String {
    if !http::is_online_cached() || !http::is_online().await {
        OFFLINE.to_string()
    } else {
        error
    }
}

// Returns the byte count, or null when it is zero.
fn opt_bytes(total: u64) -> Value {
    if total > 0 {
        json!(total)
    } else {
        Value::Null
    }
}

// Forgets the cached install preview of the game and of each of its quality options.
pub(in crate::backend) fn invalidate_preview(profile_id: &str) {
    PREVIEW_CACHE.remove(profile_id);
    let profile = game_profiles::profile(profile_id);
    if let Some(qualities) = profile["resourceQualityArgs"].as_object() {
        for quality in qualities.keys() {
            PREVIEW_CACHE.remove(&format!("{profile_id}:{quality}"));
        }
    }
}

// Returns the game's install preview with the free space it needs, cached for five minutes.
pub(in crate::backend) async fn get_install_preview(app: &App, args: &[Value]) -> Result<Value, String> {
    let profile = match crate::backend::resolve_profile(app, args.first().and_then(|v| v.as_str())) {
        Ok(profile) => profile,
        Err(refusal) => return Ok(refusal),
    };
    let profile_id = game_profiles::profile_id(profile).to_string();

    if !game_profiles::is_managed(profile) {
        return Ok(ok_with(json!({
            "gameId": profile_id,
            "version": null,
            "downloadBytes": null,
            "installBytes": null,
            "fileCount": null,
            "approximate": false,
            "parts": [],
            "notSupported": true,
        })));
    }

    let publisher = manifest::publisher(profile);
    let quality = publisher.variant(app, profile);
    let cache_key = match &quality {
        Some(quality) => format!("{profile_id}:{quality}"),
        None => profile_id.clone(),
    };
    if let Some(hit) = PREVIEW_CACHE.get(&cache_key) {
        return Ok(ok_with(hit));
    }

    let preview = match publisher.preview(profile, quality.as_deref()).await {
        Ok(preview) => preview,
        Err(e) => {
            log::warn!("Install preview failed ({profile_id}): {e}");
            return Ok(err_response(offline_or(e).await));
        }
    };

    let (write_bytes, multiplier) = publisher.write_space(preview.download_bytes, preview.install_bytes);
    let required = required_free_bytes(write_bytes, multiplier, HEADROOM_INSTALL);
    let result = json!({
        "gameId": profile_id,
        "version": (!preview.version.is_empty()).then_some(preview.version),
        "downloadBytes": opt_bytes(preview.download_bytes),
        "installBytes": opt_bytes(preview.install_bytes),
        "requiredBytes": opt_bytes(required),
        "fileCount": opt_bytes(preview.file_count),
        "approximate": preview.approximate,
        "parts": preview.parts,
        "notSupported": false,
    });
    PREVIEW_CACHE.set(&cache_key, result.clone());
    Ok(ok_with(result))
}

#[cfg(test)]
mod tests;
